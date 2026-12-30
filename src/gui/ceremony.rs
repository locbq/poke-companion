use crate::config::AppPaths;
use crate::data::Pokedex;
use crate::data::species::PokemonType;
use crate::game::evolution::PendingEvolution;
use crate::gui::macos_overlay::{ensure_overlay_transparency, screen_bounds_for_point};
use crate::gui::pet_viewport::type_badge_size;
use crate::gui::textures::{TextureBank, fit_sprite_size};
use crate::sprites::SpriteBank;
use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Stroke, StrokeKind, Vec2};
use std::time::Instant;

const FLASH_DURATION_SECS: f32 = 2.65;
const TOTAL_DURATION_SECS: f32 = 6.6;

pub struct EvolutionCeremony {
    pub pending: PendingEvolution,
    pub from_name: String,
    pub to_name: String,
    pub is_shiny: bool,
    pub to_primary_rgb: [u8; 3],
    pub to_types: Vec<PokemonType>,
    pub started_at: Instant,
    pub committed: bool,
    pub cancelled: bool,
    pub dismissed: bool,
}

pub enum CeremonyOutcome {
    Running,
    CommitNow,
    Cancelled,
    Finished,
}

impl EvolutionCeremony {
    pub fn new(pending: PendingEvolution, pokedex: &Pokedex, is_shiny: bool) -> Self {
        let from_name = pokedex
            .get(pending.from_species_id)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| "Pokemon".to_string());
        let to_sp = pokedex.get(pending.to_species_id);
        let to_name = to_sp
            .map(|s| s.name.clone())
            .unwrap_or_else(|| "Pokemon".to_string());
        let ptype = to_sp
            .map(|s| s.primary_type())
            .unwrap_or(PokemonType::Normal);
        let (r, g, b) = ptype.rgb();
        let to_types = to_sp.map(|s| s.types.clone()).unwrap_or_default();

        Self {
            pending,
            from_name,
            to_name,
            is_shiny,
            to_primary_rgb: [r, g, b],
            to_types,
            started_at: Instant::now(),
            committed: false,
            cancelled: false,
            dismissed: false,
        }
    }

    pub fn elapsed(&self) -> f32 {
        self.started_at.elapsed().as_secs_f32()
    }

    pub fn tick_outcome(&self) -> CeremonyOutcome {
        if self.cancelled {
            return CeremonyOutcome::Cancelled;
        }
        let t = self.elapsed();
        if !self.committed && t >= FLASH_DURATION_SECS {
            return CeremonyOutcome::CommitNow;
        }
        if self.dismissed || t >= TOTAL_DURATION_SECS {
            return CeremonyOutcome::Finished;
        }
        CeremonyOutcome::Running
    }

    /// Renders the centered ~360x340 frosted Evolution Ceremony viewport with pulsing elemental aura,
    /// orbiting 4-point sparkles, silhouette flash, golden burst ring, and animated reveal.
    pub fn render_viewport(
        &mut self,
        root_ctx: &egui::Context,
        paths: &AppPaths,
        sprites: &SpriteBank,
        textures: &mut TextureBank,
        pet_outer_rect: Rect,
        elapsed_ms: u64,
    ) {
        let win_w = 368.0;
        let win_h = 348.0;
        let fallback_mon = root_ctx
            .input(|i| i.viewport().monitor_size)
            .unwrap_or(Vec2::new(1440.0, 900.0));
        let screen = screen_bounds_for_point(
            pet_outer_rect.center(),
            root_ctx.pixels_per_point(),
            fallback_mon,
        );
        let pos = Pos2::new(
            (screen.center().x - win_w * 0.5).clamp(screen.left() + 10.0, (screen.right() - win_w - 10.0).max(screen.left() + 10.0)),
            (screen.center().y - win_h * 0.5).clamp(screen.top() + 10.0, (screen.bottom() - win_h - 10.0).max(screen.top() + 10.0)),
        );

        let builder = egui::ViewportBuilder::default()
            .with_title("Evolution Ceremony")
            .with_inner_size([win_w, win_h])
            .with_position(pos)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_resizable(false)
            .with_taskbar(false);

        root_ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("poke_evo_ceremony"),
            builder,
            |vp_ui, _class| {
                let ctx = vp_ui.ctx().clone();
                let ctx = &ctx;
                ensure_overlay_transparency("Evolution Ceremony");
                ctx.request_repaint_after(std::time::Duration::from_millis(16));
                let t = self.elapsed();
                let is_reveal = t >= FLASH_DURATION_SECS;
                let reveal_t = (t - FLASH_DURATION_SECS).max(0.0);

                if ctx.input(|i| {
                    i.viewport().close_requested() || i.key_pressed(egui::Key::Escape)
                }) {
                    if is_reveal {
                        self.dismissed = true;
                    } else {
                        self.cancelled = true;
                    }
                    return;
                }

                let [tr, tg, tb] = self.to_primary_rgb;

                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(vp_ui, |ui| {
                        let rect = ui.max_rect().shrink(4.0);
                        let painter = ui.painter().clone();

                        // 1. Dark frosted glass rounded card with glowing elemental border
                        painter.rect_filled(
                            rect,
                            CornerRadius::same(20),
                            Color32::from_rgba_unmultiplied(15, 20, 32, 240),
                        );
                        let border_pulse = (0.65 + 0.35 * (t * 4.5).sin()).clamp(0.3, 1.0);
                        painter.rect_stroke(
                            rect,
                            CornerRadius::same(20),
                            Stroke::new(
                                2.2_f32,
                                Color32::from_rgba_unmultiplied(
                                    tr,
                                    tg,
                                    tb,
                                    (235.0 * border_pulse) as u8,
                                ),
                            ),
                            StrokeKind::Inside,
                        );

                        // Subtle inner top highlight
                        painter.rect_stroke(
                            rect.shrink(2.5),
                            CornerRadius::same(18),
                            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 24)),
                            StrokeKind::Inside,
                        );

                        let center = Pos2::new(rect.center().x, rect.top() + 148.0);

                        // 2. Concentric pulsing elemental aura glow behind sprite
                        let aura_scale = if is_reveal {
                            1.15 + 0.08 * (reveal_t * 3.5).sin()
                        } else {
                            0.75 + 0.35 * (t / FLASH_DURATION_SECS) + 0.08 * (t * 7.0).sin()
                        };
                        for (mult, alpha) in [(94.0, 26u8), (68.0, 44u8), (44.0, 72u8)] {
                            painter.circle_filled(
                                center,
                                mult * aura_scale,
                                Color32::from_rgba_unmultiplied(tr, tg, tb, alpha),
                            );
                        }

                        // 3. Orbiting twinkling 4-point sparkle stars
                        let num_stars = 8usize;
                        for idx in 0..num_stars {
                            let angle = (idx as f32 / num_stars as f32) * std::f32::consts::TAU
                                + t * if is_reveal { 1.1 } else { 2.4 };
                            let orbit_r = if is_reveal {
                                84.0 + 10.0 * ((t * 2.5) + idx as f32).sin()
                            } else {
                                72.0 - 18.0 * (t / FLASH_DURATION_SECS)
                                    + 8.0 * ((t * 4.0) + idx as f32).cos()
                            };
                            let star_pos = Pos2::new(
                                center.x + angle.cos() * orbit_r,
                                center.y + angle.sin() * (orbit_r * 0.72),
                            );
                            let twinkle = (0.45 + 0.55 * (t * 6.5 + idx as f32 * 1.3).sin()).clamp(0.2, 1.0);
                            let star_col = if idx % 2 == 0 {
                                Color32::from_rgba_unmultiplied(255, 224, 102, (240.0 * twinkle) as u8)
                            } else {
                                Color32::from_rgba_unmultiplied(255, 255, 255, (220.0 * twinkle) as u8)
                            };
                            draw_sparkle_star(&painter, star_pos, 7.5 * twinkle, star_col);
                        }

                        // 4. Big crisp 3x-4x NEAREST Pokemon sprite (flashing silhouettes -> full reveal)
                        let (tex, pop_scale) = if !is_reveal {
                            let prog = (t / FLASH_DURATION_SECS).clamp(0.0, 1.0);
                            let freq = 6.0 + prog * 18.0;
                            let phase = (t * freq).sin();
                            let tex = if phase > 0.35 {
                                textures.get_silhouette(
                                    ctx,
                                    sprites,
                                    self.pending.to_species_id,
                                    [255, 244, 196, 255],
                                )
                            } else if phase < -0.25 {
                                textures.get_silhouette(
                                    ctx,
                                    sprites,
                                    self.pending.from_species_id,
                                    [255, 255, 255, 255],
                                )
                            } else if prog > 0.7 {
                                textures.get_static(
                                    ctx,
                                    sprites,
                                    self.pending.to_species_id,
                                    self.is_shiny,
                                )
                            } else {
                                textures.get_static(
                                    ctx,
                                    sprites,
                                    self.pending.from_species_id,
                                    self.is_shiny,
                                )
                            };
                            let pulse = 1.0 + 0.06 * phase.abs();
                            (tex, pulse)
                        } else {
                            let tex = textures.get_animated_or_static(
                                ctx,
                                paths,
                                sprites,
                                self.pending.to_species_id,
                                self.is_shiny,
                                elapsed_ms,
                            );
                            // Crisp spring pop-in over first 0.4s
                            let spring = if reveal_t < 0.4 {
                                let p = reveal_t / 0.4;
                                0.72 + 0.36 * (1.0 - (1.0 - p).powi(3))
                                    + 0.08 * (p * std::f32::consts::PI).sin()
                            } else {
                                1.0 + 0.02 * (reveal_t * 3.0).sin()
                            };
                            (tex, spring)
                        };

                        let base_sz = fit_sprite_size(&tex, 138.0, 138.0);
                        let draw_sz = base_sz * pop_scale;
                        let img_rect = Rect::from_center_size(center, draw_sz);
                        painter.image(
                            tex.id(),
                            img_rect,
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::WHITE,
                        );

                        // 5. Golden-white burst ring right at reveal moment
                        if is_reveal && reveal_t < 0.75 {
                            let p = reveal_t / 0.75;
                            let ring_r = 24.0 + p * 140.0;
                            let alpha = ((1.0 - p) * 235.0) as u8;
                            painter.circle_stroke(
                                center,
                                ring_r,
                                Stroke::new(
                                    6.0 * (1.0 - p) + 1.0,
                                    Color32::from_rgba_unmultiplied(255, 240, 170, alpha),
                                ),
                            );
                            let flash_a = ((1.0 - (p * 1.8).min(1.0)) * 180.0) as u8;
                            if flash_a > 0 {
                                painter.rect_filled(
                                    rect,
                                    CornerRadius::same(20),
                                    Color32::from_rgba_unmultiplied(255, 250, 224, flash_a),
                                );
                            }
                        }

                        // 6. Header text
                        let title_text = if is_reveal {
                            "★  CONGRATULATIONS!  ★"
                        } else {
                            "EVOLUTION IN PROGRESS"
                        };
                        painter.text(
                            Pos2::new(rect.center().x, rect.top() + 26.0),
                            Align2::CENTER_CENTER,
                            title_text,
                            FontId::proportional(14.5),
                            Color32::from_rgb(255, 214, 74),
                        );

                        // 7. Caption + Type badges + Action button at bottom
                        let caption = if is_reveal {
                            format!("{} evolved into {}!", self.from_name, self.to_name)
                        } else {
                            format!("What? {} is evolving!", self.from_name)
                        };
                        painter.text(
                            Pos2::new(rect.center().x, rect.bottom() - 96.0),
                            Align2::CENTER_CENTER,
                            caption,
                            FontId::proportional(15.5),
                            Color32::from_rgb(244, 247, 255),
                        );

                        if is_reveal {
                            // Draw official Gen IX Type badges + +125 PokeCoins
                            let pill_y = rect.bottom() - 68.0;
                            let badge_h = 20.0;
                            let badge_gap = 8.0;
                            let reward_gap = 12.0;
                            let reward_w = 50.0;

                            let resolved: Vec<(PokemonType, Option<egui::TextureHandle>, Vec2)> =
                                self.to_types
                                    .iter()
                                    .map(|&ty| {
                                        let tex = textures.get_type_badge(ctx, ty);
                                        let sz = if tex.is_some() {
                                            type_badge_size(tex.as_ref(), badge_h)
                                        } else {
                                            Vec2::new(68.0, badge_h)
                                        };
                                        (ty, tex, sz)
                                    })
                                    .collect();

                            let badges_w: f32 = resolved.iter().map(|(_, _, sz)| sz.x).sum::<f32>()
                                + badge_gap * (resolved.len().saturating_sub(1) as f32);
                            let total_w = if resolved.is_empty() {
                                reward_w
                            } else {
                                badges_w + reward_gap + reward_w
                            };
                            let mut cur_x = rect.center().x - total_w * 0.5;
                            for (idx, (ty, tex, sz)) in resolved.into_iter().enumerate() {
                                if idx > 0 {
                                    cur_x += badge_gap;
                                }
                                let badge_rect = Rect::from_min_size(
                                    Pos2::new(cur_x, pill_y - sz.y * 0.5),
                                    sz,
                                );
                                if let Some(t) = tex {
                                    painter.image(
                                        t.id(),
                                        badge_rect,
                                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                        Color32::WHITE,
                                    );
                                } else {
                                    let (r, g, b) = ty.rgb();
                                    painter.rect_filled(
                                        badge_rect,
                                        CornerRadius::same(10),
                                        Color32::from_rgb(r, g, b),
                                    );
                                    painter.text(
                                        badge_rect.center(),
                                        Align2::CENTER_CENTER,
                                        ty.label(),
                                        FontId::proportional(10.5),
                                        Color32::from_rgb(18, 20, 28),
                                    );
                                }
                                cur_x += sz.x;
                            }
                            if !self.to_types.is_empty() {
                                cur_x += reward_gap;
                            }
                            painter.text(
                                Pos2::new(cur_x + reward_w * 0.5, pill_y),
                                Align2::CENTER_CENTER,
                                "+125P",
                                FontId::proportional(13.0),
                                Color32::from_rgb(255, 214, 74),
                            );
                        }

                        // Action button region (Cancel mid-flash | Awesome! post-reveal)
                        let btn_rect = Rect::from_center_size(
                            Pos2::new(rect.center().x, rect.bottom() - 28.0),
                            Vec2::new(124.0, 30.0),
                        );
                        let btn_resp = ui.allocate_rect(btn_rect, egui::Sense::click());
                        let hovered = btn_resp.hovered();
                        let (btn_fill, btn_text, btn_fg) = if is_reveal {
                            (
                                if hovered {
                                    Color32::from_rgb(255, 224, 96)
                                } else {
                                    Color32::from_rgb(245, 198, 58)
                                },
                                "Awesome!",
                                Color32::from_rgb(18, 22, 34),
                            )
                        } else {
                            (
                                if hovered {
                                    Color32::from_rgba_unmultiplied(230, 82, 82, 230)
                                } else {
                                    Color32::from_rgba_unmultiplied(72, 82, 108, 210)
                                },
                                "Cancel",
                                Color32::from_rgb(240, 244, 255),
                            )
                        };
                        painter.rect_filled(btn_rect, CornerRadius::same(15), btn_fill);
                        painter.text(
                            btn_rect.center(),
                            Align2::CENTER_CENTER,
                            btn_text,
                            FontId::proportional(13.0),
                            btn_fg,
                        );

                        if btn_resp.clicked() {
                            if is_reveal {
                                self.dismissed = true;
                            } else {
                                self.cancelled = true;
                            }
                        } else if is_reveal
                            && reveal_t > 0.65
                            && ui.input(|i| i.pointer.any_click())
                        {
                            self.dismissed = true;
                        }
                    });
            },
        );
    }
}

/// Decomposes a 4-point sparkle star centered at `c` with radius `r` into 4 non-overlapping
/// strictly convex kites fanning from `c` (avoiding concave `Shape::convex_polygon` corruption
/// and avoiding double-alpha overlap on translucent colors).
pub fn sparkle_star_kites(c: Pos2, r: f32) -> [[Pos2; 4]; 4] {
    let inner = r * 0.28;
    let top = Pos2::new(c.x, c.y - r);
    let right = Pos2::new(c.x + r, c.y);
    let bot = Pos2::new(c.x, c.y + r);
    let left = Pos2::new(c.x - r, c.y);
    let ne = Pos2::new(c.x + inner, c.y - inner);
    let se = Pos2::new(c.x + inner, c.y + inner);
    let sw = Pos2::new(c.x - inner, c.y + inner);
    let nw = Pos2::new(c.x - inner, c.y - inner);
    [
        [c, nw, top, ne],
        [c, ne, right, se],
        [c, se, bot, sw],
        [c, sw, left, nw],
    ]
}

pub fn draw_sparkle_star(painter: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    if !r.is_finite() || r <= 0.0 {
        return;
    }
    for kite in sparkle_star_kites(c, r) {
        painter.add(egui::Shape::convex_polygon(
            kite.to_vec(),
            color,
            Stroke::NONE,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cross_2d(a: Pos2, b: Pos2, c: Pos2) -> f32 {
        (b.x - a.x) * (c.y - b.y) - (b.y - a.y) * (c.x - b.x)
    }

    fn quad_area(q: &[Pos2; 4]) -> f32 {
        let mut sum = 0.0_f32;
        for i in 0..4 {
            let p1 = q[i];
            let p2 = q[(i + 1) % 4];
            sum += p1.x * p2.y - p2.x * p1.y;
        }
        0.5 * sum.abs()
    }

    #[test]
    fn sparkle_star_kites_are_strictly_convex_and_partition_star_area() {
        let center = Pos2::new(50.0, 80.0);
        let r = 10.0_f32;
        let inner = r * 0.28;
        let kites = sparkle_star_kites(center, r);

        let mut total_area = 0.0_f32;
        for kite in &kites {
            assert_eq!(kite[0], center);
            // Every consecutive corner turn must have strictly positive cross product (CW in screen coords).
            for i in 0..4 {
                let a = kite[i];
                let b = kite[(i + 1) % 4];
                let c = kite[(i + 2) % 4];
                let cp = cross_2d(a, b, c);
                assert!(
                    cp > 0.0,
                    "kite corner {i} must be strictly convex, got cross={cp} for {kite:?}"
                );
            }
            total_area += quad_area(kite);
        }

        // Exact area of 4-point star = 4 * (r * inner) = 4 * 10 * 2.8 = 112.0 (zero overlap!).
        let expected_area = 4.0 * r * inner;
        assert!(
            (total_area - expected_area).abs() < 1e-3,
            "expected exact non-overlapping star area {expected_area}, got {total_area}"
        );
    }
}
