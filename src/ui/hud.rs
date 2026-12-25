use crate::data::Pokedex;
use crate::db::models::TrainerSnapshot;
use crate::game::encounter::{format_countdown, wild_remaining_secs};
use crate::game::evolution::all_ready_evolutions;
use crate::game::shop::format_price;
use crate::game::{exp_progress_in_level, streak_multiplier};
use crate::signals::CompanionMood;
use crate::ui::animations::{CatchAnimation, EvolutionAnimation};
use crate::ui::{
    EXP_CYAN, GB_GOLD, HP_GREEN, MUTED, POKE_RED, SHINY_GOLD, SOFT_WHITE, exp_bar_line,
    hearts_span, type_spans,
};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

pub struct HudRenderState<'a> {
    pub snapshot: &'a TrainerSnapshot,
    pub pokedex: &'a Pokedex,
    pub mood: CompanionMood,
    pub hud_focused: bool,
    pub audio_enabled: bool,
    pub focus_hotkey_label: &'a str,
    pub provider_name: &'a str,
    pub toast: Option<&'a str>,
    pub evolution_anim: Option<&'a EvolutionAnimation>,
    pub catch_anim: Option<&'a CatchAnimation>,
}

/// Renders a clean, sprite-free text companion sidebar for `--tui` mode.
pub fn render_sidebar(frame: &mut Frame, area: Rect, state: &HudRenderState<'_>) {
    let border_color = if state.hud_focused {
        GB_GOLD
    } else {
        state
            .snapshot
            .active_partner
            .as_ref()
            .and_then(|p| state.pokedex.get(p.species_id))
            .map(|s| s.primary_type().color())
            .unwrap_or(POKE_RED)
    };
    let title = if state.hud_focused {
        format!(" POKE HUD [ACTIVE] ({}) ", state.provider_name)
    } else {
        format!(" POKE [{}] ", state.focus_hotkey_label.to_uppercase())
    };

    let outer = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color))
        .title(Span::styled(
            title,
            Style::default()
                .fg(if state.hud_focused { GB_GOLD } else { SOFT_WHITE })
                .add_modifier(Modifier::BOLD),
        ));
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    if inner.height < 8 || inner.width < 16 {
        return;
    }

    let Some(partner) = &state.snapshot.active_partner else {
        let msg = Paragraph::new("No active partner.\nRun `poke` to pick a starter.")
            .alignment(Alignment::Center);
        frame.render_widget(msg, inner);
        return;
    };

    let species = state.pokedex.get(partner.species_id);
    let sp_name = species.map(|s| s.name.as_str()).unwrap_or("Pokemon");
    let display_name = partner.display_name(sp_name);
    let has_wild = state.snapshot.wild_encounter.is_some() || state.catch_anim.is_some();

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(4),
            Constraint::Length(5),
            Constraint::Length(3),
            Constraint::Length(if has_wild { 5 } else { 0 }),
            Constraint::Min(3),
        ])
        .split(inner);

    // 1. Header: Name + Shiny + Level + Types
    let mut name_spans = vec![Span::styled(
        display_name.to_string(),
        Style::default().fg(SOFT_WHITE).add_modifier(Modifier::BOLD),
    )];
    if partner.is_shiny {
        name_spans.push(Span::styled(
            " ★",
            Style::default().fg(SHINY_GOLD).add_modifier(Modifier::BOLD),
        ));
    }
    if partner.everstone {
        name_spans.push(Span::styled(" [EV]", Style::default().fg(MUTED)));
    }
    name_spans.push(Span::styled(
        format!("  Lv.{}", partner.level),
        Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
    ));

    let type_line = species
        .map(|s| Line::from(type_spans(&s.types)))
        .unwrap_or_else(|| Line::raw(""));

    let header = Paragraph::new(vec![
        Line::from(Span::styled(
            format!("#{:03} {sp_name}", partner.species_id),
            Style::default().fg(MUTED),
        )),
        Line::from(name_spans),
        type_line,
    ])
    .alignment(Alignment::Center);
    frame.render_widget(header, chunks[0]);

    // 2. Mood + Hearts + EXP bar + Evolution status
    let (into, span) = exp_progress_in_level(partner);
    let mood_color = match state.mood {
        CompanionMood::Idle => HP_GREEN,
        CompanionMood::Thinking => EXP_CYAN,
        CompanionMood::Celebrating => GB_GOLD,
        CompanionMood::Napping => MUTED,
    };

    let evo_hint = if let Some(ev) = state.evolution_anim {
        let (_, _, cap) = ev.current_frame();
        Span::styled(cap, Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD))
    } else {
        let ready_evos = all_ready_evolutions(partner, state.pokedex, &state.snapshot.inventory);
        if let Some(first_ready) = ready_evos.first() {
            let target = state
                .pokedex
                .get(first_ready.to_species_id)
                .map(|s| s.name.as_str())
                .unwrap_or("?");
            let label = if ready_evos.len() > 1 {
                format!("↑ EVOLVE READY ({} forms) [e]", ready_evos.len())
            } else {
                format!("↑ EVOLVE -> {target} [e]")
            };
            Span::styled(label, Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD))
        } else if let Some(sp) = species {
            if let Some(first_rule) = sp.evolutions.first() {
                let target = state
                    .pokedex
                    .get(first_rule.to)
                    .map(|s| s.name.as_str())
                    .unwrap_or("?");
                Span::styled(
                    format!("Next: {}", first_rule.describe(target)),
                    Style::default().fg(MUTED),
                )
            } else {
                Span::styled("Final Evolution", Style::default().fg(MUTED))
            }
        } else {
            Span::raw("")
        }
    };

    let bar_w = (chunks[1].width as usize).saturating_sub(6).max(8);
    let stats_para = Paragraph::new(vec![
        Line::from(vec![
            Span::styled(
                format!("● {} ", state.mood.label()),
                Style::default().fg(mood_color).add_modifier(Modifier::BOLD),
            ),
            hearts_span(partner.friendship),
        ]),
        exp_bar_line(into, span, bar_w),
        Line::from(Span::styled(
            format!("{into} / {span} XP"),
            Style::default().fg(MUTED),
        )),
        Line::from(evo_hint),
    ])
    .alignment(Alignment::Center);
    frame.render_widget(stats_para, chunks[1]);

    // 3. Trainer Economy & Streak strip
    let p = &state.snapshot.profile;
    let streak_mult = streak_multiplier(p.streak_days);
    let caught = state.snapshot.caught_species_count();
    let total_dex = state.pokedex.count();
    let balls = state.snapshot.item_qty("poke_ball")
        + state.snapshot.item_qty("great_ball")
        + state.snapshot.item_qty("ultra_ball");

    let meta_para = Paragraph::new(vec![
        Line::from(vec![
            Span::styled(
                format!("Streak {}d ", p.streak_days),
                Style::default().fg(Color::Rgb(255, 148, 77)),
            ),
            Span::styled(format!("({streak_mult:.2}x)"), Style::default().fg(MUTED)),
            Span::raw("  "),
            Span::styled(
                format_price(p.pokecoins),
                Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled(format!("Dex {caught}/{total_dex}"), Style::default().fg(SOFT_WHITE)),
            Span::raw("  "),
            Span::styled(format!("Balls:{balls}"), Style::default().fg(EXP_CYAN)),
        ]),
    ])
    .alignment(Alignment::Center);
    frame.render_widget(meta_para, chunks[2]);

    // 4. Wild Encounter / Catch Card
    if has_wild {
        render_wild_box(frame, chunks[3], state);
    }

    // 5. Toast / Recent feed + Footer hints
    let mut bottom_lines: Vec<Line<'static>> = Vec::new();
    if let Some(toast) = state.toast {
        bottom_lines.push(Line::from(Span::styled(
            toast.to_string(),
            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
        )));
    } else if let Some(last) = state.snapshot.recent_activity.first() {
        let prefix = if last.exp_awarded > 0 {
            format!("+{}XP ", last.exp_awarded)
        } else {
            String::new()
        };
        bottom_lines.push(Line::from(Span::styled(
            format!("{prefix}{}", last.summary),
            Style::default().fg(MUTED),
        )));
    }

    if state.hud_focused {
        let snd = if state.audio_enabled { "ON" } else { "OFF" };
        if let Some(ev) = state.evolution_anim
            && ev.is_cancellable()
        {
            bottom_lines.push(Line::from(Span::styled(
                "[b] Cancel Evo  [Esc] CLI",
                Style::default().fg(GB_GOLD),
            )));
        } else {
            bottom_lines.push(Line::from(Span::styled(
                "[c]Catch [p]Pet [e]Evo [b]Box",
                Style::default().fg(SOFT_WHITE),
            )));
            bottom_lines.push(Line::from(Span::styled(
                format!("[d]Dex [m]Mart [l]Lay [s]Sfx:{snd}"),
                Style::default().fg(MUTED),
            )));
        }
    } else {
        bottom_lines.push(Line::from(Span::styled(
            format!(
                "[{}] Focus HUD / Catch / Box",
                state.focus_hotkey_label.to_uppercase()
            ),
            Style::default().fg(MUTED),
        )));
    }

    let footer = Paragraph::new(bottom_lines)
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: true });
    frame.render_widget(footer, chunks[4]);
}

fn render_wild_box(frame: &mut Frame, area: Rect, state: &HudRenderState<'_>) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(GB_GOLD))
        .title(Span::styled(
            " WILD ENCOUNTER ",
            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if let Some(anim) = state.catch_anim {
        let (_, cap, _) = anim.current_frame();
        let p = Paragraph::new(vec![Line::from(Span::styled(
            cap,
            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
        ))])
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: true });
        frame.render_widget(p, inner);
        return;
    }

    if let Some(wild) = &state.snapshot.wild_encounter {
        let name = state
            .pokedex
            .get(wild.species_id)
            .map(|s| s.name.as_str())
            .unwrap_or("Wild Pokemon");
        let shiny = if wild.is_shiny { "★ SHINY " } else { "" };
        let timer = wild_remaining_secs(wild, state.pokedex)
            .map(|s| {
                if s <= 0 {
                    " (0s)".to_string()
                } else {
                    format!(" ({})", format_countdown(s))
                }
            })
            .unwrap_or_default();
        let hint = if state.hud_focused {
            "[c] Throw Ball  [r] Run"
        } else {
            "Press focus key + [c] to catch!"
        };
        let p = Paragraph::new(vec![
            Line::from(vec![
                Span::styled(
                    format!("{shiny}{name}"),
                    Style::default()
                        .fg(if wild.is_shiny { SHINY_GOLD } else { SOFT_WHITE })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" Lv.{}{timer}", wild.level), Style::default().fg(EXP_CYAN)),
            ]),
            Line::from(Span::styled(hint, Style::default().fg(MUTED))),
        ])
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: true });
        frame.render_widget(p, inner);
    }
}

/// Renders the slim 3-row horizontal text HUD bar.
pub fn render_bar(frame: &mut Frame, area: Rect, state: &HudRenderState<'_>) {
    let border_color = if state.hud_focused {
        GB_GOLD
    } else {
        state
            .snapshot
            .active_partner
            .as_ref()
            .and_then(|p| state.pokedex.get(p.species_id))
            .map(|s| s.primary_type().color())
            .unwrap_or(POKE_RED)
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let Some(partner) = &state.snapshot.active_partner else {
        return;
    };
    let sp_name = state
        .pokedex
        .get(partner.species_id)
        .map(|s| s.name.as_str())
        .unwrap_or("Pokemon");
    let display_name = partner.display_name(sp_name);
    let (into, span) = exp_progress_in_level(partner);
    let ratio = (into as f64 / span.max(1) as f64).clamp(0.0, 1.0);
    let filled = (ratio * 10.0).round() as usize;

    let mut spans = vec![
        Span::styled(
            format!(
                " {}{} Lv.{} ",
                display_name,
                if partner.is_shiny { "★" } else { "" },
                partner.level
            ),
            Style::default().fg(SOFT_WHITE).add_modifier(Modifier::BOLD),
        ),
        Span::styled("━".repeat(filled), Style::default().fg(EXP_CYAN)),
        Span::styled("─".repeat(10 - filled), Style::default().fg(MUTED)),
        Span::styled(
            format!(" {} ", state.mood.label()),
            Style::default().fg(HP_GREEN),
        ),
        Span::styled(
            format!(
                "│ {}d │ {} │ Dex {}/{} ",
                state.snapshot.profile.streak_days,
                format_price(state.snapshot.profile.pokecoins),
                state.snapshot.caught_species_count(),
                state.pokedex.count()
            ),
            Style::default().fg(MUTED),
        ),
    ];

    if !all_ready_evolutions(partner, state.pokedex, &state.snapshot.inventory).is_empty() {
        spans.push(Span::styled(
            "│ ↑ EVOLVE [e] ",
            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
        ));
    }

    if let Some(wild) = &state.snapshot.wild_encounter {
        let wname = state
            .pokedex
            .get(wild.species_id)
            .map(|s| s.name.as_str())
            .unwrap_or("Wild");
        spans.push(Span::styled(
            format!("│ WILD {wname}! "),
            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
        ));
    }

    if let Some(toast) = state.toast {
        spans.push(Span::styled(
            format!("│ {toast} "),
            Style::default().fg(GB_GOLD),
        ));
    }

    let hint = if state.hud_focused {
        "│ [c]Catch [p]Pet [e]Evo [b]Box [l]Lay [Esc]CLI"
    } else {
        "│ [F2]HUD"
    };
    spans.push(Span::styled(hint, Style::default().fg(MUTED)));

    frame.render_widget(Paragraph::new(Line::from(spans)), inner);
}
