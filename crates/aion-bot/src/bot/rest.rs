//! Resting by sitting down.
//!
//! The server regenerates HP and MP eight times as fast for a sitting character
//! (`PlayerGameStats.getHpRegenRate`: `CreatureState.RESTING`), which is how players rest between
//! fights. Sitting is CM_EMOTION SIT (2); only STAND (3) ends it: the server doesn't stand a
//! character up when it walks, and a resting one can't attack (`Creature.canAttack`). So the
//! bot stands up before anything else it does: `stand_up` at the head of every walk, fight and
//! cast, and `choose_next` stands it up when the turn it chose wasn't a rest.
//!
//! Who sits: a bot resting after a fight (`rest_wanted`: below half its HP, a caster low on
//! mana; then until nearly full, which sitting makes quick), and a party waiting for a pull
//! (`pulls`), and an idle bot whose leader, a player, sits (`rest_with_leader`: as long as they
//! do, whatever its HP). Never in the air, and never while something attacks us.

use std::time::Instant;

use aion_client::{ClientError, Session};
use aion_proto::game::cm::{self, emotion_type};
use tracing::debug;

use super::{Bot, ATTACKED_FRESH};
use crate::coord::BotName;

/// Standing: rest below this much HP (%).
const REST_BELOW_HP: u32 = 50;
/// … casters below this much mana (%).
const REST_BELOW_MP: u32 = 30;
/// Sitting: stay down until this much HP and (casters) mana (%).
const RESTED_HP: u32 = 85;
const RESTED_MP: u32 = 70;

#[derive(Debug, Default)]
pub(super) struct RestPlan {
    /// We sat down (SIT sent, no STAND since), when.
    sitting: Option<Instant>,
    /// We sit only because the player leading us does: up when they get up.
    with_leader: bool,
    /// This turn asked to stay seated.
    keep: bool,
}

/// Whether to rest now: `sitting` already (then until rested) or not (then only when low).
/// `caster`: mana matters to this bot.
pub(super) fn rest_wanted(sitting: bool, hp: u32, mp: u32, caster: bool) -> bool {
    if sitting {
        hp < RESTED_HP || (caster && mp < RESTED_MP)
    } else {
        hp < REST_BELOW_HP || (caster && mp < REST_BELOW_MP)
    }
}

impl RestPlan {
    pub(super) fn sitting(&self) -> bool {
        self.sitting.is_some()
    }

    /// Sitting for our own HP or mana (or a pull), not just along with the leader.
    fn for_ourselves(&self) -> bool {
        self.sitting() && !self.with_leader
    }

    /// STAND went out.
    pub(super) fn stood_up(&mut self) {
        self.sitting = None;
    }
}

impl Bot<'_> {
    pub(super) fn sitting(&self) -> bool {
        self.rest.sitting()
    }

    /// Sitting for our own sake: not to be got up for buffs and the like (`RestPlan::with_leader`).
    pub(super) fn resting_for_ourselves(&self) -> bool {
        self.rest.for_ourselves()
    }

    /// Nothing to do in a player's party: sits while the player leading it does.
    pub(super) fn rest_with_leader(&mut self, s: &Session) -> Result<(), ClientError> {
        let leader = self.world.group.as_ref().filter(|_| self.player_led()).and_then(|g| self.world.friends.get(&g.leader));
        let Some(name) = leader.filter(|f| f.resting).map(|f| f.name.clone()) else { return Ok(()) };
        if !self.sitting() {
            debug!(leader = %BotName(&name), "the leader rests: so do we");
        }
        self.sit_down(s)?;
        self.rest.with_leader = self.sitting();
        Ok(())
    }

    /// Hit lately, or losing HP all the same (506 sat down twice while it went from 27 to 10 %
    /// HP and died, 2026-11-22: hits that name no attacker we know).
    fn attacked_now(&self) -> bool {
        self.world.attacked_by.is_some_and(|(_, at)| at.elapsed() < ATTACKED_FRESH) || self.world.damaged_within(ATTACKED_FRESH)
    }

    /// Sits down (once), and keeps the seat through this turn.
    pub(super) fn sit_down(&mut self, s: &Session) -> Result<(), ClientError> {
        if self.world.flying || self.world.dead || self.attacked_now() {
            return Ok(());
        }
        self.rest.keep = true;
        self.rest.with_leader = false;
        if self.rest.sitting.is_none() {
            debug!(hp = self.world.hp_percent(), mp = self.world.stats.mp, "sitting down to rest");
            s.send(cm::emotion(emotion_type::SIT))?;
            self.rest.sitting = Some(Instant::now());
            crate::stats::Stats::inc(&self.stats.rests);
        }
        Ok(())
    }

    /// Stands up if we sit: before walking, fighting or casting.
    pub(super) fn stand_up(&mut self, s: &Session) -> Result<(), ClientError> {
        if self.rest.sitting.take().is_some() {
            s.send(cm::emotion(emotion_type::STAND))?;
        }
        Ok(())
    }

    /// Every step: the server may have stood us up (death, an effect), and a hit means up.
    pub(super) fn rest_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        let Some(since) = self.rest.sitting else { return Ok(()) };
        if self.world.dead {
            self.rest.sitting = None;
        } else if self.attacked_now() || (!self.world.resting && since.elapsed().as_secs() >= 3) {
            // (no SIT echo, or the server stood us up: a STAND too many does no harm, one too
            // few leaves us unable to attack)
            self.stand_up(s)?;
        }
        Ok(())
    }

    /// A turn begins: nobody asked to stay seated yet.
    pub(super) fn rest_turn(&mut self) {
        self.rest.keep = false;
    }

    /// A turn ended: up, unless it was a rest.
    pub(super) fn rest_turn_end(&mut self, s: &Session) -> Result<(), ClientError> {
        if !self.rest.keep {
            self.stand_up(s)?;
        }
        Ok(())
    }

    /// Mana matters to this bot: it fights with spells.
    pub(super) fn casts_from_afar(&self) -> bool {
        self.skills.as_ref().is_some_and(|b| b.preferred_range().is_some()) && self.world.stats.max_mp > 0
    }

    /// Whether to rest instead of going on (`rest_wanted`). Mana counts for classes that fight
    /// with spells, and only while no member is in a fight.
    pub(super) fn wants_rest(&self) -> bool {
        let caster = self.casts_from_afar();
        let mp = if self.world.stats.max_mp == 0 { 100 } else { self.world.stats.mp * 100 / self.world.stats.max_mp };
        rest_wanted(self.resting_for_ourselves(), self.world.hp_percent(), mp, caster && self.group_enemy().is_none())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sitting along with the leader doesn't keep us down until rested once they get up.
    #[test]
    fn up_with_the_leader() {
        let own = RestPlan { sitting: Some(Instant::now()), ..Default::default() };
        let along = RestPlan { sitting: Some(Instant::now()), with_leader: true, ..Default::default() };
        assert!(own.sitting() && rest_wanted(own.for_ourselves(), 70, 100, false));
        assert!(along.sitting() && !rest_wanted(along.for_ourselves(), 70, 100, false));
        assert!(rest_wanted(along.for_ourselves(), 49, 100, false), "low: for ourselves");
    }

    #[test]
    fn when_to_rest() {
        // standing: only when low
        assert!(rest_wanted(false, 49, 100, false) && !rest_wanted(false, 50, 100, false));
        // sitting: until nearly full
        assert!(rest_wanted(true, 84, 100, false) && !rest_wanted(true, 85, 100, false));
        // mana is a caster's business
        assert!(!rest_wanted(false, 100, 10, false) && rest_wanted(false, 100, 29, true) && !rest_wanted(false, 100, 30, true));
        assert!(rest_wanted(true, 100, 69, true) && !rest_wanted(true, 100, 70, true) && !rest_wanted(true, 100, 10, false));
    }
}
