pub mod adapters;
pub mod connectors;
pub mod git_watcher;
pub mod hooks;
pub mod log_tail;
pub mod pty_detector;
pub mod task_context;

use crate::game::TaskSignalKind;
use crate::signals::task_context::TaskUpdate;

/// Explicit signal provenance with priority ordering (`Hook > Git > Log > Desktop > Pty`)
/// for transactional cross-process deduplication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalSource {
    Hook,
    Git,
    Log,
    Desktop,
    Pty,
    Direct,
}

impl SignalSource {
    pub fn key(self) -> &'static str {
        match self {
            Self::Hook => "hook",
            Self::Git => "git",
            Self::Log => "log",
            Self::Desktop => "desktop",
            Self::Pty => "pty",
            Self::Direct => "direct",
        }
    }

    pub fn priority(self) -> i32 {
        match self {
            Self::Hook => 30,
            Self::Git => 25,
            Self::Log => 20,
            Self::Desktop => 15,
            Self::Pty => 10,
            Self::Direct => 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SignalEvent {
    pub provider: String,
    pub kind: TaskSignalKind,
    pub summary: String,
    pub source: SignalSource,
    pub event_key: Option<String>,
    pub session_key: Option<String>,
    pub task_update: Option<TaskUpdate>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompanionMood {
    Idle,
    Thinking,
    Celebrating,
    Napping,
}

impl CompanionMood {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Ready",
            Self::Thinking => "Coding...",
            Self::Celebrating => "Happy!",
            Self::Napping => "Zzz...",
        }
    }
}
