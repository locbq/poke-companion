use crate::config::AppPaths;
use crate::pet;
use crate::sprites::{SpriteAsset, SpriteBank};
use anyhow::Result;
use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use image::AnimationDecoder;
use image::codecs::gif::GifDecoder;
use std::collections::HashMap;
use std::fs;
use std::io::Cursor;

pub struct AnimatedSprite {
    pub frames: Vec<TextureHandle>,
    pub delays_ms: Vec<u32>,
    pub total_ms: u32,
    pub width: u32,
    pub height: u32,
}

impl AnimatedSprite {
    pub fn frame_at(&self, elapsed_ms: u64) -> &TextureHandle {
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
}

/// GPU texture cache ensuring every Pokemon pixel sprite and official Gen 5 animated GIF
/// renders razor-sharp with `TextureOptions::NEAREST` on HiDPI/Retina displays.
#[derive(Default)]
pub struct TextureBank {
    static_cache: HashMap<(u16, bool), TextureHandle>,
    silhouette_cache: HashMap<(u16, [u8; 4]), TextureHandle>,
    gif_cache: HashMap<(u16, bool), AnimatedSprite>,
    gif_failed: HashMap<(u16, bool), bool>,
    ball_cache: HashMap<String, TextureHandle>,
}

impl TextureBank {
    pub fn clear(&mut self) {
        self.static_cache.clear();
        self.silhouette_cache.clear();
        self.gif_cache.clear();
        self.gif_failed.clear();
        self.ball_cache.clear();
    }

    /// Invalidates only textures whose species ID falls within `start_id..=end_id`.
    pub fn invalidate_species_range(&mut self, start_id: u16, end_id: u16) {
        self.static_cache
            .retain(|&(id, _), _| id < start_id || id > end_id);
        self.silhouette_cache
            .retain(|&(id, _), _| id < start_id || id > end_id);
        self.gif_cache
            .retain(|&(id, _), _| id < start_id || id > end_id);
        self.gif_failed
            .retain(|&(id, _), _| id < start_id || id > end_id);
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
        if let Some(tex) = self.static_cache.get(&key) {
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
        if let Some(tex) = self.silhouette_cache.get(&key) {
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

    /// Returns the current official Gen 5 animated GIF frame if cached (prefetching in background),
    /// gracefully falling back to the bundled full-native crisp pixel sprite.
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
        if let Some(anim) = self.gif_cache.get(&key) {
            return anim.frame_at(elapsed_ms).clone();
        }

        if !self.gif_failed.contains_key(&key)
            && let Some(gif_path) = pet::animated_gif_or_prefetch(paths, species_id, shiny)
        {
            match fs::read(&gif_path).and_then(|bytes| {
                decode_trimmed_gif_frames(&bytes)
                    .map_err(|e| std::io::Error::other(e.to_string()))
            }) {
                Ok((w, h, raw_frames)) if !raw_frames.is_empty() => {
                    let mut frames = Vec::with_capacity(raw_frames.len());
                    let mut delays_ms = Vec::with_capacity(raw_frames.len());
                    let mut total_ms = 0u32;
                    for (idx, (rgba, delay)) in raw_frames.into_iter().enumerate() {
                        let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                        let tex = ctx.load_texture(
                            format!("poke_gif_{species_id}_{}_{idx}", if shiny { 1 } else { 0 }),
                            img,
                            TextureOptions::NEAREST,
                        );
                        frames.push(tex);
                        delays_ms.push(delay);
                        total_ms = total_ms.saturating_add(delay);
                    }
                    let anim = AnimatedSprite {
                        frames,
                        delays_ms,
                        total_ms,
                        width: w,
                        height: h,
                    };
                    let handle = anim.frame_at(elapsed_ms).clone();
                    self.gif_cache.insert(key, anim);
                    return handle;
                }
                _ => {
                    self.gif_failed.insert(key, true);
                }
            }
        }

        self.get_static(ctx, sprites, species_id, shiny)
    }

    /// Returns a crisp `NEAREST` pixel-art Poké Ball / Great Ball / Ultra Ball texture.
    pub fn get_ball(
        &mut self,
        ctx: &egui::Context,
        sprites: &SpriteBank,
        ball_key: &str,
    ) -> TextureHandle {
        if let Some(tex) = self.ball_cache.get(ball_key) {
            return tex.clone();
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

/// Decodes a GIF byte buffer and crops every frame to the shared union non-transparent bounding box
/// so animated Pokemon sprites fill the floating window cleanly without frame-to-frame jitter.
pub fn decode_trimmed_gif_frames(bytes: &[u8]) -> Result<DecodedGifFrames> {
    let decoder = GifDecoder::new(Cursor::new(bytes))?;
    let frames = decoder.into_frames().collect_frames()?;
    if frames.is_empty() {
        anyhow::bail!("GIF has no frames");
    }

    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;

    for frame in &frames {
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

    let mut out = Vec::with_capacity(frames.len());
    for frame in frames {
        let (num, den) = frame.delay().numer_denom_ms();
        let delay = num.checked_div(den).map_or(90, |ms| ms.clamp(35, 600));
        let buf = frame.buffer();
        let (bw, bh) = buf.dimensions();
        let mut rgba = vec![0u8; (crop_w * crop_h * 4) as usize];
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

    Ok((crop_w, crop_h, out))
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
