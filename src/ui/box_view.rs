use crate::audio::{SfxKind, play_sfx};
use crate::config::AppConfig;
use crate::data::Pokedex;
use crate::data::species::pretty_item_key;
use crate::db::Store;
use crate::db::models::TrainerSnapshot;
use crate::game::GameEngine;
use crate::game::evolution::{PendingEvolution, all_ready_evolutions};
use crate::game::exp_progress_in_level;
use crate::ui::{
    EXP_CYAN, GB_GOLD, HP_GREEN, MUTED, POKE_RED, SHINY_GOLD, SOFT_WHITE, TerminalGuard,
    exp_bar_line, hearts_span, type_spans,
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
const MAX_NICKNAME_CHARS: usize = 16;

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
    pub rename_id: Option<i64>,
    pub evo_picker: Option<Vec<PendingEvolution>>,
    pub evo_selected: usize,
    pub message: Option<String>,
}

fn format_evolution_option(evo: &PendingEvolution, pokedex: &Pokedex) -> String {
    let target = pokedex
        .get(evo.to_species_id)
        .map(|s| s.name.as_str())
        .unwrap_or("?");
    match evo.consumed_item.as_deref() {
        Some(item_key) => format!("{} -> {target}", pretty_item_key(item_key)),
        None => format!("Level Up -> {target}"),
    }
}

fn is_ctrl_c(key: KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('c' | 'C'))
}

impl BoxViewState {
    /// Creates a `BoxViewState` with the active partner pre-selected in `snap.box_pokemon`.
    pub fn for_active_partner(snap: &TrainerSnapshot) -> Self {
        let selected = snap
            .active_partner
            .as_ref()
            .and_then(|active| snap.box_pokemon.iter().position(|m| m.id == active.id))
            .unwrap_or(0);
        Self {
            selected,
            ..Default::default()
        }
    }

    /// Handles bracketed paste text into the nickname buffer when renaming.
    pub fn handle_paste(&mut self, text: &str) {
        if !self.renaming {
            return;
        }
        let remaining = MAX_NICKNAME_CHARS.saturating_sub(self.rename_buf.chars().count());
        self.rename_buf
            .extend(text.chars().filter(|c| !c.is_control()).take(remaining));
    }
    pub fn render(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        snap: &TrainerSnapshot,
        pokedex: &Pokedex,
        clear_bg: bool,
    ) {
        self.cancel_stale_rename(snap);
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
            let ready_evos = all_ready_evolutions(mon, pokedex, &snap.inventory);

            let mut detail_lines = vec![
                Line::raw(""),
                Line::from(vec![
                    Span::styled(
                        format!("#{:04} {} ({}) ", mon.species_id, mon.display_name(sp_name), sp_name),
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

            if !ready_evos.is_empty() {
                let choices: Vec<String> = ready_evos
                    .iter()
                    .map(|evo| format_evolution_option(evo, pokedex))
                    .collect();
                detail_lines.push(Line::from(Span::styled(
                    format!("↑ Evolution Ready [e]: {}", choices.join(" | ")),
                    Style::default().fg(HP_GREEN).add_modifier(Modifier::BOLD),
                )));
            } else if mon.everstone {
                detail_lines.push(Line::from(Span::styled(
                    "Evolution paused by Everstone ([v] to remove)",
                    Style::default().fg(MUTED),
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
                if !picker.is_empty() && self.evo_selected >= picker.len() {
                    self.evo_selected = picker.len() - 1;
                }
                detail_lines.push(Line::raw(""));
                detail_lines.push(Line::from(Span::styled(
                    "Choose Evolution (↑/↓ + Enter, Esc cancel):",
                    Style::default().fg(GB_GOLD),
                )));
                for (i, evo) in picker.iter().enumerate() {
                    let prefix = if i == self.evo_selected { "▶ " } else { "  " };
                    detail_lines.push(Line::from(Span::styled(
                        format!("{prefix}{}", format_evolution_option(evo, pokedex)),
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

    fn cancel_stale_rename(&mut self, snap: &TrainerSnapshot) -> bool {
        if self.renaming
            && self.rename_id.is_some()
            && self.rename_id != snap.box_pokemon.get(self.selected).map(|mon| mon.id)
        {
            self.renaming = false;
            self.rename_id = None;
            self.rename_buf.clear();
            self.message = Some("Rename cancelled. The selected Pokemon changed.".to_owned());
            return true;
        }
        false
    }

    pub fn handle_key(
        &mut self,
        key: KeyEvent,
        store: &mut Store,
        snap: &TrainerSnapshot,
        pokedex: &Pokedex,
        config: &AppConfig,
    ) -> Result<BoxAction> {
        if is_ctrl_c(key) {
            return Ok(BoxAction::Close);
        }

        if self.cancel_stale_rename(snap) {
            return Ok(BoxAction::None);
        }
        if self.renaming {
            match key.code {
                KeyCode::Esc => {
                    self.renaming = false;
                    self.rename_buf.clear();
                }
                KeyCode::Enter => {
                    if let Some(id) = self.rename_id.take() {
                        if let Err(err) =
                            GameEngine::set_nickname(store, id, Some(&self.rename_buf))
                        {
                            self.renaming = false;
                            self.message = Some(format!("Rename failed: {err}"));
                            return Ok(BoxAction::None);
                        }
                        self.renaming = false;
                        self.message = Some("Nickname updated!".to_string());
                        return Ok(BoxAction::Mutated("Nickname updated!".to_string()));
                    }
                }
                KeyCode::Backspace => {
                    self.rename_buf.pop();
                }
                KeyCode::Char('u' | 'U') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.rename_buf.clear();
                }
                KeyCode::Char(c)
                    if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && self.rename_buf.chars().count() < MAX_NICKNAME_CHARS =>
                {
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
                KeyCode::Up | KeyCode::Char('k') => {
                    self.evo_selected = self.evo_selected.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if self.evo_selected + 1 < picker.len() {
                        self.evo_selected += 1;
                    }
                }
                KeyCode::Enter => {
                    if let Some(pending) = picker.get(self.evo_selected).cloned() {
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
                    self.rename_id = Some(mon.id);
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
                    if mon.everstone {
                        self.message = Some(
                            "Holding an Everstone — press [v] to remove it before evolving."
                                .to_string(),
                        );
                        return Ok(BoxAction::None);
                    }
                    let evos = all_ready_evolutions(mon, pokedex, &snap.inventory);
                    if evos.is_empty() {
                        self.message = Some(
                            "Not ready to evolve yet (needs level or Stone/Link Cable)."
                                .to_string(),
                        );
                    } else if evos.len() == 1 {
                        return Ok(BoxAction::TriggerEvolution(
                            evos.into_iter().next().unwrap(),
                        ));
                    } else {
                        self.evo_selected = 0;
                        self.evo_picker = Some(evos);
                    }
                }
            }
            _ => {}
        }
        let _ = config;
        Ok(BoxAction::None)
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

pub fn run_standalone_box(
    store: &mut Store,
    pokedex: &Pokedex,
    config: &AppConfig,
) -> Result<()> {
    let mut guard = TerminalGuard::enter()?;
    let mut snap = store.load_snapshot()?;
    let mut state = BoxViewState::for_active_partner(&snap);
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
                    if state.renaming {
                        state.handle_paste(&text);
                        dirty = true;
                    }
                }
                Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
                    dirty = true;
                    match state.handle_key(key, store, &snap, pokedex, config)? {
                        BoxAction::Close => return Ok(()),
                        BoxAction::Mutated(_) => {
                            snap = store.load_snapshot()?;
                            known_revision = snap.profile.revision;
                            last_rev_poll = Instant::now();
                        }
                        BoxAction::TriggerEvolution(pending) => {
                            match GameEngine::complete_evolution(store, pokedex, &pending) {
                                Ok(evolved_name) => {
                                    play_sfx(&config.audio, SfxKind::Evolution);
                                    state.message = Some(format!(
                                        "Congratulations! Evolved into {evolved_name}!"
                                    ));
                                }
                                Err(err) => {
                                    state.message = Some(err.to_string());
                                }
                            }
                            snap = store.load_snapshot()?;
                            known_revision = snap.profile.revision;
                            last_rev_poll = Instant::now();
                        }
                        BoxAction::None => {}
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
    use crate::game::exp_for_level;
    use crossterm::event::KeyEventState;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tempfile::TempDir;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    fn key_with(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    fn insert_mon(store: &mut Store, species_id: u16, level: u8, everstone: bool) -> i64 {
        store
            .transact(|tx| {
                tx.execute(
                    "INSERT INTO pokemon (species_id, nickname, level, exp, is_shiny, friendship, everstone, caught_at, caught_via)
                     VALUES (?1, NULL, ?2, ?3, 0, 50, ?4, '2026-01-01T00:00:00Z', 'test')",
                    rusqlite::params![
                        species_id as i64,
                        level as i64,
                        exp_for_level(level) as i64,
                        if everstone { 1 } else { 0 }
                    ],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .unwrap()
    }

    fn render_box_text(
        state: &mut BoxViewState,
        snap: &TrainerSnapshot,
        dex: &Pokedex,
    ) -> String {
        let mut term = Terminal::new(TestBackend::new(110, 32)).unwrap();
        term.draw(|f| state.render(f, f.area(), snap, dex, false))
            .unwrap();
        let buf = term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn box_for_active_partner_selects_active_pokemon_index() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("save.db");
        let mut store = Store::open(&db_path, "Red").unwrap();
        let dex = Pokedex::load(&[1]).unwrap();
        GameEngine::choose_starter(&mut store, &dex, 1, None, 256).unwrap();
        let second_id = insert_mon(&mut store, 4, 10, false);
        let third_id = insert_mon(&mut store, 7, 10, false);
        GameEngine::switch_partner(&mut store, third_id).unwrap();

        let snap = store.load_snapshot().unwrap();
        assert_eq!(BoxViewState::for_active_partner(&snap).selected, 2);

        GameEngine::switch_partner(&mut store, second_id).unwrap();
        let snap2 = store.load_snapshot().unwrap();
        assert_eq!(BoxViewState::for_active_partner(&snap2).selected, 1);

        // Falls back to 0 when no active partner exists
        let mut empty_snap = snap2;
        empty_snap.active_partner = None;
        assert_eq!(BoxViewState::for_active_partner(&empty_snap).selected, 0);
    }

    #[test]
    fn box_everstone_hides_level_and_item_evolutions_in_render_and_key() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("save.db");
        let mut store = Store::open(&db_path, "Red").unwrap();
        let dex = Pokedex::load(&[1, 2]).unwrap();
        let cfg = AppConfig::default();
        // Slowpoke at Lv 37 with King's Rock in bag, holding Everstone
        insert_mon(&mut store, 79, 37, true);
        store
            .transact(|tx| crate::db::add_inventory(tx, "kings_rock", 1))
            .unwrap();

        let snap = store.load_snapshot().unwrap();
        let mut state = BoxViewState::default();

        let rendered = render_box_text(&mut state, &snap, &dex);
        assert!(
            !rendered.contains("Evolution Ready"),
            "Everstone must hide ready evolution indicator, got:\n{rendered}"
        );
        assert!(rendered.contains("Everstone"));

        let action = state
            .handle_key(press(KeyCode::Char('e')), &mut store, &snap, &dex, &cfg)
            .unwrap();
        assert!(matches!(action, BoxAction::None));
        assert!(state.evo_picker.is_none());
        assert!(
            state
                .message
                .as_deref()
                .is_some_and(|m| m.contains("Everstone"))
        );
    }

    #[test]
    fn box_tyrogue_branched_level_evolutions_open_picker_and_trigger_selected() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("save.db");
        let mut store = Store::open(&db_path, "Red").unwrap();
        let dex = Pokedex::load(&[1, 2]).unwrap();
        let cfg = AppConfig::default();
        // Tyrogue (#236) at Lv 20 -> Hitmonlee (106), Hitmonchan (107), Hitmontop (237)
        let tyrogue_id = insert_mon(&mut store, 236, 20, false);

        let snap = store.load_snapshot().unwrap();
        let mut state = BoxViewState::default();

        let act = state
            .handle_key(press(KeyCode::Char('e')), &mut store, &snap, &dex, &cfg)
            .unwrap();
        assert!(matches!(act, BoxAction::None));
        let picker = state.evo_picker.as_ref().expect("picker should open for Tyrogue");
        assert_eq!(picker.len(), 3);
        let targets: Vec<u16> = picker.iter().map(|e| e.to_species_id).collect();
        assert_eq!(targets, vec![106, 107, 237]);
        assert!(picker.iter().all(|e| e.consumed_item.is_none()));

        let rendered = render_box_text(&mut state, &snap, &dex);
        assert!(rendered.contains("Hitmonlee"));
        assert!(rendered.contains("Hitmonchan"));
        assert!(rendered.contains("Hitmontop"));

        // Move down twice to Hitmontop (#237) and confirm
        state
            .handle_key(press(KeyCode::Down), &mut store, &snap, &dex, &cfg)
            .unwrap();
        state
            .handle_key(press(KeyCode::Down), &mut store, &snap, &dex, &cfg)
            .unwrap();
        let chosen = state
            .handle_key(press(KeyCode::Enter), &mut store, &snap, &dex, &cfg)
            .unwrap();
        match chosen {
            BoxAction::TriggerEvolution(p) => {
                assert_eq!(p.pokemon_id, tyrogue_id);
                assert_eq!(p.from_species_id, 236);
                assert_eq!(p.to_species_id, 237);
                assert_eq!(p.consumed_item, None);
            }
            other => panic!("expected TriggerEvolution for Hitmontop, got {other:?}"),
        }
        assert!(state.evo_picker.is_none());
    }

    #[test]
    fn box_slowpoke_mixed_level_and_item_evolutions_open_picker() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("save.db");
        let mut store = Store::open(&db_path, "Red").unwrap();
        let dex = Pokedex::load(&[1, 2]).unwrap();
        let cfg = AppConfig::default();
        // Slowpoke (#79) at Lv 37 + King's Rock -> Slowbro (80, Level) AND Slowking (199, King's Rock)
        insert_mon(&mut store, 79, 37, false);
        store
            .transact(|tx| crate::db::add_inventory(tx, "kings_rock", 1))
            .unwrap();

        let snap = store.load_snapshot().unwrap();
        let mut state = BoxViewState::default();

        let act = state
            .handle_key(press(KeyCode::Char('e')), &mut store, &snap, &dex, &cfg)
            .unwrap();
        assert!(matches!(act, BoxAction::None));
        let picker = state
            .evo_picker
            .as_ref()
            .expect("picker should show both Slowbro and Slowking");
        assert_eq!(picker.len(), 2);
        assert_eq!(picker[0].to_species_id, 80);
        assert_eq!(picker[0].consumed_item, None);
        assert_eq!(picker[1].to_species_id, 199);
        assert_eq!(picker[1].consumed_item.as_deref(), Some("kings_rock"));

        // Choose Slowking (second option)
        state
            .handle_key(press(KeyCode::Down), &mut store, &snap, &dex, &cfg)
            .unwrap();
        let chosen = state
            .handle_key(press(KeyCode::Enter), &mut store, &snap, &dex, &cfg)
            .unwrap();
        match chosen {
            BoxAction::TriggerEvolution(p) => {
                assert_eq!(p.from_species_id, 79);
                assert_eq!(p.to_species_id, 199);
                assert_eq!(p.consumed_item.as_deref(), Some("kings_rock"));
            }
            other => panic!("expected Slowking TriggerEvolution, got {other:?}"),
        }
    }

    #[test]
    fn box_handle_paste_sanitizes_control_chars_and_caps_16_chars() {
        let mut state = BoxViewState::default();
        // Ignored when not renaming
        state.handle_paste("Sparky");
        assert!(state.rename_buf.is_empty());

        state.renaming = true;
        state.handle_paste("ピ\nカ\r\tチュウ★é漢字あいうえおệňEXTRA");
        assert_eq!(state.rename_buf, "ピカチュウ★é漢字あいうえおệň");
        assert_eq!(state.rename_buf.chars().count(), 16);
    }

    #[test]
    fn box_ctrl_c_closes_and_ctrl_keys_do_not_insert_literals() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("save.db");
        let mut store = Store::open(&db_path, "Red").unwrap();
        let dex = Pokedex::load(&[1]).unwrap();
        let cfg = AppConfig::default();
        GameEngine::choose_starter(&mut store, &dex, 25, None, 256).unwrap();
        let snap = store.load_snapshot().unwrap();
        let mut state = BoxViewState::default();

        // Ctrl+C outside rename mode closes Box
        let act = state
            .handle_key(
                key_with(KeyCode::Char('c'), KeyModifiers::CONTROL),
                &mut store,
                &snap,
                &dex,
                &cfg,
            )
            .unwrap();
        assert!(matches!(act, BoxAction::Close));

        // Inside rename mode: Ctrl+W / Alt+x do not insert literals, Ctrl+U clears, Ctrl+C closes
        state
            .handle_key(press(KeyCode::Char('n')), &mut store, &snap, &dex, &cfg)
            .unwrap();
        state
            .handle_key(press(KeyCode::Char('A')), &mut store, &snap, &dex, &cfg)
            .unwrap();
        state
            .handle_key(
                key_with(KeyCode::Char('w'), KeyModifiers::CONTROL),
                &mut store,
                &snap,
                &dex,
                &cfg,
            )
            .unwrap();
        state
            .handle_key(
                key_with(KeyCode::Char('x'), KeyModifiers::ALT),
                &mut store,
                &snap,
                &dex,
                &cfg,
            )
            .unwrap();
        assert_eq!(state.rename_buf, "A");

        state
            .handle_key(
                key_with(KeyCode::Char('u'), KeyModifiers::CONTROL),
                &mut store,
                &snap,
                &dex,
                &cfg,
            )
            .unwrap();
        assert!(state.rename_buf.is_empty());

        let act = state
            .handle_key(
                key_with(KeyCode::Char('c'), KeyModifiers::CONTROL),
                &mut store,
                &snap,
                &dex,
                &cfg,
            )
            .unwrap();
        assert!(matches!(act, BoxAction::Close));
        assert!(state.rename_buf.is_empty());
    }

    #[test]
    fn box_rename_unicode_nickname_allows_16_chars_and_rejects_17th() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("save.db");
        let mut store = Store::open(&db_path, "Red").unwrap();
        let dex = Pokedex::load(&[1]).unwrap();
        let cfg = AppConfig::default();
        GameEngine::choose_starter(&mut store, &dex, 25, None, 256).unwrap();

        let snap = store.load_snapshot().unwrap();
        let mut state = BoxViewState::default();

        // Enter rename mode
        state
            .handle_key(press(KeyCode::Char('n')), &mut store, &snap, &dex, &cfg)
            .unwrap();
        assert!(state.renaming);

        // 16 multi-byte Unicode characters (> 16 UTF-8 bytes)
        let sixteen_unicode = "ピカチュウ★é漢字あいうえおệň";
        assert_eq!(sixteen_unicode.chars().count(), 16);
        assert!(sixteen_unicode.len() > 16);

        for c in sixteen_unicode.chars() {
            state
                .handle_key(press(KeyCode::Char(c)), &mut store, &snap, &dex, &cfg)
                .unwrap();
        }
        assert_eq!(state.rename_buf, sixteen_unicode);
        assert_eq!(state.rename_buf.chars().count(), 16);

        // 17th character (ASCII or multi-byte) must be rejected
        state
            .handle_key(press(KeyCode::Char('!')), &mut store, &snap, &dex, &cfg)
            .unwrap();
        state
            .handle_key(press(KeyCode::Char('漢')), &mut store, &snap, &dex, &cfg)
            .unwrap();
        assert_eq!(state.rename_buf, sixteen_unicode);
        assert_eq!(state.rename_buf.chars().count(), 16);

        // Confirm saves full 16-char Unicode nickname
        let action = state
            .handle_key(press(KeyCode::Enter), &mut store, &snap, &dex, &cfg)
            .unwrap();
        assert!(matches!(action, BoxAction::Mutated(_)));
        let updated = store.load_snapshot().unwrap();
        assert_eq!(
            updated.active_partner.unwrap().nickname.as_deref(),
            Some(sixteen_unicode)
        );
    }

    #[test]
    fn standalone_box_revision_poll_reloads_only_after_interval_and_revision_change() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("save.db");
        let mut store = Store::open(&db_path, "Red").unwrap();
        let dex = Pokedex::load(&[1]).unwrap();
        GameEngine::choose_starter(&mut store, &dex, 25, None, 256).unwrap();

        let mut snap = store.load_snapshot().unwrap();
        let mut known_rev = snap.profile.revision;
        let t0 = Instant::now();
        let mut last_poll = t0;

        // Before 500ms interval -> no reload
        assert!(
            !poll_standalone_revision(
                &store,
                &mut snap,
                &mut known_rev,
                &mut last_poll,
                t0 + Duration::from_millis(200),
            )
            .unwrap()
        );
        assert_eq!(last_poll, t0);

        // At 500ms with unchanged revision -> polls revision, skips reload
        let t1 = t0 + STANDALONE_REV_POLL_INTERVAL;
        assert!(
            !poll_standalone_revision(&store, &mut snap, &mut known_rev, &mut last_poll, t1)
                .unwrap()
        );
        assert_eq!(last_poll, t1);

        // External write bumps revision
        let mut external = Store::open(&db_path, "Red").unwrap();
        let mon_id = snap.box_pokemon[0].id;
        GameEngine::set_nickname(&mut external, mon_id, Some("Sparky")).unwrap();

        // Still inside 500ms cooldown -> does not reload early
        assert!(
            !poll_standalone_revision(
                &store,
                &mut snap,
                &mut known_rev,
                &mut last_poll,
                t1 + Duration::from_millis(100),
            )
            .unwrap()
        );
        assert_eq!(snap.box_pokemon[0].nickname, None);

        // After 500ms -> detects new revision and reloads snapshot
        let t2 = t1 + STANDALONE_REV_POLL_INTERVAL;
        assert!(
            poll_standalone_revision(&store, &mut snap, &mut known_rev, &mut last_poll, t2)
                .unwrap()
        );
        assert_eq!(snap.box_pokemon[0].nickname.as_deref(), Some("Sparky"));
        assert_eq!(known_rev, snap.profile.revision);

        // Subsequent poll with stable revision does not reload again
        let t3 = t2 + STANDALONE_REV_POLL_INTERVAL;
        assert!(
            !poll_standalone_revision(&store, &mut snap, &mut known_rev, &mut last_poll, t3)
                .unwrap()
        );
    }
}
