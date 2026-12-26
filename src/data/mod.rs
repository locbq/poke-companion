pub mod packs;
pub mod species;

use anyhow::{Context, Result};
use species::Species;
use std::collections::BTreeMap;
use std::path::Path;

const GEN1_POKEDEX_JSON: &str = include_str!("../../assets/gen1_pokedex.json");

#[derive(Debug, Clone)]
pub struct Pokedex {
    species: BTreeMap<u16, Species>,
}

impl Pokedex {
    pub fn load(packs_dir: &Path, enabled_generations: &[u8]) -> Result<Self> {
        let gen1: Vec<Species> = serde_json::from_str(GEN1_POKEDEX_JSON)
            .context("Failed to parse bundled gen1_pokedex.json")?;
        let mut species = BTreeMap::new();
        for sp in gen1 {
            species.insert(sp.id, sp);
        }

        for &gen_num in enabled_generations {
            if gen_num <= 1 {
                continue;
            }
            if packs::is_pack_cached(packs_dir, gen_num)
                && let Ok(extra) = packs::load_cached_pack_species(packs_dir, gen_num)
            {
                for sp in extra {
                    species.insert(sp.id, sp);
                }
            }
        }

        Ok(Self { species })
    }

    /// Replaces only the species belonging to `gen_num` without reloading Gen 1 or other packs.
    pub fn replace_generation(&mut self, gen_num: u8, entries: Vec<Species>) {
        if let Some(info) = packs::gen_info(gen_num) {
            self.species
                .retain(|&id, _| id < info.start_id || id > info.end_id);
        }
        for sp in entries {
            self.species.insert(sp.id, sp);
        }
    }

    /// Removes species belonging to `gen_num` (never removes bundled Gen 1).
    pub fn remove_generation(&mut self, gen_num: u8) {
        if gen_num <= 1 {
            return;
        }
        if let Some(info) = packs::gen_info(gen_num) {
            self.species
                .retain(|&id, _| id < info.start_id || id > info.end_id);
        }
    }

    pub fn get(&self, id: u16) -> Option<&Species> {
        self.species.get(&id)
    }

    pub fn all(&self) -> Vec<&Species> {
        self.species.values().collect()
    }

    pub fn count(&self) -> usize {
        self.species.len()
    }

    /// Returns all first-stage (unevolved, non-legendary) Pokemon sorted with featured
    /// classic starters first, followed by Pokédex ID order.
    pub fn starter_choices(&self) -> Vec<&Species> {
        let mut list: Vec<&Species> = self.species.values().filter(|s| s.first_stage).collect();
        list.sort_by_key(|s| (!s.is_featured_starter(), s.id));
        list
    }

    pub fn wild_pool(&self, allow_legendary: bool) -> Vec<&Species> {
        self.species
            .values()
            .filter(|s| allow_legendary || !s.is_legendary)
            .collect()
    }
}
