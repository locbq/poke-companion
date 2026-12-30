pub mod speech;

use crate::audio::{SfxKind, play_sfx};
use crate::config::{AppConfig, AppPaths};
use crate::data::Pokedex;
use crate::data::species::{PokemonType, pretty_item_key};
use crate::game::{AwardResult, TaskSignalKind};
use crate::pet::speech::{
    SpeechEvent, SpeechTone, TaskSpeechEvent, random_speech, random_task_speech,
};
use crate::signals::CompanionMood;
use crate::signals::task_context::{PinnedTask, TaskContext};
use anyhow::{Context, Result, anyhow, bail};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Transient live mood & toast signal written by wrapped CLI sessions (`poke claude`, `poke hook-emit`, etc.)
/// so the running native Rust GUI mirrors `Coding...`, `Happy!`, and live toast popups in real time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliMoodSignal {
    pub provider: String,
    pub mood: String,
    pub toast_id: i64,
    pub toast_text: Option<String>,
    pub updated_at_ms: i64,
    #[serde(default)]
    pub speech_tone: Option<String>,
    #[serde(default)]
    pub active_task_label: Option<String>,
    #[serde(default)]
    pub active_ticket: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PetPos {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuiInstanceState {
    pub instance_id: String,
    pub pid: u32,
    pub control_endpoint: String,
    pub auth_token: String,
    pub ready: bool,
    pub started_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuiControlCommand {
    ShowPet,
    Focus,
    Shutdown,
}

#[derive(Debug, Serialize, Deserialize)]
struct ControlRequest {
    instance_id: String,
    auth_token: String,
    cmd: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct ControlResponse {
    ok: bool,
    ready: bool,
    error: Option<String>,
}

pub enum GuiAcquireOutcome {
    Acquired(Box<GuiInstanceGuard>),
    AlreadyRunning,
}

enum ControlServerListener {
    #[cfg(unix)]
    Unix(UnixListener),
    Tcp(TcpListener),
}

type WakeupCallback = Arc<dyn Fn() + Send + Sync>;

/// Holds the single-instance OS lock and authenticated user-scoped control channel for the
/// lifetime of the native GUI process. Dropping this guard shuts down the control listener,
/// deletes only state belonging to this `instance_id`, and releases the OS lock.
pub struct GuiInstanceGuard {
    paths: AppPaths,
    state: Mutex<GuiInstanceState>,
    endpoint: String,
    socket_path: Option<PathBuf>,
    ready: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    wakeup: Arc<Mutex<Option<WakeupCallback>>>,
    cmd_rx: Mutex<Receiver<GuiControlCommand>>,
    listener_thread: Option<JoinHandle<()>>,
    _lock_file: File,
}

impl GuiInstanceGuard {
    /// Attempts to acquire exclusive GUI ownership for `paths.runtime_dir`.
    /// Returns `GuiAcquireOutcome::AlreadyRunning` immediately if another live instance holds `gui.lock`.
    pub fn try_acquire(paths: &AppPaths) -> Result<GuiAcquireOutcome> {
        paths.ensure_dirs()?;
        set_owner_only_dir(&paths.runtime_dir);

        let lock_file = open_lock_file(&gui_lock_path(paths))?;
        match lock_file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(GuiAcquireOutcome::AlreadyRunning),
            Err(TryLockError::Error(err)) => {
                return Err(err).context("Failed to acquire GUI single-instance lock");
            }
        }

        // We hold the exclusive lock: clean up any leftover sockets/legacy files from crashed owners.
        cleanup_stale_gui_sockets(paths);
        let _ = fs::remove_file(gui_pid_path(paths));

        let instance_id = random_hex_token(16);
        let auth_token = random_hex_token(16);
        let (listener, endpoint, socket_path) = bind_control_listener(paths, &instance_id)?;

        let initial_state = GuiInstanceState {
            instance_id: instance_id.clone(),
            pid: std::process::id(),
            control_endpoint: endpoint.clone(),
            auth_token: auth_token.clone(),
            ready: false,
            started_at_ms: now_ms(),
        };
        write_json_atomic_private(&gui_instance_path(paths), &initial_state)?;

        let ready = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let wakeup: Arc<Mutex<Option<WakeupCallback>>> = Arc::new(Mutex::new(None));
        let (cmd_tx, cmd_rx) = mpsc::channel::<GuiControlCommand>();

        let thread_ready = Arc::clone(&ready);
        let thread_stop = Arc::clone(&stop);
        let thread_wakeup = Arc::clone(&wakeup);
        let expected_id = instance_id.clone();
        let expected_token = auth_token.clone();

        let listener_thread = thread::Builder::new()
            .name("poke-gui-control".to_string())
            .spawn(move || {
                run_control_server(
                    listener,
                    expected_id,
                    expected_token,
                    thread_ready,
                    thread_stop,
                    thread_wakeup,
                    cmd_tx,
                );
            })
            .context("Failed to spawn GUI control channel listener")?;

        Ok(GuiAcquireOutcome::Acquired(Box::new(Self {
            paths: paths.clone(),
            state: Mutex::new(initial_state),
            endpoint,
            socket_path,
            ready,
            stop,
            wakeup,
            cmd_rx: Mutex::new(cmd_rx),
            listener_thread: Some(listener_thread),
            _lock_file: lock_file,
        })))
    }

    pub fn instance_id(&self) -> String {
        self.state
            .lock()
            .map(|s| s.instance_id.clone())
            .unwrap_or_default()
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    /// Marks this GUI instance as initialized and ready to serve requests.
    /// Must only be called after GUI initialization succeeds.
    pub fn mark_ready(&self) -> Result<()> {
        self.ready.store(true, Ordering::Release);
        if let Ok(mut st) = self.state.lock() {
            st.ready = true;
            write_json_atomic_private(&gui_instance_path(&self.paths), &*st)?;
        }
        Ok(())
    }

    /// Registers a wakeup callback (e.g. `egui::Context::request_repaint`) invoked whenever a
    /// control command (`Focus` or `Shutdown`) arrives on the control channel.
    pub fn set_wakeup(&self, cb: WakeupCallback) {
        if let Ok(mut slot) = self.wakeup.lock() {
            *slot = Some(cb);
        }
    }

    /// Drains all pending control commands sent to this GUI owner.
    pub fn drain_commands(&self) -> Vec<GuiControlCommand> {
        let mut out = Vec::new();
        if let Ok(rx) = self.cmd_rx.lock() {
            while let Ok(cmd) = rx.try_recv() {
                out.push(cmd);
            }
        }
        out
    }
}

impl Drop for GuiInstanceGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake blocking accept() so the control listener exits promptly.
        wake_control_endpoint(&self.endpoint);
        if let Some(handle) = self.listener_thread.take() {
            let _ = handle.join();
        }
        if let Some(ref sock) = self.socket_path {
            let _ = fs::remove_file(sock);
        }
        let my_id = self.instance_id();
        remove_instance_state_if_owned(&self.paths, &my_id);
        // Explicitly release the OS lock before closing the fd so concurrent fork-to-exec
        // windows on Unix cannot transiently keep `gui.lock` held after cleanup finishes.
        let _ = self._lock_file.unlock();
    }
}

pub fn gui_lock_path(paths: &AppPaths) -> PathBuf {
    paths.runtime_dir.join("gui.lock")
}

pub fn gui_launch_lock_path(paths: &AppPaths) -> PathBuf {
    paths.runtime_dir.join("gui-launch.lock")
}

pub fn gui_instance_path(paths: &AppPaths) -> PathBuf {
    paths.runtime_dir.join("gui.instance.json")
}

/// Legacy PID file path from earlier versions; never used to signal processes.
pub fn gui_pid_path(paths: &AppPaths) -> PathBuf {
    paths.runtime_dir.join("poke-gui.pid")
}

pub fn cli_mood_path(paths: &AppPaths) -> PathBuf {
    paths.runtime_dir.join("cli_mood.json")
}

pub fn pet_pos_path(paths: &AppPaths) -> PathBuf {
    paths.runtime_dir.join("pet_pos.json")
}

pub fn pinned_task_path(paths: &AppPaths) -> PathBuf {
    paths.runtime_dir.join("pinned_task.json")
}

pub fn auto_launch_sessions_path(paths: &AppPaths) -> PathBuf {
    paths.runtime_dir.join("auto_launch_sessions.json")
}

fn sessions_dir(paths: &AppPaths) -> PathBuf {
    paths.runtime_dir.join("sessions")
}

pub fn is_floating_supported() -> bool {
    #[cfg(feature = "desktop")]
    {
        cfg!(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux"
        ))
    }
    #[cfg(not(feature = "desktop"))]
    {
        find_distinct_gui_sibling().is_some()
    }
}

/// Locates an installed sibling `poke-gui` executable next to the current binary, ensuring it
/// does not resolve back to the current executable (preventing alias recursion in CLI-only builds).
pub fn find_distinct_gui_sibling() -> Option<PathBuf> {
    let cur_exe = std::env::current_exe().ok()?;
    let sibling_name = if cfg!(target_os = "windows") {
        "poke-gui.exe"
    } else {
        "poke-gui"
    };
    let sibling = cur_exe.parent()?.join(sibling_name);
    if !sibling.is_file() {
        return None;
    }
    let cur_canon = fs::canonicalize(&cur_exe).unwrap_or(cur_exe);
    let sib_canon = fs::canonicalize(&sibling).unwrap_or_else(|_| sibling.clone());
    if cur_canon == sib_canon {
        return None;
    }
    Some(sibling)
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Checks whether a live native GUI currently holds the single-instance OS lock.
/// Uses a non-blocking lock probe with zero child process spawns (`kill`/`tasklist`).
pub fn is_pet_running(paths: &AppPaths) -> bool {
    let lock_path = gui_lock_path(paths);
    if !lock_path.exists() {
        return false;
    }
    let Ok(file) = OpenOptions::new().read(true).write(true).open(&lock_path) else {
        return false;
    };
    matches!(file.try_lock(), Err(TryLockError::WouldBlock))
}

/// Reads the current GUI instance metadata if present and valid.
pub fn read_gui_instance_state(paths: &AppPaths) -> Option<GuiInstanceState> {
    let raw = fs::read_to_string(gui_instance_path(paths)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Sends an authenticated `show_pet` command to the currently running GUI owner,
/// revealing the floating pet without opening the Trainer Hub or stealing focus.
/// Returns `Ok(true)` if the running owner acknowledged the signal, or `Ok(false)` if no owner is running.
pub fn signal_existing_gui_show_pet(paths: &AppPaths) -> Result<bool> {
    if !is_pet_running(paths) {
        return Ok(false);
    }
    let state = wait_for_instance_state(paths, Duration::from_millis(500))
        .ok_or_else(|| anyhow!("GUI lock is held, but instance control metadata is unavailable"))?;
    let resp = send_control_request(&state, "show_pet")?;
    if !resp.ok {
        bail!(
            "Existing GUI rejected show_pet command: {}",
            resp.error.unwrap_or_else(|| "unknown error".to_string())
        );
    }
    Ok(true)
}

/// Sends an authenticated `focus` command to the currently running GUI owner.
/// Returns `Ok(true)` if the running owner acknowledged the signal, or `Ok(false)` if no owner is running.
pub fn signal_existing_gui_focus(paths: &AppPaths) -> Result<bool> {
    if !is_pet_running(paths) {
        return Ok(false);
    }
    let state = wait_for_instance_state(paths, Duration::from_millis(500))
        .ok_or_else(|| anyhow!("GUI lock is held, but instance control metadata is unavailable"))?;
    let resp = send_control_request(&state, "focus")?;
    if !resp.ok {
        bail!(
            "Existing GUI rejected focus command: {}",
            resp.error.unwrap_or_else(|| "unknown error".to_string())
        );
    }
    Ok(true)
}

/// Queries the running GUI owner over its authenticated control channel to check whether initialization completed.
pub fn is_gui_ready(paths: &AppPaths) -> bool {
    if !is_pet_running(paths) {
        return false;
    }
    let Some(state) = read_gui_instance_state(paths) else {
        return false;
    };
    send_control_request(&state, "ping")
        .map(|r| r.ok && r.ready)
        .unwrap_or(false)
}

/// Launches the native Rust GUI (`poke-gui` or `poke gui-internal`) in the background if not already running,
/// serializing simultaneous starts and returning `Ok(())` only after the owner signals readiness.
/// When the GUI is already running, reveals the floating pet without opening the Trainer Hub.
pub fn ensure_gui_running(paths: &AppPaths) -> Result<()> {
    ensure_gui_running_with_spawner(paths, spawn_default_gui_child, Duration::from_secs(10))
}

/// Ensures the native GUI is running AND opens/focuses the Trainer Hub window.
pub fn ensure_gui_running_and_focus_hub(paths: &AppPaths) -> Result<()> {
    ensure_gui_running(paths)?;
    let _ = signal_existing_gui_focus(paths)?;
    Ok(())
}

/// Fast, non-blocking, detached background launcher intended for AI lifecycle hooks (`SessionStart`, etc.).
/// - If a live GUI is already running, returns `Ok(false)` immediately without stealing focus or opening the Hub.
/// - If another hook is currently launching the GUI, returns `Ok(false)` immediately without blocking.
/// - Otherwise spawns the GUI detached into its own process group and returns `Ok(true)` immediately.
pub fn launch_gui_detached_if_not_running(paths: &AppPaths) -> Result<bool> {
    launch_gui_detached_with_spawner(paths, spawn_default_gui_child)
}

/// Internal testable entry point for detached hook auto-launch with an injectable spawner.
pub fn launch_gui_detached_with_spawner<F>(paths: &AppPaths, spawn_child: F) -> Result<bool>
where
    F: FnOnce(&AppPaths) -> Result<Option<Child>>,
{
    if is_pet_running(paths) {
        return Ok(false);
    }

    paths.ensure_dirs()?;
    set_owner_only_dir(&paths.runtime_dir);

    let launch_lock = open_lock_file(&gui_launch_lock_path(paths))?;
    match launch_lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(false),
        Err(TryLockError::Error(err)) => {
            return Err(err).context("Failed to acquire non-blocking GUI launch lock");
        }
    }

    if is_pet_running(paths) {
        return Ok(false);
    }

    cleanup_stale_gui_state_if_unlocked(paths);
    match spawn_child(paths)? {
        Some(child) => {
            #[cfg(unix)]
            spawn_child_reaper(child);
            #[cfg(not(unix))]
            drop(child);
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Records a privacy-safe hashed session key so repeat events in the same AI thread (e.g., Codex `notify`)
/// do not keep reopening the floating pet if the user manually closed it mid-conversation.
/// Returns `true` if this session key was NOT seen before (so auto-launch should proceed).
pub fn record_auto_launch_session_if_new(paths: &AppPaths, session_key: &str) -> bool {
    const MAX_TRACKED_SESSIONS: usize = 64;
    if session_key.is_empty() {
        return true;
    }
    let path = auto_launch_sessions_path(paths);
    let mut seen: Vec<String> = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if seen.iter().any(|k| k == session_key) {
        return false;
    }
    seen.push(session_key.to_string());
    if seen.len() > MAX_TRACKED_SESSIONS {
        let excess = seen.len() - MAX_TRACKED_SESSIONS;
        seen.drain(0..excess);
    }
    let _ = paths.ensure_dirs();
    set_owner_only_dir(&paths.runtime_dir);
    let _ = write_json_atomic_private(&path, &seen);
    true
}

/// Internal testable entry point for `ensure_gui_running` with an injectable child spawner.
pub fn ensure_gui_running_with_spawner<F>(
    paths: &AppPaths,
    spawn_child: F,
    ready_timeout: Duration,
) -> Result<()>
where
    F: FnOnce(&AppPaths) -> Result<Option<Child>>,
{
    paths.ensure_dirs()?;
    set_owner_only_dir(&paths.runtime_dir);

    // Serialize concurrent launch requests cleanly so simultaneous callers do not spawn duplicate GUIs.
    let launch_lock = open_lock_file(&gui_launch_lock_path(paths))?;
    launch_lock
        .lock()
        .context("Failed to acquire GUI launch coordination lock")?;

    // If an owner already holds `gui.lock`, wait briefly if it is finishing startup, then reveal the pet.
    if is_pet_running(paths) {
        let deadline = Instant::now() + ready_timeout.min(Duration::from_secs(3));
        while Instant::now() < deadline {
            if let Some(state) = read_gui_instance_state(paths)
                && let Ok(resp) = send_control_request(&state, "ping")
                && resp.ok
                && resp.ready
            {
                let _ = send_control_request(&state, "show_pet");
                return Ok(());
            }
            if !is_pet_running(paths) {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        if is_pet_running(paths) {
            if let Some(state) = read_gui_instance_state(paths) {
                let _ = send_control_request(&state, "show_pet");
            }
            return Ok(());
        }
    }

    // No live owner holds `gui.lock`: clean up any stale state from prior crashes before spawning.
    cleanup_stale_gui_state_if_unlocked(paths);

    let Some(mut child) = spawn_child(paths)? else {
        // Unsupported platform no-op.
        return Ok(());
    };

    let deadline = Instant::now() + ready_timeout;
    loop {
        if let Some(status) = child
            .try_wait()
            .context("Failed to check launched GUI process status")?
        {
            // A second GUI launched concurrently may have exited 0 after signaling an existing live owner.
            if status.success() && is_gui_ready(paths) {
                return Ok(());
            }
            bail!(
                "Native Poke Companion GUI exited before becoming ready (status: {status})"
            );
        }

        if is_pet_running(paths)
            && let Some(state) = read_gui_instance_state(paths)
            && let Ok(resp) = send_control_request(&state, "ping")
            && resp.ok
            && resp.ready
        {
            #[cfg(unix)]
            spawn_child_reaper(child);
            return Ok(());
        }

        if Instant::now() >= deadline {
            #[cfg(unix)]
            spawn_child_reaper(child);
            bail!(
                "Timed out after {}ms waiting for native Poke Companion GUI to finish initializing",
                ready_timeout.as_millis()
            );
        }
        thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(unix)]
fn spawn_child_reaper(mut child: Child) {
    let _ = thread::Builder::new()
        .name("poke-gui-reaper".to_string())
        .spawn(move || {
            let _ = child.wait();
        });
}

#[cfg(any(target_os = "windows", test))]
const WIN_CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(any(target_os = "windows", test))]
const WIN_CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
#[cfg(any(target_os = "windows", test))]
const WIN_GUI_CREATION_FLAGS: u32 = WIN_CREATE_NO_WINDOW | WIN_CREATE_NEW_PROCESS_GROUP;

#[derive(Debug, Clone, PartialEq, Eq)]
struct GuiLaunchSpec {
    program: PathBuf,
    args: Vec<&'static str>,
}

fn resolve_gui_launch_spec(
    is_windows: bool,
    has_desktop_feature: bool,
    floating_supported: bool,
    cur_exe: Option<&Path>,
    distinct_sibling: Option<PathBuf>,
) -> Result<Option<GuiLaunchSpec>> {
    // On Windows desktop builds, launch `poke.exe gui-internal` directly with
    // `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP` instead of double-wrapping
    // through the tiny `poke-gui.exe` launcher stub.
    if is_windows && has_desktop_feature {
        if !floating_supported {
            return Ok(None);
        }
        let program = cur_exe
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("poke.exe"));
        return Ok(Some(GuiLaunchSpec {
            program,
            args: vec!["gui-internal"],
        }));
    }

    if let Some(gui_bin) = distinct_sibling {
        return Ok(Some(GuiLaunchSpec {
            program: gui_bin,
            args: Vec::new(),
        }));
    }

    if has_desktop_feature {
        if !floating_supported {
            return Ok(None);
        }
        let fallback = if is_windows { "poke.exe" } else { "poke" };
        let program = cur_exe
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(fallback));
        return Ok(Some(GuiLaunchSpec {
            program,
            args: vec!["gui-internal"],
        }));
    }

    anyhow::bail!(
        "Desktop GUI is unavailable: this `poke` binary was built without the `desktop` feature and no separate `poke-gui` sibling executable was found."
    );
}

fn spawn_default_gui_child(_paths: &AppPaths) -> Result<Option<Child>> {
    let cur_exe = std::env::current_exe().ok();
    let distinct_sibling = if cfg!(all(target_os = "windows", feature = "desktop")) {
        None
    } else {
        find_distinct_gui_sibling()
    };
    let Some(spec) = resolve_gui_launch_spec(
        cfg!(target_os = "windows"),
        cfg!(feature = "desktop"),
        is_floating_supported(),
        cur_exe.as_deref(),
        distinct_sibling,
    )?
    else {
        return Ok(None);
    };

    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args);

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Put the spawned GUI in its own process group so short-lived callers (shell hooks, closing terminals)
        // never terminate the floating desktop pet with SIGHUP/SIGINT.
        cmd.process_group(0);
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(WIN_GUI_CREATION_FLAGS);
    }

    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| "Failed to launch native Poke Companion GUI")?;
    Ok(Some(child))
}

/// Gracefully stops the running native GUI over its authenticated user-scoped control channel.
/// Never sends signals or force-terminates processes based solely on a numeric PID.
/// Recovers stale state safely when no owner holds the single-instance lock.
pub fn stop_gui_process(paths: &AppPaths) -> Result<()> {
    stop_gui_process_with_timeout(paths, Duration::from_secs(5))
}

pub fn stop_gui_process_with_timeout(paths: &AppPaths, timeout: Duration) -> Result<()> {
    if !paths.runtime_dir.exists() {
        return Ok(());
    }
    let lock_path = gui_lock_path(paths);
    if !lock_path.exists() {
        // No lock file exists: safely remove any stale metadata / legacy PID file without signalling any PID.
        let _ = fs::remove_file(gui_instance_path(paths));
        let _ = fs::remove_file(gui_pid_path(paths));
        cleanup_stale_gui_sockets(paths);
        return Ok(());
    }

    let lock_file = open_lock_file(&lock_path)?;
    match lock_file.try_lock() {
        Ok(()) => {
            // No live GUI owns the lock: clean up stale state while holding the lock so we never
            // race with a freshly starting owner, and NEVER touch any PID from stale files.
            let _ = fs::remove_file(gui_instance_path(paths));
            let _ = fs::remove_file(gui_pid_path(paths));
            cleanup_stale_gui_sockets(paths);
            return Ok(());
        }
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(err)) => {
            return Err(err).context("Failed to inspect GUI single-instance lock");
        }
    }
    drop(lock_file);

    // A live owner holds `gui.lock`: request graceful shutdown over the authenticated control channel.
    let state = wait_for_instance_state(paths, Duration::from_millis(500)).ok_or_else(|| {
        anyhow!(
            "A Poke Companion GUI instance holds the lock, but its control channel metadata is missing or unreadable; refusing to force-kill by PID."
        )
    })?;

    let resp = send_control_request(&state, "shutdown").with_context(|| {
        "Failed to request graceful shutdown from the running Poke Companion GUI over its control channel"
    })?;
    if !resp.ok {
        bail!(
            "Running Poke Companion GUI rejected shutdown request: {}",
            resp.error.unwrap_or_else(|| "unknown error".to_string())
        );
    }

    // Wait for the owner to release `gui.lock` cleanly. Never delete state while the owner is alive.
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !is_pet_running(paths) {
            remove_instance_state_if_owned(paths, &state.instance_id);
            let _ = fs::remove_file(gui_pid_path(paths));
            return Ok(());
        }
        thread::sleep(Duration::from_millis(25));
    }

    bail!(
        "Timed out after {}ms waiting for Poke Companion GUI instance {} to exit gracefully; refusing to force-kill by PID.",
        timeout.as_millis(),
        state.instance_id
    )
}

fn cleanup_stale_gui_state_if_unlocked(paths: &AppPaths) {
    let Ok(lock_file) = open_lock_file(&gui_lock_path(paths)) else {
        return;
    };
    if lock_file.try_lock().is_ok() {
        let _ = fs::remove_file(gui_instance_path(paths));
        let _ = fs::remove_file(gui_pid_path(paths));
        cleanup_stale_gui_sockets(paths);
    }
}

fn cleanup_stale_gui_sockets(paths: &AppPaths) {
    let Ok(entries) = fs::read_dir(&paths.runtime_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if let Some(s) = name.to_str()
            && s.starts_with("gui-")
            && s.ends_with(".sock")
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn remove_instance_state_if_owned(paths: &AppPaths, instance_id: &str) {
    if let Some(cur) = read_gui_instance_state(paths)
        && cur.instance_id == instance_id
    {
        let _ = fs::remove_file(gui_instance_path(paths));
    }
}

fn wait_for_instance_state(paths: &AppPaths, timeout: Duration) -> Option<GuiInstanceState> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(st) = read_gui_instance_state(paths) {
            return Some(st);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn open_lock_file(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("Failed to open lock file {}", path.display()))?;
    set_owner_only_file(path);
    Ok(file)
}

fn random_hex_token(bytes_len: usize) -> String {
    let mut bytes = vec![0u8; bytes_len];
    rand::thread_rng().fill_bytes(&mut bytes);
    let mut out = String::with_capacity(bytes_len * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

const MAX_CONTROL_LINE_BYTES: usize = 4096;
const CONTROL_ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(25);

fn bind_control_listener(
    paths: &AppPaths,
    instance_id: &str,
) -> Result<(ControlServerListener, String, Option<PathBuf>)> {
    #[cfg(unix)]
    {
        // Keep the socket filename compact so macOS `Application Support` and `TMPDIR`
        // paths stay well under macOS's 104-byte `SUN_LEN` limit; full 128-bit `instance_id`
        // and `auth_token` are still verified inside every `ControlRequest`.
        let short_id = &instance_id[..instance_id.len().min(8)];
        let sock_path = paths.runtime_dir.join(format!("gui-{short_id}.sock"));
        if sock_path.as_os_str().len() < 95 {
            let _ = fs::remove_file(&sock_path);
            if let Ok(listener) = UnixListener::bind(&sock_path) {
                set_owner_only_file(&sock_path);
                if listener.set_nonblocking(true).is_ok() {
                    let endpoint = format!("unix:{}", sock_path.display());
                    return Ok((
                        ControlServerListener::Unix(listener),
                        endpoint,
                        Some(sock_path),
                    ));
                }
                let _ = fs::remove_file(&sock_path);
            }
        }
    }

    let _ = (paths, instance_id);
    let listener = TcpListener::bind("127.0.0.1:0")
        .context("Failed to bind loopback GUI control channel")?;
    listener
        .set_nonblocking(true)
        .context("Failed to configure non-blocking loopback GUI control channel")?;
    let addr = listener.local_addr()?;
    let endpoint = format!("tcp:{addr}");
    Ok((ControlServerListener::Tcp(listener), endpoint, None))
}

fn run_control_server(
    listener: ControlServerListener,
    expected_id: String,
    expected_token: String,
    ready: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    wakeup: Arc<Mutex<Option<WakeupCallback>>>,
    cmd_tx: Sender<GuiControlCommand>,
) {
    match listener {
        #[cfg(unix)]
        ControlServerListener::Unix(listener) => {
            let _ = listener.set_nonblocking(true);
            while !stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                        handle_control_stream(
                            stream,
                            &expected_id,
                            &expected_token,
                            &ready,
                            &wakeup,
                            &cmd_tx,
                        );
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        thread::sleep(CONTROL_ACCEPT_POLL_INTERVAL);
                    }
                    Err(_) => {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        thread::sleep(CONTROL_ACCEPT_POLL_INTERVAL);
                    }
                }
            }
        }
        ControlServerListener::Tcp(listener) => {
            let _ = listener.set_nonblocking(true);
            while !stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                        handle_control_stream(
                            stream,
                            &expected_id,
                            &expected_token,
                            &ready,
                            &wakeup,
                            &cmd_tx,
                        );
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        thread::sleep(CONTROL_ACCEPT_POLL_INTERVAL);
                    }
                    Err(_) => {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        thread::sleep(CONTROL_ACCEPT_POLL_INTERVAL);
                    }
                }
            }
        }
    }
}

fn read_bounded_control_line<R: Read>(reader: R) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    let mut limited = BufReader::with_capacity(
        MAX_CONTROL_LINE_BYTES,
        reader.take(MAX_CONTROL_LINE_BYTES as u64),
    );
    let n = limited.read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() == MAX_CONTROL_LINE_BYTES && !buf.ends_with(b"\n") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "control message exceeds 4096-byte limit",
        ));
    }
    let line = String::from_utf8(buf).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid UTF-8 in control message",
        )
    })?;
    Ok(Some(line))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn handle_control_stream<S: Read + Write>(
    mut stream: S,
    expected_id: &str,
    expected_token: &str,
    ready: &AtomicBool,
    wakeup: &Mutex<Option<WakeupCallback>>,
    cmd_tx: &Sender<GuiControlCommand>,
) {
    let line = match read_bounded_control_line(&mut stream) {
        Ok(Some(line)) if !line.trim().is_empty() => line,
        Ok(_) => return,
        Err(err) if err.kind() == io::ErrorKind::InvalidData => {
            let resp = ControlResponse {
                ok: false,
                ready: false,
                error: Some(err.to_string()),
            };
            if let Ok(mut payload) = serde_json::to_string(&resp) {
                payload.push('\n');
                let _ = stream.write_all(payload.as_bytes());
                let _ = stream.flush();
            }
            return;
        }
        Err(_) => return,
    };
    let resp = match serde_json::from_str::<ControlRequest>(line.trim()) {
        Ok(req) => {
            if !constant_time_eq(req.instance_id.as_bytes(), expected_id.as_bytes())
                || !constant_time_eq(req.auth_token.as_bytes(), expected_token.as_bytes())
            {
                ControlResponse {
                    ok: false,
                    ready: false,
                    error: Some("unauthorized control request".to_string()),
                }
            } else {
                match req.cmd.as_str() {
                    "ping" => ControlResponse {
                        ok: true,
                        ready: ready.load(Ordering::Acquire),
                        error: None,
                    },
                    "show_pet" => {
                        let _ = cmd_tx.send(GuiControlCommand::ShowPet);
                        if let Ok(slot) = wakeup.lock()
                            && let Some(cb) = slot.as_ref()
                        {
                            cb();
                        }
                        ControlResponse {
                            ok: true,
                            ready: ready.load(Ordering::Acquire),
                            error: None,
                        }
                    }
                    "focus" => {
                        let _ = cmd_tx.send(GuiControlCommand::Focus);
                        if let Ok(slot) = wakeup.lock()
                            && let Some(cb) = slot.as_ref()
                        {
                            cb();
                        }
                        ControlResponse {
                            ok: true,
                            ready: ready.load(Ordering::Acquire),
                            error: None,
                        }
                    }
                    "shutdown" => {
                        let _ = cmd_tx.send(GuiControlCommand::Shutdown);
                        if let Ok(slot) = wakeup.lock()
                            && let Some(cb) = slot.as_ref()
                        {
                            cb();
                        }
                        ControlResponse {
                            ok: true,
                            ready: ready.load(Ordering::Acquire),
                            error: None,
                        }
                    }
                    other => ControlResponse {
                        ok: false,
                        ready: ready.load(Ordering::Acquire),
                        error: Some(format!("unknown control command: {other}")),
                    },
                }
            }
        }
        Err(_) => ControlResponse {
            ok: false,
            ready: false,
            error: Some("malformed control request".to_string()),
        },
    };
    if let Ok(mut payload) = serde_json::to_string(&resp) {
        payload.push('\n');
        let _ = stream.write_all(payload.as_bytes());
        let _ = stream.flush();
    }
}

fn wake_control_endpoint(endpoint: &str) {
    #[cfg(unix)]
    if let Some(sock_path) = endpoint.strip_prefix("unix:") {
        let _ = UnixStream::connect(sock_path);
        return;
    }
    if let Some(addr_str) = endpoint.strip_prefix("tcp:")
        && let Ok(addr) = addr_str.parse::<SocketAddr>()
    {
        let _ = TcpStream::connect_timeout(&addr, CONTROL_ACCEPT_POLL_INTERVAL);
    }
}

fn send_control_request(state: &GuiInstanceState, cmd: &str) -> Result<ControlResponse> {
    let req = ControlRequest {
        instance_id: state.instance_id.clone(),
        auth_token: state.auth_token.clone(),
        cmd: cmd.to_string(),
    };
    let mut payload = serde_json::to_string(&req)?;
    payload.push('\n');

    #[cfg(unix)]
    if let Some(sock_path) = state.control_endpoint.strip_prefix("unix:") {
        let stream = UnixStream::connect(sock_path)
            .with_context(|| format!("Failed to connect to GUI control socket {sock_path}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        return exchange_control_json(stream, &payload);
    }

    if let Some(addr_str) = state.control_endpoint.strip_prefix("tcp:") {
        let addr: SocketAddr = addr_str
            .parse()
            .with_context(|| format!("Invalid GUI control TCP endpoint {addr_str}"))?;
        if !addr.ip().is_loopback() {
            bail!("Refusing non-loopback GUI control endpoint {addr}");
        }
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
            .with_context(|| format!("Failed to connect to GUI control endpoint {addr}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        return exchange_control_json(stream, &payload);
    }

    bail!("Unsupported GUI control endpoint: {}", state.control_endpoint)
}

fn exchange_control_json<S: Read + Write>(mut stream: S, payload: &str) -> Result<ControlResponse> {
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;
    let line = read_bounded_control_line(&mut stream)
        .context("Failed to read response from GUI control channel")?
        .ok_or_else(|| anyhow!("Empty response from GUI control channel"))?;
    let resp: ControlResponse =
        serde_json::from_str(line.trim()).context("Invalid response from GUI control channel")?;
    Ok(resp)
}

pub fn load_pet_pos(paths: &AppPaths) -> Option<PetPos> {
    let raw = fs::read_to_string(pet_pos_path(paths)).ok()?;
    serde_json::from_str::<PetPos>(&raw).ok()
}

pub fn save_pet_pos(paths: &AppPaths, pos: PetPos) -> Result<()> {
    paths.ensure_dirs()?;
    write_json_atomic(&pet_pos_path(paths), &pos)
}

/// Loads the optional user-pinned ephemeral task (`poke task ...` / Trainer Hub UI).
pub fn load_pinned_task(paths: &AppPaths) -> Option<PinnedTask> {
    let raw = fs::read_to_string(pinned_task_path(paths)).ok()?;
    serde_json::from_str::<PinnedTask>(&raw).ok()
}

/// Atomically writes the optional user-pinned ephemeral task with owner-only permissions.
pub fn save_pinned_task(paths: &AppPaths, task: &PinnedTask) -> Result<()> {
    paths.ensure_dirs()?;
    set_owner_only_dir(&paths.runtime_dir);
    write_json_atomic_private(&pinned_task_path(paths), task)
}

/// Clears the optional user-pinned ephemeral task if present.
pub fn clear_pinned_task(paths: &AppPaths) -> Result<()> {
    let path = pinned_task_path(paths);
    if path.try_exists()? {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Writes live CLI mood & optional toast message for the running native GUI to display.
pub fn write_cli_mood(
    paths: &AppPaths,
    provider: &str,
    mood: CompanionMood,
    toast: Option<String>,
) -> Result<()> {
    write_cli_mood_with_task(paths, provider, mood, toast, SpeechTone::Normal, None, None)
}

/// Extended CLI mood writer that also carries ephemeral speech tone & active task label/ticket.
pub fn write_cli_mood_with_task(
    paths: &AppPaths,
    provider: &str,
    mood: CompanionMood,
    toast: Option<String>,
    tone: SpeechTone,
    active_task_label: Option<String>,
    active_ticket: Option<String>,
) -> Result<()> {
    paths.ensure_dirs()?;
    let path = cli_mood_path(paths);
    let ts = now_ms();
    let prev = read_cli_mood(paths);
    let toast_id = if toast.is_some() {
        prev.as_ref().map(|p| p.toast_id + 1).unwrap_or(1).max(ts)
    } else {
        prev.as_ref().map(|p| p.toast_id).unwrap_or(0)
    };
    let mood_str = match mood {
        CompanionMood::Idle => "idle",
        CompanionMood::Thinking => "thinking",
        CompanionMood::Celebrating => "celebrating",
        CompanionMood::Napping => "napping",
    };
    let sig = CliMoodSignal {
        provider: provider.to_string(),
        mood: mood_str.to_string(),
        toast_id,
        toast_text: toast,
        updated_at_ms: ts,
        speech_tone: Some(tone.as_str().to_string()),
        active_task_label,
        active_ticket,
    };
    write_json_atomic_private(&path, &sig)
}

pub fn read_cli_mood(paths: &AppPaths) -> Option<CliMoodSignal> {
    let raw = fs::read_to_string(cli_mood_path(paths)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Formats an `AwardResult` into a crisp speech-bubble string, companion mood, and plays 8-bit SFX.
/// Evolutions are Legends-style manual: crossing an evolution level alerts the trainer
/// without ever auto-evolving.
pub fn speech_from_award(
    res: &AwardResult,
    kind: Option<TaskSignalKind>,
    partner_types: &[PokemonType],
    pokedex: &Pokedex,
    config: &AppConfig,
) -> (Option<String>, CompanionMood) {
    let mut toast = None;
    let mut mood = CompanionMood::Idle;

    if res.pending_evolution.is_some() {
        play_sfx(&config.audio, SfxKind::LevelUp);
        mood = CompanionMood::Celebrating;
        toast = Some(random_speech(
            SpeechEvent::EvolveReady {
                level: res.new_level,
            },
            partner_types,
        ));
    } else if res.leveled_up {
        play_sfx(&config.audio, SfxKind::LevelUp);
        mood = CompanionMood::Celebrating;
        toast = Some(random_speech(
            SpeechEvent::LevelUp {
                level: res.new_level,
            },
            partner_types,
        ));
    } else if let Some(ref wild) = res.spawned_encounter {
        play_sfx(&config.audio, SfxKind::Encounter);
        let wname = pokedex
            .get(wild.species_id)
            .map(|s| s.name.as_str())
            .unwrap_or("Pokemon");
        toast = Some(random_speech(
            SpeechEvent::WildSpawn {
                name: wname,
                is_shiny: wild.is_shiny,
            },
            partner_types,
        ));
    } else if !res.dropped_items.is_empty() {
        let drops: Vec<String> = res
            .dropped_items
            .iter()
            .map(|(k, q)| format!("{q}x {}", pretty_item_key(k)))
            .collect();
        let label = drops.join(", ");
        toast = Some(random_speech(SpeechEvent::ItemDrop { label: &label }, partner_types));
        mood = CompanionMood::Celebrating;
    } else if matches!(kind, Some(TaskSignalKind::GitCommit)) {
        mood = CompanionMood::Celebrating;
        toast = Some(random_speech(
            SpeechEvent::GitCommit {
                exp: res.exp_gained,
                coins: res.coins_gained,
            },
            partner_types,
        ));
    } else if matches!(kind, Some(TaskSignalKind::ToolBurst)) {
        mood = CompanionMood::Thinking;
        toast = Some(random_speech(SpeechEvent::Working, partner_types));
    } else if res.exp_gained >= 15 {
        mood = CompanionMood::Celebrating;
        toast = Some(random_speech(
            SpeechEvent::TaskDone {
                exp: res.exp_gained,
                coins: res.coins_gained,
            },
            partner_types,
        ));
    } else if let Some(ref fled_name) = res.fled_encounter_name {
        toast = Some(random_speech(
            SpeechEvent::WildFled { name: fled_name },
            partner_types,
        ));
    }

    (toast, mood)
}

/// Formats an `AwardResult` into a task-aware speech bubble string, companion mood, and tone,
/// prioritizing rare game milestones (`EvolveReady`, `LevelUp`, `WildSpawn`, `ItemDrop`) on the
/// same tick and using `TaskContext` when `config.hud.task_aware_speech` is enabled.
pub fn speech_from_award_with_task(
    res: &AwardResult,
    kind: Option<TaskSignalKind>,
    task_ctx: Option<&TaskContext>,
    partner_types: &[PokemonType],
    pokedex: &Pokedex,
    config: &AppConfig,
) -> (Option<String>, CompanionMood, SpeechTone) {
    // Rare game milestones retain top priority on the same tick
    if res.pending_evolution.is_some() {
        play_sfx(&config.audio, SfxKind::LevelUp);
        return (
            Some(random_speech(
                SpeechEvent::EvolveReady {
                    level: res.new_level,
                },
                partner_types,
            )),
            CompanionMood::Celebrating,
            SpeechTone::Milestone,
        );
    }
    if res.leveled_up {
        play_sfx(&config.audio, SfxKind::LevelUp);
        return (
            Some(random_speech(
                SpeechEvent::LevelUp {
                    level: res.new_level,
                },
                partner_types,
            )),
            CompanionMood::Celebrating,
            SpeechTone::Milestone,
        );
    }
    if let Some(ref wild) = res.spawned_encounter {
        play_sfx(&config.audio, SfxKind::Encounter);
        let wname = pokedex
            .get(wild.species_id)
            .map(|s| s.name.as_str())
            .unwrap_or("Pokemon");
        return (
            Some(random_speech(
                SpeechEvent::WildSpawn {
                    name: wname,
                    is_shiny: wild.is_shiny,
                },
                partner_types,
            )),
            CompanionMood::Idle,
            SpeechTone::Milestone,
        );
    }
    if !res.dropped_items.is_empty() {
        let drops: Vec<String> = res
            .dropped_items
            .iter()
            .map(|(k, q)| format!("{q}x {}", pretty_item_key(k)))
            .collect();
        let label = drops.join(", ");
        return (
            Some(random_speech(SpeechEvent::ItemDrop { label: &label }, partner_types)),
            CompanionMood::Celebrating,
            SpeechTone::Milestone,
        );
    }

    if config.hud.task_aware_speech
        && let Some(ctx) = task_ctx
    {
        if matches!(kind, Some(TaskSignalKind::GitCommit)) {
            let (line, tone) = random_task_speech(
                TaskSpeechEvent::Committed {
                    ctx,
                    exp: res.exp_gained,
                    coins: res.coins_gained,
                },
                partner_types,
            );
            return (Some(line), CompanionMood::Celebrating, tone);
        }
        if matches!(kind, Some(TaskSignalKind::ToolBurst)) {
            let (line, tone) =
                random_task_speech(TaskSpeechEvent::Doing { ctx }, partner_types);
            return (Some(line), CompanionMood::Thinking, tone);
        }
        if res.exp_gained >= 15 {
            let (line, tone) = random_task_speech(
                TaskSpeechEvent::Finished {
                    ctx,
                    exp: res.exp_gained,
                    coins: res.coins_gained,
                },
                partner_types,
            );
            return (Some(line), CompanionMood::Celebrating, tone);
        }
    }

    let (toast, mood) = speech_from_award(res, kind, partner_types, pokedex, config);
    let tone = if matches!(mood, CompanionMood::Celebrating) {
        SpeechTone::Done
    } else {
        SpeechTone::Normal
    };
    (toast, mood, tone)
}

/// Backward-compatible helper wrapping `speech_from_award` for CLI/hooks/tests.
pub fn toast_from_award(
    res: &AwardResult,
    pokedex: &Pokedex,
    config: &AppConfig,
) -> (Option<String>, CompanionMood) {
    speech_from_award(res, None, &[], pokedex, config)
}

/// Registers an active wrapped CLI session using an exclusive OS lock file so status commands
/// and the GUI know how many terminal sessions are actively connected without spawning `kill`/`tasklist`.
pub struct SessionLease {
    lock_path: PathBuf,
    lock_file: Option<File>,
}

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

impl SessionLease {
    pub fn acquire(paths: &AppPaths) -> Result<Self> {
        let dir = sessions_dir(paths);
        fs::create_dir_all(&dir)?;
        set_owner_only_dir(&dir);
        let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        let lock_path = dir.join(format!("session-{}-{seq}.lock", std::process::id()));
        let lock_file = open_lock_file(&lock_path)?;
        lock_file
            .try_lock()
            .map_err(|e| anyhow!("Failed to acquire session lease lock: {e:?}"))?;
        Ok(Self {
            lock_path,
            lock_file: Some(lock_file),
        })
    }

    pub fn active_count(paths: &AppPaths) -> usize {
        let dir = sessions_dir(paths);
        let Ok(entries) = fs::read_dir(&dir) else {
            return 0;
        };
        let mut count = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.ends_with(".lock") {
                if let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) {
                    match file.try_lock() {
                        Err(TryLockError::WouldBlock) => count += 1,
                        Ok(()) => {
                            let _ = file.unlock();
                            drop(file);
                            let _ = fs::remove_file(&path);
                        }
                        Err(TryLockError::Error(_)) => {}
                    }
                }
            } else if name.chars().all(|c| c.is_ascii_digit()) {
                // Clean up legacy PID-named session files safely without signalling any PID.
                let _ = fs::remove_file(&path);
            }
        }
        count
    }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        if let Some(file) = self.lock_file.take() {
            let _ = file.unlock();
            drop(file);
        }
        let _ = fs::remove_file(&self.lock_path);
    }
}

/// Returns the on-disk directory where validated 2D animated pixel-art GIFs are cached.
pub fn animated_gif_cache_dir(paths: &AppPaths) -> PathBuf {
    paths.data_dir.join("sprites").join("animated")
}

/// Returns the style-specific on-disk cache directory for animated Pokémon GIFs so 3D and 2D
/// caches never collide and switching styles in Settings is instant without re-downloading.
pub fn animated_gif_cache_dir_for_style(
    paths: &AppPaths,
    style: crate::config::SpriteStyle,
) -> PathBuf {
    match style {
        crate::config::SpriteStyle::ThreeD => {
            paths.data_dir.join("sprites").join("animated_3d")
        }
        crate::config::SpriteStyle::TwoD => animated_gif_cache_dir(paths),
    }
}

/// Removes all cached animated GIF files across both 3D and 2D cache directories, returning the
/// number of files deleted. Never follows symlinks and safely ignores missing directories.
pub fn clear_animated_gif_caches(paths: &AppPaths) -> Result<usize> {
    let mut removed = 0;
    for style in ["animated_3d", "animated"] {
        removed +=
            crate::data::packs::clear_owned_files(&paths.data_dir, &["sprites", style], |name| {
                let Some((id, variant)) = name.split_once('_') else {
                    return false;
                };
                matches!(variant, "0.gif" | "1.gif")
                    && id
                        .parse::<u16>()
                        .is_ok_and(|n| (1..=1025).contains(&n) && n.to_string() == id)
            })?;
    }
    Ok(removed)
}

static ATOMIC_WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

fn write_json_atomic<T: Serialize>(path: &Path, val: &T) -> Result<()> {
    write_json_atomic_inner(path, val, false)
}

fn write_json_atomic_private<T: Serialize>(path: &Path, val: &T) -> Result<()> {
    write_json_atomic_inner(path, val, true)
}

fn write_json_atomic_inner<T: Serialize>(path: &Path, val: &T, private: bool) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("state");
    let data = serde_json::to_vec(val)?;

    #[cfg(not(unix))]
    let _ = private;

    let mut created_tmp: Option<PathBuf> = None;
    let mut file_opt: Option<File> = None;
    for _ in 0..16 {
        let seq = ATOMIC_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = path.with_file_name(format!(".{fname}.{}.{seq}.tmp", std::process::id()));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(file) => {
                created_tmp = Some(candidate);
                file_opt = Some(file);
                break;
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("Failed to create temporary file {}", candidate.display())
                });
            }
        }
    }

    let (tmp, mut file) = match (created_tmp, file_opt) {
        (Some(tmp), Some(file)) => (tmp, file),
        _ => bail!(
            "Failed to allocate unique temporary file for {}",
            path.display()
        ),
    };

    let write_res = (|| -> Result<()> {
        #[cfg(unix)]
        if private {
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        file.write_all(&data)?;
        file.sync_all()?;
        drop(file);
        replace_file_from_tmp(&tmp, path)
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res
}

fn replace_file_from_tmp(tmp: &Path, dst: &Path) -> Result<()> {
    match fs::rename(tmp, dst) {
        Ok(()) => Ok(()),
        Err(first_err) => {
            #[cfg(target_os = "windows")]
            {
                if dst.is_file() {
                    let fname = dst
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("state");
                    let backup_seq = ATOMIC_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
                    let backup_path = dst.with_file_name(format!(
                        ".{fname}.{}.{backup_seq}.bak",
                        std::process::id()
                    ));
                    if fs::rename(dst, &backup_path).is_ok() {
                        if fs::rename(tmp, dst).is_ok() {
                            let _ = fs::remove_file(&backup_path);
                            return Ok(());
                        }
                        let _ = fs::rename(&backup_path, dst);
                    }
                }
            }
            Err(first_err).with_context(|| {
                format!("Failed to replace {} from {}", dst.display(), tmp.display())
            })
        }
    }
}

fn set_owner_only_dir(path: &Path) {
    #[cfg(unix)]
    {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn set_owner_only_file(path: &Path) {
    #[cfg(unix)]
    {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tempfile::TempDir;

    fn make_test_paths(root: &Path) -> AppPaths {
        let paths = AppPaths {
            config_dir: root.join("cfg"),
            config_file: root.join("cfg").join("config.toml"),
            data_dir: root.join("data"),
            db_file: root.join("data").join("save.db"),
            packs_dir: root.join("data").join("packs"),
            runtime_dir: root.join("rt"),
        };
        paths.ensure_dirs().unwrap();
        paths
    }

    struct MockControlStream {
        reader: Cursor<Vec<u8>>,
        bytes_read: usize,
        written: Vec<u8>,
    }

    impl MockControlStream {
        fn new(input: Vec<u8>) -> Self {
            Self {
                reader: Cursor::new(input),
                bytes_read: 0,
                written: Vec::new(),
            }
        }
    }

    impl Read for MockControlStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.reader.read(buf)?;
            self.bytes_read += n;
            Ok(n)
        }
    }

    impl Write for MockControlStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn c1_gui_instance_guard_drop_and_control_server_stop_promptly_without_wakeup() {
        let tmp = TempDir::new().unwrap();
        let paths = make_test_paths(tmp.path());

        // 1. Acquire GuiInstanceGuard, unlink its Unix socket (if any) so wake_control_endpoint
        // fails, and verify Drop still finishes promptly without deadlocking.
        let guard = match GuiInstanceGuard::try_acquire(&paths).unwrap() {
            GuiAcquireOutcome::Acquired(g) => g,
            GuiAcquireOutcome::AlreadyRunning => panic!("expected fresh guard acquisition"),
        };
        if let Some(ref sock) = guard.socket_path {
            let _ = fs::remove_file(sock);
        }
        let started = Instant::now();
        drop(guard);
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "GuiInstanceGuard::drop took too long: {:?}",
            started.elapsed()
        );

        // 2. Direct non-blocking TcpListener stop WITHOUT any wake_control_endpoint call.
        if let Ok(tcp_listener) = TcpListener::bind("127.0.0.1:0") {
            let stop = Arc::new(AtomicBool::new(false));
            let ready = Arc::new(AtomicBool::new(true));
            let wakeup: Arc<Mutex<Option<WakeupCallback>>> = Arc::new(Mutex::new(None));
            let (tx, _rx) = mpsc::channel();
            let thread_stop = Arc::clone(&stop);
            let handle = thread::spawn(move || {
                run_control_server(
                    ControlServerListener::Tcp(tcp_listener),
                    "id".to_string(),
                    "tok".to_string(),
                    ready,
                    thread_stop,
                    wakeup,
                    tx,
                );
            });
            thread::sleep(Duration::from_millis(15));
            let stop_at = Instant::now();
            stop.store(true, Ordering::SeqCst);
            handle.join().unwrap();
            assert!(
                stop_at.elapsed() < Duration::from_millis(500),
                "TCP control server took too long to stop: {:?}",
                stop_at.elapsed()
            );
        }

        // 3. Direct non-blocking UnixListener stop after socket unlink WITHOUT wakeup.
        #[cfg(unix)]
        {
            let sock_path = tmp.path().join("c1.sock");
            if sock_path.as_os_str().len() < 95
                && let Ok(unix_listener) = UnixListener::bind(&sock_path)
            {
                let stop = Arc::new(AtomicBool::new(false));
                let ready = Arc::new(AtomicBool::new(true));
                let wakeup: Arc<Mutex<Option<WakeupCallback>>> = Arc::new(Mutex::new(None));
                let (tx, _rx) = mpsc::channel();
                let thread_stop = Arc::clone(&stop);
                let handle = thread::spawn(move || {
                    run_control_server(
                        ControlServerListener::Unix(unix_listener),
                        "id".to_string(),
                        "tok".to_string(),
                        ready,
                        thread_stop,
                        wakeup,
                        tx,
                    );
                });
                thread::sleep(Duration::from_millis(15));
                let _ = fs::remove_file(&sock_path);
                let stop_at = Instant::now();
                stop.store(true, Ordering::SeqCst);
                handle.join().unwrap();
                assert!(
                    stop_at.elapsed() < Duration::from_millis(500),
                    "Unix control server took too long to stop: {:?}",
                    stop_at.elapsed()
                );
            }
        }
    }

    #[test]
    fn h1_control_channel_caps_reads_at_4096_bytes_server_and_client() {
        let ready = AtomicBool::new(true);
        let woke = Arc::new(AtomicBool::new(false));
        let woke_clone = Arc::clone(&woke);
        let wakeup: Mutex<Option<WakeupCallback>> = Mutex::new(Some(Arc::new(move || {
            woke_clone.store(true, Ordering::SeqCst);
        })));
        let (tx, rx) = mpsc::channel();

        // 1. Server rejects huge unterminated stream without reading past 4096 bytes.
        let mut huge_stream = MockControlStream::new(vec![b'a'; 65_536]);
        handle_control_stream(&mut huge_stream, "inst", "secret", &ready, &wakeup, &tx);
        assert!(huge_stream.bytes_read <= MAX_CONTROL_LINE_BYTES);
        assert!(rx.try_recv().is_err());
        let resp: ControlResponse =
            serde_json::from_slice(&huge_stream.written).expect("structured rejection response");
        assert!(!resp.ok);

        // 2. Server rejects valid JSON padded beyond 4096 bytes (must not accept truncated prefix).
        let mut padded =
            br#"{"instance_id":"inst","auth_token":"secret","cmd":"focus"}"#.to_vec();
        padded.extend(std::iter::repeat_n(b' ', 5000));
        padded.push(b'\n');
        let mut padded_stream = MockControlStream::new(padded);
        handle_control_stream(&mut padded_stream, "inst", "secret", &ready, &wakeup, &tx);
        assert!(padded_stream.bytes_read <= MAX_CONTROL_LINE_BYTES);
        assert!(rx.try_recv().is_err());
        assert!(!woke.load(Ordering::SeqCst));
        let padded_resp: ControlResponse =
            serde_json::from_slice(&padded_stream.written).expect("structured rejection response");
        assert!(!padded_resp.ok);

        // 3. Server accepts normal valid request.
        let valid_req =
            br#"{"instance_id":"inst","auth_token":"secret","cmd":"focus"}"#.to_vec();
        let mut valid_with_nl = valid_req;
        valid_with_nl.push(b'\n');
        let mut ok_stream = MockControlStream::new(valid_with_nl);
        handle_control_stream(&mut ok_stream, "inst", "secret", &ready, &wakeup, &tx);
        let ok_resp: ControlResponse =
            serde_json::from_slice(&ok_stream.written).expect("valid response");
        assert!(ok_resp.ok && ok_resp.ready);
        assert_eq!(rx.try_recv().unwrap(), GuiControlCommand::Focus);
        assert!(woke.load(Ordering::SeqCst));

        // 4. Client rejects oversized response without reading past 4096 bytes.
        let mut huge_resp = br#"{"ok":true,"ready":true,"error":null}"#.to_vec();
        huge_resp.extend(std::iter::repeat_n(b' ', 5000));
        huge_resp.push(b'\n');
        let mut client_oversized = MockControlStream::new(huge_resp);
        assert!(exchange_control_json(&mut client_oversized, "{}\n").is_err());
        assert!(client_oversized.bytes_read <= MAX_CONTROL_LINE_BYTES);

        // 5. Client accepts normal valid response.
        let mut client_ok =
            MockControlStream::new(br#"{"ok":true,"ready":true,"error":null}"#.to_vec());
        let parsed = exchange_control_json(&mut client_ok, "{}\n").unwrap();
        assert!(parsed.ok && parsed.ready);
    }

    #[test]
    fn h5_session_lease_drop_unlocks_before_unlink_and_unix_reaper_reaps_children() {
        let tmp = TempDir::new().unwrap();
        let paths = make_test_paths(tmp.path());

        let lease = SessionLease::acquire(&paths).unwrap();
        assert!(lease.lock_file.is_some());
        let lock_path = lease.lock_path.clone();
        assert!(lock_path.exists());
        assert_eq!(SessionLease::active_count(&paths), 1);
        drop(lease);
        assert!(!lock_path.exists());
        assert_eq!(SessionLease::active_count(&paths), 0);

        #[cfg(unix)]
        {
            unsafe extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            let pid_in_process_table = |pid: u32| -> bool { unsafe { kill(pid as i32, 0) == 0 } };

            // 1. launch_gui_detached_with_spawner reaps its spawned child via poke-gui-reaper
            // so the child does not linger as a <defunct> zombie.
            let detached_pid = Arc::new(Mutex::new(None::<u32>));
            let pid_slot = Arc::clone(&detached_pid);
            let launched = launch_gui_detached_with_spawner(&paths, move |_| {
                let child = Command::new("sh")
                    .args(["-c", "sleep 0.04"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?;
                *pid_slot.lock().unwrap() = Some(child.id());
                Ok(Some(child))
            })
            .unwrap();
            assert!(launched);
            let pid = detached_pid.lock().unwrap().expect("captured child pid");
            let deadline = Instant::now() + Duration::from_secs(3);
            while pid_in_process_table(pid) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            assert!(
                !pid_in_process_table(pid),
                "detached child pid {pid} should have been reaped (not left zombie)"
            );

            // 2. ensure_gui_running_with_spawner reaps a still-alive spawned child on Ok(()).
            let ensured_pid = Arc::new(Mutex::new(None::<u32>));
            let ensured_slot = Arc::clone(&ensured_pid);
            let (ready_tx, ready_rx) = mpsc::channel::<()>();
            let (done_tx, done_rx) = mpsc::channel::<()>();
            let owner_paths = paths.clone();
            let owner_thread = thread::spawn(move || {
                // Wait until spawner has started the child, then acquire and mark ready.
                let _ = ready_rx.recv_timeout(Duration::from_secs(2));
                if let Ok(GuiAcquireOutcome::Acquired(guard)) =
                    GuiInstanceGuard::try_acquire(&owner_paths)
                {
                    let _ = guard.mark_ready();
                    let _ = done_rx.recv_timeout(Duration::from_secs(3));
                    drop(guard);
                }
            });

            let res = ensure_gui_running_with_spawner(
                &paths,
                move |_| {
                    let child = Command::new("sh")
                        .args(["-c", "sleep 0.4"])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()?;
                    *ensured_slot.lock().unwrap() = Some(child.id());
                    let _ = ready_tx.send(());
                    Ok(Some(child))
                },
                Duration::from_millis(150),
            );
            let pid2 = ensured_pid.lock().unwrap().expect("captured ensured child pid");
            // Outside restricted sandboxes, `res` is Ok(()) once the ready owner responds;
            // inside sandboxes where socket connect() returns EPERM, `res` times out while
            // the child is still running. In both cases the child is still alive on return
            // and must be reaped asynchronously by `poke-gui-reaper`.
            if let Err(ref err) = res {
                assert!(
                    err.to_string().contains("Timed out"),
                    "unexpected ensure_gui_running error: {err}"
                );
            }
            assert!(
                pid_in_process_table(pid2),
                "child pid {pid2} should still be running when ensure_gui_running returns"
            );
            let _ = done_tx.send(());
            owner_thread.join().unwrap();

            let deadline2 = Instant::now() + Duration::from_secs(3);
            while pid_in_process_table(pid2) && Instant::now() < deadline2 {
                thread::sleep(Duration::from_millis(20));
            }
            assert!(
                !pid_in_process_table(pid2),
                "ensured child pid {pid2} should have been reaped (not left zombie)"
            );
        }
    }

    #[test]
    fn m33_write_json_atomic_private_enforces_0600_and_cleans_tmp_on_error() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("gui.instance.json");
        let state = GuiInstanceState {
            instance_id: "inst-123".to_string(),
            pid: 42,
            control_endpoint: "unix:/tmp/fake.sock".to_string(),
            auth_token: "super-secret-token".to_string(),
            ready: false,
            started_at_ms: 12345,
        };

        write_json_atomic_private(&target, &state).unwrap();
        let parsed: GuiInstanceState =
            serde_json::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(parsed.auth_token, "super-secret-token");

        #[cfg(unix)]
        {
            let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "private JSON file must be owner-only 0600");
        }

        // Overwriting preserves atomic replacement and 0600 permissions.
        let mut updated = state.clone();
        updated.ready = true;
        write_json_atomic_private(&target, &updated).unwrap();
        let parsed2: GuiInstanceState =
            serde_json::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
        assert!(parsed2.ready);
        #[cfg(unix)]
        {
            let mode2 = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode2, 0o600);
        }

        // When rename fails (destination is a directory), directory stays intact and no
        // temporary or backup files leak.
        let dir_target = tmp.path().join("blocked_dir");
        fs::create_dir(&dir_target).unwrap();
        assert!(write_json_atomic_private(&dir_target, &state).is_err());
        assert!(dir_target.is_dir());

        let leftover_files: Vec<PathBuf> = fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".tmp") || n.ends_with(".bak"))
            })
            .collect();
        assert!(
            leftover_files.is_empty(),
            "no stale .tmp/.bak files should remain after error: {leftover_files:?}"
        );
    }

    #[test]
    fn p3_windows_gui_launch_spec_and_creation_flags() {
        let win_poke = Path::new(r"C:\Program Files\PokeCompanion\poke.exe");
        let win_gui_stub = PathBuf::from(r"C:\Program Files\PokeCompanion\poke-gui.exe");

        // Windows + desktop: launch `poke.exe gui-internal` directly instead of double-wrapping
        // through the `poke-gui.exe` stub, even if a sibling stub exists.
        let win_desktop = resolve_gui_launch_spec(
            true,
            true,
            true,
            Some(win_poke),
            Some(win_gui_stub.clone()),
        )
        .unwrap()
        .expect("windows desktop launch spec");
        assert_eq!(win_desktop.program, win_poke);
        assert_eq!(win_desktop.args, vec!["gui-internal"]);

        // Windows + CLI-only (not desktop) + sibling `poke-gui.exe`: launch sibling stub.
        let win_cli_sibling = resolve_gui_launch_spec(
            true,
            false,
            true,
            Some(win_poke),
            Some(win_gui_stub.clone()),
        )
        .unwrap()
        .expect("windows cli-only sibling launch spec");
        assert_eq!(win_cli_sibling.program, win_gui_stub);
        assert!(win_cli_sibling.args.is_empty());

        // Windows + CLI-only + no sibling: returns clear error.
        assert!(resolve_gui_launch_spec(true, false, false, Some(win_poke), None).is_err());

        // Non-Windows + desktop + distinct sibling: preserves sibling launch.
        let unix_poke = Path::new("/usr/local/bin/poke");
        let unix_gui = PathBuf::from("/usr/local/bin/poke-gui");
        let unix_sibling = resolve_gui_launch_spec(
            false,
            true,
            true,
            Some(unix_poke),
            Some(unix_gui.clone()),
        )
        .unwrap()
        .expect("unix sibling launch spec");
        assert_eq!(unix_sibling.program, unix_gui);
        assert!(unix_sibling.args.is_empty());

        // Non-Windows + desktop + no distinct sibling (e.g., symlinked .app bundle): launches cur_exe gui-internal.
        let unix_self = resolve_gui_launch_spec(false, true, true, Some(unix_poke), None)
            .unwrap()
            .expect("unix self launch spec");
        assert_eq!(unix_self.program, unix_poke);
        assert_eq!(unix_self.args, vec!["gui-internal"]);

        // Creation flags combine CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP (no DETACHED_PROCESS).
        assert_eq!(WIN_CREATE_NO_WINDOW, 0x0800_0000);
        assert_eq!(WIN_CREATE_NEW_PROCESS_GROUP, 0x0000_0200);
        assert_eq!(WIN_GUI_CREATION_FLAGS, 0x0800_0200);
        assert_eq!(WIN_GUI_CREATION_FLAGS & 0x0000_0008, 0);
    }
}
