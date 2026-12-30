use crate::data::Pokedex;
use crate::data::species::{PokemonType, Species};
use crate::db::models::{CaughtPokemon, WildEncounter};
use crate::db::now_iso;
use crate::game::evolution::PendingEvolution;
use crate::game::shop::ball_catch_multiplier;
use chrono::{DateTime, Local, Timelike, Utc};
use rand::{Rng, RngExt};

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
        return Some(pool[rng.random_range(0..pool.len())]);
    }
    let mut target = rng.random_range(0.0..total);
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

    let roll: u8 = rng.random_range(0..100);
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
        legendaries[rng.random_range(0..legendaries.len())]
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
    let level = rng.random_range(min_lvl..=max_lvl);
    let denom = shiny_odds_denom.max(1);
    let is_shiny = rng.random_range(0..denom) == 0;

    Some(WildEncounter {
        encounter_id: 0,
        species_id: species.id,
        level,
        is_shiny,
        spawned_at: now_iso(),
        source_reason: reason.to_string(),
    })
}

/// Snapshot of encounter conditions used to compute situational Poké Ball catch bonuses
/// (shared by both the catch engine and live UI tooltips/Ball Picker).
#[derive(Debug, Clone)]
pub struct CatchContext<'a> {
    pub species: &'a Species,
    pub wild: &'a WildEncounter,
    pub partner_level: Option<u8>,
    pub partner_types: Vec<PokemonType>,
    pub species_already_caught: bool,
    pub is_night: bool,
    pub elapsed_secs: i64,
    pub total_timeout_secs: i64,
    pub moon_stone_family: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BallCatchBonus {
    pub multiplier: f64,
    pub guaranteed: bool,
    pub bonus_active: bool,
    pub reason: String,
}

pub fn is_moon_stone_family(species_id: u16, pokedex: &Pokedex) -> bool {
    let Some(sp) = pokedex.get(species_id) else {
        return false;
    };
    let uses_moon = |s: &Species| {
        s.evolutions
            .iter()
            .any(|r| r.item.as_deref() == Some("moon_stone"))
    };
    if uses_moon(sp) {
        return true;
    }
    let mut pre = sp.evolves_from;
    for _ in 0..3 {
        let Some(pid) = pre else {
            break;
        };
        let Some(psp) = pokedex.get(pid) else {
            break;
        };
        if uses_moon(psp) {
            return true;
        }
        pre = psp.evolves_from;
    }
    for rule in &sp.evolutions {
        if let Some(child) = pokedex.get(rule.to)
            && uses_moon(child)
        {
            return true;
        }
    }
    false
}

pub fn build_catch_context_at<'a>(
    wild: &'a WildEncounter,
    pokedex: &'a Pokedex,
    partner: Option<&CaughtPokemon>,
    species_already_caught: bool,
    now_utc: DateTime<Utc>,
    local_hour: u32,
) -> Option<CatchContext<'a>> {
    let species = pokedex.get(wild.species_id)?;
    let total_timeout_secs = wild_timeout_secs(wild, pokedex);
    let elapsed_secs = DateTime::parse_from_rfc3339(&wild.spawned_at)
        .ok()
        .map(|s| now_utc.signed_duration_since(s.with_timezone(&Utc)).num_seconds())
        .unwrap_or(0)
        .max(0);
    let partner_level = partner.map(|p| p.level);
    let partner_types = partner
        .and_then(|p| pokedex.get(p.species_id))
        .map(|s| s.types.clone())
        .unwrap_or_default();
    let is_night = !(6..20).contains(&local_hour);
    let moon_stone_family = is_moon_stone_family(species.id, pokedex);

    Some(CatchContext {
        species,
        wild,
        partner_level,
        partner_types,
        species_already_caught,
        is_night,
        elapsed_secs,
        total_timeout_secs,
        moon_stone_family,
    })
}

pub fn build_catch_context_now<'a>(
    wild: &'a WildEncounter,
    pokedex: &'a Pokedex,
    partner: Option<&CaughtPokemon>,
    species_already_caught: bool,
) -> Option<CatchContext<'a>> {
    build_catch_context_at(
        wild,
        pokedex,
        partner,
        species_already_caught,
        Utc::now(),
        Local::now().hour(),
    )
}

/// Computes the exact live catch multiplier, Master Ball guarantee flag, and human-readable
/// bonus summary for `ball_key` against the encounter in `ctx`.
pub fn effective_ball_catch_bonus(ball_key: &str, ctx: &CatchContext<'_>) -> BallCatchBonus {
    let has_type = |t: PokemonType| ctx.species.types.contains(&t);
    match ball_key {
        "master_ball" => BallCatchBonus {
            multiplier: 255.0,
            guaranteed: true,
            bonus_active: true,
            reason: "100% guaranteed catch!".to_string(),
        },
        "poke_ball" => BallCatchBonus {
            multiplier: 1.0,
            guaranteed: false,
            bonus_active: false,
            reason: "1.0x standard catch rate".to_string(),
        },
        "great_ball" => BallCatchBonus {
            multiplier: 1.6,
            guaranteed: false,
            bonus_active: false,
            reason: "1.6x catch rate".to_string(),
        },
        "ultra_ball" => BallCatchBonus {
            multiplier: 2.4,
            guaranteed: false,
            bonus_active: false,
            reason: "2.4x catch rate".to_string(),
        },
        "premier_ball" => BallCatchBonus {
            multiplier: 1.2,
            guaranteed: false,
            bonus_active: false,
            reason: "1.2x collector ball".to_string(),
        },
        "heal_ball" => BallCatchBonus {
            multiplier: 1.4,
            guaranteed: false,
            bonus_active: false,
            reason: "1.4x (starts at 60 friendship)".to_string(),
        },
        "luxury_ball" => BallCatchBonus {
            multiplier: 1.5,
            guaranteed: false,
            bonus_active: false,
            reason: "1.5x (starts at 100 friendship)".to_string(),
        },
        "friend_ball" => BallCatchBonus {
            multiplier: 1.6,
            guaranteed: false,
            bonus_active: true,
            reason: "1.6x (starts at 200 friendship!)".to_string(),
        },
        "safari_ball" => BallCatchBonus {
            multiplier: 1.8,
            guaranteed: false,
            bonus_active: false,
            reason: "1.8x Safari ball".to_string(),
        },
        "net_ball" => {
            if has_type(PokemonType::Water) || has_type(PokemonType::Bug) {
                BallCatchBonus {
                    multiplier: 3.5,
                    guaranteed: false,
                    bonus_active: true,
                    reason: "3.5x Water/Bug bonus!".to_string(),
                }
            } else {
                BallCatchBonus {
                    multiplier: 1.0,
                    guaranteed: false,
                    bonus_active: false,
                    reason: "1.0x (3.5x vs Water/Bug)".to_string(),
                }
            }
        }
        "dive_ball" => {
            if has_type(PokemonType::Water) {
                BallCatchBonus {
                    multiplier: 3.5,
                    guaranteed: false,
                    bonus_active: true,
                    reason: "3.5x Water bonus!".to_string(),
                }
            } else {
                BallCatchBonus {
                    multiplier: 1.0,
                    guaranteed: false,
                    bonus_active: false,
                    reason: "1.0x (3.5x vs Water)".to_string(),
                }
            }
        }
        "lure_ball" => {
            if has_type(PokemonType::Water) {
                BallCatchBonus {
                    multiplier: 3.5,
                    guaranteed: false,
                    bonus_active: true,
                    reason: "3.5x Water bonus!".to_string(),
                }
            } else {
                BallCatchBonus {
                    multiplier: 1.2,
                    guaranteed: false,
                    bonus_active: false,
                    reason: "1.2x (3.5x vs Water)".to_string(),
                }
            }
        }
        "nest_ball" => {
            let lvl = ctx.wild.level;
            let mult = if lvl <= 20 {
                3.2
            } else if lvl < 35 {
                let raw = 3.2 - ((lvl - 20) as f64) * (2.2 / 15.0);
                (raw * 10.0).round() / 10.0
            } else {
                1.0
            };
            let active = mult >= 1.8;
            BallCatchBonus {
                multiplier: mult,
                guaranteed: false,
                bonus_active: active,
                reason: if active {
                    format!("{mult:.1}x low-level bonus (Lv.{lvl})!")
                } else {
                    format!("{mult:.1}x (up to 3.2x on Lv <= 20)")
                },
            }
        }
        "repeat_ball" => {
            if ctx.species_already_caught {
                BallCatchBonus {
                    multiplier: 3.5,
                    guaranteed: false,
                    bonus_active: true,
                    reason: "3.5x species already in Pokedex!".to_string(),
                }
            } else {
                BallCatchBonus {
                    multiplier: 1.0,
                    guaranteed: false,
                    bonus_active: false,
                    reason: "1.0x (3.5x if already caught)".to_string(),
                }
            }
        }
        "timer_ball" => {
            let frac = (ctx.elapsed_secs as f64 / ctx.total_timeout_secs.max(1) as f64)
                .clamp(0.0, 1.0);
            let mult = ((1.0 + frac * 2.6) * 10.0).round() / 10.0;
            let active = mult >= 1.8;
            BallCatchBonus {
                multiplier: mult,
                guaranteed: false,
                bonus_active: active,
                reason: if active {
                    format!("{mult:.1}x countdown bonus!")
                } else {
                    format!("{mult:.1}x (scales to 3.6x near 0:00)")
                },
            }
        }
        "quick_ball" => {
            if ctx.elapsed_secs <= 60 {
                BallCatchBonus {
                    multiplier: 4.0,
                    guaranteed: false,
                    bonus_active: true,
                    reason: "4.0x Quick bonus (within 60s)!".to_string(),
                }
            } else {
                BallCatchBonus {
                    multiplier: 1.0,
                    guaranteed: false,
                    bonus_active: false,
                    reason: "1.0x (4.0x within first 60s)".to_string(),
                }
            }
        }
        "dusk_ball" => {
            if ctx.is_night || has_type(PokemonType::Ghost) || has_type(PokemonType::Dark) {
                BallCatchBonus {
                    multiplier: 3.2,
                    guaranteed: false,
                    bonus_active: true,
                    reason: "3.2x Night/Ghost/Dark bonus!".to_string(),
                }
            } else {
                BallCatchBonus {
                    multiplier: 1.0,
                    guaranteed: false,
                    bonus_active: false,
                    reason: "1.0x (3.2x at night or vs Ghost/Dark)".to_string(),
                }
            }
        }
        "dream_ball" => {
            if has_type(PokemonType::Psychic) || has_type(PokemonType::Fairy) {
                BallCatchBonus {
                    multiplier: 3.5,
                    guaranteed: false,
                    bonus_active: true,
                    reason: "3.5x Psychic/Fairy bonus!".to_string(),
                }
            } else {
                BallCatchBonus {
                    multiplier: 1.2,
                    guaranteed: false,
                    bonus_active: false,
                    reason: "1.2x (3.5x vs Psychic/Fairy)".to_string(),
                }
            }
        }
        "beast_ball" => {
            if ctx.species.is_ultra_beast_or_paradox() {
                BallCatchBonus {
                    multiplier: 5.0,
                    guaranteed: false,
                    bonus_active: true,
                    reason: "5.0x Ultra Beast / Paradox bonus!".to_string(),
                }
            } else if ctx.species.is_legendary {
                BallCatchBonus {
                    multiplier: 2.5,
                    guaranteed: false,
                    bonus_active: true,
                    reason: "2.5x Legendary bonus!".to_string(),
                }
            } else {
                BallCatchBonus {
                    multiplier: 1.0,
                    guaranteed: false,
                    bonus_active: false,
                    reason: "1.0x (5.0x Ultra Beasts, 2.5x Legendaries)".to_string(),
                }
            }
        }
        "fast_ball" => {
            if has_type(PokemonType::Electric) || has_type(PokemonType::Flying) {
                BallCatchBonus {
                    multiplier: 3.2,
                    guaranteed: false,
                    bonus_active: true,
                    reason: "3.2x Electric/Flying bonus!".to_string(),
                }
            } else {
                BallCatchBonus {
                    multiplier: 1.2,
                    guaranteed: false,
                    bonus_active: false,
                    reason: "1.2x (3.2x vs Electric/Flying)".to_string(),
                }
            }
        }
        "level_ball" => match ctx.partner_level {
            Some(plvl) if plvl >= ctx.wild.level.saturating_mul(2) => BallCatchBonus {
                multiplier: 4.0,
                guaranteed: false,
                bonus_active: true,
                reason: format!("4.0x partner Lv.{plvl} >= 2x wild!"),
            },
            Some(plvl) if plvl > ctx.wild.level => BallCatchBonus {
                multiplier: 2.8,
                guaranteed: false,
                bonus_active: true,
                reason: format!("2.8x partner Lv.{plvl} > wild Lv.{}!", ctx.wild.level),
            },
            _ => BallCatchBonus {
                multiplier: 1.2,
                guaranteed: false,
                bonus_active: false,
                reason: "1.2x (2.8x-4.0x when outleveling wild)".to_string(),
            },
        },
        "heavy_ball" => {
            if has_type(PokemonType::Steel)
                || has_type(PokemonType::Rock)
                || has_type(PokemonType::Ground)
            {
                BallCatchBonus {
                    multiplier: 3.2,
                    guaranteed: false,
                    bonus_active: true,
                    reason: "3.2x Steel/Rock/Ground bonus!".to_string(),
                }
            } else {
                BallCatchBonus {
                    multiplier: 1.2,
                    guaranteed: false,
                    bonus_active: false,
                    reason: "1.2x (3.2x vs Steel/Rock/Ground)".to_string(),
                }
            }
        }
        "love_ball" => {
            let shared_type = ctx
                .species
                .types
                .iter()
                .any(|t| ctx.partner_types.contains(t));
            if shared_type || has_type(PokemonType::Fairy) {
                BallCatchBonus {
                    multiplier: 3.5,
                    guaranteed: false,
                    bonus_active: true,
                    reason: "3.5x Partner type / Fairy bonus!".to_string(),
                }
            } else {
                BallCatchBonus {
                    multiplier: 1.2,
                    guaranteed: false,
                    bonus_active: false,
                    reason: "1.2x (3.5x matching partner type or Fairy)".to_string(),
                }
            }
        }
        "moon_ball" => {
            if ctx.moon_stone_family
                || ctx.is_night
                || has_type(PokemonType::Dark)
                || has_type(PokemonType::Ghost)
            {
                BallCatchBonus {
                    multiplier: 3.5,
                    guaranteed: false,
                    bonus_active: true,
                    reason: "3.5x Moon/Night/Ghost/Dark bonus!".to_string(),
                }
            } else {
                BallCatchBonus {
                    multiplier: 1.2,
                    guaranteed: false,
                    bonus_active: false,
                    reason: "1.2x (3.5x Moon lines/night/Ghost/Dark)".to_string(),
                }
            }
        }
        "sport_ball" => {
            if has_type(PokemonType::Bug) {
                BallCatchBonus {
                    multiplier: 3.2,
                    guaranteed: false,
                    bonus_active: true,
                    reason: "3.2x Bug bonus!".to_string(),
                }
            } else {
                BallCatchBonus {
                    multiplier: 1.6,
                    guaranteed: false,
                    bonus_active: false,
                    reason: "1.6x (3.2x vs Bug)".to_string(),
                }
            }
        }
        "cherish_ball" => {
            if ctx.wild.is_shiny || ctx.species.is_legendary {
                BallCatchBonus {
                    multiplier: 3.5,
                    guaranteed: false,
                    bonus_active: true,
                    reason: "3.5x Shiny/Legendary bonus!".to_string(),
                }
            } else {
                BallCatchBonus {
                    multiplier: 1.8,
                    guaranteed: false,
                    bonus_active: false,
                    reason: "1.8x (3.5x vs Shiny/Legendary)".to_string(),
                }
            }
        }
        other => {
            let mult = ball_catch_multiplier(other);
            BallCatchBonus {
                multiplier: mult,
                guaranteed: false,
                bonus_active: false,
                reason: format!("{mult:.1}x catch rate"),
            }
        }
    }
}

/// Evaluates throwing a ball with full encounter context (Master Ball guarantees 100% catch;
/// specialty & Apricorn balls apply their situational multipliers).
pub fn evaluate_catch_attempt_with_context(
    ctx: &CatchContext<'_>,
    ball_key: &str,
    rng: &mut impl Rng,
) -> CatchOutcome {
    let bonus = effective_ball_catch_bonus(ball_key, ctx);
    let caught = if bonus.guaranteed {
        true
    } else {
        let base_prob = ((ctx.species.catch_rate as f64 + 18.0) / 273.0).powf(0.65);
        let prob = (base_prob * bonus.multiplier * 0.78).clamp(0.14, 0.96);
        rng.random_range(0.0..1.0) < prob
    };
    let shakes = if caught { 3 } else { rng.random_range(1..=2) };

    CatchOutcome {
        caught,
        fled: false,
        shakes,
        ball_key: ball_key.to_string(),
        species_id: ctx.wild.species_id,
        level: ctx.wild.level,
        is_shiny: ctx.wild.is_shiny,
        bonus_exp: if caught { 25 } else { 0 },
        pending_evolution: None,
    }
}

/// Evaluates throwing a ball at a wild encounter (mainline-style: never flees on missed throws;
/// wild Pokemon only flee when the idle encounter timer expires or the trainer clicks Run).
pub fn evaluate_catch_attempt(
    encounter: &WildEncounter,
    catch_rate: u8,
    ball_key: &str,
    rng: &mut impl Rng,
) -> CatchOutcome {
    let caught = if ball_key == "master_ball" {
        true
    } else {
        let mult = ball_catch_multiplier(ball_key);
        // Friendly, exciting probability curve derived from canonical catch_rate (3..=255)
        let base_prob = ((catch_rate as f64 + 18.0) / 273.0).powf(0.65);
        let prob = (base_prob * mult * 0.78).clamp(0.14, 0.96);
        rng.random_range(0.0..1.0) < prob
    };
    let shakes = if caught { 3 } else { rng.random_range(1..=2) };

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
