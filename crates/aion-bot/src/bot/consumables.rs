//! Potions and buff scrolls in fights: an HP potion when health runs low, an MP potion for
//! casters short on mana, and the class's buff scrolls when a fight looks hard.
//!
//! Using one is CM_USE_ITEM (type 0) with the item's object id; the item casts its
//! `<skilluse>` skill. Items with the same `usedelayid` share a cooldown of `usedelay` ms
//! (`ItemUseLimits`); we keep those timers ourselves.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_data::{is_magical_class, Buff, Consumable};
use aion_proto::game::cm;
use tracing::debug;

use super::bags::buffs_for;
use super::{Bot, State};

/// Drink below these (percent).
const HP_BELOW: u32 = 35;
const MP_BELOW: u32 = 25;
/// A buff scroll is read again no sooner than this (they last about two minutes).
const BUFF_EVERY: Duration = Duration::from_secs(120);

#[derive(Debug, Default)]
pub(super) struct ConsumablePlan {
    /// `usedelayid` → when items of that group may be used again.
    ready_at: HashMap<u32, Instant>,
    /// Buff kind → when it was last read.
    buffed: HashMap<Buff, Instant>,
}

/// What to use now, given our state: the kind wanted first.
fn wanted(hp: u32, mp: u32, magical: bool, hard_fight: bool) -> Vec<Consumable> {
    let mut out = Vec::new();
    if hp < HP_BELOW {
        out.extend([Consumable::Hp, Consumable::HpMp]);
    }
    if magical && mp < MP_BELOW {
        out.extend([Consumable::Mp, Consumable::HpMp]);
    }
    if hard_fight {
        out.extend(buffs_for(magical).iter().map(|b| Consumable::Buff(*b)));
    }
    out
}

impl Bot<'_> {
    /// In a fight: use a potion or scroll if one is due. Returns true if one went out.
    pub(super) fn consumable_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        if self.skills.as_ref().is_some_and(|b| b.busy()) || self.world.dead {
            return Ok(false);
        }
        let Some(brain) = self.brain.as_ref() else { return Ok(false) };
        let items = &brain.data().items;
        let target = match self.state {
            State::Attacking { target, .. } => Some(target),
            _ => None,
        };
        let level = self.world.stats.level as i32;
        // a monster at or above our level, or already hurt when it starts
        let hard_fight = target.and_then(|t| self.world.npcs.get(&t)).is_some_and(|n| n.info.level as i32 >= level || self.world.hp_percent() < 60);
        let st = &self.world.stats;
        let mp = if st.max_mp == 0 { 100 } else { st.mp * 100 / st.max_mp };
        let now = Instant::now();
        let p = &self.consumables;
        for kind in wanted(self.world.hp_percent(), mp, is_magical_class(self.class_now()), hard_fight) {
            if let Consumable::Buff(b) = kind {
                if p.buffed.get(&b).is_some_and(|t| t.elapsed() < BUFF_EVERY) {
                    continue;
                }
            }
            // the strongest one we have whose cooldown group is ready
            let pick = self
                .world
                .inventory
                .iter()
                .filter(|(obj, _)| !self.world.equipped.contains_key(obj))
                .filter_map(|(obj, (item, _))| items.get(*item).map(|t| (*obj, t)))
                .filter(|(_, t)| t.consumable() == Some(kind) && p.ready_at.get(&t.use_delay_id).is_none_or(|r| now >= *r))
                .max_by_key(|(_, t)| t.level);
            let Some((object_id, t)) = pick else { continue };
            debug!(item = t.id, name = %t.name, ?kind, hp = self.world.hp_percent(), mp, "using a consumable");
            s.send(cm::use_item(object_id))?;
            let (delay_id, delay) = (t.use_delay_id, Duration::from_millis(t.use_delay_ms.max(1000) as u64));
            let p = &mut self.consumables;
            p.ready_at.insert(delay_id, now + delay);
            if let Consumable::Buff(b) = kind {
                p.buffed.insert(b, now);
            }
            crate::stats::Stats::inc(&self.stats.consumables);
            return Ok(true);
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_to_use() {
        assert!(wanted(80, 80, false, false).is_empty());
        assert_eq!(wanted(20, 80, false, false), vec![Consumable::Hp, Consumable::HpMp]);
        // melee bots don't drink mana
        assert!(wanted(80, 10, false, false).is_empty());
        assert_eq!(wanted(80, 10, true, false), vec![Consumable::Mp, Consumable::HpMp]);
        assert_eq!(wanted(80, 80, false, true)[0], Consumable::Buff(Buff::AttackSpeed));
        assert_eq!(wanted(80, 80, true, true)[0], Consumable::Buff(Buff::CastSpeed));
    }
}
