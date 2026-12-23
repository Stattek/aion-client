//! Live terminal view of the bots of a running `aion-bot --api 127.0.0.1:7878`.
//!
//! Tab 1 lists every bot (filter with `/`, sort with `s`, race/class quick filters `r`/`c`) with
//! the selected bot's details beside it; tab 2 adds up the time the bots spent per activity; tab 3
//! is a live map.

mod art;
mod http;
mod logo;
mod model;
mod places;
mod theme;
mod tracker;
mod ui;
mod world;

use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aion_botview::BotSummary;
use clap::Parser;
use ratatui::crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::crossterm::execute;
use ratatui::layout::{Position, Rect};
use ratatui::widgets::TableState;

use crate::http::{Snapshot, Wants};
use crate::model::{cycle, distinct, Filter, GroupBy, Quick, SortKey};
use crate::tracker::Tracker;
use crate::world::World;

/// The opening screen stays this long, however fast the bots answer.
const INTRO: Duration = Duration::from_millis(1800);
/// No answer for this long: the opening screen again, until a key puts the last data back.
const GONE: Duration = Duration::from_secs(10);

#[derive(Debug, Parser)]
#[command(about = "Live view of the bots of a running aion-bot (start it with --api)")]
struct Args {
    /// The address aion-bot's `--api` listens on.
    #[arg(long, default_value = "127.0.0.1:7878", env = "AION_BOT_API")]
    api: String,
    /// Milliseconds between updates.
    #[arg(long, default_value_t = 1000)]
    every_ms: u64,
    /// Nothing moves or fades, and no opening screen once the bots answer.
    #[arg(long)]
    no_animation: bool,
    /// Leave the mouse to the terminal (to select text without holding Shift).
    #[arg(long)]
    no_mouse: bool,
    /// Pictures of the maps for the World tab (made by aion-map-images).
    #[arg(long, default_value = "maps", env = "AION_MAPS")]
    maps: std::path::PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Bots,
    Time,
    World,
}

impl Tab {
    pub const ALL: [Tab; 3] = [Tab::Bots, Tab::Time, Tab::World];

    /// `by` tabs on, from the last to the first again if `round`.
    fn step(self, by: isize, round: bool) -> Self {
        let n = Self::ALL.len() as isize;
        let to = Self::ALL.iter().position(|t| *t == self).unwrap_or(0) as isize + by;
        Self::ALL[if round { to.rem_euclid(n) } else { to.clamp(0, n - 1) } as usize]
    }
}

/// What the detail panel shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DetailTab {
    #[default]
    Overview,
    Group,
    Effects,
    History,
}

impl DetailTab {
    pub const ALL: [DetailTab; 4] = [DetailTab::Overview, DetailTab::Group, DetailTab::Effects, DetailTab::History];

    fn step(self, by: usize) -> Self {
        let i = Self::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Self::ALL[(i + by) % Self::ALL.len()]
    }
}

/// A window over the tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overlay {
    Help,
    Attention,
}

/// What a place on the screen does when clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Tab(Tab),
    Detail(DetailTab),
    /// The detail panel (for the wheel).
    Panel,
    Sort(SortKey),
    /// Rows of the bot table, of the time tab's groups: the first one shown.
    Rows(usize),
    Groups(usize),
    /// To this bot.
    Bot(u32),
    Open(Overlay),
    /// The World tab: its map (for the wheel), a map in the list, a bot, an X by its death.
    World,
    Map(u32),
    Spot(u32),
    Marker(usize),
    /// An open window (for the wheel).
    Window,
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
    pub tracker: Tracker,
    pub detail_tab: DetailTab,
    pub overlay: Option<Overlay>,
    /// The bot selected in the attention list, and how far the help is scrolled.
    pub attention: Option<u32>,
    pub help_scroll: u16,
    /// What can be clicked, as of the last draw; later ones lie on top.
    pub hits: Vec<(Rect, Hit)>,
    pub animate: bool,
    /// Up to when the opening screen shows (`None`: it is over).
    pub intro: Option<Instant>,
    /// The "no bots" screen was put away (until they answer again).
    pub dismissed: bool,
    pub started: Option<Instant>,
    pub world: World,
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

    /// Keeps the selection on the same bot, else the nearest row. The World tab can do without one.
    pub fn sync_selection(&mut self, rows: &[BotSummary]) {
        if rows.is_empty() {
            self.table.select(None);
            self.selected = None;
            return;
        }
        if self.tab == Tab::World && self.selected.is_none() {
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

    /// Whether the opening screen shows: at the start, and while there are no bots to be reached.
    pub fn splash(&self, snap: &Snapshot, now: Instant) -> bool {
        let gone = snap.fetched_at.is_none_or(|t| snap.error.is_some() && now.duration_since(t) > GONE);
        self.intro.is_some_and(|t| now < t) || (gone && !self.dismissed)
    }

    /// Selects this bot on the Bots tab, without the filters if they hide it.
    fn go_to(&mut self, index: u32, snap: &Snapshot) {
        self.tab = Tab::Bots;
        self.overlay = None;
        if !self.visible(&snap.bots).iter().any(|b| b.index == index) {
            self.clear_filters();
        }
        self.selected = Some(index);
        self.detail_scroll = 0;
    }

    fn clear_filters(&mut self) {
        self.quick = Quick::default();
        self.filter_line.clear();
        self.filter = Filter::default();
    }

    fn open(&mut self, o: Overlay) {
        self.overlay = Some(o);
        self.attention = None;
        self.help_scroll = 0;
    }

    fn sort_by(&mut self, key: SortKey) {
        self.reverse = self.sort == key && !self.reverse;
        self.sort = key;
    }

    /// Moves in the open window.
    fn move_overlay(&mut self, by: isize, snap: &Snapshot) {
        if self.overlay == Some(Overlay::Help) {
            self.help_scroll = (self.help_scroll as isize).saturating_add(by).clamp(0, 200) as u16;
            return;
        }
        let list: Vec<u32> = self.tracker.attention(&snap.bots, Instant::now()).iter().map(|(b, _)| b.index).collect();
        if list.is_empty() {
            return;
        }
        let i = self.attention.and_then(|a| list.iter().position(|b| *b == a)).unwrap_or(0) as isize;
        self.attention = Some(list[i.saturating_add(by).clamp(0, list.len() as isize - 1) as usize]);
    }

    /// Handles a click or the wheel.
    fn mouse(&mut self, m: MouseEvent, snap: &Snapshot) {
        match m.kind {
            MouseEventKind::Drag(MouseButton::Left) => return self.world.drag(m.column, m.row),
            MouseEventKind::Up(_) => return self.world.let_go(),
            _ => {}
        }
        let at = Position::new(m.column, m.row);
        let hit = self.hits.iter().rev().find(|(r, _)| r.contains(at)).copied();
        let wheel: isize = match m.kind {
            MouseEventKind::ScrollDown => 3,
            MouseEventKind::ScrollUp => -3,
            MouseEventKind::Down(MouseButton::Left) => 0,
            _ => return,
        };
        if wheel != 0 {
            if self.overlay.is_some() {
                self.move_overlay(wheel.signum(), snap);
            } else {
                match hit {
                    Some((_, Hit::Panel | Hit::Detail(_))) => self.detail_scroll = self.detail_scroll.saturating_add_signed(wheel as i16),
                    Some((_, Hit::World | Hit::Spot(_) | Hit::Marker(_))) if self.tab == Tab::World => self.zoom_at(wheel, m.column, m.row),
                    Some((_, Hit::Rows(_) | Hit::Sort(_))) => self.move_selection(&self.visible(&snap.bots), wheel),
                    _ => {}
                }
            }
            return;
        }
        if let Some((_, Hit::World | Hit::Spot(_) | Hit::Marker(_))) = hit {
            self.world.hold(m.column, m.row);
        }
        let row = |r: Rect, first: usize| first + (m.row - r.y) as usize;
        match hit {
            Some((_, Hit::Tab(t))) => self.tab = t,
            Some((_, Hit::Detail(t))) => {
                self.detail_tab = t;
                self.detail_scroll = 0;
            }
            Some((_, Hit::Sort(key))) => self.sort_by(key),
            Some((r, Hit::Rows(first))) => {
                if let Some(b) = self.visible(&snap.bots).get(row(r, first)) {
                    self.selected = Some(b.index);
                    self.detail_scroll = 0;
                }
            }
            // (`draw_time` keeps it within the groups)
            Some((r, Hit::Groups(first))) => self.group_sel = row(r, first),
            Some((_, Hit::Bot(index))) => self.go_to(index, snap),
            Some((_, Hit::Open(o))) => self.open(o),
            Some((_, Hit::Map(map))) => self.show_map(map),
            Some((_, Hit::Spot(index))) => {
                self.world.tour = false;
                self.show_on_map(index, snap);
            }
            Some((_, Hit::Marker(death))) => self.select_marker(death),
            // a click beside an open window closes it
            None if self.overlay.is_some() => self.overlay = None,
            Some((_, Hit::Panel | Hit::Window | Hit::World)) | None => {}
        }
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
        if self.overlay.is_some() {
            match k.code {
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return false,
                KeyCode::Esc | KeyCode::Char('q') => self.overlay = None,
                KeyCode::Char('?') => self.overlay = if self.overlay == Some(Overlay::Help) { None } else { Some(Overlay::Help) },
                KeyCode::Char('!') => self.overlay = if self.overlay == Some(Overlay::Attention) { None } else { Some(Overlay::Attention) },
                KeyCode::Enter if self.overlay == Some(Overlay::Attention) => {
                    self.move_overlay(0, snap); // (the first one, before any move)
                    match self.attention {
                        Some(index) => self.go_to(index, snap),
                        None => self.overlay = None,
                    }
                }
                _ => {
                    if let Some(by) = self.motion(k) {
                        self.move_overlay(by, snap);
                    }
                }
            }
            return true;
        }
        let rows = self.visible(&snap.bots);
        if self.tab == Tab::World {
            // (before the arrows without Shift move the selection)
            let pan = match k.code {
                KeyCode::Left => 'H',
                KeyCode::Down => 'J',
                KeyCode::Up => 'K',
                KeyCode::Right => 'L',
                _ => ' ',
            };
            if pan != ' ' && k.modifiers.contains(KeyModifiers::SHIFT) {
                self.world_key(pan, &rows, snap);
                return true;
            }
        }
        let groups = if self.tab == Tab::Time { ui::time_groups(self, snap).len() } else { 0 };
        if let Some(by) = self.motion(k) {
            match self.tab {
                Tab::Bots => self.move_selection(&rows, by),
                Tab::World => self.move_on_map(&rows, by),
                Tab::Time if groups > 0 => self.group_sel = (self.group_sel as isize).saturating_add(by).clamp(0, groups as isize - 1) as usize,
                Tab::Time => {}
            }
            return true;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if self.tab == Tab::World && !ctrl {
            match k.code {
                KeyCode::Char(c) if self.world_key(c, &rows, snap) => return true,
                KeyCode::Enter => {
                    let died = self.world.marker.and_then(|m| self.fallen(snap).get(m)).map(|f| f.d.index);
                    if let Some(index) = died.or(self.selected) {
                        self.go_to(index, snap);
                    }
                    return true;
                }
                _ => {}
            }
        }
        match k.code {
            KeyCode::Char('q') => return false,
            KeyCode::Char('c') if ctrl => return false,
            // detail panel: one line (vim Ctrl-e / Ctrl-y), or three
            KeyCode::Char('e') if ctrl => self.detail_scroll = self.detail_scroll.saturating_add(1),
            KeyCode::Char('y') if ctrl => self.detail_scroll = self.detail_scroll.saturating_sub(1),
            KeyCode::Char('J') | KeyCode::Char(']') => self.detail_scroll = self.detail_scroll.saturating_add(3),
            KeyCode::Char('K') | KeyCode::Char('[') => self.detail_scroll = self.detail_scroll.saturating_sub(3),
            _ if ctrl => {}
            KeyCode::Tab => self.tab = self.tab.step(1, true),
            KeyCode::BackTab => self.tab = self.tab.step(-1, true),
            KeyCode::Char('h') | KeyCode::Left => self.tab = self.tab.step(-1, false),
            KeyCode::Char('l') | KeyCode::Right => self.tab = self.tab.step(1, false),
            KeyCode::Char('1') => self.tab = Tab::Bots,
            KeyCode::Char('2') => self.tab = Tab::Time,
            KeyCode::Char('3') => self.tab = Tab::World,
            KeyCode::Char('/') => self.editing = Some(self.filter_line.clone()),
            KeyCode::Char('r') => self.quick.race = cycle(&self.quick.race, &distinct(&snap.bots, |b| &b.race)),
            KeyCode::Char('c') => self.quick.class = cycle(&self.quick.class, &distinct(&snap.bots, |b| &b.class)),
            KeyCode::Esc if self.tab == Tab::World && self.unselect() => {}
            KeyCode::Esc => self.clear_filters(),
            KeyCode::Char('?') => self.open(Overlay::Help),
            KeyCode::Char('!') => self.open(Overlay::Attention),
            KeyCode::Char('v') | KeyCode::Char('V') => {
                self.detail_tab = self.detail_tab.step(if k.code == KeyCode::Char('v') { 1 } else { 3 });
                self.detail_scroll = 0;
                self.show_detail = true;
            }
            KeyCode::Char('s') => self.sort = self.sort.next(),
            KeyCode::Char('S') => self.reverse = !self.reverse,
            KeyCode::Char('d') => self.show_detail = !self.show_detail,
            KeyCode::Char('b') => {
                self.group_by = self.group_by.next();
                self.group_sel = 0;
            }
            KeyCode::Char('f') => self.time_filtered = !self.time_filtered,
            _ => {}
        }
        true
    }

    /// How many rows a key moves the selection (vim-style and arrows), if it is a move.
    fn motion(&self, k: KeyEvent) -> Option<isize> {
        let page = self.page.max(1) as isize;
        let half = (page / 2).max(1);
        const TOP: isize = isize::MIN / 2;
        const BOTTOM: isize = isize::MAX / 2;
        if k.modifiers.contains(KeyModifiers::CONTROL) {
            return match k.code {
                KeyCode::Char('d') => Some(half),
                KeyCode::Char('u') => Some(-half),
                KeyCode::Char('f') => Some(page),
                KeyCode::Char('b') => Some(-page),
                KeyCode::Char('n') => Some(1),
                KeyCode::Char('p') => Some(-1),
                _ => None,
            };
        }
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => Some(-1),
            KeyCode::Down | KeyCode::Char('j') => Some(1),
            KeyCode::PageUp => Some(-page),
            KeyCode::PageDown => Some(page),
            KeyCode::Home | KeyCode::Char('g') => Some(TOP),
            KeyCode::End | KeyCode::Char('G') => Some(BOTTOM),
            _ => None,
        }
    }
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    theme::init(std::env::var("COLORTERM").ok().as_deref());
    let snap = Arc::new(Mutex::new(Snapshot::default()));
    let wants = Arc::new(Wants::default());
    wants.selected.store(u32::MAX, Relaxed);
    let wake = http::spawn_poller(args.api.clone(), Duration::from_millis(args.every_ms.max(200)), wants.clone(), snap.clone());

    let mut app = App::new(args.api.clone());
    let started = Instant::now();
    app.started = Some(started);
    app.animate = !args.no_animation;
    app.world.art_dir = args.maps;
    app.intro = app.animate.then_some(started + INTRO);
    let mut terminal = ratatui::init();
    if !args.no_mouse {
        // (ratatui's own hook puts the rest of the terminal back)
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = execute!(std::io::stdout(), DisableMouseCapture);
            hook(info);
        }));
        let _ = execute!(std::io::stdout(), EnableMouseCapture);
    }
    let mut taken = None;
    let result = (|| -> anyhow::Result<()> {
        loop {
            let now = Instant::now();
            let splash = {
                let s = snap.lock().unwrap_or_else(|e| e.into_inner());
                if s.fetched_at != taken {
                    taken = s.fetched_at;
                    app.tracker.update(&s, now);
                    app.world.see(&s.bots, now);
                }
                if s.error.is_none() && s.fetched_at.is_some() {
                    app.dismissed = false;
                }
                let rows = app.visible(&s.bots);
                app.sync_selection(&rows);
                terminal.draw(|f| ui::draw(f, &mut app, &s, &rows, now))?;
                app.splash(&s, now)
            };
            let selected = if app.show_detail && app.tab == Tab::Bots { app.selected.unwrap_or(u32::MAX) } else { u32::MAX };
            let time = app.tab == Tab::Time;
            let map = app.world.map.filter(|_| app.tab == Tab::World).unwrap_or(0);
            if (wants.selected.swap(selected, Relaxed) != selected) | (wants.time.swap(time, Relaxed) != time) | (wants.map.swap(map, Relaxed) != map) {
                let _ = wake.send(());
            }
            let moving = app.animate && (splash || app.tracker.pulsing(now) || app.tab == Tab::World);
            if !event::poll(Duration::from_millis(if moving { 60 } else { 200 }))? {
                continue;
            }
            // (all that waits, then one draw: the wheel sends many)
            loop {
                let s = snap.lock().unwrap_or_else(|e| e.into_inner());
                match event::read()? {
                    Event::Key(k) if k.kind == KeyEventKind::Press => {
                        if app.splash(&s, now) {
                            let ctrl_c = k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL);
                            if k.code == KeyCode::Char('q') || ctrl_c {
                                return Ok(());
                            }
                            (app.intro, app.dismissed) = (None, true);
                        } else if !app.key(k, &s) {
                            return Ok(());
                        }
                    }
                    Event::Mouse(m) if !app.splash(&s, now) => app.mouse(m, &s),
                    _ => {}
                }
                drop(s);
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
    })();
    if !args.no_mouse {
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
    }
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(app: &mut App, snap: &Snapshot, code: KeyCode, modifiers: KeyModifiers) -> bool {
        let rows = app.visible(&snap.bots);
        app.sync_selection(&rows);
        app.key(KeyEvent::new(code, modifiers), snap)
    }

    /// Vim motions move the selection; `b` groups the time tab; `h`/`l` pick tabs; `q` quits.
    #[test]
    fn vim_keys() {
        let snap = Snapshot { bots: (0..50).map(|i| BotSummary { index: i, ..Default::default() }).collect(), ..Default::default() };
        let mut app = App::new(String::new());
        app.page = 10;
        let none = KeyModifiers::NONE;
        let ctrl = KeyModifiers::CONTROL;
        press(&mut app, &snap, KeyCode::Char('G'), KeyModifiers::SHIFT);
        assert_eq!(app.selected, Some(49));
        press(&mut app, &snap, KeyCode::Char('g'), none);
        assert_eq!(app.selected, Some(0));
        press(&mut app, &snap, KeyCode::Char('d'), ctrl);
        assert_eq!(app.selected, Some(5), "half a page");
        press(&mut app, &snap, KeyCode::Char('f'), ctrl);
        assert_eq!(app.selected, Some(15), "a page");
        press(&mut app, &snap, KeyCode::Char('u'), ctrl);
        press(&mut app, &snap, KeyCode::Char('k'), none);
        assert_eq!(app.selected, Some(9));
        assert!(app.show_detail, "Ctrl-d is a motion, not the detail toggle");
        assert!(!app.time_filtered, "Ctrl-f is a motion, not the filter toggle");
        press(&mut app, &snap, KeyCode::Char('l'), none);
        assert_eq!(app.tab, Tab::Time);
        press(&mut app, &snap, KeyCode::Char('b'), none);
        assert_eq!(app.group_by, GroupBy::Race);
        press(&mut app, &snap, KeyCode::Char('h'), none);
        assert_eq!(app.tab, Tab::Bots);
        press(&mut app, &snap, KeyCode::Char('J'), KeyModifiers::SHIFT);
        assert_eq!(app.detail_scroll, 3);
        assert!(!press(&mut app, &snap, KeyCode::Char('q'), none));
    }

    fn at_work(index: u32) -> BotSummary {
        BotSummary { index, name: format!("Bot{index}"), hp: 100, max_hp: 100, conn: aion_botview::Conn::InWorld, ..Default::default() }
    }

    /// `!` lists who needs a look, `Enter` goes there even past a filter; `Esc` closes a window
    /// before it clears filters.
    #[test]
    fn windows() {
        let snap = Snapshot { bots: vec![at_work(1), BotSummary { hp: 5, ..at_work(2) }, BotSummary { dead: true, ..at_work(3) }], ..Default::default() };
        let mut app = App::new(String::new());
        let none = KeyModifiers::NONE;
        app.filter_line = "Bot1".into();
        app.filter = Filter::parse("Bot1");
        press(&mut app, &snap, KeyCode::Char('?'), none);
        assert_eq!(app.overlay, Some(Overlay::Help));
        press(&mut app, &snap, KeyCode::Esc, none);
        assert!(app.overlay.is_none() && !app.filter.is_empty());
        press(&mut app, &snap, KeyCode::Char('!'), none);
        press(&mut app, &snap, KeyCode::Char('j'), none);
        press(&mut app, &snap, KeyCode::Enter, none);
        assert_eq!((app.selected, app.overlay), (Some(2), None), "the dead one, then the hurt one");
        assert!(app.filter.is_empty(), "it was hidden");
        press(&mut app, &snap, KeyCode::Char('!'), none);
        press(&mut app, &snap, KeyCode::Enter, none);
        assert_eq!(app.selected, Some(3));
        press(&mut app, &snap, KeyCode::Char('V'), none);
        assert_eq!(app.detail_tab, DetailTab::History);
    }

    #[test]
    fn clicks() {
        let snap = Snapshot { bots: (0..50).map(at_work).collect(), ..Default::default() };
        let mut app = App::new(String::new());
        app.hits = vec![(Rect::new(0, 0, 10, 1), Hit::Tab(Tab::Time)), (Rect::new(0, 5, 40, 10), Hit::Rows(20)), (Rect::new(0, 4, 5, 1), Hit::Sort(SortKey::Level)), (Rect::new(50, 5, 20, 10), Hit::Panel)];
        let mouse = |app: &mut App, kind, column, row| {
            app.sync_selection(&app.visible(&snap.bots));
            app.mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE }, &snap)
        };
        let click = MouseEventKind::Down(MouseButton::Left);
        mouse(&mut app, click, 3, 7);
        assert_eq!(app.selected, Some(22));
        mouse(&mut app, MouseEventKind::ScrollDown, 3, 7);
        assert_eq!(app.selected, Some(25));
        mouse(&mut app, MouseEventKind::ScrollDown, 55, 7);
        assert_eq!((app.selected, app.detail_scroll), (Some(25), 3));
        mouse(&mut app, click, 1, 4);
        assert_eq!((app.sort, app.reverse), (SortKey::Level, false));
        mouse(&mut app, click, 1, 4);
        assert!(app.reverse);
        mouse(&mut app, click, 1, 0);
        assert_eq!(app.tab, Tab::Time);
        mouse(&mut app, click, 79, 40);
        assert_eq!(app.tab, Tab::Time, "nothing there");
    }

    /// The opening screen: at the start, and when the bots are gone, until a key; the last data
    /// stays to be looked at.
    #[test]
    fn when_the_opening_screen_shows() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut app = App { intro: Some(at(2)), ..App::new(String::new()) };
        let mut snap = Snapshot { fetched_at: Some(t0), ..Default::default() };
        assert!(app.splash(&snap, at(1)) && !app.splash(&snap, at(3)));
        snap.error = Some("refused".into());
        assert!(!app.splash(&snap, at(9)) && app.splash(&snap, at(11)));
        app.dismissed = true;
        assert!(!app.splash(&snap, at(60)));
        let app = App::new(String::new());
        assert!(app.splash(&Snapshot::default(), t0), "nothing yet");
    }
}
