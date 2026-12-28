use crate::game::TaskSignalKind;
use crate::signals::adapters::parse_log_line_details;
use crate::signals::task_context::{
    TaskPhase, TaskUpdate, ToolAction, classify_snag, classify_tool_call, extract_ticket,
    extract_topic, unwrap_user_prompt,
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
    session_key: String,
    is_whole_json: bool,
    prefix_hash: Option<u64>,
    offset: u64,
    partial_buf: Vec<u8>,
    skip_until_newline: bool,
    whole_json_mtime: Option<SystemTime>,
    whole_json_len: u64,
    whole_json_counts: Option<GeminiJsonBaseline>,
    last_activity: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GeminiJsonBaseline {
    turns: usize,
    tools: usize,
    user_msgs: usize,
    errors: usize,
}

#[derive(Debug, Clone)]
struct GeminiJsonSnapshot {
    baseline: GeminiJsonBaseline,
    latest_user_prompt: Option<String>,
    latest_tool_action: Option<(ToolAction, Option<PathBuf>)>,
    latest_error_text: Option<String>,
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
    watched_dirs: HashMap<PathBuf, Option<SystemTime>>,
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
            watched_dirs: HashMap::new(),
            reconcile_backoff: RECONCILE_MIN_BACKOFF,
            last_reconcile: now,
            metrics: LogTailMetrics::default(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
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
        self.watched_dirs.clear();
        self.reconcile_backoff = RECONCILE_MIN_BACKOFF;
    }

    /// Updates roots if configuration/platform paths changed.
    pub fn set_roots(&mut self, roots: Vec<PathBuf>) {
        if self.roots != roots {
            self.roots = roots;
            self.seeded = false;
            self.tracked.clear();
            self.watched_dirs.clear();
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
        if !self.enabled {
            return (Vec::new(), Vec::new());
        }

        if !self.seeded {
            self.seed_all(now);
            return (Vec::new(), Vec::new());
        }

        // 1. Cheap directory mtime check: only scan directories whose mtime actually changed!
        let mut changed_dirs = Vec::new();
        let watched_keys: Vec<PathBuf> = self.watched_dirs.keys().cloned().collect();
        for dir in watched_keys {
            self.metrics.file_stats += 1;
            let cur_mtime = fs::metadata(&dir).and_then(|m| m.modified()).ok();
            let prev_mtime = self.watched_dirs.get(&dir).copied().flatten();
            if cur_mtime != prev_mtime {
                self.watched_dirs.insert(dir.clone(), cur_mtime);
                if cur_mtime.is_some() {
                    changed_dirs.push(dir);
                }
            }
        }
        // Also check direct root files (e.g. ~/.codex/history.jsonl) or roots that newly appeared
        for root in self.roots.clone() {
            if !self.watched_dirs.contains_key(&root) && !self.tracked.contains_key(&root) {
                self.metrics.file_stats += 1;
                if let Ok(meta) = fs::metadata(&root) {
                    if meta.is_dir() {
                        changed_dirs.push(root);
                    } else if meta.is_file() && is_target_log_file(&root, self.adapter_key) {
                        self.register_discovered_file(root, &meta, false, now);
                    }
                }
            }
        }

        let mut discovered_any = false;
        for dir in changed_dirs {
            if self.scan_single_dir(&dir, false, now) {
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
            let found_new = self.reconcile_tree(now);
            if found_new {
                self.reconcile_backoff = RECONCILE_MIN_BACKOFF;
            } else {
                self.reconcile_backoff = (self.reconcile_backoff * 2).min(RECONCILE_MAX_BACKOFF);
            }
        }

        // 2. Poll all tracked active files incrementally
        let mut events = Vec::new();
        let mut task_updates = Vec::new();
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
                        &mut task_updates,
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
                        &mut task_updates,
                    );
                }
            }
        }

        for p in missing_paths {
            self.tracked.remove(&p);
        }
        self.evict_excess_tracked();

        (events, task_updates)
    }

    fn seed_all(&mut self, now: Instant) {
        self.tracked.clear();
        self.watched_dirs.clear();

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
        candidates.truncate(MAX_ACTIVE_FILES);
        for (_, path, meta) in candidates {
            self.register_discovered_file(path, &meta, true, now);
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
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                self.walk_for_candidates(&path, depth + 1, candidates);
            } else if is_target_log_file(&path, self.adapter_key) {
                let fmtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                candidates.push((fmtime, path, meta));
            }
        }
    }

    fn scan_single_dir(&mut self, dir: &Path, seed_at_eof: bool, now: Instant) -> bool {
        self.metrics.dir_visits += 1;
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        let mut found_new = false;
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                if !self.watched_dirs.contains_key(&path) {
                    let dmtime = meta.modified().ok();
                    self.watched_dirs.insert(path.clone(), dmtime);
                    if self.scan_single_dir(&path, seed_at_eof, now) {
                        found_new = true;
                    }
                }
            } else if is_target_log_file(&path, self.adapter_key) && !self.tracked.contains_key(&path)
            {
                let fresh = meta
                    .modified()
                    .map(|t| SystemTime::now().duration_since(t).unwrap_or_default() < Duration::from_secs(30))
                    .unwrap_or(false);
                self.register_discovered_file(path, &meta, seed_at_eof || !fresh, now);
                found_new = true;
            }
        }
        found_new
    }

    fn reconcile_tree(&mut self, now: Instant) -> bool {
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

        let mut found_new = false;
        candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, path, meta) in candidates.into_iter().take(MAX_ACTIVE_FILES) {
            if !self.tracked.contains_key(&path) {
                let fresh = meta
                    .modified()
                    .map(|t| SystemTime::now().duration_since(t).unwrap_or_default() < Duration::from_secs(30))
                    .unwrap_or(false);
                self.register_discovered_file(path, &meta, !fresh, now);
                found_new = true;
            }
        }
        found_new
    }

    fn register_discovered_file(
        &mut self,
        path: PathBuf,
        meta: &fs::Metadata,
        seed_at_eof: bool,
        now: Instant,
    ) {
        let identity = FileIdentity::from_meta(&path, meta);
        let session_key = format!("{}:{}", normalize_provider_key(&self.provider_id), identity.opaque_hex());
        let whole_json = is_whole_json_file(&path);

        let (offset, prefix_hash, whole_json_mtime, whole_json_len, whole_json_counts) =
            if whole_json {
                if seed_at_eof {
                    let mtime = meta.modified().ok();
                    let len = meta.len();
                    let snap = read_and_parse_gemini_json(&path, &mut self.metrics);
                    if let Some(s) = snap {
                        (0, None, mtime, len, Some(s.baseline))
                    } else {
                        // Partial/corrupt JSON at seed time: leave baseline unset so next valid parse establishes it.
                        (0, None, None, 0, None)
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
                    )
                }
            } else if seed_at_eof {
                let len = meta.len();
                let prefix = read_prefix_hash(&path, &mut self.metrics);
                (len, prefix, None, 0, None)
            } else {
                (0, None, None, 0, None)
            };

        self.tracked.insert(
            path,
            TrackedFile {
                identity,
                session_key,
                is_whole_json: whole_json,
                prefix_hash,
                offset,
                partial_buf: Vec::new(),
                skip_until_newline: false,
                whole_json_mtime,
                whole_json_len,
                whole_json_counts,
                last_activity: now,
            },
        );
    }

    fn evict_excess_tracked(&mut self) {
        if self.tracked.len() <= MAX_ACTIVE_FILES {
            return;
        }
        let mut order: Vec<(Instant, PathBuf)> = self
            .tracked
            .iter()
            .map(|(p, t)| (t.last_activity, p.clone()))
            .collect();
        order.sort_by_key(|(ts, _)| *ts);
        let to_remove = self.tracked.len().saturating_sub(MAX_ACTIVE_FILES);
        for (_, path) in order.into_iter().take(to_remove) {
            self.tracked.remove(&path);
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
        events: &mut Vec<SignalEvent>,
        task_updates: &mut Vec<TaskUpdate>,
    ) {
        let mtime = meta.modified().ok();
        let len = meta.len();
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

        let Some(prev) = tf.whole_json_counts else {
            // Baseline established after a partial seed file became valid JSON.
            tf.whole_json_counts = Some(snap.baseline);
            return;
        };
        tf.whole_json_counts = Some(snap.baseline);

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
            task_updates.push(TaskUpdate {
                provider: provider_id.to_string(),
                session_key: Some(tf.session_key.clone()),
                phase: TaskPhase::Starting,
                ticket: prompt_ticket.clone(),
                topic: prompt_topic.clone(),
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: None,
            });
        }

        if snap.baseline.errors > prev.errors {
            let snag = snap
                .latest_error_text
                .as_deref()
                .map(classify_snag)
                .unwrap_or_else(|| "command failed".to_string());
            task_updates.push(TaskUpdate {
                provider: provider_id.to_string(),
                session_key: Some(tf.session_key.clone()),
                phase: TaskPhase::HitSnag,
                ticket: prompt_ticket.clone(),
                topic: prompt_topic.clone(),
                action: None,
                snag: Some(snag),
                commit_subject: None,
                cwd_hint: None,
            });
        }

        if snap.baseline.turns > prev.turns {
            let turns = snap.baseline.turns;
            events.push(SignalEvent {
                provider: provider_id.to_string(),
                kind: TaskSignalKind::AiTurn,
                summary: format!("{} turn completed", display_provider(provider_id)),
                source: SignalSource::Log,
                event_key: Some(format!("json:{}:{}:turn:{turns}", adapter_key, tf.session_key)),
                session_key: Some(tf.session_key.clone()),
                task_update: Some(TaskUpdate {
                    provider: provider_id.to_string(),
                    session_key: Some(tf.session_key.clone()),
                    phase: TaskPhase::Finished,
                    ticket: prompt_ticket,
                    topic: prompt_topic,
                    action: None,
                    snag: None,
                    commit_subject: None,
                    cwd_hint: None,
                }),
            });
        } else if snap.baseline.tools > prev.tools {
            let tools = snap.baseline.tools;
            let (action, cwd_hint) = match snap.latest_tool_action {
                Some((a, c)) => (Some(a), c),
                None => (None, None),
            };
            events.push(SignalEvent {
                provider: provider_id.to_string(),
                kind: TaskSignalKind::ToolBurst,
                summary: format!("{} tool execution", display_provider(provider_id)),
                source: SignalSource::Log,
                event_key: Some(format!("json:{}:{}:tool:{tools}", adapter_key, tf.session_key)),
                session_key: Some(tf.session_key.clone()),
                task_update: Some(TaskUpdate {
                    provider: provider_id.to_string(),
                    session_key: Some(tf.session_key.clone()),
                    phase: TaskPhase::Doing,
                    ticket: prompt_ticket,
                    topic: prompt_topic,
                    action,
                    snag: None,
                    commit_subject: None,
                    cwd_hint,
                }),
            });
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
        events: &mut Vec<SignalEvent>,
        task_updates: &mut Vec<TaskUpdate>,
    ) {
        let cur_identity = FileIdentity::from_meta(path, meta);
        let cur_len = meta.len();

        // Detect rotation or truncation explicitly via identity, size, or 64-byte header prefix change.
        let mut rotated = cur_identity != tf.identity || cur_len < tf.offset;
        if !rotated && tf.offset >= 64 {
            let cur_prefix = read_prefix_hash(path, metrics);
            if should_rotate_on_prefix(tf.prefix_hash, cur_prefix) {
                rotated = true;
            }
        }

        if rotated {
            tf.identity = cur_identity;
            tf.session_key = format!(
                "{}:{}",
                normalize_provider_key(provider_id),
                cur_identity.opaque_hex()
            );
            tf.offset = 0;
            tf.partial_buf.clear();
            tf.skip_until_newline = false;
            tf.prefix_hash = read_prefix_hash(path, metrics);
        }

        if cur_len == tf.offset {
            return;
        }

        let Ok(mut file) = File::open(path) else {
            return;
        };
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

        if tf.prefix_hash.is_none() && tf.offset >= 64 {
            tf.prefix_hash = read_prefix_hash(path, metrics);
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

                let (extracted_id, extracted_session) = extract_json_event_and_session(trimmed);
                let session_key = extracted_session
                    .map(|s| format!("{}:{}", normalize_provider_key(provider_id), hash_hex(&s)))
                    .unwrap_or_else(|| tf.session_key.clone());

                if is_codex_history {
                    let (ticket, topic) =
                        extract_codex_history_prompt(trimmed, custom_ticket_pattern);
                    let event_key = match extracted_id {
                        Some(id) => format!(
                            "evt:{}:{}:{}",
                            normalize_provider_key(provider_id),
                            TaskSignalKind::AiTurn.key(),
                            hash_hex(&id)
                        ),
                        None => format!(
                            "jsonl:{}:{}:{}:{}",
                            adapter_key,
                            tf.identity.opaque_hex(),
                            TaskSignalKind::AiTurn.key(),
                            line_end_offset
                        ),
                    };
                    events.push(SignalEvent {
                        provider: provider_id.to_string(),
                        kind: TaskSignalKind::AiTurn,
                        summary: "Codex prompt completed".to_string(),
                        source: SignalSource::Log,
                        event_key: Some(event_key),
                        session_key: Some(session_key.clone()),
                        task_update: Some(TaskUpdate {
                            provider: provider_id.to_string(),
                            session_key: Some(session_key),
                            phase: TaskPhase::Starting,
                            ticket,
                            topic,
                            action: None,
                            snag: None,
                            commit_subject: None,
                            cwd_hint: None,
                        }),
                    });
                } else {
                    let parsed = parse_log_line_details(
                        adapter_key,
                        provider_id,
                        Some(session_key.clone()),
                        trimmed,
                        custom_ticket_pattern,
                    );
                    if let Some((kind, summary)) = parsed.signal {
                        let event_key = match extracted_id {
                            Some(id) => format!(
                                "evt:{}:{}:{}",
                                normalize_provider_key(provider_id),
                                kind.key(),
                                hash_hex(&id)
                            ),
                            None => format!(
                                "jsonl:{}:{}:{}:{}",
                                adapter_key,
                                tf.identity.opaque_hex(),
                                kind.key(),
                                line_end_offset
                            ),
                        };

                        events.push(SignalEvent {
                            provider: provider_id.to_string(),
                            kind,
                            summary,
                            source: SignalSource::Log,
                            event_key: Some(event_key),
                            session_key: Some(session_key),
                            task_update: parsed.task_update,
                        });
                    } else if let Some(upd) = parsed.task_update {
                        task_updates.push(upd);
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

        // Fast check: stat watched directories only (zero read_dir calls while idle!)
        let mut dir_changed = false;
        let dirs: Vec<PathBuf> = self.dir_mtimes.keys().cloned().collect();
        for dir in dirs {
            self.metrics.file_stats += 1;
            let cur = fs::metadata(&dir).and_then(|m| m.modified()).ok();
            let prev = self.dir_mtimes.get(&dir).copied().flatten();
            if cur != prev {
                self.dir_mtimes.insert(dir, cur);
                if cur.is_some() {
                    dir_changed = true;
                }
            }
        }

        if dir_changed {
            self.reconcile_backoff = RECONCILE_MIN_BACKOFF;
            self.last_reconcile = now;
            let newest = self.walk_mtimes(false);
            if newest.is_some() && newest != self.last_newest {
                self.last_newest = newest;
                return true;
            }
            return false;
        }

        if now.duration_since(self.last_reconcile) >= self.reconcile_backoff {
            self.last_reconcile = now;
            self.metrics.reconcile_walks += 1;
            let newest = self.walk_mtimes(false);
            if newest.is_some() && newest != self.last_newest {
                self.last_newest = newest;
                self.reconcile_backoff = RECONCILE_MIN_BACKOFF;
                return true;
            }
            self.reconcile_backoff = (self.reconcile_backoff * 2).min(RECONCILE_MAX_BACKOFF);
        }

        false
    }

    fn walk_mtimes(&mut self, record_dirs: bool) -> Option<SystemTime> {
        let mut best: Option<SystemTime> = None;
        for root in self.roots.clone() {
            self.metrics.file_stats += 1;
            if root.exists() {
                self.walk_dir_mtime(&root, 0, record_dirs, &mut best);
            }
        }
        best
    }

    fn walk_dir_mtime(
        &mut self,
        dir: &Path,
        depth: usize,
        record_dirs: bool,
        best: &mut Option<SystemTime>,
    ) {
        if depth > 2 {
            return;
        }
        if record_dirs || !self.dir_mtimes.contains_key(dir) {
            let dmtime = fs::metadata(dir).and_then(|m| m.modified()).ok();
            self.dir_mtimes.insert(dir.to_path_buf(), dmtime);
        }
        self.metrics.dir_visits += 1;
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                self.walk_dir_mtime(&entry.path(), depth + 1, record_dirs, best);
            } else if let Ok(mtime) = meta.modified()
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
    let mut snap = GeminiJsonSnapshot {
        baseline: GeminiJsonBaseline {
            turns: 0,
            tools: 0,
            user_msgs: 0,
            errors: 0,
        },
        latest_user_prompt: None,
        latest_tool_action: None,
        latest_error_text: None,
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
                if let Some(txt) = map
                    .get("content")
                    .or_else(|| map.get("text"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    snap.latest_user_prompt = Some(txt.to_string());
                }
            }
            if matches!(ty, Some("gemini")) || matches!(role, Some("model")) {
                snap.baseline.turns += 1;
            }
            for key in ["toolCalls", "functionCall"] {
                if let Some(val) = map.get(key) {
                    match val {
                        Value::Array(arr) if !arr.is_empty() => {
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
                            snap.baseline.tools += 1;
                            let name = val.get("name").and_then(Value::as_str).unwrap_or("tool");
                            let args = val.get("args").or_else(|| val.get("arguments"));
                            snap.latest_tool_action = Some(classify_tool_call(name, args, None));
                        }
                        _ => {}
                    }
                }
            }
            if map.get("isError").and_then(Value::as_bool) == Some(true)
                || map
                    .get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.eq_ignore_ascii_case("error"))
            {
                snap.baseline.errors += 1;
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

fn read_and_parse_gemini_json(path: &Path, metrics: &mut LogTailMetrics) -> Option<GeminiJsonSnapshot> {
    metrics.file_reads += 1;
    let raw = fs::read_to_string(path).ok()?;
    metrics.bytes_read += raw.len() as u64;
    parse_gemini_json_snapshot(&raw)
}

fn extract_codex_history_prompt(
    line: &str,
    custom_ticket_pattern: Option<&str>,
) -> (Option<String>, Option<String>) {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(line) else {
        return (None, None);
    };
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
    let mut buf = [0u8; 64];
    metrics.file_reads += 1;
    let n = file.read(&mut buf).ok()?;
    if n < 64 {
        return None;
    }
    Some(fnv1a_64(&buf[..n]))
}

fn extract_json_event_and_session(line: &str) -> (Option<String>, Option<String>) {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(line) else {
        return (None, None);
    };
    let event_id = ["uuid", "turn_id", "turn-id", "message_id", "requestId", "id"]
        .iter()
        .find_map(|k| map.get(*k).and_then(Value::as_str).map(str::to_string))
        .or_else(|| {
            map.get("message")
                .and_then(Value::as_object)
                .and_then(|m| m.get("id").and_then(Value::as_str))
                .map(str::to_string)
        });
    let session_id = ["sessionId", "session_id", "thread-id", "thread_id", "conversation_id"]
        .iter()
        .find_map(|k| map.get(*k).and_then(Value::as_str).map(str::to_string));
    (event_id, session_id)
}

pub fn is_whole_json_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("json")
}

pub fn is_target_log_file(path: &Path, adapter_key: &str) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    match adapter_key {
        "claude" | "codex" => ext == "jsonl",
        "agy" => name == "transcript.jsonl",
        "gemini" => ext == "json" || ext == "jsonl",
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
                    && now.duration_since(prev) < self.turn_window
                {
                    return false;
                }
                self.turns.insert(key, now);
                true
            }
            TaskSignalKind::ToolBurst => {
                if let Some(&prev) = self.tools.get(&key)
                    && now.duration_since(prev) < self.tool_window
                {
                    return false;
                }
                self.tools.insert(key, now);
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
}
