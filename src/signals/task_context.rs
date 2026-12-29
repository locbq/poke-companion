use crate::signals::connectors::app_display_name;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Distinct lifecycle phases for task-aware partner speech.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskPhase {
    Starting,
    Doing,
    HitSnag,
    Waiting,
    Finished,
    Committed,
}

impl TaskPhase {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Starting => "Starting",
            Self::Doing => "Working",
            Self::HitSnag => "Hit a snag",
            Self::Waiting => "Waiting",
            Self::Finished => "Done",
            Self::Committed => "Committed",
        }
    }

    /// Returns `true` while an AI turn is actively in progress (drives `Coding...` mood and
    /// hover card priority over paused/completed sessions).
    pub fn is_running(self) -> bool {
        matches!(self, Self::Starting | Self::Doing | Self::HitSnag)
    }
}

/// High-level category for mid-task AI tool steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCategory {
    Reading,
    Searching,
    Editing,
    Testing,
    Building,
    Git,
    Web,
    Running,
    Other,
}

/// Sanitized, basename-only description of an active tool step.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ToolAction {
    pub category: ToolCategory,
    pub target: Option<String>,
}

impl ToolAction {
    pub fn short_phrase(&self) -> String {
        match (self.category, self.target.as_deref()) {
            (ToolCategory::Reading, Some(t)) => format!("reading {t}"),
            (ToolCategory::Reading, None) => "reading code".to_string(),
            (ToolCategory::Searching, Some(t)) => format!("searching {t}"),
            (ToolCategory::Searching, None) => "searching the repo".to_string(),
            (ToolCategory::Editing, Some(t)) => format!("editing {t}"),
            (ToolCategory::Editing, None) => "editing code".to_string(),
            (ToolCategory::Testing, Some(t)) => format!("running {t}"),
            (ToolCategory::Testing, None) => "running tests".to_string(),
            (ToolCategory::Building, Some(t)) => format!("building {t}"),
            (ToolCategory::Building, None) => "running the build".to_string(),
            (ToolCategory::Git, Some(t)) => format!("running {t}"),
            (ToolCategory::Git, None) => "checking git".to_string(),
            (ToolCategory::Web, Some(t)) => format!("checking {t}"),
            (ToolCategory::Web, None) => "looking up docs".to_string(),
            (ToolCategory::Running, Some(t)) => format!("running {t}"),
            (ToolCategory::Running, None) => "running a command".to_string(),
            (ToolCategory::Other, Some(t)) => format!("using {t}"),
            (ToolCategory::Other, None) => "working on a step".to_string(),
        }
    }
}

/// Ephemeral task/ticket context emitted by log, hook, or git parsers.
/// Raw prompts are distilled before leaving the parser and are never persisted to `save.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskUpdate {
    pub provider: String,
    pub session_key: Option<String>,
    pub phase: TaskPhase,
    pub ticket: Option<String>,
    pub topic: Option<String>,
    pub action: Option<ToolAction>,
    pub snag: Option<String>,
    pub commit_subject: Option<String>,
    #[serde(skip)]
    pub cwd_hint: Option<PathBuf>,
}

/// Fully resolved ephemeral task snapshot passed into the speech generator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskContext {
    pub provider: String,
    pub session_key: Option<String>,
    pub phase: TaskPhase,
    pub ticket: Option<String>,
    pub topic: Option<String>,
    pub action: Option<ToolAction>,
    pub snag: Option<String>,
    pub commit_subject: Option<String>,
    pub repo_name: Option<String>,
    pub app_name: String,
    pub multi_session: bool,
}

impl TaskContext {
    /// Returns a compact provider tag like `[Claude]` when 2+ sessions are active concurrently.
    pub fn provider_prefix(&self) -> String {
        if !self.multi_session {
            return String::new();
        }
        let short = match self.provider.as_str() {
            "claude_code" | "claude" => "Claude",
            "claude_desktop" => "Claude",
            "codex" => "Codex",
            "chatgpt_desktop" => "ChatGPT",
            "antigravity" | "agy" => "Agy",
            "gemini" => "Gemini",
            other => other,
        };
        format!("[{short}] ")
    }

    /// Concise subject phrase ordered by concreteness:
    /// `Ticket: topic` -> `Ticket` -> `topic` -> `repo_name` -> `app_name`.
    pub fn subject_label(&self, include_topic_with_ticket: bool) -> String {
        match (self.ticket.as_deref(), self.topic.as_deref()) {
            (Some(tk), Some(tp)) if include_topic_with_ticket => {
                format!("{tk}: {}", truncate_words(tp, 72))
            }
            (Some(tk), _) => tk.to_string(),
            (None, Some(tp)) => truncate_words(tp, 96),
            (None, None) => self
                .repo_name
                .clone()
                .unwrap_or_else(|| self.app_name.clone()),
        }
    }

    pub fn has_specific_context(&self) -> bool {
        self.ticket.is_some()
            || self.topic.is_some()
            || self.action.is_some()
            || self.commit_subject.is_some()
            || self.snag.is_some()
    }
}

/// Optional user-pinned task (`poke task PROJ-123 ...` or Trainer Hub UI), stored only in
/// the ephemeral runtime directory (`runtime/pinned_task.json`, owner-only permissions).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedTask {
    pub raw: String,
    pub ticket: Option<String>,
    pub topic: Option<String>,
    pub updated_at_ms: i64,
}

impl PinnedTask {
    pub fn from_input(input: &str, custom_ticket_pattern: Option<&str>, now_ms: i64) -> Option<Self> {
        let cleaned = redact_secrets(input).trim().to_string();
        if cleaned.is_empty() {
            return None;
        }
        let ticket = extract_ticket(&cleaned, custom_ticket_pattern);
        let topic = extract_topic_allow_short(&cleaned, ticket.as_deref());
        Some(Self {
            raw: truncate_words(&cleaned, 72),
            ticket,
            topic,
            updated_at_ms: now_ms,
        })
    }

    pub fn display_label(&self) -> String {
        match (self.ticket.as_deref(), self.topic.as_deref()) {
            (Some(tk), Some(tp)) => format!("{tk}: {tp}"),
            (Some(tk), None) => tk.to_string(),
            (None, Some(tp)) => tp.to_string(),
            (None, None) => self.raw.clone(),
        }
    }
}

/// Compact summary shown on the floating Hover Stats Card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTaskDisplay {
    pub ticket: Option<String>,
    pub label: String,
    pub phase: TaskPhase,
    pub provider: String,
    pub is_pinned: bool,
    /// Number of additional concurrently running sessions besides the displayed one.
    pub other_running_count: usize,
}

/// Cached Git branch/repo metadata resolved without spawning subprocesses.
#[derive(Debug, Clone)]
struct CachedGitInfo {
    repo_name: Option<String>,
    branch_ticket: Option<String>,
    checked_at: Instant,
}

#[derive(Debug, Clone)]
struct SessionTaskState {
    provider: String,
    prompt_ticket: Option<String>,
    branch_ticket: Option<String>,
    topic: Option<String>,
    repo_name: Option<String>,
    last_action: Option<ToolAction>,
    last_spoken_doing_key: Option<(ToolCategory, Option<String>)>,
    last_doing_spoken_at: Option<Instant>,
    last_starting_spoken_at: Option<Instant>,
    phase: TaskPhase,
    last_updated_at: Instant,
}

impl SessionTaskState {
    fn is_actively_running(&self, now: Instant) -> bool {
        self.phase.is_running()
            && now.saturating_duration_since(self.last_updated_at) <= RUNNING_SESSION_TTL
    }

    fn has_display_label(&self) -> bool {
        self.prompt_ticket.is_some()
            || self.branch_ticket.is_some()
            || self.topic.is_some()
            || self.last_action.is_some()
            || self.repo_name.is_some()
    }

    fn display_label(&self, ticket: Option<&str>) -> Option<String> {
        match (ticket, self.topic.as_deref(), self.last_action.as_ref()) {
            (Some(tk), Some(tp), _) => Some(format!("{tk}: {}", truncate_words(tp, 24))),
            (Some(tk), None, Some(act)) => Some(format!("{tk} - {}", act.short_phrase())),
            (Some(tk), None, None) => Some(tk.to_string()),
            (None, Some(tp), _) => Some(truncate_words(tp, 34)),
            (None, None, Some(act)) => Some(capitalize_first(&act.short_phrase())),
            (None, None, None) => self.repo_name.clone(),
        }
    }
}

/// Minimum cooldown between mid-task `Doing` speech bubbles for the same session.
pub const DOING_STEP_COOLDOWN: Duration = Duration::from_secs(10);
/// Minimum grace window after a `Starting` bubble before a `Doing` bubble can replace it.
pub const STARTING_TO_DOING_GRACE: Duration = Duration::from_secs(4);
/// Window in which 2+ distinct sessions count as concurrent (`multi_session = true`).
pub const MULTI_SESSION_WINDOW: Duration = Duration::from_secs(180);
/// Maximum silence before an in-progress (`Starting`/`Doing`/`HitSnag`) session is considered
/// idle/expired so aborted or closed chats never stick in `Coding...` / `Working` forever.
pub const RUNNING_SESSION_TTL: Duration = Duration::from_secs(180);
/// Retention window for recently completed/waiting sessions shown when no session is running.
pub const RECENT_SESSION_TTL: Duration = Duration::from_secs(900);
/// Maximum concurrent tracked sessions before LRU eviction.
const MAX_TRACKED_SESSIONS: usize = 24;
/// Cache TTL for `.git/HEAD` reads per directory.
const GIT_CACHE_TTL: Duration = Duration::from_secs(10);

/// Tracks independent task & ticket context per AI `session_key`, combines with optional
/// manual pinned task and cached `.git/HEAD` branch tickets, and gates mid-task bubble spam.
pub struct SessionTaskTracker {
    sessions: HashMap<String, SessionTaskState>,
    git_cache: HashMap<PathBuf, CachedGitInfo>,
    pinned_task: Option<PinnedTask>,
    custom_ticket_pattern: Option<String>,
    last_active_key: Option<String>,
}

impl Default for SessionTaskTracker {
    fn default() -> Self {
        Self::new(None)
    }
}

impl SessionTaskTracker {
    pub fn new(custom_ticket_pattern: Option<String>) -> Self {
        Self {
            sessions: HashMap::new(),
            git_cache: HashMap::new(),
            pinned_task: None,
            custom_ticket_pattern: custom_ticket_pattern
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            last_active_key: None,
        }
    }

    pub fn set_custom_ticket_pattern(&mut self, pattern: Option<String>) {
        self.custom_ticket_pattern = pattern
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.git_cache.clear();
    }

    pub fn custom_ticket_pattern(&self) -> Option<&str> {
        self.custom_ticket_pattern.as_deref()
    }

    pub fn set_pinned_task(&mut self, pinned: Option<PinnedTask>) {
        self.pinned_task = pinned;
    }

    pub fn pinned_task(&self) -> Option<&PinnedTask> {
        self.pinned_task.as_ref()
    }

    /// Seeds git repo & branch ticket for a known working directory (used by CLI wrappers).
    pub fn seed_cwd(&mut self, provider: &str, session_key: Option<&str>, cwd: &Path, now: Instant) {
        let key = session_map_key(provider, session_key);
        let (repo_name, branch_ticket) = self.resolve_git_cached(cwd, now);
        let entry = self
            .sessions
            .entry(key)
            .or_insert_with(|| SessionTaskState {
                provider: provider.to_string(),
                prompt_ticket: None,
                branch_ticket: None,
                topic: None,
                repo_name: None,
                last_action: None,
                last_spoken_doing_key: None,
                last_doing_spoken_at: None,
                last_starting_spoken_at: None,
                phase: TaskPhase::Doing,
                last_updated_at: now,
            });
        if repo_name.is_some() {
            entry.repo_name = repo_name;
        }
        if branch_ticket.is_some() {
            entry.branch_ticket = branch_ticket;
        }
    }

    /// Silently seeds per-session state from a recently modified transcript file at startup
    /// (`observed_at` reflects the file's real mtime) without emitting speech or resetting
    /// live activity timestamps on newer sessions.
    pub fn observe_seeded(&mut self, upd: &TaskUpdate, observed_at: Instant) {
        let key = session_map_key(&upd.provider, upd.session_key.as_deref());
        // Never overwrite a session that already received a fresher live update.
        if let Some(existing) = self.sessions.get(&key)
            && existing.last_updated_at >= observed_at
        {
            return;
        }

        let (resolved_repo, resolved_branch_ticket) = if let Some(ref cwd) = upd.cwd_hint {
            self.resolve_git_cached(cwd, observed_at)
        } else {
            (None, None)
        };

        let entry = self
            .sessions
            .entry(key.clone())
            .or_insert_with(|| SessionTaskState {
                provider: upd.provider.clone(),
                prompt_ticket: None,
                branch_ticket: None,
                topic: None,
                repo_name: None,
                last_action: None,
                last_spoken_doing_key: None,
                last_doing_spoken_at: None,
                last_starting_spoken_at: None,
                phase: upd.phase,
                last_updated_at: observed_at,
            });

        entry.provider = upd.provider.clone();
        entry.phase = upd.phase;
        entry.last_updated_at = observed_at;
        if resolved_repo.is_some() {
            entry.repo_name = resolved_repo;
        }
        if resolved_branch_ticket.is_some() {
            entry.branch_ticket = resolved_branch_ticket;
        }
        if let Some(ref tk) = upd.ticket {
            entry.prompt_ticket = Some(tk.clone());
        }
        if let Some(ref tp) = upd.topic {
            entry.topic = Some(tp.clone());
        }
        if let Some(ref act) = upd.action {
            entry.last_action = Some(act.clone());
        }
        let mut has_display_ctx = entry.has_display_label();

        if upd.session_key.is_some() {
            self.reconcile_unscoped_starting(&upd.provider, &key, observed_at);
            if let Some(updated) = self.sessions.get(&key) {
                has_display_ctx = has_display_ctx || updated.has_display_label();
            }
        }

        if has_display_ctx
            && self
                .last_active_key
                .as_ref()
                .and_then(|k| self.sessions.get(k))
                .is_none_or(|prev| observed_at > prev.last_updated_at)
        {
            self.last_active_key = Some(key);
        }
        self.evict_excess_sessions();
    }

    /// Reconciles an unscoped `provider:<p>` `Starting` entry (such as Codex `history.jsonl`
    /// without `session_id`) into a newly active scoped session so the unscoped entry never
    /// stays orphaned in `Starting` after the real session finishes.
    fn reconcile_unscoped_starting(&mut self, provider: &str, scoped_key: &str, now: Instant) {
        let unscoped_key = format!("provider:{provider}");
        if unscoped_key == scoped_key {
            return;
        }
        let should_consume = self.sessions.get(&unscoped_key).is_some_and(|u| {
            u.phase == TaskPhase::Starting
                && now.saturating_duration_since(u.last_updated_at) <= RUNNING_SESSION_TTL
        });
        if !should_consume {
            return;
        }
        if let Some(unscoped) = self.sessions.remove(&unscoped_key)
            && let Some(target) = self.sessions.get_mut(scoped_key)
        {
            if target.prompt_ticket.is_none() && unscoped.prompt_ticket.is_some() {
                target.prompt_ticket = unscoped.prompt_ticket;
            }
            if target.topic.is_none() && unscoped.topic.is_some() {
                target.topic = unscoped.topic;
            }
            if target.branch_ticket.is_none() && unscoped.branch_ticket.is_some() {
                target.branch_ticket = unscoped.branch_ticket;
            }
            if target.repo_name.is_none() && unscoped.repo_name.is_some() {
                target.repo_name = unscoped.repo_name;
            }
        }
        if self.last_active_key.as_deref() == Some(unscoped_key.as_str()) {
            self.last_active_key = Some(scoped_key.to_string());
        }
    }

    /// Applies an incoming `TaskUpdate` into per-session state and returns the resolved
    /// `TaskContext` alongside whether this update should emit a speech bubble right now.
    pub fn observe(&mut self, upd: &TaskUpdate, now: Instant) -> (TaskContext, bool) {
        let key = session_map_key(&upd.provider, upd.session_key.as_deref());

        let (resolved_repo, resolved_branch_ticket) = if let Some(ref cwd) = upd.cwd_hint {
            self.resolve_git_cached(cwd, now)
        } else {
            (None, None)
        };

        let is_new_starting = upd.phase == TaskPhase::Starting;
        let state = self
            .sessions
            .entry(key.clone())
            .or_insert_with(|| SessionTaskState {
                provider: upd.provider.clone(),
                prompt_ticket: None,
                branch_ticket: None,
                topic: None,
                repo_name: None,
                last_action: None,
                last_spoken_doing_key: None,
                last_doing_spoken_at: None,
                last_starting_spoken_at: None,
                phase: upd.phase,
                last_updated_at: now,
            });

        state.provider = upd.provider.clone();
        state.phase = upd.phase;
        state.last_updated_at = now;

        if resolved_repo.is_some() {
            state.repo_name = resolved_repo;
        }
        if resolved_branch_ticket.is_some() {
            state.branch_ticket = resolved_branch_ticket;
        }

        // Update ticket/topic when explicitly present in the new event.
        // For Starting prompts with a brand-new substantive topic/ticket, replace previous prompt
        // context; trivial replies ("yes", "continue") produce ticket=None & topic=None and retain prior context!
        if let Some(ref tk) = upd.ticket {
            state.prompt_ticket = Some(tk.clone());
        } else if is_new_starting && upd.topic.is_some() {
            // If user starts a brand-new topic with no ticket in the prompt, clear any prior
            // prompt's ticket even on ticketless branches (branch ticket still applies as fallback).
            state.prompt_ticket = None;
        }

        if let Some(ref tp) = upd.topic {
            state.topic = Some(tp.clone());
        }

        if let Some(ref act) = upd.action {
            state.last_action = Some(act.clone());
        } else if is_new_starting {
            state.last_action = None;
            state.last_spoken_doing_key = None;
            state.last_doing_spoken_at = None;
        }

        let should_speak = match upd.phase {
            TaskPhase::Starting => {
                // Only speak Starting when we actually extracted a meaningful prompt/ticket or it's a fresh task.
                let speak = upd.ticket.is_some() || upd.topic.is_some();
                if speak {
                    state.last_starting_spoken_at = Some(now);
                }
                speak
            }
            TaskPhase::Waiting => false,
            TaskPhase::HitSnag | TaskPhase::Finished | TaskPhase::Committed => true,
            TaskPhase::Doing => {
                let step_key = upd
                    .action
                    .as_ref()
                    .map(|a| (a.category, a.target.clone()));
                let step_changed = step_key.is_some() && step_key != state.last_spoken_doing_key;
                let grace_ok = state
                    .last_starting_spoken_at
                    .is_none_or(|t| now.duration_since(t) >= STARTING_TO_DOING_GRACE);
                let cooldown_ok = state
                    .last_doing_spoken_at
                    .is_none_or(|t| now.duration_since(t) >= DOING_STEP_COOLDOWN);
                let should = step_changed && grace_ok && cooldown_ok;
                if should {
                    state.last_spoken_doing_key = step_key;
                    state.last_doing_spoken_at = Some(now);
                }
                should
            }
        };

        let mut has_display_ctx = state.has_display_label();

        if upd.session_key.is_some() {
            self.reconcile_unscoped_starting(&upd.provider, &key, now);
        }

        // Snapshot session fields after optional unscoped reconciliation
        let (snap_prompt_ticket, snap_branch_ticket, snap_topic, snap_repo, snap_action) = {
            let s = &self.sessions[&key];
            has_display_ctx = has_display_ctx || s.has_display_label();
            (
                s.prompt_ticket.clone(),
                s.branch_ticket.clone(),
                s.topic.clone(),
                s.repo_name.clone(),
                upd.action.clone().or_else(|| s.last_action.clone()),
            )
        };

        // Never let a blank desktop burst wipe out a real tracked session from `last_active_key`.
        if has_display_ctx || self.last_active_key.is_none() {
            self.last_active_key = Some(key);
        }
        self.evict_excess_sessions();

        let multi_session = self.active_session_count(now) >= 2;

        // Ticket priority: Manual pin > Latest AI prompt > Git branch name
        let ticket = self
            .pinned_task
            .as_ref()
            .and_then(|p| p.ticket.clone())
            .or(snap_prompt_ticket)
            .or(snap_branch_ticket);

        // Topic priority: Manual pin topic (when pinned) > Session prompt topic
        let topic = self
            .pinned_task
            .as_ref()
            .and_then(|p| p.topic.clone())
            .or(snap_topic);

        let ctx = TaskContext {
            provider: upd.provider.clone(),
            session_key: upd.session_key.clone(),
            phase: upd.phase,
            ticket,
            topic,
            action: snap_action,
            snag: upd.snag.clone(),
            commit_subject: upd.commit_subject.clone(),
            repo_name: snap_repo,
            app_name: app_display_name(&upd.provider).to_string(),
            multi_session,
        };

        (ctx, should_speak)
    }

    /// Builds a `TaskContext` for a provider/session without mutating `Doing` cooldowns
    /// (used for mood transitions or honest active-app fallback).
    pub fn context_for_provider(
        &self,
        provider: &str,
        session_key: Option<&str>,
        phase: TaskPhase,
        now: Instant,
    ) -> TaskContext {
        let key = session_map_key(provider, session_key);
        let st = self
            .sessions
            .get(&key)
            .or_else(|| {
                self.sessions
                    .values()
                    .filter(|s| s.provider == provider)
                    .max_by_key(|s| s.last_updated_at)
            });

        let ticket = self
            .pinned_task
            .as_ref()
            .and_then(|p| p.ticket.clone())
            .or_else(|| st.and_then(|s| s.prompt_ticket.clone()))
            .or_else(|| st.and_then(|s| s.branch_ticket.clone()));

        let topic = self
            .pinned_task
            .as_ref()
            .and_then(|p| p.topic.clone())
            .or_else(|| st.and_then(|s| s.topic.clone()));

        TaskContext {
            provider: provider.to_string(),
            session_key: session_key.map(str::to_string),
            phase,
            ticket,
            topic,
            action: st.and_then(|s| s.last_action.clone()),
            snag: None,
            commit_subject: None,
            repo_name: st.and_then(|s| s.repo_name.clone()),
            app_name: app_display_name(provider).to_string(),
            multi_session: self.active_session_count(now) >= 2,
        }
    }

    /// Returns the number of distinct sessions active within `MULTI_SESSION_WINDOW`.
    pub fn active_session_count(&self, now: Instant) -> usize {
        self.sessions
            .values()
            .filter(|s| now.saturating_duration_since(s.last_updated_at) <= MULTI_SESSION_WINDOW)
            .count()
    }

    /// Returns the number of distinct sessions currently in an active running phase
    /// (`Starting`, `Doing`, `HitSnag`) within `RUNNING_SESSION_TTL`.
    pub fn running_session_count(&self, now: Instant) -> usize {
        self.sessions
            .values()
            .filter(|s| s.is_actively_running(now))
            .count()
    }

    /// Returns `true` when at least one tracked AI session is actively running within
    /// `RUNNING_SESSION_TTL`.
    pub fn has_running_session(&self, now: Instant) -> bool {
        self.sessions.values().any(|s| s.is_actively_running(now))
    }

    /// Returns the earliest future instant at which an actively running session will expire
    /// (used by the event-driven GUI repaint scheduler so `Coding...` drops cleanly at 3 min).
    pub fn next_running_expiry(&self, now: Instant) -> Option<Instant> {
        self.sessions
            .values()
            .filter(|s| s.is_actively_running(now))
            .map(|s| s.last_updated_at + RUNNING_SESSION_TTL)
            .min()
    }

    /// Produces a compact active task line for the Hover Stats Card.
    ///
    /// Priority:
    /// 1. Most recently active **running** session (`Starting`/`Doing`/`HitSnag` within
    ///    `RUNNING_SESSION_TTL`), carrying `other_running_count` when 2+ sessions run concurrently.
    /// 2. Most recently updated **non-running** session (`Waiting`/`Finished`/`Committed` within
    ///    `RECENT_SESSION_TTL`) when nothing is actively running. Stale running sessions past
    ///    `RUNNING_SESSION_TTL` are excluded so aborted/closed chats never stick as `Working`.
    pub fn active_display(&self, now: Instant) -> Option<ActiveTaskDisplay> {
        let running_count = self.running_session_count(now);

        let running_with_label = self
            .sessions
            .values()
            .filter(|s| s.is_actively_running(now) && s.has_display_label())
            .max_by_key(|s| s.last_updated_at);

        let any_running = running_with_label.or_else(|| {
            self.sessions
                .values()
                .filter(|s| s.is_actively_running(now))
                .max_by_key(|s| s.last_updated_at)
        });

        let recent_non_running = self
            .sessions
            .values()
            .filter(|s| {
                !s.phase.is_running()
                    && now.saturating_duration_since(s.last_updated_at) <= RECENT_SESSION_TTL
                    && s.has_display_label()
            })
            .max_by_key(|s| s.last_updated_at);

        if let Some(ref pin) = self.pinned_task {
            let preferred = any_running.or(recent_non_running);
            let phase = preferred.map(|s| s.phase).unwrap_or(TaskPhase::Doing);
            let provider = preferred
                .map(|s| s.provider.clone())
                .unwrap_or_else(|| "pinned".to_string());
            return Some(ActiveTaskDisplay {
                ticket: pin.ticket.clone(),
                label: truncate_words(&pin.display_label(), 36),
                phase,
                provider,
                is_pinned: true,
                other_running_count: running_count.saturating_sub(1),
            });
        }

        let (st, other_running_count) = if let Some(run_st) = running_with_label {
            (run_st, running_count.saturating_sub(1))
        } else if let Some(non_run_st) = recent_non_running {
            (non_run_st, running_count)
        } else {
            return None;
        };

        let ticket = st.prompt_ticket.clone().or_else(|| st.branch_ticket.clone());
        let label = st.display_label(ticket.as_deref())?;

        Some(ActiveTaskDisplay {
            ticket,
            label,
            phase: st.phase,
            provider: st.provider.clone(),
            is_pinned: false,
            other_running_count,
        })
    }

    fn resolve_git_cached(&mut self, hint: &Path, now: Instant) -> (Option<String>, Option<String>) {
        let dir = if hint.is_dir() {
            hint.to_path_buf()
        } else {
            hint.parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| hint.to_path_buf())
        };
        if let Some(cached) = self.git_cache.get(&dir)
            && now.duration_since(cached.checked_at) < GIT_CACHE_TTL
        {
            return (cached.repo_name.clone(), cached.branch_ticket.clone());
        }
        let (repo_name, branch_name) = read_git_repo_and_branch(&dir);
        let branch_ticket = branch_name
            .as_deref()
            .and_then(|b| extract_ticket_from_branch(b, self.custom_ticket_pattern.as_deref()));

        if self.git_cache.len() > 64 {
            self.git_cache.clear();
        }
        self.git_cache.insert(
            dir,
            CachedGitInfo {
                repo_name: repo_name.clone(),
                branch_ticket: branch_ticket.clone(),
                checked_at: now,
            },
        );
        (repo_name, branch_ticket)
    }

    fn evict_excess_sessions(&mut self) {
        if self.sessions.len() <= MAX_TRACKED_SESSIONS {
            return;
        }
        let mut items: Vec<(Instant, String)> = self
            .sessions
            .iter()
            .map(|(k, v)| (v.last_updated_at, k.clone()))
            .collect();
        items.sort_by_key(|(ts, _)| *ts);
        let to_drop = self.sessions.len().saturating_sub(MAX_TRACKED_SESSIONS);
        for (_, k) in items.into_iter().take(to_drop) {
            self.sessions.remove(&k);
        }
    }
}

fn session_map_key(provider: &str, session_key: Option<&str>) -> String {
    session_key
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("provider:{provider}"))
}

// ============================================================================
// Pure filesystem Git repo & branch resolver (zero subprocess spawns)
// ============================================================================

/// Walks up from `start_dir` to locate `.git/HEAD` (supporting both standard repos and worktrees)
/// and returns `(repo_basename, branch_name)`.
pub fn read_git_repo_and_branch(start_dir: &Path) -> (Option<String>, Option<String>) {
    let mut cur = Some(start_dir);
    let mut hops = 0usize;
    while let Some(dir) = cur {
        if hops > 12 {
            break;
        }
        hops += 1;
        let dot_git = dir.join(".git");
        if dot_git.is_dir() {
            let repo_name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string);
            let branch = read_head_branch(&dot_git.join("HEAD"));
            return (repo_name, branch);
        } else if dot_git.is_file() {
            // Worktree or submodule: `.git` file contains `gitdir: <path>`
            let repo_name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string);
            if let Ok(raw) = fs::read_to_string(&dot_git)
                && let Some(rest) = raw.trim().strip_prefix("gitdir:")
            {
                let gitdir_raw = Path::new(rest.trim());
                let gitdir = if gitdir_raw.is_absolute() {
                    gitdir_raw.to_path_buf()
                } else {
                    dir.join(gitdir_raw)
                };
                let branch = read_head_branch(&gitdir.join("HEAD"));
                return (repo_name, branch);
            }
            return (repo_name, None);
        }
        cur = dir.parent();
    }
    (None, None)
}

fn read_head_branch(head_path: &Path) -> Option<String> {
    let raw = fs::read_to_string(head_path).ok()?;
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("ref:") {
        let r = rest.trim();
        let branch = r.strip_prefix("refs/heads/").unwrap_or(r);
        if !branch.is_empty() {
            return Some(branch.to_string());
        }
    }
    None
}

// ============================================================================
// Secret Redaction (never let tokens/keys/passwords leak into bubbles or IPC)
// ============================================================================

const SECRET_PREFIXES: &[&str] = &[
    "sk-",
    "sk_live_",
    "sk_test_",
    "rk_live_",
    "rk_test_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "AIza",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxs-",
    "AKIA",
    "ASIA",
    "glpat-",
    "npm_",
    "pypi-",
    "hf_",
];

const SENSITIVE_KV_KEYS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "api_key",
    "apikey",
    "access_token",
    "auth_token",
    "refresh_token",
    "private_key",
    "client_secret",
    "token",
];

/// Removes or masks API keys, JWTs, bearer tokens, URL credentials/query secrets, and
/// `key=secret` / `key: secret` assignments so sensitive values never leak into speech bubbles or
/// runtime IPC files.
pub fn redact_secrets(input: &str) -> String {
    let tokens: Vec<&str> = input.split_whitespace().collect();
    let mut out = Vec::with_capacity(tokens.len());
    let mut redact_next = false;

    for (i, &raw_tok) in tokens.iter().enumerate() {
        let stripped = trim_token_wrappers(raw_tok);
        let stripped_lower = stripped.to_ascii_lowercase();

        if redact_next {
            if stripped_lower == "bearer"
                || stripped_lower == "basic"
                || raw_tok == "="
                || raw_tok == ":"
            {
                out.push(raw_tok.to_string());
                continue;
            }
            redact_next = false;
            out.push("[redacted]".to_string());
            continue;
        }

        if stripped_lower == "bearer"
            || stripped_lower == "basic"
            || stripped_lower == "authorization:"
            || stripped_lower == "authorization="
        {
            out.push(raw_tok.to_string());
            redact_next = true;
            continue;
        }

        // Redact URL credentials (`scheme://user:pass@host`) and sensitive query params BEFORE
        // `key=val`/`key:val` splitting so `https:` does not match `:` and bypass URL redaction.
        if raw_tok.contains("://") {
            out.push(redact_url_token(raw_tok));
            continue;
        }

        // Check `key=val`, `key:val`, and spaced `key: val` / `key= val`
        if let Some(sep_idx) = raw_tok.find(['=', ':']) {
            let lhs_raw = &raw_tok[..sep_idx];
            let lhs_norm = normalize_kv_key(lhs_raw);
            let rhs = &raw_tok[sep_idx + 1..];
            if is_authorization_key(&lhs_norm) {
                let rhs_lower = trim_token_wrappers(rhs).to_ascii_lowercase();
                if rhs.is_empty() || rhs_lower == "bearer" || rhs_lower == "basic" {
                    out.push(raw_tok.to_string());
                    redact_next = true;
                } else {
                    let sep = &raw_tok[sep_idx..=sep_idx];
                    out.push(format!("{lhs_raw}{sep}[redacted]"));
                }
                continue;
            }
            if is_sensitive_kv_key(lhs_raw) {
                if rhs.is_empty() {
                    out.push(raw_tok.to_string());
                    redact_next = true;
                } else {
                    let sep = &raw_tok[sep_idx..=sep_idx];
                    out.push(format!("{lhs_raw}{sep}[redacted]"));
                }
                continue;
            }
            // Even when `lhs` is non-sensitive (e.g. `env:eyJ...`, `foo=sk-...`, `bar:ghp_...`,
            // or nested `cfg:prod:sk-...`), redact the `rhs` if it is itself a secret token!
            if let Some((secret_sep_idx, sep)) = raw_tok
                .match_indices(['=', ':'])
                .find(|&(idx, _)| is_secret_token(trim_token_wrappers(&raw_tok[idx + 1..])))
            {
                out.push(format!("{}{sep}[redacted]", &raw_tok[..secret_sep_idx]));
                continue;
            }
        }

        // Check spaced `key = val` or `key : val` where the next token is standalone `=` or `:`
        if tokens
            .get(i + 1)
            .is_some_and(|&next| next == "=" || next == ":")
        {
            let norm = normalize_kv_key(raw_tok);
            if is_authorization_key(&norm) || is_sensitive_kv_key(raw_tok) {
                out.push(raw_tok.to_string());
                redact_next = true;
                continue;
            }
        }

        if is_secret_token(stripped) {
            out.push("[redacted]".to_string());
        } else {
            out.push(raw_tok.to_string());
        }
    }

    out.join(" ")
}

fn trim_token_wrappers(tok: &str) -> &str {
    tok.trim_matches(|c: char| {
        matches!(c, '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}')
    })
}

fn normalize_kv_key(raw: &str) -> String {
    raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .chars()
        .map(|c| if c == '-' { '_' } else { c.to_ascii_lowercase() })
        .collect()
}

fn is_authorization_key(normalized: &str) -> bool {
    normalized == "authorization" || normalized.ends_with("_authorization")
}

fn is_sensitive_kv_key(raw: &str) -> bool {
    let normalized = normalize_kv_key(raw);
    if normalized.is_empty() {
        return false;
    }
    SENSITIVE_KV_KEYS.iter().any(|k| {
        if normalized == *k || normalized.ends_with(&format!("_{k}")) {
            return true;
        }
        if k.contains('_') {
            let compact = k.replace('_', "");
            normalized == compact || normalized.ends_with(&compact)
        } else {
            false
        }
    })
}

fn redact_url_token(raw_tok: &str) -> String {
    let Some(scheme_sep) = raw_tok.find("://") else {
        return raw_tok.to_string();
    };
    let prefix = &raw_tok[..scheme_sep];
    if let Some(sep_idx) = prefix.find(['=', ':']) {
        let lhs_raw = &raw_tok[..sep_idx];
        let sep = &raw_tok[sep_idx..=sep_idx];
        let rhs = &raw_tok[sep_idx + 1..];
        if is_sensitive_kv_key(lhs_raw) || is_authorization_key(&normalize_kv_key(lhs_raw)) {
            return format!("{lhs_raw}{sep}[redacted]");
        }
        return format!("{lhs_raw}{sep}{}", redact_url_core(rhs));
    }
    redact_url_core(raw_tok)
}

fn redact_url_core(raw: &str) -> String {
    let lead_end = raw
        .find(|c: char| !matches!(c, '"' | '\'' | '`' | '(' | '[' | '{' | '<'))
        .unwrap_or(raw.len());
    let lead = &raw[..lead_end];
    let after_lead = &raw[lead_end..];
    let trail_trimmed = after_lead
        .trim_end_matches(|c: char| {
            matches!(c, '"' | '\'' | '`' | ',' | ';' | ')' | ']' | '}' | '>' | '.')
        });
    let trail = &after_lead[trail_trimmed.len()..];
    let core = trail_trimmed;

    let Some(scheme_idx) = core.find("://") else {
        return raw.to_string();
    };
    let scheme_end = scheme_idx + 3;
    let scheme_prefix = &core[..scheme_end];
    let rest = &core[scheme_end..];

    let (before_frag, frag_opt) = match rest.find('#') {
        Some(i) => (&rest[..i], Some(&rest[i + 1..])),
        None => (rest, None),
    };
    let (auth_and_path, query_opt) = match before_frag.find('?') {
        Some(i) => (&before_frag[..i], Some(&before_frag[i + 1..])),
        None => (before_frag, None),
    };

    let path_start = auth_and_path.find('/').unwrap_or(auth_and_path.len());
    let authority = &auth_and_path[..path_start];
    let path = &auth_and_path[path_start..];

    let redacted_auth = if let Some(at_idx) = authority.rfind('@') {
        let userinfo = &authority[..at_idx];
        let host = &authority[at_idx + 1..];
        if let Some(colon_idx) = userinfo.find(':') {
            let user = &userinfo[..colon_idx];
            if is_secret_token(user) {
                format!("[redacted]:[redacted]@{host}")
            } else {
                format!("{user}:[redacted]@{host}")
            }
        } else if is_secret_token(userinfo) {
            format!("[redacted]@{host}")
        } else {
            authority.to_string()
        }
    } else {
        authority.to_string()
    };

    let redacted_query = match query_opt {
        Some(q) => format!("?{}", redact_query_params(q)),
        None => String::new(),
    };
    let redacted_frag = match frag_opt {
        Some(frag) if frag.contains('=') => format!("#{}", redact_query_params(frag)),
        Some(frag) => format!("#{frag}"),
        None => String::new(),
    };

    format!("{lead}{scheme_prefix}{redacted_auth}{path}{redacted_query}{redacted_frag}{trail}")
}

fn redact_query_params(query: &str) -> String {
    query
        .split('&')
        .map(|pair| {
            if let Some(eq_idx) = pair.find('=') {
                let key = &pair[..eq_idx];
                let val = &pair[eq_idx + 1..];
                if !val.is_empty()
                    && (is_sensitive_kv_key(key)
                        || is_authorization_key(&normalize_kv_key(key))
                        || is_secret_token(trim_token_wrappers(val)))
                {
                    return format!("{key}=[redacted]");
                }
            }
            pair.to_string()
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn is_secret_token(tok: &str) -> bool {
    if tok.len() < 12 {
        return false;
    }
    if SECRET_PREFIXES.iter().any(|p| tok.starts_with(p)) {
        return true;
    }
    // JWT (`eyJ... . ... . ...`)
    if tok.starts_with("eyJ") && tok.matches('.').count() >= 2 && tok.len() >= 24 {
        return true;
    }
    // Long high-entropy opaque token (avoid stripping file paths or URLs)
    if tok.len() >= 32
        && !tok.contains('/')
        && !tok.contains('\\')
        && tok
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'='))
    {
        let has_upper = tok.bytes().any(|b| b.is_ascii_uppercase());
        let has_lower = tok.bytes().any(|b| b.is_ascii_lowercase());
        let has_digit = tok.bytes().any(|b| b.is_ascii_digit());
        if (has_upper as u8 + has_lower as u8 + has_digit as u8) >= 2 && !tok.contains("--") {
            return true;
        }
    }
    false
}

// ============================================================================
// Ticket Number Extractor (Jira/Linear, GitHub/GitLab, Azure, Shortcut, Custom)
// ============================================================================

const FALSE_POSITIVE_TICKET_PREFIXES: &[&str] = &[
    "UTF", "ISO", "HTTP", "HTTPS", "TLS", "SSL", "SHA", "MD", "AES", "RSA", "ED", "HMAC", "JWT",
    "X", "ARM", "AMD", "GPT", "O", "CLAUDE", "GEMINI", "LLAMA", "NODE", "RUST", "PY", "PYTHON",
    "GO", "ES", "CSS", "HTML", "XML", "JSON", "IP", "IPV", "BASE", "GEN", "V", "VER", "E", "L",
    "H", "P", "B", "RC", "BETA", "ALPHA", "EC", "PKCS", "X509", "ASCII", "ANSI", "WIN", "MAC",
    "OS", "API", "SDK", "CLI", "UI", "UX", "DB", "SQL", "RFC",
];

const BRANCH_NON_TICKET_PREFIXES: &[&str] = &[
    "FEAT", "FEATURE", "FIX", "BUGFIX", "HOTFIX", "CHORE", "DOCS", "DOC", "REFACTOR", "TEST",
    "TESTS", "CI", "BUILD", "PERF", "STYLE", "RELEASE", "WIP", "DEV", "MAIN", "MASTER", "HEAD",
    "ORIGIN", "MERGE", "REVERT", "PATCH", "MINOR", "MAJOR",
];

/// Extracts the first recognizable ticket ID from free text (prompts, commit subjects, pinned tasks).
pub fn extract_ticket(text: &str, custom_pattern: Option<&str>) -> Option<String> {
    if let Some(pat) = custom_pattern
        && !pat.trim().is_empty()
        && let Some(matched) = match_custom_ticket(text, pat)
    {
        return Some(matched);
    }

    // 1. Jira/Linear/YouTrack uppercase `PROJ-123`
    if let Some(tk) = find_dash_ticket(text, false) {
        return Some(tk);
    }

    // 2. Azure DevOps `AB#1234`
    if let Some(tk) = find_azure_ticket(text) {
        return Some(tk);
    }

    // 3. Shortcut `sc-1234`
    if let Some(tk) = find_shortcut_ticket(text) {
        return Some(tk);
    }

    // 4. GitHub / GitLab `PR #45`, `GH-123`, `issue #123`, standalone `#123`
    find_hash_or_pr_ticket(text)
}

/// Extracts a ticket ID from a Git branch name (e.g. `feat/proj-123-fix-oauth`, `fix/issue-42`).
pub fn extract_ticket_from_branch(branch: &str, custom_pattern: Option<&str>) -> Option<String> {
    if let Some(pat) = custom_pattern
        && !pat.trim().is_empty()
        && let Some(matched) = match_custom_ticket(branch, pat)
    {
        return Some(matched);
    }

    // Case-insensitive KEY-123 in branch names -> normalized to uppercase `PROJ-123`
    if let Some(tk) = find_dash_ticket(branch, true) {
        return Some(tk);
    }
    if let Some(tk) = find_azure_ticket(branch) {
        return Some(tk);
    }
    if let Some(tk) = find_shortcut_ticket(branch) {
        return Some(tk);
    }

    // Branch patterns like `fix/issue-42-auth`, `feat/gh-99-foo`, `pr-12-refactor`
    let lower = branch.to_ascii_lowercase();
    for seg in lower.split(['/', '_', ' ']) {
        for (pfx, out_fmt) in [
            ("gh-", "GH-"),
            ("pr-", "PR #"),
            ("issue-", "#"),
            ("ticket-", "#"),
        ] {
            if let Some(rest) = seg.strip_prefix(pfx) {
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if !digits.is_empty() && digits.len() <= 7 {
                    let after = &rest[digits.len()..];
                    if after.is_empty() || after.starts_with('-') {
                        return Some(format!("{out_fmt}{digits}"));
                    }
                }
            }
        }
    }

    find_hash_or_pr_ticket(branch)
}

fn find_dash_ticket(text: &str, case_insensitive: bool) -> Option<String> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let starts_ok = i == 0 || !is_word_byte(bytes[i - 1]);
        let is_start_alpha = if case_insensitive {
            bytes[i].is_ascii_alphabetic()
        } else {
            bytes[i].is_ascii_uppercase()
        };

        if starts_ok && is_start_alpha {
            let mut j = i + 1;
            while j < len
                && j - i < 10
                && (if case_insensitive {
                    bytes[j].is_ascii_alphanumeric()
                } else {
                    bytes[j].is_ascii_uppercase() || bytes[j].is_ascii_digit()
                })
            {
                j += 1;
            }
            let prefix_len = j - i;
            if prefix_len >= 2 && j < len && bytes[j] == b'-' {
                let d_start = j + 1;
                let mut d_end = d_start;
                while d_end < len && bytes[d_end].is_ascii_digit() {
                    d_end += 1;
                }
                let d_len = d_end - d_start;
                let ends_ok = d_end == len || !is_word_byte(bytes[d_end]);
                if (1..=7).contains(&d_len) && ends_ok {
                    let prefix_upper = text[i..j].to_ascii_uppercase();
                    let is_gh = prefix_upper == "GH";
                    let is_sc = prefix_upper == "SC";
                    let blocked = FALSE_POSITIVE_TICKET_PREFIXES.contains(&prefix_upper.as_str())
                        || (case_insensitive
                            && BRANCH_NON_TICKET_PREFIXES.contains(&prefix_upper.as_str()))
                        || (case_insensitive
                            && matches!(prefix_upper.as_str(), "ISSUE" | "TICKET" | "PR"));
                    if !blocked || is_gh {
                        let digits = &text[d_start..d_end];
                        if is_sc {
                            return Some(format!("sc-{digits}"));
                        }
                        return Some(format!("{prefix_upper}-{digits}"));
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn find_azure_ticket(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    for i in 0..len.saturating_sub(3) {
        if i > 0 && is_word_byte(bytes[i - 1]) {
            continue;
        }
        if bytes[i].eq_ignore_ascii_case(&b'a')
            && bytes[i + 1].eq_ignore_ascii_case(&b'b')
            && bytes[i + 2] == b'#'
        {
            let mut j = i + 3;
            while j < len && bytes[j].is_ascii_digit() {
                j += 1;
            }
            let d_len = j - (i + 3);
            if (1..=7).contains(&d_len) && (j == len || !is_word_byte(bytes[j])) {
                return Some(format!("AB#{}", &text[i + 3..j]));
            }
        }
    }
    None
}

fn find_shortcut_ticket(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    for i in 0..len.saturating_sub(3) {
        if i > 0 && is_word_byte(bytes[i - 1]) {
            continue;
        }
        if bytes[i].eq_ignore_ascii_case(&b's')
            && bytes[i + 1].eq_ignore_ascii_case(&b'c')
            && bytes[i + 2] == b'-'
        {
            let mut j = i + 3;
            while j < len && bytes[j].is_ascii_digit() {
                j += 1;
            }
            let d_len = j - (i + 3);
            if (1..=7).contains(&d_len) && (j == len || !is_word_byte(bytes[j])) {
                return Some(format!("sc-{}", &text[i + 3..j]));
            }
        }
    }
    None
}

fn find_hash_or_pr_ticket(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let len = bytes.len();

    // First look for explicit `PR #123` / `PR#123`
    for i in 0..len.saturating_sub(3) {
        if i > 0 && is_word_byte(bytes[i - 1]) {
            continue;
        }
        if bytes[i].eq_ignore_ascii_case(&b'p') && bytes[i + 1].eq_ignore_ascii_case(&b'r') {
            let mut k = i + 2;
            if k < len && bytes[k] == b' ' {
                k += 1;
            }
            if k < len && bytes[k] == b'#' {
                let d_start = k + 1;
                let mut d_end = d_start;
                while d_end < len && bytes[d_end].is_ascii_digit() {
                    d_end += 1;
                }
                let d_len = d_end - d_start;
                if (1..=7).contains(&d_len) && (d_end == len || !is_word_byte(bytes[d_end])) {
                    return Some(format!("PR #{}", &text[d_start..d_end]));
                }
            }
        }
    }

    // Standalone `#123` (exclude hex colors like `#123abc`, line refs `#L10`, and `foo#123`)
    for i in 0..len.saturating_sub(1) {
        if bytes[i] != b'#' {
            continue;
        }
        if i > 0 && (is_word_byte(bytes[i - 1]) || bytes[i - 1] == b'#') {
            continue;
        }
        let d_start = i + 1;
        let mut d_end = d_start;
        while d_end < len && bytes[d_end].is_ascii_digit() {
            d_end += 1;
        }
        let d_len = d_end - d_start;
        if !(1..=7).contains(&d_len) {
            continue;
        }
        if d_end < len && is_word_byte(bytes[d_end]) {
            continue;
        }
        // Avoid single-digit `#1` / `#0` unless explicitly prefixed with issue/ticket/fix/close
        if d_len == 1 {
            let prev_slice = text[..i].trim_end().to_ascii_lowercase();
            let explicit = ["issue", "ticket", "pr", "bug", "fix", "fixes", "close", "closes"]
                .iter()
                .any(|w| prev_slice.ends_with(w));
            if !explicit {
                continue;
            }
        }
        return Some(format!("#{}", &text[d_start..d_end]));
    }
    None
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

// ============================================================================
// Lightweight, bounded zero-dependency custom ticket regex matcher
// Supports: (?i), literals, ., \d/\D/\w/\W/\s/\S/\b, [...]/[^...], *, +, ?, {m,n}, (...), |
// ============================================================================

#[derive(Debug, Clone)]
enum ClassItem {
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
}

#[derive(Debug, Clone)]
enum RxAtom {
    Any,
    Literal(char),
    Digit(bool),
    Word(bool),
    Space(bool),
    WordBoundary,
    Class { negated: bool, items: Vec<ClassItem> },
    Group(Vec<Vec<RxNode>>),
}

#[derive(Debug, Clone)]
struct RxNode {
    atom: RxAtom,
    min: usize,
    max: Option<usize>,
}

struct RxCtx<'a> {
    hay: &'a [char],
    ci: bool,
    steps: usize,
    max_steps: usize,
}

/// Validates whether a user-supplied custom ticket pattern can be compiled cleanly.
pub fn is_valid_custom_ticket_pattern(pattern: &str) -> bool {
    let trimmed = pattern.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return false;
    }
    let body = trimmed.strip_prefix("(?i)").unwrap_or(trimmed);
    let chars: Vec<char> = body.chars().collect();
    let mut pos = 0usize;
    parse_rx_branches(&chars, &mut pos, false).is_ok() && pos == chars.len()
}

/// Matches a user-supplied custom ticket regex anywhere inside `text` with a strict step budget.
pub fn match_custom_ticket(text: &str, pattern: &str) -> Option<String> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return None;
    }
    let (case_insensitive, body) = match trimmed.strip_prefix("(?i)") {
        Some(rest) => (true, rest),
        None => (false, trimmed),
    };
    let rx_chars: Vec<char> = body.chars().collect();
    let mut pos = 0usize;
    let branches = parse_rx_branches(&rx_chars, &mut pos, false).ok()?;
    if pos != rx_chars.len() {
        return None;
    }

    let hay: Vec<char> = text.chars().collect();
    const MAX_STEPS: usize = 8_000;
    let mut ctx = RxCtx {
        hay: &hay,
        ci: case_insensitive,
        steps: 0,
        max_steps: MAX_STEPS,
    };

    for start in 0..hay.len() {
        if ctx.steps >= ctx.max_steps {
            break;
        }
        if let Some(end) = match_rx_branches(&branches, start, &mut ctx)
            && end > start
            && end - start <= 32
        {
            let matched: String = hay[start..end].iter().collect();
            let clean = matched.trim().to_string();
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    None
}

fn parse_class_literal(chars: &[char], pos: &mut usize) -> Result<char, ()> {
    let c = *chars.get(*pos).ok_or(())?;
    *pos += 1;
    if c == '\\' {
        let esc = *chars.get(*pos).ok_or(())?;
        *pos += 1;
        Ok(esc)
    } else {
        Ok(c)
    }
}

fn parse_rx_branches(chars: &[char], pos: &mut usize, in_group: bool) -> Result<Vec<Vec<RxNode>>, ()> {
    let mut branches = Vec::new();
    loop {
        let mut seq = Vec::new();
        while *pos < chars.len() {
            let c = chars[*pos];
            if c == '|' {
                *pos += 1;
                break;
            }
            if c == ')' {
                if in_group {
                    break;
                } else {
                    return Err(());
                }
            }
            let atom = match c {
                '.' => {
                    *pos += 1;
                    RxAtom::Any
                }
                '\\' => {
                    *pos += 1;
                    let esc = *chars.get(*pos).ok_or(())?;
                    *pos += 1;
                    match esc {
                        'd' => RxAtom::Digit(false),
                        'D' => RxAtom::Digit(true),
                        'w' => RxAtom::Word(false),
                        'W' => RxAtom::Word(true),
                        's' => RxAtom::Space(false),
                        'S' => RxAtom::Space(true),
                        'b' => RxAtom::WordBoundary,
                        other => RxAtom::Literal(other),
                    }
                }
                '[' => {
                    *pos += 1;
                    let negated = if chars.get(*pos) == Some(&'^') {
                        *pos += 1;
                        true
                    } else {
                        false
                    };
                    let mut items = Vec::new();
                    let mut closed = false;
                    while *pos < chars.len() {
                        if chars[*pos] == ']' {
                            *pos += 1;
                            closed = true;
                            break;
                        }
                        if chars[*pos] == '\\' {
                            *pos += 1;
                            let esc = *chars.get(*pos).ok_or(())?;
                            *pos += 1;
                            match esc {
                                'd' => {
                                    items.push(ClassItem::Digit(false));
                                    continue;
                                }
                                'D' => {
                                    items.push(ClassItem::Digit(true));
                                    continue;
                                }
                                'w' => {
                                    items.push(ClassItem::Word(false));
                                    continue;
                                }
                                'W' => {
                                    items.push(ClassItem::Word(true));
                                    continue;
                                }
                                's' => {
                                    items.push(ClassItem::Space(false));
                                    continue;
                                }
                                'S' => {
                                    items.push(ClassItem::Space(true));
                                    continue;
                                }
                                other => {
                                    if chars.get(*pos) == Some(&'-')
                                        && chars.get(*pos + 1).is_some_and(|&n| n != ']')
                                    {
                                        if chars.get(*pos + 1) == Some(&'\\')
                                            && matches!(
                                                chars.get(*pos + 2),
                                                Some('d' | 'D' | 'w' | 'W' | 's' | 'S')
                                            )
                                        {
                                            items.push(ClassItem::Range(other, other));
                                            items.push(ClassItem::Range('-', '-'));
                                            *pos += 1;
                                        } else {
                                            *pos += 1;
                                            let end_ch = parse_class_literal(chars, pos)?;
                                            items.push(ClassItem::Range(other, end_ch));
                                        }
                                    } else {
                                        items.push(ClassItem::Range(other, other));
                                    }
                                    continue;
                                }
                            }
                        }
                        let ch = chars[*pos];
                        *pos += 1;
                        if chars.get(*pos) == Some(&'-')
                            && chars.get(*pos + 1).is_some_and(|&n| n != ']')
                        {
                            if chars.get(*pos + 1) == Some(&'\\')
                                && matches!(
                                    chars.get(*pos + 2),
                                    Some('d' | 'D' | 'w' | 'W' | 's' | 'S')
                                )
                            {
                                items.push(ClassItem::Range(ch, ch));
                                items.push(ClassItem::Range('-', '-'));
                                *pos += 1;
                            } else {
                                *pos += 1;
                                let end_ch = parse_class_literal(chars, pos)?;
                                items.push(ClassItem::Range(ch, end_ch));
                            }
                        } else {
                            items.push(ClassItem::Range(ch, ch));
                        }
                    }
                    if !closed {
                        return Err(());
                    }
                    RxAtom::Class { negated, items }
                }
                '(' => {
                    *pos += 1;
                    if chars.get(*pos) == Some(&'?') && chars.get(*pos + 1) == Some(&':') {
                        *pos += 2;
                    }
                    let inner = parse_rx_branches(chars, pos, true)?;
                    if chars.get(*pos) != Some(&')') {
                        return Err(());
                    }
                    *pos += 1;
                    RxAtom::Group(inner)
                }
                '*' | '+' | '?' | '{' => return Err(()),
                other => {
                    *pos += 1;
                    RxAtom::Literal(other)
                }
            };

            let (min, max) = match chars.get(*pos) {
                Some('*') => {
                    *pos += 1;
                    (0, Some(32))
                }
                Some('+') => {
                    *pos += 1;
                    (1, Some(32))
                }
                Some('?') => {
                    *pos += 1;
                    (0, Some(1))
                }
                Some('{') => parse_rx_brace_quantifier(chars, pos)?,
                _ => (1, Some(1)),
            };

            seq.push(RxNode { atom, min, max });
        }
        branches.push(seq);
        if *pos >= chars.len() || (in_group && chars[*pos] == ')') {
            break;
        }
    }
    Ok(branches)
}

fn parse_rx_brace_quantifier(chars: &[char], pos: &mut usize) -> Result<(usize, Option<usize>), ()> {
    *pos += 1; // skip '{'
    let mut n1 = String::new();
    while *pos < chars.len() && chars[*pos].is_ascii_digit() {
        n1.push(chars[*pos]);
        *pos += 1;
    }
    let min: usize = n1.parse().map_err(|_| ())?;
    if chars.get(*pos) == Some(&'}') {
        *pos += 1;
        return Ok((min.min(32), Some(min.min(32))));
    }
    if chars.get(*pos) != Some(&',') {
        return Err(());
    }
    *pos += 1;
    if chars.get(*pos) == Some(&'}') {
        *pos += 1;
        return Ok((min.min(32), Some(32)));
    }
    let mut n2 = String::new();
    while *pos < chars.len() && chars[*pos].is_ascii_digit() {
        n2.push(chars[*pos]);
        *pos += 1;
    }
    if chars.get(*pos) != Some(&'}') {
        return Err(());
    }
    *pos += 1;
    let max: usize = n2.parse().map_err(|_| ())?;
    if max < min {
        return Err(());
    }
    Ok((min.min(32), Some(max.min(32))))
}

fn match_rx_branches(
    branches: &[Vec<RxNode>],
    start: usize,
    ctx: &mut RxCtx<'_>,
) -> Option<usize> {
    for seq in branches {
        if let Some(end) = match_rx_seq(seq, 0, start, ctx) {
            return Some(end);
        }
        if ctx.steps >= ctx.max_steps {
            return None;
        }
    }
    None
}

fn match_rx_seq(
    seq: &[RxNode],
    idx: usize,
    pos: usize,
    ctx: &mut RxCtx<'_>,
) -> Option<usize> {
    if ctx.steps >= ctx.max_steps {
        return None;
    }
    ctx.steps += 1;
    if idx >= seq.len() {
        return Some(pos);
    }
    let node = &seq[idx];
    let limit = node.max.unwrap_or(32);

    if matches!(node.atom, RxAtom::WordBoundary) {
        let before = pos > 0 && is_rx_word(ctx.hay[pos - 1]);
        let after = pos < ctx.hay.len() && is_rx_word(ctx.hay[pos]);
        if before != after {
            return match_rx_seq(seq, idx + 1, pos, ctx);
        }
        return None;
    }

    if let RxAtom::Group(ref branches) = node.atom {
        let mut group_ends = Vec::new();
        collect_group_rep_ends(branches, (node.min, limit), 0, pos, ctx, &mut group_ends);
        for end_pos in group_ends {
            if ctx.steps >= ctx.max_steps {
                return None;
            }
            if let Some(end) = match_rx_seq(seq, idx + 1, end_pos, ctx) {
                return Some(end);
            }
        }
        return None;
    }

    // Collect valid single-char repetition end offsets greedily, then backtrack longest -> shortest.
    let mut positions = vec![pos];
    let mut cur = pos;
    for _ in 0..limit {
        let Some(&ch) = ctx.hay.get(cur) else {
            break;
        };
        if match_rx_char_atom(&node.atom, ch, ctx.ci) {
            cur += 1;
            positions.push(cur);
        } else {
            break;
        }
    }

    for count in (node.min..positions.len()).rev() {
        if let Some(end) = match_rx_seq(seq, idx + 1, positions[count], ctx) {
            return Some(end);
        }
    }
    None
}

fn collect_rx_branches_ends(
    branches: &[Vec<RxNode>],
    pos: usize,
    ctx: &mut RxCtx<'_>,
    out: &mut Vec<usize>,
) {
    for seq in branches {
        if ctx.steps >= ctx.max_steps {
            return;
        }
        collect_rx_seq_ends(seq, 0, pos, ctx, out);
    }
}

fn collect_rx_seq_ends(
    seq: &[RxNode],
    idx: usize,
    pos: usize,
    ctx: &mut RxCtx<'_>,
    out: &mut Vec<usize>,
) {
    if ctx.steps >= ctx.max_steps {
        return;
    }
    ctx.steps += 1;
    if idx >= seq.len() {
        if !out.contains(&pos) {
            out.push(pos);
        }
        return;
    }
    let node = &seq[idx];
    let limit = node.max.unwrap_or(32);

    if matches!(node.atom, RxAtom::WordBoundary) {
        let before = pos > 0 && is_rx_word(ctx.hay[pos - 1]);
        let after = pos < ctx.hay.len() && is_rx_word(ctx.hay[pos]);
        if before != after {
            collect_rx_seq_ends(seq, idx + 1, pos, ctx, out);
        }
        return;
    }

    if let RxAtom::Group(ref branches) = node.atom {
        let mut group_ends = Vec::new();
        collect_group_rep_ends(branches, (node.min, limit), 0, pos, ctx, &mut group_ends);
        for end_pos in group_ends {
            if ctx.steps >= ctx.max_steps {
                return;
            }
            collect_rx_seq_ends(seq, idx + 1, end_pos, ctx, out);
        }
        return;
    }

    let mut positions = vec![pos];
    let mut cur = pos;
    for _ in 0..limit {
        let Some(&ch) = ctx.hay.get(cur) else {
            break;
        };
        if match_rx_char_atom(&node.atom, ch, ctx.ci) {
            cur += 1;
            positions.push(cur);
        } else {
            break;
        }
    }

    for count in (node.min..positions.len()).rev() {
        if ctx.steps >= ctx.max_steps {
            return;
        }
        collect_rx_seq_ends(seq, idx + 1, positions[count], ctx, out);
    }
}

fn collect_group_rep_ends(
    branches: &[Vec<RxNode>],
    bounds: (usize, usize),
    rep: usize,
    pos: usize,
    ctx: &mut RxCtx<'_>,
    out: &mut Vec<usize>,
) {
    let (min, max) = bounds;
    if ctx.steps >= ctx.max_steps {
        return;
    }
    ctx.steps += 1;
    if rep < max {
        let mut one_ends = Vec::new();
        collect_rx_branches_ends(branches, pos, ctx, &mut one_ends);
        for next_pos in one_ends {
            if ctx.steps >= ctx.max_steps {
                return;
            }
            if next_pos > pos {
                collect_group_rep_ends(branches, bounds, rep + 1, next_pos, ctx, out);
            } else if rep + 1 >= min && !out.contains(&pos) {
                out.push(pos);
            }
        }
    }
    if rep >= min && !out.contains(&pos) {
        out.push(pos);
    }
}

fn match_rx_char_atom(atom: &RxAtom, ch: char, ci: bool) -> bool {
    match atom {
        RxAtom::Any => ch != '\n',
        RxAtom::Literal(lit) => {
            if ci {
                ch.eq_ignore_ascii_case(lit)
            } else {
                ch == *lit
            }
        }
        RxAtom::Digit(neg) => ch.is_ascii_digit() ^ *neg,
        RxAtom::Word(neg) => is_rx_word(ch) ^ *neg,
        RxAtom::Space(neg) => ch.is_whitespace() ^ *neg,
        RxAtom::Class { negated, items } => {
            let hit = items.iter().any(|item| match *item {
                ClassItem::Range(lo, hi) => {
                    if ci {
                        let c = ch.to_ascii_lowercase();
                        c >= lo.to_ascii_lowercase() && c <= hi.to_ascii_lowercase()
                    } else {
                        ch >= lo && ch <= hi
                    }
                }
                ClassItem::Digit(neg) => ch.is_ascii_digit() ^ neg,
                ClassItem::Word(neg) => is_rx_word(ch) ^ neg,
                ClassItem::Space(neg) => ch.is_whitespace() ^ neg,
            });
            hit ^ *negated
        }
        RxAtom::Group(_) | RxAtom::WordBoundary => false,
    }
}

fn is_rx_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

// ============================================================================
// Topic Sanitization & Extraction
// ============================================================================

const TRIVIAL_PROMPTS: &[&str] = &[
    "yes",
    "yeah",
    "yep",
    "yup",
    "ok",
    "okay",
    "sure",
    "thanks",
    "thank you",
    "thx",
    "continue",
    "go ahead",
    "proceed",
    "do it",
    "implement",
    "implement please",
    "please implement",
    "sounds good",
    "looks good",
    "lgtm",
    "approved",
    "approve",
    "no",
    "nope",
    "stop",
    "cancel",
    "retry",
    "try again",
    "done",
];

const FILLER_PREFIXES: &[&str] = &[
    "please ",
    "can you please ",
    "could you please ",
    "would you please ",
    "can you ",
    "could you ",
    "would you ",
    "help me ",
    "i want to ",
    "i need to ",
    "we need to ",
    "let's ",
    "lets ",
    "go ahead and ",
    "hey, ",
    "hey ",
    "hi, ",
    "hi ",
    "hello, ",
    "hello ",
    "just ",
];

/// Strips Antigravity / system prompt wrappers (`<USER_REQUEST>`, `<ADDITIONAL_METADATA>`, slash commands).
pub fn unwrap_user_prompt(raw: &str) -> String {
    let mut s = raw.to_string();
    if let Some(start) = s.find("<USER_REQUEST>") {
        let after = &s[start + "<USER_REQUEST>".len()..];
        if let Some(end) = after.find("</USER_REQUEST>") {
            s = after[..end].to_string();
        } else {
            s = after.to_string();
        }
    } else {
        for tag in ["<ADDITIONAL_METADATA>", "<USER_SETTINGS_CHANGE>", "<system-reminder>"] {
            if let Some(idx) = s.find(tag) {
                s.truncate(idx);
            }
        }
    }
    let mut trimmed = s.trim();
    // Strip leading slash command token (e.g. `/grill-me`, `/plan`, `/boost`)
    while let Some(rest) = trimmed.strip_prefix('/') {
        let cmd_end = rest
            .find(|c: char| c.is_whitespace())
            .unwrap_or(rest.len());
        let cmd = &rest[..cmd_end];
        if !cmd.is_empty()
            && cmd
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            trimmed = rest[cmd_end..].trim_start();
        } else {
            break;
        }
    }
    trimmed.to_string()
}

/// Extracts a concise, redacted goal/topic phrase from a raw user prompt, returning `None` for
/// trivial confirmations ("yes", "implement please", "ok") so the prior task context is retained.
pub fn extract_topic(raw_prompt: &str, extracted_ticket: Option<&str>) -> Option<String> {
    let unwrapped = unwrap_user_prompt(raw_prompt);
    let lower_full = unwrapped
        .trim()
        .trim_matches(|c: char| matches!(c, '.' | '!' | '?' | ',' | ':' | ';'))
        .to_ascii_lowercase();
    if lower_full.is_empty() || TRIVIAL_PROMPTS.contains(&lower_full.as_str()) {
        return None;
    }
    extract_topic_inner(&unwrapped, extracted_ticket, false)
}

/// Variant used for explicit manual `poke task` pins where even short labels are accepted.
pub fn extract_topic_allow_short(raw: &str, extracted_ticket: Option<&str>) -> Option<String> {
    extract_topic_inner(raw, extracted_ticket, true)
}

fn extract_topic_inner(
    unwrapped: &str,
    extracted_ticket: Option<&str>,
    allow_short: bool,
) -> Option<String> {
    let redacted = redact_secrets(unwrapped);

    // Take first non-empty line, then first clause before sentence terminator
    let first_line = redacted
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?
        .to_string();

    let mut s = first_line;
    for end_pat in [". ", "? ", "! "] {
        if let Some(idx) = s.find(end_pat)
            && idx >= 8
        {
            s.truncate(idx);
            break;
        }
    }

    // Remove the already-extracted ticket token so we don't repeat `"PROJ-123: PROJ-123 ..."`
    if let Some(tk) = extracted_ticket {
        s = strip_ticket_occurrence(&s, tk);
    }

    // Strip polite filler prefixes
    let mut cleaned = s.trim().to_string();
    loop {
        let lower = cleaned.to_ascii_lowercase();
        let mut stripped = false;
        for pfx in FILLER_PREFIXES {
            if lower.starts_with(pfx) {
                cleaned = cleaned[pfx.len()..].trim_start().to_string();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }

    // Collapse whitespace, strip decorative quotes/markdown/trailing punctuation
    let collapsed: String = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | ':' | '-' | ';' | ',' | '.' | '!' | '?'))
        .trim()
        .to_string();

    let lower_clean = collapsed.to_ascii_lowercase();
    if collapsed.is_empty()
        || (!allow_short
            && (collapsed.chars().count() < 4
                || TRIVIAL_PROMPTS.contains(&lower_clean.as_str())))
    {
        return None;
    }

    // Preserve printable Unicode (e.g. accented Latin / Vietnamese) while stripping controls and
    // invisible bidi / zero-width formatting characters.
    let safe: String = collapsed
        .chars()
        .filter(|&c| is_safe_display_char(c))
        .collect();
    let trimmed = safe.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(truncate_words(trimmed, 40))
}

fn is_bidi_or_zero_width(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
    )
}

fn is_safe_display_char(c: char) -> bool {
    !c.is_control() && !is_bidi_or_zero_width(c)
}

fn strip_ticket_occurrence(text: &str, ticket: &str) -> String {
    let lower_text = text.to_ascii_lowercase();
    let lower_tk = ticket.to_ascii_lowercase();
    let Some(idx) = lower_text.find(&lower_tk) else {
        return text.to_string();
    };
    let before = text[..idx].trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, '[' | '(' | ':' | '-' | '/')
    });
    let after = text[idx + ticket.len()..].trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, ']' | ')' | ':' | '-' | ',' | '.')
    });

    // Also strip dangling prepositions right before the ticket like "work on PROJ-123"
    let before_clean = before
        .strip_suffix(" on")
        .or_else(|| before.strip_suffix(" for"))
        .or_else(|| before.strip_suffix(" ticket"))
        .or_else(|| before.strip_suffix(" issue"))
        .unwrap_or(before)
        .trim();

    if before_clean.is_empty() {
        after.to_string()
    } else if after.is_empty() {
        before_clean.to_string()
    } else {
        format!("{before_clean} {after}")
    }
}

/// Sanitizes a Git commit subject (redacting secrets, stripping duplicate ticket, keeping concise).
pub fn sanitize_commit_subject(raw: &str, ticket: Option<&str>) -> Option<String> {
    let redacted = redact_secrets(raw);
    let line = redacted.lines().next().unwrap_or("").trim();
    if line.is_empty() {
        return None;
    }
    let body = match ticket {
        Some(tk) => {
            let stripped = strip_ticket_occurrence(line, tk);
            if stripped.trim().is_empty() {
                line.to_string()
            } else {
                stripped
            }
        }
        None => line.to_string(),
    };
    let safe: String = body
        .chars()
        .filter(|&c| is_safe_display_char(c))
        .collect();
    let clean = safe.trim();
    if clean.is_empty() {
        None
    } else {
        Some(truncate_words(clean, 44))
    }
}

// ============================================================================
// Tool Call & Snag Classification
// ============================================================================

/// Decodes Codex-style stringified JSON tool arguments once into a `Cow<'_, Value>` so callers
/// never re-parse the same JSON string across path, basename, and command extractors.
fn decode_tool_args<'a>(args: Option<&'a Value>) -> Option<Cow<'a, Value>> {
    let val = args?;
    if let Value::String(s) = val {
        let trimmed = s.trim();
        if (trimmed.starts_with('{') || trimmed.starts_with('"'))
            && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
        {
            return Some(Cow::Owned(parsed));
        }
    }
    Some(Cow::Borrowed(val))
}

/// Categorizes an AI tool call and extracts a privacy-safe short target (filename basename or
/// short command label) plus an optional `cwd_hint` for `.git/HEAD` resolution.
pub fn classify_tool_call(
    tool_name: &str,
    args: Option<&Value>,
    summary_hint: Option<&str>,
) -> (ToolAction, Option<PathBuf>) {
    let name_lower = tool_name.to_ascii_lowercase();
    let decoded_args = decode_tool_args(args);
    let args_ref = decoded_args.as_deref();
    let cwd_hint = args_ref.and_then(extract_path_hint_from_value);

    // 1. Editing / writing tools
    if matches!(
        name_lower.as_str(),
        "edit"
            | "edit_file"
            | "write"
            | "write_file"
            | "write_to_file"
            | "multiedit"
            | "multi_replace_file_content"
            | "replace_file_content"
            | "notebookedit"
            | "apply_patch"
            | "str_replace_editor"
            | "create_file"
    ) || name_lower.contains("edit")
        || name_lower.contains("write")
        || name_lower.contains("patch")
    {
        return (
            ToolAction {
                category: ToolCategory::Editing,
                target: args_ref.and_then(extract_file_basename_from_value),
            },
            cwd_hint,
        );
    }

    // 2. Reading tools
    if matches!(
        name_lower.as_str(),
        "read"
            | "read_file"
            | "view_file"
            | "view_file_outline"
            | "view_code_item"
            | "read_resource"
    ) || name_lower.starts_with("read_")
        || name_lower.starts_with("view_")
    {
        return (
            ToolAction {
                category: ToolCategory::Reading,
                target: args_ref.and_then(extract_file_basename_from_value),
            },
            cwd_hint,
        );
    }

    // 3. Search / discovery tools
    if matches!(
        name_lower.as_str(),
        "grep"
            | "glob"
            | "ls"
            | "grep_search"
            | "find_by_name"
            | "list_dir"
            | "ripgrep"
            | "search_files"
            | "find_files"
    ) || name_lower.contains("grep")
        || name_lower.contains("glob")
        || name_lower.contains("find_by")
        || name_lower.contains("list_dir")
    {
        return (
            ToolAction {
                category: ToolCategory::Searching,
                target: args_ref.and_then(extract_file_basename_from_value),
            },
            cwd_hint,
        );
    }

    // 4. Web / browser tools
    if name_lower.contains("web")
        || name_lower.contains("browser")
        || name_lower.contains("fetch")
        || name_lower.contains("search_web")
        || name_lower.contains("read_url")
    {
        return (
            ToolAction {
                category: ToolCategory::Web,
                target: None,
            },
            cwd_hint,
        );
    }

    // 5. Shell / command execution tools
    if matches!(
        name_lower.as_str(),
        "bash"
            | "shell"
            | "shell_command"
            | "run_command"
            | "exec_command"
            | "terminal"
            | "run_shell_command"
            | "execute"
    ) || name_lower.contains("command")
        || name_lower.contains("shell")
        || name_lower.contains("bash")
    {
        let cmd_str = args_ref.and_then(extract_command_from_value);
        let action = classify_shell_command(cmd_str.as_deref(), summary_hint);
        return (action, cwd_hint);
    }

    (
        ToolAction {
            category: ToolCategory::Other,
            target: args_ref.and_then(extract_file_basename_from_value),
        },
        cwd_hint,
    )
}

fn classify_shell_command(cmd_opt: Option<&str>, summary_hint: Option<&str>) -> ToolAction {
    let cmd_raw = cmd_opt.unwrap_or("").trim().trim_matches('"');
    let lower = cmd_raw.to_ascii_lowercase();

    // Testing & typechecking / linting
    if lower.contains("cargo test")
        || lower.contains("pytest")
        || lower.contains("npm test")
        || lower.contains("pnpm test")
        || lower.contains("yarn test")
        || lower.contains("bun test")
        || lower.contains("vitest")
        || lower.contains("jest")
        || lower.contains("go test")
        || lower.contains("rspec")
        || lower.contains("unittest")
        || lower.contains("mocha")
        || lower.contains("mvn test")
        || lower.contains("gradle test")
        || lower.contains("cargo clippy")
        || lower.contains("cargo check")
        || lower.contains("eslint")
        || lower.contains("mypy")
        || lower.contains("ruff")
    {
        let target = if lower.contains("cargo test") {
            Some("cargo test".to_string())
        } else if lower.contains("cargo clippy") {
            Some("clippy".to_string())
        } else if lower.contains("cargo check") {
            Some("cargo check".to_string())
        } else if lower.contains("pytest") {
            Some("pytest".to_string())
        } else if lower.contains("vitest") {
            Some("vitest".to_string())
        } else if lower.contains("jest") {
            Some("jest".to_string())
        } else if lower.contains("go test") {
            Some("go test".to_string())
        } else {
            None
        };
        return ToolAction {
            category: ToolCategory::Testing,
            target,
        };
    }

    // Building / compiling
    if lower.contains("cargo build")
        || lower.contains("npm run build")
        || lower.contains("pnpm build")
        || lower.contains("yarn build")
        || lower.contains("vite build")
        || lower.contains("next build")
        || lower.contains("docker build")
        || lower.starts_with("tsc")
        || lower.contains(" tsc")
        || lower.starts_with("make ")
        || lower == "make"
        || lower.contains("cmake")
        || lower.contains("gradle build")
        || lower.contains("mvn package")
    {
        return ToolAction {
            category: ToolCategory::Building,
            target: None,
        };
    }

    // Git commands
    if lower.starts_with("git ") || lower.contains("&& git ") || lower.contains("; git ") {
        let sub = lower
            .split("git ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .filter(|s| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
            .map(|s| format!("git {s}"));
        return ToolAction {
            category: ToolCategory::Git,
            target: sub,
        };
    }

    // Code search commands
    if lower.starts_with("rg ")
        || lower.starts_with("grep ")
        || lower.starts_with("find ")
        || lower.starts_with("fd ")
    {
        return ToolAction {
            category: ToolCategory::Searching,
            target: None,
        };
    }

    let hint_target = summary_hint
        .map(redact_secrets)
        .map(|s| s.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty() && s.len() <= 28)
        .map(|s| s.to_ascii_lowercase());

    ToolAction {
        category: ToolCategory::Running,
        target: hint_target,
    }
}

/// Classifies a tool/command error message into a concise snag label.
pub fn classify_snag(output: &str) -> String {
    let lower = output.to_ascii_lowercase();
    if lower.contains("test result: failed")
        || lower.contains("assertionerror")
        || lower.contains("assertion failed")
        || lower.contains("tests failed")
        || lower.contains("failed test")
        || lower.contains("pytest")
        || lower.contains("panicked at")
    {
        "tests failed".to_string()
    } else if lower.contains("error[e")
        || lower.contains("could not compile")
        || lower.contains("build failed")
        || lower.contains("syntaxerror")
        || lower.contains("typeerror")
        || lower.contains("cannot find")
        || lower.contains("compilation failed")
    {
        "build error".to_string()
    } else if lower.contains("clippy") || lower.contains("eslint") || lower.contains("ruff") {
        "lint error".to_string()
    } else if lower.contains("merge conflict")
        || lower.contains("conflict (")
        || lower.contains("fatal:")
    {
        "git error".to_string()
    } else {
        "command failed".to_string()
    }
}

fn extract_command_from_value(val: &Value) -> Option<String> {
    if let Some(s) = val.as_str() {
        return Some(s.to_string());
    }
    let obj = val.as_object()?;
    for key in ["CommandLine", "command", "cmd", "script"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            return Some(s.trim().trim_matches('"').to_string());
        }
    }
    None
}

fn extract_path_hint_from_value(val: &Value) -> Option<PathBuf> {
    let obj = val.as_object()?;
    for key in [
        "cwd",
        "Cwd",
        "workdir",
        "Path",
        "path",
        "file_path",
        "filepath",
        "TargetFile",
        "SearchPath",
        "DirectoryPath",
        "directory",
    ] {
        if let Some(raw) = obj.get(key).and_then(Value::as_str) {
            let cleaned = raw.trim().trim_matches('"');
            if cleaned.starts_with('/') || (cleaned.len() > 2 && cleaned.as_bytes()[1] == b':') {
                return Some(PathBuf::from(cleaned));
            }
        }
    }
    None
}

fn extract_file_basename_from_value(val: &Value) -> Option<String> {
    let obj = val.as_object()?;
    for key in [
        "Path",
        "path",
        "file_path",
        "filepath",
        "TargetFile",
        "filename",
        "file",
    ] {
        if let Some(raw) = obj.get(key).and_then(Value::as_str) {
            let cleaned = raw.trim().trim_matches('"');
            if let Some(name) = Path::new(cleaned).file_name().and_then(|n| n.to_str()) {
                let safe: String = name
                    .chars()
                    .filter(|c| c.is_ascii_graphic())
                    .collect();
                if !safe.is_empty() && safe != "." && safe != ".." {
                    return Some(truncate_chars(&safe, 26));
                }
            }
        }
    }
    None
}

pub fn truncate_words(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out = String::new();
    for word in s.split_whitespace() {
        let needed = if out.is_empty() {
            word.chars().count()
        } else {
            out.chars().count() + 1 + word.chars().count()
        };
        if needed > max_chars.saturating_sub(3) {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    if out.is_empty() {
        return truncate_chars(s, max_chars);
    }
    format!("{out}...")
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let take = max_chars.saturating_sub(3);
    let prefix: String = s.chars().take(take).collect();
    format!("{prefix}...")
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h16_redact_secrets_handles_auth_headers_spaced_kv_and_urls() {
        // Authorization: Bearer / Basic keeps scheme word and redacts the actual token.
        assert_eq!(
            redact_secrets("Authorization: Bearer my-super-secret-token"),
            "Authorization: Bearer [redacted]"
        );
        assert_eq!(
            redact_secrets("Authorization: Basic dXNlcjpwYXNz"),
            "Authorization: Basic [redacted]"
        );
        assert_eq!(
            redact_secrets("Authorization: raw-secret-token"),
            "Authorization: [redacted]"
        );
        assert_eq!(
            redact_secrets("curl -H 'Authorization: Bearer tok123' https://api.example.com/v1"),
            "curl -H 'Authorization: Bearer [redacted] https://api.example.com/v1"
        );

        // Spaced `key: val` and `key = val` assignments.
        assert_eq!(redact_secrets("password: hunter2"), "password: [redacted]");
        assert_eq!(redact_secrets("password = hunter2"), "password = [redacted]");
        assert_eq!(redact_secrets("api_key : supersecret"), "api_key : [redacted]");
        assert_eq!(redact_secrets("X-API-Key: topsecret"), "X-API-Key: [redacted]");
        assert_eq!(redact_secrets("\"token\": \"abc123\""), "\"token\": [redacted]");

        // URL credentials and sensitive query parameters (checked before `:`/`=` split!).
        assert_eq!(
            redact_secrets("https://alice:s3cr3t@example.com/v1/items"),
            "https://alice:[redacted]@example.com/v1/items"
        );
        assert_eq!(
            redact_secrets("https://example.com/api?api_key=secret&page=2&token=abc"),
            "https://example.com/api?api_key=[redacted]&page=2&token=[redacted]"
        );
        assert_eq!(
            redact_secrets(
                "DATABASE_URL=postgres://admin:p4ss@db.local:5432/prod?password=pw2&sslmode=require"
            ),
            "DATABASE_URL=postgres://admin:[redacted]@db.local:5432/prod?password=[redacted]&sslmode=require"
        );
        assert_eq!(
            redact_secrets("https://example.com/cb#access_token=oauthsecret&state=ok"),
            "https://example.com/cb#access_token=[redacted]&state=ok"
        );
        assert_eq!(
            redact_secrets("https://example.com/api?authorization=mysecret&page=1"),
            "https://example.com/api?authorization=[redacted]&page=1"
        );
        assert_eq!(
            redact_secrets("https://example.com/api?Proxy-Authorization=mysecret"),
            "https://example.com/api?Proxy-Authorization=[redacted]"
        );

        // Non-sensitive `key=val` / `key:val` prefixes carrying a known secret token in `rhs`.
        assert_eq!(
            redact_secrets("env:eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjMifQ.sig"),
            "env:[redacted]"
        );
        assert_eq!(
            redact_secrets("foo=sk-1234567890abcdef"),
            "foo=[redacted]"
        );
        assert_eq!(
            redact_secrets("bar:ghp_1234567890abcdef"),
            "bar:[redacted]"
        );
        assert_eq!(
            redact_secrets("cfg:prod:sk-1234567890abcdef"),
            "cfg:prod:[redacted]"
        );
        assert_eq!(
            redact_secrets("foo=\"sk-1234567890abcdef\","),
            "foo=[redacted]"
        );

        // Non-sensitive prose and normal URLs remain intact.
        assert_eq!(
            redact_secrets("fix OAuth token refresh"),
            "fix OAuth token refresh"
        );
        assert_eq!(
            redact_secrets("fix authorization flow"),
            "fix authorization flow"
        );
        assert_eq!(
            redact_secrets("https://example.com/docs?tab=overview#intro"),
            "https://example.com/docs?tab=overview#intro"
        );
    }

    #[test]
    fn h24_custom_regex_supports_class_shorthands_and_group_alternation_backtracking() {
        // Character class shorthands: \d, \D, \w, \W, \s, \S inside [...]
        assert!(is_valid_custom_ticket_pattern(r"[A-Z\d]+-\d+"));
        assert_eq!(
            match_custom_ticket("deploy A1B2-409 soon", r"[A-Z\d]+-\d+").as_deref(),
            Some("A1B2-409")
        );
        // Must NOT match literal 'd' as a digit inside [A-Z\d]
        assert_eq!(match_custom_ticket("Ad-409", r"[A-Z\d]+-\d+"), None);
        assert_eq!(
            match_custom_ticket("99-abc", r"[^\d]+").as_deref(),
            Some("-abc")
        );
        assert_eq!(
            match_custom_ticket("123XYZ", r"[\D]+").as_deref(),
            Some("XYZ")
        );
        assert_eq!(
            match_custom_ticket("item_12-3", r"[\w]+-\d+").as_deref(),
            Some("item_12-3")
        );
        assert_eq!(
            match_custom_ticket("foo---bar", r"[\W]+").as_deref(),
            Some("---")
        );
        assert_eq!(
            match_custom_ticket("foo\tbar", r"foo[\s]bar").as_deref(),
            Some("foo\tbar")
        );
        assert_eq!(
            match_custom_ticket("   XY-9", r"[\S]+").as_deref(),
            Some("XY-9")
        );

        // Group alternation backtracking: (ENG|ENGR)-\d+ must match "ENGR-123"!
        assert_eq!(
            match_custom_ticket("fix ENGR-123 auth flow", r"(ENG|ENGR)-\d+").as_deref(),
            Some("ENGR-123")
        );
        assert_eq!(
            match_custom_ticket("fix ENG-45 auth flow", r"(ENG|ENGR)-\d+").as_deref(),
            Some("ENG-45")
        );
        assert_eq!(
            match_custom_ticket("fix ENGR-99", r"(?:ENG|ENGR)-\d+").as_deref(),
            Some("ENGR-99")
        );
        // Quantified group backtracking
        assert_eq!(
            match_custom_ticket("ABABC", r"(A|AB)+C").as_deref(),
            Some("ABABC")
        );
        // Bounded step budget protects against catastrophic backtracking
        assert_eq!(
            match_custom_ticket("aaaaaaaaaaaaaaaaaaaaaaaaaaaaac", r"(a+)+b"),
            None
        );
    }

    #[test]
    fn m29_clears_stale_prompt_ticket_on_ticketless_branch_and_preserves_unicode() {
        let t0 = Instant::now();
        let mut tracker = SessionTaskTracker::default();

        // 1. Start a ticketed task on a ticketless branch (no branch_ticket).
        let (ctx1, speak1) = tracker.observe(
            &TaskUpdate {
                provider: "claude_code".to_string(),
                session_key: Some("claude:main".to_string()),
                phase: TaskPhase::Starting,
                ticket: Some("PROJ-123".to_string()),
                topic: Some("fix login".to_string()),
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: None,
            },
            t0,
        );
        assert!(speak1);
        assert_eq!(ctx1.ticket.as_deref(), Some("PROJ-123"));

        // 2. Trivial reply (ticket=None, topic=None) retains PROJ-123.
        let (ctx2, speak2) = tracker.observe(
            &TaskUpdate {
                provider: "claude_code".to_string(),
                session_key: Some("claude:main".to_string()),
                phase: TaskPhase::Starting,
                ticket: None,
                topic: None,
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: None,
            },
            t0 + Duration::from_secs(5),
        );
        assert!(!speak2);
        assert_eq!(ctx2.ticket.as_deref(), Some("PROJ-123"));

        // 3. Brand-new topic without a ticket on a ticketless branch clears stale PROJ-123!
        let (ctx3, speak3) = tracker.observe(
            &TaskUpdate {
                provider: "claude_code".to_string(),
                session_key: Some("claude:main".to_string()),
                phase: TaskPhase::Starting,
                ticket: None,
                topic: Some("refactor navbar layout".to_string()),
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: None,
            },
            t0 + Duration::from_secs(15),
        );
        assert!(speak3);
        assert_eq!(ctx3.ticket, None);
        assert_eq!(ctx3.topic.as_deref(), Some("refactor navbar layout"));

        // 4. Printable Unicode (accented Latin / Vietnamese) is preserved, while control/bidi/ZWSP are stripped.
        assert_eq!(
            extract_topic("Sửa lỗi đăng nhập café", None).as_deref(),
            Some("Sửa lỗi đăng nhập café")
        );
        assert_eq!(
            extract_topic("café\u{200B}\u{202E}\x1bmenu", None).as_deref(),
            Some("cafémenu")
        );
        assert_eq!(
            sanitize_commit_subject("PROJ-42: Sửa lỗi hiển thị café\u{200B}", Some("PROJ-42"))
                .as_deref(),
            Some("Sửa lỗi hiển thị café")
        );
    }

    #[test]
    fn p7_classify_tool_call_decodes_codex_stringified_args_once_into_cow() {
        // Codex stringified JSON object -> decoded once into Cow::Owned(Object)
        let stringified = Value::String(
            r#"{"command":"cargo test --lib","cwd":"/repo/poke","file_path":"/repo/poke/src/lib.rs"}"#
                .to_string(),
        );
        assert!(matches!(
            decode_tool_args(Some(&stringified)),
            Some(Cow::Owned(Value::Object(_)))
        ));

        let (shell_act, shell_cwd) = classify_tool_call("shell", Some(&stringified), None);
        assert_eq!(shell_act.category, ToolCategory::Testing);
        assert_eq!(shell_act.target.as_deref(), Some("cargo test"));
        assert_eq!(shell_cwd, Some(PathBuf::from("/repo/poke")));

        let (edit_act, edit_cwd) = classify_tool_call("edit_file", Some(&stringified), None);
        assert_eq!(edit_act.category, ToolCategory::Editing);
        assert_eq!(edit_act.target.as_deref(), Some("lib.rs"));
        assert_eq!(edit_cwd, Some(PathBuf::from("/repo/poke")));

        // Already-parsed JSON object -> zero-copy Cow::Borrowed
        let parsed_obj = serde_json::json!({"path": "/repo/src/main.rs"});
        assert!(matches!(
            decode_tool_args(Some(&parsed_obj)),
            Some(Cow::Borrowed(Value::Object(_)))
        ));
        let (read_act, read_cwd) = classify_tool_call("read_file", Some(&parsed_obj), None);
        assert_eq!(read_act.category, ToolCategory::Reading);
        assert_eq!(read_act.target.as_deref(), Some("main.rs"));
        assert_eq!(read_cwd, Some(PathBuf::from("/repo/src/main.rs")));

        // Plain non-JSON string command -> zero-copy Cow::Borrowed
        let plain_cmd = Value::String("git status".to_string());
        assert!(matches!(
            decode_tool_args(Some(&plain_cmd)),
            Some(Cow::Borrowed(Value::String(_)))
        ));
        let (git_act, git_cwd) = classify_tool_call("bash", Some(&plain_cmd), None);
        assert_eq!(git_act.category, ToolCategory::Git);
        assert_eq!(git_act.target.as_deref(), Some("git status"));
        assert_eq!(git_cwd, None);
    }

    #[test]
    fn active_display_prioritizes_running_sessions_counts_concurrent_and_expires_stale_runs() {
        let t0 = Instant::now();
        let mut tracker = SessionTaskTracker::default();

        // Session A starts and enters Doing at t0
        tracker.observe(
            &TaskUpdate {
                provider: "antigravity".to_string(),
                session_key: Some("agy:sess-a".to_string()),
                phase: TaskPhase::Starting,
                ticket: None,
                topic: Some("build agent audit".to_string()),
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: None,
            },
            t0,
        );
        // Session B starts at t0 + 5s -> both A and B running -> shows B with "+1 active"!
        tracker.observe(
            &TaskUpdate {
                provider: "antigravity".to_string(),
                session_key: Some("agy:sess-b".to_string()),
                phase: TaskPhase::Starting,
                ticket: None,
                topic: Some("run local ci to check".to_string()),
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: None,
            },
            t0 + Duration::from_secs(5),
        );
        let d_both = tracker.active_display(t0 + Duration::from_secs(6)).unwrap();
        assert_eq!(d_both.label, "run local ci to check");
        assert_eq!(d_both.phase, TaskPhase::Starting);
        assert_eq!(d_both.other_running_count, 1);
        assert!(tracker.has_running_session(t0 + Duration::from_secs(6)));

        // Session B finishes at t0 + 10s -> Session A is STILL running so hover card switches back to A!
        tracker.observe(
            &TaskUpdate {
                provider: "antigravity".to_string(),
                session_key: Some("agy:sess-b".to_string()),
                phase: TaskPhase::Finished,
                ticket: None,
                topic: None,
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: None,
            },
            t0 + Duration::from_secs(10),
        );
        let d_after_b_done = tracker.active_display(t0 + Duration::from_secs(12)).unwrap();
        assert_eq!(d_after_b_done.label, "build agent audit");
        assert_eq!(d_after_b_done.phase, TaskPhase::Starting);
        assert_eq!(d_after_b_done.other_running_count, 0);

        // Session A enters Waiting (ask_question) -> no running sessions left!
        tracker.observe(
            &TaskUpdate {
                provider: "antigravity".to_string(),
                session_key: Some("agy:sess-a".to_string()),
                phase: TaskPhase::Waiting,
                ticket: None,
                topic: None,
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: None,
            },
            t0 + Duration::from_secs(15),
        );
        assert!(!tracker.has_running_session(t0 + Duration::from_secs(16)));
        let d_wait = tracker.active_display(t0 + Duration::from_secs(16)).unwrap();
        assert_eq!(d_wait.phase, TaskPhase::Waiting);
        assert_eq!(d_wait.label, "build agent audit");

        // Session C starts at t0 + 20s and goes silent past RUNNING_SESSION_TTL (180s) ->
        // expires out of running so hover falls back to latest non-running session (never stuck Working!).
        tracker.observe(
            &TaskUpdate {
                provider: "claude_code".to_string(),
                session_key: Some("claude:sess-c".to_string()),
                phase: TaskPhase::Starting,
                ticket: None,
                topic: Some("abandoned chat".to_string()),
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: None,
            },
            t0 + Duration::from_secs(20),
        );
        assert_eq!(
            tracker.next_running_expiry(t0 + Duration::from_secs(25)),
            Some(t0 + Duration::from_secs(20) + RUNNING_SESSION_TTL)
        );
        let after_ttl = t0 + Duration::from_secs(20) + RUNNING_SESSION_TTL + Duration::from_secs(1);
        assert!(!tracker.has_running_session(after_ttl));
        let d_expired = tracker.active_display(after_ttl).unwrap();
        assert_ne!(d_expired.label, "abandoned chat");
        assert!(!d_expired.phase.is_running());

        // Blank TaskUpdate must not wipe out active_display
        tracker.observe(
            &TaskUpdate {
                provider: "claude_desktop".to_string(),
                session_key: None,
                phase: TaskPhase::Finished,
                ticket: None,
                topic: None,
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: None,
            },
            after_ttl + Duration::from_secs(1),
        );
        assert!(tracker.active_display(after_ttl + Duration::from_secs(2)).is_some());
    }

    #[test]
    fn unscoped_codex_history_starting_is_reconciled_into_scoped_session() {
        let t0 = Instant::now();
        let mut tracker = SessionTaskTracker::default();

        // Unscoped prompt from Codex history.jsonl (session_key == None)
        tracker.observe(
            &TaskUpdate {
                provider: "codex".to_string(),
                session_key: None,
                phase: TaskPhase::Starting,
                ticket: Some("COD-77".to_string()),
                topic: Some("refactor parser".to_string()),
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: None,
            },
            t0,
        );
        assert!(tracker.has_running_session(t0 + Duration::from_secs(1)));

        // Scoped rollout session finishes -> inherits COD-77 & clears unscoped Starting orphan!
        let (ctx, _) = tracker.observe(
            &TaskUpdate {
                provider: "codex".to_string(),
                session_key: Some("codex:rollout-1".to_string()),
                phase: TaskPhase::Finished,
                ticket: None,
                topic: None,
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: None,
            },
            t0 + Duration::from_secs(5),
        );
        assert_eq!(ctx.ticket.as_deref(), Some("COD-77"));
        assert_eq!(ctx.topic.as_deref(), Some("refactor parser"));
        assert!(
            !tracker.has_running_session(t0 + Duration::from_secs(6)),
            "unscoped history.jsonl Starting entry must be consumed so Codex is not stuck running"
        );
    }
}
