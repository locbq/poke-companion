pub mod emulator;

use anyhow::{Context, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::thread;

#[derive(Debug)]
pub enum PtyEvent {
    Output(Vec<u8>),
    Exited(i32),
}

pub struct PtyHandle {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
}

impl PtyHandle {
    pub fn write_bytes(&mut self, data: &[u8]) -> Result<()> {
        self.writer.write_all(data)?;
        self.writer.flush()?;
        Ok(())
    }

    pub fn resize(&self, rows: u16, cols: u16) -> Result<()> {
        self.master.resize(PtySize {
            rows: rows.max(2),
            cols: cols.max(10),
            pixel_width: 0,
            pixel_height: 0,
        })?;
        Ok(())
    }
}

pub struct EmbeddedPty {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    pub rx: Receiver<PtyEvent>,
}

impl EmbeddedPty {
    pub fn split(self) -> (PtyHandle, Receiver<PtyEvent>) {
        (
            PtyHandle {
                master: self.master,
                writer: self.writer,
            },
            self.rx,
        )
    }
    pub fn spawn(
        program: &str,
        args: &[String],
        cwd: &Path,
        provider_tag: &str,
        rows: u16,
        cols: u16,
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

        let mut child = pair
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("Failed to spawn '{program}' inside PTY"))?;
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .context("Failed to clone PTY reader")?;
        let writer = pair
            .master
            .take_writer()
            .context("Failed to acquire PTY writer")?;

        let (tx, rx) = mpsc::channel();
        #[cfg(target_os = "windows")]
        {
            let (done_tx, done_rx) = mpsc::channel();
            let tx_out = tx.clone();
            thread::spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if tx_out.send(PtyEvent::Output(buf[..n].to_vec())).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let _ = done_tx.send(());
            });
            thread::spawn(move || {
                let code = child
                    .wait()
                    .map(|st| st.exit_code() as i32)
                    .unwrap_or(0);
                // Windows ConPTY can keep the output pipe open while MasterPty is alive;
                // allow a brief window for trailing output to flush before reporting exit.
                let _ = done_rx.recv_timeout(std::time::Duration::from_millis(250));
                let _ = tx.send(PtyEvent::Exited(code));
            });
        }
        #[cfg(not(target_os = "windows"))]
        {
            thread::spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if tx.send(PtyEvent::Output(buf[..n].to_vec())).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let code = child
                    .wait()
                    .map(|st| st.exit_code() as i32)
                    .unwrap_or(0);
                let _ = tx.send(PtyEvent::Exited(code));
            });
        }

        Ok(Self {
            master: pair.master,
            writer,
            rx,
        })
    }

    pub fn write_bytes(&mut self, data: &[u8]) -> Result<()> {
        self.writer.write_all(data)?;
        self.writer.flush()?;
        Ok(())
    }

    pub fn resize(&self, rows: u16, cols: u16) -> Result<()> {
        self.master.resize(PtySize {
            rows: rows.max(2),
            cols: cols.max(10),
            pixel_width: 0,
            pixel_height: 0,
        })?;
        Ok(())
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
