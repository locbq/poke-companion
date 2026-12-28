use crate::config::AppConfig;
use crate::data::Pokedex;
use crate::data::species::Species;
use crate::db::Store;
use crate::game::GameEngine;
use crate::ui::{
    EXP_CYAN, GB_GOLD, HP_GREEN, MUTED, POKE_RED, SOFT_WHITE, TerminalGuard, type_spans,
};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};
use std::time::Duration;

const MAX_NICKNAME_CHARS: usize = 16;

fn species_matches_starter_query(s: &Species, q: &str) -> bool {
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

#[derive(Debug, PartialEq, Eq)]
enum StarterOutcome {
    Continue,
    Cancel,
    Confirm {
        species_id: u16,
        nickname: Option<String>,
    },
}

struct StarterPickerState {
    all_starters: Vec<Species>,
    available_gens: Vec<u8>,
    query: String,
    gen_filter: Option<u8>,
    selected_idx: usize,
    naming_mode: bool,
    nickname: String,
    dirty: bool,
    filtered_indices: Vec<usize>,
    cache_valid: bool,
    cached_query: String,
    cached_gen_filter: Option<u8>,
    scroll_offset: usize,
    #[cfg(test)]
    filter_recomputes: usize,
}

impl StarterPickerState {
    fn new(all_starters: Vec<Species>) -> Self {
        let mut available_gens: Vec<u8> = all_starters.iter().map(|s| s.generation).collect();
        available_gens.sort_unstable();
        available_gens.dedup();
        let filtered_indices: Vec<usize> = (0..all_starters.len()).collect();
        Self {
            all_starters,
            available_gens,
            query: String::new(),
            gen_filter: None,
            selected_idx: 0,
            naming_mode: false,
            nickname: String::new(),
            dirty: true,
            filtered_indices,
            cache_valid: true,
            cached_query: String::new(),
            cached_gen_filter: None,
            scroll_offset: 0,
            #[cfg(test)]
            filter_recomputes: 0,
        }
    }

    fn ensure_filtered_indices(&mut self) -> &[usize] {
        if !self.cache_valid
            || self.cached_query != self.query
            || self.cached_gen_filter != self.gen_filter
        {
            let q = self.query.to_lowercase();
            let gen_filter = self.gen_filter;
            self.filtered_indices.clear();
            for (idx, s) in self.all_starters.iter().enumerate() {
                if gen_filter.is_none_or(|g| s.generation == g)
                    && species_matches_starter_query(s, &q)
                {
                    self.filtered_indices.push(idx);
                }
            }
            self.cached_query.clear();
            self.cached_query.push_str(&self.query);
            self.cached_gen_filter = gen_filter;
            self.scroll_offset = 0;
            self.cache_valid = true;
            #[cfg(test)]
            {
                self.filter_recomputes += 1;
            }
        }
        &self.filtered_indices
    }

    fn current(&self) -> Option<&Species> {
        if self.cache_valid
            && self.cached_query == self.query
            && self.cached_gen_filter == self.gen_filter
        {
            if self.filtered_indices.is_empty() {
                return None;
            }
            let idx = self.selected_idx.min(self.filtered_indices.len() - 1);
            return self
                .filtered_indices
                .get(idx)
                .and_then(|&sp_idx| self.all_starters.get(sp_idx));
        }
        let q = self.query.to_lowercase();
        let filtered: Vec<&Species> = self
            .all_starters
            .iter()
            .filter(|s| {
                self.gen_filter.is_none_or(|g| s.generation == g)
                    && species_matches_starter_query(s, &q)
            })
            .collect();
        if filtered.is_empty() {
            return None;
        }
        let idx = self.selected_idx.min(filtered.len() - 1);
        filtered.get(idx).copied()
    }

    fn handle_paste(&mut self, text: &str) {
        if self.naming_mode {
            let remaining = MAX_NICKNAME_CHARS.saturating_sub(self.nickname.chars().count());
            self.nickname
                .extend(text.chars().filter(|c| !c.is_control()).take(remaining));
        } else {
            let prev_len = self.query.len();
            self.query.extend(text.chars().filter(|c| !c.is_control()));
            if self.query.len() != prev_len {
                self.selected_idx = 0;
                self.ensure_filtered_indices();
            }
        }
    }

    fn handle_event(&mut self, ev: Event) -> StarterOutcome {
        match ev {
            Event::Resize(_, _) => {
                self.dirty = true;
                StarterOutcome::Continue
            }
            Event::Paste(text) => {
                self.handle_paste(&text);
                self.dirty = true;
                StarterOutcome::Continue
            }
            Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
                self.dirty = true;
                self.handle_key(key)
            }
            _ => StarterOutcome::Continue,
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> StarterOutcome {
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c' | 'C'))
        {
            return StarterOutcome::Cancel;
        }

        let filtered_len = self.ensure_filtered_indices().len();
        if self.selected_idx >= filtered_len && filtered_len > 0 {
            self.selected_idx = filtered_len - 1;
        }

        if self.naming_mode {
            match key.code {
                KeyCode::Esc => {
                    self.naming_mode = false;
                    self.nickname.clear();
                }
                KeyCode::Enter => {
                    if let Some(sp) = self.current() {
                        let nick = if self.nickname.trim().is_empty() {
                            None
                        } else {
                            Some(self.nickname.trim().to_string())
                        };
                        return StarterOutcome::Confirm {
                            species_id: sp.id,
                            nickname: nick,
                        };
                    }
                }
                KeyCode::Backspace => {
                    self.nickname.pop();
                }
                KeyCode::Char('u' | 'U') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.nickname.clear();
                }
                KeyCode::Char(c)
                    if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && self.nickname.chars().count() < MAX_NICKNAME_CHARS =>
                {
                    self.nickname.push(c);
                }
                _ => {}
            }
        } else {
            match key.code {
                KeyCode::Esc => return StarterOutcome::Cancel,
                KeyCode::Up => {
                    self.selected_idx = self.selected_idx.saturating_sub(1);
                }
                KeyCode::Down => {
                    if filtered_len > 0 && self.selected_idx + 1 < filtered_len {
                        self.selected_idx += 1;
                    }
                }
                KeyCode::PageUp => {
                    self.selected_idx = self.selected_idx.saturating_sub(10);
                }
                KeyCode::PageDown => {
                    if filtered_len > 0 {
                        self.selected_idx = (self.selected_idx + 10).min(filtered_len - 1);
                    }
                }
                KeyCode::Home => {
                    self.selected_idx = 0;
                }
                KeyCode::End => {
                    if filtered_len > 0 {
                        self.selected_idx = filtered_len - 1;
                    }
                }
                KeyCode::Enter => {
                    if self.current().is_some() {
                        self.naming_mode = true;
                        self.nickname.clear();
                    }
                }
                KeyCode::Tab if self.available_gens.len() > 1 => {
                    self.gen_filter = match self.gen_filter {
                        None => self.available_gens.first().copied(),
                        Some(cur) => self
                            .available_gens
                            .iter()
                            .position(|&g| g == cur)
                            .and_then(|idx| self.available_gens.get(idx + 1).copied()),
                    };
                    self.selected_idx = 0;
                    self.ensure_filtered_indices();
                }
                KeyCode::Backspace => {
                    self.query.pop();
                    self.selected_idx = 0;
                    self.ensure_filtered_indices();
                }
                KeyCode::Char('u' | 'U') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.query.clear();
                    self.selected_idx = 0;
                    self.ensure_filtered_indices();
                }
                KeyCode::Char(c)
                    if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.query.push(c);
                    self.selected_idx = 0;
                    self.ensure_filtered_indices();
                }
                _ => {}
            }
        }
        StarterOutcome::Continue
    }

    fn render(&mut self, frame: &mut Frame, pokedex: &Pokedex) {
        let filtered_len = self.ensure_filtered_indices().len();
        if filtered_len == 0 {
            self.selected_idx = 0;
        } else if self.selected_idx >= filtered_len {
            self.selected_idx = filtered_len - 1;
        }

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
                    self.all_starters.len()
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

        let search_title = if self.naming_mode {
            " Search (locked while naming) "
        } else {
            " Search by name, #id, or type "
        };
        let search_box = Paragraph::new(if self.query.is_empty() {
            Span::styled(
                "Type to filter (e.g. charmander, gastly, dragon)...",
                Style::default().fg(MUTED),
            )
        } else {
            Span::styled(
                self.query.clone(),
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

        let visible_h = left_chunks[1].height.saturating_sub(2) as usize;
        let (win_start, win_end, rel_sel) = compute_visible_window(
            filtered_len,
            self.selected_idx,
            self.scroll_offset,
            visible_h,
        );
        self.scroll_offset = win_start;

        let items: Vec<ListItem> = self.filtered_indices[win_start..win_end]
            .iter()
            .filter_map(|&sp_idx| self.all_starters.get(sp_idx))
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
        if !items.is_empty() {
            list_state.select(Some(rel_sel));
        }
        let gen_tag = match self.gen_filter {
            Some(g) => format!("Gen {g}"),
            None => "All Gens".to_string(),
        };
        let list = List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(POKE_RED))
                    .title(format!(" First-Stage Pokemon [{gen_tag}] ({filtered_len}) ")),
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

        let current = self
            .filtered_indices
            .get(self.selected_idx)
            .and_then(|&sp_idx| self.all_starters.get(sp_idx));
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

            if self.naming_mode {
                info_lines.push(Line::raw(""));
                info_lines.push(Line::from(vec![
                    Span::styled(
                        "Nickname (Enter to confirm, blank for default): ",
                        Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{}_", self.nickname),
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

        let footer_text = if self.naming_mode {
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
    }
}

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
    let mut state = StarterPickerState::new(all_starters);

    loop {
        if state.dirty {
            guard.terminal.draw(|frame| {
                state.render(frame, pokedex);
            })?;
            state.dirty = false;
        }

        if event::poll(Duration::from_millis(250))? {
            match state.handle_event(event::read()?) {
                StarterOutcome::Continue => {}
                StarterOutcome::Cancel => return Ok(false),
                StarterOutcome::Confirm {
                    species_id,
                    nickname,
                } => {
                    GameEngine::choose_starter(
                        store,
                        pokedex,
                        species_id,
                        nickname,
                        config.gameplay.starter_shiny_odds_denom,
                    )?;
                    return Ok(true);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEventState;

    fn key_event(code: KeyCode, kind: KeyEventKind) -> Event {
        Event::Key(KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind,
            state: KeyEventState::NONE,
        })
    }

    fn key_mod(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        })
    }

    fn press(code: KeyCode) -> Event {
        key_event(code, KeyEventKind::Press)
    }

    #[test]
    fn starter_picker_tab_in_naming_mode_does_not_switch_starter() {
        let dex = Pokedex::load(&[1, 2]).unwrap();
        let starters: Vec<Species> = dex.starter_choices().into_iter().cloned().collect();
        let mut state = StarterPickerState::new(starters);
        assert!(state.available_gens.len() >= 2);

        // Move to a non-zero index so resetting selected_idx to 0 would switch starter
        state.handle_event(press(KeyCode::Down));
        state.handle_event(press(KeyCode::Down));
        let chosen_before = state.current().unwrap().id;
        let idx_before = state.selected_idx;

        // Enter naming mode
        assert_eq!(state.handle_event(press(KeyCode::Enter)), StarterOutcome::Continue);
        assert!(state.naming_mode);

        // Pressing Tab while naming must NOT switch generation filter or selected starter
        assert_eq!(state.handle_event(press(KeyCode::Tab)), StarterOutcome::Continue);
        assert_eq!(state.handle_event(press(KeyCode::Tab)), StarterOutcome::Continue);
        assert_eq!(state.gen_filter, None);
        assert_eq!(state.selected_idx, idx_before);
        assert_eq!(state.current().unwrap().id, chosen_before);

        // Confirming still picks the exact starter that was chosen before naming
        assert_eq!(
            state.handle_event(press(KeyCode::Enter)),
            StarterOutcome::Confirm {
                species_id: chosen_before,
                nickname: None,
            }
        );

        // Outside naming mode, Tab still cycles gen_filter as expected
        state.naming_mode = false;
        state.handle_event(press(KeyCode::Tab));
        assert_eq!(state.gen_filter, Some(1));
    }

    #[test]
    fn starter_picker_unicode_nickname_allows_16_chars_and_rejects_17th() {
        let dex = Pokedex::load(&[1]).unwrap();
        let starters: Vec<Species> = dex.starter_choices().into_iter().cloned().collect();
        let mut state = StarterPickerState::new(starters);

        state.handle_event(press(KeyCode::Enter));
        assert!(state.naming_mode);

        let sixteen_unicode = "ピカチュウ★é漢字あいうえおệň";
        assert_eq!(sixteen_unicode.chars().count(), 16);
        assert!(sixteen_unicode.len() > 16);

        for c in sixteen_unicode.chars() {
            state.handle_event(press(KeyCode::Char(c)));
        }
        assert_eq!(state.nickname, sixteen_unicode);
        assert_eq!(state.nickname.chars().count(), 16);

        // 17th character is rejected
        state.handle_event(press(KeyCode::Char('X')));
        state.handle_event(press(KeyCode::Char('★')));
        assert_eq!(state.nickname, sixteen_unicode);
        assert_eq!(state.nickname.chars().count(), 16);

        // Backspace removes one character and allows typing a replacement 16th character
        state.handle_event(press(KeyCode::Backspace));
        assert_eq!(state.nickname.chars().count(), 15);
        state.handle_event(press(KeyCode::Char('!')));
        assert_eq!(state.nickname.chars().count(), 16);
        assert!(state.nickname.ends_with('!'));
    }

    #[test]
    fn starter_picker_dirty_flag_redraws_only_on_key_or_resize() {
        let dex = Pokedex::load(&[1]).unwrap();
        let starters: Vec<Species> = dex.starter_choices().into_iter().cloned().collect();
        let mut state = StarterPickerState::new(starters);

        // Starts dirty for initial draw
        assert!(state.dirty);
        state.dirty = false;

        // Non-press key events and unrelated events do not mark dirty
        state.handle_event(key_event(KeyCode::Down, KeyEventKind::Release));
        assert!(!state.dirty);
        state.handle_event(Event::FocusGained);
        assert!(!state.dirty);

        // Resize marks dirty
        state.handle_event(Event::Resize(100, 30));
        assert!(state.dirty);
        state.dirty = false;

        // Key press marks dirty
        state.handle_event(press(KeyCode::Down));
        assert!(state.dirty);
        assert_eq!(state.selected_idx, 1);
        state.dirty = false;

        // Key repeat is also handled and marks dirty (M5)
        state.handle_event(key_event(KeyCode::Down, KeyEventKind::Repeat));
        assert!(state.dirty);
        assert_eq!(state.selected_idx, 2);
    }

    #[test]
    fn starter_picker_paste_and_ctrl_shortcuts() {
        let dex = Pokedex::load(&[1]).unwrap();
        let starters: Vec<Species> = dex.starter_choices().into_iter().cloned().collect();
        let mut state = StarterPickerState::new(starters);
        state.dirty = false;

        // Paste in search mode filters query and strips control chars
        state.handle_event(Event::Paste("char\r\nmander".to_string()));
        assert!(state.dirty);
        assert_eq!(state.query, "charmander");

        // Ctrl+W / Alt+x do not insert literal characters
        state.handle_event(key_mod(KeyCode::Char('w'), KeyModifiers::CONTROL));
        state.handle_event(key_mod(KeyCode::Char('x'), KeyModifiers::ALT));
        assert_eq!(state.query, "charmander");

        // Ctrl+U clears query
        state.handle_event(key_mod(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert!(state.query.is_empty());

        // Ctrl+C cancels cleanly in search mode
        assert_eq!(
            state.handle_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            StarterOutcome::Cancel
        );

        // Enter naming mode: paste enforces 16-char Unicode cap and strips control chars
        state.handle_event(press(KeyCode::Enter));
        assert!(state.naming_mode);
        state.handle_event(Event::Paste("ピカ\n\tチュウ★é漢字あいうえおệňEXTRA".to_string()));
        assert_eq!(state.nickname, "ピカチュウ★é漢字あいうえおệň");
        assert_eq!(state.nickname.chars().count(), 16);

        // Ctrl+W / Alt+x do not insert, Ctrl+U clears, Ctrl+C cancels without inserting 'c'
        state.handle_event(key_mod(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert!(state.nickname.is_empty());
        state.handle_event(key_mod(KeyCode::Char('w'), KeyModifiers::CONTROL));
        state.handle_event(key_mod(KeyCode::Char('x'), KeyModifiers::ALT));
        assert!(state.nickname.is_empty());
        assert_eq!(
            state.handle_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            StarterOutcome::Cancel
        );
        assert!(state.nickname.is_empty());
    }

    #[test]
    fn starter_picker_filtered_cache_reuses_entries_and_windows_rendered_list() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let dex = Pokedex::load(&[1, 2, 3]).unwrap();
        let starters: Vec<Species> = dex.starter_choices().into_iter().cloned().collect();
        assert!(starters.len() > 100);
        let mut state = StarterPickerState::new(starters);

        // Initial construction seeds all_starters indices without needing a filter scan
        assert_eq!(state.filter_recomputes, 0);

        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();

        // Repeated browsing & renders hit cache with 0 recomputes
        for _ in 0..5 {
            state.handle_event(press(KeyCode::Down));
            terminal
                .draw(|f| state.render(f, &dex))
                .expect("windowed starter render succeeds");
        }
        assert_eq!(state.filter_recomputes, 0);

        // Jumping to End scrolls the visible window to the last starter without recomputing filter
        state.handle_event(press(KeyCode::End));
        let last_name = state.current().unwrap().name.clone();
        terminal
            .draw(|f| state.render(f, &dex))
            .expect("windowed starter End render succeeds");
        assert_eq!(state.filter_recomputes, 0);
        assert!(state.scroll_offset > 0);
        let buf = terminal.backend().buffer();
        let rendered_text: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rendered_text.contains(&last_name),
            "expected windowed list at End to render '{last_name}'"
        );

        // Typing a search query invalidates and recomputes once
        state.handle_event(press(KeyCode::Char('f')));
        assert_eq!(state.filter_recomputes, 1);
        assert_eq!(state.scroll_offset, 0);

        // Subsequent renders/scrolls with same query hit cache
        terminal.draw(|f| state.render(f, &dex)).unwrap();
        state.handle_event(press(KeyCode::Down));
        terminal.draw(|f| state.render(f, &dex)).unwrap();
        assert_eq!(state.filter_recomputes, 1);

        // Switching gen filter via Tab invalidates and recomputes once
        state.handle_event(press(KeyCode::Tab));
        assert_eq!(state.filter_recomputes, 2);
    }
}
