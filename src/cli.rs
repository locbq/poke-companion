use clap::{Parser, Subcommand, ValueEnum};
use std::ffi::OsString;
use std::path::Path;

#[derive(Debug, Parser)]
#[command(
    name = "poke",
    version,
    about = "Cross-platform Pokemon companion (native GUI + clean CLI) for Antigravity, Codex/ChatGPT, Claude Code/Desktop, and Gemini",
    long_about = "Launch the native Rust Pokemon floating pet & Trainer Hub GUI (no terminal needed), or wrap claude, codex, agy, gemini, or any CLI with clean sprite-free terminal commands."
)]
pub struct Cli {
    /// Open the clean text-only terminal dashboard instead of the native GUI
    #[arg(long)]
    pub cli: bool,

    /// Force the in-terminal text-only split-pane TUI HUD instead of the floating desktop pet
    #[arg(long)]
    pub tui: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

impl Cli {
    /// Parses CLI arguments from `std::env::args_os()`, sanitizing macOS LaunchServices
    /// Finder-only arguments (such as `-psn_0_*` or `-ApplePersistenceIgnoreState YES`)
    /// and supporting invocation via the `poke-gui -> poke` relative symlink.
    pub fn parse_from_env() -> Self {
        match Self::try_parse_sanitized(std::env::args_os()) {
            Ok(cli) => cli,
            Err(err) => err.exit(),
        }
    }

    pub fn try_parse_sanitized<I, T>(raw_args: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString>,
    {
        let raw: Vec<OsString> = raw_args.into_iter().map(Into::into).collect();
        let invoked_as_gui = raw
            .first()
            .and_then(|a| Path::new(a).file_stem())
            .and_then(|s| s.to_str())
            .is_some_and(|stem| stem.eq_ignore_ascii_case("poke-gui"));

        let mut filtered: Vec<OsString> = Vec::with_capacity(raw.len());
        let mut iter = raw.into_iter().peekable();
        if let Some(arg0) = iter.next() {
            filtered.push(arg0);
        }

        // Strip leading macOS LaunchServices / Finder flags before any subcommand or user arg.
        while let Some(arg) = iter.peek() {
            let s = arg.to_string_lossy();
            if s.starts_with("-psn_") {
                iter.next();
                continue;
            }
            if matches!(
                s.as_ref(),
                "-ApplePersistenceIgnoreState" | "-NSDocumentRevisionsDebugMode"
            ) {
                iter.next();
                if iter.peek().is_some() {
                    iter.next();
                }
                continue;
            }
            break;
        }
        filtered.extend(iter);

        if invoked_as_gui && filtered.len() <= 1 {
            return Ok(Self {
                cli: false,
                tui: false,
                command: Some(Command::GuiInternal),
            });
        }

        Self::try_parse_from(filtered)
    }
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Launch Claude Code wrapped with Pokemon EXP tracking
    #[command(disable_help_flag = true)]
    Claude {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Launch Codex CLI wrapped with Pokemon EXP tracking
    #[command(disable_help_flag = true)]
    Codex {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Launch Antigravity CLI (agy) wrapped with Pokemon EXP tracking
    #[command(disable_help_flag = true)]
    Agy {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Launch Gemini CLI wrapped with Pokemon EXP tracking
    #[command(disable_help_flag = true)]
    Gemini {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Wrap any arbitrary interactive command with universal PTY + Git EXP tracking
    #[command(disable_help_flag = true)]
    Run {
        /// Command binary to execute
        cmd: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Launch or stop the native floating desktop Pokemon pet & Menu Bar/Tray GUI
    Pet {
        /// Close the running floating desktop pet
        #[arg(long, conflicts_with = "hub")]
        stop: bool,
        /// Open and focus the Trainer Hub window (launches GUI if not running)
        #[arg(long)]
        hub: bool,
    },
    /// Configure Poke Companion to launch automatically when your computer starts up
    Startup {
        #[command(subcommand)]
        action: StartupAction,
    },
    /// Reset your save progress and pick a brand new starter Pokemon
    Reset {
        /// Full factory reset: also reset settings, app connections, and cached Gen 2-9 packs
        #[arg(long)]
        all: bool,
        /// Skip the interactive confirmation prompt
        #[arg(short, long)]
        yes: bool,
        /// Open the terminal starter picker immediately after resetting
        #[arg(long)]
        cli: bool,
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
    /// Pin or inspect your current ticket/task for task-aware partner speech (`poke task PROJ-123 fix auth`)
    Task {
        /// Clear the currently pinned task
        #[arg(long)]
        clear: bool,
        /// Ticket number and/or short task description to pin (omit to inspect current pin)
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        text: Vec<String>,
    },
    /// Install, inspect, or remove unified AI integrations (auto-launch hooks + /pokecompanion skill/plugin)
    Integrations {
        #[command(subcommand)]
        action: HooksAction,
    },
    /// Alias for `integrations`: manage AI tool hooks + /pokecompanion skills/plugins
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
        /// Event kind (session-start, turn, tool, stop, prompt, snag)
        #[arg(long)]
        event: String,
        /// Optional summary text
        #[arg(long)]
        detail: Option<String>,
        /// Launch the floating pet quietly in the background if not already running (when enabled)
        #[arg(long)]
        auto_launch: bool,
        /// Print `{}` on stdout for hook protocols requiring JSON responses (e.g. Antigravity)
        #[arg(long)]
        json_ack: bool,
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
pub enum StartupAction {
    /// Show whether Launch at Startup is currently enabled
    Status,
    /// Enable launching Poke Companion automatically when you log in
    Enable,
    /// Disable automatic launch at login
    Disable,
}

#[derive(Debug, Subcommand)]
pub enum HooksAction {
    /// Inspect current AI tool integration status (hooks + /pokecompanion skill/plugin)
    Status,
    /// Opt-in: install unified AI tool integrations (auto-launch hooks + /pokecompanion skill/plugin)
    Install {
        /// Optional specific provider (agy, claude, codex, gemini). Installs all detected if omitted.
        provider: Option<String>,
    },
    /// Remove previously installed poke hooks and /pokecompanion skills/plugins
    Uninstall {
        /// Optional specific provider (agy, claude, codex, gemini). Uninstalls all if omitted.
        provider: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum PacksAction {
    /// List all 9 bundled offline generations (Gen 1-9)
    List,
    /// Enable a bundled offline generation (1..=9)
    Enable {
        /// Generation number (1 to 9)
        gen_num: u8,
    },
    /// Disable a bundled offline generation (1..=9; at least 1 must remain enabled)
    Disable {
        /// Generation number (1 to 9)
        gen_num: u8,
    },
    /// Enable all 9 bundled offline generations (#0001-#1025)
    EnableAll,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;

    #[test]
    fn wrapped_cli_subcommands_pass_through_help_and_poke_flags() {
        let claude_help = Cli::try_parse_sanitized(["poke", "claude", "--help"]).unwrap();
        assert!(!claude_help.cli);
        assert!(!claude_help.tui);
        assert!(matches!(
            claude_help.command,
            Some(Command::Claude { ref args }) if args == &["--help"]
        ));

        let claude_short_help = Cli::try_parse_sanitized(["poke", "claude", "-h"]).unwrap();
        assert!(matches!(
            claude_short_help.command,
            Some(Command::Claude { ref args }) if args == &["-h"]
        ));

        let claude_cli_flag = Cli::try_parse_sanitized(["poke", "claude", "--cli"]).unwrap();
        assert!(!claude_cli_flag.cli);
        assert!(matches!(
            claude_cli_flag.command,
            Some(Command::Claude { ref args }) if args == &["--cli"]
        ));

        let claude_tui_flag = Cli::try_parse_sanitized(["poke", "claude", "--tui"]).unwrap();
        assert!(!claude_tui_flag.tui);
        assert!(matches!(
            claude_tui_flag.command,
            Some(Command::Claude { ref args }) if args == &["--tui"]
        ));

        let tui_before_claude =
            Cli::try_parse_sanitized(["poke", "--tui", "claude", "--help"]).unwrap();
        assert!(tui_before_claude.tui);
        assert!(matches!(
            tui_before_claude.command,
            Some(Command::Claude { ref args }) if args == &["--help"]
        ));

        let codex_help = Cli::try_parse_sanitized(["poke", "codex", "--help"]).unwrap();
        assert!(matches!(
            codex_help.command,
            Some(Command::Codex { ref args }) if args == &["--help"]
        ));

        let agy_help = Cli::try_parse_sanitized(["poke", "agy", "--help"]).unwrap();
        assert!(matches!(
            agy_help.command,
            Some(Command::Agy { ref args }) if args == &["--help"]
        ));

        let gemini_help = Cli::try_parse_sanitized(["poke", "gemini", "--help"]).unwrap();
        assert!(matches!(
            gemini_help.command,
            Some(Command::Gemini { ref args }) if args == &["--help"]
        ));

        let run_help =
            Cli::try_parse_sanitized(["poke", "run", "git", "--help", "--cli", "--tui"]).unwrap();
        assert!(!run_help.cli);
        assert!(!run_help.tui);
        assert!(matches!(
            run_help.command,
            Some(Command::Run { ref cmd, ref args })
                if cmd == "git" && args == &["--help", "--cli", "--tui"]
        ));
    }

    #[test]
    fn top_level_help_still_displays_poke_help() {
        let err = Cli::try_parse_sanitized(["poke", "--help"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::DisplayHelp);
        let rendered = err.to_string();
        assert!(rendered.contains("Usage: poke"));
    }

    #[test]
    fn reset_accepts_cli_flag_before_or_after_subcommand() {
        let before = Cli::try_parse_sanitized(["poke", "--cli", "reset", "--all"]).unwrap();
        assert!(before.cli);
        assert!(matches!(
            before.command,
            Some(Command::Reset {
                all: true,
                yes: false,
                cli: false
            })
        ));

        let after = Cli::try_parse_sanitized(["poke", "reset", "--all", "--cli"]).unwrap();
        assert!(!after.cli);
        assert!(matches!(
            after.command,
            Some(Command::Reset {
                all: true,
                yes: false,
                cli: true
            })
        ));
    }

    #[test]
    fn task_allows_leading_hyphen_values_while_preserving_clear() {
        let hyphen = Cli::try_parse_sanitized(["poke", "task", "-v", "fix"]).unwrap();
        assert!(matches!(
            hyphen.command,
            Some(Command::Task { clear: false, ref text }) if text == &["-v", "fix"]
        ));

        let clear = Cli::try_parse_sanitized(["poke", "task", "--clear"]).unwrap();
        assert!(matches!(
            clear.command,
            Some(Command::Task { clear: true, ref text }) if text.is_empty()
        ));
    }

    #[test]
    fn pet_stop_and_hub_conflict() {
        let err = Cli::try_parse_sanitized(["poke", "pet", "--stop", "--hub"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::ArgumentConflict);
    }

    #[test]
    fn bare_poke_tui_parses_without_subcommand() {
        let parsed = Cli::try_parse_sanitized(["poke", "--tui"]).unwrap();
        assert!(parsed.tui);
        assert!(!parsed.cli);
        assert!(parsed.command.is_none());
    }
}
