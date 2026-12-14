//! Stigmas: stones that give a skill while worn in a stigma slot.
//!
//! Server rules (`StigmaService`, `Equipment.equipItem`):
//! - Slots open only after the stigma quest (Elyos 1929, Asmodian 2900; it counts from var
//!   98/99 on): regular slots 1 from level 20, 2 from 30, 3 from 40; advanced ones 1/2/3 from
//!   45/50/55. They are filled in order: at login a lone regular stigma must sit in STIGMA1.
//! - Equipping is CM_EQUIP_ITEM into a stigma slot (bits 30-35) and costs kinah every time:
//!   25 000, LEGEND 50 000, UNIQUE 100 000 (`STR_STIGMA_NOT_ENOUGH_MONEY` 1300413 otherwise).
//! - A filled slot takes only the same stigma (an enchanted copy); others need it taken off first.
//! - The stigma's skill groups come as SM_SKILL_LIST, and go with SM_SKILL_REMOVE.
//!
//! The bot wears the stigmas whose skills its skill book would cast, fills empty slots only
//! (no swaps: each costs the fee again), and opens stigma bundles and sacks it gets: random ones
//! open on use, selectable ones (the quests' Stigma Support Bundle) list their choices in
//! SM_SHOW_DECOMPOSABLE and we pick the best for us with CM_SELECT_DECOMPOSABLE.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_client::combat::SkillUse;
use aion_client::{ClientError, Session};
use aion_data::{slot, GameData, ItemTemplate};
use aion_proto::game::cm;
use aion_proto::game::sm::{quest_status, ServerPacket};
use aion_proto::game::types::Race;
use tracing::{debug, info, warn};

use super::bags::KINAH;
use super::{Bot, State};

/// The stigma quests and the var from which they count as done (`StigmaService.isCompleteQuest`).
const STIGMA_QUESTS: [(u32, u32); 2] = [(1929, 98), (2900, 99)];
/// Kinah kept after paying an equip fee (and a fifth of the fee for the race's price modifier).
const FEE_RESERVE: u64 = 2000;
pub(super) const MSG_NOT_ENOUGH_MONEY: u32 = 1300413;
/// A bundle is used again no sooner than this.
const REOPEN_AFTER: Duration = Duration::from_secs(20);
/// Uses of one bundle that open nothing before it is left alone (TODO 34.31).
const OPEN_TRIES: u32 = 3;
/// Waiting for kinah after a refusal for money.
const MONEY_WAIT: Duration = Duration::from_secs(10 * 60);
/// Standing still while a bundle opens (its `casting_delay` is 1 s).
const OPEN_WAIT: Duration = Duration::from_millis(2000);

#[derive(Debug, Default)]
pub(super) struct StigmaPlan {
    /// Bundles used (object id → when).
    opened: HashMap<u32, Instant>,
    /// Uses per bundle (object id → (stack count then, uses)): one whose stack doesn't shrink
    /// after `OPEN_TRIES` is left alone.
    tries: HashMap<u32, (u64, u32)>,
    /// No equips before this (the server wanted more kinah).
    money_wait: Option<Instant>,
}

/// Regular stigma slots open at a level (with the stigma quest done).
pub(super) fn regular_slots(level: u8) -> usize {
    match level {
        0..=19 => 0,
        20..=29 => 1,
        30..=39 => 2,
        _ => 3,
    }
}

/// Advanced stigma slots open at a level (with the stigma quest done).
pub(super) fn advanced_slots(level: u8) -> usize {
    match level {
        0..=44 => 0,
        45..=49 => 1,
        50..=54 => 2,
        _ => 3,
    }
}

/// The open slots without a stigma, in the order they are filled.
pub(super) fn free_slots(level: u8, quest_done: bool, filled: u64) -> Vec<u64> {
    if !quest_done {
        return Vec::new();
    }
    let regular = slot::STIGMAS.iter().take(regular_slots(level));
    let advanced = slot::ADV_STIGMAS.iter().take(advanced_slots(level));
    regular.chain(advanced).copied().filter(|b| filled & b == 0).collect()
}

/// Enough kinah for an equip fee and what we keep.
pub(super) fn affordable(kinah: u64, fee: u64) -> bool {
    kinah >= fee + fee / 5 + FEE_RESERVE
}

/// How much a skill use is worth in a stigma.
fn use_value(u: SkillUse) -> f32 {
    match u {
        SkillUse::Attack => 3.0,
        SkillUse::SelfHeal => 2.0,
        SkillUse::FriendHeal => 1.5,
        SkillUse::Buff => 1.0,
        // (a spirit command hits through the spirit: as good as an attack)
        SkillUse::Spirit => 2.5,
    }
}

/// A stigma meant for every class (the stigma quests' quest stones, pre-4.8 ones): not one to wear.
fn generic(t: &ItemTemplate) -> bool {
    t.restrict.iter().all(|&l| l > 0)
}

/// Opens into stigmas, directly or through another bundle (a Stigma Sack gives Stigma Bundles).
pub(super) fn gives_stigmas(data: &GameData, item: u32, depth: u8) -> bool {
    let Some(d) = data.decomposables.get(item) else { return false };
    d.items.iter().any(|&i| data.items.get(i).is_some_and(|t| t.is_stigma()) || (depth > 0 && gives_stigmas(data, i, depth - 1)))
}

impl Bot<'_> {
    /// The stigma quest is done (or far enough to count).
    pub(super) fn stigma_quest_done(&self) -> bool {
        STIGMA_QUESTS.iter().any(|&(q, var)| {
            self.world.quest(q).is_some_and(|e| e.status == quest_status::COMPLETE || (e.status == quest_status::START && e.vars & 0x00ff_ffff == var))
        })
    }

    /// Stigma slot bits holding a stigma.
    fn filled_stigma_slots(&self) -> u64 {
        self.world.equipped.values().fold(0, |m, s| m | (s & slot::ALL_STIGMAS))
    }

    /// Open stigma slots without a stigma, in fill order.
    pub(super) fn free_stigma_slots(&self) -> Vec<u64> {
        free_slots(self.world.stats.level.clamp(1, 255) as u8, self.stigma_quest_done(), self.filled_stigma_slots())
    }

    /// How good a stigma is for us (0 = useless): the best use our skill book has for its
    /// skills, plus a little for its quality. Only stigmas of our class, level and race.
    pub(super) fn stigma_score(&self, t: &ItemTemplate) -> f32 {
        let (Some(info), Some(book), Some(brain)) = (t.stigma.as_ref(), self.skills.as_ref(), self.brain.as_ref()) else { return 0.0 };
        let level = self.world.stats.level.clamp(1, 255) as u8;
        if t.group != "STIGMA" || generic(t) || !t.wearable_by(self.class_now(), level, self.race == Race::Asmodian) {
            return 0.0;
        }
        let skills = &brain.data().skills;
        let best = info.groups.iter().flat_map(|g| skills.in_group(g)).filter_map(|s| book.would_use(s)).map(use_value).fold(0.0, f32::max);
        if best == 0.0 {
            0.0
        } else {
            best + 0.1 * t.rarity() as f32
        }
    }

    /// A stigma for our class at any level (kept until we can wear it).
    pub(super) fn stigma_of_our_class(&self, t: &ItemTemplate) -> bool {
        t.is_stigma() && !generic(t) && t.restrict.get(self.class_now() as usize).is_some_and(|&l| l > 0)
    }

    /// Skill groups of the stigmas we wear.
    pub(super) fn worn_stigma_groups(&self) -> Vec<String> {
        self.world
            .equipped
            .iter()
            .filter(|(_, s)| **s & slot::ALL_STIGMAS != 0)
            .filter_map(|(obj, _)| self.world.inventory.get(obj).and_then(|&(id, _)| self.template(id)))
            .filter_map(|t| t.stigma.as_ref())
            .flat_map(|s| s.groups.iter().cloned())
            .collect()
    }

    /// Unworn stigmas in the cube that we would wear, best first: (object id, score, fee).
    pub(super) fn spare_stigmas(&self) -> Vec<(u32, f32, u64)> {
        let worn = self.worn_stigma_groups();
        let mut out: Vec<(u32, f32, u64)> = self
            .world
            .inventory
            .iter()
            .filter(|(obj, _)| !self.world.equipped.contains_key(obj))
            .filter_map(|(&obj, &(id, _))| self.template(id).map(|t| (obj, t)))
            .filter(|(_, t)| t.stigma.as_ref().is_some_and(|s| !s.groups.iter().any(|g| worn.contains(g))))
            .map(|(obj, t)| (obj, self.stigma_score(t), t.stigma_fee()))
            .filter(|(_, score, _)| *score > 0.0)
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        out
    }

    /// From `gear_tick`, out of a fight with nothing better to put on: open a stigma bundle, or
    /// put the best spare stigma in the first free slot. Returns true if something started.
    pub(super) fn stigma_step(&mut self, s: &Session, now: Instant) -> Result<bool, ClientError> {
        if self.open_stigma_bundle(s, now)? {
            return Ok(true);
        }
        let Some(&bit) = self.free_stigma_slots().first() else { return Ok(false) };
        if self.stigma.money_wait.is_some_and(|t| now < t) {
            return Ok(false);
        }
        let Some(&(obj, score, fee)) = self.spare_stigmas().iter().find(|(obj, ..)| !self.gear.refused.contains_key(obj)) else {
            return Ok(false);
        };
        let kinah = self.world.item_count(KINAH);
        if !affordable(kinah, fee) {
            debug!(item = obj, fee, kinah, "stigma waits for kinah");
            return Ok(false);
        }
        let name = self.world.inventory.get(&obj).and_then(|&(id, _)| self.template(id)).map(|t| t.name.clone()).unwrap_or_default();
        info!(item = %name, slot = bit, score, fee, kinah, "equipping a stigma");
        self.start_equip(s, obj, bit, now)?;
        Ok(true)
    }

    /// Uses a stigma bundle or sack from the cube (for our level).
    fn open_stigma_bundle(&mut self, s: &Session, now: Instant) -> Result<bool, ClientError> {
        let Some(brain) = self.brain.as_ref() else { return Ok(false) };
        let data = brain.data();
        let level = self.world.stats.level.clamp(1, 255) as u8;
        self.stigma.opened.retain(|_, t| t.elapsed() < REOPEN_AFTER);
        let bundle = self
            .world
            .inventory
            .iter()
            .filter(|(obj, (_, n))| *n > 0 && !self.stigma.opened.contains_key(obj) && self.stigma.tries.get(obj).is_none_or(|&(at, t)| at != *n || t < OPEN_TRIES))
            .find(|(_, (id, _))| data.items.get(*id).is_some_and(|t| t.level <= level) && gives_stigmas(data, *id, 1))
            .map(|(&obj, &(id, n))| (obj, id, n));
        let Some((obj, id, count)) = bundle else { return Ok(false) };
        if self.free_slots() == 0 {
            return Ok(false);
        }
        info!(item = id, "opening a stigma bundle");
        self.stop_moving(s)?;
        s.send(cm::use_item(obj))?;
        self.stigma.opened.insert(obj, now);
        // (a stack that shrank opened fine: count again)
        let tries = self.stigma.tries.entry(obj).or_insert((count, 0));
        if tries.0 != count {
            *tries = (count, 0);
        }
        tries.1 += 1;
        if tries.1 == OPEN_TRIES {
            warn!(item = id, "a stigma bundle that doesn't open: leaving it be");
        }
        self.state = State::Idle { until: now + OPEN_WAIT };
        Ok(true)
    }

    /// SM_SHOW_DECOMPOSABLE: pick the row we'd use most (a stigma for us), else the first.
    /// SM_SELECT_DECOMPOSABLE_RESULT: logged.
    pub(super) fn on_stigma_packet(&mut self, s: &Session, packet: &ServerPacket) -> Result<(), ClientError> {
        match packet {
            ServerPacket::ShowDecomposable { object_id, items } => {
                if items.is_empty() {
                    return Ok(());
                }
                let score = |item: u32| self.template(item).map_or(0.0, |t| self.stigma_score(t));
                let &(index, item, _) = items.iter().max_by(|a, b| score(a.1).total_cmp(&score(b.1)).then(b.0.cmp(&a.0))).unwrap_or(&items[0]);
                let name = self.template(item).map(|t| t.name.clone()).unwrap_or_default();
                info!(bundle = object_id, index, item, name = %name, score = score(item), choices = items.len(), "picking from a bundle");
                s.send(cm::select_decomposable(*object_id, index))?;
            }
            ServerPacket::SelectDecomposableResult { object_id, granted } => {
                debug!(bundle = object_id, granted, "bundle pick");
            }
            ServerPacket::SystemMessage { msg_id: MSG_NOT_ENOUGH_MONEY, .. } => {
                info!(kinah = self.world.item_count(KINAH), "not enough kinah for the stigma");
                self.stigma.money_wait = Some(Instant::now() + MONEY_WAIT);
                if let Some((obj, ..)) = self.gear.pending.take() {
                    self.gear.refused.remove(&obj);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_by_level() {
        assert!(free_slots(25, false, 0).is_empty(), "no slots before the quest");
        assert_eq!(free_slots(19, true, 0), Vec::<u64>::new());
        assert_eq!(free_slots(20, true, 0), vec![1 << 30]);
        assert_eq!(free_slots(35, true, 1 << 30), vec![1 << 31]);
        assert_eq!(free_slots(45, true, 0), vec![1 << 30, 1 << 31, 1 << 32, 1 << 33]);
        assert_eq!(free_slots(60, true, slot::ALL_STIGMAS).len(), 0);
        assert_eq!(free_slots(55, true, 0).len(), 6);
    }

    #[test]
    fn fees() {
        assert!(!affordable(25_000, 25_000));
        assert!(affordable(32_000, 25_000));
        assert!(affordable(1_000_000, 100_000));
    }
}
