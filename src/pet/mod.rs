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
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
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
    let spawned = spawn_child(paths)?.is_some();
    Ok(spawned)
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
            return Ok(());
        }

        if Instant::now() >= deadline {
            bail!(
                "Timed out after {}ms waiting for native Poke Companion GUI to finish initializing",
                ready_timeout.as_millis()
            );
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn spawn_default_gui_child(_paths: &AppPaths) -> Result<Option<Child>> {
    let mut cmd = if let Some(gui_bin) = find_distinct_gui_sibling() {
        Command::new(gui_bin)
    } else {
        #[cfg(feature = "desktop")]
        {
            if !is_floating_supported() {
                return Ok(None);
            }
            let cur_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("poke"));
            let mut c = Command::new(&cur_exe);
            c.arg("gui-internal");
            c
        }
        #[cfg(not(feature = "desktop"))]
        {
            anyhow::bail!(
                "Desktop GUI is unavailable: this `poke` binary was built without the `desktop` feature and no separate `poke-gui` sibling executable was found."
            );
        }
    };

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
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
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

fn bind_control_listener(
    paths: &AppPaths,
    instance_id: &str,
) -> Result<(ControlServerListener, String, Option<PathBuf>)> {
    #[cfg(unix)]
    {
        let sock_path = paths.runtime_dir.join(format!("gui-{instance_id}.sock"));
        // macOS SUN_LEN is 104 bytes; fall back to authenticated loopback TCP if runtime_dir path is long.
        if sock_path.as_os_str().len() < 95 {
            let _ = fs::remove_file(&sock_path);
            if let Ok(listener) = UnixListener::bind(&sock_path) {
                set_owner_only_file(&sock_path);
                let endpoint = format!("unix:{}", sock_path.display());
                return Ok((
                    ControlServerListener::Unix(listener),
                    endpoint,
                    Some(sock_path),
                ));
            }
        }
    }

    let _ = (paths, instance_id);
    let listener = TcpListener::bind("127.0.0.1:0")
        .context("Failed to bind loopback GUI control channel")?;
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
            for stream in listener.incoming() {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = stream else {
                    continue;
                };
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
        }
        ControlServerListener::Tcp(listener) => {
            for stream in listener.incoming() {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = stream else {
                    continue;
                };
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
        }
    }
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
    let mut line = String::new();
    let mut reader = BufReader::new(&mut stream);
    if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
        return;
    }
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
        let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(200));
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
    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut line)?;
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
    if path.exists() {
        let _ = fs::remove_file(path);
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
    partner_type: Option<PokemonType>,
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
            partner_type,
        ));
    } else if res.leveled_up {
        play_sfx(&config.audio, SfxKind::LevelUp);
        mood = CompanionMood::Celebrating;
        toast = Some(random_speech(
            SpeechEvent::LevelUp {
                level: res.new_level,
            },
            partner_type,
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
            partner_type,
        ));
    } else if !res.dropped_items.is_empty() {
        let drops: Vec<String> = res
            .dropped_items
            .iter()
            .map(|(k, q)| format!("{q}x {}", pretty_item_key(k)))
            .collect();
        let label = drops.join(", ");
        toast = Some(random_speech(SpeechEvent::ItemDrop { label: &label }, partner_type));
        mood = CompanionMood::Celebrating;
    } else if matches!(kind, Some(TaskSignalKind::GitCommit)) {
        mood = CompanionMood::Celebrating;
        toast = Some(random_speech(
            SpeechEvent::GitCommit {
                exp: res.exp_gained,
                coins: res.coins_gained,
            },
            partner_type,
        ));
    } else if matches!(kind, Some(TaskSignalKind::ToolBurst)) {
        mood = CompanionMood::Thinking;
        toast = Some(random_speech(SpeechEvent::Working, partner_type));
    } else if res.exp_gained >= 15 {
        mood = CompanionMood::Celebrating;
        toast = Some(random_speech(
            SpeechEvent::TaskDone {
                exp: res.exp_gained,
                coins: res.coins_gained,
            },
            partner_type,
        ));
    } else if let Some(ref fled_name) = res.fled_encounter_name {
        toast = Some(random_speech(
            SpeechEvent::WildFled { name: fled_name },
            partner_type,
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
    partner_type: Option<PokemonType>,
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
                partner_type,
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
                partner_type,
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
                partner_type,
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
            Some(random_speech(SpeechEvent::ItemDrop { label: &label }, partner_type)),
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
                partner_type,
            );
            return (Some(line), CompanionMood::Celebrating, tone);
        }
        if matches!(kind, Some(TaskSignalKind::ToolBurst)) {
            let (line, tone) =
                random_task_speech(TaskSpeechEvent::Doing { ctx }, partner_type);
            return (Some(line), CompanionMood::Thinking, tone);
        }
        if res.exp_gained >= 15 {
            let (line, tone) = random_task_speech(
                TaskSpeechEvent::Finished {
                    ctx,
                    exp: res.exp_gained,
                    coins: res.coins_gained,
                },
                partner_type,
            );
            return (Some(line), CompanionMood::Celebrating, tone);
        }
    }

    let (toast, mood) = speech_from_award(res, kind, partner_type, pokedex, config);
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
    speech_from_award(res, None, None, pokedex, config)
}

/// Registers an active wrapped CLI session using an exclusive OS lock file so status commands
/// and the GUI know how many terminal sessions are actively connected without spawning `kill`/`tasklist`.
pub struct SessionLease {
    lock_path: PathBuf,
    _lock_file: File,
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
            _lock_file: lock_file,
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
        let _ = fs::remove_file(&self.lock_path);
    }
}

/// Returns the on-disk directory where validated Gen 5 animated pixel-art GIFs are cached.
pub fn animated_gif_cache_dir(paths: &AppPaths) -> PathBuf {
    paths.data_dir.join("sprites").join("animated")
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
    let seq = ATOMIC_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("state");
    let tmp = path.with_file_name(format!(".{fname}.{}.{seq}.tmp", std::process::id()));
    let data = serde_json::to_vec(val)?;
    fs::write(&tmp, data)?;
    if private {
        set_owner_only_file(&tmp);
    }
    fs::rename(&tmp, path)?;
    Ok(())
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
