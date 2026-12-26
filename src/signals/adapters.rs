use crate::game::TaskSignalKind;
use crate::signals::SignalEvent;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// Supported first-class AI CLI providers.
pub const KNOWN_PROVIDERS: &[(&str, &str)] = &[
    ("claude", "Claude Code CLI"),
    ("codex", "OpenAI Codex CLI"),
    ("agy", "Antigravity CLI"),
    ("gemini", "Gemini CLI"),
];

/// Spawns a non-destructive passive session log/transcript watcher for the active CLI provider.
/// Handles both append-only JSONL transcripts (`claude`, `codex`, `agy`) and in-place rewritten
/// JSON chat session files (`gemini`). Never modifies any global CLI config files!
pub fn spawn_native_log_watcher(
    provider: String,
    tx: Sender<SignalEvent>,
    stop: Arc<AtomicBool>,
) {
    let Some(roots) = log_roots_for_provider(&provider) else {
        return;
    };

    thread::spawn(move || {
        let mut tracked_path: Option<PathBuf> = None;
        let mut offset: u64 = 0;
        let mut last_json_mtime: Option<SystemTime> = None;
        let mut last_json_counts: (usize, usize) = (0, 0);
        let mut last_turn = Instant::now() - Duration::from_secs(60);
        let mut last_tool = Instant::now() - Duration::from_secs(60);

        // Initial seed: jump to EOF / baseline counts so historical sessions don't replay.
        if let Some(latest) = find_newest_log(&roots, &provider) {
            if is_whole_json_file(&latest) {
                last_json_mtime = fs::metadata(&latest).and_then(|m| m.modified()).ok();
                last_json_counts = count_gemini_json_events(&latest);
            } else {
                offset = fs::metadata(&latest).map(|m| m.len()).unwrap_or(0);
            }
            tracked_path = Some(latest);
        }

        while !stop.load(Ordering::Relaxed) {
            for _ in 0..4 {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(500));
            }

            if let Some(newest) = find_newest_log(&roots, &provider)
                && tracked_path.as_ref() != Some(&newest)
            {
                let fresh = fs::metadata(&newest)
                    .and_then(|m| m.modified())
                    .map(|t| {
                        SystemTime::now().duration_since(t).unwrap_or_default()
                            < Duration::from_secs(10)
                    })
                    .unwrap_or(false);
                if is_whole_json_file(&newest) {
                    last_json_mtime = None;
                    last_json_counts = if fresh {
                        (0, 0)
                    } else {
                        count_gemini_json_events(&newest)
                    };
                } else {
                    offset = if fresh {
                        0
                    } else {
                        fs::metadata(&newest).map(|m| m.len()).unwrap_or(0)
                    };
                }
                tracked_path = Some(newest);
            }

            let Some(ref path) = tracked_path else {
                continue;
            };

            // Whole-file JSON chat tracker (e.g. Gemini CLI `~/.gemini/tmp/**/chats/*.json`)
            if is_whole_json_file(path) {
                let mtime = fs::metadata(path).and_then(|m| m.modified()).ok();
                if mtime.is_some() && mtime != last_json_mtime {
                    last_json_mtime = mtime;
                    let (turns, tools) = count_gemini_json_events(path);
                    let prev = last_json_counts;
                    last_json_counts = (turns, tools);

                    if turns > prev.0 && last_turn.elapsed() >= Duration::from_secs(12) {
                        last_turn = Instant::now();
                        if tx
                            .send(SignalEvent {
                                provider: provider.clone(),
                                kind: TaskSignalKind::AiTurn,
                                summary: "Gemini task completed".to_string(),
                            })
                            .is_err()
                        {
                            return;
                        }
                    } else if tools > prev.1 && last_tool.elapsed() >= Duration::from_secs(20) {
                        last_tool = Instant::now();
                        if tx
                            .send(SignalEvent {
                                provider: provider.clone(),
                                kind: TaskSignalKind::ToolBurst,
                                summary: "Gemini tool execution".to_string(),
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                }
                continue;
            }

            // Append-only JSONL transcript tailer (`claude`, `codex`, `agy`)
            let Ok(meta) = fs::metadata(path) else {
                continue;
            };
            if meta.len() < offset {
                offset = 0;
            }
            if meta.len() == offset {
                continue;
            }

            let Ok(mut file) = File::open(path) else {
                continue;
            };
            if file.seek(SeekFrom::Start(offset)).is_err() {
                continue;
            }
            let mut reader = BufReader::new(file);
            let mut line = String::new();
            while let Ok(bytes_read) = reader.read_line(&mut line) {
                if bytes_read == 0 {
                    break;
                }
                offset += bytes_read as u64;
                if let Some((kind, summary)) = classify_log_line(&provider, &line) {
                    let allowed = match kind {
                        TaskSignalKind::AiTurn => {
                            if last_turn.elapsed() >= Duration::from_secs(12) {
                                last_turn = Instant::now();
                                true
                            } else {
                                false
                            }
                        }
                        TaskSignalKind::ToolBurst => {
                            if last_tool.elapsed() >= Duration::from_secs(20) {
                                last_tool = Instant::now();
                                true
                            } else {
                                false
                            }
                        }
                        _ => true,
                    };
                    if allowed
                        && tx
                            .send(SignalEvent {
                                provider: provider.clone(),
                                kind,
                                summary,
                            })
                            .is_err()
                    {
                        return;
                    }
                }
                line.clear();
            }
        }
    });
}

fn is_whole_json_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("json")
}

/// Counts completed model turns and tool calls inside a rewritten Gemini CLI JSON chat log.
pub fn count_gemini_json_events(path: &Path) -> (usize, usize) {
    let Ok(raw) = fs::read_to_string(path) else {
        return (0, 0);
    };
    count_gemini_json_str(&raw)
}

pub fn count_gemini_json_str(raw: &str) -> (usize, usize) {
    let turns = raw.matches("\"type\":\"gemini\"").count()
        + raw.matches("\"type\": \"gemini\"").count()
        + raw.matches("\"role\":\"model\"").count()
        + raw.matches("\"role\": \"model\"").count();
    let tools = raw.matches("\"toolCalls\"").count() + raw.matches("\"functionCall\"").count();
    (turns, tools)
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

fn find_newest_log(roots: &[PathBuf], provider: &str) -> Option<PathBuf> {
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for root in roots {
        if root.exists() {
            walk_recent(root, provider, 0, &mut best);
        }
    }
    best.map(|(_, p)| p)
}

fn walk_recent(dir: &Path, provider: &str, depth: usize, best: &mut Option<(SystemTime, PathBuf)>) {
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
            walk_recent(&path, provider, depth + 1, best);
        } else if is_target_log_file(&path, provider)
            && let Ok(mtime) = meta.modified()
            && best.as_ref().map(|(bt, _)| mtime > *bt).unwrap_or(true)
        {
            *best = Some((mtime, path));
        }
    }
}

fn is_target_log_file(path: &Path, provider: &str) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    match provider {
        "claude" | "codex" => ext == "jsonl",
        "agy" => name == "transcript.jsonl",
        "gemini" => ext == "json" || ext == "jsonl",
        _ => false,
    }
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
