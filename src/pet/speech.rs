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

// ============================================================================
// 5-State Task-Aware Speech Engine (Pokémon Type Flair + Concrete Context)
// Uses strictly ASCII + egui-supported symbols (`★`, `♥`, `•`, `—`).
// ============================================================================

fn starting_lead(ty: PokemonType, alt: bool) -> &'static str {
    match (ty, alt) {
        (PokemonType::Fire, false) => "Fired up on",
        (PokemonType::Fire, true) => "Sparking up",
        (PokemonType::Water, false) => "Diving into",
        (PokemonType::Water, true) => "Flowing into",
        (PokemonType::Electric, false) => "Zapping into",
        (PokemonType::Electric, true) => "Supercharged for",
        (PokemonType::Grass, false) => "Rooting into",
        (PokemonType::Grass, true) => "Sprouting work on",
        (PokemonType::Ice, false) => "Cool focus on",
        (PokemonType::Ice, true) => "Crisp start on",
        (PokemonType::Fighting, false) => "Stepping up for",
        (PokemonType::Fighting, true) => "Ready to tackle",
        (PokemonType::Poison, false) => "Dialing into",
        (PokemonType::Poison, true) => "Brewing a fix for",
        (PokemonType::Ground, false) => "Digging into",
        (PokemonType::Ground, true) => "Laying groundwork for",
        (PokemonType::Flying, false) => "Taking off on",
        (PokemonType::Flying, true) => "Gliding into",
        (PokemonType::Psychic, false) => "Locking onto",
        (PokemonType::Psychic, true) => "Reading into",
        (PokemonType::Bug, false) => "Zeroing in on",
        (PokemonType::Bug, true) => "Buzzing into",
        (PokemonType::Rock, false) => "Solid focus on",
        (PokemonType::Rock, true) => "Locked in on",
        (PokemonType::Ghost, false) => "Phasing into",
        (PokemonType::Ghost, true) => "Tracking down",
        (PokemonType::Dragon, false) => "Charging into",
        (PokemonType::Dragon, true) => "Unleashing focus on",
        (PokemonType::Dark, false) => "Slipping into",
        (PokemonType::Dark, true) => "Sharpening focus on",
        (PokemonType::Steel, false) => "Forging ahead on",
        (PokemonType::Steel, true) => "Locking gears on",
        (PokemonType::Fairy, false) => "Brewing up",
        (PokemonType::Fairy, true) => "Weaving work on",
        (PokemonType::Normal, false) => "Starting",
        (PokemonType::Normal, true) => "Jumping onto",
    }
}

fn doing_prefix(ty: PokemonType, alt: bool) -> &'static str {
    match (ty, alt) {
        (PokemonType::Fire, false) => "Fired up",
        (PokemonType::Fire, true) => "Blazing along",
        (PokemonType::Water, false) => "Smooth flow",
        (PokemonType::Water, true) => "Riding the wave",
        (PokemonType::Electric, false) => "High voltage",
        (PokemonType::Electric, true) => "Spark mode",
        (PokemonType::Grass, false) => "Growing steady",
        (PokemonType::Grass, true) => "In full bloom",
        (PokemonType::Ice, false) => "Staying cool",
        (PokemonType::Ice, true) => "Frost-sharp",
        (PokemonType::Fighting, false) => "Powering through",
        (PokemonType::Fighting, true) => "All in",
        (PokemonType::Poison, false) => "Distilling it",
        (PokemonType::Poison, true) => "Brewing",
        (PokemonType::Ground, false) => "Digging deep",
        (PokemonType::Ground, true) => "Solid footing",
        (PokemonType::Flying, false) => "Soaring along",
        (PokemonType::Flying, true) => "Cruising",
        (PokemonType::Psychic, false) => "Mind locked",
        (PokemonType::Psychic, true) => "Scanning deep",
        (PokemonType::Bug, false) => "Buzzing along",
        (PokemonType::Bug, true) => "Full swarm",
        (PokemonType::Rock, false) => "Rock-solid",
        (PokemonType::Rock, true) => "Steady pace",
        (PokemonType::Ghost, false) => "Phasing through",
        (PokemonType::Ghost, true) => "In the shadows",
        (PokemonType::Dragon, false) => "Full focus",
        (PokemonType::Dragon, true) => "Dragon drive",
        (PokemonType::Dark, false) => "Slick moves",
        (PokemonType::Dark, true) => "Quiet focus",
        (PokemonType::Steel, false) => "Forging ahead",
        (PokemonType::Steel, true) => "Ironclad focus",
        (PokemonType::Fairy, false) => "Working magic",
        (PokemonType::Fairy, true) => "Sparkling along",
        (PokemonType::Normal, false) => "On it",
        (PokemonType::Normal, true) => "Steady pace",
    }
}

fn snag_prefix(ty: PokemonType) -> &'static str {
    match ty {
        PokemonType::Fire => "Sparks flew",
        PokemonType::Water => "Choppy waters",
        PokemonType::Electric => "Short circuit",
        PokemonType::Grass => "Tangled vines",
        PokemonType::Ice => "Staying cool",
        PokemonType::Fighting => "Took a hit",
        PokemonType::Poison => "Bitter snag",
        PokemonType::Ground => "Hit bedrock",
        PokemonType::Flying => "Turbulence",
        PokemonType::Psychic => "Static interference",
        PokemonType::Bug => "Hit a knot",
        PokemonType::Rock => "Rough patch",
        PokemonType::Ghost => "Spooky snag",
        PokemonType::Dragon => "Tough clash",
        PokemonType::Dark => "Tricky trap",
        PokemonType::Steel => "Clang",
        PokemonType::Fairy => "Spell fizzled",
        PokemonType::Normal => "Hit a snag",
    }
}

fn finished_lead(ty: PokemonType, alt: bool) -> &'static str {
    match (ty, alt) {
        (PokemonType::Fire, false) => "Blazed through",
        (PokemonType::Fire, true) => "Torched",
        (PokemonType::Water, false) => "Smooth finish on",
        (PokemonType::Water, true) => "Breezed past",
        (PokemonType::Electric, false) => "Spark-fast finish on",
        (PokemonType::Electric, true) => "Zapped through",
        (PokemonType::Grass, false) => "Freshly wrapped",
        (PokemonType::Grass, true) => "Bloomed through",
        (PokemonType::Ice, false) => "Cool finish on",
        (PokemonType::Ice, true) => "Cleanly iced",
        (PokemonType::Fighting, false) => "Knockout finish on",
        (PokemonType::Fighting, true) => "Crushed",
        (PokemonType::Poison, false) => "Cleanly resolved",
        (PokemonType::Poison, true) => "Neutralized",
        (PokemonType::Ground, false) => "Solid landing on",
        (PokemonType::Ground, true) => "Grounded",
        (PokemonType::Flying, false) => "Breezed through",
        (PokemonType::Flying, true) => "Soared past",
        (PokemonType::Psychic, false) => "Nailed",
        (PokemonType::Psychic, true) => "Solved",
        (PokemonType::Bug, false) => "Zipped through",
        (PokemonType::Bug, true) => "Wrapped up",
        (PokemonType::Rock, false) => "Rock-solid finish on",
        (PokemonType::Rock, true) => "Locked down",
        (PokemonType::Ghost, false) => "Solved",
        (PokemonType::Ghost, true) => "Cleared",
        (PokemonType::Dragon, false) => "Legendary finish on",
        (PokemonType::Dragon, true) => "Dominated",
        (PokemonType::Dark, false) => "Slick finish on",
        (PokemonType::Dark, true) => "Outsmarted",
        (PokemonType::Steel, false) => "Polished",
        (PokemonType::Steel, true) => "Forged",
        (PokemonType::Fairy, false) => "Charmed through",
        (PokemonType::Fairy, true) => "Sparkled through",
        (PokemonType::Normal, false) => "Finished",
        (PokemonType::Normal, true) => "Wrapped up",
    }
}

/// Deterministically builds a concrete, task-aware speech line across all 5 task phases
/// (`Starting`, `Doing`, `HitSnag`, `Finished`, `Committed`) using Pokémon-type flair
/// and honest context fallback (`Ticket -> Topic/File/Step -> Repo/App`).
pub fn pick_task_speech(
    event: TaskSpeechEvent<'_>,
    primary_type: Option<PokemonType>,
    seed: u64,
) -> (String, SpeechTone) {
    let ty = primary_type.unwrap_or(PokemonType::Normal);
    let alt = (seed % 2) == 1;

    match event {
        TaskSpeechEvent::Starting { ctx } => {
            let pfx = ctx.provider_prefix();
            let lead = starting_lead(ty, alt);
            let subj = ctx.subject_label(true);
            (format!("{pfx}{lead} {subj}!"), SpeechTone::Normal)
        }
        TaskSpeechEvent::Doing { ctx } => {
            let pfx = ctx.provider_prefix();
            let lead = doing_prefix(ty, alt);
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
                format!("{lead} with you in {}...", ctx.app_name)
            };
            (format!("{pfx}{body}"), SpeechTone::Normal)
        }
        TaskSpeechEvent::HitSnag { ctx } => {
            let pfx = ctx.provider_prefix();
            let lead = snag_prefix(ty);
            let snag = ctx.snag.as_deref().unwrap_or("command failed");
            let subj = ctx.subject_label(false);
            (format!("{pfx}{lead} — {snag} on {subj}!"), SpeechTone::Snag)
        }
        TaskSpeechEvent::Finished { ctx, exp, coins } => {
            let pfx = ctx.provider_prefix();
            let lead = finished_lead(ty, alt);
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
            (
                format!("{pfx}{lead} {subj}!  +{exp} XP (+{})", format_price(coins)),
                SpeechTone::Done,
            )
        }
        TaskSpeechEvent::Committed { ctx, exp, coins } => {
            let pfx = ctx.provider_prefix();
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
            (
                format!(
                    "{pfx}Committed {detail}!  +{exp} XP (+{})",
                    format_price(coins)
                ),
                SpeechTone::Done,
            )
        }
    }
}

/// Picks a randomized 5-state task-aware speech line using thread-local RNG.
pub fn random_task_speech(
    event: TaskSpeechEvent<'_>,
    primary_type: Option<PokemonType>,
) -> (String, SpeechTone) {
    let seed: u64 = rand::thread_rng().r#gen();
    pick_task_speech(event, primary_type, seed)
}
