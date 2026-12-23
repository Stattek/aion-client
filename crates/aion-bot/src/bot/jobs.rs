//! The job schedule (TODO 29): quests first, the long-running errands after them, none starved.
//!
//! **A job** is anything long-running that can take a bot away from its quest: a walk to a specific
//! NPC or place, possibly far, and time spent there (`JobKind`: a siege, the merchant, the broker,
//! a coin shop, a master, the warehouse, skill-up gathering trips, work orders). **Immediate** is anything that
//! needs action now and never comes here: fighting what attacks us, healing, resting, escaping,
//! looting next to us, making room in the cube, the group (assist, follow), binding near where we
//! keep dying. (2026-11-22 to 27: errands took about a quarter of the bots' time, most of them
//! breaking off a quest; the user asked for this schedule, binding immediate, sieges a job.)
//!
//! Each errand step keeps its own plan and walk; only the moment it *sets out* asks the queue
//! (`JobQueue::ask`). A job is granted:
//! 1. when it must (a cube full with nothing left to throw away, test flags), or
//! 2. off a quest (just after a hand-in, hunting, idle, no quest): the heaviest job wanted first, or
//! 3. on a quest, when its place is a short detour (`ERRAND_DETOUR`), or
//! 4. on a quest, once it has waited long enough: its weight (base + aging × minutes waited) grows
//!    past `QUEST_PRIORITY` ("job overdue"), the heaviest overdue job first.
//!
//! Among waiting jobs a siege goes first (the user: sieges come before the other jobs), then
//! overdue ones, longest overdue first, then the heaviest; a job overdue for `STARVING_AFTER` goes
//! before everything, a siege too, so none starves.
//!
//! One job runs at a time, until `done`. A job not asked for in `FORGOTTEN_AFTER` isn't wanted any
//! more: its wait starts again the next time. Only time in which its step could have asked counts
//! (`JobQueue::turn`): the steps ask from `Bot::choose_turn`, which doesn't run during a walk or a
//! fight. (2026-12-23, deferred in TODO 34: every walk of over 2 min used to send all waiting jobs
//! back to the end of the queue.)
//!
//! A job that keeps killing us on the way is called off (`JobQueue::died`): `TRIP_DEATHS` within
//! `TRIP_DEATH_WINDOW` and it isn't granted for `NO_TRIPS_FOR`, unless its place is right here.
//! (2026-12-22: 510, 518, 530 and 404 spent the hour on the way to a broker 1 to 2.6 km off, died
//! 5 to 11 times each and never got there; 48 of the 92 level 40+ deaths were on that errand.) The
//! merchant has the same by map in `bags` (`BagPlan::trip_death`).
//!
//! A job whose way is too dangerous now (`danger`) is held (`JobQueue::hold`): it keeps its place and
//! its wait, but doesn't stand in the way of the others.
//!
//! Adding a job: a `JobKind` with its row in `JobKind::weights`, `ask` right before the step sets
//! out, `done` when it ends or fails.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use tracing::{debug, info};

use super::{Bot, State};

/// What quest work weighs: a job past this may break off a quest.
pub(super) const QUEST_PRIORITY: f64 = 100.0;
/// A job whose place is this near is a detour, not a break from the quest.
pub(super) const ERRAND_DETOUR: f32 = super::bags::ERRAND_DETOUR;
/// Not asked for this long: no longer wanted (its wait starts again).
const FORGOTTEN_AFTER: Duration = Duration::from_secs(120);
/// Of the time between two turns (a walk, a fight), at most this much counts towards
/// `FORGOTTEN_AFTER`. Not nothing: a job nobody wants any more holds back the lighter ones until it
/// is forgotten, and a bot that only walks and fights would never forget it (now: 4 turns).
const TURN_GAP_COUNTS: Duration = Duration::from_secs(30);
/// A job overdue this long is starving: it goes before everything, a siege too.
const STARVING_AFTER: Duration = Duration::from_secs(20 * 60);
/// This many deaths on a job within the window: no more of it for a while.
const TRIP_DEATHS: usize = 2;
const TRIP_DEATH_WINDOW: Duration = Duration::from_secs(30 * 60);
const NO_TRIPS_FOR: Duration = Duration::from_secs(60 * 60);
/// A running job not `done` after this long is taken as over (a step that lost track of it).
const RUNNING_FOR: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum JobKind {
    Siege,
    Sell,
    Broker,
    CoinShop,
    Train,
    Gather,
    WorkOrder,
    /// Stigmas and bundles to and from the warehouse.
    Warehouse,
}

impl JobKind {
    pub(super) const ALL: [JobKind; 8] =
        [JobKind::Siege, JobKind::Sell, JobKind::Broker, JobKind::CoinShop, JobKind::Train, JobKind::Gather, JobKind::WorkOrder, JobKind::Warehouse];

    /// (base weight, weight gained per minute waited). Past `QUEST_PRIORITY` after: a siege 2 min
    /// (it lasts about an hour, and is the most important job), the merchant 8, a work order ~13, a
    /// master 17, the broker 18, gathering ~23, the warehouse ~23, a coin shop ~32.
    fn weights(self) -> (f64, f64) {
        match self {
            JobKind::Siege => (60.0, 20.0),
            JobKind::Sell => (20.0, 10.0),
            JobKind::WorkOrder => (20.0, 6.0),
            JobKind::Train => (15.0, 5.0),
            JobKind::Broker => (10.0, 5.0),
            JobKind::Gather => (10.0, 4.0),
            JobKind::Warehouse => (8.0, 4.0),
            JobKind::CoinShop => (5.0, 3.0),
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            JobKind::Siege => "siege",
            JobKind::Sell => "merchant",
            JobKind::Broker => "broker",
            JobKind::CoinShop => "coin shop",
            JobKind::Train => "master",
            JobKind::Gather => "gathering",
            JobKind::WorkOrder => "work order",
            JobKind::Warehouse => "warehouse",
        }
    }

    /// Its weight after waiting `waited`.
    pub(super) fn weight(self, waited: Duration) -> f64 {
        let (base, per_min) = self.weights();
        base + per_min * waited.as_secs_f64() / 60.0
    }

    /// How long it waits before it is overdue (its weight reaches `QUEST_PRIORITY`).
    fn overdue_after(self) -> f64 {
        let (base, per_min) = self.weights();
        ((QUEST_PRIORITY - base) / per_min).max(0.0) * 60.0
    }

    /// Called off after deaths on the way (not the merchant, which counts them itself by map, nor a
    /// siege, where dying is part of it, nor what is done on the spot).
    fn off_after_deaths(self) -> bool {
        matches!(self, JobKind::Broker | JobKind::CoinShop | JobKind::Train | JobKind::Warehouse)
    }

    /// Jobs of a higher tier go before all of a lower one: a siege before everything else (the
    /// user, 2026-11-28: sieges come first; they are over within the hour, so nothing starves).
    fn tier(self) -> u8 {
        match self {
            JobKind::Siege => 1,
            _ => 0,
        }
    }

    /// Which of two waiting jobs goes first: the higher tier (a siege); then an overdue one before
    /// one that isn't; among overdue ones the one overdue longest (first come, first served: none
    /// waits past its overdue time plus one turn of each other kind, and of a siege); else the
    /// heavier. (By weight alone, a slowly aging job kept losing to quickly aging ones under a
    /// constant load: 101 min for a coin shop in `no_job_starves_in_simulated_workloads`.)
    fn rank(self, waited: Duration) -> (bool, u8, bool, f64) {
        let past = waited.as_secs_f64() - self.overdue_after();
        // starving (overdue for `STARVING_AFTER`): before everything, a siege too, the oldest first
        // (sieges wanted back to back starved all other jobs in the simulation)
        if past >= STARVING_AFTER.as_secs_f64() {
            (true, 0, true, past)
        } else if past >= 0.0 {
            (false, self.tier(), true, past)
        } else {
            (false, self.tier(), false, self.weight(waited))
        }
    }
}

/// What a step knows when it asks.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Ask {
    /// A quest is in progress (`Bot::on_quest`).
    pub on_quest: bool,
    /// How far the job's place is (0 when unknown or here).
    pub distance: f32,
    /// It can't wait (a full cube with nothing left to throw away, a test flag).
    pub must: bool,
}

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct JobStats {
    pub run: u32,
    pub overdue: u32,
    pub waited_secs: f64,
    pub waited_max: f64,
}

#[derive(Debug, Default)]
pub(super) struct JobQueue {
    /// Wanted jobs: since when, and when last asked for.
    queued: HashMap<JobKind, (Instant, Instant)>,
    running: Option<(JobKind, Instant)>,
    /// The last turn (`turn`), and whether the steps could ask in it.
    last_turn: Option<(Instant, bool)>,
    pub(super) stats: HashMap<JobKind, JobStats>,
    /// Deaths while a job ran, and the jobs called off for them (until).
    deaths: Vec<(JobKind, Instant)>,
    off: HashMap<JobKind, Instant>,
    /// Waiting jobs whose way was too dangerous when last looked at (`hold`).
    held: HashSet<JobKind>,
}

impl JobQueue {
    /// We died. The running job, when that makes `TRIP_DEATHS` on it: it is over and called off.
    pub(super) fn died(&mut self, now: Instant) -> Option<JobKind> {
        let kind = self.running().filter(|k| k.off_after_deaths())?;
        self.deaths.retain(|(_, t)| now.duration_since(*t) < TRIP_DEATH_WINDOW);
        self.deaths.push((kind, now));
        if self.deaths.iter().filter(|(k, _)| *k == kind).count() < TRIP_DEATHS {
            return None;
        }
        self.deaths.retain(|(k, _)| *k != kind);
        self.off.insert(kind, now + NO_TRIPS_FOR);
        self.done(kind);
        Some(kind)
    }

    /// `kind` is wanted, but the way there is too dangerous now (`danger`): it waits on, and the others
    /// go first until its step asks again.
    pub(super) fn hold(&mut self, kind: JobKind, now: Instant) {
        self.note(kind, now);
        self.held.insert(kind);
    }

    /// A turn of the bot begins, in which the steps can ask (`able`; not in the air). The time since
    /// the last one hardly counts as "not asked for" (`TURN_GAP_COUNTS`), and not at all when the
    /// steps couldn't ask then either. How long a job has waited is unchanged: the walk counts.
    pub(super) fn turn(&mut self, now: Instant, able: bool) {
        if let Some((last, was_able)) = self.last_turn {
            let gap = now.duration_since(last);
            let counts = if was_able { gap.min(TURN_GAP_COUNTS) } else { Duration::ZERO };
            for (_, asked) in self.queued.values_mut() {
                *asked = (*asked + (gap - counts)).min(now);
            }
        }
        self.last_turn = Some((now, able));
    }

    /// Whether a job last asked for at `asked` isn't wanted any more. Between turns (the periodic
    /// lines are written during walks too) time stands still at the last one.
    fn forgotten(&self, asked: Instant, now: Instant) -> bool {
        let now = self.last_turn.map_or(now, |(t, _)| t);
        now.duration_since(asked) >= FORGOTTEN_AFTER
    }

    /// Whether the step for `kind` may set out now (see the module doc). Queues it if not.
    pub(super) fn ask(&mut self, kind: JobKind, now: Instant, a: Ask) -> bool {
        // (0: unknown)
        let near = a.distance > 0.0 && a.distance <= ERRAND_DETOUR;
        if !a.must && !near && self.off.get(&kind).is_some_and(|until| now < *until) {
            return false;
        }
        self.held.remove(&kind);
        if let Some((k, since)) = self.running {
            if now.duration_since(since) > RUNNING_FOR {
                self.running = None;
            } else if k == kind {
                return true;
            } else if !a.must {
                self.note(kind, now);
                return false;
            }
        }
        let fresh = self.note(kind, now);
        let since = self.queued[&kind].0;
        let waited = now.duration_since(since);
        let weight = kind.weight(waited);
        let mine = kind.rank(waited);
        let heaviest = self
            .queued
            .iter()
            .filter(|(k, (_, last))| **k != kind && !self.held.contains(k) && !self.forgotten(*last, now))
            .all(|(k, (s, _))| {
                let theirs = k.rank(now.duration_since(*s));
                theirs.partial_cmp(&mine).is_none_or(|o| o != std::cmp::Ordering::Greater)
            });
        // (overdue ones go heaviest first too: in the steps' fixed order the first asked used to
        // win, and the siege and the merchant, overdue again soon, kept a master waiting 50 min in
        // the simulation `no_job_starves_in_simulated_workloads`)
        let overdue = a.on_quest && weight >= QUEST_PRIORITY && a.distance > ERRAND_DETOUR && heaviest;
        let grant = a.must || (!a.on_quest && heaviest) || (a.on_quest && a.distance <= ERRAND_DETOUR) || overdue;
        if !grant {
            if fresh {
                debug!(job = kind.name(), on_quest = a.on_quest, distance = a.distance as i32, "job queued: waits for the quest");
            }
            return false;
        }
        let st = self.stats.entry(kind).or_default();
        st.run += 1;
        st.waited_secs += waited.as_secs_f64();
        st.waited_max = st.waited_max.max(waited.as_secs_f64());
        if overdue {
            st.overdue += 1;
            info!(job = kind.name(), waited_s = waited.as_secs(), weight = weight as i32, "job overdue: breaking off the quest for it");
        } else if waited > Duration::from_secs(5) {
            debug!(job = kind.name(), waited_s = waited.as_secs(), on_quest = a.on_quest, must = a.must, "job started");
        }
        self.queued.remove(&kind);
        self.running = Some((kind, now));
        true
    }

    /// Records that `kind` is wanted; true when it wasn't (newly queued).
    fn note(&mut self, kind: JobKind, now: Instant) -> bool {
        let since = self.queued.get(&kind).filter(|(_, last)| !self.forgotten(*last, now)).map(|(since, _)| *since);
        self.queued.insert(kind, (since.unwrap_or(now), now));
        since.is_none_or(|s| s == now)
    }

    /// The job `kind` is over (done, failed or given up).
    pub(super) fn done(&mut self, kind: JobKind) {
        if self.running.is_some_and(|(k, _)| k == kind) {
            self.running = None;
        }
        self.queued.remove(&kind);
        self.held.remove(&kind);
    }

    pub(super) fn running(&self) -> Option<JobKind> {
        self.running.map(|(k, _)| k)
    }

    /// For the periodic "jobs" line: `kind run/overdue avg-wait max-wait`, the jobs waiting now.
    pub(super) fn summary(&self, now: Instant) -> (String, String) {
        let ran = JobKind::ALL
            .iter()
            .filter_map(|k| self.stats.get(k).filter(|s| s.run > 0).map(|s| format!("{} {}/{} {:.0}s/{:.0}s", k.name(), s.run, s.overdue, s.waited_secs / s.run as f64, s.waited_max)))
            .collect::<Vec<_>>()
            .join(", ");
        let waiting = JobKind::ALL
            .iter()
            .filter_map(|k| self.queued.get(k).filter(|(_, last)| !self.forgotten(*last, now)).map(|(s, _)| format!("{} {}s", k.name(), now.duration_since(*s).as_secs())))
            .collect::<Vec<_>>()
            .join(", ");
        (ran, waiting)
    }
}

impl Bot<'_> {
    /// Whether the plan of the job `kind` is still under way (its step's own state).
    fn job_active(&self, kind: JobKind) -> bool {
        match kind {
            JobKind::Sell => self.bags.busy() || matches!(self.state, State::Selling { .. }),
            JobKind::Broker => self.market.busy() || matches!(self.state, State::Brokering { .. }),
            JobKind::CoinShop => self.coins.busy() || matches!(self.state, State::Shopping { quest: 0, .. }),
            JobKind::Train => self.gathering.training() || matches!(self.state, State::Training { .. }),
            JobKind::Siege => self.siege.busy(),
            JobKind::WorkOrder => self.brain.as_ref().is_some_and(|b| b.work_order().is_some()),
            JobKind::Gather => false,
            // (`warehouse`)
            JobKind::Warehouse => self.warehouse.busy(),
        }
    }

    /// We died on a job's way: after the second time it is called off (`JobQueue::died`) and its plan
    /// dropped, so quests go on.
    pub(super) fn died_on_job(&mut self) {
        let Some(kind) = self.jobs.died(Instant::now()) else { return };
        info!(job = kind.name(), map = self.world.world_id, "the way there keeps killing us: no such trips for a while");
        match kind {
            JobKind::Broker => self.broker_failed(),
            JobKind::Train => self.train_failed(),
            // (the other plans end by themselves within minutes, and don't set out again)
            _ => {}
        }
    }

    /// Every turn: the running job is over once its plan is (done, failed, given up).
    pub(super) fn release_jobs(&mut self) {
        // (in the air `choose_turn` goes to `airborne_step`: no errand asks)
        self.jobs.turn(Instant::now(), !self.world.flying);
        if let Some(kind) = self.jobs.running() {
            if !self.job_active(kind) {
                self.jobs.done(kind);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUEST: Ask = Ask { on_quest: true, distance: 900.0, must: false };
    const FREE: Ask = Ask { on_quest: false, distance: 900.0, must: false };

    fn mins(t0: Instant, m: u64) -> Instant {
        t0 + Duration::from_secs(m * 60)
    }

    /// On a quest a far job waits; it goes after the quest, at once for a short detour or a must.
    #[test]
    fn quests_first() {
        let t0 = Instant::now();
        let mut q = JobQueue::default();
        assert!(!q.ask(JobKind::Broker, t0, QUEST));
        assert!(q.ask(JobKind::Broker, mins(t0, 1), FREE), "after the quest");
        q.done(JobKind::Broker);
        assert!(q.ask(JobKind::Broker, mins(t0, 2), Ask { distance: 60.0, ..QUEST }), "a short detour");
        q.done(JobKind::Broker);
        assert!(q.ask(JobKind::Sell, mins(t0, 3), Ask { must: true, ..QUEST }), "a must");
    }

    /// Waiting adds weight: a merchant trip may break off a quest after 8 min, the broker after 18.
    #[test]
    fn aging_lets_no_job_starve() {
        let t0 = Instant::now();
        let mut q = JobQueue::default();
        for m in 0..8 {
            assert!(!q.ask(JobKind::Sell, mins(t0, m), QUEST), "minute {m}");
        }
        assert!(q.ask(JobKind::Sell, mins(t0, 8), QUEST), "overdue");
        assert_eq!(q.stats[&JobKind::Sell].overdue, 1);
        q.done(JobKind::Sell);
        let t1 = mins(t0, 10);
        for m in 0..18 {
            assert!(!q.ask(JobKind::Broker, mins(t1, m), QUEST), "minute {m}");
        }
        assert!(q.ask(JobKind::Broker, mins(t1, 18), QUEST));
    }

    /// One job at a time, the heaviest first; a job not asked for a while starts its wait again.
    #[test]
    fn one_at_a_time_heaviest_first() {
        let t0 = Instant::now();
        let mut q = JobQueue::default();
        // both wanted on a quest for 5 min: the merchant (20 + 50) outweighs the coin shop (5 + 15)
        for m in 0..5 {
            q.ask(JobKind::CoinShop, mins(t0, m), QUEST);
            q.ask(JobKind::Sell, mins(t0, m), QUEST);
        }
        let t = mins(t0, 5);
        assert!(!q.ask(JobKind::CoinShop, t, FREE), "the merchant weighs more");
        assert!(q.ask(JobKind::Sell, t, FREE));
        assert_eq!(q.running(), Some(JobKind::Sell));
        assert!(!q.ask(JobKind::CoinShop, t, FREE), "one at a time");
        assert!(q.ask(JobKind::Sell, t, FREE), "the running one goes on");
        q.done(JobKind::Sell);
        assert!(q.ask(JobKind::CoinShop, t, FREE));
        q.done(JobKind::CoinShop);
        // forgotten: the broker asked once, then not for 20 min, waits anew from then (18 min)
        q.ask(JobKind::Broker, t, QUEST);
        let t2 = mins(t, 20);
        for m in 0..18 {
            assert!(!q.ask(JobKind::Broker, mins(t2, m), QUEST), "minute {m} of the new wait");
        }
        assert!(q.ask(JobKind::Broker, mins(t2, 18), QUEST));
    }

    /// A walk or a fight of over `FORGOTTEN_AFTER` has no turns, so no step can ask: a waiting job
    /// keeps its place, and the walk counts as waiting.
    #[test]
    fn a_long_walk_keeps_the_place_in_the_queue() {
        let t0 = Instant::now();
        let mut q = JobQueue::default();
        q.turn(t0, true);
        assert!(!q.ask(JobKind::Sell, t0, QUEST));
        // 5 min on the way: still waiting (also for the periodic line, written during the walk)
        assert_eq!(q.summary(mins(t0, 4)).1, "merchant 240s");
        q.turn(mins(t0, 5), true);
        assert!(!q.ask(JobKind::Sell, mins(t0, 5), QUEST));
        // 5 min more: overdue since minute 8
        q.turn(mins(t0, 10), true);
        assert!(q.ask(JobKind::Sell, mins(t0, 10), QUEST), "the walks counted as waiting");
        assert_eq!(q.stats[&JobKind::Sell].waited_max, 600.0);
        // a long time in the air, in many turns that can't ask
        q.done(JobKind::Sell);
        let t1 = mins(t0, 20);
        q.turn(t1, true);
        assert!(!q.ask(JobKind::Sell, t1, QUEST));
        for s in 1..=600 {
            q.turn(t1 + Duration::from_secs(s), s == 600);
        }
        assert!(q.ask(JobKind::Sell, mins(t1, 10), QUEST), "nor does flying reset it");
    }

    /// (TODO 39) Two deaths on the way to the broker: no broker for an hour, other jobs go on, and
    /// one next to us still does.
    #[test]
    fn a_deadly_trip_is_called_off() {
        let t0 = Instant::now();
        let mut q = JobQueue::default();
        assert_eq!(q.died(t0), None, "no job");
        assert!(q.ask(JobKind::Broker, t0, FREE));
        assert_eq!(q.died(mins(t0, 3)), None, "once can happen");
        assert_eq!(q.died(mins(t0, 10)), Some(JobKind::Broker));
        assert_eq!(q.running(), None);
        assert!(!q.ask(JobKind::Broker, mins(t0, 11), FREE));
        assert_eq!(q.summary(mins(t0, 11)).1, "", "nor does it hold back the others");
        assert!(q.ask(JobKind::Broker, mins(t0, 12), Ask { distance: 30.0, ..FREE }), "right here");
        q.done(JobKind::Broker);
        assert!(q.ask(JobKind::Sell, mins(t0, 13), FREE));
        // the merchant counts by map, a siege is a siege
        assert!((14..18).all(|m| q.died(mins(t0, m)).is_none()));
        q.done(JobKind::Sell);
        assert!(!q.ask(JobKind::Broker, mins(t0, 69), FREE));
        assert!(q.ask(JobKind::Broker, mins(t0, 70), FREE), "an hour later");
        // two deaths far apart don't count together
        assert_eq!((q.died(mins(t0, 71)), q.died(mins(t0, 105))), (None, None));
    }

    /// (TODO 40) A merchant behind too many monsters: the broker goes meanwhile, and once the way is
    /// safer the wait counts.
    #[test]
    fn a_held_job_waits_without_blocking() {
        let t0 = Instant::now();
        let mut q = JobQueue::default();
        q.ask(JobKind::Sell, t0, QUEST);
        assert!(!q.ask(JobKind::Broker, t0, FREE), "the merchant weighs more");
        for m in 0..8 {
            q.hold(JobKind::Sell, mins(t0, m));
        }
        assert!(q.ask(JobKind::Broker, mins(t0, 7), FREE));
        q.done(JobKind::Broker);
        assert_eq!(q.summary(mins(t0, 7)).1, "merchant 420s");
        assert!(q.ask(JobKind::Sell, mins(t0, 8), QUEST), "overdue by now");
        // asked for again it counts again
        q.done(JobKind::Sell);
        q.hold(JobKind::Sell, mins(t0, 9));
        q.ask(JobKind::Sell, mins(t0, 9), QUEST);
        assert!(!q.ask(JobKind::Broker, mins(t0, 9), FREE));
    }

    /// A job that could have been asked for and wasn't is forgotten: after 2 min of turns, or a few
    /// turns between walks. Until then it holds back lighter ones.
    #[test]
    fn a_job_no_longer_wanted_is_forgotten() {
        let t0 = Instant::now();
        // standing around, a turn every 5 s
        let mut q = JobQueue::default();
        q.turn(t0, true);
        q.ask(JobKind::Sell, t0, QUEST);
        for i in 1..=24 {
            q.turn(t0 + Duration::from_secs(5 * i), true);
        }
        assert_eq!(q.summary(mins(t0, 2)).1, "");
        assert!(q.ask(JobKind::CoinShop, mins(t0, 2), FREE));
        // walk after walk, 3 min each
        let mut q = JobQueue::default();
        q.turn(t0, true);
        q.ask(JobKind::Sell, t0, QUEST);
        for i in 1..=3 {
            q.turn(mins(t0, 3 * i), true);
            assert!(!q.ask(JobKind::CoinShop, mins(t0, 3 * i), FREE), "turn {i}: the merchant still counts");
        }
        q.turn(mins(t0, 12), true);
        assert!(q.ask(JobKind::CoinShop, mins(t0, 12), FREE), "forgotten after 4 turns");
        q.done(JobKind::CoinShop);
        // wanted again: a new wait
        assert!(!q.ask(JobKind::Sell, mins(t0, 12), QUEST));
        assert_eq!(q.queued[&JobKind::Sell].0, mins(t0, 12));
    }

    /// Minutes until `kind` outweighs quest work (its overdue time).
    fn overdue_min(kind: JobKind) -> f64 {
        let (base, per_min) = kind.weights();
        (QUEST_PRIORITY - base) / per_min
    }

    /// How a bot's time goes in a simulation: questing, with breaks of `break_s` after quests of
    /// `quest_min` minutes (none: always questing); jobs wanted again `gap_min` after they end and
    /// taking `dur_min` minutes.
    #[derive(Clone, Copy)]
    struct Scenario {
        name: &'static str,
        quest_min: (u64, u64),
        break_s: Option<u64>,
        gap_min: (u64, u64),
        dur_min: (u64, u64),
    }

    /// What a run of the schedule gave, per kind: jobs served, overdue grants, waits (s).
    #[derive(Default)]
    struct Outcome {
        served: HashMap<JobKind, u32>,
        waits: HashMap<JobKind, Vec<f64>>,
        overdue: HashMap<JobKind, u32>,
        /// Seconds jobs ran while a quest was on (the time they took from quests).
        on_quest_job_s: f64,
        quest_s: f64,
        /// Wanted at the end and waiting longer than the bound: starving.
        starving: Vec<(JobKind, f64)>,
        /// Seconds each kind ran, and the run's length.
        ran_s: HashMap<JobKind, f64>,
        total_s: f64,
    }

    /// The order the bot's steps ask in (`Bot::choose_turn`) and how often each asks while it
    /// waits (the steps' own check intervals).
    const ASK_ORDER: [(JobKind, u64); 8] = [
        (JobKind::Siege, 10),
        (JobKind::Sell, 10),
        (JobKind::Broker, 30),
        (JobKind::CoinShop, 30),
        (JobKind::Train, 30),
        (JobKind::Gather, 10),
        (JobKind::WorkOrder, 10),
        (JobKind::Warehouse, 30),
    ];

    /// The longest any job may wait: its overdue time, then one turn of every other kind running
    /// ahead of it (a running job isn't broken off), plus the ask intervals; anything but a siege
    /// also lets a siege go ahead between each of those turns (sieges come first).
    fn bound_s(kind: JobKind, sc: &Scenario) -> f64 {
        let turn = sc.dur_min.1 as f64 * 60.0;
        let others = (JobKind::ALL.len() - 1) as f64 * turn;
        // (sieges go ahead of the rest until a job is starving)
        let sieges = if kind == JobKind::Siege { 0.0 } else { STARVING_AFTER.as_secs_f64() + turn };
        overdue_min(kind) * 60.0 + others + sieges + 120.0
    }

    /// Runs the schedule 4 h in 10 s turns with every kind wanted again and again.
    fn simulate(sc: Scenario, seed: u64) -> Outcome {
        use rand::{rngs::StdRng, Rng, SeedableRng};
        let mut rng = StdRng::seed_from_u64(seed);
        let t0 = Instant::now();
        let mut q = JobQueue::default();
        let mut out = Outcome::default();
        // when each kind is wanted (from), or wanted again (after a gap)
        let mut wanted: HashMap<JobKind, Instant> = JobKind::ALL.iter().map(|k| (*k, t0 + Duration::from_secs(rng.gen_range(0..600)))).collect();
        let mut running: Option<(JobKind, Instant)> = None;
        let mut last_ask: HashMap<JobKind, Instant> = HashMap::new();
        // the quest pattern: a quest until `quest_end`, then a break of `break_s`, then the next
        let mut quest_end = t0 + Duration::from_secs(60 * rng.gen_range(sc.quest_min.0..=sc.quest_min.1));
        let end = t0 + Duration::from_secs(4 * 3600);
        let mut t = t0;
        while t < end {
            let on_quest = match sc.break_s {
                None => true,
                Some(b) => {
                    if t >= quest_end + Duration::from_secs(b) {
                        quest_end = t + Duration::from_secs(60 * rng.gen_range(sc.quest_min.0..=sc.quest_min.1));
                    }
                    t < quest_end
                }
            };
            if on_quest {
                out.quest_s += 10.0;
            }
            // the running job ends: wanted again after a gap
            if let Some((k, until)) = running {
                if t < until {
                    *out.ran_s.entry(k).or_default() += 10.0;
                }
                if t >= until {
                    q.done(k);
                    running = None;
                    wanted.insert(k, t + Duration::from_secs(60 * rng.gen_range(sc.gap_min.0..=sc.gap_min.1)));
                } else if on_quest {
                    out.on_quest_job_s += 10.0;
                }
            }
            for &(k, every) in &ASK_ORDER {
                let Some(&since) = wanted.get(&k) else { continue };
                if t < since || running.is_some_and(|(r, _)| r == k) {
                    continue;
                }
                if last_ask.get(&k).is_some_and(|at| t.duration_since(*at) < Duration::from_secs(every)) {
                    continue;
                }
                last_ask.insert(k, t);
                if q.ask(k, t, Ask { on_quest, distance: 900.0, must: false }) {
                    *out.served.entry(k).or_default() += 1;
                    out.waits.entry(k).or_default().push(t.duration_since(since).as_secs_f64());
                    let dur = 60 * rng.gen_range(sc.dur_min.0..=sc.dur_min.1);
                    running = Some((k, t + Duration::from_secs(dur)));
                    wanted.remove(&k);
                }
            }
            t += Duration::from_secs(10);
            out.total_s += 10.0;
        }
        for (k, since) in &wanted {
            let waited = end.saturating_duration_since(*since).as_secs_f64();
            if waited > bound_s(*k, &sc) {
                out.starving.push((*k, waited));
            }
        }
        for k in JobKind::ALL {
            out.overdue.insert(k, q.stats.get(&k).map_or(0, |s| s.overdue));
        }
        out
    }

    const SCENARIOS: [Scenario; 5] = [
        Scenario { name: "always on a quest", quest_min: (5, 15), break_s: None, gap_min: (0, 10), dur_min: (1, 5) },
        Scenario { name: "quests with 60 s breaks", quest_min: (5, 15), break_s: Some(60), gap_min: (0, 10), dur_min: (1, 5) },
        Scenario { name: "every job wanted again at once", quest_min: (5, 15), break_s: None, gap_min: (0, 0), dur_min: (1, 5) },
        Scenario { name: "long jobs, short quests", quest_min: (2, 5), break_s: Some(60), gap_min: (0, 5), dur_min: (3, 10) },
        Scenario { name: "like a run: jobs every 20-60 min", quest_min: (5, 15), break_s: Some(60), gap_min: (20, 60), dur_min: (1, 3) },
    ];

    /// Simulated workloads (20 seeds × 4 scenarios × 4 h): every kind of job is served again and
    /// again, none waits past its bound (overdue time + one turn of each other kind), and none is
    /// left starving at the end. Prints a table per scenario (`--nocapture`).
    #[test]
    fn no_job_starves_in_simulated_workloads() {
        for sc in SCENARIOS {
            let mut served: HashMap<JobKind, u32> = HashMap::new();
            let mut waits: HashMap<JobKind, Vec<f64>> = HashMap::new();
            let mut overdue: HashMap<JobKind, u32> = HashMap::new();
            let (mut job_s, mut quest_s) = (0.0, 0.0);
            let mut ran_s: HashMap<JobKind, f64> = HashMap::new();
            let mut total_s = 0.0;
            for seed in 0..20 {
                let out = simulate(sc, seed);
                assert!(out.starving.is_empty(), "{}: seed {seed}: starving {:?}", sc.name, out.starving.iter().map(|(k, w)| (k.name(), *w as u64)).collect::<Vec<_>>());
                for k in JobKind::ALL {
                    *served.entry(k).or_default() += out.served.get(&k).copied().unwrap_or(0);
                    *overdue.entry(k).or_default() += out.overdue[&k];
                    waits.entry(k).or_default().extend(out.waits.get(&k).into_iter().flatten());
                }
                job_s += out.on_quest_job_s;
                quest_s += out.quest_s;
                total_s += out.total_s;
                for (k, v) in &out.ran_s {
                    *ran_s.entry(*k).or_default() += v;
                }
            }
            eprintln!("\n{} (20 runs x 4 h): jobs took {:.0} % of quest time", sc.name, 100.0 * job_s / quest_s.max(1.0));
            let all_jobs: f64 = ran_s.values().sum();
            eprintln!("  time spent (of {:.0} h simulated): quests {:.1} h ({:.0} %), jobs {:.1} h ({:.0} %)", total_s / 3600.0, (total_s - all_jobs) / 3600.0, 100.0 * (total_s - all_jobs) / total_s, all_jobs / 3600.0, 100.0 * all_jobs / total_s);
            for k in JobKind::ALL {
                let r = ran_s.get(&k).copied().unwrap_or(0.0);
                eprintln!("  TIME {:<11} {:>6.1} h {:>5.1} %", k.name(), r / 3600.0, 100.0 * r / total_s);
            }
            eprintln!("  {:<11} {:>6} {:>8} {:>9} {:>9} {:>9}", "job", "served", "overdue", "avg wait", "max wait", "bound");
            for k in JobKind::ALL {
                let w = &waits[&k];
                let max = w.iter().cloned().fold(0.0, f64::max);
                let avg = w.iter().sum::<f64>() / w.len().max(1) as f64;
                let bound = bound_s(k, &sc);
                eprintln!("  {:<11} {:>6} {:>8} {:>7.1}m {:>7.1}m {:>7.1}m", k.name(), served[&k], overdue[&k], avg / 60.0, max / 60.0, bound / 60.0);
                assert!(served[&k] > 20, "{}: {} served only {} times", sc.name, k.name(), served[&k]);
                assert!(max <= bound, "{}: {} waited {:.0} s, bound {:.0} s", sc.name, k.name(), max, bound);
            }
        }
    }

    /// Sieges come first: overdue after 2 min on a quest, and ahead of every other waiting job,
    /// overdue ones too, unless one of those is starving (overdue for `STARVING_AFTER`).
    #[test]
    fn sieges_come_first() {
        let m = |n: u64| Duration::from_secs(n * 60);
        // a fresh siege ranks above an overdue merchant trip and an overdue coin shop
        assert!(JobKind::Siege.rank(m(0)) > JobKind::Sell.rank(m(9)));
        assert!(JobKind::Siege.rank(m(0)) > JobKind::CoinShop.rank(m(33)));
        // a merchant trip overdue for 20 min (waited 28) is starving: it goes before the siege
        assert!(JobKind::Sell.rank(m(29)) > JobKind::Siege.rank(m(5)));
        // in the queue: the merchant overdue on a quest, a siege comes up; 2 min later both ask
        // (the merchant first, as `choose_turn` does): the siege gets it
        let t0 = Instant::now();
        let mut q = JobQueue::default();
        let t = mins(t0, 9);
        q.queued.insert(JobKind::Sell, (t0, t));
        assert!(!q.ask(JobKind::Siege, t, QUEST), "not at once on a quest");
        // (the steps ask every turn; one not asked for 2 min counts as no longer wanted)
        assert!(!q.ask(JobKind::Sell, t + m(1), QUEST), "the siege waiting outranks it");
        assert!(!q.ask(JobKind::Siege, t + m(1), QUEST));
        let t2 = t + m(2);
        assert!(!q.ask(JobKind::Sell, t2, QUEST), "the siege waits too, and comes first");
        assert!(q.ask(JobKind::Siege, t2, QUEST), "overdue after 2 min, first in line");
        q.done(JobKind::Siege);
        assert!(q.ask(JobKind::Sell, t2 + m(1), QUEST), "then the merchant (overdue since minute 8)");
    }

    #[test]
    fn weights_grow() {
        assert!(JobKind::Siege.weight(Duration::from_secs(2 * 60)) >= QUEST_PRIORITY);
        assert!(JobKind::CoinShop.weight(Duration::from_secs(30 * 60)) < QUEST_PRIORITY);
        assert!(JobKind::CoinShop.weight(Duration::from_secs(32 * 60)) >= QUEST_PRIORITY);
    }
}
