use crate::game::TaskSignalKind;
use crate::signals::SignalEvent;
use crate::signals::log_tail::{
    ProviderLogTracker, SessionCooldownFilter, parse_gemini_json_counts,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

/// Supported first-class AI CLI providers.
pub const KNOWN_PROVIDERS: &[(&str, &str)] = &[
    ("claude", "Claude Code CLI"),
    ("codex", "OpenAI Codex CLI"),
    ("agy", "Antigravity CLI"),
    ("gemini", "Gemini CLI"),
];

/// Spawns a non-destructive passive session log/transcript watcher for the active CLI provider
/// backed by the shared `ProviderLogTracker` state machine.
pub fn spawn_native_log_watcher(
    provider: String,
    tx: Sender<SignalEvent>,
    stop: Arc<AtomicBool>,
) {
    let Some(roots) = log_roots_for_provider(&provider) else {
        return;
    };
    let Some(adapter_key) = adapter_key_for_provider(&provider) else {
        return;
    };

    thread::spawn(move || {
        let mut tracker = ProviderLogTracker::new(provider, adapter_key, roots, Instant::now());
        tracker.set_enabled(true);
        // Initial seed at EOF / baseline counts so historical sessions don't replay.
        let _ = tracker.poll(Instant::now());
        let mut cooldown =
            SessionCooldownFilter::new(Duration::from_secs(12), Duration::from_secs(20));

        while !stop.load(Ordering::Relaxed) {
            for _ in 0..4 {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(500));
            }

            let now = Instant::now();
            for ev in tracker.poll(now) {
                if cooldown.allow(&ev, now) && tx.send(ev).is_err() {
                    return;
                }
            }
        }
    });
}

fn adapter_key_for_provider(provider: &str) -> Option<&'static str> {
    match provider {
        "claude" | "claude_code" => Some("claude"),
        "codex" => Some("codex"),
        "agy" | "antigravity" => Some("agy"),
        "gemini" => Some("gemini"),
        _ => None,
    }
}

/// Counts completed model turns and tool calls inside a rewritten Gemini CLI JSON chat log.
/// Returns `(0, 0)` if the file is missing or incomplete JSON.
pub fn count_gemini_json_events(path: &Path) -> (usize, usize) {
    let Ok(raw) = fs::read_to_string(path) else {
        return (0, 0);
    };
    count_gemini_json_str(&raw)
}

pub fn count_gemini_json_str(raw: &str) -> (usize, usize) {
    parse_gemini_json_counts(raw).unwrap_or((0, 0))
}

fn log_roots_for_provider(provider: &str) -> Option<Vec<PathBuf>> {
    let home = dirs::home_dir()?;
    let paths = match provider {
        "claude" => vec![home.join(".claude").join("projects")],
        "codex" => vec![home.join(".codex").join("sessions")],
        "agy" => vec![home.join(".gemini").join("antigravity").join("brain")],
        "gemini" => vec![home.join(".gemini").join("tmp")],
        _ => return None,
    };
    Some(paths)
}

pub fn classify_log_line(provider: &str, line: &str) -> Option<(TaskSignalKind, String)> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    match provider {
        "claude" => {
            if trimmed.contains("\"tool_use\"") {
                Some((TaskSignalKind::ToolBurst, "Claude tool execution".to_string()))
            } else if trimmed.contains("\"type\":\"assistant\"")
                && (trimmed.contains("\"end_turn\"") || trimmed.contains("\"stop_reason\""))
            {
                Some((TaskSignalKind::AiTurn, "Claude task completed".to_string()))
            } else {
                None
            }
        }
        "codex" => {
            if trimmed.contains("\"task_complete\"") || trimmed.contains("\"agent_message\"") {
                Some((TaskSignalKind::AiTurn, "Codex task completed".to_string()))
            } else if trimmed.contains("\"function_call\"") || trimmed.contains("\"exec_command\"")
            {
                Some((TaskSignalKind::ToolBurst, "Codex tool execution".to_string()))
            } else {
                None
            }
        }
        "agy" => {
            if trimmed.contains("\"tool_calls\"") || trimmed.contains("\"run_command\"") {
                Some((TaskSignalKind::ToolBurst, "Antigravity tool step".to_string()))
            } else if trimmed.contains("\"role\":\"model\"") || trimmed.contains("\"assistant\"") {
                Some((TaskSignalKind::AiTurn, "Antigravity turn completed".to_string()))
            } else {
                None
            }
        }
        "gemini" => {
            if trimmed.contains("\"functionCall\"") || trimmed.contains("\"toolCalls\"") {
                Some((TaskSignalKind::ToolBurst, "Gemini tool execution".to_string()))
            } else if trimmed.contains("\"model\"") || trimmed.contains("\"gemini\"") {
                Some((TaskSignalKind::AiTurn, "Gemini turn completed".to_string()))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Checks if a binary name exists on the user's PATH (resolving Windows `PATHEXT` extensions
/// consistently with `std::process::Command` when no extension is specified).
pub fn is_cli_available(bin: &str) -> bool {
    let path_var = std::env::var_os("PATH");
    let pathext_var = std::env::var_os("PATHEXT");
    is_cli_available_with_env(
        bin,
        path_var.as_deref(),
        pathext_var.as_deref(),
        cfg!(target_os = "windows"),
    )
}

/// Environment-parameterized implementation of `is_cli_available` so Windows `PATHEXT` resolution
/// is unit-testable on every platform.
pub fn is_cli_available_with_env(
    bin: &str,
    path_var: Option<&std::ffi::OsStr>,
    pathext_var: Option<&std::ffi::OsStr>,
    use_pathext: bool,
) -> bool {
    let trimmed = bin.trim();
    if trimmed.is_empty() {
        return false;
    }

    let pathext_list: Vec<String> = if use_pathext {
        let raw = pathext_var
            .and_then(|v| v.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(".COM;.EXE;.BAT;.CMD");
        raw.split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|ext| {
                if ext.starts_with('.') {
                    ext.to_string()
                } else {
                    format!(".{ext}")
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let candidate_exists = |base: &Path| -> bool {
        if base.is_file() {
            return true;
        }
        if !use_pathext || base.extension().is_some() {
            return false;
        }
        let Some(base_str) = base.to_str() else {
            return false;
        };
        pathext_list.iter().any(|ext| {
            Path::new(&format!("{base_str}{ext}")).is_file()
                || Path::new(&format!("{base_str}{}", ext.to_ascii_lowercase())).is_file()
                || Path::new(&format!("{base_str}{}", ext.to_ascii_uppercase())).is_file()
        })
    };

    let has_path_sep = trimmed.contains('/') || trimmed.contains('\\');
    let direct = Path::new(trimmed);
    if has_path_sep || direct.is_absolute() {
        return candidate_exists(direct);
    }
    if candidate_exists(direct) {
        return true;
    }

    let Some(path_var) = path_var else {
        return false;
    };
    std::env::split_paths(path_var).any(|dir| candidate_exists(&dir.join(trimmed)))
}
