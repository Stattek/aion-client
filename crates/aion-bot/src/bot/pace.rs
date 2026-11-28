//! How fast the bot levels, measured: its damage per second and the time between fights (what
//! the `fastest` quest focus estimates with, `crate::xp`), its experience per hour (logged every
//! few minutes), and the time each quest took until it was done (the shared `xp::LEDGER`).

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use aion_proto::game::sm::quest_status;
use tracing::info;

use super::{Bot, RUN_SPEED};
use crate::xp::{PaceView, LEDGER};

/// Weight of a new fight in the running averages.
const BLEND: f32 = 0.2;
/// A gap between kills longer than this isn't hunting overhead (a walk to a quest NPC, a sale).
const OVERHEAD_MAX: f32 = 90.0;
/// "Recent" experience per hour looks this far back.
const WINDOW: Duration = Duration::from_secs(600);
/// How often a bot logs its experience per hour.
const LOG_EVERY: Duration = Duration::from_secs(300);

#[derive(Debug)]
pub struct Pace {
    dps: Option<f32>,
    overhead: Option<f32>,
    /// The monster we are on, and since when.
    fight: Option<(u32, Instant)>,
    last_kill: Option<Instant>,
    started: Instant,
    /// (when, experience gained since entering the world) every few seconds, `WINDOW` back.
    samples: VecDeque<(Instant, u64)>,
    /// Experience already added to the run's counter.
    counted: u64,
    logged: Instant,
    /// The quest of the bot's task, and since when; seconds spent on each quest so far.
    on_quest: Option<(u32, Instant)>,
    quest_secs: HashMap<u32, f32>,
}

impl Default for Pace {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            dps: None,
            overhead: None,
            fight: None,
            last_kill: None,
            started: now,
            samples: VecDeque::new(),
            counted: 0,
            logged: now,
            on_quest: None,
            quest_secs: HashMap::new(),
        }
    }
}

fn blend(avg: &mut Option<f32>, sample: f32) {
    *avg = Some(avg.map_or(sample, |a| a + (sample - a) * BLEND));
}

impl Pace {
    pub fn fight_started(&mut self, target: u32, now: Instant) {
        if self.fight.is_none_or(|(t, _)| t != target) {
            self.fight = Some((target, now));
        }
    }

    /// Our target died: `max_hp` hit points in the time since `fight_started`.
    pub fn killed(&mut self, target: u32, max_hp: u32, now: Instant) {
        let Some((_, since)) = self.fight.take().filter(|(t, _)| *t == target) else { return };
        let fight = now.duration_since(since).as_secs_f32().max(1.0);
        if max_hp > 0 {
            blend(&mut self.dps, max_hp as f32 / fight);
        }
        if let Some(last) = self.last_kill.replace(now) {
            let between = now.duration_since(last).as_secs_f32() - fight;
            if (0.0..=OVERHEAD_MAX).contains(&between) {
                blend(&mut self.overhead, between);
            }
        }
    }

    pub fn view(&self, level: u8, speed: f32) -> PaceView {
        let prior = PaceView::prior(level);
        PaceView { dps: self.dps.unwrap_or(prior.dps), overhead: self.overhead.unwrap_or(prior.overhead), speed }
    }

    /// Experience per hour over the last `WINDOW` and over the whole stay, given the total gained.
    pub fn per_hour(&mut self, gained: u64, now: Instant) -> (u64, u64) {
        if self.samples.back().is_none_or(|(t, _)| now.duration_since(*t) >= Duration::from_secs(5)) {
            self.samples.push_back((now, gained));
        }
        while self.samples.front().is_some_and(|(t, _)| now.duration_since(*t) > WINDOW) {
            self.samples.pop_front();
        }
        let rate = |from: Instant, base: u64| {
            let secs = now.duration_since(from).as_secs_f64();
            if secs < 30.0 {
                return 0;
            }
            ((gained - base) as f64 * 3600.0 / secs) as u64
        };
        let recent = self.samples.front().map_or(0, |&(t, g)| rate(t, g));
        (recent, rate(self.started, 0))
    }

    /// The bot's task is for `quest` now (`None`: no quest task): time goes to that quest.
    pub fn on_quest(&mut self, quest: Option<u32>, now: Instant) {
        if self.on_quest.map(|(q, _)| q) == quest {
            return;
        }
        if let Some((q, since)) = self.on_quest.take() {
            *self.quest_secs.entry(q).or_default() += now.duration_since(since).as_secs_f32();
        }
        self.on_quest = quest.map(|q| (q, now));
    }

    /// `quest` is done: the seconds we spent on it (`None` when it was never our task).
    pub fn quest_done(&mut self, quest: u32, now: Instant) -> Option<u32> {
        let mut secs = self.quest_secs.remove(&quest);
        if let Some((_, since)) = self.on_quest.take_if(|(q, _)| *q == quest) {
            secs = Some(secs.unwrap_or(0.0) + now.duration_since(since).as_secs_f32());
        }
        secs.map(|s| s as u32)
    }
}

impl Bot<'_> {
    /// Every step: hands the quest planner our pace, counts experience, books the time to the
    /// task's quest, and logs our experience per hour now and then.
    pub(super) fn pace_step(&mut self) {
        let now = Instant::now();
        let level = self.my_level();
        let speed = self.world.ground_speed.filter(|v| *v > 0.0).unwrap_or(RUN_SPEED);
        let view = self.pace.view(level, speed);
        if let Some(b) = self.brain.as_mut() {
            b.set_pace(view);
        }
        let gained = self.world.exp_gained;
        if gained > self.pace.counted {
            self.stats.xp.fetch_add(gained - self.pace.counted, std::sync::atomic::Ordering::Relaxed);
            self.pace.counted = gained;
        }
        self.pace.on_quest(self.quest_task.as_ref().map(|t| t.quest()).filter(|q| *q != 0), now);
        let (recent, overall) = self.pace.per_hour(gained, now);
        if now.duration_since(self.pace.logged) >= LOG_EVERY {
            self.pace.logged = now;
            let to_level = self.world.exp.map_or(0, |(shown, need)| need.saturating_sub(shown));
            info!(level, xp_gained = gained, xp_per_hour = overall, xp_per_hour_10min = recent, to_level, dps = view.dps as u32, overhead = view.overhead as u32, task = ?self.quest_task, "experience");
            // the job schedule so far: per kind run/overdue average/longest wait, and what waits
            let (ran, waiting) = self.jobs.summary(now);
            if !ran.is_empty() || !waiting.is_empty() {
                info!(running = ?self.jobs.running().map(|k| k.name()), %ran, %waiting, "jobs");
            }
        }
    }

    /// Our target died: the fight goes into the pace.
    pub(super) fn pace_kill(&mut self, target: u32) {
        let max_hp = self
            .world
            .npcs
            .get(&target)
            .and_then(|n| self.brain.as_ref().and_then(|b| b.data().quests.npc(n.info.template_id)))
            .map_or(0, |t| t.max_hp);
        self.pace.killed(target, max_hp, Instant::now());
    }

    /// A quest's status changed: a finished one's time goes into the ledger.
    pub(super) fn pace_quest(&mut self, quest: u32, status: u8) {
        if status != quest_status::COMPLETE {
            return;
        }
        if let Some(secs) = self.pace.quest_done(quest, Instant::now()) {
            LEDGER.lock().unwrap().done(quest, secs);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fights_and_gaps() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut p = Pace::default();
        assert_eq!(p.view(10, 6.0), PaceView::prior(10));
        p.fight_started(1, at(0));
        p.fight_started(1, at(5)); // the same fight
        p.killed(1, 1000, at(20));
        assert_eq!(p.view(10, 6.0).dps, 50.0);
        // the next one 10 s later, 10 s of fighting: 10 s between
        p.fight_started(2, at(30));
        p.killed(2, 1000, at(40));
        let v = p.view(10, 6.0);
        assert_eq!(v.overhead, 10.0);
        assert!((v.dps - 60.0).abs() < 0.01);
        // a long walk between kills isn't overhead; a kill of something we weren't on isn't ours
        p.fight_started(3, at(1000));
        p.killed(3, 1000, at(1010));
        p.killed(9, 1000, at(1011));
        assert_eq!(p.view(10, 6.0).overhead, 10.0);
    }

    #[test]
    fn experience_per_hour() {
        let mut p = Pace::default();
        let t0 = p.started;
        assert_eq!(p.per_hour(0, t0), (0, 0));
        assert_eq!(p.per_hour(1000, t0 + Duration::from_secs(600)), (6000, 6000));
        // nothing in the last ten minutes
        let (recent, overall) = p.per_hour(1000, t0 + Duration::from_secs(1300));
        assert_eq!((recent, overall), (0, 1000 * 3600 / 1300));
    }

    #[test]
    fn time_per_quest() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut p = Pace::default();
        p.on_quest(Some(5), at(0));
        p.on_quest(Some(6), at(100));
        p.on_quest(Some(5), at(130));
        assert_eq!(p.quest_done(5, at(150)), Some(120));
        assert_eq!(p.quest_done(6, at(150)), Some(30));
        assert_eq!(p.quest_done(7, at(150)), None);
    }
}
