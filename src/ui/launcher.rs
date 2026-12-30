use crate::audio::{SfxKind, play_sfx};
use crate::config::{AppConfig, AppPaths, PacingPreset};
use crate::data::Pokedex;
use crate::db::Store;
use crate::db::models::TrainerSnapshot;
use crate::game::encounter::{format_countdown, wild_remaining_secs};
use crate::game::evolution::all_ready_evolutions;
use crate::game::{GameEngine, exp_progress_in_level, streak_multiplier};
use crate::pet;
use crate::signals::adapters::is_cli_available;
use crate::ui::box_view::{BoxAction, BoxViewState};
use crate::ui::dex_view::DexViewState;
use crate::ui::mart_view::MartViewState;
use crate::ui::{
    EXP_CYAN, GB_GOLD, HP_GREEN, MUTED, POKE_RED, SHINY_GOLD, SOFT_WHITE, TerminalGuard,
    centered_rect, exp_bar_line, hearts_span, type_spans,
};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const PROVIDERS: &[&str] = &["claude", "codex", "agy", "gemini"];
pub const LAUNCHER_REV_POLL_INTERVAL: Duration = Duration::from_millis(500);
pub const LAUNCHER_PET_POLL_INTERVAL: Duration = Duration::from_secs(2);
pub const LAUNCHER_COUNTDOWN_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub enum LauncherChoice {
    LaunchCli {
        provider: String,
        program: String,
        args: Vec<String>,
        cwd: PathBuf,
    },
    LaunchGui,
    ResetRequested,
    PrintCard,
    Quit,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LauncherMetrics {
    pub snapshot_loads: usize,
    pub revision_polls: usize,
    pub cli_checks: usize,
    pub pet_status_polls: usize,
    pub redraws: usize,
}

enum SubView {
    Menu,
    Box(BoxViewState),
    Dex(DexViewState),
    Mart(MartViewState),
    CustomCmd(String),
    ChangeDir(String),
    ConfirmReset,
}

/// Stateful controller for the terminal launcher dashboard.
/// Retains the trainer snapshot across frames, caches CLI availability and GUI running status,
/// polls lightweight revision numbers on a timer, updates wild countdowns on 1-second boundaries,
/// and marks frames dirty only on actual input, resize, status, or data changes.
pub struct LauncherController {
    pub snapshot: TrainerSnapshot,
    pub known_revision: i64,
    pub active_cwd: PathBuf,
    pub selected: usize,
    pub status_msg: Option<String>,
    pub pet_running: bool,
    pub dirty: bool,
    pub metrics: LauncherMetrics,
    subview: SubView,
    cli_cache: HashMap<&'static str, (String, bool)>,
    last_rev_poll: Instant,
    last_pet_poll: Instant,
    last_countdown_check: Instant,
    displayed_wild_secs: Option<i64>,
}

impl LauncherController {
    pub fn new(
        store: &Store,
        pokedex: &Pokedex,
        config: &AppConfig,
        paths: &AppPaths,
        active_cwd: PathBuf,
        now: Instant,
    ) -> Result<Self> {
        let snapshot = store.load_snapshot()?;
        let known_revision = snapshot.profile.revision;
        let displayed_wild_secs = snapshot
            .wild_encounter
            .as_ref()
            .and_then(|w| wild_remaining_secs(w, pokedex))
            .map(|s| s.max(0));
        let pet_running = pet::is_pet_running(paths);

        let mut metrics = LauncherMetrics {
            snapshot_loads: 1,
            pet_status_polls: 1,
            ..Default::default()
        };

        let mut cli_cache = HashMap::with_capacity(PROVIDERS.len());
        for &provider in PROVIDERS {
            let bin = config.resolve_cli_bin(provider);
            let avail = is_cli_available(&bin);
            metrics.cli_checks += 1;
            cli_cache.insert(provider, (bin, avail));
        }

        Ok(Self {
            snapshot,
            known_revision,
            active_cwd,
            selected: 0,
            status_msg: None,
            pet_running,
            dirty: true,
            metrics,
            subview: SubView::Menu,
            cli_cache,
            last_rev_poll: now,
            last_pet_poll: now,
            last_countdown_check: now,
            displayed_wild_secs,
        })
    }

    pub fn cached_cli_available(&self, provider: &str) -> bool {
        self.cli_cache
            .get(provider)
            .map(|(_, avail)| *avail)
            .unwrap_or(false)
    }

    /// Refreshes cached CLI availability for all known providers (e.g. on explicit `[r]` refresh).
    pub fn refresh_all_cli_availability(&mut self, config: &AppConfig) {
        for &provider in PROVIDERS {
            let bin = config.resolve_cli_bin(provider);
            let avail = is_cli_available(&bin);
            self.metrics.cli_checks += 1;
            let changed = self
                .cli_cache
                .insert(provider, (bin, avail))
                .is_none_or(|(_, prev)| prev != avail);
            if changed {
                self.dirty = true;
            }
        }
    }

    /// Re-checks CLI entries whose configured command path changed since last cache population.
    fn sync_cli_config_changes(&mut self, config: &AppConfig) {
        for &provider in PROVIDERS {
            let bin = config.resolve_cli_bin(provider);
            let needs_check = self
                .cli_cache
                .get(provider)
                .is_none_or(|(cached_bin, _)| cached_bin != &bin);
            if needs_check {
                let avail = is_cli_available(&bin);
                self.metrics.cli_checks += 1;
                self.cli_cache.insert(provider, (bin, avail));
                self.dirty = true;
            }
        }
    }

    /// Rechecks a single selected provider right before spawning it.
    pub fn recheck_provider_before_launch(&mut self, provider: &str, config: &AppConfig) -> (String, bool) {
        let bin = config.resolve_cli_bin(provider);
        let avail = is_cli_available(&bin);
        self.metrics.cli_checks += 1;
        if let Some(&key) = PROVIDERS.iter().find(|&&p| p == provider)
            && self
                .cli_cache
                .insert(key, (bin.clone(), avail))
                .is_none_or(|(_, prev)| prev != avail)
        {
            self.dirty = true;
        }
        (bin, avail)
    }

    /// Reloads the full trainer snapshot after a confirmed mutation or revision bump.
    pub fn reload_snapshot(&mut self, store: &Store, pokedex: &Pokedex) -> Result<()> {
        self.snapshot = store.load_snapshot()?;
        self.known_revision = self.snapshot.profile.revision;
        self.displayed_wild_secs = self
            .snapshot
            .wild_encounter
            .as_ref()
            .and_then(|w| wild_remaining_secs(w, pokedex))
            .map(|s| s.max(0));
        self.metrics.snapshot_loads += 1;
        self.dirty = true;
        Ok(())
    }

    /// Periodic non-blocking maintenance tick.
    /// Returns `true` if any visible state changed and a redraw is now needed.
    pub fn tick(
        &mut self,
        now: Instant,
        store: &Store,
        pokedex: &Pokedex,
        config: &AppConfig,
        paths: &AppPaths,
    ) -> Result<bool> {
        self.sync_cli_config_changes(config);

        if now.duration_since(self.last_rev_poll) >= LAUNCHER_REV_POLL_INTERVAL {
            self.last_rev_poll = now;
            self.metrics.revision_polls += 1;
            let rev = store.revision()?;
            if rev != self.known_revision {
                self.reload_snapshot(store, pokedex)?;
            }
        }

        if now.duration_since(self.last_pet_poll) >= LAUNCHER_PET_POLL_INTERVAL {
            self.last_pet_poll = now;
            self.metrics.pet_status_polls += 1;
            let running = pet::is_pet_running(paths);
            if running != self.pet_running {
                self.pet_running = running;
                self.dirty = true;
            }
        }

        if self.snapshot.wild_encounter.is_some()
            && now.duration_since(self.last_countdown_check) >= LAUNCHER_COUNTDOWN_INTERVAL
        {
            self.last_countdown_check = now;
            let cur_secs = self
                .snapshot
                .wild_encounter
                .as_ref()
                .and_then(|w| wild_remaining_secs(w, pokedex))
                .map(|s| s.max(0));
            if cur_secs != self.displayed_wild_secs {
                self.displayed_wild_secs = cur_secs;
                self.dirty = true;
            }
        }

        Ok(self.dirty)
    }

    /// Expires the active wild encounter in SQLite once its countdown reaches `0` (or remaining
    /// seconds `<= 0`), reloading the snapshot and marking the launcher dirty.
    /// Avoids opening any SQLite write transaction when no wild encounter is due.
    pub fn expire_wild_if_due(&mut self, store: &mut Store, pokedex: &Pokedex) -> Result<bool> {
        let Some(ref wild) = self.snapshot.wild_encounter else {
            return Ok(false);
        };
        let due = self.displayed_wild_secs == Some(0)
            || wild_remaining_secs(wild, pokedex).is_some_and(|rem| rem <= 0);
        if !due {
            return Ok(false);
        }

        if let Some((_, fled_name, _)) =
            GameEngine::expire_wild_encounter_if_needed(store, pokedex)?
        {
            self.reload_snapshot(store, pokedex)?;
            self.status_msg = Some(format!("Wild {fled_name} wandered off!"));
            return Ok(true);
        }

        if store.revision()? != self.known_revision {
            self.reload_snapshot(store, pokedex)?;
            return Ok(true);
        }

        let cur_secs = self
            .snapshot
            .wild_encounter
            .as_ref()
            .and_then(|w| wild_remaining_secs(w, pokedex))
            .map(|s| s.max(0));
        if cur_secs != self.displayed_wild_secs {
            self.displayed_wild_secs = cur_secs;
            self.dirty = true;
        }
        Ok(false)
    }

    /// Computes how long `event::poll` should wait before the next due timer boundary.
    pub fn next_poll_timeout(&self, now: Instant) -> Duration {
        let rev_rem = LAUNCHER_REV_POLL_INTERVAL
            .saturating_sub(now.duration_since(self.last_rev_poll));
        let pet_rem = LAUNCHER_PET_POLL_INTERVAL
            .saturating_sub(now.duration_since(self.last_pet_poll));
        let mut wait = rev_rem.min(pet_rem);
        if self.snapshot.wild_encounter.is_some() {
            let cd_rem = LAUNCHER_COUNTDOWN_INTERVAL
                .saturating_sub(now.duration_since(self.last_countdown_check));
            wait = wait.min(cd_rem);
        }
        wait.clamp(Duration::from_millis(25), Duration::from_millis(250))
    }

    pub fn build_menu_items(&self, pokedex: &Pokedex, config: &AppConfig) -> Vec<(String, String, bool)> {
        let ready_label = |provider: &str| {
            if self.cached_cli_available(provider) {
                "ready"
            } else {
                "not on PATH"
            }
        };
        vec![
            (
                "open_gui".to_string(),
                "Open Native Visual GUI (Floating Pet + Trainer Hub)".to_string(),
                true,
            ),
            (
                "claude".to_string(),
                format!("Launch Claude Code  ({})", ready_label("claude")),
                true,
            ),
            (
                "codex".to_string(),
                format!("Launch Codex CLI    ({})", ready_label("codex")),
                true,
            ),
            (
                "agy".to_string(),
                format!("Launch Antigravity  ({})", ready_label("agy")),
                true,
            ),
            (
                "gemini".to_string(),
                format!("Launch Gemini CLI   ({})", ready_label("gemini")),
                true,
            ),
            (
                "custom".to_string(),
                "Wrap Custom Command / Shell...".to_string(),
                true,
            ),
            (
                "cwd".to_string(),
                format!("Change Working Directory ({})", self.active_cwd.display()),
                false,
            ),
            (
                "box".to_string(),
                format!(
                    "PC Box — Switch Partner / Evolve ({} caught)",
                    self.snapshot.box_pokemon.len()
                ),
                false,
            ),
            (
                "dex".to_string(),
                format!(
                    "Pokedex ({}/{} lifetime caught, ★{} shiny)",
                    self.snapshot.caught_species_count(),
                    pokedex.lifetime_count(),
                    self.snapshot.shiny_species_count()
                ),
                false,
            ),
            (
                "mart".to_string(),
                format!("PokeMart ({} PokeCoins)", self.snapshot.profile.pokecoins),
                false,
            ),
            (
                "card".to_string(),
                "Print Clean Text Trainer Card".to_string(),
                false,
            ),
            (
                "pacing".to_string(),
                format!("EXP Pacing: [{}]", config.gameplay.pacing.label()),
                false,
            ),
            (
                "audio".to_string(),
                format!(
                    "8-bit Chimes: [{}]",
                    if config.audio.enabled { "ON" } else { "OFF" }
                ),
                false,
            ),
            (
                "reset".to_string(),
                "Reset Save & Choose New Starter...".to_string(),
                false,
            ),
            ("quit".to_string(), "Quit".to_string(), false),
        ]
    }

    /// Handles a terminal event (keyboard, paste, or resize) and returns an optional `LauncherChoice`.
    pub fn handle_event(
        &mut self,
        ev: Event,
        store: &mut Store,
        pokedex: &Pokedex,
        config: &mut AppConfig,
        paths: &AppPaths,
    ) -> Result<Option<LauncherChoice>> {
        match ev {
            Event::Resize(_, _) => {
                self.dirty = true;
                Ok(None)
            }
            Event::Paste(text) => {
                self.handle_paste(&text);
                Ok(None)
            }
            Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
                self.dirty = true;
                self.handle_key(key, store, pokedex, config, paths)
            }
            _ => Ok(None),
        }
    }

    fn handle_paste(&mut self, text: &str) {
        match &mut self.subview {
            SubView::Box(st) => {
                if st.renaming {
                    st.handle_paste(text);
                    self.dirty = true;
                }
            }
            SubView::Dex(st) => {
                if st.searching {
                    st.handle_paste(text);
                    self.dirty = true;
                }
            }
            SubView::CustomCmd(buf) | SubView::ChangeDir(buf) => {
                let mut added = false;
                for c in text.chars().filter(|c| !c.is_control()) {
                    buf.push(c);
                    added = true;
                }
                if added {
                    self.dirty = true;
                }
            }
            SubView::Menu | SubView::Mart(_) | SubView::ConfirmReset => {}
        }
    }

    fn handle_key(
        &mut self,
        key: KeyEvent,
        store: &mut Store,
        pokedex: &Pokedex,
        config: &mut AppConfig,
        paths: &AppPaths,
    ) -> Result<Option<LauncherChoice>> {
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c' | 'C'))
        {
            return Ok(Some(LauncherChoice::Quit));
        }

        let mut needs_reload = false;
        let menu_items = self.build_menu_items(pokedex, config);

        match &mut self.subview {
            SubView::Box(st) => match st.handle_key(key, store, &self.snapshot, pokedex, config)? {
                BoxAction::Close => self.subview = SubView::Menu,
                BoxAction::TriggerEvolution(pending) => {
                    match GameEngine::complete_evolution(store, pokedex, &pending) {
                        Ok(evolved) => {
                            play_sfx(&config.audio, SfxKind::Evolution);
                            st.message =
                                Some(format!("Congratulations! Evolved into {evolved}!"));
                            needs_reload = true;
                        }
                        Err(err) => {
                            st.message = Some(err.to_string());
                            needs_reload = true;
                        }
                    }
                }
                BoxAction::Mutated(_) => {
                    needs_reload = true;
                }
                BoxAction::None => {}
            },
            SubView::Dex(st) => {
                if st.handle_key(key, pokedex) {
                    self.subview = SubView::Menu;
                }
            }
            SubView::Mart(st) => {
                let (close, mutated) = st.handle_key(key, store);
                if mutated {
                    needs_reload = true;
                }
                if close {
                    self.subview = SubView::Menu;
                }
            }
            SubView::CustomCmd(buf) => match key.code {
                KeyCode::Esc => self.subview = SubView::Menu,
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Enter => {
                    let trimmed = buf.trim().to_string();
                    if !trimmed.is_empty() {
                        let mut parts = trimmed.split_whitespace();
                        if let Some(prog) = parts.next() {
                            let args: Vec<String> = parts.map(String::from).collect();
                            return Ok(Some(LauncherChoice::LaunchCli {
                                provider: prog.to_string(),
                                program: prog.to_string(),
                                args,
                                cwd: self.active_cwd.clone(),
                            }));
                        }
                    }
                    self.subview = SubView::Menu;
                }
                KeyCode::Char('u' | 'U') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    buf.clear();
                }
                KeyCode::Char(c)
                    if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    buf.push(c);
                }
                _ => {}
            },
            SubView::ChangeDir(buf) => match key.code {
                KeyCode::Esc => self.subview = SubView::Menu,
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Enter => {
                    let candidate = expand_tilde(buf.trim());
                    if candidate.is_dir() {
                        self.active_cwd = candidate;
                        self.status_msg = Some(format!(
                            "Working directory set to {}",
                            self.active_cwd.display()
                        ));
                    } else {
                        self.status_msg = Some(format!(
                            "Directory not found: {}",
                            candidate.display()
                        ));
                    }
                    self.subview = SubView::Menu;
                }
                KeyCode::Char('u' | 'U') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    buf.clear();
                }
                KeyCode::Char(c)
                    if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    buf.push(c);
                }
                _ => {}
            },
            SubView::ConfirmReset => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    GameEngine::reset_save(store, paths, config, false)?;
                    return Ok(Some(LauncherChoice::ResetRequested));
                }
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    self.subview = SubView::Menu;
                }
                _ => {}
            },
            SubView::Menu => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => return Ok(Some(LauncherChoice::Quit)),
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    self.refresh_all_cli_availability(config);
                    self.pet_running = pet::is_pet_running(paths);
                    self.metrics.pet_status_polls += 1;
                    self.last_pet_poll = Instant::now();
                    needs_reload = true;
                    self.status_msg = Some("Refreshed CLI availability, save data, and GUI status.".to_string());
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.selected = self.selected.saturating_sub(1);
                    self.status_msg = None;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if self.selected + 1 < menu_items.len() {
                        self.selected += 1;
                    }
                    self.status_msg = None;
                }
                KeyCode::Enter => {
                    let key_id = menu_items[self.selected].0.as_str();
                    match key_id {
                        "open_gui" => return Ok(Some(LauncherChoice::LaunchGui)),
                        "claude" | "codex" | "agy" | "gemini" => {
                            let (bin, avail) = self.recheck_provider_before_launch(key_id, config);
                            if !avail {
                                self.status_msg = Some(format!(
                                    "'{bin}' was not found on PATH. Install it or set cli_bins.{key_id} in config.toml."
                                ));
                            } else {
                                return Ok(Some(LauncherChoice::LaunchCli {
                                    provider: key_id.to_string(),
                                    program: bin,
                                    args: Vec::new(),
                                    cwd: self.active_cwd.clone(),
                                }));
                            }
                        }
                        "custom" => {
                            let default_shell = std::env::var("SHELL")
                                .unwrap_or_else(|_| "zsh".to_string());
                            self.subview = SubView::CustomCmd(default_shell);
                        }
                        "cwd" => {
                            self.subview = SubView::ChangeDir(self.active_cwd.display().to_string());
                        }
                        "box" => {
                            self.subview =
                                SubView::Box(BoxViewState::for_active_partner(&self.snapshot));
                        }
                        "dex" => self.subview = SubView::Dex(DexViewState::default()),
                        "mart" => self.subview = SubView::Mart(MartViewState::default()),
                        "card" => return Ok(Some(LauncherChoice::PrintCard)),
                        "pacing" => {
                            if let Err(err) = config.update(paths, |cfg| {
                                cfg.gameplay.pacing = match cfg.gameplay.pacing {
                                    PacingPreset::Fast => PacingPreset::Normal,
                                    PacingPreset::Normal => PacingPreset::Slow,
                                    PacingPreset::Slow => PacingPreset::Fast,
                                }
                            }) {
                                self.status_msg = Some(format!("Settings not saved: {err}"));
                                return Ok(None);
                            }
                            self.status_msg = Some(format!(
                                "Saved EXP pacing: {}",
                                config.gameplay.pacing.label()
                            ));
                        }
                        "audio" => {
                            if let Err(err) =
                                config.update(paths, |cfg| cfg.audio.enabled = !cfg.audio.enabled)
                            {
                                self.status_msg = Some(format!("Settings not saved: {err}"));
                                return Ok(None);
                            }
                            if config.audio.enabled {
                                play_sfx(&config.audio, SfxKind::LevelUp);
                            }
                            self.status_msg = Some(format!(
                                "8-bit audio chimes: {}",
                                if config.audio.enabled { "ON" } else { "OFF" }
                            ));
                        }
                        "reset" => self.subview = SubView::ConfirmReset,
                        "quit" => return Ok(Some(LauncherChoice::Quit)),
                        _ => {}
                    }
                }
                _ => {}
            },
        }

        if needs_reload {
            self.reload_snapshot(store, pokedex)?;
        }
        Ok(None)
    }

    pub fn draw(&mut self, frame: &mut ratatui::Frame, pokedex: &Pokedex, config: &AppConfig) {
        self.metrics.redraws += 1;
        self.dirty = false;

        let menu_items = self.build_menu_items(pokedex, config);
        let area = frame.area();
        let root = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(4),
                Constraint::Min(12),
                Constraint::Length(3),
            ])
            .split(area);

        let header = Paragraph::new(vec![
            Line::from(Span::styled(
                "★ POKE — POKEMON AI COMPANION (TEXT CLI) ★",
                Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                format!("Working Directory: {}", self.active_cwd.display()),
                Style::default().fg(MUTED),
            )),
        ])
        .alignment(Alignment::Center)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(POKE_RED)),
        );
        frame.render_widget(header, root[0]);

        let body = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
            .split(root[1]);

        let items: Vec<ListItem> = menu_items
            .iter()
            .map(|(id, label, is_primary)| {
                let color = if id == "reset" {
                    POKE_RED
                } else if *is_primary {
                    SOFT_WHITE
                } else {
                    EXP_CYAN
                };
                ListItem::new(Line::from(Span::styled(
                    label.clone(),
                    Style::default().fg(color),
                )))
            })
            .collect();
        let mut list_state = ListState::default();
        list_state.select(Some(self.selected));
        let list = List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(POKE_RED))
                    .title(" Dashboard "),
            )
            .highlight_style(
                Style::default()
                    .bg(Color::Rgb(46, 54, 74))
                    .fg(GB_GOLD)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶ ");
        frame.render_stateful_widget(list, body[0], &mut list_state);

        // Right: Clean text Trainer & Partner summary (zero terminal sprites)
        let right_block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(GB_GOLD))
            .title(format!(" Trainer {} ", self.snapshot.profile.name));
        let right_inner = right_block.inner(body[1]);
        frame.render_widget(right_block, body[1]);

        if let Some(ref partner) = self.snapshot.active_partner {
            let sp = pokedex.get(partner.species_id);
            let sp_name = sp.map(|s| s.name.as_str()).unwrap_or("Pokemon");
            let (into, span) = exp_progress_in_level(partner);
            let ready = all_ready_evolutions(partner, pokedex, &self.snapshot.inventory);

            let mut info = vec![
                Line::raw(""),
                Line::from(Span::styled(
                    format!("#{:04} {sp_name}", partner.species_id),
                    Style::default().fg(MUTED),
                )),
                Line::from(vec![
                    Span::styled(
                        partner.display_name(sp_name).to_string(),
                        Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                    ),
                    if partner.is_shiny {
                        Span::styled(" ★ SHINY", Style::default().fg(SHINY_GOLD))
                    } else {
                        Span::raw("")
                    },
                    Span::styled(
                        format!("   Lv.{}", partner.level),
                        Style::default().fg(HP_GREEN).add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::raw(""),
                sp.map(|s| Line::from(type_spans(&s.types)))
                    .unwrap_or_else(|| Line::raw("")),
                Line::raw(""),
                exp_bar_line(into, span, 22),
                Line::from(vec![
                    Span::styled(format!("{into}/{span} XP   "), Style::default().fg(MUTED)),
                    hearts_span(partner.friendship),
                ]),
                Line::raw(""),
            ];

            if !ready.is_empty() {
                info.push(Line::from(Span::styled(
                    "↑ Ready to Evolve! (Open Box or Floating Pet GUI)",
                    Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                )));
                info.push(Line::raw(""));
            }

            info.push(Line::from(Span::styled(
                format!(
                    "Streak: {}d ({:.2}x)  •  Coins: {}P",
                    self.snapshot.profile.streak_days,
                    streak_multiplier(self.snapshot.profile.streak_days),
                    self.snapshot.profile.pokecoins
                ),
                Style::default().fg(SOFT_WHITE),
            )));
            info.push(Line::from(Span::styled(
                format!(
                    "Tasks: {}  •  Commits: {}  •  Floating Pet: {}",
                    self.snapshot.profile.total_tasks,
                    self.snapshot.profile.total_commits,
                    if self.pet_running { "running" } else { "stopped" }
                ),
                Style::default().fg(MUTED),
            )));

            if let Some(ref wild) = self.snapshot.wild_encounter {
                let wname = pokedex
                    .get(wild.species_id)
                    .map(|s| s.name.as_str())
                    .unwrap_or("Wild");
                let rem = self
                    .displayed_wild_secs
                    .or_else(|| wild_remaining_secs(wild, pokedex).map(|s| s.max(0)));
                let text = match rem {
                    Some(secs) => format!(
                        "Wild {wname} (Lv.{}) waiting in tall grass! ({} left)",
                        wild.level,
                        format_countdown(secs)
                    ),
                    None => format!("Wild {wname} (Lv.{}) waiting in tall grass!", wild.level),
                };
                info.push(Line::raw(""));
                info.push(Line::from(Span::styled(
                    text,
                    Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                )));
            }

            frame.render_widget(
                Paragraph::new(info)
                    .alignment(Alignment::Center)
                    .wrap(Wrap { trim: true }),
                right_inner,
            );
        }

        let footer_text = self.status_msg.as_deref().unwrap_or(
            "[↑/↓] Navigate  •  [Enter] Select  •  [r] Refresh  •  [q] Quit",
        );
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                footer_text.to_string(),
                Style::default().fg(if self.status_msg.is_some() {
                    GB_GOLD
                } else {
                    MUTED
                }),
            )))
            .alignment(Alignment::Center)
            .block(Block::default().borders(Borders::ALL)),
            root[2],
        );

        match &mut self.subview {
            SubView::Menu => {}
            SubView::Box(st) => {
                let r = centered_rect(90, 88, area);
                st.render(frame, r, &self.snapshot, pokedex, true);
            }
            SubView::Dex(st) => {
                let r = centered_rect(90, 88, area);
                st.render(frame, r, &self.snapshot, pokedex, true);
            }
            SubView::Mart(st) => {
                let r = centered_rect(82, 82, area);
                st.render(frame, r, &self.snapshot, true);
            }
            SubView::CustomCmd(buf) => {
                let r = centered_rect(64, 24, area);
                frame.render_widget(Clear, r);
                let p = Paragraph::new(vec![
                    Line::from(Span::styled(
                        "Enter command to wrap (e.g. zsh, aider, opencode):",
                        Style::default().fg(SOFT_WHITE),
                    )),
                    Line::raw(""),
                    Line::from(Span::styled(
                        format!("> {buf}_"),
                        Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                    )),
                    Line::raw(""),
                    Line::from(Span::styled(
                        "[Enter] Launch  •  [Esc] Cancel",
                        Style::default().fg(MUTED),
                    )),
                ])
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: true })
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(GB_GOLD))
                        .title(" Wrap Custom Command "),
                );
                frame.render_widget(p, r);
            }
            SubView::ChangeDir(buf) => {
                let r = centered_rect(68, 24, area);
                frame.render_widget(Clear, r);
                let p = Paragraph::new(vec![
                    Line::from(Span::styled(
                        "Enter target repository / working directory (supports ~):",
                        Style::default().fg(SOFT_WHITE),
                    )),
                    Line::raw(""),
                    Line::from(Span::styled(
                        format!("> {buf}_"),
                        Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                    )),
                    Line::raw(""),
                    Line::from(Span::styled(
                        "[Enter] Set Directory  •  [Esc] Cancel",
                        Style::default().fg(MUTED),
                    )),
                ])
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: true })
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(EXP_CYAN))
                        .title(" Working Directory "),
                );
                frame.render_widget(p, r);
            }
            SubView::ConfirmReset => {
                let r = centered_rect(64, 28, area);
                frame.render_widget(Clear, r);
                let p = Paragraph::new(vec![
                    Line::from(Span::styled(
                        "RESET ALL GAME PROGRESS?",
                        Style::default().fg(POKE_RED).add_modifier(Modifier::BOLD),
                    )),
                    Line::raw(""),
                    Line::from(Span::styled(
                        "This clears all caught Pokemon, Pokedex, EXP, Coins, and Streak",
                        Style::default().fg(SOFT_WHITE),
                    )),
                    Line::from(Span::styled(
                        "so you can pick a fresh starter (Settings & Connections are kept).",
                        Style::default().fg(MUTED),
                    )),
                    Line::raw(""),
                    Line::from(Span::styled(
                        "[y] Reset Game Progress   •   [Esc/n] Cancel",
                        Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                    )),
                ])
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: true })
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(POKE_RED))
                        .title(" Confirm Reset "),
                );
                frame.render_widget(p, r);
            }
        }
    }
}

/// Clean, 100% sprite-free text terminal dashboard (`poke --cli`).
pub fn run_launcher(
    store: &mut Store,
    pokedex: &Pokedex,
    config: &mut AppConfig,
    paths: &AppPaths,
) -> Result<LauncherChoice> {
    let mut guard = TerminalGuard::enter()?;
    let active_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut settings = crate::config::SettingsPoll::default();
    let mut active_dex = pokedex.clone();
    let pokedex = &mut active_dex;
    let mut ctrl =
        LauncherController::new(store, pokedex, config, paths, active_cwd, Instant::now())?;
    ctrl.expire_wild_if_due(store, pokedex)?;

    loop {
        if ctrl.dirty {
            guard.terminal.draw(|frame| {
                ctrl.draw(frame, pokedex, config);
            })?;
        }

        let wait = ctrl.next_poll_timeout(Instant::now());
        if event::poll(wait)? {
            let ev = event::read()?;
            if let Some(choice) = ctrl.handle_event(ev, store, pokedex, config, paths)? {
                return Ok(choice);
            }
        }

        if settings.refresh(paths, config, pokedex) {
            ctrl.dirty = true;
        }
        ctrl.tick(Instant::now(), store, pokedex, config, paths)?;
        ctrl.expire_wild_if_due(store, pokedex)?;
    }
}

fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    }
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::encounter::WILD_TIMEOUT_NORMAL_SECS;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tempfile::TempDir;

    fn test_paths(root: &std::path::Path) -> AppPaths {
        let paths = AppPaths {
            config_dir: root.join("cfg"),
            config_file: root.join("cfg").join("config.toml"),
            data_dir: root.join("data"),
            db_file: root.join("data").join("save.db"),
            packs_dir: root.join("data").join("packs"),
            runtime_dir: root.join("data").join("runtime"),
        };
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::create_dir_all(&paths.data_dir).unwrap();
        std::fs::create_dir_all(&paths.runtime_dir).unwrap();
        paths
    }

    fn insert_wild(store: &mut Store, encounter_id: i64, spawned_secs_ago: i64) {
        let ts = (chrono::Utc::now() - chrono::Duration::seconds(spawned_secs_ago)).to_rfc3339();
        store
            .transact(|tx| {
                tx.execute(
                    "INSERT OR REPLACE INTO wild_encounter
                     (id, encounter_id, species_id, level, is_shiny, spawned_at, source_reason)
                     VALUES (1, ?1, 16, 4, 0, ?2, 'test')",
                    rusqlite::params![encounter_id, ts],
                )?;
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn launcher_expired_wild_countdown_clamps_at_zero_and_stops_idle_redraws() {
        let tmp = TempDir::new().unwrap();
        let paths = test_paths(tmp.path());
        let dex = Pokedex::load(&[1]).unwrap();
        let cfg = AppConfig::default();
        let mut store = Store::open(&paths.db_file, "Red").unwrap();
        GameEngine::choose_starter(&mut store, &dex, 25, None, 256).unwrap();

        // Spawn an encounter well past the normal 8-minute timeout
        insert_wild(&mut store, 1, WILD_TIMEOUT_NORMAL_SECS + 120);

        let start = Instant::now();
        let mut ctrl =
            LauncherController::new(&store, &dex, &cfg, &paths, tmp.path().to_path_buf(), start)
                .unwrap();

        // Clamped to 0 on load instead of negative
        assert_eq!(ctrl.displayed_wild_secs, Some(0));

        let mut term = Terminal::new(TestBackend::new(100, 32)).unwrap();
        term.draw(|f| ctrl.draw(f, &dex, &cfg)).unwrap();
        assert!(!ctrl.dirty);
        assert_eq!(ctrl.metrics.redraws, 1);

        // Simulate transitioning from 1s -> 0s on tick: marks dirty once and clamps at 0
        ctrl.displayed_wild_secs = Some(1);
        let t1 = start + Duration::from_secs(1);
        assert!(ctrl.tick(t1, &store, &dex, &cfg, &paths).unwrap());
        assert_eq!(ctrl.displayed_wild_secs, Some(0));
        term.draw(|f| ctrl.draw(f, &dex, &cfg)).unwrap();
        assert_eq!(ctrl.metrics.redraws, 2);

        // Subsequent 1s ticks must remain clamped at 0 and NEVER force 1 Hz idle redraws
        for step in 2..=10u64 {
            let now = start + Duration::from_secs(step);
            assert!(
                !ctrl.tick(now, &store, &dex, &cfg, &paths).unwrap(),
                "expired wild countdown must not trigger idle redraw at step {step}"
            );
            assert_eq!(ctrl.displayed_wild_secs, Some(0));
            assert!(!ctrl.dirty);
        }
        assert_eq!(ctrl.metrics.redraws, 2);
    }

    #[test]
    fn launcher_expire_wild_if_due_expires_overdue_and_ignores_fresh_encounter() {
        let tmp = TempDir::new().unwrap();
        let paths = test_paths(tmp.path());
        let dex = Pokedex::load(&[1]).unwrap();
        let cfg = AppConfig::default();
        let mut store = Store::open(&paths.db_file, "Red").unwrap();
        GameEngine::choose_starter(&mut store, &dex, 25, None, 256).unwrap();

        let start = Instant::now();
        let mut ctrl =
            LauncherController::new(&store, &dex, &cfg, &paths, tmp.path().to_path_buf(), start)
                .unwrap();
        ctrl.dirty = false;

        // 1. No wild encounter -> no-op, no DB write
        let rev_before = store.revision().unwrap();
        assert!(!ctrl.expire_wild_if_due(&mut store, &dex).unwrap());
        assert_eq!(store.revision().unwrap(), rev_before);
        assert!(!ctrl.dirty);

        // 2. Fresh wild encounter -> not expired, no DB write
        insert_wild(&mut store, 1, 10);
        ctrl.reload_snapshot(&store, &dex).unwrap();
        ctrl.dirty = false;
        let rev_fresh = store.revision().unwrap();
        assert!(ctrl.displayed_wild_secs.is_some_and(|s| s > 0));
        assert!(!ctrl.expire_wild_if_due(&mut store, &dex).unwrap());
        assert_eq!(store.revision().unwrap(), rev_fresh);
        assert!(ctrl.snapshot.wild_encounter.is_some());
        assert!(!ctrl.dirty);

        // 3. Overdue wild encounter -> expired in SQLite, snapshot reloaded, dirty set
        insert_wild(&mut store, 2, WILD_TIMEOUT_NORMAL_SECS + 30);
        ctrl.reload_snapshot(&store, &dex).unwrap();
        assert_eq!(ctrl.displayed_wild_secs, Some(0));
        ctrl.dirty = false;

        assert!(ctrl.expire_wild_if_due(&mut store, &dex).unwrap());
        assert!(ctrl.dirty);
        assert!(ctrl.snapshot.wild_encounter.is_none());
        assert_eq!(ctrl.displayed_wild_secs, None);
        assert!(
            ctrl.status_msg
                .as_deref()
                .is_some_and(|m| m.contains("wandered off")),
            "expected status message about fled wild encounter, got {:?}",
            ctrl.status_msg
        );
        assert!(store.load_snapshot().unwrap().wild_encounter.is_none());

        // 4. Subsequent call is a clean no-op
        ctrl.dirty = false;
        assert!(!ctrl.expire_wild_if_due(&mut store, &dex).unwrap());
        assert!(!ctrl.dirty);
    }

    #[test]
    fn launcher_expire_wild_if_due_syncs_concurrent_external_expiry() {
        let tmp = TempDir::new().unwrap();
        let paths = test_paths(tmp.path());
        let dex = Pokedex::load(&[1]).unwrap();
        let cfg = AppConfig::default();
        let mut store = Store::open(&paths.db_file, "Red").unwrap();
        GameEngine::choose_starter(&mut store, &dex, 25, None, 256).unwrap();

        insert_wild(&mut store, 1, WILD_TIMEOUT_NORMAL_SECS + 30);
        let mut ctrl = LauncherController::new(
            &store,
            &dex,
            &cfg,
            &paths,
            tmp.path().to_path_buf(),
            Instant::now(),
        )
        .unwrap();
        assert_eq!(ctrl.displayed_wild_secs, Some(0));
        ctrl.dirty = false;

        // Another process expires the encounter first
        let mut external = Store::open(&paths.db_file, "Red").unwrap();
        assert!(
            GameEngine::expire_wild_encounter_if_needed(&mut external, &dex)
                .unwrap()
                .is_some()
        );

        // Launcher notices revision changed and reloads cleanly without spinning
        assert!(ctrl.expire_wild_if_due(&mut store, &dex).unwrap());
        assert!(ctrl.dirty);
        assert!(ctrl.snapshot.wild_encounter.is_none());
        assert_eq!(ctrl.displayed_wild_secs, None);
    }

    #[test]
    fn launcher_repeat_keys_paste_ctrl_c_and_wrapped_modals() {
        use crossterm::event::KeyEventState;

        let tmp = TempDir::new().unwrap();
        let paths = test_paths(tmp.path());
        let dex = Pokedex::load(&[1]).unwrap();
        let mut cfg = AppConfig::default();
        let mut store = Store::open(&paths.db_file, "Red").unwrap();
        GameEngine::choose_starter(&mut store, &dex, 25, None, 256).unwrap();

        let mut ctrl = LauncherController::new(
            &store,
            &dex,
            &cfg,
            &paths,
            tmp.path().to_path_buf(),
            Instant::now(),
        )
        .unwrap();
        ctrl.dirty = false;

        let key_ev = |code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind| {
            Event::Key(KeyEvent {
                code,
                modifiers,
                kind,
                state: KeyEventState::NONE,
            })
        };

        // Release is ignored
        ctrl.handle_event(
            key_ev(KeyCode::Down, KeyModifiers::NONE, KeyEventKind::Release),
            &mut store,
            &dex,
            &mut cfg,
            &paths,
        )
        .unwrap();
        assert_eq!(ctrl.selected, 0);
        assert!(!ctrl.dirty);

        // Repeat advances selection and marks dirty (M5)
        ctrl.handle_event(
            key_ev(KeyCode::Down, KeyModifiers::NONE, KeyEventKind::Repeat),
            &mut store,
            &dex,
            &mut cfg,
            &paths,
        )
        .unwrap();
        assert_eq!(ctrl.selected, 1);
        assert!(ctrl.dirty);

        // CustomCmd modal: Ctrl+U clears, Paste appends sanitized text, Ctrl+W/Alt+x ignored, wraps on 80x24
        ctrl.subview = SubView::CustomCmd("zsh".to_string());
        ctrl.handle_event(
            key_ev(KeyCode::Char('u'), KeyModifiers::CONTROL, KeyEventKind::Press),
            &mut store,
            &dex,
            &mut cfg,
            &paths,
        )
        .unwrap();
        ctrl.handle_event(
            Event::Paste("aider\r\n --watch".to_string()),
            &mut store,
            &dex,
            &mut cfg,
            &paths,
        )
        .unwrap();
        ctrl.handle_event(
            key_ev(KeyCode::Char('w'), KeyModifiers::CONTROL, KeyEventKind::Press),
            &mut store,
            &dex,
            &mut cfg,
            &paths,
        )
        .unwrap();
        ctrl.handle_event(
            key_ev(KeyCode::Char('x'), KeyModifiers::ALT, KeyEventKind::Press),
            &mut store,
            &dex,
            &mut cfg,
            &paths,
        )
        .unwrap();
        match &ctrl.subview {
            SubView::CustomCmd(buf) => assert_eq!(buf, "aider --watch"),
            _ => panic!("expected CustomCmd subview"),
        }

        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        term.draw(|f| ctrl.draw(f, &dex, &cfg)).unwrap();

        // ChangeDir modal: Paste + wrap on 80x24
        ctrl.subview = SubView::ChangeDir(String::new());
        ctrl.handle_event(
            Event::Paste("/tmp\n/my_repo".to_string()),
            &mut store,
            &dex,
            &mut cfg,
            &paths,
        )
        .unwrap();
        match &ctrl.subview {
            SubView::ChangeDir(buf) => assert_eq!(buf, "/tmp/my_repo"),
            _ => panic!("expected ChangeDir subview"),
        }
        term.draw(|f| ctrl.draw(f, &dex, &cfg)).unwrap();

        // ConfirmReset modal wraps cleanly on 80x24
        ctrl.subview = SubView::ConfirmReset;
        term.draw(|f| ctrl.draw(f, &dex, &cfg)).unwrap();

        // Ctrl+C quits launcher cleanly from subviews and menu (M7)
        let quit = ctrl
            .handle_event(
                key_ev(KeyCode::Char('c'), KeyModifiers::CONTROL, KeyEventKind::Press),
                &mut store,
                &dex,
                &mut cfg,
                &paths,
            )
            .unwrap();
        assert!(matches!(quit, Some(LauncherChoice::Quit)));
    }
}
