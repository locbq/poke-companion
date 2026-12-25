use crate::audio::synthesize_chiptune_wav;
use crate::cli::ShellKind;
use crate::config::{AppConfig, AppPaths, PacingPreset};
use crate::data::Pokedex;
use crate::data::packs::normalize_evolution_item;
use crate::db::Store;
use crate::game::evolution::{
    PendingEvolution, all_ready_evolutions, available_item_evolutions, check_level_evolution,
};
use crate::game::shop::find_shop_item;
use crate::game::{GameEngine, TaskSignalKind, exp_for_level, level_for_exp};
use crate::gui::textures::{build_pokeball_rgba, decode_trimmed_gif_frames};
use crate::pet::{self, PetPos, SessionLease};
use crate::pty::emulator::TerminalEmulator;
use crate::pty::{EmbeddedPty, PtyEvent, encode_key_event, encode_paste, matches_focus_hotkey};
use crate::signals::CompanionMood;
use crate::signals::adapters::{classify_log_line, count_gemini_json_str};
use crate::signals::connectors::{classify_foreground_app, connector_paths_for};
use crate::signals::git_watcher::spawn_git_watcher;
use crate::signals::hooks::{
    has_marker, install_hooks_in, is_hook_installed_in, render_shell_init, uninstall_hooks_in,
};
use crate::signals::pty_detector::{PtyTurnDetector, count_visible_non_ansi_bytes};
use crate::sprites::{SpriteBank, decode_sprite_pack, encode_sprite_pack};
use crate::ui::box_view::{BoxAction, BoxViewState};
use crate::ui::card::render_trainer_card_ansi;
use crate::ui::dex_view::DexViewState;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn test_paths(dir: &Path) -> AppPaths {
    let paths = AppPaths {
        config_dir: dir.join("cfg"),
        config_file: dir.join("cfg/config.toml"),
        data_dir: dir.join("data"),
        db_file: dir.join("data/save.db"),
        packs_dir: dir.join("data/packs"),
        runtime_dir: dir.join("data/runtime"),
    };
    paths.ensure_dirs().unwrap();
    paths
}

#[test]
fn gen1_pokedex_has_151_species_and_all_first_stage_starters() {
    let tmp = TempDir::new().unwrap();
    let dex = Pokedex::load(tmp.path(), &[1]).unwrap();
    assert_eq!(dex.count(), 151);

    let starters = dex.starter_choices();
    assert_eq!(starters.len(), 74);

    // Classic starters pinned at top
    let top5: Vec<u16> = starters.iter().take(5).map(|s| s.id).collect();
    assert_eq!(top5, vec![1, 4, 7, 25, 133]);

    // Non-traditional first-stage Pokemon are selectable (Gastly, Dratini, Abra, Magikarp)
    assert!(starters.iter().any(|s| s.id == 92)); // Gastly
    assert!(starters.iter().any(|s| s.id == 147)); // Dratini
    assert!(starters.iter().any(|s| s.id == 63)); // Abra
    assert!(starters.iter().any(|s| s.id == 129)); // Magikarp

    // Evolved & legendary species are NOT first-stage starters
    assert!(!starters.iter().any(|s| s.id == 6)); // Charizard
    assert!(!starters.iter().any(|s| s.id == 150)); // Mewtwo

    // All evolution targets resolve cleanly
    for sp in dex.all() {
        for rule in &sp.evolutions {
            assert!(dex.get(rule.to).is_some(), "missing target {}", rule.to);
        }
    }
}

#[test]
fn gen1_sprites_pack_loads_all_302_full_native_pixel_assets() {
    let tmp = TempDir::new().unwrap();
    let bank = SpriteBank::load(tmp.path(), &[1]).unwrap();
    assert_eq!(bank.count(), 302); // 151 normal + 151 shiny

    let pika_norm = bank.get(25, false);
    let pika_shiny = bank.get(25, true);
    assert!(pika_norm.width > 0 && pika_norm.height > 0);
    assert_ne!(pika_norm.pixels, pika_shiny.pixels);

    let charmander = bank.get(4, false);
    assert!(charmander.width >= 34 && charmander.height >= 38);

    // Round-trip PKSP encoding
    let encoded = encode_sprite_pack(&[(25, false, pika_norm.clone())]).unwrap();
    let mut decoded = HashMap::new();
    decode_sprite_pack(&encoded, &mut decoded).unwrap();
    assert_eq!(decoded.get(&(25, false)).unwrap().pixels, pika_norm.pixels);
}

#[test]
fn starter_leveling_evolution_everstone_and_item_evolutions() {
    let tmp = TempDir::new().unwrap();
    let dex = Pokedex::load(tmp.path(), &[1]).unwrap();
    let mut store = Store::open(&tmp.path().join("save.db"), "Ash").unwrap();
    let mut cfg = AppConfig::default();
    cfg.gameplay.pacing = PacingPreset::Fast;

    // Pick Gastly (#92) — non-traditional first-stage starter!
    let starter =
        GameEngine::choose_starter(&mut store, &dex, 92, Some("Spooky".into()), 99999).unwrap();
    assert_eq!(starter.level, 5);
    assert_eq!(starter.exp, exp_for_level(5));
    assert_eq!(starter.nickname.as_deref(), Some("Spooky"));

    // Award commits until Lv 25 triggers Gastly -> Haunter (#93) pending evolution
    let mut got_pending = None;
    for i in 0..45 {
        let res = GameEngine::award_signal(
            &mut store,
            &dex,
            &cfg,
            "claude",
            TaskSignalKind::GitCommit,
            &format!("Commit #{i}"),
        )
        .unwrap();
        assert!(res.exp_gained > 0);
        if res.old_level < res.new_level {
            assert!(res.leveled_up);
        }
        if let Some(p) = res.pending_evolution {
            got_pending = Some(p);
            break;
        }
    }

    let pending = got_pending.expect("Gastly should trigger Haunter evolution at Lv 25");
    assert_eq!(pending.from_species_id, 92);
    assert_eq!(pending.to_species_id, 93);

    // Complete level evolution Gastly -> Haunter
    let evolved_name = GameEngine::complete_evolution(&mut store, &dex, &pending).unwrap();
    assert_eq!(evolved_name, "Haunter");

    // Buy Link Cable in PokeMart and evolve Haunter -> Gengar (#94)!
    let rem = GameEngine::buy_item(&mut store, "link_cable", 1).unwrap();
    assert!(rem >= 0);
    let snap = store.load_snapshot().unwrap();
    let link_cables_before = snap.item_qty("link_cable");
    assert!(link_cables_before >= 1);
    let haunter = snap.active_partner.as_ref().unwrap();
    assert_eq!(haunter.species_id, 93);
    let item_evos = available_item_evolutions(haunter, &dex, &snap.inventory);
    assert_eq!(item_evos.len(), 1);
    assert_eq!(item_evos[0].0.to, 94);
    assert_eq!(item_evos[0].1, "link_cable");

    let gengar_evo = PendingEvolution {
        pokemon_id: haunter.id,
        from_species_id: 93,
        to_species_id: 94,
        consumed_item: Some("link_cable".to_string()),
    };
    let final_name = GameEngine::complete_evolution(&mut store, &dex, &gengar_evo).unwrap();
    assert_eq!(final_name, "Gengar");

    let final_snap = store.load_snapshot().unwrap();
    assert_eq!(final_snap.active_partner.as_ref().unwrap().species_id, 94);
    assert_eq!(
        final_snap.item_qty("link_cable"),
        link_cables_before - 1
    );
    assert!(final_snap.pokedex.get(&94).unwrap().caught);
    assert_eq!(level_for_exp(exp_for_level(36)), 36);

    // Everstone prevents level-up evolution on a Lv 20 Charmander
    let dummy = crate::db::models::CaughtPokemon {
        id: 99,
        species_id: 4,
        nickname: None,
        level: 20,
        exp: exp_for_level(20),
        is_shiny: false,
        friendship: 50,
        everstone: true,
        caught_at: String::new(),
        caught_via: "starter".into(),
    };
    assert!(check_level_evolution(&dummy, &dex).is_none());
}

#[test]
fn wild_encounter_catching_partner_switch_sqlite_sync_and_sprite_free_card() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("save.db");
    let dex = Pokedex::load(tmp.path(), &[1]).unwrap();
    let cfg = AppConfig::default();

    // Two concurrent SQLite WAL handles simulating GUI + CLI tab
    let mut tab1 = Store::open(&db_path, "Misty").unwrap();
    let tab2 = Store::open(&db_path, "Misty").unwrap();

    let starter = GameEngine::choose_starter(&mut tab1, &dex, 7, None, 99999).unwrap();
    let rev_before = tab2.revision().unwrap();
    assert!(rev_before > 1);

    let mut spawned = false;
    for _ in 0..8 {
        let res = GameEngine::award_signal(
            &mut tab1,
            &dex,
            &cfg,
            "codex",
            TaskSignalKind::GitCommit,
            "Ship feature",
        )
        .unwrap();
        if res.spawned_encounter.is_some() {
            spawned = true;
            break;
        }
    }
    assert!(spawned, "Expected milestone to spawn a wild Pokemon");

    let rev_after = tab2.revision().unwrap();
    assert!(rev_after > rev_before);
    let snap2 = tab2.load_snapshot().unwrap();
    assert!(snap2.wild_encounter.is_some());

    GameEngine::buy_item(&mut tab1, "great_ball", 1).unwrap();
    let mut caught_id = None;
    for _ in 0..25 {
        let s = tab1.load_snapshot().unwrap();
        if s.wild_encounter.is_none() {
            let _ = GameEngine::award_signal(
                &mut tab1,
                &dex,
                &cfg,
                "agy",
                TaskSignalKind::GitCommit,
                "More commits",
            );
            continue;
        }
        let ball = match GameEngine::best_available_ball(&s) {
            Some(b) => b,
            None => {
                let _ = GameEngine::award_signal(
                    &mut tab1,
                    &dex,
                    &cfg,
                    "agy",
                    TaskSignalKind::GitCommit,
                    "Earn coins for balls",
                );
                let _ = GameEngine::buy_item(&mut tab1, "poke_ball", 1);
                continue;
            }
        };
        let outcome = GameEngine::throw_ball(&mut tab1, &dex, ball).unwrap();
        assert!(outcome.level >= 2);
        if outcome.caught {
            let after = tab1.load_snapshot().unwrap();
            assert_eq!(after.box_pokemon.len(), 2);
            caught_id = Some(after.box_pokemon[1].id);
            break;
        }
    }

    let new_partner_id = caught_id.expect("Should catch wild Pokemon");
    assert_ne!(new_partner_id, starter.id);

    GameEngine::switch_partner(&mut tab1, new_partner_id).unwrap();
    let synced = tab2.load_snapshot().unwrap();
    assert_eq!(synced.active_partner.as_ref().unwrap().id, new_partner_id);

    // Clean text-only Trainer Card contains NO half-block terminal sprite characters!
    let card = render_trainer_card_ansi(&synced, &dex, &cfg);
    assert!(card.contains("Misty"));
    assert!(card.contains("TRAINER CARD"));
    assert!(!card.contains('▀'), "CLI card must not contain half-block sprite chars");
    assert!(!card.contains('▄'), "CLI card must not contain half-block sprite chars");
}

#[test]
fn reset_save_game_only_and_full_factory() {
    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let dex = Pokedex::load(&paths.packs_dir, &[1]).unwrap();
    let mut cfg = AppConfig::default();
    cfg.hud.pet_size = "large".to_string();
    cfg.gameplay.pacing = PacingPreset::Fast;
    cfg.connections.chatgpt_desktop = false;
    cfg.save(&paths).unwrap();

    // Seed a fake cached Gen 2 pack file to verify preservation vs factory wipe
    std::fs::write(paths.packs_dir.join("gen2_pokedex.json"), "[]").unwrap();

    let mut store = Store::open(&paths.db_file, "Red").unwrap();
    GameEngine::choose_starter(&mut store, &dex, 4, Some("Blaze".into()), 99999).unwrap();
    GameEngine::award_signal(
        &mut store,
        &dex,
        &cfg,
        "antigravity",
        TaskSignalKind::GitCommit,
        "Initial commit",
    )
    .unwrap();
    assert!(store.load_snapshot().unwrap().active_partner.is_some());

    // 1. Default Reset (game progress only): wipes Pokemon/Dex/Coins/Streak/Log, keeps Settings & Packs!
    GameEngine::reset_save(&mut store, &paths, &mut cfg, false).unwrap();
    let after_soft = store.load_snapshot().unwrap();
    assert!(after_soft.active_partner.is_none());
    assert!(after_soft.box_pokemon.is_empty());
    assert!(after_soft.pokedex.is_empty());
    assert_eq!(after_soft.profile.pokecoins, 100);
    assert_eq!(after_soft.profile.streak_days, 0);
    assert_eq!(after_soft.item_qty("poke_ball"), 0);
    assert!(after_soft.recent_activity.is_empty());

    // Settings, Connections & cached Gen 2 pack MUST be preserved
    assert_eq!(cfg.hud.pet_size, "large");
    assert_eq!(cfg.gameplay.pacing, PacingPreset::Fast);
    assert!(!cfg.connections.chatgpt_desktop);
    assert!(paths.packs_dir.join("gen2_pokedex.json").exists());

    // 2. Choose a new starter right after reset (grants fresh 5 starter Poke Balls),
    // then test Full Factory Reset (`full_factory = true`)
    GameEngine::choose_starter(&mut store, &dex, 25, None, 99999).unwrap();
    assert_eq!(store.load_snapshot().unwrap().item_qty("poke_ball"), 5);
    GameEngine::reset_save(&mut store, &paths, &mut cfg, true).unwrap();

    let after_hard = store.load_snapshot().unwrap();
    assert!(after_hard.active_partner.is_none());
    assert_eq!(cfg.hud.pet_size, "medium");
    assert_eq!(cfg.gameplay.pacing, PacingPreset::Normal);
    assert!(cfg.connections.chatgpt_desktop);
    assert!(!paths.packs_dir.join("gen2_pokedex.json").exists());
}

#[test]
fn desktop_connectors_paths_for_macos_and_windows_and_app_matching() {
    let home = Path::new("/Users/trainer");
    let win_home = Path::new("C:/Users/trainer");
    let win_roaming = Path::new("C:/Users/trainer/AppData/Roaming");
    let win_local = Path::new("C:/Users/trainer/AppData/Local");

    // macOS paths
    let agy_mac = connector_paths_for("antigravity", home, None, None, "macos");
    assert!(agy_mac[0].ends_with(Path::new(".gemini").join("antigravity").join("brain")));
    let claude_desk_mac = connector_paths_for("claude_desktop", home, None, None, "macos");
    assert!(claude_desk_mac.iter().any(|p| {
        p.to_string_lossy()
            .replace('\\', "/")
            .contains("Application Support/Claude/logs")
    }));
    let chatgpt_mac = connector_paths_for("chatgpt_desktop", home, None, None, "macos");
    assert!(chatgpt_mac[0].to_string_lossy().contains("com.openai.chat"));

    // Windows paths
    let claude_desk_win = connector_paths_for(
        "claude_desktop",
        win_home,
        Some(win_roaming),
        Some(win_local),
        "windows",
    );
    assert!(claude_desk_win.iter().any(|p| p.to_string_lossy().contains("Roaming") && p.to_string_lossy().contains("Claude")));
    let chatgpt_win = connector_paths_for(
        "chatgpt_desktop",
        win_home,
        Some(win_roaming),
        Some(win_local),
        "windows",
    );
    assert!(chatgpt_win.iter().any(|p| p.to_string_lossy().contains("Local") && p.to_string_lossy().contains("OpenAI")));

    // Foreground app name & bundle ID matching
    assert_eq!(classify_foreground_app("com.google.antigravity"), Some("antigravity"));
    assert_eq!(classify_foreground_app("Antigravity"), Some("antigravity"));
    assert_eq!(classify_foreground_app("com.anthropic.claudefordesktop"), Some("claude_desktop"));
    assert_eq!(classify_foreground_app("Claude"), Some("claude_desktop"));
    assert_eq!(classify_foreground_app("com.openai.chat"), Some("chatgpt_desktop"));
    assert_eq!(classify_foreground_app("ChatGPT"), Some("chatgpt_desktop"));
    assert_eq!(classify_foreground_app("Codex"), Some("codex"));
    assert_eq!(classify_foreground_app("Safari"), None);
}

#[test]
fn gui_textures_gif_trimming_and_pokeball_rgba_icon() {
    // 1. Poké Ball tray/window RGBA icon has transparent corners and red + white halves
    let rgba = build_pokeball_rgba(32);
    assert_eq!(rgba.len(), 32 * 32 * 4);
    assert_eq!(rgba[3], 0, "top-left corner should be transparent");
    let top_mid = ((8 * 32 + 16) * 4) as usize;
    assert!(rgba[top_mid] > 200 && rgba[top_mid + 3] == 255, "top half should be red");
    let bot_mid = ((24 * 32 + 16) * 4) as usize;
    assert!(rgba[bot_mid] > 200 && rgba[bot_mid + 1] > 200 && rgba[bot_mid + 2] > 200, "bottom half should be white");

    // 2. Encode a synthetic 2-frame 16x16 GIF with opaque pixels only inside [4..10, 5..11]
    // and verify `decode_trimmed_gif_frames` trims both frames to exact shared 6x6 union bbox!
    let mut gif_bytes = Vec::new();
    {
        use image::codecs::gif::GifEncoder;
        use image::{Delay, Frame, Rgba, RgbaImage};
        let mut enc = GifEncoder::new(&mut gif_bytes);
        let mut img1 = RgbaImage::from_pixel(16, 16, Rgba([0, 0, 0, 0]));
        img1.put_pixel(4, 5, Rgba([255, 0, 0, 255]));
        img1.put_pixel(7, 8, Rgba([255, 255, 0, 255]));
        let mut img2 = RgbaImage::from_pixel(16, 16, Rgba([0, 0, 0, 0]));
        img2.put_pixel(9, 10, Rgba([0, 255, 0, 255]));
        enc.encode_frame(Frame::from_parts(img1, 0, 0, Delay::from_numer_denom_ms(80, 1)))
            .unwrap();
        enc.encode_frame(Frame::from_parts(img2, 0, 0, Delay::from_numer_denom_ms(120, 1)))
            .unwrap();
    }
    let (w, h, frames) = decode_trimmed_gif_frames(&gif_bytes).unwrap();
    assert_eq!((w, h), (6, 6));
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].0.len(), 6 * 6 * 4);
    assert!(frames[0].1 >= 70 && frames[1].1 >= 100);
}

#[test]
fn pty_detector_strips_ansi_and_real_embedded_pty_renders_in_vt100() {
    assert_eq!(count_visible_non_ansi_bytes(b"\x1b[2J\x1b[H\x1b[38;2;255;0;0m"), 0);
    assert_eq!(count_visible_non_ansi_bytes(b"\x1b[32mHello\x1b[0m"), 5);

    let mut det = PtyTurnDetector::new("claude", 5);
    det.on_user_key(true);
    assert!(det.on_pty_output(b"\x1b[1;32m\x1b[K").is_none());

    let tmp = TempDir::new().unwrap();
    #[cfg(target_os = "windows")]
    let (shell_bin, args) = (
        "cmd.exe",
        vec!["/C".to_string(), "echo Hello Poke PTY".to_string()],
    );
    #[cfg(not(target_os = "windows"))]
    let (shell_bin, args) = (
        "/bin/sh",
        vec![
            "-c".to_string(),
            "printf '\\033[32mHello Poke PTY\\033[0m\\n'".to_string(),
        ],
    );
    let pty = EmbeddedPty::spawn(shell_bin, &args, tmp.path(), "test", 24, 80).unwrap();
    let mut emu = TerminalEmulator::new(24, 80);

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut exit_code = None;
    while Instant::now() < deadline {
        match pty.rx.recv_timeout(Duration::from_millis(50)) {
            Ok(PtyEvent::Output(bytes)) => emu.process(&bytes),
            Ok(PtyEvent::Exited(code)) => {
                exit_code = Some(code);
                break;
            }
            Err(_) => {}
        }
    }
    assert_eq!(exit_code, Some(0));
    assert!(emu.screen().contents().contains("Hello Poke PTY"));
}

#[test]
fn key_encoding_hotkey_matching_and_chiptune_wav() {
    let f2 = KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE);
    assert!(matches_focus_hotkey(&f2, "f2"));
    assert!(!matches_focus_hotkey(&f2, "alt+p"));

    let alt_p = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT);
    assert!(matches_focus_hotkey(&alt_p, "alt+p"));

    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(encode_key_event(ctrl_c, false), vec![3]);

    let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(encode_key_event(up, false), b"\x1b[A");
    assert_eq!(encode_key_event(up, true), b"\x1bOA");

    assert_eq!(encode_paste("hi", true), b"\x1b[200~hi\x1b[201~");
    assert_eq!(encode_paste("hi", false), b"hi");

    let wav = synthesize_chiptune_wav(&[(523.25, 60), (659.25, 60)], 0.5);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert!(wav.len() > 2000);
}

#[test]
fn pet_runtime_bridge_session_lease_pos_and_cli_mood_sync() {
    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());

    {
        let _lease = SessionLease::acquire(&paths).unwrap();
        assert_eq!(SessionLease::active_count(&paths), 1);

        pet::save_pet_pos(&paths, PetPos { x: 420.0, y: 310.0 }).unwrap();
        let pos = pet::load_pet_pos(&paths).expect("saved pos");
        assert_eq!((pos.x, pos.y), (420.0, 310.0));

        pet::write_cli_mood(
            &paths,
            "gemini",
            CompanionMood::Thinking,
            Some("+28 XP".into()),
        )
        .unwrap();
        let sig = pet::read_cli_mood(&paths).expect("cli mood signal");
        assert_eq!(sig.provider, "gemini");
        assert_eq!(sig.mood, "thinking");
        assert_eq!(sig.toast_text.as_deref(), Some("+28 XP"));
        assert!(sig.toast_id > 0);
    }

    assert_eq!(SessionLease::active_count(&paths), 0);
}

#[test]
fn multi_cli_hooks_install_backup_idempotency_and_uninstall() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();

    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(
        home.join(".claude/settings.json"),
        r#"{"theme":"dark","hooks":{}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(home.join(".codex/config.toml"), "model = \"o3\"\n").unwrap();
    std::fs::create_dir_all(home.join(".gemini")).unwrap();
    std::fs::write(home.join(".gemini/settings.json"), r#"{"vimMode":true}"#).unwrap();

    assert!(!is_hook_installed_in(home, "claude"));
    install_hooks_in(home, None).unwrap();
    install_hooks_in(home, None).unwrap();

    assert!(is_hook_installed_in(home, "claude"));
    assert!(is_hook_installed_in(home, "codex"));
    assert!(is_hook_installed_in(home, "gemini"));
    assert!(home.join(".claude/settings.json.poke.bak").exists());
    assert!(home.join(".codex/config.toml.poke.bak").exists());
    assert!(home.join(".gemini/settings.json.poke.bak").exists());

    let claude_raw = std::fs::read_to_string(home.join(".claude/settings.json")).unwrap();
    assert!(claude_raw.contains("\"theme\": \"dark\""));
    assert_eq!(
        claude_raw
            .matches("poke hook-emit --provider claude --event stop")
            .count(),
        1
    );

    uninstall_hooks_in(home, None).unwrap();
    assert!(!is_hook_installed_in(home, "claude"));
    assert!(!is_hook_installed_in(home, "codex"));
    assert!(!is_hook_installed_in(home, "gemini"));
    assert!(
        std::fs::read_to_string(home.join(".codex/config.toml"))
            .unwrap()
            .contains("model = \"o3\"")
    );

    // Codex refuses to clobber a custom user-defined notify setting
    std::fs::write(
        home.join(".codex/config.toml"),
        "notify = [\"my-custom-notifier\"]\n",
    )
    .unwrap();
    install_hooks_in(home, Some("codex")).unwrap();
    let custom = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert!(custom.contains("my-custom-notifier"));
    assert!(!has_marker(&home.join(".codex/config.toml"), "poke hook-emit"));
}

#[test]
fn native_log_adapters_classify_claude_codex_agy_and_gemini_json() {
    assert_eq!(
        classify_log_line(
            "claude",
            r#"{"type":"assistant","stop_reason":"end_turn"}"#
        )
        .map(|(k, _)| k),
        Some(TaskSignalKind::AiTurn)
    );
    assert_eq!(
        classify_log_line("codex", r#"{"type":"function_call","name":"shell"}"#).map(|(k, _)| k),
        Some(TaskSignalKind::ToolBurst)
    );
    assert_eq!(
        classify_log_line("agy", r#"{"role":"model","content":"done"}"#).map(|(k, _)| k),
        Some(TaskSignalKind::AiTurn)
    );

    let gemini_json = r#"{
      "messages": [
        {"type": "user", "content": "fix bug"},
        {"type": "gemini", "toolCalls": [{"name": "read_file"}]},
        {"type": "gemini", "content": "Fixed!"}
      ]
    }"#;
    assert_eq!(count_gemini_json_str(gemini_json), (2, 1));
}

#[test]
fn shell_init_guards_against_recursive_wrapping_and_stones_normalize_to_shop() {
    for shell in [ShellKind::Zsh, ShellKind::Bash, ShellKind::Fish] {
        let script = render_shell_init(shell);
        assert!(script.contains("POKE_WRAPPED"));
        assert!(script.contains("claude"));
        assert!(script.contains("codex"));
        assert!(script.contains("agy"));
        assert!(script.contains("gemini"));
    }

    for raw in [
        "fire-stone",
        "water-stone",
        "thunder-stone",
        "leaf-stone",
        "moon-stone",
        "sun-stone",
        "shiny-stone",
        "dusk-stone",
        "dawn-stone",
        "ice-stone",
        "metal-coat",
    ] {
        let key = normalize_evolution_item(raw);
        assert!(
            find_shop_item(&key).is_some(),
            "normalized item '{key}' from '{raw}' missing from SHOP_CATALOG"
        );
    }
}

#[test]
fn dex_filtered_scroll_bounds_and_box_level_evo() {
    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let dex = Pokedex::load(&paths.packs_dir, &[1]).unwrap();
    let cfg = AppConfig::default();
    let mut store = Store::open(&paths.db_file, "Blue").unwrap();

    let mut dex_ui = DexViewState {
        query: "fire".to_string(),
        ..Default::default()
    };
    let fire_count = dex_ui.filtered_species(&dex).len();
    assert!(fire_count > 0 && fire_count < 30);
    for _ in 0..40 {
        dex_ui.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &dex);
    }
    assert_eq!(dex_ui.selected, fire_count - 1);

    let starter = GameEngine::choose_starter(&mut store, &dex, 4, None, 99999).unwrap();
    store
        .transact(|tx| {
            tx.execute(
                "UPDATE pokemon SET level = 18, exp = ?1, everstone = 0 WHERE id = ?2",
                rusqlite::params![exp_for_level(18) as i64, starter.id],
            )?;
            Ok(())
        })
        .unwrap();
    let snap = store.load_snapshot().unwrap();
    let mut box_ui = BoxViewState::default();
    let act = box_ui
        .handle_key(
            KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
            &mut store,
            &snap,
            &dex,
            &cfg,
        )
        .unwrap();
    match act {
        BoxAction::TriggerEvolution(p) => {
            assert_eq!(p.from_species_id, 4);
            assert_eq!(p.to_species_id, 5);
            assert!(p.consumed_item.is_none());
        }
        other => panic!("Expected level evolution trigger from Box [e], got {other:?}"),
    }
}

#[test]
fn git_watcher_detects_new_commit_in_real_repo() {
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();

    let run_git = |args: &[&str]| {
        let st = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Ash")
            .env("GIT_AUTHOR_EMAIL", "ash@pallet.town")
            .env("GIT_COMMITTER_NAME", "Ash")
            .env("GIT_COMMITTER_EMAIL", "ash@pallet.town")
            .status()
            .unwrap();
        assert!(st.success(), "git {:?} failed", args);
    };

    run_git(&["init", "-q"]);
    std::fs::write(dir.join("hello.txt"), "v1\n").unwrap();
    run_git(&["add", "hello.txt"]);
    run_git(&["commit", "-q", "-m", "Initial commit"]);

    let (tx, rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    spawn_git_watcher(dir.to_path_buf(), "claude".into(), tx, stop.clone());

    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(dir.join("hello.txt"), "v2\n").unwrap();
    run_git(&["add", "hello.txt"]);
    run_git(&["commit", "-q", "-m", "Add Pikachu feature"]);

    let deadline = Instant::now() + Duration::from_secs(7);
    let mut saw_commit = None;
    while Instant::now() < deadline {
        if let Ok(sig) = rx.recv_timeout(Duration::from_millis(200))
            && sig.kind == TaskSignalKind::GitCommit
        {
            saw_commit = Some(sig);
            break;
        }
    }
    stop.store(true, Ordering::Relaxed);

    let sig = saw_commit.expect("GitWatcher should detect the new commit");
    assert!(sig.summary.contains("Add Pikachu feature"));
}

#[test]
fn legends_manual_evolution_ready_list_everstone_and_eevee_branches() {
    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let dex = Pokedex::load(&paths.packs_dir, &[1]).unwrap();
    let mut cfg = AppConfig::default();
    cfg.gameplay.pacing = PacingPreset::Fast;
    let mut store = Store::open(&paths.db_file, "Akari").unwrap();

    // 1. Charmander hits Lv 16 -> manual Legends-style notification, NEVER auto-evolves!
    let charm = GameEngine::choose_starter(&mut store, &dex, 4, None, 99999).unwrap();
    let mut hit_ready = false;
    for _ in 0..25 {
        let res = GameEngine::award_signal(
            &mut store,
            &dex,
            &cfg,
            "claude",
            TaskSignalKind::GitCommit,
            "Code",
        )
        .unwrap();
        if res.pending_evolution.is_some() {
            let (toast, _) = pet::toast_from_award(&res, &dex, &cfg);
            assert!(toast.as_ref().is_some_and(|t| t.contains("Ready to Evolve")));
            // Species is STILL Charmander (#4) until trainer clicks Evolve!
            assert_eq!(
                store.load_snapshot().unwrap().active_partner.unwrap().species_id,
                4
            );
            hit_ready = true;
            break;
        }
    }
    assert!(hit_ready);

    let snap = store.load_snapshot().unwrap();
    let ready = all_ready_evolutions(snap.active_partner.as_ref().unwrap(), &dex, &snap.inventory);
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].to_species_id, 5);
    assert!(ready[0].consumed_item.is_none());

    // 2. Equipping Everstone cleanly suppresses the `↑ Evolve` indicator
    GameEngine::cancel_evolution_hold_everstone(&mut store, charm.id).unwrap();
    let snap_ev = store.load_snapshot().unwrap();
    assert!(
        all_ready_evolutions(
            snap_ev.active_partner.as_ref().unwrap(),
            &dex,
            &snap_ev.inventory
        )
        .is_empty()
    );

    // 3. Branching Eevee (#133) with Water Stone + Fire Stone exposes both branches cleanly
    let mut store2 = Store::open(&tmp.path().join("eevee.db"), "Rei").unwrap();
    GameEngine::choose_starter(&mut store2, &dex, 133, None, 99999).unwrap();
    store2
        .transact(|tx| {
            crate::db::add_inventory(tx, "water_stone", 1)?;
            crate::db::add_inventory(tx, "fire_stone", 1)?;
            Ok(())
        })
        .unwrap();
    let eevee_snap = store2.load_snapshot().unwrap();
    let branches: Vec<u16> = all_ready_evolutions(
        eevee_snap.active_partner.as_ref().unwrap(),
        &dex,
        &eevee_snap.inventory,
    )
    .iter()
    .map(|r| r.to_species_id)
    .collect();
    assert_eq!(branches, vec![134, 136]); // Vaporeon & Flareon
}

#[test]
fn egui_default_fonts_support_all_gui_unicode_symbols() {
    let ctx = eframe::egui::Context::default();
    // Scan every GUI source file's non-comment lines to ensure zero missing-glyph `□` boxes!
    let gui_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/gui");
    let mut used_non_ascii = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir(&gui_dir).unwrap().flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("rs") {
            let content = std::fs::read_to_string(&p).unwrap();
            for line in content.lines() {
                let code_part = line.split("//").next().unwrap_or("");
                for ch in code_part.chars() {
                    if !ch.is_ascii() {
                        used_non_ascii.insert(ch);
                    }
                }
            }
        }
    }
    assert!(!used_non_ascii.is_empty());

    let _ = ctx.run(eframe::egui::RawInput::default(), |ctx| {
        ctx.fonts(|fonts| {
            let fid = eframe::egui::FontId::proportional(14.0);
            let missing_uv = fonts
                .layout_no_wrap("\u{FFFD}".to_string(), fid.clone(), eframe::egui::Color32::WHITE)
                .rows[0]
                .glyphs[0]
                .uv_rect;
            let mut missing_list = Vec::new();
            for &ch in &used_non_ascii {
                let galley = fonts.layout_no_wrap(
                    ch.to_string(),
                    fid.clone(),
                    eframe::egui::Color32::WHITE,
                );
                let uv = galley.rows[0].glyphs[0].uv_rect;
                if uv == missing_uv {
                    missing_list.push(format!("'{ch}' (U+{:04X})", ch as u32));
                }
            }
            assert!(
                missing_list.is_empty(),
                "Missing in egui default font: {:?}",
                missing_list
            );
        });
    });
}

#[test]
fn multi_monitor_negative_x_portrait_display_keeps_hover_and_menu_on_pets_screen() {
    use crate::gui::macos_overlay::cocoa_rect_to_egui_rect;
    use crate::gui::pet_viewport::{position_context_menu, position_hover_card};
    use eframe::egui::{Pos2, Rect, Vec2};

    // Primary right screen: 1920x1080 at Cocoa (0, 0)
    let primary = cocoa_rect_to_egui_rect(1080.0, 0.0, 0.0, 1920.0, 1080.0);
    assert_eq!(primary.left(), 0.0);
    assert_eq!(primary.top(), 0.0);
    assert_eq!(primary.right(), 1920.0);
    assert_eq!(primary.bottom(), 1080.0);

    // Secondary left vertical portrait screen: 1080x1920 at Cocoa (-1080, -400)
    let left_portrait = cocoa_rect_to_egui_rect(1080.0, -1080.0, -400.0, 1080.0, 1920.0);
    assert_eq!(left_portrait.left(), -1080.0);
    assert_eq!(left_portrait.right(), 0.0);
    assert_eq!(left_portrait.top(), -440.0);
    assert_eq!(left_portrait.bottom(), 1480.0);

    // Pet dragged onto the left portrait monitor at x = -500, y = 400
    let pet = Rect::from_min_size(Pos2::new(-500.0, 400.0), Vec2::new(158.0, 174.0));
    let card_sz = Vec2::new(298.0, 206.0);
    let card_pos = position_hover_card(pet, card_sz, left_portrait);
    // Hover card MUST stay on the left monitor (negative X), centered above pet!
    assert!(card_pos.x < 0.0 && card_pos.x >= left_portrait.left() + 10.0);
    assert!(card_pos.x + card_sz.x <= left_portrait.right() - 10.0);
    assert!((card_pos.y - (pet.top() - card_sz.y - 6.0)).abs() < 0.1);

    // Pet dragged near the right seam of the left monitor (x = -170): card clamps inside left monitor, never jumps to right monitor
    let pet_seam = Rect::from_min_size(Pos2::new(-170.0, 400.0), Vec2::new(158.0, 174.0));
    let card_seam = position_hover_card(pet_seam, card_sz, left_portrait);
    assert!(card_seam.x + card_sz.x <= left_portrait.right() - 10.0);

    // Context menu flips to left of pet near right edge of left monitor and stays inside left monitor
    let menu_sz = Vec2::new(240.0, 404.0);
    let menu_seam = position_context_menu(pet_seam, menu_sz, left_portrait);
    assert!(menu_seam.x < pet_seam.left());
    assert!(menu_seam.x >= left_portrait.left() + 10.0);
    assert!(menu_seam.x + menu_sz.x <= left_portrait.right() - 10.0);
}

#[test]
fn incomplete_gen_pack_detects_missing_sprites_and_merges_repairs_atomically() {
    use crate::data::packs::{
        find_missing_pack_sprites, merge_and_save_pack_sprites, pack_json_path, pack_sprites_path,
    };

    let tmp = TempDir::new().unwrap();
    let packs_dir = tmp.path();

    // Simulate a partially downloaded Gen 2 pack (only Cleffa #173 present; Totodile #158 missing!)
    let gen1 = SpriteBank::load(packs_dir, &[1]).unwrap();
    let sample_sprite = gen1.get(25, false).clone();
    std::fs::write(pack_json_path(packs_dir, 2), "[]").unwrap();
    let partial_bin = encode_sprite_pack(&[(173, false, sample_sprite.clone())]).unwrap();
    std::fs::write(pack_sprites_path(packs_dir, 2), partial_bin).unwrap();

    let bank_before = SpriteBank::load(packs_dir, &[1, 2]).unwrap();
    assert!(bank_before.has(173, false));
    assert!(!bank_before.has(158, false));

    let missing = find_missing_pack_sprites(packs_dir, &[1, 2], &bank_before);
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].0, 2);
    assert!(missing[0].1.contains(&(158, false)));
    assert!(!missing[0].1.contains(&(173, false)));

    // Merge repaired Totodile (#158) normal & shiny without losing existing Cleffa (#173)!
    let added = merge_and_save_pack_sprites(
        packs_dir,
        2,
        vec![
            (158, false, sample_sprite.clone()),
            (158, true, sample_sprite),
        ],
    )
    .unwrap();
    assert_eq!(added, 2);

    let bank_after = SpriteBank::load(packs_dir, &[1, 2]).unwrap();
    assert!(bank_after.has(173, false));
    assert!(bank_after.has(158, false));
    assert!(bank_after.has(158, true));

    // Candidate URLs must prefer jsDelivr CDN and fall back to raw.githubusercontent.com
    let urls = crate::data::packs::sprite_candidate_urls(152, false, None);
    assert!(urls[0].starts_with("https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/"));
    assert!(urls[1].starts_with("https://raw.githubusercontent.com/PokeAPI/sprites/master/"));
}
