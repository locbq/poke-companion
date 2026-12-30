use anyhow::{Context, Result};
use poke_core::cli::{Cli, Command, HooksAction, PacksAction, StartupAction};
use poke_core::config::{AppConfig, AppPaths};
use poke_core::data::Pokedex;
use poke_core::data::packs::{ALL_GENERATIONS, GENERATIONS};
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

const MAX_HOOK_STDIN_BYTES: u64 = 2 * 1024 * 1024;
const HOOK_STDIN_TIMEOUT: Duration = Duration::from_millis(200);

fn main() {
    let code = match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("Error: {err:?}");
            1
        }
    };
    if code != 0 {
        let _ = io::stdout().flush();
        let _ = io::stderr().flush();
        std::process::exit(code);
    }
}

#[cfg(any(feature = "desktop", test))]
fn should_launch_desktop_gui(cli: &Cli) -> bool {
    cli.command.is_none() && !cli.cli && !cli.tui
}

fn run() -> Result<i32> {
    let cli = Cli::parse_from_env();

    // Pure stdout commands that don't require reading or creating config files
    if let Some(Command::Init { shell }) = &cli.command {
        println!("{}", render_shell_init(*shell));
        return Ok(0);
    }

    // Bare `poke` (without `--cli` or `--tui`) opens the native GUI in desktop builds;
    // in CLI-only builds (`--no-default-features`), bare `poke` defaults to the terminal launcher.
    if matches!(cli.command, Some(Command::GuiInternal)) {
        #[cfg(feature = "desktop")]
        {
            poke_core::run_gui_app()?;
            return Ok(0);
        }
        #[cfg(not(feature = "desktop"))]
        {
            anyhow::bail!(
                "This `poke` binary was built without the `desktop` GUI feature. Install `poke-gui` or rebuild with `--features desktop`."
            );
        }
    }

    #[cfg(feature = "desktop")]
    if should_launch_desktop_gui(&cli) {
        poke_core::run_gui_app()?;
        return Ok(0);
    }

    // Internal fast hook endpoint (`poke hook-emit --provider claude --event stop`).
    // When `--json-ack` is set (e.g. Antigravity IDE hooks), never fail the host IDE hook:
    // always print `{}` and exit 0 even if config, Pokedex, or SQLite initialization errors.
    if let Some(Command::HookEmit {
        provider,
        event,
        detail,
        auto_launch,
        json_ack,
        payload,
    }) = cli.command
    {
        let res = handle_hook_emit(
            &provider,
            &event,
            detail.as_deref(),
            auto_launch,
            payload.as_deref(),
        );
        if json_ack {
            println!("{{}}");
            return Ok(0);
        }
        res?;
        return Ok(0);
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
        return Ok(0);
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
        return Ok(0);
    }

    let mut config = AppConfig::load_or_create(&paths)?;

    match &cli.command {
        Some(Command::Integrations { action }) | Some(Command::Hooks { action }) => {
            match action {
                HooksAction::Status => print_hooks_status()?,
                HooksAction::Install { provider } => {
                    println!("{}", install_integrations(provider.as_deref())?)
                }
                HooksAction::Uninstall { provider } => {
                    println!("{}", uninstall_integrations(provider.as_deref())?)
                }
            }
            return Ok(0);
        }
        Some(Command::Packs { action }) => {
            handle_packs_command(action, &mut config, &paths)?;
            return Ok(0);
        }
        Some(Command::Task { clear, text }) => {
            handle_task_command(*clear, text, &config, &paths)?;
            return Ok(0);
        }
        _ => {}
    }

    let mut store = Store::open(&paths.db_file, &config.trainer_name)?;

    // Activity log inspection does not require loading the 1,025-species Pokedex.
    if let Some(Command::Log { limit }) = &cli.command {
        print_activity_log(&store, *limit)?;
        return Ok(0);
    }

    // Reset Everything (`poke reset [--all] [--yes] [--cli]`)
    // Avoids loading Pokedex when resetting without `--cli`.
    if let Some(Command::Reset {
        all,
        yes,
        cli: reset_cli,
    }) = cli.command
    {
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
                return Ok(0);
            }
        }
        GameEngine::reset_save(&mut store, &paths, &mut config, all)?;
        println!("Save reset complete! Ready to choose a brand new starter.");
        if cli.cli || reset_cli {
            let fresh_dex = Pokedex::load(&config.gameplay.enabled_generations)?;
            let _ = run_starter_picker(&mut store, &fresh_dex, &config)?;
        }
        return Ok(0);
    }

    let mut pokedex = Pokedex::load(&config.gameplay.enabled_generations)?;

    // Non-interactive inspection commands
    match &cli.command {
        Some(Command::Status) => {
            print_status(&mut store, &pokedex, &paths)?;
            return Ok(0);
        }
        Some(Command::Card) => {
            let snap = store.load_snapshot()?;
            print!("{}", render_trainer_card_ansi(&snap, &pokedex, &config));
            return Ok(0);
        }
        _ => {}
    }

    // Ensure trainer has chosen a starter before interactive CLI screens
    if !store.has_active_partner()? {
        let chosen = run_starter_picker(&mut store, &pokedex, &config)?;
        if !chosen {
            return Ok(0);
        }
    }

    let cwd = std::env::current_dir().context("Failed to get current working directory")?;
    let use_floating = !cli.tui && config.hud.use_floating_pet && pet::is_floating_supported();

    let mut run_cli =
        |provider: &str, program_override: Option<&str>, args: &[String]| -> Result<i32> {
            let program = program_override
                .map(String::from)
                .unwrap_or_else(|| config.resolve_cli_bin(provider));
            if use_floating {
                run_floating_pet_session(
                    provider,
                    &program,
                    args,
                    cwd.clone(),
                    &mut store,
                    &pokedex,
                    &config,
                    &paths,
                )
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
                )
            }
        };

    match cli.command {
        None => loop {
            match run_launcher(&mut store, &pokedex, &mut config, &paths)? {
                LauncherChoice::LaunchGui => {
                    drop(store);
                    #[cfg(feature = "desktop")]
                    {
                        poke_core::run_gui_app()?;
                        return Ok(0);
                    }
                    #[cfg(not(feature = "desktop"))]
                    {
                        pet::ensure_gui_running(&paths)?;
                        return Ok(0);
                    }
                }
                LauncherChoice::ResetRequested => {
                    pokedex = Pokedex::load(&config.gameplay.enabled_generations)?;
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
                    return Ok(code);
                }
                LauncherChoice::PrintCard => {
                    let snap = store.load_snapshot()?;
                    print!("{}", render_trainer_card_ansi(&snap, &pokedex, &config));
                    break;
                }
                LauncherChoice::Quit => break,
            }
        },
        Some(Command::Claude { args }) => return run_cli("claude", None, &args),
        Some(Command::Codex { args }) => return run_cli("codex", None, &args),
        Some(Command::Agy { args }) => return run_cli("agy", None, &args),
        Some(Command::Gemini { args }) => return run_cli("gemini", None, &args),
        Some(Command::Run { cmd, args }) => return run_cli(&cmd, Some(&cmd), &args),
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

    Ok(0)
}

fn active_partner_types(
    paths: &AppPaths,
    config: &AppConfig,
) -> Vec<poke_core::data::species::PokemonType> {
    if !paths.db_file.exists() {
        return Vec::new();
    }
    let Some(species_id) = Store::open(&paths.db_file, &config.trainer_name)
        .ok()
        .and_then(|s| s.active_partner_species_id().ok().flatten())
    else {
        return Vec::new();
    };
    Pokedex::types_for_species(species_id).unwrap_or_default()
}

fn hook_enabled(config: &AppConfig, provider: &str) -> bool {
    let connections = &config.connections;
    match poke_core::signals::hooks::normalize_integration_provider(provider) {
        Some("agy") => connections.antigravity,
        Some("claude") => connections.claude_code,
        Some("gemini") => connections.gemini,
        Some("codex") => connections.codex,
        _ => true,
    }
}

fn handle_hook_emit(
    provider: &str,
    event: &str,
    detail: Option<&str>,
    auto_launch: bool,
    payload: Option<&str>,
) -> Result<()> {
    let paths = AppPaths::resolve()?;
    let config = AppConfig::load_or_create(&paths)?;
    if !hook_enabled(&config, provider) {
        return Ok(());
    }
    let stdin_payload = if payload.is_none() {
        match read_optional_hook_stdin() {
            Ok(data) => data,
            Err(_) => return Ok(()),
        }
    } else {
        None
    };
    handle_hook_emit_with_paths(
        &paths,
        &config,
        provider,
        event,
        detail,
        auto_launch,
        payload,
        stdin_payload.as_deref(),
    )
}

#[allow(clippy::too_many_arguments)]
fn handle_hook_emit_with_paths(
    paths: &AppPaths,
    config: &AppConfig,
    provider: &str,
    event: &str,
    detail: Option<&str>,
    auto_launch: bool,
    payload: Option<&str>,
    stdin_payload: Option<&str>,
) -> Result<()> {
    if !hook_enabled(config, provider)
        || payload
            .or(stdin_payload)
            .is_some_and(|s| s.len() as u64 > MAX_HOOK_STDIN_BYTES)
    {
        return Ok(());
    }
    if event == "session-start" {
        if let Some(input) = payload.or(stdin_payload)
            && !matches!(
                serde_json::from_str::<serde_json::Value>(input),
                Ok(serde_json::Value::Object(_))
            )
        {
            return Ok(());
        }
        if auto_launch
            && config.connections.auto_launch_on_ai_session
            && !auto_launch_disabled_by_env()
        {
            let _ = pet::launch_gui_detached_if_not_running(paths);
        }
        return Ok(());
    }

    // Parse & resolve hook payload BEFORE opening SQLite or parsing the 1,025-species Pokedex
    // so irrelevant/malformed hooks exit immediately with zero DB or JSON work.
    let cwd = std::env::current_dir().ok();
    let Some(sig) = poke_core::signals::hooks::resolve_hook_emit_with_context(
        provider,
        event,
        detail,
        payload,
        stdin_payload,
        cwd.as_deref(),
        config.hud.custom_ticket_pattern.as_deref(),
    ) else {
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
            .map(|sk| pet::record_auto_launch_session_if_new(paths, sk))
            .unwrap_or(true);
        if should_launch {
            let _ = pet::launch_gui_detached_if_not_running(paths);
        }
    }

    let now = Instant::now();
    let mut tracker = SessionTaskTracker::new(config.hud.custom_ticket_pattern.clone());
    tracker.set_pinned_task(pet::load_pinned_task(paths));

    // Non-EXP prompt/snag hook events (including failed tool hooks whose resolved phase is
    // `TaskPhase::HitSnag`) update ephemeral speech without inflating EXP, using lightweight
    // `active_partner_species_id` + single-species type lookup instead of full snapshot/Pokedex.
    if is_non_exp_hook_speech_event(event, &sig) {
        if config.hud.pet_speech
            && config.hud.task_aware_speech
            && let Some(ref upd) = sig.task_update
        {
            let (task_ctx, should_speak) = tracker.observe(upd, now);
            if should_speak {
                let ptypes = active_partner_types(paths, config);
                let speech_ev = if upd.phase == TaskPhase::HitSnag {
                    TaskSpeechEvent::HitSnag { ctx: &task_ctx }
                } else {
                    TaskSpeechEvent::Starting { ctx: &task_ctx }
                };
                let (line, tone) = random_task_speech(speech_ev, &ptypes);
                let display = tracker.active_display(now);
                let _ = pet::write_cli_mood_with_task(
                    paths,
                    provider,
                    CompanionMood::Thinking,
                    Some(line),
                    tone,
                    display.as_ref().map(|d| d.label.clone()),
                    display.and_then(|d| d.ticket),
                );
            }
        }
        return Ok(());
    }

    let mut store = Store::open(&paths.db_file, &config.trainer_name)?;
    let pokedex = Pokedex::load(&config.gameplay.enabled_generations)?;
    let res = GameEngine::award_signal_event(&mut store, &pokedex, config, &sig)?;
    if res.exp_gained > 0 {
        let ptypes = res
            .partner_species_id
            .and_then(|id| pokedex.get(id))
            .map(|s| s.types.as_slice())
            .unwrap_or(&[]);
        let task_ctx = sig.task_update.as_ref().map(|upd| tracker.observe(upd, now).0);
        let (toast, mood, tone) = pet::speech_from_award_with_task(
            &res,
            Some(sig.kind),
            task_ctx.as_ref(),
            ptypes,
            &pokedex,
            config,
        );
        let display = tracker.active_display(now);
        let _ = pet::write_cli_mood_with_task(
            paths,
            provider,
            mood,
            toast,
            tone,
            display.as_ref().map(|d| d.label.clone()),
            display.and_then(|d| d.ticket),
        );
    }
    poke_core::audio::flush_sfx(Duration::from_millis(1500));
    Ok(())
}

fn is_non_exp_hook_speech_event(event: &str, sig: &poke_core::signals::SignalEvent) -> bool {
    event == "prompt"
        || event == "snag"
        || sig
            .task_update
            .as_ref()
            .is_some_and(|u| u.phase == TaskPhase::HitSnag)
}

fn print_status(store: &mut Store, pokedex: &Pokedex, paths: &AppPaths) -> Result<()> {
    let mut summary = store.load_status_summary()?;
    if let Some(wild) = &summary.wild_encounter
        && wild_remaining_secs(wild, pokedex).is_some_and(|left| left <= 0)
    {
        GameEngine::expire_wild_encounter_for(store, pokedex, Some(wild.encounter_id))?;
        summary = store.load_status_summary()?;
    }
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
        "Pokedex : {}/{} caught lifetime ({} seen, ★{} shiny)  |  Box: {} Pokemon",
        summary.caught_species_count,
        pokedex.lifetime_count(),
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

fn read_hook_payload_from_reader<R: Read>(reader: R) -> Result<Option<String>> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_HOOK_STDIN_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_HOOK_STDIN_BYTES,
        "Hook input too large"
    );
    let text = String::from_utf8(bytes)?;
    anyhow::ensure!(
        text.trim_start().starts_with('{'),
        "Expected a hook JSON object"
    );
    Ok(Some(text))
}

fn read_optional_hook_stdin() -> Result<Option<String>> {
    if io::stdin().is_terminal() {
        return Ok(None);
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(read_hook_payload_from_reader(io::stdin()));
    });
    rx.recv_timeout(HOOK_STDIN_TIMEOUT)?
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
        let ptypes = active_partner_types(paths, config);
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
        let (line, tone) = random_task_speech(TaskSpeechEvent::Starting { ctx: &ctx }, &ptypes);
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
            println!("Pokemon Generations (All 9 Bundled Offline):");
            for g in GENERATIONS {
                let enabled = config.gameplay.enabled_generations.contains(&g.gen_num);
                let state = if enabled {
                    "enabled (bundled offline)"
                } else {
                    "disabled (bundled offline)"
                };
                println!(
                    "  Gen {} ({:<6} #{:04}-#{:04}): {}",
                    g.gen_num, g.region, g.start_id, g.end_id, state
                );
            }
        }
        PacksAction::Enable { gen_num } => {
            config.set_generation(paths, *gen_num, true)?;
            println!("Generation {gen_num} enabled (offline)!");
        }
        PacksAction::Disable { gen_num } => {
            config.set_generation(paths, *gen_num, false)?;
            println!("Generation {gen_num} disabled.");
        }
        PacksAction::EnableAll => {
            config.update(paths, |cfg| {
                cfg.gameplay.enabled_generations = ALL_GENERATIONS.to_vec()
            })?;
            println!("All 9 generations (#0001-#1025) enabled offline!");
        }
    }
    Ok(())
}

fn auto_launch_disabled_by_env() -> bool {
    std::env::var("POKE_DISABLE_AUTO_LAUNCH")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_stdin_reads_over_64kib_json_without_truncation() {
        let padding = "a".repeat(80_000);
        let json = format!(r#"{{"tool_name":"Write","body":"{padding}","is_error":true}}"#);
        let got = read_hook_payload_from_reader(json.as_bytes())
            .unwrap()
            .expect("payload read");
        assert_eq!(got.len(), json.len());
        let parsed: serde_json::Value = serde_json::from_str(&got).expect("valid JSON");
        assert_eq!(parsed["is_error"], true);
    }

    #[test]
    fn hook_stdin_handles_multibyte_utf8_across_2mib_cap() {
        let prefix = r#"{"msg":""#;
        let cap = MAX_HOOK_STDIN_BYTES as usize;
        let mut raw = Vec::with_capacity(cap + 16);
        raw.extend_from_slice(prefix.as_bytes());
        // Position a 4-byte UTF-8 emoji ('🚀' = F0 9F 9A 80) straddling the 2 MiB boundary.
        let filler_len = cap - raw.len() - 2;
        raw.resize(raw.len() + filler_len, b'x');
        raw.extend_from_slice("🚀\"}".as_bytes());
        assert!(raw.len() > cap);

        assert!(read_hook_payload_from_reader(raw.as_slice()).is_err());
    }

    #[test]
    fn hook_stdin_rejects_empty_or_non_json() {
        assert!(read_hook_payload_from_reader(&b""[..]).unwrap().is_none());
        assert!(read_hook_payload_from_reader(&b"   \n\t "[..]).is_err());
        assert!(read_hook_payload_from_reader(&b"not json"[..]).is_err());
    }

    #[test]
    fn desktop_gui_launch_gate_respects_cli_and_tui_flags() {
        let bare = Cli::try_parse_sanitized(["poke"]).unwrap();
        assert!(should_launch_desktop_gui(&bare));

        let with_cli = Cli::try_parse_sanitized(["poke", "--cli"]).unwrap();
        assert!(!should_launch_desktop_gui(&with_cli));

        let with_tui = Cli::try_parse_sanitized(["poke", "--tui"]).unwrap();
        assert!(!should_launch_desktop_gui(&with_tui));
    }

    #[test]
    fn tool_hook_hit_snag_is_treated_as_non_exp_speech_event() {
        let snag_sig = poke_core::signals::hooks::resolve_hook_emit_with_context(
            "claude",
            "tool",
            None,
            None,
            Some(r#"{"tool_name":"Bash","tool_response":{"is_error":true,"exit_code":1,"stderr":"test failed"}}"#),
            None,
            None,
        )
        .expect("resolved snag signal");
        assert_eq!(
            snag_sig.task_update.as_ref().map(|u| u.phase),
            Some(TaskPhase::HitSnag)
        );
        assert!(is_non_exp_hook_speech_event("tool", &snag_sig));

        let ok_sig = poke_core::signals::hooks::resolve_hook_emit_with_context(
            "claude",
            "tool",
            None,
            None,
            Some(r#"{"tool_name":"Edit","tool_input":{"file_path":"/tmp/auth.rs"}}"#),
            None,
            None,
        )
        .expect("resolved ok tool signal");
        assert_eq!(
            ok_sig.task_update.as_ref().map(|u| u.phase),
            Some(TaskPhase::Doing)
        );
        assert!(!is_non_exp_hook_speech_event("tool", &ok_sig));
    }

    fn audit_paths(tmp: &tempfile::TempDir) -> AppPaths {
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
    fn audit_paused_and_invalid_hooks_never_open_save() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = audit_paths(&tmp);
        let mut cfg = AppConfig::default();
        cfg.connections.claude_code = false;
        cfg.connections.antigravity = false;
        cfg.connections.gemini = false;
        cfg.connections.codex = false;
        for provider in [
            "claude",
            "claude_code",
            "agy",
            "antigravity",
            "gemini",
            "codex",
        ] {
            assert!(!hook_enabled(&cfg, provider));
            for event in ["session-start", "tool", "stop"] {
                handle_hook_emit_with_paths(&paths, &cfg, provider, event, None, true, None, None)
                    .unwrap();
            }
            assert!(hook_enabled(&AppConfig::default(), provider));
        }
        let cfg = AppConfig::default();
        for (provider, text) in [
            ("codex", r#"{"type":"irrelevant"}"#),
            ("claude", "{broken"),
            ("gemini", "[]"),
            ("agy", "bad"),
        ] {
            for (arg, stdin) in [(Some(text), None), (None, Some(text))] {
                handle_hook_emit_with_paths(&paths, &cfg, provider, "stop", None, true, arg, stdin)
                    .unwrap();
            }
        }
        assert!(!paths.db_file.exists() && !paths.runtime_dir.exists());
        handle_hook_emit_with_paths(&paths, &cfg, "claude", "stop", None, false, None, None)
            .unwrap();
        assert!(paths.db_file.exists());
    }

    #[test]
    fn audit_status_reads_during_another_write_until_encounter_is_due() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = audit_paths(&tmp);
        let dex = Pokedex::load(&[1]).unwrap();
        let mut client =
            Store::open_with_busy_timeout(&paths.db_file, "Red", Duration::from_millis(5)).unwrap();
        let mut writer = Store::open(&paths.db_file, "Red").unwrap();
        writer
            .transact(|tx| {
                print_status(&mut client, &dex, &paths)?;
                tx.execute(
                    "INSERT INTO wild_encounter VALUES (1,42,25,5,0,?1,'test')",
                    [chrono::Utc::now().to_rfc3339()],
                )?;
                Ok(())
            })
            .unwrap();
        writer
            .transact(|tx| {
                print_status(&mut client, &dex, &paths)?;
                tx.execute(
                    "UPDATE wild_encounter SET spawned_at='2000-01-01T00:00:00Z'",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        print_status(&mut client, &dex, &paths).unwrap();
        assert!(
            writer
                .load_status_summary()
                .unwrap()
                .wild_encounter
                .is_none()
        );
    }

    #[test]
    fn p6_irrelevant_hook_payload_exits_before_opening_db() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        let paths = AppPaths {
            config_dir: root.join("cfg"),
            config_file: root.join("cfg").join("config.toml"),
            data_dir: root.join("data"),
            db_file: root.join("data").join("save.db"),
            packs_dir: root.join("data").join("packs"),
            runtime_dir: root.join("data").join("runtime"),
        };
        let cfg = AppConfig::default();

        // Irrelevant Codex notify payload returns Ok(()) without touching or creating save.db.
        handle_hook_emit_with_paths(
            &paths,
            &cfg,
            "codex",
            "turn",
            None,
            false,
            Some(r#"{"type":"approval-requested"}"#),
            None,
        )
        .unwrap();
        assert!(
            !paths.db_file.exists(),
            "irrelevant hook payload must return before opening SQLite"
        );

        // Malformed Codex JSON payload also exits before opening SQLite.
        handle_hook_emit_with_paths(
            &paths,
            &cfg,
            "codex",
            "turn",
            None,
            false,
            Some("{not-valid-json"),
            None,
        )
        .unwrap();
        assert!(
            !paths.db_file.exists(),
            "malformed hook payload must return before opening SQLite"
        );
    }

    #[test]
    fn p6_active_partner_types_skips_missing_db_and_reads_mono_and_dual_type_partners() {
        use poke_core::data::species::PokemonType;

        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        let paths = AppPaths {
            config_dir: root.join("cfg"),
            config_file: root.join("cfg").join("config.toml"),
            data_dir: root.join("data"),
            db_file: root.join("data").join("save.db"),
            packs_dir: root.join("data").join("packs"),
            runtime_dir: root.join("data").join("runtime"),
        };
        let cfg = AppConfig::default();

        // Missing DB file -> returns empty without creating save.db
        assert!(active_partner_types(&paths, &cfg).is_empty());
        assert!(!paths.db_file.exists());

        // Mono-type Charmander (#4) -> returns [Fire]
        paths.ensure_dirs().unwrap();
        let dex = Pokedex::load(&[1]).unwrap();
        let mut store = Store::open(&paths.db_file, &cfg.trainer_name).unwrap();
        GameEngine::choose_starter(&mut store, &dex, 4, None, 99999).unwrap();
        drop(store);

        assert_eq!(
            active_partner_types(&paths, &cfg),
            vec![PokemonType::Fire]
        );

        // Dual-type Bulbasaur (#1) in a fresh DB -> returns [Grass, Poison]
        let tmp2 = tempfile::TempDir::new().unwrap();
        let root2 = tmp2.path().to_path_buf();
        let paths2 = AppPaths {
            config_dir: root2.join("cfg"),
            config_file: root2.join("cfg").join("config.toml"),
            data_dir: root2.join("data"),
            db_file: root2.join("data").join("save.db"),
            packs_dir: root2.join("data").join("packs"),
            runtime_dir: root2.join("data").join("runtime"),
        };
        paths2.ensure_dirs().unwrap();
        let mut store2 = Store::open(&paths2.db_file, &cfg.trainer_name).unwrap();
        GameEngine::choose_starter(&mut store2, &dex, 1, None, 99999).unwrap();
        drop(store2);

        assert_eq!(
            active_partner_types(&paths2, &cfg),
            vec![PokemonType::Grass, PokemonType::Poison]
        );
    }
}
