use crate::game::TaskSignalKind;
use crate::signals::task_context::{
    TaskPhase, TaskUpdate, extract_ticket, sanitize_commit_subject,
};
use crate::signals::{SignalEvent, SignalSource};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

pub const GIT_DIFF_COOLDOWN: Duration = Duration::from_secs(90);

/// Stateful Git HEAD and working-tree diff tracker.
/// Distinguishes failed `git` commands (`None`) from a clean working tree (`Some("")`)
/// and updates `last_status` on transitions back to clean so `dirty -> clean -> identical dirty`
/// detects the second change reliably.
pub struct GitWatcherState {
    provider: String,
    cwd: Option<PathBuf>,
    last_head: Option<String>,
    last_status: Option<String>,
    last_diff_award: Instant,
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

    pub fn with_cooldown(
        provider: String,
        initial_head: Option<String>,
        initial_status: Option<String>,
        now: Instant,
        diff_cooldown: Duration,
    ) -> Self {
        Self {
            provider,
            cwd: None,
            last_head: initial_head,
            last_status: initial_status,
            last_diff_award: now - diff_cooldown.saturating_add(Duration::from_secs(1)),
            diff_cooldown,
        }
    }

    /// Evaluates one poll observation `(cur_head, cur_status, subject_fn)`.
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
        if let Some(head) = cur_head
            && self.last_head.as_deref() != Some(head.as_str())
        {
            self.last_head = Some(head.clone());
            if let Some(st) = cur_status {
                self.last_status = Some(st);
            }
            let msg = subject_fn().unwrap_or_else(|| "New git commit".to_string());
            let short = truncate(&msg, 42);
            let ticket = extract_ticket(&msg, None);
            let commit_subject = sanitize_commit_subject(&msg, ticket.as_deref());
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

        if now.duration_since(self.last_diff_award) >= self.diff_cooldown {
            self.last_diff_award = now;
            return Some(SignalEvent {
                provider: self.provider.clone(),
                kind: TaskSignalKind::GitDiff,
                summary: "Code changes detected".to_string(),
                source: SignalSource::Git,
                event_key: None,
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
}

/// Spawns a lightweight background thread watching the active Git repo for new commits and diffs.
pub fn spawn_git_watcher(
    cwd: PathBuf,
    provider: String,
    tx: Sender<SignalEvent>,
    stop: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        if !is_git_repo(&cwd) {
            return;
        }
        let mut state = GitWatcherState::new(
            provider,
            git_head(&cwd),
            git_status_fingerprint(&cwd),
            Instant::now(),
        )
        .with_cwd(cwd.clone());

        while !stop.load(Ordering::Relaxed) {
            for _ in 0..8 {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(500));
            }

            let cur_head = git_head(&cwd);
            let cur_status = git_status_fingerprint(&cwd);
            if let Some(ev) = state.observe(Instant::now(), cur_head, cur_status, || {
                git_last_subject(&cwd)
            }) && tx.send(ev).is_err()
            {
                return;
            }
        }
    });
}

fn is_git_repo(cwd: &Path) -> bool {
    Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(cwd)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn git_head(cwd: &Path) -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(cwd)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git_last_subject(cwd: &Path) -> Option<String> {
    let out = Command::new("git")
        .args(["log", "-1", "--pretty=%s"])
        .current_dir(cwd)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Returns `Some("")` for a clean working tree, `Some(porcelain)` for a dirty tree,
/// or `None` if executing `git status` failed.
pub fn git_status_fingerprint(cwd: &Path) -> Option<String> {
    let out = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(cwd)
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
