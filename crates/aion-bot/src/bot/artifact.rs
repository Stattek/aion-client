//! Artifacts before a siege, the user's own way to play one (2026-12-25): the bots of a race take one artifact near
//! their fortress and wait beside it with their kisks. `siege::early_step` asks `artifact_step` where to be.
//! Once the siege is on artifacts are no business of ours: a fight for one is broken off (`artifact_tick`),
//! and their guards are only fought by those they hit (`left_alone`).
//!
//! Server (`ArtifactSiege`, `AbstractSiegeProtectorAI`): an artifact is always vulnerable. The race with the most damage
//! on its protector when that dies owns it, and guards of that race stand there from then on. A protector that walks
//! home forgets who hit it. Guards come back after 295 s, so it is one push or none.
//!
//! One draw per race and siege (`DRAWS`), for all its bots: one of the `NEAREST` artifacts with ground for a kisk from where a
//! walk leads to the gate, or one flight to where we land before it (the user, 2026-12-31: by air is fine; Siel's
//! fortresses have no others). They gather out of notice until
//! there are enough (`bots_needed`), kill the guards, then the protector. Not begun `LAST_START` before the siege, too
//! many deaths, or no such artifact: they wait off the gate (`siege::waiting_spot`).

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_data::{Artifact, GameData, Prism, SiegeRace, SiegeSet};
use aion_nav::query::path_len;
use aion_nav::NavMap;
use aion_proto::game::types::Position;
use rand::Rng;
use tracing::{debug, info};

use super::danger::{notice_ranges, Foe};
use super::siege::{guards_of, open_sky, our_siege_race, race_id, shoots, Role};
use super::{Bot, Goal, State};

/// A protector takes this many of us at least, whatever its level (the user) …
const BOTS_LEAST: usize = 8;
/// … and one for this much HP.
const HP_EACH: f32 = 25_000.0;
/// From this level on the server scales its HP (`ArtifactProtectorAI`), by this much in the submodule's config.
const SCALED_FROM: u8 = 65;
const HP_SCALE: f32 = 0.02;
/// Not begun any more with this much left before the siege.
const LAST_START: Duration = Duration::from_secs(10 * 60);
/// So many artifacts are drawn from, the nearest to the gate.
const NEAREST: usize = 3;
/// Farther than this from the fortress's boss they aren't looked at.
const FROM_BOSS: f32 = 900.0;
/// The kisks stand at most this walk from the gate, and this near the artifact.
const KISK_WALK: f32 = 900.0;
const KISK_FROM: f32 = 400.0;
/// They and the gathering place are this much farther from what attacks us than it notices us.
const CLEAR: f32 = 15.0;
/// This far outside every FORT zone: bots stop some metres from the spot.
const FORT_MARGIN: f32 = 15.0;
/// The gathering place: at most this walk from the protector.
const GATHER_WALK: f32 = 250.0;
/// Who is this near it is there.
const GATHERED: f32 = 30.0;
/// Guards this near the protector are its guards.
const ITS_GUARDS: f32 = 60.0;
/// Where the template says nothing, a protector notices us from here.
const PROTECTOR_NOTICE: f32 = 20.0;
/// Nobody fought it for this long: it is whole again, we gather anew.
const FALTERED: Duration = Duration::from_secs(60);
/// So many deaths there and it is left.
const DEATHS_MOST: usize = 10;
/// A draw is for one siege: they are announced an hour before at most.
const DRAW_FOR: Duration = Duration::from_secs(55 * 60);

/// An artifact to take, and where we go for it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Pick {
    pub id: u32,
    protector: Position,
    /// Where we gather for the fight.
    pub gather: Position,
    /// Where the kisks go, and how far it is from there: on foot to the gate, or by air to where we land.
    pub kisk: Position,
    pub way: f32,
    pub by_air: bool,
}

/// What the bots of a race do about an artifact before one siege.
#[derive(Debug)]
struct Draw {
    made: Instant,
    pick: Option<Pick>,
    /// Enough of us were there: the fight is on since.
    began: Option<Instant>,
    /// Last fought.
    fought: Option<Instant>,
    deaths: usize,
    /// Left for good.
    left: bool,
    ours: bool,
}
/// (fortress, our race) → draw.
static DRAWS: LazyLock<Mutex<HashMap<(u32, SiegeRace), Draw>>> = LazyLock::new(Default::default);
/// Every NPC of an artifact (none of them stands in a fortress too).
static NPCS: OnceLock<HashSet<u32>> = OnceLock::new();

/// Where to be before the siege.
pub(super) enum Step {
    /// We have something to do.
    Busy,
    /// Our artifact: kisks there, and wait.
    WaitAt(Position),
    /// The way there is too dangerous for now.
    NotNow,
    /// No artifact for us.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Ours,
    Gather,
    Fight,
    Over,
}

/// `starts_in`: until the siege, `None`: not known.
fn phase(ours: bool, left: bool, began: bool, starts_in: Option<Duration>) -> Phase {
    if ours {
        Phase::Ours
    } else if left || starts_in.is_some_and(|t| t.is_zero()) {
        Phase::Over
    } else if began {
        Phase::Fight
    } else if starts_in.is_none_or(|t| t <= LAST_START) {
        Phase::Over
    } else {
        Phase::Gather
    }
}

/// How many of us a protector of `level` with `max_hp` in its template takes.
fn bots_needed(level: u8, max_hp: u32) -> usize {
    let hp = max_hp as f32 * if level >= SCALED_FROM { HP_SCALE } else { 1.0 };
    BOTS_LEAST.max((hp / HP_EACH).ceil() as usize)
}

/// Which of `n` artifacts, the nearest first: that one is the likeliest. `roll`: 0 to 1.
fn drawn(n: usize, roll: f32) -> Option<usize> {
    let mut left = roll * (n * (n + 1) / 2) as f32;
    for i in 0..n {
        left -= (n - i) as f32;
        if left < 0.0 {
            return Some(i);
        }
    }
    n.checked_sub(1)
}

/// What to fight: the guards first, those that kill from afar before the others, then the protector. Once that is
/// `hurt` it goes before all, as new guards come. `guards`: id, shoots, how far.
fn target(guards: &[(u32, bool, f32)], protector: Option<(u32, bool)>) -> Option<u32> {
    let guard = guards.iter().min_by(|a, b| b.1.cmp(&a.1).then(a.2.total_cmp(&b.2))).map(|g| g.0);
    match protector {
        Some((id, true)) => Some(id),
        p => guard.or(p.map(|p| p.0)),
    }
}

/// What stands at an artifact and notices us.
fn foes_of(data: &GameData, set: &SiegeSet) -> Vec<Foe> {
    guards_of(&data.quests, set)
}

/// The same with the protectors, whatever their templates say: where, and how near they notice us.
fn ranges_of(data: &GameData, set: &SiegeSet) -> Vec<([f32; 3], f32)> {
    let mut out = notice_ranges(&foes_of(data, set));
    out.extend(set.bosses.iter().map(|b| ([b.x, b.y, b.z], PROTECTOR_NOTICE)));
    out
}

fn at([x, y, z]: [f32; 3]) -> Position {
    Position { x, y, z, heading: 0 }
}

/// Spots on the ground `step` to `most` m around `c`, ring by ring.
fn rings(c: [f32; 3], step: f32, most: f32) -> impl Iterator<Item = Vec<[f32; 3]>> {
    (1..=(most / step) as usize).map(move |r| {
        let r = r as f32 * step;
        let spots = (0..24).flat_map(move |i| {
            let a = i as f32 * std::f32::consts::TAU / 24.0;
            [0.0, -20.0, 20.0].map(|dz| [c[0] + r * a.cos(), c[1] + r * a.sin(), c[2] + dz])
        });
        spots.collect()
    })
}

/// The artifacts our race could take before the siege of `loc`, the shortest way from kisk to gate first. `gates`:
/// the one we go for in front, `landing`: where we land before it. `foes`: what attacks us on this map, artifacts and
/// fortresses too. `flight`: how long one flight is, if one flight gets there.
#[allow(clippy::too_many_arguments)]
pub(super) fn options(
    data: &GameData,
    nav: &NavMap,
    shields: &[&aion_nav::Shield],
    loc: u32,
    boss: [f32; 3],
    gates: &[[f32; 3]],
    landing: [f32; 3],
    foes: &[([f32; 3], f32)],
    owner: impl Fn(u32) -> SiegeRace,
    flight: impl Fn([f32; 3], [f32; 3]) -> Option<f32>,
) -> Vec<Pick> {
    let Some(map) = data.siege.fortresses.get(&loc).map(|f| f.world) else { return Vec::new() };
    let forts: Vec<&Prism> = data.siege.fortresses.values().filter(|f| f.world == map).filter_map(|f| f.zone.as_ref()).collect();
    let outside = |q: [f32; 3]| {
        let around = [(0.0, 0.0), (FORT_MARGIN, 0.0), (-FORT_MARGIN, 0.0), (0.0, FORT_MARGIN), (0.0, -FORT_MARGIN)];
        around.iter().all(|(dx, dy)| !forts.iter().any(|f| f.contains(q[0] + dx, q[1] + dy, q[2])))
    };
    let clear = |from: [f32; 3], way: &[[f32; 3]]| shields.iter().all(|s| !s.crossed_by_path(from, way));
    let unseen = |foes: &[([f32; 3], f32)], q: [f32; 3]| foes.iter().all(|(f, reach)| path_len(*f, &[q]) > reach + CLEAR);
    let walk = |from: [f32; 3], to: [f32; 3], most: f32| {
        let way = nav.find_path(from, to)?;
        let len = path_len(from, &way);
        (len <= most && clear(from, &way)).then_some(len)
    };
    let mut found = Vec::new();
    for a in data.siege.artifacts.values().filter(|a| a.world == map) {
        let Some(set) = a.sets.get(&owner(a.id)) else { continue };
        let Some(protector) = set.bosses.first().map(|b| [b.x, b.y, b.z]).filter(|p| path_len(*p, &[boss]) <= FROM_BOSS) else { continue };
        let Some(ground) = nav.nearest_ground(protector) else { continue };
        // (a look for each before the many: from an island of its own only by air)
        let gate = gates.iter().find(|g| nav.find_path(ground, **g).is_some_and(|w| path_len(ground, &w) <= KISK_WALK + KISK_FROM));
        let its = ranges_of(data, set);
        // (its guards are ours by then)
        let others: Vec<_> = foes.iter().filter(|(p, _)| !its.iter().any(|(q, _)| p == q)).copied().collect();
        let all: Vec<_> = others.iter().chain(&its).copied().collect();
        // (rings one by one: the nearest ground to the artifact that will do)
        let mut spots = rings(ground, 10.0, KISK_FROM).map(|ring| {
            let on_ground = ring.into_iter().filter(|q| outside(*q)).filter_map(|q| nav.nearest_ground(q));
            let good = |q: &[f32; 3]| outside(*q) && !data.siege.kisk_forbidden(map, q[0], q[1], q[2]) && open_sky(shields, q) && unseen(&others, *q);
            on_ground.filter(good).collect::<Vec<_>>()
        });
        let shortest = |ways: Vec<([f32; 3], f32)>| ways.into_iter().min_by(|a, b| a.1.total_cmp(&b.1));
        let kisk = match gate {
            Some(g) => spots.find_map(|ring| shortest(ring.into_iter().filter_map(|q| Some((q, walk(q, *g, KISK_WALK)?))).collect())),
            // (on the artifact's own island, as everyone comes to it from there)
            None => spots.find_map(|ring| shortest(ring.into_iter().filter(|q| nav.find_path(ground, *q).is_some()).filter_map(|q| Some((q, flight(q, landing)?))).collect())),
        };
        let gather = || {
            rings(ground, 10.0, GATHER_WALK).find_map(|ring| {
                ring.into_iter()
                    .filter_map(|q| nav.nearest_ground(q))
                    .filter(|q| open_sky(shields, q) && unseen(&all, *q))
                    .filter_map(|q| Some((q, walk(q, ground, GATHER_WALK)?)))
                    .min_by(|a, b| a.1.total_cmp(&b.1))
            })
        };
        let Some(((kisk, way), (gather, _))) = kisk.and_then(|k| Some((k, gather()?))) else { continue };
        found.push(Pick { id: a.id, protector: at(protector), gather: at(gather), kisk: at(kisk), way, by_air: gate.is_none() });
    }
    found.sort_by(|a, b| a.way.total_cmp(&b.way).then(a.id.cmp(&b.id)));
    found
}

/// One of ours died on the way to an artifact, at it or beside it.
pub(super) fn died(loc: u32, race: SiegeRace) {
    let mut draws = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(d) = draws.get_mut(&(loc, race)).filter(|d| !d.ours && !d.left) else { return };
    d.deaths += 1;
    if d.deaths >= DEATHS_MOST {
        d.left = true;
        info!(loc, artifact = d.pick.map(|p| p.id), deaths = d.deaths, "siege: too many of us die at the artifact, leaving it");
    }
}

impl Bot<'_> {
    fn artifact(&self, id: u32) -> Option<(&Artifact, &SiegeSet)> {
        let a = self.travel.as_ref()?.data.siege.artifacts.get(&id)?;
        Some((a, a.sets.get(&self.artifact_owner(id))?))
    }

    fn artifact_owner(&self, id: u32) -> SiegeRace {
        self.world.sieges.get(&id).and_then(|l| SiegeRace::from_id(l.race)).unwrap_or(SiegeRace::Balaur)
    }

    /// The artifacts of this map that aren't our race's, and what stands there.
    fn lost_artifacts(&self) -> Vec<&SiegeSet> {
        let Some(t) = self.travel.as_ref() else { return Vec::new() };
        let ours = our_siege_race(self.race);
        let here = t.data.siege.artifacts.values().filter(|a| a.world == self.world.world_id);
        here.filter(|a| self.artifact_owner(a.id) != ours).filter_map(|a| a.sets.get(&self.artifact_owner(a.id))).collect()
    }

    /// Their guards, for the ways past them (`danger`).
    pub(super) fn artifact_guards(&self) -> Vec<Foe> {
        let Some(t) = self.travel.as_ref() else { return Vec::new() };
        self.lost_artifacts().into_iter().flat_map(|set| foes_of(&t.data, set)).collect()
    }

    /// Whether `at` lies by an artifact that isn't our race's, in or near its guards' notice.
    pub(super) fn by_lost_artifact(&self, at: Position) -> bool {
        let Some(t) = self.travel.as_ref() else { return false };
        self.lost_artifacts().into_iter().any(|set| ranges_of(&t.data, set).iter().any(|(p, reach)| path_len(*p, &[[at.x, at.y, at.z]]) <= reach + CLEAR))
    }

    /// Whether `id` is a guard or protector of an artifact.
    pub(super) fn artifact_npc(&self, id: u32) -> bool {
        let Some(n) = self.world.npcs.get(&id).filter(|n| !n.info.player) else { return false };
        let Some(t) = self.travel.as_ref() else { return false };
        NPCS.get_or_init(|| t.data.siege.artifacts.values().flat_map(|a| a.sets.values()).flat_map(|s| s.npc_ids()).collect()).contains(&n.info.template_id)
    }

    /// One of them that fights, not the artifact itself or a teleporter there. (By `ai`: the guards of ten artifacts
    /// in upper Reshanta have no `abyss_type`.)
    pub(super) fn artifact_fighter(&self, id: u32) -> bool {
        let t = self.world.npcs.get(&id).and_then(|n| self.travel.as_ref()?.data.quests.npc(n.info.template_id));
        self.artifact_npc(id) && t.is_some_and(|t| t.ai.starts_with("aggressive") || t.abyss_type == "BOSS")
    }

    /// The NPCs of artifacts in sight while our siege is on: not attacked, though they stand by our way.
    pub(super) fn left_alone(&self) -> Vec<u32> {
        if !self.siege_is_on() {
            return Vec::new();
        }
        self.world.npcs.keys().copied().filter(|id| self.artifact_npc(*id)).collect()
    }

    /// Once a second on a siege: whether we fight for an artifact now, which keeps the fight for it going.
    pub(super) fn artifact_tick(&self, loc: u32) -> bool {
        let target = match &self.state {
            State::Attacking { target, .. } | State::Moving { goal: Goal::Attack(target), .. } => *target,
            _ => return false,
        };
        if !self.artifact_npc(target) {
            return false;
        }
        if let Some(d) = DRAWS.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&(loc, our_siege_race(self.race))) {
            d.fought = Some(Instant::now());
        }
        true
    }

    /// The artifact our race takes before this siege: drawn once for all its bots, by the first that asks.
    fn artifact_pick(&self, loc: u32, set: &SiegeSet) -> Option<Pick> {
        let ours = our_siege_race(self.race);
        let mut draws = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
        draws.retain(|_, d| d.made.elapsed() < DRAW_FOR);
        if let Some(d) = draws.get(&(loc, ours)) {
            return d.pick;
        }
        // (too late to begin one)
        self.siege_starts_in().filter(|t| *t > LAST_START)?;
        let started = Instant::now();
        let data = &self.travel.as_ref()?.data;
        let nav = self.nav_map()?;
        let (gate, landing) = self.siege_gate(loc, set)?;
        let boss = set.bosses.first().map(|b| [b.x, b.y, b.z])?;
        let mut gates: Vec<_> = set.gates.iter().map(|g| [g.x, g.y, g.z]).collect();
        if gate < gates.len() {
            gates.swap(0, gate);
        }
        let foes = self.foes_here().map(|f| notice_ranges(&f)).unwrap_or_default();
        let mut found = options(data, &nav, &self.enemy_shields(), loc, boss, &gates, [landing.x, landing.y, landing.z], &foes, |id| self.artifact_owner(id), |a, b| self.flight_length(at(a), at(b)));
        // (`kisk` counts one farther from where we land as another siege's)
        found.retain(|p| p.kisk.distance(&landing) <= KISK_WALK);
        found.truncate(NEAREST);
        let pick = drawn(found.len(), rand::thread_rng().gen_range(0.0..1.0)).map(|i| found[i]);
        let drawn_from: Vec<(u32, f32, bool)> = found.iter().map(|p| (p.id, p.way, p.by_air)).collect();
        info!(loc, race = ?ours, artifact = pick.map(|p| p.id), by_air = pick.map(|p| p.by_air), ?drawn_from, owner = ?pick.map(|p| self.artifact_owner(p.id)), ms = started.elapsed().as_millis() as u64, "siege: the artifact we take");
        draws.insert((loc, ours), Draw { made: Instant::now(), pick, began: None, fought: None, deaths: 0, left: false, ours: false });
        pick
    }

    /// Before the siege of `loc`, on its map: takes the artifact our race has drawn, or says where to wait.
    pub(super) fn artifact_step(&mut self, s: &Session, loc: u32, set: &SiegeSet) -> Result<Step, ClientError> {
        let Some(pick) = self.artifact_pick(loc, set) else { return Ok(Step::None) };
        let race = our_siege_race(self.race);
        let now = Instant::now();
        let starts_in = self.siege_starts_in();
        let is_ours = self.world.sieges.get(&pick.id).is_some_and(|l| l.race == race_id(race));
        let me = self.world.position;
        let here = self.siege_near(pick.gather, GATHERED) + usize::from(me.distance(&pick.gather) <= GATHERED);
        let template = self.artifact(pick.id).and_then(|(_, set)| set.bosses.first().map(|b| b.npc)).and_then(|npc| self.travel.as_ref()?.data.quests.npc(npc));
        let need = template.map_or(BOTS_LEAST, |t| bots_needed(t.level, t.max_hp));
        let phase = {
            let mut draws = DRAWS.lock().unwrap_or_else(|e| e.into_inner());
            let Some(d) = draws.get_mut(&(loc, race)) else { return Ok(Step::None) };
            if is_ours != d.ours {
                info!(loc, artifact = pick.id, ours = is_ours, starts_in_s = starts_in.map(|t| t.as_secs()), deaths = d.deaths, "siege: the artifact is ours, or lost again");
                (d.ours, d.began, d.fought) = (is_ours, None, None);
            }
            let quiet = d.fought.or(d.began).is_some_and(|t| now.saturating_duration_since(t) > FALTERED);
            if d.began.is_some() && quiet {
                info!(loc, artifact = pick.id, here, deaths = d.deaths, "siege: nobody fights for the artifact any more, gathering again");
                (d.began, d.fought) = (None, None);
            }
            let mut phase = phase(is_ours, d.left, d.began.is_some(), starts_in);
            if phase == Phase::Gather && here >= need {
                info!(loc, artifact = pick.id, here, need, starts_in_s = starts_in.map(|t| t.as_secs()), "siege: enough of us, for the artifact");
                d.began = Some(now);
                phase = Phase::Fight;
            }
            phase
        };
        match phase {
            Phase::Over => return Ok(Step::None),
            Phase::Ours => return Ok(Step::WaitAt(pick.kisk)),
            Phase::Gather | Phase::Fight => {}
        }
        if phase == Phase::Fight {
            if let Some((id, role, pos)) = self.artifact_target(&pick) {
                self.attack_siege_npc(s, loc, id, role, pos)?;
                return Ok(Step::Busy);
            }
        }
        if let Some((id, pos)) = self.ally_foe() {
            debug!(target = id, "siege: helping a bot under attack");
            self.engage(s, id, pos)?;
            return Ok(Step::Busy);
        }
        // (a merchant with kisks stands where we arrive; it is placed once the artifact is ours)
        if phase == Phase::Gather && self.kisk_step(s, loc, true, pick.kisk, false)? {
            return Ok(Step::Busy);
        }
        let there = me.distance(&pick.gather) <= GATHERED;
        let far = me.distance(&pick.protector) > 15.0;
        if phase == Phase::Fight && (there || me.distance(&pick.protector) <= GATHER_WALK) {
            // (nothing in sight from here: up to it)
            if far {
                self.move_to(s, pick.protector, 10.0, Goal::Siege { loc, on_foot: true })?;
                if self.on_the_way() {
                    return Ok(Step::Busy);
                }
            }
        }
        // (near it, but on another island: by air as well)
        if !there && far {
            debug!(loc, artifact = pick.id, spot = ?pick.gather, "siege: going to gather for the artifact");
            self.move_to(s, pick.gather, 0.0, Goal::Siege { loc, on_foot: false })?;
            return Ok(match (self.on_the_way(), self.dares.refused) {
                (true, _) => Step::Busy,
                (false, true) => Step::NotNow,
                (false, false) => {
                    debug!(loc, artifact = pick.id, "siege: no way to the artifact for us");
                    self.skip_artifact();
                    Step::None
                }
            });
        }
        self.state = State::Idle { until: now + Duration::from_secs(1) };
        Ok(Step::Busy)
    }

    /// The guard or protector of the artifact to fight now.
    fn artifact_target(&self, pick: &Pick) -> Option<(u32, Role, Position)> {
        let (_, set) = self.artifact(pick.id)?;
        let me = self.world.position;
        let seen: Vec<_> = self.siege_npcs(set).into_iter().filter(|(id, _, p)| p.distance(&pick.protector) <= ITS_GUARDS && !self.blacklisted(*id)).collect();
        let far = |id: u32| {
            let n = self.world.npcs.get(&id).and_then(|n| self.travel.as_ref()?.data.quests.npc(n.info.template_id));
            n.is_some_and(|t| shoots(&t.name))
        };
        let guards: Vec<_> = seen.iter().filter(|(id, r, _)| *r == Role::Guard && self.artifact_fighter(*id)).map(|(id, _, p)| (*id, far(*id), p.distance(&me))).collect();
        let protector = seen.iter().find(|(_, r, _)| *r == Role::Boss).map(|(id, ..)| (*id, self.world.npcs.get(id).is_some_and(|n| n.hp_percent < 100)));
        let id = target(&guards, protector)?;
        seen.into_iter().find(|n| n.0 == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enough_for_any_protector() {
        assert_eq!((bots_needed(40, 130_278), bots_needed(50, 155_157), bots_needed(65, 1_650_327)), (8, 8, 8));
        assert_eq!((bots_needed(50, 517_550), bots_needed(50, 1_650_327)), (21, 67), "held by a player race");
        assert_eq!(bots_needed(1, 0), BOTS_LEAST);
    }

    #[test]
    fn before_the_siege_only() {
        let min = |m: u64| Some(Duration::from_secs(m * 60));
        assert_eq!(phase(false, false, false, min(11)), Phase::Gather);
        assert_eq!(phase(false, false, false, min(10)), Phase::Over, "too late to begin");
        assert_eq!(phase(false, false, true, min(3)), Phase::Fight, "begun in time");
        assert_eq!(phase(false, false, true, min(0)), Phase::Over, "the siege is on");
        assert_eq!(phase(false, false, false, None), Phase::Over, "we don't know when");
        assert_eq!(phase(false, true, true, min(30)), Phase::Over, "left");
        assert_eq!((phase(true, false, false, min(40)), phase(true, false, false, min(2))), (Phase::Ours, Phase::Ours), "no fight");
    }

    #[test]
    fn the_nearer_the_likelier() {
        assert_eq!((drawn(0, 0.5), drawn(1, 0.0), drawn(1, 0.999), drawn(1, 1.0)), (None, Some(0), Some(0), Some(0)));
        let count = |n: usize| (0..600).filter(|i| drawn(3, *i as f32 / 600.0 + 0.0001) == Some(n)).count();
        assert_eq!((count(0), count(1), count(2)), (300, 200, 100));
    }

    #[test]
    fn guards_before_the_protector() {
        let guards = [(1, false, 5.0), (2, true, 30.0), (3, true, 20.0)];
        assert_eq!(target(&guards, Some((9, false))), Some(3), "the nearest of those that shoot");
        assert_eq!(target(&guards[..1], Some((9, false))), Some(1));
        assert_eq!(target(&guards, Some((9, true))), Some(9), "begun: new guards or not");
        assert_eq!((target(&[], Some((9, false))), target(&[], None)), (Some(9), None));
    }

    #[test]
    fn too_many_deaths_there() {
        // (a fortress no other test uses)
        let key = (1, SiegeRace::Elyos);
        let new = |ours| Draw { made: Instant::now(), pick: None, began: None, fought: None, deaths: 0, left: false, ours };
        let left = |k| DRAWS.lock().unwrap().get(&k).unwrap().left;
        DRAWS.lock().unwrap().insert(key, new(false));
        (1..DEATHS_MOST).for_each(|_| died(key.0, key.1));
        assert!(!left(key));
        died(key.0, key.1);
        assert!(left(key));
        let ours = (2, SiegeRace::Elyos);
        DRAWS.lock().unwrap().insert(ours, new(true));
        (0..DEATHS_MOST).for_each(|_| died(ours.0, ours.1));
        assert!(!left(ours), "already ours");
    }
}
