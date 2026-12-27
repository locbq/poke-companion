use crate::audio::{SfxKind, play_sfx};
use crate::config::{AppConfig, AppPaths, HudLayoutMode};
use crate::data::Pokedex;
use crate::data::species::pretty_item_key;
use crate::db::Store;
use crate::game::evolution::all_ready_evolutions;
use crate::game::shop::format_price;
use crate::game::{AwardResult, GameEngine, TaskSignalKind};
use crate::pet::speech::{
    SpeechEvent, SpeechTone, TaskSpeechEvent, random_speech, random_task_speech,
};
use crate::pet::{self, SessionLease};
use crate::pty::emulator::{TerminalEmulator, TerminalPaneWidget};
use crate::pty::{
    EmbeddedPty, PtyEvent, PtyHandle, PtyReceiver, encode_key_event, encode_paste,
    matches_focus_hotkey,
};
use crate::signals::adapters::spawn_native_log_watcher_with_tasks;
use crate::signals::git_watcher::spawn_git_watcher;
use crate::signals::pty_detector::PtyTurnDetector;
use crate::signals::task_context::{SessionTaskTracker, TaskPhase, TaskUpdate};
use crate::signals::{CompanionMood, SignalEvent};
use crate::ui::animations::{CatchAnimation, EvolutionAnimation};
use crate::ui::box_view::{BoxAction, BoxViewState};
use crate::ui::dex_view::DexViewState;
use crate::ui::hud::{HudRenderState, render_bar, render_sidebar};
use crate::ui::mart_view::MartViewState;
use crate::ui::{GB_GOLD, MUTED, SOFT_WHITE, TerminalGuard, centered_rect};
use anyhow::{Result, anyhow};
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Maximum PTY output bytes drained per pass-through / TUI iteration before flushing and polling input.
pub const SESSION_DRAIN_BYTE_BUDGET: usize = 256 * 1024;
/// Maximum wall time spent draining PTY output per iteration before servicing input, resize, and timers.
pub const SESSION_DRAIN_TIME_BUDGET: Duration = Duration::from_millis(4);
/// Bounded capacity for off-hot-path reward persistence signals.
pub const REWARD_QUEUE_CAPACITY: usize = 64;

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

/// Shared wakeup primitive so either PTY output OR priority input/resize/cancel wakes the loop
/// immediately without needing an intermediate unbounded forwarding queue.
#[derive(Default)]
pub struct PassthroughNotifier {
    signaled: Mutex<bool>,
    cvar: Condvar,
}

impl PassthroughNotifier {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn notify(&self) {
        if let Ok(mut flag) = self.signaled.lock() {
            *flag = true;
            self.cvar.notify_one();
        }
    }

    pub fn wait_timeout(&self, timeout: Duration) {
        if let Ok(mut flag) = self.signaled.lock() {
            if *flag {
                *flag = false;
                return;
            }
            if let Ok((mut guard, _)) = self.cvar.wait_timeout(flag, timeout) {
                *guard = false;
            }
        }
    }
}

#[derive(Debug, Clone)]
pub enum PassthroughControl {
    Stdin(Vec<u8>),
    Resize { rows: u16, cols: u16 },
    Cancel,
}

/// Priority control channel completely separate from the bounded PTY output stream so user
/// input, terminal resize, and cancellation are always deliverable even when PTY output is saturated.
#[derive(Clone)]
pub struct PassthroughControlQueue {
    inner: Arc<Mutex<VecDeque<(PassthroughControl, Instant)>>>,
    closed: Arc<AtomicBool>,
    notifier: Arc<PassthroughNotifier>,
}

impl PassthroughControlQueue {
    pub fn new(notifier: Arc<PassthroughNotifier>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::new())),
            closed: Arc::new(AtomicBool::new(false)),
            notifier,
        }
    }

    pub fn push(&self, ctrl: PassthroughControl) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        let Ok(mut q) = self.inner.lock() else {
            return false;
        };
        // Coalesce consecutive pending resize events so only the newest dimensions are applied.
        if matches!(ctrl, PassthroughControl::Resize { .. })
            && matches!(q.back(), Some((PassthroughControl::Resize { .. }, _)))
        {
            q.pop_back();
        }
        q.push_back((ctrl, Instant::now()));
        drop(q);
        self.notifier.notify();
        true
    }

    pub fn try_pop(&self) -> Option<(PassthroughControl, Instant)> {
        self.inner.lock().ok()?.pop_front()
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.notifier.notify();
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PassthroughBudget {
    pub max_bytes_per_iter: usize,
    pub max_time_per_iter: Duration,
    pub timer_interval: Duration,
}

impl Default for PassthroughBudget {
    fn default() -> Self {
        Self {
            max_bytes_per_iter: SESSION_DRAIN_BYTE_BUDGET,
            max_time_per_iter: SESSION_DRAIN_TIME_BUDGET,
            timer_interval: Duration::from_millis(120),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PassthroughStats {
    pub output_bytes: u64,
    pub flush_count: u64,
    pub control_events_handled: u64,
    pub input_latencies_us: Vec<u64>,
    pub peak_pty_queue_chunks: usize,
    pub peak_pty_queue_bytes: usize,
    pub cancelled: bool,
    pub sink_closed: bool,
}

/// Completed reward persistence outcome sent back from the dedicated `RewardWorker` thread.
pub enum RewardOutcome {
    Awarded {
        res: Box<AwardResult>,
        summary: String,
        toast: Option<String>,
        celebrating: bool,
    },
    TaskToast {
        text: String,
        tone: SpeechTone,
    },
    Error(String),
}

enum RewardQueueItem {
    Signal(SignalEvent),
    Task(TaskUpdate),
}

struct RewardQueueState {
    queue: VecDeque<RewardQueueItem>,
    finish: bool,
    cancel: bool,
}

/// Dedicated background worker that persists signal rewards using its own SQLite connection
/// so database I/O never stalls the PTY pass-through or TUI hot path.
pub struct RewardWorker {
    state: Arc<(Mutex<RewardQueueState>, Condvar)>,
    outcome_rx: mpsc::Receiver<RewardOutcome>,
    handle: Option<JoinHandle<()>>,
}

impl RewardWorker {
    pub fn spawn(
        paths: AppPaths,
        pokedex: Pokedex,
        config: AppConfig,
        provider: String,
        write_floating_mood: bool,
    ) -> Self {
        Self::spawn_with_cwd(paths, pokedex, config, provider, write_floating_mood, None)
    }

    pub fn spawn_with_cwd(
        paths: AppPaths,
        pokedex: Pokedex,
        config: AppConfig,
        provider: String,
        write_floating_mood: bool,
        cwd: Option<PathBuf>,
    ) -> Self {
        let state = Arc::new((
            Mutex::new(RewardQueueState {
                queue: VecDeque::new(),
                finish: false,
                cancel: false,
            }),
            Condvar::new(),
        ));
        let (outcome_tx, outcome_rx) = mpsc::channel();

        let state_bg = state.clone();
        let handle = thread::Builder::new()
            .name("poke-reward-worker".to_string())
            .spawn(move || {
                let mut worker_store = match Store::open(&paths.db_file, &config.trainer_name) {
                    Ok(s) => s,
                    Err(err) => {
                        let msg = format!("Save error: {err}");
                        if write_floating_mood {
                            let _ = pet::write_cli_mood(
                                &paths,
                                &provider,
                                CompanionMood::Idle,
                                Some(msg.clone()),
                            );
                        }
                        let _ = outcome_tx.send(RewardOutcome::Error(msg));
                        return;
                    }
                };

                let mut tracker = SessionTaskTracker::new(config.hud.custom_ticket_pattern.clone());
                tracker.set_pinned_task(pet::load_pinned_task(&paths));
                if let Some(ref dir) = cwd {
                    tracker.seed_cwd(&provider, None, dir, Instant::now());
                }

                let (lock, cvar) = &*state_bg;
                loop {
                    let item = {
                        let Ok(mut st) = lock.lock() else {
                            return;
                        };
                        loop {
                            if st.cancel {
                                return;
                            }
                            if let Some(item) = st.queue.pop_front() {
                                break item;
                            }
                            if st.finish {
                                return;
                            }
                            st = match cvar.wait(st) {
                                Ok(g) => g,
                                Err(_) => return,
                            };
                        }
                    };

                    // Refresh any external `poke task` pin change
                    tracker.set_pinned_task(pet::load_pinned_task(&paths));
                    let now = Instant::now();

                    match item {
                        RewardQueueItem::Task(upd) => {
                            let (ctx, should_speak) = tracker.observe(&upd, now);
                            if config.hud.pet_speech
                                && config.hud.task_aware_speech
                                && should_speak
                            {
                                let ptype = worker_store
                                    .load_snapshot()
                                    .ok()
                                    .and_then(|s| s.active_partner)
                                    .and_then(|p| pokedex.get(p.species_id))
                                    .map(|sp| sp.primary_type());
                                let ev = match upd.phase {
                                    TaskPhase::Starting => {
                                        Some(TaskSpeechEvent::Starting { ctx: &ctx })
                                    }
                                    TaskPhase::Doing => Some(TaskSpeechEvent::Doing { ctx: &ctx }),
                                    TaskPhase::HitSnag => {
                                        Some(TaskSpeechEvent::HitSnag { ctx: &ctx })
                                    }
                                    _ => None,
                                };
                                if let Some(speech_ev) = ev {
                                    let (line, tone) = random_task_speech(speech_ev, ptype);
                                    let display = tracker.active_display(now);
                                    if write_floating_mood {
                                        let _ = pet::write_cli_mood_with_task(
                                            &paths,
                                            &provider,
                                            CompanionMood::Thinking,
                                            Some(line.clone()),
                                            tone,
                                            display.as_ref().map(|d| d.label.clone()),
                                            display.and_then(|d| d.ticket),
                                        );
                                    }
                                    let _ = outcome_tx.send(RewardOutcome::TaskToast {
                                        text: line,
                                        tone,
                                    });
                                }
                            }
                        }
                        RewardQueueItem::Signal(sig) => {
                            let (task_ctx, doing_should_speak) = match sig.task_update.as_ref() {
                                Some(upd) => {
                                    let (c, speak) = tracker.observe(upd, now);
                                    (Some(c), speak)
                                }
                                None => (
                                    Some(tracker.context_for_provider(
                                        &sig.provider,
                                        sig.session_key.as_deref(),
                                        match sig.kind {
                                            TaskSignalKind::ToolBurst => TaskPhase::Doing,
                                            TaskSignalKind::GitCommit => TaskPhase::Committed,
                                            _ => TaskPhase::Finished,
                                        },
                                        now,
                                    )),
                                    false,
                                ),
                            };

                            match GameEngine::award_signal_event(
                                &mut worker_store,
                                &pokedex,
                                &config,
                                &sig,
                            ) {
                                Ok(res) if res.exp_gained > 0 => {
                                    let ptype = res
                                        .partner_species_id
                                        .and_then(|id| pokedex.get(id))
                                        .map(|s| s.primary_type());
                                    let (mut toast, mood, tone) = pet::speech_from_award_with_task(
                                        &res,
                                        Some(sig.kind),
                                        task_ctx.as_ref(),
                                        ptype,
                                        &pokedex,
                                        &config,
                                    );
                                    let is_milestone = res.leveled_up
                                        || res.pending_evolution.is_some()
                                        || res.spawned_encounter.is_some()
                                        || !res.dropped_items.is_empty();
                                    if sig.kind == TaskSignalKind::ToolBurst
                                        && !is_milestone
                                        && config.hud.task_aware_speech
                                        && !doing_should_speak
                                    {
                                        toast = None;
                                    }
                                    let celebrating = mood == CompanionMood::Celebrating;
                                    let display = tracker.active_display(now);
                                    if write_floating_mood {
                                        let _ = pet::write_cli_mood_with_task(
                                            &paths,
                                            &provider,
                                            mood,
                                            toast.clone(),
                                            tone,
                                            display.as_ref().map(|d| d.label.clone()),
                                            display.and_then(|d| d.ticket),
                                        );
                                    }
                                    let _ = outcome_tx.send(RewardOutcome::Awarded {
                                        res: Box::new(res),
                                        summary: sig.summary,
                                        toast,
                                        celebrating,
                                    });
                                }
                                Ok(_) => {}
                                Err(err) => {
                                    let msg = format!("Save error: {err}");
                                    if write_floating_mood {
                                        let _ = pet::write_cli_mood(
                                            &paths,
                                            &provider,
                                            CompanionMood::Idle,
                                            Some(msg.clone()),
                                        );
                                    }
                                    let _ = outcome_tx.send(RewardOutcome::Error(msg));
                                }
                            }
                        }
                    }
                }
            })
            .ok();

        Self {
            state,
            outcome_rx,
            handle,
        }
    }

    /// Non-blocking enqueue onto the bounded reward worker queue. Never stalls PTY I/O.
    pub fn enqueue(&self, sig: SignalEvent) -> bool {
        self.enqueue_item(RewardQueueItem::Signal(sig))
    }

    /// Non-blocking enqueue of a non-EXP task transition (`Starting`, `HitSnag`, step update).
    pub fn enqueue_task(&self, upd: TaskUpdate) -> bool {
        self.enqueue_item(RewardQueueItem::Task(upd))
    }

    fn enqueue_item(&self, item: RewardQueueItem) -> bool {
        let (lock, cvar) = &*self.state;
        let Ok(mut st) = lock.lock() else {
            return false;
        };
        if st.cancel || st.finish {
            return false;
        }
        if st.queue.len() >= REWARD_QUEUE_CAPACITY {
            // Bounded drop of oldest redundant queue item only when reward DB is severely backed up.
            st.queue.pop_front();
        }
        st.queue.push_back(item);
        cvar.notify_one();
        true
    }

    pub fn try_recv_outcome(&self) -> Option<RewardOutcome> {
        self.outcome_rx.try_recv().ok()
    }

    /// Stops the reward worker. When `drain` is false (cancellation), pending items are cleared
    /// immediately so shutdown never blocks; when `drain` is true, queued rewards flush cleanly.
    pub fn shutdown(&mut self, drain: bool) {
        {
            let (lock, cvar) = &*self.state;
            if let Ok(mut st) = lock.lock() {
                if drain {
                    st.finish = true;
                } else {
                    st.cancel = true;
                    st.queue.clear();
                }
                cvar.notify_all();
            }
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for RewardWorker {
    fn drop(&mut self) {
        self.shutdown(false);
    }
}

/// Core testable floating pass-through loop: reads directly from the bounded `PtyReceiver`
/// (zero forwarding queue), services priority input/resize/cancel BEFORE and AFTER every
/// bounded output drain, flushes `sink` once per iteration, and never drops terminal bytes.
#[allow(clippy::too_many_arguments)]
pub fn run_floating_passthrough_loop<W, FResize, FMood>(
    pty: &mut PtyHandle,
    pty_rx: &PtyReceiver,
    control: &PassthroughControlQueue,
    notifier: &Arc<PassthroughNotifier>,
    sink: &mut W,
    detector: &mut PtyTurnDetector,
    reward_worker: Option<&RewardWorker>,
    budget: PassthroughBudget,
    mut poll_resize: FResize,
    mut on_mood_change: FMood,
) -> Result<(i32, PassthroughStats)>
where
    W: Write,
    FResize: FnMut() -> Option<(u16, u16)>,
    FMood: FnMut(CompanionMood),
{
    let notify_pty = notifier.clone();
    pty_rx.set_wakeup(Some(Arc::new(move || notify_pty.notify())));

    let mut stats = PassthroughStats::default();
    let mut last_mood = detector.mood();
    let mut last_timer = Instant::now();
    let mut exit_code: Option<i32> = None;
    let mut fatal_err: Option<anyhow::Error> = None;

    let service_control = |control_q: &PassthroughControlQueue,
                           pty_ref: &mut PtyHandle,
                           pty_rx_ref: &PtyReceiver,
                           det: &mut PtyTurnDetector,
                           st: &mut PassthroughStats|
     -> bool {
        while let Some((ev, enqueued_at)) = control_q.try_pop() {
            st.control_events_handled += 1;
            match ev {
                PassthroughControl::Stdin(bytes) => {
                    st.input_latencies_us
                        .push(enqueued_at.elapsed().as_micros() as u64);
                    let is_enter = bytes.contains(&b'\r') || bytes.contains(&b'\n');
                    let _ = pty_ref.write_bytes(&bytes);
                    det.on_user_key(is_enter);
                }
                PassthroughControl::Resize { rows, cols } => {
                    st.input_latencies_us
                        .push(enqueued_at.elapsed().as_micros() as u64);
                    let _ = pty_ref.resize(rows, cols);
                }
                PassthroughControl::Cancel => {
                    st.input_latencies_us
                        .push(enqueued_at.elapsed().as_micros() as u64);
                    st.cancelled = true;
                    pty_rx_ref.close();
                    pty_ref.cancel();
                    return true;
                }
            }
        }
        false
    };

    'outer: loop {
        // 1. Priority control events ALWAYS run before draining output bursts.
        if service_control(control, pty, pty_rx, detector, &mut stats) {
            break 'outer;
        }

        // 2. Drain bounded byte / time budget directly from bounded PtyReceiver (never drops bytes).
        let drain_start = Instant::now();
        let mut iter_bytes = 0usize;
        let mut hit_budget = false;

        loop {
            match pty_rx.try_recv() {
                Ok(PtyEvent::Output(bytes)) => {
                    if let Err(_err) = sink.write_all(&bytes) {
                        // Early sink close (e.g. BrokenPipe): close receiver to unblock reader & cancel child.
                        stats.sink_closed = true;
                        pty_rx.close();
                        pty.cancel();
                        break 'outer;
                    }
                    iter_bytes += bytes.len();
                    stats.output_bytes += bytes.len() as u64;
                    if let Some(sig) = detector.on_pty_output(&bytes)
                        && let Some(rw) = reward_worker
                    {
                        rw.enqueue(sig);
                    }
                    if iter_bytes >= budget.max_bytes_per_iter
                        || drain_start.elapsed() >= budget.max_time_per_iter
                    {
                        hit_budget = true;
                        break;
                    }
                }
                Ok(PtyEvent::Exited(code)) => {
                    exit_code = Some(code);
                    break;
                }
                Ok(PtyEvent::Error(err)) => {
                    fatal_err = Some(anyhow!(err));
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if exit_code.is_none() && fatal_err.is_none() {
                        fatal_err = Some(anyhow!(
                            "PTY stream disconnected before reporting child exit status"
                        ));
                    }
                    break;
                }
            }
        }

        // 3. Flush once per drain batch.
        if iter_bytes > 0 {
            if sink.flush().is_err() {
                stats.sink_closed = true;
                pty_rx.close();
                pty.cancel();
                break 'outer;
            }
            stats.flush_count += 1;
        }

        if let Some(err) = fatal_err {
            let m = pty_rx.metrics();
            stats.peak_pty_queue_chunks = m.peak_chunks;
            stats.peak_pty_queue_bytes = m.peak_bytes;
            pty_rx.set_wakeup(None);
            return Err(err);
        }
        if exit_code.is_some() {
            break 'outer;
        }

        // 4. Service any priority input/resize/cancel that arrived during the drain/flush window.
        if service_control(control, pty, pty_rx, detector, &mut stats) {
            break 'outer;
        }

        // 5. Run due detector / resize / coalesced mood timers.
        if let Some(sig) = detector.poll_tick()
            && let Some(rw) = reward_worker
        {
            rw.enqueue(sig);
        }
        if let Some(rw) = reward_worker {
            while let Some(out) = rw.try_recv_outcome() {
                if let RewardOutcome::Awarded { celebrating: true, .. } = out {
                    detector.trigger_celebration(5);
                }
            }
        }
        if last_timer.elapsed() >= budget.timer_interval {
            last_timer = Instant::now();
            if let Some((rows, cols)) = poll_resize() {
                let _ = pty.resize(rows, cols);
            }
            let cur_mood = detector.mood();
            if cur_mood != last_mood {
                last_mood = cur_mood;
                on_mood_change(cur_mood);
            }
        }

        // 6. If more output is waiting behind our budget, loop immediately; otherwise wait for wakeup.
        if !hit_budget && !pty_rx.has_pending() {
            let wait_for = budget
                .timer_interval
                .saturating_sub(last_timer.elapsed())
                .max(Duration::from_millis(5));
            notifier.wait_timeout(wait_for);
        }
    }

    let m = pty_rx.metrics();
    stats.peak_pty_queue_chunks = m.peak_chunks;
    stats.peak_pty_queue_bytes = m.peak_bytes;
    pty_rx.set_wakeup(None);
    Ok((exit_code.unwrap_or(0), stats))
}

/// Runs the AI CLI at 100% full native terminal width & scrollback (transparent pass-through PTY)
/// while the cross-platform native Rust floating Pokemon pet hovers over the desktop.
#[allow(clippy::too_many_arguments)]
pub fn run_floating_pet_session(
    provider: &str,
    program: &str,
    args: &[String],
    cwd: PathBuf,
    _store: &mut Store,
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

    // RawModeGuard guarantees disable_raw_mode() on every normal or error exit.
    let _raw_guard = RawModeGuard::enter()?;
    let mut detector = PtyTurnDetector::new(provider, config.gameplay.turn_cooldown_secs);

    let notifier = PassthroughNotifier::new();
    let control = PassthroughControlQueue::new(notifier.clone());

    // Stdin reader pushes directly onto the priority control queue (never blocked behind PTY output).
    let ctrl_in = control.clone();
    thread::Builder::new()
        .name("poke-stdin-reader".to_string())
        .spawn(move || {
            let mut stdin = io::stdin();
            let mut buf = [0u8; 1024];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if !ctrl_in.push(PassthroughControl::Stdin(buf[..n].to_vec())) {
                            break;
                        }
                    }
                }
            }
        })
        .ok();

    // Dedicated off-hot-path reward persistence worker with its own SQLite connection.
    let mut reward_worker = RewardWorker::spawn_with_cwd(
        paths.clone(),
        pokedex.clone(),
        config.clone(),
        provider.to_string(),
        true,
        Some(cwd.clone()),
    );

    let (sig_tx, sig_rx) = mpsc::channel::<SignalEvent>();
    let (task_tx, task_rx) = mpsc::channel::<TaskUpdate>();
    let stop_flag = Arc::new(AtomicBool::new(false));
    spawn_git_watcher(
        cwd,
        provider.to_string(),
        sig_tx.clone(),
        stop_flag.clone(),
    );
    spawn_native_log_watcher_with_tasks(
        provider.to_string(),
        sig_tx,
        Some(task_tx),
        config.hud.custom_ticket_pattern.clone(),
        stop_flag.clone(),
    );

    let rw_state = reward_worker.state.clone();
    let stop_sig = stop_flag.clone();
    thread::Builder::new()
        .name("poke-signal-bridge".to_string())
        .spawn(move || {
            while !stop_sig.load(Ordering::Relaxed) {
                while let Ok(upd) = task_rx.try_recv() {
                    let (lock, cvar) = &*rw_state;
                    if let Ok(mut st) = lock.lock() {
                        if st.cancel || st.finish {
                            return;
                        }
                        if st.queue.len() >= REWARD_QUEUE_CAPACITY {
                            st.queue.pop_front();
                        }
                        st.queue.push_back(RewardQueueItem::Task(upd));
                        cvar.notify_one();
                    }
                }
                match sig_rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(sig) => {
                        let (lock, cvar) = &*rw_state;
                        if let Ok(mut st) = lock.lock() {
                            if st.cancel || st.finish {
                                break;
                            }
                            if st.queue.len() >= REWARD_QUEUE_CAPACITY {
                                st.queue.pop_front();
                            }
                            st.queue.push_back(RewardQueueItem::Signal(sig));
                            cvar.notify_one();
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .ok();

    let mut stdout = io::stdout();
    let result = run_floating_passthrough_loop(
        &mut pty,
        &pty_rx,
        &control,
        &notifier,
        &mut stdout,
        &mut detector,
        Some(&reward_worker),
        PassthroughBudget::default(),
        || {
            if let Ok((cols, rows)) = crossterm::terminal::size()
                && (cols != cur_cols || rows != cur_rows)
            {
                cur_cols = cols;
                cur_rows = rows;
                return Some((rows, cols));
            }
            None
        },
        |mood| {
            let _ = pet::write_cli_mood(paths, provider, mood, None);
        },
    );

    control.close();
    stop_flag.store(true, Ordering::Relaxed);
    let drain_rewards = matches!(result, Ok((_, ref s)) if !s.cancelled && !s.sink_closed);
    reward_worker.shutdown(drain_rewards);
    let _ = pet::write_cli_mood(paths, "", CompanionMood::Idle, None);

    result.map(|(code, _)| code)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SplitDrainOutcome {
    pub bytes_drained: usize,
    pub hit_budget: bool,
    pub exited: Option<i32>,
}

/// Drains at most `max_bytes` or `max_time` from the bounded `PtyReceiver` into the VT100
/// terminal emulator without dropping terminal bytes or blocking on reward DB persistence.
pub fn drain_pty_into_emulator_budgeted(
    pty_rx: &PtyReceiver,
    emu: &mut TerminalEmulator,
    detector: &mut PtyTurnDetector,
    reward_worker: Option<&RewardWorker>,
    max_bytes: usize,
    max_time: Duration,
) -> Result<SplitDrainOutcome> {
    let start = Instant::now();
    let mut out = SplitDrainOutcome::default();

    loop {
        match pty_rx.try_recv() {
            Ok(PtyEvent::Output(bytes)) => {
                emu.process(&bytes);
                out.bytes_drained += bytes.len();
                if let Some(sig) = detector.on_pty_output(&bytes)
                    && let Some(rw) = reward_worker
                {
                    rw.enqueue(sig);
                }
                if out.bytes_drained >= max_bytes || start.elapsed() >= max_time {
                    out.hit_budget = true;
                    break;
                }
            }
            Ok(PtyEvent::Exited(code)) => {
                out.exited = Some(code);
                break;
            }
            Ok(PtyEvent::Error(err)) => {
                return Err(anyhow!(err));
            }
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                return Err(anyhow!(
                    "PTY stream disconnected before reporting child exit status"
                ));
            }
        }
    }

    Ok(out)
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
    // TerminalGuard guarantees raw mode & alternate screen restoration on every normal or error exit.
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

    let mut reward_worker = RewardWorker::spawn_with_cwd(
        paths.clone(),
        pokedex.clone(),
        config.clone(),
        provider.to_string(),
        false,
        Some(cwd.clone()),
    );

    let (sig_tx, sig_rx) = mpsc::channel::<SignalEvent>();
    let (task_tx, task_rx) = mpsc::channel::<TaskUpdate>();
    let stop_flag = Arc::new(AtomicBool::new(false));
    spawn_git_watcher(
        cwd.clone(),
        provider.to_string(),
        sig_tx.clone(),
        stop_flag.clone(),
    );
    spawn_native_log_watcher_with_tasks(
        provider.to_string(),
        sig_tx,
        Some(task_tx),
        config.hud.custom_ticket_pattern.clone(),
        stop_flag.clone(),
    );

    let mut snapshot = store.load_snapshot()?;
    let mut known_revision = snapshot.profile.revision;
    let mut last_db_poll = Instant::now();
    let mut last_draw = Instant::now() - Duration::from_secs(1);

    let mut hud_focused = false;
    let mut modal = SessionModal::None;
    let mut evolution_anim: Option<EvolutionAnimation> = None;
    let mut catch_anim: Option<CatchAnimation> = None;
    let mut toast: Option<(String, Instant)> = None;
    let exit_code;

    loop {
        // 1. Drain a bounded slice of PTY output (256 KiB / 4 ms max) so bursts never starve input/resize.
        let drain = drain_pty_into_emulator_budgeted(
            &pty.rx,
            &mut emu,
            &mut detector,
            Some(&reward_worker),
            SESSION_DRAIN_BYTE_BUDGET,
            SESSION_DRAIN_TIME_BUDGET,
        )?;
        if let Some(code) = drain.exited {
            exit_code = code;
            break;
        }

        // 2. Forward background watcher signals & PTY settle ticks to off-hot-path RewardWorker,
        //    and drain any completed reward outcomes onto the HUD.
        while let Ok(upd) = task_rx.try_recv() {
            reward_worker.enqueue_task(upd);
        }
        while let Ok(sig) = sig_rx.try_recv() {
            reward_worker.enqueue(sig);
        }
        if let Some(sig) = detector.poll_tick() {
            reward_worker.enqueue(sig);
        }
        while let Some(outcome) = reward_worker.try_recv_outcome() {
            apply_reward_outcome(
                outcome,
                pokedex,
                config,
                &mut detector,
                &mut toast,
            );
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

        // 5. Render TUI frame (coalescing redundant redraws to ~60fps during heavy PTY bursts
        //    so throughput and input polling stay snappy without dropping terminal bytes).
        let should_draw = !drain.hit_budget || last_draw.elapsed() >= Duration::from_millis(16);
        if should_draw {
            last_draw = Instant::now();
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
        }

        // 6. Poll input immediately (0ms wait when more PTY chunks are queued, ~16ms when idle)
        let poll_timeout = if drain.hit_budget || pty.rx.has_pending() {
            Duration::ZERO
        } else {
            Duration::from_millis(16)
        };
        if event::poll(poll_timeout)? {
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
    reward_worker.shutdown(true);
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

fn apply_reward_outcome(
    outcome: RewardOutcome,
    pokedex: &Pokedex,
    config: &AppConfig,
    detector: &mut PtyTurnDetector,
    toast: &mut Option<(String, Instant)>,
) {
    let (res, summary, speech_toast, celebrating) = match outcome {
        RewardOutcome::Error(msg) => {
            set_toast(toast, msg, 4);
            return;
        }
        RewardOutcome::TaskToast { text, .. } => {
            if config.hud.pet_speech {
                set_toast(toast, text, 6);
            }
            return;
        }
        RewardOutcome::Awarded {
            res,
            summary,
            toast,
            celebrating,
        } => (res, summary, toast, celebrating),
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
    } else if config.hud.pet_speech
        && config.hud.task_aware_speech
        && let Some(line) = speech_toast
    {
        if celebrating {
            detector.trigger_celebration(4);
        }
        set_toast(toast, line, 6);
    } else if res.exp_gained >= 20 {
        detector.trigger_celebration(4);
        set_toast(
            toast,
            format!(
                "+{} XP (+{}) {}",
                res.exp_gained,
                format_price(res.coins_gained),
                summary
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
