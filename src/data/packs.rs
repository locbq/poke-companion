use crate::data::species::{EvolutionRule, EvolutionTrigger, PokemonType, Species};
use crate::sprites::{SpriteAsset, SpriteBank, decode_sprite_pack, encode_sprite_pack};
use anyhow::{Context, Result, anyhow, bail};
use image::imageops::FilterType;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub struct GenerationInfo {
    pub gen_num: u8,
    pub region: &'static str,
    pub start_id: u16,
    pub end_id: u16,
    pub bundled: bool,
}

pub const GENERATIONS: &[GenerationInfo] = &[
    GenerationInfo {
        gen_num: 1,
        region: "Kanto",
        start_id: 1,
        end_id: 151,
        bundled: true,
    },
    GenerationInfo {
        gen_num: 2,
        region: "Johto",
        start_id: 152,
        end_id: 251,
        bundled: false,
    },
    GenerationInfo {
        gen_num: 3,
        region: "Hoenn",
        start_id: 252,
        end_id: 386,
        bundled: false,
    },
    GenerationInfo {
        gen_num: 4,
        region: "Sinnoh",
        start_id: 387,
        end_id: 493,
        bundled: false,
    },
    GenerationInfo {
        gen_num: 5,
        region: "Unova",
        start_id: 494,
        end_id: 649,
        bundled: false,
    },
    GenerationInfo {
        gen_num: 6,
        region: "Kalos",
        start_id: 650,
        end_id: 721,
        bundled: false,
    },
    GenerationInfo {
        gen_num: 7,
        region: "Alola",
        start_id: 722,
        end_id: 809,
        bundled: false,
    },
    GenerationInfo {
        gen_num: 8,
        region: "Galar",
        start_id: 810,
        end_id: 905,
        bundled: false,
    },
    GenerationInfo {
        gen_num: 9,
        region: "Paldea",
        start_id: 906,
        end_id: 1025,
        bundled: false,
    },
];

/// Atomic per-generation manifest selecting an immutable versioned `(pokedex, sprites)` pair
/// while preserving the last-known-good pair for crash/interruption resilience.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackManifest {
    pub gen_num: u8,
    pub version: u64,
    pub pokedex_file: String,
    pub sprites_file: String,
    #[serde(default)]
    pub reset_token: u64,
    #[serde(default)]
    pub prev_pokedex_file: Option<String>,
    #[serde(default)]
    pub prev_sprites_file: Option<String>,
    #[serde(default)]
    pub missing_variants: Vec<(u16, bool)>,
}

/// Configurable options for bounded pack downloads & repairs (supports local HTTP fixtures & cancellation).
#[derive(Debug, Clone)]
pub struct PackFetchOptions {
    pub api_base_url: String,
    pub sprite_base_urls: Option<Vec<String>>,
    pub species_ids_override: Option<Vec<u16>>,
    pub workers: usize,
    pub per_request_timeout: Duration,
    pub retry_budget: Duration,
    pub cancel: Option<Arc<AtomicBool>>,
    pub fail_before_manifest_swap: bool,
}

impl Default for PackFetchOptions {
    fn default() -> Self {
        Self {
            api_base_url: "https://pokeapi.co/api/v2".to_string(),
            sprite_base_urls: None,
            species_ids_override: None,
            workers: 4,
            per_request_timeout: Duration::from_secs(15),
            retry_budget: Duration::from_secs(45),
            cancel: None,
            fail_before_manifest_swap: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PackFetchReport {
    pub version: u64,
    pub pokedex_bytes: usize,
    pub sprites_bytes: usize,
    pub recovered_sprites: usize,
    pub permanent_missing: usize,
}

static ATOMIC_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn gen_info(gen_num: u8) -> Option<&'static GenerationInfo> {
    GENERATIONS.iter().find(|g| g.gen_num == gen_num)
}

/// Legacy pokedex path (`gen{N}_pokedex.json`), still supported for migration and backward compatibility.
pub fn pack_json_path(packs_dir: &Path, gen_num: u8) -> PathBuf {
    packs_dir.join(format!("gen{gen_num}_pokedex.json"))
}

/// Legacy sprites path (`gen{N}_sprites.bin`), still supported for migration and backward compatibility.
pub fn pack_sprites_path(packs_dir: &Path, gen_num: u8) -> PathBuf {
    packs_dir.join(format!("gen{gen_num}_sprites.bin"))
}

pub fn pack_manifest_path(packs_dir: &Path, gen_num: u8) -> PathBuf {
    packs_dir.join(format!("gen{gen_num}_manifest.json"))
}

pub fn pack_lock_path(packs_dir: &Path, gen_num: u8) -> PathBuf {
    packs_dir.join(format!("gen{gen_num}.lock"))
}

pub fn pack_reset_token_path(packs_dir: &Path) -> PathBuf {
    packs_dir.join("packs_reset_token.txt")
}

/// Reads the monotonic pack reset generation token (0 if never reset).
pub fn read_pack_reset_token(packs_dir: &Path) -> u64 {
    fs::read_to_string(pack_reset_token_path(packs_dir))
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

/// Atomically increments the pack reset generation token so in-flight workers cannot commit stale packs.
pub fn bump_pack_reset_token(packs_dir: &Path) -> Result<u64> {
    fs::create_dir_all(packs_dir)?;
    let _lock = acquire_file_lock(&packs_dir.join("packs_reset.lock"))?;
    let next = read_pack_reset_token(packs_dir).saturating_add(1);
    write_atomic(&pack_reset_token_path(packs_dir), format!("{next}\n").as_bytes())?;
    Ok(next)
}

/// Bumps the reset generation token and deletes cached pack manifests/data files while keeping
/// the reset token and lock files intact so late workers cannot reactivate deleted packs.
pub fn clear_packs_and_bump_reset_token(packs_dir: &Path) -> Result<u64> {
    fs::create_dir_all(packs_dir)?;
    let token = bump_pack_reset_token(packs_dir)?;
    if let Ok(entries) = fs::read_dir(packs_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name == "packs_reset_token.txt" || name.ends_with(".lock") {
                continue;
            }
            let _ = fs::remove_file(&path);
        }
    }
    Ok(token)
}

pub fn read_pack_manifest(packs_dir: &Path, gen_num: u8) -> Option<PackManifest> {
    let raw = fs::read_to_string(pack_manifest_path(packs_dir, gen_num)).ok()?;
    let manifest: PackManifest = serde_json::from_str(&raw).ok()?;
    if manifest.gen_num != gen_num {
        return None;
    }
    Some(manifest)
}

/// Resolves the active consistent `(pokedex_path, sprites_path)` pair for `gen_num`.
/// Prefers the versioned `PackManifest` active pair, falls back to its last-known-good pair if
/// an active file is missing, and falls back to legacy `gen{N}_pokedex.json` + `gen{N}_sprites.bin`.
pub fn resolve_pack_files(packs_dir: &Path, gen_num: u8) -> Option<(PathBuf, PathBuf)> {
    if let Some(m) = read_pack_manifest(packs_dir, gen_num) {
        let cur_json = packs_dir.join(&m.pokedex_file);
        let cur_bin = packs_dir.join(&m.sprites_file);
        if cur_json.is_file() && cur_bin.is_file() {
            return Some((cur_json, cur_bin));
        }
        if let (Some(pj), Some(pb)) = (&m.prev_pokedex_file, &m.prev_sprites_file) {
            let prev_json = packs_dir.join(pj);
            let prev_bin = packs_dir.join(pb);
            if prev_json.is_file() && prev_bin.is_file() {
                return Some((prev_json, prev_bin));
            }
        }
        return None;
    }

    let legacy_json = pack_json_path(packs_dir, gen_num);
    let legacy_bin = pack_sprites_path(packs_dir, gen_num);
    if legacy_json.is_file() && legacy_bin.is_file() {
        return Some((legacy_json, legacy_bin));
    }
    None
}

pub fn is_pack_cached(packs_dir: &Path, gen_num: u8) -> bool {
    if gen_num == 1 {
        return true;
    }
    resolve_pack_files(packs_dir, gen_num).is_some()
}

pub fn load_cached_pack_species(packs_dir: &Path, gen_num: u8) -> Result<Vec<Species>> {
    let (json_path, _) = resolve_pack_files(packs_dir, gen_num)
        .ok_or_else(|| anyhow!("Generation {gen_num} pack is not cached"))?;
    let raw = fs::read_to_string(&json_path)
        .with_context(|| format!("Failed to read pack {}", json_path.display()))?;
    let list: Vec<Species> = serde_json::from_str(&raw)
        .with_context(|| format!("Failed to parse pack {}", json_path.display()))?;
    Ok(list)
}

pub fn load_cached_pack_sprites(
    packs_dir: &Path,
    gen_num: u8,
) -> Result<HashMap<(u16, bool), SpriteAsset>> {
    let (_, bin_path) = resolve_pack_files(packs_dir, gen_num)
        .ok_or_else(|| anyhow!("Generation {gen_num} pack is not cached"))?;
    let bytes = fs::read(&bin_path)
        .with_context(|| format!("Failed to read pack sprites {}", bin_path.display()))?;
    let mut map = HashMap::new();
    decode_sprite_pack(&bytes, &mut map)
        .with_context(|| format!("Failed to decode pack sprites {}", bin_path.display()))?;
    Ok(map)
}

pub type SpriteAssetMap = HashMap<(u16, bool), SpriteAsset>;
pub type CachedPackPair = (Vec<Species>, SpriteAssetMap);

/// Loads matching `(species, sprites)` from the exact same resolved manifest pair.
pub fn load_cached_pack_pair(packs_dir: &Path, gen_num: u8) -> Result<CachedPackPair> {
    let (json_path, bin_path) = resolve_pack_files(packs_dir, gen_num)
        .ok_or_else(|| anyhow!("Generation {gen_num} pack is not cached"))?;
    let raw = fs::read_to_string(&json_path)
        .with_context(|| format!("Failed to read pack {}", json_path.display()))?;
    let species: Vec<Species> = serde_json::from_str(&raw)
        .with_context(|| format!("Failed to parse pack {}", json_path.display()))?;
    let bytes = fs::read(&bin_path)
        .with_context(|| format!("Failed to read pack sprites {}", bin_path.display()))?;
    let mut sprites = HashMap::new();
    decode_sprite_pack(&bytes, &mut sprites)
        .with_context(|| format!("Failed to decode pack sprites {}", bin_path.display()))?;
    Ok((species, sprites))
}

/// Normalizes PokeAPI evolution item slugs onto keys buyable in PokéMart and droppable from milestones.
pub fn normalize_evolution_item(raw_api_name: &str) -> String {
    let slug = raw_api_name.trim().to_lowercase().replace('-', "_");
    match slug.as_str() {
        "fire_stone" | "water_stone" | "thunder_stone" | "leaf_stone" | "moon_stone"
        | "sun_stone" => slug,
        _ => "prism_stone".to_string(),
    }
}

/// Downloads & caches metadata + native pixel sprites for Generation 2..=9 concurrently using a
/// single bounded work queue across download & recovery, coalesced evolution-chain fetches,
/// compact JSON, and atomic versioned manifest publication.
pub fn fetch_and_cache_pack(
    packs_dir: &Path,
    gen_num: u8,
    on_progress: impl FnMut(usize, usize, &str) + Send,
) -> Result<()> {
    fetch_and_cache_pack_with_options(packs_dir, gen_num, &PackFetchOptions::default(), on_progress)
        .map(|_| ())
}

pub fn fetch_and_cache_pack_with_options(
    packs_dir: &Path,
    gen_num: u8,
    opts: &PackFetchOptions,
    on_progress: impl FnMut(usize, usize, &str) + Send,
) -> Result<PackFetchReport> {
    let info = gen_info(gen_num)
        .ok_or_else(|| anyhow!("Unknown generation {gen_num} (expected 2..=9)"))?;
    if info.bundled {
        bail!("Generation 1 is already bundled offline.");
    }

    fs::create_dir_all(packs_dir)?;
    let expected_reset_token = read_pack_reset_token(packs_dir);
    let ids: Vec<u16> = opts
        .species_ids_override
        .clone()
        .unwrap_or_else(|| (info.start_id..=info.end_id).collect());
    let total = ids.len();
    if total == 0 {
        bail!("Generation {gen_num} has no species IDs to download");
    }

    let retry_deadline = Instant::now() + opts.retry_budget;
    let chain_cache = CoalescedChainCache::default();
    let next_idx = AtomicUsize::new(0);
    let completed = AtomicUsize::new(0);
    let progress_cb = Mutex::new(on_progress);
    let species_acc: Mutex<Vec<Species>> = Mutex::new(Vec::with_capacity(total));
    let sprites_acc: Mutex<Vec<(u16, bool, SpriteAsset)>> =
        Mutex::new(Vec::with_capacity(total * 2));
    let permanent_missing: Mutex<HashSet<(u16, bool)>> = Mutex::new(HashSet::new());
    let first_err: Mutex<Option<anyhow::Error>> = Mutex::new(None);

    let workers = opts.workers.clamp(1, 6).min(total.max(1));

    // Phase 1: Bounded worker pool for species metadata + coalesced chains + initial sprites
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                let agent = build_http_agent(opts.per_request_timeout);

                loop {
                    if is_cancelled(opts) {
                        set_first_err(&first_err, anyhow!("Pack download cancelled"));
                        return;
                    }
                    if first_err.lock().map(|g| g.is_some()).unwrap_or(true) {
                        return;
                    }
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= total {
                        return;
                    }
                    let pid = ids[idx];

                    match fetch_one_species(
                        &agent,
                        pid,
                        info,
                        opts,
                        &chain_cache,
                        retry_deadline,
                    ) {
                        Ok((sp, mut sp_sprites, perm_misses)) => {
                            let label = format!("Downloading #{pid} {}", sp.name);
                            if let Ok(mut list) = species_acc.lock() {
                                list.push(sp);
                            }
                            if let Ok(mut s_list) = sprites_acc.lock() {
                                s_list.append(&mut sp_sprites);
                            }
                            if !perm_misses.is_empty()
                                && let Ok(mut pm) = permanent_missing.lock()
                            {
                                pm.extend(perm_misses);
                            }
                            let done = completed.fetch_add(1, Ordering::Relaxed) + 1;
                            if let Ok(mut cb) = progress_cb.lock() {
                                cb(done, total, &label);
                            }
                        }
                        Err(e) => {
                            set_first_err(&first_err, e);
                            return;
                        }
                    }
                }
            });
        }
    });

    if is_cancelled(opts) {
        bail!("Pack download cancelled");
    }
    if let Some(err) = first_err.into_inner().ok().flatten() {
        return Err(err);
    }

    let mut species_list = species_acc.into_inner().unwrap_or_default();
    species_list.sort_by_key(|s| s.id);

    let mut evolved_targets = HashSet::new();
    for sp in &species_list {
        for rule in &sp.evolutions {
            evolved_targets.insert(rule.to);
        }
    }
    for sp in &mut species_list {
        if evolved_targets.contains(&sp.id) {
            sp.first_stage = false;
        }
    }

    let mut sprite_entries = sprites_acc.into_inner().unwrap_or_default();
    let perm_missing_set = permanent_missing.into_inner().unwrap_or_default();

    // Phase 2: Bounded parallel recovery queue for transient misses ONLY (never retries permanent 404s
    // and never stalls serially at 100%).
    let present: HashSet<(u16, bool)> = sprite_entries
        .iter()
        .map(|(id, shiny, _)| (*id, *shiny))
        .collect();
    let recoverable_missing: Vec<(u16, bool)> = ids
        .iter()
        .flat_map(|&id| [(id, false), (id, true)])
        .filter(|k| !present.contains(k) && !perm_missing_set.contains(k))
        .collect();

    let mut recovered_sprites = 0usize;
    if !recoverable_missing.is_empty() && Instant::now() < retry_deadline && !is_cancelled(opts) {
        let rec_total = recoverable_missing.len();
        let rec_next = AtomicUsize::new(0);
        let rec_done = AtomicUsize::new(0);
        let rec_found: Mutex<Vec<(u16, bool, SpriteAsset)>> =
            Mutex::new(Vec::with_capacity(rec_total));
        let rec_workers = opts.workers.clamp(1, 6).min(rec_total);

        if let Ok(mut cb) = progress_cb.lock() {
            cb(0, rec_total, "Recovering missing sprites...");
        }

        std::thread::scope(|s| {
            for _ in 0..rec_workers {
                s.spawn(|| {
                    let agent = build_http_agent(opts.per_request_timeout);
                    loop {
                        if is_cancelled(opts) || Instant::now() >= retry_deadline {
                            return;
                        }
                        let idx = rec_next.fetch_add(1, Ordering::Relaxed);
                        if idx >= rec_total {
                            return;
                        }
                        let (pid, shiny) = recoverable_missing[idx];
                        if let SpriteFetchOutcome::Found(asset) =
                            fetch_sprite_with_retry(&agent, pid, shiny, None, opts, retry_deadline)
                            && let Ok(mut g) = rec_found.lock()
                        {
                            g.push((pid, shiny, asset));
                        }
                        let done = rec_done.fetch_add(1, Ordering::Relaxed) + 1;
                        if let Ok(mut cb) = progress_cb.lock() {
                            let label = format!("Recovering missing sprites ({done}/{rec_total})");
                            cb(done, rec_total, &label);
                        }
                    }
                });
            }
        });

        let mut recovered = rec_found.into_inner().unwrap_or_default();
        recovered_sprites = recovered.len();
        sprite_entries.append(&mut recovered);
    }

    if is_cancelled(opts) {
        bail!("Pack download cancelled");
    }

    sprite_entries.sort_by_key(|(id, shiny, _)| (*id, *shiny));
    sprite_entries.dedup_by_key(|(id, shiny, _)| (*id, *shiny));

    let present_final: HashSet<(u16, bool)> = sprite_entries
        .iter()
        .map(|(id, shiny, _)| (*id, *shiny))
        .collect();
    let remaining_missing: Vec<(u16, bool)> = ids
        .iter()
        .flat_map(|&id| [(id, false), (id, true)])
        .filter(|k| !present_final.contains(k))
        .collect();

    // Encode AND validate BOTH files before taking the publication lock!
    let json_bytes = serde_json::to_vec(&species_list)?;
    let _validated_species: Vec<Species> = serde_json::from_slice(&json_bytes)
        .context("Self-validation of encoded compact pokedex JSON failed")?;
    let bin_bytes = encode_sprite_pack(&sprite_entries)?;
    let mut validate_map = HashMap::with_capacity(sprite_entries.len());
    decode_sprite_pack(&bin_bytes, &mut validate_map)
        .context("Self-validation of encoded sprite binary failed")?;

    let version = publish_versioned_pack(
        packs_dir,
        gen_num,
        expected_reset_token,
        &json_bytes,
        &bin_bytes,
        remaining_missing,
        opts.fail_before_manifest_swap,
    )?;

    Ok(PackFetchReport {
        version,
        pokedex_bytes: json_bytes.len(),
        sprites_bytes: bin_bytes.len(),
        recovered_sprites,
        permanent_missing: perm_missing_set.len(),
    })
}

/// Scans all enabled Gen 2..=9 packs for species missing their normal or shiny pixel sprites
/// (e.g. from earlier rate-limited downloads). Returns `(gen_num, missing_(species_id, shiny))`.
pub fn find_missing_pack_sprites(
    packs_dir: &Path,
    enabled_generations: &[u8],
    sprites: &SpriteBank,
) -> Vec<(u8, Vec<(u16, bool)>)> {
    let mut out = Vec::new();
    for &gen_num in enabled_generations {
        if gen_num <= 1 || !is_pack_cached(packs_dir, gen_num) {
            continue;
        }
        let Some(info) = gen_info(gen_num) else {
            continue;
        };
        let mut missing = Vec::new();
        for pid in info.start_id..=info.end_id {
            if !sprites.has(pid, false) {
                missing.push((pid, false));
            }
            if !sprites.has(pid, true) {
                missing.push((pid, true));
            }
        }
        if !missing.is_empty() {
            out.push((gen_num, missing));
        }
    }
    out
}

/// Safely locks per-generation publication, re-reads the current active version, aborts on corrupt
/// existing sprites (never silently wiping sprites!), merges `additions`, validates both files,
/// stages an immutable versioned pair, and atomically updates `gen{N}_manifest.json`.
pub fn merge_and_save_pack_sprites(
    packs_dir: &Path,
    gen_num: u8,
    additions: Vec<(u16, bool, SpriteAsset)>,
) -> Result<usize> {
    let expected_token = read_pack_reset_token(packs_dir);
    merge_and_save_pack_sprites_with_guard(packs_dir, gen_num, additions, expected_token, false)
}

pub fn merge_and_save_pack_sprites_with_guard(
    packs_dir: &Path,
    gen_num: u8,
    additions: Vec<(u16, bool, SpriteAsset)>,
    expected_reset_token: u64,
    fail_before_manifest_swap: bool,
) -> Result<usize> {
    fs::create_dir_all(packs_dir)?;
    let _lock = acquire_file_lock(&pack_lock_path(packs_dir, gen_num))?;

    let current_token = read_pack_reset_token(packs_dir);
    if current_token != expected_reset_token {
        bail!(
            "Aborted pack Gen {gen_num} repair commit: packs were reset while repair was running (expected token {expected_reset_token}, found {current_token})"
        );
    }

    let (existing_json_path, existing_bin_path) =
        resolve_pack_files(packs_dir, gen_num).ok_or_else(|| {
            anyhow!(
                "Cannot repair Generation {gen_num}: existing pack files are missing; please run a full redownload."
            )
        })?;

    // Strict read & decode under lock: abort loudly on corruption instead of wiping unaffected sprites!
    let json_raw = fs::read(&existing_json_path).with_context(|| {
        format!(
            "Cannot read Generation {gen_num} pokedex ({}) during repair; please run a full redownload",
            existing_json_path.display()
        )
    })?;
    let species_list: Vec<Species> = serde_json::from_slice(&json_raw).with_context(|| {
        format!(
            "Generation {gen_num} pokedex ({}) is corrupted; aborting repair to protect data. Please run a full redownload",
            existing_json_path.display()
        )
    })?;
    let compact_json = serde_json::to_vec(&species_list)?;

    let existing_bin_bytes = fs::read(&existing_bin_path).with_context(|| {
        format!(
            "Cannot read Generation {gen_num} sprites ({}) during repair; please run a full redownload",
            existing_bin_path.display()
        )
    })?;
    let mut map: HashMap<(u16, bool), SpriteAsset> = HashMap::new();
    decode_sprite_pack(&existing_bin_bytes, &mut map).with_context(|| {
        format!(
            "Generation {gen_num} sprite pack ({}) is corrupted; aborting repair without overwriting existing files. Please run a full redownload",
            existing_bin_path.display()
        )
    })?;

    let added = additions.len();
    for (pid, shiny, asset) in additions {
        map.insert((pid, shiny), asset);
    }

    let mut entries: Vec<(u16, bool, SpriteAsset)> = map
        .into_iter()
        .map(|((pid, shiny), asset)| (pid, shiny, asset))
        .collect();
    entries.sort_by_key(|(id, shiny, _)| (*id, *shiny));

    let new_bin_bytes = encode_sprite_pack(&entries)?;
    let mut verify_map = HashMap::with_capacity(entries.len());
    decode_sprite_pack(&new_bin_bytes, &mut verify_map)
        .context("Self-validation of repaired sprite binary failed")?;

    let remaining_missing = if let Some(info) = gen_info(gen_num) {
        (info.start_id..=info.end_id)
            .flat_map(|id| [(id, false), (id, true)])
            .filter(|k| !verify_map.contains_key(k))
            .collect()
    } else {
        Vec::new()
    };

    publish_versioned_pack_unlocked(
        packs_dir,
        gen_num,
        current_token,
        &compact_json,
        &new_bin_bytes,
        remaining_missing,
        fail_before_manifest_swap,
    )?;
    Ok(added)
}

/// Downloads ONLY the missing sprites for a cached generation pack using a bounded worker pool
/// with rate-limit handling & cancellation, then locks and atomically merges into a new versioned pair.
pub fn repair_missing_pack_sprites(
    packs_dir: &Path,
    gen_num: u8,
    missing: &[(u16, bool)],
    on_progress: impl FnMut(usize, usize) + Send,
) -> Result<usize> {
    repair_missing_pack_sprites_with_options(
        packs_dir,
        gen_num,
        missing,
        &PackFetchOptions::default(),
        on_progress,
    )
}

pub fn repair_missing_pack_sprites_with_options(
    packs_dir: &Path,
    gen_num: u8,
    missing: &[(u16, bool)],
    opts: &PackFetchOptions,
    on_progress: impl FnMut(usize, usize) + Send,
) -> Result<usize> {
    if missing.is_empty() {
        return Ok(0);
    }
    let expected_token = read_pack_reset_token(packs_dir);
    let total = missing.len();
    let retry_deadline = Instant::now() + opts.retry_budget;
    let next_idx = AtomicUsize::new(0);
    let completed = AtomicUsize::new(0);
    let progress_cb = Mutex::new(on_progress);
    let fetched: Mutex<Vec<(u16, bool, SpriteAsset)>> = Mutex::new(Vec::with_capacity(total));

    let workers = opts.workers.clamp(1, 6).min(total);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                let agent = build_http_agent(opts.per_request_timeout);
                loop {
                    if is_cancelled(opts) || Instant::now() >= retry_deadline {
                        return;
                    }
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= total {
                        return;
                    }
                    let (pid, shiny) = missing[idx];
                    if let SpriteFetchOutcome::Found(asset) =
                        fetch_sprite_with_retry(&agent, pid, shiny, None, opts, retry_deadline)
                        && let Ok(mut g) = fetched.lock()
                    {
                        g.push((pid, shiny, asset));
                    }
                    let done = completed.fetch_add(1, Ordering::Relaxed) + 1;
                    if let Ok(mut cb) = progress_cb.lock() {
                        cb(done, total);
                    }
                }
            });
        }
    });

    if is_cancelled(opts) {
        bail!("Pack repair cancelled");
    }
    let additions = fetched.into_inner().unwrap_or_default();
    if additions.is_empty() {
        return Ok(0);
    }
    merge_and_save_pack_sprites_with_guard(
        packs_dir,
        gen_num,
        additions,
        expected_token,
        opts.fail_before_manifest_swap,
    )
}

fn publish_versioned_pack(
    packs_dir: &Path,
    gen_num: u8,
    expected_reset_token: u64,
    json_bytes: &[u8],
    bin_bytes: &[u8],
    missing_variants: Vec<(u16, bool)>,
    fail_before_manifest_swap: bool,
) -> Result<u64> {
    fs::create_dir_all(packs_dir)?;
    let _lock = acquire_file_lock(&pack_lock_path(packs_dir, gen_num))?;

    let current_token = read_pack_reset_token(packs_dir);
    if current_token != expected_reset_token {
        bail!(
            "Aborted pack Gen {gen_num} publish: packs were reset during download (expected token {expected_reset_token}, found {current_token})"
        );
    }

    publish_versioned_pack_unlocked(
        packs_dir,
        gen_num,
        current_token,
        json_bytes,
        bin_bytes,
        missing_variants,
        fail_before_manifest_swap,
    )
}

fn publish_versioned_pack_unlocked(
    packs_dir: &Path,
    gen_num: u8,
    reset_token: u64,
    json_bytes: &[u8],
    bin_bytes: &[u8],
    missing_variants: Vec<(u16, bool)>,
    fail_before_manifest_swap: bool,
) -> Result<u64> {
    let prev_manifest = read_pack_manifest(packs_dir, gen_num);
    let next_version = prev_manifest.as_ref().map(|m| m.version + 1).unwrap_or(1);

    let new_json_name = format!("gen{gen_num}_v{next_version}_pokedex.json");
    let new_bin_name = format!("gen{gen_num}_v{next_version}_sprites.bin");
    let new_json_path = packs_dir.join(&new_json_name);
    let new_bin_path = packs_dir.join(&new_bin_name);

    // Stage immutable versioned pair first; readers still see previous manifest intact until final swap.
    write_atomic(&new_json_path, json_bytes)?;
    if let Err(err) = write_atomic(&new_bin_path, bin_bytes) {
        let _ = fs::remove_file(&new_json_path);
        return Err(err);
    }

    if fail_before_manifest_swap {
        // Simulated crash between writing staged pair and swapping manifest: clean staged files & fail.
        let _ = fs::remove_file(&new_json_path);
        let _ = fs::remove_file(&new_bin_path);
        bail!("Simulated interruption before manifest swap for Gen {gen_num}");
    }

    // Preserve previous active pair as last-known-good (including legacy filenames during migration).
    let (prev_pokedex_file, prev_sprites_file) = if let Some(ref pm) = prev_manifest {
        (Some(pm.pokedex_file.clone()), Some(pm.sprites_file.clone()))
    } else if pack_json_path(packs_dir, gen_num).is_file()
        && pack_sprites_path(packs_dir, gen_num).is_file()
    {
        (
            Some(format!("gen{gen_num}_pokedex.json")),
            Some(format!("gen{gen_num}_sprites.bin")),
        )
    } else {
        (None, None)
    };

    let manifest = PackManifest {
        gen_num,
        version: next_version,
        pokedex_file: new_json_name.clone(),
        sprites_file: new_bin_name.clone(),
        reset_token,
        prev_pokedex_file: prev_pokedex_file.clone(),
        prev_sprites_file: prev_sprites_file.clone(),
        missing_variants,
    };
    let manifest_bytes = serde_json::to_vec(&manifest)?;
    write_atomic(&pack_manifest_path(packs_dir, gen_num), &manifest_bytes)?;

    // Prune older versioned pairs beyond active + last-known-good (keep current & prev intact).
    let mut keep: HashSet<String> = HashSet::new();
    keep.insert(new_json_name);
    keep.insert(new_bin_name);
    if let Some(pj) = prev_pokedex_file {
        keep.insert(pj);
    }
    if let Some(pb) = prev_sprites_file {
        keep.insert(pb);
    }
    let prefix = format!("gen{gen_num}_v");
    if let Ok(entries) = fs::read_dir(packs_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if let Some(s) = name.to_str()
                && s.starts_with(&prefix)
                && (s.ends_with("_pokedex.json") || s.ends_with("_sprites.bin"))
                && !keep.contains(s)
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    Ok(next_version)
}

fn acquire_file_lock(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("Failed to open pack lock {}", path.display()))?;
    file.lock()
        .with_context(|| format!("Failed to lock {}", path.display()))?;
    Ok(file)
}

fn write_atomic(dest: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = ATOMIC_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("pack");
    let tmp = dest.with_file_name(format!(".{fname}.{}.{seq}.tmp", std::process::id()));
    fs::write(&tmp, data)?;
    fs::rename(&tmp, dest)?;
    Ok(())
}

fn build_http_agent(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_read(timeout)
        .timeout_connect(timeout.min(Duration::from_secs(10)))
        .build()
}

fn is_cancelled(opts: &PackFetchOptions) -> bool {
    opts.cancel
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::Acquire))
}

fn set_first_err(slot: &Mutex<Option<anyhow::Error>>, err: anyhow::Error) {
    if let Ok(mut g) = slot.lock()
        && g.is_none()
    {
        *g = Some(err);
    }
}

fn sleep_respecting_cancel(dur: Duration, opts: &PackFetchOptions) -> bool {
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline {
        if is_cancelled(opts) {
            return false;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(rem.min(Duration::from_millis(25)));
    }
    !is_cancelled(opts)
}

fn parse_retry_after_header(resp: &ureq::Response) -> Option<Duration> {
    let raw = resp.header("Retry-After")?.trim();
    let secs = raw.parse::<u64>().ok()?;
    Some(Duration::from_secs(secs.min(5)))
}

fn fetch_json_with_retry(
    agent: &ureq::Agent,
    url: &str,
    opts: &PackFetchOptions,
    retry_deadline: Instant,
) -> Result<Value> {
    let backoffs_ms = [0u64, 150, 450];
    let mut last_err = None;
    for &wait_ms in &backoffs_ms {
        if is_cancelled(opts) {
            bail!("Pack download cancelled");
        }
        if wait_ms > 0 {
            let now = Instant::now();
            if now >= retry_deadline {
                break;
            }
            let wait = Duration::from_millis(wait_ms).min(retry_deadline.saturating_duration_since(now));
            if !sleep_respecting_cancel(wait, opts) {
                bail!("Pack download cancelled");
            }
        }
        match agent.get(url).set("User-Agent", "poke-cli-wrapper/0.2").call() {
            Ok(resp) => {
                let val: Value = resp
                    .into_json()
                    .with_context(|| format!("Invalid JSON from {url}"))?;
                return Ok(val);
            }
            Err(ureq::Error::Status(404, _)) => {
                bail!("Permanent 404 from {url}");
            }
            Err(ureq::Error::Status(429, resp)) => {
                let retry_wait = parse_retry_after_header(&resp).unwrap_or(Duration::from_millis(300));
                last_err = Some(anyhow!("HTTP 429 rate-limited from {url}"));
                let now = Instant::now();
                if now >= retry_deadline {
                    break;
                }
                let capped = retry_wait.min(retry_deadline.saturating_duration_since(now));
                if !sleep_respecting_cancel(capped, opts) {
                    bail!("Pack download cancelled");
                }
            }
            Err(e) => {
                last_err = Some(anyhow!("Failed to fetch {url}: {e}"));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("Failed to fetch {url}")))
}

/// Builds ordered multi-CDN candidate URLs for a Pokemon sprite so an outage or 503 on
/// `raw.githubusercontent.com` immediately succeeds via `cdn.jsdelivr.net` (and vice versa).
pub fn sprite_candidate_urls(
    pid: u16,
    shiny: bool,
    poke_json: Option<&Value>,
) -> Vec<String> {
    sprite_candidate_urls_with_bases(pid, shiny, poke_json, None)
}

fn sprite_candidate_urls_with_bases(
    pid: u16,
    shiny: bool,
    poke_json: Option<&Value>,
    override_bases: Option<&[String]>,
) -> Vec<String> {
    let sub = if shiny { "shiny/" } else { "" };
    if let Some(bases) = override_bases {
        let mut urls = Vec::with_capacity(bases.len() + 1);
        for base in bases {
            urls.push(format!("{}/{sub}{pid}.png", base.trim_end_matches('/')));
        }
        if let Some(json) = poke_json {
            let key = if shiny { "front_shiny" } else { "front_default" };
            if let Some(u) = json["sprites"][key].as_str()
                && !urls.iter().any(|existing| existing == u)
            {
                urls.push(u.to_string());
            }
        }
        return urls;
    }

    let mut urls = Vec::with_capacity(4);
    urls.push(format!(
        "https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/pokemon/{sub}{pid}.png"
    ));
    urls.push(format!(
        "https://raw.githubusercontent.com/PokeAPI/sprites/master/sprites/pokemon/{sub}{pid}.png"
    ));
    if let Some(json) = poke_json {
        let key = if shiny { "front_shiny" } else { "front_default" };
        if let Some(u) = json["sprites"][key].as_str()
            && !urls.iter().any(|existing| existing == u)
        {
            urls.push(u.to_string());
        }
    }
    urls.push(format!(
        "https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/pokemon/other/official-artwork/{sub}{pid}.png"
    ));
    urls
}

enum SpriteFetchOutcome {
    Found(SpriteAsset),
    PermanentNotFound,
    TransientMiss,
}

/// Fetches a Pokemon sprite PNG with fast multi-CDN failover, rate-limit honoring, cancellation,
/// and bounded retry budget, distinguishing permanent 404 misses from transient failures.
fn fetch_sprite_with_retry(
    agent: &ureq::Agent,
    pid: u16,
    shiny: bool,
    poke_json: Option<&Value>,
    opts: &PackFetchOptions,
    retry_deadline: Instant,
) -> SpriteFetchOutcome {
    let urls = sprite_candidate_urls_with_bases(
        pid,
        shiny,
        poke_json,
        opts.sprite_base_urls.as_deref(),
    );
    let backoffs_ms = [0u64, 200, 500];
    let mut all_404 = !urls.is_empty();

    for url in &urls {
        let mut host_404 = false;
        for &wait_ms in &backoffs_ms {
            if is_cancelled(opts) || Instant::now() >= retry_deadline {
                return SpriteFetchOutcome::TransientMiss;
            }
            if wait_ms > 0 {
                let rem = retry_deadline.saturating_duration_since(Instant::now());
                let wait = Duration::from_millis(wait_ms).min(rem);
                if !sleep_respecting_cancel(wait, opts) {
                    return SpriteFetchOutcome::TransientMiss;
                }
            }
            match agent
                .get(url)
                .set("User-Agent", "poke-cli-wrapper/0.2")
                .call()
            {
                Ok(resp) => {
                    let mut buf = Vec::new();
                    if resp.into_reader().read_to_end(&mut buf).is_ok()
                        && let Ok(sprite) = decode_and_scale_png(&buf, 96, 96)
                    {
                        return SpriteFetchOutcome::Found(sprite);
                    }
                    all_404 = false;
                }
                Err(ureq::Error::Status(404, _)) => {
                    host_404 = true;
                    break;
                }
                Err(ureq::Error::Status(429, resp)) => {
                    all_404 = false;
                    let retry_wait =
                        parse_retry_after_header(&resp).unwrap_or(Duration::from_millis(300));
                    let rem = retry_deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() || !sleep_respecting_cancel(retry_wait.min(rem), opts) {
                        return SpriteFetchOutcome::TransientMiss;
                    }
                }
                Err(ureq::Error::Status(503, _)) if wait_ms > 0 => {
                    all_404 = false;
                    break;
                }
                Err(_) => {
                    all_404 = false;
                }
            }
        }
        if !host_404 {
            all_404 = false;
        }
    }

    if all_404 {
        SpriteFetchOutcome::PermanentNotFound
    } else {
        SpriteFetchOutcome::TransientMiss
    }
}

/// Per-key in-flight coalescing cache for shared PokeAPI `evolution_chain` URLs.
/// Ensures concurrent workers requesting the same chain issue at most ONE HTTP request.
#[derive(Default)]
struct CoalescedChainCache {
    state: Mutex<HashMap<String, ChainEntry>>,
    cvar: Condvar,
}

#[derive(Clone)]
enum ChainEntry {
    InFlight,
    Ready(Arc<Value>),
    Failed(String),
}

impl CoalescedChainCache {
    fn get_or_fetch(
        &self,
        agent: &ureq::Agent,
        url: &str,
        opts: &PackFetchOptions,
        retry_deadline: Instant,
    ) -> Result<Arc<Value>> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| anyhow!("Evolution chain cache lock poisoned"))?;
        loop {
            match guard.get(url) {
                Some(ChainEntry::Ready(v)) => return Ok(Arc::clone(v)),
                Some(ChainEntry::Failed(msg)) => bail!("{msg}"),
                Some(ChainEntry::InFlight) => {
                    if is_cancelled(opts) {
                        bail!("Pack download cancelled");
                    }
                    let (next_guard, _) = self
                        .cvar
                        .wait_timeout(guard, Duration::from_millis(50))
                        .map_err(|_| anyhow!("Evolution chain condvar poisoned"))?;
                    guard = next_guard;
                }
                None => {
                    guard.insert(url.to_string(), ChainEntry::InFlight);
                    break;
                }
            }
        }
        drop(guard);

        let fetched = fetch_json_with_retry(agent, url, opts, retry_deadline);
        let mut guard = self
            .state
            .lock()
            .map_err(|_| anyhow!("Evolution chain cache lock poisoned"))?;
        match fetched {
            Ok(val) => {
                let arc = Arc::new(val);
                guard.insert(url.to_string(), ChainEntry::Ready(Arc::clone(&arc)));
                self.cvar.notify_all();
                Ok(arc)
            }
            Err(err) => {
                guard.insert(url.to_string(), ChainEntry::Failed(err.to_string()));
                self.cvar.notify_all();
                Err(err)
            }
        }
    }
}

type SpriteEntry = (u16, bool, SpriteAsset);
type FetchedSpecies = (Species, Vec<SpriteEntry>, Vec<(u16, bool)>);

fn fetch_one_species(
    agent: &ureq::Agent,
    pid: u16,
    info: &GenerationInfo,
    opts: &PackFetchOptions,
    chain_cache: &CoalescedChainCache,
    retry_deadline: Instant,
) -> Result<FetchedSpecies> {
    let base = opts.api_base_url.trim_end_matches('/');
    let pokemon_url = format!("{base}/pokemon/{pid}");
    let species_url = format!("{base}/pokemon-species/{pid}");

    let poke_json = fetch_json_with_retry(agent, &pokemon_url, opts, retry_deadline)?;
    let sp_json = fetch_json_with_retry(agent, &species_url, opts, retry_deadline)?;

    let raw_name = poke_json["name"].as_str().unwrap_or("pokemon");
    let name = format_species_name(raw_name);

    let types: Vec<PokemonType> = poke_json["types"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|t| t["type"]["name"].as_str())
                .map(PokemonType::from_name)
                .collect()
        })
        .filter(|v: &Vec<PokemonType>| !v.is_empty())
        .unwrap_or_else(|| vec![PokemonType::Normal]);

    let catch_rate = sp_json["capture_rate"].as_u64().unwrap_or(45).min(255) as u8;
    let is_legendary = sp_json["is_legendary"].as_bool().unwrap_or(false)
        || sp_json["is_mythical"].as_bool().unwrap_or(false);
    let evolves_from_present = !sp_json["evolves_from_species"].is_null();

    let flavor = sp_json["flavor_text_entries"]
        .as_array()
        .and_then(|arr| {
            arr.iter().find_map(|entry| {
                if entry["language"]["name"].as_str() == Some("en") {
                    entry["flavor_text"].as_str().map(|s| {
                        s.replace(['\n', '\r', '\u{000c}'], " ")
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                } else {
                    None
                }
            })
        })
        .unwrap_or_else(|| format!("A {} Pokemon from {}.", types[0].label(), info.region));

    let evolutions =
        fetch_evolutions_cached(agent, &sp_json, pid, opts, chain_cache, retry_deadline)
            .unwrap_or_default();

    let mut sprites = Vec::with_capacity(2);
    let mut perm_misses = Vec::new();
    for shiny in [false, true] {
        match fetch_sprite_with_retry(agent, pid, shiny, Some(&poke_json), opts, retry_deadline) {
            SpriteFetchOutcome::Found(sprite) => sprites.push((pid, shiny, sprite)),
            SpriteFetchOutcome::PermanentNotFound => perm_misses.push((pid, shiny)),
            SpriteFetchOutcome::TransientMiss => {}
        }
    }

    Ok((
        Species {
            id: pid,
            name,
            generation: info.gen_num,
            types,
            catch_rate,
            first_stage: !evolves_from_present && !is_legendary,
            is_legendary,
            evolutions,
            flavor,
        },
        sprites,
        perm_misses,
    ))
}

fn fetch_evolutions_cached(
    agent: &ureq::Agent,
    sp_json: &Value,
    pid: u16,
    opts: &PackFetchOptions,
    cache: &CoalescedChainCache,
    retry_deadline: Instant,
) -> Result<Vec<EvolutionRule>> {
    let chain_url = match sp_json["evolution_chain"]["url"].as_str() {
        Some(url) => url,
        None => return Ok(Vec::new()),
    };

    let chain_json = cache.get_or_fetch(agent, chain_url, opts, retry_deadline)?;
    let mut rules = Vec::new();
    find_node_evolutions(&chain_json["chain"], pid, &mut rules);
    Ok(rules)
}

fn extract_id_from_url(url: &str) -> Option<u16> {
    url.trim_end_matches('/')
        .rsplit('/')
        .next()
        .and_then(|s| s.parse::<u16>().ok())
}

fn find_node_evolutions(node: &Value, target_id: u16, out: &mut Vec<EvolutionRule>) {
    let node_id = node["species"]["url"]
        .as_str()
        .and_then(extract_id_from_url);
    let children = node["evolves_to"].as_array();
    if node_id == Some(target_id) {
        if let Some(arr) = children {
            for child in arr {
                if let Some(to_id) = child["species"]["url"]
                    .as_str()
                    .and_then(extract_id_from_url)
                {
                    let detail = child["evolution_details"]
                        .as_array()
                        .and_then(|d| d.first());
                    let rule = match detail {
                        Some(d) => {
                            let trig = d["trigger"]["name"].as_str().unwrap_or("level-up");
                            if trig == "trade" {
                                EvolutionRule {
                                    to: to_id,
                                    trigger: EvolutionTrigger::LinkCable,
                                    level: None,
                                    item: Some("link_cable".to_string()),
                                }
                            } else if trig == "use-item" {
                                let raw_item = d["item"]["name"].as_str().unwrap_or("moon-stone");
                                EvolutionRule {
                                    to: to_id,
                                    trigger: EvolutionTrigger::Item,
                                    level: None,
                                    item: Some(normalize_evolution_item(raw_item)),
                                }
                            } else {
                                let lvl = d["min_level"].as_u64().unwrap_or(28).min(100) as u8;
                                EvolutionRule {
                                    to: to_id,
                                    trigger: EvolutionTrigger::Level,
                                    level: Some(lvl),
                                    item: None,
                                }
                            }
                        }
                        None => EvolutionRule {
                            to: to_id,
                            trigger: EvolutionTrigger::Level,
                            level: Some(28),
                            item: None,
                        },
                    };
                    out.push(rule);
                }
            }
        }
        return;
    }

    if let Some(arr) = children {
        for child in arr {
            find_node_evolutions(child, target_id, out);
        }
    }
}

fn format_species_name(raw: &str) -> String {
    raw.split('-')
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("-")
}

pub fn decode_and_scale_png(raw: &[u8], max_w: u32, max_h: u32) -> Result<SpriteAsset> {
    let img = image::load_from_memory(raw)?.to_rgba8();
    let (w, h) = img.dimensions();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (w, h, 0u32, 0u32);
    for (x, y, px) in img.enumerate_pixels() {
        if px[3] >= 128 {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    let cropped = if min_x <= max_x && min_y <= max_y {
        image::imageops::crop_imm(&img, min_x, min_y, max_x - min_x + 1, max_y - min_y + 1)
            .to_image()
    } else {
        img
    };

    let (cw, ch) = cropped.dimensions();
    let resized = if cw > max_w || ch > max_h {
        let scale = (max_w as f32 / cw as f32).min(max_h as f32 / ch as f32);
        let nw = ((cw as f32 * scale).round() as u32).max(1);
        let nh = ((ch as f32 * scale).round() as u32).max(1);
        image::imageops::resize(&cropped, nw, nh, FilterType::Nearest)
    } else {
        cropped
    };

    let (rw, rh) = resized.dimensions();
    let mut pixels = Vec::with_capacity((rw * rh) as usize);
    for px in resized.pixels() {
        if px[3] >= 128 {
            pixels.push(Some((px[0], px[1], px[2])));
        } else {
            pixels.push(None);
        }
    }
    Ok(SpriteAsset {
        width: rw as u8,
        height: rh as u8,
        pixels,
    })
}
