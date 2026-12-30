use crate::game::TaskSignalKind;
use crate::signals::adapters::{parse_log_line_details, parse_log_line_from_map};
use crate::signals::task_context::{
    RUNNING_SESSION_TTL, TaskPhase, TaskUpdate, ToolAction, classify_snag, classify_tool_call,
    extract_ticket, extract_topic, unwrap_user_prompt,
};
use crate::signals::{SignalEvent, SignalSource};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Maximum number of concurrently active session files tailed per provider.
pub const MAX_ACTIVE_FILES: usize = 16;
/// Maximum retained bytes for an incomplete trailing JSONL record before skipping to next newline.
pub const MAX_PARTIAL_LINE_BYTES: usize = 256 * 1024;
/// Maximum bytes read from a single JSONL file per poll tick.
const MAX_READ_BYTES_PER_POLL: usize = 512 * 1024;
/// Bounded tail window scanned once at startup for recently modified JSONL files to backfill
/// the active session's topic and current phase without replaying EXP.
const MAX_BACKFILL_TAIL_BYTES: u64 = 256 * 1024;
/// Bounded head window peeked at startup only if a long active JSONL's tail lacked `Starting`.
const MAX_BACKFILL_HEAD_BYTES: usize = 64 * 1024;
/// Maximum whole-file Gemini `.json` size loaded into memory (8 MiB).
pub const MAX_GEMINI_JSON_BYTES: u64 = 8 * 1024 * 1024;
/// Entry count threshold above which `SessionCooldownFilter` prunes expired keys.
const COOLDOWN_PRUNE_THRESHOLD: usize = 64;
/// Initial tree reconciliation backoff when no watched directory mtimes change.
pub const RECONCILE_MIN_BACKOFF: Duration = Duration::from_secs(10);
/// Maximum tree reconciliation backoff in steady idle state.
pub const RECONCILE_MAX_BACKOFF: Duration = Duration::from_secs(60);

/// Privacy-safe counters for log discovery & tailing (never persists paths or transcript contents).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LogTailMetrics {
    pub dir_visits: usize,
    pub file_stats: usize,
    pub file_reads: usize,
    pub reconcile_walks: usize,
    pub bytes_read: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    created_ns: u128,
    #[cfg(not(unix))]
    path_hash: u64,
}

impl FileIdentity {
    fn from_meta(path: &Path, meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let _ = path;
            Self {
                dev: meta.dev(),
                ino: meta.ino(),
            }
        }
        #[cfg(not(unix))]
        {
            let created_ns = meta
                .created()
                .ok()
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            Self {
                created_ns,
                path_hash: fnv1a_64(path.to_string_lossy().as_bytes()),
            }
        }
    }

    fn opaque_hex(&self) -> String {
        #[cfg(unix)]
        {
            format!("{:016x}{:016x}", self.dev, self.ino)
        }
        #[cfg(not(unix))]
        {
            format!("{:016x}{:016x}", self.path_hash, self.created_ns as u64)
        }
    }
}

struct TrackedFile {
    identity: FileIdentity,
    canonical_session_id: Option<String>,
    is_whole_json: bool,
    prefix_hash: Option<u64>,
    offset: u64,
    partial_buf: Vec<u8>,
    skip_until_newline: bool,
    whole_json_mtime: Option<SystemTime>,
    whole_json_len: u64,
    whole_json_counts: Option<GeminiJsonBaseline>,
    file_mtime: SystemTime,
    last_mtime: Option<SystemTime>,
    last_activity: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GeminiJsonBaseline {
    turns: usize,
    tools: usize,
    user_msgs: usize,
    errors: usize,
}

/// Read-only task snapshot backfilled from a recently modified transcript file at seed time
/// (never awards EXP or emits speech; `age` preserves the file's real modification time).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeededTask {
    pub update: TaskUpdate,
    pub age: Duration,
}

#[derive(Debug, Clone)]
struct GeminiJsonSnapshot {
    baseline: GeminiJsonBaseline,
    session_id: Option<String>,
    latest_user_prompt: Option<String>,
    latest_tool_action: Option<(ToolAction, Option<PathBuf>)>,
    latest_error_text: Option<String>,
    latest_phase: Option<TaskPhase>,
}

#[derive(Debug)]
pub enum LogUpdate {
    Signal(SignalEvent),
    Task(TaskUpdate),
}

impl LogUpdate {
    pub fn apply_cooldown(self, filter: &mut SessionCooldownFilter, now: Instant) -> Option<Self> {
        match self {
            Self::Signal(ev) if !filter.allow(&ev, now) => ev.task_update.map(Self::Task),
            update => Some(update),
        }
    }
}

/// Shared incremental file-tail state machine used by both CLI adapters and the GUI connector daemon.
///
/// Guarantees:
/// - Performs zero disk access when disabled; re-enabling seeds at EOF / current valid JSON baseline.
/// - Tracks multiple concurrently active files per provider by file identity.
/// - Retains incomplete trailing JSONL bytes across polls with a strict byte cap (`MAX_PARTIAL_LINE_BYTES`).
/// - Handles file truncation and log rotation explicitly (identity, size, and header-prefix checks).
/// - For whole-file JSON (Gemini), advances baseline only after a complete valid `serde_json` parse.
/// - Uses directory mtime monitoring + exponential reconciliation backoff to avoid full-tree scans while idle.
pub struct ProviderLogTracker {
    pub provider_id: String,
    pub adapter_key: &'static str,
    roots: Vec<PathBuf>,
    enabled: bool,
    seeded: bool,
    tracked: HashMap<PathBuf, TrackedFile>,
    // Cold JSONL files need only their original EOF until an append is observed.
    cold: HashMap<PathBuf, (SystemTime, u64)>,
    parked: HashMap<PathBuf, TrackedFile>,
    pending: std::collections::VecDeque<PathBuf>,
    queued: HashSet<PathBuf>,
    watched_dirs: HashMap<PathBuf, Option<SystemTime>>,
    pending_seeds: Vec<SeededTask>,
    reconcile_backoff: Duration,
    last_reconcile: Instant,
    pub metrics: LogTailMetrics,
}

impl ProviderLogTracker {
    pub fn new(
        provider_id: impl Into<String>,
        adapter_key: &'static str,
        roots: Vec<PathBuf>,
        now: Instant,
    ) -> Self {
        Self {
            provider_id: provider_id.into(),
            adapter_key,
            roots,
            enabled: false,
            seeded: false,
            tracked: HashMap::new(),
            cold: HashMap::new(),
            parked: HashMap::new(),
            pending: Default::default(),
            queued: HashSet::new(),
            watched_dirs: HashMap::new(),
            pending_seeds: Vec::new(),
            reconcile_backoff: RECONCILE_MIN_BACKOFF,
            last_reconcile: now,
            metrics: LogTailMetrics::default(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Drains read-only task snapshots backfilled from recently modified transcripts at seed time.
    pub fn take_seeded_tasks(&mut self) -> Vec<SeededTask> {
        std::mem::take(&mut self.pending_seeds)
    }

    /// Enables or disables tracking for this provider.
    /// Disabling clears tracked state so zero disk access occurs while disabled.
    /// Re-enabling triggers a fresh EOF seed on the next poll so events while disabled do not replay.
    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled == enabled {
            return;
        }
        self.enabled = enabled;
        self.seeded = false;
        self.tracked.clear();
        self.parked.clear();
        self.pending.clear();
        self.queued.clear();
        self.cold.clear();
        self.watched_dirs.clear();
        self.pending_seeds.clear();
        self.reconcile_backoff = RECONCILE_MIN_BACKOFF;
    }

    /// Updates roots if configuration/platform paths changed.
    pub fn set_roots(&mut self, roots: Vec<PathBuf>) {
        if self.roots != roots {
            self.roots = roots;
            self.seeded = false;
            self.tracked.clear();
            self.parked.clear();
            self.pending.clear();
            self.queued.clear();
            self.cold.clear();
            self.watched_dirs.clear();
            self.pending_seeds.clear();
            self.reconcile_backoff = RECONCILE_MIN_BACKOFF;
        }
    }

    /// Polls enabled roots incrementally and returns newly observed signal events.
    pub fn poll(&mut self, now: Instant) -> Vec<SignalEvent> {
        self.poll_with_tasks(now, None).0
    }

    /// Polls enabled roots incrementally and returns both EXP-eligible `SignalEvent`s
    /// (with attached `TaskUpdate`s) and standalone non-EXP `TaskUpdate`s (`Starting`, `HitSnag`).
    pub fn poll_with_tasks(
        &mut self,
        now: Instant,
        custom_ticket_pattern: Option<&str>,
    ) -> (Vec<SignalEvent>, Vec<TaskUpdate>) {
        let mut events = Vec::new();
        let mut tasks = Vec::new();
        for update in self.poll_ordered(now, custom_ticket_pattern) {
            match update {
                LogUpdate::Signal(event) => events.push(event),
                LogUpdate::Task(task) => tasks.push(task),
            }
        }
        (events, tasks)
    }

    pub fn poll_ordered(
        &mut self,
        now: Instant,
        custom_ticket_pattern: Option<&str>,
    ) -> Vec<LogUpdate> {
        if !self.enabled {
            return Vec::new();
        }

        if !self.seeded {
            self.seed_all(now, custom_ticket_pattern);
            return Vec::new();
        }

        // 1. Cheap directory mtime check: only scan directories whose mtime actually changed,
        //    and prune deleted directories so we never stat them forever.
        let mut changed_dirs = Vec::new();
        let watched_keys: Vec<PathBuf> = self.watched_dirs.keys().cloned().collect();
        for dir in watched_keys {
            self.metrics.file_stats += 1;
            let cur_mtime = fs::metadata(&dir).and_then(|m| m.modified()).ok();
            let prev_mtime = self.watched_dirs.get(&dir).copied().flatten();
            if cur_mtime.is_none() {
                self.watched_dirs.remove(&dir);
            } else if cur_mtime != prev_mtime {
                self.watched_dirs.insert(dir.clone(), cur_mtime);
                changed_dirs.push(dir);
            }
        }
        // Also check direct root files (e.g. ~/.codex/history.jsonl) or roots that newly appeared
        for root in self.roots.clone() {
            if !self.watched_dirs.contains_key(&root) && !self.tracked.contains_key(&root) {
                self.metrics.file_stats += 1;
                if let Ok(meta) = fs::metadata(&root) {
                    if meta.is_dir() {
                        self.watched_dirs.insert(root.clone(), meta.modified().ok());
                        changed_dirs.push(root);
                    } else if meta.is_file() && is_target_log_file(&root, self.adapter_key) {
                        self.schedule_file(root, &meta, SystemTime::now());
                    }
                }
            }
        }

        let mut discovered_any = false;
        for dir in changed_dirs {
            let depth = dir_depth_from_roots(&self.roots, &dir);
            if self.scan_single_dir(&dir, depth) {
                discovered_any = true;
            }
        }

        if discovered_any {
            self.reconcile_backoff = RECONCILE_MIN_BACKOFF;
            self.last_reconcile = now;
        } else if now.duration_since(self.last_reconcile) >= self.reconcile_backoff {
            // Low-frequency bounded reconciliation with exponential backoff (10s -> 20s -> 40s -> 60s)
            self.last_reconcile = now;
            self.metrics.reconcile_walks += 1;
            let found_new = self.reconcile_tree();
            if found_new {
                self.reconcile_backoff = RECONCILE_MIN_BACKOFF;
            } else {
                self.reconcile_backoff = (self.reconcile_backoff * 2).min(RECONCILE_MAX_BACKOFF);
            }
        }

        // Open at most one batch per tick. A burst can outlive the freshness window.
        for _ in 0..MAX_ACTIVE_FILES {
            let Some(path) = self.pending.pop_front() else {
                break;
            };
            self.queued.remove(&path);
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            if let Some(file) = self.parked.remove(&path) {
                self.tracked.insert(path, file);
                continue;
            }
            let baseline = self.cold.remove(&path);
            let whole = is_whole_json_file(&path);
            self.register_discovered_file(
                path.clone(),
                &meta,
                whole && baseline.is_some(),
                now,
                custom_ticket_pattern,
            );
            if !whole
                && let Some((_, len)) = baseline
                && let Some(tf) = self.tracked.get_mut(&path)
            {
                tf.offset = len;
            }
        }

        // 2. Poll all tracked active files incrementally
        let mut events = Vec::new();
        let tracked_paths: Vec<PathBuf> = self.tracked.keys().cloned().collect();
        let mut missing_paths = Vec::new();

        for path in tracked_paths {
            self.metrics.file_stats += 1;
            let Ok(meta) = fs::metadata(&path) else {
                missing_paths.push(path);
                continue;
            };
            if let Some(tf) = self.tracked.get_mut(&path) {
                if tf.is_whole_json {
                    Self::poll_whole_json_file(
                        &self.provider_id,
                        self.adapter_key,
                        &path,
                        &meta,
                        tf,
                        now,
                        custom_ticket_pattern,
                        &mut self.metrics,
                        &mut events,
                    );
                } else {
                    Self::poll_jsonl_file(
                        &self.provider_id,
                        self.adapter_key,
                        &path,
                        &meta,
                        tf,
                        now,
                        custom_ticket_pattern,
                        &mut self.metrics,
                        &mut events,
                    );
                }
            }
        }

        for p in missing_paths {
            self.tracked.remove(&p);
        }
        self.evict_excess_tracked();

        events
    }

    fn seed_all(&mut self, now: Instant, custom_ticket_pattern: Option<&str>) {
        self.tracked.clear();
        self.watched_dirs.clear();
        self.pending_seeds.clear();

        let mut candidates: Vec<(SystemTime, PathBuf, fs::Metadata)> = Vec::new();
        for root in self.roots.clone() {
            self.metrics.file_stats += 1;
            let Ok(meta) = fs::metadata(&root) else {
                continue;
            };
            if meta.is_file() {
                if is_target_log_file(&root, self.adapter_key) {
                    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                    candidates.push((mtime, root, meta));
                }
            } else if meta.is_dir() {
                self.walk_for_candidates(&root, 0, &mut candidates);
            }
        }

        // Keep the top MAX_ACTIVE_FILES most recently modified files seeded at EOF / baseline.
        candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (mtime, path, meta) in candidates.drain(MAX_ACTIVE_FILES.min(candidates.len())..) {
            self.cold.insert(path, (mtime, meta.len()));
        }
        for (_, path, meta) in candidates {
            self.register_discovered_file(path, &meta, true, now, custom_ticket_pattern);
        }

        self.seeded = true;
        self.last_reconcile = now;
        self.reconcile_backoff = RECONCILE_MIN_BACKOFF;
    }

    fn walk_for_candidates(
        &mut self,
        dir: &Path,
        depth: usize,
        candidates: &mut Vec<(SystemTime, PathBuf, fs::Metadata)>,
    ) {
        if depth > 4 {
            return;
        }
        let mtime = fs::metadata(dir).and_then(|m| m.modified()).ok();
        self.watched_dirs.insert(dir.to_path_buf(), mtime);
        self.metrics.dir_visits += 1;
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let is_symlink = entry.file_type().is_ok_and(|ft| ft.is_symlink());
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                if is_symlink || is_ignored_provider_dir(&path, self.adapter_key) {
                    continue;
                }
                self.walk_for_candidates(&path, depth + 1, candidates);
            } else if is_target_log_file(&path, self.adapter_key) {
                let fmtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                candidates.push((fmtime, path, meta));
            }
        }
    }

    fn scan_single_dir(&mut self, dir: &Path, depth: usize) -> bool {
        if depth > 4 {
            return false;
        }
        self.metrics.dir_visits += 1;
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        let now_sys = SystemTime::now();
        let mut found_new = false;
        for entry in entries.flatten() {
            let is_symlink = entry.file_type().is_ok_and(|ft| ft.is_symlink());
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                if is_symlink || depth >= 4 || is_ignored_provider_dir(&path, self.adapter_key) {
                    continue;
                }
                if !self.watched_dirs.contains_key(&path) {
                    let dmtime = meta.modified().ok();
                    self.watched_dirs.insert(path.clone(), dmtime);
                    if self.scan_single_dir(&path, depth + 1) {
                        found_new = true;
                    }
                }
            } else if is_target_log_file(&path, self.adapter_key) && !self.tracked.contains_key(&path)
            {
                found_new |= self.schedule_file(path, &meta, now_sys);
            }
        }
        found_new
    }

    fn reconcile_tree(&mut self) -> bool {
        let mut candidates: Vec<(SystemTime, PathBuf, fs::Metadata)> = Vec::new();
        for root in self.roots.clone() {
            self.metrics.file_stats += 1;
            let Ok(meta) = fs::metadata(&root) else {
                continue;
            };
            if meta.is_file() {
                if is_target_log_file(&root, self.adapter_key) && !self.tracked.contains_key(&root) {
                    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                    candidates.push((mtime, root, meta));
                }
            } else if meta.is_dir() {
                self.walk_for_candidates(&root, 0, &mut candidates);
            }
        }

        let now_sys = SystemTime::now();
        let mut found_new = false;
        for (_, path, meta) in candidates {
            found_new |= self.schedule_file(path, &meta, now_sys);
        }
        found_new
    }

    fn schedule_file(&mut self, path: PathBuf, meta: &fs::Metadata, now: SystemTime) -> bool {
        if self.tracked.contains_key(&path) || self.queued.contains(&path) {
            return false;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if let Some(file) = self.parked.get(&path) {
            let len = if file.is_whole_json {
                file.whole_json_len
            } else {
                file.offset
            };
            if file.file_mtime == modified && len == meta.len() {
                return false;
            }
        } else if let Some(previous) = self.cold.get(&path) {
            if *previous == (modified, meta.len()) {
                return false;
            }
        } else if !is_fresh_file(modified, now) {
            self.cold.insert(path, (modified, meta.len()));
            return false;
        }
        self.queued.insert(path.clone());
        self.pending.push_back(path);
        true
    }

    fn register_discovered_file(
        &mut self,
        path: PathBuf,
        meta: &fs::Metadata,
        seed_at_eof: bool,
        now: Instant,
        custom_ticket_pattern: Option<&str>,
    ) {
        let identity = FileIdentity::from_meta(&path, meta);
        let file_mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let recent_seed_age = if seed_at_eof {
            SystemTime::now()
                .duration_since(file_mtime)
                .ok()
                .filter(|&age| age <= RUNNING_SESSION_TTL)
        } else {
            None
        };
        let mut canonical_session_id = initial_canonical_session_id(&path, self.adapter_key);
        let whole_json = is_whole_json_file(&path);

        let (offset, prefix_hash, whole_json_mtime, whole_json_len, whole_json_counts, last_mtime) =
            if whole_json {
                if seed_at_eof {
                    let mtime = meta.modified().ok();
                    let len = meta.len();
                    let snap = read_and_parse_gemini_json(&path, &mut self.metrics);
                    if let Some(s) = snap {
                        if let Some(ref sid) = s.session_id {
                            canonical_session_id = Some(sid.clone());
                        }
                        if let Some(age) = recent_seed_age
                            && let Some(seeded) = build_seeded_gemini_task(
                                &self.provider_id,
                                canonical_session_id.as_deref(),
                                &s,
                                age,
                                custom_ticket_pattern,
                            )
                        {
                            self.pending_seeds.push(seeded);
                        }
                        (0, None, mtime, len, Some(s.baseline), None)
                    } else {
                        // Partial/corrupt/oversized JSON at seed time: leave baseline unset so next valid parse establishes it.
                        (0, None, None, 0, None, None)
                    }
                } else {
                    (
                        0,
                        None,
                        None,
                        0,
                        Some(GeminiJsonBaseline {
                            turns: 0,
                            tools: 0,
                            user_msgs: 0,
                            errors: 0,
                        }),
                        None,
                    )
                }
            } else if seed_at_eof {
                let len = meta.len();
                let prefix = if len >= 64 {
                    read_prefix_hash(&path, &mut self.metrics)
                } else {
                    None
                };
                if let Some(age) = recent_seed_age
                    && len > 0
                    && !is_codex_history_path(&path)
                {
                    let (backfilled_sid, seeded_opt) = backfill_recent_jsonl_task(
                        &self.provider_id,
                        self.adapter_key,
                        &path,
                        len,
                        canonical_session_id.as_deref(),
                        age,
                        custom_ticket_pattern,
                        &mut self.metrics,
                    );
                    if let Some(sid) = backfilled_sid {
                        canonical_session_id = Some(sid);
                    }
                    if let Some(seeded) = seeded_opt {
                        self.pending_seeds.push(seeded);
                    }
                }
                (len, prefix, None, 0, None, meta.modified().ok())
            } else {
                (0, None, None, 0, None, None)
            };

        self.tracked.insert(
            path,
            TrackedFile {
                identity,
                canonical_session_id,
                is_whole_json: whole_json,
                prefix_hash,
                offset,
                partial_buf: Vec::new(),
                skip_until_newline: false,
                whole_json_mtime,
                whole_json_len,
                whole_json_counts,
                file_mtime,
                last_mtime,
                last_activity: now,
            },
        );
    }

    fn evict_excess_tracked(&mut self) {
        if self.tracked.len() <= MAX_ACTIVE_FILES {
            return;
        }
        let mut order: Vec<(SystemTime, Instant, PathBuf)> = self
            .tracked
            .iter()
            .map(|(p, t)| (t.file_mtime, t.last_activity, p.clone()))
            .collect();
        order.sort_by_key(|(mtime, ts, _)| (*mtime, *ts));
        let to_remove = self.tracked.len().saturating_sub(MAX_ACTIVE_FILES);
        for (_, _, path) in order.into_iter().take(to_remove) {
            if let Some(file) = self.tracked.remove(&path) {
                self.parked.insert(path, file);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn poll_whole_json_file(
        provider_id: &str,
        adapter_key: &'static str,
        path: &Path,
        meta: &fs::Metadata,
        tf: &mut TrackedFile,
        now: Instant,
        custom_ticket_pattern: Option<&str>,
        metrics: &mut LogTailMetrics,
        events: &mut Vec<LogUpdate>,
    ) {
        let mtime = meta.modified().ok();
        if let Some(t) = mtime {
            tf.file_mtime = t;
        }
        let len = meta.len();
        if len > MAX_GEMINI_JSON_BYTES {
            return;
        }
        if tf.whole_json_counts.is_some()
            && mtime == tf.whole_json_mtime
            && len == tf.whole_json_len
        {
            return;
        }

        // Only advance baseline after a complete, valid JSON parse!
        let Some(snap) = read_and_parse_gemini_json(path, metrics) else {
            return;
        };

        tf.whole_json_mtime = mtime;
        tf.whole_json_len = len;
        tf.last_activity = now;
        if let Some(sid) = snap.session_id {
            tf.canonical_session_id = Some(sid);
        }

        let Some(prev) = tf.whole_json_counts else {
            // Baseline established after a partial seed file became valid JSON.
            tf.whole_json_counts = Some(snap.baseline);
            return;
        };
        tf.whole_json_counts = Some(snap.baseline);

        let session_key = canonical_session_key(provider_id, tf.canonical_session_id.as_deref());
        let file_id_hex = tf.identity.opaque_hex();

        let batch_start = events.len();
        // Extract prompt ticket/topic if present
        let (prompt_ticket, prompt_topic) = match snap.latest_user_prompt.as_deref() {
            Some(raw_p) => {
                let unwrapped = unwrap_user_prompt(raw_p);
                let tk = extract_ticket(&unwrapped, custom_ticket_pattern);
                let tp = extract_topic(&unwrapped, tk.as_deref());
                (tk, tp)
            }
            None => (None, None),
        };

        if snap.baseline.user_msgs > prev.user_msgs
            && (prompt_ticket.is_some() || prompt_topic.is_some())
        {
            events.push(LogUpdate::Task(TaskUpdate {
                provider: provider_id.to_string(),
                session_key: session_key.clone(),
                phase: TaskPhase::Starting,
                ticket: prompt_ticket.clone(),
                topic: prompt_topic.clone(),
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: None,
            }));
        }

        if snap.baseline.errors > prev.errors {
            let snag = snap
                .latest_error_text
                .as_deref()
                .map(classify_snag)
                .unwrap_or_else(|| "command failed".to_string());
            events.push(LogUpdate::Task(TaskUpdate {
                provider: provider_id.to_string(),
                session_key: session_key.clone(),
                phase: TaskPhase::HitSnag,
                ticket: prompt_ticket.clone(),
                topic: prompt_topic.clone(),
                action: None,
                snag: Some(snag),
                commit_subject: None,
                cwd_hint: None,
            }));
        }

        if snap.baseline.turns > prev.turns {
            let turns = snap.baseline.turns;
            events.push(LogUpdate::Signal(SignalEvent {
                provider: provider_id.to_string(),
                kind: TaskSignalKind::AiTurn,
                summary: format!("{} turn completed", display_provider(provider_id)),
                source: SignalSource::Log,
                event_key: Some(format!("json:{}:{}:turn:{turns}", adapter_key, file_id_hex)),
                session_key: session_key.clone(),
                task_update: Some(TaskUpdate {
                    provider: provider_id.to_string(),
                    session_key,
                    phase: TaskPhase::Finished,
                    ticket: prompt_ticket,
                    topic: prompt_topic,
                    action: None,
                    snag: None,
                    commit_subject: None,
                    cwd_hint: None,
                }),
            }));
        } else if snap.baseline.tools > prev.tools {
            let tools = snap.baseline.tools;
            let (action, cwd_hint) = match snap.latest_tool_action {
                Some((a, c)) => (Some(a), c),
                None => (None, None),
            };
            events.push(LogUpdate::Signal(SignalEvent {
                provider: provider_id.to_string(),
                kind: TaskSignalKind::ToolBurst,
                summary: format!("{} tool execution", display_provider(provider_id)),
                source: SignalSource::Log,
                event_key: Some(format!("json:{}:{}:tool:{tools}", adapter_key, file_id_hex)),
                session_key: session_key.clone(),
                task_update: Some(TaskUpdate {
                    provider: provider_id.to_string(),
                    session_key,
                    phase: TaskPhase::Doing,
                    ticket: prompt_ticket,
                    topic: prompt_topic,
                    action,
                    snag: None,
                    commit_subject: None,
                    cwd_hint,
                }),
            }));
        }

        // A rewritten Gemini file can contain both a completion and the next prompt.
        // Apply its most recent observed phase last, independent of reward eligibility.
        if let Some(phase) = snap.latest_phase {
            let batch = &mut events[batch_start..];
            if let Some(index) = batch.iter().position(|item| match item {
                LogUpdate::Task(task) => task.phase == phase,
                LogUpdate::Signal(signal) => signal
                    .task_update
                    .as_ref()
                    .is_some_and(|t| t.phase == phase),
            }) {
                batch[index..].rotate_left(1);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn poll_jsonl_file(
        provider_id: &str,
        adapter_key: &'static str,
        path: &Path,
        meta: &fs::Metadata,
        tf: &mut TrackedFile,
        now: Instant,
        custom_ticket_pattern: Option<&str>,
        metrics: &mut LogTailMetrics,
        events: &mut Vec<LogUpdate>,
    ) {
        let cur_identity = FileIdentity::from_meta(path, meta);
        let cur_len = meta.len();
        let cur_mtime = meta.modified().ok();
        if let Some(t) = cur_mtime {
            tf.file_mtime = t;
        }

        // P7 fast-path: skip File::open completely when identity, byte offset, and mtime are unchanged.
        if cur_identity == tf.identity
            && cur_len == tf.offset
            && cur_mtime.is_some()
            && cur_mtime == tf.last_mtime
        {
            return;
        }

        let Ok(mut file) = File::open(path) else {
            return;
        };

        // Detect rotation or truncation explicitly via identity, size, or 64-byte header prefix change,
        // reusing this single open File handle for prefix check and tail read.
        let mut rotated = cur_identity != tf.identity || cur_len < tf.offset;
        let mut checked_prefix: Option<u64> = None;
        if !rotated && tf.offset >= 64 {
            let cur_prefix = read_prefix_hash_from_file(&mut file, metrics);
            checked_prefix = cur_prefix;
            if should_rotate_on_prefix(tf.prefix_hash, cur_prefix) {
                rotated = true;
            }
        }

        if rotated {
            tf.identity = cur_identity;
            tf.canonical_session_id = initial_canonical_session_id(path, adapter_key);
            tf.offset = 0;
            tf.partial_buf.clear();
            tf.skip_until_newline = false;
            tf.prefix_hash = checked_prefix;
        }

        if cur_len == tf.offset {
            tf.last_mtime = cur_mtime;
            return;
        }

        if file.seek(SeekFrom::Start(tf.offset)).is_err() {
            return;
        }
        let to_read = ((cur_len - tf.offset) as usize).min(MAX_READ_BYTES_PER_POLL);
        let mut chunk = vec![0u8; to_read];
        metrics.file_reads += 1;
        let Ok(n) = file.read(&mut chunk) else {
            return;
        };
        if n == 0 {
            return;
        }
        chunk.truncate(n);
        metrics.bytes_read += n as u64;
        let chunk_start_offset = tf.offset;
        tf.offset += n as u64;
        tf.last_activity = now;
        if tf.offset >= cur_len {
            tf.last_mtime = cur_mtime;
        }

        if tf.prefix_hash.is_none() && tf.offset >= 64 {
            if chunk_start_offset == 0 && chunk.len() >= 64 {
                tf.prefix_hash = Some(fnv1a_64(&chunk[..64]));
            } else {
                tf.prefix_hash = read_prefix_hash_from_file(&mut file, metrics);
            }
        }

        let is_codex_history = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "history.jsonl");

        let mut cursor = 0usize;
        while cursor < chunk.len() {
            if tf.skip_until_newline {
                if let Some(rel_nl) = chunk[cursor..].iter().position(|&b| b == b'\n') {
                    cursor += rel_nl + 1;
                    tf.skip_until_newline = false;
                } else {
                    break;
                }
                continue;
            }

            if let Some(rel_nl) = chunk[cursor..].iter().position(|&b| b == b'\n') {
                let slice = &chunk[cursor..cursor + rel_nl];
                let line_end_offset = chunk_start_offset + (cursor + rel_nl + 1) as u64;
                cursor += rel_nl + 1;

                if tf.partial_buf.len() + slice.len() > MAX_PARTIAL_LINE_BYTES {
                    tf.partial_buf.clear();
                    continue;
                }

                let full_line = if tf.partial_buf.is_empty() {
                    String::from_utf8_lossy(slice).into_owned()
                } else {
                    tf.partial_buf.extend_from_slice(slice);
                    let owned = String::from_utf8_lossy(&tf.partial_buf).into_owned();
                    tf.partial_buf.clear();
                    owned
                };

                let trimmed = full_line.trim();
                if trimmed.is_empty() {
                    continue;
                }

                let parsed_json_map = match serde_json::from_str::<Value>(trimmed) {
                    Ok(Value::Object(map)) => Some(map),
                    _ => None,
                };

                let (extracted_id, extracted_session) = match parsed_json_map.as_ref() {
                    Some(map) => extract_json_event_and_session_from_map(map),
                    None => (None, None),
                };
                if let Some(sid) = extracted_session {
                    tf.canonical_session_id = Some(sid);
                }
                let session_key =
                    canonical_session_key(provider_id, tf.canonical_session_id.as_deref());

                if is_codex_history {
                    // H17: Codex `history.jsonl` logs user prompt submissions, not completed turns.
                    // Emit only a non-EXP `Starting` TaskUpdate so turns are never prematurely
                    // announced or double-counted against `sessions/*.jsonl`.
                    let (ticket, topic) = match parsed_json_map.as_ref() {
                        Some(map) => {
                            extract_codex_history_prompt_from_map(map, custom_ticket_pattern)
                        }
                        None => (None, None),
                    };
                    if ticket.is_some() || topic.is_some() {
                        events.push(LogUpdate::Task(TaskUpdate {
                            provider: provider_id.to_string(),
                            session_key,
                            phase: TaskPhase::Starting,
                            ticket,
                            topic,
                            action: None,
                            snag: None,
                            commit_subject: None,
                            cwd_hint: None,
                        }));
                    }
                } else {
                    let parsed = match parsed_json_map.as_ref() {
                        Some(map) => parse_log_line_from_map(
                            adapter_key,
                            provider_id,
                            session_key.clone(),
                            map,
                            custom_ticket_pattern,
                        ),
                        None => parse_log_line_details(
                            adapter_key,
                            provider_id,
                            session_key.clone(),
                            trimmed,
                            custom_ticket_pattern,
                        ),
                    };
                    if let Some((kind, summary)) = parsed.signal {
                        let extracted_id = if kind == TaskSignalKind::ToolBurst {
                            parsed_json_map.as_ref().and_then(tool_id).or(extracted_id)
                        } else {
                            extracted_id
                        };
                        let event_key = match extracted_id {
                            Some(id) => stable_event_key(provider_id, kind, &id),
                            None => format!(
                                "jsonl:{}:{}:{}:{}",
                                adapter_key,
                                tf.identity.opaque_hex(),
                                kind.key(),
                                line_end_offset
                            ),
                        };

                        events.push(LogUpdate::Signal(SignalEvent {
                            provider: provider_id.to_string(),
                            kind,
                            summary,
                            source: SignalSource::Log,
                            event_key: Some(event_key),
                            session_key,
                            task_update: parsed.task_update,
                        }));
                    } else if let Some(upd) = parsed.task_update {
                        events.push(LogUpdate::Task(upd));
                    }
                }
            } else {
                // Incomplete trailing record without '\n': retain in partial_buf up to byte cap!
                let rem = &chunk[cursor..];
                if tf.partial_buf.len() + rem.len() > MAX_PARTIAL_LINE_BYTES {
                    tf.partial_buf.clear();
                    tf.skip_until_newline = true;
                } else {
                    tf.partial_buf.extend_from_slice(rem);
                }
                break;
            }
        }
    }
}

/// Bounded directory-mtime tracker for encrypted desktop apps (Claude Desktop / ChatGPT Desktop),
/// avoiding 2-second recursive tree walks in steady state.
pub struct DesktopActivityTracker {
    roots: Vec<PathBuf>,
    enabled: bool,
    seeded: bool,
    dir_mtimes: HashMap<PathBuf, Option<SystemTime>>,
    last_newest: Option<SystemTime>,
    reconcile_backoff: Duration,
    last_reconcile: Instant,
    pub metrics: LogTailMetrics,
}

impl DesktopActivityTracker {
    pub fn new(roots: Vec<PathBuf>, now: Instant) -> Self {
        Self {
            roots,
            enabled: false,
            seeded: false,
            dir_mtimes: HashMap::new(),
            last_newest: None,
            reconcile_backoff: RECONCILE_MIN_BACKOFF,
            last_reconcile: now,
            metrics: LogTailMetrics::default(),
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled == enabled {
            return;
        }
        self.enabled = enabled;
        self.seeded = false;
        self.dir_mtimes.clear();
        self.last_newest = None;
        self.reconcile_backoff = RECONCILE_MIN_BACKOFF;
    }

    /// Returns `true` if a new local file write burst was detected since the previous poll.
    pub fn poll_burst(&mut self, now: Instant) -> bool {
        if !self.enabled {
            return false;
        }
        if !self.seeded {
            self.last_newest = self.walk_mtimes(true);
            self.seeded = true;
            self.last_reconcile = now;
            return false;
        }

        // Fast check: stat watched directories only (zero read_dir calls while idle!),
        // pruning deleted directories so they are not stat'd forever.
        let mut dir_changed = false;
        let dirs: Vec<PathBuf> = self.dir_mtimes.keys().cloned().collect();
        for dir in dirs {
            self.metrics.file_stats += 1;
            let cur = fs::metadata(&dir).and_then(|m| m.modified()).ok();
            let prev = self.dir_mtimes.get(&dir).copied().flatten();
            if cur.is_none() {
                self.dir_mtimes.remove(&dir);
                dir_changed = true;
            } else if cur != prev {
                self.dir_mtimes.insert(dir, cur);
                dir_changed = true;
            }
        }
        for root in self.roots.clone() {
            if !self.dir_mtimes.contains_key(&root) {
                self.metrics.file_stats += 1;
                if let Ok(meta) = fs::metadata(&root)
                    && meta.is_dir()
                {
                    self.dir_mtimes.insert(root, meta.modified().ok());
                    dir_changed = true;
                }
            }
        }

        if dir_changed {
            self.reconcile_backoff = RECONCILE_MIN_BACKOFF;
            self.last_reconcile = now;
            let newest = self.walk_mtimes(false);
            let is_burst =
                newest.is_some_and(|n| self.last_newest.is_none_or(|prev| n > prev));
            self.last_newest = newest;
            return is_burst;
        }

        if now.duration_since(self.last_reconcile) >= self.reconcile_backoff {
            self.last_reconcile = now;
            self.metrics.reconcile_walks += 1;
            let newest = self.walk_mtimes(false);
            let is_burst =
                newest.is_some_and(|n| self.last_newest.is_none_or(|prev| n > prev));
            self.last_newest = newest;
            if is_burst {
                self.reconcile_backoff = RECONCILE_MIN_BACKOFF;
                return true;
            }
            self.reconcile_backoff = (self.reconcile_backoff * 2).min(RECONCILE_MAX_BACKOFF);
        }

        false
    }

    fn walk_mtimes(&mut self, record_dirs: bool) -> Option<SystemTime> {
        let mut best: Option<SystemTime> = None;
        let mut visited: HashSet<PathBuf> = HashSet::new();
        for root in self.roots.clone() {
            if visited.contains(&root) {
                continue;
            }
            self.metrics.file_stats += 1;
            if let Ok(meta) = fs::metadata(&root)
                && meta.is_dir()
            {
                if record_dirs || !self.dir_mtimes.contains_key(&root) {
                    self.dir_mtimes.insert(root.clone(), meta.modified().ok());
                }
                self.walk_dir_mtime(&root, 0, record_dirs, &mut visited, &mut best);
            }
        }
        best
    }

    fn walk_dir_mtime(
        &mut self,
        dir: &Path,
        depth: usize,
        record_dirs: bool,
        visited: &mut HashSet<PathBuf>,
        best: &mut Option<SystemTime>,
    ) {
        if depth > 2 || !visited.insert(dir.to_path_buf()) {
            return;
        }
        self.metrics.dir_visits += 1;
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let is_symlink = entry.file_type().is_ok_and(|ft| ft.is_symlink());
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let fname = entry.file_name();
            let fname_str = fname.to_string_lossy();
            if meta.is_dir() {
                if is_symlink || depth >= 2 || is_ignored_desktop_dir(&fname_str) {
                    continue;
                }
                let child = entry.path();
                if record_dirs || !self.dir_mtimes.contains_key(&child) {
                    self.dir_mtimes.insert(child.clone(), meta.modified().ok());
                }
                self.walk_dir_mtime(&child, depth + 1, record_dirs, visited, best);
            } else if !is_ignored_desktop_file(&fname_str)
                && let Ok(mtime) = meta.modified()
                && best.map(|b| mtime > b).unwrap_or(true)
            {
                *best = Some(mtime);
            }
        }
    }
}

/// Parses a Gemini JSON chat file structurally; returns `None` if the JSON is incomplete/invalid.
pub fn parse_gemini_json_counts(raw: &str) -> Option<(usize, usize)> {
    let snap = parse_gemini_json_snapshot(raw)?;
    Some((snap.baseline.turns, snap.baseline.tools))
}

fn parse_gemini_json_snapshot(raw: &str) -> Option<GeminiJsonSnapshot> {
    let val: Value = serde_json::from_str(raw).ok()?;
    let session_id = val.as_object().and_then(|root| {
        ["sessionId", "session_id"]
            .iter()
            .find_map(|k| {
                root.get(*k)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
    });
    let mut snap = GeminiJsonSnapshot {
        baseline: GeminiJsonBaseline {
            turns: 0,
            tools: 0,
            user_msgs: 0,
            errors: 0,
        },
        session_id,
        latest_user_prompt: None,
        latest_tool_action: None,
        latest_error_text: None,
        latest_phase: None,
    };
    collect_gemini_value(&val, &mut snap);
    Some(snap)
}

fn collect_gemini_value(val: &Value, snap: &mut GeminiJsonSnapshot) {
    match val {
        Value::Object(map) => {
            let ty = map.get("type").and_then(Value::as_str);
            let role = map.get("role").and_then(Value::as_str);
            if matches!(ty, Some("user")) || matches!(role, Some("user")) {
                snap.baseline.user_msgs += 1;
                snap.latest_phase = Some(TaskPhase::Starting);
                if let Some(txt) = map
                    .get("content")
                    .or_else(|| map.get("text"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    snap.latest_user_prompt = Some(txt.to_string());
                }
            }
            let is_model_turn = matches!(ty, Some("gemini")) || matches!(role, Some("model"));
            if is_model_turn {
                snap.baseline.turns += 1;
            }
            let mut saw_tool_in_obj = false;
            for key in ["toolCalls", "functionCall"] {
                if let Some(val) = map.get(key) {
                    match val {
                        Value::Array(arr) if !arr.is_empty() => {
                            saw_tool_in_obj = true;
                            snap.baseline.tools += arr.len();
                            if let Some(last) = arr.last() {
                                let name =
                                    last.get("name").and_then(Value::as_str).unwrap_or("tool");
                                let args = last.get("args").or_else(|| last.get("arguments"));
                                snap.latest_tool_action =
                                    Some(classify_tool_call(name, args, None));
                            }
                        }
                        Value::Object(_) => {
                            saw_tool_in_obj = true;
                            snap.baseline.tools += 1;
                            let name = val.get("name").and_then(Value::as_str).unwrap_or("tool");
                            let args = val.get("args").or_else(|| val.get("arguments"));
                            snap.latest_tool_action = Some(classify_tool_call(name, args, None));
                        }
                        _ => {}
                    }
                }
            }
            if saw_tool_in_obj {
                snap.latest_phase = Some(TaskPhase::Doing);
            } else if is_model_turn {
                snap.latest_phase = Some(TaskPhase::Finished);
            }
            if map.get("isError").and_then(Value::as_bool) == Some(true)
                || map
                    .get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.eq_ignore_ascii_case("error"))
            {
                snap.baseline.errors += 1;
                snap.latest_phase = Some(TaskPhase::HitSnag);
                snap.latest_error_text = map
                    .get("error")
                    .or_else(|| map.get("content"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            for v in map.values() {
                collect_gemini_value(v, snap);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_gemini_value(item, snap);
            }
        }
        _ => {}
    }
}

/// Reads a whole-file Gemini `.json` chat log up to `MAX_GEMINI_JSON_BYTES` (8 MiB),
/// skipping oversized files cleanly via both `metadata().len()` and `.take(MAX_GEMINI_JSON_BYTES + 1)`.
pub(crate) fn read_bounded_gemini_json(
    path: &Path,
    metrics: Option<&mut LogTailMetrics>,
) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_GEMINI_JSON_BYTES {
        return None;
    }
    let file = File::open(path).ok()?;
    let cap = (meta.len() as usize).min(MAX_GEMINI_JSON_BYTES as usize);
    let mut buf = Vec::with_capacity(cap);
    let n = file
        .take(MAX_GEMINI_JSON_BYTES + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if let Some(m) = metrics {
        m.file_reads += 1;
        m.bytes_read += n as u64;
    }
    if buf.len() as u64 > MAX_GEMINI_JSON_BYTES {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn read_and_parse_gemini_json(
    path: &Path,
    metrics: &mut LogTailMetrics,
) -> Option<GeminiJsonSnapshot> {
    let raw = read_bounded_gemini_json(path, Some(metrics))?;
    parse_gemini_json_snapshot(&raw)
}

fn extract_codex_history_prompt_from_map(
    map: &serde_json::Map<String, Value>,
    custom_ticket_pattern: Option<&str>,
) -> (Option<String>, Option<String>) {
    let text = ["text", "prompt", "input", "message"]
        .iter()
        .find_map(|k| map.get(*k).and_then(Value::as_str));
    let Some(raw) = text else {
        return (None, None);
    };
    let unwrapped = unwrap_user_prompt(raw);
    let ticket = extract_ticket(&unwrapped, custom_ticket_pattern);
    let topic = extract_topic(&unwrapped, ticket.as_deref());
    (ticket, topic)
}

fn read_prefix_hash(path: &Path, metrics: &mut LogTailMetrics) -> Option<u64> {
    let mut file = File::open(path).ok()?;
    read_prefix_hash_from_file(&mut file, metrics)
}

fn read_prefix_hash_from_file(file: &mut File, metrics: &mut LogTailMetrics) -> Option<u64> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut buf = [0u8; 64];
    metrics.file_reads += 1;
    let n = file.read(&mut buf).ok()?;
    metrics.bytes_read += n as u64;
    if n < 64 {
        return None;
    }
    Some(fnv1a_64(&buf[..n]))
}

fn non_empty_str_field(map: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        map.get(*k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

pub(crate) fn stable_event_key(provider: &str, kind: TaskSignalKind, id: &str) -> String {
    // Keep this transport-neutral. SQLite pairs it with the session at admission so a
    // matching hook without a session can still overlap a scoped transcript record.
    format!(
        "evt:{}:{}:{}",
        normalize_provider_key(provider),
        kind.key(),
        hash_hex(id)
    )
}

pub(crate) fn tool_id(map: &serde_json::Map<String, Value>) -> Option<String> {
    let keys = &[
        "tool_use_id",
        "toolUseId",
        "call_id",
        "callId",
        "tool_call_id",
        "toolCallId",
    ];
    non_empty_str_field(map, keys)
        .or_else(|| {
            map.get("payload")?
                .as_object()
                .and_then(|p| non_empty_str_field(p, keys))
        })
        .or_else(|| {
            map.get("message")?
                .get("content")?
                .as_array()?
                .iter()
                .find_map(|v| {
                    let obj = v.as_object()?;
                    non_empty_str_field(obj, keys).or_else(|| {
                        if obj.get("type")?.as_str()? == "tool_use" {
                            non_empty_str_field(obj, &["id"])
                        } else {
                            None
                        }
                    })
                })
        })
}

pub(crate) fn extract_json_event_and_session_from_map(
    map: &serde_json::Map<String, Value>,
) -> (Option<String>, Option<String>) {
    let payload_obj = map.get("payload").and_then(Value::as_object);
    let event_id = non_empty_str_field(map, &["turn_id", "turn-id"])
        .or_else(|| payload_obj.and_then(|p| non_empty_str_field(p, &["turn_id", "turn-id"])))
        .or_else(|| {
            non_empty_str_field(map, &["uuid", "event_id", "message_id", "requestId", "id"])
        })
        .or_else(|| {
            payload_obj.and_then(|p| non_empty_str_field(p, &["uuid", "event_id", "message_id", "requestId"]))
        })
        .or_else(|| {
            map.get("message")
                .and_then(Value::as_object)
                .and_then(|m| non_empty_str_field(m, &["id"]))
        });

    let session_id = non_empty_str_field(
        map,
        &[
            "sessionId",
            "session_id",
            "thread-id",
            "thread_id",
            "conversation_id",
        ],
    )
    .or_else(|| {
        payload_obj.and_then(|p| {
            non_empty_str_field(
                p,
                &[
                    "thread_id",
                    "thread-id",
                    "session_id",
                    "sessionId",
                    "conversation_id",
                ],
            )
            .or_else(|| {
                (map.get("type").and_then(Value::as_str) == Some("session_meta"))
                    .then(|| non_empty_str_field(p, &["id"]))
                    .flatten()
            })
        })
    });
    (event_id, session_id)
}

fn is_uuid_str(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn extract_codex_filename_uuid(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    if !stem.starts_with("rollout-") || stem.len() <= 36 {
        return None;
    }
    let split = stem.len() - 36;
    if stem.as_bytes()[split - 1] != b'-' {
        return None;
    }
    let candidate = &stem[split..];
    is_uuid_str(candidate).then(|| candidate.to_string())
}

fn extract_trailing_uuid(stem: &str) -> Option<String> {
    if is_uuid_str(stem) {
        return Some(stem.to_string());
    }
    if stem.len() > 36 {
        let split = stem.len() - 36;
        if matches!(stem.as_bytes()[split - 1], b'-' | b'_') {
            let candidate = &stem[split..];
            if is_uuid_str(candidate) {
                return Some(candidate.to_string());
            }
        }
    }
    None
}

/// Extracts the canonical Antigravity conversation ID from
/// `~/.gemini/antigravity/brain/<conversation-id>/.system_generated/logs/transcript.jsonl`
/// (or `<conversation-id>/.system_generated/...`, or `<uuid>/transcript.jsonl`).
fn extract_agy_session_id(path: &Path) -> Option<String> {
    let comps: Vec<&str> = path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect();

    // 1. Canonical `~/.gemini/antigravity/brain/<conversation-id>/...`
    if let Some(brain_idx) = comps.iter().rposition(|&c| c == "brain")
        && let Some(&conv) = comps.get(brain_idx + 1)
        && !conv.is_empty()
        && !matches!(conv, ".system_generated" | "logs" | "transcript.jsonl")
    {
        return Some(conv.to_string());
    }

    // 2. `<conversation-id>/.system_generated/logs/transcript.jsonl`
    if let Some(sys_idx) = comps.iter().rposition(|&c| c == ".system_generated")
        && sys_idx > 0
    {
        let conv = comps[sys_idx - 1];
        if !conv.is_empty() && !matches!(conv, "brain" | "logs") {
            return Some(conv.to_string());
        }
    }

    // 3. Any UUID ancestor directory (e.g. `<tmp>/<uuid>/transcript.jsonl`)
    if let Some(&uuid_dir) = comps
        .iter()
        .rev()
        .skip(1)
        .find(|&&c| is_uuid_str(c))
    {
        return Some(uuid_dir.to_string());
    }

    None
}

fn initial_canonical_session_id(path: &Path, adapter_key: &str) -> Option<String> {
    match adapter_key {
        "codex" => extract_codex_filename_uuid(path),
        "agy" => extract_agy_session_id(path),
        "claude" => {
            let stem = path.file_stem()?.to_str()?;
            is_uuid_str(stem).then(|| stem.to_string())
        }
        "gemini" => {
            let stem = path.file_stem()?.to_str()?;
            extract_trailing_uuid(stem)
        }
        _ => None,
    }
}

fn is_codex_history_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == "history.jsonl")
}

fn is_ignored_provider_dir(path: &Path, adapter_key: &str) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    match adapter_key {
        // Claude Code stores subagent transcripts under `<session-uuid>/subagents/agent-*.jsonl`
        // carrying the parent's `sessionId`; skipping them prevents subagent turns from marking
        // the parent session Finished prematurely or hijacking the hover card.
        "claude" => name.eq_ignore_ascii_case("subagents"),
        // Gemini CLI stores non-chat checkpoints under `~/.gemini/tmp/<hash>/checkpoints/`.
        "gemini" => name.eq_ignore_ascii_case("checkpoints"),
        _ => false,
    }
}

fn path_has_dir_component(path: &Path, target: &str) -> bool {
    path.parent().is_some_and(|p| {
        p.components().any(|c| match c {
            std::path::Component::Normal(s) => s.to_str().is_some_and(|n| n.eq_ignore_ascii_case(target)),
            _ => false,
        })
    })
}

/// Returns `true` for Electron / OS cache, telemetry, preference, lock, and background keepalive
/// directories inside Claude Desktop & ChatGPT Desktop application data folders.
pub fn is_ignored_desktop_dir(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "cache"
            | "caches"
            | "code cache"
            | "gpucache"
            | "dawncache"
            | "dawngraphitecache"
            | "dawnwebgpucache"
            | "shadercache"
            | "crashpad"
            | "crashreporter"
            | "sentry"
            | "network"
            | "service worker"
            | "shared dictionary"
            | "blob_storage"
            | "dictionaries"
            | "extensions"
            | "backups"
            | "updates"
            | "updater"
            | "shipit"
            | "claude-code-vm"
            | "vm_bundles"
            | "fontconfig"
            | "tmp"
            | "temp"
    )
}

/// Returns `true` for noisy Electron / OS files (cookies, prefs, window state, focus logs,
/// MCP keepalives, auto-updater logs, lock/temp files) that mutate even when idle.
pub fn is_ignored_desktop_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "cookies"
            | "cookies-journal"
            | "preferences"
            | "local state"
            | "window-state.json"
            | "config.json"
            | "claude_desktop_config.json"
            | "transportsecurity"
            | "dips"
            | "dips-wal"
            | "dips-shm"
            | "trust tokens"
            | "trust tokens-journal"
            | "network persistent state"
            | "reporting and nel"
            | "reporting and nel-journal"
            | "singletonlock"
            | "singletoncookie"
            | "singletonsocket"
            | "lock"
            | "log"
            | "log.old"
            | "main.log"
            | "renderer.log"
            | "window.log"
            | "browser.log"
            | "gpu.log"
            | ".ds_store"
            | "thumbs.db"
    ) {
        return true;
    }
    if lower.starts_with("mcp")
        || lower.starts_with("updater")
        || lower.starts_with("auto-update")
        || lower.starts_with("squirrel")
        || lower.starts_with("shipit")
        || lower.starts_with("crash")
        || lower.starts_with("singleton")
    {
        return true;
    }
    matches!(
        Path::new(&lower).extension().and_then(|e| e.to_str()),
        Some("tmp" | "bak" | "lock" | "lck" | "pid" | "dmp" | "crash")
    )
}

fn build_seeded_gemini_task(
    provider_id: &str,
    canonical_session_id: Option<&str>,
    snap: &GeminiJsonSnapshot,
    age: Duration,
    custom_ticket_pattern: Option<&str>,
) -> Option<SeededTask> {
    let phase = snap.latest_phase?;
    let (ticket, topic) = match snap.latest_user_prompt.as_deref() {
        Some(raw_p) => {
            let unwrapped = unwrap_user_prompt(raw_p);
            let tk = extract_ticket(&unwrapped, custom_ticket_pattern);
            let tp = extract_topic(&unwrapped, tk.as_deref());
            (tk, tp)
        }
        None => (None, None),
    };
    let (action, cwd_hint) = match &snap.latest_tool_action {
        Some((a, c)) => (Some(a.clone()), c.clone()),
        None => (None, None),
    };
    if ticket.is_none() && topic.is_none() && action.is_none() && cwd_hint.is_none() {
        return None;
    }
    Some(SeededTask {
        update: TaskUpdate {
            provider: provider_id.to_string(),
            session_key: canonical_session_key(provider_id, canonical_session_id),
            phase,
            ticket,
            topic,
            action,
            snag: None,
            commit_subject: None,
            cwd_hint,
        },
        age,
    })
}

#[allow(clippy::too_many_arguments)]
fn backfill_recent_jsonl_task(
    provider_id: &str,
    adapter_key: &'static str,
    path: &Path,
    file_len: u64,
    initial_sid: Option<&str>,
    age: Duration,
    custom_ticket_pattern: Option<&str>,
    metrics: &mut LogTailMetrics,
) -> (Option<String>, Option<SeededTask>) {
    let Ok(mut file) = File::open(path) else {
        return (None, None);
    };

    let tail_start = file_len.saturating_sub(MAX_BACKFILL_TAIL_BYTES);
    if file.seek(SeekFrom::Start(tail_start)).is_err() {
        return (None, None);
    }
    let tail_len = (file_len - tail_start) as usize;
    let mut tail_buf = vec![0u8; tail_len];
    metrics.file_reads += 1;
    let Ok(n) = file.read(&mut tail_buf) else {
        return (None, None);
    };
    tail_buf.truncate(n);
    metrics.bytes_read += n as u64;

    let tail_slice = if tail_start > 0 {
        match tail_buf.iter().position(|&b| b == b'\n') {
            Some(nl) => &tail_buf[nl + 1..],
            None => &[][..],
        }
    } else {
        &tail_buf[..]
    };

    struct BackfillState {
        sid: Option<String>,
        ticket: Option<String>,
        topic: Option<String>,
        action: Option<ToolAction>,
        cwd_hint: Option<PathBuf>,
        phase: Option<TaskPhase>,
    }

    let mut st = BackfillState {
        sid: initial_sid.map(str::to_string),
        ticket: None,
        topic: None,
        action: None,
        cwd_hint: None,
        phase: None,
    };

    let apply_slice = |state: &mut BackfillState, bytes: &[u8], update_phase: bool| {
        let text = String::from_utf8_lossy(bytes);
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let (_, extracted_session) = extract_json_event_and_session_from_map(&map);
            if initial_sid.is_none()
                && let Some(s) = extracted_session
                && (update_phase || state.sid.is_none())
            {
                state.sid = Some(s);
            }
            let sk = canonical_session_key(provider_id, state.sid.as_deref());
            let parsed =
                parse_log_line_from_map(adapter_key, provider_id, sk, &map, custom_ticket_pattern);
            let Some(upd) = parsed.task_update else {
                continue;
            };
            if upd.cwd_hint.is_some() && (update_phase || state.cwd_hint.is_none()) {
                state.cwd_hint = upd.cwd_hint;
            }
            match upd.phase {
                TaskPhase::Starting => {
                    if let Some(tk) = upd.ticket {
                        state.ticket = Some(tk);
                    } else if upd.topic.is_some() {
                        state.ticket = None;
                    }
                    if let Some(tp) = upd.topic {
                        state.topic = Some(tp);
                    }
                    if update_phase {
                        state.action = None;
                        state.phase = Some(TaskPhase::Starting);
                    }
                }
                TaskPhase::Doing => {
                    if update_phase {
                        if let Some(act) = upd.action {
                            state.action = Some(act);
                        }
                        state.phase = Some(TaskPhase::Doing);
                    }
                }
                other => {
                    if update_phase {
                        state.phase = Some(other);
                    }
                }
            }
        }
    };

    apply_slice(&mut st, tail_slice, true);

    // If a long active session's user prompt scrolled past the 256 KiB tail window, peek the
    // first 64 KiB for the initial prompt/ticket/session_id without altering the tail's phase.
    if st.ticket.is_none()
        && st.topic.is_none()
        && tail_start > 0
        && file.seek(SeekFrom::Start(0)).is_ok()
    {
        let head_len = (tail_start as usize).min(MAX_BACKFILL_HEAD_BYTES);
        let mut head_buf = vec![0u8; head_len];
        metrics.file_reads += 1;
        if let Ok(hn) = file.read(&mut head_buf) {
            head_buf.truncate(hn);
            metrics.bytes_read += hn as u64;
            let head_slice = match head_buf.iter().rposition(|&b| b == b'\n') {
                Some(nl) => &head_buf[..nl],
                None => &head_buf[..],
            };
            apply_slice(&mut st, head_slice, false);
        }
    }

    let Some(final_phase) = st.phase else {
        return (st.sid, None);
    };
    if st.ticket.is_none() && st.topic.is_none() && st.action.is_none() && st.cwd_hint.is_none() {
        return (st.sid, None);
    }

    let seeded = SeededTask {
        update: TaskUpdate {
            provider: provider_id.to_string(),
            session_key: canonical_session_key(provider_id, st.sid.as_deref()),
            phase: final_phase,
            ticket: st.ticket,
            topic: st.topic,
            action: st.action,
            snag: None,
            commit_subject: None,
            cwd_hint: st.cwd_hint,
        },
        age,
    };
    (st.sid, Some(seeded))
}

pub(crate) fn canonical_session_key(
    provider_id: &str,
    canonical_session_id: Option<&str>,
) -> Option<String> {
    canonical_session_id.map(|s| format!("{}:{}", normalize_provider_key(provider_id), hash_hex(s)))
}

fn is_fresh_file(mtime: SystemTime, now_sys: SystemTime) -> bool {
    matches!(now_sys.duration_since(mtime), Ok(age) if age < Duration::from_secs(30))
}

fn dir_depth_from_roots(roots: &[PathBuf], dir: &Path) -> usize {
    roots
        .iter()
        .filter_map(|root| dir.strip_prefix(root).ok().map(|rel| rel.components().count()))
        .min()
        .unwrap_or(0)
}

pub fn is_whole_json_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("json")
}

pub fn is_target_log_file(path: &Path, adapter_key: &str) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    match adapter_key {
        "claude" => ext == "jsonl" && !path_has_dir_component(path, "subagents"),
        "codex" => ext == "jsonl",
        "agy" => name == "transcript.jsonl",
        "gemini" => {
            if ext == "jsonl" {
                return true;
            }
            if ext != "json" || path_has_dir_component(path, "checkpoints") {
                return false;
            }
            let lower = name.to_ascii_lowercase();
            !matches!(
                lower.as_str(),
                "logs.json"
                    | "settings.json"
                    | "config.json"
                    | "state.json"
                    | "package.json"
                    | "tsconfig.json"
                    | "manifest.json"
            ) && !lower.starts_with("telemetry")
                && !lower.starts_with("mcp")
                && !lower.ends_with(".checkpoint.json")
        }
        _ => false,
    }
}

pub fn normalize_provider_key(provider: &str) -> &str {
    match provider {
        "claude_code" | "claude" => "claude",
        "antigravity" | "agy" => "agy",
        "codex" => "codex",
        "gemini" => "gemini",
        "claude_desktop" => "claude_desktop",
        "chatgpt_desktop" => "chatgpt_desktop",
        other => other,
    }
}

fn display_provider(provider_id: &str) -> &str {
    match provider_id {
        "antigravity" | "agy" => "Antigravity",
        "codex" => "Codex",
        "claude_code" | "claude" => "Claude Code",
        "gemini" => "Gemini",
        other => other,
    }
}

pub fn hash_hex(input: &str) -> String {
    format!("{:016x}", fnv1a_64(input.as_bytes()))
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Filters redundant events from the same provider/kind within a short local burst window while
/// keeping distinct sessions independent.
pub struct SessionCooldownFilter {
    turns: HashMap<String, Instant>,
    tools: HashMap<String, Instant>,
    turn_window: Duration,
    tool_window: Duration,
}

impl SessionCooldownFilter {
    pub fn new(turn_window: Duration, tool_window: Duration) -> Self {
        Self {
            turns: HashMap::new(),
            tools: HashMap::new(),
            turn_window,
            tool_window,
        }
    }

    pub fn allow(&mut self, event: &SignalEvent, now: Instant) -> bool {
        let key = event
            .session_key
            .clone()
            .unwrap_or_else(|| event.provider.clone());
        match event.kind {
            TaskSignalKind::AiTurn => {
                if let Some(&prev) = self.turns.get(&key)
                    && now.saturating_duration_since(prev) < self.turn_window
                {
                    if self.turns.len() > COOLDOWN_PRUNE_THRESHOLD {
                        let window = self.turn_window;
                        self.turns
                            .retain(|_, &mut t| now.saturating_duration_since(t) < window);
                    }
                    return false;
                }
                self.turns.insert(key, now);
                if self.turns.len() > COOLDOWN_PRUNE_THRESHOLD {
                    let window = self.turn_window;
                    self.turns
                        .retain(|_, &mut t| now.saturating_duration_since(t) < window);
                }
                true
            }
            TaskSignalKind::ToolBurst => {
                if let Some(&prev) = self.tools.get(&key)
                    && now.saturating_duration_since(prev) < self.tool_window
                {
                    if self.tools.len() > COOLDOWN_PRUNE_THRESHOLD {
                        let window = self.tool_window;
                        self.tools
                            .retain(|_, &mut t| now.saturating_duration_since(t) < window);
                    }
                    return false;
                }
                self.tools.insert(key, now);
                if self.tools.len() > COOLDOWN_PRUNE_THRESHOLD {
                    let window = self.tool_window;
                    self.tools
                        .retain(|_, &mut t| now.saturating_duration_since(t) < window);
                }
                true
            }
            _ => true,
        }
    }

    pub fn retain_sessions(&mut self, live_sessions: &HashSet<String>) {
        self.turns.retain(|k, _| live_sessions.contains(k));
        self.tools.retain(|k, _| live_sessions.contains(k));
    }
}

fn should_rotate_on_prefix(prev_prefix: Option<u64>, cur_prefix: Option<u64>) -> bool {
    matches!((prev_prefix, cur_prefix), (Some(prev), Some(cur)) if cur != prev)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn h14_transient_prefix_read_none_never_triggers_rotation_or_replay() {
        assert!(!should_rotate_on_prefix(Some(42), None));
        assert!(!should_rotate_on_prefix(None, Some(42)));
        assert!(!should_rotate_on_prefix(None, None));
        assert!(!should_rotate_on_prefix(Some(42), Some(42)));
        assert!(should_rotate_on_prefix(Some(42), Some(99)));

        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::PermissionsExt;

            let tmp = TempDir::new().unwrap();
            let log_file = tmp.path().join("sess.jsonl");
            // Write a >64-byte initial record so prefix_hash is Some(...) and offset >= 64.
            let initial = "{\"type\":\"assistant\",\"stop_reason\":\"end_turn\",\"uuid\":\"initial-record-padding-123456\"}\n";
            assert!(initial.len() >= 64);
            fs::write(&log_file, initial).unwrap();

            let t0 = Instant::now();
            let mut tracker = ProviderLogTracker::new(
                "claude_code",
                "claude",
                vec![tmp.path().to_path_buf()],
                t0,
            );
            tracker.set_enabled(true);
            assert!(tracker.poll(t0).is_empty());

            // Simulate a transient read failure (stat succeeds, File::open fails -> cur_prefix == None).
            fs::set_permissions(&log_file, fs::Permissions::from_mode(0o000)).unwrap();
            let t1 = t0 + Duration::from_secs(2);
            let during_err = tracker.poll(t1);
            // Always restore permissions immediately so TempDir cleanup never fails.
            fs::set_permissions(&log_file, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(during_err.is_empty());

            // Next poll after transient failure resolves MUST NOT replay the initial record!
            let t2 = t1 + Duration::from_secs(2);
            assert!(
                tracker.poll(t2).is_empty(),
                "transient prefix read failure must not reset offset or replay historical records"
            );

            // Genuine in-place header overwrite of equal/larger size STILL triggers rotation.
            let replacement = "{\"type\":\"assistant\",\"stop_reason\":\"end_turn\",\"uuid\":\"overwritten-header-padding-999999\"}\n";
            assert!(replacement.len() >= initial.len());
            {
                let mut f = fs::OpenOptions::new().write(true).open(&log_file).unwrap();
                f.write_all(replacement.as_bytes()).unwrap();
                f.flush().unwrap();
            }
            let t3 = t2 + Duration::from_secs(2);
            let evs = tracker.poll(t3);
            assert_eq!(evs.len(), 1);
            assert_eq!(evs[0].kind, TaskSignalKind::AiTurn);
        }
    }

    #[test]
    fn h23_collect_gemini_value_ignores_empty_null_and_primitive_tool_fields() {
        let empty_and_null = r#"{
          "messages": [
            {"type": "user", "content": "hi"},
            {"type": "gemini", "content": "hello", "toolCalls": [], "functionCall": null},
            {"role": "model", "content": "still ok", "toolCalls": null, "functionCall": []},
            {"type": "meta", "toolCalls": "none", "functionCall": 0}
          ]
        }"#;
        assert_eq!(parse_gemini_json_counts(empty_and_null), Some((2, 0)));

        let non_empty = r#"{
          "messages": [
            {"type": "gemini", "toolCalls": [{"name": "read_file"}, {"name": "edit_file"}]},
            {"role": "model", "functionCall": {"name": "bash", "args": {"command": "cargo test"}}},
            {"role": "model", "toolCalls": {"name": "grep"}}
          ]
        }"#;
        assert_eq!(parse_gemini_json_counts(non_empty), Some((3, 4)));
    }

    #[test]
    fn c9_nested_codex_payload_rollout_uuid_gemini_session_id_and_none_fallback() {
        use std::io::Write;

        let tmp = TempDir::new().unwrap();
        let t0 = Instant::now();

        // 1. Nested Codex session_meta.payload.id + nested payload.turn_id
        let codex_dir = tmp.path().join("codex_nested");
        fs::create_dir_all(&codex_dir).unwrap();
        let sess_file = codex_dir.join("session.jsonl");
        fs::write(&sess_file, "").unwrap();
        let mut tracker = ProviderLogTracker::new("codex", "codex", vec![codex_dir.clone()], t0);
        tracker.set_enabled(true);
        assert!(tracker.poll(t0).is_empty());

        {
            let mut f = fs::OpenOptions::new().append(true).open(&sess_file).unwrap();
            writeln!(
                f,
                r#"{{"type":"session_meta","payload":{{"id":"sess-nested-1","cwd":"/repo"}}}}"#
            )
            .unwrap();
            writeln!(
                f,
                r#"{{"type":"event_msg","payload":{{"type":"task_complete","turn_id":"turn-nested-9"}}}}"#
            )
            .unwrap();
        }
        let evs = tracker.poll(t0 + Duration::from_secs(2));
        assert_eq!(evs.len(), 1);
        assert_eq!(
            evs[0].session_key.as_deref(),
            Some(format!("codex:{}", hash_hex("sess-nested-1")).as_str())
        );
        assert_eq!(
            evs[0].event_key.as_deref(),
            Some(format!("evt:codex:turn:{}", hash_hex("turn-nested-9")).as_str())
        );

        // Rotation resets cached canonical_session_id; a new file without canonical ID yields None
        let rot_tmp = codex_dir.join("rot.tmp");
        fs::write(
            &rot_tmp,
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n",
        )
        .unwrap();
        fs::rename(&rot_tmp, &sess_file).unwrap();
        let rot_evs = tracker.poll(t0 + Duration::from_secs(4));
        assert_eq!(rot_evs.len(), 1);
        assert_eq!(
            rot_evs[0].session_key, None,
            "missing canonical session ID must emit None (not inode fallback)"
        );
        assert!(
            rot_evs[0]
                .event_key
                .as_deref()
                .is_some_and(|k| k.starts_with("jsonl:codex:"))
        );

        // 2. Codex rollout filename UUID recovers canonical session_key even when seeded at EOF
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        let rollout_dir = tmp.path().join("codex_rollout");
        fs::create_dir_all(&rollout_dir).unwrap();
        let rollout_file = rollout_dir.join(format!("rollout-2025-10-01T12-00-00-{uuid}.jsonl"));
        fs::write(
            &rollout_file,
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"ignored-before-seed\"}}\n",
        )
        .unwrap();
        let mut r_tracker =
            ProviderLogTracker::new("codex", "codex", vec![rollout_dir.clone()], t0);
        r_tracker.set_enabled(true);
        assert!(r_tracker.poll(t0).is_empty());
        {
            let mut f = fs::OpenOptions::new()
                .append(true)
                .open(&rollout_file)
                .unwrap();
            writeln!(
                f,
                r#"{{"type":"event_msg","payload":{{"type":"task_complete","turn_id":"turn-r1"}}}}"#
            )
            .unwrap();
        }
        let r_evs = r_tracker.poll(t0 + Duration::from_secs(2));
        assert_eq!(r_evs.len(), 1);
        assert_eq!(
            r_evs[0].session_key.as_deref(),
            Some(format!("codex:{}", hash_hex(uuid)).as_str())
        );

        // 3. Gemini whole-JSON extracts root sessionId and emits None when absent
        let gem_dir = tmp.path().join("gemini_sess");
        fs::create_dir_all(&gem_dir).unwrap();
        let g_with = gem_dir.join("with_sid.json");
        let g_without = gem_dir.join("without_sid.json");
        fs::write(&g_with, r#"{"sessionId":"gem-session-7","messages":[]}"#).unwrap();
        fs::write(&g_without, r#"{"messages":[]}"#).unwrap();

        let mut g_tracker =
            ProviderLogTracker::new("gemini", "gemini", vec![gem_dir.clone()], t0);
        g_tracker.set_enabled(true);
        assert!(g_tracker.poll(t0).is_empty());

        fs::write(
            &g_with,
            r#"{"sessionId":"gem-session-7","messages":[{"type":"gemini","text":"done"}]}"#,
        )
        .unwrap();
        fs::write(
            &g_without,
            r#"{"messages":[{"type":"gemini","text":"done"}]}"#,
        )
        .unwrap();

        let g_evs = g_tracker.poll(t0 + Duration::from_secs(2));
        assert_eq!(g_evs.len(), 2);
        let expected_gem_key = Some(format!("gemini:{}", hash_hex("gem-session-7")));
        assert!(g_evs.iter().any(|e| e.session_key == expected_gem_key));
        assert!(g_evs.iter().any(|e| e.session_key.is_none()));

        // 4. End-to-end C9 cross-source dedup: Hook event (with canonical session_key) +
        //    Log event without canonical session ID (session_key == None) awards EXP only ONCE!
        let cfg = crate::config::AppConfig::default();
        let dex = crate::data::Pokedex::load(&[1]).unwrap();
        let mut store = crate::db::Store::open(&tmp.path().join("c9_dedup.db"), "Red").unwrap();
        crate::game::GameEngine::choose_starter(&mut store, &dex, 25, None, 99999).unwrap();

        let hook_ev = crate::signals::hooks::resolve_hook_emit_event(
            "codex",
            "turn",
            None,
            Some(r#"{"type":"agent-turn-complete","turn-id":"turn-no-log-id","thread-id":"thread-hook-only"}"#),
        )
        .unwrap();
        assert!(hook_ev.session_key.is_some());
        assert!(rot_evs[0].session_key.is_none());

        let r1 =
            crate::game::GameEngine::award_signal_event(&mut store, &dex, &cfg, &hook_ev).unwrap();
        let r2 =
            crate::game::GameEngine::award_signal_event(&mut store, &dex, &cfg, &rot_evs[0])
                .unwrap();
        assert!(r1.exp_gained > 0);
        assert_eq!(
            r2.exp_gained, 0,
            "log event with session_key: None must deduplicate against hook event"
        );
    }

    #[test]
    fn h15_depth_cap_skips_symlink_dirs_and_prunes_deleted_dirs() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("claude_root");
        // Depth 1..6 nested dirs
        let d4 = root.join("d1").join("d2").join("d3").join("d4");
        let d6 = d4.join("d5").join("d6");
        fs::create_dir_all(&d6).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            // Symlink cycle back to root must not recurse infinitely
            symlink(&root, root.join("d1").join("cycle")).unwrap();
        }

        let t0 = Instant::now();
        let mut tracker = ProviderLogTracker::new("claude_code", "claude", vec![root.clone()], t0);
        tracker.set_enabled(true);
        assert!(tracker.poll(t0).is_empty());

        // Depth 4 is watched, depth 5 and 6 are NOT watched
        assert!(tracker.watched_dirs.contains_key(&d4));
        assert!(!tracker.watched_dirs.contains_key(&d4.join("d5")));
        assert!(!tracker.watched_dirs.contains_key(&d6));

        // Creating a new nested dir under d4 (depth 5) must NOT be recursed into by scan_single_dir
        let d5_new = d4.join("d5_new");
        fs::create_dir_all(&d5_new).unwrap();
        fs::write(
            d5_new.join("too_deep.jsonl"),
            "{\"type\":\"assistant\",\"stop_reason\":\"end_turn\"}\n",
        )
        .unwrap();
        let evs = tracker.poll(t0 + Duration::from_secs(2));
        assert!(evs.is_empty());
        assert!(!tracker.watched_dirs.contains_key(&d5_new));

        // Deleting a watched subdir prunes it from watched_dirs on the next poll
        let temp_sub = root.join("ephemeral");
        fs::create_dir_all(&temp_sub).unwrap();
        let _ = tracker.poll(t0 + Duration::from_secs(4));
        assert!(tracker.watched_dirs.contains_key(&temp_sub));
        fs::remove_dir_all(&temp_sub).unwrap();
        let _ = tracker.poll(t0 + Duration::from_secs(6));
        assert!(
            !tracker.watched_dirs.contains_key(&temp_sub),
            "deleted directory must be pruned from watched_dirs"
        );
    }

    #[test]
    fn h17_codex_history_jsonl_emits_only_non_exp_starting_task_update() {
        use std::io::Write;

        let tmp = TempDir::new().unwrap();
        let history = tmp.path().join("history.jsonl");
        fs::write(&history, "").unwrap();

        let t0 = Instant::now();
        let mut tracker = ProviderLogTracker::new("codex", "codex", vec![history.clone()], t0);
        tracker.set_enabled(true);
        let (evs0, upds0) = tracker.poll_with_tasks(t0, None);
        assert!(evs0.is_empty() && upds0.is_empty());

        {
            let mut f = fs::OpenOptions::new().append(true).open(&history).unwrap();
            writeln!(f, r#"{{"text":"Fix PROJ-404 login crash"}}"#).unwrap();
            writeln!(f, r#"{{"ignored":true}}"#).unwrap();
        }
        let (evs, upds) = tracker.poll_with_tasks(t0 + Duration::from_secs(2), None);
        assert!(
            evs.is_empty(),
            "history.jsonl must never emit an AiTurn SignalEvent"
        );
        assert_eq!(upds.len(), 1);
        assert_eq!(upds[0].phase, TaskPhase::Starting);
        assert_eq!(upds[0].ticket.as_deref(), Some("PROJ-404"));
    }

    #[test]
    fn h18_future_mtime_is_not_fresh_and_eviction_prefers_newest_file_mtime() {
        let now_sys = SystemTime::now();
        assert!(is_fresh_file(now_sys - Duration::from_secs(5), now_sys));
        assert!(!is_fresh_file(now_sys - Duration::from_secs(60), now_sys));
        assert!(
            !is_fresh_file(now_sys + Duration::from_secs(60), now_sys),
            "future mtime must not be treated as fresh (must seed at EOF)"
        );

        let tmp = TempDir::new().unwrap();
        let t0 = Instant::now();
        let mut tracker =
            ProviderLogTracker::new("claude_code", "claude", vec![tmp.path().to_path_buf()], t0);
        // Insert MAX_ACTIVE_FILES + 2 tracked entries where oldest file_mtime has the NEWEST last_activity
        let base_sys = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let oldest_path = tmp.path().join("oldest_mtime.jsonl");
        for i in 0..(MAX_ACTIVE_FILES + 2) {
            let p = if i == 0 {
                oldest_path.clone()
            } else {
                tmp.path().join(format!("f_{i:02}.jsonl"))
            };
            tracker.tracked.insert(
                p,
                TrackedFile {
                    identity: FileIdentity {
                        #[cfg(unix)]
                        dev: 1,
                        #[cfg(unix)]
                        ino: i as u64 + 1,
                        #[cfg(not(unix))]
                        created_ns: i as u128,
                        #[cfg(not(unix))]
                        path_hash: i as u64,
                    },
                    canonical_session_id: None,
                    is_whole_json: false,
                    prefix_hash: None,
                    offset: 0,
                    partial_buf: Vec::new(),
                    skip_until_newline: false,
                    whole_json_mtime: None,
                    whole_json_len: 0,
                    whole_json_counts: None,
                    file_mtime: base_sys + Duration::from_secs(i as u64 * 10),
                    last_mtime: None,
                    // Give oldest_mtime the most recent last_activity to prove file_mtime wins!
                    last_activity: if i == 0 {
                        t0 + Duration::from_secs(999)
                    } else {
                        t0
                    },
                },
            );
        }
        tracker.evict_excess_tracked();
        assert_eq!(tracker.tracked.len(), MAX_ACTIVE_FILES);
        assert!(
            !tracker.tracked.contains_key(&oldest_path),
            "eviction must evict oldest file_mtime to agree with reconcile_tree"
        );
    }

    #[test]
    fn m26_desktop_tracker_ignores_file_deletion_prunes_dirs_and_dedups_overlapping_roots() {
        let tmp = TempDir::new().unwrap();
        let app_root = tmp.path().join("Claude");
        let logs_dir = app_root.join("logs");
        let sub_dir = logs_dir.join("sub");
        fs::create_dir_all(&sub_dir).unwrap();

        let f_old = logs_dir.join("old.log");
        let f_new = logs_dir.join("new.log");
        fs::write(&f_old, "old").unwrap();
        // Ensure distinct mtime on f_new using File::set_modified
        fs::write(&f_new, "new").unwrap();
        let base_t = SystemTime::now() - Duration::from_secs(60);
        fs::OpenOptions::new()
            .write(true)
            .open(&f_old)
            .unwrap()
            .set_modified(base_t)
            .unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&f_new)
            .unwrap()
            .set_modified(base_t + Duration::from_secs(20))
            .unwrap();

        let t0 = Instant::now();
        // Overlapping roots [Claude/logs, Claude] just like connector_paths_for("claude_desktop")
        let mut tracker = DesktopActivityTracker::new(vec![logs_dir.clone(), app_root.clone()], t0);
        tracker.set_enabled(true);
        assert!(!tracker.poll_burst(t0));
        // 3 unique dirs: logs_dir, sub_dir, app_root — logs_dir must NOT be walked twice!
        assert_eq!(tracker.metrics.dir_visits, 3);
        assert!(tracker.dir_mtimes.contains_key(&sub_dir));

        // Delete deleted subdir -> pruned from dir_mtimes, no burst
        fs::remove_dir_all(&sub_dir).unwrap();
        assert!(!tracker.poll_burst(t0 + Duration::from_secs(2)));
        assert!(!tracker.dir_mtimes.contains_key(&sub_dir));

        // Delete newest file -> must NOT award burst, and last_newest updates downward.
        // Advance the synthetic clock by RECONCILE_MAX_BACKOFF between filesystem mutations so the
        // test does not depend on sub-15.6ms directory mtime ticks (Windows NTFS clock granularity)
        // even after exponential backoff on non-burst polls.
        let step = RECONCILE_MAX_BACKOFF;
        fs::remove_file(&f_new).unwrap();
        assert!(
            !tracker.poll_burst(t0 + Duration::from_secs(2) + step),
            "file deletion must not trigger AiTurn burst"
        );
        assert_eq!(tracker.last_newest, Some(base_t));

        // Delete remaining file -> no burst, last_newest becomes None
        fs::remove_file(&f_old).unwrap();
        assert!(!tracker.poll_burst(t0 + Duration::from_secs(2) + step * 2));
        assert_eq!(tracker.last_newest, None);

        // Fresh write after deletions triggers burst
        let f_fresh = logs_dir.join("fresh.log");
        fs::write(&f_fresh, "fresh").unwrap();
        assert!(tracker.poll_burst(t0 + Duration::from_secs(2) + step * 3));
    }

    #[test]
    fn p7_idle_jsonl_polls_perform_zero_file_reads_and_single_pass_tailing_works() {
        use std::io::Write;

        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("claude_idle");
        fs::create_dir_all(&root).unwrap();
        let sess = root.join("session.jsonl");
        let seed_line = "{\"type\":\"assistant\",\"stop_reason\":\"end_turn\",\"uuid\":\"seed-id-padding-0123456789\"}\n";
        assert!(seed_line.len() >= 64);
        fs::write(&sess, seed_line).unwrap();

        let t0 = Instant::now();
        let mut tracker = ProviderLogTracker::new("claude_code", "claude", vec![root.clone()], t0);
        tracker.set_enabled(true);
        assert!(tracker.poll(t0).is_empty());

        // Steady-state idle polling MUST execute ZERO file_reads!
        let reads_after_seed = tracker.metrics.file_reads;
        for step in 1..=10 {
            let evs = tracker.poll(t0 + Duration::from_secs(step * 2));
            assert!(evs.is_empty());
        }
        assert_eq!(
            tracker.metrics.file_reads, reads_after_seed,
            "idle JSONL polls must perform 0 File::open / file_reads when (identity, len, mtime) unchanged"
        );

        // Appending a new JSONL line reads via the single handle and parses once cleanly.
        {
            let mut f = fs::OpenOptions::new().append(true).open(&sess).unwrap();
            writeln!(
                f,
                r#"{{"type":"assistant","stop_reason":"end_turn","uuid":"turn-2","sessionId":"sess-p7"}}"#
            )
            .unwrap();
        }
        let evs = tracker.poll(t0 + Duration::from_secs(25));
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].kind, TaskSignalKind::AiTurn);
        assert_eq!(
            evs[0].session_key.as_deref(),
            Some(format!("claude:{}", hash_hex("sess-p7")).as_str())
        );
        assert_eq!(
            evs[0].event_key.as_deref(),
            Some(format!("evt:claude:turn:{}", hash_hex("turn-2")).as_str())
        );

        // Subsequent idle polls after append ALSO perform ZERO file_reads!
        let reads_after_append = tracker.metrics.file_reads;
        for step in 1..=5 {
            assert!(tracker.poll(t0 + Duration::from_secs(25 + step * 2)).is_empty());
        }
        assert_eq!(tracker.metrics.file_reads, reads_after_append);

        // Malformed non-JSON synthetic line still falls back to parse_log_line_details.
        {
            let mut f = fs::OpenOptions::new().append(true).open(&sess).unwrap();
            writeln!(f, r#"{{"type":"assistant","stop_reason":"end_turn""#).unwrap();
        }
        let malformed_evs = tracker.poll(t0 + Duration::from_secs(40));
        assert_eq!(malformed_evs.len(), 1);
        assert_eq!(malformed_evs[0].kind, TaskSignalKind::AiTurn);
    }

    #[test]
    fn p9_session_cooldown_filter_prunes_expired_entries_past_64_keys() {
        let t0 = Instant::now();
        let mut filter = SessionCooldownFilter::new(Duration::from_secs(12), Duration::from_secs(20));

        // Populate 80 distinct sessions at t0 for both AiTurn and ToolBurst.
        for i in 0..80 {
            let turn_ev = SignalEvent {
                provider: "codex".to_string(),
                kind: TaskSignalKind::AiTurn,
                summary: "turn".to_string(),
                source: SignalSource::Log,
                event_key: None,
                session_key: Some(format!("codex:sess-{i}")),
                task_update: None,
            };
            assert!(filter.allow(&turn_ev, t0));

            let tool_ev = SignalEvent {
                provider: "codex".to_string(),
                kind: TaskSignalKind::ToolBurst,
                summary: "tool".to_string(),
                source: SignalSource::Log,
                event_key: None,
                session_key: Some(format!("codex:sess-{i}")),
                task_update: None,
            };
            assert!(filter.allow(&tool_ev, t0));
        }
        assert_eq!(filter.turns.len(), 80);
        assert_eq!(filter.tools.len(), 80);

        // Advance past both cooldown windows and submit 1 new event -> expired 80 keys are pruned!
        let t_later = t0 + Duration::from_secs(30);
        let fresh_turn = SignalEvent {
            provider: "codex".to_string(),
            kind: TaskSignalKind::AiTurn,
            summary: "turn".to_string(),
            source: SignalSource::Log,
            event_key: None,
            session_key: Some("codex:sess-fresh".to_string()),
            task_update: None,
        };
        assert!(filter.allow(&fresh_turn, t_later));
        assert_eq!(filter.turns.len(), 1);

        let fresh_tool = SignalEvent {
            provider: "codex".to_string(),
            kind: TaskSignalKind::ToolBurst,
            summary: "tool".to_string(),
            source: SignalSource::Log,
            event_key: None,
            session_key: Some("codex:sess-fresh".to_string()),
            task_update: None,
        };
        assert!(filter.allow(&fresh_tool, t_later));
        assert_eq!(filter.tools.len(), 1);
    }

    #[test]
    fn p9_oversized_gemini_json_over_8_mib_is_skipped_without_reading() {
        let tmp = TempDir::new().unwrap();
        let gem_dir = tmp.path().join("gemini_huge");
        fs::create_dir_all(&gem_dir).unwrap();
        let huge = gem_dir.join("huge_chat.json");
        let f = File::create(&huge).unwrap();
        f.set_len(MAX_GEMINI_JSON_BYTES + 1).unwrap();

        let mut metrics = LogTailMetrics::default();
        assert!(read_bounded_gemini_json(&huge, Some(&mut metrics)).is_none());
        assert_eq!(
            metrics.file_reads, 0,
            "oversized Gemini JSON must be skipped via metadata length check before reading"
        );
        assert_eq!(metrics.bytes_read, 0);

        // ProviderLogTracker also skips the >8 MiB Gemini JSON cleanly across seed + polls with 0 reads.
        let t0 = Instant::now();
        let mut tracker = ProviderLogTracker::new("gemini", "gemini", vec![gem_dir.clone()], t0);
        tracker.set_enabled(true);
        assert!(tracker.poll(t0).is_empty());
        assert!(tracker.poll(t0 + Duration::from_secs(2)).is_empty());
        assert_eq!(tracker.metrics.file_reads, 0);
        assert_eq!(tracker.metrics.bytes_read, 0);
    }

    #[test]
    fn antigravity_two_sessions_isolate_keys_and_hover_card_prefers_running_session() {
        use crate::signals::task_context::SessionTaskTracker;
        use std::io::Write;

        let tmp = TempDir::new().unwrap();
        let brain = tmp.path().join("brain");
        let uuid1 = "11111111-1111-4111-8111-111111111111";
        let uuid2 = "22222222-2222-4222-8222-222222222222";
        let log1 = brain
            .join(uuid1)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        let log2 = brain
            .join(uuid2)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        fs::create_dir_all(log1.parent().unwrap()).unwrap();
        fs::create_dir_all(log2.parent().unwrap()).unwrap();
        fs::write(&log1, "").unwrap();
        fs::write(&log2, "").unwrap();

        let t0 = Instant::now();
        let mut tracker =
            ProviderLogTracker::new("antigravity", "agy", vec![brain.clone()], t0);
        tracker.set_enabled(true);
        let _ = tracker.poll_with_tasks(t0, None);

        // Session 1 starts "run local ci to check", runs a tool, then finishes.
        {
            let mut f1 = fs::OpenOptions::new().append(true).open(&log1).unwrap();
            writeln!(
                f1,
                r#"{{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>\nrun local ci to check\n</USER_REQUEST>"}}"#
            )
            .unwrap();
            writeln!(
                f1,
                r#"{{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Local CI passed!"}}"#
            )
            .unwrap();
        }
        // Session 2 starts "fix agent hover state" and runs an active tool call.
        {
            let mut f2 = fs::OpenOptions::new().append(true).open(&log2).unwrap();
            writeln!(
                f2,
                r#"{{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>\nfix agent hover state\n</USER_REQUEST>"}}"#
            )
            .unwrap();
            writeln!(
                f2,
                r#"{{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","tool_calls":[{{"name":"edit_file","args":{{"Path":"/repo/src/signals/log_tail.rs"}}}}]}}"#
            )
            .unwrap();
        }

        let t1 = t0 + Duration::from_secs(2);
        let (evs, upds) = tracker.poll_with_tasks(t1, None);
        let expected_k1 = format!("agy:{}", hash_hex(uuid1));
        let expected_k2 = format!("agy:{}", hash_hex(uuid2));
        assert_ne!(expected_k1, expected_k2);

        let mut task_tracker = SessionTaskTracker::default();
        for u in &upds {
            task_tracker.observe(u, t1);
        }
        for ev in &evs {
            if let Some(ref u) = ev.task_update {
                task_tracker.observe(u, t1);
            }
        }
        assert!(evs.iter().any(|e| e.session_key.as_deref() == Some(expected_k1.as_str())));
        assert!(evs.iter().any(|e| e.session_key.as_deref() == Some(expected_k2.as_str())));

        // Even if Session 1 finishes AFTER Session 2's tool step, Session 2 (still running!) MUST win on hover card!
        {
            let mut f1 = fs::OpenOptions::new().append(true).open(&log1).unwrap();
            writeln!(
                f1,
                r#"{{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","content":"All green!"}}"#
            )
            .unwrap();
        }
        let t2 = t1 + Duration::from_secs(5);
        let (evs2, upds2) = tracker.poll_with_tasks(t2, None);
        for u in &upds2 {
            task_tracker.observe(u, t2);
        }
        for ev in &evs2 {
            if let Some(ref u) = ev.task_update {
                task_tracker.observe(u, t2);
            }
        }

        let display = task_tracker
            .active_display(t2)
            .expect("running session 2 must be displayed");
        assert_eq!(display.phase, TaskPhase::Doing);
        assert!(
            display.label.contains("fix agent hover state"),
            "hover card must display running session 2, not finished session 1: {:?}",
            display
        );
        assert_eq!(display.other_running_count, 0);
    }

    #[test]
    fn mid_session_startup_backfill_recovers_topic_and_phase_with_zero_exp_replay() {
        let tmp = TempDir::new().unwrap();
        let brain = tmp.path().join("brain");
        let uuid = "33333333-3333-4333-8333-333333333333";
        let log = brain
            .join(uuid)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        fs::create_dir_all(log.parent().unwrap()).unwrap();

        // Write a >256 KiB active transcript whose initial USER_INPUT is at the head and latest
        // PLANNER_RESPONSE(tool_calls) is at the tail (already running when PokeCompanion launches).
        let mut body = String::from(
            "{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>\\nFix PROJ-888 hover card race\\n</USER_REQUEST>\"}\n",
        );
        let filler = format!(
            "{{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"GENERIC\",\"content\":\"{}\"}}\n",
            "x".repeat(4096)
        );
        for _ in 0..70 {
            body.push_str(&filler);
        }
        body.push_str(
            "{\"step_index\":72,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"tool_calls\":[{\"name\":\"run_command\",\"args\":{\"CommandLine\":\"\\\"cargo test\\\"\"}}]}\n",
        );
        assert!(body.len() as u64 > MAX_BACKFILL_TAIL_BYTES);
        fs::write(&log, &body).unwrap();

        let t0 = Instant::now();
        let mut tracker = ProviderLogTracker::new("antigravity", "agy", vec![brain], t0);
        tracker.set_enabled(true);

        // Seed tick MUST emit zero EXP SignalEvents and zero live TaskUpdates, while producing 1 SeededTask!
        let (evs, upds) = tracker.poll_with_tasks(t0, None);
        assert!(evs.is_empty(), "startup backfill must never replay EXP");
        assert!(upds.is_empty(), "startup backfill must not emit live speech TaskUpdates");

        let seeds = tracker.take_seeded_tasks();
        assert_eq!(seeds.len(), 1);
        let s = &seeds[0].update;
        assert_eq!(s.phase, TaskPhase::Doing);
        assert_eq!(s.ticket.as_deref(), Some("PROJ-888"));
        assert_eq!(s.topic.as_deref(), Some("Fix hover card race"));
        assert_eq!(
            s.session_key.as_deref(),
            Some(format!("agy:{}", hash_hex(uuid)).as_str())
        );
    }

    #[test]
    fn claude_subagents_and_gemini_non_chat_jsons_are_filtered_and_uuid_stems_extracted() {
        let tmp = TempDir::new().unwrap();
        let claude_uuid = "44444444-4444-4444-8444-444444444444";
        let parent_log = tmp
            .path()
            .join("proj")
            .join(format!("{claude_uuid}.jsonl"));
        let subagent_log = tmp
            .path()
            .join("proj")
            .join(claude_uuid)
            .join("subagents")
            .join("agent-sub1.jsonl");
        assert!(is_target_log_file(&parent_log, "claude"));
        assert!(!is_target_log_file(&subagent_log, "claude"));
        assert_eq!(
            initial_canonical_session_id(&parent_log, "claude").as_deref(),
            Some(claude_uuid)
        );

        // Gemini filters out non-chat JSON metadata/checkpoints while keeping real chat sessions
        assert!(is_target_log_file(
            Path::new("/tmp/proj/chats/session-2026-12-29.json"),
            "gemini"
        ));
        assert!(!is_target_log_file(Path::new("/tmp/proj/logs.json"), "gemini"));
        assert!(!is_target_log_file(
            Path::new("/tmp/proj/settings.json"),
            "gemini"
        ));
        assert!(!is_target_log_file(
            Path::new("/tmp/proj/checkpoints/snap.json"),
            "gemini"
        ));
        assert!(!is_target_log_file(
            Path::new("/tmp/proj/telemetry_cache.json"),
            "gemini"
        ));

        // Electron desktop noise filtering
        for dir in ["Cache", "GPUCache", "Code Cache", "Network", "Crashpad", "Sentry", "claude-code-vm"] {
            assert!(is_ignored_desktop_dir(dir), "should ignore dir {dir}");
        }
        assert!(!is_ignored_desktop_dir("IndexedDB"));
        for f in [
            "Cookies",
            "Preferences",
            "window-state.json",
            "main.log",
            "renderer.log",
            "mcp-server-git.log",
            "updater.log",
            "foo.tmp",
            "SingletonLock",
        ] {
            assert!(is_ignored_desktop_file(f), "should ignore file {f}");
        }
        assert!(!is_ignored_desktop_file("conversation_01.ldb"));
    }
}
