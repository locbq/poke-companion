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
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::io::{self, Stdout};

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
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableBracketedPaste)?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;
        terminal.clear()?;
        Ok(Self { terminal })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(
            self.terminal.backend_mut(),
            DisableBracketedPaste,
            LeaveAlternateScreen
        );
        let _ = self.terminal.show_cursor();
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
