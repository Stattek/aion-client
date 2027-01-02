//! Group quest coordination between the bots of one process.
//!
//! The server gives every group member within range quest credit for a kill (and quest drops
//! where `drop_each_member` is set), so a group progresses everyone's quests at once when it goes
//! where their quests need it. Each bot in a group posts its next quest goal here; one member at
//! a time drives (does its quest tasks while the others follow and fight with it). A driver keeps
//! its turn while its quest moves or it gets closer to its goal (up to `MAX_TURN`), or for `TURN`
//! otherwise, and gives it up as
//! soon as it has nothing to do. The next driver is the member whose goal quest the most others
//! also have (they progress with it), then the nearest goal, then whoever drove least recently.
//! Players in a bot's group aren't in here; a group led by a player follows that player.
//! A goal that got nowhere for `STALLED_AFTER` of driving goes behind every other member's for
//! `STALLED_FOR` (2026-12-22: 13 bots got the wheel back for a quest that hadn't moved, 507 4 times
//! in 45 min for 24022).
//! A goal of a solo quest (one that sends the player into an instance of their own) never
//! drives: that member steps away and plays it alone while the others go on (`away`).
//! A driver far from the others makes them all walk (2026-12-23: a change of driver began 136 of 504
//! separations of over 100 m), so one with company goes first, and one that waited `STARVED` for the
//! wheel before that. A spread-out group meets first (`Meeting`), and members on an errand or
//! doing their own quests for now (`Aside`) aren't waited for.
//! Nearer counts for each map and way out of it on its own (`Legs`), so a goal several maps away moves
//! too, and the time a driver waits for the others (`GroupCoord::hold`) isn't its turn's.
//! A driver on its way to a flight keeps the wheel (`on_trip`): the walk to where it starts often leads away
//! from the goal, and whoever drives next begins such a trip anew.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use aion_proto::game::types::Position;

/// How long a member drives before the next one gets a turn, unless its quest keeps moving:
/// then until it stalls for `PROGRESS_GRACE`, at most `MAX_TURN`.
const TURN: Duration = Duration::from_secs(4 * 60);
const PROGRESS_GRACE: Duration = Duration::from_secs(2 * 60);
const MAX_TURN: Duration = Duration::from_secs(10 * 60);
/// Driven this long in all without the goal quest moving (status, vars, items) or the driver getting
/// nearer: the quest is stalled, and whoever else has a goal drives …
const STALLED_AFTER: Duration = Duration::from_secs(10 * 60);
/// … for this long (then it gets another chance).
const STALLED_FOR: Duration = Duration::from_secs(30 * 60);
/// A stalled driver still keeps the wheel this long, so it doesn't change hands with every goal
/// that comes and goes.
const LEAST_TURN: Duration = Duration::from_secs(60);
/// Goals not refreshed for this long are dropped (the bot left, or stopped questing).
const STALE: Duration = Duration::from_secs(60);
/// Getting this much closer to its goal counts as the driver moving on.
const CLOSER: f32 = 10.0;
/// Members this near a driver keep it company.
const COMPANY: f32 = 100.0;
/// A member with a goal that hasn't driven for this long goes first (2026-12-23: 20 of the 56 members
/// that left their group with stalled quests had never driven).
const STARVED: Duration = Duration::from_secs(20 * 60);
/// A driver on its way to a flight, or flying to its goal, keeps the wheel for this long at most (the
/// longest walks to a take-off point of 2026-12-25 were 4.5 km, 11 min, and monsters on the way) …
const TRIP_MOST: Duration = Duration::from_secs(15 * 60);
/// … and as long as it said so within this: it fights and rests on the way.
const TRIP_STALE: Duration = Duration::from_secs(90);
/// A driver waiting for the others says so every second or two; after a longer gap it did something else.
const HOLD_STALE: Duration = Duration::from_secs(10);
/// A meeting takes this long at most …
pub const MEET_MOST: Duration = Duration::from_secs(4 * 60);
/// … and the next one is called this much later.
const MEET_AGAIN: Duration = Duration::from_secs(5 * 60);
/// One before elite guards may take longer (the place can be 6 km away), and is called again sooner: without
/// it nobody passes them.
pub const GUARDS_MEET_MOST: Duration = Duration::from_secs(15 * 60);
const GUARDS_MEET_AGAIN: Duration = Duration::from_secs(2 * 60);
/// A meeting its driver didn't keep up for this long is over (it went on an errand, or away).
const MEET_STALE: Duration = Duration::from_secs(45);
/// A member is aside for this long after it last said so.
const ASIDE_STALE: Duration = Duration::from_secs(90);

/// Why a member can't come along now, though it isn't on a solo quest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aside {
    /// Off to a merchant, broker, master, …
    Errand,
    /// Couldn't catch up: its own quests for a while.
    OwnQuests,
}

/// Where a spread-out group gathers before its driver heads for a quest.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Meeting {
    pub map: u32,
    pub at: Position,
    /// Before elite guards: this many members besides the driver have to be there, and well.
    pub need: Option<usize>,
    since: Instant,
    /// When the driver last kept it up.
    seen: Instant,
    /// Up to when its time was taken off the driver's turn.
    counted: Instant,
}

impl Meeting {
    /// How long it may take.
    pub fn most(&self) -> Duration {
        if self.need.is_some() { GUARDS_MEET_MOST } else { MEET_MOST }
    }

    fn live(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.seen) < MEET_STALE && now.saturating_duration_since(self.since) < self.most()
    }
}

/// A flight transport a member took: where it lands, after how many seconds, and when it left.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ride {
    pub map: u32,
    pub end: Position,
    pub seconds: f32,
    pub since: Instant,
}

/// A bot's next quest goal.
#[derive(Debug, Clone, PartialEq)]
pub struct Want {
    pub quest: u32,
    pub map: u32,
    pub at: Position,
    /// Where the bot is (on `map`).
    pub here: Position,
    /// The goal quest's status, vars and items held (a change is progress).
    pub progress: u64,
    /// Every quest the bot has in progress.
    pub quests: Vec<u32>,
    /// A solo quest's goal: the group can't come along.
    pub solo: bool,
    /// A goal that takes the party: a group quest, or one in a group instance (`instance`).
    pub party: bool,
    pub instance: Option<u32>,
    /// The bot is inside a group instance now …
    pub inside: bool,
    /// … and this goal takes it out of there.
    pub leaves: bool,
    /// `at` is a teleporter or portal on the way to another map.
    pub by_hop: bool,
    /// The group has outleveled the quest: those whose quest suits it drive first (2026-12-24: level 40s
    /// followed each other's level 27-35 missions through Morheim for hours).
    pub outleveled: bool,
    /// How far the bot is from `at` (`f32::MAX` on another map).
    pub distance: f32,
}

/// The nearest a goal got on each map, towards something on it or towards a way off it (`Want::by_hop`):
/// distances of two of these say nothing about each other (quests 1931 and 4523, 2026-12-27).
type Legs = HashMap<(u32, bool), f32>;

/// Whether `w` is `CLOSER` than ever on its leg (a new leg is), noted in `legs`. Going back and forth between
/// two maps isn't, after the first time.
fn nearer(legs: &mut Legs, w: &Want) -> bool {
    let best = legs.get(&(w.map, w.by_hop)).copied();
    // (a goal on another map is `f32::MAX` away, and `MAX - CLOSER == MAX`: that was "closer" on every
    // call, TODO 34.25)
    let nearer = best.is_none_or(|b| w.distance <= b - CLOSER && w.distance < f32::MAX);
    if nearer {
        legs.insert((w.map, w.by_hop), w.distance);
    }
    nearer
}

/// The driver's way to its goal this turn.
#[derive(Debug)]
struct Closest {
    driver: u32,
    /// The quest's progress key.
    key: u64,
    legs: Legs,
    /// When it last got nearer.
    at: Instant,
}

/// How long a goal was driven without moving (earlier turns), until when that was, and the nearest it
/// ever got: nearer than that, it moves again.
#[derive(Debug)]
struct Idle {
    stood: Duration,
    until: Instant,
    legs: Legs,
}

#[derive(Debug, Default)]
struct GroupCoord {
    driver: Option<(u32, Instant)>,
    /// The driver waiting for the others (`hold`): how long in all this turn, and when it last did.
    held: Option<(Duration, Instant)>,
    /// The driver's trip by air this turn (`on_trip`): since when, and when it last said so.
    trip: Option<(Instant, Instant)>,
    /// The driver's quest progress key, and when it last changed.
    driver_progress: Option<(u32, u64, Instant)>,
    driver_closest: Option<Closest>,
    /// Goal quests by quest and progress. A quest that moves has another progress, so it starts afresh; members at the same
    /// point of the same quest are stalled together.
    idle: HashMap<(u32, u64), Idle>,
    /// Member → its goal (none: nothing to do) and when it was posted.
    wants: HashMap<u32, (Option<Want>, Instant)>,
    /// The driver whose turn last ended on a stalled goal, and when.
    gave_up: Option<(u32, Instant)>,
    /// Member → when its last turn ended.
    last_turn: HashMap<u32, Instant>,
    /// The driver waits at an instance's door for the party, as of.
    rally: Option<Instant>,
    /// A member found nothing left to do in this instance, which has no exit to walk to: the
    /// bots leave the group to be moved out (map, when).
    run_ended: Option<(u32, Instant)>,
    /// A tough monster a member wants pulled by the party's puller (`bot/pulls.rs`).
    pull: Option<PullCall>,
    /// Tough monsters the party left be (pull key), and when.
    pulls_skipped: HashMap<u32, Instant>,
    meeting: Option<Meeting>,
    /// When the last meeting was called or ended.
    met: Option<Instant>,
    /// When the last meeting before guards was called or ended.
    met_guards: Option<Instant>,
    /// Member → the flight transport it took last.
    rides: HashMap<u32, Ride>,
    /// Members that can't come along now, and when they last said so.
    aside: HashMap<u32, (Aside, Instant)>,
    /// Member → since when it takes part (for `STARVED`).
    joined: HashMap<u32, Instant>,
}

/// `GroupCoord::rank`: lower drives first.
type Rank = (u8, Reverse<u64>);

impl GroupCoord {
    /// Driven `STALLED_AFTER` without moving (`idle`).
    fn is_stalled(&self, w: &Want) -> bool {
        self.idle.get(&(w.quest, w.progress)).is_some_and(|i| i.stood >= STALLED_AFTER)
    }

    fn is_aside(&self, member: u32, now: Instant) -> bool {
        self.aside.get(&member).is_some_and(|(_, t)| now.saturating_duration_since(*t) < ASIDE_STALE)
    }

    /// How a member comes in for the wheel: 0 when it waited `STARVED` for it (the longest wait first,
    /// or those sharing a quest would take turns for ever), 1 with company, 2 when most members
    /// that could come are far from it.
    fn rank(&self, member: u32, w: &Want, now: Instant) -> Rank {
        let others: Vec<&Want> =
            self.wants.iter().filter(|(m, _)| **m != member && !self.is_aside(**m, now)).filter_map(|(_, (w, _))| w.as_ref().filter(|w| !w.solo)).collect();
        let near = others.iter().filter(|o| o.map == w.map && o.here.distance(&w.here) <= COMPANY).count();
        if near * 2 < others.len() {
            return (2, Reverse(0));
        }
        let since = self.last_turn.get(&member).or(self.joined.get(&member));
        match since.map(|t| now.saturating_duration_since(*t)).filter(|d| *d >= STARVED) {
            Some(waited) => (0, Reverse(waited.as_secs())),
            None => (1, Reverse(0)),
        }
    }

    /// The driver is on its way to a flight, or flying to its goal.
    fn on_trip(&self, now: Instant) -> bool {
        self.trip.is_some_and(|(since, seen)| now.saturating_duration_since(since) < TRIP_MOST && now.saturating_duration_since(seen) < TRIP_STALE)
    }

    /// The time of a meeting isn't the driver's: its turn, and the clocks of its goal, stand still.
    fn hold_turn(&mut self, now: Instant) {
        let Some(m) = self.meeting.as_mut().filter(|m| m.live(now)) else { return };
        let held = now.saturating_duration_since(m.counted);
        m.counted = now;
        self.clocks_later(held, now);
    }

    /// The driver waits for the others, at an instance's door or for those behind (repeated while it does):
    /// that time isn't its turn's either, up to `MAX_TURN` in a turn, so no wait keeps the wheel for ever.
    fn hold(&mut self, now: Instant) {
        let (all, last) = self.held.unwrap_or((Duration::ZERO, now));
        let waited = now.saturating_duration_since(last);
        let counts = waited < HOLD_STALE && all + waited <= MAX_TURN;
        if counts {
            self.clocks_later(waited, now);
        }
        self.held = Some((if counts { all + waited } else { all }, now));
    }

    fn clocks_later(&mut self, held: Duration, now: Instant) {
        let later = |t: &mut Instant| *t = (*t + held).min(now);
        if let Some((_, t)) = &mut self.driver {
            later(t);
        }
        if let Some((_, _, t)) = &mut self.driver_progress {
            later(t);
        }
        if let Some(c) = &mut self.driver_closest {
            later(&mut c.at);
        }
    }
}

/// A member's call for a pull: the party gathers by the monster and its puller starts the fight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PullCall {
    /// What names the pull (the pack's lowest object id).
    pub key: u32,
    /// The monster to pull, and where it stood.
    pub target: u32,
    pub at: Position,
    pub map: u32,
    /// When the first member called: the party's wait runs from here.
    pub since: Instant,
    /// When a member last asked for it.
    seen: Instant,
}

/// A pull call nobody repeated for this long is over (the callers went on, or the fight began).
const PULL_STALE: Duration = Duration::from_secs(10);
/// How long a pull the party gave up stays given up.
pub const PULL_SKIPPED_FOR: Duration = Duration::from_secs(120);

/// A rally flag not refreshed for this long is over (the driver went on, or away).
const RALLY_STALE: Duration = Duration::from_secs(30);
/// How long the end of an instance run is news to the other members.
const RUN_ENDED_FOR: Duration = Duration::from_secs(5 * 60);

/// A heal claim lasts this long past its cast (the way there, and the HP update back), and at least
/// `HEAL_CLAIM_LEAST`.
const HEAL_CLAIM_AFTER: Duration = Duration::from_millis(700);
const HEAL_CLAIM_LEAST: Duration = Duration::from_secs(1);
/// Someone about to die: a claimed heal that lands this much after ours doesn't count.
const HEAL_CLAIM_LATER: Duration = Duration::from_millis(500);
/// A healer resting in a fight that didn't say so again for this long is up.
const HEALER_REST_STALE: Duration = Duration::from_secs(3);

/// A heal under way: 128 of 535 at Sulfur's boss (2026-12-25) overlapped within 1.5 s.
#[derive(Debug, Clone, Copy)]
struct HealClaim {
    healer: u32,
    amount: u32,
    lands: Instant,
    until: Instant,
}

/// A healer about to heal `target` (`Coordinator::claim_heal`).
#[derive(Debug, Clone, Copy)]
pub struct HealAsk {
    pub healer: u32,
    pub target: u32,
    /// What the heal gives, and what the target lacks (or is about to).
    pub amount: u32,
    pub missing: u32,
    /// The target's HP %.
    pub hp: u32,
    pub tank: bool,
    /// About to die.
    pub urgent: bool,
    pub cast: Duration,
}

impl HealAsk {
    /// How many may heal the target at once.
    fn healers(&self) -> usize {
        match self.hp {
            0..=34 if self.tank => 3,
            0..=50 => 2,
            _ => 1,
        }
    }
}

/// What one of us does for somebody, so that the others needn't (`Coordinator::claim_aid`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Aid {
    /// Bringing it back to life.
    Raise,
    /// Hand of Reincarnation.
    Rebirth,
    Cleanse,
    Protect,
}

/// A dead bot says so every step while it waits for somebody to raise it; after this long without it waits no more.
const FALLEN_STALE: Duration = Duration::from_secs(3);
/// It waits this long in all for somebody who is on the way (`help_comes`).
pub const HELP_MOST: Duration = Duration::from_secs(60);
/// A bot that runs from something says so every step.
const FLEES_STALE: Duration = Duration::from_secs(2);

#[derive(Debug, Default)]
pub struct Coordinator {
    groups: Mutex<HashMap<u32, GroupCoord>>,
    /// The group each of our bots says it is in, and since when (`set_party`).
    parties: Mutex<HashMap<u32, (Option<u32>, Instant)>>,
    /// Character names of this process's bots (everyone else is a player).
    bot_names: Mutex<std::collections::HashSet<String>>,
    /// Character name → bot index (`--bots`), for log lines that name another bot (`BotName`).
    bot_indexes: Mutex<HashMap<String, u32>>,
    chat: Mutex<ChatBoard>,
    /// Hunting spots taken: (map, spot rounded to `GRIND_CELL` m) → bot (object id) → when.
    grind: Mutex<HashMap<(u32, i32, i32), HashMap<u32, Instant>>>,
    /// Each bot's quests by character name (`publish_quests`), for quest sharing.
    quest_views: Mutex<HashMap<String, QuestView>>,
    /// Heals under way, by target (object id).
    heals: Mutex<HashMap<u32, Vec<HealClaim>>>,
    /// Healers sitting for mana in a fight, and when they last said so.
    healers_resting: Mutex<HashMap<u32, Instant>>,
    /// Who does what for whom, and until when.
    aids: Mutex<HashMap<(Aid, u32), (u32, Instant)>>,
    /// Dead bots that wait to be raised: since when they are dead, and when they last said so.
    fallen: Mutex<HashMap<u32, (Instant, Instant)>>,
    /// Bots that run from something, and when they last said so.
    fleeing: Mutex<HashMap<u32, Instant>>,
}

/// A character name in a log line: one of our bots shows its index too (`Bottt(n=513)`, as
/// its own lines show `bot{n=513 name=Bottt}`), a player just the name.
pub struct BotName<'a>(pub &'a str);

impl std::fmt::Display for BotName<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match COORD.bot_index(self.0) {
            Some(n) => write!(f, "{}(n={n})", self.0),
            None => f.write_str(self.0),
        }
    }
}

impl std::fmt::Debug for BotName<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// A published `QuestView` older than this is no use.
const QUEST_VIEW_FRESH: Duration = Duration::from_secs(60);

/// One bot's quests as its group sees them, for quest sharing. It says itself what it would take: the
/// others don't know its quest log, its skills or what it gave up on (2026-12-25: 242 of 245 shared
/// quests were declined, picked by level and prerequisites alone).
#[derive(Debug, Clone)]
pub struct QuestView {
    /// Quests under way, which it could share.
    active: HashSet<u32>,
    /// Those of the other members' quests it would take (`Brain::would_take`).
    takes: HashSet<u32>,
    at: Instant,
}

impl QuestView {
    pub fn new(active: HashSet<u32>, takes: HashSet<u32>) -> Self {
        Self { active, takes, at: Instant::now() }
    }

    /// Whether this bot would start `quest` if it were shared.
    pub fn takes(&self, quest: u32) -> bool {
        self.takes.contains(&quest)
    }
}

/// Hunting spots closer than this are one spot for `Coordinator::grind_users`.
const GRIND_CELL: f32 = 5.0;
/// A claim on a hunting spot lasts this long unless renewed.
const GRIND_CLAIM: Duration = Duration::from_secs(10 * 60);

fn grind_key(map: u32, x: f32, y: f32) -> (u32, i32, i32) {
    (map, (x / GRIND_CELL).round() as i32, (y / GRIND_CELL).round() as i32)
}

/// How long the chat board remembers a line (said or claimed).
const CHAT_MEMORY: Duration = Duration::from_secs(60);
/// Unprompted lines the whole process may say per minute.
pub const CHAT_IDLE_PER_MIN: usize = 6;
/// Lines no bot repeats while they are among the last few said.
const CHAT_RECENT: usize = 16;

/// What the bots of this process said lately, so they talk like different people: one answer per
/// line heard, conversations that end, few unprompted lines a minute, no line twice in a row.
#[derive(Debug, Default)]
pub struct ChatBoard {
    /// (speaker, text) → how deep in a conversation that line was (0 = started it), when said.
    said: HashMap<(String, String), (u8, Instant)>,
    /// (speaker, text) a bot has taken to answer.
    claimed: HashMap<(String, String), Instant>,
    /// When the last unprompted lines went out.
    idle: std::collections::VecDeque<Instant>,
    /// The last lines said (table entries, before placeholders).
    recent: std::collections::VecDeque<&'static str>,
}

impl ChatBoard {
    fn forget_old(&mut self, now: Instant) {
        self.said.retain(|_, (_, t)| now.duration_since(*t) < CHAT_MEMORY);
        self.claimed.retain(|_, t| now.duration_since(*t) < CHAT_MEMORY);
        while self.idle.front().is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60)) {
            self.idle.pop_front();
        }
    }

    pub fn note_said(&mut self, speaker: &str, text: &str, depth: u8, line: &'static str, now: Instant) {
        self.forget_old(now);
        self.said.insert((speaker.to_string(), text.to_string()), (depth, now));
        self.recent.retain(|l| *l != line);
        self.recent.push_back(line);
        while self.recent.len() > CHAT_RECENT {
            self.recent.pop_front();
        }
    }

    /// The conversation depth of a line one of our bots said; 0 for anything else.
    pub fn depth(&self, speaker: &str, text: &str) -> u8 {
        self.said.get(&(speaker.to_string(), text.to_string())).map_or(0, |(d, _)| *d)
    }

    /// The first bot to ask answers the line; everyone after it gets false.
    pub fn claim(&mut self, speaker: &str, text: &str, now: Instant) -> bool {
        self.forget_old(now);
        let key = (speaker.to_string(), text.to_string());
        if self.claimed.contains_key(&key) {
            return false;
        }
        self.claimed.insert(key, now);
        true
    }

    /// Takes a slot for an unprompted line if the process hasn't used them all this minute.
    pub fn idle_slot(&mut self, now: Instant) -> bool {
        self.forget_old(now);
        if self.idle.len() >= CHAT_IDLE_PER_MIN {
            return false;
        }
        self.idle.push_back(now);
        true
    }

    pub fn is_recent(&self, line: &str) -> bool {
        self.recent.iter().any(|l| *l == line)
    }
}

/// Shared by every bot of the process.
pub static COORD: LazyLock<Coordinator> = LazyLock::new(Coordinator::default);

impl Coordinator {
    /// `me` hunts at that spot now (renews the claim; drops `me`'s claims elsewhere).
    pub fn claim_grind(&self, map: u32, x: f32, y: f32, me: u32) {
        let mut spots = self.grind.lock().unwrap();
        let now = Instant::now();
        for users in spots.values_mut() {
            users.retain(|bot, at| *bot != me && now.duration_since(*at) < GRIND_CLAIM);
        }
        spots.retain(|_, users| !users.is_empty());
        spots.entry(grind_key(map, x, y)).or_default().insert(me, now);
    }

    /// Other bots hunting at that spot now (bots crowded 10-15 to a spot, 2026-11-22).
    pub fn grind_users(&self, map: u32, x: f32, y: f32, me: u32) -> usize {
        let spots = self.grind.lock().unwrap();
        spots.get(&grind_key(map, x, y)).map_or(0, |users| users.iter().filter(|(bot, at)| **bot != me && at.elapsed() < GRIND_CLAIM).count())
    }

    /// Whether to cast this heal: not when those under way are enough, or enough healers are at it.
    /// Recorded when so, in place of the healer's last one. One for ourselves always goes.
    pub fn claim_heal(&self, ask: &HealAsk) -> bool {
        self.claim_heal_at(ask, Instant::now())
    }

    fn claim_heal_at(&self, ask: &HealAsk, now: Instant) -> bool {
        let lands = now + ask.cast;
        let mut heals = self.heals.lock().unwrap();
        heals.retain(|_, claims| {
            claims.retain(|c| now < c.until);
            !claims.is_empty()
        });
        if ask.healer != ask.target {
            let others = || heals.get(&ask.target).into_iter().flatten().filter(|c| c.healer != ask.healer);
            let coming: u32 = others().filter(|c| !ask.urgent || c.lands <= lands + HEAL_CLAIM_LATER).map(|c| c.amount).sum();
            if coming >= ask.missing || others().count() >= ask.healers() {
                return false;
            }
        }
        for claims in heals.values_mut() {
            claims.retain(|c| c.healer != ask.healer);
        }
        let until = now + (ask.cast + HEAL_CLAIM_AFTER).max(HEAL_CLAIM_LEAST);
        heals.entry(ask.target).or_default().push(HealClaim { healer: ask.healer, amount: ask.amount, lands, until });
        true
    }

    /// `by` does this for `whom`, for so long. False when somebody else is at it.
    pub fn claim_aid(&self, aid: Aid, whom: u32, by: u32, lasts: Duration) -> bool {
        self.claim_aid_at(aid, whom, by, lasts, Instant::now())
    }

    fn claim_aid_at(&self, aid: Aid, whom: u32, by: u32, lasts: Duration, now: Instant) -> bool {
        let mut aids = self.aids.lock().unwrap();
        aids.retain(|_, (_, until)| now < *until);
        if aids.get(&(aid, whom)).is_some_and(|(other, _)| *other != by) {
            return false;
        }
        aids.insert((aid, whom), (by, now + lasts));
        true
    }

    /// Whether nobody but `by` does this for `whom` now.
    pub fn aid_free(&self, aid: Aid, whom: u32, by: u32) -> bool {
        let now = Instant::now();
        self.aids.lock().unwrap().get(&(aid, whom)).is_none_or(|(other, until)| *other == by || now >= *until)
    }

    /// `by` gives this up, whomever it was for.
    pub fn drop_aid(&self, aid: Aid, by: u32) {
        self.aids.lock().unwrap().retain(|(a, _), (who, _)| *a != aid || *who != by);
    }

    /// The bot `me`, dead since then, waits for somebody to raise it.
    pub fn fell(&self, me: u32, since: Instant) {
        self.fallen.lock().unwrap().insert(me, (since, Instant::now()));
    }

    /// … no more: it is up, or on its way to where it is bound.
    pub fn rose(&self, me: u32) {
        self.fallen.lock().unwrap().remove(&me);
    }

    /// For how long that bot has been dead; `None` when it doesn't wait for anybody.
    pub fn dead_for(&self, who: u32) -> Option<Duration> {
        let (since, said) = *self.fallen.lock().unwrap().get(&who)?;
        (said.elapsed() < FALLEN_STALE).then(|| since.elapsed())
    }

    /// Whether somebody is about to raise `me`, dead since then: worth waiting for, up to `HELP_MOST`.
    pub fn help_comes(&self, me: u32, since: Instant) -> bool {
        self.help_comes_at(me, since, Instant::now())
    }

    fn help_comes_at(&self, me: u32, since: Instant, now: Instant) -> bool {
        now.saturating_duration_since(since) < HELP_MOST && self.aids.lock().unwrap().get(&(Aid::Raise, me)).is_some_and(|(_, until)| now < *until)
    }

    /// The bot `me` runs from something.
    pub fn flees(&self, me: u32) {
        self.fleeing.lock().unwrap().insert(me, Instant::now());
    }

    pub fn is_fleeing(&self, who: u32) -> bool {
        self.fleeing.lock().unwrap().get(&who).is_some_and(|t| t.elapsed() < FLEES_STALE)
    }

    /// `healer`'s heal won't land (refused, broken off, dead).
    pub fn release_heal(&self, healer: u32) {
        let mut heals = self.heals.lock().unwrap();
        for claims in heals.values_mut() {
            claims.retain(|c| c.healer != healer);
        }
        heals.retain(|_, claims| !claims.is_empty());
    }

    /// `me` wants to sit (or stay down) for mana in a fight: at most a third of the healers there
    /// at once (`near`: the others).
    pub fn rest_healer(&self, me: u32, near: &[u32]) -> bool {
        self.rest_healer_at(me, near, Instant::now())
    }

    fn rest_healer_at(&self, me: u32, near: &[u32], now: Instant) -> bool {
        let mut resting = self.healers_resting.lock().unwrap();
        resting.retain(|_, at| now.duration_since(*at) < HEALER_REST_STALE);
        let down = near.iter().filter(|id| **id != me && resting.contains_key(id)).count();
        if down >= (near.len() + 1) / 3 {
            resting.remove(&me);
            return false;
        }
        resting.insert(me, now);
        true
    }

    /// Up again.
    pub fn healer_up(&self, me: u32) {
        self.healers_resting.lock().unwrap().remove(&me);
    }

    /// Our quests as they are now, for the others' quest sharing.
    pub fn publish_quests(&self, name: &str, view: QuestView) {
        self.quest_views.lock().unwrap().insert(name.to_string(), view);
    }

    /// A bot's quests, if it published them lately.
    pub fn quest_view(&self, name: &str) -> Option<QuestView> {
        self.quest_views.lock().unwrap().get(name).filter(|v| v.at.elapsed() < QUEST_VIEW_FRESH).cloned()
    }

    /// The quests under way of these bots, as they published them lately: what they could share.
    pub fn active_quests<'a>(&self, names: impl Iterator<Item = &'a str>) -> HashSet<u32> {
        let views = self.quest_views.lock().unwrap();
        names.filter_map(|n| views.get(n)).filter(|v| v.at.elapsed() < QUEST_VIEW_FRESH).flat_map(|v| v.active.iter().copied()).collect()
    }

    /// The index of the bot playing `name` (logged next to the name, `BotName`).
    pub fn note_bot_index(&self, name: &str, index: u32) {
        self.bot_indexes.lock().unwrap().insert(name.to_string(), index);
    }

    pub fn bot_index(&self, name: &str) -> Option<u32> {
        self.bot_indexes.lock().unwrap().get(name).copied()
    }

    pub fn add_bot_name(&self, name: &str) {
        self.bot_names.lock().unwrap().insert(name.to_string());
    }

    /// Whether a character is one of our bots.
    pub fn is_bot_name(&self, name: &str) -> bool {
        self.bot_names.lock().unwrap().contains(name)
    }

    /// Whether `text` names one of our bots other than `me` (that bot answers it, not us).
    pub fn names_other_bot(&self, text_lower: &str, me: &str) -> bool {
        self.bot_names.lock().unwrap().iter().any(|n| n != me && n.len() >= 3 && text_lower.contains(&n.to_lowercase()))
    }

    /// The process-wide chat board (`ChatBoard`).
    pub fn chat(&self) -> std::sync::MutexGuard<'_, ChatBoard> {
        self.chat.lock().unwrap()
    }

    /// Posts `me`'s goal for group `group`.
    pub fn post(&self, group: u32, me: u32, want: Option<Want>) {
        let mut groups = self.groups.lock().unwrap();
        groups.entry(group).or_default().wants.insert(me, (want, Instant::now()));
    }

    /// Keeps `me`'s goal fresh while it is busy (walking, fighting) and can't recompute it.
    pub fn touch(&self, group: u32, me: u32) {
        let mut groups = self.groups.lock().unwrap();
        if let Some((_, t)) = groups.get_mut(&group).and_then(|g| g.wants.get_mut(&me)) {
            *t = Instant::now();
        }
    }

    /// The quest the group is at: its driver's.
    pub fn driven_quest(&self, group: u32) -> Option<u32> {
        let groups = self.groups.lock().unwrap();
        let g = groups.get(&group)?;
        let (driver, _) = g.driver?;
        g.wants.get(&driver)?.0.as_ref().map(|w| w.quest)
    }

    /// Whether `member` is one of our bots (it posts goals).
    pub fn is_bot(&self, group: u32, member: u32) -> bool {
        let groups = self.groups.lock().unwrap();
        groups.get(&group).is_some_and(|g| g.wants.get(&member).is_some_and(|(_, t)| t.elapsed() < STALE))
    }

    /// `me` is in `group` now, or in none.
    pub fn set_party(&self, me: u32, group: Option<u32>) {
        let mut parties = self.parties.lock().unwrap();
        if parties.get(&me).is_none_or(|(g, _)| *g != group) {
            parties.insert(me, (group, Instant::now()));
        }
    }

    /// How long `member`, one of our bots, has been in another group than `group`, or in none.
    pub fn elsewhere_for(&self, group: u32, member: u32) -> Option<Duration> {
        let parties = self.parties.lock().unwrap();
        parties.get(&member).filter(|(g, _)| *g != Some(group)).map(|(_, since)| since.elapsed())
    }

    /// Whether `member` is off on a solo quest (its fresh goal is solo).
    pub fn away(&self, group: u32, member: u32) -> bool {
        let groups = self.groups.lock().unwrap();
        groups.get(&group).and_then(|g| g.wants.get(&member)).is_some_and(|(w, t)| t.elapsed() < STALE && w.as_ref().is_some_and(|w| w.solo))
    }

    /// `me` can't come along for now (repeated while that is so), or can again (`None`).
    pub fn set_aside(&self, group: u32, me: u32, why: Option<Aside>) {
        let mut groups = self.groups.lock().unwrap();
        let aside = &mut groups.entry(group).or_default().aside;
        match why {
            Some(why) => {
                aside.insert(me, (why, Instant::now()));
            }
            None => {
                aside.remove(&me);
            }
        }
    }

    /// Whether `member` is on an errand or does its own quests for now: nobody waits for it.
    pub fn aside(&self, group: u32, member: u32) -> bool {
        let groups = self.groups.lock().unwrap();
        groups.get(&group).is_some_and(|g| g.is_aside(member, Instant::now()))
    }

    /// The group's meeting, while it is on.
    pub fn meeting(&self, group: u32) -> Option<Meeting> {
        let groups = self.groups.lock().unwrap();
        groups.get(&group).and_then(|g| g.meeting).filter(|m| m.live(Instant::now()))
    }

    /// Whether the group may meet (again): not within `MEET_AGAIN` of the last time.
    pub fn may_meet(&self, group: u32) -> bool {
        self.may_meet_at(group, Instant::now())
    }

    fn may_meet_at(&self, group: u32, now: Instant) -> bool {
        let groups = self.groups.lock().unwrap();
        groups.get(&group).and_then(|g| g.met).is_none_or(|t| now.saturating_duration_since(t) >= MEET_AGAIN)
    }

    /// The driver calls the group to `at`; none when it met lately.
    pub fn call_meeting(&self, group: u32, map: u32, at: Position) -> Option<Meeting> {
        self.call_meeting_at(group, map, at, Instant::now())
    }

    fn call_meeting_at(&self, group: u32, map: u32, at: Position, now: Instant) -> Option<Meeting> {
        if !self.may_meet_at(group, now) {
            return None;
        }
        let mut groups = self.groups.lock().unwrap();
        let g = groups.entry(group).or_default();
        g.met = Some(now);
        g.meeting = Some(Meeting { map, at, need: None, since: now, seen: now, counted: now });
        g.meeting
    }

    /// The driver calls the group to `at`, before guards that take `need` members besides it; none when
    /// that was tried just now.
    pub fn call_guards_meeting(&self, group: u32, map: u32, at: Position, need: usize) -> Option<Meeting> {
        self.call_guards_meeting_at(group, map, at, need, Instant::now())
    }

    fn call_guards_meeting_at(&self, group: u32, map: u32, at: Position, need: usize, now: Instant) -> Option<Meeting> {
        let mut groups = self.groups.lock().unwrap();
        let g = groups.entry(group).or_default();
        if g.met_guards.is_some_and(|t| now.saturating_duration_since(t) < GUARDS_MEET_AGAIN) {
            return None;
        }
        g.met_guards = Some(now);
        g.meeting = Some(Meeting { map, at, need: Some(need), since: now, seen: now, counted: now });
        g.meeting
    }

    /// `me` took a flight transport.
    pub fn rides(&self, group: u32, me: u32, ride: Ride) {
        self.groups.lock().unwrap().entry(group).or_default().rides.insert(me, ride);
    }

    /// The flight transport `member` took last.
    pub fn ride(&self, group: u32, member: u32) -> Option<Ride> {
        self.groups.lock().unwrap().get(&group).and_then(|g| g.rides.get(&member)).copied()
    }

    /// The driver still holds the meeting (one that ran out stays over).
    pub fn keep_meeting(&self, group: u32) {
        self.keep_meeting_at(group, Instant::now());
    }

    fn keep_meeting_at(&self, group: u32, now: Instant) {
        let mut groups = self.groups.lock().unwrap();
        if let Some(m) = groups.get_mut(&group).and_then(|g| g.meeting.as_mut()).filter(|m| m.live(now)) {
            m.seen = now;
        }
    }

    pub fn end_meeting(&self, group: u32) {
        let mut groups = self.groups.lock().unwrap();
        if let Some(g) = groups.get_mut(&group).filter(|g| g.meeting.is_some()) {
            let guards = g.meeting.take().is_some_and(|m| m.need.is_some());
            *(if guards { &mut g.met_guards } else { &mut g.met }) = Some(Instant::now());
        }
    }

    /// `me` is on its way to a flight, or flying to its goal (repeated while it is): the driver keeps the
    /// wheel meanwhile, up to `TRIP_MOST` in a turn.
    pub fn on_trip(&self, group: u32, me: u32) {
        self.on_trip_at(group, me, Instant::now());
    }

    fn on_trip_at(&self, group: u32, me: u32, now: Instant) {
        let mut groups = self.groups.lock().unwrap();
        let Some(g) = groups.get_mut(&group).filter(|g| g.driver.is_some_and(|(d, _)| d == me)) else { return };
        let since = g.trip.map_or(now, |(since, _)| since);
        if now.saturating_duration_since(since) < TRIP_MOST {
            g.trip = Some((since, now));
        }
    }

    /// `me`, driving, waits for members that fell behind (repeated while it does).
    pub fn hold_wheel(&self, group: u32, me: u32) {
        let mut groups = self.groups.lock().unwrap();
        if let Some(g) = groups.get_mut(&group).filter(|g| g.driver.is_some_and(|(d, _)| d == me)) {
            g.hold(Instant::now());
        }
    }

    /// The member who drives now (`members`: the whole group, us included), choosing the next
    /// one when the turn is over. `None` when no bot has anything to do.
    pub fn driver(&self, group: u32, members: &[u32]) -> Option<u32> {
        self.driver_at(group, members, Instant::now())
    }

    fn driver_at(&self, group: u32, members: &[u32], now: Instant) -> Option<u32> {
        let mut groups = self.groups.lock().unwrap();
        let g = groups.entry(group).or_default();
        g.wants.retain(|m, (_, t)| members.contains(m) && now.saturating_duration_since(*t) < STALE);
        g.idle.retain(|_, i| now.saturating_duration_since(i.until) < STALLED_FOR);
        g.joined.retain(|m, _| g.wants.contains_key(m));
        for m in g.wants.keys() {
            g.joined.entry(*m).or_insert(now);
        }
        g.hold_turn(now);
        if let Some((d, since)) = g.driver {
            // a solo goal ends the turn like having none; so does a goal outside the instance
            // while another member still has one in it
            let stay = stay_inside(&g.wants);
            let goal = g.wants.get(&d).and_then(|(w, _)| w.clone()).filter(|w| !w.solo && !(stay && (w.leaves || !w.inside)));
            if let Some(w) = &goal {
                // progress keeps the turn going
                let key = (w.quest as u64) << 40 ^ w.progress;
                match g.driver_progress {
                    Some((pd, k, _)) if pd == d && k == key => {}
                    _ => g.driver_progress = Some((d, key, now)),
                }
                // walking to the goal (not just wandering around it) also counts
                match &mut g.driver_closest {
                    Some(c) if c.driver == d && c.key == key => {
                        if nearer(&mut c.legs, w) {
                            c.at = now;
                        }
                    }
                    slot => {
                        let mut legs = Legs::new();
                        nearer(&mut legs, w);
                        *slot = Some(Closest { driver: d, key, legs, at: now });
                    }
                }
                // nearer than in any turn before: what those stood still for is forgotten
                let idle = g.idle.entry((w.quest, w.progress)).or_insert_with(|| Idle { stood: Duration::ZERO, until: now, legs: Legs::new() });
                if nearer(&mut idle.legs, w) {
                    idle.stood = Duration::ZERO;
                    idle.until = now;
                }
            }
            let fresh = |t: Instant| now.saturating_duration_since(t) < PROGRESS_GRACE;
            let moving = g.driver_progress.is_some_and(|(pd, _, t)| pd == d && fresh(t)) || g.driver_closest.as_ref().is_some_and(|c| c.driver == d && fresh(c.at));
            // (the time of a trip isn't the turn's: it goes on where the flight ends)
            let on_trip = g.on_trip(now);
            let flown = g.trip.map_or(Duration::ZERO, |(from, seen)| seen.saturating_duration_since(from));
            let driven = now.saturating_duration_since(since).saturating_sub(flown);
            let turn_left = on_trip || driven < TURN || (moving && driven < MAX_TURN);
            // how long this goal has got nowhere, earlier turns included
            let mut stalled = false;
            if let Some(w) = &goal {
                let progress = g.driver_progress.filter(|(pd, _, _)| *pd == d).map_or(since, |(_, _, t)| t);
                let closer = g.driver_closest.as_ref().filter(|c| c.driver == d).map_or(since, |c| c.at);
                let this_turn = now.saturating_duration_since(progress.max(closer));
                let id = (w.quest, w.progress);
                let idle = g.idle.get(&id).map_or(Duration::ZERO, |i| i.stood) + this_turn;
                stalled = idle >= STALLED_AFTER;
                let others = g.wants.iter().any(|(m, (ow, _))| {
                    *m != d && ow.as_ref().is_some_and(|ow| !ow.solo && !(stay && (ow.leaves || !ow.inside)) && !g.is_stalled(ow))
                });
                if turn_left && !(stalled && others && driven >= LEAST_TURN && !on_trip) {
                    return Some(d);
                }
                if let Some(i) = g.idle.get_mut(&id) {
                    i.stood = idle;
                    i.until = now;
                }
            }
            if stalled {
                g.gave_up = Some((d, now));
            }
            g.last_turn.insert(d, now);
        }
        let from = g.driver.and_then(|(d, _)| g.wants.get(&d)).and_then(|(w, _)| w.clone());
        let next = pick_driver(&g.wants, &g.last_turn, g.driver.map(|(d, _)| d), from.as_ref(), &|w| g.is_stalled(w), &|m, w| g.rank(m, w, now));
        g.driver = next.map(|d| (d, now));
        g.trip = None;
        g.held = None;
        g.driver_progress = None;
        g.driver_closest = None;
        next
    }

    /// Whether `member` last lost the wheel because its goal got nowhere (for the log).
    pub fn gave_up(&self, group: u32, member: u32) -> bool {
        let groups = self.groups.lock().unwrap();
        groups.get(&group).and_then(|g| g.gave_up).is_some_and(|(m, t)| m == member && t.elapsed() < STALE)
    }

    /// The group's driver waits at an instance's door (refreshed while it does, and its turn stands still),
    /// or stopped.
    pub fn set_rally(&self, group: u32, on: bool) {
        let now = Instant::now();
        let mut groups = self.groups.lock().unwrap();
        let g = groups.entry(group).or_default();
        g.rally = on.then_some(now);
        if on {
            g.hold(now);
        }
    }

    /// Whether the group is gathering at an instance's door.
    pub fn rallying(&self, group: u32) -> bool {
        let groups = self.groups.lock().unwrap();
        groups.get(&group).is_some_and(|g| g.rally.is_some_and(|t| t.elapsed() < RALLY_STALE))
    }

    /// Calls for (or repeats the call for) a pull of `target`. Gives the group's live call: this
    /// one, or an earlier one for another monster (one pull at a time). `None` when the party
    /// gave this pull up lately (`end_pull` with `skipped`).
    pub fn call_pull(&self, group: u32, key: u32, target: u32, map: u32, at: Position) -> Option<PullCall> {
        self.call_pull_at(group, key, target, map, at, Instant::now())
    }

    fn call_pull_at(&self, group: u32, key: u32, target: u32, map: u32, at: Position, now: Instant) -> Option<PullCall> {
        let mut groups = self.groups.lock().unwrap();
        let g = groups.entry(group).or_default();
        g.pulls_skipped.retain(|_, t| now.duration_since(*t) < PULL_SKIPPED_FOR);
        if g.pulls_skipped.contains_key(&key) {
            return None;
        }
        match &mut g.pull {
            Some(c) if now.duration_since(c.seen) < PULL_STALE && c.map == map => {
                if c.key == key {
                    c.seen = now;
                }
                Some(*c)
            }
            slot => {
                let c = PullCall { key, target, at, map, since: now, seen: now };
                *slot = Some(c);
                Some(c)
            }
        }
    }

    /// The group's live pull call.
    pub fn pull_call(&self, group: u32) -> Option<PullCall> {
        let groups = self.groups.lock().unwrap();
        groups.get(&group).and_then(|g| g.pull).filter(|c| c.seen.elapsed() < PULL_STALE)
    }

    /// A member resting for the called pull keeps the call alive meanwhile.
    pub fn keep_pull(&self, group: u32, key: u32) {
        let mut groups = self.groups.lock().unwrap();
        if let Some(c) = groups.get_mut(&group).and_then(|g| g.pull.as_mut()).filter(|c| c.key == key && c.seen.elapsed() < PULL_STALE) {
            c.seen = Instant::now();
        }
    }

    /// The call for `key` is over: the fight began, or (`skipped`) the party leaves it be.
    pub fn end_pull(&self, group: u32, key: u32, skipped: bool) {
        let mut groups = self.groups.lock().unwrap();
        let g = groups.entry(group).or_default();
        if g.pull.is_some_and(|c| c.key == key) {
            g.pull = None;
        }
        if skipped {
            g.pulls_skipped.insert(key, Instant::now());
        }
    }

    /// The party leaves `ids` be too, whatever pack they are called with.
    pub fn skip_pulls(&self, group: u32, ids: &[u32]) {
        let mut groups = self.groups.lock().unwrap();
        let now = Instant::now();
        groups.entry(group).or_default().pulls_skipped.extend(ids.iter().map(|&id| (id, now)));
    }

    /// The group's run in instance `map` is over, and the way out is leaving the group.
    pub fn end_run(&self, group: u32, map: u32) {
        let mut groups = self.groups.lock().unwrap();
        groups.entry(group).or_default().run_ended = Some((map, Instant::now()));
    }

    /// The instance whose run a member ended lately (`end_run`).
    pub fn run_ended(&self, group: u32) -> Option<u32> {
        let groups = self.groups.lock().unwrap();
        groups.get(&group).and_then(|g| g.run_ended).filter(|(_, t)| t.elapsed() < RUN_ENDED_FOR).map(|(m, _)| m)
    }

    /// Forget a group (disbanded).
    pub fn leave(&self, group: u32, me: u32) {
        let mut groups = self.groups.lock().unwrap();
        if let Some(g) = groups.get_mut(&group) {
            g.wants.remove(&me);
            g.aside.remove(&me);
            g.rides.remove(&me);
            if g.driver.is_some_and(|(d, _)| d == me) {
                g.driver = None;
                g.trip = None;
                g.held = None;
            }
            if g.wants.is_empty() {
                groups.remove(&group);
            }
        }
    }
}

/// The next driver: a member with a (group) goal other than `previous` (unless it is the only one, or
/// all others' goals are `stalled` and its own isn't); one whose goal isn't stalled, then one whose goal takes the party first (a group quest, an instance: what the party is together
/// for), then by `rank` (`GroupCoord::rank`: waited long, in company, far from the others), then the one whose goal quest or instance most other members also have, then the nearest to the previous driver's
/// goal `from` (100 m bands), then the least recent driver.
/// A member inside a group instance has a goal in there: the party stays (nobody whose goal
/// leads out, or who stands outside, drives).
fn stay_inside(wants: &HashMap<u32, (Option<Want>, Instant)>) -> bool {
    wants.values().any(|(w, _)| w.as_ref().is_some_and(|w| !w.solo && w.inside && !w.leaves))
}

fn pick_driver(wants: &HashMap<u32, (Option<Want>, Instant)>, last_turn: &HashMap<u32, Instant>, previous: Option<u32>, from: Option<&Want>, stalled: &dyn Fn(&Want) -> bool, rank: &dyn Fn(u32, &Want) -> Rank) -> Option<u32> {
    let stay = stay_inside(wants);
    let with_goal: Vec<(u32, Want)> = wants.iter().filter_map(|(m, (w, _))| w.clone().filter(|w| !w.solo && !(stay && (w.leaves || !w.inside))).map(|w| (*m, w))).collect();
    let shares = |ow: &Want, w: &Want| ow.quests.contains(&w.quest) || (w.instance.is_some() && ow.instance == w.instance);
    let sharing = |m: u32, w: &Want| wants.iter().filter(|(o, (ow, _))| **o != m && ow.as_ref().is_some_and(|ow| shares(ow, w))).count();
    let candidates: Vec<&(u32, Want)> = match with_goal.iter().filter(|(m, _)| Some(*m) != previous).collect::<Vec<_>>() {
        others if others.iter().any(|(_, w)| !stalled(w)) || (!others.is_empty() && with_goal.iter().all(|(_, w)| stalled(w))) => others,
        _ => with_goal.iter().collect(),
    };
    let distance = |w: &Want| match from {
        Some(f) if f.map == w.map => f.at.distance(&w.at),
        Some(_) => 100_000.0,
        None => 0.0,
    };
    candidates
        .into_iter()
        .min_by_key(|(m, w)| {
            let waited = last_turn.get(m).map_or(u64::MAX, |t| t.elapsed().as_secs());
            (stalled(w), !w.party, w.outleveled, rank(*m, w), Reverse(sharing(*m, w)), (distance(w) / 100.0) as u64, Reverse(waited), *m)
        })
        .map(|(m, _)| *m)
}

#[cfg(test)]
mod tests {
    #[test]
    fn bots_spread_over_hunting_spots() {
        let c = Coordinator::default();
        let map = 999_000_001;
        assert_eq!(c.grind_users(map, 2312.9, 1141.7, 1), 0);
        c.claim_grind(map, 2312.9, 1141.7, 2);
        c.claim_grind(map, 2313.6, 1140.9, 3); // the same spot, a step away
        assert_eq!(c.grind_users(map, 2312.9, 1141.7, 1), 2);
        assert_eq!(c.grind_users(map, 2312.9, 1141.7, 2), 1, "not counting ourselves");
        // bot 2 moves on: its old claim goes
        c.claim_grind(map, 2169.3, 1220.4, 2);
        assert_eq!(c.grind_users(map, 2312.9, 1141.7, 1), 1);
        assert_eq!(c.grind_users(map, 2169.3, 1220.4, 1), 1);
        assert_eq!(c.grind_users(map + 1, 2169.3, 1220.4, 1), 0, "another map");
    }

    use super::*;

    /// Another bot's name in a log line carries its index; a player's doesn't.
    #[test]
    fn bot_names_show_their_index() {
        COORD.note_bot_index("Bottt", 513);
        assert_eq!(BotName("Bottt").to_string(), "Bottt(n=513)");
        assert_eq!(format!("{:?}", BotName("Bottt")), "Bottt(n=513)");
        assert_eq!(BotName("SomePlayer").to_string(), "SomePlayer");
    }

    fn want(quest: u32, map: u32, x: f32) -> Option<Want> {
        Some(Want { quest, map, at: Position { x, y: 0.0, z: 0.0, heading: 0 }, here: Position { x: 0.0, y: 0.0, z: 0.0, heading: 0 }, progress: 0, quests: vec![quest], solo: false, party: false, instance: None, inside: false, leaves: false, by_hop: false, outleveled: false, distance: x })
    }

    fn solo(quest: u32) -> Option<Want> {
        want(quest, 5, 0.0).map(|w| Want { solo: true, ..w })
    }

    #[test]
    fn chat_board() {
        let mut b = ChatBoard::default();
        let t = Instant::now();
        // one bot answers a line, later ones don't; after a minute the line is forgotten
        assert!(b.claim("Bob", "hi", t));
        assert!(!b.claim("Bob", "hi", t + Duration::from_secs(5)));
        assert!(b.claim("Bob", "hi", t + Duration::from_secs(61)));
        // depth of what our bots said
        b.note_said("Al", "sup", 2, "sup", t);
        assert_eq!((b.depth("Al", "sup"), b.depth("Al", "yo"), b.depth("Zed", "sup")), (2, 0, 0));
        assert!(b.is_recent("sup") && !b.is_recent("yo"));
        // the per-minute cap on unprompted lines
        let n = (0..10).filter(|i| b.idle_slot(t + Duration::from_secs(*i))).count();
        assert_eq!(n, CHAT_IDLE_PER_MIN);
        assert!(b.idle_slot(t + Duration::from_secs(61)));
    }

    #[test]
    fn a_leader_in_another_group() {
        let c = Coordinator::default();
        assert_eq!(c.elsewhere_for(9, 1), None, "a player: we don't know");
        c.set_party(1, Some(9));
        assert_eq!(c.elsewhere_for(9, 1), None);
        assert!(c.elsewhere_for(8, 1).is_some());
        c.set_party(1, None);
        assert!(c.elsewhere_for(9, 1).is_some());
    }

    #[test]
    fn party_goals_drive_first_and_the_party_stays_inside() {
        let c = Coordinator::default();
        let members = [1, 2, 3];
        // 1 has a plain quest nearby, 2 a quest in instance 300 that 3 also wants a party for
        c.post(9, 1, want(1001, 5, 1.0));
        c.post(9, 2, want(2002, 5, 900.0).map(|w| Want { party: true, instance: Some(300), ..w }));
        c.post(9, 3, want(3003, 5, 500.0).map(|w| Want { party: true, instance: Some(300), ..w }));
        let d = c.driver(9, &members).unwrap();
        assert!(d == 2 || d == 3, "a party goal drives first: {d}");
        // inside: 2 still has a goal there, 3's next goal leads out, 1 never got in
        let inside = |w: Want| Want { map: 300, inside: true, ..w };
        c.post(9, 2, want(2002, 300, 10.0).map(inside));
        c.post(9, 3, want(1001, 300, 5.0).map(inside).map(|w| Want { leaves: true, ..w }));
        c.post(9, 1, want(1001, 5, 1.0));
        let g = |c: &Coordinator| c.groups.lock().unwrap().get(&9).map(|g| stay_inside(&g.wants));
        assert_eq!(g(&c), Some(true));
        // whoever drove, the turn goes to (or stays with) the one with the goal inside
        assert_eq!(c.driver(9, &members), Some(2));
        c.groups.lock().unwrap().get_mut(&9).unwrap().driver = Some((3, Instant::now()));
        assert_eq!(c.driver(9, &members), Some(2), "a goal that leaves doesn't keep the turn");
        // nothing left inside: the one who leads out may drive
        c.post(9, 2, None);
        c.groups.lock().unwrap().get_mut(&9).unwrap().driver = None;
        let d = c.driver(9, &members).unwrap();
        assert!(d == 3 || d == 1);
        // door and run flags
        assert!(!c.rallying(9));
        c.set_rally(9, true);
        assert!(c.rallying(9));
        c.set_rally(9, false);
        assert!(!c.rallying(9) && c.run_ended(9).is_none());
        c.end_run(9, 300);
        assert_eq!(c.run_ended(9), Some(300));
    }

    #[test]
    fn quests_of_the_groups_level_first() {
        let c = Coordinator::default();
        c.post(9, 1, want(24024, 5, 10.0).map(|w| Want { outleveled: true, ..w }));
        c.post(9, 2, want(2628, 5, 900.0));
        assert_eq!(c.driver(9, &[1, 2]), Some(2));
        // nobody else has a goal: it does
        c.post(8, 1, want(24024, 5, 10.0).map(|w| Want { outleveled: true, ..w }));
        assert_eq!(c.driver(8, &[1]), Some(1));
    }

    #[test]
    fn solo_goals_never_drive() {
        let c = Coordinator::default();
        let members = [1, 2];
        c.post(9, 1, solo(1002));
        c.post(9, 2, want(200, 5, 50.0));
        assert_eq!(c.driver(9, &members), Some(2));
        assert!(c.away(9, 1) && !c.away(9, 2));
        // the driver's next goal is solo: the turn ends; nobody else has a group goal
        c.post(9, 2, solo(2002));
        assert_eq!(c.driver(9, &members), None);
        // back from the instance: drives again
        c.post(9, 1, want(100, 5, 0.0));
        assert_eq!(c.driver(9, &members), Some(1));
    }

    #[test]
    fn turns() {
        let c = Coordinator::default();
        let members = [1, 2, 3];
        c.post(9, 1, want(100, 5, 0.0));
        c.post(9, 2, want(200, 5, 50.0));
        c.post(9, 3, None);
        let first = c.driver(9, &members).unwrap();
        assert!(first == 1 || first == 2);
        // stays while it has a goal
        assert_eq!(c.driver(9, &members), Some(first));
        // done: the other one with a goal drives
        c.post(9, first, None);
        let second = c.driver(9, &members).unwrap();
        assert_ne!(second, first);
        assert_ne!(second, 3);
        // nobody has anything: no driver
        c.post(9, second, None);
        assert_eq!(c.driver(9, &members), None);
        assert!(c.is_bot(9, 3) && !c.is_bot(9, 4));
        c.leave(9, 1);
        assert!(!c.is_bot(9, 1));
    }

    /// Runs the wheel for `secs` in 5 s steps, every goal posted again each time; who drove how long.
    fn drive(c: &Coordinator, t0: Instant, secs: std::ops::Range<u64>, goals: &dyn Fn(u64) -> Vec<(u32, Option<Want>)>) -> Vec<(u32, u64)> {
        let mut spells: Vec<(u32, u64)> = Vec::new();
        for s in secs.step_by(5) {
            let now = t0 + Duration::from_secs(s);
            let goals = goals(s);
            let members: Vec<u32> = goals.iter().map(|(m, _)| *m).collect();
            {
                let mut groups = c.groups.lock().unwrap();
                let g = groups.entry(9).or_default();
                for (m, w) in goals {
                    g.wants.insert(m, (w, now));
                }
            }
            let d = c.driver_at(9, &members, now).unwrap_or(0);
            match spells.last_mut() {
                Some((last, n)) if *last == d => *n += 5,
                _ => spells.push((d, 5)),
            }
        }
        spells
    }

    /// (TODO 39) A quest that doesn't move for 10 min of driving goes behind the others' for half an
    /// hour, even if it is the group quest the most members have; alone it keeps the wheel.
    #[test]
    fn a_stalled_goal_makes_way() {
        let t0 = Instant::now();
        let group_quest = || want(100, 5, 300.0).map(|w| Want { party: true, ..w });
        // the only goal: nobody else to drive, no gap
        let c = Coordinator::default();
        assert_eq!(drive(&c, t0, 0..1800, &|_| vec![(1, group_quest()), (2, None)]), vec![(1, 1800)]);
        // someone has a goal now: at once, and for the next half hour (its own moves on)
        let moving = |s: u64| want(200, 5, 50.0).map(|w| Want { progress: s / 60, ..w });
        let spells = drive(&c, t0, 1800..3500, &|s| vec![(1, group_quest()), (2, moving(s))]);
        assert_eq!(spells, vec![(2, 1700)], "no flapping");
        // the stalled quest moved: its turn again
        let done = drive(&c, t0, 3500..4200, &|s| vec![(1, group_quest().map(|w| Want { progress: 7, ..w })), (2, moving(s))]);
        assert!(done.iter().any(|(d, _)| *d == 1), "{done:?}");
    }

    /// Both stalled: they take turns as before, nobody waits for anybody.
    #[test]
    fn all_stalled_still_drive() {
        let t0 = Instant::now();
        let c = Coordinator::default();
        let spells = drive(&c, t0, 0..5400, &|_| vec![(1, want(100, 5, 300.0)), (2, want(200, 5, 300.0))]);
        assert!(spells.iter().all(|(d, _)| *d != 0), "{spells:?}");
        // (the last one is cut off by the end)
        assert!(spells[..spells.len() - 1].iter().all(|(_, n)| *n >= 60), "{spells:?}");
        assert!(spells.len() >= 4 && spells.len() < 5400 / 60, "{spells:?}");
    }

    /// Getting nearer isn't standing still: a long walk doesn't lose the wheel for good.
    #[test]
    fn a_long_walk_is_not_stalled() {
        let t0 = Instant::now();
        let c = Coordinator::default();
        drive(&c, t0, 0..700, &|s| vec![(1, want(100, 5, 6000.0 - 6.0 * s as f32)), (2, None)]);
        assert!(!c.groups.lock().unwrap()[&9].is_stalled(&want(100, 5, 0.0).unwrap()));
    }

    /// A goal several maps away: each map's walk counts, however near the last one ended. Back and forth
    /// between two maps doesn't.
    #[test]
    fn a_trip_over_several_maps_moves() {
        let t0 = Instant::now();
        let other = || want(200, 5, 900.0);
        let c = Coordinator::default();
        let far = |s: u64| {
            if s < 100 {
                want(100, 5, 600.0 - 6.0 * s as f32).map(|w| Want { by_hop: true, ..w })
            } else {
                want(100, 6, 3600.0 - 6.0 * s as f32)
            }
        };
        assert_eq!(drive(&c, t0, 0..595, &|s| vec![(1, far(s)), (2, other())]), vec![(1, 595)]);
        // the first turn's end, as for a driver standing still
        let c = Coordinator::default();
        let shuttle = |s: u64| want(100, 5 + (s / 30 % 2) as u32, 500.0).map(|w| Want { by_hop: true, ..w });
        assert_eq!(drive(&c, t0, 0..300, &|s| vec![(1, shuttle(s)), (2, other())])[0], (1, TURN.as_secs()));
    }

    /// What earlier turns stood still for is forgotten once the goal is nearer than ever, not before.
    #[test]
    fn nearer_than_ever_is_no_longer_idle() {
        let t0 = Instant::now();
        let c = Coordinator::default();
        let stood = |c: &Coordinator| c.groups.lock().unwrap()[&9].idle[&(100, 0)].stood;
        // (the first step only chooses the driver)
        drive(&c, t0, 0..10, &|_| vec![(1, want(100, 5, 300.0))]);
        c.groups.lock().unwrap().get_mut(&9).unwrap().idle.get_mut(&(100, 0)).unwrap().stood = Duration::from_secs(540);
        drive(&c, t0, 10..15, &|_| vec![(1, want(100, 5, 295.0))]);
        assert_eq!(stood(&c), Duration::from_secs(540));
        drive(&c, t0, 15..20, &|_| vec![(1, want(100, 5, 280.0))]);
        assert_eq!(stood(&c), Duration::ZERO);
    }

    /// Waiting for the others doesn't cost the driver its turn, but no wait keeps the wheel for ever.
    #[test]
    fn a_waiting_driver_keeps_its_turn() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let goals = |_: u64| vec![(1, want(100, 5, 300.0)), (2, want(200, 5, 900.0))];
        let wait = |c: &Coordinator, secs: std::ops::Range<u64>| -> Vec<u32> {
            secs.step_by(5)
                .map(|s| {
                    let d = drive(c, t0, s..s + 5, &goals)[0].0;
                    if d == 1 {
                        c.groups.lock().unwrap().get_mut(&9).unwrap().hold(at(s));
                    }
                    d
                })
                .collect()
        };
        let c = Coordinator::default();
        assert_eq!(drive(&c, t0, 0..60, &goals), vec![(1, 60)]);
        assert!(wait(&c, 60..240).iter().all(|d| *d == 1));
        let after = drive(&c, t0, 240..600, &goals);
        assert!(after[0].0 == 1 && (170..=190).contains(&after[0].1), "{after:?}");
        let c = Coordinator::default();
        drive(&c, t0, 0..5, &goals);
        let kept = wait(&c, 5..3000).iter().take_while(|d| **d == 1).count() as u64 * 5;
        let most = (MAX_TURN + TURN).as_secs();
        assert!((most - 20..=most + 20).contains(&kept), "{kept}");
    }

    /// The driver keeps the wheel on the way to a flight, though that leads away from its goal, and has
    /// the rest of its turn where it lands; one that never gets there loses it.
    #[test]
    fn a_trip_by_air_keeps_the_wheel() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let goals = |_: u64| vec![(1, want(100, 5, 300.0)), (2, want(200, 5, 900.0))];
        let trip = |c: &Coordinator, secs: std::ops::Range<u64>, who: u32| -> Vec<u32> {
            secs.step_by(5)
                .map(|s| {
                    let d = drive(c, t0, s..s + 5, &goals)[0].0;
                    c.on_trip_at(9, who, at(s));
                    d
                })
                .collect()
        };
        let c = Coordinator::default();
        assert_eq!(drive(&c, t0, 0..60, &goals), vec![(1, 60)]);
        // eleven minutes on the way, a fight of 80 s among them
        assert!(trip(&c, 60..400, 1).iter().all(|d| *d == 1));
        assert_eq!(drive(&c, t0, 400..475, &goals), vec![(1, 75)]);
        assert!(trip(&c, 475..720, 1).iter().all(|d| *d == 1));
        // there, and the goal is near now: a while longer, then the other's turn
        let near = |_: u64| vec![(1, want(100, 5, 20.0)), (2, want(200, 5, 900.0))];
        let after = drive(&c, t0, 720..1500, &near);
        assert!(after[0].0 == 1 && (120..=300).contains(&after[0].1) && after[1].0 == 2, "{after:?}");
        // on the way for ever: not longer than `TRIP_MOST`
        let c = Coordinator::default();
        drive(&c, t0, 0..5, &goals);
        let kept = trip(&c, 5..3000, 1).iter().take_while(|d| **d == 1).count() as u64 * 5;
        assert!((TRIP_MOST.as_secs() - 10..=TRIP_MOST.as_secs() + LEAST_TURN.as_secs() + 10).contains(&kept), "{kept}");
        // a follower's trip is its own
        let c = Coordinator::default();
        drive(&c, t0, 0..5, &goals);
        assert!(trip(&c, 5..400, 2).contains(&2), "its turn comes as usual");
        assert!(c.groups.lock().unwrap()[&9].driver.is_some_and(|(d, _)| d == 2));
    }

    /// A member's own word decides what it is offered, and it is asked about what the others have.
    #[test]
    fn members_say_which_quests_they_take() {
        let c = Coordinator::default();
        let set = |q: &[u32]| q.iter().copied().collect::<HashSet<u32>>();
        c.publish_quests("Al", QuestView::new(set(&[10, 11]), set(&[])));
        c.publish_quests("Bo", QuestView::new(set(&[11, 12]), set(&[10])));
        assert_eq!(c.active_quests(["Al", "Bo", "SomePlayer"].into_iter()), set(&[10, 11, 12]));
        assert_eq!(c.active_quests(["Al"].into_iter()), set(&[10, 11]));
        let bo = c.quest_view("Bo").unwrap();
        assert!(bo.takes(10) && !bo.takes(11) && !bo.takes(99), "not what it has, nor what it wasn't asked about");
        assert!(c.quest_view("SomePlayer").is_none());
    }

    fn standing(w: Option<Want>, x: f32) -> Option<Want> {
        w.map(|w| Want { here: Position { x, y: 0.0, z: 0.0, heading: 0 }, ..w })
    }

    /// (TODO 40) The wheel goes to someone in company before one the others would have to walk to,
    /// unless nobody else has a goal; members aside don't count.
    #[test]
    fn a_driver_in_company_first() {
        let t0 = Instant::now();
        // 3 has the nearest goal, but stands 2 km off
        let goals = |_: u64| vec![(1, None), (2, want(200, 5, 500.0)), (3, standing(want(300, 5, 0.0), 2000.0)), (4, standing(want(400, 5, 900.0), 20.0))];
        let c = Coordinator::default();
        assert_eq!(drive(&c, t0, 0..5, &goals)[0].0, 2);
        let c = Coordinator::default();
        assert_eq!(drive(&c, t0, 0..60, &|_| vec![(1, None), (3, standing(want(300, 5, 0.0), 2000.0))]), vec![(3, 60)]);
        // most are aside: whoever is left counts
        let c = Coordinator::default();
        drive(&c, t0, 0..5, &goals);
        let rank = |m: u32| {
            let groups = c.groups.lock().unwrap();
            let g = &groups[&9];
            g.rank(m, g.wants[&m].0.as_ref().unwrap(), t0).0
        };
        assert_eq!((rank(2), rank(3)), (1, 2));
        c.set_aside(9, 2, Some(Aside::Errand));
        c.set_aside(9, 4, Some(Aside::OwnQuests));
        assert!(c.aside(9, 2) && rank(3) == 1);
        c.set_aside(9, 2, None);
        assert!(!c.aside(9, 2) && rank(3) == 2);
    }

    /// (TODO 40) A member whose quest nobody shares still gets the wheel within a while.
    #[test]
    fn nobody_waits_for_the_wheel_for_ever() {
        let t0 = Instant::now();
        let c = Coordinator::default();
        // 1, 2 and 3 share a quest that moves all the time, 4 has one of its own
        let spells = drive(&c, t0, 0..3600, &|s| {
            let shared = || want(100, 5, 300.0).map(|w| Want { progress: s / 60, ..w });
            vec![(1, shared()), (2, shared()), (3, shared()), (4, want(400, 5, 300.0))]
        });
        let before: u64 = spells.iter().take_while(|(d, _)| *d != 4).map(|(_, n)| n).sum();
        assert!(spells.iter().any(|(d, _)| *d == 4) && before <= STARVED.as_secs() + MAX_TURN.as_secs(), "{spells:?}");
    }

    /// (TODO 40) A meeting ends by itself, whether its driver keeps it up or not, isn't called again
    /// at once, and doesn't cost the driver its turn.
    #[test]
    fn meetings_end() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let spot = Position { x: 1.0, y: 2.0, z: 3.0, heading: 0 };
        let live = |c: &Coordinator, now: Instant| c.groups.lock().unwrap()[&9].meeting.is_some_and(|m| m.live(now));
        let c = Coordinator::default();
        assert!(c.call_meeting_at(9, 5, spot, at(0)).is_some());
        assert!(live(&c, at(44)) && !live(&c, at(45)), "its driver went away");
        c.keep_meeting_at(9, at(50));
        assert!(!live(&c, at(51)), "over is over");
        assert!(c.call_meeting_at(9, 5, spot, at(299)).is_none() && c.call_meeting_at(9, 5, spot, at(300)).is_some());
        let last = (300..2000).take_while(|&s| {
            c.keep_meeting_at(9, at(s));
            live(&c, at(s))
        });
        assert_eq!(last.count() as u64, MEET_MOST.as_secs());
        // 1 drives; three minutes of its four are a meeting
        let c = Coordinator::default();
        let goals = |_: u64| vec![(1, want(100, 5, 300.0)), (2, want(200, 5, 900.0))];
        assert_eq!(drive(&c, t0, 0..60, &goals), vec![(1, 60)]);
        c.call_meeting_at(9, 5, spot, at(60));
        for s in (60..240).step_by(5) {
            c.keep_meeting_at(9, at(s));
            assert_eq!(drive(&c, t0, s..s + 5, &goals)[0].0, 1);
        }
        c.end_meeting(9);
        let after = drive(&c, t0, 240..600, &goals);
        assert!(after[0].0 == 1 && (170..=190).contains(&after[0].1), "{after:?}");
    }

    /// A meeting before guards has its own clock, and may last longer.
    #[test]
    fn meetings_before_guards() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let spot = Position { x: 1.0, y: 2.0, z: 3.0, heading: 0 };
        let c = Coordinator::default();
        assert!(c.call_meeting_at(9, 5, spot, at(0)).is_some_and(|m| m.need.is_none()));
        assert!(c.call_guards_meeting_at(9, 5, spot, 4, at(10)).is_some_and(|m| m.need == Some(4)));
        assert!(c.call_guards_meeting_at(9, 5, spot, 4, at(129)).is_none());
        for s in (10..900).step_by(10) {
            c.keep_meeting_at(9, at(s));
        }
        let live = |s: u64| c.groups.lock().unwrap()[&9].meeting.is_some_and(|m| m.live(at(s)));
        assert!(live(900) && !live(910));
        assert!(c.call_guards_meeting_at(9, 5, spot, 4, at(910)).is_some());
    }

    #[test]
    fn nearest_goal_next() {
        let mut wants = HashMap::new();
        wants.insert(2, (want(1, 5, 900.0), Instant::now()));
        wants.insert(3, (want(1, 5, 120.0), Instant::now()));
        wants.insert(4, (want(1, 6, 0.0), Instant::now()));
        let last = HashMap::new();
        assert_eq!(pick_driver(&wants, &last, Some(1), want(1, 5, 100.0).as_ref(), &|_| false, &|_, _| (1, Reverse(0))), Some(3));
        // a goal quest two others also have beats a nearer one nobody shares
        let mut wants = HashMap::new();
        wants.insert(2, (want(7, 5, 900.0), Instant::now()));
        wants.insert(3, (want(8, 5, 120.0), Instant::now()));
        let mut w4 = want(9, 5, 500.0).unwrap();
        w4.quests.push(7);
        let mut w5 = want(10, 5, 500.0).unwrap();
        w5.quests.push(7);
        wants.insert(4, (Some(w4), Instant::now()));
        wants.insert(5, (Some(w5), Instant::now()));
        assert_eq!(pick_driver(&wants, &last, Some(1), want(1, 5, 100.0).as_ref(), &|_| false, &|_, _| (1, Reverse(0))), Some(2));
    }

    #[test]
    fn pull_calls() {
        let c = Coordinator::default();
        let at = Position { x: 1.0, y: 2.0, z: 3.0, heading: 0 };
        let t0 = Instant::now();
        let s = Duration::from_secs;
        // the first call starts the party's clock; repeating it keeps the clock
        let first = c.call_pull_at(7, 100, 101, 1, at, t0).unwrap();
        assert_eq!((first.key, first.target, first.since), (100, 101, t0));
        assert_eq!(c.call_pull_at(7, 100, 100, 1, at, t0 + s(5)).map(|p| (p.target, p.since)), Some((101, t0)));
        // one pull at a time: another monster's caller is told of the live call
        assert_eq!(c.call_pull_at(7, 200, 200, 1, at, t0 + s(6)).map(|p| p.key), Some(100));
        // other groups have their own
        assert_eq!(c.call_pull_at(8, 200, 200, 1, at, t0 + s(6)).map(|p| p.key), Some(200));
        // nobody repeated it for a while (or the party changed map): the next call is a new one
        assert_eq!(c.call_pull_at(7, 200, 200, 1, at, t0 + s(5) + PULL_STALE).map(|p| (p.key, p.since)), Some((200, t0 + s(5) + PULL_STALE)));
        assert_eq!(c.call_pull_at(7, 300, 300, 2, at, t0 + s(6) + PULL_STALE).map(|p| p.key), Some(300));
        // the fight began: the call is over, and a new one may follow
        assert!(c.pull_call(7).is_some());
        c.end_pull(7, 300, false);
        assert!(c.pull_call(7).is_none());
        assert!(c.call_pull(7, 300, 300, 2, at).is_some());
        // given up: not called again for a while
        c.end_pull(7, 300, true);
        assert!(c.call_pull(7, 300, 300, 2, at).is_none());
        assert!(c.call_pull(7, 301, 301, 2, at).is_some());
        assert!(c.call_pull_at(7, 300, 300, 2, at, Instant::now() + PULL_SKIPPED_FOR).is_some());
        // the others of a crowd left be, under their own keys
        c.skip_pulls(9, &[400, 401]);
        assert!(c.call_pull(9, 401, 401, 1, at).is_none() && c.call_pull(9, 402, 402, 1, at).is_some());
    }

    fn heal(healer: u32, target: u32, hp: u32) -> HealAsk {
        HealAsk { healer, target, amount: 1000, missing: (100 - hp) * 40, hp, tank: false, urgent: false, cast: Duration::from_secs(1) }
    }

    #[test]
    fn heals_dont_overlap() {
        let c = Coordinator::default();
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        // 70 %: one healer, though it gives less than is missing
        assert!(c.claim_heal_at(&heal(1, 9, 70), t0));
        assert!(!c.claim_heal_at(&heal(2, 9, 70), t0 + ms(100)));
        // the same healer may cast again, and everyone may heal themselves
        assert!(c.claim_heal_at(&heal(1, 9, 70), t0 + ms(200)));
        assert!(c.claim_heal_at(&heal(9, 9, 70), t0 + ms(200)));
        // over with the cast and the HP update (200 + 1000 + 700)
        assert!(!c.claim_heal_at(&heal(2, 9, 70), t0 + ms(1899)));
        assert!(c.claim_heal_at(&heal(2, 9, 70), t0 + ms(1900)));
        // an instant one holds for a second
        assert!(c.claim_heal_at(&HealAsk { cast: ms(0), ..heal(3, 8, 70) }, t0));
        assert!(!c.claim_heal_at(&heal(4, 8, 70), t0 + ms(999)) && c.claim_heal_at(&heal(4, 8, 70), t0 + ms(1000)));
    }

    #[test]
    fn more_healers_for_the_worst() {
        let t0 = Instant::now();
        let granted = |ask: HealAsk| {
            let c = Coordinator::default();
            (1..=5).filter(|h| c.claim_heal_at(&HealAsk { healer: *h, ..ask }, t0)).count()
        };
        assert_eq!(granted(heal(0, 9, 51)), 1);
        assert_eq!(granted(heal(0, 9, 50)), 2);
        assert_eq!(granted(heal(0, 9, 20)), 2);
        assert_eq!(granted(HealAsk { amount: 500, tank: true, ..heal(0, 9, 34) }), 3);
        assert_eq!(granted(HealAsk { tank: true, ..heal(0, 9, 35) }), 2);
        // the first heal is all it takes
        assert_eq!(granted(HealAsk { amount: 3000, tank: true, ..heal(0, 9, 30) }), 1);
    }

    #[test]
    fn one_raiser_for_each_body() {
        let c = Coordinator::default();
        let t0 = Instant::now();
        let s = Duration::from_secs;
        assert!(c.claim_aid_at(Aid::Raise, 9, 1, s(9), t0));
        assert!(!c.claim_aid_at(Aid::Raise, 9, 2, s(9), t0 + s(8)), "1 is at it");
        assert!(c.claim_aid_at(Aid::Cleanse, 9, 2, s(1), t0) && c.claim_aid_at(Aid::Raise, 8, 2, s(9), t0));
        assert!(c.claim_aid_at(Aid::Raise, 9, 1, s(9), t0 + s(8)), "it takes longer");
        assert!(!c.claim_aid_at(Aid::Raise, 9, 2, s(9), t0 + s(16)));
        assert!(c.claim_aid_at(Aid::Raise, 9, 2, s(9), t0 + s(17)), "it never came");
        c.drop_aid(Aid::Raise, 2);
        assert!(c.claim_aid_at(Aid::Raise, 9, 3, s(9), t0 + s(18)));
    }

    #[test]
    fn the_dead_wait_for_who_is_on_the_way() {
        let c = Coordinator::default();
        let t0 = Instant::now();
        let s = Duration::from_secs;
        assert!(!c.help_comes_at(9, t0, t0 + s(20)), "nobody comes");
        assert!(c.claim_aid_at(Aid::Raise, 9, 1, s(12), t0 + s(25)));
        assert!(c.help_comes_at(9, t0, t0 + s(36)) && !c.help_comes_at(9, t0, t0 + s(37)));
        assert!(c.claim_aid_at(Aid::Raise, 9, 1, s(60), t0 + s(37)));
        assert!(c.help_comes_at(9, t0, t0 + s(59)) && !c.help_comes_at(9, t0, t0 + HELP_MOST), "not for ever");
        c.fell(9, t0);
        assert!(c.dead_for(9).is_some() && c.dead_for(8).is_none());
        c.rose(9);
        assert!(c.dead_for(9).is_none());
    }

    #[test]
    fn a_slow_heal_doesnt_save_the_dying() {
        let c = Coordinator::default();
        let t0 = Instant::now();
        let slow = HealAsk { amount: 5000, cast: Duration::from_secs(3), ..heal(1, 9, 30) };
        let quick = HealAsk { cast: Duration::ZERO, ..heal(2, 9, 30) };
        assert!(c.claim_heal_at(&slow, t0));
        assert!(!c.claim_heal_at(&quick, t0));
        assert!(c.claim_heal_at(&HealAsk { urgent: true, ..quick }, t0));
    }

    #[test]
    fn heal_claims_are_given_back() {
        let c = Coordinator::default();
        let t0 = Instant::now();
        assert!(c.claim_heal_at(&heal(1, 9, 70), t0) && !c.claim_heal_at(&heal(2, 9, 70), t0));
        c.release_heal(1);
        assert!(c.claim_heal_at(&heal(2, 9, 70), t0));
        // a new choice frees the last one; being turned down doesn't
        assert!(c.claim_heal_at(&heal(3, 8, 70), t0) && !c.claim_heal_at(&heal(3, 9, 70), t0));
        assert!(!c.claim_heal_at(&heal(4, 8, 70), t0));
        assert!(c.claim_heal_at(&heal(3, 7, 70), t0) && c.claim_heal_at(&heal(4, 8, 70), t0));
    }

    #[test]
    fn healers_rest_in_turns() {
        let c = Coordinator::default();
        let t0 = Instant::now();
        // one of two never sits, one of three at a time
        assert!(!c.rest_healer_at(1, &[2], t0));
        assert!(c.rest_healer_at(1, &[2, 3], t0) && !c.rest_healer_at(2, &[1, 3], t0));
        assert!(c.rest_healer_at(1, &[2, 3], t0 + Duration::from_secs(2)), "it stays down");
        c.healer_up(1);
        assert!(c.rest_healer_at(2, &[1, 3], t0 + Duration::from_secs(2)));
        // gone without a word
        assert!(c.rest_healer_at(3, &[1, 2], t0 + Duration::from_secs(2) + HEALER_REST_STALE));
    }
}
