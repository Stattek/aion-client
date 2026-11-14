//! Bags: selling loot to merchants before the cube fills up, restocking potions while there, and
//! throwing away junk when no merchant is reachable.
//!
//! The cube holds 27 stacks (`StorageType.CUBE`, + 9 per expansion, which bots don't buy); every
//! item but kinah, what is worn and what goes to the special (quest) cube (`<inventory id>` 1/2)
//! takes one. When the server says the cube is full (STR_MSG_FULL_INVENTORY on a purchase) we
//! believe it over our count, and make room with less kept back: only what active quests need,
//! quest items, stigmas, gear upgrades and the potions we drink. Selling (retail): CM_SHOW_DIALOG → the merchant's
//! page → CM_DIALOG_SELECT SELL (3) → SM_SELL_ITEM → CM_BUY_ITEM action 1 with item object ids
//! (`TradeService.performSellToShop`: SELLABLE items only, at most 36 rows). Buying then: BUY (2)
//! → SM_TRADELIST → CM_BUY_ITEM action 13 with item ids. Discarding: CM_DELETE_ITEM (BREAKABLE
//! items only).
//!
//! Items for the broker (`market::broker_worthy`) are held back from the merchant, the
//! `BROKER_HOLD` most valuable ones, until a broker visit lists them.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_data::{is_magical_class, Buff, Consumable, QuestRace};
use aion_proto::game::cm::{self, dialog_action};
use aion_proto::game::opcodes::sm;
use aion_proto::game::sm::{quest_status, ServerPacket};
use aion_proto::game::types::{Position, Race};
use tracing::{debug, info, warn};

use super::market::broker_worthy;
use super::{Bot, Goal, State};

pub(super) const KINAH: u32 = 182_400_001;
const CUBE_SLOTS: usize = 27;
/// Go and sell with this few slots left, or with `NEAR_FREE` when a merchant is `NEAR` anyway.
pub(super) const LOW_FREE: usize = 4;
pub(super) const NEAR_FREE: usize = 12;
const NEAR: f32 = 40.0;
/// No merchant to sell to and this few slots left: throw away junk until `DISCARD_TO` are free.
const DISCARD_AT: usize = 2;
const DISCARD_TO: usize = 5;
/// Potions to carry of each kind (HP, and MP for casters); restock below `RESTOCK_BELOW`.
const POTIONS: u64 = 20;
const RESTOCK_BELOW: u64 = 10;
/// Stacks kept for the broker at most; past that the merchant gets them.
const BROKER_HOLD: usize = 6;
/// Kinah kept back from potion buying (travel, binding).
const KINAH_RESERVE: u64 = 1000;
const ANSWER_TIMEOUT: Duration = Duration::from_secs(6);
const RETRY_MERCHANT_AFTER: Duration = Duration::from_secs(10 * 60);
const PLAN_FOR: Duration = Duration::from_secs(10 * 60);
/// After a sale, passing a merchant isn't reason enough to sell again for this long (what is
/// left either isn't worth a slot or the server's sell limit holds it back).
const NEAR_AGAIN_AFTER: Duration = Duration::from_secs(10 * 60);
/// STR_MSG_FULL_INVENTORY (`TradeService.buyFromShop`: fewer free cube slots than the items need).
pub(super) const MSG_FULL_INVENTORY: u32 = 1300762;
/// After the server said the cube is full, it counts as full (and kept items are fewer) until a
/// sale or discard frees a slot, or this long.
const SERVER_FULL_FOR: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, Copy, PartialEq)]
struct Merchant {
    npc: u32,
    spot: Position,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SellStage {
    /// CM_SHOW_DIALOG sent, waiting for the merchant's page.
    Dialog,
    /// SELL pressed, waiting for SM_SELL_ITEM.
    List,
    /// CM_BUY_ITEM (sell) sent, waiting for the items to go.
    Sold,
    /// BUY pressed, waiting for SM_TRADELIST.
    BuyList,
    /// CM_BUY_ITEM (buy) sent, waiting for the potions.
    Bought,
}

#[derive(Debug, Default)]
pub(super) struct BagPlan {
    pending: Option<(Merchant, Instant)>,
    /// Merchants that didn't work: npc → when.
    failed: HashMap<u32, Instant>,
    /// Sales in a row that freed nothing.
    failed_sales: u32,
    /// Testing (`--sell-first`): sell at the nearest merchant right away.
    test: bool,
    /// What we are buying at the merchant (item id, count).
    buying: Vec<(u32, u64)>,
    last_sale: Option<Instant>,
    /// When the server last said the cube is full.
    server_full: Option<Instant>,
}

impl BagPlan {
    pub(super) fn new(test: bool) -> Self {
        Self { test, ..Default::default() }
    }
}

/// One stack in the cube, as the bag rules see it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Stack {
    pub(super) object_id: u32,
    pub(super) item_id: u32,
    pub(super) count: u64,
    pub(super) price: u64,
    sellable: bool,
    breakable: bool,
    keep: bool,
    /// Why it is kept.
    why: Option<&'static str>,
    /// Worth more on the broker than at the merchant.
    pub(super) broker: bool,
}

/// The broker stacks held for the next broker visit: the `BROKER_HOLD` most valuable.
fn held(stacks: &[Stack]) -> HashSet<u32> {
    let mut rows: Vec<&Stack> = stacks.iter().filter(|s| s.broker && !s.keep).collect();
    rows.sort_by_key(|s| std::cmp::Reverse(s.price * s.count));
    rows.into_iter().take(BROKER_HOLD).map(|s| s.object_id).collect()
}

/// Rows to sell: what isn't kept or held for the broker and the merchant takes, dearest first
/// (the server stops at 36).
fn to_sell(stacks: &[Stack], hold_for_broker: bool) -> Vec<(u32, u64)> {
    let hold = if hold_for_broker { held(stacks) } else { HashSet::new() };
    let mut rows: Vec<&Stack> = stacks.iter().filter(|s| !s.keep && s.sellable && s.price > 0 && !hold.contains(&s.object_id)).collect();
    rows.sort_by_key(|s| std::cmp::Reverse(s.price * s.count));
    rows.into_iter().take(36).map(|s| (s.object_id, s.count)).collect()
}

/// Stacks to throw away to get `need` slots back: what isn't kept and may be broken, cheapest
/// first, what is held for the broker last.
fn to_discard(stacks: &[Stack], need: usize) -> Vec<u32> {
    let hold = held(stacks);
    let mut rows: Vec<&Stack> = stacks.iter().filter(|s| !s.keep && s.breakable).collect();
    rows.sort_by_key(|s| (hold.contains(&s.object_id), s.price * s.count));
    rows.into_iter().take(need).map(|s| s.object_id).collect()
}

/// Buff scrolls worth keeping (and reading) for a class.
pub(super) fn buffs_for(magical: bool) -> &'static [Buff] {
    if magical {
        &[Buff::CastSpeed, Buff::MagicalAttack, Buff::Defence]
    } else {
        &[Buff::AttackSpeed, Buff::PhysicalAttack, Buff::Defence]
    }
}

/// How many to buy to get from `have` to `POTIONS`, with what we can spend at `price` each.
fn potions_to_buy(have: u64, price: u64, spend: u64) -> u64 {
    if have >= RESTOCK_BELOW || price == 0 {
        return 0;
    }
    (POTIONS - have).min(spend / price)
}

impl Bot<'_> {
    /// Stacks taking cube slots (not kinah, not worn, not in the special cube).
    pub(super) fn cube_stacks(&self) -> impl Iterator<Item = (u32, u32, u64)> + '_ {
        let items = self.brain.as_ref().map(|b| &b.data().items);
        self.world
            .inventory
            .iter()
            .filter(|(obj, (item, _))| *item != KINAH && !self.world.equipped.contains_key(obj))
            .filter(move |(_, (item, _))| !items.and_then(|d| d.get(*item)).is_some_and(|t| t.special_cube()))
            .map(|(o, (i, n))| (*o, *i, *n))
    }

    pub(super) fn free_slots(&self) -> usize {
        CUBE_SLOTS.saturating_sub(self.cube_stacks().count())
    }

    /// Items the active quests may still need: what they collect, hand out, use or drop.
    pub(super) fn quest_items(&self) -> HashSet<u32> {
        let Some(brain) = self.brain.as_ref() else { return HashSet::new() };
        let data = brain.data();
        self.world
            .quests
            .values()
            .filter(|q| matches!(q.status, quest_status::START | quest_status::REWARD))
            .filter_map(|q| data.quests.get(q.quest_id))
            .flat_map(|t| {
                t.collect.iter().map(|(i, _)| *i).chain(t.work_items.iter().copied()).chain(t.drops.iter().map(|d| d.item)).chain(t.script.use_items.iter().copied()).chain(t.script.get_items.iter().copied()).chain(t.script.equip_items.iter().copied())
            })
            // (and what those items are crafted from)
            .chain(self.craft_materials())
            .collect()
    }

    /// The server said the cube is full lately (and no slot was freed since).
    pub(super) fn server_full(&self) -> bool {
        self.bags.server_full.is_some_and(|t| t.elapsed() < SERVER_FULL_FOR)
    }

    /// STR_MSG_FULL_INVENTORY: the cube is full whatever we count.
    pub(super) fn on_cube_full(&mut self) {
        let stacks = self.stacks();
        let keep = stacks.iter().filter(|s| s.keep).count();
        let sellable = stacks.iter().filter(|s| !s.keep && s.sellable).count();
        let breakable = stacks.iter().filter(|s| !s.keep && s.breakable).count();
        let kept: Vec<(u32, &str)> = stacks.iter().filter_map(|s| s.why.map(|w| (s.item_id, w))).collect();
        warn!(our_free = self.free_slots(), stacks = stacks.len(), keep, sellable, breakable, ?kept, "the server says the cube is full");
        self.bags.server_full = Some(Instant::now());
        // a plan made on our count may wait for a merchant that is NEAR only; plan again
        self.bags.pending = None;
    }

    pub(super) fn stacks(&self) -> Vec<Stack> {
        let Some(brain) = self.brain.as_ref() else { return Vec::new() };
        let items = &brain.data().items;
        let quest = self.quest_items();
        let magical = is_magical_class(self.class_now());
        let buffs = buffs_for(magical);
        // cube full by the server's count: keep only what we can't do without
        let tight = self.server_full();
        self.cube_stacks()
            .map(|(object_id, item_id, count)| {
                let t = items.get(item_id);
                // quest items (182…, not sellable) never sell; the 182… monster junk (`junk_*`,
                // 3.5k of them) does; gear upgrades get worn soon; stigmas of our class (worn once
                // their level and a slot come), and what opens into them
                let why = if quest.contains(&item_id) {
                    Some("quest")
                } else if item_id / 1_000_000 == 182 && !t.is_some_and(|t| t.sellable()) {
                    Some("182")
                } else if t.is_some_and(|t| self.stigma_of_our_class(t) || super::stigma::gives_stigmas(brain.data(), t.id, 1)) {
                    Some("stigma")
                } else if t.is_none() {
                    (!tight).then_some("unknown")
                } else {
                    t.and_then(|t| match t.consumable() {
                        Some(Consumable::Buff(b)) => (!tight && buffs.contains(&b)).then_some("buff"),
                        Some(Consumable::Mp) if tight => magical.then_some("potion"),
                        Some(_) => Some("potion"),
                        None => self.gear_gain(t).is_some_and(|(_, new, current)| current.is_none_or(|c| new > c)).then_some("upgrade"),
                    })
                };
                let keep = why.is_some();
                let soul_bound = self.world.item_states.get(&object_id).is_some_and(|st| st.soul_bound);
                Stack {
                    object_id,
                    item_id,
                    count,
                    price: t.map_or(0, |t| t.price),
                    sellable: t.is_some_and(|t| t.sellable()),
                    breakable: t.is_some_and(|t| t.breakable()),
                    keep,
                    why,
                    broker: !keep && !soul_bound && !self.market.merchant_only(item_id) && t.is_some_and(|t| broker_worthy(t, buffs)),
                }
            })
            .collect()
    }

    /// Merchants of our race on this map that buy, not failed lately.
    fn merchants(&mut self) -> Vec<Merchant> {
        let Some(brain) = self.brain.as_ref() else { return Vec::new() };
        let data = brain.data();
        let race = if self.race == Race::Asmodian { QuestRace::Asmodians } else { QuestRace::Elyos };
        let map = self.world.world_id;
        let failed = &mut self.bags.failed;
        failed.retain(|_, t| t.elapsed() < RETRY_MERCHANT_AFTER);
        data.quests
            .spawns
            .iter()
            .filter(|(npc, _)| !failed.contains_key(npc) && data.quests.npc(**npc).is_some_and(|t| t.buys() && t.serves(race)))
            .flat_map(|(&npc, spots)| spots.iter().filter(|s| s.map_id == map).map(move |s| Merchant { npc, spot: Position { x: s.x, y: s.y, z: s.z, heading: 0 } }))
            .collect()
    }

    fn nearest_merchant(&mut self) -> Option<Merchant> {
        let here = self.world.position;
        self.merchants().into_iter().min_by(|a, b| a.spot.distance(&here).total_cmp(&b.spot.distance(&here)))
    }

    /// The bag errand: plan a sale when the cube fills, walk to the merchant, or throw junk away
    /// when no merchant helps. Returns true when it is busy with that.
    pub(super) fn bag_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let free = if self.server_full() { 0 } else { self.free_slots() };
        let test = std::mem::take(&mut self.bags.test);
        if self.bags.pending.is_some_and(|(_, since)| since.elapsed() > PLAN_FOR) {
            self.bags.pending = None;
        }
        if self.bags.pending.is_none() && (test || free <= NEAR_FREE) {
            let sell = self.stacks().iter().any(|s| !s.keep && s.sellable);
            if let Some(m) = self.nearest_merchant().filter(|_| sell || test) {
                let near = m.spot.distance(&self.world.position) <= NEAR && self.bags.last_sale.is_none_or(|t| t.elapsed() > NEAR_AGAIN_AFTER);
                if test || free <= LOW_FREE || near {
                    info!(npc = m.npc, free, distance = m.spot.distance(&self.world.position) as i32, test, "bags filling up: going to sell");
                    self.bags.pending = Some((m, Instant::now()));
                }
            }
        }
        if self.bags.pending.is_none() || self.bags.failed_sales >= 2 {
            if free <= DISCARD_AT {
                return self.discard(s, DISCARD_TO - free);
            }
            return Ok(false);
        }
        let Some((m, _)) = self.bags.pending else { return Ok(false) };
        let visible = self.world.nearest_with_template(&[m.npc], 150.0, &|_| true).map(|n| (n.info.object_id, n.position));
        match visible {
            Some((object_id, at)) => self.move_to(s, at, 1.5, Goal::Sell { object_id })?,
            None => self.move_to(s, m.spot, 3.0, Goal::Sell { object_id: 0 })?,
        }
        if !self.on_the_way() {
            warn!(npc = m.npc, "merchant out of reach");
            self.merchant_failed();
            return Ok(false);
        }
        Ok(true)
    }

    /// No merchant here, nothing it would take, or sales that free nothing (the server's daily
    /// sell limit): throw away the cheapest stacks we don't need.
    fn discard(&mut self, s: &Session, need: usize) -> Result<bool, ClientError> {
        let stacks = self.stacks();
        let rows = to_discard(&stacks, need);
        if rows.is_empty() {
            return Ok(false);
        }
        for object_id in &rows {
            let item = stacks.iter().find(|s| s.object_id == *object_id).map(|s| (s.item_id, s.count));
            info!(object_id, ?item, free = self.free_slots(), "cube full and no sale possible: throwing away");
            s.send(cm::delete_item(*object_id))?;
        }
        self.bags.failed_sales = 0;
        self.bags.server_full = None;
        self.state = State::Idle { until: Instant::now() + Duration::from_secs(1) };
        Ok(true)
    }

    pub(super) fn merchant_failed(&mut self) {
        if let Some((m, _)) = self.bags.pending.take() {
            self.bags.failed.insert(m.npc, Instant::now());
        }
    }

    /// At the merchant: open its dialog (`object_id` 0: we only reached its spawn spot, look again).
    pub(super) fn arrive_at_merchant(&mut self, s: &Session, object_id: u32) -> Result<State, ClientError> {
        let now = Instant::now();
        if object_id == 0 {
            if self.bags.pending.is_some_and(|(m, _)| self.world.nearest_with_template(&[m.npc], 30.0, &|_| true).is_none()) {
                warn!("no merchant at its spawn spot");
                self.merchant_failed();
            }
            return Ok(State::Idle { until: now + Duration::from_millis(300) });
        }
        s.send(cm::show_dialog(object_id))?;
        Ok(State::Selling { object_id, stage: SellStage::Dialog, since: now, free_before: self.free_slots(), kinah_before: self.world.item_count(KINAH) })
    }

    /// The merchant's first page: ask to sell.
    pub(super) fn on_merchant_page(&mut self, s: &Session, page_object: u32, page: u16) -> Result<(), ClientError> {
        if let State::Selling { object_id, stage, since, .. } = &mut self.state {
            if *stage == SellStage::Dialog && page_object == *object_id && page != 0 {
                s.send(cm::dialog_select(*object_id, dialog_action::SELL, 0, page, 0))?;
                *stage = SellStage::List;
                *since = Instant::now();
            }
        }
        Ok(())
    }

    /// SM_SELL_ITEM: sell; SM_TRADELIST: buy the potions planned.
    pub(super) fn on_bag_packet(&mut self, s: &Session, packet: &ServerPacket) -> Result<(), ClientError> {
        let ServerPacket::Other { index } = packet else { return Ok(()) };
        let State::Selling { object_id, stage, .. } = self.state else { return Ok(()) };
        match (*index, stage) {
            (sm::SELL_ITEM, SellStage::List) => {
                let rows = to_sell(&self.stacks(), !self.server_full());
                info!(stacks = rows.len(), free = self.free_slots(), kinah = self.world.item_count(KINAH), "selling");
                if !rows.is_empty() {
                    s.send(cm::sell_items(object_id, &rows))?;
                    self.stats.sold.fetch_add(rows.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                self.set_sell_stage(SellStage::Sold);
            }
            (sm::TRADELIST, SellStage::BuyList) => {
                let rows = std::mem::take(&mut self.bags.buying);
                if !rows.is_empty() {
                    info!(?rows, kinah = self.world.item_count(KINAH), "buying potions");
                    s.send(cm::buy_item(object_id, &rows))?;
                }
                self.set_sell_stage(SellStage::Bought);
            }
            _ => {}
        }
        Ok(())
    }

    fn set_sell_stage(&mut self, next: SellStage) {
        if let State::Selling { stage, since, .. } = &mut self.state {
            *stage = next;
            *since = Instant::now();
        }
    }

    /// Potions this merchant sells that we should buy now: (item id, count), the best of each
    /// kind usable at our level, within what we can spend.
    fn restock(&self, npc: u32) -> Vec<(u32, u64)> {
        let Some(brain) = self.brain.as_ref() else { return Vec::new() };
        let data = brain.data();
        let level = self.world.stats.level.min(255) as u8;
        let mut kinds = vec![Consumable::Hp];
        if is_magical_class(self.class_now()) {
            kinds.push(Consumable::Mp);
        }
        let mut spend = self.world.item_count(KINAH).saturating_sub(KINAH_RESERVE) / 2;
        let mut rows = Vec::new();
        for kind in kinds {
            let have: u64 = self.cube_stacks().filter(|(_, i, _)| data.items.get(*i).and_then(|t| t.consumable()) == Some(kind)).map(|(_, _, n)| n).sum();
            let best = data
                .quests
                .sold_by
                .iter()
                .filter(|(_, npcs)| npcs.contains(&npc))
                .filter_map(|(item, _)| data.items.get(*item))
                .filter(|t| t.consumable() == Some(kind) && t.level <= level.max(10))
                .max_by_key(|t| (t.level, std::cmp::Reverse(t.price)));
            if let Some(t) = best {
                let n = potions_to_buy(have, t.price, spend);
                if n > 0 {
                    rows.push((t.id, n));
                    spend -= n * t.price;
                }
            }
        }
        rows
    }

    /// Selling and buying timeouts and outcomes.
    pub(super) fn selling_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        let State::Selling { object_id, stage, since, free_before, kinah_before } = self.state else { return Ok(()) };
        match stage {
            SellStage::Dialog | SellStage::List if since.elapsed() > ANSWER_TIMEOUT => {
                warn!(?stage, "merchant didn't answer");
                self.end_sale(s, object_id, false)?;
            }
            SellStage::Sold => {
                // a sale has to free slots: kinah alone may be the sell limit selling one of a stack
                let sold = self.free_slots() > free_before;
                if sold || since.elapsed() > ANSWER_TIMEOUT {
                    self.bags.last_sale = Some(Instant::now());
                    info!(sold, free = self.free_slots(), kinah = self.world.item_count(KINAH), gained = self.world.item_count(KINAH).saturating_sub(kinah_before), "sale over");
                    if !sold {
                        self.bags.failed_sales += 1;
                    } else {
                        self.bags.failed_sales = 0;
                        self.bags.server_full = None;
                    }
                    let npc = self.bags.pending.map(|(m, _)| m.npc).unwrap_or(0);
                    let rows = self.restock(npc);
                    if rows.is_empty() {
                        self.end_sale(s, object_id, sold)?;
                    } else {
                        self.bags.buying = rows;
                        s.send(cm::dialog_select(object_id, dialog_action::BUY, 0, 0, 0))?;
                        self.set_sell_stage(SellStage::BuyList);
                    }
                }
            }
            SellStage::BuyList if since.elapsed() > ANSWER_TIMEOUT => {
                debug!("no trade list: not buying");
                self.end_sale(s, object_id, true)?;
            }
            SellStage::Bought if since.elapsed() > Duration::from_secs(2) => self.end_sale(s, object_id, true)?,
            _ => {}
        }
        Ok(())
    }

    fn end_sale(&mut self, s: &Session, object_id: u32, ok: bool) -> Result<(), ClientError> {
        s.send(cm::close_dialog(object_id))?;
        if ok {
            self.bags.pending = None;
        } else {
            self.merchant_failed();
        }
        self.state = State::Idle { until: Instant::now() + Duration::from_millis(700) };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(object_id: u32, price: u64, sellable: bool, breakable: bool, keep: bool) -> Stack {
        Stack { object_id, item_id: object_id, count: 1, price, sellable, breakable, keep, why: keep.then_some("test"), broker: false }
    }

    #[test]
    fn broker_stacks_held_up_to_the_cap() {
        // 8 broker stacks worth 100..800 and one plain one
        let mut stacks: Vec<Stack> = (1..=8).map(|i| Stack { broker: true, ..stack(i, i as u64 * 100, true, true, false) }).collect();
        stacks.push(stack(20, 50, true, true, false));
        // the 6 dearest broker stacks stay; the 2 cheapest go to the merchant with the plain one
        assert_eq!(to_sell(&stacks, true), vec![(2, 1), (1, 1), (20, 1)]);
        // the server says the cube is full: the merchant gets everything
        assert_eq!(to_sell(&stacks, false).len(), 9);
        // thrown away last
        assert_eq!(to_discard(&stacks, 4), vec![20, 1, 2, 3]);
    }

    #[test]
    fn what_goes() {
        let stacks = [
            stack(1, 100, true, true, false),
            stack(2, 900, true, true, false),
            // kept (quest item, gear upgrade, potion)
            stack(3, 5000, true, true, true),
            // the merchant won't take it
            stack(4, 50, false, true, false),
            // worthless
            stack(5, 0, true, true, false),
            stack(6, 10, false, false, false),
        ];
        assert_eq!(to_sell(&stacks, true), vec![(2, 1), (1, 1)]);
        // throw away the cheapest breakable ones that aren't kept
        assert_eq!(to_discard(&stacks, 2), vec![5, 4]);
        assert_eq!(to_discard(&stacks, 10), vec![5, 4, 1, 2]);
        let many: Vec<Stack> = (0..50).map(|i| stack(i, 10, true, true, false)).collect();
        assert_eq!(to_sell(&many, true).len(), 36);
    }

    #[test]
    fn potion_counts() {
        assert_eq!(potions_to_buy(0, 350, 100_000), 20);
        assert_eq!(potions_to_buy(4, 350, 100_000), 16);
        assert_eq!(potions_to_buy(12, 350, 100_000), 0);
        assert_eq!(potions_to_buy(0, 350, 1000), 2);
        assert_eq!(potions_to_buy(0, 350, 100), 0);
        assert_eq!(buffs_for(true)[0], Buff::CastSpeed);
    }
}
