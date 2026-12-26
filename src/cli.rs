use clap::{Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "poke",
    version,
    about = "Cross-platform Pokemon companion (native GUI + clean CLI) for Antigravity, Codex/ChatGPT, Claude Code/Desktop, and Gemini",
    long_about = "Launch the native Rust Pokemon floating pet & Trainer Hub GUI (no terminal needed), or wrap claude, codex, agy, gemini, or any CLI with clean sprite-free terminal commands."
)]
pub struct Cli {
    /// Open the clean text-only terminal dashboard instead of the native GUI
    #[arg(long, global = true)]
    pub cli: bool,

    /// Force the in-terminal text-only split-pane TUI HUD instead of the floating desktop pet
    #[arg(long, global = true)]
    pub tui: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Launch Claude Code wrapped with Pokemon EXP tracking
    Claude {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Launch Codex CLI wrapped with Pokemon EXP tracking
    Codex {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Launch Antigravity CLI (agy) wrapped with Pokemon EXP tracking
    Agy {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Launch Gemini CLI wrapped with Pokemon EXP tracking
    Gemini {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Wrap any arbitrary interactive command with universal PTY + Git EXP tracking
    Run {
        /// Command binary to execute
        cmd: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Launch or stop the native floating desktop Pokemon pet & Menu Bar/Tray GUI
    Pet {
        /// Close the running floating desktop pet
        #[arg(long)]
        stop: bool,
    },
    /// Reset your save progress and pick a brand new starter Pokemon
    Reset {
        /// Full factory reset: also reset settings, app connections, and cached Gen 2-9 packs
        #[arg(long)]
        all: bool,
        /// Skip the interactive confirmation prompt
        #[arg(short, long)]
        yes: bool,
    },
    /// Open your PC Box (clean text view) to switch active partner, nickname, or evolve
    Box,
    /// Browse your Pokédex (clean text view: seen, caught, shiny badges, evolutions)
    Dex,
    /// Open the PokéMart to spend PokéCoins on Poké Balls and Evolution Items
    Mart,
    /// Display your clean text Trainer Card
    Card,
    /// Print a concise summary of your active partner, streak, and PokéCoins
    Status,
    /// Print your recent EXP, commit, catch, and evolution activity timeline
    Log {
        /// Number of recent entries to display
        #[arg(short, long, default_value_t = 15)]
        limit: usize,
    },
    /// Print optional shell aliases (`eval "$(poke init)"`)
    Init {
        #[arg(value_enum, default_value_t = ShellKind::Zsh)]
        shell: ShellKind,
    },
    /// Opt-in global CLI hook management (install / uninstall / status)
    Hooks {
        #[command(subcommand)]
        action: HooksAction,
    },
    /// Manage optional Gen 2-9 cached expansion packs
    Packs {
        #[command(subcommand)]
        action: PacksAction,
    },
    /// Internal endpoint invoked by CLI hooks to record a completed task/tool event
    #[command(hide = true)]
    HookEmit {
        /// Provider name (claude, codex, agy, gemini)
        #[arg(long)]
        provider: String,
        /// Event kind (turn, tool, stop, prompt)
        #[arg(long)]
        event: String,
        /// Optional summary text
        #[arg(long)]
        detail: Option<String>,
        /// Optional notification payload (e.g., JSON appended by Codex notify)
        payload: Option<String>,
    },
    /// Internal flag to launch the native GUI directly
    #[command(hide = true)]
    GuiInternal,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ShellKind {
    Zsh,
    Bash,
    Fish,
}

#[derive(Debug, Subcommand)]
pub enum HooksAction {
    /// Inspect current global hook status for supported CLIs
    Status,
    /// Opt-in: install lightweight non-destructive hooks (with automatic backup)
    Install {
        /// Optional specific provider (claude, codex, agy, gemini). Installs all detected if omitted.
        provider: Option<String>,
    },
    /// Remove previously installed poke hooks
    Uninstall {
        /// Optional specific provider. Uninstalls all if omitted.
        provider: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum PacksAction {
    /// List bundled & toggleable generation packs (Gen 1-9)
    List,
    /// Enable and fetch/cache a generation pack (2..=9)
    Enable {
        /// Generation number (2 to 9)
        gen_num: u8,
    },
    /// Disable a generation pack (keeps cached files)
    Disable {
        /// Generation number (2 to 9)
        gen_num: u8,
    },
    /// Verify enabled Gen 2-9 packs and re-fetch any missing sprites
    Repair,
}
