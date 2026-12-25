use crate::game::TaskSignalKind;
use crate::signals::SignalEvent;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

/// Spawns a lightweight background thread watching the active Git repo for new commits and diffs.
pub fn spawn_git_watcher(
    cwd: PathBuf,
    provider: String,
    tx: Sender<SignalEvent>,
    stop: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        if !is_git_repo(&cwd) {
            return;
        }
        let mut last_head = git_head(&cwd);
        let mut last_status = git_status_fingerprint(&cwd);
        let mut last_diff_award = Instant::now() - Duration::from_secs(120);

        while !stop.load(Ordering::Relaxed) {
            for _ in 0..8 {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(500));
            }

            let cur_head = git_head(&cwd);
            if cur_head.is_some() && cur_head != last_head {
                last_head = cur_head;
                let msg = git_last_subject(&cwd).unwrap_or_else(|| "New git commit".to_string());
                let short = truncate(&msg, 42);
                if tx
                    .send(SignalEvent {
                        provider: provider.clone(),
                        kind: TaskSignalKind::GitCommit,
                        summary: format!("Commit: {short}"),
                    })
                    .is_err()
                {
                    return;
                }
                last_status = git_status_fingerprint(&cwd);
                continue;
            }

            let cur_status = git_status_fingerprint(&cwd);
            if cur_status != last_status && !cur_status.is_empty() {
                last_status = cur_status;
                if last_diff_award.elapsed() >= Duration::from_secs(90) {
                    last_diff_award = Instant::now();
                    if tx
                        .send(SignalEvent {
                            provider: provider.clone(),
                            kind: TaskSignalKind::GitDiff,
                            summary: "Code changes detected".to_string(),
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            }
        }
    });
}

fn is_git_repo(cwd: &PathBuf) -> bool {
    Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(cwd)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn git_head(cwd: &PathBuf) -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(cwd)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git_last_subject(cwd: &PathBuf) -> Option<String> {
    let out = Command::new("git")
        .args(["log", "-1", "--pretty=%s"])
        .current_dir(cwd)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git_status_fingerprint(cwd: &PathBuf) -> String {
    Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(cwd)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn truncate(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}
