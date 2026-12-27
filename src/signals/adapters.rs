use crate::game::TaskSignalKind;
use crate::signals::SignalEvent;
use crate::signals::log_tail::{
    ProviderLogTracker, SessionCooldownFilter, parse_gemini_json_counts,
};
use crate::signals::task_context::{
    TaskPhase, TaskUpdate, classify_snag, classify_tool_call, extract_ticket, extract_topic,
    unwrap_user_prompt,
};
use serde_json::Value;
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

/// Combined output of inspecting a single transcript JSONL line:
/// an optional EXP-eligible signal AND an optional ephemeral `TaskUpdate`.
#[derive(Debug, Clone, Default)]
pub struct LogLineParsed {
    pub signal: Option<(TaskSignalKind, String)>,
    pub task_update: Option<TaskUpdate>,
}

/// Spawns a non-destructive passive session log/transcript watcher for the active CLI provider
/// backed by the shared `ProviderLogTracker` state machine.
pub fn spawn_native_log_watcher(
    provider: String,
    tx: Sender<SignalEvent>,
    stop: Arc<AtomicBool>,
) {
    spawn_native_log_watcher_with_tasks(provider, tx, None, None, stop);
}

/// Extended variant that also forwards non-EXP `TaskUpdate` transitions (`Starting`, `HitSnag`,
/// mid-task `Doing` steps) and applies an optional custom ticket regex.
pub fn spawn_native_log_watcher_with_tasks(
    provider: String,
    tx: Sender<SignalEvent>,
    task_tx: Option<Sender<TaskUpdate>>,
    custom_ticket_pattern: Option<String>,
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
        let _ = tracker.poll_with_tasks(Instant::now(), custom_ticket_pattern.as_deref());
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
            let (events, task_updates) =
                tracker.poll_with_tasks(now, custom_ticket_pattern.as_deref());
            if let Some(ref ttx) = task_tx {
                for upd in task_updates {
                    let _ = ttx.send(upd);
                }
            }
            for ev in events {
                if cooldown.allow(&ev, now) {
                    if tx.send(ev).is_err() {
                        return;
                    }
                } else if let Some(ref ttx) = task_tx
                    && let Some(upd) = ev.task_update
                {
                    let _ = ttx.send(upd);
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

/// Backward-compatible coarse classifier returning `(TaskSignalKind, summary)` for EXP signals.
pub fn classify_log_line(provider: &str, line: &str) -> Option<(TaskSignalKind, String)> {
    parse_log_line_details(provider, provider, None, line, None).signal
}

/// Rich single-pass transcript line parser extracting both EXP signals and ephemeral `TaskUpdate`s
/// (`Starting`, `Doing`, `HitSnag`, `Finished`) across Claude Code, Codex, Antigravity, and Gemini.
pub fn parse_log_line_details(
    adapter_key: &str,
    provider_id: &str,
    session_key: Option<String>,
    line: &str,
    custom_ticket_pattern: Option<&str>,
) -> LogLineParsed {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return LogLineParsed::default();
    }

    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
        let parsed = match adapter_key {
            "claude" => parse_claude_json(&map, provider_id, session_key.clone(), custom_ticket_pattern),
            "codex" => parse_codex_json(&map, provider_id, session_key.clone(), custom_ticket_pattern),
            "agy" => parse_agy_json(&map, provider_id, session_key.clone(), custom_ticket_pattern),
            "gemini" => parse_gemini_jsonl(&map, provider_id, session_key.clone(), custom_ticket_pattern),
            _ => LogLineParsed::default(),
        };
        if parsed.signal.is_some() || parsed.task_update.is_some() {
            return parsed;
        }
    }

    // Legacy substring fallback for minimal or partial synthetic lines
    let legacy = classify_log_line_legacy(adapter_key, trimmed);
    let task_update = legacy.as_ref().map(|(kind, _)| TaskUpdate {
        provider: provider_id.to_string(),
        session_key,
        phase: match kind {
            TaskSignalKind::ToolBurst => TaskPhase::Doing,
            TaskSignalKind::GitCommit => TaskPhase::Committed,
            _ => TaskPhase::Finished,
        },
        ticket: None,
        topic: None,
        action: None,
        snag: None,
        commit_subject: None,
        cwd_hint: None,
    });
    LogLineParsed {
        signal: legacy,
        task_update,
    }
}

fn parse_claude_json(
    map: &serde_json::Map<String, Value>,
    provider_id: &str,
    session_key: Option<String>,
    custom_ticket_pattern: Option<&str>,
) -> LogLineParsed {
    let top_cwd = map
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let msg_type = map.get("type").and_then(Value::as_str).unwrap_or("");

    // 1. User records (either a new user prompt OR a `tool_result` block with possible `is_error`)
    if msg_type == "user" {
        let content = map
            .get("message")
            .and_then(|m| m.get("content"))
            .or_else(|| map.get("content"));

        if let Some(Value::Array(items)) = content {
            let has_tool_result = items
                .iter()
                .any(|it| it.get("type").and_then(Value::as_str) == Some("tool_result"));
            if has_tool_result {
                if let Some(err_item) = items.iter().find(|it| {
                    it.get("type").and_then(Value::as_str) == Some("tool_result")
                        && it.get("is_error").and_then(Value::as_bool) == Some(true)
                }) {
                    let err_txt = extract_text_from_value(err_item.get("content"))
                        .unwrap_or_default();
                    return LogLineParsed {
                        signal: None,
                        task_update: Some(TaskUpdate {
                            provider: provider_id.to_string(),
                            session_key,
                            phase: TaskPhase::HitSnag,
                            ticket: None,
                            topic: None,
                            action: None,
                            snag: Some(classify_snag(&err_txt)),
                            commit_subject: None,
                            cwd_hint: top_cwd,
                        }),
                    };
                }
                return LogLineParsed::default();
            }
        }

        if let Some(prompt) = extract_text_from_value(content) {
            let unwrapped = unwrap_user_prompt(&prompt);
            let ticket = extract_ticket(&unwrapped, custom_ticket_pattern);
            let topic = extract_topic(&unwrapped, ticket.as_deref());
            if ticket.is_some() || topic.is_some() || top_cwd.is_some() {
                return LogLineParsed {
                    signal: None,
                    task_update: Some(TaskUpdate {
                        provider: provider_id.to_string(),
                        session_key,
                        phase: TaskPhase::Starting,
                        ticket,
                        topic,
                        action: None,
                        snag: None,
                        commit_subject: None,
                        cwd_hint: top_cwd,
                    }),
                };
            }
        }
        return LogLineParsed::default();
    }

    // 2. Assistant records (tool_use OR end_turn / stop_reason)
    let content = map
        .get("message")
        .and_then(|m| m.get("content"))
        .or_else(|| map.get("content"));

    if let Some(Value::Array(items)) = content
        && let Some(tool_item) = items
            .iter()
            .rev()
            .find(|it| it.get("type").and_then(Value::as_str) == Some("tool_use"))
    {
        let tool_name = tool_item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("tool");
        let (action, tool_cwd) = classify_tool_call(tool_name, tool_item.get("input"), None);
        return LogLineParsed {
            signal: Some((TaskSignalKind::ToolBurst, "Claude tool execution".to_string())),
            task_update: Some(TaskUpdate {
                provider: provider_id.to_string(),
                session_key,
                phase: TaskPhase::Doing,
                ticket: None,
                topic: None,
                action: Some(action),
                snag: None,
                commit_subject: None,
                cwd_hint: tool_cwd.or(top_cwd),
            }),
        };
    }

    if msg_type == "tool_use" {
        let tool_name = map.get("name").and_then(Value::as_str).unwrap_or("tool");
        let (action, tool_cwd) = classify_tool_call(tool_name, map.get("input"), None);
        return LogLineParsed {
            signal: Some((TaskSignalKind::ToolBurst, "Claude tool execution".to_string())),
            task_update: Some(TaskUpdate {
                provider: provider_id.to_string(),
                session_key,
                phase: TaskPhase::Doing,
                ticket: None,
                topic: None,
                action: Some(action),
                snag: None,
                commit_subject: None,
                cwd_hint: tool_cwd.or(top_cwd),
            }),
        };
    }

    if msg_type == "assistant" {
        let stop_reason = map
            .get("stop_reason")
            .and_then(Value::as_str)
            .or_else(|| {
                map.get("message")
                    .and_then(|m| m.get("stop_reason"))
                    .and_then(Value::as_str)
            });
        if stop_reason.is_some() {
            return LogLineParsed {
                signal: Some((TaskSignalKind::AiTurn, "Claude task completed".to_string())),
                task_update: Some(TaskUpdate {
                    provider: provider_id.to_string(),
                    session_key,
                    phase: TaskPhase::Finished,
                    ticket: None,
                    topic: None,
                    action: None,
                    snag: None,
                    commit_subject: None,
                    cwd_hint: top_cwd,
                }),
            };
        }
    }

    LogLineParsed::default()
}

fn parse_codex_json(
    map: &serde_json::Map<String, Value>,
    provider_id: &str,
    session_key: Option<String>,
    custom_ticket_pattern: Option<&str>,
) -> LogLineParsed {
    let payload_obj = map.get("payload").and_then(Value::as_object);
    let top_cwd = map
        .get("cwd")
        .and_then(Value::as_str)
        .or_else(|| payload_obj.and_then(|p| p.get("cwd")).and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let top_type = map.get("type").and_then(Value::as_str).unwrap_or("");
    let inner_type = payload_obj
        .and_then(|p| p.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let effective_type = if !inner_type.is_empty() {
        inner_type
    } else {
        top_type
    };
    let effective_obj = payload_obj.unwrap_or(map);

    // 1. User prompt (`user_message`, or `message` with `role == "user"`)
    if effective_type == "user_message"
        || (effective_type == "message"
            && effective_obj.get("role").and_then(Value::as_str) == Some("user"))
        || map.get("role").and_then(Value::as_str) == Some("user")
    {
        let text = effective_obj
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| extract_text_from_value(effective_obj.get("content")))
            .or_else(|| extract_text_from_value(map.get("content")));
        if let Some(prompt) = text {
            let unwrapped = unwrap_user_prompt(&prompt);
            let ticket = extract_ticket(&unwrapped, custom_ticket_pattern);
            let topic = extract_topic(&unwrapped, ticket.as_deref());
            if ticket.is_some() || topic.is_some() || top_cwd.is_some() {
                return LogLineParsed {
                    signal: None,
                    task_update: Some(TaskUpdate {
                        provider: provider_id.to_string(),
                        session_key,
                        phase: TaskPhase::Starting,
                        ticket,
                        topic,
                        action: None,
                        snag: None,
                        commit_subject: None,
                        cwd_hint: top_cwd,
                    }),
                };
            }
        }
        return LogLineParsed::default();
    }

    // 2. Tool call (`function_call`, `custom_tool_call`, `exec_command`)
    if matches!(
        effective_type,
        "function_call" | "custom_tool_call" | "exec_command"
    ) {
        let tool_name = effective_obj
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(effective_type);
        let args_ref = effective_obj
            .get("arguments")
            .or_else(|| effective_obj.get("input"))
            .or_else(|| effective_obj.get("args"))
            .or_else(|| map.get("arguments"));
        let (action, tool_cwd) = classify_tool_call(tool_name, args_ref, None);
        return LogLineParsed {
            signal: Some((TaskSignalKind::ToolBurst, "Codex tool execution".to_string())),
            task_update: Some(TaskUpdate {
                provider: provider_id.to_string(),
                session_key,
                phase: TaskPhase::Doing,
                ticket: None,
                topic: None,
                action: Some(action),
                snag: None,
                commit_subject: None,
                cwd_hint: tool_cwd.or(top_cwd),
            }),
        };
    }

    // 3. Tool output error (`function_call_output`, `custom_tool_call_output`)
    if matches!(
        effective_type,
        "function_call_output" | "custom_tool_call_output"
    ) {
        let output = effective_obj
            .get("output")
            .and_then(Value::as_str)
            .unwrap_or("");
        let nonzero_exit = effective_obj
            .get("exit_code")
            .and_then(Value::as_i64)
            .is_some_and(|c| c != 0)
            || has_nonzero_exit_in_text(output);
        if nonzero_exit {
            return LogLineParsed {
                signal: None,
                task_update: Some(TaskUpdate {
                    provider: provider_id.to_string(),
                    session_key,
                    phase: TaskPhase::HitSnag,
                    ticket: None,
                    topic: None,
                    action: None,
                    snag: Some(classify_snag(output)),
                    commit_subject: None,
                    cwd_hint: top_cwd,
                }),
            };
        }
        return LogLineParsed::default();
    }

    // 4. Task / turn completion (`task_complete`, `agent_message`)
    if matches!(effective_type, "task_complete" | "agent_message") {
        return LogLineParsed {
            signal: Some((TaskSignalKind::AiTurn, "Codex task completed".to_string())),
            task_update: Some(TaskUpdate {
                provider: provider_id.to_string(),
                session_key,
                phase: TaskPhase::Finished,
                ticket: None,
                topic: None,
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: top_cwd,
            }),
        };
    }

    // 5. Session metadata carrying cwd (seeds branch ticket without emitting speech)
    if matches!(top_type, "session_meta" | "turn_context") && top_cwd.is_some() {
        return LogLineParsed {
            signal: None,
            task_update: Some(TaskUpdate {
                provider: provider_id.to_string(),
                session_key,
                phase: TaskPhase::Starting,
                ticket: None,
                topic: None,
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: top_cwd,
            }),
        };
    }

    LogLineParsed::default()
}

fn parse_agy_json(
    map: &serde_json::Map<String, Value>,
    provider_id: &str,
    session_key: Option<String>,
    custom_ticket_pattern: Option<&str>,
) -> LogLineParsed {
    let rec_type = map.get("type").and_then(Value::as_str).unwrap_or("");
    let source = map.get("source").and_then(Value::as_str).unwrap_or("");

    // 1. User prompt (`USER_INPUT` / `USER_EXPLICIT`)
    if rec_type == "USER_INPUT" || source == "USER_EXPLICIT" {
        if let Some(content) = map.get("content").and_then(Value::as_str) {
            let unwrapped = unwrap_user_prompt(content);
            let ticket = extract_ticket(&unwrapped, custom_ticket_pattern);
            let topic = extract_topic(&unwrapped, ticket.as_deref());
            if ticket.is_some() || topic.is_some() {
                return LogLineParsed {
                    signal: None,
                    task_update: Some(TaskUpdate {
                        provider: provider_id.to_string(),
                        session_key,
                        phase: TaskPhase::Starting,
                        ticket,
                        topic,
                        action: None,
                        snag: None,
                        commit_subject: None,
                        cwd_hint: None,
                    }),
                };
            }
        }
        return LogLineParsed::default();
    }

    // 2. Planner tool calls (`tool_calls: [...]`)
    if let Some(Value::Array(calls)) = map.get("tool_calls")
        && let Some(last_call) = calls.last()
    {
        let tool_name = last_call
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("tool");
        let args = last_call.get("args").or_else(|| last_call.get("arguments"));
        let summary_hint = args
            .and_then(Value::as_object)
            .and_then(|a| a.get("toolSummary"))
            .and_then(Value::as_str);
        let (action, tool_cwd) = classify_tool_call(tool_name, args, summary_hint);
        return LogLineParsed {
            signal: Some((TaskSignalKind::ToolBurst, "Antigravity tool step".to_string())),
            task_update: Some(TaskUpdate {
                provider: provider_id.to_string(),
                session_key,
                phase: TaskPhase::Doing,
                ticket: None,
                topic: None,
                action: Some(action),
                snag: None,
                commit_subject: None,
                cwd_hint: tool_cwd,
            }),
        };
    }

    // 3. Tool output error (`exit_code != 0` or `status == ERROR|FAILED`)
    if rec_type == "GENERIC" || map.contains_key("exit_code") {
        let nonzero = map
            .get("exit_code")
            .and_then(Value::as_i64)
            .is_some_and(|c| c != 0);
        let failed_status = map
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("error") || s.eq_ignore_ascii_case("failed"));
        if nonzero || failed_status {
            let content = map.get("content").and_then(Value::as_str).unwrap_or("");
            return LogLineParsed {
                signal: None,
                task_update: Some(TaskUpdate {
                    provider: provider_id.to_string(),
                    session_key,
                    phase: TaskPhase::HitSnag,
                    ticket: None,
                    topic: None,
                    action: None,
                    snag: Some(classify_snag(content)),
                    commit_subject: None,
                    cwd_hint: None,
                }),
            };
        }
        return LogLineParsed::default();
    }

    // 4. Final planner response (no tool_calls, non-empty content) OR legacy model/assistant turn
    let is_final_planner = rec_type == "PLANNER_RESPONSE"
        && map
            .get("content")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
    let is_legacy_model = matches!(
        map.get("role").and_then(Value::as_str),
        Some("model" | "assistant")
    );
    if is_final_planner || is_legacy_model {
        return LogLineParsed {
            signal: Some((TaskSignalKind::AiTurn, "Antigravity turn completed".to_string())),
            task_update: Some(TaskUpdate {
                provider: provider_id.to_string(),
                session_key,
                phase: TaskPhase::Finished,
                ticket: None,
                topic: None,
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: None,
            }),
        };
    }

    LogLineParsed::default()
}

fn parse_gemini_jsonl(
    map: &serde_json::Map<String, Value>,
    provider_id: &str,
    session_key: Option<String>,
    custom_ticket_pattern: Option<&str>,
) -> LogLineParsed {
    let role = map
        .get("role")
        .and_then(Value::as_str)
        .or_else(|| map.get("type").and_then(Value::as_str))
        .unwrap_or("");

    if role == "user" {
        let prompt = extract_text_from_value(
            map.get("content")
                .or_else(|| map.get("text"))
                .or_else(|| map.get("parts")),
        );
        if let Some(p) = prompt {
            let unwrapped = unwrap_user_prompt(&p);
            let ticket = extract_ticket(&unwrapped, custom_ticket_pattern);
            let topic = extract_topic(&unwrapped, ticket.as_deref());
            if ticket.is_some() || topic.is_some() {
                return LogLineParsed {
                    signal: None,
                    task_update: Some(TaskUpdate {
                        provider: provider_id.to_string(),
                        session_key,
                        phase: TaskPhase::Starting,
                        ticket,
                        topic,
                        action: None,
                        snag: None,
                        commit_subject: None,
                        cwd_hint: None,
                    }),
                };
            }
        }
        return LogLineParsed::default();
    }

    if let Some(tc_val) = map.get("toolCalls").or_else(|| map.get("functionCall")) {
        let call = tc_val
            .as_array()
            .and_then(|arr| arr.last())
            .unwrap_or(tc_val);
        let name = call.get("name").and_then(Value::as_str).unwrap_or("tool");
        let args = call.get("args").or_else(|| call.get("arguments"));
        let (action, tool_cwd) = classify_tool_call(name, args, None);
        return LogLineParsed {
            signal: Some((TaskSignalKind::ToolBurst, "Gemini tool execution".to_string())),
            task_update: Some(TaskUpdate {
                provider: provider_id.to_string(),
                session_key,
                phase: TaskPhase::Doing,
                ticket: None,
                topic: None,
                action: Some(action),
                snag: None,
                commit_subject: None,
                cwd_hint: tool_cwd,
            }),
        };
    }

    if map.get("isError").and_then(Value::as_bool) == Some(true)
        || map
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("error"))
    {
        let err_txt = extract_text_from_value(map.get("error").or_else(|| map.get("content")))
            .unwrap_or_default();
        return LogLineParsed {
            signal: None,
            task_update: Some(TaskUpdate {
                provider: provider_id.to_string(),
                session_key,
                phase: TaskPhase::HitSnag,
                ticket: None,
                topic: None,
                action: None,
                snag: Some(classify_snag(&err_txt)),
                commit_subject: None,
                cwd_hint: None,
            }),
        };
    }

    if matches!(role, "model" | "gemini") {
        return LogLineParsed {
            signal: Some((TaskSignalKind::AiTurn, "Gemini turn completed".to_string())),
            task_update: Some(TaskUpdate {
                provider: provider_id.to_string(),
                session_key,
                phase: TaskPhase::Finished,
                ticket: None,
                topic: None,
                action: None,
                snag: None,
                commit_subject: None,
                cwd_hint: None,
            }),
        };
    }

    LogLineParsed::default()
}

fn classify_log_line_legacy(provider: &str, trimmed: &str) -> Option<(TaskSignalKind, String)> {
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

fn extract_text_from_value(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::String(s) => (!s.trim().is_empty()).then(|| s.clone()),
        Value::Array(items) => {
            let mut parts = Vec::new();
            for item in items {
                if let Some(s) = item.as_str() {
                    parts.push(s.to_string());
                } else if let Some(obj) = item.as_object() {
                    if let Some(t) = obj.get("text").and_then(Value::as_str) {
                        parts.push(t.to_string());
                    } else if let Some(t) = obj.get("content").and_then(Value::as_str) {
                        parts.push(t.to_string());
                    }
                }
            }
            let joined = parts.join(" ");
            (!joined.trim().is_empty()).then_some(joined)
        }
        Value::Object(obj) => obj
            .get("text")
            .or_else(|| obj.get("message"))
            .or_else(|| obj.get("content"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string),
        _ => None,
    }
}

fn has_nonzero_exit_in_text(output: &str) -> bool {
    for needle in [
        "Process exited with code ",
        "Command exited with code ",
        "exit code ",
        "Exit code: ",
    ] {
        if let Some(idx) = output.find(needle) {
            let rest = &output[idx + needle.len()..];
            let code_str: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '-')
                .collect();
            if let Ok(code) = code_str.parse::<i32>()
                && code != 0
            {
                return true;
            }
        }
    }
    false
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
