use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy)]
pub struct GenerationInfo {
    pub gen_num: u8,
    pub region: &'static str,
    pub start_id: u16,
    pub end_id: u16,
    pub bundled: bool,
}

pub const ALL_GENERATIONS: [u8; 9] = [1, 2, 3, 4, 5, 6, 7, 8, 9];

pub const GENERATIONS: &[GenerationInfo] = &[
    GenerationInfo {
        gen_num: 1,
        region: "Kanto",
        start_id: 1,
        end_id: 151,
        bundled: true,
    },
    GenerationInfo {
        gen_num: 2,
        region: "Johto",
        start_id: 152,
        end_id: 251,
        bundled: true,
    },
    GenerationInfo {
        gen_num: 3,
        region: "Hoenn",
        start_id: 252,
        end_id: 386,
        bundled: true,
    },
    GenerationInfo {
        gen_num: 4,
        region: "Sinnoh",
        start_id: 387,
        end_id: 493,
        bundled: true,
    },
    GenerationInfo {
        gen_num: 5,
        region: "Unova",
        start_id: 494,
        end_id: 649,
        bundled: true,
    },
    GenerationInfo {
        gen_num: 6,
        region: "Kalos",
        start_id: 650,
        end_id: 721,
        bundled: true,
    },
    GenerationInfo {
        gen_num: 7,
        region: "Alola",
        start_id: 722,
        end_id: 809,
        bundled: true,
    },
    GenerationInfo {
        gen_num: 8,
        region: "Galar",
        start_id: 810,
        end_id: 905,
        bundled: true,
    },
    GenerationInfo {
        gen_num: 9,
        region: "Paldea",
        start_id: 906,
        end_id: 1025,
        bundled: true,
    },
];

const GEN1_POKEDEX_JSON: &str = include_str!("../../assets/gen1_pokedex.json");
const GEN2_POKEDEX_JSON: &str = include_str!("../../assets/gen2_pokedex.json");
const GEN3_POKEDEX_JSON: &str = include_str!("../../assets/gen3_pokedex.json");
const GEN4_POKEDEX_JSON: &str = include_str!("../../assets/gen4_pokedex.json");
const GEN5_POKEDEX_JSON: &str = include_str!("../../assets/gen5_pokedex.json");
const GEN6_POKEDEX_JSON: &str = include_str!("../../assets/gen6_pokedex.json");
const GEN7_POKEDEX_JSON: &str = include_str!("../../assets/gen7_pokedex.json");
const GEN8_POKEDEX_JSON: &str = include_str!("../../assets/gen8_pokedex.json");
const GEN9_POKEDEX_JSON: &str = include_str!("../../assets/gen9_pokedex.json");

#[cfg(feature = "desktop")]
const GEN1_SPRITES_BIN: &[u8] = include_bytes!("../../assets/gen1_sprites.bin");
#[cfg(feature = "desktop")]
const GEN2_SPRITES_BIN: &[u8] = include_bytes!("../../assets/gen2_sprites.bin");
#[cfg(feature = "desktop")]
const GEN3_SPRITES_BIN: &[u8] = include_bytes!("../../assets/gen3_sprites.bin");
#[cfg(feature = "desktop")]
const GEN4_SPRITES_BIN: &[u8] = include_bytes!("../../assets/gen4_sprites.bin");
#[cfg(feature = "desktop")]
const GEN5_SPRITES_BIN: &[u8] = include_bytes!("../../assets/gen5_sprites.bin");
#[cfg(feature = "desktop")]
const GEN6_SPRITES_BIN: &[u8] = include_bytes!("../../assets/gen6_sprites.bin");
#[cfg(feature = "desktop")]
const GEN7_SPRITES_BIN: &[u8] = include_bytes!("../../assets/gen7_sprites.bin");
#[cfg(feature = "desktop")]
const GEN8_SPRITES_BIN: &[u8] = include_bytes!("../../assets/gen8_sprites.bin");
#[cfg(feature = "desktop")]
const GEN9_SPRITES_BIN: &[u8] = include_bytes!("../../assets/gen9_sprites.bin");
#[cfg(feature = "desktop")]
const ITEMS_SPRITES_BIN: &[u8] = include_bytes!("../../assets/items_sprites.bin");

pub fn gen_info(gen_num: u8) -> Option<&'static GenerationInfo> {
    GENERATIONS.iter().find(|g| g.gen_num == gen_num)
}

pub fn generation_for_species(species_id: u16) -> Option<u8> {
    GENERATIONS
        .iter()
        .find(|g| species_id >= g.start_id && species_id <= g.end_id)
        .map(|g| g.gen_num)
}

pub fn bundled_pokedex_json(gen_num: u8) -> Option<&'static str> {
    match gen_num {
        1 => Some(GEN1_POKEDEX_JSON),
        2 => Some(GEN2_POKEDEX_JSON),
        3 => Some(GEN3_POKEDEX_JSON),
        4 => Some(GEN4_POKEDEX_JSON),
        5 => Some(GEN5_POKEDEX_JSON),
        6 => Some(GEN6_POKEDEX_JSON),
        7 => Some(GEN7_POKEDEX_JSON),
        8 => Some(GEN8_POKEDEX_JSON),
        9 => Some(GEN9_POKEDEX_JSON),
        _ => None,
    }
}

#[cfg(feature = "desktop")]
pub fn bundled_sprites_bin(gen_num: u8) -> Option<&'static [u8]> {
    match gen_num {
        1 => Some(GEN1_SPRITES_BIN),
        2 => Some(GEN2_SPRITES_BIN),
        3 => Some(GEN3_SPRITES_BIN),
        4 => Some(GEN4_SPRITES_BIN),
        5 => Some(GEN5_SPRITES_BIN),
        6 => Some(GEN6_SPRITES_BIN),
        7 => Some(GEN7_SPRITES_BIN),
        8 => Some(GEN8_SPRITES_BIN),
        9 => Some(GEN9_SPRITES_BIN),
        _ => None,
    }
}

/// Returns the bundled offline `PKSP` sprite pack containing official PokéAPI PokéMart item sprites.
#[cfg(feature = "desktop")]
pub fn bundled_items_sprites_bin() -> &'static [u8] {
    ITEMS_SPRITES_BIN
}

/// Sanitizes an enabled-generations slice into sorted, unique generation numbers in `1..=9`.
/// Guarantees at least one generation is active (falls back to all 9 generations if empty).
pub fn normalize_enabled_generations(gens: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = gens
        .iter()
        .copied()
        .filter(|g| (1..=9).contains(g))
        .collect();
    out.sort_unstable();
    out.dedup();
    if out.is_empty() {
        ALL_GENERATIONS.to_vec()
    } else {
        out
    }
}

/// Normalizes PokeAPI evolution item slugs onto keys buyable in PokéMart and droppable from milestones.
pub fn normalize_evolution_item(raw_api_name: &str) -> String {
    let slug = raw_api_name.trim().to_lowercase().replace('-', "_");
    match slug.as_str() {
        "fire_stone" | "water_stone" | "thunder_stone" | "leaf_stone" | "moon_stone"
        | "sun_stone" => slug,
        _ => "prism_stone".to_string(),
    }
}

/// Removes any leftover v0.3.0 downloaded pack files in `packs_dir` during a full factory reset.
pub fn clear_legacy_packs_dir(packs_dir: &Path) {
    if let Ok(entries) = fs::read_dir(packs_dir) {
        for entry in entries.flatten() {
            let _ = fs::remove_file(entry.path());
        }
    }
}
