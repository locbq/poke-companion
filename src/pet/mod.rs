pub mod speech;

use crate::audio::{SfxKind, play_sfx};
use crate::config::{AppConfig, AppPaths};
use crate::data::Pokedex;
use crate::data::species::{PokemonType, pretty_item_key};
use crate::game::{AwardResult, TaskSignalKind};
use crate::pet::speech::{SpeechEvent, random_speech};
use crate::signals::CompanionMood;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

/// Transient live mood & toast signal written by wrapped CLI sessions (`poke claude`, `poke hook-emit`, etc.)
/// so the running native Rust GUI mirrors `Coding...`, `Happy!`, and live toast popups in real time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliMoodSignal {
    pub provider: String,
    pub mood: String,
    pub toast_id: i64,
    pub toast_text: Option<String>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PetPos {
    pub x: f32,
    pub y: f32,
}

pub fn gui_pid_path(paths: &AppPaths) -> PathBuf {
    paths.runtime_dir.join("poke-gui.pid")
}

pub fn cli_mood_path(paths: &AppPaths) -> PathBuf {
    paths.runtime_dir.join("cli_mood.json")
}

pub fn pet_pos_path(paths: &AppPaths) -> PathBuf {
    paths.runtime_dir.join("pet_pos.json")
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

pub fn is_pet_running(paths: &AppPaths) -> bool {
    let pid_file = gui_pid_path(paths);
    if let Ok(raw) = fs::read_to_string(&pid_file)
        && let Ok(pid) = raw.trim().parse::<u32>()
    {
        return is_pid_alive(pid);
    }
    false
}

/// Records the current process PID as the active native GUI instance.
pub fn register_gui_pid(paths: &AppPaths) -> Result<()> {
    paths.ensure_dirs()?;
    fs::write(gui_pid_path(paths), format!("{}", std::process::id()))?;
    Ok(())
}

/// Cleans up the GUI PID file on graceful exit if it still belongs to this process.
pub fn clear_gui_pid(paths: &AppPaths) {
    let pid_file = gui_pid_path(paths);
    if let Ok(raw) = fs::read_to_string(&pid_file)
        && raw.trim().parse::<u32>().ok() == Some(std::process::id())
    {
        let _ = fs::remove_file(&pid_file);
    }
}

/// Launches the native Rust GUI (`poke-gui` or `poke gui-internal`) in the background if not already running.
pub fn ensure_gui_running(paths: &AppPaths) -> Result<()> {
    if is_pet_running(paths) {
        return Ok(());
    }
    paths.ensure_dirs()?;

    let mut cmd = if let Some(gui_bin) = find_distinct_gui_sibling() {
        Command::new(gui_bin)
    } else {
        #[cfg(feature = "desktop")]
        {
            if !is_floating_supported() {
                return Ok(());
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

    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| "Failed to launch native Poke Companion GUI")?;

    fs::write(gui_pid_path(paths), format!("{}", child.id()))?;
    Ok(())
}

/// Gracefully stops a running native GUI process.
pub fn stop_gui_process(paths: &AppPaths) -> Result<()> {
    let pid_file = gui_pid_path(paths);
    if let Ok(raw) = fs::read_to_string(&pid_file)
        && let Ok(pid) = raw.trim().parse::<u32>()
        && is_pid_alive(pid)
    {
        #[cfg(unix)]
        {
            let _ = Command::new("kill").arg(pid.to_string()).status();
        }
        #[cfg(target_os = "windows")]
        {
            let _ = Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/F"])
                .status();
        }
    }
    let _ = fs::remove_file(&pid_file);
    Ok(())
}

pub fn load_pet_pos(paths: &AppPaths) -> Option<PetPos> {
    let raw = fs::read_to_string(pet_pos_path(paths)).ok()?;
    serde_json::from_str::<PetPos>(&raw).ok()
}

pub fn save_pet_pos(paths: &AppPaths, pos: PetPos) -> Result<()> {
    paths.ensure_dirs()?;
    write_json_atomic(&pet_pos_path(paths), &pos)
}

/// Writes live CLI mood & optional toast message for the running native GUI to display.
pub fn write_cli_mood(
    paths: &AppPaths,
    provider: &str,
    mood: CompanionMood,
    toast: Option<String>,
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
    };
    write_json_atomic(&path, &sig)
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

/// Backward-compatible helper wrapping `speech_from_award` for CLI/hooks/tests.
pub fn toast_from_award(
    res: &AwardResult,
    pokedex: &Pokedex,
    config: &AppConfig,
) -> (Option<String>, CompanionMood) {
    speech_from_award(res, None, None, pokedex, config)
}

/// Registers an active wrapped CLI session PID so status commands and the GUI know how many
/// terminal sessions are actively connected.
pub struct SessionLease {
    pid_file: PathBuf,
}

impl SessionLease {
    pub fn acquire(paths: &AppPaths) -> Result<Self> {
        let dir = sessions_dir(paths);
        fs::create_dir_all(&dir)?;
        let pid_file = dir.join(format!("{}", std::process::id()));
        fs::write(&pid_file, format!("{}", std::process::id()))?;
        Ok(Self { pid_file })
    }

    pub fn active_count(paths: &AppPaths) -> usize {
        let dir = sessions_dir(paths);
        let Ok(entries) = fs::read_dir(&dir) else {
            return 0;
        };
        let mut count = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(pid) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|s| s.parse::<u32>().ok())
            {
                if is_pid_alive(pid) {
                    count += 1;
                } else {
                    let _ = fs::remove_file(&path);
                }
            }
        }
        count
    }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.pid_file);
    }
}

/// Returns the cached official Gen 5 animated pixel-art GIF path if already on disk,
/// and kicks off a non-blocking background download if not yet cached.
pub fn animated_gif_or_prefetch(
    paths: &AppPaths,
    species_id: u16,
    shiny: bool,
) -> Option<PathBuf> {
    if species_id == 0 || species_id > 649 {
        return None;
    }
    let dir = paths.data_dir.join("sprites").join("animated");
    let dest = dir.join(format!("{}_{}.gif", species_id, if shiny { 1 } else { 0 }));
    if dest.exists() {
        return Some(dest);
    }

    static IN_FLIGHT: OnceLock<Mutex<HashSet<(u16, bool)>>> = OnceLock::new();
    let set = IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()));
    if let Ok(mut guard) = set.lock()
        && !guard.insert((species_id, shiny))
    {
        return None;
    }

    thread::spawn(move || {
        let _ = fs::create_dir_all(&dir);
        let sub = if shiny { "shiny/" } else { "" };
        let urls = [
            format!(
                "https://cdn.jsdelivr.net/gh/PokeAPI/sprites@master/sprites/pokemon/versions/generation-v/black-white/animated/{sub}{species_id}.gif"
            ),
            format!(
                "https://raw.githubusercontent.com/PokeAPI/sprites/master/sprites/pokemon/versions/generation-v/black-white/animated/{sub}{species_id}.gif"
            ),
        ];
        for url in &urls {
            if let Ok(resp) = ureq::get(url)
                .set("User-Agent", "poke-cli-wrapper/0.2")
                .timeout(std::time::Duration::from_secs(8))
                .call()
            {
                let mut buf = Vec::new();
                if resp.into_reader().read_to_end(&mut buf).is_ok() && buf.starts_with(b"GIF") {
                    let tmp = dest.with_extension("gif.tmp");
                    if fs::write(&tmp, &buf).is_ok() {
                        let _ = fs::rename(&tmp, &dest);
                    }
                    break;
                }
            }
        }
    });

    None
}

fn write_json_atomic<T: Serialize>(path: &Path, val: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let data = serde_json::to_vec(val)?;
    fs::write(&tmp, data)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(unix)]
pub fn is_pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(target_os = "windows")]
pub fn is_pid_alive(pid: u32) -> bool {
    Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| {
            let txt = String::from_utf8_lossy(&o.stdout);
            txt.contains(&pid.to_string())
        })
        .unwrap_or(false)
}

#[cfg(not(any(unix, target_os = "windows")))]
pub fn is_pid_alive(_pid: u32) -> bool {
    false
}
