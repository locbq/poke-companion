pub mod emulator;

use anyhow::{Context, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use portable_pty::{Child, ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Fixed read buffer size per PTY chunk (8 KiB).
pub const PTY_CHUNK_BYTES: usize = 8192;

/// Default bounded output queue capacity (64 × 8 KiB = 512 KiB max buffered output).
pub const PTY_QUEUE_CAPACITY: usize = 64;

pub type PtyWakeup = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug)]
pub enum PtyEvent {
    Output(Vec<u8>),
    Exited(i32),
    Error(String),
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PtyQueueMetrics {
    pub capacity_chunks: usize,
    pub queued_chunks: usize,
    pub peak_chunks: usize,
    pub queued_bytes: usize,
    pub peak_bytes: usize,
    pub total_chunks: u64,
    pub total_bytes: u64,
}

struct BoundedPtyState {
    queue: VecDeque<PtyEvent>,
    capacity: usize,
    receiver_closed: bool,
    sender_closed: bool,
    queued_output_chunks: usize,
    peak_output_chunks: usize,
    queued_output_bytes: usize,
    peak_output_bytes: usize,
    total_output_chunks: u64,
    total_output_bytes: u64,
    wakeup: Option<PtyWakeup>,
}

struct BoundedPtyInner {
    state: Mutex<BoundedPtyState>,
    not_full: Condvar,
    not_empty: Condvar,
}

impl BoundedPtyInner {
    fn close_receiver(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.receiver_closed = true;
            st.queue.clear();
            st.queued_output_chunks = 0;
            st.queued_output_bytes = 0;
            self.not_full.notify_all();
            self.not_empty.notify_all();
        }
    }
}

/// Bounded sender side applying backpressure directly to the PTY reader thread.
struct PtySender {
    inner: Arc<BoundedPtyInner>,
}

impl PtySender {
    /// Sends an output chunk, blocking until queue space is available or the receiver closes.
    /// Returns `false` if the receiver was closed/dropped (cancellation / early sink close).
    fn send_output(&self, bytes: Vec<u8>) -> bool {
        let len = bytes.len();
        let mut st = match self.inner.state.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        while !st.receiver_closed && st.queued_output_chunks >= st.capacity {
            st = match self.inner.not_full.wait(st) {
                Ok(g) => g,
                Err(_) => return false,
            };
        }
        if st.receiver_closed {
            return false;
        }
        st.queued_output_chunks += 1;
        st.peak_output_chunks = st.peak_output_chunks.max(st.queued_output_chunks);
        st.queued_output_bytes += len;
        st.peak_output_bytes = st.peak_output_bytes.max(st.queued_output_bytes);
        st.total_output_chunks += 1;
        st.total_output_bytes += len as u64;
        st.queue.push_back(PtyEvent::Output(bytes));
        let wakeup = st.wakeup.clone();
        self.inner.not_empty.notify_one();
        drop(st);
        if let Some(wake) = wakeup {
            wake();
        }
        true
    }

    /// Sends the terminal event (`Exited` or `Error`) strictly after all output chunks.
    /// Terminal events never stall forever behind full output buffers once the receiver closes.
    fn send_terminal(&self, ev: PtyEvent) {
        let mut st = match self.inner.state.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if st.receiver_closed {
            return;
        }
        st.queue.push_back(ev);
        st.sender_closed = true;
        let wakeup = st.wakeup.clone();
        self.inner.not_empty.notify_all();
        drop(st);
        if let Some(wake) = wakeup {
            wake();
        }
    }
}

impl Drop for PtySender {
    fn drop(&mut self) {
        if let Ok(mut st) = self.inner.state.lock() {
            st.sender_closed = true;
            let wakeup = st.wakeup.clone();
            self.inner.not_empty.notify_all();
            drop(st);
            if let Some(wake) = wakeup {
                wake();
            }
        }
    }
}

/// Bounded receiver for PTY output and terminal status events with backpressure telemetry
/// and optional external wakeup notification (eliminating intermediate forwarding queues).
pub struct PtyReceiver {
    inner: Arc<BoundedPtyInner>,
}

impl PtyReceiver {
    fn pop_locked(st: &mut BoundedPtyState) -> Option<PtyEvent> {
        let ev = st.queue.pop_front()?;
        if let PtyEvent::Output(ref bytes) = ev {
            st.queued_output_chunks = st.queued_output_chunks.saturating_sub(1);
            st.queued_output_bytes = st.queued_output_bytes.saturating_sub(bytes.len());
        }
        Some(ev)
    }

    pub fn set_wakeup(&self, wakeup: Option<PtyWakeup>) {
        if let Ok(mut st) = self.inner.state.lock() {
            st.wakeup = wakeup;
        }
    }

    /// Explicitly closes the receiver to immediately unblock any PTY reader waiting on backpressure.
    pub fn close(&self) {
        self.inner.close_receiver();
    }

    pub fn has_pending(&self) -> bool {
        self.inner
            .state
            .lock()
            .map(|st| !st.queue.is_empty())
            .unwrap_or(false)
    }

    pub fn metrics(&self) -> PtyQueueMetrics {
        self.inner
            .state
            .lock()
            .map(|st| PtyQueueMetrics {
                capacity_chunks: st.capacity,
                queued_chunks: st.queued_output_chunks,
                peak_chunks: st.peak_output_chunks,
                queued_bytes: st.queued_output_bytes,
                peak_bytes: st.peak_output_bytes,
                total_chunks: st.total_output_chunks,
                total_bytes: st.total_output_bytes,
            })
            .unwrap_or_default()
    }

    pub fn try_recv(&self) -> Result<PtyEvent, TryRecvError> {
        let mut st = self
            .inner
            .state
            .lock()
            .map_err(|_| TryRecvError::Disconnected)?;
        if let Some(ev) = Self::pop_locked(&mut st) {
            self.inner.not_full.notify_one();
            return Ok(ev);
        }
        if st.sender_closed || st.receiver_closed {
            Err(TryRecvError::Disconnected)
        } else {
            Err(TryRecvError::Empty)
        }
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<PtyEvent, RecvTimeoutError> {
        let deadline = Instant::now() + timeout;
        let mut st = self
            .inner
            .state
            .lock()
            .map_err(|_| RecvTimeoutError::Disconnected)?;
        loop {
            if let Some(ev) = Self::pop_locked(&mut st) {
                self.inner.not_full.notify_one();
                return Ok(ev);
            }
            if st.sender_closed || st.receiver_closed {
                return Err(RecvTimeoutError::Disconnected);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(RecvTimeoutError::Timeout);
            }
            let wait_for = deadline.saturating_duration_since(now);
            let (guard, wait_res) = self
                .inner
                .not_empty
                .wait_timeout(st, wait_for)
                .map_err(|_| RecvTimeoutError::Disconnected)?;
            st = guard;
            if wait_res.timed_out() && st.queue.is_empty() {
                if st.sender_closed || st.receiver_closed {
                    return Err(RecvTimeoutError::Disconnected);
                }
                return Err(RecvTimeoutError::Timeout);
            }
        }
    }
}

impl Drop for PtyReceiver {
    fn drop(&mut self) {
        self.close();
    }
}

fn bounded_pty_channel(capacity: usize) -> (PtySender, PtyReceiver) {
    let inner = Arc::new(BoundedPtyInner {
        state: Mutex::new(BoundedPtyState {
            queue: VecDeque::with_capacity(capacity.min(256)),
            capacity: capacity.max(1),
            receiver_closed: false,
            sender_closed: false,
            queued_output_chunks: 0,
            peak_output_chunks: 0,
            queued_output_bytes: 0,
            peak_output_bytes: 0,
            total_output_chunks: 0,
            total_output_bytes: 0,
            wakeup: None,
        }),
        not_full: Condvar::new(),
        not_empty: Condvar::new(),
    });
    (
        PtySender {
            inner: inner.clone(),
        },
        PtyReceiver { inner },
    )
}

fn is_normal_pty_eof_error(err: &std::io::Error) -> bool {
    if err.kind() == ErrorKind::BrokenPipe {
        return true;
    }
    #[cfg(unix)]
    {
        // Linux and BSD/macOS PTYs signal slave closure on the master fd via EIO (errno 5).
        if err.raw_os_error() == Some(5) {
            return true;
        }
    }
    #[cfg(target_os = "windows")]
    {
        // Windows ERROR_BROKEN_PIPE (109) / ERROR_NO_DATA (232) when ConPTY closes the pipe.
        if matches!(err.raw_os_error(), Some(109) | Some(232)) {
            return true;
        }
    }
    false
}

/// Intercepts the single initial `\x1b[6n` (DSR cursor position query) emitted by Windows ConPTY
/// when `portable-pty 0.9+` opens a console with `PSEUDOCONSOLE_INHERIT_CURSOR`.
///
/// Without an immediate `\x1b[1;1R` CPR reply, ConPTY stalls startup waiting for the host
/// terminal; stripping that initial query also prevents passthrough terminals from sending a
/// duplicate reply to the child process's stdin.
#[cfg(any(target_os = "windows", test))]
struct ConptyDsrFilter {
    done: bool,
    seen_bytes: usize,
    pending: Vec<u8>,
}

#[cfg(any(target_os = "windows", test))]
impl ConptyDsrFilter {
    const DSR_QUERY: &'static [u8] = b"\x1b[6n";
    const MAX_SCAN_BYTES: usize = 4096;

    fn new() -> Self {
        Self {
            done: false,
            seen_bytes: 0,
            pending: Vec::new(),
        }
    }

    fn filter(&mut self, incoming: &[u8]) -> (Vec<u8>, bool) {
        if self.done {
            return (incoming.to_vec(), false);
        }

        self.seen_bytes = self.seen_bytes.saturating_add(incoming.len());
        self.pending.extend_from_slice(incoming);

        if let Some(pos) = self
            .pending
            .windows(Self::DSR_QUERY.len())
            .position(|w| w == Self::DSR_QUERY)
        {
            self.pending.drain(pos..pos + Self::DSR_QUERY.len());
            self.done = true;
            return (std::mem::take(&mut self.pending), true);
        }

        if self.seen_bytes >= Self::MAX_SCAN_BYTES {
            self.done = true;
            return (std::mem::take(&mut self.pending), false);
        }

        let keep = (1..Self::DSR_QUERY.len())
            .rev()
            .find(|&k| self.pending.ends_with(&Self::DSR_QUERY[..k]))
            .unwrap_or(0);
        let emit_len = self.pending.len() - keep;
        let out = self.pending.drain(..emit_len).collect();
        (out, false)
    }

    fn finish(&mut self) -> Vec<u8> {
        self.done = true;
        std::mem::take(&mut self.pending)
    }
}

/// RAII guard ensuring a newly spawned PTY child is killed and reaped if setup
/// fails before ownership transfers to the waiter thread.
struct KillOnDrop {
    child: Option<Box<dyn Child + Send + Sync>>,
}

impl KillOnDrop {
    fn new(child: Box<dyn Child + Send + Sync>) -> Self {
        Self { child: Some(child) }
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        self.child
            .as_ref()
            .expect("KillOnDrop still armed")
            .clone_killer()
    }

    fn disarm(mut self) -> Box<dyn Child + Send + Sync> {
        self.child.take().expect("KillOnDrop already disarmed")
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub struct PtyHandle {
    channel: Arc<BoundedPtyInner>,
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    writer: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    killer: Arc<Mutex<Box<dyn ChildKiller + Send + Sync>>>,
    child_exited: Arc<AtomicBool>,
}

impl PtyHandle {
    // A child may fill stdout before reading stdin. Never hold up the output reader waiting
    // for the PTY writer. Dropping the sender lets this worker exit after queued bytes drain.
    pub(crate) fn input_writer(
        &self,
        wake: impl Fn() + Send + 'static,
    ) -> Result<mpsc::SyncSender<Vec<u8>>> {
        let writer = self.writer.clone();
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(4);
        thread::Builder::new()
            .name("poke-pty-input".to_owned())
            .spawn(move || {
                while let Ok(bytes) = rx.recv() {
                    wake();
                    let Ok(mut guard) = writer.lock() else { break };
                    let Some(sink) = guard.as_mut() else { break };
                    if sink.write_all(&bytes).and_then(|_| sink.flush()).is_err() {
                        break;
                    }
                }
                wake();
            })?;
        Ok(tx)
    }

    pub fn write_bytes(&mut self, data: &[u8]) -> Result<()> {
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("PTY writer lock poisoned"))?;
        let Some(ref mut writer) = *guard else {
            anyhow::bail!("PTY writer is closed");
        };
        writer.write_all(data)?;
        writer.flush()?;
        Ok(())
    }

    pub fn resize(&self, rows: u16, cols: u16) -> Result<()> {
        let guard = self
            .master
            .lock()
            .map_err(|_| anyhow::anyhow!("PTY master lock poisoned"))?;
        let Some(ref master) = *guard else {
            return Ok(());
        };
        master.resize(PtySize {
            rows: rows.max(2),
            cols: cols.max(10),
            pixel_width: 0,
            pixel_height: 0,
        })?;
        Ok(())
    }

    /// Closes the bounded output channel, terminates the wrapped child process, and closes the PTY
    /// writer & master handles so background reader/waiter threads unblock immediately without
    /// deadlocking Windows ConPTY `ClosePseudoConsole` on a saturated output queue.
    pub fn cancel(&self) {
        // 1. FIRST close the channel so any reader thread blocked in `send_output` wakes and drops
        //    its pipe read handle before `master` is dropped (`ClosePseudoConsole`).
        self.channel.close_receiver();
        // 2. Kill the child if it has not already been reaped by the waiter thread.
        if !self.child_exited.load(Ordering::Acquire)
            && let Ok(mut killer) = self.killer.lock()
        {
            let _ = killer.kill();
        }
        // 3. Drop writer (signals EOF on stdin).
        if let Ok(mut writer) = self.writer.try_lock() {
            let _ = writer.take();
        }
        // 4. Drop master (`ClosePseudoConsole` on Windows / close master fd on Unix).
        if let Ok(mut master) = self.master.lock() {
            let _ = master.take();
        }
    }
}

impl Drop for PtyHandle {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub struct EmbeddedPty {
    handle: PtyHandle,
    pub rx: PtyReceiver,
}

impl EmbeddedPty {
    pub(crate) fn input_writer(&self) -> Result<mpsc::SyncSender<Vec<u8>>> {
        self.handle.input_writer(|| {})
    }

    pub fn split(self) -> (PtyHandle, PtyReceiver) {
        (self.handle, self.rx)
    }

    pub fn spawn(
        program: &str,
        args: &[String],
        cwd: &Path,
        provider_tag: &str,
        rows: u16,
        cols: u16,
    ) -> Result<Self> {
        Self::spawn_with_capacity(
            program,
            args,
            cwd,
            provider_tag,
            rows,
            cols,
            PTY_QUEUE_CAPACITY,
        )
    }

    pub fn spawn_with_capacity(
        program: &str,
        args: &[String],
        cwd: &Path,
        provider_tag: &str,
        rows: u16,
        cols: u16,
        queue_capacity_chunks: usize,
    ) -> Result<Self> {
        Self::spawn_with_options(
            program,
            args,
            cwd,
            provider_tag,
            rows,
            cols,
            queue_capacity_chunks,
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn spawn_with_options(
        program: &str,
        args: &[String],
        cwd: &Path,
        provider_tag: &str,
        rows: u16,
        cols: u16,
        queue_capacity_chunks: usize,
        extra_env: &[(&str, &str)],
    ) -> Result<Self> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: rows.max(2),
                cols: cols.max(10),
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("Failed to open PTY")?;

        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        cmd.cwd(cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("POKE_WRAPPED", "1");
        cmd.env("POKE_PROVIDER", provider_tag);
        for (k, v) in extra_env {
            cmd.env(k, v);
        }

        let child_guard = KillOnDrop::new(
            pair.slave
                .spawn_command(cmd)
                .with_context(|| format!("Failed to spawn '{program}' inside PTY"))?,
        );
        drop(pair.slave);

        let killer = Arc::new(Mutex::new(child_guard.clone_killer()));
        let mut reader = pair
            .master
            .try_clone_reader()
            .context("Failed to clone PTY reader")?;
        let writer = pair
            .master
            .take_writer()
            .context("Failed to acquire PTY writer")?;

        let master_arc: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>> =
            Arc::new(Mutex::new(Some(pair.master)));
        let writer_arc: Arc<Mutex<Option<Box<dyn Write + Send>>>> =
            Arc::new(Mutex::new(Some(writer)));

        let (tx, rx) = bounded_pty_channel(queue_capacity_chunks);
        let channel = rx.inner.clone();
        let child_exited = Arc::new(AtomicBool::new(false));
        let (wait_tx, wait_rx) = mpsc::sync_channel::<Result<i32, String>>(1);

        // Waiter thread: reaps child and records its exact exit code (or explicit wait error).
        // `child_guard` moves into the closure and is disarmed only once the thread runs, so if
        // `thread::Builder::spawn` fails the guard kills and reaps the child automatically.
        // On Windows ConPTY, once the child exits, explicitly drop writer + master so
        // ClosePseudoConsole flushes all remaining console output and delivers EOF cleanly
        // to the reader without an arbitrary timeout that truncates slow consumers.
        let master_for_waiter = master_arc.clone();
        let writer_for_waiter = writer_arc.clone();
        let child_exited_for_waiter = child_exited.clone();
        thread::Builder::new()
            .name("poke-pty-waiter".to_string())
            .spawn(move || {
                let mut child = child_guard.disarm();
                let wait_res = child
                    .wait()
                    .map(|st| st.exit_code() as i32)
                    .map_err(|e| format!("Failed waiting for PTY child: {e}"));
                child_exited_for_waiter.store(true, Ordering::Release);
                let _ = wait_tx.send(wait_res);
                #[cfg(target_os = "windows")]
                {
                    if let Ok(mut w) = writer_for_waiter.try_lock() {
                        let _ = w.take();
                    }
                    if let Ok(mut m) = master_for_waiter.lock() {
                        let _ = m.take();
                    }
                }
                #[cfg(not(target_os = "windows"))]
                {
                    let _ = (master_for_waiter, writer_for_waiter);
                }
            })
            .context("Failed to spawn PTY waiter thread")?;

        // Build the RAII handle before spawning the reader thread so a reader spawn failure
        // triggers `PtyHandle::drop` -> `cancel()` (killing the child and unblocking the waiter).
        #[cfg(target_os = "windows")]
        let writer_for_reader = writer_arc.clone();
        let handle = PtyHandle {
            channel,
            master: master_arc,
            writer: writer_arc,
            killer: killer.clone(),
            child_exited: child_exited.clone(),
        };

        // Reader thread: reads bounded 8 KiB chunks with direct backpressure until true EOF,
        // then coordinates with the waiter thread so every output byte is delivered strictly
        // before Exited(code) or Error(msg).
        let killer_for_reader = killer;
        let child_exited_for_reader = child_exited;
        thread::Builder::new()
            .name("poke-pty-reader".to_string())
            .spawn(move || {
                let mut buf = [0u8; PTY_CHUNK_BYTES];
                let mut reader_err: Option<String> = None;
                let mut consumer_closed = false;
                #[cfg(target_os = "windows")]
                let mut dsr_filter = ConptyDsrFilter::new();

                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            #[cfg(target_os = "windows")]
                            let chunk = {
                                let (filtered, reply_cpr) = dsr_filter.filter(&buf[..n]);
                                if reply_cpr
                                    && let Ok(mut guard) = writer_for_reader.lock()
                                    && let Some(ref mut w) = *guard
                                {
                                    let _ = w.write_all(b"\x1b[1;1R");
                                    let _ = w.flush();
                                }
                                if filtered.is_empty() {
                                    continue;
                                }
                                filtered
                            };
                            #[cfg(not(target_os = "windows"))]
                            let chunk = buf[..n].to_vec();
                            if !tx.send_output(chunk) {
                                consumer_closed = true;
                                break;
                            }
                        }
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(err) if is_normal_pty_eof_error(&err) => break,
                        Err(err) => {
                            reader_err = Some(format!("PTY read error: {err}"));
                            break;
                        }
                    }
                }

                #[cfg(target_os = "windows")]
                if !consumer_closed && reader_err.is_none() {
                    let trailing = dsr_filter.finish();
                    if !trailing.is_empty() && !tx.send_output(trailing) {
                        consumer_closed = true;
                    }
                }

                // Drop reader fd/handle BEFORE waiting so ConPTY/pipe writers see closed read end on cancel.
                drop(reader);

                if consumer_closed {
                    if !child_exited_for_reader.load(Ordering::Acquire)
                        && let Ok(mut k) = killer_for_reader.lock()
                    {
                        let _ = k.kill();
                    }
                    return;
                }

                if let Some(err_msg) = reader_err {
                    tx.send_terminal(PtyEvent::Error(err_msg));
                    return;
                }

                match wait_rx.recv() {
                    Ok(Ok(code)) => tx.send_terminal(PtyEvent::Exited(code)),
                    Ok(Err(err_msg)) => tx.send_terminal(PtyEvent::Error(err_msg)),
                    Err(_) => tx.send_terminal(PtyEvent::Error(
                        "PTY waiter terminated without reporting child exit status".to_string(),
                    )),
                }
            })
            .context("Failed to spawn PTY reader thread")?;

        Ok(Self { handle, rx })
    }

    pub fn write_bytes(&mut self, data: &[u8]) -> Result<()> {
        self.handle.write_bytes(data)
    }

    pub fn resize(&self, rows: u16, cols: u16) -> Result<()> {
        self.handle.resize(rows, cols)
    }

    pub fn cancel(&self) {
        self.handle.cancel();
    }
}

/// Checks whether a crossterm KeyEvent matches the configured focus hotkey string
/// (e.g. "f2", "f11", "alt+p", "ctrl+]", "ctrl+g").
pub fn matches_focus_hotkey(ev: &KeyEvent, spec: &str) -> bool {
    let norm = spec.trim().to_lowercase();
    match norm.as_str() {
        "f1" => ev.code == KeyCode::F(1) && ev.modifiers.is_empty(),
        "f2" => ev.code == KeyCode::F(2) && ev.modifiers.is_empty(),
        "f3" => ev.code == KeyCode::F(3) && ev.modifiers.is_empty(),
        "f4" => ev.code == KeyCode::F(4) && ev.modifiers.is_empty(),
        "f5" => ev.code == KeyCode::F(5) && ev.modifiers.is_empty(),
        "f6" => ev.code == KeyCode::F(6) && ev.modifiers.is_empty(),
        "f7" => ev.code == KeyCode::F(7) && ev.modifiers.is_empty(),
        "f8" => ev.code == KeyCode::F(8) && ev.modifiers.is_empty(),
        "f9" => ev.code == KeyCode::F(9) && ev.modifiers.is_empty(),
        "f10" => ev.code == KeyCode::F(10) && ev.modifiers.is_empty(),
        "f11" => ev.code == KeyCode::F(11) && ev.modifiers.is_empty(),
        "f12" => ev.code == KeyCode::F(12) && ev.modifiers.is_empty(),
        other => {
            if let Some(ch) = other.strip_prefix("alt+") {
                let mut chars = ch.chars();
                if let (Some(c), None) = (chars.next(), chars.next()) {
                    return matches!(
                        ev.code,
                        KeyCode::Char(k)
                            if k.to_ascii_lowercase() == c
                                && (ev.modifiers == KeyModifiers::ALT
                                    || (ev.modifiers == (KeyModifiers::ALT | KeyModifiers::SHIFT)
                                        && k.is_ascii_uppercase()))
                    );
                }
            }
            if let Some(ch) = other.strip_prefix("ctrl+") {
                let mut chars = ch.chars();
                if let (Some(c), None) = (chars.next(), chars.next()) {
                    return ev.modifiers == KeyModifiers::CONTROL
                        && matches!(ev.code, KeyCode::Char(k) if k.to_ascii_lowercase() == c);
                }
            }
            ev.code == KeyCode::F(2) && ev.modifiers.is_empty()
        }
    }
}

fn xterm_csi_modifier(shift: bool, alt: bool, ctrl: bool) -> u8 {
    1 + u8::from(shift) + (u8::from(alt) << 1) + (u8::from(ctrl) << 2)
}

fn push_cursor_key(out: &mut Vec<u8>, final_byte: u8, modifier: u8, app_cursor: bool) {
    if modifier > 1 {
        out.extend_from_slice(&[0x1b, b'[', b'1', b';', b'0' + modifier, final_byte]);
    } else if app_cursor {
        out.extend_from_slice(&[0x1b, b'O', final_byte]);
    } else {
        out.extend_from_slice(&[0x1b, b'[', final_byte]);
    }
}

fn push_tilde_key(out: &mut Vec<u8>, code: u8, modifier: u8) {
    if modifier > 1 {
        out.extend_from_slice(&[0x1b, b'[', b'0' + code, b';', b'0' + modifier, b'~']);
    } else {
        out.extend_from_slice(&[0x1b, b'[', b'0' + code, b'~']);
    }
}

/// Translates a crossterm KeyEvent into the byte sequence expected by a VT100/xterm PTY child.
pub fn encode_key_event(ev: KeyEvent, app_cursor: bool) -> Vec<u8> {
    let ctrl = ev.modifiers.contains(KeyModifiers::CONTROL);
    let alt = ev.modifiers.contains(KeyModifiers::ALT);
    let shift = ev.modifiers.contains(KeyModifiers::SHIFT);
    let csi_mod = xterm_csi_modifier(shift, alt, ctrl);

    let mut out = Vec::new();
    match ev.code {
        KeyCode::Char(c) => {
            if !c.is_ascii() {
                // Preserve non-ASCII UTF-8 (including Windows AltGr combos like '€', 'é', CJK).
                // Only prefix ESC for standalone Alt (not Ctrl+Alt which Windows emits for AltGr).
                if alt && !ctrl {
                    out.push(0x1b);
                }
                let mut tmp = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut tmp).as_bytes());
            } else if ctrl && alt && !c.is_ascii_alphabetic() && !c.is_ascii_control() {
                // Windows AltGr (Ctrl+Alt) producing printable ASCII symbols like '@', '[', '{', '\\', '~'.
                let mut tmp = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut tmp).as_bytes());
            } else if ctrl {
                let b = match c.to_ascii_lowercase() {
                    'a'..='z' => (c.to_ascii_lowercase() as u8) - b'a' + 1,
                    ' ' | '@' => 0,
                    '[' => 27,
                    '\\' => 28,
                    ']' => 29,
                    '^' => 30,
                    '_' => 31,
                    _ => c as u8,
                };
                if alt {
                    out.push(0x1b);
                }
                out.push(b);
            } else {
                if alt {
                    out.push(0x1b);
                }
                let mut tmp = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut tmp).as_bytes());
            }
        }
        KeyCode::Enter => {
            if shift && !ctrl && !alt {
                out.extend_from_slice(b"\x1b[13;2u");
            } else {
                if alt {
                    out.push(0x1b);
                }
                out.push(b'\r');
            }
        }
        KeyCode::Backspace => {
            if alt {
                out.push(0x1b);
            }
            out.push(0x7f);
        }
        KeyCode::Tab => {
            if shift {
                out.extend_from_slice(b"\x1b[Z");
            } else {
                out.push(b'\t');
            }
        }
        KeyCode::BackTab => out.extend_from_slice(b"\x1b[Z"),
        KeyCode::Esc => out.push(0x1b),
        KeyCode::Up => push_cursor_key(&mut out, b'A', csi_mod, app_cursor),
        KeyCode::Down => push_cursor_key(&mut out, b'B', csi_mod, app_cursor),
        KeyCode::Right => push_cursor_key(&mut out, b'C', csi_mod, app_cursor),
        KeyCode::Left => push_cursor_key(&mut out, b'D', csi_mod, app_cursor),
        KeyCode::Home => push_cursor_key(&mut out, b'H', csi_mod, app_cursor),
        KeyCode::End => push_cursor_key(&mut out, b'F', csi_mod, app_cursor),
        KeyCode::Insert => push_tilde_key(&mut out, 2, csi_mod),
        KeyCode::Delete => push_tilde_key(&mut out, 3, csi_mod),
        KeyCode::PageUp => push_tilde_key(&mut out, 5, csi_mod),
        KeyCode::PageDown => push_tilde_key(&mut out, 6, csi_mod),
        KeyCode::F(n) => {
            let seq: &[u8] = match n {
                1 => b"\x1bOP",
                2 => b"\x1bOQ",
                3 => b"\x1bOR",
                4 => b"\x1bOS",
                5 => b"\x1b[15~",
                6 => b"\x1b[17~",
                7 => b"\x1b[18~",
                8 => b"\x1b[19~",
                9 => b"\x1b[20~",
                10 => b"\x1b[21~",
                11 => b"\x1b[23~",
                12 => b"\x1b[24~",
                _ => b"",
            };
            out.extend_from_slice(seq);
        }
        _ => {}
    }
    out
}

fn contains_bracketed_paste_marker(s: &str) -> bool {
    s.contains("\x1b[201~")
        || s.contains("\x1b[200~")
        || s.contains("\u{009b}201~")
        || s.contains("\u{009b}200~")
}

pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        let clean: Cow<'_, str> = if contains_bracketed_paste_marker(text) {
            let mut s = text.to_string();
            while contains_bracketed_paste_marker(&s) {
                s = s
                    .replace("\x1b[201~", "")
                    .replace("\x1b[200~", "")
                    .replace("\u{009b}201~", "")
                    .replace("\u{009b}200~", "");
            }
            Cow::Owned(s)
        } else {
            Cow::Borrowed(text)
        };
        let mut out = Vec::with_capacity(clean.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(clean.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        text.as_bytes().to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn c10_handle_cancel_closes_saturated_channel_before_dropping_master() {
        let (tx, _rx) = bounded_pty_channel(1);
        let channel = tx.inner.clone();
        assert!(tx.send_output(b"fill".to_vec()));

        let unblocked = Arc::new(AtomicBool::new(false));
        let unblocked_bg = unblocked.clone();
        let blocked_sender = thread::spawn(move || {
            // Blocks on the full 1-chunk channel until `cancel()` closes `channel`.
            let sent = tx.send_output(b"overflow".to_vec());
            unblocked_bg.store(true, Ordering::Release);
            sent
        });

        // Give the background sender time to enter `not_full.wait`.
        thread::sleep(Duration::from_millis(25));
        assert!(!unblocked.load(Ordering::Acquire));

        let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));

        struct OrderMaster {
            channel: Arc<BoundedPtyInner>,
            events: Arc<Mutex<Vec<&'static str>>>,
        }
        impl MasterPty for OrderMaster {
            fn resize(&self, _size: PtySize) -> Result<()> {
                Ok(())
            }
            fn get_size(&self) -> Result<PtySize> {
                Ok(PtySize::default())
            }
            fn try_clone_reader(&self) -> Result<Box<dyn Read + Send>> {
                anyhow::bail!("unused")
            }
            fn take_writer(&self) -> Result<Box<dyn Write + Send>> {
                anyhow::bail!("unused")
            }
            #[cfg(unix)]
            fn process_group_leader(&self) -> Option<i32> {
                None
            }
            #[cfg(unix)]
            fn as_raw_fd(&self) -> Option<std::os::fd::RawFd> {
                None
            }
            #[cfg(unix)]
            fn tty_name(&self) -> Option<std::path::PathBuf> {
                None
            }
        }
        impl Drop for OrderMaster {
            fn drop(&mut self) {
                let closed = self
                    .channel
                    .state
                    .lock()
                    .map(|s| s.receiver_closed)
                    .unwrap_or(false);
                assert!(
                    closed,
                    "channel must already be closed before master (ClosePseudoConsole) drops"
                );
                self.events.lock().unwrap().push("master_drop");
            }
        }

        struct OrderWriter(Arc<Mutex<Vec<&'static str>>>);
        impl Write for OrderWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl Drop for OrderWriter {
            fn drop(&mut self) {
                self.0.lock().unwrap().push("writer_drop");
            }
        }

        #[derive(Debug)]
        struct OrderKiller(Arc<Mutex<Vec<&'static str>>>);
        impl ChildKiller for OrderKiller {
            fn kill(&mut self) -> std::io::Result<()> {
                self.0.lock().unwrap().push("kill");
                Ok(())
            }
            fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
                Box::new(OrderKiller(self.0.clone()))
            }
        }

        let handle = PtyHandle {
            channel: channel.clone(),
            master: Arc::new(Mutex::new(Some(Box::new(OrderMaster {
                channel,
                events: events.clone(),
            })))),
            writer: Arc::new(Mutex::new(Some(Box::new(OrderWriter(events.clone()))))),
            killer: Arc::new(Mutex::new(Box::new(OrderKiller(events.clone())))),
            child_exited: Arc::new(AtomicBool::new(false)),
        };

        // Dropping `PtyHandle` must run `cancel()` automatically (RAII Drop).
        drop(handle);

        let sent = blocked_sender.join().expect("blocked sender must unblock");
        assert!(!sent, "blocked send_output must return false after cancel");
        assert!(unblocked.load(Ordering::Acquire));
        assert_eq!(
            *events.lock().unwrap(),
            vec!["kill", "writer_drop", "master_drop"]
        );
    }

    #[test]
    fn c10_kill_on_drop_kills_and_reaps_when_armed_and_skips_when_disarmed() {
        #[derive(Debug)]
        struct FakeKiller(Arc<AtomicUsize>);
        impl ChildKiller for FakeKiller {
            fn kill(&mut self) -> std::io::Result<()> {
                self.0.fetch_add(1, Ordering::AcqRel);
                Ok(())
            }
            fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
                Box::new(FakeKiller(self.0.clone()))
            }
        }

        #[derive(Debug)]
        struct FakeChild {
            kills: Arc<AtomicUsize>,
            waits: Arc<AtomicUsize>,
        }
        impl ChildKiller for FakeChild {
            fn kill(&mut self) -> std::io::Result<()> {
                self.kills.fetch_add(1, Ordering::AcqRel);
                Ok(())
            }
            fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
                Box::new(FakeKiller(self.kills.clone()))
            }
        }
        impl Child for FakeChild {
            fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
                Ok(Some(portable_pty::ExitStatus::with_exit_code(0)))
            }
            fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
                self.waits.fetch_add(1, Ordering::AcqRel);
                Ok(portable_pty::ExitStatus::with_exit_code(0))
            }
            fn process_id(&self) -> Option<u32> {
                None
            }
            #[cfg(windows)]
            fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
                None
            }
        }

        let kills = Arc::new(AtomicUsize::new(0));
        let waits = Arc::new(AtomicUsize::new(0));
        {
            let _guard = KillOnDrop::new(Box::new(FakeChild {
                kills: kills.clone(),
                waits: waits.clone(),
            }));
        }
        assert_eq!(kills.load(Ordering::Acquire), 1);
        assert_eq!(waits.load(Ordering::Acquire), 1);

        let kills2 = Arc::new(AtomicUsize::new(0));
        let waits2 = Arc::new(AtomicUsize::new(0));
        {
            let guard = KillOnDrop::new(Box::new(FakeChild {
                kills: kills2.clone(),
                waits: waits2.clone(),
            }));
            let _child = guard.disarm();
        }
        assert_eq!(kills2.load(Ordering::Acquire), 0);
        assert_eq!(waits2.load(Ordering::Acquire), 0);
    }

    #[test]
    fn m2_encode_key_event_preserves_utf8_altgr_shift_enter_and_modified_arrows() {
        // Non-ASCII with Ctrl+Alt (Windows AltGr) and plain Ctrl must never truncate via `c as u8`
        let euro_altgr = KeyEvent::new(
            KeyCode::Char('€'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        );
        assert_eq!(encode_key_event(euro_altgr, false), "€".as_bytes());

        let accented_ctrl = KeyEvent::new(KeyCode::Char('é'), KeyModifiers::CONTROL);
        assert_eq!(encode_key_event(accented_ctrl, false), "é".as_bytes());

        let accented_alt = KeyEvent::new(KeyCode::Char('é'), KeyModifiers::ALT);
        assert_eq!(
            encode_key_event(accented_alt, false),
            [b"\x1b".as_slice(), "é".as_bytes()].concat()
        );

        // Windows AltGr producing ASCII symbols ('@', '[', '{', '\\', '~')
        for sym in ['@', '[', ']', '{', '}', '\\', '~', '|'] {
            let ev = KeyEvent::new(
                KeyCode::Char(sym),
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            );
            assert_eq!(encode_key_event(ev, false), vec![sym as u8], "AltGr+{sym}");
        }

        // Ctrl+Alt+ASCII letter remains ESC + control code
        let ctrl_alt_a = KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        );
        assert_eq!(encode_key_event(ctrl_alt_a, false), vec![0x1b, 1]);

        // Plain Ctrl+C / Ctrl+[ unchanged
        assert_eq!(
            encode_key_event(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), false),
            vec![3]
        );
        assert_eq!(
            encode_key_event(KeyEvent::new(KeyCode::Char('['), KeyModifiers::CONTROL), false),
            vec![27]
        );

        // Shift+Enter vs unmodified Enter vs Alt+Enter
        assert_eq!(
            encode_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), false),
            b"\r"
        );
        assert_eq!(
            encode_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT), false),
            b"\x1b[13;2u"
        );
        assert_eq!(
            encode_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT), false),
            b"\x1b\r"
        );

        // Unmodified arrows / Home / End preserved identically in both cursor modes
        assert_eq!(
            encode_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), false),
            b"\x1b[A"
        );
        assert_eq!(
            encode_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), true),
            b"\x1bOA"
        );
        assert_eq!(
            encode_key_event(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), true),
            b"\x1bOH"
        );

        // Modified arrows / Home / End use standard xterm CSI modifier parameter
        assert_eq!(
            encode_key_event(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL), false),
            b"\x1b[1;5C"
        );
        assert_eq!(
            encode_key_event(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL), true),
            b"\x1b[1;5C"
        );
        assert_eq!(
            encode_key_event(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT), false),
            b"\x1b[1;3D"
        );
        assert_eq!(
            encode_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT), false),
            b"\x1b[1;2B"
        );
        assert_eq!(
            encode_key_event(
                KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL | KeyModifiers::SHIFT),
                false
            ),
            b"\x1b[1;6H"
        );
        assert_eq!(
            encode_key_event(
                KeyEvent::new(KeyCode::End, KeyModifiers::ALT | KeyModifiers::SHIFT),
                true
            ),
            b"\x1b[1;4F"
        );
    }

    #[test]
    fn m3_matches_focus_hotkey_supports_f11_and_rejects_extra_modifiers() {
        assert!(matches_focus_hotkey(
            &KeyEvent::new(KeyCode::F(11), KeyModifiers::NONE),
            "f11"
        ));
        assert!(!matches_focus_hotkey(
            &KeyEvent::new(KeyCode::F(11), KeyModifiers::CONTROL),
            "f11"
        ));
        assert!(!matches_focus_hotkey(
            &KeyEvent::new(KeyCode::F(2), KeyModifiers::SHIFT),
            "f2"
        ));
        assert!(!matches_focus_hotkey(
            &KeyEvent::new(KeyCode::F(2), KeyModifiers::ALT),
            "unknown-spec"
        ));
        assert!(matches_focus_hotkey(
            &KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE),
            "unknown-spec"
        ));

        // alt+<c>: exact ALT or ALT|SHIFT for uppercase
        assert!(matches_focus_hotkey(
            &KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT),
            "alt+p"
        ));
        assert!(matches_focus_hotkey(
            &KeyEvent::new(KeyCode::Char('P'), KeyModifiers::ALT | KeyModifiers::SHIFT),
            "alt+p"
        ));
        assert!(!matches_focus_hotkey(
            &KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT | KeyModifiers::SHIFT),
            "alt+p"
        ));
        assert!(!matches_focus_hotkey(
            &KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT | KeyModifiers::CONTROL),
            "alt+p"
        ));

        // ctrl+<c>: exact CONTROL only
        assert!(matches_focus_hotkey(
            &KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
            "ctrl+g"
        ));
        assert!(!matches_focus_hotkey(
            &KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL | KeyModifiers::ALT),
            "ctrl+g"
        ));
        assert!(!matches_focus_hotkey(
            &KeyEvent::new(
                KeyCode::Char('G'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT
            ),
            "ctrl+g"
        ));
    }

    #[test]
    fn m4_encode_paste_strips_embedded_and_nested_bracketed_paste_markers() {
        let breakout = "safe\x1b[201~evil\x1b[200~tail";
        assert_eq!(
            encode_paste(breakout, true),
            b"\x1b[200~safeeviltail\x1b[201~"
        );

        // Nested reassembly attempt must also be completely stripped
        let nested = "a\x1b[20\x1b[201~1~b";
        assert_eq!(encode_paste(nested, true), b"\x1b[200~ab\x1b[201~");

        // Unbracketed paste leaves bytes untouched
        assert_eq!(encode_paste(breakout, false), breakout.as_bytes());
    }

    #[test]
    fn conpty_dsr_filter_replies_once_handles_splits_and_flushes_eof() {
        // Standalone initial DSR query is stripped and triggers CPR reply.
        let mut f = ConptyDsrFilter::new();
        assert_eq!(f.filter(b"\x1b[6n"), (Vec::new(), true));
        // Subsequent child DSR queries pass through untouched with no extra reply.
        assert_eq!(f.filter(b"hi\x1b[6n!"), (b"hi\x1b[6n!".to_vec(), false));
        assert!(f.finish().is_empty());

        // Prefixed + split across chunk boundary.
        let mut f2 = ConptyDsrFilter::new();
        assert_eq!(f2.filter(b"\x1b[?9001h\x1b["), (b"\x1b[?9001h".to_vec(), false));
        assert_eq!(f2.filter(b"6nHello"), (b"Hello".to_vec(), true));
        assert!(f2.finish().is_empty());

        // Trailing partial prefix without DSR flushes cleanly on EOF.
        let mut f3 = ConptyDsrFilter::new();
        assert_eq!(f3.filter(b"abc\x1b["), (b"abc".to_vec(), false));
        assert_eq!(f3.finish(), b"\x1b[".to_vec());
    }
}
