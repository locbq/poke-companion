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

    let trainer_name = sanitize_user_text(&p.name);

    let (partner_line, type_line, level_line, exp_line) = if let Some(partner) = &snap.active_partner
    {
        let sp = pokedex.get(partner.species_id);
        let sp_name = sp.map(|s| s.name.as_str()).unwrap_or("Pokemon");
        let disp = sanitize_user_text(partner.display_name(sp_name));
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
            format!("Partner : #{:04} {disp} ({sp_name}){shiny}", partner.species_id),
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
        format!("\x1b[1;33mTRAINER : {trainer_name}\x1b[0m"),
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

    let title = "★ POKE TRAINER CARD ★";
    let inner_w = rows
        .iter()
        .map(|r| visible_width(r))
        .chain(std::iter::once(visible_width(title)))
        .max()
        .unwrap_or(58)
        .clamp(58, 96);

    let mut out = String::new();
    out.push_str(&format!("\x1b[1;31m╭{}╮\x1b[0m\n", "─".repeat(inner_w + 2)));
    let t_pad = inner_w.saturating_sub(visible_width(title));
    out.push_str(&format!(
        "\x1b[1;31m│\x1b[0m \x1b[1;33m{title}\x1b[0m{} \x1b[1;31m│\x1b[0m\n",
        " ".repeat(t_pad)
    ));
    out.push_str(&format!("\x1b[1;31m├{}┤\x1b[0m\n", "─".repeat(inner_w + 2)));

    for line in rows {
        let fitted = truncate_ansi_to_width(&line, inner_w);
        let vis = visible_width(&fitted);
        let pad = inner_w.saturating_sub(vis);
        out.push_str(&format!(
            "\x1b[1;31m│\x1b[0m {fitted}{} \x1b[1;31m│\x1b[0m\n",
            " ".repeat(pad)
        ));
    }

    out.push_str(&format!("\x1b[1;31m╰{}╯\x1b[0m\n", "─".repeat(inner_w + 2)));
    out
}

fn sanitize_user_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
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
        if c.is_control() {
            continue;
        }
        out.push(c);
    }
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
        if c.is_control() {
            continue;
        }
        width += unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
    }
    width
}

fn truncate_ansi_to_width(s: &str, max_width: usize) -> String {
    if visible_width(s) <= max_width {
        return s.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    let target = max_width.saturating_sub(1);
    let mut out = String::with_capacity(s.len());
    let mut width = 0usize;
    let mut saw_ansi = false;
    let mut chars = s.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                saw_ansi = true;
                out.push(c);
                if let Some(bracket) = chars.next() {
                    out.push(bracket);
                }
                for ch in chars.by_ref() {
                    out.push(ch);
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
            }
            continue;
        }
        if c.is_control() {
            continue;
        }
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if w == 0 {
            if width <= target && !out.is_empty() {
                out.push(c);
            }
            continue;
        }
        if width + w > target {
            break;
        }
        out.push(c);
        width += w;
    }

    out.push('…');
    if saw_ansi {
        out.push_str("\x1b[0m");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Store;
    use crate::game::GameEngine;
    use tempfile::TempDir;

    fn assert_card_borders_aligned(card: &str) -> usize {
        let lines: Vec<&str> = card.lines().collect();
        assert!(lines.len() >= 13, "expected full trainer card rows, got {}", lines.len());
        let expected_w = visible_width(lines[0]);
        for (idx, line) in lines.iter().enumerate() {
            let w = visible_width(line);
            assert_eq!(
                w, expected_w,
                "row {idx} misaligned ({w} != {expected_w}): {line:?}"
            );
        }
        expected_w
    }

    #[test]
    fn m9_trainer_card_expands_for_long_names_and_truncates_over_96_cols() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("save.db");
        let dex = Pokedex::load(&[1]).unwrap();
        let cfg = AppConfig::default();
        let mut store = Store::open(&db, "Red").unwrap();
        GameEngine::choose_starter(&mut store, &dex, 4, None, 256).unwrap();

        // 1. Mid-length name expands beyond 58 cols (<= 96) with aligned borders.
        let mut snap = store.load_snapshot().unwrap();
        snap.profile.name = "A".repeat(65);
        let card = render_trainer_card_ansi(&snap, &dex, &cfg);
        let w = assert_card_borders_aligned(&card);
        assert!(
            w > 62 && w <= 100,
            "expected dynamic inner width in (58..=96) -> total (62..=100), got {w}"
        );

        // 2. Pathological 140-char name clamps at inner_w = 96 (total 100) and truncates with ellipsis.
        snap.profile.name = "Z".repeat(140);
        let long_card = render_trainer_card_ansi(&snap, &dex, &cfg);
        let long_w = assert_card_borders_aligned(&long_card);
        assert_eq!(long_w, 96 + 4);
        assert!(long_card.contains('…'));
    }

    #[test]
    fn m9_trainer_card_handles_zero_width_combining_and_control_chars() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("save.db");
        let dex = Pokedex::load(&[1]).unwrap();
        let cfg = AppConfig::default();
        let mut store = Store::open(&db, "Red").unwrap();
        GameEngine::choose_starter(&mut store, &dex, 25, None, 256).unwrap();

        // Combining acute accent + NFD Vietnamese + CJK + embedded control & ANSI sequences.
        assert_eq!(visible_width("e\u{0301}"), 1);
        assert_eq!(visible_width("a\x00\x07\nb"), 2);
        assert_eq!(visible_width("\x1b[1;33mピカ\x1b[0m"), 4);

        let mut snap = store.load_snapshot().unwrap();
        snap.profile.name = "Poke\u{0301}mon\n\r\t\x07\x1b[31mTrainer".to_string();
        if let Some(ref mut partner) = snap.active_partner {
            partner.nickname = Some("ピカ\u{0301}チュウ\x00\n★".to_string());
        }

        let card = render_trainer_card_ansi(&snap, &dex, &cfg);
        // Must have exact expected line count (no injected newlines) and aligned borders.
        assert_eq!(card.lines().count(), 14);
        assert_card_borders_aligned(&card);
    }
}
