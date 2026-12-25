use crate::data::Pokedex;
use crate::db::models::WildEncounter;
use crate::db::now_iso;
use crate::game::evolution::PendingEvolution;
use crate::game::shop::ball_catch_multiplier;
use rand::Rng;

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

/// Spawns a wild Pokemon scaled to the partner's level with canonical Shiny & Legendary rarity.
pub fn roll_wild_encounter(
    pokedex: &Pokedex,
    partner_level: u8,
    caught_species_count: usize,
    shiny_odds_denom: u32,
    reason: &str,
    rng: &mut impl Rng,
) -> Option<WildEncounter> {
    let allow_legendary = partner_level >= 25 || caught_species_count >= 15;
    let roll_legendary = allow_legendary && rng.gen_range(0..100) < 3;

    let pool = if roll_legendary {
        let legs: Vec<_> = pokedex.all().into_iter().filter(|s| s.is_legendary).collect();
        if legs.is_empty() {
            pokedex.wild_pool(false)
        } else {
            legs
        }
    } else {
        // Weight towards first-stage or level-appropriate species so early encounters feel natural
        let candidates: Vec<_> = pokedex
            .wild_pool(false)
            .into_iter()
            .filter(|s| {
                if partner_level < 14 {
                    s.first_stage
                } else {
                    true
                }
            })
            .collect();
        if candidates.is_empty() {
            pokedex.wild_pool(false)
        } else {
            candidates
        }
    };

    if pool.is_empty() {
        return None;
    }

    let species = pool[rng.gen_range(0..pool.len())];
    let min_lvl = partner_level.saturating_sub(3).max(2);
    let max_lvl = (partner_level + 2).min(95).max(min_lvl);
    let level = rng.gen_range(min_lvl..=max_lvl);
    let denom = shiny_odds_denom.max(1);
    let is_shiny = rng.gen_range(0..denom) == 0;

    Some(WildEncounter {
        species_id: species.id,
        level,
        is_shiny,
        spawned_at: now_iso(),
        source_reason: reason.to_string(),
    })
}

/// Evaluates throwing a ball at a wild encounter, returning shake count + catch/flee result.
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
    let (shakes, fled) = if caught {
        (3, false)
    } else {
        let s = rng.gen_range(1..=3).min(2);
        let flees = rng.gen_range(0.0..1.0) < 0.28;
        (s, flees)
    };

    CatchOutcome {
        caught,
        fled,
        shakes,
        ball_key: ball_key.to_string(),
        species_id: encounter.species_id,
        level: encounter.level,
        is_shiny: encounter.is_shiny,
        bonus_exp: if caught { 25 } else { 0 },
        pending_evolution: None,
    }
}
