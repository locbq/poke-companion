use poke_core::config::{AppConfig, AppPaths};
use poke_core::data::Pokedex;
use poke_core::db::Store;
use poke_core::game::{GameEngine, TaskSignalKind};
#[cfg(unix)]
use poke_core::pty::PtyEvent;
use poke_core::pty::emulator::TerminalEmulator;
use poke_core::pty::{EmbeddedPty, PTY_CHUNK_BYTES, PTY_QUEUE_CAPACITY, encode_paste};
use poke_core::signals::pty_detector::PtyTurnDetector;
use poke_core::signals::{SignalEvent, SignalSource};
use poke_core::ui::session::{
    PassthroughBudget, PassthroughControl, PassthroughControlQueue, PassthroughNotifier,
    RewardOutcome, RewardWorker, SESSION_DRAIN_BYTE_BUDGET, SESSION_DRAIN_TIME_BUDGET,
    drain_pty_into_emulator_budgeted, run_floating_passthrough_loop,
};
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// Self-invoked child driver so PTY integration tests run at native Rust speed with identical
/// behavior across Linux, macOS native PTY, and Windows ConPTY (no external shell quirks).
#[test]
fn pty_child_driver() {
    let Ok(mode) = std::env::var("POKE_PTY_CHILD_MODE") else {
        return;
    };

    match mode.as_str() {
        #[cfg(unix)]
        "write_before_read" => {
            use std::io::Read;
            crossterm::terminal::enable_raw_mode().unwrap();
            let mut out = io::stdout().lock();
            out.write_all(b"RAW_READY").unwrap();
            out.flush().unwrap();
            for _ in 0..256 {
                out.write_all(&[b'x'; 8192]).unwrap();
            }
            out.flush().unwrap();
            let mut input = vec![0; 2 * 1024 * 1024];
            io::stdin().read_exact(&mut input).unwrap();
            assert!(
                input
                    .iter()
                    .enumerate()
                    .all(|(i, b)| *b == b'a' + (i % 26) as u8)
            );
            std::process::exit(17);
        }
        "burst" => {
            let count: usize = std::env::var("POKE_PTY_LINES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(10_000);
            let exit_code: i32 = std::env::var("POKE_PTY_EXIT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(17);

            let stdout = io::stdout();
            let mut out = io::BufWriter::with_capacity(64 * 1024, stdout.lock());
            // 64 bytes per line (including '\n'): "L:00000000:0123456789abcdef0123456789abcdef0123456789abcdef01\n"
            let pad = "0123456789abcdef0123456789abcdef0123456789abcdef01";
            for i in 0..count {
                if writeln!(out, "L:{i:08}:{pad}").is_err() {
                    std::process::exit(0);
                }
            }
            let _ = writeln!(out, "\x1b[32mUTF8_OK:ピカチュウ\x1b[0m");
            let _ = writeln!(out, "POKE_FINAL_SENTINEL_17");
            let _ = out.flush();
            std::process::exit(exit_code);
        }
        "burst_interactive" => {
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = stop.clone();
            let mut flood = Some(thread::spawn(move || {
                let mut i = 0u64;
                let line = "FLOOD_PAYLOAD_0123456789abcdefghijklmnopqrstuvwxyz0123456789\n";
                while !stop_bg.load(Ordering::Relaxed) && i < 200_000 {
                    let mut out = io::stdout().lock();
                    if out.write_all(line.as_bytes()).is_err() {
                        break;
                    }
                    if i.is_multiple_of(128) {
                        let _ = out.flush();
                    }
                    i += 1;
                }
            }));

            let stdin = io::stdin();
            let mut reader = io::BufReader::new(stdin.lock());
            let mut line_buf = String::new();
            let mut exit_code = 0;
            while let Ok(n) = reader.read_line(&mut line_buf) {
                if n == 0 {
                    break;
                }
                let trimmed = line_buf.trim();
                if trimmed.contains("QUIT_NOW") {
                    stop.store(true, Ordering::Relaxed);
                    if let Some(h) = flood.take() {
                        let _ = h.join();
                    }
                    let mut out = io::stdout().lock();
                    let _ = writeln!(out, "INTERACTIVE_ACK_QUIT");
                    let _ = out.flush();
                    exit_code = 17;
                    break;
                } else if !trimmed.is_empty() {
                    let mut out = io::stdout().lock();
                    let _ = writeln!(out, "ECHO:{trimmed}");
                    let _ = out.flush();
                }
                line_buf.clear();
            }
            stop.store(true, Ordering::Relaxed);
            if let Some(h) = flood.take() {
                let _ = h.join();
            }
            std::process::exit(exit_code);
        }
        "infinite_flood" => {
            let stdout = io::stdout();
            let mut out = io::BufWriter::with_capacity(32 * 1024, stdout.lock());
            let mut i = 0u64;
            loop {
                if writeln!(
                    out,
                    "INF:{i:08}:0123456789abcdef0123456789abcdef0123456789abcdef"
                )
                .is_err()
                {
                    std::process::exit(0);
                }
                if i.is_multiple_of(256) && out.flush().is_err() {
                    std::process::exit(0);
                }
                i += 1;
            }
        }
        _ => {}
    }
}

fn spawn_child_driver(
    mode: &str,
    extra_env: &[(&str, &str)],
    cwd: &Path,
) -> EmbeddedPty {
    let exe = std::env::current_exe().unwrap();
    let exe_str = exe.display().to_string();
    let args = vec![
        "--exact".to_string(),
        "pty_child_driver".to_string(),
        "--nocapture".to_string(),
    ];
    let mut env_pairs = Vec::with_capacity(extra_env.len() + 1);
    env_pairs.push(("POKE_PTY_CHILD_MODE", mode));
    env_pairs.extend_from_slice(extra_env);

    EmbeddedPty::spawn_with_options(
        &exe_str,
        &args,
        cwd,
        "test",
        24,
        100,
        PTY_QUEUE_CAPACITY,
        &env_pairs,
    )
    .unwrap()
}

/// Deliberately slow sink that validates exact numbered line sequencing while applying real
/// backpressure to the PTY output queue.
struct SlowValidatingSink {
    sleep_per_write: Duration,
    writes: u64,
    total_bytes: u64,
    line_buf: Vec<u8>,
    expected_next_line: usize,
    lines_verified: usize,
    saw_utf8: bool,
    saw_sentinel: bool,
    strict_sequence: bool,
}

impl SlowValidatingSink {
    fn new(sleep_per_write: Duration, strict_sequence: bool) -> Self {
        Self {
            sleep_per_write,
            writes: 0,
            total_bytes: 0,
            line_buf: Vec::with_capacity(256),
            expected_next_line: 0,
            lines_verified: 0,
            saw_utf8: false,
            saw_sentinel: false,
            strict_sequence,
        }
    }

    fn process_line(&mut self, raw: &[u8]) {
        let s = String::from_utf8_lossy(raw);
        let clean = strip_ansi(&s);
        let trimmed = clean.trim_matches(['\r', '\n']);
        if let Some(rest) = trimmed.strip_prefix("L:")
            && rest.len() >= 8
            && let Ok(idx) = rest[..8].parse::<usize>()
        {
            if self.strict_sequence {
                assert_eq!(
                    idx, self.expected_next_line,
                    "out-of-order or dropped PTY line: got {idx}, expected {}",
                    self.expected_next_line
                );
                self.expected_next_line += 1;
            }
            self.lines_verified += 1;
        }
        if trimmed.contains("UTF8_OK:ピカチュウ") {
            self.saw_utf8 = true;
        }
        if trimmed.contains("POKE_FINAL_SENTINEL_17") {
            self.saw_sentinel = true;
        }
    }
}

impl Write for SlowValidatingSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writes += 1;
        self.total_bytes += buf.len() as u64;
        for &b in buf {
            self.line_buf.push(b);
            if b == b'\n' {
                let line = std::mem::take(&mut self.line_buf);
                self.process_line(&line);
            }
        }
        if !self.sleep_per_write.is_zero() && self.writes.is_multiple_of(8) {
            thread::sleep(self.sleep_per_write);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' {
                            break;
                        }
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

struct FailingSink {
    fail_after_bytes: usize,
    written: usize,
}

impl Write for FailingSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.written >= self.fail_after_bytes {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "simulated early sink close",
            ));
        }
        self.written += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn issue_8_bounded_pty_large_burst_slow_sink_preserves_sequence_sentinel_and_exit_17() {
    let tmp = TempDir::new().unwrap();

    // Emit 100 MiB of 64-byte numbered lines on Unix native PTY (1,638,400 lines ≈ 104.8 MB).
    // On Windows ConPTY, virtual console screen-diffing runs ~5-10 MiB/s, so emit 4 MiB
    // (65,536 lines, still 8x the 512 KiB bounded queue) to exercise full ConPTY backpressure
    // and trailing-output drain without exceeding CI timeouts.
    #[cfg(not(target_os = "windows"))]
    let (line_count, strict_seq, slow_delay) = (1_670_000usize, true, Duration::from_micros(150));
    #[cfg(target_os = "windows")]
    let (line_count, strict_seq, slow_delay) = (65_536usize, false, Duration::from_millis(1));

    let line_count_str = line_count.to_string();
    let (mut pty, pty_rx) = spawn_child_driver(
        "burst",
        &[("POKE_PTY_LINES", &line_count_str), ("POKE_PTY_EXIT", "17")],
        tmp.path(),
    )
    .split();

    let notifier = PassthroughNotifier::new();
    let control = PassthroughControlQueue::new(notifier.clone());
    let mut detector = PtyTurnDetector::new("test", 10);
    let mut sink = SlowValidatingSink::new(slow_delay, strict_seq);

    let started = Instant::now();
    let (exit_code, stats) = run_floating_passthrough_loop(
        &mut pty,
        &pty_rx,
        &control,
        &notifier,
        &mut sink,
        &mut detector,
        None,
        PassthroughBudget::default(),
        || None,
        |_| {},
    )
    .unwrap();
    let elapsed = started.elapsed();

    assert_eq!(exit_code, 17, "must preserve real child exit code 17");
    assert!(!stats.cancelled);
    assert!(!stats.sink_closed);
    assert!(
        stats.peak_pty_queue_chunks <= PTY_QUEUE_CAPACITY,
        "queue exceeded bounded chunk limit: {} > {}",
        stats.peak_pty_queue_chunks,
        PTY_QUEUE_CAPACITY
    );
    assert!(
        stats.peak_pty_queue_bytes <= PTY_QUEUE_CAPACITY * PTY_CHUNK_BYTES,
        "queue exceeded bounded byte limit: {} > {}",
        stats.peak_pty_queue_bytes,
        PTY_QUEUE_CAPACITY * PTY_CHUNK_BYTES
    );
    assert!(
        sink.saw_sentinel,
        "final sentinel must arrive completely before exit (even on Windows ConPTY)"
    );
    if strict_seq {
        assert_eq!(
            sink.lines_verified, line_count,
            "every numbered line in the 100 MiB burst must arrive in exact order with zero drops"
        );
        assert!(sink.saw_utf8, "UTF-8 + ANSI line must arrive intact");
        assert!(
            stats.output_bytes >= 100 * 1024 * 1024,
            "expected >= 100 MiB streamed, got {} bytes",
            stats.output_bytes
        );
    } else {
        assert!(
            sink.lines_verified > 0,
            "expected numbered lines delivered through Windows ConPTY"
        );
    }

    let mb_per_sec = (stats.output_bytes as f64 / (1024.0 * 1024.0)) / elapsed.as_secs_f64().max(0.001);
    eprintln!(
        "issue_8 burst telemetry: bytes={}, peak_chunks={}/{}, peak_bytes={}, flushes={}, throughput={:.1} MiB/s",
        stats.output_bytes,
        stats.peak_pty_queue_chunks,
        PTY_QUEUE_CAPACITY,
        stats.peak_pty_queue_bytes,
        stats.flush_count,
        mb_per_sec
    );
}

#[test]
fn issue_8_streaming_input_resize_cancel_early_sink_close_split_mode_and_off_hot_path_rewards() {
    let tmp = TempDir::new().unwrap();

    // 1. Floating pass-through under heavy burst: priority input, bracketed paste & resize stay responsive
    {
        let (mut pty, pty_rx) = spawn_child_driver("burst_interactive", &[], tmp.path()).split();
        let notifier = PassthroughNotifier::new();
        let control = PassthroughControlQueue::new(notifier.clone());
        let mut detector = PtyTurnDetector::new("test", 10);

        let ctrl_sender = control.clone();
        let feeder = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            assert!(ctrl_sender.push(PassthroughControl::Resize {
                rows: 32,
                cols: 120
            }));
            for i in 0..8 {
                thread::sleep(Duration::from_millis(12));
                let payload = if i == 3 {
                    let mut p = encode_paste("PASTE_UNIT", true);
                    p.push(b'\r');
                    p
                } else {
                    format!("PING_{i}\r").into_bytes()
                };
                assert!(ctrl_sender.push(PassthroughControl::Stdin(payload)));
            }
            thread::sleep(Duration::from_millis(30));
            assert!(ctrl_sender.push(PassthroughControl::Stdin(b"QUIT_NOW\r".to_vec())));
        });

        let mut sink = SlowValidatingSink::new(Duration::from_millis(1), false);
        let (code, stats) = run_floating_passthrough_loop(
            &mut pty,
            &pty_rx,
            &control,
            &notifier,
            &mut sink,
            &mut detector,
            None,
            PassthroughBudget::default(),
            || None,
            |_| {},
        )
        .unwrap();
        let _ = feeder.join();

        assert_eq!(code, 17);
        assert!(stats.peak_pty_queue_chunks <= PTY_QUEUE_CAPACITY);
        assert!(stats.control_events_handled >= 10);
        assert!(!stats.input_latencies_us.is_empty());

        let mut lats = stats.input_latencies_us.clone();
        lats.sort_unstable();
        let p95 = lats[((lats.len() as f64) * 0.95) as usize % lats.len()];
        assert!(
            p95 < 250_000,
            "priority input/resize p95 latency was starved during burst: {p95}us"
        );
    }

    // 2. Cancellation during infinite flood unblocks reader & exits promptly
    {
        let (mut pty, pty_rx) = spawn_child_driver("infinite_flood", &[], tmp.path()).split();
        let notifier = PassthroughNotifier::new();
        let control = PassthroughControlQueue::new(notifier.clone());
        let mut detector = PtyTurnDetector::new("test", 10);

        let ctrl_cancel = control.clone();
        let canceler = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            ctrl_cancel.push(PassthroughControl::Cancel);
        });

        let mut sink = SlowValidatingSink::new(Duration::from_millis(2), false);
        let t0 = Instant::now();
        let (_, stats) = run_floating_passthrough_loop(
            &mut pty,
            &pty_rx,
            &control,
            &notifier,
            &mut sink,
            &mut detector,
            None,
            PassthroughBudget::default(),
            || None,
            |_| {},
        )
        .unwrap();
        let _ = canceler.join();

        assert!(stats.cancelled);
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "cancellation hung while output queue was saturated"
        );
        assert!(stats.peak_pty_queue_chunks <= PTY_QUEUE_CAPACITY);
    }

    // 3. Early sink close (BrokenPipe) closes receiver, unblocks reader, and terminates cleanly
    {
        let (mut pty, pty_rx) = spawn_child_driver("infinite_flood", &[], tmp.path()).split();
        let notifier = PassthroughNotifier::new();
        let control = PassthroughControlQueue::new(notifier.clone());
        let mut detector = PtyTurnDetector::new("test", 10);
        let mut sink = FailingSink {
            fail_after_bytes: 32 * 1024,
            written: 0,
        };

        let t0 = Instant::now();
        let (_, stats) = run_floating_passthrough_loop(
            &mut pty,
            &pty_rx,
            &control,
            &notifier,
            &mut sink,
            &mut detector,
            None,
            PassthroughBudget::default(),
            || None,
            |_| {},
        )
        .unwrap();

        assert!(stats.sink_closed);
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "early sink close hung while output queue was saturated"
        );
    }

    // 4. Split-mode budgeted emulator drain + mid-stream resize + input + cancellation
    {
        let mut pty = spawn_child_driver("infinite_flood", &[], tmp.path());
        let mut emu = TerminalEmulator::new(24, 100);
        let mut detector = PtyTurnDetector::new("test", 10);

        let mut saw_budget_hit = false;
        let mut total_drained = 0usize;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && total_drained < 512 * 1024 {
            let drain = drain_pty_into_emulator_budgeted(
                &pty.rx,
                &mut emu,
                &mut detector,
                None,
                SESSION_DRAIN_BYTE_BUDGET,
                SESSION_DRAIN_TIME_BUDGET,
            )
            .unwrap();
            total_drained += drain.bytes_drained;
            if drain.hit_budget {
                saw_budget_hit = true;
                // Exercise resize and input immediately between budgeted drain slices!
                emu.resize(30, 110);
                let _ = pty.resize(30, 110);
                let _ = pty.write_bytes(b"hello");
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }

        assert!(
            total_drained > 0 || saw_budget_hit,
            "expected split emulator to drain live PTY burst"
        );
        assert!(pty.rx.metrics().peak_chunks <= PTY_QUEUE_CAPACITY);
        pty.cancel();
    }

    // 5. Off-hot-path RewardWorker persists rewards on its own Store connection and surfaces errors
    {
        let paths = AppPaths {
            config_dir: tmp.path().join("cfg"),
            data_dir: tmp.path().join("data"),
            runtime_dir: tmp.path().join("run"),
            packs_dir: tmp.path().join("data").join("packs"),
            config_file: tmp.path().join("cfg").join("config.toml"),
            db_file: tmp.path().join("data").join("save.db"),
        };
        paths.ensure_dirs().unwrap();
        let cfg = AppConfig::default();
        let dex = Pokedex::load(&[1]).unwrap();
        let mut store = Store::open(&paths.db_file, &cfg.trainer_name).unwrap();
        GameEngine::choose_starter(&mut store, &dex, 25, None, cfg.gameplay.shiny_odds_denom)
            .unwrap();

        let mut worker = RewardWorker::spawn(
            paths.clone(),
            dex.clone(),
            cfg.clone(),
            "claude".to_string(),
            false,
        );
        assert!(worker.enqueue(SignalEvent {
            provider: "claude".to_string(),
            kind: TaskSignalKind::AiTurn,
            summary: "Completed burst test turn".to_string(),
            source: SignalSource::Pty,
            event_key: Some("issue8-reward-test-1".to_string()),
            session_key: Some("sess-1".to_string()),
            task_update: None,
        }));
        worker.shutdown(true);

        let outcome = worker.try_recv_outcome();
        assert!(
            matches!(outcome, Some(RewardOutcome::Awarded { ref res, .. }) if res.exp_gained > 0),
            "RewardWorker must persist award off the pass-through thread"
        );
        let snap = store.load_snapshot().unwrap();
        assert_eq!(snap.profile.total_tasks, 1);

        // Explicit error surfacing when DB path cannot be opened (directory instead of file)
        let bad_paths = AppPaths {
            db_file: tmp.path().join("cfg"),
            ..paths
        };
        let mut bad_worker = RewardWorker::spawn(
            bad_paths,
            dex,
            cfg,
            "claude".to_string(),
            false,
        );
        bad_worker.shutdown(true);
        assert!(
            matches!(bad_worker.try_recv_outcome(), Some(RewardOutcome::Error(_))),
            "RewardWorker must explicitly surface DB errors"
        );
    }
}

#[cfg(unix)]
#[test]
fn audit_multi_megabyte_paste_while_child_fills_output() {
    let tmp = TempDir::new().unwrap();
    let (mut pty, rx) = spawn_child_driver("write_before_read", &[], tmp.path()).split();
    let notifier = PassthroughNotifier::new();
    let queue = PassthroughControlQueue::new(notifier.clone());
    let producer = queue.clone();
    let (done, stop) = std::sync::mpsc::channel();
    let watchdog = queue.clone();
    let timer = thread::spawn(move || {
        if stop.recv_timeout(Duration::from_secs(20)).is_err() {
            watchdog.push(PassthroughControl::Cancel);
        }
    });
    let mut started = false;
    let mut sink = Vec::new();
    let mut detector = PtyTurnDetector::new("test", 10);
    let mut prefix = Vec::new();
    while !prefix.windows(9).any(|v| v == b"RAW_READY") {
        match rx.try_recv() {
            Ok(PtyEvent::Output(bytes)) => prefix.extend(bytes),
            Ok(_) => panic!("child failed to enter raw mode"),
            Err(_) => {
                assert!(!queue.is_closed());
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
    let paste = thread::spawn(move || {
        let data = (0..2 * 1024 * 1024)
            .map(|i| b'a' + (i % 26) as u8)
            .collect();
        producer.push(PassthroughControl::Stdin(data))
    });
    let (code, stats) = run_floating_passthrough_loop(
        &mut pty,
        &rx,
        &queue,
        &notifier,
        &mut sink,
        &mut detector,
        None,
        PassthroughBudget::default(),
        || {
            if started {
                None
            } else {
                started = true;
                Some((31, 101))
            }
        },
        |_| {},
    )
    .unwrap();
    queue.close();
    done.send(()).unwrap();
    timer.join().unwrap();
    assert!(paste.join().unwrap());
    assert_eq!(code, 17);
    assert!(!stats.cancelled);
    assert!(sink.len() + prefix.len() >= 2 * 1024 * 1024);
}
