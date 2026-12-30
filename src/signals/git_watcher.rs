use crate::game::TaskSignalKind;
use crate::signals::task_context::{
    TaskPhase, TaskUpdate, extract_ticket, redact_secrets, sanitize_commit_subject,
};
use crate::signals::{SignalEvent, SignalSource};
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

pub const GIT_DIFF_COOLDOWN: Duration = Duration::from_secs(90);
const MAX_SEEN_HEADS: usize = 128;

/// Resolved `.git` directories for a working tree (supports standard repos, subdirectories,
/// submodules, and linked git worktrees where `git_dir != common_dir`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitDirs {
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
}

/// Stateful Git HEAD and working-tree diff tracker.
/// Distinguishes failed `git` commands (`None`) from a clean working tree (`Some("")`)
/// and updates `last_status` on transitions back to clean so `dirty -> clean -> identical dirty`
/// detects the second change reliably.
pub struct GitWatcherState {
    provider: String,
    cwd: Option<PathBuf>,
    last_ref: Option<String>,
    last_head: Option<String>,
    seen_heads: HashSet<String>,
    seen_heads_order: VecDeque<String>,
    last_status: Option<String>,
    last_diff_award: Option<Instant>,
    diff_cooldown: Duration,
}

impl GitWatcherState {
    pub fn new(
        provider: String,
        initial_head: Option<String>,
        initial_status: Option<String>,
        now: Instant,
    ) -> Self {
        Self::with_cooldown(provider, initial_head, initial_status, now, GIT_DIFF_COOLDOWN)
    }

    pub fn with_cwd(mut self, cwd: PathBuf) -> Self {
        self.cwd = Some(cwd);
        self
    }

    pub fn with_initial_ref(mut self, initial_ref: Option<String>) -> Self {
        self.last_ref = initial_ref;
        self
    }

    pub fn with_cooldown(
        provider: String,
        initial_head: Option<String>,
        initial_status: Option<String>,
        _now: Instant,
        diff_cooldown: Duration,
    ) -> Self {
        let mut seen_heads = HashSet::new();
        let mut seen_heads_order = VecDeque::new();
        if let Some(ref head) = initial_head {
            seen_heads.insert(head.clone());
            seen_heads_order.push_back(head.clone());
        }
        Self {
            provider,
            cwd: None,
            last_ref: None,
            last_head: initial_head,
            seen_heads,
            seen_heads_order,
            last_status: initial_status,
            last_diff_award: None,
            diff_cooldown,
        }
    }

    fn record_seen_head(&mut self, head: &str) {
        if self.seen_heads.contains(head) {
            return;
        }
        while self.seen_heads.len() >= MAX_SEEN_HEADS {
            if let Some(oldest) = self.seen_heads_order.pop_front() {
                self.seen_heads.remove(&oldest);
            } else {
                self.seen_heads.clear();
                break;
            }
        }
        let owned = head.to_string();
        self.seen_heads_order.push_back(owned.clone());
        self.seen_heads.insert(owned);
    }

    /// Evaluates one poll observation `(cur_head, cur_status, subject_fn)`.
    /// Backward-compatible wrapper around [`Self::observe_with_ref`].
    /// - `cur_status == None` means the `git status` command failed; remembered status is preserved.
    /// - `cur_status == Some("")` means clean working tree; remembered status is updated to `Some("")`.
    /// - `cur_status == Some(dirty)` emits `GitDiff` when different from `last_status` and off cooldown.
    pub fn observe<F>(
        &mut self,
        now: Instant,
        cur_head: Option<String>,
        cur_status: Option<String>,
        subject_fn: F,
    ) -> Option<SignalEvent>
    where
        F: FnOnce() -> Option<String>,
    {
        let cur_ref = self.last_ref.clone();
        let cur_parents = self.last_head.iter().cloned().collect();
        self.observe_with_ref(now, cur_ref, cur_head, cur_parents, cur_status, subject_fn)
    }

    /// Full observation entry point that distinguishes genuine new commits (including multi-parent
    /// merges and initial root commits) from branch switches, checkouts, and resets.
    ///
    /// Suppresses `GitCommit` when:
    /// - `cur_ref != prev_ref` (branch switch / checkout, except an initial root commit from an
    ///   unseeded `prev_head == None && prev_ref == None`), OR
    /// - `seen_heads.contains(&head)` (switch back or reset to a previously observed SHA), OR
    /// - `prev_head.is_some() && !cur_parents.iter().any(|p| Some(p.as_str()) == prev_head.as_deref())`
    ///   (reset / jump to any commit — including an unseen 0-parent root commit or transient
    ///   `git log` failure — whose parents do not include `prev_head`; genuine initial root
    ///   commits have `prev_head == None` and remain allowed).
    pub fn observe_with_ref<F>(
        &mut self,
        now: Instant,
        cur_ref: Option<String>,
        cur_head: Option<String>,
        cur_parents: Vec<String>,
        cur_status: Option<String>,
        subject_fn: F,
    ) -> Option<SignalEvent>
    where
        F: FnOnce() -> Option<String>,
    {
        match cur_head {
            Some(head) if self.last_head.as_deref() != Some(head.as_str()) => {
                let prev_ref = self.last_ref.clone();
                let prev_head = self.last_head.clone();

                let ref_changed = match (&prev_ref, &cur_ref) {
                    (None, Some(_)) if prev_head.is_none() && cur_parents.is_empty() => false,
                    _ => cur_ref != prev_ref,
                };
                let already_seen = self.seen_heads.contains(&head);
                let parent_mismatch = prev_head.is_some()
                    && !cur_parents
                        .iter()
                        .any(|p| Some(p.as_str()) == prev_head.as_deref());

                // Always record new HEAD, ref, seen SHA, and status baseline.
                self.last_head = Some(head.clone());
                self.last_ref = cur_ref;
                self.record_seen_head(&head);
                if let Some(st) = cur_status {
                    self.last_status = Some(st);
                }

                if ref_changed || already_seen || parent_mismatch {
                    return None;
                }

                let raw_msg = subject_fn().unwrap_or_else(|| "New git commit".to_string());
                let redacted = redact_secrets(&raw_msg);
                let safe_msg = if redacted.trim().is_empty() {
                    "New git commit".to_string()
                } else {
                    redacted
                };
                let short = truncate(&safe_msg, 42);
                let ticket = extract_ticket(&safe_msg, None);
                let commit_subject = sanitize_commit_subject(&safe_msg, ticket.as_deref());
                return Some(SignalEvent {
                    provider: self.provider.clone(),
                    kind: TaskSignalKind::GitCommit,
                    summary: format!("Commit: {short}"),
                    source: SignalSource::Git,
                    event_key: Some(format!("git:commit:{head}")),
                    session_key: None,
                    task_update: Some(TaskUpdate {
                        provider: self.provider.clone(),
                        session_key: None,
                        phase: TaskPhase::Committed,
                        ticket,
                        topic: None,
                        action: None,
                        snag: None,
                        commit_subject,
                        cwd_hint: self.cwd.clone(),
                    }),
                });
            }
            Some(_) => {
                // HEAD unchanged, but symbolic ref may have moved (e.g. `git checkout -b feat`
                // or `git checkout --detach HEAD`). Keep `last_ref` current so the next commit
                // on the new branch is recognized.
                self.last_ref = cur_ref;
            }
            None => {
                // Unborn/orphan branch (`cur_ref.is_some()`, `cur_head.is_none()`): update state
                // so the first root commit on that branch is eligible. If both are `None`, treat
                // as a transient read error and preserve prior state.
                if cur_ref.is_some() {
                    self.last_ref = cur_ref;
                    self.last_head = None;
                }
            }
        }

        // Distinguish failed git command (None) from clean tree (Some("")).
        let cur_status = cur_status?;
        if self.last_status.as_deref() == Some(cur_status.as_str()) {
            return None;
        }
        // Always update remembered status, including transitions to clean (`""`)!
        self.last_status = Some(cur_status.clone());
        if cur_status.is_empty() {
            return None;
        }

        if self
            .last_diff_award
            .is_none_or(|prev| now.duration_since(prev) >= self.diff_cooldown)
        {
            self.last_diff_award = Some(now);
            return Some(SignalEvent {
                provider: self.provider.clone(),
                kind: TaskSignalKind::GitDiff,
                summary: "Code changes detected".to_string(),
                source: SignalSource::Git,
                event_key: Some(diff_key(self.cwd.as_deref(), &cur_status)),
                session_key: None,
                task_update: self.cwd.as_ref().map(|cwd| TaskUpdate {
                    provider: self.provider.clone(),
                    session_key: None,
                    phase: TaskPhase::Doing,
                    ticket: None,
                    topic: None,
                    action: None,
                    snag: None,
                    commit_subject: None,
                    cwd_hint: Some(cwd.clone()),
                }),
            });
        }
        None
    }

    pub fn last_status(&self) -> Option<&str> {
        self.last_status.as_deref()
    }

    pub fn last_head(&self) -> Option<&str> {
        self.last_head.as_deref()
    }

    pub fn last_ref(&self) -> Option<&str> {
        self.last_ref.as_deref()
    }
}

/// Spawns a lightweight background thread watching the active Git repo for new commits and diffs.
pub fn spawn_git_watcher(
    cwd: PathBuf,
    provider: String,
    tx: Sender<SignalEvent>,
    stop: Arc<AtomicBool>,
) {
    spawn_git_sink(cwd, provider, stop, move |ev| tx.send(ev).is_ok());
}

pub(crate) fn spawn_git_sink(
    cwd: PathBuf,
    provider: String,
    stop: Arc<AtomicBool>,
    mut send: impl FnMut(SignalEvent) -> bool + Send + 'static,
) {
    thread::spawn(move || {
        let Some(dirs) = resolve_git_dirs(&cwd) else {
            return;
        };
        let (init_ref, init_head) = read_git_head_and_ref_with_reftable_fallback(&cwd, &dirs);
        let mut state = GitWatcherState::new(
            provider,
            init_head,
            git_status_fingerprint(&cwd),
            Instant::now(),
        )
        .with_initial_ref(init_ref)
        .with_cwd(cwd.clone());

        while !stop.load(Ordering::Relaxed) {
            for _ in 0..8 {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(500));
            }

            let (cur_ref, cur_head) = read_git_head_and_ref_with_reftable_fallback(&cwd, &dirs);
            let cur_status = git_status_fingerprint(&cwd);
            for ev in poll_changes(&mut state, &cwd, cur_ref, cur_head, cur_status) {
                if !send(ev) {
                    return;
                }
            }
        }
    });
}

fn diff_key(cwd: Option<&Path>, status: &str) -> String {
    use crate::signals::log_tail::hash_hex;
    let cwd = cwd.unwrap_or_else(|| Path::new("."));
    let root = resolve_git_dirs_from_fs(cwd)
        .map(|d| d.git_dir)
        .unwrap_or_else(|| cwd.to_owned());
    let root = root.canonicalize().unwrap_or(root);
    format!(
        "git:diff:{}:{}",
        hash_hex(&root.to_string_lossy()),
        hash_hex(status)
    )
}

// Follow at most 64 HEAD reflog entries. A fast-forward, reset or checkout is not
// evidence of local work, even when it happens to point to a direct child.
fn local_commits(cwd: &Path, previous: &str, current: &str) -> Vec<String> {
    let Ok(out) = Command::new("git")
        .args([
            "--no-optional-locks",
            "reflog",
            "show",
            "-65",
            "--format=%H%x09%gs",
            "HEAD",
        ])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut heads = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Some((sha, action)) = line.split_once('\t') else {
            break;
        };
        if sha == previous {
            heads.reverse();
            return heads;
        }
        if (heads.is_empty() && sha != current)
            || !is_valid_git_oid(sha)
            || !(action.starts_with("commit: ")
                || action.starts_with("commit (merge): ")
                || (action.starts_with("merge ") && action.contains(": Merge made by")))
        {
            break;
        }
        heads.push(sha.to_string());
    }
    Vec::new()
}

fn poll_changes(
    state: &mut GitWatcherState,
    cwd: &Path,
    cur_ref: Option<String>,
    cur_head: Option<String>,
    status: Option<String>,
) -> Vec<SignalEvent> {
    let now = Instant::now();
    if let (Some(previous), Some(head)) = (state.last_head(), cur_head.as_deref())
        && previous != head
        && state.last_ref() == cur_ref.as_deref()
    {
        let commits = local_commits(cwd, previous, head);
        if commits.is_empty() {
            state.observe_with_ref(now, cur_ref, cur_head, vec![], status, || None);
            return Vec::new();
        }
        let mut events = Vec::new();
        for sha in commits {
            let (parents, subject) = git_commit_parents_and_subject(cwd, &sha);
            if let Some(event) = state.observe_with_ref(
                now,
                cur_ref.clone(),
                Some(sha),
                parents,
                status.clone(),
                || subject,
            ) {
                events.push(event);
            }
        }
        return events;
    }
    let (parents, subject) = cur_head
        .as_deref()
        .filter(|head| state.last_head() != Some(*head))
        .map(|head| git_commit_parents_and_subject(cwd, head))
        .unwrap_or_default();
    state
        .observe_with_ref(now, cur_ref, cur_head, parents, status, || subject)
        .into_iter()
        .collect()
}

fn resolve_relative_to(base: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

/// Resolves `(git_dir, common_dir)` once at startup via `git --no-optional-locks rev-parse`.
/// Returns `None` if `cwd` is not inside a git working tree.
pub fn resolve_git_dirs(cwd: &Path) -> Option<GitDirs> {
    let out = Command::new("git")
        .args([
            "--no-optional-locks",
            "rev-parse",
            "--is-inside-work-tree",
            "--git-dir",
            "--git-common-dir",
        ])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines = stdout.lines().map(str::trim);
    if lines.next() != Some("true") {
        return None;
    }
    let git_dir_raw = lines.next().filter(|s| !s.is_empty())?;
    let common_dir_raw = lines.next().filter(|s| !s.is_empty())?;
    Some(GitDirs {
        git_dir: resolve_relative_to(cwd, git_dir_raw),
        common_dir: resolve_relative_to(cwd, common_dir_raw),
    })
}

/// Pure-filesystem resolver walking ancestors from `cwd` and following `.git` `gitdir:` pointers
/// and `<git_dir>/commondir` files without spawning any `git` subprocess.
pub fn resolve_git_dirs_from_fs(cwd: &Path) -> Option<GitDirs> {
    for dir in cwd.ancestors() {
        let dot_git = dir.join(".git");
        let git_dir = if dot_git.is_dir() {
            if !dot_git.join("HEAD").is_file() {
                continue;
            }
            dot_git
        } else if dot_git.is_file() {
            let raw = fs::read_to_string(&dot_git).ok()?;
            let rest = raw.trim().strip_prefix("gitdir:")?.trim();
            if rest.is_empty() {
                return None;
            }
            let resolved = resolve_relative_to(dir, rest);
            if !resolved.join("HEAD").is_file() {
                return None;
            }
            resolved
        } else {
            continue;
        };

        let common_dir = match fs::read_to_string(git_dir.join("commondir")) {
            Ok(raw) if !raw.trim().is_empty() => resolve_relative_to(&git_dir, raw.trim()),
            _ => git_dir.clone(),
        };

        return Some(GitDirs {
            git_dir,
            common_dir,
        });
    }
    None
}

fn is_valid_git_oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_safe_ref_name(ref_name: &str) -> bool {
    if ref_name.is_empty()
        || ref_name.starts_with('/')
        || ref_name.starts_with('\\')
        || ref_name.contains('\0')
    {
        return false;
    }
    Path::new(ref_name)
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
}

fn parse_packed_refs_oid(content: &str, target_ref: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('^') {
            continue;
        }
        if let Some((oid, name)) = trimmed.split_once(' ')
            && name.trim() == target_ref
            && is_valid_git_oid(oid)
        {
            return Some(oid.to_ascii_lowercase());
        }
    }
    None
}

fn resolve_ref_to_oid(dirs: &GitDirs, ref_name: &str, depth: usize) -> Option<String> {
    if depth >= 8 || !is_safe_ref_name(ref_name) {
        return None;
    }

    let loose_candidates = if dirs.common_dir != dirs.git_dir {
        [
            Some(dirs.git_dir.join(ref_name)),
            Some(dirs.common_dir.join(ref_name)),
        ]
    } else {
        [Some(dirs.git_dir.join(ref_name)), None]
    };

    for candidate in loose_candidates.into_iter().flatten() {
        if let Ok(raw) = fs::read_to_string(&candidate) {
            let trimmed = raw.trim();
            if let Some(rest) = trimmed.strip_prefix("ref:") {
                return resolve_ref_to_oid(dirs, rest.trim(), depth + 1);
            }
            if is_valid_git_oid(trimmed) {
                return Some(trimmed.to_ascii_lowercase());
            }
            return None;
        }
    }

    let packed = fs::read_to_string(dirs.common_dir.join("packed-refs")).ok()?;
    parse_packed_refs_oid(&packed, ref_name)
}

/// Reads `<git_dir>/HEAD`, loose refs under `<git_dir>` / `<common_dir>`, and
/// `<common_dir>/packed-refs` directly from disk with zero subprocess spawns.
///
/// Returns `(head_ref, head_sha)`:
/// - Symbolic ref (`ref: refs/heads/main`): `(Some("refs/heads/main"), resolved_sha)` where
///   `resolved_sha` is `None` for an unborn branch with no commits yet.
/// - Detached HEAD (`<hex-oid>`): `(None, Some(oid))`.
/// - Missing or unreadable `HEAD`: `(None, None)`.
pub fn read_git_head_and_ref(dirs: &GitDirs) -> (Option<String>, Option<String>) {
    let Ok(raw_head) = fs::read_to_string(dirs.git_dir.join("HEAD")) else {
        return (None, None);
    };
    let trimmed = raw_head.trim();
    if let Some(rest) = trimmed.strip_prefix("ref:") {
        let ref_name = rest.trim();
        if ref_name.is_empty() {
            return (None, None);
        }
        let sha = resolve_ref_to_oid(dirs, ref_name, 0);
        (Some(ref_name.to_string()), sha)
    } else if is_valid_git_oid(trimmed) {
        (None, Some(trimmed.to_ascii_lowercase()))
    } else {
        (None, None)
    }
}

fn read_git_head_and_ref_with_reftable_fallback(
    cwd: &Path,
    dirs: &GitDirs,
) -> (Option<String>, Option<String>) {
    let (head_ref, head_sha) = read_git_head_and_ref(dirs);
    if head_ref.as_deref() == Some("refs/heads/.invalid")
        && dirs.common_dir.join("reftable").is_dir()
    {
        return git_head_and_ref_reftable_fallback(cwd);
    }
    (head_ref, head_sha)
}

fn git_head_and_ref_reftable_fallback(cwd: &Path) -> (Option<String>, Option<String>) {
    let sym = Command::new("git")
        .args(["--no-optional-locks", "symbolic-ref", "--quiet", "HEAD"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());

    let head = Command::new("git")
        .args(["--no-optional-locks", "rev-parse", "--verify", "--quiet", "HEAD"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_ascii_lowercase())
        .filter(|s| is_valid_git_oid(s));

    (sym, head)
}

fn parse_git_log_parents_and_subject(raw: &str) -> (Vec<String>, Option<String>) {
    let line = raw.trim_end_matches(['\r', '\n']);
    if let Some((parents_part, subject_part)) = line.split_once('\x1f') {
        let parents = parents_part
            .split_ascii_whitespace()
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .collect();
        let subj = subject_part.trim();
        let subject = (!subj.is_empty()).then(|| subj.to_string());
        (parents, subject)
    } else {
        let subj = line.trim();
        let subject = (!subj.is_empty()).then(|| subj.to_string());
        (Vec::new(), subject)
    }
}

fn git_commit_parents_and_subject(cwd: &Path, head_oid: &str) -> (Vec<String>, Option<String>) {
    let mut cmd = Command::new("git");
    cmd.args(["--no-optional-locks", "log", "-1", "--pretty=%P%x1f%s"]);
    if is_valid_git_oid(head_oid) {
        cmd.arg(head_oid);
    }
    let Ok(out) = cmd
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return (Vec::new(), None);
    };
    if !out.status.success() {
        return (Vec::new(), None);
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    parse_git_log_parents_and_subject(&raw)
}

/// Returns `Some("")` for a clean working tree, `Some(porcelain)` for a dirty tree,
/// or `None` if executing `git status` failed.
pub fn git_status_fingerprint(cwd: &Path) -> Option<String> {
    let out = Command::new("git")
        .args(["--no-optional-locks", "status", "--porcelain"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn truncate(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const SHA_C: &str = "cccccccccccccccccccccccccccccccccccccccc";
    const SHA_D: &str = "dddddddddddddddddddddddddddddddddddddddd";
    const SHA_M: &str = "1111111111111111111111111111111111111111";

    #[test]
    fn c7_git_watcher_huge_cooldown_does_not_underflow_and_awards_first_diff_immediately() {
        let t0 = Instant::now();
        // A 24-hour cooldown would panic under `now - diff_cooldown` right after OS boot!
        let mut gw = GitWatcherState::with_cooldown(
            "claude".to_string(),
            Some(SHA_A.to_string()),
            Some(String::new()),
            t0,
            Duration::from_secs(86_400),
        );
        assert!(gw.last_diff_award.is_none());

        // Eligible immediately at `t0` with zero elapsed time.
        let ev1 = gw.observe(
            t0,
            Some(SHA_A.to_string()),
            Some(" M src/main.rs".to_string()),
            || None,
        );
        assert!(matches!(ev1, Some(e) if e.kind == TaskSignalKind::GitDiff));
        assert_eq!(gw.last_diff_award, Some(t0));

        // Second diff within the cooldown is suppressed.
        let ev2 = gw.observe(
            t0 + Duration::from_secs(10),
            Some(SHA_A.to_string()),
            Some(" M src/lib.rs".to_string()),
            || None,
        );
        assert!(ev2.is_none());
    }

    #[test]
    fn h19_direct_head_loose_ref_packed_refs_and_worktree_resolution() {
        let tmp = TempDir::new().unwrap();

        // 1. Standard repo with subdirectory, loose ref, packed-refs, and detached HEAD
        let repo = tmp.path().join("repo");
        let git_dir = repo.join(".git");
        let sub_dir = repo.join("src").join("nested");
        fs::create_dir_all(git_dir.join("refs").join("heads")).unwrap();
        fs::create_dir_all(&sub_dir).unwrap();

        // Unborn branch before first commit
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let dirs = resolve_git_dirs_from_fs(&sub_dir).expect("should resolve from subdir");
        assert_eq!(dirs.git_dir, git_dir);
        assert_eq!(dirs.common_dir, git_dir);
        assert_eq!(
            read_git_head_and_ref(&dirs),
            (Some("refs/heads/main".to_string()), None)
        );

        // Loose ref
        fs::write(git_dir.join("refs").join("heads").join("main"), format!("{SHA_A}\n")).unwrap();
        assert_eq!(
            read_git_head_and_ref(&dirs),
            (Some("refs/heads/main".to_string()), Some(SHA_A.to_string()))
        );

        // Packed ref fallback when loose ref is absent (also ignores comments and peeled `^` lines)
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/release/v1\n").unwrap();
        fs::write(
            git_dir.join("packed-refs"),
            format!(
                "# pack-refs with: peeled fully-peeled sorted\n\
                 {SHA_C} refs/tags/v1.0\n\
                 ^{SHA_D}\n\
                 {SHA_B} refs/heads/release/v1\n"
            ),
        )
        .unwrap();
        assert_eq!(
            read_git_head_and_ref(&dirs),
            (
                Some("refs/heads/release/v1".to_string()),
                Some(SHA_B.to_string())
            )
        );

        // Detached HEAD
        fs::write(git_dir.join("HEAD"), format!("{SHA_C}\n")).unwrap();
        assert_eq!(read_git_head_and_ref(&dirs), (None, Some(SHA_C.to_string())));

        // 2. Linked worktree with `.git` `gitdir:` file and `commondir` pointing back to main `.git`
        let wt_git_dir = git_dir.join("worktrees").join("wt1");
        let wt_dir = tmp.path().join("wt1");
        fs::create_dir_all(&wt_git_dir).unwrap();
        fs::create_dir_all(wt_dir.join("sub")).unwrap();
        fs::write(wt_dir.join(".git"), format!("gitdir: {}\n", wt_git_dir.display())).unwrap();
        fs::write(wt_git_dir.join("commondir"), "../..\n").unwrap();
        fs::write(wt_git_dir.join("HEAD"), "ref: refs/heads/release/v1\n").unwrap();

        let wt_dirs =
            resolve_git_dirs_from_fs(&wt_dir.join("sub")).expect("should resolve linked worktree");
        assert_eq!(wt_dirs.git_dir, wt_git_dir);
        assert_eq!(
            fs::canonicalize(&wt_dirs.common_dir).unwrap(),
            fs::canonicalize(&git_dir).unwrap()
        );
        // Reads `<wt_git_dir>/HEAD` and resolves `refs/heads/release/v1` via `<common_dir>/packed-refs`!
        assert_eq!(
            read_git_head_and_ref(&wt_dirs),
            (
                Some("refs/heads/release/v1".to_string()),
                Some(SHA_B.to_string())
            )
        );
    }

    #[test]
    fn m24_git_commit_summary_redacts_secrets_before_truncation() {
        let t0 = Instant::now();
        let mut gw = GitWatcherState::new(
            "claude".to_string(),
            Some(SHA_A.to_string()),
            Some(String::new()),
            t0,
        )
        .with_initial_ref(Some("refs/heads/main".to_string()));

        let ev = gw
            .observe_with_ref(
                t0 + Duration::from_secs(4),
                Some("refs/heads/main".to_string()),
                Some(SHA_B.to_string()),
                vec![SHA_A.to_string()],
                Some(String::new()),
                || Some("fix: rotate sk-proj-1234567890abcdef1234567890abcdef key".to_string()),
            )
            .expect("valid commit must emit GitCommit");

        assert_eq!(ev.kind, TaskSignalKind::GitCommit);
        assert!(
            !ev.summary.contains("sk-proj-1234567890"),
            "raw secret leaked into SignalEvent.summary: {}",
            ev.summary
        );
        assert!(
            ev.summary.contains("[redacted]"),
            "expected [redacted] in summary: {}",
            ev.summary
        );
        let subj = ev
            .task_update
            .as_ref()
            .and_then(|u| u.commit_subject.as_deref())
            .unwrap_or("");
        assert!(!subj.contains("sk-proj-1234567890"));

        // Secret straddling the 42-char truncation boundary must be redacted BEFORE truncating
        // so partial secret prefixes cannot survive truncation.
        let ev_boundary = gw
            .observe_with_ref(
                t0 + Duration::from_secs(8),
                Some("refs/heads/main".to_string()),
                Some(SHA_C.to_string()),
                vec![SHA_B.to_string()],
                Some(String::new()),
                || {
                    Some(
                        "feat: configure webhook endpoint with token=ghp_1234567890abcdef1234567890abcdef"
                            .to_string(),
                    )
                },
            )
            .expect("valid commit must emit GitCommit");
        assert!(
            !ev_boundary.summary.contains("ghp_"),
            "partial secret survived truncation in summary: {}",
            ev_boundary.summary
        );
    }

    #[test]
    fn h19_real_git_repo_subdir_packed_refs_worktree_and_no_optional_locks() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("real_repo");
        fs::create_dir_all(&repo).unwrap();

        let run_git = |dir: &Path, args: &[&str]| -> String {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_AUTHOR_NAME", "Ash")
                .env("GIT_AUTHOR_EMAIL", "ash@pallet.town")
                .env("GIT_COMMITTER_NAME", "Ash")
                .env("GIT_COMMITTER_EMAIL", "ash@pallet.town")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };

        run_git(&repo, &["init", "-q"]);
        let sub = repo.join("a").join("b");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("file.txt"), "hello\n").unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "Initial commit"]);

        let expected_sha = run_git(&repo, &["rev-parse", "HEAD"]);
        let expected_ref = run_git(&repo, &["symbolic-ref", "HEAD"]);

        let dirs = resolve_git_dirs(&sub).expect("resolve_git_dirs from nested subdir");
        assert_eq!(
            read_git_head_and_ref(&dirs),
            (Some(expected_ref.clone()), Some(expected_sha.clone()))
        );
        assert_eq!(git_status_fingerprint(&sub).as_deref(), Some(""));

        // Pack all refs (deletes loose ref file); direct reader must resolve via packed-refs!
        run_git(&repo, &["pack-refs", "--all"]);
        assert_eq!(
            read_git_head_and_ref(&dirs),
            (Some(expected_ref), Some(expected_sha.clone()))
        );

        // Linked worktree resolves via `<git_dir>/HEAD` + `<common_dir>/refs/...` / `packed-refs`
        let wt = tmp.path().join("linked_wt");
        run_git(
            &repo,
            &["worktree", "add", "-q", "-b", "wt-branch", wt.to_str().unwrap()],
        );
        let wt_dirs = resolve_git_dirs(&wt).expect("resolve_git_dirs from linked worktree");
        assert_ne!(wt_dirs.git_dir, wt_dirs.common_dir);
        assert_eq!(
            read_git_head_and_ref(&wt_dirs),
            (
                Some("refs/heads/wt-branch".to_string()),
                Some(expected_sha.clone())
            )
        );

        // Dirty status works cleanly with `--no-optional-locks`
        fs::write(wt.join("dirty.txt"), "change\n").unwrap();
        assert!(
            git_status_fingerprint(&wt)
                .as_deref()
                .is_some_and(|s| s.contains("dirty.txt"))
        );

        // Commit parents + subject parser works end-to-end on real commit
        let (parents, subj) = git_commit_parents_and_subject(&repo, &expected_sha);
        assert!(parents.is_empty(), "root commit has no parents");
        assert_eq!(subj.as_deref(), Some("Initial commit"));
        assert_eq!(
            diff_key(Some(&sub), "M file"),
            diff_key(Some(&repo), "M file")
        );
        assert_ne!(
            diff_key(Some(&wt), "M file"),
            diff_key(Some(&repo), "M file")
        );

        let (branch, head) = read_git_head_and_ref(&dirs);
        let mut watcher =
            GitWatcherState::new("claude".into(), head, Some(String::new()), Instant::now())
                .with_initial_ref(branch);
        let poll = |state: &mut GitWatcherState| {
            let (branch, head) = read_git_head_and_ref(&dirs);
            poll_changes(state, &repo, branch, head, Some(String::new()))
        };
        for message in ["one", "two"] {
            run_git(&repo, &["commit", "--allow-empty", "-qm", message]);
        }
        let events = poll(&mut watcher);
        assert_eq!(events.len(), 2);
        assert!(events[0].summary.contains("one") && events[1].summary.contains("two"));
        let tip = run_git(&repo, &["rev-parse", "HEAD"]);
        run_git(&repo, &["reset", "--hard", &expected_sha]);
        assert!(poll(&mut watcher).is_empty());
        run_git(&repo, &["merge", "--ff-only", &tip]);
        assert!(poll(&mut watcher).is_empty());
        run_git(&wt, &["commit", "--allow-empty", "-qm", "other"]);
        run_git(&repo, &["merge", "--no-ff", "wt-branch", "-m", "join"]);
        assert_eq!(poll(&mut watcher).len(), 1);
    }

    #[test]
    fn m25_branch_switch_and_reset_suppressed_while_merge_and_root_commits_allowed() {
        let t0 = Instant::now();

        // 1. Initial root commit (`prev_head == None`, `cur_parents == []`) is ALLOWED.
        let mut root_gw = GitWatcherState::new("claude".to_string(), None, Some(String::new()), t0)
            .with_initial_ref(Some("refs/heads/main".to_string()));
        let ev_root = root_gw
            .observe_with_ref(
                t0 + Duration::from_secs(4),
                Some("refs/heads/main".to_string()),
                Some(SHA_A.to_string()),
                vec![],
                Some(String::new()),
                || Some("chore: initial root commit".to_string()),
            )
            .expect("initial root commit must be allowed");
        assert_eq!(ev_root.kind, TaskSignalKind::GitCommit);
        assert_eq!(ev_root.summary, "Commit: chore: initial root commit");

        // 1b. Initial root commit is also allowed when constructed without `with_initial_ref`.
        let mut unseeded_gw =
            GitWatcherState::new("claude".to_string(), None, Some(String::new()), t0);
        let ev_unseeded_root = unseeded_gw.observe_with_ref(
            t0 + Duration::from_secs(4),
            Some("refs/heads/main".to_string()),
            Some(SHA_A.to_string()),
            vec![],
            Some(String::new()),
            || Some("Initial commit".to_string()),
        );
        assert!(matches!(ev_unseeded_root, Some(e) if e.kind == TaskSignalKind::GitCommit));

        // 2. Branch switch (`cur_ref != prev_ref`) is SUPPRESSED, even if parent matches prev_head.
        let ev_switch = root_gw.observe_with_ref(
            t0 + Duration::from_secs(8),
            Some("refs/heads/feat".to_string()),
            Some(SHA_B.to_string()),
            vec![SHA_A.to_string()],
            Some(String::new()),
            || Some("feat: existing branch commit".to_string()),
        );
        assert!(ev_switch.is_none(), "branch switch must not emit GitCommit");
        assert_eq!(root_gw.last_ref(), Some("refs/heads/feat"));
        assert_eq!(root_gw.last_head(), Some(SHA_B));

        // 3. Normal commit on `feat` (`SHA_B -> SHA_C`) is ALLOWED.
        let ev_commit = root_gw
            .observe_with_ref(
                t0 + Duration::from_secs(12),
                Some("refs/heads/feat".to_string()),
                Some(SHA_C.to_string()),
                vec![SHA_B.to_string()],
                Some(String::new()),
                || Some("feat: real commit".to_string()),
            )
            .expect("normal commit on current branch must emit GitCommit");
        assert_eq!(ev_commit.kind, TaskSignalKind::GitCommit);

        // 4. Reset back to previously seen SHA (`SHA_B`) is SUPPRESSED.
        let ev_reset_seen = root_gw.observe_with_ref(
            t0 + Duration::from_secs(16),
            Some("refs/heads/feat".to_string()),
            Some(SHA_B.to_string()),
            vec![SHA_A.to_string()],
            Some(String::new()),
            || Some("feat: existing branch commit".to_string()),
        );
        assert!(ev_reset_seen.is_none(), "reset to seen SHA must be suppressed");

        // 5. Reset to unseen ancestor (`SHA_D`, whose parent does NOT include `SHA_B`) is SUPPRESSED.
        let ev_reset_unseen = root_gw.observe_with_ref(
            t0 + Duration::from_secs(20),
            Some("refs/heads/feat".to_string()),
            Some(SHA_D.to_string()),
            vec!["9999999999999999999999999999999999999999".to_string()],
            Some(String::new()),
            || Some("old unseen ancestor".to_string()),
        );
        assert!(
            ev_reset_unseen.is_none(),
            "reset to unseen non-descendant SHA must be suppressed"
        );

        // 6. Merge commit (`%P` has two parents, one of which matches `prev_head == SHA_D`) is ALLOWED.
        let ev_merge = root_gw
            .observe_with_ref(
                t0 + Duration::from_secs(24),
                Some("refs/heads/feat".to_string()),
                Some(SHA_M.to_string()),
                vec![SHA_A.to_string(), SHA_D.to_string()],
                Some(String::new()),
                || Some("Merge branch 'main' into feat".to_string()),
            )
            .expect("merge commit whose parents contain prev_head must be allowed");
        assert_eq!(ev_merge.kind, TaskSignalKind::GitCommit);
        assert_eq!(ev_merge.event_key.as_deref(), Some(&format!("git:commit:{SHA_M}")[..]));

        // 6b. `git checkout -b new-branch` at the SAME HEAD SHA updates `last_ref` so the
        // subsequent commit on `new-branch` is NOT falsely suppressed.
        let ev_same_sha_branch = root_gw.observe_with_ref(
            t0 + Duration::from_secs(26),
            Some("refs/heads/new-branch".to_string()),
            Some(SHA_M.to_string()),
            vec![],
            Some(String::new()),
            || None,
        );
        assert!(ev_same_sha_branch.is_none());
        assert_eq!(root_gw.last_ref(), Some("refs/heads/new-branch"));

        let sha_n = "2222222222222222222222222222222222222222";
        let ev_on_new_branch = root_gw
            .observe_with_ref(
                t0 + Duration::from_secs(28),
                Some("refs/heads/new-branch".to_string()),
                Some(sha_n.to_string()),
                vec![SHA_M.to_string()],
                Some(String::new()),
                || Some("feat: first commit on new branch".to_string()),
            )
            .expect("commit on newly branched ref after observing ref move must be allowed");
        assert_eq!(ev_on_new_branch.kind, TaskSignalKind::GitCommit);

        // 7. Verify `parse_git_log_parents_and_subject` parses multi-parent merges and root commits.
        let (parents, subj) =
            parse_git_log_parents_and_subject(&format!("{SHA_A} {SHA_D}\x1fMerge main\n"));
        assert_eq!(parents, vec![SHA_A.to_string(), SHA_D.to_string()]);
        assert_eq!(subj.as_deref(), Some("Merge main"));

        let (root_parents, root_subj) = parse_git_log_parents_and_subject("\x1fInitial commit\n");
        assert!(root_parents.is_empty());
        assert_eq!(root_subj.as_deref(), Some("Initial commit"));

        // 8. Verify `seen_heads` stays bounded <= 128 across >128 commits.
        for i in 0..160u32 {
            let prev = root_gw.last_head().unwrap().to_string();
            let next = format!("{i:040x}");
            let ev = root_gw.observe_with_ref(
                t0 + Duration::from_secs(30 + u64::from(i)),
                Some("refs/heads/new-branch".to_string()),
                Some(next),
                vec![prev],
                Some(String::new()),
                || Some(format!("commit #{i}")),
            );
            assert!(matches!(ev, Some(e) if e.kind == TaskSignalKind::GitCommit));
            assert!(root_gw.seen_heads.len() <= MAX_SEEN_HEADS);
        }
        assert_eq!(root_gw.seen_heads.len(), MAX_SEEN_HEADS);
    }

    #[test]
    fn m25_reset_to_unseen_root_commit_suppressed_while_initial_root_allowed() {
        let t0 = Instant::now();

        // 1. Resetting from an existing HEAD (`Some("abc")`) back to an unseen 0-parent root
        // commit (or encountering a transient `git log` failure returning `cur_parents == []`)
        // MUST be suppressed and award zero `GitCommit` EXP, while updating tracked HEAD.
        let mut reset_gw = GitWatcherState::new(
            "claude".to_string(),
            Some("abc".to_string()),
            Some(String::new()),
            t0,
        )
        .with_initial_ref(Some("refs/heads/main".to_string()));
        let ev_reset_root = reset_gw.observe_with_ref(
            t0 + Duration::from_secs(4),
            Some("refs/heads/main".to_string()),
            Some("unseen_root".to_string()),
            vec![],
            Some(String::new()),
            || Some("Initial commit".to_string()),
        );
        assert!(
            ev_reset_root.is_none(),
            "reset to unseen 0-parent root commit must be suppressed"
        );
        assert_eq!(reset_gw.last_head(), Some("unseen_root"));
        assert!(reset_gw.seen_heads.contains("unseen_root"));

        // 2. Genuine initial root commit (`prev_head == None`, `cur_parents == []`) is ALLOWED.
        let mut init_gw = GitWatcherState::new("claude".to_string(), None, Some(String::new()), t0)
            .with_initial_ref(Some("refs/heads/main".to_string()));
        let ev_init_root = init_gw
            .observe_with_ref(
                t0 + Duration::from_secs(4),
                Some("refs/heads/main".to_string()),
                Some("root".to_string()),
                vec![],
                Some(String::new()),
                || Some("Initial commit".to_string()),
            )
            .expect("genuine initial root commit must be allowed");
        assert_eq!(ev_init_root.kind, TaskSignalKind::GitCommit);
        assert_eq!(ev_init_root.event_key.as_deref(), Some("git:commit:root"));
    }
}
