use crate::config::{AppConfig, AppPaths, PacingPreset, SpriteStyle};
use crate::data::Pokedex;
use crate::data::packs::{ALL_GENERATIONS, GENERATIONS};
use crate::data::species::pretty_item_key;
use crate::db::models::TrainerSnapshot;
use crate::game::evolution::all_ready_evolutions;
use crate::game::shop::{
    ItemCategory, SHOP_CATALOG, filtered_shop_items, find_shop_item, format_coins, format_price,
};
use crate::game::{exp_progress_in_level, streak_multiplier};
use crate::gui::GuiAction;
use crate::gui::pet_viewport::{
    draw_centered_type_badges, draw_evolve_button, draw_status_dot,
};
use crate::gui::textures::{TextureBank, fit_sprite_size};
use crate::signals::connectors::{ConnectorStatus, app_display_name};
use crate::signals::task_context::{ActiveTaskDisplay, PinnedTask};
use crate::sprites::SpriteBank;
use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke, Vec2};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HubTab {
    Starter,
    Box,
    Pokedex,
    Mart,
    Connections,
    Settings,
}

type FilteredSpeciesCache = (String, Option<u8>, Vec<u8>, Vec<u16>);

fn species_matches_hub_query(s: &crate::data::species::Species, q: &str) -> bool {
    if q.is_empty() {
        return true;
    }
    if s.name.to_ascii_lowercase().contains(q)
        || s.types
            .iter()
            .any(|t| t.label().to_ascii_lowercase().contains(q))
    {
        return true;
    }
    if q.bytes().any(|b| b.is_ascii_digit() || b == b'#') {
        return format!("#{:04}", s.id).contains(q)
            || format!("#{:03}", s.id).contains(q)
            || s.id.to_string() == q;
    }
    false
}

pub struct HubState {
    pub active_tab: HubTab,
    pub starter_query: String,
    pub starter_gen_filter: Option<u8>,
    pub starter_selected_id: u16,
    pub starter_nickname: String,
    pub box_selected_id: Option<i64>,
    pub box_nickname_buf: String,
    pub box_nickname_loaded_for: Option<i64>,
    pub dex_query: String,
    pub dex_gen_filter: Option<u8>,
    pub dex_selected_id: u16,
    pub mart_category_filter: Option<ItemCategory>,
    pub trainer_name_buf: String,
    pub volume_preview: Option<u32>,
    pub pinned_task_buf: String,
    pub custom_ticket_buf: String,
    pub reset_modal_open: bool,
    pub reset_full_factory: bool,
    pub status_banner: Option<String>,
    starter_filtered_cache: FilteredSpeciesCache,
    dex_filtered_cache: FilteredSpeciesCache,
    dex_counts_cache: Option<(i64, usize, (usize, usize, usize))>,
    #[cfg(test)]
    starter_filter_recomputes: usize,
    #[cfg(test)]
    dex_filter_recomputes: usize,
}

impl HubState {
    pub fn new(
        trainer_name: &str,
        needs_starter: bool,
        pinned_task_raw: Option<&str>,
        custom_ticket_pattern: Option<&str>,
    ) -> Self {
        Self {
            active_tab: if needs_starter {
                HubTab::Starter
            } else {
                HubTab::Box
            },
            starter_query: String::new(),
            starter_gen_filter: None,
            starter_selected_id: 25,
            starter_nickname: String::new(),
            box_selected_id: None,
            box_nickname_buf: String::new(),
            box_nickname_loaded_for: None,
            dex_query: String::new(),
            dex_gen_filter: None,
            dex_selected_id: 1,
            mart_category_filter: None,
            trainer_name_buf: trainer_name.to_string(),
            volume_preview: None,
            pinned_task_buf: pinned_task_raw.unwrap_or("").to_string(),
            custom_ticket_buf: custom_ticket_pattern.unwrap_or("").to_string(),
            reset_modal_open: false,
            reset_full_factory: false,
            status_banner: None,
            starter_filtered_cache: (String::new(), None, Vec::new(), Vec::new()),
            dex_filtered_cache: (String::new(), None, Vec::new(), Vec::new()),
            dex_counts_cache: None,
            #[cfg(test)]
            starter_filter_recomputes: 0,
            #[cfg(test)]
            dex_filter_recomputes: 0,
        }
    }
}

const HUB_PANEL_FILL: Color32 = Color32::from_rgb(16, 20, 31);

fn ensure_hub_visuals(ctx: &egui::Context) -> bool {
    if ctx.global_style().visuals.panel_fill != HUB_PANEL_FILL {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = HUB_PANEL_FILL;
        visuals.window_fill = Color32::from_rgb(20, 26, 40);
        ctx.set_visuals(visuals);
        true
    } else {
        false
    }
}

impl HubState {
    pub fn enforce_starter_tab_guard(&mut self, needs_starter: bool) {
        if needs_starter && matches!(self.active_tab, HubTab::Box | HubTab::Pokedex | HubTab::Mart)
        {
            self.active_tab = HubTab::Starter;
        }
    }

    pub fn sanitize_gen_filters(&mut self, enabled_generations: &[u8]) {
        if let Some(g) = self.starter_gen_filter
            && !enabled_generations.contains(&g)
        {
            self.starter_gen_filter = None;
        }
        if let Some(g) = self.dex_gen_filter
            && !enabled_generations.contains(&g)
        {
            self.dex_gen_filter = None;
        }
    }

    pub fn sync_dex_counts(
        &mut self,
        revision: i64,
        pokedex_len: usize,
        counts: (usize, usize, usize),
    ) {
        self.dex_counts_cache = Some((revision, pokedex_len, counts));
    }

    pub fn dex_counts(&mut self, snapshot: &TrainerSnapshot) -> (usize, usize, usize) {
        let rev = snapshot.profile.revision;
        let len = snapshot.pokedex.len();
        if let Some((c_rev, c_len, counts)) = self.dex_counts_cache
            && c_rev == rev
            && c_len == len
        {
            return counts;
        }
        let counts = (
            snapshot.caught_species_count(),
            snapshot.seen_species_count(),
            snapshot.shiny_species_count(),
        );
        self.dex_counts_cache = Some((rev, len, counts));
        counts
    }

    pub fn starter_filtered_ids(
        &mut self,
        pokedex: &Pokedex,
        enabled_generations: &[u8],
    ) -> &[u16] {
        let q_norm = self.starter_query.trim();
        let cache_hit = !self.starter_filtered_cache.2.is_empty()
            && self.starter_filtered_cache.0 == q_norm
            && self.starter_filtered_cache.1 == self.starter_gen_filter
            && self.starter_filtered_cache.2.as_slice() == enabled_generations;
        if !cache_hit {
            let q = q_norm.to_ascii_lowercase();
            let gen_filter = self.starter_gen_filter;
            let ids: Vec<u16> = pokedex
                .starter_choices()
                .into_iter()
                .filter(|s| {
                    gen_filter.is_none_or(|g| s.generation == g) && species_matches_hub_query(s, &q)
                })
                .map(|s| s.id)
                .collect();
            self.starter_filtered_cache.0.clear();
            self.starter_filtered_cache.0.push_str(q_norm);
            self.starter_filtered_cache.1 = gen_filter;
            self.starter_filtered_cache.2.clear();
            self.starter_filtered_cache
                .2
                .extend_from_slice(enabled_generations);
            self.starter_filtered_cache.3 = ids;
            #[cfg(test)]
            {
                self.starter_filter_recomputes += 1;
            }
        }
        &self.starter_filtered_cache.3
    }

    pub fn dex_filtered_ids(&mut self, pokedex: &Pokedex, enabled_generations: &[u8]) -> &[u16] {
        let q_norm = self.dex_query.trim();
        let cache_hit = !self.dex_filtered_cache.2.is_empty()
            && self.dex_filtered_cache.0 == q_norm
            && self.dex_filtered_cache.1 == self.dex_gen_filter
            && self.dex_filtered_cache.2.as_slice() == enabled_generations;
        if !cache_hit {
            let q = q_norm.to_ascii_lowercase();
            let gen_filter = self.dex_gen_filter;
            let ids: Vec<u16> = pokedex
                .all()
                .into_iter()
                .filter(|s| {
                    gen_filter.is_none_or(|g| s.generation == g) && species_matches_hub_query(s, &q)
                })
                .map(|s| s.id)
                .collect();
            self.dex_filtered_cache.0.clear();
            self.dex_filtered_cache.0.push_str(q_norm);
            self.dex_filtered_cache.1 = gen_filter;
            self.dex_filtered_cache.2.clear();
            self.dex_filtered_cache
                .2
                .extend_from_slice(enabled_generations);
            self.dex_filtered_cache.3 = ids;
            #[cfg(test)]
            {
                self.dex_filter_recomputes += 1;
            }
        }
        &self.dex_filtered_cache.3
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_trainer_hub_viewport(
    root_ctx: &egui::Context,
    hub: &mut HubState,
    open_flag: &mut bool,
    snapshot: &TrainerSnapshot,
    pokedex: &Pokedex,
    sprites: &SpriteBank,
    config: &AppConfig,
    paths: &AppPaths,
    textures: &mut TextureBank,
    active_app: Option<&str>,
    active_task: Option<&ActiveTaskDisplay>,
    pinned_task: Option<&PinnedTask>,
    connector_statuses: &[ConnectorStatus],
    startup_enabled: bool,
    focus_now: bool,
    elapsed_ms: u64,
) -> Vec<GuiAction> {
    let mut actions = Vec::new();
    let needs_starter = snapshot.active_partner.is_none();
    hub.enforce_starter_tab_guard(needs_starter);

    let builder = egui::ViewportBuilder::default()
        .with_title("Poke Companion — Trainer Hub")
        .with_inner_size([920.0, 660.0])
        .with_min_inner_size([740.0, 500.0])
        .with_resizable(true);

    root_ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of("poke_trainer_hub"),
        builder,
        |vp_ui, _class| {
            let ctx = vp_ui.ctx().clone();
            let ctx = &ctx;
            if ctx.input(|i| i.viewport().close_requested()) {
                *open_flag = false;
                return;
            }

            if focus_now {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }

            let _ = ensure_hub_visuals(ctx);

            egui::Panel::top("hub_top_bar")
                .frame(
                    egui::Frame::NONE
                        .fill(Color32::from_rgb(22, 28, 44))
                        .inner_margin(egui::Margin::symmetric(14, 10)),
                )
                .show(vp_ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("★ POKE COMPANION")
                                .size(17.0)
                                .strong()
                                .color(Color32::from_rgb(255, 214, 74)),
                        );
                        ui.separator();
                        let p = &snapshot.profile;
                        let (caught_count, _, _) = hub.dex_counts(snapshot);
                        ui.label(
                            RichText::new(format!(
                                "Trainer {}   •   {}   •   Streak {}d ({:.2}x)   •   Lifetime Dex {}/{}",
                                p.name,
                                format_price(p.pokecoins),
                                p.streak_days,
                                streak_multiplier(p.streak_days),
                                caught_count,
                                pokedex.lifetime_count()
                            ))
                            .size(12.5)
                            .color(Color32::from_rgb(200, 212, 236)),
                        );
                    });

                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        let tabs: &[(HubTab, &str, bool)] = &[
                            (HubTab::Starter, "Starter Picker", true),
                            (HubTab::Box, "PC Box", !needs_starter),
                            (HubTab::Pokedex, "Pokédex", !needs_starter),
                            (HubTab::Mart, "PokéMart", !needs_starter),
                            (HubTab::Connections, "Connections", true),
                            (HubTab::Settings, "Settings & Reset", true),
                        ];
                        for &(tab, label, enabled) in tabs {
                            let selected = hub.active_tab == tab;
                            let btn = egui::Button::new(
                                RichText::new(label)
                                    .size(13.0)
                                    .strong()
                                    .color(if selected {
                                        Color32::from_rgb(18, 22, 34)
                                    } else {
                                        Color32::from_rgb(222, 230, 246)
                                    }),
                            )
                            .fill(if selected {
                                Color32::from_rgb(255, 210, 68)
                            } else {
                                Color32::from_rgb(34, 42, 62)
                            })
                            .corner_radius(CornerRadius::same(8));
                            if ui.add_enabled(enabled, btn).clicked() {
                                hub.active_tab = tab;
                                hub.status_banner = None;
                            }
                        }
                    });
                });

            if let Some(ref banner) = hub.status_banner {
                egui::Panel::bottom("hub_status_bar")
                    .frame(
                        egui::Frame::NONE
                            .fill(Color32::from_rgb(26, 34, 52))
                            .inner_margin(egui::Margin::symmetric(14, 6)),
                    )
                    .show(vp_ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(banner)
                                    .size(12.5)
                                    .color(Color32::from_rgb(255, 218, 92)),
                            )
                            .wrap(),
                        );
                    });
            }

            egui::CentralPanel::default()
                .frame(
                    egui::Frame::NONE
                        .fill(HUB_PANEL_FILL)
                        .inner_margin(egui::Margin::same(14)),
                )
                .show(vp_ui, |ui| match hub.active_tab {
                    HubTab::Starter => render_starter_tab(
                        ctx,
                        ui,
                        hub,
                        snapshot,
                        pokedex,
                        sprites,
                        config,
                        paths,
                        textures,
                        elapsed_ms,
                        &mut actions,
                    ),
                    HubTab::Box => render_box_tab(
                        ctx,
                        ui,
                        hub,
                        snapshot,
                        pokedex,
                        sprites,
                        paths,
                        textures,
                        elapsed_ms,
                        &mut actions,
                    ),
                    HubTab::Pokedex => render_pokedex_tab(
                        ctx,
                        ui,
                        hub,
                        snapshot,
                        pokedex,
                        sprites,
                        config,
                        paths,
                        textures,
                        elapsed_ms,
                    ),
                    HubTab::Mart => {
                        render_mart_tab(ctx, ui, hub, snapshot, sprites, textures, &mut actions)
                    }
                    HubTab::Connections => render_connections_tab(
                        ui,
                        hub,
                        config,
                        active_app,
                        active_task,
                        pinned_task,
                        connector_statuses,
                        &mut actions,
                    ),
                    HubTab::Settings => render_settings_tab(
                        ctx,
                        ui,
                        hub,
                        config,
                        startup_enabled,
                        &mut actions,
                    ),
                });
        },
    );

    actions
}

fn responsive_grid_metrics(
    avail_width: f32,
    target_card_w: f32,
    gap: f32,
    min_cols: usize,
    max_cols: usize,
) -> (usize, f32) {
    let usable = (avail_width - 14.0).max(200.0);
    let cols = ((usable + gap) / (target_card_w + gap)).floor() as usize;
    let cols = cols.clamp(min_cols, max_cols);
    let cell_w = ((usable - gap * (cols as f32 - 1.0)) / cols as f32)
        .floor()
        .max(80.0);
    (cols, cell_w)
}

/// Resolves how a caught Pokémon's origin (`caught_via`) displays in the PC Box detail header:
/// official Poké Ball sprite icon beside `#NNNN Species` (with tooltip) for all 26 bundled balls,
/// avoiding raw snake_case keys like `via great_ball`.
pub(crate) fn caught_via_display(
    caught_via: &str,
    species_id: u16,
    species_name: &str,
) -> (Option<&'static str>, String, Option<String>) {
    if caught_via == "starter" {
        return (
            Some("poke_ball"),
            format!("#{species_id:04} {species_name}  •  Starter"),
            Some("Starter Partner (Poke Ball)".to_string()),
        );
    }
    if let Some(item) = find_shop_item(caught_via)
        && item.category == ItemCategory::PokeBall
    {
        return (
            Some(item.key),
            format!("#{species_id:04} {species_name}"),
            Some(format!("Caught in {}", item.name)),
        );
    }
    (
        None,
        format!(
            "#{species_id:04} {species_name}  •  {}",
            pretty_item_key(caught_via)
        ),
        None,
    )
}

/// Renders a pixel sprite dead-centered inside an exact `slot_size x slot_size` box so every
/// Pokemon grid card (whether wide like Geodude/Zubat or tall like Tentacool/Oddish) shares
/// the exact same uniform height.
fn draw_centered_sprite_slot(ui: &mut egui::Ui, tex: &egui::TextureHandle, slot_size: f32) {
    let (slot_rect, _) = ui.allocate_exact_size(Vec2::splat(slot_size), egui::Sense::hover());
    let draw_sz = fit_sprite_size(tex, slot_size - 4.0, slot_size - 4.0);
    let img_rect = egui::Rect::from_center_size(slot_rect.center(), draw_sz);
    ui.painter().image(
        tex.id(),
        img_rect,
        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1.0, 1.0)),
        Color32::WHITE,
    );
}

/// Renders a fixed-size `(cell_w, card_h)` species card inside a virtualized `show_rows` row so
/// cards never stretch, overlap, or overflow into adjacent columns.
#[allow(clippy::too_many_arguments)]
fn draw_virtual_species_card(
    ui: &mut egui::Ui,
    cell_w: f32,
    card_h: f32,
    fill: Color32,
    stroke: Stroke,
    tex: &egui::TextureHandle,
    title: &str,
    title_size: f32,
    title_strong: bool,
    title_color: Color32,
    id_text: &str,
    id_size: f32,
    id_color: Color32,
) -> egui::Response {
    let (card_rect, resp) =
        ui.allocate_exact_size(Vec2::new(cell_w, card_h), egui::Sense::click());
    let painter = ui.painter();
    painter.rect_filled(card_rect, CornerRadius::same(10), fill);
    painter.rect_stroke(
        card_rect,
        CornerRadius::same(10),
        stroke,
        egui::StrokeKind::Inside,
    );

    let inner_rect = card_rect.shrink(6.0);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner_rect)
            .layout(egui::Layout::top_down(egui::Align::Center)),
    );
    child.set_clip_rect(inner_rect.intersect(ui.clip_rect()));
    child.spacing_mut().item_spacing.y = 2.0;

    draw_centered_sprite_slot(&mut child, tex, 56.0);
    let mut title_rt = RichText::new(title).size(title_size).color(title_color);
    if title_strong {
        title_rt = title_rt.strong();
    }
    child.add(egui::Label::new(title_rt).truncate().selectable(false));
    child.add(
        egui::Label::new(RichText::new(id_text).size(id_size).color(id_color))
            .truncate()
            .selectable(false),
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Renders a virtualized vertical `ScrollArea::show_rows` inside a scoped `Ui` whose
/// `item_spacing.y` is set to `gap` before `show_rows` computes `row_height_with_spacing`.
fn show_virtual_species_rows<R>(
    ui: &mut egui::Ui,
    id_salt: &str,
    row_h: f32,
    gap: f32,
    num_rows: usize,
    add_rows: impl FnOnce(&mut egui::Ui, std::ops::Range<usize>) -> R,
) -> egui::scroll_area::ScrollAreaOutput<R> {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = gap;
        egui::ScrollArea::vertical()
            .id_salt(id_salt)
            .show_rows(ui, row_h, num_rows, add_rows)
    })
    .inner
}

#[allow(clippy::too_many_arguments)]
fn render_starter_tab(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    hub: &mut HubState,
    snapshot: &TrainerSnapshot,
    pokedex: &Pokedex,
    sprites: &SpriteBank,
    config: &AppConfig,
    paths: &AppPaths,
    textures: &mut TextureBank,
    elapsed_ms: u64,
    actions: &mut Vec<GuiAction>,
) {
    hub.sanitize_gen_filters(&config.gameplay.enabled_generations);

    let filtered_len = {
        let cur_selected = hub.starter_selected_id;
        let ids = hub.starter_filtered_ids(pokedex, &config.gameplay.enabled_generations);
        let first_id = ids.first().copied();
        let has_selected = ids.contains(&cur_selected);
        let len = ids.len();
        if !has_selected && let Some(first) = first_id {
            hub.starter_selected_id = first;
        }
        len
    };

    let has_partner = snapshot.active_partner.is_some();

    ui.add(
        egui::Label::new(
            RichText::new(if has_partner {
                "Browse All First-Stage Starters (Reset Save in Settings to choose a fresh starter)"
            } else {
                "Choose Your First-Stage Pokemon Partner! (All unevolved non-special Pokemon across enabled generations)"
            })
            .size(13.5)
            .strong()
            .color(Color32::from_rgb(245, 248, 255)),
        )
        .wrap(),
    );
    ui.add_space(6.0);

    ui.horizontal_wrapped(|ui| {
        if ui
            .selectable_label(hub.starter_gen_filter.is_none(), "All")
            .clicked()
        {
            hub.starter_gen_filter = None;
        }
        for &g in &config.gameplay.enabled_generations {
            if ui
                .selectable_label(hub.starter_gen_filter == Some(g), format!("Gen {g}"))
                .clicked()
            {
                hub.starter_gen_filter = Some(g);
            }
        }
        ui.add_space(6.0);
        ui.label(
            RichText::new(format!("{filtered_len} available"))
                .size(11.5)
                .color(Color32::from_rgb(160, 176, 206)),
        );
    });
    ui.add_space(6.0);

    ui.columns(2, |cols| {
        cols[0].horizontal(|ui| {
            ui.label("Search:");
            ui.add(
                egui::TextEdit::singleline(&mut hub.starter_query)
                    .hint_text("name, #id, or type (e.g. fire, froakie, eevee)")
                    .desired_width((ui.available_width() - 8.0).max(120.0)),
            );
        });
        cols[0].add_space(8.0);

        // Refresh cache after inline filter edits (O(1) hit when unchanged)
        let _ = hub.starter_filtered_ids(pokedex, &config.gameplay.enabled_generations);
        if !hub.starter_filtered_cache.3.contains(&hub.starter_selected_id)
            && let Some(&first) = hub.starter_filtered_cache.3.first()
        {
            hub.starter_selected_id = first;
        }

        let cached_ids = &hub.starter_filtered_cache.3;
        let selected_id = &mut hub.starter_selected_id;

        let gap = 8.0;
        let (cols_n, cell_w) = responsive_grid_metrics(cols[0].available_width(), 96.0, gap, 2, 5);
        let num_rows = cached_ids.len().div_ceil(cols_n);
        let row_h = 104.0;
        let row_w = cols_n as f32 * cell_w + (cols_n.saturating_sub(1) as f32) * gap;

        show_virtual_species_rows(
            &mut cols[0],
            "starter_grid_scroll",
            row_h,
            gap,
            num_rows,
            |ui, row_range| {
                for row_idx in row_range {
                    let start = row_idx * cols_n;
                    let end = (start + cols_n).min(cached_ids.len());
                    ui.allocate_ui_with_layout(
                        Vec2::new(row_w, row_h),
                        egui::Layout::left_to_right(egui::Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for &sp_id in &cached_ids[start..end] {
                                let Some(sp) = pokedex.get(sp_id) else {
                                    continue;
                                };
                                let selected = sp.id == *selected_id;
                                let is_featured = sp.is_featured_starter();
                                let fill = if selected {
                                    Color32::from_rgb(46, 56, 84)
                                } else {
                                    Color32::from_rgb(24, 30, 46)
                                };
                                let stroke = Stroke::new(
                                    if selected { 2.0_f32 } else { 1.0_f32 },
                                    if selected {
                                        Color32::from_rgb(255, 214, 74)
                                    } else {
                                        Color32::from_rgb(46, 56, 78)
                                    },
                                );
                                let tex = textures.get_static(ctx, sprites, sp.id, false);
                                let star = if is_featured { "★ " } else { "" };
                                let title = format!("{star}{}", sp.name);
                                let id_text = format!("#{:04}", sp.id);
                                if draw_virtual_species_card(
                                    ui,
                                    cell_w,
                                    row_h,
                                    fill,
                                    stroke,
                                    &tex,
                                    &title,
                                    11.0,
                                    true,
                                    Color32::from_rgb(240, 245, 255),
                                    &id_text,
                                    10.0,
                                    Color32::from_rgb(138, 152, 178),
                                )
                                .clicked()
                                {
                                    *selected_id = sp.id;
                                }
                            }
                        },
                    );
                }
            },
        );

        // Right: Live Animated Preview (scrollable so buttons are never cut off)
        egui::ScrollArea::vertical()
            .id_salt("starter_detail_scroll")
            .show(&mut cols[1], |ui| {
                if let Some(sp) = pokedex.get(hub.starter_selected_id) {
                    let pane_w = (ui.available_width() - 38.0).max(240.0);
                    egui::Frame::NONE
                        .fill(Color32::from_rgb(22, 28, 44))
                        .stroke(Stroke::new(1.2_f32, Color32::from_rgb(56, 68, 96)))
                        .corner_radius(CornerRadius::same(14))
                        .inner_margin(egui::Margin::same(16))
                        .show(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                ui.set_width(pane_w);
                                ui.label(
                                    RichText::new(format!("#{:04} {}", sp.id, sp.name))
                                        .size(21.0)
                                        .strong()
                                        .color(Color32::from_rgb(255, 214, 74)),
                                );
                                ui.add_space(6.0);
                                draw_centered_type_badges(ctx, ui, textures, &sp.types, 20.0, 8.0);
                                ui.add_space(12.0);
                                let tex = textures.get_animated_or_static(
                                    ctx,
                                    paths,
                                    sprites,
                                    sp.id,
                                    false,
                                    elapsed_ms,
                                );
                                let sz = fit_sprite_size(&tex, 124.0, 124.0);
                                ui.image(egui::load::SizedTexture::new(tex.id(), sz));
                                ui.add_space(12.0);

                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&sp.flavor)
                                            .size(12.5)
                                            .color(Color32::from_rgb(212, 222, 240)),
                                    )
                                    .wrap(),
                                );
                                ui.add_space(10.0);

                                let evo_chain = if sp.evolutions.is_empty() {
                                    "Single-stage Pokemon (no evolution)".to_string()
                                } else {
                                    let parts: Vec<String> = sp
                                        .evolutions
                                        .iter()
                                        .map(|r| {
                                            let tgt = pokedex
                                                .get(r.to)
                                                .map(|t| t.name.as_str())
                                                .unwrap_or("?");
                                            r.describe(tgt)
                                        })
                                        .collect();
                                    format!("Evolves: {}", parts.join("  /  "))
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(evo_chain)
                                            .size(12.0)
                                            .color(Color32::from_rgb(86, 220, 240)),
                                    )
                                    .wrap(),
                                );
                                ui.add_space(14.0);

                                if !has_partner {
                                    ui.horizontal(|ui| {
                                        ui.label("Optional Nickname:");
                                        ui.add(
                                            egui::TextEdit::singleline(&mut hub.starter_nickname)
                                                .hint_text(&sp.name)
                                                .desired_width(160.0),
                                        );
                                    });
                                    ui.add_space(14.0);
                                    let btn = egui::Button::new(
                                        RichText::new(format!("Choose {} as Partner!", sp.name))
                                            .size(14.5)
                                            .strong()
                                            .color(Color32::from_rgb(18, 22, 34)),
                                    )
                                    .fill(Color32::from_rgb(255, 210, 68))
                                    .corner_radius(CornerRadius::same(12))
                                    .min_size(Vec2::new(230.0, 36.0));
                                    if ui.add(btn).clicked() {
                                        let nick = hub.starter_nickname.trim().to_string();
                                        actions.push(GuiAction::ChooseStarter {
                                            species_id: sp.id,
                                            nickname: if nick.is_empty() { None } else { Some(nick) },
                                        });
                                        hub.starter_nickname.clear();
                                        hub.active_tab = HubTab::Box;
                                    }
                                } else if ui
                                    .button("Want a new starter? Go to Settings & Reset »")
                                    .clicked()
                                {
                                    hub.active_tab = HubTab::Settings;
                                    hub.reset_modal_open = true;
                                }
                            });
                        });
                }
            });
    });
}

#[allow(clippy::too_many_arguments)]
fn render_box_tab(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    hub: &mut HubState,
    snapshot: &TrainerSnapshot,
    pokedex: &Pokedex,
    sprites: &SpriteBank,
    paths: &AppPaths,
    textures: &mut TextureBank,
    elapsed_ms: u64,
    actions: &mut Vec<GuiAction>,
) {
    if snapshot.box_pokemon.is_empty() {
        ui.label("No Pokemon caught yet. Choose a starter first!");
        return;
    }

    let active_id = snapshot.active_partner.as_ref().map(|p| p.id);
    if hub
        .box_selected_id
        .is_none_or(|id| !snapshot.box_pokemon.iter().any(|p| p.id == id))
    {
        hub.box_selected_id = active_id.or_else(|| snapshot.box_pokemon.first().map(|p| p.id));
    }

    ui.columns(2, |cols| {
        cols[0].add(
            egui::Label::new(
                RichText::new(format!(
                    "Caught Pokemon ({}) — Click to inspect or switch active partner",
                    snapshot.box_pokemon.len()
                ))
                .size(13.0)
                .color(Color32::from_rgb(186, 200, 224)),
            )
            .wrap(),
        );
        cols[0].add_space(6.0);

        let gap = 8.0;
        let (cols_n, cell_w) = responsive_grid_metrics(cols[0].available_width(), 102.0, gap, 2, 5);
        let num_rows = snapshot.box_pokemon.len().div_ceil(cols_n);
        let row_h = 104.0;
        let row_w = cols_n as f32 * cell_w + (cols_n.saturating_sub(1) as f32) * gap;

        show_virtual_species_rows(
            &mut cols[0],
            "box_grid_scroll",
            row_h,
            gap,
            num_rows,
            |ui, row_range| {
                for row_idx in row_range {
                    let start = row_idx * cols_n;
                    let end = (start + cols_n).min(snapshot.box_pokemon.len());
                    ui.allocate_ui_with_layout(
                        Vec2::new(row_w, row_h),
                        egui::Layout::left_to_right(egui::Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for mon in &snapshot.box_pokemon[start..end] {
                                let is_active = Some(mon.id) == active_id;
                                let is_sel = Some(mon.id) == hub.box_selected_id;
                                let ready = !all_ready_evolutions(
                                    mon,
                                    pokedex,
                                    &snapshot.inventory,
                                )
                                .is_empty();
                                let sp_name = pokedex
                                    .get(mon.species_id)
                                    .map(|s| s.name.as_str())
                                    .unwrap_or("Pokemon");
                                let fill = if is_sel {
                                    Color32::from_rgb(46, 56, 86)
                                } else {
                                    Color32::from_rgb(24, 30, 46)
                                };
                                let stroke = Stroke::new(
                                    if is_sel || is_active { 2.0_f32 } else { 1.0_f32 },
                                    if is_active {
                                        Color32::from_rgb(255, 214, 74)
                                    } else if is_sel {
                                        Color32::from_rgb(72, 224, 242)
                                    } else {
                                        Color32::from_rgb(46, 56, 78)
                                    },
                                );
                                let tex = textures.get_static(
                                    ctx,
                                    sprites,
                                    mon.species_id,
                                    mon.is_shiny,
                                );
                                let title = format!(
                                    "{}{}",
                                    mon.display_name(sp_name),
                                    if mon.is_shiny { " ★" } else { "" }
                                );
                                let badge = if ready {
                                    format!("Lv.{} ★ EVOLVE", mon.level)
                                } else if is_active && mon.everstone {
                                    format!("Lv.{} ACTIVE • Ever", mon.level)
                                } else if is_active {
                                    format!("Lv.{} ACTIVE", mon.level)
                                } else if mon.everstone {
                                    format!("Lv.{} Everstone", mon.level)
                                } else {
                                    format!("Lv.{}", mon.level)
                                };
                                if draw_virtual_species_card(
                                    ui,
                                    cell_w,
                                    row_h,
                                    fill,
                                    stroke,
                                    &tex,
                                    &title,
                                    11.0,
                                    true,
                                    Color32::from_rgb(240, 245, 255),
                                    &badge,
                                    10.0,
                                    if ready {
                                        Color32::from_rgb(255, 214, 74)
                                    } else if is_active {
                                        Color32::from_rgb(186, 224, 255)
                                    } else {
                                        Color32::from_rgb(144, 158, 186)
                                    },
                                )
                                .clicked()
                                {
                                    hub.box_selected_id = Some(mon.id);
                                }
                            }
                        },
                    );
                }
            },
        );

        // Right: Selected Pokemon Detail & Actions (scrollable)
        egui::ScrollArea::vertical()
            .id_salt("box_detail_scroll")
            .show(&mut cols[1], |ui| {
                if let Some(sel_id) = hub.box_selected_id
                    && let Some(mon) = snapshot.box_pokemon.iter().find(|p| p.id == sel_id)
                {
                    if hub.box_nickname_loaded_for != Some(mon.id) {
                        hub.box_nickname_loaded_for = Some(mon.id);
                        hub.box_nickname_buf = mon.nickname.clone().unwrap_or_default();
                    }
                    let sp = pokedex.get(mon.species_id);
                    let sp_name = sp.map(|s| s.name.as_str()).unwrap_or("Pokemon");
                    let is_active = Some(mon.id) == active_id;
                    let (into, span) = exp_progress_in_level(mon);
                    let ready_evos = all_ready_evolutions(mon, pokedex, &snapshot.inventory);
                    let pane_w = (ui.available_width() - 38.0).max(240.0);

                    egui::Frame::NONE
                        .fill(Color32::from_rgb(22, 28, 44))
                        .stroke(Stroke::new(1.2_f32, Color32::from_rgb(56, 68, 96)))
                        .corner_radius(CornerRadius::same(14))
                        .inner_margin(egui::Margin::same(16))
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(pane_w);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{}{}   Lv.{}",
                                            mon.display_name(sp_name),
                                            if mon.is_shiny { " ★ SHINY" } else { "" },
                                            mon.level
                                        ))
                                        .size(20.0)
                                        .strong()
                                        .color(Color32::from_rgb(255, 214, 74)),
                                    );
                                    let sub_color = Color32::from_rgb(144, 158, 186);
                                    let (ball_icon_key, subtitle, ball_tooltip) =
                                        caught_via_display(&mon.caught_via, mon.species_id, sp_name);
                                    if let Some(ball_key) = ball_icon_key {
                                        let ball_tex = textures.get_ball(ctx, sprites, ball_key);
                                        let ball_sz = fit_sprite_size(&ball_tex, 16.0, 16.0);
                                        let text_w = ui.ctx().fonts_mut(|f| {
                                            f.layout_no_wrap(
                                                subtitle.clone(),
                                                egui::FontId::proportional(11.5),
                                                sub_color,
                                            )
                                            .size()
                                            .x
                                        });
                                        let gap = 5.0;
                                        let total_w = ball_sz.x + gap + text_w;
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 0.0;
                                            let pad = ((ui.available_width() - total_w) * 0.5)
                                                .max(0.0);
                                            ui.add_space(pad);
                                            let img_resp = ui.add(
                                                egui::Image::new(egui::load::SizedTexture::new(
                                                    ball_tex.id(),
                                                    ball_sz,
                                                ))
                                                .sense(egui::Sense::hover()),
                                            );
                                            if let Some(tip) = ball_tooltip {
                                                img_resp.on_hover_text(tip);
                                            }
                                            ui.add_space(gap);
                                            ui.label(
                                                RichText::new(&subtitle)
                                                    .size(11.5)
                                                    .color(sub_color),
                                            );
                                        });
                                    } else {
                                        ui.label(
                                            RichText::new(&subtitle).size(11.5).color(sub_color),
                                        );
                                    }
                                    ui.add_space(6.0);
                                    if let Some(species) = sp {
                                        draw_centered_type_badges(
                                            ctx,
                                            ui,
                                            textures,
                                            &species.types,
                                            20.0,
                                            8.0,
                                        );
                                    }
                                    ui.add_space(10.0);
                                    let tex = textures.get_animated_or_static(
                                        ctx,
                                        paths,
                                        sprites,
                                        mon.species_id,
                                        mon.is_shiny,
                                        elapsed_ms,
                                    );
                                    let sz = fit_sprite_size(&tex, 118.0, 118.0);
                                    ui.image(egui::load::SizedTexture::new(tex.id(), sz));
                                    ui.add_space(8.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "EXP: {into}/{span}  •  Friendship: {}/255  •  Everstone: {}",
                                                mon.friendship,
                                                if mon.everstone { "HELD" } else { "Off" }
                                            ))
                                            .size(12.0)
                                            .color(Color32::from_rgb(192, 206, 232)),
                                        )
                                        .wrap(),
                                    );
                                });

                                ui.add_space(12.0);
                                ui.separator();
                                ui.add_space(10.0);

                                ui.horizontal_wrapped(|ui| {
                                    let set_btn = egui::Button::new(if is_active {
                                        "Active Partner"
                                    } else {
                                        "Set Active Partner"
                                    });
                                    if ui.add_enabled(!is_active, set_btn).clicked() {
                                        actions.push(GuiAction::SwitchPartner(mon.id));
                                    }
                                    let ev_lbl = if mon.everstone {
                                        "Remove Everstone"
                                    } else {
                                        "Hold Everstone"
                                    };
                                    if ui.button(ev_lbl).clicked() {
                                        actions.push(GuiAction::ToggleEverstone(mon.id));
                                    }
                                });

                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    ui.label("Nickname:");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut hub.box_nickname_buf)
                                            .hint_text(sp_name)
                                            .desired_width(145.0),
                                    );
                                    if ui.button("Save").clicked() {
                                        let trimmed = hub.box_nickname_buf.trim().to_string();
                                        actions.push(GuiAction::SetNickname(
                                            mon.id,
                                            if trimmed.is_empty() {
                                                None
                                            } else {
                                                Some(trimmed)
                                            },
                                        ));
                                    }
                                });

                                if !ready_evos.is_empty() {
                                    ui.add_space(12.0);
                                    ui.label(
                                        RichText::new("Ready to Evolve!")
                                            .size(13.0)
                                            .strong()
                                            .color(Color32::from_rgb(255, 214, 74)),
                                    );
                                    ui.add_space(4.0);
                                    for evo in ready_evos {
                                        let to_name = pokedex
                                            .get(evo.to_species_id)
                                            .map(|s| s.name.as_str())
                                            .unwrap_or("?");
                                        let lbl = match &evo.consumed_item {
                                            Some(k) => {
                                                format!(
                                                    "Evolve -> {to_name} ({})",
                                                    pretty_item_key(k)
                                                )
                                            }
                                            None => format!("Evolve -> {to_name} (Level Up)"),
                                        };
                                        if draw_evolve_button(ui, &lbl, 30.0) {
                                            actions.push(GuiAction::StartEvolution(evo));
                                        }
                                    }
                                }
                            });
                        });
                }
            });
    });
}

#[allow(clippy::too_many_arguments)]
fn render_pokedex_tab(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    hub: &mut HubState,
    snapshot: &TrainerSnapshot,
    pokedex: &Pokedex,
    sprites: &SpriteBank,
    config: &AppConfig,
    paths: &AppPaths,
    textures: &mut TextureBank,
    elapsed_ms: u64,
) {
    hub.sanitize_gen_filters(&config.gameplay.enabled_generations);
    let (caught_count, seen_count, shiny_count) = hub.dex_counts(snapshot);

    ui.horizontal_wrapped(|ui| {
        ui.label("Search:");
        ui.add(
            egui::TextEdit::singleline(&mut hub.dex_query)
                .hint_text("name, #id, or type")
                .desired_width(190.0),
        );
        if ui
            .selectable_label(hub.dex_gen_filter.is_none(), "All")
            .clicked()
        {
            hub.dex_gen_filter = None;
        }
        for &g in &config.gameplay.enabled_generations {
            if ui
                .selectable_label(hub.dex_gen_filter == Some(g), format!("Gen {g}"))
                .clicked()
            {
                hub.dex_gen_filter = Some(g);
            }
        }
        if let Some(g) = hub.dex_gen_filter
            && let Some((caught, total)) = snapshot.generation_progress(g)
        {
            ui.label(format!("Gen {g} {caught}/{total}"));
        }
        ui.add_space(8.0);
        ui.label(
            RichText::new(format!(
                "Lifetime caught {caught_count}/{}  •  Seen {seen_count}  •  ★ Shiny {shiny_count}",
                pokedex.lifetime_count(),
            ))
            .size(12.0)
            .color(Color32::from_rgb(200, 214, 236)),
        );
    });
    ui.add_space(8.0);

    let _ = hub.dex_filtered_ids(pokedex, &config.gameplay.enabled_generations);
    if !hub.dex_filtered_cache.3.contains(&hub.dex_selected_id)
        && let Some(&first) = hub.dex_filtered_cache.3.first()
    {
        hub.dex_selected_id = first;
    }

    ui.columns(2, |cols| {
        let cached_ids = &hub.dex_filtered_cache.3;
        let selected_id = &mut hub.dex_selected_id;

        let gap = 8.0;
        let (cols_n, cell_w) = responsive_grid_metrics(cols[0].available_width(), 92.0, gap, 2, 5);
        let num_rows = cached_ids.len().div_ceil(cols_n);
        let row_h = 104.0;
        let row_w = cols_n as f32 * cell_w + (cols_n.saturating_sub(1) as f32) * gap;

        show_virtual_species_rows(
            &mut cols[0],
            "dex_grid_scroll",
            row_h,
            gap,
            num_rows,
            |ui, row_range| {
                for row_idx in row_range {
                    let start = row_idx * cols_n;
                    let end = (start + cols_n).min(cached_ids.len());
                    ui.allocate_ui_with_layout(
                        Vec2::new(row_w, row_h),
                        egui::Layout::left_to_right(egui::Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for &sp_id in &cached_ids[start..end] {
                                let Some(sp) = pokedex.get(sp_id) else {
                                    continue;
                                };
                                let entry = snapshot.pokedex.get(&sp.id);
                                let seen = entry.is_some_and(|e| e.seen);
                                let caught = entry.is_some_and(|e| e.caught);
                                let shiny = entry.is_some_and(|e| e.shiny_caught);
                                let sel = sp.id == *selected_id;

                                let fill = if sel {
                                    Color32::from_rgb(46, 56, 84)
                                } else {
                                    Color32::from_rgb(24, 30, 46)
                                };
                                let stroke = Stroke::new(
                                    if sel { 2.0_f32 } else { 1.0_f32 },
                                    if sel {
                                        Color32::from_rgb(255, 214, 74)
                                    } else if caught {
                                        Color32::from_rgb(68, 168, 118)
                                    } else {
                                        Color32::from_rgb(42, 50, 72)
                                    },
                                );
                                let tex = if seen {
                                    textures.get_static(ctx, sprites, sp.id, shiny)
                                } else {
                                    textures.get_silhouette(ctx, sprites, sp.id, [34, 42, 62, 235])
                                };
                                let label = if seen {
                                    format!("{}{}", sp.name, if shiny { " ★" } else { "" })
                                } else {
                                    "???".to_string()
                                };
                                let id_text = format!("#{:04}", sp.id);
                                if draw_virtual_species_card(
                                    ui,
                                    cell_w,
                                    row_h,
                                    fill,
                                    stroke,
                                    &tex,
                                    &label,
                                    10.5,
                                    false,
                                    if caught {
                                        Color32::from_rgb(240, 246, 255)
                                    } else {
                                        Color32::from_rgb(138, 150, 176)
                                    },
                                    &id_text,
                                    9.5,
                                    Color32::from_rgb(112, 126, 152),
                                )
                                .clicked()
                                {
                                    *selected_id = sp.id;
                                }
                            }
                        },
                    );
                }
            },
        );

        // Right: Selected Pokedex Entry (scrollable)
        egui::ScrollArea::vertical()
            .id_salt("dex_detail_scroll")
            .show(&mut cols[1], |ui| {
                if let Some(sp) = pokedex.get(hub.dex_selected_id) {
                    let entry = snapshot.pokedex.get(&sp.id);
                    let seen = entry.is_some_and(|e| e.seen);
                    let caught = entry.is_some_and(|e| e.caught);
                    let shiny = entry.is_some_and(|e| e.shiny_caught);
                    let pane_w = (ui.available_width() - 38.0).max(240.0);

                    egui::Frame::NONE
                        .fill(Color32::from_rgb(22, 28, 44))
                        .stroke(Stroke::new(1.2_f32, Color32::from_rgb(56, 68, 96)))
                        .corner_radius(CornerRadius::same(14))
                        .inner_margin(egui::Margin::same(16))
                        .show(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                ui.set_width(pane_w);
                                ui.label(
                                    RichText::new(format!(
                                        "#{:04} {}",
                                        sp.id,
                                        if seen { &sp.name } else { "???" }
                                    ))
                                    .size(21.0)
                                    .strong()
                                    .color(Color32::from_rgb(255, 214, 74)),
                                );
                                let (status, st_col) = if shiny {
                                    ("★ CAUGHT (SHINY)", Color32::from_rgb(255, 214, 74))
                                } else if caught {
                                    ("CAUGHT", Color32::from_rgb(104, 224, 146))
                                } else if seen {
                                    ("SEEN", Color32::from_rgb(92, 220, 240))
                                } else {
                                    ("UNSEEN", Color32::from_rgb(142, 154, 178))
                                };
                                ui.label(
                                    RichText::new(format!("Gen {}  •  {status}", sp.generation))
                                        .size(12.0)
                                        .color(st_col),
                                );
                                ui.add_space(10.0);

                                let tex = if seen {
                                    textures.get_animated_or_static(
                                        ctx,
                                        paths,
                                        sprites,
                                        sp.id,
                                        shiny,
                                        elapsed_ms,
                                    )
                                } else {
                                    textures.get_silhouette(ctx, sprites, sp.id, [36, 44, 66, 240])
                                };
                                let sz = fit_sprite_size(&tex, 124.0, 124.0);
                                ui.image(egui::load::SizedTexture::new(tex.id(), sz));
                                ui.add_space(10.0);

                                if seen {
                                    draw_centered_type_badges(
                                        ctx,
                                        ui,
                                        textures,
                                        &sp.types,
                                        20.0,
                                        8.0,
                                    );
                                    ui.add_space(10.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&sp.flavor)
                                                .size(12.5)
                                                .color(Color32::from_rgb(212, 222, 242)),
                                        )
                                        .wrap(),
                                    );
                                    ui.add_space(10.0);
                                    if !sp.evolutions.is_empty() {
                                        let parts: Vec<String> = sp
                                            .evolutions
                                            .iter()
                                            .map(|r| {
                                                let tgt = pokedex
                                                    .get(r.to)
                                                    .map(|t| t.name.as_str())
                                                    .unwrap_or("?");
                                                r.describe(tgt)
                                            })
                                            .collect();
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format!(
                                                    "Evolution: {}",
                                                    parts.join("  /  ")
                                                ))
                                                .size(12.0)
                                                .color(Color32::from_rgb(76, 222, 242)),
                                            )
                                            .wrap(),
                                        );
                                    }
                                } else {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new("Keep working with your connected AI apps to discover this Pokemon in wild encounters!")
                                                .size(12.5)
                                                .color(Color32::from_rgb(144, 158, 186)),
                                        )
                                        .wrap(),
                                    );
                                }
                            });
                        });
                }
            });
    });
}

fn render_mart_tab(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    hub: &mut HubState,
    snapshot: &TrainerSnapshot,
    sprites: &SpriteBank,
    textures: &mut TextureBank,
    actions: &mut Vec<GuiAction>,
) {
    let coins = snapshot.profile.pokecoins;
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(format!("PokéMart Balance: {} PokeCoins", format_coins(coins)))
                .size(16.0)
                .strong()
                .color(Color32::from_rgb(255, 214, 74)),
        );
        ui.label(
            RichText::new(
                "  (Earn coins automatically from AI conversations, tool steps, and Git commits)",
            )
            .size(12.0)
            .color(Color32::from_rgb(144, 158, 186)),
        );
    });
    ui.add_space(6.0);

    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new("Category:")
                .size(12.0)
                .color(Color32::from_rgb(156, 170, 196)),
        );
        if ui
            .selectable_label(
                hub.mart_category_filter.is_none(),
                format!("All ({})", SHOP_CATALOG.len()),
            )
            .clicked()
        {
            hub.mart_category_filter = None;
        }
        for cat in ItemCategory::ALL {
            let count = SHOP_CATALOG.iter().filter(|i| i.category == cat).count();
            if ui
                .selectable_label(
                    hub.mart_category_filter == Some(cat),
                    format!("{} ({count})", cat.label()),
                )
                .clicked()
            {
                hub.mart_category_filter = Some(cat);
            }
        }
    });
    ui.add_space(8.0);

    let visible_items = filtered_shop_items(hub.mart_category_filter);

    egui::ScrollArea::vertical()
        .id_salt("mart_scroll")
        .show(ui, |ui| {
            let gap = 12.0;
            let avail_w = (ui.available_width() - 14.0).max(280.0);
            let cols_n = if avail_w >= 640.0 { 2 } else { 1 };
            let card_outer_w =
                ((avail_w - gap * (cols_n as f32 - 1.0)) / cols_n as f32).floor();
            let card_inner_w = (card_outer_w - 26.0).max(220.0);

            egui::Grid::new((
                "mart_grid",
                hub.mart_category_filter.map(|c| c as u8).unwrap_or(255),
            ))
            .spacing([gap, 10.0])
            .show(ui, |ui| {
                for (idx, item) in visible_items.iter().enumerate() {
                        let owned = snapshot.item_qty(item.key);
                        egui::Frame::NONE
                            .fill(Color32::from_rgb(24, 30, 46))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(50, 62, 88)))
                            .corner_radius(CornerRadius::same(12))
                            .inner_margin(egui::Margin::same(12))
                            .show(ui, |ui| {
                                ui.vertical(|ui| {
                                    ui.set_width(card_inner_w);
                                    ui.set_max_width(card_inner_w);
                                    ui.set_min_height(94.0);
                                    ui.horizontal(|ui| {
                                        if let Some(itex) =
                                            textures.get_item(ctx, sprites, item.key)
                                        {
                                            let sz = fit_sprite_size(&itex, 26.0, 26.0);
                                            ui.image(egui::load::SizedTexture::new(itex.id(), sz));
                                        }
                                        ui.label(
                                            RichText::new(item.name)
                                                .size(14.0)
                                                .strong()
                                                .color(Color32::from_rgb(242, 246, 255)),
                                        );
                                        ui.label(
                                            RichText::new(format_price(item.price))
                                                .size(13.0)
                                                .strong()
                                                .color(Color32::from_rgb(255, 214, 74)),
                                        );
                                        ui.label(
                                            RichText::new(format!("• Owned: {owned}"))
                                                .size(11.5)
                                                .color(Color32::from_rgb(92, 220, 240)),
                                        );
                                    });
                                    ui.add_space(4.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(item.description)
                                                .size(11.5)
                                                .color(Color32::from_rgb(156, 170, 196)),
                                        )
                                        .wrap(),
                                    );
                                    ui.add_space(6.0);
                                    ui.horizontal(|ui| {
                                        if ui
                                            .add_enabled(
                                                coins >= item.price,
                                                egui::Button::new("Buy x1"),
                                            )
                                            .clicked()
                                        {
                                            actions.push(GuiAction::BuyItem {
                                                key: item.key.to_string(),
                                                qty: 1,
                                            });
                                        }
                                        if ui
                                            .add_enabled(
                                                coins >= item.price * 5,
                                                egui::Button::new("Buy x5"),
                                            )
                                            .clicked()
                                        {
                                            actions.push(GuiAction::BuyItem {
                                                key: item.key.to_string(),
                                                qty: 5,
                                            });
                                        }
                                        if item.category == ItemCategory::PokeBall
                                            && ui
                                                .add_enabled(
                                                    coins >= item.price * 10,
                                                    egui::Button::new("Buy x10"),
                                                )
                                                .clicked()
                                        {
                                            actions.push(GuiAction::BuyItem {
                                                key: item.key.to_string(),
                                                qty: 10,
                                            });
                                        }
                                    });
                                });
                            });
                        if (idx + 1) % cols_n == 0 {
                            ui.end_row();
                        }
                    }
                });
        });
}

#[allow(clippy::too_many_arguments)]
fn render_connections_tab(
    ui: &mut egui::Ui,
    hub: &mut HubState,
    config: &AppConfig,
    active_app: Option<&str>,
    active_task: Option<&ActiveTaskDisplay>,
    pinned_task: Option<&PinnedTask>,
    statuses: &[ConnectorStatus],
    actions: &mut Vec<GuiAction>,
) {
    let banner_w = (ui.available_width() - 24.0).max(260.0);
    egui::Frame::NONE
        .fill(Color32::from_rgb(24, 34, 52))
        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(56, 148, 178)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.set_width(banner_w);
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("100% Local & Privacy-First:")
                            .strong()
                            .color(Color32::from_rgb(86, 224, 242)),
                    );
                    ui.label(
                        RichText::new("No API keys, no keystroke logging, no Screen Recording or Accessibility prompts. Your Pokemon earns EXP automatically while you chat or code in any enabled app below.")
                            .size(12.0)
                            .color(Color32::from_rgb(206, 218, 238)),
                    );
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .button(
                            RichText::new("Refresh Status")
                                .size(11.5)
                                .color(Color32::from_rgb(222, 234, 250)),
                        )
                        .clicked()
                    {
                        actions.push(GuiAction::RefreshConnectors);
                    }
                    ui.label(
                        RichText::new("Status is cached in the background and refreshed automatically on changes.")
                            .size(11.0)
                            .color(Color32::from_rgb(142, 156, 180)),
                    );
                });
            });
        });
    ui.add_space(10.0);

    egui::ScrollArea::vertical()
        .id_salt("connections_scroll")
        .show(ui, |ui| {
            let gap = 12.0;
            let avail_w = (ui.available_width() - 14.0).max(280.0);
            let cols_n = if avail_w >= 640.0 { 2 } else { 1 };
            let card_outer_w =
                ((avail_w - gap * (cols_n as f32 - 1.0)) / cols_n as f32).floor();
            let card_inner_w = (card_outer_w - 26.0).max(220.0);

            egui::Grid::new("connections_grid")
                .spacing([gap, 10.0])
                .show(ui, |ui| {
                    for (idx, st) in statuses.iter().enumerate() {
                        let is_live_fg = active_app == Some(st.id);
                        egui::Frame::NONE
                            .fill(Color32::from_rgb(24, 30, 46))
                            .stroke(Stroke::new(
                                if is_live_fg { 1.8_f32 } else { 1.0_f32 },
                                if is_live_fg {
                                    Color32::from_rgb(86, 224, 242)
                                } else if st.enabled {
                                    Color32::from_rgb(64, 92, 128)
                                } else {
                                    Color32::from_rgb(44, 52, 72)
                                },
                            ))
                            .corner_radius(CornerRadius::same(12))
                            .inner_margin(egui::Margin::same(12))
                            .show(ui, |ui| {
                                // Explicit vertical container inside Grid cell so rows stack cleanly!
                                ui.vertical(|ui| {
                                    ui.set_width(card_inner_w);
                                    ui.set_max_width(card_inner_w);
                                    ui.set_min_height(90.0);
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(st.name)
                                                .size(14.5)
                                                .strong()
                                                .color(Color32::from_rgb(244, 248, 255)),
                                        );
                                        let (det_txt, det_col, dot_filled) = if is_live_fg {
                                            ("Active Now", Color32::from_rgb(86, 224, 242), true)
                                        } else if st.detected {
                                            ("Detected", Color32::from_rgb(104, 224, 146), true)
                                        } else {
                                            ("Not detected", Color32::from_rgb(142, 154, 178), false)
                                        };
                                        draw_status_dot(ui, det_col, dot_filled);
                                        ui.label(RichText::new(det_txt).size(11.5).color(det_col));

                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                let mut checked = st.enabled;
                                                if ui.checkbox(&mut checked, "Enabled").changed() {
                                                    actions.push(GuiAction::ToggleConnector {
                                                        id: st.id.to_string(),
                                                        enabled: checked,
                                                    });
                                                }
                                            },
                                        );
                                    });
                                    ui.add_space(4.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "{} — {}",
                                                st.subtitle, st.signal_desc
                                            ))
                                            .size(11.5)
                                            .color(Color32::from_rgb(158, 172, 198)),
                                        )
                                        .wrap(),
                                    );

                                    if let Some(hook_prov) = st.hook_provider {
                                        ui.add_space(6.0);
                                        ui.horizontal_wrapped(|ui| {
                                            if st.hook_installed && st.skill_installed {
                                                draw_status_dot(
                                                    ui,
                                                    Color32::from_rgb(104, 224, 146),
                                                    true,
                                                );
                                                ui.label(
                                                    RichText::new("Integration: Hook + /pokecompanion")
                                                        .size(11.5)
                                                        .color(Color32::from_rgb(104, 224, 146)),
                                                );
                                                if ui
                                                    .small_button("Uninstall Integration")
                                                    .clicked()
                                                {
                                                    actions.push(GuiAction::UninstallHook(
                                                        hook_prov.to_string(),
                                                    ));
                                                }
                                            } else if st.hook_installed || st.skill_installed {
                                                draw_status_dot(
                                                    ui,
                                                    Color32::from_rgb(255, 206, 86),
                                                    true,
                                                );
                                                ui.label(
                                                    RichText::new(if st.hook_installed {
                                                        "Integration: Hook only"
                                                    } else {
                                                        "Integration: /pokecompanion only"
                                                    })
                                                    .size(11.5)
                                                    .color(Color32::from_rgb(255, 206, 86)),
                                                );
                                                if ui.small_button("Install Full").clicked() {
                                                    actions.push(GuiAction::InstallHook(
                                                        hook_prov.to_string(),
                                                    ));
                                                }
                                                if ui.small_button("Uninstall").clicked() {
                                                    actions.push(GuiAction::UninstallHook(
                                                        hook_prov.to_string(),
                                                    ));
                                                }
                                            } else {
                                                ui.label(
                                                    RichText::new(
                                                        "Integration: Optional (Auto-launch + /pokecompanion)",
                                                    )
                                                    .size(11.5)
                                                    .color(Color32::from_rgb(144, 158, 186)),
                                                );
                                                if ui
                                                    .small_button("1-Click Install Integration")
                                                    .clicked()
                                                {
                                                    actions.push(GuiAction::InstallHook(
                                                        hook_prov.to_string(),
                                                    ));
                                                }
                                            }
                                        });
                                    } else {
                                        ui.add_space(6.0);
                                        ui.label(
                                            RichText::new("Automatic local watcher (no hook needed)")
                                                .size(11.0)
                                                .color(Color32::from_rgb(122, 136, 162)),
                                        );
                                    }
                                });
                            });
                        if (idx + 1) % cols_n == 0 {
                            ui.end_row();
                        }
                    }
                });

            ui.add_space(12.0);
            let full_card_w = (avail_w - 26.0).max(260.0);
            egui::Frame::NONE
                .fill(Color32::from_rgb(24, 30, 46))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(50, 62, 88)))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(full_card_w);
                        let mut auto_launch = config.connections.auto_launch_on_ai_session;
                        if ui
                            .checkbox(
                                &mut auto_launch,
                                "Auto-launch Floating Pet when a hooked AI session starts (fallback if closed)",
                            )
                            .changed()
                        {
                            actions.push(GuiAction::ToggleAutoLaunchOnAiSession(auto_launch));
                        }
                        ui.add_space(4.0);
                        let mut fb = config.connections.desktop_presence_fallback;
                        if ui
                            .checkbox(
                                &mut fb,
                                "Award EXP for idle foreground presence in Claude Desktop & ChatGPT Desktop (optional fallback)",
                            )
                            .changed()
                        {
                            actions.push(GuiAction::TogglePresenceFallback(fb));
                        }
                        let live_str = active_app
                            .map(|a| {
                                format!("Currently active AI desktop app: {}", app_display_name(a))
                            })
                            .unwrap_or_else(|| "Currently active AI desktop app: None".to_string());
                        ui.label(
                            RichText::new(live_str)
                                .size(11.5)
                                .color(Color32::from_rgb(148, 162, 190)),
                        );
                    });
                });

            ui.add_space(12.0);
            egui::Frame::NONE
                .fill(Color32::from_rgb(24, 30, 46))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(50, 62, 88)))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(full_card_w);
                        ui.label(
                            RichText::new("Current Task & Ticket Pin (Optional)")
                                .size(13.5)
                                .strong()
                                .color(Color32::from_rgb(255, 214, 74)),
                        );
                        ui.add_space(3.0);
                        ui.label(
                            RichText::new("Auto-detected from AI transcripts & Git branches. Pin a ticket/task here (or via `poke task PROJ-123 ...`) to override or tag apps without readable logs.")
                                .size(11.0)
                                .color(Color32::from_rgb(148, 162, 190)),
                        );
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut hub.pinned_task_buf)
                                    .hint_text("e.g. PROJ-123 fix OAuth refresh")
                                    .desired_width(280.0),
                            );
                            if ui.button("Pin Task").clicked() {
                                let clean = hub.pinned_task_buf.trim().to_string();
                                if !clean.is_empty() {
                                    actions.push(GuiAction::SetPinnedTask(clean));
                                }
                            }
                            if pinned_task.is_some() && ui.button("Clear Pin").clicked() {
                                hub.pinned_task_buf.clear();
                                actions.push(GuiAction::ClearPinnedTask);
                            }
                        });
                        if let Some(task) = active_task {
                            ui.add_space(4.0);
                            let src = if task.is_pinned {
                                "Pinned"
                            } else {
                                task.phase.short_label()
                            };
                            ui.label(
                                RichText::new(format!("Active task ({src}): {}", task.label))
                                    .size(11.5)
                                    .color(Color32::from_rgb(86, 224, 242)),
                            );
                        }
                    });
                });
        });
}

#[allow(clippy::too_many_arguments)]
fn render_settings_tab(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    hub: &mut HubState,
    config: &AppConfig,
    startup_enabled: bool,
    actions: &mut Vec<GuiAction>,
) {
    egui::ScrollArea::vertical()
        .id_salt("settings_scroll")
        .show(ui, |ui| {
            let full_w = (ui.available_width() - 42.0).max(280.0);

            // 1. Companion & Trainer Settings
            egui::Frame::NONE
                .fill(Color32::from_rgb(24, 30, 46))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(50, 62, 88)))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(full_w);
                        ui.label(
                            RichText::new("Companion & Gameplay Settings")
                                .size(15.0)
                                .strong()
                                .color(Color32::from_rgb(255, 214, 74)),
                        );
                        ui.add_space(8.0);

                        ui.horizontal_wrapped(|ui| {
                            ui.label("Trainer Name:");
                            ui.add(
                                egui::TextEdit::singleline(&mut hub.trainer_name_buf)
                                    .desired_width(180.0),
                            );
                            if ui.button("Save Name").clicked() {
                                let clean = hub.trainer_name_buf.trim().to_string();
                                if !clean.is_empty() {
                                    actions.push(GuiAction::SetTrainerName(clean));
                                }
                            }
                        });

                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Floating Pet Size:");
                            let cur_size =
                                crate::gui::textures::PetSizePreset::from_key(&config.hud.pet_size)
                                    .key();
                            for (k, lbl) in [
                                ("small", "Small"),
                                ("medium", "Medium"),
                                ("large", "Large"),
                                ("xlarge", "Extra Large"),
                            ] {
                                if ui.selectable_label(cur_size == k, lbl).clicked() {
                                    actions.push(GuiAction::SetPetSize(k.to_string()));
                                }
                            }
                        });

                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Animated Sprite Style:");
                            for (style, lbl) in [
                                (SpriteStyle::ThreeD, "3D Animated"),
                                (SpriteStyle::TwoD, "2D Pixel"),
                            ] {
                                if ui
                                    .selectable_label(config.hud.sprite_style == style, lbl)
                                    .clicked()
                                {
                                    actions.push(GuiAction::SetSpriteStyle(style));
                                }
                            }
                            ui.add_space(10.0);
                            if ui
                                .small_button("Clear GIF Cache")
                                .on_hover_text(
                                    "Delete cached 3D & 2D animated GIFs so they re-download fresh",
                                )
                                .clicked()
                            {
                                actions.push(GuiAction::ClearGifCache);
                            }
                        });

                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("EXP Pacing:");
                            for (p, lbl) in [
                                (PacingPreset::Fast, "Fast (3.0x)"),
                                (PacingPreset::Normal, "Normal (1.0x)"),
                                (PacingPreset::Slow, "Slow (0.45x)"),
                            ] {
                                if ui
                                    .selectable_label(config.gameplay.pacing == p, lbl)
                                    .clicked()
                                {
                                    actions.push(GuiAction::SetPacing(p));
                                }
                            }
                        });

                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            let mut sfx = config.audio.enabled;
                            if ui.checkbox(&mut sfx, "8-bit Audio Chimes").changed() {
                                actions.push(GuiAction::ToggleAudio);
                            }
                            let mut vol_pct = hub.volume_preview.unwrap_or_else(||
                                (config.audio.volume.clamp(0.0, 1.0) * 100.0).round() as u32);
                            let slider_resp = ui.add(
                                egui::Slider::new(&mut vol_pct, 0..=100)
                                    .text("Volume")
                                    .suffix("%"),
                            );
                            let persist = slider_resp.drag_stopped()
                                || (slider_resp.changed() && !slider_resp.dragged());
                            if persist {
                                hub.volume_preview = None;
                                actions.push(GuiAction::SetAudioVolume(vol_pct as f32 / 100.0));
                            } else if slider_resp.dragged() {
                                hub.volume_preview = Some(vol_pct);
                                ui.label("Preview");
                            }
                            if ui.small_button("Test Chime").clicked() {
                                actions.push(GuiAction::TestChime);
                            }
                        });

                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            let mut speech = config.hud.pet_speech;
                            if ui
                                .checkbox(&mut speech, "Pet Speech Bubbles")
                                .changed()
                            {
                                actions.push(GuiAction::TogglePetSpeech);
                            }
                            ui.add_space(16.0);
                            let mut task_speech = config.hud.task_aware_speech;
                            if ui
                                .checkbox(&mut task_speech, "Task-Aware Speech (Tickets & Steps)")
                                .changed()
                            {
                                actions.push(GuiAction::ToggleTaskAwareSpeech);
                            }
                            ui.add_space(16.0);
                            let mut roam = config.hud.gentle_roam;
                            if ui
                                .checkbox(&mut roam, "Gentle Desktop Roaming (when idle)")
                                .changed()
                            {
                                actions.push(GuiAction::ToggleGentleRoam);
                            }
                        });

                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            let mut launch_at_login = startup_enabled;
                            if ui
                                .checkbox(
                                    &mut launch_at_login,
                                    "Launch at Computer Startup (starts floating pet quietly at login)",
                                )
                                .changed()
                            {
                                actions.push(GuiAction::ToggleLaunchAtStartup(launch_at_login));
                            }
                        });

                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Custom Ticket Regex (optional):");
                            ui.add(
                                egui::TextEdit::singleline(&mut hub.custom_ticket_buf)
                                    .hint_text("e.g. OPS-[0-9]{3,6}")
                                    .desired_width(180.0),
                            );
                            if ui.button("Save Pattern").clicked() {
                                let clean = hub.custom_ticket_buf.trim().to_string();
                                let val = (!clean.is_empty()).then_some(clean);
                                actions.push(GuiAction::SetCustomTicketPattern(val));
                            }
                            if config.hud.custom_ticket_pattern.is_some()
                                && ui.small_button("Clear").clicked()
                            {
                                hub.custom_ticket_buf.clear();
                                actions.push(GuiAction::SetCustomTicketPattern(None));
                            }
                        });
                    });
                });

            ui.add_space(12.0);

            // 2. Pokemon Generations (All 9 Generations Bundled Offline)
            egui::Frame::NONE
                .fill(Color32::from_rgb(24, 30, 46))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(50, 62, 88)))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(full_w);
                        let all_enabled = config.gameplay.enabled_generations.len()
                            >= ALL_GENERATIONS.len();
                        let only_one_left = config.gameplay.enabled_generations.len() <= 1;
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(
                                    "Pokemon Generations (All 9 Generations Bundled Offline)",
                                )
                                .size(14.5)
                                .strong()
                                .color(Color32::from_rgb(86, 224, 242)),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add_enabled(
                                            !all_enabled,
                                            egui::Button::new("Enable All 9 Gens").small(),
                                        )
                                        .clicked()
                                    {
                                        actions.push(GuiAction::EnableAllPacks);
                                    }
                                },
                            );
                        });
                        ui.add_space(6.0);

                        for g in GENERATIONS {
                            let enabled = config.gameplay.enabled_generations.contains(&g.gen_num);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Gen {} — {} (#{:04}-#{:04})",
                                        g.gen_num, g.region, g.start_id, g.end_id
                                    ))
                                    .size(12.5)
                                    .color(Color32::from_rgb(226, 234, 248)),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if enabled {
                                            let btn = ui.add_enabled(
                                                !only_one_left,
                                                egui::Button::new("Disable").small(),
                                            );
                                            if only_one_left {
                                                btn.on_disabled_hover_text(
                                                    "At least 1 generation must remain enabled.",
                                                );
                                            } else if btn.clicked() {
                                                actions.push(GuiAction::DisablePack(g.gen_num));
                                            }
                                            ui.label(
                                                RichText::new("Enabled")
                                                    .size(11.5)
                                                    .color(Color32::from_rgb(104, 224, 146)),
                                            );
                                            draw_status_dot(
                                                ui,
                                                Color32::from_rgb(104, 224, 146),
                                                true,
                                            );
                                        } else {
                                            if ui.add(egui::Button::new("Enable").small()).clicked()
                                            {
                                                actions.push(GuiAction::EnablePack(g.gen_num));
                                            }
                                            ui.label(
                                                RichText::new("Disabled")
                                                    .size(11.5)
                                                    .color(Color32::from_rgb(138, 150, 176)),
                                            );
                                        }
                                    },
                                );
                            });
                        }
                    });
                });

            ui.add_space(12.0);

            // 3. Danger Zone: Reset Everything & Choose New Starter
            egui::Frame::NONE
                .fill(Color32::from_rgb(38, 22, 28))
                .stroke(Stroke::new(1.2_f32, Color32::from_rgb(218, 76, 76)))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(full_w);
                        ui.label(
                            RichText::new("Reset Everything & Choose a New Starter")
                                .size(15.0)
                                .strong()
                                .color(Color32::from_rgb(255, 118, 118)),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new("Clears all caught Pokemon, Pokédex progress, Inventory, EXP, PokéCoins, Streak, and Activity Log so you can start a fresh journey from the Starter Picker.")
                                    .size(12.0)
                                    .color(Color32::from_rgb(228, 198, 204)),
                            )
                            .wrap(),
                        );
                        ui.add_space(8.0);
                        let reset_btn = egui::Button::new(
                            RichText::new("Reset Everything & Pick New Starter...")
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(208, 56, 62))
                        .corner_radius(CornerRadius::same(8));
                        if ui.add(reset_btn).clicked() {
                            hub.reset_full_factory = false;
                            hub.reset_modal_open = true;
                        }
                    });
                });
        });

    if hub.reset_modal_open {
        egui::Window::new("Confirm Reset Save")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_max_width(400.0);
                ui.label(
                    RichText::new("Start a brand new Pokemon journey?")
                        .size(15.0)
                        .strong()
                        .color(Color32::from_rgb(255, 128, 128)),
                );
                ui.add_space(6.0);
                ui.label("This permanently clears all caught Pokemon, Pokédex entries, EXP, PokéCoins, Inventory, Streak, and Activity Log.");
                ui.add_space(8.0);
                ui.checkbox(
                    &mut hub.reset_full_factory,
                    "Also reset settings, app connections, and cached GIFs/packs (Full factory reset)",
                );
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        hub.reset_modal_open = false;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let confirm = egui::Button::new(
                            RichText::new("Confirm Reset").strong().color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(212, 54, 60));
                        if ui.add(confirm).clicked() {
                            actions.push(GuiAction::ResetSave {
                                full_factory: hub.reset_full_factory,
                            });
                            hub.reset_modal_open = false;
                            hub.active_tab = HubTab::Starter;
                        }
                    });
                });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_sprite_texture(ctx: &egui::Context) -> egui::TextureHandle {
        let image = egui::ColorImage::filled([16, 16], Color32::from_rgb(255, 214, 74));
        ctx.load_texture("test_species_sprite", image, egui::TextureOptions::NEAREST)
    }

    fn find_text_rect(shapes: &[egui::epaint::ClippedShape], needle: &str) -> Option<egui::Rect> {
        shapes.iter().find_map(|clipped| {
            if let egui::Shape::Text(text_shape) = &clipped.shape
                && text_shape.galley.text() == needle
            {
                return Some(text_shape.visual_bounding_rect());
            }
            None
        })
    }

    #[test]
    fn virtual_species_card_clicks_pass_through_labels_and_sprite() {
        let ctx = egui::Context::default();
        let tex = test_sprite_texture(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(320.0, 240.0));

        let run_card_frame = |events: Vec<egui::Event>| -> (egui::FullOutput, egui::Rect, bool) {
            let mut card_rect = egui::Rect::NOTHING;
            let mut clicked = false;
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let resp = draw_virtual_species_card(
                        ui,
                        96.0,
                        104.0,
                        Color32::from_rgb(24, 30, 46),
                        Stroke::new(1.0_f32, Color32::from_rgb(46, 56, 78)),
                        &tex,
                        "Pikachu",
                        11.0,
                        true,
                        Color32::from_rgb(240, 245, 255),
                        "#0025",
                        10.0,
                        Color32::from_rgb(138, 152, 178),
                    );
                    card_rect = resp.rect;
                    clicked = resp.clicked();
                });
            });
            output.textures_delta.clear();
            (output, card_rect, clicked)
        };

        // Initial layout pass to capture the exact rendered text glyph rects.
        let (layout_out, card_rect, _) = run_card_frame(Vec::new());
        let title_rect = find_text_rect(&layout_out.shapes, "Pikachu")
            .expect("Pokemon name label should render a text shape");
        let id_rect = find_text_rect(&layout_out.shapes, "#0025")
            .expect("Pokemon #ID label should render a text shape");
        assert!(card_rect.contains_rect(title_rect));
        assert!(card_rect.contains_rect(id_rect));

        let sprite_center = egui::pos2(card_rect.center().x, card_rect.min.y + 6.0 + 28.0);
        let targets = [
            ("title_label", title_rect.center()),
            ("id_label", id_rect.center()),
            ("sprite_slot", sprite_center),
        ];

        for (name, pos) in targets {
            let (hover_out, _, _) = run_card_frame(vec![egui::Event::PointerMoved(pos)]);
            assert_eq!(
                hover_out.platform_output.cursor_icon,
                egui::CursorIcon::PointingHand,
                "hovering {name} at {pos:?} should show PointingHand cursor"
            );

            let _ = run_card_frame(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
            let (_, _, clicked) = run_card_frame(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
            assert!(
                clicked,
                "clicking directly on {name} at {pos:?} must click the species card"
            );
        }
    }

    #[test]
    fn virtual_species_rows_scroll_area_measures_exact_row_stride_without_clipping() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(400.0, 360.0));
        let row_h = 104.0;
        let gap = 8.0;
        let num_rows = 12_usize;
        let expected_content_h = num_rows as f32 * row_h + (num_rows - 1) as f32 * gap;

        let run_scroll_frame = |events: Vec<egui::Event>| {
            let mut outer_spacing_before = 0.0_f32;
            let mut outer_spacing_after = 0.0_f32;
            let mut inner_spacing_y = 0.0_f32;
            let mut content_h = 0.0_f32;
            let mut inner_rect = egui::Rect::NOTHING;
            let mut rendered_rows: Vec<(usize, egui::Rect)> = Vec::new();

            let input = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    outer_spacing_before = ui.spacing().item_spacing.y;
                    let scroll_out = show_virtual_species_rows(
                        ui,
                        "test_virtual_rows_scroll",
                        row_h,
                        gap,
                        num_rows,
                        |ui, row_range| {
                            inner_spacing_y = ui.spacing().item_spacing.y;
                            for row_idx in row_range {
                                let (rect, _) = ui.allocate_exact_size(
                                    Vec2::new(320.0, row_h),
                                    egui::Sense::hover(),
                                );
                                rendered_rows.push((row_idx, rect));
                            }
                        },
                    );
                    outer_spacing_after = ui.spacing().item_spacing.y;
                    content_h = scroll_out.content_size.y;
                    inner_rect = scroll_out.inner_rect;
                });
            });
            out.textures_delta.clear();
            (
                outer_spacing_before,
                outer_spacing_after,
                inner_spacing_y,
                content_h,
                inner_rect,
                rendered_rows,
            )
        };

        let (before, after, inner_y, content_h, inner_rect, rows) = run_scroll_frame(Vec::new());
        assert_eq!(
            before, after,
            "scope must not leak item_spacing.y to parent Ui"
        );
        assert!(
            (before - gap).abs() > 1.0,
            "test relies on parent default spacing differing from gap ({before} vs {gap})"
        );
        assert!(
            (inner_y - gap).abs() < 0.01,
            "show_rows closure should inherit item_spacing.y == {gap}, got {inner_y}"
        );
        assert!(
            (content_h - expected_content_h).abs() < 0.01,
            "ScrollArea content height should equal num_rows*row_h + (num_rows-1)*gap ({expected_content_h}), got {content_h}"
        );
        assert!(rows.len() >= 2, "at least two rows should be visible");
        for pair in rows.windows(2) {
            let stride = pair[1].1.min.y - pair[0].1.min.y;
            assert!(
                (stride - (row_h + gap)).abs() < 0.01,
                "row stride should equal row_h + gap ({}), got {stride}",
                row_h + gap
            );
        }

        // Scroll all the way to the bottom and confirm the final row is fully visible (no clipping).
        let center = inner_rect.center();
        let _ = run_scroll_frame(vec![
            egui::Event::PointerMoved(center),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: Vec2::new(0.0, -5000.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        let (_, _, _, bottom_content_h, bottom_inner_rect, bottom_rows) =
            run_scroll_frame(vec![egui::Event::PointerMoved(center)]);
        assert!(
            (bottom_content_h - expected_content_h).abs() < 0.01,
            "bottom-scrolled content height must remain {expected_content_h}, got {bottom_content_h}"
        );
        let (last_idx, last_rect) = bottom_rows
            .last()
            .copied()
            .expect("last row should be rendered at bottom of scroll area");
        assert_eq!(last_idx, num_rows - 1, "final row should be rendered");
        assert!(
            last_rect.max.y <= bottom_inner_rect.max.y + 0.5,
            "final row bottom ({}) must not clip past scroll viewport bottom ({})",
            last_rect.max.y,
            bottom_inner_rect.max.y
        );
    }

    #[test]
    fn needs_starter_allows_connections_and_settings_but_snaps_gameplay_tabs() {
        let mut hub = HubState::new("Red", true, None, None);

        for allowed in [HubTab::Starter, HubTab::Connections, HubTab::Settings] {
            hub.active_tab = allowed;
            hub.enforce_starter_tab_guard(true);
            assert_eq!(
                hub.active_tab, allowed,
                "{allowed:?} must remain open when needs_starter is true"
            );
        }

        for blocked in [HubTab::Box, HubTab::Pokedex, HubTab::Mart] {
            hub.active_tab = blocked;
            hub.enforce_starter_tab_guard(true);
            assert_eq!(
                hub.active_tab,
                HubTab::Starter,
                "{blocked:?} must snap back to Starter when needs_starter is true"
            );
        }

        for any_tab in [
            HubTab::Starter,
            HubTab::Box,
            HubTab::Pokedex,
            HubTab::Mart,
            HubTab::Connections,
            HubTab::Settings,
        ] {
            hub.active_tab = any_tab;
            hub.enforce_starter_tab_guard(false);
            assert_eq!(
                hub.active_tab, any_tab,
                "{any_tab:?} must stay unchanged when partner already exists"
            );
        }
    }

    #[test]
    fn disabled_generation_clears_dex_and_starter_gen_filters() {
        let mut hub = HubState::new("Red", false, None, None);
        hub.dex_gen_filter = Some(3);
        hub.starter_gen_filter = Some(2);

        // Enabled generations stay intact.
        hub.sanitize_gen_filters(&[1, 2, 3]);
        assert_eq!(hub.dex_gen_filter, Some(3));
        assert_eq!(hub.starter_gen_filter, Some(2));

        // Disabling Gen 3 clears only dex_gen_filter.
        hub.sanitize_gen_filters(&[1, 2]);
        assert_eq!(hub.dex_gen_filter, None);
        assert_eq!(hub.starter_gen_filter, Some(2));

        // Disabling Gen 2 clears starter_gen_filter too.
        hub.sanitize_gen_filters(&[1]);
        assert_eq!(hub.dex_gen_filter, None);
        assert_eq!(hub.starter_gen_filter, None);
    }

    #[test]
    fn virtual_box_grid_only_visits_visible_rows_for_large_box() {
        let ctx = egui::Context::default();
        let tex = test_sprite_texture(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(460.0, 360.0));
        let total_pokemon = 400_usize;
        let gap = 8.0;
        let row_h = 104.0;
        let mut cards_drawn = 0_usize;

        let input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let (cols_n, cell_w) =
                    responsive_grid_metrics(ui.available_width(), 102.0, gap, 2, 5);
                let num_rows = total_pokemon.div_ceil(cols_n);
                let row_w = cols_n as f32 * cell_w + (cols_n.saturating_sub(1) as f32) * gap;
                show_virtual_species_rows(
                    ui,
                    "test_box_virtual_scroll",
                    row_h,
                    gap,
                    num_rows,
                    |ui, row_range| {
                        for row_idx in row_range {
                            let start = row_idx * cols_n;
                            let end = (start + cols_n).min(total_pokemon);
                            ui.allocate_ui_with_layout(
                                Vec2::new(row_w, row_h),
                                egui::Layout::left_to_right(egui::Align::Min),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    for idx in start..end {
                                        let _ = draw_virtual_species_card(
                                            ui,
                                            cell_w,
                                            row_h,
                                            Color32::from_rgb(24, 30, 46),
                                            Stroke::new(1.0_f32, Color32::from_rgb(46, 56, 78)),
                                            &tex,
                                            &format!("Mon {idx}"),
                                            11.0,
                                            true,
                                            Color32::from_rgb(240, 245, 255),
                                            "Lv.10",
                                            10.0,
                                            Color32::from_rgb(144, 158, 186),
                                        );
                                        cards_drawn += 1;
                                    }
                                },
                            );
                        }
                    },
                );
            });
        });
        out.textures_delta.clear();

        assert!(cards_drawn > 0, "visible PC Box cards must be rendered");
        assert!(
            cards_drawn < 40,
            "virtualized PC Box should draw only visible rows (got {cards_drawn} of {total_pokemon}), staying well under the 256-entry static texture LRU cap"
        );
    }

    #[test]
    fn hub_visuals_applied_once_per_context() {
        let ctx = egui::Context::default();
        assert_ne!(ctx.global_style().visuals.panel_fill, HUB_PANEL_FILL);
        assert!(ensure_hub_visuals(&ctx));
        assert_eq!(ctx.global_style().visuals.panel_fill, HUB_PANEL_FILL);
        assert!(!ensure_hub_visuals(&ctx));
    }

    #[test]
    fn hub_filtered_species_caches_hit_when_unchanged_and_invalidate_on_changes() {
        let mut dex = Pokedex::load(&[1, 2]).unwrap();
        let mut hub = HubState::new("Ash", false, None, None);

        // Starter cache: first call computes once, repeat call hits cache
        let s1_len = hub.starter_filtered_ids(&dex, &[1, 2]).len();
        let s1_ptr = hub.starter_filtered_cache.3.as_ptr();
        assert!(s1_len > 0);
        assert_eq!(hub.starter_filter_recomputes, 1);

        let s2_len = hub.starter_filtered_ids(&dex, &[1, 2]).len();
        assert_eq!(s2_len, s1_len);
        assert_eq!(hub.starter_filtered_cache.3.as_ptr(), s1_ptr);
        assert_eq!(hub.starter_filter_recomputes, 1);

        // Query change invalidates starter cache
        hub.starter_query = "fire".to_string();
        let s_fire = hub.starter_filtered_ids(&dex, &[1, 2]).len();
        assert!(s_fire > 0 && s_fire < s1_len);
        assert_eq!(hub.starter_filter_recomputes, 2);

        // Gen filter change invalidates starter cache
        hub.starter_gen_filter = Some(1);
        let s_fire_g1 = hub.starter_filtered_ids(&dex, &[1, 2]).len();
        assert!(s_fire_g1 > 0 && s_fire_g1 < s_fire);
        assert_eq!(hub.starter_filter_recomputes, 3);

        // Enabled generations change invalidates starter cache (note: disabling Gen 2
        // restores Gen 1 Magmar as a first-stage starter since Gen 2 pre-evo Magby is disabled)
        hub.starter_gen_filter = None;
        dex.set_enabled_generations(&[1]);
        let s_fire_only_g1 = hub.starter_filtered_ids(&dex, &[1]).len();
        assert!(s_fire_only_g1 >= s_fire_g1);
        assert_eq!(hub.starter_filter_recomputes, 4);

        // Dex cache: first call computes once, repeat call hits cache
        dex.set_enabled_generations(&[1, 2]);
        let d1_len = hub.dex_filtered_ids(&dex, &[1, 2]).len();
        let d1_ptr = hub.dex_filtered_cache.3.as_ptr();
        assert_eq!(d1_len, dex.count());
        assert_eq!(hub.dex_filter_recomputes, 1);

        assert_eq!(hub.dex_filtered_ids(&dex, &[1, 2]).len(), d1_len);
        assert_eq!(hub.dex_filtered_cache.3.as_ptr(), d1_ptr);
        assert_eq!(hub.dex_filter_recomputes, 1);

        // Query, gen_filter, and enabled_generations each invalidate dex cache
        hub.dex_query = "#0025".to_string();
        assert_eq!(hub.dex_filtered_ids(&dex, &[1, 2]), &[25]);
        assert_eq!(hub.dex_filter_recomputes, 2);

        hub.dex_query.clear();
        hub.dex_gen_filter = Some(2);
        let d_g2 = hub.dex_filtered_ids(&dex, &[1, 2]).len();
        assert!(d_g2 > 0 && d_g2 < d1_len);
        assert_eq!(hub.dex_filter_recomputes, 3);

        hub.dex_gen_filter = None;
        dex.set_enabled_generations(&[1]);
        assert_eq!(hub.dex_filtered_ids(&dex, &[1]).len(), dex.count());
        assert_eq!(hub.dex_filter_recomputes, 4);
    }
}
