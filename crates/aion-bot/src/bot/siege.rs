//! Abyss fortress sieges, as attackers: when a fortress our race doesn't hold is under siege
//! (SM_SIEGE_LOCATION_STATE / SM_SIEGE_LOCATION_INFO), Daevas of level `MIN_LEVEL`+ go there
//! and break in: the gate, guards in the way, the shield's field generator, then the boss.
//!
//! Server (`FortressSiege`, `Siege`, `SiegeService`): at siege start everyone of another race
//! inside the FORT zone is moved out, so we come after it starts. Fortress teleports serve only
//! the owner race: we fly (island by island, `Bot::air_hop`, after a teleport to a nearer
//! island when that is quicker). While the field generator lives, enemies whose movement
//! touches the shield die. The shield is a mesh over the walls (`nav/shields.txt`), not the FORT
//! zone, which takes in the whole island: flights and walks stay clear of the mesh
//! (`Bot::enemy_shields`), we gather on open ground outside a gate and walk in
//! through the broken gate (a dead gate despawns its geo door; the navmesh leaves doors out,
//! so we must not walk past a living one). The race that did the most damage to the boss
//! takes the fortress; rewards (mail) rank players by abyss points earned inside the FORT zone.
//! Only the lower fortresses (boss level ≤ `LOWER_BOSS_LEVEL`: 1131, 1132, 1141) are joined.
//! No defending yet.
//!
//! Outside (`muster_spot`, `sets_out`): all bots of a race gather at one place out of the guards'
//! notice and go to the gate together; on 2026-12-24 they came one at a time to a spot among level 40
//! guards and died there. Who comes later goes in waves too.
//!
//! Before (`early_step`): the server announces every hour which fortresses come under siege at the next
//! (SM_FORTRESS_STATUS). Bots set out `EARLY` before that and wait outside the FORT zones, where their
//! kisks survive the start (`kisk`), then gather like the others. Not with a player leading them.
//! Bots that die come back at the kisk they are bound to, and go in the next wave.
//!
//! Inside (`march`): all bots of our race on the siege go as one force, whatever their parties. They
//! stop every `LEG` m before the target until enough are together (`hold`), and kill the guards along
//! the next stretch. Where the boss would be on whoever hits the generator, it goes first (`aims`), and
//! once it fights one of ours all near it are on it (`boss_call`). Every bot reports where it is once a second (`siege_tick`). In the siege of
//! 2026-12-24 37 bots stood in the courtyard of 1132 until its end: the boss is 39 m away in a
//! straight line and 231 m on foot, which the length rule for fights refused (`bot::walk_worth_it`).

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_data::{Fortress, QuestData, SiegeRace, SiegeSet, SiegeSpawn};
use aion_nav::query::path_len;
use aion_nav::{Leap, LeapLimits, NavMap};
use aion_proto::game::sm::SiegeLoc;
use aion_proto::game::types::{Position, Race};
use tracing::{debug, info, warn};

use super::aggro::aggro_reach;
use super::danger::notice_ranges;
use super::jobs::{Ask, JobKind};
use super::kisk::{self, Carry};
use super::ways::Trip;
use super::{Bot, Goal};
use crate::stats::Stats;

pub(super) const MIN_LEVEL: u8 = 30;
const LOWER_BOSS_LEVEL: u8 = 45;
const MAX_DEATHS: u32 = 5;
/// No siege target found (or reached) for this long: leave.
const NO_TARGET_FOR: Duration = Duration::from_secs(20 * 60);
/// Gathering outside: a spot this much farther from every guard and monster than it notices us, the
/// shortest walk from the gate, which is at least `GATHER_FROM` and at most `GATHER_WALK` m. Bots come
/// within `GATHER_NEAR` of it before they stop.
const GATHER_CLEAR: f32 = 20.0;
const GATHER_NEAR: f32 = 10.0;
const GATHER_FROM: f32 = 50.0;
const GATHER_WALK: f32 = 250.0;
/// The gathering place moves on for monsters found there, this often.
const GATHER_MOVES: usize = 3;
/// They set out once two thirds of those who can come are there, or the first has waited this long
/// and `ENOUGH` are there, or however few they are after `GATHER_MOST` (as many as possible at the boss at
/// one time is what takes a fortress; a siege lasts 1 h) …
const GATHER_WAIT: Duration = Duration::from_secs(5 * 60);
const GATHER_MOST: Duration = Duration::from_secs(10 * 60);
/// … but with this many of ours at the fortress already, as many or this long will do.
const GATHER_JOIN: usize = 6;
const GATHER_JOIN_WAIT: Duration = Duration::from_secs(60);
/// Nobody sets out before this (the others may only just have joined).
const GATHER_LEAST: Duration = Duration::from_secs(30);
/// Someone still on another map this long after it joined (or died) isn't waited for: from joining
/// to the gate it was 9 min in the middle, 18 at most.
const COMING_FOR: Duration = Duration::from_secs(12 * 60);
const STAGE_OFFSET: f32 = 15.0;
/// Close enough to the staging spot / to each other.
const STAGED: f32 = 25.0;
/// A fortress left (or found out of reach) is not joined again for this long (a siege lasts 1 h).
const GAVE_UP_FOR: Duration = Duration::from_secs(70 * 60);
/// … after no way to the Abyss from where we stood: we may stand elsewhere soon.
const NO_WAY_FOR: Duration = Duration::from_secs(5 * 60);
/// An announced siege: we set out this long before it starts (at once where we don't know when: we
/// logged in after the announcement) …
const EARLY: Duration = Duration::from_secs(30 * 60);
/// … and leave when it hasn't started this long after it should have, or after it was called off, or
/// after this long in all (announced at most an hour before).
const EARLY_GRACE: Duration = Duration::from_secs(5 * 60);
const EARLY_MOST: Duration = Duration::from_secs(70 * 60);
/// The waiting place moves on for monsters found there, this often.
const EARLY_MOVES: usize = 3;
/// Inside the fortress: stops every this many meters of way before the target.
const LEG: f32 = 60.0;
/// Near enough to a stop to be at it.
const AT_STOP: f32 = 8.0;
/// The force waits at a stop for this long at most, until half of it (at most `ENOUGH`) is there.
const STOP_WAIT: Duration = Duration::from_secs(20);
const ENOUGH: usize = 12;
const TOGETHER: f32 = 30.0;
/// At the last stop fewer than this wait longer, while more are this near and on their way (the last
/// ones of 2026-12-24 went for the boss two at a time).
const FEW: usize = 12;
const LAST_WAIT: Duration = Duration::from_secs(90);
const LAST_REACH: f32 = 800.0;
/// The boss fights one of ours: everybody with this far to walk to it, or less, goes for it.
const BOSS_CALL: f32 = 50.0;
/// Where the boss's template says nothing, it notices us from here; and that much more to be sure.
const BOSS_NOTICE: f32 = 20.0;
const BOSS_MARGIN: f32 = 5.0;
/// Who counts as the force: this near us.
const FORCE_RADIUS: f32 = 250.0;
/// Guards this near the way are fought on it, and this far above or below it aren't (archers on walls).
const GUARD_NEAR: f32 = 15.0;
const GUARD_HEIGHT: f32 = 6.0;
/// A gate this near the way stands in it.
const GATE_NEAR: f32 = 5.0;
const GATE_HEIGHT: f32 = 8.0;
/// A bot's report counts this long.
const REPORT_FRESH: Duration = Duration::from_secs(10);
const REPORT_EVERY: Duration = Duration::from_secs(1);
/// Another bot's attacker is ours too, this near.
const HELP_RADIUS: f32 = 30.0;
/// How far around us siege NPCs are looked for.
const SIGHT: f32 = 150.0;

/// What a bot on a siege tells the others.
#[derive(Debug, Clone, Copy)]
struct Sieger {
    loc: u32,
    race: Race,
    map: u32,
    at: Position,
    level: u8,
    hp: u32,
    /// How far it still has to go inside the fortress, and to what.
    left: Option<(Role, f32)>,
    /// The enemy player hitting it.
    attacker: Option<u32>,
    /// The boss, when it fights this bot or this bot it.
    boss: Option<u32>,
    /// Set out from where it joined, or from where it came back to life.
    since: Instant,
    /// At the gathering place since …
    waiting: Option<Instant>,
    /// … and gone on to the gate.
    off: bool,
    /// What it can do about a kisk for its team.
    kisk: Carry,
    seen: Instant,
}

/// Where the bots of a race gather outside a fortress: one place for all, at one gate.
#[derive(Debug, Clone)]
struct Muster {
    gate: usize,
    spot: Position,
    made: Instant,
    /// Monsters found there that the data doesn't have there.
    avoid: Vec<([f32; 3], f32)>,
    /// When the last ones set out: who was there goes with them.
    sent: Option<Instant>,
}
/// (fortress, its owner, our race) → gathering place.
type Musters = HashMap<(u32, SiegeRace, SiegeRace), Muster>;
static MUSTERS: LazyLock<Mutex<Musters>> = LazyLock::new(Default::default);

/// Where the bots wait for a siege to start.
#[derive(Debug, Clone)]
struct Waiting {
    spot: Option<Position>,
    /// Monsters found there that the data doesn't have there.
    avoid: Vec<([f32; 3], f32)>,
}
/// (fortress, gate, our race) → waiting place, looked for once.
static WAITING: LazyLock<Mutex<HashMap<(u32, usize, SiegeRace), Waiting>>> = LazyLock::new(Default::default);
/// When the fortresses take on their announced state: what one bot was told holds for all (the server
/// says it on the hour only).
static NEXT_STATE_AT: LazyLock<Mutex<Option<Instant>>> = LazyLock::new(Default::default);

/// Our bots on a siege, by object id (one process): group members join theirs.
static SIEGERS: LazyLock<Mutex<HashMap<u32, Sieger>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Fortress → the drop to its boss (`drop_in`), looked for once.
static DROPS: LazyLock<Mutex<HashMap<u32, Option<Leap>>>> = LazyLock::new(Default::default);

/// Our session ended (logout, disconnect, relog): not on any siege any more. The next session's
/// bot starts without one (TODO 34.16).
pub(super) fn session_over(me: u32) {
    SIEGERS.lock().unwrap_or_else(|e| e.into_inner()).remove(&me);
}

#[derive(Debug)]
struct Joined {
    loc: u32,
    joined: Instant,
    deaths: u32,
    /// Since when nothing was within reach to attack; not counted on the way there.
    last_target: Option<Instant>,
    /// At the gathering place since, …
    staged: Option<Instant>,
    /// … and gone on to the gate with the others.
    off: bool,
    /// When we last set out for the fortress: joined, or died.
    since: Instant,
    /// The siege NPC we went for last (kills are counted when it dies).
    fighting: Option<u32>,
    /// The last stop passed on the way to what.
    passed: Option<(Role, u32)>,
    /// The stop we wait at, since.
    waiting: Option<(u32, Instant)>,
    left: Option<(Role, f32)>,
    /// The siege hasn't started yet.
    early: Option<Early>,
}

/// Waiting for a siege to start.
#[derive(Debug, Clone, Copy, Default)]
struct Early {
    /// Since when it isn't announced any more.
    off: Option<Instant>,
    /// At the waiting place.
    there: bool,
}

#[derive(Debug, Default)]
pub(super) struct SiegePlan {
    /// Testing (`--siege-first`): any fortress under siege, any level, upper ones too.
    test: bool,
    joined: Option<Joined>,
    /// Fortress → not joined again until then.
    gave_up: HashMap<u32, Instant>,
    /// Fortress → not waited for before its siege until then.
    no_early: HashMap<u32, Instant>,
    reported: Option<Instant>,
}

impl SiegePlan {
    pub(super) fn new(test: bool) -> Self {
        Self { test, ..Default::default() }
    }

    /// In a siege (`jobs`).
    pub(super) fn busy(&self) -> bool {
        self.joined.is_some()
    }

    pub(super) fn died(&mut self) {
        if let Some(j) = self.joined.as_mut() {
            j.deaths += 1;
            j.last_target = None;
            j.passed = None;
            j.waiting = None;
            j.left = None;
            j.fighting = None;
            // (we come back to life far away: the way to the gate again)
            j.staged = None;
            j.off = false;
            j.since = Instant::now();
            if let Some(e) = j.early.as_mut() {
                e.there = false;
            }
        }
    }
}

/// What a siege NPC is to us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Gate,
    Generator,
    Boss,
    Guard,
}

fn role(set: &SiegeSet, npc: u32) -> Option<Role> {
    if set.gates.iter().any(|g| g.npc == npc) {
        Some(Role::Gate)
    } else if set.generators.iter().any(|g| g.npc == npc) {
        Some(Role::Generator)
    } else if set.bosses.iter().any(|g| g.npc == npc) {
        Some(Role::Boss)
    } else if set.others.iter().any(|g| g.npc == npc) {
        Some(Role::Guard)
    } else {
        None
    }
}

fn our_siege_race(race: Race) -> SiegeRace {
    if race == Race::Asmodian {
        SiegeRace::Asmodians
    } else {
        SiegeRace::Elyos
    }
}

fn race_id(r: SiegeRace) -> u8 {
    match r {
        SiegeRace::Elyos => 0,
        SiegeRace::Asmodians => 1,
        SiegeRace::Balaur => 2,
    }
}

/// The fortress to join: under siege, held by someone else, one we can take on (`test`: any),
/// not given up lately; one a group member is on first, else the nearest (same map first).
/// `soon`: not one under siege, but one that comes under siege within the hour.
#[allow(clippy::too_many_arguments)]
fn pick_fortress(
    sieges: &HashMap<u32, SiegeLoc>,
    forts: &HashMap<u32, Fortress>,
    race: SiegeRace,
    level: u8,
    test: bool,
    gave_up: &HashMap<u32, Instant>,
    members_on: &[u32],
    map: u32,
    at: Position,
    now: Instant,
    soon: bool,
) -> Option<u32> {
    let open = |id: u32| {
        let (Some(s), Some(f)) = (sieges.get(&id), forts.get(&id)) else { return false };
        (if soon { !s.vulnerable && s.next_state == 1 } else { s.vulnerable })
            && s.race != race_id(race)
            && f.sets.contains_key(&SiegeRace::from_id(s.race).unwrap_or(SiegeRace::Balaur))
            && gave_up.get(&id).is_none_or(|until| now >= *until)
    };
    if let Some(&id) = members_on.iter().find(|&&id| open(id)) {
        return Some(id);
    }
    let fits = |f: &Fortress| test || (level >= MIN_LEVEL && f.boss_level > 0 && f.boss_level <= LOWER_BOSS_LEVEL);
    forts
        .values()
        .filter(|f| open(f.id) && fits(f))
        .min_by(|a, b| {
            let d = |f: &Fortress| {
                let boss = f.sets.values().find_map(|s| s.bosses.first()).map(|b| Position { x: b.x, y: b.y, z: b.z, heading: 0 });
                (f.world != map, boss.map_or(f32::MAX, |p| p.distance(&at)))
            };
            let (da, db) = (d(a), d(b));
            da.0.cmp(&db.0).then(da.1.total_cmp(&db.1))
        })
        .map(|f| f.id)
}

/// Outside the gate nearest to `from`: `STAGE_OFFSET` m from it or more, away from the boss,
/// the first spot `ground` accepts (navmesh there, under the open sky: not below the shield).
fn staging_spot(set: &SiegeSet, from: Position, ground: impl Fn([f32; 3]) -> Option<[f32; 3]>) -> Option<Position> {
    let p = |x: f32, y: f32, z: f32| Position { x, y, z, heading: 0 };
    let gate = set.gates.iter().min_by(|a, b| p(a.x, a.y, a.z).distance(&from).total_cmp(&p(b.x, b.y, b.z).distance(&from)))?;
    let boss = set.bosses.first().map_or(p(gate.x, gate.y, gate.z), |b| p(b.x, b.y, b.z));
    let (dx, dy) = (gate.x - boss.x, gate.y - boss.y);
    let len = dx.hypot(dy).max(0.1);
    let (ux, uy) = (dx / len, dy / len);
    let mut off = STAGE_OFFSET;
    while off <= 90.0 {
        if let Some([gx, gy, gz]) = ground([gate.x + ux * off, gate.y + uy * off, gate.z]) {
            return Some(p(gx, gy, gz));
        }
        off += 10.0;
    }
    None
}

/// Whether to set out for an announced siege that starts at `starts` (`None`: we don't know when).
fn sets_out_early(starts: Option<Instant>, now: Instant) -> bool {
    starts.is_none_or(|t| now + EARLY >= t && now < t + EARLY_GRACE)
}

/// Whether to give up waiting for a siege: joined for `joined`, `past` its start, called off for `off`.
fn waited_in_vain(joined: Duration, past: Option<Duration>, off: Option<Duration>) -> bool {
    joined > EARLY_MOST || past.is_some_and(|d| d > EARLY_GRACE) || off.is_some_and(|d| d > EARLY_GRACE)
}

fn is_guard(abyss_type: &str) -> bool {
    matches!(abyss_type, "GUARD" | "DEFENDER")
}

/// What stands in the fortress and how near it notices us.
pub(super) fn siege_foes(quests: &QuestData, set: &SiegeSet) -> Vec<([f32; 3], f32)> {
    set.others
        .iter()
        .chain(&set.bosses)
        .filter_map(|n| {
            let t = quests.npc(n.npc);
            let watchful = t.is_none_or(|t| t.ai.starts_with("aggressive") || matches!(t.ai.as_str(), "siege_mine" | "fortress_protector"));
            watchful.then(|| ([n.x, n.y, n.z], aggro_reach(t)))
        })
        .filter(|(_, reach)| *reach > 0.0)
        .collect()
}

/// Where to gather outside `gate`: on the side away from the boss, under the open sky (`open`), out of
/// notice of all `foes`, on the shortest walk to the gate that `clear` lets through (no shield on it).
pub(super) fn gather_spot(
    nav: &NavMap,
    gate: [f32; 3],
    boss: [f32; 3],
    foes: &[([f32; 3], f32)],
    open: impl Fn(&[f32; 3]) -> bool,
    clear: impl Fn([f32; 3], &[[f32; 3]]) -> bool,
) -> Option<Position> {
    let (ux, uy) = (gate[0] - boss[0], gate[1] - boss[1]);
    let near: Vec<_> = foes.iter().filter(|(at, reach)| path_len(gate, &[*at]) <= GATHER_WALK + reach + GATHER_CLEAR).collect();
    let mut best: Option<(f32, [f32; 3])> = None;
    for r in (4..=20).map(|i| i as f32 * 10.0) {
        // (no shorter walk farther out)
        if best.is_some_and(|(len, _)| r >= len) {
            break;
        }
        for i in 0..24 {
            let a = i as f32 * std::f32::consts::TAU / 24.0;
            let (dx, dy) = (r * a.cos(), r * a.sin());
            if dx * ux + dy * uy <= 0.0 {
                continue;
            }
            for dz in [0.0, -20.0, 20.0] {
                let Some(q) = nav.nearest_ground([gate[0] + dx, gate[1] + dy, gate[2] + dz]) else { continue };
                if !open(&q) || near.iter().any(|(at, reach)| path_len(*at, &[q]) <= reach + GATHER_CLEAR) {
                    continue;
                }
                let Some(way) = nav.find_path(q, gate) else { continue };
                let len = path_len(q, &way);
                if (GATHER_FROM..=GATHER_WALK).contains(&len) && best.is_none_or(|(b, _)| len < b) && clear(q, &way) {
                    best = Some((len, q));
                }
            }
        }
    }
    best.map(|(_, [x, y, z])| Position { x, y, z, heading: 0 })
}

/// Whether those gathered set out: `here` of them, `coming` more on their way, `inside` gone before
/// them, the first waiting for `waited` (we count in `here`).
fn set_out(here: usize, coming: usize, inside: usize, waited: Duration) -> bool {
    if waited < GATHER_LEAST {
        return false;
    }
    if inside >= GATHER_JOIN && (here >= GATHER_JOIN || waited >= GATHER_JOIN_WAIT) {
        return true;
    }
    here * 3 >= (here + coming) * 2 || (here >= ENOUGH && waited >= GATHER_WAIT) || waited >= GATHER_MOST
}

/// What to go for first: the generator, unless it stands where the boss (`notice`: how near it notices
/// us) would be on whoever hits it, as at 1131 held by the Balaur (13 m): then the boss.
fn aims(set: &SiegeSet, notice: Option<f32>) -> [Role; 2] {
    let near = notice.filter(|n| *n > 0.0).unwrap_or(BOSS_NOTICE) + BOSS_MARGIN;
    let by_boss = set.generators.iter().any(|g| set.bosses.iter().any(|b| path_len([g.x, g.y, g.z], &[[b.x, b.y, b.z]]) <= near));
    if by_boss {
        [Role::Boss, Role::Generator]
    } else {
        [Role::Generator, Role::Boss]
    }
}

/// The part of `way` before `gate`, which stands in it.
fn up_to_gate(from: Position, way: &[[f32; 3]], gate: Position) -> Vec<[f32; 3]> {
    let mut a = from;
    let mut out = Vec::new();
    for &[x, y, z] in way {
        if off_way(gate, a, &[[x, y, z]], GATE_HEIGHT).is_some_and(|d| d <= GATE_NEAR) {
            break;
        }
        out.push([x, y, z]);
        a = Position { x, y, z, heading: 0 };
    }
    out.push([gate.x, gate.y, gate.z]);
    out
}

/// Whether `p` is on the side of `gate` away from the boss.
fn outside(p: Position, gate: Position, boss: Position) -> bool {
    (p.x - gate.x) * (gate.x - boss.x) + (p.y - gate.y) * (gate.y - boss.y) > 0.0
}

/// Whether the sky over a spot on the ground is open: no deadly shield above it.
pub(super) fn open_sky(shields: &[&aion_nav::Shield], g: &[f32; 3]) -> bool {
    shields.iter().all(|s| !s.crossed_by([g[0], g[1], g[2] + 1.0], [g[0], g[1], g[2] + 300.0]))
}

/// The fortress a shield mesh belongs to (`ShieldService.isShieldInsideLocation`): the one
/// whose FORT zone holds its middle, else one whose zone its box reaches into.
fn shield_fortress(forts: &HashMap<u32, Fortress>, map: u32, shield: &aion_nav::Shield) -> Option<u32> {
    let c = shield.center();
    let here = || forts.values().filter(|f| f.world == map);
    if let Some(f) = here().find(|f| f.inside(c[0], c[1], c[2])) {
        return Some(f.id);
    }
    here()
        .find(|f| {
            f.zone.as_ref().is_some_and(|z| {
                let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
                for q in &z.points {
                    for i in 0..2 {
                        lo[i] = lo[i].min(q[i]);
                        hi[i] = hi[i].max(q[i]);
                    }
                }
                (0..2).all(|i| shield.min[i] <= hi[i] && shield.max[i] >= lo[i]) && shield.min[2] <= z.top && shield.max[2] >= z.bottom
            })
        })
        .map(|f| f.id)
}

/// Whether a shield would kill someone of `race` (`race_id`): its fortress isn't theirs. One
/// of no fortress we know counts as deadly; whether the shield is up isn't known from afar.
fn shield_deadly(forts: &HashMap<u32, Fortress>, sieges: &HashMap<u32, SiegeLoc>, map: u32, shield: &aion_nav::Shield, race: u8) -> bool {
    !shield_fortress(forts, map, shield).is_some_and(|id| sieges.get(&id).is_some_and(|l| l.race == race))
}

/// How far `p` is from the way `corners` from `from`, on the ground, where that passes at most
/// `height` above or below it.
fn off_way(p: Position, from: Position, corners: &[[f32; 3]], height: f32) -> Option<f32> {
    let mut a = [from.x, from.y, from.z];
    let mut best: Option<f32> = None;
    for &b in corners {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len2 = dx * dx + dy * dy;
        let k = if len2 > 0.0 { (((p.x - a[0]) * dx + (p.y - a[1]) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
        if (a[2] + (b[2] - a[2]) * k - p.z).abs() <= height {
            let d = (a[0] + dx * k - p.x).hypot(a[1] + dy * k - p.y);
            best = Some(best.map_or(d, |c| c.min(d)));
        }
        a = b;
    }
    best
}

/// The living gate that stands in the way, the first one along it is the nearest to us; with no way
/// at all the nearest gate.
fn gate_in_way(seen: &[(u32, Role, Position)], me: Position, way: Option<&[[f32; 3]]>) -> Option<(u32, Role, Position)> {
    seen.iter()
        .filter(|(_, r, p)| *r == Role::Gate && way.is_none_or(|w| off_way(*p, me, w, GATE_HEIGHT).is_some_and(|d| d <= GATE_NEAR)))
        .min_by(|a, b| a.2.distance(&me).total_cmp(&b.2.distance(&me)))
        .copied()
}

/// The next stop with `left` m to go, `passed` being the last one passed, and whether we are at it:
/// stop `k` is `k * LEG` m before the target. `None`: straight on to the target.
fn next_stop(left: f32, passed: Option<u32>) -> Option<(u32, bool)> {
    let k = ((left / LEG) as u32).min(passed.map_or(u32::MAX, |p| p.saturating_sub(1)));
    (k > 0).then_some((k, left - k as f32 * LEG <= AT_STOP))
}

/// Whether to wait at a stop: `here` of the `force` are at it or past it (we count in both). At the
/// last stop `coming` more are on their way (0 at the others).
fn hold(force: usize, here: usize, coming: usize, waited: Duration) -> bool {
    (here < force.div_ceil(2).min(ENOUGH) && waited < STOP_WAIT) || (here < FEW && coming > 0 && waited < LAST_WAIT)
}

/// The way for the force: on foot, and at some fortresses down a hole in the courtyard on the way.
#[derive(Debug, Clone)]
struct March {
    corners: Vec<[f32; 3]>,
    /// The drop still ahead: how many of `corners` lead to it.
    leap: Option<(usize, Leap)>,
}

/// Where to look for a hole above the boss: this far from it, at the height of the gates.
const HOLE_RINGS: [f32; 4] = [6.0, 12.0, 20.0, 28.0];

/// The drop to the boss's hall where no walk leads there from the gate: at 1141 the ramp down starts
/// under a hole in the courtyard, 6.8 m below its edge. (`find_leap` from the gate looks at the edges
/// nearest the gate and the boss, and the hole is near neither.)
fn drop_in(nav: &NavMap, gate: [f32; 3], boss: [f32; 3]) -> Option<Leap> {
    if nav.find_path(gate, boss).is_some() {
        return None;
    }
    HOLE_RINGS
        .iter()
        .flat_map(|r| (0..8).map(move |i| (*r, i as f32 * std::f32::consts::FRAC_PI_4)))
        .filter_map(|(r, a)| nav.snap([boss[0] + r * a.cos(), boss[1] + r * a.sin(), gate[2] + 1.0]))
        .filter(|p| (p[2] - gate[2]).abs() <= 4.0 && nav.find_path(gate, *p).is_some())
        .find_map(|p| nav.find_leap(p, boss, &LeapLimits::default()))
        .map(|(_, leap)| leap)
}

/// The way from `from` to `to`, on foot or by `leap`.
fn march_way(nav: &NavMap, from: [f32; 3], to: [f32; 3], leap: Option<Leap>) -> Option<March> {
    if let Some(corners) = nav.find_path(from, to) {
        return Some(March { corners, leap: None });
    }
    let leap = leap?;
    let mut corners = nav.find_path(from, leap.from)?;
    corners.push(leap.from);
    let before = corners.len();
    corners.push(leap.to);
    corners.extend(nav.find_path(leap.to, to)?);
    Some(March { corners, leap: Some((before, leap)) })
}

/// The first `dist` m of the way.
fn stretch(from: Position, corners: &[[f32; 3]], dist: f32) -> Vec<[f32; 3]> {
    let mut a = [from.x, from.y, from.z];
    let mut left = dist;
    let mut out = Vec::new();
    for &b in corners {
        let d = path_len(a, &[b]);
        if d >= left {
            let k = if d > 0.0 { left / d } else { 0.0 };
            out.push([a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k, a[2] + (b[2] - a[2]) * k]);
            return out;
        }
        left -= d;
        out.push(b);
        a = b;
    }
    out
}

impl Bot<'_> {
    fn fortress(&self, loc: u32) -> Option<(Fortress, SiegeSet)> {
        let t = self.travel.as_ref()?;
        let f = t.data.siege.fortresses.get(&loc)?;
        let owner = self.world.sieges.get(&loc).and_then(|s| SiegeRace::from_id(s.race)).unwrap_or(SiegeRace::Balaur);
        let set = f.sets.get(&owner)?.clone();
        Some((f.clone(), set))
    }

    /// The fortress shields on this map that kill us: those of fortresses our race doesn't hold.
    pub(super) fn enemy_shields(&self) -> Vec<&aion_nav::Shield> {
        let Some(nav) = self.nav.as_ref() else { return Vec::new() };
        let map = self.world.world_id;
        let shields = nav.shields(map);
        if shields.is_empty() {
            return Vec::new();
        }
        let Some(t) = self.travel.as_ref() else { return shields.iter().collect() };
        let race = race_id(our_siege_race(self.race));
        shields.iter().filter(|s| shield_deadly(&t.data.siege.fortresses, &self.world.sieges, map, s, race)).collect()
    }

    /// Whether a path from `from` goes through such a shield.
    pub(super) fn shield_on(&self, from: Position, corners: &[[f32; 3]]) -> bool {
        self.enemy_shields().iter().any(|s| s.crossed_by_path([from.x, from.y, from.z], corners))
    }

    fn leave_siege(&mut self, why: &str) {
        if let Some(j) = self.siege.joined.take() {
            info!(loc = j.loc, why, deaths = j.deaths, minutes = j.joined.elapsed().as_secs() / 60, "leaving the siege");
            // (one not started yet: we may still join it once it has)
            let left = if j.early.is_some() { &mut self.siege.no_early } else { &mut self.siege.gave_up };
            left.insert(j.loc, Instant::now() + GAVE_UP_FOR);
            SIEGERS.lock().unwrap().remove(&self.world.me);
        }
    }

    /// No way to the Abyss from here: another try before long.
    fn no_way_to_siege(&mut self, why: &str) {
        let loc = self.siege.joined.as_ref().filter(|j| j.early.is_none()).map(|j| j.loc);
        self.leave_siege(why);
        if let Some(loc) = loc {
            self.siege.gave_up.insert(loc, Instant::now() + NO_WAY_FOR);
        }
    }

    fn report(&self, loc: u32) -> Sieger {
        let j = self.siege.joined.as_ref();
        let target = match &self.state {
            super::State::Attacking { target, .. } => Some(*target),
            _ => None,
        };
        let sets = self.travel.as_ref().and_then(|t| t.data.siege.fortresses.get(&loc)).map(|f| &f.sets);
        let is_boss = |npc: u32| sets.is_some_and(|s| s.values().any(|s| s.bosses.iter().any(|b| b.npc == npc)));
        let boss = self.world.npcs.values().find(|n| !n.dead && is_boss(n.info.template_id)).map(|n| n.info.object_id);
        Sieger {
            loc,
            race: self.race,
            map: self.world.world_id,
            at: self.world.position,
            level: self.my_level(),
            hp: if self.world.dead { 0 } else { self.world.hp_percent() },
            left: j.and_then(|j| j.left),
            boss: boss.filter(|id| target == Some(*id) || self.fighting_us(*id)),
            since: j.map_or_else(Instant::now, |j| j.since),
            waiting: j.filter(|j| !j.off).and_then(|j| j.staged),
            off: j.is_some_and(|j| j.off),
            kisk: self.kisk_carry(),
            attacker: super::player_attacker(&self.world, &self.blacklist).map(|(id, _)| id),
            seen: Instant::now(),
        }
    }

    /// Every step: once a second, tells the other bots on the siege where we are, and leaves a guard
    /// that isn't at us for the boss when it fights one of ours.
    pub(super) fn siege_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        let Some(loc) = self.joined_siege() else { return Ok(()) };
        if self.siege.reported.is_some_and(|t| t.elapsed() < REPORT_EVERY) {
            return Ok(());
        }
        self.siege.reported = Some(Instant::now());
        let report = self.report(loc);
        SIEGERS.lock().unwrap().insert(self.world.me, report);
        let target = match &self.state {
            super::State::Attacking { target, .. } => *target,
            super::State::Moving { goal: Goal::Attack(t), .. } => *t,
            _ => return Ok(()),
        };
        // (one that is at us stays ours; so does what isn't of the siege, players first of all)
        if !self.siege_target(target) || self.fighting_us(target) || self.skills.as_ref().is_some_and(|b| b.busy()) {
            return Ok(());
        }
        let Some((boss, pos)) = self.boss_call(loc).filter(|(id, _)| *id != target) else { return Ok(()) };
        self.stop_moving(s)?;
        self.attack_siege_npc(s, loc, boss, Role::Boss, pos)?;
        Ok(())
    }

    /// The boss, when it fights one of ours and we are near it on foot: at 1132 it is right below the
    /// courtyard, 231 m away. Not through a gate that still stands.
    fn boss_call(&self, loc: u32) -> Option<(u32, Position)> {
        if !self.siege.joined.as_ref().is_some_and(|j| j.off) {
            return None;
        }
        let (_, set) = self.fortress(loc)?;
        let me = self.world.position;
        let seen = self.siege_npcs(&set);
        let (id, _, pos) = seen.iter().copied().find(|(id, r, p)| *r == Role::Boss && p.distance(&me) <= BOSS_CALL && !self.blacklisted(*id))?;
        if !self.fighting_us(id) && !self.siege_allies(FORCE_RADIUS).iter().any(|(_, b)| b.boss == Some(id)) {
            return None;
        }
        let nav = self.nav_map()?;
        let start = [me.x, me.y, me.z];
        let way = nav.find_path(start, [pos.x, pos.y, pos.z])?;
        (path_len(start, &way) <= BOSS_CALL && gate_in_way(&seen, me, Some(&way)).is_none()).then_some((id, pos))
    }

    /// The living siege NPCs in sight that we can attack.
    fn siege_npcs(&self, set: &SiegeSet) -> Vec<(u32, Role, Position)> {
        let me = self.world.position;
        self.world
            .npcs
            .values()
            .filter(|n| !n.dead && n.info.is_attackable() && n.position.distance(&me) <= SIGHT)
            .filter_map(|n| role(set, n.info.template_id).map(|r| (n.info.object_id, r, n.position)))
            .collect()
    }

    /// Where our race gathers for `loc`: the first of us at the fortress's map picks the gate nearest to
    /// it, not the one the other race's bots gather at where there is another.
    fn muster_spot(&self, loc: u32, set: &SiegeSet) -> Option<Position> {
        let me = self.world.position;
        let owner = self.world.sieges.get(&loc).and_then(|s| SiegeRace::from_id(s.race)).unwrap_or(SiegeRace::Balaur);
        let ours = our_siege_race(self.race);
        let key = (loc, owner, ours);
        let mut musters = MUSTERS.lock().unwrap_or_else(|e| e.into_inner());
        musters.retain(|_, m| m.made.elapsed() < GAVE_UP_FOR);
        let mut avoid = Vec::new();
        if let Some(m) = musters.get(&key) {
            // the first one there sees a monster by it: elsewhere (later they come after us, and die)
            let first = m.spot.distance(&me) <= STAGED * 2.0 && !self.siege_allies(FORCE_RADIUS).iter().any(|(_, b)| b.waiting.is_some());
            let found = first.then(|| self.watching(m.spot)).flatten().filter(|_| m.avoid.len() < GATHER_MOVES);
            let Some(found) = found else { return Some(m.spot) };
            avoid = m.avoid.clone();
            avoid.push(found);
        }
        let taken = musters.iter().find(|((l, _, r), _)| *l == loc && *r != ours).map(|(_, m)| m.gate);
        let nav = self.nav_map()?;
        let shields = self.enemy_shields();
        let quests = &self.travel.as_ref()?.data.quests;
        let mut foes = siege_foes(quests, set);
        foes.extend(self.foes_here().map(|f| notice_ranges(&f)).unwrap_or_default());
        foes.extend(avoid.iter().copied());
        let at = |b: &SiegeSpawn| [b.x, b.y, b.z];
        let boss = at(set.bosses.first()?);
        let mut gates: Vec<usize> = (0..set.gates.len()).collect();
        let far = |i: &usize| path_len([me.x, me.y, me.z], &[at(&set.gates[*i])]);
        gates.sort_by(|a, b| (taken == Some(*a)).cmp(&(taken == Some(*b))).then(far(a).total_cmp(&far(b))));
        let found = gates.iter().find_map(|&i| {
            gather_spot(&nav, at(&set.gates[i]), boss, &foes, |g| open_sky(&shields, g), |from, way| shields.iter().all(|s| !s.crossed_by_path(from, way))).map(|p| (i, p))
        });
        // (nowhere is safe, as may be at an upper fortress: right outside the gate)
        let (gate, spot) = found.or_else(|| staging_spot(set, me, |p| nav.nearest_ground(p).filter(|g| open_sky(&shields, g))).map(|p| (gates[0], p)))?;
        info!(loc, gate, ?spot, safe = found.is_some(), moved = avoid.len(), "siege: where our race gathers");
        musters.insert(key, Muster { gate, spot, made: Instant::now(), avoid, sent: None });
        Some(spot)
    }

    /// A monster in sight that would notice us at `spot` (not one after us already).
    fn watching(&self, spot: Position) -> Option<([f32; 3], f32)> {
        self.world
            .npcs
            .values()
            .filter(|n| !n.dead && !n.info.player && n.info.is_attackable() && !self.fighting_us(n.info.object_id))
            .map(|n| (n.position, self.reach_of(n)))
            .find(|(p, reach)| *reach > 0.0 && p.distance(&spot) <= reach + GATHER_NEAR)
            .map(|(p, reach)| ([p.x, p.y, p.z], reach))
    }

    /// At the gathering place: whether to go on to the gate now. One clock for all, the first one's who
    /// waits there, and when one says so everybody there goes.
    fn sets_out(&self, loc: u32, arrived: Instant) -> bool {
        let owner = self.world.sieges.get(&loc).and_then(|s| SiegeRace::from_id(s.race)).unwrap_or(SiegeRace::Balaur);
        let key = (loc, owner, our_siege_race(self.race));
        if MUSTERS.lock().unwrap_or_else(|e| e.into_inner()).get(&key).and_then(|m| m.sent).is_some_and(|t| arrived <= t) {
            return true;
        }
        let map = self.world.world_id;
        let others: Vec<Sieger> = {
            let siegers = SIEGERS.lock().unwrap();
            siegers.iter().filter(|(id, b)| **id != self.world.me && b.loc == loc && b.race == self.race && b.hp > 0 && b.seen.elapsed() < REPORT_FRESH).map(|(_, b)| *b).collect()
        };
        let waiting: Vec<Instant> = others.iter().filter_map(|b| b.waiting).collect();
        let inside = others.iter().filter(|b| b.off && b.map == map).count();
        let coming = others.iter().filter(|b| !b.off && b.waiting.is_none() && (b.map == map || b.since.elapsed() < COMING_FOR)).count();
        let here = waiting.len() + 1;
        let waited = waiting.iter().copied().chain([arrived]).min().unwrap_or(arrived).elapsed();
        if !set_out(here, coming, inside, waited) {
            return false;
        }
        info!(loc, here, coming, inside, waited_s = waited.as_secs(), "siege: to the gate together");
        if let Some(m) = MUSTERS.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&key) {
            m.sent = Some(Instant::now());
        }
        true
    }

    /// The other members of our party on this siege: who, and what they can do about a kisk.
    pub(super) fn siege_team(&self, loc: u32) -> Vec<(u32, Carry)> {
        let Some(g) = self.world.group.as_ref() else { return Vec::new() };
        let siegers = SIEGERS.lock().unwrap();
        siegers.iter().filter(|(id, b)| g.members.contains_key(id) && b.loc == loc && b.seen.elapsed() < REPORT_FRESH).map(|(id, b)| (*id, b.kisk)).collect()
    }

    /// The map of our siege while it goes on (or is about to start), and the fortress isn't ours.
    pub(super) fn siege_goes_on(&self) -> Option<u32> {
        let j = self.siege.joined.as_ref()?;
        let st = self.world.sieges.get(&j.loc).filter(|st| (st.vulnerable || j.early.is_some()) && st.race != race_id(our_siege_race(self.race)))?;
        self.travel.as_ref()?.data.siege.fortresses.get(&st.id).map(|f| f.world)
    }

    /// When the announced sieges start, as far as any of our bots was told.
    fn sieges_start(&self) -> Option<Instant> {
        let mut known = NEXT_STATE_AT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = self.world.next_siege_state_at {
            *known = Some(known.map_or(t, |k| k.max(t)));
        }
        // (a newer one comes every hour; none did: we know nothing any more)
        known.filter(|t| t.elapsed() < Duration::from_secs(3600))
    }

    /// Where we wait for the siege of `loc` to start: off the gate our race gathers at.
    fn waiting_spot(&self, loc: u32, set: &SiegeSet) -> Option<Position> {
        self.muster_spot(loc, set)?;
        let owner = self.world.sieges.get(&loc).and_then(|s| SiegeRace::from_id(s.race)).unwrap_or(SiegeRace::Balaur);
        let ours = our_siege_race(self.race);
        let gate = {
            let mut musters = MUSTERS.lock().unwrap_or_else(|e| e.into_inner());
            let m = musters.get_mut(&(loc, owner, ours))?;
            // (still the same place when the siege has started)
            m.made = Instant::now();
            m.gate
        };
        let key = (loc, gate, ours);
        let mut places = WAITING.lock().unwrap_or_else(|e| e.into_inner());
        let mut avoid = Vec::new();
        if let Some(w) = places.get(&key) {
            let near = w.spot.filter(|p| p.distance(&self.world.position) <= STAGED * 2.0);
            let Some(found) = near.and_then(|p| self.watching(p)).filter(|_| w.avoid.len() < EARLY_MOVES) else { return w.spot };
            avoid = w.avoid.clone();
            avoid.push(found);
        }
        let nav = self.nav_map()?;
        let shields = self.enemy_shields();
        let data = &self.travel.as_ref()?.data;
        let mut foes = siege_foes(&data.quests, set);
        foes.extend(self.foes_here().map(|f| notice_ranges(&f)).unwrap_or_default());
        foes.extend(avoid.iter().copied());
        let map = self.world.world_id;
        let forts: Vec<_> = data.siege.fortresses.values().filter(|f| f.world == map).filter_map(|f| f.zone.as_ref()).collect();
        let g = set.gates.get(gate)?;
        let started = Instant::now();
        let spot = kisk::early_spot(
            &nav,
            [g.x, g.y, g.z],
            &foes,
            &forts,
            |p| !data.siege.kisk_forbidden(map, p[0], p[1], p[2]),
            |g| open_sky(&shields, g),
            |from, way| shields.iter().all(|s| !s.crossed_by_path(from, way)),
        );
        info!(loc, gate, ?spot, moved = avoid.len(), ms = started.elapsed().as_millis() as u64, "siege: where our race waits for it to start");
        places.insert(key, Waiting { spot, avoid });
        spot
    }

    /// The siege hasn't started: to a place outside the FORT zones, a kisk there, and wait.
    fn early_step(&mut self, s: &Session, loc: u32, set: &SiegeSet, world: u32) -> Result<bool, ClientError> {
        let now = Instant::now();
        let announced = self.world.sieges.get(&loc).is_some_and(|st| st.next_state == 1);
        let past = self.sieges_start().map(|t| now.saturating_duration_since(t));
        let Some(j) = self.siege.joined.as_mut() else { return Ok(false) };
        let Some(e) = j.early.as_mut() else { return Ok(false) };
        e.off = if announced { None } else { Some(e.off.unwrap_or(now)) };
        if waited_in_vain(now.duration_since(j.joined), past, e.off.map(|t| now.duration_since(t))) {
            self.leave_siege("the siege didn't start");
            return Ok(false);
        }
        if self.player_led() {
            self.leave_siege("with a player before the siege");
            return Ok(false);
        }
        if self.world.world_id != world {
            return self.travel_to_siege(s, world);
        }
        let Some(spot) = self.waiting_spot(loc, set) else {
            self.leave_siege("nowhere to wait for the siege");
            return Ok(false);
        };
        let was_there = self.siege.joined.as_ref().and_then(|j| j.early).is_some_and(|e| e.there);
        let there = self.world.position.distance(&spot) <= if was_there { STAGED } else { GATHER_NEAR };
        if self.kisk_step(s, loc, true, spot, there)? {
            return Ok(true);
        }
        if !there {
            debug!(loc, ?spot, "siege: going to wait for it to start");
            self.move_to(s, spot, 0.0, Goal::Siege { loc, on_foot: false })?;
            if self.on_the_way() {
                return Ok(true);
            }
            if !self.dares.refused {
                self.leave_siege("the waiting place is out of reach");
            }
            return Ok(false);
        }
        if !was_there {
            info!(loc, ?spot, starts_in_s = self.sieges_start().map(|t| t.saturating_duration_since(now).as_secs()), "siege: waiting for it to start");
        }
        if let Some(e) = self.siege.joined.as_mut().and_then(|j| j.early.as_mut()) {
            e.there = true;
        }
        self.state = super::State::Idle { until: now + Duration::from_secs(2) };
        Ok(true)
    }

    /// The other bots of our race on our siege, alive and within `radius` of us, by object id.
    fn siege_allies(&self, radius: f32) -> Vec<(u32, Sieger)> {
        let Some(loc) = self.joined_siege() else { return Vec::new() };
        let me = self.world.position;
        let siegers = SIEGERS.lock().unwrap();
        siegers
            .iter()
            .filter(|(id, b)| **id != self.world.me && b.loc == loc && b.race == self.race && b.map == self.world.world_id && b.hp > 0)
            .filter(|(_, b)| b.seen.elapsed() < REPORT_FRESH && b.at.distance(&me) <= radius)
            .map(|(id, b)| (*id, *b))
            .collect()
    }

    /// Level and HP of the bots on our siege within `radius` that aren't in our group (`pvp`).
    pub(super) fn siege_strength(&self, radius: f32) -> Vec<(u8, u32)> {
        let member = |id: &u32| self.world.group.as_ref().is_some_and(|g| g.members.contains_key(id));
        self.siege_allies(radius).iter().filter(|(id, _)| !member(id)).map(|(_, b)| (b.level, b.hp)).collect()
    }

    /// The siege NPC we are going for: worth any walk, guards or not.
    pub(super) fn siege_target(&self, id: u32) -> bool {
        self.siege.joined.as_ref().is_some_and(|j| j.fighting == Some(id))
    }

    /// An enemy player hitting a bot near us, when the odds are with us (`--pvp`).
    fn ally_attacker(&self) -> Option<(u32, Position)> {
        if !self.pvp.enabled() {
            return None;
        }
        let me = self.world.position;
        let (id, at) = self.siege_allies(HELP_RADIUS).iter().filter_map(|(_, b)| b.attacker).find_map(|id| {
            let n = self.world.npcs.get(&id)?;
            (n.info.is_enemy_player() && !n.dead && n.position.distance(&me) <= HELP_RADIUS && !self.blacklisted(id)).then_some((id, n.position))
        })?;
        self.pvp_favours_us().then_some((id, at))
    }

    /// A siege to join or go on with. True when it gave us something to do.
    pub(super) fn siege_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let now = Instant::now();
        if self.joined_siege().is_none() && !self.join_siege(now) {
            return Ok(false);
        }
        let Some(loc) = self.joined_siege() else { return Ok(false) };
        let Some((fort, set)) = self.fortress(loc) else {
            self.leave_siege("no data");
            return Ok(false);
        };
        let state = self.world.sieges.get(&loc).copied();
        let race = our_siege_race(self.race);
        let vulnerable = state.is_some_and(|st| st.vulnerable);
        let early = self.siege.joined.as_ref().is_some_and(|j| j.early.is_some());
        if !vulnerable && !early {
            self.leave_siege("the siege is over");
            return Ok(false);
        }
        if state.is_some_and(|st| st.race == race_id(race)) {
            self.leave_siege("the fortress is ours");
            return Ok(false);
        }
        if let (true, true, Some(j)) = (vulnerable, early, self.siege.joined.as_mut()) {
            info!(loc, waited_min = j.joined.elapsed().as_secs() / 60, "siege: it has started");
            (j.early, j.since) = (None, now);
        }
        // (back at a kisk we are in the fight again within a minute)
        let holds = self.kisk_holds();
        let j = self.siege.joined.as_ref().unwrap();
        if j.deaths >= MAX_DEATHS && !holds {
            self.leave_siege("too many deaths");
            return Ok(false);
        }
        if j.last_target.is_some_and(|t| t.elapsed() > NO_TARGET_FOR) {
            self.leave_siege("no target for 20 min");
            return Ok(false);
        }
        if self.travel.as_ref().is_some_and(|t| t.data.travel.is_instance(self.world.world_id)) {
            return Ok(false);
        }
        if !vulnerable {
            return self.early_step(s, loc, &set, fort.world);
        }
        // to Reshanta first, one teleport or portal per map
        if self.world.world_id != fort.world {
            return self.travel_to_siege(s, fort.world);
        }
        let me = self.world.position;
        let j = self.siege.joined.as_ref().unwrap();
        let (staged, off) = (j.staged, j.off);
        if !off {
            // outside first, all together and out of the guards' notice
            let Some(spot) = self.muster_spot(loc, &set) else {
                warn!(loc, "no staging spot outside the gates");
                self.leave_siege("no staging spot");
                return Ok(false);
            };
            let away = me.distance(&spot) > if staged.is_some() { STAGED } else { GATHER_NEAR };
            // a kisk of ours to bind to, to buy or (once here) to place, while the others gather
            if self.kisk_step(s, loc, false, spot, !away)? {
                return Ok(true);
            }
            if away {
                debug!(loc, ?spot, "siege: going to the gathering place");
                self.move_to(s, spot, 0.0, Goal::Siege { loc, on_foot: false })?;
                if self.on_the_way() {
                    return Ok(true);
                }
                // (too dangerous for now: something else meanwhile)
                if !self.dares.refused {
                    self.leave_siege("the gate is out of reach");
                }
                return Ok(false);
            }
            let j = self.siege.joined.as_mut().unwrap();
            // (waiting for the others isn't having nothing to do)
            j.last_target = Some(now);
            if staged.is_none() {
                j.staged = Some(now);
                info!(loc, ?spot, "siege: at the gathering place");
                let report = self.report(loc);
                SIEGERS.lock().unwrap().insert(self.world.me, report);
            }
        }
        // an enemy player at one of ours
        if let Some((id, pos)) = self.ally_attacker() {
            debug!(player = id, "siege: helping a bot under attack");
            self.engage(s, id, pos)?;
            return Ok(true);
        }
        if let (false, Some(arrived)) = (off, self.siege.joined.as_ref().and_then(|j| j.staged)) {
            if !self.sets_out(loc, arrived) {
                self.state = super::State::Idle { until: now + Duration::from_secs(2) };
                return Ok(true);
            }
            self.siege.joined.as_mut().unwrap().off = true;
        }
        let seen = self.siege_npcs(&set);
        self.march(s, loc, &set, &seen)
    }

    /// From outside the gate to the boss, with the others: through the gate, past the guards, to
    /// the generator, then the boss. What we found no way to is left out for a while (`blacklist`).
    fn march(&mut self, s: &Session, loc: u32, set: &SiegeSet, seen: &[(u32, Role, Position)]) -> Result<bool, ClientError> {
        let now = Instant::now();
        let me = self.world.position;
        let wait = |secs| super::State::Idle { until: now + Duration::from_secs(secs) };
        let open: Vec<(u32, Role, Position)> = seen.iter().filter(|(id, ..)| !self.blacklisted(*id)).copied().collect();
        let nav = self.nav_map();
        let (mut goal, mut to, mut way) = (None, None, None);
        let notice = set.bosses.first().and_then(|b| self.travel.as_ref()?.data.quests.npc(b.npc)).map(|t| aggro_reach(Some(t)));
        for role in aims(set, notice) {
            // (the boss isn't in sight from everywhere: its spot then)
            let spot = || set.bosses.first().filter(|_| role == Role::Boss).map(|b| Position { x: b.x, y: b.y, z: b.z, heading: 0 });
            let seen = open.iter().filter(|(_, r, _)| *r == role).min_by(|a, b| a.2.distance(&me).total_cmp(&b.2.distance(&me))).copied();
            let Some(p) = seen.map(|(.., p)| p).or_else(spot) else { continue };
            (goal, to) = (seen, Some((role, p)));
            way = nav.as_ref().and_then(|n| {
                let leap = if role == Role::Boss { self.drop_to_boss(n, loc, set) } else { None };
                march_way(n, [me.x, me.y, me.z], [p.x, p.y, p.z], leap)
            });
            // (1131 in a player race's hands: the generator stands behind a shield, straight to the boss)
            if way.as_ref().is_some_and(|w| self.shield_on(me, &w.corners)) {
                way = None;
            }
            if way.is_some() {
                break;
            }
        }
        let Some((role, to)) = to else { return Ok(false) };
        if let Some((id, role, pos)) = gate_in_way(seen, me, way.as_ref().map(|w| w.corners.as_slice())) {
            // the guards on this side of it first
            let before = up_to_gate(me, way.as_ref().map_or(&[][..], |w| &w.corners), pos);
            let boss = set.bosses.first().map_or(to, |b| Position { x: b.x, y: b.y, z: b.z, heading: 0 });
            if let Some((id, role, pos)) = self.guard_by(&open, &before, |p| outside(p, pos, boss)) {
                return self.attack_siege_npc(s, loc, id, role, pos);
            }
            if self.blacklisted(id) {
                self.state = wait(2);
                return Ok(true);
            }
            return self.attack_siege_npc(s, loc, id, role, pos);
        }
        // the boss fights one of ours: all on it (what is at us was fought first, `next_threat`)
        if let Some((id, pos)) = self.boss_call(loc) {
            return self.attack_siege_npc(s, loc, id, Role::Boss, pos);
        }
        if let Some(March { corners: way, leap }) = way {
            let left = path_len([me.x, me.y, me.z], &way);
            let passed = self.siege.joined.as_ref().and_then(|j| j.passed).filter(|(r, _)| *r == role).map(|(_, k)| k);
            if let Some(j) = self.siege.joined.as_mut() {
                j.left = Some((role, left));
            }
            let mut stop = next_stop(left, passed);
            if let Some((k, true)) = stop {
                let allies = self.siege_allies(FORCE_RADIUS);
                let here = allies.iter().filter(|(_, b)| b.at.distance(&me) <= TOGETHER || b.left.is_some_and(|(r, l)| r == role && l < left)).count();
                let coming = if k == 1 { self.siege_allies(LAST_REACH).len().saturating_sub(here) } else { 0 };
                let j = self.siege.joined.as_mut().unwrap();
                let since = j.waiting.filter(|(w, _)| *w == k).map_or(now, |(_, t)| t);
                if hold(allies.len() + 1, here + 1, coming, now.duration_since(since)) {
                    if j.waiting.is_none_or(|(w, _)| w != k) {
                        debug!(loc, ?role, left, here = here + 1, force = allies.len() + 1, coming, "siege: waiting for the others");
                    }
                    j.waiting = Some((k, since));
                    // (waiting for the others isn't having nothing to do)
                    j.last_target = Some(now);
                    self.state = wait(1);
                    return Ok(true);
                }
                info!(loc, ?role, left, here = here + 1, force = allies.len() + 1, waited_s = now.duration_since(since).as_secs(), "siege: going on together");
                j.waiting = None;
                j.passed = Some((role, k));
                stop = next_stop(left, Some(k));
            }
            // guards along the next stretch first
            // (up to the drop, if that comes first)
            let mut dist = stop.map_or(left, |(k, _)| left - k as f32 * LEG);
            let drop = leap.filter(|(n, _)| path_len([me.x, me.y, me.z], &way[..*n]) <= dist);
            if let Some((n, _)) = drop {
                dist = path_len([me.x, me.y, me.z], &way[..n]);
            }
            let next = stretch(me, &way, dist);
            let guard = self.guard_by(&open, &next, |_| true);
            if let Some((id, role, pos)) = guard {
                return self.attack_siege_npc(s, loc, id, role, pos);
            }
            if let (Some((n, leap)), Some(nav)) = (drop.filter(|(_, l)| !self.leap_refused(l)), nav.as_ref()) {
                debug!(loc, ?role, from = ?leap.from, to = ?leap.to, "siege: down to the boss's hall");
                self.walk_then_leap(s, nav, me, way[..n].to_vec(), leap, None)?;
                return Ok(true);
            }
            if let (Some(_), Some(&[x, y, z])) = (stop, next.last()) {
                self.move_to(s, Position { x, y, z, heading: 0 }, 2.0, Goal::Siege { loc, on_foot: true })?;
                if self.on_the_way() {
                    return Ok(true);
                }
                // (a leg that doesn't work: straight for the target)
            }
        }
        match goal {
            Some((id, role, pos)) => self.attack_siege_npc(s, loc, id, role, pos),
            None => {
                if me.distance(&to) >= 20.0 {
                    self.move_to(s, to, 10.0, Goal::Siege { loc, on_foot: true })?;
                }
                if !self.on_the_way() {
                    self.state = wait(3);
                }
                Ok(true)
            }
        }
    }

    fn drop_to_boss(&self, nav: &NavMap, loc: u32, set: &SiegeSet) -> Option<Leap> {
        let (gate, boss) = (set.gates.first()?, set.bosses.first()?);
        *DROPS.lock().unwrap().entry(loc).or_insert_with(|| drop_in(nav, [gate.x, gate.y, gate.z], [boss.x, boss.y, boss.z]))
    }

    /// The nearest guard by the way `next` from here that `there` lets through.
    fn guard_by(&self, open: &[(u32, Role, Position)], next: &[[f32; 3]], there: impl Fn(Position) -> bool) -> Option<(u32, Role, Position)> {
        let me = self.world.position;
        open.iter()
            .filter(|(id, r, p)| *r == Role::Guard && self.is_guard(*id) && there(*p) && off_way(*p, me, next, GUARD_HEIGHT).is_some_and(|d| d <= GUARD_NEAR))
            .min_by(|a, b| a.2.distance(&me).total_cmp(&b.2.distance(&me)))
            .copied()
    }

    /// Guards and defenders (gallowglasses, snipers), not the gate stones, merchants and artifacts that
    /// spawn with them.
    fn is_guard(&self, id: u32) -> bool {
        let Some(n) = self.world.npcs.get(&id) else { return false };
        self.travel.as_ref().and_then(|t| t.data.quests.npc(n.info.template_id)).is_some_and(|t| is_guard(&t.abyss_type))
    }

    fn attack_siege_npc(&mut self, s: &Session, loc: u32, id: u32, role: Role, pos: Position) -> Result<bool, ClientError> {
        let j = self.siege.joined.as_mut().unwrap();
        if j.fighting != Some(id) {
            info!(loc, target = id, ?role, "siege: attacking");
            j.fighting = Some(id);
        }
        self.engage(s, id, pos)?;
        if self.blacklisted(id) {
            debug!(loc, target = id, ?role, "siege: out of reach, the next one");
        } else if let Some(j) = self.siege.joined.as_mut() {
            j.last_target = Some(Instant::now());
        }
        Ok(true)
    }

    fn joined_siege(&self) -> Option<u32> {
        self.siege.joined.as_ref().map(|j| j.loc)
    }

    /// The siege to join now, if any (see `pick_fortress`), and whether a group member is on it.
    fn siege_to_join(&self, now: Instant) -> Option<(u32, bool)> {
        if self.world.sieges.is_empty() || !self.is_daeva() || self.world.dead {
            return None;
        }
        let t = self.travel.as_ref()?;
        let forts = &t.data.siege.fortresses;
        let members_on: Vec<u32> = {
            let siegers = SIEGERS.lock().unwrap();
            self.world.group.as_ref().map(|g| g.members.values().filter(|m| m.online).filter_map(|m| siegers.get(&m.info.object_id).map(|b| b.loc)).collect()).unwrap_or_default()
        };
        let pick = |not: &HashMap<u32, Instant>, soon| {
            pick_fortress(&self.world.sieges, forts, our_siege_race(self.race), self.my_level(), self.siege.test, not, &members_on, self.world.world_id, self.world.position, now, soon)
        };
        // one that is about to start, when no other goes on (a player leading us decides themselves)
        let soon = || (!self.player_led() && sets_out_early(self.sieges_start(), now)).then(|| pick(&self.siege.no_early, true)).flatten();
        let loc = pick(&self.siege.gave_up, false).or_else(soon)?;
        Some((loc, members_on.contains(&loc)))
    }

    /// The map of the siege we are on, or could join.
    pub(super) fn siege_map(&self) -> Option<u32> {
        let loc = self.joined_siege().or_else(|| self.siege_to_join(Instant::now()).map(|(loc, _)| loc))?;
        self.travel.as_ref()?.data.siege.fortresses.get(&loc).map(|f| f.world)
    }

    /// Off the siege, free to join it again (the player leading us went elsewhere).
    pub(super) fn drop_siege(&mut self, why: &str) {
        if let Some(loc) = self.joined_siege() {
            self.leave_siege(why);
            self.siege.gave_up.remove(&loc);
        }
    }

    /// Joins one, when its turn has come.
    fn join_siege(&mut self, now: Instant) -> bool {
        let Some((loc, with_group)) = self.siege_to_join(now) else { return false };
        let level = self.my_level();
        // a job (`jobs`): after the quest, or once it has waited long enough (a siege lasts an hour)
        // (never a short detour: a fortress is a long way, or another map; at once with the player
        // leading us, `siege_with_leader`)
        let ask = Ask { on_quest: self.on_quest(), distance: f32::MAX, must: self.siege.test || self.player_led() };
        if !self.jobs.ask(JobKind::Siege, now, ask) {
            return false;
        }
        let early = self.world.sieges.get(&loc).is_some_and(|st| !st.vulnerable);
        info!(loc, level, test = self.siege.test, with_group, early, "joining the siege");
        self.kisk.new_siege();
        Stats::inc(&self.stats.siege_joins);
        self.siege.joined = Some(Joined { loc, joined: now, deaths: 0, last_target: None, staged: None, off: false, since: now, fighting: None, passed: None, waiting: None, left: None, early: early.then(Early::default) });
        SIEGERS.lock().unwrap().insert(self.world.me, self.report(loc));
        true
    }

    /// One teleport or portal towards the Abyss (`ways`).
    fn travel_to_siege(&mut self, s: &Session, map: u32) -> Result<bool, ClientError> {
        let Some(brain) = self.brain.take() else {
            self.leave_siege("no travel planner");
            return Ok(false);
        };
        let trip = self.travel_towards(s, &brain, map, |w, closed| brain.route_errand_but(w, &[map], closed));
        self.brain = Some(brain);
        match trip? {
            Trip::Going => return Ok(true),
            // (something else meanwhile)
            Trip::Dangerous => {}
            Trip::NoWay { closed: false } => self.no_way_to_siege("no way to the Abyss (level 25 and the Abyss entry quests)"),
            Trip::NoWay { closed: true } => self.no_way_to_siege("every teleporter or portal is out of reach"),
        }
        Ok(false)
    }

    /// A Goal::Siege walk or flight that found no way: give that siege up.
    /// (Not one inside the fortress, `march` goes on to something else.)
    pub(super) fn siege_unreachable(&mut self, loc: u32, on_foot: bool) {
        if !on_foot && self.joined_siege() == Some(loc) {
            self.leave_siege("out of reach");
        }
    }

    /// An NPC died: count it when it was the siege NPC we went for.
    pub(super) fn on_siege_npc_died(&mut self, id: u32) {
        if let Some(j) = self.siege.joined.as_mut() {
            if j.fighting == Some(id) {
                j.fighting = None;
                Stats::inc(&self.stats.siege_kills);
                info!(loc = j.loc, target = id, "siege: target down");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aion_data::{Prism, QuestRace};

    fn p(x: f32, y: f32, z: f32) -> Position {
        Position { x, y, z, heading: 0 }
    }

    fn spawn(npc: u32, x: f32, y: f32) -> SiegeSpawn {
        SiegeSpawn { npc, x, y, z: 100.0, static_id: None }
    }

    /// A square fortress 100 m wide around (0, 0), gates at x ±50, boss in the middle.
    fn fort(id: u32, boss_level: u8) -> Fortress {
        let set = SiegeSet { bosses: vec![spawn(1, 0.0, 0.0)], gates: vec![spawn(2, 50.0, 0.0), spawn(2, -50.0, 0.0)], generators: vec![spawn(3, 10.0, 0.0)], others: vec![spawn(4, 20.0, 0.0)] };
        Fortress {
            id,
            world: 400010000,
            zone: Some(Prism { points: vec![[-50.0, -50.0], [50.0, -50.0], [50.0, 50.0], [-50.0, 50.0]], bottom: 0.0, top: 300.0 }),
            sets: HashMap::from([(SiegeRace::Balaur, set)]),
            boss_level,
        }
    }

    fn loc(id: u32, race: u8, vulnerable: bool) -> SiegeLoc {
        SiegeLoc { id, legion_id: 0, race, vulnerable, can_teleport: false, next_state: 0 }
    }

    #[test]
    fn joins_open_lower_fortresses_of_others() {
        let now = Instant::now();
        let forts = HashMap::from([(1131, fort(1131, 40)), (1211, fort(1211, 50))]);
        let sieges = HashMap::from([(1131, loc(1131, 2, true)), (1211, loc(1211, 2, true))]);
        let none = HashMap::new();
        let pick = |level, test, gave: &HashMap<u32, Instant>, members: &[u32]| pick_fortress(&sieges, &forts, SiegeRace::Elyos, level, test, gave, members, 400010000, p(0.0, 0.0, 0.0), now, false);
        assert_eq!(pick(30, false, &none, &[]), Some(1131));
        assert_eq!(pick(29, false, &none, &[]), None, "too low");
        // the test flag takes any, the upper one too
        assert!(pick(10, true, &none, &[]).is_some());
        assert_eq!(pick(40, false, &HashMap::from([(1131, now + GAVE_UP_FOR)]), &[]), None, "given up");
        assert_eq!(pick(40, false, &HashMap::from([(1131, now)]), &[]), Some(1131), "long enough ago");
        // a group member's siege comes first, whatever our level
        assert_eq!(pick(26, false, &none, &[1211]), Some(1211));
        // not under siege, or ours already
        let closed = HashMap::from([(1131, loc(1131, 2, false))]);
        assert_eq!(pick_fortress(&closed, &forts, SiegeRace::Elyos, 40, false, &none, &[], 0, p(0.0, 0.0, 0.0), now, false), None);
        let ours = HashMap::from([(1131, loc(1131, 0, true))]);
        assert_eq!(pick_fortress(&ours, &forts, SiegeRace::Elyos, 40, false, &none, &[], 0, p(0.0, 0.0, 0.0), now, false), None);
    }

    /// Announced sieges: only those, half an hour before (or at once, not knowing when), and not for ever.
    #[test]
    fn announced_sieges() {
        let now = Instant::now();
        let min = |m: u64| Duration::from_secs(m * 60);
        let forts: HashMap<u32, Fortress> = [(1131, fort(1131, 40)), (1132, fort(1132, 40)), (1141, fort(1141, 40))].into();
        let soon = |id, race| SiegeLoc { next_state: 1, ..loc(id, race, false) };
        let sieges: HashMap<u32, SiegeLoc> = [(1131, loc(1131, 2, false)), (1132, soon(1132, 0)), (1141, soon(1141, 2))].into();
        let none = HashMap::new();
        let pick = |not: &HashMap<u32, Instant>, soon| pick_fortress(&sieges, &forts, SiegeRace::Elyos, 40, false, not, &[], 400010000, p(0.0, 0.0, 0.0), now, soon);
        assert_eq!(pick(&none, false), None, "none under siege");
        assert_eq!(pick(&none, true), Some(1141), "1132 is ours, 1131 not announced");
        assert_eq!(pick(&[(1141, now + min(5))].into(), true), None);
        assert!(!sets_out_early(Some(now + min(31)), now) && sets_out_early(Some(now + min(30)), now) && sets_out_early(None, now));
        assert!(sets_out_early(Some(now), now + min(1)) && !sets_out_early(Some(now), now + min(5)), "it should have started");
        assert!(!waited_in_vain(min(32), Some(min(0)), Some(min(1))));
        assert!(waited_in_vain(min(36), Some(min(6)), None) && waited_in_vain(min(20), None, Some(min(6))) && waited_in_vain(min(71), None, None));
    }

    #[test]
    fn only_the_gate_in_the_way() {
        let me = p(80.0, 0.0, 100.0);
        let gate = (10, Role::Gate, p(50.0, 0.0, 100.0));
        let other_gate = (14, Role::Gate, p(-50.0, 0.0, 100.0));
        let generator = (11, Role::Generator, p(10.0, 0.0, 100.0));
        let boss = (12, Role::Boss, p(0.0, 0.0, 60.0));
        let seen = [boss, generator, other_gate, gate];
        let way = [[10.0, 0.0, 100.0]];
        assert_eq!(gate_in_way(&seen, me, Some(&way)).map(|t| t.0), Some(10));
        // ours is down: the one on the far side doesn't stop us
        assert_eq!(gate_in_way(&[boss, generator, other_gate], me, Some(&way)), None);
        // no way in at all: the nearest gate
        assert_eq!(gate_in_way(&seen, me, None).map(|t| t.0), Some(10));
    }

    #[test]
    fn guards_by_the_way() {
        let me = p(0.0, 0.0, 100.0);
        let way = [[50.0, 0.0, 100.0], [50.0, 40.0, 90.0]];
        let off = |x, y, z| off_way(p(x, y, z), me, &way, GUARD_HEIGHT);
        assert!(off(20.0, 10.0, 101.0).is_some_and(|d| (d - 10.0).abs() < 0.1));
        assert!(off(55.0, 20.0, 95.0).is_some_and(|d| (d - 5.0).abs() < 0.1));
        assert_eq!(off(20.0, 3.0, 118.0), None, "an archer on the wall");
        let first = stretch(me, &way, 60.0);
        assert_eq!(first.len(), 2);
        assert!((first[1][1] - 10.0).abs() < 0.5, "{first:?}");
        assert_eq!(stretch(me, &way, 500.0), way.to_vec());
    }

    #[test]
    fn stops_on_the_way() {
        // 231 m to the boss: stops with 180, 120 and 60 m to go, then the boss
        assert_eq!(next_stop(231.0, None), Some((3, false)));
        assert_eq!(next_stop(182.0, None), Some((3, true)));
        assert_eq!(next_stop(182.0, Some(3)), Some((2, false)));
        assert_eq!(next_stop(122.0, Some(3)), Some((2, true)));
        assert_eq!(next_stop(62.0, Some(1)), None);
        assert_eq!(next_stop(40.0, None), None);
        // pushed back by a fight: not to the same stop again
        assert_eq!(next_stop(200.0, Some(3)), Some((2, false)));
    }

    #[test]
    fn nobody_waits_forever() {
        let s = Duration::from_secs;
        assert!(!hold(1, 1, 0, s(0)), "alone");
        assert!(hold(10, 4, 0, s(5)) && !hold(10, 5, 0, s(0)));
        assert!(!hold(10, 1, 0, STOP_WAIT));
        assert!(hold(60, ENOUGH - 1, 0, s(0)) && !hold(60, ENOUGH, 0, s(0)));
        // the last stop: two of two there, but more on their way
        assert!(hold(2, 2, 5, STOP_WAIT) && !hold(2, 2, 5, LAST_WAIT));
        assert!(!hold(FEW, FEW, 5, s(0)));
    }

    #[test]
    fn setting_out_together() {
        let s = Duration::from_secs;
        assert!(!set_out(1, 0, 0, s(0)), "the others may only just have joined");
        assert!(set_out(1, 0, 0, GATHER_LEAST), "nobody else comes");
        assert!(!set_out(10, 20, 0, s(120)) && set_out(20, 10, 0, s(120)));
        assert!(!set_out(3, 30, 0, GATHER_WAIT) && set_out(ENOUGH, 30, 0, GATHER_WAIT), "a few would only die there");
        assert!(set_out(3, 30, 0, GATHER_MOST), "not for ever");
        // the force is inside: a few are enough, one alone waits a little
        assert!(set_out(GATHER_JOIN, 20, 15, GATHER_LEAST));
        assert!(!set_out(1, 20, 15, s(45)) && set_out(1, 20, 15, GATHER_JOIN_WAIT));
        // hardly anybody left inside: as many as possible again
        assert!(!set_out(GATHER_JOIN, 20, 2, s(90)));
    }

    #[test]
    fn guards_outside_the_gate() {
        let (gate, boss) = (p(50.0, 0.0, 100.0), p(0.0, 0.0, 100.0));
        assert!(outside(p(56.0, 3.0, 100.0), gate, boss) && !outside(p(44.0, 0.0, 100.0), gate, boss));
        let me = p(120.0, 40.0, 100.0);
        let before = up_to_gate(me, &[[80.0, 0.0, 100.0], [20.0, 0.0, 100.0], [0.0, 0.0, 100.0]], gate);
        assert_eq!(before, vec![[80.0, 0.0, 100.0], [50.0, 0.0, 100.0]]);
        assert_eq!(up_to_gate(me, &[], gate), vec![[50.0, 0.0, 100.0]]);
        assert!(is_guard("GUARD") && is_guard("DEFENDER") && !is_guard("DOORREPAIR") && !is_guard("ETC"));
    }

    /// Against the server data: the boss first where the generator stands in its notice (1131 held by
    /// the Balaur), and a safe place to gather outside every gate of the lower fortresses.
    #[test]
    fn targets_and_gathering_places() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        for fort in [1131u32, 1132, 1141] {
            for (owner, set) in &data.siege.fortresses[&fort].sets {
                let boss = data.quests.npc(set.bosses[0].npc);
                let first = aims(set, boss.map(|t| aggro_reach(Some(t))))[0];
                let want = if fort == 1131 && *owner == SiegeRace::Balaur { Role::Boss } else { Role::Generator };
                assert_eq!(first, want, "{fort} {owner:?}");
                let defenders = set.others.iter().filter(|o| data.quests.npc(o.npc).is_some_and(|t| t.abyss_type == "DEFENDER")).count();
                assert_eq!(defenders > 0, fort == 1131 && *owner == SiegeRace::Balaur, "{fort} {owner:?}: {defenders} defenders");
            }
        }
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let map = 400010000u32;
        let (Ok(file), shields) = (aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, map)), aion_nav::shields::read_shields(&navdir)) else { return };
        let Some(shields) = shields.get(&map) else { return };
        let shields: Vec<&aion_nav::Shield> = shields.iter().collect();
        let nav = aion_nav::NavMap::new(file);
        nav.load_all();
        let at = |b: &SiegeSpawn| [b.x, b.y, b.z];
        for fort in [1131u32, 1132, 1141] {
            for (owner, set) in &data.siege.fortresses[&fort].sets {
                for race in [QuestRace::Elyos, QuestRace::Asmodians] {
                    let mut foes = siege_foes(&data.quests, set);
                    foes.extend(notice_ranges(&super::super::danger::foes(&data.quests, map, race)));
                    let mut spots: Vec<Position> = Vec::new();
                    for (i, gate) in set.gates.iter().enumerate() {
                        let started = Instant::now();
                        let spot = gather_spot(&nav, at(gate), at(&set.bosses[0]), &foes, |g| open_sky(&shields, g), |a, w| shields.iter().all(|s| !s.crossed_by_path(a, w)))
                            .unwrap_or_else(|| panic!("{fort} {owner:?}, {race:?}: nowhere safe at gate {i}"));
                        let q = [spot.x, spot.y, spot.z];
                        let len = path_len(q, &nav.find_path(q, at(gate)).unwrap());
                        eprintln!("{fort} {owner:?}, {race:?}, gate {i}: {spot:?}, {len:.0} m to the gate ({} ms)", started.elapsed().as_millis());
                        assert!((GATHER_FROM..=GATHER_WALK).contains(&len) && open_sky(&shields, &q));
                        for (f, reach) in &foes {
                            assert!(path_len(*f, &[q]) > reach + GATHER_CLEAR, "{fort} {owner:?} gate {i}: noticed from {f:?}");
                        }
                        spots.push(spot);
                    }
                    assert!(spots.len() < 2 || spots[0].distance(&spots[1]) > 2.0 * STAGED, "{fort} {owner:?}: {spots:?}");
                }
            }
        }
    }

    /// Against the server data and the Reshanta navmesh (as `abyss_landings_to_the_lower_fortresses`):
    /// from outside each gate of the lower fortresses there is a walk to the generator and the boss,
    /// clear of the shield, that the gate stands in, and the bots take it however long it is.
    #[test]
    fn from_every_gate_to_the_boss() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let map = 400010000u32;
        let (Ok(file), shields) = (aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, map)), aion_nav::shields::read_shields(&navdir)) else {
            eprintln!("no nav/{map}.nav, skipping");
            return;
        };
        let Some(shields) = shields.get(&map) else {
            eprintln!("no nav/shields.txt, skipping");
            return;
        };
        let shields: Vec<&aion_nav::Shield> = shields.iter().collect();
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let nav = aion_nav::NavMap::new(file);
        nav.load_all();
        let at = |b: &SiegeSpawn| p(b.x, b.y, b.z);
        for fort in [1131u32, 1132, 1141] {
            let f = &data.siege.fortresses[&fort];
            for (owner, set) in &f.sets {
                let boss = at(&set.bosses[0]);
                for gate in &set.gates {
                    let g = at(gate);
                    // (from far outside this gate)
                    let from = p(g.x + (g.x - boss.x) * 3.0, g.y + (g.y - boss.y) * 3.0, g.z);
                    let spot = staging_spot(set, from, |q| nav.nearest_ground(q).filter(|q| open_sky(&shields, q))).unwrap();
                    let gates: Vec<_> = set.gates.iter().enumerate().map(|(i, g)| (i as u32, Role::Gate, at(g))).collect();
                    let xyz = |p: Position| [p.x, p.y, p.z];
                    let leap = drop_in(&nav, xyz(at(&set.gates[0])), xyz(boss));
                    assert_eq!(leap.is_some(), fort == 1141, "{fort}: {leap:?}");
                    for (what, to) in [("generator", at(&set.generators[0])), ("boss", boss)] {
                        let way = march_way(&nav, xyz(spot), xyz(to), leap).unwrap_or_else(|| panic!("{fort} {owner:?}: no way from {spot:?} to the {what}"));
                        let len = path_len(xyz(spot), &way.corners);
                        let shield = shields.iter().any(|s| s.crossed_by_path(xyz(spot), &way.corners));
                        eprintln!("{fort} {owner:?} {what}: {len:.0} m to go, {:.0} m straight, shield {shield}, drop {:?}", spot.distance(&to), way.leap);
                        // (1131 held by a race: its generator stands outside, behind a shield of its own)
                        assert_eq!(shield, fort == 1131 && what == "generator" && *owner != SiegeRace::Balaur, "{fort} {owner:?}: {what}");
                        if !shield {
                            assert!(gate_in_way(&gates, spot, Some(&way.corners)).is_some(), "{fort} {owner:?}: no gate in the way from {spot:?} to the {what}");
                        }
                        assert!(super::super::walk_worth_it(len, spot.distance(&to), true));
                    }
                }
            }
        }
        // the spots of 1132 where bots stood until the end of the siege of 2026-12-24
        let boss = at(&data.siege.fortresses[&1132].sets[&SiegeRace::Balaur].bosses[0]);
        for from in [p(2614.3193, 2858.3901, 1499.501), p(2607.4026, 2882.1042, 1506.2183), p(2614.9343, 2920.6477, 1503.4058), p(2601.3684, 2852.446, 1499.5)] {
            let way = nav.find_path([from.x, from.y, from.z], [boss.x, boss.y, boss.z]).unwrap();
            let len = path_len([from.x, from.y, from.z], &way);
            assert!(super::super::walk_worth_it(len, from.distance(&boss), true), "the boss, {len} m from {from:?}");
            assert!(!super::super::walk_worth_it(len, from.distance(&boss), false), "any other monster that far round");
        }
    }

    #[test]
    fn staging_outside_the_nearest_gate() {
        let f = fort(1131, 40);
        let set = f.sets[&SiegeRace::Balaur].clone();
        let ground = |q: [f32; 3]| Some(q);
        // inside the FORT zone is fine (it takes in the whole island): 15 m outside the gate
        let east = staging_spot(&set, p(300.0, 0.0, 100.0), ground).unwrap();
        assert!((east.x - 65.0).abs() < 0.1 && east.y == 0.0, "{east:?}");
        let west = staging_spot(&set, p(-300.0, 0.0, 100.0), ground).unwrap();
        assert!((west.x + 65.0).abs() < 0.1, "{west:?}");
        // the first 20 m outside the gate lie below the shield: farther out
        let far = staging_spot(&set, p(300.0, 0.0, 100.0), |q| (q[0] > 70.0).then_some(q)).unwrap();
        assert!((far.x - 75.0).abs() < 0.1, "{far:?}");
        assert!(staging_spot(&set, p(300.0, 0.0, 100.0), |_| None).is_none());
    }

    #[test]
    fn shields_of_other_races_are_deadly() {
        let forts = HashMap::from([(1131, fort(1131, 40))]);
        let tri = |x: f32, y: f32, z: f32| aion_nav::Shield::new(vec![[[x, y, z], [x + 10.0, y, z], [x, y + 10.0, z + 10.0]]]);
        // over the keep; outside the zone but reaching into it; far away
        let (dome, edge, away) = (tri(0.0, 0.0, 120.0), tri(45.0, 45.0, 100.0), tri(900.0, 900.0, 100.0));
        assert_eq!(shield_fortress(&forts, 400010000, &dome), Some(1131));
        assert_eq!(shield_fortress(&forts, 400010000, &edge), Some(1131));
        assert_eq!(shield_fortress(&forts, 400010000, &away), None);
        assert_eq!(shield_fortress(&forts, 210050000, &dome), None, "another map");
        let balaur = HashMap::from([(1131, loc(1131, 2, true))]);
        let elyos = HashMap::from([(1131, loc(1131, 0, false))]);
        assert!(shield_deadly(&forts, &balaur, 400010000, &dome, 0));
        assert!(!shield_deadly(&forts, &elyos, 400010000, &dome, 0), "our own fortress");
        assert!(shield_deadly(&forts, &elyos, 400010000, &dome, 1));
        // no siege state yet, or no fortress we know: stay clear
        assert!(shield_deadly(&forts, &HashMap::new(), 400010000, &dome, 0));
        assert!(shield_deadly(&forts, &elyos, 400010000, &away, 0));
    }

    #[test]
    fn roles_from_the_siege_set() {
        let set = fort(1, 40).sets[&SiegeRace::Balaur].clone();
        assert_eq!(role(&set, 1), Some(Role::Boss));
        assert_eq!(role(&set, 2), Some(Role::Gate));
        assert_eq!(role(&set, 3), Some(Role::Generator));
        assert_eq!(role(&set, 4), Some(Role::Guard));
        assert_eq!(role(&set, 5), None);
    }
}
