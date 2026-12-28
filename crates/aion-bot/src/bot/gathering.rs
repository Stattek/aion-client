//! Gathering skills: essencetapping (`--gather`) and aethertapping (`--aethertap`) grow by
//! gathering what stands along the way, and their next grades are bought from the masters.
//!
//! Server (`GatherableController`, `PlayerSkillList.addSkillXp`): a node gives skill only while
//! the skill is at most 40 above the node's level, and nothing at 99/199/299 until the next
//! grade is bought. Masters (`CraftSkillUpdateService`): CM_DIALOG_SELECT with action 45
//! (gathering) or 46 (crafts) → SM_QUESTION_WINDOW 900852 → yes → the price is taken and
//! SM_SKILL_LIST brings the new level. Aethertapping (and every craft) starts there, from
//! character level 10; essencetapping comes with the Ascension.
//!
//! Aether hangs in the air: the bot flies up to it (inside fly areas, with flight time for the
//! flight there, the gathering and the way down), gathers hovering 1.5 m from it, and flies down
//! when the flight time runs low. A gathering takes a step every 2.5 s (less with skill to
//! spare, `GatheringTask`), about twelve of them at the node's own level.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session, World};
use aion_data::professions::{self, Master};
use aion_data::{GameData, QuestRace};
use aion_proto::game::cm;
use aion_proto::game::types::{Position, Race};
use tracing::{debug, info, warn};

use super::jobs::{Ask, JobKind};
use super::{pack_exposure, AirRoute, Bot, Goal, State, BASE_FLY_TIME, FP_MARGIN};
use crate::quests::Task;
use aion_proto::game::sm::quest_status;
use crate::quests::Location;
use crate::stats::Stats;

const KINAH: u32 = 182_400_001;
/// Nodes this close to where we stand or walk are worth the stop.
pub(super) const NODE_RANGE: f32 = 25.0;
/// Gather only with this many cube slots free (the server refuses with a full cube).
const FREE_SLOTS: usize = 4;
/// Looking for a node while walking, this often.
const NODE_CHECK_EVERY: Duration = Duration::from_secs(1);
/// After starting on a node (it holds a few gatherings), no other one for this long: gathering
/// stays a side job of questing.
const NODE_EVERY: Duration = Duration::from_secs(180);
/// Hovering this far from a node in the air (the server wants 3 m).
const HOVER: f32 = 1.5;
/// Taking off, and stopping at the node before `node_in_the_air` looks at it (s of flight time).
const TAKE_OFF_FP: f32 = 2.0;
/// Nodes in the air this far up or down still count as close by.
const NODE_HEIGHT: f32 = 60.0;
/// A quest's node in the air is flown to from this far, once we are up there.
const QUEST_NODE_RANGE: f32 = 60.0;
/// `STR_GATHER_TOO_FAR_FROM_GATHER_SOURCE`, `STR_GATHER_OBSTACLE_EXIST`: not from where we stand.
pub(super) const GATHER_MISSES: [u32; 2] = [1330002, 1330003];
/// A grade is bought with this many times its price on hand, and this much left afterwards.
const PRICE_FACTOR: u64 = 2;
const KINAH_LEFT: u64 = 1_000;
/// One trip to a master on another map per this long.
const TRIP_EVERY: Duration = Duration::from_secs(2 * 3600);
/// A trip that hasn't got us to the master's map is given up after this long.
const TRIP_FOR: Duration = Duration::from_secs(30 * 60);
/// Whether a skill needs its master is checked this often.
const CHECK_EVERY: Duration = Duration::from_secs(30);
/// A master that didn't teach (out of reach, refused) is left alone this long.
const MASTER_RETRY: Duration = Duration::from_secs(3600);
/// The master's page, then the question, then the new level: each within this.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
/// Without the master's page by then, the grade is asked for anyway.
const PAGE_WAIT: Duration = Duration::from_secs(2);
/// `STR_GATHER_INVENTORY_IS_FULL`.
pub(super) const MSG_GATHER_CUBE_FULL: u32 = 1330036;

/// A master to learn from: the NPC, where it stands, what the grade costs.
#[derive(Debug, Clone, Copy)]
struct Lesson {
    master: Master,
    map: u32,
    spot: Position,
    price: u32,
}

/// Where the talk with a master stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TrainStage {
    /// CM_SHOW_DIALOG sent: waiting for the master's page.
    Page,
    /// The grade is asked for: waiting for the question, then the new skill level.
    Asked,
}

#[derive(Debug)]
pub(super) struct GatherPlan {
    /// `--gather`: essencetapping along the way.
    essence: bool,
    /// `--aethertap`: learn aethertapping, gather aether in the air.
    aether: bool,
    /// The craft this bot learns (`--craft`), see `crafting`.
    pub(super) craft: Option<u16>,
    /// The master we are going to.
    pending: Option<(Lesson, Instant)>,
    /// A trip to a master's map: the skill it is for, since when.
    trip: Option<(u16, Instant)>,
    last_trip: Option<Instant>,
    failed: HashMap<u32, Instant>,
    next_check: Instant,
    last_node_check: Instant,
    /// The node we gather for the skill, and when another one may follow (`NODE_EVERY`).
    node: Option<u32>,
    next_node: Instant,
    /// Skill levels last seen (to log and count the gains).
    levels: HashMap<u16, u16>,
    /// Testing (`--train-first`): go to a master right away, wherever it is.
    test: bool,
}

impl GatherPlan {
    /// A master planned or a trip to one (`jobs`).
    pub(super) fn training(&self) -> bool {
        self.pending.is_some() || self.trip.is_some()
    }

    pub(super) fn new(essence: bool, aether: bool, craft: Option<u16>, test: bool) -> Self {
        let now = Instant::now();
        Self {
            essence,
            aether,
            craft,
            pending: None,
            trip: None,
            last_trip: None,
            failed: HashMap::new(),
            next_check: now,
            last_node_check: now,
            node: None,
            next_node: now,
            levels: HashMap::new(),
            test,
        }
    }

    /// The gathering skills we level along the way.
    fn levelled(&self, skill: u16) -> bool {
        (skill == professions::ESSENCETAPPING && self.essence) || (skill == professions::AETHERTAPPING && self.aether)
    }

    /// The skills we go to a master for.
    fn trained(&self) -> impl Iterator<Item = u16> + '_ {
        [(self.essence, professions::ESSENCETAPPING), (self.aether, professions::AETHERTAPPING)]
            .into_iter()
            .filter(|(on, _)| *on)
            .map(|(_, skill)| skill)
            .chain(self.craft)
    }
}

/// Whether `price` can be spared: `PRICE_FACTOR` × the price on hand, `KINAH_LEFT` afterwards.
fn can_afford(kinah: u64, price: u32) -> bool {
    let price = price as u64;
    kinah >= (price * PRICE_FACTOR).max(price + KINAH_LEFT)
}

/// About how long a gathering takes (s) with the skill `diff` levels above the node's:
/// `GatheringTask` fills a bar of 1000 by 70 + ((diff + 1) / 2 + bonus) × 10 × 1..2 per step, a
/// step every 2.5 s − 60 ms × diff (at least 1.2 s), and a third of the steps fail at first.
/// From 41 above it is one step.
pub(super) fn gather_time(diff: u16) -> f32 {
    if diff >= 41 {
        return 2.0;
    }
    let diff = diff as f32;
    let bonus = if diff > 10.0 { (diff - 10.0) * 2.0 } else { 0.0 };
    let per_step = 70.0 + ((diff + 1.0) / 2.0 + bonus) * 15.0;
    let interval = (2.5 - 0.06 * diff).max(1.2);
    (1000.0 / per_step).ceil() * interval * 1.3
}

/// The flight time (s) a node in the air takes from here: `up` m to it, a gathering of `gather` s, `down` m to
/// the ground, and the margin. The same sum before the take-off (`fly_up_to_node`) and up there
/// (`node_in_the_air`). 2026-12-28: without the way down in the first, 220 of 223 flights turned back at the node.
fn node_fp(up: f32, down: f32, speed: f32, gather: f32) -> f32 {
    (up + down) / speed + gather + FP_MARGIN
}

/// Whether gathering a node of `template` would raise one of the `levelled` skills: a real
/// gatherable with no item requirement, within our character level, whose level is at most our
/// skill and not more than 40 below it, the skill not waiting for its next grade.
fn node_gives_skill(data: &GameData, world: &World, levelled: impl Fn(u16) -> bool, template: u32) -> bool {
    let q = &data.quests;
    if !q.gatherables.contains(&template) {
        return false;
    }
    let Some(&(skill, level)) = q.gather_skill.get(&template) else { return false };
    if !levelled(skill) {
        return false;
    }
    let limits = q.gather_limits.get(&template).copied().unwrap_or_default();
    if limits.req_item != 0 || u32::from(world.stats.level) < limits.level as u32 {
        return false;
    }
    world.skill_levels.get(&skill).is_some_and(|&mine| professions::gains(mine, level))
}

impl Bot<'_> {
    pub(super) fn quest_race(&self) -> QuestRace {
        if self.race == Race::Asmodian {
            QuestRace::Asmodians
        } else {
            QuestRace::Elyos
        }
    }

    /// The nearest node close to `at` worth gathering for its skill: on the ground within
    /// `NODE_RANGE`, or (`aerial`) in the air above or below that circle, where we may fly.
    fn skill_node(&self, at: Position, aerial: bool) -> Option<(u32, Position)> {
        let plan = &self.gathering;
        if !(plan.essence || plan.aether) || self.free_slots() < FREE_SLOTS {
            return None;
        }
        let data = self.travel.as_ref()?.data.clone();
        let levelled = |skill| plan.levelled(skill);
        let resting = Instant::now() < plan.next_node;
        self.world
            .gatherables
            .iter()
            .filter(|(id, _)| !resting || plan.node == Some(**id))
            .filter(|(id, (t, p))| {
                p.distance_2d(&at) <= NODE_RANGE
                    && (p.z - at.z).abs() <= if aerial { NODE_HEIGHT } else { NODE_RANGE }
                    && !self.cant_gather.contains(t)
                    && self.used.get(*id).is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
                    && node_gives_skill(&data, &self.world, levelled, *t)
            })
            .filter(|(_, (_, p))| pack_exposure(&self.world, &[[p.x, p.y, p.z]], &|n| self.reach_of(n) + super::REACH_MARGIN).is_empty() && self.in_the_air(*p) == aerial && (!aerial || self.can_fly_at(*p)))
            .map(|(id, (_, p))| (*id, *p))
            .min_by(|a, b| a.1.distance(&at).total_cmp(&b.1.distance(&at)))
    }

    /// The nearest node on the ground within `NODE_RANGE` of `at` worth gathering for its skill.
    pub(super) fn node_nearby(&self, at: Position) -> Option<(u32, Position)> {
        self.skill_node(at, false)
    }

    /// Flight time (s) a gathering of the node `object_id` should be given.
    fn gather_fp(&self, object_id: u32) -> f32 {
        let skill = self
            .world
            .gatherables
            .get(&object_id)
            .and_then(|(t, _)| self.travel.as_ref()?.data.quests.gather_skill.get(t))
            .map(|&(skill, level)| self.world.skill_levels.get(&skill).copied().unwrap_or(0).saturating_sub(level));
        gather_time(skill.unwrap_or(0))
    }

    fn flight_time(&self) -> (f32, f32) {
        if self.world.max_fp > 0 {
            (self.world.fp as f32, self.world.max_fp as f32)
        } else {
            (BASE_FLY_TIME as f32, BASE_FLY_TIME as f32)
        }
    }

    /// Flight time a node in the air takes, `up` m of flight away (`node_fp`).
    fn node_need(&self, object_id: u32, node: Position, up: f32) -> f32 {
        let down = self.landing_spot(node).map_or(60.0, |g| g.distance(&node));
        node_fp(up, down, self.fly_speed(), self.gather_fp(object_id))
    }

    /// From the ground to a node in the air: take off towards a point `HOVER` short of it, if the
    /// flight time covers the flight, the gathering and the way down. For a quest's node
    /// (`quest` not 0) we wait for flight time when a full one would do. Never for one that takes more
    /// than a full one. Returns true when that started (or the wait did).
    pub(super) fn fly_up_to_node(&mut self, s: &Session, object_id: u32, node: Position, quest: u32) -> Result<bool, ClientError> {
        if !self.is_daeva() || self.world.flying || !self.can_fly_at(node) {
            return Ok(false);
        }
        let from = self.world.position;
        let d = from.distance(&node);
        let k = if d > HOVER { (d - HOVER) / d } else { 0.0 };
        let at = Position { x: from.x + (node.x - from.x) * k, y: from.y + (node.y - from.y) * k, z: from.z + (node.z - from.z) * k, heading: from.heading_towards(&node) };
        // (air_route keeps the way down and a reserve for destinations in the air)
        let (fp, max_fp) = self.flight_time();
        let mut need = self.node_need(object_id, node, d) + TAKE_OFF_FP;
        if need > max_fp {
            return Ok(false);
        }
        let now = Instant::now();
        let mut route = self.air_route_anyhow(from, at);
        // (straight up to it when nothing is in between: over the top takes 50 m more; else as long as the way is)
        if let Some(AirRoute::Go(corners)) = &mut route {
            let nav = self.nav_map();
            let sky = self.sky(nav.as_deref());
            let low = from.z + 1.0;
            let mut line = (0..=10).map(|i| i as f32 / 10.0).map(|k| Position { x: from.x + (at.x - from.x) * k, y: from.y + (at.y - from.y) * k, z: low + (at.z - low) * k, heading: 0 });
            if sky.walls.is_some() && line.all(|p| self.can_fly_at(p)) && sky.clear([from.x, from.y, low], [at.x, at.y, at.z]) {
                *corners = vec![at];
            } else {
                let way: Vec<[f32; 3]> = corners.iter().map(|c| [c.x, c.y, c.z]).collect();
                need = self.node_need(object_id, node, aion_nav::query::path_len([from.x, from.y, from.z], &way)) + TAKE_OFF_FP;
            }
        }
        match route {
            Some(AirRoute::Go(corners)) if fp >= need => {
                info!(object_id, quest, to = ?node, fp, "a node in the air: flying up to it");
                self.take_off(s, corners, Goal::FlyTo { quest })?;
                Ok(true)
            }
            Some(route) if quest != 0 && need <= max_fp => {
                let short = Duration::from_secs_f32(((need - fp).max(0.0) * 2.0 + 2.0).min(180.0));
                let wait = match route {
                    AirRoute::Wait(w) => w.max(short),
                    AirRoute::Go(_) => short,
                };
                info!(object_id, quest, fp, wait_s = wait.as_secs(), "a node in the air: waiting for flight time");
                self.state = State::Idle { until: now + wait };
                self.fly_wait_until = Some(now + wait);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Up in the air: the node to gather from here. Our gather task's nodes first, else one for
    /// the skill. `None` when the flight time doesn't cover a gathering and the way down.
    pub(super) fn node_in_the_air(&self) -> Option<(u32, Position, u32)> {
        let me = self.world.position;
        let quest_node = match &self.quest_task {
            Some(Task::Gather { quest, npcs }) if self.world.quest(*quest).is_some_and(|q| q.status == quest_status::START) => self
                .world
                .gatherables
                .iter()
                .filter(|(id, (t, p))| {
                    npcs.contains(t)
                        && !self.cant_gather.contains(t)
                        && self.used.get(*id).is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
                        && p.distance(&me) <= QUEST_NODE_RANGE
                        && self.can_fly_at(*p)
                })
                .map(|(id, (_, p))| (*id, *p, *quest))
                .min_by(|a, b| a.1.distance(&me).total_cmp(&b.1.distance(&me))),
            _ => None,
        };
        let (object_id, node, quest) = quest_node.or_else(|| self.skill_node(me, true).filter(|_| self.gathering.aether).map(|(id, p)| (id, p, 0)))?;
        let (fp, _) = self.flight_time();
        let need = self.node_need(object_id, node, me.distance(&node));
        (fp >= need).then_some((object_id, node, quest))
    }

    /// Flying: on to a node, to hover `HOVER` from it and gather.
    pub(super) fn fly_to_node(&mut self, s: &Session, object_id: u32, node: Position, quest: u32) -> Result<bool, ClientError> {
        let from = self.world.position;
        let d = from.distance(&node);
        let k = if d > HOVER { (d - HOVER) / d } else { 0.0 };
        let at = Position { x: from.x + (node.x - from.x) * k, y: from.y + (node.y - from.y) * k, z: from.z + (node.z - from.z) * k, heading: from.heading_towards(&node) };
        if !self.can_fly_at(at) {
            return Ok(false);
        }
        let Some(way) = self.air_way(from, at) else { return Ok(false) };
        debug!(object_id, quest, distance = d, fp = self.world.fp, "flying to a node");
        self.fly_through(s, &way, Goal::Gather { object_id, quest })?;
        Ok(true)
    }

    /// Errand: a node close by that raises a gathering skill. Returns true when it moved us.
    pub(super) fn gather_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        // (group members stay with their driver)
        if self.guide.is_some() || self.world.flying {
            return Ok(false);
        }
        let Some((object_id, pos)) = self.node_nearby(self.world.position) else {
            // aether above us
            if self.gathering.aether && self.can_take_off() {
                if let Some((object_id, pos)) = self.skill_node(self.world.position, true) {
                    if self.fly_up_to_node(s, object_id, pos, 0)? {
                        return Ok(true);
                    }
                    self.used.insert(object_id, Instant::now());
                }
            }
            return Ok(false);
        };
        // a job (`jobs`), a short one: granted as a detour, else after the quest or once overdue
        let ask = Ask { on_quest: self.on_quest(), distance: pos.distance(&self.world.position), must: false };
        if !self.jobs.ask(JobKind::Gather, Instant::now(), ask) {
            return Ok(false);
        }
        // (over as soon as it starts: the node is near, and a running job would hold up the others)
        self.jobs.done(JobKind::Gather);
        debug!(object_id, template = self.world.gatherables.get(&object_id).map(|g| g.0), "gathering for the skill");
        self.move_to(s, pos, 1.0, Goal::Gather { object_id, quest: 0 })?;
        if !self.on_the_way() {
            self.used.insert(object_id, Instant::now());
            return Ok(false);
        }
        Ok(true)
    }

    /// While walking to a quest goal: a node by the way (checked once a second).
    pub(super) fn node_on_the_way(&mut self) -> Option<(u32, Position)> {
        let State::Moving { goal, .. } = &self.state else { return None };
        let walk = goal.detour_quest().is_some() && !matches!(goal, Goal::Gather { .. });
        if !walk || self.guide.is_some() || self.world.flying || self.gathering.last_node_check.elapsed() < NODE_CHECK_EVERY {
            return None;
        }
        self.gathering.last_node_check = Instant::now();
        // not with something on us, or hurt
        if self.world.hp_percent() < 50 || self.world.attacked_by.is_some_and(|(_, t)| t.elapsed() < Duration::from_secs(5)) {
            return None;
        }
        self.node_nearby(self.world.position)
    }

    /// We start on a node for the skill: the next other one waits `NODE_EVERY`.
    pub(super) fn skill_gather_started(&mut self, object_id: u32) {
        if self.gathering.node != Some(object_id) {
            self.gathering.node = Some(object_id);
            self.gathering.next_node = Instant::now() + NODE_EVERY;
        }
    }

    /// A gathering for the skill worked: the node holds several gatherings, so it is a
    /// candidate again at once.
    pub(super) fn skill_gather_over(&mut self, object_id: u32) {
        self.used.remove(&object_id);
    }

    /// Logs and counts gathering and crafting skill gains.
    pub(super) fn profession_tick(&mut self) {
        let plan = &mut self.gathering;
        for skill in [professions::ESSENCETAPPING, professions::AETHERTAPPING].into_iter().chain(plan.craft) {
            let Some(&now) = self.world.skill_levels.get(&skill) else { continue };
            let before = plan.levels.insert(skill, now);
            match before {
                Some(b) if now > b => {
                    Stats::inc(&self.stats.skill_ups);
                    if now / 10 != b / 10 || professions::capped(now) {
                        info!(skill = professions::name(skill), level = now, "skill up");
                    } else {
                        debug!(skill = professions::name(skill), level = now, "skill up");
                    }
                }
                None => debug!(skill = professions::name(skill), level = now, "skill level"),
                _ => {}
            }
        }
    }

    fn kinah_on_hand(&self) -> u64 {
        self.world.item_count(KINAH)
    }

    /// The skill to see a master about now, and the price: a skill we don't have yet or one at
    /// its cap, cheapest first, that we can pay for.
    fn lesson_wanted(&self) -> Option<(u16, u32)> {
        if !self.is_daeva() || self.my_level() < professions::MIN_LEVEL {
            return None;
        }
        let kinah = self.kinah_on_hand();
        self.gathering
            .trained()
            .filter_map(|skill| {
                let level = self.world.skill_levels.get(&skill).copied().unwrap_or(0);
                professions::upgrade_cost(skill, level).map(|price| (skill, price))
            })
            .filter(|(_, price)| can_afford(kinah, *price))
            .min_by_key(|(_, price)| *price)
    }

    /// Masters of `skill` for our race that haven't failed us lately, with their spawn spots.
    pub(super) fn masters_of(&mut self, skill: u16) -> Vec<(Master, u32, Position)> {
        let Some(travel) = self.travel.as_ref() else { return Vec::new() };
        let data = travel.data.clone();
        let race = self.quest_race();
        let failed = &mut self.gathering.failed;
        failed.retain(|_, t| t.elapsed() < MASTER_RETRY);
        professions::masters(skill, race)
            .filter(|m| !failed.contains_key(&m.npc))
            .flat_map(|m| data.quests.spawns.get(&m.npc).into_iter().flatten().map(move |s| (m, s.map_id, Position { x: s.x, y: s.y, z: s.z, heading: 0 })))
            .collect()
    }

    /// Errand: buy a skill's next grade from its master. On the master's map we walk there; from
    /// elsewhere one trip per `TRIP_EVERY` (teleporters and portals, like a quest on another map).
    pub(super) fn train_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let now = Instant::now();
        if self.gathering.pending.is_some_and(|(_, since)| since.elapsed() > TRIP_FOR) {
            self.gathering.pending = None;
        }
        if self.gathering.trip.is_some_and(|(_, since)| since.elapsed() > TRIP_FOR) {
            info!("the trip to the master took too long: giving it up");
            self.gathering.trip = None;
        }
        if self.gathering.pending.is_none() {
            if self.gathering.trip.is_none() && now < self.gathering.next_check {
                return Ok(false);
            }
            self.gathering.next_check = now + CHECK_EVERY;
            let Some((skill, price)) = self.lesson_wanted() else {
                if std::mem::take(&mut self.gathering.test) {
                    warn!(kinah = self.kinah_on_hand(), level = self.my_level(), daeva = self.is_daeva(), "nothing to learn from a master, or no kinah for it (--train-first)");
                }
                self.gathering.trip = None;
                return Ok(false);
            };
            let masters = self.masters_of(skill);
            let (map, here) = (self.world.world_id, self.world.position);
            let near = masters.iter().filter(|(_, m, _)| *m == map).min_by(|a, b| a.2.distance(&here).total_cmp(&b.2.distance(&here)));
            // a job (`jobs`): after the quest, or a short detour, or once it has waited long enough
            let distance = near.map_or(f32::MAX, |(_, _, spot)| spot.distance(&here));
            let ask = Ask { on_quest: self.on_quest(), distance, must: self.gathering.test };
            if !self.jobs.ask(JobKind::Train, now, ask) {
                return Ok(false);
            }
            match near {
                Some(&(master, map, spot)) => {
                    info!(skill = professions::name(skill), npc = master.npc, price, kinah = self.kinah_on_hand(), "going to the master");
                    self.gathering.pending = Some((Lesson { master, map, spot, price }, now));
                    self.gathering.trip = None;
                    self.gathering.test = false;
                }
                None => return self.travel_to_master(s, skill, &masters),
            }
        }
        let Some((lesson, _)) = self.gathering.pending else { return Ok(false) };
        if lesson.map != self.world.world_id {
            self.gathering.pending = None;
            return Ok(false);
        }
        let visible = self.world.nearest_with_template(&[lesson.master.npc], 150.0, &|_| true).map(|n| (n.info.object_id, n.position));
        match visible {
            Some((object_id, at)) => self.move_to(s, at, 1.5, Goal::Train { object_id })?,
            None => self.move_to(s, lesson.spot, 3.0, Goal::Train { object_id: 0 })?,
        }
        if !self.on_the_way() {
            warn!(npc = lesson.master.npc, "master out of reach");
            self.train_failed();
            return Ok(false);
        }
        Ok(true)
    }

    /// No master on this map: towards a map with one, when a trip is due.
    pub(super) fn travel_to_master(&mut self, s: &Session, skill: u16, masters: &[(Master, u32, Position)]) -> Result<bool, ClientError> {
        let now = Instant::now();
        let plan = &mut self.gathering;
        if plan.trip.is_none() {
            if !plan.test && plan.last_trip.is_some_and(|t| t.elapsed() < TRIP_EVERY) {
                return Ok(false);
            }
            plan.trip = Some((skill, now));
            plan.last_trip = Some(now);
        }
        let test = plan.test;
        let maps: Vec<u32> = masters.iter().map(|(_, map, _)| *map).collect();
        let Some(brain) = self.brain.take() else { return Ok(false) };
        let r = match brain.route_errand(&self.world, &maps) {
            Some((npc, hop)) => {
                info!(skill = professions::name(skill), ?hop, map = self.world.world_id, "travelling to a master");
                let r = self.go(s, &brain, 0, npc, Location::Travel { npc, hop }, |object_id| (Goal::Hop { object_id, hop, quest: 0 }, 1.5));
                if matches!(r, Ok(false)) {
                    warn!(npc, "can't get to the teleporter or portal on the way to a master");
                    self.gathering.trip = None;
                    self.gathering.test = false;
                }
                r
            }
            None => {
                if test || !maps.is_empty() {
                    info!(skill = professions::name(skill), map = self.world.world_id, kinah = self.kinah_on_hand(), "no master's map in reach");
                }
                self.gathering.trip = None;
                self.gathering.test = false;
                Ok(false)
            }
        };
        self.brain = Some(brain);
        r
    }

    pub(super) fn train_failed(&mut self) {
        if let Some((lesson, _)) = self.gathering.pending.take() {
            self.gathering.failed.insert(lesson.master.npc, Instant::now());
        }
        self.gathering.trip = None;
    }

    /// At the master (`object_id` 0: only its spawn spot reached, look again): open its dialog.
    pub(super) fn arrive_at_master(&mut self, s: &Session, object_id: u32) -> Result<State, ClientError> {
        let now = Instant::now();
        let Some((lesson, _)) = self.gathering.pending else { return Ok(State::Idle { until: now }) };
        if object_id == 0 {
            if self.world.nearest_with_template(&[lesson.master.npc], 30.0, &|_| true).is_none() {
                warn!(npc = lesson.master.npc, "no master at its spawn spot");
                self.train_failed();
            }
            return Ok(State::Idle { until: now + Duration::from_millis(300) });
        }
        let before = self.world.skill_levels.get(&lesson.master.skill).copied().unwrap_or(0);
        s.send(cm::target_select(object_id, false))?;
        s.send(cm::show_dialog(object_id))?;
        Ok(State::Training { object_id, skill: lesson.master.skill, before, stage: TrainStage::Page, since: now })
    }

    fn ask_for_grade(&mut self, s: &Session) -> Result<(), ClientError> {
        let Some((lesson, _)) = self.gathering.pending else { return Ok(()) };
        if let State::Training { object_id, stage, since, .. } = &mut self.state {
            s.send(cm::dialog_select(*object_id, lesson.master.action() as u16, 0, 0, 0))?;
            *stage = TrainStage::Asked;
            *since = Instant::now();
        }
        Ok(())
    }

    /// The master's page (any) while we wait for it: ask for the grade.
    pub(super) fn on_master_page(&mut self, s: &Session, page_object: u32) -> Result<(), ClientError> {
        if matches!(self.state, State::Training { object_id, stage: TrainStage::Page, .. } if object_id == page_object) {
            self.ask_for_grade(s)?;
        }
        Ok(())
    }

    /// The master's "learn this for N kinah?".
    pub(super) fn on_learn_question(&mut self, s: &Session, sender_id: u32) -> Result<(), ClientError> {
        let yes = matches!(self.state, State::Training { .. });
        debug!(yes, "master's question");
        s.send(cm::question_response(professions::LEARN_QUESTION, yes, sender_id))
    }

    /// At the master: the page, the question and the new level, each in time.
    pub(super) fn training_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        let State::Training { object_id, skill, before, stage, since } = self.state else { return Ok(()) };
        let level = self.world.skill_levels.get(&skill).copied().unwrap_or(0);
        if level > before {
            let price = self.gathering.pending.take().map(|(l, _)| l.price);
            info!(skill = professions::name(skill), level, ?price, kinah = self.kinah_on_hand(), "learned from the master");
            Stats::inc(&self.stats.trained);
            self.gathering.trip = None;
            self.gathering.next_check = Instant::now();
            s.send(cm::close_dialog(object_id))?;
            self.state = State::Idle { until: Instant::now() + Duration::from_secs(1) };
            return Ok(());
        }
        match stage {
            TrainStage::Page if since.elapsed() > PAGE_WAIT => self.ask_for_grade(s)?,
            TrainStage::Asked if since.elapsed() > ANSWER_TIMEOUT => {
                warn!(skill = professions::name(skill), level, kinah = self.kinah_on_hand(), "the master didn't teach us");
                self.train_failed();
                s.send(cm::close_dialog(object_id))?;
                self.state = State::Idle { until: Instant::now() };
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> GameData {
        let mut data = GameData::default();
        let q = &mut data.quests;
        // an essencetapping node of level 20, an aether one of level 1, a level-30 one, an event node
        for (id, skill, level) in [(400001, professions::ESSENCETAPPING, 20), (401001, professions::AETHERTAPPING, 1), (400007, professions::ESSENCETAPPING, 25), (400900, professions::ESSENCETAPPING, 1)] {
            q.gatherables.insert(id);
            q.gather_skill.insert(id, (skill, level));
        }
        q.gather_limits.insert(400007, aion_data::GatherLimits { level: 30, req_item: 0 });
        q.gather_limits.insert(400900, aion_data::GatherLimits { level: 0, req_item: 164000099 });
        // a static object that is no gatherable
        q.gather_skill.insert(700001, (professions::ESSENCETAPPING, 1));
        data
    }

    /// Bot 590 at quest 1301's node (skill 1, 9 m/s, 60 s of flight time), 2026-12-28.
    #[test]
    fn a_flight_to_a_node_counts_the_way_down() {
        let (speed, full, gather) = (9.0, 60.0, gather_time(0));
        // 56 m up and 54 m down: 42 s of gathering don't fit in between. (Without the way down they
        // seemed to, and it turned back at the node, over and over.)
        assert!(node_fp(56.0, 0.0, speed, gather) <= full);
        assert!(node_fp(56.0, 54.0, speed, gather) > full);
        // a lower one does, and what is enough on the ground is still enough at the node
        let (up, down) = (30.0, 28.0);
        let need = node_fp(up, down, speed, gather) + TAKE_OFF_FP;
        assert!(need <= full);
        let left = need - TAKE_OFF_FP / 2.0 - (up - HOVER) / speed;
        assert!(left >= node_fp(HOVER, down, speed, gather));
        // more skill, less time: then the high one too
        assert!(node_fp(56.0, 54.0, speed, gather_time(20)) + TAKE_OFF_FP <= full);
    }

    #[test]
    fn nodes_worth_gathering() {
        let data = data();
        let mut world = World::new(1, 210030000, Position::default());
        world.stats.level = 12;
        let essence = |skill| skill == professions::ESSENCETAPPING;
        let both = |_| true;
        // no skill yet: nothing
        assert!(!node_gives_skill(&data, &world, essence, 400001));
        // below the node's level: the server refuses
        world.skill_levels.insert(professions::ESSENCETAPPING, 10);
        assert!(!node_gives_skill(&data, &world, essence, 400001));
        // from its level to 40 above it
        for (mine, ok) in [(20, true), (60, true), (61, false)] {
            world.skill_levels.insert(professions::ESSENCETAPPING, mine);
            assert_eq!(node_gives_skill(&data, &world, essence, 400001), ok, "skill {mine}");
        }
        // at a cap nothing is gained (25 → 99 is beyond 40 anyway; a level-80 node shows it)
        let mut capped = data;
        capped.quests.gatherables.insert(400010);
        capped.quests.gather_skill.insert(400010, (professions::ESSENCETAPPING, 80));
        world.skill_levels.insert(professions::ESSENCETAPPING, 99);
        assert!(!node_gives_skill(&capped, &world, essence, 400010));
        world.skill_levels.insert(professions::ESSENCETAPPING, 100);
        assert!(node_gives_skill(&capped, &world, essence, 400010));
        let data = capped;
        // character level limit, item requirement, not a gatherable
        world.skill_levels.insert(professions::ESSENCETAPPING, 30);
        assert!(!node_gives_skill(&data, &world, essence, 400007));
        world.stats.level = 30;
        assert!(node_gives_skill(&data, &world, essence, 400007));
        assert!(!node_gives_skill(&data, &world, essence, 400900));
        assert!(!node_gives_skill(&data, &world, essence, 700001));
        // aether only with its switch, and its own skill
        world.skill_levels.insert(professions::AETHERTAPPING, 1);
        assert!(!node_gives_skill(&data, &world, essence, 401001));
        assert!(node_gives_skill(&data, &world, both, 401001));
        // switches off: nothing
        assert!(!node_gives_skill(&data, &world, |_| false, 400001));
    }

    #[test]
    fn gatherings_take_less_time_with_skill_to_spare() {
        // at the node's level about half a flight time; quick with 40 levels to spare; one step beyond
        let even = gather_time(0);
        assert!((25.0..=45.0).contains(&even), "{even}");
        assert!(gather_time(20) < even / 2.0 && gather_time(40) < 5.0);
        assert_eq!(gather_time(41), 2.0);
    }

    #[test]
    fn grades_need_spare_kinah() {
        assert!(can_afford(7_000, 3_500) && !can_afford(6_999, 3_500));
        assert!(can_afford(34_000, 17_000) && !can_afford(20_000, 17_000));
        // a cheap grade still leaves something
        assert!(!can_afford(1_200, 600) && can_afford(1_600, 600));
        let plan = GatherPlan::new(true, false, Some(professions::ALCHEMY), false);
        assert_eq!(plan.trained().collect::<Vec<_>>(), vec![professions::ESSENCETAPPING, professions::ALCHEMY]);
        assert!(plan.levelled(professions::ESSENCETAPPING) && !plan.levelled(professions::AETHERTAPPING));
        let off = GatherPlan::new(false, false, None, false);
        assert_eq!(off.trained().count(), 0);
    }
}
