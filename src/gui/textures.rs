use crate::config::AppPaths;
use crate::pet;
use crate::sprites::{SpriteAsset, SpriteBank};
use anyhow::{Result, bail};
use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use image::codecs::gif::GifDecoder;
use image::{AnimationDecoder, ImageDecoder};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub type SpriteKey = (u16, bool);
pub type WakeupCallback = Arc<dyn Fn() + Send + Sync>;

pub const DEFAULT_GIF_MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_GIF_MAX_WIDTH: u32 = 256;
pub const DEFAULT_GIF_MAX_HEIGHT: u32 = 256;
pub const DEFAULT_GIF_MAX_FRAMES: usize = 200;
pub const DEFAULT_GIF_MAX_TOTAL_PIXELS: u64 = 200 * 160 * 160;

pub const DEFAULT_ANIM_GPU_BUDGET_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_UPLOAD_FRAMES_PER_TICK: usize = 16;
pub const DEFAULT_STATIC_CACHE_MAX_ENTRIES: usize = 256;
pub const DEFAULT_SILHOUETTE_CACHE_MAX_ENTRIES: usize = 256;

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

#[derive(Debug, Clone)]
pub struct DecodedGif {
    pub width: u32,
    pub height: u32,
    pub frames: Vec<(Vec<u8>, u32)>,
    pub total_rgba_bytes: usize,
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
    /// PokeAPI Gen 5 official 2D animated GIF base URLs (used for #0001-#0649).
    pub base_urls: Vec<String>,
    /// Showdown 2D Gen 5-style animated pixel GIF base URLs (primary for #0650-#1025).
    pub showdown_2d_base_urls: Vec<String>,
    /// Showdown 3D animated GIF base URLs (fallback for #0650-#1025 when 2D GIF is unavailable).
    pub showdown_3d_base_urls: Vec<String>,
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
}

impl GifPoolConfig {
    pub fn default_for_dir(animated_dir: PathBuf) -> Self {
        Self {
            animated_dir,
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
            species_slugs: Arc::new(HashMap::new()),
            worker_count: 2,
            max_pending_requests: 32,
            max_result_entries: 16,
            max_result_bytes: 8 * 1024 * 1024,
            request_timeout: Duration::from_secs(8),
            base_retry_cooldown: Duration::from_secs(2),
            max_retry_cooldown: Duration::from_secs(60),
            decode_limits: GifDecodeLimits::default(),
        }
    }
}

/// Builds the ordered on-demand animated GIF candidate URLs for `(species_id, shiny)`:
/// - `#0001-#0649` (Gen 1–5): official PokeAPI Gen 5 2D pixel GIFs (`{base}/{shiny/}{id}.gif`).
/// - `#0650-#1025` (Gen 6–9): Showdown `gen5ani` 2D pixel GIFs, falling back to Showdown `ani` 3D GIFs
///   (`{base}{-shiny}/{slug}.gif`).
pub fn animated_gif_candidate_urls(
    species_id: u16,
    shiny: bool,
    config: &GifPoolConfig,
) -> Vec<String> {
    let mut urls = Vec::new();
    if (1..=649).contains(&species_id) {
        let sub = if shiny { "shiny/" } else { "" };
        for base in &config.base_urls {
            let trimmed = base.trim_end_matches('/');
            urls.push(format!("{trimmed}/{sub}{species_id}.gif"));
        }
    } else if (650..=1025).contains(&species_id)
        && let Some(slug) = config.species_slugs.get(&species_id)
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
    states: HashMap<SpriteKey, GifKeyState>,
    failure_counts: HashMap<SpriteKey, u32>,
    pending_queue: VecDeque<(SpriteKey, u64)>,
    results: VecDeque<DecodedGifResult>,
    queued_result_bytes: usize,
    peak_queued_result_bytes: usize,
    active_workers: usize,
    peak_workers: usize,
    total_fetches: u64,
    total_failures: u64,
    total_dropped_stale: u64,
    wakeup: Option<WakeupCallback>,
}

/// Bounded worker pool that keeps all animated GIF disk I/O, HTTP downloads, validation,
/// decoding, and bounding-box trimming completely off the UI thread.
pub struct AnimatedGifPool {
    shared: Arc<(Mutex<PoolInner>, Condvar)>,
    config: Arc<GifPoolConfig>,
    workers: Vec<JoinHandle<()>>,
}

impl AnimatedGifPool {
    pub fn new(config: GifPoolConfig, wakeup: Option<WakeupCallback>) -> Self {
        let worker_count = config.worker_count.max(1);
        let config = Arc::new(config);
        let shared = Arc::new((
            Mutex::new(PoolInner {
                epoch: 1,
                shutdown: false,
                states: HashMap::new(),
                failure_counts: HashMap::new(),
                pending_queue: VecDeque::new(),
                results: VecDeque::new(),
                queued_result_bytes: 0,
                peak_queued_result_bytes: 0,
                active_workers: 0,
                peak_workers: 0,
                total_fetches: 0,
                total_failures: 0,
                total_dropped_stale: 0,
                wakeup,
            }),
            Condvar::new(),
        ));

        let mut workers = Vec::with_capacity(worker_count);
        for idx in 0..worker_count {
            let shared_c = shared.clone();
            let cfg_c = config.clone();
            if let Ok(handle) = thread::Builder::new()
                .name(format!("poke-gif-worker-{idx}"))
                .spawn(move || gif_worker_loop(shared_c, cfg_c))
            {
                workers.push(handle);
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
            if let Some((evicted_key, evicted_epoch)) = inner.pending_queue.pop_front()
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
        inner.pending_queue.push_back((key, cur_epoch));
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
            inner.states.clear();
            inner.failure_counts.clear();
            cvar.notify_all();
        }
    }

    /// Pops up to `max_items` decoded results ready for incremental GPU upload.
    pub fn drain_results(&self, max_items: usize) -> Vec<DecodedGifResult> {
        let (lock, cvar) = &*self.shared;
        let Ok(mut inner) = lock.lock() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let cur_epoch = inner.epoch;
        while out.len() < max_items {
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
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for AnimatedGifPool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct WorkerInFlightGuard {
    shared: Arc<(Mutex<PoolInner>, Condvar)>,
    key: SpriteKey,
    epoch: u64,
    completed: bool,
}

impl Drop for WorkerInFlightGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut inner) = lock.lock() {
            inner.active_workers = inner.active_workers.saturating_sub(1);
            if !self.completed
                && matches!(
                    inner.states.get(&self.key),
                    Some(GifKeyState::Loading { epoch }) if *epoch == self.epoch
                )
            {
                inner.states.remove(&self.key);
            }
            cvar.notify_all();
        }
    }
}

fn gif_worker_loop(shared: Arc<(Mutex<PoolInner>, Condvar)>, config: Arc<GifPoolConfig>) {
    let (lock, cvar) = &*shared;

    loop {
        let (key, job_epoch) = {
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
                    inner
                        .states
                        .insert(key, GifKeyState::Loading { epoch: job_epoch });
                    inner.active_workers += 1;
                    inner.peak_workers = inner.peak_workers.max(inner.active_workers);
                    break (key, job_epoch);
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
            completed: false,
        };

        let result = load_or_fetch_validated_gif(key, &config, || {
            lock.lock()
                .map(|inner| inner.shutdown || inner.epoch != job_epoch)
                .unwrap_or(true)
        });

        match result {
            Ok((gif, fetched_from_network)) => {
                let Ok(mut inner) = lock.lock() else {
                    return;
                };
                inner.failure_counts.remove(&key);
                if fetched_from_network {
                    inner.total_fetches += 1;
                }
                // Wait for space in bounded result queue (unblocking immediately on shutdown or epoch bump).
                while !inner.shutdown
                    && inner.epoch == job_epoch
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
                if inner.shutdown || inner.epoch != job_epoch {
                    inner.total_dropped_stale += 1;
                    if matches!(
                        inner.states.get(&key),
                        Some(GifKeyState::Loading { epoch }) if *epoch == job_epoch
                    ) {
                        inner.states.remove(&key);
                    }
                    guard.completed = true;
                    continue;
                }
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
                if inner.shutdown || inner.epoch != job_epoch {
                    inner.total_dropped_stale += 1;
                    if matches!(
                        inner.states.get(&key),
                        Some(GifKeyState::Loading { epoch }) if *epoch == job_epoch
                    ) {
                        inner.states.remove(&key);
                    }
                    guard.completed = true;
                    continue;
                }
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

fn load_or_fetch_validated_gif<F>(
    key: SpriteKey,
    config: &GifPoolConfig,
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
    if let Ok(bytes) = fs::read(&dest)
        && let Ok(decoded) = decode_trimmed_gif_frames_capped(&bytes, &config.decode_limits)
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
        let resp = match ureq::get(url)
            .set("User-Agent", "poke-cli-wrapper/0.3")
            .timeout(config.request_timeout)
            .call()
        {
            Ok(r) => r,
            Err(e) => {
                last_err = anyhow::anyhow!("HTTP request failed: {e}");
                continue;
            }
        };

        let mut buf = Vec::new();
        if let Err(e) = resp.into_reader().take(max_read).read_to_end(&mut buf) {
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
        let decoded = match decode_trimmed_gif_frames_capped(&buf, &config.decode_limits) {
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

    pub fn enqueue_decoded(&mut self, res: DecodedGifResult) {
        if res.epoch != self.epoch || res.gif.frames.is_empty() {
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
                evicted.push(victim_key);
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
    anim_cache: AnimatedTextureCache<TextureHandle>,
    pool: Option<AnimatedGifPool>,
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
            anim_cache: AnimatedTextureCache::new(
                DEFAULT_ANIM_GPU_BUDGET_BYTES,
                DEFAULT_UPLOAD_FRAMES_PER_TICK,
            ),
            pool: None,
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

    /// Registers National Dex ID -> Showdown sprite slug mappings used for Gen 6–9 animated GIFs.
    pub fn set_species_slugs(&mut self, slugs: HashMap<u16, String>) {
        self.species_slugs = Arc::new(slugs);
    }

    fn ensure_pool(&mut self, paths: &AppPaths) -> &AnimatedGifPool {
        if self.pool.is_none() {
            let mut cfg = GifPoolConfig::default_for_dir(pet::animated_gif_cache_dir(paths));
            cfg.species_slugs = Arc::clone(&self.species_slugs);
            let pool = AnimatedGifPool::new(cfg, self.wakeup.clone());
            if self.pack_epoch > 1 {
                pool.bump_epoch(self.pack_epoch);
            }
            self.pool = Some(pool);
        }
        self.pool.as_ref().expect("pool initialized")
    }

    /// Runs once at the beginning of each UI frame: updates pinned species (active partner +
    /// ceremony), drains newly decoded animations from the worker pool, uploads within the
    /// per-frame GPU budget, and notifies the pool about any LRU-evicted keys.
    pub fn begin_frame(&mut self, ctx: &egui::Context, pinned: &[SpriteKey]) {
        self.frame_min_anim_delay_ms = None;
        self.anim_cache.set_pinned(pinned.iter().copied());

        if let Some(ref pool) = self.pool {
            for decoded in pool.drain_results(8) {
                self.anim_cache.enqueue_decoded(decoded);
            }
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
        self.anim_cache.reset_epoch(self.pack_epoch);
        if let Some(ref pool) = self.pool {
            pool.bump_epoch(self.pack_epoch);
        }
    }

    pub fn clear(&mut self) {
        self.static_cache.clear();
        self.silhouette_cache.clear();
        self.ball_cache.clear();
        self.anim_cache.clear();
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
        let key = (species_id, shiny);
        if let Some(anim) = self.anim_cache.get_mut_touch(key) {
            if let Some(next_ms) = anim.ms_until_next_frame(elapsed_ms) {
                self.frame_min_anim_delay_ms = Some(
                    self.frame_min_anim_delay_ms
                        .map_or(next_ms, |cur| cur.min(next_ms)),
                );
            }
            return anim.frame_at(elapsed_ms).clone();
        }

        if (1..=1025).contains(&species_id) && !self.anim_cache.is_pending_upload(key) {
            let pool = self.ensure_pool(paths);
            pool.request(key);
        }

        self.get_static(ctx, sprites, species_id, shiny)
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
}

/// Computes an aspect-preserving size inside `max_box` that keeps pixel art clean and un-squished.
pub fn fit_sprite_size(tex: &TextureHandle, max_w: f32, max_h: f32) -> egui::Vec2 {
    let sz = tex.size_vec2();
    if sz.x <= 0.0 || sz.y <= 0.0 {
        return egui::vec2(max_w, max_h);
    }
    let scale = (max_w / sz.x).min(max_h / sz.y);
    egui::vec2((sz.x * scale).round().max(1.0), (sz.y * scale).round().max(1.0))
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

    let total_rgba_bytes = out.len().saturating_mul(frame_bytes);
    Ok(DecodedGif {
        width: crop_w,
        height: crop_h,
        frames: out,
        total_rgba_bytes,
    })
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
