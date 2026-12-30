#[cfg(feature = "desktop")]
use crate::data::species::PokemonType;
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

#[cfg(feature = "desktop")]
const TYPE_NORMAL_PNG: &[u8] = include_bytes!("../../assets/types/normal.png");
#[cfg(feature = "desktop")]
const TYPE_FIRE_PNG: &[u8] = include_bytes!("../../assets/types/fire.png");
#[cfg(feature = "desktop")]
const TYPE_WATER_PNG: &[u8] = include_bytes!("../../assets/types/water.png");
#[cfg(feature = "desktop")]
const TYPE_ELECTRIC_PNG: &[u8] = include_bytes!("../../assets/types/electric.png");
#[cfg(feature = "desktop")]
const TYPE_GRASS_PNG: &[u8] = include_bytes!("../../assets/types/grass.png");
#[cfg(feature = "desktop")]
const TYPE_ICE_PNG: &[u8] = include_bytes!("../../assets/types/ice.png");
#[cfg(feature = "desktop")]
const TYPE_FIGHTING_PNG: &[u8] = include_bytes!("../../assets/types/fighting.png");
#[cfg(feature = "desktop")]
const TYPE_POISON_PNG: &[u8] = include_bytes!("../../assets/types/poison.png");
#[cfg(feature = "desktop")]
const TYPE_GROUND_PNG: &[u8] = include_bytes!("../../assets/types/ground.png");
#[cfg(feature = "desktop")]
const TYPE_FLYING_PNG: &[u8] = include_bytes!("../../assets/types/flying.png");
#[cfg(feature = "desktop")]
const TYPE_PSYCHIC_PNG: &[u8] = include_bytes!("../../assets/types/psychic.png");
#[cfg(feature = "desktop")]
const TYPE_BUG_PNG: &[u8] = include_bytes!("../../assets/types/bug.png");
#[cfg(feature = "desktop")]
const TYPE_ROCK_PNG: &[u8] = include_bytes!("../../assets/types/rock.png");
#[cfg(feature = "desktop")]
const TYPE_GHOST_PNG: &[u8] = include_bytes!("../../assets/types/ghost.png");
#[cfg(feature = "desktop")]
const TYPE_DRAGON_PNG: &[u8] = include_bytes!("../../assets/types/dragon.png");
#[cfg(feature = "desktop")]
const TYPE_DARK_PNG: &[u8] = include_bytes!("../../assets/types/dark.png");
#[cfg(feature = "desktop")]
const TYPE_STEEL_PNG: &[u8] = include_bytes!("../../assets/types/steel.png");
#[cfg(feature = "desktop")]
const TYPE_FAIRY_PNG: &[u8] = include_bytes!("../../assets/types/fairy.png");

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

/// Returns the bundled offline official Gen IX Scarlet & Violet PNG bytes for a Pokémon type badge.
#[cfg(feature = "desktop")]
pub fn bundled_type_badge_png(ty: PokemonType) -> &'static [u8] {
    match ty {
        PokemonType::Normal => TYPE_NORMAL_PNG,
        PokemonType::Fire => TYPE_FIRE_PNG,
        PokemonType::Water => TYPE_WATER_PNG,
        PokemonType::Electric => TYPE_ELECTRIC_PNG,
        PokemonType::Grass => TYPE_GRASS_PNG,
        PokemonType::Ice => TYPE_ICE_PNG,
        PokemonType::Fighting => TYPE_FIGHTING_PNG,
        PokemonType::Poison => TYPE_POISON_PNG,
        PokemonType::Ground => TYPE_GROUND_PNG,
        PokemonType::Flying => TYPE_FLYING_PNG,
        PokemonType::Psychic => TYPE_PSYCHIC_PNG,
        PokemonType::Bug => TYPE_BUG_PNG,
        PokemonType::Rock => TYPE_ROCK_PNG,
        PokemonType::Ghost => TYPE_GHOST_PNG,
        PokemonType::Dragon => TYPE_DRAGON_PNG,
        PokemonType::Dark => TYPE_DARK_PNG,
        PokemonType::Steel => TYPE_STEEL_PNG,
        PokemonType::Fairy => TYPE_FAIRY_PNG,
    }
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
        | "sun_stone" | "kings_rock" | "metal_coat" | "dragon_scale" | "deep_sea_tooth"
        | "deep_sea_scale" | "protector" | "electirizer" | "magmarizer" | "dubious_disc"
        | "reaper_cloth" | "prism_scale" | "sachet" | "whipped_dream" => slug,
        "up_grade" | "upgrade" => "upgrade".to_string(),
        _ => "prism_stone".to_string(),
    }
}

/// Do not traverse symlinks or Windows junctions when cleaning app-owned subdirectories.
pub(crate) fn is_redirected(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            // FILE_ATTRIBUTE_REPARSE_POINT
            return true;
        }
    }
    meta.file_type().is_symlink()
}

pub(crate) fn clear_owned_files(
    root: &Path,
    dirs: &[&str],
    owned: impl Fn(&str) -> bool,
) -> anyhow::Result<usize> {
    use anyhow::Context;
    let mut dir = root.to_path_buf();
    for name in dirs {
        dir.push(name);
        match dir.symlink_metadata() {
            Ok(meta) if !is_redirected(&meta) && meta.is_dir() => {}
            Ok(_) => anyhow::bail!("Skipped redirected or invalid cache {}", dir.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e).with_context(|| format!("Cannot inspect {}", dir.display())),
        }
    }
    let mut removed = 0;
    for entry in fs::read_dir(&dir).with_context(|| format!("Cannot read {}", dir.display()))? {
        let entry = entry?;
        if !entry.file_name().to_str().is_some_and(&owned) {
            continue;
        }
        let path = entry.path();
        let meta = path.symlink_metadata()?;
        if is_redirected(&meta) || !meta.is_file() {
            anyhow::bail!(
                "Skipped redirected or invalid cache entry {}",
                path.display()
            );
        }
        fs::remove_file(&path).with_context(|| format!("Cannot remove {}", path.display()))?;
        removed += 1;
    }
    Ok(removed)
}

pub fn clear_legacy_packs_dir(data_dir: &Path) -> anyhow::Result<usize> {
    clear_owned_files(data_dir, &["packs"], |name| {
        (2..=9).any(|g| {
            name == format!("gen{g}_pokedex.json") || name == format!("gen{g}_sprites.bin")
        })
    })
}
