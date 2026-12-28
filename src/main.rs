use anyhow::{Context, Result, bail};
use poke_core::cli::{Cli, Command, HooksAction, PacksAction, StartupAction};
use poke_core::config::{AppConfig, AppPaths};
use poke_core::data::Pokedex;
use poke_core::data::packs::{
    GENERATIONS, fetch_and_cache_pack, find_missing_pack_sprites, is_pack_cached,
    repair_missing_pack_sprites,
};
use poke_core::sprites::SpriteBank;
use poke_core::db::Store;
use poke_core::game::encounter::{format_countdown, wild_remaining_secs};
use poke_core::game::shop::format_price;
use poke_core::game::{GameEngine, exp_progress_in_level};
use poke_core::pet;
use poke_core::pet::speech::{TaskSpeechEvent, random_task_speech};
use poke_core::signals::CompanionMood;
use poke_core::signals::hooks::{
    install_integrations, print_hooks_status, render_shell_init, uninstall_integrations,
};
use poke_core::startup;
use poke_core::signals::task_context::{PinnedTask, SessionTaskTracker, TaskPhase, TaskUpdate};
use poke_core::ui::box_view::run_standalone_box;
use poke_core::ui::card::render_trainer_card_ansi;
use poke_core::ui::dex_view::run_standalone_dex;
use poke_core::ui::launcher::{LauncherChoice, run_launcher};
use poke_core::ui::mart_view::run_standalone_mart;
use poke_core::ui::session::{run_floating_pet_session, run_wrapped_session};
use poke_core::ui::starter::run_starter_picker;
use std::io::{self, IsTerminal, Read, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn main() -> Result<()> {
    let cli = Cli::parse_from_env();

    // Pure stdout commands that don't require reading or creating config files
    if let Some(Command::Init { shell }) = &cli.command {
        println!("{}", render_shell_init(*shell));
        return Ok(());
    }

    // Bare `poke` (without `--cli`) opens the native GUI in desktop builds;
    // in CLI-only builds (`--no-default-features`), bare `poke` defaults to the terminal launcher.
    if matches!(cli.command, Some(Command::GuiInternal)) {
        #[cfg(feature = "desktop")]
        {
            return poke_core::run_gui_app();
        }
        #[cfg(not(feature = "desktop"))]
        {
            bail!(
                "This `poke` binary was built without the `desktop` GUI feature. Install `poke-gui` or rebuild with `--features desktop`."
            );
        }
    }

    #[cfg(feature = "desktop")]
    if cli.command.is_none() && !cli.cli {
        return poke_core::run_gui_app();
    }

    let paths = AppPaths::resolve()?;

    // Configure OS login startup (does not need Pokedex or SQLite initialization)
    if let Some(Command::Startup { action }) = &cli.command {
        match action {
            StartupAction::Status => startup::print_startup_status(),
            StartupAction::Enable => {
                let st = startup::enable_startup()?;
                println!("Enabled Launch at Startup ({}).", st.mechanism);
                println!("  Location : {}", st.location);
                if let Some(cmd) = st.command {
                    println!("  Command  : {cmd}");
                }
            }
            StartupAction::Disable => {
                let st = startup::disable_startup()?;
                println!("Disabled Launch at Startup ({}).", st.mechanism);
                if !st.location.is_empty() {
                    println!("  Location : {}", st.location);
                }
            }
        }
        return Ok(());
    }

    // Launch or stop the native floating desktop pet & Menu Bar / System Tray GUI
    // (does not need Pokedex or SQLite initialization)
    if let Some(Command::Pet { stop, hub }) = cli.command {
        if stop {
            pet::stop_gui_process(&paths)?;
            println!("Closed native Poke Companion GUI.");
        } else if hub {
            pet::ensure_gui_running_and_focus_hub(&paths)?;
            println!("Opened Poke Companion Trainer Hub!");
        } else {
            pet::ensure_gui_running(&paths)?;
            println!(
                "Native Poke Companion GUI launched! Look for the floating Pokemon pet and Menu Bar / System Tray icon."
            );
        }
        return Ok(());
    }

    let mut config = AppConfig::load_or_create(&paths)?;

    match &cli.command {
        Some(Command::Integrations { action }) | Some(Command::Hooks { action }) => {
            match action {
                HooksAction::Status => print_hooks_status()?,
                HooksAction::Install { provider } => install_integrations(provider.as_deref())?,
                HooksAction::Uninstall { provider } => uninstall_integrations(provider.as_deref())?,
            }
            return Ok(());
        }
        Some(Command::Packs { action }) => {
            return handle_packs_command(action, &mut config, &paths);
        }
        Some(Command::Task { clear, text }) => {
            return handle_task_command(*clear, text, &config, &paths);
        }
        Some(Command::HookEmit {
            event,
            auto_launch,
            json_ack,
            ..
        }) if event == "session-start" => {
            if *auto_launch
                && config.connections.auto_launch_on_ai_session
                && !auto_launch_disabled_by_env()
            {
                let _ = pet::launch_gui_detached_if_not_running(&paths);
            }
            if *json_ack {
                println!("{{}}");
            }
            return Ok(());
        }
        _ => {}
    }

    let pokedex = Pokedex::load(&paths.packs_dir, &config.gameplay.enabled_generations)?;
    let mut store = Store::open(&paths.db_file, &config.trainer_name)?;

    // Internal fast hook endpoint (`poke hook-emit --provider claude --event stop`)
    if let Some(Command::HookEmit {
        provider,
        event,
        detail,
        auto_launch,
        json_ack,
        payload,
    }) = cli.command
    {
        let stdin_payload = if payload.is_none() {
            read_optional_hook_stdin()
        } else {
            None
        };
        let cwd = std::env::current_dir().ok();
        let Some(sig) = poke_core::signals::hooks::resolve_hook_emit_with_context(
            &provider,
            &event,
            detail.as_deref(),
            payload.as_deref(),
            stdin_payload.as_deref(),
            cwd.as_deref(),
            config.hud.custom_ticket_pattern.as_deref(),
        ) else {
            if json_ack {
                println!("{{}}");
            }
            return Ok(());
        };

        // Optional fallback auto-launch (e.g. Codex `notify` first turn of a new thread).
        // Deduplicated per privacy-safe hashed session key so closing the pet mid-thread stays closed.
        if auto_launch
            && config.connections.auto_launch_on_ai_session
            && !auto_launch_disabled_by_env()
        {
            let should_launch = sig
                .session_key
                .as_deref()
                .map(|sk| pet::record_auto_launch_session_if_new(&paths, sk))
                .unwrap_or(true);
            if should_launch {
                let _ = pet::launch_gui_detached_if_not_running(&paths);
            }
        }

        let now = Instant::now();
        let mut tracker = SessionTaskTracker::new(config.hud.custom_ticket_pattern.clone());
        tracker.set_pinned_task(pet::load_pinned_task(&paths));

        // Non-EXP prompt/snag hook events update ephemeral speech without inflating EXP.
        if event == "prompt" || event == "snag" {
            if config.hud.pet_speech
                && config.hud.task_aware_speech
                && let Some(ref upd) = sig.task_update
            {
                let (task_ctx, should_speak) = tracker.observe(upd, now);
                if should_speak {
                    let ptype = store
                        .load_snapshot()
                        .ok()
                        .and_then(|s| s.active_partner)
                        .and_then(|p| pokedex.get(p.species_id))
                        .map(|sp| sp.primary_type());
                    let speech_ev = if upd.phase == TaskPhase::HitSnag {
                        TaskSpeechEvent::HitSnag { ctx: &task_ctx }
                    } else {
                        TaskSpeechEvent::Starting { ctx: &task_ctx }
                    };
                    let (line, tone) = random_task_speech(speech_ev, ptype);
                    let display = tracker.active_display(now);
                    let _ = pet::write_cli_mood_with_task(
                        &paths,
                        &provider,
                        CompanionMood::Thinking,
                        Some(line),
                        tone,
                        display.as_ref().map(|d| d.label.clone()),
                        display.and_then(|d| d.ticket),
                    );
                }
            }
            if json_ack {
                println!("{{}}");
            }
            return Ok(());
        }

        let res = GameEngine::award_signal_event(&mut store, &pokedex, &config, &sig)?;
        if res.exp_gained > 0 {
            let ptype = res
                .partner_species_id
                .and_then(|id| pokedex.get(id))
                .map(|s| s.primary_type());
            let task_ctx = sig.task_update.as_ref().map(|upd| tracker.observe(upd, now).0);
            let (toast, mood, tone) = pet::speech_from_award_with_task(
                &res,
                Some(sig.kind),
                task_ctx.as_ref(),
                ptype,
                &pokedex,
                &config,
            );
            let display = tracker.active_display(now);
            let _ = pet::write_cli_mood_with_task(
                &paths,
                &provider,
                mood,
                toast,
                tone,
                display.as_ref().map(|d| d.label.clone()),
                display.and_then(|d| d.ticket),
            );
        }
        if json_ack {
            println!("{{}}");
        }
        return Ok(());
    }

    // Reset Everything (`poke reset [--all] [--yes]`)
    if let Some(Command::Reset { all, yes }) = cli.command {
        if !yes {
            if all {
                println!(
                    "FULL FACTORY RESET: This will wipe all caught Pokemon, Pokedex, Inventory, EXP, Coins, Streak, Settings, App Connections, and cached Gen 2-9 packs."
                );
            } else {
                println!(
                    "RESET SAVE: This will wipe all caught Pokemon, Pokedex, Inventory, EXP, Coins, Streak, and Activity Log so you can choose a new starter."
                );
                println!("(Settings, App Connections, and cached Gen 2-9 packs are preserved. Pass --all for a full factory reset.)");
            }
            print!("Type 'y' to confirm reset [y/N]: ");
            io::stdout().flush()?;
            let mut input = String::new();
            io::stdin().read_line(&mut input)?;
            let ans = input.trim().to_ascii_lowercase();
            if ans != "y" && ans != "yes" {
                println!("Reset cancelled.");
                return Ok(());
            }
        }
        GameEngine::reset_save(&mut store, &paths, &mut config, all)?;
        println!("Save reset complete! Ready to choose a brand new starter.");
        if cli.cli {
            let _ = run_starter_picker(&mut store, &pokedex, &config)?;
        }
        return Ok(());
    }

    // Non-interactive inspection commands
    match &cli.command {
        Some(Command::Status) => {
            print_status(&mut store, &pokedex, &paths)?;
            return Ok(());
        }
        Some(Command::Log { limit }) => {
            print_activity_log(&store, *limit)?;
            return Ok(());
        }
        Some(Command::Card) => {
            let snap = store.load_snapshot()?;
            print!("{}", render_trainer_card_ansi(&snap, &pokedex, &config));
            return Ok(());
        }
        _ => {}
    }

    // Ensure trainer has chosen a starter before interactive CLI screens
    if !store.has_active_partner()? {
        let chosen = run_starter_picker(&mut store, &pokedex, &config)?;
        if !chosen {
            return Ok(());
        }
    }

    let cwd = std::env::current_dir().context("Failed to get current working directory")?;
    let use_floating = !cli.tui && config.hud.use_floating_pet && pet::is_floating_supported();

    let mut run_cli = |provider: &str, program_override: Option<&str>, args: &[String]| -> Result<()> {
        let program = program_override
            .map(String::from)
            .unwrap_or_else(|| config.resolve_cli_bin(provider));
        let code = if use_floating {
            run_floating_pet_session(
                provider,
                &program,
                args,
                cwd.clone(),
                &mut store,
                &pokedex,
                &config,
                &paths,
            )?
        } else {
            run_wrapped_session(
                provider,
                &program,
                args,
                cwd.clone(),
                &mut store,
                &pokedex,
                &mut config,
                &paths,
            )?
        };
        if code != 0 {
            std::process::exit(code);
        }
        Ok(())
    };

    match cli.command {
        None => loop {
            match run_launcher(&mut store, &pokedex, &mut config, &paths)? {
                LauncherChoice::LaunchGui => {
                    drop(store);
                    #[cfg(feature = "desktop")]
                    {
                        return poke_core::run_gui_app();
                    }
                    #[cfg(not(feature = "desktop"))]
                    {
                        return pet::ensure_gui_running(&paths);
                    }
                }
                LauncherChoice::ResetRequested => {
                    let chosen = run_starter_picker(&mut store, &pokedex, &config)?;
                    if !chosen {
                        break;
                    }
                }
                LauncherChoice::LaunchCli {
                    provider,
                    program,
                    args,
                    cwd: chosen_cwd,
                } => {
                    let launch_floating =
                        !cli.tui && config.hud.use_floating_pet && pet::is_floating_supported();
                    let code = if launch_floating {
                        run_floating_pet_session(
                            &provider,
                            &program,
                            &args,
                            chosen_cwd,
                            &mut store,
                            &pokedex,
                            &config,
                            &paths,
                        )?
                    } else {
                        run_wrapped_session(
                            &provider,
                            &program,
                            &args,
                            chosen_cwd,
                            &mut store,
                            &pokedex,
                            &mut config,
                            &paths,
                        )?
                    };
                    if code != 0 {
                        std::process::exit(code);
                    }
                    break;
                }
                LauncherChoice::PrintCard => {
                    let snap = store.load_snapshot()?;
                    print!("{}", render_trainer_card_ansi(&snap, &pokedex, &config));
                    break;
                }
                LauncherChoice::Quit => break,
            }
        },
        Some(Command::Claude { args }) => run_cli("claude", None, &args)?,
        Some(Command::Codex { args }) => run_cli("codex", None, &args)?,
        Some(Command::Agy { args }) => run_cli("agy", None, &args)?,
        Some(Command::Gemini { args }) => run_cli("gemini", None, &args)?,
        Some(Command::Run { cmd, args }) => run_cli(&cmd, Some(&cmd), &args)?,
        Some(Command::Box) => run_standalone_box(&mut store, &pokedex, &config)?,
        Some(Command::Dex) => run_standalone_dex(&mut store, &pokedex)?,
        Some(Command::Mart) => run_standalone_mart(&mut store, &config)?,
        Some(
            Command::Card
            | Command::Status
            | Command::Log { .. }
            | Command::Init { .. }
            | Command::Startup { .. }
            | Command::Integrations { .. }
            | Command::Hooks { .. }
            | Command::Packs { .. }
            | Command::Task { .. }
            | Command::HookEmit { .. }
            | Command::Pet { .. }
            | Command::Reset { .. }
            | Command::GuiInternal,
        ) => unreachable!(),
    }

    Ok(())
}

fn print_status(store: &mut Store, pokedex: &Pokedex, paths: &AppPaths) -> Result<()> {
    let _ = GameEngine::expire_wild_encounter_if_needed(store, pokedex);
    let summary = store.load_status_summary()?;
    let p = &summary.profile;
    match &summary.active_partner {
        Some(partner) => {
            let sp_name = pokedex
                .get(partner.species_id)
                .map(|s| s.name.as_str())
                .unwrap_or("Pokemon");
            let (into, span) = exp_progress_in_level(partner);
            println!(
                "Partner : {} ({}){}  Lv.{}  ({into}/{span} XP)",
                partner.display_name(sp_name),
                sp_name,
                if partner.is_shiny { " ★SHINY" } else { "" },
                partner.level
            );
        }
        None => println!("Partner : None (run `poke` to open the GUI Starter Picker!)"),
    }
    println!(
        "Trainer : {}  |  Coins: {}  |  Streak: {}d (best {}d)",
        p.name,
        format_price(p.pokecoins),
        p.streak_days,
        p.best_streak
    );
    println!(
        "Pokedex : {}/{} caught ({} seen, ★{} shiny)  |  Box: {} Pokemon",
        summary.caught_species_count,
        pokedex.count(),
        summary.seen_species_count,
        summary.shiny_species_count,
        summary.box_count
    );
    println!(
        "GUI Pet : {}  (active CLI sessions: {})",
        if pet::is_pet_running(paths) { "running" } else { "stopped" },
        pet::SessionLease::active_count(paths)
    );
    if let Some(pin) = pet::load_pinned_task(paths) {
        println!("Task    : {} (pinned)", pin.display_label());
    }
    if let Some(wild) = &summary.wild_encounter {
        let wname = pokedex
            .get(wild.species_id)
            .map(|s| s.name.as_str())
            .unwrap_or("Pokemon");
        let rem_str = wild_remaining_secs(wild, pokedex)
            .map(|s| format!(" — flees in {}", format_countdown(s)))
            .unwrap_or_default();
        println!(
            "Wild    : {}{wname} (Lv.{}) waiting in tall grass{rem_str}!",
            if wild.is_shiny { "★SHINY " } else { "" },
            wild.level
        );
    }
    Ok(())
}

fn print_activity_log(store: &Store, limit: usize) -> Result<()> {
    let records = store.load_activity(limit.clamp(1, 100))?;
    if records.is_empty() {
        println!(
            "No activity recorded yet. Launch `poke` to connect desktop AI apps, or wrap a CLI with `poke claude`, `poke codex`, `poke agy`, or `poke gemini`!"
        );
        return Ok(());
    }
    println!(
        "\x1b[1;33mRecent Poke Activity (latest {}):\x1b[0m",
        records.len()
    );
    for rec in records {
        let ts = rec
            .created_at
            .get(0..19)
            .unwrap_or(&rec.created_at)
            .replace('T', " ");
        let xp = if rec.exp_awarded > 0 {
            format!("\x1b[36m+{:<4}XP\x1b[0m", rec.exp_awarded)
        } else {
            "       ".to_string()
        };
        let coins = if rec.coins_awarded > 0 {
            format!("\x1b[33m+{:<6}\x1b[0m", format_price(rec.coins_awarded))
        } else if rec.coins_awarded < 0 {
            format!("\x1b[31m{:<7}\x1b[0m", format_price(rec.coins_awarded))
        } else {
            "       ".to_string()
        };
        println!(
            "  \x1b[90m{ts}\x1b[0m  [{:<14}]  {xp}  {coins}  {}",
            rec.provider, rec.summary
        );
    }
    Ok(())
}

fn read_optional_hook_stdin() -> Option<String> {
    if io::stdin().is_terminal() {
        return None;
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = String::new();
        if io::stdin().take(65_536).read_to_string(&mut buf).is_ok() {
            let _ = tx.send(buf);
        }
    });
    rx.recv_timeout(Duration::from_millis(50))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| s.starts_with('{'))
}

fn handle_task_command(
    clear: bool,
    text: &[String],
    config: &AppConfig,
    paths: &AppPaths,
) -> Result<()> {
    if clear {
        pet::clear_pinned_task(paths)?;
        println!("Cleared pinned task.");
        return Ok(());
    }

    if text.is_empty() {
        match pet::load_pinned_task(paths) {
            Some(pin) => {
                println!("Pinned task: {}", pin.display_label());
                if let Some(ref tk) = pin.ticket {
                    println!("  Ticket : {tk}");
                }
                if let Some(ref tp) = pin.topic {
                    println!("  Topic  : {tp}");
                }
                println!("Use `poke task --clear` to unpin.");
            }
            None => {
                println!("No task is currently pinned.");
                println!("Usage: poke task PROJ-123 fix OAuth token refresh");
                println!("       poke task --clear");
            }
        }
        return Ok(());
    }

    let joined = text.join(" ");
    let Some(pin) = PinnedTask::from_input(
        &joined,
        config.hud.custom_ticket_pattern.as_deref(),
        pet::now_ms(),
    ) else {
        println!("Task description was empty after sanitization.");
        return Ok(());
    };
    pet::save_pinned_task(paths, &pin)?;
    println!("Pinned task: {}", pin.display_label());

    // Notify running floating pet immediately if available
    if config.hud.pet_speech && config.hud.task_aware_speech {
        let pokedex = Pokedex::load(&paths.packs_dir, &config.gameplay.enabled_generations).ok();
        let ptype = Store::open(&paths.db_file, &config.trainer_name)
            .ok()
            .and_then(|s| s.load_snapshot().ok())
            .and_then(|snap| snap.active_partner)
            .and_then(|p| pokedex.as_ref().and_then(|dex| dex.get(p.species_id)))
            .map(|sp| sp.primary_type());
        let now = Instant::now();
        let mut tracker = SessionTaskTracker::new(config.hud.custom_ticket_pattern.clone());
        tracker.set_pinned_task(Some(pin.clone()));
        let upd = TaskUpdate {
            provider: "pinned".to_string(),
            session_key: None,
            phase: TaskPhase::Starting,
            ticket: pin.ticket.clone(),
            topic: pin.topic.clone(),
            action: None,
            snag: None,
            commit_subject: None,
            cwd_hint: None,
        };
        let (ctx, _) = tracker.observe(&upd, now);
        let (line, tone) = random_task_speech(TaskSpeechEvent::Starting { ctx: &ctx }, ptype);
        let _ = pet::write_cli_mood_with_task(
            paths,
            "pinned",
            CompanionMood::Thinking,
            Some(line),
            tone,
            Some(pin.display_label()),
            pin.ticket.clone(),
        );
    }

    Ok(())
}

fn handle_packs_command(
    action: &PacksAction,
    config: &mut AppConfig,
    paths: &AppPaths,
) -> Result<()> {
    match action {
        PacksAction::List => {
            println!("Pokemon Generation Packs:");
            for g in GENERATIONS {
                let enabled = config.gameplay.enabled_generations.contains(&g.gen_num);
                let cached = is_pack_cached(&paths.packs_dir, g.gen_num);
                let state = if g.bundled {
                    "bundled offline (always enabled)"
                } else if enabled && cached {
                    "enabled (cached locally)"
                } else if cached {
                    "disabled (cached locally)"
                } else {
                    "available (`poke packs enable <N>`)"
                };
                println!(
                    "  Gen {} ({:<6} #{:03}-#{:04}): {}",
                    g.gen_num, g.region, g.start_id, g.end_id, state
                );
            }
        }
        PacksAction::Enable { gen_num } => {
            if !(2..=9).contains(gen_num) {
                bail!("Generation pack must be between 2 and 9 (Gen 1 is bundled offline).");
            }
            if !is_pack_cached(&paths.packs_dir, *gen_num) {
                println!("Fetching & caching Generation {gen_num} metadata and pixel sprites...");
                fetch_and_cache_pack(&paths.packs_dir, *gen_num, |cur, total, label| {
                    if cur.is_multiple_of(15) || cur == total {
                        println!("  [{cur}/{total}] cached {label}...");
                    }
                })?;
            }
            if !config.gameplay.enabled_generations.contains(gen_num) {
                config.gameplay.enabled_generations.push(*gen_num);
                config.gameplay.enabled_generations.sort();
                config.save(paths)?;
            }
            println!("Generation {gen_num} pack enabled!");
        }
        PacksAction::Disable { gen_num } => {
            if *gen_num == 1 {
                bail!("Generation 1 is bundled offline and cannot be disabled.");
            }
            config
                .gameplay
                .enabled_generations
                .retain(|&g| g != *gen_num);
            config.save(paths)?;
            println!("Generation {gen_num} pack disabled (cached files preserved).");
        }
        PacksAction::Repair => {
            let sprites = SpriteBank::load(&paths.packs_dir, &config.gameplay.enabled_generations)?;
            let missing_by_gen = find_missing_pack_sprites(
                &paths.packs_dir,
                &config.gameplay.enabled_generations,
                &sprites,
            );
            if missing_by_gen.is_empty() {
                println!("All enabled generation packs have 100% of their sprites cached!");
            } else {
                for (gen_num, missing) in missing_by_gen {
                    println!(
                        "Repairing {} missing sprite variants in Generation {gen_num}...",
                        missing.len()
                    );
                    let fixed =
                        repair_missing_pack_sprites(&paths.packs_dir, gen_num, &missing, |c, t| {
                            if c.is_multiple_of(15) || c == t {
                                println!("  [{c}/{t}] fetched missing sprites...");
                            }
                        })?;
                    println!("Repaired {fixed} sprites in Generation {gen_num}!");
                }
            }
        }
    }
    Ok(())
}

fn auto_launch_disabled_by_env() -> bool {
    std::env::var("POKE_DISABLE_AUTO_LAUNCH")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}
