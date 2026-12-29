use ratatui::style::Color;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PokemonType {
    Normal,
    Fire,
    Water,
    Electric,
    Grass,
    Ice,
    Fighting,
    Poison,
    Ground,
    Flying,
    Psychic,
    Bug,
    Rock,
    Ghost,
    Dragon,
    Dark,
    Steel,
    Fairy,
}

impl PokemonType {
    pub const ALL: [Self; 18] = [
        Self::Normal,
        Self::Fire,
        Self::Water,
        Self::Electric,
        Self::Grass,
        Self::Ice,
        Self::Fighting,
        Self::Poison,
        Self::Ground,
        Self::Flying,
        Self::Psychic,
        Self::Bug,
        Self::Rock,
        Self::Ghost,
        Self::Dragon,
        Self::Dark,
        Self::Steel,
        Self::Fairy,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "NORMAL",
            Self::Fire => "FIRE",
            Self::Water => "WATER",
            Self::Electric => "ELECTRIC",
            Self::Grass => "GRASS",
            Self::Ice => "ICE",
            Self::Fighting => "FIGHTING",
            Self::Poison => "POISON",
            Self::Ground => "GROUND",
            Self::Flying => "FLYING",
            Self::Psychic => "PSYCHIC",
            Self::Bug => "BUG",
            Self::Rock => "ROCK",
            Self::Ghost => "GHOST",
            Self::Dragon => "DRAGON",
            Self::Dark => "DARK",
            Self::Steel => "STEEL",
            Self::Fairy => "FAIRY",
        }
    }

    pub fn rgb(self) -> (u8, u8, u8) {
        match self {
            Self::Normal => (168, 167, 122),
            Self::Fire => (238, 129, 48),
            Self::Water => (99, 144, 240),
            Self::Electric => (247, 208, 44),
            Self::Grass => (122, 199, 76),
            Self::Ice => (150, 217, 214),
            Self::Fighting => (194, 46, 40),
            Self::Poison => (163, 62, 161),
            Self::Ground => (226, 191, 101),
            Self::Flying => (169, 143, 243),
            Self::Psychic => (249, 85, 135),
            Self::Bug => (166, 185, 26),
            Self::Rock => (182, 161, 54),
            Self::Ghost => (115, 87, 151),
            Self::Dragon => (111, 53, 252),
            Self::Dark => (112, 87, 70),
            Self::Steel => (183, 183, 206),
            Self::Fairy => (214, 133, 173),
        }
    }

    pub fn color(self) -> Color {
        let (r, g, b) = self.rgb();
        Color::Rgb(r, g, b)
    }

    pub fn from_name(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "fire" => Self::Fire,
            "water" => Self::Water,
            "electric" => Self::Electric,
            "grass" => Self::Grass,
            "ice" => Self::Ice,
            "fighting" => Self::Fighting,
            "poison" => Self::Poison,
            "ground" => Self::Ground,
            "flying" => Self::Flying,
            "psychic" => Self::Psychic,
            "bug" => Self::Bug,
            "rock" => Self::Rock,
            "ghost" => Self::Ghost,
            "dragon" => Self::Dragon,
            "dark" => Self::Dark,
            "steel" => Self::Steel,
            "fairy" => Self::Fairy,
            _ => Self::Normal,
        }
    }
}

impl fmt::Display for PokemonType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvolutionTrigger {
    Level,
    Item,
    LinkCable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvolutionRule {
    pub to: u16,
    pub trigger: EvolutionTrigger,
    #[serde(default)]
    pub level: Option<u8>,
    #[serde(default)]
    pub item: Option<String>,
}

impl EvolutionRule {
    pub fn describe(&self, target_name: &str) -> String {
        match self.trigger {
            EvolutionTrigger::Level => {
                format!("Lv {} -> {}", self.level.unwrap_or(16), target_name)
            }
            EvolutionTrigger::Item => {
                let item_label = self
                    .item
                    .as_deref()
                    .map(pretty_item_key)
                    .unwrap_or_else(|| "Stone".to_string());
                format!("{} -> {}", item_label, target_name)
            }
            EvolutionTrigger::LinkCable => format!("Link Cable -> {}", target_name),
        }
    }
}

pub fn pretty_item_key(key: &str) -> String {
    match key {
        "poke_ball" => "Poke Ball".to_string(),
        "great_ball" => "Great Ball".to_string(),
        "ultra_ball" => "Ultra Ball".to_string(),
        "master_ball" => "Master Ball".to_string(),
        "premier_ball" => "Premier Ball".to_string(),
        "heal_ball" => "Heal Ball".to_string(),
        "net_ball" => "Net Ball".to_string(),
        "dive_ball" => "Dive Ball".to_string(),
        "nest_ball" => "Nest Ball".to_string(),
        "repeat_ball" => "Repeat Ball".to_string(),
        "timer_ball" => "Timer Ball".to_string(),
        "luxury_ball" => "Luxury Ball".to_string(),
        "quick_ball" => "Quick Ball".to_string(),
        "dusk_ball" => "Dusk Ball".to_string(),
        "dream_ball" => "Dream Ball".to_string(),
        "beast_ball" => "Beast Ball".to_string(),
        "fast_ball" => "Fast Ball".to_string(),
        "level_ball" => "Level Ball".to_string(),
        "lure_ball" => "Lure Ball".to_string(),
        "heavy_ball" => "Heavy Ball".to_string(),
        "love_ball" => "Love Ball".to_string(),
        "friend_ball" => "Friend Ball".to_string(),
        "moon_ball" => "Moon Ball".to_string(),
        "safari_ball" => "Safari Ball".to_string(),
        "sport_ball" => "Sport Ball".to_string(),
        "cherish_ball" => "Cherish Ball".to_string(),
        "fire_stone" => "Fire Stone".to_string(),
        "water_stone" => "Water Stone".to_string(),
        "thunder_stone" => "Thunder Stone".to_string(),
        "leaf_stone" => "Leaf Stone".to_string(),
        "moon_stone" => "Moon Stone".to_string(),
        "sun_stone" => "Sun Stone".to_string(),
        "prism_stone" => "Prism Stone".to_string(),
        "link_cable" => "Link Cable".to_string(),
        "kings_rock" => "King's Rock".to_string(),
        "metal_coat" => "Metal Coat".to_string(),
        "dragon_scale" => "Dragon Scale".to_string(),
        "upgrade" => "Upgrade".to_string(),
        "deep_sea_tooth" => "Deep Sea Tooth".to_string(),
        "deep_sea_scale" => "Deep Sea Scale".to_string(),
        "protector" => "Protector".to_string(),
        "electirizer" => "Electirizer".to_string(),
        "magmarizer" => "Magmarizer".to_string(),
        "dubious_disc" => "Dubious Disc".to_string(),
        "reaper_cloth" => "Reaper Cloth".to_string(),
        "prism_scale" => "Prism Scale".to_string(),
        "sachet" => "Sachet".to_string(),
        "whipped_dream" => "Whipped Dream".to_string(),
        "everstone" => "Everstone".to_string(),
        other => other
            .split('_')
            .map(|part| {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Species {
    pub id: u16,
    pub name: String,
    #[serde(default)]
    pub slug: String,
    pub generation: u8,
    pub types: Vec<PokemonType>,
    pub catch_rate: u8,
    pub first_stage: bool,
    #[serde(default)]
    pub evolves_from: Option<u16>,
    pub is_legendary: bool,
    #[serde(default)]
    pub evolutions: Vec<EvolutionRule>,
    pub flavor: String,
}

impl Species {
    pub fn primary_type(&self) -> PokemonType {
        self.types.first().copied().unwrap_or(PokemonType::Normal)
    }

    /// Returns the Pokémon Showdown lowercase alphanumeric sprite slug (e.g. `mrmime`, `greattusk`).
    pub fn showdown_slug(&self) -> String {
        if !self.slug.is_empty() {
            return self.slug.clone();
        }
        self.name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect()
    }

    /// Highlights all 27 mainline regional starters (Gen 1–9) plus Pikachu and Eevee.
    pub fn is_featured_starter(&self) -> bool {
        matches!(
            self.id,
            // Gen 1 + iconic classics
            1 | 4 | 7 | 25 | 133
            // Gen 2: Chikorita, Cyndaquil, Totodile
            | 152 | 155 | 158
            // Gen 3: Treecko, Torchic, Mudkip
            | 252 | 255 | 258
            // Gen 4: Turtwig, Chimchar, Piplup
            | 387 | 390 | 393
            // Gen 5: Snivy, Tepig, Oshawott
            | 495 | 498 | 501
            // Gen 6: Chespin, Fennekin, Froakie
            | 650 | 653 | 656
            // Gen 7: Rowlet, Litten, Popplio
            | 722 | 725 | 728
            // Gen 8: Grookey, Scorbunny, Sobble
            | 810 | 813 | 816
            // Gen 9: Sprigatito, Fuecoco, Quaxly
            | 906 | 909 | 912
        )
    }

    /// Returns `true` if this species is a canonical Ultra Beast (#793-#799, #803-#806)
    /// or Paradox Pokémon (#984-#995, #1005-#1006, #1009-#1010, #1020-#1023).
    pub fn is_ultra_beast_or_paradox(&self) -> bool {
        matches!(
            self.id,
            793..=799
                | 803..=806
                | 984..=995
                | 1005..=1006
                | 1009..=1010
                | 1020..=1023
        )
    }
}
