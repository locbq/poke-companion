use crate::config::AppConfig;
use crate::db::Store;
use crate::db::models::TrainerSnapshot;
use crate::game::GameEngine;
use crate::game::shop::{SHOP_CATALOG, format_coins, format_price};
use crate::ui::{EXP_CYAN, GB_GOLD, HP_GREEN, MUTED, POKE_RED, SOFT_WHITE, TerminalGuard};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use std::time::Duration;

#[derive(Default)]
pub struct MartViewState {
    pub selected: usize,
    pub message: Option<String>,
}

impl MartViewState {
    pub fn render(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        snap: &TrainerSnapshot,
        clear_bg: bool,
    ) {
        if clear_bg {
            frame.render_widget(Clear, area);
        }

        let outer = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(EXP_CYAN))
            .title(Span::styled(
                format!(
                    " POKEMART — Balance: {} PokeCoins ",
                    format_coins(snap.profile.pokecoins)
                ),
                Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
            ));
        let inner = outer.inner(area);
        frame.render_widget(outer, area);

        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(8), Constraint::Length(4), Constraint::Length(2)])
            .split(inner);

        let items: Vec<ListItem> = SHOP_CATALOG
            .iter()
            .map(|item| {
                let owned = snap.item_qty(item.key);
                let afford = snap.profile.pokecoins >= item.price;
                ListItem::new(Line::from(vec![
                    Span::styled(
                        format!("{:<16}", item.name),
                        Style::default().fg(SOFT_WHITE).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{:>6}  ", format_price(item.price)),
                        Style::default().fg(if afford { GB_GOLD } else { POKE_RED }),
                    ),
                    Span::styled(
                        format!("(Owned: {owned})"),
                        Style::default().fg(if owned > 0 { HP_GREEN } else { MUTED }),
                    ),
                ]))
            })
            .collect();

        let mut list_state = ListState::default();
        list_state.select(Some(self.selected));
        let list = List::new(items)
            .block(Block::default().borders(Borders::ALL).title(" Items "))
            .highlight_style(
                Style::default()
                    .bg(Color::Rgb(46, 54, 74))
                    .fg(GB_GOLD)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶ ");
        frame.render_stateful_widget(list, rows[0], &mut list_state);

        if let Some(item) = SHOP_CATALOG.get(self.selected) {
            let cat = match item.category {
                crate::game::shop::ItemCategory::PokeBall => "POKE BALL",
                crate::game::shop::ItemCategory::EvolutionStone => "EVOLUTION",
                crate::game::shop::ItemCategory::HeldItem => "HELD ITEM",
            };
            let desc = Paragraph::new(vec![
                Line::from(vec![
                    Span::styled(
                        item.name,
                        Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("  [{cat}]"), Style::default().fg(EXP_CYAN)),
                ]),
                Line::from(Span::styled(item.description, Style::default().fg(SOFT_WHITE))),
            ])
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true })
            .block(Block::default().borders(Borders::ALL).title(" Info "));
            frame.render_widget(desc, rows[1]);
        }

        let footer = if let Some(ref msg) = self.message {
            Line::from(Span::styled(msg.clone(), Style::default().fg(GB_GOLD)))
        } else {
            Line::from(Span::styled(
                "[Enter] Buy x1  •  [5] Buy x5  •  [Esc/q] Back",
                Style::default().fg(MUTED),
            ))
        };
        frame.render_widget(Paragraph::new(footer).alignment(Alignment::Center), rows[2]);
    }

    /// Returns `(should_close, did_mutate)`.
    pub fn handle_key(&mut self, key: KeyEvent, store: &mut Store) -> (bool, bool) {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return (true, false),
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                self.message = None;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.selected + 1 < SHOP_CATALOG.len() {
                    self.selected += 1;
                }
                self.message = None;
            }
            KeyCode::Enter => {
                if let Some(item) = SHOP_CATALOG.get(self.selected) {
                    match GameEngine::buy_item(store, item.key, 1) {
                        Ok(rem) => {
                            self.message = Some(format!(
                                "Bought 1x {}! ({} left)",
                                item.name,
                                format_price(rem)
                            ));
                            return (false, true);
                        }
                        Err(e) => self.message = Some(e.to_string()),
                    }
                }
            }
            KeyCode::Char('5') => {
                if let Some(item) = SHOP_CATALOG.get(self.selected) {
                    match GameEngine::buy_item(store, item.key, 5) {
                        Ok(rem) => {
                            self.message = Some(format!(
                                "Bought 5x {}! ({} left)",
                                item.name,
                                format_price(rem)
                            ));
                            return (false, true);
                        }
                        Err(e) => self.message = Some(e.to_string()),
                    }
                }
            }
            _ => {}
        }
        (false, false)
    }
}

pub fn run_standalone_mart(store: &mut Store, _config: &AppConfig) -> Result<()> {
    let mut guard = TerminalGuard::enter()?;
    let mut state = MartViewState::default();

    loop {
        let snap = store.load_snapshot()?;
        guard.terminal.draw(|frame| {
            state.render(frame, frame.area(), &snap, false);
        })?;

        if event::poll(Duration::from_millis(80))?
            && let Event::Key(key) = event::read()?
        {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            let (close, _) = state.handle_key(key, store);
            if close {
                return Ok(());
            }
        }
    }
}
