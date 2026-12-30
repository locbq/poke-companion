use crate::data::Pokedex;
use crate::data::species::Species;
use crate::db::Store;
use crate::db::models::TrainerSnapshot;
use crate::ui::{
    EXP_CYAN, GB_GOLD, HP_GREEN, MUTED, POKE_RED, SHINY_GOLD, SOFT_WHITE, TerminalGuard,
    type_spans,
};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use std::time::{Duration, Instant};

const STANDALONE_REV_POLL_INTERVAL: Duration = Duration::from_millis(500);

fn species_matches_dex_query(s: &Species, q: &str) -> bool {
    if q.is_empty() {
        return true;
    }
    if s.name.to_lowercase().contains(q)
        || s.types.iter().any(|t| t.label().to_lowercase().contains(q))
    {
        return true;
    }
    if q.bytes().any(|b| b.is_ascii_digit() || b == b'#') {
        return format!("#{:04}", s.id).contains(q)
            || format!("#{:03}", s.id).contains(q)
            || s.id.to_string().contains(q);
    }
    false
}

/// Computes the visible slice `(window_start, window_end, relative_selected)` for a scrollable
/// TUI list so only rows inside the viewport height are materialized into `ListItem`s.
fn compute_visible_window(
    total: usize,
    selected: usize,
    prev_offset: usize,
    visible_rows: usize,
) -> (usize, usize, usize) {
    if total == 0 {
        return (0, 0, 0);
    }
    let sel = selected.min(total - 1);
    let vis = visible_rows.max(1);
    let max_offset = total.saturating_sub(vis);
    let mut offset = prev_offset.min(max_offset);
    if sel < offset {
        offset = sel;
    } else if sel >= offset + vis {
        offset = sel + 1 - vis;
    }
    let end = (offset + vis).min(total);
    (offset, end, sel - offset)
}

#[derive(Default, Clone, Debug)]
pub struct DexFilterCache {
    valid: bool,
    query: String,
    gen_filter: Option<u8>,
    enabled_generations: Vec<u8>,
    ids: Vec<u16>,
    scroll_offset: usize,
    #[cfg(test)]
    recomputes: usize,
}

#[derive(Default)]
pub struct DexViewState {
    pub query: String,
    pub searching: bool,
    pub gen_filter: Option<u8>,
    pub selected: usize,
    #[doc(hidden)]
    pub filter_cache: DexFilterCache,
}

impl DexViewState {
    fn ensure_filtered_ids(&mut self, pokedex: &Pokedex) -> &[u16] {
        let enabled = pokedex.enabled_generations();
        if self.gen_filter.is_some_and(|g| !enabled.contains(&g)) {
            self.gen_filter = None;
        }
        let cache_hit = self.filter_cache.valid
            && self.filter_cache.query == self.query
            && self.filter_cache.gen_filter == self.gen_filter
            && self.filter_cache.enabled_generations == enabled;
        if !cache_hit {
            let q = self.query.to_lowercase();
            let gen_filter = self.gen_filter;
            let ids: Vec<u16> = pokedex
                .all()
                .into_iter()
                .filter(|s| {
                    gen_filter.is_none_or(|g| s.generation == g) && species_matches_dex_query(s, &q)
                })
                .map(|s| s.id)
                .collect();
            self.filter_cache.query.clear();
            self.filter_cache.query.push_str(&self.query);
            self.filter_cache.gen_filter = gen_filter;
            self.filter_cache.enabled_generations = enabled;
            self.filter_cache.ids = ids;
            self.filter_cache.scroll_offset = 0;
            self.filter_cache.valid = true;
            #[cfg(test)]
            {
                self.filter_cache.recomputes += 1;
            }
        }
        &self.filter_cache.ids
    }

    pub fn filtered_species<'a>(&self, pokedex: &'a Pokedex) -> Vec<&'a Species> {
        if self.filter_cache.valid
            && self.filter_cache.query == self.query
            && self.filter_cache.gen_filter == self.gen_filter
            && self.filter_cache.enabled_generations == pokedex.enabled_generations()
        {
            return self
                .filter_cache
                .ids
                .iter()
                .filter_map(|&id| pokedex.get(id))
                .collect();
        }
        let q = self.query.to_lowercase();
        pokedex
            .all()
            .into_iter()
            .filter(|s| {
                self.gen_filter.is_none_or(|g| s.generation == g)
                    && species_matches_dex_query(s, &q)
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

        let total_len = self.ensure_filtered_ids(pokedex).len();
        if total_len == 0 {
            self.selected = 0;
        } else if self.selected >= total_len {
            self.selected = total_len - 1;
        }

        let gen_tag = match self.gen_filter {
            Some(g) => snap
                .generation_progress(g)
                .map(|(caught, total)| format!("Gen {g} {caught}/{total}"))
                .unwrap_or_else(|| format!("Gen {g}")),
            None => "All Gens".to_string(),
        };

        let outer = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(POKE_RED))
            .title(Span::styled(
                format!(
                    " POKEDEX [{gen_tag}] — Lifetime caught {}/{} | Seen {} | ★Shiny {} ",
                    snap.caught_species_count(),
                    pokedex.lifetime_count(),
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

        let visible_h = left_chunks[1].height.saturating_sub(2) as usize;
        let (win_start, win_end, rel_sel) = compute_visible_window(
            total_len,
            self.selected,
            self.filter_cache.scroll_offset,
            visible_h,
        );
        self.filter_cache.scroll_offset = win_start;

        let items: Vec<ListItem> = self.filter_cache.ids[win_start..win_end]
            .iter()
            .filter_map(|&id| pokedex.get(id))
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
        if !items.is_empty() {
            list_state.select(Some(rel_sel));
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

        if let Some(sp) = self
            .filter_cache
            .ids
            .get(self.selected)
            .and_then(|&id| pokedex.get(id))
        {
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

    /// Handles bracketed paste text into the search query when searching.
    pub fn handle_paste(&mut self, text: &str) {
        if !self.searching {
            return;
        }
        let mut added = false;
        for c in text.chars().filter(|c| !c.is_control()) {
            self.query.push(c);
            added = true;
        }
        if added {
            self.selected = 0;
        }
    }

    /// Returns true if the user requested closing the view.
    pub fn handle_key(&mut self, key: KeyEvent, pokedex: &Pokedex) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c' | 'C'))
        {
            return true;
        }

        let total_len = self.ensure_filtered_ids(pokedex).len();
        if self.searching {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => {
                    self.searching = false;
                }
                KeyCode::Backspace => {
                    self.query.pop();
                    self.selected = 0;
                }
                KeyCode::Char('u' | 'U') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.query.clear();
                    self.selected = 0;
                }
                KeyCode::Char(c)
                    if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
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
            KeyCode::Home => {
                self.selected = 0;
            }
            KeyCode::End if total_len > 0 => {
                self.selected = total_len - 1;
            }
            _ => {}
        }
        false
    }
}

fn poll_standalone_revision(
    store: &Store,
    snap: &mut TrainerSnapshot,
    known_revision: &mut i64,
    last_rev_poll: &mut Instant,
    now: Instant,
) -> Result<bool> {
    if now.duration_since(*last_rev_poll) < STANDALONE_REV_POLL_INTERVAL {
        return Ok(false);
    }
    *last_rev_poll = now;
    let rev = store.revision()?;
    if rev != *known_revision {
        *snap = store.load_snapshot()?;
        *known_revision = snap.profile.revision;
        return Ok(true);
    }
    Ok(false)
}

pub fn run_standalone_dex(store: &mut Store, pokedex: &Pokedex) -> Result<()> {
    let mut guard = TerminalGuard::enter()?;
    let mut state = DexViewState::default();
    let mut snap = store.load_snapshot()?;
    let mut known_revision = snap.profile.revision;
    let mut last_rev_poll = Instant::now();
    let mut dirty = true;

    loop {
        if dirty {
            guard.terminal.draw(|frame| {
                state.render(frame, frame.area(), &snap, pokedex, false);
            })?;
            dirty = false;
        }

        let wait = STANDALONE_REV_POLL_INTERVAL
            .saturating_sub(last_rev_poll.elapsed())
            .clamp(Duration::from_millis(25), Duration::from_millis(250));
        if event::poll(wait)? {
            match event::read()? {
                Event::Resize(_, _) => {
                    dirty = true;
                }
                Event::Paste(text) => {
                    if state.searching {
                        state.handle_paste(&text);
                        dirty = true;
                    }
                }
                Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
                    dirty = true;
                    if state.handle_key(key, pokedex) {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }

        if poll_standalone_revision(
            store,
            &mut snap,
            &mut known_revision,
            &mut last_rev_poll,
            Instant::now(),
        )? {
            dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::GameEngine;
    use tempfile::TempDir;

    #[test]
    fn standalone_dex_revision_poll_reloads_only_on_revision_change() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("save.db");
        let store = Store::open(&db_path, "Blue").unwrap();
        let dex = Pokedex::load(&[1]).unwrap();

        let mut snap = store.load_snapshot().unwrap();
        let mut known_rev = snap.profile.revision;
        let t0 = Instant::now();
        let mut last_poll = t0;

        // Unchanged revision at 500ms -> no reload
        let t1 = t0 + STANDALONE_REV_POLL_INTERVAL;
        assert!(
            !poll_standalone_revision(&store, &mut snap, &mut known_rev, &mut last_poll, t1)
                .unwrap()
        );
        assert_eq!(snap.caught_species_count(), 0);

        // External write adds starter to Pokedex
        let mut external = Store::open(&db_path, "Blue").unwrap();
        GameEngine::choose_starter(&mut external, &dex, 1, None, 256).unwrap();

        // Revision change detected on next 500ms poll
        let t2 = t1 + STANDALONE_REV_POLL_INTERVAL;
        assert!(
            poll_standalone_revision(&store, &mut snap, &mut known_rev, &mut last_poll, t2)
                .unwrap()
        );
        assert_eq!(snap.caught_species_count(), 1);
        assert_eq!(known_rev, snap.profile.revision);
    }

    #[test]
    fn dex_paste_ctrl_c_and_ctrl_modifiers_in_search() {
        let dex = Pokedex::load(&[1]).unwrap();
        let mut state = DexViewState {
            selected: 5,
            ..Default::default()
        };

        // Paste ignored when not searching
        state.handle_paste("pikachu");
        assert!(state.query.is_empty());

        // Ctrl+C closes when browsing
        assert!(state.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), &dex));

        // Enter search mode and paste text with control chars
        assert!(!state.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE), &dex));
        assert!(state.searching);
        state.handle_paste("pika\r\n\tchu");
        assert_eq!(state.query, "pikachu");
        assert_eq!(state.selected, 0);

        // Ctrl+W / Alt+x do not insert literal characters
        assert!(!state.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL), &dex));
        assert!(!state.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT), &dex));
        assert_eq!(state.query, "pikachu");

        // Ctrl+U clears query
        assert!(!state.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL), &dex));
        assert!(state.query.is_empty());

        // Ctrl+C closes cleanly even while searching without inserting 'c'
        assert!(state.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), &dex));
        assert!(state.query.is_empty());
    }

    #[test]
    fn dex_filtered_cache_hits_on_scroll_invalidates_on_filters_and_windows_render() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("save.db");
        let mut store = Store::open(&db_path, "Red").unwrap();
        let mut dex = Pokedex::load(&[1, 2]).unwrap();
        GameEngine::choose_starter(&mut store, &dex, 25, None, 256).unwrap();
        let snap = store.load_snapshot().unwrap();

        let mut state = DexViewState::default();
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();

        // First render computes cache once
        terminal
            .draw(|f| state.render(f, f.area(), &snap, &dex, false))
            .unwrap();
        assert_eq!(state.filter_cache.recomputes, 1);
        let initial_count = state.filter_cache.ids.len();
        assert_eq!(initial_count, dex.count());

        // Repeated browsing (Down, PageDown, End, Home) + renders hit cache with 0 recomputes
        for code in [
            KeyCode::Down,
            KeyCode::Down,
            KeyCode::PageDown,
            KeyCode::End,
        ] {
            state.handle_key(KeyEvent::new(code, KeyModifiers::NONE), &dex);
            terminal
                .draw(|f| state.render(f, f.area(), &snap, &dex, false))
                .unwrap();
        }
        assert_eq!(state.filter_cache.recomputes, 1);
        assert_eq!(state.selected, initial_count - 1);
        assert!(
            state.filter_cache.scroll_offset > 0,
            "scrolling to End must advance visible window offset"
        );
        let last_id = *state.filter_cache.ids.last().unwrap();
        let buf = terminal.backend().buffer();
        let screen: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            screen.contains(&format!("#{last_id:04}")),
            "windowed render at End must display last species #{last_id:04}"
        );

        // Home returns to index 0 without recomputing
        state.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), &dex);
        terminal
            .draw(|f| state.render(f, f.area(), &snap, &dex, false))
            .unwrap();
        assert_eq!(state.selected, 0);
        assert_eq!(state.filter_cache.scroll_offset, 0);
        assert_eq!(state.filter_cache.recomputes, 1);

        // Query change invalidates cache once
        state.query = "fire".to_string();
        terminal
            .draw(|f| state.render(f, f.area(), &snap, &dex, false))
            .unwrap();
        assert_eq!(state.filter_cache.recomputes, 2);
        let fire_g12 = state.filter_cache.ids.len();

        // Gen filter change invalidates cache once
        state.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE), &dex);
        terminal
            .draw(|f| state.render(f, f.area(), &snap, &dex, false))
            .unwrap();
        assert_eq!(state.filter_cache.recomputes, 3);
        assert!(state.filter_cache.ids.len() < fire_g12);

        // Enabled generations change invalidates cache once
        state.gen_filter = None;
        dex.set_enabled_generations(&[1]);
        terminal
            .draw(|f| state.render(f, f.area(), &snap, &dex, false))
            .unwrap();
        assert_eq!(state.filter_cache.recomputes, 4);
        assert!(state.filter_cache.ids.len() < fire_g12);
    }
}
