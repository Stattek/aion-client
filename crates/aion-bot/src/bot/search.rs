//! Long searches for a way (flights, take-off points, leaps): not the same one again and again, and not on the
//! threads the other bots need.
//!
//! 2026-12-31: the siege of 1141 over, some 20 bots stood in its hall, which nothing leads out of, and asked for
//! one quest goal after the other. Each took three searches of up to a second that can't find anything, on the
//! same threads as all bots and the status API: for a minute hardly anybody else got a turn.
//!
//! 1. [`InVain`]: what a bot looked for in vain, for `NO_WAY_FOR`, for each of its goals.
//! 2. [`Shut`]: places nothing leads out of, whatever the goal, known to all bots of a race.
//! 3. [`Turn`] and [`searching`]: a few bots search at once, apart from the other bots' work. The rest wait in a queue, idle
//!    and without a thread, however many they are.
//!
//! What stands in the way changes with a siege (gates, shields): both memories hold for one `sky` only
//! (`Bot::sky_key`).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use aion_nav::{LeapLimits, NavMap};
use aion_proto::game::types::{Position, Race};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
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
/// A search, or a wait for the turn to, that takes this long is logged.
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

/// So many bots search at once (`set_most_searches`).
static TURNS: OnceLock<Arc<Semaphore>> = OnceLock::new();

/// Before the first bot starts: how many of them search at once, each on a thread besides the workers.
pub(crate) fn set_most_searches(most: usize) {
    let _ = TURNS.set(Arc::new(Semaphore::new(most.max(1))));
}

/// Until its turn to search comes a bot asks again for what it wants this often: something else may have come up.
pub(super) const ASK_AGAIN: Duration = Duration::from_secs(5);

type Place = Pin<Box<dyn Future<Output = OwnedSemaphorePermit> + Send>>;

/// A bot's turn to search. It waits for it without a thread, going on with its packets and steps: the bot loop looks
/// whether it `comes`, and after each step it is `over`.
pub(super) struct Turn {
    turns: Arc<Semaphore>,
    /// Our place among those who wait, and since when.
    place: Option<(Place, Instant)>,
    mine: Option<OwnedSemaphorePermit>,
}

impl Turn {
    pub(super) fn new() -> Self {
        Self::of(TURNS.get_or_init(|| Arc::new(Semaphore::new(1))).clone())
    }

    fn of(turns: Arc<Semaphore>) -> Self {
        Self { turns, place: None, mine: None }
    }

    /// Whether we may search in this step. If not, we have our place now (or had it already).
    pub(super) fn ask(&mut self) -> bool {
        if self.mine.is_none() && self.place.is_none() {
            // (nobody gets past those who wait: what is given back goes to them first)
            self.mine = self.turns.clone().try_acquire_owned().ok();
            if self.mine.is_none() {
                let turns = self.turns.clone();
                self.place = Some((Box::pin(async move { turns.acquire_owned().await.expect("never closed") }), Instant::now()));
            }
        }
        self.mine.is_some()
    }

    pub(super) fn waits(&self) -> bool {
        self.place.is_some()
    }

    /// Our turn has come. (Given up half way, as by `select!`, our place stays.)
    pub(super) async fn comes(&mut self) {
        let Some((place, since)) = self.place.as_mut() else { return std::future::pending().await };
        let mine = place.await;
        let waited = since.elapsed();
        self.place = None;
        self.mine = Some(mine);
        if waited >= LONG_SEARCH {
            debug!(waited_ms = waited.as_millis() as u64, "our turn to search");
        }
    }

    /// The step is done: the turn goes to the next one, used or not. `idle`: a fight or a walk took us away from
    /// what we wanted it for, and our place goes too.
    pub(super) fn over(&mut self, idle: bool) {
        self.mine = None;
        if !idle {
            self.place = None;
        }
    }
}

/// Runs `search` so that the other bots go on meanwhile: this thread is no worker for as long as it takes (tokio
/// starts another). Only in one's `Turn`: that is what keeps the threads few.
pub(super) fn searching<T>(what: &'static str, search: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    // (in tests there is no runtime)
    let workers = tokio::runtime::Handle::try_current().is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread);
    let found = if workers { tokio::task::block_in_place(search) } else { search() };
    if started.elapsed() >= LONG_SEARCH {
        debug!(what, ms = started.elapsed().as_millis() as u64, "a long search");
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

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

    /// 500 bots that all want to search, on 4 workers: two at once, no more threads than for ten, each gets its turn, and
    /// the others go on.
    #[test]
    fn hundreds_wait_without_a_thread() {
        const SEARCHES: usize = 2;
        const SPARE: usize = 1;
        let count = || Arc::new(AtomicUsize::new(0));
        let (threads, most_threads, now, most, done) = (count(), count(), count(), count(), count());
        let rt = {
            let (up, high, down) = (threads.clone(), most_threads.clone(), threads.clone());
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .max_blocking_threads(SEARCHES + SPARE)
                .on_thread_start(move || {
                    high.fetch_max(up.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                })
                .on_thread_stop(move || {
                    down.fetch_sub(1, Ordering::SeqCst);
                })
                .enable_all()
                .build()
                .unwrap()
        };
        let turns = Arc::new(Semaphore::new(SEARCHES));
        rt.block_on(async {
            let bots: Vec<_> = (0..500)
                .map(|_| {
                    let (turns, now, most, done) = (turns.clone(), now.clone(), most.clone(), done.clone());
                    // (the bot loop in short)
                    tokio::spawn(async move {
                        let mut turn = Turn::of(turns);
                        let mut tick = tokio::time::interval(Duration::from_millis(100));
                        loop {
                            tokio::select! {
                                _ = turn.comes(), if turn.waits() => {}
                                _ = tick.tick() => {}
                            }
                            if turn.ask() {
                                searching("test", || {
                                    most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                                    std::thread::sleep(Duration::from_millis(5));
                                    now.fetch_sub(1, Ordering::SeqCst);
                                });
                                turn.over(true);
                                done.fetch_add(1, Ordering::SeqCst);
                                return;
                            }
                            turn.over(true);
                        }
                    })
                })
                .collect();
            let mut latest = Duration::ZERO;
            for _ in 0..50 {
                latest = latest.max(
                    tokio::spawn(async {
                        let asked = Instant::now();
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        asked.elapsed()
                    })
                    .await
                    .unwrap(),
                );
            }
            assert!(done.load(Ordering::SeqCst) < 500, "they were done before");
            assert!(latest < Duration::from_millis(100), "another bot waited {latest:?}");
            for b in bots {
                tokio::time::timeout(Duration::from_secs(30), b).await.expect("everyone gets a turn").unwrap();
            }
        });
        assert_eq!((most.load(Ordering::SeqCst), done.load(Ordering::SeqCst)), (SEARCHES, 500));
        let threads = most_threads.load(Ordering::SeqCst);
        assert!(threads <= 4 + SEARCHES + SPARE, "{threads} threads");
    }

    /// First come, first served; who fights or walks meanwhile gives up its place, and a turn not used goes on.
    #[tokio::test]
    async fn places_are_kept_or_given_up() {
        let turns = Arc::new(Semaphore::new(1));
        let [mut a, mut b, mut c] = [(); 3].map(|_| Turn::of(turns.clone()));
        let comes = async |t: &mut Turn| tokio::time::timeout(Duration::from_millis(20), t.comes()).await.is_ok();
        assert!(a.ask() && a.ask() && !a.waits(), "free: at once");
        assert!(!b.ask() && b.waits() && !comes(&mut b).await);
        assert!(!c.ask() && !comes(&mut c).await);
        b.over(true); // a step without it: still waiting
        assert!(b.waits());
        // `b` is attacked: `c` is next
        b.over(false);
        assert!(!b.waits());
        a.over(true);
        assert!(!a.ask(), "not past the one who waits");
        assert!(!comes(&mut a).await && comes(&mut c).await && c.ask());
        // never used
        c.over(true);
        assert!(comes(&mut a).await && a.ask());
        // a bot that is gone holds nobody up
        assert!(!b.ask() && !comes(&mut b).await && !c.ask() && !comes(&mut c).await);
        drop(b);
        drop(a);
        assert!(comes(&mut c).await);
    }
}
