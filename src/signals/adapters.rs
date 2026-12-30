use crate::game::TaskSignalKind;
use crate::signals::SignalEvent;
use crate::signals::log_tail::{
    ProviderLogTracker, SessionCooldownFilter, parse_gemini_json_counts, read_bounded_gemini_json,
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
    spawn_ordered_watcher(
        provider,
        custom_ticket_pattern,
        stop,
        move |update| match update {
            super::log_tail::LogUpdate::Signal(ev) => tx.send(ev).is_ok(),
            super::log_tail::LogUpdate::Task(task) => {
                task_tx.as_ref().is_none_or(|tx| tx.send(task).is_ok())
            }
        },
    );
}

pub(crate) fn spawn_ordered_watcher(
    provider: String,
    custom_ticket_pattern: Option<String>,
    stop: Arc<AtomicBool>,
    mut send: impl FnMut(super::log_tail::LogUpdate) -> bool + Send + 'static,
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
        // Initial seed at EOF / baseline counts so historical sessions don't replay EXP,
        // while silently backfilling any recently active session's topic/phase.
        let _ = tracker.poll_with_tasks(Instant::now(), custom_ticket_pattern.as_deref());
        for seeded in tracker.take_seeded_tasks() {
            if !send(super::log_tail::LogUpdate::Task(seeded.update)) {
                return;
            }
        }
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
            for item in tracker.poll_ordered(now, custom_ticket_pattern.as_deref()) {
                if let Some(update) = item.apply_cooldown(&mut cooldown, now)
                    && !send(update)
                {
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
/// Returns `(0, 0)` if the file is missing, exceeds `MAX_GEMINI_JSON_BYTES`, or is incomplete JSON.
pub fn count_gemini_json_events(path: &Path) -> (usize, usize) {
    let Some(raw) = read_bounded_gemini_json(path, None) else {
        return (0, 0);
    };
    count_gemini_json_str(&raw)
}

pub fn count_gemini_json_str(raw: &str) -> (usize, usize) {
    parse_gemini_json_counts(raw).unwrap_or((0, 0))
}

fn log_roots_for_provider(provider: &str) -> Option<Vec<PathBuf>> {
    let home = dirs::home_dir()?;
    log_roots_for_provider_in(&home, provider)
}

fn log_roots_for_provider_in(home: &Path, provider: &str) -> Option<Vec<PathBuf>> {
    let paths = match provider {
        "claude" | "claude_code" => vec![home.join(".claude").join("projects")],
        "codex" => vec![home.join(".codex").join("sessions")],
        "agy" | "antigravity" => vec![home.join(".gemini").join("antigravity").join("brain")],
        "gemini" => vec![home.join(".gemini").join("tmp")],
        _ => return None,
    };
    Some(paths)
}

/// Backward-compatible coarse classifier returning `(TaskSignalKind, summary)` for EXP signals.
pub fn classify_log_line(provider: &str, line: &str) -> Option<(TaskSignalKind, String)> {
    parse_log_line_details(provider, provider, None, line, None).signal
}

/// Parses an already-deserialized JSONL object map into an EXP signal and/or ephemeral `TaskUpdate`,
/// avoiding redundant `serde_json::from_str` re-parses on the log-tailing hot path.
pub fn parse_log_line_from_map(
    adapter_key: &str,
    provider_id: &str,
    session_key: Option<String>,
    map: &serde_json::Map<String, Value>,
    custom_ticket_pattern: Option<&str>,
) -> LogLineParsed {
    match adapter_key {
        "claude" => parse_claude_json(map, provider_id, session_key, custom_ticket_pattern),
        "codex" => parse_codex_json(map, provider_id, session_key, custom_ticket_pattern),
        "agy" => parse_agy_json(map, provider_id, session_key, custom_ticket_pattern),
        "gemini" => parse_gemini_jsonl(map, provider_id, session_key, custom_ticket_pattern),
        _ => LogLineParsed::default(),
    }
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
        return parse_log_line_from_map(
            adapter_key,
            provider_id,
            session_key,
            &map,
            custom_ticket_pattern,
        );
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
        if tool_name.eq_ignore_ascii_case("AskUserQuestion") {
            return LogLineParsed {
                signal: None,
                task_update: Some(TaskUpdate {
                    provider: provider_id.to_string(),
                    session_key,
                    phase: TaskPhase::Waiting,
                    ticket: None,
                    topic: None,
                    action: None,
                    snag: None,
                    commit_subject: None,
                    cwd_hint: top_cwd,
                }),
            };
        }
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
        if tool_name.eq_ignore_ascii_case("AskUserQuestion") {
            return LogLineParsed {
                signal: None,
                task_update: Some(TaskUpdate {
                    provider: provider_id.to_string(),
                    session_key,
                    phase: TaskPhase::Waiting,
                    ticket: None,
                    topic: None,
                    action: None,
                    snag: None,
                    commit_subject: None,
                    cwd_hint: top_cwd,
                }),
            };
        }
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
        // Ignore split assistant chunks whose `stop_reason` is `"tool_use"` — the turn is still running.
        if stop_reason.is_some_and(|r| !r.eq_ignore_ascii_case("tool_use")) {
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
        let nonzero_exit = match effective_obj
            .get("exit_code")
            .or_else(|| map.get("exit_code"))
            .and_then(Value::as_i64)
        {
            Some(code) => code != 0,
            None => has_nonzero_exit_in_text(output),
        };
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

    // 4. Cancelled / aborted Codex turn -> clear running state without awarding EXP
    if effective_type == "turn_aborted" {
        return LogLineParsed {
            signal: None,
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

    // 5. Task / turn completion (`task_complete`, `agent_message`).
    // Ignore mid-turn `agent_message` commentary/progress updates so running sessions are not
    // prematurely marked Done before `task_complete`.
    if matches!(effective_type, "task_complete" | "agent_message") {
        if effective_type == "agent_message" {
            let msg_phase = effective_obj
                .get("phase")
                .and_then(Value::as_str)
                .or_else(|| map.get("phase").and_then(Value::as_str));
            if matches!(msg_phase, Some("commentary" | "progress")) {
                return LogLineParsed {
                    signal: None,
                    task_update: Some(TaskUpdate {
                        provider: provider_id.to_string(),
                        session_key,
                        phase: TaskPhase::Doing,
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

    // 1. User prompt (`USER_EXPLICIT` or unscoped `USER_INPUT`, ignoring internal system wakeups)
    let is_user_prompt = source.eq_ignore_ascii_case("USER_EXPLICIT")
        || source.eq_ignore_ascii_case("USER")
        || (rec_type == "USER_INPUT" && source.is_empty());
    if is_user_prompt {
        if let Some(content) = map.get("content").and_then(Value::as_str) {
            let trimmed_c = content.trim_start();
            if trimmed_c.starts_with("<NOTIFICATION>")
                || trimmed_c.starts_with("<SYSTEM>")
                || trimmed_c.starts_with("<BACKGROUND")
            {
                return LogLineParsed::default();
            }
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

    // 2. Planner tool calls (`tool_calls: [...]`), skipping UI meta-tools (`update_focus` / `update_steps`)
    //    and mapping interactive user-wait tools (`ask_question` / blocked `notify_user`) to `Waiting`.
    if let Some(Value::Array(calls)) = map.get("tool_calls")
        && let Some(last_call) = calls.iter().rev().find(|call| {
            let name = call.get("name").and_then(Value::as_str).unwrap_or("");
            !is_agy_meta_tool(name)
        })
    {
        let tool_name = last_call
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("tool");
        let args = last_call.get("args").or_else(|| last_call.get("arguments"));
        if is_agy_waiting_tool(tool_name, args) {
            return LogLineParsed {
                signal: None,
                task_update: Some(TaskUpdate {
                    provider: provider_id.to_string(),
                    session_key,
                    phase: TaskPhase::Waiting,
                    ticket: None,
                    topic: None,
                    action: None,
                    snag: None,
                    commit_subject: None,
                    cwd_hint: None,
                }),
            };
        }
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

fn is_agy_meta_tool(name: &str) -> bool {
    let bare = name.strip_prefix("default_api:").unwrap_or(name);
    bare.eq_ignore_ascii_case("update_focus") || bare.eq_ignore_ascii_case("update_steps")
}

fn is_agy_waiting_tool(name: &str, args: Option<&Value>) -> bool {
    let bare = name.strip_prefix("default_api:").unwrap_or(name);
    if bare.eq_ignore_ascii_case("ask_question") {
        return true;
    }
    if bare.eq_ignore_ascii_case("notify_user")
        && let Some(obj) = args.and_then(Value::as_object)
        && let Some(blocked) = obj
            .get("BlockedOnUser")
            .or_else(|| obj.get("blocked_on_user"))
    {
        return match blocked {
            Value::Bool(b) => *b,
            Value::String(s) => s.trim().trim_matches('"').eq_ignore_ascii_case("true"),
            _ => false,
        };
    }
    false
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

    if let Some(call) = extract_gemini_tool_call(map.get("toolCalls"))
        .or_else(|| extract_gemini_tool_call(map.get("functionCall")))
    {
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

fn extract_gemini_tool_call(val: Option<&Value>) -> Option<&Value> {
    match val? {
        Value::Array(arr) if !arr.is_empty() => arr.last(),
        Value::Object(_) => val,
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
        let mut cursor = output;
        while let Some(idx) = cursor.find(needle) {
            let rest = &cursor[idx + needle.len()..];
            let mut chars = rest.chars().peekable();
            let mut code_str = String::new();
            if chars.peek() == Some(&'-') {
                code_str.push('-');
                chars.next();
            }
            while let Some(&c) = chars.peek() {
                if c.is_ascii_digit() {
                    code_str.push(c);
                    chars.next();
                } else {
                    break;
                }
            }
            if let Ok(code) = code_str.parse::<i32>()
                && code != 0
            {
                return true;
            }
            cursor = rest;
        }
    }
    false
}

fn is_executable_file(path: &Path, use_pathext: bool) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    if !use_pathext {
        use std::os::unix::fs::PermissionsExt;
        return meta.permissions().mode() & 0o111 != 0;
    }
    #[cfg(not(unix))]
    let _ = use_pathext;
    true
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
        if is_executable_file(base, use_pathext) {
            return true;
        }
        if !use_pathext || base.extension().is_some() {
            return false;
        }
        let Some(base_str) = base.to_str() else {
            return false;
        };
        pathext_list.iter().any(|ext| {
            is_executable_file(Path::new(&format!("{base_str}{ext}")), use_pathext)
                || is_executable_file(
                    Path::new(&format!("{base_str}{}", ext.to_ascii_lowercase())),
                    use_pathext,
                )
                || is_executable_file(
                    Path::new(&format!("{base_str}{}", ext.to_ascii_uppercase())),
                    use_pathext,
                )
        })
    };

    let has_path_sep = trimmed.contains('/') || trimmed.contains('\\');
    let direct = Path::new(trimmed);
    if has_path_sep || direct.is_absolute() {
        return candidate_exists(direct);
    }

    let Some(path_var) = path_var else {
        return false;
    };
    std::env::split_paths(path_var).any(|dir| candidate_exists(&dir.join(trimmed)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn h13_valid_json_objects_never_fall_through_to_legacy_substring_classifier() {
        // Claude tool_result mentioning `"tool_use"` and `"assistant"` must NOT award EXP.
        let claude_tr = parse_log_line_details(
            "claude",
            "claude_code",
            Some("s1".into()),
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"docs mention \"tool_use\" and \"type\":\"assistant\" \"stop_reason\""}]}}"#,
            None,
        );
        assert!(claude_tr.signal.is_none());
        assert!(claude_tr.task_update.is_none());

        // Codex tool output mentioning `"task_complete"` and `"function_call"` must NOT award EXP.
        let codex_out = parse_log_line_details(
            "codex",
            "codex",
            Some("s2".into()),
            r#"{"type":"function_call_output","exit_code":0,"output":"matched \"task_complete\" and \"function_call\""}"#,
            None,
        );
        assert!(codex_out.signal.is_none());
        assert!(codex_out.task_update.is_none());

        // Antigravity GENERIC success record mentioning `"tool_calls"` / `"assistant"` must NOT award EXP.
        let agy_out = parse_log_line_details(
            "agy",
            "antigravity",
            Some("s3".into()),
            r#"{"type":"GENERIC","exit_code":0,"content":"grep hit \"tool_calls\" and \"assistant\""}"#,
            None,
        );
        assert!(agy_out.signal.is_none());
        assert!(agy_out.task_update.is_none());

        // Gemini metadata JSON mentioning `"model"` / `"toolCalls"` must NOT award EXP.
        let gemini_meta = parse_log_line_details(
            "gemini",
            "gemini",
            Some("s4".into()),
            r#"{"type":"meta","note":"mentions \"model\" and \"toolCalls\""}"#,
            None,
        );
        assert!(gemini_meta.signal.is_none());
        assert!(gemini_meta.task_update.is_none());

        // Malformed / non-JSON synthetic lines still fall back to legacy classifier.
        let malformed = parse_log_line_details(
            "claude",
            "claude_code",
            Some("s5".into()),
            r#"{"type":"assistant","stop_reason":"end_turn""#,
            None,
        );
        assert_eq!(
            malformed.signal.map(|(k, _)| k),
            Some(TaskSignalKind::AiTurn)
        );
    }

    #[test]
    fn h23_gemini_jsonl_ignores_empty_or_null_tool_calls_and_function_call() {
        let empty_tc = parse_log_line_details(
            "gemini",
            "gemini",
            Some("g1".into()),
            r#"{"role":"model","content":"All set","toolCalls":[]}"#,
            None,
        );
        assert_eq!(
            empty_tc.signal.map(|(k, _)| k),
            Some(TaskSignalKind::AiTurn)
        );
        assert_eq!(empty_tc.task_update.unwrap().phase, TaskPhase::Finished);

        let null_fc = parse_log_line_details(
            "gemini",
            "gemini",
            Some("g1".into()),
            r#"{"type":"gemini","content":"Done","toolCalls":null,"functionCall":null}"#,
            None,
        );
        assert_eq!(null_fc.signal.map(|(k, _)| k), Some(TaskSignalKind::AiTurn));

        let empty_meta = parse_log_line_details(
            "gemini",
            "gemini",
            Some("g1".into()),
            r#"{"type":"meta","toolCalls":[],"functionCall":[]}"#,
            None,
        );
        assert!(empty_meta.signal.is_none());
        assert!(empty_meta.task_update.is_none());

        // Empty toolCalls alongside valid functionCall still triggers ToolBurst.
        let fallback_fc = parse_log_line_details(
            "gemini",
            "gemini",
            Some("g1".into()),
            r#"{"role":"model","toolCalls":[],"functionCall":{"name":"read_file","args":{"path":"/repo/main.rs"}}}"#,
            None,
        );
        assert_eq!(
            fallback_fc.signal.map(|(k, _)| k),
            Some(TaskSignalKind::ToolBurst)
        );
    }

    #[test]
    fn m27_codex_exit_code_takes_precedence_and_text_scans_all_occurrences() {
        // Explicit exit_code == 0 suppresses text fallback even if output says "exit code 1".
        let ok_rec = parse_log_line_details(
            "codex",
            "codex",
            Some("x1".into()),
            r#"{"type":"function_call_output","exit_code":0,"output":"Process exited with code 1\nexit code 1"}"#,
            None,
        );
        assert!(ok_rec.signal.is_none());
        assert!(ok_rec.task_update.is_none());

        // Explicit exit_code != 0 triggers HitSnag even if output says "exit code 0".
        let err_rec = parse_log_line_details(
            "codex",
            "codex",
            Some("x1".into()),
            r#"{"type":"function_call_output","exit_code":2,"output":"exit code 0"}"#,
            None,
        );
        assert_eq!(err_rec.task_update.unwrap().phase, TaskPhase::HitSnag);

        // Missing exit_code scans ALL occurrences of each needle, not just the first.
        let later_nonzero = parse_log_line_details(
            "codex",
            "codex",
            Some("x1".into()),
            r#"{"type":"function_call_output","output":"step 1: exit code 0\nstep 2: exit code 101"}"#,
            None,
        );
        assert_eq!(later_nonzero.task_update.unwrap().phase, TaskPhase::HitSnag);

        assert!(!has_nonzero_exit_in_text(
            "Process exited with code 0\nexit code 0\nExit code: 0"
        ));
        assert!(has_nonzero_exit_in_text(
            "Process exited with code 0\nProcess exited with code 1"
        ));
        assert!(has_nonzero_exit_in_text("exit code ok\nexit code -1"));
    }

    #[test]
    fn m31_provider_root_aliases_and_cli_availability_checks() {
        let home = Path::new("/fake/home");
        assert_eq!(
            log_roots_for_provider_in(home, "claude_code"),
            log_roots_for_provider_in(home, "claude")
        );
        assert_eq!(
            log_roots_for_provider_in(home, "antigravity"),
            log_roots_for_provider_in(home, "agy")
        );
        assert!(log_roots_for_provider_in(home, "claude_code").is_some());
        assert!(log_roots_for_provider_in(home, "antigravity").is_some());
        assert!(log_roots_for_provider_in(home, "unknown").is_none());

        // Bare command names must NOT resolve from CWD when absent from PATH.
        // Cargo.toml exists in the repo CWD, so checking it with empty PATH must return false!
        assert!(!is_cli_available_with_env("Cargo.toml", None, None, false));
        assert!(!is_cli_available_with_env("Cargo.toml", None, None, true));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let tmp = TempDir::new().unwrap();
            let bin_dir = tmp.path().join("bin");
            fs::create_dir_all(&bin_dir).unwrap();
            let path_var = std::env::join_paths([&bin_dir]).unwrap();

            let non_exec = bin_dir.join("non_exec_tool");
            fs::write(&non_exec, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(!is_cli_available_with_env(
                "non_exec_tool",
                Some(&path_var),
                None,
                false
            ));
            assert!(!is_cli_available_with_env(
                non_exec.to_str().unwrap(),
                None,
                None,
                false
            ));

            let exec_bin = bin_dir.join("exec_tool");
            fs::write(&exec_bin, b"#!/bin/sh\n").unwrap();
            fs::set_permissions(&exec_bin, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(is_cli_available_with_env(
                "exec_tool",
                Some(&path_var),
                None,
                false
            ));
            assert!(is_cli_available_with_env(
                exec_bin.to_str().unwrap(),
                None,
                None,
                false
            ));
        }
    }

    #[test]
    fn p7_parse_log_line_from_map_matches_parse_log_line_details() {
        let cases = [
            (
                "claude",
                "claude_code",
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"/repo/src/lib.rs"}}]}}"#,
            ),
            (
                "codex",
                "codex",
                r#"{"type":"function_call","name":"shell","arguments":"{\"command\":\"cargo test\",\"cwd\":\"/repo\"}"}"#,
            ),
            (
                "agy",
                "antigravity",
                r#"{"type":"PLANNER_RESPONSE","content":"Finished refactoring!"}"#,
            ),
            (
                "gemini",
                "gemini",
                r#"{"role":"model","toolCalls":[{"name":"read_file","args":{"path":"/repo/main.rs"}}]}"#,
            ),
        ];

        for (adapter_key, provider_id, line) in cases {
            let from_details = parse_log_line_details(
                adapter_key,
                provider_id,
                Some("s1".into()),
                line,
                None,
            );
            let Value::Object(map) = serde_json::from_str::<Value>(line).unwrap() else {
                panic!("expected json object");
            };
            let from_map = parse_log_line_from_map(
                adapter_key,
                provider_id,
                Some("s1".into()),
                &map,
                None,
            );
            assert_eq!(from_map.signal, from_details.signal);
            assert_eq!(from_map.task_update, from_details.task_update);
        }
    }

    #[test]
    fn p9_count_gemini_json_events_skips_files_exceeding_8_mib() {
        use crate::signals::log_tail::MAX_GEMINI_JSON_BYTES;

        let tmp = TempDir::new().unwrap();
        let small = tmp.path().join("small.json");
        fs::write(
            &small,
            r#"{"messages":[{"type":"gemini","toolCalls":[{"name":"read_file"}]}]}"#,
        )
        .unwrap();
        assert_eq!(count_gemini_json_events(&small), (1, 1));

        let oversized = tmp.path().join("oversized.json");
        let f = fs::File::create(&oversized).unwrap();
        f.set_len(MAX_GEMINI_JSON_BYTES + 1).unwrap();
        assert_eq!(count_gemini_json_events(&oversized), (0, 0));
    }

    #[test]
    fn parser_hardening_meta_tools_waiting_system_wakeups_split_tool_use_and_codex_commentary() {
        // 1. Antigravity ignores meta-tools (`update_focus` / `update_steps`) and picks real tool
        let agy_meta_and_real = parse_log_line_details(
            "agy",
            "antigravity",
            Some("agy:s1".into()),
            r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"cargo test\""}},{"name":"update_focus","args":{"focus":"\"Testing\""}}]}"#,
            None,
        );
        assert_eq!(
            agy_meta_and_real.signal.map(|(k, _)| k),
            Some(TaskSignalKind::ToolBurst)
        );
        assert_eq!(
            agy_meta_and_real
                .task_update
                .unwrap()
                .action
                .unwrap()
                .target
                .as_deref(),
            Some("cargo test")
        );

        // Antigravity meta-tool only with no content -> ignored (no bogus ToolBurst)
        let agy_meta_only = parse_log_line_details(
            "agy",
            "antigravity",
            Some("agy:s1".into()),
            r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"update_focus","args":{"focus":"\"Idle\""}}]}"#,
            None,
        );
        assert!(agy_meta_only.signal.is_none());
        assert!(agy_meta_only.task_update.is_none());

        // Antigravity `ask_question` and blocked `notify_user` -> non-EXP `TaskPhase::Waiting`
        let agy_ask = parse_log_line_details(
            "agy",
            "antigravity",
            Some("agy:s1".into()),
            r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"ask_question","args":{"questions":"[]"}}]}"#,
            None,
        );
        assert!(agy_ask.signal.is_none());
        assert_eq!(agy_ask.task_update.unwrap().phase, TaskPhase::Waiting);

        let agy_notify = parse_log_line_details(
            "agy",
            "antigravity",
            Some("agy:s1".into()),
            r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"notify_user","args":{"BlockedOnUser":"true"}}]}"#,
            None,
        );
        assert!(agy_notify.signal.is_none());
        assert_eq!(agy_notify.task_update.unwrap().phase, TaskPhase::Waiting);

        // Antigravity system notification USER_INPUT must NOT overwrite user topic
        let agy_sys = parse_log_line_details(
            "agy",
            "antigravity",
            Some("agy:s1".into()),
            r#"{"type":"USER_INPUT","source":"SYSTEM","content":"<NOTIFICATION>background task done</NOTIFICATION>"}"#,
            None,
        );
        assert!(agy_sys.task_update.is_none());

        // 2. Claude Code: split assistant chunk with stop_reason="tool_use" must NOT mark Finished
        let claude_split = parse_log_line_details(
            "claude",
            "claude_code",
            Some("claude:s1".into()),
            r#"{"type":"assistant","message":{"stop_reason":"tool_use","content":[{"type":"text","text":"Let me check..."}]}}"#,
            None,
        );
        assert!(claude_split.signal.is_none());
        assert!(claude_split.task_update.is_none());

        // Claude Code: AskUserQuestion -> non-EXP `TaskPhase::Waiting`
        let claude_ask = parse_log_line_details(
            "claude",
            "claude_code",
            Some("claude:s1".into()),
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"AskUserQuestion","input":{}}]}}"#,
            None,
        );
        assert!(claude_ask.signal.is_none());
        assert_eq!(claude_ask.task_update.unwrap().phase, TaskPhase::Waiting);

        // 3. Codex: mid-turn commentary agent_message stays Doing (zero AiTurn EXP); turn_aborted clears running
        let codex_commentary = parse_log_line_details(
            "codex",
            "codex",
            Some("codex:s1".into()),
            r#"{"type":"event_msg","payload":{"type":"agent_message","phase":"commentary","message":"Checking tests..."}}"#,
            None,
        );
        assert!(codex_commentary.signal.is_none());
        assert_eq!(codex_commentary.task_update.unwrap().phase, TaskPhase::Doing);

        let codex_abort = parse_log_line_details(
            "codex",
            "codex",
            Some("codex:s1".into()),
            r#"{"type":"event_msg","payload":{"type":"turn_aborted"}}"#,
            None,
        );
        assert!(codex_abort.signal.is_none());
        assert_eq!(codex_abort.task_update.unwrap().phase, TaskPhase::Finished);
    }
}
