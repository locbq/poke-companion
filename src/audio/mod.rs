use crate::config::AudioConfig;
use std::sync::OnceLock;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(any(
    test,
    not(any(target_os = "windows", all(target_os = "macos", feature = "desktop")))
))]
use std::fs;
#[cfg(any(
    test,
    not(any(target_os = "windows", all(target_os = "macos", feature = "desktop")))
))]
use std::io::{self, Write};
#[cfg(any(
    test,
    not(any(target_os = "windows", all(target_os = "macos", feature = "desktop")))
))]
use std::path::{Path, PathBuf};
#[cfg(any(
    all(test, unix),
    target_os = "linux",
    all(target_os = "macos", not(feature = "desktop"))
))]
use std::process::{Command, Stdio};
#[cfg(any(
    test,
    not(any(target_os = "windows", all(target_os = "macos", feature = "desktop")))
))]
use std::sync::atomic::{AtomicU64, Ordering};

const AUDIO_QUEUE_CAPACITY: usize = 4;

#[cfg(any(
    test,
    not(any(target_os = "windows", all(target_os = "macos", feature = "desktop")))
))]
const VOLUME_BUCKETS: u8 = 20;

#[cfg(any(
    test,
    not(any(target_os = "windows", all(target_os = "macos", feature = "desktop")))
))]
static SFX_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SfxKind {
    LevelUp,
    Evolution,
    Catch,
    Encounter,
}

impl SfxKind {
    #[cfg(any(
        test,
        not(any(target_os = "windows", all(target_os = "macos", feature = "desktop")))
    ))]
    fn tag(self) -> &'static str {
        match self {
            Self::LevelUp => "levelup",
            Self::Evolution => "evolution",
            Self::Catch => "catch",
            Self::Encounter => "encounter",
        }
    }

    /// Sequence of `(frequency_hz, duration_ms)` 8-bit square-wave notes.
    fn melody(self) -> &'static [(f32, u32)] {
        match self {
            Self::LevelUp => &[
                (523.25, 80),
                (659.25, 80),
                (783.99, 80),
                (1046.50, 210),
            ],
            Self::Evolution => &[
                (392.00, 90),
                (493.88, 90),
                (587.33, 90),
                (783.99, 130),
                (739.99, 80),
                (783.99, 90),
                (987.77, 110),
                (1174.66, 260),
            ],
            Self::Catch => &[
                (659.25, 90),
                (783.99, 90),
                (987.77, 90),
                (1318.51, 240),
            ],
            Self::Encounter => &[(440.00, 65), (554.37, 65), (659.25, 110)],
        }
    }
}

enum AudioCmd {
    Play { kind: SfxKind, volume: f32 },
    Flush(SyncSender<()>),
}

struct AudioWorker {
    tx: OnceLock<Option<SyncSender<AudioCmd>>>,
}

impl AudioWorker {
    const fn new() -> Self {
        Self {
            tx: OnceLock::new(),
        }
    }

    fn enqueue_with<F>(&self, kind: SfxKind, volume: f32, play_fn: F) -> bool
    where
        F: Fn(SfxKind, f32) + Send + 'static,
    {
        let sender = self.tx.get_or_init(|| spawn_audio_worker_thread(play_fn));
        let Some(tx) = sender.as_ref() else {
            return false;
        };
        tx.try_send(AudioCmd::Play { kind, volume }).is_ok()
    }

    /// Waits up to `timeout` for all previously queued chimes to finish playing.
    /// Instant 0 ns no-op if no chime has ever been queued on this worker.
    fn flush(&self, timeout: Duration) {
        let Some(Some(tx)) = self.tx.get() else {
            return;
        };
        let deadline = Instant::now() + timeout;
        let (ack_tx, ack_rx) = mpsc::sync_channel::<()>(1);
        let mut cmd = AudioCmd::Flush(ack_tx);
        loop {
            match tx.try_send(cmd) {
                Ok(()) => break,
                Err(TrySendError::Full(returned)) => {
                    cmd = returned;
                    if Instant::now() >= deadline {
                        return;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(TrySendError::Disconnected(_)) => return,
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !remaining.is_zero() {
            let _ = ack_rx.recv_timeout(remaining);
        }
    }

    #[cfg(test)]
    fn is_initialized(&self) -> bool {
        self.tx.get().is_some()
    }
}

static AUDIO_WORKER: AudioWorker = AudioWorker::new();

fn spawn_audio_worker_thread<F>(play_fn: F) -> Option<SyncSender<AudioCmd>>
where
    F: Fn(SfxKind, f32) + Send + 'static,
{
    let (tx, rx) = mpsc::sync_channel::<AudioCmd>(AUDIO_QUEUE_CAPACITY);
    let spawned = thread::Builder::new()
        .name("poke-audio-worker".to_string())
        .spawn(move || {
            while let Ok(cmd) = rx.recv() {
                match cmd {
                    AudioCmd::Play { kind, volume } => play_fn(kind, volume),
                    AudioCmd::Flush(ack) => {
                        let _ = ack.try_send(());
                    }
                }
            }
        });
    match spawned {
        Ok(_) => Some(tx),
        Err(_) => None,
    }
}

pub fn play_sfx(cfg: &AudioConfig, kind: SfxKind) {
    if !cfg.enabled {
        return;
    }
    let volume = cfg.volume.clamp(0.0, 1.0);
    if volume <= 0.005 {
        return;
    }
    let _ = AUDIO_WORKER.enqueue_with(kind, volume, play_sfx_now);
}

/// Flushes any pending chimes on the bounded audio worker thread up to `timeout`.
/// Returns immediately with zero thread spawns if no SFX was ever queued.
pub fn flush_sfx(timeout: Duration) {
    AUDIO_WORKER.flush(timeout);
}

#[cfg(target_os = "windows")]
fn play_sfx_now(kind: SfxKind, volume: f32) {
    const SND_SYNC: u32 = 0x0000;
    const SND_NODEFAULT: u32 = 0x0002;
    const SND_MEMORY: u32 = 0x0004;

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn PlaySoundW(
            psz_sound: *const std::ffi::c_void,
            hmod: *mut std::ffi::c_void,
            fdw_sound: u32,
        ) -> i32;
    }

    let wav = synthesize_chiptune_wav(kind.melody(), volume);
    // SAFETY: `wav` remains alive and immutable throughout the synchronous `SND_SYNC | SND_MEMORY`
    // call, and `hmod` is null as required when passing an in-memory RIFF WAVE image.
    unsafe {
        let _ = PlaySoundW(
            wav.as_ptr().cast(),
            std::ptr::null_mut(),
            SND_MEMORY | SND_SYNC | SND_NODEFAULT,
        );
    }
}

#[cfg(all(target_os = "macos", feature = "desktop"))]
fn play_sfx_now(kind: SfxKind, volume: f32) {
    use objc2::AnyThread;
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::NSSound;
    use objc2_foundation::NSData;

    let wav = synthesize_chiptune_wav(kind.melody(), volume);
    autoreleasepool(|_| {
        let data = NSData::with_bytes(&wav);
        let Some(sound) = NSSound::initWithData(NSSound::alloc(), &data) else {
            return;
        };
        if !sound.play() {
            return;
        }
        let dur_secs = sound.duration();
        let max_wait = if dur_secs.is_finite() && dur_secs > 0.0 {
            Duration::from_secs_f64((dur_secs + 0.15).min(2.0))
        } else {
            Duration::from_secs(2)
        };
        let start = Instant::now();
        while sound.isPlaying() && start.elapsed() < max_wait {
            thread::sleep(Duration::from_millis(20));
        }
        if sound.isPlaying() {
            let _ = sound.stop();
        }
    });
}

#[cfg(not(any(target_os = "windows", all(target_os = "macos", feature = "desktop"))))]
fn play_sfx_now(kind: SfxKind, volume: f32) {
    let Ok(dir) = resolve_private_sfx_dir() else {
        return;
    };
    let Ok(path) = ensure_wav_file_in(&dir, kind, volume) else {
        return;
    };
    play_wav_file(&path);
}

#[cfg(any(
    test,
    not(any(target_os = "windows", all(target_os = "macos", feature = "desktop")))
))]
fn volume_bucket(volume: f32) -> u8 {
    let clamped = volume.clamp(0.0, 1.0);
    let step = (clamped * f32::from(VOLUME_BUCKETS)).round() as u8;
    step.clamp(1, VOLUME_BUCKETS)
}

#[cfg(any(
    test,
    not(any(target_os = "windows", all(target_os = "macos", feature = "desktop")))
))]
fn resolve_private_sfx_dir_from(
    runtime_dir: Option<PathBuf>,
    cache_dir: Option<PathBuf>,
    data_local_dir: Option<PathBuf>,
) -> io::Result<PathBuf> {
    if let Some(dir) = runtime_dir {
        return Ok(dir.join("sfx"));
    }
    if let Some(dir) = cache_dir {
        return Ok(dir.join("poke-cli").join("sfx"));
    }
    if let Some(dir) = data_local_dir {
        return Ok(dir.join("poke-cli").join("sfx"));
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "Unable to resolve a user-private audio cache directory",
    ))
}

#[cfg(not(any(target_os = "windows", all(target_os = "macos", feature = "desktop"))))]
fn resolve_private_sfx_dir() -> io::Result<PathBuf> {
    resolve_private_sfx_dir_from(
        crate::config::AppPaths::resolve().ok().map(|p| p.runtime_dir),
        dirs::cache_dir(),
        dirs::data_local_dir(),
    )
}

#[cfg(any(
    test,
    not(any(target_os = "windows", all(target_os = "macos", feature = "desktop")))
))]
fn ensure_private_sfx_dir(dir: &Path) -> io::Result<()> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Refusing non-directory or symlinked audio cache path",
            ));
        }
    } else {
        if let Some(parent) = dir.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(dir) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
        #[cfg(not(unix))]
        {
            fs::create_dir_all(dir)?;
        }
    }

    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Refusing non-directory or symlinked audio cache path",
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }

    Ok(())
}

#[cfg(any(
    test,
    not(any(target_os = "windows", all(target_os = "macos", feature = "desktop")))
))]
fn ensure_wav_file_in(dir: &Path, kind: SfxKind, volume: f32) -> io::Result<PathBuf> {
    ensure_private_sfx_dir(dir)?;

    let bucket = volume_bucket(volume);
    let quantized_volume = f32::from(bucket) / f32::from(VOLUME_BUCKETS);
    let file_name = format!("poke-sfx-{}-b{:02}.wav", kind.tag(), bucket);
    let path = dir.join(&file_name);

    if let Ok(meta) = fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Refusing symlinked audio cache file",
            ));
        }
        if meta.file_type().is_file() && meta.len() > 44 {
            return Ok(path);
        }
    }

    let wav = synthesize_chiptune_wav(kind.melody(), quantized_volume);
    let pid = std::process::id();

    let (mut file, tmp_path) = {
        let mut created = None;
        let mut last_err = None;
        for _ in 0..64 {
            let seq = SFX_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = dir.join(format!(".{file_name}.{pid}.{seq}.tmp"));
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&candidate) {
                Ok(f) => {
                    created = Some((f, candidate));
                    break;
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    last_err = Some(err);
                }
                Err(err) => return Err(err),
            }
        }
        match created {
            Some(pair) => pair,
            None => {
                return Err(last_err.unwrap_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "Exhausted unique temp WAV file attempts",
                    )
                }));
            }
        }
    };

    if let Err(err) = file.write_all(&wav) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    drop(file);

    if let Err(err) = fs::rename(&tmp_path, &path) {
        let _ = fs::remove_file(&tmp_path);
        if let Ok(meta) = fs::symlink_metadata(&path)
            && meta.file_type().is_file()
            && meta.len() > 44
        {
            return Ok(path);
        }
        return Err(err);
    }

    Ok(path)
}

#[cfg(any(test, target_os = "linux"))]
fn play_wav_with_candidates<F>(mut run_player: F) -> bool
where
    F: FnMut(&str, &[&str]) -> bool,
{
    if run_player("paplay", &[]) {
        return true;
    }
    run_player("aplay", &["-q"])
}

#[cfg(any(all(test, unix), target_os = "linux"))]
fn run_player_command(program: &str, args: &[&str], path: &Path) -> bool {
    Command::new(program)
        .args(args)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "linux")]
fn play_wav_file(path: &Path) {
    let _ = play_wav_with_candidates(|prog, args| run_player_command(prog, args, path));
}

#[cfg(all(target_os = "macos", not(feature = "desktop")))]
fn play_wav_file(path: &Path) {
    let _ = Command::new("afplay")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn play_wav_file(_path: &Path) {}

/// Perceptual quadratic gain curve tuned for raw square waves (whose high RMS energy
/// and odd harmonics sound much louder than sine waves at equal peak amplitude).
pub fn chiptune_peak_amplitude(volume: f32) -> f32 {
    let v = volume.clamp(0.0, 1.0);
    v * v * 5500.0
}

/// Pure-Rust 16-bit PCM mono 22050Hz 8-bit square-wave WAV synthesizer.
pub fn synthesize_chiptune_wav(notes: &[(f32, u32)], volume: f32) -> Vec<u8> {
    const SAMPLE_RATE: u32 = 22050;
    let mut samples: Vec<i16> = Vec::new();
    let amp = chiptune_peak_amplitude(volume);

    for &(freq, dur_ms) in notes {
        let count = (SAMPLE_RATE as u64 * dur_ms as u64 / 1000) as usize;
        let fade_samples = (count / 8).clamp(1, 180);
        for i in 0..count {
            let t = i as f32 / SAMPLE_RATE as f32;
            let wave = if (t * freq * std::f32::consts::TAU).sin() >= 0.0 {
                1.0
            } else {
                -1.0
            };
            let env = if i < fade_samples {
                i as f32 / fade_samples as f32
            } else if i + fade_samples > count {
                (count - i) as f32 / fade_samples as f32
            } else {
                1.0
            };
            samples.push((wave * env * amp) as i16);
        }
        let gap = (SAMPLE_RATE / 85) as usize;
        samples.extend(std::iter::repeat_n(0i16, gap));
    }

    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36 + data_bytes;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for s in samples {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    wav
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    #[test]
    fn resolve_private_sfx_dir_never_falls_back_to_tmp() {
        let rt = resolve_private_sfx_dir_from(
            Some(PathBuf::from("/home/red/.local/share/poke-cli/runtime")),
            Some(PathBuf::from("/home/red/.cache")),
            Some(PathBuf::from("/home/red/.local/share")),
        )
        .unwrap();
        assert_eq!(
            rt,
            PathBuf::from("/home/red/.local/share/poke-cli/runtime/sfx")
        );

        let cache = resolve_private_sfx_dir_from(
            None,
            Some(PathBuf::from("/home/red/.cache")),
            Some(PathBuf::from("/home/red/.local/share")),
        )
        .unwrap();
        assert_eq!(cache, PathBuf::from("/home/red/.cache/poke-cli/sfx"));

        let data = resolve_private_sfx_dir_from(
            None,
            None,
            Some(PathBuf::from("/home/red/.local/share")),
        )
        .unwrap();
        assert_eq!(data, PathBuf::from("/home/red/.local/share/poke-cli/sfx"));

        let err = resolve_private_sfx_dir_from(None, None, None).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn private_sfx_dir_enforces_0700_and_rejects_symlinks() {
        let tmp = TempDir::new().unwrap();
        let sfx_dir = tmp.path().join("runtime").join("sfx");

        ensure_private_sfx_dir(&sfx_dir).unwrap();
        assert!(sfx_dir.is_dir());

        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};

            let mode = fs::metadata(&sfx_dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "sfx cache dir must be owner-only 0o700");

            // Pre-existing directory with permissive mode is tightened back to 0o700.
            fs::set_permissions(&sfx_dir, fs::Permissions::from_mode(0o755)).unwrap();
            ensure_private_sfx_dir(&sfx_dir).unwrap();
            let tightened = fs::metadata(&sfx_dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(tightened, 0o700);

            // Symlinked cache directory must be rejected.
            let real_target = tmp.path().join("real_target");
            fs::create_dir_all(&real_target).unwrap();
            let link_dir = tmp.path().join("link_sfx");
            symlink(&real_target, &link_dir).unwrap();
            let err = ensure_private_sfx_dir(&link_dir).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn atomic_wav_cache_quantizes_to_20_buckets_and_leaves_no_tmp_files() {
        let tmp = TempDir::new().unwrap();
        let sfx_dir = tmp.path().join("sfx");

        // Across 101 slider positions (0.00..=1.00), only 20 unique buckets exist per SfxKind.
        let mut buckets = HashSet::new();
        for pct in 0..=100 {
            let b = volume_bucket(pct as f32 / 100.0);
            assert!((1..=VOLUME_BUCKETS).contains(&b));
            buckets.insert(b);
        }
        assert_eq!(buckets.len(), usize::from(VOLUME_BUCKETS));

        // Adjacent volumes in the same 5% bucket reuse the exact same cached WAV file.
        let p1 = ensure_wav_file_in(&sfx_dir, SfxKind::LevelUp, 0.30).unwrap();
        let p2 = ensure_wav_file_in(&sfx_dir, SfxKind::LevelUp, 0.31).unwrap();
        assert_eq!(p1, p2);

        let bytes = fs::read(&p1).unwrap();
        assert!(bytes.len() > 44);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");

        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let mode = fs::metadata(&p1).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "cached WAV files must be owner-only 0o600");

            // Symlink at target WAV path must be refused.
            let target_file = tmp.path().join("victim.wav");
            fs::write(&target_file, b"untouched").unwrap();
            let b = volume_bucket(0.50);
            let link_wav = sfx_dir.join(format!("poke-sfx-catch-b{:02}.wav", b));
            symlink(&target_file, &link_wav).unwrap();
            let err = ensure_wav_file_in(&sfx_dir, SfxKind::Catch, 0.50).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(fs::read(&target_file).unwrap(), b"untouched");
        }

        // Verify no leftover `.tmp` files remain after writes.
        let leftover_tmps: Vec<_> = fs::read_dir(&sfx_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(leftover_tmps.is_empty(), "leftover tmp files: {leftover_tmps:?}");
    }

    #[test]
    fn flush_is_instant_noop_when_worker_uninitialized() {
        let worker = AudioWorker::new();
        assert!(!worker.is_initialized());
        let start = Instant::now();
        worker.flush(Duration::from_secs(5));
        assert!(
            start.elapsed() < Duration::from_millis(50),
            "uninitialized flush must return immediately"
        );
        assert!(
            !worker.is_initialized(),
            "flush must not lazily spawn the audio worker thread"
        );
    }

    #[test]
    fn bounded_audio_worker_drops_overflow_and_flushes_pending_chimes() {
        let worker = AudioWorker::new();
        let played: Arc<Mutex<Vec<SfxKind>>> = Arc::new(Mutex::new(Vec::new()));
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let started_tx = Arc::new(Mutex::new(Some(started_tx)));

        let played_clone = Arc::clone(&played);
        let release_clone = Arc::clone(&release_rx);
        let started_clone = Arc::clone(&started_tx);
        let play_fn = move |kind: SfxKind, _vol: f32| {
            if let Some(tx) = started_clone.lock().unwrap().take() {
                let _ = tx.send(());
                let _ = release_clone.lock().unwrap().recv_timeout(Duration::from_secs(2));
            }
            played_clone.lock().unwrap().push(kind);
        };

        // First chime starts playing and blocks on `release_rx`.
        assert!(worker.enqueue_with(SfxKind::Encounter, 0.5, play_fn));
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker started first chime");

        // Fill the bounded queue (capacity 4); the 5th queued item must be dropped non-blockingly.
        let noop = |_: SfxKind, _: f32| {};
        for _ in 0..AUDIO_QUEUE_CAPACITY {
            assert!(worker.enqueue_with(SfxKind::Catch, 0.5, noop));
        }
        assert!(
            !worker.enqueue_with(SfxKind::LevelUp, 0.5, noop),
            "queue overflow beyond capacity {AUDIO_QUEUE_CAPACITY} must drop non-blockingly"
        );

        // Flushing with a short timeout while the worker is blocked and queue is full must
        // return promptly instead of hanging past the requested timeout.
        let flush_start = Instant::now();
        worker.flush(Duration::from_millis(25));
        assert!(
            flush_start.elapsed() < Duration::from_millis(500),
            "bounded flush must not hang past timeout when worker is saturated"
        );

        // Release the blocked chime and flush until all queued chimes complete.
        release_tx.send(()).unwrap();
        worker.flush(Duration::from_secs(2));

        let done = played.lock().unwrap();
        assert_eq!(done.len(), 1 + AUDIO_QUEUE_CAPACITY);
        assert_eq!(done[0], SfxKind::Encounter);
        assert!(done[1..].iter().all(|&k| k == SfxKind::Catch));
    }

    #[test]
    fn linux_player_fallback_runs_aplay_when_paplay_exits_nonzero() {
        let mut calls: Vec<(String, Vec<String>)> = Vec::new();
        let ok = play_wav_with_candidates(|prog, args| {
            calls.push((
                prog.to_string(),
                args.iter().map(|a| (*a).to_string()).collect(),
            ));
            prog == "aplay"
        });
        assert!(ok);
        assert_eq!(
            calls,
            vec![
                ("paplay".to_string(), Vec::new()),
                ("aplay".to_string(), vec!["-q".to_string()]),
            ]
        );

        // When paplay succeeds, aplay must not be invoked.
        let mut calls2: Vec<String> = Vec::new();
        let ok2 = play_wav_with_candidates(|prog, _args| {
            calls2.push(prog.to_string());
            prog == "paplay"
        });
        assert!(ok2);
        assert_eq!(calls2, vec!["paplay".to_string()]);

        // Verify `run_player_command` distinguishes non-zero exit status (`false`) from success (`true`).
        #[cfg(unix)]
        {
            let dummy = Path::new("/dev/null");
            assert!(!run_player_command("false", &[], dummy));
            assert!(run_player_command("true", &[], dummy));
        }
    }
}
