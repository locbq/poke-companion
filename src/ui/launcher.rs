use crate::audio::{SfxKind, play_sfx};
use crate::config::{AppConfig, AppPaths, PacingPreset};
use crate::data::Pokedex;
use crate::db::Store;
use crate::game::evolution::all_ready_evolutions;
use crate::game::{GameEngine, exp_progress_in_level, streak_multiplier};
use crate::pet;
use crate::signals::adapters::is_cli_available;
use crate::ui::box_view::{BoxAction, BoxViewState};
use crate::ui::dex_view::DexViewState;
use crate::ui::mart_view::MartViewState;
use crate::ui::{
    EXP_CYAN, GB_GOLD, HP_GREEN, MUTED, POKE_RED, SHINY_GOLD, SOFT_WHITE, TerminalGuard,
    centered_rect, exp_bar_line, hearts_span, type_spans,
};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Alignment, Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone)]
pub enum LauncherChoice {
    LaunchCli {
        provider: String,
        program: String,
        args: Vec<String>,
        cwd: PathBuf,
    },
    LaunchGui,
    ResetRequested,
    PrintCard,
    Quit,
}

enum SubView {
    Menu,
    Box(BoxViewState),
    Dex(DexViewState),
    Mart(MartViewState),
    CustomCmd(String),
    ChangeDir(String),
    ConfirmReset,
}

/// Clean, 100% sprite-free text terminal dashboard (`poke --cli`).
pub fn run_launcher(
    store: &mut Store,
    pokedex: &Pokedex,
    config: &mut AppConfig,
    paths: &AppPaths,
) -> Result<LauncherChoice> {
    let mut guard = TerminalGuard::enter()?;
    let mut active_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    let mut selected = 0usize;
    let mut subview = SubView::Menu;
    let mut status_msg: Option<String> = None;

    loop {
        let snap = store.load_snapshot()?;
        let menu_items: Vec<(String, String, bool)> = vec![
            (
                "open_gui".to_string(),
                "Open Native Visual GUI (Floating Pet + Trainer Hub)".to_string(),
                true,
            ),
            (
                "claude".to_string(),
                format!(
                    "Launch Claude Code  ({})",
                    if is_cli_available(&config.resolve_cli_bin("claude")) {
                        "ready"
                    } else {
                        "not on PATH"
                    }
                ),
                true,
            ),
            (
                "codex".to_string(),
                format!(
                    "Launch Codex CLI    ({})",
                    if is_cli_available(&config.resolve_cli_bin("codex")) {
                        "ready"
                    } else {
                        "not on PATH"
                    }
                ),
                true,
            ),
            (
                "agy".to_string(),
                format!(
                    "Launch Antigravity  ({})",
                    if is_cli_available(&config.resolve_cli_bin("agy")) {
                        "ready"
                    } else {
                        "not on PATH"
                    }
                ),
                true,
            ),
            (
                "gemini".to_string(),
                format!(
                    "Launch Gemini CLI   ({})",
                    if is_cli_available(&config.resolve_cli_bin("gemini")) {
                        "ready"
                    } else {
                        "not on PATH"
                    }
                ),
                true,
            ),
            (
                "custom".to_string(),
                "Wrap Custom Command / Shell...".to_string(),
                true,
            ),
            (
                "cwd".to_string(),
                format!("Change Working Directory ({})", active_cwd.display()),
                false,
            ),
            (
                "box".to_string(),
                format!("PC Box — Switch Partner / Evolve ({} caught)", snap.box_pokemon.len()),
                false,
            ),
            (
                "dex".to_string(),
                format!(
                    "Pokedex ({}/{} caught, ★{} shiny)",
                    snap.caught_species_count(),
                    pokedex.count(),
                    snap.shiny_species_count()
                ),
                false,
            ),
            (
                "mart".to_string(),
                format!("PokeMart ({} PokeCoins)", snap.profile.pokecoins),
                false,
            ),
            ("card".to_string(), "Print Clean Text Trainer Card".to_string(), false),
            (
                "pacing".to_string(),
                format!("EXP Pacing: [{}]", config.gameplay.pacing.label()),
                false,
            ),
            (
                "audio".to_string(),
                format!(
                    "8-bit Chimes: [{}]",
                    if config.audio.enabled { "ON" } else { "OFF" }
                ),
                false,
            ),
            (
                "reset".to_string(),
                "Reset Save & Choose New Starter...".to_string(),
                false,
            ),
            ("quit".to_string(), "Quit".to_string(), false),
        ];

        guard.terminal.draw(|frame| {
            let area = frame.area();
            let root = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(4),
                    Constraint::Min(12),
                    Constraint::Length(3),
                ])
                .split(area);

            let header = Paragraph::new(vec![
                Line::from(Span::styled(
                    "★ POKE — POKEMON AI COMPANION (TEXT CLI) ★",
                    Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    format!("Working Directory: {}", active_cwd.display()),
                    Style::default().fg(MUTED),
                )),
            ])
            .alignment(Alignment::Center)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(POKE_RED)),
            );
            frame.render_widget(header, root[0]);

            let body = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
                .split(root[1]);

            let items: Vec<ListItem> = menu_items
                .iter()
                .map(|(id, label, is_primary)| {
                    let color = if id == "reset" {
                        POKE_RED
                    } else if *is_primary {
                        SOFT_WHITE
                    } else {
                        EXP_CYAN
                    };
                    ListItem::new(Line::from(Span::styled(label.clone(), Style::default().fg(color))))
                })
                .collect();
            let mut list_state = ListState::default();
            list_state.select(Some(selected));
            let list = List::new(items)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(POKE_RED))
                        .title(" Dashboard "),
                )
                .highlight_style(
                    Style::default()
                        .bg(Color::Rgb(46, 54, 74))
                        .fg(GB_GOLD)
                        .add_modifier(Modifier::BOLD),
                )
                .highlight_symbol("▶ ");
            frame.render_stateful_widget(list, body[0], &mut list_state);

            // Right: Clean text Trainer & Partner summary (zero terminal sprites)
            let right_block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(GB_GOLD))
                .title(format!(" Trainer {} ", snap.profile.name));
            let right_inner = right_block.inner(body[1]);
            frame.render_widget(right_block, body[1]);

            if let Some(ref partner) = snap.active_partner {
                let sp = pokedex.get(partner.species_id);
                let sp_name = sp.map(|s| s.name.as_str()).unwrap_or("Pokemon");
                let (into, span) = exp_progress_in_level(partner);
                let ready = all_ready_evolutions(partner, pokedex, &snap.inventory);

                let mut info = vec![
                    Line::raw(""),
                    Line::from(Span::styled(
                        format!("#{:03} {sp_name}", partner.species_id),
                        Style::default().fg(MUTED),
                    )),
                    Line::from(vec![
                        Span::styled(
                            partner.display_name(sp_name).to_string(),
                            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                        ),
                        if partner.is_shiny {
                            Span::styled(" ★ SHINY", Style::default().fg(SHINY_GOLD))
                        } else {
                            Span::raw("")
                        },
                        Span::styled(
                            format!("   Lv.{}", partner.level),
                            Style::default().fg(HP_GREEN).add_modifier(Modifier::BOLD),
                        ),
                    ]),
                    Line::raw(""),
                    sp.map(|s| Line::from(type_spans(&s.types)))
                        .unwrap_or_else(|| Line::raw("")),
                    Line::raw(""),
                    exp_bar_line(into, span, 22),
                    Line::from(vec![
                        Span::styled(format!("{into}/{span} XP   "), Style::default().fg(MUTED)),
                        hearts_span(partner.friendship),
                    ]),
                    Line::raw(""),
                ];

                if !ready.is_empty() {
                    info.push(Line::from(Span::styled(
                        "↑ Ready to Evolve! (Open Box or Floating Pet GUI)",
                        Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                    )));
                    info.push(Line::raw(""));
                }

                info.push(Line::from(Span::styled(
                    format!(
                        "Streak: {}d ({:.2}x)  •  Coins: {}P",
                        snap.profile.streak_days,
                        streak_multiplier(snap.profile.streak_days),
                        snap.profile.pokecoins
                    ),
                    Style::default().fg(SOFT_WHITE),
                )));
                info.push(Line::from(Span::styled(
                    format!(
                        "Tasks: {}  •  Commits: {}  •  Floating Pet: {}",
                        snap.profile.total_tasks,
                        snap.profile.total_commits,
                        if pet::is_pet_running(paths) { "running" } else { "stopped" }
                    ),
                    Style::default().fg(MUTED),
                )));

                if let Some(ref wild) = snap.wild_encounter {
                    let wname = pokedex
                        .get(wild.species_id)
                        .map(|s| s.name.as_str())
                        .unwrap_or("Wild");
                    info.push(Line::raw(""));
                    info.push(Line::from(Span::styled(
                        format!("Wild {wname} (Lv.{}) waiting in tall grass!", wild.level),
                        Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                    )));
                }

                frame.render_widget(
                    Paragraph::new(info)
                        .alignment(Alignment::Center)
                        .wrap(Wrap { trim: true }),
                    right_inner,
                );
            }

            let footer_text = status_msg.as_deref().unwrap_or(
                "[↑/↓] Navigate  •  [Enter] Select  •  Run `poke` for native GUI  •  [q] Quit",
            );
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    footer_text.to_string(),
                    Style::default().fg(if status_msg.is_some() { GB_GOLD } else { MUTED }),
                )))
                .alignment(Alignment::Center)
                .block(Block::default().borders(Borders::ALL)),
                root[2],
            );

            match &mut subview {
                SubView::Menu => {}
                SubView::Box(st) => {
                    let r = centered_rect(90, 88, area);
                    st.render(frame, r, &snap, pokedex, true);
                }
                SubView::Dex(st) => {
                    let r = centered_rect(90, 88, area);
                    st.render(frame, r, &snap, pokedex, true);
                }
                SubView::Mart(st) => {
                    let r = centered_rect(82, 82, area);
                    st.render(frame, r, &snap, true);
                }
                SubView::CustomCmd(buf) => {
                    let r = centered_rect(64, 24, area);
                    frame.render_widget(Clear, r);
                    let p = Paragraph::new(vec![
                        Line::from(Span::styled(
                            "Enter command to wrap (e.g. zsh, aider, opencode):",
                            Style::default().fg(SOFT_WHITE),
                        )),
                        Line::raw(""),
                        Line::from(Span::styled(
                            format!("> {buf}_"),
                            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                        )),
                        Line::raw(""),
                        Line::from(Span::styled(
                            "[Enter] Launch  •  [Esc] Cancel",
                            Style::default().fg(MUTED),
                        )),
                    ])
                    .alignment(Alignment::Center)
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(GB_GOLD))
                            .title(" Wrap Custom Command "),
                    );
                    frame.render_widget(p, r);
                }
                SubView::ChangeDir(buf) => {
                    let r = centered_rect(68, 24, area);
                    frame.render_widget(Clear, r);
                    let p = Paragraph::new(vec![
                        Line::from(Span::styled(
                            "Enter target repository / working directory (supports ~):",
                            Style::default().fg(SOFT_WHITE),
                        )),
                        Line::raw(""),
                        Line::from(Span::styled(
                            format!("> {buf}_"),
                            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                        )),
                        Line::raw(""),
                        Line::from(Span::styled(
                            "[Enter] Set Directory  •  [Esc] Cancel",
                            Style::default().fg(MUTED),
                        )),
                    ])
                    .alignment(Alignment::Center)
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(EXP_CYAN))
                            .title(" Working Directory "),
                    );
                    frame.render_widget(p, r);
                }
                SubView::ConfirmReset => {
                    let r = centered_rect(64, 28, area);
                    frame.render_widget(Clear, r);
                    let p = Paragraph::new(vec![
                        Line::from(Span::styled(
                            "RESET ALL GAME PROGRESS?",
                            Style::default().fg(POKE_RED).add_modifier(Modifier::BOLD),
                        )),
                        Line::raw(""),
                        Line::from(Span::styled(
                            "This clears all caught Pokemon, Pokedex, EXP, Coins, and Streak",
                            Style::default().fg(SOFT_WHITE),
                        )),
                        Line::from(Span::styled(
                            "so you can pick a fresh starter (Settings & Connections are kept).",
                            Style::default().fg(MUTED),
                        )),
                        Line::raw(""),
                        Line::from(Span::styled(
                            "[y] Reset Game Progress   •   [Esc/n] Cancel",
                            Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                        )),
                    ])
                    .alignment(Alignment::Center)
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(POKE_RED))
                            .title(" Confirm Reset "),
                    );
                    frame.render_widget(p, r);
                }
            }
        })?;

        if event::poll(Duration::from_millis(60))?
            && let Event::Key(key) = event::read()?
        {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            match &mut subview {
                SubView::Box(st) => match st.handle_key(key, store, &snap, pokedex, config)? {
                    BoxAction::Close => subview = SubView::Menu,
                    BoxAction::TriggerEvolution(pending) => {
                        match GameEngine::complete_evolution(store, pokedex, &pending) {
                            Ok(evolved) => {
                                play_sfx(&config.audio, SfxKind::Evolution);
                                st.message =
                                    Some(format!("Congratulations! Evolved into {evolved}!"));
                            }
                            Err(err) => {
                                st.message = Some(err.to_string());
                            }
                        }
                    }
                    BoxAction::Mutated(_) | BoxAction::None => {}
                },
                SubView::Dex(st) => {
                    if st.handle_key(key, pokedex) {
                        subview = SubView::Menu;
                    }
                }
                SubView::Mart(st) => {
                    let (close, _) = st.handle_key(key, store);
                    if close {
                        subview = SubView::Menu;
                    }
                }
                SubView::CustomCmd(buf) => match key.code {
                    KeyCode::Esc => subview = SubView::Menu,
                    KeyCode::Backspace => {
                        buf.pop();
                    }
                    KeyCode::Enter => {
                        let trimmed = buf.trim().to_string();
                        if !trimmed.is_empty() {
                            let mut parts = trimmed.split_whitespace();
                            if let Some(prog) = parts.next() {
                                let args: Vec<String> = parts.map(String::from).collect();
                                return Ok(LauncherChoice::LaunchCli {
                                    provider: prog.to_string(),
                                    program: prog.to_string(),
                                    args,
                                    cwd: active_cwd,
                                });
                            }
                        }
                        subview = SubView::Menu;
                    }
                    KeyCode::Char(c) => buf.push(c),
                    _ => {}
                },
                SubView::ChangeDir(buf) => match key.code {
                    KeyCode::Esc => subview = SubView::Menu,
                    KeyCode::Backspace => {
                        buf.pop();
                    }
                    KeyCode::Enter => {
                        let candidate = expand_tilde(buf.trim());
                        if candidate.is_dir() {
                            active_cwd = candidate;
                            status_msg = Some(format!(
                                "Working directory set to {}",
                                active_cwd.display()
                            ));
                        } else {
                            status_msg = Some(format!(
                                "Directory not found: {}",
                                candidate.display()
                            ));
                        }
                        subview = SubView::Menu;
                    }
                    KeyCode::Char(c) => buf.push(c),
                    _ => {}
                },
                SubView::ConfirmReset => match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') => {
                        GameEngine::reset_save(store, paths, config, false)?;
                        return Ok(LauncherChoice::ResetRequested);
                    }
                    KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                        subview = SubView::Menu;
                    }
                    _ => {}
                },
                SubView::Menu => match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => return Ok(LauncherChoice::Quit),
                    KeyCode::Up | KeyCode::Char('k') => {
                        selected = selected.saturating_sub(1);
                        status_msg = None;
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if selected + 1 < menu_items.len() {
                            selected += 1;
                        }
                        status_msg = None;
                    }
                    KeyCode::Enter => {
                        let key_id = menu_items[selected].0.as_str();
                        match key_id {
                            "open_gui" => return Ok(LauncherChoice::LaunchGui),
                            "claude" | "codex" | "agy" | "gemini" => {
                                let bin = config.resolve_cli_bin(key_id);
                                if !is_cli_available(&bin) {
                                    status_msg = Some(format!(
                                        "'{bin}' was not found on PATH. Install it or set cli_bins.{key_id} in config.toml."
                                    ));
                                } else {
                                    return Ok(LauncherChoice::LaunchCli {
                                        provider: key_id.to_string(),
                                        program: bin,
                                        args: Vec::new(),
                                        cwd: active_cwd,
                                    });
                                }
                            }
                            "custom" => {
                                let default_shell = std::env::var("SHELL")
                                    .unwrap_or_else(|_| "zsh".to_string());
                                subview = SubView::CustomCmd(default_shell);
                            }
                            "cwd" => {
                                subview = SubView::ChangeDir(active_cwd.display().to_string());
                            }
                            "box" => subview = SubView::Box(BoxViewState::default()),
                            "dex" => subview = SubView::Dex(DexViewState::default()),
                            "mart" => subview = SubView::Mart(MartViewState::default()),
                            "card" => return Ok(LauncherChoice::PrintCard),
                            "pacing" => {
                                config.gameplay.pacing = match config.gameplay.pacing {
                                    PacingPreset::Fast => PacingPreset::Normal,
                                    PacingPreset::Normal => PacingPreset::Slow,
                                    PacingPreset::Slow => PacingPreset::Fast,
                                };
                                let _ = config.save(paths);
                                status_msg = Some(format!(
                                    "Saved EXP pacing: {}",
                                    config.gameplay.pacing.label()
                                ));
                            }
                            "audio" => {
                                config.audio.enabled = !config.audio.enabled;
                                let _ = config.save(paths);
                                if config.audio.enabled {
                                    play_sfx(&config.audio, SfxKind::LevelUp);
                                }
                                status_msg = Some(format!(
                                    "8-bit audio chimes: {}",
                                    if config.audio.enabled { "ON" } else { "OFF" }
                                ));
                            }
                            "reset" => subview = SubView::ConfirmReset,
                            "quit" => return Ok(LauncherChoice::Quit),
                            _ => {}
                        }
                    }
                    _ => {}
                },
            }
        }
    }
}

fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    }
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(raw)
}
