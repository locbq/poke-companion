use crate::config::AppConfig;
use crate::data::Pokedex;
use crate::db::models::TrainerSnapshot;
use crate::game::shop::format_price;
use crate::game::{exp_progress_in_level, streak_multiplier};

/// Renders a clean, sprite-free ANSI Trainer Card for terminal stdout (`poke card`).
pub fn render_trainer_card_ansi(
    snap: &TrainerSnapshot,
    pokedex: &Pokedex,
    config: &AppConfig,
) -> String {
    let p = &snap.profile;

    let (partner_line, type_line, level_line, exp_line) = if let Some(partner) = &snap.active_partner
    {
        let sp = pokedex.get(partner.species_id);
        let sp_name = sp.map(|s| s.name.as_str()).unwrap_or("Pokemon");
        let disp = partner.display_name(sp_name);
        let shiny = if partner.is_shiny { " ★ SHINY" } else { "" };
        let types_str = sp
            .map(|s| {
                s.types
                    .iter()
                    .map(|t| t.label())
                    .collect::<Vec<_>>()
                    .join(" / ")
            })
            .unwrap_or_else(|| "NORMAL".to_string());
        let (into, span) = exp_progress_in_level(partner);
        let pct = ((into as f64 / span.max(1) as f64) * 100.0).round() as usize;
        let filled = (pct * 20 / 100).min(20);
        let bar = format!(
            "\x1b[36m{}\x1b[90m{}\x1b[0m",
            "━".repeat(filled),
            "─".repeat(20 - filled)
        );
        let hearts_filled = ((partner.friendship as usize) / 51).clamp(1, 5);
        let hearts = format!(
            "\x1b[35m{}{}\x1b[0m",
            "♥".repeat(hearts_filled),
            "♡".repeat(5 - hearts_filled)
        );
        (
            format!("Partner : #{:03} {disp} ({sp_name}){shiny}", partner.species_id),
            format!("Type    : {types_str}   Friendship: {hearts}"),
            format!("Level   : \x1b[1;33mLv.{}\x1b[0m", partner.level),
            format!("EXP     : [{bar}] {into}/{span} ({pct}%)"),
        )
    } else {
        (
            "Partner : None yet (run `poke` to pick a starter!)".to_string(),
            "Type    : -".to_string(),
            "Level   : -".to_string(),
            "EXP     : -".to_string(),
        )
    };

    let rows = vec![
        format!("\x1b[1;33mTRAINER : {}\x1b[0m", p.name),
        partner_line,
        type_line,
        level_line,
        exp_line,
        format!(
            "Pokedex : {}/{} caught ({} seen, ★{} shiny)",
            snap.caught_species_count(),
            pokedex.count(),
            snap.seen_species_count(),
            snap.shiny_species_count()
        ),
        format!(
            "Box     : {} Pokemon   PokeCoins: \x1b[1;33m{}\x1b[0m",
            snap.box_pokemon.len(),
            format_price(p.pokecoins)
        ),
        format!(
            "Streak  : {} days (best {}d, {:.2}x XP)",
            p.streak_days,
            p.best_streak,
            streak_multiplier(p.streak_days)
        ),
        format!(
            "Coding  : {} tasks  •  {} git commits",
            p.total_tasks, p.total_commits
        ),
        format!(
            "TotalXP : {} XP  •  Pacing: {}",
            p.total_exp_earned,
            config.gameplay.pacing.label()
        ),
    ];

    let inner_w = 58usize;
    let mut out = String::new();
    out.push_str(&format!("\x1b[1;31m╭{}╮\x1b[0m\n", "─".repeat(inner_w + 2)));
    let title = "★ POKE TRAINER CARD ★";
    let t_pad = inner_w.saturating_sub(visible_width(title));
    out.push_str(&format!(
        "\x1b[1;31m│\x1b[0m \x1b[1;33m{title}\x1b[0m{} \x1b[1;31m│\x1b[0m\n",
        " ".repeat(t_pad)
    ));
    out.push_str(&format!("\x1b[1;31m├{}┤\x1b[0m\n", "─".repeat(inner_w + 2)));

    for line in rows {
        let vis = visible_width(&line);
        let pad = inner_w.saturating_sub(vis);
        out.push_str(&format!(
            "\x1b[1;31m│\x1b[0m {line}{} \x1b[1;31m│\x1b[0m\n",
            " ".repeat(pad)
        ));
    }

    out.push_str(&format!("\x1b[1;31m╰{}╯\x1b[0m\n", "─".repeat(inner_w + 2)));
    out
}

fn visible_width(s: &str) -> usize {
    let mut width = 0usize;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for ch in chars.by_ref() {
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
            }
            continue;
        }
        width += unicode_width::UnicodeWidthChar::width(c).unwrap_or(1);
    }
    width
}
