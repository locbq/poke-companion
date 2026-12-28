use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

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
    /// Floating pet sprite size ("small", "medium", "large").
    #[serde(default = "default_pet_size")]
    pub pet_size: String,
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
    /// Safe foreground-app presence fallback for encrypted desktop apps (zero OS permissions or API keys).
    #[serde(default = "default_true")]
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
            desktop_presence_fallback: true,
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
        fs::write(&paths.config_file, body)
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
