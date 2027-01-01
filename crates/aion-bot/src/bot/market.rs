//! Market: the broker. Bots list loot that is worth more there than at a merchant, relist what
//! doesn't sell, collect what sold, and buy gear upgrades and buff scrolls other players listed.
//!
//! A visit goes to the nearest broker on the map there is a way to (Eltnen's 798045 and 798046 stand
//! on ground no path joins to the rest of the map: 17 of 87 bots set out for them in vain,
//! 2026-12-22), on foot or by a flight transport or teleporter on the map (`flight_detour`, as
//! `move_to_at` takes it; the town has them); with a lot to list and none here, to a map with one, by teleporter or portal
//! (`travel_to_broker`; not from a group, which stays together). Until a visit `bags` holds the
//! broker items back from the merchant, unless no broker can be reached. Retail flow: CM_SHOW_DIALOG → the
//! broker's page → CM_DIALOG_SELECT OPEN_VENDOR (33) → broker window; every broker packet needs
//! the broker targeted (`Player.isTargetingNpcWithFunction`). A visit: CM_BROKER_SETTLE_LIST
//! (sold and expired listings) → CM_BROKER_SETTLE_ACCOUNT → CM_BROKER_REGISTERED (our listings;
//! they stay up until they sell or the server expires them; with `--broker-relist-hours` the
//! ones up that long are taken back, CM_BROKER_CANCEL_REGISTERED, and listed again cheaper) →
//! stacks of one item merged
//! (CM_SPLIT_ITEM) → per item CM_BROKER_SELL_WINDOW (lowest price listed) →
//! CM_REGISTER_BROKER_ITEM → CM_BROKER_SEARCH for what we want → CM_BUY_BROKER_ITEM.
//!
//! Buying gear: one search takes 300 item ids, and a level-40 bot in old gear has 2 000 to 3 000 upgrades. Only
//! the 250 best were asked for, rare pieces nobody lists: 112 of 125 searches found nothing, while
//! about 14 pieces a ranger in old gear could use were listed in that hour (2026-12-23). So a visit
//! sends several searches (`MAX_SEARCHES`) and picks from all answers: slots far behind first
//! (`Bot::slots_behind`), within a price limit (`price_cap`) and `gear_budget`. What the broker had
//! nothing for, a merchant may sell (`Bot::merchant_gear`).
//! Listings last 8 days (`gameserver.broker.registration_expiration_days`). The server puts an
//! expired one into the seller's settle list at the broker (not into the mail), and shows the
//! settle icon at login (SM_BROKER_SERVICE 5): that sends a bot to the broker, and what comes
//! back unsold goes to a merchant.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_data::{is_magical_class, Buff, Consumable, ItemTemplate, QuestRace};
use aion_proto::game::cm::{self, dialog_action, BROKER_SEARCH_MAX_IDS};
use aion_proto::game::sm::{BrokerPacket, Listing, OwnListing, ServerPacket};
use aion_proto::game::types::{Position, Race};
use tracing::{debug, info, warn};

use super::jobs::{Ask, JobKind, ERRAND_DETOUR};
use super::bags::{buffs_for, serums_short, Serum, KINAH, LOW_FREE, NEAR_FREE, SERUMS_FROM};
use super::gear::{choose, gear_budget, kinah_reserve, GearOffer};
use super::{within_reach, Bot, Goal, State, FLIGHT_OVERHEAD, NPC_REACH, RUN_SPEED};
use crate::quests::Location;

/// Listings at most (`BrokerService.registerItem`).
const MAX_LISTINGS: usize = 15;
/// What a merchant pays, in percent of an item's price (`gameserver.prices.vendor.sellmod`).
const MERCHANT_PERCENT: u64 = 20;
/// The broker's fee, in percent of the listing: for the first `CHEAP_LISTINGS`, and for the rest.
const FEE_PERCENT: u64 = 2;
const FEE_PERCENT_MORE: u64 = 4;
const CHEAP_LISTINGS: usize = 10;
/// Price under the cheapest listing of the same item, in percent.
const UNDERCUT_PERCENT: u64 = 95;
/// Visits at most this often, and the buy check this often.
const VISIT_EVERY: Duration = Duration::from_secs(20 * 60);
const BUY_EVERY: Duration = Duration::from_secs(30 * 60);
/// Visits that aren't urgent (buying, relisting, a few items) only to a broker this close.
const NEAR_BROKER: f32 = 500.0;
/// Broker stacks that make a visit worth it.
const LIST_AT: usize = 3;
/// Buff scrolls of our class to carry, and running scrolls besides (they go on walks, five minutes
/// each, and would else take the place of those for fights).
const BUFF_SCROLLS: u64 = 5;
const RUN_SCROLLS: u64 = 5;
/// Searches per visit at most, further result pages included.
pub(super) const MAX_SEARCHES: usize = 20;
/// Results come 36 at a time, from a page of 9 on (`BrokerService.getRequestedPage`).
const RESULTS: u32 = 36;
const RESULT_PAGES: u16 = 4;
/// The most we pay for a piece, in percent of its template price (a merchant's price; bots list at
/// half of it): for a slot far behind, and else.
const BEHIND_CAP_PERCENT: u64 = 150;
const CAP_PERCENT: u64 = 100;
/// A listing one of our bots is about to buy is left to it this long.
const CLAIM_FOR: Duration = Duration::from_secs(60);
/// After the broker had nothing for a slot, merchants may fill it this long.
const LACKS_FOR: Duration = Duration::from_secs(2 * 60 * 60);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(6);
const WINDOW_WAIT: Duration = Duration::from_secs(2);
const RETRY_BROKER_AFTER: Duration = Duration::from_secs(10 * 60);
const PLAN_FOR: Duration = Duration::from_secs(10 * 60);
/// A broker no path leads to isn't looked at again on that map for this long.
const CUT_OFF_FOR: Duration = Duration::from_secs(20 * 60);
/// Travelling to a broker on another map: given up after this long, tried again no sooner than
/// `AWAY_AGAIN` after it failed, and this long after the last visit (teleports cost kinah).
const AWAY_FOR: Duration = Duration::from_secs(15 * 60);
const AWAY_AGAIN: Duration = Duration::from_secs(30 * 60);
const AWAY_EVERY: Duration = Duration::from_secs(60 * 60);
/// How far a broker on another map counts for the job schedule: never a detour.
const AWAY_DISTANCE: f32 = 10_000.0;
/// How often to look whether a visit is due (it scans the map's spawns and the cube).
const CHECK_EVERY: Duration = Duration::from_secs(30);

/// Listings our bots are about to buy: listing id → who (character name), since when.
static CLAIMS: LazyLock<Mutex<HashMap<u32, (String, Instant)>>> = LazyLock::new(Mutex::default);

/// Our bots' listings as last seen at the broker, by character name. Kept in a file between runs:
/// the server tells them only at a broker (2026-12-28: 51 far trips right after login, every one with
/// all places taken).
static LISTINGS: LazyLock<Mutex<BTreeMap<String, Vec<OwnListing>>>> = LazyLock::new(Mutex::default);

/// One line per character: its name, then `id:item:price:count:days left` for each listing.
fn listings_to_text(all: &BTreeMap<String, Vec<OwnListing>>) -> String {
    let one = |l: &OwnListing| format!(" {}:{}:{}:{}:{}", l.id, l.item_id, l.total_price, l.count, l.days_left);
    all.iter().map(|(name, own)| format!("{name}{}\n", own.iter().map(one).collect::<String>())).collect()
}

/// A line that doesn't read is left out: that bot looks for itself, as without the file.
fn listings_from_text(text: &str) -> BTreeMap<String, Vec<OwnListing>> {
    let one = |s: &str| {
        let mut n = s.split(':').map(|v| v.parse::<u64>().ok());
        let mut next = || n.next().flatten();
        Some(OwnListing { id: next()? as u32, item_id: next()? as u32, total_price: next()?, count: next()?, days_left: next()? as u8 })
    };
    let line = |l: &str| {
        let mut words = l.split_whitespace();
        Some((words.next()?.to_string(), words.map(one).collect::<Option<Vec<_>>>()?))
    };
    text.lines().filter_map(line).collect()
}

/// How many characters' listings the file has.
pub(crate) fn load_listings(path: &Path) -> usize {
    let Ok(text) = std::fs::read_to_string(path) else { return 0 };
    let all = listings_from_text(&text);
    let n = all.len();
    *LISTINGS.lock().unwrap() = all;
    n
}

pub(crate) fn save_listings(path: &Path) -> std::io::Result<()> {
    let text = listings_to_text(&LISTINGS.lock().unwrap());
    if text.is_empty() {
        return Ok(());
    }
    // (written whole, then renamed, like the ledger)
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Broker {
    npc: u32,
    spot: Position,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MarketStage {
    /// CM_SHOW_DIALOG sent, waiting for the broker's page.
    Dialog,
    /// OPEN_VENDOR pressed, waiting for the broker window.
    Window,
    /// CM_BROKER_SETTLE_LIST sent.
    SettleList,
    /// CM_BROKER_SETTLE_ACCOUNT sent.
    Settling,
    /// CM_BROKER_REGISTERED sent.
    Registered,
    /// Taking back a listing (its id).
    Cancelling(u32),
    /// CM_SPLIT_ITEM sent: this stack (object id) goes into another of the same item.
    Merging(u32),
    /// CM_BROKER_SELL_WINDOW sent for an item (object id).
    Pricing(u32),
    /// CM_REGISTER_BROKER_ITEM sent for an item (object id).
    Listing(u32),
    /// CM_BROKER_SEARCH sent.
    Searching,
    /// CM_BUY_BROKER_ITEM sent (listing id).
    Buying(u32),
}

/// About how far a broker is that only a flight gets to, in meters at running speed (as
/// `flight_detour` counts): to the transport, the flight, and on from its landing. As the crow
/// flies it can be right overhead (Eltnen's town over the land around it).
fn flight_way(from: &Position, start: &Position, seconds: f32, end: &Position, to: &Position) -> f32 {
    from.distance(start) + seconds * RUN_SPEED + FLIGHT_OVERHEAD + end.distance(to)
}

/// One visit's progress.
#[derive(Debug, Default)]
struct Visit {
    settled: bool,
    registered: bool,
    /// Listings up too long (`--broker-relist-hours`), still to take back.
    to_cancel: Vec<OwnListing>,
    relisted: usize,
    /// Items priced or listed (or refused) this visit.
    tried: HashSet<u32>,
    listed: usize,
    merged: usize,
    /// Stacks a merge was tried for this visit.
    merge_tried: HashSet<u32>,
    /// The count of the stack being merged away, before.
    merge_had: u64,
    bought: usize,
    no_more_listing: bool,
    searched: bool,
    /// What we want, as of this visit's first search.
    wants: HashMap<u32, Want>,
    /// Searches still to send: item ids, first result page.
    searches: Vec<(Vec<u32>, u16)>,
    /// The search under way.
    search: (Vec<u32>, u16),
    /// Searches answered, and the listings they found.
    answers: usize,
    sent: usize,
    found: Vec<Listing>,
    picked: bool,
    to_buy: Vec<Buy>,
}

/// The first far broker trip after login is spread over this long (2026-12-23: 46 of the 83 bots
/// that went left within a minute).
const FIRST_VISITS_OVER: u64 = 20 * 60;
/// Brokers looked at when the way to the nearest is too dangerous.
const SAFE_BROKERS: usize = 3;

/// When after login `name` may set out on its first far trip: the same every run.
fn first_look_after(name: &str) -> Duration {
    let h = name.bytes().fold(0u64, |h, b| h.wrapping_mul(31).wrapping_add(b as u64));
    Duration::from_secs(h.wrapping_mul(97) % FIRST_VISITS_OVER)
}

#[derive(Debug, Default)]
pub(super) struct MarketPlan {
    pending: Option<(Broker, Instant)>,
    /// The planned visit takes a flight.
    by_flight: bool,
    failed: HashMap<u32, Instant>,
    /// Brokers no path led to: (map, npc) → when we looked.
    cut_off: HashMap<(u32, u32), Instant>,
    /// Travelling to a broker on another map, since when.
    away: Option<Instant>,
    /// When travelling there last failed (no route, or its teleporter out of reach).
    away_failed: Option<Instant>,
    last_visit: Option<Instant>,
    next_check: Option<Instant>,
    /// No far trip before this, right after login (`first_look_after`).
    first_look: Option<Instant>,
    /// The broker whose way was too dangerous at the last look (`danger`).
    risky: Option<u32>,
    last_buy_check: Option<Instant>,
    /// Slots far behind the broker had nothing suitable for: when we looked.
    lacks: HashMap<u64, Instant>,
    /// Our listings when we last looked, in this run or an earlier one (`LISTINGS`).
    own: Vec<OwnListing>,
    /// We have looked (`own` is empty before that too).
    own_known: bool,
    /// The server says sold or expired listings wait at the broker (the settle icon).
    settle_waiting: bool,
    /// `--broker-relist-hours` (0: listings stay until they sell or expire) and
    /// `--broker-relist-percent` (the new price, in percent of the old one).
    relist_hours: u32,
    relist_percent: u32,
    /// When we listed what, this run (listing id): finer than the server's whole days.
    listed_at: HashMap<u32, Instant>,
    /// Price per piece a taken-back item is listed at again at most, by item id.
    relist_price: HashMap<u32, u64>,
    /// Items the broker isn't worth it for (priced below the merchant): the merchant gets them.
    merchant_only: HashSet<u32>,
    visit: Visit,
    /// `--broker-price-factor`: merchant price × this when nobody lists the item.
    price_factor: f32,
    /// Our character name (our own listings show in searches).
    name: String,
    /// Testing (`--broker-first`): visit the nearest broker right away.
    test: bool,
}

impl MarketPlan {
    /// A visit is planned (`jobs`).
    pub(super) fn busy(&self) -> bool {
        self.pending.is_some() || self.away.is_some()
    }

    /// No broker to be reached, here or on another map, when we last tried: what is held for one
    /// goes to a merchant (`bags`).
    pub(super) fn out_of_reach(&self) -> bool {
        self.away_failed.is_some_and(|t| t.elapsed() < AWAY_AGAIN)
    }

    pub(super) fn new(test: bool, price_factor: f32, relist_hours: u32, relist_percent: u32, name: String) -> Self {
        let first_look = Some(Instant::now() + first_look_after(&name));
        let seen = LISTINGS.lock().unwrap().get(&name).cloned();
        let (own_known, own) = (seen.is_some(), seen.unwrap_or_default());
        Self { test, price_factor, relist_hours, relist_percent, name, first_look, own, own_known, ..Default::default() }
    }

    /// Our listings changed: for the next run.
    fn keep_listings(&self) {
        LISTINGS.lock().unwrap().insert(self.name.clone(), self.own.clone());
    }

    /// The fee for one more listing, in percent.
    fn fee_percent(&self) -> u64 {
        if self.own.len() < CHEAP_LISTINGS { FEE_PERCENT } else { FEE_PERCENT_MORE }
    }

    /// How many more listings the broker takes from us; all of them while we don't know: before the
    /// first visit, or with something sold or expired. (2026-12-27: 1,006 visits in four runs set out
    /// with a lot to list and all places taken.)
    pub(super) fn free_listings(&self) -> usize {
        if !self.own_known || self.settle_waiting {
            return MAX_LISTINGS;
        }
        MAX_LISTINGS.saturating_sub(self.own.iter().filter(|l| !self.relist_due(l)).count())
    }

    /// A trip belongs to the map it was planned on (`Bot::plans_map`).
    pub(super) fn drop_plan(&mut self) {
        self.pending = None;
    }

    /// Whether a listing of ours has been up `--broker-relist-hours`: by our own clock when we
    /// listed it this run, else by the server's whole days left (so at least that old).
    fn relist_due(&self, l: &OwnListing) -> bool {
        self.relist_hours > 0
            && (self.listed_at.get(&l.id).is_some_and(|t| t.elapsed() >= Duration::from_secs(self.relist_hours as u64 * 3600))
                || hours_up(l.days_left) >= self.relist_hours)
    }

    pub(super) fn merchant_only(&self, item_id: u32) -> bool {
        self.merchant_only.contains(&item_id)
    }
}

/// Worth more on the broker than at a merchant (the caller has ruled out what we keep and
/// soul-bound items): tradeable, with a price, and rare or better, or a buff scroll for another
/// class line.
pub(super) fn broker_worthy(t: &ItemTemplate, own_buffs: &[Buff]) -> bool {
    if !t.tradeable() || t.price == 0 {
        return false;
    }
    t.rarity() >= 2 || matches!(t.consumable(), Some(Consumable::Buff(b)) if !own_buffs.contains(&b))
}

/// Price per piece for a listing: under the cheapest one listed (`low`, 0 = none), else the
/// item's price × `factor`. `None` when that, less the broker's `fee` (percent), isn't more than a merchant
/// pays (`MERCHANT_PERCENT` of the item's price): selling there is better. An item taken back
/// to be listed cheaper costs at most `relist`. `ours`: the cheapest one is our own, no need to go
/// under it.
fn price_for(low: u64, npc_price: u64, factor: f32, relist: Option<u64>, ours: bool, fee: u64) -> Option<u64> {
    let mut price = if low > 0 { if ours { low } else { low * UNDERCUT_PERCENT / 100 } } else { (npc_price as f64 * factor as f64) as u64 };
    price = price.min(relist.unwrap_or(u64::MAX));
    let merchant = npc_price * MERCHANT_PERCENT / 100;
    (price > 0 && price - price * fee / 100 > merchant).then_some(price)
}

/// Listings last this many days; a new one shows one less (whole days left).
const LISTING_DAYS: u8 = 8;

/// How long a listing has been up at least, in hours, from the whole days it has left.
fn hours_up(days_left: u8) -> u32 {
    (LISTING_DAYS - 1).saturating_sub(days_left) as u32 * 24
}

/// Two stacks of one item to put together `(from, into, count)`: the smallest into the biggest
/// that isn't full, as much as fits. `stacks`: (object id, item id, count); `max_stack` by item.
fn merge_pick(stacks: &[(u32, u32, u64)], max_stack: impl Fn(u32) -> u64, skip: &HashSet<u32>) -> Option<(u32, u32, u64)> {
    let mut by_item: HashMap<u32, Vec<(u64, u32)>> = HashMap::new();
    for &(object, item, count) in stacks.iter().filter(|s| !skip.contains(&s.0)) {
        by_item.entry(item).or_default().push((count, object));
    }
    let mut items: Vec<_> = by_item.into_iter().collect();
    items.sort_by_key(|(item, _)| *item);
    for (item, mut list) in items {
        let max = max_stack(item);
        list.retain(|(count, _)| *count < max);
        if list.len() < 2 {
            continue;
        }
        list.sort();
        let (small, from) = list[0];
        let (big, into) = list[list.len() - 1];
        return Some((from, into, small.min(max - big)));
    }
    None
}

/// What we would buy: a gear upgrade for a slot (its gain, whether the slot is far behind, the most we
/// pay), a buff scroll of ours for fights, a running scroll, or wind serums: `need` more of `secs` or better, for
/// at most `cap` each.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Want {
    Gear { slot: u64, gain: f32, behind: bool, cap: u64 },
    Scroll,
    RunScroll,
    Serum { secs: u32, need: u64, cap: u64 },
}

/// A listing to buy.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Buy {
    listing: u32,
    item: u32,
    count: u64,
    cost: u64,
}

/// The most we pay for a piece whose template price is `price`.
fn price_cap(price: u64, behind: bool) -> u64 {
    let percent = if behind { BEHIND_CAP_PERCENT } else { CAP_PERCENT };
    price * percent / 100
}

/// The ids of `wants` in the order to search for them: scrolls and serums, then gear for slots far behind, then
/// the rest, the biggest gains first; in lists one search takes.
fn searches(wants: &HashMap<u32, Want>) -> Vec<Vec<u32>> {
    let mut ids: Vec<(u8, f32, u32)> = wants
        .iter()
        .map(|(&id, w)| match w {
            Want::Scroll | Want::RunScroll | Want::Serum { .. } => (0, 0.0, id),
            Want::Gear { gain, behind: true, .. } => (1, *gain, id),
            Want::Gear { gain, .. } => (2, *gain, id),
        })
        .collect();
    ids.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)).then(a.2.cmp(&b.2)));
    ids.chunks(BROKER_SEARCH_MAX_IDS).take(MAX_SEARCHES).map(|c| c.iter().map(|x| x.2).collect()).collect()
}

/// Listings to buy within `budget` (`gear_budget`): gear first (`choose`, none above its price
/// limit), then the cheapest buff scrolls up to `scrolls` pieces (for fights, for running), then the strongest
/// wind serums. Never
/// `me`'s own listings, nor the ones in `taken`.
fn pick_buys(listings: &[Listing], wants: &HashMap<u32, Want>, budget: (u64, u64), scrolls: (u64, u64), me: &str, taken: &HashSet<u32>) -> Vec<Buy> {
    let listings: Vec<&Listing> = listings.iter().filter(|l| l.seller != me && l.count > 0 && !taken.contains(&l.id)).collect();
    let offers = listings
        .iter()
        .filter_map(|l| match wants.get(&l.item_id) {
            Some(&Want::Gear { slot, gain, behind, cap }) if l.total_price <= cap.saturating_mul(l.count) => Some(GearOffer { id: l.id, slot, gain, behind, cost: l.total_price }),
            _ => None,
        })
        .collect();
    let mut out: Vec<Buy> = choose(offers, budget)
        .iter()
        .filter_map(|o| listings.iter().find(|l| l.id == o.id))
        .map(|l| Buy { listing: l.id, item: l.item_id, count: l.count, cost: l.total_price })
        .collect();
    let mut budget = budget.1.saturating_sub(out.iter().map(|b| b.cost).sum());
    for (want, mut scrolls) in [(Want::Scroll, scrolls.0), (Want::RunScroll, scrolls.1)] {
        let mut scroll_rows: Vec<&Listing> = listings.iter().copied().filter(|l| wants.get(&l.item_id) == Some(&want)).collect();
        scroll_rows.sort_by_key(|l| l.total_price / l.count);
        for l in scroll_rows {
            if scrolls == 0 {
                break;
            }
            let unit = l.total_price / l.count;
            let n = if l.split { scrolls.min(l.count).min(budget / unit.max(1)) } else if l.count <= scrolls && l.total_price <= budget { l.count } else { 0 };
            if n > 0 {
                budget -= unit * n;
                scrolls -= n;
                out.push(Buy { listing: l.id, item: l.item_id, count: n, cost: unit * n });
            }
        }
    }
    let mut serums: Vec<(u32, u64, u64, &Listing)> = listings
        .iter()
        .filter_map(|l| match wants.get(&l.item_id) {
            Some(&Want::Serum { secs, need, cap }) if l.total_price <= cap.saturating_mul(l.count) => Some((secs, need, l.total_price / l.count, *l)),
            _ => None,
        })
        .collect();
    serums.sort_by(|a, b| b.0.cmp(&a.0).then(a.2.cmp(&b.2)));
    // (those picked so far are as strong or stronger)
    let mut picked = 0;
    for (_, need, unit, l) in serums {
        let more = need.saturating_sub(picked);
        let n = if l.split { more.min(l.count).min(budget / unit.max(1)) } else if l.count <= more && l.total_price <= budget { l.count } else { 0 };
        if n > 0 {
            budget = budget.saturating_sub(unit * n);
            picked += n;
            out.push(Buy { listing: l.id, item: l.item_id, count: n, cost: unit * n });
        }
    }
    out
}

/// Whether to set out for the broker now: what waits there (`worth`) when it is near, a lot to list
/// (`LIST_AT` stacks with the cube nearly full, or 6) or sales to collect from anywhere. On a quest
/// only within `ERRAND_DETOUR` (2026-11-27: Botvd walked 1 494 m for one stack and died on the way).
fn broker_wanted(test: bool, stacks: usize, free: usize, distance: f32, worth: bool, settle: bool) -> bool {
    let urgent = stacks >= 6 || (stacks >= LIST_AT && free <= LOW_FREE);
    test || urgent || settle || (worth && distance <= NEAR_BROKER)
}

/// How a broker is reached: `None` on foot, else by a flight, and how far that is (`flight_way`).
type Way = Option<f32>;

/// The nearest of `brokers` that `reach` finds a way to, and the nearer ones it finds none to. Looks
/// no further than the first it can walk to (a path search each); one only a flight gets to is taken
/// when there is none to walk to.
fn nearest_reachable(mut brokers: Vec<Broker>, here: &Position, mut reach: impl FnMut(&Broker) -> Option<Way>) -> (Option<(Broker, Way)>, Vec<u32>) {
    brokers.sort_by(|a, b| a.spot.distance(here).total_cmp(&b.spot.distance(here)));
    let mut cut_off: Vec<u32> = Vec::new();
    let mut found: Option<(Broker, Way)> = None;
    for b in brokers {
        match reach(&b) {
            Some(None) => {
                found = Some((b, None));
                break;
            }
            Some(Some(way)) => {
                if found.is_none_or(|(_, best)| best.is_some_and(|w| way < w)) {
                    found = Some((b, Some(way)));
                }
            }
            None if !cut_off.contains(&b.npc) => cut_off.push(b.npc),
            None => {}
        }
    }
    // (another spot of a broker we can reach: not cut off)
    cut_off.retain(|npc| found.is_none_or(|(b, _)| *npc != b.npc));
    (found, cut_off)
}

/// Whether a trip to a broker on another map is worth its teleports: only a lot to list is (as
/// `broker_wanted` from anywhere); sales to collect wait until we are near one.
fn away_wanted(stacks: usize, free: usize, last_visit: Option<Duration>) -> bool {
    broker_wanted(false, stacks, free, f32::INFINITY, false, false) && last_visit.is_none_or(|t| t >= AWAY_EVERY)
}

impl Bot<'_> {
    fn kinah_now(&self) -> u64 {
        self.world.item_count(KINAH)
    }

    /// Brokers of our race on this map, not failed or found cut off lately.
    fn brokers(&mut self) -> Vec<Broker> {
        let Some(brain) = self.brain.as_ref() else { return Vec::new() };
        let data = brain.data();
        let race = if self.race == Race::Asmodian { QuestRace::Asmodians } else { QuestRace::Elyos };
        let map = self.world.world_id;
        let failed = &mut self.market.failed;
        failed.retain(|_, t| t.elapsed() < RETRY_BROKER_AFTER);
        let cut_off = &mut self.market.cut_off;
        cut_off.retain(|_, t| t.elapsed() < CUT_OFF_FOR);
        data.quests
            .spawns
            .iter()
            .filter(|(npc, _)| !failed.contains_key(npc) && !cut_off.contains_key(&(map, **npc)) && data.quests.npc(**npc).is_some_and(|t| t.brokers() && t.serves(race)))
            .flat_map(|(&npc, spots)| spots.iter().filter(|s| s.map_id == map).map(move |s| Broker { npc, spot: Position { x: s.x, y: s.y, z: s.z, heading: 0 } }))
            .collect()
    }

    /// Our stacks the broker should get, dearest first.
    fn broker_stacks(&self) -> Vec<(u32, u32, u64, u64)> {
        let mut rows: Vec<(u32, u32, u64, u64)> = self.stacks().iter().filter(|s| s.broker).map(|s| (s.object_id, s.item_id, s.count, s.price)).collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.2 * r.3));
        rows
    }

    /// The way to a broker: on foot, to it or a point near enough to talk to it, else by a flight
    /// (as `move_to_at` goes about it).
    fn broker_path(&mut self, b: &Broker) -> Option<Way> {
        let Some(nav) = self.nav_map() else { return Some(None) };
        let (from, to) = (self.world.position, b.spot);
        let path = nav.find_path([from.x, from.y, from.z], [to.x, to.y, to.z]).or_else(|| within_reach(&nav, from, to, NPC_REACH));
        if path.is_some_and(|p| !self.route_blocked(from, &p)) {
            return Some(None);
        }
        self.flight_detour(&nav, from, to, None, None, true).map(|f| Some(flight_way(&from, &f.start, f.seconds, &f.end, &to)))
    }

    /// The nearest broker on this map with a way to it (`nearest_reachable`); those without one are
    /// remembered. `careful`: not one whose way is too dangerous (`way_too_dangerous`), which
    /// `MarketPlan::risky` then names when no other is left.
    fn reachable_broker(&mut self, careful: bool) -> Option<(Broker, Way)> {
        let mut brokers = self.brokers();
        let here = self.world.position;
        let map = self.world.world_id;
        self.market.risky = None;
        for _ in 0..SAFE_BROKERS {
            let (found, cut_off) = nearest_reachable(brokers.clone(), &here, |b| self.broker_path(b));
            for npc in cut_off {
                info!(npc, map, "no path to this broker: looking for another");
                self.market.cut_off.insert((map, npc), Instant::now());
                brokers.retain(|b| b.npc != npc);
            }
            let (b, way) = found?;
            if !careful || way.is_some() || !self.way_too_dangerous(JobKind::Broker, b.npc, b.spot) {
                self.market.risky = None;
                return Some((b, way));
            }
            self.market.risky.get_or_insert(b.npc);
            // (nor one next to it: the same way)
            brokers.retain(|o| o.spot.distance(&b.spot) > ERRAND_DETOUR);
        }
        None
    }

    /// The broker errand: plan a visit when there is something to list, collect, relist or buy,
    /// and walk to the broker, or travel to a map with one. Returns true when busy with it.
    pub(super) fn market_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        if let Some((b, _)) = self.market.pending.filter(|(_, since)| since.elapsed() > PLAN_FOR) {
            self.market.pending = None;
            // (one by flight isn't planned again at once: each try costs kinah)
            if self.market.by_flight {
                info!(npc = b.npc, "the flight to the broker took too long: leaving it a while");
                self.market.cut_off.insert((self.world.world_id, b.npc), Instant::now());
            }
        }
        if self.market.pending.is_none() {
            // (its fees come out of the kinah we need to get off this map)
            if self.needs_fare().is_some() {
                return Ok(false);
            }
            if let Some(since) = self.market.away {
                return self.away_step(s, since);
            }
            let test = self.market.test;
            if !test && (self.market.last_visit.is_some_and(|t| t.elapsed() < VISIT_EVERY) || self.market.next_check.is_some_and(|t| Instant::now() < t)) {
                return Ok(false);
            }
            self.market.next_check = Some(Instant::now() + CHECK_EVERY);
            // (on a ledge or the like nothing has a path: that says nothing about the brokers)
            if self.stuck() {
                return Ok(false);
            }
            let here = self.world.position;
            let stacks = self.broker_stacks().len().min(self.market.free_listings());
            let free = self.free_slots();
            let settle = self.market.settle_waiting;
            let worth = stacks >= LIST_AT
                || (stacks > 0 && free <= NEAR_FREE)
                || settle
                || self.market.own.iter().any(|l| self.market.relist_due(l))
                || (self.market.last_buy_check.is_none_or(|t| t.elapsed() > BUY_EVERY) && self.kinah_now() > kinah_reserve(self.world.stats.level));
            let on_quest = self.on_quest();
            // (paths are looked for only when a trip to the nearest one is wanted at all)
            let nearest = self.brokers().iter().map(|b| b.spot.distance(&here)).min_by(f32::total_cmp);
            let early = self.market.first_look.is_some_and(|t| Instant::now() < t);
            if early && !test && free > LOW_FREE && nearest.is_none_or(|d| d > ERRAND_DETOUR) {
                return Ok(false);
            }
            if nearest.is_some_and(|d| !broker_wanted(test, stacks, free, d, worth, settle)) {
                return Ok(false);
            }
            let Some((b, way)) = self.reachable_broker(!test) else {
                if let Some(npc) = self.market.risky {
                    self.jobs.hold(JobKind::Broker, Instant::now());
                    self.post_errand(JobKind::Broker, npc, false);
                    return Ok(false);
                }
                return self.set_out_for_away_broker(s, test, stacks, free, on_quest);
            };
            let distance = way.unwrap_or_else(|| b.spot.distance(&here));
            let wanted = broker_wanted(test, stacks, free, distance, worth, settle);
            if !wanted || !self.jobs.ask(JobKind::Broker, Instant::now(), Ask { on_quest, distance, must: test }) {
                return Ok(false);
            }
            self.market.test = false;
            self.market.away_failed = None;
            info!(npc = b.npc, stacks, free, kinah = self.kinah_now(), distance = distance as i32, by_flight = way.is_some(), on_quest, test, "going to the broker");
            self.market.pending = Some((b, Instant::now()));
            self.market.by_flight = way.is_some();
            self.post_errand(JobKind::Broker, b.npc, true);
        }
        let Some((b, _)) = self.market.pending else { return Ok(false) };
        let visible = self.world.nearest_with_template(&[b.npc], 150.0, &|_| true).map(|n| (n.info.object_id, n.position));
        match visible {
            Some((object_id, at)) => self.move_to(s, at, 1.5, Goal::Broker { object_id })?,
            None => self.move_to(s, b.spot, 3.0, Goal::Broker { object_id: 0 })?,
        }
        if !self.on_the_way() {
            // (there was a path when we set out: a door or a shield shut it, or we were moved)
            warn!(npc = b.npc, "broker out of reach");
            self.market.cut_off.insert((self.world.world_id, b.npc), Instant::now());
            self.broker_failed();
            return Ok(false);
        }
        Ok(true)
    }

    /// No broker to be reached on this map: travel to one with a lot to list (`away_wanted`), as the
    /// same job as a visit here. Not from a group: it would lose us.
    fn set_out_for_away_broker(&mut self, s: &Session, test: bool, stacks: usize, free: usize, on_quest: bool) -> Result<bool, ClientError> {
        let last_visit = self.market.last_visit.map(|t| t.elapsed());
        if !test && (self.market.out_of_reach() || self.world.group.is_some() || !away_wanted(stacks, free, last_visit)) {
            return Ok(false);
        }
        // (no route, or no kinah for it: known before a quest is left for it)
        if self.away_route().is_none() {
            self.away_failed(if test { "no route (--broker-first)" } else { "no route" });
            return Ok(false);
        }
        if !self.jobs.ask(JobKind::Broker, Instant::now(), Ask { on_quest, distance: AWAY_DISTANCE, must: test }) {
            return Ok(false);
        }
        info!(map = self.world.world_id, stacks, free, kinah = self.kinah_now(), on_quest, test, "no broker in reach here: travelling to a map with one");
        self.market.test = false;
        self.market.away = Some(Instant::now());
        self.travel_to_broker(s)
    }

    /// On the way to a broker on another map: go on, or plan the visit once one is in reach.
    fn away_step(&mut self, s: &Session, since: Instant) -> Result<bool, ClientError> {
        // (joined a group on the way: it stays together)
        if self.world.group.is_some() {
            self.market.away = None;
            return Ok(false);
        }
        if since.elapsed() > AWAY_FOR {
            self.away_failed("it took too long");
            return Ok(false);
        }
        if let Some((b, way)) = self.reachable_broker(false) {
            info!(npc = b.npc, map = self.world.world_id, distance = way.unwrap_or_else(|| b.spot.distance(&self.world.position)) as i32, by_flight = way.is_some(), "going to the broker");
            self.market.away = None;
            self.market.away_failed = None;
            self.market.pending = Some((b, Instant::now()));
            self.market.by_flight = way.is_some();
            // (walked to from the next turn on)
            self.state = State::Idle { until: Instant::now() };
            return Ok(true);
        }
        self.travel_to_broker(s)
    }

    fn away_failed(&mut self, why: &str) {
        info!(map = self.world.world_id, kinah = self.kinah_now(), why, "no broker in reach: the merchants get what was for it");
        self.market.away = None;
        self.market.test = false;
        self.market.away_failed = Some(Instant::now());
    }

    /// The first hop towards the nearest other map with a broker of our race we know no reason not
    /// to go to (teleporters and portals, as quests do).
    fn away_route(&self) -> Option<(u32, crate::quests::Hop)> {
        let brain = self.brain.as_ref()?;
        let race = if self.race == Race::Asmodian { QuestRace::Asmodians } else { QuestRace::Elyos };
        let quests = &brain.data().quests;
        let here = self.world.world_id;
        // (this map's are out of reach; and with this map among them there is no route at all)
        let maps: Vec<u32> = quests
            .spawns
            .iter()
            .filter(|(npc, _)| !self.market.failed.contains_key(npc) && quests.npc(**npc).is_some_and(|t| t.brokers() && t.serves(race)))
            .flat_map(|(npc, spots)| spots.iter().map(move |s| (s.map_id, *npc)))
            .filter(|(map, npc)| *map != here && !self.market.cut_off.contains_key(&(*map, *npc)))
            .map(|(map, _)| map)
            .collect();
        brain.route_errand(&self.world, &maps)
    }

    /// Towards the nearest map with a broker: to the teleporter or portal of the next hop. The visit
    /// starts once there (`away_step`).
    fn travel_to_broker(&mut self, s: &Session) -> Result<bool, ClientError> {
        let Some((npc, hop)) = self.away_route() else {
            self.away_failed("no route");
            return Ok(false);
        };
        let Some(brain) = self.brain.take() else { return Ok(false) };
        debug!(npc, ?hop, map = self.world.world_id, "travelling to a broker");
        let r = self.go(s, &brain, 0, npc, Location::Travel { npc, hop }, |object_id| (Goal::Hop { object_id, hop, quest: 0 }, 1.5));
        self.brain = Some(brain);
        if matches!(r, Ok(false)) {
            self.away_failed("can't get to the teleporter or portal");
        }
        r
    }

    pub(super) fn broker_failed(&mut self) {
        self.market.away = None;
        if let Some((b, _)) = self.market.pending.take() {
            self.market.failed.insert(b.npc, Instant::now());
        }
    }

    /// At the broker: target it and open its dialog (`object_id` 0: only its spawn spot reached).
    pub(super) fn arrive_at_broker(&mut self, s: &Session, object_id: u32) -> Result<State, ClientError> {
        let now = Instant::now();
        if object_id == 0 {
            if self.market.pending.is_some_and(|(b, _)| self.world.nearest_with_template(&[b.npc], 30.0, &|_| true).is_none()) {
                warn!("no broker at its spawn spot");
                self.broker_failed();
            }
            return Ok(State::Idle { until: now + Duration::from_millis(300) });
        }
        self.market.visit = Visit::default();
        s.send(cm::target_select(object_id, false))?;
        s.send(cm::show_dialog(object_id))?;
        Ok(State::Brokering { object_id, stage: MarketStage::Dialog, since: now })
    }

    /// The broker's pages: open the broker window, then start once it shows.
    pub(super) fn on_broker_page(&mut self, s: &Session, page_object: u32, page: u16) -> Result<(), ClientError> {
        let State::Brokering { object_id, stage, .. } = self.state else { return Ok(()) };
        if page_object != object_id || page == 0 {
            return Ok(());
        }
        match stage {
            MarketStage::Dialog => {
                s.send(cm::dialog_select(object_id, dialog_action::OPEN_VENDOR, 0, page, 0))?;
                self.set_market_stage(MarketStage::Window);
            }
            MarketStage::Window => self.market_next(s)?,
            _ => {}
        }
        Ok(())
    }

    fn set_market_stage(&mut self, next: MarketStage) {
        if let State::Brokering { stage, since, .. } = &mut self.state {
            *stage = next;
            *since = Instant::now();
        }
    }

    /// Sends the visit's next request, or ends the visit.
    fn market_next(&mut self, s: &Session) -> Result<(), ClientError> {
        let State::Brokering { object_id, .. } = self.state else { return Ok(()) };
        if !self.market.visit.settled {
            self.market.visit.settled = true;
            s.send(cm::broker_settle_list(object_id, 0))?;
            self.set_market_stage(MarketStage::SettleList);
            return Ok(());
        }
        if !self.market.visit.registered {
            self.market.visit.registered = true;
            s.send(cm::broker_registered(object_id))?;
            self.set_market_stage(MarketStage::Registered);
            return Ok(());
        }
        if let Some(l) = self.market.visit.to_cancel.pop() {
            if self.free_slots() > 0 {
                info!(item = l.item_id, count = l.count, price = l.total_price, days_left = l.days_left, "taking a listing back to list it cheaper");
                s.send(cm::broker_cancel_registered(object_id, l.id))?;
                self.set_market_stage(MarketStage::Cancelling(l.id));
                return Ok(());
            }
        }
        // one listing per item where it fits in one stack: listings are few
        let stacks: Vec<(u32, u32, u64)> = self.broker_stacks().iter().map(|r| (r.0, r.1, r.2)).collect();
        let max_stack = |item: u32| self.brain.as_ref().and_then(|b| b.data().items.get(item)).map_or(1, |t| t.max_stack);
        if let Some((from, into, count)) = merge_pick(&stacks, max_stack, &self.market.visit.merge_tried) {
            debug!(from, into, count, "putting two stacks together");
            // a merge that does nothing isn't tried again this visit
            self.market.visit.merge_tried.insert(from);
            self.market.visit.merge_had = self.world.inventory.get(&from).map_or(0, |(_, n)| *n);
            s.send(cm::split_item(from, count, 0, into, 0, 0))?;
            self.set_market_stage(MarketStage::Merging(from));
            return Ok(());
        }
        // listing comes before buying: never put up what this visit bought
        let listings = self.market.own.len();
        if !self.market.visit.searched && !self.market.visit.no_more_listing && listings < MAX_LISTINGS {
            let next = self.broker_stacks().into_iter().find(|r| !self.market.visit.tried.contains(&r.0));
            if let Some((obj, ..)) = next {
                self.market.visit.tried.insert(obj);
                s.send(cm::broker_sell_window(obj))?;
                self.set_market_stage(MarketStage::Pricing(obj));
                return Ok(());
            }
        }
        // (with a slot far behind at every visit, else now and then)
        let due = |b: &Self| b.slots_behind() != 0 || b.market.last_buy_check.is_none_or(|t| t.elapsed() > BUY_EVERY);
        if !self.market.visit.searched && due(self) {
            self.market.visit.searched = true;
            self.market.last_buy_check = Some(Instant::now());
            if self.kinah_now() > kinah_reserve(self.world.stats.level) && self.free_slots() > 1 {
                let wants = self.buy_wants();
                let mut lists = searches(&wants);
                debug!(candidates = wants.len(), searches = lists.len(), behind = self.slots_behind(), "searching the broker");
                lists.reverse(); // popped from the end: best first
                self.market.visit.wants = wants;
                self.market.visit.searches = lists.into_iter().map(|ids| (ids, 0)).collect();
            }
        }
        if let Some((ids, page)) = self.market.visit.searches.pop().filter(|_| self.market.visit.sent < MAX_SEARCHES) {
            s.send(cm::broker_search(object_id, 6, page, &ids))?;
            self.market.visit.sent += 1;
            self.market.visit.search = (ids, page);
            self.set_market_stage(MarketStage::Searching);
            return Ok(());
        }
        if self.market.visit.answers > 0 && !self.market.visit.picked {
            self.market.visit.picked = true;
            self.pick_listings();
        }
        if let Some(b) = self.market.visit.to_buy.pop() {
            if b.cost <= self.kinah_now().saturating_sub(kinah_reserve(self.world.stats.level)) && self.free_slots() > 0 {
                let name = self.template(b.item).map(|t| t.name.clone()).unwrap_or_default();
                info!(listing = b.listing, item = b.item, name, count = b.count, cost = b.cost, kinah = self.kinah_now(), "buying on the broker");
                s.send(cm::buy_broker_item(object_id, b.listing, b.count))?;
                self.set_market_stage(MarketStage::Buying(b.listing));
                return Ok(());
            }
        }
        self.end_visit(s, object_id, true)
    }

    fn end_visit(&mut self, s: &Session, object_id: u32, ok: bool) -> Result<(), ClientError> {
        s.send(cm::close_dialog(object_id))?;
        if ok {
            let v = &self.market.visit;
            info!(listed = v.listed, relisted = v.relisted, merged = v.merged, bought = v.bought, listings = self.market.own.len(), kinah = self.kinah_now(), "broker visit over");
            self.market.pending = None;
        } else {
            self.broker_failed();
        }
        if self.market.own_known {
            self.market.keep_listings();
        }
        self.market.last_visit = Some(Instant::now());
        self.state = State::Idle { until: Instant::now() + Duration::from_millis(700) };
        Ok(())
    }

    /// The searches are answered: what to buy of what they found, leaving out what another of our
    /// bots is about to buy; and which slots far behind the broker had nothing for.
    fn pick_listings(&mut self) {
        let now = Instant::now();
        let budget = gear_budget(self.kinah_now(), self.world.stats.level);
        let (carried, running) = self.carried_scrolls();
        let scrolls = (BUFF_SCROLLS.saturating_sub(carried), RUN_SCROLLS.saturating_sub(running));
        let behind = self.slots_behind();
        let me = &self.market.name;
        let (found, wants) = (&self.market.visit.found, &self.market.visit.wants);
        // (chosen and claimed under one lock: two bots at the broker don't pick the same piece)
        let mut picks = {
            let mut claims = CLAIMS.lock().unwrap_or_else(|e| e.into_inner());
            claims.retain(|_, (_, t)| t.elapsed() < CLAIM_FOR);
            let taken: HashSet<u32> = claims.iter().filter(|(_, (who, _))| who != me).map(|(id, _)| *id).collect();
            let picks = pick_buys(found, wants, budget, scrolls, me, &taken);
            claims.extend(picks.iter().map(|b| (b.listing, (me.clone(), now))));
            picks
        };
        let dear = found.iter().filter(|l| matches!(wants.get(&l.item_id), Some(Want::Gear { cap, .. }) if l.total_price > cap.saturating_mul(l.count))).count();
        info!(found = found.len(), picks = picks.len(), budget = budget.0, budget_other = budget.1, searches = self.market.visit.sent, too_dear = dear, behind, "broker search");
        for l in found.iter().take(10) {
            debug!(item = l.item_id, count = l.count, price = l.total_price, avg = l.avg_price, seller = %crate::coord::BotName(&l.seller), split = l.split, "broker listing");
        }
        let filled = picks.iter().fold(0u64, |mask, b| match wants.get(&b.item) {
            Some(Want::Gear { slot, .. }) => mask | slot,
            _ => mask,
        });
        for bit in (0..64).map(|i| 1u64 << i).filter(|b| behind & b != 0) {
            if filled & bit != 0 {
                self.market.lacks.remove(&bit);
            } else {
                self.market.lacks.insert(bit, now);
            }
        }
        picks.reverse(); // popped from the end: best first
        self.market.visit.to_buy = picks;
    }

    /// The broker had nothing suitable for `slot` lately, or none can be reached: a merchant may do.
    pub(super) fn broker_lacks(&self, slot: u64) -> bool {
        self.market.out_of_reach() || self.market.lacks.get(&slot).is_some_and(|t| t.elapsed() < LACKS_FOR)
    }

    /// What we would buy, by item id: gear upgrades for slots, and our class's buff scrolls and wind serums
    /// while we carry few.
    fn buy_wants(&self) -> HashMap<u32, Want> {
        let Some(brain) = self.brain.as_ref() else { return HashMap::new() };
        let data = brain.data();
        let level = self.world.stats.level.clamp(1, 255) as u8;
        let tradeable = data.items.items.values().filter(|t| t.tradeable() && t.price > 0 && t.level <= level && t.gear().is_some());
        let mut wants: HashMap<u32, Want> = self
            .upgrades(tradeable)
            .into_iter()
            .map(|u| (u.item, Want::Gear { slot: u.slot, gain: u.gain, behind: u.behind, cap: price_cap(u.price, u.behind) }))
            .collect();
        // a stigma for a free slot that no stigma in the cube fills, when the fee stays affordable
        // (all stigmas count as one slot: one per visit)
        let free = self.free_stigma_slots();
        if free.len() > self.spare_stigmas().len() && super::stigma::affordable(self.kinah_now(), 25_000) {
            let held: Vec<u32> = self.world.inventory.values().map(|(id, _)| *id).collect();
            wants.extend(
                data.items
                    .items
                    .values()
                    .filter(|t| t.tradeable() && t.is_stigma() && !held.contains(&t.id))
                    .map(|t| (t, self.stigma_score(t)))
                    .filter(|(_, score)| *score > 0.0)
                    .map(|(t, score)| (t.id, Want::Gear { slot: aion_data::slot::ALL_STIGMAS, gain: score, behind: false, cap: price_cap(t.price, true) })),
            );
        }
        let buffs = buffs_for(is_magical_class(self.class_now()));
        let (carried, running) = self.carried_scrolls();
        wants.extend(data.items.items.values().filter(|t| t.tradeable() && t.level <= level.max(10)).filter_map(|t| match t.consumable() {
            Some(Consumable::Buff(Buff::RunSpeed)) => (running < RUN_SCROLLS).then_some((t.id, Want::RunScroll)),
            Some(Consumable::Buff(b)) if buffs.contains(&b) => (carried < BUFF_SCROLLS).then_some((t.id, Want::Scroll)),
            _ => None,
        }));
        if level >= SERUMS_FROM {
            let held = self.serums();
            wants.extend(data.items.items.values().filter(|t| t.tradeable() && t.price > 0 && t.level <= level).filter_map(|t| {
                let secs = Serum::of(data, t, 0).filter(|s| !s.divine)?.secs;
                let need = serums_short(&held, secs);
                (need > 0).then_some((t.id, Want::Serum { secs, need, cap: price_cap(t.price, false) }))
            }));
        }
        wants
    }

    /// Our class's buff scrolls for fights in the cube, and the running scrolls.
    fn carried_scrolls(&self) -> (u64, u64) {
        let Some(brain) = self.brain.as_ref() else { return (0, 0) };
        let buffs = buffs_for(is_magical_class(self.class_now()));
        self.cube_stacks().fold((0, 0), |(fight, run), (_, i, n)| match brain.data().items.get(i).and_then(|t| t.consumable()) {
            Some(Consumable::Buff(Buff::RunSpeed)) => (fight, run + n),
            Some(Consumable::Buff(b)) if buffs.contains(&b) => (fight + n, run),
            _ => (fight, run),
        })
    }

    /// SM_BROKER_SERVICE during a visit (and the settle icon any time).
    pub(super) fn on_market_packet(&mut self, s: &Session, packet: &ServerPacket) -> Result<(), ClientError> {
        let ServerPacket::Broker(p) = packet else { return Ok(()) };
        if let BrokerPacket::SettledIcon { kinah } = p {
            if !self.market.settle_waiting {
                info!(kinah, "sold or expired broker listings are waiting");
            }
            self.market.settle_waiting = true;
        }
        let State::Brokering { object_id, stage, .. } = self.state else { return Ok(()) };
        match (p, stage) {
            (BrokerPacket::Settled { items, kinah }, MarketStage::SettleList) => {
                self.market.settle_waiting = false;
                if items.is_empty() {
                    return self.market_next(s);
                }
                // unsold after its whole time on the broker: nobody wants it, a merchant gets it
                for it in items.iter().filter(|it| it.earned == 0) {
                    self.market.merchant_only.insert(it.item_id);
                }
                info!(kinah, sold = items.iter().filter(|it| it.earned > 0).count(), unsold = items.iter().filter(|it| it.earned == 0).count(), "collecting from the broker");
                s.send(cm::broker_settle_account(object_id))?;
                self.set_market_stage(MarketStage::Settling);
            }
            (BrokerPacket::Settled { .. } | BrokerPacket::RemoveSettledIcon, MarketStage::Settling) => self.market_next(s)?,
            (BrokerPacket::Registered(list), _) => {
                self.market.own = list.clone();
                self.market.own_known = true;
                if stage == MarketStage::Registered {
                    debug!(listings = list.len(), oldest_days_left = list.iter().map(|l| l.days_left).min(), "our broker listings");
                    let due: Vec<OwnListing> = list.iter().filter(|l| self.market.relist_due(l)).cloned().collect();
                    for l in &due {
                        let unit = l.total_price / l.count.max(1);
                        self.market.relist_price.insert(l.item_id, unit * self.market.relist_percent as u64 / 100);
                    }
                    self.market.visit.to_cancel = due;
                    self.market_next(s)?;
                }
            }
            (BrokerPacket::Cancelled { id }, MarketStage::Cancelling(want)) if *id == want => {
                self.market.visit.relisted += 1;
                self.market.own.retain(|l| l.id != *id);
                self.market.listed_at.remove(id);
                self.market_next(s)?;
            }
            (BrokerPacket::SellWindow { object_id: item, low, .. }, MarketStage::Pricing(want)) if *item == want => self.list_item(s, object_id, want, *low)?,
            (BrokerPacket::RegisterResult { message, listing }, MarketStage::Listing(_)) => {
                match listing {
                    Some(l) if *message == 0 => {
                        info!(item = l.item_id, count = l.count, price = l.total_price, "listed on the broker");
                        self.stats.listed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        self.market.visit.listed += 1;
                        self.market.own.retain(|o| o.id != l.id);
                        self.market.own.push(l.clone());
                        self.market.listed_at.insert(l.id, Instant::now());
                        self.market.relist_price.remove(&l.item_id);
                    }
                    _ => {
                        warn!(message, "the broker refused the listing");
                        self.market.visit.no_more_listing = true;
                    }
                }
                self.market_next(s)?;
            }
            (BrokerPacket::Searched { total, page, items }, MarketStage::Searching) => {
                let v = &mut self.market.visit;
                v.answers += 1;
                v.found.extend(items.iter().filter(|l| v.wants.contains_key(&l.item_id)).cloned());
                // more than one answer holds: the next ones after it
                if *total > *page as u32 * 9 + RESULTS && !items.is_empty() {
                    v.searches.push((std::mem::take(&mut v.search.0), page + RESULT_PAGES));
                }
                self.market_next(s)?;
            }
            // the server shows the search again after a purchase
            (BrokerPacket::Searched { .. }, MarketStage::Buying(_)) => {
                self.stats.bought.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.market.visit.bought += 1;
                self.market_next(s)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Prices an item with the broker's lowest listing and lists it, or leaves it to the merchant.
    fn list_item(&mut self, s: &Session, broker: u32, object_id: u32, low: u64) -> Result<(), ClientError> {
        let Some(&(item_id, count)) = self.world.inventory.get(&object_id) else { return self.market_next(s) };
        let npc_price = self.brain.as_ref().and_then(|b| b.data().items.get(item_id)).map_or(0, |t| t.price);
        let relist = self.market.relist_price.get(&item_id).copied();
        let percent = self.market.fee_percent();
        let ours = self.market.own.iter().any(|l| l.item_id == item_id && l.total_price / l.count.max(1) == low);
        let Some(unit) = price_for(low, npc_price, self.market.price_factor, relist, ours, percent) else {
            info!(item = item_id, low, npc_price, "not worth the broker: for the merchant");
            self.market.merchant_only.insert(item_id);
            return self.market_next(s);
        };
        // at least 10 (the server may add a tax on top)
        let fee = (unit * count * percent / 100).max(10);
        if self.kinah_now() < fee * 2 {
            debug!(fee, kinah = self.kinah_now(), "no kinah for the broker fee");
            self.market.visit.no_more_listing = true;
            return self.market_next(s);
        }
        debug!(item = item_id, count, unit, low, npc_price, "listing");
        s.send(cm::register_broker_item(broker, object_id, unit, count, true))?;
        self.set_market_stage(MarketStage::Listing(object_id));
        Ok(())
    }

    /// Timeouts: a broker that doesn't open fails; an unanswered step is skipped.
    pub(super) fn market_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        let State::Brokering { object_id, stage, since } = self.state else { return Ok(()) };
        match stage {
            MarketStage::Dialog if since.elapsed() > ANSWER_TIMEOUT => {
                warn!("broker didn't answer");
                self.end_visit(s, object_id, false)?;
            }
            // the window may come without a new page: the broker is targeted, go on
            MarketStage::Window if since.elapsed() > WINDOW_WAIT => self.market_next(s)?,
            MarketStage::Dialog | MarketStage::Window => {}
            // the source stack is gone or smaller: merged
            MarketStage::Merging(from) if self.world.inventory.get(&from).is_none_or(|(_, n)| *n != self.market.visit.merge_had) => {
                self.market.visit.merged += 1;
                self.stats.relisted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.market_next(s)?;
            }
            MarketStage::Buying(listing) if since.elapsed() > ANSWER_TIMEOUT => {
                info!(listing, kinah = self.kinah_now(), "the broker purchase didn't go through: sold to someone else?");
                self.market_next(s)?;
            }
            _ if since.elapsed() > ANSWER_TIMEOUT => {
                debug!(?stage, "no broker answer: next step");
                self.market_next(s)?;
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing(id: u32, item_id: u32, total_price: u64, count: u64, seller: &str, split: bool) -> Listing {
        Listing { id, item_id, total_price, avg_price: 0, count, seller: seller.into(), split }
    }

    /// On a quest the broker waits unless it is a short detour; off a quest it is visited for a lot
    /// to list, sales to collect, or what is worth it when near - not 1.5 km for one stack.
    #[test]
    fn broker_trips_wait_for_the_quest() {
        // when a visit is wanted at all (when it may set out is `jobs`' call): (test, stacks, free,
        // distance, worth, settle)
        assert!(!broker_wanted(false, 1, 4, 1494.0, true, false), "one stack across the map");
        assert!(broker_wanted(false, 6, 10, 1494.0, true, false), "a lot to list");
        assert!(broker_wanted(false, 3, 4, 1494.0, true, false), "the cube nearly full");
        assert!(broker_wanted(false, 0, 20, 1494.0, false, true), "sales to collect");
        assert!(broker_wanted(false, 1, 20, 300.0, true, false), "near");
        assert!(broker_wanted(true, 0, 20, 1494.0, false, false), "test");
    }

    #[test]
    fn prices() {
        // under the cheapest listing
        assert_eq!(price_for(1000, 100, 3.0, None, false, 2), Some(950));
        assert_eq!(price_for(1000, 100, 3.0, None, true, 2), Some(1000), "our own");
        // taken back to be listed cheaper: at most that, and to the merchant once it is too little
        assert_eq!(price_for(1000, 100, 3.0, Some(400), false, 2), Some(400));
        assert_eq!(price_for(0, 100, 3.0, Some(20), false, 2), None);
        // nobody lists it: the item's price × factor
        assert_eq!(price_for(0, 100, 3.0, None, false, 2), Some(300));
        assert_eq!(price_for(0, 100, 0.5, None, false, 2), Some(50));
        // a merchant pays a fifth of the price: under that, or just over it before the fee, he gets it
        assert_eq!(price_for(90, 100, 3.0, None, false, 2), Some(85));
        assert_eq!(price_for(21, 100, 3.0, None, false, 2), None);
        assert_eq!(price_for(0, 100, 0.2, None, false, 2), None);
        assert_eq!(price_for(0, 0, 3.0, None, false, 2), None);
    }

    #[test]
    fn listings_outlast_a_run() {
        let l = |id| OwnListing { id, item_id: 2, total_price: 3_000_000_000_000, count: 4, days_left: 5 };
        let name = "Botlistingtest".to_string();
        let new = || MarketPlan::new(false, 3.0, 0, 75, name.clone());
        // nothing stored: all places may be free
        let mut m = new();
        assert!(!m.own_known && m.free_listings() == 15);
        m.own = (0..11).map(l).collect();
        m.own_known = true;
        m.keep_listings();
        let m = new();
        assert!(m.own_known && m.free_listings() == 4);
        // something sold: how many places that frees is seen at the broker
        assert_eq!(MarketPlan { settle_waiting: true, ..new() }.free_listings(), 15);
        // as text, with one that has none listed and a line that doesn't read
        let all = BTreeMap::from([("Bota".to_string(), vec![l(1), l(2)]), ("Botb".to_string(), Vec::new())]);
        let text = listings_to_text(&all);
        assert_eq!(text, "Bota 1:2:3000000000000:4:5 2:2:3000000000000:4:5\nBotb\n");
        assert_eq!(listings_from_text(&format!("{text}Botc 1:x\n\n")), all);
    }

    #[test]
    fn the_last_listings_cost_more() {
        let l = |id| OwnListing { id, item_id: 2, total_price: 100, count: 1, days_left: 7 };
        let mut m = MarketPlan::new(false, 3.0, 0, 75, String::new());
        m.own = (0..9).map(l).collect();
        assert_eq!(m.fee_percent(), 2);
        m.own.push(l(9));
        assert_eq!(m.fee_percent(), 4);
        // just worth it for 2 %, not for 4
        assert_eq!(price_for(2070, 10_000, 3.0, None, true, 2), Some(2070));
        assert_eq!(price_for(2070, 10_000, 3.0, None, true, 4), None);
    }

    #[test]
    fn relisting_after_hours() {
        let l = |id, days_left| OwnListing { id, item_id: 2, total_price: 100, count: 1, days_left };
        assert_eq!((hours_up(7), hours_up(6), hours_up(0)), (0, 24, 168));
        // off by default
        let mut m = MarketPlan::new(false, 3.0, 0, 75, String::new());
        assert!(!m.relist_due(&l(1, 0)));
        // after 48 hours: by the server's days …
        m.relist_hours = 48;
        assert!(!m.relist_due(&l(1, 7)) && !m.relist_due(&l(1, 6)) && m.relist_due(&l(1, 5)));
        // … and by our own clock for what we listed this run
        m.relist_hours = 1;
        m.listed_at.insert(9, Instant::now());
        assert!(!m.relist_due(&l(9, 7)));
        if let Some(earlier) = Instant::now().checked_sub(Duration::from_secs(3700)) {
            m.listed_at.insert(9, earlier);
            assert!(m.relist_due(&l(9, 7)));
        }
    }

    #[test]
    fn stacks_put_together() {
        let max = |item: u32| if item == 7 { 100 } else { 1 };
        let none = HashSet::new();
        // two potions and three: the two go into the three
        assert_eq!(merge_pick(&[(1, 7, 2), (2, 7, 3), (3, 9, 1), (4, 9, 1)], max, &none), Some((1, 2, 2)));
        // gear doesn't stack; a single stack has nothing to merge with; full stacks are left alone
        assert_eq!(merge_pick(&[(3, 9, 1), (4, 9, 1), (5, 7, 40)], max, &none), None);
        assert_eq!(merge_pick(&[(1, 7, 100), (2, 7, 100)], max, &none), None);
        // only as much as fits
        assert_eq!(merge_pick(&[(1, 7, 30), (2, 7, 90), (3, 7, 100)], max, &none), Some((1, 2, 10)));
        // a merge that did nothing isn't picked again
        assert_eq!(merge_pick(&[(1, 7, 2), (2, 7, 3)], max, &HashSet::from([1])), None);
    }

    #[test]
    fn buying() {
        let gear = |slot, gain, behind, cap| Want::Gear { slot, gain, behind, cap };
        let wants: HashMap<u32, Want> =
            [(10, gear(8, 20.0, false, 5000)), (11, gear(8, 30.0, false, 5000)), (12, gear(32, 5.0, false, 150)), (13, gear(4096, 9.0, true, 900)), (50, Want::Scroll)].into();
        let listings = [
            listing(1, 10, 1000, 1, "Other", false),
            listing(2, 11, 3000, 1, "Other", false), // same slot, worse value
            listing(3, 12, 100, 1, "Other", false),
            listing(4, 12, 50, 1, "Me", false),      // ours
            listing(5, 99, 10, 1, "Other", false),   // not wanted
            listing(6, 50, 400, 4, "Other", true),   // 100 each, split
            listing(7, 50, 300, 10, "Other", false), // 30 each, but 10 > wanted and no split
            listing(8, 13, 901, 1, "Other", false),  // above its price limit
        ];
        let none = HashSet::new();
        let ids = |budget, scrolls, taken: &HashSet<u32>| pick_buys(&listings, &wants, budget, (scrolls, 0), "Me", taken).iter().map(|b| (b.listing, b.count, b.cost)).collect::<Vec<_>>();
        assert_eq!(ids((4000, 2000), 3, &none), [(1, 1, 1000), (3, 1, 100), (6, 3, 300)]);
        // a small budget buys what fits
        assert_eq!(ids((200, 150), 0, &none), [(3, 1, 100)]);
        // another bot is buying those
        assert_eq!(ids((4000, 4000), 0, &HashSet::from([1, 3])), [(2, 1, 3000)]);
        // a slot far behind goes first, whatever the others gain
        let mut cheaper = listings.to_vec();
        cheaper[7].total_price = 900;
        assert_eq!(pick_buys(&cheaper, &wants, (4000, 2000), (0, 0), "Me", &none)[0], Buy { listing: 8, item: 13, count: 1, cost: 900 });
        // running scrolls have their own count, and what the others leave of the money
        let wants: HashMap<u32, Want> = [(50, Want::Scroll), (74, Want::RunScroll)].into();
        let listings = [listing(1, 50, 500, 5, "Other", true), listing(2, 74, 250, 5, "Other", true)];
        let counts = |budget, scrolls| pick_buys(&listings, &wants, budget, scrolls, "Me", &none).iter().map(|b| (b.item, b.count)).collect::<Vec<_>>();
        assert_eq!(counts((4000, 2000), (5, 5)), [(50, 5), (74, 5)]);
        assert_eq!(counts((4000, 2000), (0, 2)), [(74, 2)]);
        assert_eq!(counts((4000, 400), (3, 5)), [(50, 3), (74, 2)]);
        assert_eq!((price_cap(1000, true), price_cap(1000, false), price_cap(0, true)), (1500, 1000, 0));
    }

    /// The strongest wind serums first, the weaker only for what is still missing, none above their price limit.
    #[test]
    fn buying_serums() {
        let serum = |secs, need| Want::Serum { secs, need, cap: 100 * secs as u64 };
        let wants: HashMap<u32, Want> = [(1, serum(12, 2)), (2, serum(60, 3)), (3, serum(48, 3))].into();
        let listings = [
            listing(1, 1, 5000, 10, "Other", true),
            listing(2, 2, 4000, 1, "Other", false),
            listing(3, 2, 6001, 1, "Other", false), // too dear
            listing(4, 3, 3000, 1, "Other", true),
        ];
        let buys = |listings: &[Listing], budget| pick_buys(listings, &wants, (0, budget), (0, 0), "Me", &HashSet::new()).iter().map(|b| (b.listing, b.count, b.cost)).collect::<Vec<_>>();
        // (one of 12 s or more is held: with the two better ones that makes three)
        assert_eq!(buys(&listings, 10_000), [(2, 1, 4000), (4, 1, 3000)]);
        assert_eq!(buys(&listings[..1], 10_000), [(1, 2, 1000)]);
        assert_eq!(buys(&listings, 4600), [(2, 1, 4000), (1, 1, 500)]);
    }

    /// Every wanted id is searched for, slots far behind first, in lists one search takes.
    #[test]
    fn searches_cover_the_wants() {
        let mut wants: HashMap<u32, Want> = (0..700).map(|i| (i, Want::Gear { slot: 8, gain: i as f32, behind: i < 10, cap: 1 })).collect();
        wants.insert(1000, Want::Scroll);
        let lists = searches(&wants);
        assert_eq!(lists.iter().map(Vec::len).collect::<Vec<_>>(), [300, 300, 101]);
        assert_eq!(lists[0][..12], [1000, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0, 699]);
        assert_eq!(lists[2][100], 10);
        let many = (0..10_000).map(|i| (i, Want::Scroll)).collect();
        assert_eq!(searches(&many).len(), MAX_SEARCHES);
        assert!(searches(&HashMap::new()).is_empty());
    }

    /// The nearest broker with a way to it; cut-off ones nearer than it are noted, farther ones not
    /// looked at.
    #[test]
    fn a_broker_with_a_path_is_chosen() {
        let at = |npc: u32, x: f32| Broker { npc, spot: Position { x, ..Position::default() } };
        let here = Position::default();
        let brokers = vec![at(3, 300.0), at(1, 100.0), at(2, 200.0), at(1, 150.0)];
        let mut asked = Vec::new();
        let (found, cut_off) = nearest_reachable(brokers.clone(), &here, |b| {
            asked.push(b.spot.x as i32);
            (b.npc == 2).then_some(None)
        });
        assert_eq!((found.map(|(b, _)| b.npc), cut_off), (Some(2), vec![1]));
        assert_eq!(asked, vec![100, 150, 200], "nearest first, no further than the one it takes");
        // another spot of the same broker can be reached
        assert_eq!(nearest_reachable(brokers.clone(), &here, |b| (b.spot.x == 150.0).then_some(None)), (Some((at(1, 150.0), None)), vec![]));
        assert_eq!(nearest_reachable(brokers.clone(), &here, |_| None), (None, vec![1, 2, 3]));
        assert_eq!(nearest_reachable(Vec::new(), &here, |_| Some(None)), (None, vec![]));
        // one only a flight gets to: when there is none to walk to, the shortest way
        let one_to_walk_to = |b: &Broker| Some((b.npc != 3).then_some(900.0));
        assert_eq!(nearest_reachable(brokers.clone(), &here, one_to_walk_to).0.map(|(b, way)| (b.npc, way)), Some((3, None)));
        let flights = |b: &Broker| (b.npc != 1).then_some(Some(if b.npc == 2 { 900.0 } else { 700.0 }));
        let (found, cut_off) = nearest_reachable(brokers, &here, flights);
        assert_eq!((found.map(|(b, way)| (b.npc, way)), cut_off), (Some((3, Some(700.0))), vec![1]));
    }

    /// Eltnen's town, from the land under it: near as the crow flies, a long way by its flight, so
    /// no trip for a few stacks.
    #[test]
    fn a_broker_overhead_is_far_by_flight() {
        let p = |x: f32, y: f32, z: f32| Position { x, y, z, heading: 0 };
        let (here, broker) = (p(400.0, 2650.0, 154.0), p(330.0, 2720.0, 264.0));
        assert!(here.distance(&broker) < NEAR_BROKER);
        let way = flight_way(&here, &p(1400.0, 2650.0, 300.0), 60.0, &p(344.0, 2726.0, 264.0), &broker);
        assert!(way > 1000.0 + 60.0 * RUN_SPEED && !broker_wanted(false, 1, 20, way, true, false), "{way}");
    }

    /// Another map's broker only for a lot to list, once an hour at most.
    #[test]
    fn trips_to_other_maps_are_rare() {
        assert!(!away_wanted(2, 4, None) && !away_wanted(3, 10, None));
        assert!(away_wanted(6, 10, None) && away_wanted(3, 4, None));
        assert!(!away_wanted(6, 10, Some(Duration::from_secs(30 * 60))));
        assert!(away_wanted(6, 10, Some(Duration::from_secs(60 * 60))));
        // held for a broker, unless none could be reached lately
        let mut m = MarketPlan::new(false, 3.0, 0, 75, String::new());
        assert!(!m.out_of_reach() && !m.busy());
        m.away_failed = Some(Instant::now());
        assert!(m.out_of_reach());
        m.away = Some(Instant::now());
        assert!(m.busy());
    }
}
