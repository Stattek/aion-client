//! What every bot is doing, for the status API (`--api`, `aion-botctl`).
//!
//! Bots publish a `BotDetail` about once a second (`Bot::publish_status`); `bot::run` sets the
//! connection state around sessions. The board also keeps the time each bot spent per activity
//! and motion over the whole run, across reconnects: every update closes the piece of time since
//! the last one under what the bot was doing then. Reads add the piece still open.

use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex, RwLock};
use std::time::Instant;

use aion_botview::{Activity, BotDetail, BotSummary, BotTime, Conn, DeathView, DeathsView, Motion, TimeView};

pub static STATUS: LazyLock<StatusBoard> = LazyLock::new(StatusBoard::default);

#[derive(Debug)]
pub struct StatusBoard {
    pub started: Instant,
    bots: RwLock<BTreeMap<u32, Entry>>,
    /// Every death of the run, for the viewer's map.
    deaths: Mutex<Vec<DeathView>>,
}

impl Default for StatusBoard {
    fn default() -> Self {
        Self { started: Instant::now(), bots: RwLock::new(BTreeMap::new()), deaths: Mutex::default() }
    }
}

#[derive(Debug, Default)]
struct Entry {
    detail: BotDetail,
    /// What the bot does since `since` (`None`: stopped, no time counted).
    now: Option<(Activity, Motion)>,
    since: Option<Instant>,
    activity_s: BTreeMap<Activity, f64>,
    motion_s: BTreeMap<Motion, f64>,
}

impl Entry {
    /// The bot's row, with the deaths and experience the board keeps.
    fn summary(&self) -> BotSummary {
        let d = &self.detail;
        BotSummary { deaths: Some(d.deaths), xp_gained: Some(d.xp_gained), ..d.summary.clone() }
    }

    /// Counts the time since the last update under what the bot was doing, then starts `next`.
    fn switch(&mut self, next: Option<(Activity, Motion)>, at: Instant) {
        if let (Some((a, m)), Some(since)) = (self.now, self.since) {
            let s = at.saturating_duration_since(since).as_secs_f64();
            *self.activity_s.entry(a).or_default() += s;
            *self.motion_s.entry(m).or_default() += s;
        }
        self.now = next;
        self.since = Some(at);
    }

    /// The totals with the open piece up to `at` added.
    fn totals(&self, at: Instant) -> (BTreeMap<Activity, f64>, BTreeMap<Motion, f64>) {
        let (mut a, mut m) = (self.activity_s.clone(), self.motion_s.clone());
        if let (Some((act, mo)), Some(since)) = (self.now, self.since) {
            let s = at.saturating_duration_since(since).as_secs_f64();
            *a.entry(act).or_default() += s;
            *m.entry(mo).or_default() += s;
        }
        (a, m)
    }
}

impl StatusBoard {
    fn with<R>(&self, index: u32, f: impl FnOnce(&mut Entry) -> R) -> R {
        let mut bots = self.bots.write().unwrap_or_else(|e| e.into_inner());
        f(bots.entry(index).or_default())
    }

    /// A bot starts (or logs in again): `Connecting`, counted as offline.
    pub fn connecting(&self, index: u32, account: &str) {
        self.set_conn(index, account, Conn::Connecting);
    }

    /// The session ended; the bot logs in again in `in_s` seconds.
    pub fn reconnecting(&self, index: u32, account: &str, in_s: u64, last_error: String) {
        self.set_conn(index, account, Conn::Reconnecting { in_s, last_error });
    }

    pub fn stopped(&self, index: u32, account: &str, last_error: Option<String>) {
        self.set_conn(index, account, Conn::Stopped { last_error });
    }

    fn set_conn(&self, index: u32, account: &str, conn: Conn) {
        let now = Instant::now();
        let next = match conn {
            Conn::Stopped { .. } => None,
            _ => Some((Activity::Offline, Motion::Offline)),
        };
        self.with(index, |e| {
            e.switch(next, now);
            let s = &mut e.detail.summary;
            s.index = index;
            s.account = account.to_string();
            s.activity = Activity::Offline;
            s.motion = Motion::Offline;
            s.doing = conn.label().to_string();
            s.conn = conn;
            e.detail.target = None;
            e.detail.attacked_by = None;
            e.detail.group = None;
            e.detail.effects.clear();
        });
    }

    /// A bot in the world says what it is doing (kills, deaths and the account are kept from the board).
    pub fn publish(&self, index: u32, mut detail: BotDetail) {
        let now = Instant::now();
        self.with(index, |e| {
            e.switch(Some((detail.summary.activity, detail.summary.motion)), now);
            detail.summary.index = index;
            detail.summary.account = std::mem::take(&mut e.detail.summary.account);
            detail.kills = e.detail.kills;
            detail.deaths = e.detail.deaths;
            e.detail = detail;
        });
    }

    pub fn note_kill(&self, index: u32) {
        self.with(index, |e| e.detail.kills += 1);
    }

    /// The bot died there (`at_s` is filled in here).
    pub fn note_death(&self, death: DeathView) {
        self.with(death.index, |e| e.detail.deaths += 1);
        let mut deaths = self.deaths.lock().unwrap_or_else(|e| e.into_inner());
        deaths.push(DeathView { at_s: self.started.elapsed().as_secs_f64(), ..death });
    }

    /// The run's deaths but the first `from`.
    pub fn deaths(&self, from: usize) -> DeathsView {
        let deaths = self.deaths.lock().unwrap_or_else(|e| e.into_inner());
        DeathsView { uptime_s: self.started.elapsed().as_secs_f64(), deaths: deaths.get(from..).unwrap_or_default().to_vec() }
    }

    pub fn summaries(&self) -> Vec<BotSummary> {
        let bots = self.bots.read().unwrap_or_else(|e| e.into_inner());
        bots.values().map(|e| e.summary()).collect()
    }

    pub fn detail(&self, index: u32) -> Option<BotDetail> {
        let now = Instant::now();
        let bots = self.bots.read().unwrap_or_else(|e| e.into_inner());
        bots.get(&index).map(|e| {
            let mut d = e.detail.clone();
            d.summary = e.summary();
            (d.activity_s, d.motion_s) = e.totals(now);
            d
        })
    }

    pub fn times(&self) -> TimeView {
        let now = Instant::now();
        let bots = self.bots.read().unwrap_or_else(|e| e.into_inner());
        TimeView {
            uptime_s: now.duration_since(self.started).as_secs(),
            bots: bots
                .values()
                .map(|e| {
                    let (activity_s, motion_s) = e.totals(now);
                    let s = &e.detail.summary;
                    BotTime {
                        index: s.index,
                        name: s.name.clone(),
                        race: s.race.clone(),
                        class: s.class.clone(),
                        level: s.level,
                        activity: s.activity,
                        motion: s.motion,
                        activity_s,
                        motion_s,
                    }
                })
                .collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.bots.read().unwrap_or_else(|e| e.into_inner()).len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn detail(activity: Activity, motion: Motion) -> BotDetail {
        let mut d = BotDetail::default();
        d.summary.activity = activity;
        d.summary.motion = motion;
        d.summary.conn = Conn::InWorld;
        d
    }

    /// Every piece of time goes to what the bot did during it; the open piece shows on reads;
    /// a stopped bot's time stops.
    #[test]
    fn time_goes_to_what_the_bot_was_doing() {
        let t0 = Instant::now();
        let mut e = Entry::default();
        e.switch(Some((Activity::Offline, Motion::Offline)), t0);
        e.switch(Some((Activity::Quest, Motion::Walking)), t0 + Duration::from_secs(10));
        e.switch(Some((Activity::Quest, Motion::Fighting)), t0 + Duration::from_secs(40));
        e.switch(Some((Activity::Sell, Motion::Walking)), t0 + Duration::from_secs(50));
        let (a, m) = e.totals(t0 + Duration::from_secs(80));
        assert_eq!(a[&Activity::Offline], 10.0);
        assert_eq!(a[&Activity::Quest], 40.0);
        assert_eq!(a[&Activity::Sell], 30.0, "the open piece");
        assert_eq!(m[&Motion::Walking], 60.0);
        assert_eq!(m[&Motion::Fighting], 10.0);
        assert_eq!(a.values().sum::<f64>(), 80.0);
        e.switch(None, t0 + Duration::from_secs(80));
        let (a, _) = e.totals(t0 + Duration::from_secs(500));
        assert_eq!(a.values().sum::<f64>(), 80.0, "stopped: no more time");
    }

    /// Publishing keeps the board's kill/death counts and account; going offline clears the
    /// world-only parts.
    #[test]
    fn publish_and_reconnect() {
        let board = StatusBoard::default();
        board.connecting(400, "bot0400");
        board.note_kill(400);
        board.note_kill(400);
        board.publish(400, detail(Activity::Grind, Motion::Fighting));
        board.note_death(DeathView { index: 400, map_id: 210020000, x: 5.0, killer: "Mosbear".into(), ..Default::default() });
        let d = board.detail(400).unwrap();
        assert_eq!((d.kills, d.deaths, d.summary.account.as_str(), d.summary.index), (2, 1, "bot0400", 400));
        assert!(d.activity_s.contains_key(&Activity::Offline) && d.activity_s.contains_key(&Activity::Grind));
        board.reconnecting(400, "bot0400", 60, "timed out".into());
        let s = &board.summaries()[0];
        assert_eq!((s.deaths, s.xp_gained), (Some(1), Some(0)), "on the row too");
        assert_eq!(s.activity, Activity::Offline);
        assert!(matches!(&s.conn, Conn::Reconnecting { in_s: 60, .. }));
        assert_eq!(board.detail(400).unwrap().kills, 2, "kept across sessions");
        assert!(board.detail(401).is_none());
        let deaths = board.deaths(0);
        assert_eq!((deaths.deaths.len(), deaths.deaths[0].killer.as_str()), (1, "Mosbear"));
        assert!(deaths.uptime_s >= deaths.deaths[0].at_s);
        assert!(board.deaths(1).deaths.is_empty() && board.deaths(7).deaths.is_empty());
        assert_eq!(board.times().bots.len(), 1);
    }
}
