//! Fortress sieges, as attackers: when a fortress our race doesn't hold is under siege
//! (SM_SIEGE_LOCATION_STATE / SM_SIEGE_LOCATION_INFO), Daevas of a high enough level (`joins_from`) go there
//! and break in: the gate, guards in the way, the shield's field generator, then the boss.
//!
//! Server (`FortressSiege`, `Siege`, `SiegeService`): at siege start everyone of another race
//! inside the FORT zone is moved out, so we come after it starts. Fortress teleports serve only
//! the owner race: we fly (island by island, `Bot::air_hop`, after a teleport to a nearer
//! island when that is quicker). While the field generator lives, enemies whose movement
//! touches the shield die. The shield is a mesh over the walls (`nav/shields.txt`), not the FORT
//! zone, which takes in the whole island: flights and walks stay clear of the mesh
//! (`Bot::enemy_shields`), we land on open ground outside a gate and walk in
//! through the broken gate (a dead gate despawns its geo door; the navmesh leaves doors out,
//! so we must not walk past a living one). The race that did the most damage to the boss
//! takes the fortress; rewards (mail) rank players by abyss points earned inside the FORT zone.
//! All fortresses of Reshanta (1011 for bots with the flight time for it), and those in our own race's land, Inggison or Gelkmaros (`NOT_FOR_US`,
//! `gets_to`). No defending yet.
//!
//! The boss of an Inggison or Gelkmaros fortress calls two towers when it is attacked, and can't be hurt until they
//! are gone (`TOWERS`): a few hold it, the others take the towers. With an inner gate behind the outer one (`entrances`)
//! we come to the outer one, and `march` breaks one after the other.
//!
//! Before (`early_step`): the server announces every hour which fortresses come under siege at the next
//! (SM_FORTRESS_STATUS). Bots set out `EARLY` before that, take an artifact near the fortress (`artifact`) and wait
//! there, or off the gate, outside the FORT zones, where their kisks survive the start (`kisk`); when it starts all go
//! to the gate, and artifacts are left alone. Not with a player leading them.
//!
//! Once it is on nobody waits for anybody (the user, 2026-12-24: it only costs time), but for the group's kisk
//! while one is on its way, 90 s at most (`kisk::kisk_awaited`). `approach` picks the
//! gate with the safer way, and ground out of the guards' notice to land on; from there, from the waiting
//! place or from a kisk after a death, bots walk to the gate round the guards. Who carries a kisk places it
//! where it lands. A guard or monster at one of ours is fought by all near it (`ally_foe`).
//! (In the siege of 2026-12-24 09:41 they gathered 17 m from a guard with 448,689 HP that sees 20 m all
//! round, as every template without `sangle` does, and died to it one by one, 76 times.)
//!
//! Inside (`march`): to the generator and the boss, killing the guards along the next `LEG` m of the way that
//! those near can beat (`beatable`). Where the boss would be on whoever hits the generator, it goes first (`aims`), and
//! once it fights one of ours all near it are on it (`boss_call`). Every bot reports where it is once a second (`siege_tick`). In
//! the siege of 2026-12-24 01:18 37 bots stood in the courtyard of 1132 until its end: the boss is 39 m away in a
//! straight line and 231 m on foot, which the length rule for fights refused (`bot::walk_worth_it`).
//!
//! As one force (the user, 2026-12-25): the first bot of a race to join settles the fortress for all of them (`Force`),
//! the hardest one that at least half of those online who can join a siege can join (`siege_ready`, `most_can`),
//! and they go on to another only when it is won. The guards around the boss go before it, a few hold it meanwhile
//! (`boss_or_guard`). It heals fully within half a minute of nobody fighting it: then, and only then, they gather
//! before going in again, 5 min at most (`regroups`). A gate where too many die is left for another (`died_at_gate`).
//!
//! Lost (`leave_lost_fortress`): when a siege ends and the fortress isn't ours, whoever of us stands in it or near
//! its guards leaves at once, on that siege or not: Return or Escape, else on foot or by air to the nearest ground
//! out of their notice. The gates and the shield are gone then (`FortressSiege.onSiegeFinish`: the PEACE set has no
//! gates, and `PassByMaterialService` wants the fortress vulnerable). In the siege of 2026-12-25 the losers went
//! back to their quests inside, and the new owner's guards killed seven of them within 4 min.

use std::collections::{HashMap, HashSet};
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
use super::artifact;
use super::danger::{notice_ranges, way_danger, Foe};
use super::jobs::{Ask, JobKind};
use super::kisk::{self, Carry};
use super::ways::Trip;
use super::{Bot, Goal, State};
use crate::stats::Stats;

/// Players do 10 % less damage for every level a monster is above them, but for the first two, and none at all from
/// 12 (`StatFunctions.getNpcLevelDiffMod`). We join from this many levels below the boss, at half our damage; the
/// lower fortresses (boss level up to `LOWER_BOSS_LEVEL`) from `MIN_LEVEL`.
const LEVELS_BELOW: u8 = 7;
pub(super) const MIN_LEVEL: u8 = 30;
const LOWER_BOSS_LEVEL: u8 = 45;
/// Fortresses of this boss level are only worth it with so many of us who can join.
const HIGH_BOSS_LEVEL: u8 = 65;
const HIGH_FORCE: usize = 24;
/// The Divine Fortress: its only way in is the hole at the top of the core's shell. For those with the flight time
/// for it, serums included (`Bot::flies_into_core`).
const IN_THE_CORE: u32 = 1011;
/// Kaldor's: no walk leads there from where we arrive
/// (holes in the navmesh). Those of Panesterra: another kind of siege, and the
/// server's schedule has them switched off.
const NOT_FOR_US: [u32; 5] = [7011, 10111, 10211, 10311, 10411];
/// How often a bot says which sieges it could join, how long that counts, and how long a siege is known before our race
/// settles on one: all have said so by then.
const READY_EVERY: Duration = Duration::from_secs(20);
const READY_FRESH: Duration = Duration::from_secs(60);
const SETTLE: Duration = Duration::from_secs(45);
const INGGISON: u32 = 210050000;
const GELKMAROS: u32 = 220070000;
/// The protection towers that the boss of an Inggison or Gelkmaros fortress calls once it is attacked
/// (`BalaureaFortressProtectorAI`): nothing hurts it until both are gone. Elyos, Asmodian, Balaur.
const TOWERS: [u32; 6] = [297163, 297165, 297168, 297170, 297173, 297175];
const MAX_DEATHS: u32 = 5;
/// No siege target found (or reached) for this long: leave.
const NO_TARGET_FOR: Duration = Duration::from_secs(20 * 60);
/// Where we land outside: a spot this much farther from every guard and monster than it notices us, the
/// shortest walk from the gate, which is at least `GATHER_FROM` and at most `GATHER_WALK` m. Bots are there
/// within `GATHER_NEAR` of it.
const GATHER_CLEAR: f32 = 20.0;
const GATHER_NEAR: f32 = 10.0;
const GATHER_FROM: f32 = 50.0;
const GATHER_WALK: f32 = 250.0;
/// From this near (or nearer) we walk to the gate, from farther we fly to the landing place first …
const GATE_WALK: f32 = 900.0;
/// … and this far before the gate `march` takes over.
const AT_GATE: f32 = 45.0;
/// Two ways to a gate as dangerous as each other: the weights differ by less (`danger::Worst`).
const AS_SAFE: f32 = 0.5;
/// A guard with more HP than this for each of us near it is left alone unless it is on us or stands in the
/// way. (Measured on 2026-12-24: about four bots at a time of level 30-43 took 36,000 HP off one in 50 s.)
const HP_EACH: u32 = 25_000;
/// … and more for us at a higher level, as guards have there (a guess: those of level 65 have 155,000 to 460,000).
fn hp_each(level: u8) -> u32 {
    match level {
        0..=45 => HP_EACH,
        46..=55 => HP_EACH * 2,
        _ => HP_EACH * 3,
    }
}
/// Fighting for another bot takes this much HP (percent).
const HELP_HP: u32 = 50;
const STAGE_OFFSET: f32 = 15.0;
/// Still at the waiting place.
const STAGED: f32 = 25.0;
/// A fortress left (or found out of reach) is not joined again for this long (a siege lasts 1 h).
const GAVE_UP_FOR: Duration = Duration::from_secs(70 * 60);
/// … after no way to its map from where we stood: we may stand elsewhere soon.
const NO_WAY_FOR: Duration = Duration::from_secs(5 * 60);
/// An announced siege: we set out this long before it starts (at once where we don't know when: we
/// logged in after the announcement) …
const EARLY: Duration = Duration::from_secs(45 * 60);
/// … and leave when it hasn't started this long after it should have, or after it was called off, or
/// after this long in all (announced at most an hour before).
const EARLY_GRACE: Duration = Duration::from_secs(5 * 60);
const EARLY_MOST: Duration = Duration::from_secs(70 * 60);
/// The waiting place moves on for monsters found there, this often.
const EARLY_MOVES: usize = 3;
/// Inside the fortress we go this many meters at a time, and look for guards again.
const LEG: f32 = 60.0;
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
/// While guards stand around the boss (this near it, at its height), a third of those near hold it, at
/// most this many; the others kill those guards.
const BOSS_ROOM: f32 = 25.0;
const HOLD_MOST: usize = 8;
/// The boss heals when nobody fights it (a quarter every 6 s): after this long it is as good as new, …
const BOSS_RESET: Duration = Duration::from_secs(25);
/// … and bots gather again before they go for it: this near each other, this many (more where they have to
/// drop into its hall), for at most this long from the first one there. Then they have this long to get at it.
const REGROUP_NEAR: f32 = 60.0;
const REGROUP: usize = 10;
const REGROUP_HALL: usize = 30;
const REGROUP_FOR: Duration = Duration::from_secs(5 * 60);
const REGROUP_GO: Duration = Duration::from_secs(60);
/// Gathered, but some lack a buff one of them can give: so long from the first one there.
const BUFFS_WAIT: Duration = Duration::from_secs(20);
/// Without a drop they gather this far before the boss; nearer they are in its room already.
const REGROUP_AT: std::ops::RangeInclusive<f32> = 40.0..=80.0;
/// So many of ours dead within this long and this near a gate that is still nearly whole: to another one.
const GATE_DEATHS_MOST: usize = 10;
const GATE_DEATHS_IN: Duration = Duration::from_secs(5 * 60);
const GATE_AREA: f32 = 60.0;
/// Who is farther than this above or below a gate isn't at it, but on another storey.
const GATE_STOREY: f32 = 15.0;
const GATE_WHOLE: u8 = 95;
/// A gate with less than this left is finished, though another one is open.
const GATE_NEARLY: u8 = 20;
/// This near a gate's place we would see it: not there for this long, it is broken.
const GATE_SEEN: f32 = 50.0;
/// The same for the field generator.
const GENERATOR_SEEN: f32 = 30.0;
const GATE_GONE: Duration = Duration::from_secs(5);
/// The fortress our race goes for is kept in mind this long at most.
const FORCE_FOR: Duration = Duration::from_secs(150 * 60);
/// A lost fortress: this near its guards we leave, for at most this long. This much farther off than they notice
/// us we are safe, looked for up to so far away.
const LOST_NEAR: f32 = 100.0;
const LOST_FOR: Duration = Duration::from_secs(5 * 60);
const LOST_CLEAR: f32 = 20.0;
const LOST_SEARCH: f32 = 600.0;
/// So many of the nearest such places are tried for a way there; each guard that notices us on it is as bad as so
/// many metres more.
const LOST_PLACES: usize = 12;
const NOTICED_COST: f32 = 60.0;
/// Hit within this long somebody is after us; one still at us after `OUTRUN` can't be outrun.
const LOST_HIT: Duration = Duration::from_secs(4);
const OUTRUN: Duration = Duration::from_secs(10);
/// Return or Escape is cast, and a way out set out on, this often at most.
const LOST_CASTS: u8 = 3;
const LOST_MOVES: u8 = 12;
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
    /// The enemy player hitting it.
    attacker: Option<u32>,
    /// The guard or monster hitting it (not the boss).
    foe: Option<u32>,
    /// The boss, when it fights this bot or this bot it.
    boss: Option<u32>,
    /// It waits for the others before going for the boss again.
    regroup: bool,
    /// What it can do about a kisk for its team.
    kisk: Carry,
    seen: Instant,
}

/// How the bots of a race come to a fortress: which gate, and where they land.
#[derive(Debug, Clone, Copy)]
struct Approach {
    gate: usize,
    spot: Position,
    made: Instant,
}
/// (fortress, its owner, our race) → approach.
type Approaches = HashMap<(u32, SiegeRace, SiegeRace), Approach>;
static APPROACHES: LazyLock<Mutex<Approaches>> = LazyLock::new(Default::default);

/// Where the bots wait for a siege to start.
#[derive(Debug, Clone)]
struct Waiting {
    spot: Option<Position>,
    /// Monsters found there that the data doesn't have there.
    avoid: Vec<([f32; 3], f32)>,
}
/// (fortress, its owner, gate, our race) → waiting place, looked for once. (The gates and guards of another owner are
/// others.)
type Waits = HashMap<(u32, SiegeRace, usize, SiegeRace), Waiting>;
static WAITING: LazyLock<Mutex<Waits>> = LazyLock::new(Default::default);
/// When the fortresses take on their announced state: what one bot was told holds for all (the server
/// says it on the hour only).
static NEXT_STATE_AT: LazyLock<Mutex<Option<Instant>>> = LazyLock::new(Default::default);

/// Our bots on a siege, by object id (one process): group members join theirs.
static SIEGERS: LazyLock<Mutex<HashMap<u32, Sieger>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Fortress → the drop to its boss (`drop_in`), looked for once.
static DROPS: LazyLock<Mutex<HashMap<u32, Option<Leap>>>> = LazyLock::new(Default::default);

/// The one fortress the bots of a race go for (the user: a single force).
#[derive(Debug, Clone, Copy)]
struct Force {
    loc: u32,
    made: Instant,
    /// It has come under siege.
    on: bool,
}
static FORCES: LazyLock<Mutex<HashMap<SiegeRace, Force>>> = LazyLock::new(Default::default);
/// What a bot could join (`siege_ready`).
#[derive(Debug, Clone)]
struct Ready {
    race: SiegeRace,
    can: Vec<u32>,
    seen: Instant,
}
/// Our bots online (one process), by object id.
static READY: LazyLock<Mutex<HashMap<u32, Ready>>> = LazyLock::new(Default::default);
/// (our race, fortress) → since when one of us could join it, and when one last said so.
type Since = HashMap<(SiegeRace, u32), (Instant, Instant)>;
static OPEN_SINCE: LazyLock<Mutex<Since>> = LazyLock::new(Default::default);
/// (fortress, its owner) → the gates that lead in from outside (`entrances`), looked for once.
type Entrances = HashMap<(u32, SiegeRace), Vec<usize>>;
static ENTRANCES: LazyLock<Mutex<Entrances>> = LazyLock::new(Default::default);
/// Fortress → when its field generator fell, or wasn't there any more: its shield is down for the rest of the siege
/// (`PassByMaterialService`).
static SHIELD_DOWN: LazyLock<Mutex<HashMap<u32, Instant>>> = LazyLock::new(Default::default);

fn shield_down(loc: u32) -> bool {
    SHIELD_DOWN.lock().unwrap_or_else(|e| e.into_inner()).get(&loc).is_some_and(|t| t.elapsed() < GAVE_UP_FOR)
}

fn set_shield(loc: u32, down: bool) {
    let known = shield_down(loc);
    if known == down {
        return;
    }
    let mut fallen = SHIELD_DOWN.lock().unwrap_or_else(|e| e.into_inner());
    if down {
        fallen.insert(loc, Instant::now());
    } else {
        fallen.remove(&loc);
    }
    info!(loc, down, "siege: the shield of the fortress");
}

/// (fortress, its owner) → where to go by on the way to its generator (`round_shield`), looked for once.
type Rounds = HashMap<(u32, SiegeRace), Option<[f32; 3]>>;
static ROUNDS: LazyLock<Mutex<Rounds>> = LazyLock::new(Default::default);
/// Siege NPCs one of our bots saw die: another bot may have missed it.
static FALLEN: LazyLock<Mutex<HashMap<u32, Instant>>> = LazyLock::new(Default::default);
/// (fortress, our race) → when its boss last fought one of ours.
static BOSS_FOUGHT: LazyLock<Mutex<HashMap<(u32, SiegeRace), Instant>>> = LazyLock::new(Default::default);
/// (fortress, our race) → bots gather again before the boss: since when, and when they went.
type Regroups = HashMap<(u32, SiegeRace), (Instant, Option<Instant>)>;
static REGROUPS: LazyLock<Mutex<Regroups>> = LazyLock::new(Default::default);
/// (fortress, our race, gate) → when ours died at it, and gates we left for that.
type AtGates<T> = HashMap<(u32, SiegeRace, usize), T>;
static GATE_DEATHS: LazyLock<Mutex<AtGates<Vec<Instant>>>> = LazyLock::new(Default::default);
static GATES_LEFT: LazyLock<Mutex<AtGates<Instant>>> = LazyLock::new(Default::default);
/// (fortress, gate) broken, whoever did it, as one of our bots saw: all of both races go in there.
static GATES_OPEN: LazyLock<Mutex<HashMap<(u32, usize), Instant>>> = LazyLock::new(Default::default);

pub(super) fn gate_open(loc: u32, gate: usize) -> bool {
    GATES_OPEN.lock().unwrap_or_else(|e| e.into_inner()).get(&(loc, gate)).is_some_and(|t| t.elapsed() < GAVE_UP_FOR)
}

/// A gate is broken (or stands after all): who was to go to another one that holds takes the open one.
fn set_gate(loc: u32, gate: usize, open: bool) {
    {
        let mut gates = GATES_OPEN.lock().unwrap_or_else(|e| e.into_inner());
        let known = gates.get(&(loc, gate)).is_some_and(|t| t.elapsed() < GAVE_UP_FOR);
        if known == open {
            return;
        }
        if open {
            gates.insert((loc, gate), Instant::now());
        } else {
            gates.remove(&(loc, gate));
        }
    }
    info!(loc, gate, open, "siege: a gate is open, or stands again");
    APPROACHES.lock().unwrap_or_else(|e| e.into_inner()).retain(|(l, ..), a| *l != loc || gate_open(loc, a.gate));
}

/// The gates worth going to: the open ones, else those where not too many of us died, else all.
fn gates_to_take(gates: &[usize], open: impl Fn(usize) -> bool, left: impl Fn(usize) -> bool) -> Vec<usize> {
    let some = |keep: &dyn Fn(usize) -> bool| Some(gates.iter().copied().filter(|g| keep(*g)).collect::<Vec<_>>()).filter(|v| !v.is_empty());
    some(&open).or_else(|| some(&|g| !left(g))).unwrap_or_else(|| gates.to_vec())
}

fn gate_left(loc: u32, race: SiegeRace, gate: usize) -> bool {
    GATES_LEFT.lock().unwrap_or_else(|e| e.into_inner()).get(&(loc, race, gate)).is_some_and(|t| t.elapsed() < GAVE_UP_FOR)
}

/// One of ours died at a gate that holds: enough of them, and our race takes another way in (`approach`).
fn died_at_gate(loc: u32, race: SiegeRace, gate: usize) {
    let now = Instant::now();
    let many = {
        let mut deaths = GATE_DEATHS.lock().unwrap_or_else(|e| e.into_inner());
        let at = deaths.entry((loc, race, gate)).or_default();
        at.retain(|t| now.duration_since(*t) < GATE_DEATHS_IN);
        at.push(now);
        at.len()
    };
    if many < GATE_DEATHS_MOST || gate_left(loc, race, gate) {
        return;
    }
    GATES_LEFT.lock().unwrap_or_else(|e| e.into_inner()).insert((loc, race, gate), now);
    APPROACHES.lock().unwrap_or_else(|e| e.into_inner()).retain(|(l, _, r), a| !(*l == loc && *r == race && a.gate == gate));
    info!(loc, gate, deaths = many, "siege: too many of us die at this gate, another one if there is a way");
}

/// Our session ended (logout, disconnect, relog): not on any siege any more. The next session's
/// bot starts without one (TODO 34.16).
pub(super) fn session_over(me: u32) {
    SIEGERS.lock().unwrap_or_else(|e| e.into_inner()).remove(&me);
    READY.lock().unwrap_or_else(|e| e.into_inner()).remove(&me);
}

#[derive(Debug)]
struct Joined {
    loc: u32,
    joined: Instant,
    deaths: u32,
    /// Since when nothing was within reach to attack; not counted on the way there.
    last_target: Option<Instant>,
    /// At the gate, or past it.
    off: bool,
    /// The siege NPC we went for last (kills are counted when it dies).
    fighting: Option<u32>,
    /// The siege hasn't started yet.
    early: Option<Early>,
    /// The gate we are outside of while it holds, what it has left (percent), and our race.
    at_gate: Option<(SiegeRace, usize, u8)>,
    /// Gates we should see and don't, since when.
    missing: HashMap<usize, Instant>,
    /// The same for the generator.
    no_generator: Option<Instant>,
    /// Waiting for the others before the boss.
    regroup: bool,
}

/// Waiting for a siege to start.
#[derive(Debug, Clone, Copy, Default)]
struct Early {
    /// Since when it isn't announced any more.
    off: Option<Instant>,
    /// At the waiting place.
    there: bool,
    /// Our race, while we are after an artifact or wait by it.
    taking: Option<SiegeRace>,
    /// We can't get to it: off the gate for us.
    skip: bool,
}

/// A fortress that somebody else holds after its siege, while we get away from it.
#[derive(Debug)]
struct Lost {
    loc: u32,
    map: u32,
    since: Instant,
    /// What stands in it, and how near it notices us.
    guards: Vec<([f32; 3], f32)>,
    /// We were near it: on our way out.
    leaving: bool,
    /// Where to, and whether on foot.
    to: Option<(Position, bool)>,
    /// No walk got under way (a shut door, say): by air.
    no_walk: bool,
    moves: u8,
    casts: u8,
    /// Under attack since.
    hit: Option<Instant>,
    /// The one we fight, as it can't be outrun.
    stand: Option<u32>,
}

impl Lost {
    /// How far the nearest guard is.
    fn nearest(&self, map: u32, me: Position) -> f32 {
        if map != self.map {
            return f32::MAX;
        }
        self.guards.iter().map(|(at, _)| path_len([me.x, me.y, me.z], &[*at])).fold(f32::MAX, f32::min)
    }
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
    /// We gave up on one: none at all until then (our race stays together, the user).
    out_until: Option<Instant>,
    reported: Option<Instant>,
    /// When we last said what we could join.
    ready_at: Option<Instant>,
    /// Fortresses we saw under siege, ours to join or not.
    seen_on: HashSet<u32>,
    lost: Option<Lost>,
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
            // (what it cost to take an artifact says nothing about the siege)
            match j.early.and_then(|e| e.taking) {
                Some(race) => artifact::died(j.loc, race),
                None => j.deaths += 1,
            }
            j.last_target = None;
            j.fighting = None;
            // (we come back to life far away: the way to the gate again)
            j.off = false;
            j.regroup = false;
            j.missing.clear();
            if let Some((race, gate, _)) = j.at_gate.take().filter(|g| g.2 >= GATE_WHOLE) {
                died_at_gate(j.loc, race, gate);
            }
            if let Some(e) = j.early.as_mut() {
                e.there = false;
            }
        }
    }
}

/// What a siege NPC is to us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    Gate,
    Generator,
    Boss,
    /// What keeps the boss from harm (`TOWERS`).
    Tower,
    Guard,
}

/// A tower of a fortress boss (its template has no `abyss_type`).
pub(super) fn is_tower(npc: u32) -> bool {
    TOWERS.contains(&npc)
}

fn role(set: &SiegeSet, npc: u32) -> Option<Role> {
    if is_tower(npc) {
        Some(Role::Tower)
    } else if set.gates.iter().chain(&set.more_gates).any(|g| g.npc == npc) {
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

pub(super) fn our_siege_race(race: Race) -> SiegeRace {
    if race == Race::Asmodian {
        SiegeRace::Asmodians
    } else {
        SiegeRace::Elyos
    }
}

pub(super) fn race_id(r: SiegeRace) -> u8 {
    match r {
        SiegeRace::Elyos => 0,
        SiegeRace::Asmodians => 1,
        SiegeRace::Balaur => 2,
    }
}

/// Whether bots of `race` get to the fortresses on `map`. Not to those in the other race's land: the way there is
/// through Silentera Canyon, where no walk leads from the entrance to the exits.
fn gets_to(map: u32, race: SiegeRace) -> bool {
    match map {
        INGGISON => race == SiegeRace::Elyos,
        GELKMAROS => race == SiegeRace::Asmodians,
        _ => true,
    }
}

/// From which level we join the siege of a fortress whose boss is of `boss_level`.
fn joins_from(boss_level: u8) -> u8 {
    if boss_level <= LOWER_BOSS_LEVEL {
        MIN_LEVEL
    } else {
        boss_level - LEVELS_BELOW
    }
}

/// The fortresses most of our bots can join, of what each of them `can`; at a high level (`boss`) only with enough
/// of us. (Who can join none doesn't count.)
fn most_can(can: &[Vec<u32>], boss: impl Fn(u32) -> u8) -> HashSet<u32> {
    let bots = can.iter().filter(|c| !c.is_empty()).count();
    let mut count: HashMap<u32, usize> = HashMap::new();
    for id in can.iter().flatten() {
        *count.entry(*id).or_default() += 1;
    }
    count.into_iter().filter(|(id, n)| n * 2 >= bots && (*n >= HIGH_FORCE || boss(*id) < HIGH_BOSS_LEVEL)).map(|(id, _)| id).collect()
}

/// The fortress to join: under siege, held by someone else, one our level can take on (`test`: any),
/// not given up lately; one a group member is on first, then one the other race's bots don't go for
/// (`taken`: theirs), then the one with the strongest boss, then one they can't go for, as it is their race's,
/// else the nearest (same map first).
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
    taken: Option<u32>,
    map: u32,
    at: Position,
    now: Instant,
    soon: bool,
) -> Option<u32> {
    let open = |id: u32| {
        let (Some(s), Some(f)) = (sieges.get(&id), forts.get(&id)) else { return false };
        (if soon { !s.vulnerable && s.next_state == 1 } else { s.vulnerable })
            && s.race != race_id(race)
            && !NOT_FOR_US.contains(&id)
            && gets_to(f.world, race)
            && (test || (f.boss_level > 0 && level >= joins_from(f.boss_level)))
            && f.sets.contains_key(&SiegeRace::from_id(s.race).unwrap_or(SiegeRace::Balaur))
            && gave_up.get(&id).is_none_or(|until| now >= *until)
    };
    if let Some(&id) = members_on.iter().find(|&&id| open(id)) {
        return Some(id);
    }
    forts
        .values()
        .filter(|f| open(f.id))
        .min_by(|a, b| {
            let d = |f: &Fortress| {
                let boss = f.sets.values().find_map(|s| s.bosses.first()).map(|b| Position { x: b.x, y: b.y, z: b.z, heading: 0 });
                let both = sieges.get(&f.id).is_some_and(|s| s.race == race_id(SiegeRace::Balaur));
                (taken == Some(f.id), u8::MAX - f.boss_level, both, f.world != map, boss.map_or(f32::MAX, |p| p.distance(&at)))
            };
            let (da, db) = (d(a), d(b));
            (da.0, da.1, da.2, da.3).cmp(&(db.0, db.1, db.2, db.3)).then(da.4.total_cmp(&db.4))
        })
        .map(|f| f.id)
}

/// What the choice our race has made means for a bot that looks for a siege.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    /// None made, or that one is ours now, or all is over: free to choose.
    Free,
    /// This one and no other.
    Only(u32),
}

/// `ours`: our race holds it now, so we killed its boss. `on`: under siege, `was_on`: it was before, `soon`:
/// announced. `others`: other fortresses we could take are still under siege; we don't scatter to them.
fn choice(loc: u32, ours: bool, on: bool, was_on: bool, soon: bool, others: bool) -> Choice {
    if ours || !(on || soon || (was_on && others)) {
        Choice::Free
    } else {
        Choice::Only(loc)
    }
}

/// How many of the `near` hold the boss while others clear its room.
fn holders(near: usize) -> usize {
    (near / 3).clamp(1, HOLD_MOST)
}

/// Guards that kill from afar go first: mages, scouts, archers.
pub(super) fn shoots(name: &str) -> bool {
    ["mage", "magus", "scout", "bow", "archer", "ranger", "sniper"].iter().any(|n| name.contains(n))
}

/// Whether to go for the boss now: it fights one of ours or did a moment ago (`since`), it never fought us, it
/// is hurt, enough of us are `here` (of `all` on this siege), or we waited long enough.
fn goes_in(since: Option<Duration>, hurt: bool, here: usize, all: usize, want: usize, waited: Duration) -> bool {
    since.is_none_or(|t| t < BOSS_RESET) || hurt || here >= want.min(all) || waited >= REGROUP_FOR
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

/// Whether to set out for an announced siege that starts at `starts` (`None`: we don't know when).
fn sets_out_early(starts: Option<Instant>, now: Instant) -> bool {
    starts.is_none_or(|t| now + EARLY >= t && now < t + EARLY_GRACE)
}

/// Whether to give up waiting for a siege: joined for `joined`, `past` its start, called off for `off`.
fn waited_in_vain(joined: Duration, past: Option<Duration>, off: Option<Duration>) -> bool {
    joined > EARLY_MOST || past.is_some_and(|d| d > EARLY_GRACE) || off.is_some_and(|d| d > EARLY_GRACE)
}

/// What fights for the fortress. (The guards of 1221, 1231 and 1241 have no type; gates, wells and charges have `GUARD`.)
fn is_guard(abyss_type: &str, ai: &str) -> bool {
    match abyss_type {
        "GUARD" | "DEFENDER" => !matches!(ai, "fortressgate" | "spring" | "noaction"),
        "" => ai == "aggressive",
        _ => false,
    }
}

/// What stands in the fortress and notices us.
pub(super) fn guards_of(quests: &QuestData, set: &SiegeSet) -> Vec<Foe> {
    set.others
        .iter()
        .chain(&set.bosses)
        .filter_map(|n| {
            let t = quests.npc(n.npc);
            let watchful = t.is_none_or(|t| t.ai.starts_with("aggressive") || matches!(t.ai.as_str(), "siege_mine" | "fortress_protector" | "balaurea_fortress_protector"));
            watchful.then(|| Foe::new(n.npc, t, [n.x, n.y, n.z]))
        })
        .filter(|f| f.reach() > 0.0)
        .collect()
}

/// Where they stand and how near they notice us.
pub(super) fn siege_foes(quests: &QuestData, set: &SiegeSet) -> Vec<([f32; 3], f32)> {
    notice_ranges(&guards_of(quests, set))
}

/// Where to land outside `gate`: on the side away from the boss, under the open sky (`open`), out of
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

/// How to go on outside the fortress.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Leg {
    /// This many metres of the walk to the gate.
    Walk(f32),
    /// To the landing place.
    Land,
    There,
}

/// `left` m to walk to the gate (`None`: no walk leads there), `at_spot`: at the landing place, `stops`: with a
/// kisk to place there, or one of the group's to wait for. (At the spot the kisk had its chance: on, whatever
/// came of it.)
fn next_leg(left: Option<f32>, at_spot: bool, stops: bool) -> Leg {
    match left {
        Some(left) if left <= AT_GATE + STAGE_OFFSET && (at_spot || !stops) => Leg::There,
        Some(left) if at_spot || !stops => Leg::Walk(left - AT_GATE),
        _ if at_spot => Leg::There,
        _ => Leg::Land,
    }
}

/// Whether a siege just ended with the fortress in other hands than ours. `was_on`: we saw it under siege.
fn is_lost(was_on: bool, now: &SiegeLoc, ours: SiegeRace) -> bool {
    was_on && !now.vulnerable && now.race != race_id(ours)
}

/// Whether we are done leaving a lost fortress, and why: `nearest`: how far its nearest guard is, `there`: at the
/// place we went to.
fn left_behind(after: Duration, nearest: f32, there: bool) -> Option<&'static str> {
    if nearest > LOST_NEAR {
        Some("away from it")
    } else if there {
        Some("out of its guards' notice")
    } else if after >= LOST_FOR {
        Some("too long")
    } else {
        None
    }
}

/// Whether to turn on what is after us instead of running on: it has been at us for `hit_for`, and we can beat it.
fn turns_on(hit_for: Duration, beatable: bool) -> bool {
    beatable && hit_for >= OUTRUN
}

/// What the way out along `way` costs: its length, and more for every guard that notices us on it.
fn way_out_cost(from: Position, way: &[[f32; 3]], guards: &[([f32; 3], f32)]) -> f32 {
    let notices = |at: &[f32; 3], reach: f32| off_way(Position { x: at[0], y: at[1], z: at[2], heading: 0 }, from, way, reach).is_some_and(|d| d <= reach);
    let noticed = guards.iter().filter(|(at, reach)| *reach > 0.0 && notices(at, *reach)).count();
    path_len([from.x, from.y, from.z], way) + noticed as f32 * NOTICED_COST
}

/// The gate to take of `(gate, danger of its way, the other race's bots take it, how far)`.
fn safer_gate(gates: &[(usize, f32, bool, f32)]) -> Option<usize> {
    let least = gates.iter().map(|g| g.1).min_by(f32::total_cmp)?;
    gates.iter().filter(|g| g.1 < least + AS_SAFE).min_by(|a, b| a.2.cmp(&b.2).then(a.3.total_cmp(&b.3))).map(|g| g.0)
}

/// Whether `bots` of us at `level` can beat a guard with `percent` of `max_hp` left (0: unknown).
fn can_beat(max_hp: u32, percent: u32, bots: usize, level: u8) -> bool {
    max_hp as u64 * percent as u64 / 100 <= hp_each(level) as u64 * bots as u64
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

/// Whether we are at a gate and it keeps us out. (Not from within: the hall of 1141 is 52 m from its gate 0. Bots
/// that came in by gate 1 took that for the gate their race had left, and flew out to the other one, again and
/// again, 2026-12-25. Nor from below: the ramp down to the hall of 1132 passes 35 m under its gate 1. Bots that came in
/// by gate 0 were sent back to it from there, round and round, 2026-12-26.)
fn at_gate(me: Position, gate: Position, boss: Position) -> bool {
    gate.distance(&me) <= GATE_AREA && (me.z - gate.z).abs() <= GATE_STOREY && outside(me, gate, boss)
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

/// A way from `from` to `to` by `via`, clear of the shields: what it leads over, and how many corners lead to `via`.
fn way_by(nav: &NavMap, shields: &[&aion_nav::Shield], from: [f32; 3], via: [f32; 3], to: [f32; 3]) -> Option<(Vec<[f32; 3]>, usize)> {
    let clear = |a: [f32; 3], w: &[[f32; 3]]| shields.iter().all(|s| !s.crossed_by_path(a, w));
    let mut way = nav.find_path(from, via).filter(|w| clear(from, w))?;
    let n = way.len();
    way.extend(nav.find_path(via, to).filter(|w| clear(via, w))?);
    Some((way, n))
}

/// The place to go by where the shortest way from `from` to `to` clips the shield (2011: between its inner gate and the
/// generator, 3 m inside the edge of the dome). Away from the shield's edge, the shortest such way. Only where the
/// `boss` is behind the shield: at 1131 in a player race's hands it isn't, and the generator is left alone.
fn round_shield(nav: &NavMap, shields: &[&aion_nav::Shield], from: [f32; 3], to: [f32; 3], boss: [f32; 3]) -> Option<[f32; 3]> {
    if nav.find_path(from, boss).is_none_or(|w| shields.iter().all(|s| !s.crossed_by_path(from, &w))) {
        return None;
    }
    let way = nav.find_path(from, to)?;
    let mut a = from;
    let mut clips = Vec::new();
    for &b in &way {
        if shields.iter().any(|s| s.crossed_by_path(a, &[b])) {
            clips.extend([a, b]);
        }
        a = b;
    }
    let around = clips.iter().flat_map(|c| (1..=6).flat_map(move |r| (0..12).map(move |i| (*c, r as f32 * 5.0, i as f32 * std::f32::consts::TAU / 12.0))));
    around
        .filter_map(|(c, r, a)| nav.nearest_ground([c[0] + r * a.cos(), c[1] + r * a.sin(), c[2]]))
        .filter_map(|q| way_by(nav, shields, from, q, to).map(|(w, _)| (path_len(from, &w), q)))
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, q)| q)
}

/// The gates that lead in from outside: with a way to the boss (the lower gate of 1251 has none), and not behind
/// another one (1011 and the fortresses of Inggison and Gelkmaros have an inner gate). By index; all if none does.
pub(super) fn entrances(nav: &NavMap, set: &SiegeSet) -> Vec<usize> {
    let at = |b: &SiegeSpawn| [b.x, b.y, b.z];
    let all = || (0..set.gates.len()).collect();
    let (Some(first), Some(boss)) = (set.gates.first(), set.bosses.first()) else { return all() };
    let leap = drop_in(nav, at(first), at(boss));
    let ways: Vec<Option<Vec<[f32; 3]>>> = set.gates.iter().map(|g| march_way(nav, at(g), at(boss), leap).map(|m| m.corners)).collect();
    let length = |i: usize| ways[i].as_ref().map(|w| path_len(at(&set.gates[i]), w));
    let place = |i: usize| Position { x: set.gates[i].x, y: set.gates[i].y, z: set.gates[i].z, heading: 0 };
    let behind = |i: usize, j: usize| {
        let Some(way) = ways[j].as_ref().filter(|_| i != j && length(j) > length(i)) else { return false };
        off_way(place(i), place(j), way, GATE_HEIGHT).is_some_and(|d| d <= GATE_NEAR)
    };
    let outer: Vec<usize> = (0..ways.len()).filter(|&i| ways[i].is_some() && !(0..ways.len()).any(|j| behind(i, j))).collect();
    if outer.is_empty() {
        all()
    } else {
        outer
    }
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
        let forts = &t.data.siege.fortresses;
        // (the siege is over, and its shield with it: out through it)
        // (and without its generator it is down during a siege already: at Inggison and Gelkmaros the boss is behind it)
        let fell = |id: u32| self.world.sieges.get(&id).is_some_and(|l| l.vulnerable) && shield_down(id);
        let down = |s: &aion_nav::Shield| shield_fortress(forts, map, s).is_some_and(|id| self.siege.lost.as_ref().is_some_and(|l| l.loc == id) || fell(id));
        shields.iter().filter(|s| shield_deadly(forts, &self.world.sieges, map, s, race) && !down(*s)).collect()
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
            self.kisk.wait_over("off the siege");
        }
    }

    /// Too much for us: not another fortress either, this hour.
    fn give_up_siege(&mut self, why: &str) {
        self.siege.out_until = Some(Instant::now() + GAVE_UP_FOR);
        self.leave_siege(why);
    }

    /// No way to its map from here: another try before long.
    fn no_way_to_siege(&mut self, why: &str) {
        let loc = self.siege.joined.as_ref().filter(|j| j.early.is_none()).map(|j| j.loc);
        self.leave_siege(why);
        if let Some(loc) = loc {
            self.siege.gave_up.insert(loc, Instant::now() + NO_WAY_FOR);
        }
    }

    fn report(&self, loc: u32) -> Sieger {
        let target = match &self.state {
            State::Attacking { target, .. } => Some(*target),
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
            boss: boss.filter(|id| target == Some(*id) || self.fighting_us(*id)),
            regroup: self.siege.joined.as_ref().is_some_and(|j| j.regroup),
            kisk: self.kisk_carry(),
            attacker: super::player_attacker(&self.world, &self.blacklist).map(|(id, _)| id),
            foe: self.world.attacked_by.filter(|(id, t)| t.elapsed() < super::FIGHT_FRESH && self.world.npcs.get(id).is_some_and(|n| !n.dead && !n.info.player && !is_boss(n.info.template_id))).map(|(id, _)| id),
            seen: Instant::now(),
        }
    }

    /// Every step: once a second, tells the other bots on the siege where we are, and leaves a guard
    /// that isn't at us for the boss when it fights one of ours. On a walk it stops for a bot under attack
    /// near it, and when the siege it was to wait for has started.
    /// First of all: out of a fortress that was lost.
    pub(super) fn siege_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        self.watch_for_losses();
        if self.leave_lost_fortress(s)? {
            return Ok(());
        }
        self.siege_ready();
        let Some(loc) = self.joined_siege() else { return Ok(()) };
        if self.siege.reported.is_some_and(|t| t.elapsed() < REPORT_EVERY) {
            return Ok(());
        }
        self.siege.reported = Some(Instant::now());
        // (a gate of 44 million HP keeps us busy for longer than `NO_TARGET_FOR`)
        if matches!(&self.state, State::Attacking { target, .. } if self.siege_target(*target)) {
            if let Some(j) = self.siege.joined.as_mut() {
                j.last_target = Some(Instant::now());
            }
        }
        let report = self.report(loc);
        SIEGERS.lock().unwrap().insert(self.world.me, report);
        let race = our_siege_race(self.race);
        // the siege is on: whatever we did before it ends here, the fight for an artifact above all
        let started = self.siege_is_on() && self.siege_starts();
        if self.artifact_tick(loc) && started {
            info!(loc, "siege: it has started, leaving the artifact");
            if let Some(j) = self.siege.joined.as_mut() {
                j.fighting = None;
            }
            self.stop_moving(s)?;
            self.state = State::Idle { until: Instant::now() };
            return Ok(());
        }
        if report.boss.is_some() {
            BOSS_FOUGHT.lock().unwrap_or_else(|e| e.into_inner()).insert((loc, race), Instant::now());
            REGROUPS.lock().unwrap_or_else(|e| e.into_inner()).remove(&(loc, race));
        }
        self.watch_gates(loc);
        let at_gate = self.holding_gate(loc).map(|(g, left)| (race, g, left));
        if let Some(j) = self.siege.joined.as_mut().filter(|_| !self.world.dead) {
            j.at_gate = at_gate;
        }
        let target = match &self.state {
            State::Attacking { target, .. } => *target,
            State::Moving { goal: Goal::Attack(t), .. } => *t,
            State::Moving { goal: Goal::Siege { .. }, .. } if !self.world.flying => {
                if started {
                    self.stop_moving(s)?;
                    self.state = State::Idle { until: Instant::now() };
                } else if let Some((id, pos)) = self.ally_foe().filter(|_| !report.kisk.brings) {
                    debug!(target = id, "siege: helping a bot under attack");
                    self.stop_moving(s)?;
                    self.state = State::Idle { until: Instant::now() };
                    self.engage(s, id, pos)?;
                }
                return Ok(());
            }
            _ => return Ok(()),
        };
        // (one that is at us stays ours; so does what isn't of the siege, players first of all)
        if !self.siege_target(target) || self.fighting_us(target) || self.skills.as_ref().is_some_and(|b| b.busy()) {
            return Ok(());
        }
        let Some(boss) = self.boss_call(loc) else { return Ok(()) };
        let guards = self.boss_guards(loc, boss.1);
        let (id, role, pos) = self.boss_or_guard(boss, &guards);
        // (on one of its guards already: that one first, unless there is a tower)
        if id == target || (role == Role::Guard && guards.iter().any(|g| g.0 == target)) {
            return Ok(());
        }
        self.stop_moving(s)?;
        self.attack_siege_npc(s, loc, id, role, pos)?;
        Ok(())
    }

    /// Now and then: tells the other bots which sieges, on or announced, we could join: our level, and a way to that map.
    fn siege_ready(&mut self) {
        if self.siege.ready_at.is_some_and(|t| t.elapsed() < READY_EVERY) {
            return;
        }
        // (our quests are being chosen: in a moment)
        let (Some(t), Some(brain)) = (self.travel.as_ref(), self.brain.as_ref()) else { return };
        let now = Instant::now();
        self.siege.ready_at = Some(now);
        let race = our_siege_race(self.race);
        let mut can = Vec::new();
        if self.is_daeva() && !self.player_led() && self.siege.out_until.is_none_or(|t| now >= t) {
            let (level, here, forts) = (self.my_level(), self.world.world_id, &t.data.siege.fortresses);
            let mut ways: HashMap<u32, bool> = HashMap::new();
            for id in self.world.sieges.keys() {
                let Some(f) = forts.get(id).filter(|f| f.id != IN_THE_CORE || self.flies_into_core()) else { continue };
                let one: HashMap<u32, SiegeLoc> = self.world.sieges.get(id).map(|l| (*id, *l)).into_iter().collect();
                let open = |not, soon| pick_fortress(&one, forts, race, level, false, not, &[], None, here, self.world.position, now, soon).is_some();
                if (open(&self.siege.gave_up, false) || open(&self.siege.no_early, true)) && *ways.entry(f.world).or_insert_with(|| f.world == here || brain.route_errand(&self.world, &[f.world]).is_some()) {
                    can.push(*id);
                }
            }
        }
        let mut since = OPEN_SINCE.lock().unwrap_or_else(|e| e.into_inner());
        since.retain(|_, (_, last)| last.elapsed() < READY_FRESH * 5);
        for id in &can {
            since.entry((race, *id)).or_insert((now, now)).1 = now;
        }
        drop(since);
        READY.lock().unwrap_or_else(|e| e.into_inner()).insert(self.world.me, Ready { race, can, seen: now });
    }

    /// The fortresses our race could settle on: known long enough, and most of us can join.
    fn worth_it(&self, forts: &HashMap<u32, Fortress>) -> HashSet<u32> {
        let ours = our_siege_race(self.race);
        let can: Vec<Vec<u32>> = READY.lock().unwrap_or_else(|e| e.into_inner()).values().filter(|r| r.race == ours && r.seen.elapsed() < READY_FRESH).map(|r| r.can.clone()).collect();
        let since = OPEN_SINCE.lock().unwrap_or_else(|e| e.into_inner());
        // (settled at once, all of them: the first known long enough isn't the only one for the others' sake)
        if !since.iter().any(|((r, _), (first, _))| *r == ours && first.elapsed() >= SETTLE) {
            return HashSet::new();
        }
        drop(since);
        most_can(&can, |id| forts.get(&id).map_or(u8::MAX, |f| f.boss_level))
    }

    /// Notices sieges that end with the fortress in other hands, whether we were on them or not.
    fn watch_for_losses(&mut self) {
        let Some(t) = self.travel.as_ref() else { return };
        let ours = our_siege_race(self.race);
        let mut lost = None;
        for (id, st) in &self.world.sieges {
            if st.vulnerable {
                self.siege.seen_on.insert(*id);
            } else if self.siege.seen_on.remove(id) && is_lost(true, st, ours) {
                lost = t.data.siege.fortresses.get(id).map(|f| (*id, f.world)).filter(|(_, map)| *map == self.world.world_id).or(lost);
            }
        }
        let Some((loc, map)) = lost else { return };
        let Some((_, set)) = self.fortress(loc) else { return };
        let Some(t) = self.travel.as_ref() else { return };
        let mut guards = siege_foes(&t.data.quests, &set);
        // (the hall and the gateways are the fortress too, whoever stands there now)
        guards.extend(set.bosses.iter().chain(&set.gates).map(|b| ([b.x, b.y, b.z], 0.0)));
        self.siege.lost = Some(Lost { loc, map, since: Instant::now(), guards, leaving: false, to: None, no_walk: false, moves: 0, casts: 0, hit: None, stand: None });
    }

    /// Out of the fortress that was lost, before anything else: Return or Escape, else away from its guards. What
    /// is after us is fought only when it can't be outrun and we can beat it. True while that is what we do.
    /// False too when there is no way out (or no more tries): the usual turn goes on, and what attacks us is
    /// fought. (Dead we wait: `revives_at_kisk` brings us back elsewhere, as our siege is over.)
    fn leave_lost_fortress(&mut self, s: &Session) -> Result<bool, ClientError> {
        let (me, map, now) = (self.world.position, self.world.world_id, Instant::now());
        if self.siege.lost.is_none() || self.world.dead || matches!(self.state, State::Dead { .. }) {
            return Ok(false);
        }
        // (they stay with the player who leads them)
        let led = self.player_led();
        let flying = self.world.flying;
        let hit_by = self.world.attacked_by.filter(|(id, t)| t.elapsed() < LOST_HIT && self.world.npcs.get(id).is_some_and(|n| !n.dead)).map(|(id, _)| id);
        // (the last hit of a boss or guard that went with the siege doesn't count)
        let hit = hit_by.is_some() || self.world.targeting_me(LOST_HIT).next().is_some();
        let Some(lost) = self.siege.lost.as_mut() else { return Ok(false) };
        let (loc, nearest) = (lost.loc, lost.nearest(map, me));
        let there = !flying && lost.to.is_some_and(|(p, _)| p.distance(&me) <= GATHER_NEAR);
        let done = if led { Some("a player leads us") } else { left_behind(lost.since.elapsed(), nearest, there) };
        if let Some(why) = done {
            if lost.leaving {
                info!(loc, why, after_s = lost.since.elapsed().as_secs(), nearest, "siege: done leaving the lost fortress");
            }
            self.siege.lost = None;
            if matches!(self.state, State::Moving { goal: Goal::Flee { from: 0 }, .. }) {
                self.stop_moving(s)?;
                self.state = State::Idle { until: now };
            }
            return Ok(false);
        }
        lost.hit = if hit { lost.hit.or(Some(now)) } else { None };
        let hit_for = lost.hit.map_or(Duration::ZERO, |t| now.duration_since(t));
        let stand = lost.stand;
        if !std::mem::replace(&mut lost.leaving, true) {
            info!(loc, nearest, joined = self.siege.joined.is_some(), hp = self.world.hp_percent(), "siege: the fortress is lost, leaving at once");
            if self.joined_siege() == Some(loc) {
                self.leave_siege("the fortress is lost");
            }
        }
        // (a cast or an item under way is over in a moment)
        if self.gear.busy() || self.kisk.is_casting() || self.skills.as_ref().is_some_and(|b| b.busy()) {
            return Ok(true);
        }
        match &self.state {
            // (arriving somewhere, or waiting for flight time to get out)
            State::Idle { until } if now < *until && !hit => return Ok(true),
            State::Idle { .. } | State::Looting { .. } => {}
            State::Attacking { target, .. } | State::Moving { goal: Goal::Attack(target), .. } => {
                if stand == Some(*target) && self.fighting_us(*target) {
                    return Ok(true);
                }
            }
            // on the way out, or from a player
            State::Moving { goal: Goal::Flee { .. } | Goal::TakeOff { .. } | Goal::Siege { on_foot: false, .. }, .. } => {
                if !turns_on(hit_for, true) {
                    return Ok(true);
                }
            }
            State::Moving { .. } if !flying => {}
            // in the air, being teleported, talking: that ends by itself
            _ => return Ok(true),
        }
        if flying {
            // (down first: `airborne_step`)
            if matches!(self.state, State::Attacking { .. } | State::Moving { goal: Goal::Attack(_), .. }) {
                self.stop_moving(s)?;
                self.state = State::Idle { until: now };
            }
            return Ok(true);
        }
        if let Some(id) = hit_by.filter(|id| turns_on(hit_for, self.can_take_on(*id))) {
            let running = matches!(self.state, State::Moving { goal: Goal::Flee { .. } | Goal::TakeOff { .. } | Goal::Siege { .. }, .. });
            if let Some(at) = self.world.npcs.get(&id).map(|n| n.position) {
                debug!(target = id, running, "siege: can't outrun it, fighting it");
                if let Some(l) = self.siege.lost.as_mut() {
                    l.stand = Some(id);
                }
                self.stop_moving(s)?;
                self.state = State::Idle { until: now };
                self.engage(s, id, at)?;
                return Ok(true);
            }
        }
        // (too strong for us: on we run)
        if matches!(self.state, State::Moving { goal: Goal::Flee { .. } | Goal::TakeOff { .. } | Goal::Siege { on_foot: false, .. }, .. }) {
            return Ok(true);
        }
        let casts = self.siege.lost.as_ref().map_or(0, |l| l.casts);
        if !hit && casts < LOST_CASTS && !self.near_bind_point() {
            if let Some(skill) = self.way_out_skill() {
                self.stand_up(s)?;
                self.cast_way_out(s, skill, "the fortress is lost")?;
                if let Some(l) = self.siege.lost.as_mut() {
                    l.casts += 1;
                }
                return Ok(true);
            }
        }
        self.run_from_lost(s, loc)
    }

    /// Sets out for ground out of notice of the guards. False: no way there, or none any more.
    fn run_from_lost(&mut self, s: &Session, loc: u32) -> Result<bool, ClientError> {
        if self.waits_for_turn() {
            return Ok(true);
        }
        while self.siege.lost.as_ref().is_some_and(|l| l.moves < LOST_MOVES) {
            let known = self.siege.lost.as_ref().and_then(|l| l.to);
            let Some((to, on_foot)) = known.or_else(|| self.way_from_lost()) else { break };
            if known.is_none() {
                info!(loc, ?to, on_foot, "siege: out of the lost fortress");
            }
            if let Some(l) = self.siege.lost.as_mut() {
                l.to = Some((to, on_foot));
                l.moves += 1;
            }
            self.stop_moving(s)?;
            // (`Flee`: past the guards without stopping for them; it doesn't fly)
            let goal = if on_foot { Goal::Flee { from: 0 } } else { Goal::Siege { loc, on_foot: false } };
            self.move_to(s, to, 0.0, goal)?;
            if self.on_the_way() {
                // (no try yet)
                let waits = self.waits_for_turn();
                if let Some(l) = self.siege.lost.as_mut().filter(|_| waits) {
                    l.moves -= 1;
                }
                return Ok(true);
            }
            if let Some(l) = self.siege.lost.as_mut() {
                l.to = None;
                // (from the same spot the same place comes up again)
                l.moves = if on_foot { l.moves } else { LOST_MOVES };
                l.no_walk = true;
            }
        }
        if let Some(l) = self.siege.lost.as_mut().filter(|l| l.moves != u8::MAX) {
            l.moves = u8::MAX;
            info!(loc, at = ?self.world.position, "siege: no way out of the lost fortress");
        }
        Ok(false)
    }

    /// The best of the nearest places outside the lost fortress and out of notice of all that stands there: by a
    /// walk past few guards, else by air. And whether on foot.
    fn way_from_lost(&self) -> Option<(Position, bool)> {
        let lost = self.siege.lost.as_ref()?;
        let nav = self.nav_map()?;
        let (_, set) = self.fortress(lost.loc)?;
        let me = self.world.position;
        let from = [me.x, me.y, me.z];
        let boss = set.bosses.first().map(|b| [b.x, b.y, b.z])?;
        // (beyond its gates, or a room without guards would do)
        let walls = set.gates.iter().map(|g| (g.x - boss[0]).hypot(g.y - boss[1])).fold(0.0, f32::max) + STAGE_OFFSET;
        let mut foes = lost.guards.clone();
        foes.extend(self.foes_here().map(|f| notice_ranges(&f)).unwrap_or_default());
        let safe = |q: &[f32; 3]| (q[0] - boss[0]).hypot(q[1] - boss[1]) > walls && foes.iter().all(|(at, reach)| path_len(*at, &[*q]) > reach + LOST_CLEAR);
        let rings = (1..).map(|i| i as f32 * 30.0).take_while(|r| *r <= LOST_SEARCH);
        let spots = rings.flat_map(|r| (0..16).map(move |i| (r, i as f32 * std::f32::consts::TAU / 16.0)));
        let mut places: Vec<[f32; 3]> = Vec::new();
        for (r, a) in spots {
            for dz in [0.0, 30.0, -30.0] {
                let Some(q) = nav.nearest_ground([from[0] + r * a.cos(), from[1] + r * a.sin(), from[2] + dz]) else { continue };
                if places.len() < LOST_PLACES && safe(&q) && places.iter().all(|p| path_len(*p, &[q]) >= LOST_CLEAR) {
                    places.push(q);
                }
            }
            if places.len() >= LOST_PLACES {
                break;
            }
        }
        let at = |[x, y, z]: [f32; 3]| Position { x, y, z, heading: 0 };
        let walk = |q: &[f32; 3]| nav.find_path(from, *q).filter(|w| !self.shield_on(me, w)).map(|w| (way_out_cost(me, &w, &foes), *q));
        let on_foot = places.iter().filter(|_| !lost.no_walk).filter_map(walk).min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, q)| (at(q), true));
        let by_air = || {
            let places = || places.iter().map(|q| at(*q));
            places().find(|p| self.air_route(me, *p).is_some()).or_else(|| places().find(|p| self.air_route_anyhow(me, *p).is_some()))
        };
        on_foot.or_else(|| by_air().map(|p| (p, false)))
    }

    /// Whether we, with those of our group near us, can beat `id`. (Players: `pvp_gate` decides.)
    fn can_take_on(&self, id: u32) -> bool {
        let Some(n) = self.world.npcs.get(&id) else { return false };
        let hp = self.travel.as_ref().and_then(|t| t.data.quests.npc(n.info.template_id)).map_or(0, |t| t.max_hp);
        n.info.player || can_beat(hp, n.hp_percent as u32, self.helpers_near(self.world.position) + 1, self.my_level())
    }

    /// Whether a walk of at most `most` m leads to `to`, with no gate or shield in the way.
    pub(super) fn short_walk(&self, to: Position, most: f32) -> bool {
        let Some(nav) = self.nav_map() else { return true };
        let me = self.world.position;
        let from = [me.x, me.y, me.z];
        let Some(way) = nav.find_path(from, [to.x, to.y, to.z]) else { return false };
        let gates = self.joined_siege().and_then(|loc| self.fortress(loc)).map(|(_, set)| self.siege_npcs(&set)).unwrap_or_default();
        path_len(from, &way) <= most && !self.shield_on(me, &way) && gate_in_way(&gates, me, Some(&way)).is_none()
    }

    /// At the gate already, or past it: no kisk is placed at the landing place any more.
    pub(super) fn past_the_landing(&self) -> bool {
        self.siege.joined.as_ref().is_some_and(|j| j.off)
    }

    /// Tells all which gates near us are broken and which stand.
    fn watch_gates(&mut self, loc: u32) {
        let on = self.world.sieges.get(&loc).is_some_and(|st| st.vulnerable);
        let Some((fort, set)) = self.fortress(loc).filter(|_| on && !self.world.dead) else { return };
        if fort.world != self.world.world_id {
            return;
        }
        let me = self.world.position;
        let seen = self.siege_npcs(&set);
        let Some(j) = self.siege.joined.as_mut() else { return };
        for (i, g) in set.gates.iter().enumerate() {
            let at = Position { x: g.x, y: g.y, z: g.z, heading: 0 };
            if seen.iter().any(|(_, r, p)| *r == Role::Gate && p.distance(&at) <= GATE_NEAR) {
                j.missing.remove(&i);
                set_gate(loc, i, false);
            } else if at.distance(&me) > GATE_SEEN {
                j.missing.remove(&i);
            } else if j.missing.entry(i).or_insert_with(Instant::now).elapsed() >= GATE_GONE {
                set_gate(loc, i, true);
            }
        }
        // (one alone: 1131 and the others have a single generator)
        if let [g] = set.generators[..] {
            if seen.iter().any(|(_, r, _)| *r == Role::Generator) {
                j.no_generator = None;
                set_shield(loc, false);
            } else if me.distance(&Position { x: g.x, y: g.y, z: g.z, heading: 0 }) > GENERATOR_SEEN {
                j.no_generator = None;
            } else if j.no_generator.get_or_insert_with(Instant::now).elapsed() >= GATE_GONE {
                set_shield(loc, true);
            }
        }
    }

    /// The gate we stand outside of while it holds, and what it has left (percent).
    fn holding_gate(&self, loc: u32) -> Option<(usize, u8)> {
        if self.siege.joined.as_ref().is_none_or(|j| j.early.is_some()) || self.world.world_id != self.siege_goes_on()? {
            return None;
        }
        let (_, set) = self.fortress(loc)?;
        let me = self.world.position;
        let seen = self.siege_npcs(&set);
        let boss = set.bosses.first().map(|b| Position { x: b.x, y: b.y, z: b.z, heading: 0 })?;
        set.gates.iter().enumerate().find_map(|(i, g)| {
            let at = Position { x: g.x, y: g.y, z: g.z, heading: 0 };
            let (id, ..) = seen.iter().filter(|_| at_gate(me, at, boss)).find(|(_, r, p)| *r == Role::Gate && p.distance(&at) <= GATE_NEAR)?;
            Some((i, self.world.npcs.get(id)?.hp_percent))
        })
    }

    /// The towers the boss (at `boss`) called, then the guards around it that we can beat, those to kill first in front.
    fn boss_guards(&self, loc: u32, boss: Position) -> Vec<(u32, Role, Position)> {
        let Some((_, set)) = self.fortress(loc) else { return Vec::new() };
        let me = self.world.position;
        let mut found: Vec<_> = self
            .siege_npcs(&set)
            .into_iter()
            .filter(|(_, r, p)| *r == Role::Guard && p.distance(&boss) <= BOSS_ROOM && (p.z - boss.z).abs() <= GUARD_HEIGHT)
            .filter(|(id, ..)| self.is_guard(*id) && !self.blacklisted(*id) && self.beatable(*id))
            .collect();
        let mut towers: Vec<_> = self.siege_npcs(&set).into_iter().filter(|(id, r, _)| *r == Role::Tower && !self.blacklisted(*id)).collect();
        let far = |id: u32| {
            let t = self.world.npcs.get(&id).and_then(|n| self.travel.as_ref()?.data.quests.npc(n.info.template_id));
            !t.is_some_and(|t| shoots(&t.name))
        };
        found.sort_by(|a, b| far(a.0).cmp(&far(b.0)).then(a.2.distance(&me).total_cmp(&b.2.distance(&me))));
        // (the boss can't be hurt while one stands; all on the same one)
        towers.sort_by_key(|t| t.0);
        towers.extend(found);
        towers
    }

    /// The boss, or one of its `guards` while enough others hold it, or nobody fights it yet.
    fn boss_or_guard(&self, boss: (u32, Position), guards: &[(u32, Role, Position)]) -> (u32, Role, Position) {
        let on_boss = (boss.0, Role::Boss, boss.1);
        let Some(&guard) = guards.first() else { return on_boss };
        if self.fighting_us(boss.0) {
            return on_boss;
        }
        let near = self.siege_allies(BOSS_CALL);
        let on: Vec<u32> = near.iter().filter(|(_, b)| b.boss == Some(boss.0)).map(|(id, _)| *id).collect();
        // (too many went at once: those with the lowest ids stay)
        let ahead = if self.siege_target(boss.0) { on.iter().filter(|id| **id < self.world.me).count() } else { on.len() };
        // (with nobody on it the boss goes home, and calls new towers next time)
        let holds = if guard.1 == Role::Tower { ahead < holders(near.len() + 1) } else { !on.is_empty() && ahead < holders(near.len() + 1) };
        if holds {
            on_boss
        } else {
            guard
        }
    }

    /// Before the boss: whether to wait here for the others, as it has healed since it last fought us. One
    /// clock for all: the first one here starts it.
    fn regroups(&mut self, loc: u32, set: &SiegeSet, hall: bool) -> bool {
        let key = (loc, our_siege_race(self.race));
        let since = BOSS_FOUGHT.lock().unwrap_or_else(|e| e.into_inner()).get(&key).map(|t| t.elapsed()).filter(|t| *t < GAVE_UP_FOR);
        let hurt = self.siege_npcs(set).iter().any(|(id, r, _)| *r == Role::Boss && self.world.npcs.get(id).is_some_and(|n| n.hp_percent < 100));
        let here = self.siege_allies(REGROUP_NEAR).iter().filter(|(_, b)| b.regroup).count() + 1;
        let all = SIEGERS.lock().unwrap().values().filter(|b| b.loc == loc && b.race == self.race && b.seen.elapsed() < REPORT_FRESH).count();
        let now = Instant::now();
        let unbuffed = self.unbuffed_near(REGROUP_NEAR);
        let mut groups = REGROUPS.lock().unwrap_or_else(|e| e.into_inner());
        // (they went, and nobody got at it: again)
        let group = groups.entry(key).or_insert((now, None));
        let first = here == 1 && !self.siege.joined.as_ref().is_some_and(|j| j.regroup);
        if group.1.map_or(first, |t| t.elapsed() >= REGROUP_GO) {
            *group = (now, None);
        }
        let want = if hall { REGROUP_HALL } else { REGROUP };
        let waited = now.duration_since(group.0);
        // (enough of us, but some still without a blessing: a moment for those who give them)
        let buffing = unbuffed > 0 && !hurt && waited < BUFFS_WAIT && since.is_some_and(|t| t >= BOSS_RESET);
        let goes = group.1.is_some() || (!buffing && goes_in(since, hurt, here, all, want, waited));
        if goes && since.is_some_and(|t| t >= BOSS_RESET) && !hurt && group.1.is_none() {
            group.1 = Some(now);
            info!(loc, here, all, waited_s = waited.as_secs(), "siege: for the boss together");
        }
        if goes && group.1.is_none() {
            groups.remove(&key);
        }
        drop(groups);
        let Some(j) = self.siege.joined.as_mut() else { return false };
        if !goes && !j.regroup {
            info!(loc, here, all, "siege: the boss has healed, waiting for the others");
        }
        j.regroup = !goes;
        !goes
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
    pub(super) fn siege_npcs(&self, set: &SiegeSet) -> Vec<(u32, Role, Position)> {
        let me = self.world.position;
        let fallen = FALLEN.lock().unwrap_or_else(|e| e.into_inner());
        self.world
            .npcs
            .values()
            // (one that came into sight after that is another of the same id)
            .filter(|n| fallen.get(&n.info.object_id).is_none_or(|t| n.seen > *t))
            .filter(|n| !n.dead && n.info.is_attackable() && n.position.distance(&me) <= SIGHT)
            .filter_map(|n| role(set, n.info.template_id).map(|r| (n.info.object_id, r, n.position)))
            .collect()
    }

    /// How our race comes to `loc`, the same for all of us: the gate with the safer way from where we would
    /// land, then the one the other race's bots don't take, then the nearest.
    fn approach(&self, loc: u32, set: &SiegeSet) -> Option<Approach> {
        let me = self.world.position;
        let owner = self.world.sieges.get(&loc).and_then(|s| SiegeRace::from_id(s.race)).unwrap_or(SiegeRace::Balaur);
        let ours = our_siege_race(self.race);
        let key = (loc, owner, ours);
        let mut known = APPROACHES.lock().unwrap_or_else(|e| e.into_inner());
        known.retain(|_, a| a.made.elapsed() < GAVE_UP_FOR);
        if let Some(a) = known.get(&key) {
            return Some(*a);
        }
        let taken = known.iter().find(|((l, _, r), _)| *l == loc && *r != ours).map(|(_, a)| a.gate);
        let nav = self.nav_map()?;
        let shields = self.enemy_shields();
        let mut foes = self.foes_here().map(|f| f.to_vec()).unwrap_or_default();
        foes.extend(guards_of(&self.travel.as_ref()?.data.quests, set));
        let ranges = notice_ranges(&foes);
        let at = |b: &SiegeSpawn| [b.x, b.y, b.z];
        let boss = at(set.bosses.first()?);
        let clear = |from: [f32; 3], way: &[[f32; 3]]| shields.iter().all(|s| !s.crossed_by_path(from, way));
        let doors = self.entrances(loc, set);
        let ways: Vec<(usize, Position, f32, f32)> = doors
            .iter()
            .filter_map(|&i| {
                let gate = at(&set.gates[i]);
                let spot = gather_spot(&nav, gate, boss, &ranges, |g| open_sky(&shields, g), clear)?;
                let danger = way_danger(&nav, &foes, self.my_level(), [spot.x, spot.y, spot.z], gate)?;
                Some((i, spot, danger, path_len([me.x, me.y, me.z], &[gate])))
            })
            .collect();
        // (through an open one if there is; not where we died too often, unless there is no other)
        let take = gates_to_take(&ways.iter().map(|w| w.0).collect::<Vec<_>>(), |g| gate_open(loc, g), |g| gate_left(loc, ours, g));
        let ways: Vec<_> = ways.into_iter().filter(|w| take.contains(&w.0)).collect();
        let best = safer_gate(&ways.iter().map(|(i, _, danger, far)| (*i, *danger, taken == Some(*i), *far)).collect::<Vec<_>>());
        let found = best.and_then(|g| ways.iter().find(|w| w.0 == g)).map(|w| (w.0, w.1));
        // (nowhere is safe, as may be at an upper fortress: right outside the gate)
        let (gate, spot) = found.or_else(|| {
            let outside = SiegeSet { gates: doors.iter().map(|&i| set.gates[i]).collect(), ..set.clone() };
            let spot = staging_spot(&outside, me, |p| nav.nearest_ground(p).filter(|g| open_sky(&shields, g)))?;
            let near = |i: &usize| path_len([spot.x, spot.y, spot.z], &[at(&set.gates[*i])]);
            Some((doors.iter().copied().min_by(|a, b| near(a).total_cmp(&near(b)))?, spot))
        })?;
        let dangers: Vec<(usize, f32)> = ways.iter().map(|w| (w.0, w.2)).collect();
        info!(loc, gate, ?spot, safe = found.is_some(), ?dangers, "siege: the way our race takes");
        let a = Approach { gate, spot, made: Instant::now() };
        known.insert(key, a);
        Some(a)
    }

    /// The gates of `loc` that lead in from outside (`entrances`).
    fn entrances(&self, loc: u32, set: &SiegeSet) -> Vec<usize> {
        let owner = self.world.sieges.get(&loc).and_then(|s| SiegeRace::from_id(s.race)).unwrap_or(SiegeRace::Balaur);
        let Some(nav) = self.nav_map() else { return (0..set.gates.len()).collect() };
        ENTRANCES.lock().unwrap_or_else(|e| e.into_inner()).entry((loc, owner)).or_insert_with(|| entrances(&nav, set)).clone()
    }

    /// Whether a short walk leads to the boss from here with no gate in the way.
    fn inside_fortress(&self, set: &SiegeSet) -> bool {
        let me = self.world.position;
        let from = [me.x, me.y, me.z];
        let way = set.bosses.first().zip(self.nav_map()).and_then(|(b, nav)| nav.find_path(from, [b.x, b.y, b.z]));
        way.is_some_and(|w| path_len(from, &w) <= GATHER_WALK && gate_in_way(&self.siege_npcs(set), me, Some(&w)).is_none() && !self.shield_on(me, &w))
    }

    /// The walk from here to a gate, if there is one of at most `GATE_WALK` m.
    fn walk_to_gate(&self, gate: &SiegeSpawn) -> Option<Vec<[f32; 3]>> {
        let me = self.world.position;
        let (from, to) = ([me.x, me.y, me.z], [gate.x, gate.y, gate.z]);
        if path_len(from, &[to]) > GATE_WALK {
            return None;
        }
        let way = self.nav_map()?.find_path(from, to)?;
        (path_len(from, &way) <= GATE_WALK && !self.shield_on(me, &way)).then_some(way)
    }

    /// What stands in the fortress of our siege and at artifacts that aren't ours, for the ways past it (`danger`).
    pub(super) fn siege_guards(&self) -> Vec<Foe> {
        let Some((fort, set)) = self.joined_siege().and_then(|loc| self.fortress(loc)) else { return Vec::new() };
        match self.travel.as_ref() {
            Some(t) if fort.world == self.world.world_id => guards_of(&t.data.quests, &set).into_iter().chain(self.artifact_guards()).collect(),
            _ => Vec::new(),
        }
    }

    /// Whether those of us near guard `id` can kill it in a few minutes.
    fn beatable(&self, id: u32) -> bool {
        let Some(n) = self.world.npcs.get(&id) else { return false };
        let hp = self.travel.as_ref().and_then(|t| t.data.quests.npc(n.info.template_id)).map_or(0, |t| t.max_hp);
        can_beat(hp, n.hp_percent as u32, self.siege_allies(HELP_RADIUS).len() + 1, self.my_level())
    }

    /// A guard or monster hitting a bot near us that we can walk to.
    pub(super) fn ally_foe(&self) -> Option<(u32, Position)> {
        if self.world.hp_percent() < HELP_HP {
            return None;
        }
        let me = self.world.position;
        let start = [me.x, me.y, me.z];
        // (an artifact's guards are no business of ours once the siege is on)
        let on = self.siege_is_on();
        let mut foes: Vec<(u32, Position)> = self
            .siege_allies(HELP_RADIUS)
            .iter()
            .filter_map(|(_, b)| b.foe)
            .filter_map(|id| self.world.npcs.get(&id))
            .filter(|n| !n.dead && !n.info.player && n.info.is_attackable() && n.position.distance(&me) <= HELP_RADIUS && !self.blacklisted(n.info.object_id))
            // (1141, 2026-12-24: 41 bots helped against a guard far too strong for those there, one after another)
            .filter(|n| self.beatable(n.info.object_id) && !(on && self.artifact_npc(n.info.object_id)))
            .map(|n| (n.info.object_id, n.position))
            .collect();
        foes.sort_by(|a, b| a.1.distance(&me).total_cmp(&b.1.distance(&me)));
        foes.dedup_by_key(|f| f.0);
        let gates = self.joined_siege().and_then(|loc| self.fortress(loc)).map(|(_, set)| self.siege_npcs(&set)).unwrap_or_default();
        let nav = self.nav_map()?;
        foes.into_iter().find(|(_, p)| {
            nav.find_path(start, [p.x, p.y, p.z]).is_some_and(|way| path_len(start, &way) <= 2.0 * HELP_RADIUS && gate_in_way(&gates, me, Some(&way)).is_none() && !self.shield_on(me, &way))
        })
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

    /// Whether our siege goes on now.
    pub(super) fn siege_is_on(&self) -> bool {
        self.joined_siege().and_then(|loc| self.world.sieges.get(&loc)).is_some_and(|st| st.vulnerable)
    }

    /// Our siege is on: no more waiting for it. Whether we were.
    fn siege_starts(&mut self) -> bool {
        let Some(j) = self.siege.joined.as_mut().filter(|j| j.early.is_some()) else { return false };
        info!(loc = j.loc, waited_min = j.joined.elapsed().as_secs() / 60, "siege: it has started");
        j.early = None;
        true
    }

    /// How long until the announced sieges start (zero: they should have), if we know.
    pub(super) fn siege_starts_in(&self) -> Option<Duration> {
        self.sieges_start().map(|t| t.saturating_duration_since(Instant::now()))
    }

    /// The gate our race goes for, and where we land.
    pub(super) fn siege_gate(&self, loc: u32, set: &SiegeSet) -> Option<(usize, Position)> {
        self.approach(loc, set).map(|a| (a.gate, a.spot))
    }

    /// How many other bots of our race on our siege are within `radius` of `at`.
    pub(super) fn siege_near(&self, at: Position, radius: f32) -> usize {
        self.siege_allies(f32::MAX).iter().filter(|(_, b)| b.at.distance(&at) <= radius).count()
    }

    /// We can't get to the artifact our race takes: off the gate then.
    pub(super) fn skip_artifact(&mut self) {
        if let Some(e) = self.siege.joined.as_mut().and_then(|j| j.early.as_mut()) {
            (e.skip, e.taking) = (true, None);
        }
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

    /// Where we wait for the siege of `loc` to start: off the gate our race takes, or another where there is
    /// no such place.
    fn waiting_spot(&self, loc: u32, set: &SiegeSet) -> Option<Position> {
        let gate = self.approach(loc, set)?.gate;
        let ours = our_siege_race(self.race);
        let owner = self.world.sieges.get(&loc).and_then(|s| SiegeRace::from_id(s.race)).unwrap_or(SiegeRace::Balaur);
        let key = (loc, owner, gate, ours);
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
        let started = Instant::now();
        let off = |g: &SiegeSpawn| {
            kisk::early_spot(
                &nav,
                [g.x, g.y, g.z],
                &foes,
                &forts,
                |p| !data.siege.kisk_forbidden(map, p[0], p[1], p[2]),
                |g| open_sky(&shields, g),
                |from, way| shields.iter().all(|s| !s.crossed_by_path(from, way)),
            )
        };
        let spot = off(set.gates.get(gate)?).or_else(|| self.entrances(loc, set).into_iter().filter(|i| *i != gate).find_map(|i| off(&set.gates[i])));
        info!(loc, gate, ?spot, moved = avoid.len(), ms = started.elapsed().as_millis() as u64, "siege: where our race waits for it to start");
        places.insert(key, Waiting { spot, avoid });
        spot
    }

    fn after_artifact(&mut self, race: Option<SiegeRace>) {
        if let Some(e) = self.siege.joined.as_mut().and_then(|j| j.early.as_mut()) {
            e.taking = race;
        }
    }

    /// The siege hasn't started: takes an artifact (`artifact`), then to a place outside the FORT zones, a kisk there, and wait.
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
        // the artifact first; its place is where we wait then
        let mut by_artifact = None;
        if self.siege.joined.as_ref().and_then(|j| j.early).is_some_and(|e| !e.skip) {
            let ours = our_siege_race(self.race);
            self.after_artifact(Some(ours));
            match self.artifact_step(s, loc, set)? {
                artifact::Step::Busy => return Ok(true),
                artifact::Step::NotNow => return Ok(false),
                artifact::Step::WaitAt(p) => by_artifact = Some(p),
                artifact::Step::None => self.after_artifact(None),
            }
        }
        let Some(spot) = by_artifact.or_else(|| self.waiting_spot(loc, set)) else {
            self.leave_siege("nowhere to wait for the siege");
            return Ok(false);
        };
        let was_there = self.siege.joined.as_ref().and_then(|j| j.early).is_some_and(|e| e.there);
        let there = self.world.position.distance(&spot) <= if was_there { STAGED } else { GATHER_NEAR };
        if self.kisk_step(s, loc, true, spot, there)? {
            return Ok(true);
        }
        if let Some((id, pos)) = self.ally_foe() {
            debug!(target = id, "siege: helping a bot under attack");
            self.engage(s, id, pos)?;
            return Ok(true);
        }
        if !there {
            debug!(loc, ?spot, "siege: going to wait for it to start");
            self.move_to(s, spot, 0.0, Goal::Siege { loc, on_foot: false })?;
            if self.on_the_way() {
                return Ok(true);
            }
            if by_artifact.is_some() && !self.dares.refused {
                self.skip_artifact();
            } else if !self.dares.refused {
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
        self.state = State::Idle { until: now + Duration::from_secs(2) };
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

    /// Whether it is no wonder that the siege NPC we are at loses no HP for a minute: a gate, or a boss while one of its
    /// towers stands.
    pub(super) fn siege_takes_long(&self, id: u32) -> bool {
        let Some((_, set)) = self.joined_siege().filter(|_| self.siege_target(id)).and_then(|loc| self.fortress(loc)) else { return false };
        let seen = self.siege_npcs(&set);
        match seen.iter().find(|(n, ..)| *n == id).map(|(_, r, _)| *r) {
            Some(Role::Gate) => true,
            Some(Role::Boss) => seen.iter().any(|(_, r, _)| *r == Role::Tower),
            _ => false,
        }
    }

    /// A guard or boss of a fortress or an artifact (`stance`): not its gates, nor anything that can't hit back.
    pub(super) fn siege_fighter(&self, id: u32) -> bool {
        let Some(n) = self.world.npcs.get(&id).filter(|n| !n.info.player) else { return false };
        let template = self.travel.as_ref().and_then(|t| t.data.quests.npc(n.info.template_id));
        let fights = is_tower(n.info.template_id) || template.is_some_and(|t| matches!(t.abyss_type.as_str(), "BOSS" | "DEFENDER" | "GUARD" | "RAID") && t.ai != "fortressgate");
        // (only those of our fortress: any monster is without a type)
        let untyped = || template.is_some_and(|t| t.abyss_type.is_empty() && is_guard("", &t.ai)) && self.joined_siege().and_then(|loc| self.fortress(loc)).is_some_and(|(_, set)| set.others.iter().any(|o| o.npc == n.info.template_id));
        let fights = fights || untyped();
        n.info.is_attackable() && (fights || self.artifact_fighter(id))
    }

    /// One of a fortress's or an artifact's NPCs, gates too (`crowd`).
    pub(super) fn siege_npc(&self, n: &aion_client::world::Npc) -> bool {
        let typed = self.travel.as_ref().and_then(|t| t.data.quests.npc(n.info.template_id)).is_some_and(|t| !t.abyss_type.is_empty());
        typed || self.siege_target(n.info.object_id) || self.siege_fighter(n.info.object_id)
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
        if vulnerable {
            self.siege_starts();
        }
        // (back at a kisk we are in the fight again within a minute)
        let holds = self.kisk_holds();
        let j = self.siege.joined.as_ref().unwrap();
        let (too_many, no_target) = (j.deaths >= MAX_DEATHS && !holds, j.last_target.is_some_and(|t| t.elapsed() > NO_TARGET_FOR));
        if no_target {
            self.give_up_siege("no target for 20 min");
            return Ok(false);
        }
        // (with another kisk to be had it goes on)
        if too_many {
            if !self.fetch_kisk(s, loc)? {
                self.give_up_siege("too many deaths");
                return Ok(false);
            }
            if self.on_the_way() {
                return Ok(true);
            }
        }
        if self.travel.as_ref().is_some_and(|t| t.data.travel.is_instance(self.world.world_id)) {
            return Ok(false);
        }
        if !vulnerable {
            return self.early_step(s, loc, &set, fort.world);
        }
        // to its map first, one teleport or portal per map
        if self.world.world_id != fort.world {
            return self.travel_to_siege(s, fort.world);
        }
        // an enemy player at one of ours, or a guard
        // (who brings a kisk places it first: 503 helped others with theirs in its cube until the siege was over)
        let brings = self.kisk_carry().brings;
        if let Some((id, pos)) = self.ally_attacker().or_else(|| self.ally_foe().filter(|_| !brings)) {
            debug!(target = id, "siege: helping a bot under attack");
            self.engage(s, id, pos)?;
            return Ok(true);
        }
        // our race takes another gate now
        if let Some((race, gate, left)) = self.siege.joined.as_ref().filter(|j| j.off).and_then(|j| j.at_gate) {
            let doors = self.entrances(loc, &set);
            let other_open = left > GATE_NEARLY && doors.iter().any(|&g| g != gate && gate_open(loc, g));
            // (at an inner gate we are in already)
            if doors.contains(&gate) && (other_open || gate_left(loc, race, gate)) && self.approach(loc, &set).is_some_and(|a| a.gate != gate) {
                self.siege.joined.as_mut().unwrap().off = false;
            }
        }
        if !self.siege.joined.as_ref().unwrap().off && self.to_the_gate(s, loc, &set)? {
            return Ok(true);
        }
        if !self.siege.joined.as_ref().is_some_and(|j| j.off) {
            return Ok(false);
        }
        // our team's kisk is gone: one of us goes and places the next
        if let Some(a) = self.approach(loc, &set) {
            if self.kisk_replace(s, loc, a.spot)? {
                return Ok(true);
            }
        }
        // (our group's kisk stands close by: bound to it a death costs a minute, not the siege)
        if !holds && self.boss_call(loc).is_none() {
            if let Some(a) = self.approach(loc, &set) {
                if self.kisk_close_by(s, loc, a.spot)? {
                    return Ok(true);
                }
            }
        }
        let seen = self.siege_npcs(&set);
        self.march(s, loc, &set, &seen)
    }

    /// To the gate: on foot where a walk leads there, else to the landing place first. Who has a kisk to place
    /// goes by there too, and who waits for the one of the group (`kisk_awaited`). False: we are at the gate
    /// (`Joined::off`), or can't get there.
    fn to_the_gate(&mut self, s: &Session, loc: u32, set: &SiegeSet) -> Result<bool, ClientError> {
        let Some(Approach { gate, spot, .. }) = self.approach(loc, set) else {
            warn!(loc, "no spot outside the gates");
            self.leave_siege("no spot outside the gates");
            return Ok(false);
        };
        let me = self.world.position;
        let at_spot = me.distance(&spot) <= GATHER_NEAR;
        if self.kisk_step(s, loc, false, spot, at_spot)? {
            return Ok(true);
        }
        // (not through the fortress by another gate that stands: the navmesh leaves gates out)
        let others: Vec<_> = (0..set.gates.len()).filter(|g| *g != gate && !gate_open(loc, *g)).map(|g| &set.gates[g]).collect();
        let through = |w: &[[f32; 3]]| others.iter().any(|g| off_way(Position { x: g.x, y: g.y, z: g.z, heading: 0 }, me, w, GATE_HEIGHT).is_some_and(|d| d <= GATE_NEAR));
        let way = set.gates.get(gate).and_then(|g| self.walk_to_gate(g)).filter(|w| !through(w));
        let left = way.as_ref().map(|w| path_len([me.x, me.y, me.z], w));
        let awaited = self.kisk_awaited(loc, spot, at_spot);
        if awaited && at_spot {
            self.state = State::Idle { until: Instant::now() + Duration::from_secs(1) };
            return Ok(true);
        }
        let mut leg = next_leg(left, at_spot, awaited || self.kisk_to_place(spot));
        // (where we can walk to the gate we can walk to the landing place; if not, the kisk isn't worth the siege)
        if leg == Leg::Land && left.is_some() && !self.inside_fortress(set) {
            debug!(loc, gate, ?spot, awaited, "siege: to the landing place for the kisk");
            self.move_to(s, spot, 0.0, Goal::Siege { loc, on_foot: true })?;
            if self.on_the_way() {
                return Ok(true);
            }
            leg = next_leg(left, at_spot, false);
        }
        match leg {
            Leg::Walk(dist) => {
                if let Some(&[x, y, z]) = stretch(me, way.as_deref().unwrap_or_default(), dist).last() {
                    debug!(loc, gate, dist, "siege: walking to the gate");
                    self.move_to(s, Position { x, y, z, heading: 0 }, 2.0, Goal::Siege { loc, on_foot: true })?;
                    if self.on_the_way() {
                        return Ok(true);
                    }
                }
            }
            // (in the fortress already: never back out, through its walls at that)
            Leg::Land if self.inside_fortress(set) => {}
            Leg::Land => {
                debug!(loc, gate, ?spot, "siege: going to the fortress");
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
            Leg::There => {}
        }
        info!(loc, gate, left, force = self.siege_allies(FORCE_RADIUS).len() + 1, "siege: at the gate");
        if let Some(j) = self.siege.joined.as_mut() {
            j.off = true;
            j.last_target = Some(Instant::now());
        }
        Ok(false)
    }

    /// From outside the gate to the boss: through the gate, past the guards, to
    /// the generator, then the boss. What we found no way to is left out for a while (`blacklist`).
    fn march(&mut self, s: &Session, loc: u32, set: &SiegeSet, seen: &[(u32, Role, Position)]) -> Result<bool, ClientError> {
        let now = Instant::now();
        let me = self.world.position;
        let wait = |secs| State::Idle { until: now + Duration::from_secs(secs) };
        let open: Vec<(u32, Role, Position)> = seen.iter().filter(|(id, ..)| !self.blacklisted(*id)).copied().collect();
        let nav = self.nav_map();
        let (mut goal, mut to, mut way, mut via) = (None, None, None, None);
        let notice = set.bosses.first().and_then(|b| self.travel.as_ref()?.data.quests.npc(b.npc)).map(|t| aggro_reach(Some(t)));
        for role in aims(set, notice) {
            // (neither is in sight from everywhere: its spot then, the generator's until it fell)
            let spot = || {
                let of = if role == Role::Boss { &set.bosses } else { &set.generators };
                of.first().filter(|_| role == Role::Boss || !shield_down(loc)).map(|b| Position { x: b.x, y: b.y, z: b.z, heading: 0 })
            };
            let seen = open.iter().filter(|(_, r, _)| *r == role).min_by(|a, b| a.2.distance(&me).total_cmp(&b.2.distance(&me))).copied();
            let Some(p) = seen.map(|(.., p)| p).or_else(spot) else { continue };
            (goal, to) = (seen, Some((role, p)));
            way = nav.as_ref().and_then(|n| {
                let leap = if role == Role::Boss { self.drop_to_boss(n, loc, set) } else { None };
                march_way(n, [me.x, me.y, me.z], [p.x, p.y, p.z], leap)
            });
            // (1131 in a player race's hands: the generator stands behind a shield, straight to the boss)
            if way.as_ref().is_some_and(|w| self.shield_on(me, &w.corners)) {
                // (or round its edge, 2011)
                let round = nav.as_ref().filter(|_| role == Role::Generator).and_then(|n| self.round_to_generator(n, loc, set, [p.x, p.y, p.z]));
                via = round.as_ref().map(|(_, v)| *v);
                way = round.map(|(corners, _)| March { corners, leap: None });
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
        // (but its guards by those it doesn't need)
        if let Some(boss) = self.boss_call(loc) {
            let (id, role, pos) = self.boss_or_guard(boss, &self.boss_guards(loc, boss.1));
            return self.attack_siege_npc(s, loc, id, role, pos);
        }
        if let Some(March { corners: way, leap }) = way {
            let left = path_len([me.x, me.y, me.z], &way);
            // guards along the next stretch first
            // (up to the drop, if that comes first)
            let mut dist = left.min(LEG);
            let drop = leap.filter(|(n, _)| path_len([me.x, me.y, me.z], &way[..*n]) <= dist);
            if let Some((n, _)) = drop {
                dist = path_len([me.x, me.y, me.z], &way[..n]);
            }
            let next = stretch(me, &way, dist);
            let guard = self.guard_by(&open, &next, |_| true);
            if let Some((id, role, pos)) = guard {
                return self.attack_siege_npc(s, loc, id, role, pos);
            }
            // (from there it is clear)
            if let Some([x, y, z]) = via {
                self.move_to(s, Position { x, y, z, heading: 0 }, 0.5, Goal::Siege { loc, on_foot: true })?;
                if self.on_the_way() {
                    return Ok(true);
                }
            }
            let hall = drop.is_some();
            // (past the drop there is no going back)
            let before = hall || (REGROUP_AT.contains(&left) && nav.as_ref().is_some_and(|n| self.drop_to_boss(n, loc, set).is_none()));
            if role == Role::Boss && before && self.regroups(loc, set, hall) {
                if let Some(j) = self.siege.joined.as_mut() {
                    j.last_target = Some(now);
                }
                self.state = wait(2);
                return Ok(true);
            }
            // (however often we did it: after a death it is the way back. 36 bots stood here on 2026-12-24)
            if let (Some((n, leap)), Some(nav)) = (drop, nav.as_ref()) {
                debug!(loc, ?role, from = ?leap.from, to = ?leap.to, "siege: down to the boss's hall");
                self.walk_then_leap(s, nav, me, way[..n].to_vec(), leap, None)?;
                return Ok(true);
            }
            if let (true, Some(&[x, y, z])) = (left > LEG, next.last()) {
                self.move_to(s, Position { x, y, z, heading: 0 }, 2.0, Goal::Siege { loc, on_foot: true })?;
                if self.on_the_way() {
                    return Ok(true);
                }
                // (a leg that doesn't work: straight for the target)
            }
        }
        // its guards before we wake the boss
        if let Some((id, Role::Boss, pos)) = goal {
            if let Some(&(id, role, pos)) = self.boss_guards(loc, pos).first().filter(|_| !self.fighting_us(id)) {
                return self.attack_siege_npc(s, loc, id, role, pos);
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

    /// The way from here to the generator at `to` round the edge of the shield, and the place to go by.
    fn round_to_generator(&self, nav: &NavMap, loc: u32, set: &SiegeSet, to: [f32; 3]) -> Option<(Vec<[f32; 3]>, [f32; 3])> {
        let shields = self.enemy_shields();
        let owner = self.world.sieges.get(&loc).and_then(|s| SiegeRace::from_id(s.race)).unwrap_or(SiegeRace::Balaur);
        let (gate, boss) = (&set.gates[*self.entrances(loc, set).first()?], set.bosses.first()?);
        let via = *ROUNDS.lock().unwrap_or_else(|e| e.into_inner()).entry((loc, owner)).or_insert_with(|| round_shield(nav, &shields, [gate.x, gate.y, gate.z], to, [boss.x, boss.y, boss.z]));
        let me = self.world.position;
        way_by(nav, &shields, [me.x, me.y, me.z], via?, to).map(|(way, _)| (way, via.unwrap_or_default()))
    }

    fn drop_to_boss(&self, nav: &NavMap, loc: u32, set: &SiegeSet) -> Option<Leap> {
        let (gate, boss) = (set.gates.first()?, set.bosses.first()?);
        *DROPS.lock().unwrap().entry(loc).or_insert_with(|| drop_in(nav, [gate.x, gate.y, gate.z], [boss.x, boss.y, boss.z]))
    }

    /// The nearest guard by the way `next` from here that `there` lets through: one we can beat, or that
    /// stands in the way.
    fn guard_by(&self, open: &[(u32, Role, Position)], next: &[[f32; 3]], there: impl Fn(Position) -> bool) -> Option<(u32, Role, Position)> {
        let me = self.world.position;
        open.iter()
            .filter(|(id, r, p)| *r == Role::Guard && self.is_guard(*id) && there(*p) && off_way(*p, me, next, GUARD_HEIGHT).is_some_and(|d| d <= GATE_NEAR || (d <= GUARD_NEAR && self.beatable(*id))))
            .min_by(|a, b| a.2.distance(&me).total_cmp(&b.2.distance(&me)))
            .copied()
    }

    /// Guards and defenders (gallowglasses, snipers), not the gate stones, merchants and artifacts that
    /// spawn with them.
    fn is_guard(&self, id: u32) -> bool {
        let Some(n) = self.world.npcs.get(&id) else { return false };
        self.travel.as_ref().and_then(|t| t.data.quests.npc(n.info.template_id)).is_some_and(|t| is_guard(&t.abyss_type, &t.ai))
    }

    pub(super) fn attack_siege_npc(&mut self, s: &Session, loc: u32, id: u32, role: Role, pos: Position) -> Result<bool, ClientError> {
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

    /// On a siege, or waiting for one to start.
    pub(super) fn on_a_siege(&self) -> bool {
        self.siege.joined.is_some()
    }

    fn joined_siege(&self) -> Option<u32> {
        self.siege.joined.as_ref().map(|j| j.loc)
    }

    /// The siege to join now, if any (see `pick_fortress`), and whether a group member is on it.
    fn siege_to_join(&self, now: Instant) -> Option<(u32, bool)> {
        if self.world.sieges.is_empty() || !self.is_daeva() || self.world.dead {
            return None;
        }
        if !self.siege.test && !self.player_led() && self.siege.out_until.is_some_and(|t| now < t) {
            return None;
        }
        let t = self.travel.as_ref()?;
        let forts = &t.data.siege.fortresses;
        let members_on: Vec<u32> = {
            let siegers = SIEGERS.lock().unwrap();
            self.world.group.as_ref().map(|g| g.members.values().filter(|m| m.online).filter_map(|m| siegers.get(&m.info.object_id).map(|b| b.loc)).collect()).unwrap_or_default()
        };
        let ours = our_siege_race(self.race);
        let taken = FORCES.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(r, f)| **r != ours && f.made.elapsed() < FORCE_FOR).map(|(_, f)| f.loc);
        let only = if self.player_led() { Choice::Free } else { self.race_choice(now) };
        let pick = |not: &HashMap<u32, Instant>, soon| {
            let any = |sieges: &HashMap<u32, SiegeLoc>, on: &[u32]| {
                let mut sieges = sieges.clone();
                if sieges.contains_key(&IN_THE_CORE) && !self.flies_into_core() {
                    sieges.remove(&IN_THE_CORE);
                }
                pick_fortress(&sieges, forts, ours, self.my_level(), self.siege.test, not, on, taken, self.world.world_id, self.world.position, now, soon)
            };
            match only {
                Choice::Free if self.siege.test || self.player_led() => any(&self.world.sieges, &members_on),
                // (one for most of us)
                Choice::Free => {
                    let most = self.worth_it(forts);
                    let some: HashMap<u32, SiegeLoc> = self.world.sieges.iter().filter(|(id, _)| most.contains(id) || members_on.contains(id)).map(|(id, l)| (*id, *l)).collect();
                    any(&some, &members_on)
                }
                Choice::Only(loc) => {
                    let one: HashMap<u32, SiegeLoc> = self.world.sieges.get(&loc).map(|l| (loc, *l)).into_iter().collect();
                    any(&one, &members_on)
                }
            }
        };
        // one that is about to start, when no other goes on (a player leading us decides themselves)
        let soon = || (!self.player_led() && sets_out_early(self.sieges_start(), now)).then(|| pick(&self.siege.no_early, true)).flatten();
        let loc = pick(&self.siege.gave_up, false).or_else(soon)?;
        Some((loc, members_on.contains(&loc)))
    }

    /// What our race's bots have settled on, as this bot sees the sieges now.
    fn race_choice(&self, now: Instant) -> Choice {
        let ours = our_siege_race(self.race);
        let mut forces = FORCES.lock().unwrap_or_else(|e| e.into_inner());
        let Some(f) = forces.get_mut(&ours) else { return Choice::Free };
        let st = self.world.sieges.get(&f.loc);
        f.on |= st.is_some_and(|l| l.vulnerable);
        let fits = |id: u32| self.siege.test || self.travel.as_ref().and_then(|t| t.data.siege.fortresses.get(&id)).is_some_and(|x| x.boss_level > 0 && self.my_level() >= joins_from(x.boss_level));
        let others = self.world.sieges.values().any(|l| l.id != f.loc && l.vulnerable && l.race != race_id(ours) && fits(l.id));
        let c = choice(f.loc, st.is_some_and(|l| l.race == race_id(ours)), st.is_some_and(|l| l.vulnerable), f.on, st.is_some_and(|l| l.next_state == 1), others);
        if c == Choice::Free || now.duration_since(f.made) > FORCE_FOR {
            forces.remove(&ours);
            return Choice::Free;
        }
        c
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
        // the first of a race to join settles it for all (not one that a player leads)
        if !self.player_led() {
            let mut forces = FORCES.lock().unwrap_or_else(|e| e.into_inner());
            match forces.get(&our_siege_race(self.race)) {
                // (another did so just now: that one, on the next look)
                Some(f) if f.loc != loc => return false,
                Some(_) => {}
                None => {
                    forces.insert(our_siege_race(self.race), Force { loc, made: now, on: !early });
                    info!(loc, "siege: our race goes for this fortress");
                }
            }
        }
        info!(loc, level, test = self.siege.test, with_group, early, "joining the siege");
        self.kisk.new_siege();
        Stats::inc(&self.stats.siege_joins);
        self.siege.joined = Some(Joined { loc, joined: now, deaths: 0, last_target: None, off: false, fighting: None, early: early.then(Early::default), at_gate: None, missing: HashMap::new(), no_generator: None, regroup: false });
        SIEGERS.lock().unwrap().insert(self.world.me, self.report(loc));
        true
    }

    /// One teleport or portal towards the fortress's map (`ways`).
    fn travel_to_siege(&mut self, s: &Session, map: u32) -> Result<bool, ClientError> {
        // (a kisk where a merchant stands by the way)
        if let Some(loc) = self.joined_siege().filter(|_| !self.world.flying && !self.player_led()) {
            if self.kisk_shopping(s, loc, Some(map))? {
                return Ok(true);
            }
        }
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
            Trip::NoWay { closed: false } => self.no_way_to_siege("no way to its map (its entry quests, or our level)"),
            Trip::NoWay { closed: true } => self.no_way_to_siege("every teleporter or portal is out of reach"),
        }
        Ok(false)
    }

    /// A Goal::Siege walk or flight that found no way: give that siege up.
    /// (Not one inside the fortress, `march` goes on to something else.)
    pub(super) fn siege_unreachable(&mut self, loc: u32, on_foot: bool) {
        if !on_foot && self.siege.joined.as_ref().and_then(|j| j.early).is_some_and(|e| e.taking.is_some()) {
            self.skip_artifact();
        } else if !on_foot && self.joined_siege() == Some(loc) {
            self.leave_siege("out of reach");
        }
    }

    /// The server says the siege NPC we go for is no target (any more): not that one for a while.
    pub(super) fn siege_npc_gone(&mut self, id: u32) {
        let Some(j) = self.siege.joined.as_mut().filter(|j| j.fighting == Some(id)) else { return };
        j.fighting = None;
        debug!(loc = j.loc, target = id, "siege: no target any more, the next one");
        self.blacklist.insert(id, Instant::now());
    }

    /// An NPC died: tell the others, and count it when it was the siege NPC we went for.
    pub(super) fn on_siege_npc_died(&mut self, id: u32) {
        let template = self.world.npcs.get(&id).map(|n| n.info.template_id);
        if let (Some(loc), Some(template)) = (self.joined_siege(), template) {
            if self.fortress(loc).is_some_and(|(_, set)| role(&set, template).is_some()) {
                let mut fallen = FALLEN.lock().unwrap_or_else(|e| e.into_inner());
                fallen.retain(|_, t| t.elapsed() < GAVE_UP_FOR);
                fallen.insert(id, Instant::now());
                drop(fallen);
                if self.fortress(loc).is_some_and(|(_, set)| role(&set, template) == Some(Role::Generator)) {
                    set_shield(loc, true);
                }
            }
        }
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
        let set = SiegeSet { bosses: vec![spawn(1, 0.0, 0.0)], gates: vec![spawn(2, 50.0, 0.0), spawn(2, -50.0, 0.0)], generators: vec![spawn(3, 10.0, 0.0)], others: vec![spawn(4, 20.0, 0.0)], ..Default::default() };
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
        let pick = |level, test, gave: &HashMap<u32, Instant>, members: &[u32]| pick_fortress(&sieges, &forts, SiegeRace::Elyos, level, test, gave, members, None, 400010000, p(0.0, 0.0, 0.0), now, false);
        assert_eq!(pick(30, false, &none, &[]), Some(1131));
        assert_eq!(pick(29, false, &none, &[]), None, "too low");
        // the test flag takes any, the upper one too
        assert!(pick(10, true, &none, &[]).is_some());
        assert_eq!(pick(40, false, &HashMap::from([(1131, now + GAVE_UP_FOR)]), &[]), None, "given up");
        assert_eq!(pick(40, false, &HashMap::from([(1131, now)]), &[]), Some(1131), "long enough ago");
        // from 7 levels below the boss: the harder one first, a group member's before that
        assert_eq!((joins_from(40), joins_from(50), joins_from(65)), (30, 43, 58));
        assert_eq!((pick(42, false, &none, &[]), pick(43, false, &none, &[])), (Some(1131), Some(1211)));
        assert_eq!(pick(43, false, &none, &[1131]), Some(1131));
        assert_eq!(pick(42, false, &none, &[1211]), Some(1131), "their siege is too hard for us");
        assert!(gets_to(INGGISON, SiegeRace::Elyos) && !gets_to(GELKMAROS, SiegeRace::Elyos) && gets_to(GELKMAROS, SiegeRace::Asmodians));
        // not under siege, or ours already
        let closed = HashMap::from([(1131, loc(1131, 2, false))]);
        assert_eq!(pick_fortress(&closed, &forts, SiegeRace::Elyos, 40, false, &none, &[], None, 0, p(0.0, 0.0, 0.0), now, false), None);
        let ours = HashMap::from([(1131, loc(1131, 0, true))]);
        assert_eq!(pick_fortress(&ours, &forts, SiegeRace::Elyos, 40, false, &none, &[], None, 0, p(0.0, 0.0, 0.0), now, false), None);
    }

    /// The fortresses at least half of us can join, those of level 65 only with 24 of us.
    #[test]
    fn a_fortress_for_most_of_us() {
        let boss = |id| match id {
            1011 => 65,
            1211 => 50,
            _ => 40,
        };
        let bots = |low: usize, mid: usize, high: usize| -> HashSet<u32> {
            let of = |n, can: &[u32]| vec![can.to_vec(); n];
            most_can(&[of(low, &[1131]), of(mid, &[1131, 1211]), of(high, &[1131, 1211, 1011]), of(50, &[])].concat(), boss)
        };
        assert_eq!(bots(10, 9, 0), [1131].into());
        assert_eq!(bots(10, 10, 0), [1131, 1211].into());
        assert_eq!(bots(0, 0, 23), [1131, 1211].into(), "too few for a level 65 boss");
        assert_eq!(bots(0, 24, 24), [1131, 1211, 1011].into());
        assert!(bots(0, 0, 0).is_empty());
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
        let pick = |not: &HashMap<u32, Instant>, soon| pick_fortress(&sieges, &forts, SiegeRace::Elyos, 40, false, not, &[], None, 400010000, p(0.0, 0.0, 0.0), now, soon);
        assert_eq!(pick(&none, false), None, "none under siege");
        assert_eq!(pick(&none, true), Some(1141), "1132 is ours, 1131 not announced");
        assert_eq!(pick(&[(1141, now + min(5))].into(), true), None);
        assert!(!sets_out_early(Some(now + min(46)), now) && sets_out_early(Some(now + min(45)), now) && sets_out_early(None, now));
        assert!(sets_out_early(Some(now), now + min(1)) && !sets_out_early(Some(now), now + min(5)), "it should have started");
        assert!(!waited_in_vain(min(32), Some(min(0)), Some(min(1))));
        assert!(waited_in_vain(min(36), Some(min(6)), None) && waited_in_vain(min(20), None, Some(min(6))) && waited_in_vain(min(71), None, None));
    }

    /// Deaths on the way to an artifact or at it don't make us give up the siege, all others do.
    #[test]
    fn deaths_for_an_artifact_dont_count() {
        let mut plan = SiegePlan::new(false);
        let early = |taking| Some(Early { there: true, taking, ..Default::default() });
        plan.joined = Some(Joined { loc: 9131, joined: Instant::now(), deaths: 0, last_target: None, off: false, fighting: Some(7), early: early(Some(SiegeRace::Elyos)), at_gate: None, missing: HashMap::new(), no_generator: None, regroup: false });
        (0..MAX_DEATHS).for_each(|_| plan.died());
        let j = plan.joined.as_mut().unwrap();
        assert!(j.deaths == 0 && j.fighting.is_none() && !j.early.unwrap().there);
        j.early = early(None);
        plan.died();
        plan.joined.as_mut().unwrap().early = None;
        plan.died();
        assert_eq!(plan.joined.unwrap().deaths, 2, "waiting off the gate, and in the siege");
    }

    /// A race's bots stay together: another fortress only once theirs is won, or the hour is over.
    #[test]
    fn one_force_per_race() {
        assert_eq!(choice(1132, false, true, true, false, true), Choice::Only(1132));
        assert_eq!(choice(1132, false, false, false, true, false), Choice::Only(1132), "announced");
        assert_eq!(choice(1132, true, false, true, false, true), Choice::Free, "won: on to the next");
        assert_eq!(choice(1132, false, false, true, false, true), Choice::Only(1132), "someone else took it: no scattering");
        assert_eq!(choice(1132, false, false, true, false, false), Choice::Free, "all over");
        // the two races apart: not the other's, and the one only we can take before one of the Balaur
        let now = Instant::now();
        let forts: HashMap<u32, Fortress> = [(1131, fort(1131, 40)), (1132, fort(1132, 40)), (1141, fort(1141, 40))].into();
        let sieges: HashMap<u32, SiegeLoc> = [(1131, loc(1131, 2, true)), (1141, loc(1141, 2, true))].into();
        let pick = |sieges: &HashMap<u32, SiegeLoc>, taken| pick_fortress(sieges, &forts, SiegeRace::Elyos, 40, false, &HashMap::new(), &[], taken, 400010000, p(0.0, 0.0, 0.0), now, false);
        assert_eq!(pick(&sieges, Some(1141)), Some(1131));
        assert_eq!(pick(&sieges, Some(1131)), Some(1141));
        assert_eq!(pick(&[(1141, loc(1141, 2, true))].into(), Some(1141)), Some(1141), "the only one");
    }

    #[test]
    fn guards_of_the_boss() {
        assert_eq!((holders(1), holders(9), holders(31)), (1, 3, 8));
        assert!(shoots("veteran high mage") && shoots("seasoned lead scout") && shoots("veteran strongbow") && !shoots("seasoned crusader"));
    }

    #[test]
    fn together_after_a_reset() {
        let s = Duration::from_secs;
        assert!(goes_in(None, false, 1, 40, 30, s(0)), "the first time nobody waits");
        assert!(goes_in(Some(s(5)), false, 1, 40, 30, s(0)), "it still fights");
        assert!(goes_in(Some(s(60)), true, 1, 40, 30, s(0)), "still hurt");
        assert!(!goes_in(Some(s(60)), false, 12, 40, 30, s(100)));
        assert!(goes_in(Some(s(60)), false, 30, 40, 30, s(100)) && goes_in(Some(s(60)), false, 8, 8, 10, s(1)), "enough, or all there are");
        assert!(goes_in(Some(s(60)), false, 2, 40, 30, s(300)), "five minutes at most");
    }

    /// An open gate before all others, even one that was deadly while it stood.
    #[test]
    fn the_open_gate_first() {
        assert_eq!(gates_to_take(&[0, 1], |g| g == 1, |g| g == 1), [1]);
        assert_eq!(gates_to_take(&[0, 1], |_| false, |g| g == 0), [1]);
        assert_eq!(gates_to_take(&[0, 1], |_| false, |_| true), [0, 1], "no other");
        // what one bot saw holds for all, and a race on its way to the other gate thinks again
        // (a fortress id no other test uses)
        let to = |gate| Approach { gate, spot: p(0.0, 0.0, 0.0), made: Instant::now() };
        let key = |race| (9998, SiegeRace::Balaur, race);
        APPROACHES.lock().unwrap().extend([(key(SiegeRace::Elyos), to(1)), (key(SiegeRace::Asmodians), to(0))]);
        set_gate(9998, 1, true);
        assert!(gate_open(9998, 1) && !gate_open(9998, 0));
        let known = |race| APPROACHES.lock().unwrap().contains_key(&key(race));
        assert!(known(SiegeRace::Elyos) && !known(SiegeRace::Asmodians));
        set_gate(9998, 1, false);
        assert!(!gate_open(9998, 1));
    }

    /// 1141: in the hall, where the drop lands, we are at no gate; outside gate 0 we are.
    #[test]
    fn at_the_gate_only_from_outside() {
        let (gate, boss) = (p(1333.0459, 1155.453, 1513.0509), p(1393.338, 1180.984, 1468.866));
        let hall = p(1381.6161, 1176.825, 1507.6);
        assert!(hall.distance(&gate) <= GATE_AREA && !at_gate(hall, gate, boss));
        assert!(at_gate(p(1300.0, 1150.0, 1510.0), gate, boss) && !at_gate(p(1230.0, 1130.0, 1510.0), gate, boss));
    }

    /// Ten deaths at a gate in five minutes: not that one any more. (A fortress id no other test uses.)
    #[test]
    fn leaves_a_deadly_gate() {
        for _ in 0..GATE_DEATHS_MOST - 1 {
            died_at_gate(9999, SiegeRace::Elyos, 0);
        }
        assert!(!gate_left(9999, SiegeRace::Elyos, 0));
        died_at_gate(9999, SiegeRace::Elyos, 0);
        assert!(gate_left(9999, SiegeRace::Elyos, 0) && !gate_left(9999, SiegeRace::Elyos, 1) && !gate_left(9999, SiegeRace::Asmodians, 0));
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

    /// Once a siege is on nobody waits: from everywhere there is a next leg, or we are at the gate.
    #[test]
    fn no_waiting_in_a_siege() {
        assert_eq!(next_leg(None, false, false), Leg::Land, "on another island");
        assert_eq!(next_leg(None, true, true), Leg::There, "no walk from there: `march` finds what it can");
        // back at a kisk, at the waiting place when the siege starts, or landed: straight on
        assert_eq!(next_leg(Some(600.0), false, false), Leg::Walk(600.0 - AT_GATE));
        assert_eq!(next_leg(Some(100.0), true, false), Leg::Walk(100.0 - AT_GATE));
        assert_eq!(next_leg(Some(50.0), true, false), Leg::There);
        // a kisk to place: by the landing place, and on from there whether it stands or not
        assert_eq!(next_leg(Some(600.0), false, true), Leg::Land);
        assert_eq!(next_leg(Some(100.0), true, true), Leg::Walk(100.0 - AT_GATE));
        // (2026-12-25: the landing place of 1141 is 51 m from the gate, who came by near it went past with a kisk)
        assert_eq!(next_leg(Some(50.0), false, true), Leg::Land);
        assert_eq!(next_leg(Some(50.0), true, true), Leg::There);
    }

    /// Lost: under siege before, over now, and not ours. The winners stay.
    #[test]
    fn which_fortress_is_lost() {
        assert!(is_lost(true, &loc(1141, 0, false), SiegeRace::Asmodians) && !is_lost(true, &loc(1141, 0, false), SiegeRace::Elyos));
        assert!(is_lost(true, &loc(1141, 2, false), SiegeRace::Elyos), "the Balaur kept it");
        assert!(!is_lost(true, &loc(1141, 0, true), SiegeRace::Asmodians), "it goes on");
        assert!(!is_lost(false, &loc(1141, 0, false), SiegeRace::Asmodians), "there was none");
    }

    #[test]
    fn leaving_a_lost_fortress_ends() {
        let s = Duration::from_secs;
        assert_eq!(left_behind(s(10), 30.0, false), None);
        assert!(left_behind(s(10), LOST_NEAR + 1.0, false).is_some() && left_behind(s(10), f32::MAX, false).is_some());
        assert!(left_behind(s(10), 50.0, true).is_some(), "where we wanted to go");
        assert!(left_behind(LOST_FOR, 5.0, false).is_some());
        let l = Lost { loc: 1141, map: 1, since: Instant::now(), guards: vec![([0.0, 0.0, 0.0], 20.0), ([90.0, 0.0, 0.0], 0.0)], leaving: false, to: None, no_walk: false, moves: 0, casts: 0, hit: None, stand: None };
        assert!((l.nearest(1, p(100.0, 0.0, 0.0)) - 10.0).abs() < 0.1 && l.nearest(2, p(100.0, 0.0, 0.0)) > LOST_NEAR);
    }

    #[test]
    fn runs_from_guards_rather_than_fights() {
        assert!(!turns_on(Duration::ZERO, true) && turns_on(OUTRUN, true) && !turns_on(OUTRUN, false));
        // a longer way past nobody, before the short one through a guard's notice
        let guards = [([50.0, 0.0, 0.0], 15.0)];
        let me = p(0.0, 0.0, 0.0);
        let through = way_out_cost(me, &[[100.0, 0.0, 0.0]], &guards);
        let round = way_out_cost(me, &[[50.0, 40.0, 0.0], [100.0, 0.0, 0.0]], &guards);
        assert!((through - 100.0 - NOTICED_COST).abs() < 0.1 && round < through, "{through} {round}");
    }

    #[test]
    fn the_safer_gate() {
        assert_eq!(safer_gate(&[(0, 9.0, false, 100.0), (1, 4.0, true, 300.0)]), Some(1), "safer, though farther and taken");
        assert_eq!(safer_gate(&[(0, 4.2, true, 100.0), (1, 4.0, false, 300.0)]), Some(1), "as safe: not the other race's");
        assert_eq!(safer_gate(&[(0, 4.2, false, 100.0), (1, 4.0, false, 300.0)]), Some(0), "as safe: the nearer");
        assert_eq!(safer_gate(&[]), None);
    }

    #[test]
    fn guards_too_strong_for_us() {
        // the veteran guard of 1141, a crusader, a fighter
        assert!(!can_beat(448_689, 100, 12, 40) && can_beat(448_689, 100, 18, 40) && can_beat(448_689, 20, 4, 40));
        assert!(!can_beat(66_633, 100, 2, 40) && can_beat(66_633, 100, 3, 40) && can_beat(11_743, 100, 1, 40));
        assert!(can_beat(0, 100, 1, 40), "unknown");
        assert!(!can_beat(448_689, 100, 5, 60) && can_beat(448_689, 100, 6, 60));
    }

    #[test]
    fn guards_outside_the_gate() {
        let (gate, boss) = (p(50.0, 0.0, 100.0), p(0.0, 0.0, 100.0));
        assert!(outside(p(56.0, 3.0, 100.0), gate, boss) && !outside(p(44.0, 0.0, 100.0), gate, boss));
        let me = p(120.0, 40.0, 100.0);
        let before = up_to_gate(me, &[[80.0, 0.0, 100.0], [20.0, 0.0, 100.0], [0.0, 0.0, 100.0]], gate);
        assert_eq!(before, vec![[80.0, 0.0, 100.0], [50.0, 0.0, 100.0]]);
        assert_eq!(up_to_gate(me, &[], gate), vec![[50.0, 0.0, 100.0]]);
        assert!(is_guard("GUARD", "aggressive") && is_guard("DEFENDER", "aggressive") && is_guard("", "aggressive"));
        assert!(!is_guard("GUARD", "fortressgate") && !is_guard("GUARD", "spring") && !is_guard("DOORREPAIR", "siege_gaterepair") && !is_guard("ETC", "aggressive") && !is_guard("", "general"));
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
        // the guard that killed 76 bots at the gathering place of 1141 (no `sangle`: it sees all round)
        let guard = siege_foes(&data.quests, &data.siege.fortresses[&1141].sets[&SiegeRace::Balaur]).into_iter().find(|(p, _)| p[0] == 1473.287);
        let (at, reach) = guard.expect("the guard at gate 1 of 1141");
        assert!(reach == 20.0 && path_len(at, &[[1466.6732, 1242.8861, 1510.0717]]) < reach);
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
                    let mut all = super::super::danger::foes(&data.quests, map, race);
                    all.extend(guards_of(&data.quests, set));
                    let mut spots: Vec<Position> = Vec::new();
                    for (i, gate) in set.gates.iter().enumerate() {
                        let started = Instant::now();
                        let spot = gather_spot(&nav, at(gate), at(&set.bosses[0]), &foes, |g| open_sky(&shields, g), |a, w| shields.iter().all(|s| !s.crossed_by_path(a, w)))
                            .unwrap_or_else(|| panic!("{fort} {owner:?}, {race:?}: nowhere safe at gate {i}"));
                        let q = [spot.x, spot.y, spot.z];
                        let len = path_len(q, &nav.find_path(q, at(gate)).unwrap());
                        eprintln!("{fort} {owner:?}, {race:?}, gate {i}: {spot:?}, {len:.0} m to the gate ({} ms)", started.elapsed().as_millis());
                        let danger = way_danger(&nav, &all, 35, q, at(gate)).unwrap();
                        eprintln!("    danger of the way {danger:.1}");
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
        // once in by one gate, no other one that still stands takes us for outside of it, all the way to the boss
        // (the spot on the ramp of 1132 the bots were sent back from on 2026-12-26 first)
        let set = &data.siege.fortresses[&1132].sets[&SiegeRace::Balaur];
        let (ramp, under) = (p(2600.2131, 2909.617, 1472.474), at(&set.gates[1]));
        assert!(under.distance(&ramp) <= GATE_AREA && outside(ramp, under, at(&set.bosses[0])) && !at_gate(ramp, under, at(&set.bosses[0])));
        for fort in [1131u32, 1132, 1141] {
            for (owner, set) in &data.siege.fortresses[&fort].sets {
                let boss = at(&set.bosses[0]);
                let xyz = |p: Position| [p.x, p.y, p.z];
                let leap = drop_in(&nav, xyz(at(&set.gates[0])), xyz(boss));
                for (i, gate) in set.gates.iter().enumerate() {
                    let g = at(gate);
                    let way = march_way(&nav, xyz(g), xyz(boss), leap).unwrap_or_else(|| panic!("{fort} {owner:?}: no way from gate {i} to the boss"));
                    let len = path_len(xyz(g), &way.corners);
                    for m in 0..len as usize {
                        let Some(&[x, y, z]) = stretch(g, &way.corners, m as f32).last() else { continue };
                        for (k, other) in set.gates.iter().enumerate().filter(|(k, _)| *k != i) {
                            assert!(!at_gate(p(x, y, z), at(other), boss), "{fort} {owner:?}: in by gate {i}, {m} m on, taken for outside gate {k}");
                        }
                    }
                    // (and who comes to a gate is at it)
                    let from = p(g.x + (g.x - boss.x) * 3.0, g.y + (g.y - boss.y) * 3.0, g.z);
                    let spot = staging_spot(set, from, |q| nav.nearest_ground(q).filter(|q| open_sky(&shields, q))).unwrap();
                    assert!(at_gate(spot, g, boss), "{fort} {owner:?}: {spot:?} isn't at gate {i}");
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

    /// Against the server data and the navmeshes: every fortress we join, whoever holds it. In by each gate that leads in
    /// from outside (`entrances`): a place to land, a walk to the gate, and on to the boss and the generator, clear of the
    /// shield, through no gate we don't see standing in the way.
    #[test]
    fn into_every_fortress() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let Ok(all_shields) = std::panic::catch_unwind(|| aion_nav::shields::read_shields(&navdir)) else { return };
        let at = |b: &SiegeSpawn| [b.x, b.y, b.z];
        let pos = |q: [f32; 3]| p(q[0], q[1], q[2]);
        let mut wrong: Vec<String> = Vec::new();
        for map in [400010000u32, INGGISON, GELKMAROS] {
            let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, map)) else {
                eprintln!("no nav/{map}.nav, skipping");
                return;
            };
            let nav = aion_nav::NavMap::new(file);
            nav.load_all();
            let shields: Vec<&aion_nav::Shield> = all_shields.get(&map).into_iter().flatten().collect();
            let mut forts: Vec<_> = data.siege.fortresses.values().filter(|f| f.world == map && !NOT_FOR_US.contains(&f.id)).collect();
            forts.sort_by_key(|f| f.id);
            for f in forts {
                assert!(f.boss_level >= 40, "{}", f.id);
                for owner in [SiegeRace::Elyos, SiegeRace::Asmodians, SiegeRace::Balaur] {
                    let name = format!("{} {owner:?}", f.id);
                    let set = &f.sets[&owner];
                    let boss = at(&set.bosses[0]);
                    let doors = entrances(&nav, set);
                    let want = match f.id {
                        1251 | 2011 | 2021 | 3011 | 3021 => 1,
                        1221 => 4,
                        _ => 2,
                    };
                    eprintln!("{name}: in by {doors:?} of {} gates", set.gates.len());
                    if doors.len() != want {
                        wrong.push(format!("{name}: in by {doors:?}"));
                    }
                    let gates: Vec<_> = set.gates.iter().chain(&set.more_gates).enumerate().map(|(i, g)| (i as u32, Role::Gate, pos(at(g)))).collect();
                    let leap = drop_in(&nav, at(&set.gates[0]), boss);
                    let mut foes = siege_foes(&data.quests, set);
                    foes.extend(notice_ranges(&super::super::danger::foes(&data.quests, map, QuestRace::Elyos)));
                    for &i in &doors {
                        let gate = at(&set.gates[i]);
                        let clear = |a: [f32; 3], w: &[[f32; 3]]| shields.iter().all(|s| !s.crossed_by_path(a, w));
                        let safe = gather_spot(&nav, gate, boss, &foes, |g| open_sky(&shields, g), clear);
                        let one = SiegeSet { gates: vec![set.gates[i]], ..set.clone() };
                        let Some(spot) = safe.or_else(|| staging_spot(&one, pos(gate), |q| nav.nearest_ground(q).filter(|q| open_sky(&shields, q)))) else {
                            wrong.push(format!("{name}, gate {i}: nowhere to land"));
                            continue;
                        };
                        let from = [spot.x, spot.y, spot.z];
                        let to_gate = nav.find_path(from, gate).map(|w| (path_len(from, &w), clear(from, &w)));
                        if !to_gate.is_some_and(|t| t.1) {
                            wrong.push(format!("{name}, gate {i}: from {spot:?} to it {to_gate:?}"));
                        }
                        eprintln!("    gate {i}: {spot:?}, {}, {:.0} m to the gate", if safe.is_some() { "safe" } else { "not safe" }, to_gate.map_or(f32::NAN, |t| t.0));
                        // (`march` takes over this far before it)
                        let walk = nav.find_path(from, gate).unwrap_or_default();
                        let last = stretch(spot, &walk, path_len(from, &walk) - AT_GATE).last().copied().filter(|_| path_len(from, &walk) > AT_GATE);
                        let (from, spot) = last.map_or((from, spot), |q| (q, pos(q)));
                        for (what, to) in set.generators.first().map(|g| ("generator", at(g))).into_iter().chain([("boss", boss)]) {
                            let way = march_way(&nav, from, to, leap).map(|w| {
                                let round = (what == "generator" && !clear(from, &w.corners)).then(|| round_shield(&nav, &shields, gate, to, boss)).flatten();
                                let by = round.and_then(|v| way_by(&nav, &shields, from, v, to));
                                by.map_or(w, |(corners, _)| March { corners, leap: None })
                            });
                            let Some(way) = way else {
                                wrong.push(format!("{name}, gate {i}: no way to the {what}"));
                                continue;
                            };
                            // the gates on it, one after the other
                            let on: Vec<u32> = gates.iter().filter(|(.., g)| off_way(*g, spot, &way.corners, GATE_HEIGHT).is_some_and(|d| d <= GATE_NEAR)).map(|g| g.0).collect();
                            // (1211: from outside one gate there is a way to the boss through none)
                            // (its shield goes with the generator, and the boss of an Inggison or Gelkmaros fortress is behind it)
                            let shield = !clear(from, &way.corners);
                            let near: Vec<f32> = gates.iter().filter_map(|(.., g)| off_way(*g, spot, &way.corners, GATE_HEIGHT)).map(f32::round).collect();
                            eprintln!("        {what}: {:.0} m, gates {on:?} ({near:?} m), shield {shield}", path_len(from, &way.corners));
                            // (a generator behind a shield of its own is left alone, `march`)
                            if (what == "boss" && shield && map == 400010000) || (what == "generator" && shield && f.id != 1131) || (!shield && on.is_empty() && f.id != 1211) {
                                wrong.push(format!("{name}, gate {i}: to the {what} by gates {on:?}, shield {shield}"));
                            }
                        }
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// Against the server data and the navmeshes: in Inggison and Gelkmaros from where the capital's teleporter puts us to
    /// the fortresses, with a flight (`flight_detour`) and on foot. (Without `load_all`, as the bots look for ways.)
    #[test]
    fn from_the_capital_to_the_fortresses() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let mut wrong = Vec::new();
        for (map, race, loc, forts) in [(INGGISON, QuestRace::Elyos, 313u32, [2011u32, 2021]), (GELKMAROS, QuestRace::Asmodians, 314, [3011, 3021])] {
            let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, map)) else { return };
            let nav = aion_nav::NavMap::new(file);
            let l = &data.travel.teleport_locations[&loc];
            let here = [l.x, l.y, l.z];
            let flights = crate::quests::flights(&data, race);
            let xyz = |q: Position| [q.x, q.y, q.z];
            let rides: Vec<_> = flights[&map].iter().filter(|f| f.fortress.is_none() && nav.find_path(here, xyz(f.start)).is_some()).collect();
            for fort in forts {
                let set = &data.siege.fortresses[&fort].sets[&SiegeRace::Balaur];
                let g = &set.gates[entrances(&nav, set)[0]];
                let gate = [g.x, g.y, g.z];
                let best = rides.iter().filter_map(|f| Some((path_len(xyz(f.end), &nav.find_path(xyz(f.end), gate)?), f))).min_by(|a, b| a.0.total_cmp(&b.0));
                match best {
                    Some((walk, f)) => eprintln!("{fort} {race:?}: flight of {} to {}, then {walk:.0} m on foot", f.npc, f.loc_id),
                    None => wrong.push(format!("{fort}: no flight from {here:?} leads there, of {}", rides.len())),
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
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
        assert_eq!(role(&set, TOWERS[4]), Some(Role::Tower));
    }
}
