use crate::audio::{SfxKind, play_sfx};
use crate::config::{AppConfig, AppPaths, HudLayoutMode};
use crate::data::Pokedex;
use crate::data::species::pretty_item_key;
use crate::db::Store;
use crate::game::encounter::wild_remaining_secs;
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
use crate::signals::adapters::spawn_ordered_watcher;
use crate::signals::git_watcher::spawn_git_sink;
use crate::signals::log_tail::LogUpdate;
use crate::signals::pty_detector::PtyTurnDetector;
use crate::signals::task_context::{SessionTaskTracker, TaskPhase, TaskUpdate};
use crate::signals::{CompanionMood, SignalEvent};
use crate::ui::animations::{CatchAnimation, EvolutionAnimation};
use crate::ui::box_view::{BoxAction, BoxViewState};
use crate::ui::dex_view::DexViewState;
use crate::ui::hud::{HudRenderState, render_bar, render_sidebar};
use crate::ui::mart_view::MartViewState;
use crate::ui::{
    GB_GOLD, MUTED, SOFT_WHITE, TerminalGuard, centered_rect, install_terminal_panic_hook_once,
    set_raw_mode_active,
};
use anyhow::{Result, anyhow};
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use std::collections::VecDeque;
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::fd::AsRawFd;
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
pub const REWARD_QUEUE_CAPACITY: usize = 128;
/// Hard upper bound on recorded control-input latency samples in `PassthroughStats`.
pub const MAX_INPUT_LATENCY_SAMPLES: usize = 1024;

struct RawModeGuard;

impl RawModeGuard {
    fn enter() -> Result<Self> {
        install_terminal_panic_hook_once();
        enable_raw_mode()?;
        set_raw_mode_active(true);
        Ok(Self)
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        set_raw_mode_active(false);
        let _ = disable_raw_mode();
    }
}

/// RAII guard that guarantees background watcher threads (`git_watcher`, `log_watcher`,
/// `poke-signal-bridge`) receive their stop signal even on early `?` returns or panics.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// RAII guard ensuring `PassthroughControlQueue::close()` always runs (including on unwind)
/// so `poke-stdin-reader` exits promptly instead of leaking.
struct CloseControlOnDrop(PassthroughControlQueue);

impl Drop for CloseControlOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

fn notify_detector_user_bytes(detector: &mut PtyTurnDetector, bytes: &[u8], is_enter: bool) {
    if bytes.contains(&0x03) {
        detector.on_user_cancel();
    } else {
        detector.on_user_key(is_enter);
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

const MAX_INPUT_BYTES: usize = 64 * 1024;
const INPUT_CHUNK: usize = 4096;

#[derive(Default)]
struct InputState {
    queue: VecDeque<(PassthroughControl, Instant)>,
    bytes: usize,
}

#[derive(Clone)]
pub struct PassthroughControlQueue {
    inner: Arc<Mutex<InputState>>,
    space: Arc<Condvar>,
    closed: Arc<AtomicBool>,
    notifier: Arc<PassthroughNotifier>,
}

impl PassthroughControlQueue {
    pub fn new(notifier: Arc<PassthroughNotifier>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(InputState::default())),
            space: Arc::new(Condvar::new()),
            closed: Arc::new(AtomicBool::new(false)),
            notifier,
        }
    }

    pub fn push(&self, ctrl: PassthroughControl) -> bool {
        if self.is_closed() {
            return false;
        }
        let Ok(mut state) = self.inner.lock() else {
            return false;
        };
        if self.is_closed() {
            return false;
        }
        match ctrl {
            PassthroughControl::Stdin(bytes) => {
                for chunk in bytes.chunks(INPUT_CHUNK) {
                    while state.bytes + chunk.len() > MAX_INPUT_BYTES {
                        if self.is_closed() {
                            return false;
                        }
                        let Ok(next) = self.space.wait(state) else {
                            return false;
                        };
                        state = next;
                    }
                    if self.is_closed() {
                        return false;
                    }
                    state.bytes += chunk.len();
                    state
                        .queue
                        .push_back((PassthroughControl::Stdin(chunk.to_vec()), Instant::now()));
                    self.notifier.notify();
                }
            }
            PassthroughControl::Cancel => {
                state.queue.clear();
                state.bytes = 0;
                state.queue.push_front((ctrl, Instant::now()));
                self.closed.store(true, Ordering::Release);
                self.space.notify_all();
            }
            PassthroughControl::Resize { .. } => {
                if matches!(
                    state.queue.front(),
                    Some((PassthroughControl::Resize { .. }, _))
                ) {
                    state.queue.pop_front();
                }
                state.queue.push_front((ctrl, Instant::now()));
            }
        }
        drop(state);
        self.notifier.notify();
        true
    }

    pub fn try_pop(&self) -> Option<(PassthroughControl, Instant)> {
        self.try_dispatch(None)
    }

    fn try_dispatch(
        &self,
        writer: Option<&mpsc::SyncSender<Vec<u8>>>,
    ) -> Option<(PassthroughControl, Instant)> {
        let mut state = self.inner.lock().ok()?;
        if let Some((PassthroughControl::Stdin(bytes), _)) = state.queue.front() {
            if let Some(writer) = writer {
                match writer.try_send(bytes.clone()) {
                    Ok(()) => {}
                    Err(mpsc::TrySendError::Full(_)) => return None,
                    Err(mpsc::TrySendError::Disconnected(_)) => {
                        return Some((PassthroughControl::Cancel, Instant::now()));
                    }
                }
            }
            state.bytes -= bytes.len();
            self.space.notify_all();
        }
        state.queue.pop_front()
    }

    pub fn close(&self) {
        let _guard = self.inner.lock();
        self.closed.store(true, Ordering::Release);
        self.space.notify_all();
        self.notifier.notify();
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PassthroughBudget {
    pub max_bytes_per_iter: usize,
    pub max_time_per_iter: Duration,
    pub timer_interval: Duration,
    /// Record per-control-event input latencies in `PassthroughStats` (capped at
    /// `MAX_INPUT_LATENCY_SAMPLES`). Defaults to `true` for tests/telemetry; disabled in
    /// production `run_floating_pet_session` where stats are discarded on exit.
    pub record_input_latencies: bool,
}

impl Default for PassthroughBudget {
    fn default() -> Self {
        Self {
            max_bytes_per_iter: SESSION_DRAIN_BYTE_BUDGET,
            max_time_per_iter: SESSION_DRAIN_TIME_BUDGET,
            timer_interval: Duration::from_millis(120),
            record_input_latencies: true,
        }
    }
}

fn record_input_latency_sample(
    stats: &mut PassthroughStats,
    record: bool,
    enqueued_at: Instant,
) {
    if !record {
        return;
    }
    let sample = enqueued_at.elapsed().as_micros() as u64;
    if stats.input_latencies_us.len() < MAX_INPUT_LATENCY_SAMPLES {
        stats.input_latencies_us.push(sample);
    } else if MAX_INPUT_LATENCY_SAMPLES > 0 {
        let slot = ((stats.control_events_handled.saturating_sub(1)) as usize)
            % MAX_INPUT_LATENCY_SAMPLES;
        stats.input_latencies_us[slot] = sample;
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
    Mood(CompanionMood),
}

fn reward_worker_speech_config(config: &AppConfig, write_floating_mood: bool) -> AppConfig {
    let mut speech_config = config.clone();
    if !write_floating_mood {
        // In split `--tui` mode (`write_floating_mood == false`), `apply_reward_outcome` on the
        // TUI thread is the single audio caller using live mutable `config.audio` (including `[s]`
        // mute toggles). Keep `RewardWorker`'s copy muted so chimes never play twice or ignore mute.
        speech_config.audio.enabled = false;
    }
    speech_config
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
                        if let Ok(mut state) = state_bg.0.lock() {
                            state.cancel = true;
                            state_bg.1.notify_all();
                        }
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
                let mut config = config;
                let mut pokedex = pokedex;
                let mut speech_config = reward_worker_speech_config(&config, write_floating_mood);
                let mut last_config = None;
                let mut last_written_mood: Option<CompanionMood> = None;
                let mut last_written_display: Option<(String, Option<String>)> = None;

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
                                cvar.notify_all();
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

                    if let Ok(meta) = std::fs::metadata(&paths.config_file)
                        && last_config != Some((meta.modified().ok(), meta.len()))
                        && let Ok(fresh) = AppConfig::load_or_create(&paths)
                    {
                        last_config = Some((meta.modified().ok(), meta.len()));
                        config = fresh;
                        pokedex.set_enabled_generations(&config.gameplay.enabled_generations);
                        tracker.set_custom_ticket_pattern(config.hud.custom_ticket_pattern.clone());
                        speech_config = reward_worker_speech_config(&config, write_floating_mood);
                    }
                    // Refresh any external `poke task` pin change
                    tracker.set_pinned_task(pet::load_pinned_task(&paths));
                    let now = Instant::now();

                    match item {
                        RewardQueueItem::Mood(mood) => {
                            if write_floating_mood {
                                let display = tracker.active_display(now);
                                let display_pair = display
                                    .as_ref()
                                    .map(|d| (d.label.clone(), d.ticket.clone()));
                                if last_written_mood != Some(mood)
                                    || last_written_display != display_pair
                                {
                                    let _ = pet::write_cli_mood_with_task(
                                        &paths,
                                        &provider,
                                        mood,
                                        None,
                                        SpeechTone::Normal,
                                        display.as_ref().map(|d| d.label.clone()),
                                        display.and_then(|d| d.ticket),
                                    );
                                    last_written_mood = Some(mood);
                                    last_written_display = display_pair;
                                }
                            }
                        }
                        RewardQueueItem::Task(upd) => {
                            let (ctx, should_speak) = tracker.observe(&upd, now);
                            if config.hud.pet_speech
                                && config.hud.task_aware_speech
                                && should_speak
                            {
                                let ptypes = worker_store
                                    .active_partner_species_id()
                                    .ok()
                                    .flatten()
                                    .and_then(|id| pokedex.get(id))
                                    .map(|sp| sp.types.as_slice())
                                    .unwrap_or(&[]);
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
                                    let (line, tone) = random_task_speech(speech_ev, ptypes);
                                    let display = tracker.active_display(now);
                                    let display_pair = display
                                        .as_ref()
                                        .map(|d| (d.label.clone(), d.ticket.clone()));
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
                                        last_written_mood = Some(CompanionMood::Thinking);
                                        last_written_display = display_pair;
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
                                    let ptypes = res
                                        .partner_species_id
                                        .and_then(|id| pokedex.get(id))
                                        .map(|s| s.types.as_slice())
                                        .unwrap_or(&[]);
                                    let (mut toast, mood, tone) = pet::speech_from_award_with_task(
                                        &res,
                                        Some(sig.kind),
                                        task_ctx.as_ref(),
                                        ptypes,
                                        &pokedex,
                                        &speech_config,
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
                                    let display_pair = display
                                        .as_ref()
                                        .map(|d| (d.label.clone(), d.ticket.clone()));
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
                                        last_written_mood = Some(mood);
                                        last_written_display = display_pair;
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
                                        let display = tracker.active_display(now);
                                        let display_pair = display
                                            .as_ref()
                                            .map(|d| (d.label.clone(), d.ticket.clone()));
                                        let _ = pet::write_cli_mood_with_task(
                                            &paths,
                                            &provider,
                                            CompanionMood::Idle,
                                            Some(msg.clone()),
                                            SpeechTone::Normal,
                                            display.as_ref().map(|d| d.label.clone()),
                                            display.and_then(|d| d.ticket),
                                        );
                                        last_written_mood = Some(CompanionMood::Idle);
                                        last_written_display = display_pair;
                                    }
                                    let _ = outcome_tx.send(RewardOutcome::Error(msg));
                                }
                            }
                        }
                    }
                }
            })
            .ok();

        if handle.is_none() {
            state.0.lock().unwrap().cancel = true;
        }
        Self {
            state,
            outcome_rx,
            handle,
        }
    }

    fn submit_terminal_signal(&self, signal: SignalEvent) {
        if !self.enqueue(signal) {
            eprintln!("Reward queue unavailable, signal rejected");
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

    /// Non-blocking enqueue of a companion mood transition so `RewardWorker` remains the sole
    /// writer of `cli_mood.json`, off the PTY hot path and preserving active task context.
    pub fn enqueue_mood(&self, mood: CompanionMood) -> bool {
        self.enqueue_item(RewardQueueItem::Mood(mood))
    }

    fn enqueue_item(&self, item: RewardQueueItem) -> bool {
        Self::admit(&self.state, item, false)
    }

    fn watch(&self, cwd: PathBuf, provider: &str, config: &AppConfig, stop: Arc<AtomicBool>) {
        let git_state = self.state.clone();
        spawn_git_sink(cwd, provider.to_owned(), stop.clone(), move |event| {
            Self::admit(&git_state, RewardQueueItem::Signal(event), true)
        });
        let log_state = self.state.clone();
        spawn_ordered_watcher(
            provider.to_owned(),
            config.hud.custom_ticket_pattern.clone(),
            stop,
            move |update| {
                let item = match update {
                    LogUpdate::Signal(ev) => RewardQueueItem::Signal(ev),
                    LogUpdate::Task(task) => RewardQueueItem::Task(task),
                };
                Self::admit(&log_state, item, true)
            },
        );
    }

    fn admit(
        state: &(Mutex<RewardQueueState>, Condvar),
        item: RewardQueueItem,
        wait: bool,
    ) -> bool {
        let (lock, cvar) = state;
        let Ok(mut st) = lock.lock() else {
            return false;
        };
        if st.cancel || st.finish {
            return false;
        }
        // Only duplicate adjacent updates are disposable. An intervening signal or task
        // can change the final session phase, so never coalesce across it.
        if let (RewardQueueItem::Task(next), Some(RewardQueueItem::Task(previous))) =
            (&item, st.queue.back())
            && next == previous
        {
            return true;
        }
        if matches!(item, RewardQueueItem::Mood(_))
            && matches!(st.queue.back(), Some(RewardQueueItem::Mood(_)))
        {
            st.queue.pop_back();
        }
        // Background producers wait and leave space for terminal-originated signals.
        let limit = if wait || !matches!(item, RewardQueueItem::Signal(_)) {
            REWARD_QUEUE_CAPACITY - 16
        } else {
            REWARD_QUEUE_CAPACITY
        };
        while st.queue.len() >= limit {
            if !wait {
                return false;
            }
            let Ok(next) = cvar.wait(st) else {
                return false;
            };
            st = next;
            if st.cancel || st.finish {
                return false;
            }
        }
        st.queue.push_back(item);
        cvar.notify_all();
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

    let input_wake = control.notifier.clone();
    let writer = pty.input_writer(move || input_wake.notify())?;
    let record_latencies = budget.record_input_latencies;
    let service_control = |control_q: &PassthroughControlQueue,
                           pty_ref: &mut PtyHandle,
                           pty_rx_ref: &PtyReceiver,
                           det: &mut PtyTurnDetector,
                           st: &mut PassthroughStats|
     -> bool {
        for _ in 0..16 {
            let Some((ev, enqueued_at)) = control_q.try_dispatch(Some(&writer)) else {
                break;
            };
            st.control_events_handled += 1;
            record_input_latency_sample(st, record_latencies, enqueued_at);
            match ev {
                PassthroughControl::Stdin(bytes) => {
                    let is_enter = bytes.contains(&b'\r') || bytes.contains(&b'\n');
                    notify_detector_user_bytes(det, &bytes, is_enter);
                }
                PassthroughControl::Resize { rows, cols } => {
                    let _ = pty_ref.resize(rows, cols);
                }
                PassthroughControl::Cancel => {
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
                        rw.submit_terminal_signal(sig);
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
            rw.submit_terminal_signal(sig);
        }
        if let Some(rw) = reward_worker {
            while let Some(out) = rw.try_recv_outcome() {
                match out {
                    RewardOutcome::Awarded {
                        celebrating: true, ..
                    } => detector.trigger_celebration(5),
                    RewardOutcome::Error(message) => eprintln!("{message}"),
                    _ => {}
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

// On non-Unix platforms stdin reads directly without POSIX poll(2), so only `Ready` is constructed.
#[cfg_attr(not(unix), allow(dead_code))]
enum StdinWaitOutcome {
    Ready,
    Timeout,
    Interrupted,
    Error,
}

#[cfg(unix)]
fn poll_fd_readable(fd: std::ffi::c_int, timeout_ms: std::ffi::c_int) -> StdinWaitOutcome {
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    type NfdsT = std::ffi::c_uint;
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )))]
    type NfdsT = std::ffi::c_ulong;

    #[repr(C)]
    struct PollFd {
        fd: std::ffi::c_int,
        events: std::ffi::c_short,
        revents: std::ffi::c_short,
    }

    const POLLIN: std::ffi::c_short = 0x0001;

    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: NfdsT, timeout: std::ffi::c_int) -> std::ffi::c_int;
    }

    let mut pfd = PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    };
    // SAFETY: `pfd` is a valid stack-allocated `PollFd` and `nfds` is 1.
    let rc = unsafe { poll(&mut pfd, 1, timeout_ms) };
    if rc > 0 {
        StdinWaitOutcome::Ready
    } else if rc == 0 {
        StdinWaitOutcome::Timeout
    } else if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
        StdinWaitOutcome::Interrupted
    } else {
        StdinWaitOutcome::Error
    }
}

#[cfg(unix)]
struct RawFdReader(std::ffi::c_int);

#[cfg(unix)]
impl Read for RawFdReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        unsafe extern "C" {
            fn read(fd: std::ffi::c_int, buf: *mut std::ffi::c_void, count: usize) -> isize;
        }
        // SAFETY: `buf.as_mut_ptr()` is valid for `buf.len()` writable bytes.
        let n = unsafe { read(self.0, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }
}

#[cfg(unix)]
fn pump_raw_fd_into_control(
    fd: std::ffi::c_int,
    timeout_ms: std::ffi::c_int,
    ctrl_in: &PassthroughControlQueue,
) {
    // Reading raw fd via unbuffered POSIX `read(2)` guarantees every unread byte stays
    // visible to `poll(2)` (unlike `std::io::stdin()`, whose internal 8 KiB `BufReader`
    // would drain >1024-byte pastes out of the kernel and trap the tail in userspace).
    pump_stdin_into_control(RawFdReader(fd), ctrl_in, |r| {
        poll_fd_readable(r.0, timeout_ms)
    });
}

fn pump_stdin_into_control<R, FWait>(
    mut reader: R,
    ctrl_in: &PassthroughControlQueue,
    mut wait_readable: FWait,
) where
    R: Read,
    FWait: FnMut(&R) -> StdinWaitOutcome,
{
    let mut buf = [0u8; 1024];
    loop {
        if ctrl_in.is_closed() {
            break;
        }
        match wait_readable(&reader) {
            StdinWaitOutcome::Ready => {}
            StdinWaitOutcome::Timeout | StdinWaitOutcome::Interrupted => continue,
            StdinWaitOutcome::Error => break,
        }
        if ctrl_in.is_closed() {
            break;
        }
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if !ctrl_in.push(PassthroughControl::Stdin(buf[..n].to_vec())) {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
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
    let _close_control_guard = CloseControlOnDrop(control.clone());

    // Stdin reader pushes directly onto the priority control queue (never blocked behind PTY output).
    // On Unix, poll(2) + unbuffered raw read(2) on fd 0 lets the thread exit promptly when the
    // session ends, retries EINTR so SIGWINCH never kills input, and never traps large pastes
    // inside `std::io::Stdin`'s userspace BufReader.
    let ctrl_in = control.clone();
    thread::Builder::new()
        .name("poke-stdin-reader".to_string())
        .spawn(move || {
            #[cfg(unix)]
            {
                let stdin_fd = io::stdin().as_raw_fd();
                pump_raw_fd_into_control(stdin_fd, 100, &ctrl_in);
            }
            #[cfg(not(unix))]
            {
                let stdin = io::stdin();
                pump_stdin_into_control(stdin, &ctrl_in, |_| StdinWaitOutcome::Ready);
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

    let stop_flag = Arc::new(AtomicBool::new(false));
    let _stop_guard = StopOnDrop(stop_flag.clone());
    reward_worker.watch(cwd, provider, config, stop_flag.clone());

    let mut stdout = io::stdout();
    let result = run_floating_passthrough_loop(
        &mut pty,
        &pty_rx,
        &control,
        &notifier,
        &mut stdout,
        &mut detector,
        Some(&reward_worker),
        PassthroughBudget {
            record_input_latencies: false,
            ..PassthroughBudget::default()
        },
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
            reward_worker.enqueue_mood(mood);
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
                    rw.submit_terminal_signal(sig);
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
    BallPicker(usize, i64),
}

fn should_draw_wrapped_frame(
    dirty: bool,
    last_draw: Option<Instant>,
    now: Instant,
    hit_budget: bool,
    has_pending_pty: bool,
) -> bool {
    dirty
        && (last_draw
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(16))
            || (!hit_budget && !has_pending_pty))
}

fn is_wild_encounter_due_to_expire(
    snapshot: &crate::db::models::TrainerSnapshot,
    pokedex: &Pokedex,
) -> bool {
    snapshot
        .wild_encounter
        .as_ref()
        .is_some_and(|w| wild_remaining_secs(w, pokedex).is_some_and(|rem| rem <= 0))
}

fn dismiss_message(store: &mut Store, id: i64) -> String {
    match GameEngine::dismiss_wild_encounter_for(store, Some(id)) {
        Ok(true) => "Got away safely!".to_owned(),
        Ok(false) => "The encounter has already changed.".to_owned(),
        Err(err) => format!("Could not dismiss encounter: {err}"),
    }
}

fn sync_modal_with_snapshot(
    modal: &mut SessionModal,
    snapshot: &crate::db::models::TrainerSnapshot,
) -> bool {
    if let SessionModal::BallPicker(_, id) = modal
        && snapshot
            .wild_encounter
            .as_ref()
            .map(|wild| wild.encounter_id)
            != Some(*id)
    {
        *modal = SessionModal::None;
        true
    } else {
        false
    }
}

fn handle_modal_paste(modal: &mut SessionModal, text: &str) -> bool {
    match modal {
        SessionModal::Box(st) => {
            if st.renaming {
                st.handle_paste(text);
                true
            } else {
                false
            }
        }
        SessionModal::Dex(st) => {
            if st.searching {
                st.handle_paste(text);
                true
            } else {
                false
            }
        }
        SessionModal::Mart(_) | SessionModal::BallPicker(..) | SessionModal::None => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn advance_evolution_commit(
    evolution_anim: &mut Option<EvolutionAnimation>,
    store: &mut Store,
    pokedex: &Pokedex,
    config: &AppConfig,
    detector: &mut PtyTurnDetector,
    snapshot: &mut crate::db::models::TrainerSnapshot,
    known_revision: &mut i64,
    toast: &mut Option<(String, Instant)>,
) -> bool {
    let mut changed = evolution_anim.is_some();
    let mut clear_on_err = false;
    if let Some(evo) = evolution_anim.as_mut()
        && evo.ready_to_commit()
    {
        match GameEngine::complete_evolution(store, pokedex, &evo.pending) {
            Ok(new_name) => {
                evo.committed = true;
                play_sfx(&config.audio, SfxKind::Evolution);
                detector.trigger_celebration(6);
                refresh_snapshot(store, snapshot, known_revision);
                set_toast(toast, format!("Evolved into {new_name}!"), 5);
            }
            Err(err) => {
                clear_on_err = true;
                refresh_snapshot(store, snapshot, known_revision);
                set_toast(toast, err.to_string(), 4);
            }
        }
        changed = true;
    }
    if clear_on_err || evolution_anim.as_ref().is_some_and(|e| e.is_finished()) {
        *evolution_anim = None;
        changed = true;
    }
    changed
}

#[allow(clippy::too_many_arguments)]
fn handle_reward_outcome(
    outcome: RewardOutcome,
    store: &Store,
    pokedex: &Pokedex,
    config: &AppConfig,
    detector: &mut PtyTurnDetector,
    toast: &mut Option<(String, Instant)>,
    snapshot: &mut crate::db::models::TrainerSnapshot,
    known_revision: &mut i64,
) {
    if matches!(outcome, RewardOutcome::Awarded { .. }) {
        refresh_snapshot(store, snapshot, known_revision);
    }
    apply_reward_outcome(outcome, pokedex, config, detector, toast);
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

    let mut settings = crate::config::SettingsPoll::default();
    let mut active_dex = pokedex.clone();
    let pokedex = &mut active_dex;
    let mut layout_mode = config.hud.mode;
    let initial_size = guard.terminal.size()?;
    let init_area = Rect::new(0, 0, initial_size.width, initial_size.height);
    let (init_cli_rect, _, _) = compute_split(init_area, layout_mode, config, false);

    let pty = EmbeddedPty::spawn(
        program,
        args,
        &cwd,
        provider,
        init_cli_rect.height,
        init_cli_rect.width,
    )?;
    let writer = pty.input_writer()?;
    let mut pending_input = Vec::<u8>::new();
    let mut input_offset = 0;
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

    let stop_flag = Arc::new(AtomicBool::new(false));
    let _stop_guard = StopOnDrop(stop_flag.clone());
    reward_worker.watch(cwd.clone(), provider, config, stop_flag.clone());

    let mut snapshot = store.load_snapshot()?;
    let mut known_revision = snapshot.profile.revision;
    let mut last_db_poll = Instant::now();
    let mut last_draw: Option<Instant> = None;
    let mut dirty = true;
    let mut last_mood = detector.mood();
    let mut displayed_wild_secs = snapshot
        .wild_encounter
        .as_ref()
        .and_then(|w| wild_remaining_secs(w, pokedex))
        .map(|s| s.max(0));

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
        if drain.bytes_drained > 0 {
            dirty = true;
        }
        if let Some(code) = drain.exited {
            exit_code = code;
            break;
        }

        // 2. Forward background watcher signals & PTY settle ticks to off-hot-path RewardWorker,
        //    and drain any completed reward outcomes onto the HUD.
        if let Some(sig) = detector.poll_tick() {
            reward_worker.submit_terminal_signal(sig);
        }
        while let Some(outcome) = reward_worker.try_recv_outcome() {
            handle_reward_outcome(
                outcome,
                store,
                pokedex,
                config,
                &mut detector,
                &mut toast,
                &mut snapshot,
                &mut known_revision,
            );
            dirty = true;
        }

        // 3. Advance Evolution & Catch animations
        if advance_evolution_commit(
            &mut evolution_anim,
            store,
            pokedex,
            config,
            &mut detector,
            &mut snapshot,
            &mut known_revision,
            &mut toast,
        ) {
            dirty = true;
        }
        if catch_anim.is_some() {
            dirty = true;
            if catch_anim.as_ref().is_some_and(|c| c.is_finished()) {
                catch_anim = None;
            }
        }

        if toast.as_ref().is_some_and(|(_, exp)| Instant::now() >= *exp) {
            toast = None;
            dirty = true;
        }

        let cur_mood = detector.mood();
        if cur_mood != last_mood {
            last_mood = cur_mood;
            dirty = true;
        }

        // 4. Multi-tab live sync via SQLite WAL revision check (~200ms) + gated wild encounter timeout
        if last_db_poll.elapsed() >= Duration::from_millis(200) {
            last_db_poll = Instant::now();
            if settings.refresh(paths, config, pokedex) {
                layout_mode = config.hud.mode;
                dirty = true;
            }
            if catch_anim.is_none()
                && is_wild_encounter_due_to_expire(&snapshot, pokedex)
                && let Ok(Some((_, fled_name, _))) =
                    GameEngine::expire_wild_encounter_if_needed(store, pokedex)
            {
                let ptypes = snapshot
                    .active_partner
                    .as_ref()
                    .and_then(|p| pokedex.get(p.species_id))
                    .map(|s| s.types.as_slice())
                    .unwrap_or(&[]);
                set_toast(
                    &mut toast,
                    random_speech(SpeechEvent::WildFled { name: &fled_name }, ptypes),
                    5,
                );
                dirty = true;
            }
            if let Ok(rev) = store.revision()
                && rev != known_revision
                && let Ok(fresh) = store.load_snapshot()
            {
                known_revision = fresh.profile.revision;
                snapshot = fresh;
                dirty = true;
            }
            let cur_wild_secs = snapshot
                .wild_encounter
                .as_ref()
                .and_then(|w| wild_remaining_secs(w, pokedex))
                .map(|s| s.max(0));
            if cur_wild_secs != displayed_wild_secs {
                displayed_wild_secs = cur_wild_secs;
                dirty = true;
            }
        }

        if sync_modal_with_snapshot(&mut modal, &snapshot) {
            dirty = true;
        }

        // 5. Render TUI frame ONLY when state is dirty (zero idle redraws), coalescing redundant
        //    redraws to ~60fps during heavy PTY bursts so throughput and input stay snappy.
        let now_draw = Instant::now();
        let should_draw = should_draw_wrapped_frame(
            dirty,
            last_draw,
            now_draw,
            drain.hit_budget,
            pty.rx.has_pending(),
        );
        if should_draw {
            last_draw = Some(now_draw);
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
                    SessionModal::BallPicker(sel, _) => {
                        use crate::game::encounter::{
                            build_catch_context_now, effective_ball_catch_bonus,
                        };
                        use crate::game::shop::all_pokeball_items;
                        use crate::ui::{EXP_CYAN, HP_GREEN};
                        use ratatui::style::Color;
                        use ratatui::widgets::{List, ListItem, ListState};

                        let r = centered_rect(68, 56, full_area);
                        frame.render_widget(Clear, r);
                        let owned_balls: Vec<_> = all_pokeball_items()
                            .filter_map(|item| {
                                let qty = snapshot.item_qty(item.key);
                                (qty > 0).then_some((item, qty))
                            })
                            .collect();
                        if !owned_balls.is_empty() && *sel >= owned_balls.len() {
                            *sel = owned_balls.len() - 1;
                        }
                        let wild_name = snapshot
                            .wild_encounter
                            .as_ref()
                            .and_then(|w| pokedex.get(w.species_id))
                            .map(|s| s.name.as_str())
                            .unwrap_or("Wild Pokemon");
                        let catch_ctx = snapshot.wild_encounter.as_ref().and_then(|w| {
                            let caught = snapshot
                                .pokedex
                                .get(&w.species_id)
                                .is_some_and(|e| e.caught);
                            build_catch_context_now(
                                w,
                                pokedex,
                                snapshot.active_partner.as_ref(),
                                caught,
                            )
                        });

                        let outer = Block::default()
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(GB_GOLD))
                            .title(format!(" Catch Wild {wild_name} "));
                        let inner = outer.inner(r);
                        frame.render_widget(outer, r);

                        let parts = Layout::default()
                            .direction(Direction::Vertical)
                            .constraints([Constraint::Min(4), Constraint::Length(2)])
                            .split(inner);

                        if owned_balls.is_empty() {
                            let empty = Paragraph::new(vec![
                                Line::raw(""),
                                Line::from(Span::styled(
                                    "You have no Poke Balls! Press [Esc] then [m] to visit PokeMart.",
                                    Style::default().fg(SOFT_WHITE),
                                )),
                            ])
                            .alignment(Alignment::Center)
                            .wrap(Wrap { trim: true });
                            frame.render_widget(empty, parts[0]);
                        } else {
                            let items: Vec<ListItem> = owned_balls
                                .iter()
                                .map(|(item, qty)| {
                                    let bonus = catch_ctx
                                        .as_ref()
                                        .map(|c| effective_ball_catch_bonus(item.key, c));
                                    let reason = bonus
                                        .as_ref()
                                        .map(|b| b.reason.as_str())
                                        .unwrap_or(item.description);
                                    let col = if item.key == "master_ball" {
                                        GB_GOLD
                                    } else if bonus.as_ref().is_some_and(|b| b.bonus_active) {
                                        HP_GREEN
                                    } else {
                                        SOFT_WHITE
                                    };
                                    ListItem::new(Line::from(vec![
                                        Span::styled(
                                            format!("{:<14}", item.name),
                                            Style::default()
                                                .fg(col)
                                                .add_modifier(Modifier::BOLD),
                                        ),
                                        Span::styled(
                                            format!(" x{qty:<3} "),
                                            Style::default().fg(EXP_CYAN),
                                        ),
                                        Span::styled(reason.to_string(), Style::default().fg(MUTED)),
                                    ]))
                                })
                                .collect();
                            let mut list_state = ListState::default();
                            list_state.select(Some(*sel));
                            let list = List::new(items)
                                .highlight_style(
                                    Style::default()
                                        .bg(Color::Rgb(46, 54, 74))
                                        .fg(GB_GOLD)
                                        .add_modifier(Modifier::BOLD),
                                )
                                .highlight_symbol("▶ ");
                            frame.render_stateful_widget(list, parts[0], &mut list_state);
                        }

                        let footer = Paragraph::new(Line::from(Span::styled(
                            "[↑↓] Select  •  [Enter] Throw  •  [q] Quick Throw  •  [r] Run  •  [Esc] Cancel",
                            Style::default().fg(MUTED),
                        )))
                        .alignment(Alignment::Center);
                        frame.render_widget(footer, parts[1]);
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
            dirty = false;
        }

        // 6. Poll input immediately (0ms wait when more PTY chunks are queued, ~16ms when idle)
        let poll_timeout = if drain.hit_budget || pty.rx.has_pending() {
            Duration::ZERO
        } else {
            Duration::from_millis(16)
        };
        // Retain at most the current crossterm event. Resume draining output whenever
        // the child stops reading. No additional paste is accepted until this one drains.
        while input_offset < pending_input.len() {
            let end = (input_offset + INPUT_CHUNK).min(pending_input.len());
            match writer.try_send(pending_input[input_offset..end].to_vec()) {
                Ok(()) => input_offset = end,
                Err(mpsc::TrySendError::Full(_)) => break,
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    input_offset = pending_input.len();
                    break;
                }
            }
        }
        if input_offset < pending_input.len() {
            if !poll_timeout.is_zero() {
                thread::sleep(Duration::from_millis(1));
            }
            continue;
        }
        pending_input.clear();
        input_offset = 0;
        if event::poll(poll_timeout)? {
            match event::read()? {
                Event::Resize(cols, rows) => {
                    let area = Rect::new(0, 0, cols, rows);
                    let (new_cli, _, _) = compute_split(area, layout_mode, config, hud_focused);
                    emu.resize(new_cli.height, new_cli.width);
                    let _ = pty.resize(new_cli.height, new_cli.width);
                    dirty = true;
                }
                Event::Paste(text) => {
                    if !matches!(modal, SessionModal::None) {
                        if handle_modal_paste(&mut modal, &text) {
                            dirty = true;
                        }
                    } else if !hud_focused {
                        pending_input = encode_paste(&text, emu.screen().bracketed_paste());
                        detector.on_user_key(false);
                        dirty = true;
                    }
                }
                Event::Key(key) => {
                    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                        continue;
                    }

                    if matches_focus_hotkey(&key, &config.hud.focus_hotkey) {
                        if !matches!(modal, SessionModal::None) {
                            modal = SessionModal::None;
                        }
                        hud_focused = !hud_focused;
                        dirty = true;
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
                            SessionModal::BallPicker(sel, id) => {
                                let owned_keys: Vec<&'static str> =
                                    crate::game::shop::all_pokeball_items()
                                        .filter(|item| snapshot.item_qty(item.key) > 0)
                                        .map(|item| item.key)
                                        .collect();
                                if !owned_keys.is_empty() && *sel >= owned_keys.len() {
                                    *sel = owned_keys.len() - 1;
                                }
                                match key.code {
                                    KeyCode::Esc => modal = SessionModal::None,
                                    KeyCode::Up | KeyCode::Char('k') => {
                                        *sel = sel.saturating_sub(1);
                                    }
                                    KeyCode::Down | KeyCode::Char('j') => {
                                        if *sel + 1 < owned_keys.len() {
                                            *sel += 1;
                                        }
                                    }
                                    KeyCode::Enter => {
                                        if let Some(&ball) = owned_keys.get(*sel) {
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
                                                "Out of Poke Balls! Press [m] for PokeMart."
                                                    .to_string(),
                                                4,
                                            );
                                        }
                                        modal = SessionModal::None;
                                    }
                                    KeyCode::Char('q') => {
                                        if let Some(ball) =
                                            GameEngine::best_available_ball(&snapshot)
                                        {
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
                                                "No standard Poke Balls! Select a ball or press [m] for PokeMart."
                                                    .to_string(),
                                                4,
                                            );
                                        }
                                        modal = SessionModal::None;
                                    }
                                    KeyCode::Char('r') => {
                                        let message = dismiss_message(store, *id);
                                        refresh_snapshot(
                                            store,
                                            &mut snapshot,
                                            &mut known_revision,
                                        );
                                        set_toast(&mut toast, message, 3);
                                        modal = SessionModal::None;
                                    }
                                    _ => {}
                                }
                            }
                            SessionModal::None => {}
                        }
                        dirty = true;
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
                            dirty = true;
                            continue;
                        }

                        let mut handled = true;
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
                                if let Some(wild) = snapshot.wild_encounter.as_ref() {
                                    modal = SessionModal::BallPicker(0, wild.encounter_id);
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
                                    let message = dismiss_message(store, wild.encounter_id);
                                    refresh_snapshot(store, &mut snapshot, &mut known_revision);
                                    set_toast(&mut toast, message, 3);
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
                                        modal = SessionModal::Box(
                                            BoxViewState::for_active_partner(&snapshot),
                                        );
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
                                modal =
                                    SessionModal::Box(BoxViewState::for_active_partner(&snapshot));
                            }
                            KeyCode::Char('d') => {
                                modal = SessionModal::Dex(DexViewState::default());
                            }
                            KeyCode::Char('m') => {
                                modal = SessionModal::Mart(MartViewState::default());
                            }
                            KeyCode::Char('l') => {
                                if let Err(err) =
                                    config.update(paths, |cfg| cfg.hud.mode = cfg.hud.mode.cycle())
                                {
                                    set_toast(&mut toast, format!("Settings not saved: {err}"), 4);
                                    continue;
                                }
                                layout_mode = config.hud.mode;
                                set_toast(
                                    &mut toast,
                                    format!("HUD layout: {}", layout_mode.label()),
                                    3,
                                );
                            }
                            KeyCode::Char('s') => {
                                if let Err(err) = config
                                    .update(paths, |cfg| cfg.audio.enabled = !cfg.audio.enabled)
                                {
                                    set_toast(&mut toast, format!("Settings not saved: {err}"), 4);
                                    continue;
                                }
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
                            _ => handled = false,
                        }
                        if handled {
                            dirty = true;
                        }
                        continue;
                    }

                    if key.modifiers.contains(crossterm::event::KeyModifiers::SHIFT) {
                        if key.code == KeyCode::PageUp {
                            let next = (emu.scrollback() + 8).min(2000);
                            emu.set_scrollback(next);
                            dirty = true;
                            continue;
                        }
                        if key.code == KeyCode::PageDown {
                            let next = emu.scrollback().saturating_sub(8);
                            emu.set_scrollback(next);
                            dirty = true;
                            continue;
                        }
                    }

                    if emu.scrollback() > 0 {
                        emu.set_scrollback(0);
                        dirty = true;
                    }
                    let is_enter = key.code == KeyCode::Enter;
                    let bytes = encode_key_event(key, emu.screen().application_cursor());
                    if !bytes.is_empty() {
                        notify_detector_user_bytes(&mut detector, &bytes, is_enter);
                        pending_input = bytes;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::WildEncounter;
    use crate::game::evolution::PendingEvolution;
    use crate::signals::SignalSource;
    use crate::signals::task_context::PinnedTask;
    use chrono::{Duration as ChronoDuration, Utc};
    use tempfile::TempDir;

    fn test_paths(dir: &TempDir) -> AppPaths {
        let root = dir.path().to_path_buf();
        AppPaths {
            config_dir: root.join("config"),
            config_file: root.join("config").join("config.toml"),
            data_dir: root.join("data"),
            db_file: root.join("data").join("save.db"),
            packs_dir: root.join("data").join("packs"),
            runtime_dir: root.join("data").join("runtime"),
        }
    }

    #[test]
    fn audit_stale_dismissal_preserves_replacement_and_reports_busy() {
        let tmp = TempDir::new().unwrap();
        let paths = test_paths(&tmp);
        let mut store =
            Store::open_with_busy_timeout(&paths.db_file, "Red", Duration::from_millis(5)).unwrap();
        let mut other = Store::open(&paths.db_file, "Red").unwrap();
        other
            .transact(|tx| {
                tx.execute(
                    "INSERT INTO wild_encounter VALUES(1,2,25,5,0,'2026-01-01','test')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        assert!(dismiss_message(&mut store, 1).contains("changed"));
        let snap = store.load_snapshot().unwrap();
        assert!(sync_modal_with_snapshot(
            &mut SessionModal::BallPicker(0, 1),
            &snap
        ));
        assert_eq!(snap.wild_encounter.unwrap().encounter_id, 2);
        other
            .transact(|_| {
                assert!(dismiss_message(&mut store, 2).contains("Could not dismiss"));
                Ok(())
            })
            .unwrap();
        assert_eq!(dismiss_message(&mut store, 2), "Got away safely!");
    }

    #[test]
    fn audit_saturated_paste_still_accepts_cancel() {
        let queue = PassthroughControlQueue::new(PassthroughNotifier::new());
        let producer = queue.clone();
        let push = thread::spawn(move || {
            producer.push(PassthroughControl::Stdin(vec![7; 2 * 1024 * 1024]))
        });
        let start = Instant::now();
        while queue.inner.lock().unwrap().bytes < MAX_INPUT_BYTES {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::yield_now();
        }
        assert_eq!(queue.inner.lock().unwrap().bytes, MAX_INPUT_BYTES);
        assert!(queue.push(PassthroughControl::Cancel));
        assert!(!push.join().unwrap());
        assert!(matches!(
            queue.try_pop(),
            Some((PassthroughControl::Cancel, _))
        ));
    }

    #[test]
    fn audit_locked_writer_keeps_every_accepted_reward() {
        let tmp = TempDir::new().unwrap();
        let paths = test_paths(&tmp);
        let cfg = AppConfig::load_or_create(&paths).unwrap();
        let dex = Pokedex::load(&[1]).unwrap();
        let mut store = Store::open(&paths.db_file, "Red").unwrap();
        GameEngine::choose_starter(&mut store, &dex, 25, None, 32).unwrap();
        let before = store.load_snapshot().unwrap();
        let mut worker = RewardWorker::spawn(paths.clone(), dex, cfg, "claude".to_owned(), false);
        store
            .transact(|_| {
                for i in 0..100 {
                    let kind = match i % 4 {
                        0 => TaskSignalKind::AiTurn,
                        1 => TaskSignalKind::ToolBurst,
                        2 => TaskSignalKind::GitDiff,
                        _ => TaskSignalKind::GitCommit,
                    };
                    assert!(worker.enqueue(SignalEvent {
                        kind,
                        source: SignalSource::Log,
                        provider: "claude".to_owned(),
                        summary: format!("event {i}"),
                        event_key: Some(format!("event-{i}")),
                        task_update: None,
                        session_key: None,
                    }));
                    if i % 10 == 0 {
                        assert!(worker.enqueue_mood(CompanionMood::Idle));
                    }
                }
                Ok(())
            })
            .unwrap();
        worker.shutdown(true);
        let mut count = 0;
        let mut exp = 0;
        let mut coins = 0;
        let mut items = before.inventory;
        while let Some(outcome) = worker.try_recv_outcome() {
            match outcome {
                RewardOutcome::Error(msg) => panic!("{msg}"),
                RewardOutcome::Awarded { res, .. } => {
                    count += 1;
                    exp += res.exp_gained;
                    coins += res.coins_gained;
                    for (key, n) in res.dropped_items {
                        *items.entry(key).or_default() += n;
                    }
                }
                _ => {}
            }
        }
        let after = store.load_snapshot().unwrap();
        assert_eq!(count, 100);
        assert_eq!(after.profile.total_exp_earned, exp);
        assert_eq!(after.profile.pokecoins, before.profile.pokecoins + coins);
        assert_eq!(after.inventory, items);
    }

    #[test]
    fn c11_control_queue_is_closed_tracks_lifecycle() {
        let notifier = PassthroughNotifier::new();
        let queue = PassthroughControlQueue::new(notifier);
        assert!(!queue.is_closed());
        assert!(queue.push(PassthroughControl::Stdin(b"abc".to_vec())));
        queue.close();
        assert!(queue.is_closed());
        assert!(!queue.push(PassthroughControl::Stdin(b"def".to_vec())));
    }

    #[test]
    fn c11_stdin_reader_retries_eintr_on_poll_and_read_and_exits_on_close() {
        struct FlakyReader {
            steps: VecDeque<io::Result<Vec<u8>>>,
        }
        impl Read for FlakyReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                match self.steps.pop_front() {
                    Some(Ok(bytes)) => {
                        let n = bytes.len().min(buf.len());
                        buf[..n].copy_from_slice(&bytes[..n]);
                        Ok(n)
                    }
                    Some(Err(err)) => Err(err),
                    None => Ok(0),
                }
            }
        }

        let notifier = PassthroughNotifier::new();
        let queue = PassthroughControlQueue::new(notifier);

        let reader = FlakyReader {
            steps: VecDeque::from([
                Err(io::Error::new(io::ErrorKind::Interrupted, "SIGWINCH")),
                Ok(b"hello".to_vec()),
                Err(io::Error::new(io::ErrorKind::Interrupted, "SIGWINCH2")),
                Ok(b"world".to_vec()),
            ]),
        };

        let mut wait_steps = VecDeque::from([
            StdinWaitOutcome::Interrupted,
            StdinWaitOutcome::Timeout,
            StdinWaitOutcome::Ready,
            StdinWaitOutcome::Ready,
            StdinWaitOutcome::Interrupted,
            StdinWaitOutcome::Ready,
            StdinWaitOutcome::Ready,
            StdinWaitOutcome::Timeout,
        ]);
        let q_for_wait = queue.clone();
        pump_stdin_into_control(reader, &queue, |_| {
            match wait_steps.pop_front() {
                Some(outcome) => outcome,
                None => {
                    q_for_wait.close();
                    StdinWaitOutcome::Timeout
                }
            }
        });

        let mut received = Vec::new();
        while let Some((ev, _)) = queue.try_pop() {
            if let PassthroughControl::Stdin(bytes) = ev {
                received.extend_from_slice(&bytes);
            }
        }
        assert_eq!(received, b"helloworld");
        assert!(queue.is_closed());
    }

    #[cfg(unix)]
    #[test]
    fn c11_unix_poll_fd_readable_delivers_input_and_exits_promptly_on_close() {
        use std::os::unix::net::UnixStream;

        let (reader_end, mut writer_end) = UnixStream::pair().expect("UnixStream::pair");
        let notifier = PassthroughNotifier::new();
        let queue = PassthroughControlQueue::new(notifier);
        let q_bg = queue.clone();

        let handle = thread::spawn(move || {
            pump_stdin_into_control(reader_end, &q_bg, |r| poll_fd_readable(r.as_raw_fd(), 25));
        });

        writer_end.write_all(b"ping").expect("write to unix pair");
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut got = Vec::new();
        while Instant::now() < deadline && got != b"ping" {
            if let Some((PassthroughControl::Stdin(bytes), _)) = queue.try_pop() {
                got.extend_from_slice(&bytes);
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(got, b"ping");

        // Keep `writer_end` open so a blocking read would hang forever; `poll` + `is_closed()`
        // must allow the reader thread to exit promptly.
        let t_close = Instant::now();
        queue.close();
        handle.join().expect("reader thread joined cleanly");
        assert!(
            t_close.elapsed() < Duration::from_secs(1),
            "stdin reader failed to exit promptly after control.close()"
        );
        drop(writer_end);
    }

    #[test]
    fn c7_c12_wrapped_redraw_gate_skips_idle_and_coalesces_bursts() {
        let t0 = Instant::now();
        // Idle (`dirty == false`) must NEVER draw, whether `last_draw` is None or old.
        assert!(!should_draw_wrapped_frame(false, None, t0, false, false));
        assert!(!should_draw_wrapped_frame(
            false,
            Some(t0),
            t0 + Duration::from_secs(1),
            false,
            false
        ));

        // First dirty frame with `last_draw == None` draws immediately even under burst.
        assert!(should_draw_wrapped_frame(true, None, t0, true, true));

        // Non-burst dirty frame draws immediately without waiting 16ms.
        assert!(should_draw_wrapped_frame(
            true,
            Some(t0),
            t0 + Duration::from_millis(2),
            false,
            false
        ));

        // During a burst (`hit_budget` or `has_pending_pty`), coalesce redraws to >= 16ms.
        assert!(!should_draw_wrapped_frame(
            true,
            Some(t0),
            t0 + Duration::from_millis(5),
            true,
            false
        ));
        assert!(!should_draw_wrapped_frame(
            true,
            Some(t0),
            t0 + Duration::from_millis(5),
            false,
            true
        ));
        assert!(should_draw_wrapped_frame(
            true,
            Some(t0),
            t0 + Duration::from_millis(16),
            true,
            true
        ));
    }

    #[test]
    fn h27_wild_expiry_gate_skips_absent_and_unexpired_encounters() {
        let tmp = TempDir::new().unwrap();
        let paths = test_paths(&tmp);
        paths.ensure_dirs().unwrap();
        let dex = Pokedex::load(&[1]).unwrap();
        let store = Store::open(&paths.db_file, "Red").unwrap();
        let mut snap = store.load_snapshot().unwrap();

        // No wild encounter -> gate returns false (zero SQLite write locks).
        snap.wild_encounter = None;
        assert!(!is_wild_encounter_due_to_expire(&snap, &dex));

        // Fresh wild encounter -> gate returns false.
        snap.wild_encounter = Some(WildEncounter {
            encounter_id: 1,
            species_id: 25,
            level: 5,
            is_shiny: false,
            spawned_at: Utc::now().to_rfc3339(),
            source_reason: "test".to_string(),
        });
        assert!(!is_wild_encounter_due_to_expire(&snap, &dex));

        // Expired wild encounter (>8 min old for non-shiny non-legendary) -> gate returns true.
        snap.wild_encounter.as_mut().unwrap().spawned_at =
            (Utc::now() - ChronoDuration::seconds(9 * 60)).to_rfc3339();
        assert!(is_wild_encounter_due_to_expire(&snap, &dex));
    }

    #[test]
    fn h28_reward_worker_mutes_audio_in_split_tui_mode_only() {
        let mut cfg = AppConfig::default();
        cfg.audio.enabled = true;
        cfg.audio.volume = 0.7;
        cfg.hud.task_aware_speech = true;

        let split_cfg = reward_worker_speech_config(&cfg, false);
        assert!(!split_cfg.audio.enabled);
        assert!(split_cfg.hud.task_aware_speech);

        let floating_cfg = reward_worker_speech_config(&cfg, true);
        assert!(floating_cfg.audio.enabled);
        assert_eq!(floating_cfg.audio.volume, 0.7);
    }

    #[test]
    fn h30_failed_evolution_clears_animation_instead_of_setting_committed() {
        let tmp = TempDir::new().unwrap();
        let paths = test_paths(&tmp);
        paths.ensure_dirs().unwrap();
        let dex = Pokedex::load(&[1]).unwrap();
        let cfg = AppConfig::default();
        let mut store = Store::open(&paths.db_file, "Red").unwrap();
        GameEngine::choose_starter(&mut store, &dex, 1, None, 32).unwrap();

        let mut snap = store.load_snapshot().unwrap();
        let mut known_rev = snap.profile.revision;
        let partner = snap.active_partner.as_ref().unwrap();
        // Level 5 Bulbasaur cannot legally evolve into Ivysaur (requires Lv.16), so complete_evolution returns Err.
        let invalid_pending = PendingEvolution {
            pokemon_id: partner.id,
            from_species_id: 1,
            to_species_id: 2,
            consumed_item: None,
        };
        let mut anim = EvolutionAnimation::new(
            invalid_pending,
            "Bulbasaur".to_string(),
            "Ivysaur".to_string(),
        );
        if let Some(past) = Instant::now().checked_sub(Duration::from_secs(3)) {
            anim.started_at = past;
        } else {
            thread::sleep(Duration::from_millis(2350));
        }

        let mut evo_slot = Some(anim);
        let mut detector = PtyTurnDetector::new("claude", 15);
        let mut toast = None;

        let changed = advance_evolution_commit(
            &mut evo_slot,
            &mut store,
            &dex,
            &cfg,
            &mut detector,
            &mut snap,
            &mut known_rev,
            &mut toast,
        );
        assert!(changed);
        assert!(
            evo_slot.is_none(),
            "failed evolution must clear animation immediately instead of playing success reveal"
        );
        assert!(toast.is_some(), "error toast should be surfaced");
    }

    #[test]
    fn h33_reward_worker_enqueue_mood_preserves_active_task_and_avoids_toast_clobber() {
        let tmp = TempDir::new().unwrap();
        let paths = test_paths(&tmp);
        paths.ensure_dirs().unwrap();
        let dex = Pokedex::load(&[1]).unwrap();
        let mut cfg = AppConfig::default();
        cfg.audio.enabled = false;
        cfg.hud.pet_speech = true;
        cfg.hud.task_aware_speech = true;

        let mut store = Store::open(&paths.db_file, "Red").unwrap();
        GameEngine::choose_starter(&mut store, &dex, 25, None, 32).unwrap();

        let pinned = PinnedTask::from_input("PROJ-42 fix login flow", None, pet::now_ms()).unwrap();
        pet::save_pinned_task(&paths, &pinned).unwrap();

        let mut worker = RewardWorker::spawn_with_cwd(
            paths.clone(),
            dex.clone(),
            cfg.clone(),
            "claude".to_string(),
            true,
            None,
        );

        // 1. Task update writes mood=Thinking + speech toast + active task label/ticket.
        assert!(worker.enqueue_task(TaskUpdate {
            provider: "claude".to_string(),
            session_key: None,
            phase: TaskPhase::Starting,
            ticket: Some("PROJ-42".to_string()),
            topic: Some("fix login flow".to_string()),
            action: None,
            snag: None,
            commit_subject: None,
            cwd_hint: None,
        }));

        // Wait for the TaskToast outcome so we know cli_mood.json was written by Task.
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_task_toast = false;
        while Instant::now() < deadline {
            if let Some(RewardOutcome::TaskToast { .. }) = worker.try_recv_outcome() {
                saw_task_toast = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_task_toast, "expected TaskToast outcome");

        let after_task = pet::read_cli_mood(&paths).expect("cli_mood written after task");
        assert!(after_task.toast_text.is_some());
        assert_eq!(after_task.active_ticket.as_deref(), Some("PROJ-42"));
        let expected_label = after_task.active_task_label.clone();
        assert!(expected_label.is_some());

        // 2. Redundant same-mood enqueue must NOT clobber the toast just written.
        assert!(worker.enqueue_mood(CompanionMood::Thinking));
        worker.shutdown(true);

        let after_redundant =
            pet::read_cli_mood(&paths).expect("cli_mood still present after same-mood enqueue");
        assert_eq!(after_redundant.toast_text, after_task.toast_text);
        assert_eq!(after_redundant.toast_id, after_task.toast_id);
        assert_eq!(after_redundant.active_ticket.as_deref(), Some("PROJ-42"));
        assert_eq!(after_redundant.active_task_label, expected_label);

        // 3. Genuine mood transition updates mood AND preserves active_task_label & active_ticket.
        let mut worker2 =
            RewardWorker::spawn_with_cwd(paths.clone(), dex, cfg, "claude".to_string(), true, None);
        assert!(worker2.enqueue_mood(CompanionMood::Idle));
        worker2.shutdown(true);

        let after_mood = pet::read_cli_mood(&paths).expect("cli_mood written after mood change");
        assert_eq!(after_mood.mood, "idle");
        assert_eq!(after_mood.active_ticket.as_deref(), Some("PROJ-42"));
        assert_eq!(after_mood.active_task_label, expected_label);
    }

    #[test]
    fn m11_awarded_outcome_refreshes_snapshot_immediately_and_ball_picker_closes_without_wild() {
        let tmp = TempDir::new().unwrap();
        let paths = test_paths(&tmp);
        paths.ensure_dirs().unwrap();
        let dex = Pokedex::load(&[1]).unwrap();
        let mut cfg = AppConfig::default();
        cfg.audio.enabled = false;

        let mut store = Store::open(&paths.db_file, "Red").unwrap();
        GameEngine::choose_starter(&mut store, &dex, 4, None, 32).unwrap();
        let mut stale_snap = store.load_snapshot().unwrap();
        let mut known_rev = stale_snap.profile.revision;

        // Mutate DB via a signal award (simulating RewardWorker persisting to SQLite).
        let sig = SignalEvent {
            provider: "claude".to_string(),
            source: SignalSource::Log,
            kind: TaskSignalKind::AiTurn,
            summary: "Completed turn".to_string(),
            event_key: Some("m11-test-event".to_string()),
            session_key: None,
            task_update: None,
        };
        let award = GameEngine::award_signal_event(&mut store, &dex, &cfg, &sig).unwrap();
        assert!(award.exp_gained > 0);
        let exp_before = stale_snap.active_partner.as_ref().unwrap().exp;

        let mut detector = PtyTurnDetector::new("claude", 15);
        let mut toast = None;
        handle_reward_outcome(
            RewardOutcome::Awarded {
                res: Box::new(award),
                summary: sig.summary,
                toast: None,
                celebrating: false,
            },
            &store,
            &dex,
            &cfg,
            &mut detector,
            &mut toast,
            &mut stale_snap,
            &mut known_rev,
        );
        assert!(
            stale_snap.active_partner.as_ref().unwrap().exp > exp_before,
            "snapshot must refresh immediately on RewardOutcome::Awarded"
        );
        assert_eq!(known_rev, stale_snap.profile.revision);

        // BallPicker closes automatically when wild_encounter is None.
        stale_snap.wild_encounter = None;
        let mut modal = SessionModal::BallPicker(0, 1);
        assert!(sync_modal_with_snapshot(&mut modal, &stale_snap));
        assert!(matches!(modal, SessionModal::None));

        // Non-BallPicker modals stay open when wild_encounter is None.
        let mut box_modal = SessionModal::Box(BoxViewState::default());
        assert!(!sync_modal_with_snapshot(&mut box_modal, &stale_snap));
        assert!(matches!(box_modal, SessionModal::Box(_)));
    }

    #[test]
    fn c10_stop_on_drop_sets_watcher_flag_on_early_exit_and_unwind() {
        let stop = Arc::new(AtomicBool::new(false));
        {
            let _guard = StopOnDrop(stop.clone());
            assert!(!stop.load(Ordering::Acquire));
        }
        assert!(stop.load(Ordering::Acquire));

        // Also verify StopOnDrop triggers during stack unwind.
        let stop_panic = Arc::new(AtomicBool::new(false));
        let stop_clone = stop_panic.clone();
        let res = std::panic::catch_unwind(move || {
            let _guard = StopOnDrop(stop_clone);
            panic!("simulated early failure");
        });
        assert!(res.is_err());
        assert!(stop_panic.load(Ordering::Acquire));
    }

    #[test]
    fn m6_handle_modal_paste_routes_to_box_rename_and_dex_search() {
        let mut box_modal = SessionModal::Box(BoxViewState {
            renaming: true,
            ..Default::default()
        });
        assert!(handle_modal_paste(&mut box_modal, "Sparky\r\n"));
        if let SessionModal::Box(st) = box_modal {
            assert_eq!(st.rename_buf, "Sparky");
        } else {
            panic!("expected Box modal");
        }

        let mut dex_modal = SessionModal::Dex(DexViewState {
            searching: true,
            ..Default::default()
        });
        assert!(handle_modal_paste(&mut dex_modal, "pika\tchu"));
        if let SessionModal::Dex(st) = dex_modal {
            assert_eq!(st.query, "pikachu");
        } else {
            panic!("expected Dex modal");
        }

        let mut idle_dex = SessionModal::Dex(DexViewState::default());
        assert!(!handle_modal_paste(&mut idle_dex, "ignored"));
    }

    #[test]
    fn m28_ctrl_c_user_bytes_cancel_pty_detector_turn() {
        let mut det = PtyTurnDetector::new("claude", 15);
        notify_detector_user_bytes(&mut det, b"\r", true);
        let output = vec![b'a'; 300];
        let _ = det.on_pty_output(&output);
        assert_eq!(det.mood(), CompanionMood::Thinking);

        // Ctrl+C (0x03) cancels the pending response and returns mood to Idle.
        notify_detector_user_bytes(&mut det, &[0x03], false);
        assert_eq!(det.mood(), CompanionMood::Idle);
    }

    #[test]
    fn p9_passthrough_budget_defaults_and_caps_input_latency_samples() {
        // Default keeps latency recording enabled so telemetry/integration tests pass unmodified.
        assert!(PassthroughBudget::default().record_input_latencies);

        // When disabled (production run_floating_pet_session), zero samples or capacity are allocated.
        let mut prod_stats = PassthroughStats::default();
        let t0 = Instant::now();
        for _ in 0..256 {
            prod_stats.control_events_handled += 1;
            record_input_latency_sample(&mut prod_stats, false, t0);
        }
        assert!(prod_stats.input_latencies_us.is_empty());
        assert_eq!(prod_stats.input_latencies_us.capacity(), 0);

        // When enabled, recorded samples are strictly bounded at MAX_INPUT_LATENCY_SAMPLES (1024).
        let mut test_stats = PassthroughStats::default();
        for _ in 0..(MAX_INPUT_LATENCY_SAMPLES + 500) {
            test_stats.control_events_handled += 1;
            record_input_latency_sample(&mut test_stats, true, t0);
        }
        assert_eq!(
            test_stats.input_latencies_us.len(),
            MAX_INPUT_LATENCY_SAMPLES
        );
        assert_eq!(MAX_INPUT_LATENCY_SAMPLES, 1024);
    }

    #[cfg(unix)]
    #[test]
    fn c11_unix_unbuffered_raw_fd_delivers_large_paste_over_1024_bytes_without_trapping() {
        use std::os::unix::net::UnixStream;

        let (reader_end, mut writer_end) = UnixStream::pair().expect("UnixStream::pair");
        let notifier = PassthroughNotifier::new();
        let queue = PassthroughControlQueue::new(notifier);
        let q_bg = queue.clone();

        let handle = thread::spawn(move || {
            let _keep_open = reader_end;
            pump_raw_fd_into_control(_keep_open.as_raw_fd(), 25, &q_bg);
        });

        // Build an exact 2500-byte bracketed paste payload (> 1024-byte read chunk size)
        // ending in the closing bracketed-paste sequence `\x1b[201~`.
        let open_seq = b"\x1b[200~";
        let close_seq = b"\x1b[201~";
        let mut payload = Vec::with_capacity(2500);
        payload.extend_from_slice(open_seq);
        let body_len = 2500 - open_seq.len() - close_seq.len();
        for i in 0..body_len {
            payload.push(b'a' + (i % 26) as u8);
        }
        payload.extend_from_slice(close_seq);
        assert_eq!(payload.len(), 2500);

        // Single write while keeping `writer_end` open: all 2500 bytes (including `\x1b[201~`)
        // must arrive immediately with zero bytes trapped in a userspace buffer.
        writer_end.write_all(&payload).expect("write 2500-byte paste");

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut received = Vec::with_capacity(2500);
        while Instant::now() < deadline && received.len() < payload.len() {
            if let Some((PassthroughControl::Stdin(bytes), _)) = queue.try_pop() {
                received.extend_from_slice(&bytes);
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(
            received.len(),
            2500,
            "expected all 2500 pasted bytes without waiting for another keystroke"
        );
        assert_eq!(received, payload);
        assert!(received.ends_with(close_seq));

        // Closing the control queue still terminates the reader thread promptly.
        let t_close = Instant::now();
        queue.close();
        handle.join().expect("reader thread joined cleanly");
        assert!(
            t_close.elapsed() < Duration::from_secs(1),
            "unbuffered raw fd reader failed to exit promptly after control.close()"
        );
        drop(writer_end);
    }
}
