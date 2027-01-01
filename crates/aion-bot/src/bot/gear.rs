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
//!
//! Two kinds of items need more first (their state comes with the item, `World::item_states`):
//! - unidentified ones are refused (`Equipment.equip`): CM_TUNE without a scroll identifies them;
//! - soul-bound templates (`mask::SOUL_BOUND`) not yet bound to us: the equip asks
//!   SM_QUESTION_WINDOW 95006, and after a yes the server binds for 5 s and then equips the item
//!   itself. Unanswered, the question stays open and every later bind is refused (1300488). It
//!   needs the weapon put away and the bot standing.
//!
//! Wings are chosen by their flight time alone (the user, 2027-01-01): a second more is enough, on a tie what
//! is worn stays, and those without any (skins) are never worn. Their seconds aren't compared with the scores of other
//! gear: `gear_gain` leaves wings out, and money goes to the rest first (`choose`).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_client::combat::starting_weapon_group;
use aion_client::{ClientError, Session};
use aion_data::{is_magical_class, mask, slot, Gear, ItemTemplate, Mastery};
use aion_proto::game::cm;
use aion_proto::game::types::Race;
use tracing::{debug, info, warn};

use super::{Bot, State};

const CHECK_EVERY: Duration = Duration::from_secs(15);
/// An equip the server didn't confirm within this long counts as refused.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
const RETRY_REFUSED_AFTER: Duration = Duration::from_secs(30 * 60);
/// Only worth swapping for at least this much better (and 3 %).
const MIN_GAIN: f32 = 1.0;

/// The slots `under_geared` looks at: weapon and armour. (Accessories lag further behind, a
/// median 4 levels even in the 20s, and the off-hand is empty for many classes.)
const MAIN_SLOTS: [u64; 7] = [slot::MAIN_HAND, slot::HELMET, slot::TORSO, slot::GLOVES, slot::BOOTS, slot::SHOULDER, slot::PANTS];
/// An item this many levels below ours is outdated, and so is an empty slot. From what the bots put
/// on last, by all logs up to 2026-12-22: the 56 bots of level 20-29 have a median gap of 2 levels
/// and at most 2 such slots; of the 18 bots of level 40+ (raised by a GM, most in the gear of level
/// 14-26) 11 have such a weapon, 11 three or more such slots, 13 one or the other.
const OUTDATED: u8 = 10;
/// Under-geared with an outdated weapon, or with this many outdated slots.
const OUTDATED_SLOTS: usize = 3;
/// Kinah no gear purchase touches: per level (20 000 at 40: two teleports, 3 531 each in Beluslan on
/// 2026-12-23, and some Greater elixirs at 1 500), at least `RESERVE_MIN`. Bots were stranded broke.
const RESERVE_PER_LEVEL: u64 = 500;
const RESERVE_MIN: u64 = 2000;
/// Percent of the kinah above the reserve one visit may spend on gear: for slots far behind, and
/// for the rest.
const BEHIND_SHARE: u64 = 70;
const UPGRADE_SHARE: u64 = 40;
/// Below this level the logs show too few bots to go by, and new characters start with empty slots.
const UNDER_GEARED_FROM: u8 = 20;

/// Identifying takes 5 s of standing still (`ItemActionService.identifyItem`); moving, attacking
/// or casting cancels it (STR_MSG_ITEM_IDENTIFY_CANCELED).
const IDENTIFY_WAIT: Duration = Duration::from_millis(6500);
/// The question's round trip, then 5 s of binding (`Equipment.soulBindItem`).
const SOUL_BIND_WAIT: Duration = Duration::from_millis(8000);
/// Identify or soul-bind attempts per item before it counts as refused.
const TRIES: u8 = 3;
/// Soul-binds refused for our stance that count as one try (we stand and sheathe first now).
const STANCE_TRIES: u8 = 10;
const MSG_IDENTIFY_CANCELED: u32 = 1401625;
pub(super) const SOUL_BIND_QUESTION: u32 = 95006;
const MSG_SOUL_BIND_FAILED: u32 = 1300486;
const MSG_SOUL_BIND_CANCELED: u32 = 1300487;
const MSG_SOUL_BIND_CLOSE_OTHER_BOX: u32 = 1300488;
const MSG_SOUL_BIND_INVALID_STANCE: u32 = 1300489;

/// A 5 s item use the bot stands still for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Use {
    Identify,
    SoulBind,
}

#[derive(Debug)]
pub(super) struct GearPlan {
    next_check: Instant,
    /// Equip sent: item object id, slot, since.
    pub(super) pending: Option<(u32, u64, Instant)>,
    /// Identifying or soul-binding: item, slot to equip it in, since.
    using: Option<(Use, u32, u64, Instant)>,
    /// Identify / soul-bind attempts per item.
    tries: HashMap<u32, u8>,
    /// Soul-binds refused for our stance (1300489) per item: `STANCE_TRIES` of them count as one try.
    stance_refusals: HashMap<u32, u8>,
    pub(super) refused: HashMap<u32, Instant>,
}

impl Default for GearPlan {
    fn default() -> Self {
        Self { next_check: Instant::now() + Duration::from_secs(5), pending: None, using: None, tries: HashMap::new(), stance_refusals: HashMap::new(), refused: HashMap::new() }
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

const RANGER: u32 = 5;
const BOW: &str = "BOW";

/// Who would wear an item: what deciding where it goes, and whether it beats what is worn, needs
/// (`Bot::with_wearer` builds one), so the choice can be tested without a bot.
pub(super) struct Wearer<'a> {
    /// (a `RANGER` is all bow: 2026-12-26, all nine fought with two daggers, together better than any
    /// bow by the numbers, and without a single bow skill)
    pub class: u32,
    pub level: u8,
    pub asmodian: bool,
    /// A mastery passive is learned (armour kinds, shields, weapon groups).
    pub knows: &'a dyn Fn(&Mastery) -> bool,
    /// A dual-wield passive is learned.
    pub dual: bool,
    /// Whether a weapon keeps our skills (the skill book's weapon checks).
    pub weapon_ok: &'a dyn Fn(&ItemTemplate) -> bool,
    /// What is worn in a slot (one bit).
    pub worn: &'a dyn Fn(u64) -> Option<&'a ItemTemplate>,
}

/// The owned item to put on (`Wearer::best`).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Equip<'t> {
    pub object_id: u32,
    pub slot: u64,
    pub score: f32,
    pub current: Option<f32>,
    pub name: &'t str,
}

impl Wearer<'_> {
    /// Whether we may wear `t`, and in which slot mask (`Equipment.equipItem`: level for our class,
    /// `restrict_max`, race, mastery for weapons, shields and armour kinds).
    pub(super) fn wear_slots(&self, t: &ItemTemplate) -> Option<u64> {
        if !t.wearable_by(self.class, self.level, self.asmodian) {
            return None;
        }
        let main = || (self.worn)(slot::MAIN_HAND).and_then(|w| w.gear()).map(|(_, g)| g);
        let (mask, gear) = t.gear()?;
        let mask = match gear {
            Gear::Weapon { two_hand: false } => weapon_slots(self.dual, main()),
            _ => mask,
        };
        let ok = match gear {
            Gear::Weapon { .. } => (self.weapon_ok)(t),
            Gear::Shield => (self.knows)(&Mastery::Shield) && main() != Some(Gear::Weapon { two_hand: true }),
            Gear::Armor { armor: Some(kind) } => (self.knows)(&Mastery::Armor(kind.to_string())),
            Gear::Armor { armor: None } | Gear::Accessory => true,
            Gear::Wings => t.flight_time() > 0,
        };
        ok.then_some(mask)
    }

    /// For an item we could wear: the slot to put it in (a free one of two, else the weaker),
    /// and (its score, the score of what it replaces).
    pub(super) fn gain(&self, t: &ItemTemplate) -> Option<(u64, f32, Option<f32>)> {
        let magical = is_magical_class(self.class);
        let slots = self.wear_slots(t)?;
        // a weapon going to the off-hand counts a shield there as nothing (dual wielders), and the
        // other way round a shield never takes a dual wielder's off-hand weapon: one-sided, the two
        // took turns every 15 s (TODO 34.19)
        let gear = t.gear().map(|(_, g)| g);
        let weapon = matches!(gear, Some(Gear::Weapon { .. }));
        let sub_is_weapon = (self.worn)(slot::SUB_HAND).and_then(|w| w.gear()).is_some_and(|(_, g)| matches!(g, Gear::Weapon { .. }));
        if gear == Some(Gear::Shield) && self.dual && sub_is_weapon {
            return None;
        }
        let (bit, mut current) = pick_slot(slots, |b| {
            (self.worn)(b).filter(|w| !(weapon && b == slot::SUB_HAND && w.gear().is_some_and(|(_, g)| g == Gear::Shield))).map(|w| w.score(magical))
        });
        // a two-hander takes the off-hand's item off too: it has to beat both (TODO 34.19)
        // (a worn two-hander is in both slots: counted twice, only one twice as good replaced it)
        if gear == Some(Gear::Weapon { two_hand: true }) {
            let sub = (self.worn)(slot::SUB_HAND).filter(|w| w.gear().map(|(_, g)| g) != Some(Gear::Weapon { two_hand: true }));
            if let Some(sub) = sub.map(|w| w.score(magical)) {
                current = Some(current.unwrap_or(0.0) + sub);
            }
        }
        if self.class == RANGER && weapon {
            let has_bow = (self.worn)(slot::MAIN_HAND).is_some_and(|w| w.group == BOW);
            if has_bow && self.stopgap(t) {
                return None;
            }
            if !has_bow && t.group == BOW {
                current = None;
            }
        }
        Some((bit, t.score(magical), current))
    }

    /// A weapon a Ranger holds only for want of a bow.
    fn stopgap(&self, t: &ItemTemplate) -> bool {
        self.class == RANGER && t.group != BOW && matches!(t.gear(), Some((_, Gear::Weapon { .. })))
    }

    /// Of the owned items not worn `(object id, template)`, the one that improves its slot most,
    /// if any is worth the swap (`worth_it`).
    pub(super) fn best<'t>(&self, owned: impl IntoIterator<Item = (u32, &'t ItemTemplate)>) -> Option<Equip<'t>> {
        let mut best: Option<Equip<'t>> = None;
        for (object_id, t) in owned {
            let Some((slot, score, current)) = self.gain(t) else { continue };
            if !worth_wearing(t, score, current) {
                continue;
            }
            let gain = score - current.unwrap_or(0.0);
            if best.as_ref().is_none_or(|b| gain > b.score - b.current.unwrap_or(0.0)) {
                best = Some(Equip { object_id, slot, score, current, name: &t.name });
            }
        }
        best
    }

    /// Of the owned wings `(object id, template)`, the pair we can only wear at a higher level and that beats
    /// what we have until then: not for sale.
    fn wings_for_later<'t>(&self, owned: impl IntoIterator<Item = (u32, &'t ItemTemplate)>) -> Option<u32> {
        let mut now = (self.worn)(slot::WINGS).map_or(0, |w| w.flight_time());
        let mut later: Option<(u32, u32)> = None;
        for (object_id, t) in owned.into_iter().filter(|(_, t)| is_wings(t)) {
            let from = t.restrict.get(self.class as usize).copied().unwrap_or(0);
            if self.wear_slots(t).is_some() {
                now = now.max(t.flight_time());
            } else if from > self.level && t.wearable_by(self.class, from, self.asmodian) && later.is_none_or(|(secs, _)| t.flight_time() > secs) {
                later = Some((t.flight_time(), object_id));
            }
        }
        later.filter(|(secs, _)| *secs > now).map(|(_, object_id)| object_id)
    }
}

pub(super) fn is_wings(t: &ItemTemplate) -> bool {
    matches!(t.gear(), Some((_, Gear::Wings)))
}

/// Whether to put `t` on over what is worn (the scores of `Wearer::gain`).
fn worth_wearing(t: &ItemTemplate, new: f32, current: Option<f32>) -> bool {
    if is_wings(t) {
        new > current.unwrap_or(0.0)
    } else {
        worth_it(new, current)
    }
}

/// Whether swapping `current` (score, none for an empty slot) for `new` is worth it.
pub(super) fn worth_it(new: f32, current: Option<f32>) -> bool {
    match current {
        None => new > 0.0,
        Some(c) => new - c >= MIN_GAIN.max(c.abs() * 0.03),
    }
}

/// Kinah kept for teleports, potions and binding at `level`.
pub(super) fn kinah_reserve(level: u16) -> u64 {
    (level as u64 * RESERVE_PER_LEVEL).max(RESERVE_MIN)
}

/// What a visit may spend on gear: (on slots far behind, on anything else), shares of the same
/// kinah: what goes to the first counts against the second.
pub(super) fn gear_budget(kinah: u64, level: u16) -> (u64, u64) {
    let free = kinah.saturating_sub(kinah_reserve(level));
    (free * BEHIND_SHARE / 100, free * UPGRADE_SHARE / 100)
}

/// A piece better than what we wear, own or will get (`Bot::upgrades`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Upgrade {
    pub item: u32,
    pub slot: u64,
    pub gain: f32,
    /// The slot is far behind our level (`outdated`).
    pub behind: bool,
    /// The template's price.
    pub price: u64,
}

/// A piece for sale: `id` is the listing's (broker) or the item's (merchant).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct GearOffer {
    pub id: u32,
    pub slot: u64,
    pub gain: f32,
    pub behind: bool,
    pub cost: u64,
}

/// Which offers to buy within `budget` (`gear_budget`), one per slot: slots far behind first, then by
/// gain per kinah, and wings with what is left. A tenth of the budget is added to each price, so that among pieces that are small
/// change for us the better one wins, not the cheapest.
pub(super) fn choose(mut offers: Vec<GearOffer>, budget: (u64, u64)) -> Vec<GearOffer> {
    let value = |o: &GearOffer| o.gain / (o.cost + budget.0 / 10).max(1) as f32;
    offers.sort_by(|a, b| b.behind.cmp(&a.behind).then((a.slot == slot::WINGS).cmp(&(b.slot == slot::WINGS))).then(value(b).total_cmp(&value(a))));
    let (mut spent, mut slots) = (0u64, 0u64);
    offers.retain(|o| {
        let limit = if o.behind { budget.0 } else { budget.1 };
        let take = slots & o.slot == 0 && spent + o.cost <= limit;
        if take {
            spent += o.cost;
            slots |= o.slot;
        }
        take
    });
    offers
}

/// Of `items`, what is worth wearing over what is worn and over `coming` (the best score owned or
/// about to be earned, by slot). `behind`: the slots far behind.
fn upgrades_for<'t>(w: &Wearer, items: impl IntoIterator<Item = &'t ItemTemplate>, coming: &HashMap<u64, f32>, behind: u64) -> Vec<Upgrade> {
    items
        .into_iter()
        .filter_map(|t| {
            let (slot, score, worn) = w.gain(t)?;
            let current = match (worn, coming.get(&slot)) {
                (None, None) => None,
                (a, b) => Some(a.unwrap_or(0.0).max(b.copied().unwrap_or(0.0))),
            };
            worth_wearing(t, score, current).then(|| Upgrade { item: t.id, slot, gain: score - current.unwrap_or(0.0), behind: behind & slot != 0, price: t.price })
        })
        .collect()
}

/// Which of the rewards `(index, wings, gain)` to take: the biggest gain, wings only when nothing else helps.
fn pick_reward(gains: impl Iterator<Item = (u16, bool, f32)>) -> u16 {
    let better = gains.filter(|(_, _, gain)| *gain > 0.0);
    // (of equals the first)
    better.min_by(|a, b| a.1.cmp(&b.1).then(b.2.total_cmp(&a.2)).then(a.0.cmp(&b.0))).map_or(0, |(i, ..)| i)
}

/// Whether what a main slot holds (its item level, none: empty) is far behind `level`.
fn outdated(level: u8, item: Option<u8>) -> bool {
    item.is_none_or(|l| level.saturating_sub(l) >= OUTDATED)
}

/// Whether someone of `level` wears too old gear: `worn` has the item level in each of
/// `MAIN_SLOTS` (none: empty), the weapon first (`OUTDATED`, `OUTDATED_SLOTS`).
fn gear_outdated(level: u8, worn: &[Option<u8>; MAIN_SLOTS.len()]) -> bool {
    level >= UNDER_GEARED_FROM && (outdated(level, worn[0]) || worn.iter().filter(|i| outdated(level, **i)).count() >= OUTDATED_SLOTS)
}

impl GearPlan {
    /// Standing still for an identify or soul bind: the bot does nothing else meanwhile.
    pub(super) fn busy(&self) -> bool {
        self.using.is_some()
    }

    /// Forgets the identify / soul bind under way (we died: the server cancels it).
    pub(super) fn cancel(&mut self) {
        self.using = None;
    }

    /// Counts a failed identify / soul bind; the last allowed one marks the item refused.
    fn failed(&mut self, obj: u32, now: Instant) {
        let tries = self.tries.entry(obj).or_insert(0);
        *tries += 1;
        if *tries >= TRIES {
            warn!(item = obj, "equip refused: identifying or soul binding keeps failing");
            self.refused.insert(obj, now);
            self.tries.remove(&obj);
        }
    }
}

impl Bot<'_> {
    /// System messages about our item actions.
    pub(super) fn on_gear_message(&mut self, msg_id: u32) {
        let now = Instant::now();
        let expected = match msg_id {
            MSG_IDENTIFY_CANCELED => Use::Identify,
            MSG_SOUL_BIND_FAILED | MSG_SOUL_BIND_CANCELED | MSG_SOUL_BIND_CLOSE_OTHER_BOX | MSG_SOUL_BIND_INVALID_STANCE => Use::SoulBind,
            _ => return,
        };
        let Some((kind, obj, _, _)) = self.gear.using.filter(|u| u.0 == expected) else { return };
        self.gear.using = None;
        info!(?kind, item = obj, msg_id, "item use failed: trying again later");
        // (our stance, not the item: only many of those give the item up)
        if msg_id != MSG_SOUL_BIND_INVALID_STANCE {
            self.gear.failed(obj, now);
        } else {
            let n = self.gear.stance_refusals.entry(obj).or_insert(0);
            *n += 1;
            if *n >= STANCE_TRIES {
                self.gear.stance_refusals.remove(&obj);
                self.gear.failed(obj, now);
            }
        }
        self.gear.next_check = now + Duration::from_secs(3);
    }

    /// SM_QUESTION_WINDOW 95006 "soul-bind this item?": yes for the item we are equipping, no
    /// otherwise (an open question blocks every later bind).
    pub(super) fn on_soul_bind_question(&mut self, s: &Session, sender_id: u32) -> Result<(), ClientError> {
        let yes = matches!(self.gear.using, Some((Use::SoulBind, ..)));
        debug!(yes, "soul-bind question");
        s.send(cm::question_response(SOUL_BIND_QUESTION, yes, sender_id))?;
        if let Some((Use::SoulBind, _, _, since)) = self.gear.using.as_mut() {
            *since = Instant::now(); // the 5 s bind starts now
        }
        Ok(())
    }

    /// Equips `obj` in `bit`, identifying or soul-binding it first when it needs that.
    pub(super) fn start_equip(&mut self, s: &Session, obj: u32, bit: u64, now: Instant) -> Result<(), ClientError> {
        let state = self.world.item_states.get(&obj).copied();
        if state.is_some_and(|st| !st.identified) {
            info!(item = obj, "identifying before equipping");
            self.stop_moving(s)?;
            s.send(cm::identify_item(obj))?;
            self.gear.using = Some((Use::Identify, obj, bit, now));
            self.state = State::Idle { until: now + IDENTIFY_WAIT };
            return Ok(());
        }
        let soul_bound_template = self.world.inventory.get(&obj).and_then(|&(id, _)| self.template(id)).is_some_and(|t| t.mask & mask::SOUL_BOUND != 0);
        if soul_bound_template && !state.is_some_and(|st| st.soul_bound) {
            // the server binds only standing, weapon away (`Equipment.soulBindItem`, else 1300489
            // "while %0"): 2026-11-27 most refusals came sitting down to rest, the others right
            // after a cast (the weapon drawn while our flag said not; `sheathe` skips while a
            // skill is busy)
            if self.skills.as_ref().is_some_and(|b| b.busy()) {
                self.gear.next_check = now + Duration::from_secs(2);
                return Ok(());
            }
            info!(item = obj, "soul-binding to equip");
            self.stop_moving(s)?;
            self.stand_up(s)?;
            s.send(cm::emotion(cm::emotion_type::NEUTRALMODE_IN_STANDING))?;
            self.weapon_drawn = false;
            s.send(cm::equip_item(obj, bit))?;
            self.gear.using = Some((Use::SoulBind, obj, bit, now));
            self.state = State::Idle { until: now + SOUL_BIND_WAIT };
            return Ok(());
        }
        s.send(cm::equip_item(obj, bit))?;
        self.gear.pending = Some((obj, bit, now));
        Ok(())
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

    pub(super) fn template(&self, item_id: u32) -> Option<&ItemTemplate> {
        self.brain.as_ref()?.data().items.get(item_id)
    }

    /// The template of what is worn in `slot_bit`.
    fn worn(&self, slot_bit: u64) -> Option<&ItemTemplate> {
        let (&obj, _) = self.world.equipped.iter().find(|(_, s)| **s & slot_bit != 0)?;
        let &(item_id, _) = self.world.inventory.get(&obj)?;
        self.template(item_id)
    }

    /// We wear much older gear than our level should (`gear_outdated`): gear quests first, and no
    /// fights with several monsters at once. A look at seven slots: cheap enough for every turn.
    /// (Templates through `travel`: the brain is taken out during quest tasks, and every slot would
    /// look empty then. Nothing worn at all: the inventory hasn't come yet.)
    pub(super) fn under_geared(&self) -> bool {
        self.main_slot_levels().is_some_and(|worn| gear_outdated(self.world.stats.level.clamp(1, 255) as u8, &worn))
    }

    /// The item level worn in each of `MAIN_SLOTS`; `None` when the inventory hasn't come yet.
    fn main_slot_levels(&self) -> Option<[Option<u8>; MAIN_SLOTS.len()]> {
        let travel = self.travel.as_ref().filter(|_| !self.world.equipped.is_empty())?;
        Some(MAIN_SLOTS.map(|bit| {
            let (obj, _) = self.world.equipped.iter().find(|(_, s)| **s & bit != 0)?;
            let (item_id, _) = self.world.inventory.get(obj)?;
            // (a Ranger without a bow looks for one, whatever it holds)
            let no_bow = |t: &ItemTemplate| bit == slot::MAIN_HAND && self.class_now() == RANGER && t.group != BOW;
            travel.data.items.get(*item_id).filter(|t| !no_bow(t)).map(|t| t.level)
        }))
    }

    /// The main slots far behind our level (bits).
    pub(super) fn slots_behind(&self) -> u64 {
        let level = self.world.stats.level.clamp(1, 255) as u8;
        let Some(worn) = self.main_slot_levels().filter(|_| level >= UNDER_GEARED_FROM) else { return 0 };
        MAIN_SLOTS.iter().zip(worn).filter(|(_, item)| outdated(level, *item)).fold(0u64, |mask, (slot, _)| mask | slot)
    }

    /// Of `items`, the pieces worth buying: better than what we wear, than what waits in the cube, and
    /// than what a gear quest we can do now gives (the user, 2026-12-23: gear is earned in play first).
    pub(super) fn upgrades<'t>(&self, items: impl IntoIterator<Item = &'t ItemTemplate>) -> Vec<Upgrade> {
        let Some(brain) = self.brain.as_ref() else { return Vec::new() };
        let rewards = if brain.gear_quest_ready() { brain.gear_reward_items(&self.world) } else { Vec::new() };
        let owned = self.world.inventory.iter().filter(|(obj, _)| !self.world.equipped.contains_key(obj) && !self.gear.refused.contains_key(obj)).map(|(_, (item, _))| *item);
        // (one the server refuses to put on isn't bought again)
        let refused: Vec<u32> = self.gear.refused.keys().filter_map(|obj| self.world.inventory.get(obj)).map(|(item, _)| *item).collect();
        let behind = self.slots_behind();
        self.with_wearer(|w| {
            let mut coming: HashMap<u64, f32> = HashMap::new();
            for (slot, score, _) in owned.chain(rewards).filter_map(|i| self.template(i)).filter(|t| !w.stopgap(t)).filter_map(|t| w.gain(t)) {
                let best = coming.entry(slot).or_insert(score);
                *best = best.max(score);
            }
            upgrades_for(w, items.into_iter().filter(|t| !refused.contains(&t.id) && !w.stopgap(t)), &coming, behind)
        })
    }

    /// Gear to buy from merchant `npc`, `(item id, 1)`, with `spent` kinah of the visit already going
    /// elsewhere: only for slots far behind the broker had nothing for lately (`broker_lacks`), as
    /// shop gear is plain and costs twice what bots ask on the broker. And wings (the capitals' shops), out of the
    /// share for what isn't urgent.
    pub(super) fn merchant_gear(&self, npc: u32, spent: u64) -> Vec<(u32, u64)> {
        let wanted = MAIN_SLOTS.iter().filter(|s| self.slots_behind() & **s != 0 && self.broker_lacks(**s)).fold(0u64, |mask, s| mask | s);
        let level = self.world.stats.level;
        let budget = gear_budget(self.world.item_count(super::bags::KINAH).saturating_sub(spent), level);
        let Some(brain) = self.brain.as_ref().filter(|_| budget.0 > 0) else { return Vec::new() };
        let data = brain.data();
        let sold = data
            .quests
            .sold_by
            .iter()
            // (wings are 187…: the cheap check first, several merchants are asked a step)
            .filter(|(item, npcs)| (wanted != 0 || **item / 1_000_000 == 187) && npcs.contains(&npc))
            .filter_map(|(item, _)| data.items.get(*item))
            // (rented pieces, "Spiritual Sphere (14 days)", are gone again soon)
            .filter(|t| t.price > 0 && t.gear().is_some() && !t.name.ends_with(" days)"));
        let offers = self
            .upgrades(sold)
            .into_iter()
            .filter(|u| u.slot & (wanted | slot::WINGS) != 0)
            .map(|u| GearOffer { id: u.item, slot: u.slot, gain: u.gain, behind: u.slot != slot::WINGS, cost: self.world.service_price(u.price) })
            .collect();
        choose(offers, budget).into_iter().map(|o| (o.id, 1)).collect()
    }

    /// What `Wearer` needs, from our class, level, race, skills and what we wear, for `f`.
    pub(super) fn with_wearer<R>(&self, f: impl FnOnce(&Wearer) -> R) -> R {
        // the current class (the server's `getRequiredLevel` uses it; `isClassSpecific` falls
        // back to the starting class, which `restrict` lists always cover too)
        let class = self.class_now();
        let knows = |m: &Mastery| self.knows_mastery(m);
        // the skill book's weapon, or another group we have mastery for that keeps most skills
        let weapon_ok = |t: &ItemTemplate| {
            let current = self.skills.as_ref().map_or(starting_weapon_group(class), |b| b.weapon_group());
            t.group == current
                || t.group == starting_weapon_group(class)
                || (class == RANGER && t.group == BOW && self.knows_mastery(&Mastery::Weapon(BOW.into())))
                || (self.knows_mastery(&Mastery::Weapon(t.group.clone()))
                    && self.skills.as_ref().is_some_and(|b| b.skills_for_weapon(&t.group) * 5 >= b.skills_for_weapon(current) * 4))
        };
        let worn = |b: u64| self.worn(b);
        let w = Wearer {
            class,
            level: self.world.stats.level.clamp(1, 255) as u8,
            asmodian: self.race == Race::Asmodian,
            knows: &knows,
            dual: self.can_dual_wield(),
            weapon_ok: &weapon_ok,
            worn: &worn,
        };
        f(&w)
    }

    /// For an item we could wear: the slot to put it in, and (its score, the score of what it
    /// replaces). Not for wings, whose seconds don't compare with other gear (`would_wear`).
    pub(super) fn gear_gain(&self, t: &ItemTemplate) -> Option<(u64, f32, Option<f32>)> {
        if is_wings(t) {
            return None;
        }
        self.with_wearer(|w| w.gain(t))
    }

    /// Whether `gear_tick` would put `t` on over what we wear, wings too.
    pub(super) fn would_wear(&self, t: &ItemTemplate) -> bool {
        self.with_wearer(|w| w.gain(t)).is_some_and(|(_, new, current)| worth_wearing(t, new, current))
    }

    /// The pair of wings in the cube to keep for a higher level (`Wearer::wings_for_later`).
    pub(super) fn wings_for_later(&self) -> Option<u32> {
        let owned = self.cube_stacks().filter_map(|(obj, item, _)| Some((obj, self.template(item)?)));
        self.with_wearer(|w| w.wings_for_later(owned))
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
        if let Some((kind, obj, bit, since)) = self.gear.using {
            if self.world.attacked_by.is_some_and(|(_, t)| t.elapsed() < Duration::from_secs(2)) {
                // being hit cancels it anyway: fight, try again later
                self.gear.using = None;
                return Ok(());
            }
            match kind {
                Use::Identify if self.world.item_states.get(&obj).is_some_and(|st| st.identified) => {
                    self.gear.using = None;
                    self.gear.tries.remove(&obj);
                    self.start_equip(s, obj, bit, now)?;
                }
                Use::Identify if since.elapsed() > IDENTIFY_WAIT => {
                    self.gear.using = None;
                    self.gear.failed(obj, now);
                }
                Use::SoulBind if self.world.equipped.get(&obj).is_some_and(|s| *s & bit != 0) => {
                    info!(item = obj, slot = bit, "soul-bound and equipped");
                    self.gear.using = None;
                    self.gear.tries.remove(&obj);
                }
                Use::SoulBind if since.elapsed() > SOUL_BIND_WAIT => {
                    self.gear.using = None;
                    self.gear.failed(obj, now);
                }
                _ => {}
            }
            return Ok(());
        }
        if let Some((obj, bit, since)) = self.gear.pending {
            if self.world.equipped.get(&obj).is_some_and(|s| *s & bit != 0) {
                info!(item = obj, slot = bit, "equipped");
                self.gear.pending = None;
            } else if since.elapsed() > ANSWER_TIMEOUT {
                // the refusal came as a system message (level, class, mastery, …)
                self.gear.pending = None;
                warn!(item = obj, "equip refused");
                self.gear.refused.insert(obj, now);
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
        let owned: Vec<(u32, &ItemTemplate)> = self
            .world
            .inventory
            .iter()
            .filter(|(obj, _)| !self.world.equipped.contains_key(obj) && !self.gear.refused.contains_key(obj))
            .filter_map(|(&obj, &(item_id, _))| self.template(item_id).map(|t| (obj, t)))
            // (never in the air)
            .filter(|(_, t)| !(self.world.flying && is_wings(t)))
            .collect();
        let best = self.with_wearer(|w| w.best(owned.iter().copied()).map(|e| (e.object_id, e.slot, e.score, e.current, e.name.to_string())));
        if let Some((obj, bit, score, current, name)) = best {
            if bit == slot::WINGS {
                info!(item = %name, flight_time = score, worn = ?current, max_fp = self.world.max_fp, "putting on wings with more flight time");
            } else {
                info!(item = %name, slot = bit, score, ?current, "equipping");
            }
            self.start_equip(s, obj, bit, now)?;
        } else {
            self.stigma_step(s, now)?;
        }
        Ok(())
    }

    /// The quest reward (index into the list our class picks from, `Brain::reward_list`) that improves our gear most;
    /// 0 when none of them is wearable gear.
    pub(super) fn best_reward(&self, quest: u32) -> u16 {
        let Some(brain) = self.brain.as_ref() else { return 0 };
        let list = brain.reward_list(quest);
        pick_reward(list.iter().enumerate().filter_map(|(i, &item)| {
            let t = self.template(item)?;
            let (_, score, current) = self.with_wearer(|w| w.gain(t))?;
            Some((i as u16, is_wings(t), score - current.unwrap_or(0.0)))
        }))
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

    /// Old gear: an outdated weapon alone, or three outdated or empty slots; not one or two old
    /// pieces, nor below level 20.
    #[test]
    fn outdated_gear() {
        let all = |l: u8| [Some(l); MAIN_SLOTS.len()];
        assert!(!gear_outdated(40, &all(38)) && !gear_outdated(40, &all(31)) && gear_outdated(40, &all(30)));
        // the weapon counts alone, an empty hand too
        let mut worn = all(38);
        worn[0] = Some(25);
        assert!(gear_outdated(40, &worn));
        worn[0] = None;
        assert!(gear_outdated(40, &worn));
        // armour: two old pieces are normal, a third (here an empty slot) is not
        let mut worn = all(38);
        worn[1] = Some(26);
        worn[2] = Some(16);
        assert!(!gear_outdated(40, &worn));
        worn[6] = None;
        assert!(gear_outdated(40, &worn));
        // a new character's empty slots, and an item above our level
        assert!(!gear_outdated(19, &[None; MAIN_SLOTS.len()]) && gear_outdated(20, &[None; MAIN_SLOTS.len()]));
        assert!(!gear_outdated(25, &all(30)));
    }

    #[test]
    fn what_gear_may_cost() {
        assert_eq!((kinah_reserve(1), kinah_reserve(40)), (2000, 20_000));
        assert_eq!(gear_budget(120_000, 40), (70_000, 40_000));
        assert_eq!(gear_budget(20_000, 40), (0, 0), "the reserve stays");
        let offer = |id, slot, gain, behind, cost| GearOffer { id, slot, gain, behind, cost };
        let ids = |offers, budget| choose(offers, budget).iter().map(|o| o.id).collect::<Vec<_>>();
        let budget = (70_000, 40_000);
        // small change: the much better piece, not the cheapest; a huge price for little more: not
        assert_eq!(ids(vec![offer(1, slot::TORSO, 10.0, true, 500), offer(2, slot::TORSO, 100.0, true, 5000)], budget), [2]);
        assert_eq!(ids(vec![offer(1, slot::TORSO, 90.0, true, 5000), offer(2, slot::TORSO, 100.0, true, 60_000)], budget), [1]);
        // slots far behind first; the others only within their smaller share of what is left
        let both = |cost| vec![offer(1, slot::NECKLACE, 500.0, false, cost), offer(2, slot::PANTS, 50.0, true, 30_000)];
        assert_eq!(ids(both(10_000), budget), [2, 1]);
        assert_eq!(ids(both(10_001), budget), [2]);
        assert!(ids(vec![offer(1, slot::TORSO, 90.0, true, 70_001)], budget).is_empty());
    }

    /// The most flight time wins, a second is enough, nothing else counts; never skins, nor another race's or a
    /// higher level's.
    #[test]
    fn wings_by_flight_time() {
        let wings = |id, level, secs: f32, hp: f32| item(id, "WING", level, &[("FLY_TIME", secs), ("MAXHP", hp)]);
        let (worn, same, more) = (wings(1, 30, 88.0, 0.0), wings(2, 30, 88.0, 430.0), wings(3, 30, 89.0, 0.0));
        let (skin, high) = (item(4, "WING", 30, &[("MAXHP", 900.0)]), wings(5, 50, 90.0, 0.0));
        let theirs = ItemTemplate { race: Some("ASMODIANS".into()), ..wings(6, 30, 90.0, 0.0) };
        let best = |on: &[(u64, &ItemTemplate)], owned: &[&ItemTemplate]| wearing(46, &[], on, |w| w.best(owned.iter().map(|t| (t.id, *t))).map(|e| (e.object_id, e.slot)));
        assert_eq!(best(&[], &[&skin, &theirs, &high]), None);
        assert_eq!(best(&[], &[&skin, &worn]), Some((1, slot::WINGS)));
        assert_eq!(best(&[(slot::WINGS, &worn)], &[&same, &skin]), None);
        assert_eq!(best(&[(slot::WINGS, &worn)], &[&same, &more, &high]), Some((3, slot::WINGS)));
        assert_eq!(best(&[(slot::WINGS, &skin)], &[&worn]), Some((1, slot::WINGS)));
        // kept until we can wear them, if nothing we have is as good
        let later = |on: &[(u64, &ItemTemplate)], owned: &[&ItemTemplate]| wearing(46, &[], on, |w| w.wings_for_later(owned.iter().map(|t| (t.id, *t))));
        assert_eq!(later(&[(slot::WINGS, &worn)], &[&high, &theirs, &skin]), Some(5));
        let good = wings(7, 30, 90.0, 0.0);
        assert_eq!((later(&[(slot::WINGS, &good)], &[&high]), later(&[], &[&high, &good])), (None, None));
    }

    /// Against the server data: the wings of the missions from level 33 (24046) and 35 (14047), worn at once.
    #[test]
    fn wings_of_the_missions() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        for (quest, id, asmodian) in [(14047, 187000035, false), (24046, 187000036, true)] {
            let t = data.items.get(id).unwrap();
            assert!(data.quests.get(quest).unwrap().reward_item_ids("").any(|i| i == id), "{quest}");
            assert!(is_wings(t) && t.flight_time() == 50 && t.wearable_by(1, 35, asmodian), "{t:?}");
        }
    }

    /// Wings get what the other gear leaves of the money, and are a quest's reward only when nothing else helps.
    #[test]
    fn wings_come_after_other_gear() {
        let offer = |id, slot, gain, cost| GearOffer { id, slot, gain, behind: false, cost };
        let ids = |budget| choose(vec![offer(1, slot::WINGS, 70.0, 100), offer(2, slot::NECKLACE, 2.0, 900)], budget).iter().map(|o| o.id).collect::<Vec<_>>();
        assert_eq!((ids((0, 1000)), ids((0, 999)), ids((0, 500))), (vec![2, 1], vec![2], vec![1]));
        assert_eq!(pick_reward([(0, false, 0.0), (1, true, 50.0), (2, false, 3.0), (3, false, 7.0), (4, false, 7.0)].into_iter()), 3);
        assert_eq!(pick_reward([(0, false, -1.0), (1, true, 50.0)].into_iter()), 1);
        assert_eq!(pick_reward([(1, false, -1.0), (2, true, -5.0)].into_iter()), 0);
    }

    /// What waits in the cube or a gear quest gives counts as worn.
    #[test]
    fn upgrades_beat_what_is_coming() {
        let old = item(1, "CH_TORSO", 10, &[("PHYSICAL_DEFENSE", 50.0)]);
        let new = item(2, "CH_TORSO", 20, &[("PHYSICAL_DEFENSE", 90.0)]);
        let of = |coming: &[(u64, f32)], behind| wearing(26, &["CHAIN"], &[(slot::TORSO, &old)], |w| upgrades_for(w, [&new], &coming.iter().copied().collect(), behind));
        assert_eq!(of(&[], slot::TORSO), [Upgrade { item: 2, slot: slot::TORSO, gain: 40.0, behind: true, price: 0 }]);
        assert_eq!(of(&[(slot::TORSO, 60.0)], 0), [Upgrade { item: 2, slot: slot::TORSO, gain: 30.0, behind: false, price: 0 }]);
        assert!(of(&[(slot::TORSO, 90.0)], slot::TORSO).is_empty());
    }

    /// Against the server data: a level-40 ranger has far more pieces of level 20+ to wear than one
    /// broker search takes, and one visit's searches cover them all.
    #[test]
    fn real_upgrades_need_several_searches() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let knows = |m: &Mastery| matches!(m, Mastery::Armor(k) if k == "LEATHER");
        let weapon_ok = |t: &ItemTemplate| t.group == "BOW";
        let worn = |_: u64| None;
        let w = Wearer { class: 5, level: 40, asmodian: true, knows: &knows, dual: false, weapon_ok: &weapon_ok, worn: &worn };
        let n = upgrades_for(&w, data.items.items.values().filter(|t| t.tradeable() && t.price > 0 && t.level >= 20), &HashMap::new(), 0).len();
        let one = aion_proto::game::cm::BROKER_SEARCH_MAX_IDS;
        assert!(n > 3 * one && n < super::super::market::MAX_SEARCHES * one, "{n}");
    }

    /// A test item: `group` (`EARRING`, `CH_TORSO`, …) wearable from `level` by every class,
    /// with `mods` (`MAGICAL_RESIST`, `PHYSICAL_DEFENSE`, …).
    fn item(id: u32, group: &str, level: u8, mods: &[(&str, f32)]) -> ItemTemplate {
        ItemTemplate {
            id,
            name: format!("{group} {id}"),
            level,
            group: group.into(),
            race: None,
            restrict: [level; 17],
            restrict_max: None,
            weapon: None,
            modifiers: mods.iter().map(|(n, v)| (n.to_string(), *v)).collect(),
            price: 0,
            max_stack: 1,
            mask: 0,
            quality: "COMMON".into(),
            cname: String::new(),
            use_skill: None,
            use_delay_ms: 0,
            use_delay_id: 0,
            use_area: None,
            stigma: None,
            extra_inventory: None,
            coin_price: None,
        }
    }

    /// A level-`level` warrior (class 0, not magical) of the Elyos wearing `worn` (slot bit →
    /// item), with the armour masteries `armor` (`CHAIN`, …); `f` gets its `Wearer`.
    fn wearing<R>(level: u8, armor: &[&str], worn: &[(u64, &ItemTemplate)], f: impl FnOnce(&Wearer) -> R) -> R {
        let worn: HashMap<u64, &ItemTemplate> = worn.iter().copied().collect();
        let knows = |m: &Mastery| matches!(m, Mastery::Armor(k) if armor.contains(&k.as_str()));
        let weapon_ok = |_: &ItemTemplate| true;
        let worn_in = |b: u64| worn.get(&b).copied();
        f(&Wearer { class: 0, level, asmodian: false, knows: &knows, dual: false, weapon_ok: &weapon_ok, worn: &worn_in })
    }

    /// The owned item put on first: (its object id, the slot).
    fn first_pick(w: &Wearer, owned: &[(u32, &ItemTemplate)]) -> Option<(u32, u64)> {
        w.best(owned.iter().copied()).map(|e| (e.object_id, e.slot))
    }

    /// Earrings: a free ear first, then the other free one, then over the weaker pair; a worse one
    /// stays in the cube.
    #[test]
    fn earrings_fill_both_ears_then_replace_the_weaker() {
        let good = item(1, "EARRING", 20, &[("MAGICAL_RESIST", 60.0)]);
        let weak = item(2, "EARRING", 20, &[("MAGICAL_RESIST", 40.0)]);
        let better = item(3, "EARRING", 20, &[("MAGICAL_RESIST", 80.0)]);
        let worse = item(4, "EARRING", 20, &[("MAGICAL_RESIST", 30.0)]);
        assert_eq!(wearing(26, &[], &[], |w| first_pick(w, &[(10, &good)])), Some((10, slot::EARRING_LEFT)));
        assert_eq!(wearing(26, &[], &[(slot::EARRING_LEFT, &good)], |w| first_pick(w, &[(10, &good)])), Some((10, slot::EARRING_RIGHT)));
        let both: &[(u64, &ItemTemplate)] = &[(slot::EARRING_LEFT, &good), (slot::EARRING_RIGHT, &weak)];
        assert_eq!(wearing(26, &[], both, |w| first_pick(w, &[(10, &better)])), Some((10, slot::EARRING_RIGHT)));
        assert_eq!(wearing(26, &[], both, |w| first_pick(w, &[(10, &worse)])), None);
    }

    /// The necklace: worn when the neck is bare or it beats the one worn, not otherwise.
    #[test]
    fn necklace_when_better() {
        let necklace = item(1, "NECKLACE", 20, &[("MAGICAL_RESIST", 120.0)]);
        let old = item(2, "NECKLACE", 10, &[("MAGICAL_RESIST", 60.0)]);
        let best = item(3, "NECKLACE", 20, &[("MAGICAL_RESIST", 200.0)]);
        assert_eq!(wearing(26, &[], &[], |w| first_pick(w, &[(10, &necklace)])), Some((10, slot::NECKLACE)));
        assert_eq!(wearing(26, &[], &[(slot::NECKLACE, &old)], |w| first_pick(w, &[(10, &necklace)])), Some((10, slot::NECKLACE)));
        assert_eq!(wearing(26, &[], &[(slot::NECKLACE, &best)], |w| first_pick(w, &[(10, &necklace)])), None);
    }

    /// Every accessory goes to its own slot: rings (two), belt, helmet.
    #[test]
    fn rings_belt_and_helmet() {
        let ring = item(1, "RING", 20, &[("MAGICAL_RESIST", 50.0)]);
        let belt = item(2, "BELT", 20, &[("MAXHP", 200.0)]);
        let helmet = item(3, "HEAD", 20, &[("PHYSICAL_DEFENSE", 40.0)]);
        assert_eq!(wearing(26, &[], &[], |w| first_pick(w, &[(10, &belt)])), Some((10, slot::WAIST)));
        assert_eq!(wearing(26, &[], &[], |w| first_pick(w, &[(10, &helmet)])), Some((10, slot::HELMET)));
        assert_eq!(wearing(26, &[], &[(slot::RING_LEFT, &ring)], |w| first_pick(w, &[(10, &ring)])), Some((10, slot::RING_RIGHT)));
    }

    /// Armour: a better piece goes on, one of a kind we have no mastery for doesn't.
    #[test]
    fn armor_when_better_and_mastered() {
        let old = item(1, "CH_TORSO", 10, &[("PHYSICAL_DEFENSE", 50.0)]);
        let chain = item(2, "CH_TORSO", 20, &[("PHYSICAL_DEFENSE", 90.0)]);
        let plate = item(3, "PL_TORSO", 20, &[("PHYSICAL_DEFENSE", 150.0)]);
        let pants = item(4, "CH_PANTS", 20, &[("PHYSICAL_DEFENSE", 70.0)]);
        let worn: &[(u64, &ItemTemplate)] = &[(slot::TORSO, &old)];
        assert_eq!(wearing(26, &["CHAIN"], worn, |w| first_pick(w, &[(10, &chain)])), Some((10, slot::TORSO)));
        assert_eq!(wearing(26, &["CHAIN"], worn, |w| first_pick(w, &[(10, &plate)])), None, "no plate mastery");
        assert_eq!(wearing(26, &["CHAIN", "PLATE"], worn, |w| first_pick(w, &[(10, &plate)])), Some((10, slot::TORSO)));
        assert_eq!(wearing(26, &[], worn, |w| first_pick(w, &[(10, &pants)])), None, "no chain mastery");
        assert_eq!(wearing(26, &["CHAIN"], &[], |w| first_pick(w, &[(10, &pants)])), Some((10, slot::PANTS)));
        // the worn piece is no upgrade over itself
        assert_eq!(wearing(26, &["CHAIN"], worn, |w| first_pick(w, &[(10, &old)])), None);
    }

    /// Not before its level, not of the other race; with several, the biggest gain first.
    #[test]
    fn level_race_and_the_biggest_gain() {
        let high = item(1, "EARRING", 30, &[("MAGICAL_RESIST", 60.0)]);
        assert_eq!(wearing(26, &[], &[], |w| first_pick(w, &[(10, &high)])), None);
        assert_eq!(wearing(30, &[], &[], |w| first_pick(w, &[(10, &high)])), Some((10, slot::EARRING_LEFT)));
        let mut asmodian = item(2, "NECKLACE", 20, &[("MAGICAL_RESIST", 60.0)]);
        asmodian.race = Some("ASMODIANS".into());
        assert_eq!(wearing(26, &[], &[], |w| first_pick(w, &[(10, &asmodian)])), None);
        // an earring gains 24, the torso 90: the torso first, the earring at the next look
        let earring = item(3, "EARRING", 20, &[("MAGICAL_RESIST", 60.0)]);
        let torso = item(4, "CH_TORSO", 20, &[("PHYSICAL_DEFENSE", 90.0)]);
        assert_eq!(wearing(26, &["CHAIN"], &[], |w| first_pick(w, &[(10, &earring), (11, &torso)])), Some((11, slot::TORSO)));
    }

    /// Against the server data: real earrings and a necklace go on, at their level.
    #[test]
    fn real_accessories_are_worn() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let earrings = data.items.get(120000014).unwrap(); // Cultivator's Earrings, level 26
        let necklace = data.items.get(121000021).unwrap(); // Heiron Necklace, level 41
        assert_eq!((earrings.group.as_str(), necklace.group.as_str()), ("EARRING", "NECKLACE"));
        assert_eq!(wearing(26, &[], &[], |w| first_pick(w, &[(10, earrings)])), Some((10, slot::EARRING_LEFT)));
        assert_eq!(wearing(41, &[], &[(slot::EARRING_LEFT, earrings)], |w| first_pick(w, &[(10, earrings), (11, necklace)])), Some((11, slot::NECKLACE)));
        assert_eq!(wearing(40, &[], &[], |w| first_pick(w, &[(11, necklace)])), None, "level 41");
    }

    #[test]
    fn shield_and_off_hand_weapon_dont_take_turns() {
        let sword = item(1, "SWORD", 10, &[("PHYSICAL_ATTACK", 20.0)]);
        let spare = item(2, "SWORD", 10, &[("PHYSICAL_ATTACK", 20.0)]);
        let shield = item(3, "SHIELD", 10, &[("PHYSICAL_DEFENSE", 50.0), ("BLOCK", 300.0)]);
        let great = item(4, "GREATSWORD", 10, &[("PHYSICAL_ATTACK", 22.0)]);
        let knows = |_: &Mastery| true;
        let weapon_ok = |_: &ItemTemplate| true;
        // a dual wielder with two swords: the shield stays in the cube (TODO 34.19)
        let two = |b: u64| match b {
            slot::MAIN_HAND => Some(&sword),
            slot::SUB_HAND => Some(&spare),
            _ => None,
        };
        let w = Wearer { class: 0, level: 20, asmodian: false, knows: &knows, dual: true, weapon_ok: &weapon_ok, worn: &two };
        assert_eq!(w.gain(&shield), None);
        // sword and shield: a greatsword a bit better than the sword alone doesn't beat both
        let with_shield = |b: u64| match b {
            slot::MAIN_HAND => Some(&sword),
            slot::SUB_HAND => Some(&shield),
            _ => None,
        };
        let w = Wearer { dual: false, worn: &with_shield, ..w };
        assert_eq!(first_pick(&w, &[(4, &great)]), None);
    }

    /// A bow over two better daggers for a Ranger, never back; and a worn two-hander counts once.
    #[test]
    fn a_ranger_wears_a_bow() {
        let bow = |id, attack| item(id, "BOW", 20, &[("PHYSICAL_ATTACK", attack)]);
        let dagger = |id, attack| item(id, "DAGGER", 20, &[("PHYSICAL_ATTACK", attack)]);
        let (poor, better, held, great) = (bow(1, 50.0), bow(2, 60.0), dagger(3, 60.0), dagger(4, 500.0));
        let knows = |_: &Mastery| true;
        let weapon_ok = |_: &ItemTemplate| true;
        let daggers = |b: u64| (b & (slot::MAIN_HAND | slot::SUB_HAND) != 0).then_some(&held);
        let bows = |b: u64| (b & (slot::MAIN_HAND | slot::SUB_HAND) != 0).then_some(&poor);
        let w = Wearer { class: RANGER, level: 20, asmodian: false, knows: &knows, dual: true, weapon_ok: &weapon_ok, worn: &daggers };
        assert_eq!(first_pick(&w, &[(1, &poor)]), Some((1, slot::MAIN_HAND)));
        assert_eq!(first_pick(&Wearer { class: 4, ..w }, &[(1, &poor)]), None);
        let w = Wearer { class: RANGER, level: 20, asmodian: false, knows: &knows, dual: true, weapon_ok: &weapon_ok, worn: &bows };
        assert!(w.gain(&great).is_none());
        assert_eq!(w.gain(&better).unwrap().2, Some(poor.score(false)));
        assert_eq!(first_pick(&w, &[(2, &better)]), Some((2, slot::MAIN_HAND)));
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
