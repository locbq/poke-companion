use crate::config::{AppConfig, AppPaths, PacingPreset};
use crate::data::Pokedex;
use crate::data::species::{PokemonType, Species, pretty_item_key};
use crate::db::models::{CaughtPokemon, TrainerSnapshot};
use crate::game::encounter::{
    CatchOutcome, build_catch_context_now, effective_ball_catch_bonus, format_countdown,
    wild_remaining_secs,
};
use crate::game::evolution::PendingEvolution;
use crate::game::shop::{
    QUICK_BUY_KEYS, all_pokeball_items, ball_short_label, find_shop_item, format_price,
};
use crate::game::{exp_progress_in_level, streak_multiplier};
use crate::gui::ceremony::draw_sparkle_star;
use crate::gui::hub::HubTab;
use crate::gui::macos_overlay::{ensure_overlay_transparency, screen_bounds_for_point};
use crate::gui::textures::{
    PetSizePreset, TextureBank, fit_sprite_size, pet_native_sprite_size,
    pet_native_sprite_size_for_dims,
};
use crate::gui::{GuiAction, HeartParticle};
use crate::pet::speech::SpeechTone;
use crate::signals::CompanionMood;
use crate::signals::connectors::app_display_name;
use crate::signals::task_context::{ActiveTaskDisplay, TaskPhase};
use crate::sprites::{SpriteBank, SpriteFootprint};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Stroke, StrokeKind, Vec2,
};
use std::time::Instant;

pub const CATCH_ANIM_REVEAL_SECS: f32 = 1.9;
pub const CATCH_ANIM_TOTAL_SECS: f32 = 3.2;

pub struct GuiCatchAnim {
    pub outcome: CatchOutcome,
    pub species_name: String,
    pub started_at: Instant,
    pub revealed: bool,
}

impl GuiCatchAnim {
    pub fn elapsed(&self) -> f32 {
        self.started_at.elapsed().as_secs_f32()
    }

    pub fn should_reveal_at(&self, elapsed_secs: f32) -> bool {
        !self.revealed && elapsed_secs >= CATCH_ANIM_REVEAL_SECS
    }

    pub fn should_reveal(&self) -> bool {
        self.should_reveal_at(self.elapsed())
    }

    pub fn is_finished(&self) -> bool {
        self.elapsed() >= CATCH_ANIM_TOTAL_SECS
    }
}

fn rect_needs_geom_sync(last: Option<(Pos2, Vec2)>, pos: Pos2, size: Vec2) -> bool {
    last.is_none_or(|(p, s)| (p - pos).length_sq() > 1.0 || (s - size).length_sq() > 1.0)
}

fn speech_bubble_alpha(age: f32, lifetime: f32) -> f32 {
    if age < 0.15 {
        (age / 0.15).clamp(0.03, 1.0)
    } else if age > lifetime - 0.8 {
        ((lifetime - age) / 0.8).clamp(0.0, 1.0)
    } else {
        1.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GroundShadowLayout {
    pub center: Pos2,
    pub size: Vec2,
    pub peak_alpha: u8,
}

/// Computes the grounded, bob-decoupled feathered elliptical shadow layout for a floating
/// Pokémon sprite. The shadow stays anchored on the steady ground plane while subtly
/// contracting and softening whenever the sprite lifts upward during idle bobbing or jumps.
pub fn pet_ground_shadow_layout(
    full: Rect,
    steady_sprite_rect: Rect,
    footprint: SpriteFootprint,
    bob_y: f32,
) -> GroundShadowLayout {
    let draw_sz = steady_sprite_rect.size();
    let base_w =
        (draw_sz.x * footprint.width_ratio * 1.55).clamp(34.0, (draw_sz.x * 0.96).max(34.0));
    let base_h = (base_w * 0.27).clamp(12.0, 38.0);

    // Negative bob_y means the Pokémon lifted upward above the steady ground baseline.
    let lift = (-bob_y / 10.0).clamp(-0.22, 1.0);
    let scale = (1.0 - lift * 0.16).clamp(0.76, 1.04);
    let opacity_mult = (1.0 - lift * 0.30).clamp(0.60, 1.06);

    let shadow_w = base_w * scale;
    let shadow_h = base_h * scale;
    let peak_alpha = (132.0 * opacity_mult).round().clamp(64.0, 148.0) as u8;

    let ground_y = steady_sprite_rect.top() + draw_sz.y * footprint.bottom_ratio;
    let raw_cy = ground_y - base_h * 0.14;
    let min_cy = steady_sprite_rect.top() + draw_sz.y * 0.55;
    let max_cy = (full.bottom() - 2.0 - shadow_h * 0.5).max(min_cy);
    let shadow_cy = raw_cy.clamp(min_cy, max_cy);

    let raw_cx = steady_sprite_rect.left() + draw_sz.x * footprint.center_x;
    let half_w = shadow_w * 0.5;
    let min_cx = full.left() + 2.0 + half_w;
    let max_cx = (full.right() - 2.0 - half_w).max(min_cx);
    let shadow_cx = raw_cx.clamp(min_cx, max_cx);

    GroundShadowLayout {
        center: Pos2::new(shadow_cx, shadow_cy),
        size: Vec2::new(shadow_w, shadow_h),
        peak_alpha,
    }
}

fn draw_ground_shadow(
    painter: &egui::Painter,
    shadow_tex: &egui::TextureHandle,
    layout: GroundShadowLayout,
) {
    let rect = Rect::from_center_size(layout.center, layout.size);
    // Texture stores premultiplied black (0, 0, 0, a_tex); white-alpha tint scales alpha
    // linearly without introducing any RGB shift.
    let tint = Color32::from_white_alpha(layout.peak_alpha);
    painter.image(
        shadow_tex.id(),
        rect,
        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
        tint,
    );
}

fn pet_sprite_hit_rect(sprite_rect: Rect, wild_pill_rect: Option<Rect>) -> Rect {
    let mut hit_rect = sprite_rect.expand(6.0);
    if let Some(w_rect) = wild_pill_rect {
        let max_bottom = (w_rect.top() - 2.0).max(hit_rect.top() + 8.0);
        hit_rect.max.y = hit_rect.max.y.min(max_bottom);
    }
    hit_rect
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextSubmenu {
    None,
    SwitchPartner,
    QuickBuy,
    PetSize,
    Pacing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ContextMenuLayoutKey {
    submenu: ContextSubmenu,
    ready_evos_count: usize,
    box_count: usize,
}

pub struct ContextMenuState {
    pub open: bool,
    pub opened_at: Instant,
    pub last_inside_at: Instant,
    pub last_applied_rect: Option<(Pos2, Vec2)>,
    pub submenu: ContextSubmenu,
    measured_height: Option<(ContextMenuLayoutKey, f32)>,
}

impl Default for ContextMenuState {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            open: false,
            opened_at: now,
            last_inside_at: now,
            last_applied_rect: None,
            submenu: ContextSubmenu::None,
            measured_height: None,
        }
    }
}

const CONTEXT_MENU_MAX_HEIGHT: f32 = 630.0;
const CONTEXT_MENU_VERTICAL_CHROME: f32 = 22.0; // outer shrink(3) * 2 + inner shrink(8) * 2

fn estimate_context_menu_height(
    submenu: ContextSubmenu,
    ready_evos_count: usize,
    box_count: usize,
) -> f32 {
    let mut extra_h = 0.0_f32;
    if ready_evos_count > 0 {
        extra_h += (ready_evos_count.min(4) as f32) * 27.0 + 9.0;
    }
    match submenu {
        ContextSubmenu::None => {}
        ContextSubmenu::SwitchPartner => {
            extra_h += (box_count.clamp(1, 24) as f32) * 27.0;
        }
        ContextSubmenu::QuickBuy => extra_h += 4.0 * 27.0,
        ContextSubmenu::PetSize => extra_h += 4.0 * 27.0,
        ContextSubmenu::Pacing => extra_h += 3.0 * 27.0,
    }
    (402.0 + extra_h).min(CONTEXT_MENU_MAX_HEIGHT)
}

/// Computes a tight, bob-free visual bounding rectangle in global screen coordinates around the
/// rendered Pokémon sprite (plus the glowing `↑ Evolve` or `! Wild` pill when present) so the
/// Hover Stats Card and Speech Bubble sit snugly right above the Pokémon's head rather than
/// floating above the transparent upper padding of the pet window.
pub fn pet_visual_anchor_rect(
    pet_outer_rect: Rect,
    sprite_height: f32,
    has_evolve_pill: bool,
    has_wild_pill: bool,
) -> Rect {
    let steady_sprite_top =
        (pet_outer_rect.bottom() - 26.0 - sprite_height).max(pet_outer_rect.top());
    let anchor_top = if has_evolve_pill {
        (pet_outer_rect.top() + 4.0).min(steady_sprite_top - 4.0)
    } else {
        (steady_sprite_top - 4.0).max(pet_outer_rect.top())
    };
    let anchor_bottom = if has_wild_pill {
        pet_outer_rect.bottom()
    } else {
        (pet_outer_rect.bottom() - 16.0).max(anchor_top + 16.0)
    };
    Rect::from_min_max(
        Pos2::new(pet_outer_rect.left(), anchor_top),
        Pos2::new(pet_outer_rect.right(), anchor_bottom),
    )
}

/// Computes the multi-monitor-safe position for the Hover Stats Card above (or below) `pet_rect`
/// clamped strictly inside `screen` (works identically for negative X/Y secondary monitors).
pub fn position_hover_card(pet_rect: Rect, card_size: Vec2, screen: Rect) -> Pos2 {
    let margin = 10.0;
    let max_x = (screen.right() - card_size.x - margin).max(screen.left() + margin);
    let x = (pet_rect.center().x - card_size.x * 0.5).clamp(screen.left() + margin, max_x);

    let above_y = pet_rect.top() - card_size.y - 6.0;
    let max_y = (screen.bottom() - card_size.y - margin).max(screen.top() + margin);
    let y = if above_y >= screen.top() + margin {
        above_y
    } else {
        (pet_rect.bottom() + 6.0).clamp(screen.top() + margin, max_y)
    };
    Pos2::new(x, y)
}

/// Computes the multi-monitor-safe position for the Right-Click Context Menu beside `pet_rect`
/// clamped strictly inside `screen`.
pub fn position_context_menu(pet_rect: Rect, menu_size: Vec2, screen: Rect) -> Pos2 {
    let margin = 10.0;
    let pref_x = if pet_rect.right() + menu_size.x + margin <= screen.right() {
        pet_rect.right() + 6.0
    } else {
        (pet_rect.left() - menu_size.x - 6.0).max(screen.left() + margin)
    };
    let max_x = (screen.right() - menu_size.x - margin).max(screen.left() + margin);
    let x = pref_x.clamp(screen.left() + margin, max_x);

    let max_y = (screen.bottom() - menu_size.y - margin).max(screen.top() + margin);
    let y = pet_rect.top().clamp(screen.top() + margin, max_y);
    Pos2::new(x, y)
}

/// Computes the multi-monitor-safe position for the Floating Comic Speech Bubble right above
/// (or below if near the top edge) `pet_rect`, clamped strictly inside `screen`.
/// Returns `(bubble_top_left, tail_at_bottom)`.
pub fn position_speech_bubble(pet_rect: Rect, bubble_size: Vec2, screen: Rect) -> (Pos2, bool) {
    let margin = 10.0;
    let max_x = (screen.right() - bubble_size.x - margin).max(screen.left() + margin);
    let x = (pet_rect.center().x - bubble_size.x * 0.5).clamp(screen.left() + margin, max_x);

    let above_y = pet_rect.top() - bubble_size.y - 2.0;
    let max_y = (screen.bottom() - bubble_size.y - margin).max(screen.top() + margin);
    if above_y >= screen.top() + margin {
        (Pos2::new(x, above_y), true)
    } else {
        let below_y = (pet_rect.bottom() + 2.0).clamp(screen.top() + margin, max_y);
        (Pos2::new(x, below_y), false)
    }
}

/// Speech bubble lifetime in seconds.
pub const SPEECH_BUBBLE_LIFETIME_SECS: f32 = 6.0;

/// Maximum wrapped lines rendered inside the floating comic speech bubble before ellipsizing.
pub const SPEECH_BUBBLE_MAX_LINES: usize = 4;

/// Builds a shared `LayoutJob` for measuring and painting the floating comic speech bubble,
/// allowing up to 4 wrapped lines and cleanly ellipsizing any overflow with `'…'`.
pub fn speech_bubble_layout_job(
    text: &str,
    font_id: FontId,
    color: Color32,
    max_width: f32,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::single_section(
        text.to_string(),
        egui::TextFormat::simple(font_id, color),
    );
    job.wrap = egui::text::TextWrapping {
        max_width: max_width.max(40.0),
        max_rows: SPEECH_BUBBLE_MAX_LINES,
        break_anywhere: false,
        overflow_character: Some('…'),
    };
    job
}

/// Renders a dedicated transparent, click-through comic-style speech bubble viewport above the pet.
/// Never clips on Small/Medium pet sizes and automatically flips below near the top screen edge.
pub fn render_speech_bubble(
    root_ctx: &egui::Context,
    rctx: &PetRenderCtx<'_>,
    pet_outer_rect: Rect,
    last_applied_rect: &mut Option<(Pos2, Vec2)>,
) {
    let Some((toast_txt, age, tone)) = rctx.toast else {
        *last_applied_rect = None;
        return;
    };
    if !rctx.pet_visible {
        *last_applied_rect = None;
        return;
    }

    let lifetime = SPEECH_BUBBLE_LIFETIME_SECS;
    let alpha = speech_bubble_alpha(age, lifetime);
    if alpha <= 0.02 {
        *last_applied_rect = None;
        return;
    }

    let font_id = FontId::proportional(12.0);
    let max_text_w = 260.0_f32;
    let text_sz = root_ctx.fonts_mut(|fonts| {
        let job = speech_bubble_layout_job(toast_txt, font_id.clone(), Color32::WHITE, max_text_w);
        fonts.layout_job(job).size()
    });

    let tail_h = 8.0_f32;
    let pad_x = 13.0_f32;
    let pad_y = 8.0_f32;
    let outer_pad = 3.0_f32;
    let box_w = (text_sz.x + pad_x * 2.0).clamp(96.0, max_text_w + pad_x * 2.0);
    let box_h = (text_sz.y + pad_y * 2.0).clamp(28.0, 112.0);
    let vp_sz = Vec2::new(
        (box_w + outer_pad * 2.0).ceil(),
        (box_h + tail_h + outer_pad * 2.0).ceil(),
    );

    let fallback_mon = root_ctx
        .input(|i| i.viewport().monitor_size)
        .unwrap_or(Vec2::new(1440.0, 900.0));
    let screen = screen_bounds_for_point(
        pet_outer_rect.center(),
        root_ctx.pixels_per_point(),
        fallback_mon,
    );
    let (bubble_pos, tail_at_bottom) = position_speech_bubble(pet_outer_rect, vp_sz, screen);

    let is_gold = tone == SpeechTone::Milestone || toast_txt.contains('★');
    let is_snag = tone == SpeechTone::Snag;
    let accent = if is_gold {
        (255u8, 214u8, 74u8)
    } else if is_snag {
        (255u8, 134u8, 92u8)
    } else {
        rctx.snapshot
            .active_partner
            .as_ref()
            .and_then(|p| rctx.pokedex.get(p.species_id))
            .map(|s| s.primary_type().rgb())
            .unwrap_or((92, 220, 240))
    };

    let builder = egui::ViewportBuilder::default()
        .with_title("Pet Speech")
        .with_inner_size(vp_sz)
        .with_position(bubble_pos)
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_resizable(false)
        .with_taskbar(false)
        .with_active(false)
        .with_mouse_passthrough(true);

    let txt_owned = toast_txt.to_string();
    let pet_cx = pet_outer_rect.center().x;
    let needs_geom_sync = rect_needs_geom_sync(*last_applied_rect, bubble_pos, vp_sz);

    root_ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of("poke_pet_speech"),
        builder,
        |vp_ui, _class| {
            let ctx = vp_ui.ctx().clone();
            let ctx = &ctx;
            ensure_overlay_transparency("Pet Speech");
            if needs_geom_sync {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(bubble_pos));
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vp_sz));
                *last_applied_rect = Some((bubble_pos, vp_sz));
            }
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(vp_ui, |ui| {
                    let full = ui.max_rect();
                    let painter = ui.painter();

                    let box_rect = if tail_at_bottom {
                        Rect::from_min_max(
                            Pos2::new(full.left() + outer_pad, full.top() + outer_pad),
                            Pos2::new(
                                full.right() - outer_pad,
                                full.bottom() - outer_pad - tail_h,
                            ),
                        )
                    } else {
                        Rect::from_min_max(
                            Pos2::new(
                                full.left() + outer_pad,
                                full.top() + outer_pad + tail_h,
                            ),
                            Pos2::new(full.right() - outer_pad, full.bottom() - outer_pad),
                        )
                    };

                    let fill_col =
                        Color32::from_rgba_unmultiplied(18, 24, 38, (242.0 * alpha) as u8);
                    let border_col = Color32::from_rgba_unmultiplied(
                        accent.0,
                        accent.1,
                        accent.2,
                        (220.0 * alpha) as u8,
                    );
                    let text_col = if is_gold {
                        Color32::from_rgba_unmultiplied(255, 234, 138, (255.0 * alpha) as u8)
                    } else if is_snag {
                        Color32::from_rgba_unmultiplied(255, 220, 200, (255.0 * alpha) as u8)
                    } else {
                        Color32::from_rgba_unmultiplied(238, 244, 255, (255.0 * alpha) as u8)
                    };

                    // Speech pointer triangle aimed at the pet center
                    let local_cx = (pet_cx - bubble_pos.x)
                        .clamp(box_rect.left() + 18.0, box_rect.right() - 18.0);
                    let (p_left, p_right, p_tip) = if tail_at_bottom {
                        (
                            Pos2::new(local_cx - 6.0, box_rect.bottom() - 1.5),
                            Pos2::new(local_cx + 6.0, box_rect.bottom() - 1.5),
                            Pos2::new(local_cx, box_rect.bottom() + tail_h - 1.0),
                        )
                    } else {
                        (
                            Pos2::new(local_cx - 6.0, box_rect.top() + 1.5),
                            Pos2::new(local_cx + 6.0, box_rect.top() + 1.5),
                            Pos2::new(local_cx, box_rect.top() - tail_h + 1.0),
                        )
                    };

                    painter.rect_filled(box_rect, CornerRadius::same(13), fill_col);
                    painter.rect_stroke(
                        box_rect,
                        CornerRadius::same(13),
                        Stroke::new(1.3_f32, border_col),
                        StrokeKind::Inside,
                    );

                    // Draw tail fill on top of seam, plus its two outer stroke edges
                    painter.add(egui::Shape::convex_polygon(
                        vec![p_left, p_right, p_tip],
                        fill_col,
                        Stroke::NONE,
                    ));
                    painter.line_segment([p_left, p_tip], Stroke::new(1.3_f32, border_col));
                    painter.line_segment([p_right, p_tip], Stroke::new(1.3_f32, border_col));

                    // Centered wrapped text inside the comic bubble (up to 4 lines, ellipsized cleanly)
                    let text_rect = box_rect.shrink2(Vec2::new(pad_x - 2.0, pad_y - 2.0));
                    let wrap_w = max_text_w.min(text_rect.width().max(40.0));
                    let galley = ui.ctx().fonts_mut(|fonts| {
                        let job = speech_bubble_layout_job(
                            &txt_owned,
                            font_id.clone(),
                            text_col,
                            wrap_w,
                        );
                        fonts.layout_job(job)
                    });
                    let pos = Pos2::new(
                        text_rect.center().x - galley.size().x * 0.5,
                        text_rect.center().y - galley.size().y * 0.5,
                    );
                    painter.galley(pos, galley, text_col);
                });
        },
    );
}

pub fn pet_window_size(pet_size: &str) -> Vec2 {
    match PetSizePreset::from_key(pet_size) {
        PetSizePreset::Small => Vec2::new(132.0, 148.0),
        PetSizePreset::Medium => Vec2::new(158.0, 174.0),
        PetSizePreset::Large => Vec2::new(194.0, 212.0),
        PetSizePreset::ExtraLarge => Vec2::new(224.0, 244.0),
    }
}

/// Computes tight dynamic transparent window dimensions around a rendered floating pet sprite,
/// preserving headroom for the top `↑ Evolve` pill, celebrating jumps, shadow, and bottom
/// `! Wild <name>` pill while keeping click/hover area snug on small Pokémon.
pub fn pet_window_size_for_sprite(sprite_size: Vec2) -> Vec2 {
    let w = (sprite_size.x + 28.0).ceil().max(124.0);
    let h = (sprite_size.y + 64.0).ceil().max(118.0);
    Vec2::new(w, h)
}

/// Computes the initial floating pet window size at startup from the active partner's bundled
/// sprite (falling back to preset defaults when no starter has been picked yet).
pub fn initial_pet_window_size(
    pet_size: &str,
    sprite: Option<&crate::sprites::SpriteAsset>,
) -> Vec2 {
    if let Some(sp) = sprite {
        let draw_sz = pet_native_sprite_size_for_dims(
            Vec2::new(sp.width as f32, sp.height as f32),
            pet_size,
            false,
        );
        pet_window_size_for_sprite(draw_sz)
    } else {
        pet_window_size(pet_size)
    }
}

fn pet_fallback_anchor_height(pet_size: &str) -> f32 {
    match PetSizePreset::from_key(pet_size) {
        PetSizePreset::Small => 74.0,
        PetSizePreset::Medium => 98.0,
        PetSizePreset::Large => 128.0,
        PetSizePreset::ExtraLarge => 160.0,
    }
}

pub const HOVER_CARD_WIDTH: f32 = 368.0;
const HOVER_CARD_OUTER_MARGIN: f32 = 3.0;
const HOVER_CARD_INNER_PADDING: f32 = 12.0;
const HOVER_CARD_VERTICAL_CHROME: f32 =
    (HOVER_CARD_OUTER_MARGIN + HOVER_CARD_INNER_PADDING) * 2.0;
const HOVER_CARD_MAX_HEIGHT: f32 = 520.0;
const WILD_BALL_SCROLL_MAX_H: f32 = 84.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoverCardLayoutKey {
    pub has_task: bool,
    pub has_everstone: bool,
    pub ready_evos_count: usize,
    pub has_wild: bool,
    pub wild_has_timer: bool,
    pub owned_ball_types: usize,
}

#[derive(Default)]
pub struct HoverCardState {
    pub last_applied_rect: Option<(Pos2, Vec2)>,
    measured_height: Option<(HoverCardLayoutKey, f32)>,
}

impl HoverCardState {
    /// Clears the last applied viewport rect when hiding the card while preserving
    /// `measured_height` so reopening in the same state avoids a frame-1 resize jump.
    pub fn reset_applied_rect(&mut self) {
        self.last_applied_rect = None;
    }

    pub fn clear(&mut self) {
        self.last_applied_rect = None;
        self.measured_height = None;
    }
}

pub fn estimate_hover_card_height(key: HoverCardLayoutKey) -> f32 {
    let mut h = 149.0_f32;
    if key.has_task {
        h += 21.0;
    }
    if key.ready_evos_count > 0 {
        h += 7.0 + (key.ready_evos_count.min(3) as f32) * 28.0;
    }
    if key.has_wild {
        let ball_h = if key.owned_ball_types == 0 {
            18.0
        } else {
            let rows = key.owned_ball_types.div_ceil(4) as f32;
            (rows * 18.0 + (rows - 1.0).max(0.0) * 4.0).min(WILD_BALL_SCROLL_MAX_H)
        };
        let header_h = if key.wild_has_timer { 74.0 } else { 72.0 };
        h += header_h + ball_h;
    }
    h.ceil().clamp(120.0, HOVER_CARD_MAX_HEIGHT)
}

pub struct PetFrameResult {
    pub hovered: bool,
    pub pin_hover: bool,
    /// Bob-free height from the sprite's baseline up to its full visual top (used to anchor
    /// the Hover Stats Card and Speech Bubble cleanly above flapping wings, ears, and flames).
    pub popup_anchor_height: f32,
    /// Tight dynamic window dimensions needed for the active partner at the current preset.
    pub desired_window_size: Vec2,
    pub actions: Vec<GuiAction>,
}

pub struct PetRenderCtx<'a> {
    pub snapshot: &'a TrainerSnapshot,
    pub pokedex: &'a Pokedex,
    pub sprites: &'a SpriteBank,
    pub config: &'a AppConfig,
    pub paths: &'a AppPaths,
    pub ready_evos: &'a [PendingEvolution],
    pub caught_species_count: usize,
    pub mood: CompanionMood,
    pub active_app: Option<&'a str>,
    pub active_task: Option<&'a ActiveTaskDisplay>,
    pub toast: Option<(&'a str, f32, SpeechTone)>,
    pub hearts: &'a [HeartParticle],
    pub catch_anim: Option<&'a GuiCatchAnim>,
    pub elapsed_ms: u64,
    pub pet_visible: bool,
}

/// Renders the transparent borderless Floating Desktop Pet inside the root viewport.
pub fn render_floating_pet(
    root_ui: &mut egui::Ui,
    rctx: &PetRenderCtx<'_>,
    textures: &mut TextureBank,
) -> PetFrameResult {
    let ctx = root_ui.ctx().clone();
    let ctx = &ctx;
    let mut actions = Vec::new();
    let mut is_hovered = false;
    let mut pin_hover = false;
    let mut popup_anchor_height = pet_fallback_anchor_height(&rctx.config.hud.pet_size);
    let mut desired_window_size = pet_window_size(&rctx.config.hud.pet_size);

    if !rctx.pet_visible {
        return PetFrameResult {
            hovered: false,
            pin_hover: false,
            popup_anchor_height,
            desired_window_size,
            actions,
        };
    }

    let t = rctx.elapsed_ms as f32 / 1000.0;

    egui::CentralPanel::default()
        .frame(egui::Frame::NONE)
        .show(root_ui, |ui| {
            let full = ui.max_rect();
            let painter = ui.painter().clone();

            if ui.rect_contains_pointer(full) {
                is_hovered = true;
            }

            let Some(partner) = &rctx.snapshot.active_partner else {
                let ball_tex = textures.get_ball(ctx, rctx.sprites, "poke_ball");
                let shadow_tex = textures.get_ground_shadow(ctx);
                let center = full.center();
                let ball_rect = Rect::from_center_size(center, Vec2::new(56.0, 56.0));
                draw_ground_shadow(
                    &painter,
                    &shadow_tex,
                    GroundShadowLayout {
                        center: Pos2::new(center.x, ball_rect.bottom() - 2.5),
                        size: Vec2::new(58.0, 16.0),
                        peak_alpha: 132,
                    },
                );
                painter.image(
                    ball_tex.id(),
                    ball_rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
                let pill = Rect::from_center_size(
                    Pos2::new(center.x, full.top() + 20.0),
                    Vec2::new(122.0, 24.0),
                );
                painter.rect_filled(
                    pill,
                    CornerRadius::same(12),
                    Color32::from_rgba_unmultiplied(24, 30, 44, 232),
                );
                painter.text(
                    pill.center(),
                    Align2::CENTER_CENTER,
                    "Pick Starter!",
                    FontId::proportional(12.0),
                    Color32::from_rgb(255, 214, 74),
                );
                let resp = ui.allocate_rect(full, egui::Sense::click_and_drag());
                if resp.drag_started_by(egui::PointerButton::Primary) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                } else if resp.clicked_by(egui::PointerButton::Primary) {
                    actions.push(GuiAction::OpenHub(HubTab::Starter));
                } else if resp.secondary_clicked() {
                    actions.push(GuiAction::ToggleContextMenu);
                }
                return;
            };

            let ready_evos = rctx.ready_evos;

            // 1. Legends Z-A glowing `↑ Evolve` pill at top (speech bubbles float in dedicated viewport above)
            let top_y = full.top() + 18.0;
            if !ready_evos.is_empty() {
                let pulse = 0.5 + 0.5 * (t * 4.2).sin();
                let bob = (t * 3.6).sin() * 1.8;
                let pill_center = Pos2::new(full.center().x, top_y + bob);
                let pill_rect = Rect::from_center_size(pill_center, Vec2::new(86.0, 24.0));

                painter.rect_filled(
                    pill_rect.expand(3.0 + pulse * 2.0),
                    CornerRadius::same(14),
                    Color32::from_rgba_unmultiplied(255, 208, 64, (55.0 + 55.0 * pulse) as u8),
                );
                let evo_resp = ui.allocate_rect(pill_rect, egui::Sense::click());
                if evo_resp.hovered() {
                    is_hovered = true;
                }
                let fill = if evo_resp.hovered() {
                    Color32::from_rgb(255, 232, 118)
                } else {
                    Color32::from_rgb(250, 204, 62)
                };
                painter.rect_filled(pill_rect, CornerRadius::same(12), fill);
                painter.rect_stroke(
                    pill_rect,
                    CornerRadius::same(12),
                    Stroke::new(1.2_f32, Color32::from_rgb(255, 250, 210)),
                    StrokeKind::Inside,
                );
                let arrow_col = Color32::from_rgb(20, 24, 34);
                draw_up_arrow(
                    &painter,
                    Pos2::new(pill_rect.left() + 18.0, pill_rect.center().y),
                    5.5,
                    arrow_col,
                );
                painter.text(
                    Pos2::new(pill_rect.center().x + 6.0, pill_rect.center().y),
                    Align2::CENTER_CENTER,
                    "Evolve",
                    FontId::proportional(12.0),
                    arrow_col,
                );
                if evo_resp.clicked() {
                    if ready_evos.len() == 1 {
                        actions.push(GuiAction::StartEvolution(ready_evos[0].clone()));
                    } else {
                        pin_hover = true;
                    }
                }
            }

            // 2. Main crisp NEAREST animated Pokemon sprite (native game scale) + soft shadow
            let (tex, metrics) = textures.get_animated_or_static_with_metrics(
                ctx,
                rctx.paths,
                rctx.sprites,
                partner.species_id,
                partner.is_shiny,
                rctx.elapsed_ms,
            );
            let is_animated = textures.is_animated_cached(partner.species_id, partner.is_shiny);
            let draw_sz =
                pet_native_sprite_size(&tex, &rctx.config.hud.pet_size, metrics.is_3d_animated);
            desired_window_size = pet_window_size_for_sprite(draw_sz);
            popup_anchor_height = draw_sz.y;

            let bob_y = match rctx.mood {
                CompanionMood::Celebrating => -(t * 10.0).sin().abs() * 7.5,
                CompanionMood::Thinking => (t * 4.5).sin() * 2.2,
                CompanionMood::Napping => {
                    if is_animated {
                        (t * 1.4).sin() * 1.0
                    } else {
                        0.0
                    }
                }
                CompanionMood::Idle => {
                    if is_animated {
                        (t * 2.6).sin() * 2.0
                    } else {
                        0.0
                    }
                }
            };
            let desired_shift_x = (0.5 - metrics.visual_center_x) * draw_sz.x;
            let min_cx = full.left() + 4.0 + draw_sz.x * 0.5;
            let max_cx = full.right() - 4.0 - draw_sz.x * 0.5;
            let sprite_cx = if min_cx <= max_cx {
                (full.center().x + desired_shift_x).clamp(min_cx, max_cx)
            } else {
                full.center().x
            };
            let steady_sprite_center = Pos2::new(
                sprite_cx,
                full.bottom() - 26.0 - draw_sz.y * 0.5,
            );
            let steady_sprite_rect = Rect::from_center_size(steady_sprite_center, draw_sz);
            let sprite_center = Pos2::new(sprite_cx, steady_sprite_center.y + bob_y);
            let sprite_rect = Rect::from_center_size(sprite_center, draw_sz);
            let visual_body_cx = sprite_rect.left() + draw_sz.x * metrics.visual_center_x;
            let resting_top_y = sprite_rect.top() + draw_sz.y * metrics.resting_top_ratio;
            let resting_bottom_y = sprite_rect.top() + draw_sz.y * metrics.resting_bottom_ratio;

            let shadow_tex = textures.get_ground_shadow(ctx);
            let shadow_layout =
                pet_ground_shadow_layout(full, steady_sprite_rect, metrics.footprint, bob_y);
            draw_ground_shadow(&painter, &shadow_tex, shadow_layout);

            painter.image(
                tex.id(),
                sprite_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );

            // 3. Mood micro-indicators (anchored snugly to the resting pose, zero missing glyphs)
            match rctx.mood {
                CompanionMood::Thinking => {
                    let dot_phase = ((rctx.elapsed_ms / 320) % 3) as usize;
                    let base_x = sprite_rect.right().min(full.right() - 18.0);
                    let base_y = resting_top_y.max(full.top() + 34.0);
                    for i in 0..3 {
                        let a = if i == dot_phase { 245 } else { 110 };
                        painter.circle_filled(
                            Pos2::new(base_x - 10.0 + i as f32 * 6.5, base_y),
                            2.4,
                            Color32::from_rgba_unmultiplied(72, 224, 242, a),
                        );
                    }
                }
                CompanionMood::Napping => {
                    let z_bob = (t * 1.8).sin() * 3.0;
                    painter.text(
                        Pos2::new(
                            sprite_rect.right().min(full.right() - 18.0),
                            resting_top_y.max(full.top() + 36.0) + z_bob,
                        ),
                        Align2::CENTER_CENTER,
                        "z Z",
                        FontId::proportional(11.5),
                        Color32::from_rgba_unmultiplied(180, 194, 220, 190),
                    );
                }
                CompanionMood::Celebrating => {
                    let sp_a = (150.0 + 100.0 * (t * 8.0).sin()) as u8;
                    let sp_top = resting_top_y.max(full.top() + 34.0);
                    draw_sparkle_star(
                        &painter,
                        Pos2::new(sprite_rect.left() + 6.0, sp_top + 4.0),
                        6.0,
                        Color32::from_rgba_unmultiplied(255, 220, 84, sp_a),
                    );
                    draw_sparkle_star(
                        &painter,
                        Pos2::new(sprite_rect.right() - 6.0, sp_top + 10.0),
                        5.0,
                        Color32::from_rgba_unmultiplied(110, 232, 255, sp_a),
                    );
                }
                CompanionMood::Idle if partner.is_shiny => {
                    let sp_a = (110.0 + 110.0 * (t * 3.5).sin()) as u8;
                    let sp_top = resting_top_y.max(full.top() + 34.0);
                    draw_sparkle_star(
                        &painter,
                        Pos2::new(sprite_rect.right() - 4.0, sp_top + 4.0),
                        5.5,
                        Color32::from_rgba_unmultiplied(255, 224, 96, sp_a),
                    );
                }
                CompanionMood::Idle => {}
            }

            // 4. Floating ♥ pet heart particles
            let heart_origin_y = resting_top_y + (resting_bottom_y - resting_top_y) * 0.25;
            for heart in rctx.hearts {
                let age = heart.born.elapsed().as_secs_f32();
                if age < 1.35 {
                    let p = age / 1.35;
                    let hx = visual_body_cx + heart.dx + (age * 5.0 + heart.dx).sin() * 4.0;
                    let hy = heart_origin_y - p * 44.0;
                    let a = ((1.0 - p) * 255.0) as u8;
                    painter.text(
                        Pos2::new(hx, hy),
                        Align2::CENTER_CENTER,
                        "♥",
                        FontId::proportional(14.0),
                        Color32::from_rgba_unmultiplied(255, 108, 152, a),
                    );
                }
            }

            // 5. Poké Ball wobble-wobble-click catch animation right on the pet
            let mut wild_pill_rect: Option<Rect> = None;
            if let Some(anim) = rctx.catch_anim {
                let ct = anim.elapsed();
                let ball_tex = textures.get_ball(ctx, rctx.sprites, &anim.outcome.ball_key);
                let wobble_x = if ct < CATCH_ANIM_REVEAL_SECS {
                    (ct * 15.0).sin() * 7.0
                } else {
                    0.0
                };
                let bpos = Pos2::new(
                    full.center().x + draw_sz.x * 0.28 + wobble_x,
                    full.bottom() - 36.0,
                );
                let brect = Rect::from_center_size(bpos, Vec2::new(34.0, 34.0));
                painter.image(
                    ball_tex.id(),
                    brect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
                if ct >= CATCH_ANIM_REVEAL_SECS {
                    let txt = if anim.outcome.caught {
                        format!("★ Caught {}!", anim.species_name)
                    } else if anim.outcome.fled {
                        format!("{} fled!", anim.species_name)
                    } else {
                        "Broke free!".to_string()
                    };
                    let col = if anim.outcome.caught {
                        Color32::from_rgb(255, 224, 96)
                    } else {
                        Color32::from_rgb(245, 120, 110)
                    };
                    painter.text(
                        Pos2::new(visual_body_cx, full.bottom() - 10.0),
                        Align2::CENTER_CENTER,
                        txt,
                        FontId::proportional(11.0),
                        col,
                    );
                }
            } else if let Some(ref wild) = rctx.snapshot.wild_encounter {
                let wname = rctx
                    .pokedex
                    .get(wild.species_id)
                    .map(|s| s.name.as_str())
                    .unwrap_or("Wild");
                let label = if wild.is_shiny {
                    format!("★ {wname}")
                } else {
                    format!("! Wild {wname}")
                };
                let pill_font = FontId::proportional(10.5);
                let text_w = ui.ctx().fonts_mut(|f| {
                    f.layout_no_wrap(label.clone(), pill_font.clone(), Color32::WHITE)
                        .size()
                        .x
                });
                let w_pill_w = (text_w + 18.0).clamp(72.0, full.width() - 8.0);
                let pill_cx = visual_body_cx.clamp(
                    full.left() + 4.0 + w_pill_w * 0.5,
                    (full.right() - 4.0 - w_pill_w * 0.5).max(full.left() + 4.0 + w_pill_w * 0.5),
                );
                let w_rect = Rect::from_center_size(
                    Pos2::new(pill_cx, full.bottom() - 11.0),
                    Vec2::new(w_pill_w, 20.0),
                );
                wild_pill_rect = Some(w_rect);
                let w_resp = ui.allocate_rect(w_rect, egui::Sense::click());
                if w_resp.hovered() {
                    is_hovered = true;
                }
                painter.rect_filled(
                    w_rect,
                    CornerRadius::same(10),
                    Color32::from_rgba_unmultiplied(20, 28, 44, 232),
                );
                painter.rect_stroke(
                    w_rect,
                    CornerRadius::same(10),
                    Stroke::new(
                        1.1_f32,
                        if wild.is_shiny {
                            Color32::from_rgb(255, 214, 74)
                        } else {
                            Color32::from_rgb(72, 224, 242)
                        },
                    ),
                    StrokeKind::Inside,
                );
                painter.text(
                    w_rect.center(),
                    Align2::CENTER_CENTER,
                    label,
                    FontId::proportional(10.5),
                    Color32::from_rgb(240, 246, 255),
                );
                if w_resp.clicked() {
                    pin_hover = true;
                }
            }

            // 6. Sprite click (Pet), drag (Move), and right-click (dedicated unclipped Context Menu viewport)
            let visible_rect = Rect::from_min_max(
                Pos2::new(sprite_rect.left(), resting_top_y),
                Pos2::new(
                    sprite_rect.right(),
                    resting_bottom_y.max(sprite_rect.bottom() - 6.0),
                ),
            );
            let hit_rect = pet_sprite_hit_rect(visible_rect, wild_pill_rect);
            let resp = ui.allocate_rect(hit_rect, egui::Sense::click_and_drag());
            if resp.hovered() {
                is_hovered = true;
            }
            if resp.drag_started_by(egui::PointerButton::Primary) {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            } else if resp.clicked_by(egui::PointerButton::Primary) {
                actions.push(GuiAction::PetPartner);
            } else if resp.secondary_clicked() {
                actions.push(GuiAction::ToggleContextMenu);
            }
        });

    PetFrameResult {
        hovered: is_hovered,
        pin_hover,
        popup_anchor_height,
        desired_window_size,
        actions,
    }
}

/// Renders the Floating Pet right-click context menu in its OWN dedicated OS viewport so it is
/// NEVER clipped to the small floating pet window bounds and stays clamped inside monitor bounds.
pub fn render_context_menu_viewport(
    root_ctx: &egui::Context,
    rctx: &PetRenderCtx<'_>,
    menu_state: &mut ContextMenuState,
    pet_outer_rect: Rect,
    pet_hovered: bool,
) -> Vec<GuiAction> {
    let mut actions = Vec::new();
    if !menu_state.open {
        return actions;
    }

    let partner = rctx.snapshot.active_partner.as_ref();
    let ready_evos = rctx.ready_evos;

    let layout_key = ContextMenuLayoutKey {
        submenu: menu_state.submenu,
        ready_evos_count: ready_evos.len().min(4),
        box_count: rctx.snapshot.box_pokemon.len().min(24),
    };
    let menu_w = 240.0;
    let menu_h = match menu_state.measured_height {
        Some((k, h)) if k == layout_key => h,
        _ => estimate_context_menu_height(
            layout_key.submenu,
            layout_key.ready_evos_count,
            layout_key.box_count,
        ),
    };

    let fallback_mon = root_ctx
        .input(|i| i.viewport().monitor_size)
        .unwrap_or(Vec2::new(1440.0, 900.0));
    let screen = screen_bounds_for_point(
        pet_outer_rect.center(),
        root_ctx.pixels_per_point(),
        fallback_mon,
    );
    let menu_pos = position_context_menu(pet_outer_rect, Vec2::new(menu_w, menu_h), screen);

    let builder = egui::ViewportBuilder::default()
        .with_title("Poke Menu")
        .with_inner_size([menu_w, menu_h])
        .with_position(menu_pos)
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_resizable(false)
        .with_taskbar(false);

    let mut close_menu = false;
    let mut menu_hovered = false;

    let menu_sz = Vec2::new(menu_w, menu_h);
    let needs_geom_sync = menu_state
        .last_applied_rect
        .is_none_or(|(p, s)| (p - menu_pos).length_sq() > 1.0 || (s - menu_sz).length_sq() > 1.0);

    root_ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of("poke_context_menu"),
        builder,
        |vp_ui, _class| {
            let ctx = vp_ui.ctx().clone();
            let ctx = &ctx;
            ensure_overlay_transparency("Poke Menu");
            // Only send OuterPosition/InnerSize when target geometry actually changed
            if needs_geom_sync {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(menu_pos));
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(menu_sz));
                menu_state.last_applied_rect = Some((menu_pos, menu_sz));
            }

            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                close_menu = true;
            }

            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(vp_ui, |ui| {
                    if ui.rect_contains_pointer(ui.max_rect())
                        || ctx.input(|i| i.pointer.hover_pos().is_some())
                    {
                        menu_hovered = true;
                    }
                    let card_rect = ui.max_rect().shrink(3.0);
                    let painter = ui.painter();
                    painter.rect_filled(
                        card_rect,
                        CornerRadius::same(14),
                        Color32::from_rgba_unmultiplied(16, 21, 34, 248),
                    );
                    painter.rect_stroke(
                        card_rect,
                        CornerRadius::same(14),
                        Stroke::new(1.2_f32, Color32::from_rgb(64, 78, 110)),
                        StrokeKind::Inside,
                    );

                    let inner = card_rect.shrink(8.0);
                    ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("ctx_menu_scroll")
                            .show(ui, |ui| {
                                let content_resp = ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 3.0;
                                    let row_w = ui.available_width();

                                    if menu_row_button(ui, row_w, "Open Trainer Hub...", Color32::from_rgb(242, 246, 255)) {
                                        actions.push(GuiAction::OpenHub(HubTab::Box));
                                        close_menu = true;
                                    }
                                    if menu_row_button(ui, row_w, "♥ Pet Partner", Color32::from_rgb(255, 134, 174)) {
                                        actions.push(GuiAction::PetPartner);
                                        close_menu = true;
                                    }

                                    if !ready_evos.is_empty() {
                                        ui.separator();
                                        for evo in ready_evos.iter().take(4) {
                                            let to_name = rctx
                                                .pokedex
                                                .get(evo.to_species_id)
                                                .map(|s| s.name.as_str())
                                                .unwrap_or("?");
                                            let lbl = match &evo.consumed_item {
                                                Some(k) => {
                                                    format!("★ Evolve -> {to_name} ({})", pretty_item_key(k))
                                                }
                                                None => format!("★ Evolve -> {to_name}"),
                                            };
                                            if menu_row_button(ui, row_w, &lbl, Color32::from_rgb(255, 214, 74)) {
                                                actions.push(GuiAction::StartEvolution(evo.clone()));
                                                close_menu = true;
                                            }
                                        }
                                    }

                                    ui.separator();

                                    // Expandable: Switch Partner
                                    let sw_open = menu_state.submenu == ContextSubmenu::SwitchPartner;
                                    let sw_lbl = if sw_open { "v Switch Partner" } else { "> Switch Partner" };
                                    if menu_row_button(ui, row_w, sw_lbl, Color32::from_rgb(220, 230, 248)) {
                                        menu_state.submenu = if sw_open {
                                            ContextSubmenu::None
                                        } else {
                                            ContextSubmenu::SwitchPartner
                                        };
                                    }
                                    if sw_open {
                                        let active_id = partner.map(|p| p.id);
                                        for mon in rctx.snapshot.box_pokemon.iter().take(24) {
                                            let sp = rctx
                                                .pokedex
                                                .get(mon.species_id)
                                                .map(|s| s.name.as_str())
                                                .unwrap_or("Pokemon");
                                            let is_act = Some(mon.id) == active_id;
                                            let tag = if is_act { " (Active)" } else { "" };
                                            let sh = if mon.is_shiny { " ★" } else { "" };
                                            let txt = format!(
                                                "   {}{} Lv.{}{tag}",
                                                mon.display_name(sp),
                                                sh,
                                                mon.level
                                            );
                                            let col = if is_act {
                                                Color32::from_rgb(255, 214, 74)
                                            } else {
                                                Color32::from_rgb(184, 198, 224)
                                            };
                                            if menu_row_button(ui, row_w, &txt, col) {
                                                actions.push(GuiAction::SwitchPartner(mon.id));
                                                close_menu = true;
                                            }
                                        }
                                    }

                                    // Expandable: PokeMart Quick-Buy
                                    let qb_open = menu_state.submenu == ContextSubmenu::QuickBuy;
                                    let qb_lbl = if qb_open { "v PokeMart Quick-Buy" } else { "> PokeMart Quick-Buy" };
                                    if menu_row_button(ui, row_w, qb_lbl, Color32::from_rgb(220, 230, 248)) {
                                        menu_state.submenu = if qb_open {
                                            ContextSubmenu::None
                                        } else {
                                            ContextSubmenu::QuickBuy
                                        };
                                    }
                                    if qb_open {
                                        for &key in QUICK_BUY_KEYS {
                                            if let Some(item) = find_shop_item(key) {
                                                let lbl = format!(
                                                    "   {} — {}",
                                                    item.name,
                                                    format_price(item.price)
                                                );
                                                if menu_row_button(
                                                    ui,
                                                    row_w,
                                                    &lbl,
                                                    Color32::from_rgb(184, 198, 224),
                                                ) {
                                                    actions.push(GuiAction::BuyItem {
                                                        key: item.key.to_string(),
                                                        qty: 1,
                                                    });
                                                    close_menu = true;
                                                }
                                            }
                                        }
                                        if menu_row_button(ui, row_w, "   Open Full PokeMart...", Color32::from_rgb(92, 222, 242)) {
                                            actions.push(GuiAction::OpenHub(HubTab::Mart));
                                            close_menu = true;
                                        }
                                    }

                                    // Expandable: Pet Size
                                    let sz_open = menu_state.submenu == ContextSubmenu::PetSize;
                                    let cur_preset = PetSizePreset::from_key(&rctx.config.hud.pet_size);
                                    let sz_lbl = format!(
                                        "{} Pet Size ({})",
                                        if sz_open { "v" } else { ">" },
                                        cur_preset.menu_label()
                                    );
                                    if menu_row_button(ui, row_w, &sz_lbl, Color32::from_rgb(220, 230, 248)) {
                                        menu_state.submenu = if sz_open {
                                            ContextSubmenu::None
                                        } else {
                                            ContextSubmenu::PetSize
                                        };
                                    }
                                    if sz_open {
                                        for (k, lbl) in [
                                            ("small", "Small"),
                                            ("medium", "Medium"),
                                            ("large", "Large"),
                                            ("xlarge", "Extra Large"),
                                        ] {
                                            let active = cur_preset.key() == k;
                                            let txt = format!("   {lbl}{}", if active { "  (Current)" } else { "" });
                                            let col = if active {
                                                Color32::from_rgb(255, 214, 74)
                                            } else {
                                                Color32::from_rgb(184, 198, 224)
                                            };
                                            if menu_row_button(ui, row_w, &txt, col) {
                                                actions.push(GuiAction::SetPetSize(k.to_string()));
                                                close_menu = true;
                                            }
                                        }
                                    }

                                    // Expandable: EXP Pacing
                                    let pc_open = menu_state.submenu == ContextSubmenu::Pacing;
                                    let pc_lbl = format!(
                                        "{} EXP Pacing ({})",
                                        if pc_open { "v" } else { ">" },
                                        rctx.config.gameplay.pacing.label()
                                    );
                                    if menu_row_button(ui, row_w, &pc_lbl, Color32::from_rgb(220, 230, 248)) {
                                        menu_state.submenu = if pc_open {
                                            ContextSubmenu::None
                                        } else {
                                            ContextSubmenu::Pacing
                                        };
                                    }
                                    if pc_open {
                                        for (p, lbl) in [
                                            (PacingPreset::Fast, "Fast (3.0x)"),
                                            (PacingPreset::Normal, "Normal (1.0x)"),
                                            (PacingPreset::Slow, "Slow (0.45x)"),
                                        ] {
                                            let active = rctx.config.gameplay.pacing == p;
                                            let txt = format!("   {lbl}{}", if active { "  (Current)" } else { "" });
                                            let col = if active {
                                                Color32::from_rgb(255, 214, 74)
                                            } else {
                                                Color32::from_rgb(184, 198, 224)
                                            };
                                            if menu_row_button(ui, row_w, &txt, col) {
                                                actions.push(GuiAction::SetPacing(p));
                                                close_menu = true;
                                            }
                                        }
                                    }

                                    // Clean native checkboxes (no missing Unicode checkmark glyphs!)
                                    ui.add_space(2.0);
                                    let mut speech = rctx.config.hud.pet_speech;
                                    if ui.checkbox(&mut speech, "Pet Speech").changed() {
                                        actions.push(GuiAction::TogglePetSpeech);
                                    }
                                    let mut task_speech = rctx.config.hud.task_aware_speech;
                                    if ui.checkbox(&mut task_speech, "Task-Aware Speech").changed() {
                                        actions.push(GuiAction::ToggleTaskAwareSpeech);
                                    }
                                    let mut roam = rctx.config.hud.gentle_roam;
                                    if ui.checkbox(&mut roam, "Gentle Roam").changed() {
                                        actions.push(GuiAction::ToggleGentleRoam);
                                    }
                                    let mut chimes = rctx.config.audio.enabled;
                                    if ui.checkbox(&mut chimes, "8-bit Chimes").changed() {
                                        actions.push(GuiAction::ToggleAudio);
                                    }

                                    ui.separator();
                                    if menu_row_button(ui, row_w, "App Connections...", Color32::from_rgb(92, 222, 242)) {
                                        actions.push(GuiAction::OpenHub(HubTab::Connections));
                                        close_menu = true;
                                    }
                                    if menu_row_button(ui, row_w, "Reset Save & Pick Starter...", Color32::from_rgb(245, 114, 114)) {
                                        actions.push(GuiAction::OpenResetModal);
                                        close_menu = true;
                                    }
                                    ui.separator();
                                    if menu_row_button(ui, row_w, "Hide Floating Pet", Color32::from_rgb(190, 202, 226)) {
                                        actions.push(GuiAction::HidePet);
                                        close_menu = true;
                                    }
                                    if menu_row_button(ui, row_w, "Quit Poke Companion", Color32::from_rgb(235, 130, 130)) {
                                        actions.push(GuiAction::Quit);
                                        close_menu = true;
                                    }
                                });
                                if menu_state.submenu != layout_key.submenu {
                                    root_ctx.request_repaint();
                                } else {
                                    let exact_h = (content_resp.response.rect.height()
                                        + CONTEXT_MENU_VERTICAL_CHROME)
                                        .ceil()
                                        .clamp(120.0, CONTEXT_MENU_MAX_HEIGHT);
                                    if menu_state.measured_height.is_none_or(|(k, h)| {
                                        k != layout_key || (h - exact_h).abs() > 1.0
                                    }) {
                                        menu_state.measured_height = Some((layout_key, exact_h));
                                        root_ctx.request_repaint();
                                    }
                                }
                            });
                    });
                });
        },
    );

    if pet_hovered || menu_hovered {
        menu_state.last_inside_at = Instant::now();
    } else if menu_state.opened_at.elapsed().as_millis() > 1500
        && menu_state.last_inside_at.elapsed().as_millis() > 900
    {
        close_menu = true;
    }

    if close_menu {
        menu_state.open = false;
        menu_state.last_applied_rect = None;
        menu_state.submenu = ContextSubmenu::None;
        menu_state.measured_height = None;
    }

    actions
}

fn menu_row_button(ui: &mut egui::Ui, width: f32, label: &str, color: Color32) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 24.0), egui::Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(6),
            Color32::from_rgba_unmultiplied(54, 68, 102, 220),
        );
    }
    ui.painter().text(
        Pos2::new(rect.left() + 8.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(12.5),
        color,
    );
    resp.clicked()
}

/// Renders the sleek frosted Hover Stats Card viewport positioned cleanly above (or below) the pet.
/// Dynamically measures its rendered content height so rows and Wild Encounter cards never clip or
/// overflow across font/DPI or `egui` spacing changes.
/// Returns `(card_hovered, emitted_actions)`.
pub fn render_hover_card(
    root_ctx: &egui::Context,
    rctx: &PetRenderCtx<'_>,
    textures: &mut TextureBank,
    pet_outer_rect: Rect,
    hover_state: &mut HoverCardState,
) -> (bool, Vec<GuiAction>) {
    let mut card_hovered = false;
    let mut actions = Vec::new();

    let Some(partner) = &rctx.snapshot.active_partner else {
        hover_state.reset_applied_rect();
        return (false, actions);
    };

    let ready_evos = rctx.ready_evos;
    let wild_has_timer = rctx
        .snapshot
        .wild_encounter
        .as_ref()
        .is_some_and(|w| wild_remaining_secs(w, rctx.pokedex).is_some());
    let has_wild = rctx.snapshot.wild_encounter.is_some();
    let owned_ball_types = if has_wild {
        all_pokeball_items()
            .filter(|b| rctx.snapshot.item_qty(b.key) > 0)
            .count()
    } else {
        0
    };

    let layout_key = HoverCardLayoutKey {
        has_task: rctx.active_task.is_some(),
        has_everstone: partner.everstone,
        ready_evos_count: ready_evos.len().min(3),
        has_wild,
        wild_has_timer,
        owned_ball_types,
    };

    let fallback_mon = root_ctx
        .input(|i| i.viewport().monitor_size)
        .unwrap_or(Vec2::new(1440.0, 900.0));
    let screen = screen_bounds_for_point(
        pet_outer_rect.center(),
        root_ctx.pixels_per_point(),
        fallback_mon,
    );
    let max_card_h = (screen.height() - 24.0).clamp(220.0, HOVER_CARD_MAX_HEIGHT);
    let card_w = HOVER_CARD_WIDTH;
    let card_h = match hover_state.measured_height {
        Some((k, h)) if k == layout_key => h.min(max_card_h),
        _ => estimate_hover_card_height(layout_key).min(max_card_h),
    };

    let card_sz = Vec2::new(card_w, card_h);
    let card_pos = position_hover_card(pet_outer_rect, card_sz, screen);

    let builder = egui::ViewportBuilder::default()
        .with_title("Partner Stats")
        .with_inner_size(card_sz)
        .with_position(card_pos)
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_resizable(false)
        .with_taskbar(false)
        .with_active(false);

    let sp = rctx.pokedex.get(partner.species_id);
    let sp_name = sp.map(|s| s.name.as_str()).unwrap_or("Pokemon");
    let ptype = sp.map(|s| s.primary_type()).unwrap_or(PokemonType::Normal);
    let (tr, tg, tb) = ptype.rgb();
    let needs_geom_sync = rect_needs_geom_sync(hover_state.last_applied_rect, card_pos, card_sz);

    root_ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of("poke_hover_card"),
        builder,
        |vp_ui, _class| {
            let ctx = vp_ui.ctx().clone();
            let ctx = &ctx;
            ensure_overlay_transparency("Partner Stats");
            // Only send OuterPosition/InnerSize when target geometry actually changed (>1 px)
            if needs_geom_sync {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(card_pos));
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(card_sz));
                hover_state.last_applied_rect = Some((card_pos, card_sz));
            }
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(vp_ui, |ui| {
                    let full = ui.max_rect();
                    if ui.rect_contains_pointer(full) {
                        card_hovered = true;
                    }

                    let card_rect = full.shrink(HOVER_CARD_OUTER_MARGIN);
                    let painter = ui.painter();
                    painter.rect_filled(
                        card_rect,
                        CornerRadius::same(16),
                        Color32::from_rgba_unmultiplied(16, 21, 34, 244),
                    );
                    painter.rect_stroke(
                        card_rect,
                        CornerRadius::same(16),
                        Stroke::new(1.5_f32, Color32::from_rgba_unmultiplied(tr, tg, tb, 210)),
                        StrokeKind::Inside,
                    );

                    let inner = card_rect.shrink(HOVER_CARD_INNER_PADDING);
                    ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                        // Clip painting strictly inside the card body so a transient frame-1 resize
                        // can never paint text or borders over the outer rounded frame.
                        ui.set_clip_rect(card_rect.shrink(2.0));
                        let needed_content_h = render_hover_card_contents(
                            ctx,
                            ui,
                            rctx,
                            textures,
                            partner,
                            sp,
                            sp_name,
                            &mut actions,
                        );
                        let exact_h = (needed_content_h + HOVER_CARD_VERTICAL_CHROME)
                            .ceil()
                            .clamp(120.0, max_card_h);
                        if hover_state
                            .measured_height
                            .is_none_or(|(k, h)| k != layout_key || (h - exact_h).abs() > 1.0)
                        {
                            hover_state.measured_height = Some((layout_key, exact_h));
                            root_ctx.request_repaint();
                        }
                    });
                });
        },
    );

    (card_hovered, actions)
}

#[allow(clippy::too_many_arguments)]
fn render_hover_card_contents(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    rctx: &PetRenderCtx<'_>,
    textures: &mut TextureBank,
    partner: &CaughtPokemon,
    sp: Option<&Species>,
    sp_name: &str,
    actions: &mut Vec<GuiAction>,
) -> f32 {
    let mut extra_scroll_h = 0.0_f32;
    let ready_evos = rctx.ready_evos;

    let content_resp = ui.vertical(|ui| {
        // Explicit compact rhythm so card density stays crisp across egui upgrades.
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.spacing_mut().interact_size.y = 16.0;

        // Header row: Name + Shiny + Level + Hub button
        ui.horizontal(|ui| {
            let name_txt = format!(
                "{}{}",
                partner.display_name(sp_name),
                if partner.is_shiny { " ★" } else { "" }
            );
            ui.label(
                RichText::new(name_txt)
                    .size(15.5)
                    .strong()
                    .color(Color32::from_rgb(245, 248, 255)),
            );
            ui.label(
                RichText::new(format!("Lv.{}", partner.level))
                    .size(13.5)
                    .strong()
                    .color(Color32::from_rgb(255, 214, 74)),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Hub").clicked() {
                    actions.push(GuiAction::OpenHub(HubTab::Box));
                }
            });
        });

        // Official Gen IX Type badges + vector Mood dot + Connected App tag
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if let Some(species) = sp {
                for ty in &species.types {
                    draw_type_badge(ctx, ui, textures, *ty, 16.0);
                }
            }
            ui.add_space(2.0);
            let mood_col = match rctx.mood {
                CompanionMood::Idle => Color32::from_rgb(104, 224, 146),
                CompanionMood::Thinking => Color32::from_rgb(72, 224, 242),
                CompanionMood::Celebrating => Color32::from_rgb(255, 214, 74),
                CompanionMood::Napping => Color32::from_rgb(142, 154, 178),
            };
            draw_status_dot(ui, mood_col, true);
            ui.label(RichText::new(rctx.mood.label()).size(11.5).color(mood_col));
            let mood_provider = rctx
                .active_task
                .filter(|t| {
                    t.phase.is_running()
                        && !t.is_pinned
                        && !matches!(t.provider.as_str(), "pinned" | "cli")
                })
                .map(|t| t.provider.as_str())
                .or(rctx.active_app);
            if let Some(app_id) = mood_provider {
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("({})", app_display_name(app_id)))
                            .size(10.5)
                            .color(Color32::from_rgb(154, 168, 194)),
                    )
                    .truncate(),
                );
            }
        });

        // Active ticket/task pill when task context is available
        if let Some(task) = rctx.active_task {
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let tag_col = match task.phase {
                    TaskPhase::HitSnag => Color32::from_rgb(255, 140, 98),
                    TaskPhase::Waiting => Color32::from_rgb(255, 206, 98),
                    TaskPhase::Finished | TaskPhase::Committed => {
                        Color32::from_rgb(104, 224, 146)
                    }
                    _ => Color32::from_rgb(86, 224, 242),
                };
                let prefix = if task.is_pinned {
                    "[Pinned]"
                } else {
                    task.phase.short_label()
                };
                ui.label(
                    RichText::new(format!("• {prefix}:"))
                        .size(10.5)
                        .strong()
                        .color(tag_col),
                );
                if task.other_running_count > 0 {
                    let badge_txt = format!("+{} active", task.other_running_count);
                    let badge_w = ui.ctx().fonts_mut(|f| {
                        f.layout_no_wrap(
                            badge_txt.clone(),
                            FontId::proportional(9.5),
                            Color32::WHITE,
                        )
                        .size()
                        .x
                    }) + 16.0;
                    let label_w = (ui.available_width() - badge_w).max(40.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(label_w, 16.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&task.label)
                                        .size(10.5)
                                        .color(Color32::from_rgb(220, 232, 250)),
                                )
                                .truncate(),
                            );
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        egui::Frame::NONE
                            .fill(Color32::from_rgba_unmultiplied(40, 88, 112, 210))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(5, 1))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(badge_txt)
                                        .size(9.5)
                                        .strong()
                                        .color(Color32::from_rgb(138, 236, 250)),
                                );
                            });
                    });
                } else {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&task.label)
                                .size(10.5)
                                .color(Color32::from_rgb(220, 232, 250)),
                        )
                        .truncate(),
                    );
                }
            });
        }

        // Friendship hearts (bright pink filled ♥ + muted slate empty ♥ — zero missing glyphs)
        ui.add_space(4.0);
        let filled_hearts = ((partner.friendship as usize) / 51).min(5);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for i in 0..5 {
                let col = if i < filled_hearts {
                    Color32::from_rgb(255, 114, 156)
                } else {
                    Color32::from_rgb(66, 76, 102)
                };
                ui.label(RichText::new("♥").size(12.5).color(col));
            }
            if partner.everstone {
                ui.add_space(6.0);
                ui.label(
                    RichText::new("[Everstone]")
                        .size(10.5)
                        .color(Color32::from_rgb(156, 166, 188)),
                );
            }
        });

        // EXP progress bar
        ui.add_space(4.0);
        let (into, span) = exp_progress_in_level(partner);
        let ratio = (into as f32 / span.max(1) as f32).clamp(0.0, 1.0);
        let (bar_rect, _) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), 9.0),
            egui::Sense::hover(),
        );
        ui.painter().rect_filled(
            bar_rect,
            CornerRadius::same(4),
            Color32::from_rgb(34, 42, 62),
        );
        if ratio > 0.01 {
            let fill_rect = Rect::from_min_size(
                bar_rect.min,
                Vec2::new(bar_rect.width() * ratio, bar_rect.height()),
            );
            ui.painter().rect_filled(
                fill_rect,
                CornerRadius::same(4),
                Color32::from_rgb(56, 212, 238),
            );
        }

        ui.add_space(2.0);
        let next_hint = sp
            .and_then(|s| s.evolutions.first())
            .map(|r| {
                let tgt = rctx
                    .pokedex
                    .get(r.to)
                    .map(|s| s.name.as_str())
                    .unwrap_or("?");
                format!("Next: {}", r.describe(tgt))
            })
            .unwrap_or_else(|| "Final Stage".to_string());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("{into}/{span} XP"))
                    .size(11.0)
                    .color(Color32::from_rgb(164, 178, 204)),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(next_hint)
                        .size(10.5)
                        .color(Color32::from_rgb(140, 154, 180)),
                );
            });
        });

        // Streak + Coins + Dex strip (symmetric bullet spacing)
        ui.add_space(5.0);
        let p = &rctx.snapshot.profile;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.label(
                RichText::new(format!(
                    "Streak {}d ({:.2}x)",
                    p.streak_days,
                    streak_multiplier(p.streak_days)
                ))
                .size(11.5)
                .color(Color32::from_rgb(255, 162, 86)),
            );
            ui.label(
                RichText::new("•")
                    .size(11.5)
                    .color(Color32::from_rgb(122, 136, 162)),
            );
            ui.label(
                RichText::new(format_price(p.pokecoins))
                    .size(11.5)
                    .strong()
                    .color(Color32::from_rgb(255, 214, 74)),
            );
            ui.label(
                RichText::new("•")
                    .size(11.5)
                    .color(Color32::from_rgb(122, 136, 162)),
            );
            ui.label(
                RichText::new(format!(
                    "Lifetime Dex {}/{}",
                    rctx.caught_species_count,
                    rctx.pokedex.lifetime_count()
                ))
                .size(11.5)
                .color(Color32::from_rgb(206, 216, 236)),
            );
        });

        // Legends-style Manual Evolution Buttons
        if !ready_evos.is_empty() {
            ui.add_space(7.0);
            for evo in ready_evos.iter().take(3) {
                let to_name = rctx
                    .pokedex
                    .get(evo.to_species_id)
                    .map(|s| s.name.as_str())
                    .unwrap_or("?");
                let btn_lbl = match &evo.consumed_item {
                    Some(k) => {
                        format!("Evolve -> {to_name} ({})", pretty_item_key(k))
                    }
                    None => format!("Evolve -> {to_name}"),
                };
                if draw_evolve_button(ui, &btn_lbl, 26.0) {
                    actions.push(GuiAction::StartEvolution(evo.clone()));
                }
            }
        }

        // Wild Encounter catching card: sprite + name/Run/timer on top, full-width Poké Ball picker below
        if let Some(ref wild) = rctx.snapshot.wild_encounter {
            ui.add_space(7.0);
            // Subtract inner_margin(8)*2 + stroke(1)*2 so the framed card fits strictly inside inner width.
            let wild_content_w = (ui.available_width() - 18.0).max(160.0);
            egui::Frame::NONE
                .fill(Color32::from_rgba_unmultiplied(28, 36, 56, 220))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(255, 204, 72)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.set_min_width(wild_content_w);
                    ui.set_max_width(wild_content_w);
                    let wname = rctx
                        .pokedex
                        .get(wild.species_id)
                        .map(|s| s.name.as_str())
                        .unwrap_or("Wild");
                    let rem = wild_remaining_secs(wild, rctx.pokedex);
                    let expired = rem.is_some_and(|s| s <= 0);

                    // Top row: wild sprite + title/Run + flee countdown
                    ui.horizontal(|ui| {
                        let wtex = textures.get_animated_or_static(
                            ctx,
                            rctx.paths,
                            rctx.sprites,
                            wild.species_id,
                            wild.is_shiny,
                            rctx.elapsed_ms,
                        );
                        let wsz = fit_sprite_size(&wtex, 42.0, 42.0);
                        ui.image(egui::load::SizedTexture::new(wtex.id(), wsz));
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.horizontal(|ui| {
                                let run_reserve = 42.0;
                                let title_w = (ui.available_width() - run_reserve).max(80.0);
                                ui.allocate_ui_with_layout(
                                    Vec2::new(title_w, 18.0),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format!(
                                                    "Wild {}{wname} Lv.{}",
                                                    if wild.is_shiny { "★SHINY " } else { "" },
                                                    wild.level
                                                ))
                                                .size(12.5)
                                                .strong()
                                                .color(Color32::from_rgb(255, 220, 96)),
                                            )
                                            .truncate(),
                                        );
                                    },
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .add_enabled(
                                                rctx.catch_anim.is_none(),
                                                egui::Button::new("Run").small(),
                                            )
                                            .clicked()
                                        {
                                            actions.push(GuiAction::DismissWild);
                                        }
                                    },
                                );
                            });
                            if let Some(secs) = rem {
                                let (timer_txt, timer_col) = if secs <= 0 {
                                    (
                                        "0s — Fleeing...".to_string(),
                                        Color32::from_rgb(245, 126, 112),
                                    )
                                } else if secs < 60 {
                                    (
                                        format!("Flees in {}", format_countdown(secs)),
                                        Color32::from_rgb(255, 178, 86),
                                    )
                                } else {
                                    (
                                        format!("Flees in {}", format_countdown(secs)),
                                        Color32::from_rgb(154, 170, 198),
                                    )
                                };
                                ui.label(RichText::new(timer_txt).size(10.5).color(timer_col));
                            }
                        });
                    });

                    // Full-width Poké Ball buttons underneath
                    ui.add_space(5.0);
                    let throw_ok = !expired && rctx.catch_anim.is_none();
                    let owned_balls: Vec<_> = all_pokeball_items()
                        .filter_map(|item| {
                            let qty = rctx.snapshot.item_qty(item.key);
                            (qty > 0).then_some((item, qty))
                        })
                        .collect();
                    let already_caught = rctx
                        .snapshot
                        .pokedex
                        .get(&wild.species_id)
                        .is_some_and(|e| e.caught);
                    let catch_ctx = build_catch_context_now(
                        wild,
                        rctx.pokedex,
                        Some(partner),
                        already_caught,
                    );
                    if owned_balls.is_empty() {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Out of balls!")
                                    .size(11.0)
                                    .color(Color32::from_rgb(245, 126, 112)),
                            );
                            if ui.add(egui::Button::new("Open PokéMart").small()).clicked() {
                                actions.push(GuiAction::OpenHub(HubTab::Mart));
                            }
                        });
                    } else {
                        let scroll_out = egui::ScrollArea::vertical()
                            .id_salt("wild_ball_picker_scroll")
                            .max_height(WILD_BALL_SCROLL_MAX_H)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                                    for (item, qty) in &owned_balls {
                                        let bonus = catch_ctx
                                            .as_ref()
                                            .map(|c| effective_ball_catch_bonus(item.key, c));
                                        let is_master = item.key == "master_ball";
                                        let is_boosted = bonus
                                            .as_ref()
                                            .is_some_and(|b| b.bonus_active && !b.guaranteed);
                                        let btex = textures.get_ball(ctx, rctx.sprites, item.key);
                                        let bsz = fit_sprite_size(&btex, 13.0, 13.0);
                                        let star = if is_boosted { "★" } else { "" };
                                        let lbl =
                                            format!("{}{star} ({qty})", ball_short_label(item.key));
                                        let mut btn = egui::Button::image_and_text(
                                            egui::load::SizedTexture::new(btex.id(), bsz),
                                            RichText::new(lbl).size(11.0).color(if is_master {
                                                Color32::from_rgb(255, 226, 122)
                                            } else if is_boosted {
                                                Color32::from_rgb(126, 240, 178)
                                            } else {
                                                Color32::from_rgb(234, 240, 252)
                                            }),
                                        )
                                        .small();
                                        if is_master {
                                            btn = btn
                                                .fill(Color32::from_rgb(72, 36, 114))
                                                .stroke(Stroke::new(
                                                    1.0_f32,
                                                    Color32::from_rgb(246, 206, 84),
                                                ));
                                        } else if is_boosted {
                                            btn = btn.stroke(Stroke::new(
                                                1.0_f32,
                                                Color32::from_rgb(76, 188, 134),
                                            ));
                                        }
                                        let resp = ui.add_enabled(throw_ok, btn);
                                        let tip = match bonus {
                                            Some(b) => format!("{} — {}", item.name, b.reason),
                                            None => item.name.to_string(),
                                        };
                                        if resp.on_hover_text(tip).clicked() {
                                            actions.push(GuiAction::ThrowBall(
                                                item.key.to_string(),
                                            ));
                                        }
                                    }
                                });
                            });
                        let desired_scroll_h = scroll_out.content_size.y.min(WILD_BALL_SCROLL_MAX_H);
                        extra_scroll_h +=
                            (desired_scroll_h - scroll_out.inner_rect.height()).max(0.0);
                    }
                });
        }
    });

    content_resp.response.rect.height() + extra_scroll_h
}

/// Paints a crisp Legends-style vector upward arrow (egui's default font lacks U+2191).
pub fn draw_up_arrow(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let head = vec![
        Pos2::new(center.x, center.y - size),
        Pos2::new(center.x + size * 0.85, center.y),
        Pos2::new(center.x - size * 0.85, center.y),
    ];
    painter.add(egui::Shape::convex_polygon(head, color, Stroke::NONE));
    let shaft = Rect::from_min_max(
        Pos2::new(center.x - size * 0.32, center.y - 0.5),
        Pos2::new(center.x + size * 0.32, center.y + size * 0.9),
    );
    painter.rect_filled(shaft, CornerRadius::ZERO, color);
}

/// Renders a golden Evolution button with a painted vector upward arrow (zero missing glyphs).
pub fn draw_evolve_button(ui: &mut egui::Ui, label: &str, height: f32) -> bool {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), egui::Sense::click());
    let painter = ui.painter();
    let fill = if resp.hovered() {
        Color32::from_rgb(255, 226, 104)
    } else {
        Color32::from_rgb(252, 206, 62)
    };
    let fg = Color32::from_rgb(20, 24, 34);
    painter.rect_filled(rect, CornerRadius::same(10), fill);
    draw_up_arrow(
        painter,
        Pos2::new(rect.left() + 16.0, rect.center().y),
        5.5,
        fg,
    );
    painter.text(
        Pos2::new(rect.center().x + 6.0, rect.center().y),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(12.5),
        fg,
    );
    resp.clicked()
}

/// Paints a crisp vector circle status dot (replaces `●`/`○` glyphs missing in egui's default font).
pub fn draw_status_dot(ui: &mut egui::Ui, color: Color32, filled: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(8.0, 12.0), egui::Sense::hover());
    let center = rect.center();
    if filled {
        ui.painter().circle_filled(center, 3.6, color);
    } else {
        ui.painter().circle_stroke(center, 3.2, Stroke::new(1.3_f32, color));
    }
}

pub const TYPE_BADGE_ASPECT: f32 = 5.0;

pub fn type_badge_size(tex: Option<&egui::TextureHandle>, height: f32) -> Vec2 {
    let aspect = tex
        .map(|t| {
            let sz = t.resolution_vec2();
            if sz.y > 0.0 { sz.x / sz.y } else { TYPE_BADGE_ASPECT }
        })
        .unwrap_or(TYPE_BADGE_ASPECT);
    Vec2::new((height * aspect).round().max(1.0), height)
}

/// Renders the official bundled Gen IX Scarlet & Violet type badge PNG at `height` logical px,
/// falling back to a colored text pill if decoding ever fails.
pub fn draw_type_badge(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    textures: &mut TextureBank,
    ty: PokemonType,
    height: f32,
) {
    if let Some(tex) = textures.get_type_badge(ctx, ty) {
        let sz = type_badge_size(Some(&tex), height);
        ui.image(egui::load::SizedTexture::new(tex.id(), sz));
    } else {
        draw_type_pill(ui, ty);
    }
}

/// Renders a horizontally centered row of official Pokémon type badges inside detail panes.
pub fn draw_centered_type_badges(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    textures: &mut TextureBank,
    types: &[PokemonType],
    height: f32,
    gap: f32,
) {
    if types.is_empty() {
        return;
    }
    let resolved: Vec<(PokemonType, Option<egui::TextureHandle>, Vec2)> = types
        .iter()
        .map(|&ty| {
            let tex = textures.get_type_badge(ctx, ty);
            let sz = type_badge_size(tex.as_ref(), height);
            (ty, tex, sz)
        })
        .collect();
    let total_w: f32 = resolved.iter().map(|(_, _, sz)| sz.x).sum::<f32>()
        + gap * (resolved.len().saturating_sub(1) as f32);

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let pad = ((ui.available_width() - total_w) * 0.5).max(0.0);
        ui.add_space(pad);
        for (idx, (ty, tex, sz)) in resolved.into_iter().enumerate() {
            if idx > 0 {
                ui.add_space(gap);
            }
            if let Some(t) = tex {
                ui.image(egui::load::SizedTexture::new(t.id(), sz));
            } else {
                draw_type_pill(ui, ty);
            }
        }
    });
}

pub fn draw_type_pill(ui: &mut egui::Ui, ty: PokemonType) {
    let (r, g, b) = ty.rgb();
    egui::Frame::NONE
        .fill(Color32::from_rgb(r, g, b))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(
                RichText::new(ty.label())
                    .size(10.0)
                    .strong()
                    .color(Color32::from_rgb(16, 20, 28)),
            );
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_catch_outcome(caught: bool, fled: bool) -> CatchOutcome {
        CatchOutcome {
            caught,
            fled,
            shakes: if caught { 3 } else { 1 },
            ball_key: "poke_ball".to_string(),
            species_id: 25,
            level: 10,
            is_shiny: false,
            bonus_exp: if caught { 25 } else { 0 },
            pending_evolution: None,
        }
    }

    #[test]
    fn catch_anim_delays_reveal_until_wobble_finishes_and_fires_once() {
        let mut anim = GuiCatchAnim {
            outcome: sample_catch_outcome(true, false),
            species_name: "Pikachu".to_string(),
            started_at: Instant::now(),
            revealed: false,
        };
        assert!(!anim.should_reveal_at(0.0));
        assert!(!anim.should_reveal_at(1.89));
        assert!(anim.should_reveal_at(CATCH_ANIM_REVEAL_SECS));
        assert!(anim.should_reveal_at(2.5));

        anim.revealed = true;
        assert!(!anim.should_reveal_at(CATCH_ANIM_REVEAL_SECS));
        assert!(!anim.should_reveal_at(3.1));
    }

    #[test]
    fn geom_sync_only_fires_when_position_or_size_changes_over_1px() {
        let pos = Pos2::new(300.0, 400.0);
        let sz = Vec2::new(298.0, 166.0);
        assert!(rect_needs_geom_sync(None, pos, sz));
        assert!(!rect_needs_geom_sync(Some((pos, sz)), pos, sz));
        assert!(!rect_needs_geom_sync(
            Some((pos, sz)),
            Pos2::new(300.5, 400.5),
            sz
        ));
        assert!(rect_needs_geom_sync(
            Some((pos, sz)),
            Pos2::new(302.0, 400.0),
            sz
        ));
        assert!(rect_needs_geom_sync(
            Some((pos, sz)),
            pos,
            Vec2::new(298.0, 168.0)
        ));
    }

    #[test]
    fn speech_bubble_fade_in_never_drops_viewport_on_frame_zero() {
        assert!(speech_bubble_alpha(0.0, SPEECH_BUBBLE_LIFETIME_SECS) >= 0.03);
        assert!(speech_bubble_alpha(0.001, SPEECH_BUBBLE_LIFETIME_SECS) >= 0.03);
        assert!((speech_bubble_alpha(1.0, SPEECH_BUBBLE_LIFETIME_SECS) - 1.0).abs() < 1e-5);
        assert!(speech_bubble_alpha(SPEECH_BUBBLE_LIFETIME_SECS, SPEECH_BUBBLE_LIFETIME_SECS) <= 0.02);
    }

    #[test]
    fn small_pet_hit_rect_never_overlaps_wild_pill() {
        // Small pet: full height 148, sprite_bottom = 122, sprite_rect.expand(6).bottom() = 128
        // Wild pill centered at 137 with height 20 -> top = 127 (previously overlapped by 1-3px!)
        let sprite_rect = Rect::from_min_max(Pos2::new(29.0, 48.0), Pos2::new(103.0, 122.0));
        let wild_pill = Rect::from_center_size(Pos2::new(66.0, 137.0), Vec2::new(92.0, 20.0));
        let hit = pet_sprite_hit_rect(sprite_rect, Some(wild_pill));
        assert!(
            hit.bottom() <= wild_pill.top() - 2.0 + 1e-4,
            "hit_rect bottom ({}) must stay at least 2px above wild_pill top ({})",
            hit.bottom(),
            wild_pill.top()
        );
        assert!(!hit.intersects(wild_pill));
    }

    #[test]
    fn pet_window_size_for_sprite_enforces_pill_minimums_and_wraps_large_sprites() {
        let tiny = pet_window_size_for_sprite(Vec2::new(44.0, 44.0));
        assert_eq!(tiny, Vec2::new(124.0, 118.0));

        let charizard = pet_window_size_for_sprite(Vec2::new(192.0, 184.0));
        assert_eq!(charizard, Vec2::new(220.0, 248.0));

        assert!(pet_window_size("xlarge").x > pet_window_size("large").x);
    }

    #[test]
    fn context_menu_height_estimate_eliminates_bottom_gap_and_caps_scroll_height() {
        let collapsed = estimate_context_menu_height(ContextSubmenu::None, 0, 6);
        assert!(
            (390.0..=410.0).contains(&collapsed),
            "collapsed menu height ({collapsed}) should tightly match actual rows (~402px)"
        );
        let with_size = estimate_context_menu_height(ContextSubmenu::PetSize, 0, 6);
        assert!((with_size - collapsed - 4.0 * 27.0).abs() < 1e-3);
        let huge_box = estimate_context_menu_height(ContextSubmenu::SwitchPartner, 4, 24);
        assert_eq!(huge_box, CONTEXT_MENU_MAX_HEIGHT);
    }

    #[test]
    fn ground_shadow_stays_anchored_and_softens_during_jumps_without_clipping() {
        let draw_sz = Vec2::new(158.0, 131.0);
        let win_sz = pet_window_size_for_sprite(draw_sz);
        let full = Rect::from_min_size(Pos2::ZERO, win_sz);
        let steady_center = Pos2::new(full.center().x, full.bottom() - 26.0 - draw_sz.y * 0.5);
        let steady_rect = Rect::from_center_size(steady_center, draw_sz);
        let footprint = SpriteFootprint {
            center_x: 0.52,
            width_ratio: 0.55,
            bottom_ratio: 0.95,
        };

        let at_rest = pet_ground_shadow_layout(full, steady_rect, footprint, 0.0);
        let jumping = pet_ground_shadow_layout(full, steady_rect, footprint, -7.5);
        let dipping = pet_ground_shadow_layout(full, steady_rect, footprint, 2.0);

        // Ground baseline stays steady regardless of vertical bob/jump.
        assert!((at_rest.center.y - jumping.center.y).abs() < 1e-4);
        assert!((at_rest.center.y - dipping.center.y).abs() < 1e-4);

        // Jumping upward contracts and softens the shadow; dipping subtly expands/deepens it.
        assert!(jumping.size.x < at_rest.size.x);
        assert!(jumping.size.y < at_rest.size.y);
        assert!(jumping.peak_alpha < at_rest.peak_alpha);
        assert!(dipping.size.x > at_rest.size.x);
        assert!(dipping.peak_alpha > at_rest.peak_alpha);

        // Perspective oval stays meaningfully taller than the old flat 9px bar, and never clips.
        assert!(at_rest.size.y >= 20.0 && at_rest.size.x > at_rest.size.y * 3.0);
        for layout in [at_rest, jumping, dipping] {
            let rect = Rect::from_center_size(layout.center, layout.size);
            assert!(rect.left() >= full.left() + 1.5);
            assert!(rect.right() <= full.right() - 1.5);
            assert!(rect.bottom() <= full.bottom() - 1.5);
        }

        // Tiny and extra-large sprites also stay unclipped inside their dynamic windows.
        for sz in [Vec2::new(44.0, 44.0), Vec2::new(260.0, 240.0)] {
            let w_full = Rect::from_min_size(Pos2::ZERO, pet_window_size_for_sprite(sz));
            let s_rect = Rect::from_center_size(
                Pos2::new(w_full.center().x, w_full.bottom() - 26.0 - sz.y * 0.5),
                sz,
            );
            let lay = pet_ground_shadow_layout(w_full, s_rect, SpriteFootprint::default(), 0.0);
            let rect = Rect::from_center_size(lay.center, lay.size);
            assert!(rect.left() >= w_full.left() + 1.5);
            assert!(rect.right() <= w_full.right() - 1.5);
            assert!(rect.bottom() <= w_full.bottom() - 1.5);
        }
    }

    #[test]
    fn hover_card_dynamic_height_fits_all_states_without_clipping() {
        use crate::db::models::{TrainerProfile, WildEncounter};
        use std::collections::BTreeMap;

        let pokedex = Pokedex::load(&[1, 2, 3, 4, 5, 6, 7, 8, 9]).expect("load pokedex");
        let sprites = SpriteBank::load(&[1, 2, 3, 4, 5, 6, 7, 8, 9]).expect("load sprites");
        let config = AppConfig::default();
        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths {
            config_dir: tmp.path().join("cfg"),
            config_file: tmp.path().join("cfg/config.toml"),
            data_dir: tmp.path().join("data"),
            db_file: tmp.path().join("data/save.db"),
            packs_dir: tmp.path().join("data/packs"),
            runtime_dir: tmp.path().join("data/runtime"),
        };

        let partner = CaughtPokemon {
            id: 1,
            species_id: 6, // Charizard (dual-type Fire/Flying)
            nickname: Some("Kagy".to_string()),
            level: 47,
            exp: 2011,
            is_shiny: false,
            friendship: 255,
            everstone: false,
            caught_at: "2026-12-29T00:00:00Z".to_string(),
            caught_via: "starter".to_string(),
        };
        let sp = pokedex.get(partner.species_id);
        let sp_name = sp.map(|s| s.name.as_str()).unwrap_or("Charizard");

        let sample_task = ActiveTaskDisplay {
            ticket: Some("POKE-42".to_string()),
            label: "pull the latest codes and reinstall and restart the current version".to_string(),
            phase: TaskPhase::Doing,
            provider: "agy".to_string(),
            is_pinned: false,
            other_running_count: 2,
        };
        let sample_evos = [
            PendingEvolution {
                pokemon_id: 1,
                from_species_id: 133,
                to_species_id: 134,
                consumed_item: Some("water_stone".to_string()),
            },
            PendingEvolution {
                pokemon_id: 1,
                from_species_id: 133,
                to_species_id: 135,
                consumed_item: Some("thunder_stone".to_string()),
            },
            PendingEvolution {
                pokemon_id: 1,
                from_species_id: 133,
                to_species_id: 136,
                consumed_item: Some("fire_stone".to_string()),
            },
        ];

        let all_balls: Vec<&'static str> = all_pokeball_items().map(|b| b.key).collect();

        let cases: &[(&str, bool, usize, bool, usize)] = &[
            ("base_only", false, 0, false, 0),
            ("base_with_task", true, 0, false, 0),
            ("wild_0_balls", true, 0, true, 0),
            ("wild_3_balls", true, 0, true, 3),
            ("wild_8_balls", true, 0, true, 8),
            ("wild_16_balls_scroll", true, 0, true, 16),
            ("full_task_3evos_wild_10balls", true, 3, true, 10),
        ];

        let egui_ctx = egui::Context::default();
        let mut textures = TextureBank::default();

        for &(name, with_task, evo_count, with_wild, ball_count) in cases {
            let mut inventory = BTreeMap::new();
            for &key in all_balls.iter().take(ball_count) {
                inventory.insert(key.to_string(), 9);
            }
            let wild = with_wild.then(|| WildEncounter {
                encounter_id: 7,
                species_id: 749, // Mudbray
                level: 45,
                is_shiny: false,
                spawned_at: chrono::Utc::now().to_rfc3339(),
                source_reason: "test".to_string(),
            });
            let snapshot = TrainerSnapshot {
                profile: TrainerProfile {
                    name: "locbq".to_string(),
                    revision: 1,
                    active_pokemon_id: Some(1),
                    pokecoins: 125_000,
                    streak_days: 120,
                    best_streak: 120,
                    last_active_date: None,
                    total_tasks: 50,
                    total_commits: 20,
                    total_exp_earned: 50_000,
                    milestone_counter: 0,
                },
                active_partner: Some(partner.clone()),
                box_pokemon: vec![partner.clone()],
                pokedex: BTreeMap::new(),
                inventory,
                wild_encounter: wild,
                recent_activity: Vec::new(),
            };
            let evos = &sample_evos[..evo_count];
            let rctx = PetRenderCtx {
                snapshot: &snapshot,
                pokedex: &pokedex,
                sprites: &sprites,
                config: &config,
                paths: &paths,
                ready_evos: evos,
                caught_species_count: 1025,
                mood: CompanionMood::Thinking,
                active_app: Some("agy"),
                active_task: with_task.then_some(&sample_task),
                toast: None,
                hearts: &[],
                catch_anim: None,
                elapsed_ms: 0,
                pet_visible: true,
            };
            let key = HoverCardLayoutKey {
                has_task: with_task,
                has_everstone: false,
                ready_evos_count: evo_count,
                has_wild: with_wild,
                wild_has_timer: with_wild,
                owned_ball_types: ball_count,
            };

            let measure_at = |vp_h: f32, textures: &mut TextureBank| -> (f32, f32, f32, f32) {
                let mut needed_h = 0.0_f32;
                let mut inner_h = 0.0_f32;
                let mut used_w = 0.0_f32;
                let mut inner_w = 0.0_f32;
                let mut actions = Vec::new();
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        Pos2::ZERO,
                        Vec2::new(HOVER_CARD_WIDTH, vp_h),
                    )),
                    ..Default::default()
                };
                let mut out = egui_ctx.run_ui(input, |ui| {
                    let c = ui.ctx().clone();
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ui, |ui| {
                            let card_rect = ui.max_rect().shrink(HOVER_CARD_OUTER_MARGIN);
                            let inner = card_rect.shrink(HOVER_CARD_INNER_PADDING);
                            inner_h = inner.height();
                            inner_w = inner.width();
                            let scope =
                                ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                                    needed_h = render_hover_card_contents(
                                        &c,
                                        ui,
                                        &rctx,
                                        textures,
                                        &partner,
                                        sp,
                                        sp_name,
                                        &mut actions,
                                    );
                                });
                            used_w = scope.response.rect.width();
                        });
                });
                out.textures_delta.clear();
                (needed_h, inner_h, used_w, inner_w)
            };

            // Frame 1 at estimated height -> compute exact settled height
            let est_h = estimate_hover_card_height(key);
            let (needed_f1, _, _, _) = measure_at(est_h, &mut textures);
            let exact_h = (needed_f1 + HOVER_CARD_VERTICAL_CHROME)
                .ceil()
                .clamp(120.0, HOVER_CARD_MAX_HEIGHT);

            // Frame 2 at settled exact_h -> content must fit completely inside inner (zero clipping)
            let (needed_f2, inner_h_f2, used_w_f2, inner_w_f2) = measure_at(exact_h, &mut textures);
            assert!(
                needed_f2 <= inner_h_f2 + 0.5,
                "[{name}] content ({needed_f2:.1}px) overflowed settled inner height ({inner_h_f2:.1}px, card_h={exact_h:.1}px, est_h={est_h:.1}px)"
            );
            assert!(
                used_w_f2 <= inner_w_f2 + 0.5,
                "[{name}] content width ({used_w_f2:.1}px) overflowed inner width ({inner_w_f2:.1}px)"
            );
            assert!(
                exact_h < HOVER_CARD_MAX_HEIGHT,
                "[{name}] settled card_h ({exact_h:.1}px) should stay below HOVER_CARD_MAX_HEIGHT ({HOVER_CARD_MAX_HEIGHT})"
            );
            assert!(
                (est_h - exact_h).abs() <= 12.0,
                "[{name}] estimate ({est_h:.1}px) drifted too far from settled exact height ({exact_h:.1}px)"
            );
        }

        // HoverCardState preserves measured height across hide/show cycles and clears fully on reset.
        let mut state = HoverCardState::default();
        let sample_key = HoverCardLayoutKey {
            has_task: true,
            has_everstone: false,
            ready_evos_count: 0,
            has_wild: true,
            wild_has_timer: true,
            owned_ball_types: 3,
        };
        state.last_applied_rect = Some((Pos2::new(100.0, 100.0), Vec2::new(HOVER_CARD_WIDTH, 262.0)));
        state.measured_height = Some((sample_key, 262.0));
        state.reset_applied_rect();
        assert!(state.last_applied_rect.is_none());
        assert_eq!(state.measured_height, Some((sample_key, 262.0)));
        state.clear();
        assert!(state.measured_height.is_none());
    }

    #[test]
    fn popup_anchor_clears_full_flapping_sprite_wings_for_hover_card_and_speech_bubble() {
        let draw_sz = Vec2::new(156.0, 148.0);
        let win_sz = pet_window_size_for_sprite(draw_sz);
        let pet_outer = Rect::from_min_size(Pos2::new(500.0, 420.0), win_sz);
        let full_sprite_top = pet_outer.bottom() - 26.0 - draw_sz.y;

        // Using full sprite height (draw_sz.y) rather than median resting height clears raised wings.
        let anchor = pet_visual_anchor_rect(pet_outer, draw_sz.y, false, true);
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1440.0, 900.0));

        let card_sz = Vec2::new(HOVER_CARD_WIDTH, 280.0);
        let card_pos = position_hover_card(anchor, card_sz, screen);
        let card_bottom = card_pos.y + card_sz.y;
        assert!(
            card_bottom <= full_sprite_top - 8.0 + 1e-3,
            "hover card bottom ({card_bottom}) must clear full sprite top ({full_sprite_top}) by >=8px"
        );
        // Hover card bottom still sits within the pet window's transparent headroom so moving the
        // cursor up from the pet to the card stays seamlessly inside the hover zone.
        assert!(
            card_bottom >= pet_outer.top(),
            "hover card bottom ({card_bottom}) should stay bridged to pet window top ({})",
            pet_outer.top()
        );

        let bubble_sz = Vec2::new(220.0, 62.0);
        let (bubble_pos, tail_bottom) = position_speech_bubble(anchor, bubble_sz, screen);
        assert!(tail_bottom);
        let bubble_bottom = bubble_pos.y + bubble_sz.y;
        assert!(
            bubble_bottom <= full_sprite_top - 4.0 + 1e-3,
            "speech bubble bottom ({bubble_bottom}) must clear full sprite top ({full_sprite_top})"
        );
    }
}
