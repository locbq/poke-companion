use anyhow::{Context, Result, bail};
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::Path;

use crate::data::packs;

const GEN1_SPRITES_BIN: &[u8] = include_bytes!("../../assets/gen1_sprites.bin");

#[derive(Debug, Clone)]
pub struct SpriteAsset {
    pub width: u8,
    pub height: u8,
    /// Row-major `width * height`, where `None` is transparent and `Some((r,g,b))` is opaque.
    pub pixels: Vec<Option<(u8, u8, u8)>>,
}

impl SpriteAsset {
    pub fn pixel(&self, x: usize, y: usize) -> Option<(u8, u8, u8)> {
        if x >= self.width as usize || y >= self.height as usize {
            return None;
        }
        self.pixels[y * self.width as usize + x]
    }
}

#[derive(Debug, Clone)]
pub struct SpriteBank {
    sprites: HashMap<(u16, bool), SpriteAsset>,
    pokeball: SpriteAsset,
}

impl SpriteBank {
    pub fn load(packs_dir: &Path, enabled_generations: &[u8]) -> Result<Self> {
        let mut sprites = HashMap::new();
        if !GEN1_SPRITES_BIN.is_empty() {
            decode_sprite_pack(GEN1_SPRITES_BIN, &mut sprites)
                .context("Failed to decode bundled Gen 1 sprite pack")?;
        }

        for &gen_num in enabled_generations {
            if gen_num <= 1 {
                continue;
            }
            if let Ok(extra) = packs::load_cached_pack_sprites(packs_dir, gen_num) {
                sprites.extend(extra);
            }
        }

        Ok(Self {
            sprites,
            pokeball: build_pokeball_sprite((225, 50, 50)),
        })
    }

    /// Swaps only the sprites belonging to `gen_num` without re-decoding Gen 1 or other packs.
    pub fn replace_generation(&mut self, gen_num: u8, entries: HashMap<(u16, bool), SpriteAsset>) {
        if let Some(info) = packs::gen_info(gen_num) {
            self.sprites
                .retain(|&(id, _), _| id < info.start_id || id > info.end_id);
        }
        self.sprites.extend(entries);
    }

    /// Removes sprites belonging to `gen_num` (never removes bundled Gen 1).
    pub fn remove_generation(&mut self, gen_num: u8) {
        if gen_num <= 1 {
            return;
        }
        if let Some(info) = packs::gen_info(gen_num) {
            self.sprites
                .retain(|&(id, _), _| id < info.start_id || id > info.end_id);
        }
    }

    pub fn has(&self, species_id: u16, shiny: bool) -> bool {
        self.sprites.contains_key(&(species_id, shiny))
    }

    pub fn get(&self, species_id: u16, shiny: bool) -> &SpriteAsset {
        self.sprites
            .get(&(species_id, shiny))
            .or_else(|| self.sprites.get(&(species_id, false)))
            .unwrap_or(&self.pokeball)
    }

    pub fn pokeball_for(&self, ball_item: &str) -> SpriteAsset {
        match ball_item {
            "great_ball" => build_pokeball_sprite((56, 130, 235)),
            "ultra_ball" => build_pokeball_sprite((55, 55, 65)),
            _ => self.pokeball.clone(),
        }
    }

    #[allow(dead_code)]
    pub fn count(&self) -> usize {
        self.sprites.len()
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
        let mut pixels = Vec::with_capacity(px_len);
        for &idx in &raw[cursor..cursor + px_len] {
            if idx == 0 {
                pixels.push(None);
            } else {
                pixels.push(palette.get((idx - 1) as usize).copied());
            }
        }
        cursor += px_len;

        out.insert(
            (pid, variant != 0),
            SpriteAsset {
                width,
                height,
                pixels,
            },
        );
    }

    Ok(())
}

pub fn encode_sprite_pack(entries: &[(u16, bool, SpriteAsset)]) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    for (pid, shiny, sprite) in entries {
        let mut palette: Vec<(u8, u8, u8)> = Vec::new();
        let mut color_map: HashMap<(u8, u8, u8), u8> = HashMap::new();
        let mut indexed = Vec::with_capacity(sprite.pixels.len());

        for px in &sprite.pixels {
            match px {
                None => indexed.push(0),
                Some(rgb) => {
                    if let Some(&idx) = color_map.get(rgb) {
                        indexed.push(idx);
                    } else if palette.len() < 255 {
                        palette.push(*rgb);
                        let idx = palette.len() as u8;
                        color_map.insert(*rgb, idx);
                        indexed.push(idx);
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
                        indexed.push(best);
                    }
                }
            }
        }

        raw.extend_from_slice(&pid.to_le_bytes());
        raw.push(if *shiny { 1 } else { 0 });
        raw.push(sprite.width);
        raw.push(sprite.height);
        raw.push(palette.len() as u8);
        for (r, g, b) in &palette {
            raw.push(*r);
            raw.push(*g);
            raw.push(*b);
        }
        raw.extend_from_slice(&indexed);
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

/// Crisp 14x14 pixel art Poké Ball used for catch animations and fallback rendering.
pub fn build_pokeball_sprite(top_rgb: (u8, u8, u8)) -> SpriteAsset {
    const PATTERN: &[&str] = &[
        "....OOOOOO....",
        "..OORRRRRROO..",
        ".ORRRWWRRRRRO.",
        ".ORRRWRRRRRRO.",
        "ORRRRRRRRRRRRO",
        "ORRRRRRRRRRRRO",
        "OOOOOOWWOOOOOO",
        "OOOOOWWWOOOOOO",
        "OWWWWWWWWWWWO.",
        "OWWWWWWWWWWWWO",
        ".OWWWWWWWWWWO.",
        ".OWWGGWWWWWW..",
        "..OOWWWWWWO...",
        "....OOOOOO....",
    ];
    let h = PATTERN.len();
    let w = 14usize;
    let mut pixels = Vec::with_capacity(w * h);
    for row in PATTERN {
        let chars: Vec<char> = row.chars().collect();
        for x in 0..w {
            let ch = chars.get(x).copied().unwrap_or('.');
            let px = match ch {
                'O' => Some((28, 28, 34)),
                'R' => Some(top_rgb),
                'W' => Some((245, 245, 248)),
                'G' => Some((195, 200, 210)),
                _ => None,
            };
            pixels.push(px);
        }
    }
    SpriteAsset {
        width: w as u8,
        height: h as u8,
        pixels,
    }
}
