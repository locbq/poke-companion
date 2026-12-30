use crate::data::Pokedex;
use crate::db::models::TrainerSnapshot;
use crate::game::encounter::{format_countdown, wild_remaining_secs};
use crate::game::evolution::all_ready_evolutions;
use crate::game::shop::format_price;
use crate::game::{exp_progress_in_level, streak_multiplier};
use crate::signals::CompanionMood;
use crate::ui::animations::{CatchAnimation, EvolutionAnimation};
use crate::ui::card::next_display_cluster;
use crate::ui::{
    EXP_CYAN, GB_GOLD, HP_GREEN, MUTED, POKE_RED, SHINY_GOLD, SOFT_WHITE, exp_bar_line,
    hearts_span, type_spans,
};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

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
            format!("#{:04} {sp_name}", partner.species_id),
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
    let total_dex = state.pokedex.lifetime_count();
    let balls = crate::game::shop::total_ball_count(&state.snapshot.inventory);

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
            Span::styled(
                format!("Lifetime Dex {caught}/{total_dex}"),
                Style::default().fg(SOFT_WHITE),
            ),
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

fn truncate_bar_text(s: &str, max_width: usize) -> String {
    let clean: String = s.chars().filter(|c| !c.is_control()).collect();
    if UnicodeWidthStr::width(clean.as_str()) <= max_width {
        return clean;
    }
    if max_width == 0 {
        return String::new();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let target = max_width - 1;
    let mut out = String::with_capacity(clean.len());
    let mut rest = clean.as_str();
    while let Some((cluster, next_rest)) = next_display_cluster(rest) {
        let prev_len = out.len();
        out.push_str(cluster);
        if UnicodeWidthStr::width(out.as_str()) > target {
            out.truncate(prev_len);
            break;
        }
        rest = next_rest;
    }
    while out.ends_with('\u{200D}') {
        out.pop();
    }
    out.push('…');
    out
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

    if inner.width == 0 || inner.height == 0 {
        return;
    }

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

    let max_w = inner.width as usize;
    let narrow = inner.width < 95;
    let hotkey = state.focus_hotkey_label.to_uppercase();
    let raw_hint = if state.hud_focused {
        if state.evolution_anim.is_some_and(|e| e.is_cancellable()) {
            "│ [b]Cancel [Esc]CLI".to_string()
        } else if narrow {
            "│ [c]Cat [p]Pet [e]Evo [b]Box [Esc]CLI".to_string()
        } else {
            "│ [c]Catch [p]Pet [e]Evo [b]Box [l]Lay [Esc]CLI".to_string()
        }
    } else {
        format!("│ [{hotkey}]HUD")
    };
    let hint_text = truncate_bar_text(&raw_hint, max_w);
    let hint_w = UnicodeWidthStr::width(hint_text.as_str());

    let raw_prefix = format!(
        " {}{} Lv.{} ",
        display_name,
        if partner.is_shiny { "★" } else { "" },
        partner.level
    );
    let prefix_budget = max_w.saturating_sub(hint_w);
    let prefix_text = truncate_bar_text(&raw_prefix, prefix_budget);
    let prefix_w = UnicodeWidthStr::width(prefix_text.as_str());

    // Priority-ordered alerts so animations, wild encounters, ready evolutions, and toasts
    // are preserved even on narrow 60–80 col terminals.
    let mut alerts: Vec<(String, Style)> = Vec::new();
    if let Some(ev) = state.evolution_anim {
        let (_, _, cap) = ev.current_frame();
        alerts.push((
            format!("│ {cap} "),
            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
        ));
    } else if let Some(anim) = state.catch_anim {
        let (_, cap, _) = anim.current_frame();
        alerts.push((
            format!("│ {cap} "),
            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
        ));
    }

    if state.catch_anim.is_none()
        && let Some(wild) = &state.snapshot.wild_encounter
    {
        let wname = state
            .pokedex
            .get(wild.species_id)
            .map(|s| s.name.as_str())
            .unwrap_or("Wild");
        let wshiny = if wild.is_shiny { "★" } else { "" };
        alerts.push((
            format!("│ WILD {wshiny}{wname}! "),
            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
        ));
    }

    if state.evolution_anim.is_none()
        && !all_ready_evolutions(partner, state.pokedex, &state.snapshot.inventory).is_empty()
    {
        alerts.push((
            "│ ↑ EVOLVE [e] ".to_string(),
            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
        ));
    }

    if let Some(toast) = state.toast {
        alerts.push((format!("│ {toast} "), Style::default().fg(GB_GOLD)));
    }

    let middle_budget = max_w.saturating_sub(prefix_w + hint_w);
    let mut fitted_alerts: Vec<Span<'static>> = Vec::new();
    let mut alerts_used_w = 0usize;
    for (text, style) in alerts {
        let rem = middle_budget.saturating_sub(alerts_used_w);
        if rem == 0 {
            break;
        }
        let w = UnicodeWidthStr::width(text.as_str());
        if w <= rem {
            alerts_used_w += w;
            fitted_alerts.push(Span::styled(text, style));
        } else if rem >= 6 {
            let trimmed = format!("{} ", truncate_bar_text(text.trim_end(), rem - 1));
            alerts_used_w += UnicodeWidthStr::width(trimmed.as_str());
            fitted_alerts.push(Span::styled(trimmed, style));
            break;
        } else {
            break;
        }
    }

    // Fill remaining space between prefix and alerts with EXP bar, mood, and meta strip,
    // compacting progressively when `inner.width < 95` so alerts and hotkey hints never clip.
    let mut spare_w = middle_budget.saturating_sub(alerts_used_w);
    let mut chrome_spans: Vec<Span<'static>> = Vec::new();

    let bar_len = if narrow { 5usize } else { 10usize };
    let filled = (ratio * bar_len as f64).round() as usize;
    let mood_text = format!(" {} ", state.mood.label());
    let mood_w = UnicodeWidthStr::width(mood_text.as_str());

    if spare_w >= bar_len + mood_w {
        chrome_spans.push(Span::styled(
            "━".repeat(filled),
            Style::default().fg(EXP_CYAN),
        ));
        chrome_spans.push(Span::styled(
            "─".repeat(bar_len - filled),
            Style::default().fg(MUTED),
        ));
        chrome_spans.push(Span::styled(mood_text, Style::default().fg(HP_GREEN)));
        spare_w -= bar_len + mood_w;
    } else if spare_w > bar_len {
        chrome_spans.push(Span::styled(
            "━".repeat(filled),
            Style::default().fg(EXP_CYAN),
        ));
        chrome_spans.push(Span::styled(
            "─".repeat(bar_len - filled),
            Style::default().fg(MUTED),
        ));
        chrome_spans.push(Span::raw(" "));
        spare_w -= bar_len + 1;
    } else if spare_w >= mood_w {
        chrome_spans.push(Span::styled(mood_text, Style::default().fg(HP_GREEN)));
        spare_w -= mood_w;
    }

    let full_meta = format!(
        "│ {}d │ {} │ Lifetime Dex {}/{} ",
        state.snapshot.profile.streak_days,
        format_price(state.snapshot.profile.pokecoins),
        state.snapshot.caught_species_count(),
        state.pokedex.lifetime_count()
    );
    let compact_meta = format!(
        "│ {}d │ {} ",
        state.snapshot.profile.streak_days,
        format_price(state.snapshot.profile.pokecoins)
    );
    let full_meta_w = UnicodeWidthStr::width(full_meta.as_str());
    let compact_meta_w = UnicodeWidthStr::width(compact_meta.as_str());
    if spare_w >= full_meta_w {
        chrome_spans.push(Span::styled(full_meta, Style::default().fg(MUTED)));
    } else if spare_w >= compact_meta_w {
        chrome_spans.push(Span::styled(compact_meta, Style::default().fg(MUTED)));
    }

    let mut spans = Vec::with_capacity(2 + chrome_spans.len() + fitted_alerts.len());
    if !prefix_text.is_empty() {
        spans.push(Span::styled(
            prefix_text,
            Style::default().fg(SOFT_WHITE).add_modifier(Modifier::BOLD),
        ));
    }
    spans.extend(chrome_spans);
    spans.extend(fitted_alerts);
    spans.push(Span::styled(hint_text, Style::default().fg(MUTED)));

    frame.render_widget(Paragraph::new(Line::from(spans)), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Store;
    use crate::db::models::WildEncounter;
    use crate::game::GameEngine;
    use crate::game::encounter::CatchOutcome;
    use crate::game::evolution::PendingEvolution;
    use chrono::Utc;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tempfile::TempDir;

    fn render_bar_to_string(width: u16, state: &HudRenderState<'_>) -> String {
        let backend = TestBackend::new(width, 3);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| render_bar(f, Rect::new(0, 0, width, 3), state))
            .unwrap();
        let buf = terminal.backend().buffer();
        // Middle row (y = 1) contains the bar content inside the border.
        let mut line = String::new();
        for x in 0..width {
            line.push_str(buf[(x, 1)].symbol());
        }
        line
    }

    #[test]
    fn h31_render_bar_uses_dynamic_focus_hotkey_and_preserves_alerts_on_narrow_terminals() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("save.db");
        let dex = Pokedex::load(&[1]).unwrap();
        let mut store = Store::open(&db, "Red").unwrap();
        GameEngine::choose_starter(&mut store, &dex, 25, None, 256).unwrap();
        let mut snap = store.load_snapshot().unwrap();
        snap.wild_encounter = Some(WildEncounter {
            encounter_id: 1,
            species_id: 150,
            level: 20,
            is_shiny: false,
            spawned_at: Utc::now().to_rfc3339(),
            source_reason: "test".to_string(),
        });

        let state = HudRenderState {
            snapshot: &snap,
            pokedex: &dex,
            mood: CompanionMood::Idle,
            hud_focused: false,
            audio_enabled: false,
            focus_hotkey_label: "alt+p",
            provider_name: "claude",
            toast: Some("Great turn!"),
            evolution_anim: None,
            catch_anim: None,
        };

        // 60-col terminal: custom hotkey + WILD alert must NOT be clipped!
        let row60 = render_bar_to_string(60, &state);
        assert!(
            row60.contains("[ALT+P]HUD"),
            "custom focus hotkey missing on 60-col bar: {row60:?}"
        );
        assert!(
            !row60.contains("[F2]HUD"),
            "hardcoded F2 must not appear when hotkey is alt+p: {row60:?}"
        );
        assert!(
            row60.contains("WILD Mewtwo!"),
            "WILD alert clipped on 60-col bar: {row60:?}"
        );

        // 80-col terminal: WILD alert, toast, and custom hotkey all fit cleanly.
        let row80 = render_bar_to_string(80, &state);
        assert!(row80.contains("WILD Mewtwo!"), "row80: {row80:?}");
        assert!(row80.contains("Great turn!"), "row80: {row80:?}");
        assert!(row80.contains("[ALT+P]HUD"), "row80: {row80:?}");
    }

    #[test]
    fn h31_render_bar_displays_evolution_and_catch_animation_captions() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("save.db");
        let dex = Pokedex::load(&[1]).unwrap();
        let mut store = Store::open(&db, "Red").unwrap();
        GameEngine::choose_starter(&mut store, &dex, 1, None, 256).unwrap();
        let snap = store.load_snapshot().unwrap();
        let partner = snap.active_partner.as_ref().unwrap();

        let evo_anim = EvolutionAnimation::new(
            PendingEvolution {
                pokemon_id: partner.id,
                from_species_id: 1,
                to_species_id: 2,
                consumed_item: None,
            },
            "Bulbasaur".to_string(),
            "Ivysaur".to_string(),
        );
        let evo_state = HudRenderState {
            snapshot: &snap,
            pokedex: &dex,
            mood: CompanionMood::Celebrating,
            hud_focused: false,
            audio_enabled: false,
            focus_hotkey_label: "ctrl+]",
            provider_name: "claude",
            toast: None,
            evolution_anim: Some(&evo_anim),
            catch_anim: None,
        };
        let evo_row = render_bar_to_string(70, &evo_state);
        assert!(
            evo_row.contains("Bulbasaur is evolving!"),
            "evolution animation caption missing from render_bar: {evo_row:?}"
        );
        assert!(
            evo_row.contains("[CTRL+]]HUD"),
            "hotkey missing during evolution animation: {evo_row:?}"
        );

        let catch_anim = CatchAnimation::new(
            CatchOutcome {
                caught: true,
                fled: false,
                shakes: 3,
                ball_key: "poke_ball".to_string(),
                species_id: 25,
                level: 5,
                is_shiny: false,
                bonus_exp: 25,
                pending_evolution: None,
            },
            "Pikachu".to_string(),
        );
        let catch_state = HudRenderState {
            snapshot: &snap,
            pokedex: &dex,
            mood: CompanionMood::Idle,
            hud_focused: false,
            audio_enabled: false,
            focus_hotkey_label: "f4",
            provider_name: "claude",
            toast: None,
            evolution_anim: None,
            catch_anim: Some(&catch_anim),
        };
        let catch_row = render_bar_to_string(64, &catch_state);
        assert!(
            catch_row.contains("Wobble"),
            "catch animation caption missing from render_bar: {catch_row:?}"
        );
        assert!(
            catch_row.contains("[F4]HUD"),
            "hotkey missing during catch animation: {catch_row:?}"
        );
    }

    #[test]
    fn h31_render_bar_preserves_hotkey_with_vs16_and_zwj_emoji_toasts_on_60_col_bar() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("save.db");
        let dex = Pokedex::load(&[1]).unwrap();
        let mut store = Store::open(&db, "Red").unwrap();
        GameEngine::choose_starter(&mut store, &dex, 25, Some("Pika".to_string()), 256).unwrap();
        let snap = store.load_snapshot().unwrap();

        // Exact Challenger Shard 2 reproducer: 25 VS16 hearts (`\u{2764}\u{FE0F}`) on a 60-col bar.
        let heart_toast = "❤️".repeat(25);
        assert!(UnicodeWidthStr::width(truncate_bar_text(&heart_toast, 15).as_str()) <= 15);
        let heart_state = HudRenderState {
            snapshot: &snap,
            pokedex: &dex,
            mood: CompanionMood::Idle,
            hud_focused: false,
            audio_enabled: false,
            focus_hotkey_label: "alt+p",
            provider_name: "claude",
            toast: Some(&heart_toast),
            evolution_anim: None,
            catch_anim: None,
        };
        let row60 = render_bar_to_string(60, &heart_state);
        assert!(
            row60.contains("│ [ALT+P]HUD"),
            "VS16 emoji toast overflowed and clipped [ALT+P]HUD on 60-col bar: {row60:?}"
        );

        // Also verify ZWJ family emoji toast never splits mid-ZWJ or clips the hotkey hint.
        let zwj_toast = "👨‍👩‍👧‍👦".repeat(25);
        let trunc_zwj = truncate_bar_text(&zwj_toast, 15);
        assert!(UnicodeWidthStr::width(trunc_zwj.as_str()) <= 15);
        assert!(!trunc_zwj.contains("\u{200D}…"));
        let zwj_state = HudRenderState {
            toast: Some(&zwj_toast),
            ..heart_state
        };
        let zwj_row60 = render_bar_to_string(60, &zwj_state);
        assert!(
            zwj_row60.contains("│ [ALT+P]HUD"),
            "ZWJ emoji toast clipped [ALT+P]HUD on 60-col bar: {zwj_row60:?}"
        );
    }
}
