pub mod models;

use anyhow::{Context, Result};
use chrono::Utc;
use models::{
    ActivityRecord, CaughtPokemon, PokedexEntry, TrainerProfile, TrainerSnapshot, WildEncounter,
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path, default_trainer_name: &str) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("Failed to open SQLite database at {}", path.display()))?;
        conn.busy_timeout(Duration::from_millis(5000))?;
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
            ",
        )?;

        let tx = self.conn.transaction()?;
        set_meta_if_absent(&tx, "schema_version", "1")?;
        set_meta_if_absent(&tx, "revision", "1")?;
        set_meta_if_absent(&tx, "trainer_name", default_trainer_name)?;

        // Classic 5x economy scale migration:
        // - Brand-new saves start with 500P and mark `economy_v2_scaled = "1"`.
        // - Existing v1 saves have their saved `pokecoins` multiplied by 5 exactly once.
        let existing_coins = get_meta(&tx, "pokecoins")?;
        let already_scaled = get_meta(&tx, "economy_v2_scaled")?.is_some();
        match existing_coins {
            None => {
                set_meta(&tx, "pokecoins", "500")?;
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

    pub fn load_snapshot(&self) -> Result<TrainerSnapshot> {
        let profile = self.load_profile()?;
        let box_pokemon = self.load_all_pokemon()?;
        let active_partner = profile
            .active_pokemon_id
            .and_then(|aid| box_pokemon.iter().find(|p| p.id == aid).cloned())
            .or_else(|| box_pokemon.first().cloned());

        let pokedex = self.load_pokedex()?;
        let inventory = self.load_inventory()?;
        let wild_encounter = self.load_wild_encounter()?;
        let recent_activity = self.load_recent_activity(12)?;

        Ok(TrainerSnapshot {
            profile,
            active_partner,
            box_pokemon,
            pokedex,
            inventory,
            wild_encounter,
            recent_activity,
        })
    }

    pub fn load_profile(&self) -> Result<TrainerProfile> {
        let mut map = BTreeMap::new();
        let mut stmt = self.conn.prepare("SELECT key, value FROM meta")?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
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

    fn load_all_pokemon(&self) -> Result<Vec<CaughtPokemon>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, species_id, nickname, level, exp, is_shiny, friendship, everstone, caught_at, caught_via
             FROM pokemon ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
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
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    fn load_pokedex(&self) -> Result<BTreeMap<u16, PokedexEntry>> {
        let mut stmt = self.conn.prepare(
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

    fn load_inventory(&self) -> Result<BTreeMap<String, u32>> {
        let mut stmt = self
            .conn
            .prepare("SELECT item_key, quantity FROM inventory WHERE quantity > 0")?;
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

    fn load_wild_encounter(&self) -> Result<Option<WildEncounter>> {
        self.conn
            .query_row(
                "SELECT species_id, level, is_shiny, spawned_at, source_reason FROM wild_encounter WHERE id = 1",
                [],
                |row| {
                    Ok(WildEncounter {
                        species_id: row.get::<_, i64>(0)? as u16,
                        level: row.get::<_, i64>(1)? as u8,
                        is_shiny: row.get::<_, i64>(2)? != 0,
                        spawned_at: row.get(3)?,
                        source_reason: row.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn load_activity(&self, limit: usize) -> Result<Vec<ActivityRecord>> {
        self.load_recent_activity(limit)
    }

    fn load_recent_activity(&self, limit: usize) -> Result<Vec<ActivityRecord>> {
        let mut stmt = self.conn.prepare(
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

    pub fn transact<T>(&mut self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let tx = self.conn.transaction()?;
        let res = f(&tx)?;
        bump_revision(&tx)?;
        tx.commit()?;
        Ok(res)
    }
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
