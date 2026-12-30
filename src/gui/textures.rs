use crate::config::{AppPaths, SpriteStyle};
use crate::data::species::PokemonType;
use crate::pet;
use crate::sprites::{SpriteAsset, SpriteBank, SpriteFootprint, footprint_from_columns};
use anyhow::{Result, bail};
use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use image::codecs::gif::GifDecoder;
use image::{AnimationDecoder, ImageDecoder};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub type SpriteKey = (u16, bool);
pub type WakeupCallback = Arc<dyn Fn() + Send + Sync>;

pub const DEFAULT_GIF_MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_GIF_MAX_WIDTH: u32 = 256;
pub const DEFAULT_GIF_MAX_HEIGHT: u32 = 256;
pub const DEFAULT_GIF_MAX_FRAMES: usize = 200;
pub const DEFAULT_GIF_MAX_TOTAL_PIXELS: u64 = 2 * 1024 * 1024;
pub const DEFAULT_GIF_MAX_SOURCE_FRAMES: usize = 512;
pub const DEFAULT_GIF_MAX_SOURCE_PIXELS: u64 = 16 * 1024 * 1024;

pub const DEFAULT_ANIM_GPU_BUDGET_BYTES: usize = 16 * 1024 * 1024;
// Separate from resident GPU textures and the worker result channel. Reserve space for one
// maximum-sized visible sprite while previews are backlogged.
const MAX_PENDING_BYTES: usize = DEFAULT_ANIM_GPU_BUDGET_BYTES;
const PREVIEW_PENDING_BYTES: usize = MAX_PENDING_BYTES - DEFAULT_GIF_MAX_TOTAL_PIXELS as usize * 4;
pub const DEFAULT_UPLOAD_FRAMES_PER_TICK: usize = 16;
pub const DEFAULT_STATIC_CACHE_MAX_ENTRIES: usize = 256;
pub const DEFAULT_SILHOUETTE_CACHE_MAX_ENTRIES: usize = 256;

const DETACHED_SHUTDOWN_WAIT: Duration = Duration::from_millis(50);
const MAX_TRACKED_INVALIDATED_RANGES: usize = 256;
const DEFAULT_GIF_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

static GIF_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct GifDecodeLimits {
    pub max_file_bytes: usize,
    pub max_width: u32,
    pub max_height: u32,
    pub max_frames: usize,
    pub max_total_decoded_pixels: u64,
}

impl Default for GifDecodeLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: DEFAULT_GIF_MAX_FILE_BYTES,
            max_width: DEFAULT_GIF_MAX_WIDTH,
            max_height: DEFAULT_GIF_MAX_HEIGHT,
            max_frames: DEFAULT_GIF_MAX_FRAMES,
            max_total_decoded_pixels: DEFAULT_GIF_MAX_TOTAL_PIXELS,
        }
    }
}

/// Hard raw-input safety ceilings for adaptive frame-stride decimation when a legitimate
/// long/high-FPS animation (such as a 30fps Gen 8/9 3D loop) exceeds `GifDecodeLimits`
/// before cropping and temporal decimation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GifAdaptiveSourceLimits {
    pub max_source_frames: usize,
    pub max_source_pixels: u64,
}

impl Default for GifAdaptiveSourceLimits {
    fn default() -> Self {
        Self {
            max_source_frames: DEFAULT_GIF_MAX_SOURCE_FRAMES,
            max_source_pixels: DEFAULT_GIF_MAX_SOURCE_PIXELS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpriteVisualMetrics {
    /// Normalized horizontal visual body center (`0.25..=0.75`), weighted by squared column opacity.
    pub visual_center_x: f32,
    /// Normalized top of the Pokémon's resting visible pixels (`0.0..=1.0`, relative to texture height).
    pub resting_top_ratio: f32,
    /// Normalized bottom of the Pokémon's resting visible pixels (`0.0..=1.0`, relative to texture height).
    pub resting_bottom_ratio: f32,
    /// Normalized lower-body footprint (center, width, feet baseline) for ground shadow placement.
    pub footprint: SpriteFootprint,
    /// True when the rendered texture is a 3D Showdown animated sprite rather than 2D pixel art.
    pub is_3d_animated: bool,
}

#[derive(Debug, Clone)]
pub struct DecodedGif {
    pub width: u32,
    pub height: u32,
    pub frames: Vec<(Vec<u8>, u32)>,
    pub total_rgba_bytes: usize,
    pub visual_center_x: f32,
    pub resting_top_ratio: f32,
    pub resting_bottom_ratio: f32,
    pub footprint: SpriteFootprint,
}

#[derive(Debug, Clone)]
pub struct DecodedGifResult {
    pub key: SpriteKey,
    pub epoch: u64,
    pub gif: DecodedGif,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GifKeyState {
    Queued { epoch: u64 },
    Loading { epoch: u64 },
    Ready { epoch: u64 },
    RetryAfter { next_at: Instant, failures: u32 },
}

#[derive(Debug, Clone)]
pub struct GifPoolConfig {
    pub animated_dir: PathBuf,
    /// Sprite style: `ThreeD` uses Showdown 3D GIFs for all 1,025 Pokémon; `TwoD` uses classic
    /// Gen 1–5 2D GIFs and Gen 6–9 Showdown `gen5ani` with `ani` 3D fallback.
    pub sprite_style: SpriteStyle,
    /// PokeAPI Gen 5 official 2D animated GIF base URLs (used for #0001-#0649 in 2D mode).
    pub base_urls: Vec<String>,
    /// Showdown 2D Gen 5-style animated pixel GIF base URLs (primary for #0650-#1025 in 2D mode).
    pub showdown_2d_base_urls: Vec<String>,
    /// Showdown 3D animated GIF base URLs (primary for all #0001-#1025 in 3D mode; fallback for #0650-#1025 in 2D mode).
    pub showdown_3d_base_urls: Vec<String>,
    /// PokéAPI Showdown 3D mirror base URLs (secondary fallback by National Dex ID in 3D mode).
    pub pokeapi_3d_base_urls: Vec<String>,
    /// National Dex ID -> Pokémon Showdown lowercase alphanumeric sprite slug.
    pub species_slugs: Arc<HashMap<u16, String>>,
    pub worker_count: usize,
    pub max_pending_requests: usize,
    pub max_result_entries: usize,
    pub max_result_bytes: usize,
    pub request_timeout: Duration,
    pub base_retry_cooldown: Duration,
    pub max_retry_cooldown: Duration,
    pub decode_limits: GifDecodeLimits,
    /// Optional raw-input ceilings for adaptive frame-stride decimation into `decode_limits`.
    /// When `None`, strict rejection via `decode_trimmed_gif_frames_capped` is used.
    pub adaptive_source_limits: Option<GifAdaptiveSourceLimits>,
}

impl GifPoolConfig {
    pub fn default_for_dir(animated_dir: PathBuf) -> Self {
        Self::default_for_style(animated_dir, SpriteStyle::default())
    }

    pub fn default_for_style(animated_dir: PathBuf, sprite_style: SpriteStyle) -> Self {
        Self {
            animated_dir,
            sprite_style,
            base_urls: vec![
                "https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/pokemon/versions/generation-v/black-white/animated".to_string(),
                "https://raw.githubusercontent.com/PokeAPI/sprites/master/sprites/pokemon/versions/generation-v/black-white/animated".to_string(),
            ],
            showdown_2d_base_urls: vec![
                "https://play.pokemonshowdown.com/sprites/gen5ani".to_string(),
            ],
            showdown_3d_base_urls: vec![
                "https://play.pokemonshowdown.com/sprites/ani".to_string(),
            ],
            pokeapi_3d_base_urls: vec![
                "https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/pokemon/other/showdown".to_string(),
                "https://raw.githubusercontent.com/PokeAPI/sprites/master/sprites/pokemon/other/showdown".to_string(),
            ],
            species_slugs: Arc::new(HashMap::new()),
            worker_count: 2,
            max_pending_requests: 32,
            max_result_entries: 16,
            max_result_bytes: 8 * 1024 * 1024,
            request_timeout: Duration::from_secs(8),
            base_retry_cooldown: Duration::from_secs(2),
            max_retry_cooldown: Duration::from_secs(60),
            decode_limits: GifDecodeLimits::default(),
            adaptive_source_limits: Some(GifAdaptiveSourceLimits::default()),
        }
    }

    pub fn clear_remote_urls(&mut self) {
        self.base_urls.clear();
        self.showdown_2d_base_urls.clear();
        self.showdown_3d_base_urls.clear();
        self.pokeapi_3d_base_urls.clear();
    }
}

/// Builds the ordered on-demand animated GIF candidate URLs for `(species_id, shiny)`:
/// - `SpriteStyle::ThreeD` (default): Showdown `ani` 3D GIFs (`{base}{-shiny}/{slug}.gif`) for
///   all `#0001-#1025`, falling back to PokéAPI's `other/showdown` mirror (`{base}/{shiny/}{id}.gif`).
/// - `SpriteStyle::TwoD` (classic):
///   - `#0001-#0649` (Gen 1–5): official PokeAPI Gen 5 2D pixel GIFs (`{base}/{shiny/}{id}.gif`).
///   - `#0650-#1025` (Gen 6–9): Showdown `gen5ani` 2D pixel GIFs, falling back to Showdown `ani` 3D GIFs.
pub fn animated_gif_candidate_urls(
    species_id: u16,
    shiny: bool,
    config: &GifPoolConfig,
) -> Vec<String> {
    let mut urls = Vec::new();
    if !(1..=1025).contains(&species_id) {
        return urls;
    }
    match config.sprite_style {
        SpriteStyle::ThreeD => {
            if let Some(slug) = config.species_slugs.get(&species_id)
                && !slug.is_empty()
            {
                let shiny_sfx = if shiny { "-shiny" } else { "" };
                for base in &config.showdown_3d_base_urls {
                    let trimmed = base.trim_end_matches('/');
                    urls.push(format!("{trimmed}{shiny_sfx}/{slug}.gif"));
                }
            }
            let sub = if shiny { "shiny/" } else { "" };
            for base in &config.pokeapi_3d_base_urls {
                let trimmed = base.trim_end_matches('/');
                urls.push(format!("{trimmed}/{sub}{species_id}.gif"));
            }
        }
        SpriteStyle::TwoD => {
            if (1..=649).contains(&species_id) {
                let sub = if shiny { "shiny/" } else { "" };
                for base in &config.base_urls {
                    let trimmed = base.trim_end_matches('/');
                    urls.push(format!("{trimmed}/{sub}{species_id}.gif"));
                }
            } else if let Some(slug) = config.species_slugs.get(&species_id)
                && !slug.is_empty()
            {
                let shiny_sfx = if shiny { "-shiny" } else { "" };
                for base in &config.showdown_2d_base_urls {
                    let trimmed = base.trim_end_matches('/');
                    urls.push(format!("{trimmed}{shiny_sfx}/{slug}.gif"));
                }
                for base in &config.showdown_3d_base_urls {
                    let trimmed = base.trim_end_matches('/');
                    urls.push(format!("{trimmed}{shiny_sfx}/{slug}.gif"));
                }
            }
        }
    }
    urls
}

#[derive(Debug, Clone, Default)]
pub struct GifPoolMetrics {
    pub active_workers: usize,
    pub peak_workers: usize,
    pub pending_requests: usize,
    pub queued_results: usize,
    pub queued_result_bytes: usize,
    pub peak_queued_result_bytes: usize,
    pub total_fetches: u64,
    pub total_failures: u64,
    pub total_dropped_stale: u64,
}

struct PoolInner {
    epoch: u64,
    shutdown: bool,
    invalidation_seq: u64,
    full_invalidation_seq: u64,
    invalidated_ranges: VecDeque<(u64, u16, u16)>,
    next_job_id: u64,
    loading_job_ids: HashMap<SpriteKey, u64>,
    states: HashMap<SpriteKey, GifKeyState>,
    failure_counts: HashMap<SpriteKey, u32>,
    pending_queue: VecDeque<(SpriteKey, u64)>,
    visible: Vec<SpriteKey>,
    results: VecDeque<DecodedGifResult>,
    queued_result_bytes: usize,
    peak_queued_result_bytes: usize,
    live_workers: usize,
    active_workers: usize,
    peak_workers: usize,
    total_fetches: u64,
    total_failures: u64,
    total_dropped_stale: u64,
    wakeup: Option<WakeupCallback>,
}

impl PoolInner {
    fn is_job_invalidated(
        &self,
        key: SpriteKey,
        job_epoch: u64,
        job_id: u64,
        start_invalidation_seq: u64,
    ) -> bool {
        if self.shutdown || self.epoch != job_epoch {
            return true;
        }
        if self.loading_job_ids.get(&key) != Some(&job_id) {
            return true;
        }
        if start_invalidation_seq < self.full_invalidation_seq {
            return true;
        }
        self.invalidated_ranges.iter().any(|&(seq, start_id, end_id)| {
            seq > start_invalidation_seq && (start_id..=end_id).contains(&key.0)
        })
    }
}

type SharedPool = Arc<(Mutex<PoolInner>, Condvar)>;

/// Bounded worker pool that keeps all animated GIF disk I/O, HTTP downloads, validation,
/// decoding, and bounding-box trimming completely off the UI thread.
pub struct AnimatedGifPool {
    shared: SharedPool,
    config: Arc<GifPoolConfig>,
    workers: Vec<(Arc<AtomicBool>, JoinHandle<()>)>,
}

impl AnimatedGifPool {
    pub fn new(config: GifPoolConfig, wakeup: Option<WakeupCallback>) -> Self {
        Self::new_with_worker_spawn(config, wakeup, gif_worker_loop)
    }

    fn new_with_worker_spawn<F>(
        config: GifPoolConfig,
        wakeup: Option<WakeupCallback>,
        worker_fn: F,
    ) -> Self
    where
        F: Fn(SharedPool, Arc<GifPoolConfig>, Arc<AtomicBool>) + Send + Sync + 'static,
    {
        let worker_count = config.worker_count.max(1);
        let config = Arc::new(config);
        let shared = Arc::new((
            Mutex::new(PoolInner {
                epoch: 1,
                shutdown: false,
                invalidation_seq: 0,
                full_invalidation_seq: 0,
                invalidated_ranges: VecDeque::new(),
                next_job_id: 0,
                loading_job_ids: HashMap::new(),
                states: HashMap::new(),
                failure_counts: HashMap::new(),
                pending_queue: VecDeque::new(),
                visible: Vec::new(),
                results: VecDeque::new(),
                queued_result_bytes: 0,
                peak_queued_result_bytes: 0,
                live_workers: 0,
                active_workers: 0,
                peak_workers: 0,
                total_fetches: 0,
                total_failures: 0,
                total_dropped_stale: 0,
                wakeup,
            }),
            Condvar::new(),
        ));

        let worker_fn = Arc::new(worker_fn);
        let mut workers = Vec::with_capacity(worker_count);
        for idx in 0..worker_count {
            let shared_c = shared.clone();
            let cfg_c = config.clone();
            let done = Arc::new(AtomicBool::new(false));
            let done_c = done.clone();
            let wf = worker_fn.clone();
            if let Ok(mut inner) = shared.0.lock() {
                inner.live_workers += 1;
            }
            match thread::Builder::new()
                .name(format!("poke-gif-worker-{idx}"))
                .spawn(move || wf(shared_c, cfg_c, done_c))
            {
                Ok(handle) => workers.push((done, handle)),
                Err(_) => {
                    if let Ok(mut inner) = shared.0.lock() {
                        inner.live_workers = inner.live_workers.saturating_sub(1);
                    }
                }
            }
        }

        Self {
            shared,
            config,
            workers,
        }
    }

    pub fn set_wakeup(&self, wakeup: Option<WakeupCallback>) {
        if let Ok(mut inner) = self.shared.0.lock() {
            inner.wakeup = wakeup;
        }
    }

    /// Requests an animated sprite for `key`. Coalesces duplicate requests, respects retry
    /// backoff on repeated failures, and re-queues keys that were previously evicted or deleted.
    pub fn request(&self, key: SpriteKey) -> bool {
        let (species_id, _) = key;
        if species_id == 0 || species_id > 1025 {
            return false;
        }
        let (lock, cvar) = &*self.shared;
        let Ok(mut inner) = lock.lock() else {
            return false;
        };
        if inner.shutdown {
            return false;
        }
        let now = Instant::now();
        let cur_epoch = inner.epoch;

        match inner.states.get(&key) {
            Some(GifKeyState::Queued { epoch })
            | Some(GifKeyState::Loading { epoch })
            | Some(GifKeyState::Ready { epoch })
                if *epoch == cur_epoch =>
            {
                return false;
            }
            Some(GifKeyState::RetryAfter { next_at, .. }) if now < *next_at => {
                return false;
            }
            _ => {}
        }

        // Preserve prior failure count if retrying after cooldown so backoff continues smoothly.
        let max_pending = self.config.max_pending_requests.max(1);
        while inner.pending_queue.len() >= max_pending {
            let Some(index) = inner
                .pending_queue
                .iter()
                .position(|(key, _)| !inner.visible.contains(key))
            else {
                return false;
            };
            if let Some((evicted_key, evicted_epoch)) = inner.pending_queue.remove(index)
                && matches!(
                    inner.states.get(&evicted_key),
                    Some(GifKeyState::Queued { epoch }) if *epoch == evicted_epoch
                )
            {
                inner.states.remove(&evicted_key);
            }
        }

        inner
            .states
            .insert(key, GifKeyState::Queued { epoch: cur_epoch });
        if inner.visible.contains(&key) {
            inner.pending_queue.push_front((key, cur_epoch));
        } else {
            inner.pending_queue.push_back((key, cur_epoch));
        }
        cvar.notify_one();
        true
    }

    /// Marks an evicted GPU cache key so a subsequent display re-queues a background load.
    pub fn mark_evicted(&self, key: SpriteKey) {
        if let Ok(mut inner) = self.shared.0.lock()
            && matches!(inner.states.get(&key), Some(GifKeyState::Ready { .. }))
        {
            inner.states.remove(&key);
        }
    }

    /// Invalidates all keys in `start_id..=end_id` (e.g. when a generation pack is updated/removed).
    pub fn invalidate_species_range(&self, start_id: u16, end_id: u16) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut inner) = lock.lock() {
            inner.invalidation_seq = inner.invalidation_seq.saturating_add(1);
            if inner.active_workers > 0 {
                if inner.invalidated_ranges.len() >= MAX_TRACKED_INVALIDATED_RANGES {
                    inner.full_invalidation_seq = inner.invalidation_seq;
                    inner.invalidated_ranges.clear();
                } else {
                    let seq = inner.invalidation_seq;
                    inner.invalidated_ranges.push_back((seq, start_id, end_id));
                }
            }
            inner
                .loading_job_ids
                .retain(|&(id, _), _| id < start_id || id > end_id);
            inner
                .states
                .retain(|&(id, _), _| id < start_id || id > end_id);
            inner
                .failure_counts
                .retain(|&(id, _), _| id < start_id || id > end_id);
            inner
                .pending_queue
                .retain(|&((id, _), _)| id < start_id || id > end_id);
            let mut kept = VecDeque::with_capacity(inner.results.len());
            while let Some(res) = inner.results.pop_front() {
                if res.key.0 >= start_id && res.key.0 <= end_id {
                    inner.queued_result_bytes = inner
                        .queued_result_bytes
                        .saturating_sub(res.gif.total_rgba_bytes);
                } else {
                    kept.push_back(res);
                }
            }
            inner.results = kept;
            cvar.notify_all();
        }
    }

    /// Advances the pack reset epoch, discarding queued jobs and decoded results from older epochs.
    pub fn bump_epoch(&self, new_epoch: u64) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut inner) = lock.lock() {
            inner.epoch = new_epoch;
            inner.pending_queue.clear();
            inner.results.clear();
            inner.queued_result_bytes = 0;
            inner.loading_job_ids.clear();
            inner.invalidated_ranges.clear();
            inner.full_invalidation_seq = inner.invalidation_seq;
            inner.states.clear();
            inner.failure_counts.clear();
            cvar.notify_all();
        }
    }

    /// Pops up to `max_items` decoded results ready for incremental GPU upload.
    pub fn drain_results(&self, max_items: usize) -> Vec<DecodedGifResult> {
        self.drain_budgeted(max_items, &[], 0, false)
    }

    fn drain_budgeted(
        &self,
        max_items: usize,
        pinned: &[SpriteKey],
        mut pending: usize,
        limited: bool,
    ) -> Vec<DecodedGifResult> {
        let (lock, cvar) = &*self.shared;
        let Ok(mut inner) = lock.lock() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let cur_epoch = inner.epoch;
        if limited && inner.visible != pinned {
            inner.visible.clear();
            inner.visible.extend_from_slice(pinned);
        }
        if !pinned.is_empty() {
            let priority =
                |key: SpriteKey| pinned.iter().position(|&p| p == key).unwrap_or(usize::MAX);
            inner
                .pending_queue
                .make_contiguous()
                .sort_by_key(|job| priority(job.0));
            inner
                .results
                .make_contiguous()
                .sort_by_key(|result| priority(result.key));
        }
        while out.len() < max_items {
            if limited && let Some(next) = inner.results.front() {
                let cap = if pinned.contains(&next.key) {
                    MAX_PENDING_BYTES
                } else {
                    PREVIEW_PENDING_BYTES
                };
                pending = pending.saturating_add(next.gif.total_rgba_bytes);
                if pending > cap {
                    break;
                }
            }
            let Some(res) = inner.results.pop_front() else {
                break;
            };
            inner.queued_result_bytes = inner
                .queued_result_bytes
                .saturating_sub(res.gif.total_rgba_bytes);
            if res.epoch != cur_epoch {
                inner.total_dropped_stale += 1;
                continue;
            }
            out.push(res);
        }
        if !out.is_empty() {
            cvar.notify_all();
        }
        out
    }

    pub fn key_state(&self, key: SpriteKey) -> Option<GifKeyState> {
        self.shared
            .0
            .lock()
            .ok()
            .and_then(|inner| inner.states.get(&key).cloned())
    }

    pub fn metrics(&self) -> GifPoolMetrics {
        self.shared
            .0
            .lock()
            .map(|inner| GifPoolMetrics {
                active_workers: inner.active_workers,
                peak_workers: inner.peak_workers,
                pending_requests: inner.pending_queue.len(),
                queued_results: inner.results.len(),
                queued_result_bytes: inner.queued_result_bytes,
                peak_queued_result_bytes: inner.peak_queued_result_bytes,
                total_fetches: inner.total_fetches,
                total_failures: inner.total_failures,
                total_dropped_stale: inner.total_dropped_stale,
            })
            .unwrap_or_default()
    }

    pub fn shutdown(&mut self) {
        {
            let (lock, cvar) = &*self.shared;
            if let Ok(mut inner) = lock.lock() {
                inner.shutdown = true;
                inner.pending_queue.clear();
                inner.results.clear();
                inner.queued_result_bytes = 0;
                cvar.notify_all();
            }
        }
        for (_, handle) in self.workers.drain(..) {
            let _ = handle.join();
        }
    }

    /// Signals shutdown, waits briefly (up to 50 ms) for idle workers to exit cleanly, joins
    /// finished worker threads, and detaches any worker blocked on a slow HTTP socket read.
    pub fn shutdown_detached(&mut self) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut inner) = lock.lock() {
            inner.shutdown = true;
            inner.pending_queue.clear();
            inner.results.clear();
            inner.queued_result_bytes = 0;
            cvar.notify_all();

            if !self.workers.is_empty() {
                let deadline = Instant::now() + DETACHED_SHUTDOWN_WAIT;
                while inner.live_workers > 0 {
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    if remaining.is_zero() {
                        break;
                    }
                    match cvar.wait_timeout(inner, remaining) {
                        Ok((guard, _)) => inner = guard,
                        Err(_) => break,
                    }
                }
            }
        }

        for (done, handle) in self.workers.drain(..) {
            if done.load(Ordering::Acquire) || handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for AnimatedGifPool {
    fn drop(&mut self) {
        self.shutdown_detached();
    }
}

struct WorkerExitGuard {
    shared: SharedPool,
    done: Arc<AtomicBool>,
}

impl Drop for WorkerExitGuard {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        let (lock, cvar) = &*self.shared;
        if let Ok(mut inner) = lock.lock() {
            inner.live_workers = inner.live_workers.saturating_sub(1);
            cvar.notify_all();
        }
    }
}

struct WorkerInFlightGuard {
    shared: SharedPool,
    key: SpriteKey,
    epoch: u64,
    job_id: u64,
    completed: bool,
}

impl Drop for WorkerInFlightGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut inner) = lock.lock() {
            inner.active_workers = inner.active_workers.saturating_sub(1);
            if inner.active_workers == 0 {
                inner.invalidated_ranges.clear();
            }
            if inner.loading_job_ids.get(&self.key) == Some(&self.job_id) {
                inner.loading_job_ids.remove(&self.key);
                if !self.completed
                    && matches!(
                        inner.states.get(&self.key),
                        Some(GifKeyState::Loading { epoch }) if *epoch == self.epoch
                    )
                {
                    inner.states.remove(&self.key);
                }
            }
            cvar.notify_all();
        }
    }
}

fn gif_worker_loop(shared: SharedPool, config: Arc<GifPoolConfig>, done: Arc<AtomicBool>) {
    let connect_timeout = config.request_timeout.min(DEFAULT_GIF_CONNECT_TIMEOUT);
    let agent_config = ureq::Agent::config_builder()
        .timeout_global(Some(config.request_timeout))
        .timeout_connect(Some(connect_timeout))
        .build();
    let agent = ureq::Agent::new_with_config(agent_config);
    gif_worker_loop_with_loader(shared, config, done, |key, cfg, is_cancelled| {
        load_or_fetch_validated_gif(key, cfg, &agent, is_cancelled)
    });
}

fn gif_worker_loop_with_loader<L>(
    shared: SharedPool,
    config: Arc<GifPoolConfig>,
    done: Arc<AtomicBool>,
    loader: L,
) where
    L: Fn(SpriteKey, &GifPoolConfig, &dyn Fn() -> bool) -> Result<(DecodedGif, bool)>,
{
    let _exit_guard = WorkerExitGuard {
        shared: shared.clone(),
        done,
    };
    let (lock, cvar) = &*shared;

    loop {
        let (key, job_epoch, job_id, job_invalidation_seq) = {
            let Ok(mut inner) = lock.lock() else {
                return;
            };
            loop {
                if inner.shutdown {
                    return;
                }
                if let Some((key, job_epoch)) = inner.pending_queue.pop_front() {
                    if job_epoch != inner.epoch {
                        inner.total_dropped_stale += 1;
                        continue;
                    }
                    inner.next_job_id = inner.next_job_id.wrapping_add(1);
                    let job_id = inner.next_job_id;
                    let job_invalidation_seq = inner.invalidation_seq;
                    inner.loading_job_ids.insert(key, job_id);
                    inner
                        .states
                        .insert(key, GifKeyState::Loading { epoch: job_epoch });
                    inner.active_workers += 1;
                    inner.peak_workers = inner.peak_workers.max(inner.active_workers);
                    break (key, job_epoch, job_id, job_invalidation_seq);
                }
                inner = match cvar.wait(inner) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
        };

        let mut guard = WorkerInFlightGuard {
            shared: shared.clone(),
            key,
            epoch: job_epoch,
            job_id,
            completed: false,
        };

        let is_cancelled = || {
            lock.lock()
                .map(|inner| {
                    inner.is_job_invalidated(key, job_epoch, job_id, job_invalidation_seq)
                })
                .unwrap_or(true)
        };
        let result = loader(key, &config, &is_cancelled);

        match result {
            Ok((gif, fetched_from_network)) => {
                let Ok(mut inner) = lock.lock() else {
                    return;
                };
                if fetched_from_network {
                    inner.total_fetches += 1;
                }
                // Wait for space in bounded result queue (unblocking immediately on shutdown,
                // epoch bump, or range invalidation).
                while !inner.is_job_invalidated(key, job_epoch, job_id, job_invalidation_seq)
                    && (inner.results.len() >= config.max_result_entries.max(1)
                        || (inner.queued_result_bytes + gif.total_rgba_bytes
                            > config.max_result_bytes.max(1)
                            && !inner.results.is_empty()))
                {
                    inner = match cvar.wait(inner) {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                }
                if inner.is_job_invalidated(key, job_epoch, job_id, job_invalidation_seq) {
                    inner.total_dropped_stale += 1;
                    if inner.loading_job_ids.get(&key) == Some(&job_id) {
                        inner.loading_job_ids.remove(&key);
                        if matches!(
                            inner.states.get(&key),
                            Some(GifKeyState::Loading { epoch }) if *epoch == job_epoch
                        ) {
                            inner.states.remove(&key);
                        }
                    }
                    guard.completed = true;
                    continue;
                }
                inner.loading_job_ids.remove(&key);
                inner.failure_counts.remove(&key);
                inner.queued_result_bytes += gif.total_rgba_bytes;
                inner.peak_queued_result_bytes = inner
                    .peak_queued_result_bytes
                    .max(inner.queued_result_bytes);
                inner.results.push_back(DecodedGifResult {
                    key,
                    epoch: job_epoch,
                    gif,
                });
                inner
                    .states
                    .insert(key, GifKeyState::Ready { epoch: job_epoch });
                guard.completed = true;
                let wakeup = inner.wakeup.clone();
                drop(inner);
                if let Some(wake) = wakeup {
                    wake();
                }
            }
            Err(_) => {
                let Ok(mut inner) = lock.lock() else {
                    return;
                };
                if inner.is_job_invalidated(key, job_epoch, job_id, job_invalidation_seq) {
                    inner.total_dropped_stale += 1;
                    if inner.loading_job_ids.get(&key) == Some(&job_id) {
                        inner.loading_job_ids.remove(&key);
                        if matches!(
                            inner.states.get(&key),
                            Some(GifKeyState::Loading { epoch }) if *epoch == job_epoch
                        ) {
                            inner.states.remove(&key);
                        }
                    }
                    guard.completed = true;
                    continue;
                }
                inner.loading_job_ids.remove(&key);
                inner.total_failures += 1;
                let failures = *inner
                    .failure_counts
                    .entry(key)
                    .and_modify(|c| *c = c.saturating_add(1))
                    .or_insert(1);
                let shift = (failures - 1).min(5);
                let mult = 1u32 << shift;
                let backoff = config
                    .base_retry_cooldown
                    .saturating_mul(mult)
                    .min(config.max_retry_cooldown);
                inner.states.insert(
                    key,
                    GifKeyState::RetryAfter {
                        next_at: Instant::now() + backoff,
                        failures,
                    },
                );
                guard.completed = true;
            }
        }
    }
}

fn animated_gif_path(dir: &Path, key: SpriteKey) -> PathBuf {
    let (species_id, shiny) = key;
    dir.join(format!("{}_{}.gif", species_id, if shiny { 1 } else { 0 }))
}

fn read_cached_gif(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit.saturating_add(1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        bail!("Cached GIF exceeds byte limit");
    }
    Ok(bytes)
}

fn load_or_fetch_validated_gif<F>(
    key: SpriteKey,
    config: &GifPoolConfig,
    agent: &ureq::Agent,
    is_cancelled: F,
) -> Result<(DecodedGif, bool)>
where
    F: Fn() -> bool,
{
    if is_cancelled() {
        bail!("cancelled");
    }
    let dest = animated_gif_path(&config.animated_dir, key);

    // 1. Try existing disk cache first. If bytes are corrupt/oversized, DO NOT delete `dest`;
    //    only overwrite it atomically after a valid network fetch succeeds.
    if let Ok(bytes) = read_cached_gif(&dest, config.decode_limits.max_file_bytes)
        && let Ok(decoded) = decode_trimmed_gif_frames_adaptive(
            &bytes,
            &config.decode_limits,
            config.adaptive_source_limits.as_ref(),
        )
    {
        return Ok((decoded, false));
    }

    // 2. Network fetch across configured candidate URLs with strict response byte cap & validation.
    let (species_id, shiny) = key;
    let urls = animated_gif_candidate_urls(species_id, shiny, config);
    let max_read = config.decode_limits.max_file_bytes.saturating_add(1) as u64;

    let mut last_err = anyhow::anyhow!("No animated GIF URLs configured");
    for url in &urls {
        if is_cancelled() {
            bail!("cancelled");
        }
        let resp = match agent
            .get(url)
            .header("User-Agent", "poke-cli-wrapper/0.3")
            .call()
        {
            Ok(r) => r,
            Err(e) => {
                last_err = anyhow::anyhow!("HTTP request failed: {e}");
                continue;
            }
        };

        let mut buf = Vec::new();
        if let Err(e) = resp.into_body().into_reader().take(max_read).read_to_end(&mut buf) {
            last_err = anyhow::anyhow!("HTTP body read failed: {e}");
            continue;
        }
        if buf.len() > config.decode_limits.max_file_bytes {
            last_err = anyhow::anyhow!(
                "GIF response exceeded max size ({} > {} bytes)",
                buf.len(),
                config.decode_limits.max_file_bytes
            );
            continue;
        }

        // Validate and decode BEFORE touching disk.
        let decoded = match decode_trimmed_gif_frames_adaptive(
            &buf,
            &config.decode_limits,
            config.adaptive_source_limits.as_ref(),
        ) {
            Ok(d) => d,
            Err(e) => {
                last_err = e;
                continue;
            }
        };

        if is_cancelled() {
            bail!("cancelled");
        }

        // Atomically commit via a unique per-write temp file (replaces any prior corrupt cache file).
        if fs::create_dir_all(&config.animated_dir).is_ok() {
            let seq = GIF_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = config.animated_dir.join(format!(
                ".{}_{}.{}.{seq}.gif.tmp",
                species_id,
                if shiny { 1 } else { 0 },
                std::process::id()
            ));
            if fs::write(&tmp, &buf).is_ok() && fs::rename(&tmp, &dest).is_err() {
                // On Windows, `fs::rename` fails if `dest` already exists (e.g. corrupt prior cache).
                let _ = fs::remove_file(&dest);
                if fs::rename(&tmp, &dest).is_err() {
                    let _ = fs::remove_file(&tmp);
                }
            }
        }

        return Ok((decoded, true));
    }

    Err(last_err)
}

pub struct AnimatedEntry<T> {
    pub frames: Vec<T>,
    pub delays_ms: Vec<u32>,
    pub total_ms: u32,
    pub width: u32,
    pub height: u32,
    pub rgba_bytes: usize,
    pub visual_center_x: f32,
    pub resting_top_ratio: f32,
    pub resting_bottom_ratio: f32,
    pub footprint: SpriteFootprint,
    pub last_used_tick: u64,
}

impl<T> AnimatedEntry<T> {
    pub fn frame_at(&self, elapsed_ms: u64) -> &T {
        if self.frames.len() <= 1 || self.total_ms == 0 {
            return &self.frames[0];
        }
        let t = (elapsed_ms % self.total_ms as u64) as u32;
        let mut acc = 0u32;
        for (idx, &d) in self.delays_ms.iter().enumerate() {
            acc = acc.saturating_add(d);
            if t < acc {
                return &self.frames[idx];
            }
        }
        &self.frames[0]
    }

    /// Returns milliseconds remaining until the next animation frame boundary, or `None` for
    /// single-frame images that never advance.
    pub fn ms_until_next_frame(&self, elapsed_ms: u64) -> Option<u32> {
        if self.frames.len() <= 1 || self.total_ms == 0 {
            return None;
        }
        let t = (elapsed_ms % self.total_ms as u64) as u32;
        let mut acc = 0u32;
        for &d in &self.delays_ms {
            acc = acc.saturating_add(d);
            if t < acc {
                return Some((acc - t).max(1));
            }
        }
        Some(self.delays_ms.first().copied().unwrap_or(90).max(1))
    }
}

pub type AnimatedSprite = AnimatedEntry<TextureHandle>;

struct PendingUpload<T> {
    key: SpriteKey,
    epoch: u64,
    width: u32,
    height: u32,
    total_rgba_bytes: usize,
    visual_center_x: f32,
    resting_top_ratio: f32,
    resting_bottom_ratio: f32,
    footprint: SpriteFootprint,
    remaining_frames: VecDeque<(Vec<u8>, u32)>,
    uploaded_frames: Vec<T>,
    delays_ms: Vec<u32>,
    total_ms: u32,
    next_frame_idx: usize,
}

/// Pure, testable GPU texture cache core managing per-frame incremental uploads,
/// exact RGBA byte budgeting, pinned species protection, and LRU eviction.
pub struct AnimatedTextureCache<T> {
    entries: HashMap<SpriteKey, AnimatedEntry<T>>,
    pinned: HashSet<SpriteKey>,
    pending_uploads: VecDeque<PendingUpload<T>>,
    epoch: u64,
    max_bytes: usize,
    max_frames_per_tick: usize,
    live_bytes: usize,
    peak_live_bytes: usize,
    evictions: u64,
    use_clock: u64,
}

impl<T> AnimatedTextureCache<T> {
    pub fn new(max_bytes: usize, max_frames_per_tick: usize) -> Self {
        Self {
            entries: HashMap::new(),
            pinned: HashSet::new(),
            pending_uploads: VecDeque::new(),
            epoch: 1,
            max_bytes: max_bytes.max(1),
            max_frames_per_tick: max_frames_per_tick.max(1),
            live_bytes: 0,
            peak_live_bytes: 0,
            evictions: 0,
            use_clock: 0,
        }
    }

    pub fn set_pinned(&mut self, keys: impl IntoIterator<Item = SpriteKey>) {
        self.pinned.clear();
        self.pinned.extend(keys);
    }

    pub fn contains(&self, key: SpriteKey) -> bool {
        self.entries.contains_key(&key)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn live_bytes(&self) -> usize {
        self.live_bytes
    }

    pub fn peak_live_bytes(&self) -> usize {
        self.peak_live_bytes
    }

    pub fn evictions(&self) -> u64 {
        self.evictions
    }

    pub fn has_pending_uploads(&self) -> bool {
        !self.pending_uploads.is_empty()
    }

    pub fn is_pending_upload(&self, key: SpriteKey) -> bool {
        self.pending_uploads.iter().any(|p| p.key == key)
    }

    pub fn get_mut_touch(&mut self, key: SpriteKey) -> Option<&AnimatedEntry<T>> {
        if self.entries.contains_key(&key) {
            self.use_clock = self.use_clock.wrapping_add(1);
            let tick = self.use_clock;
            if let Some(entry) = self.entries.get_mut(&key) {
                entry.last_used_tick = tick;
            }
        }
        self.entries.get(&key)
    }

    fn pinned_bytes(&self) -> usize {
        self.entries
            .iter()
            .filter(|(k, _)| self.pinned.contains(*k))
            .map(|(_, e)| e.rgba_bytes)
            .sum()
    }

    fn exceeds_unpinned_budget(&self, key: SpriteKey, rgba_bytes: usize) -> bool {
        !self.pinned.contains(&key)
            && rgba_bytes > self.max_bytes.saturating_sub(self.pinned_bytes())
    }

    fn prioritize(&mut self, pinned: &[SpriteKey]) {
        self.pending_uploads.make_contiguous().sort_by_key(|job| {
            pinned
                .iter()
                .position(|&key| key == job.key)
                .unwrap_or(usize::MAX)
        });
    }

    pub fn pending_bytes(&self) -> usize {
        self.pending_uploads
            .iter()
            .map(|job| job.total_rgba_bytes)
            .sum()
    }

    pub fn enqueue_decoded(&mut self, res: DecodedGifResult) {
        if self
            .pending_bytes()
            .saturating_add(res.gif.total_rgba_bytes)
            > MAX_PENDING_BYTES
        {
            return;
        }
        if res.epoch != self.epoch || res.gif.frames.is_empty() {
            return;
        }
        if self.exceeds_unpinned_budget(res.key, res.gif.total_rgba_bytes) {
            self.pending_uploads.retain(|p| p.key != res.key);
            return;
        }
        // Preserve an in-progress upload for the same key & epoch instead of resetting progress to 0.
        if self
            .pending_uploads
            .iter()
            .any(|p| p.key == res.key && p.epoch == res.epoch)
        {
            return;
        }
        // Replace any older-epoch pending upload for the same key.
        self.pending_uploads.retain(|p| p.key != res.key);
        let frame_count = res.gif.frames.len();
        self.pending_uploads.push_back(PendingUpload {
            key: res.key,
            epoch: res.epoch,
            width: res.gif.width,
            height: res.gif.height,
            total_rgba_bytes: res.gif.total_rgba_bytes,
            visual_center_x: res.gif.visual_center_x,
            resting_top_ratio: res.gif.resting_top_ratio,
            resting_bottom_ratio: res.gif.resting_bottom_ratio,
            footprint: res.gif.footprint,
            remaining_frames: VecDeque::from(res.gif.frames),
            uploaded_frames: Vec::with_capacity(frame_count),
            delays_ms: Vec::with_capacity(frame_count),
            total_ms: 0,
            next_frame_idx: 0,
        });
    }

    /// Uploads up to `max_frames_per_tick` frames from queued decoded animations, inserts
    /// completed animations, and evicts cold unpinned entries to stay within `max_bytes`.
    /// Returns the list of keys evicted during this tick.
    pub fn pump_uploads<F>(&mut self, mut upload_frame: F) -> Vec<SpriteKey>
    where
        F: FnMut(SpriteKey, usize, u32, u32, &[u8]) -> T,
    {
        let mut budget_left = self.max_frames_per_tick;
        let mut evicted = Vec::new();

        while budget_left > 0 {
            let Some(mut pending) = self.pending_uploads.pop_front() else {
                break;
            };
            if pending.epoch != self.epoch {
                continue;
            }
            if self.exceeds_unpinned_budget(pending.key, pending.total_rgba_bytes) {
                continue;
            }
            while budget_left > 0 {
                let Some((rgba, delay)) = pending.remaining_frames.pop_front() else {
                    break;
                };
                let handle = upload_frame(
                    pending.key,
                    pending.next_frame_idx,
                    pending.width,
                    pending.height,
                    &rgba,
                );
                pending.uploaded_frames.push(handle);
                pending.delays_ms.push(delay);
                pending.total_ms = pending.total_ms.saturating_add(delay);
                pending.next_frame_idx += 1;
                budget_left -= 1;
            }

            if pending.remaining_frames.is_empty() {
                if !pending.uploaded_frames.is_empty() {
                    if let Some(old) = self.entries.remove(&pending.key) {
                        self.live_bytes = self.live_bytes.saturating_sub(old.rgba_bytes);
                    }
                    self.use_clock = self.use_clock.wrapping_add(1);
                    let entry = AnimatedEntry {
                        frames: pending.uploaded_frames,
                        delays_ms: pending.delays_ms,
                        total_ms: pending.total_ms,
                        width: pending.width,
                        height: pending.height,
                        rgba_bytes: pending.total_rgba_bytes,
                        visual_center_x: pending.visual_center_x,
                        resting_top_ratio: pending.resting_top_ratio,
                        resting_bottom_ratio: pending.resting_bottom_ratio,
                        footprint: pending.footprint,
                        last_used_tick: self.use_clock,
                    };
                    self.live_bytes += entry.rgba_bytes;
                    self.entries.insert(pending.key, entry);
                    evicted.extend(self.evict_to_budget(Some(pending.key)));
                    self.peak_live_bytes = self.peak_live_bytes.max(self.live_bytes);
                }
            } else {
                self.pending_uploads.push_front(pending);
                break;
            }
        }

        evicted
    }

    fn evict_to_budget(&mut self, protect_just_inserted: Option<SpriteKey>) -> Vec<SpriteKey> {
        let mut evicted = Vec::new();
        while self.live_bytes > self.max_bytes {
            // Find the coldest unpinned entry (avoiding the just-inserted entry unless no other cold entry exists).
            let victim = self
                .entries
                .iter()
                .filter(|&(k, _)| !self.pinned.contains(k) && Some(*k) != protect_just_inserted)
                .min_by_key(|(_, e)| e.last_used_tick)
                .map(|(&k, _)| k)
                .or_else(|| {
                    self.entries
                        .iter()
                        .filter(|&(k, _)| !self.pinned.contains(k))
                        .min_by_key(|(_, e)| e.last_used_tick)
                        .map(|(&k, _)| k)
                });
            let Some(victim_key) = victim else {
                break;
            };
            if let Some(removed) = self.entries.remove(&victim_key) {
                self.live_bytes = self.live_bytes.saturating_sub(removed.rgba_bytes);
                self.evictions += 1;
                if Some(victim_key) != protect_just_inserted {
                    evicted.push(victim_key);
                }
            }
        }
        evicted
    }

    pub fn invalidate_species_range(&mut self, start_id: u16, end_id: u16) {
        self.pending_uploads
            .retain(|p| p.key.0 < start_id || p.key.0 > end_id);
        let mut removed_bytes = 0usize;
        self.entries.retain(|&(id, _), entry| {
            let keep = id < start_id || id > end_id;
            if !keep {
                removed_bytes += entry.rgba_bytes;
            }
            keep
        });
        self.live_bytes = self.live_bytes.saturating_sub(removed_bytes);
    }

    pub fn reset_epoch(&mut self, new_epoch: u64) {
        self.epoch = new_epoch;
        self.pending_uploads.clear();
        self.entries.clear();
        self.live_bytes = 0;
    }

    pub fn clear(&mut self) {
        self.pending_uploads.clear();
        self.entries.clear();
        self.live_bytes = 0;
    }
}

/// Bounded LRU texture cache preventing unbounded GPU VRAM growth when scrolling across
/// all 1,025 Pokédex entries or ~480 starters.
pub struct BoundedTextureCache<K, V> {
    entries: HashMap<K, (V, u64)>,
    max_entries: usize,
    clock: u64,
    evictions: u64,
}

impl<K: Eq + std::hash::Hash + Copy, V> BoundedTextureCache<K, V> {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            max_entries: max_entries.max(1),
            clock: 0,
            evictions: 0,
        }
    }

    pub fn get_touch(&mut self, key: &K) -> Option<&V> {
        if self.entries.contains_key(key) {
            self.clock = self.clock.wrapping_add(1);
            let tick = self.clock;
            if let Some((_, t)) = self.entries.get_mut(key) {
                *t = tick;
            }
        }
        self.entries.get(key).map(|(v, _)| v)
    }

    pub fn insert(&mut self, key: K, val: V) {
        self.clock = self.clock.wrapping_add(1);
        let tick = self.clock;
        self.entries.insert(key, (val, tick));
        while self.entries.len() > self.max_entries {
            let victim = self
                .entries
                .iter()
                .filter(|&(&k, _)| k != key)
                .min_by_key(|(_, (_, t))| *t)
                .map(|(&k, _)| k);
            let Some(vk) = victim else {
                break;
            };
            if self.entries.remove(&vk).is_some() {
                self.evictions += 1;
            }
        }
    }

    pub fn retain<F>(&mut self, mut f: F)
    where
        F: FnMut(&K) -> bool,
    {
        self.entries.retain(|k, _| f(k));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn evictions(&self) -> u64 {
        self.evictions
    }
}

/// GPU texture cache ensuring every Pokemon pixel sprite and on-demand animated GIF
/// renders razor-sharp with `TextureOptions::NEAREST` on HiDPI/Retina displays, while
/// keeping GIF I/O, downloads, and decoding off the UI thread and GPU memory strictly bounded.
pub struct TextureBank {
    static_cache: BoundedTextureCache<SpriteKey, TextureHandle>,
    silhouette_cache: BoundedTextureCache<(u16, [u8; 4]), TextureHandle>,
    ball_cache: HashMap<String, TextureHandle>,
    type_badge_cache: HashMap<PokemonType, TextureHandle>,
    ground_shadow: Option<TextureHandle>,
    anim_cache: AnimatedTextureCache<TextureHandle>,
    pool: Option<AnimatedGifPool>,
    sprite_style: SpriteStyle,
    species_slugs: Arc<HashMap<u16, String>>,
    wakeup: Option<WakeupCallback>,
    pack_epoch: u64,
    frame_min_anim_delay_ms: Option<u32>,
}

impl Default for TextureBank {
    fn default() -> Self {
        Self {
            static_cache: BoundedTextureCache::new(DEFAULT_STATIC_CACHE_MAX_ENTRIES),
            silhouette_cache: BoundedTextureCache::new(DEFAULT_SILHOUETTE_CACHE_MAX_ENTRIES),
            ball_cache: HashMap::new(),
            type_badge_cache: HashMap::new(),
            ground_shadow: None,
            anim_cache: AnimatedTextureCache::new(
                DEFAULT_ANIM_GPU_BUDGET_BYTES,
                DEFAULT_UPLOAD_FRAMES_PER_TICK,
            ),
            pool: None,
            sprite_style: SpriteStyle::default(),
            species_slugs: Arc::new(HashMap::new()),
            wakeup: None,
            pack_epoch: 1,
            frame_min_anim_delay_ms: None,
        }
    }
}

impl TextureBank {
    pub fn with_wakeup(wakeup: WakeupCallback) -> Self {
        Self {
            wakeup: Some(wakeup),
            ..Self::default()
        }
    }

    pub fn sprite_style(&self) -> SpriteStyle {
        self.sprite_style
    }

    /// Registers National Dex ID -> Showdown sprite slug mappings used for animated GIFs.
    pub fn set_species_slugs(&mut self, slugs: HashMap<u16, String>) {
        self.species_slugs = Arc::new(slugs);
    }

    /// Switches the active animated GIF style (`ThreeD` vs `TwoD`), immediately invalidating
    /// GPU animated frames and detaching/dropping the prior worker pool so the next frame
    /// cleanly loads from the new style's separate cache directory. Returns `true` if changed.
    pub fn set_sprite_style(&mut self, style: SpriteStyle) -> bool {
        if self.sprite_style == style {
            return false;
        }
        self.sprite_style = style;
        self.reset_animated_pool_and_cache();
        true
    }

    /// Shuts down and drops the active GIF worker pool while invalidating GPU animated frames
    /// (used prior to disk cache deletion or full factory reset to eliminate write races).
    pub fn reset_animated_pool_and_cache(&mut self) {
        self.pack_epoch = self.pack_epoch.wrapping_add(1);
        if self.pack_epoch == 0 {
            self.pack_epoch = 1;
        }
        self.anim_cache.reset_epoch(self.pack_epoch);
        if let Some(mut pool) = self.pool.take() {
            pool.shutdown_detached();
        }
    }

    /// Stops any in-flight GIF workers, clears GPU animated caches, and deletes all cached
    /// animated GIFs on disk across both 3D and 2D directories. Returns files removed.
    pub fn clear_animated_cache(&mut self, paths: &AppPaths) -> Result<usize> {
        self.reset_animated_pool_and_cache();
        pet::clear_animated_gif_caches(paths)
    }

    fn ensure_pool(&mut self, paths: &AppPaths) -> &AnimatedGifPool {
        if self.pool.is_none() {
            let dir = pet::animated_gif_cache_dir_for_style(paths, self.sprite_style);
            let mut cfg = GifPoolConfig::default_for_style(dir, self.sprite_style);
            cfg.species_slugs = Arc::clone(&self.species_slugs);
            let pool = AnimatedGifPool::new(cfg, self.wakeup.clone());
            if self.pack_epoch != 1 {
                pool.bump_epoch(self.pack_epoch);
            }
            self.pool = Some(pool);
        }
        self.pool.as_ref().expect("pool initialized")
    }

    /// Signals the background animated GIF worker pool to stop without blocking on slow HTTP reads.
    pub fn shutdown_fast(&mut self) {
        if let Some(ref mut pool) = self.pool {
            pool.shutdown_detached();
        }
    }

    /// Runs once at the beginning of each UI frame: updates pinned species (active partner +
    /// ceremony), drains newly decoded animations from the worker pool, uploads within the
    /// per-frame GPU budget, and notifies the pool about any LRU-evicted keys.
    pub fn begin_frame(&mut self, ctx: &egui::Context, pinned: &[SpriteKey]) {
        self.frame_min_anim_delay_ms = None;
        self.anim_cache.set_pinned(pinned.iter().copied());

        if let Some(ref pool) = self.pool {
            for decoded in pool.drain_budgeted(8, pinned, self.anim_cache.pending_bytes(), true) {
                self.anim_cache.enqueue_decoded(decoded);
            }
            self.anim_cache.prioritize(pinned);
        }

        let evicted = self
            .anim_cache
            .pump_uploads(|(species_id, shiny), idx, w, h, rgba| {
                let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba);
                ctx.load_texture(
                    format!("poke_gif_{species_id}_{}_{idx}", if shiny { 1 } else { 0 }),
                    img,
                    TextureOptions::NEAREST,
                )
            });

        if !evicted.is_empty()
            && let Some(ref pool) = self.pool
        {
            for key in evicted {
                pool.mark_evicted(key);
            }
        }
    }

    pub fn has_pending_uploads(&self) -> bool {
        self.anim_cache.has_pending_uploads()
    }

    pub fn frame_next_anim_delay_ms(&self) -> Option<u32> {
        self.frame_min_anim_delay_ms
    }

    pub fn is_animated_cached(&self, species_id: u16, shiny: bool) -> bool {
        self.anim_cache.contains((species_id, shiny))
    }

    /// Invalidates all stale animated worker results and GPU caches after a pack reset.
    pub fn on_pack_reset(&mut self) {
        self.pack_epoch = self.pack_epoch.wrapping_add(1);
        if self.pack_epoch == 0 {
            self.pack_epoch = 1;
        }
        self.anim_cache.reset_epoch(self.pack_epoch);
        if let Some(ref pool) = self.pool {
            pool.bump_epoch(self.pack_epoch);
        }
    }

    pub fn clear(&mut self) {
        self.static_cache.clear();
        self.silhouette_cache.clear();
        self.ball_cache.clear();
        self.type_badge_cache.clear();
        self.pack_epoch = self.pack_epoch.wrapping_add(1);
        if self.pack_epoch == 0 {
            self.pack_epoch = 1;
        }
        self.anim_cache.reset_epoch(self.pack_epoch);
        if let Some(ref pool) = self.pool {
            pool.bump_epoch(self.pack_epoch);
        }
    }

    /// Invalidates only textures whose species ID falls within `start_id..=end_id`.
    pub fn invalidate_species_range(&mut self, start_id: u16, end_id: u16) {
        self.static_cache
            .retain(|&(id, _)| id < start_id || id > end_id);
        self.silhouette_cache
            .retain(|&(id, _)| id < start_id || id > end_id);
        self.anim_cache.invalidate_species_range(start_id, end_id);
        if let Some(ref pool) = self.pool {
            pool.invalidate_species_range(start_id, end_id);
        }
    }

    /// Returns the crisp `NEAREST` static pixel texture for a species (fast for large grids).
    pub fn get_static(
        &mut self,
        ctx: &egui::Context,
        sprites: &SpriteBank,
        species_id: u16,
        shiny: bool,
    ) -> TextureHandle {
        let key = (species_id, shiny);
        if let Some(tex) = self.static_cache.get_touch(&key) {
            return tex.clone();
        }
        let asset = sprites.get(species_id, shiny);
        let img = sprite_to_color_image(asset, None);
        let handle = ctx.load_texture(
            format!("poke_static_{species_id}_{}", if shiny { 1 } else { 0 }),
            img,
            TextureOptions::NEAREST,
        );
        self.static_cache.insert(key, handle.clone());
        handle
    }

    /// Returns a solid-tinted silhouette texture (used for unseen Pokedex entries & Evolution flash).
    pub fn get_silhouette(
        &mut self,
        ctx: &egui::Context,
        sprites: &SpriteBank,
        species_id: u16,
        rgba: [u8; 4],
    ) -> TextureHandle {
        let key = (species_id, rgba);
        if let Some(tex) = self.silhouette_cache.get_touch(&key) {
            return tex.clone();
        }
        let asset = sprites.get(species_id, false);
        let img = sprite_to_color_image(asset, Some(rgba));
        let handle = ctx.load_texture(
            format!(
                "poke_sil_{species_id}_{}_{}_{}_{}",
                rgba[0], rgba[1], rgba[2], rgba[3]
            ),
            img,
            TextureOptions::NEAREST,
        );
        self.silhouette_cache.insert(key, handle.clone());
        handle
    }

    /// Returns the current animated GIF frame (or bundled static fallback) alongside its
    /// visual metrics (horizontal body center, resting vertical bounds, and 3D vs 2D style)
    /// so the Floating Pet scales natively and anchors popups/indicators snugly to the resting pose.
    pub fn get_animated_or_static_with_metrics(
        &mut self,
        ctx: &egui::Context,
        paths: &AppPaths,
        sprites: &SpriteBank,
        species_id: u16,
        shiny: bool,
        elapsed_ms: u64,
    ) -> (TextureHandle, SpriteVisualMetrics) {
        let key = (species_id, shiny);
        let style = self.sprite_style;
        if let Some(anim) = self.anim_cache.get_mut_touch(key) {
            if let Some(next_ms) = anim.ms_until_next_frame(elapsed_ms) {
                self.frame_min_anim_delay_ms = Some(
                    self.frame_min_anim_delay_ms
                        .map_or(next_ms, |cur| cur.min(next_ms)),
                );
            }
            let metrics = SpriteVisualMetrics {
                visual_center_x: anim.visual_center_x,
                resting_top_ratio: anim.resting_top_ratio,
                resting_bottom_ratio: anim.resting_bottom_ratio,
                footprint: anim.footprint,
                is_3d_animated: style == SpriteStyle::ThreeD
                    || anim.width > 96
                    || anim.height > 96,
            };
            return (anim.frame_at(elapsed_ms).clone(), metrics);
        }

        if (1..=1025).contains(&species_id) && !self.anim_cache.is_pending_upload(key) {
            let pool = self.ensure_pool(paths);
            pool.request(key);
        }

        let static_sprite = sprites.get(species_id, shiny);
        let visual_cx = static_sprite.visual_center_x();
        let footprint = static_sprite.footprint();
        (
            self.get_static(ctx, sprites, species_id, shiny),
            SpriteVisualMetrics {
                visual_center_x: visual_cx,
                resting_top_ratio: 0.0,
                resting_bottom_ratio: 1.0,
                footprint,
                is_3d_animated: false,
            },
        )
    }

    /// Returns the current animated GIF frame (or bundled static fallback) alongside its
    /// normalized horizontal visual body center (`0.25..=0.75`) so UI anchored under the pet
    /// aligns with the Pokémon's body rather than thin asymmetric tails.
    pub fn get_animated_or_static_with_center(
        &mut self,
        ctx: &egui::Context,
        paths: &AppPaths,
        sprites: &SpriteBank,
        species_id: u16,
        shiny: bool,
        elapsed_ms: u64,
    ) -> (TextureHandle, f32) {
        let (tex, metrics) = self.get_animated_or_static_with_metrics(
            ctx, paths, sprites, species_id, shiny, elapsed_ms,
        );
        (tex, metrics.visual_center_x)
    }

    /// Returns the current animated GIF frame if already uploaded to GPU,
    /// queueing background fetch/decode on the worker pool without blocking the UI thread,
    /// and falling back cleanly to the bundled crisp static pixel sprite.
    pub fn get_animated_or_static(
        &mut self,
        ctx: &egui::Context,
        paths: &AppPaths,
        sprites: &SpriteBank,
        species_id: u16,
        shiny: bool,
        elapsed_ms: u64,
    ) -> TextureHandle {
        self.get_animated_or_static_with_center(ctx, paths, sprites, species_id, shiny, elapsed_ms)
            .0
    }

    /// Returns a crisp `NEAREST` official PokéAPI item sprite texture for any PokéMart item key.
    pub fn get_item(
        &mut self,
        ctx: &egui::Context,
        sprites: &SpriteBank,
        item_key: &str,
    ) -> Option<TextureHandle> {
        if let Some(tex) = self.ball_cache.get(item_key) {
            return Some(tex.clone());
        }
        let asset = sprites.item_sprite(item_key)?;
        let img = sprite_to_color_image(asset, None);
        let handle = ctx.load_texture(
            format!("poke_item_{item_key}"),
            img,
            TextureOptions::NEAREST,
        );
        self.ball_cache.insert(item_key.to_string(), handle.clone());
        Some(handle)
    }

    /// Returns a crisp `NEAREST` official PokéAPI Poké Ball / Great Ball / Ultra Ball texture.
    pub fn get_ball(
        &mut self,
        ctx: &egui::Context,
        sprites: &SpriteBank,
        ball_key: &str,
    ) -> TextureHandle {
        if let Some(tex) = self.get_item(ctx, sprites, ball_key) {
            return tex;
        }
        let asset = sprites.pokeball_for(ball_key);
        let img = sprite_to_color_image(&asset, None);
        let handle = ctx.load_texture(
            format!("poke_ball_{ball_key}"),
            img,
            TextureOptions::NEAREST,
        );
        self.ball_cache.insert(ball_key.to_string(), handle.clone());
        handle
    }

    /// Returns the smooth anti-aliased official Gen IX Scarlet & Violet type badge texture.
    pub fn get_type_badge(
        &mut self,
        ctx: &egui::Context,
        ty: PokemonType,
    ) -> Option<TextureHandle> {
        if let Some(tex) = self.type_badge_cache.get(&ty) {
            return Some(tex.clone());
        }
        let (w, h, rgba) = crate::sprites::decode_type_badge_rgba(ty).ok()?;
        let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
        let opts = TextureOptions {
            magnification: egui::TextureFilter::Linear,
            minification: egui::TextureFilter::Linear,
            mipmap_mode: Some(egui::TextureFilter::Linear),
            ..Default::default()
        };
        let handle = ctx.load_texture(
            format!("poke_type_badge_{}", ty.label().to_ascii_lowercase()),
            img,
            opts,
        );
        self.type_badge_cache.insert(ty, handle.clone());
        Some(handle)
    }

    /// Returns the cached smooth bilinear two-layer radial ground shadow texture
    /// (`[0, 0, 0, alpha]` with a 1px zero-alpha border and clamp-to-edge wrapping).
    pub fn get_ground_shadow(&mut self, ctx: &egui::Context) -> TextureHandle {
        if let Some(tex) = &self.ground_shadow {
            return tex.clone();
        }
        let rgba = build_ground_shadow_rgba(GROUND_SHADOW_TEX_W, GROUND_SHADOW_TEX_H);
        let img = ColorImage::from_rgba_unmultiplied(
            [GROUND_SHADOW_TEX_W, GROUND_SHADOW_TEX_H],
            &rgba,
        );
        let opts = TextureOptions {
            magnification: egui::TextureFilter::Linear,
            minification: egui::TextureFilter::Linear,
            wrap_mode: egui::TextureWrapMode::ClampToEdge,
            mipmap_mode: Some(egui::TextureFilter::Linear),
        };
        let handle = ctx.load_texture("poke_ground_shadow", img, opts);
        self.ground_shadow = Some(handle.clone());
        handle
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PetSizePreset {
    Small,
    Medium,
    Large,
    ExtraLarge,
}

impl PetSizePreset {
    pub fn from_key(key: &str) -> Self {
        match key {
            "small" => Self::Small,
            "large" => Self::Large,
            "xlarge" => Self::ExtraLarge,
            _ => Self::Medium,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Large => "large",
            Self::ExtraLarge => "xlarge",
        }
    }

    pub fn menu_label(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Large => "large",
            Self::ExtraLarge => "extra large",
        }
    }

    pub fn multiplier(self, is_3d: bool) -> f32 {
        match (self, is_3d) {
            (Self::Small, true) => 0.90,
            (Self::Small, false) => 1.125,
            (Self::Medium, true) => 1.25,
            (Self::Medium, false) => 1.56,
            (Self::Large, true) => 1.60,
            (Self::Large, false) => 2.00,
            (Self::ExtraLarge, true) => 2.00,
            (Self::ExtraLarge, false) => 2.50,
        }
    }

    pub fn bounds_px(self) -> (f32, f32) {
        match self {
            Self::Small => (44.0, 135.0),
            Self::Medium => (56.0, 188.0),
            Self::Large => (70.0, 240.0),
            Self::ExtraLarge => (88.0, 300.0),
        }
    }
}

/// Computes an aspect-preserving size inside `max_box` that keeps pixel art clean and un-squished.
pub fn fit_sprite_size(tex: &TextureHandle, max_w: f32, max_h: f32) -> egui::Vec2 {
    let sz = tex.resolution_vec2();
    if sz.x <= 0.0 || sz.y <= 0.0 {
        return egui::vec2(max_w, max_h);
    }
    let scale = (max_w / sz.x).min(max_h / sz.y);
    egui::vec2((sz.x * scale).round().max(1.0), (sz.y * scale).round().max(1.0))
}

/// Computes the floating pet's native-game-scale rendered dimensions from its raw texture size,
/// preserving Showdown 3D / Gen 5 2D relative species scale with a floor for tiny sprites and
/// a smooth C¹ soft-knee ceiling for giant Legendaries.
pub fn pet_native_sprite_size_for_dims(
    native: egui::Vec2,
    pet_size: &str,
    is_3d: bool,
) -> egui::Vec2 {
    let preset = PetSizePreset::from_key(pet_size);
    let (min_px, max_px) = preset.bounds_px();
    if native.x <= 0.0 || native.y <= 0.0 {
        let fallback = ((min_px + max_px) * 0.5).round();
        return egui::vec2(fallback, fallback);
    }
    let mult = preset.multiplier(is_3d);
    let max_dim = native.x.max(native.y);
    let raw_max = max_dim * mult;
    let knee = max_px * 0.85;
    let target_max = if raw_max < min_px {
        min_px
    } else if raw_max <= knee {
        raw_max
    } else {
        let headroom = (max_px - knee).max(1.0);
        let excess = raw_max - knee;
        knee + headroom * (excess / (excess + headroom))
    };
    let scale = target_max / max_dim;
    egui::vec2(
        (native.x * scale).round().max(1.0),
        (native.y * scale).round().max(1.0),
    )
}

pub fn pet_native_sprite_size(
    tex: &TextureHandle,
    pet_size: &str,
    is_3d: bool,
) -> egui::Vec2 {
    pet_native_sprite_size_for_dims(tex.resolution_vec2(), pet_size, is_3d)
}

fn sprite_to_color_image(asset: &SpriteAsset, tint_silhouette: Option<[u8; 4]>) -> ColorImage {
    let w = asset.width.max(1) as usize;
    let h = asset.height.max(1) as usize;
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            if let Some((r, g, b)) = asset.pixel(x, y) {
                let idx = (y * w + x) * 4;
                if let Some([sr, sg, sb, sa]) = tint_silhouette {
                    rgba[idx] = sr;
                    rgba[idx + 1] = sg;
                    rgba[idx + 2] = sb;
                    rgba[idx + 3] = sa;
                } else {
                    rgba[idx] = r;
                    rgba[idx + 1] = g;
                    rgba[idx + 2] = b;
                    rgba[idx + 3] = 255;
                }
            }
        }
    }
    ColorImage::from_rgba_unmultiplied([w, h], &rgba)
}

pub type DecodedGifFrames = (u32, u32, Vec<(Vec<u8>, u32)>);

fn update_opaque_bbox(
    raw: &[u8],
    w: u32,
    min_x: &mut u32,
    min_y: &mut u32,
    max_x: &mut u32,
    max_y: &mut u32,
) {
    let row_bytes = (w as usize) * 4;
    for (y, row) in raw.chunks_exact(row_bytes).enumerate() {
        let y = y as u32;
        for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
            if px[3] > 16 {
                let x = x as u32;
                *min_x = (*min_x).min(x);
                *min_y = (*min_y).min(y);
                *max_x = (*max_x).max(x);
                *max_y = (*max_y).max(y);
            }
        }
    }
}

fn crop_frame_to_rgba(
    raw: &[u8],
    bw: u32,
    bh: u32,
    min_x: u32,
    min_y: u32,
    crop_w: u32,
    crop_h: u32,
) -> Vec<u8> {
    let frame_bytes = (crop_w as usize) * (crop_h as usize) * 4;
    let dst_stride = (crop_w as usize) * 4;
    let src_stride = (bw as usize) * 4;
    let mut rgba = vec![0u8; frame_bytes];
    if min_x < bw {
        let copy_w = crop_w.min(bw - min_x) as usize;
        let copy_bytes = copy_w * 4;
        let src_x_off = (min_x as usize) * 4;
        for y in 0..crop_h {
            let sy = min_y + y;
            if sy >= bh {
                break;
            }
            let src_start = (sy as usize) * src_stride + src_x_off;
            let dst_start = (y as usize) * dst_stride;
            rgba[dst_start..dst_start + copy_bytes]
                .copy_from_slice(&raw[src_start..src_start + copy_bytes]);
        }
    }
    rgba
}

/// Decodes a GIF byte buffer with strict size, dimension, frame-count, and total-decoded-pixel
/// caps checked **before** collecting all frames, then crops every frame to the shared union
/// non-transparent bounding box.
pub fn decode_trimmed_gif_frames_capped(
    bytes: &[u8],
    limits: &GifDecodeLimits,
) -> Result<DecodedGif> {
    if bytes.len() > limits.max_file_bytes {
        bail!(
            "GIF file exceeds maximum size ({} > {} bytes)",
            bytes.len(),
            limits.max_file_bytes
        );
    }
    if !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        bail!("Invalid GIF header");
    }

    let decoder = GifDecoder::new(Cursor::new(bytes))?;
    let (canvas_w, canvas_h) = decoder.dimensions();
    if canvas_w == 0
        || canvas_h == 0
        || canvas_w > limits.max_width
        || canvas_h > limits.max_height
    {
        bail!(
            "GIF dimensions {}x{} exceed limit {}x{}",
            canvas_w,
            canvas_h,
            limits.max_width,
            limits.max_height
        );
    }

    let mut frames = Vec::new();
    let mut total_decoded_pixels = 0u64;
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;

    for frame_res in decoder.into_frames() {
        if frames.len() >= limits.max_frames {
            bail!(
                "GIF frame count exceeds limit ({} frames)",
                limits.max_frames
            );
        }
        let frame = frame_res?;
        let buf = frame.buffer();
        let (w, h) = buf.dimensions();
        if w == 0 || h == 0 || w > limits.max_width || h > limits.max_height {
            bail!(
                "GIF frame dimensions {}x{} exceed limit {}x{}",
                w,
                h,
                limits.max_width,
                limits.max_height
            );
        }
        total_decoded_pixels = total_decoded_pixels.saturating_add((w as u64) * (h as u64));
        if total_decoded_pixels > limits.max_total_decoded_pixels {
            bail!(
                "GIF total decoded pixels ({}) exceed limit ({})",
                total_decoded_pixels,
                limits.max_total_decoded_pixels
            );
        }

        update_opaque_bbox(
            buf.as_raw(),
            w,
            &mut min_x,
            &mut min_y,
            &mut max_x,
            &mut max_y,
        );
        frames.push(frame);
    }

    if frames.is_empty() {
        bail!("GIF has no frames");
    }

    let (fw, fh) = frames[0].buffer().dimensions();
    if min_x > max_x || min_y > max_y {
        min_x = 0;
        min_y = 0;
        max_x = fw.saturating_sub(1);
        max_y = fh.saturating_sub(1);
    }

    let crop_w = (max_x - min_x + 1).max(1);
    let crop_h = (max_y - min_y + 1).max(1);
    let frame_bytes = (crop_w as usize) * (crop_h as usize) * 4;

    let mut out = Vec::with_capacity(frames.len());
    for frame in frames {
        let (num, den) = frame.delay().numer_denom_ms();
        let delay = num.checked_div(den).map_or(90, |ms| ms.clamp(35, 600));
        let buf = frame.buffer();
        let (bw, bh) = buf.dimensions();
        let rgba = crop_frame_to_rgba(buf.as_raw(), bw, bh, min_x, min_y, crop_w, crop_h);
        out.push((rgba, delay));
    }

    let total_rgba_bytes = out.len().saturating_mul(frame_bytes);
    let visual_center_x = rgba_visual_center_x(crop_w, crop_h, &out);
    let (resting_top_ratio, resting_bottom_ratio) =
        rgba_resting_vertical_bounds(crop_w, crop_h, &out);
    let footprint = rgba_footprint(
        crop_w,
        crop_h,
        &out,
        visual_center_x,
        resting_top_ratio,
        resting_bottom_ratio,
    );
    Ok(DecodedGif {
        width: crop_w,
        height: crop_h,
        frames: out,
        total_rgba_bytes,
        visual_center_x,
        resting_top_ratio,
        resting_bottom_ratio,
        footprint,
    })
}

/// Decodes and crops a GIF into `limits`, optionally applying constant-memory adaptive
/// temporal frame-stride decimation (accumulating skipped delays to preserve playback speed)
/// when a legitimate long/large animation (e.g., 30fps Gen 8/9 3D Showdown GIFs with 200–380
/// frames) exceeds `limits` before cropping while staying within `source_limits`.
///
/// When `source_limits` is `None`, enforces `limits` strictly via `decode_trimmed_gif_frames_capped`.
pub fn decode_trimmed_gif_frames_adaptive(
    bytes: &[u8],
    limits: &GifDecodeLimits,
    source_limits: Option<&GifAdaptiveSourceLimits>,
) -> Result<DecodedGif> {
    let Some(src) = source_limits else {
        return decode_trimmed_gif_frames_capped(bytes, limits);
    };

    if bytes.len() > limits.max_file_bytes {
        bail!(
            "GIF file exceeds maximum size ({} > {} bytes)",
            bytes.len(),
            limits.max_file_bytes
        );
    }
    if !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        bail!("Invalid GIF header");
    }
    if limits.max_frames == 0 || limits.max_total_decoded_pixels == 0 {
        bail!("GIF output decode limits are zero");
    }

    let decoder = GifDecoder::new(Cursor::new(bytes))?;
    let (canvas_w, canvas_h) = decoder.dimensions();
    if canvas_w == 0
        || canvas_h == 0
        || canvas_w > limits.max_width
        || canvas_h > limits.max_height
    {
        bail!(
            "GIF dimensions {}x{} exceed limit {}x{}",
            canvas_w,
            canvas_h,
            limits.max_width,
            limits.max_height
        );
    }

    let hard_max_frames = src.max_source_frames.max(limits.max_frames);
    let hard_max_pixels = src.max_source_pixels.max(limits.max_total_decoded_pixels);

    let mut frames = Vec::new();
    let mut adaptive_mode = false;
    let mut total_frames = 0usize;
    let mut total_raw_pixels = 0u64;
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut first_frame_dims = (canvas_w, canvas_h);

    for frame_res in decoder.into_frames() {
        if total_frames >= hard_max_frames {
            bail!(
                "GIF frame count exceeds hard source limit ({} frames)",
                hard_max_frames
            );
        }
        let frame = frame_res?;
        let buf = frame.buffer();
        let (w, h) = buf.dimensions();
        if w == 0 || h == 0 || w > limits.max_width || h > limits.max_height {
            bail!(
                "GIF frame dimensions {}x{} exceed limit {}x{}",
                w,
                h,
                limits.max_width,
                limits.max_height
            );
        }
        if total_frames == 0 {
            first_frame_dims = (w, h);
        }
        total_raw_pixels = total_raw_pixels.saturating_add((w as u64).saturating_mul(h as u64));
        if total_raw_pixels > hard_max_pixels {
            bail!(
                "GIF total source pixels ({}) exceed hard limit ({})",
                total_raw_pixels,
                hard_max_pixels
            );
        }

        update_opaque_bbox(
            buf.as_raw(),
            w,
            &mut min_x,
            &mut min_y,
            &mut max_x,
            &mut max_y,
        );
        total_frames += 1;

        if !adaptive_mode {
            if total_frames > limits.max_frames
                || total_raw_pixels > limits.max_total_decoded_pixels
            {
                adaptive_mode = true;
                frames.clear();
                frames.shrink_to_fit();
            } else {
                frames.push(frame);
            }
        }
    }

    if total_frames == 0 {
        bail!("GIF has no frames");
    }

    let (fw, fh) = first_frame_dims;
    if min_x > max_x || min_y > max_y {
        min_x = 0;
        min_y = 0;
        max_x = fw.saturating_sub(1);
        max_y = fh.saturating_sub(1);
    }

    let crop_w = (max_x - min_x + 1).max(1);
    let crop_h = (max_y - min_y + 1).max(1);
    let crop_px = (crop_w as u64).saturating_mul(crop_h as u64);
    let frame_bytes = (crop_w as usize) * (crop_h as usize) * 4;

    if !adaptive_mode {
        let mut out = Vec::with_capacity(frames.len());
        for frame in frames {
            let (num, den) = frame.delay().numer_denom_ms();
            let delay = num.checked_div(den).map_or(90, |ms| ms.clamp(35, 600));
            let buf = frame.buffer();
            let (bw, bh) = buf.dimensions();
            let rgba = crop_frame_to_rgba(buf.as_raw(), bw, bh, min_x, min_y, crop_w, crop_h);
            out.push((rgba, delay));
        }
        let total_rgba_bytes = out.len().saturating_mul(frame_bytes);
        let visual_center_x = rgba_visual_center_x(crop_w, crop_h, &out);
        let (resting_top_ratio, resting_bottom_ratio) =
            rgba_resting_vertical_bounds(crop_w, crop_h, &out);
        let footprint = rgba_footprint(
            crop_w,
            crop_h,
            &out,
            visual_center_x,
            resting_top_ratio,
            resting_bottom_ratio,
        );
        return Ok(DecodedGif {
            width: crop_w,
            height: crop_h,
            frames: out,
            total_rgba_bytes,
            visual_center_x,
            resting_top_ratio,
            resting_bottom_ratio,
            footprint,
        });
    }

    let max_by_pixels = (limits.max_total_decoded_pixels / crop_px.max(1)) as usize;
    let max_kept = limits.max_frames.min(max_by_pixels);
    if max_kept == 0 {
        bail!(
            "GIF cropped frame {}x{} exceeds output pixel budget ({})",
            crop_w,
            crop_h,
            limits.max_total_decoded_pixels
        );
    }
    let stride = total_frames.div_ceil(max_kept).max(1);
    let expected_kept = total_frames.div_ceil(stride);

    let decoder2 = GifDecoder::new(Cursor::new(bytes))?;
    let mut out: Vec<(Vec<u8>, u32)> = Vec::with_capacity(expected_kept);
    for (idx, frame_res) in decoder2.into_frames().enumerate() {
        let frame = frame_res?;
        let (num, den) = frame.delay().numer_denom_ms();
        if stride == 1 {
            let delay = num.checked_div(den).map_or(90, |ms| ms.clamp(35, 600));
            let buf = frame.buffer();
            let (bw, bh) = buf.dimensions();
            let rgba = crop_frame_to_rgba(buf.as_raw(), bw, bh, min_x, min_y, crop_w, crop_h);
            out.push((rgba, delay));
        } else {
            let raw_delay = num.checked_div(den).map_or(90, |ms| ms.clamp(20, 600));
            if idx % stride == 0 {
                let buf = frame.buffer();
                let (bw, bh) = buf.dimensions();
                let rgba = crop_frame_to_rgba(buf.as_raw(), bw, bh, min_x, min_y, crop_w, crop_h);
                out.push((rgba, raw_delay));
            } else if let Some(last) = out.last_mut() {
                last.1 = last.1.saturating_add(raw_delay);
            }
        }
    }

    if stride > 1 {
        for (_, delay) in &mut out {
            *delay = (*delay).clamp(35, 2000);
        }
    }

    if out.is_empty()
        || out.len() > limits.max_frames
        || (out.len() as u64).saturating_mul(crop_px) > limits.max_total_decoded_pixels
    {
        bail!(
            "Adaptive GIF decimation exceeded output limits ({} frames, {}x{})",
            out.len(),
            crop_w,
            crop_h
        );
    }

    let total_rgba_bytes = out.len().saturating_mul(frame_bytes);
    let visual_center_x = rgba_visual_center_x(crop_w, crop_h, &out);
    let (resting_top_ratio, resting_bottom_ratio) =
        rgba_resting_vertical_bounds(crop_w, crop_h, &out);
    let footprint = rgba_footprint(
        crop_w,
        crop_h,
        &out,
        visual_center_x,
        resting_top_ratio,
        resting_bottom_ratio,
    );
    Ok(DecodedGif {
        width: crop_w,
        height: crop_h,
        frames: out,
        total_rgba_bytes,
        visual_center_x,
        resting_top_ratio,
        resting_bottom_ratio,
        footprint,
    })
}

/// Computes the median visible vertical span `(resting_top_ratio, resting_bottom_ratio)` in
/// `0.0..=1.0` across decoded RGBA GIF frames so floating UI (Hover Card, Speech Bubble, mood
/// indicators, and ground shadow) hugs the Pokémon's resting pose even when occasional wing-flap
/// or jump excursion frames expand the union bounding box.
pub fn rgba_resting_vertical_bounds(
    width: u32,
    height: u32,
    frames: &[(Vec<u8>, u32)],
) -> (f32, f32) {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || frames.is_empty() {
        return (0.0, 1.0);
    }
    let row_bytes = w * 4;
    let sample_step = (frames.len() / 32).max(1);
    let mut tops: Vec<usize> = Vec::new();
    let mut bottoms: Vec<usize> = Vec::new();

    for (rgba, _) in frames.iter().step_by(sample_step) {
        if rgba.len() < row_bytes * h {
            continue;
        }
        let top = (0..h).find(|&y| {
            let row = &rgba[y * row_bytes..(y + 1) * row_bytes];
            row.as_chunks::<4>().0.iter().any(|px| px[3] > 16)
        });
        if let Some(t) = top {
            let bot = (t..h)
                .rev()
                .find(|&y| {
                    let row = &rgba[y * row_bytes..(y + 1) * row_bytes];
                    row.as_chunks::<4>().0.iter().any(|px| px[3] > 16)
                })
                .unwrap_or(t);
            tops.push(t);
            bottoms.push(bot + 1);
        }
    }

    if tops.is_empty() {
        return (0.0, 1.0);
    }
    tops.sort_unstable();
    bottoms.sort_unstable();
    let mid = tops.len() / 2;
    let top_ratio = (tops[mid] as f32 / h as f32).clamp(0.0, 0.75);
    let bot_ratio = (bottoms[mid] as f32 / h as f32).clamp((top_ratio + 0.15).min(1.0), 1.0);
    (top_ratio, bot_ratio)
}

/// Computes the normalized horizontal visual body center (`0.25..=0.75`) of decoded RGBA GIF
/// frames weighted by squared column opacity density so asymmetric tails/flames do not pull
/// the Pokémon off-center relative to pills drawn beneath it.
pub fn rgba_visual_center_x(width: u32, height: u32, frames: &[(Vec<u8>, u32)]) -> f32 {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || frames.is_empty() {
        return 0.5;
    }
    let sample_step = (frames.len() / 8).max(1);
    let mut col_totals = vec![0u64; w];
    let mut sampled = 0u64;
    for (rgba, _) in frames.iter().step_by(sample_step) {
        if rgba.len() < w * h * 4 {
            continue;
        }
        sampled += 1;
        for y in 0..h {
            let row_off = y * w * 4;
            for (x, col_total) in col_totals.iter_mut().enumerate() {
                if rgba[row_off + x * 4 + 3] > 16 {
                    *col_total += 1;
                }
            }
        }
    }
    if sampled == 0 {
        return 0.5;
    }
    let mut weighted_x = 0.0_f64;
    let mut total_weight = 0.0_f64;
    for (x, &count) in col_totals.iter().enumerate() {
        if count > 0 {
            let avg_h = count as f64 / sampled as f64;
            let weight = avg_h * avg_h;
            weighted_x += (x as f64 + 0.5) * weight;
            total_weight += weight;
        }
    }
    if total_weight <= 0.0 {
        0.5
    } else {
        ((weighted_x / total_weight) / w as f64).clamp(0.25, 0.75) as f32
    }
}

/// Computes normalized lower-body footprint metrics (`center_x`, `width_ratio`, `bottom_ratio`)
/// across sampled RGBA GIF frames so ground shadows hug the Pokémon's resting feet instead of
/// stretching across wide wings or drooping tails.
pub fn rgba_footprint(
    width: u32,
    height: u32,
    frames: &[(Vec<u8>, u32)],
    visual_center_x: f32,
    resting_top_ratio: f32,
    resting_bottom_ratio: f32,
) -> SpriteFootprint {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || frames.is_empty() {
        return SpriteFootprint {
            center_x: visual_center_x.clamp(0.20, 0.80),
            width_ratio: 0.52,
            bottom_ratio: resting_bottom_ratio.clamp(0.15, 1.0),
        };
    }

    let rest_top = (resting_top_ratio * h as f32)
        .floor()
        .clamp(0.0, (h - 1) as f32) as usize;
    let rest_bot = (resting_bottom_ratio * h as f32)
        .ceil()
        .clamp((rest_top + 1) as f32, h as f32) as usize;
    let span_h = rest_bot.saturating_sub(rest_top).max(1);
    let band_start =
        (rest_top + ((span_h as f32) * 0.65).floor() as usize).min(rest_bot.saturating_sub(1));

    let sample_step = (frames.len() / 16).max(1);
    let mut lower_cols = vec![0.0_f64; w];
    let mut full_cols = vec![0.0_f64; w];
    let mut sampled = 0usize;
    let row_bytes = w * 4;

    for (rgba, _) in frames.iter().step_by(sample_step) {
        if rgba.len() < row_bytes * h {
            continue;
        }
        sampled += 1;
        for y in rest_top..rest_bot {
            let row_off = y * row_bytes;
            let in_lower = y >= band_start;
            for x in 0..w {
                if rgba[row_off + x * 4 + 3] > 16 {
                    full_cols[x] += 1.0;
                    if in_lower {
                        lower_cols[x] += 1.0;
                    }
                }
            }
        }
    }

    if sampled == 0 {
        return SpriteFootprint {
            center_x: visual_center_x.clamp(0.20, 0.80),
            width_ratio: 0.52,
            bottom_ratio: resting_bottom_ratio.clamp(0.15, 1.0),
        };
    }

    let inv_sampled = 1.0 / sampled as f64;
    for c in &mut lower_cols {
        *c *= inv_sampled;
    }
    for c in &mut full_cols {
        *c *= inv_sampled;
    }

    let (center_x, width_ratio, fx0, fx1) =
        footprint_from_columns(w, &lower_cols, &full_cols, visual_center_x);

    let mut frame_bots = Vec::with_capacity(sampled);
    let mut col_bots = Vec::with_capacity(fx1.saturating_sub(fx0));
    for (rgba, _) in frames.iter().step_by(sample_step) {
        if rgba.len() < row_bytes * h {
            continue;
        }
        col_bots.clear();
        for x in fx0..fx1 {
            if let Some(y) = (rest_top..h)
                .rev()
                .find(|&y| rgba[y * row_bytes + x * 4 + 3] > 16)
            {
                col_bots.push(y + 1);
            }
        }
        if !col_bots.is_empty() {
            col_bots.sort_unstable();
            let idx = (col_bots.len() - 1) * 85 / 100;
            frame_bots.push(col_bots[idx]);
        }
    }

    let rest_bot_clamped = resting_bottom_ratio.clamp(0.15, 1.0);
    let bottom_ratio = if frame_bots.is_empty() {
        rest_bot_clamped
    } else {
        frame_bots.sort_unstable();
        let median_bot = frame_bots[frame_bots.len() / 2] as f32 / h as f32;
        let min_bot =
            (rest_bot_clamped - 0.12).max((resting_top_ratio + 0.15).min(rest_bot_clamped));
        median_bot.clamp(min_bot, rest_bot_clamped)
    };

    SpriteFootprint {
        center_x,
        width_ratio,
        bottom_ratio,
    }
}

pub const GROUND_SHADOW_TEX_W: usize = 128;
pub const GROUND_SHADOW_TEX_H: usize = 64;

/// Builds a smooth two-layer radial elliptical ground shadow RGBA texture (`[0, 0, 0, alpha]`)
/// with a slightly darker contact core right under the feet blending seamlessly into a wide
/// soft penumbra that reaches exact zero alpha inside a 1px transparent border.
pub fn build_ground_shadow_rgba(width: usize, height: usize) -> Vec<u8> {
    let mut rgba = vec![0u8; width * height * 4];
    if width < 4 || height < 4 {
        return rgba;
    }
    let cx = (width as f32 - 1.0) * 0.5;
    let cy = (height as f32 - 1.0) * 0.5;
    let rx = ((width as f32 - 3.0) * 0.5).max(1.0);
    let ry = ((height as f32 - 3.0) * 0.5).max(1.0);

    for y in 0..height {
        let v = (y as f32 - cy) / ry;
        let v2 = v * v;
        for x in 0..width {
            let u = (x as f32 - cx) / rx;
            let r2 = u * u + v2;
            let alpha = if r2 >= 1.0 {
                0u8
            } else {
                let win = (1.0 - r2) * (1.0 - r2);
                let core = (-5.0 * r2).exp();
                let penumbra = (-1.7 * r2).exp();
                let f = win * (0.48 * core + 0.52 * penumbra);
                (f * 255.0).round().clamp(0.0, 255.0) as u8
            };
            rgba[(y * width + x) * 4 + 3] = alpha;
        }
    }
    rgba
}

/// Decodes a GIF byte buffer using the default safety limits and crops every frame to the shared
/// union non-transparent bounding box.
pub fn decode_trimmed_gif_frames(bytes: &[u8]) -> Result<DecodedGifFrames> {
    let decoded = decode_trimmed_gif_frames_capped(bytes, &GifDecodeLimits::default())?;
    Ok((decoded.width, decoded.height, decoded.frames))
}

/// Generates a crisp anti-aliased Poké Ball RGBA icon for the native Menu Bar / System Tray & window icon.
pub fn build_pokeball_rgba(size: u32) -> Vec<u8> {
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let c = (size as f32 - 1.0) * 0.5;
    let r_outer = size as f32 * 0.45;
    let r_border = size as f32 * 0.37;
    let r_btn_outer = size as f32 * 0.16;
    let r_btn_inner = size as f32 * 0.095;
    let band_half = (size as f32 * 0.065).max(1.0);

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - c;
            let dy = y as f32 - c;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist > r_outer {
                continue;
            }
            let idx = ((y * size + x) * 4) as usize;
            let color: [u8; 4] = if dist > r_border {
                // Dark crisp outer rim
                [24, 28, 38, 255]
            } else if dist <= r_btn_inner {
                // Bright center button
                [250, 252, 255, 255]
            } else if dist <= r_btn_outer {
                // Dark center ring
                [24, 28, 38, 255]
            } else if dy.abs() <= band_half {
                // Center horizontal band
                [24, 28, 38, 255]
            } else if dy < 0.0 {
                // Iconic Poké Red top half with subtle highlight
                if dx < -(size as f32) * 0.06 && dy < -(size as f32) * 0.12 {
                    [255, 118, 108, 255]
                } else {
                    [236, 56, 62, 255]
                }
            } else {
                // Clean white bottom half with subtle shading
                if dy > size as f32 * 0.18 {
                    [222, 228, 238, 255]
                } else {
                    [248, 250, 255, 255]
                }
            };
            rgba[idx..idx + 4].copy_from_slice(&color);
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::GifEncoder;
    use image::{Delay, Frame, Rgba, RgbaImage};
    use std::sync::mpsc;
    use tempfile::TempDir;

    fn make_decoded_gif(width: u32, height: u32, num_frames: usize, fill: u8) -> DecodedGif {
        let frame_bytes = (width as usize) * (height as usize) * 4;
        let frames = (0..num_frames)
            .map(|_| (vec![fill; frame_bytes], 80u32))
            .collect::<Vec<_>>();
        DecodedGif {
            width,
            height,
            frames,
            total_rgba_bytes: frame_bytes * num_frames,
            visual_center_x: 0.5,
            resting_top_ratio: 0.0,
            resting_bottom_ratio: 1.0,
            footprint: SpriteFootprint::default(),
        }
    }

    #[test]
    fn audit_cache_limits_disk_reads_and_prioritizes_partner() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("oversize.gif");
        fs::File::create(&file)
            .unwrap()
            .set_len(64 * 1024 * 1024)
            .unwrap();
        assert!(read_cached_gif(&file, 1024).is_err());

        let pool = AnimatedGifPool::new(GifPoolConfig::default_for_dir(dir.path().into()), None);
        let mut cache = AnimatedTextureCache::<usize>::new(MAX_PENDING_BYTES, 1);
        let partner = (25, false);
        for key in [(1, false), (2, false), partner] {
            let gif = make_decoded_gif(128, 128, 128, 1);
            let mut inner = pool.shared.0.lock().unwrap();
            inner.queued_result_bytes += gif.total_rgba_bytes;
            inner
                .results
                .push_back(DecodedGifResult { key, epoch: 1, gif });
        }
        for res in pool.drain_budgeted(8, &[], 0, true) {
            cache.enqueue_decoded(res);
        }
        assert_eq!(cache.pending_bytes(), PREVIEW_PENDING_BYTES);
        assert!(
            pool.drain_budgeted(8, &[], cache.pending_bytes(), true)
                .is_empty()
        );
        let start = Instant::now();
        cache.set_pinned([partner]);
        for res in pool.drain_budgeted(8, &[partner], cache.pending_bytes(), true) {
            cache.enqueue_decoded(res);
        }
        cache.prioritize(&[partner]);
        assert_eq!(cache.pending_bytes(), MAX_PENDING_BYTES);
        assert_eq!(pool.shared.0.lock().unwrap().results.len(), 1);
        cache.pump_uploads(|key, idx, _, _, _| {
            assert_eq!((key, idx), (partner, 0));
            eprintln!(
                "Selected partner to first upload callback {:?}",
                start.elapsed()
            );
            idx
        });
        for id in 1..=256 {
            cache.set_pinned([(id, false)]);
            cache.enqueue_decoded(DecodedGifResult {
                key: (id, false),
                epoch: 1,
                gif: make_decoded_gif(16, 16, 128, 1),
            });
            cache.pump_uploads(|_, idx, _, _, _| idx);
            assert!(cache.pending_bytes() <= MAX_PENDING_BYTES);
        }
    }

    fn encode_rgba_frames_as_gif(frames: Vec<(RgbaImage, u32)>) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut bytes);
            for (img, delay_ms) in frames {
                let frame = Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(delay_ms, 1));
                enc.encode_frame(frame).unwrap();
            }
        }
        bytes
    }

    fn reference_pixel_by_pixel_crop(bytes: &[u8], limits: &GifDecodeLimits) -> DecodedGif {
        let decoder = GifDecoder::new(Cursor::new(bytes)).unwrap();
        let mut frames = Vec::new();
        let mut min_x = u32::MAX;
        let mut min_y = u32::MAX;
        let mut max_x = 0u32;
        let mut max_y = 0u32;
        for frame_res in decoder.into_frames() {
            assert!(frames.len() < limits.max_frames);
            let frame = frame_res.unwrap();
            let buf = frame.buffer();
            let (w, h) = buf.dimensions();
            for y in 0..h {
                for x in 0..w {
                    if buf.get_pixel(x, y)[3] > 16 {
                        min_x = min_x.min(x);
                        min_y = min_y.min(y);
                        max_x = max_x.max(x);
                        max_y = max_y.max(y);
                    }
                }
            }
            frames.push(frame);
        }
        let (fw, fh) = frames[0].buffer().dimensions();
        if min_x > max_x || min_y > max_y {
            min_x = 0;
            min_y = 0;
            max_x = fw.saturating_sub(1);
            max_y = fh.saturating_sub(1);
        }
        let crop_w = (max_x - min_x + 1).max(1);
        let crop_h = (max_y - min_y + 1).max(1);
        let frame_bytes = (crop_w as usize) * (crop_h as usize) * 4;
        let mut out = Vec::with_capacity(frames.len());
        for frame in frames {
            let (num, den) = frame.delay().numer_denom_ms();
            let delay = num.checked_div(den).map_or(90, |ms| ms.clamp(35, 600));
            let buf = frame.buffer();
            let (bw, bh) = buf.dimensions();
            let mut rgba = vec![0u8; frame_bytes];
            for y in 0..crop_h {
                let sy = min_y + y;
                if sy >= bh {
                    continue;
                }
                for x in 0..crop_w {
                    let sx = min_x + x;
                    if sx >= bw {
                        continue;
                    }
                    let p = buf.get_pixel(sx, sy);
                    let idx = ((y * crop_w + x) * 4) as usize;
                    rgba[idx] = p[0];
                    rgba[idx + 1] = p[1];
                    rgba[idx + 2] = p[2];
                    rgba[idx + 3] = p[3];
                }
            }
            out.push((rgba, delay));
        }
        let total_rgba_bytes = out.len() * frame_bytes;
        let visual_center_x = rgba_visual_center_x(crop_w, crop_h, &out);
        let (resting_top_ratio, resting_bottom_ratio) =
            rgba_resting_vertical_bounds(crop_w, crop_h, &out);
        let footprint = rgba_footprint(
            crop_w,
            crop_h,
            &out,
            visual_center_x,
            resting_top_ratio,
            resting_bottom_ratio,
        );
        DecodedGif {
            width: crop_w,
            height: crop_h,
            frames: out,
            total_rgba_bytes,
            visual_center_x,
            resting_top_ratio,
            resting_bottom_ratio,
            footprint,
        }
    }

    #[test]
    fn c5_oversized_unpinned_gif_does_not_livelock_or_mark_evicted() {
        // Default decoded RGBA pixel budget must be <= half the default GPU budget (8 MiB <= 8 MiB).
        const _: () = assert!(DEFAULT_GIF_MAX_TOTAL_PIXELS == 2 * 1024 * 1024);
        const _: () =
            assert!(DEFAULT_GIF_MAX_TOTAL_PIXELS * 4 <= (DEFAULT_ANIM_GPU_BUDGET_BYTES / 2) as u64);

        let tmp = TempDir::new().unwrap();
        let anim_dir = tmp.path().join("animated");
        fs::create_dir_all(&anim_dir).unwrap();

        // 8x8 x 4 frames = 1024 bytes RGBA per sprite on disk.
        let gif_bytes = encode_rgba_frames_as_gif(
            (0..4u8)
                .map(|i| {
                    (
                        RgbaImage::from_pixel(8, 8, Rgba([i * 50, 120, 200, 255])),
                        80,
                    )
                })
                .collect(),
        );
        fs::write(anim_dir.join("25_0.gif"), &gif_bytes).unwrap();
        fs::write(anim_dir.join("150_0.gif"), &gif_bytes).unwrap();

        let mut cfg = GifPoolConfig::default_for_dir(anim_dir);
        cfg.clear_remote_urls();
        cfg.worker_count = 1;
        let mut pool = AnimatedGifPool::new(cfg, None);

        // GPU budget = 1500 bytes: pinned #25 takes 1024 bytes, leaving 476 bytes for unpinned entries.
        let mut cache: AnimatedTextureCache<usize> = AnimatedTextureCache::new(1500, 16);
        let pinned_key = (25, false);
        let big_unpinned_key = (150, false);
        cache.set_pinned([pinned_key]);

        // Load pinned #25 into cache first.
        assert!(pool.request(pinned_key));
        let deadline = Instant::now() + Duration::from_secs(2);
        while !cache.contains(pinned_key) && Instant::now() < deadline {
            for res in pool.drain_results(4) {
                cache.enqueue_decoded(res);
            }
            let evicted = cache.pump_uploads(|_, idx, _, _, _| idx);
            for k in evicted {
                pool.mark_evicted(k);
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(cache.contains(pinned_key));
        assert_eq!(cache.live_bytes(), 1024);

        // Now request unpinned #150 (1024 bytes > remaining unpinned budget 476 bytes).
        assert!(pool.request(big_unpinned_key));
        let deadline = Instant::now() + Duration::from_secs(2);
        while !matches!(
            pool.key_state(big_unpinned_key),
            Some(GifKeyState::Ready { .. })
        ) && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(
            pool.key_state(big_unpinned_key),
            Some(GifKeyState::Ready { .. })
        ));

        let mut uploads = 0usize;
        for res in pool.drain_results(4) {
            cache.enqueue_decoded(res);
        }
        // Oversized unpinned result must be dropped before uploading any frames.
        assert!(!cache.has_pending_uploads());
        let evicted = cache.pump_uploads(|_, idx, _, _, _| {
            uploads += 1;
            idx
        });
        assert_eq!(uploads, 0);
        assert!(evicted.is_empty());
        assert!(!cache.contains(big_unpinned_key));
        assert!(cache.contains(pinned_key));

        // Because mark_evicted was NOT called, subsequent UI frames do not re-queue #150.
        assert!(!pool.request(big_unpinned_key));

        // Multi-tick scenario: an unpinned upload starts fitting, then an already-cached entry
        // becomes pinned between ticks so the remaining unpinned budget drops below rgba_bytes.
        let mut cache2: AnimatedTextureCache<usize> = AnimatedTextureCache::new(1500, 2);
        let unpinned_key = (6, false);
        cache2.enqueue_decoded(DecodedGifResult {
            key: pinned_key,
            epoch: 1,
            gif: make_decoded_gif(8, 8, 4, 2), // 1024 bytes, 4 frames -> 2 ticks at 2/tick
        });
        let _ = cache2.pump_uploads(|_, idx, _, _, _| idx);
        let _ = cache2.pump_uploads(|_, idx, _, _, _| idx);
        assert!(cache2.contains(pinned_key));
        assert_eq!(cache2.pinned_bytes(), 0);

        cache2.enqueue_decoded(DecodedGifResult {
            key: unpinned_key,
            epoch: 1,
            gif: make_decoded_gif(8, 8, 4, 1), // 1024 bytes <= 1500 unpinned budget -> accepted
        });
        assert!(cache2.has_pending_uploads());
        let _ = cache2.pump_uploads(|_, idx, _, _, _| idx); // uploads 2 of 4 frames
        assert!(cache2.is_pending_upload(unpinned_key));

        // Pin #25 between ticks: remaining unpinned budget drops to 1500 - 1024 = 476 < 1024.
        cache2.set_pinned([pinned_key]);
        let mut tick2_uploads = 0usize;
        let evicted2 = cache2.pump_uploads(|_, idx, _, _, _| {
            tick2_uploads += 1;
            idx
        });
        assert_eq!(tick2_uploads, 0);
        assert!(cache2.contains(pinned_key));
        assert!(!cache2.contains(unpinned_key));
        assert!(!cache2.has_pending_uploads());
        assert!(evicted2.is_empty());

        // Direct guard check: evict_to_budget never returns protect_just_inserted.
        let mut cache3: AnimatedTextureCache<usize> = AnimatedTextureCache::new(500, 16);
        cache3.entries.insert(
            unpinned_key,
            AnimatedEntry {
                frames: vec![0],
                delays_ms: vec![80],
                total_ms: 80,
                width: 8,
                height: 8,
                rgba_bytes: 1024,
                visual_center_x: 0.5,
                resting_top_ratio: 0.0,
                resting_bottom_ratio: 1.0,
                footprint: SpriteFootprint::default(),
                last_used_tick: 1,
            },
        );
        cache3.live_bytes = 1024;
        let evicted3 = cache3.evict_to_budget(Some(unpinned_key));
        assert!(!cache3.contains(unpinned_key));
        assert!(
            evicted3.is_empty(),
            "self-evicted key must not be returned for pool.mark_evicted"
        );

        pool.shutdown_detached();
    }

    #[test]
    fn m12_shutdown_detached_and_shutdown_fast_do_not_block_on_stuck_worker() {
        let tmp = TempDir::new().unwrap();
        let anim_dir = tmp.path().join("animated");
        fs::create_dir_all(&anim_dir).unwrap();

        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let entered_tx = Arc::new(Mutex::new(entered_tx));

        let mut cfg = GifPoolConfig::default_for_dir(anim_dir.clone());
        cfg.clear_remote_urls();
        cfg.worker_count = 2;

        let mut pool = AnimatedGifPool::new_with_worker_spawn(cfg, None, move |shared, cfg, done| {
            let release_rx = release_rx.clone();
            let entered_tx = entered_tx.clone();
            gif_worker_loop_with_loader(shared, cfg, done, move |key, _, _| {
                if key == (99, false) {
                    let _ = entered_tx.lock().unwrap().send(());
                    // Simulate a worker stuck in an 8s HTTP socket read.
                    let _ = release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5));
                    bail!("simulated timeout");
                }
                Ok((make_decoded_gif(4, 4, 1, 1), false))
            });
        });

        assert!(pool.request((99, false)));
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker should enter stuck loader");

        // shutdown_detached must wait <=50ms (plus scheduling slack), join idle worker,
        // and detach the stuck worker without blocking for 5 seconds.
        let t0 = Instant::now();
        pool.shutdown_detached();
        let first_elapsed = t0.elapsed();
        assert!(
            first_elapsed < Duration::from_millis(500),
            "shutdown_detached blocked too long on stuck worker: {:?}",
            first_elapsed
        );

        // Second call (e.g. Drop after shutdown_fast) must be an instant no-op.
        let t1 = Instant::now();
        pool.shutdown_detached();
        assert!(
            t1.elapsed() < Duration::from_millis(20),
            "repeated shutdown_detached should not wait again"
        );

        // Release the detached worker so it exits cleanly before test teardown.
        let _ = release_tx.send(());

        // Idle pool shutdown_detached exits promptly and leaves 0 active workers.
        let mut idle_cfg = GifPoolConfig::default_for_dir(anim_dir);
        idle_cfg.clear_remote_urls();
        idle_cfg.worker_count = 2;
        let mut idle_pool = AnimatedGifPool::new(idle_cfg, None);
        let t2 = Instant::now();
        idle_pool.shutdown_detached();
        assert!(t2.elapsed() < Duration::from_millis(200));
        assert_eq!(idle_pool.metrics().active_workers, 0);

        // TextureBank::shutdown_fast works both before and after pool initialization.
        let mut bank = TextureBank::default();
        bank.shutdown_fast();
        let mut bank_cfg = GifPoolConfig::default_for_dir(tmp.path().join("bank_anim"));
        bank_cfg.clear_remote_urls();
        bank_cfg.worker_count = 1;
        bank.pool = Some(AnimatedGifPool::new(bank_cfg, None));
        bank.shutdown_fast();
        assert_eq!(bank.pool.as_ref().unwrap().metrics().active_workers, 0);
    }

    #[test]
    fn m23_clear_bumps_epoch_and_inflight_invalidate_species_range_drops_stale() {
        let tmp = TempDir::new().unwrap();
        let anim_dir = tmp.path().join("animated");
        fs::create_dir_all(&anim_dir).unwrap();

        let gif_bytes = encode_rgba_frames_as_gif(vec![(
            RgbaImage::from_pixel(8, 8, Rgba([10, 200, 30, 255])),
            90,
        )]);
        fs::write(anim_dir.join("25_0.gif"), &gif_bytes).unwrap();

        // Part A: TextureBank::clear advances pack_epoch and synchronizes AnimatedGifPool.
        let mut bank_cfg = GifPoolConfig::default_for_dir(anim_dir.clone());
        bank_cfg.clear_remote_urls();
        bank_cfg.worker_count = 1;
        let mut bank = TextureBank {
            pool: Some(AnimatedGifPool::new(bank_cfg, None)),
            ..TextureBank::default()
        };
        assert!(bank.pool.as_ref().unwrap().request((25, false)));

        let deadline = Instant::now() + Duration::from_secs(2);
        while !matches!(
            bank.pool.as_ref().unwrap().key_state((25, false)),
            Some(GifKeyState::Ready { epoch: 1 })
        ) && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            bank.pool.as_ref().unwrap().key_state((25, false)),
            Some(GifKeyState::Ready { epoch: 1 })
        );

        bank.clear();
        assert_eq!(bank.pack_epoch, 2);
        assert_eq!(bank.anim_cache.epoch, 2);
        assert_eq!(bank.pool.as_ref().unwrap().key_state((25, false)), None);
        assert!(
            bank.pool.as_ref().unwrap().request((25, false)),
            "after TextureBank::clear(), pool must accept re-requesting previously Ready keys"
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while !matches!(
            bank.pool.as_ref().unwrap().key_state((25, false)),
            Some(GifKeyState::Ready { epoch: 2 })
        ) && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            bank.pool.as_ref().unwrap().key_state((25, false)),
            Some(GifKeyState::Ready { epoch: 2 })
        );
        bank.shutdown_fast();

        // Part B: In-flight invalidate_species_range drops stale worker result for in-range key
        // while allowing out-of-range in-flight keys to succeed, and never clobbers a superseding job.
        let (started_tx, started_rx) = mpsc::channel::<(SpriteKey, usize)>();
        let gate_25_v1 = Arc::new((Mutex::new(false), Condvar::new()));
        let gate_25_v2 = Arc::new((Mutex::new(false), Condvar::new()));
        let gate_200 = Arc::new((Mutex::new(false), Condvar::new()));
        let attempt_25 = Arc::new(AtomicU64::new(0));

        let g25_1 = gate_25_v1.clone();
        let g25_2 = gate_25_v2.clone();
        let g200 = gate_200.clone();
        let att25 = attempt_25.clone();
        let stx = Arc::new(Mutex::new(started_tx));

        let mut cfg = GifPoolConfig::default_for_dir(anim_dir);
        cfg.clear_remote_urls();
        cfg.worker_count = 3;

        let mut pool = AnimatedGifPool::new_with_worker_spawn(cfg, None, move |shared, cfg, done| {
            let g25_1 = g25_1.clone();
            let g25_2 = g25_2.clone();
            let g200 = g200.clone();
            let att25 = att25.clone();
            let stx = stx.clone();
            gif_worker_loop_with_loader(shared, cfg, done, move |key, _, _| {
                if key == (25, false) {
                    let n = att25.fetch_add(1, Ordering::SeqCst) as usize + 1;
                    let _ = stx.lock().unwrap().send((key, n));
                    let gate = if n == 1 { &g25_1 } else { &g25_2 };
                    let mut open = gate.0.lock().unwrap();
                    while !*open {
                        open = gate.1.wait(open).unwrap();
                    }
                    Ok((make_decoded_gif(4, 4, 1, n as u8), false))
                } else {
                    let _ = stx.lock().unwrap().send((key, 1));
                    let mut open = g200.0.lock().unwrap();
                    while !*open {
                        open = g200.1.wait(open).unwrap();
                    }
                    Ok((make_decoded_gif(4, 4, 1, 200), false))
                }
            });
        });

        assert!(pool.request((25, false)));
        assert!(pool.request((200, false)));

        let mut started = HashSet::new();
        for _ in 0..2 {
            started.insert(started_rx.recv_timeout(Duration::from_secs(2)).unwrap());
        }
        assert!(started.contains(&((25, false), 1)));
        assert!(started.contains(&((200, false), 1)));

        // Invalidate Gen 1 (1..=151) while (25, false) v1 and (200, false) are both in-flight.
        pool.invalidate_species_range(1, 151);
        assert_eq!(pool.key_state((25, false)), None);
        assert_eq!(
            pool.key_state((200, false)),
            Some(GifKeyState::Loading { epoch: 1 })
        );

        // Immediately re-request (25, false) so v2 starts loading on another worker BEFORE v1 finishes!
        assert!(pool.request((25, false)));
        assert_eq!(
            started_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            ((25, false), 2)
        );
        assert_eq!(
            pool.key_state((25, false)),
            Some(GifKeyState::Loading { epoch: 1 })
        );

        // Release stale v1 FIRST and also release out-of-range (200, false).
        {
            *gate_25_v1.0.lock().unwrap() = true;
            gate_25_v1.1.notify_all();
            *gate_200.0.lock().unwrap() = true;
            gate_200.1.notify_all();
        }

        let deadline = Instant::now() + Duration::from_secs(2);
        while (pool.metrics().total_dropped_stale < 1
            || pool.key_state((200, false)) != Some(GifKeyState::Ready { epoch: 1 }))
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(5));
        }

        assert_eq!(pool.metrics().total_dropped_stale, 1);
        // Stale v1 must NOT clobber v2's Loading state or enqueue a stale result!
        assert_eq!(
            pool.key_state((25, false)),
            Some(GifKeyState::Loading { epoch: 1 })
        );
        let drained = pool.drain_results(8);
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].key, (200, false));
        assert_eq!(drained[0].gif.frames[0].0[0], 200);

        // Now release fresh v2 and verify it completes cleanly as Ready with v2 payload.
        {
            *gate_25_v2.0.lock().unwrap() = true;
            gate_25_v2.1.notify_all();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while pool.key_state((25, false)) != Some(GifKeyState::Ready { epoch: 1 })
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            pool.key_state((25, false)),
            Some(GifKeyState::Ready { epoch: 1 })
        );
        let drained_v2 = pool.drain_results(8);
        assert_eq!(drained_v2.len(), 1);
        assert_eq!(drained_v2[0].key, (25, false));
        assert_eq!(drained_v2[0].gif.frames[0].0[0], 2);

        pool.shutdown_detached();
    }

    #[test]
    fn p11_row_wise_gif_crop_matches_pixel_by_pixel_reference() {
        let limits = GifDecodeLimits::default();

        // Case 1: Offset multi-frame union bbox (x: 3..13 -> 10px, y: 2..10 -> 8px on 16x14 canvas).
        let mut f0 = RgbaImage::from_pixel(16, 14, Rgba([0, 0, 0, 0]));
        for y in 4..10 {
            for x in 3..9 {
                f0.put_pixel(x, y, Rgba([x as u8 * 20, y as u8 * 15, 180, 255]));
            }
        }
        let mut f1 = RgbaImage::from_pixel(16, 14, Rgba([0, 0, 0, 0]));
        for y in 2..8 {
            for x in 5..13 {
                f1.put_pixel(x, y, Rgba([200, x as u8 * 10, y as u8 * 25, 255]));
            }
        }
        let offset_gif = encode_rgba_frames_as_gif(vec![(f0, 60), (f1, 120)]);

        // Case 2: Edge-touching pixels at (0, 0) and (w-1, h-1).
        let mut edge = RgbaImage::from_pixel(10, 8, Rgba([0, 0, 0, 0]));
        edge.put_pixel(0, 0, Rgba([12, 34, 56, 255]));
        edge.put_pixel(9, 7, Rgba([210, 180, 90, 255]));
        let edge_gif = encode_rgba_frames_as_gif(vec![(edge, 100)]);

        // Case 3: Fully transparent GIF (fallback full-canvas bbox).
        let blank = RgbaImage::from_pixel(6, 5, Rgba([0, 0, 0, 0]));
        let blank_gif = encode_rgba_frames_as_gif(vec![(blank, 70)]);

        let offset_actual = decode_trimmed_gif_frames_capped(&offset_gif, &limits).unwrap();
        assert_eq!((offset_actual.width, offset_actual.height), (10, 8));

        for gif in [&offset_gif, &edge_gif, &blank_gif] {
            let actual = decode_trimmed_gif_frames_capped(gif, &limits).unwrap();
            let expected = reference_pixel_by_pixel_crop(gif, &limits);
            assert_eq!(actual.width, expected.width);
            assert_eq!(actual.height, expected.height);
            assert_eq!(actual.total_rgba_bytes, expected.total_rgba_bytes);
            assert_eq!(actual.frames, expected.frames);
        }
    }

    #[test]
    fn adaptive_gif_decimation_handles_long_3d_loops_and_enforces_hard_caps() {
        let output_limits = GifDecodeLimits {
            max_file_bytes: 512 * 1024,
            max_width: 64,
            max_height: 64,
            max_frames: 6,
            max_total_decoded_pixels: 720,
        };
        let src_limits = GifAdaptiveSourceLimits {
            max_source_frames: 24,
            max_source_pixels: 24 * 64 * 64,
        };

        // 1. Fast path (within output_limits): matches strict decode exactly.
        let small_gif = encode_rgba_frames_as_gif(
            (0..3u8)
                .map(|i| (RgbaImage::from_pixel(8, 8, Rgba([i * 60, 80, 120, 255])), 80))
                .collect(),
        );
        let strict = decode_trimmed_gif_frames_capped(&small_gif, &output_limits).unwrap();
        let adaptive_small =
            decode_trimmed_gif_frames_adaptive(&small_gif, &output_limits, Some(&src_limits))
                .unwrap();
        assert_eq!(adaptive_small.frames, strict.frames);

        // 2. Exceeds max_frames (15 frames > 6 at 30ms each = 450ms total):
        //    stride k = ceil(15/6) = 3 -> 5 frames, total duration preserved (5 * 90ms = 450ms).
        let long_gif = encode_rgba_frames_as_gif(
            (0..15u8)
                .map(|i| (RgbaImage::from_pixel(8, 8, Rgba([i * 15, 200, 50, 255])), 30))
                .collect(),
        );
        assert!(decode_trimmed_gif_frames_capped(&long_gif, &output_limits).is_err());
        let dec_long =
            decode_trimmed_gif_frames_adaptive(&long_gif, &output_limits, Some(&src_limits))
                .unwrap();
        assert_eq!((dec_long.width, dec_long.height), (8, 8));
        assert_eq!(dec_long.frames.len(), 5);
        assert!(dec_long.frames.len() <= output_limits.max_frames);
        let total_ms: u32 = dec_long.frames.iter().map(|(_, d)| *d).sum();
        assert_eq!(total_ms, 450);

        // 3. Raw canvas exceeds pixel cap (16x16 x 5 = 1280 > 720), but cropped bbox (4x4 x 5 = 80)
        //    fits comfortably -> stride = 1 keeps ALL 5 cropped frames with zero frame loss!
        let padded_frames: Vec<(RgbaImage, u32)> = (0..5u8)
            .map(|i| {
                let mut img = RgbaImage::from_pixel(16, 16, Rgba([0, 0, 0, 0]));
                for y in 6..10 {
                    for x in 6..10 {
                        img.put_pixel(x, y, Rgba([200, i * 40, 100, 255]));
                    }
                }
                (img, 50)
            })
            .collect();
        let padded_gif = encode_rgba_frames_as_gif(padded_frames);
        assert!(decode_trimmed_gif_frames_capped(&padded_gif, &output_limits).is_err());
        let dec_padded =
            decode_trimmed_gif_frames_adaptive(&padded_gif, &output_limits, Some(&src_limits))
                .unwrap();
        assert_eq!((dec_padded.width, dec_padded.height), (4, 4));
        assert_eq!(dec_padded.frames.len(), 5);

        // 4. Cropped pixels still exceed budget (12x12 = 144 px/f, 12 frames = 1728 > 720):
        //    max_by_pixels = 720 / 144 = 5 -> stride = ceil(12/5) = 3 -> 4 frames (576 <= 720).
        let big_opaque_gif = encode_rgba_frames_as_gif(
            (0..12u8)
                .map(|i| (RgbaImage::from_pixel(12, 12, Rgba([100, i * 20, 240, 255])), 40))
                .collect(),
        );
        let dec_big =
            decode_trimmed_gif_frames_adaptive(&big_opaque_gif, &output_limits, Some(&src_limits))
                .unwrap();
        assert_eq!((dec_big.width, dec_big.height), (12, 12));
        assert_eq!(dec_big.frames.len(), 4);
        assert!((dec_big.frames.len() as u64) * 144 <= output_limits.max_total_decoded_pixels);
        let big_total_ms: u32 = dec_big.frames.iter().map(|(_, d)| *d).sum();
        assert_eq!(big_total_ms, 480);

        // 5. Hard DoS source caps still reject abusive inputs (> max_source_frames).
        let bomb_gif = encode_rgba_frames_as_gif(
            (0..26u8)
                .map(|_| (RgbaImage::from_pixel(4, 4, Rgba([1, 2, 3, 255])), 40))
                .collect(),
        );
        assert!(
            decode_trimmed_gif_frames_adaptive(&bomb_gif, &output_limits, Some(&src_limits))
                .is_err()
        );
    }

    #[test]
    fn texture_bank_sprite_style_switch_and_clear_animated_cache_isolate_dirs() {
        let tmp = TempDir::new().unwrap();
        let paths = AppPaths {
            config_dir: tmp.path().join("cfg"),
            config_file: tmp.path().join("cfg").join("config.toml"),
            data_dir: tmp.path().join("data"),
            db_file: tmp.path().join("data").join("save.db"),
            packs_dir: tmp.path().join("data").join("packs"),
            runtime_dir: tmp.path().join("data").join("runtime"),
        };
        let dir_3d = pet::animated_gif_cache_dir_for_style(&paths, SpriteStyle::ThreeD);
        let dir_2d = pet::animated_gif_cache_dir_for_style(&paths, SpriteStyle::TwoD);
        assert_ne!(dir_3d, dir_2d);
        fs::create_dir_all(&dir_3d).unwrap();
        fs::create_dir_all(&dir_2d).unwrap();

        let gif_3d = encode_rgba_frames_as_gif(vec![(
            RgbaImage::from_pixel(6, 6, Rgba([220, 40, 40, 255])),
            80,
        )]);
        let gif_2d = encode_rgba_frames_as_gif(vec![(
            RgbaImage::from_pixel(6, 6, Rgba([40, 60, 220, 255])),
            80,
        )]);
        fs::write(dir_3d.join("25_0.gif"), &gif_3d).unwrap();
        fs::write(dir_2d.join("25_0.gif"), &gif_2d).unwrap();

        let mut bank = TextureBank::default();
        assert_eq!(bank.sprite_style(), SpriteStyle::ThreeD);
        assert!(!bank.set_sprite_style(SpriteStyle::ThreeD));
        assert_eq!(bank.pack_epoch, 1);

        // Request under default 3D mode -> reads red 3D GIF from sprites/animated_3d/
        assert!(bank.ensure_pool(&paths).request((25, false)));
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut res_3d = Vec::new();
        while res_3d.is_empty() && Instant::now() < deadline {
            res_3d = bank.pool.as_ref().unwrap().drain_results(4);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(res_3d.len(), 1);
        assert_eq!(res_3d[0].gif.frames[0].0[0], 220);

        // Switch to 2D -> bumps epoch, drops 3D pool, reads blue 2D GIF from sprites/animated/
        assert!(bank.set_sprite_style(SpriteStyle::TwoD));
        assert_eq!(bank.sprite_style(), SpriteStyle::TwoD);
        assert_eq!(bank.pack_epoch, 2);
        assert!(bank.pool.is_none());

        assert!(bank.ensure_pool(&paths).request((25, false)));
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut res_2d = Vec::new();
        while res_2d.is_empty() && Instant::now() < deadline {
            res_2d = bank.pool.as_ref().unwrap().drain_results(4);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(res_2d.len(), 1);
        assert_eq!(res_2d[0].gif.frames[0].0[2], 220);

        // Clear GIF cache deletes both 3D & 2D cached files and tears down pool cleanly.
        let removed = bank.clear_animated_cache(&paths).unwrap();
        assert_eq!(removed, 2);
        assert!(bank.pool.is_none());
        assert_eq!(bank.pack_epoch, 3);
        assert!(!dir_3d.join("25_0.gif").exists());
        assert!(!dir_2d.join("25_0.gif").exists());
        assert_eq!(bank.clear_animated_cache(&paths).unwrap(), 0);
    }

    #[test]
    fn pet_native_sprite_size_preserves_hierarchy_presets_and_soft_clamps() {
        // 3D Large: tiny Aron -> Lairon -> Charizard -> Giant Legendary
        let aron = pet_native_sprite_size_for_dims(egui::vec2(38.0, 36.0), "large", true);
        let lairon = pet_native_sprite_size_for_dims(egui::vec2(70.0, 56.0), "large", true);
        let charizard = pet_native_sprite_size_for_dims(egui::vec2(120.0, 115.0), "large", true);
        let rayquaza = pet_native_sprite_size_for_dims(egui::vec2(180.0, 170.0), "large", true);
        let eternatus = pet_native_sprite_size_for_dims(egui::vec2(230.0, 210.0), "large", true);

        assert_eq!(aron.x.max(aron.y), 70.0, "tiny sprites clamp to Large floor");
        assert_eq!(lairon, egui::vec2(112.0, 90.0));
        assert_eq!(charizard, egui::vec2(192.0, 184.0));
        assert!(lairon.x > aron.x);
        assert!(charizard.x > lairon.x * 1.5);
        assert!(rayquaza.x > charizard.x && rayquaza.x <= 240.0);
        assert!(
            eternatus.x >= rayquaza.x && eternatus.x <= 240.0,
            "soft-knee ceiling stays monotonic and bounded at 240px"
        );

        // 2D Large uses exact 2.0x integer multiple across normal sprite range (35..96px)
        let lairon_2d = pet_native_sprite_size_for_dims(egui::vec2(58.0, 49.0), "large", false);
        let charizard_2d = pet_native_sprite_size_for_dims(egui::vec2(74.0, 80.0), "large", false);
        assert_eq!(lairon_2d, egui::vec2(116.0, 98.0));
        assert_eq!(charizard_2d, egui::vec2(148.0, 160.0));

        // All 4 presets scale strictly monotonically
        let s = pet_native_sprite_size_for_dims(egui::vec2(100.0, 90.0), "small", true);
        let m = pet_native_sprite_size_for_dims(egui::vec2(100.0, 90.0), "medium", true);
        let l = pet_native_sprite_size_for_dims(egui::vec2(100.0, 90.0), "large", true);
        let xl = pet_native_sprite_size_for_dims(egui::vec2(100.0, 90.0), "xlarge", true);
        assert!(s.x < m.x && m.x < l.x && l.x < xl.x);
        let giant_xl = pet_native_sprite_size_for_dims(egui::vec2(240.0, 240.0), "xlarge", true);
        assert!(giant_xl.x <= 300.0 && giant_xl.x > 250.0);
    }

    #[test]
    fn rgba_resting_vertical_bounds_ignores_brief_excursion_frames() {
        let w = 10u32;
        let h = 100u32;
        let make_frame = |y0: u32, y1: u32| -> (Vec<u8>, u32) {
            let mut rgba = vec![0u8; (w * h * 4) as usize];
            for y in y0..y1 {
                let idx = ((y * w + 5) * 4) as usize;
                rgba[idx] = 255;
                rgba[idx + 3] = 255;
            }
            (rgba, 80)
        };
        // 1 wing-flap excursion frame reaching y=0..100, plus 7 resting frames at y=20..95
        let mut frames = vec![make_frame(0, 100)];
        for _ in 0..7 {
            frames.push(make_frame(20, 95));
        }
        let (top, bot) = rgba_resting_vertical_bounds(w, h, &frames);
        assert!((top - 0.20).abs() < 1e-4, "expected 0.20, got {top}");
        assert!((bot - 0.95).abs() < 1e-4, "expected 0.95, got {bot}");
    }

    #[test]
    fn ground_shadow_texture_is_smooth_black_radial_with_zero_border() {
        let w = GROUND_SHADOW_TEX_W;
        let h = GROUND_SHADOW_TEX_H;
        let rgba = build_ground_shadow_rgba(w, h);
        assert_eq!(rgba.len(), w * h * 4);

        // RGB must be pure black everywhere so bilinear filtering never causes color fringing.
        for px in rgba.as_chunks::<4>().0 {
            assert_eq!(&px[0..3], &[0, 0, 0]);
        }

        // All four outer 1px borders must be strictly zero alpha (no hard box/bleed edges).
        let alpha_at = |x: usize, y: usize| rgba[(y * w + x) * 4 + 3];
        for x in 0..w {
            assert_eq!(alpha_at(x, 0), 0);
            assert_eq!(alpha_at(x, h - 1), 0);
        }
        for y in 0..h {
            assert_eq!(alpha_at(0, y), 0);
            assert_eq!(alpha_at(w - 1, y), 0);
        }

        // Center peaks at ~255 and decays monotonically outward to 0.
        let center_a = alpha_at(w / 2, h / 2);
        let mid_a = alpha_at(w / 2 + w / 5, h / 2);
        let outer_a = alpha_at(w / 2 + w * 2 / 5, h / 2);
        assert!(center_a >= 250, "expected peak near 255, got {center_a}");
        assert!(center_a > mid_a && mid_a > outer_a && outer_a > 0);
        assert_eq!(alpha_at(w - 1, h / 2), 0);
    }

    #[test]
    fn rgba_footprint_focuses_on_torso_and_feet_ignoring_thin_tail_and_wingtip() {
        // 100x80 sprite: thick body/legs in x=25..55, y=0..76; thin tail in x=60..98, y=74..80;
        // thin wingtip in x=2..12, y=68..74.
        let w = 100u32;
        let h = 80u32;
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        let mut paint = |x0: u32, x1: u32, y0: u32, y1: u32| {
            for y in y0..y1 {
                for x in x0..x1 {
                    let idx = ((y * w + x) * 4) as usize;
                    rgba[idx] = 240;
                    rgba[idx + 3] = 255;
                }
            }
        };
        paint(25, 55, 0, 76); // main body & legs/feet ending at y=76 (ratio 0.95)
        paint(60, 98, 74, 80); // thin drooping tail reaching y=80 (ratio 1.00)
        paint(2, 12, 68, 74); // thin wingtip on far left

        let frames = vec![(rgba, 80u32)];
        let vcx = rgba_visual_center_x(w, h, &frames);
        let (rtop, rbot) = rgba_resting_vertical_bounds(w, h, &frames);
        let fp = rgba_footprint(w, h, &frames, vcx, rtop, rbot);

        assert!(
            (fp.center_x - 0.40).abs() < 0.05,
            "footprint center should hug torso/feet (~0.40), got {}",
            fp.center_x
        );
        assert!(
            fp.width_ratio < 0.42,
            "footprint width should ignore wingtip + long tail (<0.42), got {}",
            fp.width_ratio
        );
        assert!(
            (fp.bottom_ratio - 0.95).abs() < 0.03,
            "footprint baseline should match feet (0.95) instead of drooping tail (1.0), got {}",
            fp.bottom_ratio
        );
    }
}
