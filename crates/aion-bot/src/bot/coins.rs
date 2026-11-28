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

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_data::QuestRace;
use aion_proto::game::types::{Position, Race};
use tracing::{info, warn};

use super::gear::worth_it;
use super::jobs::{Ask, JobKind};
use super::{Bot, Goal};

/// How often to look for something to buy with coins.
const LOOK_EVERY: Duration = Duration::from_secs(5 * 60);
/// While a purchase waits for the quest (`jobs`), looked at again this often.
const WAIT_LOOK: Duration = Duration::from_secs(30);
/// A purchase still not done after this long is given up.
const PENDING_FOR: Duration = Duration::from_secs(10 * 60);
/// An item whose purchase failed (or a shop out of reach) is left alone this long.
const REFUSED_FOR: Duration = Duration::from_secs(60 * 60);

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
}

impl CoinPlan {
    /// A visit is planned (`jobs`).
    pub(super) fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn new() -> Self {
        // (not all at once after a mass login)
        Self { next_look: Instant::now() + Duration::from_secs(60), pending: None, refused: HashMap::new() }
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

/// The best of `candidates` `(buy, score now, score of what it replaces)`: the biggest gain, then
/// the cheapest.
fn best_buy(candidates: impl Iterator<Item = (CoinBuy, f32, Option<f32>)>) -> Option<CoinBuy> {
    candidates
        .filter(|(_, new, current)| worth_it(*new, *current))
        .max_by(|a, b| (a.1 - a.2.unwrap_or(0.0)).total_cmp(&(b.1 - b.2.unwrap_or(0.0))).then(b.0.price.1.cmp(&a.0.price.1)))
        .map(|(b, _, _)| b)
}

impl Bot<'_> {
    /// What the coins in the cube buy best on this map, if anything is worth it.
    fn coin_buy(&mut self) -> Option<CoinBuy> {
        let brain = self.brain.as_ref()?;
        let data = brain.data();
        let race = if self.race == Race::Asmodian { QuestRace::Asmodians } else { QuestRace::Elyos };
        let map = self.world.world_id;
        let here = self.world.position;
        let refused = &mut self.coins.refused;
        refused.retain(|_, t| t.elapsed() < REFUSED_FOR);
        let refused = refused.clone();
        // (a price paid in something a quest of ours still wants is no price we pay)
        let quest_items = self.quest_items();
        let mut candidates = Vec::new();
        for (&item, npcs) in &data.quests.coin_sold_by {
            if refused.contains_key(&item) {
                continue;
            }
            let Some(t) = data.items.get(item) else { continue };
            let Some((coin, count)) = t.coin_price else { continue };
            if self.world.item_count(coin) < count as u64 || quest_items.contains(&coin) {
                continue;
            }
            let Some((_, new, current)) = self.gear_gain(t) else { continue };
            let shop = npcs
                .iter()
                .filter(|n| data.quests.npc(**n).is_none_or(|t| t.serves(race)))
                .flat_map(|&npc| data.quests.spots(npc, map).map(move |s| (npc, Position { x: s.x, y: s.y, z: s.z, heading: 0 })))
                .min_by(|a, b| a.1.distance(&here).total_cmp(&b.1.distance(&here)));
            if let Some((npc, spot)) = shop {
                candidates.push((CoinBuy { npc, spot, item, price: (coin, count) }, new, current));
            }
        }
        best_buy(candidates.into_iter())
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
        if self.coins.pending.is_none() && now >= self.coins.next_look {
            self.coins.next_look = now + LOOK_EVERY;
            // a job (`jobs`): after the quest; while it waits, look again soon so the wait counts
            let wanted = self.coin_buy();
            let distance = wanted.map_or(0.0, |b| b.spot.distance(&self.world.position));
            let on_quest = self.on_quest();
            if wanted.is_some() && !self.jobs.ask(JobKind::CoinShop, now, Ask { on_quest, distance, must: false }) {
                self.coins.next_look = now + WAIT_LOOK;
            } else if let Some(b) = wanted {
                let name = self.brain.as_ref().and_then(|br| br.data().items.get(b.item)).map(|t| t.name.clone()).unwrap_or_default();
                info!(item = b.item, name, npc = b.npc, coin = b.price.0, price = b.price.1, have = self.world.item_count(b.price.0),
                    distance = b.spot.distance(&self.world.position) as i32, "buying gear with coins");
                self.coins.pending = Some((b, now));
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
            return Ok(false);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buy(item: u32, price: u32) -> CoinBuy {
        CoinBuy { npc: 1, spot: Position::default(), item, price: (186000002, price) }
    }

    #[test]
    fn biggest_gain_then_cheapest() {
        // 2 gains 30, 3 gains 30 for less, 4 gains too little to be worth a swap
        let c = [(buy(2, 50), 130.0, Some(100.0)), (buy(3, 20), 80.0, Some(50.0)), (buy(4, 1), 100.5, Some(100.0))];
        assert_eq!(best_buy(c.into_iter()).map(|b| b.item), Some(3));
        // an empty slot counts as 0
        let c = [(buy(5, 10), 40.0, None), (buy(6, 10), 60.0, Some(30.0))];
        assert_eq!(best_buy(c.into_iter()).map(|b| b.item), Some(5));
        assert_eq!(best_buy([(buy(4, 1), 100.5, Some(100.0))].into_iter()), None);
    }
}
