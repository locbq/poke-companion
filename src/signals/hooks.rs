use crate::cli::ShellKind;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const CODEX_NOTIFY_MARKER: &str = "# poke-cli-wrapper hook";
const CODEX_NOTIFY_LINE: &str =
    "notify = [\"poke\", \"hook-emit\", \"--provider\", \"codex\", \"--event\", \"turn\"] # poke-cli-wrapper hook";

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

pub fn is_hook_installed_in(home: &Path, provider: &str) -> bool {
    match provider {
        "claude" => has_marker(
            &home.join(".claude").join("settings.json"),
            "poke hook-emit --provider claude",
        ),
        "codex" => {
            let p = home.join(".codex").join("config.toml");
            has_marker(&p, "poke hook-emit") || has_marker(&p, CODEX_NOTIFY_MARKER)
        }
        "gemini" => has_marker(
            &home.join(".gemini").join("settings.json"),
            "poke hook-emit --provider gemini",
        ),
        _ => false,
    }
}

pub fn print_hooks_status_in(home: &Path) -> Result<()> {
    let claude_path = home.join(".claude").join("settings.json");
    let codex_path = home.join(".codex").join("config.toml");
    let gemini_path = home.join(".gemini").join("settings.json");

    let claude_installed = is_hook_installed_in(home, "claude");
    let codex_installed = is_hook_installed_in(home, "codex");
    let gemini_installed = is_hook_installed_in(home, "gemini");

    println!("poke global CLI hooks status (all opt-in; passive log tailing works without hooks):");
    println!(
        "  claude : {} ({})",
        if claude_installed { "INSTALLED" } else { "not installed" },
        claude_path.display()
    );
    println!(
        "  codex  : {} ({})",
        if codex_installed { "INSTALLED" } else { "not installed" },
        codex_path.display()
    );
    println!(
        "  gemini : {} ({})",
        if gemini_installed { "INSTALLED" } else { "not installed" },
        gemini_path.display()
    );
    println!("  agy    : passive transcript watcher (no global hook file needed)");
    Ok(())
}

pub fn install_hooks(provider: Option<&str>) -> Result<()> {
    let home = dirs::home_dir().context("Unable to find home directory")?;
    install_hooks_in(&home, provider)
}

pub fn install_hooks_in(home: &Path, provider: Option<&str>) -> Result<()> {
    let targets: Vec<&str> = match provider {
        Some(p) => vec![p],
        None => vec!["claude", "codex", "gemini"],
    };

    for p in targets {
        match p {
            "claude" => {
                let path = install_json_hooks(
                    &home.join(".claude").join("settings.json"),
                    &[
                        ("Stop", "poke hook-emit --provider claude --event stop"),
                        ("PostToolUse", "poke hook-emit --provider claude --event tool"),
                    ],
                )?;
                println!(
                    "Installed Claude Code hooks in {} (backup saved to .json.poke.bak).",
                    path.display()
                );
            }
            "gemini" => {
                let path = install_json_hooks(
                    &home.join(".gemini").join("settings.json"),
                    &[
                        ("AfterAgent", "poke hook-emit --provider gemini --event stop"),
                        ("AfterTool", "poke hook-emit --provider gemini --event tool"),
                    ],
                )?;
                println!(
                    "Installed Gemini CLI hooks in {} (backup saved to .json.poke.bak).",
                    path.display()
                );
            }
            "codex" => {
                let (path, installed) =
                    install_codex_hook(&home.join(".codex").join("config.toml"))?;
                if installed {
                    println!(
                        "Installed Codex CLI notify hook in {} (backup saved to .toml.poke.bak).",
                        path.display()
                    );
                } else {
                    println!(
                        "Codex config {} already defines a custom `notify` entry; skipped to avoid overwriting (passive session log tailing remains active).",
                        path.display()
                    );
                }
            }
            "agy" => {
                println!("agy: passive native transcript tailing is already active out of the box.");
            }
            other => {
                println!("Unknown provider '{other}' (supported: claude, codex, gemini, agy).");
            }
        }
    }
    Ok(())
}

pub fn uninstall_hooks(provider: Option<&str>) -> Result<()> {
    let home = dirs::home_dir().context("Unable to find home directory")?;
    uninstall_hooks_in(&home, provider)
}

pub fn uninstall_hooks_in(home: &Path, provider: Option<&str>) -> Result<()> {
    let targets: Vec<&str> = match provider {
        Some(p) => vec![p],
        None => vec!["claude", "codex", "gemini"],
    };
    for p in targets {
        match p {
            "claude" => {
                uninstall_json_hooks(
                    &home.join(".claude").join("settings.json"),
                    &["Stop", "PostToolUse"],
                    "poke hook-emit --provider claude",
                )?;
            }
            "gemini" => {
                uninstall_json_hooks(
                    &home.join(".gemini").join("settings.json"),
                    &["AfterAgent", "AfterTool"],
                    "poke hook-emit --provider gemini",
                )?;
            }
            "codex" => {
                uninstall_codex_hook(&home.join(".codex").join("config.toml"))?;
            }
            _ => {
                println!("{p}: no global hook files managed by poke.");
            }
        }
    }
    Ok(())
}

pub fn has_marker(path: &Path, needle: &str) -> bool {
    fs::read_to_string(path)
        .map(|s| s.contains(needle))
        .unwrap_or(false)
}

fn install_json_hooks(path: &Path, events: &[(&str, &str)]) -> Result<PathBuf> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut root: Value = if path.exists() {
        let raw = fs::read_to_string(path)?;
        let backup = path.with_extension("json.poke.bak");
        if !backup.exists() {
            fs::write(&backup, &raw)?;
        }
        serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
    } else {
        json!({})
    };

    if !root.is_object() {
        root = json!({});
    }
    let hooks_obj = root
        .as_object_mut()
        .unwrap()
        .entry("hooks")
        .or_insert_with(|| json!({}));
    if !hooks_obj.is_object() {
        *hooks_obj = json!({});
    }

    for &(event_name, cmd) in events {
        let arr = hooks_obj
            .as_object_mut()
            .unwrap()
            .entry(event_name)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .unwrap();
        let already = arr.iter().any(|entry| entry.to_string().contains(cmd));
        if !already {
            arr.push(json!({
                "hooks": [
                    {
                        "type": "command",
                        "command": cmd
                    }
                ]
            }));
        }
    }

    fs::write(path, serde_json::to_string_pretty(&root)?)?;
    Ok(path.to_path_buf())
}

fn uninstall_json_hooks(path: &Path, event_keys: &[&str], needle: &str) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let raw = fs::read_to_string(path)?;
    let mut root: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
    if let Some(hooks) = root.get_mut("hooks").and_then(|h| h.as_object_mut()) {
        for &key in event_keys {
            if let Some(arr) = hooks.get_mut(key).and_then(|a| a.as_array_mut()) {
                arr.retain(|entry| !entry.to_string().contains(needle));
            }
        }
    }
    fs::write(path, serde_json::to_string_pretty(&root)?)?;
    println!("Removed poke hooks from {}.", path.display());
    Ok(())
}

fn install_codex_hook(path: &Path) -> Result<(PathBuf, bool)> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let existing = if path.exists() {
        let raw = fs::read_to_string(path)?;
        let backup = path.with_extension("toml.poke.bak");
        if !backup.exists() {
            fs::write(&backup, &raw)?;
        }
        raw
    } else {
        String::new()
    };

    if existing.contains(CODEX_NOTIFY_MARKER) || existing.contains("poke hook-emit") {
        return Ok((path.to_path_buf(), true));
    }

    // Never clobber an unrelated user-defined `notify = ...` line
    let has_other_notify = existing
        .lines()
        .any(|l| l.trim_start().starts_with("notify") && l.contains('='));
    if has_other_notify {
        return Ok((path.to_path_buf(), false));
    }

    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(CODEX_NOTIFY_LINE);
    updated.push('\n');
    fs::write(path, updated)?;
    Ok((path.to_path_buf(), true))
}

fn uninstall_codex_hook(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let raw = fs::read_to_string(path)?;
    let kept: Vec<&str> = raw
        .lines()
        .filter(|l| !l.contains(CODEX_NOTIFY_MARKER) && !l.contains("poke hook-emit"))
        .collect();
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    fs::write(path, out)?;
    println!("Removed poke hooks from {}.", path.display());
    Ok(())
}
