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
//! A goal of a solo quest (one that sends the player into an instance of their own) never
//! drives: that member steps away and plays it alone while the others go on (`away`).

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use aion_proto::game::types::Position;

/// How long a member drives before the next one gets a turn, unless its quest keeps moving:
/// then until it stalls for `PROGRESS_GRACE`, at most `MAX_TURN`.
const TURN: Duration = Duration::from_secs(4 * 60);
const PROGRESS_GRACE: Duration = Duration::from_secs(2 * 60);
const MAX_TURN: Duration = Duration::from_secs(10 * 60);
/// Goals not refreshed for this long are dropped (the bot left, or stopped questing).
const STALE: Duration = Duration::from_secs(60);
/// Getting this much closer to its goal counts as the driver moving on.
const CLOSER: f32 = 10.0;

/// A bot's next quest goal.
#[derive(Debug, Clone, PartialEq)]
pub struct Want {
    pub quest: u32,
    pub map: u32,
    pub at: Position,
    /// The goal quest's status and vars (a change is progress).
    pub progress: u64,
    /// Every quest the bot has in progress.
    pub quests: Vec<u32>,
    /// A solo quest's goal: the group can't come along.
    pub solo: bool,
    /// How far the bot is from `at` (`f32::MAX` on another map).
    pub distance: f32,
}

#[derive(Debug, Default)]
struct GroupCoord {
    driver: Option<(u32, Instant)>,
    /// The driver's quest progress key, and when it last changed.
    driver_progress: Option<(u32, u64, Instant)>,
    /// The driver's closest approach to its goal (driver, progress key, distance), and when it
    /// last got `CLOSER` than that.
    driver_closest: Option<(u32, u64, f32, Instant)>,
    /// Member → its goal (none: nothing to do) and when it was posted.
    wants: HashMap<u32, (Option<Want>, Instant)>,
    /// Member → when its last turn ended.
    last_turn: HashMap<u32, Instant>,
}

#[derive(Debug, Default)]
pub struct Coordinator {
    groups: Mutex<HashMap<u32, GroupCoord>>,
    /// Character names of this process's bots (everyone else is a player).
    bot_names: Mutex<std::collections::HashSet<String>>,
    chat: Mutex<ChatBoard>,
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

    /// Whether `member` is one of our bots (it posts goals).
    pub fn is_bot(&self, group: u32, member: u32) -> bool {
        let groups = self.groups.lock().unwrap();
        groups.get(&group).is_some_and(|g| g.wants.get(&member).is_some_and(|(_, t)| t.elapsed() < STALE))
    }

    /// Whether `member` is off on a solo quest (its fresh goal is solo).
    pub fn away(&self, group: u32, member: u32) -> bool {
        let groups = self.groups.lock().unwrap();
        groups.get(&group).and_then(|g| g.wants.get(&member)).is_some_and(|(w, t)| t.elapsed() < STALE && w.as_ref().is_some_and(|w| w.solo))
    }

    /// The member who drives now (`members`: the whole group, us included), choosing the next
    /// one when the turn is over. `None` when no bot has anything to do.
    pub fn driver(&self, group: u32, members: &[u32]) -> Option<u32> {
        let mut groups = self.groups.lock().unwrap();
        let g = groups.entry(group).or_default();
        g.wants.retain(|m, (_, t)| members.contains(m) && t.elapsed() < STALE);
        if let Some((d, since)) = g.driver {
            // a solo goal ends the turn like having none
            let goal = g.wants.get(&d).and_then(|(w, _)| w.clone()).filter(|w| !w.solo);
            if let Some(w) = &goal {
                // progress keeps the turn going
                let key = (w.quest as u64) << 40 ^ w.progress;
                match g.driver_progress {
                    Some((pd, k, _)) if pd == d && k == key => {}
                    _ => g.driver_progress = Some((d, key, Instant::now())),
                }
                // walking to the goal (not just wandering around it) also counts
                match g.driver_closest {
                    Some((pd, k, best, _)) if pd == d && k == key && w.distance > best - CLOSER => {}
                    _ => g.driver_closest = Some((d, key, w.distance, Instant::now())),
                }
            }
            let fresh = |t: Instant| t.elapsed() < PROGRESS_GRACE;
            let moving = g.driver_progress.is_some_and(|(pd, _, t)| pd == d && fresh(t)) || g.driver_closest.is_some_and(|(pd, _, _, t)| pd == d && fresh(t));
            let turn_left = since.elapsed() < TURN || (moving && since.elapsed() < MAX_TURN);
            if goal.is_some() && turn_left {
                return Some(d);
            }
            g.last_turn.insert(d, Instant::now());
        }
        let from = g.driver.and_then(|(d, _)| g.wants.get(&d)).and_then(|(w, _)| w.clone());
        let next = pick_driver(&g.wants, &g.last_turn, g.driver.map(|(d, _)| d), from.as_ref());
        g.driver = next.map(|d| (d, Instant::now()));
        g.driver_progress = None;
        g.driver_closest = None;
        next
    }

    /// Forget a group (disbanded).
    pub fn leave(&self, group: u32, me: u32) {
        let mut groups = self.groups.lock().unwrap();
        if let Some(g) = groups.get_mut(&group) {
            g.wants.remove(&me);
            if g.driver.is_some_and(|(d, _)| d == me) {
                g.driver = None;
            }
            if g.wants.is_empty() {
                groups.remove(&group);
            }
        }
    }
}

/// The next driver: a member with a (group) goal other than `previous` (unless it is the only one); the
/// one whose goal quest most other members also have, then the nearest to the previous driver's
/// goal `from` (100 m bands), then the least recent driver.
fn pick_driver(wants: &HashMap<u32, (Option<Want>, Instant)>, last_turn: &HashMap<u32, Instant>, previous: Option<u32>, from: Option<&Want>) -> Option<u32> {
    let with_goal: Vec<(u32, Want)> = wants.iter().filter_map(|(m, (w, _))| w.clone().filter(|w| !w.solo).map(|w| (*m, w))).collect();
    let sharing = |m: u32, w: &Want| wants.iter().filter(|(o, (ow, _))| **o != m && ow.as_ref().is_some_and(|ow| ow.quests.contains(&w.quest))).count();
    let candidates: Vec<&(u32, Want)> = match with_goal.iter().filter(|(m, _)| Some(*m) != previous).collect::<Vec<_>>() {
        others if !others.is_empty() => others,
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
            (std::cmp::Reverse(sharing(*m, w)), (distance(w) / 100.0) as u64, std::cmp::Reverse(waited), *m)
        })
        .map(|(m, _)| *m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(quest: u32, map: u32, x: f32) -> Option<Want> {
        Some(Want { quest, map, at: Position { x, y: 0.0, z: 0.0, heading: 0 }, progress: 0, quests: vec![quest], solo: false, distance: x })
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

    #[test]
    fn nearest_goal_next() {
        let mut wants = HashMap::new();
        wants.insert(2, (want(1, 5, 900.0), Instant::now()));
        wants.insert(3, (want(1, 5, 120.0), Instant::now()));
        wants.insert(4, (want(1, 6, 0.0), Instant::now()));
        let last = HashMap::new();
        assert_eq!(pick_driver(&wants, &last, Some(1), want(1, 5, 100.0).as_ref()), Some(3));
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
        assert_eq!(pick_driver(&wants, &last, Some(1), want(1, 5, 100.0).as_ref()), Some(2));
    }
}
