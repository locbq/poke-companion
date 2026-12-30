use super::*;
use crate::signals::SignalSource;
use crate::signals::hooks::resolve_hook_emit_event;
use crate::signals::log_tail::{LogUpdate, ProviderLogTracker};
use crate::signals::task_context::TaskPhase;
use std::fs;

#[test]
fn cleanup_removes_only_owned_regular_files() {
    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    for style in ["animated", "animated_3d"] {
        let dir = paths.data_dir.join("sprites").join(style);
        fs::create_dir_all(&dir).unwrap();
        for name in [
            "25_1.gif",
            "1_0.gif",
            "0_0.gif",
            "1026_1.gif",
            "holiday.gif",
            "1_1.gif.bak",
        ] {
            fs::write(dir.join(name), "test").unwrap();
        }
    }
    assert_eq!(pet::clear_animated_gif_caches(&paths).unwrap(), 4);
    for style in ["animated", "animated_3d"] {
        let dir = paths.data_dir.join("sprites").join(style);
        assert!(dir.join("holiday.gif").is_file() && !dir.join("25_1.gif").exists());
    }
    for name in [
        "gen9_sprites.bin",
        "gen2_pokedex.json",
        "custom.json",
        "gen12_sprites.bin",
    ] {
        fs::write(paths.packs_dir.join(name), "user").unwrap();
    }
    assert_eq!(
        crate::data::packs::clear_legacy_packs_dir(&paths.data_dir).unwrap(),
        2
    );
    assert!(paths.packs_dir.join("custom.json").is_file());
}

#[cfg(any(unix, windows))]
#[test]
fn redirected_cache_directories_are_never_traversed() {
    for dir in [
        "sprites",
        "sprites/animated",
        "sprites/animated_3d",
        "packs",
    ] {
        let tmp = TempDir::new().unwrap();
        let paths = test_paths(tmp.path());
        let target = tmp.path().join("outside");
        fs::create_dir_all(target.join("animated")).unwrap();
        let entry = target.join(match dir {
            "sprites" => "animated/25_0.gif",
            "packs" => "gen9_sprites.bin",
            _ => "25_0.gif",
        });
        fs::write(&entry, "mine").unwrap();
        // Windows mklink treats forward slashes in a nested path as switches.
        let mut link = paths.data_dir.clone();
        link.extend(dir.split('/'));
        if link.exists() {
            fs::remove_dir(&link).unwrap();
        }
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link)
                .arg(&target)
                .status()
                .unwrap()
                .success()
        );
        if dir == "packs" {
            assert!(crate::data::packs::clear_legacy_packs_dir(&paths.data_dir).is_err());
        } else {
            assert!(pet::clear_animated_gif_caches(&paths).is_err());
        }
        assert_eq!(fs::read_to_string(entry).unwrap(), "mine");
    }
}

#[cfg(unix)]
#[test]
fn cleanup_refuses_linked_cache_entry() {
    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let outside = tmp.path().join("outside");
    fs::write(&outside, "data").unwrap();
    std::os::unix::fs::symlink(&outside, paths.packs_dir.join("gen2_sprites.bin")).unwrap();
    assert!(crate::data::packs::clear_legacy_packs_dir(&paths.data_dir).is_err());
    assert!(outside.exists());
}

#[test]
fn rejected_save_is_unchanged() {
    for version in ["4", "not-a-number", "0", ""] {
        let tmp = TempDir::new().unwrap();
        let paths = test_paths(tmp.path());
        let db = rusqlite::Connection::open(&paths.db_file).unwrap();
        db.execute_batch("CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT); INSERT INTO meta VALUES('trainer_name','Red');").unwrap();
        db.execute("INSERT INTO meta VALUES('schema_version',?1)", [version])
            .unwrap();
        let inspect = || {
            db.query_row("SELECT (SELECT group_concat(sql) FROM sqlite_schema),group_concat(key||'='||value) FROM meta",[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).unwrap()
        };
        let before = inspect();
        assert!(Store::open(&paths.db_file, "Blue").is_err());
        assert_eq!(before, inspect());
    }
}

#[test]
fn settings_are_merged_and_failed_writes_are_never_published() {
    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let mut cfg = AppConfig::load_or_create(&paths).unwrap();
    let mut other = cfg.clone();
    std::thread::scope(|scope| {
        scope.spawn(|| other.set_generation(&paths, 9, false).unwrap());
        scope.spawn(|| cfg.update(&paths, |c| c.audio.enabled = true).unwrap());
    });
    let saved = AppConfig::load_or_create(&paths).unwrap();
    assert!(!saved.gameplay.enabled_generations.contains(&9) && saved.audio.enabled);
    let mut stale = saved.clone();
    other.set_generation(&paths, 8, false).unwrap();
    stale.hud.gentle_roam = !stale.hud.gentle_roam;
    stale.save(&paths).unwrap();
    let merged = AppConfig::load_or_create(&paths).unwrap();
    assert!(!merged.gameplay.enabled_generations.contains(&8));
    assert_eq!(merged.hud.gentle_roam, stale.hud.gentle_roam);
    let mut bad = paths.clone();
    bad.config_file = paths.config_dir.clone();
    assert!(cfg.update(&bad, |c| c.audio.enabled = false).is_err());
    assert!(cfg.audio.enabled);
    let mut store =
        Store::open_with_busy_timeout(&paths.db_file, "Red", Duration::from_millis(5)).unwrap();
    let mut busy = Store::open(&paths.db_file, "Red").unwrap();
    busy.transact(|_| {
        assert!(
            cfg.commit_with_store(
                &paths,
                &mut store,
                |c| c.trainer_name = "Blue".into(),
                |tx| crate::db::set_meta(tx, "trainer_name", "Blue")
            )
            .is_err()
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(store.load_profile().unwrap().name, "Red");
    assert_eq!(
        AppConfig::load_or_create(&paths).unwrap().trainer_name,
        saved.trainer_name
    );
}

#[test]
fn factory_reset_rolls_back_on_save_failure_and_reports_pending_cleanup() {
    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let mut cfg = AppConfig::load_or_create(&paths).unwrap();
    cfg.update(&paths, |c| c.trainer_name = "Blue".into())
        .unwrap();
    let mut store = Store::open(&paths.db_file, "Blue").unwrap();
    GameEngine::choose_starter(&mut store, &Pokedex::load(&[1]).unwrap(), 25, None, 32).unwrap();
    let mut invalid = paths.clone();
    invalid.config_file = paths.config_dir.clone();
    assert!(GameEngine::reset_save(&mut store, &invalid, &mut cfg, true).is_err());
    assert!(store.has_active_partner().unwrap());
    // Fail after config replacement when Store bumps the revision.
    store.transact(|tx|{
 tx.execute_batch("CREATE TRIGGER fail_reset BEFORE UPDATE ON meta WHEN NEW.key='revision' AND EXISTS (SELECT 1 FROM meta WHERE key='config_commit') BEGIN SELECT RAISE(ABORT,'injected failure'); END;")?;
 Ok(())
 }).unwrap();
    assert!(GameEngine::reset_save(&mut store, &paths, &mut cfg, true).is_err());
    drop(store);
    let mut store = Store::open(&paths.db_file, "Red").unwrap();
    assert!(store.has_active_partner().unwrap());
    assert_eq!(
        AppConfig::load_or_create(&paths).unwrap().trainer_name,
        "Blue"
    );
    store
        .transact(|tx| {
            tx.execute_batch("DROP TRIGGER fail_reset")?;
            Ok(())
        })
        .unwrap();
    fs::create_dir(paths.runtime_dir.join("pet_pos.json")).unwrap();
    let err = GameEngine::reset_save(&mut store, &paths, &mut cfg, true).unwrap_err();
    assert!(err.to_string().contains("Cleanup pending"));
    assert!(
        !Store::open(&paths.db_file, "Red")
            .unwrap()
            .has_active_partner()
            .unwrap()
    );
    assert_eq!(
        AppConfig::load_or_create(&paths).unwrap().trainer_name,
        AppConfig::default().trainer_name
    );
}

#[test]
fn reset_invalidates_nickname_even_when_selection_index_survives() {
    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let mut cfg = AppConfig::default();
    let mut store = Store::open(&paths.db_file, "Red").unwrap();
    let mut other = Store::open(&paths.db_file, "Red").unwrap();
    let dex = Pokedex::load(&[1]).unwrap();
    GameEngine::choose_starter(&mut store, &dex, 25, None, 32).unwrap();
    let snap = store.load_snapshot().unwrap();
    let mut view = BoxViewState::for_active_partner(&snap);
    view.handle_key(
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
        &mut store,
        &snap,
        &dex,
        &cfg,
    )
    .unwrap();
    view.rename_buf = "old".to_owned();
    GameEngine::reset_save(&mut other, &paths, &mut cfg, false).unwrap();
    GameEngine::choose_starter(&mut other, &dex, 1, None, 32).unwrap();
    assert!(GameEngine::set_nickname(&mut store, snap.box_pokemon[0].id, Some("old")).is_err());
    let fresh = store.load_snapshot().unwrap();
    view.handle_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut store,
        &fresh,
        &dex,
        &cfg,
    )
    .unwrap();
    assert!(!view.renaming);
    assert_eq!(other.load_snapshot().unwrap().box_pokemon[0].nickname, None);
}

#[test]
fn lifetime_and_starters_are_independent_of_unrelated_generations() {
    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let mut store = Store::open(&paths.db_file, "Red").unwrap();
    store.transact(|tx|{for id in 1..=151 {tx.execute("INSERT INTO pokedex(species_id,caught,first_seen_at) VALUES(?1,1,'2026-01-01')",[id])?;} Ok(())}).unwrap();
    let mut dex = Pokedex::load(&[1]).unwrap();
    assert!(dex.is_valid_starter(126) && dex.is_valid_starter(25));
    dex.set_enabled_generations(&[2]);
    assert!(!dex.is_valid_starter(169) && !dex.is_valid_starter(208));
    for gens in [&[1][..], &[6], &[1, 2, 3, 4, 5, 6, 7, 8, 9]] {
        dex.set_enabled_generations(gens);
        assert_eq!(
            (
                store.load_status_summary().unwrap().caught_species_count,
                dex.lifetime_count()
            ),
            (151, 1025)
        );
        if gens == [6] {
            assert_eq!(dex.count(), 72);
            assert_eq!(
                store.load_snapshot().unwrap().generation_progress(6),
                Some((0, 72))
            );
            assert_eq!(
                (1..=151).filter(|&id| dex.is_species_enabled(id)).count(),
                0
            );
        }
        assert!(dex.starter_choices().iter().all(|s| !s.is_legendary));
    }
}

#[cfg(feature = "desktop")]
#[test]
fn offline_shiny_colors_differ_for_all_species() {
    let sprites = SpriteBank::load(&[1, 2, 3, 4, 5, 6, 7, 8, 9]).unwrap();
    for id in 1..=1025 {
        let a = sprites.get(id, false);
        let b = sprites.get(id, true);
        assert!(
            (a.width, a.height) != (b.width, b.height)
                || (0..a.height as usize)
                    .any(|y| (0..a.width as usize).any(|x| a.pixel(x, y) != b.pixel(x, y))),
            "duplicate shiny {id}"
        );
    }
}

#[test]
fn tool_identity_scopes_threads_and_handles_unscoped_overlap_both_ways() {
    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let cfg = AppConfig::default();
    let mut store = Store::open(&paths.db_file, "Red").unwrap();
    let dex = Pokedex::load(&[1]).unwrap();
    GameEngine::choose_starter(&mut store, &dex, 25, None, 32).unwrap();
    let mut award = |thread: &str, tool: &str, source| {
        let payload = serde_json::json!({"session_id":thread,"turn_id":"turn","tool_use_id":tool});
        let mut ev =
            resolve_hook_emit_event("claude", "tool", None, Some(&payload.to_string())).unwrap();
        ev.source = source;
        if thread.is_empty() {
            ev.session_key = None;
        }
        GameEngine::award_signal_event(&mut store, &dex, &cfg, &ev)
            .unwrap()
            .exp_gained
            > 0
    };
    use SignalSource::{Hook, Log};
    assert!(award("a", "1", Hook));
    assert!(!award("a", "1", Hook));
    assert!(award("b", "1", Hook));
    assert!(award("b", "2", Log));
    assert!(!award("b", "2", Hook));
    assert!(!award("", "2", Hook));
    assert!(award("", "3", Hook));
    assert!(!award("a", "3", Log));
}

#[test]
fn codex_transitions_stay_in_source_order() {
    let tmp = TempDir::new().unwrap();
    let now = Instant::now();
    let mut tracker = ProviderLogTracker::new("codex", "codex", vec![tmp.path().into()], now);
    tracker.set_enabled(true);
    tracker.poll(now);
    fs::write(
        tmp.path().join("live.jsonl"),
        concat!(
            r#"{"type":"function_call","call_id":"1","thread_id":"a"}"#,
            "\n",
            r#"{"type":"function_call","call_id":"2","thread_id":"b"}"#,
            "\n",
            r#"{"type":"turn_aborted","thread_id":"a"}"#,
            "\n",
            r#"{"type":"function_call_output","exit_code":1,"thread_id":"b"}"#,
            "\n",
            r#"{"type":"task_complete","thread_id":"a"}"#,
            "\n",
            r#"{"type":"user_message","message":"fix tests","thread_id":"a"}"#,
            "\n"
        ),
    )
    .unwrap();
    let items = tracker.poll_ordered(now + Duration::from_secs(65), None);
    let phases: Vec<_> = items
        .iter()
        .map(|i| match i {
            LogUpdate::Task(u) => u.phase,
            LogUpdate::Signal(s) => s.task_update.as_ref().unwrap().phase,
        })
        .collect();
    use TaskPhase::*;
    assert_eq!(
        phases,
        [Doing, Doing, Finished, HitSnag, Finished, Starting]
    );
    assert_eq!(
        items
            .iter()
            .filter(|i| matches!(i, LogUpdate::Signal(_)))
            .count(),
        3
    );
}

#[test]
fn discovery_opens_only_new_transcripts_and_drains_bursts() {
    for count in [1000, 10000] {
        let tmp = TempDir::new().unwrap();
        let line = concat!(
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"historical-abcdef"}}"#,
            "\n"
        );
        for i in 0..count {
            let path = tmp.path().join(format!("{i}.jsonl"));
            fs::write(&path, line).unwrap();
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(86400))
                .unwrap();
        }
        let now = Instant::now();
        let mut tracker = ProviderLogTracker::new("codex", "codex", vec![tmp.path().into()], now);
        tracker.set_enabled(true);
        assert!(tracker.poll(now).is_empty());
        assert_eq!(tracker.metrics.bytes_read, 16 * 64);
        for (round, n) in [1, 35, 1].into_iter().enumerate() {
            for i in 0..n {
                fs::write(
                    tmp.path().join(format!("new-{round}-{i}.jsonl")),
                    line.replace("historical-abcdef", &format!("id-{round}-{i}")),
                )
                .unwrap();
            }
            let reads = tracker.metrics.file_reads;
            let mut observed = 0;
            for tick in 0..4 {
                let batch =
                    tracker.poll(now + Duration::from_secs((round as u64 * 4 + tick + 1) * 65));
                assert!(batch.len() <= 16);
                observed += batch.len();
            }
            assert_eq!(observed, n);
            eprintln!(
                "{count} historical, {n} new: {} reads",
                tracker.metrics.file_reads - reads
            );
            assert!(tracker.metrics.file_reads - reads <= 2 * n);
        }
    }
}

#[test]
fn shared_git_diff_is_rewarded_once_per_worktree_and_cooldown() {
    use crate::signals::git_watcher::GitWatcherState;
    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let mut store = Store::open(&paths.db_file, "Red").unwrap();
    let dex = Pokedex::load(&[1]).unwrap();
    let cfg = AppConfig::default();
    GameEngine::choose_starter(&mut store, &dex, 25, None, 32).unwrap();
    let award = |db: &mut Store, dir: &str| {
        let now = Instant::now();
        let mut watcher =
            GitWatcherState::new("codex".into(), Some("sha".into()), Some(String::new()), now)
                .with_cwd(tmp.path().join(dir));
        let event = watcher
            .observe(now, Some("sha".into()), Some("M file".into()), || None)
            .unwrap();
        GameEngine::award_signal_event(db, &dex, &cfg, &event)
            .unwrap()
            .exp_gained
    };
    let mut second = Store::open(&paths.db_file, "Red").unwrap();
    assert!(award(&mut store, "first") > 0);
    assert_eq!(award(&mut second, "first"), 0);
    assert!(award(&mut second, "second") > 0);
    store
        .transact(|tx| {
            tx.execute(
                "UPDATE signal_dedup SET created_at_ms=created_at_ms-91000",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(award(&mut second, "first") > 0);
}
