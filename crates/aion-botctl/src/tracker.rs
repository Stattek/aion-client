//! What the polled data doesn't say by itself: rates over the last minutes, what just happened to
//! which bot, and which bots need a look. Everything here is as of when this viewer was started.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use aion_botview::{Activity, BotSummary, Conn, DeathView};

use crate::http::Snapshot;
use crate::model::duration;
use crate::world::Fallen;

/// The rates and graphs cover this long, one point per `POINT`.
const WINDOW: Duration = Duration::from_secs(600);
const POINT: Duration = Duration::from_secs(10);
/// A shorter window than this says little: the run's average is shown instead.
const ENOUGH: Duration = Duration::from_secs(60);
const XP_POINT: Duration = Duration::from_secs(30);
const EVENTS: usize = 500;
/// This many deaths within `WINDOW` need a look.
const DEATHS: usize = 3;
const LOW_HP: u32 = 30;
const IDLE: Duration = Duration::from_secs(180);
/// A row shows for this long that something happened to it.
pub const PULSE: Duration = Duration::from_secs(3);

/// The counters in the header: `ProcessView::counters` names and how they are labelled.
pub const METRICS: [(&str, &str); 4] = [("xp", "XP"), ("quests_done", "quests"), ("kills", "kills"), ("deaths", "deaths")];

#[derive(Debug, Clone, PartialEq)]
pub enum What {
    Died,
    Level(u16),
    Lost(String),
    Back,
}

#[derive(Debug, Clone)]
pub struct Event {
    pub at: Instant,
    pub index: u32,
    pub name: String,
    pub what: What,
}

/// Why a bot needs a look, the worst first.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Trouble {
    Offline(String),
    KeepsDying(usize),
    Dead,
    LowHp(u32),
    Idle(u64),
}

impl Trouble {
    pub fn text(&self) -> String {
        match self {
            Trouble::Offline(why) => why.clone(),
            Trouble::KeepsDying(n) => format!("died {n} times in 10 min"),
            Trouble::Dead => "dead".into(),
            Trouble::LowHp(p) => format!("HP {p} %"),
            Trouble::Idle(s) => format!("idle for {}", duration(*s as f64)),
        }
    }

    fn rank(&self) -> u8 {
        match self {
            Trouble::Offline(_) => 0,
            Trouble::KeepsDying(_) => 1,
            Trouble::Dead => 2,
            Trouble::LowHp(_) => 3,
            Trouble::Idle(_) => 4,
        }
    }
}

/// A bot as last seen.
#[derive(Debug, Default)]
struct Seen {
    level: u16,
    deaths: Option<u64>,
    dead: bool,
    in_world: bool,
    was_in_world: bool,
    idle_since: Option<Instant>,
    died: VecDeque<Instant>,
    /// Where it last was alive: map and position.
    at: (u32, [f32; 3]),
    /// Experience gained, one sample per `XP_POINT` and the latest.
    xp: VecDeque<(Instant, u64)>,
    xp_now: Option<(Instant, u64)>,
}

#[derive(Debug, Default)]
pub struct Tracker {
    /// The counters of `METRICS`, one sample per `POINT`.
    samples: VecDeque<(Instant, [i64; 4])>,
    latest: Option<(Instant, [i64; 4])>,
    uptime_s: u64,
    bots: HashMap<u32, Seen>,
    /// The latest last.
    pub events: VecDeque<Event>,
    /// The deaths seen, for when aion-bot doesn't tell them (`Snapshot::deaths`).
    pub fallen: Vec<Fallen>,
}

impl Tracker {
    /// Takes in what was just polled.
    pub fn update(&mut self, snap: &Snapshot, now: Instant) {
        if let Some(p) = &snap.process {
            if p.uptime_s < self.uptime_s {
                // another run: nothing from before counts
                *self = Self::default();
            }
            self.uptime_s = p.uptime_s;
            let values = METRICS.map(|(name, _)| p.counter(name));
            self.latest = Some((now, values));
            if self.samples.back().is_none_or(|(t, _)| now.duration_since(*t) >= POINT) {
                self.samples.push_back((now, values));
            }
            while self.samples.front().is_some_and(|(t, _)| now.duration_since(*t) > WINDOW + POINT) {
                self.samples.pop_front();
            }
        }
        for b in &snap.bots {
            self.see(b, now);
        }
        while self.events.len() > EVENTS {
            self.events.pop_front();
        }
    }

    fn see(&mut self, b: &BotSummary, now: Instant) {
        let in_world = b.conn == Conn::InWorld;
        let new = !self.bots.contains_key(&b.index);
        let s = self.bots.entry(b.index).or_default();
        let mut news = Vec::new();
        if !new {
            // (a death and revival between two polls shows in the counter only)
            let died = match (s.deaths, b.deaths) {
                (Some(before), Some(n)) => n.saturating_sub(before),
                _ => u64::from(b.dead && !s.dead),
            };
            if died > 0 {
                news.push(What::Died);
                let (map_id, [x, y, z]) = s.at;
                let d = DeathView { index: b.index, name: name(b).to_string(), level: b.level, map_id, x, y, z, ..Default::default() };
                self.fallen.push(Fallen::new(d, 0.0, now));
                s.died.extend((0..died.min(50)).map(|_| now));
            }
            if in_world && s.level > 0 && b.level > s.level {
                news.push(What::Level(b.level));
            }
            if s.in_world && !in_world {
                news.push(What::Lost(conn_text(&b.conn)));
            }
            if in_world && !s.in_world && s.was_in_world {
                news.push(What::Back);
            }
        }
        while s.died.front().is_some_and(|t| now.duration_since(*t) > WINDOW) {
            s.died.pop_front();
        }
        if b.level > 0 {
            s.level = b.level;
        }
        if in_world && !b.dead {
            s.at = (b.map_id, [b.x, b.y, b.z]);
        }
        if let Some(xp) = b.xp_gained.filter(|_| in_world) {
            // (each session counts from 0)
            if s.xp_now.is_some_and(|(_, before)| xp < before) {
                s.xp.clear();
            }
            s.xp_now = Some((now, xp));
            if s.xp.back().is_none_or(|(t, _)| now.duration_since(*t) >= XP_POINT) {
                s.xp.push_back((now, xp));
            }
            while s.xp.front().is_some_and(|(t, _)| now.duration_since(*t) > WINDOW + XP_POINT) {
                s.xp.pop_front();
            }
        }
        s.deaths = b.deaths;
        s.dead = b.dead;
        s.in_world = in_world;
        s.was_in_world |= in_world;
        s.idle_since = if in_world && !b.dead && b.activity == Activity::Idle { s.idle_since.or(Some(now)) } else { None };
        self.events.extend(news.into_iter().map(|what| Event { at: now, index: b.index, name: name(b).to_string(), what }));
    }

    /// Per hour over the window (the run's average until there is `ENOUGH` of it), the total, and
    /// the graph's points, for each of `METRICS`.
    pub fn metric(&self, i: usize) -> (f64, i64, Vec<f64>) {
        let Some((now, last)) = self.latest else { return (0.0, 0, Vec::new()) };
        let points = self.samples.iter().zip(self.samples.iter().skip(1)).map(|((t0, a), (t1, b))| (b[i] - a[i]).max(0) as f64 / t1.duration_since(*t0).as_secs_f64().max(0.1));
        let per_hour = match self.samples.front() {
            Some((t, first)) if now.duration_since(*t) >= ENOUGH => (last[i] - first[i]).max(0) as f64 * 3600.0 / now.duration_since(*t).as_secs_f64(),
            _ if self.uptime_s > 0 => last[i] as f64 * 3600.0 / self.uptime_s as f64,
            _ => 0.0,
        };
        (per_hour, last[i], points.collect())
    }

    /// The bot's experience per hour over the window, once there is `ENOUGH` of it.
    pub fn xp_per_hour(&self, index: u32, now: Instant) -> Option<f64> {
        let s = self.bots.get(&index)?;
        let ((t0, first), (t1, last)) = (s.xp.front()?, s.xp_now?);
        let secs = t1.duration_since(*t0);
        (secs >= ENOUGH && now.duration_since(t1) < ENOUGH).then(|| (last - first) as f64 * 3600.0 / secs.as_secs_f64())
    }

    /// The last death or level-up of `index`, if it is so fresh that the row still shows it, and how
    /// much of `PULSE` is left (1 to 0).
    pub fn pulse(&self, index: u32, now: Instant) -> Option<(&What, f32)> {
        let e = self.events.iter().rev().take_while(|e| now.duration_since(e.at) < PULSE).find(|e| e.index == index && matches!(e.what, What::Died | What::Level(_)))?;
        Some((&e.what, 1.0 - now.duration_since(e.at).as_secs_f32() / PULSE.as_secs_f32()))
    }

    /// Whether any row is still showing a `pulse`.
    pub fn pulsing(&self, now: Instant) -> bool {
        self.events.back().is_some_and(|e| now.duration_since(e.at) < PULSE)
    }

    pub fn trouble(&self, b: &BotSummary, now: Instant) -> Vec<Trouble> {
        let mut t = Vec::new();
        let seen = self.bots.get(&b.index);
        match &b.conn {
            Conn::Reconnecting { .. } | Conn::Stopped { last_error: Some(_) } => t.push(Trouble::Offline(conn_text(&b.conn))),
            // (logging in for the first time, or stopped as it should be)
            Conn::Connecting | Conn::Stopped { last_error: None } => {}
            Conn::InWorld if b.dead => t.push(Trouble::Dead),
            Conn::InWorld => {
                if b.max_hp > 0 && b.hp_pct() < LOW_HP {
                    t.push(Trouble::LowHp(b.hp_pct()));
                }
                if let Some(d) = seen.and_then(|s| s.idle_since).map(|t| now.duration_since(t)).filter(|d| *d >= IDLE) {
                    t.push(Trouble::Idle(d.as_secs()));
                }
            }
        }
        let deaths = seen.map_or(0, |s| s.died.iter().filter(|t| now.duration_since(**t) <= WINDOW).count());
        if deaths >= DEATHS {
            t.push(Trouble::KeepsDying(deaths));
        }
        t.sort_by_key(Trouble::rank);
        t
    }

    /// The bots that need a look and why, the worst first.
    pub fn attention<'a>(&self, bots: &'a [BotSummary], now: Instant) -> Vec<(&'a BotSummary, Vec<Trouble>)> {
        let mut v: Vec<_> = bots.iter().map(|b| (b, self.trouble(b, now))).filter(|(_, t)| !t.is_empty()).collect();
        v.sort_by_key(|(b, t)| (t[0].rank(), b.index));
        v
    }
}

/// The character's name, or the account before one is chosen.
pub fn name(b: &BotSummary) -> &str {
    if b.name.is_empty() {
        &b.account
    } else {
        &b.name
    }
}

pub fn conn_text(c: &Conn) -> String {
    match c {
        Conn::Reconnecting { in_s, last_error } => format!("reconnecting in {in_s} s: {last_error}"),
        Conn::Stopped { last_error: Some(e) } => format!("stopped: {e}"),
        c => c.label().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aion_botview::ProcessView;

    fn bot(index: u32, level: u16, deaths: u64) -> BotSummary {
        BotSummary { index, name: format!("Bot{index}"), level, deaths: Some(deaths), hp: 100, max_hp: 100, conn: Conn::InWorld, activity: Activity::Quest, ..Default::default() }
    }

    fn snap(bots: Vec<BotSummary>, uptime_s: u64, xp: i64) -> Snapshot {
        Snapshot { bots, process: Some(ProcessView { uptime_s, counters: vec![("xp".into(), xp)], ..Default::default() }), ..Default::default() }
    }

    #[test]
    fn what_happened() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut t = Tracker::default();
        t.update(&snap(vec![bot(1, 20, 5)], 100, 0), at(0));
        assert!(t.events.is_empty(), "the first look is no news");
        t.update(&snap(vec![bot(1, 21, 6)], 101, 0), at(1));
        let lost = BotSummary { conn: Conn::Reconnecting { in_s: 5, last_error: "timeout".into() }, level: 0, ..bot(1, 0, 6) };
        t.update(&snap(vec![lost], 102, 0), at(2));
        t.update(&snap(vec![bot(1, 21, 6)], 103, 0), at(3));
        let whats: Vec<_> = t.events.iter().map(|e| e.what.clone()).collect();
        assert_eq!(whats, [What::Died, What::Level(21), What::Lost("reconnecting in 5 s: timeout".into()), What::Back]);
        assert!(matches!(t.pulse(1, at(2)), Some((What::Level(21), _))) && t.pulse(1, at(5)).is_none() && t.pulse(2, at(2)).is_none());
        // an older aion-bot without the counter: the dead flag
        let old = |dead| BotSummary { dead, deaths: None, ..bot(2, 20, 0) };
        t.update(&snap(vec![old(false)], 104, 0), at(4));
        t.update(&snap(vec![old(true)], 105, 0), at(5));
        t.update(&snap(vec![old(true)], 106, 0), at(6));
        assert_eq!(t.events.iter().filter(|e| e.index == 2).count(), 1);
        // another run starts over
        t.update(&snap(vec![bot(1, 30, 0)], 3, 0), at(7));
        assert!(t.events.is_empty());
    }

    #[test]
    fn who_needs_a_look() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let idle = BotSummary { activity: Activity::Idle, ..bot(3, 20, 0) };
        let bots = |deaths| vec![bot(1, 20, 0), BotSummary { hp: 10, ..bot(2, 20, 0) }, idle.clone(), bot(4, 20, deaths), BotSummary { conn: Conn::Connecting, ..bot(5, 0, 0) }];
        let mut t = Tracker::default();
        t.update(&snap(bots(0), 1, 0), at(0));
        t.update(&snap(bots(3), 200, 0), at(200));
        let b = bots(3);
        let found: Vec<_> = t.attention(&b, at(200)).into_iter().map(|(b, t)| (b.index, t)).collect();
        assert_eq!(found, [(4, vec![Trouble::KeepsDying(3)]), (2, vec![Trouble::LowHp(10)]), (3, vec![Trouble::Idle(200)])]);
        assert!(!t.attention(&b, at(900)).iter().any(|(b, _)| b.index == 4), "long ago");
    }

    #[test]
    fn rates() {
        let t0 = Instant::now();
        let mut t = Tracker::default();
        assert_eq!(t.metric(0), (0.0, 0, vec![]));
        t.update(&snap(vec![], 3600, 7200), t0);
        assert_eq!(t.metric(0).0, 7200.0, "the run's average at first");
        for s in 1..=1200 {
            t.update(&snap(vec![], 3600 + s, 7200 + 10 * s as i64), t0 + Duration::from_secs(s));
        }
        let (rate, total, points) = t.metric(0);
        assert!((rate - 36_000.0).abs() < 1.0 && total == 19_200, "{rate}");
        assert!((60..=62).contains(&points.len()) && points.iter().all(|p| (p - 10.0).abs() < 0.01), "{points:?}");
    }
}
