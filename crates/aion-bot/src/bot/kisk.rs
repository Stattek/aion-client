//! Kisks for sieges: a portable bind stone near the fortress, so that a death costs a walk of a few
//! hundred metres and not the flight from the obelisk (`siege` calls `kisk_step` while its bot is on the
//! fortress's map and not yet on its way to the gate).
//!
//! Server (`ToyPetSpawnAction`, `KiskAI`, `KiskService`, `Kisk`): CM_USE_ITEM on the kisk, standing on the
//! ground, starts a 10 s cast that a move or a hit cancels; then the item is gone, the kisk stands at our
//! feet for 2 h and asks us to bind (SM_QUESTION_WINDOW 160018, the kisk as sender). The others talk to
//! it (CM_SHOW_DIALOG) and get the same question. Everyone may have one kisk standing, all kisks share a
//! cooldown of 30 min, and zones without the BIND flag refuse them (`SiegeData::kisk_forbidden`). When a
//! siege starts, enemy kisks inside the FORT zone are destroyed: one placed before stands outside it.
//! After a death CM_REVIVE `KISK` brings us back at it with 30 % HP and MP and takes one of its revives.
//!
//! Who brings one (`carriers`): three bots of a group a Group Kisk, three of an alliance an Alliance Kisk,
//! the others for when the first is used up; a bot alone a Group Kisk of its own (the Personal one costs the
//! same, has 3 revives instead of 18 and isn't sold in Reshanta). They buy it in Reshanta where they
//! arrive, when a merchant is a short walk away; without one the bot goes to the siege all the same.
//!
//! Never without one (2026-12-24: 15 of 15 used up within half an hour, one replaced): with `LOW` revives left the
//! next carrier who comes back to life there places its own beside it (`succeed_kisk`), and the others bind
//! to that one when they next do. When a team has none left at all, `fetch_kisk` sends for another.
//!
//! The group waits for it (`kisk_awaited`): in the siege of 2026-12-25 40 bots in groups went past the landing
//! place to the gate while a member was on its way with a kisk. Those who bring none wait where we land, `WAIT_FOR` in
//! all and only while somebody really brings one, and bind to it. Who comes back to life far away without one
//! buys one by the way (`kisk_seller`).
//!
//! Destroyed, not used up: before the siege the next carrier puts its own where the lost one stood, and with none
//! left in the team one member fetches another, when there is time for it (`fetch_before_start`). Once the siege
//! is on one carrier leaves the fight to place its own where we land (`kisk_replace`); the others bind to it
//! when they come by. One that stands by an artifact we lost is given up (`given_up`): among enemy guards.
//!
//! What stands where is shared between our bots (`STANDING`): members come to bind from out of sight.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session, WorldEvent};
use aion_data::kisks::{self, KiskKind};
use aion_data::{Prism, QuestRace};
use aion_nav::query::path_len;
use aion_nav::NavMap;
use aion_proto::game::cm;
use aion_proto::game::types::Position;
use tracing::{debug, info, warn};

use super::bags::KINAH;
use super::{Bot, Goal, State};
use crate::coord::BotName;

/// STR_ASK_REGISTER_BINDSTONE.
pub(super) const KISK_QUESTION: u32 = 160018;
/// How many of a group or alliance bring a kisk (a bot alone: one).
const CARRIERS: usize = 3;
/// A kisk with this many revives left (or fewer) needs a successor.
const LOW: u32 = 5;
/// The successor goes this near to it (we come back to life within 30 m of it).
const BESIDE: f32 = 30.0;
/// Kinah left after buying one: teleports to and from the Abyss.
const KINAH_LEFT: u64 = 50_000;
/// A merchant is worth it within this walk, and given up after this long.
const BUY_WALK: f32 = 400.0;
const BUY_FOR: Duration = Duration::from_secs(3 * 60);
/// With none left (`fetch_kisk`) a longer walk is worth it.
const FETCH_WALK: f32 = 800.0;
/// Fetching another ends after this long, or this many more deaths, without being bound to one.
const FETCH_FOR: Duration = Duration::from_secs(20 * 60);
const FETCH_DEATHS: u32 = 2;
/// Purchases, casts and binds that failed this often aren't tried again in this siege; casts broken off
/// by a hit or a move count by themselves.
const TRIES: u32 = 2;
const CANCELS: u32 = 4;
/// The cast is 10 s; no answer after this long: refused.
const CAST_WAIT: Duration = Duration::from_secs(13);
const COOLDOWN: Duration = Duration::from_secs(30 * 60);
/// The question of a kisk just placed comes within this.
const JUST_PLACED: Duration = Duration::from_secs(10);
/// One of a team places at a time: the others wait this long for their kisk to appear.
const CLAIM_FOR: Duration = Duration::from_secs(20);
/// A kisk this far from where we land (or nearer) is one for this siege.
const KISK_NEAR: f32 = 900.0;
/// Once the siege is on we go this far out of our way to bind to one, by a walk of at most `PASSING_WALK`.
const PASSING: f32 = 150.0;
const PASSING_WALK: f32 = 250.0;
/// The others wait this long for their group's kisk, all in all for one siege.
const WAIT_FOR: Duration = Duration::from_secs(90);
/// At the place, but under attack or another of the team at it: it is tried again for this long.
const PLACE_FOR: Duration = Duration::from_secs(45);
/// On the way to the siege's map a merchant may be this far out of the way.
const DETOUR: f32 = 150.0;
/// No merchant near: looked for again this far from there.
const LOOK_AGAIN: f32 = 150.0;
/// Not worth binding to with less time left.
const TIME_LEFT: Duration = Duration::from_secs(5 * 60);
/// Within sight of where it should stand.
const IN_SIGHT: f32 = 25.0;
/// The client offers the kisk 10 s after the death window, which opens when the death animation ends
/// (6.4 s at most, `PlayerReviveService.getDeathWindowDelayMillis`).
pub(super) const REVIVE_WAIT: Duration = Duration::from_secs(17);

/// Before the siege: this much farther from guards and monsters than they notice us, and this far
/// outside every FORT zone (bots stop up to 10 m from the spot); at most this walk to the gate.
/// (Where no ground is that clear, as off one gate of 1132, `CLEAR_LEAST` does.)
const CLEAR: f32 = 20.0;
const CLEAR_LEAST: f32 = 8.0;
const FORT_MARGIN: f32 = 15.0;
const EARLY_WALK: f32 = 900.0;
/// During it: where kisks aren't allowed at the landing place, the nearest ground within this.
const LATE_REACH: f32 = 80.0;
const AT_PLACE: f32 = 3.0;
/// At the landing place, coming back from the fight to put a kisk there (`siege` lands this near it too).
const AT_LANDING: f32 = 10.0;
/// Coming back for that is given up after this long.
const REPLACE_FOR: Duration = Duration::from_secs(3 * 60);
/// A kisk this near to where we land or wait is where we would put one (`LATE_REACH` and a bit): not given up for
/// an enemy artifact near there.
const BY_SPOT: f32 = 90.0;
/// Fetching another before the siege: on foot this fast (m/s), and back this long before the start.
const WALK_SPEED: f32 = 5.0;
const FETCH_SPARE: Duration = Duration::from_secs(60);

/// Messages (`SM_SYSTEM_MESSAGE`): the cast was broken off (STR_ITEM_CANCELED).
const MSG_CANCELED: u32 = 1300427;
/// STR_BINDSTONE_ALREADY_INSTALLED: we have one standing.
const MSG_HAVE_ONE: u32 = 1390160;
/// STR_CANNOT_USE_ITEM_INVALID_LOCATION, STR_CANNOT_REGISTER_BINDSTONE_FAR_FROM_NPC,
/// STR_CANNOT_USE_BINDSTONE_ITEM_NOT_PROPER_AREA / _TIME / _WHILE_FLYING.
const MSG_REFUSED: [u32; 5] = [1300426, 1300800, 1300804, 1300805, 1300806];
/// STR_BINDSTONE_ALREADY_REGISTERED: bound to this one.
const MSG_BOUND_ALREADY: u32 = 1390161;
/// STR_CANNOT_REGISTER_BINDSTONE_HAVE_NO_AUTHORITY, _FULL.
const MSG_NOT_FOR_US: [u32; 2] = [1300799, 1400247];

/// A kisk of our race one of our bots has seen.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Standing {
    creator: u32,
    use_mask: u32,
    members: u32,
    max_members: u32,
    revives: u32,
    expires: Instant,
    map: u32,
    at: Position,
}
static STANDING: LazyLock<Mutex<HashMap<u32, Standing>>> = LazyLock::new(Default::default);
/// Team → who is placing its kisk, since.
static PLACING: LazyLock<Mutex<HashMap<u32, (u32, Instant)>>> = LazyLock::new(Default::default);

/// What a bot on a siege tells its team about kisks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Carry {
    /// Has one to place, is buying one, or its own stands.
    pub has: bool,
    /// Could buy one.
    pub can: bool,
    /// Is on its way to place one: the others wait for it.
    pub brings: bool,
    /// Alive, at the siege, and has one in its cube that it may place now (`kisk_replace`).
    pub spare: bool,
    /// Was bound to one in this siege.
    pub had: bool,
    /// Waits for the siege and could go and buy another one (`fetch_before_start`).
    pub fetch: bool,
}

#[derive(Debug, Clone, Copy)]
struct Shop {
    npc: u32,
    spot: Position,
    item: u32,
    since: Instant,
    /// Given up after this long.
    within: Duration,
}

#[derive(Debug, Clone, Copy)]
struct Cast {
    item: u32,
    /// How many we had.
    count: u64,
    since: Instant,
}

#[derive(Debug, Default)]
pub(super) struct KiskPlan {
    buying: Option<Shop>,
    /// No merchant near here.
    no_shop: Option<Position>,
    failed_buys: u32,
    /// Kisks aren't allowed where we landed: going here with ours.
    place_at: Option<Position>,
    casting: Option<Cast>,
    /// At the place since then, but couldn't place it yet.
    placing: Option<Instant>,
    refused: u32,
    cancelled: u32,
    /// The next one may be placed then.
    ready_at: Option<Instant>,
    /// The kisk we talk to, and those that didn't take us.
    binding: Option<u32>,
    failed_binds: HashMap<u32, u32>,
    /// CM_REVIVE `KISK` sent.
    reviving: bool,
    /// Died since we were last bound to one or came back to life at one.
    died: bool,
    /// Without a kisk, after another one (`fetch_kisk`).
    fetching: Option<Fetching>,
    /// The siege we first waited in for our group's kisk, and since when: deaths don't start it anew.
    wait: Option<(u32, Instant)>,
    /// Waiting for it now.
    waiting: bool,
    /// Bound to one in this siege.
    had: bool,
    /// Near where we land or wait, and whether the siege is still to start (as of the last `kisk_step`).
    near_spot: bool,
    early: bool,
    /// The kisk we are bound to, when it stands by an artifact we lost.
    given_up: Option<u32>,
    /// Went (or looked for a merchant) for another before the siege: once is enough.
    fetched: bool,
    /// Coming back from the fight to place ours, since; and that it didn't work, until we die.
    replacing: Option<Instant>,
    no_replacing: bool,
}

#[derive(Debug, Clone, Copy)]
struct Fetching {
    since: Instant,
    deaths: u32,
}

impl Fetching {
    fn in_vain(&self, now: Instant) -> bool {
        self.deaths >= FETCH_DEATHS || now.saturating_duration_since(self.since) > FETCH_FOR
    }
}

impl KiskPlan {
    /// A new siege: what failed in the last one may work now.
    pub(super) fn new_siege(&mut self) {
        *self = Self { ready_at: self.ready_at, reviving: self.reviving, wait: self.wait, ..Self::default() };
    }

    pub(super) fn died(&mut self) {
        self.buying = None;
        self.place_at = None;
        self.casting = None;
        self.placing = None;
        self.binding = None;
        self.died = true;
        self.near_spot = false;
        self.replacing = None;
        self.no_replacing = false;
        self.wait_over("died");
        if let Some(f) = self.fetching.as_mut() {
            f.deaths += 1;
        }
    }

    /// Somewhere else: there may be a merchant here.
    pub(super) fn arrived(&mut self) {
        self.no_shop = None;
        self.buying = None;
    }

    /// How long ago we began to wait in the siege of `loc`.
    fn waited(&self, loc: u32, now: Instant) -> Duration {
        self.wait.filter(|(l, _)| *l == loc).map_or(Duration::ZERO, |(_, since)| now.saturating_duration_since(since))
    }

    /// Waiting from now on. False when we did already.
    fn wait_begins(&mut self, loc: u32, now: Instant) -> bool {
        if self.wait.is_none_or(|(l, _)| l != loc) {
            self.wait = Some((loc, now));
        }
        !std::mem::replace(&mut self.waiting, true)
    }

    /// The end of a wait for our group's kisk, if we were at it.
    pub(super) fn wait_over(&mut self, why: &str) {
        if std::mem::take(&mut self.waiting) {
            let waited_s = self.wait.map(|(_, since)| since.elapsed().as_secs());
            info!(why, waited_s, "siege: the wait for our group's kisk is over");
        }
    }

    /// Whether we looked for a merchant about `here` already.
    fn looked_here(&self, here: &Position) -> bool {
        self.no_shop.is_some_and(|p| p.distance(here) <= LOOK_AGAIN)
    }

    pub(super) fn is_casting(&self) -> bool {
        self.casting.is_some()
    }

    pub(super) fn revives_there(&mut self) {
        self.reviving = true;
    }

    /// Whether we came back to life at the kisk just now.
    pub(super) fn revived_there(&mut self) -> bool {
        let there = std::mem::take(&mut self.reviving);
        if there {
            self.died = false;
        }
        there
    }

    fn bound(&mut self) {
        self.binding = None;
        self.buying = None;
        // (another's was placed while we waited to place ours: ours is good for later)
        self.placing = None;
        self.replacing = None;
        self.had = true;
        self.died = false;
        self.fetching = None;
        self.wait_over("bound to one");
    }

    fn just_placed(&self, now: Instant) -> bool {
        self.ready_at.is_some_and(|t| t.saturating_duration_since(now) + JUST_PLACED > COOLDOWN)
    }

    fn may_place(&self, now: Instant) -> bool {
        let in_time = self.placing.is_none_or(|t| now.saturating_duration_since(t) < PLACE_FOR);
        in_time && self.refused < TRIES && self.cancelled < CANCELS && self.ready_at.is_none_or(|t| now >= t)
    }
}

/// Who of a team brings a kisk, `want` of them: who has one already first, then by object id, so the
/// choice stays when members come and go.
fn carriers(team: &[(u32, Carry)], want: usize) -> Vec<u32> {
    let mut able: Vec<(bool, u32)> = team.iter().filter(|(_, c)| c.has || c.can).map(|(id, c)| (!c.has, *id)).collect();
    able.sort_unstable();
    able.iter().take(want).map(|(_, id)| *id).collect()
}

/// Whether to buy one: it is on us to bring one (`carrier`), or we came back to life without one (`died`) and
/// our team has none (`stands`) and nobody brings one.
fn buys(carrier: bool, died: bool, stands: bool, brought: bool) -> bool {
    carrier || (died && !stands && !brought)
}

/// Who of a team places its kisk where we land, as the team's is gone while the siege is on: one that is on its
/// way there anyway, then by object id. Nobody when the team never had one.
fn replacer(team: &[(u32, Carry)]) -> Option<u32> {
    if !team.iter().any(|(_, c)| c.had) {
        return None;
    }
    team.iter().filter(|(_, c)| c.spare).map(|(id, c)| (!c.brings, *id)).min().map(|(_, id)| id)
}

/// Who of a team fetches another before the siege: nobody when it never had one, or somebody still has one (or
/// is buying one).
fn fetcher(team: &[(u32, Carry)]) -> Option<u32> {
    if !team.iter().any(|(_, c)| c.had) || team.iter().any(|(_, c)| c.has) {
        return None;
    }
    team.iter().filter(|(_, c)| c.fetch).map(|(id, _)| *id).min()
}

/// How far a merchant may be on foot, to be back `FETCH_SPARE` before the siege. `None`: no time, or we don't
/// know when it starts.
fn fetch_walk(starts_in: Option<Duration>) -> Option<f32> {
    let time = starts_in?.checked_sub(FETCH_SPARE).filter(|t| !t.is_zero())?;
    Some(time.as_secs_f32() * WALK_SPEED / 2.0)
}

/// Whether the successor of a kisk is placed here: beside it, or, when it is given up, where we land or wait.
fn succeeds_here(given_up: bool, from_old: f32, at_spot: bool) -> bool {
    if given_up {
        at_spot
    } else {
        from_old <= BESIDE
    }
}

/// Whether a kisk by an artifact that isn't ours is given up: not where we land or wait (`from_spot` m off), unless that
/// is by one too (`spot_lost`: before the siege, gathering to take the artifact back).
fn is_given_up(from_spot: f32, spot_lost: bool) -> bool {
    spot_lost || from_spot > BY_SPOT
}

/// Why not to wait for our group's kisk (any longer). `None`: wait.
fn wait_ends(bound: bool, stands: bool, brought: bool, waited: Duration) -> Option<&'static str> {
    if bound {
        Some("bound to one")
    } else if stands {
        Some("one stands, but not by our way")
    } else if waited >= WAIT_FOR {
        Some("too long")
    } else if !brought {
        Some("nobody brings one")
    } else {
        None
    }
}

/// Whether a merchant at `shop` is worth it from `here`: `most` m away or less, or that much out of the way to
/// `next`, where we are going.
fn by_the_way(here: Position, shop: Position, next: Option<Position>, most: f32) -> bool {
    let there = here.distance(&shop);
    there <= most || next.is_some_and(|n| there + shop.distance(&n) <= here.distance(&n) + most)
}

/// Whether we (`me`, in a team with `members`) may bind to it, and it is worth it.
fn usable(k: &Standing, me: u32, members: &[u32], alliance: bool, now: Instant) -> bool {
    let allowed = k.creator == me || (members.contains(&k.creator) && (k.use_mask == 5 || (k.use_mask == 4 && !alliance)));
    allowed && k.members < k.max_members && k.revives > 0 && k.expires > now + TIME_LEFT
}

/// Whether a kisk with this many revives left is to be replaced.
fn low(revives: u32) -> bool {
    revives <= LOW
}

/// Which of two kisks to bind to (each with how far it is): one that isn't about to be used up, then the
/// nearer one.
fn better(a: (u32, f32), b: (u32, f32)) -> std::cmp::Ordering {
    low(a.0).cmp(&low(b.0)).then(a.1.total_cmp(&b.1))
}

/// The kinds that serve our team, the one to buy first.
fn kinds(grouped: bool, alliance: bool) -> &'static [KiskKind] {
    match (grouped, alliance) {
        (true, true) => &[KiskKind::Alliance],
        (true, false) => &[KiskKind::Group, KiskKind::Alliance],
        _ => &[KiskKind::Group, KiskKind::Personal, KiskKind::Alliance],
    }
}

fn affordable(kinah: u64, price: u64) -> bool {
    kinah >= price + KINAH_LEFT
}

/// Whether to revive at the kisk: SM_DIE offers one (`seconds`), it stands on the map of the siege we are
/// on, and that still goes on (`siege_map`).
fn revives_at_kisk(seconds: u32, kisk_map: Option<u32>, siege_map: Option<u32>) -> bool {
    seconds > 0 && siege_map.is_some() && kisk_map == siege_map
}

/// Outside every zone of `forts`, `FORT_MARGIN` m to spare.
fn outside_forts(forts: &[&Prism], p: [f32; 3]) -> bool {
    let near = (0..8).map(|i| i as f32 * std::f32::consts::FRAC_PI_4).map(|a| (FORT_MARGIN * a.cos(), FORT_MARGIN * a.sin()));
    near.chain([(0.0, 0.0)]).all(|(dx, dy)| !forts.iter().any(|f| f.contains(p[0] + dx, p[1] + dy, p[2])))
}

/// Where to wait for a siege, with a kisk: the shortest walk from `gate` to ground outside all FORT zones
/// where a kisk is `allowed`, out of notice of `foes`, under the open sky (`open`), that `clear` lets
/// through (no shield on it).
pub(super) fn early_spot(
    nav: &NavMap,
    gate: [f32; 3],
    foes: &[([f32; 3], f32)],
    forts: &[&Prism],
    allowed: impl Fn([f32; 3]) -> bool,
    open: impl Fn(&[f32; 3]) -> bool,
    clear: impl Fn([f32; 3], &[[f32; 3]]) -> bool,
) -> Option<Position> {
    [CLEAR, CLEAR_LEAST].into_iter().find_map(|margin| early_spot_with(nav, gate, foes, forts, margin, &allowed, &open, &clear))
}

#[allow(clippy::too_many_arguments)]
fn early_spot_with(
    nav: &NavMap,
    gate: [f32; 3],
    foes: &[([f32; 3], f32)],
    forts: &[&Prism],
    margin: f32,
    allowed: impl Fn([f32; 3]) -> bool,
    open: impl Fn(&[f32; 3]) -> bool,
    clear: impl Fn([f32; 3], &[[f32; 3]]) -> bool,
) -> Option<Position> {
    let mut best: Option<(f32, [f32; 3])> = None;
    for r in (4..=45).map(|i| i as f32 * 20.0) {
        // (no shorter walk farther out)
        if best.is_some_and(|(len, _)| r >= len) {
            break;
        }
        for i in 0..36 {
            let a = i as f32 * std::f32::consts::TAU / 36.0;
            for dz in [0.0, -50.0, 50.0] {
                let at = [gate[0] + r * a.cos(), gate[1] + r * a.sin(), gate[2] + dz];
                // (the cheap looks first: the zones are hundreds of metres high)
                if forts.iter().any(|f| f.contains(at[0], at[1], at[2])) {
                    continue;
                }
                let Some(q) = nav.nearest_ground(at) else { continue };
                if best.is_some_and(|(len, _)| path_len(q, &[gate]) >= len) {
                    continue;
                }
                if !outside_forts(forts, q) || !allowed(q) || !open(&q) || foes.iter().any(|(at, reach)| path_len(*at, &[q]) <= reach + margin) {
                    continue;
                }
                let Some(way) = nav.find_path(q, gate) else { continue };
                let len = path_len(q, &way);
                if len <= EARLY_WALK && best.is_none_or(|(b, _)| len < b) && clear(q, &way) {
                    best = Some((len, q));
                }
            }
        }
    }
    best.map(|(_, [x, y, z])| Position { x, y, z, heading: 0 })
}

/// The ground nearest to `from` on foot where a kisk is `allowed`, out of notice of `foes`.
pub(super) fn late_spot(nav: &NavMap, from: [f32; 3], foes: &[([f32; 3], f32)], allowed: impl Fn([f32; 3]) -> bool) -> Option<Position> {
    let ok = |q: [f32; 3]| allowed(q) && foes.iter().all(|(at, reach)| path_len(*at, &[q]) > *reach);
    let ring = (1..=16).flat_map(|r| (0..16).map(move |i| (r as f32 * 5.0, i as f32 * std::f32::consts::TAU / 16.0)));
    let near = ring.filter_map(|(r, a)| nav.nearest_ground([from[0] + r * a.cos(), from[1] + r * a.sin(), from[2]]));
    let walk = |q: [f32; 3]| nav.find_path(from, q).map(|w| path_len(from, &w)).filter(|len| *len <= LATE_REACH);
    std::iter::once(from)
        .chain(near)
        .filter(|q| ok(*q))
        .filter_map(|q| Some((walk(q)?, q)))
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, [x, y, z])| Position { x, y, z, heading: 0 })
}

impl Bot<'_> {
    /// The other members of our party.
    fn team_members(&self) -> Vec<u32> {
        self.world.group.as_ref().map(|g| g.members.keys().copied().collect()).unwrap_or_default()
    }

    fn team_kinds(&self) -> &'static [KiskKind] {
        let g = self.world.group.as_ref();
        kinds(g.is_some_and(|g| !g.members.is_empty()), g.is_some_and(|g| g.alliance))
    }

    /// The kisk in our cube that serves our team: object id, item, how many.
    fn kisk_in_cube(&self) -> Option<(u32, u32, u64)> {
        let race = self.quest_race();
        self.team_kinds().iter().find_map(|kind| {
            let item = kisks::for_race(*kind, race).item;
            self.world.inventory.iter().find(|(_, (id, n))| *id == item && *n > 0).map(|(obj, (id, n))| (*obj, *id, *n))
        })
    }

    /// The kisk to buy and its price.
    fn kisk_to_buy(&self) -> Option<(u32, u64)> {
        let item = kisks::for_race(*self.team_kinds().first()?, self.quest_race()).item;
        let price = self.travel.as_ref()?.data.items.get(item)?.price;
        Some((item, self.world.service_price(price)))
    }

    /// What we tell our team (`siege` reports it every second).
    pub(super) fn kisk_carry(&self) -> Carry {
        let now = Instant::now();
        let p = &self.kisk;
        // (one about to be used up doesn't count: it needs a successor)
        // (nor one by an artifact we lost)
        let own = self.world.kisks.iter().any(|(id, k)| k.creator == self.world.me && k.stands(now) && !low(k.revives) && p.given_up != Some(*id));
        let ready = p.may_place(now) && (p.buying.is_some() || self.kisk_in_cube().is_some());
        let has = own || p.casting.is_some() || ready;
        let could_buy = p.may_place(now)
            && p.failed_buys < TRIES
            && self.free_slots() > 0
            && !self.server_full()
            && self.kisk_to_buy().is_some_and(|(_, price)| affordable(self.world.item_count(KINAH), price));
        // (bound to a good one it keeps its own for later)
        let siege_map = self.siege_goes_on();
        let bound = self.world.bound_kisk().is_some_and(|(k, info)| Some(k.map) == siege_map && !low(info.revives) && p.given_up != Some(k.object_id));
        let past = self.past_the_landing();
        let brings = p.casting.is_some() || (ready && !bound && !self.own_kisk_stands() && (!past || p.replacing.is_some()));
        // (who came back to life far away brings its own by the way: nobody at the gate waits for that)
        let here = !self.world.dead && siege_map == Some(self.world.world_id);
        Carry {
            has,
            can: could_buy && !p.looked_here(&self.world.position),
            brings,
            spare: here && (past || p.near_spot) && !p.no_replacing && self.may_place_ours(now),
            had: p.had || self.world.kisk.is_some_and(|k| Some(k.map) == siege_map),
            fetch: here && p.near_spot && !p.fetched && could_buy && !self.own_kisk_stands(),
        }
    }

    fn team_id(&self) -> u32 {
        self.world.group.as_ref().map_or(self.world.me, |g| g.id)
    }

    /// Whether a kisk at `at` stands by an artifact that isn't ours (any more): nobody goes there to bind.
    /// `spot`: where we land or wait. (Not with `STANDING` locked: it asks `artifact`.)
    fn given_up(&self, at: Position, spot: Position) -> bool {
        self.by_lost_artifact(at) && is_given_up(at.distance(&spot), self.kisk.early && self.by_lost_artifact(spot))
    }

    /// Bound to a kisk near `spot` that isn't given up.
    fn holds_near(&self, spot: Position) -> bool {
        self.world.bound_kisk().is_some_and(|(k, _)| k.map == self.world.world_id && k.position.distance(&spot) <= KISK_NEAR && !self.given_up(k.position, spot))
    }

    /// Notes for `kisk_carry` whether the kisk we are bound to is given up.
    fn note_given_up(&mut self, spot: Position) {
        let lost = self.world.kisk.filter(|k| k.map == self.world.world_id && self.given_up(k.position, spot)).map(|k| k.object_id);
        if lost.is_some() && lost != self.kisk.given_up {
            info!(kisk = lost, "siege: our kisk stands by an artifact we lost, giving it up");
        }
        self.kisk.given_up = lost;
    }

    /// Whether a kisk of our own stands: the server refuses a second one.
    fn own_kisk_stands(&self) -> bool {
        let now = Instant::now();
        self.world.kisks.values().any(|k| k.creator == self.world.me && k.stands(now))
    }

    /// Whether we have a kisk with us and may place it now.
    fn may_place_ours(&self, now: Instant) -> bool {
        self.kisk.may_place(now) && !self.own_kisk_stands() && self.kisk_in_cube().is_some()
    }

    /// Whether we would revive at our kisk now.
    pub(super) fn revives_at_kisk(&self) -> bool {
        revives_at_kisk(self.world.kisk_revive, self.world.kisk.map(|k| k.map), self.siege_goes_on())
    }

    /// Bound to a kisk on this map with revives left.
    pub(super) fn kisk_holds(&self) -> bool {
        self.world.bound_kisk().is_some_and(|(k, _)| k.map == self.world.world_id)
    }

    /// On a siege, on its map, before going for the gate: binds to our team's kisk, buys or places one.
    /// `spot`: where we land (or wait for the siege, `early`), `there`: we are at it. True when it gave
    /// us something to do.
    pub(super) fn kisk_step(&mut self, s: &Session, loc: u32, early: bool, spot: Position, there: bool) -> Result<bool, ClientError> {
        let now = Instant::now();
        let map = self.world.world_id;
        self.kisk.near_spot = self.world.position.distance(&spot) <= PASSING;
        self.kisk.early = early;
        self.note_given_up(spot);
        if self.world.flying || self.kisk.casting.is_some() {
            return Ok(false);
        }
        if let Some((k, info)) = self.world.bound_kisk().filter(|(k, _)| k.map == map && k.position.distance(&spot) <= KISK_NEAR) {
            let given_up = self.kisk.given_up == Some(k.object_id);
            if !given_up && !low(info.revives) {
                return Ok(false);
            }
            let here = succeeds_here(given_up, self.world.position.distance(&k.position), there);
            if self.succeed_kisk(s, loc, early, spot, here, now)? {
                return Ok(true);
            }
            // (not while we gather to take the artifact back: then it is good again)
            let fetch = early && given_up && (there || self.kisk.buying.is_some());
            return if fetch { self.fetch_before_start(s, loc, spot, now) } else { Ok(false) };
        }
        if self.to_a_kisk(s, loc, early, spot, false, now)? {
            return Ok(true);
        }
        // (at the waiting place one goes for all; on the way there carriers buy as ever)
        let lost = early && self.kisk.near_spot && (self.kisk_carry().had || self.siege_team(loc).iter().any(|(_, c)| c.had));
        let buying = if lost { self.fetch_before_start(s, loc, spot, now)? } else { self.kisk_shopping(s, loc, None)? };
        if buying {
            return Ok(true);
        }
        // (that place may be some way off the landing place)
        if there || self.kisk.place_at.is_some_and(|p| p.distance(&self.world.position) <= AT_PLACE) {
            return self.place_kisk(s, loc, early, now);
        }
        Ok(false)
    }

    /// On our way to a kisk of our team, if there is one to bind to.
    fn to_a_kisk(&mut self, s: &Session, loc: u32, early: bool, spot: Position, fresh: bool, now: Instant) -> Result<bool, ClientError> {
        let Some((id, at)) = self.kisk_to_bind(spot, early, fresh, now) else { return Ok(false) };
        if !early && !self.short_walk(at, PASSING_WALK) {
            return Ok(false);
        }
        self.go_to_kisk(s, loc, id, at)
    }

    /// At the gate and bound to none: to one that stands close by.
    pub(super) fn kisk_close_by(&mut self, s: &Session, loc: u32, spot: Position) -> Result<bool, ClientError> {
        if self.world.flying || self.kisk.casting.is_some() || self.kisk_holds() {
            return Ok(false);
        }
        self.to_a_kisk(s, loc, false, spot, false, Instant::now())
    }

    /// Whether to wait where we land (at `spot`; `there`: we are) for the kisk another of our group is on its
    /// way with, after `kisk_step` had nothing for us. Not with a player leading us: they set the pace.
    pub(super) fn kisk_awaited(&mut self, loc: u32, spot: Position, there: bool) -> bool {
        let now = Instant::now();
        let bringer = self.siege_team(loc).into_iter().filter(|(id, c)| *id != self.world.me && c.brings).map(|(id, _)| id).min();
        let stands = self.kisk_to_bind(spot, true, false, now).is_some();
        let end = if self.player_led() { Some("a player leads us") } else { wait_ends(self.kisk_holds(), stands, bringer.is_some(), self.kisk.waited(loc, now)) };
        if let Some(why) = end {
            self.kisk.wait_over(why);
            return false;
        }
        if there && self.kisk.wait_begins(loc, now) {
            let name = bringer.map(|id| self.team_name(id)).unwrap_or_default();
            info!(loc, bringer = %BotName(&name), "siege: waiting for our group's kisk");
        }
        true
    }

    /// The team's kisk is gone while the siege is on, and we are at the gate or inside: one of those with
    /// another (`replacer`) goes back to where we land (`landing`) and places it. True when it gave us something
    /// to do. Without a walk there, or when it can't be placed, it isn't on us any more until we die.
    pub(super) fn kisk_replace(&mut self, s: &Session, loc: u32, landing: Position) -> Result<bool, ClientError> {
        let now = Instant::now();
        if self.world.flying || self.world.held() || self.kisk.casting.is_some() {
            return Ok(false);
        }
        self.kisk.early = false;
        self.note_given_up(landing);
        let me = self.world.me;
        let mut team = self.siege_team(loc);
        team.push((me, self.kisk_carry()));
        if replacer(&team) != Some(me) || self.holds_near(landing) || self.kisk_to_bind(landing, true, false, now).is_some() || claimed(self.team_id(), me, now) {
            self.kisk.replacing = None;
            return Ok(false);
        }
        let here = self.world.position;
        let since = match self.kisk.replacing {
            Some(t) => t,
            None => {
                info!(loc, ?landing, distance = here.distance(&landing), "siege: our kisk is gone, back to place another");
                self.kisk.replacing = Some(now);
                now
            }
        };
        // (where kisks aren't allowed at the landing place itself: `place_kisk` found another near it)
        let other = self.kisk.place_at.filter(|p| p.distance(&landing) <= BY_SPOT);
        let there = other.map_or(here.distance(&landing) <= AT_LANDING, |p| here.distance(&p) <= AT_PLACE);
        if there {
            if self.place_kisk(s, loc, false, now)? {
                return Ok(true);
            }
        } else {
            let to = other.unwrap_or(landing);
            if now.saturating_duration_since(since) < REPLACE_FOR && self.short_walk(to, KISK_NEAR) {
                self.move_to(s, to, 0.0, Goal::Siege { loc, on_foot: true })?;
                if self.on_the_way() {
                    return Ok(true);
                }
            }
        }
        info!(loc, there, "siege: can't place another kisk");
        self.kisk.replacing = None;
        self.kisk.no_replacing = true;
        Ok(false)
    }

    /// Waiting for the siege, the team's kisk gone and nobody with another: one of us (`fetcher`) goes to a merchant,
    /// when it can be back in time, and only once.
    fn fetch_before_start(&mut self, s: &Session, loc: u32, spot: Position, now: Instant) -> Result<bool, ClientError> {
        if self.kisk.buying.is_none() {
            let (me, team_id) = (self.world.me, self.team_id());
            let mut team = self.siege_team(loc);
            team.push((me, self.kisk_carry()));
            if fetcher(&team) != Some(me) || self.holds_near(spot) || self.kisk_to_bind(spot, true, false, now).is_some() {
                return Ok(false);
            }
            let starts_in = self.siege_starts_in();
            let Some(most) = fetch_walk(starts_in) else { return Ok(false) };
            // (the others hear of it within a second or so: until then the claim keeps them here)
            if !claim(team_id, me, now) {
                return Ok(false);
            }
            self.kisk.fetched = true;
            let found = self.kisk_to_buy().and_then(|(item, price)| Some((item, price, self.kisk_seller(item, None, Some(most))?)));
            let Some((item, price, (npc, at, walk))) = found else {
                info!(loc, most, "siege: no merchant near enough for another kisk before the start");
                release(team_id, me);
                return Ok(false);
            };
            info!(loc, item, price, npc, walk, starts_in_s = starts_in.map(|t| t.as_secs()), "siege: our kisk is gone, fetching another before the start");
            self.kisk.buying = Some(Shop { npc, spot: at, item, since: now, within: FETCH_SPARE + Duration::from_secs_f32(walk / WALK_SPEED) });
        }
        self.kisk_shopping(s, loc, None)
    }

    /// Our kisk is about to be used up, or given up: binds to its successor, or places one, when this is the place
    /// for it (`here`, `succeeds_here`).
    fn succeed_kisk(&mut self, s: &Session, loc: u32, early: bool, spot: Position, here: bool, now: Instant) -> Result<bool, ClientError> {
        if self.to_a_kisk(s, loc, early, spot, true, now)? {
            return Ok(true);
        }
        // (one stands somewhere near the fortress: that is enough)
        if !self.may_place_ours(now) || self.kisk_to_bind(spot, true, true, now).is_some() {
            return Ok(false);
        }
        if here || self.kisk.place_at.is_some_and(|p| p.distance(&self.world.position) <= AT_PLACE) {
            return self.place_kisk(s, loc, early, now);
        }
        Ok(false)
    }

    /// After too many deaths, bound to no kisk: whether the siege goes on for us all the same. True while we
    /// still live the life our last kisk gave us, and while another can be had: one of our team stands or is
    /// brought, we have one with us, or buy one (then we are on our way to the merchant, `on_the_way`; else
    /// the usual steps go on). False: no kisk to be had, or `Fetching::in_vain`.
    pub(super) fn fetch_kisk(&mut self, s: &Session, loc: u32) -> Result<bool, ClientError> {
        let now = Instant::now();
        if !self.kisk.died {
            return Ok(true);
        }
        let fetching = match self.kisk.fetching {
            Some(f) => f,
            None => {
                info!(loc, kinah = self.world.item_count(KINAH), "siege: no kisk left, after another one");
                let f = Fetching { since: now, deaths: 0 };
                self.kisk.fetching = Some(f);
                f
            }
        };
        if fetching.in_vain(now) {
            info!(loc, deaths = fetching.deaths, minutes = now.duration_since(fetching.since).as_secs() / 60, "siege: no other kisk in time");
            return Ok(false);
        }
        if self.world.flying || self.may_place_ours(now) || self.team_kisk_stands(self.world.world_id, now) {
            return Ok(true);
        }
        // (back to the Abyss first: a merchant stands where we arrive)
        if self.siege_goes_on() == Some(self.world.world_id) {
            if self.kisk_shopping(s, loc, None)? {
                return Ok(true);
            }
        } else if self.kisk_carry().can {
            return Ok(true);
        }
        Ok(self.siege_team(loc).iter().any(|(id, c)| *id != self.world.me && (c.has || c.can)))
    }

    /// Whether a kisk that takes us stands on `map`.
    fn team_kisk_stands(&self, map: u32, now: Instant) -> bool {
        let members = self.team_members();
        let alliance = self.world.group.as_ref().is_some_and(|g| g.alliance);
        let standing = STANDING.lock().unwrap_or_else(|e| e.into_inner());
        standing.iter().any(|(id, k)| k.map == map && usable(k, self.world.me, &members, alliance, now) && self.kisk.failed_binds.get(id).is_none_or(|n| *n < TRIES))
    }

    /// Whether we have a kisk to place near `spot`, where our team has none we can bind to.
    pub(super) fn kisk_to_place(&self, spot: Position) -> bool {
        let now = Instant::now();
        !self.holds_near(spot) && self.may_place_ours(now) && self.kisk_to_bind(spot, true, false, now).is_none()
    }

    /// The kisk of our team that takes us, near where we land and near us (from farther off we come by air,
    /// and look for it when we have landed): the nearest, those about to be used up last. `fresh`: not
    /// those, nor the one we are bound to. Never one that is given up.
    fn kisk_to_bind(&self, spot: Position, early: bool, fresh: bool, now: Instant) -> Option<(u32, Position)> {
        let (me, map, here) = (self.world.me, self.world.world_id, self.world.position);
        let members = self.team_members();
        let alliance = self.world.group.as_ref().is_some_and(|g| g.alliance);
        let bound = self.world.kisk.map(|k| k.object_id);
        let mut standing = STANDING.lock().unwrap_or_else(|e| e.into_inner());
        standing.retain(|_, k| k.expires > now);
        let found: Vec<(u32, u32, Position)> = standing
            .iter()
            .filter(|(id, k)| k.map == map && k.at.distance(&spot) <= KISK_NEAR && k.at.distance(&here) <= if early { KISK_NEAR } else { PASSING } && usable(k, me, &members, alliance, now) && self.kisk.failed_binds.get(id).is_none_or(|n| *n < TRIES))
            .filter(|(id, k)| !fresh || (!low(k.revives) && bound != Some(**id)))
            .map(|(id, k)| (*id, k.revives, k.at))
            .collect();
        drop(standing);
        found
            .into_iter()
            .filter(|(_, _, at)| !self.given_up(*at, spot))
            .min_by(|a, b| better((a.1, a.2.distance(&here)), (b.1, b.2.distance(&here))))
            .map(|(id, _, at)| (id, at))
    }

    fn go_to_kisk(&mut self, s: &Session, loc: u32, id: u32, at: Position) -> Result<bool, ClientError> {
        let seen = self.world.npcs.get(&id).filter(|n| !n.dead).map(|n| n.position);
        if seen.is_none() && self.world.position.distance(&at) <= IN_SIGHT {
            debug!(kisk = id, "our kisk isn't there any more");
            forget(id);
            return Ok(false);
        }
        if self.kisk.binding != Some(id) {
            debug!(kisk = id, distance = self.world.position.distance(&at), "to our kisk");
            self.kisk.binding = Some(id);
        }
        // (in sight like an obelisk: talk to it there, `arrive_at_obelisk`)
        let goal = if seen.is_some() { Goal::Bind { object_id: id } } else { Goal::Siege { loc, on_foot: true } };
        self.move_to(s, seen.unwrap_or(at), 2.0, goal)?;
        if !self.on_the_way() {
            self.kisk_bind_failed();
            return Ok(false);
        }
        Ok(true)
    }

    /// The kisk we went to didn't take us. False when it was none (an obelisk, `bind`).
    pub(super) fn kisk_bind_failed(&mut self) -> bool {
        let Some(id) = self.kisk.binding.take() else { return false };
        let n = self.kisk.failed_binds.entry(id).or_insert(0);
        *n += 1;
        debug!(kisk = id, tries = *n, "the kisk didn't bind us");
        true
    }

    /// Buying a kisk where we arrived, or by the way to the siege's map (`to`), when it is on us to bring one or
    /// we came back to life without one.
    pub(super) fn kisk_shopping(&mut self, s: &Session, loc: u32, to: Option<u32>) -> Result<bool, ClientError> {
        let now = Instant::now();
        if self.kisk.buying.is_none() {
            let (carry, in_cube) = (self.kisk_carry(), self.kisk_in_cube().is_some());
            if in_cube || carry.has || !carry.can {
                return Ok(false);
            }
            let want = if self.team_members().is_empty() { 1 } else { CARRIERS };
            let mut team = self.siege_team(loc);
            let brought = team.iter().any(|(_, c)| c.brings);
            team.push((self.world.me, carry));
            let stands = self.kisk.died && self.team_kisk_stands(self.siege_goes_on().unwrap_or(self.world.world_id), now);
            if !buys(carriers(&team, want).contains(&self.world.me), self.kisk.died, stands, brought) {
                return Ok(false);
            }
            let Some((item, price)) = self.kisk_to_buy() else { return Ok(false) };
            let Some((npc, spot, walk)) = self.kisk_seller(item, to, None) else {
                // (on the way there is another chance where we arrive)
                if to.is_none() {
                    debug!(loc, item, "no kisk merchant near here");
                    self.kisk.no_shop = Some(self.world.position);
                }
                return Ok(false);
            };
            info!(loc, item, price, npc, walk, kinah = self.world.item_count(KINAH), "siege: buying a kisk on the way");
            // (the walk at 5 m/s: it may be the one to the next portal)
            self.kisk.buying = Some(Shop { npc, spot, item, since: now, within: BUY_FOR + Duration::from_secs_f32(walk / 5.0) });
        }
        let Some(shop) = self.kisk.buying else { return Ok(false) };
        let visible = self.world.nearest_with_template(&[shop.npc], 150.0, &|_| true).map(|n| (n.info.object_id, n.position));
        let missing = visible.is_none() && self.world.position.distance(&shop.spot) <= 8.0;
        if missing || now.duration_since(shop.since) > shop.within {
            self.kisk_bought(shop.item, false);
            return Ok(false);
        }
        match visible {
            Some((object_id, at)) => self.move_to(s, at, 1.5, Goal::Buy { object_id, quest: 0, item: shop.item, count: 1 })?,
            None => self.move_to(s, shop.spot, 3.0, Goal::Reach { quest: 0, npc: Some(shop.npc) })?,
        }
        if !self.on_the_way() {
            self.kisk_bought(shop.item, false);
            return Ok(false);
        }
        Ok(true)
    }

    /// The nearest merchant with `item` on foot, how far. On the way to another map (`to`) one near us or near
    /// the teleporter or portal we go for next: the one of Morheim stands by its portal to the Abyss.
    /// `within`: another longest walk than the usual one.
    fn kisk_seller(&self, item: u32, to: Option<u32>, within: Option<f32>) -> Option<(u32, Position, f32)> {
        let nav = self.nav_map()?;
        let quests = &self.travel.as_ref()?.data.quests;
        let (here, map) = (self.world.position, self.world.world_id);
        let start = [here.x, here.y, here.z];
        let most = within.unwrap_or(match to {
            Some(_) => DETOUR,
            None if self.kisk.fetching.is_some() => FETCH_WALK,
            None => BUY_WALK,
        });
        let sellers = sellers(quests, item, self.quest_race(), map);
        if sellers.is_empty() {
            return None;
        }
        let next = to.and_then(|to| self.brain.as_ref()?.route_errand_but(&self.world, &[to], &[])).and_then(|(npc, _)| {
            let spots = quests.spots(npc, map).map(|p| Position { x: p.x, y: p.y, z: p.z, heading: 0 });
            spots.min_by(|a, b| a.distance(&here).total_cmp(&b.distance(&here)))
        });
        sellers
            .into_iter()
            .filter(|(_, p)| by_the_way(here, *p, next, most))
            .filter_map(|(npc, p)| Some((npc, p, path_len(start, &nav.find_path(start, [p.x, p.y, p.z])?))))
            // (winding ways are no detour where the next portal lies the same way)
            .filter(|(_, p, walk)| *walk <= most.max(if next.is_some() { 2.0 * p.distance(&here) } else { 0.0 }))
            .min_by(|a, b| a.2.total_cmp(&b.2))
    }

    /// A kisk purchase is over. False when `item` is no kisk (a coin purchase).
    pub(super) fn kisk_bought(&mut self, item: u32, got: bool) -> bool {
        if kisks::by_item(item).is_none() {
            return false;
        }
        self.kisk.buying = None;
        if got {
            info!(item, kinah = self.world.item_count(KINAH), "siege: bought a kisk");
        } else {
            self.kisk.failed_buys += 1;
            warn!(item, tries = self.kisk.failed_buys, "siege: no kisk bought");
        }
        true
    }

    /// Whether a kisk may be placed at `p` on this map (`early`: outside the fortresses).
    fn kisk_allowed(&self, p: [f32; 3], early: bool) -> bool {
        let Some(t) = self.travel.as_ref() else { return false };
        let siege = &t.data.siege;
        let map = self.world.world_id;
        !siege.kisk_forbidden(map, p[0], p[1], p[2]) && !(early && siege.fortresses.values().any(|f| f.world == map && f.inside(p[0], p[1], p[2])))
    }

    /// At the place: our kisk, unless another of the team is at it.
    fn place_kisk(&mut self, s: &Session, loc: u32, early: bool, now: Instant) -> Result<bool, ClientError> {
        let Some((object_id, item, count)) = self.kisk_in_cube() else { return Ok(false) };
        if !self.kisk.may_place(now) || self.own_kisk_stands() {
            return Ok(false);
        }
        let team = self.team_id();
        if !self.calm() || !claim(team, self.world.me, now) {
            // (2026-12-25: hit on the way in, or just up from a rest, bots went on to the gate with theirs)
            if early {
                return Ok(false);
            }
            if self.kisk.placing.is_none() {
                debug!(loc, "siege: can't place the kisk yet");
                self.kisk.placing = Some(now);
            }
            self.state = State::Idle { until: now + Duration::from_secs(1) };
            return Ok(true);
        }
        let here = self.world.position;
        if !self.kisk_allowed([here.x, here.y, here.z], early) {
            let foes = self.foes_here().map(|f| super::danger::notice_ranges(&f)).unwrap_or_default();
            let spot = self.nav_map().and_then(|nav| late_spot(&nav, [here.x, here.y, here.z], &foes, |p| self.kisk_allowed(p, early)));
            if let Some(spot) = spot {
                debug!(loc, ?spot, "siege: no kisk allowed here, to where it is");
                self.kisk.place_at = Some(spot);
                self.move_to(s, spot, 0.0, Goal::Siege { loc, on_foot: true })?;
                if self.on_the_way() {
                    return Ok(true);
                }
            }
            debug!(loc, me = ?here, "siege: nowhere to place a kisk near here");
            self.kisk.place_at = None;
            self.kisk.refused = TRIES;
            release(team, self.world.me);
            return Ok(false);
        }
        info!(loc, item, early, at = ?here, "siege: placing a kisk");
        // (as for a stigma bundle: the weapon away first, the emotion would cancel the cast)
        self.stand_up(s)?;
        self.sheathe(s, false)?;
        s.send(cm::use_item(object_id))?;
        self.kisk.place_at = None;
        self.kisk.placing = None;
        self.kisk.casting = Some(Cast { item, count, since: now });
        self.state = State::Idle { until: now + CAST_WAIT };
        Ok(true)
    }

    /// A kisk is being placed: nothing else meanwhile (`step` returns early).
    pub(super) fn kisk_casting(&mut self) -> bool {
        let Some(c) = self.kisk.casting else { return false };
        let used = self.world.item_count(c.item) < c.count;
        let hit = self.world.attacked_by.is_some_and(|(_, t)| t > c.since);
        if !used && !hit && !self.world.dead && c.since.elapsed() < CAST_WAIT {
            return true;
        }
        if used {
            self.kisk_placed();
        } else {
            self.kisk_not_placed(if hit { "hit" } else { "no answer" }, hit);
        }
        false
    }

    /// Our kisk stands.
    fn kisk_placed(&mut self) {
        if let Some(c) = self.kisk.casting.take() {
            info!(item = c.item, at = ?self.world.position, "siege: our kisk stands");
            self.kisk.ready_at = Some(Instant::now() + COOLDOWN);
            // (its question to bind comes with it)
            self.state = State::Idle { until: Instant::now() + Duration::from_millis(1500) };
        }
    }

    fn kisk_not_placed(&mut self, why: &str, cancelled: bool) {
        self.kisk.casting = None;
        if cancelled {
            self.kisk.cancelled += 1;
        } else {
            self.kisk.refused += 1;
        }
        warn!(why, refused = self.kisk.refused, cancelled = self.kisk.cancelled, "siege: the kisk wasn't placed");
        release(self.team_id(), self.world.me);
        if matches!(self.state, State::Idle { .. }) {
            self.state = State::Idle { until: Instant::now() + Duration::from_secs(1) };
        }
    }

    pub(super) fn on_kisk_message(&mut self, msg_id: u32) {
        if self.kisk.casting.is_some() {
            match msg_id {
                MSG_CANCELED => self.kisk_not_placed("cancelled", true),
                // (ours of before a relog: no use trying again)
                MSG_HAVE_ONE => {
                    self.kisk.refused = TRIES;
                    self.kisk_not_placed("we have one standing", false);
                }
                m if MSG_REFUSED.contains(&m) => self.kisk_not_placed("refused here", false),
                _ => {}
            }
        } else if self.kisk.binding.is_some() {
            match msg_id {
                // (bound before a relog)
                MSG_BOUND_ALREADY => {
                    let id = self.kisk.binding.take().unwrap_or_default();
                    if let Some(k) = STANDING.lock().unwrap_or_else(|e| e.into_inner()).get(&id) {
                        self.world.kisk = Some(aion_client::world::BoundKisk { object_id: id, map: k.map, position: k.at });
                        self.kisk.bound();
                    }
                    // (should we not know enough of it to count it as ours: not again)
                    self.kisk.failed_binds.insert(id, TRIES);
                    self.end_binding();
                }
                m if MSG_NOT_FOR_US.contains(&m) => {
                    self.kisk_bind_failed();
                    self.end_binding();
                }
                _ => {}
            }
        }
    }

    fn end_binding(&mut self) {
        if matches!(self.state, State::Binding { .. }) {
            self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
        }
    }

    pub(super) fn on_kisk_event(&mut self, s: &Session, ev: &WorldEvent) -> Result<(), ClientError> {
        match *ev {
            WorldEvent::Question { sender_id, .. } => {
                // our own, just placed, or the one we went to
                // (the question may come before we are told whose it is)
                let creator = self.world.kisks.get(&sender_id).map(|k| k.creator).or(self.world.npcs.get(&sender_id).map(|n| n.info.creator));
                let own = self.kisk.casting.is_some() || self.kisk.just_placed(Instant::now()) || creator == Some(self.world.me);
                self.kisk_placed();
                let yes = own || self.kisk.binding == Some(sender_id);
                debug!(kisk = sender_id, own, yes, "asked to bind to a kisk");
                s.send(cm::question_response(KISK_QUESTION, yes, sender_id))?;
            }
            WorldEvent::KiskBound(id) => {
                self.kisk_placed();
                self.kisk.bound();
                self.publish_kisk(id);
                let info = self.world.kisks.get(&id);
                let owner = info.map(|k| self.team_name(k.creator)).unwrap_or_default();
                info!(kisk = id, owner = %BotName(&owner), revives = info.map(|k| k.revives), members = info.map(|k| k.members), "bound to a kisk");
                self.end_binding();
            }
            WorldEvent::KiskUpdated(id) => self.publish_kisk(id),
            WorldEvent::KiskGone(id) => {
                forget(id);
                debug!(kisk = id, bound = self.world.kisk.is_some(), "a kisk is gone");
            }
            _ => {}
        }
        Ok(())
    }

    /// Our own name or a member's.
    fn team_name(&self, id: u32) -> String {
        if id == self.world.me {
            return self.name.clone();
        }
        let member = self.world.group.as_ref().and_then(|g| g.members.get(&id));
        member.and_then(|m| m.info.name.clone()).unwrap_or_else(|| id.to_string())
    }

    /// Tells our other bots of a kisk, once we know where it stands.
    fn publish_kisk(&self, id: u32) {
        let Some(k) = self.world.kisks.get(&id) else { return };
        let mut standing = STANDING.lock().unwrap_or_else(|e| e.into_inner());
        let seen = self.world.npcs.get(&id).map(|n| (self.world.world_id, n.position));
        let bound = self.world.kisk.filter(|b| b.object_id == id).map(|b| (b.map, b.position));
        let known = standing.get(&id).map(|k| (k.map, k.at));
        let Some((map, at)) = seen.or(bound).or(known) else { return };
        standing.insert(id, Standing { creator: k.creator, use_mask: k.use_mask, members: k.members, max_members: k.max_members, revives: k.revives, expires: k.expires, map, at });
    }
}

/// The merchants of `race` on `map` that sell `item`, and where they stand.
fn sellers(quests: &aion_data::QuestData, item: u32, race: QuestRace, map: u32) -> Vec<(u32, Position)> {
    let npcs = quests.sold_by.get(&item).into_iter().flatten().filter(|n| quests.npc(**n).is_some_and(|t| t.serves(race)));
    npcs.flat_map(|&n| quests.spots(n, map).map(move |p| (n, Position { x: p.x, y: p.y, z: p.z, heading: 0 }))).collect()
}

fn forget(kisk: u32) {
    STANDING.lock().unwrap_or_else(|e| e.into_inner()).remove(&kisk);
}

/// Whether `who` may place its team's kisk now: nobody else is at it.
fn claim(team: u32, who: u32, now: Instant) -> bool {
    let mut placing = PLACING.lock().unwrap_or_else(|e| e.into_inner());
    placing.retain(|_, (_, t)| now.saturating_duration_since(*t) < CLAIM_FOR);
    if placing.get(&team).is_some_and(|(other, _)| *other != who) {
        return false;
    }
    placing.insert(team, (who, now));
    true
}

/// Whether another than `who` is at placing its team's kisk.
fn claimed(team: u32, who: u32, now: Instant) -> bool {
    let placing = PLACING.lock().unwrap_or_else(|e| e.into_inner());
    placing.get(&team).is_some_and(|(other, t)| *other != who && now.saturating_duration_since(*t) < CLAIM_FOR)
}

fn release(team: u32, who: u32) {
    let mut placing = PLACING.lock().unwrap_or_else(|e| e.into_inner());
    if placing.get(&team).is_some_and(|(w, _)| *w == who) {
        placing.remove(&team);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::siege;

    const NOT: Carry = Carry { has: false, can: false, brings: false, spare: false, had: false, fetch: false };
    const HAS: Carry = Carry { has: true, brings: true, ..NOT };
    const CAN: Carry = Carry { can: true, ..NOT };

    /// Three of a group, those who have one first: who comes later doesn't take their place.
    #[test]
    fn who_brings_a_kisk() {
        assert_eq!(carriers(&[(9, CAN)], 1), [9]);
        assert_eq!(carriers(&[(9, CAN), (7, CAN), (8, CAN)], CARRIERS), [7, 8, 9]);
        // 7, 8 and 9 bought theirs; 3 joins, then 8 leaves
        assert_eq!(carriers(&[(7, HAS), (8, HAS), (3, CAN), (9, HAS)], CARRIERS), [7, 8, 9]);
        assert_eq!(carriers(&[(7, HAS), (3, CAN), (9, HAS), (4, CAN)], CARRIERS), [7, 9, 3]);
        // who can't afford one (or was refused) is passed over
        assert_eq!(carriers(&[(1, NOT), (2, CAN), (3, NOT)], CARRIERS), [2]);
        assert!(affordable(80_000, 30_000) && !affordable(79_999, 30_000) && !affordable(100_000, 90_000));
        assert_eq!((kinds(false, false)[0], kinds(true, false)[0], kinds(true, true)[0]), (KiskKind::Group, KiskKind::Group, KiskKind::Alliance));
        assert!(!kinds(true, false).contains(&KiskKind::Personal) && !kinds(true, true).contains(&KiskKind::Group));
    }

    #[test]
    fn whose_kisk_we_bind_to() {
        let now = Instant::now();
        let k = Standing { creator: 5, use_mask: 4, members: 2, max_members: 6, revives: 9, expires: now + Duration::from_secs(3600), map: 1, at: Position::default() };
        assert!(usable(&k, 1, &[5, 6], false, now), "our group's");
        assert!(usable(&k, 5, &[], false, now), "our own, alone");
        assert!(!usable(&k, 1, &[6], false, now), "someone else's");
        assert!(!usable(&k, 1, &[5, 6], true, now), "a group's, of maybe another group of the alliance");
        assert!(usable(&Standing { use_mask: 5, ..k }, 1, &[5, 6], true, now));
        assert!(!usable(&Standing { use_mask: 3, ..k }, 1, &[5, 6], false, now), "personal");
        assert!(!usable(&Standing { members: 6, ..k }, 1, &[5], false, now), "full");
        assert!(!usable(&Standing { revives: 0, ..k }, 1, &[5], false, now));
        assert!(!usable(&Standing { expires: now + Duration::from_secs(60), ..k }, 1, &[5], false, now), "about to go");
    }

    /// A kisk about to be used up comes last, however near.
    #[test]
    fn which_kisk_we_bind_to() {
        use std::cmp::Ordering::*;
        assert!(low(0) && low(LOW) && !low(LOW + 1));
        assert_eq!(better((LOW, 2.0), (18, 30.0)), Greater);
        assert_eq!(better((9, 2.0), (18, 30.0)), Less, "both good: the nearer");
        assert_eq!(better((1, 9.0), (LOW, 3.0)), Greater);
    }

    /// Going for another kisk ends by itself: after a while, or two more deaths; one we are bound to
    /// starts it all over.
    #[test]
    fn fetching_another_ends() {
        let now = Instant::now();
        let f = Fetching { since: now, deaths: 0 };
        assert!(!f.in_vain(now) && !f.in_vain(now + FETCH_FOR) && f.in_vain(now + FETCH_FOR + Duration::from_secs(1)));
        let mut p = KiskPlan::default();
        p.died();
        assert!(p.died && p.fetching.is_none());
        p.fetching = Some(f);
        p.died();
        assert!(!p.fetching.unwrap().in_vain(now));
        p.died();
        assert!(p.fetching.unwrap().in_vain(now));
        p.bound();
        assert!(!p.died && p.fetching.is_none());
        // back to life at the kisk with its last revive: that life first
        p.died();
        p.revives_there();
        assert!(p.revived_there() && !p.died);
        // back at the obelisk
        p.died();
        assert!(!p.revived_there() && p.died);
    }

    /// The others wait while somebody brings one, 90 s in all, however often they die.
    #[test]
    fn waiting_for_the_kisk() {
        let s = Duration::from_secs;
        assert_eq!(wait_ends(false, false, true, s(0)), None);
        assert_eq!(wait_ends(false, false, true, WAIT_FOR - s(1)), None);
        assert!(wait_ends(false, false, true, WAIT_FOR).is_some(), "too long");
        assert!(wait_ends(false, false, false, s(0)).is_some(), "nobody brings one");
        assert!(wait_ends(true, false, true, s(0)).is_some() && wait_ends(false, true, true, s(0)).is_some());
        let now = Instant::now();
        let mut p = KiskPlan::default();
        assert_eq!(p.waited(1141, now + s(500)), s(0), "not begun");
        assert!(p.wait_begins(1141, now) && !p.wait_begins(1141, now + s(5)));
        p.died();
        assert!(!p.waiting && p.wait_begins(1141, now + s(60)));
        assert_eq!(p.waited(1141, now + s(90)), s(90), "one clock for all deaths");
        p.new_siege();
        assert_eq!((p.waited(1141, now + s(100)), p.waited(1131, now + s(100))), (s(100), s(0)), "joined again, another one");
        p.wait_begins(1131, now + s(100));
        p.bound();
        assert!(!p.waiting);
    }

    /// The team's kisk was destroyed while the siege is on: one goes back for all.
    #[test]
    fn who_replaces_a_destroyed_kisk() {
        let bound = Carry { had: true, ..NOT };
        let spare = Carry { has: true, spare: true, had: true, ..NOT };
        assert_eq!(replacer(&[(1, bound), (9, spare), (7, spare)]), Some(7), "one only");
        // 7 lies dead, 8 has its own on cooldown (`may_place`)
        let no = Carry { spare: false, ..spare };
        assert_eq!(replacer(&[(7, no), (8, no), (9, spare)]), Some(9));
        assert_eq!(replacer(&[(1, bound), (7, no)]), None);
        // 9 set out already, or comes by the landing place with its own
        assert_eq!(replacer(&[(7, spare), (9, Carry { brings: true, ..spare })]), Some(9));
        let never = Carry { had: false, ..spare };
        assert_eq!(replacer(&[(7, never)]), None, "no kisk yet: that isn't a lost one");
        assert_eq!(replacer(&[(7, never), (8, bound)]), Some(7), "not bound to it itself");
        // after a death it may try again
        let mut p = KiskPlan { no_replacing: true, replacing: Some(Instant::now()), near_spot: true, ..Default::default() };
        p.died();
        assert!(!p.no_replacing && p.replacing.is_none() && !p.near_spot);
        // waited to place its own while another's was placed: still good for later
        let now = Instant::now();
        let mut p = KiskPlan { placing: Some(now), ..Default::default() };
        p.bound();
        assert!(p.had && p.may_place(now + PLACE_FOR));
        p.new_siege();
        assert!(!p.had);
    }

    #[test]
    fn where_the_next_kisk_goes() {
        // used up: beside the old one, wherever we are to land
        assert!(succeeds_here(false, BESIDE, false) && !succeeds_here(false, BESIDE + 1.0, true));
        // by an artifact we lost: never there
        assert!(!succeeds_here(true, 5.0, false) && succeeds_here(true, 400.0, true));
        assert!(is_given_up(400.0, false));
        assert!(!is_given_up(LATE_REACH, false), "an enemy artifact near where we land: kisks there all the same");
        assert!(is_given_up(5.0, true), "gathering to take the artifact back: nobody goes in to bind");
    }

    /// None left in the team before the siege: one goes, when it is back in time.
    #[test]
    fn who_fetches_another_before_the_siege() {
        let able = Carry { had: true, fetch: true, ..NOT };
        assert_eq!(fetcher(&[(9, able), (7, able), (3, Carry { had: true, ..NOT })]), Some(7));
        assert_eq!(fetcher(&[(9, able), (7, Carry { has: true, ..able })]), None, "7 has one, or is buying one");
        assert_eq!(fetcher(&[(9, Carry { had: false, ..able })]), None, "never had one");
        let s = Duration::from_secs;
        assert_eq!(fetch_walk(None), None, "nobody knows when it starts");
        assert_eq!((fetch_walk(Some(s(30))), fetch_walk(Some(FETCH_SPARE))), (None, None));
        // 1350 m there and back at 5 m/s: 9 min, and a minute
        assert!(fetch_walk(Some(s(600))).is_some_and(|m| (m - 1350.0).abs() < 1.0));
    }

    #[test]
    fn who_buys_one_after_a_death() {
        assert!(buys(true, false, false, true) && !buys(false, false, false, false));
        assert!(buys(false, true, false, false), "back to life far away");
        assert!(!buys(false, true, true, false) && !buys(false, true, false, true), "there is one, or will be");
    }

    #[test]
    fn a_merchant_by_the_way() {
        let p = |x: f32, y: f32| Position { x, y, z: 0.0, heading: 0 };
        assert!(by_the_way(p(0.0, 0.0), p(140.0, 0.0), None, DETOUR) && !by_the_way(p(0.0, 0.0), p(160.0, 0.0), None, DETOUR));
        // far off, but next to the portal we go to
        assert!(by_the_way(p(0.0, 0.0), p(2500.0, 60.0), Some(p(2500.0, 0.0)), DETOUR));
        assert!(!by_the_way(p(0.0, 0.0), p(0.0, 400.0), Some(p(2500.0, 0.0)), DETOUR));
        // looked for in vain: again farther on, or where we arrive
        let mut plan = KiskPlan { no_shop: Some(p(0.0, 0.0)), ..Default::default() };
        assert!(plan.looked_here(&p(100.0, 0.0)) && !plan.looked_here(&p(200.0, 0.0)));
        plan.arrived();
        assert!(!plan.looked_here(&p(0.0, 0.0)));
    }

    #[test]
    fn where_we_revive() {
        let abyss = Some(400010000);
        assert!(revives_at_kisk(5000, abyss, abyss));
        assert!(!revives_at_kisk(0, abyss, abyss), "used up or destroyed, or no abyss points");
        assert!(!revives_at_kisk(5000, abyss, None), "no siege, or it is over");
        assert!(!revives_at_kisk(5000, Some(210050000), abyss) && !revives_at_kisk(5000, None, abyss));
    }

    #[test]
    fn one_places_at_a_time() {
        let now = Instant::now();
        let team = 4_000_000_001;
        assert!(claim(team, 1, now) && !claim(team, 2, now) && claim(team, 1, now));
        assert!(claimed(team, 2, now) && !claimed(team, 1, now) && !claimed(team, 2, now + CLAIM_FOR));
        release(team, 2);
        assert!(!claim(team, 2, now));
        release(team, 1);
        assert!(claim(team, 2, now) && claim(team, 1, now + CLAIM_FOR));
    }

    /// Refusals and broken-off casts end by themselves, a placed kisk brings the cooldown.
    #[test]
    fn no_endless_tries() {
        let now = Instant::now();
        assert!(KiskPlan::default().may_place(now));
        assert!(!KiskPlan { refused: TRIES, ..Default::default() }.may_place(now));
        assert!(!KiskPlan { cancelled: CANCELS, ..Default::default() }.may_place(now));
        let mut held = KiskPlan { placing: Some(now), ..Default::default() };
        assert!(held.may_place(now) && !held.may_place(now + PLACE_FOR), "no quiet to place it");
        held.died();
        assert!(held.may_place(now + PLACE_FOR));
        let mut p = KiskPlan { refused: TRIES, ready_at: Some(now + COOLDOWN), ..Default::default() };
        p.new_siege();
        assert!(!p.may_place(now) && p.may_place(now + COOLDOWN), "the cooldown outlasts the siege");
        assert!(p.just_placed(now) && !p.just_placed(now + Duration::from_secs(11)) && !KiskPlan::default().just_placed(now));
    }

    /// Against the server data and the Reshanta navmesh: for every gate of the lower fortresses, whoever
    /// holds them, a place to wait with a kisk before the siege (outside all FORT zones) and one for a
    /// kisk at the landing place during it, where kisks are allowed, clear of what attacks us, with a
    /// walk to the gate; and a merchant with kisks near where each race arrives.
    #[test]
    fn kisk_places_of_the_lower_fortresses() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let map = 400010000u32;
        let (Ok(file), shields) = (aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, map)), aion_nav::shields::read_shields(&navdir)) else { return };
        let Some(shields) = shields.get(&map) else { return };
        let shields: Vec<&aion_nav::Shield> = shields.iter().collect();
        let nav = NavMap::new(file);
        nav.load_all();
        let allowed = |p: [f32; 3]| !data.siege.kisk_forbidden(map, p[0], p[1], p[2]);
        let clear = |a: [f32; 3], w: &[[f32; 3]]| shields.iter().all(|s| !s.crossed_by_path(a, w));
        let forts: Vec<&aion_data::Fortress> = data.siege.fortresses.values().filter(|f| f.world == map).collect();
        let zones: Vec<&Prism> = forts.iter().filter_map(|f| f.zone.as_ref()).collect();
        assert!(zones.len() >= 3);
        for fort in [1131u32, 1132, 1141] {
            for (owner, set) in &data.siege.fortresses[&fort].sets {
                for race in [QuestRace::Elyos, QuestRace::Asmodians] {
                    // (nobody attacks a fortress of their own)
                    if matches!((owner, race), (aion_data::SiegeRace::Elyos, QuestRace::Elyos) | (aion_data::SiegeRace::Asmodians, QuestRace::Asmodians)) {
                        continue;
                    }
                    let mut foes = siege::siege_foes(&data.quests, set);
                    foes.extend(super::super::danger::notice_ranges(&super::super::danger::foes(&data.quests, map, race)));
                    let boss = set.bosses[0];
                    for (i, gate) in set.gates.iter().enumerate() {
                        let g = [gate.x, gate.y, gate.z];
                        let started = Instant::now();
                        let early = early_spot(&nav, g, &foes, &zones, allowed, |p| siege::open_sky(&shields, p), clear).unwrap_or_else(|| panic!("{fort} {owner:?}, {race:?}: nowhere to wait off gate {i}"));
                        let ms = started.elapsed().as_millis();
                        let q = [early.x, early.y, early.z];
                        let walk = path_len(q, &nav.find_path(q, g).unwrap());
                        eprintln!("{fort} {owner:?}, {race:?}, gate {i}: early {early:?}, {walk:.0} m to the gate ({ms} ms)");
                        assert!(allowed(q) && walk <= EARLY_WALK && !forts.iter().any(|f| f.inside(q[0], q[1], q[2])));
                        assert!(foes.iter().all(|(f, reach)| path_len(*f, &[q]) > reach + CLEAR_LEAST), "{fort} gate {i}: noticed");

                        let muster = siege::gather_spot(&nav, g, [boss.x, boss.y, boss.z], &foes, |p| siege::open_sky(&shields, p), clear).unwrap();
                        let m = [muster.x, muster.y, muster.z];
                        let late = late_spot(&nav, m, &foes, allowed).unwrap_or_else(|| panic!("{fort} {owner:?}, {race:?}: no kisk near the landing place of gate {i}"));
                        eprintln!("    late {late:?}, {:.0} m from the landing place", late.distance(&muster));
                        let q = [late.x, late.y, late.z];
                        assert!(allowed(q) && nav.find_path(q, g).is_some());
                        assert!(foes.iter().all(|(f, reach)| path_len(*f, &[q]) > *reach), "{fort} gate {i}: noticed");
                        assert!(early.distance(&muster) <= KISK_NEAR, "{fort} gate {i}: {:.0} m between them", early.distance(&muster));
                    }
                }
            }
        }
        // the Abyss landings: a walk to a merchant with the kisks we buy
        for (race, at) in [(QuestRace::Asmodians, [1078.71f32, 2838.54, 1636.58]), (QuestRace::Elyos, [2865.86, 1036.57, 1528.12])] {
            let start = nav.nearest_ground(at).unwrap();
            for kind in [KiskKind::Group, KiskKind::Alliance] {
                let item = kisks::for_race(kind, race).item;
                let walk = sellers(&data.quests, item, race, map).iter().filter_map(|(_, p)| Some(path_len(start, &nav.find_path(start, [p.x, p.y, p.z])?))).fold(f32::MAX, f32::min);
                eprintln!("{race:?} {kind:?}: {walk:.0} m to a merchant");
                assert!(walk <= BUY_WALK, "{race:?} {kind:?}: {walk}");
            }
        }
    }
}
