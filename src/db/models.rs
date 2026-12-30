use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrainerProfile {
    pub name: String,
    pub revision: i64,
    pub active_pokemon_id: Option<i64>,
    pub pokecoins: i64,
    pub streak_days: u32,
    pub best_streak: u32,
    pub last_active_date: Option<String>,
    pub total_tasks: u64,
    pub total_commits: u64,
    pub total_exp_earned: u64,
    pub milestone_counter: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaughtPokemon {
    pub id: i64,
    pub species_id: u16,
    pub nickname: Option<String>,
    pub level: u8,
    pub exp: u64,
    pub is_shiny: bool,
    pub friendship: u16,
    pub everstone: bool,
    pub caught_at: String,
    pub caught_via: String,
}

impl CaughtPokemon {
    pub fn display_name<'a>(&'a self, species_name: &'a str) -> &'a str {
        self.nickname
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(species_name)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PokedexEntry {
    pub species_id: u16,
    pub seen: bool,
    pub caught: bool,
    pub shiny_caught: bool,
    pub first_seen_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WildEncounter {
    #[serde(default)]
    pub encounter_id: i64,
    pub species_id: u16,
    pub level: u8,
    pub is_shiny: bool,
    pub spawned_at: String,
    pub source_reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityRecord {
    pub id: i64,
    pub created_at: String,
    pub provider: String,
    pub event_kind: String,
    pub exp_awarded: i64,
    pub coins_awarded: i64,
    pub summary: String,
}

/// Lightweight projection for `poke status` and fast checks that avoids materializing
/// the entire PC box, Pokédex map, inventory, or activity log.
#[derive(Debug, Clone)]
pub struct StatusSummary {
    pub profile: TrainerProfile,
    pub active_partner: Option<CaughtPokemon>,
    pub wild_encounter: Option<WildEncounter>,
    pub box_count: usize,
    pub caught_species_count: usize,
    pub seen_species_count: usize,
    pub shiny_species_count: usize,
}

#[derive(Debug, Clone)]
pub struct TrainerSnapshot {
    pub profile: TrainerProfile,
    pub active_partner: Option<CaughtPokemon>,
    pub box_pokemon: Vec<CaughtPokemon>,
    pub pokedex: BTreeMap<u16, PokedexEntry>,
    pub inventory: BTreeMap<String, u32>,
    pub wild_encounter: Option<WildEncounter>,
    pub recent_activity: Vec<ActivityRecord>,
}

impl TrainerSnapshot {
    pub fn item_qty(&self, key: &str) -> u32 {
        self.inventory.get(key).copied().unwrap_or(0)
    }

    pub fn generation_progress(&self, generation: u8) -> Option<(usize, usize)> {
        let info = crate::data::packs::gen_info(generation)?;
        let count = self
            .pokedex
            .range(info.start_id..=info.end_id)
            .filter(|(_, entry)| entry.caught)
            .count();
        Some((count, usize::from(info.end_id - info.start_id + 1)))
    }

    pub fn caught_species_count(&self) -> usize {
        self.pokedex.values().filter(|e| e.caught).count()
    }

    pub fn seen_species_count(&self) -> usize {
        self.pokedex.values().filter(|e| e.seen).count()
    }

    pub fn shiny_species_count(&self) -> usize {
        self.pokedex.values().filter(|e| e.shiny_caught).count()
    }
}
