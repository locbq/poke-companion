use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PacingPreset {
    Fast,
    #[default]
    Normal,
    Slow,
}

impl PacingPreset {
    pub fn exp_multiplier(self) -> f64 {
        match self {
            Self::Fast => 3.0,
            Self::Normal => 1.0,
            Self::Slow => 0.45,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Normal => "normal",
            Self::Slow => "slow",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SpriteStyle {
    #[default]
    #[serde(rename = "3d")]
    ThreeD,
    #[serde(rename = "2d")]
    TwoD,
}

impl SpriteStyle {
    pub fn label(self) -> &'static str {
        match self {
            Self::ThreeD => "3D Animated",
            Self::TwoD => "2D Pixel",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::ThreeD => "3d",
            Self::TwoD => "2d",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HudLayoutMode {
    #[default]
    Adaptive,
    Sidebar,
    Bar,
    Hidden,
}

impl HudLayoutMode {
    pub fn cycle(self) -> Self {
        match self {
            Self::Adaptive => Self::Sidebar,
            Self::Sidebar => Self::Bar,
            Self::Bar => Self::Hidden,
            Self::Hidden => Self::Adaptive,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Adaptive => "adaptive",
            Self::Sidebar => "sidebar",
            Self::Bar => "bar",
            Self::Hidden => "hidden",
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_floating_pet() -> bool {
    cfg!(any(target_os = "macos", target_os = "windows"))
}

fn default_pet_size() -> String {
    "medium".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HudConfig {
    /// Use the native cross-platform floating desktop pet (macOS & Windows).
    #[serde(default = "default_floating_pet")]
    pub use_floating_pet: bool,
    /// Floating pet sprite size ("small", "medium", "large", "xlarge").
    #[serde(default = "default_pet_size")]
    pub pet_size: String,
    /// Animated sprite style for pet, wild encounter card, previews & ceremonies ("3d" or "2d").
    #[serde(default)]
    pub sprite_style: SpriteStyle,
    /// Optional gentle desktop roaming when idle (off by default).
    #[serde(default)]
    pub gentle_roam: bool,
    /// Show event-driven comic speech bubbles above the floating pet (on by default).
    #[serde(default = "default_true")]
    pub pet_speech: bool,
    /// Tailor partner speech bubbles to your active AI task, ticket number, and step (on by default).
    #[serde(default = "default_true")]
    pub task_aware_speech: bool,
    /// Optional custom regex for team-specific ticket IDs (e.g. `OPS-[0-9]{3,6}`).
    #[serde(default)]
    pub custom_ticket_pattern: Option<String>,
    pub mode: HudLayoutMode,
    /// Minimum terminal columns required for the right sidebar in Adaptive mode.
    pub sidebar_min_cols: u16,
    /// Width of the right-hand companion sidebar in columns.
    pub sidebar_width: u16,
    /// Place compact bar at top or bottom ("top" or "bottom").
    pub bar_position: String,
    /// Hotkey to toggle focus into the text TUI HUD ("f2", "alt+p", "ctrl+]").
    pub focus_hotkey: String,
}

impl Default for HudConfig {
    fn default() -> Self {
        Self {
            use_floating_pet: default_floating_pet(),
            pet_size: default_pet_size(),
            sprite_style: SpriteStyle::default(),
            gentle_roam: false,
            pet_speech: true,
            task_aware_speech: true,
            custom_ticket_pattern: None,
            mode: HudLayoutMode::Adaptive,
            sidebar_min_cols: 110,
            sidebar_width: 34,
            bar_position: "bottom".to_string(),
            focus_hotkey: "f2".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectionsConfig {
    /// Connect to Antigravity Desktop App, IDE, and `agy` CLI transcripts.
    #[serde(default = "default_true")]
    pub antigravity: bool,
    /// Connect to OpenAI Codex Desktop App & CLI sessions.
    #[serde(default = "default_true")]
    pub codex: bool,
    /// Connect to ChatGPT Desktop App (local activity + foreground presence).
    #[serde(default = "default_true")]
    pub chatgpt_desktop: bool,
    /// Connect to Claude Code CLI & IDE sessions.
    #[serde(default = "default_true")]
    pub claude_code: bool,
    /// Connect to Claude Desktop App (local activity + foreground presence).
    #[serde(default = "default_true")]
    pub claude_desktop: bool,
    /// Connect to Gemini CLI sessions.
    #[serde(default = "default_true")]
    pub gemini: bool,
    /// Optional foreground-app presence fallback for encrypted desktop apps (off by default).
    #[serde(default)]
    pub desktop_presence_fallback: bool,
    /// Automatically relaunch the floating desktop pet quietly if closed when a hooked AI session starts.
    #[serde(default = "default_true")]
    pub auto_launch_on_ai_session: bool,
}

impl Default for ConnectionsConfig {
    fn default() -> Self {
        Self {
            antigravity: true,
            codex: true,
            chatgpt_desktop: true,
            claude_code: true,
            claude_desktop: true,
            gemini: true,
            desktop_presence_fallback: false,
            auto_launch_on_ai_session: true,
        }
    }
}

fn default_enabled_generations() -> Vec<u8> {
    vec![1, 2, 3, 4, 5, 6, 7, 8, 9]
}

fn default_starter_shiny_odds_denom() -> u32 {
    32
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GameplayConfig {
    pub pacing: PacingPreset,
    /// Enabled Pokemon generations (all 9 generations are bundled offline).
    #[serde(default = "default_enabled_generations")]
    pub enabled_generations: Vec<u8>,
    /// Minimum seconds between PTY turn EXP awards to prevent spam cheesing.
    pub turn_cooldown_secs: u64,
    /// Wild encounter shiny odds denominator (default 128 => 1/128 chance).
    pub shiny_odds_denom: u32,
    /// Starter selection shiny odds denominator (default 32 => 1/32 ~3.1% chance, revealed after pick).
    #[serde(default = "default_starter_shiny_odds_denom")]
    pub starter_shiny_odds_denom: u32,
}

impl Default for GameplayConfig {
    fn default() -> Self {
        Self {
            pacing: PacingPreset::Normal,
            enabled_generations: default_enabled_generations(),
            turn_cooldown_secs: 15,
            shiny_odds_denom: 128,
            starter_shiny_odds_denom: default_starter_shiny_odds_denom(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// Optional 8-bit chiptune chimes (off by default).
    pub enabled: bool,
    /// Volume from 0.0 to 1.0.
    pub volume: f32,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            volume: 0.30,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub trainer_name: String,
    pub hud: HudConfig,
    pub connections: ConnectionsConfig,
    pub gameplay: GameplayConfig,
    pub audio: AudioConfig,
    /// Custom command binary overrides (e.g., claude = "/path/to/claude").
    pub cli_bins: BTreeMap<String, String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let mut cli_bins = BTreeMap::new();
        cli_bins.insert("claude".to_string(), "claude".to_string());
        cli_bins.insert("codex".to_string(), "codex".to_string());
        cli_bins.insert("agy".to_string(), "agy".to_string());
        cli_bins.insert("gemini".to_string(), "gemini".to_string());

        let trainer_name = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "Red".to_string());

        Self {
            trainer_name,
            hud: HudConfig::default(),
            connections: ConnectionsConfig::default(),
            gameplay: GameplayConfig::default(),
            audio: AudioConfig::default(),
            cli_bins,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub config_file: PathBuf,
    pub data_dir: PathBuf,
    pub db_file: PathBuf,
    pub packs_dir: PathBuf,
    pub runtime_dir: PathBuf,
}

impl AppPaths {
    pub fn resolve() -> Result<Self> {
        let config_dir = if let Ok(custom) = std::env::var("POKE_CONFIG_DIR") {
            PathBuf::from(custom)
        } else if cfg!(target_os = "windows") {
            dirs::config_dir()
                .context("Unable to locate Windows config directory")?
                .join("poke-cli")
        } else {
            dirs::home_dir()
                .context("Unable to locate home directory")?
                .join(".config")
                .join("poke-cli")
        };

        let data_dir = if let Ok(custom) = std::env::var("POKE_DATA_DIR") {
            PathBuf::from(custom)
        } else if cfg!(target_os = "windows") {
            dirs::data_local_dir()
                .context("Unable to locate Windows data directory")?
                .join("poke-cli")
        } else {
            dirs::home_dir()
                .context("Unable to locate home directory")?
                .join(".local")
                .join("share")
                .join("poke-cli")
        };

        let config_file = config_dir.join("config.toml");
        let db_file = data_dir.join("save.db");
        let packs_dir = data_dir.join("packs");
        let runtime_dir = data_dir.join("runtime");

        Ok(Self {
            config_dir,
            config_file,
            data_dir,
            db_file,
            packs_dir,
            runtime_dir,
        })
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        fs::create_dir_all(&self.config_dir)
            .with_context(|| format!("Failed to create {}", self.config_dir.display()))?;
        fs::create_dir_all(&self.data_dir)
            .with_context(|| format!("Failed to create {}", self.data_dir.display()))?;
        fs::create_dir_all(&self.packs_dir)
            .with_context(|| format!("Failed to create {}", self.packs_dir.display()))?;
        fs::create_dir_all(&self.runtime_dir)
            .with_context(|| format!("Failed to create {}", self.runtime_dir.display()))?;
        Ok(())
    }
}

impl AppConfig {
    pub fn load_or_create(paths: &AppPaths) -> Result<Self> {
        paths.ensure_dirs()?;
        if !paths.config_file.exists() {
            let cfg = Self::default();
            cfg.save(paths)?;
            return Ok(cfg);
        }
        let raw = fs::read_to_string(&paths.config_file)
            .with_context(|| format!("Failed to read {}", paths.config_file.display()))?;
        let mut cfg: Self = toml::from_str(&raw)
            .with_context(|| format!("Failed to parse {}", paths.config_file.display()))?;
        cfg.gameplay.enabled_generations =
            crate::data::packs::normalize_enabled_generations(&cfg.gameplay.enabled_generations);
        Ok(cfg)
    }

    pub fn save(&self, paths: &AppPaths) -> Result<()> {
        paths.ensure_dirs()?;
        let body = toml::to_string_pretty(self).context("Failed to serialize config")?;
        write_atomic(&paths.config_file, body.as_bytes())
            .with_context(|| format!("Failed to write {}", paths.config_file.display()))?;
        Ok(())
    }

    pub fn resolve_cli_bin(&self, adapter: &str) -> String {
        self.cli_bins
            .get(adapter)
            .cloned()
            .unwrap_or_else(|| adapter.to_string())
    }
}

static CONFIG_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn write_atomic(dest: &Path, data: &[u8]) -> Result<()> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .with_context(|| format!("Failed to create {}", parent.display()))?;

    let fname = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml");
    let pid = std::process::id();

    let (mut file, tmp_path) = {
        let mut created = None;
        let mut last_err = None;
        for _ in 0..64 {
            let seq = CONFIG_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(".{fname}.{pid}.{seq}.tmp"));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(f) => {
                    created = Some((f, candidate));
                    break;
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    last_err = Some(err);
                }
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!("Failed to create temp file {}", candidate.display())
                    });
                }
            }
        }
        match created {
            Some(pair) => pair,
            None => {
                return Err(last_err.unwrap_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "Exhausted unique temp file attempts",
                    )
                }))
                .context("Failed to allocate unique temp config file");
            }
        }
    };

    if let Err(err) = file.write_all(data).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| format!("Failed to write temp file {}", tmp_path.display()));
    }
    drop(file);

    if let Err(rename_err) = fs::rename(&tmp_path, dest) {
        #[cfg(target_os = "windows")]
        {
            if dest.is_file() {
                let backup_seq = CONFIG_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
                let backup_path = parent.join(format!(".{fname}.{pid}.{backup_seq}.bak"));
                if fs::rename(dest, &backup_path).is_ok() {
                    match fs::rename(&tmp_path, dest) {
                        Ok(()) => {
                            let _ = fs::remove_file(&backup_path);
                            return Ok(());
                        }
                        Err(second_err) => {
                            let _ = fs::rename(&backup_path, dest);
                            let _ = fs::remove_file(&tmp_path);
                            return Err(second_err).with_context(|| {
                                format!(
                                    "Failed to replace {} with {}",
                                    dest.display(),
                                    tmp_path.display()
                                )
                            });
                        }
                    }
                }
            }
        }
        let _ = fs::remove_file(&tmp_path);
        return Err(rename_err).with_context(|| {
            format!(
                "Failed to rename {} to {}",
                tmp_path.display(),
                dest.display()
            )
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn paths_in(dir: &Path) -> AppPaths {
        AppPaths {
            config_dir: dir.join("cfg"),
            config_file: dir.join("cfg").join("config.toml"),
            data_dir: dir.join("data"),
            db_file: dir.join("data").join("save.db"),
            packs_dir: dir.join("data").join("packs"),
            runtime_dir: dir.join("data").join("runtime"),
        }
    }

    #[test]
    fn app_config_save_is_atomic_valid_toml_and_leaves_no_tmp_files() {
        let tmp = TempDir::new().unwrap();
        let paths = paths_in(tmp.path());

        let mut cfg = AppConfig {
            trainer_name: "Cynthia".to_string(),
            ..AppConfig::default()
        };
        cfg.gameplay.pacing = PacingPreset::Fast;
        cfg.hud.pet_size = "large".to_string();
        cfg.save(&paths).unwrap();

        let raw = fs::read_to_string(&paths.config_file).unwrap();
        let parsed: AppConfig = toml::from_str(&raw).expect("saved config must be valid TOML");
        assert_eq!(parsed.trainer_name, "Cynthia");
        assert_eq!(parsed.gameplay.pacing, PacingPreset::Fast);
        assert_eq!(parsed.hud.pet_size, "large");

        // Overwriting existing config atomically updates content without leaving temp files.
        cfg.trainer_name = "Lance".to_string();
        cfg.gameplay.pacing = PacingPreset::Slow;
        cfg.save(&paths).unwrap();

        let reloaded = AppConfig::load_or_create(&paths).unwrap();
        assert_eq!(reloaded.trainer_name, "Lance");
        assert_eq!(reloaded.gameplay.pacing, PacingPreset::Slow);
        assert_eq!(reloaded.hud.sprite_style, SpriteStyle::ThreeD);

        // Legacy config without `sprite_style` defaults to All 3D ("3d") on upgrade,
        // while explicit "2d" round-trips cleanly.
        let legacy_toml = r#"
trainer_name = "Ash"
[hud]
pet_size = "small"
"#;
        let legacy: AppConfig = toml::from_str(legacy_toml).unwrap();
        assert_eq!(legacy.hud.sprite_style, SpriteStyle::ThreeD);

        cfg.hud.sprite_style = SpriteStyle::TwoD;
        cfg.save(&paths).unwrap();
        let raw_2d = fs::read_to_string(&paths.config_file).unwrap();
        assert!(raw_2d.contains(r#"sprite_style = "2d""#));
        let reloaded_2d = AppConfig::load_or_create(&paths).unwrap();
        assert_eq!(reloaded_2d.hud.sprite_style, SpriteStyle::TwoD);
        assert!(
            !AppConfig::default().connections.desktop_presence_fallback,
            "idle foreground desktop presence fallback must default to false (opt-in)"
        );

        let leftover_tmps: Vec<_> = fs::read_dir(&paths.config_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp") || name.ends_with(".bak"))
            .collect();
        assert!(
            leftover_tmps.is_empty(),
            "expected no stale temp files in config_dir, found: {leftover_tmps:?}"
        );

        // Even when rename fails (destination is a directory), temp file is cleaned up.
        let bad_dir = tmp.path().join("bad_dest");
        fs::create_dir_all(&bad_dir).unwrap();
        let mut bad_paths = paths_in(tmp.path());
        bad_paths.config_dir = tmp.path().to_path_buf();
        bad_paths.config_file = bad_dir;
        assert!(cfg.save(&bad_paths).is_err());

        let leftover_after_err: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(
            leftover_after_err.is_empty(),
            "expected temp file cleanup on rename error, found: {leftover_after_err:?}"
        );
    }
}
