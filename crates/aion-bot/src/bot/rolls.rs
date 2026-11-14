//! Group loot rolls: answering the server's roll and bid offers.
//!
//! Server (`DropService.canDistribute`, `DropDistributionService`): a group's default loot rules
//! (`LootGroupRules()`) are round robin with a roll for every RARE or better item. When a member
//! loots such an item (CM_LOOT_ITEM) with more than one member in range of the kill, everyone in
//! range gets SM_GROUP_LOOT with player 0 and has 17 s (a bid: 32 s) to answer with CM_GROUP_LOOT;
//! silence counts as a pass when the time is up, so one silent member holds every drop up for
//! 17 s. The server rolls the dice (1 to 100, more for big alliances), reports each answer, and
//! ends with an SM_GROUP_LOOT naming the winner, who gets the item at once. With the winner's
//! cube full the item stays on the corpse for them alone (`STR_MSG_DICE_INVEN_ERROR`); with
//! everyone passing it is free for all on the corpse. Items looted while a roll runs are queued
//! and rolled one after another.
//!
//! The bots: with room in the cube they roll on what they want (a gear upgrade, a stigma of
//! their class, an item of an active quest) and, among bots, on everything else too (it sells).
//! In a party a player leads `--player-loot` decides: `pass` (the default) passes every roll so
//! the players get the loot, `wanted` rolls only on what the bot wants, `roll` on everything.
//! Bids are passed.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_proto::game::cm;
use aion_proto::game::sm::GroupLoot;
use rand::Rng;
use tracing::{debug, info};

use super::gear::worth_it;
use super::Bot;
use crate::stats::Stats;
use crate::PlayerLoot;

/// `SM_GROUP_LOOT.mode`.
const MODE_ROLL: u8 = 2;
/// `STR_MSG_DICE_INVEN_ERROR`: we won a roll with the cube full; the item waits on the corpse.
pub(super) const MSG_WON_CUBE_FULL: u32 = 1390182;
/// A won item left on a corpse is fetched when the cube has room again within this long
/// (corpses decay).
const FETCH_WITHIN: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Default)]
pub(super) struct RollPlan {
    /// `--player-loot`.
    player_loot: PlayerLoot,
    /// Offers to answer, and when (people take a moment).
    pending: VecDeque<(GroupLoot, Instant)>,
    /// The corpse of the roll we won last, for `MSG_WON_CUBE_FULL`.
    last_won: Option<u32>,
    /// Corpses holding an item we won but had no room for, since.
    waiting: Vec<(u32, Instant)>,
}

impl RollPlan {
    pub(super) fn new(player_loot: PlayerLoot) -> Self {
        Self { player_loot, ..Default::default() }
    }
}

/// Whether to roll: only on rolls (bids cost kinah), only with room for the item, and in a
/// player's party (`player`: its `--player-loot` rule) only as that says.
fn roll_decision(mode: u8, wanted: bool, room: bool, player: Option<PlayerLoot>) -> bool {
    let allowed = match player {
        None | Some(PlayerLoot::Roll) => true,
        Some(PlayerLoot::Wanted) => wanted,
        Some(PlayerLoot::Pass) => false,
    };
    mode == MODE_ROLL && room && allowed
}

impl Bot<'_> {
    /// An item we have a use for ourselves.
    fn wants_item(&self, item_id: u32) -> bool {
        let Some(t) = self.template(item_id) else { return false };
        self.gear_gain(t).is_some_and(|(_, new, current)| worth_it(new, current)) || self.stigma_of_our_class(t) || self.quest_items().contains(&item_id)
    }

    /// SM_GROUP_LOOT opened a roll or bid.
    pub(super) fn on_roll_offered(&mut self, offer: GroupLoot) {
        let due = Instant::now() + Duration::from_millis(rand::thread_rng().gen_range(1000..3000));
        self.rolls.pending.push_back((offer, due));
    }

    /// A roll or bid ended.
    pub(super) fn on_roll_ended(&mut self, corpse: u32, item_id: u32, won: bool, passed: bool) {
        if won {
            info!(item = item_id, corpse, "won the roll");
            Stats::inc(&self.stats.rolls_won);
            self.rolls.last_won = Some(corpse);
        } else {
            debug!(item = item_id, corpse, everyone_passed = passed, "roll over");
        }
    }

    /// `MSG_WON_CUBE_FULL`: the item we just won stays on its corpse until we have room.
    pub(super) fn on_won_cube_full(&mut self) {
        self.on_cube_full();
        if let Some(corpse) = self.rolls.last_won.take() {
            self.rolls.waiting.push((corpse, Instant::now()));
        }
    }

    /// Every step: answers the offers that are due, and goes back for won items once the cube
    /// has room.
    pub(super) fn roll_step(&mut self, s: &Session) -> Result<(), ClientError> {
        let now = Instant::now();
        while self.rolls.pending.front().is_some_and(|(_, due)| now >= *due) {
            let Some((offer, _)) = self.rolls.pending.pop_front() else { break };
            let wanted = self.wants_item(offer.item_id);
            let room = self.free_slots() > 0 && !self.server_full();
            let player = self.player_led().then_some(self.rolls.player_loot);
            let roll = roll_decision(offer.mode, wanted, room, player);
            debug!(item = offer.item_id, corpse = offer.corpse, mode = offer.mode, wanted, room, player_party = ?player, roll, "roll offered");
            s.send(cm::group_loot(&offer, roll, 0))?;
            if roll {
                Stats::inc(&self.stats.rolls);
            }
        }
        if !self.rolls.waiting.is_empty() {
            self.rolls.waiting.retain(|(_, since)| since.elapsed() < FETCH_WITHIN);
            if self.free_slots() > 0 && !self.server_full() {
                for (corpse, _) in std::mem::take(&mut self.rolls.waiting) {
                    // the loot step skips corpses it has been to: this one has our item
                    self.blacklist.remove(&corpse);
                    self.world.loot_taken.retain(|c| *c != corpse);
                    if let Some(npc) = self.world.npcs.get_mut(&corpse) {
                        debug!(corpse, "room again: back for the item we won");
                        npc.lootable = true;
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn when_to_roll() {
        // among bots: everything, with room
        assert!(roll_decision(2, false, true, None));
        assert!(roll_decision(2, true, true, None));
        assert!(!roll_decision(2, true, false, None), "no room: the item would stay on the corpse");
        // a player's party: everything is passed by default, even what we want
        assert!(!roll_decision(2, false, true, Some(PlayerLoot::Pass)));
        assert!(!roll_decision(2, true, true, Some(PlayerLoot::Pass)));
        // `wanted`: only what we want
        assert!(!roll_decision(2, false, true, Some(PlayerLoot::Wanted)));
        assert!(roll_decision(2, true, true, Some(PlayerLoot::Wanted)));
        // `roll`: as among bots
        assert!(roll_decision(2, false, true, Some(PlayerLoot::Roll)));
        assert!(!roll_decision(2, false, false, Some(PlayerLoot::Roll)));
        // bids are passed
        assert!(!roll_decision(3, true, true, None));
    }
}
