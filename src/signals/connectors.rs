use crate::config::ConnectionsConfig;
use crate::game::TaskSignalKind;
use crate::signals::hooks::integration_status;
use crate::signals::log_tail::{
    DesktopActivityTracker, LogTailMetrics, ProviderLogTracker, SessionCooldownFilter,
};
use crate::signals::task_context::TaskUpdate;
use crate::signals::{SignalEvent, SignalSource};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ConnectorStatus {
    pub id: &'static str,
    pub name: &'static str,
    pub subtitle: &'static str,
    pub signal_desc: &'static str,
    pub detected: bool,
    pub enabled: bool,
    pub hook_provider: Option<&'static str>,
    pub hook_installed: bool,
    pub skill_installed: bool,
}

#[derive(Debug, Clone)]
pub enum ConnectorUpdate {
    Signal(SignalEvent),
    TaskActivity(TaskUpdate),
    /// Silent read-only task backfill from a recently modified transcript at startup
    /// (second field is the file's real modification age; never triggers EXP or speech).
    SeedTaskActivity(TaskUpdate, Duration),
    ActiveApp(Option<&'static str>),
    Statuses(Vec<ConnectorStatus>),
}

pub const CONNECTOR_IDS: &[&str] = &[
    "antigravity",
    "codex",
    "chatgpt_desktop",
    "claude_code",
    "claude_desktop",
    "gemini",
];

/// Connectors that have a desktop GUI app whose foreground presence should be tracked.
/// CLI-only connectors (`claude_code`, `gemini`) are intentionally excluded so foreground OS
/// polling never runs when only CLI connectors are enabled.
pub const DESKTOP_FOREGROUND_CONNECTOR_IDS: &[&str] = &[
    "antigravity",
    "codex",
    "chatgpt_desktop",
    "claude_desktop",
];

fn has_desktop_foreground_connector_enabled(cfg: &ConnectionsConfig) -> bool {
    DESKTOP_FOREGROUND_CONNECTOR_IDS
        .iter()
        .any(|&id| is_connector_enabled(cfg, id))
}

pub fn app_display_name(id: &str) -> &'static str {
    match id {
        "antigravity" | "agy" => "Antigravity",
        "codex" => "Codex",
        "chatgpt_desktop" => "ChatGPT Desktop",
        "claude_code" | "claude" => "Claude Code",
        "claude_desktop" => "Claude Desktop",
        "gemini" => "Gemini CLI",
        _ => "AI App",
    }
}

pub fn is_connector_enabled(cfg: &ConnectionsConfig, id: &str) -> bool {
    match id {
        "antigravity" => cfg.antigravity,
        "codex" => cfg.codex,
        "chatgpt_desktop" => cfg.chatgpt_desktop,
        "claude_code" => cfg.claude_code,
        "claude_desktop" => cfg.claude_desktop,
        "gemini" => cfg.gemini,
        _ => false,
    }
}

/// Pure cross-platform path resolver so both macOS and Windows connector locations are
/// deterministic and directly unit-testable on any host OS.
pub fn connector_paths_for(
    id: &str,
    home: &Path,
    app_data: Option<&Path>,
    local_app_data: Option<&Path>,
    target_os: &str,
) -> Vec<PathBuf> {
    match id {
        "antigravity" => vec![home.join(".gemini").join("antigravity").join("brain")],
        "codex" => vec![
            home.join(".codex").join("sessions"),
            home.join(".codex").join("history.jsonl"),
        ],
        "claude_code" => vec![home.join(".claude").join("projects")],
        "gemini" => vec![home.join(".gemini").join("tmp")],
        "claude_desktop" => {
            if target_os == "windows" {
                let mut out = Vec::new();
                if let Some(roaming) = app_data {
                    out.push(roaming.join("Claude").join("logs"));
                    out.push(roaming.join("Claude"));
                } else {
                    out.push(
                        home.join("AppData")
                            .join("Roaming")
                            .join("Claude")
                            .join("logs"),
                    );
                }
                out
            } else {
                vec![
                    home.join("Library")
                        .join("Application Support")
                        .join("Claude")
                        .join("logs"),
                    home.join("Library")
                        .join("Application Support")
                        .join("Claude"),
                ]
            }
        }
        "chatgpt_desktop" => {
            if target_os == "windows" {
                let mut out = Vec::new();
                let local = local_app_data
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| home.join("AppData").join("Local"));
                out.push(local.join("OpenAI"));
                let pkgs = local.join("Packages");
                if let Ok(entries) = fs::read_dir(&pkgs) {
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if name.starts_with("OpenAI.ChatGPT") {
                            out.push(entry.path().join("LocalCache"));
                        }
                    }
                }
                out
            } else {
                vec![
                    home.join("Library")
                        .join("Application Support")
                        .join("com.openai.chat"),
                ]
            }
        }
        _ => Vec::new(),
    }
}

pub fn current_connector_paths(id: &str) -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let app_data = dirs::config_dir();
    let local_app_data = dirs::data_local_dir();
    let target_os = if cfg!(target_os = "windows") {
        "windows"
    } else {
        "macos"
    };
    connector_paths_for(
        id,
        &home,
        app_data.as_deref(),
        local_app_data.as_deref(),
        target_os,
    )
}

/// Inspects all 6 supported desktop & CLI AI apps for the GUI Connections tab.
pub fn inspect_connectors(cfg: &ConnectionsConfig) -> Vec<ConnectorStatus> {
    let specs: &[(&str, &str, &str, &str, Option<&str>)] = &[
        (
            "antigravity",
            "Antigravity",
            "Desktop App, IDE & agy CLI",
            "Transcript watcher + optional plugin (auto-launch & /pokecompanion)",
            Some("agy"),
        ),
        (
            "codex",
            "OpenAI Codex",
            "Desktop App & Codex CLI",
            "Session JSONL watcher + optional integration (auto-launch & /pokecompanion)",
            Some("codex"),
        ),
        (
            "chatgpt_desktop",
            "ChatGPT Desktop",
            "macOS & Windows Desktop App",
            "Focused local app activity (+ optional presence fallback)",
            None,
        ),
        (
            "claude_code",
            "Claude Code",
            "CLI & IDE Extension",
            "Project JSONL watcher + optional integration (auto-launch & /pokecompanion)",
            Some("claude"),
        ),
        (
            "claude_desktop",
            "Claude Desktop",
            "macOS & Windows Desktop App",
            "Focused local app activity (+ optional presence fallback)",
            None,
        ),
        (
            "gemini",
            "Gemini CLI",
            "Terminal AI Assistant",
            "Chat JSON watcher + optional integration (auto-launch & /pokecompanion)",
            Some("gemini"),
        ),
    ];

    specs
        .iter()
        .map(|&(id, name, subtitle, signal_desc, hook_provider)| {
            let paths = current_connector_paths(id);
            let detected = paths.iter().any(|p| p.exists()) || is_desktop_app_installed(id);
            let (hook_installed, skill_installed) = hook_provider
                .map(|p| {
                    let st = integration_status(p);
                    (st.hook_installed, st.skill_installed)
                })
                .unwrap_or((false, false));
            ConnectorStatus {
                id,
                name,
                subtitle,
                signal_desc,
                detected,
                enabled: is_connector_enabled(cfg, id),
                hook_provider,
                hook_installed,
                skill_installed,
            }
        })
        .collect()
}

fn is_desktop_app_installed(id: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        match id {
            "claude_desktop" => Path::new("/Applications/Claude.app").exists(),
            "chatgpt_desktop" => Path::new("/Applications/ChatGPT.app").exists(),
            "codex" => Path::new("/Applications/Codex.app").exists(),
            "antigravity" => Path::new("/Applications/Antigravity.app").exists(),
            _ => false,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = id;
        false
    }
}

/// Maps a foreground app display name or macOS bundle ID to one of our connector IDs.
pub fn classify_foreground_app(raw: &str) -> Option<&'static str> {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("com.anthropic.claudefordesktop") || lower == "claude" || lower.contains("claude desktop") {
        return Some("claude_desktop");
    }
    if lower.contains("com.openai.chat") || lower.contains("chatgpt") {
        return Some("chatgpt_desktop");
    }
    if lower.contains("com.openai.codex") || lower == "codex" || lower.contains("codex app") {
        return Some("codex");
    }
    if lower.contains("antigravity") {
        return Some("antigravity");
    }
    None
}

/// Maps a foreground process executable path (Windows `\` or POSIX `/`) to a desktop AI connector
/// ID by matching the exact executable stem (case-insensitively stripping `.exe`).
/// Rejects browsers (`chrome`, `msedge`, `firefox`, `brave`, `arc`) and editors (`code`, `cursor`)
/// regardless of window or tab titles.
pub fn classify_foreground_exe_path(exe_path: &str) -> Option<&'static str> {
    let trimmed = exe_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let file_name = trimmed.rsplit(['\\', '/']).next()?;
    if file_name.is_empty() {
        return None;
    }
    let lower = file_name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    match stem {
        "claude" => Some("claude_desktop"),
        "chatgpt" => Some("chatgpt_desktop"),
        "codex" => Some("codex"),
        "antigravity" => Some("antigravity"),
        _ => None,
    }
}

#[cfg(all(target_os = "macos", feature = "desktop"))]
fn detect_macos_foreground_nsworkspace() -> Option<&'static str> {
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::NSWorkspace;

    autoreleasepool(|_| {
        let ws = NSWorkspace::sharedWorkspace();
        let app = ws.frontmostApplication()?;
        if let Some(bundle_id) = app.bundleIdentifier()
            && let Some(id) = classify_foreground_app(&bundle_id.to_string())
        {
            return Some(id);
        }
        if let Some(name) = app.localizedName()
            && let Some(id) = classify_foreground_app(&name.to_string())
        {
            return Some(id);
        }
        None
    })
}

/// Caches the last observed macOS ASN (in CLI-only fallback builds) so unchanged foreground apps
/// avoid invoking a second `lsappinfo info` subprocess on every poll.
/// On macOS desktop builds, `NSWorkspace` is queried in-process with zero child processes.
#[derive(Default)]
struct ForegroundAppCache {
    #[cfg(all(target_os = "macos", not(feature = "desktop")))]
    last_asn: Option<String>,
    #[cfg(all(target_os = "macos", not(feature = "desktop")))]
    last_app: Option<&'static str>,
}

impl ForegroundAppCache {
    fn detect(&mut self, child_processes: &mut usize) -> Option<&'static str> {
        #[cfg(all(target_os = "macos", feature = "desktop"))]
        {
            let _ = child_processes;
            detect_macos_foreground_nsworkspace()
        }
        #[cfg(all(target_os = "macos", not(feature = "desktop")))]
        {
            use std::process::{Command, Stdio};
            *child_processes += 1;
            let front_out = Command::new("/usr/bin/lsappinfo")
                .arg("front")
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()?;
            if !front_out.status.success() {
                return None;
            }
            let asn = String::from_utf8_lossy(&front_out.stdout).trim().to_string();
            if asn.is_empty() {
                return None;
            }
            if self.last_asn.as_deref() == Some(asn.as_str()) {
                return self.last_app;
            }
            *child_processes += 1;
            let info_out = Command::new("/usr/bin/lsappinfo")
                .args(["info", "-only", "bundleid", "-only", "name", &asn])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()?;
            if !info_out.status.success() {
                return None;
            }
            let info = String::from_utf8_lossy(&info_out.stdout);
            let mut matched = None;
            for line in info.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix('"')
                    && let Some((quoted, _)) = rest.split_once('"')
                    && let Some(id) = classify_foreground_app(quoted)
                {
                    matched = Some(id);
                    break;
                }
                if let Some((_, rhs)) = trimmed.split_once('=') {
                    let cleaned = rhs.trim().trim_matches('"');
                    if let Some(id) = classify_foreground_app(cleaned) {
                        matched = Some(id);
                        break;
                    }
                }
            }
            self.last_asn = Some(asn);
            self.last_app = matched;
            matched
        }
        #[cfg(target_os = "windows")]
        {
            let _ = child_processes;
            detect_foreground_ai_app()
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = child_processes;
            None
        }
    }
}

/// Detects the current foreground AI desktop app without requesting Accessibility,
/// Automation, or Screen Recording permissions (read-only OS metadata only).
#[cfg(all(target_os = "macos", feature = "desktop"))]
pub fn detect_foreground_ai_app() -> Option<&'static str> {
    detect_macos_foreground_nsworkspace()
}

#[cfg(all(target_os = "macos", not(feature = "desktop")))]
pub fn detect_foreground_ai_app() -> Option<&'static str> {
    let mut cache = ForegroundAppCache::default();
    let mut procs = 0usize;
    cache.detect(&mut procs)
}

#[cfg(target_os = "windows")]
pub fn detect_foreground_ai_app() -> Option<&'static str> {
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> isize;
        fn GetWindowThreadProcessId(hwnd: isize, lpdw_process_id: *mut u32) -> u32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            dw_process_id: u32,
        ) -> isize;
        fn QueryFullProcessImageNameW(
            h_process: isize,
            dw_flags: u32,
            lp_exe_name: *mut u16,
            lpdw_size: *mut u32,
        ) -> i32;
        fn CloseHandle(h_object: isize) -> i32;
    }

    struct ProcessHandle(isize);
    impl Drop for ProcessHandle {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd == 0 {
            return None;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return None;
        }
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle == 0 {
            return None;
        }
        let _guard = ProcessHandle(handle);

        let mut buf = vec![0u16; 2048];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
        if ok == 0 || len == 0 || (len as usize) > buf.len() {
            return None;
        }
        let exe_path = String::from_utf16_lossy(&buf[..len as usize]);
        classify_foreground_exe_path(&exe_path)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn detect_foreground_ai_app() -> Option<&'static str> {
    None
}

pub const FOREGROUND_POLL_INTERVAL: Duration = Duration::from_secs(6);
pub const STATUS_RECONCILE_INTERVAL: Duration = Duration::from_secs(30);
pub const MAX_FOREGROUND_TICK_SECS: u64 = 10;
/// Grace window after an encrypted desktop app leaves the foreground during which a filtered
/// local conversation write burst can still award EXP (e.g. switching windows right after Enter).
pub const DESKTOP_FOCUS_GRACE: Duration = Duration::from_secs(60);

/// Privacy-safe aggregate counters for connector daemon steady-state verification.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ConnectorDaemonMetrics {
    pub dir_visits: usize,
    pub file_stats: usize,
    pub file_reads: usize,
    pub reconcile_walks: usize,
    pub hook_reads: usize,
    pub child_processes: usize,
}

struct DesktopBurstState {
    tracker: DesktopActivityTracker,
    last_award: Option<Instant>,
    last_focused_at: Option<Instant>,
    foreground_secs: u64,
}

/// Deterministic, testable state machine for the unified background connector daemon.
pub struct ConnectorDaemonState {
    transcript_tracks: HashMap<&'static str, ProviderLogTracker>,
    desktop_tracks: HashMap<&'static str, DesktopBurstState>,
    cooldown: SessionCooldownFilter,
    fg_cache: ForegroundAppCache,
    last_fg_poll: Option<Instant>,
    last_active_app: Option<&'static str>,
    last_status_refresh: Option<Instant>,
    last_cfg: Option<ConnectionsConfig>,
    custom_ticket_pattern: Option<String>,
    pub hook_reads: usize,
    pub child_processes: usize,
    #[cfg(test)]
    test_fg_override: Option<Option<&'static str>>,
}

impl ConnectorDaemonState {
    pub fn new_with_roots(
        transcript_roots: HashMap<&'static str, Vec<PathBuf>>,
        desktop_roots: HashMap<&'static str, Vec<PathBuf>>,
        now: Instant,
    ) -> Self {
        let transcript_tracks = transcript_roots
            .into_iter()
            .map(|(id, roots)| {
                let adapter_key = adapter_provider_key(id);
                (id, ProviderLogTracker::new(id, adapter_key, roots, now))
            })
            .collect();
        let desktop_tracks = desktop_roots
            .into_iter()
            .map(|(id, roots)| {
                (
                    id,
                    DesktopBurstState {
                        tracker: DesktopActivityTracker::new(roots, now),
                        last_award: None,
                        last_focused_at: None,
                        foreground_secs: 0,
                    },
                )
            })
            .collect();

        Self {
            transcript_tracks,
            desktop_tracks,
            cooldown: SessionCooldownFilter::new(Duration::from_secs(15), Duration::from_secs(20)),
            fg_cache: ForegroundAppCache::default(),
            last_fg_poll: None,
            last_active_app: None,
            last_status_refresh: None,
            last_cfg: None,
            custom_ticket_pattern: None,
            hook_reads: 0,
            child_processes: 0,
            #[cfg(test)]
            test_fg_override: None,
        }
    }

    pub fn set_custom_ticket_pattern(&mut self, pattern: Option<String>) {
        self.custom_ticket_pattern = pattern
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }

    pub fn new_default(now: Instant) -> Self {
        let transcript_roots = ["antigravity", "codex", "claude_code", "gemini"]
            .into_iter()
            .map(|id| (id, current_connector_paths(id)))
            .collect();
        let desktop_roots = ["claude_desktop", "chatgpt_desktop"]
            .into_iter()
            .map(|id| (id, current_connector_paths(id)))
            .collect();
        Self::new_with_roots(transcript_roots, desktop_roots, now)
    }

    /// Aggregates privacy-safe counters across all trackers without exposing paths or contents.
    pub fn metrics(&self) -> ConnectorDaemonMetrics {
        let mut agg = LogTailMetrics::default();
        for tr in self.transcript_tracks.values() {
            agg.dir_visits += tr.metrics.dir_visits;
            agg.file_stats += tr.metrics.file_stats;
            agg.file_reads += tr.metrics.file_reads;
            agg.reconcile_walks += tr.metrics.reconcile_walks;
        }
        for dt in self.desktop_tracks.values() {
            agg.dir_visits += dt.tracker.metrics.dir_visits;
            agg.file_stats += dt.tracker.metrics.file_stats;
            agg.file_reads += dt.tracker.metrics.file_reads;
            agg.reconcile_walks += dt.tracker.metrics.reconcile_walks;
        }
        ConnectorDaemonMetrics {
            dir_visits: agg.dir_visits,
            file_stats: agg.file_stats,
            file_reads: agg.file_reads,
            reconcile_walks: agg.reconcile_walks,
            hook_reads: self.hook_reads,
            child_processes: self.child_processes,
        }
    }

    /// Executes one poll cycle at `now`, returning all emitted `ConnectorUpdate`s.
    /// When `refresh_statuses` is true (or config changed / 30s reconciliation due), refreshes
    /// `ConnectorStatus` off the UI thread.
    pub fn poll_tick(
        &mut self,
        now: Instant,
        cfg: &ConnectionsConfig,
        force_status_refresh: bool,
        elapsed_secs: u64,
    ) -> Vec<ConnectorUpdate> {
        let mut updates = Vec::new();

        // 0. Off-UI-thread connector status cache refresh (never on per-frame redraws!)
        let cfg_changed = self.last_cfg.as_ref().is_none_or(|prev| prev != cfg);
        let status_due = force_status_refresh
            || cfg_changed
            || self
                .last_status_refresh
                .is_none_or(|t| now.duration_since(t) >= STATUS_RECONCILE_INTERVAL);
        if status_due {
            self.last_status_refresh = Some(now);
            self.last_cfg = Some(cfg.clone());
            // inspect_connectors reads hook config for 3 hook-capable providers (claude, codex, gemini)
            self.hook_reads += 3;
            updates.push(ConnectorUpdate::Statuses(inspect_connectors(cfg)));
        }

        // 1. Exact local transcript / session log watchers (skip all disk access for disabled providers!)
        for (&id, tr) in &mut self.transcript_tracks {
            let enabled = is_connector_enabled(cfg, id);
            tr.set_enabled(enabled);
            if !enabled {
                continue;
            }
            let (events, task_updates) =
                tr.poll_with_tasks(now, self.custom_ticket_pattern.as_deref());
            for seeded in tr.take_seeded_tasks() {
                updates.push(ConnectorUpdate::SeedTaskActivity(seeded.update, seeded.age));
            }
            for upd in task_updates {
                updates.push(ConnectorUpdate::TaskActivity(upd));
            }
            for ev in events {
                if self.cooldown.allow(&ev, now) {
                    updates.push(ConnectorUpdate::Signal(ev));
                } else if let Some(upd) = ev.task_update {
                    // Forward mid-task tool step updates even when EXP cooldown suppresses a duplicate burst.
                    updates.push(ConnectorUpdate::TaskActivity(upd));
                }
            }
        }

        // 2. Foreground AI app live presence (gated strictly to desktop-app connectors, never CLI-only).
        //    Always poll when Claude Desktop / ChatGPT Desktop is enabled so file bursts require
        //    foreground (or recent-foreground) focus, and on zero-subprocess desktop builds whenever
        //    any desktop app connector is enabled so the Hub "Active Now" badge stays live.
        let any_fg_desktop_enabled = has_desktop_foreground_connector_enabled(cfg);
        let any_encrypted_desktop_enabled = cfg.claude_desktop || cfg.chatgpt_desktop;
        let should_poll_fg = any_encrypted_desktop_enabled
            || (cfg.desktop_presence_fallback && any_fg_desktop_enabled)
            || (cfg!(any(
                all(target_os = "macos", feature = "desktop"),
                target_os = "windows"
            )) && any_fg_desktop_enabled);

        let fg_app = if should_poll_fg {
            if self
                .last_fg_poll
                .is_none_or(|prev| now.duration_since(prev) >= FOREGROUND_POLL_INTERVAL)
            {
                self.last_fg_poll = Some(now);
                #[cfg(test)]
                let raw_detected = match self.test_fg_override {
                    Some(overridden) => overridden,
                    None => self.fg_cache.detect(&mut self.child_processes),
                };
                #[cfg(not(test))]
                let raw_detected = self.fg_cache.detect(&mut self.child_processes);
                let detected = raw_detected.filter(|id| is_connector_enabled(cfg, id));
                if detected != self.last_active_app {
                    self.last_active_app = detected;
                    updates.push(ConnectorUpdate::ActiveApp(detected));
                }
            }
            self.last_active_app
        } else {
            if self.last_active_app.is_some() {
                self.last_active_app = None;
                updates.push(ConnectorUpdate::ActiveApp(None));
            }
            None
        };

        // 3. Encrypted desktop app activity (bounded dir-mtime + Electron noise filter + focus gate)
        let clamped_elapsed = elapsed_secs.min(MAX_FOREGROUND_TICK_SECS);
        for (&id, st) in &mut self.desktop_tracks {
            let enabled = is_connector_enabled(cfg, id);
            st.tracker.set_enabled(enabled);
            if !enabled {
                st.foreground_secs = 0;
                st.last_focused_at = None;
                continue;
            }
            let file_burst = st.tracker.poll_burst(now);

            let is_front = fg_app == Some(id);
            if is_front {
                st.last_focused_at = Some(now);
                st.foreground_secs = st.foreground_secs.saturating_add(clamped_elapsed);
            } else {
                st.foreground_secs = 0;
            }

            let recently_focused = is_front
                || st
                    .last_focused_at
                    .is_some_and(|t| now.saturating_duration_since(t) <= DESKTOP_FOCUS_GRACE);

            let emit_from_file = file_burst
                && recently_focused
                && st
                    .last_award
                    .is_none_or(|prev| now.duration_since(prev) >= Duration::from_secs(45));
            let emit_from_presence = cfg.desktop_presence_fallback
                && is_front
                && st.foreground_secs >= 90
                && st
                    .last_award
                    .is_none_or(|prev| now.duration_since(prev) >= Duration::from_secs(85));

            if emit_from_file || emit_from_presence {
                st.last_award = Some(now);
                st.foreground_secs = 0;
                let summary = if emit_from_file {
                    format!("{} conversation activity", app_display_name(id))
                } else {
                    format!("{} active session", app_display_name(id))
                };
                updates.push(ConnectorUpdate::Signal(SignalEvent {
                    provider: id.to_string(),
                    kind: TaskSignalKind::AiTurn,
                    summary,
                    source: SignalSource::Desktop,
                    event_key: None,
                    session_key: None,
                    // Never attach a blank TaskUpdate that would overwrite a real transcript task.
                    task_update: None,
                }));
            }
        }

        updates
    }
}

#[derive(Default)]
struct WakeState {
    stopped: bool,
    refresh_requested: bool,
}

/// Condition-variable wakeup primitive for the background connector daemon so refresh requests
/// and shutdown wake the daemon instantaneously with zero 250 ms polling loops.
pub struct ConnectorWake {
    state: Mutex<WakeState>,
    cv: Condvar,
}

impl ConnectorWake {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(WakeState::default()),
            cv: Condvar::new(),
        })
    }

    pub fn request_refresh(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.refresh_requested = true;
        self.cv.notify_all();
    }

    pub fn stop(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.stopped = true;
        self.cv.notify_all();
    }

    pub fn is_stopped(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).stopped
    }

    pub fn take_refresh(&self) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut guard.refresh_requested)
    }

    /// Waits up to `timeout` until either `stop()` or `request_refresh()` is signalled.
    /// Returns `(stopped, explicit_refresh)`.
    fn wait_for_tick(&self, timeout: Duration) -> (bool, bool) {
        let deadline = Instant::now() + timeout;
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if guard.stopped {
                return (true, false);
            }
            if guard.refresh_requested {
                guard.refresh_requested = false;
                return (false, true);
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return (false, false);
            };
            if remaining.is_zero() {
                return (false, false);
            }
            let (next_guard, wait_res) = self
                .cv
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
            if wait_res.timed_out() {
                if guard.stopped {
                    return (true, false);
                }
                let refresh = std::mem::take(&mut guard.refresh_requested);
                return (false, refresh);
            }
        }
    }
}

/// Tracks elapsed whole seconds between daemon ticks without `.max(1)` inflation on rapid explicit
/// refreshes and clamps laptop sleep/wake gaps to `MAX_FOREGROUND_TICK_SECS` (10 s).
#[derive(Debug, Clone)]
struct ForegroundElapsedClock {
    last_tick: Instant,
    subsec_accum: Duration,
}

impl ForegroundElapsedClock {
    fn new(now: Instant) -> Self {
        Self {
            last_tick: now,
            subsec_accum: Duration::ZERO,
        }
    }

    fn advance(&mut self, now: Instant) -> u64 {
        let delta = now.saturating_duration_since(self.last_tick);
        self.last_tick = now;

        if delta > Duration::from_secs(MAX_FOREGROUND_TICK_SECS) {
            self.subsec_accum = Duration::ZERO;
            return MAX_FOREGROUND_TICK_SECS;
        }

        let total = self.subsec_accum.saturating_add(delta);
        let secs = total.as_secs();
        if secs > MAX_FOREGROUND_TICK_SECS {
            self.subsec_accum = Duration::ZERO;
            MAX_FOREGROUND_TICK_SECS
        } else {
            self.subsec_accum = Duration::from_nanos(u64::from(total.subsec_nanos()));
            secs
        }
    }
}

enum DaemonWaiter {
    Legacy {
        stop: Arc<AtomicBool>,
        refresh_statuses: Arc<AtomicBool>,
    },
    Wake(Arc<ConnectorWake>),
}

impl DaemonWaiter {
    fn is_stopped(&self) -> bool {
        match self {
            Self::Legacy { stop, .. } => stop.load(Ordering::Relaxed),
            Self::Wake(wake) => wake.is_stopped(),
        }
    }

    fn wait_for_tick(&self, poll_interval: Duration) -> (bool, bool) {
        match self {
            Self::Wake(wake) => wake.wait_for_tick(poll_interval),
            Self::Legacy {
                stop,
                refresh_statuses,
            } => {
                let deadline = Instant::now() + poll_interval;
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return (true, false);
                    }
                    if refresh_statuses.swap(false, Ordering::AcqRel) {
                        return (false, true);
                    }
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                        return (false, false);
                    };
                    if remaining.is_zero() {
                        return (false, false);
                    }
                    thread::sleep(remaining.min(Duration::from_millis(250)));
                }
            }
        }
    }
}

fn spawn_connector_daemon_inner(
    config: Arc<RwLock<ConnectionsConfig>>,
    ticket_pattern: Option<Arc<RwLock<Option<String>>>>,
    waiter: DaemonWaiter,
    wakeup: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Receiver<ConnectorUpdate> {
    let (tx, rx) = mpsc::channel();

    thread::spawn(move || {
        if waiter.is_stopped() {
            return;
        }
        let start = Instant::now();
        let mut daemon = ConnectorDaemonState::new_default(start);
        if let Some(ref tp) = ticket_pattern
            && let Ok(g) = tp.read()
        {
            daemon.set_custom_ticket_pattern(g.clone());
        }
        // Initial seed + off-UI-thread status inspection ONLY for currently enabled providers
        let init_cfg = config.read().map(|g| g.clone()).unwrap_or_default();
        let init_updates = daemon.poll_tick(Instant::now(), &init_cfg, true, 0);
        let init_any = !init_updates.is_empty();
        for upd in init_updates {
            if tx.send(upd).is_err() {
                return;
            }
        }
        if init_any && let Some(ref wake) = wakeup {
            wake();
        }

        let mut fg_clock = ForegroundElapsedClock::new(Instant::now());
        while !waiter.is_stopped() {
            let (stopped, explicit_refresh) = waiter.wait_for_tick(Duration::from_secs(2));
            if stopped {
                return;
            }

            let now = Instant::now();
            let elapsed_secs = fg_clock.advance(now);
            let cfg_snap = config.read().map(|g| g.clone()).unwrap_or_default();
            if let Some(ref tp) = ticket_pattern
                && let Ok(g) = tp.read()
            {
                daemon.set_custom_ticket_pattern(g.clone());
            }

            let updates = daemon.poll_tick(now, &cfg_snap, explicit_refresh, elapsed_secs);
            let any = !updates.is_empty();
            for upd in updates {
                if tx.send(upd).is_err() {
                    return;
                }
            }
            if any && let Some(ref wake) = wakeup {
                wake();
            }
        }
    });

    rx
}

/// Spawns the unified cross-platform background daemon that monitors all enabled desktop & CLI
/// AI apps (Antigravity, Codex, ChatGPT Desktop, Claude Code, Claude Desktop, Gemini CLI)
/// and publishes cached `ConnectorStatus` snapshots off the UI thread.
pub fn spawn_connector_daemon(
    config: Arc<RwLock<ConnectionsConfig>>,
    stop: Arc<AtomicBool>,
    refresh_statuses: Arc<AtomicBool>,
) -> Receiver<ConnectorUpdate> {
    spawn_connector_daemon_with_wakeup(config, stop, refresh_statuses, None)
}

/// Same as `spawn_connector_daemon`, invoking `wakeup` immediately whenever any update is pushed.
pub fn spawn_connector_daemon_with_wakeup(
    config: Arc<RwLock<ConnectionsConfig>>,
    stop: Arc<AtomicBool>,
    refresh_statuses: Arc<AtomicBool>,
    wakeup: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Receiver<ConnectorUpdate> {
    spawn_connector_daemon_with_options(config, None, stop, refresh_statuses, wakeup)
}

/// Full daemon spawner that also shares live `custom_ticket_pattern` updates from Settings.
pub fn spawn_connector_daemon_with_options(
    config: Arc<RwLock<ConnectionsConfig>>,
    ticket_pattern: Option<Arc<RwLock<Option<String>>>>,
    stop: Arc<AtomicBool>,
    refresh_statuses: Arc<AtomicBool>,
    wakeup: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Receiver<ConnectorUpdate> {
    spawn_connector_daemon_inner(
        config,
        ticket_pattern,
        DaemonWaiter::Legacy {
            stop,
            refresh_statuses,
        },
        wakeup,
    )
}

/// Spawns the background connector daemon backed by a `Condvar` `ConnectorWake` for instant
/// refresh/shutdown wakeups with zero 250 ms polling overhead.
pub fn spawn_connector_daemon_with_wake(
    config: Arc<RwLock<ConnectionsConfig>>,
    ticket_pattern: Option<Arc<RwLock<Option<String>>>>,
    wake: Arc<ConnectorWake>,
    wakeup: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Receiver<ConnectorUpdate> {
    spawn_connector_daemon_inner(config, ticket_pattern, DaemonWaiter::Wake(wake), wakeup)
}

fn adapter_provider_key(id: &str) -> &'static str {
    match id {
        "antigravity" => "agy",
        "claude_code" => "claude",
        "codex" => "codex",
        "gemini" => "gemini",
        _ => "generic",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn c7_connector_daemon_uses_option_instant_and_awards_immediately_without_underflow() {
        let tmp = TempDir::new().unwrap();
        let desktop_dir = tmp.path().join("claude_desktop_logs");
        fs::create_dir_all(&desktop_dir).unwrap();

        let mut desktop_roots = HashMap::new();
        desktop_roots.insert("claude_desktop", vec![desktop_dir.clone()]);

        let t0 = Instant::now();
        let mut daemon = ConnectorDaemonState::new_with_roots(HashMap::new(), desktop_roots, t0);

        // C7: Neither last_fg_poll nor DesktopBurstState::last_award subtracts from `t0`.
        assert!(daemon.last_fg_poll.is_none());
        assert!(daemon.desktop_tracks["claude_desktop"].last_award.is_none());

        let cfg = ConnectionsConfig {
            antigravity: false,
            codex: false,
            chatgpt_desktop: false,
            claude_code: false,
            claude_desktop: true,
            gemini: false,
            desktop_presence_fallback: false,
            auto_launch_on_ai_session: false,
        };

        // Seed tick at t0 (not focused yet)
        daemon.test_fg_override = Some(None);
        let _ = daemon.poll_tick(t0, &cfg, false, 0);

        // Background write while Claude Desktop is NOT focused MUST NOT award phantom EXP!
        std::thread::sleep(Duration::from_millis(20));
        fs::write(desktop_dir.join("chat_bg.dat"), "background sync\n").unwrap();
        let u_bg = daemon.poll_tick(t0 + Duration::from_secs(1), &cfg, false, 1);
        assert!(
            !u_bg
                .iter()
                .any(|u| matches!(u, ConnectorUpdate::Signal(_))),
            "unfocused desktop file write must never emit phantom EXP"
        );

        // Focus Claude Desktop, then write noisy Electron files (main.log, Cookies, Cache, mcp) -> MUST be ignored!
        daemon.test_fg_override = Some(Some("claude_desktop"));
        let _ = daemon.poll_tick(t0 + Duration::from_secs(7), &cfg, false, 6);
        std::thread::sleep(Duration::from_millis(20));
        fs::write(desktop_dir.join("main.log"), "window focus\n").unwrap();
        fs::write(desktop_dir.join("Cookies"), "cookie\n").unwrap();
        fs::write(desktop_dir.join("mcp-server-fs.log"), "keepalive\n").unwrap();
        fs::create_dir_all(desktop_dir.join("Cache")).unwrap();
        fs::write(desktop_dir.join("Cache").join("data_0"), "cache\n").unwrap();
        let u_noise = daemon.poll_tick(t0 + Duration::from_secs(9), &cfg, false, 2);
        assert!(
            !u_noise
                .iter()
                .any(|u| matches!(u, ConnectorUpdate::Signal(_))),
            "noisy Electron cache/cookie/main.log/mcp writes must not award EXP"
        );

        // Trigger a real focused desktop file burst right after (t1).
        // Because `last_award` is `None`, the very first burst is eligible immediately and carries `task_update: None`!
        std::thread::sleep(Duration::from_millis(20));
        fs::write(desktop_dir.join("conversation_1.dat"), "turn 1\n").unwrap();
        let t1 = t0 + Duration::from_secs(11);
        let u1 = daemon.poll_tick(t1, &cfg, false, 2);
        assert!(
            u1.iter().any(|u| matches!(
                u,
                ConnectorUpdate::Signal(ev)
                    if ev.provider == "claude_desktop"
                        && ev.kind == TaskSignalKind::AiTurn
                        && ev.task_update.is_none()
            )),
            "first focused desktop burst must emit immediately with task_update: None when last_award is None"
        );
        assert_eq!(daemon.desktop_tracks["claude_desktop"].last_award, Some(t1));

        // Second burst inside 45s cooldown must be suppressed.
        std::thread::sleep(Duration::from_millis(20));
        fs::write(desktop_dir.join("conversation_2.dat"), "turn 2\n").unwrap();
        let t2 = t1 + Duration::from_secs(20);
        let u2 = daemon.poll_tick(t2, &cfg, false, 20);
        assert!(
            !u2.iter()
                .any(|u| matches!(u, ConnectorUpdate::Signal(_))),
            "desktop burst inside 45s cooldown must be suppressed"
        );

        // Third burst after 45s cooldown (within 60s focus grace after switching away!) must emit again.
        daemon.test_fg_override = Some(None);
        std::thread::sleep(Duration::from_millis(20));
        fs::write(desktop_dir.join("conversation_3.dat"), "turn 3\n").unwrap();
        let t3 = t1 + Duration::from_secs(46);
        let u3 = daemon.poll_tick(t3, &cfg, false, 26);
        assert!(
            u3.iter().any(|u| matches!(
                u,
                ConnectorUpdate::Signal(ev)
                    if ev.provider == "claude_desktop" && ev.kind == TaskSignalKind::AiTurn
            )),
            "desktop burst after 45s cooldown within 60s focus grace must emit"
        );
        assert_eq!(daemon.desktop_tracks["claude_desktop"].last_award, Some(t3));

        // Fourth burst after 60s focus grace has expired while unfocused MUST be suppressed!
        std::thread::sleep(Duration::from_millis(20));
        fs::write(desktop_dir.join("conversation_4.dat"), "turn 4\n").unwrap();
        let t4 = t3 + Duration::from_secs(70);
        let u4 = daemon.poll_tick(t4, &cfg, false, 10);
        assert!(
            !u4.iter()
                .any(|u| matches!(u, ConnectorUpdate::Signal(_))),
            "desktop burst after 60s focus grace expires must be suppressed"
        );
    }

    #[test]
    fn h25_classify_foreground_exe_path_matches_exact_stems_and_rejects_browsers_and_editors() {
        // Windows backslash paths (mixed case, MSIX WindowsApps, bare filenames)
        assert_eq!(
            classify_foreground_exe_path(r"C:\Users\Ash\AppData\Local\AnthropicClaude\Claude.exe"),
            Some("claude_desktop")
        );
        assert_eq!(
            classify_foreground_exe_path(
                r"\\?\C:\Program Files\WindowsApps\OpenAI.ChatGPT_1.2.3\app\ChatGPT.EXE"
            ),
            Some("chatgpt_desktop")
        );
        assert_eq!(
            classify_foreground_exe_path(r"C:\Program Files\OpenAI\Codex\codex.exe"),
            Some("codex")
        );
        assert_eq!(
            classify_foreground_exe_path(r"D:\Apps\Antigravity\Antigravity.exe"),
            Some("antigravity")
        );
        assert_eq!(classify_foreground_exe_path("claude.exe"), Some("claude_desktop"));

        // POSIX slash paths without `.exe`
        assert_eq!(
            classify_foreground_exe_path("/Applications/Claude.app/Contents/MacOS/Claude"),
            Some("claude_desktop")
        );
        assert_eq!(
            classify_foreground_exe_path("/Applications/ChatGPT.app/Contents/MacOS/ChatGPT"),
            Some("chatgpt_desktop")
        );

        // Browsers, editors, terminals, and non-exact stems MUST be rejected!
        for rejected in [
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Mozilla Firefox\firefox.exe",
            r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe",
            r"C:\Users\Ash\AppData\Local\Arc\Arc.exe",
            r"C:\Users\Ash\AppData\Local\Programs\Microsoft VS Code\Code.exe",
            r"C:\Users\Ash\AppData\Local\Programs\cursor\Cursor.exe",
            r"C:\Program Files\ChatGPT\chatgpt-helper.exe",
            r"C:\Program Files\Claude\claude-code.exe",
            r"C:\Program Files\Claude\",
            "",
            "   ",
        ] {
            assert_eq!(
                classify_foreground_exe_path(rejected),
                None,
                "must reject non-desktop-AI executable path: {rejected:?}"
            );
        }
    }

    #[test]
    fn m30_foreground_elapsed_clock_avoids_refresh_inflation_and_caps_sleep_gaps() {
        let t0 = Instant::now();
        let mut clock = ForegroundElapsedClock::new(t0);

        // 4 rapid explicit refreshes at 250 ms intervals across 1.0 s total must credit ONLY 1 s
        // (never 4 s via `.max(1)`!).
        let mut sum = 0u64;
        for step in 1..=4u64 {
            sum += clock.advance(t0 + Duration::from_millis(step * 250));
        }
        assert_eq!(sum, 1, "4 rapid 250ms refreshes over 1s must total 1s, not 4s");

        // 10 rapid refreshes at 50 ms intervals (0.5 s total) must credit 0 s!
        let t1 = t0 + Duration::from_secs(1);
        let mut sub_sum = 0u64;
        for step in 1..=10u64 {
            sub_sum += clock.advance(t1 + Duration::from_millis(step * 50));
        }
        assert_eq!(sub_sum, 0, "500ms of rapid refreshes must credit 0 whole seconds");

        // Advancing another 500 ms completes the accumulated 1.0 s.
        assert_eq!(clock.advance(t1 + Duration::from_millis(1000)), 1);

        // Normal 2 s daemon tick credits exactly 2 s.
        let t2 = t1 + Duration::from_secs(1);
        assert_eq!(clock.advance(t2 + Duration::from_secs(2)), 2);

        // Laptop sleep gap (3 hours) MUST clamp to MAX_FOREGROUND_TICK_SECS (10 s) so waking up
        // never crosses the 90 s presence threshold for fake XP.
        let t3 = t2 + Duration::from_secs(2);
        assert_eq!(
            clock.advance(t3 + Duration::from_secs(10_800)),
            MAX_FOREGROUND_TICK_SECS
        );

        // Defense-in-depth inside `ConnectorDaemonState::poll_tick`: even a direct caller passing
        // a huge `elapsed_secs` is clamped to `MAX_FOREGROUND_TICK_SECS`.
        let tmp = TempDir::new().unwrap();
        let desktop_dir = tmp.path().join("claude_logs");
        fs::create_dir_all(&desktop_dir).unwrap();
        let mut desktop_roots = HashMap::new();
        desktop_roots.insert("claude_desktop", vec![desktop_dir]);
        let mut daemon = ConnectorDaemonState::new_with_roots(HashMap::new(), desktop_roots, t0);
        // Simulate `claude_desktop` already detected as foreground app and poll with a 600 s sleep jump.
        daemon.last_active_app = Some("claude_desktop");
        daemon.last_fg_poll = Some(t0);
        let cfg = ConnectionsConfig {
            antigravity: false,
            codex: false,
            chatgpt_desktop: false,
            claude_code: false,
            claude_desktop: true,
            gemini: false,
            desktop_presence_fallback: true,
            auto_launch_on_ai_session: false,
        };
        // Within FOREGROUND_POLL_INTERVAL (t0 + 2s), poll_tick uses cached `last_active_app`
        // and adds clamped elapsed_secs (10s, NOT 600s -> no fake presence Signal!).
        let updates = daemon.poll_tick(t0 + Duration::from_secs(2), &cfg, false, 600);
        assert!(
            !updates
                .iter()
                .any(|u| matches!(u, ConnectorUpdate::Signal(_))),
            "sleep jump must not award fake desktop presence XP"
        );
        assert_eq!(
            daemon.desktop_tracks["claude_desktop"].foreground_secs,
            MAX_FOREGROUND_TICK_SECS
        );
    }

    #[test]
    fn p8_foreground_polling_skips_cli_only_connectors() {
        let tmp = TempDir::new().unwrap();
        let claude_root = tmp.path().join("claude_projects");
        let gemini_root = tmp.path().join("gemini_tmp");
        fs::create_dir_all(&claude_root).unwrap();
        fs::create_dir_all(&gemini_root).unwrap();

        let mut transcript_roots = HashMap::new();
        transcript_roots.insert("claude_code", vec![claude_root]);
        transcript_roots.insert("gemini", vec![gemini_root]);

        let t0 = Instant::now();
        let mut daemon = ConnectorDaemonState::new_with_roots(transcript_roots, HashMap::new(), t0);

        // Only CLI connectors enabled + desktop_presence_fallback = true:
        // Foreground OS app polling MUST NOT run!
        let cli_only_cfg = ConnectionsConfig {
            antigravity: false,
            codex: false,
            chatgpt_desktop: false,
            claude_code: true,
            claude_desktop: false,
            gemini: true,
            desktop_presence_fallback: true,
            auto_launch_on_ai_session: false,
        };

        for step in 0..=3u64 {
            let _ = daemon.poll_tick(t0 + Duration::from_secs(step * 10), &cli_only_cfg, false, 10);
        }
        assert!(
            daemon.last_fg_poll.is_none(),
            "foreground poll must never run when only CLI connectors are enabled"
        );
        assert_eq!(daemon.metrics().child_processes, 0);
    }

    #[test]
    fn p8_connector_wake_wakes_immediately_on_refresh_and_stop() {
        let wake = ConnectorWake::new();
        assert!(!wake.is_stopped());
        assert!(!wake.take_refresh());

        wake.request_refresh();
        assert!(wake.take_refresh());
        assert!(!wake.take_refresh());

        // Spawn a real daemon with all connectors disabled so poll_tick is pure in-memory + fast.
        let cfg = Arc::new(RwLock::new(ConnectionsConfig {
            antigravity: false,
            codex: false,
            chatgpt_desktop: false,
            claude_code: false,
            claude_desktop: false,
            gemini: false,
            desktop_presence_fallback: false,
            auto_launch_on_ai_session: false,
        }));
        let rx = spawn_connector_daemon_with_wake(cfg, None, wake.clone(), None);

        // Consume initial status snapshot emitted at startup.
        let first = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("initial status snapshot must arrive");
        assert!(matches!(first, ConnectorUpdate::Statuses(_)));

        // Request an explicit refresh while daemon is sleeping on its 2 s Condvar timeout;
        // it must wake and emit a fresh Statuses snapshot well under 500 ms!
        let before = Instant::now();
        wake.request_refresh();
        let refreshed = rx
            .recv_timeout(Duration::from_millis(800))
            .expect("ConnectorWake::request_refresh must wake daemon immediately");
        assert!(matches!(refreshed, ConnectorUpdate::Statuses(_)));
        assert!(
            before.elapsed() < Duration::from_millis(800),
            "refresh wakeup took unexpectedly long: {:?}",
            before.elapsed()
        );

        // Calling stop() must wake and terminate the daemon thread immediately (closing `rx`).
        let stop_start = Instant::now();
        wake.stop();
        assert!(wake.is_stopped());
        loop {
            match rx.recv_timeout(Duration::from_millis(800)) {
                Ok(_) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    panic!("daemon thread failed to exit promptly after ConnectorWake::stop()")
                }
            }
        }
        assert!(
            stop_start.elapsed() < Duration::from_millis(800),
            "stop wakeup took unexpectedly long: {:?}",
            stop_start.elapsed()
        );
    }

    #[cfg(all(target_os = "macos", feature = "desktop"))]
    #[test]
    fn p8_macos_desktop_foreground_detection_uses_nsworkspace_with_zero_subprocesses() {
        let mut cache = ForegroundAppCache::default();
        let mut child_processes = 0usize;
        let _ = cache.detect(&mut child_processes);
        assert_eq!(
            child_processes, 0,
            "macOS desktop NSWorkspace foreground detection must spawn 0 child processes"
        );
    }
}
