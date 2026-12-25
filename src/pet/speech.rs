use crate::data::species::PokemonType;
use crate::game::shop::format_price;
use rand::Rng;

/// Event triggers for partner speech bubbles (hybrid Codex-pet dev-buddy + Pokemon type flair).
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

const WORKING_GENERIC: &[&str] = &[
    "On it! Crunching code...",
    "Digging into this task...",
    "Let's squash this bug!",
    "Cooking up a clean fix...",
    "Scanning the codebase...",
    "Locked in—let's build!",
];

const TASK_DONE_GENERIC: &[&str] = &[
    "Task done! Nice work!",
    "Shipped it!",
    "Clean turn, Trainer!",
    "All wrapped up!",
    "That was super effective!",
    "Nailed it!",
];

const COMMIT_GENERIC: &[&str] = &[
    "Committed! History saved!",
    "Clean commit, Trainer!",
    "Milestone locked in!",
    "Another commit in the bag!",
];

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

fn working_type_line(ty: PokemonType) -> &'static str {
    match ty {
        PokemonType::Fire => "Fired up! Working on it!",
        PokemonType::Water => "Going with the flow...",
        PokemonType::Electric => "Zapping through this task!",
        PokemonType::Grass => "Growing a fresh solution...",
        PokemonType::Ice => "Staying cool—analyzing now...",
        PokemonType::Fighting => "Sparring with this bug!",
        PokemonType::Poison => "Neutralizing nasty bugs...",
        PokemonType::Ground => "Building solid foundations...",
        PokemonType::Flying => "Soaring through the files...",
        PokemonType::Psychic => "Reading the stack trace...",
        PokemonType::Bug => "Debugging at full speed!",
        PokemonType::Rock => "Rock-solid focus mode!",
        PokemonType::Ghost => "Hunting phantom bugs...",
        PokemonType::Dragon => "Unleashing full focus!",
        PokemonType::Dark => "Sneaking past edge cases...",
        PokemonType::Steel => "Forging ironclad code...",
        PokemonType::Fairy => "Adding a little magic...",
        PokemonType::Normal => "Steady pace—working on it!",
    }
}

fn task_done_type_line(ty: PokemonType) -> &'static str {
    match ty {
        PokemonType::Fire => "Blazed right through it!",
        PokemonType::Water => "Smooth sailing, Trainer!",
        PokemonType::Electric => "Spark-fast finish!",
        PokemonType::Grass => "Everything's blooming!",
        PokemonType::Ice => "Cool and clean finish!",
        PokemonType::Fighting => "Knockout turn!",
        PokemonType::Poison => "Bug neutralized!",
        PokemonType::Ground => "Solid landing!",
        PokemonType::Flying => "Breezed right past it!",
        PokemonType::Psychic => "Predicted that fix!",
        PokemonType::Bug => "Zero bugs left standing!",
        PokemonType::Rock => "Rock-solid result!",
        PokemonType::Ghost => "Mystery solved!",
        PokemonType::Dragon => "Legendary progress!",
        PokemonType::Dark => "Slick move, Trainer!",
        PokemonType::Steel => "Polished to a shine!",
        PokemonType::Fairy => "Worked like a charm!",
        PokemonType::Normal => "Clean execution!",
    }
}

/// Deterministically selects a speech line for `event` given an optional primary `PokemonType`
/// and `seed` (making dialog selection reproducible in unit tests).
/// Uses only ASCII + egui-supported symbols (`★`, `♥`, `•`, `—`).
pub fn pick_speech(event: SpeechEvent<'_>, primary_type: Option<PokemonType>, seed: u64) -> String {
    let idx = seed as usize;
    // Mix type-specific flair ~35% of the time when a type is available
    let use_type_flair = primary_type.is_some() && (seed % 20) < 7;

    match event {
        SpeechEvent::Working => {
            if use_type_flair
                && let Some(ty) = primary_type
            {
                working_type_line(ty).to_string()
            } else {
                WORKING_GENERIC[idx % WORKING_GENERIC.len()].to_string()
            }
        }
        SpeechEvent::TaskDone { exp, coins } => {
            let lead = if use_type_flair
                && let Some(ty) = primary_type
            {
                task_done_type_line(ty)
            } else {
                TASK_DONE_GENERIC[idx % TASK_DONE_GENERIC.len()]
            };
            format!("{lead}  +{exp} XP (+{})", format_price(coins))
        }
        SpeechEvent::GitCommit { exp, coins } => {
            let lead = COMMIT_GENERIC[idx % COMMIT_GENERIC.len()];
            format!("{lead}  +{exp} XP (+{})", format_price(coins))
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
pub fn random_speech(event: SpeechEvent<'_>, primary_type: Option<PokemonType>) -> String {
    let seed: u64 = rand::thread_rng().r#gen();
    pick_speech(event, primary_type, seed)
}
