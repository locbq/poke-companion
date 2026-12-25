#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemCategory {
    PokeBall,
    EvolutionStone,
    HeldItem,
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
        description: "Standard ball (1.0x catch rate) for catching wild Pokemon.",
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
        description: "Universal Gen 2-9 special evolution stone (Shiny/Dusk/Dawn/Ice & held items).",
    },
    ShopItem {
        key: "link_cable",
        name: "Link Cable",
        price: 2500,
        category: ItemCategory::EvolutionStone,
        description: "Triggers trade evolutions (Kadabra, Machoke, Graveler, Haunter).",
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

pub fn ball_catch_multiplier(ball_key: &str) -> f64 {
    match ball_key {
        "ultra_ball" => 2.4,
        "great_ball" => 1.6,
        _ => 1.0,
    }
}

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
