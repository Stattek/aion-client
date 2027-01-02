//! Coin shops: gear bought with the coins quests and monsters hand out (Iron 186000001, Bronze
//! 186000002, Silver …003, Gold …004, Platinum …005, and their twins …006-…010, Mithril
//! …018/019), which sit in the special cube unused otherwise. GM-leveled bots in particular wear
//! their starting gear (2026-11-27: 553, level 43, took ~15 s per level-25 spirit; TODO 24).
//!
//! Server: an `npc_type="REWARD"` trade list (`npc_trade_list.xml`), prices in the item's
//! `<acquisition type="REWARD" item count>`; the dialog's BUY and CM_BUY_ITEM work as at a kinah
//! shop (`TradeService.buyFromShop`: the NPC's trade type sets the price). So the purchase is the
//! quest shopping flow (`Goal::Buy`, `State::Shopping`) with quest 0, and `gear_tick` puts the
//! piece on afterwards.
//!
//! Every `LOOK_EVERY`, out of other errands: of the coin shops on this map serving our race, the
//! item that improves its slot most (`gear_gain` / `worth_it`, the same measure as wearing and
//! rewards) among those the coins in the cube pay for. One that failed isn't tried again for
//! `REFUSED_FOR`.
//!
//! With nothing to buy on this map, an under-geared bot (`Bot::under_geared`) also looks at the
//! shops of the maps it can travel to: a trip there, a job like the purchase itself, and only
//! while no quest it could do now gives gear (`Brain::gear_quest_ready`). The user, 2026-12-23:
//! gear is earned in play, campaign and gear quests first, drops and shops after them. (In 76 min
//! on 2026-12-13 the 87 bots bought 7 pieces, all on the map they were on.)

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_proto::game::types::Position;
use tracing::{info, warn};

use super::gear::worth_it;
use super::jobs::{Ask, JobKind};
use super::{Bot, Goal};
use crate::quests::Location;

/// How often to look for something to buy with coins.
const LOOK_EVERY: Duration = Duration::from_secs(5 * 60);
/// While a purchase waits for the quest (`jobs`), looked at again this often.
const WAIT_LOOK: Duration = Duration::from_secs(30);
/// A purchase still not done after this long is given up.
const PENDING_FOR: Duration = Duration::from_secs(10 * 60);
/// An item whose purchase failed (or a shop out of reach) is left alone this long.
const REFUSED_FOR: Duration = Duration::from_secs(60 * 60);

/// One trip to a coin shop on another map per this long.
const TRIP_EVERY: Duration = Duration::from_secs(30 * 60);
/// Kinah a trip needs: the teleports there and back (3 531 the dearest seen, 2026-12-23) and some left.
const TRIP_KINAH: u64 = 10_000;
/// A trip that hasn't got us to the shop's map is given up after this long.
const TRIP_FOR: Duration = Duration::from_secs(20 * 60);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct CoinBuy {
    pub npc: u32,
    pub spot: Position,
    pub item: u32,
    /// (coin item, price)
    pub price: (u32, u32),
}

#[derive(Debug)]
pub(super) struct CoinPlan {
    next_look: Instant,
    pending: Option<(CoinBuy, Instant)>,
    refused: HashMap<u32, Instant>,
    /// On the way to another map's shop.
    trip: Option<CoinTrip>,
    last_trip: Option<Instant>,
    /// Shops we couldn't walk to: no trip to them for `REFUSED_FOR` (it would be made again for
    /// the next item they sell).
    unreachable: HashMap<u32, Instant>,
}

/// A trip to a map with a coin shop, for `item`.
#[derive(Debug, Clone, PartialEq)]
struct CoinTrip {
    item: u32,
    maps: Vec<u32>,
    since: Instant,
}

impl CoinPlan {
    /// A visit is planned, or a trip to a shop under way (`jobs`).
    pub(super) fn busy(&self) -> bool {
        self.pending.is_some() || self.trip.is_some()
    }

    pub(super) fn new() -> Self {
        // (not all at once after a mass login)
        Self { next_look: Instant::now() + Duration::from_secs(60), pending: None, refused: HashMap::new(), trip: None, last_trip: None, unreachable: HashMap::new() }
    }

    /// A trip belongs to the map it was planned on (`Bot::plans_map`).
    pub(super) fn drop_plan(&mut self) {
        self.pending = None;
    }

    /// The shopping for `item` is over (`got`: it arrived).
    pub(super) fn done(&mut self, item: u32, got: bool) {
        if self.pending.is_some_and(|(b, _)| b.item == item) {
            self.pending = None;
            if !got {
                self.refused.insert(item, Instant::now());
            }
        }
    }
}

/// What some coins would buy: the item, its price, what it scores and what it replaces.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Offer {
    item: u32,
    /// (coin item, price)
    price: (u32, u32),
    score: f32,
    current: Option<f32>,
}

/// The offers worth buying (`worth_it`), best first: the biggest gain, then the cheapest.
fn ranked(mut offers: Vec<Offer>) -> Vec<Offer> {
    let gain = |o: &Offer| o.score - o.current.unwrap_or(0.0);
    offers.retain(|o| worth_it(o.score, o.current));
    offers.sort_by(|a, b| gain(b).total_cmp(&gain(a)).then(a.price.1.cmp(&b.price.1)));
    offers
}

impl Bot<'_> {
    /// Gear the coins in the cube pay for and that is worth it, best first, wherever it is sold.
    fn coin_offers(&mut self) -> Vec<Offer> {
        self.coins.refused.retain(|_, t| t.elapsed() < REFUSED_FOR);
        let Some(brain) = self.brain.as_ref() else { return Vec::new() };
        let data = brain.data();
        // (a price paid in something a quest of ours still wants is no price we pay)
        let quest_items = self.quest_items();
        let offers = data
            .quests
            .coin_sold_by
            .keys()
            .filter(|item| !self.coins.refused.contains_key(item))
            .filter_map(|&item| {
                let t = data.items.get(item)?;
                let (coin, count) = t.coin_price?;
                if self.world.item_count(coin) < count as u64 || quest_items.contains(&coin) {
                    return None;
                }
                // (no weapon that only stands in for our kind)
                let (_, score, current) = self.gear_gain(t).filter(|_| !self.stands_in(t))?;
                Some(Offer { item, price: (coin, count), score, current })
            })
            .collect();
        ranked(offers)
    }

    /// The best of `offers` sold on this map, at its nearest shop.
    fn coin_buy(&self, offers: &[Offer]) -> Option<CoinBuy> {
        let data = self.brain.as_ref()?.data();
        let (race, map, here) = (self.quest_race(), self.world.world_id, self.world.position);
        offers.iter().find_map(|o| {
            data.quests
                .coin_sold_by
                .get(&o.item)?
                .iter()
                .filter(|n| data.quests.npc(**n).is_none_or(|t| t.serves(race)))
                .flat_map(|&npc| data.quests.spots(npc, map).map(move |s| (npc, Position { x: s.x, y: s.y, z: s.z, heading: 0 })))
                .min_by(|a, b| a.1.distance(&here).total_cmp(&b.1.distance(&here)))
                .map(|(npc, spot)| CoinBuy { npc, spot, item: o.item, price: o.price })
        })
    }

    /// The best of `offers` sold on a map we can travel to, and the maps that sell it.
    fn coin_trip(&mut self, offers: &[Offer]) -> Option<(u32, Vec<u32>)> {
        self.coins.unreachable.retain(|_, t| t.elapsed() < REFUSED_FOR);
        let brain = self.brain.as_ref()?;
        let data = brain.data();
        let race = self.quest_race();
        // (many items share their shops: each set of maps is searched once)
        let mut no_way: Vec<Vec<u32>> = Vec::new();
        for o in offers {
            let Some(shops) = data.quests.coin_sold_by.get(&o.item) else { continue };
            let mut maps: Vec<u32> = shops
                .iter()
                .filter(|n| !self.coins.unreachable.contains_key(n) && data.quests.npc(**n).is_none_or(|t| t.serves(race)))
                .filter_map(|n| data.quests.spawns.get(n))
                .flatten()
                .map(|s| s.map_id)
                .collect();
            maps.sort_unstable();
            maps.dedup();
            if maps.is_empty() || no_way.contains(&maps) {
                continue;
            }
            if brain.route_errand(&self.world, &maps).is_some() {
                return Some((o.item, maps));
            }
            no_way.push(maps);
        }
        None
    }

    /// Whether a trip to another map's coin shop may be thought of now (see the module doc).
    fn coin_trip_due(&self) -> bool {
        self.coins.last_trip.is_none_or(|t| t.elapsed() >= TRIP_EVERY)
            && self.world.item_count(super::bags::KINAH) >= TRIP_KINAH
            && self.under_geared()
            && self.brain.as_ref().is_some_and(|b| !b.gear_quest_ready())
    }

    fn plan_coin_buy(&mut self, b: CoinBuy, now: Instant) {
        let name = self.template(b.item).map(|t| t.name.clone()).unwrap_or_default();
        info!(item = b.item, name, npc = b.npc, coin = b.price.0, price = b.price.1, have = self.world.item_count(b.price.0),
            distance = b.spot.distance(&self.world.position) as i32, "buying gear with coins");
        self.coins.pending = Some((b, now));
    }

    /// On a trip: the next teleporter or portal towards the shop's map; there, the purchase is
    /// planned (the job is granted already). Returns true when busy with the way.
    fn coin_trip_step(&mut self, s: &Session, trip: CoinTrip, now: Instant) -> Result<bool, ClientError> {
        if trip.maps.contains(&self.world.world_id) {
            self.coins.trip = None;
            // (what is best may have changed on the way, or be sold here too)
            let offers = self.coin_offers();
            match self.coin_buy(&offers) {
                Some(b) => self.plan_coin_buy(b, now),
                None => info!(item = trip.item, map = self.world.world_id, "at the coin shop's map, but nothing to buy any more"),
            }
            return Ok(false);
        }
        let Some(brain) = self.brain.take() else { return Ok(false) };
        let r = match brain.route_errand(&self.world, &trip.maps) {
            _ if now.duration_since(trip.since) > TRIP_FOR => {
                info!(item = trip.item, map = self.world.world_id, "the trip to the coin shop took too long: giving it up");
                Ok(false)
            }
            Some((npc, hop)) => {
                info!(item = trip.item, ?hop, map = self.world.world_id, "travelling to a coin shop");
                let r = self.go(s, &brain, 0, npc, Location::Travel { npc, hop }, |object_id| (Goal::Hop { object_id, hop, quest: 0 }, 1.5));
                if matches!(r, Ok(false)) {
                    warn!(npc, "can't get to the teleporter or portal on the way to a coin shop");
                }
                r
            }
            None => {
                info!(item = trip.item, map = self.world.world_id, "no coin shop's map in reach any more");
                Ok(false)
            }
        };
        self.brain = Some(brain);
        if matches!(r, Ok(false)) {
            self.coins.trip = None;
            self.coins.refused.insert(trip.item, now);
        }
        r
    }

    /// The coin errand: look for gear the coins buy, walk to the shop, buy it (the shopping flow).
    /// Returns true when it is busy with that.
    pub(super) fn coin_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let now = Instant::now();
        if self.coins.pending.is_some_and(|(_, since)| now.duration_since(since) > PENDING_FOR) {
            if let Some((b, _)) = self.coins.pending.take() {
                warn!(item = b.item, npc = b.npc, "coin purchase took too long: given up");
                self.coins.refused.insert(b.item, now);
            }
        }
        if self.coins.pending.is_none() && self.coins.trip.is_none() && now >= self.coins.next_look {
            self.coins.next_look = now + LOOK_EVERY;
            let offers = self.coin_offers();
            let on_quest = self.on_quest();
            // a job (`jobs`): after the quest; while it waits, look again soon so the wait counts
            if let Some(b) = self.coin_buy(&offers) {
                let distance = b.spot.distance(&self.world.position);
                if self.jobs.ask(JobKind::CoinShop, now, Ask { on_quest, distance, must: false }) {
                    self.plan_coin_buy(b, now);
                } else {
                    self.coins.next_look = now + WAIT_LOOK;
                }
            } else if let Some((item, maps)) = self.coin_trip_due().then(|| self.coin_trip(&offers)).flatten() {
                if self.jobs.ask(JobKind::CoinShop, now, Ask { on_quest, distance: f32::MAX, must: false }) {
                    let name = self.template(item).map(|t| t.name.clone()).unwrap_or_default();
                    info!(item, name, ?maps, map = self.world.world_id, "nothing to buy with coins here: to a coin shop on another map");
                    self.coins.last_trip = Some(now);
                    self.coins.trip = Some(CoinTrip { item, maps, since: now });
                } else {
                    self.coins.next_look = now + WAIT_LOOK;
                }
            }
        }
        if let Some(trip) = self.coins.trip.clone() {
            if self.coin_trip_step(s, trip, now)? {
                return Ok(true);
            }
        }
        let Some((b, _)) = self.coins.pending else { return Ok(false) };
        let visible = self.world.nearest_with_template(&[b.npc], 150.0, &|_| true).map(|n| (n.info.object_id, n.position));
        match visible {
            Some((object_id, at)) => self.move_to(s, at, 1.5, Goal::Buy { object_id, quest: 0, item: b.item, count: 1 })?,
            None => self.move_to(s, b.spot, 3.0, Goal::Reach { quest: 0, npc: Some(b.npc) })?,
        }
        if !self.on_the_way() {
            warn!(npc = b.npc, item = b.item, "coin shop out of reach");
            self.coins.pending = None;
            self.coins.refused.insert(b.item, now);
            self.coins.unreachable.insert(b.npc, now);
            return Ok(false);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(item: u32, price: u32, score: f32, current: Option<f32>) -> Offer {
        Offer { item, price: (186000002, price), score, current }
    }

    fn items(offers: Vec<Offer>) -> Vec<u32> {
        ranked(offers).iter().map(|o| o.item).collect()
    }

    #[test]
    fn biggest_gain_then_cheapest() {
        // 2 gains 30, 3 gains 30 for less, 4 gains too little to be worth a swap
        assert_eq!(items(vec![offer(2, 50, 130.0, Some(100.0)), offer(3, 20, 80.0, Some(50.0)), offer(4, 1, 100.5, Some(100.0))]), [3, 2]);
        // an empty slot counts as 0
        assert_eq!(items(vec![offer(6, 10, 60.0, Some(30.0)), offer(5, 10, 40.0, None)]), [5, 6]);
        assert!(items(vec![offer(4, 1, 100.5, Some(100.0))]).is_empty());
    }

    /// The job lasts through the trip and the purchase after it (`release_jobs`).
    #[test]
    fn busy_on_a_trip() {
        let mut plan = CoinPlan::new();
        assert!(!plan.busy());
        plan.trip = Some(CoinTrip { item: 1, maps: vec![110010000], since: Instant::now() });
        assert!(plan.busy());
        plan.trip = None;
        plan.pending = Some((CoinBuy { npc: 1, spot: Position::default(), item: 1, price: (186000002, 5) }, Instant::now()));
        assert!(plan.busy());
        plan.done(1, false);
        assert!(!plan.busy() && plan.refused.contains_key(&1));
    }
}
