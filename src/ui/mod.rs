pub mod animations;
pub mod box_view;
pub mod card;
pub mod dex_view;
pub mod hud;
pub mod launcher;
pub mod mart_view;
pub mod session;
pub mod starter;

use crate::data::species::PokemonType;
use anyhow::Result;
use crossterm::cursor::Show;
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::{ClearType, CrosstermBackend};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::io::{self, Stdout, Write};
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);
static RAW_MODE_ACTIVE: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK_ONCE: Once = Once::new();

/// Updates whether raw mode is currently active (used by `RawModeGuard` in pass-through sessions).
pub(crate) fn set_raw_mode_active(active: bool) {
    RAW_MODE_ACTIVE.store(active, Ordering::SeqCst);
}

/// Atomically claims pending terminal restoration flags during a panic.
/// Returns `(should_restore_raw, should_leave_alternate_screen)`.
fn take_panic_restore_flags(raw_flag: &AtomicBool, term_flag: &AtomicBool) -> (bool, bool) {
    let term_active = term_flag.swap(false, Ordering::SeqCst);
    let raw_active = raw_flag.swap(false, Ordering::SeqCst);
    (raw_active || term_active, term_active)
}

fn restore_terminal_on_panic() {
    let (should_restore, leave_alt) =
        take_panic_restore_flags(&RAW_MODE_ACTIVE, &TERMINAL_ACTIVE);
    if !should_restore {
        return;
    }
    let _ = disable_raw_mode();
    let mut stdout = io::stdout();
    if leave_alt {
        let _ = execute!(stdout, DisableBracketedPaste, LeaveAlternateScreen, Show);
    } else {
        let _ = execute!(stdout, DisableBracketedPaste, Show);
    }
    let _ = stdout.flush();
}

/// Installs a chained panic hook once per process that restores raw mode, bracketed paste,
/// alternate screen, and cursor visibility before delegating to the previous panic hook.
pub(crate) fn install_terminal_panic_hook_once() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal_on_panic();
            prev(info);
        }));
    });
}

fn rollback_terminal_init() {
    let _ = disable_raw_mode();
    let mut stdout = io::stdout();
    let _ = execute!(stdout, DisableBracketedPaste, LeaveAlternateScreen, Show);
    let _ = stdout.flush();
}

fn run_guarded_terminal_init_with_flags<T, FRaw, FAlt, FTerm, FRollback>(
    raw_flag: &AtomicBool,
    term_flag: &AtomicBool,
    enable_raw: FRaw,
    enter_alt: FAlt,
    init_term: FTerm,
    rollback: FRollback,
) -> Result<T>
where
    FRaw: FnOnce() -> Result<()>,
    FAlt: FnOnce() -> Result<()>,
    FTerm: FnOnce() -> Result<T>,
    FRollback: FnOnce(),
{
    enable_raw()?;
    raw_flag.store(true, Ordering::SeqCst);
    if let Err(err) = enter_alt() {
        term_flag.store(false, Ordering::SeqCst);
        raw_flag.store(false, Ordering::SeqCst);
        rollback();
        return Err(err);
    }
    term_flag.store(true, Ordering::SeqCst);
    match init_term() {
        Ok(val) => Ok(val),
        Err(err) => {
            term_flag.store(false, Ordering::SeqCst);
            raw_flag.store(false, Ordering::SeqCst);
            rollback();
            Err(err)
        }
    }
}

pub const POKE_RED: Color = Color::Rgb(228, 64, 64);
pub const GB_GOLD: Color = Color::Rgb(248, 208, 64);
pub const EXP_CYAN: Color = Color::Rgb(72, 202, 228);
pub const HP_GREEN: Color = Color::Rgb(86, 211, 100);
pub const SHINY_GOLD: Color = Color::Rgb(255, 220, 82);
pub const MUTED: Color = Color::Rgb(140, 148, 164);
pub const SOFT_WHITE: Color = Color::Rgb(236, 240, 248);

pub struct TerminalGuard {
    pub terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    pub fn enter() -> Result<Self> {
        install_terminal_panic_hook_once();
        run_guarded_terminal_init_with_flags(
            &RAW_MODE_ACTIVE,
            &TERMINAL_ACTIVE,
            || Ok(enable_raw_mode()?),
            || {
                let mut stdout = io::stdout();
                execute!(stdout, EnterAlternateScreen, EnableBracketedPaste)?;
                Ok(())
            },
            || {
                let mut backend = CrosstermBackend::new(io::stdout());
                // Clear the newly entered alternate screen directly without calling
                // `Terminal::clear()`, which in ratatui 0.30+ issues a blocking DSR cursor-position
                // query (`\x1b[6n`) that times out in non-answering PTYs.
                ratatui::backend::Backend::clear_region(&mut backend, ClearType::All)?;
                let terminal = Terminal::new(backend)?;
                Ok(Self { terminal })
            },
            rollback_terminal_init,
        )
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        TERMINAL_ACTIVE.store(false, Ordering::SeqCst);
        RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
        let _ = disable_raw_mode();
        let _ = execute!(
            self.terminal.backend_mut(),
            DisableBracketedPaste,
            LeaveAlternateScreen,
            Show
        );
        let _ = self.terminal.show_cursor();
        let _ = self.terminal.backend_mut().flush();
    }
}

pub fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vert[1])[1]
}

pub fn type_spans(types: &[PokemonType]) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    for (i, t) in types.iter().enumerate() {
        if i > 0 {
            out.push(Span::raw(" "));
        }
        out.push(Span::styled(
            format!(" {} ", t.label()),
            Style::default()
                .fg(Color::Rgb(16, 18, 24))
                .bg(t.color())
                .add_modifier(Modifier::BOLD),
        ));
    }
    out
}

pub fn exp_bar_line(into: u64, span: u64, bar_width: usize) -> Line<'static> {
    let w = bar_width.max(6);
    let ratio = if span == 0 {
        1.0
    } else {
        (into as f64 / span as f64).clamp(0.0, 1.0)
    };
    let filled = (ratio * w as f64).round() as usize;
    let empty = w.saturating_sub(filled);
    Line::from(vec![
        Span::styled("EXP ", Style::default().fg(EXP_CYAN).add_modifier(Modifier::BOLD)),
        Span::styled("█".repeat(filled), Style::default().fg(EXP_CYAN)),
        Span::styled("░".repeat(empty), Style::default().fg(Color::Rgb(62, 68, 82))),
    ])
}

pub fn hearts_span(friendship: u16) -> Span<'static> {
    let filled = ((friendship as usize) / 51).clamp(1, 5);
    let empty = 5 - filled;
    Span::styled(
        format!("{}{}", "♥".repeat(filled), "♡".repeat(empty)),
        Style::default().fg(Color::Rgb(245, 105, 145)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    #[test]
    fn c13_terminal_init_skips_rollback_if_enable_raw_mode_fails() {
        let raw_flag = AtomicBool::new(false);
        let term_flag = AtomicBool::new(false);
        let mut rolled_back = false;

        let res: Result<()> = run_guarded_terminal_init_with_flags(
            &raw_flag,
            &term_flag,
            || Err(anyhow!("raw failed")),
            || Ok(()),
            || Ok(()),
            || rolled_back = true,
        );

        assert!(res.is_err());
        assert!(!rolled_back);
        assert!(!raw_flag.load(Ordering::SeqCst));
        assert!(!term_flag.load(Ordering::SeqCst));
    }

    #[test]
    fn c13_terminal_init_rolls_back_and_clears_flags_if_alt_screen_fails() {
        let raw_flag = AtomicBool::new(false);
        let term_flag = AtomicBool::new(false);
        let mut rolled_back = false;

        let res: Result<()> = run_guarded_terminal_init_with_flags(
            &raw_flag,
            &term_flag,
            || Ok(()),
            || {
                assert!(raw_flag.load(Ordering::SeqCst));
                Err(anyhow!("alt screen failed"))
            },
            || Ok(()),
            || rolled_back = true,
        );

        assert!(res.is_err());
        assert!(rolled_back);
        assert!(!raw_flag.load(Ordering::SeqCst));
        assert!(!term_flag.load(Ordering::SeqCst));
    }

    #[test]
    fn c13_terminal_init_rolls_back_and_clears_flags_if_terminal_clear_fails() {
        let raw_flag = AtomicBool::new(false);
        let term_flag = AtomicBool::new(false);
        let mut rolled_back = false;

        let res: Result<()> = run_guarded_terminal_init_with_flags(
            &raw_flag,
            &term_flag,
            || Ok(()),
            || Ok(()),
            || {
                assert!(raw_flag.load(Ordering::SeqCst));
                assert!(term_flag.load(Ordering::SeqCst));
                Err(anyhow!("clear failed"))
            },
            || rolled_back = true,
        );

        assert!(res.is_err());
        assert!(rolled_back);
        assert!(!raw_flag.load(Ordering::SeqCst));
        assert!(!term_flag.load(Ordering::SeqCst));
    }

    #[test]
    fn c13_panic_restore_flags_claim_once_for_raw_only_and_alt_screen() {
        let raw_flag = AtomicBool::new(true);
        let term_flag = AtomicBool::new(false);
        assert_eq!(take_panic_restore_flags(&raw_flag, &term_flag), (true, false));
        assert_eq!(take_panic_restore_flags(&raw_flag, &term_flag), (false, false));

        raw_flag.store(true, Ordering::SeqCst);
        term_flag.store(true, Ordering::SeqCst);
        assert_eq!(take_panic_restore_flags(&raw_flag, &term_flag), (true, true));
        assert!(!raw_flag.load(Ordering::SeqCst));
        assert!(!term_flag.load(Ordering::SeqCst));
    }
}
