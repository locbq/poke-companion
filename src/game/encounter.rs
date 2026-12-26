use crate::data::Pokedex;
use crate::data::species::Species;
use crate::db::models::WildEncounter;
use crate::db::now_iso;
use crate::game::evolution::PendingEvolution;
use crate::game::shop::ball_catch_multiplier;
use chrono::{DateTime, Utc};
use rand::Rng;

/// Standard unattended wild encounter lifetime (8 minutes).
pub const WILD_TIMEOUT_NORMAL_SECS: i64 = 8 * 60;
/// Extended unattended wild encounter lifetime for Shiny or Legendary species (16 minutes).
pub const WILD_TIMEOUT_SPECIAL_SECS: i64 = 16 * 60;
/// Maximum grace buffer while an active ball throw finishes settling at `0:00`.
pub const THROW_RESULT_GRACE_SECS: i64 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RarityTier {
    Common,
    Uncommon,
    Rare,
    VeryRare,
    Legendary,
}

#[derive(Debug, Clone)]
pub struct CatchOutcome {
    pub caught: bool,
    pub fled: bool,
    pub shakes: u8,
    pub ball_key: String,
    pub species_id: u16,
    #[allow(dead_code)]
    pub level: u8,
    pub is_shiny: bool,
    pub bonus_exp: u64,
    pub pending_evolution: Option<PendingEvolution>,
}

/// Classifies a species into an explicit wild rarity tier from its canonical `catch_rate`
/// and legendary flag.
pub fn species_rarity(sp: &Species) -> RarityTier {
    if sp.is_legendary {
        RarityTier::Legendary
    } else if sp.catch_rate >= 200 {
        RarityTier::Common
    } else if sp.catch_rate >= 120 {
        RarityTier::Uncommon
    } else if sp.catch_rate >= 60 {
        RarityTier::Rare
    } else {
        RarityTier::VeryRare
    }
}

/// Relative spawn weight within a rarity tier so base forms appear more frequently than
/// already-evolved wild Pokemon.
pub fn stage_spawn_weight(sp: &Species) -> f64 {
    if sp.first_stage {
        1.0
    } else if !sp.evolutions.is_empty() {
        0.45
    } else {
        0.20
    }
}

/// Returns the idle flee timeout (in seconds) for a wild encounter:
/// 16 minutes for Shinies & Legendaries, 8 minutes for all other wild Pokemon.
pub fn wild_timeout_secs(wild: &WildEncounter, pokedex: &Pokedex) -> i64 {
    let is_legendary = pokedex
        .get(wild.species_id)
        .is_some_and(|s| s.is_legendary);
    if wild.is_shiny || is_legendary {
        WILD_TIMEOUT_SPECIAL_SECS
    } else {
        WILD_TIMEOUT_NORMAL_SECS
    }
}

/// Remaining seconds before `wild` flees at `now` (may be `<= 0` once expired).
pub fn wild_remaining_secs_at(
    wild: &WildEncounter,
    pokedex: &Pokedex,
    now: DateTime<Utc>,
) -> Option<i64> {
    let spawned = DateTime::parse_from_rfc3339(&wild.spawned_at)
        .ok()?
        .with_timezone(&Utc);
    let elapsed = now.signed_duration_since(spawned).num_seconds();
    Some(wild_timeout_secs(wild, pokedex) - elapsed)
}

/// Remaining seconds before `wild` flees relative to `Utc::now()`.
pub fn wild_remaining_secs(wild: &WildEncounter, pokedex: &Pokedex) -> Option<i64> {
    wild_remaining_secs_at(wild, pokedex, Utc::now())
}

/// Formats remaining encounter seconds as `"6m 42s"` or `"42s"`.
pub fn format_countdown(remaining_secs: i64) -> String {
    let secs = remaining_secs.max(0);
    let m = secs / 60;
    let s = secs % 60;
    if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

fn pick_weighted<'a>(pool: &[&'a Species], rng: &mut impl Rng) -> Option<&'a Species> {
    if pool.is_empty() {
        return None;
    }
    let total: f64 = pool.iter().map(|s| stage_spawn_weight(s)).sum();
    if total <= 0.0 {
        return Some(pool[rng.gen_range(0..pool.len())]);
    }
    let mut target = rng.gen_range(0.0..total);
    for &sp in pool {
        let w = stage_spawn_weight(sp);
        if target < w {
            return Some(sp);
        }
        target -= w;
    }
    pool.last().copied()
}

/// Spawns a wild Pokemon using explicit rarity tiers (Common 45%, Uncommon 30%, Rare 17%,
/// Very Rare 5%, Legendary 3% once unlocked), with evolution-stage weighting inside each tier
/// and canonical Shiny odds.
pub fn roll_wild_encounter(
    pokedex: &Pokedex,
    partner_level: u8,
    caught_species_count: usize,
    shiny_odds_denom: u32,
    reason: &str,
    rng: &mut impl Rng,
) -> Option<WildEncounter> {
    let allow_legendary = partner_level >= 25 || caught_species_count >= 15;
    let legendaries: Vec<&Species> = pokedex
        .all()
        .into_iter()
        .filter(|s| s.is_legendary)
        .collect();
    let can_roll_legendary = allow_legendary && !legendaries.is_empty();

    let roll: u8 = rng.gen_range(0..100);
    let tier = if can_roll_legendary {
        match roll {
            0..=2 => RarityTier::Legendary,   // 3%
            3..=47 => RarityTier::Common,     // 45%
            48..=77 => RarityTier::Uncommon,  // 30%
            78..=94 => RarityTier::Rare,      // 17%
            _ => RarityTier::VeryRare,        // 5%
        }
    } else {
        match roll {
            0..=47 => RarityTier::Common,     // 48%
            48..=77 => RarityTier::Uncommon,  // 30%
            78..=94 => RarityTier::Rare,      // 17%
            _ => RarityTier::VeryRare,        // 5%
        }
    };

    let species = if tier == RarityTier::Legendary {
        legendaries[rng.gen_range(0..legendaries.len())]
    } else {
        let base_pool: Vec<&Species> = pokedex
            .wild_pool(false)
            .into_iter()
            .filter(|s| partner_level >= 14 || s.first_stage)
            .collect();
        let tier_pool: Vec<&Species> = base_pool
            .iter()
            .copied()
            .filter(|s| species_rarity(s) == tier)
            .collect();

        if !tier_pool.is_empty() {
            pick_weighted(&tier_pool, rng)?
        } else if !base_pool.is_empty() {
            pick_weighted(&base_pool, rng)?
        } else {
            let fallback = pokedex.wild_pool(false);
            pick_weighted(&fallback, rng)?
        }
    };

    let min_lvl = partner_level.saturating_sub(3).max(2);
    let max_lvl = (partner_level + 2).min(95).max(min_lvl);
    let level = rng.gen_range(min_lvl..=max_lvl);
    let denom = shiny_odds_denom.max(1);
    let is_shiny = rng.gen_range(0..denom) == 0;

    Some(WildEncounter {
        encounter_id: 0,
        species_id: species.id,
        level,
        is_shiny,
        spawned_at: now_iso(),
        source_reason: reason.to_string(),
    })
}

/// Evaluates throwing a ball at a wild encounter (mainline-style: never flees on missed throws;
/// wild Pokemon only flee when the idle encounter timer expires or the trainer clicks Run).
pub fn evaluate_catch_attempt(
    encounter: &WildEncounter,
    catch_rate: u8,
    ball_key: &str,
    rng: &mut impl Rng,
) -> CatchOutcome {
    let mult = ball_catch_multiplier(ball_key);
    // Friendly, exciting probability curve derived from canonical catch_rate (3..=255)
    let base_prob = ((catch_rate as f64 + 18.0) / 273.0).powf(0.65);
    let prob = (base_prob * mult * 0.78).clamp(0.14, 0.96);

    let caught = rng.gen_range(0.0..1.0) < prob;
    let shakes = if caught { 3 } else { rng.gen_range(1..=2) };

    CatchOutcome {
        caught,
        fled: false,
        shakes,
        ball_key: ball_key.to_string(),
        species_id: encounter.species_id,
        level: encounter.level,
        is_shiny: encounter.is_shiny,
        bonus_exp: if caught { 25 } else { 0 },
        pending_evolution: None,
    }
}
