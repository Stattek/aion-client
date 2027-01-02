//! Servants (`Kind::Servant`) and orders for our spirit (`Kind::SpiritOrder`): who is around. Which goes out is in the skill
//! book (`servant_choice`, `order_choice`).
//!
//! Live: `cast` with `kind=Some(Servant)`, then `our servant is out` with whom it is on; `kind=Some(SpiritOrder)`, then
//! `spirit order` and `spirit casts its order` (`summon.rs`).

use std::time::{Duration, Instant};

use aion_client::combat::{Choice, Context, Kind, SkillBook, SkillTarget, SpiritAround, BURN_REACH, PIQUE_REACH};
use aion_client::crowd::AREA_MARGIN;
use aion_client::{ClientError, Session};
use aion_proto::game::types::Position;
use tracing::debug;

use super::pulls::{role_of, Role};
use super::{Bot, State};

/// Below this HP percent a member counts as hurt, for the healing servant (it reaches 30 m).
const HURT: u32 = 75;
const TOTEM_REACH: f32 = 28.0;
/// A healer being hit below this HP percent: the spirit takes its blows, from up to 20 m.
const HEALER_HURT: u32 = 60;
const GUARD_REACH: f32 = 18.0;
/// Another floor.
const SAME_FLOOR: f32 = 7.0;
/// One order at a time, and time for an attack in between.
const ORDER_EVERY: Duration = Duration::from_secs(3);
/// How long the spirit takes blows for somebody (Command: Bodyguard; Absorb Wounds goes on for 2 min).
const GUARDS_FOR: Duration = Duration::from_secs(20);
/// A servant has chosen its target by then, if it ever does.
const SERVANT_WAIT: Duration = Duration::from_secs(4);

#[derive(Debug, Default)]
pub(super) struct ServantsPlan {
    /// The last order, and the last that has the spirit guard somebody.
    ordered: Option<Instant>,
    guards: Option<Instant>,
    /// A servant on its way: when it was cast.
    sent: Option<Instant>,
}

/// How many of those `at` are within `reach` of the spirit.
fn within(spirit: &Position, at: &[Position], reach: f32) -> usize {
    at.iter().filter(|p| (p.x - spirit.x).hypot(p.y - spirit.y) <= reach && (p.z - spirit.z).abs() <= SAME_FLOOR).count()
}

/// Who is around the spirit: `foes` in this fight, `others` not.
fn around(spirit: &Position, me: &Position, foes: &[Position], others: &[Position], guards: bool) -> SpiritAround {
    SpiritAround {
        from_us: spirit.distance(me),
        foes: within(spirit, foes, BURN_REACH),
        foes_close: within(spirit, foes, PIQUE_REACH),
        others: within(spirit, others, BURN_REACH + AREA_MARGIN),
        others_close: within(spirit, others, PIQUE_REACH + AREA_MARGIN),
        guards,
    }
}

impl Bot<'_> {
    /// A servant or totem to put out now.
    pub(super) fn servant_out(&self, book: &SkillBook, ctx: &Context, target: Option<(u32, f32)>) -> Option<Choice> {
        let w = &self.world;
        // (it takes whoever is selected)
        let target_distance = ctx.target_distance.filter(|_| target.is_some_and(|(id, _)| w.target == Some(id)));
        let members = w.group.iter().flat_map(|g| g.members.values());
        let hurt = members.filter(|m| m.online && m.info.hp > 0 && m.hp_percent() < HURT && w.is_here(&m.info) && m.info.position.distance(&w.position) <= TOTEM_REACH).count();
        let out = |npc: u32| w.npcs.values().any(|n| n.info.creator == w.me && n.info.template_id == npc && !n.dead);
        book.servant_choice(&Context { target_distance, ..*ctx }, hurt + usize::from(ctx.hp_percent < HURT), &out)
    }

    /// An order for our spirit, or Summoning Alacrity when it died in a fight (`servants_tick` summons the next one then).
    pub(super) fn spirit_order(&self, book: &SkillBook, ctx: &Context, _target: Option<(u32, f32)>) -> Option<Choice> {
        if !ctx.in_fight {
            return None;
        }
        if self.world.summon.is_none() {
            return matches!(self.state, State::Attacking { .. }).then(|| self.summon_for_fight())?.and_then(|_| book.alacrity_choice(ctx));
        }
        if self.servants.ordered.is_some_and(|t| t.elapsed() < ORDER_EVERY) || self.orders_waiting() {
            return None;
        }
        let spirit = self.spirit_at()?;
        let w = &self.world;
        let foes: Vec<Position> = ctx.scene.foes.iter().filter_map(|f| w.npcs.get(&f.id)).map(|n| n.position_now()).collect();
        let others: Vec<Position> = ctx.crowd.map(|c| c.unpulled.clone()).unwrap_or_default();
        let guards = self.servants.guards.is_some_and(|t| t.elapsed() < GUARDS_FOR);
        let mut around = around(&spirit, &w.position, &foes, &others, guards);
        // (nobody looked who else is there, and not because it's a siege, where the fortress's own are no reason to hold back)
        if ctx.crowd.is_none() && !self.on_a_siege() {
            around.others += 1;
            around.others_close += 1;
        }
        book.order_choice(ctx, &around, self.healer_under_blows(&spirit))
    }

    /// The healer of our group who is hurt with a monster on it, in reach of the spirit `at` and of our order.
    fn healer_under_blows(&self, at: &Position) -> Option<u32> {
        let w = &self.world;
        let healers = w.group.iter().flat_map(|g| g.members.values()).filter(|m| m.online && m.info.hp > 0 && m.hp_percent() < HEALER_HURT && role_of(m.info.class_id as u32) == Role::Healer);
        let hit = |id: u32| w.npcs.values().any(|n| !n.dead && (n.info.is_attackable() || n.info.is_enemy_player()) && self.foe_target(n.info.object_id) == Some(id));
        // (in sight: it has to be selected)
        healers
            .filter_map(|m| w.friends.get(&m.info.object_id))
            .filter(|f| !f.dead && f.position.distance(at) <= GUARD_REACH && f.position.distance(&w.position) <= GUARD_REACH && hit(f.object_id))
            .min_by_key(|f| f.hp_percent)
            .map(|f| f.object_id)
    }

    pub(super) fn servant_sent(&mut self, kind: Kind, choice: &Choice, _target: Option<(u32, f32)>) {
        let now = Instant::now();
        if kind == Kind::Servant {
            self.servants.sent = Some(now);
            return;
        }
        self.servants.ordered = Some(now);
        if self.world.summon.is_some() && choice.target != SkillTarget::Pet {
            self.servants.guards = Some(now);
        }
    }

    pub(super) fn servants_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        if let Some(sent) = self.servants.sent {
            let w = &self.world;
            let ours = w.npcs.values().find(|n| n.info.creator == w.me && !n.dead && w.summon.is_none_or(|o| o.object_id != n.info.object_id) && n.target.is_some_and(|(_, at)| at > sent));
            if let Some(n) = ours {
                debug!(id = n.info.object_id, npc = n.info.template_id, on = ?n.target.map(|(id, _)| id), selected = ?w.target, "our servant is out");
            }
            if ours.is_some() || sent.elapsed() > SERVANT_WAIT {
                self.servants.sent = None;
            }
        }
        self.summon_in_fight(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn around_the_spirit() {
        let p = |x: f32, z: f32| Position { x, y: 0.0, z, ..Position::default() };
        let foes = [p(10.0, 0.0), p(18.0, 0.0), p(26.0, 0.0), p(11.0, 9.0)];
        let a = around(&p(10.0, 0.0), &p(0.0, 0.0), &foes, &[p(-6.5, 0.0), p(2.0, 0.0)], false);
        assert_eq!((a.from_us, a.foes, a.foes_close, a.others, a.others_close), (10.0, 2, 1, 2, 1), "one is a floor higher, and the others count from a little farther");
    }
}
