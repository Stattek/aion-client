//! Crafting (`--craft`): every bot practises one craft. It learns it from the craft's master
//! (`gathering::train_step`), crafts the items its quests ask for when its craft makes them
//! (`Task::Craft`, planned in `quests.rs` with the components bought or gathered first), and
//! while it is on the master's map it takes work orders, which is how the skill grows.
//!
//! Work orders (`WorkOrders` handler): accepting one at the master gives its recipe and the
//! special materials; the rest is sold by the vendors there. The crafted items go back to the
//! master. A failed craft uses up its materials, so an order can run out of the given ones:
//! it is given up then (CM_DELETE_QUEST) and taken again later.
//!
//! While quests are left to do (`CraftPlan::quests_left`) crafting gets `CRAFT_MOST` an hour, not
//! counting walks (2026-12-22: 557 and 565 stood at their tools for 17 of 65 min and earned next to
//! nothing; the user: count the trip separately). Orders follow each other at the master; one isn't
//! walked to when that takes longer than the crafting it is for. A bot in a group does its order on
//! its own (`Bot::my_want`), the others go on.
//!
//! Crafting (`CraftService`): CM_CRAFT at the craft's tool (a static object, within 5 m) →
//! SM_CRAFT_UPDATE every step until 5 (made) or 6 (failed); 4 is a refusal or a cancel.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_client::movement::RUN_SPEED;
use aion_client::{ClientError, Session};
use aion_data::professions;
use aion_data::recipes;
use aion_proto::game::cm;
use aion_proto::game::sm::quest_status;
use tracing::{debug, info, warn};

use super::jobs::{Ask, JobKind, ERRAND_DETOUR};
use super::{Bot, State};
use crate::stats::Stats;

const KINAH: u32 = 182_400_001;
/// Work orders taken per visit to the master's map.
const ORDERS_PER_VISIT: u32 = 5;
/// An order's bought materials may cost this share of our kinah at most.
const ORDER_KINAH_SHARE: u64 = 4;
/// An order that got stuck or was refused isn't taken again for this long.
const ORDER_RETRY: Duration = Duration::from_secs(10 * 60);
/// With quests to do, at most this much crafting (at the tool) …
const CRAFT_MOST: Duration = Duration::from_secs(15 * 60);
/// … within this long.
const CRAFT_WINDOW: Duration = Duration::from_secs(60 * 60);
/// About what an order takes at the tool (2026-12-22: 1.7 to 2.5 min).
const ORDER_TIME: Duration = Duration::from_secs(120);
/// A walk is about this much longer than the straight line.
const WALK_FACTOR: f32 = 1.3;
/// No quest task for this long: nothing left to do but craft.
const NO_QUEST_AFTER: Duration = Duration::from_secs(60);
/// An order on the master's map without anything crafted for this long is given back.
const ORDER_STUCK: Duration = Duration::from_secs(15 * 60);
/// No SM_CRAFT_UPDATE for this long: the craft isn't running.
const CRAFT_TIMEOUT: Duration = Duration::from_secs(15);
/// The crafts by bot index: alchemy twice (it makes most of the craftable quest items).
const CRAFT_BY_INDEX: [u16; 8] = [
    professions::ALCHEMY,
    professions::WEAPONSMITHING,
    professions::ARMORSMITHING,
    professions::TAILORING,
    professions::ALCHEMY,
    professions::HANDICRAFTING,
    professions::COOKING,
    professions::CONSTRUCTION,
];

/// The craft of bot `index`: the same for an account every run.
pub(super) fn craft_of(index: u32) -> u16 {
    CRAFT_BY_INDEX[index as usize % CRAFT_BY_INDEX.len()]
}

#[derive(Debug, Default)]
pub(super) struct CraftPlan {
    /// CM_RECIPE_LIST sent (the server tells our recipes only when asked).
    asked_recipes: bool,
    /// The map we count work orders on, and how many were handed in there this visit.
    visit: Option<(u32, u32)>,
    /// Orders left alone for a while.
    bad_orders: HashMap<u32, Instant>,
    /// Testing (`--craft-first`): go to the master's map for a work order right away.
    test: bool,
    /// The craft running at the tool, since when; the ones over: when, and how long they took.
    started: Option<Instant>,
    spent: Vec<(Instant, Duration)>,
    /// No quest but work orders to do, since when.
    no_quest: Option<Instant>,
    /// The order in progress here, and when it last got on (taken up, an item crafted).
    order: Option<(u32, Instant)>,
}

impl CraftPlan {
    pub(super) fn new(test: bool) -> Self {
        Self { test, ..Default::default() }
    }

    /// The craft at the tool is over (made, failed, cancelled).
    fn craft_over(&mut self, now: Instant) {
        if let Some(t) = self.started.take() {
            self.spent.push((now, now.duration_since(t)));
        }
        if let Some((_, t)) = self.order.as_mut() {
            *t = now;
        }
    }

    /// Crafting time left in this hour.
    fn time_left(&mut self, now: Instant) -> Duration {
        self.spent.retain(|(t, _)| now.duration_since(*t) < CRAFT_WINDOW);
        CRAFT_MOST.saturating_sub(self.spent.iter().map(|(_, d)| *d).sum())
    }

    /// What the bot is at: `Some(true)` a quest of its own or the group's, `Some(false)` nothing (it
    /// hunts), `None` a work order, which tells nothing.
    fn note_quest(&mut self, on_quest: Option<bool>, now: Instant) {
        match on_quest {
            Some(true) => self.no_quest = None,
            Some(false) => {
                self.no_quest.get_or_insert(now);
            }
            None => {}
        }
    }

    /// Whether quests are left to do: assumed until there was none for `NO_QUEST_AFTER`.
    fn quests_left(&self, now: Instant) -> bool {
        self.no_quest.is_none_or(|t| now.duration_since(t) < NO_QUEST_AFTER)
    }

    /// Whether the order `quest` got nowhere for `ORDER_STUCK`.
    fn order_stuck(&mut self, quest: Option<u32>, now: Instant) -> bool {
        match (quest, self.order) {
            (None, _) => {
                self.order = None;
                false
            }
            (Some(q), Some((o, t))) if o == q => now.duration_since(t) >= ORDER_STUCK,
            (Some(q), _) => {
                self.order = Some((q, now));
                false
            }
        }
    }
}

/// Whether a walk of `distance` to the master is worth it: no longer than the crafting it is for,
/// what is `left` of the hour's time and `orders` still to do.
fn worth_the_walk(distance: f32, left: Duration, orders: u32) -> bool {
    distance <= ERRAND_DETOUR || distance * WALK_FACTOR / RUN_SPEED <= left.min(ORDER_TIME * orders).as_secs_f32()
}

/// The work order to take: of those `(quest, skillpoint, cost of the materials to buy)` at or
/// below our skill `level` that we can pay for, the highest (it raises the skill most, and only
/// orders within 40 of the skill raise it at all).
fn pick_order(orders: impl Iterator<Item = (u32, u16, u64)>, level: u16, kinah: u64) -> Option<u32> {
    orders
        .filter(|&(_, skillpoint, cost)| skillpoint <= level && professions::gains(level, skillpoint) && cost * ORDER_KINAH_SHARE <= kinah)
        .max_by_key(|&(quest, skillpoint, _)| (skillpoint, std::cmp::Reverse(quest)))
        .map(|(quest, _, _)| quest)
}

impl Bot<'_> {
    /// Work orders of our craft and race startable on this map: `(quest, skillpoint, cost)`.
    fn orders_here(&self, craft: u16) -> Vec<(u32, u16, u64)> {
        let Some(travel) = self.travel.as_ref() else { return Vec::new() };
        let data = &travel.data;
        let (race, level, map) = (self.quest_race(), self.my_level(), self.world.world_id);
        data.recipes
            .work_orders
            .values()
            .filter(|o| self.crafting.bad_orders.get(&o.quest).is_none_or(|t| t.elapsed() >= ORDER_RETRY))
            .filter_map(|o| {
                let t = data.quests.get(o.quest)?;
                let recipe = data.recipes.get(o.recipe)?;
                let fits = t.combine_skill == Some(craft as i32)
                    && recipe.skill == craft
                    && (t.race == aion_data::QuestRace::All || t.race == race)
                    && t.min_level <= level
                    && (t.max_level == 0 || level <= t.max_level)
                    && o.start_npcs.iter().any(|n| data.quests.spots(*n, map).next().is_some());
                if !fits {
                    return None;
                }
                // what the order doesn't hand out is bought: per craft, for every item it wants
                let wanted: u64 = t.collect.iter().filter(|(i, _)| *i == recipe.product).map(|(_, n)| *n as u64).sum();
                let crafts = wanted.div_ceil(recipe.quantity as u64).max(1);
                let cost: u64 = recipe.components.first()?.iter().filter(|(i, _)| !o.given.iter().any(|(g, _)| g == i)).map(|&(i, n)| data.items.get(i).map_or(0, |t| t.price) * n as u64 * crafts).sum();
                Some((o.quest, t.combine_skillpoint, cost))
            })
            .collect()
    }

    /// We hold some of what the order wants crafted.
    fn order_begun(&self, quest: u32) -> bool {
        self.travel.as_ref().and_then(|t| t.data.quests.get(quest)).is_some_and(|t| t.collect.iter().any(|(item, _)| self.world.item_count(*item) > 0))
    }

    /// We hold everything the order wants: only the hand-in is left.
    fn order_ready(&self, quest: u32) -> bool {
        self.world.quest(quest).is_some_and(|q| q.status == quest_status::REWARD)
            || self.travel.as_ref().and_then(|t| t.data.quests.get(quest)).is_some_and(|t| t.collect.iter().all(|(item, n)| self.world.item_count(*item) >= *n as u64))
    }

    /// For `CraftPlan::note_quest`: what we did last turn.
    fn quest_now(&self) -> Option<bool> {
        // (following the group's driver: the group's quests)
        if self.guide.is_some() && self.world.group.is_some() {
            return Some(true);
        }
        match self.quest_task.as_ref().map(|t| t.quest()) {
            Some(q) if self.travel.as_ref().is_some_and(|t| t.data.recipes.work_orders.contains_key(&q)) => None,
            Some(q) => Some(q != 0),
            None if self.brain.as_ref().is_some_and(|b| b.work_order().is_some()) => None,
            None => Some(false),
        }
    }

    /// A work order of our craft we have started.
    fn active_order(&self, craft: u16) -> Option<u32> {
        let data = &self.travel.as_ref()?.data;
        self.world
            .quests
            .values()
            .filter(|q| matches!(q.status, quest_status::START | quest_status::REWARD))
            .find(|q| data.recipes.work_orders.get(&q.quest_id).and_then(|o| data.recipes.get(o.recipe)).is_some_and(|r| r.skill == craft))
            .map(|q| q.quest_id)
    }

    /// Work orders: on the master's map the brain gets the order to take or go on with (it
    /// comes before the other quests), `ORDERS_PER_VISIT` a visit. Returns true when it moved us
    /// (`--craft-first`: the trip to the master's map).
    pub(super) fn craft_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let Some(craft) = self.gathering.craft else { return Ok(false) };
        let now = Instant::now();
        let at_quest = self.quest_now();
        self.crafting.note_quest(at_quest, now);
        if !self.crafting.asked_recipes {
            self.crafting.asked_recipes = true;
            s.send(cm::recipe_list())?;
        }
        // an order that ran out of materials or was shelved (out of reach): give it up, take it
        // again later (one we never took just waits)
        if let Some(quest) = self.brain.as_mut().and_then(|b| b.take_stuck_order()) {
            self.crafting.bad_orders.insert(quest, Instant::now());
            if self.world.quest(quest).is_some_and(|q| matches!(q.status, quest_status::START | quest_status::REWARD)) {
                warn!(quest, "work order can't be finished (materials used up, or out of reach): giving it up");
                s.send(cm::delete_quest(quest))?;
            } else {
                info!(quest, "work order out of reach: leaving it for now");
            }
        }
        let level = self.world.skill_levels.get(&craft).copied().unwrap_or(0);
        let map = self.world.world_id;
        let masters = self.masters_of(craft);
        let here = level > 0 && masters.iter().any(|(_, m, _)| *m == map);
        if !here {
            self.crafting.visit = None;
            self.crafting.order = None;
            if let Some(b) = self.brain.as_mut() {
                b.set_work_order(None);
            }
            // (without the craft the trip is `train_step`'s)
            if self.crafting.test && level > 0 {
                let r = self.travel_to_master(s, craft, &masters)?;
                if !r {
                    self.crafting.test = false;
                }
                return Ok(r);
            }
            return Ok(false);
        }
        let done = match self.crafting.visit {
            Some((m, n)) if m == map => n,
            _ => {
                self.crafting.visit = Some((map, 0));
                0
            }
        };
        let quests_left = self.crafting.quests_left(now) && !self.crafting.test;
        let left = if quests_left { self.crafting.time_left(now) } else { CRAFT_MOST };
        let pick = if done >= ORDERS_PER_VISIT || professions::capped(level) || left.is_zero() {
            None
        } else {
            pick_order(self.orders_here(craft).into_iter(), level, self.world.item_count(KINAH))
        };
        // handing an order in takes it again in the same talk (the master offers it at once):
        // one we haven't crafted for yet makes way for a higher one, or for the end of the visit
        let mut active = self.active_order(craft);
        if let Some(quest) = active.filter(|q| Some(*q) != pick && !self.order_begun(*q)) {
            debug!(quest, ?pick, done, craft_left_s = left.as_secs(), "giving the taken-again work order back");
            s.send(cm::delete_quest(quest))?;
            self.crafting.bad_orders.insert(quest, Instant::now());
            active = None;
            if pick.is_none() {
                if let Some(b) = self.brain.as_mut() {
                    b.set_work_order(None);
                }
                return Ok(false);
            }
        }
        // one that got nowhere (never one that only needs handing in, nor mid-craft: no turns then)
        if self.crafting.order_stuck(active, now) {
            if let Some(quest) = active.filter(|q| !self.order_ready(*q)) {
                warn!(quest, "work order gets nowhere: giving it back");
                s.send(cm::delete_quest(quest))?;
                self.crafting.bad_orders.insert(quest, now);
                self.crafting.order = None;
                if let Some(b) = self.brain.as_mut() {
                    b.set_work_order(None);
                }
                return Ok(false);
            }
        }
        // a new order is a job (`jobs`): after the quest, or with the master a short detour away, or
        // once it has waited long enough; one taken already goes on
        let pick = match (active, pick) {
            (None, Some(quest)) => {
                let here = self.world.position;
                let distance = masters.iter().filter(|(_, m, _)| *m == map).map(|(_, _, spot)| spot.distance(&here)).fold(f32::MAX, f32::min);
                // (the next one of this visit follows at once, with the master at hand: a detour)
                let on_quest = self.on_quest() || (done > 0 && distance <= ERRAND_DETOUR);
                let ask = Ask { on_quest, distance, must: self.crafting.test };
                let worth = !quests_left || worth_the_walk(distance, left, ORDERS_PER_VISIT - done);
                (worth && self.jobs.ask(JobKind::WorkOrder, now, ask)).then_some(quest)
            }
            (_, pick) => pick,
        };
        let order = active.or(pick);
        if let Some(b) = self.brain.as_mut() {
            if b.work_order() != order {
                match order {
                    Some(quest) => info!(quest, name = b.name(quest), craft = professions::name(craft), level, done, "work order"),
                    None => debug!(craft = professions::name(craft), level, done, "no work order to take"),
                }
                b.set_work_order(order);
            }
        }
        Ok(false)
    }

    /// A quest was completed: a work order counts towards this visit.
    pub(super) fn on_quest_done(&mut self, quest: u32) {
        let is_order = self.travel.as_ref().is_some_and(|t| t.data.recipes.work_orders.contains_key(&quest));
        if !is_order {
            return;
        }
        Stats::inc(&self.stats.work_orders);
        self.crafting.test = false;
        // the order's job is over: the next one queues like any other job (a waiting errand that
        // weighs more goes first)
        self.jobs.done(JobKind::WorkOrder);
        if let Some((_, n)) = self.crafting.visit.as_mut() {
            *n += 1;
        }
        if let Some(b) = self.brain.as_mut() {
            b.set_work_order(None);
        }
        info!(quest, skill = ?self.gathering.craft.and_then(|c| self.world.skill_levels.get(&c)), "work order handed in");
    }

    /// At the tool: CM_CRAFT with the recipe's first component set.
    pub(super) fn arrive_at_tool(&mut self, s: &Session, object_id: u32, quest: u32, recipe: u32) -> Result<State, ClientError> {
        let now = Instant::now();
        let idle = State::Idle { until: now + Duration::from_millis(500) };
        let Some(data) = self.travel.as_ref().map(|t| t.data.clone()) else { return Ok(idle) };
        let Some(r) = data.recipes.get(recipe) else { return Ok(idle) };
        let Some(&(template, at)) = self.world.gatherables.get(&object_id) else { return Ok(idle) };
        let materials: Vec<(u32, u64)> = r.components.first().into_iter().flatten().map(|&(i, n)| (i, n as u64)).collect();
        self.face(s, &at)?;
        debug!(quest, recipe, product = r.product, tool = template, "crafting");
        s.send(cm::craft(template, recipe, object_id, &materials))?;
        self.crafting.started = Some(now);
        Ok(State::Crafting { quest, recipe, since: now })
    }

    /// SM_CRAFT_UPDATE for our craft.
    pub(super) fn on_craft(&mut self, action: u8) {
        let State::Crafting { quest, recipe, .. } = self.state else { return };
        let now = Instant::now();
        if matches!(action, 4..=7) {
            self.crafting.craft_over(now);
        }
        match action {
            5 => {
                debug!(quest, recipe, "crafted");
                Stats::inc(&self.stats.crafts);
                // (the product arrives with the inventory update right after)
                self.state = State::Idle { until: now + Duration::from_secs(1) };
            }
            6 | 7 => {
                debug!(quest, recipe, "craft failed");
                Stats::inc(&self.stats.craft_fails);
                self.state = State::Idle { until: now + Duration::from_secs(1) };
            }
            4 => {
                warn!(quest, recipe, "craft refused or cancelled");
                if let Some(b) = self.brain.as_mut() {
                    b.failed(quest, "craft refused");
                }
                self.state = State::Idle { until: now + Duration::from_secs(1) };
            }
            _ => {
                if let State::Crafting { since, .. } = &mut self.state {
                    *since = now;
                }
            }
        }
    }

    pub(super) fn crafting_tick(&mut self) {
        let State::Crafting { quest, recipe, since } = self.state else { return };
        if since.elapsed() > CRAFT_TIMEOUT {
            warn!(quest, recipe, "no word from the server about our craft");
            self.crafting.started = None;
            if let Some(b) = self.brain.as_mut() {
                b.failed(quest, "craft unanswered");
            }
            self.state = State::Idle { until: Instant::now() };
        }
    }

    /// Components of recipes our active quests' items are crafted with: not for sale.
    pub(super) fn craft_materials(&self) -> std::collections::HashSet<u32> {
        let Some(brain) = self.brain.as_ref() else { return Default::default() };
        let data = brain.data();
        self.world
            .quests
            .values()
            .filter(|q| matches!(q.status, quest_status::START | quest_status::REWARD))
            .filter_map(|q| data.quests.get(q.quest_id))
            .flat_map(|t| t.collect.iter())
            .filter_map(|(item, _)| brain.recipe_for(&self.world, *item))
            .flat_map(|r| r.components.first().into_iter().flatten().map(|(i, _)| *i))
            .collect()
    }
}

/// The tool of the craft a recipe belongs to.
pub(super) fn tool_of(data: &aion_data::GameData, recipe: u32) -> Option<u32> {
    recipes::tool(data.recipes.get(recipe)?.skill)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (TODO 39) 15 min at the tool an hour while quests are left, walks not counted.
    #[test]
    fn crafting_time_is_limited() {
        let t0 = Instant::now();
        let at = |m: u64| t0 + Duration::from_secs(60 * m);
        let mut p = CraftPlan::default();
        assert_eq!(p.time_left(t0), CRAFT_MOST);
        // six orders of 2 min each, with 5 min of walking between
        for i in 0..6 {
            p.started = Some(at(7 * i));
            p.craft_over(at(7 * i + 2));
        }
        assert_eq!(p.time_left(at(40)), Duration::from_secs(3 * 60));
        p.started = Some(at(40));
        p.craft_over(at(44));
        assert_eq!(p.time_left(at(44)), Duration::ZERO, "an order begun may go over a little");
        // the first ones are an hour old
        assert_eq!(p.time_left(at(70)), Duration::from_secs(3 * 60));
        p.craft_over(at(70));
        assert_eq!(p.spent.len(), 5, "no craft was running");
    }

    #[test]
    fn walks_no_longer_than_the_crafting() {
        assert!(worth_the_walk(900.0, CRAFT_MOST, 5));
        // 900 m is over 3 min: not for one order, nor for the last minute
        assert!(!worth_the_walk(900.0, CRAFT_MOST, 1) && !worth_the_walk(900.0, Duration::from_secs(60), 5));
        assert!(worth_the_walk(80.0, Duration::from_secs(5), 1), "at hand");
    }

    /// Quests are taken to be left until there was none for a minute; a work order says nothing.
    #[test]
    fn quests_left_to_do() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut p = CraftPlan::default();
        assert!(p.quests_left(t0), "just logged in");
        p.note_quest(Some(false), t0);
        assert!(p.quests_left(at(30)) && !p.quests_left(at(60)));
        p.note_quest(None, at(70));
        assert!(!p.quests_left(at(300)), "crafting meanwhile");
        p.note_quest(Some(true), at(301));
        assert!(p.quests_left(at(9000)));
    }

    #[test]
    fn a_stuck_order_is_given_back() {
        let t0 = Instant::now();
        let at = |m: u64| t0 + Duration::from_secs(60 * m);
        let mut p = CraftPlan::default();
        assert!(!p.order_stuck(Some(5406), t0) && !p.order_stuck(Some(5406), at(14)));
        // an item crafted: the time starts over
        p.craft_over(at(14));
        assert!(!p.order_stuck(Some(5406), at(28)) && p.order_stuck(Some(5406), at(29)));
        // another order, or none
        assert!(!p.order_stuck(Some(5407), at(30)) && !p.order_stuck(None, at(60)) && !p.order_stuck(Some(5407), at(61)));
    }

    #[test]
    fn the_highest_order_we_can_do_and_pay() {
        let orders = [(5000, 1, 100), (5001, 10, 200), (5002, 20, 300), (5003, 30, 400)];
        // skill 25: the order at 20; one more level doesn't change it, 30 does
        assert_eq!(pick_order(orders.into_iter(), 25, 10_000), Some(5002));
        assert_eq!(pick_order(orders.into_iter(), 30, 10_000), Some(5003));
        // too poor for it: the next one down we can pay
        assert_eq!(pick_order(orders.into_iter(), 25, 1_000), Some(5001));
        assert_eq!(pick_order(orders.into_iter(), 25, 300), None);
        // a skill waiting for its next grade gains nothing: no order; far above every order: none
        assert_eq!(pick_order(orders.into_iter(), 99, 10_000), None);
        assert_eq!(pick_order(orders.into_iter(), 120, 10_000), None);
        // every craft is somebody's, alchemy twice as often
        let crafts: Vec<u16> = (400..408).map(craft_of).collect();
        for c in professions::CRAFTS {
            assert!(crafts.contains(&c), "{c}");
        }
        assert_eq!(crafts.iter().filter(|c| **c == professions::ALCHEMY).count(), 2);
        assert_eq!(craft_of(400), craft_of(408));
    }
}
