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

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_data::{Fortress, SiegeRace, SiegeSet};
use aion_proto::game::sm::SiegeLoc;
use aion_proto::game::types::{Position, Race};
use tracing::{debug, info, warn};

use super::jobs::{Ask, JobKind};
use super::{Bot, Goal};
use crate::quests::Location;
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
/// How far around us siege NPCs are looked for.
const SIGHT: f32 = 150.0;

/// Our bots on a siege, by object id → fortress (one process): group members join theirs.
static SIEGERS: LazyLock<Mutex<HashMap<u32, u32>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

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
    last_target: Instant,
    staged: Option<Instant>,
    /// The siege NPC we went for last (kills are counted when it dies).
    fighting: Option<u32>,
}

#[derive(Debug, Default)]
pub(super) struct SiegePlan {
    /// Testing (`--siege-first`): any fortress under siege, any level, upper ones too.
    test: bool,
    joined: Option<Joined>,
    gave_up: HashMap<u32, Instant>,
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
            && gave_up.get(&id).is_none_or(|t| now.duration_since(*t) >= GAVE_UP_FOR)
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

/// What to hit next among the siege NPCs in sight `(object id, role, position)`: a living gate
/// first (nothing inside the fortress while one stands), then the generator, the boss, guards.
fn pick_target(seen: &[(u32, Role, Position)], me: Position) -> Option<(u32, Role, Position)> {
    let nearest = |want: Role| seen.iter().filter(|(_, r, _)| *r == want).min_by(|a, b| a.2.distance(&me).total_cmp(&b.2.distance(&me))).copied();
    nearest(Role::Gate).or_else(|| nearest(Role::Generator)).or_else(|| nearest(Role::Boss)).or_else(|| nearest(Role::Guard))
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
            self.siege.gave_up.insert(j.loc, Instant::now());
            SIEGERS.lock().unwrap().remove(&self.world.me);
        }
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
        if j.last_target.elapsed() > NO_TARGET_FOR {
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
            j.last_target = now;
            info!(loc, ?spot, "siege: at the gate");
        }
        // wait a little for group members on the same siege who are still on their way
        if staged.is_some_and(|t| t.elapsed() < STAGE_WAIT) && seen.iter().all(|(_, r, _)| *r != Role::Gate) && self.members_coming(loc, me) {
            self.state = super::State::Idle { until: now + Duration::from_secs(3) };
            return Ok(true);
        }
        let Some((id, role, pos)) = pick_target(&seen, me) else {
            // nothing in sight: on to the boss's spot (walks and flights stay clear of the shield)
            let Some(boss) = set.bosses.first().map(|b| Position { x: b.x, y: b.y, z: b.z, heading: 0 }) else { return Ok(false) };
            if me.distance(&boss) < 20.0 {
                return Ok(false);
            }
            self.move_to(s, boss, 10.0, Goal::Siege { loc, on_foot: false })?;
            return Ok(self.on_the_way());
        };
        let j = self.siege.joined.as_mut().unwrap();
        j.last_target = now;
        if j.fighting != Some(id) {
            info!(loc, target = id, ?role, "siege: attacking");
            j.fighting = Some(id);
        }
        self.engage(s, id, pos)?;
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
            self.world.group.as_ref().map(|g| g.members.values().filter(|m| m.online).filter_map(|m| siegers.get(&m.info.object_id).copied()).collect()).unwrap_or_default()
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
        SIEGERS.lock().unwrap().insert(self.world.me, loc);
        self.siege.joined = Some(Joined { loc, joined: now, deaths: 0, last_target: now, staged: None, fighting: None });
        true
    }

    /// Group members on the same siege still farther than `STAGED` from us.
    fn members_coming(&self, loc: u32, me: Position) -> bool {
        let Some(g) = self.world.group.as_ref() else { return false };
        let siegers = SIEGERS.lock().unwrap();
        g.members.values().any(|m| m.online && siegers.get(&m.info.object_id) == Some(&loc) && (m.info.map_id != self.world.world_id || m.info.position.distance(&me) > STAGED))
    }

    fn travel_to_siege(&mut self, s: &Session, map: u32) -> Result<bool, ClientError> {
        let Some(brain) = self.brain.take() else {
            self.leave_siege("no travel planner");
            return Ok(false);
        };
        let r = match brain.route_errand(&self.world, &[map]) {
            Some((npc, hop)) => {
                debug!(?hop, map = self.world.world_id, "siege: travelling to the Abyss");
                let r = self.go(s, &brain, 0, npc, Location::Travel { npc, hop }, |object_id| (Goal::Hop { object_id, hop, quest: 0 }, 1.5));
                if matches!(r, Ok(false)) {
                    self.brain = Some(brain);
                    self.leave_siege("the teleporter or portal is out of reach");
                    return Ok(false);
                }
                r
            }
            None => {
                self.brain = Some(brain);
                self.leave_siege("no way to the Abyss (level 25 and the Abyss entry quests)");
                return Ok(false);
            }
        };
        self.brain = Some(brain);
        r
    }

    /// A Goal::Siege walk or flight that found no way: give that siege up.
    pub(super) fn siege_unreachable(&mut self, loc: u32) {
        if self.joined_siege() == Some(loc) {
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
        assert_eq!(pick(40, false, &HashMap::from([(1131, now)]), &[]), None, "given up");
        // a group member's siege comes first, whatever our level
        assert_eq!(pick(26, false, &none, &[1211]), Some(1211));
        // not under siege, or ours already
        let closed = HashMap::from([(1131, loc(1131, 2, false))]);
        assert_eq!(pick_fortress(&closed, &forts, SiegeRace::Elyos, 40, false, &none, &[], 0, p(0.0, 0.0, 0.0), now), None);
        let ours = HashMap::from([(1131, loc(1131, 0, true))]);
        assert_eq!(pick_fortress(&ours, &forts, SiegeRace::Elyos, 40, false, &none, &[], 0, p(0.0, 0.0, 0.0), now), None);
    }

    #[test]
    fn gate_first_then_generator_then_boss() {
        let me = p(80.0, 0.0, 100.0);
        let gate = (10, Role::Gate, p(50.0, 0.0, 100.0));
        let generator = (11, Role::Generator, p(10.0, 0.0, 100.0));
        let boss = (12, Role::Boss, p(0.0, 0.0, 100.0));
        let guard = (13, Role::Guard, p(60.0, 5.0, 100.0));
        assert_eq!(pick_target(&[boss, generator, guard, gate], me).map(|t| t.0), Some(10));
        assert_eq!(pick_target(&[boss, generator, guard], me).map(|t| t.0), Some(11));
        assert_eq!(pick_target(&[boss, guard], me).map(|t| t.0), Some(12));
        assert_eq!(pick_target(&[guard], me).map(|t| t.0), Some(13));
        assert_eq!(pick_target(&[], me), None);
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
