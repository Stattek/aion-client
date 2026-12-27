//! The character warehouse: room for stigmas we can't wear yet and stigma bundles that don't open
//! yet, when the cube runs short of slots (the user, 2026-12-23: bundles are never thrown away, and
//! what is stored counts when looking for spare copies, see `Bot::stacks`).
//!
//! Server rules:
//! - A keeper (`func_dialogs` 26, about one per open-world map, several in the cities) opens it: CM_SHOW_DIALOG, then
//!   CM_DIALOG_SELECT DEPOSIT_CHAR_WAREHOUSE (26) → a dialog window; 26 is for taking out as well (25
//!   isn't handled). It stays open while we are in talk range and don't close the dialog
//!   (`Player.setStorageManager`, `ItemRestrictionService.isAtStorageManager`).
//! - CM_MOVE_ITEM moves a whole stack, free of charge, keeping its object id. Items need the
//!   `STORABLE_IN_WH` mask bit. Refusals put the item back with a message (`MSG_*`), or without one
//!   when the warehouse isn't open.
//! - 24 slots, 8 more per expansion (which bots don't buy). All of it comes at login and every change
//!   after that (`World.warehouse`): nothing to remember between sessions.
//!
//! Only the character's own warehouse is used, never the account's or a legion's.
//!
//! A visit is a job (`jobs`, `JobKind::Warehouse`). It is wanted with the cube nearly full, for a
//! stigma we can wear now or bundles that open now and have room, and at a keeper close by, right
//! after a sale above all. A visit that moves nothing, a full warehouse and a keeper that doesn't
//! work each hold the next one back.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_data::{ItemTemplate, QuestRace};
use aion_proto::game::cm::{self, dialog_action};
use aion_proto::game::sm::{ServerPacket, CHARACTER_WAREHOUSE};
use aion_proto::game::types::{Position, Race};
use tracing::{info, warn};

use super::bags::{ERRAND_DETOUR, LOW_FREE, NEAR, NEAR_FREE};
use super::jobs::{Ask, JobKind};
use super::{Bot, Goal, State};

/// `ItemMask.STORABLE_IN_WH`.
const STORABLE: u32 = 1 << 3;
const CUBE: u8 = 0;
/// Onto a stack of the same item, else the first free slot.
const ANY_SLOT: u16 = 0xFFFF;
/// STR_WAREHOUSE_CANT_DEPOSIT_ITEM: this item never.
const MSG_CANT_STORE: u32 = 1300418;
/// STR_WAREHOUSE_DEPOSIT_FULL_BASKET: the warehouse is full.
const MSG_WAREHOUSE_FULL: u32 = 1300421;
/// STR_WAREHOUSE_FULL_INVENTORY: the cube is full.
const MSG_CUBE_FULL: u32 = 1390149;
/// A trip of its own needs this many stacks to store.
const WORTH_A_TRIP: usize = 2;
/// Bundles come back out only with more free slots than this, or they would go in again at once.
const ROOM_FOR_BUNDLES: usize = NEAR_FREE;
/// After a sale, a keeper within `ERRAND_DETOUR` is part of the trip for this long.
const WITH_SALE: Duration = Duration::from_secs(2 * 60);
/// No new visit this soon after the last; and after one that moved nothing.
const VISIT_AGAIN: Duration = Duration::from_secs(10 * 60);
const IDLE_VISIT_AGAIN: Duration = Duration::from_secs(60 * 60);
/// The server said the warehouse is full though we counted room: nothing stored for this long.
const FULL_FOR: Duration = Duration::from_secs(60 * 60);
/// A keeper that didn't answer, or can't be reached.
const RETRY_KEEPER_AFTER: Duration = Duration::from_secs(10 * 60);
/// We died on the way to one.
const DEADLY_KEEPER_FOR: Duration = Duration::from_secs(60 * 60);
const PLAN_FOR: Duration = Duration::from_secs(10 * 60);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(6);
const MOVE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq)]
struct Keeper {
    npc: u32,
    spot: Position,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StoreStage {
    /// CM_SHOW_DIALOG sent, waiting for the keeper's page.
    Dialog,
    /// DEPOSIT_CHAR_WAREHOUSE pressed, waiting for the window.
    Open,
    /// Moving items, one at a time.
    Moving,
}

/// What a stack is to us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A stigma that would go into a slot now.
    Wear,
    /// A stigma of our class for later.
    Later,
    /// A stored stigma we have no use for any more (its skill comes from one we wear): to sell.
    Spare,
    /// A bundle that opens now.
    Opens,
    /// A bundle for a higher level, or one that didn't open.
    Shut,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Item {
    object_id: u32,
    item_id: u32,
    kind: Kind,
}

/// One CM_MOVE_ITEM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Move {
    object_id: u32,
    item_id: u32,
    /// Into the warehouse, else out of it.
    store: bool,
}

/// What a visit would do: store first (`cube_free` slots left in the cube, `store_free` in the
/// warehouse), then take out. Later stigmas and shut bundles are stored; one that opens only with no
/// slot left to open it into. Out come stigmas to wear, then (with room to spare) bundles that open
/// and stigmas to sell.
fn plan(cube: &[Item], stored: &[Item], cube_free: usize, store_free: usize) -> Vec<Move> {
    let put = |i: &&Item| matches!(i.kind, Kind::Later | Kind::Shut) || (i.kind == Kind::Opens && cube_free == 0);
    let mut out: Vec<Move> = cube.iter().filter(put).take(store_free).map(|i| Move { object_id: i.object_id, item_id: i.item_id, store: true }).collect();
    let mut free = cube_free + out.len();
    for (kind, leave) in [(Kind::Wear, 0), (Kind::Opens, ROOM_FOR_BUNDLES), (Kind::Spare, LOW_FREE)] {
        for i in stored.iter().filter(|i| i.kind == kind) {
            if free <= leave {
                break;
            }
            free -= 1;
            out.push(Move { object_id: i.object_id, item_id: i.item_id, store: false });
        }
    }
    out
}

/// Whether these moves are worth a visit now. `near`: a keeper at hand; `with_sale`: just sold, and
/// one close by. (Stigmas to sell are never a reason: they lie well where they are.)
fn visit_wanted(moves: &[Move], to_wear: bool, opens: bool, free: usize, near: bool, with_sale: bool) -> bool {
    let store = moves.iter().filter(|m| m.store).count();
    to_wear || opens || (store > 0 && (with_sale || (near && free <= NEAR_FREE))) || (store >= WORTH_A_TRIP && free <= LOW_FREE)
}

/// The server lets it into a character warehouse.
pub(super) fn storable(t: &ItemTemplate) -> bool {
    t.mask & STORABLE != 0
}

#[derive(Debug, Default)]
pub(super) struct WarehousePlan {
    pending: Option<(Keeper, Instant)>,
    /// Keepers not to go to: npc → until when.
    failed: HashMap<u32, Instant>,
    /// No visit before.
    not_before: Option<Instant>,
    /// The server says it is full: nothing stored before.
    full_until: Option<Instant>,
    /// Item ids the server doesn't store.
    refused: HashSet<u32>,
    /// Stacks whose move got no answer or a refusal (object ids).
    stuck: HashSet<u32>,
    /// The visit's moves still to make, the one under way, and how many went through.
    moves: VecDeque<Move>,
    current: Option<(Move, Instant)>,
    moved: usize,
}

impl WarehousePlan {
    /// A visit is planned (`jobs`).
    pub(super) fn busy(&self) -> bool {
        self.pending.is_some()
    }

    /// A refusal by message: what the rest of the visit can still do.
    fn on_refusal(&mut self, msg_id: u32, now: Instant) {
        let Some((m, _)) = self.current else { return };
        match msg_id {
            MSG_CANT_STORE if m.store => {
                self.refused.insert(m.item_id);
            }
            MSG_WAREHOUSE_FULL if m.store => {
                self.full_until = Some(now + FULL_FOR);
                self.moves.retain(|m| !m.store);
            }
            MSG_CUBE_FULL if !m.store => self.moves.retain(|m| m.store),
            _ => return,
        }
        self.current = None;
    }

    /// A trip belongs to the map it was planned on (`Bot::plans_map`).
    pub(super) fn drop_plan(&mut self) {
        self.pending = None;
    }

    /// The visit is over: when the next may be.
    fn visited(&mut self, now: Instant) {
        self.not_before = Some(now + if self.moved > 0 { VISIT_AGAIN } else { IDLE_VISIT_AGAIN });
        self.pending = None;
        self.moves.clear();
        self.current = None;
    }
}

impl Bot<'_> {
    /// The stigmas and bundles in the cube, and those in the warehouse.
    fn storables(&self) -> (Vec<Item>, Vec<Item>) {
        let Some(brain) = self.brain.as_ref() else { return Default::default() };
        let data = brain.data();
        let w = &self.warehouse;
        let (wear, wear_stored) = self.stigmas_to_wear();
        let worn = self.worn_stigma_groups();
        let kind = |object_id: u32, item_id: u32, count: u64, wear: &HashSet<u32>, stored: bool| {
            let t = data.items.get(item_id)?;
            if super::stigma::gives_stigmas(data, item_id, 1) {
                return Some(if self.bundle_opens(object_id, item_id, count) { Kind::Opens } else { Kind::Shut });
            }
            if !t.is_stigma() {
                return None;
            }
            let has = t.stigma.as_ref().is_some_and(|s| s.groups.iter().any(|g| worn.contains(g)));
            Some(if wear.contains(&object_id) {
                Kind::Wear
            } else if stored && has {
                Kind::Spare
            } else {
                Kind::Later
            })
        };
        // (of the cube only what `stacks` keeps as a stigma: the rest is for sale)
        let mut cube: Vec<Item> = self
            .stacks()
            .iter()
            .filter(|s| s.why == Some("stigma") && !w.refused.contains(&s.item_id) && !w.stuck.contains(&s.object_id))
            .filter(|s| data.items.get(s.item_id).is_some_and(storable))
            .filter_map(|s| kind(s.object_id, s.item_id, s.count, &wear, false).map(|kind| Item { object_id: s.object_id, item_id: s.item_id, kind }))
            .collect();
        let mut stored: Vec<Item> = self
            .world
            .warehouse
            .iter()
            .filter(|(obj, _)| !w.stuck.contains(obj))
            .filter_map(|(&object_id, &(item_id, n))| kind(object_id, item_id, n, &wear_stored, true).map(|kind| Item { object_id, item_id, kind }))
            .collect();
        cube.sort_by_key(|i| i.object_id);
        stored.sort_by_key(|i| i.object_id);
        (cube, stored)
    }

    fn cube_room(&self) -> usize {
        if self.server_full() { 0 } else { self.free_slots() }
    }

    /// What a visit would do now, and whether a stigma to wear or bundles that open are among it.
    fn warehouse_moves(&self) -> (Vec<Move>, bool, bool) {
        let (cube, stored) = self.storables();
        let full = self.warehouse.full_until.is_some_and(|t| Instant::now() < t);
        let room = if full { 0 } else { self.world.warehouse_slots.saturating_sub(self.world.warehouse.len()) };
        let moves = plan(&cube, &stored, self.cube_room(), room);
        let out = |k: Kind| moves.iter().any(|m| !m.store && stored.iter().any(|i| i.object_id == m.object_id && i.kind == k));
        let (wear, opens) = (out(Kind::Wear), out(Kind::Opens));
        (moves, wear, opens)
    }

    /// The nearest warehouse keeper of our race on this map that we know no reason not to go to.
    fn nearest_keeper(&mut self) -> Option<Keeper> {
        let now = Instant::now();
        self.warehouse.failed.retain(|_, until| now < *until);
        let data = self.brain.as_ref()?.data();
        let race = if self.race == Race::Asmodian { QuestRace::Asmodians } else { QuestRace::Elyos };
        let (map, here) = (self.world.world_id, self.world.position);
        // (the ways to this map's merchants kill us: those to a keeper lead to the same places)
        let off = self.bags.trips_off(map, now);
        data.quests
            .spawns
            .iter()
            .filter(|(npc, _)| !self.warehouse.failed.contains_key(npc))
            .filter(|(npc, _)| data.quests.npc(**npc).is_some_and(|t| t.func_dialogs.contains(&(dialog_action::DEPOSIT_CHAR_WAREHOUSE as u32)) && t.serves(race)))
            .flat_map(|(&npc, spots)| spots.iter().filter(|s| s.map_id == map).map(move |s| Keeper { npc, spot: Position { x: s.x, y: s.y, z: s.z, heading: 0 } }))
            .filter(|k| !off || k.spot.distance(&here) <= NEAR)
            .min_by(|a, b| a.spot.distance(&here).total_cmp(&b.spot.distance(&here)))
    }

    /// The warehouse errand: plan a visit when it is wanted, and walk to the keeper. Returns true
    /// when it is busy with that.
    pub(super) fn warehouse_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let now = Instant::now();
        if self.warehouse.pending.is_some_and(|(_, since)| since.elapsed() > PLAN_FOR) {
            self.warehouse.pending = None;
            self.warehouse.not_before = Some(now + VISIT_AGAIN);
        }
        if self.warehouse.pending.is_none() {
            // (slots 0: the server hasn't told us about the warehouse)
            if self.world.warehouse_slots == 0 || self.warehouse.not_before.is_some_and(|t| now < t) {
                return Ok(false);
            }
            let (moves, to_wear, opens) = self.warehouse_moves();
            if moves.is_empty() {
                return Ok(false);
            }
            let Some(k) = self.nearest_keeper() else { return Ok(false) };
            let (distance, free) = (k.spot.distance(&self.world.position), self.cube_room());
            let with_sale = distance <= ERRAND_DETOUR && self.bags.just_sold(WITH_SALE);
            if !visit_wanted(&moves, to_wear, opens, free, distance <= NEAR, with_sale) {
                return Ok(false);
            }
            let on_quest = self.on_quest();
            if !self.jobs.ask(JobKind::Warehouse, now, Ask { on_quest, distance, must: false }) {
                return Ok(false);
            }
            let store = moves.iter().filter(|m| m.store).count();
            info!(npc = k.npc, store, take = moves.len() - store, free, distance = distance as i32, on_quest, with_sale, "going to the warehouse");
            self.warehouse.pending = Some((k, now));
        }
        let Some((k, _)) = self.warehouse.pending else { return Ok(false) };
        let visible = self.world.nearest_with_template(&[k.npc], 150.0, &|_| true).map(|n| (n.info.object_id, n.position));
        match visible {
            Some((object_id, at)) => self.move_to(s, at, 1.5, Goal::Warehouse { object_id })?,
            None => self.move_to(s, k.spot, 3.0, Goal::Warehouse { object_id: 0 })?,
        }
        if !self.on_the_way() {
            warn!(npc = k.npc, "warehouse out of reach");
            self.warehouse_failed();
            return Ok(false);
        }
        Ok(true)
    }

    /// The keeper can't be reached or doesn't answer.
    pub(super) fn warehouse_failed(&mut self) {
        if let Some((k, _)) = self.warehouse.pending.take() {
            self.warehouse.failed.insert(k.npc, Instant::now() + RETRY_KEEPER_AFTER);
        }
    }

    /// Before the death is handled (with `died_on_sale_trip`): not that way again for a while.
    pub(super) fn died_on_warehouse_trip(&mut self) {
        if let Some((k, _)) = self.warehouse.pending.take() {
            info!(npc = k.npc, map = self.world.world_id, "died on the way to the warehouse: not there for a while");
            self.warehouse.failed.insert(k.npc, Instant::now() + DEADLY_KEEPER_FOR);
        }
    }

    /// At the keeper: open its dialog (`object_id` 0: we only reached its spawn spot, look again).
    pub(super) fn arrive_at_warehouse(&mut self, s: &Session, object_id: u32) -> Result<State, ClientError> {
        let now = Instant::now();
        if object_id == 0 {
            if let Some((k, _)) = self.warehouse.pending {
                if self.world.nearest_with_template(&[k.npc], 30.0, &|_| true).is_none() {
                    warn!(npc = k.npc, "no warehouse keeper at its spawn spot");
                    self.warehouse_failed();
                }
            }
            return Ok(State::Idle { until: now + Duration::from_millis(300) });
        }
        s.send(cm::show_dialog(object_id))?;
        Ok(State::Storing { object_id, stage: StoreStage::Dialog, since: now })
    }

    /// The keeper's first page: ask for the warehouse; the next one is its window.
    pub(super) fn on_warehouse_page(&mut self, s: &Session, page_object: u32, page: u16) -> Result<(), ClientError> {
        let State::Storing { object_id, stage, .. } = self.state else { return Ok(()) };
        if page_object != object_id || page == 0 {
            return Ok(());
        }
        let next = match stage {
            StoreStage::Dialog => {
                s.send(cm::dialog_select(object_id, dialog_action::DEPOSIT_CHAR_WAREHOUSE, 0, page, 0))?;
                StoreStage::Open
            }
            StoreStage::Open => {
                // (what there is to do may have changed on the way)
                let (moves, ..) = self.warehouse_moves();
                self.warehouse.moves = moves.into();
                self.warehouse.current = None;
                self.warehouse.moved = 0;
                StoreStage::Moving
            }
            StoreStage::Moving => return Ok(()),
        };
        self.state = State::Storing { object_id, stage: next, since: Instant::now() };
        Ok(())
    }

    /// Refusals while an item moves.
    pub(super) fn on_warehouse_packet(&mut self, packet: &ServerPacket) {
        let ServerPacket::SystemMessage { msg_id, .. } = packet else { return };
        if matches!(self.state, State::Storing { .. }) && matches!(*msg_id, MSG_CANT_STORE | MSG_WAREHOUSE_FULL | MSG_CUBE_FULL) {
            info!(msg_id, item = ?self.warehouse.current.map(|(m, _)| m.item_id), stored = self.world.warehouse.len(), slots = self.world.warehouse_slots, "the warehouse refused");
            self.warehouse.on_refusal(*msg_id, Instant::now());
        }
    }

    /// At the open warehouse: the next item once the last one is over, and the timeouts.
    pub(super) fn warehouse_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        let State::Storing { object_id, stage, since } = self.state else { return Ok(()) };
        if stage != StoreStage::Moving {
            if since.elapsed() > ANSWER_TIMEOUT {
                warn!(?stage, npc = ?self.warehouse.pending.map(|(k, _)| k.npc), "the warehouse keeper didn't answer");
                self.warehouse_failed();
                return self.leave_warehouse(s, object_id);
            }
            return Ok(());
        }
        if let Some((m, sent)) = self.warehouse.current {
            let from = if m.store { &self.world.inventory } else { &self.world.warehouse };
            if !from.contains_key(&m.object_id) {
                self.warehouse.current = None;
                self.warehouse.moved += 1;
                if m.store {
                    self.bags.slot_freed();
                }
            } else if sent.elapsed() > MOVE_TIMEOUT {
                // (no message: not open to us any more, or we were moved off; the rest won't go either)
                warn!(item = m.item_id, store = m.store, "an item didn't move at the warehouse");
                self.warehouse.stuck.insert(m.object_id);
                self.warehouse.current = None;
                self.warehouse.moves.clear();
            } else {
                return Ok(());
            }
        }
        while let Some(m) = self.warehouse.moves.pop_front() {
            // (sold, opened or gone meanwhile)
            let (from, to) = if m.store { (CUBE, CHARACTER_WAREHOUSE) } else { (CHARACTER_WAREHOUSE, CUBE) };
            let there = if m.store { &self.world.inventory } else { &self.world.warehouse };
            if !there.contains_key(&m.object_id) {
                continue;
            }
            let name = self.template(m.item_id).map(|t| t.name.clone()).unwrap_or_default();
            info!(item = %name, store = m.store, free = self.free_slots(), stored = self.world.warehouse.len(), "moving an item at the warehouse");
            s.send(cm::move_item(m.object_id, from, to, ANY_SLOT))?;
            self.warehouse.current = Some((m, Instant::now()));
            return Ok(());
        }
        info!(moved = self.warehouse.moved, free = self.free_slots(), stored = self.world.warehouse.len(), slots = self.world.warehouse_slots, "warehouse visit over");
        self.warehouse.visited(Instant::now());
        self.leave_warehouse(s, object_id)
    }

    fn leave_warehouse(&mut self, s: &Session, object_id: u32) -> Result<(), ClientError> {
        s.send(cm::close_dialog(object_id))?;
        self.state = State::Idle { until: Instant::now() + Duration::from_millis(700) };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(first: u32, kinds: &[Kind]) -> Vec<Item> {
        kinds.iter().enumerate().map(|(i, &kind)| Item { object_id: first + i as u32, item_id: 1, kind }).collect()
    }

    fn ids(moves: &[Move], store: bool) -> Vec<u32> {
        moves.iter().filter(|m| m.store == store).map(|m| m.object_id).collect()
    }

    #[test]
    fn stores_what_is_for_later() {
        use Kind::*;
        let cube = items(1, &[Wear, Later, Opens, Shut]);
        assert_eq!(ids(&plan(&cube, &[], 3, 24), true), vec![2, 4]);
        // no slot to open the bundle into: it is stored too
        assert_eq!(ids(&plan(&cube, &[], 0, 24), true), vec![2, 3, 4]);
        // only as many as the warehouse has room for
        assert_eq!(ids(&plan(&cube, &[], 0, 1), true), vec![2]);
        assert!(plan(&cube, &[], 0, 0).is_empty());
    }

    #[test]
    fn takes_out_what_is_wanted_now() {
        use Kind::*;
        let stored = items(1, &[Later, Spare, Opens, Shut, Wear]);
        // the stigma to wear first; the bundle and the spare only with room to spare
        assert_eq!(ids(&plan(&[], &stored, 1, 0), false), vec![5]);
        assert!(plan(&[], &stored, 0, 0).is_empty());
        assert_eq!(ids(&plan(&[], &stored, LOW_FREE + 2, 0), false), vec![5, 2]);
        assert_eq!(ids(&plan(&[], &stored, NEAR_FREE + 2, 0), false), vec![5, 3, 2]);
        // a slot made by storing one is room for another
        let moves = plan(&items(10, &[Later]), &stored, 0, 5);
        assert_eq!((ids(&moves, true), ids(&moves, false)), (vec![10], vec![5]));
    }

    /// What was stored for lack of room doesn't come out before there is plenty of it.
    #[test]
    fn bundles_dont_go_back_and_forth() {
        let bundle = items(1, &[Kind::Opens]);
        assert_eq!(plan(&bundle, &[], 0, 24).len(), 1);
        for free in 0..=NEAR_FREE {
            assert!(plan(&[], &bundle, free, 24).is_empty(), "{free}");
        }
    }

    #[test]
    fn visits() {
        let store = |n: u32| (0..n).map(|i| Move { object_id: i, item_id: 1, store: true }).collect::<Vec<_>>();
        // a far keeper only with the cube nearly full and more than one stack
        assert!(!visit_wanted(&store(3), false, false, LOW_FREE + 1, false, false));
        assert!(!visit_wanted(&store(1), false, false, LOW_FREE, false, false));
        assert!(visit_wanted(&store(2), false, false, LOW_FREE, false, false));
        // one at hand earlier, one next to the merchant always
        assert!(visit_wanted(&store(1), false, false, NEAR_FREE, true, false));
        assert!(!visit_wanted(&store(1), false, false, NEAR_FREE + 1, true, false));
        assert!(visit_wanted(&store(1), false, false, 20, false, true));
        // a stigma to wear, bundles to open; not for spares alone
        let take = [Move { object_id: 1, item_id: 1, store: false }];
        assert!(visit_wanted(&take, true, false, 20, false, false) && visit_wanted(&take, false, true, 20, false, false));
        assert!(!visit_wanted(&take, false, false, 20, true, true));
    }

    /// Refusals end what can't work, and a visit that moved nothing isn't repeated for an hour.
    #[test]
    fn refusals_and_the_next_visit() {
        let now = Instant::now();
        let m = |object_id, store| Move { object_id, item_id: object_id + 100, store };
        let mut p = WarehousePlan { current: Some((m(1, true), now)), moves: VecDeque::from([m(2, true), m(3, false)]), ..Default::default() };
        p.on_refusal(MSG_CANT_STORE, now);
        assert!(p.refused.contains(&101) && p.current.is_none() && p.moves.len() == 2);
        // (not about one of ours any more)
        p.on_refusal(MSG_WAREHOUSE_FULL, now);
        assert!(p.full_until.is_none());
        p.current = p.moves.pop_front().map(|m| (m, now));
        p.on_refusal(MSG_WAREHOUSE_FULL, now);
        assert_eq!((p.full_until, p.moves.len()), (Some(now + FULL_FOR), 1));
        p.current = p.moves.pop_front().map(|m| (m, now));
        p.moves.push_back(m(4, false));
        p.on_refusal(MSG_CUBE_FULL, now);
        assert!(p.current.is_none() && p.moves.is_empty());
        p.visited(now);
        assert_eq!(p.not_before, Some(now + IDLE_VISIT_AGAIN));
        p.moved = 1;
        p.visited(now);
        assert_eq!(p.not_before, Some(now + VISIT_AGAIN));
    }

    /// Against the server data: both races have keepers in their city and on the maps they level on.
    #[test]
    fn keepers_of_both_races() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let on = |map: u32, race: QuestRace| {
            data.quests.spawns.iter().any(|(npc, spots)| {
                spots.iter().any(|s| s.map_id == map) && data.quests.npc(*npc).is_some_and(|t| t.func_dialogs.contains(&26) && t.serves(race))
            })
        };
        for map in [110010000, 210030000, 210020000, 210040000] {
            assert!(on(map, QuestRace::Elyos), "{map}");
        }
        for map in [120010000, 220030000, 220020000, 220040000] {
            assert!(on(map, QuestRace::Asmodians), "{map}");
        }
    }
}
