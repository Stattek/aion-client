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
//! (`Bot::enemy_shields`), we gather on open ground outside the nearest gate and walk in
//! through the broken gate (a dead gate despawns its geo door; the navmesh leaves doors out,
//! so we must not walk past a living one). The race that did the most damage to the boss
//! takes the fortress; rewards (mail) rank players by abyss points earned inside the FORT zone.
//! Only the lower fortresses (boss level ≤ `LOWER_BOSS_LEVEL`: 1131, 1132, 1141) are joined.
//! No defending and no alliances yet.
//!
//! Inside (`march`): all bots of our race on the siege go as one force, whatever their parties. They
//! stop every `LEG` m before the target until enough are together (`hold`), and kill the guards along
//! the next stretch. Every bot reports where it is once a second (`siege_tick`). In the siege of
//! 2026-12-24 37 bots stood in the courtyard of 1132 until its end: the boss is 39 m away in a
//! straight line and 231 m on foot, which the length rule for fights refused (`bot::walk_worth_it`).

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_data::{Fortress, SiegeRace, SiegeSet};
use aion_nav::query::path_len;
use aion_nav::{Leap, LeapLimits, NavMap};
use aion_proto::game::sm::SiegeLoc;
use aion_proto::game::types::{Position, Race};
use tracing::{debug, info, warn};

use super::jobs::{Ask, JobKind};
use super::{Bot, Goal};
use crate::quests::{Brain, Hop, Location};
use crate::stats::Stats;

pub(super) const MIN_LEVEL: u8 = 30;
const LOWER_BOSS_LEVEL: u8 = 45;
const MAX_DEATHS: u32 = 5;
/// No siege target found (or reached) for this long: leave.
const NO_TARGET_FOR: Duration = Duration::from_secs(20 * 60);
/// At the staging spot, wait this long at most for group members on the same siege.
const STAGE_WAIT: Duration = Duration::from_secs(120);
const STAGE_OFFSET: f32 = 15.0;
/// Close enough to the staging spot / to each other.
const STAGED: f32 = 25.0;
/// A fortress left (or found out of reach) is not joined again for this long (a siege lasts 1 h).
const GAVE_UP_FOR: Duration = Duration::from_secs(70 * 60);
/// … after no way to the Abyss from where we stood: we may stand elsewhere soon.
const NO_WAY_FOR: Duration = Duration::from_secs(5 * 60);
/// This many tries at one teleporter or portal, for this long, without getting `STALL_NEAR` away:
/// it doesn't take us (509 flew up to Altgard's portal and landed again 127 times).
const STALL_TRIES: u32 = 8;
const STALL_FOR: Duration = Duration::from_secs(60);
const STALL_NEAR: f32 = 60.0;
/// Inside the fortress: stops every this many meters of way before the target.
const LEG: f32 = 60.0;
/// Near enough to a stop to be at it.
const AT_STOP: f32 = 8.0;
/// The force waits at a stop for this long at most, until half of it (at most `ENOUGH`) is there.
const STOP_WAIT: Duration = Duration::from_secs(20);
const ENOUGH: usize = 12;
const TOGETHER: f32 = 30.0;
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
    seen: Instant,
}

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
    staged: Option<Instant>,
    /// The siege NPC we went for last (kills are counted when it dies).
    fighting: Option<u32>,
    /// The last stop passed on the way to what.
    passed: Option<(Role, u32)>,
    /// The stop we wait at, since.
    waiting: Option<(u32, Instant)>,
    left: Option<(Role, f32)>,
}

/// Tries at one teleporter or portal from about one place.
#[derive(Debug)]
struct Stall {
    way: (u32, Hop),
    at: Position,
    since: Instant,
    tries: u32,
}

#[derive(Debug, Default)]
pub(super) struct SiegePlan {
    /// Testing (`--siege-first`): any fortress under siege, any level, upper ones too.
    test: bool,
    joined: Option<Joined>,
    /// Fortress → not joined again until then.
    gave_up: HashMap<u32, Instant>,
    /// Teleporters and portals out of reach from here.
    closed: Vec<(u32, Hop)>,
    stall: Option<Stall>,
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
        // (we come back elsewhere)
        self.closed.clear();
        self.stall = None;
        if let Some(j) = self.joined.as_mut() {
            j.deaths += 1;
            j.last_target = None;
            j.passed = None;
            j.waiting = None;
            j.left = None;
            j.fighting = None;
            // (we come back to life far away: the way to the gate again)
            j.staged = None;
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
) -> Option<u32> {
    let open = |id: u32| {
        let (Some(s), Some(f)) = (sieges.get(&id), forts.get(&id)) else { return false };
        s.vulnerable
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
pub(super) fn staging_spot(set: &SiegeSet, from: Position, ground: impl Fn([f32; 3]) -> Option<[f32; 3]>) -> Option<Position> {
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

/// Whether to wait at a stop: `here` of the `force` are at it or past it (we count in both).
fn hold(force: usize, here: usize, waited: Duration) -> bool {
    here < force.div_ceil(2).min(ENOUGH) && waited < STOP_WAIT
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
            self.siege.gave_up.insert(j.loc, Instant::now() + GAVE_UP_FOR);
            self.siege.closed.clear();
            self.siege.stall = None;
            SIEGERS.lock().unwrap().remove(&self.world.me);
        }
    }

    /// No way to the Abyss from here: another try before long.
    fn no_way_to_siege(&mut self, why: &str) {
        let loc = self.joined_siege();
        self.leave_siege(why);
        if let Some(loc) = loc {
            self.siege.gave_up.insert(loc, Instant::now() + NO_WAY_FOR);
        }
    }

    fn report(&self, loc: u32) -> Sieger {
        Sieger {
            loc,
            race: self.race,
            map: self.world.world_id,
            at: self.world.position,
            level: self.my_level(),
            hp: if self.world.dead { 0 } else { self.world.hp_percent() },
            left: self.siege.joined.as_ref().and_then(|j| j.left),
            attacker: super::player_attacker(&self.world, &self.blacklist).map(|(id, _)| id),
            seen: Instant::now(),
        }
    }

    /// Every step: tells the other bots on the siege where we are, once a second.
    pub(super) fn siege_tick(&mut self) {
        let Some(loc) = self.joined_siege() else { return };
        if self.siege.reported.is_some_and(|t| t.elapsed() < REPORT_EVERY) {
            return;
        }
        self.siege.reported = Some(Instant::now());
        SIEGERS.lock().unwrap().insert(self.world.me, self.report(loc));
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
        if state.is_none_or(|st| !st.vulnerable) {
            self.leave_siege("the siege is over");
            return Ok(false);
        }
        if state.is_some_and(|st| st.race == race_id(race)) {
            self.leave_siege("the fortress is ours");
            return Ok(false);
        }
        let j = self.siege.joined.as_ref().unwrap();
        if j.deaths >= MAX_DEATHS {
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
        // to Reshanta first, one teleport or portal per map
        if self.world.world_id != fort.world {
            return self.travel_to_siege(s, fort.world);
        }
        let me = self.world.position;
        // siege NPCs in sight
        let seen: Vec<(u32, Role, Position)> = self
            .world
            .npcs
            .values()
            .filter(|n| !n.dead && n.info.is_attackable() && n.position.distance(&me) <= SIGHT)
            .filter_map(|n| role(&set, n.info.template_id).map(|r| (n.info.object_id, r, n.position)))
            .collect();
        let staged = self.siege.joined.as_ref().and_then(|j| j.staged);
        if staged.is_none() {
            let nav = self.nav_map();
            let shields = self.enemy_shields();
            let Some(spot) = staging_spot(&set, me, |p| nav.as_ref().and_then(|n| n.nearest_ground(p)).filter(|g| open_sky(&shields, g))) else {
                warn!(loc, "no staging spot outside the gates");
                self.leave_siege("no staging spot");
                return Ok(false);
            };
            if me.distance(&spot) > STAGED {
                debug!(loc, ?spot, "siege: going to the gate");
                self.move_to(s, spot, 0.0, Goal::Siege { loc, on_foot: false })?;
                if !self.on_the_way() {
                    self.leave_siege("the gate is out of reach");
                    return Ok(false);
                }
                return Ok(true);
            }
            let j = self.siege.joined.as_mut().unwrap();
            j.staged = Some(now);
            j.last_target = Some(now);
            info!(loc, ?spot, "siege: at the gate");
        }
        // wait a little for group members on the same siege who are still on their way
        if staged.is_some_and(|t| t.elapsed() < STAGE_WAIT) && seen.iter().all(|(_, r, _)| *r != Role::Gate) && self.members_coming(loc, me) {
            self.state = super::State::Idle { until: now + Duration::from_secs(3) };
            return Ok(true);
        }
        // an enemy player at one of ours
        if let Some((id, pos)) = self.ally_attacker() {
            debug!(player = id, "siege: helping a bot under attack");
            self.engage(s, id, pos)?;
            return Ok(true);
        }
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
        for role in [Role::Generator, Role::Boss] {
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
            if self.blacklisted(id) {
                self.state = wait(2);
                return Ok(true);
            }
            return self.attack_siege_npc(s, loc, id, role, pos);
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
                let j = self.siege.joined.as_mut().unwrap();
                let since = j.waiting.filter(|(w, _)| *w == k).map_or(now, |(_, t)| t);
                if hold(allies.len() + 1, here + 1, now.duration_since(since)) {
                    if j.waiting.is_none_or(|(w, _)| w != k) {
                        debug!(loc, ?role, left, here = here + 1, force = allies.len() + 1, "siege: waiting for the others");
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
            let guard = open
                .iter()
                .filter(|(id, r, p)| *r == Role::Guard && self.is_guard(*id) && off_way(*p, me, &next, GUARD_HEIGHT).is_some_and(|d| d <= GUARD_NEAR))
                .min_by(|a, b| a.2.distance(&me).total_cmp(&b.2.distance(&me)))
                .copied();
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

    /// Guards proper, not the gate stones, merchants and artifacts that spawn with them.
    fn is_guard(&self, id: u32) -> bool {
        let Some(n) = self.world.npcs.get(&id) else { return false };
        self.travel.as_ref().and_then(|t| t.data.quests.npc(n.info.template_id)).is_some_and(|t| t.abyss_type == "GUARD")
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

    /// Picks a siege to join, if any (see `pick_fortress`).
    fn join_siege(&mut self, now: Instant) -> bool {
        if self.world.sieges.is_empty() || !self.is_daeva() || self.world.dead {
            return false;
        }
        let Some(t) = self.travel.as_ref() else { return false };
        let forts = &t.data.siege.fortresses;
        let members_on: Vec<u32> = {
            let siegers = SIEGERS.lock().unwrap();
            self.world.group.as_ref().map(|g| g.members.values().filter(|m| m.online).filter_map(|m| siegers.get(&m.info.object_id).map(|b| b.loc)).collect()).unwrap_or_default()
        };
        let race = our_siege_race(self.race);
        let level = self.my_level();
        let Some(loc) = pick_fortress(&self.world.sieges, forts, race, level, self.siege.test, &self.siege.gave_up, &members_on, self.world.world_id, self.world.position, now) else {
            return false;
        };
        // a job (`jobs`): after the quest, or once it has waited long enough (a siege lasts an hour)
        // (never a short detour: a fortress is a long way, or another map)
        let ask = Ask { on_quest: self.on_quest(), distance: f32::MAX, must: self.siege.test };
        if !self.jobs.ask(JobKind::Siege, now, ask) {
            return false;
        }
        info!(loc, level, test = self.siege.test, with_group = members_on.contains(&loc), "joining the siege");
        Stats::inc(&self.stats.siege_joins);
        self.siege.joined = Some(Joined { loc, joined: now, deaths: 0, last_target: None, staged: None, fighting: None, passed: None, waiting: None, left: None });
        SIEGERS.lock().unwrap().insert(self.world.me, self.report(loc));
        true
    }

    /// Group members on the same siege still farther than `STAGED` from us.
    fn members_coming(&self, loc: u32, me: Position) -> bool {
        let Some(g) = self.world.group.as_ref() else { return false };
        let siegers = SIEGERS.lock().unwrap();
        g.members.values().any(|m| m.online && siegers.get(&m.info.object_id).is_some_and(|b| b.loc == loc) && (m.info.map_id != self.world.world_id || m.info.position.distance(&me) > STAGED))
    }

    /// One teleport or portal towards the Abyss. One out of reach from here, or that doesn't take us,
    /// is left out and the next way tried: in the siege of 2026-12-24 25 bots gave up at the first,
    /// mostly a portal in the air on their map, with the capital's teleporter still open to them.
    fn travel_to_siege(&mut self, s: &Session, map: u32) -> Result<bool, ClientError> {
        let Some(brain) = self.brain.take() else {
            self.leave_siege("no travel planner");
            return Ok(false);
        };
        let r = self.next_way_to_siege(s, &brain, map);
        self.brain = Some(brain);
        r
    }

    fn next_way_to_siege(&mut self, s: &Session, brain: &Brain, map: u32) -> Result<bool, ClientError> {
        while let Some((npc, hop)) = brain.route_errand_but(&self.world, &[map], &self.siege.closed) {
            if !self.stalled((npc, hop)) {
                debug!(?hop, map = self.world.world_id, "siege: travelling to the Abyss");
                if self.go(s, brain, 0, npc, Location::Travel { npc, hop }, |object_id| (Goal::Hop { object_id, hop, quest: 0 }, 1.5))? {
                    return Ok(true);
                }
                if self.dares.refused {
                    // (there is a way, too dangerous for now: something else meanwhile)
                    return Ok(false);
                }
            }
            info!(npc, ?hop, map = self.world.world_id, "siege: that teleporter or portal is out of reach, trying another way");
            self.siege.closed.push((npc, hop));
            self.siege.stall = None;
        }
        self.no_way_to_siege(if self.siege.closed.is_empty() { "no way to the Abyss (level 25 and the Abyss entry quests)" } else { "every teleporter or portal is out of reach" });
        Ok(false)
    }

    /// Counts a try at `way`; true when we have been at it in one place for too long.
    fn stalled(&mut self, way: (u32, Hop)) -> bool {
        let at = self.world.position;
        match self.siege.stall.as_mut().filter(|st| st.way == way && st.at.distance(&at) <= STALL_NEAR) {
            Some(st) => {
                st.tries += 1;
                st.tries >= STALL_TRIES && st.since.elapsed() >= STALL_FOR
            }
            None => {
                self.siege.stall = Some(Stall { way, at, since: Instant::now(), tries: 1 });
                false
            }
        }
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
    use aion_data::{Prism, SiegeSpawn};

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
        let pick = |level, test, gave: &HashMap<u32, Instant>, members: &[u32]| pick_fortress(&sieges, &forts, SiegeRace::Elyos, level, test, gave, members, 400010000, p(0.0, 0.0, 0.0), now);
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
        assert_eq!(pick_fortress(&closed, &forts, SiegeRace::Elyos, 40, false, &none, &[], 0, p(0.0, 0.0, 0.0), now), None);
        let ours = HashMap::from([(1131, loc(1131, 0, true))]);
        assert_eq!(pick_fortress(&ours, &forts, SiegeRace::Elyos, 40, false, &none, &[], 0, p(0.0, 0.0, 0.0), now), None);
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
        assert!(!hold(1, 1, s(0)), "alone");
        assert!(hold(10, 4, s(5)) && !hold(10, 5, s(0)));
        assert!(!hold(10, 1, STOP_WAIT));
        assert!(hold(60, ENOUGH - 1, s(0)) && !hold(60, ENOUGH, s(0)));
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
