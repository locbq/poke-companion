use crate::config::AppConfig;
use crate::data::Pokedex;
use crate::data::species::Species;
use crate::db::Store;
use crate::game::GameEngine;
use crate::ui::{
    EXP_CYAN, GB_GOLD, HP_GREEN, MUTED, POKE_RED, SOFT_WHITE, TerminalGuard, type_spans,
};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Alignment, Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};
use std::time::Duration;

/// Clean, sprite-free CLI Starter Picker allowing ANY first-stage Pokemon (classic starters featured on top).
pub fn run_starter_picker(
    store: &mut Store,
    pokedex: &Pokedex,
    config: &AppConfig,
) -> Result<bool> {
    let all_starters: Vec<Species> = pokedex.starter_choices().into_iter().cloned().collect();
    if all_starters.is_empty() {
        return Ok(false);
    }

    let mut guard = TerminalGuard::enter()?;
    let mut query = String::new();
    let mut gen_filter: Option<u8> = None;
    let mut selected_idx = 0usize;
    let mut naming_mode = false;
    let mut nickname = String::new();

    let mut available_gens: Vec<u8> = all_starters.iter().map(|s| s.generation).collect();
    available_gens.sort_unstable();
    available_gens.dedup();

    loop {
        let filtered: Vec<&Species> = all_starters
            .iter()
            .filter(|s| {
                if let Some(g) = gen_filter
                    && s.generation != g
                {
                    return false;
                }
                if query.is_empty() {
                    return true;
                }
                let q = query.to_lowercase();
                s.name.to_lowercase().contains(&q)
                    || format!("#{:04}", s.id).contains(&q)
                    || format!("#{:03}", s.id).contains(&q)
                    || s.id.to_string().contains(&q)
                    || s.types.iter().any(|t| t.label().to_lowercase().contains(&q))
            })
            .collect();

        if selected_idx >= filtered.len() && !filtered.is_empty() {
            selected_idx = filtered.len() - 1;
        }
        let current = filtered.get(selected_idx).copied();

        guard.terminal.draw(|frame| {
            let area = frame.area();
            let root = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(4),
                    Constraint::Min(10),
                    Constraint::Length(3),
                ])
                .split(area);

            let banner = Paragraph::new(vec![
                Line::from(Span::styled(
                    "CHOOSE YOUR STARTER POKEMON",
                    Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    format!(
                        "Pick ANY first-stage Pokemon ({} available). Type to search! (Run `poke` for visual GUI)",
                        all_starters.len()
                    ),
                    Style::default().fg(SOFT_WHITE),
                )),
            ])
            .alignment(Alignment::Center)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(POKE_RED)),
            );
            frame.render_widget(banner, root[0]);

            let body = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
                .split(root[1]);

            let left_chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(3), Constraint::Min(6)])
                .split(body[0]);

            let search_title = if naming_mode {
                " Search (locked while naming) "
            } else {
                " Search by name, #id, or type "
            };
            let search_box = Paragraph::new(if query.is_empty() {
                Span::styled(
                    "Type to filter (e.g. charmander, gastly, dragon)...",
                    Style::default().fg(MUTED),
                )
            } else {
                Span::styled(
                    query.clone(),
                    Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                )
            })
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(EXP_CYAN))
                    .title(search_title),
            );
            frame.render_widget(search_box, left_chunks[0]);

            let items: Vec<ListItem> = filtered
                .iter()
                .map(|sp| {
                    let star = if sp.is_featured_starter() { "★ " } else { "  " };
                    ListItem::new(Line::from(vec![
                        Span::styled(star, Style::default().fg(GB_GOLD)),
                        Span::styled(format!("#{:04} ", sp.id), Style::default().fg(MUTED)),
                        Span::styled(sp.name.clone(), Style::default().fg(SOFT_WHITE)),
                    ]))
                })
                .collect();

            let mut list_state = ListState::default();
            if !filtered.is_empty() {
                list_state.select(Some(selected_idx));
            }
            let gen_tag = match gen_filter {
                Some(g) => format!("Gen {g}"),
                None => "All Gens".to_string(),
            };
            let list = List::new(items)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(POKE_RED))
                        .title(format!(" First-Stage Pokemon [{gen_tag}] ({}) ", filtered.len())),
                )
                .highlight_style(
                    Style::default()
                        .bg(Color::Rgb(48, 56, 78))
                        .fg(GB_GOLD)
                        .add_modifier(Modifier::BOLD),
                )
                .highlight_symbol("▶ ");
            frame.render_stateful_widget(list, left_chunks[1], &mut list_state);

            // Right: Clean text details card (no terminal sprites)
            let right_block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(GB_GOLD))
                .title(" Starter Profile ");
            let right_inner = right_block.inner(body[1]);
            frame.render_widget(right_block, body[1]);

            if let Some(sp) = current {
                let evo_text = if sp.evolutions.is_empty() {
                    "Single-stage Pokemon".to_string()
                } else {
                    sp.evolutions
                        .iter()
                        .map(|r| {
                            let target = pokedex
                                .get(r.to)
                                .map(|s| s.name.as_str())
                                .unwrap_or("?");
                            r.describe(target)
                        })
                        .collect::<Vec<_>>()
                        .join("  |  ")
                };

                let mut info_lines = vec![
                    Line::raw(""),
                    Line::from(vec![
                        Span::styled(
                            format!("#{:04} {}  ", sp.id, sp.name),
                            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled("Lv.5 Starter", Style::default().fg(HP_GREEN)),
                    ]),
                    Line::raw(""),
                    Line::from(type_spans(&sp.types)),
                    Line::raw(""),
                    Line::from(Span::styled(sp.flavor.clone(), Style::default().fg(SOFT_WHITE))),
                    Line::raw(""),
                    Line::from(Span::styled(
                        format!("Evolves: {evo_text}"),
                        Style::default().fg(EXP_CYAN),
                    )),
                    Line::from(Span::styled(
                        format!("Generation {}  •  Catch Rate: {}", sp.generation, sp.catch_rate),
                        Style::default().fg(MUTED),
                    )),
                ];

                if naming_mode {
                    info_lines.push(Line::raw(""));
                    info_lines.push(Line::from(vec![
                        Span::styled(
                            "Nickname (Enter to confirm, blank for default): ",
                            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("{nickname}_"),
                            Style::default().fg(SOFT_WHITE).add_modifier(Modifier::BOLD),
                        ),
                    ]));
                }

                frame.render_widget(
                    Paragraph::new(info_lines)
                        .alignment(Alignment::Center)
                        .wrap(Wrap { trim: true }),
                    right_inner,
                );
            }

            let footer_text = if naming_mode {
                "[Type] Nickname  •  [Enter] Begin Adventure!  •  [Esc] Back"
            } else {
                "[↑/↓] Browse  •  [Type] Search  •  [Tab] Gen Filter  •  [Enter] Choose Starter  •  [Esc] Quit"
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(footer_text, Style::default().fg(MUTED))))
                    .alignment(Alignment::Center)
                    .block(Block::default().borders(Borders::ALL)),
                root[2],
            );
        })?;

        if event::poll(Duration::from_millis(60))?
            && let Event::Key(key) = event::read()?
        {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            if naming_mode {
                match key.code {
                    KeyCode::Esc => {
                        naming_mode = false;
                        nickname.clear();
                    }
                    KeyCode::Enter => {
                        if let Some(sp) = current {
                            let nick = if nickname.trim().is_empty() {
                                None
                            } else {
                                Some(nickname.trim().to_string())
                            };
                            GameEngine::choose_starter(
                                store,
                                pokedex,
                                sp.id,
                                nick,
                                config.gameplay.starter_shiny_odds_denom,
                            )?;
                            return Ok(true);
                        }
                    }
                    KeyCode::Tab if available_gens.len() > 1 => {
                        gen_filter = match gen_filter {
                            None => available_gens.first().copied(),
                            Some(cur) => available_gens
                                .iter()
                                .position(|&g| g == cur)
                                .and_then(|idx| available_gens.get(idx + 1).copied()),
                        };
                        selected_idx = 0;
                    }
                    KeyCode::Backspace => {
                        nickname.pop();
                    }
                    KeyCode::Char(c) if nickname.len() < 16 => {
                        nickname.push(c);
                    }
                    _ => {}
                }
            } else {
                match key.code {
                    KeyCode::Esc => return Ok(false),
                    KeyCode::Up => {
                        selected_idx = selected_idx.saturating_sub(1);
                    }
                    KeyCode::Down => {
                        if !filtered.is_empty() && selected_idx + 1 < filtered.len() {
                            selected_idx += 1;
                        }
                    }
                    KeyCode::PageUp => {
                        selected_idx = selected_idx.saturating_sub(10);
                    }
                    KeyCode::PageDown => {
                        if !filtered.is_empty() {
                            selected_idx = (selected_idx + 10).min(filtered.len() - 1);
                        }
                    }
                    KeyCode::Enter => {
                        if current.is_some() {
                            naming_mode = true;
                            nickname.clear();
                        }
                    }
                    KeyCode::Tab if available_gens.len() > 1 => {
                        gen_filter = match gen_filter {
                            None => available_gens.first().copied(),
                            Some(cur) => available_gens
                                .iter()
                                .position(|&g| g == cur)
                                .and_then(|idx| available_gens.get(idx + 1).copied()),
                        };
                        selected_idx = 0;
                    }
                    KeyCode::Backspace => {
                        query.pop();
                        selected_idx = 0;
                    }
                    KeyCode::Char(c) => {
                        query.push(c);
                        selected_idx = 0;
                    }
                    _ => {}
                }
            }
        }
    }
}
