//! PvP: which players of the other race to fight, and whether to fight or run.
//!
//! `--pvp off` (the default): bots never fight players. A bot a player hits runs (to guards of
//! its race, to its group, else away from the player) and, once no hit has landed for
//! `CLEAR_AFTER`, casts Return (else Escape) when the player is still about. Group members don't
//! join a fight against a player either.
//!
//! `--pvp defend`: a player who attacks us or our group is fought when the odds allow. Our side
//! is us, the group members on the map within `ODDS_RADIUS` and the guards of our race within `GUARD_RADIUS`; theirs every enemy player
//! within `ODDS_RADIUS` (a gank pack joins in). A player's strength grows `LEVEL_STEP` times per
//! level above ours (the level comes from SM_PLAYER_INFO's tail; unknown counts as ours), times
//! its HP. Below `RUN_BELOW` we run, above `FIGHT_ABOVE` we fight, in between the last choice
//! holds. A run that reaches guards or the group may turn into a fight; one that finds no way
//! anywhere (cornered) or lasts `MAX_RUN` fights. In a party a player leads, the player decides:
//! bots fight while the leader is within `ODDS_RADIUS`.
//!
//! `--pvp pvp`: as `defend`, and about once a second (`LOOK_EVERY`), when idle or walking, we look
//! for an enemy player to attack: within `SIGHT`, on foot in reach, at odds we wouldn't run from.
//! Not in or next to a town (either side's), in an instance, on an escort, resting, soul sick or
//! just killed, and not players far below us. One that gets away (`CHASE`, `CHASE_FOR`) is left
//! alone for `GAVE_UP_FOR`, one that died near one of our bots for `KILLED_FOR`, so nobody is
//! killed over and over where they revive. In a siege the look and the chase are shorter: the
//! force stays together, and a bot at the boss or a guard finishes that first.
//!
//! `--pvp mixed`: `defend` or `pvp` by the character's name (the same after a restart).
//!
//! In a party all go by the leader's mode; when a player leads we defend, and attack the player
//! that leader attacks.
//!
//! Server (`Player.isAggroIconTo`): the enemy byte of SM_PLAYER_INFO is set for players of the
//! other race (and in free-for-all events). Duel partners aren't flagged, so they are never
//! fought, and bots don't accept duels. Enemies are given the race opposite to ours, so a
//! same-race player in a free-for-all event can't be told from the other race.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use aion_client::world::Npc;
use aion_client::{ClientError, Session};
use aion_data::NpcTemplate;
use aion_nav::query::path_len;
use aion_proto::game::types::{Position, Race};
use tracing::{debug, info};

use super::{Behavior, Bot, Goal, State, Task, FIGHT_FRESH};
use crate::coord::BotName;
use crate::stats::Stats;
use crate::PvpFlag;

/// Who counts for the odds: members and enemy players this close to us.
const ODDS_RADIUS: f32 = 30.0;
/// Guards this close fight with us.
const GUARD_RADIUS: f32 = 20.0;
/// A guard's strength against a player of our level.
const GUARD_POWER: f32 = 1.5;
/// Strength per level of difference.
const LEVEL_STEP: f32 = 1.3;
/// Our strength over theirs below which we run, and above which we fight again.
const RUN_BELOW: f32 = 0.45;
const FIGHT_ABOVE: f32 = 0.7;
/// Low on HP against a healthy attacker with odds below even: run.
const LOW_HP: u32 = 25;
const ATTACKER_HEALTHY: u8 = 60;
/// Guards this far away are worth running to.
const GUARD_REFUGE: f32 = 150.0;
/// Group members this far away (closer ones are already in the odds).
const MEMBER_REFUGE: (f32, f32) = (ODDS_RADIUS, 200.0);
/// Running away with nowhere to go: this far from the player.
const AWAY: f32 = 40.0;
/// Refuges closer than this are where we are already.
const HERE: f32 = 10.0;
/// No hit for this long while running: clear enough to cast Return.
const CLEAR_AFTER: Duration = Duration::from_secs(6);
/// The player out of sight, or this far away with no hit for `LOST_AFTER`: we got away.
const LOST_RANGE: f32 = 60.0;
const LOST_AFTER: Duration = Duration::from_secs(10);
/// With `--pvp`, a run that lasts this long ends in a fight.
const MAX_RUN: Duration = Duration::from_secs(60);
/// Stop this far from a guard or member.
const REFUGE_STOP: f32 = 4.0;

/// How often `pvp` bots look for a player to attack (and all check whose mode they go by).
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// Players this near are attacked on sight; in a siege, where the force stays together.
const SIGHT: f32 = 40.0;
const SIEGE_SIGHT: f32 = 25.0;
/// No attack when the walk there is longer than this many times the sight.
const DETOUR: f32 = 1.5;
/// A walk that ends farther than this from the player doesn't reach them (on a ledge, in the air).
const PATH_END: f32 = 4.0;
/// A chase ends this far from where it began (more than the sight, or it would end before the
/// first hit), or after this long without getting in reach; not while the player hits us.
const CHASE: f32 = 60.0;
const SIEGE_CHASE: f32 = 35.0;
const CHASE_FOR: Duration = Duration::from_secs(15);
const HIT_LATELY: Duration = Duration::from_secs(4);
/// A player who got away, or whom we can't reach, isn't attacked again for this long.
const GAVE_UP_FOR: Duration = Duration::from_secs(120);
/// Nor one who died near one of our bots (shorter in a siege: they come back to fight).
const KILLED_FOR: Duration = Duration::from_secs(300);
const SIEGE_KILLED_FOR: Duration = Duration::from_secs(60);
/// After our own death we attack nobody for this long (not in a siege).
const CALM_AFTER_DEATH: Duration = Duration::from_secs(180);
/// Players more than this many levels below us are left alone.
const FAR_BELOW: u8 = 8;
/// Merchants, obelisks, kisks and the like this near to us or the player: a town, no attacks.
const TOWN_RADIUS: f32 = 30.0;

/// Enemy players who died in sight of any of our bots, by object id.
static KILLED: LazyLock<Mutex<HashMap<u32, Instant>>> = LazyLock::new(Default::default);

/// How a bot treats players of the other race now (`PvpFlag` with `mixed` and the party settled).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    Defend,
    Pvp,
}

impl Mode {
    pub(super) fn name(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Defend => "defend",
            Mode::Pvp => "pvp",
        }
    }
}

/// Who leads our party, as far as the mode goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Leader<'a> {
    /// No party, or we lead it.
    Us,
    Bot(&'a str),
    Player,
}

/// The mode of the bot called `name` on its own. `mixed` goes by a hash of the name (FNV-1a with
/// a last mix; not std's, which may change between versions).
fn own_mode(flag: PvpFlag, name: &str) -> Mode {
    match flag {
        PvpFlag::Off => Mode::Off,
        PvpFlag::Defend => Mode::Defend,
        PvpFlag::Pvp => Mode::Pvp,
        PvpFlag::Mixed => {
            let h = name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
            let h = (h ^ (h >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
            if (h >> 40) & 1 == 0 {
                Mode::Defend
            } else {
                Mode::Pvp
            }
        }
    }
}

/// The mode of the bot called `me` in a party led by `leader`.
fn mode_with(flag: PvpFlag, me: &str, leader: Leader) -> Mode {
    match leader {
        _ if flag == PvpFlag::Off => Mode::Off,
        Leader::Us => own_mode(flag, me),
        Leader::Bot(name) => own_mode(flag, name),
        Leader::Player => Mode::Defend,
    }
}

/// How far we look for players to attack, and how far we chase one.
fn limits(siege: bool) -> (f32, f32) {
    if siege {
        (SIEGE_SIGHT, SIEGE_CHASE)
    } else {
        (SIGHT, CHASE)
    }
}

/// An enemy player we could attack.
#[derive(Debug, Clone, Copy)]
struct Prey {
    /// 0: unknown.
    level: u8,
    distance: f32,
    /// In a town, or beside guards of its race.
    sheltered: bool,
    /// Since we gave up on it, and since it died.
    gave_up: Option<Duration>,
    killed: Option<Duration>,
}

/// Whether to attack it unasked (the odds and the way there come after this).
fn worth_attacking(mode: Mode, siege: bool, my_level: u8, p: &Prey) -> bool {
    mode == Mode::Pvp
        && p.distance <= limits(siege).0
        && (p.level == 0 || p.level.saturating_add(FAR_BELOW) >= my_level)
        // (a fortress has merchants and guards everywhere)
        && (siege || !p.sheltered)
        && p.gave_up.is_none_or(|t| t >= GAVE_UP_FOR)
        && p.killed.is_none_or(|t| t >= if siege { SIEGE_KILLED_FOR } else { KILLED_FOR })
}

/// Whether a chase is over: `far` from where it began, `out_of_reach` for so long.
fn chase_over(siege: bool, far: f32, out_of_reach: Duration, hit_lately: bool) -> bool {
    !hit_lately && (far > limits(siege).1 || out_of_reach > CHASE_FOR)
}

/// The capitals and their annexes (Sanctum, Pandaemonium, cloister, academy, abbeys).
fn capital(map: u32) -> bool {
    (110_000_000..150_000_000).contains(&map)
}

/// An NPC that makes a place a town (or a camp people revive at).
fn town_npc(t: &NpcTemplate) -> bool {
    t.buys() || t.sells() || t.brokers() || t.heals_souls() || matches!(t.ai.as_str(), "resurrect" | "kisk")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Decision {
    Fight,
    Run,
}

/// Someone's strength in a fight: `LEVEL_STEP` per level above `my_level`, times HP. An unknown
/// level (0) counts as ours.
pub(super) fn power(level: u8, my_level: u8, hp_percent: u32) -> f32 {
    let level = if level == 0 { my_level } else { level };
    let diff = level as i32 - my_level as i32;
    LEVEL_STEP.powi(diff).clamp(0.2, 5.0) * hp_percent.min(100) as f32 / 100.0
}

/// Our side's strength over theirs (infinite with nobody against us).
pub(super) fn odds(ours: &[f32], theirs: &[f32]) -> f32 {
    let theirs: f32 = theirs.iter().sum();
    if theirs <= 0.0 {
        return f32::INFINITY;
    }
    ours.iter().sum::<f32>() / theirs
}

/// Fight or run, keeping `last` between the two thresholds.
pub(super) fn decide(last: Decision, odds: f32, my_hp: u32, attacker_hp: u8) -> Decision {
    if odds < RUN_BELOW || (my_hp < LOW_HP && attacker_hp > ATTACKER_HEALTHY && odds < 1.0) {
        Decision::Run
    } else if odds > FIGHT_ABOVE {
        Decision::Fight
    } else {
        last
    }
}

/// The whole choice: never a fight without `--pvp`; at a player leader's side always one;
/// else the odds (`decide`).
pub(super) fn choose(enabled: bool, leader_near: bool, last: Decision, odds: impl FnOnce() -> f32, my_hp: u32, attacker_hp: u8) -> Decision {
    if !enabled {
        Decision::Run
    } else if leader_near {
        Decision::Fight
    } else {
        decide(last, odds(), my_hp, attacker_hp)
    }
}

/// Fought for a group member: monsters, and enemy players only with `--pvp`.
pub(super) fn group_may_fight(info: &aion_proto::game::sm::NpcInfo, pvp: bool) -> bool {
    info.is_attackable() || (info.is_enemy_player() && pvp)
}

/// Guards of our race (`npc_templates.xml` tribe).
pub(super) fn guard_tribe(race: Race) -> &'static str {
    match race {
        Race::Elyos => "GUARD",
        Race::Asmodian => "GUARD_DARK",
    }
}

/// Where to run from a player at `from` when we are at `at`: directions away from it first,
/// then to the sides (never back towards it).
pub(super) fn away_points(at: Position, from: Position) -> Vec<Position> {
    let (dx, dy) = (at.x - from.x, at.y - from.y);
    let base = if dx.abs() + dy.abs() < 0.01 { 0.0 } else { dy.atan2(dx) };
    [0.0f32, 45.0, -45.0, 90.0, -90.0]
        .iter()
        .map(|deg| {
            let a = base + deg.to_radians();
            Position { x: at.x + AWAY * a.cos(), y: at.y + AWAY * a.sin(), ..at }
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Refuge {
    Guard,
    Member,
    Away,
}

#[derive(Debug)]
struct Run {
    from: u32,
    since: Instant,
    /// Return or Escape cast during this run.
    returned: bool,
}

/// An enemy player we go after.
#[derive(Debug)]
struct Chase {
    id: u32,
    from: Position,
    /// When we were last in reach of it (or set out).
    reached: Instant,
}

#[derive(Debug)]
pub(super) struct PvpPlan {
    /// Not `--pvp off`: fight players when the odds are good.
    pub(super) enabled: bool,
    flag: PvpFlag,
    mode: Mode,
    looked: Option<Instant>,
    chase: Option<Chase>,
    /// Players we gave up on.
    gave_up: HashMap<u32, Instant>,
    /// When we last were dead.
    died: Option<Instant>,
    /// The last decision against this player (hysteresis).
    last: Option<(u32, Decision)>,
    run: Option<Run>,
    /// Cornered was logged for this player.
    cornered_logged: Option<u32>,
}

impl PvpPlan {
    /// For the character called `name`; logs its mode.
    pub(super) fn new(flag: PvpFlag, name: &str) -> Self {
        let mode = own_mode(flag, name);
        info!(?flag, mode = mode.name(), "pvp mode");
        Self {
            enabled: flag != PvpFlag::Off,
            flag,
            mode,
            looked: None,
            chase: None,
            gave_up: HashMap::new(),
            died: None,
            last: None,
            run: None,
            cornered_logged: None,
        }
    }

    pub(super) fn mode(&self) -> Mode {
        self.mode
    }

    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }
}

/// An enemy player, alive.
fn alive_enemy(n: &Npc) -> bool {
    n.info.is_enemy_player() && !n.dead && n.hp_percent > 0
}

impl Bot<'_> {
    /// The odds are good enough to start a fight.
    pub(super) fn pvp_favours_us(&self) -> bool {
        self.pvp_odds(None) > FIGHT_ABOVE
    }

    fn is_player(&self, id: u32) -> bool {
        self.world.npcs.get(&id).is_some_and(|n| n.info.is_enemy_player())
    }

    /// When an enemy player last hit us.
    fn player_hit_at(&self) -> Option<Instant> {
        self.world.attacked_by.filter(|(id, _)| self.is_player(*id)).map(|(_, t)| t)
    }

    /// An enemy player near us died: left alone when it comes back.
    pub(super) fn pvp_player_died(&self, id: u32) {
        if self.is_player(id) {
            let mut killed = KILLED.lock().unwrap_or_else(|e| e.into_inner());
            killed.retain(|_, t| t.elapsed() < KILLED_FOR);
            killed.insert(id, Instant::now());
        }
    }

    fn since_killed(&self, id: u32) -> Option<Duration> {
        KILLED.lock().unwrap_or_else(|e| e.into_inner()).get(&id).map(|t| t.elapsed())
    }

    /// Whether a group fight against player `id` is over for us: we gave up on it, and it hits
    /// neither us nor a member.
    pub(super) fn pvp_given_up(&self, id: u32) -> bool {
        let hits = |a: &Option<(u32, Instant)>| a.is_some_and(|(by, t)| by == id && t.elapsed() < FIGHT_FRESH);
        self.pvp.mode == Mode::Pvp
            && self.pvp.gave_up.get(&id).is_some_and(|t| t.elapsed() < GAVE_UP_FOR)
            && !hits(&self.world.attacked_by)
            && !self.world.group.as_ref().is_some_and(|g| g.members.values().any(|m| hits(&m.attacked_by)))
    }

    /// Follows the party's leader into its mode.
    fn sync_mode(&mut self) {
        let leader = self.world.group.as_ref().filter(|g| g.leader != self.world.me);
        let name = leader.and_then(|g| g.members.get(&g.leader)).and_then(|m| m.info.name.as_deref());
        let by = match (leader, name) {
            (None, _) => Leader::Us,
            _ if self.player_led() => Leader::Player,
            (_, Some(n)) => Leader::Bot(n),
            // (a bot whose name we don't have yet: as we are)
            _ => return,
        };
        let mode = mode_with(self.pvp.flag, &self.name, by);
        if mode != self.pvp.mode {
            info!(mode = mode.name(), was = self.pvp.mode.name(), leader = name.map(|n| tracing::field::display(BotName(n))), "pvp mode changed");
            self.pvp.mode = mode;
        }
    }

    /// A player leads us and is near enough to fight beside.
    fn player_leader_near(&self) -> bool {
        self.player_led()
            && self.world.group.as_ref().and_then(|g| g.members.get(&g.leader)).is_some_and(|m| {
                m.online && m.info.map_id == self.world.world_id && m.info.position.distance(&self.world.position) <= ODDS_RADIUS
            })
    }

    /// An enemy player to attack though it hasn't hit us: the one a player leading us attacks,
    /// or in `pvp` mode the nearest worth it.
    fn pvp_look(&mut self) -> Option<(u32, Position)> {
        let ready = match &self.state {
            State::Idle { .. } => true,
            State::Moving { goal, .. } => goal.on_foot(),
            _ => false,
        };
        if self.pvp.mode == Mode::Off
            || !ready
            || !matches!(self.behavior, Behavior::Hunt | Behavior::Quest)
            || self.world.dead
            || self.world.flying
            || self.world.on_transport
            || self.gear.busy()
            || self.skills.as_ref().is_some_and(|b| b.busy())
            || matches!(self.quest_task, Some(Task::Escort { .. }))
            // (a monster at us comes first)
            || self.world.attacked_by.is_some_and(|(by, t)| t.elapsed() < HIT_LATELY && !self.is_player(by))
            || self.wants_rest()
            || self.bundle_opening()
            || self.kisk_casting()
        {
            return None;
        }
        let here = self.world.position;
        if self.player_leader_near() {
            let (id, at) = self.world.group.as_ref().and_then(|g| g.members.get(&g.leader))?.target?;
            let n = self.world.npcs.get(&id)?;
            return (at.elapsed() < FIGHT_FRESH && alive_enemy(n) && n.position.distance(&here) <= SIGHT && !self.blacklisted(id)).then_some((id, n.position));
        }
        if self.pvp.mode != Mode::Pvp {
            return None;
        }
        let siege = self.siege.busy();
        let map = self.world.world_id;
        let data = self.travel.as_ref().map(|t| t.data.clone())?;
        let calm = !siege && (self.soul_sick() || self.pvp.died.is_some_and(|t| t.elapsed() < CALM_AFTER_DEATH));
        if calm || capital(map) || data.travel.is_instance(map) {
            return None;
        }
        let their_guards = guard_tribe(match self.race {
            Race::Elyos => Race::Asmodian,
            Race::Asmodian => Race::Elyos,
        });
        let sheltered = |at: &Position| {
            self.world.npcs.values().filter(|n| !n.info.player && !n.dead).any(|n| {
                let near = n.position.distance(at) <= TOWN_RADIUS;
                (near || n.position.distance(&here) <= TOWN_RADIUS)
                    && data.quests.npc(n.info.template_id).is_some_and(|t| town_npc(t) || (near && t.tribe == their_guards))
            })
        };
        let mut prey: Vec<(u32, Position, u8, f32)> = self
            .world
            .npcs
            .values()
            .filter(|n| alive_enemy(n) && !self.blacklisted(n.info.object_id))
            .filter(|n| n.position.distance(&here) <= limits(siege).0)
            .filter(|n| {
                let id = n.info.object_id;
                let p = Prey {
                    level: n.info.level,
                    distance: n.position.distance(&here),
                    sheltered: !siege && sheltered(&n.position),
                    gave_up: self.pvp.gave_up.get(&id).map(|t| t.elapsed()),
                    killed: self.since_killed(id),
                };
                worth_attacking(self.pvp.mode, siege, self.my_level(), &p)
            })
            .map(|n| (n.info.object_id, n.position, n.hp_percent, n.position.distance(&here)))
            .collect();
        prey.sort_by(|a, b| a.3.total_cmp(&b.3));
        let my_hp = self.world.hp_percent();
        let (id, at, ..) = prey.into_iter().find(|(_, at, hp, _)| decide(Decision::Fight, self.pvp_odds(Some(*at)), my_hp, *hp) == Decision::Fight)?;
        // (one path a look: an unreachable one is given up, the next look takes the next)
        if let Some(nav) = self.nav_map() {
            let from = [here.x, here.y, here.z];
            let reached = nav.find_path(from, [at.x, at.y, at.z]).is_some_and(|path| {
                let end = path.last().copied().unwrap_or(from);
                at.distance(&Position { x: end[0], y: end[1], z: end[2], heading: 0 }) <= PATH_END && path_len(from, &path) <= limits(siege).0 * DETOUR
            });
            if !reached {
                debug!(player = id, "an enemy player we can't walk to");
                self.give_up_on(id);
                return None;
            }
        }
        Some((id, at))
    }

    fn give_up_on(&mut self, id: u32) {
        self.pvp.gave_up.retain(|_, t| t.elapsed() < GAVE_UP_FOR);
        self.pvp.gave_up.insert(id, Instant::now());
        self.pvp.chase = None;
    }

    /// Leaves the player we go after alone and gets on with what we did.
    fn end_chase(&mut self, s: &Session, id: u32, why: &str) -> Result<bool, ClientError> {
        info!(player = id, why, "leaving the player alone");
        self.give_up_on(id);
        self.pvp.last = None;
        self.stop_moving(s)?;
        self.state = State::Idle { until: Instant::now() };
        Ok(true)
    }

    /// While we go after a player in `pvp` mode: whether the chase is over (`chase_over`).
    fn pvp_chase_over(&mut self, target: Option<u32>) -> bool {
        let here = self.world.position;
        let siege = self.siege.busy();
        let in_reach = matches!(self.state, State::Attacking { .. });
        let hit_lately = target.is_some_and(|id| self.hit_by(id, HIT_LATELY));
        let Some(c) = self.pvp.chase.as_mut() else { return false };
        if target != Some(c.id) {
            self.pvp.chase = None;
            return false;
        }
        if in_reach {
            c.reached = Instant::now();
        }
        chase_over(siege, c.from.distance(&here), c.reached.elapsed(), hit_lately)
    }

    fn hit_by(&self, id: u32, within: Duration) -> bool {
        self.world.attacked_by.is_some_and(|(by, t)| by == id && t.elapsed() < within)
    }

    /// Our strength over theirs around us now, counting the enemy players around `target` too.
    fn pvp_odds(&self, target: Option<Position>) -> f32 {
        let here = self.world.position;
        let me = self.my_level();
        let mut ours = vec![power(me, me, self.world.hp_percent())];
        if let Some(g) = &self.world.group {
            ours.extend(
                g.members
                    .values()
                    .filter(|m| m.info.object_id != self.world.me && m.online && m.info.hp > 0 && m.info.map_id == self.world.world_id)
                    .filter(|m| m.info.position.distance(&here) <= ODDS_RADIUS)
                    .map(|m| power(m.info.level, me, m.hp_percent())),
            );
        }
        // (and the other bots on our siege: they join in, `siege`)
        ours.extend(self.siege_strength(ODDS_RADIUS).into_iter().map(|(level, hp)| power(level, me, hp)));
        let tribe = guard_tribe(self.race);
        let data = self.travel.as_ref().map(|t| &t.data);
        ours.extend(
            self.world
                .npcs
                .values()
                .filter(|n| !n.info.player && !n.dead && n.position.distance(&here) <= GUARD_RADIUS)
                .filter(|n| data.and_then(|d| d.quests.npc(n.info.template_id)).is_some_and(|t| t.tribe == tribe))
                .map(|n| GUARD_POWER * n.hp_percent.min(100) as f32 / 100.0),
        );
        let theirs: Vec<f32> = self
            .world
            .npcs
            .values()
            .filter(|n| alive_enemy(n) && (n.position.distance(&here) <= ODDS_RADIUS || target.is_some_and(|t| n.position.distance(&t) <= ODDS_RADIUS)))
            .map(|n| power(n.info.level, me, n.hp_percent as u32))
            .collect();
        odds(&ours, &theirs)
    }

    /// Fight `attacker` or run from it.
    pub(super) fn pvp_decision(&mut self, attacker: u32) -> Decision {
        // a player leads us: the player decides, we stay at their side
        let leader_near = self.player_leader_near();
        let last = self.pvp.last.filter(|(id, _)| *id == attacker).map_or(Decision::Fight, |(_, d)| d);
        let attacker_hp = self.world.npcs.get(&attacker).map_or(100, |n| n.hp_percent);
        let mut odds = f32::NAN;
        let d = choose(self.pvp.enabled, leader_near, last, || { odds = self.pvp_odds(None); odds }, self.world.hp_percent(), attacker_hp);
        if !self.pvp.enabled {
            return d;
        }
        if d != last {
            let n = self.world.npcs.get(&attacker);
            info!(
                player = attacker,
                level = n.map(|n| n.info.level),
                hp = attacker_hp,
                my_level = self.my_level(),
                my_hp = self.world.hp_percent(),
                odds,
                decision = ?d,
                "pvp odds changed"
            );
        }
        self.pvp.last = Some((attacker, d));
        d
    }

    /// `engage` asks this before going at a player: false when we run instead (the run is under
    /// way, or we hold where we are when there is nowhere to run and no fighting allowed).
    pub(super) fn pvp_gate(&mut self, s: &Session, id: u32) -> Result<bool, ClientError> {
        if !self.is_player(id) {
            return Ok(true);
        }
        match self.pvp_decision(id) {
            Decision::Fight => {
                self.pvp.run = None;
                if self.pvp.mode == Mode::Pvp && self.pvp.chase.as_ref().is_none_or(|c| c.id != id) {
                    self.pvp.chase = Some(Chase { id, from: self.world.position, reached: Instant::now() });
                }
                Ok(true)
            }
            Decision::Run => Ok(!self.flee(s, id)? && self.pvp.enabled),
        }
    }

    /// Runs from `from`: to guards of our race, else to the group, else away. True when a run is
    /// under way (or, in the air, the way down); false when there is nowhere to go.
    fn flee(&mut self, s: &Session, from: u32) -> Result<bool, ClientError> {
        let now = Instant::now();
        if self.world.flying {
            // on foot only: down first (the run follows on the ground)
            if !matches!(self.state, State::Moving { .. }) {
                self.descend(s)?;
            }
            return Ok(true);
        }
        let Some(attacker) = self.world.npcs.get(&from).map(|n| n.position) else { return Ok(false) };
        let Some((to, stop, refuge)) = self.refuge(attacker) else {
            if self.pvp.cornered_logged != Some(from) {
                info!(player = from, at = ?self.world.position, pvp = self.pvp.enabled, "a player attacks us and there is nowhere to run");
                self.pvp.cornered_logged = Some(from);
            }
            if !self.pvp.enabled {
                self.state = State::Idle { until: now + Duration::from_secs(1) };
            }
            return Ok(false);
        };
        if self.pvp.run.as_ref().is_none_or(|r| r.from != from) {
            let n = self.world.npcs.get(&from);
            info!(
                player = from,
                level = n.map(|n| n.info.level),
                hp = n.map(|n| n.hp_percent),
                my_level = self.my_level(),
                my_hp = self.world.hp_percent(),
                ?refuge,
                pvp = self.pvp.enabled,
                "attacked by a player: running"
            );
            Stats::inc(&self.stats.pvp_runs);
            self.pvp.run = Some(Run { from, since: now, returned: false });
        }
        self.stop_moving(s)?;
        // (`move_to` stands us up too, and sends nothing then: this is for the casts before it, which the
        // server refuses while we sit. Held we can do neither.)
        if !self.world.held() {
            self.stand_up(s)?;
        }
        // (a Chanter's Celerity, before the first step; then what slows the chaser, unless Celerity is
        // still on its way)
        self.mantra_step(s, true)?;
        if !self.mantras.changing() {
            self.shake_off(s, from)?;
        }
        self.move_to(s, to, stop, Goal::Flee { from })?;
        Ok(matches!(self.state, State::Moving { goal: Goal::Flee { .. }, .. }))
    }

    /// Where to run from a player at `attacker`, and how close to stop.
    fn refuge(&self, attacker: Position) -> Option<(Position, f32, Refuge)> {
        let here = self.world.position;
        let nav = self.nav_map();
        let reachable = |to: &Position| nav.as_ref().is_none_or(|nav| nav.find_path([here.x, here.y, here.z], [to.x, to.y, to.z]).is_some());
        let tribe = guard_tribe(self.race);
        let data = self.travel.as_ref().map(|t| &t.data);
        let mut guards: Vec<Position> = self
            .world
            .npcs
            .values()
            .filter(|n| !n.info.player && !n.dead && (HERE..=GUARD_REFUGE).contains(&n.position.distance(&here)))
            .filter(|n| data.and_then(|d| d.quests.npc(n.info.template_id)).is_some_and(|t| t.tribe == tribe))
            .map(|n| n.position)
            .collect();
        guards.sort_by(|a, b| a.distance(&here).total_cmp(&b.distance(&here)));
        if let Some(g) = guards.into_iter().take(3).find(reachable) {
            return Some((g, REFUGE_STOP, Refuge::Guard));
        }
        let mut members: Vec<Position> = self
            .world
            .group
            .as_ref()
            .map(|g| {
                g.members
                    .values()
                    .filter(|m| m.info.object_id != self.world.me && m.online && m.info.hp > 0 && m.info.map_id == self.world.world_id)
                    .map(|m| m.info.position)
                    .filter(|p| (MEMBER_REFUGE.0..=MEMBER_REFUGE.1).contains(&p.distance(&here)))
                    .collect()
            })
            .unwrap_or_default();
        members.sort_by(|a, b| a.distance(&here).total_cmp(&b.distance(&here)));
        if let Some(m) = members.into_iter().take(3).find(reachable) {
            return Some((m, REFUGE_STOP, Refuge::Member));
        }
        away_points(here, attacker)
            .into_iter()
            .filter_map(|p| match &nav {
                None => Some(p),
                Some(nav) => [0.0f32, 6.0, -6.0, 12.0, -12.0].iter().find_map(|dz| nav.snap([p.x, p.y, p.z + dz])).map(|[x, y, z]| Position { x, y, z, heading: 0 }),
            })
            .find(reachable)
            .map(|p| (p, 0.0, Refuge::Away))
    }

    /// Every step, before the state's own logic: a run under way goes on, turns into a fight, a
    /// Return, or ends; a fight with a player may turn into a run. True when this step is taken.
    pub(super) fn pvp_tick(&mut self, s: &Session) -> Result<bool, ClientError> {
        let now = Instant::now();
        let look = self.pvp.enabled && self.pvp.looked.is_none_or(|t| t.elapsed() >= LOOK_EVERY);
        if look {
            self.pvp.looked = Some(now);
            self.sync_mode();
        }
        if matches!(self.state, State::Dead { .. }) {
            self.pvp.run = None;
            self.pvp.died = Some(now);
            return Ok(false);
        }
        let Some(run) = self.pvp.run.as_ref() else {
            let target = match self.state {
                State::Attacking { target, .. } | State::Moving { goal: Goal::Attack(target), .. } => Some(target).filter(|t| self.is_player(*t)),
                _ => None,
            };
            if self.pvp_chase_over(target) {
                return self.end_chase(s, target.unwrap_or_default(), "it got away");
            }
            // fighting a player: are the odds still good?
            if let State::Attacking { target, .. } = self.state {
                if self.is_player(target) && self.pvp_decision(target) == Decision::Run {
                    // (one we went for that hasn't hit us: nothing to run from)
                    if self.pvp.chase.is_some() && !self.hit_by(target, FIGHT_FRESH) {
                        return self.end_chase(s, target, "the odds are bad");
                    }
                    return self.flee(s, target);
                }
            }
            if look {
                if let Some((id, pos)) = self.pvp_look() {
                    let n = self.world.npcs.get(&id);
                    info!(player = id, level = n.map(|n| n.info.level), my_level = self.my_level(), distance = pos.distance(&self.world.position), siege = self.siege.busy(), "an enemy player in sight: attacking");
                    self.pvp.last = Some((id, Decision::Fight));
                    self.stop_moving(s)?;
                    // (what we were doing is chosen again after the fight, or now when it can't start)
                    self.state = State::Idle { until: now };
                    self.engage(s, id, pos)?;
                    return Ok(true);
                }
            }
            return Ok(false);
        };
        let (from, since, returned) = (run.from, run.since, run.returned);
        if matches!(self.state, State::Returning { .. }) {
            return Ok(false); // (`step_returning` stops it when we are hit)
        }
        let here = self.world.position;
        let attacker = self.world.npcs.get(&from).filter(|n| alive_enemy(n)).map(|n| n.position);
        let quiet = self.player_hit_at().is_none_or(|t| t.elapsed() >= CLEAR_AFTER);
        let lost = self.player_hit_at().is_none_or(|t| t.elapsed() >= LOST_AFTER);
        // (standing about without attacking any more: let it be)
        let left_alone = self.player_hit_at().is_none_or(|t| t.elapsed() >= 2 * LOST_AFTER);
        let fleeing = matches!(self.state, State::Moving { goal: Goal::Flee { .. }, .. });
        match attacker {
            None => return self.end_run(s, from, "the player is gone"),
            Some(p) if p.distance(&here) > LOST_RANGE && lost => return self.end_run(s, from, "got away"),
            Some(_) if left_alone && !fleeing => return self.end_run(s, from, "no longer attacked"),
            _ => {}
        }
        if self.pvp.enabled && (self.pvp_decision(from) == Decision::Fight || since.elapsed() >= MAX_RUN) {
            info!(player = from, ran_s = since.elapsed().as_secs(), "stopped running: fighting the player");
            self.pvp.run = None;
            self.pvp.last = Some((from, Decision::Fight));
            let p = attacker.unwrap_or(here);
            self.stop_moving(s)?;
            self.engage(s, from, p)?;
            return Ok(true);
        }
        // clear of hits with the player still about: home to the obelisk
        if quiet && !returned && self.pvp_return(s)? {
            if let Some(r) = self.pvp.run.as_mut() {
                r.returned = true;
            }
            Stats::inc(&self.stats.pvp_returns);
            return Ok(true);
        }
        // arrived (or stopped) and still being hit: on to the next refuge
        if !fleeing && !quiet {
            return self.flee(s, from);
        }
        // arrived and quiet: wait here for the player to go (`LOST_AFTER`)
        if !fleeing {
            self.state = State::Idle { until: now + Duration::from_millis(500) };
            return Ok(true);
        }
        Ok(false)
    }

    fn end_run(&mut self, s: &Session, from: u32, why: &str) -> Result<bool, ClientError> {
        info!(player = from, why, "stopped running");
        self.pvp.run = None;
        self.pvp.last = None;
        if matches!(self.state, State::Moving { goal: Goal::Flee { .. }, .. }) {
            self.stop_moving(s)?;
            self.state = State::Idle { until: Instant::now() };
            return Ok(true);
        }
        Ok(false)
    }

    /// Return (else Escape) after a run, unless in an instance or at the bound obelisk already.
    fn pvp_return(&mut self, s: &Session) -> Result<bool, ClientError> {
        if self.travel.as_ref().is_some_and(|t| t.data.travel.is_instance(self.world.world_id)) || self.near_bind_point() {
            return Ok(false);
        }
        let Some(skill) = self.way_out_skill() else { return Ok(false) };
        self.cast_way_out(s, skill, "ran from a player")?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strength_by_level_and_hp() {
        assert_eq!(power(30, 30, 100), 1.0);
        assert_eq!(power(0, 30, 50), 0.5); // unknown level: ours
        assert!((power(31, 30, 100) - 1.3).abs() < 1e-5);
        assert_eq!(power(60, 30, 100), 5.0); // clamped
        assert_eq!(power(1, 30, 100), 0.2);
        assert_eq!(odds(&[1.0], &[]), f32::INFINITY);
        assert_eq!(odds(&[1.0, 1.0], &[1.0]), 2.0);
    }

    #[test]
    fn runs_from_far_above_fights_equals_and_keeps_its_choice_in_between() {
        let me = 30;
        // a player 5 levels above: 1 / 3.7 → run
        let o = odds(&[power(me, me, 100)], &[power(35, me, 100)]);
        assert_eq!(decide(Decision::Fight, o, 100, 100), Decision::Run);
        // our level: fight
        let o = odds(&[power(me, me, 100)], &[power(30, me, 100)]);
        assert_eq!(decide(Decision::Fight, o, 100, 100), Decision::Fight);
        // two of us against one 3 above: 2 / 2.2 → fight
        let o = odds(&[1.0, 1.0], &[power(33, me, 100)]);
        assert_eq!(decide(Decision::Run, o, 100, 100), Decision::Fight);
        // in between: the last choice holds
        assert_eq!(decide(Decision::Run, 0.6, 100, 100), Decision::Run);
        assert_eq!(decide(Decision::Fight, 0.6, 100, 100), Decision::Fight);
        // low HP against a healthy one: run even at fair-ish odds
        assert_eq!(decide(Decision::Fight, 0.9, 20, 90), Decision::Run);
        assert_eq!(decide(Decision::Fight, 0.9, 20, 40), Decision::Fight);
    }

    const NAMES: [&str; 40] = [
        "Botpk", "Bottt", "Botaa", "Botab", "Botac", "Botad", "Botae", "Botaf", "Botag", "Botah", "Botai", "Botaj", "Botak", "Botal", "Botam", "Botan", "Botao",
        "Botap", "Botaq", "Botar", "Botas", "Botat", "Botau", "Botav", "Botaw", "Botax", "Botay", "Botaz", "Botba", "Botbb", "Botbc", "Botbd", "Botbe", "Botbf",
        "Botbg", "Botbh", "Botbi", "Botbj", "Botbk", "Botbl",
    ];

    #[test]
    fn mixed_is_half_and_half_and_keeps_to_the_name() {
        let pvp = NAMES.iter().filter(|n| own_mode(PvpFlag::Mixed, n) == Mode::Pvp).count();
        assert!((12..=28).contains(&pvp), "{pvp} of {}", NAMES.len());
        assert!(NAMES.iter().all(|n| own_mode(PvpFlag::Mixed, n) != Mode::Off));
        // (fixed values: a change of the hash would swap bots around between runs)
        let modes: String = NAMES[..8].iter().map(|n| if own_mode(PvpFlag::Mixed, n) == Mode::Pvp { 'p' } else { 'd' }).collect();
        assert_eq!(modes, "ppddpddd");
        for n in NAMES {
            assert_eq!(own_mode(PvpFlag::Off, n), Mode::Off);
            assert_eq!(own_mode(PvpFlag::Defend, n), Mode::Defend);
            assert_eq!(own_mode(PvpFlag::Pvp, n), Mode::Pvp);
        }
    }

    #[test]
    fn a_party_goes_by_its_leader() {
        let of = |mode| *NAMES.iter().find(|n| own_mode(PvpFlag::Mixed, n) == mode).unwrap();
        let (calm, wild) = (of(Mode::Defend), of(Mode::Pvp));
        assert_eq!(mode_with(PvpFlag::Mixed, calm, Leader::Us), Mode::Defend);
        assert_eq!(mode_with(PvpFlag::Mixed, calm, Leader::Bot(wild)), Mode::Pvp);
        // another leader, another mode
        assert_eq!(mode_with(PvpFlag::Mixed, wild, Leader::Bot(calm)), Mode::Defend);
        for flag in [PvpFlag::Defend, PvpFlag::Pvp, PvpFlag::Mixed] {
            assert_eq!(mode_with(flag, wild, Leader::Player), Mode::Defend);
        }
        for leader in [Leader::Us, Leader::Bot(wild), Leader::Player] {
            assert_eq!(mode_with(PvpFlag::Off, calm, leader), Mode::Off);
        }
    }

    #[test]
    fn whom_to_attack_unasked() {
        let prey = Prey { level: 30, distance: 35.0, sheltered: false, gave_up: None, killed: None };
        let field = |p: Prey| worth_attacking(Mode::Pvp, false, 30, &p);
        assert!(field(prey));
        assert!(!worth_attacking(Mode::Off, false, 30, &prey) && !worth_attacking(Mode::Defend, false, 30, &prey));
        assert!(!field(Prey { distance: SIGHT + 1.0, ..prey }));
        assert!(!field(Prey { sheltered: true, ..prey }));
        // far below us: no; an unknown level counts as ours
        assert!(field(Prey { level: 22, ..prey }) && !field(Prey { level: 21, ..prey }));
        assert!(field(Prey { level: 0, ..prey }));
        // given up on or killed: left alone for a while
        let secs = |s| Some(Duration::from_secs(s));
        assert!(!field(Prey { gave_up: secs(60), ..prey }) && field(Prey { gave_up: secs(121), ..prey }));
        assert!(!field(Prey { killed: secs(299), ..prey }) && field(Prey { killed: secs(301), ..prey }));
        // in a siege: only near the force, merchants or not, and those who come back sooner
        let siege = |p: Prey| worth_attacking(Mode::Pvp, true, 30, &p);
        assert!(!siege(prey));
        let near = Prey { distance: 20.0, sheltered: true, killed: secs(61), ..prey };
        assert!(siege(near) && !field(near));
        assert!(!siege(Prey { killed: secs(30), ..near }));
    }

    #[test]
    fn chases_end() {
        let s = Duration::from_secs;
        assert!(!chase_over(false, 50.0, s(5), false));
        assert!(chase_over(false, CHASE + 1.0, s(0), false));
        assert!(chase_over(false, 5.0, s(16), false));
        // it hits us: a fight, not a chase
        assert!(!chase_over(false, CHASE + 1.0, s(16), true));
        // shorter in a siege; and always farther than the first walk to the player
        assert!(chase_over(true, 50.0, s(5), false));
        for siege in [false, true] {
            let (sight, chase) = limits(siege);
            assert!(sight < chase);
        }
    }

    #[test]
    fn capitals_are_towns() {
        assert!(capital(110010000) && capital(120010000) && capital(130090000));
        assert!(!capital(210010000) && !capital(400010000) && !capital(600010000));
    }

    #[test]
    fn without_pvp_bots_never_fight_players() {
        let npc = |player| aion_proto::game::sm::NpcInfo { object_id: 1, template_id: 0, creature_type: 0, state: 0, position: Position::default(), hp_percent: 100, max_hp: 0, level: 30, player, creator: 0, speed: 0.0, attack_speed: 0 };
        for leader_near in [false, true] {
            assert_eq!(choose(false, leader_near, Decision::Fight, || 10.0, 100, 10), Decision::Run);
        }
        assert_eq!(choose(true, true, Decision::Run, || 0.1, 100, 100), Decision::Fight);
        assert_eq!(choose(true, false, Decision::Fight, || 0.1, 100, 100), Decision::Run);
        assert_eq!(choose(true, false, Decision::Run, || 2.0, 100, 100), Decision::Fight);
        // group members: monsters always, players only with the switch
        assert!(group_may_fight(&npc(false), false) && group_may_fight(&npc(false), true));
        assert!(!group_may_fight(&npc(true), false) && group_may_fight(&npc(true), true));
    }

    #[test]
    fn runs_away_from_the_player_never_towards_it() {
        let at = Position { x: 100.0, y: 100.0, z: 5.0, heading: 0 };
        let from = Position { x: 90.0, ..at };
        let points = away_points(at, from);
        assert_eq!(points.len(), 5);
        // straight away first
        assert!((points[0].x - 140.0).abs() < 1e-3 && (points[0].y - 100.0).abs() < 1e-3);
        for p in &points {
            assert!(p.distance(&from) >= at.distance(&from), "{p:?} goes back towards the player");
            assert!((p.distance(&at) - AWAY).abs() < 1e-3);
        }
        assert_eq!(guard_tribe(Race::Elyos), "GUARD");
        assert_eq!(guard_tribe(Race::Asmodian), "GUARD_DARK");
    }
}
