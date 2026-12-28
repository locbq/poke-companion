use crate::cli::ShellKind;
use crate::game::TaskSignalKind;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use toml_edit::{Array, DocumentMut, Item, Table, Value as TomlValue};

const CODEX_NOTIFY_MARKER: &str = " # poke-cli-wrapper hook";
const CODEX_NOTIFY_CMD_UNIX: &[&str] = &[
    "/bin/sh",
    "-c",
    "PATH=\"$HOME/.cargo/bin:$HOME/.local/bin:/usr/local/bin:/opt/homebrew/bin:/Applications/PokeCompanion.app/Contents/MacOS:$HOME/Applications/PokeCompanion.app/Contents/MacOS:$PATH\"; if command -v poke >/dev/null 2>&1; then exec poke hook-emit --provider codex --event turn --auto-launch \"$@\"; fi",
    "_",
];
const CODEX_NOTIFY_CMD_WINDOWS: &[&str] = &[
    "poke",
    "hook-emit",
    "--provider",
    "codex",
    "--event",
    "turn",
    "--auto-launch",
];
const CODEX_NOTIFY_CMD_LEGACY_6: &[&str] = &[
    "poke",
    "hook-emit",
    "--provider",
    "codex",
    "--event",
    "turn",
];

#[cfg(unix)]
const CODEX_NOTIFY_CMD: &[&str] = CODEX_NOTIFY_CMD_UNIX;
#[cfg(not(unix))]
const CODEX_NOTIFY_CMD: &[&str] = CODEX_NOTIFY_CMD_WINDOWS;

pub fn expected_codex_notify_cmd() -> &'static [&'static str] {
    CODEX_NOTIFY_CMD
}

struct JsonHookSpec {
    event: &'static str,
    cmd: &'static str,
    legacy_cmds: &'static [&'static str],
}

const CLAUDE_SESSION_START_BARE: &str =
    "poke hook-emit --provider claude --event session-start --auto-launch";
const CLAUDE_STOP_BARE: &str = "poke hook-emit --provider claude --event stop";
const CLAUDE_TOOL_BARE: &str = "poke hook-emit --provider claude --event tool";

const CLAUDE_SESSION_START_UNIX: &str = "PATH=\"$HOME/.cargo/bin:$HOME/.local/bin:/usr/local/bin:/opt/homebrew/bin:/Applications/PokeCompanion.app/Contents/MacOS:$HOME/Applications/PokeCompanion.app/Contents/MacOS:$PATH\" poke hook-emit --provider claude --event session-start --auto-launch";
const CLAUDE_STOP_UNIX: &str = "PATH=\"$HOME/.cargo/bin:$HOME/.local/bin:/usr/local/bin:/opt/homebrew/bin:/Applications/PokeCompanion.app/Contents/MacOS:$HOME/Applications/PokeCompanion.app/Contents/MacOS:$PATH\" poke hook-emit --provider claude --event stop";
const CLAUDE_TOOL_UNIX: &str = "PATH=\"$HOME/.cargo/bin:$HOME/.local/bin:/usr/local/bin:/opt/homebrew/bin:/Applications/PokeCompanion.app/Contents/MacOS:$HOME/Applications/PokeCompanion.app/Contents/MacOS:$PATH\" poke hook-emit --provider claude --event tool";

#[cfg(unix)]
const CLAUDE_HOOK_EVENTS: &[JsonHookSpec] = &[
    JsonHookSpec {
        event: "SessionStart",
        cmd: CLAUDE_SESSION_START_UNIX,
        legacy_cmds: &[CLAUDE_SESSION_START_BARE],
    },
    JsonHookSpec {
        event: "Stop",
        cmd: CLAUDE_STOP_UNIX,
        legacy_cmds: &[CLAUDE_STOP_BARE],
    },
    JsonHookSpec {
        event: "PostToolUse",
        cmd: CLAUDE_TOOL_UNIX,
        legacy_cmds: &[CLAUDE_TOOL_BARE],
    },
];

#[cfg(not(unix))]
const CLAUDE_HOOK_EVENTS: &[JsonHookSpec] = &[
    JsonHookSpec {
        event: "SessionStart",
        cmd: CLAUDE_SESSION_START_BARE,
        legacy_cmds: &[CLAUDE_SESSION_START_UNIX],
    },
    JsonHookSpec {
        event: "Stop",
        cmd: CLAUDE_STOP_BARE,
        legacy_cmds: &[CLAUDE_STOP_UNIX],
    },
    JsonHookSpec {
        event: "PostToolUse",
        cmd: CLAUDE_TOOL_BARE,
        legacy_cmds: &[CLAUDE_TOOL_UNIX],
    },
];

const GEMINI_SESSION_START_BARE: &str =
    "poke hook-emit --provider gemini --event session-start --auto-launch";
const GEMINI_STOP_BARE: &str = "poke hook-emit --provider gemini --event stop";
const GEMINI_TOOL_BARE: &str = "poke hook-emit --provider gemini --event tool";

const GEMINI_SESSION_START_UNIX: &str = "PATH=\"$HOME/.cargo/bin:$HOME/.local/bin:/usr/local/bin:/opt/homebrew/bin:/Applications/PokeCompanion.app/Contents/MacOS:$HOME/Applications/PokeCompanion.app/Contents/MacOS:$PATH\" poke hook-emit --provider gemini --event session-start --auto-launch";
const GEMINI_STOP_UNIX: &str = "PATH=\"$HOME/.cargo/bin:$HOME/.local/bin:/usr/local/bin:/opt/homebrew/bin:/Applications/PokeCompanion.app/Contents/MacOS:$HOME/Applications/PokeCompanion.app/Contents/MacOS:$PATH\" poke hook-emit --provider gemini --event stop";
const GEMINI_TOOL_UNIX: &str = "PATH=\"$HOME/.cargo/bin:$HOME/.local/bin:/usr/local/bin:/opt/homebrew/bin:/Applications/PokeCompanion.app/Contents/MacOS:$HOME/Applications/PokeCompanion.app/Contents/MacOS:$PATH\" poke hook-emit --provider gemini --event tool";

#[cfg(unix)]
const GEMINI_HOOK_EVENTS: &[JsonHookSpec] = &[
    JsonHookSpec {
        event: "SessionStart",
        cmd: GEMINI_SESSION_START_UNIX,
        legacy_cmds: &[GEMINI_SESSION_START_BARE],
    },
    JsonHookSpec {
        event: "AfterAgent",
        cmd: GEMINI_STOP_UNIX,
        legacy_cmds: &[GEMINI_STOP_BARE],
    },
    JsonHookSpec {
        event: "AfterTool",
        cmd: GEMINI_TOOL_UNIX,
        legacy_cmds: &[GEMINI_TOOL_BARE],
    },
];

#[cfg(not(unix))]
const GEMINI_HOOK_EVENTS: &[JsonHookSpec] = &[
    JsonHookSpec {
        event: "SessionStart",
        cmd: GEMINI_SESSION_START_BARE,
        legacy_cmds: &[GEMINI_SESSION_START_UNIX],
    },
    JsonHookSpec {
        event: "AfterAgent",
        cmd: GEMINI_STOP_BARE,
        legacy_cmds: &[GEMINI_STOP_UNIX],
    },
    JsonHookSpec {
        event: "AfterTool",
        cmd: GEMINI_TOOL_BARE,
        legacy_cmds: &[GEMINI_TOOL_UNIX],
    },
];

pub const POKECOMPANION_SKILL_MD: &str =
    include_str!("../../integrations/antigravity/skills/pokecompanion/SKILL.md");
pub const AGY_PLUGIN_JSON: &str = include_str!("../../integrations/antigravity/plugin.json");
pub const AGY_HOOKS_JSON_UNIX: &str = include_str!("../../integrations/antigravity/hooks.json");
pub const AGY_HOOKS_JSON_WINDOWS: &str = r#"{
  "poke-companion-autolaunch": {
    "SessionStart": [
      {
        "type": "command",
        "command": "poke hook-emit --provider agy --event session-start --auto-launch --json-ack 2>nul || echo {}",
        "timeout": 5
      }
    ]
  }
}
"#;
pub const AGY_LOGO_SVG: &str = include_str!("../../integrations/antigravity/assets/logo.svg");
pub const AGY_README_MD: &str = include_str!("../../integrations/antigravity/README.md");
pub const GEMINI_COMMAND_TOML: &str =
    include_str!("../../integrations/gemini/pokecompanion.toml");

const AGY_PLUGIN_DIR_NAME: &str = "poke-companion";
const AGY_HOOK_NAME: &str = "poke-companion-autolaunch";

static TMP_NONCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexHookState {
    NotInstalled,
    Installed,
    LegacyInstalled,
    Misplaced,
    CustomNotify,
    InvalidConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodexInstallOutcome {
    Installed,
    AlreadyInstalled,
    RepairedMisplaced,
    UpgradedLegacy,
    SkippedCustomNotify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderIntegrationStatus {
    pub hook_installed: bool,
    pub skill_installed: bool,
}

impl ProviderIntegrationStatus {
    pub fn is_complete(self) -> bool {
        self.hook_installed && self.skill_installed
    }

    pub fn is_any_installed(self) -> bool {
        self.hook_installed || self.skill_installed
    }
}

pub fn normalize_integration_provider(provider: &str) -> Option<&'static str> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "agy" | "antigravity" => Some("agy"),
        "claude" | "claude_code" | "claude-code" => Some("claude"),
        "codex" => Some("codex"),
        "gemini" | "gemini_cli" | "gemini-cli" => Some("gemini"),
        _ => None,
    }
}

pub fn agy_plugin_dir_in(home: &Path) -> PathBuf {
    home.join(".gemini")
        .join("config")
        .join("plugins")
        .join(AGY_PLUGIN_DIR_NAME)
}

pub fn skill_path_in(home: &Path, provider: &str) -> Option<PathBuf> {
    match normalize_integration_provider(provider)? {
        "agy" => Some(
            agy_plugin_dir_in(home)
                .join("skills")
                .join("pokecompanion")
                .join("SKILL.md"),
        ),
        "claude" => Some(
            home.join(".claude")
                .join("skills")
                .join("pokecompanion")
                .join("SKILL.md"),
        ),
        "codex" => Some(
            home.join(".codex")
                .join("skills")
                .join("pokecompanion")
                .join("SKILL.md"),
        ),
        "gemini" => Some(
            home.join(".gemini")
                .join("skills")
                .join("pokecompanion")
                .join("SKILL.md"),
        ),
        _ => None,
    }
}

pub fn gemini_command_path_in(home: &Path) -> PathBuf {
    home.join(".gemini")
        .join("commands")
        .join("pokecompanion.toml")
}

pub fn render_agy_hooks_json_for_os(target_os: &str) -> &'static str {
    if target_os == "windows" {
        AGY_HOOKS_JSON_WINDOWS
    } else {
        AGY_HOOKS_JSON_UNIX
    }
}

pub fn detect_installed_providers_in(home: &Path) -> Vec<&'static str> {
    let mut out = Vec::new();
    let is_real_home = dirs::home_dir().is_some_and(|h| h == home);

    let agy_detected = home.join(".gemini").join("config").exists()
        || home.join(".gemini").join("antigravity").exists()
        || (is_real_home
            && cfg!(target_os = "macos")
            && Path::new("/Applications/Antigravity.app").exists());
    if agy_detected {
        out.push("agy");
    }

    if home.join(".claude").exists() {
        out.push("claude");
    }

    let codex_detected = home.join(".codex").exists()
        || (is_real_home
            && cfg!(target_os = "macos")
            && Path::new("/Applications/Codex.app").exists());
    if codex_detected {
        out.push("codex");
    }

    if home.join(".gemini").join("settings.json").exists()
        || home.join(".gemini").join("tmp").exists()
        || home.join(".gemini").join("commands").exists()
    {
        out.push("gemini");
    }

    out
}

pub(crate) struct ExistingFile {
    pub(crate) bytes: Vec<u8>,
    pub(crate) perms: fs::Permissions,
}

pub fn render_shell_init(shell: ShellKind) -> String {
    match shell {
        ShellKind::Zsh | ShellKind::Bash => [
            "# poke-cli-wrapper optional shell wrappers (guards against nested wrapping via POKE_WRAPPED)",
            "# Add to ~/.zshrc or ~/.bashrc:  eval \"$(poke init zsh)\"",
            "claude() { if [ -n \"${POKE_WRAPPED:-}\" ]; then command claude \"$@\"; else command poke claude \"$@\"; fi; }",
            "codex()  { if [ -n \"${POKE_WRAPPED:-}\" ]; then command codex \"$@\"; else command poke codex \"$@\"; fi; }",
            "agy()    { if [ -n \"${POKE_WRAPPED:-}\" ]; then command agy \"$@\"; else command poke agy \"$@\"; fi; }",
            "gemini() { if [ -n \"${POKE_WRAPPED:-}\" ]; then command gemini \"$@\"; else command poke gemini \"$@\"; fi; }",
        ]
        .join("\n"),
        ShellKind::Fish => [
            "# poke-cli-wrapper optional shell wrappers (guards against nested wrapping via POKE_WRAPPED)",
            "# Add to ~/.config/fish/config.fish:  poke init fish | source",
            "function claude; if set -q POKE_WRAPPED; command claude $argv; else; command poke claude $argv; end; end",
            "function codex;  if set -q POKE_WRAPPED; command codex $argv; else; command poke codex $argv; end; end",
            "function agy;    if set -q POKE_WRAPPED; command agy $argv; else; command poke agy $argv; end; end",
            "function gemini; if set -q POKE_WRAPPED; command gemini $argv; else; command poke gemini $argv; end; end",
        ]
        .join("\n"),
    }
}

/// Resolve a `poke hook-emit` invocation into a `(TaskSignalKind, summary)` pair.
///
/// For Codex `notify` callbacks, Codex appends a JSON notification payload as a single
/// positional argument. We validate the event `type` field (`"agent-turn-complete"`),
/// discard all prompt/message contents, and ignore unrelated or malformed notifications
/// without printing or storing payload contents. Manual calls (no payload) and non-Codex
/// providers keep existing compatibility.
pub fn resolve_hook_emit_signal(
    provider: &str,
    event: &str,
    detail: Option<&str>,
    payload: Option<&str>,
) -> Option<(TaskSignalKind, String)> {
    resolve_hook_emit_event(provider, event, detail, payload).map(|ev| (ev.kind, ev.summary))
}

pub fn resolve_hook_emit_event(
    provider: &str,
    event: &str,
    detail: Option<&str>,
    payload: Option<&str>,
) -> Option<crate::signals::SignalEvent> {
    resolve_hook_emit_with_context(provider, event, detail, payload, None, None, None)
}

/// Resolves a `poke hook-emit` invocation into a `SignalEvent` with strictly privacy-safe
/// `summary` (never storing prompts into `save.db`) plus an ephemeral `task_update` extracted
/// from Codex notify JSON, Claude/Gemini stdin hook JSON, or current working directory.
pub fn resolve_hook_emit_with_context(
    provider: &str,
    event: &str,
    detail: Option<&str>,
    payload: Option<&str>,
    stdin_payload: Option<&str>,
    cwd: Option<&Path>,
    custom_ticket_pattern: Option<&str>,
) -> Option<crate::signals::SignalEvent> {
    use crate::signals::log_tail::{hash_hex, normalize_provider_key};
    use crate::signals::task_context::{
        TaskPhase, TaskUpdate, classify_snag, classify_tool_call, extract_ticket, extract_topic,
        redact_secrets, sanitize_commit_subject, unwrap_user_prompt,
    };
    use crate::signals::{SignalEvent, SignalSource};

    let summary = detail
        .map(redact_secrets)
        .unwrap_or_else(|| format!("{provider} {event} event"));

    let mut extracted_event_id: Option<String> = None;
    let mut extracted_session_id: Option<String> = None;
    let mut extracted_ticket: Option<String> = None;
    let mut extracted_topic: Option<String> = None;
    let mut extracted_action = None;
    let mut extracted_snag: Option<String> = None;
    let mut extracted_cwd: Option<PathBuf> = cwd.map(Path::to_path_buf);

    let json_source = payload.or(stdin_payload);

    if let Some(raw_payload) = json_source
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw_payload)
    {
        if provider.eq_ignore_ascii_case("codex") && payload.is_some() {
            let event_type = map.get("type")?.as_str()?;
            if event_type != "agent-turn-complete" {
                return None;
            }
        }
        extracted_event_id = ["turn-id", "turn_id", "uuid", "event_id", "message_id", "id"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str).map(str::to_string));
        extracted_session_id = ["thread-id", "thread_id", "session_id", "sessionId", "conversation_id"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str).map(str::to_string));

        if let Some(c) = map.get("cwd").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            extracted_cwd = Some(PathBuf::from(c));
        }

        // Ephemeral prompt ticket/topic extraction (never written to save.db or stdout/stderr)
        let raw_prompt = ["prompt", "user_prompt"]
            .iter()
            .find_map(|k| {
                map.get(*k)
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string)
            })
            .or_else(|| {
                ["input-messages", "input_messages"]
                    .iter()
                    .find_map(|k| map.get(*k).and_then(Value::as_array))
                    .and_then(|arr| arr.iter().rev().find_map(Value::as_str))
                    .map(str::to_string)
            });
        if let Some(p) = raw_prompt {
            let unwrapped = unwrap_user_prompt(&p);
            let redacted = redact_secrets(&unwrapped);
            extracted_ticket = extract_ticket(&redacted, custom_ticket_pattern);
            extracted_topic = extract_topic(&redacted, extracted_ticket.as_deref());
        }

        // Tool info (Claude Code PostToolUse / Gemini AfterTool stdin JSON)
        if let Some(tool_name) = map
            .get("tool_name")
            .and_then(Value::as_str)
            .or_else(|| map.get("toolName").and_then(Value::as_str))
        {
            let tool_input = map
                .get("tool_input")
                .filter(|v| !v.is_null())
                .or_else(|| map.get("toolInput").filter(|v| !v.is_null()));
            let (act, path_hint) = classify_tool_call(tool_name, tool_input, None);
            extracted_action = Some(act);
            if extracted_cwd.is_none() {
                extracted_cwd = path_hint;
            }
        }

        // Tool error / snag detection in hook payload (both Claude snake_case and Gemini camelCase)
        let tool_resp_obj = map
            .get("tool_response")
            .and_then(Value::as_object)
            .or_else(|| map.get("toolResponse").and_then(Value::as_object));
        let resp_error = tool_resp_obj.is_some_and(object_indicates_hook_error)
            || object_indicates_hook_error(&map);
        if resp_error {
            let err_txt = tool_resp_obj
                .and_then(extract_hook_error_text)
                .or_else(|| extract_hook_error_text(&map))
                .unwrap_or("");
            extracted_snag = Some(classify_snag(err_txt));
        }
    } else if provider.eq_ignore_ascii_case("codex") && payload.is_some() {
        // Malformed Codex notify JSON payload must be ignored.
        return None;
    }

    let kind = if provider.eq_ignore_ascii_case("codex") && payload.is_some() {
        TaskSignalKind::AiTurn
    } else {
        match event {
            "tool" => TaskSignalKind::ToolBurst,
            "commit" => TaskSignalKind::GitCommit,
            _ => TaskSignalKind::AiTurn,
        }
    };

    let norm_prov = normalize_provider_key(provider);
    let event_key = extracted_event_id
        .map(|id| format!("evt:{norm_prov}:{}:{}", kind.key(), hash_hex(&id)));
    let session_key = extracted_session_id
        .map(|sid| format!("{norm_prov}:{}", hash_hex(&sid)));

    let phase = if extracted_snag.is_some() || event == "snag" {
        TaskPhase::HitSnag
    } else if event == "prompt" {
        TaskPhase::Starting
    } else {
        match kind {
            TaskSignalKind::ToolBurst => TaskPhase::Doing,
            TaskSignalKind::GitCommit => TaskPhase::Committed,
            _ => TaskPhase::Finished,
        }
    };

    let commit_subject = if phase == TaskPhase::Committed {
        detail.and_then(|d| {
            let redacted = redact_secrets(d);
            if extracted_ticket.is_none() {
                extracted_ticket = extract_ticket(&redacted, custom_ticket_pattern);
            }
            sanitize_commit_subject(&redacted, extracted_ticket.as_deref())
        })
    } else {
        None
    };

    let task_update = Some(TaskUpdate {
        provider: provider.to_string(),
        session_key: session_key.clone(),
        phase,
        ticket: extracted_ticket,
        topic: extracted_topic,
        action: extracted_action,
        snag: extracted_snag,
        commit_subject,
        cwd_hint: extracted_cwd,
    });

    Some(SignalEvent {
        provider: provider.to_string(),
        kind,
        summary,
        source: SignalSource::Hook,
        event_key,
        session_key,
        task_update,
    })
}

pub fn print_hooks_status() -> Result<()> {
    let home = dirs::home_dir().context("Unable to find home directory")?;
    print_hooks_status_in(&home)
}

pub fn is_hook_installed(provider: &str) -> bool {
    let Some(home) = dirs::home_dir() else {
        return false;
    };
    is_hook_installed_in(&home, provider)
}

pub fn codex_hook_state_in(home: &Path) -> CodexHookState {
    let path = home.join(".codex").join("config.toml");
    let Ok(raw) = fs::read_to_string(&path) else {
        return CodexHookState::NotInstalled;
    };
    let Ok(doc) = raw.parse::<DocumentMut>() else {
        return CodexHookState::InvalidConfig;
    };
    if let Some(root_notify) = doc.get("notify") {
        if is_current_codex_notify(root_notify) {
            return CodexHookState::Installed;
        }
        if is_owned_codex_notify(root_notify) {
            return CodexHookState::LegacyInstalled;
        }
        return CodexHookState::CustomNotify;
    }
    if table_has_misplaced_owned_notify(doc.as_table(), true) {
        return CodexHookState::Misplaced;
    }
    CodexHookState::NotInstalled
}

pub fn is_agy_plugin_installed_in(home: &Path) -> bool {
    let dir = agy_plugin_dir_in(home);
    let plugin_ok = dir.join("plugin.json").is_file();
    let hooks_ok = fs::read_to_string(dir.join("hooks.json"))
        .map(|s| s.contains(AGY_HOOK_NAME))
        .unwrap_or(false);
    let skill_ok = dir
        .join("skills")
        .join("pokecompanion")
        .join("SKILL.md")
        .is_file();
    plugin_ok && hooks_ok && skill_ok
}

pub fn is_skill_installed_in(home: &Path, provider: &str) -> bool {
    let Some(norm) = normalize_integration_provider(provider) else {
        return false;
    };
    let skill_ok = skill_path_in(home, norm).is_some_and(|p| p.is_file());
    match norm {
        "gemini" => skill_ok && gemini_command_path_in(home).is_file(),
        _ => skill_ok,
    }
}

pub fn integration_status_in(home: &Path, provider: &str) -> ProviderIntegrationStatus {
    let Some(norm) = normalize_integration_provider(provider) else {
        return ProviderIntegrationStatus {
            hook_installed: false,
            skill_installed: false,
        };
    };
    ProviderIntegrationStatus {
        hook_installed: is_hook_installed_in(home, norm),
        skill_installed: is_skill_installed_in(home, norm),
    }
}

pub fn integration_status(provider: &str) -> ProviderIntegrationStatus {
    let Some(home) = dirs::home_dir() else {
        return ProviderIntegrationStatus {
            hook_installed: false,
            skill_installed: false,
        };
    };
    integration_status_in(&home, provider)
}

pub fn is_hook_installed_in(home: &Path, provider: &str) -> bool {
    match normalize_integration_provider(provider) {
        Some("agy") => {
            let plugin_dir = agy_plugin_dir_in(home);
            let plugin_ok = plugin_dir.join("plugin.json").is_file();
            let hooks_ok = fs::read_to_string(plugin_dir.join("hooks.json"))
                .map(|s| s.contains(AGY_HOOK_NAME))
                .unwrap_or(false);
            plugin_ok && hooks_ok
        }
        Some("claude") => is_json_hook_installed(
            &home.join(".claude").join("settings.json"),
            CLAUDE_HOOK_EVENTS,
        ),
        Some("codex") => codex_hook_state_in(home) == CodexHookState::Installed,
        Some("gemini") => is_json_hook_installed(
            &home.join(".gemini").join("settings.json"),
            GEMINI_HOOK_EVENTS,
        ),
        _ => false,
    }
}

pub fn print_hooks_status_in(home: &Path) -> Result<()> {
    let agy_dir = agy_plugin_dir_in(home);
    let claude_path = home.join(".claude").join("settings.json");
    let codex_path = home.join(".codex").join("config.toml");
    let gemini_path = home.join(".gemini").join("settings.json");

    let agy_st = integration_status_in(home, "agy");
    let claude_st = integration_status_in(home, "claude");
    let codex_state = codex_hook_state_in(home);
    let codex_skill = is_skill_installed_in(home, "codex");
    let gemini_st = integration_status_in(home, "gemini");

    let fmt_status = |st: ProviderIntegrationStatus| match (st.hook_installed, st.skill_installed) {
        (true, true) => "INSTALLED (auto-launch hook + /pokecompanion)",
        (true, false) => "partial (hook only — run `poke integrations install` to add /pokecompanion)",
        (false, true) => "partial (/pokecompanion only — run `poke integrations install` to add hook)",
        (false, false) => "not installed",
    };

    let codex_label = match (codex_state, codex_skill) {
        (CodexHookState::Installed, true) => "INSTALLED (notify hook + /pokecompanion)",
        (CodexHookState::Installed, false) => {
            "partial (notify hook only — run `poke integrations install codex` to add /pokecompanion)"
        }
        (CodexHookState::LegacyInstalled, _) => {
            "OUTDATED (legacy notify hook — run `poke integrations install codex` to upgrade)"
        }
        (CodexHookState::Misplaced, _) => {
            "MISPLACED in subtable (run `poke integrations install codex` to repair)"
        }
        (CodexHookState::CustomNotify, true) => {
            "INSTALLED (/pokecompanion skill; custom notify preserved)"
        }
        (CodexHookState::CustomNotify, false) => "not installed (custom notify configured)",
        (CodexHookState::InvalidConfig, _) => "invalid TOML (refusing to modify)",
        (CodexHookState::NotInstalled, true) => {
            "partial (/pokecompanion only — run `poke integrations install codex` to add notify)"
        }
        (CodexHookState::NotInstalled, false) => "not installed",
    };

    println!(
        "poke AI tool integrations (auto-launch hooks + /pokecompanion skill/plugin; passive log tailing always works):"
    );
    println!("  agy    : {} ({})", fmt_status(agy_st), agy_dir.display());
    println!(
        "  claude : {} ({})",
        fmt_status(claude_st),
        claude_path.display()
    );
    println!("  codex  : {} ({})", codex_label, codex_path.display());
    println!(
        "  gemini : {} ({})",
        fmt_status(gemini_st),
        gemini_path.display()
    );
    Ok(())
}

pub fn install_hooks(provider: Option<&str>) -> Result<()> {
    let home = dirs::home_dir().context("Unable to find home directory")?;
    install_hooks_in(&home, provider)
}

pub fn install_integrations(provider: Option<&str>) -> Result<()> {
    install_hooks(provider)
}

pub fn install_integrations_in(home: &Path, provider: Option<&str>) -> Result<()> {
    install_hooks_in(home, provider)
}

pub fn install_hooks_in(home: &Path, provider: Option<&str>) -> Result<()> {
    let targets: Vec<&str> = match provider {
        Some(p) => match normalize_integration_provider(p) {
            Some(norm) => vec![norm],
            None => {
                println!(
                    "Unknown provider '{p}' (supported: agy, claude, codex, gemini)."
                );
                return Ok(());
            }
        },
        None => {
            let detected = detect_installed_providers_in(home);
            if detected.is_empty() {
                println!(
                    "No supported AI tool directories detected under {}. Pass a provider explicitly: agy, claude, codex, or gemini.",
                    home.display()
                );
                return Ok(());
            }
            detected
        }
    };

    for p in targets {
        match p {
            "agy" => {
                let (plugin_dir, changed) = install_agy_plugin_in(home)?;
                if changed {
                    println!(
                        "Installed Antigravity plugin (SessionStart auto-launch + /pokecompanion) in {}.",
                        plugin_dir.display()
                    );
                } else {
                    println!(
                        "Antigravity plugin is already up to date in {}.",
                        plugin_dir.display()
                    );
                }
            }
            "claude" => {
                let (path, changed) = install_json_hooks(
                    &home.join(".claude").join("settings.json"),
                    CLAUDE_HOOK_EVENTS,
                )?;
                let (skill_path, skill_changed) = install_skill_file_in(home, "claude")?;
                if changed {
                    println!(
                        "Installed Claude Code hooks (SessionStart + Stop + PostToolUse) in {} (backup saved to .json.poke.bak).",
                        path.display()
                    );
                } else {
                    println!("Claude Code hooks are already installed in {}.", path.display());
                }
                if skill_changed {
                    println!(
                        "Installed Claude Code /pokecompanion skill in {}.",
                        skill_path.display()
                    );
                }
            }
            "gemini" => {
                let (path, changed) = install_json_hooks(
                    &home.join(".gemini").join("settings.json"),
                    GEMINI_HOOK_EVENTS,
                )?;
                let (skill_path, skill_changed) = install_skill_file_in(home, "gemini")?;
                let (cmd_path, cmd_changed) = install_gemini_command_in(home)?;
                if changed {
                    println!(
                        "Installed Gemini CLI hooks (SessionStart + AfterAgent + AfterTool) in {} (backup saved to .json.poke.bak).",
                        path.display()
                    );
                } else {
                    println!("Gemini CLI hooks are already installed in {}.", path.display());
                }
                if skill_changed {
                    println!(
                        "Installed Gemini CLI /pokecompanion skill in {}.",
                        skill_path.display()
                    );
                }
                if cmd_changed {
                    println!(
                        "Installed Gemini CLI /pokecompanion command in {}.",
                        cmd_path.display()
                    );
                }
            }
            "codex" => {
                let (path, outcome) =
                    install_codex_hook(&home.join(".codex").join("config.toml"))?;
                let (skill_path, skill_changed) = install_skill_file_in(home, "codex")?;
                match outcome {
                    CodexInstallOutcome::Installed => {
                        println!(
                            "Installed Codex CLI notify hook in {} (backup saved to .toml.poke.bak).",
                            path.display()
                        );
                    }
                    CodexInstallOutcome::RepairedMisplaced => {
                        println!(
                            "Repaired misplaced Codex CLI notify hook to root table in {} (backup saved to .toml.poke.bak).",
                            path.display()
                        );
                    }
                    CodexInstallOutcome::UpgradedLegacy => {
                        println!(
                            "Upgraded Codex CLI notify hook with auto-launch in {} (backup saved to .toml.poke.bak).",
                            path.display()
                        );
                    }
                    CodexInstallOutcome::AlreadyInstalled => {
                        println!(
                            "Codex CLI notify hook is already installed at root in {}.",
                            path.display()
                        );
                    }
                    CodexInstallOutcome::SkippedCustomNotify => {
                        println!(
                            "Codex config {} already defines a custom `notify` entry; skipped to avoid overwriting (passive session log tailing remains active).",
                            path.display()
                        );
                    }
                }
                if skill_changed {
                    println!(
                        "Installed Codex /pokecompanion skill in {}.",
                        skill_path.display()
                    );
                }
            }
            other => {
                println!("Unknown provider '{other}' (supported: agy, claude, codex, gemini).");
            }
        }
    }
    Ok(())
}

pub fn uninstall_hooks(provider: Option<&str>) -> Result<()> {
    let home = dirs::home_dir().context("Unable to find home directory")?;
    uninstall_hooks_in(&home, provider)
}

pub fn uninstall_integrations(provider: Option<&str>) -> Result<()> {
    uninstall_hooks(provider)
}

pub fn uninstall_integrations_in(home: &Path, provider: Option<&str>) -> Result<()> {
    uninstall_hooks_in(home, provider)
}

pub fn uninstall_hooks_in(home: &Path, provider: Option<&str>) -> Result<()> {
    let targets: Vec<&str> = match provider {
        Some(p) => match normalize_integration_provider(p) {
            Some(norm) => vec![norm],
            None => {
                println!("{p}: no global integration files managed by poke.");
                return Ok(());
            }
        },
        None => vec!["agy", "claude", "codex", "gemini"],
    };
    for p in targets {
        match p {
            "agy" => {
                uninstall_agy_plugin_in(home)?;
            }
            "claude" => {
                uninstall_json_hooks(
                    &home.join(".claude").join("settings.json"),
                    CLAUDE_HOOK_EVENTS,
                )?;
                uninstall_skill_file_in(home, "claude")?;
            }
            "gemini" => {
                uninstall_json_hooks(
                    &home.join(".gemini").join("settings.json"),
                    GEMINI_HOOK_EVENTS,
                )?;
                uninstall_skill_file_in(home, "gemini")?;
                uninstall_gemini_command_in(home)?;
            }
            "codex" => {
                uninstall_codex_hook(&home.join(".codex").join("config.toml"))?;
                uninstall_skill_file_in(home, "codex")?;
            }
            _ => {
                println!("{p}: no global integration files managed by poke.");
            }
        }
    }
    Ok(())
}

fn write_managed_asset(path: &Path, content: &[u8]) -> Result<bool> {
    let existing = read_existing_file(path)?;
    write_config_atomically(path, existing.as_ref(), content, None)
}

fn remove_if_empty_dir(dir: &Path) {
    if let Ok(mut entries) = fs::read_dir(dir)
        && entries.next().is_none()
    {
        let _ = fs::remove_dir(dir);
    }
}

fn install_agy_plugin_in(home: &Path) -> Result<(PathBuf, bool)> {
    let plugin_dir = agy_plugin_dir_in(home);
    let target_os = if cfg!(target_os = "windows") {
        "windows"
    } else {
        "macos"
    };
    let hooks_json = render_agy_hooks_json_for_os(target_os);

    let mut changed = false;
    changed |= write_managed_asset(&plugin_dir.join("plugin.json"), AGY_PLUGIN_JSON.as_bytes())?;
    changed |= write_managed_asset(&plugin_dir.join("hooks.json"), hooks_json.as_bytes())?;
    changed |= write_managed_asset(
        &plugin_dir.join("assets").join("logo.svg"),
        AGY_LOGO_SVG.as_bytes(),
    )?;
    changed |= write_managed_asset(&plugin_dir.join("README.md"), AGY_README_MD.as_bytes())?;
    changed |= write_managed_asset(
        &plugin_dir
            .join("skills")
            .join("pokecompanion")
            .join("SKILL.md"),
        POKECOMPANION_SKILL_MD.as_bytes(),
    )?;
    Ok((plugin_dir, changed))
}

fn uninstall_agy_plugin_in(home: &Path) -> Result<()> {
    let plugin_dir = agy_plugin_dir_in(home);
    if !plugin_dir.exists() && plugin_dir.symlink_metadata().is_err() {
        return Ok(());
    }
    let managed_files = [
        plugin_dir.join("plugin.json"),
        plugin_dir.join("hooks.json"),
        plugin_dir.join("README.md"),
        plugin_dir.join("assets").join("logo.svg"),
        plugin_dir
            .join("skills")
            .join("pokecompanion")
            .join("SKILL.md"),
    ];
    let mut removed_any = false;
    for file in &managed_files {
        if file.symlink_metadata().is_ok() {
            fs::remove_file(file)
                .with_context(|| format!("Failed to remove {}", file.display()))?;
            removed_any = true;
        }
    }
    remove_if_empty_dir(&plugin_dir.join("assets"));
    remove_if_empty_dir(&plugin_dir.join("skills").join("pokecompanion"));
    remove_if_empty_dir(&plugin_dir.join("skills"));
    remove_if_empty_dir(&plugin_dir);
    if removed_any {
        println!(
            "Removed Antigravity plugin from {}.",
            plugin_dir.display()
        );
    }
    Ok(())
}

fn install_skill_file_in(home: &Path, provider: &str) -> Result<(PathBuf, bool)> {
    let path = skill_path_in(home, provider)
        .ok_or_else(|| anyhow!("Unsupported skill provider: {provider}"))?;
    let changed = write_managed_asset(&path, POKECOMPANION_SKILL_MD.as_bytes())?;
    Ok((path, changed))
}

fn uninstall_skill_file_in(home: &Path, provider: &str) -> Result<()> {
    let Some(path) = skill_path_in(home, provider) else {
        return Ok(());
    };
    if path.symlink_metadata().is_ok() {
        fs::remove_file(&path)
            .with_context(|| format!("Failed to remove {}", path.display()))?;
        if let Some(parent) = path.parent() {
            remove_if_empty_dir(parent);
        }
        println!("Removed /pokecompanion skill from {}.", path.display());
    }
    Ok(())
}

fn install_gemini_command_in(home: &Path) -> Result<(PathBuf, bool)> {
    let path = gemini_command_path_in(home);
    let changed = write_managed_asset(&path, GEMINI_COMMAND_TOML.as_bytes())?;
    Ok((path, changed))
}

fn uninstall_gemini_command_in(home: &Path) -> Result<()> {
    let path = gemini_command_path_in(home);
    if path.symlink_metadata().is_ok() {
        fs::remove_file(&path)
            .with_context(|| format!("Failed to remove {}", path.display()))?;
        if let Some(parent) = path.parent() {
            remove_if_empty_dir(parent);
        }
        println!("Removed Gemini CLI /pokecompanion command from {}.", path.display());
    }
    Ok(())
}

pub fn has_marker(path: &Path, needle: &str) -> bool {
    fs::read_to_string(path)
        .map(|s| s.contains(needle))
        .unwrap_or(false)
}

fn read_existing_file(path: &Path) -> Result<Option<ExistingFile>> {
    if !path.exists() {
        return Ok(None);
    }
    let meta = fs::metadata(path)
        .with_context(|| format!("Failed to read metadata for {}", path.display()))?;
    let bytes =
        fs::read(path).with_context(|| format!("Failed to read {}", path.display()))?;
    Ok(Some(ExistingFile {
        bytes,
        perms: meta.permissions(),
    }))
}

fn create_unique_temp_file(path: &Path) -> Result<(PathBuf, fs::File)> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("Target path has no parent directory: {}", path.display()))?;
    fs::create_dir_all(parent)
        .with_context(|| format!("Failed to create directory {}", parent.display()))?;

    let base_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let pid = std::process::id();

    for _ in 0..64 {
        let nonce = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{base_name}.poke.tmp.{pid}.{nonce}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("Failed to create temporary file near {}", path.display())
                });
            }
        }
    }
    bail!(
        "Unable to allocate a unique temporary file near {}",
        path.display()
    );
}

fn ensure_no_concurrent_edit(path: &Path, existing: Option<&ExistingFile>) -> Result<()> {
    match existing {
        Some(orig) => {
            let current = fs::read(path).with_context(|| {
                format!(
                    "Concurrent edit detected: {} could no longer be read",
                    path.display()
                )
            })?;
            if current != orig.bytes {
                bail!(
                    "Concurrent modification detected on {}; aborting write to preserve external changes",
                    path.display()
                );
            }
        }
        None => {
            if path.exists() {
                bail!(
                    "Concurrent creation detected on {}; aborting write to preserve external changes",
                    path.display()
                );
            }
        }
    }
    Ok(())
}

fn write_config_atomically(
    path: &Path,
    existing: Option<&ExistingFile>,
    new_bytes: &[u8],
    backup_ext: Option<&str>,
) -> Result<bool> {
    write_config_atomically_with_hook(path, existing, new_bytes, backup_ext, || Ok(()))
}

fn resolve_write_target(path: &Path) -> Result<PathBuf> {
    let Ok(sym_meta) = fs::symlink_metadata(path) else {
        return Ok(path.to_path_buf());
    };
    if !sym_meta.file_type().is_symlink() {
        return Ok(path.to_path_buf());
    }
    if let Ok(canon) = fs::canonicalize(path) {
        return Ok(canon);
    }
    // Dangling symlink (target doesn't exist yet): resolve relative to symlink parent so
    // dotfile managers (Stow/Chezmoi/Nix) keep their symlink intact.
    let mut cur = path.to_path_buf();
    for _ in 0..16 {
        match fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => {
                let link_target = fs::read_link(&cur).with_context(|| {
                    format!("Failed to read symlink target for {}", cur.display())
                })?;
                cur = if link_target.is_absolute() {
                    link_target
                } else {
                    cur.parent()
                        .unwrap_or_else(|| Path::new("."))
                        .join(link_target)
                };
            }
            _ => break,
        }
    }
    if fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink()) {
        bail!("Symlink loop detected at {}", path.display());
    }
    Ok(cur)
}

fn remove_temp_file_force(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                perms.set_mode(perms.mode() | 0o200);
            }
            #[cfg(not(unix))]
            #[allow(clippy::permissions_set_readonly_false)]
            {
                perms.set_readonly(false);
            }
            let _ = fs::set_permissions(path, perms);
        }
    }
    let _ = fs::remove_file(path);
}

fn is_non_empty_error_value(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(n) => n.as_i64() != Some(0),
    }
}

fn object_indicates_hook_error(obj: &serde_json::Map<String, Value>) -> bool {
    obj.get("is_error").and_then(Value::as_bool) == Some(true)
        || obj.get("isError").and_then(Value::as_bool) == Some(true)
        || obj
            .get("exit_code")
            .and_then(Value::as_i64)
            .is_some_and(|c| c != 0)
        || obj
            .get("exitCode")
            .and_then(Value::as_i64)
            .is_some_and(|c| c != 0)
        || obj.get("status").and_then(Value::as_str).is_some_and(|s| {
            s.eq_ignore_ascii_case("error") || s.eq_ignore_ascii_case("failed")
        })
        || obj.get("error").is_some_and(is_non_empty_error_value)
}

fn extract_hook_error_text(obj: &serde_json::Map<String, Value>) -> Option<&str> {
    for key in ["stderr", "error", "content", "output", "message"] {
        if let Some(val) = obj.get(key) {
            if let Some(s) = val.as_str().filter(|s| !s.trim().is_empty()) {
                return Some(s);
            }
            if let Some(msg) = val.as_object().and_then(|o| {
                ["message", "text"].iter().find_map(|k| {
                    o.get(*k)
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                })
            }) {
                return Some(msg);
            }
        }
    }
    None
}

/// Internal write helper with a seam before final replacement so tests can exercise
/// concurrent-modification detection deterministically.
pub(crate) fn write_config_atomically_with_hook<F>(
    path: &Path,
    existing: Option<&ExistingFile>,
    new_bytes: &[u8],
    backup_ext: Option<&str>,
    before_replace: F,
) -> Result<bool>
where
    F: FnOnce() -> Result<()>,
{
    if let Some(orig) = existing
        && orig.bytes == new_bytes
    {
        return Ok(false);
    }

    let target = resolve_write_target(path)?;

    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create directory {}", parent.display()))?;
    }

    if let (Some(orig), Some(ext)) = (existing, backup_ext) {
        let backup = target.with_extension(ext);
        if !backup.exists() {
            let (tmp_bak, mut bak_file) = create_unique_temp_file(&backup)?;
            let bak_res = (|| -> Result<()> {
                bak_file.write_all(&orig.bytes)?;
                bak_file.sync_all()?;
                drop(bak_file);
                fs::set_permissions(&tmp_bak, orig.perms.clone())?;
                fs::rename(&tmp_bak, &backup)?;
                Ok(())
            })();
            if let Err(e) = bak_res {
                remove_temp_file_force(&tmp_bak);
                return Err(e)
                    .with_context(|| format!("Failed to write backup {}", backup.display()));
            }
        }
    }

    let (tmp_path, mut tmp_file) = create_unique_temp_file(&target)?;
    let write_res = (|| -> Result<()> {
        tmp_file.write_all(new_bytes)?;
        tmp_file.sync_all()?;
        drop(tmp_file);
        if let Some(orig) = existing {
            fs::set_permissions(&tmp_path, orig.perms.clone())?;
        }
        before_replace()?;
        ensure_no_concurrent_edit(&target, existing)?;
        fs::rename(&tmp_path, &target)
            .with_context(|| format!("Failed to replace {}", target.display()))?;
        Ok(())
    })();

    if let Err(e) = write_res {
        remove_temp_file_force(&tmp_path);
        return Err(e);
    }
    Ok(true)
}

fn is_exact_command_obj(item: &Value, cmd: &str) -> bool {
    item.as_object()
        .and_then(|obj| obj.get("command"))
        .and_then(|v| v.as_str())
        == Some(cmd)
}

fn item_command_matches(item: &Value, predicate: &impl Fn(&str) -> bool) -> bool {
    item.as_object()
        .and_then(|obj| obj.get("command"))
        .and_then(|v| v.as_str())
        .is_some_and(predicate)
}

fn remove_matching_commands(arr: &mut Vec<Value>, predicate: impl Fn(&str) -> bool) -> bool {
    let mut changed = false;
    let mut next_arr = Vec::with_capacity(arr.len());
    for mut entry in arr.drain(..) {
        if item_command_matches(&entry, &predicate) {
            changed = true;
            continue;
        }
        let mut drop_entry = false;
        if let Some(inner) = entry
            .as_object_mut()
            .and_then(|obj| obj.get_mut("hooks"))
            .and_then(|v| v.as_array_mut())
        {
            let before = inner.len();
            inner.retain(|h| !item_command_matches(h, &predicate));
            if inner.len() != before {
                changed = true;
                if inner.is_empty() {
                    drop_entry = true;
                }
            }
        }
        if !drop_entry {
            next_arr.push(entry);
        }
    }
    *arr = next_arr;
    changed
}

fn event_array_has_command(arr: &[Value], cmd: &str) -> bool {
    arr.iter().any(|entry| {
        if is_exact_command_obj(entry, cmd) {
            return true;
        }
        entry
            .as_object()
            .and_then(|obj| obj.get("hooks"))
            .and_then(|v| v.as_array())
            .is_some_and(|inner| inner.iter().any(|h| is_exact_command_obj(h, cmd)))
    })
}

fn is_json_hook_installed(path: &Path, events: &[JsonHookSpec]) -> bool {
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(root) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    let Some(hooks) = root.as_object().and_then(|o| o.get("hooks")).and_then(|h| h.as_object())
    else {
        return false;
    };
    events.iter().all(|spec| {
        hooks
            .get(spec.event)
            .and_then(|v| v.as_array())
            .is_some_and(|arr| event_array_has_command(arr, spec.cmd))
    })
}

fn parse_json_root(path: &Path, existing: Option<&ExistingFile>) -> Result<Value> {
    match existing {
        Some(orig) => {
            let raw = std::str::from_utf8(&orig.bytes).with_context(|| {
                format!("Malformed UTF-8 in {}; refusing to modify", path.display())
            })?;
            let root: Value = serde_json::from_str(raw).with_context(|| {
                format!("Malformed JSON in {}; refusing to modify", path.display())
            })?;
            if !root.is_object() {
                bail!(
                    "Unexpected JSON shape in {}: expected a top-level object",
                    path.display()
                );
            }
            Ok(root)
        }
        None => Ok(json!({})),
    }
}

fn install_json_hooks(path: &Path, events: &[JsonHookSpec]) -> Result<(PathBuf, bool)> {
    let existing = read_existing_file(path)?;
    let mut root = parse_json_root(path, existing.as_ref())?;

    let root_obj = root
        .as_object_mut()
        .ok_or_else(|| anyhow!("Expected top-level JSON object in {}", path.display()))?;

    let hooks_val = root_obj.entry("hooks").or_insert_with(|| json!({}));
    let hooks_obj = hooks_val.as_object_mut().ok_or_else(|| {
        anyhow!(
            "Unexpected JSON shape in {}: \"hooks\" must be an object",
            path.display()
        )
    })?;

    let mut changed = false;
    for spec in events {
        let ev_val = hooks_obj.entry(spec.event).or_insert_with(|| json!([]));
        let arr = ev_val.as_array_mut().ok_or_else(|| {
            anyhow!(
                "Unexpected JSON shape in {}: \"hooks.{}\" must be an array",
                path.display(),
                spec.event
            )
        })?;
        // Remove legacy poke commands before inserting the current command so upgrades
        // never produce duplicate hooks firing twice per event while keeping sibling hooks.
        if remove_matching_commands(arr, |c| spec.legacy_cmds.contains(&c)) {
            changed = true;
        }
        if !event_array_has_command(arr, spec.cmd) {
            arr.push(json!({
                "hooks": [
                    {
                        "type": "command",
                        "command": spec.cmd
                    }
                ]
            }));
            changed = true;
        }
    }

    if !changed && existing.is_some() {
        return Ok((path.to_path_buf(), false));
    }

    let rendered = serde_json::to_string_pretty(&root)
        .with_context(|| format!("Failed to serialize JSON for {}", path.display()))?;
    // Validate before writing
    let _: Value = serde_json::from_str(&rendered)
        .with_context(|| format!("Serialized JSON failed validation for {}", path.display()))?;

    let wrote = write_config_atomically(
        path,
        existing.as_ref(),
        rendered.as_bytes(),
        Some("json.poke.bak"),
    )?;
    Ok((path.to_path_buf(), wrote))
}

fn uninstall_json_hooks(path: &Path, events: &[JsonHookSpec]) -> Result<()> {
    let Some(existing) = read_existing_file(path)? else {
        return Ok(());
    };
    let mut root = parse_json_root(path, Some(&existing))?;

    let Some(hooks_val) = root.as_object_mut().and_then(|o| o.get_mut("hooks")) else {
        return Ok(());
    };
    let hooks_obj = hooks_val.as_object_mut().ok_or_else(|| {
        anyhow!(
            "Unexpected JSON shape in {}: \"hooks\" must be an object",
            path.display()
        )
    })?;

    let mut changed = false;
    for spec in events {
        let Some(ev_val) = hooks_obj.get_mut(spec.event) else {
            continue;
        };
        let arr = ev_val.as_array_mut().ok_or_else(|| {
            anyhow!(
                "Unexpected JSON shape in {}: \"hooks.{}\" must be an array",
                path.display(),
                spec.event
            )
        })?;

        if remove_matching_commands(arr, |c| c == spec.cmd || spec.legacy_cmds.contains(&c)) {
            changed = true;
        }
    }

    if !changed {
        return Ok(());
    }

    let rendered = serde_json::to_string_pretty(&root)
        .with_context(|| format!("Failed to serialize JSON for {}", path.display()))?;
    let _: Value = serde_json::from_str(&rendered)
        .with_context(|| format!("Serialized JSON failed validation for {}", path.display()))?;

    write_config_atomically(path, Some(&existing), rendered.as_bytes(), None)?;
    println!("Removed poke hooks from {}.", path.display());
    Ok(())
}

fn array_matches_cmd(arr: &Array, expected: &[&str]) -> bool {
    arr.len() == expected.len()
        && arr
            .iter()
            .zip(expected.iter())
            .all(|(val, exp)| val.as_str() == Some(*exp))
}

fn is_current_codex_notify(item: &Item) -> bool {
    item.as_value()
        .and_then(|v| v.as_array())
        .is_some_and(|arr| array_matches_cmd(arr, CODEX_NOTIFY_CMD))
}

fn is_owned_codex_notify(item: &Item) -> bool {
    item.as_value()
        .and_then(|v| v.as_array())
        .is_some_and(|arr| {
            array_matches_cmd(arr, CODEX_NOTIFY_CMD_UNIX)
                || array_matches_cmd(arr, CODEX_NOTIFY_CMD_WINDOWS)
                || array_matches_cmd(arr, CODEX_NOTIFY_CMD_LEGACY_6)
        })
}

fn table_has_misplaced_owned_notify(table: &Table, is_root: bool) -> bool {
    for (key, item) in table.iter() {
        if !is_root && key == "notify" && is_owned_codex_notify(item) {
            return true;
        }
        match item {
            Item::Table(sub) => {
                if table_has_misplaced_owned_notify(sub, false) {
                    return true;
                }
            }
            Item::ArrayOfTables(arr) => {
                for sub in arr.iter() {
                    if table_has_misplaced_owned_notify(sub, false) {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

fn remove_misplaced_owned_notify(table: &mut Table, is_root: bool) -> bool {
    let mut removed = false;
    if !is_root
        && table
            .get("notify")
            .is_some_and(is_owned_codex_notify)
    {
        table.remove("notify");
        removed = true;
    }

    let sub_keys: Vec<String> = table
        .iter()
        .filter_map(|(k, v)| match v {
            Item::Table(_) | Item::ArrayOfTables(_) => Some(k.to_string()),
            _ => None,
        })
        .collect();

    for key in sub_keys {
        if let Some(item) = table.get_mut(&key) {
            match item {
                Item::Table(sub) => {
                    if remove_misplaced_owned_notify(sub, false) {
                        removed = true;
                    }
                }
                Item::ArrayOfTables(arr) => {
                    for sub in arr.iter_mut() {
                        if remove_misplaced_owned_notify(sub, false) {
                            removed = true;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    removed
}

fn build_codex_notify_item() -> Item {
    let mut arr = Array::new();
    for &arg in CODEX_NOTIFY_CMD {
        arr.push(arg);
    }
    let mut val = TomlValue::Array(arr);
    val.decor_mut().set_suffix(CODEX_NOTIFY_MARKER);
    Item::Value(val)
}

fn parse_toml_doc(path: &Path, existing: Option<&ExistingFile>) -> Result<DocumentMut> {
    match existing {
        Some(orig) => {
            let raw = std::str::from_utf8(&orig.bytes).with_context(|| {
                format!("Malformed UTF-8 in {}; refusing to modify", path.display())
            })?;
            raw.parse::<DocumentMut>().with_context(|| {
                format!("Malformed TOML in {}; refusing to modify", path.display())
            })
        }
        None => Ok(DocumentMut::new()),
    }
}

fn verify_toml_root_notify(rendered: &str, expect_owned: bool, path: &Path) -> Result<()> {
    let parsed: toml::Value = toml::from_str(rendered).with_context(|| {
        format!(
            "Serialized TOML failed validation for {}",
            path.display()
        )
    })?;
    let root_notify = parsed.as_table().and_then(|t| t.get("notify"));
    if expect_owned {
        let matches = root_notify
            .and_then(|v| v.as_array())
            .is_some_and(|arr| {
                arr.len() == CODEX_NOTIFY_CMD.len()
                    && arr
                        .iter()
                        .zip(CODEX_NOTIFY_CMD.iter())
                        .all(|(v, exp)| v.as_str() == Some(*exp))
            });
        if !matches {
            bail!(
                "Serialized TOML for {} did not place owned `notify` in the root table",
                path.display()
            );
        }
    }
    Ok(())
}

fn install_codex_hook(path: &Path) -> Result<(PathBuf, CodexInstallOutcome)> {
    let existing = read_existing_file(path)?;
    let mut doc = parse_toml_doc(path, existing.as_ref())?;

    if let Some(root_notify) = doc.get("notify") {
        if !is_owned_codex_notify(root_notify) {
            return Ok((path.to_path_buf(), CodexInstallOutcome::SkippedCustomNotify));
        }
        let is_legacy = !is_current_codex_notify(root_notify);
        let repaired = remove_misplaced_owned_notify(doc.as_table_mut(), true);
        if !repaired && !is_legacy {
            return Ok((path.to_path_buf(), CodexInstallOutcome::AlreadyInstalled));
        }
        if is_legacy {
            doc.as_table_mut().insert("notify", build_codex_notify_item());
        }
        let rendered = normalize_trailing_newline(doc.to_string());
        verify_toml_root_notify(&rendered, true, path)?;
        write_config_atomically(
            path,
            existing.as_ref(),
            rendered.as_bytes(),
            Some("toml.poke.bak"),
        )?;
        let outcome = if is_legacy {
            CodexInstallOutcome::UpgradedLegacy
        } else {
            CodexInstallOutcome::RepairedMisplaced
        };
        return Ok((path.to_path_buf(), outcome));
    }

    let repaired = remove_misplaced_owned_notify(doc.as_table_mut(), true);

    // Insert `notify` into the root table. `toml_edit` emits root key-value items before any
    // `[section]` headers, keeping comments and table order intact while ensuring root scope.
    doc.as_table_mut().insert("notify", build_codex_notify_item());

    let rendered = normalize_trailing_newline(doc.to_string());
    verify_toml_root_notify(&rendered, true, path)?;

    write_config_atomically(
        path,
        existing.as_ref(),
        rendered.as_bytes(),
        Some("toml.poke.bak"),
    )?;

    let outcome = if repaired {
        CodexInstallOutcome::RepairedMisplaced
    } else {
        CodexInstallOutcome::Installed
    };
    Ok((path.to_path_buf(), outcome))
}

fn uninstall_codex_hook(path: &Path) -> Result<()> {
    let Some(existing) = read_existing_file(path)? else {
        return Ok(());
    };
    let mut doc = parse_toml_doc(path, Some(&existing))?;

    let mut changed = false;
    if doc.get("notify").is_some_and(is_owned_codex_notify) {
        doc.remove("notify");
        changed = true;
    }
    if remove_misplaced_owned_notify(doc.as_table_mut(), true) {
        changed = true;
    }

    if !changed {
        return Ok(());
    }

    let rendered = if doc.is_empty() && doc.to_string().trim().is_empty() {
        String::new()
    } else {
        normalize_trailing_newline(doc.to_string())
    };
    verify_toml_root_notify(&rendered, false, path)?;

    write_config_atomically(path, Some(&existing), rendered.as_bytes(), None)?;
    println!("Removed poke hooks from {}.", path.display());
    Ok(())
}

fn normalize_trailing_newline(mut s: String) -> String {
    if !s.is_empty() && !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signals::task_context::TaskPhase;
    use tempfile::TempDir;

    #[test]
    fn h20_symlink_and_dangling_symlink_preserved_readonly_tmp_cleaned_and_dangling_uninstall() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();

        // Read-only temp file error cleanup: ensure no `.poke.tmp.*` leaks even when orig is readonly
        let ro_dir = home.join("ro_case");
        fs::create_dir_all(&ro_dir).unwrap();
        let ro_file = ro_dir.join("settings.json");
        fs::write(&ro_file, b"{\"v\":1}").unwrap();
        let mut ro_perms = fs::metadata(&ro_file).unwrap().permissions();
        ro_perms.set_readonly(true);
        let existing = ExistingFile {
            bytes: b"{\"v\":1}".to_vec(),
            perms: ro_perms,
        };
        let err = write_config_atomically_with_hook(
            &ro_file,
            Some(&existing),
            b"{\"v\":2}",
            None,
            || bail!("injected failure after readonly perms applied"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("injected failure"));
        let leftovers: Vec<_> = fs::read_dir(&ro_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".poke.tmp."))
            .collect();
        assert!(
            leftovers.is_empty(),
            "read-only temp file must be cleaned up on error"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            // 1. Existing symlink preserved (dotfile manager Stow/Chezmoi/Nix)
            let dotfiles = home.join("dotfiles");
            fs::create_dir_all(&dotfiles).unwrap();
            let real_claude = dotfiles.join("claude_settings.json");
            fs::write(&real_claude, r#"{"theme":"dark"}"#).unwrap();

            let claude_dir = home.join(".claude");
            fs::create_dir_all(&claude_dir).unwrap();
            let claude_link = claude_dir.join("settings.json");
            symlink(&real_claude, &claude_link).unwrap();

            install_hooks_in(home, Some("claude")).unwrap();
            assert!(
                fs::symlink_metadata(&claude_link)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "symlink must stay intact after hook install"
            );
            assert!(
                fs::read_to_string(&real_claude)
                    .unwrap()
                    .contains("poke hook-emit --provider claude --event stop")
            );

            // 2. Dangling relative symlink preserved and target created cleanly
            let gemini_dir = home.join(".gemini");
            fs::create_dir_all(&gemini_dir).unwrap();
            let gemini_link = gemini_dir.join("settings.json");
            symlink(Path::new("../dotfiles/new_gemini.json"), &gemini_link).unwrap();
            assert!(!gemini_link.exists());

            install_hooks_in(home, Some("gemini")).unwrap();
            assert!(
                fs::symlink_metadata(&gemini_link)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "dangling symlink must stay a symlink after hook install"
            );
            assert!(dotfiles.join("new_gemini.json").is_file());
            assert!(is_hook_installed_in(home, "gemini"));

            // 3. Uninstall removes dangling symlinks in agy plugin, skill files, and gemini command
            let agy_dir = agy_plugin_dir_in(home);
            fs::create_dir_all(agy_dir.join("skills").join("pokecompanion")).unwrap();
            symlink(Path::new("/nonexistent/missing_plugin"), agy_dir.join("plugin.json")).unwrap();
            symlink(Path::new("/nonexistent/missing_hooks"), agy_dir.join("hooks.json")).unwrap();
            symlink(
                Path::new("/nonexistent/missing_skill"),
                agy_dir.join("skills").join("pokecompanion").join("SKILL.md"),
            )
            .unwrap();
            let claude_skill = skill_path_in(home, "claude").unwrap();
            fs::create_dir_all(claude_skill.parent().unwrap()).unwrap();
            let _ = fs::remove_file(&claude_skill);
            symlink(Path::new("/nonexistent/missing_skill"), &claude_skill).unwrap();

            let gem_cmd = gemini_command_path_in(home);
            fs::create_dir_all(gem_cmd.parent().unwrap()).unwrap();
            let _ = fs::remove_file(&gem_cmd);
            symlink(Path::new("/nonexistent/missing_cmd"), &gem_cmd).unwrap();

            uninstall_hooks_in(home, Some("agy")).unwrap();
            uninstall_hooks_in(home, Some("claude")).unwrap();
            uninstall_hooks_in(home, Some("gemini")).unwrap();

            assert!(agy_dir.join("plugin.json").symlink_metadata().is_err());
            assert!(agy_dir.join("hooks.json").symlink_metadata().is_err());
            assert!(claude_skill.symlink_metadata().is_err());
            assert!(gem_cmd.symlink_metadata().is_err());
        }
    }

    #[test]
    fn h21_json_hooks_require_all_events_and_codex_reports_legacy_installed() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();

        // Partial Claude settings.json with only Stop (missing SessionStart & PostToolUse)
        let claude_path = home.join(".claude").join("settings.json");
        fs::create_dir_all(claude_path.parent().unwrap()).unwrap();
        let partial = json!({
            "hooks": {
                "Stop": [{
                    "hooks": [{
                        "type": "command",
                        "command": CLAUDE_HOOK_EVENTS[1].cmd
                    }]
                }]
            }
        });
        fs::write(&claude_path, serde_json::to_string_pretty(&partial).unwrap()).unwrap();
        assert!(
            !is_hook_installed_in(home, "claude"),
            "is_json_hook_installed must require ALL hook events, not just .any()"
        );

        install_hooks_in(home, Some("claude")).unwrap();
        assert!(is_hook_installed_in(home, "claude"));

        // Legacy 6-arg Codex notify -> LegacyInstalled (not Installed!)
        let codex_path = home.join(".codex").join("config.toml");
        fs::create_dir_all(codex_path.parent().unwrap()).unwrap();
        fs::write(
            &codex_path,
            "notify = [\"poke\", \"hook-emit\", \"--provider\", \"codex\", \"--event\", \"turn\"] # poke-cli-wrapper hook\n",
        )
        .unwrap();
        assert_eq!(codex_hook_state_in(home), CodexHookState::LegacyInstalled);
        assert!(!is_hook_installed_in(home, "codex"));

        // On Unix, legacy 7-arg bare Codex notify is also LegacyInstalled
        #[cfg(unix)]
        {
            fs::write(
                &codex_path,
                "notify = [\"poke\", \"hook-emit\", \"--provider\", \"codex\", \"--event\", \"turn\", \"--auto-launch\"]\n",
            )
            .unwrap();
            assert_eq!(codex_hook_state_in(home), CodexHookState::LegacyInstalled);
            assert!(!is_hook_installed_in(home, "codex"));
        }

        // Installing upgrades cleanly to expected_codex_notify_cmd()
        install_hooks_in(home, Some("codex")).unwrap();
        assert_eq!(codex_hook_state_in(home), CodexHookState::Installed);
        assert!(is_hook_installed_in(home, "codex"));
        let parsed: toml::Value =
            toml::from_str(&fs::read_to_string(&codex_path).unwrap()).unwrap();
        let actual: Vec<&str> = parsed["notify"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(actual, expected_codex_notify_cmd());
    }

    #[test]
    fn h22_resolve_hook_emit_detects_snag_for_claude_snake_case_and_gemini_camel_case() {
        let cases = [
            (
                "claude",
                r#"{"tool_name":"Bash","tool_response":{"is_error":true,"stderr":"test result: FAILED"}}"#,
                Some("tests failed"),
            ),
            (
                "claude",
                r#"{"tool_name":"Bash","tool_response":{"exit_code":1,"content":"clippy warning treated as error"}}"#,
                Some("lint error"),
            ),
            ("claude", r#"{"is_error":true}"#, Some("command failed")),
            (
                "gemini",
                r#"{"toolName":"run_shell","toolResponse":{"isError":true,"error":"error[E0308]: mismatched types"}}"#,
                Some("build error"),
            ),
            (
                "gemini",
                r#"{"toolName":"run_shell","toolResponse":{"exitCode":2,"stderr":"test result: FAILED"}}"#,
                Some("tests failed"),
            ),
            (
                "gemini",
                r#"{"toolName":"git","status":"error","error":{"message":"fatal: merge conflict in main.rs"}}"#,
                Some("git error"),
            ),
            (
                "gemini",
                r#"{"toolName":"edit","error":"syntaxerror near line 4"}"#,
                Some("build error"),
            ),
            (
                "gemini",
                r#"{"tool_name":null,"toolName":"run_shell","tool_response":null,"toolResponse":{"isError":true,"stderr":"test result: FAILED"}}"#,
                Some("tests failed"),
            ),
            (
                "gemini",
                r#"{"toolName":"run_shell","toolResponse":{"status":"failed","content":"clippy lint failed"}}"#,
                Some("lint error"),
            ),
            (
                "claude",
                r#"{"tool_name":"Bash","status":"FAILED","error":{"message":null,"text":"fatal: merge conflict"}}"#,
                Some("git error"),
            ),
        ];

        for (provider, stdin_json, expected_snag) in cases {
            let ev = resolve_hook_emit_with_context(
                provider,
                "tool",
                None,
                None,
                Some(stdin_json),
                None,
                None,
            )
            .expect("hook event");
            let upd = ev.task_update.expect("task update");
            assert_eq!(
                upd.phase,
                TaskPhase::HitSnag,
                "expected HitSnag for {provider}: {stdin_json}"
            );
            assert!(upd.snag.is_some());
            if let Some(exp) = expected_snag {
                assert_eq!(upd.snag.as_deref(), Some(exp));
            }
        }

        // Healthy responses must remain TaskPhase::Doing (no false HitSnag on null/empty error or exitCode 0)
        let ok_ev = resolve_hook_emit_with_context(
            "gemini",
            "tool",
            None,
            None,
            Some(r#"{"toolName":"read_file","toolResponse":{"exitCode":0,"isError":false},"status":"ok","error":null}"#),
            None,
            None,
        )
        .unwrap();
        assert_eq!(ok_ev.task_update.unwrap().phase, TaskPhase::Doing);
    }

    #[test]
    fn h26_hooks_include_macos_app_path_windows_fallback_and_upgrade_without_duplicates() {
        assert!(
            AGY_HOOKS_JSON_UNIX.contains(
                "/Applications/PokeCompanion.app/Contents/MacOS:$HOME/Applications/PokeCompanion.app/Contents/MacOS"
            )
        );
        assert!(AGY_HOOKS_JSON_WINDOWS.contains("2>nul || echo {}"));

        #[cfg(unix)]
        {
            // Verify Unix Codex notify command shape and clean exit 0 when `poke` is absent
            let cmd = expected_codex_notify_cmd();
            assert_eq!(cmd[0], "/bin/sh");
            assert_eq!(cmd[1], "-c");
            assert!(cmd[2].contains("/Applications/PokeCompanion.app/Contents/MacOS"));
            assert!(cmd[2].contains("command -v poke"));
            assert!(cmd[2].contains("\"$@\""));
            let missing_bin_script = cmd[2].replace("poke", "poke_definitely_missing_binary_xyz");
            let out = std::process::Command::new(cmd[0])
                .args(["-c", &missing_bin_script, cmd[3]])
                .arg(r#"{"type":"agent-turn-complete"}"#)
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", "/nonexistent-home-for-test")
                .output()
                .expect("run /bin/sh codex notify wrapper");
            assert!(
                out.status.success(),
                "Unix Codex notify wrapper must exit 0 when poke is missing"
            );

            // Upgrading legacy bare Claude hooks replaces them without duplicates & keeps siblings
            let tmp = TempDir::new().unwrap();
            let home = tmp.path();
            let claude_path = home.join(".claude").join("settings.json");
            fs::create_dir_all(claude_path.parent().unwrap()).unwrap();
            let legacy = json!({
                "hooks": {
                    "SessionStart": [{
                        "hooks": [{ "type": "command", "command": CLAUDE_SESSION_START_BARE }]
                    }],
                    "Stop": [{
                        "hooks": [{ "type": "command", "command": CLAUDE_STOP_BARE }]
                    }],
                    "PostToolUse": [{
                        "matcher": "Bash",
                        "hooks": [
                            { "type": "command", "command": "third-party-auditor" },
                            { "type": "command", "command": CLAUDE_TOOL_BARE }
                        ]
                    }]
                }
            });
            fs::write(&claude_path, serde_json::to_string_pretty(&legacy).unwrap()).unwrap();
            assert!(!is_hook_installed_in(home, "claude"));

            install_hooks_in(home, Some("claude")).unwrap();
            assert!(is_hook_installed_in(home, "claude"));

            let upgraded = fs::read_to_string(&claude_path).unwrap();
            assert_eq!(upgraded.matches(CLAUDE_SESSION_START_BARE).count(), 1);
            assert_eq!(upgraded.matches(CLAUDE_STOP_BARE).count(), 1);
            assert_eq!(upgraded.matches(CLAUDE_TOOL_BARE).count(), 1);
            assert!(upgraded.contains("third-party-auditor"));
            assert!(upgraded.contains("/Applications/PokeCompanion.app/Contents/MacOS"));
        }
    }

    #[test]
    fn m24_hook_detail_is_redacted_before_building_summary() {
        let ev = resolve_hook_emit_with_context(
            "claude",
            "stop",
            Some("curl -H 'Authorization: Bearer tok_secret_999' https://bob:hunter2@api.example.com?api_key=abc123"),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert!(!ev.summary.contains("tok_secret_999"));
        assert!(!ev.summary.contains("hunter2"));
        assert!(!ev.summary.contains("abc123"));
        assert!(ev.summary.contains("[redacted]"));

        // M24 / H16: secrets in `--detail` must be redacted BEFORE `extract_ticket` so
        // ticket-shaped secret values never leak into `task_update.ticket`.
        let commit_ev = resolve_hook_emit_with_context(
            "claude",
            "commit",
            Some("rotate password: PROJ-9999 for prod"),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert!(!commit_ev.summary.contains("PROJ-9999"));
        let commit_upd = commit_ev.task_update.unwrap();
        assert_eq!(commit_upd.ticket, None);
        assert!(
            commit_upd
                .commit_subject
                .as_deref()
                .is_some_and(|s| !s.contains("PROJ-9999"))
        );

        // Real ticket alongside a secret still extracts the real ticket while redacting the secret
        let mixed_commit = resolve_hook_emit_with_context(
            "claude",
            "commit",
            Some("PROJ-123 rotate password: SECRET-9999 for prod"),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let mixed_upd = mixed_commit.task_update.unwrap();
        assert_eq!(mixed_upd.ticket.as_deref(), Some("PROJ-123"));
        assert!(!mixed_commit.summary.contains("SECRET-9999"));

        // Same for prompt payloads carrying ticket-shaped secrets (and null `prompt` shadowing `user_prompt`)
        let prompt_ev = resolve_hook_emit_with_context(
            "claude",
            "prompt",
            None,
            None,
            Some(r#"{"prompt":null,"user_prompt":"rotate password: PROJ-9999 for prod"}"#),
            None,
            None,
        )
        .unwrap();
        let prompt_upd = prompt_ev.task_update.unwrap();
        assert_eq!(prompt_upd.ticket, None);
        assert!(
            prompt_upd
                .topic
                .as_deref()
                .is_none_or(|t| !t.contains("PROJ-9999"))
        );
    }

    #[test]
    fn m31_agy_hook_installed_requires_both_plugin_json_and_hooks_json() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let plugin_dir = agy_plugin_dir_in(home);
        fs::create_dir_all(&plugin_dir).unwrap();

        // Only hooks.json -> false
        fs::write(plugin_dir.join("hooks.json"), AGY_HOOKS_JSON_UNIX).unwrap();
        assert!(!is_hook_installed_in(home, "agy"));

        // Both plugin.json and hooks.json -> true
        fs::write(plugin_dir.join("plugin.json"), AGY_PLUGIN_JSON).unwrap();
        assert!(is_hook_installed_in(home, "agy"));

        // Remove hooks.json (only plugin.json) -> false
        fs::remove_file(plugin_dir.join("hooks.json")).unwrap();
        assert!(!is_hook_installed_in(home, "agy"));
    }
}
