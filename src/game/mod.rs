pub mod encounter;
pub mod evolution;
pub mod shop;

use crate::config::{AppConfig, PacingPreset};
use crate::data::Pokedex;
use crate::data::species::pretty_item_key;
use crate::db::models::{CaughtPokemon, TrainerSnapshot, WildEncounter};
use crate::db::{
    Store, add_inventory, get_meta, log_activity, mark_pokedex, now_iso, set_meta,
};
use anyhow::{Result, bail};
use chrono::{Local, NaiveDate};
use encounter::{
    CatchOutcome, evaluate_catch_attempt, roll_wild_encounter, wild_remaining_secs,
};
use evolution::{PendingEvolution, check_level_evolution};
use rand::Rng;
use rusqlite::params;
use shop::{EVOLUTION_DROP_KEYS, find_shop_item, format_coins};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskSignalKind {
    AiTurn,
    ToolBurst,
    GitCommit,
    GitDiff,
}

impl TaskSignalKind {
    pub fn key(self) -> &'static str {
        match self {
            Self::AiTurn => "turn",
            Self::ToolBurst => "tool",
            Self::GitCommit => "commit",
            Self::GitDiff => "diff",
        }
    }

    pub fn base_exp(self) -> u64 {
        match self {
            Self::AiTurn => 28,
            Self::ToolBurst => 12,
            Self::GitCommit => 90,
            Self::GitDiff => 25,
        }
    }

    pub fn base_coins(self) -> i64 {
        match self {
            Self::AiTurn => 40,
            Self::ToolBurst => 15,
            Self::GitCommit => 150,
            Self::GitDiff => 40,
        }
    }

    pub fn milestone_points(self) -> u32 {
        match self {
            Self::AiTurn => 18,
            Self::ToolBurst => 6,
            Self::GitCommit => 48,
            Self::GitDiff => 14,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AwardResult {
    pub exp_gained: u64,
    pub coins_gained: i64,
    #[allow(dead_code)]
    pub old_level: u8,
    pub new_level: u8,
    pub leveled_up: bool,
    pub pending_evolution: Option<PendingEvolution>,
    pub spawned_encounter: Option<WildEncounter>,
    pub fled_encounter_name: Option<String>,
    pub dropped_items: Vec<(String, u32)>,
    pub streak_days: u32,
}

/// Smooth Pokemon leveling curve tuned to balanced daily-driver coding pacing:
/// Lv 5 = 225, Lv 6 = 331 (+106 XP), Lv 16 = 2,867 (~1-2 workdays), Lv 36 = 19,699 (~1-2 weeks).
pub fn exp_for_level(level: u8) -> u64 {
    if level <= 1 {
        return 0;
    }
    let l = level as u64;
    8 * l * l + (l * l * l) / 5
}

pub fn level_for_exp(exp: u64) -> u8 {
    let mut lvl: u8 = 1;
    while lvl < 100 && exp >= exp_for_level(lvl + 1) {
        lvl += 1;
    }
    lvl
}

pub fn exp_progress_in_level(mon: &CaughtPokemon) -> (u64, u64) {
    if mon.level >= 100 {
        return (1, 1);
    }
    let floor = exp_for_level(mon.level);
    let next = exp_for_level(mon.level + 1);
    let into = mon.exp.saturating_sub(floor);
    let span = next.saturating_sub(floor).max(1);
    (into.min(span), span)
}

pub fn streak_multiplier(streak_days: u32) -> f64 {
    let bonus_days = streak_days.saturating_sub(1).min(10) as f64;
    1.0 + bonus_days * 0.05
}

pub struct GameEngine;

impl GameEngine {
    /// Creates the trainer's starter partner at classic Lv 5 with starter Poké Balls.
    pub fn choose_starter(
        store: &mut Store,
        pokedex: &Pokedex,
        species_id: u16,
        nickname: Option<String>,
        shiny_odds_denom: u32,
    ) -> Result<CaughtPokemon> {
        let species = pokedex
            .get(species_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown starter species #{species_id}"))?;
        if !species.first_stage {
            bail!("{} is not a first-stage Pokemon", species.name);
        }

        let mut rng = rand::thread_rng();
        let is_shiny = rng.gen_range(0..shiny_odds_denom.max(1)) == 0;
        let level = 5u8;
        let exp = exp_for_level(level);
        let now = now_iso();
        let today = Local::now().format("%Y-%m-%d").to_string();

        let id = store.transact(|tx| {
            tx.execute(
                "INSERT INTO pokemon (species_id, nickname, level, exp, is_shiny, friendship, everstone, caught_at, caught_via)
                 VALUES (?1, ?2, ?3, ?4, ?5, 35, 0, ?6, 'starter')",
                params![
                    species_id as i64,
                    nickname.as_deref().filter(|s| !s.trim().is_empty()),
                    level as i64,
                    exp as i64,
                    if is_shiny { 1 } else { 0 },
                    now
                ],
            )?;
            let new_id = tx.last_insert_rowid();
            set_meta(tx, "active_pokemon_id", &new_id.to_string())?;
            set_meta(tx, "last_active_date", &today)?;
            set_meta(tx, "streak_days", "1")?;
            set_meta(tx, "best_streak", "1")?;
            mark_pokedex(tx, species_id, true, is_shiny)?;
            add_inventory(tx, "poke_ball", 5)?;
            log_activity(
                tx,
                "poke",
                "starter",
                0,
                0,
                &format!("Chose {} as starter partner!", species.name),
            )?;
            Ok(new_id)
        })?;

        let snap = store.load_snapshot()?;
        snap.box_pokemon
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| anyhow::anyhow!("Failed to load newly created starter"))
    }

    /// Awards EXP, PokéCoins, streak updates, milestone drops, and wild encounter rolls.
    pub fn award_signal(
        store: &mut Store,
        pokedex: &Pokedex,
        config: &AppConfig,
        provider: &str,
        kind: TaskSignalKind,
        summary: &str,
    ) -> Result<AwardResult> {
        let pacing: PacingPreset = config.gameplay.pacing;
        let today = Local::now().date_naive();
        let today_str = today.format("%Y-%m-%d").to_string();

        let snap_before = store.load_snapshot()?;
        let Some(ref partner) = snap_before.active_partner else {
            return Ok(AwardResult::default());
        };
        let partner = partner.clone();
        let caught_count = snap_before.caught_species_count();
        let existing_wild = snap_before.wild_encounter.clone();
        let existing_expired = existing_wild
            .as_ref()
            .is_some_and(|w| wild_remaining_secs(w, pokedex).is_some_and(|rem| rem <= 0));
        let has_existing_encounter = existing_wild.is_some() && !existing_expired;

        let mut rng = rand::thread_rng();
        let mut out = AwardResult {
            old_level: partner.level,
            new_level: partner.level,
            ..Default::default()
        };

        store.transact(|tx| {
            // Update daily streak
            let prev_date_str = get_meta(tx, "last_active_date")?;
            let mut streak = get_meta(tx, "streak_days")?
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            let mut best = get_meta(tx, "best_streak")?
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);

            let streak_advanced = match prev_date_str
                .as_deref()
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
            {
                Some(prev) if prev == today => false,
                Some(prev) if (today - prev).num_days() == 1 => {
                    streak = streak.saturating_add(1);
                    true
                }
                _ => {
                    streak = 1;
                    true
                }
            };

            if streak > best {
                best = streak;
            }
            set_meta(tx, "last_active_date", &today_str)?;
            set_meta(tx, "streak_days", &streak.to_string())?;
            set_meta(tx, "best_streak", &best.to_string())?;
            out.streak_days = streak;

            // Streak milestone drops when stepping into a new day
            if streak_advanced {
                match streak {
                    3 => {
                        add_inventory(tx, "great_ball", 2)?;
                        out.dropped_items.push(("great_ball".to_string(), 2));
                    }
                    7 => {
                        add_inventory(tx, "ultra_ball", 2)?;
                        let stone =
                            EVOLUTION_DROP_KEYS[rng.gen_range(0..EVOLUTION_DROP_KEYS.len())];
                        add_inventory(tx, stone, 1)?;
                        out.dropped_items.push(("ultra_ball".to_string(), 2));
                        out.dropped_items.push((stone.to_string(), 1));
                    }
                    d if d > 7 && d % 7 == 0 => {
                        add_inventory(tx, "ultra_ball", 2)?;
                        let stone =
                            EVOLUTION_DROP_KEYS[rng.gen_range(0..EVOLUTION_DROP_KEYS.len())];
                        add_inventory(tx, stone, 1)?;
                        out.dropped_items.push(("ultra_ball".to_string(), 2));
                        out.dropped_items.push((stone.to_string(), 1));
                    }
                    _ => {}
                }
            }

            let mult = pacing.exp_multiplier() * streak_multiplier(streak);
            let exp_gain = ((kind.base_exp() as f64) * mult).round().max(1.0) as u64;
            let coins_gain = kind.base_coins();

            let new_exp = partner.exp.saturating_add(exp_gain);
            let new_level = level_for_exp(new_exp);
            let new_friendship = partner.friendship.saturating_add(1).min(255);

            tx.execute(
                "UPDATE pokemon SET exp = ?1, level = ?2, friendship = ?3 WHERE id = ?4",
                params![new_exp as i64, new_level as i64, new_friendship as i64, partner.id],
            )?;

            let cur_coins = get_meta(tx, "pokecoins")?
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            set_meta(tx, "pokecoins", &(cur_coins + coins_gain).to_string())?;

            let cur_total_exp = get_meta(tx, "total_exp_earned")?
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            set_meta(
                tx,
                "total_exp_earned",
                &(cur_total_exp + exp_gain).to_string(),
            )?;

            if matches!(kind, TaskSignalKind::AiTurn | TaskSignalKind::GitCommit) {
                let tasks = get_meta(tx, "total_tasks")?
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0)
                    + 1;
                set_meta(tx, "total_tasks", &tasks.to_string())?;
            }

            if kind == TaskSignalKind::GitCommit {
                let commits = get_meta(tx, "total_commits")?
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0)
                    + 1;
                set_meta(tx, "total_commits", &commits.to_string())?;

                // Every 5 commits drops a Poké Ball + periodic Evolution Stone / Link Cable!
                if commits % 5 == 0 {
                    add_inventory(tx, "great_ball", 1)?;
                    out.dropped_items.push(("great_ball".to_string(), 1));
                }
                if commits % 10 == 0 {
                    let drop = EVOLUTION_DROP_KEYS[rng.gen_range(0..EVOLUTION_DROP_KEYS.len())];
                    add_inventory(tx, drop, 1)?;
                    out.dropped_items.push((drop.to_string(), 1));
                }
            }

            // Sweep expired unattended wild encounter so it never blocks new spawns
            if existing_expired
                && let Some(ref expired_wild) = existing_wild
            {
                let expired_name = pokedex
                    .get(expired_wild.species_id)
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| "Pokemon".to_string());
                tx.execute("DELETE FROM wild_encounter WHERE id = 1", [])?;
                log_activity(
                    tx,
                    "poke",
                    "flee",
                    0,
                    0,
                    &format!("Wild {expired_name} wandered off!"),
                )?;
                out.fled_encounter_name = Some(expired_name);
            }

            // Milestone counter -> wild Pokemon encounter roll
            let mut milestone = get_meta(tx, "milestone_counter")?
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0)
                + kind.milestone_points();

            if milestone >= 100 && !has_existing_encounter {
                milestone = milestone.saturating_sub(100);
                if let Some(wild) = roll_wild_encounter(
                    pokedex,
                    new_level,
                    caught_count,
                    config.gameplay.shiny_odds_denom,
                    summary,
                    &mut rng,
                ) {
                    tx.execute(
                        "INSERT OR REPLACE INTO wild_encounter (id, species_id, level, is_shiny, spawned_at, source_reason)
                         VALUES (1, ?1, ?2, ?3, ?4, ?5)",
                        params![
                            wild.species_id as i64,
                            wild.level as i64,
                            if wild.is_shiny { 1 } else { 0 },
                            wild.spawned_at,
                            wild.source_reason
                        ],
                    )?;
                    mark_pokedex(tx, wild.species_id, false, false)?;
                    out.spawned_encounter = Some(wild);
                }
            }
            set_meta(tx, "milestone_counter", &milestone.to_string())?;

            log_activity(
                tx,
                provider,
                kind.key(),
                exp_gain as i64,
                coins_gain,
                summary,
            )?;

            out.exp_gained = exp_gain;
            out.coins_gained = coins_gain;
            out.new_level = new_level;
            out.leveled_up = new_level > partner.level;

            let updated_mon = CaughtPokemon {
                level: new_level,
                exp: new_exp,
                friendship: new_friendship,
                ..partner.clone()
            };
            if out.leveled_up {
                out.pending_evolution = check_level_evolution(&updated_mon, pokedex);
            }

            Ok(())
        })?;

        Ok(out)
    }

    /// Applies an approved evolution (level-up, Evolution Stone, or Link Cable).
    pub fn complete_evolution(
        store: &mut Store,
        pokedex: &Pokedex,
        evo: &PendingEvolution,
    ) -> Result<String> {
        let to_sp = pokedex
            .get(evo.to_species_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown target species #{}", evo.to_species_id))?;
        let from_name = pokedex
            .get(evo.from_species_id)
            .map(|s| s.name.as_str())
            .unwrap_or("Pokemon");

        store.transact(|tx| {
            let is_shiny: bool = tx.query_row(
                "SELECT is_shiny FROM pokemon WHERE id = ?1",
                params![evo.pokemon_id],
                |r| Ok(r.get::<_, i64>(0)? != 0),
            )?;

            if let Some(ref item_key) = evo.consumed_item {
                let qty: i64 = tx.query_row(
                    "SELECT COALESCE((SELECT quantity FROM inventory WHERE item_key = ?1), 0)",
                    params![item_key],
                    |r| r.get(0),
                )?;
                if qty <= 0 {
                    bail!("You don't have any {}", pretty_item_key(item_key));
                }
                add_inventory(tx, item_key, -1)?;
            }

            tx.execute(
                "UPDATE pokemon SET species_id = ?1 WHERE id = ?2",
                params![evo.to_species_id as i64, evo.pokemon_id],
            )?;
            mark_pokedex(tx, evo.to_species_id, true, is_shiny)?;
            log_activity(
                tx,
                "poke",
                "evolve",
                0,
                125,
                &format!("{from_name} evolved into {}!", to_sp.name),
            )?;
            let cur_coins = get_meta(tx, "pokecoins")?
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            set_meta(tx, "pokecoins", &(cur_coins + 125).to_string())?;
            Ok(())
        })?;

        Ok(to_sp.name.clone())
    }

    /// Expires the currently active wild encounter if its 8m (or 16m Shiny/Legendary)
    /// unattended timer has elapsed, returning `(species_id, name, is_shiny)` when it fled.
    pub fn expire_wild_encounter_if_needed(
        store: &mut Store,
        pokedex: &Pokedex,
    ) -> Result<Option<(u16, String, bool)>> {
        let snap = store.load_snapshot()?;
        let Some(ref wild) = snap.wild_encounter else {
            return Ok(None);
        };
        if wild_remaining_secs(wild, pokedex).is_none_or(|rem| rem > 0) {
            return Ok(None);
        }
        let wild = wild.clone();
        let name = pokedex
            .get(wild.species_id)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| "Pokemon".to_string());
        store.transact(|tx| {
            tx.execute("DELETE FROM wild_encounter WHERE id = 1", [])?;
            log_activity(
                tx,
                "poke",
                "flee",
                0,
                0,
                &format!("Wild {name} wandered off!"),
            )?;
            Ok(())
        })?;
        Ok(Some((wild.species_id, name, wild.is_shiny)))
    }

    /// Throws a Poké Ball / Great Ball / Ultra Ball at the active wild encounter.
    pub fn throw_ball(
        store: &mut Store,
        pokedex: &Pokedex,
        ball_key: &str,
    ) -> Result<CatchOutcome> {
        let snap = store.load_snapshot()?;
        let Some(ref wild) = snap.wild_encounter else {
            bail!("No wild Pokemon is currently nearby.");
        };
        let wild = wild.clone();
        let species = pokedex
            .get(wild.species_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown wild species #{}", wild.species_id))?;

        // Strict encounter deadline: no extra throws allowed once the countdown hits 0:00.
        if wild_remaining_secs(&wild, pokedex).is_some_and(|rem| rem <= 0) {
            let sp_name = species.name.clone();
            store.transact(|tx| {
                tx.execute("DELETE FROM wild_encounter WHERE id = 1", [])?;
                log_activity(
                    tx,
                    "poke",
                    "flee",
                    0,
                    0,
                    &format!("Wild {sp_name} wandered off!"),
                )?;
                Ok(())
            })?;
            bail!("Wild {sp_name} already wandered off!");
        }

        if snap.item_qty(ball_key) == 0 {
            bail!("Out of {}! Visit the PokeMart to buy more.", pretty_item_key(ball_key));
        }

        let mut rng = rand::thread_rng();
        let mut outcome = evaluate_catch_attempt(&wild, species.catch_rate, ball_key, &mut rng);

        store.transact(|tx| {
            add_inventory(tx, ball_key, -1)?;
            if outcome.caught {
                tx.execute("DELETE FROM wild_encounter WHERE id = 1", [])?;
                let exp = exp_for_level(wild.level);
                tx.execute(
                    "INSERT INTO pokemon (species_id, nickname, level, exp, is_shiny, friendship, everstone, caught_at, caught_via)
                     VALUES (?1, NULL, ?2, ?3, ?4, 20, 0, ?5, ?6)",
                    params![
                        wild.species_id as i64,
                        wild.level as i64,
                        exp as i64,
                        if wild.is_shiny { 1 } else { 0 },
                        now_iso(),
                        ball_key
                    ],
                )?;
                mark_pokedex(tx, wild.species_id, true, wild.is_shiny)?;

                // Grant catch bonus EXP to active partner & check if it unlocked a level evolution
                if let Some(ref partner) = snap.active_partner {
                    let next_exp = partner.exp.saturating_add(outcome.bonus_exp);
                    let next_lvl = level_for_exp(next_exp);
                    tx.execute(
                        "UPDATE pokemon SET exp = ?1, level = ?2 WHERE id = ?3",
                        params![next_exp as i64, next_lvl as i64, partner.id],
                    )?;
                    if next_lvl > partner.level {
                        let updated = CaughtPokemon {
                            level: next_lvl,
                            exp: next_exp,
                            ..partner.clone()
                        };
                        outcome.pending_evolution = check_level_evolution(&updated, pokedex);
                    }
                }
                let coins = get_meta(tx, "pokecoins")?
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(0)
                    + 75;
                set_meta(tx, "pokecoins", &coins.to_string())?;
                log_activity(
                    tx,
                    "poke",
                    "catch",
                    outcome.bonus_exp as i64,
                    75,
                    &format!(
                        "Caught {}{} (Lv {})!",
                        if wild.is_shiny { "SHINY " } else { "" },
                        species.name,
                        wild.level
                    ),
                )?;
            } else if outcome.fled {
                tx.execute("DELETE FROM wild_encounter WHERE id = 1", [])?;
                log_activity(
                    tx,
                    "poke",
                    "flee",
                    0,
                    0,
                    &format!("Wild {} fled!", species.name),
                )?;
            }
            Ok(())
        })?;

        Ok(outcome)
    }

    pub fn dismiss_wild_encounter(store: &mut Store) -> Result<()> {
        store.transact(|tx| {
            tx.execute("DELETE FROM wild_encounter WHERE id = 1", [])?;
            Ok(())
        })
    }

    pub fn switch_partner(store: &mut Store, pokemon_id: i64) -> Result<()> {
        store.transact(|tx| {
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT id FROM pokemon WHERE id = ?1",
                    params![pokemon_id],
                    |r| r.get(0),
                )
                .ok();
            if exists.is_none() {
                bail!("Pokemon #{pokemon_id} not found in Box");
            }
            set_meta(tx, "active_pokemon_id", &pokemon_id.to_string())?;
            Ok(())
        })
    }

    pub fn set_nickname(store: &mut Store, pokemon_id: i64, nickname: Option<&str>) -> Result<()> {
        let cleaned = nickname.map(str::trim).filter(|s| !s.is_empty());
        store.transact(|tx| {
            tx.execute(
                "UPDATE pokemon SET nickname = ?1 WHERE id = ?2",
                params![cleaned, pokemon_id],
            )?;
            Ok(())
        })
    }

    pub fn toggle_everstone(store: &mut Store, pokemon_id: i64) -> Result<bool> {
        store.transact(|tx| {
            let cur: i64 = tx.query_row(
                "SELECT everstone FROM pokemon WHERE id = ?1",
                params![pokemon_id],
                |r| r.get(0),
            )?;
            let next = if cur == 0 { 1 } else { 0 };
            if next == 1 {
                // Allow Everstone toggle if owned (or grant toggling once everstone is held/owned)
                let owned: i64 = tx.query_row(
                    "SELECT COALESCE((SELECT quantity FROM inventory WHERE item_key = 'everstone'), 0)",
                    [],
                    |r| r.get(0),
                )?;
                if owned <= 0 {
                    bail!("Buy an Everstone in the PokeMart first to hold it!");
                }
            }
            tx.execute(
                "UPDATE pokemon SET everstone = ?1 WHERE id = ?2",
                params![next, pokemon_id],
            )?;
            Ok(next != 0)
        })
    }

    /// Cancels a pending evolution and marks Everstone on that Pokemon (no cost if cancelling live).
    pub fn cancel_evolution_hold_everstone(store: &mut Store, pokemon_id: i64) -> Result<()> {
        store.transact(|tx| {
            tx.execute(
                "UPDATE pokemon SET everstone = 1 WHERE id = ?1",
                params![pokemon_id],
            )?;
            Ok(())
        })
    }

    pub fn pet_active_partner(store: &mut Store) -> Result<u16> {
        let snap = store.load_snapshot()?;
        let Some(partner) = snap.active_partner else {
            return Ok(0);
        };
        let next = partner.friendship.saturating_add(3).min(255);
        store.transact(|tx| {
            tx.execute(
                "UPDATE pokemon SET friendship = ?1 WHERE id = ?2",
                params![next as i64, partner.id],
            )?;
            Ok(())
        })?;
        Ok(next)
    }

    pub fn buy_item(store: &mut Store, item_key: &str, qty: u32) -> Result<i64> {
        let item = find_shop_item(item_key)
            .ok_or_else(|| anyhow::anyhow!("Unknown PokeMart item '{item_key}'"))?;
        let cost = item.price * qty as i64;
        store.transact(|tx| {
            let coins = get_meta(tx, "pokecoins")?
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            if coins < cost {
                bail!(
                    "Not enough PokeCoins ({}P available, need {}P for {qty}x {})",
                    format_coins(coins),
                    format_coins(cost),
                    item.name
                );
            }
            let remaining = coins - cost;
            set_meta(tx, "pokecoins", &remaining.to_string())?;
            add_inventory(tx, item_key, qty as i32)?;
            log_activity(
                tx,
                "mart",
                "buy",
                0,
                -cost,
                &format!("Bought {qty}x {}", item.name),
            )?;
            Ok(remaining)
        })
    }

    pub fn best_available_ball(snap: &TrainerSnapshot) -> Option<&'static str> {
        ["poke_ball", "great_ball", "ultra_ball"]
            .into_iter()
            .find(|&key| snap.item_qty(key) > 0)
    }

    /// Resets game progress (Pokemon, Pokédex, Inventory, EXP, Coins, Streak, Activity Log,
    /// Wild Encounters) so the trainer can pick a fresh starter.
    /// When `full_factory` is true, also resets `config.toml` (settings & app connections),
    /// saved window position, and cached Gen 2–9 packs.
    pub fn reset_save(
        store: &mut Store,
        paths: &crate::config::AppPaths,
        config: &mut AppConfig,
        full_factory: bool,
    ) -> Result<()> {
        store.transact(|tx| {
            tx.execute("DELETE FROM pokemon", [])?;
            tx.execute("DELETE FROM pokedex", [])?;
            tx.execute("DELETE FROM inventory", [])?;
            tx.execute("DELETE FROM wild_encounter", [])?;
            tx.execute("DELETE FROM activity_log", [])?;
            tx.execute(
                "DELETE FROM meta WHERE key IN ('active_pokemon_id', 'last_active_date')",
                [],
            )?;
            set_meta(tx, "pokecoins", "500")?;
            set_meta(tx, "economy_v2_scaled", "1")?;
            set_meta(tx, "streak_days", "0")?;
            set_meta(tx, "best_streak", "0")?;
            set_meta(tx, "total_tasks", "0")?;
            set_meta(tx, "total_commits", "0")?;
            set_meta(tx, "total_exp_earned", "0")?;
            set_meta(tx, "milestone_counter", "0")?;
            Ok(())
        })?;

        if full_factory {
            *config = AppConfig::default();
            config.save(paths)?;
            let default_name = config.trainer_name.clone();
            let _ = store.transact(|tx| {
                set_meta(tx, "trainer_name", &default_name)?;
                Ok(())
            });
            let pos_file = paths.runtime_dir.join("pet_pos.json");
            let _ = std::fs::remove_file(&pos_file);
            if paths.packs_dir.exists()
                && let Ok(entries) = std::fs::read_dir(&paths.packs_dir)
            {
                for entry in entries.flatten() {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }

        Ok(())
    }
}
