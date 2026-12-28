pub mod ceremony;
pub mod hub;
pub mod macos_overlay;
pub mod pet_viewport;
pub mod textures;
pub mod tray;

use crate::audio::{SfxKind, play_sfx};
use crate::config::{AppConfig, AppPaths, ConnectionsConfig, PacingPreset};
use crate::data::Pokedex;
use crate::data::packs::{
    PackFetchOptions, fetch_and_cache_pack_with_options, find_missing_pack_sprites, gen_info,
    is_pack_cached, load_cached_pack_pair, repair_missing_pack_sprites_with_options,
};
use crate::data::species::{PokemonType, Species};
use crate::db::Store;
use crate::db::models::TrainerSnapshot;
use crate::game::encounter::{THROW_RESULT_GRACE_SECS, wild_remaining_secs};
use crate::game::evolution::{PendingEvolution, all_ready_evolutions};
use crate::game::shop::format_price;
use crate::game::{GameEngine, TaskSignalKind};
use crate::gui::ceremony::{CeremonyOutcome, EvolutionCeremony};
use crate::gui::hub::{HubState, HubTab, PackDownloadProgress, render_trainer_hub_viewport};
use crate::gui::macos_overlay::{OverlaySync, screen_bounds_for_point};
use crate::gui::pet_viewport::{
    ContextMenuState, ContextSubmenu, GuiCatchAnim, PetRenderCtx, SPEECH_BUBBLE_LIFETIME_SECS,
    pet_visual_anchor_rect, pet_window_size, render_context_menu_viewport, render_floating_pet,
    render_hover_card, render_speech_bubble,
};
use crate::gui::textures::{TextureBank, WakeupCallback, build_pokeball_rgba};
use crate::gui::tray::{AppTray, TrayAction};
use crate::pet::speech::{
    SpeechEvent, SpeechTone, TaskSpeechEvent, random_speech, random_task_speech,
};
use crate::pet::{self, GuiAcquireOutcome, GuiControlCommand, GuiInstanceGuard, PetPos};
use crate::signals::CompanionMood;
use crate::signals::connectors::{
    ConnectorStatus, ConnectorUpdate, spawn_connector_daemon_with_options,
};
use crate::signals::hooks::{install_integrations, uninstall_integrations};
use crate::startup;
use crate::signals::task_context::{
    ActiveTaskDisplay, PinnedTask, SessionTaskTracker, TaskPhase, TaskUpdate,
    is_valid_custom_ticket_pattern,
};
use crate::sprites::{SpriteAsset, SpriteBank};
use anyhow::Result;
use eframe::egui::{self, Pos2, Rect};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

pub struct HeartParticle {
    pub born: Instant,
    pub dx: f32,
}

pub enum GuiAction {
    OpenHub(HubTab),
    OpenResetModal,
    ToggleContextMenu,
    HidePet,
    Quit,
    PetPartner,
    StartEvolution(PendingEvolution),
    ThrowBall(String),
    DismissWild,
    SwitchPartner(i64),
    SetNickname(i64, Option<String>),
    ToggleEverstone(i64),
    ChooseStarter {
        species_id: u16,
        nickname: Option<String>,
    },
    BuyItem {
        key: String,
        qty: u32,
    },
    SetPetSize(String),
    SetPacing(PacingPreset),
    ToggleAudio,
    SetAudioVolume {
        volume: f32,
        persist: bool,
    },
    TestChime,
    ToggleGentleRoam,
    TogglePetSpeech,
    ToggleTaskAwareSpeech,
    SetPinnedTask(String),
    ClearPinnedTask,
    SetCustomTicketPattern(Option<String>),
    SetTrainerName(String),
    ToggleConnector {
        id: String,
        enabled: bool,
    },
    TogglePresenceFallback(bool),
    ToggleAutoLaunchOnAiSession(bool),
    ToggleLaunchAtStartup(bool),
    InstallHook(String),
    UninstallHook(String),
    RefreshConnectors,
    EnablePack(u8),
    DisablePack(u8),
    RepairPacks,
    ResetSave {
        full_factory: bool,
    },
}

enum PackMsg {
    Progress {
        epoch: u64,
        gen_num: u8,
        current: usize,
        total: usize,
        label: String,
    },
    Loaded {
        epoch: u64,
        gen_num: u8,
        species: Vec<Species>,
        sprites: HashMap<(u16, bool), SpriteAsset>,
        enable_in_config: bool,
        banner: String,
        finish: bool,
    },
    RepairAllDone {
        epoch: u64,
    },
    Error {
        epoch: u64,
        gen_num: u8,
        err: String,
    },
}

/// Pure input snapshot used to compute the next event-driven repaint deadline without
/// falling back to an unconditional 33 ms timer whenever the pet is visible.
#[derive(Debug, Clone)]
pub struct RepaintScheduleInput {
    pub now: Instant,
    pub pet_visible: bool,
    pub hub_open: bool,
    pub is_dragging: bool,
    pub gentle_roam_active: bool,
    pub has_ceremony: bool,
    pub has_catch_anim: bool,
    pub has_hearts: bool,
    pub has_pack_job: bool,
    pub has_pending_gif_uploads: bool,
    pub next_gif_frame_ms: Option<u32>,
    pub mood: CompanionMood,
    pub partner_is_shiny: bool,
    pub has_ready_evolutions: bool,
    pub hover_active_until: Option<Instant>,
    pub toast_expires_at: Option<Instant>,
    pub celebrating_until: Option<Instant>,
    pub cli_thinking_until: Option<Instant>,
    pub napping_at: Option<Instant>,
    pub wild_next_second_ms: Option<u64>,
    pub catch_settled_until: Option<Instant>,
    pub pos_save_at: Option<Instant>,
    pub next_db_poll_at: Instant,
    pub elapsed_ms: u64,
}

pub const DB_POLL_VISIBLE_INTERVAL: Duration = Duration::from_millis(250);
pub const DB_POLL_HIDDEN_INTERVAL: Duration = Duration::from_millis(500);

/// Computes the exact delay until the next repaint is genuinely needed (next GIF frame boundary,
/// motion/roaming/ceremony tick, hover/toast/mood/countdown expiry, or cross-process DB sync).
pub fn compute_next_repaint_delay(input: &RepaintScheduleInput) -> Duration {
    if input.has_ceremony || input.has_pending_gif_uploads {
        return Duration::from_millis(16);
    }
    if input.is_dragging
        || input.has_catch_anim
        || input.has_hearts
        || input.gentle_roam_active
        || (input.pet_visible && input.mood == CompanionMood::Celebrating)
    {
        return Duration::from_millis(33);
    }

    let mut delay = input.next_db_poll_at.saturating_duration_since(input.now);
    let cap = |cur: Duration, candidate: Duration| cur.min(candidate);

    if input.has_pack_job {
        delay = cap(delay, Duration::from_millis(100));
    }

    if let Some(gif_ms) = input.next_gif_frame_ms {
        delay = cap(delay, Duration::from_millis(gif_ms.max(16) as u64));
    }

    if input.pet_visible {
        if input.mood == CompanionMood::Thinking {
            let rem = 320 - (input.elapsed_ms % 320);
            delay = cap(delay, Duration::from_millis(rem.max(16)));
        }
        if input.has_ready_evolutions {
            delay = cap(delay, Duration::from_millis(80));
        }
        if input.partner_is_shiny && input.mood == CompanionMood::Idle {
            delay = cap(delay, Duration::from_millis(120));
        }
    }

    for deadline in [
        input.hover_active_until,
        input.toast_expires_at,
        input.celebrating_until,
        input.cli_thinking_until,
        input.napping_at,
        input.catch_settled_until,
        input.pos_save_at,
    ]
    .into_iter()
    .flatten()
    {
        delay = cap(delay, deadline.saturating_duration_since(input.now));
    }

    if let Some(wild_ms) = input.wild_next_second_ms {
        delay = cap(delay, Duration::from_millis(wild_ms.max(16)));
    }

    delay.clamp(Duration::from_millis(16), Duration::from_secs(1))
}

struct PokeGuiApp {
    paths: AppPaths,
    config: AppConfig,
    pokedex: Pokedex,
    sprites: SpriteBank,
    store: Store,
    snapshot: TrainerSnapshot,
    known_revision: i64,
    textures: TextureBank,
    tray: AppTray,

    // Background desktop app connector daemon
    conn_cfg: Arc<RwLock<ConnectionsConfig>>,
    ticket_pattern_shared: Arc<RwLock<Option<String>>>,
    conn_stop: Arc<AtomicBool>,
    conn_refresh: Arc<AtomicBool>,
    conn_rx: Receiver<ConnectorUpdate>,
    active_app: Option<&'static str>,
    connector_statuses: Vec<ConnectorStatus>,

    // Per-session ephemeral task & ticket context (never persisted to save.db)
    task_tracker: SessionTaskTracker,
    last_pinned_sync_ms: Option<i64>,
    cli_active_task: Option<(String, Option<String>, Instant)>,

    // Live mood & CLI sync
    booted_at: Instant,
    last_db_poll: Instant,
    last_cli_toast_id: i64,
    celebrating_until: Option<Instant>,
    last_activity_at: Instant,
    cli_thinking_until: Option<Instant>,
    prev_mood: CompanionMood,
    last_working_speech_at: Option<Instant>,
    catch_anim_settled_at: Option<Instant>,

    // Floating Pet, Hover Card, Ceremony, and Hub state
    pet_visible: bool,
    pet_outer_rect: Rect,
    last_observed_pos: Option<Pos2>,
    last_pos_changed_at: Instant,
    last_saved_pos: Option<Pos2>,
    roam_dir: f32,
    roam_last_tick: Instant,

    hover_active_until: Option<Instant>,
    context_menu: ContextMenuState,
    toast: Option<(String, Instant, SpeechTone)>,
    hearts: Vec<HeartParticle>,
    catch_anim: Option<GuiCatchAnim>,
    ceremony: Option<EvolutionCeremony>,

    hub_open: bool,
    hub_just_opened: bool,
    hub: HubState,
    startup_enabled: bool,
    overlay_sync: OverlaySync,

    // Single-instance OS lock & authenticated control channel (held for full GUI lifetime)
    instance_guard: GuiInstanceGuard,

    // Async Gen 2-9 pack downloader / incremental background loader
    pack_rx: Option<Receiver<PackMsg>>,
    pack_cancel: Option<Arc<AtomicBool>>,
    pack_epoch: u64,
    pack_progress: Option<PackDownloadProgress>,
}

impl PokeGuiApp {
    #[allow(clippy::too_many_arguments)]
    fn new(
        paths: AppPaths,
        config: AppConfig,
        pokedex: Pokedex,
        sprites: SpriteBank,
        store: Store,
        snapshot: TrainerSnapshot,
        instance_guard: GuiInstanceGuard,
        wakeup: WakeupCallback,
    ) -> Self {
        let needs_starter = snapshot.active_partner.is_none();
        let known_revision = snapshot.profile.revision;
        let conn_cfg = Arc::new(RwLock::new(config.connections.clone()));
        let ticket_pattern_shared =
            Arc::new(RwLock::new(config.hud.custom_ticket_pattern.clone()));
        let conn_stop = Arc::new(AtomicBool::new(false));
        let conn_refresh = Arc::new(AtomicBool::new(false));
        let conn_rx = spawn_connector_daemon_with_options(
            conn_cfg.clone(),
            Some(ticket_pattern_shared.clone()),
            conn_stop.clone(),
            conn_refresh.clone(),
            Some(wakeup.clone()),
        );
        let tray = AppTray::init(Some(wakeup.clone()));
        let init_sz = pet_window_size(&config.hud.pet_size);
        let init_pos = pet::load_pet_pos(&paths)
            .map(|p| Pos2::new(p.x, p.y))
            .unwrap_or(Pos2::new(1080.0, 620.0));
        let last_cli_toast_id = pet::read_cli_mood(&paths)
            .map(|m| m.toast_id)
            .unwrap_or(0);
        let init_pinned = pet::load_pinned_task(&paths);
        let last_pinned_sync_ms = init_pinned.as_ref().map(|p| p.updated_at_ms);
        let mut task_tracker = SessionTaskTracker::new(config.hud.custom_ticket_pattern.clone());
        task_tracker.set_pinned_task(init_pinned.clone());
        let hub = HubState::new(
            &config.trainer_name,
            needs_starter,
            init_pinned.as_ref().map(|p| p.raw.as_str()),
            config.hud.custom_ticket_pattern.as_deref(),
        );

        let mut overlay_sync = OverlaySync::new();
        overlay_sync.sync(false);

        let mut app = Self {
            paths,
            config,
            pokedex,
            sprites,
            store,
            snapshot,
            known_revision,
            textures: TextureBank::with_wakeup(wakeup),
            tray,
            conn_cfg,
            ticket_pattern_shared,
            conn_stop,
            conn_refresh,
            conn_rx,
            active_app: None,
            connector_statuses: Vec::new(),
            task_tracker,
            last_pinned_sync_ms,
            cli_active_task: None,
            booted_at: Instant::now(),
            last_db_poll: Instant::now(),
            last_cli_toast_id,
            celebrating_until: None,
            last_activity_at: Instant::now(),
            cli_thinking_until: None,
            prev_mood: CompanionMood::Idle,
            last_working_speech_at: None,
            catch_anim_settled_at: None,
            pet_visible: true,
            pet_outer_rect: Rect::from_min_size(init_pos, init_sz),
            last_observed_pos: Some(init_pos),
            last_pos_changed_at: Instant::now(),
            last_saved_pos: Some(init_pos),
            roam_dir: 1.0,
            roam_last_tick: Instant::now(),
            hover_active_until: None,
            context_menu: ContextMenuState::default(),
            toast: None,
            hearts: Vec::new(),
            catch_anim: None,
            ceremony: None,
            hub_open: needs_starter,
            hub_just_opened: needs_starter,
            hub,
            startup_enabled: startup::is_startup_enabled(),
            overlay_sync,
            instance_guard,
            pack_rx: None,
            pack_cancel: None,
            pack_epoch: 1,
            pack_progress: None,
        };
        app.start_missing_sprite_repair();
        app
    }

    fn cancel_pending_pack_work(&mut self) {
        if let Some(ref flag) = self.pack_cancel {
            flag.store(true, Ordering::Release);
        }
        self.pack_cancel = None;
        self.pack_rx = None;
        self.pack_progress = None;
        self.pack_epoch = self.pack_epoch.wrapping_add(1);
    }

    fn swap_generation_pair(
        &mut self,
        gen_num: u8,
        species: Vec<Species>,
        sprites: HashMap<(u16, bool), SpriteAsset>,
    ) {
        self.pokedex.replace_generation(gen_num, species);
        self.sprites.replace_generation(gen_num, sprites);
        if let Some(info) = gen_info(gen_num) {
            self.textures
                .invalidate_species_range(info.start_id, info.end_id);
        }
    }

    /// Automatically detects any missing sprites in already-cached Gen 2–9 packs and repairs
    /// them in the background without forcing a full re-download.
    fn start_missing_sprite_repair(&mut self) {
        if self.pack_rx.is_some() {
            return;
        }
        let missing_by_gen = find_missing_pack_sprites(
            &self.paths.packs_dir,
            &self.config.gameplay.enabled_generations,
            &self.sprites,
        );
        if missing_by_gen.is_empty() {
            return;
        }
        let total_missing: usize = missing_by_gen.iter().map(|(_, m)| m.len()).sum();
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let epoch = self.pack_epoch;
        let packs_dir = self.paths.packs_dir.clone();
        self.pack_rx = Some(rx);
        self.pack_cancel = Some(Arc::clone(&cancel));
        self.pack_progress = Some(PackDownloadProgress {
            gen_num: missing_by_gen[0].0,
            current: 0,
            total: total_missing,
            label: "Repairing missing sprites...".to_string(),
            error: None,
        });
        thread::spawn(move || {
            let opts = PackFetchOptions {
                cancel: Some(Arc::clone(&cancel)),
                ..Default::default()
            };
            for (gen_num, missing) in missing_by_gen {
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                let tx_p = tx.clone();
                match repair_missing_pack_sprites_with_options(
                    &packs_dir,
                    gen_num,
                    &missing,
                    &opts,
                    |cur, tot| {
                        let _ = tx_p.send(PackMsg::Progress {
                            epoch,
                            gen_num,
                            current: cur,
                            total: tot,
                            label: "Repairing missing sprites".to_string(),
                        });
                    },
                ) {
                    Ok(count) if count > 0 => {
                        if let Ok((species, sprites)) = load_cached_pack_pair(&packs_dir, gen_num) {
                            let _ = tx.send(PackMsg::Loaded {
                                epoch,
                                gen_num,
                                species,
                                sprites,
                                enable_in_config: false,
                                banner: format!("Repaired {count} missing Gen {gen_num} sprites!"),
                                finish: false,
                            });
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        if !cancel.load(Ordering::Acquire) {
                            let _ = tx.send(PackMsg::Error {
                                epoch,
                                gen_num,
                                err: e.to_string(),
                            });
                        }
                    }
                }
            }
            if !cancel.load(Ordering::Acquire) {
                let _ = tx.send(PackMsg::RepairAllDone { epoch });
            }
        });
    }

    fn current_mood(&self) -> CompanionMood {
        if self.celebrating_until.is_some_and(|u| Instant::now() < u) {
            return CompanionMood::Celebrating;
        }
        if self.active_app.is_some()
            || self.cli_thinking_until.is_some_and(|u| Instant::now() < u)
        {
            return CompanionMood::Thinking;
        }
        if self.last_activity_at.elapsed() >= Duration::from_secs(300) {
            return CompanionMood::Napping;
        }
        CompanionMood::Idle
    }

    fn partner_primary_type(&self) -> Option<PokemonType> {
        self.snapshot
            .active_partner
            .as_ref()
            .and_then(|p| self.pokedex.get(p.species_id))
            .map(|s| s.primary_type())
    }

    /// Shows direct user-action feedback (e.g. purchases, errors, evolutions) regardless of speech toggle.
    fn set_toast(&mut self, msg: impl Into<String>) {
        self.set_toast_with_tone(msg, SpeechTone::Normal);
    }

    fn set_toast_with_tone(&mut self, msg: impl Into<String>, tone: SpeechTone) {
        self.toast = Some((msg.into(), Instant::now(), tone));
    }

    /// Emits an event-driven partner speech bubble when `Pet Speech` is enabled.
    fn emit_speech(&mut self, event: SpeechEvent<'_>) {
        if !self.config.hud.pet_speech {
            return;
        }
        let line = random_speech(event, self.partner_primary_type());
        let tone = if matches!(
            event,
            SpeechEvent::LevelUp { .. }
                | SpeechEvent::EvolveReady { .. }
                | SpeechEvent::Evolved { .. }
                | SpeechEvent::WildSpawn { .. }
                | SpeechEvent::WildCaught { .. }
                | SpeechEvent::ItemDrop { .. }
        ) {
            SpeechTone::Milestone
        } else {
            SpeechTone::Normal
        };
        self.set_toast_with_tone(line, tone);
    }

    /// Emits a task-aware speech bubble when both `Pet Speech` and `Task-Aware Speech` are enabled.
    fn emit_task_speech(&mut self, event: TaskSpeechEvent<'_>) {
        if !self.config.hud.pet_speech || !self.config.hud.task_aware_speech {
            return;
        }
        let (line, tone) = random_task_speech(event, self.partner_primary_type());
        self.set_toast_with_tone(line, tone);
    }

    /// Emits a throttled classic "working on task" speech line (used when `task_aware_speech` is off).
    fn emit_working_speech(&mut self) {
        if !self.config.hud.pet_speech || self.snapshot.active_partner.is_none() {
            return;
        }
        let ready = self
            .last_working_speech_at
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(45));
        if ready {
            self.last_working_speech_at = Some(Instant::now());
            self.emit_speech(SpeechEvent::Working);
        }
    }

    /// Handles a standalone ephemeral `TaskUpdate` (`Starting`, `Doing`, `HitSnag`) from logs.
    fn handle_task_activity(&mut self, upd: TaskUpdate) {
        let now = Instant::now();
        self.last_activity_at = now;
        if matches!(upd.phase, TaskPhase::Starting | TaskPhase::Doing) {
            self.cli_thinking_until = Some(now + Duration::from_secs(6));
        }
        let (ctx, should_speak) = self.task_tracker.observe(&upd, now);
        if !self.config.hud.pet_speech
            || !self.config.hud.task_aware_speech
            || self.snapshot.active_partner.is_none()
            || !should_speak
        {
            return;
        }
        match upd.phase {
            TaskPhase::Starting => {
                self.emit_task_speech(TaskSpeechEvent::Starting { ctx: &ctx });
            }
            TaskPhase::Doing => {
                self.emit_task_speech(TaskSpeechEvent::Doing { ctx: &ctx });
            }
            TaskPhase::HitSnag => {
                self.emit_task_speech(TaskSpeechEvent::HitSnag { ctx: &ctx });
            }
            TaskPhase::Finished | TaskPhase::Committed => {}
        }
    }

    /// Syncs `pinned_task.json` from disk so CLI `poke task` updates reflect live in the GUI.
    fn sync_pinned_task_from_disk(&mut self) {
        let loaded = pet::load_pinned_task(&self.paths);
        let disk_ts = loaded.as_ref().map(|p| p.updated_at_ms);
        if disk_ts != self.last_pinned_sync_ms {
            self.last_pinned_sync_ms = disk_ts;
            self.hub.pinned_task_buf = loaded
                .as_ref()
                .map(|p| p.raw.clone())
                .unwrap_or_default();
            self.task_tracker.set_pinned_task(loaded);
        }
    }

    /// Checks whether the unattended wild encounter timer (8m / 16m Shiny or Legendary) has
    /// elapsed, holding off while an active ball throw finishes settling (up to 15s ceiling).
    fn check_wild_encounter_expiry(&mut self) {
        let Some(ref wild) = self.snapshot.wild_encounter else {
            self.catch_anim_settled_at = None;
            return;
        };
        let Some(rem) = wild_remaining_secs(wild, &self.pokedex) else {
            return;
        };
        if rem > 0 {
            return;
        }
        // Hold off fleeing while an active catch animation is resolving (capped at 15s ceiling)
        if self.catch_anim.is_some() && rem > -THROW_RESULT_GRACE_SECS {
            return;
        }
        // Give a brief 1.2s beat after the throw animation finishes so the trainer sees "Broke free!"
        if let Some(settled_at) = self.catch_anim_settled_at
            && settled_at.elapsed() < Duration::from_millis(1200)
            && rem > -THROW_RESULT_GRACE_SECS
        {
            return;
        }
        self.catch_anim_settled_at = None;
        if let Ok(Some((_sp_id, name, _shiny))) =
            GameEngine::expire_wild_encounter_if_needed(&mut self.store, &self.pokedex)
        {
            self.reload_snapshot();
            self.emit_speech(SpeechEvent::WildFled { name: &name });
        }
    }

    fn reload_snapshot(&mut self) {
        if let Ok(fresh) = self.store.load_snapshot() {
            self.known_revision = fresh.profile.revision;
            self.snapshot = fresh;
        }
    }

    fn poll_background_events(&mut self, ctx: &egui::Context) {
        // 0. Authenticated single-instance control channel commands (ShowPet / Focus / Shutdown)
        for cmd in self.instance_guard.drain_commands() {
            match cmd {
                GuiControlCommand::ShowPet => {
                    self.last_activity_at = Instant::now();
                    self.pet_visible = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                }
                GuiControlCommand::Focus => {
                    self.last_activity_at = Instant::now();
                    self.pet_visible = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    self.hub_open = true;
                    self.hub_just_opened = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                GuiControlCommand::Shutdown => {
                    self.apply_action(ctx, GuiAction::Quit);
                    return;
                }
            }
        }

        // 1. Native Menu Bar / System Tray actions
        for action in self.tray.poll_actions() {
            match action {
                TrayAction::OpenHub => {
                    self.hub_open = true;
                    self.hub_just_opened = true;
                }
                TrayAction::TogglePet => {
                    self.pet_visible = !self.pet_visible;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(self.pet_visible));
                    if !self.pet_visible {
                        self.hover_active_until = None;
                        self.context_menu.open = false;
                    }
                }
                TrayAction::PetPartner => {
                    self.apply_action(ctx, GuiAction::PetPartner);
                }
                TrayAction::Quit => {
                    self.apply_action(ctx, GuiAction::Quit);
                }
            }
        }

        // 2. Desktop AI app connectors (Antigravity, Codex, ChatGPT Desktop, Claude Code/Desktop, Gemini)
        while let Ok(update) = self.conn_rx.try_recv() {
            match update {
                ConnectorUpdate::ActiveApp(app) => {
                    self.active_app = app;
                    if app.is_some() {
                        self.last_activity_at = Instant::now();
                    }
                }
                ConnectorUpdate::Statuses(statuses) => {
                    self.connector_statuses = statuses;
                }
                ConnectorUpdate::TaskActivity(upd) => {
                    self.handle_task_activity(upd);
                }
                ConnectorUpdate::Signal(sig) => {
                    let now = Instant::now();
                    self.last_activity_at = now;
                    let (task_ctx, doing_should_speak) = match sig.task_update.as_ref() {
                        Some(upd) => {
                            let (c, speak) = self.task_tracker.observe(upd, now);
                            (Some(c), speak)
                        }
                        None => (
                            Some(self.task_tracker.context_for_provider(
                                &sig.provider,
                                sig.session_key.as_deref(),
                                match sig.kind {
                                    TaskSignalKind::ToolBurst => TaskPhase::Doing,
                                    TaskSignalKind::GitCommit => TaskPhase::Committed,
                                    _ => TaskPhase::Finished,
                                },
                                now,
                            )),
                            false,
                        ),
                    };
                    match GameEngine::award_signal_event(
                        &mut self.store,
                        &self.pokedex,
                        &self.config,
                        &sig,
                    ) {
                        Ok(res) if res.exp_gained > 0 => {
                            self.reload_snapshot();
                            let ptype = res
                                .partner_species_id
                                .and_then(|id| self.pokedex.get(id))
                                .map(|s| s.primary_type())
                                .or_else(|| self.partner_primary_type());
                            let (toast, mood, tone) = pet::speech_from_award_with_task(
                                &res,
                                Some(sig.kind),
                                task_ctx.as_ref(),
                                ptype,
                                &self.pokedex,
                                &self.config,
                            );
                            if mood == CompanionMood::Celebrating {
                                self.celebrating_until =
                                    Some(Instant::now() + Duration::from_secs(5));
                            }
                            let is_milestone = res.leveled_up
                                || res.pending_evolution.is_some()
                                || res.spawned_encounter.is_some()
                                || !res.dropped_items.is_empty();
                            if sig.kind == TaskSignalKind::ToolBurst && !is_milestone {
                                if self.config.hud.task_aware_speech {
                                    if self.config.hud.pet_speech
                                        && doing_should_speak
                                        && let Some(txt) = toast
                                    {
                                        self.set_toast_with_tone(txt, tone);
                                    }
                                } else {
                                    self.emit_working_speech();
                                }
                            } else if self.config.hud.pet_speech
                                && let Some(txt) = toast
                            {
                                self.set_toast_with_tone(txt, tone);
                            }
                        }
                        Ok(_) => {
                            // Even if EXP was deduplicated, still surface meaningful task transitions!
                            if sig.kind == TaskSignalKind::ToolBurst
                                && doing_should_speak
                                && let Some(ref ctx) = task_ctx
                            {
                                self.emit_task_speech(TaskSpeechEvent::Doing { ctx });
                            }
                        }
                        Err(err) => {
                            self.set_toast(format!("Save error: {err}"));
                        }
                    }
                }
            }
        }

        // 3. Async Gen 2-9 pack downloads & background pair swaps (epoch-guarded against resets)
        let mut pack_msgs = Vec::new();
        if let Some(ref rx) = self.pack_rx {
            while let Ok(msg) = rx.try_recv() {
                pack_msgs.push(msg);
            }
        }
        let mut finish_pack = false;
        let current_epoch = self.pack_epoch;
        for msg in pack_msgs {
            match msg {
                PackMsg::Progress {
                    epoch,
                    gen_num,
                    current,
                    total,
                    label,
                } => {
                    if epoch != current_epoch {
                        continue;
                    }
                    self.pack_progress = Some(PackDownloadProgress {
                        gen_num,
                        current,
                        total,
                        label,
                        error: None,
                    });
                }
                PackMsg::Loaded {
                    epoch,
                    gen_num,
                    species,
                    sprites,
                    enable_in_config,
                    banner,
                    finish,
                } => {
                    if epoch != current_epoch {
                        continue;
                    }
                    if enable_in_config && !self.config.gameplay.enabled_generations.contains(&gen_num)
                    {
                        self.config.gameplay.enabled_generations.push(gen_num);
                        self.config.gameplay.enabled_generations.sort();
                        let _ = self.config.save(&self.paths);
                    }
                    self.swap_generation_pair(gen_num, species, sprites);
                    self.hub.status_banner = Some(banner);
                    if finish {
                        finish_pack = true;
                    }
                }
                PackMsg::RepairAllDone { epoch } => {
                    if epoch != current_epoch {
                        continue;
                    }
                    finish_pack = true;
                }
                PackMsg::Error {
                    epoch,
                    gen_num,
                    err,
                } => {
                    if epoch != current_epoch {
                        continue;
                    }
                    self.pack_progress = Some(PackDownloadProgress {
                        gen_num,
                        current: 0,
                        total: 1,
                        label: String::new(),
                        error: Some(err),
                    });
                    finish_pack = true;
                }
            }
        }
        if finish_pack {
            self.pack_rx = None;
            self.pack_cancel = None;
            if self.pack_progress.as_ref().is_some_and(|p| p.error.is_none()) {
                self.pack_progress = None;
            }
        }

        // 4. SQLite WAL multi-process sync & wrapped CLI mood signal (250ms visible / 500ms hidden)
        let db_poll_interval = if self.pet_visible || self.hub_open {
            DB_POLL_VISIBLE_INTERVAL
        } else {
            DB_POLL_HIDDEN_INTERVAL
        };
        if self.last_db_poll.elapsed() >= db_poll_interval {
            self.last_db_poll = Instant::now();
            if let Ok(rev) = self.store.revision()
                && rev != self.known_revision
            {
                self.reload_snapshot();
                self.last_activity_at = Instant::now();
                if self.snapshot.active_partner.is_none() {
                    self.hub_open = true;
                    self.hub.active_tab = HubTab::Starter;
                }
            }
            self.sync_pinned_task_from_disk();
            if let Some(sig) = pet::read_cli_mood(&self.paths) {
                let age_ms = pet::now_ms().saturating_sub(sig.updated_at_ms);
                if age_ms < 8_000 {
                    if sig.mood == "thinking" {
                        self.cli_thinking_until = Some(Instant::now() + Duration::from_secs(6));
                        self.last_activity_at = Instant::now();
                    } else if sig.mood == "celebrating" {
                        self.celebrating_until = Some(Instant::now() + Duration::from_secs(4));
                        self.last_activity_at = Instant::now();
                    }
                    if let Some(label) = sig.active_task_label {
                        self.cli_active_task = Some((label, sig.active_ticket, Instant::now()));
                    }
                    if sig.toast_id > self.last_cli_toast_id {
                        self.last_cli_toast_id = sig.toast_id;
                        if self.config.hud.pet_speech
                            && let Some(t) = sig.toast_text
                        {
                            let tone = sig
                                .speech_tone
                                .as_deref()
                                .map(SpeechTone::from_str_lossy)
                                .unwrap_or(SpeechTone::Normal);
                            self.set_toast_with_tone(t, tone);
                        }
                    }
                }
            }
            self.check_wild_encounter_expiry();
        }
    }

    fn apply_action(&mut self, ctx: &egui::Context, action: GuiAction) {
        self.last_activity_at = Instant::now();
        match action {
            GuiAction::OpenHub(tab) => {
                self.hub.active_tab = tab;
                self.hub_open = true;
                self.hub_just_opened = true;
            }
            GuiAction::OpenResetModal => {
                self.hub.active_tab = HubTab::Settings;
                self.hub.reset_full_factory = false;
                self.hub.reset_modal_open = true;
                self.hub_open = true;
                self.hub_just_opened = true;
            }
            GuiAction::ToggleContextMenu => {
                let now = Instant::now();
                self.context_menu.open = !self.context_menu.open;
                self.context_menu.opened_at = now;
                self.context_menu.last_inside_at = now;
                self.context_menu.last_applied_rect = None;
                self.context_menu.submenu = ContextSubmenu::None;
                if self.context_menu.open {
                    self.hover_active_until = None;
                }
            }
            GuiAction::HidePet => {
                self.pet_visible = false;
                self.hover_active_until = None;
                self.context_menu.open = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
            GuiAction::Quit => {
                self.conn_stop.store(true, Ordering::Relaxed);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            GuiAction::PetPartner => {
                self.context_menu.open = false;
                if let Ok(fr) = GameEngine::pet_active_partner(&mut self.store) {
                    self.reload_snapshot();
                    self.celebrating_until = Some(Instant::now() + Duration::from_secs(3));
                    let now = Instant::now();
                    for dx in [-14.0, 0.0, 14.0] {
                        self.hearts.push(HeartParticle { born: now, dx });
                    }
                    if self.config.hud.pet_speech {
                        self.emit_speech(SpeechEvent::Petted { friendship: fr });
                    } else {
                        self.set_toast(format!("♥ Happy! ({fr}/255)"));
                    }
                }
            }
            GuiAction::StartEvolution(pending) => {
                let is_shiny = self
                    .snapshot
                    .box_pokemon
                    .iter()
                    .find(|p| p.id == pending.pokemon_id)
                    .map(|p| p.is_shiny)
                    .unwrap_or(false);
                self.hover_active_until = None;
                self.context_menu.open = false;
                self.ceremony = Some(EvolutionCeremony::new(pending, &self.pokedex, is_shiny));
            }
            GuiAction::ThrowBall(ball_key) => {
                let expected_id = self.snapshot.wild_encounter.as_ref().map(|w| w.encounter_id);
                match GameEngine::throw_ball_for_encounter(
                    &mut self.store,
                    &self.pokedex,
                    &ball_key,
                    expected_id,
                ) {
                    Ok(outcome) => {
                        let name = self
                            .pokedex
                            .get(outcome.species_id)
                            .map(|s| s.name.clone())
                            .unwrap_or_else(|| "Pokemon".to_string());
                        if outcome.caught {
                            play_sfx(&self.config.audio, SfxKind::Catch);
                            self.celebrating_until = Some(Instant::now() + Duration::from_secs(5));
                            self.set_toast(random_speech(
                                SpeechEvent::WildCaught { name: &name },
                                self.partner_primary_type(),
                            ));
                        } else {
                            self.set_toast(random_speech(
                                SpeechEvent::BrokeFree { name: &name },
                                self.partner_primary_type(),
                            ));
                        }
                        self.catch_anim_settled_at = None;
                        self.catch_anim = Some(GuiCatchAnim {
                            outcome,
                            species_name: name,
                            started_at: Instant::now(),
                        });
                        self.reload_snapshot();
                    }
                    Err(e) => {
                        self.reload_snapshot();
                        self.set_toast(e.to_string());
                    }
                }
            }
            GuiAction::DismissWild => {
                let expected_id = self.snapshot.wild_encounter.as_ref().map(|w| w.encounter_id);
                let _ = GameEngine::dismiss_wild_encounter_for(&mut self.store, expected_id);
                self.reload_snapshot();
                self.set_toast("Got away safely!");
            }
            GuiAction::SwitchPartner(id) => {
                if GameEngine::switch_partner(&mut self.store, id).is_ok() {
                    self.reload_snapshot();
                    self.set_toast("Switched active partner!");
                }
            }
            GuiAction::SetNickname(id, nick) => {
                if GameEngine::set_nickname(&mut self.store, id, nick.as_deref()).is_ok() {
                    self.reload_snapshot();
                    self.hub.status_banner = Some("Saved nickname!".to_string());
                }
            }
            GuiAction::ToggleEverstone(id) => {
                if let Ok(held) = GameEngine::toggle_everstone(&mut self.store, id) {
                    self.reload_snapshot();
                    self.hub.status_banner = Some(if held {
                        "Everstone equipped (hides Evolve indicator).".to_string()
                    } else {
                        "Everstone removed.".to_string()
                    });
                }
            }
            GuiAction::ChooseStarter {
                species_id,
                nickname,
            } => {
                match GameEngine::choose_starter(
                    &mut self.store,
                    &self.pokedex,
                    species_id,
                    nickname,
                    self.config.gameplay.shiny_odds_denom,
                ) {
                    Ok(mon) => {
                        self.reload_snapshot();
                        let display_name = {
                            let sp_name = self
                                .pokedex
                                .get(mon.species_id)
                                .map(|s| s.name.as_str())
                                .unwrap_or("Pokemon");
                            mon.display_name(sp_name).to_string()
                        };
                        play_sfx(&self.config.audio, SfxKind::Catch);
                        self.celebrating_until = Some(Instant::now() + Duration::from_secs(5));
                        self.set_toast(format!(
                            "Welcome, {}{}!",
                            display_name,
                            if mon.is_shiny { " ★SHINY" } else { "" }
                        ));
                        self.hub.status_banner = Some(format!(
                            "Partner chosen: {display_name}! Look for them floating on your desktop."
                        ));
                        if !self.pet_visible {
                            self.pet_visible = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                        }
                    }
                    Err(err) => {
                        self.reload_snapshot();
                        self.hub.status_banner = Some(err.to_string());
                    }
                }
            }
            GuiAction::BuyItem { key, qty } => {
                match GameEngine::buy_item(&mut self.store, &key, qty) {
                    Ok(rem) => {
                        self.reload_snapshot();
                        let msg = format!(
                            "Purchased {qty}x {} ({} left)",
                            crate::data::species::pretty_item_key(&key),
                            format_price(rem)
                        );
                        self.set_toast(msg.clone());
                        self.hub.status_banner = Some(msg);
                    }
                    Err(e) => {
                        self.hub.status_banner = Some(e.to_string());
                        self.set_toast(e.to_string());
                    }
                }
            }
            GuiAction::SetPetSize(sz) => {
                self.config.hud.pet_size = sz.clone();
                let _ = self.config.save(&self.paths);
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(pet_window_size(&sz)));
                self.hub.status_banner = Some(format!("Floating pet size set to {sz}."));
            }
            GuiAction::SetPacing(pacing) => {
                self.config.gameplay.pacing = pacing;
                let _ = self.config.save(&self.paths);
                self.hub.status_banner = Some(format!("EXP pacing set to {}.", pacing.label()));
            }
            GuiAction::ToggleAudio => {
                self.config.audio.enabled = !self.config.audio.enabled;
                let _ = self.config.save(&self.paths);
                if self.config.audio.enabled {
                    play_sfx(&self.config.audio, SfxKind::LevelUp);
                }
            }
            GuiAction::SetAudioVolume { volume, persist } => {
                self.config.audio.volume = volume.clamp(0.0, 1.0);
                if persist {
                    let _ = self.config.save(&self.paths);
                }
            }
            GuiAction::TestChime => {
                let mut tmp = self.config.audio.clone();
                tmp.enabled = true;
                play_sfx(&tmp, SfxKind::LevelUp);
            }
            GuiAction::ToggleGentleRoam => {
                self.config.hud.gentle_roam = !self.config.hud.gentle_roam;
                let _ = self.config.save(&self.paths);
            }
            GuiAction::TogglePetSpeech => {
                self.config.hud.pet_speech = !self.config.hud.pet_speech;
                let _ = self.config.save(&self.paths);
                if !self.config.hud.pet_speech {
                    self.toast = None;
                }
            }
            GuiAction::ToggleTaskAwareSpeech => {
                self.config.hud.task_aware_speech = !self.config.hud.task_aware_speech;
                let _ = self.config.save(&self.paths);
                self.hub.status_banner = Some(if self.config.hud.task_aware_speech {
                    "Task-aware partner speech enabled (tracks active ticket, topic & steps)."
                        .to_string()
                } else {
                    "Task-aware speech paused (using classic partner lines).".to_string()
                });
            }
            GuiAction::SetPinnedTask(raw) => {
                if let Some(pin) = PinnedTask::from_input(
                    &raw,
                    self.config.hud.custom_ticket_pattern.as_deref(),
                    pet::now_ms(),
                ) {
                    let _ = pet::save_pinned_task(&self.paths, &pin);
                    self.last_pinned_sync_ms = Some(pin.updated_at_ms);
                    self.hub.pinned_task_buf = pin.raw.clone();
                    let label = pin.display_label();
                    self.task_tracker.set_pinned_task(Some(pin.clone()));
                    self.hub.status_banner = Some(format!("Pinned task: {label}"));
                    let now = Instant::now();
                    let ctx = self.task_tracker.context_for_provider(
                        self.active_app.unwrap_or("pinned"),
                        None,
                        TaskPhase::Starting,
                        now,
                    );
                    self.emit_task_speech(TaskSpeechEvent::Starting { ctx: &ctx });
                }
            }
            GuiAction::ClearPinnedTask => {
                let _ = pet::clear_pinned_task(&self.paths);
                self.last_pinned_sync_ms = None;
                self.hub.pinned_task_buf.clear();
                self.task_tracker.set_pinned_task(None);
                self.hub.status_banner = Some("Cleared pinned task.".to_string());
            }
            GuiAction::SetCustomTicketPattern(pattern) => {
                if let Some(ref pat) = pattern
                    && !is_valid_custom_ticket_pattern(pat)
                {
                    self.hub.status_banner = Some(format!(
                        "Invalid custom ticket regex '{pat}'. Example: OPS-[0-9]{{3,6}}"
                    ));
                } else {
                    self.config.hud.custom_ticket_pattern = pattern.clone();
                    let _ = self.config.save(&self.paths);
                    self.task_tracker.set_custom_ticket_pattern(pattern.clone());
                    if let Ok(mut g) = self.ticket_pattern_shared.write() {
                        *g = pattern.clone();
                    }
                    self.hub.status_banner = Some(match pattern {
                        Some(p) => format!("Saved custom ticket pattern: {p}"),
                        None => "Cleared custom ticket pattern (using built-in formats)."
                            .to_string(),
                    });
                }
            }
            GuiAction::SetTrainerName(name) => {
                self.config.trainer_name = name.clone();
                let _ = self.config.save(&self.paths);
                let _ = self.store.transact(|tx| {
                    crate::db::set_meta(tx, "trainer_name", &name)?;
                    Ok(())
                });
                self.reload_snapshot();
                self.hub.status_banner = Some("Updated trainer name!".to_string());
            }
            GuiAction::ToggleConnector { id, enabled } => {
                match id.as_str() {
                    "antigravity" => self.config.connections.antigravity = enabled,
                    "codex" => self.config.connections.codex = enabled,
                    "chatgpt_desktop" => self.config.connections.chatgpt_desktop = enabled,
                    "claude_code" => self.config.connections.claude_code = enabled,
                    "claude_desktop" => self.config.connections.claude_desktop = enabled,
                    "gemini" => self.config.connections.gemini = enabled,
                    _ => {}
                }
                let _ = self.config.save(&self.paths);
                if let Ok(mut g) = self.conn_cfg.write() {
                    *g = self.config.connections.clone();
                }
                // Update cached toggle flag immediately for snappy UI, then reconcile off UI thread.
                for st in &mut self.connector_statuses {
                    if st.id == id {
                        st.enabled = enabled;
                    }
                }
                self.conn_refresh.store(true, Ordering::Release);
                self.hub.status_banner = Some(format!(
                    "{} {}",
                    crate::signals::connectors::app_display_name(&id),
                    if enabled { "connected." } else { "paused." }
                ));
            }
            GuiAction::TogglePresenceFallback(enabled) => {
                self.config.connections.desktop_presence_fallback = enabled;
                let _ = self.config.save(&self.paths);
                if let Ok(mut g) = self.conn_cfg.write() {
                    *g = self.config.connections.clone();
                }
                self.conn_refresh.store(true, Ordering::Release);
            }
            GuiAction::ToggleAutoLaunchOnAiSession(enabled) => {
                self.config.connections.auto_launch_on_ai_session = enabled;
                let _ = self.config.save(&self.paths);
                if let Ok(mut g) = self.conn_cfg.write() {
                    *g = self.config.connections.clone();
                }
                self.hub.status_banner = Some(if enabled {
                    "Auto-launch enabled: starting a hooked AI session will relaunch the pet if closed."
                        .to_string()
                } else {
                    "Auto-launch paused: hooks still track EXP without relaunching the pet."
                        .to_string()
                });
            }
            GuiAction::ToggleLaunchAtStartup(enabled) => {
                let res = if enabled {
                    startup::enable_startup()
                } else {
                    startup::disable_startup()
                };
                match res {
                    Ok(st) => {
                        self.startup_enabled = st.enabled;
                        self.hub.status_banner = Some(if st.enabled {
                            format!(
                                "Launch at computer startup enabled ({}).",
                                st.mechanism
                            )
                        } else {
                            format!(
                                "Launch at computer startup disabled ({}).",
                                st.mechanism
                            )
                        });
                    }
                    Err(e) => {
                        self.startup_enabled = startup::is_startup_enabled();
                        self.hub.status_banner =
                            Some(format!("Could not update Launch at Startup: {e}"));
                    }
                }
            }
            GuiAction::InstallHook(prov) => match install_integrations(Some(&prov)) {
                Ok(()) => {
                    self.conn_refresh.store(true, Ordering::Release);
                    self.hub.status_banner = Some(format!(
                        "Installed {prov} integration (auto-launch hook + /pokecompanion skill; original config backed up to .poke.bak)."
                    ));
                }
                Err(e) => {
                    self.hub.status_banner = Some(format!("Integration install failed: {e}"));
                }
            },
            GuiAction::UninstallHook(prov) => match uninstall_integrations(Some(&prov)) {
                Ok(()) => {
                    self.conn_refresh.store(true, Ordering::Release);
                    self.hub.status_banner =
                        Some(format!("Removed {prov} integration (hooks + /pokecompanion)."));
                }
                Err(e) => {
                    self.hub.status_banner = Some(format!("Integration uninstall failed: {e}"));
                }
            },
            GuiAction::RefreshConnectors => {
                self.conn_refresh.store(true, Ordering::Release);
                self.hub.status_banner = Some("Refreshing connector status in background...".to_string());
            }
            GuiAction::EnablePack(gen_num) => {
                if is_pack_cached(&self.paths.packs_dir, gen_num) {
                    if !self.config.gameplay.enabled_generations.contains(&gen_num) {
                        self.config.gameplay.enabled_generations.push(gen_num);
                        self.config.gameplay.enabled_generations.sort();
                        let _ = self.config.save(&self.paths);
                    }
                    if let Ok((species, sprites)) =
                        load_cached_pack_pair(&self.paths.packs_dir, gen_num)
                    {
                        self.swap_generation_pair(gen_num, species, sprites);
                    }
                    self.start_missing_sprite_repair();
                    self.hub.status_banner =
                        Some(format!("Enabled cached Generation {gen_num} pack!"));
                } else {
                    self.cancel_pending_pack_work();
                    let (tx, rx) = mpsc::channel();
                    let cancel = Arc::new(AtomicBool::new(false));
                    let epoch = self.pack_epoch;
                    let packs_dir = self.paths.packs_dir.clone();
                    self.pack_rx = Some(rx);
                    self.pack_cancel = Some(Arc::clone(&cancel));
                    self.pack_progress = Some(PackDownloadProgress {
                        gen_num,
                        current: 0,
                        total: 1,
                        label: "Starting...".to_string(),
                        error: None,
                    });
                    thread::spawn(move || {
                        let opts = PackFetchOptions {
                            cancel: Some(Arc::clone(&cancel)),
                            ..Default::default()
                        };
                        let res = fetch_and_cache_pack_with_options(
                            &packs_dir,
                            gen_num,
                            &opts,
                            |cur, total, lbl| {
                                let _ = tx.send(PackMsg::Progress {
                                    epoch,
                                    gen_num,
                                    current: cur,
                                    total,
                                    label: lbl.to_string(),
                                });
                            },
                        );
                        match res {
                            Ok(_) => {
                                if !cancel.load(Ordering::Acquire) {
                                    match load_cached_pack_pair(&packs_dir, gen_num) {
                                        Ok((species, sprites)) => {
                                            let _ = tx.send(PackMsg::Loaded {
                                                epoch,
                                                gen_num,
                                                species,
                                                sprites,
                                                enable_in_config: true,
                                                banner: format!(
                                                    "Generation {gen_num} pack downloaded and enabled!"
                                                ),
                                                finish: true,
                                            });
                                        }
                                        Err(e) => {
                                            let _ = tx.send(PackMsg::Error {
                                                epoch,
                                                gen_num,
                                                err: e.to_string(),
                                            });
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                if !cancel.load(Ordering::Acquire) {
                                    let _ = tx.send(PackMsg::Error {
                                        epoch,
                                        gen_num,
                                        err: e.to_string(),
                                    });
                                }
                            }
                        }
                    });
                }
            }
            GuiAction::DisablePack(gen_num) => {
                if gen_num != 1 {
                    self.config
                        .gameplay
                        .enabled_generations
                        .retain(|&g| g != gen_num);
                    let _ = self.config.save(&self.paths);
                    self.pokedex.remove_generation(gen_num);
                    self.sprites.remove_generation(gen_num);
                    if let Some(info) = gen_info(gen_num) {
                        self.textures
                            .invalidate_species_range(info.start_id, info.end_id);
                    }
                    self.hub.status_banner = Some(format!("Disabled Generation {gen_num} pack."));
                }
            }
            GuiAction::RepairPacks => {
                let missing = find_missing_pack_sprites(
                    &self.paths.packs_dir,
                    &self.config.gameplay.enabled_generations,
                    &self.sprites,
                );
                if missing.is_empty() {
                    self.hub.status_banner =
                        Some("All enabled generation sprites are already complete!".to_string());
                } else {
                    self.start_missing_sprite_repair();
                }
            }
            GuiAction::ResetSave { full_factory } => {
                if full_factory {
                    self.cancel_pending_pack_work();
                }
                if let Ok(()) = GameEngine::reset_save(
                    &mut self.store,
                    &self.paths,
                    &mut self.config,
                    full_factory,
                ) {
                    if let Ok(mut g) = self.conn_cfg.write() {
                        *g = self.config.connections.clone();
                    }
                    self.conn_refresh.store(true, Ordering::Release);
                    if full_factory {
                        self.textures.on_pack_reset();
                        for gen_num in 2..=9u8 {
                            self.pokedex.remove_generation(gen_num);
                            self.sprites.remove_generation(gen_num);
                            if let Some(info) = gen_info(gen_num) {
                                self.textures
                                    .invalidate_species_range(info.start_id, info.end_id);
                            }
                        }
                    }
                    self.reload_snapshot();
                    self.ceremony = None;
                    self.catch_anim = None;
                    self.hover_active_until = None;
                    self.context_menu.open = false;
                    self.hub.trainer_name_buf = self.config.trainer_name.clone();
                    self.hub.box_selected_id = None;
                    self.hub.box_nickname_loaded_for = None;
                    self.hub.active_tab = HubTab::Starter;
                    self.hub_open = true;
                    self.hub.status_banner = Some(
                        "Save reset complete! Choose your brand new first-stage starter below."
                            .to_string(),
                    );
                }
            }
        }
    }
}

impl Drop for PokeGuiApp {
    fn drop(&mut self) {
        self.conn_stop.store(true, Ordering::Relaxed);
        if let Some(ref flag) = self.pack_cancel {
            flag.store(true, Ordering::Release);
        }
    }
}

impl eframe::App for PokeGuiApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_background_events(ctx);

        // Pin active partner and active evolution ceremony species so cold LRU evictions
        // never drop currently displayed primary sprites, and pump incremental GPU uploads.
        let mut pinned = Vec::with_capacity(4);
        if let Some(ref partner) = self.snapshot.active_partner {
            pinned.push((partner.species_id, partner.is_shiny));
        }
        if let Some(ref ceremony) = self.ceremony {
            pinned.push((ceremony.pending.from_species_id, ceremony.is_shiny));
            pinned.push((ceremony.pending.to_species_id, ceremony.is_shiny));
        }
        self.textures.begin_frame(ctx, &pinned);

        // Track floating pet outer rect, detect active dragging, & persist position after settling
        let mut is_dragging_pet = false;
        let mut pos_save_at = None;
        if let Some(outer) = ctx.input(|i| i.viewport().outer_rect) {
            self.pet_outer_rect = outer;
            let cur_pos = outer.min;
            if self
                .last_observed_pos
                .is_none_or(|p| (p.x - cur_pos.x).abs() > 1.5 || (p.y - cur_pos.y).abs() > 1.5)
            {
                self.last_observed_pos = Some(cur_pos);
                self.last_pos_changed_at = Instant::now();
                is_dragging_pet = true;
            } else if self.last_pos_changed_at.elapsed() < Duration::from_millis(220) {
                is_dragging_pet = true;
            } else if self.last_pos_changed_at.elapsed() >= Duration::from_millis(450)
                && self
                    .last_saved_pos
                    .is_none_or(|p| (p.x - cur_pos.x).abs() > 2.0 || (p.y - cur_pos.y).abs() > 2.0)
            {
                self.last_saved_pos = Some(cur_pos);
                let _ = pet::save_pet_pos(
                    &self.paths,
                    PetPos {
                        x: cur_pos.x,
                        y: cur_pos.y,
                    },
                );
            } else if self
                .last_saved_pos
                .is_none_or(|p| (p.x - cur_pos.x).abs() > 2.0 || (p.y - cur_pos.y).abs() > 2.0)
            {
                pos_save_at = Some(self.last_pos_changed_at + Duration::from_millis(450));
            }
        }
        if is_dragging_pet && !self.config.hud.gentle_roam {
            self.hover_active_until = None;
            self.context_menu.open = false;
        }

        // Optional Gentle Roam stays smoothly inside whichever monitor the pet is currently on
        let hover_shown = self.hover_active_until.is_some_and(|u| Instant::now() < u);
        let gentle_roam_active = self.config.hud.gentle_roam
            && self.pet_visible
            && !hover_shown
            && !self.context_menu.open
            && self.ceremony.is_none()
            && self.snapshot.active_partner.is_some();
        if gentle_roam_active && self.roam_last_tick.elapsed() >= Duration::from_millis(40) {
            self.roam_last_tick = Instant::now();
            let fallback_mon = ctx
                .input(|i| i.viewport().monitor_size)
                .unwrap_or(egui::Vec2::new(1440.0, 900.0));
            let screen = screen_bounds_for_point(self.pet_outer_rect.center(), fallback_mon);
            let min_x = screen.left() + 40.0;
            let max_x = (screen.right() - 40.0 - self.pet_outer_rect.width()).max(min_x);
            let mut nx = self.pet_outer_rect.min.x + self.roam_dir * 0.65;
            if nx <= min_x {
                nx = min_x;
                self.roam_dir = 1.0;
            } else if nx >= max_x {
                nx = max_x;
                self.roam_dir = -1.0;
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(Pos2::new(
                nx,
                self.pet_outer_rect.min.y,
            )));
        }

        // Prune expired speech bubble, hearts, catch anim
        let bubble_lifetime =
            Duration::from_millis((SPEECH_BUBBLE_LIFETIME_SECS * 1000.0) as u64);
        if self
            .toast
            .as_ref()
            .is_some_and(|(_, born, _)| born.elapsed() >= bubble_lifetime)
        {
            self.toast = None;
        }
        self.hearts.retain(|h| h.born.elapsed().as_secs_f32() < 1.4);
        if self.catch_anim.as_ref().is_some_and(|c| c.is_finished()) {
            let broke_free = self
                .catch_anim
                .as_ref()
                .is_some_and(|c| !c.outcome.caught);
            self.catch_anim = None;
            if broke_free && self.snapshot.wild_encounter.is_some() {
                self.catch_anim_settled_at = Some(Instant::now());
            }
        }

        // Event-driven mood transition speech (entering Thinking or Napping)
        let now_frame = Instant::now();
        let mood = self.current_mood();
        if mood != self.prev_mood {
            match mood {
                CompanionMood::Thinking => {
                    if self.config.hud.task_aware_speech {
                        let recently_spoke = self
                            .toast
                            .as_ref()
                            .is_some_and(|(_, born, _)| born.elapsed() < Duration::from_secs(3));
                        if !recently_spoke
                            && self.config.hud.pet_speech
                            && self.snapshot.active_partner.is_some()
                            && self
                                .last_working_speech_at
                                .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
                        {
                            self.last_working_speech_at = Some(now_frame);
                            let prov = self.active_app.unwrap_or("ai");
                            let ctx = self.task_tracker.context_for_provider(
                                prov,
                                None,
                                TaskPhase::Doing,
                                now_frame,
                            );
                            if ctx.has_specific_context() || self.active_app.is_some() {
                                self.emit_task_speech(TaskSpeechEvent::Doing { ctx: &ctx });
                            }
                        }
                    } else {
                        self.emit_working_speech();
                    }
                }
                CompanionMood::Napping => self.emit_speech(SpeechEvent::Napping),
                _ => {}
            }
            self.prev_mood = mood;
        }

        let elapsed_ms = self.booted_at.elapsed().as_millis() as u64;
        let toast_view = self
            .toast
            .as_ref()
            .map(|(txt, born, tone)| (txt.as_str(), born.elapsed().as_secs_f32(), *tone));

        let active_task_display = self.task_tracker.active_display(now_frame).or_else(|| {
            self.cli_active_task
                .as_ref()
                .filter(|(_, _, ts)| ts.elapsed() <= Duration::from_secs(900))
                .map(|(label, ticket, _)| ActiveTaskDisplay {
                    ticket: ticket.clone(),
                    label: label.clone(),
                    phase: TaskPhase::Doing,
                    provider: "cli".to_string(),
                    is_pinned: false,
                })
        });

        let rctx = PetRenderCtx {
            snapshot: &self.snapshot,
            pokedex: &self.pokedex,
            sprites: &self.sprites,
            config: &self.config,
            paths: &self.paths,
            mood,
            active_app: self.active_app,
            active_task: active_task_display.as_ref(),
            toast: toast_view,
            hearts: &self.hearts,
            catch_anim: self.catch_anim.as_ref(),
            elapsed_ms,
            pet_visible: self.pet_visible,
        };

        // 1. Render Floating Pet (Root Viewport)
        let (pet_hovered, pin_hover, rendered_sprite_h, mut pending_actions) =
            render_floating_pet(ctx, &rctx, &mut self.textures);

        let has_evolve_pill = self
            .snapshot
            .active_partner
            .as_ref()
            .is_some_and(|p| {
                !all_ready_evolutions(p, &self.pokedex, &self.snapshot.inventory).is_empty()
            });
        let popup_anchor_rect = pet_visual_anchor_rect(
            self.pet_outer_rect,
            rendered_sprite_h,
            has_evolve_pill,
            self.snapshot.wild_encounter.is_some(),
        );

        if pin_hover {
            self.hover_active_until = Some(Instant::now() + Duration::from_secs(6));
        } else if pet_hovered && !is_dragging_pet && !self.context_menu.open {
            self.hover_active_until = Some(Instant::now() + Duration::from_millis(340));
        }

        // 2. Render Hover Stats Card Viewport (suppressed while dragging, Context Menu, or Ceremony)
        let show_hover = self.pet_visible
            && !is_dragging_pet
            && !self.context_menu.open
            && self.ceremony.is_none()
            && self.snapshot.active_partner.is_some()
            && self.hover_active_until.is_some_and(|u| Instant::now() < u);
        if show_hover {
            let (card_hovered, card_actions) =
                render_hover_card(ctx, &rctx, &mut self.textures, popup_anchor_rect);
            if card_hovered {
                self.hover_active_until = Some(Instant::now() + Duration::from_millis(340));
            }
            pending_actions.extend(card_actions);
        }

        // 2a. Render Floating Comic Speech Bubble Viewport (hidden while Hover Card, Context Menu, Ceremony, or Dragging)
        let show_speech = self.pet_visible
            && !show_hover
            && !is_dragging_pet
            && !self.context_menu.open
            && self.ceremony.is_none()
            && self.snapshot.active_partner.is_some()
            && rctx.toast.is_some();
        if show_speech {
            render_speech_bubble(ctx, &rctx, popup_anchor_rect);
        }

        // 2b. Render Dedicated Unclipped Right-Click Context Menu Viewport
        if self.pet_visible && self.context_menu.open {
            let ctx_actions = render_context_menu_viewport(
                ctx,
                &rctx,
                &mut self.context_menu,
                self.pet_outer_rect,
                pet_hovered,
            );
            pending_actions.extend(ctx_actions);
        }

        // 3. Render Centered Frosted Evolution Ceremony Viewport (centered on pet's current monitor)
        if let Some(ref mut ceremony) = self.ceremony {
            ceremony.render_viewport(
                ctx,
                &self.paths,
                &self.sprites,
                &mut self.textures,
                self.pet_outer_rect,
                elapsed_ms,
            );
            match ceremony.tick_outcome() {
                CeremonyOutcome::CommitNow => {
                    match GameEngine::complete_evolution(
                        &mut self.store,
                        &self.pokedex,
                        &ceremony.pending,
                    ) {
                        Ok(new_name) => {
                            ceremony.committed = true;
                            play_sfx(&self.config.audio, SfxKind::Evolution);
                            self.celebrating_until =
                                Some(Instant::now() + Duration::from_secs(6));
                            self.set_toast(random_speech(
                                SpeechEvent::Evolved {
                                    new_name: &new_name,
                                },
                                self.partner_primary_type(),
                            ));
                            self.reload_snapshot();
                        }
                        Err(err) => {
                            ceremony.committed = true;
                            self.reload_snapshot();
                            self.set_toast(err.to_string());
                        }
                    }
                }
                CeremonyOutcome::Cancelled => {
                    self.set_toast("Evolution cancelled!");
                    self.ceremony = None;
                }
                CeremonyOutcome::Finished => {
                    self.ceremony = None;
                }
                CeremonyOutcome::Running => {}
            }
        }

        // 4. Render 6-Tab Trainer Hub Secondary Viewport (when open)
        if self.hub_open {
            let hub_actions = render_trainer_hub_viewport(
                ctx,
                &mut self.hub,
                &mut self.hub_open,
                &self.snapshot,
                &self.pokedex,
                &self.sprites,
                &self.config,
                &self.paths,
                &mut self.textures,
                self.active_app,
                active_task_display.as_ref(),
                self.task_tracker.pinned_task(),
                &self.connector_statuses,
                self.pack_progress.as_ref(),
                self.startup_enabled,
                elapsed_ms,
            );
            pending_actions.extend(hub_actions);
        }

        // Apply all queued actions cleanly in-process
        for act in pending_actions {
            self.apply_action(ctx, act);
        }

        // Enforce macOS Full-Screen Space overlay flags (Accessory policy + FullScreenAuxiliary
        // + CanJoinAllSpaces + Status/PopUp levels) across root & newly spawned secondary windows
        let bring_hub = std::mem::take(&mut self.hub_just_opened);
        self.overlay_sync.sync(bring_hub);

        // Event-driven repaint scheduling based on next actual GIF frame, motion, hover, toast,
        // countdown, mood transition, and cross-process DB sync deadlines.
        let now = Instant::now();
        let db_poll_interval = if self.pet_visible || self.hub_open {
            DB_POLL_VISIBLE_INTERVAL
        } else {
            DB_POLL_HIDDEN_INTERVAL
        };
        let has_ready_evolutions = self
            .snapshot
            .active_partner
            .as_ref()
            .is_some_and(|p| !all_ready_evolutions(p, &self.pokedex, &self.snapshot.inventory).is_empty());
        let partner_is_shiny = self
            .snapshot
            .active_partner
            .as_ref()
            .is_some_and(|p| p.is_shiny);
        let napping_at = if mood == CompanionMood::Idle {
            Some(self.last_activity_at + Duration::from_secs(120))
        } else {
            None
        };
        let wild_next_second_ms = self.snapshot.wild_encounter.as_ref().map(|_| {
            let subsec = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_millis() as u64)
                .unwrap_or(0);
            1000u64.saturating_sub(subsec).max(16)
        });
        let schedule = RepaintScheduleInput {
            now,
            pet_visible: self.pet_visible,
            hub_open: self.hub_open,
            is_dragging: is_dragging_pet,
            gentle_roam_active,
            has_ceremony: self.ceremony.is_some(),
            has_catch_anim: self.catch_anim.is_some(),
            has_hearts: !self.hearts.is_empty(),
            has_pack_job: self.pack_rx.is_some(),
            has_pending_gif_uploads: self.textures.has_pending_uploads(),
            next_gif_frame_ms: self.textures.frame_next_anim_delay_ms(),
            mood,
            partner_is_shiny,
            has_ready_evolutions,
            hover_active_until: self.hover_active_until,
            toast_expires_at: self
                .toast
                .as_ref()
                .map(|(_, born, _)| {
                    *born + Duration::from_millis((SPEECH_BUBBLE_LIFETIME_SECS * 1000.0) as u64)
                }),
            celebrating_until: self.celebrating_until,
            cli_thinking_until: self.cli_thinking_until,
            napping_at,
            wild_next_second_ms,
            catch_settled_until: self
                .catch_anim_settled_at
                .map(|t| t + Duration::from_millis(1200)),
            pos_save_at,
            next_db_poll_at: self.last_db_poll + db_poll_interval,
            elapsed_ms,
        };
        ctx.request_repaint_after(compute_next_repaint_delay(&schedule));
    }
}

/// Launches the pure native Rust cross-platform GUI (Floating Pet + System Tray + Ceremony + Trainer Hub).
pub fn run_native_gui() -> Result<()> {
    let paths = AppPaths::resolve()?;

    let instance_guard = match GuiInstanceGuard::try_acquire(&paths)? {
        GuiAcquireOutcome::Acquired(guard) => *guard,
        GuiAcquireOutcome::AlreadyRunning => {
            let _ = pet::signal_existing_gui_focus(&paths);
            return Ok(());
        }
    };

    let config = AppConfig::load_or_create(&paths)?;
    let pokedex = Pokedex::load(&paths.packs_dir, &config.gameplay.enabled_generations)?;
    let sprites = SpriteBank::load(&paths.packs_dir, &config.gameplay.enabled_generations)?;
    let store = Store::open(&paths.db_file, &config.trainer_name)?;
    let snapshot = store.load_snapshot()?;

    let init_sz = pet_window_size(&config.hud.pet_size);
    let init_pos = pet::load_pet_pos(&paths)
        .map(|p| Pos2::new(p.x, p.y))
        .unwrap_or(Pos2::new(1080.0, 620.0));

    let icon_rgba = build_pokeball_rgba(64);
    let app_icon = egui::IconData {
        rgba: icon_rgba,
        width: 64,
        height: 64,
    };

    let viewport = egui::ViewportBuilder::default()
        .with_title("Poke Companion")
        .with_inner_size(init_sz)
        .with_position(init_pos)
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_resizable(false)
        .with_taskbar(false)
        .with_icon(Arc::new(app_icon));

    #[allow(unused_mut)]
    let mut options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    // On macOS, boot winit's NSApplication directly in Accessory policy (Menu Bar only, no Dock)
    // and without stealing activation on launch — required by macOS WindowServer so floating
    // overlay windows bind cleanly onto native Full-Screen Spaces (e.g. full-screen Antigravity/VS Code).
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        options.event_loop_builder = Some(Box::new(|builder| {
            builder.with_activation_policy(ActivationPolicy::Accessory);
            builder.with_activate_ignoring_other_apps(false);
        }));
    }

    let res = eframe::run_native(
        "Poke Companion",
        options,
        Box::new(move |cc| {
            let wake_ctx = cc.egui_ctx.clone();
            let wakeup: WakeupCallback = Arc::new(move || {
                wake_ctx.request_repaint();
            });
            instance_guard.set_wakeup(wakeup.clone());
            let app = PokeGuiApp::new(
                paths,
                config,
                pokedex,
                sprites,
                store,
                snapshot,
                instance_guard,
                wakeup,
            );
            app.instance_guard.mark_ready()?;
            Ok(Box::new(app))
        }),
    );

    if let Err(err) = res {
        anyhow::bail!("Native GUI exited with error: {err}");
    }
    Ok(())
}
