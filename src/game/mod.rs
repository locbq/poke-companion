pub mod encounter;
pub mod evolution;
pub mod shop;

use crate::config::{AppConfig, PacingPreset};
use crate::data::Pokedex;
use crate::data::species::{EvolutionTrigger, pretty_item_key};
use crate::db::models::{CaughtPokemon, TrainerSnapshot, WildEncounter};
use crate::db::{
    Store, add_inventory, consume_inventory_item_tx, count_caught_species_tx, count_pokemon_tx,
    get_meta, load_active_partner_tx, load_pokemon_by_id_tx, load_wild_encounter_tx, log_activity,
    mark_pokedex, next_encounter_id_tx, now_iso, set_meta,
};
use anyhow::{Result, bail};
use chrono::{Local, NaiveDate};
use encounter::{
    CatchOutcome, build_catch_context_now, evaluate_catch_attempt_with_context,
    roll_wild_encounter, wild_remaining_secs,
};
use evolution::{PendingEvolution, check_level_evolution};
use rand::Rng;
use rusqlite::params;
use shop::{
    ItemCategory, SHOP_CATALOG, ball_starting_friendship, find_shop_item, format_coins,
    is_pokeball_key, roll_evolution_drop, roll_specialty_ball_drop,
};
use std::fmt;

/// Typed error returned when a UI or concurrent caller attempts a game transition whose
/// preconditions no longer match the committed database state (e.g. replayed evolution,
/// replaced/expired wild encounter, exhausted ball, or duplicate starter selection).
#[derive(Debug, Clone)]
pub struct StaleActionError(pub String);

impl StaleActionError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }
}

impl fmt::Display for StaleActionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StaleActionError {}

pub fn is_stale_action_error(err: &anyhow::Error) -> bool {
    err.downcast_ref::<StaleActionError>().is_some()
}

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
            Self::AiTurn => 80,
            Self::ToolBurst => 30,
            Self::GitCommit => 300,
            Self::GitDiff => 80,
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
    pub partner_species_id: Option<u16>,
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

pub const STARTING_POKECOINS: i64 = 2000;
pub const STARTER_POKE_BALLS: i32 = 10;
pub const STARTER_GREAT_BALLS: i32 = 5;

pub struct GameEngine;

impl GameEngine {
    /// Creates the trainer's starter partner at classic Lv 5 with starter Poké Balls & Great Balls.
    /// Guarded inside an immediate write transaction so concurrent starter picks cannot
    /// create duplicate starters or grant duplicate starter balls.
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
        if !pokedex.is_valid_starter(species_id) {
            bail!("{} is not an eligible starter Pokemon", species.name);
        }

        let mut rng = rand::thread_rng();
        let is_shiny = rng.gen_range(0..shiny_odds_denom.max(1)) == 0;
        let level = 5u8;
        let exp = exp_for_level(level);
        let now = now_iso();
        let today = Local::now().format("%Y-%m-%d").to_string();
        let cleaned_nick = nickname
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        store.transact_if_changed(|tx| {
            if count_pokemon_tx(tx)? > 0 || get_meta(tx, "active_pokemon_id")?.is_some() {
                return Ok((
                    false,
                    Err(StaleActionError::new("A starter partner has already been chosen.").into()),
                ));
            }

            tx.execute(
                "INSERT INTO pokemon (species_id, nickname, level, exp, is_shiny, friendship, everstone, caught_at, caught_via)
                 VALUES (?1, ?2, ?3, ?4, ?5, 35, 0, ?6, 'starter')",
                params![
                    species_id as i64,
                    cleaned_nick.as_deref(),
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
            add_inventory(tx, "poke_ball", STARTER_POKE_BALLS)?;
            add_inventory(tx, "great_ball", STARTER_GREAT_BALLS)?;
            log_activity(
                tx,
                "poke",
                "starter",
                0,
                0,
                &format!("Chose {} as starter partner!", species.name),
            )?;

            Ok((
                true,
                Ok(CaughtPokemon {
                    id: new_id,
                    species_id,
                    nickname: cleaned_nick,
                    level,
                    exp,
                    is_shiny,
                    friendship: 35,
                    everstone: false,
                    caught_at: now,
                    caught_via: "starter".to_string(),
                }),
            ))
        })?
    }

    /// Awards EXP, PokéCoins, streak updates, milestone drops, and wild encounter rolls.
    /// Acquires `BEGIN IMMEDIATE` before reading the active partner so concurrent writers
    /// never overwrite each other's EXP, coins, or encounter state, and never materializes
    /// the full PC box or Pokédex.
    pub fn award_signal(
        store: &mut Store,
        pokedex: &Pokedex,
        config: &AppConfig,
        provider: &str,
        kind: TaskSignalKind,
        summary: &str,
    ) -> Result<AwardResult> {
        let ev = crate::signals::SignalEvent {
            provider: provider.to_string(),
            kind,
            summary: summary.to_string(),
            source: crate::signals::SignalSource::Direct,
            event_key: None,
            session_key: None,
            task_update: None,
        };
        Self::award_signal_event(store, pokedex, config, &ev)
    }

    /// Transactionally deduplicates and awards a `SignalEvent` from hooks, logs, PTY heuristics,
    /// desktop connectors, or git watchers inside a single `BEGIN IMMEDIATE` transaction.
    ///
    /// Deduplication rules:
    /// 1. Stable provider IDs are scoped by session. Unscoped retries match either source.
    /// 2. Cross-source overlap window (`8s`) for the same normalized `(provider, kind)` across
    ///    different sources (`Hook > Log > Desktop > Pty`) when `session_key` matches or either
    ///    side lacks a session identity — preventing double-counting one turn across hook/log/PTY
    ///    without suppressing distinct sessions or genuine adjacent turns.
    pub fn award_signal_event(
        store: &mut Store,
        pokedex: &Pokedex,
        config: &AppConfig,
        event: &crate::signals::SignalEvent,
    ) -> Result<AwardResult> {
        use crate::signals::SignalSource;
        use crate::signals::log_tail::normalize_provider_key;
        use rusqlite::OptionalExtension;

        const CROSS_SOURCE_DEDUP_WINDOW_MS: i64 = 8_000;
        const DEDUP_RETENTION_MS: i64 = 24 * 60 * 60 * 1000;

        let provider = event.provider.as_str();
        let kind = event.kind;
        let summary = event.summary.as_str();
        let norm_provider = normalize_provider_key(provider);
        let now_ms = crate::pet::now_ms();
        let pacing: PacingPreset = config.gameplay.pacing;
        let today = Local::now().date_naive();
        let mut rng = rand::thread_rng();

        store.transact_if_changed(|tx| {
            let Some(partner) = load_active_partner_tx(tx)? else {
                return Ok((false, AwardResult::default()));
            };

            let stable = event.event_key.as_deref().filter(|key| key.starts_with("evt:"));
            let scoped = stable.zip(event.session_key.as_deref())
                .map(|(key, session)| format!("{key}:{session}"));
            if event.source != SignalSource::Direct {
                // Rule 1: Exact stable event key dedup (cross-process & idempotent replays)
                if let Some(ref key) = event.event_key {
                    if kind == TaskSignalKind::GitDiff && key.starts_with("git:diff:") {
                        let cooldown = crate::signals::git_watcher::GIT_DIFF_COOLDOWN.as_millis() as i64;
                        tx.execute("DELETE FROM signal_dedup WHERE event_key = ?1 AND created_at_ms <= ?2",
                            rusqlite::params![key, now_ms.saturating_sub(cooldown)])?;
                    }
                    // An unscoped ID overlaps either source. Two known threads remain independent.
                    let exists: Option<i64> = if stable.is_some() && scoped.is_none() {
                        tx.query_row(
                            "SELECT 1 FROM signal_dedup WHERE event_key = ?1 OR
                             (event_key >= ?1 || ':' AND event_key < ?1 || ';') LIMIT 1",
                            [key], |r| r.get(0),
                        ).optional()?
                    } else {
                        tx.query_row("SELECT 1 FROM signal_dedup WHERE event_key IN (?1, ?2) LIMIT 1",
                            rusqlite::params![key, scoped], |r| r.get(0)).optional()?
                    };
                    if exists.is_some() {
                        return Ok((false, AwardResult::default()));
                    }
                }

                // Rule 2: Cross-source overlap dedup for the same turn/tool burst without suppressing
                // distinct sessions (two different non-null session_keys both count!).
                if matches!(kind, TaskSignalKind::AiTurn | TaskSignalKind::ToolBurst)
                    && matches!(
                        event.source,
                        SignalSource::Hook | SignalSource::Log | SignalSource::Pty | SignalSource::Desktop
                    )
                {
                    let cutoff = now_ms.saturating_sub(CROSS_SOURCE_DEDUP_WINDOW_MS);
                    let mut stmt = tx.prepare(
                        "SELECT session_key, event_key FROM signal_dedup
                         WHERE provider = ?1 AND kind = ?2 AND source != ?3 AND created_at_ms >= ?4",
                    )?;
                    let rows = stmt.query_map(
                        rusqlite::params![norm_provider, kind.key(), event.source.key(), cutoff],
                        |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)),
                    )?;
                    let mut suppressed = false;
                    for row in rows {
                        let (existing_session, existing_key) = row?;
                        if stable.is_some() && existing_key.is_some_and(|key| key.starts_with("evt:")) {
                            continue;
                        }
                        let same_or_unscoped = match (&existing_session, &event.session_key) {
                            (Some(a), Some(b)) => a == b,
                            _ => true,
                        };
                        if same_or_unscoped {
                            suppressed = true;
                            break;
                        }
                    }
                    drop(stmt);
                    if suppressed {
                        return Ok((false, AwardResult::default()));
                    }
                }

                tx.execute(
                    "INSERT INTO signal_dedup (event_key, provider, kind, source, priority, session_key, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    rusqlite::params![
                        scoped.as_deref().or(event.event_key.as_deref()),
                        norm_provider,
                        kind.key(),
                        event.source.key(),
                        event.source.priority(),
                        event.session_key.as_deref(),
                        now_ms,
                    ],
                )?;

                // Keep dedup table bounded in size
                let expire_before = now_ms.saturating_sub(DEDUP_RETENTION_MS);
                tx.execute(
                    "DELETE FROM signal_dedup WHERE created_at_ms < ?1",
                    [expire_before],
                )?;
            }

            let mut out = AwardResult {
                partner_species_id: Some(partner.species_id),
                old_level: partner.level,
                new_level: partner.level,
                ..Default::default()
            };

            // Update daily streak
            let prev_date_str = get_meta(tx, "last_active_date")?;
            let mut streak = get_meta(tx, "streak_days")?
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            let mut best = get_meta(tx, "best_streak")?
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);

            let prev_date = prev_date_str
                .as_deref()
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
            let streak_advanced = match prev_date {
                Some(prev) if prev >= today => false,
                Some(prev) if (today - prev).num_days() == 1 => {
                    streak = streak.saturating_add(1);
                    true
                }
                _ => {
                    streak = 1;
                    true
                }
            };
            let effective_last_active = prev_date
                .map_or(today, |prev| prev.max(today))
                .format("%Y-%m-%d")
                .to_string();

            if streak > best {
                best = streak;
            }
            set_meta(tx, "last_active_date", &effective_last_active)?;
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
                    d if d >= 7 && d % 7 == 0 => {
                        add_inventory(tx, "ultra_ball", 2)?;
                        let special_ball = roll_specialty_ball_drop(&mut rng);
                        add_inventory(tx, special_ball, 1)?;
                        let stone = roll_evolution_drop(pokedex, &mut rng);
                        add_inventory(tx, stone, 1)?;
                        out.dropped_items.push(("ultra_ball".to_string(), 2));
                        out.dropped_items.push((special_ball.to_string(), 1));
                        out.dropped_items.push((stone.to_string(), 1));
                    }
                    _ => {}
                }
                if streak >= 30 && streak % 30 == 0 {
                    add_inventory(tx, "master_ball", 1)?;
                    out.dropped_items.push(("master_ball".to_string(), 1));
                }
            }

            let streak_mult = streak_multiplier(streak);
            let mult = pacing.exp_multiplier() * streak_mult;
            let exp_gain = ((kind.base_exp() as f64) * mult).round().max(1.0) as u64;
            let coins_gain = ((kind.base_coins() as f64) * streak_mult).round().max(1.0) as i64;

            let new_exp = partner.exp.saturating_add(exp_gain);
            let new_level = level_for_exp(new_exp);
            let new_friendship = partner.friendship.saturating_add(1).min(255);

            tx.execute(
                "UPDATE pokemon SET exp = ?1, level = ?2, friendship = ?3 WHERE id = ?4",
                params![
                    new_exp as i64,
                    new_level as i64,
                    new_friendship as i64,
                    partner.id
                ],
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

                // Every 5 commits drops Great Ball or a Specialty/Apricorn Ball; every 10 drops
                // an Evolution Stone/Trade Item; every 100 awards a rare Master Ball!
                if commits % 5 == 0 {
                    let ball_drop = if rng.gen_bool(0.5) {
                        "great_ball"
                    } else {
                        roll_specialty_ball_drop(&mut rng)
                    };
                    add_inventory(tx, ball_drop, 1)?;
                    out.dropped_items.push((ball_drop.to_string(), 1));
                }
                if commits % 10 == 0 {
                    let drop = roll_evolution_drop(pokedex, &mut rng);
                    add_inventory(tx, drop, 1)?;
                    out.dropped_items.push((drop.to_string(), 1));
                }
                if commits % 100 == 0 {
                    add_inventory(tx, "master_ball", 1)?;
                    out.dropped_items.push(("master_ball".to_string(), 1));
                }
            }

            // Read live encounter inside the write transaction and sweep if expired
            let existing_wild = load_wild_encounter_tx(tx)?;
            let existing_expired = existing_wild
                .as_ref()
                .is_some_and(|w| wild_remaining_secs(w, pokedex).is_some_and(|rem| rem <= 0));
            let has_existing_encounter = existing_wild.is_some() && !existing_expired;

            if existing_expired
                && let Some(ref expired_wild) = existing_wild
            {
                let deleted = tx.execute(
                    "DELETE FROM wild_encounter WHERE id = 1 AND encounter_id = ?1",
                    params![expired_wild.encounter_id],
                )?;
                if deleted == 1 {
                    let expired_name = pokedex
                        .get(expired_wild.species_id)
                        .map(|s| s.name.clone())
                        .unwrap_or_else(|| "Pokemon".to_string());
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
            }

            // Milestone counter -> wild Pokemon encounter roll
            let mut milestone = get_meta(tx, "milestone_counter")?
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0)
                + kind.milestone_points();

            if milestone >= 100 && !has_existing_encounter {
                milestone = milestone.saturating_sub(100);
                let caught_count = count_caught_species_tx(tx)?;
                if let Some(mut wild) = roll_wild_encounter(
                    pokedex,
                    new_level,
                    caught_count,
                    config.gameplay.shiny_odds_denom,
                    summary,
                    &mut rng,
                ) {
                    let enc_id = next_encounter_id_tx(tx)?;
                    wild.encounter_id = enc_id;
                    tx.execute(
                        "INSERT OR REPLACE INTO wild_encounter (id, encounter_id, species_id, level, is_shiny, spawned_at, source_reason)
                         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)",
                        params![
                            wild.encounter_id,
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
                ..partner
            };
            if out.leveled_up {
                out.pending_evolution = check_level_evolution(&updated_mon, pokedex);
            }

            Ok((true, out))
        })
    }

    /// Applies an approved evolution (level-up, Evolution Stone, or Link Cable).
    /// Revalidates source species, current level, Everstone policy, legal target, and item
    /// inside an immediate write transaction using a conditional update matching `id` and
    /// `from_species_id`. Replaying a stale evolution returns `StaleActionError` and leaves
    /// balance, species, inventory, activity log, and revision completely unchanged.
    pub fn complete_evolution(
        store: &mut Store,
        pokedex: &Pokedex,
        evo: &PendingEvolution,
    ) -> Result<String> {
        let from_sp = pokedex.get(evo.from_species_id).ok_or_else(|| {
            StaleActionError::new(format!("Unknown source species #{}", evo.from_species_id))
        })?;
        let to_sp = pokedex.get(evo.to_species_id).ok_or_else(|| {
            StaleActionError::new(format!("Unknown target species #{}", evo.to_species_id))
        })?;
        if !pokedex.is_species_enabled(evo.to_species_id) {
            bail!(StaleActionError::new(format!(
                "{} (Gen {}) is currently disabled in your Pokedex settings.",
                to_sp.name, to_sp.generation
            )));
        }

        store.transact_if_changed(|tx| {
            let Some(mon) = load_pokemon_by_id_tx(tx, evo.pokemon_id)? else {
                return Ok((
                    false,
                    Err(StaleActionError::new("Pokemon no longer exists in your Box.").into()),
                ));
            };

            if mon.species_id != evo.from_species_id {
                return Ok((
                    false,
                    Err(StaleActionError::new(format!(
                        "{} has already evolved or changed.",
                        from_sp.name
                    ))
                    .into()),
                ));
            }

            if mon.everstone {
                return Ok((
                    false,
                    Err(StaleActionError::new(format!(
                        "{} is holding an Everstone and cannot evolve.",
                        from_sp.name
                    ))
                    .into()),
                ));
            }

            let rule_eligible = from_sp.evolutions.iter().any(|rule| {
                if rule.to != evo.to_species_id {
                    return false;
                }
                match (&evo.consumed_item, &rule.trigger) {
                    (None, EvolutionTrigger::Level) => {
                        rule.level.is_some_and(|req| mon.level >= req)
                    }
                    (Some(item_key), EvolutionTrigger::Item) => {
                        rule.item.as_deref() == Some(item_key.as_str())
                    }
                    (Some(item_key), EvolutionTrigger::LinkCable) => {
                        rule.item.as_deref().unwrap_or("link_cable") == item_key.as_str()
                    }
                    _ => false,
                }
            });
            if !rule_eligible {
                return Ok((
                    false,
                    Err(StaleActionError::new(format!(
                        "{} is not eligible to evolve into {}.",
                        from_sp.name, to_sp.name
                    ))
                    .into()),
                ));
            }

            let updated = tx.execute(
                "UPDATE pokemon SET species_id = ?1
                 WHERE id = ?2 AND species_id = ?3 AND everstone = 0",
                params![
                    evo.to_species_id as i64,
                    evo.pokemon_id,
                    evo.from_species_id as i64
                ],
            )?;
            if updated != 1 {
                return Ok((
                    false,
                    Err(StaleActionError::new(format!(
                        "{} has already evolved or changed.",
                        from_sp.name
                    ))
                    .into()),
                ));
            }

            if let Some(ref item_key) = evo.consumed_item
                && !consume_inventory_item_tx(tx, item_key, 1)?
            {
                // Roll back the pokemon UPDATE by returning an outer Err
                bail!(StaleActionError::new(format!(
                    "You don't have any {}",
                    pretty_item_key(item_key)
                )));
            }

            mark_pokedex(tx, evo.to_species_id, true, mon.is_shiny)?;
            log_activity(
                tx,
                "poke",
                "evolve",
                0,
                250,
                &format!("{} evolved into {}!", from_sp.name, to_sp.name),
            )?;
            let cur_coins = get_meta(tx, "pokecoins")?
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            set_meta(tx, "pokecoins", &(cur_coins + 250).to_string())?;
            Ok((true, Ok(to_sp.name.clone())))
        })?
    }

    /// Expires the currently active wild encounter if its 8m (or 16m Shiny/Legendary)
    /// unattended timer has elapsed, returning `(species_id, name, is_shiny)` when it fled.
    pub fn expire_wild_encounter_if_needed(
        store: &mut Store,
        pokedex: &Pokedex,
    ) -> Result<Option<(u16, String, bool)>> {
        Self::expire_wild_encounter_for(store, pokedex, None)
    }

    /// Expires the wild encounter only if it matches `expected_encounter_id` (when provided)
    /// and its deadline has elapsed inside an immediate write transaction.
    pub fn expire_wild_encounter_for(
        store: &mut Store,
        pokedex: &Pokedex,
        expected_encounter_id: Option<i64>,
    ) -> Result<Option<(u16, String, bool)>> {
        store.transact_if_changed(|tx| {
            let Some(wild) = load_wild_encounter_tx(tx)? else {
                return Ok((false, None));
            };
            if expected_encounter_id.is_some_and(|exp| wild.encounter_id != exp) {
                return Ok((false, None));
            }
            if wild_remaining_secs(&wild, pokedex).is_none_or(|rem| rem > 0) {
                return Ok((false, None));
            }
            let deleted = tx.execute(
                "DELETE FROM wild_encounter WHERE id = 1 AND encounter_id = ?1",
                params![wild.encounter_id],
            )?;
            if deleted != 1 {
                return Ok((false, None));
            }
            let name = pokedex
                .get(wild.species_id)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| "Pokemon".to_string());
            log_activity(
                tx,
                "poke",
                "flee",
                0,
                0,
                &format!("Wild {name} wandered off!"),
            )?;
            Ok((true, Some((wild.species_id, name, wild.is_shiny))))
        })
    }

    /// Throws a Poké Ball / Great Ball / Ultra Ball at the active wild encounter.
    pub fn throw_ball(
        store: &mut Store,
        pokedex: &Pokedex,
        ball_key: &str,
    ) -> Result<CatchOutcome> {
        Self::throw_ball_for_encounter(store, pokedex, ball_key, None)
    }

    /// Throws a ball inside an immediate write transaction, validating expected encounter
    /// identity (when provided), strict deadline, and atomic ball inventory consumption.
    pub fn throw_ball_for_encounter(
        store: &mut Store,
        pokedex: &Pokedex,
        ball_key: &str,
        expected_encounter_id: Option<i64>,
    ) -> Result<CatchOutcome> {
        let mut rng = rand::thread_rng();

        store.transact_if_changed(|tx| {
            let Some(wild) = load_wild_encounter_tx(tx)? else {
                return Ok((
                    false,
                    Err(StaleActionError::new("No wild Pokemon is currently nearby.").into()),
                ));
            };
            if expected_encounter_id.is_some_and(|exp| wild.encounter_id != exp) {
                return Ok((
                    false,
                    Err(StaleActionError::new(
                        "That wild Pokemon is no longer there (a new encounter is active).",
                    )
                    .into()),
                ));
            }
            let species = match pokedex.get(wild.species_id) {
                Some(sp) => sp,
                None => {
                    return Ok((
                        false,
                        Err(anyhow::anyhow!("Unknown wild species #{}", wild.species_id)),
                    ));
                }
            };

            // Strict encounter deadline: no extra throws allowed once the countdown hits 0:00.
            if wild_remaining_secs(&wild, pokedex).is_some_and(|rem| rem <= 0) {
                let sp_name = species.name.clone();
                let deleted = tx.execute(
                    "DELETE FROM wild_encounter WHERE id = 1 AND encounter_id = ?1",
                    params![wild.encounter_id],
                )?;
                if deleted == 1 {
                    log_activity(
                        tx,
                        "poke",
                        "flee",
                        0,
                        0,
                        &format!("Wild {sp_name} wandered off!"),
                    )?;
                }
                return Ok((
                    deleted == 1,
                    Err(StaleActionError::new(format!("Wild {sp_name} already wandered off!")).into()),
                ));
            }

            if !is_pokeball_key(ball_key) {
                return Ok((
                    false,
                    Err(StaleActionError::new(format!(
                        "{} cannot be thrown at wild Pokemon.",
                        pretty_item_key(ball_key)
                    ))
                    .into()),
                ));
            }

            if !consume_inventory_item_tx(tx, ball_key, 1)? {
                return Ok((
                    false,
                    Err(StaleActionError::new(format!(
                        "Out of {}! Visit the PokeMart to buy more.",
                        pretty_item_key(ball_key)
                    ))
                    .into()),
                ));
            }

            let active_partner = load_active_partner_tx(tx)?;
            let already_caught: bool = tx
                .query_row(
                    "SELECT caught FROM pokedex WHERE species_id = ?1",
                    params![wild.species_id as i64],
                    |r| r.get::<_, i64>(0),
                )
                .map(|v| v != 0)
                .unwrap_or(false);
            let catch_ctx = build_catch_context_now(
                &wild,
                pokedex,
                active_partner.as_ref(),
                already_caught,
            )
            .ok_or_else(|| anyhow::anyhow!("Unknown wild species #{}", wild.species_id))?;
            let mut outcome = evaluate_catch_attempt_with_context(&catch_ctx, ball_key, &mut rng);

            if outcome.caught {
                let deleted = tx.execute(
                    "DELETE FROM wild_encounter WHERE id = 1 AND encounter_id = ?1",
                    params![wild.encounter_id],
                )?;
                if deleted != 1 {
                    bail!(StaleActionError::new(
                        "Wild encounter changed before the catch could complete."
                    ));
                }

                let exp = exp_for_level(wild.level);
                let starting_friendship = ball_starting_friendship(ball_key);
                tx.execute(
                    "INSERT INTO pokemon (species_id, nickname, level, exp, is_shiny, friendship, everstone, caught_at, caught_via)
                     VALUES (?1, NULL, ?2, ?3, ?4, ?5, 0, ?6, ?7)",
                    params![
                        wild.species_id as i64,
                        wild.level as i64,
                        exp as i64,
                        if wild.is_shiny { 1 } else { 0 },
                        starting_friendship as i64,
                        now_iso(),
                        ball_key
                    ],
                )?;
                mark_pokedex(tx, wild.species_id, true, wild.is_shiny)?;

                // Grant catch bonus EXP to live active partner & check if it unlocked a level evolution
                if let Some(partner) = active_partner {
                    let next_exp = partner.exp.saturating_add(outcome.bonus_exp);
                    let next_lvl = level_for_exp(next_exp);
                    tx.execute(
                        "UPDATE pokemon SET exp = ?1, level = ?2 WHERE id = ?3",
                        params![next_exp as i64, next_lvl as i64, partner.id],
                    )?;
                    if outcome.bonus_exp > 0 {
                        let cur_total_exp = get_meta(tx, "total_exp_earned")?
                            .and_then(|s| s.parse::<u64>().ok())
                            .unwrap_or(0);
                        set_meta(
                            tx,
                            "total_exp_earned",
                            &cur_total_exp.saturating_add(outcome.bonus_exp).to_string(),
                        )?;
                    }
                    if next_lvl > partner.level {
                        let updated = CaughtPokemon {
                            level: next_lvl,
                            exp: next_exp,
                            ..partner
                        };
                        outcome.pending_evolution = check_level_evolution(&updated, pokedex);
                    }
                }
                let coins = get_meta(tx, "pokecoins")?
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(0)
                    + 150;
                set_meta(tx, "pokecoins", &coins.to_string())?;
                log_activity(
                    tx,
                    "poke",
                    "catch",
                    outcome.bonus_exp as i64,
                    150,
                    &format!(
                        "Caught {}{} (Lv {})!",
                        if wild.is_shiny { "SHINY " } else { "" },
                        species.name,
                        wild.level
                    ),
                )?;
            } else if outcome.fled {
                let deleted = tx.execute(
                    "DELETE FROM wild_encounter WHERE id = 1 AND encounter_id = ?1",
                    params![wild.encounter_id],
                )?;
                if deleted == 1 {
                    log_activity(
                        tx,
                        "poke",
                        "flee",
                        0,
                        0,
                        &format!("Wild {} fled!", species.name),
                    )?;
                }
            }

            Ok((true, Ok(outcome)))
        })?
    }

    pub fn dismiss_wild_encounter(store: &mut Store) -> Result<()> {
        let _ = Self::dismiss_wild_encounter_for(store, None)?;
        Ok(())
    }

    pub fn dismiss_wild_encounter_for(
        store: &mut Store,
        expected_encounter_id: Option<i64>,
    ) -> Result<bool> {
        store.transact_if_changed(|tx| {
            let deleted = match expected_encounter_id {
                Some(exp) => tx.execute(
                    "DELETE FROM wild_encounter WHERE id = 1 AND encounter_id = ?1",
                    params![exp],
                )?,
                None => tx.execute("DELETE FROM wild_encounter WHERE id = 1", [])?,
            };
            Ok((deleted > 0, deleted > 0))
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
        store.transact_if_changed(|tx| {
            let updated = tx.execute(
                "UPDATE pokemon SET nickname = ?1 WHERE id = ?2",
                params![cleaned, pokemon_id],
            )?;
            if updated == 0 {
                bail!(StaleActionError::new(
                    "Pokemon no longer exists in your Box."
                ));
            }
            Ok((true, ()))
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
        store.transact_if_changed(|tx| {
            let updated = tx.execute(
                "UPDATE pokemon SET everstone = 1 WHERE id = ?1",
                params![pokemon_id],
            )?;
            Ok((updated > 0, ()))
        })
    }

    pub fn pet_active_partner(store: &mut Store) -> Result<u16> {
        store.transact_if_changed(|tx| {
            let Some(partner) = load_active_partner_tx(tx)? else {
                return Ok((false, 0));
            };
            let next = partner.friendship.saturating_add(3).min(255);
            tx.execute(
                "UPDATE pokemon SET friendship = ?1 WHERE id = ?2",
                params![next as i64, partner.id],
            )?;
            Ok((true, next))
        })
    }

    /// Purchases `qty` of `item_key` and returns `(remaining_coins, free_premier_balls)`.
    /// Every 10 cumulative Poke Balls purchased automatically grants 1 free Premier Ball.
    pub fn buy_item_detailed(store: &mut Store, item_key: &str, qty: u32) -> Result<(i64, u32)> {
        if qty == 0 {
            bail!("Purchase quantity must be at least 1");
        }
        let qty_i32 = i32::try_from(qty).map_err(|_| {
            anyhow::anyhow!(
                "Purchase quantity {qty} exceeds maximum allowed ({})",
                i32::MAX
            )
        })?;
        let item = find_shop_item(item_key)
            .ok_or_else(|| anyhow::anyhow!("Unknown PokeMart item '{item_key}'"))?;
        let cost = item
            .price
            .checked_mul(i64::from(qty))
            .ok_or_else(|| anyhow::anyhow!("Purchase cost overflow for {qty}x {}", item.name))?;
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
            add_inventory(tx, item_key, qty_i32)?;

            let mut bonus_premier = 0u32;
            if item_key == "poke_ball" {
                let prev = get_meta(tx, "poke_balls_premier_progress")?
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let total = prev.saturating_add(u64::from(qty));
                let earned = (total / 10).min(i32::MAX as u64) as u32;
                let rem = total % 10;
                set_meta(tx, "poke_balls_premier_progress", &rem.to_string())?;
                if earned > 0 {
                    add_inventory(tx, "premier_ball", earned as i32)?;
                    bonus_premier = earned;
                }
            }

            let log_msg = if bonus_premier > 0 {
                format!(
                    "Bought {qty}x {} (+{bonus_premier}x free Premier Ball!)",
                    item.name
                )
            } else {
                format!("Bought {qty}x {}", item.name)
            };
            log_activity(tx, "mart", "buy", 0, -cost, &log_msg)?;
            Ok((remaining, bonus_premier))
        })
    }

    pub fn buy_item(store: &mut Store, item_key: &str, qty: u32) -> Result<i64> {
        Self::buy_item_detailed(store, item_key, qty).map(|(rem, _)| rem)
    }

    /// Returns the first owned non-Master Poké Ball for safe Quick Throw (Master Ball must
    /// always be selected explicitly so players never burn it by accident).
    pub fn best_available_ball(snap: &TrainerSnapshot) -> Option<&'static str> {
        SHOP_CATALOG
            .iter()
            .filter(|i| i.category == ItemCategory::PokeBall && i.key != "master_ball")
            .find(|i| snap.item_qty(i.key) > 0)
            .map(|i| i.key)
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
        let reset_trainer_name = if full_factory {
            Some(AppConfig::default().trainer_name)
        } else {
            None
        };

        let clear = |tx: &rusqlite::Transaction<'_>| {
            tx.execute("DELETE FROM pokemon", [])?;
            tx.execute("DELETE FROM pokedex", [])?;
            tx.execute("DELETE FROM inventory", [])?;
            tx.execute("DELETE FROM wild_encounter", [])?;
            tx.execute("DELETE FROM activity_log", [])?;
            tx.execute("DELETE FROM signal_dedup", [])?;
            tx.execute(
                "DELETE FROM meta WHERE key IN ('active_pokemon_id', 'last_active_date', 'poke_balls_premier_progress')",
                [],
            )?;
            set_meta(tx, "pokecoins", &STARTING_POKECOINS.to_string())?;
            set_meta(tx, "economy_v2_scaled", "1")?;
            set_meta(tx, "streak_days", "0")?;
            set_meta(tx, "best_streak", "0")?;
            set_meta(tx, "total_tasks", "0")?;
            set_meta(tx, "total_commits", "0")?;
            set_meta(tx, "total_exp_earned", "0")?;
            set_meta(tx, "milestone_counter", "0")?;
            if let Some(ref default_name) = reset_trainer_name {
                set_meta(tx, "trainer_name", default_name)?;
            }
            Ok(())
        };

        if !full_factory {
            return store.transact(clear);
        }
        config.commit_with_store(paths, store, |cfg| *cfg = AppConfig::default(), clear)?;
        let mut failures = Vec::new();
        let pos_file = paths.runtime_dir.join("pet_pos.json");
        if let Err(err) = std::fs::remove_file(&pos_file)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            failures.push(format!("{}: {err}", pos_file.display()));
        }
        for result in [
            crate::pet::clear_pinned_task(paths),
            crate::data::packs::clear_legacy_packs_dir(&paths.data_dir).map(|_| ()),
            crate::pet::clear_animated_gif_caches(paths).map(|_| ()),
        ] {
            if let Err(err) = result {
                failures.push(format!("{err:#}"));
            }
        }
        anyhow::ensure!(
            failures.is_empty(),
            "Progress and settings reset. Cleanup pending: {}",
            failures.join(", ")
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppPaths;
    use crate::signals::task_context::PinnedTask;
    use chrono::Duration as ChronoDuration;
    use std::path::Path;
    use tempfile::TempDir;

    fn make_test_paths(root: &Path) -> AppPaths {
        let paths = AppPaths {
            config_dir: root.join("cfg"),
            config_file: root.join("cfg").join("config.toml"),
            data_dir: root.join("data"),
            db_file: root.join("data").join("save.db"),
            packs_dir: root.join("data").join("packs"),
            runtime_dir: root.join("data").join("runtime"),
        };
        paths.ensure_dirs().unwrap();
        paths
    }

    #[test]
    fn h3_buy_item_rejects_zero_and_overflow_quantities() {
        let tmp = TempDir::new().unwrap();
        let mut store = Store::open(&tmp.path().join("save.db"), "Ash").unwrap();

        let rev_before = store.revision().unwrap();
        let coins_before = store.load_snapshot().unwrap().profile.pokecoins;

        assert!(GameEngine::buy_item(&mut store, "poke_ball", 0).is_err());
        assert!(GameEngine::buy_item(&mut store, "poke_ball", (i32::MAX as u32) + 1).is_err());
        assert!(GameEngine::buy_item(&mut store, "poke_ball", u32::MAX).is_err());

        let snap_after_bad = store.load_snapshot().unwrap();
        assert_eq!(store.revision().unwrap(), rev_before);
        assert_eq!(snap_after_bad.profile.pokecoins, coins_before);
        assert_eq!(snap_after_bad.item_qty("poke_ball"), 0);

        // Normal purchase still works cleanly.
        let rem = GameEngine::buy_item(&mut store, "poke_ball", 2).unwrap();
        assert_eq!(rem, coins_before - 400);
        let snap_ok = store.load_snapshot().unwrap();
        assert_eq!(snap_ok.item_qty("poke_ball"), 2);
        assert_eq!(snap_ok.profile.pokecoins, coins_before - 400);
    }

    #[test]
    fn h4_award_signal_preserves_streak_when_last_active_date_is_ahead_of_today() {
        let tmp = TempDir::new().unwrap();
        let dex = Pokedex::load(&[1]).unwrap();
        let cfg = AppConfig::default();
        let mut store = Store::open(&tmp.path().join("save.db"), "Misty").unwrap();
        GameEngine::choose_starter(&mut store, &dex, 25, None, 99999).unwrap();

        let today = Local::now().date_naive();
        let future_date = (today + ChronoDuration::days(2))
            .format("%Y-%m-%d")
            .to_string();
        store
            .transact(|tx| {
                set_meta(tx, "last_active_date", &future_date)?;
                set_meta(tx, "streak_days", "14")?;
                set_meta(tx, "best_streak", "14")?;
                Ok(())
            })
            .unwrap();

        let res = GameEngine::award_signal(
            &mut store,
            &dex,
            &cfg,
            "claude",
            TaskSignalKind::AiTurn,
            "Coding on a flight",
        )
        .unwrap();
        assert_eq!(res.streak_days, 14);

        let snap = store.load_snapshot().unwrap();
        assert_eq!(snap.profile.streak_days, 14);
        assert_eq!(snap.profile.best_streak, 14);
        let stored_date = store
            .transact(|tx| get_meta(tx, "last_active_date"))
            .unwrap();
        assert_eq!(
            stored_date.as_deref(),
            Some(future_date.as_str()),
            "future last_active_date must be preserved via prev.max(today)"
        );

        // Consecutive next day (prev = yesterday) still increments streak normally.
        let yesterday = (today - ChronoDuration::days(1))
            .format("%Y-%m-%d")
            .to_string();
        store
            .transact(|tx| set_meta(tx, "last_active_date", &yesterday))
            .unwrap();
        let res_next = GameEngine::award_signal(
            &mut store,
            &dex,
            &cfg,
            "claude",
            TaskSignalKind::AiTurn,
            "Next day work",
        )
        .unwrap();
        assert_eq!(res_next.streak_days, 15);
        let stored_today = store
            .transact(|tx| get_meta(tx, "last_active_date"))
            .unwrap();
        assert_eq!(
            stored_today.as_deref(),
            Some(today.format("%Y-%m-%d").to_string().as_str())
        );

        // Multi-day gap resets streak to 1.
        let three_days_ago = (today - ChronoDuration::days(3))
            .format("%Y-%m-%d")
            .to_string();
        store
            .transact(|tx| set_meta(tx, "last_active_date", &three_days_ago))
            .unwrap();
        let res_gap = GameEngine::award_signal(
            &mut store,
            &dex,
            &cfg,
            "claude",
            TaskSignalKind::AiTurn,
            "Back after break",
        )
        .unwrap();
        assert_eq!(res_gap.streak_days, 1);
    }

    #[test]
    fn m32_catch_bonus_exp_updates_total_exp_earned_and_complete_evolution_blocks_disabled_gen() {
        let tmp = TempDir::new().unwrap();
        let dex_gen1 = Pokedex::load(&[1]).unwrap();
        let dex_gen12 = Pokedex::load(&[1, 2]).unwrap();
        let mut store = Store::open(&tmp.path().join("save.db"), "Red").unwrap();

        // Pick Eevee (#133, Gen 1).
        let eevee = GameEngine::choose_starter(&mut store, &dex_gen1, 133, None, 99999).unwrap();

        // Part 1: Catching a wild Pokemon adds outcome.bonus_exp to meta.total_exp_earned.
        store
            .transact(|tx| {
                add_inventory(tx, "ultra_ball", 25)?;
                tx.execute(
                    "INSERT OR REPLACE INTO wild_encounter (id, encounter_id, species_id, level, is_shiny, spawned_at, source_reason)
                     VALUES (1, 10, 10, 3, 0, ?1, 'test')",
                    params![now_iso()],
                )?;
                Ok(())
            })
            .unwrap();

        let snap_before = store.load_snapshot().unwrap();
        let total_exp_before = snap_before.profile.total_exp_earned;
        let partner_exp_before = snap_before.active_partner.as_ref().unwrap().exp;

        let mut caught_outcome = None;
        for _ in 0..25 {
            let outcome = GameEngine::throw_ball(&mut store, &dex_gen1, "ultra_ball").unwrap();
            if outcome.caught {
                caught_outcome = Some(outcome);
                break;
            }
        }
        let outcome = caught_outcome.expect("Caterpie with Ultra Ball should be caught");
        assert!(outcome.bonus_exp > 0);

        let snap_after_catch = store.load_snapshot().unwrap();
        assert_eq!(
            snap_after_catch.active_partner.as_ref().unwrap().exp,
            partner_exp_before + outcome.bonus_exp
        );
        assert_eq!(
            snap_after_catch.profile.total_exp_earned,
            total_exp_before + outcome.bonus_exp
        );

        // Part 2: complete_evolution must reject target species whose generation is disabled.
        // Eevee (#133) -> Espeon (#196, Gen 2) via sun_stone.
        store
            .transact(|tx| {
                add_inventory(tx, "sun_stone", 1)?;
                Ok(())
            })
            .unwrap();
        let rev_before_evo = store.revision().unwrap();
        let coins_before_evo = store.load_snapshot().unwrap().profile.pokecoins;
        let espeon_evo = PendingEvolution {
            pokemon_id: eevee.id,
            from_species_id: 133,
            to_species_id: 196,
            consumed_item: Some("sun_stone".to_string()),
        };

        let err = GameEngine::complete_evolution(&mut store, &dex_gen1, &espeon_evo).unwrap_err();
        assert!(
            is_stale_action_error(&err),
            "disabled-gen evolution should return StaleActionError, got: {err}"
        );
        let snap_unchanged = store.load_snapshot().unwrap();
        assert_eq!(store.revision().unwrap(), rev_before_evo);
        assert_eq!(snap_unchanged.profile.pokecoins, coins_before_evo);
        assert_eq!(snap_unchanged.item_qty("sun_stone"), 1);
        assert_eq!(snap_unchanged.active_partner.as_ref().unwrap().species_id, 133);

        // Once Gen 2 is enabled, the exact same evolution succeeds.
        let evolved_name = GameEngine::complete_evolution(&mut store, &dex_gen12, &espeon_evo).unwrap();
        assert_eq!(evolved_name, "Espeon");
        let snap_evolved = store.load_snapshot().unwrap();
        assert_eq!(snap_evolved.active_partner.as_ref().unwrap().species_id, 196);
        assert_eq!(snap_evolved.item_qty("sun_stone"), 0);
    }

    #[test]
    fn m19_full_factory_reset_clears_pinned_task_while_soft_reset_preserves_it() {
        let tmp = TempDir::new().unwrap();
        let paths = make_test_paths(tmp.path());
        let dex = Pokedex::load(&[1]).unwrap();
        let mut cfg = AppConfig::default();
        let mut store = Store::open(&paths.db_file, "Red").unwrap();

        GameEngine::choose_starter(&mut store, &dex, 1, None, 99999).unwrap();
        let pinned = PinnedTask::from_input("PROJ-42 Fix auth flow", None, 1000).unwrap();
        crate::pet::save_pinned_task(&paths, &pinned).unwrap();
        assert!(crate::pet::load_pinned_task(&paths).is_some());

        // Soft reset preserves pinned task.
        GameEngine::reset_save(&mut store, &paths, &mut cfg, false).unwrap();
        assert!(crate::pet::load_pinned_task(&paths).is_some());

        // Full factory reset clears pinned_task.json.
        GameEngine::reset_save(&mut store, &paths, &mut cfg, true).unwrap();
        assert!(crate::pet::load_pinned_task(&paths).is_none());
        assert!(!crate::pet::pinned_task_path(&paths).exists());
    }
}
