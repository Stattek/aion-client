//! Equipment: wear the best gear the bot owns for its class, and choose quest rewards it can use.
//!
//! What may be worn follows the server's `Equipment.equipItem`: the class's level in `restrict`
//! (0 = never), `restrict_max`, race, and a mastery passive for weapon groups, armour types and
//! shields (`SkillData.getMasterySkills`). Weapons stay in the class's starting group, which the
//! skill book's weapon checks and hit times assume. Classes with a dual-wield passive (`wpndual`:
//! scouts, gunners, gladiators) also hold a one-handed weapon in the off-hand
//! (`Equipment.checkDualWieldRestriction`); the skill book follows the main hand.
//! CM_EQUIP_ITEM → SM_INVENTORY_UPDATE_ITEM (EQUIP_UNEQUIP, the new slot); a refusal is a
//! system message only.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_client::combat::starting_weapon_group;
use aion_client::{ClientError, Session};
use aion_data::{is_magical_class, slot, Gear, ItemTemplate, Mastery};
use aion_proto::game::cm;
use aion_proto::game::types::Race;
use tracing::{info, warn};

use super::{Bot, State};

const CHECK_EVERY: Duration = Duration::from_secs(15);
/// An equip the server didn't confirm within this long counts as refused.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
const RETRY_REFUSED_AFTER: Duration = Duration::from_secs(30 * 60);
/// Only worth swapping for at least this much better (and 3 %).
const MIN_GAIN: f32 = 1.0;

/// Identifying takes 5 s of standing still (`ItemActionService.identifyItem`); moving, attacking
/// or casting cancels it (STR_MSG_ITEM_IDENTIFY_CANCELED).
const IDENTIFY_WAIT: Duration = Duration::from_millis(6500);
const IDENTIFY_TRIES: u8 = 3;
const MSG_IDENTIFY_CANCELED: u32 = 1401625;

#[derive(Debug)]
pub(super) struct GearPlan {
    next_check: Instant,
    /// Equip sent: item object id, slot, since.
    pending: Option<(u32, u64, Instant)>,
    /// Identifying: item, slot to equip it in afterwards, since.
    identifying: Option<(u32, u64, Instant)>,
    /// Identify attempts per item (a refusal after the last one is final).
    identified: HashMap<u32, u8>,
    refused: HashMap<u32, Instant>,
}

impl Default for GearPlan {
    fn default() -> Self {
        Self { next_check: Instant::now() + Duration::from_secs(5), pending: None, identifying: None, identified: HashMap::new(), refused: HashMap::new() }
    }
}

/// Of `slots` (one bit, or two for rings/earrings), the one to put a new item in: a free one,
/// else the one holding the weaker item. `worn` gives the score of what is in a slot.
fn pick_slot(slots: u64, worn: impl Fn(u64) -> Option<f32>) -> (u64, Option<f32>) {
    let bits: Vec<u64> = (0..64).map(|i| 1u64 << i).filter(|b| slots & b != 0).collect();
    bits.into_iter()
        .map(|b| (b, worn(b)))
        .min_by(|a, b| a.1.unwrap_or(f32::MIN).total_cmp(&b.1.unwrap_or(f32::MIN)))
        .unwrap_or((slots, None))
}

/// Slots a one-handed weapon may go in: the main hand, and the off-hand too for a dual wielder
/// unless the main hand holds a two-hander (equipping the off-hand would take it off).
fn weapon_slots(dual: bool, main_hand: Option<Gear>) -> u64 {
    if dual && main_hand != Some(Gear::Weapon { two_hand: true }) {
        slot::MAIN_HAND | slot::SUB_HAND
    } else {
        slot::MAIN_HAND
    }
}

/// Whether swapping `current` (score, none for an empty slot) for `new` is worth it.
fn worth_it(new: f32, current: Option<f32>) -> bool {
    match current {
        None => new > 0.0,
        Some(c) => new - c >= MIN_GAIN.max(c.abs() * 0.03),
    }
}

impl GearPlan {
    /// Standing still for an identify: the bot does nothing else meanwhile.
    pub(super) fn identifying(&self) -> bool {
        self.identifying.is_some()
    }
}

impl Bot<'_> {
    /// System messages about our item actions.
    pub(super) fn on_gear_message(&mut self, msg_id: u32) {
        if msg_id == MSG_IDENTIFY_CANCELED && self.gear.identifying.take().is_some() {
            info!("identifying cancelled: trying again later");
            self.gear.next_check = Instant::now() + Duration::from_secs(3);
        }
    }

    fn knows_mastery(&self, m: &Mastery) -> bool {
        let Some(brain) = self.brain.as_ref() else { return false };
        let skills = &brain.data().skills;
        self.world.known_skills.iter().any(|id| skills.get(*id).and_then(|s| s.mastery.as_ref()) == Some(m))
    }

    /// A dual-wield passive is learned.
    fn can_dual_wield(&self) -> bool {
        let Some(brain) = self.brain.as_ref() else { return false };
        let skills = &brain.data().skills;
        self.world.known_skills.iter().any(|id| skills.get(*id).is_some_and(|s| s.dual_wield))
    }

    fn template(&self, item_id: u32) -> Option<&ItemTemplate> {
        self.brain.as_ref()?.data().items.get(item_id)
    }

    /// The template of what is worn in `slot_bit`.
    fn worn(&self, slot_bit: u64) -> Option<&ItemTemplate> {
        let (&obj, _) = self.world.equipped.iter().find(|(_, s)| **s & slot_bit != 0)?;
        let &(item_id, _) = self.world.inventory.get(&obj)?;
        self.template(item_id)
    }

    /// Whether we may wear `t`, and in which slot mask.
    fn wear_slots(&self, t: &ItemTemplate) -> Option<u64> {
        // the current class (the server's `getRequiredLevel` uses it; `isClassSpecific` falls
        // back to the starting class, which `restrict` lists always cover too)
        let class = self.class_now();
        let level = self.world.stats.level.clamp(1, 255) as u8;
        if !t.wearable_by(class, level, self.race == Race::Asmodian) {
            return None;
        }
        let (mask, gear) = t.gear()?;
        let mask = match gear {
            Gear::Weapon { two_hand: false } => weapon_slots(self.can_dual_wield(), self.worn(slot::MAIN_HAND).and_then(|w| w.gear()).map(|(_, g)| g)),
            _ => mask,
        };
        let ok = match gear {
            // the skill book's weapon, or another group we have mastery for that keeps most skills
            Gear::Weapon { .. } => {
                let current = self.skills.as_ref().map_or(starting_weapon_group(class), |b| b.weapon_group());
                t.group == current
                    || t.group == starting_weapon_group(class)
                    || (self.knows_mastery(&Mastery::Weapon(t.group.clone()))
                        && self.skills.as_ref().is_some_and(|b| b.skills_for_weapon(&t.group) * 5 >= b.skills_for_weapon(current) * 4))
            }
            Gear::Shield => {
                self.knows_mastery(&Mastery::Shield) && self.worn(slot::MAIN_HAND).and_then(|w| w.gear()).is_none_or(|(_, g)| g != Gear::Weapon { two_hand: true })
            }
            Gear::Armor { armor: Some(kind) } => self.knows_mastery(&Mastery::Armor(kind.to_string())),
            Gear::Armor { armor: None } | Gear::Accessory => true,
        };
        ok.then_some(mask)
    }

    /// For an item we could wear: the slot to put it in, and (its score, the score of what it
    /// replaces).
    pub(super) fn gear_gain(&self, t: &ItemTemplate) -> Option<(u64, f32, Option<f32>)> {
        let magical = is_magical_class(self.class_now());
        let slots = self.wear_slots(t)?;
        // a weapon going to the off-hand counts a shield there as nothing (dual wielders)
        let weapon = matches!(t.gear(), Some((_, Gear::Weapon { .. })));
        let (bit, current) = pick_slot(slots, |b| {
            self.worn(b).filter(|w| !(weapon && b == slot::SUB_HAND && w.gear().is_some_and(|(_, g)| g == Gear::Shield))).map(|w| w.score(magical))
        });
        Some((bit, t.score(magical), current))
    }

    /// Every `CHECK_EVERY` out of a fight: put on the owned item that improves its slot most.
    pub(super) fn gear_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        let now = Instant::now();
        // skills follow the weapon in hand
        if let Some(group) = self.worn(slot::MAIN_HAND).map(|t| t.group.clone()) {
            if let Some(book) = self.skills.as_mut() {
                book.set_weapon(&group);
            }
        }
        if let Some((obj, bit, since)) = self.gear.identifying {
            if self.world.attacked_by.is_some_and(|(_, t)| t.elapsed() < Duration::from_secs(2)) {
                // being hit cancels it anyway: fight, try again later
                self.gear.identifying = None;
                return Ok(());
            }
            if since.elapsed() > IDENTIFY_WAIT {
                self.gear.identifying = None;
                s.send(cm::equip_item(obj, bit))?;
                self.gear.pending = Some((obj, bit, now));
            }
            return Ok(());
        }
        if let Some((obj, bit, since)) = self.gear.pending {
            if self.world.equipped.get(&obj).is_some_and(|s| *s & bit != 0) {
                info!(item = obj, slot = bit, "equipped");
                self.gear.pending = None;
            } else if since.elapsed() > ANSWER_TIMEOUT {
                self.gear.pending = None;
                let tries = self.gear.identified.entry(obj).or_insert(0);
                if *tries >= IDENTIFY_TRIES {
                    warn!(item = obj, "equip refused");
                    self.gear.refused.insert(obj, now);
                } else {
                    // most likely not identified yet (the server refuses those silently)
                    *tries += 1;
                    info!(item = obj, try_no = *tries, "identifying before equipping");
                    self.stop_moving(s)?;
                    s.send(cm::identify_item(obj))?;
                    self.gear.identifying = Some((obj, bit, now));
                    self.state = State::Idle { until: now + IDENTIFY_WAIT };
                }
            }
            return Ok(());
        }
        if now < self.gear.next_check || !matches!(self.state, State::Idle { .. }) || self.world.dead {
            return Ok(());
        }
        if self.world.attacked_by.is_some_and(|(_, t)| t.elapsed() < Duration::from_secs(10)) {
            return Ok(());
        }
        self.gear.next_check = now + CHECK_EVERY;
        self.gear.refused.retain(|_, t| t.elapsed() < RETRY_REFUSED_AFTER);
        let mut best: Option<(u32, u64, f32, Option<f32>, String)> = None;
        for (&obj, &(item_id, _)) in &self.world.inventory {
            if self.world.equipped.contains_key(&obj) || self.gear.refused.contains_key(&obj) {
                continue;
            }
            let Some(t) = self.template(item_id) else { continue };
            let Some((bit, score, current)) = self.gear_gain(t) else { continue };
            if !worth_it(score, current) {
                continue;
            }
            let gain = score - current.unwrap_or(0.0);
            if best.as_ref().is_none_or(|b| gain > b.2 - b.3.unwrap_or(0.0)) {
                best = Some((obj, bit, score, current, t.name.clone()));
            }
        }
        if let Some((obj, bit, score, current, name)) = best {
            info!(item = %name, slot = bit, score, ?current, "equipping");
            s.send(cm::equip_item(obj, bit))?;
            self.gear.pending = Some((obj, bit, now));
        }
        Ok(())
    }

    /// The quest reward (index into the quest's first reward list) that improves our gear most;
    /// 0 when none of them is wearable gear.
    pub(super) fn best_reward(&self, quest: u32) -> u16 {
        let Some(brain) = self.brain.as_ref() else { return 0 };
        let Some(q) = brain.data().quests.get(quest) else { return 0 };
        let Some(list) = q.reward_items.iter().find(|l| !l.is_empty()) else { return 0 };
        let mut best = (0u16, 0.0f32);
        for (i, &item) in list.iter().enumerate() {
            let Some(t) = self.template(item) else { continue };
            let Some((_, score, current)) = self.gear_gain(t) else { continue };
            let gain = score - current.unwrap_or(0.0);
            if gain > best.1 {
                best = (i as u16, gain);
            }
        }
        best.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_choice_and_worth() {
        // rings: the free hand first, else the weaker ring
        let rings = slot::RING_LEFT | slot::RING_RIGHT;
        assert_eq!(pick_slot(rings, |b| (b == slot::RING_LEFT).then_some(10.0)).0, slot::RING_RIGHT);
        assert_eq!(pick_slot(rings, |b| Some(if b == slot::RING_LEFT { 10.0 } else { 4.0 })), (slot::RING_RIGHT, Some(4.0)));
        assert_eq!(pick_slot(slot::TORSO, |_| None), (slot::TORSO, None));
        assert!(worth_it(5.0, None) && worth_it(60.0, Some(50.0)) && !worth_it(50.5, Some(50.0)) && !worth_it(200.0, Some(199.0)));
    }

    #[test]
    fn off_hand_for_dual_wielders() {
        let one = Some(Gear::Weapon { two_hand: false });
        assert_eq!(weapon_slots(false, one), slot::MAIN_HAND);
        assert_eq!(weapon_slots(true, one), slot::MAIN_HAND | slot::SUB_HAND);
        assert_eq!(weapon_slots(true, None), slot::MAIN_HAND | slot::SUB_HAND);
        // a two-hander in the main hand: the off-hand stays empty
        assert_eq!(weapon_slots(true, Some(Gear::Weapon { two_hand: true })), slot::MAIN_HAND);
        // a second dagger goes to the empty off-hand, not over the main hand's sword
        let both = slot::MAIN_HAND | slot::SUB_HAND;
        assert_eq!(pick_slot(both, |b| (b == slot::MAIN_HAND).then_some(40.0)), (slot::SUB_HAND, None));
    }
}
