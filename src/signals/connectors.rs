use crate::config::ConnectionsConfig;
use crate::game::TaskSignalKind;
use crate::signals::SignalEvent;
use crate::signals::adapters::{classify_log_line, count_gemini_json_events};
use crate::signals::hooks::is_hook_installed;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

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
}

#[derive(Debug, Clone)]
pub enum ConnectorUpdate {
    Signal(SignalEvent),
    ActiveApp(Option<&'static str>),
}

pub const CONNECTOR_IDS: &[&str] = &[
    "antigravity",
    "codex",
    "chatgpt_desktop",
    "claude_code",
    "claude_desktop",
    "gemini",
];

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
            "Reads local transcript.jsonl streams",
            None,
        ),
        (
            "codex",
            "OpenAI Codex",
            "Desktop App & Codex CLI",
            "Reads local session JSONL + optional hook",
            Some("codex"),
        ),
        (
            "chatgpt_desktop",
            "ChatGPT Desktop",
            "macOS & Windows Desktop App",
            "Local app activity + foreground presence",
            None,
        ),
        (
            "claude_code",
            "Claude Code",
            "CLI & IDE Extension",
            "Reads local project JSONL + optional hook",
            Some("claude"),
        ),
        (
            "claude_desktop",
            "Claude Desktop",
            "macOS & Windows Desktop App",
            "Local log activity + foreground presence",
            None,
        ),
        (
            "gemini",
            "Gemini CLI",
            "Terminal AI Assistant",
            "Reads local chat JSON + optional hook",
            Some("gemini"),
        ),
    ];

    specs
        .iter()
        .map(|&(id, name, subtitle, signal_desc, hook_provider)| {
            let paths = current_connector_paths(id);
            let detected = paths.iter().any(|p| p.exists()) || is_desktop_app_installed(id);
            let hook_installed = hook_provider.map(is_hook_installed).unwrap_or(false);
            ConnectorStatus {
                id,
                name,
                subtitle,
                signal_desc,
                detected,
                enabled: is_connector_enabled(cfg, id),
                hook_provider,
                hook_installed,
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

/// Detects the current foreground AI desktop app without requesting Accessibility,
/// Automation, or Screen Recording permissions (read-only OS metadata only).
#[cfg(target_os = "macos")]
pub fn detect_foreground_ai_app() -> Option<&'static str> {
    use std::process::{Command, Stdio};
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
    for line in info.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('"')
            && let Some((quoted, _)) = rest.split_once('"')
            && let Some(id) = classify_foreground_app(quoted)
        {
            return Some(id);
        }
        if let Some((_, rhs)) = trimmed.split_once('=') {
            let cleaned = rhs.trim().trim_matches('"');
            if let Some(id) = classify_foreground_app(cleaned) {
                return Some(id);
            }
        }
    }
    None
}

#[cfg(target_os = "windows")]
pub fn detect_foreground_ai_app() -> Option<&'static str> {
    unsafe extern "system" {
        fn GetForegroundWindow() -> isize;
        fn GetWindowTextW(hwnd: isize, lp_string: *mut u16, n_max_count: i32) -> i32;
    }
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd == 0 {
            return None;
        }
        let mut buf = [0u16; 256];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if len <= 0 {
            return None;
        }
        let title = String::from_utf16_lossy(&buf[..len as usize]);
        classify_foreground_app(&title)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn detect_foreground_ai_app() -> Option<&'static str> {
    None
}

struct TranscriptTrack {
    path: Option<PathBuf>,
    offset: u64,
    last_json_mtime: Option<SystemTime>,
    last_json_counts: (usize, usize),
    last_turn: Instant,
    last_tool: Instant,
}

impl TranscriptTrack {
    fn new() -> Self {
        let old = Instant::now() - Duration::from_secs(120);
        Self {
            path: None,
            offset: 0,
            last_json_mtime: None,
            last_json_counts: (0, 0),
            last_turn: old,
            last_tool: old,
        }
    }
}

struct DesktopBurstTrack {
    last_mtime: Option<SystemTime>,
    last_award: Instant,
    foreground_secs: u64,
}

impl DesktopBurstTrack {
    fn new() -> Self {
        Self {
            last_mtime: None,
            last_award: Instant::now() - Duration::from_secs(120),
            foreground_secs: 0,
        }
    }
}

/// Spawns the unified cross-platform background daemon that monitors all enabled desktop & CLI
/// AI apps (Antigravity, Codex, ChatGPT Desktop, Claude Code, Claude Desktop, Gemini CLI).
pub fn spawn_connector_daemon(
    config: Arc<RwLock<ConnectionsConfig>>,
    stop: Arc<AtomicBool>,
) -> Receiver<ConnectorUpdate> {
    let (tx, rx) = mpsc::channel();

    thread::spawn(move || {
        let transcript_ids = ["antigravity", "codex", "claude_code", "gemini"];
        let desktop_ids = ["claude_desktop", "chatgpt_desktop"];

        let mut tracks: HashMap<&'static str, TranscriptTrack> = transcript_ids
            .iter()
            .map(|&id| (id, TranscriptTrack::new()))
            .collect();
        let mut bursts: HashMap<&'static str, DesktopBurstTrack> = desktop_ids
            .iter()
            .map(|&id| (id, DesktopBurstTrack::new()))
            .collect();

        // Seed all watchers at EOF / baseline mtime so historical sessions never replay on launch.
        for &id in &transcript_ids {
            let roots = current_connector_paths(id);
            if let Some(latest) = find_newest_file(&roots, id)
                && let Some(tr) = tracks.get_mut(id)
            {
                if is_whole_json(&latest) {
                    tr.last_json_mtime = fs::metadata(&latest).and_then(|m| m.modified()).ok();
                    tr.last_json_counts = count_gemini_json_events(&latest);
                } else {
                    tr.offset = fs::metadata(&latest).map(|m| m.len()).unwrap_or(0);
                }
                tr.path = Some(latest);
            }
        }
        for &id in &desktop_ids {
            let roots = current_connector_paths(id);
            if let Some(tr) = bursts.get_mut(id) {
                tr.last_mtime = newest_mtime_in_roots(&roots);
            }
        }

        let mut last_active_app: Option<&'static str> = None;

        while !stop.load(Ordering::Relaxed) {
            for _ in 0..4 {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(500));
            }

            let cfg_snap = config.read().map(|g| g.clone()).unwrap_or_default();

            // 1. Exact local transcript / session log watchers
            for &id in &transcript_ids {
                if !is_connector_enabled(&cfg_snap, id) {
                    continue;
                }
                let roots = current_connector_paths(id);
                let Some(tr) = tracks.get_mut(id) else {
                    continue;
                };
                if let Some(newest) = find_newest_file(&roots, id)
                    && tr.path.as_ref() != Some(&newest)
                {
                    let fresh = fs::metadata(&newest)
                        .and_then(|m| m.modified())
                        .map(|t| {
                            SystemTime::now().duration_since(t).unwrap_or_default()
                                < Duration::from_secs(12)
                        })
                        .unwrap_or(false);
                    if is_whole_json(&newest) {
                        tr.last_json_mtime = None;
                        tr.last_json_counts = if fresh {
                            (0, 0)
                        } else {
                            count_gemini_json_events(&newest)
                        };
                    } else {
                        tr.offset = if fresh {
                            0
                        } else {
                            fs::metadata(&newest).map(|m| m.len()).unwrap_or(0)
                        };
                    }
                    tr.path = Some(newest);
                }

                let Some(ref path) = tr.path else {
                    continue;
                };
                let adapter_key = adapter_provider_key(id);

                if is_whole_json(path) {
                    let mtime = fs::metadata(path).and_then(|m| m.modified()).ok();
                    if mtime.is_some() && mtime != tr.last_json_mtime {
                        tr.last_json_mtime = mtime;
                        let (turns, tools) = count_gemini_json_events(path);
                        let prev = tr.last_json_counts;
                        tr.last_json_counts = (turns, tools);

                        if turns > prev.0 && tr.last_turn.elapsed() >= Duration::from_secs(15) {
                            tr.last_turn = Instant::now();
                            if tx
                                .send(ConnectorUpdate::Signal(SignalEvent {
                                    provider: id.to_string(),
                                    kind: TaskSignalKind::AiTurn,
                                    summary: format!("{} turn completed", app_display_name(id)),
                                }))
                                .is_err()
                            {
                                return;
                            }
                        } else if tools > prev.1
                            && tr.last_tool.elapsed() >= Duration::from_secs(20)
                        {
                            tr.last_tool = Instant::now();
                            if tx
                                .send(ConnectorUpdate::Signal(SignalEvent {
                                    provider: id.to_string(),
                                    kind: TaskSignalKind::ToolBurst,
                                    summary: format!("{} tool execution", app_display_name(id)),
                                }))
                                .is_err()
                            {
                                return;
                            }
                        }
                    }
                    continue;
                }

                let Ok(meta) = fs::metadata(path) else {
                    continue;
                };
                if meta.len() < tr.offset {
                    tr.offset = 0;
                }
                if meta.len() == tr.offset {
                    continue;
                }
                let Ok(mut file) = File::open(path) else {
                    continue;
                };
                if file.seek(SeekFrom::Start(tr.offset)).is_err() {
                    continue;
                }
                let mut reader = BufReader::new(file);
                let mut line = String::new();
                let is_codex_history = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n == "history.jsonl");

                while let Ok(n) = reader.read_line(&mut line) {
                    if n == 0 {
                        break;
                    }
                    tr.offset += n as u64;
                    let classified = if is_codex_history && !line.trim().is_empty() {
                        Some((TaskSignalKind::AiTurn, "Codex prompt completed".to_string()))
                    } else {
                        classify_log_line(adapter_key, &line)
                    };
                    if let Some((kind, summary)) = classified {
                        let allowed = match kind {
                            TaskSignalKind::AiTurn => {
                                if tr.last_turn.elapsed() >= Duration::from_secs(15) {
                                    tr.last_turn = Instant::now();
                                    true
                                } else {
                                    false
                                }
                            }
                            TaskSignalKind::ToolBurst => {
                                if tr.last_tool.elapsed() >= Duration::from_secs(20) {
                                    tr.last_tool = Instant::now();
                                    true
                                } else {
                                    false
                                }
                            }
                            _ => true,
                        };
                        if allowed
                            && tx
                                .send(ConnectorUpdate::Signal(SignalEvent {
                                    provider: id.to_string(),
                                    kind,
                                    summary,
                                }))
                                .is_err()
                        {
                            return;
                        }
                    }
                    line.clear();
                }
            }

            // 2. Foreground AI app live presence + encrypted desktop app activity
            let fg_app = if cfg_snap.desktop_presence_fallback {
                detect_foreground_ai_app().filter(|id| is_connector_enabled(&cfg_snap, id))
            } else {
                None
            };
            if fg_app != last_active_app {
                last_active_app = fg_app;
                if tx.send(ConnectorUpdate::ActiveApp(fg_app)).is_err() {
                    return;
                }
            }

            for &id in &desktop_ids {
                if !is_connector_enabled(&cfg_snap, id) {
                    continue;
                }
                let Some(tr) = bursts.get_mut(id) else {
                    continue;
                };
                let roots = current_connector_paths(id);
                let cur_mtime = newest_mtime_in_roots(&roots);
                let file_burst = cur_mtime.is_some() && cur_mtime != tr.last_mtime;
                if file_burst {
                    tr.last_mtime = cur_mtime;
                }

                let is_front = fg_app == Some(id);
                if is_front {
                    tr.foreground_secs += 2;
                } else {
                    tr.foreground_secs = 0;
                }

                // Prefer real local file write bursts (45s cooldown); fall back to 90s active foreground session
                let emit_from_file =
                    file_burst && tr.last_award.elapsed() >= Duration::from_secs(45);
                let emit_from_presence = cfg_snap.desktop_presence_fallback
                    && is_front
                    && tr.foreground_secs >= 90
                    && tr.last_award.elapsed() >= Duration::from_secs(85);

                if emit_from_file || emit_from_presence {
                    tr.last_award = Instant::now();
                    tr.foreground_secs = 0;
                    let summary = if emit_from_file {
                        format!("{} conversation activity", app_display_name(id))
                    } else {
                        format!("{} active session", app_display_name(id))
                    };
                    if tx
                        .send(ConnectorUpdate::Signal(SignalEvent {
                            provider: id.to_string(),
                            kind: TaskSignalKind::AiTurn,
                            summary,
                        }))
                        .is_err()
                    {
                        return;
                    }
                }
            }
        }
    });

    rx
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

fn is_whole_json(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("json")
}

fn find_newest_file(roots: &[PathBuf], id: &str) -> Option<PathBuf> {
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for root in roots {
        if root.is_file() {
            if let Ok(mtime) = fs::metadata(root).and_then(|m| m.modified())
                && best.as_ref().map(|(bt, _)| mtime > *bt).unwrap_or(true)
            {
                best = Some((mtime, root.clone()));
            }
        } else if root.is_dir() {
            walk_recent(root, id, 0, &mut best);
        }
    }
    best.map(|(_, p)| p)
}

fn walk_recent(dir: &Path, id: &str, depth: usize, best: &mut Option<(SystemTime, PathBuf)>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            walk_recent(&path, id, depth + 1, best);
        } else if is_target_file(&path, id)
            && let Ok(mtime) = meta.modified()
            && best.as_ref().map(|(bt, _)| mtime > *bt).unwrap_or(true)
        {
            *best = Some((mtime, path));
        }
    }
}

fn is_target_file(path: &Path, id: &str) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    match id {
        "antigravity" => name == "transcript.jsonl",
        "codex" | "claude_code" => ext == "jsonl",
        "gemini" => ext == "json" || ext == "jsonl",
        _ => false,
    }
}

fn newest_mtime_in_roots(roots: &[PathBuf]) -> Option<SystemTime> {
    let mut best: Option<SystemTime> = None;
    for root in roots {
        if root.exists() {
            walk_newest_mtime(root, 0, &mut best);
        }
    }
    best
}

fn walk_newest_mtime(dir: &Path, depth: usize, best: &mut Option<SystemTime>) {
    if depth > 2 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            walk_newest_mtime(&entry.path(), depth + 1, best);
        } else if let Ok(mtime) = meta.modified()
            && best.map(|b| mtime > b).unwrap_or(true)
        {
            *best = Some(mtime);
        }
    }
}
