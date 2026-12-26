use crate::audio::{SfxKind, play_sfx};
use crate::config::AppConfig;
use crate::data::Pokedex;
use crate::data::species::pretty_item_key;
use crate::db::Store;
use crate::db::models::TrainerSnapshot;
use crate::game::GameEngine;
use crate::game::evolution::{
    PendingEvolution, available_item_evolutions, check_level_evolution,
};
use crate::game::exp_progress_in_level;
use crate::ui::{
    EXP_CYAN, GB_GOLD, HP_GREEN, MUTED, POKE_RED, SHINY_GOLD, SOFT_WHITE, TerminalGuard,
    exp_bar_line, hearts_span, type_spans,
};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use std::time::Duration;

#[derive(Debug, Clone)]
pub enum BoxAction {
    None,
    Close,
    Mutated(String),
    TriggerEvolution(PendingEvolution),
}

#[derive(Default)]
pub struct BoxViewState {
    pub selected: usize,
    pub renaming: bool,
    pub rename_buf: String,
    pub evo_picker: Option<Vec<(u16, String, String)>>,
    pub evo_selected: usize,
    pub message: Option<String>,
}

impl BoxViewState {
    pub fn render(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        snap: &TrainerSnapshot,
        pokedex: &Pokedex,
        clear_bg: bool,
    ) {
        if clear_bg {
            frame.render_widget(Clear, area);
        }

        if !snap.box_pokemon.is_empty() && self.selected >= snap.box_pokemon.len() {
            self.selected = snap.box_pokemon.len() - 1;
        }

        let outer = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(GB_GOLD))
            .title(Span::styled(
                format!(" PC BOX ({} Pokemon) — Single Active Partner ", snap.box_pokemon.len()),
                Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
            ));
        let inner = outer.inner(area);
        frame.render_widget(outer, area);

        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(8), Constraint::Length(2)])
            .split(inner);

        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
            .split(rows[0]);

        let active_id = snap.active_partner.as_ref().map(|p| p.id);
        let items: Vec<ListItem> = snap
            .box_pokemon
            .iter()
            .map(|mon| {
                let sp_name = pokedex
                    .get(mon.species_id)
                    .map(|s| s.name.as_str())
                    .unwrap_or("Pokemon");
                let disp = mon.display_name(sp_name);
                let is_active = Some(mon.id) == active_id;
                let mut spans = vec![
                    Span::styled(
                        if is_active { "★ " } else { "  " },
                        Style::default().fg(HP_GREEN),
                    ),
                    Span::styled(
                        disp.to_string(),
                        Style::default()
                            .fg(if is_active { HP_GREEN } else { SOFT_WHITE })
                            .add_modifier(if is_active { Modifier::BOLD } else { Modifier::empty() }),
                    ),
                ];
                if mon.is_shiny {
                    spans.push(Span::styled(" ✦", Style::default().fg(SHINY_GOLD)));
                }
                spans.push(Span::styled(
                    format!(" Lv.{}", mon.level),
                    Style::default().fg(EXP_CYAN),
                ));
                if is_active {
                    spans.push(Span::styled(" [ACTIVE]", Style::default().fg(HP_GREEN)));
                }
                ListItem::new(Line::from(spans))
            })
            .collect();

        let mut list_state = ListState::default();
        if !snap.box_pokemon.is_empty() {
            list_state.select(Some(self.selected));
        }

        let list = List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(POKE_RED))
                    .title(" Caught Pokemon "),
            )
            .highlight_style(
                Style::default()
                    .bg(Color::Rgb(46, 54, 74))
                    .fg(GB_GOLD)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶ ");
        frame.render_stateful_widget(list, cols[0], &mut list_state);

        // Right clean text detail card (no terminal sprites)
        let right_block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(EXP_CYAN))
            .title(" Details ");
        let right_inner = right_block.inner(cols[1]);
        frame.render_widget(right_block, cols[1]);

        if let Some(mon) = snap.box_pokemon.get(self.selected) {
            let sp = pokedex.get(mon.species_id);
            let sp_name = sp.map(|s| s.name.as_str()).unwrap_or("Pokemon");
            let (into, span) = exp_progress_in_level(mon);
            let level_evo = check_level_evolution(mon, pokedex);
            let item_evos = available_item_evolutions(mon, pokedex, &snap.inventory);

            let mut detail_lines = vec![
                Line::raw(""),
                Line::from(vec![
                    Span::styled(
                        format!("#{:03} {} ({}) ", mon.species_id, mon.display_name(sp_name), sp_name),
                        Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                    ),
                    if mon.is_shiny {
                        Span::styled("★SHINY ", Style::default().fg(SHINY_GOLD))
                    } else {
                        Span::raw("")
                    },
                    Span::styled(format!("Lv.{}", mon.level), Style::default().fg(EXP_CYAN)),
                ]),
                Line::raw(""),
                sp.map(|s| Line::from(type_spans(&s.types)))
                    .unwrap_or_else(|| Line::raw("")),
                Line::raw(""),
                exp_bar_line(into, span, 20),
                Line::from(vec![
                    Span::styled(format!("{into}/{span} XP  •  "), Style::default().fg(MUTED)),
                    hearts_span(mon.friendship),
                    Span::styled(
                        if mon.everstone { "  [Holding Everstone]" } else { "" },
                        Style::default().fg(GB_GOLD),
                    ),
                ]),
                Line::from(Span::styled(
                    format!("Caught via: {}", pretty_item_key(&mon.caught_via)),
                    Style::default().fg(MUTED),
                )),
                Line::raw(""),
            ];

            if let Some(ref levo) = level_evo {
                let target = pokedex
                    .get(levo.to_species_id)
                    .map(|s| s.name.as_str())
                    .unwrap_or("?");
                detail_lines.push(Line::from(Span::styled(
                    format!("↑ Level Evo Ready [e]: -> {target}"),
                    Style::default().fg(HP_GREEN).add_modifier(Modifier::BOLD),
                )));
            } else if !item_evos.is_empty() {
                let choices: Vec<String> = item_evos
                    .iter()
                    .map(|(r, key)| {
                        let t = pokedex.get(r.to).map(|s| s.name.as_str()).unwrap_or("?");
                        format!("{} -> {}", pretty_item_key(key), t)
                    })
                    .collect();
                detail_lines.push(Line::from(Span::styled(
                    format!("↑ Item Evo Ready [e]: {}", choices.join(" | ")),
                    Style::default().fg(HP_GREEN).add_modifier(Modifier::BOLD),
                )));
            } else if let Some(sp) = sp {
                if let Some(rule) = sp.evolutions.first() {
                    let target = pokedex.get(rule.to).map(|s| s.name.as_str()).unwrap_or("?");
                    detail_lines.push(Line::from(Span::styled(
                        format!("Next Evolution: {}", rule.describe(target)),
                        Style::default().fg(MUTED),
                    )));
                } else {
                    detail_lines.push(Line::from(Span::styled(
                        "Final / Single Stage",
                        Style::default().fg(MUTED),
                    )));
                }
            }

            if self.renaming {
                detail_lines.push(Line::raw(""));
                detail_lines.push(Line::from(vec![
                    Span::styled("New Nickname: ", Style::default().fg(GB_GOLD)),
                    Span::styled(
                        format!("{}_", self.rename_buf),
                        Style::default().fg(SOFT_WHITE).add_modifier(Modifier::BOLD),
                    ),
                ]));
            } else if let Some(ref picker) = self.evo_picker {
                detail_lines.push(Line::raw(""));
                detail_lines.push(Line::from(Span::styled(
                    "Choose Evolution (↑/↓ + Enter, Esc cancel):",
                    Style::default().fg(GB_GOLD),
                )));
                for (i, (_, target, item_key)) in picker.iter().enumerate() {
                    let prefix = if i == self.evo_selected { "▶ " } else { "  " };
                    detail_lines.push(Line::from(Span::styled(
                        format!("{prefix}{} -> {target}", pretty_item_key(item_key)),
                        Style::default().fg(if i == self.evo_selected { GB_GOLD } else { SOFT_WHITE }),
                    )));
                }
            }

            frame.render_widget(
                Paragraph::new(detail_lines)
                    .alignment(Alignment::Center)
                    .wrap(Wrap { trim: true }),
                right_inner,
            );
        }

        let footer_msg = if let Some(ref msg) = self.message {
            Line::from(Span::styled(msg.clone(), Style::default().fg(GB_GOLD)))
        } else {
            Line::from(Span::styled(
                "[Enter] Set Active Partner  •  [n] Nickname  •  [e] Evolve  •  [v] Everstone  •  [Esc/q] Back",
                Style::default().fg(MUTED),
            ))
        };
        frame.render_widget(
            Paragraph::new(footer_msg).alignment(Alignment::Center),
            rows[1],
        );
    }

    pub fn handle_key(
        &mut self,
        key: KeyEvent,
        store: &mut Store,
        snap: &TrainerSnapshot,
        pokedex: &Pokedex,
        config: &AppConfig,
    ) -> Result<BoxAction> {
        if self.renaming {
            match key.code {
                KeyCode::Esc => {
                    self.renaming = false;
                    self.rename_buf.clear();
                }
                KeyCode::Enter => {
                    if let Some(mon) = snap.box_pokemon.get(self.selected) {
                        GameEngine::set_nickname(store, mon.id, Some(&self.rename_buf))?;
                        self.renaming = false;
                        self.message = Some("Nickname updated!".to_string());
                        return Ok(BoxAction::Mutated("Nickname updated!".to_string()));
                    }
                }
                KeyCode::Backspace => {
                    self.rename_buf.pop();
                }
                KeyCode::Char(c) if self.rename_buf.len() < 16 => {
                    self.rename_buf.push(c);
                }
                _ => {}
            }
            return Ok(BoxAction::None);
        }

        if let Some(picker) = self.evo_picker.clone() {
            match key.code {
                KeyCode::Esc => {
                    self.evo_picker = None;
                }
                KeyCode::Up => {
                    self.evo_selected = self.evo_selected.saturating_sub(1);
                }
                KeyCode::Down => {
                    if self.evo_selected + 1 < picker.len() {
                        self.evo_selected += 1;
                    }
                }
                KeyCode::Enter => {
                    if let (Some(mon), Some((to_id, _, item_key))) = (
                        snap.box_pokemon.get(self.selected),
                        picker.get(self.evo_selected),
                    ) {
                        let pending = PendingEvolution {
                            pokemon_id: mon.id,
                            from_species_id: mon.species_id,
                            to_species_id: *to_id,
                            consumed_item: Some(item_key.clone()),
                        };
                        self.evo_picker = None;
                        return Ok(BoxAction::TriggerEvolution(pending));
                    }
                }
                _ => {}
            }
            return Ok(BoxAction::None);
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return Ok(BoxAction::Close),
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                self.message = None;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !snap.box_pokemon.is_empty() && self.selected + 1 < snap.box_pokemon.len() {
                    self.selected += 1;
                }
                self.message = None;
            }
            KeyCode::Enter => {
                if let Some(mon) = snap.box_pokemon.get(self.selected) {
                    GameEngine::switch_partner(store, mon.id)?;
                    let sp_name = pokedex
                        .get(mon.species_id)
                        .map(|s| s.name.as_str())
                        .unwrap_or("Pokemon");
                    let msg = format!("Switched active partner to {}!", mon.display_name(sp_name));
                    self.message = Some(msg.clone());
                    return Ok(BoxAction::Mutated(msg));
                }
            }
            KeyCode::Char('n') => {
                if let Some(mon) = snap.box_pokemon.get(self.selected) {
                    self.renaming = true;
                    self.rename_buf = mon.nickname.clone().unwrap_or_default();
                    self.message = None;
                }
            }
            KeyCode::Char('v') => {
                if let Some(mon) = snap.box_pokemon.get(self.selected) {
                    match GameEngine::toggle_everstone(store, mon.id) {
                        Ok(held) => {
                            let msg = if held {
                                "Equipped Everstone (evolution indicator hidden)."
                            } else {
                                "Removed Everstone."
                            };
                            self.message = Some(msg.to_string());
                            return Ok(BoxAction::Mutated(msg.to_string()));
                        }
                        Err(e) => {
                            self.message = Some(e.to_string());
                        }
                    }
                }
            }
            KeyCode::Char('e') => {
                if let Some(mon) = snap.box_pokemon.get(self.selected) {
                    if let Some(level_evo) = check_level_evolution(mon, pokedex) {
                        return Ok(BoxAction::TriggerEvolution(level_evo));
                    }
                    let evos = available_item_evolutions(mon, pokedex, &snap.inventory);
                    if evos.is_empty() {
                        self.message = Some("Not ready to evolve yet (needs level or Stone/Link Cable).".to_string());
                    } else if evos.len() == 1 {
                        let (rule, item_key) = &evos[0];
                        let pending = PendingEvolution {
                            pokemon_id: mon.id,
                            from_species_id: mon.species_id,
                            to_species_id: rule.to,
                            consumed_item: Some(item_key.clone()),
                        };
                        return Ok(BoxAction::TriggerEvolution(pending));
                    } else {
                        let options: Vec<(u16, String, String)> = evos
                            .iter()
                            .map(|(r, key)| {
                                let t = pokedex
                                    .get(r.to)
                                    .map(|s| s.name.clone())
                                    .unwrap_or_else(|| format!("#{}", r.to));
                                (r.to, t, key.clone())
                            })
                            .collect();
                        self.evo_selected = 0;
                        self.evo_picker = Some(options);
                    }
                }
            }
            _ => {}
        }
        let _ = config;
        Ok(BoxAction::None)
    }
}

pub fn run_standalone_box(
    store: &mut Store,
    pokedex: &Pokedex,
    config: &AppConfig,
) -> Result<()> {
    let mut guard = TerminalGuard::enter()?;
    let mut state = BoxViewState::default();

    loop {
        let snap = store.load_snapshot()?;
        guard.terminal.draw(|frame| {
            state.render(frame, frame.area(), &snap, pokedex, false);
        })?;

        if event::poll(Duration::from_millis(80))?
            && let Event::Key(key) = event::read()?
        {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            match state.handle_key(key, store, &snap, pokedex, config)? {
                BoxAction::Close => return Ok(()),
                BoxAction::TriggerEvolution(pending) => {
                    match GameEngine::complete_evolution(store, pokedex, &pending) {
                        Ok(evolved_name) => {
                            play_sfx(&config.audio, SfxKind::Evolution);
                            state.message =
                                Some(format!("Congratulations! Evolved into {evolved_name}!"));
                        }
                        Err(err) => {
                            state.message = Some(err.to_string());
                        }
                    }
                }
                BoxAction::None | BoxAction::Mutated(_) => {}
            }
        }
    }
}
