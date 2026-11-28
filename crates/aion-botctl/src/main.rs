//! Live terminal view of the bots of a running `aion-bot --api 127.0.0.1:7878`.
//!
//! Tab 1 lists every bot (filter with `/`, sort with `s`, race/class quick filters `r`/`c`) with
//! the selected bot's details beside it; tab 2 adds up the time the bots spent per activity.

mod http;
mod model;
mod ui;

use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aion_botview::BotSummary;
use clap::Parser;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::widgets::TableState;

use crate::http::{Snapshot, Wants};
use crate::model::{cycle, distinct, Filter, GroupBy, Quick, SortKey};

#[derive(Debug, Parser)]
#[command(about = "Live view of the bots of a running aion-bot (start it with --api)")]
struct Args {
    /// The address aion-bot's `--api` listens on.
    #[arg(long, default_value = "127.0.0.1:7878", env = "AION_BOT_API")]
    api: String,
    /// Milliseconds between updates.
    #[arg(long, default_value_t = 1000)]
    every_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Bots,
    Time,
}

#[derive(Debug, Default)]
pub struct App {
    pub addr: String,
    pub tab: Tab,
    pub filter_line: String,
    pub filter: Filter,
    /// Typing in the filter line, and the line before (Esc puts it back).
    pub editing: Option<String>,
    pub quick: Quick,
    pub sort: SortKey,
    pub reverse: bool,
    pub table: TableState,
    /// The selected bot by index (kept while rows move).
    pub selected: Option<u32>,
    pub show_detail: bool,
    pub detail_scroll: u16,
    pub group_by: GroupBy,
    /// Apply the Bots tab's filters to the time totals.
    pub time_filtered: bool,
    pub group_sel: usize,
    /// Rows the bot table had at the last draw (for paging).
    pub page: usize,
}

impl App {
    fn new(addr: String) -> Self {
        Self { addr, show_detail: true, page: 20, ..Default::default() }
    }

    /// The bots shown: filtered and sorted.
    pub fn visible(&self, bots: &[BotSummary]) -> Vec<BotSummary> {
        let mut v: Vec<BotSummary> = bots.iter().filter(|b| self.quick.matches(b) && self.filter.matches(b)).cloned().collect();
        model::sort(&mut v, self.sort, self.reverse);
        v
    }

    /// Keeps the selection on the same bot, else the nearest row.
    pub fn sync_selection(&mut self, rows: &[BotSummary]) {
        if rows.is_empty() {
            self.table.select(None);
            self.selected = None;
            return;
        }
        let row = self
            .selected
            .and_then(|i| rows.iter().position(|b| b.index == i))
            .unwrap_or_else(|| self.table.selected().unwrap_or(0).min(rows.len() - 1));
        self.table.select(Some(row));
        self.selected = Some(rows[row].index);
    }

    fn move_selection(&mut self, rows: &[BotSummary], by: isize) {
        if rows.is_empty() {
            return;
        }
        let now = self.table.selected().unwrap_or(0) as isize;
        let row = now.saturating_add(by).clamp(0, rows.len() as isize - 1) as usize;
        self.table.select(Some(row));
        self.selected = Some(rows[row].index);
        self.detail_scroll = 0;
    }

    /// Handles a key; false to quit.
    fn key(&mut self, k: KeyEvent, snap: &Snapshot) -> bool {
        if let Some(before) = &self.editing {
            match k.code {
                KeyCode::Esc => {
                    self.filter_line = before.clone();
                    self.editing = None;
                }
                KeyCode::Enter => self.editing = None,
                KeyCode::Backspace => {
                    self.filter_line.pop();
                }
                KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => self.filter_line.push(c),
                _ => {}
            }
            self.filter = Filter::parse(&self.filter_line);
            return true;
        }
        let rows = self.visible(&snap.bots);
        let groups = if self.tab == Tab::Time { ui::time_groups(self, snap).len() } else { 0 };
        match k.code {
            KeyCode::Char('q') => return false,
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return false,
            KeyCode::Tab | KeyCode::BackTab => self.tab = if self.tab == Tab::Bots { Tab::Time } else { Tab::Bots },
            KeyCode::Char('1') => self.tab = Tab::Bots,
            KeyCode::Char('2') => self.tab = Tab::Time,
            KeyCode::Char('/') => self.editing = Some(self.filter_line.clone()),
            KeyCode::Char('r') => self.quick.race = cycle(&self.quick.race, &distinct(&snap.bots, |b| &b.race)),
            KeyCode::Char('c') => self.quick.class = cycle(&self.quick.class, &distinct(&snap.bots, |b| &b.class)),
            KeyCode::Esc => {
                self.quick = Quick::default();
                self.filter_line.clear();
                self.filter = Filter::default();
            }
            KeyCode::Char('s') => self.sort = self.sort.next(),
            KeyCode::Char('S') => self.reverse = !self.reverse,
            KeyCode::Char('d') => self.show_detail = !self.show_detail,
            KeyCode::Char(']') => self.detail_scroll = self.detail_scroll.saturating_add(3),
            KeyCode::Char('[') => self.detail_scroll = self.detail_scroll.saturating_sub(3),
            KeyCode::Char('g') => {
                self.group_by = self.group_by.next();
                self.group_sel = 0;
            }
            KeyCode::Char('f') => self.time_filtered = !self.time_filtered,
            KeyCode::Up | KeyCode::Char('k') | KeyCode::Down | KeyCode::Char('j') | KeyCode::PageUp | KeyCode::PageDown | KeyCode::Home | KeyCode::End => {
                let page = self.page.max(1) as isize;
                let by = match k.code {
                    KeyCode::Up | KeyCode::Char('k') => -1,
                    KeyCode::Down | KeyCode::Char('j') => 1,
                    KeyCode::PageUp => -page,
                    KeyCode::PageDown => page,
                    KeyCode::Home => isize::MIN / 2,
                    _ => isize::MAX / 2,
                };
                if self.tab == Tab::Bots {
                    self.move_selection(&rows, by);
                } else if groups > 0 {
                    self.group_sel = (self.group_sel as isize).saturating_add(by).clamp(0, groups as isize - 1) as usize;
                }
            }
            _ => {}
        }
        true
    }
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let snap = Arc::new(Mutex::new(Snapshot::default()));
    let wants = Arc::new(Wants::default());
    wants.selected.store(u32::MAX, Relaxed);
    http::spawn_poller(args.api.clone(), Duration::from_millis(args.every_ms.max(200)), wants.clone(), snap.clone());

    let mut app = App::new(args.api.clone());
    let mut terminal = ratatui::init();
    let result = (|| -> anyhow::Result<()> {
        loop {
            {
                let s = snap.lock().unwrap_or_else(|e| e.into_inner());
                let rows = app.visible(&s.bots);
                app.sync_selection(&rows);
                terminal.draw(|f| ui::draw(f, &mut app, &s, &rows))?;
            }
            let selected = if app.show_detail && app.tab == Tab::Bots { app.selected.unwrap_or(u32::MAX) } else { u32::MAX };
            wants.selected.store(selected, Relaxed);
            wants.time.store(app.tab == Tab::Time, Relaxed);
            if event::poll(Duration::from_millis(200))? {
                if let Event::Key(k) = event::read()? {
                    if k.kind == KeyEventKind::Press {
                        let s = snap.lock().unwrap_or_else(|e| e.into_inner());
                        if !app.key(k, &s) {
                            return Ok(());
                        }
                    }
                }
            }
        }
    })();
    ratatui::restore();
    result
}
