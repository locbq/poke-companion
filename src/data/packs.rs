use crate::data::species::{EvolutionRule, EvolutionTrigger, PokemonType, Species};
use crate::sprites::{SpriteAsset, SpriteBank, decode_sprite_pack, encode_sprite_pack};
use anyhow::{Context, Result, bail};
use image::imageops::FilterType;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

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

pub fn gen_info(gen_num: u8) -> Option<&'static GenerationInfo> {
    GENERATIONS.iter().find(|g| g.gen_num == gen_num)
}

pub fn pack_json_path(packs_dir: &Path, gen_num: u8) -> PathBuf {
    packs_dir.join(format!("gen{gen_num}_pokedex.json"))
}

pub fn pack_sprites_path(packs_dir: &Path, gen_num: u8) -> PathBuf {
    packs_dir.join(format!("gen{gen_num}_sprites.bin"))
}

pub fn is_pack_cached(packs_dir: &Path, gen_num: u8) -> bool {
    if gen_num == 1 {
        return true;
    }
    pack_json_path(packs_dir, gen_num).exists() && pack_sprites_path(packs_dir, gen_num).exists()
}

pub fn load_cached_pack_species(packs_dir: &Path, gen_num: u8) -> Result<Vec<Species>> {
    let path = pack_json_path(packs_dir, gen_num);
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read pack {}", path.display()))?;
    let list: Vec<Species> = serde_json::from_str(&raw)
        .with_context(|| format!("Failed to parse pack {}", path.display()))?;
    Ok(list)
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

/// Downloads & caches metadata + native pixel sprites for Generation 2..=9 concurrently from PokeAPI,
/// deduplicating shared evolution_chain requests for fast pack installation.
pub fn fetch_and_cache_pack(
    packs_dir: &Path,
    gen_num: u8,
    on_progress: impl FnMut(usize, usize, &str) + Send,
) -> Result<()> {
    let info = gen_info(gen_num)
        .ok_or_else(|| anyhow::anyhow!("Unknown generation {gen_num} (expected 2..=9)"))?;
    if info.bundled {
        bail!("Generation 1 is already bundled offline.");
    }

    fs::create_dir_all(packs_dir)?;
    let ids: Vec<u16> = (info.start_id..=info.end_id).collect();
    let total = ids.len();

    let next_idx = AtomicUsize::new(0);
    let completed = AtomicUsize::new(0);
    let progress_cb = Mutex::new(on_progress);
    let chain_cache: Mutex<HashMap<String, Value>> = Mutex::new(HashMap::new());
    let species_acc: Mutex<Vec<Species>> = Mutex::new(Vec::with_capacity(total));
    let sprites_acc: Mutex<Vec<(u16, bool, SpriteAsset)>> =
        Mutex::new(Vec::with_capacity(total * 2));
    let first_err: Mutex<Option<anyhow::Error>> = Mutex::new(None);

    let workers = 4usize.min(total.max(1));
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                let agent = ureq::AgentBuilder::new()
                    .timeout_read(Duration::from_secs(20))
                    .timeout_connect(Duration::from_secs(10))
                    .build();

                loop {
                    if first_err.lock().map(|g| g.is_some()).unwrap_or(true) {
                        return;
                    }
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= total {
                        return;
                    }
                    let pid = ids[idx];

                    match fetch_one_species(&agent, pid, info, &chain_cache) {
                        Ok((sp, mut sp_sprites)) => {
                            let label = format!("#{pid} {}", sp.name);
                            if let Ok(mut list) = species_acc.lock() {
                                list.push(sp);
                            }
                            if let Ok(mut s_list) = sprites_acc.lock() {
                                s_list.append(&mut sp_sprites);
                            }
                            let done = completed.fetch_add(1, Ordering::Relaxed) + 1;
                            if let Ok(mut cb) = progress_cb.lock() {
                                cb(done, total, &label);
                            }
                        }
                        Err(e) => {
                            if let Ok(mut err_slot) = first_err.lock()
                                && err_slot.is_none()
                            {
                                *err_slot = Some(e);
                            }
                            return;
                        }
                    }
                }
            });
        }
    });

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

    // Verification & recovery pass: ensure any transient GitHub CDN miss is retried before saving!
    let present: HashSet<(u16, bool)> = sprite_entries
        .iter()
        .map(|(id, shiny, _)| (*id, *shiny))
        .collect();
    let missing_keys: Vec<(u16, bool)> = ids
        .iter()
        .flat_map(|&id| [(id, false), (id, true)])
        .filter(|k| !present.contains(k))
        .collect();
    if !missing_keys.is_empty() {
        let retry_agent = ureq::AgentBuilder::new()
            .timeout_read(Duration::from_secs(20))
            .timeout_connect(Duration::from_secs(10))
            .build();
        for (pid, shiny) in missing_keys {
            if let Some(sprite) = fetch_sprite_with_retry(&retry_agent, pid, shiny, None) {
                sprite_entries.push((pid, shiny, sprite));
            }
        }
    }

    sprite_entries.sort_by_key(|(id, shiny, _)| (*id, *shiny));
    sprite_entries.dedup_by_key(|(id, shiny, _)| (*id, *shiny));

    let json_bytes = serde_json::to_vec_pretty(&species_list)?;
    write_atomic(&pack_json_path(packs_dir, gen_num), &json_bytes)?;

    let bin_bytes = encode_sprite_pack(&sprite_entries)?;
    write_atomic(&pack_sprites_path(packs_dir, gen_num), &bin_bytes)?;

    Ok(())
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

/// Merges newly fetched sprites into an existing cached `gen{N}_sprites.bin` atomically.
pub fn merge_and_save_pack_sprites(
    packs_dir: &Path,
    gen_num: u8,
    additions: Vec<(u16, bool, SpriteAsset)>,
) -> Result<usize> {
    let path = pack_sprites_path(packs_dir, gen_num);
    let mut map: HashMap<(u16, bool), SpriteAsset> = HashMap::new();
    if path.exists()
        && let Ok(bytes) = fs::read(&path)
    {
        let _ = decode_sprite_pack(&bytes, &mut map);
    }
    let added = additions.len();
    for (pid, shiny, asset) in additions {
        map.insert((pid, shiny), asset);
    }
    let mut entries: Vec<(u16, bool, SpriteAsset)> = map
        .into_iter()
        .map(|((pid, shiny), asset)| (pid, shiny, asset))
        .collect();
    entries.sort_by_key(|(id, shiny, _)| (*id, *shiny));
    let bin_bytes = encode_sprite_pack(&entries)?;
    write_atomic(&path, &bin_bytes)?;
    Ok(added)
}

/// Downloads ONLY the missing sprites for a cached generation pack (with retry + fallback URLs)
/// and atomically merges them into `gen{N}_sprites.bin`.
pub fn repair_missing_pack_sprites(
    packs_dir: &Path,
    gen_num: u8,
    missing: &[(u16, bool)],
    on_progress: impl FnMut(usize, usize) + Send,
) -> Result<usize> {
    if missing.is_empty() {
        return Ok(0);
    }
    let total = missing.len();
    let next_idx = AtomicUsize::new(0);
    let completed = AtomicUsize::new(0);
    let progress_cb = Mutex::new(on_progress);
    let fetched: Mutex<Vec<(u16, bool, SpriteAsset)>> = Mutex::new(Vec::with_capacity(total));

    let workers = 6usize.min(total);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                let agent = ureq::AgentBuilder::new()
                    .timeout_read(Duration::from_secs(20))
                    .timeout_connect(Duration::from_secs(10))
                    .build();
                loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= total {
                        return;
                    }
                    let (pid, shiny) = missing[idx];
                    if let Some(asset) = fetch_sprite_with_retry(&agent, pid, shiny, None)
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

    let additions = fetched.into_inner().unwrap_or_default();
    if additions.is_empty() {
        return Ok(0);
    }
    merge_and_save_pack_sprites(packs_dir, gen_num, additions)
}

fn write_atomic(dest: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_extension("tmp");
    fs::write(&tmp, data)?;
    fs::rename(&tmp, dest)?;
    Ok(())
}

/// Builds ordered multi-CDN candidate URLs for a Pokemon sprite so an outage or 503 on
/// `raw.githubusercontent.com` immediately succeeds via `cdn.jsdelivr.net` (and vice versa).
pub fn sprite_candidate_urls(
    pid: u16,
    shiny: bool,
    poke_json: Option<&Value>,
) -> Vec<String> {
    let sub = if shiny { "shiny/" } else { "" };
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

/// Fetches a Pokemon sprite PNG with fast multi-CDN failover and retry/backoff.
fn fetch_sprite_with_retry(
    agent: &ureq::Agent,
    pid: u16,
    shiny: bool,
    poke_json: Option<&Value>,
) -> Option<SpriteAsset> {
    let urls = sprite_candidate_urls(pid, shiny, poke_json);
    let backoffs_ms = [0u64, 350, 900];
    for url in &urls {
        for &wait_ms in &backoffs_ms {
            if wait_ms > 0 {
                std::thread::sleep(Duration::from_millis(wait_ms));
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
                        return Some(sprite);
                    }
                }
                Err(ureq::Error::Status(404, _)) => {
                    // 404 won't resolve on retry; jump directly to next fallback URL
                    break;
                }
                Err(ureq::Error::Status(503, _)) if wait_ms > 0 => {
                    // Fail over quickly to the next CDN host if this host stays 503
                    break;
                }
                Err(_) => {
                    // Transient rate-limit (429), 5xx, or connection reset -> retry after backoff
                }
            }
        }
    }
    None
}

type SpriteEntry = (u16, bool, SpriteAsset);

fn fetch_one_species(
    agent: &ureq::Agent,
    pid: u16,
    info: &GenerationInfo,
    chain_cache: &Mutex<HashMap<String, Value>>,
) -> Result<(Species, Vec<SpriteEntry>)> {
    let pokemon_url = format!("https://pokeapi.co/api/v2/pokemon/{pid}");
    let species_url = format!("https://pokeapi.co/api/v2/pokemon-species/{pid}");

    let poke_json: Value = agent
        .get(&pokemon_url)
        .set("User-Agent", "poke-cli-wrapper/0.1")
        .call()
        .with_context(|| format!("Failed to fetch {pokemon_url}"))?
        .into_json()?;

    let sp_json: Value = agent
        .get(&species_url)
        .set("User-Agent", "poke-cli-wrapper/0.1")
        .call()
        .with_context(|| format!("Failed to fetch {species_url}"))?
        .into_json()?;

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

    let evolutions = fetch_evolutions_cached(agent, &sp_json, pid, chain_cache).unwrap_or_default();

    let mut sprites = Vec::with_capacity(2);
    for shiny in [false, true] {
        if let Some(sprite) = fetch_sprite_with_retry(agent, pid, shiny, Some(&poke_json)) {
            sprites.push((pid, shiny, sprite));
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
    ))
}

fn fetch_evolutions_cached(
    agent: &ureq::Agent,
    sp_json: &Value,
    pid: u16,
    cache: &Mutex<HashMap<String, Value>>,
) -> Result<Vec<EvolutionRule>> {
    let chain_url = match sp_json["evolution_chain"]["url"].as_str() {
        Some(url) => url,
        None => return Ok(Vec::new()),
    };

    let cached_val = cache.lock().ok().and_then(|m| m.get(chain_url).cloned());
    let chain_json = if let Some(v) = cached_val {
        v
    } else {
        let fetched: Value = agent
            .get(chain_url)
            .set("User-Agent", "poke-cli-wrapper/0.1")
            .call()?
            .into_json()?;
        if let Ok(mut map) = cache.lock() {
            map.insert(chain_url.to_string(), fetched.clone());
        }
        fetched
    };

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
