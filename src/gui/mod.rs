pub mod ceremony;
pub mod hub;
pub mod macos_overlay;
mod persistence;
pub mod pet_viewport;
pub mod textures;
pub mod tray;

use crate::audio::{SfxKind, play_sfx};
use crate::config::{AppConfig, AppPaths, ConnectionsConfig, PacingPreset, SpriteStyle};
use crate::data::Pokedex;
use crate::data::packs::{ALL_GENERATIONS, gen_info};
use crate::data::species::PokemonType;
use crate::db::Store;
use crate::db::models::TrainerSnapshot;
use crate::game::encounter::{THROW_RESULT_GRACE_SECS, wild_remaining_secs};
use crate::game::evolution::{PendingEvolution, all_ready_evolutions};
use crate::game::shop::format_price;
use crate::game::{GameEngine, TaskSignalKind};
use crate::gui::ceremony::{CeremonyOutcome, EvolutionCeremony};
use crate::gui::hub::{HubState, HubTab, render_trainer_hub_viewport};
use crate::gui::macos_overlay::{
    OverlaySync, OverlayVisibilitySig, screen_bounds_for_point, should_sync_overlay,
};
use crate::gui::pet_viewport::{
    ContextMenuState, ContextSubmenu, GuiCatchAnim, HoverCardState, PetRenderCtx,
    SPEECH_BUBBLE_LIFETIME_SECS, initial_pet_window_size, pet_visual_anchor_rect,
    render_context_menu_viewport, render_floating_pet, render_hover_card, render_speech_bubble,
};
use crate::gui::textures::{PetSizePreset, TextureBank, WakeupCallback, build_pokeball_rgba};
use crate::gui::tray::{AppTray, TrayAction};
use crate::pet::speech::{
    SpeechEvent, SpeechTone, TaskSpeechEvent, random_speech, random_task_speech,
};
use crate::pet::{self, GuiAcquireOutcome, GuiControlCommand, GuiInstanceGuard, PetPos};
use crate::signals::CompanionMood;
use crate::signals::connectors::{
    ConnectorStatus, ConnectorUpdate, ConnectorWake, spawn_connector_daemon_with_wake,
};
use crate::signals::hooks::{install_integrations, uninstall_integrations};
use crate::startup;
use crate::signals::task_context::{
    ActiveTaskDisplay, PinnedTask, SessionTaskTracker, TaskPhase, TaskUpdate,
    is_valid_custom_ticket_pattern,
};
use crate::sprites::SpriteBank;
use anyhow::Result;
use eframe::egui::{self, Pos2, Rect, Vec2};
use std::path::Path;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime};

type FilePollMeta = Option<(Option<SystemTime>, u64)>;

fn compute_snapshot_metrics(
    snapshot: &TrainerSnapshot,
    pokedex: &Pokedex,
) -> (Vec<PendingEvolution>, (usize, usize, usize)) {
    let ready_evos = snapshot
        .active_partner
        .as_ref()
        .map(|p| all_ready_evolutions(p, pokedex, &snapshot.inventory))
        .unwrap_or_default();
    let dex_counts = (
        snapshot.caught_species_count(),
        snapshot.seen_species_count(),
        snapshot.shiny_species_count(),
    );
    (ready_evos, dex_counts)
}

fn read_file_poll_meta(path: &Path) -> FilePollMeta {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

/// Checks whether a runtime JSON file's `(mtime, len)` changed since `last_meta`.
/// Updates `*last_meta` and returns `true` only when reading/reparsing (or clearing on delete) is needed.
fn file_poll_meta_changed(path: &Path, last_meta: &mut FilePollMeta) -> bool {
    let cur = read_file_poll_meta(path);
    if cur == *last_meta {
        return false;
    }
    *last_meta = cur;
    true
}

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
    SetSpriteStyle(SpriteStyle),
    ClearGifCache,
    SetPacing(PacingPreset),
    ToggleAudio,
    SetAudioVolume(f32),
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
    EnableAllPacks,
    ResetSave {
        full_factory: bool,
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
    pub running_session_expires_at: Option<Instant>,
    pub napping_at: Option<Instant>,
    pub wild_next_second_ms: Option<u64>,
    pub catch_settled_until: Option<Instant>,
    pub pos_save_at: Option<Instant>,
    pub next_db_poll_at: Instant,
    pub elapsed_ms: u64,
}

pub const DB_POLL_VISIBLE_INTERVAL: Duration = Duration::from_millis(250);
pub const DB_POLL_HIDDEN_INTERVAL: Duration = Duration::from_millis(500);
pub const NAPPING_IDLE_SECS: u64 = 300;
const CATCH_ANIM_SETTLE_DURATION: Duration = Duration::from_millis(1200);
const HUB_FOCUS_MAX_ATTEMPTS: u8 = 15;
const HUB_FOCUS_TIMEOUT: Duration = Duration::from_millis(500);

/// Clamps the floating pet window top-left position so the full window remains visible inside
/// `screen` (with a small margin, supporting negative-coordinate secondary monitors and compact
/// 720p displays).
pub fn clamp_pet_pos_to_screen(pos: Pos2, size: Vec2, screen: Rect) -> Pos2 {
    let margin = 10.0;
    let min_x = screen.left() + margin;
    let max_x = (screen.right() - size.x - margin).max(min_x);
    let min_y = screen.top() + margin;
    let max_y = (screen.bottom() - size.y - margin).max(min_y);
    let x = if pos.x.is_finite() {
        pos.x.clamp(min_x, max_x)
    } else {
        max_x
    };
    let y = if pos.y.is_finite() {
        pos.y.clamp(min_y, max_y)
    } else {
        max_y
    };
    Pos2::new(x, y)
}

/// Computes the new top-left window position when dynamically resizing the floating pet from
/// `old_rect` to `new_size` while keeping the pet's feet (bottom-center) anchored in place,
/// clamped strictly inside `screen`.
pub fn anchor_pet_resize_bottom_center(old_rect: Rect, new_size: Vec2, screen: Rect) -> Pos2 {
    let feet_x = old_rect.center().x;
    let feet_y = old_rect.bottom();
    let desired = Pos2::new(
        (feet_x - new_size.x * 0.5).round(),
        (feet_y - new_size.y).round(),
    );
    clamp_pet_pos_to_screen(desired, new_size, screen)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PetMoveKind {
    Unchanged,
    ProgrammaticRoam,
    UserDrag,
}

fn classify_pet_position_change(
    cur_pos: Pos2,
    last_observed_pos: Option<Pos2>,
    expected_roam_pos: Option<Pos2>,
) -> PetMoveKind {
    if let Some(exp) = expected_roam_pos
        && (cur_pos.x - exp.x).abs() <= 2.5
        && (cur_pos.y - exp.y).abs() <= 2.5
    {
        return PetMoveKind::ProgrammaticRoam;
    }
    if last_observed_pos
        .is_none_or(|p| (p.x - cur_pos.x).abs() > 1.5 || (p.y - cur_pos.y).abs() > 1.5)
    {
        PetMoveKind::UserDrag
    } else {
        PetMoveKind::Unchanged
    }
}

#[derive(Debug, Default, Clone)]
struct HubFocusState {
    pending: bool,
    deadline: Option<Instant>,
    attempts: u8,
}

impl HubFocusState {
    fn request(&mut self, now: Instant) {
        self.pending = true;
        self.deadline = Some(now + HUB_FOCUS_TIMEOUT);
        self.attempts = 0;
    }

    fn clear(&mut self) {
        self.pending = false;
        self.deadline = None;
        self.attempts = 0;
    }

    fn sync_with_open(&mut self, hub_open: bool, now: Instant) {
        if !hub_open {
            self.clear();
            return;
        }
        if self.pending
            && (self.attempts >= HUB_FOCUS_MAX_ATTEMPTS
                || self.deadline.is_some_and(|d| now >= d))
        {
            self.clear();
        }
    }

    /// Completes one frame of bounded Hub focus delivery, returning `true` only if another
    /// immediate frame should be scheduled to finish focusing the newly created Hub window.
    fn complete_frame(
        &mut self,
        hub_open: bool,
        hub_rendered_this_frame: bool,
        overlay_focused: bool,
        now: Instant,
    ) -> bool {
        if !hub_open {
            self.clear();
            return false;
        }
        if !self.pending {
            return false;
        }
        if hub_rendered_this_frame && overlay_focused {
            self.clear();
            return false;
        }
        self.attempts = self.attempts.saturating_add(1);
        if self.attempts >= HUB_FOCUS_MAX_ATTEMPTS || self.deadline.is_some_and(|d| now >= d) {
            self.clear();
            return false;
        }
        true
    }
}

fn clear_expired_deadlines(
    now: Instant,
    hover_active_until: &mut Option<Instant>,
    celebrating_until: &mut Option<Instant>,
    cli_thinking_until: &mut Option<Instant>,
    catch_anim_settled_at: &mut Option<Instant>,
) {
    if hover_active_until.is_some_and(|u| now >= u) {
        *hover_active_until = None;
    }
    if celebrating_until.is_some_and(|u| now >= u) {
        *celebrating_until = None;
    }
    if cli_thinking_until.is_some_and(|u| now >= u) {
        *cli_thinking_until = None;
    }
    if catch_anim_settled_at.is_some_and(|t| now >= t + CATCH_ANIM_SETTLE_DURATION) {
        *catch_anim_settled_at = None;
    }
}

fn compute_mood(
    now: Instant,
    has_running_session: bool,
    celebrating_until: Option<Instant>,
    cli_thinking_until: Option<Instant>,
    last_activity_at: Instant,
) -> CompanionMood {
    if celebrating_until.is_some_and(|u| now < u) {
        return CompanionMood::Celebrating;
    }
    if has_running_session || cli_thinking_until.is_some_and(|u| now < u) {
        return CompanionMood::Thinking;
    }
    if now.saturating_duration_since(last_activity_at) >= Duration::from_secs(NAPPING_IDLE_SECS) {
        return CompanionMood::Napping;
    }
    CompanionMood::Idle
}

fn compute_napping_at(mood: CompanionMood, last_activity_at: Instant) -> Option<Instant> {
    if mood == CompanionMood::Idle {
        Some(last_activity_at + Duration::from_secs(NAPPING_IDLE_SECS))
    } else {
        None
    }
}

fn apply_ceremony_commit_result(
    ceremony: &mut Option<EvolutionCeremony>,
    result: Result<String>,
) -> std::result::Result<String, String> {
    match result {
        Ok(new_name) => {
            if let Some(c) = ceremony.as_mut() {
                c.committed = true;
            }
            Ok(new_name)
        }
        Err(err) => {
            *ceremony = None;
            Err(err.to_string())
        }
    }
}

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
        input.running_session_expires_at,
        input.napping_at,
        input.catch_settled_until,
        input.pos_save_at,
    ]
    .into_iter()
    .flatten()
    {
        if deadline > input.now {
            delay = cap(delay, deadline.duration_since(input.now));
        }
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
    cached_ready_evos: Vec<PendingEvolution>,
    cached_dex_counts: (usize, usize, usize),
    textures: TextureBank,
    tray: AppTray,

    // Background desktop app connector daemon
    conn_cfg: Arc<RwLock<ConnectionsConfig>>,
    ticket_pattern_shared: Arc<RwLock<Option<String>>>,
    conn_wake: Arc<ConnectorWake>,
    conn_rx: Receiver<persistence::Batch>,
    expiry_tx: std::sync::mpsc::SyncSender<i64>,
    active_app: Option<&'static str>,
    connector_statuses: Vec<ConnectorStatus>,

    // Per-session ephemeral task & ticket context (never persisted to save.db)
    task_tracker: SessionTaskTracker,
    last_pinned_sync_ms: Option<i64>,
    last_pinned_file_meta: FilePollMeta,
    last_cli_mood_file_meta: FilePollMeta,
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
    last_applied_pet_size: Option<Vec2>,
    pending_pet_geom: Option<(Pos2, Vec2, Instant)>,
    initial_pos_clamped: bool,
    last_observed_pos: Option<Pos2>,
    expected_roam_pos: Option<Pos2>,
    pos_dirty_from_drag: bool,
    last_pos_changed_at: Instant,
    last_saved_pos: Option<Pos2>,
    roam_dir: f32,
    roam_last_tick: Instant,

    hover_active_until: Option<Instant>,
    hover_card: HoverCardState,
    speech_last_rect: Option<(Pos2, Vec2)>,
    context_menu: ContextMenuState,
    toast: Option<(String, Instant, SpeechTone)>,
    hearts: Vec<HeartParticle>,
    catch_anim: Option<GuiCatchAnim>,
    ceremony: Option<EvolutionCeremony>,

    hub_open: bool,
    hub_focus: HubFocusState,
    hub: HubState,
    startup_enabled: bool,
    overlay_sync: OverlaySync,
    last_overlay_sig: OverlayVisibilitySig,
    overlay_sync_countdown: u8,

    // Single-instance OS lock & authenticated control channel (held for full GUI lifetime)
    instance_guard: GuiInstanceGuard,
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
        init_pos: Pos2,
        instance_guard: GuiInstanceGuard,
        wakeup: WakeupCallback,
    ) -> Self {
        let needs_starter = snapshot.active_partner.is_none();
        let known_revision = snapshot.profile.revision;
        let conn_cfg = Arc::new(RwLock::new(config.connections.clone()));
        let ticket_pattern_shared =
            Arc::new(RwLock::new(config.hud.custom_ticket_pattern.clone()));
        let conn_wake = ConnectorWake::new();
        let conn_rx = spawn_connector_daemon_with_wake(
            conn_cfg.clone(),
            Some(ticket_pattern_shared.clone()),
            conn_wake.clone(),
            None,
        );
        let (conn_rx, expiry_tx) = persistence::spawn(
            conn_rx,
            paths.clone(),
            config.clone(),
            pokedex.clone(),
            known_revision,
            wakeup.clone(),
        );
        let tray = AppTray::init(Some(wakeup.clone()));
        let init_sz = initial_pet_window_size(
            &config.hud.pet_size,
            snapshot
                .active_partner
                .as_ref()
                .map(|p| sprites.get(p.species_id, p.is_shiny)),
        );
        let last_cli_mood_file_meta = read_file_poll_meta(&pet::cli_mood_path(&paths));
        let last_cli_toast_id = if last_cli_mood_file_meta.is_some() {
            pet::read_cli_mood(&paths)
                .map(|m| m.toast_id)
                .unwrap_or(0)
        } else {
            0
        };
        let last_pinned_file_meta = read_file_poll_meta(&pet::pinned_task_path(&paths));
        let init_pinned = if last_pinned_file_meta.is_some() {
            pet::load_pinned_task(&paths)
        } else {
            None
        };
        let last_pinned_sync_ms = init_pinned.as_ref().map(|p| p.updated_at_ms);
        let mut task_tracker = SessionTaskTracker::new(config.hud.custom_ticket_pattern.clone());
        task_tracker.set_pinned_task(init_pinned.clone());
        let hub = HubState::new(
            &snapshot.profile.name,
            needs_starter,
            init_pinned.as_ref().map(|p| p.raw.as_str()),
            config.hud.custom_ticket_pattern.as_deref(),
        );

        let mut overlay_sync = OverlaySync::new();
        let _ = overlay_sync.sync(false);

        let mut textures = TextureBank::with_wakeup(wakeup);
        textures.set_species_slugs(pokedex.slug_map());
        textures.set_sprite_style(config.hud.sprite_style);

        let now = Instant::now();
        let mut hub_focus = HubFocusState::default();
        if needs_starter {
            hub_focus.request(now);
        }

        let mut app = Self {
            paths,
            config,
            pokedex,
            sprites,
            store,
            snapshot,
            known_revision,
            cached_ready_evos: Vec::new(),
            cached_dex_counts: (0, 0, 0),
            textures,
            tray,
            conn_cfg,
            ticket_pattern_shared,
            conn_wake,
            conn_rx,
            expiry_tx,
            active_app: None,
            connector_statuses: Vec::new(),
            task_tracker,
            last_pinned_sync_ms,
            last_pinned_file_meta,
            last_cli_mood_file_meta,
            cli_active_task: None,
            booted_at: now,
            last_db_poll: now,
            last_cli_toast_id,
            celebrating_until: None,
            last_activity_at: now,
            cli_thinking_until: None,
            prev_mood: CompanionMood::Idle,
            last_working_speech_at: None,
            catch_anim_settled_at: None,
            pet_visible: true,
            pet_outer_rect: Rect::from_min_size(init_pos, init_sz),
            last_applied_pet_size: Some(init_sz),
            pending_pet_geom: None,
            initial_pos_clamped: false,
            last_observed_pos: Some(init_pos),
            expected_roam_pos: None,
            pos_dirty_from_drag: false,
            last_pos_changed_at: now,
            last_saved_pos: Some(init_pos),
            roam_dir: 1.0,
            roam_last_tick: now,
            hover_active_until: None,
            hover_card: HoverCardState::default(),
            speech_last_rect: None,
            context_menu: ContextMenuState::default(),
            toast: None,
            hearts: Vec::new(),
            catch_anim: None,
            ceremony: None,
            hub_open: needs_starter,
            hub_focus,
            hub,
            startup_enabled: startup::is_startup_enabled(),
            overlay_sync,
            last_overlay_sig: (true, false, false, false, false, needs_starter),
            overlay_sync_countdown: 2,
            instance_guard,
        };
        app.refresh_cached_snapshot_metrics();
        app.sync_sprite_generations();
        app
    }

    fn refresh_cached_snapshot_metrics(&mut self) {
        let (ready_evos, dex_counts) = compute_snapshot_metrics(&self.snapshot, &self.pokedex);
        self.cached_ready_evos = ready_evos;
        self.cached_dex_counts = dex_counts;
        self.hub.sync_dex_counts(
            self.snapshot.profile.revision,
            self.snapshot.pokedex.len(),
            self.cached_dex_counts,
        );
    }

    fn snapshot_species_ids(&self) -> Vec<u16> {
        let mut ids = Vec::with_capacity(self.snapshot.box_pokemon.len() + 2);
        if let Some(ref p) = self.snapshot.active_partner {
            ids.push(p.species_id);
        }
        for m in &self.snapshot.box_pokemon {
            ids.push(m.species_id);
        }
        if let Some(ref w) = self.snapshot.wild_encounter {
            ids.push(w.species_id);
        }
        ids
    }

    fn sync_sprite_generations(&mut self) {
        let keep_ids = self.snapshot_species_ids();
        let _ = self
            .sprites
            .sync_generations(&self.config.gameplay.enabled_generations, &keep_ids);
    }

    fn clear_expired_deadlines(&mut self, now: Instant) {
        clear_expired_deadlines(
            now,
            &mut self.hover_active_until,
            &mut self.celebrating_until,
            &mut self.cli_thinking_until,
            &mut self.catch_anim_settled_at,
        );
    }

    fn current_mood(&self, now: Instant) -> CompanionMood {
        compute_mood(
            now,
            self.task_tracker.has_running_session(now),
            self.celebrating_until,
            self.cli_thinking_until,
            self.last_activity_at,
        )
    }

    fn partner_types(&self) -> &[PokemonType] {
        self.snapshot
            .active_partner
            .as_ref()
            .and_then(|p| self.pokedex.get(p.species_id))
            .map(|s| s.types.as_slice())
            .unwrap_or(&[])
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
        let line = random_speech(event, self.partner_types());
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
        let (line, tone) = random_task_speech(event, self.partner_types());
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

    /// Handles a standalone ephemeral `TaskUpdate` (`Starting`, `Doing`, `HitSnag`, `Waiting`) from logs.
    fn handle_task_activity(&mut self, upd: TaskUpdate) {
        let now = Instant::now();
        self.last_activity_at = now;
        let (ctx, should_speak) = self.task_tracker.observe(&upd, now);
        if !upd.phase.is_running() && !self.task_tracker.has_running_session(now) {
            self.cli_thinking_until = None;
        }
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
            TaskPhase::Waiting | TaskPhase::Finished | TaskPhase::Committed => {}
        }
    }

    /// Syncs `pinned_task.json` from disk so CLI `poke task` updates reflect live in the GUI,
    /// skipping file reads & JSON parsing whenever `(mtime, len)` metadata is unchanged.
    fn sync_pinned_task_from_disk(&mut self) {
        let path = pet::pinned_task_path(&self.paths);
        if !file_poll_meta_changed(&path, &mut self.last_pinned_file_meta) {
            return;
        }
        let loaded = if self.last_pinned_file_meta.is_some() {
            pet::load_pinned_task(&self.paths)
        } else {
            None
        };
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
            && settled_at.elapsed() < CATCH_ANIM_SETTLE_DURATION
            && rem > -THROW_RESULT_GRACE_SECS
        {
            return;
        }
        self.catch_anim_settled_at = None;
        let _ = self.expiry_tx.try_send(wild.encounter_id);
    }

    fn set_pet_visibility(&mut self, ctx: &egui::Context, visible: bool) {
        self.pet_visible = visible;
        if !visible {
            self.hover_active_until = None;
            self.hover_card.reset_applied_rect();
            self.speech_last_rect = None;
            self.context_menu.open = false;
        }
        #[cfg(target_os = "windows")]
        {
            // Keep the root window WS_VISIBLE so Windows continues delivering WM_PAINT
            // (driving tray actions, single-instance shutdown, and background connector polling).
            // While hidden, render_floating_pet draws an empty transparent frame and click-through
            // prevents intercepting desktop clicks.
            ctx.send_viewport_cmd(egui::ViewportCommand::MousePassthrough(!visible));
        }
        #[cfg(not(target_os = "windows"))]
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(visible));
        }
    }

    fn request_open_hub(&mut self, tab: Option<HubTab>) {
        if let Some(t) = tab {
            self.hub.active_tab = t;
        }
        self.hub_open = true;
        self.hub_focus.request(Instant::now());
    }

    fn reload_snapshot(&mut self) {
        if let Ok(fresh) = self.store.load_snapshot() {
            self.known_revision = fresh.profile.revision;
            self.snapshot = fresh;
            self.refresh_cached_snapshot_metrics();
            let ids = self.snapshot_species_ids();
            self.sprites.ensure_species_loaded(ids);
        }
    }

    fn poll_background_events(&mut self, ctx: &egui::Context) {
        // 0. Authenticated single-instance control channel commands (ShowPet / Focus / Shutdown)
        for cmd in self.instance_guard.drain_commands() {
            match cmd {
                GuiControlCommand::ShowPet => {
                    self.last_activity_at = Instant::now();
                    self.set_pet_visibility(ctx, true);
                }
                GuiControlCommand::Focus => {
                    self.last_activity_at = Instant::now();
                    self.set_pet_visibility(ctx, true);
                    self.request_open_hub(None);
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
                    self.request_open_hub(None);
                }
                TrayAction::TogglePet => {
                    self.set_pet_visibility(ctx, !self.pet_visible);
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
        let batch = self.conn_rx.try_recv().ok();
        if let Some(mut batch) = batch {
            if let Some(err) = batch.error {
                self.hub.status_banner = Some(err);
            }
            if let Some((meta, fresh)) = batch.config.take()
                && meta == read_file_poll_meta(&self.paths.config_file)
            {
                if self.config.hud.custom_ticket_pattern != fresh.hud.custom_ticket_pattern {
                    self.hub.custom_ticket_buf =
                        fresh.hud.custom_ticket_pattern.clone().unwrap_or_default();
                }
                self.config = fresh;
                self.sync_settings();
            }
            if let Some(snapshot) = batch.snapshot.take()
                && snapshot.profile.revision > self.known_revision
            {
                if self.snapshot.profile.name != snapshot.profile.name {
                    self.hub.trainer_name_buf = snapshot.profile.name.clone();
                }
                self.known_revision = snapshot.profile.revision;
                self.snapshot = snapshot;
                self.refresh_cached_snapshot_metrics();
                self.sprites
                    .ensure_species_loaded(self.snapshot_species_ids());
                self.last_activity_at = Instant::now();
                if self.snapshot.active_partner.is_none() {
                    self.request_open_hub(Some(HubTab::Starter));
                }
            }
            if let Some(name) = batch.fled {
                self.emit_speech(SpeechEvent::WildFled { name: &name });
            }
            ctx.request_repaint();
            for (update, result) in batch.updates {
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
                    ConnectorUpdate::SeedTaskActivity(upd, age) => {
                        let now = Instant::now();
                        let observed_at = now.checked_sub(age).unwrap_or(now);
                        self.task_tracker.observe_seeded(&upd, observed_at);
                        if upd.phase.is_running()
                            && age <= crate::signals::task_context::RUNNING_SESSION_TTL
                        {
                            self.last_activity_at = self.last_activity_at.max(observed_at);
                        }
                    }
                    ConnectorUpdate::Signal(sig) => {
                        let now = Instant::now();
                        self.last_activity_at = now;
                        let (task_ctx, doing_should_speak) = match sig.task_update.as_ref() {
                            Some(upd) => {
                                let (c, speak) = self.task_tracker.observe(upd, now);
                                if !upd.phase.is_running()
                                    && !self.task_tracker.has_running_session(now)
                                {
                                    self.cli_thinking_until = None;
                                }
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
                        match result {
                            Ok(res) if res.exp_gained > 0 => {
                                let ptypes = res
                                    .partner_species_id
                                    .and_then(|id| self.pokedex.get(id))
                                    .map(|s| s.types.as_slice())
                                    .unwrap_or_else(|| self.partner_types());
                                let (toast, mood, tone) = pet::speech_from_award_with_task(
                                    &res,
                                    Some(sig.kind),
                                    task_ctx.as_ref(),
                                    ptypes,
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
        }

        // 3. Wrapped CLI mood signal (250ms visible / 500ms hidden)
        let db_poll_interval = if self.pet_visible || self.hub_open {
            DB_POLL_VISIBLE_INTERVAL
        } else {
            DB_POLL_HIDDEN_INTERVAL
        };
        if self.last_db_poll.elapsed() >= db_poll_interval {
            self.last_db_poll = Instant::now();
            self.sync_pinned_task_from_disk();
            let cli_mood_path = pet::cli_mood_path(&self.paths);
            if file_poll_meta_changed(&cli_mood_path, &mut self.last_cli_mood_file_meta)
                && self.last_cli_mood_file_meta.is_some()
                && let Some(sig) = pet::read_cli_mood(&self.paths)
            {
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

    fn sync_settings(&mut self) {
        self.pokedex
            .set_enabled_generations(&self.config.gameplay.enabled_generations);
        self.sync_sprite_generations();
        self.refresh_cached_snapshot_metrics();
        self.textures.set_sprite_style(self.config.hud.sprite_style);
        self.last_applied_pet_size = None;
        if !self.config.hud.pet_speech {
            self.toast = None;
        }
        let pattern = self.config.hud.custom_ticket_pattern.clone();
        self.task_tracker.set_custom_ticket_pattern(pattern.clone());
        if let Ok(mut g) = self.ticket_pattern_shared.write() {
            *g = pattern;
        }
        if let Ok(mut g) = self.conn_cfg.write() {
            *g = self.config.connections.clone();
        }
        self.conn_wake.request_refresh();
    }

    fn save_setting(&mut self, change: impl FnOnce(&mut AppConfig)) -> bool {
        match self.config.update(&self.paths, change) {
            Ok(()) => {
                self.sync_settings();
                true
            }
            Err(err) => {
                self.hub.status_banner = Some(format!("Settings not saved: {err:#}"));
                false
            }
        }
    }

    fn apply_action(&mut self, ctx: &egui::Context, action: GuiAction) {
        self.last_activity_at = Instant::now();
        match action {
            GuiAction::OpenHub(tab) => {
                self.request_open_hub(Some(tab));
            }
            GuiAction::OpenResetModal => {
                self.hub.reset_full_factory = false;
                self.hub.reset_modal_open = true;
                self.request_open_hub(Some(HubTab::Settings));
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
                self.set_pet_visibility(ctx, false);
            }
            GuiAction::Quit => {
                self.conn_wake.stop();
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
                        self.catch_anim_settled_at = None;
                        self.catch_anim = Some(GuiCatchAnim {
                            outcome,
                            species_name: name,
                            started_at: Instant::now(),
                            revealed: false,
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
                match GameEngine::dismiss_wild_encounter_for(&mut self.store, expected_id) {
                    Ok(dismissed) => {
                        self.reload_snapshot();
                        if dismissed {
                            self.set_toast("Got away safely!");
                        } else {
                            self.set_toast("Wild Pokemon is no longer nearby.");
                        }
                    }
                    Err(e) => {
                        self.reload_snapshot();
                        let msg = e.to_string();
                        self.hub.status_banner = Some(msg.clone());
                        self.set_toast(msg);
                    }
                }
            }
            GuiAction::SwitchPartner(id) => match GameEngine::switch_partner(&mut self.store, id) {
                Ok(()) => {
                    self.reload_snapshot();
                    self.set_toast("Switched active partner!");
                }
                Err(e) => {
                    self.reload_snapshot();
                    let msg = e.to_string();
                    self.hub.status_banner = Some(msg.clone());
                    self.set_toast(msg);
                }
            },
            GuiAction::SetNickname(id, nick) => {
                match GameEngine::set_nickname(&mut self.store, id, nick.as_deref()) {
                    Ok(()) => {
                        self.reload_snapshot();
                        self.hub.status_banner = Some("Saved nickname!".to_string());
                    }
                    Err(e) => {
                        self.reload_snapshot();
                        let msg = e.to_string();
                        self.hub.status_banner = Some(msg.clone());
                        self.set_toast(msg);
                    }
                }
            }
            GuiAction::ToggleEverstone(id) => {
                match GameEngine::toggle_everstone(&mut self.store, id) {
                    Ok(held) => {
                        self.reload_snapshot();
                        self.hub.status_banner = Some(if held {
                            "Everstone equipped (hides Evolve indicator).".to_string()
                        } else {
                            "Everstone removed.".to_string()
                        });
                    }
                    Err(e) => {
                        self.reload_snapshot();
                        let msg = e.to_string();
                        self.hub.status_banner = Some(msg.clone());
                        self.set_toast(msg);
                    }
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
                    self.config.gameplay.starter_shiny_odds_denom,
                ) {
                    Ok(mon) => {
                        self.reload_snapshot();
                        self.sprites.ensure_species_loaded([mon.species_id]);
                        let display_name = {
                            let sp_name = self
                                .pokedex
                                .get(mon.species_id)
                                .map(|s| s.name.as_str())
                                .unwrap_or("Pokemon");
                            mon.display_name(sp_name).to_string()
                        };
                        play_sfx(&self.config.audio, SfxKind::Catch);
                        if mon.is_shiny {
                            self.celebrating_until = Some(Instant::now() + Duration::from_secs(8));
                            self.set_toast_with_tone(
                                format!("★ SHINY STARTER! Welcome, {display_name} ★!"),
                                SpeechTone::Milestone,
                            );
                            self.hub.status_banner = Some(format!(
                                "★ WHOA! Your starter {display_name} is SHINY! Look for them sparkling on your desktop."
                            ));
                        } else {
                            self.celebrating_until = Some(Instant::now() + Duration::from_secs(5));
                            self.set_toast(format!("Welcome, {display_name}!"));
                            self.hub.status_banner = Some(format!(
                                "Partner chosen: {display_name}! Look for them floating on your desktop."
                            ));
                        }
                        if !self.pet_visible {
                            self.set_pet_visibility(ctx, true);
                        }
                    }
                    Err(err) => {
                        self.reload_snapshot();
                        self.hub.status_banner = Some(err.to_string());
                    }
                }
            }
            GuiAction::BuyItem { key, qty } => {
                match GameEngine::buy_item_detailed(&mut self.store, &key, qty) {
                    Ok((rem, bonus_premier)) => {
                        self.reload_snapshot();
                        let bonus_txt = if bonus_premier > 0 {
                            format!(" + {bonus_premier}x free Premier Ball!")
                        } else {
                            String::new()
                        };
                        let msg = format!(
                            "Purchased {qty}x {}{bonus_txt} ({} left)",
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
                let preset = PetSizePreset::from_key(&sz);
                if !self.save_setting(|cfg| cfg.hud.pet_size = preset.key().to_string()) {
                    return;
                }
                self.last_applied_pet_size = None;
                ctx.request_repaint();
                self.hub.status_banner = Some(format!(
                    "Floating pet size set to {}.",
                    preset.menu_label()
                ));
            }
            GuiAction::SetSpriteStyle(style) => {
                if self.config.hud.sprite_style != style {
                    if !self.save_setting(|cfg| cfg.hud.sprite_style = style) {
                        return;
                    }
                    ctx.request_repaint();
                    self.hub.status_banner =
                        Some(format!("Animated sprite style set to {}.", style.label()));
                }
            }
            GuiAction::ClearGifCache => {
                let removed = match self.textures.clear_animated_cache(&self.paths) {
                    Ok(count) => count,
                    Err(err) => {
                        self.hub.status_banner = Some(format!("Cache cleanup incomplete. {err:#}"));
                        return;
                    }
                };
                ctx.request_repaint();
                self.hub.status_banner = Some(if removed > 0 {
                    format!(
                        "Cleared {removed} cached animated GIF{}.",
                        if removed == 1 { "" } else { "s" }
                    )
                } else {
                    "Animated GIF cache is already empty.".to_string()
                });
            }
            GuiAction::SetPacing(pacing) => {
                if !self.save_setting(|cfg| cfg.gameplay.pacing = pacing) {
                    return;
                }
                self.hub.status_banner = Some(format!("EXP pacing set to {}.", pacing.label()));
            }
            GuiAction::ToggleAudio => {
                if !self.save_setting(|cfg| cfg.audio.enabled = !cfg.audio.enabled) {
                    return;
                }
                if self.config.audio.enabled {
                    play_sfx(&self.config.audio, SfxKind::LevelUp);
                }
            }
            GuiAction::SetAudioVolume(volume) => {
                self.save_setting(|cfg| cfg.audio.volume = volume.clamp(0.0, 1.0));
            }
            GuiAction::TestChime => {
                let mut tmp = self.config.audio.clone();
                tmp.enabled = true;
                play_sfx(&tmp, SfxKind::LevelUp);
            }
            GuiAction::ToggleGentleRoam => {
                self.save_setting(|cfg| cfg.hud.gentle_roam = !cfg.hud.gentle_roam);
            }
            GuiAction::TogglePetSpeech => {
                if !self.save_setting(|cfg| cfg.hud.pet_speech = !cfg.hud.pet_speech) {
                    return;
                }
                if !self.config.hud.pet_speech {
                    self.toast = None;
                }
            }
            GuiAction::ToggleTaskAwareSpeech => {
                if !self.save_setting(|cfg| cfg.hud.task_aware_speech = !cfg.hud.task_aware_speech)
                {
                    return;
                }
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
                    if let Err(err) = pet::save_pinned_task(&self.paths, &pin) {
                        self.hub.status_banner = Some(format!("Could not pin task: {err}"));
                        return;
                    }
                    self.last_pinned_file_meta =
                        read_file_poll_meta(&pet::pinned_task_path(&self.paths));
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
                if let Err(err) = pet::clear_pinned_task(&self.paths) {
                    self.hub.status_banner = Some(format!("Could not clear pinned task: {err}"));
                    return;
                }
                self.last_pinned_file_meta =
                    read_file_poll_meta(&pet::pinned_task_path(&self.paths));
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
                    if !self.save_setting(|cfg| cfg.hud.custom_ticket_pattern = pattern.clone()) {
                        return;
                    }
                    self.hub.status_banner = Some(match pattern {
                        Some(p) => format!("Saved custom ticket pattern: {p}"),
                        None => "Cleared custom ticket pattern (using built-in formats)."
                            .to_string(),
                    });
                }
            }
            GuiAction::SetTrainerName(name) => {
                if let Err(err) = self.config.commit_with_store(
                    &self.paths,
                    &mut self.store,
                    |cfg| cfg.trainer_name = name.clone(),
                    |tx| crate::db::set_meta(tx, "trainer_name", &name),
                ) {
                    self.hub.status_banner = Some(format!("Trainer name not saved: {err:#}"));
                    return;
                }
                self.sync_settings();
                self.reload_snapshot();
                self.hub.status_banner = Some("Updated trainer name!".to_string());
            }
            GuiAction::ToggleConnector { id, enabled } => {
                if !self.save_setting(|cfg| match id.as_str() {
                    "antigravity" => cfg.connections.antigravity = enabled,
                    "codex" => cfg.connections.codex = enabled,
                    "chatgpt_desktop" => cfg.connections.chatgpt_desktop = enabled,
                    "claude_code" => cfg.connections.claude_code = enabled,
                    "claude_desktop" => cfg.connections.claude_desktop = enabled,
                    "gemini" => cfg.connections.gemini = enabled,
                    _ => {}
                }) {
                    return;
                }
                // Update cached toggle flag immediately for snappy UI, then reconcile off UI thread.
                for st in &mut self.connector_statuses {
                    if st.id == id {
                        st.enabled = enabled;
                    }
                }
                self.hub.status_banner = Some(format!(
                    "{} {}",
                    crate::signals::connectors::app_display_name(&id),
                    if enabled { "connected." } else { "paused." }
                ));
            }
            GuiAction::TogglePresenceFallback(enabled) => {
                self.save_setting(|cfg| cfg.connections.desktop_presence_fallback = enabled);
            }
            GuiAction::ToggleAutoLaunchOnAiSession(enabled) => {
                if !self.save_setting(|cfg| cfg.connections.auto_launch_on_ai_session = enabled) {
                    return;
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
                Ok(report) => {
                    self.conn_wake.request_refresh();
                    self.hub.status_banner = Some(report.to_string());
                }
                Err(e) => {
                    self.hub.status_banner = Some(format!("Integration install failed: {e}"));
                }
            },
            GuiAction::UninstallHook(prov) => match uninstall_integrations(Some(&prov)) {
                Ok(report) => {
                    self.conn_wake.request_refresh();
                    self.hub.status_banner = Some(report.to_string());
                }
                Err(e) => {
                    self.hub.status_banner = Some(format!("Integration uninstall failed: {e}"));
                }
            },
            GuiAction::RefreshConnectors => {
                self.conn_wake.request_refresh();
                self.hub.status_banner = Some("Refreshing connector status in background...".to_string());
            }
            GuiAction::EnablePack(gen_num) | GuiAction::DisablePack(gen_num) => {
                let enabled = matches!(action, GuiAction::EnablePack(_));
                if let Err(err) = self.config.set_generation(&self.paths, gen_num, enabled) {
                    self.hub.status_banner = Some(format!("Settings not saved: {err:#}"));
                    return;
                }
                self.sync_settings();
                if enabled {
                    self.hub.status_banner =
                        Some(format!("Enabled Generation {gen_num} (offline)!"));
                } else {
                    if let Some(info) = gen_info(gen_num) {
                        self.textures
                            .invalidate_species_range(info.start_id, info.end_id);
                    }
                    self.hub.status_banner = Some(format!("Disabled Generation {gen_num}."));
                }
            }
            GuiAction::EnableAllPacks => {
                if !self
                    .save_setting(|cfg| cfg.gameplay.enabled_generations = ALL_GENERATIONS.to_vec())
                {
                    return;
                }
                self.hub.status_banner =
                    Some("Enabled all 9 generations (#0001–#1025) offline!".to_string());
            }
            GuiAction::ResetSave { full_factory } => {
                if full_factory {
                    // Stop animated GIF workers before deleting disk cache files to eliminate write races.
                    self.textures.reset_animated_pool_and_cache();
                }
                match GameEngine::reset_save(
                    &mut self.store,
                    &self.paths,
                    &mut self.config,
                    full_factory,
                ) {
                    Ok(()) => {
                        if let Ok(mut g) = self.conn_cfg.write() {
                            *g = self.config.connections.clone();
                        }
                        self.conn_wake.request_refresh();
                        if full_factory {
                            self.textures.set_sprite_style(self.config.hud.sprite_style);
                            self.textures.on_pack_reset();
                            self.pokedex
                                .set_enabled_generations(&self.config.gameplay.enabled_generations);
                            self.last_applied_pet_size = None;
                            self.pending_pet_geom = None;
                            ctx.request_repaint();
                            self.hub.custom_ticket_buf.clear();
                            self.hub.pinned_task_buf.clear();
                            self.last_pinned_sync_ms = None;
                            self.last_pinned_file_meta =
                                read_file_poll_meta(&pet::pinned_task_path(&self.paths));
                            self.cli_active_task = None;
                            self.task_tracker.set_pinned_task(None);
                            self.task_tracker.set_custom_ticket_pattern(
                                self.config.hud.custom_ticket_pattern.clone(),
                            );
                            if let Ok(mut g) = self.ticket_pattern_shared.write() {
                                *g = self.config.hud.custom_ticket_pattern.clone();
                            }
                        }
                        self.reload_snapshot();
                        self.sync_sprite_generations();
                        self.ceremony = None;
                        self.catch_anim = None;
                        self.hover_active_until = None;
                        self.hover_card.clear();
                        self.speech_last_rect = None;
                        self.context_menu.open = false;
                        self.hub.trainer_name_buf = self.config.trainer_name.clone();
                        self.hub.box_selected_id = None;
                        self.hub.box_nickname_loaded_for = None;
                        self.request_open_hub(Some(HubTab::Starter));
                        self.hub.status_banner = Some(
                            "Save reset complete! Choose your brand new first-stage starter below."
                                .to_string(),
                        );
                    }
                    Err(e) => {
                        self.reload_snapshot();
                        let msg = e.to_string();
                        self.hub.status_banner = Some(msg.clone());
                        self.set_toast(msg);
                    }
                }
            }
        }
    }
}

impl Drop for PokeGuiApp {
    fn drop(&mut self) {
        self.conn_wake.stop();
        self.textures.shutdown_fast();
    }
}

impl eframe::App for PokeGuiApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let ctx = &ctx;
        self.clear_expired_deadlines(Instant::now());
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

        // Track floating pet outer rect, clamp on first live frame, distinguish Gentle Roam from
        // user dragging, & persist user-dragged position after settling.
        let mut is_dragging_pet = false;
        let mut pos_save_at = None;
        if let Some(outer) = ctx.input(|i| i.viewport().outer_rect) {
            self.pet_outer_rect = outer;
            if let Some((exp_pos, exp_sz, issued_at)) = self.pending_pet_geom
                && (issued_at.elapsed() >= Duration::from_millis(250)
                    || ((outer.min - exp_pos).length_sq() <= 6.25
                        && (outer.size() - exp_sz).length_sq() <= 6.25))
            {
                self.pending_pet_geom = None;
            }
            if !self.initial_pos_clamped {
                self.initial_pos_clamped = true;
                let fallback_mon = ctx
                    .input(|i| i.viewport().monitor_size)
                    .unwrap_or(Vec2::new(1440.0, 900.0));
                let screen = screen_bounds_for_point(
                    outer.center(),
                    ctx.pixels_per_point(),
                    fallback_mon,
                );
                let clamped = clamp_pet_pos_to_screen(outer.min, outer.size(), screen);
                if (clamped - outer.min).length_sq() > 2.0 {
                    self.expected_roam_pos = Some(clamped);
                    self.last_observed_pos = Some(clamped);
                    self.pet_outer_rect = Rect::from_min_size(clamped, outer.size());
                    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(clamped));
                }
            }
            let cur_pos = self.pet_outer_rect.min;
            match classify_pet_position_change(
                cur_pos,
                self.last_observed_pos,
                self.expected_roam_pos,
            ) {
                PetMoveKind::ProgrammaticRoam => {
                    self.last_observed_pos = Some(cur_pos);
                    if !self.config.hud.gentle_roam {
                        self.expected_roam_pos = None;
                    }
                }
                PetMoveKind::UserDrag => {
                    self.expected_roam_pos = None;
                    self.pending_pet_geom = None;
                    self.last_observed_pos = Some(cur_pos);
                    self.last_pos_changed_at = Instant::now();
                    self.pos_dirty_from_drag = true;
                    is_dragging_pet = true;
                }
                PetMoveKind::Unchanged => {
                    if self.pos_dirty_from_drag {
                        if self.last_pos_changed_at.elapsed() < Duration::from_millis(220) {
                            is_dragging_pet = true;
                        } else if self.last_pos_changed_at.elapsed() >= Duration::from_millis(450) {
                            self.pos_dirty_from_drag = false;
                            if self.last_saved_pos.is_none_or(|p| {
                                (p.x - cur_pos.x).abs() > 2.0 || (p.y - cur_pos.y).abs() > 2.0
                            }) {
                                self.last_saved_pos = Some(cur_pos);
                                let _ = pet::save_pet_pos(
                                    &self.paths,
                                    PetPos {
                                        x: cur_pos.x,
                                        y: cur_pos.y,
                                    },
                                );
                            }
                        } else if self.last_saved_pos.is_none_or(|p| {
                            (p.x - cur_pos.x).abs() > 2.0 || (p.y - cur_pos.y).abs() > 2.0
                        }) {
                            pos_save_at = Some(self.last_pos_changed_at + Duration::from_millis(450));
                        }
                    }
                }
            }
        }
        if is_dragging_pet {
            self.hover_active_until = None;
            self.context_menu.open = false;
        }

        // Optional Gentle Roam stays smoothly inside whichever monitor the pet is currently on
        let hover_shown = self.hover_active_until.is_some_and(|u| Instant::now() < u);
        let gentle_roam_active = self.config.hud.gentle_roam
            && self.pet_visible
            && !is_dragging_pet
            && !hover_shown
            && !self.context_menu.open
            && self.ceremony.is_none()
            && self.snapshot.active_partner.is_some();
        if gentle_roam_active && self.roam_last_tick.elapsed() >= Duration::from_millis(40) {
            self.roam_last_tick = Instant::now();
            let fallback_mon = ctx
                .input(|i| i.viewport().monitor_size)
                .unwrap_or(Vec2::new(1440.0, 900.0));
            let screen = screen_bounds_for_point(
                self.pet_outer_rect.center(),
                ctx.pixels_per_point(),
                fallback_mon,
            );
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
            let next_pos = Pos2::new(nx, self.pet_outer_rect.min.y);
            self.expected_roam_pos = Some(next_pos);
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(next_pos));
        }

        // Prune expired speech bubble, hearts, reveal & prune catch anim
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
        let reveal_info = self.catch_anim.as_mut().and_then(|anim| {
            if anim.should_reveal() {
                anim.revealed = true;
                Some((
                    anim.outcome.caught,
                    anim.outcome.fled,
                    anim.species_name.clone(),
                ))
            } else {
                None
            }
        });
        if let Some((caught, fled, name)) = reveal_info {
            if caught {
                play_sfx(&self.config.audio, SfxKind::Catch);
                self.celebrating_until = Some(Instant::now() + Duration::from_secs(5));
                self.emit_speech(SpeechEvent::WildCaught { name: &name });
            } else if fled {
                self.emit_speech(SpeechEvent::WildFled { name: &name });
            } else {
                self.emit_speech(SpeechEvent::BrokeFree { name: &name });
            }
        }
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
        let mood = self.current_mood(now_frame);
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
                            let prov = self
                                .task_tracker
                                .active_display(now_frame)
                                .map(|d| d.provider)
                                .or_else(|| self.active_app.map(str::to_string))
                                .unwrap_or_else(|| "ai".to_string());
                            let ctx = self.task_tracker.context_for_provider(
                                &prov,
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
                    other_running_count: 0,
                })
        });

        let rctx = PetRenderCtx {
            snapshot: &self.snapshot,
            pokedex: &self.pokedex,
            sprites: &self.sprites,
            config: &self.config,
            paths: &self.paths,
            ready_evos: &self.cached_ready_evos,
            caught_species_count: self.cached_dex_counts.0,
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
        let pet_frame = render_floating_pet(ui, &rctx, &mut self.textures);
        let pet_hovered = pet_frame.hovered;
        let pin_hover = pet_frame.pin_hover;
        let mut pending_actions = pet_frame.actions;

        if self.pet_visible
            && !is_dragging_pet
            && self
                .last_applied_pet_size
                .is_none_or(|prev| (prev - pet_frame.desired_window_size).length_sq() > 1.5)
        {
            let target_sz = pet_frame.desired_window_size;
            let base_rect = self
                .pending_pet_geom
                .map(|(p, s, _)| Rect::from_min_size(p, s))
                .unwrap_or(self.pet_outer_rect);
            let fallback_mon = ctx
                .input(|i| i.viewport().monitor_size)
                .unwrap_or(Vec2::new(1440.0, 900.0));
            let screen = screen_bounds_for_point(
                base_rect.center(),
                ctx.pixels_per_point(),
                fallback_mon,
            );
            let anchored_pos = anchor_pet_resize_bottom_center(base_rect, target_sz, screen);
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(target_sz));
            if (anchored_pos - base_rect.min).length_sq() > 0.5 {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(anchored_pos));
            }
            self.expected_roam_pos = Some(anchored_pos);
            self.pending_pet_geom = Some((anchored_pos, target_sz, Instant::now()));
            self.last_applied_pet_size = Some(target_sz);
            self.pet_outer_rect = Rect::from_min_size(anchored_pos, target_sz);
            ctx.request_repaint();
        }

        let has_evolve_pill = !self.cached_ready_evos.is_empty();
        let popup_anchor_rect = pet_visual_anchor_rect(
            self.pet_outer_rect,
            pet_frame.popup_anchor_height,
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
            let (card_hovered, card_actions) = render_hover_card(
                ctx,
                &rctx,
                &mut self.textures,
                popup_anchor_rect,
                &mut self.hover_card,
            );
            if card_hovered {
                self.hover_active_until = Some(Instant::now() + Duration::from_millis(340));
            }
            pending_actions.extend(card_actions);
        } else {
            self.hover_card.reset_applied_rect();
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
            render_speech_bubble(ctx, &rctx, popup_anchor_rect, &mut self.speech_last_rect);
        } else {
            self.speech_last_rect = None;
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
                    let result = GameEngine::complete_evolution(
                        &mut self.store,
                        &self.pokedex,
                        &ceremony.pending,
                    );
                    match apply_ceremony_commit_result(&mut self.ceremony, result) {
                        Ok(new_name) => {
                            self.reload_snapshot();
                            play_sfx(&self.config.audio, SfxKind::Evolution);
                            self.celebrating_until =
                                Some(Instant::now() + Duration::from_secs(6));
                            self.emit_speech(SpeechEvent::Evolved {
                                new_name: &new_name,
                            });
                        }
                        Err(msg) => {
                            self.reload_snapshot();
                            self.set_toast(msg);
                            ctx.request_repaint();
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
        let hub_rendered_this_frame = self.hub_open;
        self.hub_focus.sync_with_open(self.hub_open, now_frame);
        let focus_hub_now = self.hub_focus.pending;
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
                self.startup_enabled,
                focus_hub_now,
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
        // only on viewport visibility transitions or explicit Hub focus requests (P11).
        let now = Instant::now();
        let overlay_bring_hub = hub_rendered_this_frame && self.hub_open && self.hub_focus.pending;
        let overlay_sig: OverlayVisibilitySig = (
            self.pet_visible,
            show_hover,
            show_speech,
            self.context_menu.open,
            self.ceremony.is_some(),
            self.hub_open,
        );
        let overlay_focused = if should_sync_overlay(
            &mut self.last_overlay_sig,
            &mut self.overlay_sync_countdown,
            overlay_sig,
            overlay_bring_hub,
        ) {
            self.overlay_sync.sync(overlay_bring_hub)
        } else {
            !overlay_bring_hub
        };
        let needs_hub_focus_retry = self.hub_focus.complete_frame(
            self.hub_open,
            hub_rendered_this_frame,
            overlay_focused,
            now,
        );

        // Event-driven repaint scheduling based on next actual GIF frame, motion, hover, toast,
        // countdown, mood transition, and cross-process DB sync deadlines.
        self.clear_expired_deadlines(now);
        let schedule_mood = self.current_mood(now);
        let db_poll_interval = if self.pet_visible || self.hub_open {
            DB_POLL_VISIBLE_INTERVAL
        } else {
            DB_POLL_HIDDEN_INTERVAL
        };
        let has_ready_evolutions = !self.cached_ready_evos.is_empty();
        let partner_is_shiny = self
            .snapshot
            .active_partner
            .as_ref()
            .is_some_and(|p| p.is_shiny);
        let napping_at = compute_napping_at(schedule_mood, self.last_activity_at);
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
            has_pack_job: false,
            has_pending_gif_uploads: self.textures.has_pending_uploads(),
            next_gif_frame_ms: self.textures.frame_next_anim_delay_ms(),
            mood: schedule_mood,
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
            running_session_expires_at: self.task_tracker.next_running_expiry(now),
            napping_at,
            wild_next_second_ms,
            catch_settled_until: self
                .catch_anim_settled_at
                .map(|t| t + CATCH_ANIM_SETTLE_DURATION),
            pos_save_at,
            next_db_poll_at: self.last_db_poll + db_poll_interval,
            elapsed_ms,
        };
        let mut repaint_delay = compute_next_repaint_delay(&schedule);
        if needs_hub_focus_retry {
            repaint_delay = repaint_delay.min(Duration::from_millis(16));
        }
        ctx.request_repaint_after(repaint_delay);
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
    let pokedex = Pokedex::load(&config.gameplay.enabled_generations)?;
    let mut sprites = SpriteBank::load(&config.gameplay.enabled_generations)?;
    let store = Store::open(&paths.db_file, &config.trainer_name)?;
    let snapshot = store.load_snapshot()?;
    if let Some(ref partner) = snapshot.active_partner {
        sprites.ensure_species_loaded([partner.species_id]);
    }

    let init_sz = initial_pet_window_size(
        &config.hud.pet_size,
        snapshot
            .active_partner
            .as_ref()
            .map(|p| sprites.get(p.species_id, p.is_shiny)),
    );
    let raw_init_pos = pet::load_pet_pos(&paths)
        .map(|p| Pos2::new(p.x, p.y))
        .unwrap_or(Pos2::new(1080.0, 620.0));
    let init_screen = screen_bounds_for_point(
        raw_init_pos + init_sz * 0.5,
        1.0,
        Vec2::new(1440.0, 900.0),
    );
    let init_pos = clamp_pet_pos_to_screen(raw_init_pos, init_sz, init_screen);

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
        .with_active(false)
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
                init_pos,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn idle_schedule(now: Instant, pet_visible: bool) -> RepaintScheduleInput {
        let db_interval = if pet_visible {
            DB_POLL_VISIBLE_INTERVAL
        } else {
            DB_POLL_HIDDEN_INTERVAL
        };
        RepaintScheduleInput {
            now,
            pet_visible,
            hub_open: false,
            is_dragging: false,
            gentle_roam_active: false,
            has_ceremony: false,
            has_catch_anim: false,
            has_hearts: false,
            has_pack_job: false,
            has_pending_gif_uploads: false,
            next_gif_frame_ms: None,
            mood: CompanionMood::Idle,
            partner_is_shiny: false,
            has_ready_evolutions: false,
            hover_active_until: None,
            toast_expires_at: None,
            celebrating_until: None,
            cli_thinking_until: None,
            running_session_expires_at: None,
            napping_at: None,
            wild_next_second_ms: None,
            catch_settled_until: None,
            pos_save_at: None,
            next_db_poll_at: now + db_interval,
            elapsed_ms: 0,
        }
    }

    #[test]
    fn compute_next_repaint_delay_ignores_past_and_equal_deadlines() {
        let origin = Instant::now();
        let now = origin + Duration::from_secs(600);
        let past = origin + Duration::from_secs(595);
        let future = now + Duration::from_millis(80);

        for (pet_visible, expected_idle) in [
            (true, DB_POLL_VISIBLE_INTERVAL),
            (false, DB_POLL_HIDDEN_INTERVAL),
        ] {
            let base = idle_schedule(now, pet_visible);
            assert_eq!(compute_next_repaint_delay(&base), expected_idle);

            // Past and exact-now values for each deadline field must NOT clamp to 16ms.
            let setters: [fn(&mut RepaintScheduleInput, Option<Instant>); 8] = [
                |s, t| s.hover_active_until = t,
                |s, t| s.toast_expires_at = t,
                |s, t| s.celebrating_until = t,
                |s, t| s.cli_thinking_until = t,
                |s, t| s.running_session_expires_at = t,
                |s, t| s.napping_at = t,
                |s, t| s.catch_settled_until = t,
                |s, t| s.pos_save_at = t,
            ];

            for set_deadline in setters {
                let mut past_in = base.clone();
                set_deadline(&mut past_in, Some(past));
                assert_eq!(compute_next_repaint_delay(&past_in), expected_idle);

                let mut eq_in = base.clone();
                set_deadline(&mut eq_in, Some(now));
                assert_eq!(compute_next_repaint_delay(&eq_in), expected_idle);

                let mut future_in = base.clone();
                set_deadline(&mut future_in, Some(future));
                assert_eq!(
                    compute_next_repaint_delay(&future_in),
                    Duration::from_millis(80)
                );
            }

            // All deadlines expired simultaneously still yields idle delay, not 16ms.
            let mut all_expired = base;
            all_expired.hover_active_until = Some(past);
            all_expired.toast_expires_at = Some(now);
            all_expired.celebrating_until = Some(past);
            all_expired.cli_thinking_until = Some(past);
            all_expired.running_session_expires_at = Some(past);
            all_expired.napping_at = Some(past);
            all_expired.catch_settled_until = Some(past);
            all_expired.pos_save_at = Some(now);
            assert_eq!(compute_next_repaint_delay(&all_expired), expected_idle);
        }
    }

    #[test]
    fn napping_threshold_matches_current_mood_at_300s_without_idle_spin() {
        assert_eq!(NAPPING_IDLE_SECS, 300);
        let last_activity = Instant::now();

        // At 120s (previous mismatch threshold), pet is still Idle and napping_at is 180s away.
        let at_120s = last_activity + Duration::from_secs(120);
        let mood_120s = compute_mood(at_120s, false, None, None, last_activity);
        assert_eq!(mood_120s, CompanionMood::Idle);
        let nap_120s = compute_napping_at(mood_120s, last_activity);
        assert_eq!(nap_120s, Some(last_activity + Duration::from_secs(300)));
        let mut sched_120s = idle_schedule(at_120s, true);
        sched_120s.mood = mood_120s;
        sched_120s.napping_at = nap_120s;
        assert_eq!(
            compute_next_repaint_delay(&sched_120s),
            DB_POLL_VISIBLE_INTERVAL
        );

        // Just before 300s, scheduler wakes precisely for the nap transition.
        let at_299_9s = last_activity + Duration::from_millis(299_900);
        let mood_299_9s = compute_mood(at_299_9s, false, None, None, last_activity);
        assert_eq!(mood_299_9s, CompanionMood::Idle);
        let mut sched_299_9s = idle_schedule(at_299_9s, true);
        sched_299_9s.mood = mood_299_9s;
        sched_299_9s.napping_at = compute_napping_at(mood_299_9s, last_activity);
        assert_eq!(
            compute_next_repaint_delay(&sched_299_9s),
            Duration::from_millis(100)
        );

        // At 300s, mood transitions to Napping, napping_at is None, and repaint returns idle delay.
        let at_300s = last_activity + Duration::from_secs(NAPPING_IDLE_SECS);
        let mood_300s = compute_mood(at_300s, false, None, None, last_activity);
        assert_eq!(mood_300s, CompanionMood::Napping);
        let nap_300s = compute_napping_at(mood_300s, last_activity);
        assert_eq!(nap_300s, None);
        let mut sched_300s_visible = idle_schedule(at_300s, true);
        sched_300s_visible.mood = mood_300s;
        sched_300s_visible.napping_at = nap_300s;
        assert_eq!(
            compute_next_repaint_delay(&sched_300s_visible),
            DB_POLL_VISIBLE_INTERVAL
        );

        let mut sched_300s_hidden = idle_schedule(at_300s, false);
        sched_300s_hidden.mood = mood_300s;
        sched_300s_hidden.napping_at = nap_300s;
        assert_eq!(
            compute_next_repaint_delay(&sched_300s_hidden),
            DB_POLL_HIDDEN_INTERVAL
        );

        // Session-driven Coding... mood: running session -> Thinking; idle (no running session) -> Idle
        let at_10s = last_activity + Duration::from_secs(10);
        assert_eq!(
            compute_mood(at_10s, false, None, None, last_activity),
            CompanionMood::Idle
        );
        assert_eq!(
            compute_mood(at_10s, true, None, None, last_activity),
            CompanionMood::Thinking
        );
        assert_eq!(
            compute_mood(
                at_10s,
                true,
                Some(at_10s + Duration::from_secs(3)),
                None,
                last_activity
            ),
            CompanionMood::Celebrating
        );
    }

    #[test]
    fn clear_expired_deadlines_clears_expired_fields_and_restores_idle_delay() {
        let t0 = Instant::now();
        let mut hover_active_until = Some(t0 + Duration::from_millis(340));
        let mut celebrating_until = Some(t0 + Duration::from_secs(5));
        let mut cli_thinking_until = Some(t0 + Duration::from_secs(6));
        let mut catch_anim_settled_at = Some(t0);

        // Before any deadline expires, all fields remain populated.
        clear_expired_deadlines(
            t0 + Duration::from_millis(339),
            &mut hover_active_until,
            &mut celebrating_until,
            &mut cli_thinking_until,
            &mut catch_anim_settled_at,
        );
        assert!(hover_active_until.is_some());
        assert!(celebrating_until.is_some());
        assert!(cli_thinking_until.is_some());
        assert!(catch_anim_settled_at.is_some());

        // At 1199ms, hover expired; catch_anim_settled_at still within 1200ms settle window.
        clear_expired_deadlines(
            t0 + Duration::from_millis(1199),
            &mut hover_active_until,
            &mut celebrating_until,
            &mut cli_thinking_until,
            &mut catch_anim_settled_at,
        );
        assert!(hover_active_until.is_none());
        assert!(celebrating_until.is_some());
        assert!(cli_thinking_until.is_some());
        assert!(catch_anim_settled_at.is_some());

        // At 1200ms, catch_anim_settled_at expires.
        clear_expired_deadlines(
            t0 + CATCH_ANIM_SETTLE_DURATION,
            &mut hover_active_until,
            &mut celebrating_until,
            &mut cli_thinking_until,
            &mut catch_anim_settled_at,
        );
        assert!(catch_anim_settled_at.is_none());
        assert!(celebrating_until.is_some());
        assert!(cli_thinking_until.is_some());

        // At 6s, all four expired fields are cleared to None and repaint delay is idle (not 16ms).
        let t_idle = t0 + Duration::from_secs(6);
        clear_expired_deadlines(
            t_idle,
            &mut hover_active_until,
            &mut celebrating_until,
            &mut cli_thinking_until,
            &mut catch_anim_settled_at,
        );
        assert!(hover_active_until.is_none());
        assert!(celebrating_until.is_none());
        assert!(cli_thinking_until.is_none());
        assert!(catch_anim_settled_at.is_none());

        let mut sched = idle_schedule(t_idle, true);
        sched.hover_active_until = hover_active_until;
        sched.celebrating_until = celebrating_until;
        sched.cli_thinking_until = cli_thinking_until;
        sched.catch_settled_until = catch_anim_settled_at.map(|t| t + CATCH_ANIM_SETTLE_DURATION);
        assert_eq!(
            compute_next_repaint_delay(&sched),
            DB_POLL_VISIBLE_INTERVAL
        );
    }

    #[test]
    fn failed_evolution_commit_clears_ceremony_instead_of_marking_committed() {
        let pokedex = Pokedex::load(&[1]).expect("gen1 pokedex loads");
        let pending = PendingEvolution {
            pokemon_id: 1,
            from_species_id: 1,
            to_species_id: 2,
            consumed_item: None,
        };

        let mut ceremony = Some(EvolutionCeremony::new(pending.clone(), &pokedex, false));
        let err = apply_ceremony_commit_result(
            &mut ceremony,
            Err(anyhow::anyhow!("Evolution item no longer in bag")),
        );
        assert_eq!(err, Err("Evolution item no longer in bag".to_string()));
        assert!(
            ceremony.is_none(),
            "failed evolution must clear ceremony instead of playing success reveal"
        );

        let mut ceremony_ok = Some(EvolutionCeremony::new(pending, &pokedex, false));
        let ok = apply_ceremony_commit_result(&mut ceremony_ok, Ok("Ivysaur".to_string()));
        assert_eq!(ok, Ok("Ivysaur".to_string()));
        assert!(
            ceremony_ok.as_ref().is_some_and(|c| c.committed),
            "successful evolution must mark ceremony committed for reveal"
        );
    }

    #[test]
    fn gentle_roam_moves_are_not_classified_as_user_drags() {
        let start = Pos2::new(500.0, 400.0);
        let expected_roam = Pos2::new(500.65, 400.0);

        // Exact or integer-rounded OS window coordinates within 2.5px of expected_roam_pos
        assert_eq!(
            classify_pet_position_change(Pos2::new(501.0, 400.0), Some(start), Some(expected_roam)),
            PetMoveKind::ProgrammaticRoam
        );
        assert_eq!(
            classify_pet_position_change(Pos2::new(502.5, 400.0), Some(start), Some(expected_roam)),
            PetMoveKind::ProgrammaticRoam
        );

        // Real user drag jumps >2.5px away from expected_roam_pos
        assert_eq!(
            classify_pet_position_change(Pos2::new(520.0, 400.0), Some(start), Some(expected_roam)),
            PetMoveKind::UserDrag
        );

        // Without active roam expectation, <=1.5px jitter is Unchanged and >1.5px is UserDrag
        assert_eq!(
            classify_pet_position_change(Pos2::new(501.0, 400.5), Some(start), None),
            PetMoveKind::Unchanged
        );
        assert_eq!(
            classify_pet_position_change(Pos2::new(503.0, 400.0), Some(start), None),
            PetMoveKind::UserDrag
        );
    }

    #[test]
    fn hub_focus_state_retries_across_deferred_open_clears_when_closed_and_caps_retries() {
        let t0 = Instant::now();
        let mut focus = HubFocusState::default();
        focus.request(t0);

        // Frame 1: Hub opened during apply_action (not yet rendered this frame) -> must NOT drop focus!
        assert!(focus.complete_frame(true, false, true, t0 + Duration::from_millis(16)));
        assert!(focus.pending);

        // Frame 2: Hub rendered and OverlaySync brought it front -> clears immediately!
        assert!(!focus.complete_frame(true, true, true, t0 + Duration::from_millis(32)));
        assert!(!focus.pending);
        assert!(focus.deadline.is_none());

        // Closing the Hub immediately clears pending focus state (prevents C2 spin-lock)
        focus.request(t0);
        focus.sync_with_open(false, t0 + Duration::from_millis(10));
        assert!(!focus.pending);
        assert!(focus.deadline.is_none());

        // Bounded retry cap by frame count (<= HUB_FOCUS_MAX_ATTEMPTS)
        focus.request(t0);
        let mut retried = 0u8;
        while focus.complete_frame(true, true, false, t0 + Duration::from_millis(5)) {
            retried += 1;
            assert!(retried <= HUB_FOCUS_MAX_ATTEMPTS);
        }
        assert!(!focus.pending);
        assert_eq!(retried, HUB_FOCUS_MAX_ATTEMPTS - 1);

        // Bounded retry cap by 500ms wall-clock deadline
        focus.request(t0);
        assert!(!focus.complete_frame(true, true, false, t0 + HUB_FOCUS_TIMEOUT));
        assert!(!focus.pending);
    }

    #[test]
    fn clamp_pet_pos_to_screen_keeps_pet_inside_work_area() {
        let sz = Vec2::new(158.0, 174.0);

        // Unplugged external monitor saved position (2400, 900) clamped onto 1280x720 primary screen
        let screen_720p = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0));
        let clamped_offscreen = clamp_pet_pos_to_screen(Pos2::new(2400.0, 900.0), sz, screen_720p);
        assert_eq!(clamped_offscreen, Pos2::new(1280.0 - 158.0 - 10.0, 720.0 - 174.0 - 10.0));

        // Default (1080, 620) on 720p display stays fully on-screen (was clipped at bottom!)
        let clamped_default = clamp_pet_pos_to_screen(Pos2::new(1080.0, 620.0), sz, screen_720p);
        assert!(clamped_default.y + sz.y <= screen_720p.bottom() - 10.0 + 1e-4);

        // Negative-coordinate secondary monitor to the left preserves valid on-monitor coords
        let left_screen = Rect::from_min_max(Pos2::new(-1920.0, 0.0), Pos2::new(0.0, 1080.0));
        let valid_left = clamp_pet_pos_to_screen(Pos2::new(-400.0, 300.0), sz, left_screen);
        assert_eq!(valid_left, Pos2::new(-400.0, 300.0));
        let too_left = clamp_pet_pos_to_screen(Pos2::new(-2500.0, -50.0), sz, left_screen);
        assert_eq!(too_left, Pos2::new(-1910.0, 10.0));

        // Corrupted NaN/Inf position safely clamps inside screen
        let bad_pos = clamp_pet_pos_to_screen(Pos2::new(f32::NAN, f32::INFINITY), sz, screen_720p);
        assert!(bad_pos.x.is_finite() && bad_pos.y.is_finite());
        assert!(screen_720p.contains(bad_pos));
    }

    #[test]
    fn file_poll_meta_guard_skips_unchanged_and_detects_create_update_delete() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("pinned_task.json");
        let mut last_meta: FilePollMeta = None;

        // Missing file -> unchanged (skips open/read/parse)
        assert!(!file_poll_meta_changed(&path, &mut last_meta));
        assert!(last_meta.is_none());

        // Creating file triggers read
        std::fs::write(&path, r#"{"raw":"ENG-1"}"#).unwrap();
        assert!(file_poll_meta_changed(&path, &mut last_meta));
        assert!(last_meta.is_some());

        // Unchanged file skips read
        assert!(!file_poll_meta_changed(&path, &mut last_meta));

        // Updating file triggers read
        std::fs::write(&path, r#"{"raw":"ENG-12345 updated"}"#).unwrap();
        assert!(file_poll_meta_changed(&path, &mut last_meta));
        assert!(!file_poll_meta_changed(&path, &mut last_meta));

        // Deleting file triggers clear, then subsequent missing polls skip read
        std::fs::remove_file(&path).unwrap();
        assert!(file_poll_meta_changed(&path, &mut last_meta));
        assert!(last_meta.is_none());
        assert!(!file_poll_meta_changed(&path, &mut last_meta));
    }

    #[test]
    fn cached_snapshot_metrics_match_fresh_ready_evos_and_dex_counts_across_updates() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db_path = tmp.path().join("save.db");
        let mut store = Store::open(&db_path, "Red").unwrap();
        let mut dex = Pokedex::load(&[1, 2]).unwrap();

        // Empty save: no ready evos, 0 caught
        let snap0 = store.load_snapshot().unwrap();
        let (evos0, counts0) = compute_snapshot_metrics(&snap0, &dex);
        assert!(evos0.is_empty());
        assert_eq!(counts0.0, snap0.caught_species_count());
        assert_eq!(counts0.0, 0);

        // Choose Charmander (id=4): 1 caught, not yet Lv.16 so no ready evos
        let mon = GameEngine::choose_starter(&mut store, &dex, 4, None, 99999).unwrap();
        let snap1 = store.load_snapshot().unwrap();
        let (evos1, counts1) = compute_snapshot_metrics(&snap1, &dex);
        let fresh_evos1 =
            all_ready_evolutions(snap1.active_partner.as_ref().unwrap(), &dex, &snap1.inventory);
        assert_eq!(evos1.len(), fresh_evos1.len());
        assert!(evos1.is_empty());
        assert_eq!(counts1.0, snap1.caught_species_count());
        assert_eq!(counts1.0, 1);

        // Level up to Lv.16: cached ready evos reflect Charmander -> Charmeleon (id=5)
        store
            .transact(|tx| {
                tx.execute(
                    "UPDATE pokemon SET level = 16, exp = ?1 WHERE id = ?2",
                    rusqlite::params![crate::game::exp_for_level(16) as i64, mon.id],
                )?;
                Ok(())
            })
            .unwrap();
        let snap2 = store.load_snapshot().unwrap();
        let (evos2, counts2) = compute_snapshot_metrics(&snap2, &dex);
        let fresh_evos2 =
            all_ready_evolutions(snap2.active_partner.as_ref().unwrap(), &dex, &snap2.inventory);
        assert_eq!(evos2.len(), fresh_evos2.len());
        assert_eq!(evos2.len(), 1);
        assert_eq!(evos2[0].to_species_id, 5);
        assert_eq!(counts2.0, snap2.caught_species_count());

        // Complete evolution: caught count becomes 2 and ready evos clear
        GameEngine::complete_evolution(&mut store, &dex, &evos2[0]).unwrap();
        let snap3 = store.load_snapshot().unwrap();
        let (evos3, counts3) = compute_snapshot_metrics(&snap3, &dex);
        let fresh_evos3 =
            all_ready_evolutions(snap3.active_partner.as_ref().unwrap(), &dex, &snap3.inventory);
        assert_eq!(evos3.len(), fresh_evos3.len());
        assert!(evos3.is_empty());
        assert_eq!(counts3.0, snap3.caught_species_count());
        assert_eq!(counts3.0, 2);

        // Cross-gen pack toggle: give Golbat (42) Lv.30 -> Crobat (169, Gen 2) ready only when Gen 2 enabled
        store
            .transact(|tx| {
                tx.execute(
                    "UPDATE pokemon SET species_id = 42, level = 30, friendship = 255 WHERE id = ?1",
                    rusqlite::params![mon.id],
                )?;
                Ok(())
            })
            .unwrap();
        let snap4 = store.load_snapshot().unwrap();
        let (evos_g12, _) = compute_snapshot_metrics(&snap4, &dex);
        let fresh_g12 =
            all_ready_evolutions(snap4.active_partner.as_ref().unwrap(), &dex, &snap4.inventory);
        assert_eq!(evos_g12.len(), fresh_g12.len());

        dex.set_enabled_generations(&[1]);
        let (evos_g1, _) = compute_snapshot_metrics(&snap4, &dex);
        let fresh_g1 =
            all_ready_evolutions(snap4.active_partner.as_ref().unwrap(), &dex, &snap4.inventory);
        assert_eq!(evos_g1.len(), fresh_g1.len());
        assert!(evos_g1.is_empty());
    }

    #[test]
    fn anchor_pet_resize_bottom_center_keeps_feet_planted_and_clamps_to_screen() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1440.0, 900.0));
        // Lairon (144x156) standing at bottom-center (1072, 756)
        let lairon_rect = Rect::from_min_size(Pos2::new(1000.0, 600.0), Vec2::new(144.0, 156.0));
        // Grow to Charizard (220x248): feet remain at (1072, 756)
        let char_sz = Vec2::new(220.0, 248.0);
        let char_pos = anchor_pet_resize_bottom_center(lairon_rect, char_sz, screen);
        let char_rect = Rect::from_min_size(char_pos, char_sz);
        assert!((char_rect.center().x - lairon_rect.center().x).abs() <= 1.0);
        assert!((char_rect.bottom() - lairon_rect.bottom()).abs() <= 1.0);

        // Shrink back to tiny Aron (124x134): feet still planted at (1072, 756)
        let aron_sz = Vec2::new(124.0, 134.0);
        let aron_pos = anchor_pet_resize_bottom_center(char_rect, aron_sz, screen);
        let aron_rect = Rect::from_min_size(aron_pos, aron_sz);
        assert!((aron_rect.center().x - lairon_rect.center().x).abs() <= 1.0);
        assert!((aron_rect.bottom() - lairon_rect.bottom()).abs() <= 1.0);

        // Growing near top-right corner of a negative-X secondary monitor clamps strictly inside bounds
        let left_screen = Rect::from_min_max(Pos2::new(-1920.0, 0.0), Pos2::new(0.0, 1080.0));
        let corner_rect = Rect::from_min_size(Pos2::new(-135.0, 15.0), Vec2::new(124.0, 134.0));
        let big_sz = Vec2::new(268.0, 284.0);
        let clamped_pos = anchor_pet_resize_bottom_center(corner_rect, big_sz, left_screen);
        let clamped_rect = Rect::from_min_size(clamped_pos, big_sz);
        assert!(clamped_rect.left() >= left_screen.left() + 10.0);
        assert!(clamped_rect.right() <= left_screen.right() - 10.0);
        assert!(clamped_rect.top() >= left_screen.top() + 10.0);
        assert!(clamped_rect.bottom() <= left_screen.bottom() - 10.0);
    }
}
