use crate::game::TaskSignalKind;
use crate::signals::{CompanionMood, SignalEvent};
use std::time::{Duration, Instant};

/// Streaming VT/ECMA-48 ANSI + UTF-8 parser that accurately strips escape sequences and
/// CLI Braille spinner glyphs (`U+2800..=U+28FF`) even when split across PTY read chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum AnsiPhase {
    #[default]
    Ground,
    Esc,
    EscIntermediate,
    Csi,
    Osc,
    OscEsc,
    StringSeq,
    StringSeqEsc,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct AnsiStripState {
    phase: AnsiPhase,
    utf8_buf: [u8; 4],
    utf8_len: u8,
    utf8_expected: u8,
}

impl AnsiStripState {
    #[inline]
    fn clear_utf8(&mut self) {
        self.utf8_len = 0;
        self.utf8_expected = 0;
    }

    #[inline]
    fn is_excluded_char(ch: char) -> bool {
        ch.is_control() || matches!(ch, '\u{2800}'..='\u{28FF}')
    }

    fn feed_ground_byte(&mut self, b: u8) -> usize {
        if b == 0x1b {
            self.clear_utf8();
            self.phase = AnsiPhase::Esc;
            return 0;
        }
        if b < 0x80 {
            self.clear_utf8();
            return usize::from((0x20..0x7f).contains(&b));
        }

        // UTF-8 streaming decoder across arbitrary chunk boundaries.
        match b {
            0xc2..=0xdf => {
                self.utf8_buf[0] = b;
                self.utf8_len = 1;
                self.utf8_expected = 2;
                0
            }
            0xe0..=0xef => {
                self.utf8_buf[0] = b;
                self.utf8_len = 1;
                self.utf8_expected = 3;
                0
            }
            0xf0..=0xf4 => {
                self.utf8_buf[0] = b;
                self.utf8_len = 1;
                self.utf8_expected = 4;
                0
            }
            0x80..=0xbf => {
                if self.utf8_len > 0 && self.utf8_len < self.utf8_expected {
                    self.utf8_buf[self.utf8_len as usize] = b;
                    self.utf8_len += 1;
                    if self.utf8_len == self.utf8_expected {
                        let len = self.utf8_len as usize;
                        let buf = self.utf8_buf;
                        self.clear_utf8();
                        if let Ok(s) = std::str::from_utf8(&buf[..len])
                            && let Some(ch) = s.chars().next()
                            && !Self::is_excluded_char(ch)
                        {
                            return len;
                        }
                    }
                }
                0
            }
            _ => {
                // Invalid UTF-8 lead/overlong byte (0xc0, 0xc1, 0xf5..=0xff).
                self.clear_utf8();
                0
            }
        }
    }

    pub(crate) fn count_visible_bytes(&mut self, raw: &[u8]) -> usize {
        let mut count = 0usize;
        for &b in raw {
            match self.phase {
                AnsiPhase::Ground => {
                    count += self.feed_ground_byte(b);
                }
                AnsiPhase::Esc => match b {
                    b'[' => self.phase = AnsiPhase::Csi,
                    b']' => self.phase = AnsiPhase::Osc,
                    // DCS (P), APC (_), PM (^), SOS (X) string sequences terminated by ST (ESC \)
                    b'P' | b'_' | b'^' | b'X' => self.phase = AnsiPhase::StringSeq,
                    // ECMA-48 intermediate bytes (e.g. ESC ( B charset switch, ESC # 8)
                    0x20..=0x2f => self.phase = AnsiPhase::EscIntermediate,
                    0x1b => self.phase = AnsiPhase::Esc,
                    _ => self.phase = AnsiPhase::Ground,
                },
                AnsiPhase::EscIntermediate => match b {
                    0x20..=0x2f => {}
                    0x1b => self.phase = AnsiPhase::Esc,
                    _ => self.phase = AnsiPhase::Ground,
                },
                AnsiPhase::Csi => match b {
                    0x40..=0x7e | 0x18 | 0x1a => self.phase = AnsiPhase::Ground,
                    0x1b => self.phase = AnsiPhase::Esc,
                    _ => {}
                },
                AnsiPhase::Osc => match b {
                    0x07 | 0x18 | 0x1a => self.phase = AnsiPhase::Ground,
                    0x1b => self.phase = AnsiPhase::OscEsc,
                    _ => {}
                },
                AnsiPhase::OscEsc => match b {
                    b'\\' => self.phase = AnsiPhase::Ground,
                    0x1b => {}
                    b'[' => self.phase = AnsiPhase::Csi,
                    b']' => self.phase = AnsiPhase::Osc,
                    b'P' | b'_' | b'^' | b'X' => self.phase = AnsiPhase::StringSeq,
                    _ => self.phase = AnsiPhase::Osc,
                },
                AnsiPhase::StringSeq => match b {
                    0x18 | 0x1a => self.phase = AnsiPhase::Ground,
                    0x1b => self.phase = AnsiPhase::StringSeqEsc,
                    _ => {}
                },
                AnsiPhase::StringSeqEsc => match b {
                    b'\\' => self.phase = AnsiPhase::Ground,
                    0x1b => {}
                    _ => self.phase = AnsiPhase::StringSeq,
                },
            }
        }
        count
    }
}

/// Universal PTY activity & prompt->response turn detector.
/// Strips ANSI escape sequences and CLI Braille spinners across arbitrary chunk boundaries
/// so TUI redraws don't spoof large outputs.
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
    ansi_state: AnsiStripState,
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
            ansi_state: AnsiStripState::default(),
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

    /// Clears pending prompt-response tracking when the user cancels a turn (e.g. `Ctrl+C`).
    pub fn on_user_cancel(&mut self) {
        self.last_input_at = Instant::now();
        self.awaiting_response = false;
        self.visible_bytes_since_submit = 0;
    }

    pub fn trigger_celebration(&mut self, secs: u64) {
        self.celebrating_until = Some(Instant::now() + Duration::from_secs(secs));
    }

    pub fn on_pty_output(&mut self, raw: &[u8]) -> Option<SignalEvent> {
        let now = Instant::now();
        let visible = self.ansi_state.count_visible_bytes(raw);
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

/// Counts visible printable ASCII/UTF-8 bytes outside CSI/OSC/DCS/APC/PM/SOS ANSI escape
/// sequences and excluding CLI Braille spinner patterns (`U+2800..=U+28FF`).
pub fn count_visible_non_ansi_bytes(raw: &[u8]) -> usize {
    let mut state = AnsiStripState::default();
    state.count_visible_bytes(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m28_stateful_stripper_handles_split_csi_osc_dcs_apc_pm_sos_and_charset_sequences() {
        let stream = concat!(
            "\x1b[38;2;255;128;0mHello",
            "\x1b]0;Window Title\x07",
            "\x1b]8;;https://example.com\x1b\\World",
            "\x1bP1$r0;sixel_payload\x1b\\",
            "\x1b_Ga=T,f=100;AAAA/BBBB+CCCC==\x1b\\",
            "\x1b^privacy_message\x1b\\",
            "\x1bXsos_payload\x1b\\",
            "\x1b(B!"
        );
        // Visible text is strictly "HelloWorld!" (11 bytes)
        assert_eq!(count_visible_non_ansi_bytes(stream.as_bytes()), 11);

        // Feeding 1 byte at a time must produce the exact same count (worst-case chunk split!)
        let mut state = AnsiStripState::default();
        let mut total = 0usize;
        for byte in stream.as_bytes() {
            total += state.count_visible_bytes(std::slice::from_ref(byte));
        }
        assert_eq!(total, 11);
    }

    #[test]
    fn m28_excludes_braille_spinners_even_when_split_across_chunks_while_keeping_other_utf8() {
        // 500 frames of Braille spinner characters must count as 0 visible bytes
        let spinners = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏\u{2800}\u{28FF}".repeat(50);
        assert_eq!(count_visible_non_ansi_bytes(spinners.as_bytes()), 0);

        // Split a 3-byte Braille glyph ('⠋' = E2 A0 8B) across two chunks
        let mut state = AnsiStripState::default();
        assert_eq!(state.count_visible_bytes(&[0xe2, 0xa0]), 0);
        assert_eq!(state.count_visible_bytes(&[0x8b, b'O', b'K']), 2);

        // Split a 3-byte non-Braille UTF-8 char ('ピ' = E3 83 94) across two chunks -> counts 3 bytes
        assert_eq!(state.count_visible_bytes(&[0xe3, 0x83]), 0);
        assert_eq!(state.count_visible_bytes(&[0x94]), 3);

        // Detector fed massive split Kitty APC + Braille spinners must not spoof ToolBurst/AiTurn
        let mut det = PtyTurnDetector::new("claude", 5);
        det.on_user_key(true);
        assert!(det.on_pty_output(b"\x1b_Ga=T;").is_none());
        let big_payload = vec![b'A'; 5000];
        assert!(det.on_pty_output(&big_payload).is_none());
        assert!(det.on_pty_output(b"\x1b\\").is_none());
        assert!(det.on_pty_output(spinners.as_bytes()).is_none());
        assert_eq!(det.visible_bytes_since_submit, 0);
        assert_eq!(det.visible_bytes_since_tool, 0);
    }

    #[test]
    fn m28_on_user_cancel_clears_awaiting_response_and_accumulated_bytes() {
        let mut det = PtyTurnDetector::new("claude", 5);
        det.on_user_key(true);
        let chunk = vec![b'x'; 300];
        assert!(det.on_pty_output(&chunk).is_none());
        assert!(det.awaiting_response);
        assert_eq!(det.visible_bytes_since_submit, 300);
        assert_eq!(det.mood(), CompanionMood::Thinking);

        det.on_user_cancel();
        assert!(!det.awaiting_response);
        assert_eq!(det.visible_bytes_since_submit, 0);
        assert_eq!(det.mood(), CompanionMood::Idle);

        // Even after settle duration passes, cancelled turn must not emit AiTurn
        if let Some(past) = Instant::now().checked_sub(Duration::from_secs(5)) {
            det.last_output_at = past;
        }
        assert!(det.poll_tick().is_none());
    }
}
