//! Potions and buff scrolls in fights: an HP potion when health runs low (sooner with several
//! monsters on us), an MP potion for casters short on mana, and the class's buff scrolls when a
//! fight looks hard.
//!
//! Using one is CM_USE_ITEM (type 0) with the item's object id; the item casts its
//! `<skilluse>` skill. Items with the same `usedelayid` share a cooldown of `usedelay` ms
//! (`ItemUseLimits`); we keep those timers ourselves.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_client::world::DISEASE;
use aion_client::{ClientError, Session};
use aion_data::{is_magical_class, Buff, Consumable};
use aion_proto::game::cm;
use tracing::debug;

use super::aggro::TARGETED_FRESH;
use super::bags::{buffs_for, potion_strength};
use super::{Bot, State};

/// Drink an HP potion below this (percent) with none or one, two, and more monsters on us. It was 35
/// for all: in the last two runs (to 2026-12-23) level 40+ bots that drank at 30-34 % died within 15 s in 13 of
/// 45 cases against one monster and in 9 of 16 against several; below 30 % with several, in 19 of 21.
/// Most potions heal over 20 s, so with several monsters on us they have to start well before that.
const HP_BELOW: [u32; 3] = [40, 55, 70];
const MP_BELOW: u32 = 25;
/// No mana potion with HP less than this above the HP limit: HP and mana potions share a cooldown
/// (`usedelayid` 11, 30-60 s), and the HP one is about to be needed.
const HP_FIRST: u32 = 15;
/// A buff scroll is read again no sooner than this (they last about two minutes).
const BUFF_EVERY: Duration = Duration::from_secs(120);

#[derive(Debug, Default)]
pub(super) struct ConsumablePlan {
    /// `usedelayid` → when items of that group may be used again.
    ready_at: HashMap<u32, Instant>,
    /// Buff kind → when it was last read.
    buffed: HashMap<Buff, Instant>,
}

/// The HP percentage below which we drink with `attackers` monsters on us.
fn hp_limit(attackers: usize) -> u32 {
    HP_BELOW[attackers.clamp(1, HP_BELOW.len()) - 1]
}

/// What to use now, given our state: the most urgent need first, each with the kinds that serve it.
fn wanted(hp: u32, mp: u32, magical: bool, hard_fight: bool, attackers: usize) -> Vec<Vec<Consumable>> {
    let mut out = Vec::new();
    let limit = hp_limit(attackers);
    if hp < limit {
        out.push(vec![Consumable::Hp, Consumable::HpMp]);
    }
    if magical && mp < MP_BELOW && hp >= limit + HP_FIRST {
        out.push(vec![Consumable::Mp, Consumable::HpMp]);
    }
    if hard_fight {
        out.extend(buffs_for(magical).iter().map(|b| vec![Consumable::Buff(*b)]));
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
        // (waiting outside a boss's areas we want our HP back, as with several on us)
        let attackers = if self.stance.out.is_some() { 3 } else { self.world.targeting_me(TARGETED_FRESH).count() };
        let p = &self.consumables;
        // (diseased: a potion heals nothing)
        let hp = if self.world.abnormals & DISEASE as u64 != 0 { 100 } else { self.world.hp_percent() };
        for kinds in wanted(hp, mp, is_magical_class(self.class_now()), hard_fight, attackers) {
            if let [Consumable::Buff(b)] = kinds[..] {
                if p.buffed.get(&b).is_some_and(|t| t.elapsed() < BUFF_EVERY) {
                    continue;
                }
            }
            // the strongest one we have whose cooldown group is ready (scrolls: the highest level)
            let pick = self
                .world
                .inventory
                .iter()
                .filter(|(obj, _)| !self.world.equipped.contains_key(obj))
                .filter_map(|(obj, (item, _))| items.get(*item).map(|t| (*obj, t)))
                .filter_map(|(obj, t)| t.consumable().filter(|k| kinds.contains(k)).map(|k| (obj, t, k)))
                .filter(|(_, t, _)| p.ready_at.get(&t.use_delay_id).is_none_or(|r| now >= *r))
                .max_by_key(|(_, t, k)| if matches!(k, Consumable::Buff(_)) { t.level as u32 } else { potion_strength(&t.cname, t.level) });
            let Some((object_id, t, kind)) = pick else { continue };
            debug!(item = t.id, name = %t.name, ?kind, hp = self.world.hp_percent(), mp, attackers, "using a consumable");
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
        let hp = vec![Consumable::Hp, Consumable::HpMp];
        let mp = vec![Consumable::Mp, Consumable::HpMp];
        assert!(wanted(80, 80, false, false, 1).is_empty());
        assert_eq!(wanted(20, 80, false, false, 1), vec![hp.clone()]);
        // melee bots don't drink mana
        assert!(wanted(80, 10, false, false, 1).is_empty());
        assert_eq!(wanted(80, 10, true, false, 1), vec![mp]);
        assert_eq!(wanted(80, 80, false, true, 1)[0], vec![Consumable::Buff(Buff::AttackSpeed)]);
        assert_eq!(wanted(80, 80, true, true, 1)[0], vec![Consumable::Buff(Buff::CastSpeed)]);
        // the shared cooldown is kept for HP when that is low, or soon will be
        assert_eq!(wanted(20, 10, true, false, 1), vec![hp]);
        assert!(wanted(50, 10, true, false, 1).is_empty());
        assert!(wanted(80, 10, true, false, 3).is_empty());
    }

    #[test]
    fn drink_earlier_with_more_attackers() {
        assert_eq!([0, 1, 2, 3, 6].map(hp_limit), [40, 40, 55, 70, 70]);
        assert!(wanted(50, 80, false, false, 1).is_empty());
        assert!(!wanted(50, 80, false, false, 2).is_empty());
        assert!(wanted(65, 80, false, false, 2).is_empty());
        assert!(!wanted(65, 80, false, false, 3).is_empty());
    }
}
