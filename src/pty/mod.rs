pub mod emulator;

use anyhow::{Context, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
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
        if let Ok(mut st) = self.inner.state.lock() {
            st.receiver_closed = true;
            st.queue.clear();
            st.queued_output_chunks = 0;
            st.queued_output_bytes = 0;
            self.inner.not_full.notify_all();
            self.inner.not_empty.notify_all();
        }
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

pub struct PtyHandle {
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    writer: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    killer: Arc<Mutex<Box<dyn ChildKiller + Send + Sync>>>,
}

impl PtyHandle {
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

    /// Terminates the wrapped child process and closes the PTY writer & master handles so
    /// background reader/waiter threads unblock immediately (including Windows ConPTY).
    pub fn cancel(&self) {
        if let Ok(mut killer) = self.killer.lock() {
            let _ = killer.kill();
        }
        if let Ok(mut writer) = self.writer.lock() {
            let _ = writer.take();
        }
        if let Ok(mut master) = self.master.lock() {
            let _ = master.take();
        }
    }
}

pub struct EmbeddedPty {
    handle: PtyHandle,
    pub rx: PtyReceiver,
}

impl EmbeddedPty {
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

        let mut child = pair
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("Failed to spawn '{program}' inside PTY"))?;
        drop(pair.slave);

        let killer = Arc::new(Mutex::new(child.clone_killer()));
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
        let (wait_tx, wait_rx) = mpsc::sync_channel::<Result<i32, String>>(1);

        // Waiter thread: reaps child and records its exact exit code (or explicit wait error).
        // On Windows ConPTY, once the child exits, explicitly drop writer + master so
        // ClosePseudoConsole flushes all remaining console output and delivers EOF cleanly
        // to the reader without an arbitrary timeout that truncates slow consumers.
        let master_for_waiter = master_arc.clone();
        let writer_for_waiter = writer_arc.clone();
        thread::Builder::new()
            .name("poke-pty-waiter".to_string())
            .spawn(move || {
                let wait_res = child
                    .wait()
                    .map(|st| st.exit_code() as i32)
                    .map_err(|e| format!("Failed waiting for PTY child: {e}"));
                let _ = wait_tx.send(wait_res);
                #[cfg(target_os = "windows")]
                {
                    if let Ok(mut w) = writer_for_waiter.lock() {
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

        // Reader thread: reads bounded 8 KiB chunks with direct backpressure until true EOF,
        // then coordinates with the waiter thread so every output byte is delivered strictly
        // before Exited(code) or Error(msg).
        let killer_for_reader = killer.clone();
        thread::Builder::new()
            .name("poke-pty-reader".to_string())
            .spawn(move || {
                let mut buf = [0u8; PTY_CHUNK_BYTES];
                let mut reader_err: Option<String> = None;
                let mut consumer_closed = false;

                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if !tx.send_output(buf[..n].to_vec()) {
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

                // Drop reader fd/handle BEFORE waiting so ConPTY/pipe writers see closed read end on cancel.
                drop(reader);

                if consumer_closed {
                    if let Ok(mut k) = killer_for_reader.lock() {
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

        Ok(Self {
            handle: PtyHandle {
                master: master_arc,
                writer: writer_arc,
                killer,
            },
            rx,
        })
    }

    pub fn write_bytes(&mut self, data: &[u8]) -> Result<()> {
        self.handle.write_bytes(data)
    }

    pub fn resize(&self, rows: u16, cols: u16) -> Result<()> {
        self.handle.resize(rows, cols)
    }

    pub fn cancel(&self) {
        self.rx.close();
        self.handle.cancel();
    }
}

/// Checks whether a crossterm KeyEvent matches the configured focus hotkey string
/// (e.g. "f2", "f3", "alt+p", "ctrl+]", "ctrl+g").
pub fn matches_focus_hotkey(ev: &KeyEvent, spec: &str) -> bool {
    let norm = spec.trim().to_lowercase();
    match norm.as_str() {
        "f1" => ev.code == KeyCode::F(1),
        "f2" => ev.code == KeyCode::F(2),
        "f3" => ev.code == KeyCode::F(3),
        "f4" => ev.code == KeyCode::F(4),
        "f5" => ev.code == KeyCode::F(5),
        "f6" => ev.code == KeyCode::F(6),
        "f7" => ev.code == KeyCode::F(7),
        "f8" => ev.code == KeyCode::F(8),
        "f9" => ev.code == KeyCode::F(9),
        "f10" => ev.code == KeyCode::F(10),
        "f12" => ev.code == KeyCode::F(12),
        other => {
            if let Some(ch) = other.strip_prefix("alt+")
                && let Some(c) = ch.chars().next()
            {
                return ev.modifiers.contains(KeyModifiers::ALT)
                    && matches!(ev.code, KeyCode::Char(k) if k.to_ascii_lowercase() == c);
            }
            if let Some(ch) = other.strip_prefix("ctrl+")
                && let Some(c) = ch.chars().next()
            {
                return ev.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(ev.code, KeyCode::Char(k) if k.to_ascii_lowercase() == c);
            }
            ev.code == KeyCode::F(2)
        }
    }
}

/// Translates a crossterm KeyEvent into the byte sequence expected by a VT100/xterm PTY child.
pub fn encode_key_event(ev: KeyEvent, app_cursor: bool) -> Vec<u8> {
    let ctrl = ev.modifiers.contains(KeyModifiers::CONTROL);
    let alt = ev.modifiers.contains(KeyModifiers::ALT);
    let shift = ev.modifiers.contains(KeyModifiers::SHIFT);

    let mut out = Vec::new();
    match ev.code {
        KeyCode::Char(c) => {
            if ctrl {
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
            if alt {
                out.push(0x1b);
            }
            out.push(b'\r');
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
        KeyCode::Up => out.extend_from_slice(if app_cursor { b"\x1bOA" } else { b"\x1b[A" }),
        KeyCode::Down => out.extend_from_slice(if app_cursor { b"\x1bOB" } else { b"\x1b[B" }),
        KeyCode::Right => out.extend_from_slice(if app_cursor { b"\x1bOC" } else { b"\x1b[C" }),
        KeyCode::Left => out.extend_from_slice(if app_cursor { b"\x1bOD" } else { b"\x1b[D" }),
        KeyCode::Home => out.extend_from_slice(if app_cursor { b"\x1bOH" } else { b"\x1b[H" }),
        KeyCode::End => out.extend_from_slice(if app_cursor { b"\x1bOF" } else { b"\x1b[F" }),
        KeyCode::Insert => out.extend_from_slice(b"\x1b[2~"),
        KeyCode::Delete => out.extend_from_slice(b"\x1b[3~"),
        KeyCode::PageUp => out.extend_from_slice(b"\x1b[5~"),
        KeyCode::PageDown => out.extend_from_slice(b"\x1b[6~"),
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

pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        let mut out = Vec::with_capacity(text.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(text.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        text.as_bytes().to_vec()
    }
}
