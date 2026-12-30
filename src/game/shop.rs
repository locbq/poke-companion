use crate::data::Pokedex;
use crate::data::species::EvolutionTrigger;
use rand::{Rng, RngExt};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemCategory {
    PokeBall,
    EvolutionStone,
    TradeItem,
    HeldItem,
}

impl ItemCategory {
    pub const ALL: [Self; 4] = [
        Self::PokeBall,
        Self::EvolutionStone,
        Self::TradeItem,
        Self::HeldItem,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::PokeBall => "Poké Balls",
            Self::EvolutionStone => "Stones",
            Self::TradeItem => "Trade Items",
            Self::HeldItem => "Held Items",
        }
    }

    pub fn ascii_label(self) -> &'static str {
        match self {
            Self::PokeBall => "Poke Balls",
            Self::EvolutionStone => "Stones",
            Self::TradeItem => "Trade Items",
            Self::HeldItem => "Held Items",
        }
    }

    pub fn badge_label(self) -> &'static str {
        match self {
            Self::PokeBall => "POKE BALL",
            Self::EvolutionStone => "EVOLUTION STONE",
            Self::TradeItem => "TRADE ITEM",
            Self::HeldItem => "HELD ITEM",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ShopItem {
    pub key: &'static str,
    pub name: &'static str,
    pub price: i64,
    pub category: ItemCategory,
    pub description: &'static str,
}

pub const SHOP_CATALOG: &[ShopItem] = &[
    ShopItem {
        key: "poke_ball",
        name: "Poke Ball",
        price: 200,
        category: ItemCategory::PokeBall,
        description: "Standard ball (1.0x catch rate). Buy 10 to earn a free Premier Ball!",
    },
    ShopItem {
        key: "great_ball",
        name: "Great Ball",
        price: 600,
        category: ItemCategory::PokeBall,
        description: "Higher-performance ball (1.6x catch rate) for rare encounters.",
    },
    ShopItem {
        key: "ultra_ball",
        name: "Ultra Ball",
        price: 1200,
        category: ItemCategory::PokeBall,
        description: "Ultra-performance ball (2.4x catch rate) for elusive & legendary Pokemon.",
    },
    ShopItem {
        key: "master_ball",
        name: "Master Ball",
        price: 100000,
        category: ItemCategory::PokeBall,
        description: "The ultimate ball: 100% guaranteed catch on any wild Pokemon!",
    },
    ShopItem {
        key: "premier_ball",
        name: "Premier Ball",
        price: 200,
        category: ItemCategory::PokeBall,
        description: "Sleek collector's ball (1.2x catch rate). Also awarded free per 10 Poke Balls bought.",
    },
    ShopItem {
        key: "heal_ball",
        name: "Heal Ball",
        price: 300,
        category: ItemCategory::PokeBall,
        description: "Restorative ball (1.4x catch rate) — caught Pokemon starts at 60 friendship.",
    },
    ShopItem {
        key: "net_ball",
        name: "Net Ball",
        price: 1000,
        category: ItemCategory::PokeBall,
        description: "3.5x catch rate on Water & Bug types (1.0x otherwise).",
    },
    ShopItem {
        key: "dive_ball",
        name: "Dive Ball",
        price: 1000,
        category: ItemCategory::PokeBall,
        description: "3.5x catch rate on Water-type Pokemon (1.0x otherwise).",
    },
    ShopItem {
        key: "nest_ball",
        name: "Nest Ball",
        price: 1000,
        category: ItemCategory::PokeBall,
        description: "Up to 3.2x catch rate on low-level wild Pokemon (Lv <= 20, tapers by Lv 35).",
    },
    ShopItem {
        key: "repeat_ball",
        name: "Repeat Ball",
        price: 1000,
        category: ItemCategory::PokeBall,
        description: "3.5x catch rate on species already caught in your Pokedex (1.0x otherwise).",
    },
    ShopItem {
        key: "timer_ball",
        name: "Timer Ball",
        price: 1000,
        category: ItemCategory::PokeBall,
        description: "Scales from 1.0x up to 3.6x as the wild encounter countdown nears 0:00.",
    },
    ShopItem {
        key: "luxury_ball",
        name: "Luxury Ball",
        price: 1000,
        category: ItemCategory::PokeBall,
        description: "Prestige ball (1.5x catch rate) — caught Pokemon starts at 100 friendship.",
    },
    ShopItem {
        key: "quick_ball",
        name: "Quick Ball",
        price: 1000,
        category: ItemCategory::PokeBall,
        description: "4.0x catch rate when thrown within 60s of wild spawn (1.0x after).",
    },
    ShopItem {
        key: "dusk_ball",
        name: "Dusk Ball",
        price: 1000,
        category: ItemCategory::PokeBall,
        description: "3.2x catch rate at night (20:00-05:59) or on Ghost & Dark types (1.0x otherwise).",
    },
    ShopItem {
        key: "dream_ball",
        name: "Dream Ball",
        price: 1500,
        category: ItemCategory::PokeBall,
        description: "3.5x catch rate on Psychic & Fairy types (1.2x otherwise).",
    },
    ShopItem {
        key: "beast_ball",
        name: "Beast Ball",
        price: 1500,
        category: ItemCategory::PokeBall,
        description: "5.0x on Ultra Beasts & Paradox Pokemon, 2.5x on Legendaries (1.0x otherwise).",
    },
    ShopItem {
        key: "fast_ball",
        name: "Fast Ball",
        price: 1200,
        category: ItemCategory::PokeBall,
        description: "Apricorn ball: 3.2x catch rate on Electric & Flying types (1.2x otherwise).",
    },
    ShopItem {
        key: "level_ball",
        name: "Level Ball",
        price: 1200,
        category: ItemCategory::PokeBall,
        description: "Apricorn ball: 2.8x when partner outlevels wild, 4.0x at >= 2x wild level.",
    },
    ShopItem {
        key: "lure_ball",
        name: "Lure Ball",
        price: 1200,
        category: ItemCategory::PokeBall,
        description: "Apricorn ball: 3.5x catch rate on Water-type Pokemon (1.2x otherwise).",
    },
    ShopItem {
        key: "heavy_ball",
        name: "Heavy Ball",
        price: 1200,
        category: ItemCategory::PokeBall,
        description: "Apricorn ball: 3.2x catch rate on Steel, Rock & Ground types (1.2x otherwise).",
    },
    ShopItem {
        key: "love_ball",
        name: "Love Ball",
        price: 1200,
        category: ItemCategory::PokeBall,
        description: "Apricorn ball: 3.5x when matching your partner's type or Fairy (1.2x otherwise).",
    },
    ShopItem {
        key: "friend_ball",
        name: "Friend Ball",
        price: 1200,
        category: ItemCategory::PokeBall,
        description: "Apricorn ball (1.6x catch rate) — caught Pokemon starts at 200 friendship!",
    },
    ShopItem {
        key: "moon_ball",
        name: "Moon Ball",
        price: 1200,
        category: ItemCategory::PokeBall,
        description: "Apricorn ball: 3.5x on Moon Stone lines, nighttime, or Dark & Ghost types.",
    },
    ShopItem {
        key: "safari_ball",
        name: "Safari Ball",
        price: 1200,
        category: ItemCategory::PokeBall,
        description: "Classic Safari Zone camouflage ball (1.8x catch rate).",
    },
    ShopItem {
        key: "sport_ball",
        name: "Sport Ball",
        price: 1200,
        category: ItemCategory::PokeBall,
        description: "Bug-Catching Contest ball: 3.2x on Bug types (1.6x otherwise).",
    },
    ShopItem {
        key: "cherish_ball",
        name: "Cherish Ball",
        price: 2000,
        category: ItemCategory::PokeBall,
        description: "Rare event ball: 3.5x catch rate on Shiny or Legendary encounters (1.8x otherwise).",
    },
    ShopItem {
        key: "fire_stone",
        name: "Fire Stone",
        price: 2100,
        category: ItemCategory::EvolutionStone,
        description: "Evolves Vulpix, Growlithe, or Eevee (Flareon).",
    },
    ShopItem {
        key: "water_stone",
        name: "Water Stone",
        price: 2100,
        category: ItemCategory::EvolutionStone,
        description: "Evolves Poliwhirl, Shellder, Staryu, or Eevee (Vaporeon).",
    },
    ShopItem {
        key: "thunder_stone",
        name: "Thunder Stone",
        price: 2100,
        category: ItemCategory::EvolutionStone,
        description: "Evolves Pikachu or Eevee (Jolteon).",
    },
    ShopItem {
        key: "leaf_stone",
        name: "Leaf Stone",
        price: 2100,
        category: ItemCategory::EvolutionStone,
        description: "Evolves Gloom, Weepinbell, or Exeggcute.",
    },
    ShopItem {
        key: "moon_stone",
        name: "Moon Stone",
        price: 2100,
        category: ItemCategory::EvolutionStone,
        description: "Evolves Nidorina, Nidorino, Clefairy, or Jigglypuff.",
    },
    ShopItem {
        key: "sun_stone",
        name: "Sun Stone",
        price: 2100,
        category: ItemCategory::EvolutionStone,
        description: "Evolves Sun-aligned Gen 2+ species (Bellossom, Sunflora, Cottonee, etc.).",
    },
    ShopItem {
        key: "prism_stone",
        name: "Prism Stone",
        price: 2400,
        category: ItemCategory::EvolutionStone,
        description: "Universal Gen 2-9 special evolution stone (Shiny/Dusk/Dawn/Ice & special items).",
    },
    ShopItem {
        key: "link_cable",
        name: "Link Cable",
        price: 2500,
        category: ItemCategory::TradeItem,
        description: "Triggers pure trade evolutions (Kadabra, Machoke, Graveler, Haunter, Boldore, etc.).",
    },
    ShopItem {
        key: "kings_rock",
        name: "King's Rock",
        price: 2500,
        category: ItemCategory::TradeItem,
        description: "Evolves Poliwhirl (Politoed) or Slowpoke (Slowking).",
    },
    ShopItem {
        key: "metal_coat",
        name: "Metal Coat",
        price: 2500,
        category: ItemCategory::TradeItem,
        description: "Evolves Onix (Steelix) or Scyther (Scizor).",
    },
    ShopItem {
        key: "dragon_scale",
        name: "Dragon Scale",
        price: 2500,
        category: ItemCategory::TradeItem,
        description: "Evolves Seadra into Kingdra.",
    },
    ShopItem {
        key: "upgrade",
        name: "Upgrade",
        price: 2500,
        category: ItemCategory::TradeItem,
        description: "Evolves Porygon into Porygon2.",
    },
    ShopItem {
        key: "deep_sea_tooth",
        name: "Deep Sea Tooth",
        price: 2500,
        category: ItemCategory::TradeItem,
        description: "Evolves Clamperl into Huntail.",
    },
    ShopItem {
        key: "deep_sea_scale",
        name: "Deep Sea Scale",
        price: 2500,
        category: ItemCategory::TradeItem,
        description: "Evolves Clamperl into Gorebyss.",
    },
    ShopItem {
        key: "protector",
        name: "Protector",
        price: 2500,
        category: ItemCategory::TradeItem,
        description: "Evolves Rhydon into Rhyperior.",
    },
    ShopItem {
        key: "electirizer",
        name: "Electirizer",
        price: 2500,
        category: ItemCategory::TradeItem,
        description: "Evolves Electabuzz into Electivire.",
    },
    ShopItem {
        key: "magmarizer",
        name: "Magmarizer",
        price: 2500,
        category: ItemCategory::TradeItem,
        description: "Evolves Magmar into Magmortar.",
    },
    ShopItem {
        key: "dubious_disc",
        name: "Dubious Disc",
        price: 2500,
        category: ItemCategory::TradeItem,
        description: "Evolves Porygon2 into Porygon-Z.",
    },
    ShopItem {
        key: "reaper_cloth",
        name: "Reaper Cloth",
        price: 2500,
        category: ItemCategory::TradeItem,
        description: "Evolves Dusclops into Dusknoir.",
    },
    ShopItem {
        key: "prism_scale",
        name: "Prism Scale",
        price: 2500,
        category: ItemCategory::TradeItem,
        description: "Evolves Feebas into Milotic.",
    },
    ShopItem {
        key: "sachet",
        name: "Sachet",
        price: 2500,
        category: ItemCategory::TradeItem,
        description: "Evolves Spritzee into Aromatisse.",
    },
    ShopItem {
        key: "whipped_dream",
        name: "Whipped Dream",
        price: 2500,
        category: ItemCategory::TradeItem,
        description: "Evolves Swirlix into Slurpuff.",
    },
    ShopItem {
        key: "everstone",
        name: "Everstone",
        price: 500,
        category: ItemCategory::HeldItem,
        description: "Toggle on any Pokemon in your Box to prevent level-up evolution.",
    },
];

pub const QUICK_BUY_KEYS: &[&str] = &["poke_ball", "great_ball", "ultra_ball"];

pub fn find_shop_item(key: &str) -> Option<&'static ShopItem> {
    SHOP_CATALOG.iter().find(|i| i.key == key)
}

pub fn filtered_shop_items(category: Option<ItemCategory>) -> Vec<&'static ShopItem> {
    SHOP_CATALOG
        .iter()
        .filter(|item| category.is_none_or(|c| item.category == c))
        .collect()
}

pub fn is_pokeball_key(key: &str) -> bool {
    find_shop_item(key).is_some_and(|i| i.category == ItemCategory::PokeBall)
}

pub fn all_pokeball_items() -> impl Iterator<Item = &'static ShopItem> {
    SHOP_CATALOG
        .iter()
        .filter(|i| i.category == ItemCategory::PokeBall)
}

pub fn total_ball_count(inventory: &BTreeMap<String, u32>) -> u32 {
    all_pokeball_items()
        .map(|item| inventory.get(item.key).copied().unwrap_or(0))
        .sum()
}

/// Compact display label for wild-encounter Hover Card throw buttons.
pub fn ball_short_label(key: &str) -> &'static str {
    match key {
        "poke_ball" => "Poke",
        "great_ball" => "Great",
        "ultra_ball" => "Ultra",
        "master_ball" => "Master",
        "premier_ball" => "Premier",
        "heal_ball" => "Heal",
        "net_ball" => "Net",
        "dive_ball" => "Dive",
        "nest_ball" => "Nest",
        "repeat_ball" => "Repeat",
        "timer_ball" => "Timer",
        "luxury_ball" => "Luxury",
        "quick_ball" => "Quick",
        "dusk_ball" => "Dusk",
        "dream_ball" => "Dream",
        "beast_ball" => "Beast",
        "fast_ball" => "Fast",
        "level_ball" => "Level",
        "lure_ball" => "Lure",
        "heavy_ball" => "Heavy",
        "love_ball" => "Love",
        "friend_ball" => "Friend",
        "moon_ball" => "Moon",
        "safari_ball" => "Safari",
        "sport_ball" => "Sport",
        "cherish_ball" => "Cherish",
        _ => "Ball",
    }
}

/// Starting friendship granted to a wild Pokémon caught in `ball_key`.
pub fn ball_starting_friendship(ball_key: &str) -> u16 {
    match ball_key {
        "friend_ball" => 200,
        "luxury_ball" => 100,
        "heal_ball" => 60,
        _ => 20,
    }
}

/// Formats an integer PokeCoin amount with thousands commas (e.g. `1200` -> `"1,200"`).
pub fn format_coins(amount: i64) -> String {
    let neg = amount < 0;
    let digits = amount.unsigned_abs().to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3 + usize::from(neg));
    if neg {
        out.push('-');
    }
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Formats a PokeCoin price with thousands commas and `P` suffix (e.g. `1200` -> `"1,200P"`).
pub fn format_price(amount: i64) -> String {
    format!("{}P", format_coins(amount))
}

/// Base (context-free) catch multiplier for a Poké Ball key.
pub fn ball_catch_multiplier(ball_key: &str) -> f64 {
    match ball_key {
        "master_ball" => 255.0,
        "ultra_ball" => 2.4,
        "safari_ball" | "cherish_ball" => 1.8,
        "great_ball" | "friend_ball" | "sport_ball" => 1.6,
        "luxury_ball" => 1.5,
        "heal_ball" => 1.4,
        "premier_ball" | "dream_ball" | "fast_ball" | "level_ball" | "lure_ball"
        | "heavy_ball" | "love_ball" | "moon_ball" => 1.2,
        _ => 1.0,
    }
}

/// Specialty, Apricorn & Classic Special ball drop pool (excludes Poké/Great/Ultra/Master).
pub const SPECIALTY_BALL_DROP_KEYS: &[&str] = &[
    "premier_ball",
    "heal_ball",
    "net_ball",
    "dive_ball",
    "nest_ball",
    "repeat_ball",
    "timer_ball",
    "luxury_ball",
    "quick_ball",
    "dusk_ball",
    "dream_ball",
    "beast_ball",
    "fast_ball",
    "level_ball",
    "lure_ball",
    "heavy_ball",
    "love_ball",
    "friend_ball",
    "moon_ball",
    "safari_ball",
    "sport_ball",
    "cherish_ball",
];

pub fn roll_specialty_ball_drop<R: Rng + ?Sized>(rng: &mut R) -> &'static str {
    SPECIALTY_BALL_DROP_KEYS[rng.random_range(0..SPECIALTY_BALL_DROP_KEYS.len())]
}

/// Core evolution drop pool (7 Evolution Stones + Link Cable).
pub const EVOLUTION_DROP_KEYS: &[&str] = &[
    "fire_stone",
    "water_stone",
    "thunder_stone",
    "leaf_stone",
    "moon_stone",
    "sun_stone",
    "prism_stone",
    "link_cable",
];

/// Trade-held evolution item drop pool (14 canonical trade-with-item evolution items).
pub const TRADE_ITEM_DROP_KEYS: &[&str] = &[
    "kings_rock",
    "metal_coat",
    "dragon_scale",
    "upgrade",
    "deep_sea_tooth",
    "deep_sea_scale",
    "protector",
    "electirizer",
    "magmarizer",
    "dubious_disc",
    "reaper_cloth",
    "prism_scale",
    "sachet",
    "whipped_dream",
];

fn item_usable_in_pokedex(item_key: &str, pokedex: &Pokedex, require_source_enabled: bool) -> bool {
    pokedex.all_species_iter().any(|sp| {
        if require_source_enabled && !pokedex.is_species_enabled(sp.id) {
            return false;
        }
        sp.evolutions.iter().any(|rule| {
            let rule_key = match rule.trigger {
                EvolutionTrigger::Item => rule.item.as_deref(),
                EvolutionTrigger::LinkCable => Some(rule.item.as_deref().unwrap_or("link_cable")),
                EvolutionTrigger::Level => None,
            };
            rule_key == Some(item_key) && pokedex.is_species_enabled(rule.to)
        })
    })
}

/// Returns `(eligible_core_keys, eligible_trade_item_keys)` filtered to items usable under the
/// currently enabled generations in `pokedex`.
pub fn eligible_evolution_drop_pools(pokedex: &Pokedex) -> (Vec<&'static str>, Vec<&'static str>) {
    let core_both: Vec<&'static str> = EVOLUTION_DROP_KEYS
        .iter()
        .copied()
        .filter(|k| item_usable_in_pokedex(k, pokedex, true))
        .collect();
    let trade_both: Vec<&'static str> = TRADE_ITEM_DROP_KEYS
        .iter()
        .copied()
        .filter(|k| item_usable_in_pokedex(k, pokedex, true))
        .collect();

    if !core_both.is_empty() || !trade_both.is_empty() {
        return (core_both, trade_both);
    }

    // Cross-gen single-gen fallback (e.g. Gen 4-only where targets evolve from Gen 1-3 species)
    let core_target: Vec<&'static str> = EVOLUTION_DROP_KEYS
        .iter()
        .copied()
        .filter(|k| item_usable_in_pokedex(k, pokedex, false))
        .collect();
    let trade_target: Vec<&'static str> = TRADE_ITEM_DROP_KEYS
        .iter()
        .copied()
        .filter(|k| item_usable_in_pokedex(k, pokedex, false))
        .collect();
    (core_target, trade_target)
}

/// Rolls a random milestone/streak evolution item weighted 50% core Stones/Link Cable and
/// 50% Trade Items, filtered to items usable in currently enabled generations.
pub fn roll_evolution_drop<R: Rng + ?Sized>(pokedex: &Pokedex, rng: &mut R) -> &'static str {
    let (core, trade) = eligible_evolution_drop_pools(pokedex);
    match (!core.is_empty(), !trade.is_empty()) {
        (true, true) => {
            if rng.random_bool(0.5) {
                core[rng.random_range(0..core.len())]
            } else {
                trade[rng.random_range(0..trade.len())]
            }
        }
        (true, false) => core[rng.random_range(0..core.len())],
        (false, true) => trade[rng.random_range(0..trade.len())],
        (false, false) => EVOLUTION_DROP_KEYS[rng.random_range(0..EVOLUTION_DROP_KEYS.len())],
    }
}
