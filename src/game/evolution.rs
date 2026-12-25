use crate::data::Pokedex;
use crate::data::species::{EvolutionRule, EvolutionTrigger};
use crate::db::models::CaughtPokemon;
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct PendingEvolution {
    pub pokemon_id: i64,
    pub from_species_id: u16,
    pub to_species_id: u16,
    pub consumed_item: Option<String>,
}

/// Checks if a Pokemon is ready to evolve via its current level (respecting Everstone).
pub fn check_level_evolution(
    mon: &CaughtPokemon,
    pokedex: &Pokedex,
) -> Option<PendingEvolution> {
    if mon.everstone {
        return None;
    }
    let species = pokedex.get(mon.species_id)?;
    for rule in &species.evolutions {
        if rule.trigger == EvolutionTrigger::Level
            && let Some(req_level) = rule.level
            && mon.level >= req_level
            && pokedex.get(rule.to).is_some()
        {
            return Some(PendingEvolution {
                pokemon_id: mon.id,
                from_species_id: mon.species_id,
                to_species_id: rule.to,
                consumed_item: None,
            });
        }
    }
    None
}

/// Lists all item/Link Cable evolution rules available for `mon` given the trainer's inventory.
pub fn available_item_evolutions<'a>(
    mon: &CaughtPokemon,
    pokedex: &'a Pokedex,
    inventory: &BTreeMap<String, u32>,
) -> Vec<(&'a EvolutionRule, String)> {
    let Some(species) = pokedex.get(mon.species_id) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for rule in &species.evolutions {
        let item_key = match rule.trigger {
            EvolutionTrigger::Item => rule.item.as_deref(),
            EvolutionTrigger::LinkCable => Some(rule.item.as_deref().unwrap_or("link_cable")),
            EvolutionTrigger::Level => None,
        };
        if let Some(key) = item_key
            && inventory.get(key).copied().unwrap_or(0) > 0
            && pokedex.get(rule.to).is_some()
        {
            out.push((rule, key.to_string()));
        }
    }
    out
}

/// Returns all currently eligible evolutions (both Level-met AND Stone/Link Cable in Bag).
/// Holding an Everstone suppresses all ready evolution prompts cleanly.
pub fn all_ready_evolutions(
    mon: &CaughtPokemon,
    pokedex: &Pokedex,
    inventory: &BTreeMap<String, u32>,
) -> Vec<PendingEvolution> {
    if mon.everstone {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some(levo) = check_level_evolution(mon, pokedex) {
        out.push(levo);
    }
    for (rule, item_key) in available_item_evolutions(mon, pokedex, inventory) {
        if !out.iter().any(|e| e.to_species_id == rule.to) {
            out.push(PendingEvolution {
                pokemon_id: mon.id,
                from_species_id: mon.species_id,
                to_species_id: rule.to,
                consumed_item: Some(item_key),
            });
        }
    }
    out
}
