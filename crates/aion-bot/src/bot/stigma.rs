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
//!
//! A random one takes 1 s to open, and almost anything else we send meanwhile cancels it
//! (`ItemUseObserver`, `PlayerController.cancelUseItem`: moving, sitting, a cast, an equip, a target
//! hit, and every CM_EMOTION but the target one). So it is opened only with nothing else going on
//! (`calm`), the weapon put away first, and the bot holds still until it is done (`bundle_opening`).
//! (2026-12-13: 33 of 98 openings were canceled, most within 3 ms. The code points at our own
//! CM_EMOTION: a bot that came to a stop put its weapon away in the very step it used the bundle.)
//!
//! Stigmas we have no use for (another class's, the other race's, spare copies) are sold: on the
//! broker where the item is tradeable, else to a merchant (`bags`). The bundles are neither tradeable
//! nor sellable: they are kept until opened. Stigmas for later and bundles that don't open now go to
//! the warehouse when the cube is short of room (`warehouse`); what is stored there counts as ours
//! when looking for spare copies.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use aion_client::combat::{Kind, SkillUse};
use aion_client::{ClientError, Session};
use aion_data::{slot, GameData, HitKind, ItemTemplate, SkillTemplate};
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
const OPEN_WAIT: Duration = Duration::from_millis(2500);
/// STR_UNCOMPRESS_COMPRESSED_ITEM_CANCELED (`DecomposeAction`): something interrupted the opening.
const MSG_OPEN_CANCELED: u32 = 1400453;
/// A cancel this long after a use is still about that use.
const CANCEL_WITHIN: Duration = Duration::from_secs(5);
/// Quiet for this long (no hit, nothing after us) before a bundle is opened.
const CALM_FOR: Duration = Duration::from_secs(10);

#[derive(Debug, Default)]
pub(super) struct StigmaPlan {
    /// Bundles used (object id → not again before).
    opened: HashMap<u32, Instant>,
    /// Uses per bundle (object id → (stack count then, uses)): one whose stack doesn't shrink
    /// after `OPEN_TRIES` is left alone.
    tries: HashMap<u32, (u64, u32)>,
    /// No equips before this (the server wanted more kinah).
    money_wait: Option<Instant>,
    /// The bundle opening right now: we hold still for it (`bundle_opening`).
    opening: Option<Opening>,
    /// The last bundle used and when, for a cancel that comes after we stopped waiting.
    last_used: Option<(u32, Instant)>,
    /// Openings canceled in a row per bundle (object id).
    canceled: HashMap<u32, u32>,
}

/// A bundle in use.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Opening {
    object_id: u32,
    item_id: u32,
    /// The stack's count when we used it: one less once it opened.
    count: u64,
    since: Instant,
}

impl StigmaPlan {
    /// Whether the bundle `obj` (a stack of `count`) may be used now: not used just before, and not
    /// one that opened nothing `OPEN_TRIES` times.
    fn may_open(&self, obj: u32, count: u64, now: Instant) -> bool {
        self.opened.get(&obj).is_none_or(|t| now >= *t) && self.tries.get(&obj).is_none_or(|&(at, n)| at != count || n < OPEN_TRIES)
    }

    /// CM_USE_ITEM went out for a bundle.
    fn used(&mut self, object_id: u32, item_id: u32, count: u64, now: Instant) {
        self.opened.insert(object_id, now + REOPEN_AFTER);
        // (a stack that shrank opened fine: count again)
        let tries = self.tries.entry(object_id).or_insert((count, 0));
        if tries.0 != count {
            *tries = (count, 0);
            self.canceled.remove(&object_id);
        }
        tries.1 += 1;
        self.opening = Some(Opening { object_id, item_id, count, since: now });
        self.last_used = Some((object_id, now));
    }

    /// The server canceled the opening: it says nothing about the bundle, so it is no try. The next
    /// one waits longer after each cancel in a row (up to 16 times `REOPEN_AFTER`). Returns the
    /// bundle, `None` when the message isn't about one of ours.
    fn on_canceled(&mut self, now: Instant) -> Option<u32> {
        let (obj, at) = self.last_used.take()?;
        if now.duration_since(at) > CANCEL_WITHIN {
            return None;
        }
        self.opening = None;
        if let Some((_, n)) = self.tries.get_mut(&obj) {
            *n = n.saturating_sub(1);
        }
        let in_a_row = self.canceled.entry(obj).or_insert(0);
        *in_a_row += 1;
        self.opened.insert(obj, now + REOPEN_AFTER * (1 << (*in_a_row - 1).min(4)));
        Some(obj)
    }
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

/// What an attack is worth on top of its use: the damage it can do in a minute for a skill of its level, by what it says
/// it does (1.5 at most). Until 2027-01-02 all attacks counted the same.
fn strength(t: &SkillTemplate) -> f32 {
    let (percent, flat) = match t.hit {
        HitKind::None => (0, if t.damages { 20 * t.level as u32 } else { 0 }),
        HitKind::Weapon { percent, flat } => (percent + 100, flat),
        HitKind::Magic { percent, flat } => (percent, flat),
    };
    let damage = flat as f32 + percent as f32 * 3.0;
    let many = if t.area { 1.5 } else { 1.0 };
    let every_secs = (t.cooldown as f32 / 10.0).max(t.cast_ms as f32 / 1000.0).max(4.0);
    (damage * many / every_secs / 40.0).min(1.5)
}

/// How much a skill use is worth in a stigma.
fn use_value(u: SkillUse) -> f32 {
    match u {
        SkillUse::Special(kind) => match kind {
            Kind::Around | Kind::Charged | Kind::Ground | Kind::Servant => 3.0,
            Kind::Toggle | Kind::SpiritOrder | Kind::Reset | Kind::Trap => 2.5,
            Kind::Mana => 2.0,
            Kind::Protect | Kind::Cleanse => 1.5,
            Kind::Raise | Kind::Rebirth | Kind::Leap => 1.0,
            Kind::Speed | Kind::Wings | Kind::Stealth => 0.5,
        },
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

/// A stigma this class and race can wear at some level.
fn stigma_for(t: &ItemTemplate, class: u32, asmodian: bool) -> bool {
    t.is_stigma()
        && !generic(t)
        && t.restrict.get(class as usize).is_some_and(|&l| l > 0)
        && t.race.as_deref().is_none_or(|r| (r == "ASMODIANS") == asmodian)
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
        let best = info.groups.iter().flat_map(|g| skills.in_group(g)).filter_map(|s| Some((s, book.would_use(s)?))).map(|(s, u)| use_value(u) + if s.target_relation == "ENEMY" { strength(s) } else { 0.0 }).fold(0.0, f32::max);
        if best == 0.0 {
            0.0
        } else {
            best + 0.1 * t.rarity() as f32
        }
    }

    /// A stigma for our class at any level (kept until we can wear it).
    pub(super) fn stigma_of_our_class(&self, t: &ItemTemplate) -> bool {
        stigma_for(t, self.class_now(), self.race == Race::Asmodian)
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
        self.wanted_stigmas(&self.world.inventory)
    }

    /// The same among any items (object id → (item id, count)): the cube's or the warehouse's.
    fn wanted_stigmas(&self, items: &HashMap<u32, (u32, u64)>) -> Vec<(u32, f32, u64)> {
        let worn = self.worn_stigma_groups();
        let mut out: Vec<(u32, f32, u64)> = items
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

    /// Which stigmas would go into the slots open now, the best first and no skill group twice:
    /// those in the cube, and those in the warehouse for the slots they leave (when we can pay).
    pub(super) fn stigmas_to_wear(&self) -> (HashSet<u32>, HashSet<u32>) {
        let mut slots = self.free_stigma_slots().len();
        if slots == 0 {
            return Default::default();
        }
        let mut groups: Vec<String> = Vec::new();
        let kinah = self.world.item_count(KINAH);
        let mut pick = |items: &HashMap<u32, (u32, u64)>, pay: bool| {
            let mut out = HashSet::new();
            for (obj, _, fee) in self.wanted_stigmas(items) {
                let Some(info) = items.get(&obj).and_then(|&(id, _)| self.template(id)).and_then(|t| t.stigma.as_ref()) else { continue };
                if slots == 0 || self.gear.refused.contains_key(&obj) || (pay && !affordable(kinah, fee)) || info.groups.iter().any(|g| groups.contains(g)) {
                    continue;
                }
                groups.extend(info.groups.iter().cloned());
                slots -= 1;
                out.insert(obj);
            }
            out
        };
        let cube = pick(&self.world.inventory, false);
        (cube, pick(&self.world.warehouse, true))
    }

    /// A stigma bundle (or sack) that would open now, given a quiet moment and a free slot: for our
    /// level, and not one left alone after `OPEN_TRIES`.
    pub(super) fn bundle_opens(&self, obj: u32, item: u32, count: u64) -> bool {
        let level = self.world.stats.level.clamp(1, 255) as u8;
        self.template(item).is_some_and(|t| t.level <= level) && self.stigma.tries.get(&obj).is_none_or(|&(at, n)| at != count || n < OPEN_TRIES)
    }

    /// We have this item: worn, in the cube or in the warehouse.
    fn owned(&self, item: u32) -> bool {
        self.world.inventory.values().chain(self.world.warehouse.values()).any(|(id, _)| *id == item)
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

    /// Nothing going on that would cancel an opening bundle, or that it would keep us from: no fight
    /// (ours or the group's), no cast, not sitting, flying or on the way anywhere.
    pub(super) fn calm(&self) -> bool {
        matches!(self.state, State::Idle { .. })
            && !self.on_the_way()
            && !self.world.flying
            && !self.world.dead
            && !self.sitting()
            && !self.gear.busy()
            && self.gear.pending.is_none()
            && self.movie.is_none()
            && !self.skills.as_ref().is_some_and(|b| b.busy())
            && self.world.attacked_by.is_none_or(|(_, t)| t.elapsed() >= CALM_FOR)
            && !self.world.damaged_within(CALM_FOR)
            && self.world.targeting_me(CALM_FOR).next().is_none()
            && self.group_enemy().is_none()
    }

    /// Uses a stigma bundle or sack from the cube (for our level).
    fn open_stigma_bundle(&mut self, s: &Session, now: Instant) -> Result<bool, ClientError> {
        // (one still opening: nothing else until it is done)
        if self.stigma.opening.is_some() {
            return Ok(true);
        }
        let Some(brain) = self.brain.as_ref() else { return Ok(false) };
        let data = brain.data();
        let level = self.world.stats.level.clamp(1, 255) as u8;
        let bundle = self
            .world
            .inventory
            .iter()
            .filter(|(obj, (_, n))| *n > 0 && self.stigma.may_open(**obj, *n, now))
            .find(|(_, (id, _))| data.items.get(*id).is_some_and(|t| t.level <= level) && gives_stigmas(data, *id, 1))
            .map(|(&obj, &(id, n))| (obj, id, n));
        let Some((obj, id, count)) = bundle else { return Ok(false) };
        if self.free_slots() == 0 || self.server_full() || !self.calm() {
            return Ok(false);
        }
        info!(item = id, "opening a stigma bundle");
        // the weapon away first: the emotion cancels an item in use, and `step` would send it right
        // after (the server handles our packets in order)
        self.sheathe(s, false)?;
        s.send(cm::use_item(obj))?;
        self.stigma.used(obj, id, count, now);
        self.state = State::Idle { until: now + OPEN_WAIT };
        Ok(true)
    }

    /// A bundle is opening: the bot does nothing else (`step` returns early). Over when the stack
    /// shrank, the server canceled it, we are hit (that cancels it) or `OPEN_WAIT` passed.
    pub(super) fn bundle_opening(&mut self) -> bool {
        let Some(o) = self.stigma.opening else { return false };
        let left = self.world.inventory.get(&o.object_id).map_or(0, |(_, n)| *n);
        let hit = self.world.attacked_by.is_some_and(|(_, t)| t > o.since) || self.world.damaged_within(o.since.elapsed());
        let opened = left < o.count;
        if !opened && !hit && !self.world.dead && o.since.elapsed() < OPEN_WAIT {
            return true;
        }
        self.stigma.opening = None;
        if opened {
            debug!(item = o.item_id, left, "stigma bundle opened");
        } else if !hit && !self.world.dead && self.stigma.tries.get(&o.object_id).is_some_and(|(_, n)| *n >= OPEN_TRIES) {
            warn!(item = o.item_id, "a stigma bundle that doesn't open: leaving it be");
        }
        if matches!(self.state, State::Idle { .. }) {
            self.state = State::Idle { until: Instant::now() };
        }
        false
    }

    /// SM_SHOW_DECOMPOSABLE: pick the row we'd use most (a stigma for us, one we don't have yet
    /// first: 2026-12-23, stored ones count), else the first.
    /// SM_SELECT_DECOMPOSABLE_RESULT: logged.
    pub(super) fn on_stigma_packet(&mut self, s: &Session, packet: &ServerPacket) -> Result<(), ClientError> {
        match packet {
            ServerPacket::ShowDecomposable { object_id, items } => {
                if items.is_empty() {
                    return Ok(());
                }
                let score = |item: u32| self.template(item).map_or(0.0, |t| self.stigma_score(t));
                let new = |item: u32| score(item) > 0.0 && !self.owned(item);
                let &(index, item, _) =
                    items.iter().max_by(|a, b| new(a.1).cmp(&new(b.1)).then(score(a.1).total_cmp(&score(b.1))).then(b.0.cmp(&a.0))).unwrap_or(&items[0]);
                let name = self.template(item).map(|t| t.name.clone()).unwrap_or_default();
                info!(bundle = object_id, index, item, name = %name, score = score(item), choices = items.len(), "picking from a bundle");
                s.send(cm::select_decomposable(*object_id, index))?;
            }
            ServerPacket::SelectDecomposableResult { object_id, granted } => {
                debug!(bundle = object_id, granted, "bundle pick");
            }
            ServerPacket::SystemMessage { msg_id: MSG_OPEN_CANCELED, .. } => {
                if let Some(bundle) = self.stigma.on_canceled(Instant::now()) {
                    debug!(bundle, in_a_row = ?self.stigma.canceled.get(&bundle), "opening a stigma bundle was canceled: again later");
                }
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

    /// A canceled opening is no try; one that opens nothing is, and `OPEN_TRIES` of them end it.
    #[test]
    fn canceled_openings_are_no_tries() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut p = StigmaPlan::default();
        let mut now = 0;
        for _ in 0..10 {
            assert!(p.may_open(1, 2, at(now)));
            p.used(1, 188053783, 2, at(now));
            assert!(p.opening.is_some() && !p.may_open(1, 2, at(now + 1)));
            assert_eq!(p.on_canceled(at(now + 1)), Some(1));
            assert!(p.opening.is_none());
            now += 1000;
        }
        // the wait grows with the cancels in a row, up to 16 times
        p.used(1, 188053783, 2, at(now));
        p.on_canceled(at(now));
        assert!(!p.may_open(1, 2, at(now + 319)) && p.may_open(1, 2, at(now + 320)));
        // a second message, or one long after the use, isn't about it
        assert_eq!(p.on_canceled(at(now + 1)), None);
        now += 1000;
        p.used(1, 188053783, 2, at(now));
        assert_eq!(p.on_canceled(at(now + 60)), None);
        // (that one counted) two more that open nothing: left alone, until the stack shrinks
        for _ in 0..2 {
            now += 1000;
            assert!(p.may_open(1, 2, at(now)));
            p.used(1, 188053783, 2, at(now));
        }
        assert!(!p.may_open(1, 2, at(now + 1000)));
        assert!(p.may_open(1, 1, at(now + 1000)));
    }

    /// Against the server data: the sack and bundles give stigmas and can be neither traded nor sold;
    /// the stigmas inside can be both; whose they are goes by class and race.
    #[test]
    fn bundles_are_kept_and_stigmas_sold() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = GameData::load(std::path::Path::new(&dir)).unwrap();
        for id in 188053783..=188053786 {
            let t = data.items.get(id).unwrap();
            assert!(gives_stigmas(&data, id, 1), "{id}");
            assert!(!t.tradeable() && !t.sellable(), "{id}");
            assert!(super::super::warehouse::storable(t), "{id}");
        }
        let cut = data.items.get(140001109).unwrap(); // Crippling Cut, Gladiator (class 1)
        assert!(cut.tradeable() && cut.sellable() && super::super::warehouse::storable(cut));
        assert!(super::super::market::broker_worthy(cut, &[]));
        assert!(stigma_for(cut, 1, false) && stigma_for(cut, 1, true) && !stigma_for(cut, 7, false));
        let mut elyos = cut.clone();
        elyos.race = Some("ELYOS".into());
        assert!(stigma_for(&elyos, 1, false) && !stigma_for(&elyos, 1, true));
        // (Inert) ones can't be traded: the merchant takes them
        let inert = data.items.get(140001298).unwrap();
        assert!(!inert.tradeable() && inert.sellable() && !super::super::market::broker_worthy(inert, &[]));
    }
}
