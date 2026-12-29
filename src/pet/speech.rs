use crate::data::species::PokemonType;
use crate::game::shop::format_price;
use crate::signals::task_context::{TaskContext, truncate_words};
use rand::Rng;

/// Visual accent tone for comic speech bubbles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpeechTone {
    #[default]
    Normal,
    Milestone,
    Snag,
    Done,
}

impl SpeechTone {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Milestone => "milestone",
            Self::Snag => "snag",
            Self::Done => "done",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "milestone" => Self::Milestone,
            "snag" => Self::Snag,
            "done" => Self::Done,
            _ => Self::Normal,
        }
    }
}

/// Event triggers for partner speech bubbles (game events + classic fallback).
#[derive(Debug, Clone, Copy)]
pub enum SpeechEvent<'a> {
    Working,
    TaskDone { exp: u64, coins: i64 },
    GitCommit { exp: u64, coins: i64 },
    WildSpawn { name: &'a str, is_shiny: bool },
    WildFled { name: &'a str },
    WildCaught { name: &'a str },
    BrokeFree { name: &'a str },
    Petted { friendship: u16 },
    LevelUp { level: u8 },
    EvolveReady { level: u8 },
    Evolved { new_name: &'a str },
    Napping,
    ItemDrop { label: &'a str },
}

/// 5-state task-aware speech triggers carrying concrete ticket, topic, tool, or app context.
#[derive(Debug, Clone, Copy)]
pub enum TaskSpeechEvent<'a> {
    Starting { ctx: &'a TaskContext },
    Doing { ctx: &'a TaskContext },
    HitSnag { ctx: &'a TaskContext },
    Finished { ctx: &'a TaskContext, exp: u64, coins: i64 },
    Committed { ctx: &'a TaskContext, exp: u64, coins: i64 },
}

const PETTED_LINES: &[&str] = &[
    "Hehe, that tickles!",
    "Best Trainer ever!",
    "Feeling pumped!",
    "Ready to code together!",
];

const NAPPING_LINES: &[&str] = &[
    "Zzz... dreaming of Rare Candies...",
    "Zzz... standby mode...",
    "Zzz... resting my eyes...",
];

// ============================================================================
// Iconic Pokémon Move Pools (All 18 Types, Gen 1-9 + Signature Fan-Favorites)
// Formatted in classic Game Boy ALL CAPS (strictly ASCII).
// ============================================================================

const NORMAL_MOVES: &[&str] = &[
    "HYPER BEAM",
    "GIGA IMPACT",
    "EXTREME SPEED",
    "QUICK ATTACK",
    "BODY SLAM",
    "DOUBLE-EDGE",
    "TRI ATTACK",
    "SWIFT",
    "SLASH",
    "BOOMBURST",
    "JUDGMENT",
    "TACKLE",
];

const FIRE_MOVES: &[&str] = &[
    "FLAMETHROWER",
    "FIRE BLAST",
    "FLARE BLITZ",
    "BLAST BURN",
    "SACRED FIRE",
    "OVERHEAT",
    "HEAT WAVE",
    "EMBER",
    "LAVA PLUME",
    "BLUE FLARE",
    "PYRO BALL",
    "TORCH SONG",
];

const WATER_MOVES: &[&str] = &[
    "HYDRO PUMP",
    "SURF",
    "HYDRO CANNON",
    "WATER PULSE",
    "SCALD",
    "AQUA JET",
    "WATERFALL",
    "ORIGIN PULSE",
    "WATER SHURIKEN",
    "LIQUIDATION",
    "MUDDY WATER",
    "BUBBLE BEAM",
];

const ELECTRIC_MOVES: &[&str] = &[
    "THUNDERBOLT",
    "THUNDER",
    "VOLT TACKLE",
    "VOLT SWITCH",
    "WILD CHARGE",
    "DISCHARGE",
    "THUNDER PUNCH",
    "ZAP CANNON",
    "ELECTRO BALL",
    "BOLT STRIKE",
    "PLASMA FISTS",
    "SPARK",
];

const GRASS_MOVES: &[&str] = &[
    "SOLAR BEAM",
    "RAZOR LEAF",
    "FRENZY PLANT",
    "LEAF BLADE",
    "ENERGY BALL",
    "GIGA DRAIN",
    "LEAF STORM",
    "WOOD HAMMER",
    "PETAL BLIZZARD",
    "VINE WHIP",
    "FLOWER TRICK",
    "SEED FLARE",
];

const ICE_MOVES: &[&str] = &[
    "ICE BEAM",
    "BLIZZARD",
    "ICE PUNCH",
    "ICE SHARD",
    "ICICLE CRASH",
    "FREEZE-DRY",
    "SHEER COLD",
    "FROST BREATH",
    "GLACIATE",
    "GLACIAL LANCE",
    "AURORA BEAM",
    "AVALANCHE",
];

const FIGHTING_MOVES: &[&str] = &[
    "CLOSE COMBAT",
    "AURA SPHERE",
    "DYNAMIC PUNCH",
    "FOCUS BLAST",
    "HIGH JUMP KICK",
    "MACH PUNCH",
    "CROSS CHOP",
    "DRAIN PUNCH",
    "SACRED SWORD",
    "COLLISION COURSE",
    "BRICK BREAK",
    "SEISMIC TOSS",
];

const POISON_MOVES: &[&str] = &[
    "SLUDGE BOMB",
    "SLUDGE WAVE",
    "GUNK SHOT",
    "POISON JAB",
    "VENOSHOCK",
    "CROSS POISON",
    "ACID SPRAY",
    "BELCH",
    "POISON FANG",
    "MALIGNANT CHAIN",
    "DIRE CLAW",
];

const GROUND_MOVES: &[&str] = &[
    "EARTHQUAKE",
    "EARTH POWER",
    "DIG",
    "BULLDOZE",
    "HIGH HORSEPOWER",
    "DRILL RUN",
    "FISSURE",
    "PRECIPICE BLADES",
    "THOUSAND ARROWS",
    "HEADLONG RUSH",
    "SCORCHING SANDS",
    "MUD SHOT",
];

const FLYING_MOVES: &[&str] = &[
    "BRAVE BIRD",
    "AIR SLASH",
    "HURRICANE",
    "AERIAL ACE",
    "FLY",
    "SKY ATTACK",
    "ACROBATICS",
    "AEROBLAST",
    "DRAGON ASCENT",
    "OBLIVION WING",
    "DRILL PECK",
    "WING ATTACK",
];

const PSYCHIC_MOVES: &[&str] = &[
    "PSYCHIC",
    "PSYSHOCK",
    "PSYSTRIKE",
    "PSYBEAM",
    "FUTURE SIGHT",
    "ZEN HEADBUTT",
    "EXTRASENSORY",
    "PSYCHO CUT",
    "PSYCHO BOOST",
    "LUSTER PURGE",
    "PHOTON GEYSER",
    "EXPANDING FORCE",
];

const BUG_MOVES: &[&str] = &[
    "BUG BUZZ",
    "X-SCISSOR",
    "MEGAHORN",
    "U-TURN",
    "FIRST IMPRESSION",
    "SIGNAL BEAM",
    "LEECH LIFE",
    "PIN MISSILE",
    "SILVER WIND",
    "ATTACK ORDER",
    "POLLEN PUFF",
];

const ROCK_MOVES: &[&str] = &[
    "STONE EDGE",
    "ROCK SLIDE",
    "POWER GEM",
    "HEAD SMASH",
    "ROCK WRECKER",
    "ANCIENT POWER",
    "ROCK BLAST",
    "METEOR BEAM",
    "DIAMOND STORM",
    "ACCELEROCK",
    "ROCK TOMB",
];

const GHOST_MOVES: &[&str] = &[
    "SHADOW BALL",
    "SHADOW CLAW",
    "SHADOW SNEAK",
    "PHANTOM FORCE",
    "HEX",
    "NIGHT SHADE",
    "POLTERGEIST",
    "SHADOW FORCE",
    "MOONGEIST BEAM",
    "ASTRAL BARRAGE",
    "BITTER BLADE",
    "SPECTRAL THIEF",
];

const DRAGON_MOVES: &[&str] = &[
    "DRAGON PULSE",
    "DRACO METEOR",
    "DRAGON CLAW",
    "OUTRAGE",
    "DRAGON BREATH",
    "DRAGON RUSH",
    "ROAR OF TIME",
    "SPACIAL REND",
    "DRAGON DARTS",
    "DRAGON TAIL",
    "SCALE SHOT",
    "CORE ENFORCER",
];

const DARK_MOVES: &[&str] = &[
    "DARK PULSE",
    "CRUNCH",
    "NIGHT SLASH",
    "SUCKER PUNCH",
    "FOUL PLAY",
    "KNOCK OFF",
    "PURSUIT",
    "THROAT CHOP",
    "DARKEST LARIAT",
    "WICKED BLOW",
    "KOWTOW CLEAVE",
    "BITE",
];

const STEEL_MOVES: &[&str] = &[
    "FLASH CANNON",
    "IRON TAIL",
    "METEOR MASH",
    "IRON HEAD",
    "BULLET PUNCH",
    "STEEL WING",
    "HEAVY SLAM",
    "GYRO BALL",
    "SUNSTEEL STRIKE",
    "BEHEMOTH BLADE",
    "MAKE IT RAIN",
    "DOOM DESIRE",
];

const FAIRY_MOVES: &[&str] = &[
    "MOONBLAST",
    "DAZZLING GLEAM",
    "PLAY ROUGH",
    "DRAINING KISS",
    "DISARMING VOICE",
    "FAIRY WIND",
    "SPIRIT BREAK",
    "LIGHT OF RUIN",
    "FLEUR CANNON",
    "STRANGE STEAM",
    "MISTY EXPLOSION",
];

/// Returns the curated iconic move pool (classic Game Boy ALL CAPS) for `ty`.
pub fn moves_for_type(ty: PokemonType) -> &'static [&'static str] {
    match ty {
        PokemonType::Normal => NORMAL_MOVES,
        PokemonType::Fire => FIRE_MOVES,
        PokemonType::Water => WATER_MOVES,
        PokemonType::Electric => ELECTRIC_MOVES,
        PokemonType::Grass => GRASS_MOVES,
        PokemonType::Ice => ICE_MOVES,
        PokemonType::Fighting => FIGHTING_MOVES,
        PokemonType::Poison => POISON_MOVES,
        PokemonType::Ground => GROUND_MOVES,
        PokemonType::Flying => FLYING_MOVES,
        PokemonType::Psychic => PSYCHIC_MOVES,
        PokemonType::Bug => BUG_MOVES,
        PokemonType::Rock => ROCK_MOVES,
        PokemonType::Ghost => GHOST_MOVES,
        PokemonType::Dragon => DRAGON_MOVES,
        PokemonType::Dark => DARK_MOVES,
        PokemonType::Steel => STEEL_MOVES,
        PokemonType::Fairy => FAIRY_MOVES,
    }
}

/// SplitMix64 finalizer so type, move, and template choices derived from one `seed` are independent.
fn mix_u64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Deterministically selects one of the partner's types (equal 50/50 split for dual-types,
/// falling back to `PokemonType::Normal` when no partner type is provided) and picks a move
/// from that type's pool.
pub fn pick_move(partner_types: &[PokemonType], seed: u64) -> &'static str {
    let ty = if partner_types.is_empty() {
        PokemonType::Normal
    } else {
        partner_types[(mix_u64(seed) as usize) % partner_types.len()]
    };
    let pool = moves_for_type(ty);
    pool[(mix_u64(seed ^ 0xA5A5_5A5A_1234_5678) as usize) % pool.len()]
}

fn pick_template(seed: u64, count: usize) -> usize {
    (mix_u64(seed ^ 0x5A5A_A5A5_8765_4321) as usize) % count
}

/// Deterministically selects a speech line for `event` given the partner's `PokemonType` slice
/// (empty falls back to `Normal`) and `seed` (making dialog selection reproducible in unit tests).
/// Uses only ASCII + egui-supported symbols (`★`, `♥`, `•`, `—`).
pub fn pick_speech(
    event: SpeechEvent<'_>,
    partner_types: &[PokemonType],
    seed: u64,
) -> String {
    let idx = seed as usize;

    match event {
        SpeechEvent::Working => {
            let mv = pick_move(partner_types, seed);
            match pick_template(seed, 3) {
                0 => format!("Used {mv}!"),
                1 => format!("Unleashed {mv}!"),
                _ => format!("Charged up {mv}!"),
            }
        }
        SpeechEvent::TaskDone { exp, coins } => {
            let mv = pick_move(partner_types, seed);
            let reward = format!("+{exp} XP (+{})", format_price(coins));
            match pick_template(seed, 3) {
                0 => format!("{mv} was super effective!  {reward}"),
                1 => format!("A critical hit with {mv}!  {reward}"),
                _ => format!("{mv} landed cleanly!  {reward}"),
            }
        }
        SpeechEvent::GitCommit { exp, coins } => {
            let mv = pick_move(partner_types, seed);
            let reward = format!("+{exp} XP (+{})", format_price(coins));
            match pick_template(seed, 3) {
                0 => format!("A critical hit! {mv} locked in the commit!  {reward}"),
                1 => format!("Used {mv} — commit saved!  {reward}"),
                _ => format!("{mv} was super effective — committed!  {reward}"),
            }
        }
        SpeechEvent::WildSpawn { name, is_shiny } => {
            if is_shiny {
                format!("★ Shiny {name} spotted!")
            } else if idx.is_multiple_of(2) {
                format!("Whoa! Wild {name} appeared!")
            } else {
                format!("Wild {name} is in the tall grass!")
            }
        }
        SpeechEvent::WildFled { name } => {
            if idx.is_multiple_of(2) {
                format!("Wild {name} wandered off...")
            } else {
                format!("{name} got tired of waiting...")
            }
        }
        SpeechEvent::WildCaught { name } => {
            if idx.is_multiple_of(2) {
                format!("★ Caught {name}! Welcome aboard!")
            } else {
                format!("★ Gotcha! {name} joined us!")
            }
        }
        SpeechEvent::BrokeFree { name } => {
            if idx.is_multiple_of(2) {
                format!("Oh no! {name} broke free!")
            } else {
                format!("{name} popped out! Try again!")
            }
        }
        SpeechEvent::Petted { friendship } => {
            let lead = PETTED_LINES[idx % PETTED_LINES.len()];
            format!("{lead} ♥ ({friendship}/255)")
        }
        SpeechEvent::LevelUp { level } => format!("★ LEVEL UP! Reached Lv.{level}!"),
        SpeechEvent::EvolveReady { level } => {
            format!("★ Lv.{level}! Ready to Evolve!")
        }
        SpeechEvent::Evolved { new_name } => format!("★ Evolved into {new_name}!"),
        SpeechEvent::Napping => NAPPING_LINES[idx % NAPPING_LINES.len()].to_string(),
        SpeechEvent::ItemDrop { label } => format!("Nice! Dropped {label}!"),
    }
}

/// Picks a randomized speech line for `event` using thread-local RNG.
pub fn random_speech(event: SpeechEvent<'_>, partner_types: &[PokemonType]) -> String {
    let seed: u64 = rand::thread_rng().r#gen();
    pick_speech(event, partner_types, seed)
}

// ============================================================================
// 5-State Task-Aware Speech Engine (Classic Battle Narrator + Real Moves)
// Uses strictly ASCII + egui-supported symbols (`★`, `♥`, `•`, `—`).
// ============================================================================

/// Deterministically builds a concrete, task-aware battle-narrator speech line across all 5 task
/// phases (`Starting`, `Doing`, `HitSnag`, `Finished`, `Committed`) using randomized Pokémon moves
/// drawn equally across all of `partner_types` (defaulting to `Normal` when empty) and honest
/// context fallback (`Ticket -> Topic/File/Step -> Repo/App`).
pub fn pick_task_speech(
    event: TaskSpeechEvent<'_>,
    partner_types: &[PokemonType],
    seed: u64,
) -> (String, SpeechTone) {
    let mv = pick_move(partner_types, seed);
    let tmpl = pick_template(seed, 3);

    match event {
        TaskSpeechEvent::Starting { ctx } => {
            let pfx = ctx.provider_prefix();
            let has_target =
                ctx.ticket.is_some() || ctx.topic.is_some() || ctx.repo_name.is_some();
            let line = if has_target {
                let subj = ctx.subject_label(true);
                match tmpl {
                    0 => format!("{pfx}Used {mv} on {subj}!"),
                    1 => format!("{pfx}Unleashed {mv} on {subj}!"),
                    _ => format!("{pfx}Struck {subj} with {mv}!"),
                }
            } else {
                match tmpl {
                    0 => format!("{pfx}Used {mv} in {}!", ctx.app_name),
                    1 => format!("{pfx}Unleashed {mv} in {}!", ctx.app_name),
                    _ => format!("{pfx}Charged up {mv} in {}!", ctx.app_name),
                }
            };
            (line, SpeechTone::Normal)
        }
        TaskSpeechEvent::Doing { ctx } => {
            let pfx = ctx.provider_prefix();
            let lead = match tmpl {
                0 => format!("Used {mv}"),
                1 => format!("Chained {mv}"),
                _ => format!("Kept up {mv}"),
            };
            let body = if let Some(ref action) = ctx.action {
                let act_phrase = action.short_phrase();
                match (ctx.ticket.as_deref(), ctx.topic.as_deref(), ctx.repo_name.as_deref()) {
                    (Some(tk), _, _) => format!("{lead} — {act_phrase} for {tk}..."),
                    (None, Some(tp), _) => {
                        let short_tp = truncate_words(tp, 72);
                        format!("{lead} — {act_phrase} ({short_tp})...")
                    }
                    (None, None, Some(repo)) => format!("{lead} — {act_phrase} in {repo}..."),
                    (None, None, None) => format!("{lead} — {act_phrase}..."),
                }
            } else if ctx.ticket.is_some() || ctx.topic.is_some() {
                let subj = ctx.subject_label(true);
                format!("{lead} on {subj}...")
            } else {
                // Honest active-app fallback (never fake "Let's squash this bug!")
                format!("{lead} in {}...", ctx.app_name)
            };
            (format!("{pfx}{body}"), SpeechTone::Normal)
        }
        TaskSpeechEvent::HitSnag { ctx } => {
            let pfx = ctx.provider_prefix();
            let snag = ctx.snag.as_deref().unwrap_or("command failed");
            let subj = ctx.subject_label(false);
            let line = match tmpl {
                0 => format!("{pfx}{mv} missed! — {snag} on {subj}!"),
                1 => format!("{pfx}{mv} wasn't very effective... — {snag} on {subj}!"),
                _ => format!("{pfx}Recoil from {mv}! — {snag} on {subj}!"),
            };
            (line, SpeechTone::Snag)
        }
        TaskSpeechEvent::Finished { ctx, exp, coins } => {
            let pfx = ctx.provider_prefix();
            let reward = format!("+{exp} XP (+{})", format_price(coins));
            let has_target =
                ctx.ticket.is_some() || ctx.topic.is_some() || ctx.repo_name.is_some();
            let line = if has_target {
                let subj = match (ctx.ticket.as_deref(), ctx.topic.as_deref()) {
                    (Some(tk), Some(tp)) if tp.chars().count() <= 64 => format!("{tk} ({tp})"),
                    (Some(tk), Some(tp)) => format!("{tk} ({})", truncate_words(tp, 64)),
                    (Some(tk), None) => tk.to_string(),
                    (None, Some(tp)) => truncate_words(tp, 84),
                    (None, None) => ctx
                        .repo_name
                        .clone()
                        .unwrap_or_else(|| ctx.app_name.clone()),
                };
                match tmpl {
                    0 => format!("{pfx}{mv} was super effective on {subj}!  {reward}"),
                    1 => format!("{pfx}A critical hit! {mv} cleared {subj}!  {reward}"),
                    _ => format!("{pfx}{mv} KO'd {subj}!  {reward}"),
                }
            } else {
                match tmpl {
                    0 => format!("{pfx}{mv} was super effective in {}!  {reward}", ctx.app_name),
                    1 => format!("{pfx}A critical hit with {mv} in {}!  {reward}", ctx.app_name),
                    _ => format!("{pfx}{mv} finished strong in {}!  {reward}", ctx.app_name),
                }
            };
            (line, SpeechTone::Done)
        }
        TaskSpeechEvent::Committed { ctx, exp, coins } => {
            let pfx = ctx.provider_prefix();
            let reward = format!("+{exp} XP (+{})", format_price(coins));
            let detail = match (ctx.ticket.as_deref(), ctx.commit_subject.as_deref()) {
                (Some(tk), Some(subj)) => {
                    if subj.to_ascii_lowercase().contains(&tk.to_ascii_lowercase()) {
                        truncate_words(subj, 110)
                    } else {
                        format!("{tk}: {}", truncate_words(subj, 96))
                    }
                }
                (Some(tk), None) => tk.to_string(),
                (None, Some(subj)) => truncate_words(subj, 110),
                (None, None) => ctx
                    .repo_name
                    .clone()
                    .unwrap_or_else(|| ctx.app_name.clone()),
            };
            let line = match tmpl {
                0 => format!("{pfx}A critical hit! {mv} committed {detail}!  {reward}"),
                1 => format!("{pfx}Used {mv} — committed {detail}!  {reward}"),
                _ => format!("{pfx}{mv} was super effective — committed {detail}!  {reward}"),
            };
            (line, SpeechTone::Done)
        }
    }
}

/// Picks a randomized 5-state task-aware speech line using thread-local RNG.
pub fn random_task_speech(
    event: TaskSpeechEvent<'_>,
    partner_types: &[PokemonType],
) -> (String, SpeechTone) {
    let seed: u64 = rand::thread_rng().r#gen();
    pick_task_speech(event, partner_types, seed)
}
