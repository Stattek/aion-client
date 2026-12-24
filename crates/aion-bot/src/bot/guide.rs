//! Following a hand-written guide (`aion_data::guide`) through an instance whose way the quest data
//! doesn't tell: the first step not done yet, before errands, doors and other quests.
//!
//! What we know of the visit (who was seen, who is dead) is kept here and goes with the instance.
//! The quests' own planner has no say while a guide is under way: it knows some of the steps, but
//! shelves the quest for the others ("nothing left to try").
//!
//! - A boss is fought rested, also an elite, which a bot alone otherwise leaves be (`pull_gate`).
//! - What a step needs (a key) is looted by the usual looting. A step whose target is dead and that
//!   still isn't done, or that fails too often, ends the visit: the quest is held until the
//!   instance is gone, and we leave (`leave_instance_step`).
//! - So does a death (the server puts the quest back to its start), and a run that is lost.
//!
//! Log: `guide: next step` with its number, once for each step of a visit.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session, World};
use aion_data::guide::{self, Act, Guide, Place, Progress, Run, Step};
use aion_nav::query::path_len;
use aion_nav::NavMap;
use aion_proto::game::sm::{quest_status, QuestEntry};
use aion_proto::game::types::Position;
use tracing::{debug, info};

use super::{Bot, Goal, State, CUBE_FULL, INSTANCE_DESTROY_WAIT, NPC_REACH};
use crate::quests::{Hop, Task};

/// Rested enough for a boss (%): HP, and mana for those who fight with it.
const BOSS_HP: u32 = 95;
const BOSS_MP: u32 = 90;
/// No longer than this in one go, whatever keeps us from it.
const REST_MAX: Duration = Duration::from_secs(180);
/// A boss we see but have farther to walk to than this is walked up to first, to `NEAR_BOSS`, like
/// any place: a fight's own walk takes no notice of the monsters on the way. (2026-12-24: from 60 to
/// 100 m away the gatekeeper is seen through the wall, up to 500 m of walk before him; 7 of 11 visits
/// ended there.)
const FIGHT_WALK: f32 = 40.0;
const NEAR_BOSS: f32 = 25.0;
/// This near to where an NPC should be, we would see it.
const IN_SIGHT: f32 = 12.0;
/// Not there after this long: gone (the server sends what is around within a second or two).
const GONE_AFTER: Duration = Duration::from_secs(10);
/// The target dead, and the step still not done: the loot and the quest update had this long.
const DEAD_WAIT: Duration = Duration::from_secs(20);
/// Walks refused, talks without effect, targets given up on, before the step counts as failed.
const MAX_TRIES: u32 = 6;
/// Between two of those.
const TRY_AGAIN: Duration = Duration::from_secs(5);
/// A step takes a few minutes, the longest walk with its fights included.
const STEP_MAX: Duration = Duration::from_secs(25 * 60);
/// After arriving or a revive the quest update may still be on its way.
const SETTLE: Duration = Duration::from_secs(5);

/// The visit so far.
#[derive(Debug, Default)]
pub(super) struct GuidePlan {
    seen: HashSet<u32>,
    dead: HashSet<u32>,
    now: Option<Doing>,
    /// Why this visit leads nowhere any more.
    over: Option<&'static str>,
    /// Said that we leave.
    leaving: bool,
}

/// The step we are at.
#[derive(Debug)]
struct Doing {
    step: &'static Step,
    since: Instant,
    tries: u32,
    tried_at: Option<Instant>,
    /// Since when its target is dead, or not where it should be.
    missing: Option<Instant>,
    resting: Option<Instant>,
}

impl Doing {
    fn new(step: &'static Step) -> Self {
        Self { step, since: Instant::now(), tries: 0, tried_at: None, missing: None, resting: None }
    }

    /// One more try. False: too soon after the last.
    fn try_now(&mut self, now: Instant) -> bool {
        if self.tried_at.is_some_and(|t| now.duration_since(t) < TRY_AGAIN) {
            return false;
        }
        self.tried_at = Some(now);
        self.tries += 1;
        true
    }

    fn failed(&self, now: Instant) -> Option<&'static str> {
        if self.tries > MAX_TRIES {
            Some("a step failed too often")
        } else if now.duration_since(self.since) > STEP_MAX {
            Some("a step took too long")
        } else {
            None
        }
    }
}

impl GuidePlan {
    /// What the NPCs in sight tell.
    fn look(&mut self, world: &World) {
        for n in world.npcs.values().filter(|n| !n.info.player) {
            self.seen.insert(n.info.template_id);
            if n.dead {
                self.dead.insert(n.info.template_id);
            }
        }
    }

    pub(super) fn npc_died(&mut self, template: u32) {
        self.dead.insert(template);
    }
}

/// The visit as the guide asks about it.
struct Visit<'a> {
    world: &'a World,
    plan: &'a GuidePlan,
    quest: Option<&'a QuestEntry>,
}

impl Run for Visit<'_> {
    fn progress(&self) -> Option<Progress> {
        match self.quest {
            Some(q) if q.status == quest_status::START => Some(Progress::At(q.var(0))),
            Some(q) if q.status == quest_status::REWARD => Some(Progress::Reward),
            _ => None,
        }
    }
    fn holds(&self, item: u32) -> bool {
        self.world.item_count(item) > 0
    }
    fn door_open(&self, door: u32) -> Option<bool> {
        self.world.doors.get(&door).copied()
    }
    fn dead(&self, npc: u32) -> bool {
        self.plan.dead.contains(&npc)
    }
    fn seen(&self, npc: u32) -> bool {
        self.plan.seen.contains(&npc)
    }
    fn position(&self) -> Place {
        let p = self.world.position;
        [p.x, p.y, p.z]
    }
}

/// What to do now.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Turn {
    /// The guide has nothing to say: its quest isn't under way.
    NotOurs,
    Do { quest: u32, step: &'static Step },
    Leave { quest: u32, why: &'static str },
}

/// `held`: the quest is on hold (too many deaths, given up).
fn turn(guide: &'static Guide, world: &World, plan: &GuidePlan, held: bool) -> Turn {
    let under_way = |q: &&u32| world.quest(**q).is_some_and(|q| matches!(q.status, quest_status::START | quest_status::REWARD));
    let Some(&quest) = guide.quests.iter().find(under_way) else { return Turn::NotOurs };
    let run = Visit { world, plan, quest: world.quest(quest) };
    if run.progress() != Some(Progress::Reward) {
        if let Some(why) = plan.over {
            return Turn::Leave { quest, why };
        }
        if run.progress() == Some(Progress::At(0)) {
            return Turn::Leave { quest, why: "the quest is back at its start" };
        }
        if guide.is_lost(&run) {
            return Turn::Leave { quest, why: "it can't be finished in here any more" };
        }
        if held {
            return Turn::Leave { quest, why: "the quest is on hold" };
        }
    }
    match guide.next_step(&run) {
        Some(step) if step.act == Act::Exit => Turn::Leave { quest, why: "all done" },
        Some(step) => Turn::Do { quest, step },
        None => Turn::NotOurs,
    }
}

/// Whether the walk to a boss is a long one (`FIGHT_WALK`).
fn walk_up_first(nav: &NavMap, from: Place, boss: Place) -> bool {
    nav.find_path(from, boss).is_some_and(|way| path_len(from, &way) > FIGHT_WALK)
}

impl Bot<'_> {
    /// `id` is what the guide wants dead now, or in one pack with it and no other tough monster:
    /// its instance is for one player, no party will ever come.
    pub(super) fn guide_wants(&self, id: u32, tough: &[u32]) -> bool {
        let Some(step) = self.guided.now.as_ref().map(|d| d.step).filter(|s| s.act == Act::Kill) else { return false };
        if guide::on_map(self.world.world_id).is_none() {
            return false;
        }
        let target = |id: &u32| self.world.npcs.get(id).is_some_and(|n| n.info.template_id == step.npc);
        target(&id) || tough.iter().all(target)
    }

    /// `id` is what the guide's step is about: worth any walk.
    pub(super) fn guide_target(&self, id: u32) -> bool {
        let step = self.guided.now.as_ref().map(|d| d.step).filter(|s| s.act == Act::Kill && guide::on_map(self.world.world_id).is_some());
        step.is_some_and(|s| self.world.npcs.get(&id).is_some_and(|n| n.info.template_id == s.npc))
    }

    /// The guide's turn. True when it took it.
    pub(super) fn guide_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let Some(guide) = guide::on_map(self.world.world_id) else { return Ok(false) };
        if self.player_led() {
            return Ok(false);
        }
        let Some(brain) = self.brain.as_ref() else { return Ok(false) };
        self.guided.look(&self.world);
        let turn = turn(guide, &self.world, &self.guided, brain.given_up_here(&self.world));
        let now = Instant::now();
        let (quest, step) = match turn {
            Turn::NotOurs => return Ok(false),
            Turn::Leave { quest, why } => {
                self.guided.now = None;
                if self.arrived_at.elapsed() < SETTLE {
                    self.state = State::Idle { until: now + Duration::from_secs(1) };
                    return Ok(true);
                }
                if !std::mem::replace(&mut self.guided.leaving, true) {
                    info!(quest, map = guide.map, why, "guide: leaving the instance");
                }
                // (with false for long the logout follows, `STRANDED_RELOG`)
                return self.leave_instance_step(s);
            }
            Turn::Do { quest, step } => (quest, step),
        };
        self.guided.leaving = false;
        if self.guided.now.as_ref().is_none_or(|d| d.step != step) {
            let n = guide.steps.iter().position(|s| s == step).map_or(0, |i| i + 1);
            info!(quest, map = guide.map, step = n, of = guide.steps.len(), name = step.name, hp = self.world.hp_percent(), "guide: next step");
            self.guided.now = Some(Doing::new(step));
        }
        self.not_stranded();
        self.working_on = quest;
        self.quest_task = Some(match step.act {
            Act::Kill => Task::Kill { quest, npcs: vec![step.npc] },
            _ => Task::Talk { quest, npc: step.npc, accept: false },
        });
        if let Some(why) = self.guided.now.as_ref().and_then(|d| d.failed(now)) {
            self.give_guide_up(quest, step, why);
            return Ok(true);
        }
        // no room for a key: room first
        if (self.free_slots() <= CUBE_FULL || self.server_full()) && self.bag_step(s)? {
            return Ok(true);
        }
        // a shut door our last walk met (one that needs another key than the steps have brought)
        if self.guide_door(s)? {
            return Ok(true);
        }
        match step.act {
            Act::Kill => self.guide_kill(s, quest, step)?,
            Act::Talk | Act::Portal | Act::Exit => self.guide_use(s, quest, step)?,
        }
        Ok(true)
    }

    fn guide_door(&mut self, s: &Session) -> Result<bool, ClientError> {
        let task = self.quest_task.clone();
        let Some(mut brain) = self.brain.take() else { return Ok(false) };
        let r = self.unlock_step(s, &mut brain);
        self.brain = Some(brain);
        let at_it = r?;
        if !at_it {
            self.quest_task = task;
        }
        Ok(at_it)
    }

    fn guide_kill(&mut self, s: &Session, quest: u32, step: &'static Step) -> Result<(), ClientError> {
        let now = Instant::now();
        let alive = self.world.nearest_with_template(&[step.npc], f32::MAX, &|n| !n.dead && n.hp_percent > 0).map(|n| (n.info.object_id, n.position));
        if let Some((id, pos)) = alive {
            self.guided_now().missing = None;
            let me = self.world.position;
            let far = !self.fighting_us(id) && self.nav_map().is_some_and(|nav| walk_up_first(&nav, [me.x, me.y, me.z], [pos.x, pos.y, pos.z]));
            if far {
                return self.guide_move(s, pos, NEAR_BOSS, Goal::Reach { quest, npc: None });
            }
            if !self.fighting_us(id) && self.rest_first(s)? {
                return Ok(());
            }
            if self.blacklisted(id) {
                if self.guided_now().try_now(now) {
                    debug!(quest, target = id, name = step.name, "guide: at it again");
                    self.blacklist.remove(&id);
                } else {
                    self.pause(1);
                    return Ok(());
                }
            }
            return self.engage(s, id, pos);
        }
        // (nearer ones were looted before we got here, `choose_turn`)
        let corpse = self.world.nearest_with_template(&[step.npc], f32::MAX, &|n| n.lootable && !self.blacklisted(n.info.object_id)).map(|n| (n.info.object_id, n.position));
        if let Some((id, pos)) = corpse {
            return self.move_to(s, pos, 1.5, Goal::Loot(id));
        }
        if self.guided.dead.contains(&step.npc) {
            if self.missing_for(now) > DEAD_WAIT {
                self.give_guide_up(quest, step, "its target is dead and the step isn't done");
            } else {
                self.pause(1);
            }
            return Ok(());
        }
        if self.guide_walk(s, quest, step)? {
            return Ok(());
        }
        if self.missing_for(now) > GONE_AFTER {
            info!(quest, npc = step.npc, name = step.name, "guide: not there, so dead");
            self.guided.dead.insert(step.npc);
            self.guided_now().missing = None;
        }
        self.pause(1);
        Ok(())
    }

    /// Talk to the step's NPC, or go through its portal.
    fn guide_use(&mut self, s: &Session, quest: u32, step: &'static Step) -> Result<(), ClientError> {
        let now = Instant::now();
        // (what waits behind the portal attacks on sight)
        if step.act == Act::Portal && self.rest_first(s)? {
            return Ok(());
        }
        let there = self.world.nearest_with_template(&[step.npc], f32::MAX, &|n| !n.dead).map(|n| (n.info.object_id, n.position));
        let Some((object_id, pos)) = there else {
            if self.guide_walk(s, quest, step)? {
                return Ok(());
            }
            if self.missing_for(now) > GONE_AFTER {
                self.give_guide_up(quest, step, "what it needs isn't there");
            } else {
                self.pause(1);
            }
            return Ok(());
        };
        self.guided_now().missing = None;
        // only what is done from close by counts: the way there may be interrupted by any number of fights
        if pos.distance(&self.world.position) <= NPC_REACH && !self.guided_now().try_now(now) {
            self.pause(1);
            return Ok(());
        }
        let goal = match step.act {
            Act::Talk => Goal::Talk { object_id, npc: step.npc, quest },
            _ => Goal::Hop { object_id, hop: Hop::Portal { dialog: None }, quest },
        };
        self.guide_move(s, pos, 1.5, goal)
    }

    /// Towards where the step is. False when we are there.
    fn guide_walk(&mut self, s: &Session, quest: u32, step: &Step) -> Result<bool, ClientError> {
        let [x, y, z] = step.at;
        let at = Position { x, y, z, heading: 0 };
        if at.distance(&self.world.position) <= IN_SIGHT {
            return Ok(false);
        }
        self.guided_now().missing = None;
        self.guide_move(s, at, 3.0, Goal::Reach { quest, npc: None })?;
        Ok(true)
    }

    fn guide_move(&mut self, s: &Session, to: Position, short: f32, goal: Goal) -> Result<(), ClientError> {
        // (the planner doesn't hear of a walk that fails: it would give up the quest or its NPC)
        let brain = self.brain.take();
        let r = self.move_to(s, to, short, goal);
        self.brain = brain;
        r?;
        if !self.on_the_way() {
            // (once in TRY_AGAIN; a shut door is seen to first, next turn)
            self.guided_now().try_now(Instant::now());
            self.pause(1);
        }
        Ok(())
    }

    /// Sits until rested for a boss. False: rested, or it doesn't work.
    fn rest_first(&mut self, s: &Session) -> Result<bool, ClientError> {
        let mp = if self.casts_from_afar() { self.mp_percent() } else { 100 };
        if self.world.hp_percent() >= BOSS_HP && mp >= BOSS_MP {
            self.guided_now().resting = None;
            return Ok(false);
        }
        let hp = self.world.hp_percent();
        let doing = self.guided_now();
        if doing.resting.is_none() {
            debug!(hp, mp, name = doing.step.name, "guide: resting first");
        }
        if doing.resting.get_or_insert_with(Instant::now).elapsed() > REST_MAX {
            return Ok(false);
        }
        self.sit_down(s)?;
        self.pause(2);
        Ok(true)
    }

    fn guided_now(&mut self) -> &mut Doing {
        self.guided.now.as_mut().expect("guide_step sets it first")
    }

    /// How long the step's target has been dead or away; the clock starts with the first call.
    fn missing_for(&mut self, now: Instant) -> Duration {
        now.duration_since(*self.guided_now().missing.get_or_insert(now))
    }

    fn pause(&mut self, secs: u64) {
        self.state = State::Idle { until: Instant::now() + Duration::from_secs(secs) };
    }

    /// Nothing more to get in this instance: out, and not in again until it is gone.
    fn give_guide_up(&mut self, quest: u32, step: &Step, why: &'static str) {
        info!(quest, name = step.name, npc = step.npc, why, "guide: giving up on this visit");
        self.guided.over = Some(why);
        let gone = Duration::from_secs(INSTANCE_DESTROY_WAIT);
        let map = self.world.world_id;
        if let Some(b) = self.brain.as_mut() {
            b.refuse_instance(map, gone);
            b.hold(quest, why, gone);
        }
        self.pause(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAP: u32 = 300230000;

    fn world(status: u8, var: u32) -> World {
        let g = guide::on_map(MAP).unwrap();
        let [x, y, z] = g.entrance;
        let mut w = World::new(1, MAP, Position { x, y, z, heading: 0 });
        w.quests.insert(28602, QuestEntry { quest_id: 28602, status, vars: var });
        w
    }

    fn at(w: &World, plan: &GuidePlan, held: bool) -> Turn {
        turn(guide::on_map(MAP).unwrap(), w, plan, held)
    }

    fn npc_of(t: Turn) -> u32 {
        match t {
            Turn::Do { quest: 28602, step } => step.npc,
            t => panic!("{t:?}"),
        }
    }

    #[test]
    fn a_visit_from_start_to_end() {
        let mut w = world(quest_status::START, 1);
        let mut plan = GuidePlan::default();
        let hold = |w: &mut World, item: u32| w.inventory.insert(item, (item, 1));
        assert_eq!(npc_of(at(&w, &plan, false)), 216967);
        hold(&mut w, 185000098);
        assert_eq!(npc_of(at(&w, &plan, false)), 216968);
        // the vault's key went with its door
        w.inventory.clear();
        w.doors.insert(2, true);
        assert_eq!(npc_of(at(&w, &plan, false)), 216968);
        hold(&mut w, 185000109);
        assert_eq!(npc_of(at(&w, &plan, false)), 730308);
        w.inventory.clear();
        w.quests.get_mut(&28602).unwrap().vars = 2;
        assert_eq!(npc_of(at(&w, &plan, false)), 216980);
        hold(&mut w, 185000099);
        assert_eq!(npc_of(at(&w, &plan, false)), 216981);
        hold(&mut w, 185000100);
        assert_eq!(npc_of(at(&w, &plan, false)), 700939);
        w.quests.get_mut(&28602).unwrap().vars = 3;
        for npc in [216982, 217000, 217002] {
            assert_eq!(npc_of(at(&w, &plan, false)), npc);
            plan.npc_died(npc);
        }
        assert_eq!(npc_of(at(&w, &plan, false)), 700924);
        w.position = Position { x: 600.0, y: 774.0, z: 216.0, heading: 0 };
        assert_eq!(npc_of(at(&w, &plan, false)), 217005);
        w.quests.get_mut(&28602).unwrap().status = quest_status::REWARD;
        assert_eq!(at(&w, &plan, true), Turn::Leave { quest: 28602, why: "all done" });
    }

    /// The keys that are kept (`Bot::keys_here`).
    #[test]
    fn its_keys() {
        let mut items: Vec<u32> = guide::on_map(MAP).unwrap().items().collect();
        items.sort_unstable();
        items.dedup();
        assert_eq!(items, [185000098, 185000099, 185000100, 185000109]);
    }

    #[test]
    fn when_to_leave() {
        let mut plan = GuidePlan::default();
        let leaves = |w: &World, plan: &GuidePlan, held| matches!(at(w, plan, held), Turn::Leave { .. });
        // back at its start after a death; on hold
        assert!(leaves(&world(quest_status::START, 0), &plan, false));
        assert!(leaves(&world(quest_status::START, 1), &plan, true));
        // Kaliga the Unjust: lost, but not once the quest is done
        plan.seen.insert(217006);
        assert!(leaves(&world(quest_status::START, 3), &plan, false));
        assert_eq!(at(&world(quest_status::REWARD, 3), &plan, false), Turn::Leave { quest: 28602, why: "all done" });
        // given up on
        let plan = GuidePlan { over: Some("x"), ..Default::default() };
        assert_eq!(at(&world(quest_status::START, 1), &plan, false), Turn::Leave { quest: 28602, why: "x" });
        // not its quest's business
        assert_eq!(at(&world(quest_status::COMPLETE, 0), &plan, false), Turn::NotOurs);
    }

    /// Against `nav/300230000.nav`: from where the bots of 2026-12-24 saw the gatekeeper and gave up,
    /// he is walked up to, and from there he is near enough to fight.
    #[test]
    fn the_gatekeeper_behind_the_wall() {
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, MAP)) else {
            eprintln!("no nav/{MAP}.nav, skipping");
            return;
        };
        let nav = NavMap::new(file);
        nav.load_all();
        let boss = guide::on_map(MAP).unwrap().steps[0].at;
        let pos = |[x, y, z]: Place| Position { x, y, z, heading: 0 };
        for from in [[332.4811, 271.31635, 193.05928], [367.10544, 265.72147, 190.98865], [350.6623, 257.06332, 192.75525]] {
            let way = nav.find_path(from, boss).unwrap();
            let walk = path_len(from, &way);
            // as a plain fight it was refused
            assert!(!super::super::walk_worth_it(walk, pos(from).distance(&pos(boss)), false), "{from:?}: {walk} m");
            assert!(walk_up_first(&nav, from, boss));
            let end = super::super::trim_path(pos(from), way.into_iter().map(pos).collect(), NEAR_BOSS).pop().unwrap();
            assert!(!walk_up_first(&nav, [end.x, end.y, end.z], boss), "stops at {end:?}");
        }
    }

    #[test]
    fn a_step_fails_after_some_tries() {
        let step = &guide::on_map(MAP).unwrap().steps[0];
        let mut d = Doing::new(step);
        let mut now = Instant::now();
        assert!(d.try_now(now) && !d.try_now(now), "not twice at once");
        for _ in 1..MAX_TRIES {
            now += TRY_AGAIN;
            assert!(d.try_now(now) && d.failed(now).is_none());
        }
        now += TRY_AGAIN;
        assert!(d.try_now(now) && d.failed(now).is_some());
        assert!(Doing::new(step).failed(Instant::now() + STEP_MAX * 2).is_some());
    }
}
