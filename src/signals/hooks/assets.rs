use super::*;
use crate::data::packs::is_redirected;

#[derive(Debug, Default)]
pub struct IntegrationReport {
    pub components: Vec<(PathBuf, &'static str)>,
    pub backups: Vec<PathBuf>,
}

impl std::fmt::Display for IntegrationReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.components.is_empty() {
            return f.write_str("No supported providers detected.");
        }
        for (path, action) in &self.components {
            write!(f, "{action} {}. ", path.display())?;
        }
        for path in &self.backups {
            write!(f, "Backup saved to {}. ", path.display())?;
        }
        Ok(())
    }
}

fn assets(home: &Path, p: &str) -> Vec<(PathBuf, &'static str)> {
    let mut list = vec![(skill_path_in(home, p).unwrap(), POKECOMPANION_SKILL_MD)];
    if p == "agy" {
        let dir = agy_plugin_dir_in(home);
        list.extend([
            (dir.join("plugin.json"), AGY_PLUGIN_JSON),
            (dir.join("README.md"), AGY_README_MD),
            (dir.join("assets/logo.svg"), AGY_LOGO_SVG),
            (
                dir.join("hooks.json"),
                render_agy_hooks_json_for_os(std::env::consts::OS),
            ),
        ]);
    } else if p == "gemini" {
        list.push((gemini_command_path_in(home), GEMINI_COMMAND_TOML));
    }
    list
}

pub(super) fn matches_asset(home: &Path, path: &Path, content: &str) -> bool {
    check_path(home, path).is_ok() && fs::read(path).is_ok_and(|b| b == content.as_bytes())
}

fn check_path(home: &Path, path: &Path) -> Result<()> {
    let mut cursor = home.to_path_buf();
    for part in path.strip_prefix(home)? {
        cursor.push(part);
        match cursor.symlink_metadata() {
            Ok(m)
                if is_redirected(&m)
                    || if cursor == path {
                        !m.is_file()
                    } else {
                        !m.is_dir()
                    } =>
            {
                bail!("Unexpected integration path {}", cursor.display())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

fn inspect(home: &Path, path: &Path, content: &str) -> Result<Option<ExistingFile>> {
    check_path(home, path)?;
    let existing = read_existing_file(path)?;
    if let Some(old) = existing.as_ref()
        && old.bytes != content.as_bytes()
    {
        let known_hooks=path==agy_plugin_dir_in(home).join("hooks.json") && (old.bytes==AGY_HOOKS_JSON_WINDOWS.as_bytes() || old.bytes==AGY_HOOKS_JSON_UNIX.as_bytes() || old.bytes==AGY_HOOKS_JSON_UNIX.replace(":/Applications/PokeCompanion.app/Contents/MacOS:$HOME/Applications/PokeCompanion.app/Contents/MacOS","").as_bytes());
        if !known_hooks {
            bail!("Preserved custom file {}", path.display());
        }
    }
    Ok(existing)
}

pub(super) fn sync(
    home: &Path,
    provider: Option<&str>,
    install: bool,
) -> Result<IntegrationReport> {
    let providers = match provider {
        Some(p) => vec![
            normalize_integration_provider(p).with_context(|| format!("Unknown provider '{p}'"))?,
        ],
        None if install => detect_installed_providers_in(home),
        None => vec!["agy", "claude", "codex", "gemini"],
    };
    let mut report = IntegrationReport::default();
    let mut plans = Vec::new();
    for p in providers {
        let mut files = Vec::new();
        for (path, content) in assets(home, p) {
            match inspect(home, &path, content) {
                Ok(old) => files.push((path, content, old)),
                Err(e) if install => return Err(e),
                Err(_) => report
                    .components
                    .push((path, "Preserved custom or inaccessible file")),
            }
        }
        if install && p != "agy" {
            let path = settings(home, p);
            let existing = read_existing_file(&path)?;
            resolve_write_target(&path)?;
            if p == "codex" {
                parse_toml_doc(&path, existing.as_ref())?;
            } else {
                let root = parse_json_root(&path, existing.as_ref())?;
                if let Some(hooks) = root.get("hooks") {
                    let events = if p == "claude" {
                        CLAUDE_HOOK_EVENTS
                    } else {
                        GEMINI_HOOK_EVENTS
                    };
                    if !hooks.is_object()
                        || events.iter().any(|spec| {
                            hooks.get(spec.event).is_some_and(|entry| !entry.is_array())
                        })
                    {
                        bail!("Unexpected JSON shape in {}: invalid hooks", path.display());
                    }
                }
            }
        }
        plans.push((p, files));
    }
    for (p, files) in plans {
        if p != "agy" {
            sync_settings(home, p, install, &mut report)?;
        }
        for (path, content, old) in files {
            check_path(home, &path)?;
            let action = if install {
                if write_config_atomically(&path, old.as_ref(), content.as_bytes(), None)? {
                    "Installed"
                } else {
                    "Already installed"
                }
            } else if old.is_some() {
                ensure_no_concurrent_edit(&path, old.as_ref())?;
                fs::remove_file(&path)?;
                if let Some(parent) = path.parent() {
                    if p == "agy" {
                        for dir in parent
                            .ancestors()
                            .take_while(|d| d.starts_with(agy_plugin_dir_in(home)))
                        {
                            let _ = fs::remove_dir(dir);
                        }
                    } else if path.ends_with("SKILL.md") {
                        let _ = fs::remove_dir(parent);
                    }
                }
                "Removed"
            } else {
                "Absent"
            };
            report.components.push((path, action));
        }
    }
    Ok(report)
}

fn settings(home: &Path, p: &str) -> PathBuf {
    home.join(format!(".{p}")).join(if p == "codex" {
        "config.toml"
    } else {
        "settings.json"
    })
}

fn sync_settings(
    home: &Path,
    p: &str,
    install: bool,
    report: &mut IntegrationReport,
) -> Result<()> {
    let path = settings(home, p);
    let target = resolve_write_target(&path)?;
    let backup = target.with_extension(if p == "codex" {
        "toml.poke.bak"
    } else {
        "json.poke.bak"
    });
    let new_backup = install && target.is_file() && !backup.try_exists()?;
    let events = if p == "claude" {
        CLAUDE_HOOK_EVENTS
    } else {
        GEMINI_HOOK_EVENTS
    };
    let action = if !install {
        let changed = if p == "codex" {
            uninstall_codex_hook(&path)?
        } else {
            uninstall_json_hooks(&path, events)?
        };
        if changed {
            "Removed hook from"
        } else {
            "No managed hook in"
        }
    } else if p == "codex" {
        match install_codex_hook(&path)?.1 {
            CodexInstallOutcome::SkippedCustomNotify => "Skipped custom notify in",
            CodexInstallOutcome::AlreadyInstalled => "Hook already installed in",
            CodexInstallOutcome::Installed => "Installed hook in",
            CodexInstallOutcome::UpgradedLegacy => "Upgraded hook in",
            CodexInstallOutcome::RepairedMisplaced => "Repaired hook in",
        }
    } else if install_json_hooks(&path, events)?.1 {
        "Installed hooks in"
    } else {
        "Hooks already installed in"
    };
    if new_backup && backup.is_file() {
        report.backups.push(backup);
    }
    report.components.push((path, action));
    Ok(())
}

#[test]
fn ownership_and_reports() {
    for p in ["agy", "claude", "codex", "gemini"] {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let path = assets(home, p).pop().unwrap().0;
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "custom").unwrap();
        assert!(sync(home, Some(p), true).is_err());
        assert!(!settings(home, p).exists());
        sync(home, Some(p), false).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "custom");
        fs::remove_file(&path).unwrap();
        assert!(sync(home, Some(p), true).unwrap().backups.is_empty());
        assert!(
            sync(home, Some(p), true)
                .unwrap()
                .to_string()
                .contains("Already installed")
        );
        if p == "agy" {
            fs::write(&path, AGY_HOOKS_JSON_WINDOWS).unwrap();
            sync(home, Some(p), true).unwrap();
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                render_agy_hooks_json_for_os(std::env::consts::OS)
            );
        }
        fs::write(&path, "edited").unwrap();
        assert!(
            sync(home, Some(p), false)
                .unwrap()
                .to_string()
                .contains("Preserved")
        );
        assert_eq!(fs::read_to_string(path).unwrap(), "edited");
    }
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    assert!(sync(home, Some("typo"), true).is_err());
    fs::create_dir(home.join(".claude")).unwrap();
    fs::write(settings(home, "claude"), "{}").unwrap();
    let first = sync(home, Some("claude"), true).unwrap();
    assert_eq!(
        first.backups,
        [settings(home, "claude").with_extension("json.poke.bak")]
    );
    assert!(sync(home, Some("claude"), true).unwrap().backups.is_empty());
    fs::create_dir(home.join(".codex")).unwrap();
    fs::write(settings(home, "codex"), "notify = ['custom']").unwrap();
    let result = sync(home, Some("codex"), true).unwrap();
    assert!(result.backups.is_empty() && result.to_string().contains("Skipped custom notify"));
}
