//! Bags: selling loot to merchants before the cube fills up, restocking potions while there, and
//! throwing away junk when no merchant is reachable.
//!
//! The cube holds 27 stacks (`StorageType.CUBE`, + 9 per expansion, which bots don't buy); every
//! item but kinah, what is worn and what goes to the special (quest) cube (`<inventory id>` 1/2)
//! takes one. When the server says the cube is full (STR_MSG_FULL_INVENTORY on a purchase) we
//! believe it over our count, and make room with less kept back: only what active quests need,
//! quest items, stigmas, gear upgrades and the potions we drink. Selling (retail): CM_SHOW_DIALOG → the merchant's
//! page → CM_DIALOG_SELECT SELL (3) → SM_SELL_ITEM → CM_BUY_ITEM action 1 with item object ids
//! (`TradeService.performSellToShop`: SELLABLE items only, at most 36 rows). Buying then: BUY (2)
//! → SM_TRADELIST → CM_BUY_ITEM action 13 with item ids. Discarding: CM_DELETE_ITEM (BREAKABLE
//! items only).
//!
//! What goes first when something has to (`Tier`; the user, 2026-12-23: drop rates are high, so throw
//! away the least and go on playing): common material drops, then potions too weak for our level,
//! then the rest by value. Armour, weapons, accessories and spare stigmas are what sells: they go to
//! a merchant or the broker, and are thrown away only when nothing else is left and no sale is
//! possible.
//!
//! The server buys only so much from an account each day (`SellLimit`: 12 million kinah at level
//! 41-55, until its midnight; `PlayerLimitService`). It names what is left (`MSG_SELL_LIMIT`) and
//! stops at the first row that is too dear. From then on only what fits is sold, no trips are made
//! for a few stacks, and room is made by throwing away, ordinary gear too (the user, 2027-01-01).
//!
//! Items for the broker (`market::broker_worthy`) are held back from the merchant, the
//! `BROKER_HOLD` most valuable ones, until a broker visit lists them.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aion_client::{ClientError, Session};
use aion_data::{is_magical_class, uses_mana, Buff, Consumable, ItemTemplate, QuestRace};
use aion_proto::game::cm::{self, dialog_action};
use aion_proto::game::opcodes::sm;
use aion_proto::game::sm::{quest_status, ServerPacket};
use aion_proto::game::types::{Position, Race};
use tracing::{debug, info, warn};

use super::market::broker_worthy;
use super::jobs::{Ask, JobKind};
use super::{Bot, Goal, State};

pub(super) const KINAH: u32 = 182_400_001;
const CUBE_SLOTS: usize = 27;
/// Go and sell with this few slots left, or with `NEAR_FREE` when a merchant is `NEAR` anyway.
pub(super) const LOW_FREE: usize = 4;
pub(super) const NEAR_FREE: usize = 12;
pub(super) const NEAR: f32 = 40.0;
/// No merchant to sell to and this few slots left: throw away junk until `DISCARD_TO` are free.
const DISCARD_AT: usize = 2;
const DISCARD_TO: usize = 5;
/// On a quest, a shop this far away (or nearer) is worth a detour; farther ones wait for the quest
/// to be handed in (2026-11-27: 170 of 270 trips broke off quest work, one 1.5 km for one stack).
pub(super) const ERRAND_DETOUR: f32 = 100.0;
/// On a quest with this few slots left and no shop within the detour: throw away the least valuable
/// until `ROOM_TARGET` are free.
const ROOM_MIN: usize = 2;
const ROOM_TARGET: usize = 4;
/// After a quest is handed in, errands may take us across the map for this long.
const ERRAND_WINDOW: Duration = Duration::from_secs(60);
/// Potions to carry of each kind (HP, and MP for casters); restock below `RESTOCK_BELOW`.
const POTIONS: u64 = 20;
const RESTOCK_BELOW: u64 = 10;
/// Wind serums to carry (not counting Divine ones), from this level.
const SERUMS: u64 = 3;
pub(super) const SERUMS_FROM: u8 = 30;
/// Stacks kept for the broker at most; past that the merchant gets them.
const BROKER_HOLD: usize = 6;
/// Kinah kept back from potion buying (travel, binding).
const KINAH_RESERVE: u64 = 1000;
const ANSWER_TIMEOUT: Duration = Duration::from_secs(6);
const RETRY_MERCHANT_AFTER: Duration = Duration::from_secs(10 * 60);
/// The way to the merchant is too dangerous (`danger`): this many others are looked at (a path search
/// each), at most this much farther.
const OTHER_MERCHANTS: usize = 2;
const OTHER_FARTHER: f32 = 1000.0;
const PLAN_FOR: Duration = Duration::from_secs(10 * 60);
/// After a sale, passing a merchant isn't reason enough to sell again for this long (what is
/// left either isn't worth a slot or the server's sell limit holds it back).
const NEAR_AGAIN_AFTER: Duration = Duration::from_secs(10 * 60);
/// This many deaths on the way to merchants of a map within `TRIP_DEATH_WINDOW`: no more trips there
/// for `NO_TRIPS_FOR`, room is made by throwing away (567, 517 and 549 died 44 times between them on
/// one 700-900 m way in Beluslan, sold nothing, and never got to a quest, 2026-12-23).
const TRIP_DEATHS: usize = 2;
const TRIP_DEATH_WINDOW: Duration = Duration::from_secs(30 * 60);
const NO_TRIPS_FOR: Duration = Duration::from_secs(60 * 60);
/// STR_MSG_FULL_INVENTORY (`TradeService.buyFromShop`: fewer free cube slots than the items need).
pub(super) const MSG_FULL_INVENTORY: u32 = 1300762;
/// STR_MSG_DAY_CANNOT_SELL_NPC: the next row is dearer than what is left of the daily sell limit (%0).
const MSG_SELL_LIMIT: u32 = 1400938;
/// What merchants pay of an item's price, in percent (`gameserver.prices.vendor.sellmod`).
const SELL_PERCENT: u64 = 20;
/// With the sell limit reached, a trip is made only for this many stacks that still fit in it (for one
/// when we need the fare).
const LIMITED_STACKS: usize = 5;
/// The rows the limit let through are gone this long after its message.
const LIMIT_SETTLE: Duration = Duration::from_secs(1);
/// After the server said the cube is full, it counts as full (and kept items are fewer) until a
/// sale or discard frees a slot, or this long.
const SERVER_FULL_FOR: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, Copy, PartialEq)]
struct Merchant {
    npc: u32,
    spot: Position,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SellStage {
    /// CM_SHOW_DIALOG sent, waiting for the merchant's page.
    Dialog,
    /// SELL pressed, waiting for SM_SELL_ITEM.
    List,
    /// CM_BUY_ITEM (sell) sent, waiting for the items to go.
    Sold,
    /// BUY pressed, waiting for SM_TRADELIST.
    BuyList,
    /// CM_BUY_ITEM (buy) sent, waiting for the potions.
    Bought,
}

/// Rows sent to the merchant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Offer {
    rows: usize,
    /// Taken off the daily limit for them (0 without one).
    reward: u64,
    /// The second offer of this sale: there is no third.
    again: bool,
    /// The first offer freed slots.
    sold_before: bool,
}

#[derive(Debug, Default)]
pub(super) struct BagPlan {
    pending: Option<(Merchant, Instant)>,
    /// Merchants that didn't work: npc → when.
    /// By NPC and spot: some stand elsewhere at another hour.
    failed: HashMap<(u32, (i32, i32)), Instant>,
    /// Sales in a row that freed nothing.
    failed_sales: u32,
    /// The server's daily sell limit, once it said so: kinah left, and when it starts anew.
    sell_limit: Option<(u64, Instant)>,
    /// It said so about the last offer: what still fits is offered once more.
    limit_hit: bool,
    /// What we offered last in this sale.
    offer: Offer,
    /// Testing (`--sell-first`): sell at the nearest merchant right away.
    test: bool,
    /// What we are buying at the merchant (item id, count).
    buying: Vec<(u32, u64)>,
    last_sale: Option<Instant>,
    /// Deaths on sale trips: (map, when).
    trip_deaths: Vec<(u32, Instant)>,
    /// Maps whose merchants cost too many deaths → until when only one right here will do.
    no_trips: HashMap<u32, Instant>,
    /// When the server last said the cube is full.
    server_full: Option<Instant>,
    /// How dangerous the ways to merchants and brokers are (`danger`).
    pub(super) ways: super::danger::Ways,
    /// When we last handed in a quest (`ERRAND_WINDOW`).
    pub(super) quest_done_at: Option<Instant>,
}

impl BagPlan {
    pub(super) fn new(test: bool) -> Self {
        Self { test, ..Default::default() }
    }

    /// A trip belongs to the map it was planned on (`Bot::plans_map`).
    pub(super) fn drop_plan(&mut self) {
        self.pending = None;
    }

    /// A sale is planned (`jobs`).
    pub(super) fn busy(&self) -> bool {
        self.pending.is_some()
    }

    /// We died on a sale trip on `map`. True when that ends the trips there for a while.
    fn trip_death(&mut self, map: u32, now: Instant) -> bool {
        self.trip_deaths.retain(|(_, t)| now.duration_since(*t) < TRIP_DEATH_WINDOW);
        self.trip_deaths.push((map, now));
        if self.trip_deaths.iter().filter(|(m, _)| *m == map).count() < TRIP_DEATHS {
            return false;
        }
        self.trip_deaths.retain(|(m, _)| *m != map);
        self.no_trips.insert(map, now + NO_TRIPS_FOR);
        self.pending = None;
        true
    }

    pub(super) fn trips_off(&self, map: u32, now: Instant) -> bool {
        self.no_trips.get(&map).is_some_and(|until| now < *until)
    }

    /// A sale ended within `within`: the warehouse keeper next door is worth a look (`warehouse`).
    pub(super) fn just_sold(&self, within: Duration) -> bool {
        self.last_sale.is_some_and(|t| t.elapsed() < within)
    }

    /// What merchants still buy from us today; `None`: no limit met since the last reset.
    fn limit_left(&self, now: Instant) -> Option<u64> {
        self.sell_limit.filter(|(_, until)| now < *until).map(|(left, _)| left)
    }

    /// Rows worth `reward` go to the merchant: that much less is left.
    fn spend_limit(&mut self, reward: u64) {
        if let Some((left, _)) = &mut self.sell_limit {
            *left = left.saturating_sub(reward);
        }
    }

    /// The last offer is over; `freed`: it freed slots. Whether the daily limit is why it didn't.
    fn offer_over(&mut self, freed: bool, now: Instant) -> bool {
        let limited = self.limit_hit || (self.offer.rows == 0 && self.limit_left(now).is_some());
        if !freed {
            if self.limit_hit && self.offer.again && self.offer.rows > 0 {
                // (it refused what fits by our count: this server pays more than `SELL_PERCENT`. No more
                // trips for it until the reset)
                self.spend_limit(u64::MAX);
            } else if !self.limit_hit {
                // (nothing was sold: that much is still left. A limit message has the right number already)
                if let Some((left, _)) = &mut self.sell_limit {
                    *left = left.saturating_add(self.offer.reward);
                }
            }
        }
        self.limit_hit = false;
        limited
    }

    /// A slot was freed (an item stored): what the server said about a full cube is over.
    pub(super) fn slot_freed(&mut self) {
        self.server_full = None;
        self.failed_sales = 0;
    }
}

/// In which order stacks are thrown away when room is short: the first ones first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Tier {
    /// Common materials and monster junk.
    Material,
    /// Potions weaker than those worth carrying at our level.
    WeakPotion,
    Other,
    /// Weapons, armour, accessories and stigmas a merchant or the broker takes: kept to sell.
    Gear,
}

/// The tier of an item. `weak_potion`: we carry better ones (`potions_to_keep`).
fn tier(t: &ItemTemplate, weak_potion: bool) -> Tier {
    // (by group, and by id where the server's data has none: 100-125 is all worn gear)
    let worn = t.gear().is_some() || t.is_stigma() || matches!(t.id / 1_000_000, 100..=125);
    if worn && (t.sellable() || t.tradeable()) {
        Tier::Gear
    } else if weak_potion {
        Tier::WeakPotion
    } else if t.rarity() <= 1 && matches!(t.id / 1_000_000, 152 | 182) && t.group != "RECIPE" {
        Tier::Material
    } else {
        Tier::Other
    }
}

/// One stack in the cube, as the bag rules see it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Stack {
    pub(super) object_id: u32,
    pub(super) item_id: u32,
    pub(super) count: u64,
    pub(super) price: u64,
    sellable: bool,
    breakable: bool,
    keep: bool,
    /// Why it is kept.
    pub(super) why: Option<&'static str>,
    /// Worth more on the broker than at the merchant.
    pub(super) broker: bool,
    /// What it is worth to us (`item_value`): what to keep when room is short.
    pub(super) value: u64,
    /// Rarer than common (`quality_factor` > 1): never thrown away to make room on the way.
    pub(super) rare: bool,
    /// When it goes, if something has to.
    pub(super) tier: Tier,
}

/// Stacks to throw away so better drops fit (`Bot::room_for_loot`), and the drops (by position)
/// that stay on the corpse: `drops` are the values of the drops that need a slot of their own; with
/// `free` slots the best of them fit, each one more takes the slot of the first stack in throwing
/// order (`to_discard`) worth less than it. Gear gives way only when there is nothing else.
fn room_for_drops(stacks: &[Stack], free: usize, drops: &[u64]) -> (Vec<u32>, Vec<usize>) {
    let mut order: Vec<usize> = (0..drops.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(drops[i]));
    let mut ours: Vec<&Stack> = discardable(stacks);
    let (mut out, mut left) = (Vec::new(), Vec::new());
    for i in order.into_iter().skip(free) {
        let only_gear = ours.iter().all(|s| s.tier == Tier::Gear);
        match ours.iter().position(|s| s.value < drops[i] && (only_gear || s.tier != Tier::Gear)) {
            Some(at) => out.push(ours.remove(at).object_id),
            None => left.push(i),
        }
    }
    (out, left)
}

/// Stacks to throw away on the way (`make_room`): common and junk ones only, never gear (it is
/// for sale), in throwing order.
fn to_drop_on_the_way(stacks: &[Stack], need: usize) -> Vec<u32> {
    discardable(stacks).into_iter().filter(|s| !s.rare && s.tier != Tier::Gear).take(need).map(|s| s.object_id).collect()
}

/// How much rarer is worth more than the merchant price says (`quality`): a rare drop is kept over
/// a stack of common ones, a mythic over almost anything.
pub(super) fn quality_factor(quality: &str) -> f64 {
    match quality {
        "JUNK" => 0.5,
        "RARE" => 3.0,
        "LEGEND" => 8.0,
        "UNIQUE" => 20.0,
        "EPIC" => 50.0,
        "MYTHIC" => 100.0,
        _ => 1.0,
    }
}

/// What `count` of an item are worth to us: merchant price x count x rarity, twice that for what
/// sells on the broker.
pub(super) fn item_value(price: u64, count: u64, quality: &str, broker: bool) -> u64 {
    let v = price.max(1) as f64 * count as f64 * quality_factor(quality) * if broker { 2.0 } else { 1.0 };
    v.min(u64::MAX as f64) as u64
}

/// Whether a sale is wanted: few slots left, or a merchant passed (`near`: within `NEAR`, not just
/// sold) with some filled, or no room and nothing left to throw away (`stuck`). When it may set
/// out is the job schedule's call (`jobs`: after the quest, or a detour, or overdue).
pub(super) fn sell_wanted(test: bool, free: usize, near: bool, stuck: bool) -> bool {
    test || (near && free <= NEAR_FREE) || free <= LOW_FREE || (free == 0 && stuck)
}

/// Potion kinds of each sort (`Consumable` HP, MP, HP+MP) worth a slot.
const POTION_KINDS: usize = 2;

/// The highest level of potions made for `level`: they come every 10 levels, the first at 10
/// (level isn't required to drink one, TODO 34.4).
fn potion_tier(level: u8) -> u8 {
    level.max(10) / 10 * 10
}

/// Whether a potion suits our level: drinkable, and of our own tier or the one below (at 42: levels
/// 30 and 40). Older ones hardly heal (2026-12-23: 46 of the 62 potions drunk at level 40+ were
/// Minor Life Potions, 37 HP every 2 s for a bot with thousands).
fn potion_suits(item_level: u8, level: u8) -> bool {
    item_level <= level.max(10) && item_level + 10 >= potion_tier(level)
}

/// About how much a potion heals in its first 6 s, to rank them: in a losing fight that is what
/// counts (2026-12-23: most deaths came seconds after the potion). From the skills behind the items:
/// `potion_*` (serums, panaceas) heal at once, `remedy_*` (potions, elixirs) a tenth of that at
/// once and again every 2 s for 20 s; the shops' own (`shop_*`) are a fifth weaker, the Abyss ones
/// (`potion_a_*`) 1.6 times as strong. The numbers are for HP; mana potions rank the same way.
pub(super) fn potion_strength(cname: &str, level: u8) -> u32 {
    const SERUM: [u32; 7] = [340, 610, 890, 1160, 1410, 1940, 2270];
    const REMEDY_TICK: [u32; 7] = [37, 67, 97, 127, 154, 212, 248];
    let tier = (level as usize / 10).clamp(1, 7) - 1;
    let c = cname.to_ascii_lowercase();
    let (c, shop) = match c.strip_prefix("shop_") {
        Some(rest) => (rest, true),
        None => (c.as_str(), false),
    };
    let heal = if c.starts_with("remedy_") {
        REMEDY_TICK[tier] * 4
    } else if c.starts_with("potion_a_") {
        SERUM[tier] * 8 / 5
    } else {
        SERUM[tier]
    };
    if shop {
        heal * 4 / 5
    } else {
        heal
    }
}

/// A stack of potions, as `potions_to_keep` and `potions_held` weigh it.
#[derive(Debug, Clone, Copy)]
struct Potion {
    item: u32,
    sort: Consumable,
    level: u8,
    strength: u32,
    count: u64,
}

impl Potion {
    /// `None`: not one for HP or MP.
    fn of(t: &ItemTemplate, count: u64) -> Option<Self> {
        let sort = t.consumable().filter(|c| matches!(c, Consumable::Hp | Consumable::Mp | Consumable::HpMp))?;
        Some(Self { item: t.id, sort, level: t.level, strength: potion_strength(&t.cname, t.level), count })
    }
}

/// Of the potions we hold, the ones to keep: per sort the `POTION_KINDS` strongest we can drink at
/// `level` (`consumables` drinks the strongest), but outgrown ones only while there are fewer than
/// `RESTOCK_BELOW` that suit us (a weak potion is better than none). The rest, and the ones not
/// drinkable yet, go to the merchant or are thrown away.
fn potions_to_keep(level: u8, held: impl Iterator<Item = Potion>) -> HashSet<u32> {
    let mut by_sort: HashMap<Consumable, Vec<Potion>> = HashMap::new();
    for p in held.filter(|p| p.level <= level.max(10)) {
        by_sort.entry(p.sort).or_default().push(p);
    }
    let mut keep = HashSet::new();
    for mut rows in by_sort.into_values() {
        let suiting: u64 = rows.iter().filter(|p| potion_suits(p.level, level)).map(|p| p.count).sum();
        rows.retain(|p| suiting < RESTOCK_BELOW || potion_suits(p.level, level));
        rows.sort_unstable_by_key(|p| std::cmp::Reverse((p.strength, p.item)));
        rows.dedup_by_key(|p| p.item);
        keep.extend(rows.into_iter().take(POTION_KINDS).map(|p| p.item));
    }
    keep
}

/// How many potions of a sort count as stock when a merchant offers one of `offered` strength: those
/// that suit our level, and any at least as good as the offer (or a shop with only outgrown ones
/// would sell us 20 more at every visit).
fn potions_held(level: u8, sort: Consumable, offered: u32, held: impl Iterator<Item = Potion>) -> u64 {
    held.filter(|p| p.sort == sort && p.level <= level.max(10) && (potion_suits(p.level, level) || p.strength >= offered)).map(|p| p.count).sum()
}

/// A stack of wind serums.
#[derive(Debug, Clone, Copy)]
pub(super) struct Serum {
    item: u32,
    /// One for abyss points: another cooldown than the others, kept when found and never bought.
    pub(super) divine: bool,
    /// Flight time it gives back.
    pub(super) secs: u32,
    count: u64,
}

impl Serum {
    /// `None`: not a wind serum.
    pub(super) fn of(data: &aion_data::GameData, t: &ItemTemplate, count: u64) -> Option<Self> {
        if t.consumable() != Some(Consumable::FlightTime) {
            return None;
        }
        let (skill, level) = t.use_skill?;
        let secs = data.skills.get(u16::try_from(skill).ok()?)?.flight_refill(level)?;
        Some(Self { item: t.id, divine: t.cname.to_ascii_lowercase().starts_with("potion_a_"), secs, count })
    }
}

/// Of the wind serums we hold, the ones to keep: the strongest until there are `SERUMS`, and the Divine ones.
fn serums_to_keep(mut held: Vec<Serum>) -> HashSet<u32> {
    held.sort_unstable_by_key(|s| std::cmp::Reverse((s.secs, s.item)));
    let mut have = 0;
    held.iter()
        .filter(|s| {
            let keep = s.divine || have < SERUMS;
            have += if s.divine { 0 } else { s.count };
            keep
        })
        .map(|s| s.item)
        .collect()
}

/// How many more serums of `secs` to get: weaker ones don't count, so a better kind is still bought.
pub(super) fn serums_short(held: &[Serum], secs: u32) -> u64 {
    SERUMS.saturating_sub(held.iter().filter(|s| !s.divine && s.secs >= secs).map(|s| s.count).sum())
}

/// A stigma one of whose skill groups we wear already: `spare_stigmas` never puts it on (it was
/// `all` here, so a two-group stigma half worn was kept for good, TODO 34.33).
fn worn(t: &ItemTemplate, worn_groups: &[String]) -> bool {
    t.stigma.as_ref().is_some_and(|s| s.groups.iter().any(|g| worn_groups.contains(g)))
}

fn spot_key(p: &Position) -> (i32, i32) {
    (p.x as i32, p.y as i32)
}

/// The broker stacks held for the next broker visit: the `most` most valuable.
fn held(stacks: &[Stack], most: usize) -> HashSet<u32> {
    let mut rows: Vec<&Stack> = stacks.iter().filter(|s| s.broker && !s.keep).collect();
    rows.sort_by_key(|s| std::cmp::Reverse(s.price * s.count));
    rows.into_iter().take(most).map(|s| s.object_id).collect()
}

/// Rows to sell: what isn't kept or among the `hold` stacks held for the broker, and the merchant takes, dearest first
/// (the server stops at 36).
fn to_sell(stacks: &[Stack], hold: usize) -> Vec<(u32, u64)> {
    let hold = held(stacks, hold);
    let mut rows: Vec<&Stack> = stacks.iter().filter(|s| !s.keep && s.sellable && s.price > 0 && !hold.contains(&s.object_id)).collect();
    rows.sort_by_key(|s| std::cmp::Reverse(s.price * s.count));
    rows.into_iter().take(36).map(|s| (s.object_id, s.count)).collect()
}

/// What a merchant pays for `count` of an item (`PricesService.getSellReward`, rounded per piece).
fn sell_reward(price: u64, count: u64) -> u64 {
    (price * SELL_PERCENT / 100).saturating_mul(count)
}

/// Of the rows to sell, those that fit together in what is left of the daily limit, and what they
/// bring. The server stops at the first one that doesn't, whatever comes after it.
fn within_limit(stacks: &[Stack], rows: Vec<(u32, u64)>, left: u64) -> (Vec<(u32, u64)>, u64) {
    let mut sum = 0u64;
    let rows = rows
        .into_iter()
        .filter(|&(object_id, count)| {
            let reward = stacks.iter().find(|s| s.object_id == object_id).map_or(0, |s| sell_reward(s.price, count));
            let fits = reward <= left - sum;
            sum += if fits { reward } else { 0 };
            fits
        })
        .collect();
    (rows, sum)
}

/// Seconds until the next midnight of a clock `offset` seconds ahead of UTC.
fn secs_to_midnight(unix: u64, offset: i32) -> u64 {
    const DAY: i64 = 24 * 60 * 60;
    (DAY - (unix as i64 + i64::from(offset)).rem_euclid(DAY)) as u64
}

/// What may be thrown away (not kept, breakable), in the order it goes: gear last, before it what
/// is held for the broker, else by `Tier` and then the least valuable first (`Stack::value`: rarity
/// counts).
fn discardable(stacks: &[Stack]) -> Vec<&Stack> {
    let hold = held(stacks, BROKER_HOLD);
    let mut rows: Vec<&Stack> = stacks.iter().filter(|s| !s.keep && s.breakable).collect();
    rows.sort_by_key(|s| (s.tier == Tier::Gear, hold.contains(&s.object_id), s.tier, s.value));
    rows
}

/// Stacks to throw away to get up to `need` slots back. With nothing but gear left, the least
/// valuable piece alone, and only when `gear` says that no sale is possible and the cube is full.
/// Rare stacks only when `rare` says that no sale is coming.
fn to_discard(stacks: &[Stack], need: usize, gear: bool, rare: bool) -> Vec<u32> {
    let rows = discardable(stacks);
    let junk: Vec<u32> = rows.iter().filter(|s| s.tier != Tier::Gear && (rare || !s.rare)).take(need).map(|s| s.object_id).collect();
    if junk.is_empty() && gear {
        return rows.first().filter(|_| need > 0).map(|s| s.object_id).into_iter().collect();
    }
    junk
}

/// `to_discard` while merchants would buy but for the daily sell limit: rare stacks and the `hold` best
/// for the broker, who still takes them, stay until the ordinary ones and then the gear are gone (`gear`: the cube
/// is full).
fn to_discard_at_limit(stacks: &[Stack], need: usize, gear: bool, hold: usize) -> Vec<u32> {
    let hold = held(stacks, hold);
    let rows: Vec<&Stack> = discardable(stacks).into_iter().filter(|s| !hold.contains(&s.object_id)).collect();
    let junk: Vec<u32> = rows.iter().filter(|s| s.tier != Tier::Gear && !s.rare).take(need).map(|s| s.object_id).collect();
    if junk.is_empty() && gear && need > 0 {
        return rows.iter().find(|s| s.tier == Tier::Gear).or(rows.first()).map(|s| s.object_id).into_iter().collect();
    }
    junk
}

/// Buff scrolls worth keeping (and reading) for a class: those for fights, and running scrolls for
/// long walks (`run_scroll_step`).
pub(super) fn buffs_for(magical: bool) -> &'static [Buff] {
    if magical {
        &[Buff::CastSpeed, Buff::MagicalAttack, Buff::Defence, Buff::RunSpeed]
    } else {
        &[Buff::AttackSpeed, Buff::PhysicalAttack, Buff::Defence, Buff::RunSpeed]
    }
}

/// How many to buy to get from `have` to `POTIONS`, with what we can spend at `price` each.
fn potions_to_buy(have: u64, price: u64, spend: u64) -> u64 {
    if have >= RESTOCK_BELOW || price == 0 {
        return 0;
    }
    (POTIONS - have).min(spend / price)
}

impl Bot<'_> {
    /// Stacks taking cube slots (not kinah, not worn, not in the special cube).
    pub(super) fn cube_stacks(&self) -> impl Iterator<Item = (u32, u32, u64)> + '_ {
        let items = self.brain.as_ref().map(|b| &b.data().items);
        self.world
            .inventory
            .iter()
            .filter(|(obj, (item, _))| *item != KINAH && !self.world.equipped.contains_key(obj))
            .filter(move |(_, (item, _))| !items.and_then(|d| d.get(*item)).is_some_and(|t| t.special_cube()))
            .map(|(o, (i, n))| (*o, *i, *n))
    }

    pub(super) fn free_slots(&self) -> usize {
        CUBE_SLOTS.saturating_sub(self.cube_stacks().count())
    }

    /// Items the active quests may still need: what they collect, hand out, use or drop.
    pub(super) fn quest_items(&self) -> HashSet<u32> {
        let Some(brain) = self.brain.as_ref() else { return HashSet::new() };
        let data = brain.data();
        self.world
            .quests
            .values()
            .filter(|q| matches!(q.status, quest_status::START | quest_status::REWARD))
            .filter_map(|q| data.quests.get(q.quest_id))
            .flat_map(|t| {
                t.collect.iter().map(|(i, _)| *i).chain(t.work_items.iter().copied()).chain(t.drops.iter().map(|d| d.item)).chain(t.script.use_items.iter().copied()).chain(t.script.get_items.iter().copied()).chain(t.script.equip_items.iter().copied()).chain(t.step_buys.iter().map(|(i, _)| *i))
            })
            // (and what those items are crafted from)
            .chain(self.craft_materials())
            .chain(self.keys_here())
            .collect()
    }

    /// Keys of this map's doors, and what its guide needs: worth 1 kinah, so the first to go when
    /// room is made, and gone for good with their only carrier dead.
    fn keys_here(&self) -> Vec<u32> {
        let map = self.world.world_id;
        let Some(brain) = self.brain.as_ref() else { return Vec::new() };
        let doors = &brain.data().doors;
        let keys = self.world.doors.keys().filter_map(|&d| doors.get(map, d)?.key_item());
        keys.chain(aion_data::guide::on_map(map).into_iter().flat_map(|g| g.items())).collect()
    }

    /// The server said the cube is full lately (and no slot was freed since).
    pub(super) fn server_full(&self) -> bool {
        self.bags.server_full.is_some_and(|t| t.elapsed() < SERVER_FULL_FOR)
    }

    /// How many of the best broker stacks the merchant leaves alone: as many as the broker still takes,
    /// none with the cube full, nor when no broker can be reached from here (spare stigmas and rare gear
    /// go to the merchant then).
    fn hold_for_broker(&self) -> usize {
        // (nor when we need the kinah to get off this map at all)
        if self.server_full() || self.market.out_of_reach() || self.needs_fare().is_some() {
            return 0;
        }
        BROKER_HOLD.min(self.market.free_listings())
    }

    /// STR_MSG_FULL_INVENTORY: the cube is full whatever we count.
    pub(super) fn on_cube_full(&mut self) {
        let stacks = self.stacks();
        let keep = stacks.iter().filter(|s| s.keep).count();
        let sellable = stacks.iter().filter(|s| !s.keep && s.sellable).count();
        let breakable = stacks.iter().filter(|s| !s.keep && s.breakable).count();
        let kept: Vec<(u32, &str)> = stacks.iter().filter_map(|s| s.why.map(|w| (s.item_id, w))).collect();
        if self.server_full() {
            debug!(our_free = self.free_slots(), stacks = stacks.len(), "the server says again that the cube is full");
        } else {
            warn!(our_free = self.free_slots(), stacks = stacks.len(), keep, sellable, breakable, ?kept, "the server says the cube is full");
        }
        // (a sale trip under way goes on: 548 dropped its plan at every corpse looted on the way and
        // set out anew from 689, 664, 669 and 571 m, 2026-12-22)
        self.bags.server_full = Some(Instant::now());
    }

    pub(super) fn stacks(&self) -> Vec<Stack> {
        let Some(brain) = self.brain.as_ref() else { return Vec::new() };
        let items = &brain.data().items;
        let quest = self.quest_items();
        let mana = uses_mana(self.class_now());
        let buffs = buffs_for(is_magical_class(self.class_now()));
        // cube full by the server's count: keep only what we can't do without
        let tight = self.server_full();
        let level = self.world.stats.level.min(255) as u8;
        // the potions worth carrying: the strongest we can drink, a couple of kinds each (2026-11-29:
        // 10-15 kinds kept, outgrown ones too, and sale trips sold nothing)
        let potions = potions_to_keep(
            level,
            self.cube_stacks().filter_map(|(_, item, n)| Potion::of(items.get(item)?, n)),
        );
        let serums = serums_to_keep(self.serums());
        let later = self.wings_for_later();
        // one of each stigma, and none for skill groups we already wear
        let worn_groups = self.worn_stigma_groups();
        let mut stigmas_seen: HashSet<u32> = HashSet::new();
        // (2026-12-23, the user: what is in the warehouse counts too; a copy of a stored one goes,
        // unless it is the one we are about to wear)
        let stored: HashSet<u32> = self.world.warehouse.values().map(|(id, _)| *id).collect();
        let (to_wear, _) = if stored.is_empty() { Default::default() } else { self.stigmas_to_wear() };
        let mut stacks: Vec<(u32, u32, u64)> = self.cube_stacks().collect();
        stacks.sort_unstable();
        stacks
            .into_iter()
            .map(|(object_id, item_id, count)| {
                let t = items.get(item_id);
                // quest items (182…, not sellable) never sell; the 182… monster junk (`junk_*`,
                // 3.5k of them) does; gear upgrades get worn soon; stigmas of our class (worn once
                // their level and a slot come), and what opens into them
                let why = if quest.contains(&item_id) {
                    Some("quest")
                } else if item_id / 1_000_000 == 182 && !t.is_some_and(|t| t.sellable()) {
                    Some("182")
                } else if t.is_some_and(|t| super::stigma::gives_stigmas(brain.data(), t.id, 1)) {
                    Some("stigma")
                } else if t.is_some_and(|t| self.stigma_of_our_class(t) && !worn(t, &worn_groups)) {
                    let spare = stored.contains(&item_id) && !to_wear.contains(&object_id);
                    (!spare && stigmas_seen.insert(item_id)).then_some("stigma")
                } else if aion_data::kisks::by_item(item_id).is_some() {
                    // (bought for a siege: `kisk`)
                    Some("kisk")
                } else if t.is_none() {
                    (!tight).then_some("unknown")
                } else {
                    t.and_then(|t| match t.consumable() {
                        Some(Consumable::Buff(b)) => (!tight && buffs.contains(&b)).then_some("buff"),
                        Some(Consumable::Mp) if tight => (mana && potions.contains(&t.id)).then_some("potion"),
                        Some(Consumable::FlightTime) => serums.contains(&t.id).then_some("serum"),
                        Some(_) => potions.contains(&t.id).then_some("potion"),
                        None if later == Some(object_id) => Some("wings"),
                        // (what `gear_tick` would put on, not every small gain it never swaps for)
                        // (nor one the server keeps refusing: it held a slot for good, TODO 34.32)
                        None => (!self.gear.refused.contains_key(&object_id) && self.keeps_gear(object_id, t)).then_some("upgrade"),
                    })
                };
                let keep = why.is_some();
                let soul_bound = self.world.item_states.get(&object_id).is_some_and(|st| st.soul_bound);
                let weak_potion = !keep && t.is_some_and(|t| t.level <= level.max(10) && matches!(t.consumable(), Some(Consumable::Hp | Consumable::Mp | Consumable::HpMp | Consumable::FlightTime)));
                let broker = !keep && !soul_bound && !self.market.merchant_only(item_id) && t.is_some_and(|t| broker_worthy(t, buffs));
                Stack {
                    object_id,
                    item_id,
                    count,
                    price: t.map_or(0, |t| t.price),
                    sellable: t.is_some_and(|t| t.sellable()),
                    breakable: t.is_some_and(|t| t.breakable()),
                    keep,
                    why,
                    broker,
                    value: t.map_or(count, |t| item_value(t.price, count, &t.quality, broker)),
                    rare: t.is_some_and(|t| quality_factor(&t.quality) > 1.0),
                    tier: t.map_or(Tier::Other, |t| tier(t, weak_potion)),
                }
            })
            .collect()
    }

    /// Merchants of our race on this map that buy, not failed lately.
    fn merchants(&mut self) -> Vec<Merchant> {
        let Some(brain) = self.brain.as_ref() else { return Vec::new() };
        let data = brain.data();
        let race = if self.race == Race::Asmodian { QuestRace::Asmodians } else { QuestRace::Elyos };
        let map = self.world.world_id;
        let here = self.world.position;
        let off = self.bags.trips_off(map, Instant::now());
        let failed = &mut self.bags.failed;
        failed.retain(|_, t| t.elapsed() < RETRY_MERCHANT_AFTER);
        data.quests
            .spawns
            .iter()
            .filter(|(npc, _)| data.quests.npc(**npc).is_some_and(|t| t.buys() && t.serves(race)))
            .flat_map(|(&npc, spots)| spots.iter().filter(|s| s.map_id == map).map(move |s| Merchant { npc, spot: Position { x: s.x, y: s.y, z: s.z, heading: 0 } }))
            .filter(|m| !failed.contains_key(&(m.npc, spot_key(&m.spot))))
            // (the way there kills us: only one right here)
            .filter(|m| !off || m.spot.distance(&here) <= NEAR)
            .collect()
    }

    /// Before the death is handled: one on the way to a merchant counts against those trips.
    pub(super) fn died_on_sale_trip(&mut self) {
        self.died_on_warehouse_trip();
        let map = self.world.world_id;
        let Some((m, _)) = self.bags.pending else { return };
        if self.bags.trip_death(map, Instant::now()) {
            info!(npc = m.npc, map, free = self.free_slots(), "the way to the merchant keeps killing us: throwing away instead");
        } else if self.merchants().iter().any(|o| o.npc != m.npc) {
            // (the only one stays: with none left gear would be thrown away)
            self.merchant_failed();
        }
    }

    fn nearest_merchant(&mut self) -> Option<Merchant> {
        let here = self.world.position;
        self.merchants().into_iter().min_by(|a, b| a.spot.distance(&here).total_cmp(&b.spot.distance(&here)))
    }

    /// Where to sell: the nearest merchant, or one at most `ERRAND_DETOUR` farther that has potions
    /// we are short of (2026-12-23: most merchants the level 40+ bots sold to have none). `careful`:
    /// another one when the way there is too dangerous (`way_too_dangerous`), `None` when all are.
    fn merchant_for_sale(&mut self, careful: bool) -> Option<Merchant> {
        let here = self.world.position;
        let mut near = self.merchants();
        near.sort_by(|a, b| a.spot.distance(&here).total_cmp(&b.spot.distance(&here)));
        let first = *near.first()?;
        let reach = first.spot.distance(&here) + ERRAND_DETOUR;
        let best = near.iter().take_while(|m| m.spot.distance(&here) <= reach).find(|m| !self.restock(m.npc).is_empty()).copied().unwrap_or(first);
        if !careful || !self.way_too_dangerous(JobKind::Sell, best.npc, best.spot) {
            return Some(best);
        }
        // (not one next to it: the same way)
        near.retain(|m| m.spot.distance(&best.spot) > ERRAND_DETOUR && m.spot.distance(&here) <= first.spot.distance(&here) + OTHER_FARTHER);
        near.dedup_by_key(|m| m.npc);
        near.truncate(OTHER_MERCHANTS);
        let other = near.into_iter().find(|m| !self.way_too_dangerous(JobKind::Sell, m.npc, m.spot));
        if other.is_none() {
            // (a member next to us who wants there too makes it two)
            self.post_errand(JobKind::Sell, best.npc, false);
        }
        other
    }

    /// The merchant a group member next to us is setting out for: we go along with what we have to
    /// sell, two are safer than one (`danger::Board`).
    fn merchant_with_member(&mut self) -> Option<Merchant> {
        let npc = self.member_sets_out(JobKind::Sell)?;
        let here = self.world.position;
        let m = self.merchants().into_iter().filter(|m| m.npc == npc).min_by(|a, b| a.spot.distance(&here).total_cmp(&b.spot.distance(&here)))?;
        (!self.way_too_dangerous(JobKind::Sell, m.npc, m.spot)).then_some(m)
    }

    /// The bag errand: plan a sale when the cube fills, walk to the merchant, or throw junk away
    /// when no merchant helps. Returns true when it is busy with that.
    pub(super) fn bag_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let free = if self.server_full() { 0 } else { self.free_slots() };
        let test = std::mem::take(&mut self.bags.test);
        if let Some((m, _)) = self.bags.pending.filter(|(_, since)| since.elapsed() > PLAN_FOR) {
            // (2026-12-28: 61 trips to 203108, none got there, and each next one went to them again)
            info!(npc = m.npc, "the way to the merchant took too long: looking for another");
            self.merchant_failed();
        }
        let on_quest = self.on_quest();
        // (sales that free nothing: no new plan until throwing away resets the count, TODO 34.3)
        // too poor to get off this map (`needs_fare`): whatever sells, now
        let fare = self.needs_fare().is_some();
        // every way to a merchant is too dangerous: junk goes meanwhile, gear is kept
        let mut cut_off = false;
        // the daily sell limit is used up, or nearly: what we carry doesn't sell before its reset
        let now = Instant::now();
        let limit = self.bags.limit_left(now);
        let limited = limit.is_some_and(|left| {
            let stacks = self.stacks();
            within_limit(&stacks, to_sell(&stacks, self.hold_for_broker()), left).0.len() < if fare { 1 } else { LIMITED_STACKS }
        });
        if limited && self.bags.pending.is_none() {
            self.jobs.done(JobKind::Sell);
        }
        if self.bags.pending.is_none() && (test || ((fare || free <= NEAR_FREE) && self.bags.failed_sales < 2)) {
            let stacks = self.stacks();
            // what the sale would take, not just anything sellable: stacks held for the broker
            // and price-less ones stay (2026-11-29: 141 trips sold nothing, 507 tried 3 merchants
            // in a row)
            let sell = !limited && !to_sell(&stacks, self.hold_for_broker()).is_empty();
            let stuck = to_drop_on_the_way(&stacks, 1).is_empty();
            // (any merchant at hand sets it off, even if the one with the potions is a bit farther)
            let near = |b: &Self, m: &Merchant| m.spot.distance(&b.world.position) <= NEAR && b.bags.last_sale.is_none_or(|t| t.elapsed() > NEAR_AGAIN_AFTER);
            // (one who sold just now doesn't turn round for it)
            let along = sell && !on_quest && self.bags.last_sale.is_none_or(|t| t.elapsed() > NEAR_AGAIN_AFTER);
            let along = if along { self.merchant_with_member() } else { None };
            // (nothing sells, but potions are still bought where a merchant is at hand; not with the kinah
            // we need to get off this map)
            let shopping = limited
                && !fare
                && self.bags.last_sale.is_none_or(|t| t.elapsed() > NEAR_AGAIN_AFTER)
                && self.nearest_merchant().is_some_and(|m| m.spot.distance(&self.world.position) <= ERRAND_DETOUR && !self.restock(m.npc).is_empty());
            let wanted = shopping || (sell || test) && self.nearest_merchant().is_some_and(|m| fare || sell_wanted(test, free, near(self, &m), stuck));
            let picked = match along {
                Some(m) => Some(m),
                // (stranded without the fare, a test, or a full cube with nothing but gear and the
                // like left to throw away: whatever the way is like, the deaths rule still ends it)
                None if wanted => self.merchant_for_sale(!test && !fare && !(free == 0 && stuck)),
                None => None,
            };
            if let Some(m) = picked {
                let distance = m.spot.distance(&self.world.position);
                let must = test || fare || (free == 0 && stuck);
                if self.jobs.ask(JobKind::Sell, Instant::now(), Ask { on_quest, distance, must }) {
                    info!(npc = m.npc, free, distance = distance as i32, on_quest, test, along = along.is_some(), "bags filling up: going to sell");
                    self.bags.pending = Some((m, Instant::now()));
                    self.post_errand(JobKind::Sell, m.npc, true);
                }
            } else if wanted {
                cut_off = true;
                self.jobs.hold(JobKind::Sell, Instant::now());
            }
        }
        // on a quest and no merchant near: room by throwing away the least valuable, the quest
        // goes on (the sale waits for the hand-in)
        if self.bags.pending.is_none() && on_quest && free <= ROOM_MIN && self.make_room(s, ROOM_TARGET - free)? {
            return Ok(true);
        }
        if self.bags.pending.is_none() || self.bags.failed_sales >= 2 {
            // a plan left from before the second failed sale ends here, or the Sell job never does
            // and every other errand waits (TODO 34.3)
            if !test {
                self.bags.pending = None;
            }
            if free <= DISCARD_AT {
                // gear only with the cube full and nobody to sell it to (a sale that waits for its
                // turn is still to come)
                // (nor for a dangerous way alone: gear is what sells)
                let no_sale = !cut_off && (self.bags.failed_sales >= 2 || self.nearest_merchant().is_none());
                let (stacks, need) = (self.stacks(), DISCARD_TO - free);
                let rows = if limited && !no_sale {
                    let hold = if self.market.out_of_reach() { 0 } else { BROKER_HOLD.min(self.market.free_listings()) };
                    to_discard_at_limit(&stacks, need, free == 0, hold)
                } else {
                    to_discard(&stacks, need, free == 0 && no_sale, no_sale || cut_off)
                };
                return self.discard(s, &stacks, &rows);
            }
            return Ok(false);
        }
        let Some((m, _)) = self.bags.pending else { return Ok(false) };
        let visible = self.world.nearest_with_template(&[m.npc], 150.0, &|_| true).map(|n| (n.info.object_id, n.position));
        match visible {
            Some((object_id, at)) => self.move_to(s, at, 1.5, Goal::Sell { object_id })?,
            None => self.move_to(s, m.spot, 3.0, Goal::Sell { object_id: 0 })?,
        }
        if !self.on_the_way() {
            warn!(npc = m.npc, "merchant out of reach");
            self.merchant_failed();
            return Ok(false);
        }
        Ok(true)
    }

    /// No merchant here, nothing it would take, or sales that free nothing (the server's daily
    /// sell limit): throws away `rows` of `stacks` (`to_discard`, `to_discard_at_limit`).
    fn discard(&mut self, s: &Session, stacks: &[Stack], rows: &[u32]) -> Result<bool, ClientError> {
        if rows.is_empty() {
            return Ok(false);
        }
        for object_id in rows {
            let item = stacks.iter().find(|s| s.object_id == *object_id).map(|s| (s.item_id, s.count));
            info!(object_id, ?item, free = self.free_slots(), "cube nearly full: throwing away");
            s.send(cm::delete_item(*object_id))?;
        }
        self.bags.failed_sales = 0;
        self.bags.server_full = None;
        self.state = State::Idle { until: Instant::now() + Duration::from_secs(1) };
        Ok(true)
    }

    /// On a quest, out of room: throws away the `need` least valuable stacks it may (`to_drop_on_the_way`).
    /// True when something went.
    fn make_room(&mut self, s: &Session, need: usize) -> Result<bool, ClientError> {
        let stacks = self.stacks();
        let rows = to_drop_on_the_way(&stacks, need);
        if rows.is_empty() {
            return Ok(false);
        }
        let items = self.brain.as_ref().map(|b| &b.data().items);
        for object_id in &rows {
            let st = stacks.iter().find(|s| s.object_id == *object_id);
            let name = st.and_then(|st| items.and_then(|d| d.get(st.item_id))).map(|t| t.name.as_str()).unwrap_or("?");
            info!(object_id, item = name, count = st.map(|s| s.count), value = st.map(|s| s.value), free = self.free_slots(), "on a quest, cube nearly full: throwing away the least valuable");
            s.send(cm::delete_item(*object_id))?;
        }
        self.bags.server_full = None;
        self.state = State::Idle { until: Instant::now() + Duration::from_secs(1) };
        Ok(true)
    }

    /// Before taking a corpse's items: when they need more slots than are free, throws away our
    /// least valuable stacks for drops worth more (`room_for_drops`), as a player would. Returns the
    /// loot indices to leave on the corpse: those worth less than anything we carry (asking for them
    /// with no slot free only gets us "the cube is full").
    pub(super) fn room_for_loot(&mut self, s: &Session, items: &[aion_proto::game::sm::LootItem]) -> Result<HashSet<u8>, ClientError> {
        let Some(brain) = self.brain.as_ref() else { return Ok(HashSet::new()) };
        let data = brain.data();
        let free = if self.server_full() { 0 } else { self.free_slots() };
        // drops that need a slot of their own: not kinah, not for the special cube, not stacking
        // onto one of ours
        let stacks_of: HashMap<u32, u64> = self.cube_stacks().map(|(_, item, n)| (item, n)).collect();
        // (what a quest of ours still wants is worth more than anything: the quest needs it)
        let wanted = self.quest_items();
        let mut drops: Vec<(u64, String, u8)> = Vec::new();
        for i in items {
            let Some(t) = data.items.get(i.item_id) else { continue };
            if i.item_id == KINAH || t.special_cube() || stacks_of.get(&i.item_id).is_some_and(|&n| n + i.count as u64 <= t.max_stack) {
                continue;
            }
            let value = if wanted.contains(&i.item_id) { u64::MAX / 2 } else { item_value(t.price, i.count as u64, &t.quality, false) };
            drops.push((value, t.name.clone(), i.index));
        }
        if drops.len() <= free {
            return Ok(HashSet::new());
        }
        let stacks = self.stacks();
        let values: Vec<u64> = drops.iter().map(|d| d.0).collect();
        let (rows, left) = room_for_drops(&stacks, free, &values);
        let best = drops.iter().max_by_key(|d| d.0).map(|d| d.1.clone()).unwrap_or_default();
        for object_id in rows {
            let st = stacks.iter().find(|s| s.object_id == object_id);
            let name = st.and_then(|st| data.items.get(st.item_id)).map(|t| t.name.clone()).unwrap_or_default();
            info!(object_id, item = %name, value = st.map(|s| s.value), for_item = %best, free, "cube full: throwing away the least valuable for a better drop");
            s.send(cm::delete_item(object_id))?;
        }
        if !left.is_empty() {
            debug!(left = left.len(), free, "cube full: leaving drops worth less than what we carry");
        }
        Ok(left.into_iter().map(|i| drops[i].2).collect())
    }

    /// A quest is in progress, not just handed in (`ERRAND_WINDOW`), or we follow the group's
    /// driver: jobs wait for the break (`jobs`).
    pub(super) fn on_quest(&self) -> bool {
        let questing = self.quest_task.as_ref().is_some_and(|t| t.quest() != 0) && self.bags.quest_done_at.is_none_or(|t| t.elapsed() > ERRAND_WINDOW);
        questing || (self.guide.is_some() && self.world.group.is_some())
    }

    pub(super) fn merchant_failed(&mut self) {
        if let Some((m, _)) = self.bags.pending.take() {
            self.bags.failed.insert((m.npc, spot_key(&m.spot)), Instant::now());
        }
    }

    /// At the merchant: open its dialog (`object_id` 0: we only reached its spawn spot, look again).
    pub(super) fn arrive_at_merchant(&mut self, s: &Session, object_id: u32) -> Result<State, ClientError> {
        let now = Instant::now();
        if object_id == 0 {
            if self.bags.pending.is_some_and(|(m, _)| self.world.nearest_with_template(&[m.npc], 30.0, &|_| true).is_none()) {
                warn!("no merchant at its spawn spot");
                self.merchant_failed();
            }
            return Ok(State::Idle { until: now + Duration::from_millis(300) });
        }
        s.send(cm::show_dialog(object_id))?;
        Ok(State::Selling { object_id, stage: SellStage::Dialog, since: now, free_before: self.free_slots(), kinah_before: self.world.item_count(KINAH) })
    }

    /// The merchant's first page: ask to sell.
    pub(super) fn on_merchant_page(&mut self, s: &Session, page_object: u32, page: u16) -> Result<(), ClientError> {
        if let State::Selling { object_id, stage, since, .. } = &mut self.state {
            if *stage == SellStage::Dialog && page_object == *object_id && page != 0 {
                s.send(cm::dialog_select(*object_id, dialog_action::SELL, 0, page, 0))?;
                *stage = SellStage::List;
                *since = Instant::now();
            }
        }
        Ok(())
    }

    /// SM_SELL_ITEM: sell; SM_TRADELIST: buy the potions planned.
    pub(super) fn on_bag_packet(&mut self, s: &Session, packet: &ServerPacket) -> Result<(), ClientError> {
        if let ServerPacket::SystemMessage { msg_id: MSG_SELL_LIMIT, params, .. } = packet {
            let left = params.first().and_then(|p| p.parse().ok()).unwrap_or(0);
            let unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let reset_s = secs_to_midnight(unix, s.version.utc_offset_secs);
            info!(left, reset_s, "the daily sell limit: no more sales than that until it starts anew");
            // (a minute more: the clocks may differ)
            self.bags.sell_limit = Some((left, Instant::now() + Duration::from_secs(reset_s + 60)));
            self.bags.limit_hit = true;
            return Ok(());
        }
        let ServerPacket::Other { index } = packet else { return Ok(()) };
        let State::Selling { object_id, stage, .. } = self.state else { return Ok(()) };
        match (*index, stage) {
            (sm::SELL_ITEM, SellStage::List) => {
                self.bags.limit_hit = false;
                self.bags.offer = Offer::default();
                let rows = self.rows_to_sell();
                info!(stacks = rows.len(), free = self.free_slots(), kinah = self.world.item_count(KINAH), "selling");
                if !rows.is_empty() {
                    s.send(cm::sell_items(object_id, &rows))?;
                    self.stats.sold.fetch_add(rows.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                self.set_sell_stage(SellStage::Sold);
            }
            (sm::TRADELIST, SellStage::BuyList) => {
                let rows = std::mem::take(&mut self.bags.buying);
                if !rows.is_empty() {
                    info!(?rows, kinah = self.world.item_count(KINAH), "buying potions and gear");
                    s.send(cm::buy_item(object_id, &rows))?;
                }
                self.set_sell_stage(SellStage::Bought);
            }
            _ => {}
        }
        Ok(())
    }

    /// What to sell now, within what the daily limit leaves (which is counted down here).
    fn rows_to_sell(&mut self) -> Vec<(u32, u64)> {
        let stacks = self.stacks();
        let rows = to_sell(&stacks, self.hold_for_broker());
        let (rows, reward) = match self.bags.limit_left(Instant::now()) {
            Some(left) => within_limit(&stacks, rows, left),
            None => (rows, 0),
        };
        self.bags.spend_limit(reward);
        (self.bags.offer.rows, self.bags.offer.reward) = (rows.len(), reward);
        rows
    }

    fn set_sell_stage(&mut self, next: SellStage) {
        if let State::Selling { stage, since, .. } = &mut self.state {
            *stage = next;
            *since = Instant::now();
        }
    }

    /// The wind serums in the cube that we can drink.
    pub(super) fn serums(&self) -> Vec<Serum> {
        let Some(brain) = self.brain.as_ref() else { return Vec::new() };
        let data = brain.data();
        let (class, level, asmodian) = (self.class_now(), self.world.stats.level.min(255) as u8, self.race == Race::Asmodian);
        self.cube_stacks().filter_map(|(_, i, n)| Some((data.items.get(i)?, n))).filter(|(t, _)| t.wearable_by(class, level, asmodian)).filter_map(|(t, n)| Serum::of(data, t, n)).collect()
    }

    /// The potion sorts we restock: HP, and MP for casters.
    fn potion_sorts(&self) -> Vec<Consumable> {
        let mut sorts = vec![Consumable::Hp];
        if uses_mana(self.class_now()) {
            sorts.push(Consumable::Mp);
        }
        sorts
    }

    /// Potions this merchant sells that we should buy now: (item id, count), the strongest of each
    /// sort usable at our level, within what we can spend. Only what suits our level counts as
    /// stock (`potions_held`): 20 Minor potions are no reason not to buy at level 40.
    fn restock(&self, npc: u32) -> Vec<(u32, u64)> {
        let Some(brain) = self.brain.as_ref() else { return Vec::new() };
        let data = brain.data();
        let level = self.world.stats.level.min(255) as u8;
        // (merchants take the template's price: `TradeList.calculateBuyListPrice` at the default 100 %)
        let mut spend = self.world.item_count(KINAH).saturating_sub(KINAH_RESERVE) / 2;
        let mut rows = Vec::new();
        for sort in self.potion_sorts() {
            let best = data
                .quests
                .sold_by
                .iter()
                // (ids of potions start with 162: the cheap check first, `merchant_for_sale` asks for
                // several merchants a step)
                .filter(|(item, npcs)| **item / 1_000_000 == 162 && npcs.contains(&npc))
                .filter_map(|(item, _)| data.items.get(*item))
                // (the Abyss potions cost abyss points and wait 5 minutes between two)
                .filter(|t| t.consumable() == Some(sort) && t.level <= level.max(10) && !t.cname.to_ascii_lowercase().starts_with("potion_a_"))
                .map(|t| (potion_strength(&t.cname, t.level), t))
                .max_by_key(|(strength, t)| (*strength, std::cmp::Reverse((t.price, t.id))));
            if let Some((strength, t)) = best {
                let held = self.cube_stacks().filter_map(|(_, i, n)| Potion::of(data.items.get(i)?, n));
                let n = potions_to_buy(potions_held(level, sort, strength, held), t.price, spend);
                if n > 0 {
                    rows.push((t.id, n));
                    spend -= n * t.price;
                }
            }
        }
        // (shops have only the weakest: a stronger one from the broker takes its place later, `serums_short`)
        if level >= SERUMS_FROM {
            let sold = data.quests.sold_by.iter().filter(|(item, npcs)| **item / 1_000_000 == 162 && npcs.contains(&npc)).filter_map(|(item, _)| data.items.get(*item));
            let best = sold.filter(|t| t.level <= level && t.price > 0).filter_map(|t| Some((Serum::of(data, t, 0).filter(|s| !s.divine)?.secs, t))).max_by_key(|(secs, t)| (*secs, t.id));
            if let Some((secs, t)) = best {
                let n = serums_short(&self.serums(), secs).min(spend / t.price);
                if n > 0 {
                    debug!(item = t.id, name = %t.name, n, secs, max_fp = self.world.max_fp, "buying wind serums");
                    rows.push((t.id, n));
                }
            }
        }
        // gear for slots far behind that the broker had nothing for (`merchant_gear`)
        let spent = rows.iter().filter_map(|(i, n)| data.items.get(*i).map(|t| t.price * n)).sum();
        rows.extend(self.merchant_gear(npc, spent));
        rows
    }

    /// Selling and buying timeouts and outcomes.
    pub(super) fn selling_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        let State::Selling { object_id, stage, since, free_before, kinah_before } = self.state else { return Ok(()) };
        match stage {
            SellStage::Dialog | SellStage::List if since.elapsed() > ANSWER_TIMEOUT => {
                warn!(?stage, "merchant didn't answer");
                self.end_sale(s, object_id, false)?;
            }
            SellStage::Sold => {
                if self.bags.limit_hit {
                    // (the rows before the one it stopped at are sold: they have to be gone first)
                    if since.elapsed() < LIMIT_SETTLE {
                        return Ok(());
                    }
                    if !self.bags.offer.again {
                        self.bags.offer = Offer { again: true, sold_before: self.free_slots() > free_before, ..Offer::default() };
                        let rows = self.rows_to_sell();
                        if !rows.is_empty() {
                            info!(stacks = rows.len(), "selling what still fits in the daily limit");
                            s.send(cm::sell_items(object_id, &rows))?;
                            self.bags.limit_hit = false;
                            self.set_sell_stage(SellStage::Sold);
                            // (what this offer frees, not the first one)
                            let free = self.free_slots();
                            if let State::Selling { free_before, .. } = &mut self.state {
                                *free_before = free;
                            }
                            return Ok(());
                        }
                    }
                }
                // (no answer to wait for after the limit's message, or with nothing offered for its sake)
                let now = Instant::now();
                let answered = self.bags.limit_hit || (self.bags.offer.rows == 0 && self.bags.limit_left(now).is_some());
                // a sale has to free slots: kinah alone may be the sell limit selling one of a stack
                let freed = self.free_slots() > free_before;
                if freed || since.elapsed() > if answered { LIMIT_SETTLE } else { ANSWER_TIMEOUT } {
                    let sold = freed || self.bags.offer.sold_before;
                    let limited = self.bags.offer_over(freed, now);
                    self.bags.last_sale = Some(Instant::now());
                    info!(sold, free = self.free_slots(), kinah = self.world.item_count(KINAH), gained = self.world.item_count(KINAH).saturating_sub(kinah_before), "sale over");
                    if !sold {
                        // (the limit is no merchant's fault)
                        self.bags.failed_sales += u32::from(!limited);
                    } else {
                        self.bags.failed_sales = 0;
                        self.bags.server_full = None;
                    }
                    let npc = self.bags.pending.map(|(m, _)| m.npc).unwrap_or(0);
                    let rows = self.restock(npc);
                    if rows.is_empty() {
                        self.end_sale(s, object_id, sold || limited)?;
                    } else {
                        self.bags.buying = rows;
                        s.send(cm::dialog_select(object_id, dialog_action::BUY, 0, 0, 0))?;
                        self.set_sell_stage(SellStage::BuyList);
                    }
                }
            }
            SellStage::BuyList if since.elapsed() > ANSWER_TIMEOUT => {
                debug!("no trade list: not buying");
                self.end_sale(s, object_id, true)?;
            }
            SellStage::Bought if since.elapsed() > Duration::from_secs(2) => self.end_sale(s, object_id, true)?,
            _ => {}
        }
        Ok(())
    }

    fn end_sale(&mut self, s: &Session, object_id: u32, ok: bool) -> Result<(), ClientError> {
        s.send(cm::close_dialog(object_id))?;
        if ok {
            self.bags.pending = None;
        } else {
            self.merchant_failed();
        }
        self.state = State::Idle { until: Instant::now() + Duration::from_millis(700) };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(object_id: u32, price: u64, sellable: bool, breakable: bool, keep: bool) -> Stack {
        Stack { object_id, item_id: object_id, count: 1, price, sellable, breakable, keep, why: keep.then_some("test"), broker: false, value: price, rare: false, tier: Tier::Other }
    }

    /// A stack worth `value`, `rare` or not, that may be thrown away.
    fn worth(object_id: u32, value: u64, rare: bool) -> Stack {
        Stack { value, rare, ..stack(object_id, value, true, true, false) }
    }

    /// Rarity counts: one rare drop is worth more than a stack of common ones at the same price.
    #[test]
    fn rarity_raises_the_value() {
        assert!(item_value(100, 1, "RARE", false) > item_value(100, 2, "COMMON", false));
        assert!(item_value(100, 1, "MYTHIC", false) > item_value(100, 50, "COMMON", false));
        assert!(item_value(100, 1, "COMMON", true) > item_value(100, 1, "COMMON", false), "broker-worthy");
        assert!(item_value(0, 1, "COMMON", false) > 0, "no price still counts");
        // the least valuable go first when throwing away
        let stacks = [worth(1, 500, false), worth(2, 50, false), worth(3, 300, true)];
        assert_eq!(to_discard(&stacks, 2, true, true), vec![2, 3]);
        // a sale is still to come: rare ones stay for it
        assert_eq!(to_discard(&stacks, 3, false, false), vec![2, 1]);
        assert!(to_discard(&stacks[2..], 2, false, false).is_empty());
        assert_eq!(to_discard(&stacks[2..], 2, false, true), vec![3]);
        // on the way only common ones go, rare ones stay
        assert_eq!(to_drop_on_the_way(&stacks, 3), vec![2, 1]);
    }

    /// When a sale is wanted at all (when it may set out is `jobs`' call).
    #[test]
    fn when_a_sale_is_wanted() {
        // (test, free, near, stuck)
        assert!(sell_wanted(false, 4, false, false), "few slots left");
        assert!(!sell_wanted(false, 8, false, false));
        assert!(sell_wanted(false, 10, true, false), "passing a merchant");
        assert!(sell_wanted(false, 0, false, true));
        assert!(sell_wanted(true, 20, false, false), "test");
    }

    /// With the cube full, a better drop takes the slot of our least valuable stack; a worse one is
    /// left on the corpse; free slots go to the best drops first.
    #[test]
    fn better_drops_take_the_place_of_worse_stacks() {
        let stacks = [worth(1, 500, false), worth(2, 50, false), worth(3, 300, true), Stack { keep: true, ..worth(4, 1, false) }];
        assert_eq!(room_for_drops(&stacks, 0, &[1000]), (vec![2], vec![]));
        assert_eq!(room_for_drops(&stacks, 0, &[10]), (vec![], vec![0]), "worth less than all of ours: left");
        assert_eq!(room_for_drops(&stacks, 0, &[1000, 400]), (vec![2, 3], vec![]), "two drops, the two cheapest go");
        assert_eq!(room_for_drops(&stacks, 1, &[1000, 400]), (vec![2], vec![]), "one fits, the other takes the cheapest's slot");
        assert_eq!(room_for_drops(&stacks, 2, &[1000, 400]), (vec![], vec![]));
        assert_eq!(room_for_drops(&stacks, 1, &[10, 1000, 20]), (vec![], vec![2, 0]), "the best takes the free slot, the rest stay");
        // a kept stack (quest, upgrade, …) is never thrown away
        assert!(!room_for_drops(&stacks, 0, &[u64::MAX / 2; 4]).0.contains(&4));
    }

    /// Common materials go first, then outgrown potions, then the rest; gear only when there is
    /// nothing else, no sale is possible, and then one piece at a time.
    #[test]
    fn gear_goes_last() {
        let of = |id: u32, value: u64, tier: Tier| Stack { tier, ..worth(id, value, false) };
        let stacks = [of(1, 10, Tier::Gear), of(2, 20, Tier::Other), of(3, 900, Tier::Material), of(4, 500, Tier::WeakPotion), of(5, 5, Tier::Gear), of(6, 30, Tier::Material)];
        assert_eq!(to_discard(&stacks, 10, true, true), vec![6, 3, 4, 2]);
        assert_eq!(to_drop_on_the_way(&stacks, 3), vec![6, 3, 4]);
        let gear = [of(1, 10, Tier::Gear), of(5, 5, Tier::Gear)];
        assert_eq!(to_discard(&gear, 3, true, true), vec![5]);
        assert!(to_discard(&gear, 3, false, true).is_empty(), "a sale is still possible");
        assert!(to_drop_on_the_way(&gear, 3).is_empty());
        // a drop takes junk's place, not cheap gear's, unless gear is all there is
        assert_eq!(room_for_drops(&stacks, 0, &[25]), (vec![2], vec![]));
        assert_eq!(room_for_drops(&stacks, 0, &[15]), (vec![], vec![0]));
        assert_eq!(room_for_drops(&gear, 0, &[7]), (vec![5], vec![]));
    }

    /// Against the server data: what real items count as.
    #[test]
    fn tiers_of_real_items() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let of = |id: u32, weak: bool| tier(data.items.get(id).unwrap(), weak);
        assert_eq!(of(152000101, false), Tier::Material); // Silver Ore
        assert_eq!(of(182004001, false), Tier::Material); // Solid Pecku Claw
        assert_eq!(of(120000014, false), Tier::Gear); // Cultivator's Earrings
        assert_eq!(of(121000021, false), Tier::Gear); // Heiron Necklace
        assert_eq!(of(140001109, false), Tier::Gear); // Crippling Cut, a stigma
        let ids = |group: &str| data.items.items.values().find(|t| t.group == group && t.sellable()).map(|t| t.id).unwrap();
        for group in ["RING", "BELT", "SWORD", "PL_TORSO"] {
            assert_eq!(of(ids(group), false), Tier::Gear, "{group}");
        }
        let potion = data.items.items.values().find(|t| t.consumable() == Some(Consumable::Hp)).unwrap().id;
        assert_eq!((of(potion, true), of(potion, false)), (Tier::WeakPotion, Tier::Other));
    }

    /// A stack of plain potions (`remedy_*`).
    fn potion(item: u32, sort: Consumable, level: u8, count: u64) -> Potion {
        Potion { item, sort, level, strength: potion_strength("remedy_hp_", level), count }
    }

    /// The three strongest wind serums stay, and every Divine one; weaker ones don't keep us from better.
    #[test]
    fn wind_serums() {
        let serum = |item, divine, secs, count| Serum { item, divine, secs, count };
        let held = vec![serum(1, false, 12, 3), serum(2, false, 60, 2), serum(3, true, 30, 5), serum(4, false, 36, 1)];
        assert_eq!(serums_to_keep(held.clone()), HashSet::from([2, 3, 4]));
        assert_eq!(serums_to_keep(vec![serum(1, false, 12, 9)]), HashSet::from([1]));
        assert_eq!([12, 36, 60, 84].map(|secs| serums_short(&held, secs)), [0, 0, 1, 3]);
        assert_eq!(serums_short(&[], 12), SERUMS);
    }

    /// Per sort the two strongest potions we can drink stay; weaker and too-high ones go.
    #[test]
    fn only_the_best_potions_are_kept() {
        use Consumable::{Hp, Mp};
        let held = [potion(1, Hp, 10, 9), potion(2, Hp, 20, 9), potion(3, Hp, 30, 9), potion(4, Hp, 45, 9), potion(5, Mp, 10, 9), potion(2, Hp, 20, 9)];
        assert_eq!(potions_to_keep(32, held.into_iter()), HashSet::from([3, 2, 5]));
        // below level 10 the level-10 potions `restock` buys are kept (TODO 34.4)
        assert_eq!(potions_to_keep(5, held.into_iter()), HashSet::from([1, 5]));
    }

    #[test]
    fn outgrown_potions_go_once_better_ones_are_in_stock() {
        use Consumable::Hp;
        let minor = potion(1, Hp, 10, 30);
        // nothing better, or only a few: still worth a slot
        assert_eq!(potions_to_keep(42, [minor].into_iter()), HashSet::from([1]));
        assert_eq!(potions_to_keep(42, [minor, potion(2, Hp, 40, 3)].into_iter()), HashSet::from([1, 2]));
        assert_eq!(potions_to_keep(42, [minor, potion(2, Hp, 40, 20)].into_iter()), HashSet::from([2]));
    }

    #[test]
    fn potions_that_suit_a_level() {
        let suiting = |level: u8| [10u8, 20, 30, 40, 50, 60].into_iter().filter(|l| potion_suits(*l, level)).collect::<Vec<_>>();
        assert_eq!(suiting(5), vec![10]);
        assert_eq!(suiting(19), vec![10]);
        assert_eq!(suiting(25), vec![10, 20]);
        assert_eq!(suiting(42), vec![30, 40]);
        assert_eq!(suiting(50), vec![40, 50]);
    }

    #[test]
    fn stock_counts_only_what_suits_us() {
        use Consumable::{Hp, Mp};
        let held = [potion(1, Hp, 10, 20), potion(2, Hp, 40, 4), potion(3, Mp, 40, 7), potion(4, Hp, 50, 5)];
        let strength = |level| potion_strength("shop_remedy_hp_", level);
        // 20 Minor potions don't count at 42, nor ones we can't drink yet
        assert_eq!(potions_held(42, Hp, strength(40), held.into_iter()), 4);
        assert_eq!(potions_held(12, Hp, strength(10), held.into_iter()), 20);
        // a shop with nothing better than what we hold: no more of them
        assert_eq!(potions_held(42, Hp, strength(10), held.into_iter()), 24);
    }

    #[test]
    fn potion_strengths() {
        let s = potion_strength;
        // a serum beats the potion of its level, both beat the shops' own
        assert!(s("potion_hp_40a", 40) > s("shop_potion_hp_40a", 40));
        assert!(s("shop_potion_hp_40a", 40) > s("remedy_hp_40a", 40));
        assert!(s("remedy_hp_40a", 40) > s("shop_remedy_hp_40a", 40));
        assert!(s("potion_a_hp_02a", 40) > s("potion_hp_40a", 40));
        // at once beats a little at a time from two tiers up
        assert!(s("potion_hp_20a", 20) > s("remedy_hp_40a", 40));
        assert!(s("remedy_hp_40a", 40) > s("remedy_hp_10a", 10));
    }

    #[test]
    fn broker_stacks_held_up_to_the_cap() {
        // 8 broker stacks worth 100..800 and one plain one
        let mut stacks: Vec<Stack> = (1..=8).map(|i| Stack { broker: true, ..stack(i, i as u64 * 100, true, true, false) }).collect();
        stacks.push(stack(20, 50, true, true, false));
        // the 6 dearest broker stacks stay; the 2 cheapest go to the merchant with the plain one
        assert_eq!(to_sell(&stacks, BROKER_HOLD), vec![(2, 1), (1, 1), (20, 1)]);
        // the server says the cube is full: the merchant gets everything
        assert_eq!(to_sell(&stacks, 0).len(), 9);
        // thrown away last
        assert_eq!(to_discard(&stacks, 4, true, true), vec![20, 1, 2, 3]);
    }

    #[test]
    fn what_goes() {
        let stacks = [
            stack(1, 100, true, true, false),
            stack(2, 900, true, true, false),
            // kept (quest item, gear upgrade, potion)
            stack(3, 5000, true, true, true),
            // the merchant won't take it
            stack(4, 50, false, true, false),
            // worthless
            stack(5, 0, true, true, false),
            stack(6, 10, false, false, false),
        ];
        assert_eq!(to_sell(&stacks, BROKER_HOLD), vec![(2, 1), (1, 1)]);
        // throw away the cheapest breakable ones that aren't kept
        assert_eq!(to_discard(&stacks, 2, true, true), vec![5, 4]);
        assert_eq!(to_discard(&stacks, 10, true, true), vec![5, 4, 1, 2]);
        let many: Vec<Stack> = (0..50).map(|i| stack(i, 10, true, true, false)).collect();
        assert_eq!(to_sell(&many, BROKER_HOLD).len(), 36);
    }

    /// The server stops at the first row dearer than what is left of the limit: only what fits is
    /// offered, a dear piece doesn't hold back the cheap ones behind it.
    #[test]
    fn sales_within_the_daily_limit() {
        let stacks = [stack(1, 1_000_000, true, true, false), stack(2, 100_000, true, true, false), Stack { count: 10, ..stack(3, 999, true, true, false) }];
        let rows = to_sell(&stacks, BROKER_HOLD);
        assert_eq!(rows, vec![(1, 1), (2, 1), (3, 10)]);
        // 200,000, 20,000 and 10 x 199 (rounded down per piece)
        assert_eq!(within_limit(&stacks, rows.clone(), 1_000_000), (rows.clone(), 221_990));
        assert_eq!(within_limit(&stacks, rows.clone(), 150_000), (vec![(2, 1), (3, 10)], 21_990));
        assert_eq!(within_limit(&stacks, rows.clone(), 21_000), (vec![(2, 1)], 20_000));
        assert_eq!(within_limit(&stacks, rows, 0), (vec![], 0));
    }

    /// What wasn't sold is still left of the limit, and only the limit's own refusals are blamed on it.
    #[test]
    fn offers_and_the_limit() {
        let t0 = Instant::now();
        let plan = |left: u64, limit_hit: bool, offer: Offer| BagPlan { sell_limit: Some((left, t0 + Duration::from_secs(60))), limit_hit, offer, ..Default::default() };
        let offer = Offer { rows: 10, reward: 300, ..Offer::default() };
        let mut b = plan(100, false, offer);
        assert!(!b.offer_over(true, t0) && b.limit_left(t0) == Some(100), "sold");
        let mut b = plan(100, false, offer);
        assert!(!b.offer_over(false, t0) && b.limit_left(t0) == Some(400), "refused for another reason");
        let mut b = plan(100, true, offer);
        assert!(b.offer_over(false, t0) && b.limit_left(t0) == Some(100), "the message said what is left");
        let mut b = plan(100, true, Offer { again: true, ..offer });
        assert!(b.offer_over(false, t0) && !b.limit_hit);
        assert_eq!(b.limit_left(t0), Some(0), "refused twice: nothing more today");
        assert!(plan(100, false, Offer::default()).offer_over(false, t0), "nothing fitted");
        let mut b = plan(100, true, Offer { again: true, ..Offer::default() });
        assert!(b.offer_over(false, t0) && b.limit_left(t0) == Some(100), "nothing fits what the message left: cheaper things still do");
        assert!(!BagPlan::default().offer_over(false, t0), "no limit met");
    }

    /// At the limit gear goes before rare stacks and those the broker still takes.
    #[test]
    fn what_goes_at_the_limit() {
        let gear = |id: u32, value: u64| Stack { tier: Tier::Gear, ..worth(id, value, false) };
        let broker = |id: u32, value: u64| Stack { broker: true, ..worth(id, value, false) };
        let stacks = [worth(1, 300, true), broker(2, 500), gear(3, 900), gear(4, 800), worth(5, 50, false)];
        assert_eq!(to_discard_at_limit(&stacks, 3, true, 6), vec![5]);
        assert_eq!(to_discard_at_limit(&stacks[..4], 3, true, 6), vec![4], "the least valuable piece");
        assert!(to_discard_at_limit(&stacks[..4], 3, false, 6).is_empty(), "there is still room");
        assert_eq!(to_discard_at_limit(&stacks[..4], 3, true, 0), vec![2], "the broker takes no more");
        assert_eq!(to_discard_at_limit(&stacks[..2], 3, true, 6), vec![1], "no gear left");
        assert!(to_discard_at_limit(&stacks[1..2], 3, true, 6).is_empty(), "the broker's turn");
    }

    /// The limit ends at the server's midnight, not ours.
    #[test]
    fn the_limit_ends_at_the_servers_midnight() {
        let day = 86_400;
        assert_eq!(secs_to_midnight(day * 100, 0), day, "midnight itself: a whole day");
        assert_eq!(secs_to_midnight(day * 100 + 3600, 0), day - 3600);
        assert_eq!(secs_to_midnight(day * 100, -5 * 3600), 5 * 3600);
        assert_eq!(secs_to_midnight(day * 100, 3600), day - 3600);
        let t0 = Instant::now();
        let mut b = BagPlan { sell_limit: Some((500, t0 + Duration::from_secs(60))), ..Default::default() };
        b.spend_limit(200);
        assert_eq!(b.limit_left(t0), Some(300));
        assert_eq!(b.limit_left(t0 + Duration::from_secs(60)), None);
    }

    /// Two deaths on the way within the window end the trips on that map, for a while.
    #[test]
    fn deadly_sale_trips_end() {
        let t0 = Instant::now();
        let at = |m: u64| t0 + Duration::from_secs(m * 60);
        let plan = Some((Merchant { npc: 1, spot: Position::default() }, t0));
        let mut b = BagPlan { pending: plan, ..Default::default() };
        assert!(!b.trip_death(7, at(0)) && b.busy());
        assert!(!b.trip_death(8, at(1)), "another map");
        assert!(!b.trip_death(7, at(31)), "the first is too long ago");
        assert!(b.trip_death(7, at(35)) && !b.busy());
        assert!(b.trips_off(7, at(94)) && !b.trips_off(8, at(94)) && !b.trips_off(7, at(95)));
    }

    #[test]
    fn potion_counts() {
        assert_eq!(potions_to_buy(0, 350, 100_000), 20);
        assert_eq!(potions_to_buy(4, 350, 100_000), 16);
        assert_eq!(potions_to_buy(12, 350, 100_000), 0);
        assert_eq!(potions_to_buy(0, 350, 1000), 2);
        assert_eq!(potions_to_buy(0, 350, 100), 0);
        assert_eq!(buffs_for(true)[0], Buff::CastSpeed);
        assert!([true, false].iter().all(|m| buffs_for(*m).contains(&Buff::RunSpeed)));
    }
}
