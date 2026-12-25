pub mod adapters;
pub mod connectors;
pub mod git_watcher;
pub mod hooks;
pub mod pty_detector;

use crate::game::TaskSignalKind;

#[derive(Debug, Clone)]
pub struct SignalEvent {
    pub provider: String,
    pub kind: TaskSignalKind,
    pub summary: String,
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
