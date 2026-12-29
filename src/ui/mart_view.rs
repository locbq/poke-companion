use crate::config::AppConfig;
use crate::db::Store;
use crate::db::models::TrainerSnapshot;
use crate::game::GameEngine;
use crate::game::shop::{
    ItemCategory, SHOP_CATALOG, ShopItem, filtered_shop_items, format_coins, format_price,
};
use crate::ui::{EXP_CYAN, GB_GOLD, HP_GREEN, MUTED, POKE_RED, SOFT_WHITE, TerminalGuard};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use std::time::{Duration, Instant};

const STANDALONE_REV_POLL_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Default)]
pub struct MartViewState {
    pub selected: usize,
    pub category_filter: Option<ItemCategory>,
    pub message: Option<String>,
}

const MART_FILTER_TABS: [Option<ItemCategory>; 5] = [
    None,
    Some(ItemCategory::PokeBall),
    Some(ItemCategory::EvolutionStone),
    Some(ItemCategory::TradeItem),
    Some(ItemCategory::HeldItem),
];

impl MartViewState {
    pub fn visible_items(&self) -> Vec<&'static ShopItem> {
        filtered_shop_items(self.category_filter)
    }

    pub fn cycle_category(&mut self, forward: bool) {
        let cur_idx = MART_FILTER_TABS
            .iter()
            .position(|&c| c == self.category_filter)
            .unwrap_or(0);
        let next_idx = if forward {
            (cur_idx + 1) % MART_FILTER_TABS.len()
        } else {
            (cur_idx + MART_FILTER_TABS.len() - 1) % MART_FILTER_TABS.len()
        };
        self.category_filter = MART_FILTER_TABS[next_idx];
        self.selected = 0;
        self.message = None;
    }

    pub fn render(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        snap: &TrainerSnapshot,
        clear_bg: bool,
    ) {
        if clear_bg {
            frame.render_widget(Clear, area);
        }

        let outer = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(EXP_CYAN))
            .title(Span::styled(
                format!(
                    " POKEMART — Balance: {} PokeCoins ",
                    format_coins(snap.profile.pokecoins)
                ),
                Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
            ));
        let inner = outer.inner(area);
        frame.render_widget(outer, area);

        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(6),
                Constraint::Length(4),
                Constraint::Length(2),
            ])
            .split(inner);

        let mut tab_spans = Vec::new();
        for (i, tab) in MART_FILTER_TABS.iter().enumerate() {
            if i > 0 {
                tab_spans.push(Span::styled("  ", Style::default().fg(MUTED)));
            }
            let (label, count) = match tab {
                None => ("All", SHOP_CATALOG.len()),
                Some(cat) => (
                    cat.ascii_label(),
                    SHOP_CATALOG.iter().filter(|it| it.category == *cat).count(),
                ),
            };
            let active = *tab == self.category_filter;
            let text = if active {
                format!("[{label} ({count})]")
            } else {
                format!("{label} ({count})")
            };
            tab_spans.push(Span::styled(
                text,
                if active {
                    Style::default()
                        .fg(GB_GOLD)
                        .bg(Color::Rgb(46, 54, 74))
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(MUTED)
                },
            ));
        }
        let tabs_bar = Paragraph::new(Line::from(tab_spans))
            .alignment(Alignment::Center)
            .block(Block::default().borders(Borders::ALL).title(" Category "));
        frame.render_widget(tabs_bar, rows[0]);

        let visible = self.visible_items();
        if !visible.is_empty() && self.selected >= visible.len() {
            self.selected = visible.len() - 1;
        }

        let items: Vec<ListItem> = visible
            .iter()
            .map(|item| {
                let owned = snap.item_qty(item.key);
                let afford = snap.profile.pokecoins >= item.price;
                ListItem::new(Line::from(vec![
                    Span::styled(
                        format!("{:<16}", item.name),
                        Style::default().fg(SOFT_WHITE).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{:>6}  ", format_price(item.price)),
                        Style::default().fg(if afford { GB_GOLD } else { POKE_RED }),
                    ),
                    Span::styled(
                        format!("(Owned: {owned})"),
                        Style::default().fg(if owned > 0 { HP_GREEN } else { MUTED }),
                    ),
                ]))
            })
            .collect();

        let mut list_state = ListState::default();
        if !visible.is_empty() {
            list_state.select(Some(self.selected));
        }
        let list = List::new(items)
            .block(Block::default().borders(Borders::ALL).title(" Items "))
            .highlight_style(
                Style::default()
                    .bg(Color::Rgb(46, 54, 74))
                    .fg(GB_GOLD)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶ ");
        frame.render_stateful_widget(list, rows[1], &mut list_state);

        if let Some(item) = visible.get(self.selected) {
            let cat = item.category.badge_label();
            let desc = Paragraph::new(vec![
                Line::from(vec![
                    Span::styled(
                        item.name,
                        Style::default().fg(GB_GOLD).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("  [{cat}]"), Style::default().fg(EXP_CYAN)),
                ]),
                Line::from(Span::styled(item.description, Style::default().fg(SOFT_WHITE))),
            ])
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true })
            .block(Block::default().borders(Borders::ALL).title(" Info "));
            frame.render_widget(desc, rows[2]);
        }

        let footer = if let Some(ref msg) = self.message {
            Line::from(Span::styled(msg.clone(), Style::default().fg(GB_GOLD)))
        } else {
            Line::from(Span::styled(
                "[Tab/←→] Category  •  [Enter] x1  •  [5] x5  •  [0] x10  •  [Esc/q] Back",
                Style::default().fg(MUTED),
            ))
        };
        frame.render_widget(Paragraph::new(footer).alignment(Alignment::Center), rows[3]);
    }

    /// Returns `(should_close, did_mutate)`.
    pub fn handle_key(&mut self, key: KeyEvent, store: &mut Store) -> (bool, bool) {
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c' | 'C'))
        {
            return (true, false);
        }
        let visible = self.visible_items();
        if !visible.is_empty() && self.selected >= visible.len() {
            self.selected = visible.len() - 1;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return (true, false),
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                self.cycle_category(true);
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                self.cycle_category(false);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                self.message = None;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.selected + 1 < visible.len() {
                    self.selected += 1;
                }
                self.message = None;
            }
            KeyCode::Enter => {
                if let Some(item) = visible.get(self.selected) {
                    match GameEngine::buy_item_detailed(store, item.key, 1) {
                        Ok((rem, bonus_premier)) => {
                            let bonus = if bonus_premier > 0 {
                                format!(" (+{bonus_premier}x free Premier Ball!)")
                            } else {
                                String::new()
                            };
                            self.message = Some(format!(
                                "Bought 1x {}!{bonus} ({} left)",
                                item.name,
                                format_price(rem)
                            ));
                            return (false, true);
                        }
                        Err(e) => self.message = Some(e.to_string()),
                    }
                }
            }
            KeyCode::Char('5') => {
                if let Some(item) = visible.get(self.selected) {
                    match GameEngine::buy_item_detailed(store, item.key, 5) {
                        Ok((rem, bonus_premier)) => {
                            let bonus = if bonus_premier > 0 {
                                format!(" (+{bonus_premier}x free Premier Ball!)")
                            } else {
                                String::new()
                            };
                            self.message = Some(format!(
                                "Bought 5x {}!{bonus} ({} left)",
                                item.name,
                                format_price(rem)
                            ));
                            return (false, true);
                        }
                        Err(e) => self.message = Some(e.to_string()),
                    }
                }
            }
            KeyCode::Char('0') => {
                if let Some(item) = visible.get(self.selected) {
                    match GameEngine::buy_item_detailed(store, item.key, 10) {
                        Ok((rem, bonus_premier)) => {
                            let bonus = if bonus_premier > 0 {
                                format!(" (+{bonus_premier}x free Premier Ball!)")
                            } else {
                                String::new()
                            };
                            self.message = Some(format!(
                                "Bought 10x {}!{bonus} ({} left)",
                                item.name,
                                format_price(rem)
                            ));
                            return (false, true);
                        }
                        Err(e) => self.message = Some(e.to_string()),
                    }
                }
            }
            _ => {}
        }
        (false, false)
    }
}

fn poll_standalone_revision(
    store: &Store,
    snap: &mut TrainerSnapshot,
    known_revision: &mut i64,
    last_rev_poll: &mut Instant,
    now: Instant,
) -> Result<bool> {
    if now.duration_since(*last_rev_poll) < STANDALONE_REV_POLL_INTERVAL {
        return Ok(false);
    }
    *last_rev_poll = now;
    let rev = store.revision()?;
    if rev != *known_revision {
        *snap = store.load_snapshot()?;
        *known_revision = snap.profile.revision;
        return Ok(true);
    }
    Ok(false)
}

pub fn run_standalone_mart(store: &mut Store, _config: &AppConfig) -> Result<()> {
    let mut guard = TerminalGuard::enter()?;
    let mut state = MartViewState::default();
    let mut snap = store.load_snapshot()?;
    let mut known_revision = snap.profile.revision;
    let mut last_rev_poll = Instant::now();
    let mut dirty = true;

    loop {
        if dirty {
            guard.terminal.draw(|frame| {
                state.render(frame, frame.area(), &snap, false);
            })?;
            dirty = false;
        }

        let wait = STANDALONE_REV_POLL_INTERVAL
            .saturating_sub(last_rev_poll.elapsed())
            .clamp(Duration::from_millis(25), Duration::from_millis(250));
        if event::poll(wait)? {
            match event::read()? {
                Event::Resize(_, _) => {
                    dirty = true;
                }
                Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
                    dirty = true;
                    let (close, mutated) = state.handle_key(key, store);
                    if close {
                        return Ok(());
                    }
                    if mutated {
                        snap = store.load_snapshot()?;
                        known_revision = snap.profile.revision;
                        last_rev_poll = Instant::now();
                    }
                }
                _ => {}
            }
        }

        if poll_standalone_revision(
            store,
            &mut snap,
            &mut known_revision,
            &mut last_rev_poll,
            Instant::now(),
        )? {
            dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn standalone_mart_revision_poll_reloads_only_on_revision_change() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("save.db");
        let store = Store::open(&db_path, "Green").unwrap();

        let mut snap = store.load_snapshot().unwrap();
        let initial_coins = snap.profile.pokecoins;
        let mut known_rev = snap.profile.revision;
        let t0 = Instant::now();
        let mut last_poll = t0;

        // Unchanged revision at 500ms -> no reload
        let t1 = t0 + STANDALONE_REV_POLL_INTERVAL;
        assert!(
            !poll_standalone_revision(&store, &mut snap, &mut known_rev, &mut last_poll, t1)
                .unwrap()
        );
        assert_eq!(snap.profile.pokecoins, initial_coins);

        // External purchase bumps revision
        let mut external = Store::open(&db_path, "Green").unwrap();
        GameEngine::buy_item(&mut external, "poke_ball", 1).unwrap();

        // Revision change detected on next 500ms poll
        let t2 = t1 + STANDALONE_REV_POLL_INTERVAL;
        assert!(
            poll_standalone_revision(&store, &mut snap, &mut known_rev, &mut last_poll, t2)
                .unwrap()
        );
        assert!(snap.profile.pokecoins < initial_coins);
        assert_eq!(known_rev, snap.profile.revision);
    }

    #[test]
    fn mart_ctrl_c_closes_cleanly() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("save.db");
        let mut store = Store::open(&db_path, "Green").unwrap();
        let mut state = MartViewState::default();

        let (close, mutated) =
            state.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), &mut store);
        assert!(close);
        assert!(!mutated);
    }

    #[test]
    fn mart_category_tabs_filter_and_buy_trade_item() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("save.db");
        let mut store = Store::open(&db_path, "Red").unwrap();
        store
            .transact(|tx| crate::db::set_meta(tx, "pokecoins", "10000"))
            .unwrap();

        let mut state = MartViewState::default();
        assert_eq!(state.category_filter, None);
        assert_eq!(state.visible_items().len(), 49);

        // Tab -> PokeBall (26), buy x10 Poke Balls via [0] -> earns 1 free Premier Ball!
        state.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &mut store);
        assert_eq!(state.category_filter, Some(ItemCategory::PokeBall));
        assert_eq!(state.visible_items().len(), 26);
        let (close0, mutated0) =
            state.handle_key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE), &mut store);
        assert!(!close0);
        assert!(mutated0);
        let snap0 = store.load_snapshot().unwrap();
        assert_eq!(snap0.item_qty("poke_ball"), 10);
        assert_eq!(snap0.item_qty("premier_ball"), 1);
        assert_eq!(snap0.profile.pokecoins, 8000);
        assert!(
            state
                .message
                .as_deref()
                .is_some_and(|m| m.contains("Premier Ball"))
        );

        state.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &mut store);
        assert_eq!(state.category_filter, Some(ItemCategory::EvolutionStone));
        assert_eq!(state.visible_items().len(), 7);

        state.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &mut store);
        assert_eq!(state.category_filter, Some(ItemCategory::TradeItem));
        let trade_items = state.visible_items();
        assert_eq!(trade_items.len(), 15);
        assert_eq!(trade_items[0].key, "link_cable");
        assert_eq!(trade_items[1].key, "kings_rock");

        // Move down to King's Rock (index 1) and buy x1
        state.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &mut store);
        let (close, mutated) =
            state.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &mut store);
        assert!(!close);
        assert!(mutated);
        let snap = store.load_snapshot().unwrap();
        assert_eq!(snap.item_qty("kings_rock"), 1);
        assert_eq!(snap.profile.pokecoins, 5500);

        // Tab -> HeldItem (1), Tab -> All (26), Left wraps back to HeldItem (1)
        state.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &mut store);
        assert_eq!(state.category_filter, Some(ItemCategory::HeldItem));
        assert_eq!(state.visible_items().len(), 1);
        assert_eq!(state.selected, 0);

        state.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &mut store);
        assert_eq!(state.category_filter, None);

        state.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), &mut store);
        assert_eq!(state.category_filter, Some(ItemCategory::HeldItem));
    }
}
