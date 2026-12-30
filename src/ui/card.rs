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
            "Pokedex : {}/{} caught lifetime ({} seen, ★{} shiny)",
            snap.caught_species_count(),
            pokedex.lifetime_count(),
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

fn is_regional_indicator(c: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
}

fn is_emoji_modifier(c: char) -> bool {
    ('\u{1F3FB}'..='\u{1F3FF}').contains(&c)
}

fn is_cluster_extender(c: char) -> bool {
    is_emoji_modifier(c)
        || matches!(
            c,
            '\u{FE00}'..='\u{FE0F}'
                | '\u{E0100}'..='\u{E01EF}'
                | '\u{20E3}'
                | '\u{E0020}'..='\u{E007F}'
        )
        || unicode_width::UnicodeWidthChar::width(c) == Some(0)
}

/// Splits the next visual grapheme/emoji cluster from `s`, keeping combining marks,
/// variation selectors (`\u{FE0E}`/`\u{FE0F}`), skin-tone modifiers (`\u{1F3FB}..=\u{1F3FF}`),
/// regional-indicator flag pairs, keycaps, and ZWJ chains (`\u{200D}`) intact.
pub(crate) fn next_display_cluster(s: &str) -> Option<(&str, &str)> {
    let mut iter = s.char_indices().peekable();
    let (_, first) = iter.next()?;
    let mut end = first.len_utf8();

    if is_regional_indicator(first)
        && let Some(&(_, next_ch)) = iter.peek()
        && is_regional_indicator(next_ch)
    {
        iter.next();
        end += next_ch.len_utf8();
    }

    loop {
        match iter.peek().copied() {
            Some((_, '\u{200D}')) => {
                iter.next();
                end += '\u{200D}'.len_utf8();
                if let Some((_, joined)) = iter.next() {
                    end += joined.len_utf8();
                    if is_regional_indicator(joined)
                        && let Some(&(_, next_ch)) = iter.peek()
                        && is_regional_indicator(next_ch)
                    {
                        iter.next();
                        end += next_ch.len_utf8();
                    }
                }
            }
            Some((_, ch)) if is_cluster_extender(ch) => {
                iter.next();
                end += ch.len_utf8();
            }
            _ => break,
        }
    }

    Some((&s[..end], &s[end..]))
}

fn is_escape_lead(c: char) -> bool {
    matches!(
        c,
        '\x1b' | '\u{0090}' | '\u{0098}' | '\u{009B}' | '\u{009D}' | '\u{009E}' | '\u{009F}'
    )
}

/// Consumes a complete terminal escape sequence (CSI, OSC, DCS/APC/PM/SOS, nF, or 2-byte ESC)
/// starting at `lead`. Returns `(sequence, is_csi)`.
fn consume_escape_sequence(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    lead: char,
) -> (String, bool) {
    let mut seq = String::new();
    seq.push(lead);
    if lead == '\x1b' {
        match chars.peek().copied() {
            // CSI: ESC [ ... final byte 0x40..=0x7E
            Some('[') => {
                if let Some(ch) = chars.next() {
                    seq.push(ch);
                }
                for ch in chars.by_ref() {
                    seq.push(ch);
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
                return (seq, true);
            }
            // OSC: ESC ] ... BEL (\x07) or ST (ESC \)
            Some(']') => {
                if let Some(ch) = chars.next() {
                    seq.push(ch);
                }
                while let Some(ch) = chars.next() {
                    seq.push(ch);
                    if ch == '\x07' {
                        break;
                    }
                    if ch == '\x1b' && chars.peek() == Some(&'\\') {
                        if let Some(bs) = chars.next() {
                            seq.push(bs);
                        }
                        break;
                    }
                }
            }
            // DCS (P), SOS (X), PM (^), APC (_): ESC <ch> ... ST (ESC \) or BEL
            Some('P' | 'X' | '^' | '_') => {
                if let Some(ch) = chars.next() {
                    seq.push(ch);
                }
                while let Some(ch) = chars.next() {
                    seq.push(ch);
                    if ch == '\x07' {
                        break;
                    }
                    if ch == '\x1b' && chars.peek() == Some(&'\\') {
                        if let Some(bs) = chars.next() {
                            seq.push(bs);
                        }
                        break;
                    }
                }
            }
            // nF escape sequences: ESC <0x20..=0x2F>+ <0x30..=0x7E>
            Some(ch) if (' '..='/').contains(&ch) => {
                while let Some(&next_ch) = chars.peek() {
                    if let Some(consumed) = chars.next() {
                        seq.push(consumed);
                    }
                    if ('0'..='~').contains(&next_ch) {
                        break;
                    }
                }
            }
            // 2-byte ESC sequences: ESC <0x30..=0x7E>
            Some(ch) if ('0'..='~').contains(&ch) => {
                if let Some(consumed) = chars.next() {
                    seq.push(consumed);
                }
            }
            _ => {}
        }
    } else if lead == '\u{009B}' {
        // 8-bit CSI
        for ch in chars.by_ref() {
            seq.push(ch);
            if ('@'..='~').contains(&ch) {
                break;
            }
        }
    } else if matches!(
        lead,
        '\u{0090}' | '\u{0098}' | '\u{009D}' | '\u{009E}' | '\u{009F}'
    ) {
        // 8-bit DCS / SOS / OSC / PM / APC
        while let Some(ch) = chars.next() {
            seq.push(ch);
            if ch == '\u{009C}' || ch == '\x07' {
                break;
            }
            if ch == '\x1b' && chars.peek() == Some(&'\\') {
                if let Some(bs) = chars.next() {
                    seq.push(bs);
                }
                break;
            }
        }
    }
    (seq, false)
}

fn sanitize_user_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if is_escape_lead(c) {
            let _ = consume_escape_sequence(&mut chars, c);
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
    let plain = sanitize_user_text(s);
    unicode_width::UnicodeWidthStr::width(plain.as_str())
}

enum AnsiPart {
    Csi(String),
    Text(String),
}

fn split_ansi_parts(s: &str) -> Vec<AnsiPart> {
    let mut parts: Vec<AnsiPart> = Vec::new();
    let mut cur_text = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if is_escape_lead(c) {
            let (seq, is_csi) = consume_escape_sequence(&mut chars, c);
            if is_csi {
                if !cur_text.is_empty() {
                    parts.push(AnsiPart::Text(std::mem::take(&mut cur_text)));
                }
                parts.push(AnsiPart::Csi(seq));
            }
            continue;
        }
        if c.is_control() {
            continue;
        }
        cur_text.push(c);
    }
    if !cur_text.is_empty() {
        parts.push(AnsiPart::Text(cur_text));
    }
    parts
}

fn truncate_ansi_to_width(s: &str, max_width: usize) -> String {
    if visible_width(s) <= max_width {
        return s.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let target = max_width - 1;
    let mut out = String::with_capacity(s.len());
    let mut plain_acc = String::with_capacity(s.len());
    let mut saw_ansi = false;

    'outer: for part in split_ansi_parts(s) {
        match part {
            AnsiPart::Csi(seq) => {
                saw_ansi = true;
                out.push_str(&seq);
            }
            AnsiPart::Text(seg) => {
                let mut rest = seg.as_str();
                while let Some((cluster, next_rest)) = next_display_cluster(rest) {
                    let prev_len = plain_acc.len();
                    plain_acc.push_str(cluster);
                    if unicode_width::UnicodeWidthStr::width(plain_acc.as_str()) > target {
                        plain_acc.truncate(prev_len);
                        break 'outer;
                    }
                    out.push_str(cluster);
                    rest = next_rest;
                }
            }
        }
    }

    // Never leave a dangling ZWJ immediately before the ellipsis.
    while out.ends_with('\u{200D}') {
        out.pop();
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

    #[test]
    fn m9_trainer_card_aligns_zwj_vs16_emojis_and_strips_osc_dcs_apc_escapes() {
        use unicode_width::UnicodeWidthStr;

        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("save.db");
        let dex = Pokedex::load(&[1]).unwrap();
        let cfg = AppConfig::default();
        let mut store = Store::open(&db, "Red").unwrap();
        GameEngine::choose_starter(&mut store, &dex, 25, None, 256).unwrap();

        let assert_str_width_aligned = |card: &str| {
            let lines: Vec<&str> = card.lines().collect();
            assert_eq!(lines.len(), 14);
            let expected = UnicodeWidthStr::width(sanitize_user_text(lines[0]).as_str());
            for (idx, line) in lines.iter().enumerate() {
                let plain = sanitize_user_text(line);
                let w = UnicodeWidthStr::width(plain.as_str());
                assert_eq!(
                    w, expected,
                    "row {idx} misaligned under UnicodeWidthStr::width ({w} != {expected}): {plain:?}"
                );
            }
        };

        // 1. Exact Challenger Shard 2 ZWJ & VS16 emoji reproducers.
        for sample in [
            "👨‍👩‍👧‍👦".to_string(),
            "👩‍💻".to_string(),
            "❤️❤️❤️❤️❤️".to_string(),
            "👨‍👩‍👧‍👦".repeat(30),
            "👨‍👩‍👧‍👦".repeat(60),
            "❤️".repeat(60),
        ] {
            let mut snap = store.load_snapshot().unwrap();
            snap.profile.name = sample.clone();
            if let Some(ref mut partner) = snap.active_partner {
                partner.nickname = Some(sample.clone());
            }
            let card = render_trainer_card_ansi(&snap, &dex, &cfg);
            assert_str_width_aligned(&card);
            assert!(
                !card.contains("\u{200D}…"),
                "truncation must never leave a dangling ZWJ before ellipsis: {card:?}"
            );
        }

        // 2. OSC, DCS, APC, PM, SOS, and 2-byte ESC payloads must never leak into the card.
        let mut snap = store.load_snapshot().unwrap();
        snap.profile.name = concat!(
            "\x1b]0;PWNED_BEL\x07",
            "\x1b]2;PWNED_ST\x1b\\",
            "\x1bPDCS_PAYLOAD\x1b\\",
            "\x1b_APC_PAYLOAD\x1b\\",
            "\x1b^PM_PAYLOAD\x1b\\",
            "\x1bXSOS_PAYLOAD\x1b\\",
            "\x1b(B",
            "Ash"
        )
        .to_string();
        if let Some(ref mut partner) = snap.active_partner {
            partner.nickname = Some("\x1b]0;NICK_PWN\x07Sparky\x1b_G=1\x1b\\".to_string());
        }
        let card = render_trainer_card_ansi(&snap, &dex, &cfg);
        assert_str_width_aligned(&card);
        for forbidden in [
            "PWNED_BEL",
            "PWNED_ST",
            "DCS_PAYLOAD",
            "APC_PAYLOAD",
            "PM_PAYLOAD",
            "SOS_PAYLOAD",
            "NICK_PWN",
            "G=1",
        ] {
            assert!(
                !card.contains(forbidden),
                "escape payload {forbidden:?} leaked into Trainer Card: {card:?}"
            );
        }
        assert!(card.contains("TRAINER : Ash"));
        assert!(card.contains("Sparky"));
    }
}
