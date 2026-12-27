pub mod models;

use anyhow::{Context, Result};
use chrono::Utc;
use models::{
    ActivityRecord, CaughtPokemon, PokedexEntry, StatusSummary, TrainerProfile, TrainerSnapshot,
    WildEncounter,
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_millis(5000);

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path, default_trainer_name: &str) -> Result<Self> {
        Self::open_with_busy_timeout(path, default_trainer_name, DEFAULT_BUSY_TIMEOUT)
    }

    pub fn open_with_busy_timeout(
        path: &Path,
        default_trainer_name: &str,
        busy_timeout: Duration,
    ) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("Failed to open SQLite database at {}", path.display()))?;
        conn.busy_timeout(busy_timeout)?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            ",
        )?;

        let mut store = Self { conn };
        store.migrate(default_trainer_name)?;
        Ok(store)
    }

    fn migrate(&mut self, default_trainer_name: &str) -> Result<()> {
        self.conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS pokemon (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                species_id INTEGER NOT NULL,
                nickname TEXT,
                level INTEGER NOT NULL,
                exp INTEGER NOT NULL,
                is_shiny INTEGER NOT NULL DEFAULT 0,
                friendship INTEGER NOT NULL DEFAULT 20,
                everstone INTEGER NOT NULL DEFAULT 0,
                caught_at TEXT NOT NULL,
                caught_via TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS pokedex (
                species_id INTEGER PRIMARY KEY,
                seen INTEGER NOT NULL DEFAULT 1,
                caught INTEGER NOT NULL DEFAULT 0,
                shiny_caught INTEGER NOT NULL DEFAULT 0,
                first_seen_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS inventory (
                item_key TEXT PRIMARY KEY,
                quantity INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS wild_encounter (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                encounter_id INTEGER NOT NULL DEFAULT 1,
                species_id INTEGER NOT NULL,
                level INTEGER NOT NULL,
                is_shiny INTEGER NOT NULL DEFAULT 0,
                spawned_at TEXT NOT NULL,
                source_reason TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS activity_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at TEXT NOT NULL,
                provider TEXT NOT NULL,
                event_kind TEXT NOT NULL,
                exp_awarded INTEGER NOT NULL,
                coins_awarded INTEGER NOT NULL,
                summary TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS signal_dedup (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                event_key TEXT UNIQUE,
                provider TEXT NOT NULL,
                kind TEXT NOT NULL,
                source TEXT NOT NULL,
                priority INTEGER NOT NULL,
                session_key TEXT,
                created_at_ms INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_signal_dedup_lookup
                ON signal_dedup (provider, kind, created_at_ms);
            ",
        )?;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        // Upgrade existing v1 wild_encounter tables lacking encounter_id
        let has_encounter_id = {
            let mut stmt = tx.prepare("PRAGMA table_info(wild_encounter)")?;
            let names: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<_>>()?;
            names.iter().any(|n| n == "encounter_id")
        };
        if !has_encounter_id {
            tx.execute(
                "ALTER TABLE wild_encounter ADD COLUMN encounter_id INTEGER NOT NULL DEFAULT 1",
                [],
            )?;
        }

        set_meta_if_absent(&tx, "schema_version", "2")?;
        set_meta_if_absent(&tx, "revision", "1")?;
        set_meta_if_absent(&tx, "trainer_name", default_trainer_name)?;
        set_meta_if_absent(&tx, "next_encounter_id", "2")?;

        // Classic 5x economy scale migration:
        // - Brand-new saves start with 2,000P and mark `economy_v2_scaled = "1"`.
        // - Existing v1 saves have their saved `pokecoins` multiplied by 5 exactly once.
        let existing_coins = get_meta(&tx, "pokecoins")?;
        let already_scaled = get_meta(&tx, "economy_v2_scaled")?.is_some();
        match existing_coins {
            None => {
                set_meta(&tx, "pokecoins", "2000")?;
                set_meta(&tx, "economy_v2_scaled", "1")?;
            }
            Some(raw) if !already_scaled => {
                let scaled = raw.parse::<i64>().unwrap_or(100).saturating_mul(5);
                set_meta(&tx, "pokecoins", &scaled.to_string())?;
                set_meta(&tx, "economy_v2_scaled", "1")?;
            }
            Some(_) => {}
        }

        set_meta_if_absent(&tx, "streak_days", "0")?;
        set_meta_if_absent(&tx, "best_streak", "0")?;
        set_meta_if_absent(&tx, "total_tasks", "0")?;
        set_meta_if_absent(&tx, "total_commits", "0")?;
        set_meta_if_absent(&tx, "total_exp_earned", "0")?;
        set_meta_if_absent(&tx, "milestone_counter", "0")?;
        tx.commit()?;
        Ok(())
    }

    pub fn revision(&self) -> Result<i64> {
        let val: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'revision'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(val.and_then(|s| s.parse::<i64>().ok()).unwrap_or(1))
    }

    /// Runs a multi-query read inside a single SQLite deferred read transaction so all queries
    /// observe a consistent point-in-time WAL snapshot.
    pub fn read_tx<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let tx = self.conn.unchecked_transaction()?;
        let res = f(&tx)?;
        tx.commit()?;
        Ok(res)
    }

    /// Fast O(1) check whether any active partner/Pokemon exists without loading the PC box.
    pub fn has_active_partner(&self) -> Result<bool> {
        self.read_tx(|tx| Ok(load_active_partner_tx(tx)?.is_some()))
    }

    /// Lightweight projection for `poke status`: reads only profile meta, the single active
    /// partner row, the single wild encounter row, and SQL aggregate counts for Box/Pokédex.
    pub fn load_status_summary(&self) -> Result<StatusSummary> {
        self.read_tx(|tx| {
            let profile = load_profile_tx(tx)?;
            let active_partner = load_active_partner_for_profile_tx(tx, profile.active_pokemon_id)?;
            let wild_encounter = load_wild_encounter_tx(tx)?;
            let box_count = count_pokemon_tx(tx)?;
            let (caught_species_count, seen_species_count, shiny_species_count): (i64, i64, i64) =
                tx.query_row(
                    "SELECT
                        COALESCE(SUM(CASE WHEN caught != 0 THEN 1 ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN seen != 0 THEN 1 ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN shiny_caught != 0 THEN 1 ELSE 0 END), 0)
                     FROM pokedex",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;

            Ok(StatusSummary {
                profile,
                active_partner,
                wild_encounter,
                box_count,
                caught_species_count: caught_species_count.max(0) as usize,
                seen_species_count: seen_species_count.max(0) as usize,
                shiny_species_count: shiny_species_count.max(0) as usize,
            })
        })
    }

    pub fn load_snapshot(&self) -> Result<TrainerSnapshot> {
        self.read_tx(|tx| {
            let profile = load_profile_tx(tx)?;
            let box_pokemon = load_all_pokemon_tx(tx)?;
            let active_partner = profile
                .active_pokemon_id
                .and_then(|aid| box_pokemon.iter().find(|p| p.id == aid).cloned())
                .or_else(|| box_pokemon.first().cloned());

            let pokedex = load_pokedex_tx(tx)?;
            let inventory = load_inventory_tx(tx)?;
            let wild_encounter = load_wild_encounter_tx(tx)?;
            let recent_activity = load_recent_activity_tx(tx, 12)?;

            Ok(TrainerSnapshot {
                profile,
                active_partner,
                box_pokemon,
                pokedex,
                inventory,
                wild_encounter,
                recent_activity,
            })
        })
    }

    pub fn load_profile(&self) -> Result<TrainerProfile> {
        self.read_tx(load_profile_tx)
    }

    pub fn load_activity(&self, limit: usize) -> Result<Vec<ActivityRecord>> {
        self.read_tx(|tx| load_recent_activity_tx(tx, limit))
    }

    /// Runs a short `BEGIN IMMEDIATE` write transaction and bumps `meta.revision` exactly once
    /// upon commit.
    pub fn transact<T>(&mut self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let res = f(&tx)?;
        bump_revision(&tx)?;
        tx.commit()?;
        Ok(res)
    }

    /// Runs a short `BEGIN IMMEDIATE` write transaction that acquires the write lock before
    /// reading mutable prerequisites, and bumps `meta.revision` once **only** when the closure
    /// reports `changed == true`.
    pub fn transact_if_changed<T>(
        &mut self,
        f: impl FnOnce(&Transaction<'_>) -> Result<(bool, T)>,
    ) -> Result<T> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (changed, res) = f(&tx)?;
        if changed {
            bump_revision(&tx)?;
            tx.commit()?;
        } else {
            tx.rollback()?;
        }
        Ok(res)
    }

    /// Returns `EXPLAIN QUERY PLAN` lines for diagnostic and performance-regression tests.
    pub fn explain_query_plan(&self, sql: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(3))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }
}

fn map_pokemon_row(row: &Row<'_>) -> rusqlite::Result<CaughtPokemon> {
    Ok(CaughtPokemon {
        id: row.get(0)?,
        species_id: row.get::<_, i64>(1)? as u16,
        nickname: row.get(2)?,
        level: row.get::<_, i64>(3)? as u8,
        exp: row.get::<_, i64>(4)? as u64,
        is_shiny: row.get::<_, i64>(5)? != 0,
        friendship: row.get::<_, i64>(6)? as u16,
        everstone: row.get::<_, i64>(7)? != 0,
        caught_at: row.get(8)?,
        caught_via: row.get(9)?,
    })
}

pub fn load_profile_tx(tx: &Transaction<'_>) -> Result<TrainerProfile> {
    let mut map = BTreeMap::new();
    let mut stmt = tx.prepare("SELECT key, value FROM meta")?;
    let rows =
        stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
    for r in rows {
        let (k, v) = r?;
        map.insert(k, v);
    }

    Ok(TrainerProfile {
        name: map
            .get("trainer_name")
            .cloned()
            .unwrap_or_else(|| "Red".to_string()),
        revision: parse_i64(&map, "revision", 1),
        active_pokemon_id: map
            .get("active_pokemon_id")
            .and_then(|s| s.parse::<i64>().ok()),
        pokecoins: parse_i64(&map, "pokecoins", 0),
        streak_days: parse_u64(&map, "streak_days", 0) as u32,
        best_streak: parse_u64(&map, "best_streak", 0) as u32,
        last_active_date: map.get("last_active_date").cloned().filter(|s| !s.is_empty()),
        total_tasks: parse_u64(&map, "total_tasks", 0),
        total_commits: parse_u64(&map, "total_commits", 0),
        total_exp_earned: parse_u64(&map, "total_exp_earned", 0),
        milestone_counter: parse_u64(&map, "milestone_counter", 0) as u32,
    })
}

pub fn load_pokemon_by_id_tx(tx: &Transaction<'_>, id: i64) -> Result<Option<CaughtPokemon>> {
    tx.query_row(
        "SELECT id, species_id, nickname, level, exp, is_shiny, friendship, everstone, caught_at, caught_via
         FROM pokemon WHERE id = ?1",
        params![id],
        map_pokemon_row,
    )
    .optional()
    .map_err(Into::into)
}

fn load_active_partner_for_profile_tx(
    tx: &Transaction<'_>,
    active_pokemon_id: Option<i64>,
) -> Result<Option<CaughtPokemon>> {
    if let Some(aid) = active_pokemon_id
        && let Some(mon) = load_pokemon_by_id_tx(tx, aid)?
    {
        return Ok(Some(mon));
    }
    tx.query_row(
        "SELECT id, species_id, nickname, level, exp, is_shiny, friendship, everstone, caught_at, caught_via
         FROM pokemon ORDER BY id ASC LIMIT 1",
        [],
        map_pokemon_row,
    )
    .optional()
    .map_err(Into::into)
}

pub fn load_active_partner_tx(tx: &Transaction<'_>) -> Result<Option<CaughtPokemon>> {
    let active_id = get_meta(tx, "active_pokemon_id")?.and_then(|s| s.parse::<i64>().ok());
    load_active_partner_for_profile_tx(tx, active_id)
}

fn load_all_pokemon_tx(tx: &Transaction<'_>) -> Result<Vec<CaughtPokemon>> {
    let mut stmt = tx.prepare(
        "SELECT id, species_id, nickname, level, exp, is_shiny, friendship, everstone, caught_at, caught_via
         FROM pokemon ORDER BY id ASC",
    )?;
    let rows = stmt.query_map([], map_pokemon_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn load_pokedex_tx(tx: &Transaction<'_>) -> Result<BTreeMap<u16, PokedexEntry>> {
    let mut stmt = tx.prepare(
        "SELECT species_id, seen, caught, shiny_caught, first_seen_at FROM pokedex",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(PokedexEntry {
            species_id: row.get::<_, i64>(0)? as u16,
            seen: row.get::<_, i64>(1)? != 0,
            caught: row.get::<_, i64>(2)? != 0,
            shiny_caught: row.get::<_, i64>(3)? != 0,
            first_seen_at: row.get(4)?,
        })
    })?;
    let mut map = BTreeMap::new();
    for r in rows {
        let entry = r?;
        map.insert(entry.species_id, entry);
    }
    Ok(map)
}

fn load_inventory_tx(tx: &Transaction<'_>) -> Result<BTreeMap<String, u32>> {
    let mut stmt = tx.prepare("SELECT item_key, quantity FROM inventory WHERE quantity > 0")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?.max(0) as u32))
    })?;
    let mut map = BTreeMap::new();
    for r in rows {
        let (k, q) = r?;
        map.insert(k, q);
    }
    Ok(map)
}

pub fn load_wild_encounter_tx(tx: &Transaction<'_>) -> Result<Option<WildEncounter>> {
    tx.query_row(
        "SELECT encounter_id, species_id, level, is_shiny, spawned_at, source_reason
         FROM wild_encounter WHERE id = 1",
        [],
        |row| {
            Ok(WildEncounter {
                encounter_id: row.get(0)?,
                species_id: row.get::<_, i64>(1)? as u16,
                level: row.get::<_, i64>(2)? as u8,
                is_shiny: row.get::<_, i64>(3)? != 0,
                spawned_at: row.get(4)?,
                source_reason: row.get(5)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

pub fn count_caught_species_tx(tx: &Transaction<'_>) -> Result<usize> {
    let count: i64 =
        tx.query_row("SELECT COUNT(*) FROM pokedex WHERE caught != 0", [], |r| {
            r.get(0)
        })?;
    Ok(count.max(0) as usize)
}

pub fn count_pokemon_tx(tx: &Transaction<'_>) -> Result<usize> {
    let count: i64 = tx.query_row("SELECT COUNT(*) FROM pokemon", [], |r| r.get(0))?;
    Ok(count.max(0) as usize)
}

pub fn next_encounter_id_tx(tx: &Transaction<'_>) -> Result<i64> {
    let next = get_meta(tx, "next_encounter_id")?
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(2)
        .max(1);
    set_meta(tx, "next_encounter_id", &(next + 1).to_string())?;
    Ok(next)
}

fn load_recent_activity_tx(tx: &Transaction<'_>, limit: usize) -> Result<Vec<ActivityRecord>> {
    let mut stmt = tx.prepare(
        "SELECT id, created_at, provider, event_kind, exp_awarded, coins_awarded, summary
         FROM activity_log ORDER BY id DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map(params![limit as i64], |row| {
        Ok(ActivityRecord {
            id: row.get(0)?,
            created_at: row.get(1)?,
            provider: row.get(2)?,
            event_kind: row.get(3)?,
            exp_awarded: row.get(4)?,
            coins_awarded: row.get(5)?,
            summary: row.get(6)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn now_iso() -> String {
    Utc::now().to_rfc3339()
}

pub fn get_meta(tx: &Transaction<'_>, key: &str) -> Result<Option<String>> {
    tx.query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
        r.get(0)
    })
    .optional()
    .map_err(Into::into)
}

pub fn set_meta(tx: &Transaction<'_>, key: &str, value: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

fn set_meta_if_absent(tx: &Transaction<'_>, key: &str, value: &str) -> Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO meta (key, value) VALUES (?1, ?2)",
        params![key, value],
    )?;
    Ok(())
}

fn bump_revision(tx: &Transaction<'_>) -> Result<()> {
    let rev = get_meta(tx, "revision")?
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(1);
    set_meta(tx, "revision", &(rev + 1).to_string())
}

pub fn add_inventory(tx: &Transaction<'_>, item_key: &str, delta: i32) -> Result<u32> {
    let cur: i64 = tx
        .query_row(
            "SELECT quantity FROM inventory WHERE item_key = ?1",
            params![item_key],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let next = (cur + delta as i64).max(0);
    tx.execute(
        "INSERT INTO inventory (item_key, quantity) VALUES (?1, ?2)
         ON CONFLICT(item_key) DO UPDATE SET quantity = excluded.quantity",
        params![item_key, next],
    )?;
    Ok(next as u32)
}

/// Atomically decrements an inventory item using a positive-quantity predicate.
/// Returns `Ok(true)` iff `amount` was available and deducted; returns `Ok(false)` without
/// mutating inventory if stock was insufficient.
pub fn consume_inventory_item_tx(
    tx: &Transaction<'_>,
    item_key: &str,
    amount: u32,
) -> Result<bool> {
    if amount == 0 {
        return Ok(true);
    }
    let updated = tx.execute(
        "UPDATE inventory
         SET quantity = quantity - ?2
         WHERE item_key = ?1 AND quantity >= ?2",
        params![item_key, amount as i64],
    )?;
    Ok(updated == 1)
}

pub fn mark_pokedex(
    tx: &Transaction<'_>,
    species_id: u16,
    caught: bool,
    shiny: bool,
) -> Result<()> {
    let now = now_iso();
    tx.execute(
        "INSERT INTO pokedex (species_id, seen, caught, shiny_caught, first_seen_at)
         VALUES (?1, 1, ?2, ?3, ?4)
         ON CONFLICT(species_id) DO UPDATE SET
            seen = 1,
            caught = MAX(caught, excluded.caught),
            shiny_caught = MAX(shiny_caught, excluded.shiny_caught)",
        params![
            species_id as i64,
            if caught { 1 } else { 0 },
            if caught && shiny { 1 } else { 0 },
            now
        ],
    )?;
    Ok(())
}

pub fn log_activity(
    tx: &Transaction<'_>,
    provider: &str,
    event_kind: &str,
    exp_awarded: i64,
    coins_awarded: i64,
    summary: &str,
) -> Result<()> {
    tx.execute(
        "INSERT INTO activity_log (created_at, provider, event_kind, exp_awarded, coins_awarded, summary)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![now_iso(), provider, event_kind, exp_awarded, coins_awarded, summary],
    )?;
    // Keep table lean
    tx.execute(
        "DELETE FROM activity_log WHERE id NOT IN (SELECT id FROM activity_log ORDER BY id DESC LIMIT 200)",
        [],
    )?;
    Ok(())
}

fn parse_i64(map: &BTreeMap<String, String>, key: &str, default: i64) -> i64 {
    map.get(key)
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(default)
}

fn parse_u64(map: &BTreeMap<String, String>, key: &str, default: u64) -> u64 {
    map.get(key)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(default)
}
