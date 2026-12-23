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
//! `Board`: what group members near each other are going for, or would if the way were safer. Two
//! that want the same place go together, and one who has something to sell goes along with a member
//! that sets out. Nobody waits for anybody.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use aion_data::{NpcTemplate, QuestData, QuestRace};
use aion_nav::query::path_len;
use aion_proto::game::types::{Position, Race};
use tracing::{debug, info};

use super::aggro::aggro_reach;
use super::jobs::{JobKind, ERRAND_DETOUR};
use super::{within_reach, Bot, NPC_REACH};

/// Monsters that notice us within this much of the way are on us together.
const STRETCH: f32 = 20.0;
/// The first metres don't count: we stand there already, among what we hunt (they made up 1 of the 3
/// refusals of routes that went well).
const START: f32 = 30.0;
/// The worst spot a bot alone walks into: about two monsters of its level at once. One more for each
/// member coming along (as `aggro::too_many`; not measured: no errand was shared in those runs).
const LIMIT: f32 = 2.0;
/// Between two points looked at along the way.
const STEP: f32 = 5.0;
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
fn weight(t: &NpcTemplate, level: u8) -> f32 {
    let by_level = (1.0 + 0.05 * (t.level as f32 - level as f32)).max(0.5);
    if matches!(t.rating.as_str(), "" | "NORMAL" | "JUNK") {
        by_level
    } else {
        by_level * ELITE
    }
}

/// The way as points `STEP` apart: how far along, where.
fn points(route: &[[f32; 3]]) -> Vec<(f32, [f32; 3])> {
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

/// The worst spot on `route` (its start included) for a player of `level` and `race` on `map`; `None`
/// when nothing there attacks. One pass over the map's spawns; the way is in cells, so its length
/// hardly matters.
pub(super) fn worst_spot(data: &QuestData, map: u32, race: QuestRace, level: u8, route: &[[f32; 3]]) -> Option<Worst> {
    let cell = |x: f32, y: f32| ((x / CELL).floor() as i32, (y / CELL).floor() as i32);
    let mut cells: HashMap<(i32, i32), Vec<(f32, [f32; 3])>> = HashMap::new();
    for (along, p) in points(route) {
        cells.entry(cell(p[0], p[1])).or_default().push((along, p));
    }
    // where along the way each notices us first: (along, weight, npc)
    let mut noticed: Vec<(f32, f32, u32)> = Vec::new();
    for (&npc, spots) in &data.spawns {
        let Some(t) = data.npc(npc).filter(|t| attacks(t, race) && level.saturating_sub(t.level) < 10) else { continue };
        let reach = aggro_reach(Some(t)).min(REACH_MAX);
        if reach <= 0.0 {
            continue;
        }
        for s in spots.iter().filter(|s| s.map_id == map) {
            let (cx, cy) = cell(s.x, s.y);
            let first = (cx - 1..=cx + 1)
                .flat_map(|x| (cy - 1..=cy + 1).map(move |y| (x, y)))
                .filter_map(|c| cells.get(&c))
                .flatten()
                .filter(|(_, p)| (p[2] - s.z).abs() <= HEIGHT && (p[0] - s.x).hypot(p[1] - s.y) <= reach + MARGIN)
                .map(|(along, _)| *along)
                .min_by(f32::total_cmp);
            if let Some(along) = first.filter(|a| *a >= START) {
                noticed.push((along, weight(t, level), npc));
            }
        }
    }
    noticed.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.2.cmp(&b.2)));
    (0..noticed.len())
        .map(|i| {
            let (along, _, npc) = noticed[i];
            let here = noticed[i..].iter().take_while(|n| n.0 - along <= STRETCH);
            let (monsters, weight) = here.fold((0, 0.0), |(n, w), m| (n + 1, w + m.1));
            Worst { weight, monsters, along, npc }
        })
        .max_by(|a, b| a.weight.total_cmp(&b.weight))
}

/// Whether a spot of this `weight` is too much for a bot of `level` with `max_hp` (0: unknown) and
/// `companions` members coming along.
pub(super) fn too_dangerous(weight: f32, level: u8, max_hp: u32, companions: usize) -> bool {
    let frail = if max_hp == 0 { 1.0 } else { (HP_PER_LEVEL * level as f32 / max_hp as f32).clamp(0.75, 1.4) };
    weight * frail >= LIMIT + companions as f32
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
        let Some(travel) = self.travel.as_ref() else { return false };
        let race = if self.race == Race::Asmodian { QuestRace::Asmodians } else { QuestRace::Elyos };
        let start = [here.x, here.y, here.z];
        // (as `move_to_at` walks it)
        let path = nav.find_path(start, [to.x, to.y, to.z]).or_else(|| within_reach(&nav, here, to, NPC_REACH));
        let length = path.as_ref().map_or(0.0, |p| path_len(start, p));
        let worst = path.and_then(|p| {
            let route: Vec<[f32; 3]> = std::iter::once(start).chain(p).collect();
            worst_spot(&travel.data.quests, map, race, level, &route)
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

    fn monster(level: u8, rating: &str, tribe: &str) -> NpcTemplate {
        NpcTemplate {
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

    fn worst(d: &QuestData, level: u8, route: &[[f32; 3]]) -> Option<Worst> {
        worst_spot(d, 7, QuestRace::Asmodians, level, route)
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
        assert_eq!(worst_spot(&d, 8, QuestRace::Asmodians, 40, &EAST), None);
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
        assert!((weight(&monster(36, "NORMAL", ""), 40) - 0.8).abs() < 0.01);
        assert_eq!(weight(&monster(40, "ELITE", ""), 40), ELITE);
        // three monsters of levels 36 and 37, as killed 549 (level 40) twice on the way to the merchant
        let mine = 0.85 + 0.8 + 0.8;
        assert!(too_dangerous(mine, 40, 2500, 0));
        assert!(!too_dangerous(mine, 40, 2500 * 2, 0), "twice the HP");
        assert!(too_dangerous(mine, 40, 0, 0), "HP not known yet");
        assert!(!too_dangerous(mine, 40, 0, 1), "two together");
        assert!(!too_dangerous(1.0, 40, 1000, 0), "one monster is no reason to stay");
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
        let w = worst_spot(&data.quests, 220_040_000, QuestRace::Asmodians, 40, &way);
        eprintln!("{w:?} in {:?}", t.elapsed());
        assert!(w.is_some_and(|w| too_dangerous(w.weight, 40, 4081, 0)), "{w:?}");
    }
}
