use crate::game::TaskSignalKind;
use crate::signals::{CompanionMood, SignalEvent};
use std::time::{Duration, Instant};

/// Universal PTY activity & prompt->response turn detector.
/// Strips ANSI escape sequences so TUI spinner redraws don't spoof large outputs.
pub struct PtyTurnDetector {
    provider: String,
    turn_cooldown: Duration,
    last_input_at: Instant,
    last_output_at: Instant,
    last_turn_award_at: Option<Instant>,
    last_tool_award_at: Option<Instant>,
    awaiting_response: bool,
    visible_bytes_since_submit: usize,
    visible_bytes_since_tool: usize,
    celebrating_until: Option<Instant>,
}

impl PtyTurnDetector {
    pub fn new(provider: impl Into<String>, turn_cooldown_secs: u64) -> Self {
        let now = Instant::now();
        Self {
            provider: provider.into(),
            turn_cooldown: Duration::from_secs(turn_cooldown_secs.max(3)),
            last_input_at: now,
            last_output_at: now,
            last_turn_award_at: None,
            last_tool_award_at: None,
            awaiting_response: false,
            visible_bytes_since_submit: 0,
            visible_bytes_since_tool: 0,
            celebrating_until: None,
        }
    }

    pub fn on_user_key(&mut self, is_enter: bool) {
        let now = Instant::now();
        self.last_input_at = now;
        if is_enter {
            self.awaiting_response = true;
            self.visible_bytes_since_submit = 0;
        }
    }

    pub fn trigger_celebration(&mut self, secs: u64) {
        self.celebrating_until = Some(Instant::now() + Duration::from_secs(secs));
    }

    pub fn on_pty_output(&mut self, raw: &[u8]) -> Option<SignalEvent> {
        let now = Instant::now();
        let visible = count_visible_non_ansi_bytes(raw);
        if visible == 0 {
            return None;
        }
        self.last_output_at = now;
        if self.awaiting_response {
            self.visible_bytes_since_submit = self.visible_bytes_since_submit.saturating_add(visible);
        }
        self.visible_bytes_since_tool = self.visible_bytes_since_tool.saturating_add(visible);

        // Sustained large agent output burst -> minor tool-work XP
        if self.visible_bytes_since_tool >= 3600 {
            let cool = self
                .last_tool_award_at
                .map(|t| now.duration_since(t) >= Duration::from_secs(30))
                .unwrap_or(true);
            if cool {
                self.visible_bytes_since_tool = 0;
                self.last_tool_award_at = Some(now);
                return Some(SignalEvent {
                    provider: self.provider.clone(),
                    kind: TaskSignalKind::ToolBurst,
                    summary: format!("{} active tool burst", self.provider),
                    source: crate::signals::SignalSource::Pty,
                    event_key: None,
                    session_key: None,
                    task_update: None,
                });
            }
        }
        None
    }

    /// Called on UI tick (~100ms). Emits an `AiTurn` once output settles after user Enter.
    pub fn poll_tick(&mut self) -> Option<SignalEvent> {
        let now = Instant::now();
        if self.awaiting_response
            && self.visible_bytes_since_submit >= 220
            && now.duration_since(self.last_output_at) >= Duration::from_millis(1800)
        {
            self.awaiting_response = false;
            self.visible_bytes_since_submit = 0;
            let cooldown_ok = self
                .last_turn_award_at
                .map(|t| now.duration_since(t) >= self.turn_cooldown)
                .unwrap_or(true);
            if cooldown_ok {
                self.last_turn_award_at = Some(now);
                self.trigger_celebration(5);
                return Some(SignalEvent {
                    provider: self.provider.clone(),
                    kind: TaskSignalKind::AiTurn,
                    summary: format!("Completed {} turn", self.provider),
                    source: crate::signals::SignalSource::Pty,
                    event_key: None,
                    session_key: None,
                    task_update: None,
                });
            }
        }
        None
    }

    pub fn mood(&self) -> CompanionMood {
        let now = Instant::now();
        if let Some(until) = self.celebrating_until
            && now < until
        {
            return CompanionMood::Celebrating;
        }
        if self.awaiting_response && now.duration_since(self.last_output_at) < Duration::from_secs(3)
        {
            return CompanionMood::Thinking;
        }
        let idle_for = now
            .duration_since(self.last_input_at)
            .min(now.duration_since(self.last_output_at));
        if idle_for >= Duration::from_secs(180) {
            return CompanionMood::Napping;
        }
        CompanionMood::Idle
    }
}

/// Counts visible printable ASCII/UTF-8 bytes outside CSI/OSC ANSI escape sequences.
pub fn count_visible_non_ansi_bytes(raw: &[u8]) -> usize {
    let mut count = 0usize;
    let mut i = 0usize;
    while i < raw.len() {
        let b = raw[i];
        if b == 0x1b {
            i += 1;
            if i < raw.len() && raw[i] == b'[' {
                // CSI sequence: ends at 0x40..=0x7e
                i += 1;
                while i < raw.len() && !(0x40..=0x7e).contains(&raw[i]) {
                    i += 1;
                }
                i += 1;
            } else if i < raw.len() && raw[i] == b']' {
                // OSC sequence: ends at BEL (0x07) or ST (\x1b\\)
                i += 1;
                while i < raw.len() {
                    if raw[i] == 0x07 {
                        i += 1;
                        break;
                    }
                    if raw[i] == 0x1b && i + 1 < raw.len() && raw[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
            } else {
                i += 1;
            }
            continue;
        }
        if b >= 0x20 && b != 0x7f {
            count += 1;
        }
        i += 1;
    }
    count
}
