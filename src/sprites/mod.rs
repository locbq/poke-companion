use anyhow::{Context, Result, bail};
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};

use crate::data::packs;
use crate::data::species::PokemonType;

/// Normalized lower-body footprint metrics (`0.0..=1.0`) derived from opaque pixels in the
/// bottom ~35% of the resting sprite weighted by full-column body mass, so wide wings and
/// drooping tails do not over-stretch or misalign the ground shadow.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpriteFootprint {
    /// Horizontal center of the lower-body/feet footprint (`0.20..=0.80`).
    pub center_x: f32,
    /// Horizontal span of the lower-body/feet footprint (`0.28..=0.84`).
    pub width_ratio: f32,
    /// Normalized bottom baseline of the feet inside the footprint (`0.0..=1.0`).
    pub bottom_ratio: f32,
}

impl Default for SpriteFootprint {
    fn default() -> Self {
        Self {
            center_x: 0.5,
            width_ratio: 0.52,
            bottom_ratio: 1.0,
        }
    }
}

/// Computes `(center_x, width_ratio, core_col_start, core_col_end)` from per-column lower-band
/// and full-height opacity counts, weighting each column by `lower^2 * full` so legs/feet under
/// main torso mass dominate over thin protruding tails or wingtips.
pub fn footprint_from_columns(
    width: usize,
    lower_cols: &[f64],
    full_cols: &[f64],
    fallback_center_x: f32,
) -> (f32, f32, usize, usize) {
    if width == 0 || lower_cols.len() < width || full_cols.len() < width {
        return (fallback_center_x.clamp(0.20, 0.80), 0.52, 0, width);
    }
    let mut weights = Vec::with_capacity(width);
    let mut total_w = 0.0_f64;
    let mut weighted_x = 0.0_f64;
    for x in 0..width {
        let lc = lower_cols[x].max(0.0);
        let fc = full_cols[x].max(0.0);
        let wt = lc * lc * fc;
        weights.push(wt);
        if wt > 0.0 {
            weighted_x += (x as f64 + 0.5) * wt;
            total_w += wt;
        }
    }
    if total_w <= 0.0 {
        return (fallback_center_x.clamp(0.20, 0.80), 0.52, 0, width);
    }

    let quantile = |q: f64| -> f64 {
        let target = total_w * q;
        let mut acc = 0.0_f64;
        for (x, &wt) in weights.iter().enumerate() {
            if wt > 0.0 && acc + wt >= target {
                let frac = ((target - acc) / wt).clamp(0.0, 1.0);
                return (x as f64 + frac) / width as f64;
            }
            acc += wt;
        }
        1.0
    };

    let center_x = ((weighted_x / total_w) / width as f64).clamp(0.20, 0.80) as f32;
    let p06 = quantile(0.06);
    let p94 = quantile(0.94);
    let width_ratio = (p94 - p06).clamp(0.28, 0.84) as f32;
    let fx0 = (quantile(0.10) * width as f64)
        .floor()
        .clamp(0.0, (width - 1) as f64) as usize;
    let fx1 = (quantile(0.90) * width as f64)
        .ceil()
        .clamp((fx0 + 1) as f64, width as f64) as usize;
    (center_x, width_ratio, fx0, fx1)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpriteAsset {
    pub width: u8,
    pub height: u8,
    /// Opaque RGB palette (at most 255 entries). Pixel index `0` = transparent; `i >= 1` -> `palette[i - 1]`.
    pub palette: Vec<(u8, u8, u8)>,
    /// Row-major `width * height` 1-byte palette indices (~4x more memory-efficient than RGBA/Option).
    pub pixels: Vec<u8>,
}

impl SpriteAsset {
    pub fn pixel(&self, x: usize, y: usize) -> Option<(u8, u8, u8)> {
        if x >= self.width as usize || y >= self.height as usize {
            return None;
        }
        let idx = self.pixels[y * self.width as usize + x];
        if idx == 0 {
            None
        } else {
            self.palette.get((idx - 1) as usize).copied()
        }
    }

    /// Computes the horizontal visual body center (`0.25..=0.75`, normalized to sprite width)
    /// weighted by squared column opacity so thin asymmetric tails/flames do not pull the
    /// Pokémon's body off-center from the shadow and `! Wild <name>` pill beneath it.
    pub fn visual_center_x(&self) -> f32 {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 {
            return 0.5;
        }
        let mut weighted_x = 0.0_f64;
        let mut total_weight = 0.0_f64;
        for x in 0..w {
            let mut col_opaque = 0u64;
            for y in 0..h {
                if self.pixels[y * w + x] != 0 {
                    col_opaque += 1;
                }
            }
            if col_opaque > 0 {
                let weight = (col_opaque * col_opaque) as f64;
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
    /// so ground shadows hug the Pokémon's feet instead of stretching across wide wings or tails.
    pub fn footprint(&self) -> SpriteFootprint {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 {
            return SpriteFootprint::default();
        }
        let Some(y0) = (0..h).find(|&y| (0..w).any(|x| self.pixels[y * w + x] != 0)) else {
            return SpriteFootprint::default();
        };
        let y1 = (y0..h)
            .rev()
            .find(|&y| (0..w).any(|x| self.pixels[y * w + x] != 0))
            .map(|y| y + 1)
            .unwrap_or(h);
        let span_h = y1.saturating_sub(y0).max(1);
        let band_start = (y0 + ((span_h as f32) * 0.65).floor() as usize).min(y1.saturating_sub(1));

        let mut lower_cols = vec![0.0_f64; w];
        let mut full_cols = vec![0.0_f64; w];
        for y in y0..y1 {
            let row_off = y * w;
            let in_lower = y >= band_start;
            for x in 0..w {
                if self.pixels[row_off + x] != 0 {
                    full_cols[x] += 1.0;
                    if in_lower {
                        lower_cols[x] += 1.0;
                    }
                }
            }
        }

        let (center_x, width_ratio, fx0, fx1) =
            footprint_from_columns(w, &lower_cols, &full_cols, self.visual_center_x());

        let mut col_bots = Vec::with_capacity(fx1.saturating_sub(fx0));
        for x in fx0..fx1 {
            if let Some(y) = (y0..y1).rev().find(|&y| self.pixels[y * w + x] != 0) {
                col_bots.push(y + 1);
            }
        }
        let rest_bot_ratio = (y1 as f32 / h as f32).clamp(0.15, 1.0);
        let bottom_ratio = if col_bots.is_empty() {
            rest_bot_ratio
        } else {
            col_bots.sort_unstable();
            let idx = (col_bots.len() - 1) * 85 / 100;
            let raw = col_bots[idx] as f32 / h as f32;
            let min_bot = (rest_bot_ratio - 0.12).max(0.15);
            raw.clamp(min_bot, rest_bot_ratio)
        };

        SpriteFootprint {
            center_x,
            width_ratio,
            bottom_ratio,
        }
    }

    /// Constructs a compact indexed `SpriteAsset` from optional RGB pixels (useful for procedural sprites & tests).
    pub fn from_optional_rgb(width: u8, height: u8, raw: &[Option<(u8, u8, u8)>]) -> Self {
        let mut palette: Vec<(u8, u8, u8)> = Vec::new();
        let mut color_map: HashMap<(u8, u8, u8), u8> = HashMap::new();
        let mut pixels = Vec::with_capacity(raw.len());

        for px in raw {
            match px {
                None => pixels.push(0),
                Some(rgb) => {
                    if let Some(&idx) = color_map.get(rgb) {
                        pixels.push(idx);
                    } else if palette.len() < 255 {
                        palette.push(*rgb);
                        let idx = palette.len() as u8;
                        color_map.insert(*rgb, idx);
                        pixels.push(idx);
                    } else {
                        let best = palette
                            .iter()
                            .enumerate()
                            .min_by_key(|(_, (pr, pg, pb))| {
                                let dr = rgb.0 as i32 - *pr as i32;
                                let dg = rgb.1 as i32 - *pg as i32;
                                let db = rgb.2 as i32 - *pb as i32;
                                dr * dr + dg * dg + db * db
                            })
                            .map(|(i, _)| (i + 1) as u8)
                            .unwrap_or(1);
                        pixels.push(best);
                    }
                }
            }
        }

        Self {
            width,
            height,
            palette,
            pixels,
        }
    }
}

fn shop_item_sprite_id(item_key: &str) -> Option<u16> {
    match item_key {
        "poke_ball" => Some(1),
        "great_ball" => Some(2),
        "ultra_ball" => Some(3),
        "fire_stone" => Some(4),
        "water_stone" => Some(5),
        "thunder_stone" => Some(6),
        "leaf_stone" => Some(7),
        "moon_stone" => Some(8),
        "sun_stone" => Some(9),
        "prism_stone" => Some(10),
        "link_cable" => Some(11),
        "everstone" => Some(12),
        "kings_rock" => Some(13),
        "metal_coat" => Some(14),
        "dragon_scale" => Some(15),
        "upgrade" => Some(16),
        "deep_sea_tooth" => Some(17),
        "deep_sea_scale" => Some(18),
        "protector" => Some(19),
        "electirizer" => Some(20),
        "magmarizer" => Some(21),
        "dubious_disc" => Some(22),
        "reaper_cloth" => Some(23),
        "prism_scale" => Some(24),
        "sachet" => Some(25),
        "whipped_dream" => Some(26),
        "master_ball" => Some(27),
        "premier_ball" => Some(28),
        "heal_ball" => Some(29),
        "net_ball" => Some(30),
        "dive_ball" => Some(31),
        "nest_ball" => Some(32),
        "repeat_ball" => Some(33),
        "timer_ball" => Some(34),
        "luxury_ball" => Some(35),
        "quick_ball" => Some(36),
        "dusk_ball" => Some(37),
        "dream_ball" => Some(38),
        "beast_ball" => Some(39),
        "fast_ball" => Some(40),
        "level_ball" => Some(41),
        "lure_ball" => Some(42),
        "heavy_ball" => Some(43),
        "love_ball" => Some(44),
        "friend_ball" => Some(45),
        "moon_ball" => Some(46),
        "safari_ball" => Some(47),
        "sport_ball" => Some(48),
        "cherish_ball" => Some(49),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct SpriteBank {
    /// Per-generation sprite maps (index `gen_num - 1` for `gen_num` in `1..=9`).
    gens: [Option<HashMap<(u16, bool), SpriteAsset>>; 9],
    /// Official bundled PokéAPI PokéMart item sprites (26 balls, evolution stones, trade items, Everstone).
    items: HashMap<u16, SpriteAsset>,
    pokeball: SpriteAsset,
}

impl SpriteBank {
    /// Loads bundled offline sprites for `enabled_generations` plus all 49 official PokéMart item sprites.
    pub fn load(enabled_generations: &[u8]) -> Result<Self> {
        let mut raw_items = HashMap::new();
        decode_sprite_pack(packs::bundled_items_sprites_bin(), &mut raw_items)
            .context("Failed to decode bundled official item sprites pack")?;
        let items: HashMap<u16, SpriteAsset> = raw_items
            .into_iter()
            .map(|((id, _), sp)| (id, sp))
            .collect();
        let pokeball = items
            .get(&1)
            .cloned()
            .unwrap_or_else(|| build_pokeball_sprite((225, 50, 50)));

        let mut bank = Self {
            gens: std::array::from_fn(|_| None),
            items,
            pokeball,
        };
        for gen_num in packs::normalize_enabled_generations(enabled_generations) {
            bank.ensure_generation(gen_num)?;
        }
        Ok(bank)
    }

    /// Decodes `gen_num` from its bundled offline `PKSP` pack if not already resident in memory.
    pub fn ensure_generation(&mut self, gen_num: u8) -> Result<()> {
        if !(1..=9).contains(&gen_num) {
            return Ok(());
        }
        let slot = (gen_num - 1) as usize;
        if self.gens[slot].is_some() {
            return Ok(());
        }
        let bin = packs::bundled_sprites_bin(gen_num)
            .with_context(|| format!("Missing bundled Gen {gen_num} sprite pack"))?;
        let mut map = HashMap::new();
        decode_sprite_pack(bin, &mut map)
            .with_context(|| format!("Failed to decode bundled Gen {gen_num} sprite pack"))?;
        if gen_num == 9 {
            apply_shiny_fallbacks(&mut map);
        }
        self.gens[slot] = Some(map);
        Ok(())
    }

    /// Ensures the generations owning every species in `species_ids` are loaded (so caught/active
    /// Pokémon from a toggled-off generation still render their true pixel sprites).
    pub fn ensure_species_loaded(&mut self, species_ids: impl IntoIterator<Item = u16>) {
        let mut needed = HashSet::new();
        for id in species_ids {
            if let Some(g) = packs::generation_for_species(id) {
                needed.insert(g);
            }
        }
        for g in needed {
            let _ = self.ensure_generation(g);
        }
    }

    /// Synchronizes resident sprite tables with `enabled_generations` plus any generation needed
    /// by `keep_species`, unloading unused generations to reclaim RAM.
    pub fn sync_generations(
        &mut self,
        enabled_generations: &[u8],
        keep_species: &[u16],
    ) -> Result<()> {
        let mut keep_gens: HashSet<u8> = packs::normalize_enabled_generations(enabled_generations)
            .into_iter()
            .collect();
        for &id in keep_species {
            if let Some(g) = packs::generation_for_species(id) {
                keep_gens.insert(g);
            }
        }
        for gen_num in packs::ALL_GENERATIONS {
            let slot = (gen_num - 1) as usize;
            if keep_gens.contains(&gen_num) {
                self.ensure_generation(gen_num)?;
            } else {
                self.gens[slot] = None;
            }
        }
        Ok(())
    }

    pub fn has(&self, species_id: u16, shiny: bool) -> bool {
        let Some(gen_num) = packs::generation_for_species(species_id) else {
            return false;
        };
        self.gens[(gen_num - 1) as usize]
            .as_ref()
            .is_some_and(|m| m.contains_key(&(species_id, shiny)))
    }

    pub fn get(&self, species_id: u16, shiny: bool) -> &SpriteAsset {
        if let Some(gen_num) = packs::generation_for_species(species_id)
            && let Some(map) = self.gens[(gen_num - 1) as usize].as_ref()
        {
            if let Some(sp) = map.get(&(species_id, shiny)) {
                return sp;
            }
            if shiny
                && let Some(sp) = map.get(&(species_id, false))
            {
                return sp;
            }
        }
        &self.pokeball
    }

    /// Returns the official bundled PokéAPI item sprite for any PokéMart item key.
    pub fn item_sprite(&self, item_key: &str) -> Option<&SpriteAsset> {
        let id = shop_item_sprite_id(item_key)?;
        self.items.get(&id)
    }

    /// Returns the official bundled PokéAPI Poké Ball / Great Ball / Ultra Ball sprite.
    pub fn pokeball_for(&self, ball_item: &str) -> SpriteAsset {
        self.item_sprite(ball_item)
            .cloned()
            .unwrap_or_else(|| self.pokeball.clone())
    }

    pub fn count(&self) -> usize {
        self.gens
            .iter()
            .filter_map(|g| g.as_ref().map(HashMap::len))
            .sum()
    }
}

/// Decodes the bundled offline official Gen IX Scarlet & Violet type badge PNG into full RGBA8
/// pixels, preserving smooth anti-aliased edges for HiDPI rendering.
pub fn decode_type_badge_rgba(ty: PokemonType) -> Result<(u32, u32, Vec<u8>)> {
    let png_bytes = packs::bundled_type_badge_png(ty);
    let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)
        .with_context(|| format!("Failed to decode official type badge PNG for {}", ty.label()))?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        bail!("Official type badge PNG for {} has zero dimensions", ty.label());
    }
    Ok((w, h, rgba.into_raw()))
}

// These seven shipped records duplicate the normal art. Keep outlines, transparency and
// shading and tint the characteristic colors only until a distinct source is bundled.
fn apply_shiny_fallbacks(map: &mut HashMap<(u16, bool), SpriteAsset>) {
    for id in [922, 933, 940, 949, 953, 954, 981] {
        let (Some(normal), Some(shiny)) = (map.get(&(id, false)), map.get(&(id, true))) else {
            continue;
        };
        if (normal.width, normal.height) != (shiny.width, shiny.height)
            || (0..normal.height as usize).any(|y| {
                (0..normal.width as usize).any(|x| normal.pixel(x, y) != shiny.pixel(x, y))
            })
        {
            continue;
        }
        for color in &mut map.get_mut(&(id, true)).unwrap().palette {
            let (r, g, b) = *color;
            *color = match id {
                922 if r > g && g > b => (r, b, g),
                933 if r > g && g > b => (r.saturating_add(38), g.saturating_add(28), b / 2),
                940 if b >= r && b > g => (b, r, g),
                949 if g > b && r > b => (r, b, g),
                953 if r > b && g > b => (r.saturating_add(70), g.saturating_add(46), b / 2),
                954 if b > r && g > r => (b, g, r / 2),
                981 if r > g && g > b => (b, g, r),
                _ => *color,
            };
        }
    }
}

pub fn decode_sprite_pack(
    bytes: &[u8],
    out: &mut HashMap<(u16, bool), SpriteAsset>,
) -> Result<()> {
    if bytes.len() < 7 || &bytes[0..4] != b"PKSP" {
        bail!("Invalid PKSP sprite pack header");
    }
    let version = bytes[4];
    if version != 1 {
        bail!("Unsupported PKSP version {version}");
    }
    let count = u16::from_le_bytes([bytes[5], bytes[6]]) as usize;

    let mut decoder = ZlibDecoder::new(&bytes[7..]);
    let mut raw = Vec::new();
    decoder.read_to_end(&mut raw)?;

    let mut cursor = 0usize;
    for _ in 0..count {
        if cursor + 6 > raw.len() {
            bail!("Truncated PKSP entry header");
        }
        let pid = u16::from_le_bytes([raw[cursor], raw[cursor + 1]]);
        let variant = raw[cursor + 2];
        let width = raw[cursor + 3];
        let height = raw[cursor + 4];
        let palette_len = raw[cursor + 5] as usize;
        cursor += 6;

        let pal_bytes = palette_len * 3;
        if cursor + pal_bytes > raw.len() {
            bail!("Truncated PKSP palette");
        }
        let mut palette = Vec::with_capacity(palette_len);
        for i in 0..palette_len {
            let base = cursor + i * 3;
            palette.push((raw[base], raw[base + 1], raw[base + 2]));
        }
        cursor += pal_bytes;

        let px_len = width as usize * height as usize;
        if cursor + px_len > raw.len() {
            bail!("Truncated PKSP pixel data");
        }
        let pixels = raw[cursor..cursor + px_len].to_vec();
        cursor += px_len;

        out.insert(
            (pid, variant != 0),
            SpriteAsset {
                width,
                height,
                palette,
                pixels,
            },
        );
    }

    Ok(())
}

pub fn encode_sprite_pack(entries: &[(u16, bool, SpriteAsset)]) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    for (pid, shiny, sprite) in entries {
        if sprite.palette.len() > 255 {
            bail!("Sprite palette exceeds 255 colors");
        }
        raw.extend_from_slice(&pid.to_le_bytes());
        raw.push(if *shiny { 1 } else { 0 });
        raw.push(sprite.width);
        raw.push(sprite.height);
        raw.push(sprite.palette.len() as u8);
        for (r, g, b) in &sprite.palette {
            raw.push(*r);
            raw.push(*g);
            raw.push(*b);
        }
        raw.extend_from_slice(&sprite.pixels);
    }

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(&raw)?;
    let compressed = encoder.finish()?;

    let mut out = Vec::with_capacity(7 + compressed.len());
    out.extend_from_slice(b"PKSP");
    out.push(1);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&compressed);
    Ok(out)
}

fn build_ball_from_pattern(
    pattern: &[&str],
    top_rgb: (u8, u8, u8),
    accent_rgb: (u8, u8, u8),
) -> SpriteAsset {
    let h = pattern.len();
    let w = 14usize;
    let mut raw = Vec::with_capacity(w * h);
    for row in pattern {
        let chars: Vec<char> = row.chars().collect();
        for x in 0..w {
            let ch = chars.get(x).copied().unwrap_or('.');
            let px = match ch {
                'O' => Some((24, 26, 34)),
                'T' => Some(top_rgb),
                'A' => Some(accent_rgb),
                'W' => Some((245, 246, 250)),
                'G' => Some((195, 202, 214)),
                _ => None,
            };
            raw.push(px);
        }
    }
    SpriteAsset::from_optional_rgb(w as u8, h as u8, &raw)
}

/// Fallback 14x14 pixel art Poké Ball (official PokéAPI item sprites are bundled in `items_sprites.bin`).
pub fn build_pokeball_sprite(top_rgb: (u8, u8, u8)) -> SpriteAsset {
    const PATTERN: &[&str] = &[
        "....OOOOOO....",
        "..OOTTTTTTOO..",
        ".OTTTWWTTTTTO.",
        ".OTTTWTTTTTTO.",
        "OTTTTTTTTTTTTO",
        "OTTTTTTTTTTTTO",
        "OOOOOOWWOOOOOO",
        "OOOOOWWWOOOOOO",
        "OWWWWWWWWWWWWO",
        "OWWWWWWWWWWWWO",
        ".OWWWWWWWWWWO.",
        ".OWGGWWWWWWWO.",
        "..OOWWWWWWOO..",
        "....OOOOOO....",
    ];
    build_ball_from_pattern(PATTERN, top_rgb, top_rgb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_sprite_footprint_hugs_feet_and_ignores_thin_protruding_tail() {
        let w = 40u8;
        let h = 32u8;
        let mut raw = vec![None; (w as usize) * (h as usize)];
        let body = Some((240, 140, 60));
        // Thick torso + legs at x=10..22, y=0..30
        for y in 0..30usize {
            for x in 10..22usize {
                raw[y * (w as usize) + x] = body;
            }
        }
        // Thin drooping tail sticking far right at x=24..40, y=29..32
        for y in 29..32usize {
            for x in 24..40usize {
                raw[y * (w as usize) + x] = body;
            }
        }
        let sprite = SpriteAsset::from_optional_rgb(w, h, &raw);
        let fp = sprite.footprint();
        assert!(
            (fp.center_x - 0.40).abs() < 0.05,
            "expected footprint center near 0.40, got {}",
            fp.center_x
        );
        assert!(
            fp.width_ratio < 0.42,
            "expected compact footprint width (<0.42), got {}",
            fp.width_ratio
        );
        assert!(
            (fp.bottom_ratio - (30.0 / 32.0)).abs() < 0.04,
            "expected feet bottom near {}, got {}",
            30.0 / 32.0,
            fp.bottom_ratio
        );
    }

    #[test]
    fn bundled_gen1_sprites_produce_sane_footprints() {
        let bank = SpriteBank::load(&[1]).unwrap();
        for id in [1u16, 6, 25, 143] {
            let fp = bank.get(id, false).footprint();
            assert!((0.20..=0.80).contains(&fp.center_x), "id={id} center={}", fp.center_x);
            assert!((0.28..=0.84).contains(&fp.width_ratio), "id={id} width={}", fp.width_ratio);
            assert!((0.80..=1.0).contains(&fp.bottom_ratio), "id={id} bottom={}", fp.bottom_ratio);
        }
    }
}
