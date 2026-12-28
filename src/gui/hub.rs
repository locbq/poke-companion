use crate::config::{AppConfig, AppPaths, PacingPreset};
use crate::data::Pokedex;
use crate::data::packs::{GENERATIONS, is_pack_cached};
use crate::data::species::pretty_item_key;
use crate::db::models::TrainerSnapshot;
use crate::game::evolution::all_ready_evolutions;
use crate::game::shop::{SHOP_CATALOG, format_coins, format_price};
use crate::game::{exp_progress_in_level, streak_multiplier};
use crate::gui::GuiAction;
use crate::gui::pet_viewport::{draw_evolve_button, draw_status_dot, draw_type_pill};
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

pub struct PackDownloadProgress {
    pub gen_num: u8,
    pub current: usize,
    pub total: usize,
    pub label: String,
    pub error: Option<String>,
}

pub struct HubState {
    pub active_tab: HubTab,
    pub starter_query: String,
    pub starter_selected_id: u16,
    pub starter_nickname: String,
    pub box_selected_id: Option<i64>,
    pub box_nickname_buf: String,
    pub box_nickname_loaded_for: Option<i64>,
    pub dex_query: String,
    pub dex_gen_filter: Option<u8>,
    pub dex_selected_id: u16,
    pub trainer_name_buf: String,
    pub pinned_task_buf: String,
    pub custom_ticket_buf: String,
    pub reset_modal_open: bool,
    pub reset_full_factory: bool,
    pub status_banner: Option<String>,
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
            starter_selected_id: 25,
            starter_nickname: String::new(),
            box_selected_id: None,
            box_nickname_buf: String::new(),
            box_nickname_loaded_for: None,
            dex_query: String::new(),
            dex_gen_filter: None,
            dex_selected_id: 1,
            trainer_name_buf: trainer_name.to_string(),
            pinned_task_buf: pinned_task_raw.unwrap_or("").to_string(),
            custom_ticket_buf: custom_ticket_pattern.unwrap_or("").to_string(),
            reset_modal_open: false,
            reset_full_factory: false,
            status_banner: None,
        }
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
    pack_download: Option<&PackDownloadProgress>,
    startup_enabled: bool,
    elapsed_ms: u64,
) -> Vec<GuiAction> {
    let mut actions = Vec::new();
    let needs_starter = snapshot.active_partner.is_none();
    if needs_starter {
        hub.active_tab = HubTab::Starter;
    }

    let builder = egui::ViewportBuilder::default()
        .with_title("Poke Companion — Trainer Hub")
        .with_inner_size([920.0, 660.0])
        .with_min_inner_size([740.0, 500.0])
        .with_resizable(true);

    root_ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of("poke_trainer_hub"),
        builder,
        |ctx, _class| {
            if ctx.input(|i| i.viewport().close_requested()) {
                *open_flag = false;
                return;
            }

            let mut visuals = egui::Visuals::dark();
            visuals.panel_fill = Color32::from_rgb(16, 20, 31);
            visuals.window_fill = Color32::from_rgb(20, 26, 40);
            ctx.set_visuals(visuals);

            egui::TopBottomPanel::top("hub_top_bar")
                .frame(
                    egui::Frame::NONE
                        .fill(Color32::from_rgb(22, 28, 44))
                        .inner_margin(egui::Margin::symmetric(14, 10)),
                )
                .show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("★ POKE COMPANION")
                                .size(17.0)
                                .strong()
                                .color(Color32::from_rgb(255, 214, 74)),
                        );
                        ui.separator();
                        let p = &snapshot.profile;
                        ui.label(
                            RichText::new(format!(
                                "Trainer {}   •   {}   •   Streak {}d ({:.2}x)   •   Dex {}/{}",
                                p.name,
                                format_price(p.pokecoins),
                                p.streak_days,
                                streak_multiplier(p.streak_days),
                                snapshot.caught_species_count(),
                                pokedex.count()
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
                egui::TopBottomPanel::bottom("hub_status_bar")
                    .frame(
                        egui::Frame::NONE
                            .fill(Color32::from_rgb(26, 34, 52))
                            .inner_margin(egui::Margin::symmetric(14, 6)),
                    )
                    .show(ctx, |ui| {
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
                        .fill(Color32::from_rgb(16, 20, 31))
                        .inner_margin(egui::Margin::same(14)),
                )
                .show(ctx, |ui| match hub.active_tab {
                    HubTab::Starter => render_starter_tab(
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
                        render_mart_tab(ctx, ui, snapshot, sprites, textures, &mut actions)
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
                        paths,
                        pack_download,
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

#[allow(clippy::too_many_arguments)]
fn render_starter_tab(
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
    let starters = pokedex.starter_choices();
    let q = hub.starter_query.trim().to_ascii_lowercase();
    let filtered: Vec<_> = starters
        .iter()
        .filter(|s| {
            q.is_empty()
                || s.name.to_ascii_lowercase().contains(&q)
                || format!("#{:03}", s.id).contains(&q)
                || s.id.to_string() == q
                || s.types
                    .iter()
                    .any(|t| t.label().to_ascii_lowercase().contains(&q))
        })
        .copied()
        .collect();

    if !filtered.iter().any(|s| s.id == hub.starter_selected_id)
        && let Some(first) = filtered.first()
    {
        hub.starter_selected_id = first.id;
    }

    let has_partner = snapshot.active_partner.is_some();

    ui.add(
        egui::Label::new(
            RichText::new(if has_partner {
                "Browse All First-Stage Starters (Reset Save in Settings to choose a fresh starter)"
            } else {
                "Choose Your First-Stage Pokemon Partner! (All unevolved first-stage Pokemon available)"
            })
            .size(13.5)
            .strong()
            .color(Color32::from_rgb(245, 248, 255)),
        )
        .wrap(),
    );
    ui.add_space(6.0);

    ui.columns(2, |cols| {
        cols[0].horizontal(|ui| {
            ui.label("Search:");
            ui.add(
                egui::TextEdit::singleline(&mut hub.starter_query)
                    .hint_text("name, #id, or type (e.g. fire, gastly, eevee)")
                    .desired_width((ui.available_width() - 8.0).max(120.0)),
            );
        });
        cols[0].add_space(8.0);

        egui::ScrollArea::vertical()
            .id_salt("starter_grid_scroll")
            .show(&mut cols[0], |ui| {
                let gap = 8.0;
                let (cols_n, cell_w) =
                    responsive_grid_metrics(ui.available_width(), 96.0, gap, 2, 5);
                let inner_w = (cell_w - 14.0).max(66.0);
                egui::Grid::new("starter_sprite_grid")
                    .spacing([gap, gap])
                    .show(ui, |ui| {
                        for (idx, sp) in filtered.iter().enumerate() {
                            let selected = sp.id == hub.starter_selected_id;
                            let is_classic = matches!(sp.id, 1 | 4 | 7 | 25 | 133);
                            let frame = egui::Frame::NONE
                                .fill(if selected {
                                    Color32::from_rgb(46, 56, 84)
                                } else {
                                    Color32::from_rgb(24, 30, 46)
                                })
                                .stroke(Stroke::new(
                                    if selected { 2.0_f32 } else { 1.0_f32 },
                                    if selected {
                                        Color32::from_rgb(255, 214, 74)
                                    } else {
                                        Color32::from_rgb(46, 56, 78)
                                    },
                                ))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(egui::Margin::same(6));

                            let resp = frame
                                .show(ui, |ui| {
                                    ui.vertical_centered(|ui| {
                                        ui.set_width(inner_w);
                                        ui.set_max_width(inner_w);
                                        ui.set_min_height(92.0);
                                        let tex = textures.get_static(ctx, sprites, sp.id, false);
                                        draw_centered_sprite_slot(ui, &tex, 56.0);
                                        let star = if is_classic { "★ " } else { "" };
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format!("{star}{}", sp.name))
                                                    .size(11.0)
                                                    .strong()
                                                    .color(Color32::from_rgb(240, 245, 255)),
                                            )
                                            .truncate(),
                                        );
                                        ui.label(
                                            RichText::new(format!("#{:03}", sp.id))
                                                .size(10.0)
                                                .color(Color32::from_rgb(138, 152, 178)),
                                        );
                                    });
                                })
                                .response
                                .interact(egui::Sense::click());
                            if resp.clicked() {
                                hub.starter_selected_id = sp.id;
                            }
                            if (idx + 1) % cols_n == 0 {
                                ui.end_row();
                            }
                        }
                    });
            });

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
                                    RichText::new(format!("#{:03} {}", sp.id, sp.name))
                                        .size(21.0)
                                        .strong()
                                        .color(Color32::from_rgb(255, 214, 74)),
                                );
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    let pills_w = sp.types.len() as f32 * 56.0;
                                    ui.add_space(((ui.available_width() - pills_w) * 0.5).max(0.0));
                                    for ty in &sp.types {
                                        draw_type_pill(ui, *ty);
                                    }
                                });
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

        egui::ScrollArea::vertical()
            .id_salt("box_grid_scroll")
            .show(&mut cols[0], |ui| {
                let gap = 8.0;
                let (cols_n, cell_w) =
                    responsive_grid_metrics(ui.available_width(), 102.0, gap, 2, 5);
                let inner_w = (cell_w - 14.0).max(70.0);
                egui::Grid::new("box_sprite_grid")
                    .spacing([gap, gap])
                    .show(ui, |ui| {
                        for (idx, mon) in snapshot.box_pokemon.iter().enumerate() {
                            let is_active = Some(mon.id) == active_id;
                            let is_sel = Some(mon.id) == hub.box_selected_id;
                            let ready =
                                !all_ready_evolutions(mon, pokedex, &snapshot.inventory).is_empty();
                            let sp_name = pokedex
                                .get(mon.species_id)
                                .map(|s| s.name.as_str())
                                .unwrap_or("Pokemon");

                            let frame = egui::Frame::NONE
                                .fill(if is_sel {
                                    Color32::from_rgb(46, 56, 86)
                                } else {
                                    Color32::from_rgb(24, 30, 46)
                                })
                                .stroke(Stroke::new(
                                    if is_sel || is_active { 2.0_f32 } else { 1.0_f32 },
                                    if is_active {
                                        Color32::from_rgb(255, 214, 74)
                                    } else if is_sel {
                                        Color32::from_rgb(72, 224, 242)
                                    } else {
                                        Color32::from_rgb(46, 56, 78)
                                    },
                                ))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(egui::Margin::same(6));

                            let resp = frame
                                .show(ui, |ui| {
                                    ui.vertical_centered(|ui| {
                                        ui.set_width(inner_w);
                                        ui.set_max_width(inner_w);
                                        ui.set_min_height(92.0);
                                        let tex = textures.get_static(
                                            ctx,
                                            sprites,
                                            mon.species_id,
                                            mon.is_shiny,
                                        );
                                        draw_centered_sprite_slot(ui, &tex, 56.0);
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format!(
                                                    "{}{}",
                                                    mon.display_name(sp_name),
                                                    if mon.is_shiny { " ★" } else { "" }
                                                ))
                                                .size(11.0)
                                                .strong()
                                                .color(Color32::from_rgb(240, 245, 255)),
                                            )
                                            .truncate(),
                                        );
                                        let badge = if ready {
                                            format!("Lv.{} ★ EVOLVE", mon.level)
                                        } else if is_active {
                                            format!("Lv.{} ACTIVE", mon.level)
                                        } else {
                                            format!("Lv.{}", mon.level)
                                        };
                                        ui.label(
                                            RichText::new(badge).size(10.0).color(if ready {
                                                Color32::from_rgb(255, 214, 74)
                                            } else {
                                                Color32::from_rgb(144, 158, 186)
                                            }),
                                        );
                                    });
                                })
                                .response
                                .interact(egui::Sense::click());
                            if resp.clicked() {
                                hub.box_selected_id = Some(mon.id);
                            }
                            if (idx + 1) % cols_n == 0 {
                                ui.end_row();
                            }
                        }
                    });
            });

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
                                    ui.label(
                                        RichText::new(format!(
                                            "#{:03} {sp_name}  •  via {}",
                                            mon.species_id, mon.caught_via
                                        ))
                                        .size(11.5)
                                        .color(Color32::from_rgb(144, 158, 186)),
                                    );
                                    ui.add_space(6.0);
                                    if let Some(species) = sp {
                                        ui.horizontal(|ui| {
                                            let pills_w = species.types.len() as f32 * 56.0;
                                            ui.add_space(
                                                ((ui.available_width() - pills_w) * 0.5).max(0.0),
                                            );
                                            for ty in &species.types {
                                                draw_type_pill(ui, *ty);
                                            }
                                        });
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
        ui.add_space(8.0);
        ui.label(
            RichText::new(format!(
                "Caught {}/{}  •  Seen {}  •  ★ Shiny {}",
                snapshot.caught_species_count(),
                pokedex.count(),
                snapshot.seen_species_count(),
                snapshot.shiny_species_count()
            ))
            .size(12.0)
            .color(Color32::from_rgb(200, 214, 236)),
        );
    });
    ui.add_space(8.0);

    let q = hub.dex_query.trim().to_ascii_lowercase();
    let filtered: Vec<_> = pokedex
        .all()
        .into_iter()
        .filter(|s| {
            hub.dex_gen_filter.is_none_or(|g| s.generation == g)
                && (q.is_empty()
                    || s.name.to_ascii_lowercase().contains(&q)
                    || format!("#{:03}", s.id).contains(&q)
                    || s.id.to_string() == q
                    || s.types
                        .iter()
                        .any(|t| t.label().to_ascii_lowercase().contains(&q)))
        })
        .collect();

    if !filtered.iter().any(|s| s.id == hub.dex_selected_id)
        && let Some(first) = filtered.first()
    {
        hub.dex_selected_id = first.id;
    }

    ui.columns(2, |cols| {
        egui::ScrollArea::vertical()
            .id_salt("dex_grid_scroll")
            .show(&mut cols[0], |ui| {
                let gap = 8.0;
                let (cols_n, cell_w) =
                    responsive_grid_metrics(ui.available_width(), 92.0, gap, 2, 5);
                let inner_w = (cell_w - 12.0).max(64.0);
                egui::Grid::new("dex_sprite_grid")
                    .spacing([gap, gap])
                    .show(ui, |ui| {
                        for (idx, sp) in filtered.iter().enumerate() {
                            let entry = snapshot.pokedex.get(&sp.id);
                            let seen = entry.is_some_and(|e| e.seen);
                            let caught = entry.is_some_and(|e| e.caught);
                            let shiny = entry.is_some_and(|e| e.shiny_caught);
                            let sel = sp.id == hub.dex_selected_id;

                            let frame = egui::Frame::NONE
                                .fill(if sel {
                                    Color32::from_rgb(46, 56, 84)
                                } else {
                                    Color32::from_rgb(24, 30, 46)
                                })
                                .stroke(Stroke::new(
                                    if sel { 2.0_f32 } else { 1.0_f32 },
                                    if sel {
                                        Color32::from_rgb(255, 214, 74)
                                    } else if caught {
                                        Color32::from_rgb(68, 168, 118)
                                    } else {
                                        Color32::from_rgb(42, 50, 72)
                                    },
                                ))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(egui::Margin::same(5));

                            let resp = frame
                                .show(ui, |ui| {
                                    ui.vertical_centered(|ui| {
                                        ui.set_width(inner_w);
                                        ui.set_max_width(inner_w);
                                        ui.set_min_height(92.0);
                                        let tex = if seen {
                                            textures.get_static(ctx, sprites, sp.id, shiny)
                                        } else {
                                            textures.get_silhouette(
                                                ctx,
                                                sprites,
                                                sp.id,
                                                [34, 42, 62, 235],
                                            )
                                        };
                                        draw_centered_sprite_slot(ui, &tex, 56.0);
                                        let label = if seen {
                                            format!("{}{}", sp.name, if shiny { " ★" } else { "" })
                                        } else {
                                            "???".to_string()
                                        };
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(label).size(10.5).color(if caught {
                                                    Color32::from_rgb(240, 246, 255)
                                                } else {
                                                    Color32::from_rgb(138, 150, 176)
                                                }),
                                            )
                                            .truncate(),
                                        );
                                        ui.label(
                                            RichText::new(format!("#{:03}", sp.id))
                                                .size(9.5)
                                                .color(Color32::from_rgb(112, 126, 152)),
                                        );
                                    });
                                })
                                .response
                                .interact(egui::Sense::click());
                            if resp.clicked() {
                                hub.dex_selected_id = sp.id;
                            }
                            if (idx + 1) % cols_n == 0 {
                                ui.end_row();
                            }
                        }
                    });
            });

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
                                        "#{:03} {}",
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
                                    ui.horizontal(|ui| {
                                        let pills_w = sp.types.len() as f32 * 56.0;
                                        ui.add_space(
                                            ((ui.available_width() - pills_w) * 0.5).max(0.0),
                                        );
                                        for ty in &sp.types {
                                            draw_type_pill(ui, *ty);
                                        }
                                    });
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
    ui.add_space(10.0);

    egui::ScrollArea::vertical()
        .id_salt("mart_scroll")
        .show(ui, |ui| {
            let gap = 12.0;
            let avail_w = (ui.available_width() - 14.0).max(280.0);
            let cols_n = if avail_w >= 640.0 { 2 } else { 1 };
            let card_outer_w =
                ((avail_w - gap * (cols_n as f32 - 1.0)) / cols_n as f32).floor();
            let card_inner_w = (card_outer_w - 26.0).max(220.0);

            egui::Grid::new("mart_grid")
                .spacing([gap, 10.0])
                .show(ui, |ui| {
                    for (idx, item) in SHOP_CATALOG.iter().enumerate() {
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
                                        if item.key.ends_with("_ball") {
                                            let btex = textures.get_ball(ctx, sprites, item.key);
                                            ui.image(egui::load::SizedTexture::new(
                                                btex.id(),
                                                Vec2::new(26.0, 26.0),
                                            ));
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
                                "Enable Active-App Presence Fallback for Claude Desktop & ChatGPT Desktop",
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
    paths: &AppPaths,
    pack_download: Option<&PackDownloadProgress>,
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
                            for (k, lbl) in
                                [("small", "Small"), ("medium", "Medium"), ("large", "Large")]
                            {
                                if ui.selectable_label(config.hud.pet_size == k, lbl).clicked() {
                                    actions.push(GuiAction::SetPetSize(k.to_string()));
                                }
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
                            let mut vol_pct = (config.audio.volume.clamp(0.0, 1.0) * 100.0).round() as u32;
                            let slider_resp = ui.add(
                                egui::Slider::new(&mut vol_pct, 0..=100)
                                    .text("Volume")
                                    .suffix("%"),
                            );
                            let persist = slider_resp.drag_stopped()
                                || (slider_resp.changed() && !slider_resp.dragged());
                            if slider_resp.changed() || persist {
                                actions.push(GuiAction::SetAudioVolume {
                                    volume: (vol_pct as f32) / 100.0,
                                    persist,
                                });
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

            // 2. Generation Expansion Packs (Gen 1-9)
            egui::Frame::NONE
                .fill(Color32::from_rgb(24, 30, 46))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(50, 62, 88)))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(full_w);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Pokemon Generation Packs (Gen 1 bundled offline; Gen 2–9 cached locally)")
                                    .size(14.5)
                                    .strong()
                                    .color(Color32::from_rgb(86, 224, 242)),
                            );
                            let busy = pack_download.is_some_and(|d| d.error.is_none());
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add_enabled(
                                            !busy,
                                            egui::Button::new("Verify & Repair Sprites").small(),
                                        )
                                        .clicked()
                                    {
                                        actions.push(GuiAction::RepairPacks);
                                    }
                                },
                            );
                        });
                        if let Some(dl) = pack_download {
                            ui.add_space(6.0);
                            if let Some(ref err) = dl.error {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(
                                            "Gen {} pack error: {err}",
                                            dl.gen_num
                                        ))
                                        .color(Color32::from_rgb(245, 110, 110)),
                                    )
                                    .wrap(),
                                );
                            } else {
                                let frac =
                                    (dl.current as f32 / dl.total.max(1) as f32).clamp(0.0, 1.0);
                                ui.add(egui::ProgressBar::new(frac).text(format!(
                                    "Downloading Gen {} Pack: {}/{} ({})",
                                    dl.gen_num, dl.current, dl.total, dl.label
                                )));
                            }
                        }
                        ui.add_space(6.0);

                        let downloading = pack_download.is_some_and(|d| d.error.is_none());
                        for g in GENERATIONS {
                            let enabled = config.gameplay.enabled_generations.contains(&g.gen_num);
                            let cached = is_pack_cached(&paths.packs_dir, g.gen_num);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Gen {} — {} (#{:03}-#{:04})",
                                        g.gen_num, g.region, g.start_id, g.end_id
                                    ))
                                    .size(12.5)
                                    .color(Color32::from_rgb(226, 234, 248)),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if g.bundled {
                                            ui.label(
                                                RichText::new("Bundled Offline")
                                                    .size(11.5)
                                                    .color(Color32::from_rgb(104, 224, 146)),
                                            );
                                            draw_status_dot(
                                                ui,
                                                Color32::from_rgb(104, 224, 146),
                                                true,
                                            );
                                        } else if enabled {
                                            if ui
                                                .add_enabled(
                                                    !downloading,
                                                    egui::Button::new("Disable").small(),
                                                )
                                                .clicked()
                                            {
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
                                            let btn_lbl = if cached {
                                                "Enable (Cached)"
                                            } else {
                                                "Download & Enable"
                                            };
                                            if ui
                                                .add_enabled(
                                                    !downloading,
                                                    egui::Button::new(btn_lbl).small(),
                                                )
                                                .clicked()
                                            {
                                                actions.push(GuiAction::EnablePack(g.gen_num));
                                            }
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
                    "Also reset settings, app connections, and cached Gen 2–9 packs (Full factory reset)",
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
