use crate::config::AudioConfig;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

#[derive(Debug, Clone, Copy)]
pub enum SfxKind {
    LevelUp,
    Evolution,
    Catch,
    Encounter,
}

impl SfxKind {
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

pub fn play_sfx(cfg: &AudioConfig, kind: SfxKind) {
    if !cfg.enabled {
        return;
    }
    let volume = cfg.volume.clamp(0.0, 1.0);
    if volume <= 0.005 {
        return;
    }
    thread::spawn(move || {
        let Ok(path) = ensure_wav_file(kind, volume) else {
            return;
        };
        play_wav_detached(&path);
    });
}

fn ensure_wav_file(kind: SfxKind, volume: f32) -> std::io::Result<PathBuf> {
    let vol_bucket = (volume.clamp(0.0, 1.0) * 100.0).round() as u32;
    let path = std::env::temp_dir().join(format!(
        "poke-cli-sfx2-{}-v{}.wav",
        kind.tag(),
        vol_bucket
    ));
    if path.exists() {
        return Ok(path);
    }
    let wav = synthesize_chiptune_wav(kind.melody(), volume);
    fs::write(&path, wav)?;
    Ok(path)
}

fn play_wav_detached(path: &Path) {
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("afplay")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(target_os = "windows")]
    {
        let escaped = path.display().to_string().replace('\'', "''");
        let script = format!("(New-Object Media.SoundPlayer '{escaped}').PlaySync()");
        let _ = Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(target_os = "linux")]
    {
        let ok = Command::new("paplay")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok();
        if !ok {
            let _ = Command::new("aplay")
                .arg("-q")
                .arg(path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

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
