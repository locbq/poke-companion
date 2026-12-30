use super::{
    AppConfig, AppPaths, ConnectorUpdate, FilePollMeta, GameEngine, Pokedex, Receiver, Store,
    TrainerSnapshot, WakeupCallback, read_file_poll_meta,
};
use crate::game::AwardResult;
use crate::signals::connectors::is_connector_enabled;
use anyhow::Result;
use std::sync::mpsc::{self, SyncSender};
use std::time::Duration;

const BATCH_SIZE: usize = 32;

#[derive(Default)]
pub(super) struct Batch {
    pub updates: Vec<(ConnectorUpdate, Result<AwardResult>)>,
    pub snapshot: Option<TrainerSnapshot>,
    pub config: Option<(FilePollMeta, AppConfig)>,
    pub fled: Option<String>,
    pub error: Option<String>,
}

pub(super) fn spawn(
    input: Receiver<ConnectorUpdate>,
    paths: AppPaths,
    mut config: AppConfig,
    mut dex: Pokedex,
    mut revision: i64,
    wake: WakeupCallback,
) -> (Receiver<Batch>, SyncSender<i64>) {
    let (tx, rx) = mpsc::sync_channel(2);
    let (expiry, requests) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut store = match Store::open(&paths.db_file, &config.trainer_name) {
            Ok(store) => store,
            Err(err) => {
                let _ = tx.send(Batch {
                    error: Some(format!("Cannot open background save: {err}")),
                    ..Default::default()
                });
                wake();
                return;
            }
        };
        let mut stamp = None;
        loop {
            let first = match input.recv_timeout(Duration::from_millis(250)) {
                Ok(update) => Some(update),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
            let mut batch = Batch::default();
            let meta = read_file_poll_meta(&paths.config_file);
            if meta != stamp {
                match AppConfig::load_or_create(&paths) {
                    Ok(new) => {
                        config = new;
                        stamp = meta;
                        dex.set_enabled_generations(&config.gameplay.enabled_generations);
                        batch.config = Some((meta, config.clone()));
                    }
                    Err(err) => batch.error = Some(format!("Cannot reload settings: {err:#}")),
                }
            }
            for update in first.into_iter().chain(input.try_iter()).take(BATCH_SIZE) {
                // Recheck at consumption time. A provider may have been paused after
                // its watcher queued the event, including a non-reward task update.
                let provider = match &update {
                    ConnectorUpdate::Signal(sig) => Some(sig.provider.as_str()),
                    ConnectorUpdate::TaskActivity(task)
                    | ConnectorUpdate::SeedTaskActivity(task, _) => Some(task.provider.as_str()),
                    ConnectorUpdate::ActiveApp(id) => *id,
                    ConnectorUpdate::Statuses(_) => None,
                };
                if let Some(provider) = provider {
                    let id = match provider {
                        "claude" => "claude_code",
                        "agy" => "antigravity",
                        id => id,
                    };
                    if !is_connector_enabled(&config.connections, id) {
                        if matches!(update, ConnectorUpdate::ActiveApp(_)) {
                            batch.updates.push((
                                ConnectorUpdate::ActiveApp(None),
                                Ok(AwardResult::default()),
                            ));
                        }
                        continue;
                    }
                }
                let result = match &update {
                    ConnectorUpdate::Signal(sig) => {
                        GameEngine::award_signal_event(&mut store, &dex, &config, sig)
                    }
                    _ => Ok(AwardResult::default()),
                };
                batch.updates.push((update, result));
            }
            if let Ok(id) = requests.try_recv() {
                match GameEngine::expire_wild_encounter_for(&mut store, &dex, Some(id)) {
                    Ok(Some((_, name, _))) => batch.fled = Some(name),
                    Ok(None) => {}
                    Err(err) => batch.error = Some(format!("Encounter save failed: {err}")),
                }
            }
            match store.revision() {
                Ok(current) if current != revision => match store.load_snapshot() {
                    Ok(fresh) => {
                        revision = fresh.profile.revision;
                        batch.snapshot = Some(fresh);
                    }
                    Err(err) => batch.error = Some(format!("Cannot reload progress: {err}")),
                },
                Err(err) => batch.error = Some(format!("Cannot read save: {err}")),
                _ => {}
            }
            if batch.snapshot.is_some()
                || batch.config.is_some()
                || !batch.updates.is_empty()
                || batch.error.is_some()
                || batch.fled.is_some()
            {
                if tx.send(batch).is_err() {
                    return;
                }
                wake();
            }
        }
    });
    (rx, expiry)
}

#[cfg(test)]
fn test_paths(tmp: &tempfile::TempDir) -> AppPaths {
    let root = tmp.path();
    AppPaths {
        config_dir: root.join("cfg"),
        config_file: root.join("cfg/config.toml"),
        data_dir: root.join("data"),
        db_file: root.join("data/save.db"),
        packs_dir: root.join("data/packs"),
        runtime_dir: root.join("data/runtime"),
    }
}

#[test]
fn audit_ordered_background_batches_under_writer_contention() {
    use crate::signals::hooks::resolve_hook_emit_event;
    use std::time::Instant;
    for count in [10, 1000, 10000] {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(&tmp);
        let mut cfg = AppConfig::load_or_create(&paths).unwrap();
        cfg.set_generation(&paths, 9, false).unwrap();
        let dex = Pokedex::load(&cfg.gameplay.enabled_generations).unwrap();
        let mut writer = Store::open(&paths.db_file, "Red").unwrap();
        GameEngine::choose_starter(&mut writer, &dex, 25, None, 32).unwrap();
        writer
            .transact(|tx| {
                tx.execute(
                    "WITH RECURSIVE n(i) AS (SELECT 2 UNION ALL SELECT i+1 FROM n WHERE i < ?1)
                INSERT INTO pokemon(species_id,level,exp,caught_at,caught_via)
                SELECT 1,5,225,'2026-01-01','test' FROM n",
                    [count],
                )?;
                Ok(())
            })
            .unwrap();
        let before = writer.load_profile().unwrap();
        let (tx, input) = mpsc::channel();
        let (rx, _) = spawn(
            input,
            paths.clone(),
            cfg.clone(),
            dex,
            before.revision,
            std::sync::Arc::new(|| {}),
        );
        let wait = Duration::from_secs(10);
        rx.recv_timeout(wait).unwrap().config.unwrap();
        writer
            .transact(|_| {
                for i in 0..64 {
                    let payload = serde_json::json!({
                        "type": "agent-turn-complete",
                        "turn-id": i.to_string(),
                    });
                    let sig = resolve_hook_emit_event(
                        "codex",
                        "turn",
                        Some(&i.to_string()),
                        Some(&payload.to_string()),
                    )
                    .unwrap();
                    tx.send(ConnectorUpdate::Signal(sig)).unwrap();
                }
                std::thread::sleep(Duration::from_millis(30));
                let start = Instant::now();
                assert!(rx.try_recv().is_err());
                eprintln!("Box {count}: UI poll under lock {:?}", start.elapsed());
                Ok(())
            })
            .unwrap();
        let mut received = 0;
        let mut exp = 0;
        let mut loads = 0;
        while received < 64 {
            let batch = rx.recv_timeout(wait).unwrap();
            assert!(batch.error.is_none());
            assert!(batch.updates.len() <= BATCH_SIZE);
            for (item, res) in batch.updates {
                let ConnectorUpdate::Signal(event) = item else {
                    panic!("unexpected update")
                };
                assert_eq!(event.summary, received.to_string());
                received += 1;
                exp += res.unwrap().exp_gained;
            }
            let snap = batch.snapshot.unwrap();
            loads += 1;
            assert_eq!(snap.box_pokemon.len(), count as usize);
            assert_eq!(snap.profile.total_exp_earned, before.total_exp_earned + exp);
        }
        assert!(loads <= 3);
        eprintln!("Box {count}: {loads} snapshots for {received} events");
        GameEngine::reset_save(&mut writer, &paths, &mut cfg, true).unwrap();
        let reset = rx.recv_timeout(wait).unwrap();
        assert!(
            reset
                .config
                .unwrap()
                .1
                .gameplay
                .enabled_generations
                .contains(&9)
        );
        assert!(reset.snapshot.unwrap().active_partner.is_none());
    }
}

#[test]
fn two_wrappers_and_hub_share_rewards_settings_and_progress() {
    use crate::signals::hooks::resolve_hook_emit_event;
    use crate::signals::task_context::{SessionTaskTracker, TaskPhase};
    use crate::ui::session::RewardWorker;
    use std::time::Instant;

    let tmp = tempfile::tempdir().unwrap();
    let paths = test_paths(&tmp);
    let mut cfg = AppConfig::load_or_create(&paths).unwrap();
    let dex = Pokedex::load(&cfg.gameplay.enabled_generations).unwrap();
    let mut db = Store::open(&paths.db_file, "Red").unwrap();
    GameEngine::choose_starter(&mut db, &dex, 25, None, 32).unwrap();
    let (tx, input) = mpsc::channel();
    let (hub, _) = spawn(
        input,
        paths.clone(),
        cfg.clone(),
        dex.clone(),
        db.revision().unwrap(),
        std::sync::Arc::new(|| {}),
    );
    let wait = Duration::from_secs(5);
    let next = || {
        let batch = hub.recv_timeout(wait).unwrap();
        assert!(batch.error.is_none(), "{:?}", batch.error);
        batch
    };
    assert!(next().config.unwrap().1.connections.claude_code);
    let mut wrappers = [0, 1].map(|_| {
        RewardWorker::spawn(
            paths.clone(),
            dex.clone(),
            cfg.clone(),
            "claude".into(),
            false,
        )
    });
    let event = resolve_hook_emit_event(
        "claude",
        "tool",
        None,
        Some(r#"{"session_id":"shared","tool_use_id":"first","tool_name":"Write"}"#),
    )
    .unwrap();
    let mut abort = event.task_update.clone().unwrap();
    abort.phase = TaskPhase::Finished;
    for worker in &wrappers {
        assert!(worker.enqueue(event.clone()));
        assert!(worker.enqueue_task(abort.clone()));
    }
    tx.send(ConnectorUpdate::Signal(event.clone())).unwrap();
    tx.send(ConnectorUpdate::TaskActivity(abort)).unwrap();
    let mut tracker = SessionTaskTracker::new(None);
    let mut observed = Vec::new();
    while observed.len() < 2 {
        for (item, result) in next().updates {
            result.unwrap();
            let task = match item {
                ConnectorUpdate::Signal(sig) => sig.task_update.unwrap(),
                ConnectorUpdate::TaskActivity(task) => task,
                _ => panic!("unexpected connector event"),
            };
            observed.push(task.phase);
            tracker.observe(&task, Instant::now());
        }
    }
    assert_eq!(observed, [TaskPhase::Doing, TaskPhase::Finished]);
    assert!(!tracker.has_running_session(Instant::now()));

    cfg.update(&paths, |c| c.connections.claude_code = false)
        .unwrap();
    loop {
        if let Some((_, current)) = next().config {
            assert!(!current.connections.claude_code);
            break;
        }
    }
    let mut second = event.clone();
    second.event_key = Some("evt:claude:tool:second".to_owned());
    tx.send(ConnectorUpdate::TaskActivity(
        second.task_update.clone().unwrap(),
    ))
    .unwrap();
    tx.send(ConnectorUpdate::Signal(second.clone())).unwrap();
    tx.send(ConnectorUpdate::Statuses(Vec::new())).unwrap();
    loop {
        let batch = next();
        if !batch.updates.is_empty() {
            assert!(matches!(
                batch.updates.as_slice(),
                [(ConnectorUpdate::Statuses(_), _)]
            ));
            break;
        }
    }
    let count = || {
        db.read_tx(|tx| {
            Ok(tx.query_row("SELECT count(*) FROM signal_dedup", [], |r| {
                r.get::<_, i64>(0)
            })?)
        })
        .unwrap()
    };
    assert_eq!(count(), 1);
    // An explicit wrapper still owns the foreground session after passive monitoring pauses.
    for worker in &wrappers {
        assert!(worker.enqueue(second.clone()));
    }
    for worker in &mut wrappers {
        worker.shutdown(true);
    }
    assert_eq!(count(), 2);

    db.transact(|tx| {
        crate::db::add_inventory(tx, "master_ball", 1)?;
        tx.execute(
            "INSERT OR REPLACE INTO wild_encounter VALUES(1,73,1,5,0,?1,'test')",
            [chrono::Utc::now().to_rfc3339()],
        )?;
        Ok(())
    })
    .unwrap();
    GameEngine::throw_ball_for_encounter(&mut db, &dex, "master_ball", Some(73)).unwrap();
    let caught_revision = db.revision().unwrap();
    loop {
        if let Some(snap) = next().snapshot
            && snap.profile.revision == caught_revision
        {
            assert_eq!(snap.box_pokemon.len(), 2);
            assert!(snap.wild_encounter.is_none());
            break;
        }
    }
    GameEngine::reset_save(&mut db, &paths, &mut cfg, true).unwrap();
    let mut reset_profile = false;
    let mut reset_config = false;
    while !reset_profile || !reset_config {
        let batch = next();
        reset_profile |= batch.snapshot.is_some_and(|s| s.box_pokemon.is_empty());
        reset_config |= batch.config.is_some_and(|(_, c)| c.connections.claude_code);
    }
}
