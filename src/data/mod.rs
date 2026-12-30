pub mod packs;
pub mod species;

use anyhow::{Context, Result};
use species::{PokemonType, Species};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct Pokedex {
    all_species: Arc<BTreeMap<u16, Species>>,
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
            all_species: Arc::new(all_species),
            enabled_generations,
        })
    }

    /// Lightweight lookup of a single species's full type list (1 or 2 types) without
    /// deserializing all 9 bundled generations (1,025 full `Species` entries).
    pub fn types_for_species(species_id: u16) -> Option<Vec<PokemonType>> {
        #[derive(serde::Deserialize)]
        struct SpeciesTypeEntry {
            id: u16,
            types: Vec<PokemonType>,
        }

        let gen_num = packs::generation_for_species(species_id)?;
        let raw = packs::bundled_pokedex_json(gen_num)?;
        let entries: Vec<SpeciesTypeEntry> = serde_json::from_str(raw).ok()?;
        entries.into_iter().find(|e| e.id == species_id).map(|e| {
            if e.types.is_empty() {
                vec![PokemonType::Normal]
            } else {
                e.types
            }
        })
    }

    /// Lightweight lookup of a single species's primary type without deserializing all 9
    /// bundled generations (1,025 full `Species` entries).
    pub fn primary_type_for_species(species_id: u16) -> Option<PokemonType> {
        Self::types_for_species(species_id)
            .map(|types| types.first().copied().unwrap_or(PokemonType::Normal))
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

    /// Iterates over all 1,025 bundled species regardless of enabled generation filters.
    pub fn all_species_iter(&self) -> impl Iterator<Item = &Species> {
        self.all_species.values()
    }

    /// Lifetime progress includes catches in disabled generations.
    pub fn lifetime_count(&self) -> usize {
        self.all_species.len()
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
            // Only babies can restore a starter. Cross-generation evolutions are not base forms.
            const BABIES: &[u16] = &[
                172, 173, 174, 175, 236, 238, 239, 240, 298, 360, 406, 433, 438, 439, 440, 446,
                447, 458, 848,
            ];
            return BABIES.contains(&pre_id) && !self.is_species_enabled(pre_id);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p6_pokedex_clone_shares_species_arc_and_isolates_enabled_generations() {
        let dex1 = Pokedex::load(&[1, 2]).unwrap();
        let mut dex2 = dex1.clone();

        assert!(
            Arc::ptr_eq(&dex1.all_species, &dex2.all_species),
            "Pokedex::clone must share all_species via O(1) Arc::clone"
        );

        // Mutating enabled_generations on the clone must not affect the original.
        assert!(dex2.enable_generation(3));
        assert_eq!(dex1.enabled_generations(), vec![1, 2]);
        assert_eq!(dex2.enabled_generations(), vec![1, 2, 3]);
        assert!(Arc::ptr_eq(&dex1.all_species, &dex2.all_species));
    }

    #[test]
    fn p6_primary_type_for_species_matches_full_pokedex_across_generations() {
        let dex = Pokedex::load(&packs::ALL_GENERATIONS).unwrap();
        // Check boundary species from all 9 generations plus iconic mono- and dual-type Pokémon.
        let sample_ids = [
            1, 4, 6, 7, 18, 25, 94, 151, 152, 251, 252, 386, 387, 445, 493, 494, 649, 650, 721,
            722, 809, 810, 905, 906, 1025,
        ];
        for id in sample_ids {
            assert_eq!(
                Pokedex::primary_type_for_species(id),
                dex.get(id).map(|s| s.primary_type()),
                "primary type mismatch for species #{id}"
            );
            assert_eq!(
                Pokedex::types_for_species(id),
                dex.get(id).map(|s| s.types.clone()),
                "types list mismatch for species #{id}"
            );
        }
        assert_eq!(Pokedex::primary_type_for_species(0), None);
        assert_eq!(Pokedex::primary_type_for_species(1026), None);
        assert_eq!(Pokedex::primary_type_for_species(9999), None);
        assert_eq!(Pokedex::types_for_species(0), None);
        assert_eq!(Pokedex::types_for_species(1026), None);
        assert_eq!(Pokedex::types_for_species(9999), None);
    }
}
