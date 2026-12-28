pub mod packs;
pub mod species;

use anyhow::{Context, Result};
use species::Species;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Debug, Clone)]
pub struct Pokedex {
    all_species: BTreeMap<u16, Species>,
    enabled_generations: BTreeSet<u8>,
}

impl Pokedex {
    /// Loads all 9 bundled offline Pokédex generations into memory and activates `enabled_generations`.
    pub fn load(enabled_generations: &[u8]) -> Result<Self> {
        let mut all_species = BTreeMap::new();
        for gen_num in packs::ALL_GENERATIONS {
            let raw = packs::bundled_pokedex_json(gen_num)
                .with_context(|| format!("Missing bundled Gen {gen_num} pokedex JSON"))?;
            let entries: Vec<Species> = serde_json::from_str(raw)
                .with_context(|| format!("Failed to parse bundled gen{gen_num}_pokedex.json"))?;
            for sp in entries {
                all_species.insert(sp.id, sp);
            }
        }

        let norm = packs::normalize_enabled_generations(enabled_generations);
        let enabled_generations = norm.into_iter().collect();

        Ok(Self {
            all_species,
            enabled_generations,
        })
    }

    pub fn enabled_generations(&self) -> Vec<u8> {
        self.enabled_generations.iter().copied().collect()
    }

    pub fn set_enabled_generations(&mut self, gens: &[u8]) {
        self.enabled_generations = packs::normalize_enabled_generations(gens)
            .into_iter()
            .collect();
    }

    pub fn enable_generation(&mut self, gen_num: u8) -> bool {
        if !(1..=9).contains(&gen_num) {
            return false;
        }
        self.enabled_generations.insert(gen_num)
    }

    /// Disables `gen_num`, returning `false` if it is the last active generation.
    pub fn disable_generation(&mut self, gen_num: u8) -> bool {
        if self.enabled_generations.len() <= 1 || !self.enabled_generations.contains(&gen_num) {
            return false;
        }
        self.enabled_generations.remove(&gen_num)
    }

    /// Resolves any species `#0001`–`#1025` regardless of whether its generation is currently enabled,
    /// so caught Pokémon, active partners, and activity logs never break when toggling generations.
    pub fn get(&self, id: u16) -> Option<&Species> {
        self.all_species.get(&id)
    }

    /// Returns `true` if `id` belongs to a currently enabled generation.
    pub fn is_species_enabled(&self, id: u16) -> bool {
        self.all_species
            .get(&id)
            .is_some_and(|s| self.enabled_generations.contains(&s.generation))
    }

    /// Returns all species in currently enabled generations, ordered by National Dex ID.
    pub fn all(&self) -> Vec<&Species> {
        self.all_species
            .values()
            .filter(|s| self.enabled_generations.contains(&s.generation))
            .collect()
    }

    pub fn count(&self) -> usize {
        self.all_species
            .values()
            .filter(|s| self.enabled_generations.contains(&s.generation))
            .count()
    }

    /// Returns `true` if `id` is a valid selectable starter under the currently enabled generations:
    /// enabled, non-legendary/mythical/paradox/ultra-beast, and either a true first-stage species,
    /// Pikachu (#0025, always selectable alongside Pichu), or a base species whose baby pre-evolution
    /// belongs to a currently disabled generation.
    pub fn is_valid_starter(&self, id: u16) -> bool {
        let Some(sp) = self.all_species.get(&id) else {
            return false;
        };
        if !self.enabled_generations.contains(&sp.generation) || sp.is_legendary {
            return false;
        }
        if sp.first_stage || sp.id == 25 {
            return true;
        }
        if let Some(pre_id) = sp.evolves_from {
            return !self.is_species_enabled(pre_id);
        }
        false
    }

    /// Returns all valid first-stage starters in enabled generations, sorted with the 27 regional
    /// starters + Pikachu & Eevee pinned at the top, followed by National Dex ID order.
    pub fn starter_choices(&self) -> Vec<&Species> {
        let mut list: Vec<&Species> = self
            .all_species
            .values()
            .filter(|s| self.is_valid_starter(s.id))
            .collect();
        list.sort_by_key(|s| (!s.is_featured_starter(), s.id));
        list
    }

    pub fn wild_pool(&self, allow_legendary: bool) -> Vec<&Species> {
        self.all_species
            .values()
            .filter(|s| {
                self.enabled_generations.contains(&s.generation)
                    && (allow_legendary || !s.is_legendary)
            })
            .collect()
    }

    /// Builds a `(species_id -> showdown_slug)` lookup map across all 1,025 species for on-demand GIFs.
    pub fn slug_map(&self) -> HashMap<u16, String> {
        self.all_species
            .values()
            .map(|s| (s.id, s.showdown_slug()))
            .collect()
    }
}
