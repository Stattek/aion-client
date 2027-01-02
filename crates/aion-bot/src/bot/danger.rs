//! How dangerous a long walk is, from the server's spawns, and who of the group goes along (TODO 40).
//!
//! Errands kill where several aggressive monsters notice us at once, not by their length or by how
//! many stand along the way. So a route is worth its worst spot: the weights of the aggressive
//! monsters that would notice us within one `STRETCH` of it, summed. (Measured on the two runs of
//! 2026-12-22/23, routes over 100 m whose start could be told, one per bot, target and outcome: with
//! `LIMIT` 30 of the 35 that ended in a death are refused and 2 of the 57 that got there. The limit
//! was chosen on the same routes, and the deadly ones lead to only 8 merchants and brokers.)
//!
//! The straight distance says little: the merchant 725 m from Beluslan's bind point is a walk of
//! 2 400 m past 50 aggressive monsters.
//!
//! An errand whose way is too dangerous goes to another merchant or broker, or waits
//! (`JobQueue::hold`) while the bot does something else; the way is looked at again from wherever it
//! is then. The deaths rules (`JobQueue::died`, `BagPlan::trip_death`) stay for what this misses.
//!
//! Every long walk (quests, following, meetings, errands) goes round the worst spots where the navmesh
//! has a way (`safer_route`; TODO 43: 61 deaths in the camp 155 m from an obelisk of Beluslan, whose
//! west side is only 9 m longer). What is still too dangerous then is refused: errands from `LIMIT`
//! on, the rest from `WALK_LIMIT`. Where a bot died twice (`Dares::places`) counts as 2.5 more monsters (more with each further death)
//! for an hour. With nothing but refused ways for `DARE_AFTER` it goes all the same, once well.
//!
//! `Board`: what group members near each other are going for, or would if the way were safer. Two
//! that want the same place go together, and one who has something to sell goes along with a member
//! that sets out. Nobody waits for anybody.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use aion_data::{NpcTemplate, QuestData, QuestRace};
use aion_nav::query::path_len;
use aion_nav::NavMap;
use aion_proto::game::types::{Position, Race};
use tracing::{debug, info};

use super::aggro::aggro_reach;
use super::jobs::{JobKind, ERRAND_DETOUR};
use super::stealth::sees_through;
use super::{within_reach, Bot, Goal, NPC_REACH};

/// Monsters that notice us within this much of the way are on us together.
const STRETCH: f32 = 20.0;
/// The first metres don't count: we stand there already, among what we hunt (they made up 1 of the 3
/// refusals of routes that went well).
pub(super) const START: f32 = 30.0;
/// The worst spot a bot alone walks into: about two monsters of its level at once. One more for each
/// member coming along (as `aggro::too_many`; not measured: no errand was shared in those runs).
const LIMIT: f32 = 2.0;
/// The same for quest walks, following and meetings. (Measured on 449 quest walks of 2026-12-23, 51 of
/// which ended in a death on the way, once led round: 2 refuses 20 of those and 50 of the others, 3 10 and
/// 43, 3.5 8 and 27. It tells them apart badly and costs the quest, so only the worst; the rest is up to
/// the ways round and the deadly places.)
pub(super) const WALK_LIMIT: f32 = 3.5;
/// Walks shorter than this are neither led round nor refused, and the last metres of a quest walk don't
/// count for refusing it: its targets live there.
const LONG_WALK: f32 = 100.0;
const GOAL_CAMP: f32 = 40.0;
/// Going round a spot: this far from it, leaving and joining the way this far before and after.
const AROUND: [f32; 3] = [25.0, 45.0, 75.0];
const LEAVE: f32 = 60.0;
/// A way round is at most this much longer (m, plus a tenth of the way), and this much safer.
const LONGER: f32 = 200.0;
const SAFER: f32 = 0.3;
/// Spots gone round on one way, at most.
const ROUNDS: usize = 4;
/// Two deaths this near each other within `DEADLY_WITHIN` make a deadly place, for `DEADLY_FOR`.
const DEADLY_NEAR: f32 = 60.0;
const DEADLY_WITHIN: Duration = Duration::from_secs(30 * 60);
const DEADLY_FOR: Duration = Duration::from_secs(60 * 60);
/// … which weighs as much as this many monsters, from this near.
const DEADLY_WEIGHT: f32 = 2.5;
/// … and one more for each further death there, up to this. (2026-12-25: 523 died nine times at one spot
/// whose 2.5 never reached a limit.)
const DEADLY_MOST: f32 = 5.5;
/// A group gathers this far (m along the way) before the guards, out of everybody's reach by `STAGE_ROOM`.
const STAGE: f32 = 40.0;
const STAGE_ROOM: f32 = 8.0;
/// Refused ways only, for this long: go anyway, during `DARE_FOR`.
const DARE_AFTER: Duration = Duration::from_secs(5 * 60);
const DARE_FOR: Duration = Duration::from_secs(3 * 60);
/// … with at least this much HP (percent).
const DARE_HP: u32 = 85;
/// Between two points looked at along the way.
const STEP: f32 = 5.0;
/// Fighting at a spot brings what notices us this much farther than walking past it: we move about, and
/// neighbours come along. (683 deaths and 2,662 other fights of 2026-12-24: at `LIMIT` this tells of 41% of the
/// deaths and 9% of the fights.)
const FIGHT_ROOM: f32 = 6.0;
/// Added to the aggro range: monsters walk about their spawn spot.
const MARGIN: f32 = 2.0;
/// Aggro ranges count up to this (some templates say 50 m).
const REACH_MAX: f32 = 25.0;
/// A monster this far above or below the way doesn't notice us.
const HEIGHT: f32 = 8.0;
/// Cells the way is sorted into; `REACH_MAX + MARGIN` must fit in one.
const CELL: f32 = 30.0;
/// An elite or better counts as this many.
const ELITE: f32 = 4.0;
/// HP a bot has per level (runs of 2026-12-22/23: 1500 at 23, 3300 at 40, 5100 in good gear). Gear
/// counts through it: a bot in old gear has less.
const HP_PER_LEVEL: f32 = 80.0;
/// A way looked at is not looked at again (a path search each) for `AGAIN_AFTER`, nor for `STAYS_FOR`
/// from about the same place.
const AGAIN_AFTER: Duration = Duration::from_secs(60);
const STAYS_FOR: Duration = Duration::from_secs(5 * 60);
const SAME_PLACE: f32 = 50.0;
/// What a member said it is going for counts this long, and only this near us.
const POSTED_FOR: Duration = Duration::from_secs(60);
const TOGETHER: f32 = 60.0;
/// A member with less HP (percent) is no help.
const COMPANION_HP: u32 = 50;

/// The worst spot of a way.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Worst {
    /// About how many monsters of our level it is worth.
    pub weight: f32,
    pub monsters: usize,
    /// … of them elite.
    pub elites: usize,
    /// How far along the way, and one of the monsters there.
    pub along: f32,
    pub npc: u32,
}

/// Attacks players of `race` on sight.
fn attacks(t: &NpcTemplate, race: QuestRace) -> bool {
    // (guards are `aggressive` too, but not to their own side)
    let own_guard = (t.tribe.contains("GUARD") || t.tribe.contains("GENERAL")) && !t.tribe.contains("DRAGON") && t.serves(race);
    t.ai.starts_with("aggressive") && !own_guard
}

/// What a monster weighs for someone of `level`: 1 at the same level, 5% per level more or less.
fn weight(monster: u8, elite: bool, level: u8) -> f32 {
    let by_level = (1.0 + 0.05 * (monster as f32 - level as f32)).max(0.5);
    if elite {
        by_level * ELITE
    } else {
        by_level
    }
}

/// Something on a map that makes a way dangerous.
#[derive(Debug, Clone, Copy)]
pub(super) struct Foe {
    npc: u32,
    at: [f32; 3],
    reach: f32,
    level: u8,
    elite: bool,
    /// The highest hide it sees through (`stealth::sees_through`).
    sees: u8,
    /// A deadly place, not a monster: its weight, whatever our level.
    fixed: Option<f32>,
}

impl Foe {
    /// Someone of template `t` (`npc`) that attacks us on sight.
    pub(super) fn new(npc: u32, t: Option<&NpcTemplate>, at: [f32; 3]) -> Self {
        let elite = t.is_some_and(|t| !matches!(t.rating.as_str(), "" | "NORMAL" | "JUNK"));
        Self { npc, at, reach: aggro_reach(t).min(REACH_MAX), level: t.map_or(40, |t| t.level), elite, sees: sees_through(t), fixed: None }
    }

    /// Whether it sees someone hidden in `state`. Where we keep dying we count as seen: we don't know by whom.
    pub(super) fn sees(&self, state: u8) -> bool {
        self.fixed.is_some() || self.sees >= state
    }

    /// Whether it notices someone walking past `p`.
    pub(super) fn notices(&self, p: &[f32; 3]) -> bool {
        (p[2] - self.at[2]).abs() <= HEIGHT && (p[0] - self.at[0]).hypot(p[1] - self.at[1]) <= self.reach + MARGIN
    }

    pub(super) fn reach(&self) -> f32 {
        self.reach
    }

    fn place((at, deaths): ([f32; 3], usize)) -> Self {
        let weight = (DEADLY_WEIGHT + deaths.saturating_sub(2) as f32).min(DEADLY_MOST);
        Self { npc: 0, at, reach: REACH_MAX, level: 0, elite: false, sees: u8::MAX, fixed: Some(weight) }
    }
}

/// The spawns on `map` that attack `race` on sight.
pub(super) fn foes(data: &QuestData, map: u32, race: QuestRace) -> Vec<Foe> {
    let mut out = Vec::new();
    for (&npc, spots) in &data.spawns {
        let Some(t) = data.npc(npc).filter(|t| attacks(t, race)) else { continue };
        if aggro_reach(Some(t)) <= 0.0 {
            continue;
        }
        out.extend(spots.iter().filter(|s| s.map_id == map).map(|s| Foe::new(npc, Some(t), [s.x, s.y, s.z])));
    }
    out
}

/// Where `foes` stand and how near they notice us.
pub(super) fn notice_ranges(foes: &[Foe]) -> Vec<([f32; 3], f32)> {
    foes.iter().map(|f| (f.at, f.reach)).collect()
}

type FoesByMap = HashMap<(u32, bool), Arc<Vec<Foe>>>;
/// `foes` of the maps walked on so far (map, Asmodian), for all bots.
static FOES: LazyLock<Mutex<FoesByMap>> = LazyLock::new(Mutex::default);

/// The way as points `STEP` apart: how far along, where.
pub(super) fn points(route: &[[f32; 3]]) -> Vec<(f32, [f32; 3])> {
    let mut out = Vec::new();
    let mut along = 0.0;
    for leg in route.windows(2) {
        let (a, b) = (leg[0], leg[1]);
        let len = path_len(a, &[b]);
        let n = ((len / STEP) as usize).max(1);
        for i in 0..n {
            let k = i as f32 / n as f32;
            out.push((along + len * k, [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k, a[2] + (b[2] - a[2]) * k]));
        }
        along += len;
    }
    out.extend(route.last().map(|p| (along, *p)));
    out
}

/// The worst spot on `route` for a player of `level`, not counting what notices us in its first
/// `start` metres; `None` when nothing there attacks. The way is in cells, so its length hardly matters.
pub(super) fn worst_spot(foes: &[Foe], level: u8, start: f32, route: &[[f32; 3]]) -> Option<Worst> {
    let cell = |x: f32, y: f32| ((x / CELL).floor() as i32, (y / CELL).floor() as i32);
    let mut cells: HashMap<(i32, i32), Vec<(f32, [f32; 3])>> = HashMap::new();
    let (mut min, mut max) = ([f32::MAX; 2], [f32::MIN; 2]);
    for (along, p) in points(route) {
        for i in 0..2 {
            min[i] = min[i].min(p[i] - CELL);
            max[i] = max[i].max(p[i] + CELL);
        }
        cells.entry(cell(p[0], p[1])).or_default().push((along, p));
    }
    let around = |f: &&Foe| (0..2).all(|i| f.at[i] >= min[i] && f.at[i] <= max[i]);
    // where along the way each notices us first: (along, weight, npc, elite)
    let mut noticed: Vec<(f32, f32, u32, bool)> = Vec::new();
    for f in foes.iter().filter(around).filter(|f| f.fixed.is_some() || level.saturating_sub(f.level) < 10) {
        let (cx, cy) = cell(f.at[0], f.at[1]);
        let first = (cx - 1..=cx + 1)
            .flat_map(|x| (cy - 1..=cy + 1).map(move |y| (x, y)))
            .filter_map(|c| cells.get(&c))
            .flatten()
            .filter(|(_, p)| (p[2] - f.at[2]).abs() <= HEIGHT && (p[0] - f.at[0]).hypot(p[1] - f.at[1]) <= f.reach + MARGIN)
            .map(|(along, _)| *along)
            .min_by(f32::total_cmp);
        if let Some(along) = first.filter(|a| *a >= start) {
            noticed.push((along, f.fixed.unwrap_or_else(|| weight(f.level, f.elite, level)), f.npc, f.elite));
        }
    }
    noticed.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.2.cmp(&b.2)));
    (0..noticed.len())
        .map(|i| {
            let (along, _, npc, _) = noticed[i];
            let here = noticed[i..].iter().take_while(|n| n.0 - along <= STRETCH);
            let (monsters, elites, weight) = here.fold((0, 0, 0.0), |(n, e, w), m| (n + 1, e + m.3 as usize, w + m.1));
            Worst { weight, monsters, elites, along, npc }
        })
        .max_by(|a, b| a.weight.total_cmp(&b.weight))
}

/// `route` led round its worst spots while they weigh `limit` or more: each time the way round one
/// spot that is the least dangerous itself, then the shortest (what comes later on the way has its own
/// round). `judge`: the worst spot of a way, leaving out its first metres. `None` when there is nothing
/// better.
pub(super) fn safer_route(
    route: &[[f32; 3]],
    limit: f32,
    start: f32,
    judge: impl Fn(&[[f32; 3]], f32) -> Option<Worst>,
    path: impl Fn([f32; 3], [f32; 3]) -> Option<Vec<[f32; 3]>>,
    snap: impl Fn([f32; 3]) -> Option<[f32; 3]>,
) -> Option<Vec<[f32; 3]>> {
    let len = |r: &[[f32; 3]]| r.first().map_or(0.0, |f| path_len(*f, &r[1..]));
    let longest = len(route) * 1.1 + LONGER;
    let mut best: Option<Vec<[f32; 3]>> = None;
    for _ in 0..ROUNDS {
        let now = best.as_deref().unwrap_or(route);
        let Some(worst) = judge(now, start).filter(|w| w.weight >= limit) else { break };
        let way = points(now);
        // (the middle of the bad stretch; the way is left before it and joined again after it)
        let mid = worst.along + STRETCH / 2.0;
        let at = |along: f32| way.iter().position(|p| p.0 >= along).unwrap_or(way.len() - 1);
        let (a, m, b) = (at(mid - LEAVE), at(mid), at(mid + LEAVE));
        let (from, centre, to) = (way[a].1, way[m].1, way[b].1);
        let all = way[way.len() - 1].0;
        let mut found: Option<(f32, f32, Vec<[f32; 3]>)> = None;
        for d in AROUND {
            for i in 0..12 {
                let t = i as f32 / 12.0 * std::f32::consts::TAU;
                let Some(via) = snap([centre[0] + d * t.cos(), centre[1] + d * t.sin(), centre[2]]) else { continue };
                let (Some(there), Some(back)) = (path(from, via), path(via, to)) else { continue };
                let piece: Vec<[f32; 3]> = std::iter::once(from).chain(there).chain(back).collect();
                let long = len(&piece);
                if way[a].0 + long + (all - way[b].0) > longest {
                    continue;
                }
                let w = judge(&piece, (start - way[a].0).max(0.0)).map_or(0.0, |w| w.weight);
                if found.as_ref().is_none_or(|f| (w, long) < (f.0, f.1)) {
                    found = Some((w, long, piece));
                }
            }
        }
        match found {
            Some((w, _, piece)) if w <= worst.weight - SAFER => {
                best = Some(way[..a].iter().map(|p| p.1).chain(piece).chain(way[b + 1..].iter().map(|p| p.1)).collect());
            }
            _ => break,
        }
    }
    best
}

/// How dangerous the walk from `from` to `to` is for someone of `level`, led round what it can be: the
/// weight of its worst spot. `None`: no walk.
pub(super) fn way_danger(nav: &NavMap, foes: &[Foe], level: u8, from: [f32; 3], to: [f32; 3]) -> Option<f32> {
    let route: Vec<[f32; 3]> = std::iter::once(from).chain(nav.find_path(from, to)?).collect();
    let judge = |r: &[[f32; 3]], start: f32| worst_spot(foes, level, start, r);
    let round = safer_route(&route, LIMIT, 0.0, judge, |a, b| nav.find_path(a, b), |p| nav.snap(p)).unwrap_or(route);
    Some(judge(&round, 0.0).map_or(0.0, |w| w.weight))
}

/// What a fight at `at` brings on someone of `level`, by where monsters stand (the one we fight included).
pub(super) fn fight_weight(foes: &[Foe], level: u8, at: &Position) -> f32 {
    foes.iter()
        .filter(|f| f.fixed.is_some() || level.saturating_sub(f.level) < 10)
        .filter(|f| (f.at[2] - at.z).abs() <= HEIGHT && (f.at[0] - at.x).hypot(f.at[1] - at.y) <= f.reach + MARGIN + FIGHT_ROOM)
        .map(|f| f.fixed.unwrap_or_else(|| weight(f.level, f.elite, level)))
        .sum()
}

/// Judges spots to fight at, for us as we are now (`Bot::fight_risk`).
pub(super) struct FightRisk {
    foes: Arc<Vec<Foe>>,
    level: u8,
    max_hp: u32,
    companions: usize,
}

impl FightRisk {
    /// Somewhere else, when there is a choice.
    pub(super) fn too_much(&self, at: &Position) -> bool {
        too_dangerous(self.weight(at), self.level, self.max_hp, self.companions)
    }

    /// Not to hunt at, whatever else there is. (Hunting spots are where monsters stand close: `LIMIT` leaves
    /// none of the 8 for level 28 in Eltnen.)
    pub(super) fn deadly(&self, at: &Position) -> bool {
        self.weight(at) * frailty(self.level, self.max_hp) >= WALK_LIMIT + self.companions as f32
    }

    fn weight(&self, at: &Position) -> f32 {
        fight_weight(&self.foes, self.level, at)
    }
}

/// Whether a spot of this `weight` is too much for a bot of `level` with `max_hp` (0: unknown) and
/// `companions` members coming along.
pub(super) fn too_dangerous(weight: f32, level: u8, max_hp: u32, companions: usize) -> bool {
    weight * frailty(level, max_hp) >= LIMIT + companions as f32
}

fn frailty(level: u8, max_hp: u32) -> f32 {
    if max_hp == 0 {
        1.0
    } else {
        (HP_PER_LEVEL * level as f32 / max_hp as f32).clamp(0.75, 1.4)
    }
}

/// A walk refused for its danger: what it takes to go all the same.
#[derive(Debug, Clone, Copy)]
pub(super) struct Refusal {
    pub map: u32,
    /// Where the worst spot begins …
    pub spot: Position,
    /// … a place on the way before it where nothing notices us …
    pub stage: Position,
    /// … and where the walk was going.
    pub to: Position,
    /// Members needed beside us.
    pub need: usize,
}

/// Members needed beside us for a worst spot of `danger` (our `frailty` in it): the fewest `WALK_LIMIT` lets
/// through.
fn members_needed(danger: f32) -> usize {
    if danger < WALK_LIMIT { 0 } else { (danger - WALK_LIMIT) as usize + 1 }
}

/// Where on `way` (`points`) a group gathers before what notices it from `along` on: the last point
/// `STAGE` before that, out of reach of all `foes`. None when there is no such place.
fn stage_before(way: &[(f32, [f32; 3])], along: f32, foes: &[Foe]) -> Option<[f32; 3]> {
    let quiet = |p: &[f32; 3]| !foes.iter().any(|f| (p[2] - f.at[2]).abs() <= HEIGHT && (p[0] - f.at[0]).hypot(p[1] - f.at[1]) <= f.reach + STAGE_ROOM);
    way.iter().rev().filter(|(a, _)| *a <= along - STAGE).map(|(_, p)| *p).find(quiet)
}

/// Where we died, and how long we have been offered nothing but dangerous ways.
#[derive(Debug, Default)]
pub(super) struct Dares {
    deaths: Vec<(u32, [f32; 3], Instant)>,
    /// Every long walk was refused since.
    refused_since: Option<Instant>,
    /// Going anyway until.
    dare_until: Option<Instant>,
    /// The last `move_to` was refused for its danger.
    pub refused: bool,
    /// … and why.
    pub refusal: Option<Refusal>,
}

impl Dares {
    /// Before the next walk is judged.
    pub(super) fn clear(&mut self) {
        self.refused = false;
        self.refusal = None;
    }

    pub(super) fn died(&mut self, map: u32, at: Position, now: Instant) {
        self.deaths.retain(|(_, _, t)| now.duration_since(*t) < DEADLY_FOR + DEADLY_WITHIN);
        self.deaths.push((map, [at.x, at.y, at.z], now));
        self.refused_since = None;
        self.dare_until = None;
    }

    /// The places on `map` where we died twice, and how many deaths of the last `DEADLY_FOR` were there.
    fn places(&self, map: u32, now: Instant) -> Vec<([f32; 3], usize)> {
        let mut out: Vec<[f32; 3]> = Vec::new();
        for (i, (m, at, t)) in self.deaths.iter().enumerate().rev() {
            if *m != map || now.duration_since(*t) >= DEADLY_FOR || out.iter().any(|p| near(p, at)) {
                continue;
            }
            if self.deaths[..i].iter().any(|(m2, p, t2)| m2 == m && near(p, at) && t.duration_since(*t2) < DEADLY_WITHIN) {
                out.push(*at);
            }
        }
        let deaths = |p: &[f32; 3]| self.deaths.iter().filter(|(m, at, t)| *m == map && now.duration_since(*t) < DEADLY_FOR && near(p, at)).count();
        out.into_iter().map(|p| (p, deaths(&p))).collect()
    }

    /// A long walk was safe enough: we have somewhere to go.
    fn passed(&mut self) {
        self.refused_since = None;
    }

    /// Whether a dangerous way stays refused: not for ever, when there is no other (`well`: fit to
    /// try it).
    fn refuse(&mut self, well: bool, now: Instant) -> bool {
        if self.dare_until.is_some_and(|t| now < t) {
            return false;
        }
        let since = *self.refused_since.get_or_insert(now);
        if well && now.duration_since(since) >= DARE_AFTER {
            self.refused_since = None;
            self.dare_until = Some(now + DARE_FOR);
            return false;
        }
        true
    }
}

fn near(a: &[f32; 3], b: &[f32; 3]) -> bool {
    path_len(*a, &[*b]) <= DEADLY_NEAR
}

/// The ways a bot looked at: by map and target spot.
#[derive(Debug, Default)]
pub(super) struct Ways {
    seen: HashMap<(u32, i32, i32), Seen>,
}

#[derive(Debug, Clone, Copy)]
struct Seen {
    from: Position,
    at: Instant,
    worst: Option<Worst>,
}

impl Seen {
    fn holds(&self, here: &Position, now: Instant) -> bool {
        let age = now.duration_since(self.at);
        age < AGAIN_AFTER || (age < STAYS_FOR && self.from.distance(here) <= SAME_PLACE)
    }
}

/// What group members are going for, or would.
#[derive(Debug, Default)]
struct Board {
    posts: Vec<Post>,
}

#[derive(Debug, Clone, Copy)]
struct Post {
    group: u32,
    member: u32,
    kind: JobKind,
    map: u32,
    npc: u32,
    /// On the way, else held back by the danger.
    set_out: bool,
    at: Instant,
}

static BOARD: LazyLock<Mutex<Board>> = LazyLock::new(Mutex::default);

impl Board {
    fn post(&mut self, p: Post) {
        self.posts.retain(|o| p.at.duration_since(o.at) < POSTED_FOR && !(o.member == p.member && o.kind == p.kind));
        self.posts.push(p);
    }

    /// The posts of the other members of `group` for this kind of errand on `map`.
    fn others(&self, group: u32, me: u32, kind: JobKind, map: u32, now: Instant) -> Vec<Post> {
        self.posts.iter().filter(|p| p.group == group && p.member != me && p.kind == kind && p.map == map && now.duration_since(p.at) < POSTED_FOR).copied().collect()
    }
}

impl Bot<'_> {
    /// Tells the group what we are going for (`set_out`), or would if the way were safer.
    pub(super) fn post_errand(&self, kind: JobKind, npc: u32, set_out: bool) {
        let Some(g) = &self.world.group else { return };
        let post = Post { group: g.id, member: self.world.me, kind, map: self.world.world_id, npc, set_out, at: Instant::now() };
        BOARD.lock().unwrap_or_else(|e| e.into_inner()).post(post);
    }

    /// The errands of this kind of members next to us, fit to walk.
    fn errands_near(&self, kind: JobKind) -> Vec<Post> {
        let Some(g) = &self.world.group else { return Vec::new() };
        let mut posts = BOARD.lock().unwrap_or_else(|e| e.into_inner()).others(g.id, self.world.me, kind, self.world.world_id, Instant::now());
        posts.retain(|p| {
            let Some(m) = g.members.get(&p.member) else { return false };
            m.online && m.info.hp > 0 && m.hp_percent() >= COMPANION_HP && m.info.map_id == p.map && m.info.position.distance(&self.world.position) <= TOGETHER
        });
        posts
    }

    /// The NPC a member next to us just set out for on such an errand.
    pub(super) fn member_sets_out(&self, kind: JobKind) -> Option<u32> {
        self.errands_near(kind).into_iter().find(|p| p.set_out).map(|p| p.npc)
    }

    /// What makes ways dangerous on this map: its aggressive monsters, where we keep dying, and on a
    /// siege what stands in the fortress.
    pub(super) fn foes_here(&self) -> Option<Arc<Vec<Foe>>> {
        let map = self.world.world_id;
        let asmodian = self.race == Race::Asmodian;
        let data = &self.travel.as_ref()?.data;
        let known = FOES.lock().unwrap_or_else(|e| e.into_inner()).entry((map, asmodian)).or_insert_with(|| Arc::new(foes(&data.quests, map, if asmodian { QuestRace::Asmodians } else { QuestRace::Elyos }))).clone();
        // (in a siege we die where the fortress is: that is no reason to stay away)
        let siege = self.siege_guards();
        let places = if siege.is_empty() { self.dares.places(map, Instant::now()) } else { Vec::new() };
        if places.is_empty() && siege.is_empty() {
            return Some(known);
        }
        Some(Arc::new(known.iter().copied().chain(places.into_iter().map(Foe::place)).chain(siege).collect()))
    }

    /// For choosing whom to fight. `None` where that isn't ours to choose: instances (their quests go through
    /// the packs), sieges, behind a player.
    pub(super) fn fight_risk(&self) -> Option<FightRisk> {
        let instance = self.travel.as_ref().is_some_and(|t| t.data.travel.is_instance(self.world.world_id));
        if instance || self.player_led() || self.siege.busy() {
            return None;
        }
        Some(FightRisk {
            foes: self.foes_here()?,
            level: self.world.stats.level.clamp(1, 255) as u8,
            max_hp: self.world.stats.max_hp,
            companions: self.helpers_near(self.world.position),
        })
    }

    /// `path` from `from`, led round its dangerous spots where that is possible.
    fn led_round(&mut self, nav: &NavMap, foes: &[Foe], from: Position, path: Vec<[f32; 3]>) -> Vec<[f32; 3]> {
        let start = [from.x, from.y, from.z];
        if path_len(start, &path) < LONG_WALK {
            return path;
        }
        let level = self.world.stats.level.clamp(1, 255) as u8;
        let limit = LIMIT / frailty(level, self.world.stats.max_hp);
        let route: Vec<[f32; 3]> = std::iter::once(start).chain(path.iter().copied()).collect();
        // (a door or a fortress shield is no way round)
        let new = safer_route(&route, limit, START / 3.0, |r, start| worst_spot(foes, level, start, r), |a, b| nav.find_path(a, b), |p| nav.snap(p))
            .filter(|r| !self.route_blocked(from, &r[1..]));
        match new {
            Some(r) => {
                debug!(direct_m = path_len(start, &path) as i32, round_m = path_len(start, &r[1..]) as i32, "going round a dangerous spot");
                r[1..].to_vec()
            }
            None => path,
        }
    }

    /// The way to take for a walk to `goal` along `path`: round its dangerous spots; `None` when it is
    /// too dangerous all the same (`Dares::refused` says so). Errands ask before they set out
    /// (`way_too_dangerous`) and are only led round.
    pub(super) fn safe_way(&mut self, nav: &NavMap, from: Position, path: Vec<[f32; 3]>, goal: &Goal) -> Option<Vec<[f32; 3]>> {
        let start = [from.x, from.y, from.z];
        let long = path_len(start, &path) >= LONG_WALK && goal.on_foot() && !matches!(goal, Goal::Wander | Goal::Leap { .. } | Goal::Lift { .. }) && !matches!(goal, Goal::Attack(t) if self.siege_target(*t));
        // (instances are full of packs, and their quests go through them; a player leads where they like,
        // but to a siege we find the way ourselves)
        let instance = self.travel.as_ref().is_some_and(|t| t.data.travel.is_instance(self.world.world_id));
        if !long || instance || (self.player_led() && !self.siege.busy()) {
            return Some(path);
        }
        let Some(foes) = self.foes_here() else { return Some(path) };
        let path = self.led_round(nav, &foes, from, path);
        if !goal.waits_for_safety() {
            return Some(path);
        }
        let level = self.world.stats.level.clamp(1, 255) as u8;
        let end = path_len(start, &path) - GOAL_CAMP;
        let route: Vec<[f32; 3]> = std::iter::once(start).chain(path.iter().copied()).collect();
        let route: Vec<[f32; 3]> = points(&route).into_iter().take_while(|p| p.0 <= end).map(|p| p.1).collect();
        let companions = self.helpers_near(from);
        let max_hp = self.world.stats.max_hp;
        let Some(w) = worst_spot(&foes, level, START, &route).filter(|w| w.weight * frailty(level, max_hp) >= WALK_LIMIT + companions as f32) else {
            self.dares.passed();
            self.walk_is_safe();
            return Some(path);
        };
        // (unseen past them; not with the group, which they would see)
        if companions == 0 && !matches!(goal, Goal::Follow | Goal::Rally) && self.plan_hiding(&foes, level, &route, WALK_LIMIT / frailty(level, max_hp)) {
            self.dares.passed();
            return Some(path);
        }
        // (nobody tries elite guards without the group: 2 of them weigh 6.8 at level 46)
        let elites = goal.detour_quest().is_some_and(|q| q != 0) && w.elites > 0;
        let well = self.world.hp_percent() >= DARE_HP && !self.soul_sick() && !elites;
        let refused = self.dares.refuse(well, Instant::now());
        let monster = self.travel.as_ref().and_then(|t| t.data.quests.npc(w.npc)).map_or("where we keep dying", |t| t.name.as_str());
        info!(?goal, refused, danger = w.weight, monsters = w.monsters, monster, after_m = w.along as i32, path_m = (end + GOAL_CAMP) as i32, max_hp, companions, "a dangerous way");
        if refused {
            let at = |[x, y, z]: [f32; 3]| Position { x, y, z, heading: 0 };
            let way = points(&route);
            let spot = way.iter().find(|p| p.0 >= w.along).map_or(from, |p| at(p.1));
            self.dares.refused = true;
            self.dares.refusal = Some(Refusal {
                map: self.world.world_id,
                spot,
                stage: stage_before(&way, w.along, &foes).map_or(from, at),
                to: path.last().map_or(from, |p| at(*p)),
                need: members_needed(w.weight * frailty(level, max_hp)),
            });
            return None;
        }
        Some(path)
    }

    /// How long the walk to `to` is, if there is one safe enough for an errand.
    pub(super) fn safe_walk_length(&mut self, to: Position) -> Option<f32> {
        let here = self.world.position;
        let start = [here.x, here.y, here.z];
        let nav = self.nav_map()?;
        let path = nav.find_path(start, [to.x, to.y, to.z]).or_else(|| within_reach(&nav, here, to, NPC_REACH))?;
        let foes = self.foes_here()?;
        let route: Vec<[f32; 3]> = std::iter::once(start).chain(self.led_round(&nav, &foes, here, path)).collect();
        let level = self.world.stats.level.clamp(1, 255) as u8;
        let safe = worst_spot(&foes, level, START, &route).is_none_or(|w| !too_dangerous(w.weight, level, self.world.stats.max_hp, 0));
        safe.then(|| path_len(start, &route[1..]))
    }

    /// Whether a walk to `to` would be refused (a place to meet).
    pub(super) fn walk_too_dangerous(&mut self, to: Position) -> bool {
        let here = self.world.position;
        let (Some(nav), Some(foes)) = (self.nav_map(), self.foes_here()) else { return false };
        let start = [here.x, here.y, here.z];
        let Some(path) = nav.find_path(start, [to.x, to.y, to.z]) else { return false };
        let path = self.led_round(&nav, &foes, here, path);
        if path_len(start, &path) < LONG_WALK {
            return false;
        }
        let level = self.world.stats.level.clamp(1, 255) as u8;
        let route: Vec<[f32; 3]> = std::iter::once(start).chain(path).collect();
        worst_spot(&foes, level, START, &route).is_some_and(|w| w.weight * frailty(level, self.world.stats.max_hp) >= WALK_LIMIT + self.helpers_near(here) as f32)
    }

    /// Whether the walk to `npc` at `to` is too dangerous for us and the members going there too. Not
    /// for one near, nor when there is no path to judge.
    pub(super) fn way_too_dangerous(&mut self, kind: JobKind, npc: u32, to: Position) -> bool {
        let here = self.world.position;
        if here.distance(&to) <= ERRAND_DETOUR {
            return false;
        }
        let map = self.world.world_id;
        let key = (map, to.x as i32, to.y as i32);
        let now = Instant::now();
        let level = self.world.stats.level.clamp(1, 255) as u8;
        let max_hp = self.world.stats.max_hp;
        let companions = self.errands_near(kind).iter().filter(|p| p.npc == npc).count();
        let before = self.bags.ways.seen.get(&key).copied();
        if let Some(s) = before.filter(|s| s.holds(&here, now)) {
            return s.worst.is_some_and(|w| too_dangerous(w.weight, level, max_hp, companions));
        }
        let Some(nav) = self.nav_map() else { return false };
        let Some(foes) = self.foes_here() else { return false };
        let start = [here.x, here.y, here.z];
        // (as `move_to_at` walks it)
        let path = nav.find_path(start, [to.x, to.y, to.z]).or_else(|| within_reach(&nav, here, to, NPC_REACH));
        let path = path.map(|p| self.led_round(&nav, &foes, here, p));
        let length = path.as_ref().map_or(0.0, |p| path_len(start, p));
        let worst = path.and_then(|p| {
            let route: Vec<[f32; 3]> = std::iter::once(start).chain(p).collect();
            worst_spot(&foes, level, START, &route)
        });
        self.bags.ways.seen.retain(|_, s| now.duration_since(s.at) < STAYS_FOR);
        self.bags.ways.seen.insert(key, Seen { from: here, at: now, worst });
        let Some(w) = worst.filter(|w| too_dangerous(w.weight, level, max_hp, companions)) else { return false };
        let name = self.travel.as_ref().and_then(|t| t.data.quests.npc(w.npc)).map(|t| t.name.as_str()).unwrap_or_default();
        // (said once, not at every look while it waits)
        if before.is_some_and(|s| s.worst.is_some_and(|b| too_dangerous(b.weight, level, max_hp, companions))) {
            debug!(job = kind.name(), npc, map, danger = w.weight, companions, "the way there is still too dangerous");
        } else {
            info!(
                job = kind.name(),
                npc,
                map,
                danger = w.weight,
                monsters = w.monsters,
                monster = name,
                after_m = w.along as i32,
                distance = here.distance(&to) as i32,
                path_m = length as i32,
                max_hp,
                companions,
                "the way there is too dangerous"
            );
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aion_data::quests::Spot;

    #[test]
    fn a_group_gathers_before_the_guards() {
        // (as many as the limit lets through, and not one less)
        for danger in [3.5, 4.4, 4.5, 6.8, 7.6, 13.35] {
            let n = members_needed(danger);
            assert!(danger < WALK_LIMIT + n as f32 && danger >= WALK_LIMIT + n as f32 - 1.0, "{danger}: {n}");
        }
        assert_eq!((members_needed(3.4), members_needed(6.8), members_needed(7.6)), (0, 4, 5));
        let foe = |x: f32| Foe { npc: 1, at: [x, 0.0, 0.0], reach: 10.0, level: 44, elite: true, sees: 1, fixed: None };
        let way = points(&[[0.0, 0.0, 0.0], [300.0, 0.0, 0.0]]);
        // noticed from 190 on: 40 m before that, and out of reach of one that stands there
        assert_eq!(stage_before(&way, 190.0, &[foe(200.0)]), Some([150.0, 0.0, 0.0]));
        let p = stage_before(&way, 190.0, &[foe(200.0), foe(145.0)]).unwrap();
        assert!(p[0] < 145.0 - 18.0 && p[0] > 115.0, "{p:?}");
        assert_eq!(stage_before(&way, 30.0, &[foe(40.0)]), None);
    }

    fn monster(level: u8, rating: &str, tribe: &str) -> NpcTemplate {
        NpcTemplate {
            bound: 0.25,
            attack: None,
            matk: None,
            name: String::new(),
            ai: "aggressive".into(),
            level,
            tribe: tribe.into(),
            func_dialogs: Vec::new(),
            abyss_type: String::new(),
            rating: rating.into(),
            rank: 0,
            max_hp: 1000,
            monster: true,
            aggro_range: 7,
            aggro_angle: 240,
            attack_range: 2,
        }
    }

    /// Monster 1 (level 40) at these spots of map 7.
    fn world(t: NpcTemplate, spots: &[(f32, f32, f32)]) -> QuestData {
        let mut d = QuestData::default();
        d.npcs.insert(1, t);
        d.spawns.insert(1, spots.iter().map(|&(x, y, z)| Spot { map_id: 7, x, y, z }).collect());
        d
    }

    fn known4() -> Vec<Foe> {
        foes(&world(monster(30, "NORMAL", ""), &[(0.0, 0.0, 0.0), (1.0, 0.0, 0.0), (2.0, 0.0, 0.0), (3.0, 0.0, 0.0)]), 7, QuestRace::Asmodians)
    }

    /// One monster is a fight, three together are too many alone, and a place we keep dying at too.
    #[test]
    fn where_to_fight() {
        let at = |x: f32| Position { x, y: 0.0, z: 0.0, heading: 0 };
        let known = foes(&world(monster(30, "NORMAL", ""), &[(0.0, 0.0, 0.0), (100.0, 0.0, 0.0), (106.0, 0.0, 0.0), (112.0, 0.0, 0.0)]), 7, QuestRace::Asmodians);
        let risk = |foes: Vec<Foe>, companions| FightRisk { foes: Arc::new(foes), level: 30, max_hp: 2400, companions };
        assert!(!risk(known.clone(), 0).too_much(&at(0.0)));
        assert!(risk(known.clone(), 0).too_much(&at(106.0)) && !risk(known.clone(), 2).too_much(&at(106.0)));
        let deadly = known.into_iter().chain([Foe::place(([0.0, 0.0, 0.0], 2))]).collect();
        assert!(risk(deadly, 0).too_much(&at(5.0)));
        // four at once: not even to hunt
        let r = risk(known4(), 0);
        assert!(r.too_much(&at(1.0)) && r.deadly(&at(1.0)) && !risk(known4(), 1).deadly(&at(1.0)));
    }

    fn worst(d: &QuestData, level: u8, route: &[[f32; 3]]) -> Option<Worst> {
        worst_spot(&foes(d, 7, QuestRace::Asmodians), level, START, route)
    }

    const EAST: [[f32; 3]; 2] = [[0.0; 3], [1000.0, 0.0, 0.0]];

    /// Those that notice us at one place count together, not those along the whole way.
    #[test]
    fn the_worst_spot_counts() {
        let spread: Vec<_> = (1..=9).map(|i| (i as f32 * 100.0, 5.0, 0.0)).collect();
        let d = world(monster(40, "NORMAL", "MONSTER"), &spread);
        let w = worst(&d, 40, &EAST).unwrap();
        assert_eq!((w.monsters, w.weight), (1, 1.0));
        let d = world(monster(40, "NORMAL", "MONSTER"), &[(100.0, 0.0, 0.0), (500.0, 5.0, 0.0), (508.0, -5.0, 0.0), (512.0, 5.0, 0.0)]);
        let w = worst(&d, 40, &EAST).unwrap();
        assert_eq!((w.monsters, w.weight, w.npc), (3, 3.0, 1));
        assert!((480.0..=500.0).contains(&w.along), "{w:?}");
        // on another map, or with nothing there
        assert_eq!(worst_spot(&foes(&d, 8, QuestRace::Asmodians), 40, START, &EAST), None);
        assert_eq!(worst(&d, 40, &[]), None);
    }

    /// Out of its aggro range, above us, ten levels below us, or where we stand already: none counts.
    #[test]
    fn what_does_not_notice_us() {
        let one = |x, y, z| world(monster(40, "NORMAL", "MONSTER"), &[(x, y, z)]);
        assert!(worst(&one(500.0, 8.5, 0.0), 40, &EAST).is_some(), "7 m and the margin");
        assert!(worst(&one(500.0, 12.0, 0.0), 40, &EAST).is_none());
        assert!(worst(&one(500.0, 0.0, 20.0), 40, &EAST).is_none());
        assert!(worst(&one(500.0, 0.0, 0.0), 50, &EAST).is_none());
        assert!(worst(&one(10.0, 0.0, 0.0), 40, &EAST).is_none());
        let blind = NpcTemplate { aggro_angle: 0, ..monster(40, "NORMAL", "MONSTER") };
        assert!(worst(&world(blind, &[(500.0, 0.0, 0.0)]), 40, &EAST).is_none());
        let calm = NpcTemplate { ai: "general".into(), ..monster(40, "NORMAL", "MONSTER") };
        assert!(worst(&world(calm, &[(500.0, 0.0, 0.0)]), 40, &EAST).is_none());
        // our guards don't attack us, theirs and the Balaur's do
        let guard = |tribe| worst(&world(monster(40, "NORMAL", tribe), &[(500.0, 0.0, 0.0)]), 40, &EAST).is_some();
        assert!(!guard("GUARD_DARK") && guard("GUARD") && guard("GUARD_DRAGON"));
    }

    /// Level and rank weigh, then our HP and who comes along.
    #[test]
    fn what_is_too_much() {
        assert!((weight(36, false, 40) - 0.8).abs() < 0.01);
        assert_eq!(weight(40, true, 40), ELITE);
        // three monsters of levels 36 and 37, as killed 549 (level 40) twice on the way to the merchant
        let mine = 0.85 + 0.8 + 0.8;
        assert!(too_dangerous(mine, 40, 2500, 0));
        assert!(!too_dangerous(mine, 40, 2500 * 2, 0), "twice the HP");
        assert!(too_dangerous(mine, 40, 0, 0), "HP not known yet");
        assert!(!too_dangerous(mine, 40, 0, 1), "two together");
        assert!(!too_dangerous(1.0, 40, 1000, 0), "one monster is no reason to stay");
    }

    /// Two deaths near each other make a deadly place for an hour; one, or two far apart, don't.
    #[test]
    fn where_we_keep_dying() {
        let t0 = Instant::now();
        let at = |m: u64| t0 + Duration::from_secs(m * 60);
        let p = |x: f32| Position { x, y: 0.0, z: 0.0, heading: 0 };
        let mut d = Dares::default();
        d.died(7, p(500.0), at(0));
        d.died(7, p(900.0), at(1));
        d.died(8, p(500.0), at(2));
        assert!(d.places(7, at(3)).is_empty(), "once each");
        d.died(7, p(540.0), at(29));
        assert_eq!(d.places(7, at(30)), vec![([540.0, 0.0, 0.0], 2)]);
        assert!(d.places(8, at(30)).is_empty() && d.places(7, at(89)).is_empty(), "another map, an hour later");
        let mut d = Dares::default();
        d.died(7, p(500.0), at(0));
        d.died(7, p(500.0), at(31));
        assert!(d.places(7, at(32)).is_empty(), "too long apart");
        // it weighs on a way past it, with nothing else there
        let w = worst_spot(&[Foe::place(([500.0, 0.0, 0.0], 2))], 40, START, &EAST).unwrap();
        assert_eq!((w.weight, w.npc), (DEADLY_WEIGHT, 0));
        // worse with each further death
        let mut d = Dares::default();
        for m in 0..5 {
            d.died(7, p(500.0), at(m));
        }
        assert_eq!(d.places(7, at(5)), vec![([500.0, 0.0, 0.0], 5)]);
        assert_eq!(d.places(7, at(62)), vec![([500.0, 0.0, 0.0], 2)]);
        let weight = |n| worst_spot(&[Foe::place(([500.0, 0.0, 0.0], n))], 40, START, &EAST).unwrap().weight;
        assert!(weight(3) == 3.5 && weight(5) >= WALK_LIMIT && weight(10) == DEADLY_MOST);
    }

    /// Nothing but refused ways: after 5 min, once well, we go anyway for a while.
    #[test]
    fn never_held_for_good() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut d = Dares::default();
        assert!(d.refuse(true, at(0)) && d.refuse(true, at(299)));
        assert!(d.refuse(false, at(301)), "not hurt or sick");
        assert!(!d.refuse(true, at(302)) && !d.refuse(true, at(400)), "now, and for the whole way");
        assert!(d.refuse(true, at(483)), "then as before");
        // somewhere safe to go meanwhile, or a death: the wait starts again
        d.passed();
        assert!(d.refuse(true, at(800)) && d.refuse(true, at(1099)) && !d.refuse(true, at(1100)));
        d.died(7, Position::default(), at(1110));
        assert!(d.refuse(true, at(1111)));
    }

    /// Round a pack when there is room, never far, and only when it is better.
    #[test]
    fn round_a_pack() {
        let d = world(monster(40, "NORMAL", "MONSTER"), &[(500.0, 0.0, 0.0), (505.0, 3.0, 0.0), (510.0, -3.0, 0.0)]);
        let f = foes(&d, 7, QuestRace::Asmodians);
        let judge = |r: &[[f32; 3]], start: f32| worst_spot(&f, 40, start, r);
        let straight = |_: [f32; 3], b: [f32; 3]| Some(vec![b]);
        let r = safer_route(&EAST, LIMIT, START, judge, straight, Some).unwrap();
        assert!(judge(&r, START).is_none_or(|w| w.weight < LIMIT) && path_len(r[0], &r[1..]) < 1100.0, "{r:?}");
        assert_eq!((r[0], *r.last().unwrap()), (EAST[0], EAST[1]));
        assert!(safer_route(&EAST, LIMIT, START, judge, straight, |_| None).is_none(), "a narrow pass");
        assert!(safer_route(&EAST, 4.0, START, judge, straight, Some).is_none(), "not dangerous enough");
    }

    /// From the obelisk of Beluslan to the west: 61 deaths of 2026-12-23 in the drakes' camp 155 m on.
    /// (With the navmesh built, `make nav`.)
    #[test]
    fn round_beluslans_drake_camp() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let Ok(file) = aion_nav::NavFile::read(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav/220040000.nav")) else { return };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let nav = NavMap::new(file);
        let f = foes(&data.quests, 220_040_000, QuestRace::Asmodians);
        let (from, to) = ([1276.8, 838.9, 262.7], [319.0, 334.0, 230.0]);
        let route: Vec<[f32; 3]> = std::iter::once(from).chain(nav.find_path(from, to).unwrap()).collect();
        let judge = |r: &[[f32; 3]], start: f32| worst_spot(&f, 40, start, r);
        assert!(judge(&route, START).unwrap().weight >= LIMIT);
        let round = safer_route(&route, LIMIT, START, judge, |a, b| nav.find_path(a, b), |p| nav.snap(p)).unwrap();
        assert!(judge(&round, START).unwrap().weight < LIMIT);
        assert!(path_len(from, &round[1..]) < path_len(from, &route[1..]) * 1.1 + LONGER);
    }

    /// The guards before 802053 (2671 and three more) and 802050 (14054): a party passes them, one alone doesn't,
    /// and there is a quiet place before them to gather at.
    #[test]
    fn a_party_passes_the_guards_of_the_level_45_quests() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        for (map, race, from, to) in [
            (220_040_000, QuestRace::Asmodians, [392.0, 404.0, 222.0], [1571.6, 2461.1, 653.3]),
            (210_040_000, QuestRace::Elyos, [2541.0, 337.0, 411.9], [1919.2, 2535.2, 139.9]),
        ] {
            let Ok(file) = aion_nav::NavFile::read(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../nav/{map}.nav"))) else { return };
            let nav = NavMap::new(file);
            nav.load_all();
            let f = foes(&data.quests, map, race);
            let route: Vec<[f32; 3]> = std::iter::once(from).chain(nav.find_path(from, to).unwrap()).collect();
            let judge = |r: &[[f32; 3]], start: f32| worst_spot(&f, 46, start, r);
            let limit = LIMIT / frailty(46, 5700);
            let round = safer_route(&route, limit, START, judge, |a, b| nav.find_path(a, b), |p| nav.snap(p)).unwrap_or(route);
            let way = points(&round);
            let end = way[way.len() - 1].0 - GOAL_CAMP;
            let way: Vec<(f32, [f32; 3])> = way.into_iter().take_while(|p| p.0 <= end).collect();
            let w = judge(&way.iter().map(|p| p.1).collect::<Vec<_>>(), START).unwrap();
            let need = members_needed(w.weight * frailty(46, 5700));
            let stage = stage_before(&way, w.along, &f);
            eprintln!("{map}: {w:?} need {need} stage {stage:?}");
            assert!((1..=5).contains(&need) && w.elites > 0, "{map}: {w:?} {need}");
            assert!(stage.is_some(), "{map}");
        }
    }

    /// A look holds a minute wherever we are, five from the same place.
    #[test]
    fn looked_at_now_and_then() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let here = Position::default();
        let away = Position { x: 200.0, ..here };
        let s = Seen { from: here, at: t0, worst: None };
        assert!(s.holds(&away, at(59)) && !s.holds(&away, at(61)));
        assert!(s.holds(&here, at(299)) && !s.holds(&here, at(301)));
    }

    /// The board knows the others' errands of one kind and map, the latest of each, for a minute.
    #[test]
    fn errands_of_the_group() {
        let t0 = Instant::now();
        let post = |group, member, npc, set_out, s| Post { group, member, kind: JobKind::Sell, map: 7, npc, set_out, at: t0 + Duration::from_secs(s) };
        let mut b = Board::default();
        b.post(post(1, 10, 500, false, 0));
        b.post(post(1, 11, 500, false, 1));
        b.post(post(2, 20, 500, true, 1));
        b.post(post(1, 11, 501, true, 2));
        let seen = |b: &Board, me, kind, map, s| b.others(1, me, kind, map, t0 + Duration::from_secs(s)).iter().map(|p| (p.member, p.npc, p.set_out)).collect::<Vec<_>>();
        assert_eq!(seen(&b, 10, JobKind::Sell, 7, 3), vec![(11, 501, true)]);
        assert_eq!(seen(&b, 11, JobKind::Sell, 7, 3), vec![(10, 500, false)]);
        assert!(seen(&b, 10, JobKind::Broker, 7, 3).is_empty() && seen(&b, 10, JobKind::Sell, 8, 3).is_empty());
        assert!(seen(&b, 10, JobKind::Sell, 7, 63).is_empty(), "too long ago");
    }

    /// The way from Beluslan's bind point to the merchant 798094 (2026-12-22/23: 517, 549 and 567 died
    /// on it again and again).
    #[test]
    fn beluslans_deadly_way() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let t = Instant::now();
        // (a piece of the path, up past the mine 549 died at: 1476, 1036)
        let way = [[1470.0, 1050.0, 218.0], [1491.0, 1032.0, 231.0], [1496.0, 1034.0, 234.0], [1496.0, 1052.0, 237.0], [1494.0, 1067.0, 238.0], [1489.0, 1086.0, 238.0]];
        let w = worst_spot(&foes(&data.quests, 220_040_000, QuestRace::Asmodians), 40, START, &way);
        eprintln!("{w:?} in {:?}", t.elapsed());
        assert!(w.is_some_and(|w| too_dangerous(w.weight, 40, 4081, 0)), "{w:?}");
    }
}
