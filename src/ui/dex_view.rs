use crate::data::Pokedex;
use crate::data::species::Species;
use crate::db::Store;
use crate::db::models::TrainerSnapshot;
use crate::ui::{
    EXP_CYAN, GB_GOLD, HP_GREEN, MUTED, POKE_RED, SHINY_GOLD, SOFT_WHITE, TerminalGuard,
    type_spans,
};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use std::time::Duration;

#[derive(Default)]
pub struct DexViewState {
    pub query: String,
    pub searching: bool,
    pub gen_filter: Option<u8>,
    pub selected: usize,
}

impl DexViewState {
    pub fn filtered_species<'a>(&self, pokedex: &'a Pokedex) -> Vec<&'a Species> {
        pokedex
            .all()
            .into_iter()
            .filter(|s| {
                if let Some(g) = self.gen_filter
                    && s.generation != g
                {
                    return false;
                }
                if self.query.is_empty() {
                    return true;
                }
                let q = self.query.to_lowercase();
                s.name.to_lowercase().contains(&q)
                    || format!("#{:04}", s.id).contains(&q)
                    || format!("#{:03}", s.id).contains(&q)
                    || s.id.to_string().contains(&q)
                    || s.types.iter().any(|t| t.label().to_lowercase().contains(&q))
            })
            .collect()
    }

    pub fn cycle_gen_filter(&mut self, pokedex: &Pokedex) {
        let mut gens: Vec<u8> = pokedex.all().into_iter().map(|s| s.generation).collect();
        gens.sort_unstable();
        gens.dedup();
        if gens.len() <= 1 {
            self.gen_filter = None;
            return;
        }
        self.gen_filter = match self.gen_filter {
            None => gens.first().copied(),
            Some(cur) => gens
                .iter()
                .position(|&g| g == cur)
                .and_then(|idx| gens.get(idx + 1).copied()),
        };
        self.selected = 0;
    }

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

        let filtered = self.filtered_species(pokedex);
        if filtered.is_empty() {
            self.selected = 0;
        } else if self.selected >= filtered.len() {
            self.selected = filtered.len() - 1;
        }

        let gen_tag = match self.gen_filter {
            Some(g) => format!("Gen {g}"),
            None => "All Gens".to_string(),
        };

        let outer = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(POKE_RED))
            .title(Span::styled(
                format!(
                    " POKEDEX [{gen_tag}] — Caught {}/{} | Seen {} | ★Shiny {} ",
                    snap.caught_species_count(),
                    pokedex.count(),
                    snap.seen_species_count(),
                    snap.shiny_species_count()
                ),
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
            .constraints([Constraint::Percentage(46), Constraint::Percentage(54)])
            .split(rows[0]);

        let left_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(5)])
            .split(cols[0]);

        let search_para = Paragraph::new(if self.query.is_empty() {
            Span::styled(
                if self.searching { "Type name/#id/type..." } else { "Press [/] to search..." },
                Style::default().fg(MUTED),
            )
        } else {
            Span::styled(
                format!("{}{}", self.query, if self.searching { "_" } else { "" }),
                Style::default().fg(GB_GOLD),
            )
        })
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(if self.searching { GB_GOLD } else { EXP_CYAN }))
                .title(" Filter "),
        );
        frame.render_widget(search_para, left_chunks[0]);

        let items: Vec<ListItem> = filtered
            .iter()
            .map(|sp| {
                let entry = snap.pokedex.get(&sp.id);
                let caught = entry.map(|e| e.caught).unwrap_or(false);
                let seen = entry.map(|e| e.seen).unwrap_or(false);
                let shiny = entry.map(|e| e.shiny_caught).unwrap_or(false);

                let mark = if caught { "● " } else if seen { "○ " } else { "· " };
                let mark_col = if caught { HP_GREEN } else if seen { EXP_CYAN } else { MUTED };
                let name = if seen || caught { sp.name.as_str() } else { "??????" };

                let mut spans = vec![
                    Span::styled(mark, Style::default().fg(mark_col)),
                    Span::styled(format!("#{:04} ", sp.id), Style::default().fg(MUTED)),
                    Span::styled(
                        name.to_string(),
                        Style::default().fg(if caught { SOFT_WHITE } else { MUTED }),
                    ),
                ];
                if shiny {
                    spans.push(Span::styled(" ★", Style::default().fg(SHINY_GOLD)));
                }
                ListItem::new(Line::from(spans))
            })
            .collect();

        let mut list_state = ListState::default();
        if !filtered.is_empty() {
            list_state.select(Some(self.selected));
        }
        let list = List::new(items)
            .block(Block::default().borders(Borders::ALL).title(" Species "))
            .highlight_style(
                Style::default()
                    .bg(Color::Rgb(46, 54, 74))
                    .fg(GB_GOLD)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶ ");
        frame.render_stateful_widget(list, left_chunks[1], &mut list_state);

        // Right clean text entry card (no terminal sprites)
        let right_block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(GB_GOLD))
            .title(" Entry ");
        let right_inner = right_block.inner(cols[1]);
        frame.render_widget(right_block, cols[1]);

        if let Some(sp) = filtered.get(self.selected) {
            let entry = snap.pokedex.get(&sp.id);
            let seen = entry.map(|e| e.seen).unwrap_or(false);
            let caught = entry.map(|e| e.caught).unwrap_or(false);
            let shiny = entry.map(|e| e.shiny_caught).unwrap_or(false);

            let lines = if seen || caught {
                let evo_str = if sp.evolutions.is_empty() {
                    "Final / Single Stage".to_string()
                } else {
                    sp.evolutions
                        .iter()
                        .map(|r| {
                            let target = pokedex
                                .get(r.to)
                                .map(|t| t.name.as_str())
                                .unwrap_or("?");
                            r.describe(target)
                        })
                        .collect::<Vec<_>>()
                        .join(" | ")
                };

                let status_badge = if caught && shiny {
                    Span::styled(
                        "CAUGHT ★ SHINY",
                        Style::default().fg(SHINY_GOLD).add_modifier(Modifier::BOLD),
                    )
                } else if caught {
                    Span::styled(
                        "CAUGHT",
                        Style::default().fg(HP_GREEN).add_modifier(Modifier::BOLD),
                    )
                } else {
                    Span::styled("SEEN", Style::default().fg(EXP_CYAN))
                };

                vec![
                    Line::raw(""),
                    Line::from(vec![
                        Span::styled(
                            format!("#{:04} {}  ", sp.id, sp.name),
                            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                        ),
                        status_badge,
                    ]),
                    Line::raw(""),
                    Line::from(type_spans(&sp.types)),
                    Line::raw(""),
                    Line::from(Span::styled(sp.flavor.clone(), Style::default().fg(SOFT_WHITE))),
                    Line::raw(""),
                    Line::from(Span::styled(
                        format!("Evolution: {evo_str}"),
                        Style::default().fg(EXP_CYAN),
                    )),
                    Line::from(Span::styled(
                        format!("Gen {}  •  Catch Rate: {}", sp.generation, sp.catch_rate),
                        Style::default().fg(MUTED),
                    )),
                ]
            } else {
                vec![
                    Line::raw(""),
                    Line::from(Span::styled(
                        format!("#{:04} ??????", sp.id),
                        Style::default().fg(MUTED).add_modifier(Modifier::BOLD),
                    )),
                    Line::raw(""),
                    Line::from(Span::styled(
                        "Not yet encountered. Keep working with your AI apps to discover it!",
                        Style::default().fg(MUTED),
                    )),
                ]
            };

            frame.render_widget(
                Paragraph::new(lines)
                    .alignment(Alignment::Center)
                    .wrap(Wrap { trim: true }),
                right_inner,
            );
        }

        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "[↑/↓/PgUp/PgDn] Browse  •  [/] Search  •  [g] Gen Filter  •  [Esc/q] Back",
                Style::default().fg(MUTED),
            )))
            .alignment(Alignment::Center),
            rows[1],
        );
    }

    /// Returns true if the user requested closing the view.
    pub fn handle_key(&mut self, key: KeyEvent, pokedex: &Pokedex) -> bool {
        let total_len = self.filtered_species(pokedex).len();
        if self.searching {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => {
                    self.searching = false;
                }
                KeyCode::Backspace => {
                    self.query.pop();
                    self.selected = 0;
                }
                KeyCode::Char(c) => {
                    self.query.push(c);
                    self.selected = 0;
                }
                _ => {}
            }
            return false;
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return true,
            KeyCode::Char('/') => {
                self.searching = true;
            }
            KeyCode::Char('g') => {
                self.cycle_gen_filter(pokedex);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if total_len > 0 && self.selected + 1 < total_len {
                    self.selected += 1;
                }
            }
            KeyCode::PageUp => {
                self.selected = self.selected.saturating_sub(12);
            }
            KeyCode::PageDown if total_len > 0 => {
                self.selected = (self.selected + 12).min(total_len - 1);
            }
            _ => {}
        }
        false
    }
}

pub fn run_standalone_dex(store: &mut Store, pokedex: &Pokedex) -> Result<()> {
    let mut guard = TerminalGuard::enter()?;
    let mut state = DexViewState::default();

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
            if state.handle_key(key, pokedex) {
                return Ok(());
            }
        }
    }
}
