use crate::audio::{SfxKind, play_sfx};
use crate::config::{AppConfig, AppPaths, HudLayoutMode};
use crate::data::Pokedex;
use crate::data::species::pretty_item_key;
use crate::db::Store;
use crate::game::GameEngine;
use crate::game::evolution::all_ready_evolutions;
use crate::game::shop::format_price;
use crate::pet::speech::{SpeechEvent, random_speech};
use crate::pet::{self, SessionLease};
use crate::pty::emulator::{TerminalEmulator, TerminalPaneWidget};
use crate::pty::{
    EmbeddedPty, PtyEvent, PtyHandle, encode_key_event, encode_paste, matches_focus_hotkey,
};
use crate::signals::adapters::spawn_native_log_watcher;
use crate::signals::git_watcher::spawn_git_watcher;
use crate::signals::pty_detector::PtyTurnDetector;
use crate::signals::{CompanionMood, SignalEvent};
use crate::ui::animations::{CatchAnimation, EvolutionAnimation};
use crate::ui::box_view::{BoxAction, BoxViewState};
use crate::ui::dex_view::DexViewState;
use crate::ui::hud::{HudRenderState, render_bar, render_sidebar};
use crate::ui::mart_view::MartViewState;
use crate::ui::{GB_GOLD, MUTED, SOFT_WHITE, TerminalGuard, centered_rect};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

struct RawModeGuard;

impl RawModeGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        Ok(Self)
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
    }
}

enum PassthroughMsg {
    Stdin(Vec<u8>),
    PtyOut(Vec<u8>),
    PtyExit(i32),
    Signal(SignalEvent),
}

/// Runs the AI CLI at 100% full native terminal width & scrollback (transparent pass-through PTY)
/// while the cross-platform native Rust floating Pokemon pet hovers over the desktop.
#[allow(clippy::too_many_arguments)]
pub fn run_floating_pet_session(
    provider: &str,
    program: &str,
    args: &[String],
    cwd: PathBuf,
    store: &mut Store,
    pokedex: &Pokedex,
    config: &AppConfig,
    paths: &AppPaths,
) -> Result<i32> {
    // Spawn the target CLI FIRST so missing binaries fail cleanly without launching the GUI
    let (mut cur_cols, mut cur_rows) = crossterm::terminal::size().unwrap_or((120, 36));
    let (mut pty, pty_rx) =
        EmbeddedPty::spawn(program, args, &cwd, provider, cur_rows, cur_cols)?.split();

    let _lease = SessionLease::acquire(paths)?;
    let _ = pet::write_cli_mood(paths, provider, CompanionMood::Idle, None);
    let _ = pet::ensure_gui_running(paths);

    let _raw_guard = RawModeGuard::enter()?;
    let mut detector = PtyTurnDetector::new(provider, config.gameplay.turn_cooldown_secs);

    // Unified event-driven channel: 0ms keystroke/stdout pass-through latency + ~0% idle CPU
    let (ev_tx, ev_rx) = mpsc::channel::<PassthroughMsg>();

    let tx_pty = ev_tx.clone();
    thread::spawn(move || {
        while let Ok(ev) = pty_rx.recv() {
            let msg = match ev {
                PtyEvent::Output(b) => PassthroughMsg::PtyOut(b),
                PtyEvent::Exited(code) => {
                    let _ = tx_pty.send(PassthroughMsg::PtyExit(code));
                    break;
                }
            };
            if tx_pty.send(msg).is_err() {
                break;
            }
        }
    });

    let tx_in = ev_tx.clone();
    thread::spawn(move || {
        let mut stdin = io::stdin();
        let mut buf = [0u8; 1024];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx_in.send(PassthroughMsg::Stdin(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let (sig_tx, sig_rx) = mpsc::channel::<SignalEvent>();
    let stop_flag = Arc::new(AtomicBool::new(false));
    spawn_git_watcher(
        cwd.clone(),
        provider.to_string(),
        sig_tx.clone(),
        stop_flag.clone(),
    );
    spawn_native_log_watcher(provider.to_string(), sig_tx, stop_flag.clone());

    let tx_sig = ev_tx;
    let stop_sig = stop_flag.clone();
    thread::spawn(move || {
        while !stop_sig.load(Ordering::Relaxed) {
            match sig_rx.recv_timeout(Duration::from_millis(250)) {
                Ok(sig) => {
                    if tx_sig.send(PassthroughMsg::Signal(sig)).is_err() {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    let mut stdout = io::stdout();
    let mut last_mood = CompanionMood::Idle;
    let mut last_sync = Instant::now();
    let mut exit_code = 0i32;

    'outer: loop {
        let first = ev_rx.recv_timeout(Duration::from_millis(120));
        let mut had_output = false;

        let handle_msg = |msg: PassthroughMsg,
                              pty_ref: &mut PtyHandle,
                              stdout_ref: &mut io::Stdout,
                              det: &mut PtyTurnDetector,
                              st: &mut Store,
                              out_flag: &mut bool,
                              code_out: &mut i32|
         -> bool {
            match msg {
                PassthroughMsg::Stdin(bytes) => {
                    let is_enter = bytes.contains(&b'\r') || bytes.contains(&b'\n');
                    let _ = pty_ref.write_bytes(&bytes);
                    det.on_user_key(is_enter);
                    false
                }
                PassthroughMsg::PtyOut(bytes) => {
                    *out_flag = true;
                    let _ = stdout_ref.write_all(&bytes);
                    if let Some(sig) = det.on_pty_output(&bytes) {
                        handle_floating_signal(st, pokedex, config, paths, provider, &sig, det);
                    }
                    false
                }
                PassthroughMsg::PtyExit(code) => {
                    *code_out = code;
                    true
                }
                PassthroughMsg::Signal(sig) => {
                    handle_floating_signal(st, pokedex, config, paths, provider, &sig, det);
                    false
                }
            }
        };

        if let Ok(msg) = first {
            if handle_msg(
                msg,
                &mut pty,
                &mut stdout,
                &mut detector,
                store,
                &mut had_output,
                &mut exit_code,
            ) {
                if had_output {
                    let _ = stdout.flush();
                }
                break 'outer;
            }
            while let Ok(more) = ev_rx.try_recv() {
                if handle_msg(
                    more,
                    &mut pty,
                    &mut stdout,
                    &mut detector,
                    store,
                    &mut had_output,
                    &mut exit_code,
                ) {
                    if had_output {
                        let _ = stdout.flush();
                    }
                    break 'outer;
                }
            }
        }
        if had_output {
            let _ = stdout.flush();
        }

        if let Some(sig) = detector.poll_tick() {
            handle_floating_signal(store, pokedex, config, paths, provider, &sig, &mut detector);
        }

        if last_sync.elapsed() >= Duration::from_millis(120) {
            last_sync = Instant::now();
            if let Ok((cols, rows)) = crossterm::terminal::size()
                && (cols != cur_cols || rows != cur_rows)
            {
                cur_cols = cols;
                cur_rows = rows;
                let _ = pty.resize(rows, cols);
            }

            let cur_mood = detector.mood();
            if cur_mood != last_mood {
                last_mood = cur_mood;
                let _ = pet::write_cli_mood(paths, provider, cur_mood, None);
            }
        }
    }

    let _ = pet::write_cli_mood(paths, "", CompanionMood::Idle, None);
    stop_flag.store(true, Ordering::Relaxed);
    Ok(exit_code)
}

fn handle_floating_signal(
    store: &mut Store,
    pokedex: &Pokedex,
    config: &AppConfig,
    paths: &AppPaths,
    provider: &str,
    sig: &SignalEvent,
    detector: &mut PtyTurnDetector,
) {
    let res = match GameEngine::award_signal(
        store,
        pokedex,
        config,
        &sig.provider,
        sig.kind,
        &sig.summary,
    ) {
        Ok(res) => res,
        Err(err) => {
            let _ = pet::write_cli_mood(
                paths,
                provider,
                detector.mood(),
                Some(format!("Save error: {err}")),
            );
            return;
        }
    };
    if res.exp_gained == 0 {
        return;
    }

    let ptype = res
        .partner_species_id
        .and_then(|id| pokedex.get(id))
        .map(|s| s.primary_type());
    let (toast, mood) = pet::speech_from_award(&res, Some(sig.kind), ptype, pokedex, config);
    if mood == CompanionMood::Celebrating {
        detector.trigger_celebration(5);
    }
    let _ = pet::write_cli_mood(paths, provider, detector.mood(), toast);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolvedLayout {
    Sidebar,
    BarTop,
    BarBottom,
    Hidden,
}

enum SessionModal {
    None,
    Box(BoxViewState),
    Dex(DexViewState),
    Mart(MartViewState),
    BallPicker,
}

/// Runs an interactive AI CLI inside an embedded PTY alongside the clean sprite-free text HUD (`--tui`).
#[allow(clippy::too_many_arguments)]
pub fn run_wrapped_session(
    provider: &str,
    program: &str,
    args: &[String],
    cwd: PathBuf,
    store: &mut Store,
    pokedex: &Pokedex,
    config: &mut AppConfig,
    paths: &AppPaths,
) -> Result<i32> {
    let mut guard = TerminalGuard::enter()?;

    let mut layout_mode = config.hud.mode;
    let initial_size = guard.terminal.size()?;
    let init_area = Rect::new(0, 0, initial_size.width, initial_size.height);
    let (init_cli_rect, _, _) = compute_split(init_area, layout_mode, config, false);

    let mut pty = EmbeddedPty::spawn(
        program,
        args,
        &cwd,
        provider,
        init_cli_rect.height,
        init_cli_rect.width,
    )?;
    let mut emu = TerminalEmulator::new(init_cli_rect.height, init_cli_rect.width);
    let mut detector = PtyTurnDetector::new(provider, config.gameplay.turn_cooldown_secs);

    let (sig_tx, sig_rx) = mpsc::channel::<SignalEvent>();
    let stop_flag = Arc::new(AtomicBool::new(false));
    spawn_git_watcher(
        cwd.clone(),
        provider.to_string(),
        sig_tx.clone(),
        stop_flag.clone(),
    );
    spawn_native_log_watcher(provider.to_string(), sig_tx, stop_flag.clone());

    let mut snapshot = store.load_snapshot()?;
    let mut known_revision = snapshot.profile.revision;
    let mut last_db_poll = Instant::now();

    let mut hud_focused = false;
    let mut modal = SessionModal::None;
    let mut evolution_anim: Option<EvolutionAnimation> = None;
    let mut catch_anim: Option<CatchAnimation> = None;
    let mut toast: Option<(String, Instant)> = None;
    let mut exit_code = 0i32;

    loop {
        // 1. Drain all pending PTY output bytes before redrawing
        let mut child_exited = false;
        while let Ok(ev) = pty.rx.try_recv() {
            match ev {
                PtyEvent::Output(bytes) => {
                    emu.process(&bytes);
                    if let Some(sig) = detector.on_pty_output(&bytes) {
                        handle_signal(store, pokedex, config, &sig, &mut detector, &mut toast);
                    }
                }
                PtyEvent::Exited(code) => {
                    exit_code = code;
                    child_exited = true;
                }
            }
        }
        if child_exited {
            break;
        }

        // 2. Drain background signals + PTY settle tick
        while let Ok(sig) = sig_rx.try_recv() {
            handle_signal(store, pokedex, config, &sig, &mut detector, &mut toast);
        }
        if let Some(sig) = detector.poll_tick() {
            handle_signal(store, pokedex, config, &sig, &mut detector, &mut toast);
        }

        // 3. Advance Evolution & Catch animations
        if let Some(ref mut evo) = evolution_anim
            && evo.ready_to_commit()
        {
            match GameEngine::complete_evolution(store, pokedex, &evo.pending) {
                Ok(new_name) => {
                    evo.committed = true;
                    play_sfx(&config.audio, SfxKind::Evolution);
                    detector.trigger_celebration(6);
                    refresh_snapshot(store, &mut snapshot, &mut known_revision);
                    set_toast(&mut toast, format!("Evolved into {new_name}!"), 5);
                }
                Err(err) => {
                    evo.committed = true;
                    refresh_snapshot(store, &mut snapshot, &mut known_revision);
                    set_toast(&mut toast, err.to_string(), 4);
                }
            }
        }
        if evolution_anim.as_ref().is_some_and(|e| e.is_finished()) {
            evolution_anim = None;
        }
        if catch_anim.as_ref().is_some_and(|c| c.is_finished()) {
            catch_anim = None;
        }

        if toast.as_ref().is_some_and(|(_, exp)| Instant::now() >= *exp) {
            toast = None;
        }

        // 4. Multi-tab live sync via SQLite WAL revision check (~200ms) + wild encounter timeout
        if last_db_poll.elapsed() >= Duration::from_millis(200) {
            last_db_poll = Instant::now();
            if catch_anim.is_none()
                && let Ok(Some((_, fled_name, _))) =
                    GameEngine::expire_wild_encounter_if_needed(store, pokedex)
            {
                let ptype = snapshot
                    .active_partner
                    .as_ref()
                    .and_then(|p| pokedex.get(p.species_id))
                    .map(|s| s.primary_type());
                set_toast(
                    &mut toast,
                    random_speech(SpeechEvent::WildFled { name: &fled_name }, ptype),
                    5,
                );
            }
            if let Ok(rev) = store.revision()
                && rev != known_revision
                && let Ok(fresh) = store.load_snapshot()
            {
                known_revision = fresh.profile.revision;
                snapshot = fresh;
            }
        }

        // 5. Render TUI frame (100% clean text, zero terminal sprites)
        let term_size = guard.terminal.size()?;
        let full_area = Rect::new(0, 0, term_size.width, term_size.height);
        let (cli_rect, hud_rect, resolved) =
            compute_split(full_area, layout_mode, config, hud_focused);

        if emu.size() != (cli_rect.height.max(2), cli_rect.width.max(10)) {
            emu.resize(cli_rect.height, cli_rect.width);
            let _ = pty.resize(cli_rect.height, cli_rect.width);
        }

        let mood = detector.mood();
        let toast_str = toast.as_ref().map(|(s, _)| s.as_str());
        let focus_hotkey_label = config.hud.focus_hotkey.clone();
        let audio_enabled = config.audio.enabled;

        guard.terminal.draw(|frame| {
            let term_widget = TerminalPaneWidget::new(emu.screen(), !hud_focused);
            frame.render_widget(term_widget, cli_rect);

            if let Some(hrect) = hud_rect {
                let hud_state = HudRenderState {
                    snapshot: &snapshot,
                    pokedex,
                    mood,
                    hud_focused,
                    audio_enabled,
                    focus_hotkey_label: &focus_hotkey_label,
                    provider_name: provider,
                    toast: toast_str,
                    evolution_anim: evolution_anim.as_ref(),
                    catch_anim: catch_anim.as_ref(),
                };
                match resolved {
                    ResolvedLayout::Sidebar => render_sidebar(frame, hrect, &hud_state),
                    ResolvedLayout::BarTop | ResolvedLayout::BarBottom => {
                        render_bar(frame, hrect, &hud_state)
                    }
                    ResolvedLayout::Hidden => {}
                }
            }

            match &mut modal {
                SessionModal::None => {}
                SessionModal::Box(st) => {
                    let r = centered_rect(88, 86, full_area);
                    st.render(frame, r, &snapshot, pokedex, true);
                }
                SessionModal::Dex(st) => {
                    let r = centered_rect(88, 86, full_area);
                    st.render(frame, r, &snapshot, pokedex, true);
                }
                SessionModal::Mart(st) => {
                    let r = centered_rect(80, 80, full_area);
                    st.render(frame, r, &snapshot, true);
                }
                SessionModal::BallPicker => {
                    let r = centered_rect(54, 30, full_area);
                    frame.render_widget(Clear, r);
                    let p_qty = snapshot.item_qty("poke_ball");
                    let g_qty = snapshot.item_qty("great_ball");
                    let u_qty = snapshot.item_qty("ultra_ball");
                    let wild_name = snapshot
                        .wild_encounter
                        .as_ref()
                        .and_then(|w| pokedex.get(w.species_id))
                        .map(|s| s.name.as_str())
                        .unwrap_or("Wild Pokemon");
                    let para = Paragraph::new(vec![
                        Line::from(Span::styled(
                            format!("Throw a Ball at wild {wild_name}!"),
                            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                        )),
                        Line::raw(""),
                        Line::from(Span::styled(
                            format!("[1] Poke Ball  (1.0x) — Owned: {p_qty}"),
                            Style::default().fg(SOFT_WHITE),
                        )),
                        Line::from(Span::styled(
                            format!("[2] Great Ball (1.6x) — Owned: {g_qty}"),
                            Style::default().fg(SOFT_WHITE),
                        )),
                        Line::from(Span::styled(
                            format!("[3] Ultra Ball (2.4x) — Owned: {u_qty}"),
                            Style::default().fg(SOFT_WHITE),
                        )),
                        Line::raw(""),
                        Line::from(Span::styled(
                            "[Enter] Quick Throw  •  [r] Run Away  •  [Esc] Cancel",
                            Style::default().fg(MUTED),
                        )),
                    ])
                    .alignment(Alignment::Center)
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(GB_GOLD))
                            .title(" Catch Wild Pokemon "),
                    );
                    frame.render_widget(para, r);
                }
            }

            if !hud_focused
                && matches!(modal, SessionModal::None)
                && !emu.screen().hide_cursor()
                && emu.scrollback() == 0
            {
                let (cr, cc) = emu.screen().cursor_position();
                if cr < cli_rect.height && cc < cli_rect.width {
                    frame.set_cursor_position((cli_rect.x + cc, cli_rect.y + cr));
                }
            }
        })?;

        // 6. Poll input (~33ms)
        if event::poll(Duration::from_millis(33))? {
            match event::read()? {
                Event::Resize(cols, rows) => {
                    let area = Rect::new(0, 0, cols, rows);
                    let (new_cli, _, _) = compute_split(area, layout_mode, config, hud_focused);
                    emu.resize(new_cli.height, new_cli.width);
                    let _ = pty.resize(new_cli.height, new_cli.width);
                }
                Event::Paste(text) => {
                    if !hud_focused {
                        let encoded = encode_paste(&text, emu.screen().bracketed_paste());
                        let _ = pty.write_bytes(&encoded);
                        detector.on_user_key(false);
                    }
                }
                Event::Key(key) => {
                    if key.kind != KeyEventKind::Press {
                        continue;
                    }

                    if matches_focus_hotkey(&key, &config.hud.focus_hotkey) {
                        if !matches!(modal, SessionModal::None) {
                            modal = SessionModal::None;
                        }
                        hud_focused = !hud_focused;
                        continue;
                    }

                    if !matches!(modal, SessionModal::None) {
                        match &mut modal {
                            SessionModal::Box(st) => {
                                match st.handle_key(key, store, &snapshot, pokedex, config)? {
                                    BoxAction::Close => modal = SessionModal::None,
                                    BoxAction::Mutated(msg) => {
                                        refresh_snapshot(store, &mut snapshot, &mut known_revision);
                                        set_toast(&mut toast, msg, 4);
                                    }
                                    BoxAction::TriggerEvolution(pending) => {
                                        let from_name = pokedex
                                            .get(pending.from_species_id)
                                            .map(|s| s.name.clone())
                                            .unwrap_or_else(|| "Pokemon".to_string());
                                        let to_name = pokedex
                                            .get(pending.to_species_id)
                                            .map(|s| s.name.clone())
                                            .unwrap_or_else(|| "Pokemon".to_string());
                                        evolution_anim = Some(EvolutionAnimation::new(
                                            pending, from_name, to_name,
                                        ));
                                        modal = SessionModal::None;
                                    }
                                    BoxAction::None => {}
                                }
                            }
                            SessionModal::Dex(st) => {
                                if st.handle_key(key, pokedex) {
                                    modal = SessionModal::None;
                                }
                            }
                            SessionModal::Mart(st) => {
                                let (close, mutated) = st.handle_key(key, store);
                                if mutated {
                                    refresh_snapshot(store, &mut snapshot, &mut known_revision);
                                }
                                if close {
                                    modal = SessionModal::None;
                                }
                            }
                            SessionModal::BallPicker => match key.code {
                                KeyCode::Esc => modal = SessionModal::None,
                                KeyCode::Enter => {
                                    if let Some(ball) = GameEngine::best_available_ball(&snapshot) {
                                        attempt_catch(
                                            store,
                                            pokedex,
                                            config,
                                            ball,
                                            &mut catch_anim,
                                            &mut detector,
                                            &mut toast,
                                            &mut snapshot,
                                            &mut known_revision,
                                        );
                                    } else {
                                        set_toast(
                                            &mut toast,
                                            "Out of Poke Balls! Press [m] for PokeMart.".to_string(),
                                            4,
                                        );
                                    }
                                    modal = SessionModal::None;
                                }
                                KeyCode::Char('r') => {
                                    let expected_id =
                                        snapshot.wild_encounter.as_ref().map(|w| w.encounter_id);
                                    let _ = GameEngine::dismiss_wild_encounter_for(
                                        store,
                                        expected_id,
                                    );
                                    refresh_snapshot(store, &mut snapshot, &mut known_revision);
                                    set_toast(&mut toast, "Got away safely!".to_string(), 3);
                                    modal = SessionModal::None;
                                }
                                KeyCode::Char('1') => {
                                    attempt_catch(
                                        store,
                                        pokedex,
                                        config,
                                        "poke_ball",
                                        &mut catch_anim,
                                        &mut detector,
                                        &mut toast,
                                        &mut snapshot,
                                        &mut known_revision,
                                    );
                                    modal = SessionModal::None;
                                }
                                KeyCode::Char('2') => {
                                    attempt_catch(
                                        store,
                                        pokedex,
                                        config,
                                        "great_ball",
                                        &mut catch_anim,
                                        &mut detector,
                                        &mut toast,
                                        &mut snapshot,
                                        &mut known_revision,
                                    );
                                    modal = SessionModal::None;
                                }
                                KeyCode::Char('3') => {
                                    attempt_catch(
                                        store,
                                        pokedex,
                                        config,
                                        "ultra_ball",
                                        &mut catch_anim,
                                        &mut detector,
                                        &mut toast,
                                        &mut snapshot,
                                        &mut known_revision,
                                    );
                                    modal = SessionModal::None;
                                }
                                _ => {}
                            },
                            SessionModal::None => {}
                        }
                        continue;
                    }

                    if hud_focused {
                        if let Some(ref evo) = evolution_anim
                            && evo.is_cancellable()
                            && key.code == KeyCode::Char('b')
                        {
                            let _ = GameEngine::cancel_evolution_hold_everstone(
                                store,
                                evo.pending.pokemon_id,
                            );
                            evolution_anim = None;
                            refresh_snapshot(store, &mut snapshot, &mut known_revision);
                            set_toast(
                                &mut toast,
                                "Evolution cancelled (Everstone held).".to_string(),
                                4,
                            );
                            continue;
                        }

                        match key.code {
                            KeyCode::Esc => hud_focused = false,
                            KeyCode::Char('p') => {
                                if let Ok(fr) = GameEngine::pet_active_partner(store) {
                                    detector.trigger_celebration(4);
                                    refresh_snapshot(store, &mut snapshot, &mut known_revision);
                                    set_toast(
                                        &mut toast,
                                        format!("Petted partner! ♥ ({fr}/255)"),
                                        3,
                                    );
                                }
                            }
                            KeyCode::Char('c') => {
                                if snapshot.wild_encounter.is_some() {
                                    modal = SessionModal::BallPicker;
                                } else {
                                    set_toast(
                                        &mut toast,
                                        "No wild Pokemon nearby yet—keep coding!".to_string(),
                                        3,
                                    );
                                }
                            }
                            KeyCode::Char('r') => {
                                if let Some(ref wild) = snapshot.wild_encounter {
                                    let _ = GameEngine::dismiss_wild_encounter_for(
                                        store,
                                        Some(wild.encounter_id),
                                    );
                                    refresh_snapshot(store, &mut snapshot, &mut known_revision);
                                    set_toast(&mut toast, "Got away safely!".to_string(), 3);
                                }
                            }
                            KeyCode::Char('e') => {
                                if let Some(ref partner) = snapshot.active_partner {
                                    let ready = all_ready_evolutions(
                                        partner,
                                        pokedex,
                                        &snapshot.inventory,
                                    );
                                    if ready.len() == 1 {
                                        let evo = ready[0].clone();
                                        let from_name = pokedex
                                            .get(evo.from_species_id)
                                            .map(|s| s.name.clone())
                                            .unwrap_or_else(|| "Pokemon".to_string());
                                        let to_name = pokedex
                                            .get(evo.to_species_id)
                                            .map(|s| s.name.clone())
                                            .unwrap_or_else(|| "Pokemon".to_string());
                                        evolution_anim = Some(EvolutionAnimation::new(
                                            evo, from_name, to_name,
                                        ));
                                    } else if ready.len() > 1 {
                                        modal = SessionModal::Box(BoxViewState::default());
                                    } else {
                                        set_toast(
                                            &mut toast,
                                            "Not ready to evolve yet (needs level or Stone/Link Cable)."
                                                .to_string(),
                                            3,
                                        );
                                    }
                                }
                            }
                            KeyCode::Char('b') => {
                                modal = SessionModal::Box(BoxViewState::default());
                            }
                            KeyCode::Char('d') => {
                                modal = SessionModal::Dex(DexViewState::default());
                            }
                            KeyCode::Char('m') => {
                                modal = SessionModal::Mart(MartViewState::default());
                            }
                            KeyCode::Char('l') => {
                                layout_mode = layout_mode.cycle();
                                config.hud.mode = layout_mode;
                                let _ = config.save(paths);
                                set_toast(
                                    &mut toast,
                                    format!("HUD layout: {}", layout_mode.label()),
                                    3,
                                );
                            }
                            KeyCode::Char('s') => {
                                config.audio.enabled = !config.audio.enabled;
                                let _ = config.save(paths);
                                if config.audio.enabled {
                                    play_sfx(&config.audio, SfxKind::LevelUp);
                                }
                                set_toast(
                                    &mut toast,
                                    format!(
                                        "8-bit chimes: {}",
                                        if config.audio.enabled { "ON" } else { "OFF" }
                                    ),
                                    3,
                                );
                            }
                            _ => {}
                        }
                        continue;
                    }

                    if key.modifiers.contains(crossterm::event::KeyModifiers::SHIFT) {
                        if key.code == KeyCode::PageUp {
                            let next = (emu.scrollback() + 8).min(2000);
                            emu.set_scrollback(next);
                            continue;
                        }
                        if key.code == KeyCode::PageDown {
                            let next = emu.scrollback().saturating_sub(8);
                            emu.set_scrollback(next);
                            continue;
                        }
                    }

                    if emu.scrollback() > 0 {
                        emu.set_scrollback(0);
                    }
                    let is_enter = key.code == KeyCode::Enter;
                    let bytes = encode_key_event(key, emu.screen().application_cursor());
                    if !bytes.is_empty() {
                        let _ = pty.write_bytes(&bytes);
                        detector.on_user_key(is_enter);
                    }
                }
                _ => {}
            }
        }
    }

    stop_flag.store(true, Ordering::Relaxed);
    Ok(exit_code)
}

fn compute_split(
    area: Rect,
    mode: HudLayoutMode,
    config: &AppConfig,
    hud_focused: bool,
) -> (Rect, Option<Rect>, ResolvedLayout) {
    let resolved = match mode {
        HudLayoutMode::Hidden if !hud_focused => ResolvedLayout::Hidden,
        HudLayoutMode::Hidden => {
            if area.width >= config.hud.sidebar_min_cols {
                ResolvedLayout::Sidebar
            } else {
                ResolvedLayout::BarBottom
            }
        }
        HudLayoutMode::Sidebar if area.width >= 56 => ResolvedLayout::Sidebar,
        HudLayoutMode::Sidebar => ResolvedLayout::BarBottom,
        HudLayoutMode::Bar => {
            if config.hud.bar_position.eq_ignore_ascii_case("top") {
                ResolvedLayout::BarTop
            } else {
                ResolvedLayout::BarBottom
            }
        }
        HudLayoutMode::Adaptive => {
            if area.width >= config.hud.sidebar_min_cols && area.height >= 18 {
                ResolvedLayout::Sidebar
            } else if config.hud.bar_position.eq_ignore_ascii_case("top") {
                ResolvedLayout::BarTop
            } else {
                ResolvedLayout::BarBottom
            }
        }
    };

    match resolved {
        ResolvedLayout::Hidden => (area, None, ResolvedLayout::Hidden),
        ResolvedLayout::Sidebar => {
            let side_w = config
                .hud
                .sidebar_width
                .clamp(26, 40)
                .min(area.width.saturating_sub(24));
            let split = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Min(20), Constraint::Length(side_w)])
                .split(area);
            (split[0], Some(split[1]), ResolvedLayout::Sidebar)
        }
        ResolvedLayout::BarTop => {
            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(3), Constraint::Min(4)])
                .split(area);
            (split[1], Some(split[0]), ResolvedLayout::BarTop)
        }
        ResolvedLayout::BarBottom => {
            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(4), Constraint::Length(3)])
                .split(area);
            (split[0], Some(split[1]), ResolvedLayout::BarBottom)
        }
    }
}

fn handle_signal(
    store: &mut Store,
    pokedex: &Pokedex,
    config: &AppConfig,
    sig: &SignalEvent,
    detector: &mut PtyTurnDetector,
    toast: &mut Option<(String, Instant)>,
) {
    let res = match GameEngine::award_signal(
        store,
        pokedex,
        config,
        &sig.provider,
        sig.kind,
        &sig.summary,
    ) {
        Ok(res) => res,
        Err(err) => {
            set_toast(toast, format!("Save error: {err}"), 4);
            return;
        }
    };

    if res.exp_gained == 0 {
        return;
    }

    if res.pending_evolution.is_some() {
        play_sfx(&config.audio, SfxKind::LevelUp);
        detector.trigger_celebration(6);
        set_toast(
            toast,
            format!(
                "★ Lv.{}! Ready to evolve — press {} + [e]!",
                res.new_level,
                config.hud.focus_hotkey.to_uppercase()
            ),
            6,
        );
    } else if res.leveled_up {
        play_sfx(&config.audio, SfxKind::LevelUp);
        detector.trigger_celebration(6);
        set_toast(toast, format!("LEVEL UP! Reached Lv.{}!", res.new_level), 5);
    } else if let Some(ref wild) = res.spawned_encounter {
        play_sfx(&config.audio, SfxKind::Encounter);
        let wname = pokedex
            .get(wild.species_id)
            .map(|s| s.name.as_str())
            .unwrap_or("Pokemon");
        set_toast(
            toast,
            format!(
                "Wild {}{wname} appeared! ({} + c)",
                if wild.is_shiny { "★SHINY " } else { "" },
                config.hud.focus_hotkey.to_uppercase()
            ),
            6,
        );
    } else if !res.dropped_items.is_empty() {
        let drops: Vec<String> = res
            .dropped_items
            .iter()
            .map(|(k, q)| format!("{q}x {}", pretty_item_key(k)))
            .collect();
        set_toast(toast, format!("Milestone drop: {}!", drops.join(", ")), 5);
    } else if res.exp_gained >= 20 {
        detector.trigger_celebration(4);
        set_toast(
            toast,
            format!(
                "+{} XP (+{}) {}",
                res.exp_gained,
                format_price(res.coins_gained),
                sig.summary
            ),
            4,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn attempt_catch(
    store: &mut Store,
    pokedex: &Pokedex,
    config: &AppConfig,
    ball_key: &str,
    catch_anim: &mut Option<CatchAnimation>,
    detector: &mut PtyTurnDetector,
    toast: &mut Option<(String, Instant)>,
    snapshot: &mut crate::db::models::TrainerSnapshot,
    known_revision: &mut i64,
) {
    let expected_id = snapshot.wild_encounter.as_ref().map(|w| w.encounter_id);
    match GameEngine::throw_ball_for_encounter(store, pokedex, ball_key, expected_id) {
        Ok(outcome) => {
            let name = pokedex
                .get(outcome.species_id)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| "Pokemon".to_string());
            if outcome.caught {
                play_sfx(&config.audio, SfxKind::Catch);
                detector.trigger_celebration(6);
            }
            let pending_evo = outcome.pending_evolution.clone();
            *catch_anim = Some(CatchAnimation::new(outcome, name));
            refresh_snapshot(store, snapshot, known_revision);
            if let Some(pending) = pending_evo {
                let to_name = pokedex
                    .get(pending.to_species_id)
                    .map(|s| s.name.as_str())
                    .unwrap_or("?");
                set_toast(
                    toast,
                    format!("Catch XP leveled up! Open Box [b] + [e] to evolve into {to_name}!"),
                    6,
                );
            }
        }
        Err(e) => {
            refresh_snapshot(store, snapshot, known_revision);
            set_toast(toast, e.to_string(), 4);
        }
    }
}

fn refresh_snapshot(
    store: &Store,
    snapshot: &mut crate::db::models::TrainerSnapshot,
    known_revision: &mut i64,
) {
    if let Ok(fresh) = store.load_snapshot() {
        *known_revision = fresh.profile.revision;
        *snapshot = fresh;
    }
}

fn set_toast(toast: &mut Option<(String, Instant)>, msg: String, secs: u64) {
    *toast = Some((msg, Instant::now() + Duration::from_secs(secs)));
}
