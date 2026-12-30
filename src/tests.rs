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
#[cfg(feature = "desktop")]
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
#[cfg(feature = "desktop")]
use crate::sprites::{SpriteBank, decode_sprite_pack, encode_sprite_pack};
use crate::ui::box_view::{BoxAction, BoxViewState};
use crate::ui::card::render_trainer_card_ansi;
use crate::ui::dex_view::DexViewState;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
#[cfg(feature = "desktop")]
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
    let dex = Pokedex::load(&[1]).unwrap();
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

    // All evolution targets resolve cleanly across the bundled National Dex
    for sp in dex.all() {
        for rule in &sp.evolutions {
            assert!(dex.get(rule.to).is_some(), "missing target {}", rule.to);
        }
    }
}

#[cfg(feature = "desktop")]
#[test]
fn gen1_sprites_pack_loads_all_302_full_native_pixel_assets() {
    let bank = SpriteBank::load(&[1]).unwrap();
    assert_eq!(bank.count(), 302); // 151 normal + 151 shiny

    let pika_norm = bank.get(25, false);
    let pika_shiny = bank.get(25, true);
    assert!(pika_norm.width > 0 && pika_norm.height > 0);
    assert_ne!(pika_norm.palette, pika_shiny.palette);

    let charmander = bank.get(4, false);
    assert!(charmander.width >= 34 && charmander.height >= 38);

    // Round-trip compact indexed PKSP encoding
    let encoded = encode_sprite_pack(&[(25, false, pika_norm.clone())]).unwrap();
    let mut decoded = HashMap::new();
    decode_sprite_pack(&encoded, &mut decoded).unwrap();
    let roundtrip = decoded.get(&(25, false)).unwrap();
    assert_eq!(roundtrip, pika_norm);
    assert_eq!(std::mem::size_of_val(&roundtrip.pixels[0]), 1);
}

#[test]
fn all_9_generations_bundled_offline_special_exclusions_cross_gen_evos_and_balls() {
    use crate::data::packs::ALL_GENERATIONS;
    use crate::game::encounter::{RarityTier, species_rarity};
    use crate::game::evolution::all_ready_evolutions;
    use std::collections::BTreeMap;

    let dex = Pokedex::load(&ALL_GENERATIONS).unwrap();
    assert_eq!(dex.count(), 1025);

    #[cfg(feature = "desktop")]
    let bank = SpriteBank::load(&ALL_GENERATIONS).unwrap();
    #[cfg(feature = "desktop")]
    assert_eq!(bank.count(), 2050); // 1,025 normal + 1,025 shiny

    // Spot-check Gen 6-9 sprites & Showdown slugs
    for pid in [656u16, 722, 810, 906, 1025] {
        #[cfg(feature = "desktop")]
        {
            assert!(bank.has(pid, false), "missing normal sprite #{pid}");
            assert!(bank.has(pid, true), "missing shiny sprite #{pid}");
        }
        let sp = dex.get(pid).unwrap();
        assert!(!sp.showdown_slug().is_empty());
    }

    // Featured starters (all 27 regional starters + Pikachu + Eevee = 29) pinned at top
    let starters = dex.starter_choices();
    assert!(starters.len() >= 400);
    let top29: Vec<u16> = starters.iter().take(29).map(|s| s.id).collect();
    assert!(top29.contains(&1) && top29.contains(&25) && top29.contains(&133));
    assert!(top29.contains(&155) && top29.contains(&258) && top29.contains(&393));
    assert!(top29.contains(&501) && top29.contains(&656) && top29.contains(&722));
    assert!(top29.contains(&813) && top29.contains(&906));

    // Pikachu (#25) stays selectable alongside Pichu (#172) when Gen 2 is enabled!
    assert!(dex.is_valid_starter(25));
    assert!(dex.is_valid_starter(172));

    // Legendaries, Mythicals, Paradox Pokémon, and Ultra Beasts MUST be excluded from starters
    // AND classified as Legendary rarity tier!
    for special_id in [150u16, 151, 384, 793, 799, 803, 984, 987, 1006, 1023, 1025] {
        assert!(
            !dex.is_valid_starter(special_id),
            "Special species #{special_id} must NOT be a starter"
        );
        let sp = dex.get(special_id).unwrap();
        assert_eq!(
            species_rarity(sp),
            RarityTier::Legendary,
            "Special species #{special_id} ({}) must be Legendary tier",
            sp.name
        );
    }

    // Cross-gen & branched evolutions: Eevee has all 8 branches across Gen 1-6, and only 3 in Gen 1-only
    let mut inv = BTreeMap::new();
    for key in [
        "fire_stone",
        "water_stone",
        "thunder_stone",
        "leaf_stone",
        "moon_stone",
        "sun_stone",
        "prism_stone",
        "link_cable",
    ] {
        inv.insert(key.to_string(), 3);
    }
    let eevee_mon = crate::db::models::CaughtPokemon {
        id: 1,
        species_id: 133,
        nickname: None,
        level: 25,
        exp: 1000,
        is_shiny: false,
        friendship: 70,
        everstone: false,
        caught_at: String::new(),
        caught_via: "starter".to_string(),
    };
    let eevee_all = all_ready_evolutions(&eevee_mon, &dex, &inv);
    assert_eq!(eevee_all.len(), 8, "Eevee should expose all 8 Eeveelutions");

    let dex_gen1 = Pokedex::load(&[1]).unwrap();
    let eevee_g1 = all_ready_evolutions(&eevee_mon, &dex_gen1, &inv);
    assert_eq!(eevee_g1.len(), 3, "Gen 1-only should gate Eevee to 3 Kanto forms");

    // Multi-branch level evolutions: Tyrogue (#236) at Lv 20 offers all 3 Hitmons!
    let tyrogue_mon = crate::db::models::CaughtPokemon {
        species_id: 236,
        level: 20,
        ..eevee_mon.clone()
    };
    let tyrogue_evos = all_ready_evolutions(&tyrogue_mon, &dex, &inv);
    assert_eq!(tyrogue_evos.len(), 3);

    // Disabling Gen 2 preserves caught Gen 2 metadata & sprites via sync_generations
    let mut dex_toggle = dex.clone();
    assert!(dex_toggle.disable_generation(2));
    assert!(!dex_toggle.is_species_enabled(197)); // Umbreon filtered out of active dex/wild
    assert_eq!(dex_toggle.get(197).unwrap().name, "Umbreon");
    #[cfg(feature = "desktop")]
    {
        let mut bank_toggle = SpriteBank::load(&[1]).unwrap();
        bank_toggle.sync_generations(&[1], &[197]).unwrap();
        assert!(bank_toggle.has(197, false));

        // Official PokéAPI item sprites bundled offline for all 12 PokéMart items (including authentic Ultra & Great Ball!)
        for item in crate::game::shop::SHOP_CATALOG {
            let sp = bank
                .item_sprite(item.key)
                .unwrap_or_else(|| panic!("missing official bundled item sprite for {}", item.key));
            assert!(sp.width > 0 && sp.height > 0 && !sp.palette.is_empty());
        }
        let poke = bank.pokeball_for("poke_ball");
        let great = bank.pokeball_for("great_ball");
        let ultra = bank.pokeball_for("ultra_ball");
        assert_ne!(poke, great);
        assert_ne!(poke, ultra);
        assert_ne!(great, ultra);
        assert!(
            ultra
                .palette
                .iter()
                .any(|&(r, g, b)| r > 180 && g > 140 && b < 110),
            "Official Ultra Ball sprite must contain golden-yellow stripe pixels"
        );
        assert!(
            great
                .palette
                .iter()
                .any(|&(r, g, b)| r > 160 && g < 100 && b < 100),
            "Official Great Ball sprite must contain red accent pixels"
        );
        assert!(
            great
                .palette
                .iter()
                .any(|&(r, _g, b)| b > 150 && r < 120),
            "Official Great Ball sprite must contain blue dome pixels"
        );
    }
}

#[cfg(feature = "desktop")]
#[test]
fn bundled_official_type_badge_pngs_cover_all_18_types() {
    use crate::data::packs::bundled_type_badge_png;
    use crate::data::species::PokemonType;
    use crate::sprites::decode_type_badge_rgba;
    use std::collections::HashSet;

    let mut unique_payloads = HashSet::new();
    for ty in PokemonType::ALL {
        let png = bundled_type_badge_png(ty);
        assert!(
            png.starts_with(b"\x89PNG\r\n\x1a\n"),
            "Bundled badge for {} must be a valid PNG",
            ty.label()
        );
        assert!(
            unique_payloads.insert(png),
            "Duplicate type badge PNG payload detected for {}",
            ty.label()
        );

        let (w, h, rgba) = decode_type_badge_rgba(ty)
            .unwrap_or_else(|e| panic!("Failed to decode {} badge: {e}", ty.label()));
        assert_eq!((w, h), (200, 40), "Official Scarlet & Violet badge should be 200x40");
        assert_eq!(rgba.len(), (w * h * 4) as usize);

        // Rounded transparent pill corners + opaque pill interior must both be preserved.
        let top_left_alpha = rgba[3];
        assert_eq!(
            top_left_alpha,
            0,
            "Top-left corner of {} pill should remain transparent",
            ty.label()
        );
        let center_idx = (((h / 2) * w + (w / 2)) * 4) as usize;
        assert_eq!(
            rgba[center_idx + 3],
            255,
            "Center pixel of {} pill should be fully opaque",
            ty.label()
        );
    }
    assert_eq!(unique_payloads.len(), 18);
}

#[cfg(feature = "desktop")]
#[test]
fn texture_bank_loads_and_sizes_official_type_badges() {
    use crate::data::species::PokemonType;
    use crate::gui::pet_viewport::type_badge_size;
    use crate::gui::textures::TextureBank;

    let ctx = eframe::egui::Context::default();
    let mut bank = TextureBank::default();

    for ty in PokemonType::ALL {
        let tex = bank
            .get_type_badge(&ctx, ty)
            .unwrap_or_else(|| panic!("Missing GPU texture for {}", ty.label()));
        assert_eq!(tex.resolution(), [200, 40]);

        // Cached repeat lookup returns the exact same texture ID.
        let cached = bank.get_type_badge(&ctx, ty).unwrap();
        assert_eq!(cached.id(), tex.id());

        // Hover Card compact size (16px tall -> 80x16) and Hub/Ceremony detail size (20px -> 100x20).
        let compact = type_badge_size(Some(&tex), 16.0);
        assert_eq!((compact.x, compact.y), (80.0, 16.0));
        let detail = type_badge_size(Some(&tex), 20.0);
        assert_eq!((detail.x, detail.y), (100.0, 20.0));
    }
}

#[cfg(feature = "desktop")]
#[test]
fn pc_box_caught_via_uses_official_ball_icon_and_no_raw_snake_case() {
    use crate::gui::hub::caught_via_display;

    let (ball, sub, tip) = caught_via_display("great_ball", 111, "Rhyhorn");
    assert_eq!(ball, Some("great_ball"));
    assert_eq!(sub, "#0111 Rhyhorn");
    assert_eq!(tip.as_deref(), Some("Caught in Great Ball"));

    let (ball, sub, tip) = caught_via_display("ultra_ball", 150, "Mewtwo");
    assert_eq!(ball, Some("ultra_ball"));
    assert_eq!(sub, "#0150 Mewtwo");
    assert_eq!(tip.as_deref(), Some("Caught in Ultra Ball"));

    let (ball, sub, tip) = caught_via_display("poke_ball", 25, "Pikachu");
    assert_eq!(ball, Some("poke_ball"));
    assert_eq!(sub, "#0025 Pikachu");
    assert_eq!(tip.as_deref(), Some("Caught in Poke Ball"));

    let (ball, sub, tip) = caught_via_display("starter", 4, "Charmander");
    assert_eq!(ball, Some("poke_ball"));
    assert_eq!(sub, "#0004 Charmander  •  Starter");
    assert_eq!(tip.as_deref(), Some("Starter Partner (Poke Ball)"));

    let (ball, sub, tip) = caught_via_display("safari_ball", 115, "Kangaskhan");
    assert_eq!(ball, Some("safari_ball"));
    assert_eq!(sub, "#0115 Kangaskhan");
    assert_eq!(tip.as_deref(), Some("Caught in Safari Ball"));

    let (ball, sub, tip) = caught_via_display("master_ball", 150, "Mewtwo");
    assert_eq!(ball, Some("master_ball"));
    assert_eq!(sub, "#0150 Mewtwo");
    assert_eq!(tip.as_deref(), Some("Caught in Master Ball"));

    let (ball, sub, tip) = caught_via_display("mystery_gift", 151, "Mew");
    assert_eq!(ball, None);
    assert_eq!(sub, "#0151 Mew  •  Mystery Gift");
    assert_eq!(tip, None);
}

#[cfg(feature = "desktop")]
#[test]
fn sprite_visual_center_tracks_body_instead_of_asymmetric_tail() {
    use crate::gui::textures::rgba_visual_center_x;

    let bank = SpriteBank::load(&[1]).unwrap();
    // Charmeleon (#5) and Pikachu (#25) have long right-side tails: body center sits well left of 0.50.
    let charmeleon_cx = bank.get(5, false).visual_center_x();
    assert!(
        (0.30..0.44).contains(&charmeleon_cx),
        "Charmeleon visual body center should sit on its left-side torso, got {charmeleon_cx}"
    );
    let pikachu_cx = bank.get(25, false).visual_center_x();
    assert!(
        (0.30..0.44).contains(&pikachu_cx),
        "Pikachu visual body center should sit on its body rather than tail, got {pikachu_cx}"
    );
    // Symmetric sprites stay near 0.50.
    let mew_or_charizard_cx = bank.get(6, false).visual_center_x();
    assert!(
        (0.45..0.55).contains(&mew_or_charizard_cx),
        "Charizard should remain centered near 0.50, got {mew_or_charizard_cx}"
    );

    // Synthetic 20x10 RGBA frame: thick 6x10 body on x=0..6, thin 14x1 tail on x=6..20
    let mut rgba = vec![0u8; 20 * 10 * 4];
    for y in 0..10 {
        for x in 0..6 {
            let idx = (y * 20 + x) * 4;
            rgba[idx + 3] = 255;
        }
    }
    for x in 6..20 {
        let idx = (8 * 20 + x) * 4;
        rgba[idx + 3] = 255;
    }
    let gif_cx = rgba_visual_center_x(20, 10, &[(rgba, 90)]);
    assert!(
        gif_cx < 0.30,
        "Squared column density should keep body center on the thick left torso, got {gif_cx}"
    );
}

#[test]
fn starter_shiny_default_odds_and_existing_config_preservation() {
    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    paths.ensure_dirs().unwrap();

    // Fresh default config enables all 9 gens + 1/32 starter shiny rate
    let fresh = AppConfig::default();
    assert_eq!(fresh.gameplay.enabled_generations, vec![1, 2, 3, 4, 5, 6, 7, 8, 9]);
    assert_eq!(fresh.gameplay.starter_shiny_odds_denom, 32);

    // Existing v0.3.0 config with enabled_generations = [1] is preserved untouched on upgrade!
    std::fs::write(
        &paths.config_file,
        "trainer_name = \"Red\"\n\n[gameplay]\nenabled_generations = [1]\nshiny_odds_denom = 128\n",
    )
    .unwrap();
    let upgraded = AppConfig::load_or_create(&paths).unwrap();
    assert_eq!(upgraded.gameplay.enabled_generations, vec![1]);
    assert_eq!(upgraded.gameplay.starter_shiny_odds_denom, 32);

    // Starter shiny roll: denom=1 always rolls shiny; Paradox species rejected
    let dex = Pokedex::load(&[1, 9]).unwrap();
    let mut store = Store::open(&paths.db_file, "Red").unwrap();
    assert!(GameEngine::choose_starter(&mut store, &dex, 984, None, 32).is_err());
    let shiny_starter = GameEngine::choose_starter(&mut store, &dex, 906, None, 1).unwrap();
    assert!(shiny_starter.is_shiny);
}

#[test]
fn starter_leveling_evolution_everstone_and_item_evolutions() {
    let tmp = TempDir::new().unwrap();
    let dex = Pokedex::load(&[1]).unwrap();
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
    let dex = Pokedex::load(&[1]).unwrap();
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
    let dex = Pokedex::load(&[1]).unwrap();
    let mut cfg = AppConfig::default();
    cfg.hud.pet_size = "large".to_string();
    cfg.hud.sprite_style = crate::config::SpriteStyle::TwoD;
    cfg.gameplay.pacing = PacingPreset::Fast;
    cfg.connections.chatgpt_desktop = false;
    cfg.save(&paths).unwrap();

    // Seed a fake cached Gen 2 pack file and 3D/2D GIF cache files to verify preservation vs factory wipe
    std::fs::write(paths.packs_dir.join("gen2_pokedex.json"), "[]").unwrap();
    let dir_3d =
        crate::pet::animated_gif_cache_dir_for_style(&paths, crate::config::SpriteStyle::ThreeD);
    let dir_2d =
        crate::pet::animated_gif_cache_dir_for_style(&paths, crate::config::SpriteStyle::TwoD);
    std::fs::create_dir_all(&dir_3d).unwrap();
    std::fs::create_dir_all(&dir_2d).unwrap();
    std::fs::write(dir_3d.join("25_0.gif"), b"GIF89a").unwrap();
    std::fs::write(dir_2d.join("25_0.gif"), b"GIF89a").unwrap();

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
    assert_eq!(after_soft.profile.pokecoins, 2000);
    assert_eq!(after_soft.profile.streak_days, 0);
    assert_eq!(after_soft.item_qty("poke_ball"), 0);
    assert_eq!(after_soft.item_qty("great_ball"), 0);
    assert!(after_soft.recent_activity.is_empty());

    // Settings, Connections, cached Gen 2 pack & animated GIF caches MUST be preserved
    assert_eq!(cfg.hud.pet_size, "large");
    assert_eq!(cfg.hud.sprite_style, crate::config::SpriteStyle::TwoD);
    assert_eq!(cfg.gameplay.pacing, PacingPreset::Fast);
    assert!(!cfg.connections.chatgpt_desktop);
    assert!(paths.packs_dir.join("gen2_pokedex.json").exists());
    assert!(dir_3d.join("25_0.gif").exists());
    assert!(dir_2d.join("25_0.gif").exists());

    // 2. Choose a new starter right after reset (grants fresh 10 Poke Balls + 5 Great Balls),
    // then test Full Factory Reset (`full_factory = true`)
    GameEngine::choose_starter(&mut store, &dex, 25, None, 99999).unwrap();
    let after_pick = store.load_snapshot().unwrap();
    assert_eq!(after_pick.item_qty("poke_ball"), 10);
    assert_eq!(after_pick.item_qty("great_ball"), 5);
    GameEngine::reset_save(&mut store, &paths, &mut cfg, true).unwrap();

    let after_hard = store.load_snapshot().unwrap();
    assert!(after_hard.active_partner.is_none());
    assert_eq!(cfg.hud.pet_size, "medium");
    assert_eq!(cfg.hud.sprite_style, crate::config::SpriteStyle::ThreeD);
    assert_eq!(cfg.gameplay.pacing, PacingPreset::Normal);
    assert!(cfg.connections.chatgpt_desktop);
    assert!(!paths.packs_dir.join("gen2_pokedex.json").exists());
    assert!(!dir_3d.join("25_0.gif").exists());
    assert!(!dir_2d.join("25_0.gif").exists());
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

#[cfg(feature = "desktop")]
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
            Ok(PtyEvent::Error(err)) => panic!("unexpected PTY error: {err}"),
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

    // Perceptual volume curve is monotonic, silent at 0.0, and gentle at default 0.30
    assert_eq!(crate::audio::chiptune_peak_amplitude(0.0), 0.0);
    let amp_low = crate::audio::chiptune_peak_amplitude(0.25);
    let amp_mid = crate::audio::chiptune_peak_amplitude(0.5);
    let amp_max = crate::audio::chiptune_peak_amplitude(1.0);
    assert!(amp_low > 0.0 && amp_low < amp_mid && amp_mid < amp_max);
    assert!(amp_mid < 2000.0, "50% square-wave peak should be gentle: {amp_mid}");
    assert!(amp_max <= 5500.0);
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

    for (raw, expected) in [
        ("fire-stone", "fire_stone"),
        ("water-stone", "water_stone"),
        ("thunder-stone", "thunder_stone"),
        ("leaf-stone", "leaf_stone"),
        ("moon-stone", "moon_stone"),
        ("sun-stone", "sun_stone"),
        ("shiny-stone", "prism_stone"),
        ("dusk-stone", "prism_stone"),
        ("dawn-stone", "prism_stone"),
        ("ice-stone", "prism_stone"),
        ("kings-rock", "kings_rock"),
        ("metal-coat", "metal_coat"),
        ("dragon-scale", "dragon_scale"),
        ("up-grade", "upgrade"),
        ("upgrade", "upgrade"),
        ("deep-sea-tooth", "deep_sea_tooth"),
        ("deep-sea-scale", "deep_sea_scale"),
        ("protector", "protector"),
        ("electirizer", "electirizer"),
        ("magmarizer", "magmarizer"),
        ("dubious-disc", "dubious_disc"),
        ("reaper-cloth", "reaper_cloth"),
        ("prism-scale", "prism_scale"),
        ("sachet", "sachet"),
        ("whipped-dream", "whipped_dream"),
    ] {
        let key = normalize_evolution_item(raw);
        assert_eq!(key, expected, "unexpected normalization for '{raw}'");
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
    let dex = Pokedex::load(&[1]).unwrap();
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
    let dex = Pokedex::load(&[1]).unwrap();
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

#[cfg(feature = "desktop")]
#[test]
fn egui_default_fonts_support_all_gui_unicode_symbols() {
    let ctx = eframe::egui::Context::default();
    // Scan every GUI source file & pet speech catalog to ensure zero missing-glyph `□` boxes!
    let gui_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/gui");
    let mut scan_files: Vec<std::path::PathBuf> = std::fs::read_dir(&gui_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("rs"))
        .collect();
    scan_files.push(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/pet/speech.rs"));
    let mut used_non_ascii = std::collections::BTreeSet::new();
    for p in scan_files {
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
    assert!(!used_non_ascii.is_empty());

    let mut out = ctx.run_ui(eframe::egui::RawInput::default(), |ui| {
        ui.ctx().fonts_mut(|fonts| {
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
    out.textures_delta.clear();
}

#[cfg(feature = "desktop")]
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
fn offline_generation_toggles_keep_at_least_one_enabled_and_support_gen1_toggle() {
    let mut dex = Pokedex::load(&[1, 9]).unwrap();
    assert_eq!(dex.count(), 151 + 120);
    // Gen 1 can now be disabled when another generation is active
    assert!(dex.disable_generation(1));
    assert_eq!(dex.count(), 120);
    // Last remaining generation cannot be disabled
    assert!(!dex.disable_generation(9));
    assert_eq!(dex.count(), 120);
}

#[test]
fn classic_pokemart_prices_formatting_and_one_time_coin_migration() {
    use crate::game::shop::{
        ItemCategory, QUICK_BUY_KEYS, SHOP_CATALOG, TRADE_ITEM_DROP_KEYS, filtered_shop_items,
        format_coins, format_price,
    };

    assert_eq!(SHOP_CATALOG.len(), 49);
    assert_eq!(filtered_shop_items(None).len(), 49);
    assert_eq!(filtered_shop_items(Some(ItemCategory::PokeBall)).len(), 26);
    assert_eq!(filtered_shop_items(Some(ItemCategory::EvolutionStone)).len(), 7);
    assert_eq!(filtered_shop_items(Some(ItemCategory::TradeItem)).len(), 15);
    assert_eq!(filtered_shop_items(Some(ItemCategory::HeldItem)).len(), 1);

    assert_eq!(find_shop_item("poke_ball").unwrap().price, 200);
    assert_eq!(find_shop_item("great_ball").unwrap().price, 600);
    assert_eq!(find_shop_item("ultra_ball").unwrap().price, 1200);
    assert_eq!(find_shop_item("master_ball").unwrap().price, 100000);
    assert_eq!(find_shop_item("premier_ball").unwrap().price, 200);
    assert_eq!(find_shop_item("heal_ball").unwrap().price, 300);
    assert_eq!(find_shop_item("quick_ball").unwrap().price, 1000);
    assert_eq!(find_shop_item("moon_ball").unwrap().price, 1200);
    assert_eq!(find_shop_item("beast_ball").unwrap().price, 1500);
    assert_eq!(find_shop_item("cherish_ball").unwrap().price, 2000);
    for stone in [
        "fire_stone",
        "water_stone",
        "thunder_stone",
        "leaf_stone",
        "moon_stone",
        "sun_stone",
    ] {
        let item = find_shop_item(stone).unwrap();
        assert_eq!(item.price, 2100);
        assert_eq!(item.category, ItemCategory::EvolutionStone);
    }
    assert_eq!(find_shop_item("prism_stone").unwrap().price, 2400);
    assert_eq!(
        find_shop_item("prism_stone").unwrap().category,
        ItemCategory::EvolutionStone
    );
    let lc = find_shop_item("link_cable").unwrap();
    assert_eq!(lc.price, 2500);
    assert_eq!(lc.category, ItemCategory::TradeItem);
    for &trade_key in TRADE_ITEM_DROP_KEYS {
        let item = find_shop_item(trade_key).unwrap();
        assert_eq!(item.price, 2500, "{trade_key} should cost 2,500P");
        assert_eq!(item.category, ItemCategory::TradeItem);
    }
    assert_eq!(find_shop_item("everstone").unwrap().price, 500);

    // Quick-Buy keys resolve directly from SHOP_CATALOG
    for &key in QUICK_BUY_KEYS {
        assert!(find_shop_item(key).is_some());
    }

    // Coin formatting with thousands separators
    assert_eq!(format_coins(0), "0");
    assert_eq!(format_coins(500), "500");
    assert_eq!(format_price(1200), "1,200P");
    assert_eq!(format_price(2500), "2,500P");
    assert_eq!(format_price(1234567), "1,234,567P");
    assert_eq!(format_price(-2500), "-2,500P");

    // 2x boosted earn rates targeting ~10,000P/day of active coding
    assert_eq!(TaskSignalKind::ToolBurst.base_coins(), 30);
    assert_eq!(TaskSignalKind::AiTurn.base_coins(), 80);
    assert_eq!(TaskSignalKind::GitDiff.base_coins(), 80);
    assert_eq!(TaskSignalKind::GitCommit.base_coins(), 300);

    // Brand-new save starts at 2,000P and does not re-multiply on reopen
    let tmp = TempDir::new().unwrap();
    let fresh_path = tmp.path().join("fresh.db");
    {
        let s = Store::open(&fresh_path, "Red").unwrap();
        assert_eq!(s.load_snapshot().unwrap().profile.pokecoins, 2000);
    }
    {
        let s = Store::open(&fresh_path, "Red").unwrap();
        assert_eq!(s.load_snapshot().unwrap().profile.pokecoins, 2000);
    }

    // Existing v1 save with 256P migrates once to 1,280P and stays at 1,280P thereafter
    let legacy_path = tmp.path().join("legacy.db");
    {
        let mut s = Store::open(&legacy_path, "Loc").unwrap();
        s.transact(|tx| {
            tx.execute("DELETE FROM meta WHERE key = 'economy_v2_scaled'", [])?;
            crate::db::set_meta(tx, "pokecoins", "256")?;
            Ok(())
        })
        .unwrap();
    }
    {
        let s = Store::open(&legacy_path, "Loc").unwrap();
        assert_eq!(s.load_snapshot().unwrap().profile.pokecoins, 1280);
    }
    {
        let s = Store::open(&legacy_path, "Loc").unwrap();
        assert_eq!(s.load_snapshot().unwrap().profile.pokecoins, 1280);
    }
}

#[test]
fn wild_encounter_rarity_tiers_timeout_flee_and_no_flee_on_miss() {
    use crate::db::models::WildEncounter;
    use crate::game::encounter::{
        RarityTier, WILD_TIMEOUT_NORMAL_SECS, WILD_TIMEOUT_SPECIAL_SECS, evaluate_catch_attempt,
        format_countdown, roll_wild_encounter, species_rarity, stage_spawn_weight,
        wild_remaining_secs_at, wild_timeout_secs,
    };
    use chrono::{Duration as ChronoDuration, Utc};
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    let tmp = TempDir::new().unwrap();
    let dex = Pokedex::load(&[1]).unwrap();

    // Rarity classification & stage weights
    assert_eq!(species_rarity(dex.get(16).unwrap()), RarityTier::Common); // Pidgey (255)
    assert_eq!(species_rarity(dex.get(25).unwrap()), RarityTier::Uncommon); // Pikachu (190)
    assert_eq!(species_rarity(dex.get(26).unwrap()), RarityTier::Rare); // Raichu (75)
    assert_eq!(species_rarity(dex.get(147).unwrap()), RarityTier::VeryRare); // Dratini (45)
    assert_eq!(species_rarity(dex.get(150).unwrap()), RarityTier::Legendary); // Mewtwo
    assert_eq!(stage_spawn_weight(dex.get(4).unwrap()), 1.0); // Charmander
    assert_eq!(stage_spawn_weight(dex.get(5).unwrap()), 0.45); // Charmeleon
    assert_eq!(stage_spawn_weight(dex.get(6).unwrap()), 0.20); // Charizard

    // Early level (<14): never spawns Legendaries or evolved forms
    let mut rng = StdRng::seed_from_u64(42);
    for _ in 0..300 {
        let w = roll_wild_encounter(&dex, 8, 2, 128, "test", &mut rng).unwrap();
        let sp = dex.get(w.species_id).unwrap();
        assert!(!sp.is_legendary);
        assert!(sp.first_stage);
    }

    // High level (>=25): explicit rarity tier distribution matches Common > Uncommon > Rare > VeryRare, ~3% Legendary
    let mut counts = [0usize; 5];
    let n = 4000;
    for _ in 0..n {
        let w = roll_wild_encounter(&dex, 30, 20, 128, "test", &mut rng).unwrap();
        let sp = dex.get(w.species_id).unwrap();
        match species_rarity(sp) {
            RarityTier::Common => counts[0] += 1,
            RarityTier::Uncommon => counts[1] += 1,
            RarityTier::Rare => counts[2] += 1,
            RarityTier::VeryRare => counts[3] += 1,
            RarityTier::Legendary => counts[4] += 1,
        }
    }
    assert!(counts[0] > counts[1] && counts[1] > counts[2] && counts[2] > counts[3]);
    assert!(counts[4] >= 70 && counts[4] <= 190, "expected ~3% Legendary, got {}", counts[4]);

    // Mainline catching: missed throws NEVER flee
    let mewtwo_wild = WildEncounter {
        encounter_id: 1,
        species_id: 150,
        level: 40,
        is_shiny: false,
        spawned_at: Utc::now().to_rfc3339(),
        source_reason: "test".into(),
    };
    for _ in 0..200 {
        let out = evaluate_catch_attempt(&mewtwo_wild, 3, "poke_ball", &mut rng);
        assert!(!out.fled, "wild Pokemon must never flee on a missed ball throw");
    }

    // Timeout durations: 8 min normal, 16 min Shiny or Legendary
    let now = Utc::now();
    let normal_w = WildEncounter {
        encounter_id: 2,
        species_id: 16,
        level: 5,
        is_shiny: false,
        spawned_at: (now - ChronoDuration::seconds(500)).to_rfc3339(),
        source_reason: "test".into(),
    };
    let shiny_w = WildEncounter {
        encounter_id: 3,
        species_id: 16,
        level: 5,
        is_shiny: true,
        spawned_at: (now - ChronoDuration::seconds(600)).to_rfc3339(),
        source_reason: "test".into(),
    };
    assert_eq!(wild_timeout_secs(&normal_w, &dex), WILD_TIMEOUT_NORMAL_SECS);
    assert_eq!(wild_timeout_secs(&shiny_w, &dex), WILD_TIMEOUT_SPECIAL_SECS);
    assert_eq!(wild_timeout_secs(&mewtwo_wild, &dex), WILD_TIMEOUT_SPECIAL_SECS);
    assert!(wild_remaining_secs_at(&normal_w, &dex, now).unwrap() < 0);
    assert!(wild_remaining_secs_at(&shiny_w, &dex, now).unwrap() > 300);
    assert_eq!(format_countdown(402), "6m 42s");
    assert_eq!(format_countdown(42), "42s");
    assert_eq!(format_countdown(-5), "0s");

    // DB expiration & strict throw_ball deadline (does not consume a ball when expired!)
    let mut store = Store::open(&tmp.path().join("wild.db"), "Brock").unwrap();
    GameEngine::choose_starter(&mut store, &dex, 1, None, 99999).unwrap();
    let old_ts = (Utc::now() - ChronoDuration::seconds(WILD_TIMEOUT_NORMAL_SECS + 10)).to_rfc3339();
    store
        .transact(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO wild_encounter (id, species_id, level, is_shiny, spawned_at, source_reason)
                 VALUES (1, 16, 5, 0, ?1, 'test')",
                rusqlite::params![old_ts],
            )?;
            Ok(())
        })
        .unwrap();

    let balls_before = store.load_snapshot().unwrap().item_qty("poke_ball");
    let throw_res = GameEngine::throw_ball(&mut store, &dex, "poke_ball");
    assert!(throw_res.is_err(), "throw_ball must reject an already-expired encounter");
    let after = store.load_snapshot().unwrap();
    assert_eq!(after.item_qty("poke_ball"), balls_before, "no ball consumed on expired encounter");
    assert!(after.wild_encounter.is_none());

    // Direct expire_wild_encounter_if_needed sweeps expired encounter and returns its name
    store
        .transact(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO wild_encounter (id, species_id, level, is_shiny, spawned_at, source_reason)
                 VALUES (1, 25, 10, 0, ?1, 'test')",
                rusqlite::params![old_ts],
            )?;
            Ok(())
        })
        .unwrap();
    let fled = GameEngine::expire_wild_encounter_if_needed(&mut store, &dex).unwrap();
    assert_eq!(fled, Some((25, "Pikachu".to_string(), false)));
    assert!(store.load_snapshot().unwrap().wild_encounter.is_none());
}

#[test]
fn pet_speech_hybrid_dialog_and_type_flair() {
    use crate::data::species::PokemonType;
    use crate::pet::speech::{SpeechEvent, moves_for_type, pick_move, pick_speech};
    use std::collections::HashSet;

    // Every type has 10-12 unique, strictly ASCII ALL CAPS iconic attack moves
    for ty in PokemonType::ALL {
        let pool = moves_for_type(ty);
        assert!(
            (10..=12).contains(&pool.len()),
            "expected 10..=12 moves for {ty:?}, got {}",
            pool.len()
        );
        let mut uniq = HashSet::new();
        for &mv in pool {
            assert!(!mv.is_empty(), "empty move name in {ty:?}");
            assert!(
                mv.chars()
                    .all(|c| c.is_ascii_uppercase() || c == ' ' || c == '-'),
                "move '{mv}' in {ty:?} must be classic Game Boy ASCII ALL CAPS"
            );
            assert!(uniq.insert(mv), "duplicate move '{mv}' in {ty:?}");
        }
    }

    // 100% move-based classic Working / TaskDone / GitCommit bubbles
    let fire_pool = moves_for_type(PokemonType::Fire);
    for seed in 0..32 {
        let line = pick_speech(SpeechEvent::Working, &[PokemonType::Fire], seed);
        assert!(
            fire_pool.iter().any(|mv| line.contains(mv)),
            "expected Fire move in Working line for seed {seed}: {line}"
        );
    }

    // TaskDone & GitCommit include a type move + formatted XP + comma-formatted coins
    let elec_pool = moves_for_type(PokemonType::Electric);
    let done = pick_speech(
        SpeechEvent::TaskDone { exp: 28, coins: 40 },
        &[PokemonType::Electric],
        0,
    );
    assert!(elec_pool.iter().any(|mv| done.contains(mv)), "missing Electric move: {done}");
    assert!(done.contains("+28 XP") && done.contains("+40P"));

    // Empty partner types fall back cleanly to Normal-type moves
    let normal_pool = moves_for_type(PokemonType::Normal);
    let commit = pick_speech(SpeechEvent::GitCommit { exp: 90, coins: 1200 }, &[], 1);
    assert!(
        normal_pool.iter().any(|mv| commit.contains(mv)),
        "expected Normal fallback move in GitCommit: {commit}"
    );
    assert!(commit.contains("+90 XP") && commit.contains("+1,200P"));

    // Dual-type partners randomize 50/50 across both type pools (e.g. Garchomp: Dragon + Ground)
    let dragon_pool = moves_for_type(PokemonType::Dragon);
    let ground_pool = moves_for_type(PokemonType::Ground);
    let mut dragon_hits = 0usize;
    let mut ground_hits = 0usize;
    for seed in 0..200 {
        let mv = pick_move(&[PokemonType::Dragon, PokemonType::Ground], seed);
        if dragon_pool.contains(&mv) {
            dragon_hits += 1;
        } else if ground_pool.contains(&mv) {
            ground_hits += 1;
        } else {
            panic!("unexpected move {mv} for Dragon/Ground");
        }
    }
    assert!(
        dragon_hits > 60 && ground_hits > 60,
        "expected balanced 50/50 dual-type split, got dragon={dragon_hits}, ground={ground_hits}"
    );

    // Non-task game & pet events remain unchanged
    assert!(pick_speech(SpeechEvent::WildFled { name: "Eevee" }, &[], 0).contains("Eevee"));
    assert!(
        pick_speech(SpeechEvent::EvolveReady { level: 16 }, &[], 0).contains("Ready to Evolve")
    );
    assert!(pick_speech(SpeechEvent::Petted { friendship: 42 }, &[], 0).contains("42/255"));
    assert!(pick_speech(SpeechEvent::Napping, &[], 0).contains("Zzz"));

    // All 18 PokemonType variants produce valid Working, TaskDone, and GitCommit lines
    for ty in PokemonType::ALL {
        let pool = moves_for_type(ty);
        let w = pick_speech(SpeechEvent::Working, &[ty], 0);
        let d = pick_speech(SpeechEvent::TaskDone { exp: 20, coins: 40 }, &[ty], 0);
        let c = pick_speech(SpeechEvent::GitCommit { exp: 50, coins: 100 }, &[ty], 0);
        assert!(pool.iter().any(|mv| w.contains(mv)), "Working missing {ty:?} move: {w}");
        assert!(pool.iter().any(|mv| d.contains(mv)), "TaskDone missing {ty:?} move: {d}");
        assert!(pool.iter().any(|mv| c.contains(mv)), "GitCommit missing {ty:?} move: {c}");
    }
}

#[cfg(feature = "desktop")]
#[test]
fn pet_speech_bubble_positioning() {
    use crate::gui::pet_viewport::{pet_visual_anchor_rect, position_speech_bubble};
    use eframe::egui::{Pos2, Rect, Vec2};

    // Visual anchor trims transparent upper padding above the sprite (unless Evolve pill is visible)
    let pet_mid = Rect::from_min_size(Pos2::new(600.0, 400.0), Vec2::new(158.0, 174.0));
    let tight = pet_visual_anchor_rect(pet_mid, 78.0, false, false);
    assert!(tight.top() > pet_mid.top() + 50.0);
    assert!((tight.top() - (pet_mid.bottom() - 26.0 - 78.0 - 4.0)).abs() < 0.1);
    assert!((tight.bottom() - (pet_mid.bottom() - 16.0)).abs() < 0.1);

    let with_pills = pet_visual_anchor_rect(pet_mid, 78.0, true, true);
    assert!((with_pills.top() - (pet_mid.top() + 4.0)).abs() < 0.1);
    assert!((with_pills.bottom() - pet_mid.bottom()).abs() < 0.1);

    // Speech bubble positioning: sits above pet normally, flips below when pet is at top edge
    let screen = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1440.0, 900.0));
    let bubble_sz = Vec2::new(220.0, 56.0);
    let (pos_above, tail_bottom) = position_speech_bubble(tight, bubble_sz, screen);
    assert!(tail_bottom);
    assert!(pos_above.y < tight.top());

    let pet_top = Rect::from_min_size(Pos2::new(600.0, 12.0), Vec2::new(158.0, 174.0));
    let (pos_below, tail_bottom_top) = position_speech_bubble(pet_top, bubble_sz, screen);
    assert!(!tail_bottom_top);
    assert!(pos_below.y >= pet_top.bottom());
}

#[cfg(feature = "desktop")]
#[test]
fn transparent_overlay_titles_include_all_popups_and_exclude_trainer_hub() {
    use crate::gui::macos_overlay::is_transparent_overlay_title;

    for title in [
        "Poke Companion",
        "Partner Stats",
        "Pet Speech",
        "Poke Menu",
        "Evolution Ceremony",
    ] {
        assert!(
            is_transparent_overlay_title(title),
            "expected overlay '{title}' to receive transparent compositing"
        );
    }

    assert!(!is_transparent_overlay_title("Poke Companion — Trainer Hub"));
    assert!(!is_transparent_overlay_title("Unrelated Window"));
}

#[test]
fn codex_toml_hooks_preserve_root_scope_comments_tables_and_repair_misplaced() {
    use crate::signals::hooks::{
        CodexHookState, codex_hook_state_in, expected_codex_notify_cmd,
    };

    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let codex_path = home.join(".codex").join("config.toml");
    std::fs::create_dir_all(codex_path.parent().unwrap()).unwrap();
    let expected_cmd: Vec<&str> = expected_codex_notify_cmd().to_vec();

    // 1. Empty TOML install/uninstall
    std::fs::write(&codex_path, "").unwrap();
    assert!(!is_hook_installed_in(home, "codex"));
    install_hooks_in(home, Some("codex")).unwrap();
    assert!(is_hook_installed_in(home, "codex"));
    assert_eq!(codex_hook_state_in(home), CodexHookState::Installed);
    let parsed: toml::Value =
        toml::from_str(&std::fs::read_to_string(&codex_path).unwrap()).unwrap();
    assert_eq!(
        parsed["notify"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect::<Vec<_>>(),
        expected_cmd
    );
    uninstall_hooks_in(home, Some("codex")).unwrap();
    assert!(!is_hook_installed_in(home, "codex"));

    // 1b. Legacy 6-arg Codex notify reports LegacyInstalled (`is_hook_installed_in == false`),
    // upgrades cleanly to `expected_codex_notify_cmd()`, and uninstalls cleanly
    std::fs::write(
        &codex_path,
        "notify = [\"poke\", \"hook-emit\", \"--provider\", \"codex\", \"--event\", \"turn\"] # poke-cli-wrapper hook\n",
    )
    .unwrap();
    assert_eq!(codex_hook_state_in(home), CodexHookState::LegacyInstalled);
    assert!(!is_hook_installed_in(home, "codex"));
    install_hooks_in(home, Some("codex")).unwrap();
    assert_eq!(codex_hook_state_in(home), CodexHookState::Installed);
    assert!(is_hook_installed_in(home, "codex"));
    let upgraded: toml::Value =
        toml::from_str(&std::fs::read_to_string(&codex_path).unwrap()).unwrap();
    assert_eq!(
        upgraded["notify"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect::<Vec<_>>(),
        expected_cmd
    );
    uninstall_hooks_in(home, Some("codex")).unwrap();
    assert!(!is_hook_installed_in(home, "codex"));

    // On Unix, legacy bare 7-arg notify is also recognized as LegacyInstalled and upgraded to the
    // PATH-safe `/bin/sh -c` wrapper.
    #[cfg(unix)]
    {
        std::fs::write(
            &codex_path,
            "notify = [\"poke\", \"hook-emit\", \"--provider\", \"codex\", \"--event\", \"turn\", \"--auto-launch\"] # poke-cli-wrapper hook\n",
        )
        .unwrap();
        assert_eq!(codex_hook_state_in(home), CodexHookState::LegacyInstalled);
        assert!(!is_hook_installed_in(home, "codex"));
        install_hooks_in(home, Some("codex")).unwrap();
        assert_eq!(codex_hook_state_in(home), CodexHookState::Installed);
        assert!(is_hook_installed_in(home, "codex"));
        let upgraded_unix: toml::Value =
            toml::from_str(&std::fs::read_to_string(&codex_path).unwrap()).unwrap();
        assert_eq!(
            upgraded_unix["notify"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect::<Vec<_>>(),
            expected_cmd
        );
        uninstall_hooks_in(home, Some("codex")).unwrap();
        assert!(!is_hook_installed_in(home, "codex"));
    }

    // 2. Root settings + multiple tables + comments containing marker; 2 install/uninstall cycles
    let complex_toml = concat!(
        "# Leading comment mentioning # poke-cli-wrapper hook and poke hook-emit\n",
        "model = \"o3\"\n",
        "\n",
        "[features]\n",
        "# Keep this feature comment\n",
        "example = true\n",
        "\n",
        "[profiles.fast]\n",
        "model = \"o4-mini\"\n",
        "notify = [\"subtable-unrelated\"]\n",
    );
    std::fs::write(&codex_path, complex_toml).unwrap();
    // Comment containing marker must NOT trick structural status check
    assert!(!is_hook_installed_in(home, "codex"));
    assert_eq!(codex_hook_state_in(home), CodexHookState::NotInstalled);

    for _ in 0..2 {
        install_hooks_in(home, Some("codex")).unwrap();
        assert!(is_hook_installed_in(home, "codex"));
        let raw = std::fs::read_to_string(&codex_path).unwrap();
        let val: toml::Value = toml::from_str(&raw).unwrap();
        // Root notify owns the hook; [features] does NOT contain notify
        assert!(val.get("notify").is_some(), "notify must be at TOML root:\n{raw}");
        assert!(val["features"].get("notify").is_none());
        assert_eq!(val["features"]["example"].as_bool(), Some(true));
        // Unrelated subtable notify & comments preserved
        assert_eq!(
            val["profiles"]["fast"]["notify"][0].as_str(),
            Some("subtable-unrelated")
        );
        assert!(raw.contains("# Leading comment mentioning # poke-cli-wrapper hook"));
        assert!(raw.contains("# Keep this feature comment"));

        uninstall_hooks_in(home, Some("codex")).unwrap();
        assert!(!is_hook_installed_in(home, "codex"));
        let after = std::fs::read_to_string(&codex_path).unwrap();
        let after_val: toml::Value = toml::from_str(&after).unwrap();
        assert!(after_val.get("notify").is_none());
        assert_eq!(after_val["model"].as_str(), Some("o3"));
        assert_eq!(after_val["features"]["example"].as_bool(), Some(true));
        assert_eq!(
            after_val["profiles"]["fast"]["notify"][0].as_str(),
            Some("subtable-unrelated")
        );
        assert!(after.contains("# Keep this feature comment"));
    }

    // 3. Misplaced exact owned command inside [features] is detected and repaired to root
    let misplaced = concat!(
        "[features]\n",
        "example = true\n",
        "notify = [\"poke\", \"hook-emit\", \"--provider\", \"codex\", \"--event\", \"turn\"] # poke-cli-wrapper hook\n",
    );
    std::fs::write(&codex_path, misplaced).unwrap();
    assert!(!is_hook_installed_in(home, "codex"));
    assert_eq!(codex_hook_state_in(home), CodexHookState::Misplaced);

    install_hooks_in(home, Some("codex")).unwrap();
    assert!(is_hook_installed_in(home, "codex"));
    let repaired_raw = std::fs::read_to_string(&codex_path).unwrap();
    let repaired: toml::Value = toml::from_str(&repaired_raw).unwrap();
    assert!(repaired.get("notify").is_some());
    assert!(repaired["features"].get("notify").is_none());
    assert_eq!(repaired["features"]["example"].as_bool(), Some(true));

    // 4. Unrelated root notify is never overwritten or removed
    let custom = "notify = [\"my-custom-notifier\", \"--flag\"]\n\n[features]\nexample = true\n";
    std::fs::write(&codex_path, custom).unwrap();
    assert_eq!(codex_hook_state_in(home), CodexHookState::CustomNotify);
    install_hooks_in(home, Some("codex")).unwrap();
    assert_eq!(std::fs::read_to_string(&codex_path).unwrap(), custom);
    uninstall_hooks_in(home, Some("codex")).unwrap();
    assert_eq!(std::fs::read_to_string(&codex_path).unwrap(), custom);

    // 5. Malformed TOML fails with file path and leaves file byte-identical
    let bad_toml = "[features\nexample = true\n";
    std::fs::write(&codex_path, bad_toml).unwrap();
    let err = install_hooks_in(home, Some("codex")).unwrap_err();
    assert!(err.to_string().contains("config.toml"));
    assert_eq!(std::fs::read_to_string(&codex_path).unwrap(), bad_toml);
}

#[test]
fn json_hooks_reject_malformed_shapes_preserve_siblings_and_protect_concurrent_writes() {
    use crate::signals::hooks::write_config_atomically_with_hook;

    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let claude_path = home.join(".claude").join("settings.json");
    std::fs::create_dir_all(claude_path.parent().unwrap()).unwrap();

    // 1. Malformed JSON (trailing comma) fails with path and leaves original byte-identical
    let bad_json = "{ \"example\": true, }\n";
    std::fs::write(&claude_path, bad_json).unwrap();
    let err = install_hooks_in(home, Some("claude")).unwrap_err();
    assert!(err.to_string().contains("settings.json"));
    assert_eq!(std::fs::read_to_string(&claude_path).unwrap(), bad_json);
    assert!(!home.join(".claude/settings.json.poke.bak").exists());

    let uerr = uninstall_hooks_in(home, Some("claude")).unwrap_err();
    assert!(uerr.to_string().contains("settings.json"));
    assert_eq!(std::fs::read_to_string(&claude_path).unwrap(), bad_json);

    // 2. Wrong shapes (non-object root, non-object hooks, non-array event) leave originals intact
    for bad_shape in [
        "[\"not-an-object\"]",
        "{\"hooks\": [\"not-an-object\"]}",
        "{\"hooks\": {\"Stop\": {\"not\": \"an-array\"}}}",
    ] {
        std::fs::write(&claude_path, bad_shape).unwrap();
        let ie = install_hooks_in(home, Some("claude")).unwrap_err();
        assert!(ie.to_string().contains("settings.json"));
        assert_eq!(std::fs::read_to_string(&claude_path).unwrap(), bad_shape);
        let ue = uninstall_hooks_in(home, Some("claude")).unwrap_err();
        assert!(ue.to_string().contains("settings.json"));
        assert_eq!(std::fs::read_to_string(&claude_path).unwrap(), bad_shape);
    }

    // 3. Mixed third-party hooks inside a shared matcher group survive uninstall
    let shared_group = serde_json::json!({
        "theme": "dark",
        "hooks": {
            "PostToolUse": [
                {
                    "matcher": "Bash",
                    "hooks": [
                        { "type": "command", "command": "third-party-auditor" },
                        { "type": "command", "command": "poke hook-emit --provider claude --event tool" }
                    ]
                },
                {
                    "hooks": [
                        { "type": "command", "command": "my-poke-helper --unrelated" }
                    ]
                }
            ]
        }
    });
    std::fs::write(
        &claude_path,
        serde_json::to_string_pretty(&shared_group).unwrap(),
    )
    .unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&claude_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    install_hooks_in(home, Some("claude")).unwrap();
    assert!(is_hook_installed_in(home, "claude"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&claude_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "file permissions must be preserved on install");
    }

    uninstall_hooks_in(home, Some("claude")).unwrap();
    assert!(!is_hook_installed_in(home, "claude"));

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&claude_path).unwrap()).unwrap();
    let post_tool = after["hooks"]["PostToolUse"].as_array().unwrap();
    assert_eq!(post_tool.len(), 2, "both non-empty matcher groups must survive");
    assert_eq!(post_tool[0]["matcher"].as_str(), Some("Bash"));
    let remaining_cmds: Vec<&str> = post_tool[0]["hooks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["command"].as_str().unwrap())
        .collect();
    assert_eq!(remaining_cmds, vec!["third-party-auditor"]);
    assert_eq!(
        post_tool[1]["hooks"][0]["command"].as_str(),
        Some("my-poke-helper --unrelated")
    );

    // 4. Concurrent modification aborts write without clobbering external edit or leaking tmp files
    let race_file = tmp.path().join("race.json");
    std::fs::write(&race_file, b"{\"v\":1}").unwrap();
    let orig_meta = std::fs::metadata(&race_file).unwrap();
    let existing = crate::signals::hooks::ExistingFile {
        bytes: b"{\"v\":1}".to_vec(),
        perms: orig_meta.permissions(),
    };
    let race_err = write_config_atomically_with_hook(
        &race_file,
        Some(&existing),
        b"{\"v\":2}",
        None,
        || {
            std::fs::write(&race_file, b"{\"v\":99}")?;
            Ok(())
        },
    )
    .unwrap_err();
    assert!(race_err.to_string().contains("Concurrent modification"));
    assert_eq!(std::fs::read(&race_file).unwrap(), b"{\"v\":99}");
    let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".poke.tmp."))
        .collect();
    assert!(leftovers.is_empty(), "temporary file must be cleaned up on failure");
}

#[test]
fn replaying_level_and_item_evolutions_leaves_save_state_and_revision_unchanged() {
    use crate::game::is_stale_action_error;

    let tmp = TempDir::new().unwrap();
    let dex = Pokedex::load(&[1]).unwrap();
    let mut store = Store::open(&tmp.path().join("evo_replay.db"), "Ash").unwrap();
    let mut cfg = AppConfig::default();
    cfg.gameplay.pacing = PacingPreset::Fast;

    let starter = GameEngine::choose_starter(&mut store, &dex, 92, None, 99999).unwrap();

    // Under-level evolution attempt must fail cleanly without mutating DB or revision
    let rev_under = store.revision().unwrap();
    let under_evo = PendingEvolution {
        pokemon_id: starter.id,
        from_species_id: 92,
        to_species_id: 93,
        consumed_item: None,
    };
    let under_err = GameEngine::complete_evolution(&mut store, &dex, &under_evo).unwrap_err();
    assert!(is_stale_action_error(&under_err));
    assert_eq!(store.revision().unwrap(), rev_under);

    // Illegal target species must fail cleanly
    let illegal_evo = PendingEvolution {
        pokemon_id: starter.id,
        from_species_id: 92,
        to_species_id: 6,
        consumed_item: None,
    };
    let illegal_err = GameEngine::complete_evolution(&mut store, &dex, &illegal_evo).unwrap_err();
    assert!(is_stale_action_error(&illegal_err));
    assert_eq!(store.revision().unwrap(), rev_under);

    // Level Gastly up to Lv 25 pending evolution (Haunter #93)
    let mut pending = None;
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
        assert_eq!(res.partner_species_id, Some(92));
        if let Some(p) = res.pending_evolution {
            pending = Some(p);
            break;
        }
    }
    let level_pending = pending.expect("Gastly should hit Lv 25 pending evolution");

    // Equipping Everstone blocks level evolution without touching balance or revision
    GameEngine::cancel_evolution_hold_everstone(&mut store, starter.id).unwrap();
    let rev_ev = store.revision().unwrap();
    let coins_ev = store.load_snapshot().unwrap().profile.pokecoins;
    let ev_err = GameEngine::complete_evolution(&mut store, &dex, &level_pending).unwrap_err();
    assert!(is_stale_action_error(&ev_err));
    assert_eq!(store.revision().unwrap(), rev_ev);
    assert_eq!(store.load_snapshot().unwrap().profile.pokecoins, coins_ev);

    // Remove Everstone and complete level evolution once
    store
        .transact(|tx| {
            tx.execute(
                "UPDATE pokemon SET everstone = 0 WHERE id = ?1",
                rusqlite::params![starter.id],
            )?;
            Ok(())
        })
        .unwrap();
    let coins_before = store.load_snapshot().unwrap().profile.pokecoins;
    let log_before = store.load_activity(200).unwrap().len();
    let rev_before = store.revision().unwrap();

    let first = GameEngine::complete_evolution(&mut store, &dex, &level_pending).unwrap();
    assert_eq!(first, "Haunter");

    let after_first = store.load_snapshot().unwrap();
    let log_after_first = store.load_activity(200).unwrap().len();
    let rev_after_first = store.revision().unwrap();
    assert_eq!(after_first.profile.pokecoins, coins_before + 250);
    assert_eq!(after_first.active_partner.as_ref().unwrap().species_id, 93);
    assert_eq!(log_after_first, log_before + 1);
    assert_eq!(rev_after_first, rev_before + 1);

    // Replaying the EXACT same level evolution must fail as stale and leave everything unchanged
    let replay_err = GameEngine::complete_evolution(&mut store, &dex, &level_pending).unwrap_err();
    assert!(is_stale_action_error(&replay_err));
    let after_replay = store.load_snapshot().unwrap();
    assert_eq!(after_replay.profile.pokecoins, after_first.profile.pokecoins);
    assert_eq!(after_replay.active_partner.as_ref().unwrap().species_id, 93);
    assert_eq!(store.load_activity(200).unwrap().len(), log_after_first);
    assert_eq!(store.revision().unwrap(), rev_after_first);

    // Ensure 0 Link Cables in inventory (every 10 commits may drop a random evolution item)
    store
        .transact(|tx| {
            tx.execute("DELETE FROM inventory WHERE item_key = 'link_cable'", [])?;
            Ok(())
        })
        .unwrap();
    let rev_no_item = store.revision().unwrap();

    // Item evolution with 0 Link Cables must fail cleanly and leave Haunter unchanged
    let gengar_pending = PendingEvolution {
        pokemon_id: starter.id,
        from_species_id: 93,
        to_species_id: 94,
        consumed_item: Some("link_cable".to_string()),
    };
    let no_item_err = GameEngine::complete_evolution(&mut store, &dex, &gengar_pending).unwrap_err();
    assert!(is_stale_action_error(&no_item_err));
    assert_eq!(
        store.load_snapshot().unwrap().active_partner.unwrap().species_id,
        93
    );
    assert_eq!(store.revision().unwrap(), rev_no_item);

    // Buy 2 Link Cables, evolve once, then replay item evolution: second cable stays unspent!
    GameEngine::buy_item(&mut store, "link_cable", 2).unwrap();
    let before_item = store.load_snapshot().unwrap();
    let cables_before = before_item.item_qty("link_cable");
    let coins_before_item = before_item.profile.pokecoins;
    let rev_before_item = store.revision().unwrap();
    let log_before_item = store.load_activity(200).unwrap().len();

    assert_eq!(
        GameEngine::complete_evolution(&mut store, &dex, &gengar_pending).unwrap(),
        "Gengar"
    );
    let after_item = store.load_snapshot().unwrap();
    let rev_after_item = store.revision().unwrap();
    let log_after_item = store.load_activity(200).unwrap().len();
    assert_eq!(after_item.active_partner.as_ref().unwrap().species_id, 94);
    assert_eq!(after_item.item_qty("link_cable"), cables_before - 1);
    assert_eq!(after_item.profile.pokecoins, coins_before_item + 250);
    assert_eq!(rev_after_item, rev_before_item + 1);
    assert_eq!(log_after_item, log_before_item + 1);

    // Replaying item evolution leaves balance, species, inventory, log, and revision unchanged
    let replay_item_err =
        GameEngine::complete_evolution(&mut store, &dex, &gengar_pending).unwrap_err();
    assert!(is_stale_action_error(&replay_item_err));
    let after_item_replay = store.load_snapshot().unwrap();
    assert_eq!(after_item_replay.active_partner.as_ref().unwrap().species_id, 94);
    assert_eq!(after_item_replay.item_qty("link_cable"), cables_before - 1);
    assert_eq!(
        after_item_replay.profile.pokecoins,
        after_item.profile.pokecoins
    );
    assert_eq!(store.load_activity(200).unwrap().len(), log_after_item);
    assert_eq!(store.revision().unwrap(), rev_after_item);
}

#[test]
fn concurrent_connections_preserve_totals_single_ball_encounter_identity_and_single_starter() {
    use crate::game::is_stale_action_error;
    use chrono::{Duration as ChronoDuration, Utc};
    use std::sync::{Arc, Barrier};

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("concurrent.db");
    let dex = Arc::new(Pokedex::load(&[1]).unwrap());

    // Initialize DB schema once
    let _init = Store::open(&db_path, "Red").unwrap();

    // 1. Concurrent starter picks behind a barrier: exactly one succeeds, 1 Pokemon, 5 balls
    {
        let barrier = Arc::new(Barrier::new(2));
        let p1 = db_path.clone();
        let p2 = db_path.clone();
        let d1 = dex.clone();
        let d2 = dex.clone();
        let b1 = barrier.clone();
        let b2 = barrier.clone();

        let t1 = std::thread::spawn(move || {
            let mut s = Store::open(&p1, "Red").unwrap();
            b1.wait();
            GameEngine::choose_starter(&mut s, &d1, 1, None, 99999)
        });
        let t2 = std::thread::spawn(move || {
            let mut s = Store::open(&p2, "Red").unwrap();
            b2.wait();
            GameEngine::choose_starter(&mut s, &d2, 4, None, 99999)
        });

        let r1 = t1.join().unwrap();
        let r2 = t2.join().unwrap();
        let successes = [r1.is_ok(), r2.is_ok()].into_iter().filter(|&x| x).count();
        assert_eq!(successes, 1, "exactly one concurrent starter selection must win");
        if let Err(e) = r1 {
            assert!(is_stale_action_error(&e));
        }
        if let Err(e) = r2 {
            assert!(is_stale_action_error(&e));
        }

        let verify = Store::open(&db_path, "Red").unwrap();
        let snap = verify.load_snapshot().unwrap();
        assert_eq!(snap.box_pokemon.len(), 1);
        assert_eq!(snap.item_qty("poke_ball"), 10);
        assert_eq!(snap.item_qty("great_ball"), 5);
    }

    // 2. Simultaneous awards across two connections: zero lost EXP, coins, tasks, or revisions
    {
        let verify_before = Store::open(&db_path, "Red").unwrap();
        let snap_before = verify_before.load_snapshot().unwrap();
        let exp_before = snap_before.active_partner.as_ref().unwrap().exp;
        let coins_before = snap_before.profile.pokecoins;
        let tasks_before = snap_before.profile.total_tasks;
        let rev_before = verify_before.revision().unwrap();

        let barrier = Arc::new(Barrier::new(2));
        let per_thread = 25usize;
        let mut handles = Vec::new();
        for worker in 0..2 {
            let p = db_path.clone();
            let d = dex.clone();
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                let mut s = Store::open(&p, "Red").unwrap();
                let cfg = AppConfig::default();
                b.wait();
                let mut worker_exp = 0u64;
                let mut worker_coins = 0i64;
                for i in 0..per_thread {
                    let res = GameEngine::award_signal(
                        &mut s,
                        &d,
                        &cfg,
                        "claude",
                        TaskSignalKind::AiTurn,
                        &format!("w{worker}-turn-{i}"),
                    )
                    .unwrap();
                    worker_exp += res.exp_gained;
                    worker_coins += res.coins_gained;
                }
                (worker_exp, worker_coins)
            }));
        }

        let mut total_exp_gain = 0u64;
        let mut total_coin_gain = 0i64;
        for h in handles {
            let (e, c) = h.join().unwrap();
            total_exp_gain += e;
            total_coin_gain += c;
        }

        let snap_after = verify_before.load_snapshot().unwrap();
        assert_eq!(
            snap_after.active_partner.as_ref().unwrap().exp,
            exp_before + total_exp_gain
        );
        assert_eq!(snap_after.profile.pokecoins, coins_before + total_coin_gain);
        assert_eq!(
            snap_after.profile.total_tasks,
            tasks_before + (per_thread * 2) as u64
        );
        assert_eq!(
            verify_before.revision().unwrap(),
            rev_before + (per_thread * 2) as i64
        );
    }

    // 3. One remaining ball raced across two connections: exactly one throw succeeds
    {
        let mut setup = Store::open(&db_path, "Red").unwrap();
        setup
            .transact(|tx| {
                tx.execute(
                    "INSERT INTO inventory (item_key, quantity) VALUES ('poke_ball', 1)
                     ON CONFLICT(item_key) DO UPDATE SET quantity = 1",
                    [],
                )?;
                tx.execute(
                    "INSERT OR REPLACE INTO wild_encounter (id, encounter_id, species_id, level, is_shiny, spawned_at, source_reason)
                     VALUES (1, 500, 150, 40, 0, ?1, 'race-ball')",
                    rusqlite::params![Utc::now().to_rfc3339()],
                )?;
                Ok(())
            })
            .unwrap();

        let barrier = Arc::new(Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let p = db_path.clone();
            let d = dex.clone();
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                let mut s = Store::open(&p, "Red").unwrap();
                b.wait();
                GameEngine::throw_ball_for_encounter(&mut s, &d, "poke_ball", Some(500))
            }));
        }

        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let ok_count = results.iter().filter(|r| r.is_ok()).count();
        let err_count = results.iter().filter(|r| r.is_err()).count();
        assert_eq!(ok_count, 1, "only one connection may consume the last ball");
        assert_eq!(err_count, 1, "second connection must fail with stale/out-of-balls");
        assert_eq!(setup.load_snapshot().unwrap().item_qty("poke_ball"), 0);
    }

    // 4. Stale expiry / throw / dismiss against an older encounter_id cannot delete a replacement,
    // and concurrent expiry of an expired encounter logs flee exactly once.
    {
        let mut setup = Store::open(&db_path, "Red").unwrap();
        let fresh_ts = Utc::now().to_rfc3339();
        setup
            .transact(|tx| {
                tx.execute(
                    "INSERT INTO inventory (item_key, quantity) VALUES ('poke_ball', 3)
                     ON CONFLICT(item_key) DO UPDATE SET quantity = 3",
                    [],
                )?;
                tx.execute(
                    "INSERT OR REPLACE INTO wild_encounter (id, encounter_id, species_id, level, is_shiny, spawned_at, source_reason)
                     VALUES (1, 701, 25, 12, 0, ?1, 'replacement')",
                    rusqlite::params![fresh_ts],
                )?;
                Ok(())
            })
            .unwrap();

        let rev_before = setup.revision().unwrap();
        // Stale caller targeting old encounter_id = 700 must leave replacement 701 untouched
        assert!(
            GameEngine::expire_wild_encounter_for(&mut setup, &dex, Some(700))
                .unwrap()
                .is_none()
        );
        assert!(
            !GameEngine::dismiss_wild_encounter_for(&mut setup, Some(700)).unwrap()
        );
        let stale_throw =
            GameEngine::throw_ball_for_encounter(&mut setup, &dex, "poke_ball", Some(700))
                .unwrap_err();
        assert!(is_stale_action_error(&stale_throw));

        let snap = setup.load_snapshot().unwrap();
        assert_eq!(snap.wild_encounter.as_ref().unwrap().encounter_id, 701);
        assert_eq!(snap.item_qty("poke_ball"), 3);
        assert_eq!(setup.revision().unwrap(), rev_before);

        // Concurrent expiry of expired encounter_id = 702: exactly one connection deletes & logs
        let expired_ts = (Utc::now() - ChronoDuration::seconds(900)).to_rfc3339();
        setup
            .transact(|tx| {
                tx.execute(
                    "INSERT OR REPLACE INTO wild_encounter (id, encounter_id, species_id, level, is_shiny, spawned_at, source_reason)
                     VALUES (1, 702, 16, 5, 0, ?1, 'expired-race')",
                    rusqlite::params![expired_ts],
                )?;
                Ok(())
            })
            .unwrap();
        let flee_before = setup
            .load_activity(200)
            .unwrap()
            .into_iter()
            .filter(|a| a.event_kind == "flee")
            .count();

        let barrier = Arc::new(Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let p = db_path.clone();
            let d = dex.clone();
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                let mut s = Store::open(&p, "Red").unwrap();
                b.wait();
                GameEngine::expire_wild_encounter_for(&mut s, &d, Some(702)).unwrap()
            }));
        }
        let fled_results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let fled_wins = fled_results.iter().filter(|r| r.is_some()).count();
        assert_eq!(fled_wins, 1, "exactly one connection may expire encounter 702");
        let flee_after = setup
            .load_activity(200)
            .unwrap()
            .into_iter()
            .filter(|a| a.event_kind == "flee")
            .count();
        assert_eq!(flee_after, flee_before + 1);
    }
}

#[test]
fn query_plans_and_status_projection_avoid_materializing_large_box() {
    let tmp = TempDir::new().unwrap();
    let dex = Pokedex::load(&[1]).unwrap();
    let mut store = Store::open(&tmp.path().join("large_box.db"), "Blue").unwrap();
    let cfg = AppConfig::default();

    let starter = GameEngine::choose_starter(&mut store, &dex, 25, None, 99999).unwrap();

    // Seed 10,000 synthetic box rows
    store
        .transact(|tx| {
            let mut stmt = tx.prepare(
                "INSERT INTO pokemon (species_id, nickname, level, exp, is_shiny, friendship, everstone, caught_at, caught_via)
                 VALUES (?1, NULL, 5, 225, 0, 20, 0, '2026-01-01T00:00:00Z', 'poke_ball')",
            )?;
            for i in 0..10_000usize {
                let sp = ((i % 151) + 1) as i64;
                stmt.execute(rusqlite::params![sp])?;
            }
            Ok(())
        })
        .unwrap();

    // Verify single-row active partner query uses INTEGER PRIMARY KEY lookup (no full table scan)
    let plan = store
        .explain_query_plan(
            "SELECT id, species_id, nickname, level, exp, is_shiny, friendship, everstone, caught_at, caught_via
             FROM pokemon WHERE id = 1",
        )
        .unwrap();
    assert!(
        plan.iter().any(|line| line.contains("INTEGER PRIMARY KEY")),
        "expected primary-key point lookup, got plan: {plan:?}"
    );
    assert!(
        !plan.iter().any(|line| line.contains("SCAN pokemon")),
        "active partner lookup must not scan pokemon table: {plan:?}"
    );

    // Award signal returns partner_species_id directly without loading full box snapshot
    let res = GameEngine::award_signal(
        &mut store,
        &dex,
        &cfg,
        "codex",
        TaskSignalKind::AiTurn,
        "large box turn",
    )
    .unwrap();
    assert_eq!(res.partner_species_id, Some(starter.species_id));
    assert!(res.exp_gained > 0);

    // Lightweight StatusSummary matches full TrainerSnapshot counts accurately
    let summary = store.load_status_summary().unwrap();
    let full = store.load_snapshot().unwrap();
    assert_eq!(summary.box_count, 10_001);
    assert_eq!(summary.box_count, full.box_pokemon.len());
    assert_eq!(summary.caught_species_count, full.caught_species_count());
    assert_eq!(summary.seen_species_count, full.seen_species_count());
    assert_eq!(summary.shiny_species_count, full.shiny_species_count());
    assert_eq!(
        summary.active_partner.as_ref().map(|p| (p.id, p.exp)),
        full.active_partner.as_ref().map(|p| (p.id, p.exp))
    );
}

#[test]
fn cli_sanitizes_macos_launchservices_args_and_handles_poke_gui_alias() {
    use crate::cli::{Cli, Command};

    // Finder LaunchServices passes -psn_0_* or Apple persistence flags to CFBundleExecutable
    let finder = Cli::try_parse_sanitized(["poke", "-psn_0_123456"]).unwrap();
    assert!(!finder.cli);
    assert!(finder.command.is_none());

    let finder_persist =
        Cli::try_parse_sanitized(["poke", "-ApplePersistenceIgnoreState", "YES"]).unwrap();
    assert!(!finder_persist.cli);
    assert!(finder_persist.command.is_none());

    // Relative symlink `poke-gui -> poke` routes cleanly to GuiInternal with or without -psn_*
    let gui_alias = Cli::try_parse_sanitized([
        "/Applications/PokeCompanion.app/Contents/MacOS/poke-gui",
        "-psn_0_99",
    ])
    .unwrap();
    assert!(matches!(gui_alias.command, Some(Command::GuiInternal)));

    let gui_plain = Cli::try_parse_sanitized(["poke-gui"]).unwrap();
    assert!(matches!(gui_plain.command, Some(Command::GuiInternal)));

    // Explicit CLI subcommands and wrapped command args are preserved intact
    let status = Cli::try_parse_sanitized(["poke", "status"]).unwrap();
    assert!(matches!(status.command, Some(Command::Status)));

    let stop_pet = Cli::try_parse_sanitized(["poke", "pet", "--stop"]).unwrap();
    assert!(matches!(
        stop_pet.command,
        Some(Command::Pet {
            stop: true,
            hub: false
        })
    ));

    let hub_pet = Cli::try_parse_sanitized(["poke", "pet", "--hub"]).unwrap();
    assert!(matches!(
        hub_pet.command,
        Some(Command::Pet {
            stop: false,
            hub: true
        })
    ));

    let wrapped =
        Cli::try_parse_sanitized(["poke", "run", "echo", "-psn_0_kept_for_child"]).unwrap();
    match wrapped.command {
        Some(Command::Run { cmd, args }) => {
            assert_eq!(cmd, "echo");
            assert_eq!(args, vec!["-psn_0_kept_for_child"]);
        }
        other => panic!("expected Command::Run, got {other:?}"),
    }
}

#[test]
fn windows_pathext_cli_availability_resolution() {
    use crate::signals::adapters::is_cli_available_with_env;
    use std::ffi::OsStr;

    let tmp = TempDir::new().unwrap();
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::write(bin_dir.join("claude.CMD"), b"@echo off\r\n").unwrap();
    std::fs::write(bin_dir.join("codex.exe"), b"MZ").unwrap();
    std::fs::write(bin_dir.join("gemini.bat"), b"@echo off\r\n").unwrap();
    let plain_unix = bin_dir.join("plain_unix");
    std::fs::write(&plain_unix, b"#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&plain_unix, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let path_var = std::env::join_paths([&bin_dir]).unwrap();
    let pathext = OsStr::new(".COM;.EXE;.BAT;.CMD");

    // Windows mode resolves extensionless command names against PATHEXT
    assert!(is_cli_available_with_env("claude", Some(&path_var), Some(pathext), true));
    assert!(is_cli_available_with_env("codex", Some(&path_var), Some(pathext), true));
    assert!(is_cli_available_with_env("gemini", Some(&path_var), Some(pathext), true));
    assert!(is_cli_available_with_env("codex.exe", Some(&path_var), Some(pathext), true));
    assert!(!is_cli_available_with_env("missing_cli", Some(&path_var), Some(pathext), true));

    // Direct path without extension also resolves via PATHEXT on Windows
    let direct_claude = bin_dir.join("claude");
    assert!(is_cli_available_with_env(
        direct_claude.to_str().unwrap(),
        None,
        Some(pathext),
        true
    ));

    // Non-Windows mode does NOT append Windows extensions
    assert!(!is_cli_available_with_env("claude", Some(&path_var), Some(pathext), false));
    assert!(is_cli_available_with_env("plain_unix", Some(&path_var), Some(pathext), false));
}

#[test]
fn launcher_idle_one_minute_avoids_snapshot_reloads_cli_scans_and_idle_redraws() {
    use crate::pet::{GuiAcquireOutcome, GuiInstanceGuard};
    use crate::ui::launcher::LauncherController;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::{Duration, Instant};

    for (large_box, with_gui) in [(false, false), (true, true)] {
        let tmp = TempDir::new().unwrap();
        let paths = test_paths(tmp.path());
        let dex = Pokedex::load(&[1]).unwrap();
        let cfg = AppConfig::default();
        let mut store = Store::open(&paths.db_file, "IdleTester").unwrap();
        GameEngine::choose_starter(&mut store, &dex, 25, None, 256).unwrap();

        if large_box {
            store
                .transact(|tx| {
                    for _ in 0..500 {
                        tx.execute(
                            "INSERT INTO pokemon (species_id, nickname, level, exp, is_shiny, friendship, everstone, caught_at, caught_via)
                             VALUES (16, NULL, 5, 125, 0, 10, 0, '2026-01-01T00:00:00Z', 'bench')",
                            [],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
        }

        let _gui_guard = if with_gui {
            match GuiInstanceGuard::try_acquire(&paths).unwrap() {
                GuiAcquireOutcome::Acquired(g) => {
                    g.mark_ready().unwrap();
                    Some(g)
                }
                GuiAcquireOutcome::AlreadyRunning => panic!("expected fresh GUI lock"),
            }
        } else {
            None
        };

        let start = Instant::now();
        let mut ctrl =
            LauncherController::new(&store, &dex, &cfg, &paths, tmp.path().to_path_buf(), start)
                .unwrap();
        assert_eq!(ctrl.pet_running, with_gui);

        let backend = TestBackend::new(100, 32);
        let mut term = Terminal::new(backend).unwrap();

        // Simulate 1 full idle minute at 60ms cadence (1,000 loop iterations)
        for step in 0..=1_000u64 {
            let now = start + Duration::from_millis(step * 60);
            if ctrl.dirty {
                term.draw(|f| ctrl.draw(f, &dex, &cfg)).unwrap();
            }
            ctrl.tick(now, &store, &dex, &cfg, &paths).unwrap();
        }

        // Zero repeated full snapshot loads, zero idle redraws, zero repeated CLI PATH checks
        assert_eq!(
            ctrl.metrics.snapshot_loads, 1,
            "idle launcher must not reload snapshot when revision is stable (large_box={large_box}, with_gui={with_gui})"
        );
        assert_eq!(
            ctrl.metrics.redraws, 1,
            "idle launcher must only draw initial frame when nothing changes"
        );
        assert_eq!(
            ctrl.metrics.cli_checks, 4,
            "CLI PATH availability must be cached until explicit refresh/config change/launch"
        );
        assert!(
            (29..=31).contains(&ctrl.metrics.pet_status_polls),
            "GUI running status should poll on 2s timer (got {})",
            ctrl.metrics.pet_status_polls
        );
        assert!(
            (110..=121).contains(&ctrl.metrics.revision_polls),
            "revision poll should run on 500ms timer (got {})",
            ctrl.metrics.revision_polls
        );
    }
}

#[test]
fn launcher_responds_to_input_resize_external_updates_countdown_and_cli_recheck() {
    use crate::ui::launcher::LauncherController;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
    use std::time::{Duration, Instant};

    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let dex = Pokedex::load(&[1]).unwrap();
    let mut cfg = AppConfig::default();
    let mut store = Store::open(&paths.db_file, "Responsive").unwrap();
    GameEngine::choose_starter(&mut store, &dex, 25, None, 256).unwrap();

    let t0 = Instant::now();
    let mut ctrl =
        LauncherController::new(&store, &dex, &cfg, &paths, tmp.path().to_path_buf(), t0).unwrap();
    ctrl.dirty = false;

    // 1. Keyboard input marks dirty and updates selection
    let down_ev = Event::Key(KeyEvent {
        code: KeyCode::Down,
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    });
    ctrl.handle_event(down_ev, &mut store, &dex, &mut cfg, &paths)
        .unwrap();
    assert!(ctrl.dirty);
    assert_eq!(ctrl.selected, 1);
    ctrl.dirty = false;

    // 2. Terminal resize marks dirty
    ctrl.handle_event(Event::Resize(120, 40), &mut store, &dex, &mut cfg, &paths)
        .unwrap();
    assert!(ctrl.dirty);
    ctrl.dirty = false;

    // 3. External process updates SQLite (separate Store connection) -> picked up on revision poll
    let mut external_store = Store::open(&paths.db_file, "Responsive").unwrap();
    GameEngine::award_signal(
        &mut external_store,
        &dex,
        &cfg,
        "claude",
        TaskSignalKind::AiTurn,
        "External turn",
    )
    .unwrap();
    let t1 = t0 + Duration::from_millis(600);
    assert!(ctrl.tick(t1, &store, &dex, &cfg, &paths).unwrap());
    assert_eq!(ctrl.metrics.snapshot_loads, 2);
    assert_eq!(ctrl.snapshot.profile.total_tasks, 1);
    ctrl.dirty = false;

    // 4. Wild encounter countdown boundary marks dirty only when integer second changes
    let wild_ts = (chrono::Utc::now() - chrono::Duration::seconds(10)).to_rfc3339();
    external_store
        .transact(|tx| {
            tx.execute(
                "INSERT INTO wild_encounter (id, encounter_id, species_id, level, is_shiny, spawned_at, source_reason)
                 VALUES (1, 1, 16, 4, 0, ?1, 'test')",
                [&wild_ts],
            )?;
            Ok(())
        })
        .unwrap();
    let t2 = t1 + Duration::from_millis(600);
    assert!(ctrl.tick(t2, &store, &dex, &cfg, &paths).unwrap());
    assert!(ctrl.snapshot.wild_encounter.is_some());
    ctrl.dirty = false;

    // Wait >1s real time so Utc::now()-based remaining seconds decreases by at least 1
    std::thread::sleep(Duration::from_millis(1100));
    let t3 = t2 + Duration::from_secs(2);
    assert!(
        ctrl.tick(t3, &store, &dex, &cfg, &paths).unwrap(),
        "wild countdown boundary must trigger redraw"
    );
    ctrl.dirty = false;

    // 5. CLI availability cache rechecks selected program before launch and on config change
    let checks_before = ctrl.metrics.cli_checks;
    let fake_bin = tmp.path().join("my_claude_bin");
    std::fs::write(&fake_bin, b"#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    cfg.cli_bins
        .insert("claude".to_string(), fake_bin.display().to_string());
    let t4 = t3 + Duration::from_millis(100);
    ctrl.tick(t4, &store, &dex, &cfg, &paths).unwrap();
    assert_eq!(ctrl.metrics.cli_checks, checks_before + 1);
    assert!(ctrl.cached_cli_available("claude"));

    // Pressing Enter on claude (selected == 1) rechecks right before spawning
    let enter_ev = Event::Key(KeyEvent {
        code: KeyCode::Enter,
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    });
    let choice = ctrl
        .handle_event(enter_ev, &mut store, &dex, &mut cfg, &paths)
        .unwrap();
    assert_eq!(ctrl.metrics.cli_checks, checks_before + 2);
    assert!(matches!(
        choice,
        Some(crate::ui::launcher::LauncherChoice::LaunchCli { ref provider, .. }) if provider == "claude"
    ));
}

#[test]
fn gui_single_instance_lock_control_channel_stale_state_unrelated_pid_and_graceful_stop() {
    use crate::pet::{
        GuiAcquireOutcome, GuiControlCommand, GuiInstanceGuard, GuiInstanceState, SessionLease,
        ensure_gui_running_with_spawner, gui_instance_path, gui_pid_path, is_gui_ready,
        is_pet_running, signal_existing_gui_focus, stop_gui_process,
        stop_gui_process_with_timeout,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    paths.ensure_dirs().unwrap();

    // 1. Stale state + unrelated PID protection:
    // Write OUR OWN live PID into legacy poke-gui.pid and a fake gui.instance.json while gui.lock is NOT held.
    // stop_gui_process must clean stale files and NEVER signal our process!
    std::fs::write(gui_pid_path(&paths), format!("{}", std::process::id())).unwrap();
    let fake_state = GuiInstanceState {
        instance_id: "stale-dead-owner".to_string(),
        pid: std::process::id(),
        control_endpoint: "tcp:127.0.0.1:1".to_string(),
        auth_token: "dead".to_string(),
        ready: true,
        started_at_ms: 0,
    };
    std::fs::write(
        gui_instance_path(&paths),
        serde_json::to_vec(&fake_state).unwrap(),
    )
    .unwrap();
    assert!(!is_pet_running(&paths));
    stop_gui_process(&paths).unwrap();
    assert!(!gui_pid_path(&paths).exists());
    assert!(!gui_instance_path(&paths).exists());

    // 2. Simultaneous starts: 2 threads race to acquire single-instance ownership; exactly 1 wins.
    let barrier = Arc::new(Barrier::new(2));
    let paths_a = paths.clone();
    let paths_b = paths.clone();
    let b_a = Arc::clone(&barrier);
    let b_b = Arc::clone(&barrier);

    let (tx_done, rx_done) = std::sync::mpsc::channel::<()>();
    let t_a = std::thread::spawn(move || {
        b_a.wait();
        let outcome = GuiInstanceGuard::try_acquire(&paths_a).unwrap();
        let won = matches!(outcome, GuiAcquireOutcome::Acquired(_));
        if let GuiAcquireOutcome::Acquired(guard) = outcome {
            let _ = rx_done.recv_timeout(Duration::from_secs(5));
            drop(guard);
        }
        won
    });
    let t_b = std::thread::spawn(move || {
        b_b.wait();
        let outcome = GuiInstanceGuard::try_acquire(&paths_b).unwrap();
        let won = matches!(outcome, GuiAcquireOutcome::Acquired(_));
        if let GuiAcquireOutcome::Acquired(guard) = outcome {
            std::thread::sleep(Duration::from_millis(80));
            drop(guard);
        }
        let _ = tx_done.send(());
        won
    });
    let won_a = t_a.join().unwrap();
    let won_b = t_b.join().unwrap();
    assert_ne!(won_a, won_b, "exactly one concurrent starter must win the single-instance lock");
    assert!(!is_pet_running(&paths));

    // 3. Readiness reporting, Focus signal + wakeup callback, and graceful Shutdown
    let owner = match GuiInstanceGuard::try_acquire(&paths).unwrap() {
        GuiAcquireOutcome::Acquired(g) => g,
        GuiAcquireOutcome::AlreadyRunning => panic!("expected owner acquisition"),
    };
    assert!(is_pet_running(&paths));
    assert!(!is_gui_ready(&paths), "must NOT report ready before mark_ready()");

    let woke = Arc::new(AtomicBool::new(false));
    let woke_clone = Arc::clone(&woke);
    owner.set_wakeup(Arc::new(move || {
        woke_clone.store(true, Ordering::SeqCst);
    }));
    owner.mark_ready().unwrap();
    assert!(is_gui_ready(&paths));

    // Second launch sees AlreadyRunning and signals Focus
    assert!(matches!(
        GuiInstanceGuard::try_acquire(&paths).unwrap(),
        GuiAcquireOutcome::AlreadyRunning
    ));
    assert!(signal_existing_gui_focus(&paths).unwrap());
    assert!(woke.load(Ordering::SeqCst));
    assert_eq!(owner.drain_commands(), vec![GuiControlCommand::Focus]);

    // Unresponsive owner that ignores Shutdown must return an Err without force-killing or deleting state
    let stop_err = stop_gui_process_with_timeout(&paths, Duration::from_millis(180));
    assert!(stop_err.is_err());
    assert!(gui_instance_path(&paths).exists());
    assert_eq!(owner.drain_commands(), vec![GuiControlCommand::Shutdown]);

    // Responsive owner honors Shutdown and releases lock cleanly
    let owner_thread = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if owner
                .drain_commands()
                .contains(&GuiControlCommand::Shutdown)
            {
                drop(owner);
                return true;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        false
    });
    stop_gui_process_with_timeout(&paths, Duration::from_secs(3)).unwrap();
    assert!(owner_thread.join().unwrap());
    assert!(!is_pet_running(&paths));
    assert!(!gui_instance_path(&paths).exists());

    // 4. GUI init failure: child exits before reporting ready -> ensure_gui_running returns Err
    let init_fail = ensure_gui_running_with_spawner(
        &paths,
        |_p| {
            #[cfg(unix)]
            let child = std::process::Command::new("sh")
                .args(["-c", "exit 2"])
                .spawn()?;
            #[cfg(target_os = "windows")]
            let child = std::process::Command::new("cmd")
                .args(["/C", "exit /B 2"])
                .spawn()?;
            Ok(Some(child))
        },
        Duration::from_secs(2),
    );
    assert!(
        init_fail.is_err(),
        "ensure_gui_running must fail when GUI exits before reporting ready"
    );

    // 5. SessionLease lock-based active_count (zero subprocess spawns)
    let lease1 = SessionLease::acquire(&paths).unwrap();
    let lease2 = SessionLease::acquire(&paths).unwrap();
    assert_eq!(SessionLease::active_count(&paths), 2);
    drop(lease1);
    assert_eq!(SessionLease::active_count(&paths), 1);
    // Stale unlocked session file is cleaned up automatically
    std::fs::write(paths.runtime_dir.join("sessions").join("stale.lock"), b"").unwrap();
    assert_eq!(SessionLease::active_count(&paths), 1);
    drop(lease2);
    assert_eq!(SessionLease::active_count(&paths), 0);
}

#[test]
fn log_tail_handles_split_jsonl_rotation_two_sessions_disable_reenable_and_partial_gemini_json() {
    use crate::signals::log_tail::{MAX_PARTIAL_LINE_BYTES, ProviderLogTracker};
    use std::io::Write;
    use std::time::{Duration, Instant};

    let tmp = TempDir::new().unwrap();
    let claude_root = tmp.path().join("claude_projects");
    std::fs::create_dir_all(&claude_root).unwrap();

    let sess_a = claude_root.join("session_a.jsonl");
    let sess_b = claude_root.join("session_b.jsonl");
    std::fs::write(
        &sess_a,
        "{\"type\":\"assistant\",\"stop_reason\":\"end_turn\",\"uuid\":\"seed-old\"}\n",
    )
    .unwrap();
    std::fs::write(&sess_b, "").unwrap();

    let t0 = Instant::now();
    let mut tracker =
        ProviderLogTracker::new("claude_code", "claude", vec![claude_root.clone()], t0);

    // Disabled provider performs zero disk access
    assert!(tracker.poll(t0).is_empty());
    assert_eq!(tracker.metrics.dir_visits, 0);
    assert_eq!(tracker.metrics.file_stats, 0);
    assert_eq!(tracker.metrics.file_reads, 0);

    // Enable -> seeds at EOF so historical record does NOT replay
    tracker.set_enabled(true);
    assert!(tracker.poll(t0).is_empty());

    // 1. Split JSONL write across two polls must NOT lose the event
    let line = "{\"type\":\"assistant\",\"stop_reason\":\"end_turn\",\"uuid\":\"split-1\"}\n";
    let (half1, half2) = line.split_at(line.len() / 2);
    {
        let mut f = std::fs::OpenOptions::new().append(true).open(&sess_a).unwrap();
        f.write_all(half1.as_bytes()).unwrap();
        f.flush().unwrap();
    }
    let t1 = t0 + Duration::from_secs(2);
    assert!(
        tracker.poll(t1).is_empty(),
        "incomplete JSONL record without newline must be buffered, not dropped or prematurely emitted"
    );
    {
        let mut f = std::fs::OpenOptions::new().append(true).open(&sess_a).unwrap();
        f.write_all(half2.as_bytes()).unwrap();
        f.flush().unwrap();
    }
    let t2 = t1 + Duration::from_secs(2);
    let evs = tracker.poll(t2);
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].kind, TaskSignalKind::AiTurn);

    // 2. Two concurrent sessions both emit events with distinct session_keys
    {
        let mut fa = std::fs::OpenOptions::new().append(true).open(&sess_a).unwrap();
        fa.write_all(
            b"{\"type\":\"assistant\",\"stop_reason\":\"end_turn\",\"uuid\":\"conc-a\",\"sessionId\":\"sess-A\"}\n",
        )
        .unwrap();
        let mut fb = std::fs::OpenOptions::new().append(true).open(&sess_b).unwrap();
        fb.write_all(
            b"{\"type\":\"assistant\",\"stop_reason\":\"end_turn\",\"uuid\":\"conc-b\",\"sessionId\":\"sess-B\"}\n",
        )
        .unwrap();
    }
    let t3 = t2 + Duration::from_secs(2);
    let conc_evs = tracker.poll(t3);
    assert_eq!(conc_evs.len(), 2, "both concurrent sessions must emit events");
    assert_ne!(conc_evs[0].session_key, conc_evs[1].session_key);

    // 3. Oversized partial record without newline is capped and recovers cleanly after next newline
    {
        let mut fa = std::fs::OpenOptions::new().append(true).open(&sess_a).unwrap();
        let huge = vec![b'x'; MAX_PARTIAL_LINE_BYTES + 128];
        fa.write_all(&huge).unwrap();
    }
    let t4 = t3 + Duration::from_secs(2);
    assert!(tracker.poll(t4).is_empty());
    {
        let mut fa = std::fs::OpenOptions::new().append(true).open(&sess_a).unwrap();
        fa.write_all(b"\n{\"type\":\"assistant\",\"stop_reason\":\"end_turn\",\"uuid\":\"after-cap\"}\n")
            .unwrap();
    }
    let t5 = t4 + Duration::from_secs(2);
    let after_cap = tracker.poll(t5);
    assert_eq!(after_cap.len(), 1);

    // 4. Rotation / truncation resets offset and captures the new line
    let rotated_tmp = claude_root.join("rotated.tmp");
    std::fs::write(
        &rotated_tmp,
        "{\"type\":\"assistant\",\"stop_reason\":\"end_turn\",\"uuid\":\"rotated-1\"}\n",
    )
    .unwrap();
    std::fs::rename(&rotated_tmp, &sess_a).unwrap();
    let t6 = t5 + Duration::from_secs(2);
    let rot_evs = tracker.poll(t6);
    assert_eq!(rot_evs.len(), 1, "log rotation must reset offset and emit new event");

    // 5. Disable -> zero disk access, writes while disabled are ignored upon re-enable
    tracker.set_enabled(false);
    let stats_before = tracker.metrics.clone();
    {
        let mut fa = std::fs::OpenOptions::new().append(true).open(&sess_a).unwrap();
        fa.write_all(
            b"{\"type\":\"assistant\",\"stop_reason\":\"end_turn\",\"uuid\":\"while-disabled\"}\n",
        )
        .unwrap();
    }
    let t7 = t6 + Duration::from_secs(2);
    assert!(tracker.poll(t7).is_empty());
    assert_eq!(tracker.metrics, stats_before, "disabled provider must perform zero disk access");

    tracker.set_enabled(true);
    let t8 = t7 + Duration::from_secs(2);
    assert!(
        tracker.poll(t8).is_empty(),
        "re-enable must re-seed at EOF without replaying events written while disabled"
    );
    {
        let mut fa = std::fs::OpenOptions::new().append(true).open(&sess_a).unwrap();
        fa.write_all(
            b"{\"type\":\"assistant\",\"stop_reason\":\"end_turn\",\"uuid\":\"after-reenable\"}\n",
        )
        .unwrap();
    }
    let t9 = t8 + Duration::from_secs(2);
    assert_eq!(tracker.poll(t9).len(), 1);

    // 6. Partial Gemini whole-file JSON does not advance baseline until complete valid JSON parse
    let gemini_root = tmp.path().join("gemini_tmp");
    std::fs::create_dir_all(&gemini_root).unwrap();
    let chat_json = gemini_root.join("chat.json");
    std::fs::write(&chat_json, r#"{"messages":[{"type":"gemini","text":"initial"}]}"#).unwrap();

    let mut g_tracker =
        ProviderLogTracker::new("gemini", "gemini", vec![gemini_root.clone()], t0);
    g_tracker.set_enabled(true);
    assert!(g_tracker.poll(t0).is_empty()); // seeds baseline at 1 turn

    // Mid-write truncated JSON (invalid)
    std::fs::write(
        &chat_json,
        r#"{"messages":[{"type":"gemini","text":"initial"},{"type":"gemini","text":"trunc"#,
    )
    .unwrap();
    assert!(
        g_tracker.poll(t1).is_empty(),
        "partial invalid Gemini JSON must not advance baseline or emit"
    );

    // Complete valid JSON with 2nd gemini turn
    std::fs::write(
        &chat_json,
        r#"{"messages":[{"type":"gemini","text":"initial"},{"type":"gemini","text":"complete"}]}"#,
    )
    .unwrap();
    let g_evs = g_tracker.poll(t2);
    assert_eq!(g_evs.len(), 1, "completed valid Gemini JSON must emit AiTurn");
    assert_eq!(g_evs[0].kind, TaskSignalKind::AiTurn);
}

#[test]
fn connector_daemon_idle_60s_with_10000_historical_files_avoids_full_tree_scans_and_disabled_access()
{
    use crate::config::ConnectionsConfig;
    use crate::signals::connectors::ConnectorDaemonState;
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    let tmp = TempDir::new().unwrap();
    let claude_root = tmp.path().join("claude_10k");
    let disabled_root = tmp.path().join("codex_disabled");
    std::fs::create_dir_all(&claude_root).unwrap();
    std::fs::create_dir_all(&disabled_root).unwrap();

    // Create 10,000 synthetic historical .jsonl files across 20 subdirectories (500 each)
    for d in 0..20 {
        let sub = claude_root.join(format!("proj_{d:02}"));
        std::fs::create_dir_all(&sub).unwrap();
        for f in 0..500 {
            let p = sub.join(format!("hist_{f:03}.jsonl"));
            std::fs::File::create(&p).unwrap();
        }
    }
    for f in 0..50 {
        std::fs::File::create(disabled_root.join(format!("old_{f}.jsonl"))).unwrap();
    }

    let mut transcript_roots = HashMap::new();
    transcript_roots.insert("claude_code", vec![claude_root.clone()]);
    transcript_roots.insert("codex", vec![disabled_root.clone()]);
    let desktop_roots = HashMap::new();

    let cfg = ConnectionsConfig {
        antigravity: false,
        codex: false,
        chatgpt_desktop: false,
        claude_code: true,
        claude_desktop: false,
        gemini: false,
        desktop_presence_fallback: false,
        auto_launch_on_ai_session: false,
    };

    let start = Instant::now();
    let mut daemon = ConnectorDaemonState::new_with_roots(transcript_roots, desktop_roots, start);

    // Initial seed tick
    let _ = daemon.poll_tick(start, &cfg, true, 0);
    let after_seed = daemon.metrics();
    assert_eq!(after_seed.child_processes, 0);

    // Simulate 60 idle seconds at 2s daemon cadence (30 ticks)
    for step in 1..=30u64 {
        let now = start + Duration::from_secs(step * 2);
        let updates = daemon.poll_tick(now, &cfg, false, 2);
        // No spurious signals during idle
        assert!(
            !updates
                .iter()
                .any(|u| matches!(u, crate::signals::connectors::ConnectorUpdate::Signal(_)))
        );
    }

    let after_60s = daemon.metrics();
    let steady_reconciles = after_60s.reconcile_walks - after_seed.reconcile_walks;
    let steady_hook_reads = after_60s.hook_reads - after_seed.hook_reads;

    // Backoff schedule (10s -> 20s -> 40s) runs at most 3 reconciliations over 60s instead of 30 two-second scans!
    assert!(
        steady_reconciles <= 3,
        "expected <=3 backoff reconciliations in 60s, got {steady_reconciles}"
    );
    // Hook status refresh runs only on 30s background reconciliation (2 * 3 = 6 reads over 60s, zero per-frame!)
    assert!(
        steady_hook_reads <= 6,
        "expected <=6 background hook reads in 60s, got {steady_hook_reads}"
    );
    assert_eq!(
        after_60s.child_processes, 0,
        "zero foreground child processes when desktop_presence_fallback is disabled"
    );
}

#[test]
fn git_watcher_tracks_clean_transitions_and_distinguishes_git_failures() {
    use crate::signals::git_watcher::GitWatcherState;
    use std::time::{Duration, Instant};

    let t0 = Instant::now();
    let mut gw = GitWatcherState::with_cooldown(
        "claude".to_string(),
        Some("aaa111".to_string()),
        Some(String::new()),
        t0,
        Duration::from_secs(5),
    );

    // 1. Clean -> dirty triggers GitDiff
    let ev1 = gw.observe(
        t0 + Duration::from_secs(10),
        Some("aaa111".to_string()),
        Some(" M src/lib.rs".to_string()),
        || None,
    );
    assert!(matches!(ev1, Some(e) if e.kind == TaskSignalKind::GitDiff));
    assert_eq!(gw.last_status(), Some(" M src/lib.rs"));

    // 2. Failed git status (None) must NOT overwrite remembered status with clean ""
    let ev_err = gw.observe(
        t0 + Duration::from_secs(20),
        Some("aaa111".to_string()),
        None,
        || None,
    );
    assert!(ev_err.is_none());
    assert_eq!(gw.last_status(), Some(" M src/lib.rs"));

    // 3. Same dirty state after failure does not falsely re-trigger
    let ev_same = gw.observe(
        t0 + Duration::from_secs(30),
        Some("aaa111".to_string()),
        Some(" M src/lib.rs".to_string()),
        || None,
    );
    assert!(ev_same.is_none());

    // 4. Transition to clean (Some("")) updates remembered status to Some("")
    let ev_clean = gw.observe(
        t0 + Duration::from_secs(40),
        Some("aaa111".to_string()),
        Some(String::new()),
        || None,
    );
    assert!(ev_clean.is_none());
    assert_eq!(gw.last_status(), Some(""));

    // 5. Identical dirty state after clean DOES trigger GitDiff!
    let ev_second_dirty = gw.observe(
        t0 + Duration::from_secs(50),
        Some("aaa111".to_string()),
        Some(" M src/lib.rs".to_string()),
        || None,
    );
    assert!(matches!(ev_second_dirty, Some(e) if e.kind == TaskSignalKind::GitDiff));

    // 6. Commit updates HEAD and attaches stable commit event_key
    let ev_commit = gw.observe(
        t0 + Duration::from_secs(60),
        Some("bbb222".to_string()),
        Some(String::new()),
        || Some("feat: ship fix".to_string()),
    );
    let ev_commit = ev_commit.expect("commit must emit GitCommit");
    assert_eq!(ev_commit.kind, TaskSignalKind::GitCommit);
    assert_eq!(ev_commit.event_key.as_deref(), Some("git:commit:bbb222"));
}

#[test]
fn cross_process_and_cross_source_dedup_counts_one_turn_once_and_preserves_distinct_sessions() {
    use crate::signals::hooks::resolve_hook_emit_event;
    use crate::signals::log_tail::ProviderLogTracker;
    use crate::signals::{SignalEvent, SignalSource};
    use std::io::Write;
    use std::time::{Duration, Instant};

    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let dex = Pokedex::load(&[1]).unwrap();
    let cfg = AppConfig::default();

    let mut gui_store = Store::open(&paths.db_file, "DedupTrainer").unwrap();
    let mut wrapper_store = Store::open(&paths.db_file, "DedupTrainer").unwrap();
    let mut hook_store = Store::open(&paths.db_file, "DedupTrainer").unwrap();
    GameEngine::choose_starter(&mut gui_store, &dex, 25, None, 256).unwrap();

    // Shared transcript file tailed by BOTH GUI connector and CLI wrapper adapter
    let log_dir = tmp.path().join("codex_sessions");
    std::fs::create_dir_all(&log_dir).unwrap();
    let log_file = log_dir.join("session1.jsonl");
    std::fs::write(&log_file, "").unwrap();

    let t0 = Instant::now();
    let mut gui_tracker = ProviderLogTracker::new("codex", "codex", vec![log_dir.clone()], t0);
    let mut wrap_tracker = ProviderLogTracker::new("codex", "codex", vec![log_dir.clone()], t0);
    gui_tracker.set_enabled(true);
    wrap_tracker.set_enabled(true);
    let _ = gui_tracker.poll(t0);
    let _ = wrap_tracker.poll(t0);

    // One synthetic turn written to log AND delivered via Codex notify hook AND detected via PTY
    {
        let mut f = std::fs::OpenOptions::new().append(true).open(&log_file).unwrap();
        f.write_all(
            b"{\"type\":\"task_complete\",\"turn-id\":\"turn-42\",\"thread-id\":\"thread-A\"}\n",
        )
        .unwrap();
    }
    let t1 = t0 + Duration::from_secs(2);
    let gui_evs = gui_tracker.poll(t1);
    let wrap_evs = wrap_tracker.poll(t1);
    assert_eq!(gui_evs.len(), 1);
    assert_eq!(wrap_evs.len(), 1);
    assert_eq!(gui_evs[0].event_key, wrap_evs[0].event_key);

    let hook_ev = resolve_hook_emit_event(
        "codex",
        "stop",
        Some("Codex turn"),
        Some(r#"{"type":"agent-turn-complete","turn-id":"turn-42","thread-id":"thread-A"}"#),
    )
    .unwrap();
    assert_eq!(hook_ev.event_key, gui_evs[0].event_key);

    let pty_ev = SignalEvent {
        provider: "codex".to_string(),
        kind: TaskSignalKind::AiTurn,
        summary: "Completed codex turn".to_string(),
        source: SignalSource::Pty,
        event_key: None,
        session_key: None,
        task_update: None,
    };

    // Replay the same turn through hook, GUI, wrapper, and PTY -> EXACTLY ONE reward recorded!
    let r_hook = GameEngine::award_signal_event(&mut hook_store, &dex, &cfg, &hook_ev).unwrap();
    let r_gui = GameEngine::award_signal_event(&mut gui_store, &dex, &cfg, &gui_evs[0]).unwrap();
    let r_wrap = GameEngine::award_signal_event(&mut wrapper_store, &dex, &cfg, &wrap_evs[0]).unwrap();
    let r_pty = GameEngine::award_signal_event(&mut wrapper_store, &dex, &cfg, &pty_ev).unwrap();

    assert!(r_hook.exp_gained > 0, "first delivery (hook) must award EXP");
    assert_eq!(r_gui.exp_gained, 0, "GUI replay of same turn must be deduplicated");
    assert_eq!(r_wrap.exp_gained, 0, "wrapper replay of same turn must be deduplicated");
    assert_eq!(r_pty.exp_gained, 0, "PTY heuristic overlap for same turn must be deduplicated");
    assert_eq!(gui_store.load_snapshot().unwrap().profile.total_tasks, 1);

    // Two distinct turns in two DIFFERENT sessions (thread-B and thread-C) BOTH count!
    let sess_b_ev = resolve_hook_emit_event(
        "codex",
        "stop",
        Some("Turn B"),
        Some(r#"{"type":"agent-turn-complete","turn-id":"turn-99","thread-id":"thread-B"}"#),
    )
    .unwrap();
    let sess_c_log = SignalEvent {
        provider: "codex".to_string(),
        kind: TaskSignalKind::AiTurn,
        summary: "Turn C".to_string(),
        source: SignalSource::Log,
        event_key: Some("evt:codex:turn:turn-100".to_string()),
        session_key: Some("codex:different_session_c".to_string()),
        task_update: None,
    };
    let r_b = GameEngine::award_signal_event(&mut hook_store, &dex, &cfg, &sess_b_ev).unwrap();
    let r_c = GameEngine::award_signal_event(&mut gui_store, &dex, &cfg, &sess_c_log).unwrap();
    assert!(r_b.exp_gained > 0);
    assert!(r_c.exp_gained > 0);
    assert_eq!(gui_store.load_snapshot().unwrap().profile.total_tasks, 3);
}

#[cfg(feature = "desktop")]
#[test]
fn animated_gif_urls_cover_gen1_to_gen9_and_bounded_static_cache_evicts_lru() {
    use crate::config::SpriteStyle;
    use crate::gui::textures::{BoundedTextureCache, GifPoolConfig, animated_gif_candidate_urls};
    use std::sync::Arc;

    let dex = Pokedex::load(&[1, 6, 9]).unwrap();

    // 1. Default style = 3D Animated across ALL 9 generations (#0001-#1025)
    let mut cfg_3d = GifPoolConfig::default_for_dir(std::path::PathBuf::from("/tmp/anim_3d"));
    assert_eq!(cfg_3d.sprite_style, SpriteStyle::ThreeD);
    cfg_3d.species_slugs = Arc::new(dex.slug_map());

    let pika_3d = animated_gif_candidate_urls(25, false, &cfg_3d);
    assert_eq!(
        pika_3d[0],
        "https://play.pokemonshowdown.com/sprites/ani/pikachu.gif"
    );
    assert!(pika_3d[1].ends_with("/other/showdown/25.gif"));

    let pika_3d_shiny = animated_gif_candidate_urls(25, true, &cfg_3d);
    assert_eq!(
        pika_3d_shiny[0],
        "https://play.pokemonshowdown.com/sprites/ani-shiny/pikachu.gif"
    );
    assert!(pika_3d_shiny[1].ends_with("/other/showdown/shiny/25.gif"));

    let pecharunt_3d = animated_gif_candidate_urls(1025, true, &cfg_3d);
    assert_eq!(
        pecharunt_3d[0],
        "https://play.pokemonshowdown.com/sprites/ani-shiny/pecharunt.gif"
    );

    // 2. Classic 2D Pixel style: Gen 1-5 PokeAPI 2D; Gen 6-9 Showdown gen5ani -> ani 3D fallback
    let mut cfg_2d = GifPoolConfig::default_for_style(
        std::path::PathBuf::from("/tmp/anim"),
        SpriteStyle::TwoD,
    );
    cfg_2d.species_slugs = Arc::new(dex.slug_map());

    let pika_urls = animated_gif_candidate_urls(25, false, &cfg_2d);
    assert!(pika_urls[0].contains("/generation-v/black-white/animated/25.gif"));
    let pika_shiny = animated_gif_candidate_urls(25, true, &cfg_2d);
    assert!(pika_shiny[0].contains("/generation-v/black-white/animated/shiny/25.gif"));

    let greninja = animated_gif_candidate_urls(658, false, &cfg_2d);
    assert_eq!(
        greninja,
        vec![
            "https://play.pokemonshowdown.com/sprites/gen5ani/greninja.gif",
            "https://play.pokemonshowdown.com/sprites/ani/greninja.gif",
        ]
    );
    let sprig_shiny = animated_gif_candidate_urls(906, true, &cfg_2d);
    assert_eq!(
        sprig_shiny,
        vec![
            "https://play.pokemonshowdown.com/sprites/gen5ani-shiny/sprigatito.gif",
            "https://play.pokemonshowdown.com/sprites/ani-shiny/sprigatito.gif",
        ]
    );

    // BoundedTextureCache evicts cold LRU keys when exceeding max_entries
    let mut cache: BoundedTextureCache<u16, String> = BoundedTextureCache::new(3);
    cache.insert(1, "a".into());
    cache.insert(2, "b".into());
    cache.insert(3, "c".into());
    assert_eq!(cache.get_touch(&1).map(String::as_str), Some("a")); // 2 is now coldest
    cache.insert(4, "d".into());
    assert_eq!(cache.len(), 3);
    assert_eq!(cache.evictions(), 1);
    assert!(cache.get_touch(&2).is_none());
    assert!(cache.get_touch(&1).is_some());
}

#[cfg(feature = "desktop")]
#[test]
fn speech_bubble_allows_up_to_4_lines_with_ellipsis_and_relaxed_task_truncation() {
    use crate::gui::pet_viewport::{SPEECH_BUBBLE_MAX_LINES, speech_bubble_layout_job};
    use crate::pet::speech::{TaskSpeechEvent, pick_task_speech};
    use crate::signals::task_context::{TaskContext, TaskPhase};
    use eframe::egui::{Color32, FontId};

    let job = speech_bubble_layout_job(
        "A very long task description that should wrap cleanly across four lines inside the speech bubble.",
        FontId::proportional(12.0),
        Color32::WHITE,
        260.0,
    );
    assert_eq!(SPEECH_BUBBLE_MAX_LINES, 4);
    assert_eq!(job.wrap.max_rows, 4);
    assert_eq!(job.wrap.overflow_character, Some('…'));

    let long_topic = "refactor OAuth token refresh middleware and add integration tests for retry edge cases";
    let ctx = TaskContext {
        provider: "codex".to_string(),
        session_key: Some("s1".to_string()),
        phase: TaskPhase::Starting,
        ticket: None,
        topic: Some(long_topic.to_string()),
        action: None,
        snag: None,
        commit_subject: Some(long_topic.to_string()),
        repo_name: Some("poke-companion".to_string()),
        app_name: "Codex".to_string(),
        multi_session: false,
    };
    let (start_line, _) = pick_task_speech(TaskSpeechEvent::Starting { ctx: &ctx }, &[], 0);
    assert!(
        start_line.len() > 60 && start_line.contains("integration tests"),
        "expected relaxed topic budget for 4-line speech bubble, got: {start_line}"
    );
}

#[cfg(feature = "desktop")]
fn build_synthetic_gif(width: u32, height: u32, frame_delays_ms: &[u32]) -> Vec<u8> {
    use image::codecs::gif::GifEncoder;
    use image::{Delay, Frame, Rgba, RgbaImage};

    let mut bytes = Vec::new();
    {
        let mut enc = GifEncoder::new(&mut bytes);
        for (idx, &delay_ms) in frame_delays_ms.iter().enumerate() {
            let mut img = RgbaImage::from_pixel(width, height, Rgba([0, 0, 0, 0]));
            let color = Rgba([
                ((idx * 67 + 40) % 255) as u8,
                ((idx * 97 + 80) % 255) as u8,
                220,
                255,
            ]);
            // Paint an interior square so union-bbox trimming preserves a deterministic sprite size
            let pad = if width >= 8 && height >= 8 { 1 } else { 0 };
            for y in pad..(height - pad) {
                for x in pad..(width - pad) {
                    img.put_pixel(x, y, color);
                }
            }
            let frame = Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(delay_ms, 1));
            enc.encode_frame(frame).unwrap();
        }
    }
    bytes
}

#[cfg(feature = "desktop")]
#[test]
fn issue_6_animated_gif_pool_retry_corrupt_deletion_oversized_and_shutdown() {
    use crate::gui::textures::{
        AnimatedGifPool, GifDecodeLimits, GifKeyState, GifPoolConfig,
        decode_trimmed_gif_frames_capped,
    };
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    let valid_gif = Arc::new(build_synthetic_gif(16, 16, &[60, 100, 140]));
    let oversized_frames_gif = Arc::new(build_synthetic_gif(12, 12, &[80; 12]));
    let oversized_dim_gif = Arc::new(build_synthetic_gif(96, 96, &[80, 80]));

    // 1. Direct decoder limit enforcement BEFORE collecting all frames
    let strict_limits = GifDecodeLimits {
        max_file_bytes: 512 * 1024,
        max_width: 64,
        max_height: 64,
        max_frames: 8,
        max_total_decoded_pixels: 8 * 64 * 64,
    };
    assert!(decode_trimmed_gif_frames_capped(&oversized_frames_gif, &strict_limits).is_err());
    assert!(decode_trimmed_gif_frames_capped(&oversized_dim_gif, &strict_limits).is_err());
    let ok_dec = decode_trimmed_gif_frames_capped(&valid_gif, &strict_limits).unwrap();
    assert_eq!(ok_dec.frames.len(), 3);
    assert_eq!(ok_dec.frames[0].1, 60);
    assert_eq!(ok_dec.frames[1].1, 100);
    assert_eq!(ok_dec.frames[2].1, 140);

    // 2. Local HTTP fixture server for deterministic network scenarios
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = stop.clone();
    let hits: Arc<Mutex<std::collections::HashMap<String, usize>>> =
        Arc::new(Mutex::new(std::collections::HashMap::new()));
    let hits_srv = hits.clone();
    let allow_corrupt_replace = Arc::new(AtomicBool::new(false));
    let allow_corrupt_srv = allow_corrupt_replace.clone();
    let valid_srv = valid_gif.clone();
    let over_frames_srv = oversized_frames_gif.clone();
    let over_dim_srv = oversized_dim_gif.clone();

    let srv_handle = std::thread::spawn(move || {
        while !stop_srv.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut req_buf = [0u8; 2048];
                    let n = stream.read(&mut req_buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&req_buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_string();
                    let attempt = {
                        let mut g = hits_srv.lock().unwrap();
                        let e = g.entry(path.clone()).or_insert(0);
                        *e += 1;
                        *e
                    };

                    let (status, body): (&str, Vec<u8>) = match path.as_str() {
                        // Species 25: fail twice (503), succeed on 3rd attempt
                        "/25.gif" => {
                            if attempt <= 2 {
                                ("503 Service Unavailable", b"busy".to_vec())
                            } else {
                                ("200 OK", (*valid_srv).clone())
                            }
                        }
                        // Species 1: slight delay to test duplicate request coalescing
                        "/1.gif" => {
                            std::thread::sleep(Duration::from_millis(60));
                            ("200 OK", (*valid_srv).clone())
                        }
                        // Species 4: fails while corrupt disk file must stay untouched, succeeds later
                        "/4.gif" => {
                            if allow_corrupt_srv.load(Ordering::Acquire) {
                                ("200 OK", (*valid_srv).clone())
                            } else {
                                ("503 Service Unavailable", b"offline".to_vec())
                            }
                        }
                        // Oversized frame count & oversized dimensions
                        "/99.gif" => ("200 OK", (*over_frames_srv).clone()),
                        "/100.gif" => ("200 OK", (*over_dim_srv).clone()),
                        _ => ("404 Not Found", b"missing".to_vec()),
                    };

                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(&body);
                    let _ = stream.flush();
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let tmp = TempDir::new().unwrap();
    let anim_dir = tmp.path().join("animated");
    std::fs::create_dir_all(&anim_dir).unwrap();

    // Seed corrupt cached file for species 4 before starting pool
    let corrupt_path = anim_dir.join("4_0.gif");
    let corrupt_bytes = b"GIF89a-definitely-corrupt-payload".to_vec();
    std::fs::write(&corrupt_path, &corrupt_bytes).unwrap();

    let wakeups = Arc::new(AtomicUsize::new(0));
    let wake_c = wakeups.clone();
    let mut pool = AnimatedGifPool::new(
        GifPoolConfig {
            animated_dir: anim_dir.clone(),
            sprite_style: crate::config::SpriteStyle::TwoD,
            base_urls: vec![format!("http://{addr}")],
            showdown_2d_base_urls: vec![],
            showdown_3d_base_urls: vec![],
            pokeapi_3d_base_urls: vec![],
            species_slugs: Arc::new(HashMap::new()),
            worker_count: 2,
            max_pending_requests: 16,
            max_result_entries: 8,
            max_result_bytes: 512 * 1024,
            request_timeout: Duration::from_secs(2),
            base_retry_cooldown: Duration::from_millis(250),
            max_retry_cooldown: Duration::from_millis(600),
            decode_limits: strict_limits,
            adaptive_source_limits: None,
        },
        Some(Arc::new(move || {
            wake_c.fetch_add(1, Ordering::Relaxed);
        })),
    );

    // Helper to wait for a key state predicate
    let wait_until = |timeout: Duration, pred: &dyn Fn() -> bool| {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if pred() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    };

    // A. Duplicate request coalescing (10 rapid requests -> 1 HTTP hit)
    for _ in 0..10 {
        pool.request((1, false));
    }
    assert!(wait_until(Duration::from_secs(3), &|| {
        matches!(pool.key_state((1, false)), Some(GifKeyState::Ready { .. }))
    }));
    assert_eq!(hits.lock().unwrap().get("/1.gif").copied().unwrap_or(0), 1);
    assert!(!pool.request((1, false)));
    let drained_1 = pool.drain_results(4);
    assert_eq!(drained_1.len(), 1);
    assert_eq!(drained_1[0].key, (1, false));
    assert!(wakeups.load(Ordering::Relaxed) >= 1);

    // B. Two failed responses, cooldown enforcement, then success on 3rd attempt
    assert!(pool.request((25, false)));
    assert!(wait_until(Duration::from_secs(3), &|| {
        matches!(
            pool.key_state((25, false)),
            Some(GifKeyState::RetryAfter { failures: 1, .. })
        )
    }));
    // Request during cooldown must NOT re-queue
    assert!(!pool.request((25, false)));
    // Wait for first cooldown (~250ms) and retry -> 2nd failure
    std::thread::sleep(Duration::from_millis(280));
    assert!(pool.request((25, false)));
    assert!(wait_until(Duration::from_secs(3), &|| {
        matches!(
            pool.key_state((25, false)),
            Some(GifKeyState::RetryAfter { failures: 2, .. })
        )
    }));
    // Wait for backed-off second cooldown (~500ms) and retry -> 3rd attempt succeeds!
    std::thread::sleep(Duration::from_millis(540));
    assert!(pool.request((25, false)));
    assert!(wait_until(Duration::from_secs(3), &|| {
        matches!(pool.key_state((25, false)), Some(GifKeyState::Ready { .. }))
    }));
    assert_eq!(hits.lock().unwrap().get("/25.gif").copied().unwrap_or(0), 3);
    assert!(anim_dir.join("25_0.gif").exists());
    let _ = pool.drain_results(8);

    // C. Cache deletion recovery: remove cached file, simulate GPU eviction, re-request
    std::fs::remove_file(anim_dir.join("25_0.gif")).unwrap();
    pool.mark_evicted((25, false));
    assert!(pool.request((25, false)));
    assert!(wait_until(Duration::from_secs(3), &|| {
        matches!(pool.key_state((25, false)), Some(GifKeyState::Ready { .. }))
    }));
    assert!(anim_dir.join("25_0.gif").exists());
    assert_eq!(hits.lock().unwrap().get("/25.gif").copied().unwrap_or(0), 4);
    let _ = pool.drain_results(8);

    // D. Corrupt disk cache must NOT be deleted when replacement fetch fails,
    //    and MUST be atomically replaced once a valid fetch succeeds.
    assert!(pool.request((4, false)));
    assert!(wait_until(Duration::from_secs(3), &|| {
        matches!(
            pool.key_state((4, false)),
            Some(GifKeyState::RetryAfter { failures: 1, .. })
        )
    }));
    assert_eq!(
        std::fs::read(&corrupt_path).unwrap(),
        corrupt_bytes,
        "corrupt cached file must not be deleted before a valid fetch succeeds"
    );

    allow_corrupt_replace.store(true, Ordering::Release);
    std::thread::sleep(Duration::from_millis(280));
    assert!(pool.request((4, false)));
    assert!(wait_until(Duration::from_secs(3), &|| {
        matches!(pool.key_state((4, false)), Some(GifKeyState::Ready { .. }))
    }));
    assert_eq!(
        std::fs::read(&corrupt_path).unwrap(),
        *valid_gif,
        "corrupt cached file must be atomically replaced after valid fetch"
    );
    let _ = pool.drain_results(8);

    // E. Oversized frames and oversized dimensions rejected before commit (never written to disk)
    assert!(pool.request((99, false)));
    assert!(pool.request((100, false)));
    assert!(wait_until(Duration::from_secs(3), &|| {
        matches!(
            pool.key_state((99, false)),
            Some(GifKeyState::RetryAfter { .. })
        ) && matches!(
            pool.key_state((100, false)),
            Some(GifKeyState::RetryAfter { .. })
        )
    }));
    assert!(!anim_dir.join("99_0.gif").exists());
    assert!(!anim_dir.join("100_0.gif").exists());

    // F. Pack reset epoch bump discards stale results
    pool.bump_epoch(2);
    assert!(pool.drain_results(8).is_empty());

    // G. Clean shutdown joins all workers and leaves 0 active workers
    pool.shutdown();
    assert_eq!(pool.metrics().active_workers, 0);
    assert!(pool.metrics().peak_workers <= 2);

    stop.store(true, Ordering::Relaxed);
    let _ = srv_handle.join();
}

#[cfg(feature = "desktop")]
#[test]
fn issue_6_browse_150_animated_sprites_budget_pinning_and_frame_times() {
    use crate::gui::textures::{
        AnimatedGifPool, AnimatedTextureCache, GifDecodeLimits, GifPoolConfig,
    };
    use std::time::{Duration, Instant};

    let tmp = TempDir::new().unwrap();
    let anim_dir = tmp.path().join("animated");
    std::fs::create_dir_all(&anim_dir).unwrap();

    // Pre-seed 150 distinct valid 4-frame 32x32 GIFs (trimmed 30x30 * 4 * 4 = 14,400 bytes each -> 150 = ~2.1 MiB)
    let gif_bytes = build_synthetic_gif(32, 32, &[80, 90, 100, 110]);
    for id in 1..=150u16 {
        std::fs::write(anim_dir.join(format!("{id}_0.gif")), &gif_bytes).unwrap();
    }

    let max_result_bytes = 256 * 1024;
    let max_gpu_bytes = 256 * 1024; // Tight budget (~17 sprites max) so 150 sprites forces heavy LRU eviction!
    let mut pool = AnimatedGifPool::new(
        GifPoolConfig {
            animated_dir: anim_dir,
            sprite_style: crate::config::SpriteStyle::TwoD,
            base_urls: vec![],
            showdown_2d_base_urls: vec![],
            showdown_3d_base_urls: vec![],
            pokeapi_3d_base_urls: vec![],
            species_slugs: std::sync::Arc::new(HashMap::new()),
            worker_count: 2,
            max_pending_requests: 32,
            max_result_entries: 16,
            max_result_bytes,
            request_timeout: Duration::from_secs(2),
            base_retry_cooldown: Duration::from_millis(50),
            max_retry_cooldown: Duration::from_millis(200),
            decode_limits: GifDecodeLimits::default(),
            adaptive_source_limits: None,
        },
        None,
    );

    let mut cache: AnimatedTextureCache<u64> = AnimatedTextureCache::new(max_gpu_bytes, 16);
    let partner = (25u16, false);
    let ceremony_from = (1u16, false);
    cache.set_pinned([partner, ceremony_from]);

    let mut next_tex_id = 1u64;
    let mut frame_times_us = Vec::new();
    let mut completed_count = 0usize;

    // 1. Load pinned partner & ceremony species first
    pool.request(partner);
    pool.request(ceremony_from);
    let wait_start = Instant::now();
    while (!cache.contains(partner) || !cache.contains(ceremony_from))
        && wait_start.elapsed() < Duration::from_secs(5)
    {
        for res in pool.drain_results(8) {
            cache.enqueue_decoded(res);
        }
        let evicted = cache.pump_uploads(|_, _, _, _, _| {
            let id = next_tex_id;
            next_tex_id += 1;
            id
        });
        for k in evicted {
            pool.mark_evicted(k);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(cache.contains(partner));
    assert!(cache.contains(ceremony_from));

    // 2. Browse 150 distinct animated entries across simulated UI frames
    for batch_start in (1..=150u16).step_by(10) {
        let batch_end = (batch_start + 9).min(150);
        for id in batch_start..=batch_end {
            let key = (id, false);
            if cache.get_mut_touch(key).is_none() {
                pool.request(key);
            }
        }
        // Pump several UI frames while workers decode this batch
        for _ in 0..25 {
            let tick_start = Instant::now();
            for res in pool.drain_results(8) {
                completed_count += 1;
                cache.enqueue_decoded(res);
            }
            let evicted = cache.pump_uploads(|_, _, _, _, _| {
                let id = next_tex_id;
                next_tex_id += 1;
                id
            });
            for k in evicted {
                pool.mark_evicted(k);
            }
            frame_times_us.push(tick_start.elapsed().as_micros() as u64);

            assert!(
                cache.live_bytes() <= max_gpu_bytes,
                "GPU cache exceeded byte budget: {} > {}",
                cache.live_bytes(),
                max_gpu_bytes
            );
            assert!(
                cache.contains(partner),
                "pinned active partner must NEVER be evicted during browsing"
            );
            assert!(
                cache.contains(ceremony_from),
                "pinned ceremony species must NEVER be evicted during browsing"
            );
            if pool.metrics().pending_requests == 0
                && pool.metrics().active_workers == 0
                && !cache.has_pending_uploads()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    // 3. Return to partner and confirm instant cache hit + valid frame delay calculation
    let partner_entry = cache
        .get_mut_touch(partner)
        .expect("partner must still be hot in GPU cache after browsing 150 entries");
    assert_eq!(partner_entry.frames.len(), 4);
    assert_eq!(partner_entry.ms_until_next_frame(0), Some(80));
    assert_eq!(partner_entry.ms_until_next_frame(50), Some(30));
    assert_eq!(partner_entry.ms_until_next_frame(80), Some(90));

    let metrics = pool.metrics();
    assert!(metrics.peak_workers <= 2);
    assert!(metrics.peak_queued_result_bytes <= max_result_bytes + 32 * 1024);
    assert!(cache.peak_live_bytes() <= max_gpu_bytes);
    assert!(cache.evictions() > 50, "expected LRU evictions across 150 sprites");
    assert!(completed_count >= 100);

    frame_times_us.sort_unstable();
    let p95_idx = ((frame_times_us.len() as f64) * 0.95) as usize;
    let p95_us = frame_times_us[p95_idx.min(frame_times_us.len() - 1)];
    assert!(
        p95_us < 16_000,
        "UI frame upload p95 exceeded 16ms budget: {p95_us}us"
    );

    pool.shutdown();
}

#[cfg(feature = "desktop")]
#[test]
fn issue_6_event_driven_repaint_schedule_hidden_static_animated_and_deadlines() {
    use crate::gui::textures::AnimatedEntry;
    use crate::gui::{
        DB_POLL_HIDDEN_INTERVAL, DB_POLL_VISIBLE_INTERVAL, RepaintScheduleInput,
        compute_next_repaint_delay,
    };
    use crate::signals::CompanionMood;
    use std::time::{Duration, Instant};

    let t0 = Instant::now();

    // Helper simulating 60 seconds of event-driven repaints
    let simulate_60s = |pet_visible: bool, anim: Option<&AnimatedEntry<u8>>| -> u64 {
        let mut now = t0;
        let end = t0 + Duration::from_secs(60);
        let db_interval = if pet_visible {
            DB_POLL_VISIBLE_INTERVAL
        } else {
            DB_POLL_HIDDEN_INTERVAL
        };
        let mut last_db_poll = t0;
        let mut wakeups = 0u64;

        while now < end {
            wakeups += 1;
            if now.duration_since(last_db_poll) >= db_interval {
                last_db_poll = now;
            }
            let elapsed_ms = now.duration_since(t0).as_millis() as u64;
            let next_gif_frame_ms = if pet_visible {
                anim.and_then(|a| a.ms_until_next_frame(elapsed_ms))
            } else {
                None
            };
            let input = RepaintScheduleInput {
                now,
                pet_visible,
                hub_open: false,
                is_dragging: false,
                gentle_roam_active: false,
                has_ceremony: false,
                has_catch_anim: false,
                has_hearts: false,
                has_pack_job: false,
                has_pending_gif_uploads: false,
                next_gif_frame_ms,
                mood: CompanionMood::Idle,
                partner_is_shiny: false,
                has_ready_evolutions: false,
                hover_active_until: None,
                toast_expires_at: None,
                celebrating_until: None,
                cli_thinking_until: None,
                running_session_expires_at: None,
                napping_at: None,
                wild_next_second_ms: None,
                catch_settled_until: None,
                pos_save_at: None,
                next_db_poll_at: last_db_poll + db_interval,
                elapsed_ms,
            };
            let delay = compute_next_repaint_delay(&input);
            now += delay;
        }
        wakeups
    };

    let sample_anim = AnimatedEntry {
        frames: vec![1, 2, 3],
        delays_ms: vec![80, 100, 120],
        total_ms: 300,
        width: 32,
        height: 32,
        rgba_bytes: 3 * 32 * 32 * 4,
        visual_center_x: 0.5,
        resting_top_ratio: 0.0,
        resting_bottom_ratio: 1.0,
        footprint: crate::sprites::SpriteFootprint::default(),
        last_used_tick: 1,
    };

    let hidden_wakeups = simulate_60s(false, None);
    let static_wakeups = simulate_60s(true, None);
    let animated_wakeups = simulate_60s(true, Some(&sample_anim));
    let legacy_33ms_wakeups = 60_000 / 33; // 1818 wakeups previously for EVERY visible pet

    assert!(
        (115..=125).contains(&hidden_wakeups),
        "expected ~120 hidden wakeups in 60s, got {hidden_wakeups}"
    );
    assert!(
        (235..=245).contains(&static_wakeups),
        "expected ~240 static visible wakeups in 60s, got {static_wakeups}"
    );
    assert!(
        (750..=850).contains(&animated_wakeups),
        "expected ~800 animated wakeups in 60s (600 GIF frames + 200 non-overlapping 250ms DB polls), got {animated_wakeups}"
    );
    assert!(hidden_wakeups < static_wakeups);
    assert!(static_wakeups < animated_wakeups);
    assert!(animated_wakeups * 2 < legacy_33ms_wakeups);

    // Verify exact deadline responsiveness (hover, toast, wild countdown, DB sync, ceremony, uploads)
    let base = RepaintScheduleInput {
        now: t0,
        pet_visible: true,
        hub_open: false,
        is_dragging: false,
        gentle_roam_active: false,
        has_ceremony: false,
        has_catch_anim: false,
        has_hearts: false,
        has_pack_job: false,
        has_pending_gif_uploads: false,
        next_gif_frame_ms: None,
        mood: CompanionMood::Idle,
        partner_is_shiny: false,
        has_ready_evolutions: false,
        hover_active_until: None,
        toast_expires_at: None,
        celebrating_until: None,
        cli_thinking_until: None,
        running_session_expires_at: None,
        napping_at: None,
        wild_next_second_ms: None,
        catch_settled_until: None,
        pos_save_at: None,
        next_db_poll_at: t0 + Duration::from_millis(250),
        elapsed_ms: 0,
    };

    let mut hover_in = base.clone();
    hover_in.hover_active_until = Some(t0 + Duration::from_millis(90));
    assert_eq!(compute_next_repaint_delay(&hover_in), Duration::from_millis(90));

    let mut toast_in = base.clone();
    toast_in.toast_expires_at = Some(t0 + Duration::from_millis(75));
    assert_eq!(compute_next_repaint_delay(&toast_in), Duration::from_millis(75));

    let mut wild_in = base.clone();
    wild_in.wild_next_second_ms = Some(120);
    assert_eq!(compute_next_repaint_delay(&wild_in), Duration::from_millis(120));

    let mut db_in = base.clone();
    db_in.next_db_poll_at = t0 + Duration::from_millis(60);
    assert_eq!(compute_next_repaint_delay(&db_in), Duration::from_millis(60));

    let mut upload_in = base.clone();
    upload_in.has_pending_gif_uploads = true;
    assert_eq!(compute_next_repaint_delay(&upload_in), Duration::from_millis(16));

    let mut roam_in = base;
    roam_in.gentle_roam_active = true;
    assert_eq!(compute_next_repaint_delay(&roam_in), Duration::from_millis(33));
}

#[cfg(feature = "desktop")]
#[test]
fn multi_tick_gif_upload_completes_without_requeue_livelock() {
    use crate::gui::textures::{
        AnimatedGifPool, AnimatedTextureCache, GifDecodeLimits, GifPoolConfig,
    };

    let tmp = TempDir::new().unwrap();
    let anim_dir = tmp.path().join("animated");
    std::fs::create_dir_all(&anim_dir).unwrap();

    // Build a 48-frame GIF (> DEFAULT_UPLOAD_FRAMES_PER_TICK = 16, requiring 3 upload ticks)
    let mut gif_bytes = Vec::new();
    {
        use image::codecs::gif::GifEncoder;
        use image::{Delay, Frame, Rgba, RgbaImage};
        let mut enc = GifEncoder::new(&mut gif_bytes);
        for i in 0..48u8 {
            let img = RgbaImage::from_pixel(8, 8, Rgba([i.wrapping_mul(5), 120, 200, 255]));
            enc.encode_frame(Frame::from_parts(
                img,
                0,
                0,
                Delay::from_numer_denom_ms(60, 1),
            ))
            .unwrap();
        }
    }
    std::fs::write(anim_dir.join("32_0.gif"), &gif_bytes).unwrap();

    let mut pool = AnimatedGifPool::new(
        GifPoolConfig {
            animated_dir: anim_dir,
            sprite_style: crate::config::SpriteStyle::TwoD,
            base_urls: vec![],
            showdown_2d_base_urls: vec![],
            showdown_3d_base_urls: vec![],
            pokeapi_3d_base_urls: vec![],
            species_slugs: std::sync::Arc::new(HashMap::new()),
            worker_count: 1,
            max_pending_requests: 8,
            max_result_entries: 4,
            max_result_bytes: 2 * 1024 * 1024,
            request_timeout: Duration::from_secs(2),
            base_retry_cooldown: Duration::from_millis(50),
            max_retry_cooldown: Duration::from_millis(200),
            decode_limits: GifDecodeLimits::default(),
            adaptive_source_limits: None,
        },
        None,
    );
    let mut cache: AnimatedTextureCache<usize> = AnimatedTextureCache::new(1024 * 1024, 16);
    let key = (32u16, false);

    assert!(pool.request(key));

    // Simulate frame loop: drain results, pump 16 frames/tick, and re-request while not yet cached.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut uploaded_total = 0usize;
    let mut ticks_after_decode = 0usize;
    while !cache.contains(key) && Instant::now() < deadline {
        for decoded in pool.drain_results(4) {
            cache.enqueue_decoded(decoded);
        }
        if cache.has_pending_uploads() {
            ticks_after_decode += 1;
            let _ = cache.pump_uploads(|_, idx, _, _, _| {
                uploaded_total += 1;
                idx
            });
        }
        if !cache.contains(key) {
            // Must NOT re-queue once Ready or while pending upload!
            let _ = pool.request(key);
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(cache.contains(key), "48-frame GIF must finish uploading");
    assert_eq!(ticks_after_decode, 3, "48 frames at 16/tick should take 3 ticks");
    assert_eq!(uploaded_total, 48, "frames must not be re-uploaded or reset");
    assert_eq!(
        cache.get_mut_touch(key).unwrap().frames.len(),
        48
    );
    pool.shutdown();
}

#[test]
fn task_context_ticket_extraction_formats_false_positives_and_custom_regex() {
    use crate::signals::task_context::{
        extract_ticket, extract_ticket_from_branch, is_valid_custom_ticket_pattern,
    };

    // Standard tracker formats
    assert_eq!(
        extract_ticket("working on PROJ-123 fix oauth token", None).as_deref(),
        Some("PROJ-123")
    );
    assert_eq!(
        extract_ticket("investigate ab#9876 timeout", None).as_deref(),
        Some("AB#9876")
    );
    assert_eq!(
        extract_ticket("fix sc-4321 crash on macOS", None).as_deref(),
        Some("sc-4321")
    );
    assert_eq!(
        extract_ticket("review PR #45 comments", None).as_deref(),
        Some("PR #45")
    );
    assert_eq!(
        extract_ticket("fixes #128 retry logic", None).as_deref(),
        Some("#128")
    );
    assert_eq!(
        extract_ticket("check GH-77 regression", None).as_deref(),
        Some("GH-77")
    );

    // Git branch names (case-insensitive normalization)
    assert_eq!(
        extract_ticket_from_branch("feat/proj-123-fix-oauth", None).as_deref(),
        Some("PROJ-123")
    );
    assert_eq!(
        extract_ticket_from_branch("fix/issue-42-login", None).as_deref(),
        Some("#42")
    );
    assert_eq!(
        extract_ticket_from_branch("feat/pr-89-refactor", None).as_deref(),
        Some("PR #89")
    );
    assert_eq!(extract_ticket_from_branch("main", None), None);
    assert_eq!(extract_ticket_from_branch("feat/123-no-prefix", None), None);

    // False positives rejected (encodings, crypto, HTTP, models, CSS hex, line anchors, bare #1)
    assert_eq!(
        extract_ticket(
            "Use UTF-8 with SHA-256 over HTTP-2 on GPT-4 with color #fff, #123abc, line #L10, and step #1",
            None
        ),
        None
    );

    // Custom regex patterns
    assert!(is_valid_custom_ticket_pattern("OPS-[0-9]{3,6}"));
    assert!(is_valid_custom_ticket_pattern("(?i)case-\\d+"));
    assert!(!is_valid_custom_ticket_pattern("[unclosed"));
    assert_eq!(
        extract_ticket("deploy OPS-4021 tonight", Some("OPS-[0-9]{3,6}")).as_deref(),
        Some("OPS-4021")
    );
    assert_eq!(
        extract_ticket("reopen Case-99 soon", Some("(?i)case-\\d+")).as_deref(),
        Some("Case-99")
    );
}

#[test]
fn task_context_topic_extraction_secret_redaction_and_trivial_prompt_retention() {
    use crate::signals::task_context::{
        SessionTaskTracker, TaskPhase, TaskUpdate, extract_ticket, extract_topic, redact_secrets,
        unwrap_user_prompt,
    };
    use std::time::{Duration, Instant};

    // Antigravity XML + slash command unwrapping & deduplicating ticket from topic
    let raw = "<USER_REQUEST>\n/grill-me please work on PROJ-123: fix OAuth token refresh\n</USER_REQUEST>\n<ADDITIONAL_METADATA>ignored</ADDITIONAL_METADATA>";
    let unwrapped = unwrap_user_prompt(raw);
    let ticket = extract_ticket(&unwrapped, None);
    let topic = extract_topic(&unwrapped, ticket.as_deref());
    assert_eq!(ticket.as_deref(), Some("PROJ-123"));
    assert_eq!(topic.as_deref(), Some("work fix OAuth token refresh"));

    // Secret redaction removes API keys, passwords, Bearer tokens, and JWTs
    let secret_str = "PROJ-55 debug sk-ant-api03-1234567890abcdef password=mySuperSecret99 Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxIn0.sig";
    let redacted = redact_secrets(secret_str);
    assert!(!redacted.contains("sk-ant-api03"));
    assert!(!redacted.contains("mySuperSecret99"));
    assert!(!redacted.contains("eyJhbGci"));
    assert!(redacted.contains("PROJ-55"));

    // Trivial acknowledgements do not clobber active ticket/topic
    assert_eq!(extract_topic("yes", None), None);
    assert_eq!(extract_topic("implement please", None), None);
    assert_eq!(extract_topic("continue", None), None);

    let t0 = Instant::now();
    let mut tracker = SessionTaskTracker::default();
    let (ctx1, speak1) = tracker.observe(
        &TaskUpdate {
            provider: "claude_code".to_string(),
            session_key: Some("claude:s1".to_string()),
            phase: TaskPhase::Starting,
            ticket: Some("PROJ-123".to_string()),
            topic: Some("fix OAuth token refresh".to_string()),
            action: None,
            snag: None,
            commit_subject: None,
            cwd_hint: None,
        },
        t0,
    );
    assert!(speak1);
    assert_eq!(ctx1.ticket.as_deref(), Some("PROJ-123"));

    // Follow-up trivial "implement please" emits ticket=None, topic=None -> retains PROJ-123!
    let (ctx2, speak2) = tracker.observe(
        &TaskUpdate {
            provider: "claude_code".to_string(),
            session_key: Some("claude:s1".to_string()),
            phase: TaskPhase::Starting,
            ticket: None,
            topic: None,
            action: None,
            snag: None,
            commit_subject: None,
            cwd_hint: None,
        },
        t0 + Duration::from_secs(10),
    );
    assert!(!speak2);
    assert_eq!(ctx2.ticket.as_deref(), Some("PROJ-123"));
    assert_eq!(ctx2.topic.as_deref(), Some("fix OAuth token refresh"));
}

#[test]
fn session_task_tracker_precedence_doing_cooldown_git_branch_and_multi_session() {
    use crate::pet::speech::{SpeechTone, TaskSpeechEvent, pick_task_speech};
    use crate::signals::task_context::{
        PinnedTask, SessionTaskTracker, TaskPhase, TaskUpdate, ToolAction, ToolCategory,
        read_git_repo_and_branch,
    };
    use std::time::{Duration, Instant};

    // Real filesystem `.git/HEAD` resolution (zero subprocesses)
    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("my-service");
    let nested_dir = repo_dir.join("src").join("auth");
    std::fs::create_dir_all(repo_dir.join(".git")).unwrap();
    std::fs::create_dir_all(&nested_dir).unwrap();
    std::fs::write(
        repo_dir.join(".git").join("HEAD"),
        "ref: refs/heads/feat/ENG-77-auth-fix\n",
    )
    .unwrap();

    let (repo_name, branch_name) = read_git_repo_and_branch(&nested_dir);
    assert_eq!(repo_name.as_deref(), Some("my-service"));
    assert_eq!(branch_name.as_deref(), Some("feat/ENG-77-auth-fix"));

    let t0 = Instant::now();
    let mut tracker = SessionTaskTracker::default();

    // 1. Only git branch available -> resolves ENG-77
    let (ctx_branch, _) = tracker.observe(
        &TaskUpdate {
            provider: "claude_code".to_string(),
            session_key: Some("claude:a".to_string()),
            phase: TaskPhase::Doing,
            ticket: None,
            topic: None,
            action: Some(ToolAction {
                category: ToolCategory::Reading,
                target: Some("auth.rs".to_string()),
            }),
            snag: None,
            commit_subject: None,
            cwd_hint: Some(nested_dir.clone()),
        },
        t0,
    );
    assert_eq!(ctx_branch.ticket.as_deref(), Some("ENG-77"));
    assert_eq!(ctx_branch.repo_name.as_deref(), Some("my-service"));

    // 2. Prompt ticket overrides git branch ticket (PROJ-123 > ENG-77)
    let (ctx_prompt, speak_start) = tracker.observe(
        &TaskUpdate {
            provider: "claude_code".to_string(),
            session_key: Some("claude:a".to_string()),
            phase: TaskPhase::Starting,
            ticket: Some("PROJ-123".to_string()),
            topic: Some("fix login".to_string()),
            action: None,
            snag: None,
            commit_subject: None,
            cwd_hint: Some(nested_dir.clone()),
        },
        t0 + Duration::from_secs(1),
    );
    assert!(speak_start);
    assert_eq!(ctx_prompt.ticket.as_deref(), Some("PROJ-123"));

    // 3. Doing step immediately after Starting (<4s grace) does NOT clobber Starting bubble
    let (_, speak_too_soon) = tracker.observe(
        &TaskUpdate {
            provider: "claude_code".to_string(),
            session_key: Some("claude:a".to_string()),
            phase: TaskPhase::Doing,
            ticket: None,
            topic: None,
            action: Some(ToolAction {
                category: ToolCategory::Editing,
                target: Some("auth.rs".to_string()),
            }),
            snag: None,
            commit_subject: None,
            cwd_hint: None,
        },
        t0 + Duration::from_secs(2),
    );
    assert!(!speak_too_soon);

    // 4. After grace (>=4s), Editing(auth.rs) speaks; repeating identical step does NOT speak;
    //    switching to Testing within 10s cooldown waits, then speaks after 10s!
    let edit_upd = TaskUpdate {
        provider: "claude_code".to_string(),
        session_key: Some("claude:a".to_string()),
        phase: TaskPhase::Doing,
        ticket: None,
        topic: None,
        action: Some(ToolAction {
            category: ToolCategory::Editing,
            target: Some("auth.rs".to_string()),
        }),
        snag: None,
        commit_subject: None,
        cwd_hint: None,
    };
    assert!(tracker.observe(&edit_upd, t0 + Duration::from_secs(6)).1);

    let test_upd = TaskUpdate {
        action: Some(ToolAction {
            category: ToolCategory::Testing,
            target: Some("cargo test".to_string()),
        }),
        ..edit_upd.clone()
    };
    // Within 10s cooldown from t0+6s -> held; after 10s cooldown -> speaks; repeating same step -> silent
    assert!(!tracker.observe(&test_upd, t0 + Duration::from_secs(11)).1);
    assert!(tracker.observe(&test_upd, t0 + Duration::from_secs(17)).1);
    assert!(!tracker.observe(&test_upd, t0 + Duration::from_secs(30)).1);

    // 5. HitSnag speaks immediately even during Doing cooldown
    let (snag_ctx, speak_snag) = tracker.observe(
        &TaskUpdate {
            provider: "claude_code".to_string(),
            session_key: Some("claude:a".to_string()),
            phase: TaskPhase::HitSnag,
            ticket: None,
            topic: None,
            action: None,
            snag: Some("tests failed".to_string()),
            commit_subject: None,
            cwd_hint: None,
        },
        t0 + Duration::from_secs(18),
    );
    assert!(speak_snag);
    let (snag_line, snag_tone) = pick_task_speech(
        TaskSpeechEvent::HitSnag { ctx: &snag_ctx },
        &[crate::data::species::PokemonType::Fire],
        0,
    );
    assert_eq!(snag_tone, SpeechTone::Snag);
    assert!(snag_line.contains("PROJ-123") && snag_line.contains("tests failed"));

    // 6. Manual pin overrides prompt & branch tickets; clearing restores prompt ticket
    tracker.set_pinned_task(PinnedTask::from_input("PIN-999 hotfix deploy", None, 100));
    let ctx_pinned = tracker.context_for_provider(
        "claude_code",
        Some("claude:a"),
        TaskPhase::Finished,
        t0 + Duration::from_secs(19),
    );
    assert_eq!(ctx_pinned.ticket.as_deref(), Some("PIN-999"));
    assert_eq!(ctx_pinned.topic.as_deref(), Some("hotfix deploy"));
    tracker.set_pinned_task(None);

    // 7. Second concurrent session triggers `multi_session = true` with `[Agy]` / `[Claude]` tags
    let (ctx_b, speak_b) = tracker.observe(
        &TaskUpdate {
            provider: "antigravity".to_string(),
            session_key: Some("agy:b".to_string()),
            phase: TaskPhase::Starting,
            ticket: Some("PROJ-456".to_string()),
            topic: Some("refactor UI".to_string()),
            action: None,
            snag: None,
            commit_subject: None,
            cwd_hint: None,
        },
        t0 + Duration::from_secs(20),
    );
    assert!(speak_b);
    assert!(ctx_b.multi_session);
    assert_eq!(ctx_b.ticket.as_deref(), Some("PROJ-456"));
    let (line_b, _) = pick_task_speech(
        TaskSpeechEvent::Starting { ctx: &ctx_b },
        &[crate::data::species::PokemonType::Electric],
        0,
    );
    assert!(line_b.starts_with("[Agy] ") && line_b.contains("PROJ-456"));

    // Session A retains its own PROJ-123 independently
    let ctx_a_after = tracker.context_for_provider(
        "claude_code",
        Some("claude:a"),
        TaskPhase::Finished,
        t0 + Duration::from_secs(21),
    );
    assert!(ctx_a_after.multi_session);
    assert_eq!(ctx_a_after.ticket.as_deref(), Some("PROJ-123"));
    let (line_a, _) = pick_task_speech(
        TaskSpeechEvent::Finished {
            ctx: &ctx_a_after,
            exp: 28,
            coins: 40,
        },
        &[crate::data::species::PokemonType::Fire],
        0,
    );
    assert!(line_a.starts_with("[Claude] ") && line_a.contains("PROJ-123"));
}

#[test]
fn log_parsers_extract_all_five_task_states_across_claude_codex_agy_and_gemini() {
    use crate::signals::adapters::parse_log_line_details;
    use crate::signals::log_tail::ProviderLogTracker;
    use crate::signals::task_context::{TaskPhase, ToolCategory};
    use std::time::{Duration, Instant};

    // 1. Claude Code: Starting -> Doing(Edit) -> HitSnag(tool_result is_error) -> Finished
    let c_start = parse_log_line_details(
        "claude",
        "claude_code",
        Some("s1".into()),
        r#"{"type":"user","cwd":"/tmp/app","message":{"role":"user","content":"Fix PROJ-101 login crash"}}"#,
        None,
    );
    assert!(c_start.signal.is_none());
    let u = c_start.task_update.unwrap();
    assert_eq!(u.phase, TaskPhase::Starting);
    assert_eq!(u.ticket.as_deref(), Some("PROJ-101"));

    let c_edit = parse_log_line_details(
        "claude",
        "claude_code",
        Some("s1".into()),
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"/tmp/app/src/auth.rs"}}]}}"#,
        None,
    );
    assert_eq!(c_edit.signal.map(|(k, _)| k), Some(TaskSignalKind::ToolBurst));
    let act = c_edit.task_update.unwrap().action.unwrap();
    assert_eq!(act.category, ToolCategory::Editing);
    assert_eq!(act.target.as_deref(), Some("auth.rs"));

    let c_snag = parse_log_line_details(
        "claude",
        "claude_code",
        Some("s1".into()),
        r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","is_error":true,"content":"test result: FAILED. 1 passed; 1 failed"}]}}"#,
        None,
    );
    assert!(c_snag.signal.is_none());
    let u_snag = c_snag.task_update.unwrap();
    assert_eq!(u_snag.phase, TaskPhase::HitSnag);
    assert_eq!(u_snag.snag.as_deref(), Some("tests failed"));

    let c_done = parse_log_line_details(
        "claude",
        "claude_code",
        Some("s1".into()),
        r#"{"type":"assistant","message":{"stop_reason":"end_turn"}}"#,
        None,
    );
    assert_eq!(c_done.signal.map(|(k, _)| k), Some(TaskSignalKind::AiTurn));
    assert_eq!(c_done.task_update.unwrap().phase, TaskPhase::Finished);

    // 2. Codex: Starting -> Doing(cargo test) -> HitSnag(nonzero exit) -> Finished
    let x_start = parse_log_line_details(
        "codex",
        "codex",
        Some("x1".into()),
        r#"{"type":"event_msg","payload":{"type":"user_message","message":"Implement ENG-202 webhook retries"}}"#,
        None,
    );
    assert_eq!(x_start.task_update.as_ref().unwrap().phase, TaskPhase::Starting);
    assert_eq!(x_start.task_update.unwrap().ticket.as_deref(), Some("ENG-202"));

    let x_tool = parse_log_line_details(
        "codex",
        "codex",
        Some("x1".into()),
        r#"{"type":"function_call","name":"shell","arguments":"{\"command\":\"cargo test\"}"}"#,
        None,
    );
    assert_eq!(x_tool.signal.map(|(k, _)| k), Some(TaskSignalKind::ToolBurst));
    let x_act = x_tool.task_update.unwrap().action.unwrap();
    assert_eq!(x_act.category, ToolCategory::Testing);
    assert_eq!(x_act.target.as_deref(), Some("cargo test"));

    let x_snag = parse_log_line_details(
        "codex",
        "codex",
        Some("x1".into()),
        r#"{"type":"function_call_output","output":"Process exited with code 101\nerror[E0308]: mismatched types"}"#,
        None,
    );
    let u_xsnag = x_snag.task_update.unwrap();
    assert_eq!(u_xsnag.phase, TaskPhase::HitSnag);
    assert_eq!(u_xsnag.snag.as_deref(), Some("build error"));

    // 3. Antigravity real `transcript.jsonl` schema: USER_INPUT -> PLANNER_RESPONSE(tool_calls) -> GENERIC(exit_code=1) -> PLANNER_RESPONSE(content)
    let a_start = parse_log_line_details(
        "agy",
        "antigravity",
        Some("a1".into()),
        r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>\nFix AGY-77 dialog rendering\n</USER_REQUEST>"}"#,
        None,
    );
    assert_eq!(a_start.task_update.as_ref().unwrap().phase, TaskPhase::Starting);
    assert_eq!(a_start.task_update.unwrap().ticket.as_deref(), Some("AGY-77"));

    let a_tool = parse_log_line_details(
        "agy",
        "antigravity",
        Some("a1".into()),
        r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","tool_calls":[{"name":"edit_file","args":{"Path":"/repo/src/speech.rs"}}]}"#,
        None,
    );
    assert_eq!(a_tool.signal.map(|(k, _)| k), Some(TaskSignalKind::ToolBurst));
    let a_act = a_tool.task_update.unwrap().action.unwrap();
    assert_eq!(a_act.category, ToolCategory::Editing);
    assert_eq!(a_act.target.as_deref(), Some("speech.rs"));

    let a_snag = parse_log_line_details(
        "agy",
        "antigravity",
        Some("a1".into()),
        r#"{"step_index":2,"source":"MODEL","type":"GENERIC","exit_code":1,"content":"could not compile `poke`"}"#,
        None,
    );
    assert_eq!(a_snag.task_update.as_ref().unwrap().phase, TaskPhase::HitSnag);
    assert_eq!(a_snag.task_update.unwrap().snag.as_deref(), Some("build error"));

    let a_done = parse_log_line_details(
        "agy",
        "antigravity",
        Some("a1".into()),
        r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","content":"All done!"}"#,
        None,
    );
    assert_eq!(a_done.signal.map(|(k, _)| k), Some(TaskSignalKind::AiTurn));
    assert_eq!(a_done.task_update.unwrap().phase, TaskPhase::Finished);

    // 4. Gemini whole-file JSON tracker emits Starting, Doing, and Finished with ticket
    let tmp = TempDir::new().unwrap();
    let chat = tmp.path().join("chat.json");
    std::fs::write(&chat, r#"{"messages":[]}"#).unwrap();
    let t0 = Instant::now();
    let mut g_tracker =
        ProviderLogTracker::new("gemini", "gemini", vec![tmp.path().to_path_buf()], t0);
    g_tracker.set_enabled(true);
    let _ = g_tracker.poll_with_tasks(t0, None);

    std::fs::write(
        &chat,
        r#"{"messages":[{"type":"user","content":"Work on GEM-55 caching"},{"type":"gemini","toolCalls":[{"name":"read_file","args":{"path":"/app/cache.rs"}}]}]}"#,
    )
    .unwrap();
    let (evs, upds) = g_tracker.poll_with_tasks(t0 + Duration::from_secs(2), None);
    assert!(upds.iter().any(|u| u.phase == TaskPhase::Starting && u.ticket.as_deref() == Some("GEM-55")));
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].kind, TaskSignalKind::AiTurn);
}

#[test]
fn task_aware_speech_five_states_all_18_types_honest_app_fallback_and_milestone_priority() {
    use crate::config::HudConfig;
    use crate::data::species::PokemonType;
    use crate::game::AwardResult;
    use crate::pet::speech::{SpeechTone, TaskSpeechEvent, moves_for_type, pick_task_speech};
    use crate::pet::speech_from_award_with_task;
    use crate::signals::task_context::{TaskContext, TaskPhase, ToolAction, ToolCategory};

    let ctx = TaskContext {
        provider: "claude_code".to_string(),
        session_key: Some("s1".to_string()),
        phase: TaskPhase::Doing,
        ticket: Some("PROJ-123".to_string()),
        topic: Some("fix OAuth".to_string()),
        action: Some(ToolAction {
            category: ToolCategory::Editing,
            target: Some("auth.rs".to_string()),
        }),
        snag: Some("tests failed".to_string()),
        commit_subject: Some("fix OAuth refresh".to_string()),
        repo_name: Some("poke-cli-wrapper".to_string()),
        app_name: "Claude Code".to_string(),
        multi_session: false,
    };

    for ty in PokemonType::ALL {
        let pool = moves_for_type(ty);
        let (s_start, _) = pick_task_speech(TaskSpeechEvent::Starting { ctx: &ctx }, &[ty], 0);
        let (s_doing, _) = pick_task_speech(TaskSpeechEvent::Doing { ctx: &ctx }, &[ty], 0);
        let (s_snag, t_snag) = pick_task_speech(TaskSpeechEvent::HitSnag { ctx: &ctx }, &[ty], 0);
        let (s_done, t_done) = pick_task_speech(
            TaskSpeechEvent::Finished {
                ctx: &ctx,
                exp: 28,
                coins: 40,
            },
            &[ty],
            0,
        );
        let (s_commit, _) = pick_task_speech(
            TaskSpeechEvent::Committed {
                ctx: &ctx,
                exp: 90,
                coins: 150,
            },
            &[ty],
            0,
        );

        assert!(
            s_start.contains("PROJ-123") && pool.iter().any(|mv| s_start.contains(mv)),
            "Starting missing ticket or {ty:?} move: {s_start}"
        );
        assert!(
            s_doing.contains("PROJ-123")
                && s_doing.contains("auth.rs")
                && pool.iter().any(|mv| s_doing.contains(mv)),
            "Doing missing ticket/file or {ty:?} move: {s_doing}"
        );
        assert!(
            s_snag.contains("PROJ-123")
                && s_snag.contains("tests failed")
                && pool.iter().any(|mv| s_snag.contains(mv)),
            "HitSnag missing ticket/snag or {ty:?} move: {s_snag}"
        );
        assert_eq!(t_snag, SpeechTone::Snag);
        assert!(
            s_done.contains("PROJ-123")
                && s_done.contains("+28 XP")
                && pool.iter().any(|mv| s_done.contains(mv)),
            "Finished missing ticket/XP or {ty:?} move: {s_done}"
        );
        assert_eq!(t_done, SpeechTone::Done);
        assert!(
            s_commit.contains("PROJ-123")
                && s_commit.contains("fix OAuth refresh")
                && pool.iter().any(|mv| s_commit.contains(mv)),
            "Committed missing ticket/subject or {ty:?} move: {s_commit}"
        );
    }

    // Dual-type task speech (e.g. Charizard: Fire + Flying) draws moves from both types
    let fire_pool = moves_for_type(PokemonType::Fire);
    let flying_pool = moves_for_type(PokemonType::Flying);
    let mut saw_fire = false;
    let mut saw_flying = false;
    for seed in 0..40 {
        let (line, _) = pick_task_speech(
            TaskSpeechEvent::Starting { ctx: &ctx },
            &[PokemonType::Fire, PokemonType::Flying],
            seed,
        );
        if fire_pool.iter().any(|mv| line.contains(mv)) {
            saw_fire = true;
        }
        if flying_pool.iter().any(|mv| line.contains(mv)) {
            saw_flying = true;
        }
    }
    assert!(saw_fire && saw_flying, "expected both Fire and Flying moves for dual-type partner");

    // Honest active-app fallback when zero task/ticket/file context exists (e.g. Claude Desktop)
    let desk_ctx = TaskContext {
        provider: "claude_desktop".to_string(),
        session_key: None,
        phase: TaskPhase::Doing,
        ticket: None,
        topic: None,
        action: None,
        snag: None,
        commit_subject: None,
        repo_name: None,
        app_name: "Claude Desktop".to_string(),
        multi_session: false,
    };
    for seed in 0..9 {
        let (desk_start, _) = pick_task_speech(
            TaskSpeechEvent::Starting { ctx: &desk_ctx },
            &[PokemonType::Fire],
            seed,
        );
        let (desk_doing, _) = pick_task_speech(
            TaskSpeechEvent::Doing { ctx: &desk_ctx },
            &[PokemonType::Fire],
            seed,
        );
        let (desk_done, _) = pick_task_speech(
            TaskSpeechEvent::Finished {
                ctx: &desk_ctx,
                exp: 28,
                coins: 40,
            },
            &[PokemonType::Fire],
            seed,
        );
        assert!(desk_start.contains("in Claude Desktop") && !desk_start.contains("bug"));
        assert!(desk_doing.contains("in Claude Desktop") && !desk_doing.contains("bug"));
        assert!(
            desk_done.contains("in Claude Desktop")
                && !desk_done.contains("bug")
                && !desk_done.contains("KO'd Claude Desktop")
        );
    }

    // Rare game milestone (LevelUp) retains priority over routine task completion on the same tick
    let dex = Pokedex::load(&[1]).unwrap();
    let cfg = AppConfig::default();
    let lvl_res = AwardResult {
        partner_species_id: Some(4),
        exp_gained: 28,
        coins_gained: 40,
        old_level: 5,
        new_level: 6,
        leveled_up: true,
        ..Default::default()
    };
    let (toast, _, tone) = speech_from_award_with_task(
        &lvl_res,
        Some(TaskSignalKind::AiTurn),
        Some(&ctx),
        &[PokemonType::Fire],
        &dex,
        &cfg,
    );
    assert_eq!(tone, SpeechTone::Milestone);
    assert!(toast.unwrap().contains("LEVEL UP"));

    // Backward-compatible HudConfig deserialization defaults `task_aware_speech = true`
    let legacy: HudConfig = toml::from_str("pet_speech = true\n").unwrap();
    assert!(legacy.task_aware_speech);
    assert_eq!(legacy.custom_ticket_pattern, None);
}

#[test]
fn os_startup_plist_desktop_entry_and_windows_run_roundtrip() {
    use std::path::PathBuf;
    use crate::startup::{
        StartupTarget, disable_linux_startup_in, disable_macos_startup_in,
        enable_linux_startup_in, enable_macos_startup_in, format_windows_run_command,
        linux_autostart_path, linux_startup_status_in, macos_launch_agent_path,
        macos_startup_status_in, parse_macos_plist_command, render_macos_launch_agent_plist,
        resolve_startup_target_from,
    };

    // 1. Target resolution across install layouts
    let t_sibling = resolve_startup_target_from(
        Path::new("/Users/red/.cargo/bin/poke"),
        Some(Path::new("/Users/red/.cargo/bin/poke-gui")),
        true,
    )
    .unwrap();
    assert_eq!(t_sibling.program, PathBuf::from("/Users/red/.cargo/bin/poke-gui"));
    assert!(t_sibling.args.is_empty());

    let t_gui_self = resolve_startup_target_from(
        Path::new("/Users/red/.cargo/bin/poke-gui"),
        None,
        true,
    )
    .unwrap();
    assert_eq!(t_gui_self.program, PathBuf::from("/Users/red/.cargo/bin/poke-gui"));
    assert!(t_gui_self.args.is_empty());

    let t_bundle = resolve_startup_target_from(
        Path::new("/Applications/PokeCompanion.app/Contents/MacOS/poke"),
        None,
        true,
    )
    .unwrap();
    assert_eq!(
        t_bundle.program,
        PathBuf::from("/Applications/PokeCompanion.app/Contents/MacOS/poke")
    );
    assert_eq!(t_bundle.args, vec!["gui-internal"]);

    assert!(
        resolve_startup_target_from(Path::new("/usr/local/bin/poke"), None, false).is_err(),
        "CLI-only build without poke-gui sibling must refuse startup registration"
    );

    // 2. macOS LaunchAgent roundtrip with XML-sensitive characters in path
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    assert!(!macos_startup_status_in(home).enabled);

    let special_target = StartupTarget {
        program: PathBuf::from("/Users/Ash & Misty's/Apps/PokeCompanion.app/Contents/MacOS/poke"),
        args: vec!["gui-internal".to_string()],
    };
    let st = enable_macos_startup_in(home, &special_target).unwrap();
    assert!(st.enabled);
    assert_eq!(st.mechanism, "macOS LaunchAgent");
    let plist_path = macos_launch_agent_path(home);
    assert!(plist_path.is_file());
    let plist_raw = std::fs::read_to_string(&plist_path).unwrap();
    assert!(plist_raw.contains("<key>RunAtLoad</key>\n    <true/>"));
    assert!(plist_raw.contains("<key>KeepAlive</key>\n    <false/>"));
    assert!(plist_raw.contains("&amp;"));
    assert!(plist_raw.contains("&apos;"));
    assert_eq!(
        parse_macos_plist_command(&plist_raw).as_deref(),
        Some("/Users/Ash & Misty's/Apps/PokeCompanion.app/Contents/MacOS/poke gui-internal")
    );
    assert_eq!(
        render_macos_launch_agent_plist(&special_target),
        plist_raw
    );

    let disabled = disable_macos_startup_in(home).unwrap();
    assert!(!disabled.enabled);
    assert!(!plist_path.exists());
    // Idempotent disable
    assert!(!disable_macos_startup_in(home).unwrap().enabled);

    // 3. Linux XDG autostart roundtrip
    let linux_target = StartupTarget {
        program: PathBuf::from("/home/red/My Apps/poke-gui"),
        args: Vec::new(),
    };
    assert!(!linux_startup_status_in(home).enabled);
    let lst = enable_linux_startup_in(home, &linux_target).unwrap();
    assert!(lst.enabled);
    let desktop_raw = std::fs::read_to_string(linux_autostart_path(home)).unwrap();
    assert!(desktop_raw.contains("Exec=\"/home/red/My Apps/poke-gui\""));
    assert!(desktop_raw.contains("X-GNOME-Autostart-enabled=true"));
    assert!(!disable_linux_startup_in(home).unwrap().enabled);

    // 4. Windows Run command formatting
    let win_target = StartupTarget {
        program: PathBuf::from(r"C:\Users\Red\AppData\Local\Programs\PokeCompanion\poke-gui.exe"),
        args: Vec::new(),
    };
    assert_eq!(
        format_windows_run_command(&win_target),
        r#""C:\Users\Red\AppData\Local\Programs\PokeCompanion\poke-gui.exe""#
    );
    let win_unified = StartupTarget {
        program: PathBuf::from(r"C:\Program Files\Poke Companion\poke.exe"),
        args: vec!["gui-internal".to_string()],
    };
    assert_eq!(
        format_windows_run_command(&win_unified),
        r#""C:\Program Files\Poke Companion\poke.exe" gui-internal"#
    );
}

#[test]
fn unified_integrations_install_status_and_uninstall_across_agy_claude_codex_gemini() {
    use crate::signals::hooks::{
        agy_plugin_dir_in, detect_installed_providers_in, gemini_command_path_in,
        install_integrations_in, integration_status_in, is_agy_plugin_installed_in,
        is_skill_installed_in, render_agy_hooks_json_for_os, skill_path_in,
        uninstall_integrations_in,
    };

    let tmp = TempDir::new().unwrap();
    let home = tmp.path();

    // Only create Antigravity + Claude directories first to verify selective auto-detection
    std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(home.join(".claude/settings.json"), r#"{"theme":"dark"}"#).unwrap();

    let detected = detect_installed_providers_in(home);
    assert_eq!(detected, vec!["agy", "claude"]);

    install_integrations_in(home, None).unwrap();
    assert!(is_agy_plugin_installed_in(home));
    assert!(integration_status_in(home, "agy").is_complete());
    assert!(integration_status_in(home, "claude").is_complete());
    assert!(!integration_status_in(home, "codex").is_any_installed());
    assert!(!integration_status_in(home, "gemini").is_any_installed());

    // Validate Antigravity plugin manifest, flat SessionStart hooks.json, logo, and skill
    let agy_dir = agy_plugin_dir_in(home);
    let plugin_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(agy_dir.join("plugin.json")).unwrap())
            .unwrap();
    assert_eq!(plugin_json["name"].as_str(), Some("poke-companion"));
    assert_eq!(plugin_json["logo"].as_str(), Some("assets/logo.svg"));
    assert!(agy_dir.join("assets/logo.svg").is_file());

    for os in ["macos", "windows"] {
        let hooks_val: serde_json::Value =
            serde_json::from_str(render_agy_hooks_json_for_os(os)).unwrap();
        let arr = hooks_val["poke-companion-autolaunch"]["SessionStart"]
            .as_array()
            .expect("SessionStart must be a flat array");
        assert_eq!(arr.len(), 1);
        let cmd = arr[0]["command"].as_str().unwrap();
        assert!(cmd.contains("hook-emit --provider agy --event session-start --auto-launch --json-ack"));
    }

    // Validate Claude SessionStart + Stop + PostToolUse + skill
    let claude_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(home.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert!(claude_json["hooks"]["SessionStart"].is_array());
    assert!(claude_json["hooks"]["Stop"].is_array());
    assert!(claude_json["hooks"]["PostToolUse"].is_array());
    let claude_skill = std::fs::read_to_string(skill_path_in(home, "claude").unwrap()).unwrap();
    assert!(claude_skill.contains("name: pokecompanion"));
    assert!(claude_skill.contains("poke pet --hub"));

    // Explicitly install Codex and Gemini integrations
    install_integrations_in(home, Some("codex")).unwrap();
    install_integrations_in(home, Some("gemini")).unwrap();
    assert!(integration_status_in(home, "codex").is_complete());
    assert!(integration_status_in(home, "gemini").is_complete());
    assert!(is_skill_installed_in(home, "codex"));
    assert!(is_skill_installed_in(home, "gemini"));
    assert!(gemini_command_path_in(home).is_file());

    let gemini_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(home.join(".gemini/settings.json")).unwrap())
            .unwrap();
    assert!(gemini_json["hooks"]["SessionStart"].is_array());
    assert!(gemini_json["hooks"]["AfterAgent"].is_array());
    assert!(gemini_json["hooks"]["AfterTool"].is_array());

    // Uninstall all cleans up hooks, plugin, skills, and Gemini command while preserving user files
    uninstall_integrations_in(home, None).unwrap();
    assert!(!is_agy_plugin_installed_in(home));
    assert!(!agy_dir.exists());
    assert!(!integration_status_in(home, "claude").is_any_installed());
    assert!(!integration_status_in(home, "codex").is_any_installed());
    assert!(!integration_status_in(home, "gemini").is_any_installed());
    assert!(!gemini_command_path_in(home).exists());
    assert!(
        std::fs::read_to_string(home.join(".claude/settings.json"))
            .unwrap()
            .contains("\"theme\": \"dark\"")
    );
}

#[test]
fn gui_control_show_pet_and_detached_autolaunch_dedup() {
    use crate::config::ConnectionsConfig;
    use crate::pet::{
        GuiAcquireOutcome, GuiControlCommand, GuiInstanceGuard, ensure_gui_running_with_spawner,
        launch_gui_detached_with_spawner, record_auto_launch_session_if_new,
        signal_existing_gui_show_pet,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    let tmp = TempDir::new().unwrap();
    let paths = AppPaths {
        config_dir: tmp.path().join("cfg"),
        config_file: tmp.path().join("cfg").join("config.toml"),
        data_dir: tmp.path().join("data"),
        db_file: tmp.path().join("data").join("save.db"),
        packs_dir: tmp.path().join("data").join("packs"),
        runtime_dir: tmp.path().join("data").join("runtime"),
    };
    paths.ensure_dirs().unwrap();

    // 1. Live owner receives ShowPet (not Focus) from signal_existing_gui_show_pet & ensure_gui_running
    let owner = match GuiInstanceGuard::try_acquire(&paths).unwrap() {
        GuiAcquireOutcome::Acquired(g) => g,
        GuiAcquireOutcome::AlreadyRunning => panic!("expected owner lock"),
    };
    owner.mark_ready().unwrap();

    assert!(signal_existing_gui_show_pet(&paths).unwrap());
    assert_eq!(owner.drain_commands(), vec![GuiControlCommand::ShowPet]);

    let spawned_when_running = Arc::new(AtomicBool::new(false));
    let flag_clone = Arc::clone(&spawned_when_running);
    ensure_gui_running_with_spawner(
        &paths,
        move |_| {
            flag_clone.store(true, Ordering::SeqCst);
            Ok(None)
        },
        Duration::from_secs(1),
    )
    .unwrap();
    assert!(!spawned_when_running.load(Ordering::SeqCst));
    assert_eq!(owner.drain_commands(), vec![GuiControlCommand::ShowPet]);

    // 2. Detached hook auto-launch is a no-op while owner is running (no command sent, no spawn)
    let hook_spawned = Arc::new(AtomicBool::new(false));
    let hook_clone = Arc::clone(&hook_spawned);
    assert!(
        !launch_gui_detached_with_spawner(&paths, move |_| {
            hook_clone.store(true, Ordering::SeqCst);
            Ok(None)
        })
        .unwrap()
    );
    assert!(!hook_spawned.load(Ordering::SeqCst));
    assert!(owner.drain_commands().is_empty());

    // After owner exits, detached hook auto-launch invokes the spawner
    drop(owner);
    let hook_spawned_after = Arc::new(AtomicBool::new(false));
    let after_clone = Arc::clone(&hook_spawned_after);
    let _ = launch_gui_detached_with_spawner(&paths, move |_| {
        after_clone.store(true, Ordering::SeqCst);
        Ok(None)
    })
    .unwrap();
    assert!(hook_spawned_after.load(Ordering::SeqCst));

    // 3. Per-session auto-launch deduplication prevents reopening on repeat Codex turns
    assert!(record_auto_launch_session_if_new(&paths, "codex:abc123"));
    assert!(!record_auto_launch_session_if_new(&paths, "codex:abc123"));
    assert!(record_auto_launch_session_if_new(&paths, "codex:def456"));

    // 4. Backward-compatible ConnectionsConfig defaults auto_launch_on_ai_session = true
    let legacy_conn: ConnectionsConfig = toml::from_str("antigravity = true\n").unwrap();
    assert!(legacy_conn.auto_launch_on_ai_session);
}

#[test]
fn wave1_m31_non_exec_and_cwd_shadow_checks() {
    use crate::signals::adapters::is_cli_available_with_env;

    let tmp = TempDir::new().unwrap();
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let non_exec = bin_dir.join("not_exec_cli");
    std::fs::write(&non_exec, b"#!/bin/sh\n").unwrap();
    let path_var = std::env::join_paths([&bin_dir]).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(
            !is_cli_available_with_env("not_exec_cli", Some(&path_var), None, false),
            "Unix PATH lookup must reject non-executable files"
        );
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            is_cli_available_with_env("not_exec_cli", Some(&path_var), None, false),
            "Unix PATH lookup must accept executable files"
        );
    }

    // Bare filenames existing only in CWD (e.g. Cargo.toml) must never shadow PATH
    assert!(
        !is_cli_available_with_env("Cargo.toml", Some(&path_var), None, false),
        "bare command names must not resolve from CWD when absent from PATH"
    );
}

#[test]
fn wave1_c1_h5_m33_unlinked_socket_drop_lease_and_atomic_config() {
    use crate::pet::{GuiAcquireOutcome, GuiInstanceGuard, SessionLease, gui_instance_path};
    use std::time::{Duration, Instant};

    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());

    // C1 + M33: Acquire GUI guard, verify private permissions, unlink control socket, and ensure
    // Drop completes promptly without deadlocking even when wakeup cannot reach the socket.
    let guard = match GuiInstanceGuard::try_acquire(&paths).unwrap() {
        GuiAcquireOutcome::Acquired(g) => g,
        GuiAcquireOutcome::AlreadyRunning => panic!("expected fresh GUI lock"),
    };
    let inst_path = gui_instance_path(&paths);
    assert!(inst_path.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&inst_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "gui-instance.json must have 0600 permissions");
    }
    for entry in std::fs::read_dir(&paths.runtime_dir).unwrap().flatten() {
        if entry.path().extension().and_then(|e| e.to_str()) == Some("sock") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let drop_start = Instant::now();
    drop(guard);
    assert!(
        drop_start.elapsed() < Duration::from_secs(2),
        "GuiInstanceGuard::drop must not deadlock when control socket is unlinked"
    );
    assert!(!inst_path.exists());

    // H5: SessionLease creates lock file while alive and removes it cleanly on Drop
    let lease = SessionLease::acquire(&paths).unwrap();
    let sessions_dir = paths.runtime_dir.join("sessions");
    let count_locks = || {
        std::fs::read_dir(&sessions_dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("lock"))
            .count()
    };
    assert_eq!(count_locks(), 1);
    drop(lease);
    assert_eq!(count_locks(), 0);

    // M33: AppConfig::save writes atomically and leaves no stray temp files
    let mut cfg = AppConfig {
        trainer_name: "Misty".to_string(),
        ..AppConfig::default()
    };
    cfg.save(&paths).unwrap();
    cfg.trainer_name = "Brock".to_string();
    cfg.save(&paths).unwrap();
    let reloaded = AppConfig::load_or_create(&paths).unwrap();
    assert_eq!(reloaded.trainer_name, "Brock");
    let mut cfg_entries: Vec<_> = std::fs::read_dir(&paths.config_dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    cfg_entries.sort();
    assert_eq!(cfg_entries, vec!["config.lock", "config.toml"]);
}

#[test]
fn wave1_h3_h4_m19_m32_game_engine_bounds_streak_catch_exp_and_reset() {
    use crate::game::evolution::PendingEvolution;
    use crate::game::{TaskSignalKind, is_stale_action_error};
    use crate::pet::{load_pinned_task, save_pinned_task};
    use crate::signals::task_context::PinnedTask;
    use crate::signals::{SignalEvent, SignalSource};
    use chrono::{Duration as ChronoDuration, Local, Utc};

    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let dex_gen1 = Pokedex::load(&[1]).unwrap();
    let mut cfg = AppConfig::default();
    let mut store = Store::open(&paths.db_file, "Red").unwrap();
    GameEngine::choose_starter(&mut store, &dex_gen1, 4, None, 99999).unwrap();

    // H3: buy_item rejects qty == 0 and qty > i32::MAX without mutating balance or inventory
    let before = store.load_snapshot().unwrap();
    assert!(GameEngine::buy_item(&mut store, "poke_ball", 0).is_err());
    assert!(GameEngine::buy_item(&mut store, "poke_ball", i32::MAX as u32 + 1).is_err());
    let after = store.load_snapshot().unwrap();
    assert_eq!(after.profile.pokecoins, before.profile.pokecoins);
    assert_eq!(after.item_qty("poke_ball"), before.item_qty("poke_ball"));

    // H4: Backward clock / timezone travel (last_active_date > today) preserves daily streak
    let future_date = (Local::now().date_naive() + ChronoDuration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    store
        .transact(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES ('last_active_date', ?1)",
                [&future_date],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES ('streak_days', '7')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let ev = SignalEvent {
        kind: TaskSignalKind::AiTurn,
        source: SignalSource::Log,
        provider: "claude".to_string(),
        summary: "Turn completed".to_string(),
        event_key: Some("wave1-h4-streak-event".to_string()),
        session_key: None,
        task_update: None,
    };
    GameEngine::award_signal_event(&mut store, &dex_gen1, &cfg, &ev).unwrap();
    let streak_snap = store.load_snapshot().unwrap();
    assert_eq!(streak_snap.profile.streak_days, 7);
    assert_eq!(
        streak_snap.profile.last_active_date.as_deref(),
        Some(future_date.as_str())
    );

    // M32 part 1: Catching a wild Pokemon adds catch bonus EXP (25 XP) to meta.total_exp_earned
    let exp_before = streak_snap.profile.total_exp_earned;
    let now_ts = Utc::now().to_rfc3339();
    store
        .transact(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO inventory (item_key, quantity) VALUES ('ultra_ball', 20)",
                [],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO wild_encounter (id, encounter_id, species_id, level, is_shiny, spawned_at, source_reason)
                 VALUES (1, 9001, 10, 3, 0, ?1, 'test')",
                [&now_ts],
            )?;
            Ok(())
        })
        .unwrap();
    let mut caught_bonus = None;
    for _ in 0..20 {
        let out =
            GameEngine::throw_ball_for_encounter(&mut store, &dex_gen1, "ultra_ball", Some(9001))
                .unwrap();
        if out.caught {
            caught_bonus = Some(out.bonus_exp);
            break;
        }
    }
    let bonus = caught_bonus.expect("expected Caterpie catch within 20 Ultra Balls");
    assert_eq!(bonus, 25);
    assert_eq!(
        store.load_snapshot().unwrap().profile.total_exp_earned,
        exp_before + bonus
    );

    // M32 part 2: complete_evolution rejects evolving into a species whose generation is disabled
    let golbat_id: i64 = store
        .transact(|tx| {
            tx.execute(
                "INSERT INTO pokemon (species_id, nickname, level, exp, is_shiny, friendship, everstone, caught_at, caught_via)
                 VALUES (42, NULL, 30, 27000, 0, 50, 0, ?1, 'test')",
                [&now_ts],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap();
    let blocked_evo = PendingEvolution {
        pokemon_id: golbat_id,
        from_species_id: 42,
        to_species_id: 169, // Crobat (Gen 2) while only Gen 1 is enabled
        consumed_item: None,
    };
    let evo_err = GameEngine::complete_evolution(&mut store, &dex_gen1, &blocked_evo).unwrap_err();
    assert!(is_stale_action_error(&evo_err));
    let golbat = store
        .load_snapshot()
        .unwrap()
        .box_pokemon
        .into_iter()
        .find(|m| m.id == golbat_id)
        .unwrap();
    assert_eq!(golbat.species_id, 42);

    // M19: Soft reset preserves pinned_task.json; full factory reset clears it
    let pin = PinnedTask::from_input("PROJ-77 fix oauth", None, 1_000).unwrap();
    save_pinned_task(&paths, &pin).unwrap();
    assert!(load_pinned_task(&paths).is_some());
    GameEngine::reset_save(&mut store, &paths, &mut cfg, false).unwrap();
    assert!(
        load_pinned_task(&paths).is_some(),
        "soft reset must preserve pinned_task.json"
    );
    GameEngine::reset_save(&mut store, &paths, &mut cfg, true).unwrap();
    assert!(
        load_pinned_task(&paths).is_none(),
        "full factory reset must remove pinned_task.json"
    );
}

#[test]
fn wave1_signals_h13_h16_h23_h24_m24_m25_m27_m29_end_to_end() {
    use crate::game::TaskSignalKind;
    use crate::signals::adapters::{count_gemini_json_str, parse_log_line_details};
    use crate::signals::git_watcher::GitWatcherState;
    use crate::signals::task_context::{
        SessionTaskTracker, TaskPhase, TaskUpdate, extract_ticket, redact_secrets,
    };
    use std::time::{Duration, Instant};

    // H13: Valid JSON objects with ignored types never fall through to legacy substring matching
    let ignored_json = r#"{"type":"telemetry_heartbeat","msg":"assistant completed task"}"#;
    assert!(
        parse_log_line_details("claude", "claude", None, ignored_json, None)
            .signal
            .is_none()
    );

    // H16: Secret redaction across Auth headers, spaced KV, and URL credentials/query params
    let secret_cases = [
        (
            "Authorization: Bearer eyJsecretToken999",
            &["eyJsecretToken999"][..],
            &["Bearer"][..],
        ),
        (
            "Authorization: Basic dXNlcjpwYXNz",
            &["dXNlcjpwYXNz"][..],
            &["Basic"][..],
        ),
        ("api_key: sk_live_abc123", &["sk_live_abc123"][..], &[][..]),
        ("password = hunter2", &["hunter2"][..], &[][..]),
        (
            "https://alice:s3cr3t@example.com/hook?token=tok123&api_key=k999&safe=ok",
            &["s3cr3t", "tok123", "k999"][..],
            &["https://alice:", "safe=ok"][..],
        ),
    ];
    for (input, forbidden, kept) in secret_cases {
        let out = redact_secrets(input);
        for secret in forbidden {
            assert!(
                !out.contains(secret),
                "secret '{secret}' leaked from '{input}' -> '{out}'"
            );
        }
        for keep in kept {
            assert!(
                out.contains(keep),
                "expected '{keep}' preserved in '{input}' -> '{out}'"
            );
        }
    }

    // H23: Empty/null Gemini toolCalls & functionCall do not emit ToolBurst (JSONL & whole-JSON)
    for line in [
        r#"{"type":"gemini","toolCalls":[]}"#,
        r#"{"type":"gemini","toolCalls":null}"#,
        r#"{"type":"gemini","functionCall":null}"#,
    ] {
        let parsed = parse_log_line_details("gemini", "gemini", None, line, None);
        assert!(
            parsed
                .signal
                .as_ref()
                .is_none_or(|(k, _)| *k != TaskSignalKind::ToolBurst),
            "empty/null tool field should not trigger ToolBurst: {line}"
        );
    }
    let real_tool = parse_log_line_details(
        "gemini",
        "gemini",
        None,
        r#"{"type":"gemini","toolCalls":[{"name":"read_file"}]}"#,
        None,
    );
    assert_eq!(
        real_tool.signal.as_ref().map(|(k, _)| *k),
        Some(TaskSignalKind::ToolBurst)
    );
    assert_eq!(
        count_gemini_json_str(r#"{"messages":[{"type":"gemini","toolCalls":[],"functionCall":null}]}"#),
        (1, 0)
    );

    // H24: Custom regex supports [\d]/[\w] inside character classes and group alternation backtrack
    assert_eq!(
        extract_ticket("working on ENGR-456 now", Some(r"(ENG|ENGR)-[\d]+")).as_deref(),
        Some("ENGR-456")
    );
    assert_eq!(
        extract_ticket("fix CORE-99 soon", Some(r"[\w]+-[\d]+")).as_deref(),
        Some("CORE-99")
    );

    // M27: Codex explicit exit_code: 0 overrides stdout text; absent exit_code scans all matches
    let codex_ok = r#"{"type":"function_call_output","exit_code":0,"output":"log says exit code 1 earlier"}"#;
    let parsed_ok = parse_log_line_details("codex", "codex", None, codex_ok, None);
    assert!(
        parsed_ok
            .task_update
            .as_ref()
            .is_none_or(|u| u.phase != TaskPhase::HitSnag)
    );
    let codex_fail =
        r#"{"type":"function_call_output","output":"step1 exit code 0; step2 exit code 1"}"#;
    let parsed_fail = parse_log_line_details("codex", "codex", None, codex_fail, None);
    assert_eq!(
        parsed_fail.task_update.as_ref().map(|u| u.phase),
        Some(TaskPhase::HitSnag)
    );

    // M29: New topic on ticketless branch clears stale prompt_ticket and preserves Unicode Latin
    let mut tracker = SessionTaskTracker::new(None);
    let t0 = Instant::now();
    let first = TaskUpdate {
        provider: "claude".to_string(),
        session_key: Some("s1".to_string()),
        phase: TaskPhase::Starting,
        ticket: Some("PROJ-101".to_string()),
        topic: Some("old auth task".to_string()),
        action: None,
        snag: None,
        commit_subject: None,
        cwd_hint: None,
    };
    let (ctx1, _) = tracker.observe(&first, t0);
    assert_eq!(ctx1.ticket.as_deref(), Some("PROJ-101"));

    let unicode_topic = crate::signals::task_context::extract_topic("Sửa lỗi đăng nhập café", None);
    assert!(
        unicode_topic.as_deref().is_some_and(|s| s.contains("Sửa lỗi")),
        "expected accented Unicode topic preserved, got {unicode_topic:?}"
    );
    let second = TaskUpdate {
        provider: "claude".to_string(),
        session_key: Some("s1".to_string()),
        phase: TaskPhase::Starting,
        ticket: None,
        topic: unicode_topic,
        action: None,
        snag: None,
        commit_subject: None,
        cwd_hint: None,
    };
    let (ctx2, _) = tracker.observe(&second, t0 + Duration::from_secs(5));
    assert_eq!(
        ctx2.ticket, None,
        "new topic without ticket must clear stale prompt_ticket on ticketless branch"
    );
    assert!(
        ctx2.topic.as_deref().is_some_and(|s| s.contains("Sửa lỗi")),
        "active topic should keep Unicode text"
    );

    // M24 + M25: Branch switches & resets suppress GitCommit; real commit redacts secrets
    let mut gw = GitWatcherState::with_cooldown(
        "claude".to_string(),
        Some("sha_a".to_string()),
        Some(String::new()),
        t0,
        Duration::from_secs(60),
    )
    .with_initial_ref(Some("refs/heads/main".to_string()));
    // Branch switch to feature branch -> suppressed
    assert!(
        gw.observe_with_ref(
            t0 + Duration::from_secs(2),
            Some("refs/heads/feat".to_string()),
            Some("sha_feat".to_string()),
            vec!["sha_a".to_string()],
            Some(String::new()),
            || Some("switched branch".to_string()),
        )
        .is_none()
    );
    // Reset back to previously seen sha_a on same ref -> suppressed
    assert!(
        gw.observe_with_ref(
            t0 + Duration::from_secs(3),
            Some("refs/heads/feat".to_string()),
            Some("sha_a".to_string()),
            vec![],
            Some(String::new()),
            || Some("reset back".to_string()),
        )
        .is_none()
    );
    // Genuine new commit on same ref with secret in subject -> awarded & redacted
    let commit_ev = gw
        .observe_with_ref(
            t0 + Duration::from_secs(4),
            Some("refs/heads/feat".to_string()),
            Some("sha_new".to_string()),
            vec!["sha_a".to_string()],
            Some(String::new()),
            || Some("fix auth Authorization: Bearer tok_secret_999".to_string()),
        )
        .expect("genuine commit on same ref should emit GitCommit");
    assert_eq!(commit_ev.kind, TaskSignalKind::GitCommit);
    assert!(
        !commit_ev.summary.contains("tok_secret_999"),
        "commit summary leaked secret: {}",
        commit_ev.summary
    );
}

#[test]
fn wave2_c9_hook_and_log_tail_cross_source_dedup_nested_ids_and_inode_none() {
    use crate::signals::hooks::resolve_hook_emit_with_context;
    use crate::signals::log_tail::ProviderLogTracker;
    use std::time::{Duration, Instant};

    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let dex = Pokedex::load(&[1]).unwrap();
    let cfg = AppConfig::default();
    let mut store = Store::open(&paths.db_file, "Red").unwrap();
    GameEngine::choose_starter(&mut store, &dex, 25, None, 99999).unwrap();

    // 1. Codex: nested payload.thread_id in rollout JSONL matches Codex hook thread-id -> single turn
    let codex_root = tmp.path().join("codex_sessions");
    std::fs::create_dir_all(&codex_root).unwrap();
    let rollout_path = codex_root.join("rollout-2026-01-01-thr-77.jsonl");
    std::fs::write(&rollout_path, "").unwrap();
    let t0 = Instant::now();
    let mut codex_tracker = ProviderLogTracker::new("codex", "codex", vec![codex_root], t0);
    codex_tracker.set_enabled(true);
    let _ = codex_tracker.poll(t0);
    std::fs::write(
        &rollout_path,
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"thread_id\":\"thr-77\",\"turn_id\":\"turn-1\"}}\n",
    )
    .unwrap();
    let codex_events = codex_tracker.poll(t0 + Duration::from_secs(2));
    let log_codex_ev = codex_events
        .into_iter()
        .find(|e| e.kind == crate::game::TaskSignalKind::AiTurn)
        .expect("Codex rollout JSONL should emit AiTurn");
    let hook_codex_ev = resolve_hook_emit_with_context(
        "codex",
        "turn",
        None,
        Some(r#"{"type":"agent-turn-complete","thread-id":"thr-77","turn-id":"turn-1"}"#),
        None,
        None,
        None,
    )
    .expect("Codex hook payload should emit AiTurn");
    assert!(log_codex_ev.session_key.is_some());
    assert_eq!(
        log_codex_ev.session_key, hook_codex_ev.session_key,
        "Codex log tail nested thread_id and hook thread-id must produce identical session_key"
    );

    let r1 = GameEngine::award_signal_event(&mut store, &dex, &cfg, &hook_codex_ev).unwrap();
    assert!(r1.exp_gained > 0);
    let r2 = GameEngine::award_signal_event(&mut store, &dex, &cfg, &log_codex_ev).unwrap();
    assert_eq!(
        r2.exp_gained, 0,
        "matching Codex hook + log_tail turn must deduplicate in SQLite"
    );

    // 2. Gemini: root sessionId in whole-file JSON matches Gemini hook sessionId -> single turn
    let gemini_root = tmp.path().join("gemini_tmp");
    std::fs::create_dir_all(&gemini_root).unwrap();
    let chat_path = gemini_root.join("session-chat.json");
    std::fs::write(&chat_path, r#"{"sessionId":"gem-88","messages":[]}"#).unwrap();
    let mut gemini_tracker = ProviderLogTracker::new("gemini", "gemini", vec![gemini_root], t0);
    gemini_tracker.set_enabled(true);
    let _ = gemini_tracker.poll(t0);
    std::fs::write(
        &chat_path,
        r#"{"sessionId":"gem-88","messages":[{"type":"user","content":"hi"},{"type":"gemini","content":"done"}]}"#,
    )
    .unwrap();
    let gemini_events = gemini_tracker.poll(t0 + Duration::from_secs(2));
    let log_gem_ev = gemini_events
        .into_iter()
        .find(|e| e.kind == crate::game::TaskSignalKind::AiTurn)
        .expect("Gemini JSON chat should emit AiTurn");
    let hook_gem_ev = resolve_hook_emit_with_context(
        "gemini",
        "stop",
        None,
        None,
        Some(r#"{"sessionId":"gem-88"}"#),
        None,
        None,
    )
    .expect("Gemini stop hook should emit AiTurn");
    assert!(log_gem_ev.session_key.is_some());
    assert_eq!(log_gem_ev.session_key, hook_gem_ev.session_key);

    let g1 = GameEngine::award_signal_event(&mut store, &dex, &cfg, &hook_gem_ev).unwrap();
    assert!(g1.exp_gained > 0);
    let g2 = GameEngine::award_signal_event(&mut store, &dex, &cfg, &log_gem_ev).unwrap();
    assert_eq!(
        g2.exp_gained, 0,
        "matching Gemini hook + log_tail turn must deduplicate in SQLite"
    );

    // 3. Log file with NO canonical session ID emits `session_key: None` (never opaque inode hash)
    let claude_root = tmp.path().join("claude_no_id");
    std::fs::create_dir_all(&claude_root).unwrap();
    let no_id_path = claude_root.join("anon.jsonl");
    std::fs::write(&no_id_path, "").unwrap();
    let mut claude_tracker = ProviderLogTracker::new("claude", "claude", vec![claude_root], t0);
    claude_tracker.set_enabled(true);
    let _ = claude_tracker.poll(t0);
    std::fs::write(
        &no_id_path,
        "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"stop_reason\":\"end_turn\",\"content\":[{\"type\":\"text\",\"text\":\"ok\"}]}}\n",
    )
    .unwrap();
    let claude_events = claude_tracker.poll(t0 + Duration::from_secs(2));
    let anon_ev = claude_events
        .into_iter()
        .find(|e| e.kind == crate::game::TaskSignalKind::AiTurn)
        .expect("Claude JSONL should emit AiTurn");
    assert_eq!(
        anon_ev.session_key, None,
        "inode identity must never be emitted as a canonical session_key"
    );
}

#[test]
fn wave2_h20_h21_m31_c15_m35_hooks_symlinks_partial_json_agy_and_startup() {
    use crate::startup::{
        StartupTarget, linux_autostart_path_with_xdg, render_linux_desktop_entry,
    };
    use std::path::{Path, PathBuf};

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();

    // H21: Partial Claude JSON hooks (only Stop, missing other events) -> is_hook_installed_in == false
    let claude_settings = home.join(".claude").join("settings.json");
    let legacy_partial = serde_json::json!({
        "hooks": {
            "Stop": [
                {
                    "hooks": [
                        { "type": "command", "command": "third-party-keep" },
                        { "type": "command", "command": "poke hook-emit --provider claude --event stop" }
                    ]
                }
            ]
        }
    });
    std::fs::write(
        &claude_settings,
        serde_json::to_string_pretty(&legacy_partial).unwrap(),
    )
    .unwrap();
    assert!(
        !is_hook_installed_in(&home, "claude"),
        "partial JSON hooks must NOT report installed"
    );

    // Upgrading legacy bare JSON hook installs all events cleanly with zero duplicates and keeps sibling
    install_hooks_in(&home, Some("claude")).unwrap();
    install_hooks_in(&home, Some("claude")).unwrap();
    assert!(is_hook_installed_in(&home, "claude"));
    let upgraded: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&claude_settings).unwrap()).unwrap();
    let stop_cmds: Vec<String> = upgraded["hooks"]["Stop"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["hooks"].as_array().into_iter().flatten())
        .filter_map(|h| h.get("command").and_then(|c| c.as_str()).map(String::from))
        .collect();
    assert!(stop_cmds.iter().any(|c| c == "third-party-keep"));
    assert_eq!(
        stop_cmds
            .iter()
            .filter(|c| c.contains("poke hook-emit"))
            .count(),
        1,
        "legacy JSON hook upgrade must not create duplicate poke entries: {stop_cmds:?}"
    );
    uninstall_hooks_in(&home, Some("claude")).unwrap();
    assert!(!is_hook_installed_in(&home, "claude"));

    // H20 (Unix): Symlinked settings.json stays a symlink across install/uninstall, and dangling
    // skill symlink is cleanly removed on uninstall.
    #[cfg(unix)]
    {
        let dotfiles = tmp.path().join("dotfiles");
        std::fs::create_dir_all(&dotfiles).unwrap();
        let target_json = dotfiles.join("claude_settings.json");
        std::fs::write(&target_json, "{}\n").unwrap();
        std::fs::remove_file(&claude_settings).unwrap();
        std::os::unix::fs::symlink(&target_json, &claude_settings).unwrap();

        install_hooks_in(&home, Some("claude")).unwrap();
        assert!(
            std::fs::symlink_metadata(&claude_settings)
                .unwrap()
                .file_type()
                .is_symlink(),
            "install must preserve symlinked settings.json"
        );
        assert!(is_hook_installed_in(&home, "claude"));

        let skill_path = home
            .join(".claude")
            .join("skills")
            .join("pokecompanion")
            .join("SKILL.md");
        let _ = std::fs::remove_file(&skill_path);
        std::os::unix::fs::symlink(tmp.path().join("nonexistent-target.md"), &skill_path).unwrap();
        uninstall_hooks_in(&home, Some("claude")).unwrap();
        assert!(
            std::fs::symlink_metadata(&claude_settings)
                .unwrap()
                .file_type()
                .is_symlink(),
            "uninstall must preserve symlinked settings.json"
        );
        assert!(
            std::fs::symlink_metadata(&skill_path).is_ok(),
            "uninstall must preserve unowned dangling skill symlink"
        );
    }

    // M31: Antigravity requires BOTH plugin.json and hooks.json to report installed
    install_hooks_in(&home, Some("agy")).unwrap();
    assert!(is_hook_installed_in(&home, "agy"));
    let agy_plugin_json = home
        .join(".gemini")
        .join("config")
        .join("plugins")
        .join("poke-companion")
        .join("plugin.json");
    assert!(agy_plugin_json.is_file());
    std::fs::remove_file(&agy_plugin_json).unwrap();
    assert!(
        !is_hook_installed_in(&home, "agy"),
        "missing plugin.json must cause agy hook status to report false"
    );

    // C15 + M35: .desktop rejects control chars, escapes % and \, and honors absolute XDG_CONFIG_HOME
    for bad_prog in ["/opt/poke\nExec=evil", "/opt/poke\rbad", "/opt/poke\0nul"] {
        let bad = StartupTarget {
            program: PathBuf::from(bad_prog),
            args: vec!["pet".to_string()],
        };
        assert!(render_linux_desktop_entry(&bad).is_err());
    }
    let tricky = StartupTarget {
        program: PathBuf::from(r"/opt/100% poke\bin/poke"),
        args: vec!["--flag=%U".to_string()],
    };
    let entry = render_linux_desktop_entry(&tricky).unwrap();
    assert!(entry.contains("100%%"), "expected escaped percent: {entry}");
    assert!(entry.contains("%%U"), "expected escaped field code: {entry}");
    assert!(
        entry.contains(r"\\\\"),
        "expected double-layer backslash escaping in desktop entry: {entry}"
    );
    let custom_xdg = tmp.path().join("custom_xdg");
    assert_eq!(
        linux_autostart_path_with_xdg(&home, Some(custom_xdg.as_path())),
        custom_xdg.join("autostart").join("poke-companion.desktop")
    );
    assert_eq!(
        linux_autostart_path_with_xdg(&home, Some(Path::new("relative/xdg"))),
        home.join(".config")
            .join("autostart")
            .join("poke-companion.desktop")
    );
}

#[test]
fn wave2_h31_narrow_hud_bar_and_m2_m3_m4_pty_controls() {
    use crate::pty::{encode_key_event, encode_paste, matches_focus_hotkey};
    use crate::signals::CompanionMood;
    use crate::ui::hud::{HudRenderState, render_bar};
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    // H31: Narrow 60-col HUD bar renders dynamic focus hotkey (`[F11]HUD`) and preserves alert toast
    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let dex = Pokedex::load(&[1]).unwrap();
    let mut store = Store::open(&paths.db_file, "Red").unwrap();
    GameEngine::choose_starter(&mut store, &dex, 25, None, 99999).unwrap();
    let snap = store.load_snapshot().unwrap();

    let hud_state = HudRenderState {
        snapshot: &snap,
        pokedex: &dex,
        mood: CompanionMood::Celebrating,
        hud_focused: false,
        audio_enabled: true,
        focus_hotkey_label: "f11",
        provider_name: "claude",
        toast: Some("WILD ALERT!"),
        evolution_anim: None,
        catch_anim: None,
    };
    let mut term = Terminal::new(TestBackend::new(60, 3)).unwrap();
    term.draw(|f| render_bar(f, f.area(), &hud_state)).unwrap();
    let rendered: String = term
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(
        rendered.contains("[F11]HUD"),
        "HUD bar must display configured focus hotkey: {rendered}"
    );
    assert!(
        !rendered.contains("[F2]HUD"),
        "HUD bar must not hardcode [F2]HUD: {rendered}"
    );
    assert!(
        rendered.contains("WILD ALERT!"),
        "narrow 60-col HUD bar must preserve alert text: {rendered}"
    );

    // M2 + M3 + M4: Non-ASCII UTF-8 & modified arrow encoding, F11/exact-modifier hotkey, paste breakout guard
    let mk_key = |code, modifiers| KeyEvent {
        code,
        modifiers,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    };
    assert_eq!(
        encode_key_event(
            mk_key(KeyCode::Char('é'), KeyModifiers::CONTROL | KeyModifiers::ALT),
            false
        ),
        "é".as_bytes()
    );
    assert_eq!(
        encode_key_event(mk_key(KeyCode::Right, KeyModifiers::CONTROL), false),
        b"\x1b[1;5C"
    );
    assert_eq!(
        encode_key_event(mk_key(KeyCode::Left, KeyModifiers::ALT), false),
        b"\x1b[1;3D"
    );
    assert!(matches_focus_hotkey(
        &mk_key(KeyCode::F(11), KeyModifiers::NONE),
        "f11"
    ));
    assert!(!matches_focus_hotkey(
        &mk_key(KeyCode::F(2), KeyModifiers::SHIFT),
        "f2"
    ));
    let safe_paste = encode_paste("hello\x1b[201~evil\x1b[200~world", true);
    assert!(safe_paste.starts_with(b"\x1b[200~"));
    assert!(safe_paste.ends_with(b"\x1b[201~"));
    let inner = &safe_paste[6..safe_paste.len() - 6];
    assert!(
        !inner.windows(6).any(|w| w == b"\x1b[201~" || w == b"\x1b[200~"),
        "bracketed paste inner payload must not contain breakout escape sequences"
    );
}

#[test]
fn wave3_p4_p5_sqlite_fast_path_and_signal_dedup_index() {
    use rusqlite::{Connection, TransactionBehavior};
    use std::time::{Duration, Instant};

    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    paths.ensure_dirs().unwrap();

    // Initial open migrates to v3 and creates idx_signal_dedup_created_at
    {
        let store = Store::open(&paths.db_file, "Red").unwrap();
        let plan = store
            .explain_query_plan("DELETE FROM signal_dedup WHERE created_at_ms < 100")
            .unwrap();
        assert!(
            plan.iter().any(|p| p.contains("idx_signal_dedup_created_at")),
            "P5: expected DELETE on signal_dedup to use idx_signal_dedup_created_at, got: {plan:?}"
        );
    }

    // Hold an exclusive BEGIN IMMEDIATE write lock on another connection while calling
    // Store::open on the already-v3 DB: fast-path must succeed immediately without a write lock
    // and without incrementing PRAGMA data_version!
    let observer = Connection::open(&paths.db_file).unwrap();
    let dv_before: i64 = observer
        .query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap();

    let mut locker = Connection::open(&paths.db_file).unwrap();
    let lock_tx = locker
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();

    let t0 = Instant::now();
    let fast_store = Store::open(&paths.db_file, "Red")
        .expect("P4: Store::open on already-v3 DB must not require a write lock");
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "P4: Store::open should return immediately without waiting on write lock"
    );
    assert!(fast_store.revision().unwrap() >= 1);
    drop(fast_store);

    lock_tx.rollback().unwrap();
    drop(locker);

    let dv_after: i64 = observer
        .query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(dv_before, dv_after, "P4: fast-path open must perform zero writes");
}

#[test]
fn wave3_p6_active_partner_species_id_and_pokedex_arc_clone() {
    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    paths.ensure_dirs().unwrap();

    let mut dex = Pokedex::load(&[1, 2]).unwrap();
    let mut store = Store::open(&paths.db_file, "Red").unwrap();
    assert_eq!(store.active_partner_species_id().unwrap(), None);

    GameEngine::choose_starter(&mut store, &dex, 25, None, 99999).unwrap();
    assert_eq!(store.active_partner_species_id().unwrap(), Some(25));

    // P6: Pokedex::clone shares the underlying Species allocation (O(1) Arc clone) while keeping
    // enabled_generations independent.
    let mut cloned = dex.clone();
    assert!(std::ptr::eq(
        dex.get(25).unwrap() as *const _,
        cloned.get(25).unwrap() as *const _
    ));
    assert!(cloned.disable_generation(2));
    assert!(!cloned.is_species_enabled(152));
    assert!(dex.is_species_enabled(152));
    assert!(dex.disable_generation(1));
    assert!(cloned.is_species_enabled(25));
}

#[test]
fn wave3_p7_p9_idle_jsonl_zero_reads_cooldown_oversized_gemini_and_bounded_latencies() {
    use crate::game::TaskSignalKind;
    use crate::signals::adapters::count_gemini_json_events;
    use crate::signals::log_tail::{ProviderLogTracker, SessionCooldownFilter};
    use crate::signals::{SignalEvent, SignalSource};
    use crate::ui::session::{MAX_INPUT_LATENCY_SAMPLES, PassthroughBudget};
    use std::io::Write;
    use std::time::{Duration, Instant};

    let tmp = TempDir::new().unwrap();
    let t0 = Instant::now();

    // P7: Idle JSONL polls perform 0 file_reads once tracked file mtime+size are unchanged
    let claude_dir = tmp.path().join("claude_idle");
    std::fs::create_dir_all(&claude_dir).unwrap();
    let log_file = claude_dir.join("sess.jsonl");
    std::fs::write(&log_file, "{\"type\":\"user\",\"message\":\"hello\"}\n").unwrap();
    let mut tracker = ProviderLogTracker::new("claude", "claude", vec![claude_dir], t0);
    tracker.set_enabled(true);
    let _ = tracker.poll(t0);
    let reads_after_seed = tracker.metrics.file_reads;
    for step in 1..=5u64 {
        let evs = tracker.poll(t0 + Duration::from_secs(step * 2));
        assert!(evs.is_empty());
    }
    assert_eq!(
        tracker.metrics.file_reads, reads_after_seed,
        "P7: idle JSONL polls must perform 0 file_reads"
    );
    // Appending a real turn still reads and delivers the event
    {
        let mut f = std::fs::OpenOptions::new().append(true).open(&log_file).unwrap();
        writeln!(
            f,
            "{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"stop_reason\":\"end_turn\",\"content\":[{{\"type\":\"text\",\"text\":\"done\"}}]}}}}"
        )
        .unwrap();
    }
    let appended_evs = tracker.poll(t0 + Duration::from_secs(12));
    assert!(
        appended_evs
            .iter()
            .any(|e| e.kind == TaskSignalKind::AiTurn)
    );

    // P9: SessionCooldownFilter prunes expired entries once map exceeds 64 sessions
    let mut filter = SessionCooldownFilter::new(Duration::from_secs(10), Duration::from_secs(10));
    let mk_turn = |sess: String| SignalEvent {
        provider: "claude".to_string(),
        kind: TaskSignalKind::AiTurn,
        summary: "turn".to_string(),
        source: SignalSource::Log,
        event_key: None,
        session_key: Some(sess),
        task_update: None,
    };
    for i in 0..75 {
        assert!(filter.allow(&mk_turn(format!("claude:s{i}")), t0));
    }
    assert!(!filter.allow(&mk_turn("claude:s0".to_string()), t0 + Duration::from_secs(5)));
    assert!(filter.allow(&mk_turn("claude:s75".to_string()), t0 + Duration::from_secs(30)));
    assert!(filter.allow(&mk_turn("claude:s0".to_string()), t0 + Duration::from_secs(30)));

    // P9: Oversized (>8 MiB) Gemini JSON chat file is skipped cleanly
    let oversized_json = tmp.path().join("huge_chat.json");
    {
        let f = std::fs::File::create(&oversized_json).unwrap();
        f.set_len(8 * 1024 * 1024 + 4096).unwrap();
    }
    assert_eq!(count_gemini_json_events(&oversized_json), (0, 0));

    // P9: PassthroughBudget::default keeps latency recording enabled (bounded to 1024 samples)
    assert!(PassthroughBudget::default().record_input_latencies);
    assert_eq!(MAX_INPUT_LATENCY_SAMPLES, 1024);
}

#[test]
fn wave3_h25_m30_h37_foreground_exe_sleep_clamp_and_win32_utf16_helpers() {
    use crate::config::ConnectionsConfig;
    use crate::signals::connectors::{
        ConnectorDaemonState, ConnectorUpdate, classify_foreground_exe_path,
    };
    use crate::startup::{decode_reg_sz_bytes, encode_utf16_nul};
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    // H25: Windows foreground exe matching uses exact exe stem, rejecting browsers & editors
    for (path, expected) in [
        (r"C:\Users\dev\AppData\Local\Programs\Claude\Claude.exe", Some("claude_desktop")),
        (r"C:\Program Files\OpenAI\ChatGPT\ChatGPT.exe", Some("chatgpt_desktop")),
        (r"C:\Users\dev\AppData\Local\Programs\Codex\Codex.exe", Some("codex")),
        (r"C:\Users\dev\AppData\Local\Programs\Antigravity\Antigravity.exe", Some("antigravity")),
        (r"C:\Program Files\Google\Chrome\Application\chrome.exe", None),
        (r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe", None),
        (r"C:\Program Files\Mozilla Firefox\firefox.exe", None),
        (r"C:\Users\dev\Claude\Code.exe", None),
    ] {
        assert_eq!(
            classify_foreground_exe_path(path),
            expected,
            "unexpected classification for {path}"
        );
    }

    // M30: Huge sleep gap passed to ConnectorDaemonState::poll_tick never awards fake presence XP
    let tmp = TempDir::new().unwrap();
    let t0 = Instant::now();
    let mut desktop_roots = HashMap::new();
    let claude_desktop_dir = tmp.path().join("claude_desktop");
    std::fs::create_dir_all(&claude_desktop_dir).unwrap();
    desktop_roots.insert("claude_desktop", vec![claude_desktop_dir]);
    let mut daemon = ConnectorDaemonState::new_with_roots(HashMap::new(), desktop_roots, t0);
    let cfg = ConnectionsConfig {
        antigravity: false,
        codex: false,
        chatgpt_desktop: false,
        claude_code: false,
        claude_desktop: true,
        gemini: false,
        desktop_presence_fallback: true,
        auto_launch_on_ai_session: false,
    };
    let updates = daemon.poll_tick(t0 + Duration::from_secs(7200), &cfg, false, 7200);
    assert!(
        !updates
            .iter()
            .any(|u| matches!(u, ConnectorUpdate::Signal(_))),
        "M30: sleep jump must not award fake desktop presence XP"
    );

    // H37: Win32 UTF-16 registry helpers roundtrip non-ASCII Unicode paths accurately
    let unicode_cmd = r#""C:\Users\Nguyễn\AppData\Local\Poké\poke.exe" gui-internal"#;
    let encoded = encode_utf16_nul(unicode_cmd);
    assert_eq!(encoded.last().copied(), Some(0));
    let raw_bytes: Vec<u8> = encoded.iter().flat_map(|u| u.to_le_bytes()).collect();
    assert_eq!(decode_reg_sz_bytes(&raw_bytes).as_deref(), Some(unicode_cmd));
    assert_eq!(decode_reg_sz_bytes(&[]), None);
}

#[test]
fn trade_held_evolution_items_rules_consumptions_and_weighted_drops() {
    use crate::data::packs::ALL_GENERATIONS;
    use crate::data::species::{EvolutionTrigger, pretty_item_key};
    use crate::game::shop::{
        EVOLUTION_DROP_KEYS, SHOP_CATALOG, TRADE_ITEM_DROP_KEYS, eligible_evolution_drop_pools,
        roll_evolution_drop,
    };
    use rand::SeedableRng;
    use rand::rngs::StdRng;
    use std::collections::{BTreeMap, HashSet};

    let dex = Pokedex::load(&ALL_GENERATIONS).unwrap();

    // Every shop item key formats identically to its canonical display name
    assert_eq!(pretty_item_key("kings_rock"), "King's Rock");
    for item in SHOP_CATALOG {
        assert_eq!(
            pretty_item_key(item.key),
            item.name,
            "pretty_item_key mismatch for {}",
            item.key
        );
    }

    // All 16 canonical trade-while-holding-item evolutions use their exact item directly
    let expected_trade_item_evos: &[(u16, u16, &str)] = &[
        (61, 186, "kings_rock"),      // Poliwhirl -> Politoed
        (79, 199, "kings_rock"),      // Slowpoke -> Slowking
        (95, 208, "metal_coat"),      // Onix -> Steelix
        (112, 464, "protector"),      // Rhydon -> Rhyperior
        (117, 230, "dragon_scale"),   // Seadra -> Kingdra
        (123, 212, "metal_coat"),     // Scyther -> Scizor
        (125, 466, "electirizer"),    // Electabuzz -> Electivire
        (126, 467, "magmarizer"),     // Magmar -> Magmortar
        (137, 233, "upgrade"),        // Porygon -> Porygon2
        (233, 474, "dubious_disc"),   // Porygon2 -> Porygon-Z
        (349, 350, "prism_scale"),    // Feebas -> Milotic
        (356, 477, "reaper_cloth"),   // Dusclops -> Dusknoir
        (366, 367, "deep_sea_tooth"), // Clamperl -> Huntail
        (366, 368, "deep_sea_scale"), // Clamperl -> Gorebyss
        (682, 683, "sachet"),         // Spritzee -> Aromatisse
        (684, 685, "whipped_dream"),  // Swirlix -> Slurpuff
    ];

    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let mut store = Store::open(&paths.db_file, "Red").unwrap();

    for &(from_id, to_id, item_key) in expected_trade_item_evos {
        let sp = dex.get(from_id).unwrap();
        let rule = sp
            .evolutions
            .iter()
            .find(|r| r.to == to_id)
            .unwrap_or_else(|| panic!("missing evolution #{from_id} -> #{to_id}"));
        assert_eq!(rule.trigger, EvolutionTrigger::Item);
        assert_eq!(rule.item.as_deref(), Some(item_key));

        // Link Cable alone must NOT unlock a held-trade-item evolution
        let mut only_cable = BTreeMap::new();
        only_cable.insert("link_cable".to_string(), 1);
        let probe = crate::db::models::CaughtPokemon {
            id: 1,
            species_id: from_id,
            nickname: None,
            level: 10,
            exp: 500,
            is_shiny: false,
            friendship: 50,
            everstone: false,
            caught_at: String::new(),
            caught_via: "poke_ball".to_string(),
        };
        assert!(
            !all_ready_evolutions(&probe, &dex, &only_cable)
                .iter()
                .any(|e| e.to_species_id == to_id),
            "Link Cable must not unlock #{from_id} -> #{to_id}"
        );

        // End-to-end DB evolution using the exact item consumes 1 item and evolves cleanly
        let mon_id: i64 = store
            .transact(|tx| {
                tx.execute(
                    "INSERT INTO pokemon (species_id, nickname, level, exp, is_shiny, friendship, everstone, caught_at, caught_via)
                     VALUES (?1, NULL, 10, 500, 0, 50, 0, '2026-01-01T00:00:00Z', 'poke_ball')",
                    rusqlite::params![from_id as i64],
                )?;
                let id = tx.last_insert_rowid();
                crate::db::add_inventory(tx, item_key, 1)?;
                Ok(id)
            })
            .unwrap();
        let snap_before = store.load_snapshot().unwrap();
        let mon = snap_before
            .box_pokemon
            .iter()
            .find(|m| m.id == mon_id)
            .unwrap();
        let ready = all_ready_evolutions(mon, &dex, &snap_before.inventory);
        let pending = ready
            .iter()
            .find(|e| e.to_species_id == to_id)
            .unwrap_or_else(|| panic!("expected ready evolution #{from_id} -> #{to_id} via {item_key}"));
        assert_eq!(pending.consumed_item.as_deref(), Some(item_key));

        let evolved_name = GameEngine::complete_evolution(&mut store, &dex, pending).unwrap();
        assert_eq!(evolved_name, dex.get(to_id).unwrap().name);
        let snap_after = store.load_snapshot().unwrap();
        assert_eq!(
            snap_after.item_qty(item_key),
            snap_before.item_qty(item_key) - 1
        );
        assert!(snap_after.pokedex.get(&to_id).is_some_and(|e| e.caught));
    }

    // All 10 pure trade evolutions remain on Link Cable
    let expected_pure_trades: HashSet<(u16, u16)> = [
        (64, 65),
        (67, 68),
        (75, 76),
        (93, 94),
        (525, 526),
        (533, 534),
        (588, 589),
        (616, 617),
        (708, 709),
        (710, 711),
    ]
    .into_iter()
    .collect();
    let actual_pure_trades: HashSet<(u16, u16)> = dex
        .all_species_iter()
        .flat_map(|sp| {
            sp.evolutions
                .iter()
                .filter(|r| r.trigger == EvolutionTrigger::LinkCable)
                .map(move |r| (sp.id, r.to))
        })
        .collect();
    assert_eq!(actual_pure_trades, expected_pure_trades);

    // Weighted 50/50 & generation-filtered random evolution drops
    let (core_all, trade_all) = eligible_evolution_drop_pools(&dex);
    assert_eq!(core_all.len(), EVOLUTION_DROP_KEYS.len());
    assert_eq!(trade_all.len(), TRADE_ITEM_DROP_KEYS.len());

    let core_set: HashSet<&str> = EVOLUTION_DROP_KEYS.iter().copied().collect();
    let trade_set: HashSet<&str> = TRADE_ITEM_DROP_KEYS.iter().copied().collect();
    let mut rng = StdRng::seed_from_u64(42);
    let mut core_hits = 0usize;
    let mut trade_hits = 0usize;
    let mut seen_drops = HashSet::new();
    for _ in 0..2000 {
        let drop = roll_evolution_drop(&dex, &mut rng);
        seen_drops.insert(drop);
        if core_set.contains(drop) {
            core_hits += 1;
        } else if trade_set.contains(drop) {
            trade_hits += 1;
        } else {
            panic!("unexpected drop key {drop}");
        }
    }
    assert!(
        (880..=1120).contains(&core_hits) && (880..=1120).contains(&trade_hits),
        "expected ~50/50 split between core ({core_hits}) and trade ({trade_hits})"
    );
    assert_eq!(
        seen_drops.len(),
        EVOLUTION_DROP_KEYS.len() + TRADE_ITEM_DROP_KEYS.len()
    );

    // Gen 1 only: only Kanto core items drop (no Gen 2+ stones or trade items)
    let dex_g1 = Pokedex::load(&[1]).unwrap();
    let (core_g1, trade_g1) = eligible_evolution_drop_pools(&dex_g1);
    assert!(trade_g1.is_empty());
    assert!(!core_g1.contains(&"sun_stone"));
    assert!(!core_g1.contains(&"prism_stone"));
    for _ in 0..200 {
        let drop = roll_evolution_drop(&dex_g1, &mut rng);
        assert!(core_g1.contains(&drop), "Gen 1-only dropped unusable {drop}");
    }

    // Gen 1 + Gen 2: unlocks exactly the 4 Johto trade-held items
    let dex_g12 = Pokedex::load(&[1, 2]).unwrap();
    let (_core_g12, trade_g12) = eligible_evolution_drop_pools(&dex_g12);
    let trade_g12_set: HashSet<&str> = trade_g12.into_iter().collect();
    assert_eq!(
        trade_g12_set,
        HashSet::from(["kings_rock", "metal_coat", "dragon_scale", "upgrade"])
    );

    // Gen 4 only: cross-gen target fallback unlocks the 5 Sinnoh trade-held items
    let dex_g4 = Pokedex::load(&[4]).unwrap();
    let (_core_g4, trade_g4) = eligible_evolution_drop_pools(&dex_g4);
    let trade_g4_set: HashSet<&str> = trade_g4.into_iter().collect();
    assert_eq!(
        trade_g4_set,
        HashSet::from([
            "protector",
            "electirizer",
            "magmarizer",
            "dubious_disc",
            "reaper_cloth",
        ])
    );

    // Gen 7 only (zero item evolutions): graceful fallback without panic
    let dex_g7 = Pokedex::load(&[7]).unwrap();
    for _ in 0..50 {
        let drop = roll_evolution_drop(&dex_g7, &mut rng);
        assert!(core_set.contains(drop));
    }
}

#[test]
fn all_26_pokeballs_mechanics_master_ball_premier_bonus_milestones_and_2x_coins() {
    use crate::data::packs::ALL_GENERATIONS;
    use crate::db::models::WildEncounter;
    use crate::game::encounter::{
        build_catch_context_at, effective_ball_catch_bonus, evaluate_catch_attempt_with_context,
    };
    use crate::game::shop::{
        ItemCategory, SPECIALTY_BALL_DROP_KEYS, all_pokeball_items, total_ball_count,
    };
    use chrono::{Duration as ChronoDuration, Local, Utc};
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    let dex = Pokedex::load(&ALL_GENERATIONS).unwrap();
    let cfg = AppConfig::default();
    let tmp = TempDir::new().unwrap();
    let paths = test_paths(tmp.path());
    let mut store = Store::open(&paths.db_file, "Red").unwrap();

    // 1. All 26 Poké Balls present in SHOP_CATALOG
    let balls: Vec<_> = all_pokeball_items().collect();
    assert_eq!(balls.len(), 26);
    assert_eq!(SPECIALTY_BALL_DROP_KEYS.len(), 22);
    assert!(!SPECIALTY_BALL_DROP_KEYS.contains(&"master_ball"));

    // 2. Context-aware situational bonuses across specialty & Apricorn balls
    let now = Utc::now();
    let make_wild = |species_id: u16, level: u8, is_shiny: bool, age_secs: i64| WildEncounter {
        encounter_id: 1,
        species_id,
        level,
        is_shiny,
        spawned_at: (now - ChronoDuration::seconds(age_secs)).to_rfc3339(),
        source_reason: "test".to_string(),
    };
    let partner = crate::db::models::CaughtPokemon {
        id: 1,
        species_id: 25, // Pikachu (Electric)
        nickname: None,
        level: 40,
        exp: 20000,
        is_shiny: false,
        friendship: 80,
        everstone: false,
        caught_at: String::new(),
        caught_via: "starter".to_string(),
    };

    // Quick Ball: 4.0x within 60s, 1.0x after
    let w_fresh = make_wild(129, 15, false, 20); // Magikarp (Water, Lv 15)
    let ctx_fresh = build_catch_context_at(&w_fresh, &dex, Some(&partner), true, now, 12).unwrap();
    assert_eq!(effective_ball_catch_bonus("quick_ball", &ctx_fresh).multiplier, 4.0);
    assert_eq!(effective_ball_catch_bonus("net_ball", &ctx_fresh).multiplier, 3.5);
    assert_eq!(effective_ball_catch_bonus("dive_ball", &ctx_fresh).multiplier, 3.5);
    assert_eq!(effective_ball_catch_bonus("lure_ball", &ctx_fresh).multiplier, 3.5);
    assert_eq!(effective_ball_catch_bonus("nest_ball", &ctx_fresh).multiplier, 3.2);
    assert_eq!(effective_ball_catch_bonus("repeat_ball", &ctx_fresh).multiplier, 3.5);
    assert_eq!(effective_ball_catch_bonus("level_ball", &ctx_fresh).multiplier, 4.0);
    assert_eq!(effective_ball_catch_bonus("dusk_ball", &ctx_fresh).multiplier, 1.0);

    // Timer Ball scales up near timeout; Quick Ball expires after 60s; Dusk/Moon active at night
    let w_late = make_wild(129, 38, false, 450);
    let ctx_late = build_catch_context_at(&w_late, &dex, Some(&partner), false, now, 22).unwrap();
    assert_eq!(effective_ball_catch_bonus("quick_ball", &ctx_late).multiplier, 1.0);
    assert!(effective_ball_catch_bonus("timer_ball", &ctx_late).multiplier >= 3.4);
    assert_eq!(effective_ball_catch_bonus("dusk_ball", &ctx_late).multiplier, 3.2);
    assert_eq!(effective_ball_catch_bonus("moon_ball", &ctx_late).multiplier, 3.5);
    assert_eq!(effective_ball_catch_bonus("nest_ball", &ctx_late).multiplier, 1.0);
    assert_eq!(effective_ball_catch_bonus("repeat_ball", &ctx_late).multiplier, 1.0);
    assert_eq!(effective_ball_catch_bonus("level_ball", &ctx_late).multiplier, 2.8);

    // Beast Ball (5.0x Ultra Beast / Paradox, 2.5x Legendary), Cherish Ball (3.5x Shiny/Legendary)
    let w_ub = make_wild(793, 50, false, 10); // Nihilego
    let ctx_ub = build_catch_context_at(&w_ub, &dex, Some(&partner), false, now, 12).unwrap();
    assert_eq!(effective_ball_catch_bonus("beast_ball", &ctx_ub).multiplier, 5.0);
    assert_eq!(effective_ball_catch_bonus("cherish_ball", &ctx_ub).multiplier, 3.5);
    assert_eq!(effective_ball_catch_bonus("heavy_ball", &ctx_ub).multiplier, 3.2); // Rock/Poison

    let w_mewtwo = make_wild(150, 70, false, 10); // Mewtwo (Psychic, Legendary)
    let ctx_mewtwo = build_catch_context_at(&w_mewtwo, &dex, Some(&partner), false, now, 12).unwrap();
    assert_eq!(effective_ball_catch_bonus("beast_ball", &ctx_mewtwo).multiplier, 2.5);
    assert_eq!(effective_ball_catch_bonus("dream_ball", &ctx_mewtwo).multiplier, 3.5);
    assert!(effective_ball_catch_bonus("master_ball", &ctx_mewtwo).guaranteed);

    // Love Ball (matches partner Electric type or Fairy), Fast Ball (Electric/Flying), Sport (Bug), Moon family (Clefairy #35)
    let w_pika = make_wild(25, 25, false, 10);
    let ctx_pika = build_catch_context_at(&w_pika, &dex, Some(&partner), false, now, 12).unwrap();
    assert_eq!(effective_ball_catch_bonus("love_ball", &ctx_pika).multiplier, 3.5);
    assert_eq!(effective_ball_catch_bonus("fast_ball", &ctx_pika).multiplier, 3.2);

    let w_clef = make_wild(35, 25, false, 10); // Clefairy (Fairy + Moon Stone family)
    let ctx_clef = build_catch_context_at(&w_clef, &dex, Some(&partner), false, now, 12).unwrap();
    assert_eq!(effective_ball_catch_bonus("moon_ball", &ctx_clef).multiplier, 3.5);
    assert_eq!(effective_ball_catch_bonus("love_ball", &ctx_clef).multiplier, 3.5);

    let w_scyther = make_wild(123, 25, false, 10); // Scyther (Bug/Flying)
    let ctx_scyther = build_catch_context_at(&w_scyther, &dex, Some(&partner), false, now, 12).unwrap();
    assert_eq!(effective_ball_catch_bonus("sport_ball", &ctx_scyther).multiplier, 3.2);
    assert_eq!(effective_ball_catch_bonus("fast_ball", &ctx_scyther).multiplier, 3.2);

    // 3. Master Ball guarantees 100% catch across 100 Mewtwo trials
    let mut rng = StdRng::seed_from_u64(777);
    for _ in 0..100 {
        let out = evaluate_catch_attempt_with_context(&ctx_mewtwo, "master_ball", &mut rng);
        assert!(out.caught && out.shakes == 3);
    }

    // 4. End-to-end DB throw tests: Master Ball protection, non-ball rejection, starting friendship
    GameEngine::choose_starter(&mut store, &dex, 25, None, 99999).unwrap();
    store
        .transact(|tx| {
            tx.execute("DELETE FROM inventory", [])?;
            crate::db::add_inventory(tx, "master_ball", 1)?;
            crate::db::add_inventory(tx, "fire_stone", 1)?;
            crate::db::set_meta(tx, "pokecoins", "5000")?;
            tx.execute(
                "INSERT OR REPLACE INTO wild_encounter (id, encounter_id, species_id, level, is_shiny, spawned_at, source_reason)
                 VALUES (1, 101, 150, 70, 0, ?1, 'test')",
                rusqlite::params![Utc::now().to_rfc3339()],
            )?;
            Ok(())
        })
        .unwrap();

    // Quick Throw must NEVER auto-pick Master Ball!
    let snap_only_master = store.load_snapshot().unwrap();
    assert_eq!(total_ball_count(&snap_only_master.inventory), 1);
    assert_eq!(GameEngine::best_available_ball(&snap_only_master), None);

    // Throwing a non-ball item fails without consuming it
    assert!(GameEngine::throw_ball(&mut store, &dex, "fire_stone").is_err());
    assert_eq!(store.load_snapshot().unwrap().item_qty("fire_stone"), 1);

    // Explicitly throwing Master Ball catches Mewtwo 100% and awards 150P catch bonus
    let coins_pre_catch = store.load_snapshot().unwrap().profile.pokecoins;
    let outcome = GameEngine::throw_ball(&mut store, &dex, "master_ball").unwrap();
    assert!(outcome.caught);
    let snap_caught = store.load_snapshot().unwrap();
    assert_eq!(snap_caught.item_qty("master_ball"), 0);
    assert_eq!(snap_caught.profile.pokecoins, coins_pre_catch + 150);
    let mewtwo = snap_caught
        .box_pokemon
        .iter()
        .find(|m| m.species_id == 150)
        .unwrap();
    assert_eq!(mewtwo.caught_via, "master_ball");
    assert_eq!(mewtwo.friendship, 20);

    // Friend Ball sets starting friendship to 200
    store
        .transact(|tx| {
            crate::db::add_inventory(tx, "friend_ball", 25)?;
            tx.execute(
                "INSERT OR REPLACE INTO wild_encounter (id, encounter_id, species_id, level, is_shiny, spawned_at, source_reason)
                 VALUES (1, 102, 10, 5, 0, ?1, 'test')", // Caterpie (catch_rate 255)
                rusqlite::params![Utc::now().to_rfc3339()],
            )?;
            Ok(())
        })
        .unwrap();
    let mut caught_caterpie = false;
    for _ in 0..25 {
        if GameEngine::throw_ball(&mut store, &dex, "friend_ball")
            .unwrap()
            .caught
        {
            caught_caterpie = true;
            break;
        }
    }
    assert!(caught_caterpie);
    let caterpie = store
        .load_snapshot()
        .unwrap()
        .box_pokemon
        .iter()
        .find(|m| m.species_id == 10)
        .unwrap()
        .clone();
    assert_eq!(caterpie.caught_via, "friend_ball");
    assert_eq!(caterpie.friendship, 200);

    // 5. Cumulative Premier Ball bonus (5 + 5 = 1 free; 10 at once = +1 free)
    let (_, b1) = GameEngine::buy_item_detailed(&mut store, "poke_ball", 5).unwrap();
    assert_eq!(b1, 0);
    assert_eq!(store.load_snapshot().unwrap().item_qty("premier_ball"), 0);
    let (_, b2) = GameEngine::buy_item_detailed(&mut store, "poke_ball", 5).unwrap();
    assert_eq!(b2, 1);
    assert_eq!(store.load_snapshot().unwrap().item_qty("premier_ball"), 1);
    let (_, b3) = GameEngine::buy_item_detailed(&mut store, "poke_ball", 10).unwrap();
    assert_eq!(b3, 1);
    assert_eq!(store.load_snapshot().unwrap().item_qty("premier_ball"), 2);

    // 6. Streak-multiplied 2x coins + 30-day streak & 100-commit Master Ball drops
    let yesterday = (Local::now().date_naive() - ChronoDuration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    store
        .transact(|tx| {
            crate::db::set_meta(tx, "last_active_date", &yesterday)?;
            crate::db::set_meta(tx, "streak_days", "29")?;
            crate::db::set_meta(tx, "total_commits", "99")?;
            Ok(())
        })
        .unwrap();
    let res = GameEngine::award_signal(
        &mut store,
        &dex,
        &cfg,
        "agy",
        TaskSignalKind::GitCommit,
        "Milestone 100th commit on day 30",
    )
    .unwrap();
    assert_eq!(res.streak_days, 30);
    // 30-day streak = max 1.50x multiplier -> 300 * 1.50 = 450P!
    assert_eq!(res.coins_gained, 450);
    // Both 30-day streak AND 100th commit award 1x Master Ball each (= 2 Master Balls)!
    assert_eq!(store.load_snapshot().unwrap().item_qty("master_ball"), 2);
    assert_eq!(
        res.dropped_items
            .iter()
            .filter(|(k, _)| k == "master_ball")
            .map(|(_, q)| *q)
            .sum::<u32>(),
        2
    );

    // Verify all 26 Poké Balls have distinct ItemCategory::PokeBall entries
    for ball in all_pokeball_items() {
        assert_eq!(ball.category, ItemCategory::PokeBall);
    }
}

mod audit;
