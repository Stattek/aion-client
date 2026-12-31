//! Long searches for a way (flights, take-off points, leaps): not the same one again and again, and not on the
//! threads the other bots need.
//!
//! 2026-12-31: the siege of 1141 over, some 20 bots stood in its hall, which nothing leads out of, and asked for
//! one quest goal after the other. Each took three searches of up to a second that can't find anything, on the
//! same threads as all bots and the status API: for a minute hardly anybody else got a turn.
//!
//! 1. [`InVain`]: what a bot looked for in vain, for `NO_WAY_FOR`, for each of its goals.
//! 2. [`Shut`]: places nothing leads out of, whatever the goal, known to all bots of a race.
//! 3. [`searching`]: the search runs apart from the other bots' work, `slots` of them at once.
//!
//! What stands in the way changes with a siege (gates, shields): both memories hold for one `sky` only
//! (`Bot::sky_key`).

use std::cell::Cell;
use std::sync::{Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use aion_nav::{LeapLimits, NavMap};
use aion_proto::game::types::{Position, Race};
use tracing::debug;

/// No way from here to there: not looked for again so soon.
pub(super) const NO_WAY_FOR: Duration = Duration::from_secs(60);
/// So many of a bot's searches are remembered.
const REMEMBERED: usize = 64;
/// A bot this close to where another found itself shut in is looked at: can it walk there, it is in the same place.
const SAME_PLACE: f32 = 10.0;
/// No ground this far away can be walked to from a place that is shut (`NavMap::confined`); a goal nearer than
/// that may still be a leap away.
pub(super) const SHUT_REACH: f32 = 100.0;
/// A search (the wait for its turn included) that takes this long is logged.
const LONG_SEARCH: Duration = Duration::from_secs(1);

/// What was looked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Search {
    /// A chain of flights (`air_hop`).
    Flights,
    /// Ground to take off from, or to land on, with a walk for the rest.
    TakeOff,
    Leap,
    /// A leap over a wide gap, once we are stuck.
    WideLeap,
    /// A walk whose first or last bit the navmesh misses.
    Stretch,
}

impl Search {
    /// Another search this close to the last one (both ends) finds the same. Next to a ledge a few steps matter.
    fn near(self) -> f32 {
        match self {
            Search::Flights => 10.0,
            _ => 3.0,
        }
    }
}

/// The searches of a bot that found no way.
#[derive(Debug, Default)]
pub(super) struct InVain(Vec<(Search, u64, Position, Position, Instant)>);

impl InVain {
    /// (One still remembered keeps its time: whoever asks again and again looks again all the same, a minute later.)
    pub(super) fn add(&mut self, what: Search, sky: u64, from: Position, to: Position, now: Instant) {
        if self.has(what, sky, from, to, now) {
            return;
        }
        self.0.retain(|(.., at)| now.duration_since(*at) < NO_WAY_FOR);
        if self.0.len() >= REMEMBERED {
            self.0.remove(0);
        }
        self.0.push((what, sky, from, to, now));
    }

    /// Whether this search found nothing just now.
    pub(super) fn has(&self, what: Search, sky: u64, from: Position, to: Position, now: Instant) -> bool {
        let near = |a: &Position, b: &Position| a.distance(b) < what.near();
        self.0.iter().any(|(w, s, f, t, at)| *w == what && *s == sky && near(f, &from) && near(t, &to) && now.duration_since(*at) < NO_WAY_FOR)
    }
}

/// A place nothing leads out of.
#[derive(Debug, Clone, Copy)]
pub(super) struct Shut {
    pub map: u32,
    pub race: Race,
    pub sky: u64,
    pub at: Position,
    /// How far whoever found out can fly: further, and there may be a way.
    pub reach: f32,
}

/// The places known to be shut, and since when.
#[derive(Debug, Default)]
pub(super) struct ShutPlaces(Vec<(Shut, Instant)>);

pub(super) static SHUT: LazyLock<Mutex<ShutPlaces>> = LazyLock::new(Mutex::default);

impl ShutPlaces {
    pub(super) fn add(&mut self, place: Shut, now: Instant) {
        self.0.retain(|(_, at)| now.duration_since(*at) < NO_WAY_FOR);
        self.0.push((place, now));
    }

    /// Whether `here` is in one of them (`joined`: one can walk between the two).
    pub(super) fn has(&self, here: &Shut, now: Instant, joined: impl Fn(Position, Position) -> bool) -> bool {
        self.0.iter().any(|(p, at)| {
            now.duration_since(*at) < NO_WAY_FOR
                && (p.map, p.race, p.sky) == (here.map, here.race, here.sky)
                && here.reach <= p.reach + 1.0
                && p.at.distance(&here.at) < SAME_PLACE
                && joined(here.at, p.at)
        })
    }
}

/// Whether no walk and no leap, nor the longest glide, leads away from `from`. (No flight: `NoTrip::nowhere`.)
pub(super) fn shut_on_foot(nav: &NavMap, from: [f32; 3], glide: (f32, f32)) -> bool {
    nav.confined(from, SHUT_REACH) && nav.find_way_off(from, &LeapLimits { glide: Some(glide), ..Default::default() }).is_none()
}

/// Turns for so many at once.
struct Slots {
    taken: Mutex<usize>,
    freed: Condvar,
}

static SLOTS: Slots = Slots { taken: Mutex::new(0), freed: Condvar::new() };

struct Slot<'a>(&'a Slots);

impl Slots {
    fn take(&self, most: usize) -> Slot<'_> {
        let taken = self.taken.lock().unwrap_or_else(|e| e.into_inner());
        let mut taken = self.freed.wait_while(taken, |n| *n >= most).unwrap_or_else(|e| e.into_inner());
        *taken += 1;
        Slot(self)
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        *self.0.taken.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        self.0.freed.notify_one();
    }
}

thread_local! {
    /// In a search already: one within it has its turn.
    static SEARCHING: Cell<bool> = const { Cell::new(false) };
}

/// Runs `search` so that the other bots go on meanwhile: this thread is no worker for as long as it takes (tokio
/// starts another), and half as many as there are workers search at once. Don't hold a lock another search takes.
pub(super) fn searching<T>(what: &'static str, search: impl FnOnce() -> T) -> T {
    let workers = tokio::runtime::Handle::try_current()
        .ok()
        .filter(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
        .map(|h| h.metrics().num_workers());
    // (in tests there is no runtime)
    let Some(workers) = workers.filter(|_| !SEARCHING.get()) else { return search() };
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            SEARCHING.set(false);
        }
    }
    tokio::task::block_in_place(|| {
        let asked = Instant::now();
        let _slot = SLOTS.take((workers / 2).max(1));
        let started = Instant::now();
        SEARCHING.set(true);
        let _done = Done;
        let found = search();
        if asked.elapsed() >= LONG_SEARCH {
            debug!(what, ms = started.elapsed().as_millis() as u64, waited_ms = (started - asked).as_millis() as u64, "a long search");
        }
        found
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn p(x: f32, z: f32) -> Position {
        Position { x, y: 0.0, z, heading: 0 }
    }

    #[test]
    fn several_goals_are_remembered() {
        let t0 = Instant::now();
        let mut v = InVain::default();
        for x in [100.0, 200.0, 300.0] {
            v.add(Search::Flights, 1, p(0.0, 0.0), p(x, 0.0), t0);
        }
        let has = |what, sky, from, to, s| v.has(what, sky, p(from, 0.0), p(to, 0.0), t0 + Duration::from_secs(s));
        assert!([100.0, 200.0, 300.0].iter().all(|x| has(Search::Flights, 1, 4.0, *x, 59)));
        assert!(!has(Search::Flights, 1, 0.0, 400.0, 1), "another goal");
        assert!(!has(Search::Flights, 1, 15.0, 100.0, 1), "from somewhere else");
        assert!(!has(Search::TakeOff, 1, 0.0, 100.0, 1), "another search");
        assert!(!has(Search::Flights, 2, 0.0, 100.0, 1), "a siege began or ended");
        assert!(!has(Search::Flights, 1, 0.0, 100.0, 60), "a minute later");
        // next to a ledge a few steps make a difference
        v.add(Search::Leap, 1, p(0.0, 0.0), p(20.0, 0.0), t0);
        assert!(v.has(Search::Leap, 1, p(1.0, 0.0), p(20.0, 0.0), t0) && !v.has(Search::Leap, 1, p(5.0, 0.0), p(20.0, 0.0), t0));
        // asked for (and noted) again and again, it is looked for again after a minute all the same
        for s in 1..60 {
            v.add(Search::Leap, 1, p(0.0, 0.0), p(20.0, 0.0), t0 + Duration::from_secs(s));
        }
        assert!(!v.has(Search::Leap, 1, p(0.0, 0.0), p(20.0, 0.0), t0 + NO_WAY_FOR));
        // and no more than so many
        for i in 0..200 {
            v.add(Search::Leap, 1, p(0.0, 0.0), p(i as f32 * 10.0, 0.0), t0);
        }
        assert_eq!(v.0.len(), REMEMBERED);
    }

    #[test]
    fn a_shut_place_is_known_to_all_of_the_race() {
        let t0 = Instant::now();
        let found = Shut { map: 1, race: Race::Asmodian, sky: 7, at: p(0.0, 0.0), reach: 700.0 };
        let mut places = ShutPlaces::default();
        places.add(found, t0);
        let joined = |a: Position, b: Position| (a.z - b.z).abs() < 3.0;
        let has = |here: Shut, s| places.has(&here, t0 + Duration::from_secs(s), joined);
        assert!(has(Shut { at: p(8.0, 0.0), reach: 600.0, ..found }, 59));
        assert!(!has(Shut { at: p(0.0, 6.8), ..found }, 1), "in the courtyard over the hall");
        assert!(!has(Shut { at: p(20.0, 0.0), ..found }, 1));
        assert!(!has(Shut { race: Race::Elyos, ..found }, 1), "other shields kill them");
        assert!(!has(Shut { sky: 8, ..found }, 1), "a siege began or ended");
        assert!(!has(Shut { reach: 900.0, ..found }, 1), "one with more flight time looks for itself");
        assert!(!has(Shut { map: 2, ..found }, 1));
        assert!(!has(found, 60));
    }

    /// More bots searching than there are workers: half the workers' number at once, and the rest of the bots go on.
    #[test]
    fn searches_leave_room_for_the_others() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).max_blocking_threads(32).enable_all().build().unwrap();
        let (now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        rt.block_on(async {
            let bots: Vec<_> = (0..12)
                .map(|_| {
                    let (now, most) = (now.clone(), most.clone());
                    tokio::spawn(async move {
                        searching("test", || {
                            most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                            // (one within it: no second turn to wait for)
                            searching("within", || std::thread::sleep(Duration::from_millis(100)));
                            now.fetch_sub(1, Ordering::SeqCst);
                        })
                    })
                })
                .collect();
            let other = tokio::spawn(async {
                let mut latest = Duration::ZERO;
                for _ in 0..20 {
                    let asked = Instant::now();
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    latest = latest.max(asked.elapsed());
                }
                latest
            });
            let latest = other.await.unwrap();
            assert!(latest < Duration::from_millis(90), "another bot waited {latest:?}");
            for b in bots {
                b.await.unwrap();
            }
        });
        assert_eq!(most.load(Ordering::SeqCst), 2);
    }
}
