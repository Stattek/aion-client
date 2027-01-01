//! Quest play: which quest to work on and what to do for it ([`Brain`]), and how to click
//! through an NPC's quest dialog ([`TalkRun`]).
//!
//! The server runs all quest logic; the client only talks to NPCs, kills, loots, uses objects
//! and presses dialog buttons. Retail knows which buttons a page has from its HTML dialog files
//! (`data/dialogs`, not available here), so [`TalkRun`] presses the likely ones in order and
//! reads the server's answer: an action no quest handler takes comes back as a dialog page with
//! the same number (`DialogService.handleQuestDialogueOrSendNextPage`), a taken one changes the
//! quest (SM_QUEST_ACTION) or shows another page.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use aion_client::world::Dialog;
use aion_client::World;
use aion_data::quests::LureTo;
use aion_data::{EscortTo, GameData, QuestProgress, QuestRace, QuestReq, QuestScript, QuestTemplate};
use aion_proto::game::cm::{self, dialog_action as act};
use aion_proto::game::sm::{at_step, quest_status, QuestEntry};
use aion_proto::game::types::{Position, Race};
use tracing::{debug, info};

use crate::xp::{self, Estimate, GrindSpot, PaceView, SharedLedger};

/// Which quests the bot does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum QuestFocus {
    /// Campaign (mission) quests only.
    Campaign,
    /// Side quests only.
    Side,
    /// Both; active campaign quests before active side quests, new ones only when nothing
    /// active can move.
    All,
    /// Campaign quests whenever one can move (active or available to pick up, ahead of open
    /// side quests); side quests only when the campaign is blocked (level, a prerequisite), those
    /// that unlock a campaign quest first.
    CampaignFirst,
    /// Whatever levels the bot fastest: side quests and hunting spots by experience per hour
    /// (`fastest_task`), the campaign still in its order.
    Fastest,
}

/// How long a quest the bot can't make progress on is left alone.
const SHELVE_FOR: Duration = Duration::from_secs(600);
/// Quests we can't do at all as things stand (stuck past their last step, gathering beyond our
/// skill) are left alone this long.
const SHELVE_LONG: Duration = Duration::from_secs(3600);
/// Given up this often already, a quest whose targets we don't find is left alone for `SHELVE_LONG`.
const NO_TARGET_GIVE_UPS: u32 = 2;
/// Deaths on one quest within `DEATH_WINDOW` before it is held back for `SHELVE_LONG` (`died_on`).
const MAX_DEATHS: usize = 3;
const DEATH_WINDOW: Duration = Duration::from_secs(30 * 60);
/// A gear quest given up this often (failures, deaths) no longer goes ahead of everything until our
/// next level: every shelving ends, and the same quest first in line again would hold us for good.
const GEAR_GIVE_UPS: u32 = 2;
/// The Ascension quests (Elyos, Asmodian): the server holds non-Daevas at level 9 with a full
/// experience bar (`PlayerCommonData.setExp`) until one is done (`updateDaeva`), so from level 9
/// nothing else gains anything.
const ASCENSION: [u32; 2] = [1006, 2008];
/// The Abyss entry quests (`quest_zone="Abyss Entry Quest"`, all missions the server starts by
/// itself: the first at level 25, each next one when the one before is done): Elyos 1920 →
/// 1921 → 1922 → 1044, Asmodians 2945 → 2946 → 2947 → 2042. The last one opens the Abyss gates
/// (`required_quest` of the portals), and with them sieges and the Reshanta quests.
const ABYSS_ENTRY: [u32; 8] = [1920, 1921, 1922, 1044, 2945, 2946, 2947, 2042];

/// Whether one of these quests (`Brain::locked_by`) is an Abyss entry quest: the way they shut
/// is an Abyss gate.
pub fn opens_abyss(quests: &[u32]) -> bool {
    quests.iter().any(|q| ABYSS_ENTRY.contains(q))
}

/// Quests that go before everything else (but gear an under-geared bot needs: `Brain::gear_task`,
/// between the two) whenever we have them, however far we have outleveled
/// them (bots a GM leveled past 25 had the Abyss entry quests last in line, as outleveled, and
/// never got to the Abyss): Ascension, then the Abyss entry quests.
fn comes_first(quest: u32) -> bool {
    ASCENSION.contains(&quest) || ABYSS_ENTRY.contains(&quest)
}

/// Sort key among those: Ascension, the Abyss entry quests, the rest.
fn rank(quest: u32) -> u8 {
    if ASCENSION.contains(&quest) {
        0
    } else if ABYSS_ENTRY.contains(&quest) {
        1
    } else {
        2
    }
}
/// How many quests back `Brain::unlock_chain` looks from the one that opens a way.
const UNLOCK_DEPTH: usize = 8;
/// Why bot.rs says a kill task failed when nothing to kill was in sight.
const NO_TARGET: &str = "no target";
/// Why a started quest without a task is set aside.
const NOTHING_LEFT: &str = "nothing left to try";

/// Started missions we can't finish yet, left alone at every step.
/// 24023: from step 2 its three items are in three rooms of the Sky Temple (320050000), each behind its own door, and
/// two of the rooms are crossed only by gliding, one by two glides in a row (TODO 61). The steps before give nothing, and
/// cost a flight to the roof (840 bot-minutes in 69 min, 2026-12-25).
/// 14023: its monsters are inside the Eracus temple, and the only way in we found is through an invisible wall and the
/// floor, as no player could (435 `no air route` in 69 min).
/// 14045, 24045: the agents 279023 and 279024 stand on an islet in Reshanta, 712 m from any other ground: too far for
/// the 60 s of flight one starts with, and with 76 s `airways` gives up on the way to that ground (33 trips across the
/// Abyss for nothing in 69 min).
///
/// Since the run of 2026-12-25 (16 h, none of these ever done; bot-hours with fights and followers):
/// 24022 (28): from step 4 its portal 730052 in Morheim wants title 58 worn. 2951 (18): Garkbinerk in upper
/// Reshanta (3390, 2447, 2767), no air route from Primum. 1352 (3): no way to its monsters. 2373 (10): no way to the
/// Fire Temple's door in Morheim (1591, 975, 141). 18602, 28602 (28): Kromede's Trial puts bots back to step 0 on every death
/// or exit, 22 bots; its repeats 18605-18607 and 28605-28607 are in there too. 24046 (6): solo instance 320120000,
/// level 43 monsters, 50 deaths at 33. 24051 (20): the walk through the mine to 700359, 71 deaths at 33-36.
/// 14047 (5): from step 2 on alone in Azoturan (310100000), its boss 233877 is level 45: 37 deaths at 35-38. Leaving
/// the instance puts it back to step 2. 3910, 4931: a hundred casts of 9912, a
/// soulstone's skill. 3912, 4933: twenty resurrections. 3926, 3927, 4926, 4927: ten casts on an enemy, and `Task::CastSkill` has
/// only ourselves for a target.
///
/// (quest, from this step on, until we are this level; 0: at any)
const NOT_YET: [(u32, u8, u8); 27] = [
    (3910, 0, 0),
    (4931, 0, 0),
    (3912, 0, 0),
    (4933, 0, 0),
    (3926, 0, 0),
    (3927, 0, 0),
    (4926, 0, 0),
    (4927, 0, 0),
    (14023, 0, 0),
    (24023, 0, 0),
    (14045, 0, 0),
    (24045, 0, 0),
    (24022, 4, 0),
    (2951, 0, 0),
    (1352, 0, 0),
    (2373, 0, 0),
    (18602, 0, 0),
    (28602, 0, 0),
    (18605, 0, 0),
    (18606, 0, 0),
    (18607, 0, 0),
    (28605, 0, 0),
    (28606, 0, 0),
    (28607, 0, 0),
    (24046, 3, 44),
    (14047, 2, 43),
    (24051, 5, 39),
];

/// Whether `quest` at `step` waits in `NOT_YET` for somebody of `level`.
fn not_yet(quest: u32, step: u8, level: u8) -> bool {
    NOT_YET.iter().any(|&(q, from, until)| q == quest && step >= from && (until == 0 || level < until))
}

/// How near a talk is that we finish before anything else after a lift ride (`talk_at_hand`, metres).
const AT_HAND: f32 = 120.0;
const SAME_FLOOR: f32 = 30.0;

/// `Brain::failed`: no way to where the quest's monsters or objects are.
pub const UNREACHABLE: &str = "unreachable";

/// A mission whose way was refused as too dangerous stays held at least this long (`more_helpers`).
const GROUP_HOLD_MIN: Duration = Duration::from_secs(300);
/// Failed attempts (talks that changed nothing, uses without effect) before shelving.
const MAX_FAILURES: u32 = 6;
/// A quest this many levels below ours or fewer still fits; older ones give little experience,
/// and better-fitting quests on other maps go first.
const LEVEL_FIT: u8 = 4;
/// This close to an item-use zone's center counts as inside it.
const USE_ZONE_NEAR: f32 = 8.0;
/// `fastest`: the next campaign quest goes first once we are this many levels past its level
/// (it must not fall behind: later missions and what they unlock wait for it), as long as it
/// still fits our level (`LEVEL_FIT`) …
const CAMPAIGN_BEHIND: u8 = 2;
/// … and until then its experience per hour counts this much more (so do the side quests a
/// mission needs).
const CAMPAIGN_WEIGHT: f64 = 2.0;
/// `fastest`: what we are doing is kept until something else pays this much more.
const SWITCH_GAIN: f64 = 1.25;
/// `fastest`: a quest that takes us to another map is kept until it moves on, for this long at most: what pays more
/// on the way there or on arrival doesn't turn us round (2026-12-26: 3,000 of 3,600 such trips ended that way).
const COMMIT_FOR: Duration = Duration::from_secs(30 * 60);
/// A quest we travelled for and dropped once there without getting anywhere is left alone this long, twice as long
/// each time (`LEAVE_ALONE_MAX` at most).
const DROPPED_FOR: Duration = Duration::from_secs(20 * 60);
const LEAVE_ALONE_MAX: Duration = Duration::from_secs(4 * 3600);
/// Hunting gave about this much of what the spots promise (`xp::GrindSpot::estimate`: 0.81M of 1.63M XP/h, 2026-12-26).
const GRIND_REAL: f64 = 0.55;
/// From this many quests in the log on, those far below our level are given up (`Brain::outgrown`).
const LOG_TIDY: usize = 30;
/// Quests this many levels below ours or more are given up however empty the log is (`Brain::old`; the user).
const LOG_OLD: u8 = 10;
/// Talks with the same NPC that end where one before ended: after this many the quest is left alone.
const TALK_ROUNDS: u32 = 3;
/// `fastest`: this many quests of each other map are rated, those with the most experience.
const OFFERS_PER_MAP: usize = 12;

/// The walk counted on another map when we don't know where its hop leaves us (metres).
const OTHER_MAP_WALK: f32 = 500.0;
/// `fastest`: a hunting spot is kept at least this long (or until a level-up).
const GRIND_MIN: Duration = Duration::from_secs(300);
/// A hunting spot we couldn't hunt at is left alone this long.
const BAD_GRIND_FOR: Duration = Duration::from_secs(600);
/// A death this near a hunting spot's middle is one at that spot.
const GRIND_NEAR: f32 = 100.0;
/// A monster is led to a place this far off at most: it goes home 200 m from its spawn (`AiInfo.chaseHome`).
pub const LURE_FAR: f32 = 180.0;

/// One thing to do next.
#[derive(Debug, Clone, PartialEq)]
pub enum Task {
    /// Talk to an NPC (template id) about a quest; `accept` = the quest isn't started yet.
    Talk { quest: u32, npc: u32, accept: bool },
    /// Kill NPCs with these template ids.
    Kill { quest: u32, npcs: Vec<u32> },
    /// Use objects with these template ids (quest items lying around).
    Use { quest: u32, npcs: Vec<u32> },
    /// Gather from gatherables with these template ids (ore, plants).
    Gather { quest: u32, npcs: Vec<u32> },
    /// Walk close to an NPC (at-distance event).
    Approach { quest: u32, npc: u32 },
    /// Use a quest item from the inventory.
    UseItem { quest: u32, item: u32 },
    /// Equip a quest item (the stigma quests' quest stigma, into a stigma slot).
    EquipItem { quest: u32, item: u32 },
    /// Walk into a quest zone.
    Visit { quest: u32, zone: String, at: Position },
    /// Lead the NPC that follows us there, at its pace.
    Escort { quest: u32, to: Position },
    /// Fly through flying rings: `(center, plane normal)` each.
    Rings { quest: u32, rings: Vec<([f32; 3], [f32; 3])> },
    /// Ride a windstream (template id = windstream id / 1000).
    Windstream { quest: u32, id: u32 },
    /// Cast a quest skill (`registerQuestSkill`) on a quest NPC in sight, or on ourselves.
    CastSkill { quest: u32, skill: u32, npcs: Vec<u32> },
    /// Hand in from the quest journal (`can_report` quests without a reward choice).
    Report { quest: u32 },
    /// Go one map closer to a quest zone, flying rings or windstream: use `npc` with `hop`.
    Travel { quest: u32, npc: u32, hop: Hop },
    /// Buy `count` of `item` from one of the merchants `npcs`.
    Buy { quest: u32, item: u32, count: u64, npcs: Vec<u32> },
    /// Craft with `recipe` at the craft's tool (the components are in the cube).
    Craft { quest: u32, recipe: u32 },
    /// Hunt these monsters around `at` for the experience (no quest: `quest()` is 0).
    Grind { npcs: Vec<u32>, at: Position },
}

impl Task {
    pub fn quest(&self) -> u32 {
        match self {
            Task::Talk { quest, .. }
            | Task::Kill { quest, .. }
            | Task::Use { quest, .. }
            | Task::Gather { quest, .. }
            | Task::Approach { quest, .. }
            | Task::UseItem { quest, .. }
            | Task::EquipItem { quest, .. }
            | Task::Visit { quest, .. }
            | Task::Escort { quest, .. }
            | Task::Rings { quest, .. }
            | Task::Windstream { quest, .. }
            | Task::CastSkill { quest, .. }
            | Task::Travel { quest, .. }
            | Task::Buy { quest, .. }
            | Task::Craft { quest, .. }
            | Task::Report { quest } => *quest,
            Task::Grind { .. } => 0,
        }
    }
}

/// Class name as quest templates list it (`PlayerClass` order).
/// The advanced classes a starting class can become (`PlayerClass`, the server's order).
pub fn advanced_classes(starting_class_id: u32) -> &'static [&'static str] {
    match starting_class_id {
        0 => &["GLADIATOR", "TEMPLAR"],
        3 => &["ASSASSIN", "RANGER"],
        6 => &["SORCERER", "SPIRIT_MASTER"],
        9 => &["CLERIC", "CHANTER"],
        12 => &["GUNNER", "RIDER"],
        15 => &["BARD"],
        _ => &[],
    }
}

/// The advanced class a bot of starting class `class_id` picks at Ascension, by
/// `--advanced-class`: `mixed`, `first`, `second` or a list of class names. `slot` is the bot's
/// place among bots of the same race and starting class (`mixed` alternates on it). `None` for a
/// class that already advanced.
pub fn planned_advanced_class(choice: &str, class_id: u32, slot: u32) -> Option<&'static str> {
    let options = advanced_classes(class_id);
    if options.is_empty() {
        return None;
    }
    let pick = |i: usize| options[i.min(options.len() - 1)];
    match choice.trim().to_ascii_lowercase().as_str() {
        "first" => Some(pick(0)),
        "second" => Some(pick(1)),
        "mixed" | "" => Some(pick(slot as usize % options.len())),
        list => {
            let named = list.split(',').map(|n| n.trim().to_ascii_uppercase().replace([' ', '-'], "_")).find_map(|n| options.iter().find(|o| **o == n));
            Some(named.copied().unwrap_or(pick(slot as usize % options.len())))
        }
    }
}

pub fn class_name(class_id: u32) -> &'static str {
    const NAMES: [&str; 17] = [
        "WARRIOR", "GLADIATOR", "TEMPLAR", "SCOUT", "ASSASSIN", "RANGER", "MAGE", "SORCERER", "SPIRIT_MASTER", "PRIEST", "CLERIC",
        "CHANTER", "ENGINEER", "RIDER", "GUNNER", "ARTIST", "BARD",
    ];
    NAMES.get(class_id as usize).copied().unwrap_or("WARRIOR")
}

/// Tag of the class-specific reward lists (`<fighter_selectable_reward>`, …); starting classes have none.
pub fn class_reward_group(class_id: u32) -> &'static str {
    match class_id {
        1 => "fighter",
        2 => "knight",
        4 => "assassin",
        5 => "ranger",
        7 => "wizard",
        8 => "elementalist",
        10 => "priest",
        11 => "chanter",
        13 => "rider",
        14 => "gunner",
        16 => "bard",
        _ => "",
    }
}

/// How to get from one map to another through an NPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hop {
    /// Teleporter: AIRLINE_SERVICE dialog → map (SM_TELEPORT_MAP) → CM_TELEPORT_SELECT.
    Teleporter { loc_id: u32 },
    /// Portal: talk (use bar), or press `dialog` on its page.
    Portal { dialog: Option<u16> },
}

/// One way out of a map.
#[derive(Debug, Clone)]
struct Edge {
    npc: u32,
    hop: Hop,
    to_map: u32,
    /// Quests one of which opens it (`quest_open`); empty: open.
    quest_reqs: Vec<QuestReq>,
    min_level: u8,
    /// Kinah (teleporters; portals are free).
    price: u32,
    /// It leads into an instance taking this many players (`TravelData::instance_cap`).
    instance: Option<u8>,
}

/// What `Brain::search` found.
#[derive(Debug, Clone, PartialEq)]
struct Way {
    /// The first hop: NPC and how.
    hop: (u32, Hop),
    /// Map changes to the destination.
    hops: u32,
    /// The first way on it a quest of ours doesn't open yet (searched `past_quests` only).
    lock: Option<Vec<QuestReq>>,
}

/// Whether a route may take an edge leading to a map, given what that map is (`instance`), whether
/// the route ends there and whether we have the party for it (`party`). An instance is never a way through (each
/// entry makes a new one, with cooldowns and level limits, and its exit is no shortcut), only a
/// destination; the server wants a group for one that takes 3 or 6 players and an alliance or a
/// league for every other size above one (`PortalService.checkPlayerSize`).
fn enterable(instance: Option<u8>, destination: bool, party: bool) -> bool {
    match instance {
        None => true,
        Some(_) if !destination => false,
        Some(0 | 1) => true,
        Some(3 | 6) => party,
        Some(_) => false,
    }
}

/// Bots in a group before they take on a group quest or a group instance on their own.
pub const PARTY_MIN: usize = 3;
/// The quest log's limit (`gameserver.basic.questsize.limit`): QUEST-category quests in progress.
pub const QUEST_LOG_LIMIT: usize = 40;
/// New QUEST-category pickups stop this many short of the limit, so missions, work orders and
/// shared quests can still start (2026-11-27: 1300622 "You cannot receive any more quests" 737
/// times in 36 min, the Elyos work orders 5400/5500/5100 among them).
const QUEST_LOG_ROOM: usize = 2;
/// The server said the log is full this recently: make room whatever our count says.
const LOG_FULL_FRESH: Duration = Duration::from_secs(60);
/// A monster this many levels below us is no threat whatever its rating (`bot/pulls.rs`).
pub const EASY_BELOW: u8 = 6;

/// The group the bot is in, as far as party quests care (`Brain::set_party`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Party {
    /// Members online, us included (1 when alone).
    pub size: usize,
    /// A player leads it: where they go, we go, whatever the size.
    pub player_led: bool,
    /// `--instances`: bots form parties for group quests and instances on their own.
    pub enabled: bool,
}

impl Party {
    /// Enough of a party for group quests and group instances.
    pub fn ready(&self) -> bool {
        self.player_led || (self.enabled && self.size >= PARTY_MIN)
    }
}

/// Who of our party is with us, for the quests it does together (`Brain::set_company`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Company {
    /// Enough of it for a `[Group]` quest.
    #[default]
    Near,
    /// Too few.
    Apart,
    /// We do our own quests for now, alone.
    OnOwn,
}

/// Who a route is for (`Brain::search`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entry {
    /// Our own goals: group instances take a party (`Party::ready`).
    Own,
    /// An errand of ours (merchant, master, broker, siege): as `Own`, but `stay` doesn't shut it
    /// (it keeps our quests near the leader, not our errands, TODO 34.18).
    Errand,
    /// Following a player who leads our party.
    Following,
    /// As if we had a party.
    AnyParty,
}

/// A quest of our race the bot can do, and where to pick it up: (starter NPC, map) on maps that
/// aren't instances.
#[derive(Debug, Clone)]
struct Pickup {
    quest: u32,
    min_level: u8,
    max_level: u8,
    starters: Vec<(u32, u32)>,
}

/// A flight transport or teleport within a map: talk to `npc` (standing at `start`), fly
/// `seconds` (a teleport: `TELEPORT_SECONDS`), land at `end`. All flight routes in the data
/// start and end on the same map, so they are shortcuts (across gaps the navmesh can't cross,
/// or much shorter than walking), not map changes; so are teleports that stay on the map (the
/// Abyss landings' teleporters to the islands nearby).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Flight {
    pub npc: u32,
    pub loc_id: u32,
    pub start: Position,
    pub end: Position,
    pub seconds: f32,
    pub price: u32,
    required_quest: Option<u32>,
    /// The fortress the landing belongs to: only for the race that holds it.
    pub fortress: Option<u32>,
    /// A teleport the server starts for this dialog action (`aion_data::travel::DIALOG_TELEPORTS`:
    /// the training arenas) instead of a teleporter's map; `loc_id` is 0 then.
    pub dialog: Option<u16>,
}

impl Flight {
    /// How to take it: a teleporter's map entry, or a button on the NPC's page.
    pub fn hop(&self) -> Hop {
        match self.dialog {
            Some(action) => Hop::Portal { dialog: Some(action) },
            None => Hop::Teleporter { loc_id: self.loc_id },
        }
    }
}

/// What a teleport within a map counts as, in seconds of flight (the animation and the loading).
const TELEPORT_SECONDS: f32 = 8.0;

/// Where to find an NPC: an object in sight, its nearest spawn spot on this map, or the first
/// hop of the way to a map it spawns on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Location {
    Visible { object_id: u32, position: Position },
    Spot(Position),
    /// Use `npc` (on this map) with `hop` to get one map closer.
    Travel { npc: u32, hop: Hop },
}

impl Location {
    /// Where on this map (not for a hop to another one).
    pub fn position(&self) -> Option<Position> {
        match self {
            Location::Visible { position, .. } | Location::Spot(position) => Some(*position),
            Location::Travel { .. } => None,
        }
    }

    /// Distance used to rank candidates; anything on another map comes after everything here.
    pub fn cost(&self, from: &Position) -> f32 {
        match self {
            Location::Visible { position, .. } | Location::Spot(position) => position.distance(from),
            Location::Travel { .. } => 100_000.0,
        }
    }
}

/// The quest state attempts are kept for: status and every var, var 4's top byte included (2947
/// counts its arena kills there: Garm, tried before the kills, was skipped after them, TODO 34.34).
fn attempts_key(q: &QuestEntry) -> u64 {
    (q.status as u64) << 32 | q.vars as u64
}

/// Whether the server put a started quest back to an earlier step: var 0 is lower, and so are the
/// vars as a whole (steps past 63 and kill counts past 63 spill into the next vars: from step 2 to
/// 64 var 0 drops to 0, but that is forward). Var 0 as before with a counter at 0 again is none.
fn stepped_back(before: &QuestEntry, now: &QuestEntry) -> bool {
    before.status == quest_status::START && now.status == quest_status::START && now.var(0) < before.var(0) && now.vars < before.vars
}

/// Per-quest memory of what didn't work in the current quest state.
#[derive(Debug, Default)]
struct Attempts {
    /// `attempts_key` the entries are for; reset when the quest moves on.
    key: u64,
    tried_npcs: Vec<u32>,
    /// NPCs we found no path to, and from where: tried only as long as we are still about there.
    unreached: Vec<(u32, Judged)>,
    reported: bool,
    visited: Vec<String>,
    used_items: Vec<u32>,
    /// We held everything to bring: the NPCs who had nothing for us before were asked again.
    had_all: bool,
    rings: bool,
    windstreams: Vec<u32>,
    skills: Vec<u32>,
    /// Turns waited where the escorted NPC had to go; `ESCORT_WAITS`: this escort is given up.
    escort_waits: u32,
    /// Quest object instances used at this step: object id → (uses, position).
    objects: HashMap<u32, (u32, Position)>,
}

impl Attempts {
    /// The NPCs not to try (again) now.
    fn skip(&self, world: &World) -> Vec<u32> {
        self.tried_npcs.iter().copied().chain(self.unreached.iter().filter(|(_, j)| j.blocks(world)).map(|(n, _)| *n)).collect()
    }
}

/// Where and when something was found to have no path. From elsewhere it may have one (2026-12-23:
/// Eltnen's town is joined to the rest of the map only by flights; 564, 528 and 550 looked for
/// 1498's NPC 204004 from there, once, and never tried again: "nothing left to try" every 10 min
/// for the rest of the hour, though from the flights' ends there is a way).
#[derive(Debug, Clone, Copy)]
struct Judged {
    map: u32,
    from: Position,
    at: Instant,
    /// How long it counts for `blocks`.
    lasts: Duration,
}

impl Judged {
    fn now(world: &World) -> Self {
        Self { map: world.world_id, from: world.position, at: Instant::now(), lasts: BAD_SPOT_FOR }
    }

    /// The NPC isn't worth trying from here, nor worth coming to its map for (2026-12-26: judged only on its own map,
    /// 3910 was a good offer again as soon as the bot was back in Eltnen, 23 bots went to and fro 3,000 times).
    fn blocks(&self, world: &World) -> bool {
        self.at.elapsed() < self.lasts && (self.map != world.world_id || self.from.distance_2d(&world.position) < JUDGED_NEAR)
    }

    /// Still true where we are now.
    fn holds(&self, world: &World) -> bool {
        self.map == world.world_id && self.at.elapsed() < BAD_SPOT_FOR && self.from.distance_2d(&world.position) < JUDGED_NEAR
    }
}

/// A walk that ends this near to a spawn spot went to it (metres).
const AT_SPOT: f32 = 5.0;
/// No way to a spot has to be found from two places at least this far apart (metres) before it counts as having none.
const NO_WAY_APART: f32 = 200.0;
/// Quests whose way ends this near to where another's was refused for its guards are behind the same ones (metres).
const SAME_GUARDS: f32 = 60.0;

/// Spawn spots that no path, leap or flight leads to from the main ground of their map. Shared by the bots of a race
/// until the program ends, whatever else is forgotten when one of them is stuck (`Brain::forget_unreachable`):
/// 3038's NPC 798200, in a crater nobody walks into, was set out for 22 times by 4 bots (2026-12-31).
#[derive(Debug, Default)]
pub struct NoWays {
    /// (Elyos, map, spot) and from where none was found first.
    looked: Vec<(bool, u32, Position, Position)>,
    spots: Vec<(bool, u32, Position)>,
}

pub type SharedNoWays = Arc<Mutex<NoWays>>;

/// The one all bots of this process share.
pub static NO_WAYS: LazyLock<SharedNoWays> = LazyLock::new(SharedNoWays::default);

impl NoWays {
    /// From where no way to `spot` was found first.
    fn first_look(&self, elyos: bool, map: u32, spot: &Position) -> Option<Position> {
        self.looked.iter().find(|(e, m, s, _)| (*e, *m) == (elyos, map) && s.distance(spot) < AT_SPOT).map(|(.., from)| *from)
    }

    /// No way to `spot` from `from`. Whether that settles it: none from somewhere else either.
    fn note(&mut self, elyos: bool, map: u32, spot: Position, from: Position) -> bool {
        match self.first_look(elyos, map, &spot) {
            None => {
                self.looked.push((elyos, map, spot, from));
                false
            }
            Some(first) if first.distance_2d(&from) <= NO_WAY_APART => false,
            Some(_) => {
                // (another bot may have been as quick)
                if !self.spots.iter().any(|(e, m, s)| (*e, *m) == (elyos, map) && s.distance(&spot) < 1.0) {
                    self.spots.push((elyos, map, spot));
                }
                true
            }
        }
    }
}

fn spot_position(s: &aion_data::quests::Spot) -> Position {
    Position { x: s.x, y: s.y, z: s.z, heading: 0 }
}

/// Turns (2 s each) at an escort's end for the server to notice (it looks every second): after
/// these nobody is following us, and the step's other ways are tried.
const ESCORT_WAITS: u32 = 5;

/// Uses of one quest object instance at the same quest step before trying another instance:
/// the same tombstone/sack used over and over without the quest moving on is probably the
/// wrong one (or its spawn/drop goes elsewhere).
const OBJECT_TRIES: u32 = 3;

/// What `fastest` goes for.
#[derive(Debug, Clone, Copy)]
struct Choice {
    /// 0: hunting.
    quest: u32,
    since: Instant,
    level: u8,
    /// The quest's state then (`quest_state`).
    state: u64,
    /// The map it takes us to, when that isn't the one we chose it on, and whether we have been there.
    to: Option<u32>,
    arrived: bool,
}

/// A place on the trip `Brain::estimate` imagines.
#[derive(Debug, Clone, Copy)]
struct Place {
    map: u32,
    at: Position,
}

/// `attempts_key` of `quest` as we have it (not started: as good as status NONE).
fn quest_state(world: &World, quest: u32) -> u64 {
    world.quest(quest).map_or((quest_status::NONE as u64) << 32, attempts_key)
}

pub struct Brain {
    data: Arc<GameData>,
    focus: QuestFocus,
    race: QuestRace,
    class_name: &'static str,
    reward_group: &'static str,
    shelved: HashMap<u32, Instant>,
    /// Quests held back until then (`hold`): unlike shelving, progress doesn't end it (2947's
    /// timer and deaths move its var while it is held).
    holds: HashMap<u32, Instant>,
    /// Quests held until we level up, or until gear that was behind our level no longer is
    /// (`hold_until_level`): our level then, and whether the gear was behind it.
    level_holds: HashMap<u32, (u8, bool)>,
    /// When the server last refused a quest for a full log (1300622).
    log_full_at: Option<Instant>,
    failures: HashMap<u32, u32>,
    attempts: HashMap<u32, Attempts>,
    /// Map → ways out of it.
    edges: HashMap<u32, Vec<Edge>>,
    /// Map → flight transports on it.
    flights: Arc<HashMap<u32, Vec<Flight>>>,
    /// Side quests a campaign quest of our race needs finished first (two levels deep).
    campaign_prereqs: std::collections::HashSet<u32>,
    /// Quests to pick up anywhere in the world (`world_offer`).
    pickups: Vec<Pickup>,
    /// Spawn spots without a path from where we tried: (NPC, spot, from where).
    bad_spots: Vec<(u32, Position, Judged)>,
    /// Teleporter and portal hops that did nothing, and when.
    bad_hops: Vec<(u32, Hop, Instant)>,
    /// Quests that reset on a relog (`QuestScript::resets_on_relog`): hops that failed while we
    /// were outside every instance, and when we last relogged for each.
    lost_instance: HashMap<u32, u32>,
    relogged: HashMap<u32, Instant>,
    /// A relog to ask for (`take_relog`).
    relog: Option<u32>,
    /// Quests one of which opens the way to the player leading us (`locked_by`): while set,
    /// `next_task` works only towards them (`unlock_task`).
    unlock: Vec<u32>,
    /// On the group leader's map without a way to them: our own quests stay on this map
    /// (`set_stay`; 2026-11-29: 576 teleported off for a quest and back to the leader 109 times).
    stay: Option<u32>,
    /// Quests set aside only because of `stay`, and until when: back once it is off, unless
    /// something else shelved them for longer meanwhile.
    stay_shelved: Vec<(u32, Instant)>,
    /// Quest → (NPC whose talk last advanced it, talks in a row that did). Survives the var
    /// change, unlike `Attempts`.
    talk_streaks: HashMap<u32, (u32, u32)>,
    /// (quest, map) → until when: we were on the map and the server's SM_NEARBY_QUESTS left the
    /// quest out although our data says we could start it there: `world_offer` doesn't send us back.
    not_offered: HashMap<(u32, u32), Instant>,
    /// Map and time of the last `note_offers` pass.
    offers_checked: Option<(u32, Instant)>,
    /// The craft we practise (`--craft`): collect items it can make are crafted.
    craft: Option<u16>,
    /// The work order to take or go on with (set by the bot while at the craft's master, see
    /// `bot/crafting.rs`): it comes before every other quest.
    work_order: Option<u32>,
    /// A started work order with nothing left to do (materials used up by failed crafts).
    stuck_order: Option<u32>,
    /// Our group (`set_party`): group quests and group instances wait for a party.
    party: Party,
    /// Whether enough of it is near (`set_company`).
    company: Company,
    /// Instances the server refused us at the door (cooldown, level, no party): map → until when
    /// routes leave them out.
    refused_instances: HashMap<u32, Instant>,
    /// How fast the bot fights and walks (`set_pace`), for `fastest`.
    pace: Option<PaceView>,
    /// Measured quest times (`set_ledger`: the process-wide one).
    ledger: SharedLedger,
    /// `fastest`: what we chose.
    choice: Option<Choice>,
    /// What we had chosen when `stay` took it from us: on with it afterwards.
    paused: Option<Choice>,
    /// Quest → trips for it that came to nothing (`DROPPED_FOR`).
    dropped: HashMap<u32, u32>,
    /// NPC → times we found no path to them (`npc_useless`): each time counts for longer.
    unreached_times: HashMap<u32, u32>,
    /// Quests that have to come before a mission or a quest that fits our level, and the (level, quests
    /// completed) that was worked out for (`note_needed`).
    needed: HashSet<u32>,
    needed_for: (u8, usize),
    /// Quests that must never be given up for room, and what that was worked out for (`note_kept`).
    kept: HashSet<u32>,
    kept_for: (u8, usize),
    /// `log_summary` was told.
    log_told: bool,
    /// Repeatable quests worth doing (`repeats`).
    repeats: HashSet<u32>,
    /// Quest → the NPC we talk to for it, the states talks ended in, and how often one came again.
    talk_rounds: HashMap<u32, (u32, HashSet<(u64, u64)>, u32)>,
    /// Quests given up since `take_given_up`.
    given_up: Vec<u32>,
    /// Quest → its state when "nothing left to try" was last logged.
    aside_logged: HashMap<u32, u64>,
    /// Our race's open maps with hunting spots for a level.
    hunting_maps: Option<(u8, Vec<u32>)>,
    /// `fastest`: the hunting spots of (map, level, in a group).
    grind_spots: Option<((u32, u8, bool), Vec<GrindSpot>)>,
    /// Hunting spots that didn't work, and when.
    bad_grind: Vec<(Position, Instant)>,
    /// Hunting spots that kept killing us, left alone for `SHELVE_LONG`, and the deaths at hunting spots.
    deadly_grind: Vec<(Position, Instant)>,
    grind_deaths: Vec<(Position, Instant)>,
    /// `hold_for_group`: quest → that many members near us aren't enough for its way, since when (not before
    /// `GROUP_HOLD_MIN`, however many come by), and until when it is held (another reason may hold it longer).
    group_holds: HashMap<u32, (usize, Instant, Instant)>,
    /// Spots no way leads to (`set_no_ways`: the process-wide ones), and those of our race as of `sync_no_ways`.
    no_ways: SharedNoWays,
    lost_spots: Vec<(u32, Position)>,
    /// Quests not worth starting for them, and those left out as we stand: these, and started ones that can't go on.
    dead_ends: HashSet<u32>,
    closed: HashSet<u32>,
    /// Quests → when a walk to their monsters or objects last found no way (`failed`, "unreachable").
    no_way: HashMap<u32, Instant>,
    /// Quests shelved because we found no way to their NPCs, or none that is safe enough → our level then
    /// and how often. Until the next level, or until the quest moves on, such a mission doesn't go first
    /// (2026-12-25: 24023's NPC 204408, out of reach, 286 times first in 3 h), and after
    /// `GEAR_GIVE_UPS` it is no gear quest for `gear_task` either.
    out_of_reach: HashMap<u32, (u8, u32)>,
    /// Our level as of the last `pick_task`.
    level: u8,
    /// The hunting task `fastest_task` last gave out.
    last_grind: Option<Task>,
    /// Our gear is behind our level (`set_under_geared`): gear quests go first (`gear_task`).
    under_geared: bool,
    /// Reward items better than what we wear (`set_gear_upgrades`).
    gear_upgrades: HashSet<u32>,
    /// Campaign and dark blue quests of our race that give gear and that the bot can do.
    gear_quests: Vec<u32>,
    /// Those and every quest that may have to come before them, as far as the bot can do them.
    gear_ways: HashSet<u32>,
    /// `gear_task`'s last answer: whether there was one, the quest, and every quest it could
    /// have worked on (`quest_to_drop` keeps those).
    gear_ready: bool,
    gear_choice: Option<u32>,
    gear_steps: Vec<u32>,
    /// Quest → times we gave it up at `gear_level` (`GEAR_GIVE_UPS`).
    give_ups: HashMap<u32, u32>,
    gear_level: u8,
    /// Quest → when we died on it (`died_on`).
    deaths: HashMap<u32, Vec<Instant>>,
    /// The quest whose monster we are waiting for where it spawns, and since when (`note_rare`).
    rare: Option<(u32, Instant)>,
    /// Map → the level a quarter of its aggressive monsters are below (`map_levels`).
    map_levels: HashMap<u32, u8>,
    /// Since when we have been leaving a map far above our level (`leave_task`).
    leaving: Option<Instant>,
}

/// A quest the server didn't offer on its map isn't fetched from other maps for this long.
const NOT_OFFERED_FOR: Duration = Duration::from_secs(30 * 60);
/// The same for a quest that hangs on an earlier quest's reward choice: that won't change
/// (1762/1763 after 1761's reward 0 or 1; TODO 34.35).
const NOT_OFFERED_REWARD_FOR: Duration = Duration::from_secs(12 * 3600);
/// How often the server's offer list is compared with the pickups of this map.
const OFFERS_EVERY: Duration = Duration::from_secs(5);

/// An NPC the handler names without any var check (so the bot can't tell its step) is skipped
/// after advancing the quest this many talks in a row: handlers like 1131's `case SETPRO1:
/// setQuestVarById(0, var + 1)` step the var on every talk, and talking again would only count
/// it past 63 (the server warns and the 6-bit var spills into the next one).
const TALK_STREAK_MAX: u32 = 3;

/// An unreachable spawn spot is skipped for this long (another spot of the NPC is tried).
const BAD_SPOT_FOR: Duration = Duration::from_secs(20 * 60);
/// … as long as we are this near to where we found no path to it (metres).
const JUDGED_NEAR: f32 = 150.0;
/// An NPC given up on this soon after its last spot was found out of reach: that is why.
const JUST_NOW: Duration = Duration::from_secs(2);
/// A quest's monster with this many spawn spots on the map or fewer is waited for where it stands …
const RARE_SPOTS: usize = 2;
/// … once we are this near to one of them (metres) …
const RARE_NEAR: f32 = 60.0;
/// … for this long: most respawn within 295 s.
const RARE_WAIT: Duration = Duration::from_secs(6 * 60);
/// A map where three quarters of the aggressive monsters are more than this many levels above us
/// is no place to be alone without a quest (`leave_task`).
const FAR_ABOVE: u8 = 5;
/// A map needs this many aggressive spawns for its levels to say anything (cities have a few).
const MAP_SPAWNS: usize = 100;
/// Leaving such a map is tried this long, then not again for `LEAVE_AGAIN` (a quest may lead back
/// there: no going to and fro).
const LEAVE_FOR: Duration = Duration::from_secs(10 * 60);
const LEAVE_AGAIN: Duration = Duration::from_secs(60 * 60);
/// A teleporter or portal hop that did nothing is left out of routes for this long.
const BAD_HOP_FOR: Duration = Duration::from_secs(20 * 60);
/// Failed hops of a quest that resets on a relog before we relog for it, and how often at most.
const LOST_INSTANCE_HOPS: u32 = 2;
const RELOG_EVERY: Duration = Duration::from_secs(30 * 60);

impl Brain {
    pub fn new(data: Arc<GameData>, focus: QuestFocus, race: Race, class_id: u32) -> Self {
        let race = if race == Race::Asmodian { QuestRace::Asmodians } else { QuestRace::Elyos };
        let edges = travel_edges(&data, race);
        let flights = Arc::new(flights(&data, race));
        let campaign_prereqs = campaign_prereqs(&data, race);
        let pickups = pickups(&data, race);
        let (gear_quests, gear_ways) = gear_quests(&data, race);
        let map_levels = map_levels(&data);
        let repeats = repeats(&data, race);
        Self {
            rare: None,
            map_levels,
            leaving: None,
            data,
            focus,
            race,
            class_name: class_name(class_id),
            reward_group: class_reward_group(class_id),
            shelved: HashMap::new(),
            holds: HashMap::new(),
            level_holds: HashMap::new(),
            log_full_at: None,
            failures: HashMap::new(),
            attempts: HashMap::new(),
            edges,
            flights,
            campaign_prereqs,
            pickups,
            talk_streaks: HashMap::new(),
            bad_spots: Vec::new(),
            bad_hops: Vec::new(),
            lost_instance: HashMap::new(),
            relogged: HashMap::new(),
            relog: None,
            not_offered: HashMap::new(),
            offers_checked: None,
            craft: None,
            work_order: None,
            unlock: Vec::new(),
            stay: None,
            stay_shelved: Vec::new(),
            stuck_order: None,
            party: Party::default(),
            company: Company::default(),
            refused_instances: HashMap::new(),
            pace: None,
            ledger: SharedLedger::default(),
            choice: None,
            paused: None,
            dropped: HashMap::new(),
            unreached_times: HashMap::new(),
            needed: HashSet::new(),
            needed_for: (0, usize::MAX),
            kept: HashSet::new(),
            kept_for: (0, usize::MAX),
            log_told: false,
            repeats,
            talk_rounds: HashMap::new(),
            given_up: Vec::new(),
            aside_logged: HashMap::new(),
            hunting_maps: None,
            grind_spots: None,
            bad_grind: Vec::new(),
            deadly_grind: Vec::new(),
            grind_deaths: Vec::new(),
            group_holds: HashMap::new(),
            out_of_reach: HashMap::new(),
            no_way: HashMap::new(),
            no_ways: SharedNoWays::default(),
            lost_spots: Vec::new(),
            dead_ends: HashSet::new(),
            closed: HashSet::new(),
            level: 0,
            last_grind: None,
            under_geared: false,
            gear_upgrades: HashSet::new(),
            gear_quests,
            gear_ways,
            gear_ready: false,
            gear_choice: None,
            gear_steps: Vec::new(),
            give_ups: HashMap::new(),
            gear_level: 0,
            deaths: HashMap::new(),
        }
    }

    /// Whether what we wear is behind our level: while on, campaign and dark blue quests that
    /// give better gear (`set_gear_upgrades`) and the quests before them go ahead of everything
    /// but Ascension, however far we outleveled them.
    pub fn set_under_geared(&mut self, on: bool) {
        if on != self.under_geared {
            info!(on, "under-geared: gear quests first");
            self.under_geared = on;
            if !on {
                self.gear_ready = false;
                self.gear_choice = None;
                self.gear_steps.clear();
            }
        }
    }

    /// The gear our class could still get from campaign and dark blue quests at our level: what
    /// the bot weighs against what it wears for `set_gear_upgrades`.
    pub fn gear_reward_items(&self, world: &World) -> Vec<u32> {
        let level = world.stats.level.min(255) as u8;
        let mut items: Vec<u32> = self
            .gear_quests
            .iter()
            .filter_map(|q| self.data.quests.get(*q))
            .filter(|t| self.wanted(t) && level_ok(t, level) && !world.is_completed(t.id))
            .flat_map(|t| t.reward_item_ids(self.reward_group))
            .filter(|i| is_gear(&self.data, *i))
            .collect();
        items.sort_unstable();
        items.dedup();
        items
    }

    /// Of `gear_reward_items`, the ones worth wearing over what we have.
    pub fn set_gear_upgrades(&mut self, items: HashSet<u32>) {
        self.gear_upgrades = items;
    }

    /// Whether a gear quest could be worked on at the last `next_task` (always `false` unless
    /// under-geared): other ways to gear (shops, drops) wait until it can't.
    pub fn gear_quest_ready(&self) -> bool {
        self.gear_ready
    }

    /// The items the quest's reward index picks from for our class.
    pub fn reward_list(&self, quest: u32) -> &[u32] {
        self.data.quests.get(quest).map(|t| t.reward_list(self.reward_group)).unwrap_or_default()
    }

    /// The bot's measured pace, before `next_task`.
    pub fn set_pace(&mut self, pace: PaceView) {
        self.pace = Some(pace);
    }

    pub fn set_ledger(&mut self, ledger: SharedLedger) {
        self.ledger = ledger;
    }

    pub fn set_no_ways(&mut self, no_ways: SharedNoWays) {
        self.no_ways = no_ways;
    }

    /// The group we are in now (the bot keeps this current).
    pub fn set_party(&mut self, party: Party) {
        self.party = party;
    }

    /// Whether enough of our group is with us (the bot keeps this current).
    pub fn set_company(&mut self, company: Company) {
        if company != self.company {
            debug!(?company, "who of the party is with us");
            self.company = company;
        }
    }

    pub fn party(&self) -> Party {
        self.party
    }

    fn elyos(&self) -> bool {
        self.race != QuestRace::Asmodians
    }

    /// Whether we could enter this instance now as far as our data goes: level in its range,
    /// entries left (or their reset passed), and not refused at the door lately.
    pub fn instance_open(&self, world: &World, map: u32) -> bool {
        self.data.travel.instance_level_ok(map, self.elyos(), world.stats.level.min(255) as u8) && !self.instance_refused(map) && self.entry_blocked(world, map).is_none()
    }

    /// How long the instance's door stays shut for us because every entry until the reset is
    /// used (SM_INSTANCE_INFO). Not while we are inside or a member of our group is: coming
    /// back into the group's own instance is no entry (`PortalService.port`).
    pub fn entry_blocked(&self, world: &World, map: u32) -> Option<Duration> {
        let cooltime = self.data.travel.instance_cooltime(map)?;
        if world.world_id == map || world.group.as_ref().is_some_and(|g| g.members.values().any(|m| m.online && m.info.map_id == map)) {
            return None;
        }
        world.my_entry_blocked(cooltime)
    }

    fn instance_refused(&self, map: u32) -> bool {
        self.refused_instances.get(&map).is_some_and(|until| Instant::now() < *until)
    }

    /// The server turned us away at an instance's door: routes leave it out for `d`.
    pub fn refuse_instance(&mut self, map: u32, d: Duration) {
        self.refused_instances.insert(map, Instant::now() + d);
    }

    /// The reasons for refusals may be gone (the leader we follow went somewhere else).
    pub fn forget_refused_instances(&mut self) {
        self.refused_instances.clear();
    }

    /// A quest that waits for a party: alliance quests always; quests in a group instance until
    /// we are in a party (`Party::ready`) whose instance we may enter; `[Group]` quests of the
    /// open world until we are in a party, when bots form parties at all (`--instances`; without
    /// it they are played like any other quest).
    fn lacks_party(&self, world: &World, quest: u32) -> bool {
        let Some(need) = self.data.group_need(quest) else { return false };
        match need.instance {
            _ if need.alliance => need.instance.is_some() || self.party.enabled,
            Some(map) => !self.party.ready() || !self.instance_open(world, map),
            None if need.group_tag => self.party.enabled && !self.party.ready(),
            // elites to kill: a pair is enough (`pulls`), and far below our level they are easy
            None => need.elite_level.is_some_and(|l| {
                let level = world.stats.level.min(255) as u8;
                self.party.enabled && !self.party.player_led && self.party.size < 2 && l.saturating_add(EASY_BELOW) > level
            }),
        }
    }

    /// A quest that waits for a party (`lacks_party`), or for the party to be with us.
    pub fn held(&self, world: &World, quest: u32) -> bool {
        self.lacks_party(world, quest) || self.lacks_company(world, quest)
    }

    /// `[Group]` quests of the open world take enough members near, not just in the party (2026-12-28: up
    /// to 98 deaths of a run at them with the others far away, 600 alone at 1193). Those in an instance
    /// gather at its door (`Bot::rally`), but nobody sets out for one alone. A finished quest is handed in
    /// alone.
    fn lacks_company(&self, world: &World, quest: u32) -> bool {
        let Some(need) = self.data.group_need(quest) else { return false };
        if !self.party.enabled || self.party.player_led || world.quest(quest).is_some_and(|q| q.status == quest_status::REWARD) {
            return false;
        }
        match need.instance {
            Some(map) => self.company == Company::OnOwn && world.world_id != map,
            None => need.group_tag && self.company != Company::Near,
        }
    }

    /// The quest we want a party for: a held group quest (`held`) that only lacks the party — one
    /// in progress first (instance quests before open-world ones), then one offered on this map
    /// that fits our level. With the instance it happens in, if any.
    pub fn party_quest(&self, world: &World) -> Option<(u32, Option<u32>)> {
        if !self.party.enabled || self.party.ready() {
            return None;
        }
        let level = world.stats.level.min(255) as u8;
        let lacks_party = |quest: u32| -> Option<Option<u32>> {
            let need = self.data.group_need(quest).filter(|n| !n.alliance)?;
            let t = self.data.quests.get(quest).filter(|t| self.wanted(t))?;
            let fit = level >= t.min_level && level - t.min_level <= LEVEL_FIT && need.instance.is_none_or(|m| self.instance_open(world, m));
            (fit && !self.shelved(quest) && self.held(world, quest)).then_some(need.instance)
        };
        let active = world
            .quests
            .values()
            .filter(|q| matches!(q.status, quest_status::START | quest_status::REWARD))
            .filter_map(|q| lacks_party(q.quest_id).map(|i| (i.is_none(), q.quest_id, i)))
            .min();
        let offered = || {
            world
                .nearby_quests
                .iter()
                .filter(|(id, available)| *available && !self.is_done(world, *id) && world.quest(*id).is_none_or(|q| q.status == quest_status::NONE || q.status == quest_status::LOCKED))
                .filter_map(|(id, _)| lacks_party(*id).map(|i| (i.is_none(), *id, i)))
                .min()
        };
        active.or_else(offered).map(|(_, quest, instance)| (quest, instance))
    }

    /// The group instances of our level we could go to, nearest first (map, hops), whether or not
    /// we have a party yet (`--instance-first`).
    pub fn instances_in_reach(&self, world: &World) -> Vec<(u32, u32)> {
        let mut out: Vec<(u32, u32)> = self
            .data
            .travel
            .maps
            .keys()
            .copied()
            .filter(|m| self.data.travel.group_instance(*m) && self.instance_open(world, *m))
            .filter_map(|m| self.search(world, &[m], Entry::AnyParty, false).map(|w| (m, w.hops)))
            .collect();
        out.sort_by_key(|(m, hops)| (*hops, *m));
        out
    }

    /// The way out of an instance: its portal to a map that is none.
    pub fn exit_of(&self, map: u32) -> Option<(u32, Hop)> {
        self.edges.get(&map).into_iter().flatten().find(|e| e.instance.is_none() && !self.hop_refused(e.npc, e.hop)).map(|e| (e.npc, e.hop))
    }

    /// The hops from this map that do the same as `hop` from `npc`: open to us, to the same map,
    /// no dearer; the nearest first, one for each NPC, that one among them. Routes know no
    /// distances, so the bot picks the one it can walk to (`Bot::way_in_reach`). None into
    /// instances: a party gathers at one door.
    pub fn same_ways(&self, world: &World, npc: u32, hop: Hop) -> Vec<((u32, Hop), Position)> {
        let edges = self.edges.get(&world.world_id).map(Vec::as_slice).unwrap_or_default();
        let Some(way) = edges.iter().find(|e| e.npc == npc && e.hop == hop && e.instance.is_none()) else { return Vec::new() };
        let level = world.stats.level.min(255) as u8;
        let mut out: Vec<((u32, Hop), Position)> = edges
            .iter()
            .filter(|e| e.to_map == way.to_map && e.instance.is_none() && e.price <= way.price)
            .filter(|e| level >= e.min_level && quest_open(world, &e.quest_reqs) && !self.hop_refused(e.npc, e.hop))
            .filter_map(|e| Some(((e.npc, e.hop), self.locate(world, e.npc)?.position()?)))
            .collect();
        out.sort_by(|a, b| a.1.distance(&world.position).total_cmp(&b.1.distance(&world.position)).then((a.0 != (npc, hop)).cmp(&(b.0 != (npc, hop)))));
        out.dedup_by_key(|w| w.0 .0);
        out
    }

    /// The map a hop from `npc` leads to.
    pub fn hop_map(&self, npc: u32, hop: Hop) -> Option<u32> {
        self.edges.values().flatten().find(|e| e.npc == npc && e.hop == hop).map(|e| e.to_map)
    }

    /// Holds a quest back for `d` without counting it as a failure (a party run given up).
    pub fn hold(&mut self, quest: u32, why: &str, d: Duration) {
        self.shelve_for(quest, why, d, false);
        let until = Instant::now() + d;
        let e = self.holds.entry(quest).or_insert(until);
        *e = (*e).max(until);
    }

    /// Ends a `hold`: its reason may be gone.
    pub fn end_hold(&mut self, quest: u32) {
        if self.holds.remove(&quest).is_some() {
            self.shelved.remove(&quest);
        }
    }

    /// Holds a quest back until we have levelled up since `level`, or, when our gear was behind it,
    /// until it no longer is: too hard for us as we are. Ends no other way (progress, a retry of
    /// given-up quests, the end of a stay). Returns whether our gear was behind it, for
    /// `resume_level_hold`.
    pub fn hold_until_level(&mut self, quest: u32, why: &str, level: u8) -> bool {
        debug!(quest, name = self.name(quest), why, level, "holding quest until the next level");
        self.level_holds.insert(quest, (level, self.under_geared));
        self.failures.remove(&quest);
        self.under_geared
    }

    /// The same hold in a new session. (Ends as before: with the next level, or at once when the
    /// gear was `weak` and no longer is.)
    pub fn resume_level_hold(&mut self, quest: u32, level: u8, weak: bool) {
        self.level_holds.insert(quest, (level, weak));
    }

    /// Ends the `hold_until_level`s we have grown out of.
    fn release_level_holds(&mut self, level: u8) {
        self.level = level;
        self.out_of_reach.retain(|_, (at, _)| level <= *at);
        let under_geared = self.under_geared;
        let over: Vec<u32> = self.level_holds.iter().filter(|(_, (at, weak))| level > *at || (*weak && !under_geared)).map(|(q, _)| *q).collect();
        for quest in over {
            info!(quest, name = self.name(quest), level, "stronger than when the quest was held: trying it again");
            self.level_holds.remove(&quest);
        }
    }

    /// Held back for a time or until the next level (not just shelved: that is also what a shut
    /// door in its instance does to a quest).
    fn on_hold(&self, quest: u32) -> bool {
        self.level_holds.contains_key(&quest) || self.holds.get(&quest).is_some_and(|until| Instant::now() < *until)
    }

    /// Our solo quests under way with an NPC on this map: what brings us into this solo instance.
    pub fn solo_quests_here(&self, world: &World) -> Vec<u32> {
        if !self.data.travel.solo_instance(world.world_id) {
            return Vec::new();
        }
        let here = |n: &u32| self.data.quests.spots(*n, world.world_id).next().is_some();
        let mut out: Vec<u32> = world
            .quests
            .values()
            .filter(|q| q.status == quest_status::START && self.data.solo(q.quest_id))
            .filter_map(|q| self.data.quests.get(q.quest_id))
            .filter(|t| {
                let s = &t.script;
                s.talk_npcs.iter().chain(&s.kill_npcs).chain(&s.end_npcs).chain(t.kills.iter().flat_map(|k| &k.npc_ids)).any(here)
            })
            .map(|t| t.id)
            .collect();
        out.sort_unstable();
        out
    }

    /// Every quest of ours that brings us into this solo instance is on hold: nothing in here (its
    /// doors, its keys, its bosses) is worth going on with.
    pub fn given_up_here(&self, world: &World) -> bool {
        let quests = self.solo_quests_here(world);
        !quests.is_empty() && quests.iter().all(|q| self.on_hold(*q))
    }

    /// Our quests in progress that happen in this instance.
    pub fn quests_in_instance(&self, world: &World, map: u32) -> Vec<u32> {
        world.quests.keys().copied().filter(|q| self.data.group_need(*q).is_some_and(|n| n.instance == Some(map))).collect()
    }

    pub fn set_craft(&mut self, craft: Option<u16>) {
        self.craft = craft;
    }

    /// `locked_by`'s quests while the way to the player leading us is shut (empty: none).
    /// Keeps our own quests on map `map` (none: anywhere).
    pub fn set_stay(&mut self, map: Option<u32>) {
        if map != self.stay {
            if let Some(map) = map {
                info!(map, "can't reach the leader: own quests on this map only");
            }
            self.stay = map;
            // what had no way only for the stay has one again (TODO 34.18)
            if map.is_none() {
                for (quest, until) in std::mem::take(&mut self.stay_shelved) {
                    if self.shelved.get(&quest) == Some(&until) {
                        self.shelved.remove(&quest);
                    }
                }
            }
        }
    }

    pub fn set_unlock(&mut self, opens: Vec<u32>) {
        if opens != self.unlock {
            if !opens.is_empty() {
                info!(quests = ?opens, chain = ?self.unlock_chain(&opens), "working towards the quest that opens the way to the leader");
            }
            self.unlock = opens;
        }
    }

    /// `opens` (quests one of which opens a way, `locked_by`) and the quests before them, as far
    /// back as their `requires` go (the Abyss gates: 2945 → 2946 → 2947 → 2042).
    fn unlock_chain(&self, opens: &[u32]) -> Vec<u32> {
        let mut chain: Vec<u32> = Vec::new();
        let mut frontier: Vec<u32> = opens.to_vec();
        for _ in 0..UNLOCK_DEPTH {
            let mut next = Vec::new();
            for id in frontier.drain(..) {
                if chain.contains(&id) {
                    continue;
                }
                chain.push(id);
                next.extend(self.data.quests.get(id).into_iter().flat_map(|t| t.requires.iter().copied()));
            }
            frontier = next;
        }
        chain
    }

    /// The next step towards a way only a quest opens (`set_unlock`): one of those quests or one
    /// before it (`unlock_chain`) that is under way, or else one to pick up, however far we
    /// outleveled it. `None` when none of them can move now.
    pub fn unlock_task(&mut self, world: &World, opens: &[u32]) -> Option<Task> {
        let chain = self.unlock_chain(opens);
        let mut active: Vec<QuestEntry> = world
            .quests
            .values()
            .filter(|q| chain.contains(&q.quest_id) && matches!(q.status, quest_status::START | quest_status::REWARD))
            .filter(|q| !self.shelved(q.quest_id) && !self.held(world, q.quest_id))
            .copied()
            .collect();
        active.sort_by_key(|q| (q.status != quest_status::REWARD, q.quest_id));
        if let Some(task) = self.first_active(world, active.into_iter()) {
            return Some(task);
        }
        self.pick_up(world, |_| false, |t| chain.contains(&t.id) && !world.is_completed(t.id))
    }

    pub fn set_work_order(&mut self, quest: Option<u32>) {
        self.work_order = quest;
    }

    pub fn work_order(&self) -> Option<u32> {
        self.work_order
    }

    /// A started work order that can't be finished, once.
    pub fn take_stuck_order(&mut self) -> Option<u32> {
        self.stuck_order.take()
    }

    /// A started quest that comes before everything else (`comes_first`), of those `which` picks,
    /// with something to do.
    fn first_comer_task(&mut self, world: &World, which: impl Fn(u32) -> bool) -> Option<Task> {
        let mut firsts: Vec<QuestEntry> = world
            .quests
            .values()
            .filter(|q| comes_first(q.quest_id) && which(q.quest_id) && matches!(q.status, quest_status::START | quest_status::REWARD))
            .filter(|q| !self.shelved(q.quest_id) && !self.held(world, q.quest_id))
            .copied()
            .collect();
        firsts.sort_by_key(|q| (rank(q.quest_id), q.status != quest_status::REWARD, q.quest_id));
        self.first_active(world, firsts.into_iter())
    }

    /// The work order's next step: take it from its master, else go on with it. A shelved order
    /// (its master or tool out of reach, nothing left to try) is given up like a stuck one:
    /// without that the order came back on every step, 115 times in one run (bot 526, 2026-11-15).
    fn work_order_task(&mut self, world: &World) -> Option<Task> {
        let quest = self.work_order?;
        if self.shelved(quest) {
            self.stuck_order = Some(quest);
            self.work_order = None;
            return None;
        }
        match world.quest(quest).copied().filter(|q| matches!(q.status, quest_status::START | quest_status::REWARD)) {
            Some(q) => {
                // items still to craft: only the craft or its components' errands will do (the
                // general quest logic would go on to use the order's materials or try a hand-in)
                let data = self.data.clone();
                let missing = data.quests.get(quest).and_then(|t| t.collect.iter().find(|&&(item, n)| world.item_count(item) < n as u64).copied());
                let task = match missing {
                    Some((item, n)) if q.status == quest_status::START => self.craft_task(world, quest, item, n as u64 - world.item_count(item), 0),
                    _ => self.active_task(world, &q),
                };
                if task.is_none() {
                    self.stuck_order = Some(quest);
                    self.work_order = None;
                }
                task
            }
            None => {
                let data = self.data.clone();
                let order = data.recipes.work_orders.get(&quest)?;
                let npc = self.nearest_npc(world, &[&order.start_npcs], &[])?;
                Some(Task::Talk { quest, npc, accept: true })
            }
        }
    }

    /// The recipe of our craft that makes `item` and that we can use now: our race's, at our
    /// skill level or below, known (or learned by itself at its level), nothing rare.
    pub fn recipe_for(&self, world: &World, item: u32) -> Option<&aion_data::Recipe> {
        let craft = self.craft?;
        let level = world.skill_levels.get(&craft).copied()?;
        self.data
            .recipes
            .making(item)
            .filter(|r| r.skill == craft && r.for_race(self.race) && r.skillpoint <= level && !r.limited && r.dp == 0)
            .filter(|r| (r.autolearn || world.recipes.contains(&r.id)) && r.components.first().is_some_and(|c| !c.is_empty()))
            .min_by_key(|r| (!world.recipes.contains(&r.id), r.skillpoint, r.id))
    }

    /// How to get `missing` more of `item` by crafting: the craft itself when the components are
    /// all here, else the first missing component's errand (bought, gathered, or crafted in turn).
    /// `None`: not something our craft makes, or a component has no source we can use.
    fn craft_task(&self, world: &World, quest: u32, item: u32, missing: u64, depth: u8) -> Option<Task> {
        let data = self.data.clone();
        let recipe = self.recipe_for(world, item)?;
        let crafts = missing.div_ceil(recipe.quantity as u64);
        for &(component, per_craft) in &recipe.components[0] {
            let need = per_craft as u64 * crafts;
            let have = world.item_count(component);
            if have >= need {
                continue;
            }
            let lack = need - have;
            let sellers: Vec<u32> = data.quests.sold_by.get(&component).into_iter().flatten().copied().filter(|n| serves(&data, *n, self.race)).collect();
            if !sellers.is_empty() {
                let price = data.items.get(component).map_or(0, |t| t.price);
                if price.saturating_mul(lack) / 2 > world.item_count(KINAH) || self.nearest_npc(world, &[&sellers], &[]).is_none() {
                    return None;
                }
                return Some(Task::Buy { quest, item: component, count: lack, npcs: sellers });
            }
            let mut nodes = data.quests.gather_sources.get(&component).cloned().unwrap_or_default();
            nodes.retain(|&g| self.can_gather(world, g));
            if !nodes.is_empty() {
                return self.located(world, &nodes).then(|| collect_task(&data.quests, quest, nodes, true));
            }
            if depth == 0 {
                return self.craft_task(world, quest, component, lack, 1);
            }
            return None;
        }
        Some(Task::Craft { quest, recipe: recipe.id })
    }

    /// Compares the server's list of quests startable on this map with the pickups that start
    /// here and that our data says we may start: the ones missing have some condition we don't
    /// model (or no starter spawned), so we stop coming here for them (`not_offered`).
    fn note_offers(&mut self, world: &World) {
        let map = world.world_id;
        if world.nearby_quests_map != Some(map) {
            return;
        }
        let now = Instant::now();
        if self.offers_checked.is_some_and(|(m, at)| m == map && now.duration_since(at) < OFFERS_EVERY) {
            return;
        }
        self.offers_checked = Some((map, now));
        self.not_offered.retain(|_, until| now < *until);
        let level = world.stats.level.min(255) as u8;
        for p in &self.pickups {
            if !p.starters.iter().any(|(_, m)| *m == map) || p.min_level > level || (p.max_level != 0 && level > p.max_level) {
                continue;
            }
            let id = p.quest;
            if self.is_done(world, id) || world.quest(id).is_some_and(|q| q.status != quest_status::NONE && q.status != quest_status::LOCKED) {
                continue;
            }
            if world.nearby_quests.iter().any(|(q, _)| *q == id) || self.not_offered.contains_key(&(id, map)) {
                continue;
            }
            if let Some(t) = self.data.quests.get(id).filter(|t| startable(&self.data, world, t)) {
                debug!(quest = id, name = self.name(id), map, "the server doesn't offer this quest here: not coming back for it");
                let d = if t.reward_dependent() { NOT_OFFERED_REWARD_FOR } else { NOT_OFFERED_FOR };
                self.not_offered.insert((id, map), now + d);
            }
        }
    }

    /// The character's class changed (Ascension): class-only quests and reward groups follow.
    pub fn set_class(&mut self, class_id: u32) {
        self.class_name = class_name(class_id);
        self.reward_group = class_reward_group(class_id);
    }

    pub fn data(&self) -> &GameData {
        &self.data
    }

    pub fn name(&self, quest: u32) -> &str {
        self.data.quests.get(quest).map(|t| t.name.as_str()).unwrap_or("?")
    }

    /// Rewards to choose from for this character.
    /// Monsters the quest wants killed or looted.
    pub fn quest_monsters(&self, quest: u32) -> Vec<u32> {
        let Some(t) = self.data.quests.get(quest) else { return Vec::new() };
        t.kills.iter().flat_map(|k| k.npc_ids.iter().copied()).chain(t.drops.iter().map(|d| d.npc)).chain(t.script.kill_npcs.iter().copied()).collect()
    }

    /// We hold all the items the quest wants brought.
    pub fn collect_done(&self, world: &World, quest: u32) -> bool {
        self.data.quests.get(quest).is_some_and(|t| !t.collect.is_empty() && t.collect.iter().all(|&(item, n)| world.item_count(item) >= n as u64))
    }

    /// The quest's class choice buttons (Ascension).
    pub fn class_buttons(&self, quest: u32) -> Vec<(u16, String)> {
        self.data.quests.get(quest).map(|t| t.script.class_buttons.clone()).unwrap_or_default()
    }

    /// SETPRO buttons of `npc` the quest handler acts on, with the quest vars it acts at.
    pub fn buttons(&self, quest: u32, npc: u32) -> Vec<(u16, Vec<u8>)> {
        let Some(t) = self.data.quests.get(quest) else { return Vec::new() };
        t.script.button_vars.iter().filter(|(n, _, _)| *n == npc).map(|(_, b, v)| (*b, v.clone())).collect()
    }

    /// Every button the quest handler acts on for `npc`, at any var.
    pub fn npc_actions(&self, quest: u32, npc: u32) -> Vec<u16> {
        let Some(t) = self.data.quests.get(quest) else { return Vec::new() };
        t.script.npc_actions.iter().filter(|(n, _)| *n == npc).map(|(_, a)| *a).collect()
    }

    /// The quest is at a step whose items drop from monsters (`quest_drop collecting_step`) and we
    /// don't hold them yet: its buttons for this step are for after the looting.
    pub fn step_items_missing(&self, world: &World, quest: u32) -> bool {
        let (Some(t), Some(q)) = (self.data.quests.get(quest), world.quest(quest)) else { return false };
        let var0 = q.var(0);
        t.collect.iter().any(|&(item, n)| world.item_count(item) < n as u64 && t.drops.iter().any(|d| d.item == item && d.step == Some(var0)))
    }

    /// We may gather `template`: our level of its gathering skill is at least what it needs
    /// (unknown templates: yes), and we hold the item it can't be gathered without
    /// (`QuestData::gather_items`: 28819's ore wants an Essencetapper, 169405200).
    pub fn can_gather(&self, world: &World, template: u32) -> bool {
        self.skilled_for(world, template) && self.data.quests.gather_items.get(&template).is_none_or(|&(item, n)| world.item_count(item) >= n as u64)
    }

    fn skilled_for(&self, world: &World, template: u32) -> bool {
        self.data.quests.gather_skill.get(&template).is_none_or(|&(skill, level)| world.skill_levels.get(&skill).copied().unwrap_or(0) >= level)
    }

    /// An item of the quest still to bring is only gathered (no quest drop, no shop), from
    /// gatherables all beyond our gathering skill, or that need an item we don't hold and that the
    /// quest itself doesn't give.
    /// Or a step wants something from a shop (`QuestTemplate::step_buys`) that is more than a quarter of our kinah.
    fn gathering_beyond_us(&self, world: &World, t: &QuestTemplate) -> bool {
        let q = &self.data.quests;
        let dear = |item: u32| world.item_count(item) == 0 && self.price_of(item).saturating_mul(4) > world.item_count(KINAH);
        if t.step_buys.iter().any(|&(item, _)| q.sold_by.contains_key(&item) && dear(item)) {
            return true;
        }
        let given = |item: u32| {
            t.work_items.contains(&item) || t.drops.iter().any(|d| d.item == item) || t.script.item_buttons.iter().any(|&(_, _, i, _)| i == item)
        };
        let possible = |g: u32| self.can_gather(world, g) || (self.skilled_for(world, g) && q.gather_items.get(&g).is_some_and(|&(item, _)| given(item)));
        t.collect.iter().any(|&(item, n)| {
            world.item_count(item) < n as u64
                && t.drops.iter().all(|d| d.item != item)
                // (a merchant of the other race is none: 1444, 1456 and 2474 were taken for the shop's sake)
                && !q.sold_by.get(&item).is_some_and(|npcs| npcs.iter().any(|n| q.spawns.contains_key(n) && serves(&self.data, *n, self.race)))
                && q.gather_sources.get(&item).is_some_and(|g| !g.is_empty() && g.iter().all(|&g| !possible(g)))
        })
    }

    fn price_of(&self, item: u32) -> u64 {
        self.data.items.get(item).map_or(0, |t| t.price)
    }

    /// The talk `quest` has for us on this floor: what a lift took us up (or down) for (`Bot::lift_errand_step`).
    pub fn talk_at_hand(&mut self, world: &World, quest: u32) -> Option<Task> {
        if self.shelved(quest) || self.held(world, quest) {
            return None;
        }
        let task = match world.quest(quest).filter(|q| in_progress(q)).copied() {
            Some(q) => self.active_task(world, &q),
            None => self.offer(world, &|_| false, &|t| t.id == quest),
        }?;
        let Task::Talk { npc, .. } = task else { return None };
        let here = &world.position;
        match self.locate(world, npc)? {
            Location::Visible { position: p, .. } | Location::Spot(p) => ((p.z - here.z).abs() < SAME_FLOOR && p.distance(here) < AT_HAND).then_some(task),
            Location::Travel { .. } => None,
        }
    }

    pub fn reward_choices(&self, quest: u32) -> u8 {
        self.data.quests.get(quest).map(|t| t.reward_choices(self.reward_group)).unwrap_or(0)
    }

    /// The escort a started quest is at the step of, unless it was given up.
    fn escort_task(&mut self, world: &World, q: &QuestEntry) -> Option<Task> {
        if q.status != quest_status::START || self.attempts(q).escort_waits >= ESCORT_WAITS {
            return None;
        }
        let quests = &self.data.quests;
        let map = world.world_id;
        let (_, to) = quests.get(q.quest_id)?.script.escorts.iter().find(|(step, _)| q.at_step(*step))?;
        let (x, y, z) = match to {
            // (the server measures to its first spawn)
            EscortTo::Npc(npc) => quests.spots(*npc, map).next().map(|s| (s.x, s.y, s.z))?,
            EscortTo::Zone(zone) => quests.zones.get(zone).filter(|z| z.map_id == map).map(|z| (z.x, z.y, z.z))?,
            EscortTo::At([x, y, z]) => (*x, *y, *z),
        };
        Some(Task::Escort { quest: q.quest_id, to: Position { x, y, z, heading: 0 } })
    }

    fn escort_in_progress(&mut self, world: &World) -> Option<Task> {
        let mut at_one: Vec<QuestEntry> =
            world.quests.values().filter(|q| !self.shelved(q.quest_id) && !self.held(world, q.quest_id)).copied().collect();
        at_one.sort_by_key(|q| q.quest_id);
        at_one.iter().find_map(|q| self.escort_task(world, q))
    }

    /// At the end of the escort's way, and the quest hasn't moved on yet.
    pub fn escort_waited(&mut self, world: &World, quest: u32) {
        self.attempts_of(world, quest).escort_waits += 1;
    }

    /// No way to the escort's end: the step's other ways, if any.
    pub fn escort_given_up(&mut self, world: &World, quest: u32) {
        self.attempts_of(world, quest).escort_waits = ESCORT_WAITS;
    }

    fn wanted(&self, t: &QuestTemplate) -> bool {
        let race_ok = t.race == QuestRace::All || t.race == self.race;
        let class_ok = t.classes.is_empty() || t.classes.iter().any(|c| c == self.class_name);
        let kind_ok = match self.focus {
            QuestFocus::Campaign => t.is_campaign(),
            QuestFocus::Side => t.is_side(),
            QuestFocus::All | QuestFocus::CampaignFirst | QuestFocus::Fastest => t.is_campaign() || t.is_side(),
        };
        race_ok && class_ok && kind_ok && (!t.is_repeatable() || self.repeats.contains(&t.id))
    }

    /// Completed, and not to be taken again now.
    fn is_done(&self, world: &World, quest: u32) -> bool {
        world.is_completed(quest)
            && !self.data.quests.get(quest).is_some_and(|t| self.repeats.contains(&quest) && world.can_take_again(quest, t.max_repeat, t.repeat_days))
    }

    /// `fastest`: a side quest more than `LEVEL_FIT` levels below us, which we neither take nor go on with (the user,
    /// 2026-12-26: about 170 of 880 bot-hours at levels 30-34 went to those). Not what a mission or a quest of our level needs
    /// first, nor the Abyss entry quests, nor what leads to gear while we are under-geared.
    fn outgrown(&self, world: &World, t: &QuestTemplate) -> bool {
        self.focus == QuestFocus::Fastest
            && !t.is_campaign()
            && !self.fits(world, t.id)
            && !self.needed.contains(&t.id)
            && !(self.under_geared && self.gear_steps.contains(&t.id))
    }

    /// Works out `needed` anew after a level-up or a finished quest.
    fn note_needed(&mut self, world: &World) {
        let level = world.stats.level.min(255) as u8;
        let key = (level, world.completed.len());
        if self.focus != QuestFocus::Fastest || self.needed_for == key {
            return;
        }
        self.needed_for = key;
        let doable: HashSet<u32> = self.pickups.iter().map(|p| p.quest).collect();
        let before = |t: &QuestTemplate| -> Vec<u32> {
            if startable(&self.data, world, t) && t.script.pre_quests.iter().all(|q| world.is_completed(*q)) {
                return Vec::new();
            }
            t.requires.iter().chain(&t.script.pre_quests).copied().filter(|q| !world.is_completed(*q)).collect()
        };
        let mut todo: Vec<u32> = self
            .data
            .quests
            .quests
            .values()
            .filter(|t| !world.is_completed(t.id) && self.wanted(t))
            .filter(|t| t.is_campaign() || doable.contains(&t.id) && level_ok(t, level) && level - t.min_level <= LEVEL_FIT)
            .flat_map(before)
            .collect();
        let mut needed = HashSet::new();
        while let Some(id) = todo.pop() {
            if needed.insert(id) {
                todo.extend(self.data.quests.get(id).map(before).unwrap_or_default());
            }
        }
        self.needed = needed;
    }

    /// Whether we would start `quest` if a group member shared it: one we do (`wanted`), fitting
    /// our level (`LEVEL_FIT`), its prerequisites done, not done or active already, not shelved, not solo. Into a log
    /// of `LOG_TIDY` or more only what something needs or the group is at now (`driven`): shared ones kept 53
    /// logs full, and pushed good quests out (2026-12-31).
    pub fn would_take(&self, world: &World, quest: u32, driven: bool) -> bool {
        let Some(t) = self.data.quests.get(quest) else { return false };
        let level = world.stats.level.min(255) as u8;
        self.wanted(t)
            && t.min_level <= level
            && level - t.min_level <= LEVEL_FIT
            && (t.max_level == 0 || level <= t.max_level)
            && startable(&self.data, world, t)
            && !self.is_done(world, quest)
            && world.quest(quest).is_none_or(|q| q.status == quest_status::NONE || q.status == quest_status::LOCKED)
            && !self.shelved(quest)
            && !self.data.solo(quest)
            // (however far the others are: somebody shares it)
            && !self.lacks_party(world, quest)
            && !self.gathering_beyond_us(world, t)
            && Self::log_has_room(t, self.quests_in_log(world))
            && (!t.counts_in_log() || driven || self.needed.contains(&quest) || self.quests_in_log(world) < LOG_TIDY)
    }

    /// An item in the bag that starts a quest we would pick up from an NPC too (`offers`) and can do: `(quest, item,
    /// object id)`, the one with the most experience first.
    pub fn quest_from_item(&self, world: &World) -> Option<(u32, u32, u32)> {
        let level = world.stats.level.min(255) as u8;
        let in_log = self.quests_in_log(world);
        let good = |t: &QuestTemplate| {
            self.wanted(t)
                && level_ok(t, level)
                && !self.outgrown(world, t)
                && startable(&self.data, world, t)
                && !self.is_done(world, t.id)
                && world.quest(t.id).is_none_or(|q| q.status == quest_status::NONE || q.status == quest_status::LOCKED)
                && !self.shelved(t.id)
                && !self.held(world, t.id)
                && !not_yet(t.id, 0, level)
                && !self.gathering_beyond_us(world, t)
                && Self::log_has_room(t, in_log)
                && crate::audit::needs(&self.data, t, self.race).iter().all(|n| n.supported())
        };
        world
            .inventory
            .iter()
            .filter(|(_, (_, n))| *n > 0)
            .filter_map(|(&object, &(item, _))| Some((self.data.quests.get(*self.data.items.quest_starts.get(&item)?)?, item, object)))
            .filter(|(t, ..)| good(t))
            .max_by_key(|(t, _, object)| (t.reward_exp, t.id, *object))
            .map(|(t, item, object)| (t.id, item, object))
    }

    /// Worth doing now at our level: Ascension, or a quest at most `LEVEL_FIT` levels below us.
    /// Outleveled quests (old missions of the starting zone, say) wait until nothing fitting is left.
    fn fits(&self, world: &World, quest: u32) -> bool {
        let level = world.stats.level.min(255) as u8;
        comes_first(quest) || self.data.quests.get(quest).is_none_or(|t| level.saturating_sub(t.min_level) <= LEVEL_FIT)
    }

    /// Worth offering to our group: fits our level (`fits`) and isn't shelved (a quest we gave up
    /// on, or one far below us, is no use to members of about our level either).
    pub fn worth_sharing(&self, world: &World, quest: u32) -> bool {
        self.fits(world, quest) && !self.shelved(quest)
    }

    fn shelved(&self, quest: u32) -> bool {
        let now = Instant::now();
        self.shelved.get(&quest).is_some_and(|until| now < *until) || self.on_hold(quest) || self.closed.contains(&quest)
    }

    pub fn shelve(&mut self, quest: u32, why: &str) {
        self.shelve_for(quest, why, SHELVE_FOR, true);
    }

    /// Shelves `quest` for a while without counting a give-up: nothing to do for it from here
    /// right now ("nothing left to try"), no attempt failed.
    fn set_aside(&mut self, quest: u32, why: &str) {
        // (`active_task` may just have shelved it for longer, for reasons that have nothing to do
        // with the stay: 2026-12-23 bot 400's 14024, stuck for good, was back after 23 s)
        let for_the_stay = self.stay.is_some() && !self.shelved(quest);
        self.shelve_for(quest, why, SHELVE_FOR, false);
        if for_the_stay {
            if let Some(&until) = self.shelved.get(&quest) {
                self.stay_shelved.retain(|(q, _)| *q != quest);
                self.stay_shelved.push((quest, until));
            }
        }
    }

    /// We died while working on `quest`: after `MAX_DEATHS` within `DEATH_WINDOW` it is given up
    /// for `SHELVE_LONG`, held back too so that a kill that counts doesn't bring it back early.
    /// Not Ascension: without it nothing else gains anything.
    pub fn died_on(&mut self, quest: u32) {
        if quest == 0 || ASCENSION.contains(&quest) {
            return;
        }
        // (whatever pays more now may take over: `COMMIT_FOR`)
        if let Some(c) = self.choice.as_mut().filter(|c| c.quest == quest) {
            c.to = None;
        }
        let deaths = self.deaths.entry(quest).or_default();
        deaths.retain(|t| t.elapsed() < DEATH_WINDOW);
        deaths.push(Instant::now());
        if deaths.len() >= MAX_DEATHS {
            self.deaths.remove(&quest);
            info!(quest, name = self.name(quest), "keeps killing us: leaving the quest alone");
            self.shelve_for(quest, "keeps killing us", SHELVE_LONG, true);
            // (never shortening a longer hold)
            let until = Instant::now() + SHELVE_LONG;
            let e = self.holds.entry(quest).or_insert(until);
            *e = (*e).max(until);
        }
    }

    /// We died at `here`, on no quest: as `died_on` for the hunting spot we were at (2026-12-24: 77 deaths at
    /// them, none ever given up).
    pub fn died_hunting(&mut self, here: &Position) {
        let Some(Task::Grind { at, .. }) = self.last_grind else { return };
        if at.distance_2d(here) > GRIND_NEAR {
            return;
        }
        self.grind_deaths.retain(|(_, t)| t.elapsed() < DEATH_WINDOW);
        self.grind_deaths.push((at, Instant::now()));
        let there = |p: &Position| p.distance_2d(&at) < 1.0;
        if self.grind_deaths.iter().filter(|(p, _)| there(p)).count() >= MAX_DEATHS {
            info!(?at, "keeps killing us: leaving the hunting spot alone");
            self.grind_deaths.retain(|(p, _)| !there(p));
            self.deadly_grind.push((at, Instant::now()));
            self.last_grind = None;
        }
    }

    /// Where monsters count for `quest` only when led there (`QuestScript::lure`), on this map, and how near.
    pub fn lure_spot(&self, world: &World, quest: u32) -> Option<(Position, f32)> {
        let lure = self.data.quests.get(quest)?.script.lure?;
        let at = match lure.to {
            LureTo::At([x, y, z]) => Position { x, y, z, heading: 0 },
            LureTo::Npc(npc) => self.data.quests.spots(npc, world.world_id).next().map(|s| Position { x: s.x, y: s.y, z: s.z, heading: 0 })?,
        };
        let q = self.data.quests.get(quest)?;
        let near = |s: &aion_data::quests::Spot| (s.x - at.x).hypot(s.y - at.y) <= LURE_FAR;
        q.script.kill_npcs.iter().any(|n| self.data.quests.spots(*n, world.world_id).any(near)).then_some((at, lure.radius))
    }

    /// A quest whose way was refused as too dangerous, with `helpers` members near: not again before there are
    /// enough of them (`more_helpers`; `need`, or more than now where that isn't known), or for `d`.
    pub fn hold_for_group(&mut self, quest: u32, helpers: usize, need: Option<usize>, d: Duration) {
        self.hold(quest, "the way there is too dangerous", d);
        self.out_of_reach.insert(quest, (self.level, GEAR_GIVE_UPS));
        // (one passing by ended the hold 21 s later, and alone again the way was refused again:
        // 549's 24051, 2026-12-25. As many as that weren't enough either)
        let too_few = match need {
            Some(need) => need.saturating_sub(1).max(helpers),
            None => self.group_holds.get(&quest).map_or(helpers, |(n, ..)| helpers.max(*n)),
        };
        let now = Instant::now();
        let until = self.holds.get(&quest).copied().unwrap_or(now);
        self.group_holds.insert(quest, (too_few, now, until));
    }

    /// Enough of us near now for the ways of some held quests: those behind the same guards come back together.
    pub fn more_helpers(&mut self, helpers: usize) {
        let over: Vec<u32> = self
            .group_holds
            .iter()
            .filter(|(q, (n, since, until))| helpers > *n && since.elapsed() >= GROUP_HOLD_MIN && self.holds.get(*q) == Some(until))
            .map(|(q, _)| *q)
            .collect();
        for quest in over {
            debug!(quest, name = self.name(quest), helpers, "more of us now: the dangerous way again");
            let now = Instant::now();
            self.group_holds.insert(quest, (helpers, now, now));
            self.out_of_reach.remove(&quest);
            self.holds.remove(&quest);
            self.shelved.remove(&quest);
        }
    }

    /// The other quests whose next NPC or spot for us is where the way was refused for its guards (`to`, on `map`):
    /// in progress, or offered here. One look at what we have and are offered, at a refusal only.
    pub fn behind_guards(&mut self, world: &World, quest: u32, map: u32, to: Position) -> Vec<u32> {
        if map != world.world_id {
            return Vec::new();
        }
        let active: Vec<QuestEntry> = world
            .quests
            .values()
            .filter(|q| in_progress(q) && q.quest_id != quest && !self.shelved(q.quest_id) && !self.held(world, q.quest_id))
            .filter(|q| self.data.quests.get(q.quest_id).is_some_and(|t| self.wanted(t) && !self.outgrown(world, t)))
            .copied()
            .collect();
        let mut out: Vec<u32> = Vec::new();
        for q in active {
            if self.active_task(world, &q).is_some_and(|task| self.leads_near(world, &task, &to)) {
                out.push(q.quest_id);
            }
        }
        for (_, _, id, npc) in self.offers(world, &|_: &QuestTemplate| false, &|_: &QuestTemplate| true) {
            if id != quest && self.leads_near(world, &Task::Talk { quest: id, npc, accept: true }, &to) {
                out.push(id);
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Whether `task` takes us within `SAME_GUARDS` of `to`: for monsters and objects, only where all their spots are.
    fn leads_near(&self, world: &World, task: &Task, to: &Position) -> bool {
        let near = |p: &Position| p.distance(to) <= SAME_GUARDS;
        let npc_near = |npc: u32| match self.locate(world, npc) {
            Some(Location::Visible { position, .. } | Location::Spot(position)) => near(&position),
            // (the teleporter or portal on the way)
            Some(Location::Travel { npc, .. }) => self.locate(world, npc).and_then(|l| l.position()).is_some_and(|p| near(&p)),
            None => false,
        };
        match task {
            Task::Talk { npc, .. } | Task::Approach { npc, .. } | Task::Travel { npc, .. } => npc_near(*npc),
            Task::Kill { npcs, .. } | Task::Use { npcs, .. } | Task::Gather { npcs, .. } | Task::Buy { npcs, .. } => {
                let mut spots = npcs.iter().flat_map(|&n| self.data.quests.spots(n, world.world_id)).map(spot_position).peekable();
                spots.peek().is_some() && spots.all(|p| near(&p))
            }
            Task::Visit { at, .. } => near(at),
            Task::Escort { to: end, .. } => near(end),
            _ => false,
        }
    }

    /// Whether `quest` suits a group of `level` on average (not one it outleveled).
    pub fn suits(&self, quest: u32, level: u8) -> bool {
        self.data.quests.get(quest).is_none_or(|t| t.min_level.saturating_add(LEVEL_FIT) >= level)
    }

    pub fn is_campaign(&self, quest: u32) -> bool {
        self.data.quests.get(quest).is_some_and(|t| t.is_campaign())
    }

    /// Shelves `quest` for `d` (never shortening a longer shelving). `gave_up`: count it in the
    /// ledger (`Ledger::hopeless`), once per shelving: not again while it is shelved already.
    fn shelve_for(&mut self, quest: u32, why: &str, d: Duration, gave_up: bool) {
        if quest == 0 {
            return;
        }
        if gave_up && !self.shelved(quest) {
            self.ledger.lock().unwrap().gave_up(quest);
            *self.give_ups.entry(quest).or_default() += 1;
            self.given_up.push(quest);
        }
        if !self.shelved(quest) && self.no_way_lately(quest) {
            self.out_of_reach.entry(quest).or_insert((self.level, 0)).1 += 1;
        }
        // (once per state of the quest: 130,000 of 640 MB of lines in 16 h, 2026-12-26)
        let state = self.attempts.get(&quest).map_or(0, |a| a.key);
        if why != NOTHING_LEFT || self.aside_logged.insert(quest, state) != Some(state) {
            debug!(quest, name = self.name(quest), why, "shelving quest");
        }
        let until = Instant::now() + d;
        let e = self.shelved.entry(quest).or_insert(until);
        *e = (*e).max(until);
        self.failures.remove(&quest);
    }

    /// Whether we found no path to one of `quest`'s NPCs or monsters a while ago (`spot_unreachable`).
    fn no_way_lately(&self, quest: u32) -> bool {
        // (monsters are walked to without naming one, so there is no bad spot: 14023 and 24022 went
        // first 88 times in 69 min, 2026-12-25)
        if self.no_way.get(&quest).is_some_and(|t| t.elapsed() < BAD_SPOT_FOR) {
            return true;
        }
        let Some(t) = self.data.quests.get(quest) else { return false };
        let s = &t.script;
        self.bad_spots.iter().filter(|(_, _, j)| j.at.elapsed() < BAD_SPOT_FOR).any(|(npc, ..)| {
            [&s.talk_npcs, &s.start_npcs, &s.end_npcs, &s.reward_npcs, &s.kill_npcs, &s.approach_npcs].iter().any(|l| l.contains(npc))
                || t.kills.iter().any(|k| k.npc_ids.contains(npc))
                || t.drops.iter().any(|d| d.npc == *npc)
        })
    }

    /// A step went nowhere; shelves the quest after a few.
    pub fn failed(&mut self, quest: u32, why: &str) {
        if quest == 0 {
            // hunting (`Task::Grind`): nothing to hunt at that spot, or no way there
            if let Some(Task::Grind { at, .. }) = self.last_grind.take() {
                debug!(?at, why, "hunting spot given up");
                self.bad_grind.push((at, Instant::now()));
            }
            return;
        }
        if why == UNREACHABLE {
            self.no_way.insert(quest, Instant::now());
        }
        // its one monster is dead and we stand where it comes back: hunting around here meanwhile
        // (2026-12-23: 24021's Deputy Lamipedon, one spot for 18 bots; two looks at the empty spot
        // shelved the quest for 10 min, twice its respawn, and sent 535 off to the Abyss)
        if why == NO_TARGET {
            if let Some((_, since)) = self.rare.filter(|(q, _)| *q == quest) {
                if since.elapsed() < RARE_WAIT {
                    return;
                }
                self.rare = None;
            }
        }
        let n = self.failures.entry(quest).or_insert(0);
        *n += 1;
        if *n >= MAX_FAILURES {
            // (given up again and again with no target: no way to them that we know of, 2026-12-23:
            // 14023's skyrays, on a floor of the Eracus temple nothing in the navmesh leads down
            // to, 23 times, 540 alone 7)
            let hopeless = matches!(why, NO_TARGET | UNREACHABLE) && self.give_ups.get(&quest).is_some_and(|n| *n >= NO_TARGET_GIVE_UPS);
            self.shelve_for(quest, why, if hopeless { SHELVE_LONG } else { SHELVE_FOR }, true);
        }
    }

    /// Quests in the log that count against `QUEST_LOG_LIMIT`.
    pub fn quests_in_log(&self, world: &World) -> usize {
        world
            .quests
            .values()
            .filter(|q| matches!(q.status, quest_status::START | quest_status::REWARD))
            .filter(|q| self.data.quests.get(q.quest_id).is_some_and(|t| t.counts_in_log()))
            .count()
    }

    /// Whether picking up `t` leaves room in the log (`QUEST_LOG_ROOM`); `in_log` from `quests_in_log`.
    fn log_has_room(t: &QuestTemplate, in_log: usize) -> bool {
        !t.counts_in_log() || in_log + QUEST_LOG_ROOM < QUEST_LOG_LIMIT
    }

    /// The server refused a quest: the log is full (1300622).
    pub fn log_full(&mut self) {
        self.log_full_at = Some(Instant::now());
    }

    /// A quest was given up for room: the server's refusal is answered (one quest per refusal).
    pub fn made_room(&mut self) {
        self.log_full_at = None;
    }

    /// Works out `kept` anew after a level-up or a finished quest: what every mission still to do, every quest of
    /// our level or higher, and every quest that opens a way (1636's portal) needs first, all the way back.
    /// (`needed` is what we work on now, and looks no higher than our level.)
    fn note_kept(&mut self, world: &World) {
        let level = world.stats.level.min(255) as u8;
        let key = (level, world.completed.len());
        if self.kept_for == key {
            return;
        }
        self.kept_for = key;
        let quests = &self.data.quests;
        let before = |t: &QuestTemplate| -> Vec<u32> {
            let active = t.start_conditions.iter().flat_map(|c| &c.acquired);
            t.requires.iter().chain(&t.script.pre_quests).chain(active).copied().filter(|q| !world.is_completed(*q)).collect()
        };
        let ours = |t: &QuestTemplate| (t.race == QuestRace::All || t.race == self.race) && (t.classes.is_empty() || t.classes.iter().any(|c| c == self.class_name));
        let ahead = |t: &QuestTemplate| t.is_campaign() || tidied(t) && t.min_level.saturating_add(LEVEL_FIT) >= level && (t.max_level == 0 || level <= t.max_level);
        let mut todo: Vec<u32> = quests.quests.values().filter(|t| !world.is_completed(t.id) && ours(t) && ahead(t)).flat_map(before).collect();
        todo.extend(self.edges.values().flatten().flat_map(|e| &e.quest_reqs).map(|r| r.quest));
        // (the ways within a map too, which are no `edges`: 1636's)
        todo.extend(self.data.travel.portals.values().flatten().flat_map(|p| &p.quest_reqs).map(|r| r.quest));
        todo.extend(self.data.travel.teleporters.values().flatten().filter_map(|l| l.required_quest));
        todo.extend(self.flights.values().flatten().filter_map(|f| f.required_quest));
        todo.extend(ASCENSION.iter().chain(&ABYSS_ENTRY));
        let mut kept = HashSet::new();
        while let Some(id) = todo.pop() {
            if !world.is_completed(id) && kept.insert(id) {
                todo.extend(quests.get(id).map(before).unwrap_or_default());
            }
        }
        self.kept = kept;
    }

    /// Whether a quest is never given up for room, whatever its level: a mission, what something ahead of us needs
    /// (`note_kept`), what leads to gear we need (`gear_task`) or opens a way we are after. (Not those an item started,
    /// though the item goes with them: none leads to a mission or a way, 2027-01-01; the user.)
    fn keeps(&self, t: &QuestTemplate) -> bool {
        t.is_campaign()
            || t.cannot_giveup
            || comes_first(t.id)
            || self.kept.contains(&t.id)
            || self.needed.contains(&t.id)
            || self.campaign_prereqs.contains(&t.id)
            // (`gear_steps` is only known once a task was looked for)
            || self.gear_steps.contains(&t.id)
            || self.under_geared && self.gear_ways.contains(&t.id)
            || self.unlock.contains(&t.id)
    }

    /// `LOG_OLD` levels or more below us, and nothing to keep.
    fn old(&self, world: &World, t: &QuestTemplate) -> bool {
        self.focus == QuestFocus::Fastest && tidied(t) && t.min_level > 0 && t.min_level as u32 + LOG_OLD as u32 <= world.stats.level as u32 && !self.keeps(t)
    }

    /// A quest to give up, and why: only one that is in progress (a hand-in is nearly done), and never one of those
    /// `keeps` names. `LOG_OLD` levels below us always, whether it counts for the log's limit or not (the user); from
    /// `LOG_TIDY` on the ones we have `outgrown`; where pickups stop (`log_has_room`) also the shelved and the
    /// hopeless; and any, the lowest first, only when the next one would fill the log or the server says it is
    /// full. (On 2026-12-31 339 of 440 given up still fitted our level: thrown out at 38 for the next shared one.)
    pub fn quest_to_drop(&mut self, world: &World) -> Option<(u32, &'static str)> {
        self.note_needed(world);
        self.note_kept(world);
        let refused = self.log_full_at.is_some_and(|t| t.elapsed() < LOG_FULL_FRESH);
        let in_log = self.quests_in_log(world);
        let full = refused || in_log + QUEST_LOG_ROOM >= QUEST_LOG_LIMIT;
        let tight = refused || in_log + 1 >= QUEST_LOG_LIMIT;
        let ledger = self.ledger.lock().unwrap();
        world
            .quests
            .values()
            .filter(|q| q.status == quest_status::START)
            .filter_map(|q| self.data.quests.get(q.quest_id))
            .filter(|t| !self.keeps(t))
            .filter_map(|t| {
                // (none but those that count make room for others)
                let why = if self.old(world, t) {
                    (!full || t.counts_in_log()).then_some((0, "far below our level"))
                } else if !t.counts_in_log() {
                    None
                } else if self.outgrown(world, t) {
                    (full || in_log >= LOG_TIDY).then_some((1, "below our level"))
                } else if self.shelved(t.id) || ledger.hopeless(t.id) {
                    full.then_some((2, "the log is full, and it gets nowhere"))
                } else {
                    tight.then_some((3, "the log is full"))
                };
                why.map(|(rank, why)| ((rank, !self.shelved(t.id), !ledger.hopeless(t.id), t.min_level, t.id), why))
            })
            .min_by_key(|(key, _)| *key)
            .map(|(key, why)| (key.4, why))
    }

    /// Once, when we have our quests: how many are in progress, how many count for the limit, how many are `LOG_OLD`
    /// levels or more below us, and how many of those are kept.
    pub fn log_summary(&mut self, world: &World) -> Option<(usize, usize, usize, usize)> {
        if self.log_told || world.quests.is_empty() || world.stats.level == 0 {
            return None;
        }
        self.log_told = true;
        self.note_needed(world);
        self.note_kept(world);
        let active: Vec<&QuestTemplate> = world.quests.values().filter(|q| in_progress(q)).filter_map(|q| self.data.quests.get(q.quest_id)).collect();
        let below = active.iter().filter(|t| t.min_level as u32 + LOG_OLD as u32 <= world.stats.level as u32);
        Some((active.len(), self.quests_in_log(world), below.clone().count(), below.filter(|t| self.keeps(t)).count()))
    }

    /// The level of a quest (its lowest).
    pub fn quest_level(&self, quest: u32) -> u8 {
        self.data.quests.get(quest).map_or(0, |t| t.min_level)
    }

    /// A started quest of the server's `ReportToMany` past its last step: nobody has anything for it any
    /// more, but it can be given up and taken again (1971, 2026-12-25: a SETPRO at the last NPC).
    pub fn quest_past_its_end(&self, world: &World) -> Option<u32> {
        world
            .quests
            .values()
            .filter(|q| q.status == quest_status::START)
            .filter_map(|q| self.data.quests.get(q.quest_id).map(|t| (q, t)))
            .find(|(q, t)| t.script.kind == "report_to_many" && !t.cannot_giveup && t.script.max_step.is_some_and(|last| q.var(0) > last))
            .map(|(q, _)| q.quest_id)
    }

    /// A quest update, `before` being what we had of the quest until then: progress ends its
    /// shelving and forgets its failures. A step back does neither (2026-12-23: 18602 was shelved in
    /// Kromede's Trial, left, and put back to step 0 by the server for leaving; that counted as
    /// progress, and 556 went in 144 times in 2 h). Not Ascension, as in `died_on`; its handlers
    /// also go on from step 54 to 4 or 5.
    pub fn progressed(&mut self, q: &QuestEntry, before: Option<&QuestEntry>) {
        // (done: taken again it starts anew; a work order handed in ends every talk in the same state)
        if q.status == quest_status::COMPLETE {
            self.talk_rounds.remove(&q.quest_id);
        }
        if before.is_some_and(|b| stepped_back(b, q)) && !ASCENSION.contains(&q.quest_id) {
            if self.shelved(q.quest_id) {
                debug!(quest = q.quest_id, name = self.name(q.quest_id), var0 = q.var(0), "put back to an earlier step: stays shelved");
            }
            return;
        }
        self.failures.remove(&q.quest_id);
        self.shelved.remove(&q.quest_id);
        self.out_of_reach.remove(&q.quest_id);
        self.no_way.remove(&q.quest_id);
    }

    /// A talk with `npc` advanced the quest.
    pub fn talk_advanced(&mut self, quest: u32, npc: u32) {
        let streak = self.talk_streaks.entry(quest).or_insert((npc, 0));
        if streak.0 != npc {
            *streak = (npc, 0);
        }
        streak.1 += 1;
    }

    /// A talk with `npc` that changed something is over. Ending where one before ended, again and again, it only goes
    /// round (2026-12-26: 2989's NPC, asked without the divine power she wants, let two bots press her back and forth
    /// between steps 3 and 4 for hours, 29,000 talks).
    pub fn talk_ended(&mut self, world: &World, quest: u32, npc: u32) {
        if comes_first(quest) {
            return;
        }
        let items = self.data.quests.get(quest).map_or(0, |t| t.collect.iter().map(|(i, _)| i).chain(&t.work_items).map(|i| world.item_count(*i)).sum::<u64>());
        let state = (quest_state(world, quest), items);
        let e = self.talk_rounds.entry(quest).or_insert_with(|| (npc, HashSet::new(), 0));
        if e.0 != npc {
            *e = (npc, HashSet::new(), 0);
        }
        if e.1.insert(state) {
            return;
        }
        e.2 += 1;
        if e.2 >= TALK_ROUNDS {
            self.talk_rounds.remove(&quest);
            self.shelve_for(quest, "talks go round in circles", SHELVE_LONG, true);
            self.hold(quest, "talks go round in circles", SHELVE_LONG);
        }
    }

    /// The quests given up since the last call (the time spent on them is lost, `xp::Ledger::lost`).
    pub fn take_given_up(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.given_up)
    }

    /// The quest advanced some other way (a kill, an item, a zone): the talk streak is over.
    pub fn advanced_otherwise(&mut self, quest: u32) {
        self.talk_streaks.remove(&quest);
    }

    /// The handler's talk NPCs to try when no var check names one: the NPC whose talk advanced
    /// the quest last comes after the others (talking again would just repeat its step), and not
    /// at all after `TALK_STREAK_MAX` advances in a row.
    fn talk_fallback(&self, world: &World, quest: u32, talk_npcs: &[u32], tried: &[u32]) -> Option<u32> {
        let Some(&(last, streak)) = self.talk_streaks.get(&quest) else {
            return self.nearest_npc(world, &[talk_npcs], tried);
        };
        let others: Vec<u32> = talk_npcs.iter().copied().filter(|&n| n != last).collect();
        let again: &[u32] = if streak >= TALK_STREAK_MAX { &[] } else { &[last] };
        self.nearest_npc(world, &[&others, again], tried)
    }

    fn attempts(&mut self, q: &QuestEntry) -> &mut Attempts {
        let key = attempts_key(q);
        let a = self.attempts.entry(q.quest_id).or_default();
        if a.key != key {
            *a = Attempts { key, ..Default::default() };
        }
        a
    }

    fn attempts_of(&mut self, world: &World, quest: u32) -> &mut Attempts {
        let q = world.quest(quest).copied().unwrap_or(QuestEntry { quest_id: quest, status: quest_status::NONE, vars: 0 });
        self.attempts(&q)
    }

    /// The NPC didn't help with the quest in its current state.
    pub fn npc_useless(&mut self, world: &World, quest: u32, npc: u32) {
        // (no path to its last spot a moment ago: that says nothing about the talk)
        let unreached = self.bad_spots.iter().any(|(n, _, j)| *n == npc && j.at.elapsed() < JUST_NOW && j.holds(world));
        // (the one this step is about: the mission waits with those out of reach from now on, not only
        // once it is shelved, 42 min later for 501's 24023, 2026-12-25)
        let steps_own = self.data.quests.get(quest).zip(world.quest(quest)).is_some_and(|(t, q)| {
            q.status == quest_status::START && t.script.npc_vars.iter().any(|(n, vars)| *n == npc && vars.iter().any(|&v| q.at_step(v)))
        });
        if unreached && steps_own {
            self.out_of_reach.entry(quest).or_insert((self.level, 0));
        }
        // 20 min, an hour, three, four
        let times = self.unreached_times.entry(npc).or_default();
        *times += unreached as u32;
        let lasts = (BAD_SPOT_FOR * 3u32.pow(times.saturating_sub(1).min(3))).min(LEAVE_ALONE_MAX);
        let a = self.attempts_of(world, quest);
        if unreached {
            a.unreached.retain(|(_, j)| j.at.elapsed() < j.lasts);
            a.unreached.push((npc, Judged { lasts, ..Judged::now(world) }));
        } else {
            a.tried_npcs.push(npc);
        }
        self.failed(quest, "talks lead nowhere");
    }

    pub fn reported(&mut self, world: &World, quest: u32) {
        self.attempts_of(world, quest).reported = true;
    }

    pub fn visited(&mut self, world: &World, quest: u32, zone: &str) {
        self.attempts_of(world, quest).visited.push(zone.to_string());
    }

    pub fn item_used(&mut self, world: &World, quest: u32, item: u32) {
        self.attempts_of(world, quest).used_items.push(item);
    }

    pub fn rings_flown(&mut self, world: &World, quest: u32) {
        self.attempts_of(world, quest).rings = true;
    }

    pub fn skill_cast(&mut self, world: &World, quest: u32, skill: u32) {
        self.attempts_of(world, quest).skills.push(skill);
    }

    pub fn windstream_ridden(&mut self, world: &World, quest: u32, id: u32) {
        self.attempts_of(world, quest).windstreams.push(id);
    }

    /// First hop towards any of `maps` (breadth first over teleporters and portals we can pay for).
    pub fn route(&self, world: &World, maps: &[u32]) -> Option<(u32, Hop)> {
        self.search(world, maps, Entry::Own, false).map(|w| w.hop)
    }

    /// `route` for an errand (merchant, master, broker, siege): not kept on this map by `stay`.
    pub fn route_errand(&self, world: &World, maps: &[u32]) -> Option<(u32, Hop)> {
        self.route_errand_but(world, maps, &[])
    }

    /// `route_errand` by another way than `closed` (teleporters and portals out of reach).
    pub fn route_errand_but(&self, world: &World, maps: &[u32], closed: &[(u32, Hop)]) -> Option<(u32, Hop)> {
        self.search_but(world, maps, Entry::Errand, false, closed).map(|w| w.hop)
    }

    /// `route` to the map of a player who leads our party: any group gets us into the group
    /// instance they are in (the server puts us into theirs), and whether our level may enter is
    /// left to the server.
    pub fn route_following(&self, world: &World, maps: &[u32]) -> Option<(u32, Hop)> {
        self.search(world, maps, Entry::Following, false).map(|w| w.hop)
    }

    /// No `route_following` to `maps`, but there would be one with some quest done: the quests
    /// one of which opens the first way it is shut by on the fewest map changes (the Abyss gates:
    /// 1044 / 2042). `None` when there is a route, or none even then.
    pub fn locked_by(&self, world: &World, maps: &[u32]) -> Option<Vec<u32>> {
        if self.search(world, maps, Entry::Following, false).is_some() {
            return None;
        }
        self.search(world, maps, Entry::Following, true)?.lock.map(|reqs| reqs.iter().map(|r| r.quest).collect())
    }

    /// `route` to an instance as if we had the party for it (`--instance-first`, and to see how
    /// far one is).
    pub fn route_with_party(&self, world: &World, maps: &[u32]) -> Option<(u32, Hop)> {
        self.search(world, maps, Entry::AnyParty, false).map(|w| w.hop)
    }

    /// Map changes (teleports, portals) from here to `map`; `None` when out of reach.
    pub fn hops_to(&self, world: &World, map: u32) -> Option<u32> {
        if map == world.world_id {
            return Some(0);
        }
        self.search(world, &[map], Entry::Own, false).map(|w| w.hops)
    }

    /// A teleporter or portal did nothing when asked: routes avoid that hop for a while.
    /// A hop for `quest` did nothing. When the quest's handler sends the player into an instance
    /// of their own and resets on a relog, and we are outside every instance, the quest is most
    /// likely stuck on a step that only happens inside (we lost the instance): after
    /// `LOST_INSTANCE_HOPS` such failures, a relog is asked for (`take_relog`), at most once per
    /// quest per `RELOG_EVERY`.
    pub fn instance_hop_failed(&mut self, quest: u32, world: &World) {
        if quest == 0 || self.data.travel.is_instance(world.world_id) {
            return;
        }
        if !self.data.quests.get(quest).is_some_and(|q| q.script.resets_on_relog()) {
            return;
        }
        let n = self.lost_instance.entry(quest).or_insert(0);
        *n += 1;
        if *n < LOST_INSTANCE_HOPS || self.relogged.get(&quest).is_some_and(|t| t.elapsed() < RELOG_EVERY) {
            return;
        }
        let var = world.quests.get(&quest).map(|q| q.vars);
        info!(quest, name = self.name(quest), ?var, "quest stuck outside its instance: relogging (the server puts it back a step)");
        self.lost_instance.remove(&quest);
        self.relogged.insert(quest, Instant::now());
        self.failures.remove(&quest);
        self.shelved.remove(&quest);
        self.relog = Some(quest);
    }

    /// The quest a relog was asked for, once.
    pub fn take_relog(&mut self) -> Option<u32> {
        self.relog.take()
    }

    pub fn hop_failed(&mut self, npc: u32, hop: Hop) {
        self.bad_hops.retain(|(n, h, t)| t.elapsed() < BAD_HOP_FOR && (*n, *h) != (npc, hop));
        self.bad_hops.push((npc, hop, Instant::now()));
    }

    fn hop_refused(&self, npc: u32, hop: Hop) -> bool {
        self.bad_hops.iter().any(|(n, h, t)| *n == npc && *h == hop && t.elapsed() < BAD_HOP_FOR)
    }

    /// `route` by another way than `closed`.
    pub fn route_but(&self, world: &World, maps: &[u32], closed: &[(u32, Hop)]) -> Option<(u32, Hop)> {
        self.search_but(world, maps, Entry::Own, false, closed).map(|w| w.hop)
    }

    /// `route_following` by another way than `closed`.
    pub fn route_following_but(&self, world: &World, maps: &[u32], closed: &[(u32, Hop)]) -> Option<(u32, Hop)> {
        self.search_but(world, maps, Entry::Following, false, closed).map(|w| w.hop)
    }

    /// Breadth first search: the first hop towards any of `maps`, and how many hops it takes. A
    /// teleport counts only if the kinah we have covers it along with the teleports before it.
    /// `past_quests`: ways a quest of ours doesn't open yet count as open, and the first one on
    /// the route found is its `lock`.
    fn search(&self, world: &World, maps: &[u32], entry: Entry, past_quests: bool) -> Option<Way> {
        self.search_but(world, maps, entry, past_quests, &[])
    }

    /// `search` without the ways in `closed`.
    fn search_but(&self, world: &World, maps: &[u32], entry: Entry, past_quests: bool, closed: &[(u32, Hop)]) -> Option<Way> {
        let from = world.world_id;
        if maps.contains(&from) {
            return None;
        }
        if entry == Entry::Own && self.stay == Some(from) {
            return None;
        }
        let level = world.stats.level.min(255) as u8;
        let kinah = world.item_count(KINAH);
        let party = match entry {
            Entry::Own | Entry::Errand => self.party.ready(),
            Entry::Following => world.group.is_some(),
            Entry::AnyParty => true,
        };
        // an instance at the end of the route: its level range and what its door told us lately
        let open = |e: &Edge| {
            e.instance.is_none()
                || ((entry == Entry::Following || self.data.travel.instance_level_ok(e.to_map, self.elyos(), level)) && !self.instance_refused(e.to_map) && self.entry_blocked(world, e.to_map).is_none())
        };
        let usable = |e: &&Edge| {
            (past_quests || quest_open(world, &e.quest_reqs))
                && level >= e.min_level
                && enterable(e.instance, maps.contains(&e.to_map), party)
                && open(e)
                && !self.hop_refused(e.npc, e.hop)
                && !closed.contains(&(e.npc, e.hop))
                && !self.cut_off(world, e.npc)
        };
        // not where we would be stuck without the fare back, unless leaving here costs even more
        // (2026-12-24: 548 took a free portal to Reshanta with 703 kinah, 2118 short of any way off, and stood
        // on the landing for five hours)
        let here = self.fare_off(world, from).unwrap_or(0);
        let strands = |map: u32, spent: u64| {
            entry == Entry::Own && self.fare_off(world, map).is_some_and(|back| back > kinah.saturating_sub(spent) && back > here)
        };
        // map → (first hop, hops, kinah spent, the first way shut by a quest)
        type Reached<'a> = ((u32, Hop), u32, u64, Option<&'a [QuestReq]>);
        let mut reached: HashMap<u32, Reached> = HashMap::new();
        let mut queue = std::collections::VecDeque::from([from]);
        let mut seen = std::collections::HashSet::from([from]);
        while let Some(map) = queue.pop_front() {
            let (first, hops, spent, lock) = reached.get(&map).copied().map_or((None, 0, 0, None), |(h, n, k, l)| (Some(h), n, k, l));
            for e in self.edges.get(&map).into_iter().flatten().filter(usable) {
                // (the server's price, Abyss influence included: its data price fell short 119
                // times, 2026-11-22)
                let cost = spent + world.service_price(e.price as u64);
                if cost > kinah || seen.contains(&e.to_map) {
                    continue;
                }
                seen.insert(e.to_map);
                let hop = first.unwrap_or((e.npc, e.hop));
                let lock = lock.or_else(|| (!quest_open(world, &e.quest_reqs)).then_some(e.quest_reqs.as_slice()));
                if maps.contains(&e.to_map) {
                    if strands(e.to_map, cost) {
                        continue;
                    }
                    return Some(Way { hop, hops: hops + 1, lock: lock.map(<[QuestReq]>::to_vec) });
                }
                reached.insert(e.to_map, (hop, hops + 1, cost, lock));
                queue.push_back(e.to_map);
            }
        }
        None
    }

    /// What moving needs from the game data, for the bot to keep while the brain is busy (it is
    /// taken out of the bot while a quest task runs, and quest walks are what fly or take flights).
    pub fn travel(&self) -> Travel {
        Travel { data: self.data.clone(), flights: self.flights.clone(), race: self.race }
    }

    /// No path to this spot: skip it for a while. Returns whether the NPC has another spot on
    /// this map to try (if not, the NPC itself is out of reach).
    pub fn spot_unreachable(&mut self, world: &World, npc: u32, at: Position) -> bool {
        self.bad_spots.retain(|(_, _, j)| j.at.elapsed() < BAD_SPOT_FOR);
        self.bad_spots.push((npc, at, Judged::now(world)));
        self.spot_on_map(world, npc).is_some()
    }

    /// The quest under way that a death in an instance counts against, when its handler takes us in there
    /// alone though the map has room for more (14047's Azoturan: 37 deaths in 94 min, none counted): the
    /// one that wants `killer` (template), else the `task` we were at.
    pub fn private_quest_died(&self, world: &World, task: u32, killer: Option<u32>) -> Option<u32> {
        if !self.data.travel.is_instance(world.world_id) {
            return None;
        }
        let private = |id: u32| {
            let under_way = world.quest(id).is_some_and(|q| q.status == quest_status::START);
            self.data.quests.get(id).filter(|t| under_way && !t.script.private_instances.is_empty() && !ASCENSION.contains(&id))
        };
        let hunts = |t: &&QuestTemplate| killer.is_some_and(|k| t.script.kill_npcs.contains(&k) || t.kills.iter().any(|n| n.npc_ids.contains(&k)));
        let wanted = world.quests.keys().filter_map(|&id| private(id)).filter(hunts).map(|t| t.id).min();
        let here = |t: &&QuestTemplate| {
            let s = &t.script;
            s.talk_npcs.iter().chain(&s.kill_npcs).chain(&s.end_npcs).any(|n| self.data.quests.spots(*n, world.world_id).next().is_some())
        };
        wanted.or_else(|| private(task).filter(here).map(|t| t.id))
    }

    /// The spawn spot `task` took us to, when the walk went to `to`.
    fn spot_of(&self, world: &World, task: &Task, to: &Position) -> Option<Position> {
        let npcs = match task {
            Task::Talk { npc, .. } | Task::Approach { npc, .. } => std::slice::from_ref(npc),
            Task::Kill { npcs, .. } | Task::Use { npcs, .. } | Task::Gather { npcs, .. } | Task::Buy { npcs, .. } => npcs.as_slice(),
            _ => return None,
        };
        npcs.iter().flat_map(|&n| self.data.quests.spots(n, world.world_id)).map(spot_position).find(|p| p.distance(to) < AT_SPOT)
    }

    /// Whether finding no way from `from` to `to`, where `task` took us, tells us anything new (`no_way_from`).
    pub fn no_way_is_news(&self, world: &World, task: &Task, from: Position, to: Position) -> bool {
        let Some(spot) = self.spot_of(world, task, &to) else { return false };
        let first = self.no_ways.lock().unwrap().first_look(self.elyos(), world.world_id, &spot);
        !self.no_way_to(world.world_id, &spot) && first.is_none_or(|f| f.distance_2d(&from) > NO_WAY_APART)
    }

    /// No path, leap or flight leads from `from`, on the main ground of this map, to `to`, where `task` took us. Found
    /// from two places far apart, the spot is left out for good, and so are the quests that can't do without it.
    pub fn no_way_from(&mut self, world: &World, task: &Task, from: Position, to: Position) {
        let Some(spot) = self.spot_of(world, task, &to) else { return };
        let (quest, map) = (task.quest(), world.world_id);
        let settled = self.no_ways.lock().unwrap().note(self.elyos(), map, spot, from);
        if !settled {
            debug!(quest, name = self.name(quest), ?from, ?spot, "no way there from the map's main ground: to be seen from elsewhere too");
            return;
        }
        let before: HashSet<u32> = self.dead_ends.union(&self.closed).copied().collect();
        self.sync_no_ways(world);
        let mut quests: Vec<u32> = self.dead_ends.union(&self.closed).copied().filter(|q| !before.contains(q)).collect();
        quests.sort_unstable();
        info!(quest, name = self.name(quest), map, ?spot, left_out = ?quests, "no way there from the map's main ground: left out until the next start");
    }

    /// What all bots of our race found out about spots without a way, and what it means for our quests as they stand.
    fn sync_no_ways(&mut self, world: &World) {
        let elyos = self.elyos();
        let lost: Vec<(u32, Position)> = {
            let known = self.no_ways.lock().unwrap();
            let ours = known.spots.iter().filter(|(e, ..)| *e == elyos);
            // (they only get more)
            if ours.clone().count() == self.lost_spots.len() { Vec::new() } else { ours.map(|(_, m, p)| (*m, *p)).collect() }
        };
        if !lost.is_empty() {
            self.lost_spots = lost;
            let data = self.data.clone();
            self.dead_ends = data
                .quests
                .quests
                .values()
                .filter(|t| self.wanted(t) && !comes_first(t.id))
                .filter(|t| self.all_lost(&starters(t)) || self.needs_lost(t, None))
                .map(|t| t.id)
                .collect();
        }
        if self.lost_spots.is_empty() {
            return;
        }
        let under_way = |quest: u32| world.quest(quest).is_some_and(in_progress);
        let mut closed: HashSet<u32> = self.dead_ends.iter().copied().filter(|q| !under_way(*q)).collect();
        for q in world.quests.values().filter(|q| in_progress(q) && !comes_first(q.quest_id)) {
            if self.data.quests.get(q.quest_id).is_some_and(|t| self.needs_lost(t, Some((world, q)))) {
                closed.insert(q.quest_id);
            }
        }
        self.closed = closed;
    }

    /// Whether `t` needs something no way leads to: whom to hand it in to, what to kill or who drops what to bring, and
    /// under way (`now`) whoever its step is about.
    fn needs_lost(&self, t: &QuestTemplate, now: Option<(&World, &QuestEntry)>) -> bool {
        let s = &t.script;
        let hand_in: Vec<u32> = s.reward_npcs.iter().chain(&s.end_npcs).copied().collect();
        if self.all_lost(&hand_in) && !(t.can_report && t.reward_choices(self.reward_group) == 0) {
            return true;
        }
        if now.is_some_and(|(_, q)| q.status == quest_status::REWARD) {
            return false;
        }
        let to_kill = |k: &aion_data::QuestKill| now.is_none_or(|(_, q)| k.left(q.vars) > 0);
        if t.kills.iter().any(|k| to_kill(k) && self.all_lost(&k.npc_ids)) {
            return true;
        }
        let to_bring = |item: u32, count: u32| now.is_none_or(|(world, _)| world.item_count(item) < count as u64);
        let droppers = |item: u32| -> Vec<u32> { t.drops.iter().filter(|d| d.item == item).map(|d| d.npc).collect() };
        if t.collect.iter().any(|&(item, count)| to_bring(item, count) && self.all_lost(&droppers(item))) {
            return true;
        }
        // (kills first: they may take the step past that NPC)
        now.is_some_and(|(_, q)| {
            let hinted: Vec<u32> = s.npc_vars.iter().filter(|(_, v)| v.iter().any(|&step| q.at_step(step))).map(|(n, _)| *n).collect();
            !t.kills.iter().any(|k| k.counts_now(t.data_driven, q.var(0)) && k.left(q.vars) > 0) && self.all_lost(&hinted)
        })
    }

    /// Whether no way leads to any spawn spot of any of `npcs`, on any map. (Not when we don't know where one is.)
    fn all_lost(&self, npcs: &[u32]) -> bool {
        !npcs.is_empty() && npcs.iter().all(|&n| self.npc_lost(n, None))
    }

    /// Whether no way leads to any of `npc`'s spawn spots, on `map` or anywhere.
    fn npc_lost(&self, npc: u32, map: Option<u32>) -> bool {
        if self.lost_spots.is_empty() {
            return false;
        }
        let mut spots = self.data.quests.spawns.get(&npc).into_iter().flatten().filter(|s| map.is_none_or(|m| s.map_id == m)).peekable();
        spots.peek().is_some() && spots.all(|s| self.no_way_to(s.map_id, &spot_position(s)))
    }

    /// Whether `p` is a spot no way leads to (`no_way_from`).
    pub fn no_way_to(&self, map: u32, p: &Position) -> bool {
        self.lost_spots.iter().any(|(m, s)| *m == map && s.distance(p) < AT_SPOT)
    }

    /// Up to `n` spawn spots from all over `map`.
    pub fn spawns_across(&self, map: u32, n: usize) -> Vec<Position> {
        let mut all: Vec<Position> = self.data.quests.spawns.values().flatten().filter(|s| s.map_id == map).map(spot_position).collect();
        all.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)).then(a.z.total_cmp(&b.z)));
        let step = all.len().div_ceil(n.max(1)).max(1);
        all.into_iter().step_by(step).collect()
    }

    /// Where teleports and portals put somebody down on `map`.
    pub fn landings(&self, map: u32) -> Vec<Position> {
        let t = &self.data.travel;
        t.teleport_locations.values().chain(t.portal_locations.values()).filter(|p| p.map_id == map).map(|p| Position { x: p.x, y: p.y, z: p.z, heading: 0 }).collect()
    }

    /// Out of reach was judged from a spot cut off from the rest of the map: forget unreachable
    /// spots, NPCs given up on and shelved quests. (Not `no_ways`: those were judged from the main ground.)
    pub fn forget_unreachable(&mut self) {
        self.bad_spots.clear();
        self.no_way.clear();
        self.unreached_times.clear();
        self.dropped.clear();
        self.out_of_reach.clear();
        self.shelved.clear();
        self.failures.clear();
        for a in self.attempts.values_mut() {
            a.tried_npcs.clear();
            a.unreached.clear();
        }
    }

    /// No way to this NPC from around here, at any of its spots (a teleporter: other ways are looked for).
    fn cut_off(&self, world: &World, npc: u32) -> bool {
        self.bad_spots.iter().any(|(n, _, j)| *n == npc && j.holds(world)) && self.spot_on_map(world, npc).is_none()
    }

    fn spot_on_map(&self, world: &World, npc: u32) -> Option<Position> {
        let bad = |p: &Position| self.bad_spots.iter().any(|(_, b, j)| b.distance(p) < 5.0 && j.holds(world));
        self.data
            .quests
            .spots(npc, world.world_id)
            .map(spot_position)
            .filter(|p| !bad(p) && !self.no_way_to(world.world_id, p))
            .min_by(|a, b| a.distance(&world.position).total_cmp(&b.distance(&world.position)))
    }

    /// A use of quest object `object_id` (at `position`) for `quest`.
    pub fn object_used(&mut self, world: &World, quest: u32, object_id: u32, position: Position) {
        let a = self.attempts_of(world, quest);
        let e = a.objects.entry(object_id).or_insert((0, position));
        e.0 += 1;
        if e.0 == OBJECT_TRIES {
            debug!(quest, object_id, "object used {OBJECT_TRIES} times without progress: trying another one");
        }
    }

    /// Object instances (id, position) the quest's current step has used up.
    fn worn_objects(&self, world: &World, quest: u32) -> Vec<(u32, Position)> {
        let Some(q) = world.quest(quest) else { return Vec::new() };
        let key = attempts_key(q);
        self.attempts
            .get(&quest)
            .filter(|a| a.key == key)
            .map(|a| a.objects.iter().filter(|(_, (n, _))| *n >= OBJECT_TRIES).map(|(id, (_, p))| (*id, *p)).collect())
            .unwrap_or_default()
    }

    /// `locate` for a quest: object instances used up at this step are skipped, along with spawn
    /// spots where they stand.
    pub fn locate_for(&self, world: &World, quest: u32, npc: u32) -> Option<Location> {
        let worn = self.worn_objects(world, quest);
        if worn.is_empty() {
            return self.locate(world, npc);
        }
        let near_worn = |p: &Position| worn.iter().any(|(_, w)| w.distance(p) < 5.0);
        if let Some(n) = world.nearest_with_template(&[npc], 150.0, &|n| !n.dead && !worn.iter().any(|(id, _)| *id == n.info.object_id)) {
            return Some(Location::Visible { object_id: n.info.object_id, position: n.position });
        }
        let me = world.position;
        self.data
            .quests
            .spots(npc, world.world_id)
            .map(|s| Position { x: s.x, y: s.y, z: s.z, heading: 0 })
            .filter(|p| !near_worn(p) && p.distance(&me) > 10.0)
            .min_by(|a, b| a.distance(&me).total_cmp(&b.distance(&me)))
            .map(Location::Spot)
    }

    /// The visible NPC (or gatherable), its nearest spawn spot on this map, or the way to its map.
    pub fn locate(&self, world: &World, npc: u32) -> Option<Location> {
        // (in sight, but no way there: 798200 down in its crater)
        if let Some(n) = world.nearest_with_template(&[npc], 150.0, &|n| !n.dead && !self.no_way_to(world.world_id, &n.position)) {
            return Some(Location::Visible { object_id: n.info.object_id, position: n.position });
        }
        if let Some((&object_id, &(_, position))) =
            world.gatherables.iter().filter(|(_, (t, _))| *t == npc).min_by(|a, b| a.1 .1.distance(&world.position).total_cmp(&b.1 .1.distance(&world.position)))
        {
            return Some(Location::Visible { object_id, position });
        }
        if let Some(p) = self.spot_on_map(world, npc) {
            return Some(Location::Spot(p));
        }
        let maps: Vec<u32> = self.data.quests.spawns.get(&npc).into_iter().flatten().filter(|s| !self.no_way_to(s.map_id, &spot_position(s))).map(|s| s.map_id).collect();
        self.route(world, &maps).map(|(npc, hop)| Location::Travel { npc, hop })
    }

    fn located(&self, world: &World, npcs: &[u32]) -> bool {
        npcs.iter().any(|&n| self.locate(world, n).is_some())
    }

    /// Nearest located NPC from the groups, in order of preference; NPCs on other maps only when
    /// none of the group is on this one.
    pub fn nearest_npc(&self, world: &World, groups: &[&[u32]], skip: &[u32]) -> Option<u32> {
        for group in groups {
            let best = group
                .iter()
                .filter(|n| !skip.contains(n))
                .filter_map(|&n| self.locate(world, n).map(|l| (n, l.cost(&world.position))))
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((n, _)) = best {
                return Some(n);
            }
        }
        None
    }

    /// Picks the next thing to do: hand in finished quests, advance started ones (campaign
    /// first when both are wanted), else pick up an available quest on this map.
    pub fn next_task(&mut self, world: &World) -> Option<Task> {
        self.sync_no_ways(world);
        let task = self.pick_task(world).or_else(|| self.leave_task(world));
        self.note_rare(world, task.as_ref());
        task
    }

    /// Remembers that `task`'s monster has only a spawn spot or two here and we are at one, for
    /// `failed` to wait for it. The clock starts anew after one was alive in sight.
    fn note_rare(&mut self, world: &World, task: Option<&Task>) {
        let rare = match task {
            Some(Task::Kill { quest, npcs }) if !self.data.travel.is_instance(world.world_id) => {
                let spots: Vec<Position> =
                    npcs.iter().flat_map(|&n| self.data.quests.spots(n, world.world_id)).map(|s| Position { x: s.x, y: s.y, z: s.z, heading: 0 }).collect();
                (spots.len() <= RARE_SPOTS && spots.iter().any(|p| p.distance(&world.position) <= RARE_NEAR)).then_some((*quest, npcs))
            }
            _ => None,
        };
        // (alive in sight and still no target: too high a level, out of reach; that counts)
        self.rare = rare
            .filter(|(_, npcs)| world.nearest_with_template(npcs, RARE_NEAR, &|n| !n.dead).is_none())
            .map(|(quest, _)| self.rare.filter(|(q, _)| *q == quest).unwrap_or_else(|| (quest, Instant::now())));
    }

    /// Nothing to do, alone, on a map far above our level (`FAR_ABOVE`): to the one of
    /// our race's that suits our level best (2026-12-23: 541, level 23, stood in Beluslan,
    /// levels 37-44, run after run). `None` when we can't pay the way (`fare_short`).
    fn leave_task(&mut self, world: &World) -> Option<Task> {
        let level = world.stats.level.min(255) as u8;
        let alone = world.group.is_none() && self.stay.is_none() && self.unlock.is_empty();
        let far_above = self.map_levels.get(&world.world_id).is_some_and(|&l| l > level.saturating_add(FAR_ABOVE));
        // (`fastest` has nothing here, not even to hunt: a capital, say. To a map with something to hunt)
        let idle = self.focus == QuestFocus::Fastest
            && level > 9
            && !self.data.travel.is_instance(world.world_id)
            && !world.exp.is_some_and(|(shown, need)| need > 0 && shown >= need)
            && !self.hunting_maps(level).contains(&world.world_id);
        if !alone || !(far_above || idle) {
            return None;
        }
        if self.leaving.is_some_and(|t| (LEAVE_FOR..LEAVE_AGAIN).contains(&t.elapsed())) {
            return None;
        }
        let ours = if self.elyos() { 21 } else { 22 };
        let hunting = if far_above { None } else { Some(self.hunting_maps(level)) };
        // the one whose monsters are nearest to our level, then the shortest way (not the one with
        // hunting spots: at level 23 no map of ours has any, quests are what there is to do)
        let (_, _, map) = self
            .map_levels
            .iter()
            .filter(|(map, l)| **map / 10_000_000 == ours && **l <= level.saturating_add(FAR_ABOVE))
            .filter(|(map, _)| hunting.as_ref().is_none_or(|h| h.contains(map)))
            .filter_map(|(&map, &l)| Some((l.abs_diff(level), self.hops_to(world, map)?, map)))
            .min()?;
        let (npc, hop) = self.route(world, &[map])?;
        if self.leaving.is_none_or(|t| t.elapsed() >= LEAVE_AGAIN) {
            info!(from = world.world_id, to = map, level, far_above, "nothing to do on this map: leaving it");
            self.leaving = Some(Instant::now());
        }
        // (`failed(0, …)` is for hunting spots)
        self.last_grind = None;
        Some(Task::Travel { quest: 0, npc, hop })
    }

    /// Our open maps with something to hunt at `level`.
    fn hunting_maps(&mut self, level: u8) -> Vec<u32> {
        if self.hunting_maps.as_ref().is_none_or(|(l, _)| *l != level) {
            let maps = self.map_levels.keys().copied().filter(|m| !xp::grind_spots(&self.data, *m, level, false).is_empty()).collect();
            self.hunting_maps = Some((level, maps));
        }
        self.hunting_maps.as_ref().map(|(_, m)| m.clone()).unwrap_or_default()
    }

    /// The least kinah that takes us off this map, when we haven't got it: every way out open to us
    /// costs more than we have (2026-12-23: 541 with 1154 kinah in Beluslan, the cheapest teleport
    /// 2500; 563 with 129 in Pernon, 500). `None` in an instance, or without any way out at all.
    pub fn fare_short(&self, world: &World) -> Option<u64> {
        if self.data.travel.is_instance(world.world_id) {
            return None;
        }
        self.fare_off(world, world.world_id).filter(|fare| *fare > world.item_count(KINAH))
    }

    /// What the cheapest way off `map` open to us costs.
    fn fare_off(&self, world: &World, map: u32) -> Option<u64> {
        let level = world.stats.level.min(255) as u8;
        self
            .edges
            .get(&map)?
            .iter()
            .filter(|e| e.instance.is_none() && e.to_map != map && level >= e.min_level && quest_open(world, &e.quest_reqs) && !self.hop_refused(e.npc, e.hop))
            .map(|e| world.service_price(e.price as u64))
            .min()
    }

    /// In an instance: what our quests in progress want in here, before anything outside (we may
    /// not get back in for hours; 2026-12-23: 540's campaign quest took over inside the Fire Temple,
    /// and it left with the group without the word with 1469's NPC, a few metres away).
    fn instance_task(&mut self, world: &World) -> Option<Task> {
        if !self.data.travel.is_instance(world.world_id) {
            return None;
        }
        let mut active: Vec<(QuestEntry, bool)> = world
            .quests
            .values()
            .filter(|q| in_progress(q) && !self.shelved(q.quest_id) && !self.held(world, q.quest_id))
            .filter_map(|q| self.data.quests.get(q.quest_id).filter(|t| self.wanted(t) && !self.outgrown(world, t)).map(|t| (*q, t.is_campaign())))
            .collect();
        active.sort_by_key(|(q, campaign)| (!campaign, q.quest_id));
        active.into_iter().find_map(|(q, _)| self.active_task(world, &q).filter(|t| self.is_here(world, t)))
    }

    /// Whether the NPCs `task` is about are on this map.
    fn is_here(&self, world: &World, task: &Task) -> bool {
        let here = |n: &u32| matches!(self.locate(world, *n), Some(Location::Visible { .. } | Location::Spot(_)));
        match task {
            Task::Talk { npc, .. } | Task::Approach { npc, .. } => here(npc),
            Task::Kill { npcs, .. } | Task::Use { npcs, .. } | Task::Gather { npcs, .. } => npcs.iter().any(here),
            _ => false,
        }
    }

    fn pick_task(&mut self, world: &World) -> Option<Task> {
        self.note_offers(world);
        let now = Instant::now();
        self.shelved.retain(|_, until| *until > now);
        self.holds.retain(|_, until| *until > now);
        self.release_level_holds(world.stats.level.min(255) as u8);
        self.note_needed(world);
        self.gear_ready = false;
        // somebody is following us: anything else would lose them (2026-12-23: 505 led 24053's
        // survivor off on a flight transport every 80 s, for 49 min)
        if let Some(task) = self.escort_in_progress(world) {
            return Some(task);
        }
        // the way to the player leading us is shut by a quest: that quest, nothing else
        if !self.unlock.is_empty() {
            let opens = self.unlock.clone();
            return self.unlock_task(world, &opens);
        }
        // Ascension and the Abyss entry quests before work orders: GM-leveled bots start in the
        // capitals, where their craft's master is, and did orders all run long (2026-11-15)
        if let Some(task) = self.first_comer_task(world, |q| ASCENSION.contains(&q)) {
            return Some(task);
        }
        if let Some(task) = self.instance_task(world) {
            return Some(task);
        }
        // under-geared: gear before anything else, whatever the focus (TODO 36)
        if let Some(task) = self.gear_task(world) {
            return Some(task);
        }
        if let Some(task) = self.first_comer_task(world, |_| true) {
            return Some(task);
        }
        if let Some(task) = self.work_order_task(world) {
            return Some(task);
        }
        if self.focus == QuestFocus::CampaignFirst {
            return self.campaign_first_task(world);
        }
        if self.focus == QuestFocus::Fastest {
            return self.fastest_task(world);
        }
        let mut active: Vec<(QuestEntry, bool)> = world
            .quests
            .values()
            .filter(|q| matches!(q.status, quest_status::START | quest_status::REWARD))
            .filter(|q| !self.shelved(q.quest_id) && !self.held(world, q.quest_id))
            .filter_map(|q| self.data.quests.get(q.quest_id).filter(|t| self.wanted(t)).map(|t| (*q, t.is_campaign())))
            .collect();
        active.sort_by_key(|(q, campaign)| (rank(q.quest_id), q.status != quest_status::REWARD, !campaign, q.quest_id));
        // quests fitting our level first (started, then a new one), outleveled ones after
        let (fit, old): (Vec<_>, Vec<_>) = active.into_iter().partition(|(q, _)| self.fits(world, q.quest_id));
        if let Some(task) = self.first_active(world, fit.iter().map(|(q, _)| *q)) {
            return Some(task);
        }
        let pick = self.pick_up(world, |t| !t.is_campaign(), |_| true);
        if pick.as_ref().is_some_and(|t| self.fits(world, t.quest())) {
            return pick;
        }
        self.first_active(world, old.iter().map(|(q, _)| *q)).or(pick)
    }

    /// While under-geared: the next step towards a campaign or dark blue quest that gives gear
    /// better than ours, or towards one that has to come before it (`steps_to`). In progress first
    /// (what we are at, hand-ins, the fewest quests to go), then the nearest to pick up, then the
    /// map whose campaign has to open first. Shelved, held and too often given up ones are out, so
    /// a quest we can't do doesn't keep us from the rest.
    fn gear_task(&mut self, world: &World) -> Option<Task> {
        self.gear_steps.clear();
        if !self.under_geared || self.gear_upgrades.is_empty() {
            return None;
        }
        let level = world.stats.level.min(255) as u8;
        if level != self.gear_level {
            self.gear_level = level;
            self.give_ups.clear();
        }
        // quest to work on → how many are left to the gear (one several others wait for counts for each)
        let mut steps: HashMap<u32, usize> = HashMap::new();
        for &id in &self.gear_quests {
            let Some(t) = self.data.quests.get(id) else { continue };
            if world.is_completed(id) || !t.reward_item_ids(self.reward_group).any(|i| self.gear_upgrades.contains(&i)) {
                continue;
            }
            let Some(way) = self.steps_to(world, id, &mut Vec::new()) else { continue };
            for &step in &way.now {
                let left = steps.entry(step).or_insert(way.quests);
                *left = (*left).min(way.quests);
            }
        }
        if steps.is_empty() {
            return None;
        }
        let data = self.data.clone();
        let gap = |id: u32| data.quests.get(id).map_or(0, |t| level.saturating_sub(t.min_level));
        let mut active: Vec<QuestEntry> = steps.keys().filter_map(|id| world.quest(*id)).filter(|q| in_progress(q)).copied().collect();
        active.sort_by_key(|q| (self.gear_choice != Some(q.quest_id), q.status != quest_status::REWARD, steps[&q.quest_id], gap(q.quest_id), q.quest_id));
        let mut open: Vec<u32> = steps.keys().copied().filter(|id| !world.quest(*id).is_some_and(in_progress)).collect();
        open.sort_unstable();
        self.gear_steps = steps.keys().copied().collect();

        let mut task = self.first_active(world, active.into_iter());
        if task.is_none() {
            // (here before elsewhere, not `pick_up`: that weighs levels, and between two outleveled
            // quests on two maps it could turn round at each)
            let allowed = |t: &QuestTemplate| open.contains(&t.id);
            task = self.offer(world, &|_| false, &allowed).or_else(|| self.world_offer(world, allowed).map(|(t, _, _)| t));
        }
        if task.is_none() {
            task = self.enter_map_task(world, &open);
        }
        let quest = task.as_ref()?.quest();
        if self.gear_choice != Some(quest) {
            info!(quest, name = self.name(quest), quests_to_go = steps.get(&quest).copied().unwrap_or(1), level_gap = gap(quest), "under-geared: a gear quest first");
            self.gear_choice = Some(quest);
        }
        self.gear_ready = true;
        task
    }

    /// What can be worked on now towards `quest`: itself when it is in progress or may start,
    /// else what is missing before it, from its `<start_conditions>` and from the quests its
    /// handler waits for (`QuestScript::pre_quests`: most missions). `None` when the way is shut:
    /// a quest on it is not for us, above our level, shelved, held, or beyond the bot.
    /// `path`: the quests we came from.
    fn steps_to(&self, world: &World, quest: u32, path: &mut Vec<u32>) -> Option<GearWay> {
        if path.contains(&quest) || self.shelved(quest) || self.held(world, quest) || self.give_ups.get(&quest).is_some_and(|n| *n >= GEAR_GIVE_UPS)
            || self.out_of_reach.get(&quest).is_some_and(|(_, n)| *n >= GEAR_GIVE_UPS)
        {
            return None;
        }
        let itself = GearWay { now: vec![quest], quests: 1 };
        if world.quest(quest).is_some_and(in_progress) {
            return Some(itself);
        }
        let t = self.data.quests.get(quest)?;
        if !self.gear_ways.contains(&quest) || !self.wanted(t) || !level_ok(t, world.stats.level.min(255) as u8) {
            return None;
        }
        let missing = |quests: &[u32]| -> Vec<u32> { quests.iter().copied().filter(|q| !world.is_completed(*q)).collect() };
        let mut way = GearWay { now: Vec::new(), quests: 1 };
        path.push(quest);
        let mut all_of = |quests: Vec<u32>| -> Option<GearWay> {
            let mut sum = GearWay { now: Vec::new(), quests: 0 };
            for q in quests {
                sum.add(self.steps_to(world, q, path)?);
            }
            Some(sum)
        };
        let before = all_of(missing(&t.script.pre_quests));
        // of the blocks with `<finished>` one is enough: the one with the fewest quests to go
        // (all else a block asks for must hold already)
        let (either, must): (Vec<_>, Vec<_>) = t.start_conditions.iter().partition(|c| c.is_optional());
        let conditions = if !must.iter().all(|c| c.check(&|q| start_progress(&self.data, world, q))) {
            None
        } else if either.is_empty() || either.iter().any(|c| c.check(&|q| start_progress(&self.data, world, q))) {
            Some(GearWay { now: Vec::new(), quests: 0 })
        } else {
            either
                .iter()
                .filter(|c| c.check(&|q| if c.finished.contains(&q) { QuestProgress::Complete } else { start_progress(&self.data, world, q) }))
                .filter_map(|c| all_of(missing(&c.finished)))
                .min_by_key(|w| w.quests)
        };
        path.pop();
        way.add(before?);
        way.add(conditions?);
        Some(if way.now.is_empty() { itself } else { way })
    }

    /// The way to the map of one of `quests` that the server starts on entering it
    /// (`QuestScript::starts_on_enter`). On that map already without it: shelved, or we would leave
    /// for something else and come back for it over and over.
    fn enter_map_task(&mut self, world: &World, quests: &[u32]) -> Option<Task> {
        for &quest in quests {
            let Some(t) = self.data.quests.get(quest).filter(|t| t.script.starts_on_enter) else { continue };
            let maps: Vec<u32> = t.script.talk_npcs.iter().filter_map(|n| self.data.quests.spawns.get(n)).flatten().map(|s| s.map_id).collect();
            if maps.contains(&world.world_id) {
                // (the list of quests here comes after entering: until then the quest may too)
                if world.nearby_quests_map == Some(world.world_id) {
                    self.shelve_for(quest, "entering its map didn't start it", SHELVE_LONG, false);
                }
                continue;
            }
            if let Some((npc, hop)) = self.route(world, &maps) {
                return Some(Task::Travel { quest, npc, hop });
            }
        }
        None
    }

    /// The first of `quests` (started ones) with something to do; those with nothing are shelved.
    fn first_active(&mut self, world: &World, quests: impl Iterator<Item = QuestEntry>) -> Option<Task> {
        for q in quests {
            match self.active_task(world, &q) {
                Some(task) => return Some(task),
                None => self.set_aside(q.quest_id, NOTHING_LEFT),
            }
        }
        None
    }

    /// `--quests campaign-first`: active campaign quests, then picking up a campaign quest, then
    /// active side quests (those unlocking a campaign quest first), then picking up a side quest
    /// (the same order); all of that first for quests fitting our level (`fits`), then for
    /// outleveled ones.
    fn campaign_first_task(&mut self, world: &World) -> Option<Task> {
        let unlocks = |id: u32| self.campaign_prereqs.contains(&id);
        let mut active: Vec<(QuestEntry, bool, bool)> = world
            .quests
            .values()
            .filter(|q| matches!(q.status, quest_status::START | quest_status::REWARD))
            .filter(|q| !self.shelved(q.quest_id) && !self.held(world, q.quest_id))
            .filter_map(|q| self.data.quests.get(q.quest_id).filter(|t| self.wanted(t)).map(|t| (*q, t.is_campaign(), unlocks(q.quest_id))))
            .collect();
        active.sort_by_key(|(q, campaign, unlocking)| (rank(q.quest_id), !campaign, !unlocking, q.status != quest_status::REWARD, q.quest_id));
        let (fit, old): (Vec<_>, Vec<_>) = active.into_iter().partition(|(q, _, _)| self.fits(world, q.quest_id));
        let (campaign, side): (Vec<_>, Vec<_>) = fit.into_iter().partition(|(_, c, _)| *c);
        if let Some(task) = self.first_active(world, campaign.iter().map(|(q, _, _)| *q)) {
            return Some(task);
        }
        let pick_campaign = self.pick_up(world, |t| !t.is_campaign(), |t| t.is_campaign());
        if pick_campaign.as_ref().is_some_and(|t| self.fits(world, t.quest())) {
            return pick_campaign;
        }
        if let Some(task) = self.first_active(world, side.iter().map(|(q, _, _)| *q)) {
            return Some(task);
        }
        let prereqs = self.campaign_prereqs.clone();
        let pick_side = self.pick_up(world, move |t| !prereqs.contains(&t.id), |_| true);
        if pick_side.as_ref().is_some_and(|t| self.fits(world, t.quest())) {
            return pick_side;
        }
        // nothing fits our level: outleveled quests (campaign first, as sorted), then anything
        self.first_active(world, old.iter().map(|(q, _, _)| *q)).or(pick_campaign).or(pick_side)
    }

    /// `--quests fastest`: what gives the most experience per hour. Ascension first (nothing
    /// else gains anything at the level cap before it). The campaign keeps its order: only its
    /// next step is looked at (the one `campaign-first` would take), it goes first once we are
    /// `CAMPAIGN_BEHIND` levels past it, and counts `CAMPAIGN_WEIGHT` times until then. Against
    /// it: every side quest in progress, every side quest offered on this map, the best-fitting
    /// one on another map, and the best hunting spot here. What we are doing is kept until
    /// something pays `SWITCH_GAIN` times more.
    fn fastest_task(&mut self, world: &World) -> Option<Task> {
        let data = self.data.clone();
        let level = world.stats.level.min(255) as u8;
        let pace = self.pace.unwrap_or_else(|| PaceView::prior(level));
        let mut active: Vec<(QuestEntry, bool)> = world
            .quests
            .values()
            .filter(|q| matches!(q.status, quest_status::START | quest_status::REWARD))
            .filter(|q| !self.shelved(q.quest_id) && !self.held(world, q.quest_id))
            // (a hand-in is done work: it competes whatever its level)
            .filter_map(|q| {
                let t = data.quests.get(q.quest_id).filter(|t| self.wanted(t) && (q.status == quest_status::REWARD || !self.outgrown(world, t)))?;
                Some((*q, t.is_campaign()))
            })
            .collect();
        active.sort_by_key(|(q, _)| (rank(q.quest_id), q.status != quest_status::REWARD, q.quest_id));
        // (the Abyss entry quests too: they open the Abyss whatever they pay)
        let (ascension, active): (Vec<_>, Vec<_>) = active.into_iter().partition(|(q, _)| comes_first(q.quest_id));
        if let Some(task) = self.first_active(world, ascension.iter().map(|(q, _)| *q)) {
            return Some(task);
        }
        let (campaign, side): (Vec<_>, Vec<_>) = active.into_iter().partition(|(_, c)| *c);
        // (experience per hour as weighed, the plain estimate, the task)
        let mut found: Vec<(f64, Estimate, Task)> = Vec::new();

        // the campaign's next step
        // (one out of reach waits with the outleveled ones)
        let (fit, old): (Vec<_>, Vec<_>) = campaign.into_iter().partition(|(q, _)| self.fits(world, q.quest_id) && !self.out_of_reach.contains_key(&q.quest_id));
        let mut mission = self.first_active(world, fit.iter().map(|(q, _)| *q));
        if mission.is_none() {
            let pick = self.pick_up(world, |t| !t.is_campaign(), |t| t.is_campaign());
            mission = match pick {
                Some(p) if self.fits(world, p.quest()) => Some(p),
                pick => self.first_active(world, old.iter().map(|(q, _)| *q)).or(pick),
            };
        }
        if let Some(task) = mission {
            let behind = data.quests.get(task.quest()).map_or(0, |t| level.saturating_sub(t.min_level));
            // (a mission we outleveled altogether, back in a starting zone, isn't worth dropping
            // everything for: it competes like the rest)
            let blocked = self.out_of_reach.contains_key(&task.quest());
            if (CAMPAIGN_BEHIND..=LEVEL_FIT).contains(&behind) && !blocked {
                return Some(self.choose(world, task, None));
            }
            let e = self.estimate(world, &pace, &task, 0.0);
            // (nor counts it more: level 40s spent the night of 2026-12-24 on Morheim's, levels 27-35)
            let weight = if behind > LEVEL_FIT || blocked { 1.0 } else { CAMPAIGN_WEIGHT };
            found.push((e.per_hour() * weight, e, task));
        }

        // side quests: in progress, offered here, and the best ones of every other map
        let weight = |b: &Self, quest: u32| if b.campaign_prereqs.contains(&quest) { CAMPAIGN_WEIGHT } else { 1.0 };
        for (q, _) in &side {
            match self.active_task(world, q) {
                Some(task) => {
                    let e = self.estimate(world, &pace, &task, 0.0);
                    found.push((e.per_hour() * weight(self, q.quest_id), e, task));
                }
                None => self.set_aside(q.quest_id, NOTHING_LEFT),
            }
        }
        for (_, _, quest, npc) in self.offers(world, &|_| false, &|t| !t.is_campaign() && !self.outgrown(world, t)) {
            let task = Task::Talk { quest, npc, accept: true };
            let e = self.estimate(world, &pace, &task, 0.0);
            found.push((e.per_hour() * weight(self, quest), e, task));
        }
        // (map → its best quest and what that gives, for the log)
        let mut maps: HashMap<u32, (u32, f64)> = HashMap::new();
        if let Some(f) = found.iter().max_by(|a, b| a.0.total_cmp(&b.0)) {
            maps.insert(world.world_id, (f.2.quest(), f.0));
        }
        for (task, map, hops) in self.best_offers(world) {
            // (`leg` counts two hops for the way to another map already)
            let e = self.estimate(world, &pace, &task, hops.saturating_sub(2) as f64 * xp::HOP_SECS);
            let rate = e.per_hour() * weight(self, task.quest());
            let best = maps.entry(map).or_insert((task.quest(), rate));
            if rate > best.1 {
                *best = (task.quest(), rate);
            }
            found.push((rate, e, task));
        }

        // hunting
        if let Some((e, task)) = self.grind(world, &pace) {
            found.push((e.per_hour(), e, task));
        }

        // (free to go anywhere again: on with what we had chosen before)
        if self.stay.is_none() {
            if let Some(c) = self.paused.take().filter(|c| c.since.elapsed() < COMMIT_FOR) {
                self.choice = Some(c);
            }
        }
        // what takes us to another map: until it moves on
        let committed = match self.choice.as_mut() {
            Some(c) => {
                c.arrived |= c.to == Some(world.world_id);
                c.to.is_some() && c.level == level && c.since.elapsed() < COMMIT_FOR && c.state == quest_state(world, c.quest)
            }
            None => false,
        };
        if let Some(c) = self.choice.filter(|c| committed && found.iter().all(|f| f.2.quest() != c.quest)) {
            // (no longer among its map's best)
            if let Some((task, _, hops)) = self.world_offers(world, |t| t.id == c.quest).into_iter().min_by_key(|o| o.2) {
                let e = self.estimate(world, &pace, &task, hops.saturating_sub(2) as f64 * xp::HOP_SECS);
                found.push((e.per_hour(), e, task));
            }
        }

        let best = found.iter().map(|f| f.0).fold(0.0, f64::max);
        // what we are at, unless something pays that much more
        if let Some(c) = self.choice {
            if let Some((rate, _, task)) = found.iter().find(|(_, _, t)| t.quest() == c.quest) {
                let settled = c.quest == 0 && c.level == level && c.since.elapsed() < GRIND_MIN;
                if committed || settled || rate * SWITCH_GAIN >= best {
                    let task = task.clone();
                    self.note_grind(world, &task);
                    return Some(task);
                }
            }
        }
        let i = found.iter().position(|f| f.0 >= best)?;
        let (_, e, task) = found.swap_remove(i);
        Some(self.choose(world, task, Some((e, found.len(), maps))))
    }

    /// For `--audit-xp`: at `level` with the pace of a bot nothing was measured for yet, what
    /// each quest we could start gives per hour standing at its starter (best first), and the
    /// hunting spots of the maps our race has quests on (map, spot, estimate; best first).
    pub fn xp_table(&self, level: u8) -> (Vec<(u32, Estimate)>, Vec<(u32, GrindSpot, Estimate)>) {
        let pace = PaceView::prior(level);
        let mut quests = Vec::new();
        for p in &self.pickups {
            let Some(t) = self.data.quests.get(p.quest).filter(|t| self.wanted(t)) else { continue };
            if t.min_level > level || level - t.min_level > LEVEL_FIT || (t.max_level != 0 && level > t.max_level) {
                continue;
            }
            let Some(&(npc, map)) = p.starters.first() else { continue };
            let Some(spot) = self.data.quests.spots(npc, map).next() else { continue };
            let mut world = World::new(1, map, Position { x: spot.x, y: spot.y, z: spot.z, heading: 0 });
            world.stats.level = level as _;
            quests.push((p.quest, self.estimate(&world, &pace, &Task::Talk { quest: p.quest, npc, accept: true }, 0.0)));
        }
        quests.sort_by(|a, b| b.1.per_hour().total_cmp(&a.1.per_hour()));
        // the maps our race has quests on
        let mut maps: Vec<u32> = self.pickups.iter().flat_map(|p| p.starters.iter().map(|(_, map)| *map)).collect();
        maps.sort_unstable();
        maps.dedup();
        let mut spots = Vec::new();
        for map in maps {
            for s in xp::grind_spots(&self.data, map, level, false) {
                if let Some(e) = s.estimate(&pace, &s.at) {
                    spots.push((map, s, e));
                }
            }
        }
        spots.sort_by(|a, b| b.2.per_hour().total_cmp(&a.2.per_hour()));
        (quests, spots)
    }

    /// Notes `task` as what `fastest` goes for now (`rated`: its estimate and how many others
    /// it beat, and each map's best quest with its experience per hour as weighed; `None` for a
    /// mission that had to go first).
    fn choose(&mut self, world: &World, task: Task, rated: Option<(Estimate, usize, HashMap<u32, (u32, f64)>)>) -> Task {
        let level = world.stats.level.min(255) as u8;
        let quest = task.quest();
        if self.choice.is_none_or(|c| c.quest != quest) {
            if let Some(old) = self.choice.filter(|_| rated.is_some()) {
                self.leave_choice(world, old);
            }
            match rated {
                Some((e, others, maps)) => {
                    let mut maps: Vec<_> = maps.into_iter().collect();
                    maps.sort_by(|a, b| b.1 .1.total_cmp(&a.1 .1));
                    let maps: Vec<String> = maps.iter().map(|(map, (quest, rate))| format!("{map}: {quest} {:.1}M/h", rate / 1e6)).collect();
                    info!(quest, name = self.name(quest), xp = e.xp as u64, secs = e.secs as u64, xp_per_hour = e.per_hour() as u64, others, here = world.world_id, maps = maps.join(", "), "fastest: next")
                }
                None => info!(quest, name = self.name(quest), "fastest: the campaign fell behind, it goes first"),
            }
            let to = self.goal_map(world, &task).filter(|m| *m != world.world_id);
            self.choice = Some(Choice { quest, since: Instant::now(), level, state: quest_state(world, quest), to, arrived: false });
        }
        self.note_grind(world, &task);
        task
    }

    /// Something else than `old` is chosen: for the length of a `stay` only, or, when we came to this map for `old` and
    /// got nowhere with it, for good for a while (`DROPPED_FOR`), or we would be back in a minute.
    fn leave_choice(&mut self, world: &World, old: Choice) {
        if old.quest == 0 || old.state != quest_state(world, old.quest) || self.shelved(old.quest) || self.is_done(world, old.quest) {
            return;
        }
        if self.stay.is_some() {
            self.paused.get_or_insert(old);
        } else if old.arrived && old.to == Some(world.world_id) && !self.held(world, old.quest) {
            let times = self.dropped.entry(old.quest).or_default();
            *times += 1;
            let d = (DROPPED_FOR * 2u32.pow((*times - 1).min(4))).min(LEAVE_ALONE_MAX);
            self.shelve_for(old.quest, "came here for it and got nowhere", d, false);
        }
    }

    /// The map `task` takes us to: ours when any of its NPCs is here or it names none.
    fn goal_map(&self, world: &World, task: &Task) -> Option<u32> {
        let npcs: &[u32] = match task {
            Task::Talk { npc, .. } | Task::Approach { npc, .. } => std::slice::from_ref(npc),
            Task::Kill { npcs, .. } | Task::Use { npcs, .. } | Task::Gather { npcs, .. } | Task::Buy { npcs, .. } => npcs,
            Task::Travel { npc, hop, .. } => return self.hop_map(*npc, *hop),
            _ => return Some(world.world_id),
        };
        let from = Place { map: world.world_id, at: world.position };
        let (_, spot) = self.nearest_spawned(&from, npcs)?;
        Some(spot.map)
    }

    /// Of `npcs`, the one that stands nearest to `from`; on another map only when none is on that one.
    fn nearest_spawned(&self, from: &Place, npcs: &[u32]) -> Option<(u32, Place)> {
        npcs.iter()
            .flat_map(|&n| self.data.quests.spawns.get(&n).into_iter().flatten().map(move |s| (n, Place { map: s.map_id, at: Position { x: s.x, y: s.y, z: s.z, heading: 0 } })))
            .min_by(|(_, a), (_, b)| {
                let far = |p: &Place| if p.map == from.map { (false, p.at.distance(&from.at)) } else { (true, 0.0) };
                let (a, b) = (far(a), far(b));
                a.0.cmp(&b.0).then(a.1.total_cmp(&b.1))
            })
    }

    /// Remembers a hunting spot we go for (`failed` gives it up) and claims it with the other
    /// bots, so they spread over spots (`grind`).
    fn note_grind(&mut self, world: &World, task: &Task) {
        self.last_grind = Some(task.clone()).filter(|t| t.quest() == 0);
        if let Task::Grind { at, .. } = task {
            crate::coord::COORD.claim_grind(world.world_id, at.x, at.y, world.me);
        }
    }

    /// The best hunting spot on this map, as a task; none in instances, with a full experience
    /// bar (the level cap before Ascension), or when no spot is worth the walk.
    fn grind(&mut self, world: &World, pace: &PaceView) -> Option<(Estimate, Task)> {
        if world.exp.is_some_and(|(shown, need)| need > 0 && shown >= need) {
            return None;
        }
        let level = world.stats.level.min(255) as u8;
        let key = (world.world_id, level, world.group.is_some());
        if self.grind_spots.as_ref().is_none_or(|(k, _)| *k != key) {
            self.grind_spots = Some((key, xp::grind_spots(&self.data, key.0, key.1, key.2)));
        }
        let now = Instant::now();
        self.bad_grind.retain(|(_, t)| now.duration_since(*t) < BAD_GRIND_FOR);
        self.deadly_grind.retain(|(_, t)| now.duration_since(*t) < SHELVE_LONG);
        let (_, spots) = self.grind_spots.as_ref()?;
        // a spot other bots hunt at gives each of us that much less
        let crowd = |s: &xp::GrindSpot| 1.0 + crate::coord::COORD.grind_users(world.world_id, s.at.x, s.at.y, world.me) as f64;
        spots
            .iter()
            .filter(|s| !self.bad_grind.iter().chain(&self.deadly_grind).any(|(at, _)| at.distance_2d(&s.at) < 1.0))
            .filter_map(|s| s.estimate(pace, &world.position).map(|e| (Estimate { xp: e.xp * GRIND_REAL / crowd(s), ..e }, s)))
            .max_by(|a, b| a.0.per_hour().total_cmp(&b.0.per_hour()))
            .map(|(e, s)| (e, Task::Grind { npcs: s.npcs.clone(), at: s.at }))
    }

    /// Seconds to get from `from` to `npc` (moving `from` there): the walk on the map `from` is on, and a fixed
    /// cost for changing maps; a step's cost when we don't know where it is. (Until 2026-12-26 judged from the
    /// map we really are on: 2733's giver in Reshanta cost two trips from Morheim and none from Reshanta, and bots
    /// went to and fro 800 times.)
    fn leg(&self, world: &World, pace: &PaceView, from: &mut Place, npc: u32) -> f64 {
        let mut arrival = None;
        if from.map == world.world_id {
            match self.locate(world, npc) {
                Some(Location::Visible { position, .. } | Location::Spot(position)) => {
                    let secs = pace.walk_secs(position.distance(&from.at));
                    from.at = position;
                    return secs;
                }
                Some(Location::Travel { hop: Hop::Teleporter { loc_id }, .. }) => arrival = self.data.travel.teleport_locations.get(&loc_id),
                _ => {}
            }
        }
        let map = from.map;
        let spots = |here: bool| self.data.quests.spawns.get(&npc).into_iter().flatten().filter(move |s| (s.map_id == map) == here);
        let to = |s: &aion_data::Spot| Place { map: s.map_id, at: Position { x: s.x, y: s.y, z: s.z, heading: 0 } };
        if from.map != world.world_id {
            if let Some(spot) = spots(true).map(to).min_by(|a, b| a.at.distance(&from.at).total_cmp(&b.at.distance(&from.at))) {
                let secs = pace.walk_secs(spot.at.distance(&from.at));
                *from = spot;
                return secs;
            }
        }
        // on another map: the hops, then the walk from where they leave us to the NPC, and on from
        // there (2026-11-29: a flat 180 s from wherever we stood made the quest on the other map
        // always the cheaper one; 556 teleported back and forth 173 times)
        let Some(spot) = spots(false).map(to).min_by_key(|p| p.map != world.world_id) else { return xp::STEP_SECS };
        let walk = match arrival.filter(|p| p.map_id == spot.map) {
            Some(p) => pace.walk_secs(Position { x: p.x, y: p.y, z: p.z, heading: 0 }.distance(&spot.at)),
            None => pace.walk_secs(OTHER_MAP_WALK),
        };
        *from = spot;
        2.0 * xp::HOP_SECS + walk
    }

    /// What the rest of `first`'s quest gives and takes, starting with `first` (`extra`: seconds
    /// on top, the way to another map). Experience: the reward and the kills it asks for. Time:
    /// the walks between its goals, the fights at our pace, talks, and a fixed cost for every
    /// step the data doesn't describe; the time bots measured (`Ledger`) instead, once there is one, and
    /// on top what they spend on such quests without finishing them (`Ledger::cost`).
    fn estimate(&self, world: &World, pace: &PaceView, first: &Task, extra: f64) -> Estimate {
        let quest = first.quest();
        let Some(t) = self.data.quests.get(quest) else { return Estimate { xp: 0.0, secs: extra.max(xp::STEP_SECS) } };
        let entry = world.quest(quest).filter(|q| matches!(q.status, quest_status::START | quest_status::REWARD));
        let level = world.stats.level.min(255) as u8;
        let multi = aion_data::xp::map_multiplier(None);
        let mut from = Place { map: world.world_id, at: world.position };
        let mut gain = t.reward_exp as f64;
        // the way to the first goal
        let way = extra
            + match first {
                Task::Talk { npc, .. } | Task::Approach { npc, .. } => self.leg(world, pace, &mut from, *npc),
                Task::Kill { npcs, .. } | Task::Use { npcs, .. } | Task::Gather { npcs, .. } | Task::Buy { npcs, .. } => {
                    // (the nearest there is: 2733's first seller stands nowhere, and the way to one cost nothing)
                    let npc = self.nearest_spawned(&from, npcs).map(|(n, _)| n).or(npcs.first().copied());
                    npc.map_or(xp::STEP_SECS, |n| self.leg(world, pace, &mut from, n))
                }
                Task::Visit { at, .. } | Task::Escort { to: at, .. } => {
                    let secs = pace.walk_secs(at.distance(&from.at));
                    from.at = *at;
                    secs
                }
                Task::Travel { .. } => 2.0 * xp::HOP_SECS,
                _ => xp::STEP_SECS,
            };
        if entry.is_some_and(|q| q.status == quest_status::REWARD) {
            return Estimate { xp: gain, secs: (way + xp::TALK_SECS).max(xp::TALK_SECS) };
        }
        let mut secs = 0.0;
        // what the talks, kills and drops take at the very least: measured times below that are none
        let mut least = 3.0 * (1 + entry.is_none() as usize) as f64;
        let fight = |b: &Self, from: &mut Place, npc: u32, kills: f64| {
            let Some(n) = b.data.quests.npc(npc) else { return (0.0, kills * xp::STEP_SECS) };
            let walk = b.leg(world, pace, from, npc);
            (kills * aion_data::xp::kill_xp(n, level, multi) as f64, walk + kills * pace.kill_secs(n.max_hp as f32))
        };
        for k in &t.kills {
            // data-driven: earlier steps' kills are behind us, later ones still all to do (TODO 34.5)
            let left = match entry {
                None => k.count,
                Some(q) if t.data_driven && k.step < q.var(0) => 0,
                Some(q) if t.data_driven && k.step > q.var(0) => k.count,
                Some(q) => k.left(q.vars),
            } as f64;
            let Some(&npc) = k.npc_ids.iter().find(|n| self.data.quests.npc(**n).is_some()) else { continue };
            if left > 0.0 {
                let (x, s) = fight(self, &mut from, npc, left);
                least += 5.0 * left;
                gain += x;
                secs += s;
            }
        }
        for (item, count) in t.collect.iter().copied().chain(t.step_items.iter().map(|&i| (i, 1))) {
            let have: u64 = world.inventory.values().filter(|(id, _)| *id == item).map(|(_, n)| *n).sum();
            let missing = (count as u64).saturating_sub(have) as f64;
            if missing == 0.0 {
                continue;
            }
            match t.drops.iter().find(|d| d.item == item) {
                Some(d) => {
                    let (x, s) = fight(self, &mut from, d.npc, missing * 100.0 / d.chance.max(1) as f64);
                    least += 2.5 * missing;
                    gain += x;
                    secs += s;
                }
                // gathered, bought or crafted: a step each; from nowhere we know (a rare drop, a
                // boss, another quest): a long search
                None if q_known_source(&self.data, item) => secs += missing.min(10.0) * xp::STEP_SECS,
                None => secs += xp::UNKNOWN_ITEM_SECS,
            }
        }
        let s = &t.script;
        // the NPCs it sends us to: all but the one we go to first and those whose steps are behind us
        let first_npc = match first {
            Task::Talk { npc, .. } | Task::Approach { npc, .. } => Some(*npc),
            _ => None,
        };
        let step = entry.map_or(0, |q| q.var(0));
        let behind = |npc: u32| s.npc_vars.iter().any(|(n, vars)| *n == npc && !vars.is_empty() && vars.iter().all(|v| *v < step));
        for &npc in s.talk_npcs.iter().filter(|n| Some(**n) != first_npc && !behind(**n)) {
            secs += self.leg(world, pace, &mut from, npc) + xp::TALK_SECS;
        }
        secs += xp::TALK_SECS * (1 + entry.is_none() as usize) as f64;
        secs += xp::STEP_SECS * (s.use_items.len() + s.zones.len() + s.get_items.len() + s.skills.len() + s.rings.len() + s.windstreams.len()) as f64;
        // the handler's steps still ahead, whatever they are
        secs += xp::STEP_SECS * s.max_step.unwrap_or(0).saturating_sub(step) as f64;
        if let Some(&end) = s.end_npcs.first().or(s.reward_npcs.first()) {
            secs += self.leg(world, pace, &mut from, end);
        }
        let ledger = self.ledger.lock().unwrap();
        secs = match entry {
            None => ledger.cost(quest, least, secs),
            // (under way: the part still ahead, at least; 1469 was rated at 864 s against a median of
            // 3050 and drove the groups for 262 bot-minutes, 2026-12-25)
            Some(q) => {
                let ahead = share_left(t, q).max(0.1);
                ledger.cost(quest, least, secs / ahead) * ahead
            }
        };
        if ledger.hopeless(quest) || t.is_campaign() && self.out_of_reach.contains_key(&quest) {
            gain *= 0.25;
        }
        Estimate { xp: gain, secs: (way + secs).max(20.0) }
    }

    /// A quest to pick up: one offered on this map (`offer`) if it fits our level; else the one
    /// fitting best on another map we can get to (`world_offer`); else whatever this map offers.
    fn pick_up(&self, world: &World, later: impl Fn(&QuestTemplate) -> bool, allowed: impl Fn(&QuestTemplate) -> bool) -> Option<Task> {
        let level = world.stats.level.min(255) as u8;
        let gap = |task: &Task| self.data.quests.get(task.quest()).map_or(0, |t| level.saturating_sub(t.min_level));
        let here = self.offer(world, &later, &allowed);
        if here.as_ref().is_some_and(|t| gap(t) <= LEVEL_FIT) {
            return here;
        }
        match (self.world_offer(world, &allowed), here) {
            (Some((far, map, hops)), here) if here.as_ref().is_none_or(|h| gap(&far) < gap(h)) => {
                if let Task::Talk { quest, npc, .. } = &far {
                    // (a follower works its goal out anew every turn: 1455 lines in 76 min)
                    tracing::trace!(quest, name = self.name(*quest), npc, map, hops, level_gap = gap(&far), "picking up a quest on another map");
                }
                Some(far)
            }
            (_, here) => here,
        }
    }

    /// The quest to pick up on another map: of those `allowed` that we may start (level, race,
    /// class, prerequisites done) and can do, the ones within `LEVEL_FIT` levels of ours first,
    /// then the fewest map changes away, then the closest to our level. Returns the task, the
    /// starter's map and the hops to it.
    fn world_offer(&self, world: &World, allowed: impl Fn(&QuestTemplate) -> bool) -> Option<(Task, u32, u32)> {
        let level = world.stats.level.min(255) as u8;
        self.world_offers(world, allowed)
            .into_iter()
            .min_by_key(|(task, _, hops)| {
                let gap = self.data.quests.get(task.quest()).map_or(0, |t| level.saturating_sub(t.min_level));
                (gap > LEVEL_FIT, *hops, gap, task.quest())
            })
    }

    /// For `fastest`: of every other map we can get to, the `OFFERS_PER_MAP` side quests with the most
    /// experience, those that fit our level first. Not of maps far above our level (`leave_task`
    /// would turn round there), nor of those that draw us only later (`DRAWN_FROM`).
    fn best_offers(&self, world: &World) -> Vec<(Task, u32, u32)> {
        let level = world.stats.level.min(255) as u8;
        let early = |map: u32| self.map_levels.get(&map).is_some_and(|&l| l > level.saturating_add(FAR_ABOVE));
        let mut offers = self.world_offers(world, |t| !t.is_campaign() && !self.outgrown(world, t));
        offers.retain(|(_, map, _)| !early(*map));
        offers.sort_by_key(|(task, map, _)| {
            let exp = self.data.quests.get(task.quest()).map_or(0, |t| t.reward_exp);
            (!self.fits(world, task.quest()), std::cmp::Reverse(exp), task.quest(), *map)
        });
        let mut taken: HashMap<u32, usize> = HashMap::new();
        offers.retain(|(_, map, _)| {
            let n = taken.entry(*map).or_default();
            *n += 1;
            *n <= OFFERS_PER_MAP
        });
        offers
    }

    /// Every quest to pick up on another map we can get to, of those `allowed` that we may start and
    /// can do: the task, the starter's map and the hops to it.
    fn world_offers(&self, world: &World, allowed: impl Fn(&QuestTemplate) -> bool) -> Vec<(Task, u32, u32)> {
        let level = world.stats.level.min(255) as u8;
        let mut hops: HashMap<u32, Option<u32>> = HashMap::new();
        let mut found = Vec::new();
        let in_log = self.quests_in_log(world);
        for p in &self.pickups {
            if p.min_level > level || (p.max_level != 0 && level > p.max_level) {
                continue;
            }
            let id = p.quest;
            if self.shelved(id) || self.is_done(world, id) || world.quest(id).is_some_and(|q| q.status != quest_status::NONE && q.status != quest_status::LOCKED) {
                continue;
            }
            if self.held(world, id) {
                continue;
            }
            let Some(t) = self.data.quests.get(id).filter(|t| self.wanted(t) && allowed(t) && Self::log_has_room(t, in_log)) else { continue };
            if !startable(&self.data, world, t) || self.gathering_beyond_us(world, t) || not_yet(id, 0, level) {
                continue;
            }
            let tried = self.attempts.get(&id).map(|a| a.skip(world)).unwrap_or_default();
            for &(npc, map) in p.starters.iter().filter(|(n, m)| *m != world.world_id && !tried.contains(n) && !self.not_offered.contains_key(&(id, *m)) && !self.npc_lost(*n, Some(*m))) {
                let Some(n) = *hops.entry(map).or_insert_with(|| self.hops_to(world, map)) else { continue };
                found.push((Task::Talk { quest: id, npc, accept: true }, map, n));
            }
        }
        found
    }

    /// Picks up a quest from the server's list of quests startable on this map: among those
    /// `allowed`, the ones `later` says false for first, then the nearest.
    fn offer(&self, world: &World, later: &impl Fn(&QuestTemplate) -> bool, allowed: &impl Fn(&QuestTemplate) -> bool) -> Option<Task> {
        let mut offers = self.offers(world, later, allowed);
        offers.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        offers.first().map(|&(_, _, quest, npc)| Task::Talk { quest, npc, accept: true })
    }

    /// Every quest of the server's list for this map that we could pick up: `(later, distance to
    /// its nearest starter, quest, starter)`.
    fn offers(&self, world: &World, later: &impl Fn(&QuestTemplate) -> bool, allowed: &impl Fn(&QuestTemplate) -> bool) -> Vec<(bool, f32, u32, u32)> {
        let mut offers: Vec<(bool, f32, u32, u32)> = Vec::new();
        let in_log = self.quests_in_log(world);
        for &(id, available) in &world.nearby_quests {
            if !available || self.shelved(id) || self.is_done(world, id) || self.held(world, id) || not_yet(id, 0, world.stats.level.min(255) as u8) {
                continue;
            }
            if world.quest(id).is_some_and(|q| q.status != quest_status::NONE && q.status != quest_status::LOCKED) {
                continue;
            }
            let Some(t) = self.data.quests.get(id).filter(|t| self.wanted(t) && allowed(t) && Self::log_has_room(t, in_log) && !self.gathering_beyond_us(world, t)) else { continue };
            let starters = starters(t);
            let tried = self.attempts.get(&id).map(|a| a.skip(world)).unwrap_or_default();
            if let Some(npc) = self.nearest_npc(world, &[&starters], &tried) {
                let d = self.locate(world, npc).map(|l| l.cost(&world.position)).unwrap_or(f32::MAX);
                offers.push((later(t), d, id, npc));
            }
        }
        offers
    }

    /// The rings of `s` on this map, as a task.
    fn rings_task(&self, world: &World, quest: u32, s: &QuestScript) -> Option<Task> {
        let rings: Vec<([f32; 3], [f32; 3])> = s
            .rings
            .iter()
            .filter_map(|name| self.data.travel.rings.get(name))
            .filter(|r| r.map_id == world.world_id)
            .map(|r| (r.center, r.normal))
            .collect();
        (!rings.is_empty()).then_some(Task::Rings { quest, rings })
    }

    /// A timed quest at one of its ring steps (`QuestScript::ring_vars`): the rings, now.
    fn ring_run(&self, world: &World, q: &QuestEntry, s: &QuestScript, rings_done: bool) -> Option<Task> {
        if q.status != quest_status::START || rings_done || !s.timed() || !s.ring_vars.iter().any(|&v| q.at_step(v)) {
            return None;
        }
        let Some(Task::Rings { quest, mut rings }) = self.rings_task(world, q.quest_id, s) else { return None };
        // one ring per step, in order: from the ring of the step we are at (a run cut short
        // goes on where it stopped, the earlier rings no longer count)
        let mut steps = s.ring_vars.clone();
        steps.sort_unstable();
        if steps.len() == rings.len() {
            if let Some(k) = steps.iter().position(|&v| q.at_step(v)) {
                rings.drain(..k);
            }
        }
        Some(Task::Rings { quest, rings })
    }

    fn active_task(&mut self, world: &World, q: &QuestEntry) -> Option<Task> {
        let data = self.data.clone();
        let t = data.quests.get(q.quest_id)?;
        let s = &t.script;
        // (2333's giver, talked to without the filled bucket, wasn't tried again with it)
        if self.collect_done(world, q.quest_id) {
            let a = self.attempts(q);
            if !std::mem::replace(&mut a.had_all, true) {
                a.tried_npcs.clear();
            }
        }
        let (tried, talked, reported, visited, used_items, rings_done, ridden, cast) = {
            let a = self.attempts(q);
            (a.skip(world), a.tried_npcs.clone(), a.reported, a.visited.clone(), a.used_items.clone(), a.rings, a.windstreams.clone(), a.skills.clone())
        };
        let var0 = q.var(0);
        let hinted: Vec<u32> = s.npc_vars.iter().filter(|(_, v)| v.iter().any(|&step| q.at_step(step))).map(|(n, _)| *n).collect();
        let quest = q.quest_id;

        if q.status == quest_status::START {
            // past every step the handler knows (24014 at 6, after a SETPRO3 at 5): nothing moves
            // it on but a GM
            if let Some(last) = t.script.max_step.filter(|&last| var0 > last) {
                // one step past: the last check moved it on (`var + 1`), and an NPC whose dialog
                // checks no step may take it from there, the giver first (2501 at 3, 2026-12-14:
                // shelved an hour each time with only the hand-in left)
                // (`ReportToMany` answers nobody there: `quest_past_its_end`)
                if var0 == last + 1 && s.kind != "report_to_many" {
                    let open = |npcs: &[u32]| -> Vec<u32> { npcs.iter().copied().filter(|n| !s.npc_vars.iter().any(|(m, _)| m == n)).collect() };
                    if let Some(npc) = self.nearest_npc(world, &[&open(&s.start_npcs), &open(&s.end_npcs), &open(&s.talk_npcs)], &tried) {
                        return Some(Task::Talk { quest, npc, accept: false });
                    }
                    // no way to one of them from here, or not now (`stay`): that is no dead end (3076's
                    // giver in Theobomos, from the Abyss: shelved as a GM's case by 6 bots, 2027-01-01)
                    // (one that stands nowhere but in an instance, or where no way leads, is not waited for)
                    let comes = |n: &u32| {
                        let spots = self.data.quests.spawns.get(n).into_iter().flatten();
                        spots.into_iter().any(|p| (p.map_id == world.world_id || !self.data.travel.is_instance(p.map_id)) && !self.no_way_to(p.map_id, &spot_position(p)))
                    };
                    if open(&s.start_npcs).iter().chain(&open(&s.end_npcs)).chain(&open(&s.talk_npcs)).any(|n| !talked.contains(n) && comes(n)) {
                        return None;
                    }
                }
                // (`quest_past_its_end` gives those up and takes them again)
                if s.kind == "report_to_many" && !t.cannot_giveup {
                    return None;
                }
                tracing::warn!(quest, name = %t.name, var = var0, last, "quest stuck past its last step: needs a GM (//quest <name> <id> set START <step> 0)");
                self.shelve_for(quest, "stuck past its last step", SHELVE_LONG, true);
                return None;
            }
            if self.gathering_beyond_us(world, t) {
                info!(quest, name = %t.name, "gathering beyond our skill or tools: leaving the quest alone");
                self.shelve_for(quest, "gathering beyond our skill or tools", SHELVE_LONG, true);
                return None;
            }
        }

        if q.status == quest_status::START && not_yet(quest, var0, world.stats.level.min(255) as u8) {
            // (not a gear quest either; no give-up: it isn't the quest's fault)
            self.shelve_for(quest, "we can't finish it yet", SHELVE_LONG, false);
            self.out_of_reach.insert(quest, (self.level, GEAR_GIVE_UPS));
            return None;
        }
        if q.status == quest_status::START && self.item_lost(world, q, s) {
            tracing::warn!(quest, name = %t.name, var = var0, "the item of this step is gone: needs a GM (//quest <name> <id> set START <step> 0)");
            self.shelve_for(quest, "the item of this step is gone", SHELVE_LONG, true);
            return None;
        }
        // the step that only entering a map moves on (14016 and 24016 at 1): there first
        if q.status == quest_status::START {
            if let Some(&(map, _)) = s.enter_vars.iter().find(|&&(map, var)| map != world.world_id && q.at_step(var)) {
                if let Some((npc, hop)) = self.route(world, &[map]) {
                    return Some(Task::Travel { quest, npc, hop });
                }
            }
        }

        // the step that waits for an item to be equipped (`onEquipItemEvent`); steps past 63
        // are the whole var value (`changeQuestStep` with varNum -1)
        if q.status == quest_status::START {
            if s.equip_vars.iter().any(|&(from, _)| q.at_step(from)) {
                if let Some(&item) = s.equip_items.iter().find(|i| world.item_count(**i) > 0 && !used_items.contains(i)) {
                    return Some(Task::EquipItem { quest, item });
                }
            }
        }
        // (before the talks: the NPC who sent the follower with us has nothing more to say)
        if let Some(task) = self.escort_task(world, q) {
            return Some(task);
        }
        // a ring run on the clock (1044/2042: 70 s from the talk): straight into the air, before
        // any talk, the hinted NPC's too (its page only says "hurry") (2026-11-29: bots talked to the other NPCs first, took off 50 s late and timed
        // out at the 5th of 6 rings, 41 Asmodians 14-166 times each)
        if let Some(task) = self.ring_run(world, q, s, rings_done) {
            return Some(task);
        }

        if q.status == quest_status::REWARD {
            if t.can_report && t.reward_choices(self.reward_group) == 0 && !reported {
                return Some(Task::Report { quest });
            }
            // the hand-in NPC the handler's REWARD branch names first, then the likely ones
            let groups: [&[u32]; 5] = [&s.reward_npcs, &s.end_npcs, &hinted, &s.talk_npcs, &s.start_npcs];
            return self.nearest_npc(world, &groups, &tried).map(|npc| Task::Talk { quest, npc, accept: false });
        }

        // kill counters (quest_kill) and items to collect, while the quest is at their step
        for k in &t.kills {
            // (only kills the server counts now: a data-driven quest's at their step, TODO 34.5)
            if k.counts_now(t.data_driven, var0) && k.left(q.vars) > 0 && self.located(world, &k.npc_ids) {
                return Some(Task::Kill { quest, npcs: k.npc_ids.clone() });
            }
        }
        let mut objectives_done = true;
        // (bought at the step that asks for it, no earlier: the quest may be given up before)
        let to_buy = t.step_buys.iter().filter(|(i, step)| *step == var0 && data.quests.sold_by.contains_key(i)).map(|&(i, _)| (i, 1));
        for (item, count) in t.collect.iter().copied().chain(t.step_items.iter().map(|&i| (i, 1))).chain(to_buy) {
            if world.item_count(item) >= count as u64 {
                continue;
            }
            let mut droppers: Vec<u32> =
                t.drops.iter().filter(|d| d.item == item && d.step.is_none_or(|st| st == var0)).map(|d| d.npc).collect();
            // handed over in a talk at this step, whatever the drop list says (14052's four NPCs are in
            // it: bots went to kill them, 2026-12-25)
            let givers: Vec<u32> = s
                .item_buttons
                .iter()
                .filter(|(npc, _, i, vars)| *i == item && if vars.is_empty() { droppers.contains(npc) } else { vars.iter().any(|&v| q.at_step(v)) })
                .map(|(npc, ..)| *npc)
                .collect();
            if !givers.is_empty() {
                objectives_done = false;
                if let Some(npc) = self.nearest_npc(world, &[&givers], &tried) {
                    return Some(Task::Talk { quest, npc, accept: false });
                }
                continue;
            }
            let gathered = t.drops.iter().all(|d| d.item != item);
            if gathered {
                // not a quest drop: gathered (ore, plants) when something yields it, else bought
                droppers = data.quests.gather_sources.get(&item).cloned().unwrap_or_default();
                droppers.retain(|&g| self.can_gather(world, g));
                if droppers.is_empty() {
                    let sellers: Vec<u32> = data.quests.sold_by.get(&item).into_iter().flatten().copied().filter(|n| serves(&data, *n, self.race)).collect();
                    if sellers.is_empty() {
                        // something our craft makes: its components first, then the craft
                        if self.recipe_for(world, item).is_some() {
                            objectives_done = false;
                            match self.craft_task(world, quest, item, count as u64 - world.item_count(item), 0) {
                                Some(task) => return Some(task),
                                None => continue,
                            }
                        }
                        // made by using another item, which a monster drops (2333's bucket)
                        let tools: Vec<u32> = t
                            .drops
                            .iter()
                            .filter(|d| s.use_items.contains(&d.item) && world.item_count(d.item) == 0 && d.step.is_none_or(|st| st == var0))
                            .map(|d| d.npc)
                            .collect();
                        if self.located(world, &tools) {
                            return Some(collect_task(&data.quests, quest, tools, false));
                        }
                        continue; // handed out by the quest itself, or a reward of another quest
                    }
                    objectives_done = false;
                    let count = count as u64 - world.item_count(item);
                    // clearly can't afford it: the shop asks the template price × the trade list's
                    // rate (80-135 %) × PricesService's race/siege modifier; half of it is a floor
                    let price = data.items.get(item).map_or(0, |t| t.price);
                    if price.saturating_mul(count) / 2 > world.item_count(KINAH) {
                        continue;
                    }
                    if self.nearest_npc(world, &[&sellers], &tried).is_some() {
                        return Some(Task::Buy { quest, item, count, npcs: sellers });
                    }
                    continue;
                }
            }
            if droppers.is_empty() {
                continue; // not this step's items
            }
            objectives_done = false;
            if !self.located(world, &droppers) {
                continue;
            }
            return Some(collect_task(&data.quests, quest, droppers, gathered));
        }

        // (for talks only: the giver may also sell what the quest wants)
        let mut tried = tried;
        tried.extend(self.idle_npcs(world, t, q, &hinted, &talked));
        // while its kills are counted, not to those whose talk puts the quest back to an earlier step
        // (24015's Taora: 597 went from 3 back to 1, 2026-12-28). (No `max_step`: whole-var steps,
        // where var 0 alone says nothing, 3940's 306.)
        if s.max_step.is_some() && s.kill_vars.iter().any(|&(from, to)| (from..to).contains(&var0)) {
            tried.extend(s.step_resets.iter().filter(|&&(n, to)| to < var0 && !hinted.contains(&n)).map(|&(n, _)| n));
        }
        // those with a page for this step but no button, while the step may be moved on by entering a zone (24024 at
        // 2, 2026-12-26: across the Abyss to 278004, who only talks, for a zone in Morheim)
        if s.zones.iter().any(|z| !visited.contains(z)) {
            let mute = |n: u32| !s.npc_actions.iter().any(|(m, _)| *m == n) && !s.button_vars.iter().any(|(m, ..)| *m == n);
            tried.extend(hinted.iter().copied().filter(|&n| mute(n) && !s.end_npcs.contains(&n) && !s.reward_npcs.contains(&n)));
        }
        // (with everything there, not back to those who only handed it over: 14052's four)
        if self.collect_done(world, quest) {
            let gave = |n: u32, b: u16| s.item_buttons.iter().any(|(m, a, item, _)| *m == n && *a == b && t.collect.iter().any(|(i, _)| i == item));
            let now = |n: u32| s.button_vars.iter().filter(move |(m, _, vars)| *m == n && vars.iter().any(|&v| q.at_step(v)));
            tried.extend(hinted.iter().copied().filter(|&n| now(n).next().is_some() && now(n).all(|(_, b, _)| gave(n, *b))));
        }

        // NPCs the handler checks at this step; holding all the items to bring, the people come
        // before quest objects (which would only produce the items again)
        if self.collect_done(world, quest) {
            let people: Vec<u32> = hinted.iter().copied().filter(|&n| data.quests.npc(n).is_none_or(|t| !t.is_object())).collect();
            if let Some(npc) = self.nearest_npc(world, &[&people], &tried) {
                return Some(Task::Talk { quest, npc, accept: false });
            }
        }
        if let Some(npc) = self.nearest_npc(world, &[&hinted], &tried) {
            return Some(Task::Talk { quest, npc, accept: false });
        }
        // NPCs to walk up to
        if let Some(npc) = self.nearest_npc(world, &[&s.approach_npcs], &tried) {
            return Some(Task::Approach { quest, npc });
        }
        if objectives_done {
            if let Some(npc) = self.nearest_npc(world, &[&s.end_npcs], &tried) {
                return Some(Task::Talk { quest, npc, accept: false });
            }
        }
        // quest items to use (in their zone, if the handler has one)
        // (a work item only when using it does something: 1971's was "used" 21 times, 2026-12-25)
        let works = |i: &u32| data.items.get(*i).is_none_or(|t| t.use_skill.is_some() || t.use_area.is_some());
        let work_items = t.work_items.iter().filter(|i| works(i));
        // (on another map than the item's zone: travel there first, below; used here it was refused and
        // counted as used, 2026-12-26)
        let held: Vec<u32> = s.use_items.iter().chain(work_items).copied().filter(|i| world.item_count(*i) > 0 && !used_items.contains(i) && !self.data.items.quest_starts.contains_key(i)).collect();
        let elsewhere = |i: u32| {
            let maps = self.use_zone_maps(s, i);
            if maps.contains(&world.world_id) { Vec::new() } else { maps }
        };
        let zone_maps: Vec<u32> = held.iter().flat_map(|&i| elsewhere(i)).collect();
        let usable: Vec<u32> = held.into_iter().filter(|&i| elsewhere(i).is_empty()).collect();
        if let Some(&item) = usable.first() {
            if let Some(task) = self.zone_task(world, quest, s, &visited) {
                return Some(task);
            }
            // the item works only in its zone (`isInsideItemUseZone`): walk in first
            if let Some((zone, z)) = self.use_zone(world, s, item) {
                let center = Position { x: z.x, y: z.y, z: z.z, heading: 0 };
                if world.position.distance_2d(&center) > USE_ZONE_NEAR {
                    return Some(Task::Visit { quest, zone, at: center });
                }
            }
            return Some(Task::UseItem { quest, item });
        }
        // kill events only count in their var range, when the handler says
        // kills counted in another var, all at their total: done, the talk comes next (2026-11-28:
        // 16 bots with 2947's 10 arena kills went on clearing the arena at var0 5, kills that no
        // longer counted, for runs on end instead of telling Garm)
        let counted = !s.kill_counters.is_empty() && s.kill_counters.iter().all(|&(var, done)| q.counter(var) >= done);
        // the NPC whose dialog checks that count first (2026-11-28: by nearest talk NPC, bots
        // flew to Aegir and walked to Kvasir before Garm, ~2.5 min)
        // (the monster that counts only then: 14013's, 3502's Anuhart)
        let last: Vec<u32> = if counted {
            s.last_kills.iter().filter(|(_, at)| at.is_none_or(|(from, to)| (from..to).contains(&var0))).flat_map(|(n, _)| n.clone()).collect()
        } else {
            Vec::new()
        };
        if counted && last.is_empty() {
            let tell: Vec<u32> = s
                .counter_npcs
                .iter()
                .filter(|&&(_, var, value)| s.kill_counters.iter().any(|&(v, done)| v == var && value == done))
                .map(|&(npc, ..)| npc)
                .collect();
            if let Some(npc) = self.nearest_npc(world, &[&tell], &tried) {
                return Some(Task::Talk { quest, npc, accept: false });
            }
        }
        let kill_now = !counted && (s.kill_vars.is_empty() || s.kill_vars.iter().any(|&(from, to)| (from..to).contains(&var0)));
        let kill_npcs: Vec<u32> = if kill_now { kills_left(s, q) } else { last };
        // (a monster in sight comes first: kill_spawned spawners would only spawn another one)
        let kill_first = (!s.npc_vars.is_empty() && hinted.is_empty() && self.located(world, &kill_npcs))
            || world.nearest_with_template(&kill_npcs, 60.0, &|n| !n.dead).is_some();
        if !kill_first {
            if let Some(npc) = self.talk_fallback(world, quest, &s.talk_npcs, &tried) {
                return Some(Task::Talk { quest, npc, accept: false });
            }
        }
        if self.located(world, &kill_npcs) {
            return Some(Task::Kill { quest, npcs: kill_npcs });
        }
        if let Some(npc) = self.talk_fallback(world, quest, &s.talk_npcs, &tried) {
            return Some(Task::Talk { quest, npc, accept: false });
        }
        if let Some(task) = self.zone_task(world, quest, s, &visited) {
            return Some(task);
        }
        // (a timed run's rings only count from the talk that starts the clock, `ring_run`:
        // 2026-12-23, 400 set out for 1354's rings at step 0 when it found no path to the NPC)
        if !s.rings.is_empty() && !rings_done && !(s.timed() && !s.ring_vars.is_empty()) {
            if let Some(task) = self.rings_task(world, quest, s) {
                return Some(task);
            }
        }
        if let Some(&skill) = s.skills.iter().find(|sk| !cast.contains(sk)) {
            let npcs: Vec<u32> = s.kill_npcs.iter().chain(&s.talk_npcs).copied().collect();
            return Some(Task::CastSkill { quest, skill, npcs });
        }
        if let Some(&id) = s.windstreams.iter().find(|id| !ridden.contains(id) && data.travel.flypath(**id).is_some_and(|p| p.start.map_id == world.world_id)) {
            return Some(Task::Windstream { quest, id });
        }
        // zones, rings and windstreams on other maps: travel there
        let mut maps: Vec<u32> = s.zones.iter().filter(|z| !visited.contains(z)).filter_map(|z| data.quests.zones.get(z)).map(|z| z.map_id).collect();
        if !rings_done {
            maps.extend(s.rings.iter().filter_map(|r| data.travel.rings.get(r)).map(|r| r.map_id));
        }
        maps.extend(s.windstreams.iter().filter(|id| !ridden.contains(id)).filter_map(|id| data.travel.flypath(*id)).map(|p| p.start.map_id));
        maps.extend(zone_maps);
        if !maps.contains(&world.world_id) {
            if let Some((npc, hop)) = self.route(world, &maps) {
                return Some(Task::Travel { quest, npc, hop });
            }
        }
        None
    }

    /// The quest's NPCs that have nothing for it as it stands (in progress), whom `active_task`
    /// would only try for want of anything else (2026-12-23, 210 of 490 talks in 67 min led
    /// nowhere).
    ///
    /// The server's own quest types say so (`ReportTo`, `MonsterHunt`, `ItemCollecting`): the giver
    /// answers only where it is the hand-in too, and the hand-in not before the kills are made and
    /// the items there (1465's giver 203903 was talked to 24 times and 16905's 203901 14 times: what
    /// they want is on the other race's land).
    ///
    /// In a Java handler, while the NPC it names for this step hasn't been talked to (not spawned,
    /// no way there from here), the ones it names for other steps only, and the giver: 14042's
    /// prisoner is only there while the other race holds the fortress, and 512, 542 and 548 crossed
    /// the Abyss for Dactyl, whom step 2 had already been told to, 19 min each way.
    fn idle_npcs(&self, world: &World, t: &QuestTemplate, q: &QuestEntry, hinted: &[u32], talked: &[u32]) -> Vec<u32> {
        let s = &t.script;
        let acts = |n: u32| hinted.contains(&n) || s.npc_actions.iter().any(|(m, _)| *m == n);
        // kills still to make: the giver has nothing to say before (1470's Hannet, 2026-12-25: about 20
        // bots went back to him again and again, their target Kromede in a temple they had no way into)
        let to_kill = t.kills.iter().any(|k| k.counts_now(t.data_driven, q.var(0)) && k.left(q.vars) > 0) || s.events.iter().any(|e| e == "OnKillRanked");
        if s.kind == "java" && to_kill {
            return s.start_npcs.iter().chain(&s.end_npcs).copied().filter(|&n| !acts(n)).collect();
        }
        match s.kind.as_str() {
            "report_to" | "monster_hunt" | "item_collecting" if !s.end_npcs.is_empty() => {
                let to_kill = s.kind == "monster_hunt" && t.kills.iter().any(|k| !(t.data_driven && k.step < q.var(0)) && k.left(q.vars) > 0);
                let to_bring = s.kind == "item_collecting" && t.collect.iter().any(|&(item, n)| world.item_count(item) < n as u64);
                let early: &[u32] = if to_kill || to_bring { &s.end_npcs } else { &[] };
                s.start_npcs.iter().filter(|n| !s.end_npcs.contains(n)).chain(early).copied().collect()
            }
            "java" if hinted.iter().any(|n| !talked.contains(n)) => {
                let checks = |n: u32| s.npc_vars.iter().any(|(m, _)| *m == n);
                let acts_now = |n: u32| {
                    s.button_vars.iter().any(|(m, _, vars)| *m == n && vars.iter().any(|&step| q.at_step(step))) || s.counter_npcs.iter().any(|&(m, ..)| m == n)
                };
                s.talk_npcs.iter().copied().filter(|&n| !hinted.contains(&n) && (checks(n) || s.start_npcs.contains(&n) || s.reward_npcs.contains(&n) && !acts(n)) && !acts_now(n)).collect()
            }
            _ => Vec::new(),
        }
    }

    /// The step wants an item used that an earlier step's button handed over, and we have none (24052: bots
    /// pressed on without it). Nobody gives it again.
    fn item_lost(&self, world: &World, q: &QuestEntry, s: &aion_data::QuestScript) -> bool {
        // (used up already, or the step has more to it than the item: not lost)
        let used = self.attempts.get(&q.quest_id).is_some_and(|a| a.key == attempts_key(q) && !a.used_items.is_empty());
        if used || !s.kill_npcs.is_empty() || !s.zones.is_empty() || self.data.quests.get(q.quest_id).is_some_and(|t| !t.kills.is_empty()) {
            return false;
        }
        let step = q.var(0);
        let held = s.use_items.iter().any(|&i| world.item_count(i) > 0);
        let named = s.npc_vars.iter().any(|(_, v)| v.iter().any(|&v| q.at_step(v)));
        !held && !named && s.item_buttons.iter().any(|(_, _, item, vars)| s.use_items.contains(item) && !vars.is_empty() && vars.iter().all(|&v| v + 1 == step))
    }

    /// The zone on this map the quest's items have to be used in, by the name prefix the handler
    /// gives (`MapRegion.isInsideItemUseZone` matches names starting with it), or the item itself.
    fn use_zone(&self, world: &World, s: &aion_data::QuestScript, item: u32) -> Option<(String, aion_data::ZoneCenter)> {
        let own = self.data.items.get(item).and_then(|t| t.use_area.as_ref());
        s.use_zones.iter().chain(own).find_map(|prefix| {
            self.data.quests.zones.iter().find(|(name, z)| z.map_id == world.world_id && name.starts_with(prefix.as_str())).map(|(n, z)| (n.clone(), *z))
        })
    }

    /// The maps of the zones the item has to be used in; empty when it has none that we know.
    fn use_zone_maps(&self, s: &aion_data::QuestScript, item: u32) -> Vec<u32> {
        let own = self.data.items.get(item).and_then(|t| t.use_area.as_ref());
        let prefixes: Vec<&String> = s.use_zones.iter().chain(own).collect();
        self.data.quests.zones.iter().filter(|(name, _)| prefixes.iter().any(|p| name.starts_with(p.as_str()))).map(|(_, z)| z.map_id).collect()
    }

    fn zone_task(&self, world: &World, quest: u32, s: &aion_data::QuestScript, visited: &[String]) -> Option<Task> {
        s.zones.iter().filter(|z| !visited.contains(z)).find_map(|zone| {
            let z = self.data.quests.zones.get(zone).filter(|z| z.map_id == world.world_id)?;
            Some(Task::Visit { quest, zone: zone.clone(), at: Position { x: z.x, y: z.y, z: z.z, heading: 0 } })
        })
    }
}

/// The handler's `kill_npcs` whose kills still count, while not all of its `kill_counters` are full: not
/// those whose own counter is, nor one that comes after the others or at another step (`last_kills`)
/// (14013: at 5 of 5 and 0 of 7 all six bots went on hunting the first kind, 2026-12-28). NPCs the
/// handler names no counter or step for may count.
fn kills_left(s: &QuestScript, q: &QuestEntry) -> Vec<u32> {
    let full = |var: u8| s.kill_counters.iter().any(|&(v, done)| v == var && q.counter(var) >= done);
    let counts = |n: &u32| {
        let mut counters = s.counter_kills.iter().filter(|(_, npcs)| npcs.contains(n)).peekable();
        let mut steps = s.last_kills.iter().filter(|(npcs, _)| npcs.contains(n)).peekable();
        (counters.peek().is_none() && steps.peek().is_none())
            || counters.any(|(var, _)| !full(*var))
            || steps.any(|(_, at)| at.is_some_and(|(from, to)| (from..to).contains(&q.var(0))))
    };
    s.kill_npcs.iter().copied().filter(|n| counts(n)).collect()
}

/// How much of a started quest is still ahead (0-1): by its handler's steps, else by its kills.
fn share_left(t: &QuestTemplate, q: &QuestEntry) -> f64 {
    if q.status == quest_status::REWARD {
        return 0.0;
    }
    let total: u32 = t.kills.iter().map(|k| k.count as u32).sum();
    match t.script.max_step {
        Some(last) if last > 0 => (1.0 - q.var(0) as f64 / (last as f64 + 1.0)).max(0.0),
        _ if total > 0 => t.kills.iter().map(|k| k.left(q.vars) as u32).sum::<u32>() as f64 / total as f64,
        _ => 1.0,
    }
}

/// Whether we know where a quest item comes from other than monsters: gathered, sold or crafted.
fn q_known_source(data: &GameData, item: u32) -> bool {
    data.quests.gather_sources.contains_key(&item) || data.quests.sold_by.contains_key(&item) || data.quests.crafted.contains(&item)
}

const KINAH: u32 = 182_400_001;

/// The first quartile of the levels of each map's aggressive monsters (`MAP_SPAWNS` at least).
fn map_levels(data: &GameData) -> HashMap<u32, u8> {
    let mut levels: HashMap<u32, Vec<u8>> = HashMap::new();
    for (id, spots) in &data.quests.spawns {
        let Some(npc) = data.quests.npc(*id).filter(|n| n.ai == "aggressive") else { continue };
        for s in spots {
            levels.entry(s.map_id).or_default().push(npc.level);
        }
    }
    levels.retain(|map, l| l.len() >= MAP_SPAWNS && !data.travel.is_instance(*map));
    levels
        .into_iter()
        .map(|(map, mut l)| {
            l.sort_unstable();
            (map, l[l.len() / 4])
        })
        .collect()
}

/// What we have of `quest`, for start conditions.
fn progress(world: &World, quest: u32) -> QuestProgress {
    if world.is_completed(quest) {
        return QuestProgress::Complete;
    }
    match world.quest(quest).map(|q| q.status) {
        None => QuestProgress::Unknown,
        Some(quest_status::START | quest_status::REWARD) => QuestProgress::Active,
        Some(quest_status::COMPLETE) => QuestProgress::Complete,
        Some(quest_status::LOCKED) => QuestProgress::Locked,
        Some(_) => QuestProgress::Seen,
    }
}

/// `progress` as `XMLStartCondition` sees it: a repeatable quest counts as finished only after its last repeat (255:
/// after any), and not while it is under way again.
fn start_progress(data: &GameData, world: &World, quest: u32) -> QuestProgress {
    if world.quest(quest).is_some_and(in_progress) {
        return QuestProgress::Active;
    }
    let left = |t: &QuestTemplate| t.is_repeatable() && t.max_repeat != 255 && (world.completed.get(&quest).copied().unwrap_or(0) as u32) < t.max_repeat;
    match progress(world, quest) {
        QuestProgress::Complete if data.quests.get(quest).is_some_and(left) => QuestProgress::Seen,
        p => p,
    }
}

/// A way with these quest requirements is open to us: none, or one of them met (complete, or its
/// var 0 at `step` or past it, `PortalService.checkQuests`).
fn quest_open(world: &World, reqs: &[QuestReq]) -> bool {
    reqs.is_empty()
        || reqs.iter().any(|r| progress(world, r.quest) == QuestProgress::Complete || (r.step > 0 && world.quest(r.quest).is_some_and(|q| q.var(0) >= r.step)))
}

/// The template's `<start_conditions>` let us start it (prerequisites done, and none of the
/// quests it must come without: 24016 is only for players who skipped 2200 and 2022).
fn startable(data: &GameData, world: &World, t: &QuestTemplate) -> bool {
    t.start_conditions_met(|q| start_progress(data, world, q))
}

/// Quests the log is cleared of: story and side quests and those for coins. Work orders, faction dailies and events
/// have their own rules.
fn tidied(t: &QuestTemplate) -> bool {
    (t.is_side() || t.category == "COIN_QUEST") && !t.crafting && !t.faction
}

fn in_progress(q: &QuestEntry) -> bool {
    matches!(q.status, quest_status::START | quest_status::REWARD)
}

/// The quest's level range takes `level`.
fn level_ok(t: &QuestTemplate, level: u8) -> bool {
    t.min_level <= level && (t.max_level == 0 || level <= t.max_level)
}

fn is_gear(data: &GameData, item: u32) -> bool {
    data.items.get(item).is_some_and(|i| i.gear().is_some())
}

/// Towards a gear quest (`Brain::steps_to`).
#[derive(Debug)]
struct GearWay {
    /// The quests that can be worked on now.
    now: Vec<u32>,
    /// How many quests are left with the gear quest itself.
    quests: usize,
}

impl GearWay {
    fn add(&mut self, other: GearWay) {
        self.now.extend(other.now);
        self.quests += other.quests;
    }
}

/// The campaign and dark blue quests of `race` that give anyone gear, and with them every quest
/// that may have to come before one (`requires`, `QuestScript::pre_quests`), as far as the bot can
/// do them (`audit::needs`). No crafting quests (`is_side`): the master ones want the craft.
fn gear_quests(data: &GameData, race: QuestRace) -> (Vec<u32>, HashSet<u32>) {
    let doable = |t: &QuestTemplate| {
        (t.race == QuestRace::All || t.race == race)
            && (t.is_campaign() || t.is_side())
            && !t.is_repeatable()
            && crate::audit::needs(data, t, race).iter().all(|n| n.supported())
    };
    let gives_gear = |t: &QuestTemplate| {
        let class_items = t.class_reward_items.iter().filter(|_| t.use_class_reward).flat_map(|(_, items)| items);
        t.reward_item_ids("").chain(class_items.copied()).any(|i| is_gear(data, i))
    };
    let mut quests: Vec<u32> =
        data.quests.quests.values().filter(|t| (t.is_campaign() || t.is_dark_blue()) && gives_gear(t) && doable(t)).map(|t| t.id).collect();
    quests.sort_unstable();
    let mut ways: HashSet<u32> = quests.iter().copied().collect();
    let mut frontier = quests.clone();
    while let Some(id) = frontier.pop() {
        let Some(t) = data.quests.get(id) else { continue };
        for &before in t.requires.iter().chain(&t.script.pre_quests) {
            if !ways.contains(&before) && data.quests.get(before).is_some_and(doable) {
                ways.insert(before);
                frontier.push(before);
            }
        }
    }
    (quests, ways)
}

/// Non-campaign quests that campaign quests of `race` require (and what those require in turn).
fn campaign_prereqs(data: &GameData, race: QuestRace) -> std::collections::HashSet<u32> {
    let ours = |t: &&QuestTemplate| t.race == QuestRace::All || t.race == race;
    let mut needed: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut frontier: Vec<u32> = data.quests.quests.values().filter(ours).filter(|t| t.is_campaign()).flat_map(|t| t.requires.iter().copied()).collect();
    for _ in 0..2 {
        let mut next = Vec::new();
        for id in frontier.drain(..) {
            let Some(t) = data.quests.get(id) else { continue };
            if t.is_campaign() || !needed.insert(id) {
                continue;
            }
            next.extend(t.requires.iter().copied());
        }
        frontier = next;
    }
    needed
}

/// Whether `npc` is a teleporter that serves `race` (the other race's ones are hostile).
fn serves(data: &GameData, npc: u32, race: QuestRace) -> bool {
    data.quests.npc(npc).is_none_or(|t| t.serves(race))
}

/// Game data and flight transports, shared with the brain.
#[derive(Debug, Clone)]
pub struct Travel {
    pub data: Arc<GameData>,
    flights: Arc<HashMap<u32, Vec<Flight>>>,
    race: QuestRace,
}

impl Travel {
    /// Flight transports and teleports on the current map this character may take (quest
    /// done, kinah, and for a fortress's landing: our race holds it and it takes teleports).
    pub fn flights<'a>(&'a self, world: &'a World) -> impl Iterator<Item = &'a Flight> {
        usable_flights(&self.flights, world, self.race)
    }

    /// The same whatever quests are done and kinah there is: what somebody of our race may take.
    pub fn flights_of_race<'a>(&'a self, world: &'a World) -> impl Iterator<Item = &'a Flight> {
        open_flights(&self.flights, world, self.race)
    }
}

fn usable_flights<'a>(flights: &'a HashMap<u32, Vec<Flight>>, world: &'a World, race: QuestRace) -> impl Iterator<Item = &'a Flight> {
    let kinah = world.item_count(KINAH);
    open_flights(flights, world, race).filter(move |f| f.required_quest.is_none_or(|q| world.is_completed(q)) && kinah >= world.service_price(f.price as u64))
}

/// Those that go, for a fortress's landing: our race holds it and it takes teleports.
fn open_flights<'a>(flights: &'a HashMap<u32, Vec<Flight>>, world: &'a World, race: QuestRace) -> impl Iterator<Item = &'a Flight> {
    let race_id = if race == QuestRace::Asmodians { 1 } else { 0 };
    flights.get(&world.world_id).into_iter().flatten().filter(move |f| f.fortress.is_none_or(|id| world.sieges.get(&id).is_some_and(|l| l.can_teleport && l.race == race_id)))
}

/// Flight transports by map, starting at each spawn of their teleporter.
pub fn flights(data: &GameData, race: QuestRace) -> HashMap<u32, Vec<Flight>> {
    let mut flights: HashMap<u32, Vec<Flight>> = HashMap::new();
    for (&npc, locs) in data.travel.teleporters.iter().filter(|(n, _)| serves(data, **n, race)) {
        for l in locs.iter().filter(|l| l.kind == aion_data::TeleportKind::Flight) {
            let Some(path) = data.travel.flypath(l.teleport_id) else { continue };
            for spot in data.quests.spots(npc, path.start.map_id) {
                let e = path.end;
                flights.entry(path.start.map_id).or_default().push(Flight {
                    npc,
                    loc_id: l.loc_id,
                    start: Position { x: spot.x, y: spot.y, z: spot.z, heading: 0 },
                    end: Position { x: e.x, y: e.y, z: e.z, heading: 0 },
                    seconds: path.seconds,
                    price: l.price,
                    required_quest: l.required_quest,
                    fortress: aion_data::siege::teleport_fortress(l.loc_id),
                    dialog: None,
                });
            }
        }
        // teleports that stay on the map
        for l in locs.iter().filter(|l| l.kind == aion_data::TeleportKind::Regular) {
            let Some(to) = data.travel.teleport_locations.get(&l.loc_id) else { continue };
            for spot in data.quests.spots(npc, to.map_id) {
                flights.entry(to.map_id).or_default().push(Flight {
                    npc,
                    loc_id: l.loc_id,
                    start: Position { x: spot.x, y: spot.y, z: spot.z, heading: 0 },
                    end: Position { x: to.x, y: to.y, z: to.z, heading: 0 },
                    seconds: TELEPORT_SECONDS,
                    price: l.price,
                    required_quest: l.required_quest.or(daeva_only(npc)),
                    fortress: aion_data::siege::teleport_fortress(l.loc_id),
                    dialog: None,
                });
            }
        }
    }
    // the training arenas' NPCs (walled in: in and out only through them)
    for t in aion_data::travel::DIALOG_TELEPORTS {
        let offered = data.quests.npc(t.npc).is_some_and(|n| n.func_dialogs.contains(&(t.action as u32)));
        if !offered || !serves(data, t.npc, race) {
            continue;
        }
        for spot in data.quests.spots(t.npc, t.to.map_id) {
            flights.entry(t.to.map_id).or_default().push(Flight {
                npc: t.npc,
                loc_id: 0,
                start: Position { x: spot.x, y: spot.y, z: spot.z, heading: 0 },
                end: Position { x: t.to.x, y: t.to.y, z: t.to.z, heading: 0 },
                seconds: TELEPORT_SECONDS,
                price: 0,
                required_quest: None,
                fortress: None,
                dialog: Some(t.action),
            });
        }
    }
    flights
}

/// The NPCs that start a quest: its start NPCs, else those the handler checks at var 0, else
/// every talk NPC. A Java handler without start NPCs has none: the server starts those quests from an
/// item, a zone or by itself, and 1847's talk NPCs only sent the bots away. But for the ones it starts
/// when we enter their NPC's map (`starts_on_enter`, 14010 and 24010): going to that NPC brings us there.
fn starters(t: &QuestTemplate) -> Vec<u32> {
    let s = &t.script;
    if !s.start_npcs.is_empty() {
        return s.start_npcs.clone();
    }
    if s.item_start || auto_started(t) || (s.kind == "java" && !s.starts_on_enter) {
        return Vec::new();
    }
    let hinted: Vec<u32> = s.npc_vars.iter().filter(|(_, v)| v.contains(&0)).map(|(n, _)| *n).collect();
    if hinted.is_empty() { s.talk_npcs.clone() } else { hinted }
}

/// A Java quest that no NPC starts (no `addOnQuestStart`) but the server hands out itself when a
/// level or a quest is reached (`defaultOnLevelChangedEvent`/`defaultOnQuestCompletedEvent`, as
/// 24016 after 24011-24015): its talk NPCs aren't starters, and the server never lists it in
/// SM_NEARBY_QUESTS.
fn auto_started(t: &QuestTemplate) -> bool {
    let s = &t.script;
    s.kind == "java" && s.start_npcs.is_empty() && s.events.iter().any(|e| e == "OnLevelChanged" || e == "OnQuestCompleted")
}

/// Campaign and side quests of `race` the bot can do (`audit::needs`), with where their starters
/// stand outside instances.
fn pickups(data: &GameData, race: QuestRace) -> Vec<Pickup> {
    let repeats = repeats(data, race);
    let mut out: Vec<Pickup> = data
        .quests
        .quests
        .values()
        .filter(|t| (t.race == QuestRace::All || t.race == race) && (t.is_campaign() || t.is_side()) && (!t.is_repeatable() || repeats.contains(&t.id)))
        .filter(|t| crate::audit::needs(data, t, race).iter().all(|n| n.supported()))
        .filter_map(|t| {
            let mut starters: Vec<(u32, u32)> = starters(t)
                .into_iter()
                .filter(|&npc| serves(data, npc, race))
                .flat_map(|npc| data.quests.spawns.get(&npc).into_iter().flatten().map(move |s| (npc, s.map_id)))
                .filter(|(_, map)| !data.travel.is_instance(*map))
                .collect();
            starters.sort_unstable();
            starters.dedup();
            (!starters.is_empty()).then(|| Pickup { quest: t.id, min_level: t.min_level, max_level: t.max_level, starters })
        })
        .collect();
    out.sort_by_key(|p| p.quest);
    out
}

/// Repeatable side quests of `race` worth doing over and over: something to kill or to bring that monsters, objects
/// or plants give. Not the exchanges at a shop's counter, nor the dailies of NPC factions (members only).
fn repeats(data: &GameData, race: QuestRace) -> HashSet<u32> {
    let q = &data.quests;
    let there = |n: &u32| q.spawns.contains_key(n);
    data.quests
        .quests
        .values()
        .filter(|t| t.is_repeatable() && t.is_side() && !t.faction && (t.race == QuestRace::All || t.race == race))
        .filter(|t| !t.kills.is_empty() || !t.collect.is_empty())
        .filter(|t| t.kills.iter().all(|k| k.npc_ids.iter().any(there)))
        .filter(|t| {
            t.collect.iter().all(|(item, _)| {
                t.drops.iter().any(|d| d.item == *item && there(&d.npc)) || q.gather_sources.get(item).is_some_and(|g| g.iter().any(there))
            })
        })
        .filter(|t| crate::audit::needs(data, t, race).iter().all(|n| n.supported()))
        .map(|t| t.id)
        .collect()
}

/// Teleporters that serve only Daevas whatever their locations say (`DialogService` AIRLINE_SERVICE:
/// the Poeta and Ishalgen ones answer others with a NO_RIGHT page): the quest that makes us one.
fn daeva_only(npc: u32) -> Option<u32> {
    match npc {
        203194 => Some(1006), // Poeta: Ascension (Elyos)
        203679 => Some(2008), // Ishalgen: Ascension (Asmodians)
        _ => None,
    }
}

/// Teleporter and portal NPCs by the map they stand on, with where they lead.
fn travel_edges(data: &GameData, race: QuestRace) -> HashMap<u32, Vec<Edge>> {
    let mut edges: HashMap<u32, Vec<Edge>> = HashMap::new();
    let maps_of = |npc: u32| -> Vec<u32> {
        let mut m: Vec<u32> = data.quests.spawns.get(&npc).into_iter().flatten().map(|s| s.map_id).collect();
        m.sort_unstable();
        m.dedup();
        m
    };
    for (&npc, locs) in data.travel.teleporters.iter().filter(|(n, _)| serves(data, **n, race)) {
        // (the aerolinks to Balaurea and back: listed as teleporters too, but they only take their portal's button,
        // `PortalDialogAI.onDialogSelect`)
        if data.quests.npc(npc).is_some_and(|t| t.ai == "portal_dialog") {
            continue;
        }
        for map in maps_of(npc) {
            for l in locs {
                if let Some(to) = data.travel.teleport_locations.get(&l.loc_id).filter(|p| p.map_id != map) {
                    let hop = Hop::Teleporter { loc_id: l.loc_id };
                    let quest_reqs = l.required_quest.or(daeva_only(npc)).map(QuestReq::done).into_iter().collect();
                    let instance = data.travel.instance_cap(to.map_id);
                    edges.entry(map).or_default().push(Edge { npc, hop, to_map: to.map_id, quest_reqs, min_level: 0, price: l.price, instance });
                }
            }
        }
    }
    let race_name = if race == QuestRace::Asmodians { "ASMODIANS" } else { "ELYOS" };
    for (&npc, paths) in &data.travel.portals {
        for map in maps_of(npc) {
            for p in paths.iter().filter(|p| p.race.as_deref().is_none_or(|r| r == race_name)) {
                if let Some(to) = data.travel.portal_locations.get(&p.loc_id).filter(|l| l.map_id != map) {
                    let hop = Hop::Portal { dialog: p.dialog };
                    let instance = data.travel.instance_cap(to.map_id);
                    edges.entry(map).or_default().push(Edge { npc, hop, to_map: to.map_id, quest_reqs: p.quest_reqs.clone(), min_level: p.min_level, price: p.price, instance });
                }
            }
        }
    }
    // (out of hash maps, in another order each run: of two portals to the same place one run took
    // the near one and the next only ever tried the far one, 2026-12-24)
    for list in edges.values_mut() {
        list.sort_by_key(|e| e.npc);
    }
    edges
}

/// What to do after a dialog event.
#[derive(Debug, PartialEq)]
pub enum TalkStep {
    Send(Vec<u8>),
    Wait,
    /// Conversation over (the window may still be open: close it).
    Done,
}

/// No answer to a button within this time: the handler took it without a reply (or ignored it).
const ANSWER_TIMEOUT: Duration = Duration::from_millis(2500);
const TALK_TIMEOUT: Duration = Duration::from_secs(30);
/// Buttons tried per conversation.
const MAX_ACTIONS: usize = 14;

/// Reward selection windows (`DialogPage.SELECT_QUEST_REWARD_WINDOW1..10`).
fn is_reward_page(page: u16) -> bool {
    matches!(page, 5..=8 | 45..=50)
}

/// Page 1003: the acknowledgement of an accept, but some handlers also show it to a started quest
/// as the page of its first step (1393, 2367, …), with that step's buttons on it.
const ACCEPTED_PAGE: u16 = 1003;

/// Step n of a `SELECTn` page family (SELECT1 = 1011, SELECT1_1 = 1012, …, SELECT10 = 4080).
fn step_of(page: u16) -> Option<u16> {
    if page == ACCEPTED_PAGE {
        return Some(1);
    }
    (act::SELECT1..act::SELECT1 + 10 * act::SELECT_STEP).contains(&page).then(|| (page - act::SELECT1) / act::SELECT_STEP + 1)
}

/// Buttons to try on a quest page, most likely first.
fn candidates(page: u16, status: u8) -> Vec<u16> {
    let mut v = Vec::new();
    if matches!(status, quest_status::NONE | quest_status::LOCKED) || status == quest_status::COMPLETE {
        // start page: the "accept" button (`QuestOfferWnd`), or a SETPRO1 that starts it
        v.extend([act::QUEST_ACCEPT_1, act::SETPRO1, act::QUEST_ACCEPT_SIMPLE, act::QUEST_ACCEPT]);
        return v;
    }
    let step = step_of(page);
    if let Some(k) = step {
        v.push(act::SETPRO1 + k - 1);
    }
    v.extend([act::SELECT_QUEST_REWARD, act::CHECK_USER_HAS_QUEST_ITEM, act::CHECK_USER_HAS_QUEST_ITEM_SIMPLE]);
    if let Some(k) = step {
        v.push(act::SETPRO1 + k);
        if k > 1 {
            v.push(act::SETPRO1 + k - 2);
        }
    }
    v.extend((0..8).map(|i| act::SETPRO1 + i));
    if step.is_some() {
        v.push(page.max(act::SELECT1) + 1); // read on (SELECTn_1; from page 1003 too)
    }
    let mut seen = Vec::new();
    v.retain(|a| {
        let new = !seen.contains(a);
        seen.push(*a);
        new
    });
    v
}

/// One conversation with an NPC about a quest.
#[derive(Debug)]
pub struct TalkRun {
    pub object_id: u32,
    pub npc: u32,
    pub quest: u32,
    reward_choices: u8,
    /// SETPRO buttons the handler acts on for this NPC, with the vars it acts at.
    buttons: Vec<(u16, Vec<u8>)>,
    /// Quest var 0 now.
    var: u8,
    /// All quest vars now (steps past 63 are the whole value).
    vars: u32,
    /// Last real page (not an echo of a button).
    page: u16,
    selected: bool,
    sent: Vec<u16>,
    last: Option<(u16, Instant)>,
    started: Instant,
    pub progressed: bool,
    /// Inventory total when the talk started (set by the caller), to notice items handed over.
    pub items: u64,
    /// An item arrived during the talk; the quest page was reopened after it.
    got_item: bool,
    reopened: bool,
    /// We hold everything the quest wants brought: press the item check first.
    pub has_items: bool,
    /// Which selectable reward to take (0-based).
    pub reward_index: u16,
    /// Buttons never to press (the other classes at Ascension).
    pub avoid: Vec<u16>,
    /// Every button the handler takes for this NPC at any var (`QuestScript::npc_actions`): tried
    /// right after the ones for our var, before guesses.
    pub actions: Vec<u16>,
    /// Buttons that hand over an item we hold none of: before the ones that move the quest on.
    item_buttons: Vec<u16>,
    /// The last step of a `report_to_many` quest: no SETPRO.
    last_step: bool,
}

/// What a talk needs to know about its quest (the caller works it out from game data and our
/// state).
#[derive(Debug, Default)]
pub struct QuestTalk {
    pub reward_choices: u8,
    pub buttons: Vec<(u16, Vec<u8>)>,
    pub var: u8,
    /// All quest vars (0: only `var` is known).
    pub vars: u32,
    pub has_items: bool,
    pub reward_index: u16,
    pub avoid: Vec<u16>,
    pub actions: Vec<u16>,
    /// Buttons of this NPC that hand over an item we hold none of, at the quest's vars now.
    pub item_buttons: Vec<u16>,
    /// A `report_to_many` quest at its last NPC: the server takes any SETPRO there past the last
    /// step, where nothing handles the quest any more (1971).
    pub last_step: bool,
}

impl TalkRun {
    /// Starts talking (CM_SHOW_DIALOG).
    pub fn start(object_id: u32, npc: u32, quest: u32, reward_choices: u8, buttons: Vec<(u16, Vec<u8>)>, var: u8) -> (Self, Vec<u8>) {
        let run = Self {
            object_id,
            npc,
            quest,
            reward_choices,
            buttons,
            var,
            vars: var as u32,
            page: 0,
            selected: false,
            sent: Vec::new(),
            last: None,
            started: Instant::now(),
            progressed: false,
            items: 0,
            got_item: false,
            reopened: false,
            has_items: false,
            reward_index: 0,
            avoid: Vec::new(),
            actions: Vec::new(),
            item_buttons: Vec::new(),
            last_step: false,
        };
        (run, cm::show_dialog(object_id))
    }

    /// Takes what the caller knows about the quest.
    pub fn set_quest_talk(&mut self, t: QuestTalk) {
        self.reward_choices = t.reward_choices;
        self.buttons = t.buttons;
        self.var = t.var;
        self.vars = if t.vars == 0 { t.var as u32 } else { t.vars };
        self.has_items = t.has_items;
        self.reward_index = t.reward_index;
        self.avoid = t.avoid;
        self.actions = t.actions;
        self.item_buttons = t.item_buttons;
        self.last_step = t.last_step;
    }

    /// Whether page `d` is about another of our quests than the one we came for (the NPC shows
    /// e.g. its reward first): then call `switch_quest` before `on_page`.
    pub fn switches_quest(&self, d: &Dialog) -> bool {
        d.object_id == self.object_id && d.quest_id != 0 && d.quest_id != self.quest
    }

    /// Talks about `quest` from now on, with its own buttons and reward choice.
    pub fn switch_quest(&mut self, quest: u32, t: QuestTalk) {
        debug!(from = self.quest, to = quest, "dialog switched quest");
        self.quest = quest;
        self.sent.clear();
        self.set_quest_talk(t);
    }

    fn send(&mut self, action: u16, ext: u16) -> TalkStep {
        self.sent.push(action);
        self.last = Some((action, Instant::now()));
        debug!(quest = self.quest, page = self.page, action, "dialog button");
        TalkStep::Send(cm::dialog_select(self.object_id, action, ext, self.page, self.quest))
    }

    /// Whether the quest is at one of the handler's steps `steps` (`at_step`).
    fn at_any(&self, steps: &[u8]) -> bool {
        steps.iter().any(|&s| at_step(self.vars, s))
    }

    /// Presses the next untried button on the current page.
    fn next(&mut self, status: u8) -> TalkStep {
        if self.sent.len() >= MAX_ACTIONS {
            return TalkStep::Done;
        }
        let mut order = candidates(self.page, status);
        if status == quest_status::START {
            // buttons the handler takes at this var first, then the others it takes for this NPC
            // (sub-pages like SELECT1_1_1, SET_SUCCEED), then guesses; those it takes only at
            // other vars last
            let at = |a: &u16, now: bool| self.buttons.iter().any(|(b, v)| b == a && self.at_any(v) == now);
            let (mut first, rest): (Vec<u16>, Vec<u16>) = order.into_iter().partition(|a| at(a, true));
            let (mut last, rest): (Vec<u16>, Vec<u16>) = rest.into_iter().partition(|a| at(a, false));
            for (b, v) in &self.buttons {
                if self.at_any(v) && !first.contains(b) {
                    first.push(*b);
                }
            }
            // (a SELECTn_… sub-page only from a page of its own step, as the client could)
            let page_step = step_of(self.page);
            let actions: Vec<u16> = self.actions.iter().copied().filter(|a| step_of(*a).is_none_or(|k| Some(k) == page_step)).collect();
            for a in &actions {
                if !at(a, false) && !first.contains(a) && !rest.contains(a) {
                    first.push(*a);
                }
            }
            let (mut handled, rest): (Vec<u16>, Vec<u16>) = rest.into_iter().partition(|a| actions.contains(a));
            first.append(&mut handled);
            first.extend(rest);
            first.append(&mut last);
            order = first;
            // an item this NPC hands over before the buttons that move the quest on: they do it
            // without the item too, and the NPC gives it at this step only (24052: SELECT1_2, then
            // SETPRO1). The page must offer the button: a sub-page of its own step; a SETPRO known
            // to be for this var or, with no var known, one next to the page's step
            let offers = |a: &u16| match step_of(*a) {
                Some(k) => Some(k) == page_step && !at(a, false),
                None if (act::SETPRO1..=act::SETPRO1 + 255).contains(a) => {
                    at(a, true) || (!at(a, false) && page_step.is_none_or(|k| (*a - act::SETPRO1 + 1).abs_diff(k) <= 1))
                }
                None => false, // (an item check takes what we were to bring: `has_items` tells when)
            };
            let gives: Vec<u16> = self.item_buttons.iter().copied().filter(offers).collect();
            order.retain(|a| !gives.contains(a));
            order.splice(0..0, gives);
            // SETPRO10, 20, 30: ways to choose from. Once one was taken not another too (2303 stays
            // on a page after it, and SETPRO20 would still swap the reward)
            const WAYS: [u16; 3] = [act::SETPRO1 + 9, act::SETPRO1 + 19, act::SETPRO1 + 29];
            if self.progressed && self.sent.iter().any(|a| WAYS.contains(a)) {
                order.retain(|a| !WAYS.contains(a));
            }
            // `ReportToMany` at its last NPC: SETPRO1-12 all step past the end, for good
            if self.last_step {
                order.retain(|a| !(act::SETPRO1..act::SETPRO1 + 255).contains(a));
            }
            // holding everything to bring: the item check before anything else (24014's handler
            // also takes SETPRO3 at that var, into a step nothing handles)
            if self.has_items {
                order.retain(|a| *a != act::CHECK_USER_HAS_QUEST_ITEM);
                order.insert(0, act::CHECK_USER_HAS_QUEST_ITEM);
            }
        }
        order.retain(|a| !self.avoid.contains(a));
        match order.into_iter().find(|a| !self.sent.contains(a)) {
            Some(a) => self.send(a, 0),
            None => TalkStep::Done,
        }
    }

    /// SM_DIALOG_WINDOW. `status` is the quest's current status for the quest the page is about.
    pub fn on_page(&mut self, d: Dialog, status: &dyn Fn(u32) -> u8) -> TalkStep {
        if d.object_id != self.object_id {
            return TalkStep::Wait;
        }
        if self.switches_quest(&d) {
            // the caller didn't switch: nothing known about that quest (first reward, no buttons)
            self.switch_quest(d.quest_id, QuestTalk::default());
        }
        let echo = self.last.is_some_and(|(a, _)| a == d.page);
        // the page answers "tell me about the quest" (or greeted us with it: 2303), not a button of
        // the quest such as an accept
        let opening = self.last.map_or(self.sent.is_empty(), |(a, _)| a == act::QUEST_SELECT);
        self.last = None;
        let st = status(self.quest);
        debug!(quest = self.quest, npc = self.npc, page = d.page, status = st, "dialog page");
        // page 1003 at a started quest's step (1393, 2367, …): an ordinary page, if the handler has
        // buttons for this NPC
        let step_page = d.page == ACCEPTED_PAGE && opening && st == quest_status::START && !(self.actions.is_empty() && self.buttons.is_empty());
        match d.page {
            0 => TalkStep::Done,
            // quest list / greeting: pick our quest
            10 | 1011 if d.quest_id == 0 => {
                if self.selected && self.got_item && !self.reopened {
                    // a button handed over an item and went back to the list (`giveQuestItem` +
                    // `sendQuestSelectionDialog`): reopen the quest for the next button (item check)
                    self.reopened = true;
                    self.page = d.page;
                    self.send(act::QUEST_SELECT, 0)
                } else if self.selected {
                    TalkStep::Done
                } else {
                    self.selected = true;
                    self.page = d.page;
                    self.send(act::QUEST_SELECT, 0)
                }
            }
            // ask-to-accept window
            4 => {
                self.page = 4;
                self.selected = true;
                self.send(act::QUEST_ACCEPT_1, 1)
            }
            p if is_reward_page(p) => {
                self.page = p;
                self.selected = true;
                let action = if self.reward_choices > 0 {
                    act::SELECTED_QUEST_REWARD1 + self.reward_index.min(self.reward_choices.saturating_sub(1) as u16)
                } else {
                    act::SELECTED_QUEST_NOREWARD
                };
                if self.sent.contains(&action) {
                    return TalkStep::Done;
                }
                self.send(action, 1)
            }
            // accept/refuse acknowledgements
            ACCEPTED_PAGE | 1004 if !step_page => TalkStep::Done,
            // QUEST_SELECT echoed: this NPC has nothing for the quest
            p if echo && (p == act::QUEST_SELECT || self.page == 10) => TalkStep::Done,
            _ if echo => self.next(st),
            p => {
                self.page = p;
                self.selected = true;
                self.next(st)
            }
        }
    }

    /// The inventory changed during the talk (an NPC handed over a quest item).
    pub fn on_item(&mut self) {
        self.got_item = true;
        self.progressed = true;
    }

    /// SM_QUEST_ACTION for any quest.
    pub fn on_quest(&mut self, q: &QuestEntry) {
        if q.quest_id == self.quest {
            self.progressed = true;
            self.var = q.var(0);
            self.vars = q.vars;
        }
    }

    /// Timeouts: a button the server took silently counts as not taken; the whole talk is bounded.
    pub fn tick(&mut self, status: u8) -> TalkStep {
        if self.started.elapsed() > TALK_TIMEOUT {
            return TalkStep::Done;
        }
        match self.last {
            Some((_, at)) if at.elapsed() > ANSWER_TIMEOUT => {
                self.last = None;
                if self.progressed { TalkStep::Done } else { self.next(status) }
            }
            None if self.page == 0 && self.started.elapsed() > ANSWER_TIMEOUT => TalkStep::Done,
            _ => TalkStep::Wait,
        }
    }
}

/// The task that gets a quest item from `sources`. `gathered`: they come from the gatherable
/// templates yielding the item, some of which may have no spawns (400603 Aria), so they don't
/// all show up in `gatherables`.
fn collect_task(q: &aion_data::QuestData, quest: u32, sources: Vec<u32>, gathered: bool) -> Task {
    if gathered || sources.iter().all(|n| q.gatherables.contains(n)) {
        Task::Gather { quest, npcs: sources }
    } else if sources.iter().all(|&n| q.npc(n).is_some_and(|n| n.is_object())) {
        Task::Use { quest, npcs: sources }
    } else {
        Task::Kill { quest, npcs: sources }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aion_proto::codec::Reader;

    /// Held from a step on, until a level: 14047's talks go on before that, and its fight waits.
    #[test]
    fn held_until_we_are_up_to_it() {
        assert!(!not_yet(14047, 1, 35));
        assert!(not_yet(14047, 2, 42) && not_yet(14047, 5, 42));
        assert!(!not_yet(14047, 2, 43));
        assert!(not_yet(24022, 4, 65), "at any level");
    }

    /// The siege of 2026-12-24: bots after a player in Reshanta asked for the Abyss portal in the
    /// air on their map up to 119 times each, with the way by the capital still open.
    #[test]
    fn after_a_player_by_the_next_way() {
        use aion_data::{MapInfo, Point, PortalPath, Spot, TeleLocation, TeleportKind};
        let mut data = GameData {
            skills: Default::default(),
            motions: Default::default(),
            quests: Default::default(),
            travel: Default::default(),
            items: Default::default(),
            decomposables: Default::default(),
            doors: Default::default(),
            solo_quests: Default::default(),
            group_quests: Default::default(),
            siege: Default::default(),
            recipes: Default::default(),
            xp: Default::default(),
        };
        // map 1 (theirs): a portal to the Abyss (3) and a teleporter to the capital (2), which has
        // a portal to the Abyss too
        for m in [1, 2, 3] {
            data.travel.maps.insert(m, MapInfo::default());
        }
        let point = |map_id| Point { map_id, x: 0.0, y: 0.0, z: 0.0 };
        for (npc, on, loc) in [(900, 1, 30), (901, 2, 31)] {
            data.quests.spawns.insert(npc, vec![Spot { map_id: on, x: 0.0, y: 0.0, z: 0.0 }]);
            data.travel.portals.insert(npc, vec![PortalPath { loc_id: loc, race: None, dialog: None, min_level: 0, price: 0, quest_reqs: Vec::new() }]);
            data.travel.portal_locations.insert(loc, point(3));
        }
        data.quests.spawns.insert(903, vec![Spot { map_id: 1, x: 0.0, y: 0.0, z: 0.0 }]);
        data.travel.teleporters.insert(903, vec![TeleLocation { loc_id: 4, kind: TeleportKind::Regular, teleport_id: 0, price: 0, required_quest: None }]);
        data.travel.teleport_locations.insert(4, point(2));
        let brain = Brain::new(Arc::new(data), QuestFocus::CampaignFirst, Race::Asmodian, 11);
        let mut world = World::new(1, 1, Position::default());
        let (portal, capital) = ((900, Hop::Portal { dialog: None }), (903, Hop::Teleporter { loc_id: 4 }));
        assert_eq!(brain.route_following_but(&world, &[3], &[]), Some(portal));
        assert_eq!(brain.route_following_but(&world, &[3], &[portal]), Some(capital));
        assert_eq!(brain.route_but(&world, &[3], &[portal]), Some(capital), "after a bot too");
        assert_eq!(brain.route_following_but(&world, &[3], &[portal, capital]), None);
        // in the capital, on to the Abyss and not back
        world.world_id = 2;
        assert_eq!(brain.route_following_but(&world, &[3], &[portal]), Some((901, Hop::Portal { dialog: None })));
    }

    #[test]
    fn instances_are_destinations_not_ways_through() {
        use aion_data::{MapInfo, Point, PortalPath, Spot, TeleLocation, TeleportKind};
        let mut data = GameData {
            skills: Default::default(),
            motions: Default::default(),
            quests: Default::default(),
            travel: Default::default(),
            items: Default::default(),
            decomposables: Default::default(),
            doors: Default::default(),
            solo_quests: Default::default(),
            group_quests: Default::default(),
            siege: Default::default(),
            recipes: Default::default(),
            xp: Default::default(),
        };
        let map = |instance, max_members| MapInfo { instance, max_members, ..Default::default() };
        data.travel.maps.insert(1, map(false, None));
        data.travel.maps.insert(3, map(false, None));
        data.travel.maps.insert(5, map(true, Some(6)));
        data.travel.maps.insert(6, map(true, Some(1)));
        let spot = |map_id| vec![Spot { map_id, x: 0.0, y: 0.0, z: 0.0 }];
        let portal = |loc_id| vec![PortalPath { loc_id, race: None, dialog: Some(10000), min_level: 0, price: 0, quest_reqs: Vec::new() }];
        let point = |map_id| Point { map_id, x: 0.0, y: 0.0, z: 0.0 };
        // map 1: a free portal into group instance 5 (whose exit leads to map 3), a free one into
        // solo instance 6, and a teleporter to map 3
        for (npc, on, to_loc, to_map) in [(900, 1, 50, 5), (901, 5, 30, 3), (902, 1, 60, 6)] {
            data.quests.spawns.insert(npc, spot(on));
            data.travel.portals.insert(npc, portal(to_loc));
            data.travel.portal_locations.insert(to_loc, point(to_map));
        }
        data.quests.spawns.insert(903, spot(1));
        data.travel.teleporters.insert(903, vec![TeleLocation { loc_id: 4, kind: TeleportKind::Regular, teleport_id: 0, price: 500, required_quest: None }]);
        data.travel.teleport_locations.insert(4, point(3));

        let mut brain = Brain::new(Arc::new(data), QuestFocus::CampaignFirst, Race::Asmodian, 11);
        let mut world = World::new(1, 1, Position::default());
        // too poor for the teleporter: the free way through instance 5 is no way
        assert_eq!(brain.route(&world, &[3]), None);
        world.inventory.insert(7, (KINAH, 1000));
        let teleporter = (903, Hop::Teleporter { loc_id: 4 });
        assert_eq!(brain.route(&world, &[3]), Some(teleporter));
        // staying on the leader's map shuts our quest routes, not our errands' (TODO 34.18), and
        // what was set aside meanwhile comes back with the stay over
        brain.set_stay(Some(1));
        assert_eq!(brain.route(&world, &[3]), None);
        assert_eq!(brain.route_errand(&world, &[3]), Some(teleporter));
        brain.set_aside(77, "nothing left to try");
        assert!(brain.shelved(77));
        // (stuck past its last step: shelved for longer first, then set aside as well; and the
        // other way round)
        brain.shelve_for(78, "stuck past its last step", SHELVE_LONG, true);
        brain.set_aside(78, "nothing left to try");
        brain.set_aside(79, "nothing left to try");
        brain.shelve_for(79, "gathering beyond our skill", SHELVE_LONG, true);
        brain.set_stay(None);
        assert!(!brain.shelved(77));
        assert!(brain.shelved(78) && brain.shelved(79));
        assert_eq!(brain.route(&world, &[3]), Some(teleporter));
        // the instance itself: a solo one is open to anyone, a group one takes a group
        assert_eq!(brain.route(&world, &[6]), Some((902, Hop::Portal { dialog: Some(10000) })));
        let door = Some((900, Hop::Portal { dialog: Some(10000) }));
        assert_eq!(brain.route(&world, &[5]), None);
        // a group of two is no party; three bots are, when bots run instances at all
        world.group = Some(Default::default());
        brain.set_party(Party { size: 2, player_led: false, enabled: true });
        assert_eq!(brain.route(&world, &[5]), None);
        brain.set_party(Party { size: 3, player_led: false, enabled: false });
        assert_eq!(brain.route(&world, &[5]), None);
        brain.set_party(Party { size: 3, player_led: false, enabled: true });
        assert_eq!(brain.route(&world, &[5]), door);
        assert_eq!(brain.hop_map(900, Hop::Portal { dialog: Some(10000) }), Some(5));
        // a player leading us: any group follows them in, with or without `--instances`
        brain.set_party(Party { size: 2, player_led: true, enabled: false });
        assert_eq!(brain.route(&world, &[5]), door);
        brain.set_party(Party { size: 2, player_led: false, enabled: false });
        assert_eq!(brain.route_following(&world, &[5]), door);
        // the door said no (cooldown, level): left out until that is forgotten
        brain.refuse_instance(5, Duration::from_secs(60));
        assert_eq!(brain.route_following(&world, &[5]), None);
        assert_eq!(brain.route_with_party(&world, &[5]), None);
        brain.forget_refused_instances();
        assert_eq!(brain.route_with_party(&world, &[5]), door);
        brain.set_party(Party { size: 3, player_led: false, enabled: true });
        // inside it, its exit is a way out
        world.world_id = 5;
        assert_eq!(brain.route(&world, &[3]), Some((901, Hop::Portal { dialog: Some(10000) })));
        // a hop that did nothing is avoided, whichever quest wants it
        world.world_id = 1;
        world.inventory.insert(7, (KINAH, 499));
        assert_eq!(brain.fare_short(&world), Some(500), "too poor for the only way out but instances");
        world.inventory.insert(7, (KINAH, 1000));
        assert_eq!(brain.fare_short(&world), None);
        // out of reach for a follower: by another way
        assert_eq!(brain.route_but(&world, &[3], &[]), Some(teleporter));
        assert_eq!(brain.route_but(&world, &[3], &[teleporter]), None);
        assert_eq!(brain.route_following_but(&world, &[3], &[]), Some(teleporter));
        assert_eq!(brain.route_following_but(&world, &[3], &[teleporter]), None);
        // out of reach for an errand: by another way, for that errand only
        assert_eq!(brain.route_errand_but(&world, &[3], &[]), Some(teleporter));
        assert_eq!(brain.route_errand_but(&world, &[3], &[teleporter]), None);
        assert_eq!(brain.route_errand(&world, &[3]), Some(teleporter));
        brain.hop_failed(teleporter.0, teleporter.1);
        assert_eq!(brain.route(&world, &[3]), None);
    }

    /// 18602 (2026-12-23): shelved inside its instance at step 1, put back to 0 on the way out.
    /// The shelving outlasts that; only progress ends it.
    #[test]
    fn a_step_back_is_no_progress() {
        let at = |status, vars| QuestEntry { quest_id: 60, status, vars };
        let start = |vars| at(quest_status::START, vars);
        assert!(stepped_back(&start(1), &start(0)));
        assert!(stepped_back(&start(93), &start(2)), "a step past 63 (1929's instance left)");
        assert!(stepped_back(&start(5 | 3 << 24), &start(2)), "the kills gone too");
        assert!(!stepped_back(&start(0), &start(1)));
        assert!(!stepped_back(&start(2), &start(64)), "var 0 spilled over");
        assert!(!stepped_back(&start(63), &start(64)));
        assert!(!stepped_back(&start(5 | 3 << 24), &start(5 | 4 << 24)), "a kill counted");
        assert!(!stepped_back(&start(5 | 3 << 24), &start(6)), "on, with the counter cleared");
        assert!(!stepped_back(&start(3), &at(quest_status::REWARD, 0)));
        assert!(!stepped_back(&start(3), &at(quest_status::COMPLETE, 0)));

        let mut brain = Brain::new(Arc::new(GameData::default()), QuestFocus::All, Race::Elyos, 0);
        brain.set_aside(60, "nothing left to try");
        brain.failures.insert(60, 2);
        let until = brain.shelved[&60];
        brain.progressed(&start(0), Some(&start(1)));
        assert!(brain.shelved(60));
        assert_eq!((brain.shelved[&60], brain.failures[&60]), (until, 2));
        // forward, handed in, or taken anew (nothing known before): over
        for (now, before) in [(start(2), Some(start(1))), (at(quest_status::REWARD, 0), Some(start(3))), (start(0), None)] {
            brain.set_aside(60, "nothing left to try");
            brain.failures.insert(60, 2);
            brain.progressed(&now, before.as_ref());
            assert!(!brain.shelved(60) && !brain.failures.contains_key(&60), "{now:?}");
        }
        // a hold outlasts progress as well
        brain.hold(60, "instance used up", SHELVE_FOR);
        brain.progressed(&start(2), Some(&start(1)));
        assert!(brain.shelved(60));
        // the stay near the leader over: what was shelved only for it is back, step back or not
        brain.holds.clear();
        brain.set_stay(Some(1));
        brain.set_aside(60, "nothing left to try");
        brain.progressed(&start(0), Some(&start(1)));
        assert!(brain.shelved(60));
        brain.set_stay(None);
        assert!(!brain.shelved(60));
        // Ascension goes on from 54 to 4
        let ascension = |vars| QuestEntry { quest_id: ASCENSION[0], ..start(vars) };
        brain.set_aside(ASCENSION[0], "nothing left to try");
        brain.progressed(&ascension(4), Some(&ascension(54)));
        assert!(!brain.shelved(ASCENSION[0]));
    }

    #[test]
    fn quests_we_cant_do_are_left_alone() {
        use aion_data::Spot;
        let mut data = GameData {
            skills: Default::default(),
            motions: Default::default(),
            quests: Default::default(),
            travel: Default::default(),
            items: Default::default(),
            decomposables: Default::default(),
            doors: Default::default(),
            solo_quests: Default::default(),
            group_quests: Default::default(),
            siege: Default::default(),
            recipes: Default::default(),
            xp: Default::default(),
        };
        // 50: bring a log only a 110 essencetapper may gather
        let mut gather = QuestTemplate::new(50);
        gather.category = "QUEST".into();
        gather.collect = vec![(7000, 1)];
        gather.min_level = 20;
        data.quests.quests.insert(50, gather);
        data.quests.gather_sources.insert(7000, vec![400453]);
        data.quests.gather_skill.insert(400453, (30002, 110));
        data.quests.gatherables.insert(400453);
        data.quests.spawns.insert(400453, vec![Spot { map_id: 1, x: 5.0, y: 0.0, z: 0.0 }]);
        // 51: a handler whose last step is 5, talking at 203668 then
        let mut mission = QuestTemplate::new(51);
        mission.category = "MISSION".into();
        mission.script.kind = "java".into();
        mission.script.talk_npcs = vec![203668];
        mission.script.npc_vars = vec![(203668, vec![1, 5])];
        mission.script.max_step = Some(5);
        data.quests.quests.insert(51, mission);
        data.quests.spawns.insert(203668, vec![Spot { map_id: 1, x: 9.0, y: 0.0, z: 0.0 }]);
        // 52: checks steps up to 2 at 203668; its giver 203669 checks none
        let mut giver = QuestTemplate::new(52);
        giver.category = "MISSION".into();
        giver.script.kind = "java".into();
        giver.script.start_npcs = vec![203669];
        // (203670 has no spawn: nobody to wait for)
        giver.script.talk_npcs = vec![203668, 203669, 203670];
        giver.script.npc_vars = vec![(203668, vec![0, 1, 2])];
        giver.script.max_step = Some(2);
        data.quests.quests.insert(52, giver);
        data.quests.spawns.insert(203669, vec![Spot { map_id: 1, x: 12.0, y: 0.0, z: 0.0 }]);

        let mut brain = Brain::new(Arc::new(data), QuestFocus::All, Race::Elyos, 0);
        let mut world = World::new(1, 1, Position::default());
        world.stats.level = 20;
        assert!(!brain.would_take(&world, 50, false));
        world.quests.insert(50, QuestEntry { quest_id: 50, status: quest_status::START, vars: 0 });
        assert_eq!(brain.next_task(&world), None);
        assert!(brain.shelved(50));
        // with the skill it is a gathering errand again
        world.skill_levels.insert(30002, 110);
        brain.shelved.clear();
        assert_eq!(brain.next_task(&world), Some(Task::Gather { quest: 50, npcs: vec![400453] }));
        world.quests.remove(&50);
        assert!(brain.would_take(&world, 50, false));

        // at its last step: talk; past it: nothing to do, for a long while
        world.quests.insert(51, QuestEntry { quest_id: 51, status: quest_status::START, vars: 5 });
        assert_eq!(brain.next_task(&world), Some(Task::Talk { quest: 51, npc: 203668, accept: false }));
        world.quests.insert(51, QuestEntry { quest_id: 51, status: quest_status::START, vars: 6 });
        assert_eq!(brain.next_task(&world), None);
        assert!(brain.shelved.get(&51).is_some_and(|t| *t > Instant::now() + SHELVE_FOR));
        // one step past it, an NPC that checks no step may still take it (2501); two steps, no one
        world.quests.remove(&51);
        world.quests.insert(52, QuestEntry { quest_id: 52, status: quest_status::START, vars: 3 });
        assert_eq!(brain.next_task(&world), Some(Task::Talk { quest: 52, npc: 203669, accept: false }));
        brain.npc_useless(&world, 52, 203669);
        brain.shelved.clear();
        assert_eq!(brain.next_task(&world), None);
        assert!(brain.shelved(52));
        brain.shelved.clear();
        world.quests.insert(52, QuestEntry { quest_id: 52, status: quest_status::START, vars: 4 });
        assert_eq!(brain.next_task(&world), None);
    }

    #[test]
    fn crafted_quest_items_and_work_orders() {
        use aion_data::professions::{ALCHEMY, ESSENCETAPPING};
        use aion_data::{Recipe, Spot, WorkOrder};
        let mut data = GameData::default();
        let spot = |x: f32| vec![Spot { map_id: 1, x, y: 0.0, z: 0.0 }];
        // 60: bring 3 potions (9000), made by alchemy from a vial (9100, sold by 800) and 2 herbs
        // (9200, gathered from 400001)
        let mut quest = QuestTemplate::new(60);
        quest.category = "QUEST".into();
        quest.collect = vec![(9000, 3)];
        quest.script.end_npcs = vec![802];
        data.quests.quests.insert(60, quest);
        data.recipes.recipes.insert(1, Recipe { id: 1, skill: ALCHEMY, skillpoint: 1, product: 9000, quantity: 1, autolearn: true, components: vec![vec![(9100, 1), (9200, 2)]], ..Default::default() });
        data.recipes.by_product.insert(9000, vec![1]);
        data.quests.sold_by.insert(9100, vec![800]);
        data.quests.gather_sources.insert(9200, vec![400001]);
        data.quests.gather_skill.insert(400001, (ESSENCETAPPING, 1));
        data.quests.gatherables.insert(400001);
        for (npc, x) in [(800, 5.0), (801, 6.0), (802, 7.0), (400001, 8.0), (150000013, 9.0)] {
            data.quests.spawns.insert(npc, spot(x));
        }
        // 70: a work order from master 801; recipe 2 (learned on accept) makes its item from the
        // material the order hands out
        let mut order = QuestTemplate::new(70);
        order.category = "TASK".into();
        order.max_repeat = 255;
        order.collect = vec![(9500, 2)];
        order.script.start_npcs = vec![801];
        order.script.end_npcs = vec![801];
        order.work_items = vec![9600, 9700];
        data.quests.quests.insert(70, order);
        data.recipes.recipes.insert(2, Recipe { id: 2, skill: ALCHEMY, skillpoint: 1, product: 9500, quantity: 1, components: vec![vec![(9600, 1)]], ..Default::default() });
        data.recipes.by_product.insert(9500, vec![2]);
        data.recipes.work_orders.insert(70, WorkOrder { quest: 70, start_npcs: vec![801], recipe: 2, given: vec![(9600, 3)] });

        let mut brain = Brain::new(Arc::new(data), QuestFocus::All, Race::Elyos, 0);
        let mut world = World::new(1, 1, Position::default());
        world.stats.level = 12;
        world.skill_levels.insert(ESSENCETAPPING, 5);
        world.quests.insert(60, QuestEntry { quest_id: 60, status: quest_status::START, vars: 0 });
        // no craft: the items come from nowhere we know (as before)
        assert!(!matches!(brain.next_task(&world), Some(Task::Buy { .. } | Task::Craft { .. } | Task::Gather { .. })));
        brain.shelved.clear();
        brain.failures.clear();
        // our craft, but not learned yet: the same
        brain.set_craft(Some(ALCHEMY));
        assert!(brain.recipe_for(&world, 9000).is_none());
        // learned: buy the vials, gather the herbs, then craft
        world.skill_levels.insert(ALCHEMY, 1);
        assert_eq!(brain.next_task(&world), Some(Task::Buy { quest: 60, item: 9100, count: 3, npcs: vec![800] }));
        world.inventory.insert(10, (9100, 3));
        assert_eq!(brain.next_task(&world), Some(Task::Gather { quest: 60, npcs: vec![400001] }));
        world.inventory.insert(11, (9200, 6));
        assert_eq!(brain.next_task(&world), Some(Task::Craft { quest: 60, recipe: 1 }));
        // two made: one more craft's worth of components is enough
        world.inventory.insert(12, (9000, 2));
        world.inventory.insert(10, (9100, 1));
        world.inventory.insert(11, (9200, 2));
        assert_eq!(brain.next_task(&world), Some(Task::Craft { quest: 60, recipe: 1 }));
        // all three: hand in
        world.inventory.insert(12, (9000, 3));
        assert_eq!(brain.next_task(&world), Some(Task::Talk { quest: 60, npc: 802, accept: false }));

        // a work order comes before other quests: take it from the master
        brain.set_work_order(Some(70));
        assert_eq!(brain.next_task(&world), Some(Task::Talk { quest: 70, npc: 801, accept: true }));
        // accepted: the recipe is ours with the order (not before), the material is in the cube
        world.quests.insert(70, QuestEntry { quest_id: 70, status: quest_status::START, vars: 0 });
        world.inventory.insert(13, (9600, 3));
        assert!(brain.recipe_for(&world, 9500).is_none());
        world.recipes.insert(2);
        assert_eq!(brain.next_task(&world), Some(Task::Craft { quest: 70, recipe: 2 }));
        world.inventory.insert(14, (9500, 2));
        assert_eq!(brain.next_task(&world), Some(Task::Talk { quest: 70, npc: 801, accept: false }));
        // failed crafts used the material up: stuck, to be given up
        world.inventory.insert(14, (9500, 1));
        world.inventory.remove(&13);
        assert_ne!(brain.next_task(&world).map(|t| t.quest()), Some(70));
        assert_eq!(brain.take_stuck_order(), Some(70));
        // (also when the order has other materials left that the general logic would "use")
        world.inventory.insert(15, (9700, 1));
        brain.set_work_order(Some(70));
        assert_ne!(brain.next_task(&world).map(|t| t.quest()), Some(70));
        assert_eq!(brain.take_stuck_order(), Some(70));
        assert_eq!(brain.work_order(), None);
    }

    /// Seen 2026-11-15: GM-leveled bots in the capitals did work orders all run long (the
    /// Abyss entry quests waited), and an order whose master was out of reach came back on
    /// every step after it was shelved.
    #[test]
    fn abyss_entry_before_work_orders_and_shelved_orders_dropped() {
        use aion_data::{Spot, WorkOrder};
        let mut data = GameData::default();
        let spot = |x: f32| vec![Spot { map_id: 1, x, y: 0.0, z: 0.0 }];
        let mut order = QuestTemplate::new(70);
        order.category = "TASK".into();
        order.max_repeat = 255;
        order.script.start_npcs = vec![801];
        order.script.end_npcs = vec![801];
        data.quests.quests.insert(70, order);
        data.recipes.work_orders.insert(70, WorkOrder { quest: 70, start_npcs: vec![801], recipe: 2, given: vec![] });
        // 1920, done but not handed in: the reward at 802
        let mut entry = QuestTemplate::new(1920);
        entry.category = "QUEST".into();
        entry.script.end_npcs = vec![802];
        data.quests.quests.insert(1920, entry);
        for (npc, x) in [(801, 6.0), (802, 7.0)] {
            data.quests.spawns.insert(npc, spot(x));
        }
        let mut brain = Brain::new(Arc::new(data), QuestFocus::All, Race::Elyos, 0);
        let mut world = World::new(1, 1, Position::default());
        world.stats.level = 40;
        brain.set_work_order(Some(70));
        assert_eq!(brain.next_task(&world), Some(Task::Talk { quest: 70, npc: 801, accept: true }));
        // an Abyss entry quest to advance: it goes first, the order waits
        world.quests.insert(1920, QuestEntry { quest_id: 1920, status: quest_status::REWARD, vars: 0 });
        assert_eq!(brain.next_task(&world).map(|t| t.quest()), Some(1920));
        assert_eq!(brain.work_order(), Some(70));
        world.quests.remove(&1920);
        // the order's master out of reach: shelved, then given up instead of coming back
        brain.shelve(70, "no target");
        assert_ne!(brain.next_task(&world).map(|t| t.quest()), Some(70));
        assert_eq!(brain.take_stuck_order(), Some(70));
        assert_eq!(brain.work_order(), None);
    }

    /// Only real give-ups reach the ledger: a quest set aside for having nothing to do here, or
    /// held back, isn't one, and a shelved quest isn't counted again (2026-11-27: 416 of 526 quests
    /// "hopeless" from bulk "nothing left to try").
    /// The quest log: QUEST-category pickups stop two short of the limit, a mission still starts;
    /// at the limit (or when the server says so) one quest is given up, a shelved one first, never
    /// one that can't be given up.
    #[test]
    fn quest_log_room() {
        let (mut brain, mut world) = world_quests();
        world.stats.level = 30;
        {
            let data = &mut Arc::get_mut(&mut brain.data).expect("only the brain holds the data").quests;
            for id in 1000..1040 {
                let mut t = QuestTemplate::new(id);
                t.category = "QUEST".into();
                t.min_level = 28;
                t.cannot_giveup = id == 1000;
                data.quests.insert(id, t);
            }
        }
        let mission = { let mut t = QuestTemplate::new(2000); t.category = "MISSION".into(); t };
        let side = brain.data.quests.get(1000).unwrap().clone();
        for id in 1000..1037 {
            world.quests.insert(id, QuestEntry { quest_id: id, status: quest_status::START, vars: 0 });
        }
        assert_eq!(brain.quests_in_log(&world), 37);
        assert!(Brain::log_has_room(&side, 37) && !Brain::log_has_room(&side, 38) && Brain::log_has_room(&mission, 39));
        assert_eq!(brain.quest_to_drop(&world).map(|d| d.0), None);
        // the server says it's full: one goes, a shelved one first (1000 can't be given up)
        brain.log_full();
        brain.shelve(1020, "no target");
        assert_eq!(brain.quest_to_drop(&world).map(|d| d.0), Some(1020));
        brain.made_room();
        assert_eq!(brain.quest_to_drop(&world).map(|d| d.0), None);
        // 39 in the log: no mission could start, the lowest that may be given up goes
        for id in 1037..1039 {
            world.quests.insert(id, QuestEntry { quest_id: id, status: quest_status::START, vars: 0 });
        }
        world.quests.remove(&1020);
        world.quests.insert(1039, QuestEntry { quest_id: 1039, status: quest_status::START, vars: 0 });
        assert_eq!(brain.quests_in_log(&world), 39);
        assert_eq!(brain.quest_to_drop(&world).map(|d| d.0), Some(1001));
    }

    /// A hold outlasts quest progress, shelving doesn't (2947's var moves on a death or the
    /// timer while the bot is meant to stay away).
    #[test]
    fn holds_outlast_progress() {
        let (mut brain, _) = world_quests();
        brain.hold(90, "keeps dying in its instance", Duration::from_secs(60));
        brain.shelve(91, "no target");
        for quest_id in [90, 91] {
            brain.progressed(&QuestEntry { quest_id, status: quest_status::START, vars: 6 }, Some(&QuestEntry { quest_id, status: quest_status::START, vars: 5 }));
        }
        assert!(brain.shelved(90) && !brain.shelved(91));
    }

    #[test]
    fn ledger_counts_real_give_ups_once() {
        let (mut brain, _) = world_quests();
        let ledger = SharedLedger::default();
        brain.set_ledger(ledger.clone());
        for _ in 0..5 {
            brain.set_aside(80, "nothing left to try");
            brain.hold(81, "party run given up", Duration::from_secs(60));
        }
        assert_eq!(ledger.lock().unwrap().to_text(), "");
        for _ in 0..5 {
            brain.shelve(82, "no target");
        }
        assert_eq!(ledger.lock().unwrap().to_text(), "82 1 \n");
    }

    /// Against the server data: 1929's handler takes SELECT5_3 (2546) at Ecus at the whole var
    /// value 98 and SELECT6_1_1_1_1 (2720) at 96, and the talk presses 2546 first at 98.
    #[test]
    fn stigma_mission_buttons_past_63() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let brain = Brain::new(data, QuestFocus::CampaignFirst, Race::Elyos, 11);
        let buttons = brain.buttons(1929, 205111);
        assert!(buttons.iter().any(|(b, v)| *b == 2546 && v.contains(&98)), "{buttons:?}");
        assert!(buttons.iter().any(|(b, v)| *b == 2720 && v.contains(&96)), "{buttons:?}");
        let q = QuestEntry { quest_id: 1929, status: quest_status::START, vars: 98 };
        let (mut run, _) = TalkRun::start(6, 205111, 1929, 0, vec![], 0);
        run.set_quest_talk(QuestTalk { buttons, var: q.var(0), vars: q.vars, actions: brain.npc_actions(1929, 205111), ..Default::default() });
        let s = run.on_page(Dialog { object_id: 6, page: 2375, quest_id: 1929 }, &|_| quest_status::START);
        assert_eq!(action_of(&s), 2546);
    }

    /// Against the server data: 2947 at var 5 (kill ten in the Triniel arena on a timer): Aegir
    /// is no NPC of that step (his hints were `onKillEvent`'s var checks), so the bot heads for the
    /// arena portal instead of flying to him while the timer runs out (2026-11-27 loop 5 <-> 6).
    #[test]
    fn arena_step_of_following_through() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let t = data.quests.get(2947).unwrap();
        assert!(t.script.npc_vars.contains(&(204301, vec![7])), "{:?}", t.script.npc_vars);
        let mut brain = Brain::new(data.clone(), QuestFocus::Fastest, Race::Asmodian, 10);
        let mut world = World::new(1, 120010000, Position { x: 1003.0, y: 1527.0, z: 222.2, heading: 0 });
        world.stats.level = 25;
        world.inventory.insert(7, (KINAH, 100_000));
        let q = QuestEntry { quest_id: 2947, status: quest_status::START, vars: 5 };
        world.quests.insert(2947, q);
        assert!(matches!(brain.active_task(&world, &q), Some(Task::Kill { quest: 2947, .. })), "{:?}", brain.active_task(&world, &q));
        assert_eq!(brain.route(&world, &[320090000]), Some((700368, Hop::Portal { dialog: None })));
        // the 10 kills in var 4 (var0 still 5): Garm next, not the arena again (nor Aegir or
        // Kvasir first, though nearer: Garm's dialog is the one checking var 4)
        assert_eq!(t.script.kill_counters, vec![(4, 10)]);
        assert_eq!(t.script.counter_npcs, vec![(204089, 4, 10)]);
        world.position = Position { x: 1281.0, y: 1176.0, z: 215.0, heading: 0 }; // at Kvasir
        let won = QuestEntry { quest_id: 2947, status: quest_status::START, vars: 5 | 10 << 24 };
        world.quests.insert(2947, won);
        assert!(matches!(brain.active_task(&world, &won), Some(Task::Talk { quest: 2947, npc: 204089, .. })), "{:?}", brain.active_task(&world, &won));
        // 9 of 10: still the arena
        let nine = QuestEntry { quest_id: 2947, status: quest_status::START, vars: 5 | 9 << 24 };
        world.quests.insert(2947, nine);
        assert!(matches!(brain.active_task(&world, &nine), Some(Task::Kill { quest: 2947, .. })));
        // the Elyos arena quest counts the same way
        assert_eq!(data.quests.get(1922).unwrap().script.kill_counters, vec![(4, 10)]);
    }

    /// Against the server data: 3076 one step past its last is handed in to its giver, and only waits
    /// while we have to stay on another map.
    #[test]
    fn the_giver_takes_it_past_the_last_step() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut brain = Brain::new(data, QuestFocus::Fastest, Race::Elyos, 11);
        let q = QuestEntry { quest_id: 3076, status: quest_status::START, vars: 2 };
        let mut world = World::new(1, 400010000, Position::default());
        world.stats.level = 48;
        world.quests.insert(3076, q);
        brain.set_stay(Some(400010000));
        assert_eq!(brain.active_task(&world, &q), None);
        assert!(!brain.shelved(3076), "it only waits");
        brain.set_stay(None);
        world.world_id = 210060000;
        assert_eq!(brain.active_task(&world, &q), Some(Task::Talk { quest: 3076, npc: 798155, accept: false }));
        // (asked, and nothing came of it)
        brain.attempts_of(&world, 3076).tried_npcs.push(798155);
        assert_eq!(brain.active_task(&world, &q), None);
        assert!(brain.shelved(3076));
    }

    /// Against the server data: the monster that counts once the other kills are made, quest items whose
    /// zone is on another map, and deaths in an instance a quest takes us into alone.
    #[test]
    fn last_kills_item_zones_and_private_deaths() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut brain = Brain::new(data.clone(), QuestFocus::Fastest, Race::Elyos, 11);
        let mut world = World::new(1, 210030000, Position::default());
        world.stats.level = 20;
        let at = |quest_id, vars| QuestEntry { quest_id, status: quest_status::START, vars };
        let mut kills = |quest, vars, map| {
            world.world_id = map;
            let q = at(quest, vars);
            world.quests = HashMap::from([(quest, q)]);
            match brain.active_task(&world, &q) {
                Some(Task::Kill { npcs, .. }) => npcs,
                Some(Task::Talk { npc, .. }) => {
                    // (the giver first: then without them)
                    brain.attempts_of(&world, quest).tried_npcs.push(npc);
                    match brain.active_task(&world, &q) {
                        Some(Task::Kill { npcs, .. }) => npcs,
                        other => panic!("{other:?}"),
                    }
                }
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(kills(14013, 28993, 210030000), [210202]);
        assert!(!data.quests.get(2947).unwrap().script.last_kills.iter().any(|(n, _)| !n.is_empty()));

        // 1373: its zone isn't in Sanctum
        let script = &data.quests.get(1373).unwrap().script;
        let maps = brain.use_zone_maps(script, 182201372);
        assert!(!maps.is_empty() && !maps.contains(&110010000), "{maps:?}");
        world.world_id = 110010000;
        world.inventory.insert(5, (182201372, 1));
        let q = at(1373, 0);
        world.quests = HashMap::from([(1373, q)]);
        assert!(!matches!(brain.active_task(&world, &q), Some(Task::UseItem { .. })));

        world.quests = HashMap::from([(14047, at(14047, 5))]);
        world.world_id = 310100000;
        assert_eq!(brain.private_quest_died(&world, 0, Some(233877)), Some(14047));
        assert_eq!(brain.private_quest_died(&world, 1562, Some(233877)), Some(14047));
        assert_eq!(brain.private_quest_died(&world, 14047, Some(214524)), Some(14047));
        assert_eq!(brain.private_quest_died(&world, 0, Some(214524)), None);
        world.world_id = 210040000;
        assert_eq!(brain.private_quest_died(&world, 14047, Some(233877)), None);
    }

    /// Against the server data: monsters whose counter is full are left out (14013 at 5 of 5 and 0 of 7),
    /// in every quest that counts kills in another var.
    #[test]
    fn no_kills_for_a_full_counter() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let left = |quest_id: u32, vars: u32| {
            let mut npcs = kills_left(&data.quests.get(quest_id).unwrap().script, &QuestEntry { quest_id, status: quest_status::START, vars });
            npcs.sort_unstable();
            npcs
        };
        // the last monster, 210202, only once both are full (`last_kills`)
        assert_eq!(left(14013, 1), [210126, 210200, 210201]);
        assert_eq!(left(14013, 321), [210200, 210201]);
        assert_eq!(left(14013, 1 | 7 << 12), [210126]);
        assert_eq!(left(14012, 1 | 5 << 6), [210157]);
        assert_eq!(left(14012, 1 | 3 << 12), [210145, 210146]);
        // var 0 counts the first two of 3329, var 1 the others
        assert_eq!(left(3329, 4), [210914, 210932]);
        assert_eq!(left(3329, 6 << 6), [210887, 210912]);
        // 3502: the controller at 1, the generators in a var each, Anuhart at 2
        assert_eq!(left(3502, 1), [214894, 214895, 214896, 214897]);
        assert_eq!(left(3502, 2 | 1 << 6), [214896, 214897, 214904]);
        // one counter for all: all of them, to the end
        for quest in [1922, 2947] {
            let all = data.quests.get(quest).unwrap().script.kill_npcs.len();
            assert!(all > 0 && left(quest, 5).len() == all && left(quest, 5 | 9 << 24).len() == all, "{quest}");
        }
        // no counters at all: untouched
        for t in data.quests.quests.values().filter(|t| t.script.kill_counters.is_empty()) {
            let q = QuestEntry { quest_id: t.id, status: quest_status::START, vars: 1 };
            assert_eq!(kills_left(&t.script, &q), t.script.kill_npcs, "{}", t.id);
        }

        // and the task itself
        let mut brain = Brain::new(data.clone(), QuestFocus::Fastest, Race::Elyos, 11);
        let mut world = World::new(1, 210030000, Position::default());
        world.stats.level = 13;
        let q = QuestEntry { quest_id: 14013, status: quest_status::START, vars: 321 };
        world.quests.insert(14013, q);
        brain.attempts_of(&world, 14013).tried_npcs.push(203129);
        let task = brain.active_task(&world, &q);
        assert!(matches!(&task, Some(Task::Kill { npcs, .. }) if npcs.len() == 2 && !npcs.contains(&210126)), "{task:?}");
    }

    /// Against the server data: once 24015's totems are being counted (2-4), not back to Taora, whose
    /// button sets the quest to 1 at any step; at 0 to her.
    #[test]
    fn no_talk_that_sets_the_quest_back() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let s = &data.quests.get(24015).unwrap().script;
        assert_eq!(s.step_resets, [(203669, 1)]);
        assert!(s.kill_vars.iter().any(|&(from, to)| (from..to).contains(&4)), "{:?}", s.kill_vars);
        let at = data.quests.spots(203669, 220030000).next().unwrap();
        for var in 0..=4 {
            let mut brain = Brain::new(data.clone(), QuestFocus::Fastest, Race::Asmodian, 1);
            let mut world = World::new(1, 220030000, Position { x: at.x, y: at.y, z: at.z, heading: 0 });
            world.stats.level = 20;
            let q = QuestEntry { quest_id: 24015, status: quest_status::START, vars: var };
            world.quests.insert(24015, q);
            // (Suthran is asked in vain first, or not)
            brain.attempts_of(&world, 24015).tried_npcs.push(203557);
            let task = brain.active_task(&world, &q);
            if var < 2 {
                assert_eq!(task, Some(Task::Talk { quest: 24015, npc: 203669, accept: false }), "{var}");
            } else {
                assert_eq!(task, Some(Task::Kill { quest: 24015, npcs: vec![700099] }), "{var}");
            }
        }
        // whole-var steps (3940's 306): her last page is still asked for
        assert!(data.quests.get(3940).unwrap().script.max_step.is_none() && data.quests.get(4944).unwrap().script.max_step.is_none());
    }

    /// Against the server data: ore that takes a tool (28819's, `checkType` 2) isn't for us without it,
    /// nor is the quest; the nodes a worn item only makes richer (`checkType` 1) are.
    #[test]
    fn nodes_that_need_a_tool() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        const TOOL: u32 = 169405200;
        assert_eq!(data.quests.gather_items.get(&403502), Some(&(TOOL, 1)));
        let brain = Brain::new(data.clone(), QuestFocus::Fastest, Race::Asmodian, 1);
        let mut world = World::new(1, 710010000, Position::default());
        world.stats.level = 40;
        world.skill_levels.insert(30002, 499);
        let ore = data.quests.get(28819).unwrap();
        assert!(!brain.can_gather(&world, 403502) && brain.gathering_beyond_us(&world, ore));
        world.inventory.insert(5, (TOOL, 1));
        assert!(brain.can_gather(&world, 403502) && !brain.gathering_beyond_us(&world, ore));
        world.inventory.clear();
        // the quest gives the tool itself: possible
        let mut given = ore.clone();
        given.work_items.push(TOOL);
        assert!(!brain.gathering_beyond_us(&world, &given));
        // (1682's tea, from nodes with `checkType` 1)
        assert!(data.quests.gather_sources[&152000415].iter().all(|g| data.quests.gather_limits[g].req_item != 0 && brain.can_gather(&world, *g)));
    }

    /// Against the server data: Java quests no NPC starts aren't fetched from their talk NPCs, but for
    /// those the server starts on entering the NPC's map.
    #[test]
    fn quests_no_npc_starts() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        for quest in [1847, 1107, 1607, 3058, 4087, 1701, 2701] {
            assert!(starters(data.quests.get(quest).unwrap()).is_empty(), "{quest}");
        }
        assert_eq!(starters(data.quests.get(14010).unwrap()), [203098]);
        assert!(!starters(data.quests.get(24010).unwrap()).is_empty());
        for race in [Race::Elyos, Race::Asmodian] {
            let brain = Brain::new(data.clone(), QuestFocus::Fastest, race, 1);
            assert!(!brain.pickups.iter().any(|p| [1847, 4087].contains(&p.quest)));
        }
    }

    /// Against the server data: coin shops (TODO 24). Bronze-coin gear has its coin price, and
    /// both capitals have coin shops.
    #[test]
    fn coin_shops() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = GameData::load(std::path::Path::new(&dir)).unwrap();
        let priced: Vec<u32> = data.quests.coin_sold_by.keys().copied().filter(|i| data.items.get(*i).is_some_and(|t| t.coin_price.is_some())).collect();
        let bronze = priced.iter().filter(|i| data.items.get(**i).is_some_and(|t| t.coin_price.is_some_and(|(c, _)| c == 186000002 || c == 186000007))).count();
        let on = |map: u32| data.quests.coin_sold_by.values().flatten().any(|n| data.quests.spots(*n, map).next().is_some());
        eprintln!("{} coin-shop items, {} priced, {} in bronze coins", data.quests.coin_sold_by.len(), priced.len(), bronze);
        assert!(bronze > 0 && on(110010000) && on(120010000));
    }

    /// Against the server data: only NPCs that offer BUY sell. Broker 798056 in Pandaemonium has
    /// a trade list too but no BUY (2026-11-27: 567 waited for its list for 2960's 169300005).
    #[test]
    fn sellers_offer_buy() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = GameData::load(std::path::Path::new(&dir)).unwrap();
        let sellers = &data.quests.sold_by[&169300005];
        assert!(!sellers.contains(&798056) && !sellers.is_empty(), "{sellers:?}");
        let npcs: std::collections::BTreeSet<u32> = data.quests.sold_by.values().flatten().copied().collect();
        assert!(npcs.iter().all(|n| data.quests.npc(*n).is_none_or(|t| t.func_dialogs.is_empty() || t.sells())));
        eprintln!("{} selling NPCs for {} items", npcs.len(), data.quests.sold_by.len());
    }

    /// Against the server data: missions the server hands out itself have no starter to fetch.
    #[test]
    fn auto_started_missions_are_not_pickups() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let t = data.quests.get(24016).unwrap();
        assert!(auto_started(t), "{:?}", t.script.events);
        assert!(starters(t).is_empty());
        // 2302 is started at Frenai
        assert_eq!(starters(data.quests.get(2302).unwrap()), vec![204324]);
        let brain = Brain::new(data.clone(), QuestFocus::CampaignFirst, Race::Asmodian, 11);
        assert!(!brain.pickups.iter().any(|p| p.quest == 24016));
        let auto = data.quests.quests.values().filter(|t| auto_started(t)).count();
        let dropped = data.quests.quests.values().filter(|t| auto_started(t) && (t.is_campaign() || t.is_side())).count();
        eprintln!("auto-started java quests: {auto} ({dropped} campaign/side)");
    }

    /// Against the server data: 2042's ring run (70 s timer) goes before any talk, from the
    /// ring of the step we are at; not before the talk that starts it, nor after a time-out.
    #[test]
    fn ring_runs_go_first_on_the_clock() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let s = &data.quests.get(2042).unwrap().script;
        assert!(s.timed());
        let mut steps = s.ring_vars.clone();
        steps.sort_unstable();
        assert_eq!(steps, vec![2, 3, 4, 5, 6, 7]);
        let mut brain = Brain::new(data.clone(), QuestFocus::CampaignFirst, Race::Asmodian, 11);
        let mut world = World::new(1, 220020000, Position { x: 263.0, y: 2290.0, z: 450.0, heading: 0 });
        world.stats.level = 25;
        let at = |vars: u32| QuestEntry { quest_id: 2042, status: quest_status::START, vars };
        let rings = |task: Option<Task>| match task {
            Some(Task::Rings { rings, .. }) => Some(rings.len()),
            _ => None,
        };
        assert_eq!(rings(brain.active_task(&world, &at(2))), Some(6));
        assert_eq!(rings(brain.active_task(&world, &at(4))), Some(4), "on from the third ring");
        assert_eq!(rings(brain.active_task(&world, &at(1))), None, "the talk starts the clock");
        assert_eq!(rings(brain.active_task(&world, &at(9))), None, "timed out: the talk again");
        // flown at this step already: the rest of the quest's ways
        world.quests.insert(2042, at(2));
        brain.rings_flown(&world, 2042);
        assert_eq!(rings(brain.ring_run(&world, &at(2), s, true)), None);
    }

    /// Against the server data: 1354's rings (120 s timer) go from step 1, in the handler's order.
    #[test]
    fn practical_aerobatics_is_a_ring_run() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let s = &data.quests.get(1354).unwrap().script;
        assert!(s.timed());
        assert_eq!(s.ring_vars, (1..=7).collect::<Vec<u8>>());
        let mut brain = Brain::new(data.clone(), QuestFocus::Fastest, Race::Elyos, 11);
        let mut world = World::new(1, 210020000, Position { x: 408.0, y: 398.0, z: 275.0, heading: 0 });
        world.stats.level = 29;
        let at = |vars: u32| QuestEntry { quest_id: 1354, status: quest_status::START, vars };
        assert_eq!(brain.active_task(&world, &at(0)), Some(Task::Talk { quest: 1354, npc: 203983, accept: false }));
        for (step, left) in [(1, 7), (3, 5), (7, 1)] {
            let Some(Task::Rings { rings, .. }) = brain.active_task(&world, &at(step)) else { panic!("step {step}") };
            assert_eq!(rings.len(), left);
            assert_eq!(rings[0].0, data.travel.rings[&s.rings[step as usize - 1]].center);
        }
        // the NPC out of reach: no rings without the clock
        world.quests.insert(1354, at(0));
        let spot = data.quests.spots(203983, 210020000).next().unwrap();
        brain.spot_unreachable(&world, 203983, Position { x: spot.x, y: spot.y, z: spot.z, heading: 0 });
        brain.npc_useless(&world, 1354, 203983);
        assert!(!matches!(brain.active_task(&world, &at(0)), Some(Task::Rings { .. })));
    }

    /// Against the server data: an NPC without a path from here is tried again from elsewhere.
    #[test]
    fn out_of_reach_only_from_where_we_looked() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut brain = Brain::new(data.clone(), QuestFocus::Fastest, Race::Elyos, 11);
        // in Eltnen's town, 1498 to hand in
        let mut world = World::new(1, 210020000, Position { x: 264.9, y: 2793.9, z: 272.9, heading: 0 });
        world.stats.level = 29;
        let q = QuestEntry { quest_id: 1498, status: quest_status::REWARD, vars: 0 };
        world.quests.insert(1498, q);
        let talk = Some(Task::Talk { quest: 1498, npc: 204004, accept: false });
        assert_eq!(brain.active_task(&world, &q), talk);
        let Some(Location::Spot(spot)) = brain.locate(&world, 204004) else { panic!() };
        assert!(!brain.spot_unreachable(&world, 204004, spot));
        brain.npc_useless(&world, 1498, 204004);
        assert_ne!(brain.active_task(&world, &q), talk);
        // off a flight, on the other side
        world.position = Position { x: 1233.4, y: 2694.4, z: 307.3, heading: 0 };
        assert_eq!(brain.active_task(&world, &q), talk);
        // a talk that led nowhere counts from anywhere
        brain.npc_useless(&world, 1498, 204004);
        world.position = Position { x: 264.9, y: 2793.9, z: 272.9, heading: 0 };
        assert_ne!(brain.active_task(&world, &q), talk);
    }

    /// Against the server data: NPCs with nothing for the quest as it stands aren't talked to.
    #[test]
    fn no_talks_with_npcs_of_other_steps() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut brain = Brain::new(data, QuestFocus::Fastest, Race::Elyos, 11);
        let talks = |task: Option<Task>| if let Some(Task::Talk { npc, .. }) = task { Some(npc) } else { None };
        let at = |quest_id, vars| QuestEntry { quest_id, status: quest_status::START, vars };

        // 14042: Dactyl at step 2, at step 3 the prisoner, who isn't there: nobody
        let mut world = World::new(1, 400010000, Position { x: 2876.0, y: 1024.9, z: 1528.0, heading: 0 });
        world.stats.level = 29;
        world.quests.insert(14042, at(14042, 2));
        assert_eq!(talks(brain.active_task(&world, &at(14042, 2))), Some(278590));
        world.quests.insert(14042, at(14042, 3));
        assert_eq!(talks(brain.active_task(&world, &at(14042, 3))), None);

        // 14022 in Eltnen's town: Kimeia out of reach from there, not back to Diomedes
        let mut world = World::new(1, 210020000, Position { x: 344.5, y: 2723.5, z: 263.9, heading: 0 });
        world.stats.level = 29;
        let q = at(14022, 1);
        world.quests.insert(14022, q);
        assert_eq!(talks(brain.active_task(&world, &q)), Some(203996));
        let Some(Location::Spot(spot)) = brain.locate(&world, 203996) else { panic!() };
        assert!(!brain.spot_unreachable(&world, 203996, spot));
        brain.npc_useless(&world, 14022, 203996);
        assert_eq!(talks(brain.active_task(&world, &q)), None);

        // the giver of a report (1465), of a hunt with nothing killed (16905)
        for quest in [1465, 16905] {
            world.quests.insert(quest, at(quest, 0));
            assert_eq!(talks(brain.active_task(&world, &at(quest, 0))), None, "{quest}");
        }
        // of items to bring (1455): once we have them
        world.quests.insert(1455, at(1455, 0));
        assert_ne!(talks(brain.active_task(&world, &at(1455, 0))), Some(798049));
        world.inventory.insert(9, (152000304, 4));
        assert_eq!(talks(brain.active_task(&world, &at(1455, 0))), Some(798049));
    }

    /// A quest whose targets are never found: ten minutes twice, then an hour.
    #[test]
    fn no_target_again_and_again() {
        let (mut brain, _) = world_quests();
        for (round, wait) in [(1, SHELVE_FOR), (2, SHELVE_FOR), (3, SHELVE_LONG)] {
            brain.shelved.clear();
            for _ in 0..MAX_FAILURES {
                brain.failed(10, NO_TARGET);
            }
            let left = brain.shelved[&10].duration_since(Instant::now());
            assert!(left <= wait && left + Duration::from_secs(60) > wait, "round {round}: {left:?}");
        }
    }

    /// Against the server data: 24021's Deputy Lamipedon has one spot: waited for there, not from
    /// afar.
    #[test]
    fn a_lone_monster_is_waited_for() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut brain = Brain::new(data.clone(), QuestFocus::Fastest, Race::Asmodian, 11);
        let mut world = World::new(1, 220020000, Position { x: 630.0, y: 915.0, z: 360.0, heading: 0 });
        let kill = Task::Kill { quest: 24021, npcs: vec![212649] };
        let look = |brain: &mut Brain, world: &World| {
            for _ in 0..MAX_FAILURES {
                brain.note_rare(world, Some(&kill));
                brain.failed(24021, NO_TARGET);
            }
            brain.shelved(24021)
        };
        world.position = Position { x: 1144.0, y: 910.0, z: 381.0, heading: 0 };
        assert!(!look(&mut brain, &world));
        // other reasons count there too
        world.position = Position { x: 630.0, y: 915.0, z: 360.0, heading: 0 };
        assert!(look(&mut brain, &world));
    }

    /// Against the server data: alone in Beluslan at level 23 with the fare, off to a map of ours to
    /// hunt on; without it, or in a group, no.
    #[test]
    fn leaves_a_map_far_above_us() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut brain = Brain::new(data.clone(), QuestFocus::Fastest, Race::Asmodian, 11);
        let mut world = World::new(1, 220040000, Position { x: 400.0, y: 400.0, z: 220.0, heading: 0 });
        world.stats.level = 23;
        world.inventory.insert(7, (KINAH, 1154));
        assert_eq!(brain.leave_task(&world), None);
        assert!(brain.fare_short(&world).is_some_and(|f| f > 1154));
        world.inventory.insert(7, (KINAH, 100_000));
        assert_eq!(brain.fare_short(&world), None);
        // to Morheim: 204724's teleport there
        assert_eq!(brain.leave_task(&world), Some(Task::Travel { quest: 0, npc: 204724, hop: Hop::Teleporter { loc_id: 10 } }));
        world.group = Some(Default::default());
        assert_eq!(brain.leave_task(&world), None);
        world.group = None;
        // a map of our level
        world.stats.level = 40;
        assert_eq!(brain.leave_task(&world), None);
        // a capital with nothing for us: to a map with something to hunt, but for a full experience bar
        world.world_id = 120010000;
        world.position = Position { x: 1300.0, y: 1400.0, z: 210.0, heading: 0 };
        assert!(matches!(brain.leave_task(&world), Some(Task::Travel { quest: 0, .. })));
        world.exp = Some((400, 400));
        assert_eq!(brain.leave_task(&world), None);
    }

    /// Against the server data: 24022's Dead Fire wants a piece of meat that only drops at that step and
    /// that no `collect_item` tells of (2026-12-24: 6 bots at the fire without it, none got past it).
    #[test]
    fn the_meat_before_the_fire() {
        const QUEST: u32 = 24022;
        const MEAT: u32 = 182215365;
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        // no other quest is asked for more than before
        let with: Vec<(u32, Vec<u32>)> = data.quests.quests.values().filter(|t| !t.step_items.is_empty()).map(|t| (t.id, t.step_items.clone())).collect();
        assert_eq!(with, [(QUEST, vec![MEAT])]);

        let mut brain = Brain::new(data.clone(), QuestFocus::Fastest, Race::Asmodian, 1);
        let fire = data.quests.spots(700246, 220020000).next().unwrap();
        let mut world = World::new(1, 220020000, Position { x: fire.x, y: fire.y, z: fire.z, heading: 0 });
        world.stats.level = 30;
        let at = |var| QuestEntry { quest_id: QUEST, status: quest_status::START, vars: var };
        // at step 3 without the meat: whoever drops it; with it: the fire
        assert_eq!(brain.active_task(&world, &at(3)), Some(Task::Kill { quest: QUEST, npcs: vec![212431, 212432] }));
        world.inventory.insert(9, (MEAT, 1));
        assert_eq!(brain.active_task(&world, &at(3)), Some(Task::Talk { quest: QUEST, npc: 700246, accept: false }));
        // at no other step
        world.inventory.clear();
        assert!(!matches!(brain.active_task(&world, &at(2)), Some(Task::Kill { .. })));
    }

    /// Against the server data: Kromede's Trial has two exits to the same place, the near one first
    /// from its entrance (2026-12-24: 556 only ever tried the one in the treasury). Its quest held
    /// until the next level stays held through whatever ends a shelving, and meanwhile nothing in
    /// there is worth going on with.
    #[test]
    fn kromedes_trial_exits_and_hold() {
        const MAP: u32 = 300230000;
        const QUEST: u32 = 18602;
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut brain = Brain::new(data, QuestFocus::Fastest, Race::Elyos, 11);
        let mut world = World::new(1, MAP, Position { x: 248.0, y: 244.0, z: 189.0, heading: 0 });
        world.stats.level = 40;
        let exit = Hop::Portal { dialog: None };
        let npcs = |ways: Vec<((u32, Hop), Position)>| ways.into_iter().map(|((n, _), _)| n).collect::<Vec<_>>();
        for asked in [700928, 700949] {
            assert_eq!(npcs(brain.same_ways(&world, asked, exit)), [700949, 700928]);
        }
        // the near one did nothing: only the other is left
        brain.hop_failed(700949, exit);
        assert_eq!(npcs(brain.same_ways(&world, 700928, exit)), [700928]);

        let at = |status, vars| QuestEntry { quest_id: QUEST, status, vars };
        world.quests.insert(QUEST, at(quest_status::START, 1));
        assert_eq!(brain.solo_quests_here(&world), [QUEST]);
        // (a shut door shelves it as well: no reason to give up)
        brain.set_aside(QUEST, "nothing left to try");
        assert!(!brain.given_up_here(&world));

        brain.hold_until_level(QUEST, "too hard at our level", 40);
        assert!(brain.given_up_here(&world));
        brain.progressed(&at(quest_status::START, 2), Some(&at(quest_status::START, 1)));
        brain.forget_unreachable();
        brain.set_stay(Some(MAP));
        brain.set_stay(None);
        brain.release_level_holds(40);
        assert!(brain.shelved(QUEST));
        brain.release_level_holds(41);
        assert!(!brain.shelved(QUEST) && !brain.given_up_here(&world));
        // gear that was behind our level when it was held, and no longer is
        brain.set_under_geared(true);
        brain.hold_until_level(QUEST, "too hard at our level", 41);
        brain.release_level_holds(41);
        assert!(brain.shelved(QUEST));
        brain.set_under_geared(false);
        brain.release_level_holds(41);
        assert!(!brain.shelved(QUEST));
        // the hold of an earlier session
        brain.resume_level_hold(QUEST, 41, false);
        brain.release_level_holds(41);
        assert!(brain.given_up_here(&world));
        brain.release_level_holds(42);
        assert!(!brain.given_up_here(&world));
        // not in there
        world.world_id = 210040000;
        assert!(brain.solo_quests_here(&world).is_empty());
    }

    /// Against the server data: an NPC on another map costs the hops and the walk from where they
    /// leave us, and the walk on goes from there (556 ping-ponged Eltnen <-> Heiron).
    #[test]
    fn other_map_legs_count_the_walk_there() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let brain = Brain::new(data.clone(), QuestFocus::Fastest, Race::Elyos, 11);
        // at Eltnen's teleporter, as 556 after its hop
        let mut world = World::new(1, 210020000, Position { x: 344.6, y: 2725.9, z: 264.2, heading: 0 });
        world.stats.level = 39;
        world.inventory.insert(7, (KINAH, 10_000_000));
        for t in data.quests.quests.values().filter(|t| t.min_level < 30) {
            world.completed.insert(t.id, 1);
        }
        let pace = PaceView::prior(39);
        // 205229 stands in Heiron
        assert!(matches!(brain.locate(&world, 205229), Some(Location::Travel { .. })));
        let mut from = Place { map: world.world_id, at: world.position };
        let far = brain.leg(&world, &pace, &mut from, 205229);
        let spot = data.quests.spots(205229, 210040000).next().unwrap();
        assert_eq!((from.map, from.at.x, from.at.y), (210040000, spot.x, spot.y), "the walk on starts at the NPC");
        assert!(far > 2.0 * xp::HOP_SECS + 1.0, "{far}");
    }

    #[test]
    fn no_open_map_needs_an_instance_on_the_way() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        for (race, start) in [(Race::Asmodian, 220010000), (Race::Elyos, 210010000)] {
            let brain = Brain::new(data.clone(), QuestFocus::CampaignFirst, race, 11);
            let mut world = World::new(1, start, Position::default());
            world.stats.level = 65;
            world.inventory.insert(7, (KINAH, 100_000_000));
            for t in data.quests.quests.values() {
                world.completed.insert(t.id, 1);
            }
            // every open map a walk over all edges finds, instances or not
            let mut seen = std::collections::BTreeSet::from([start]);
            let mut todo = vec![start];
            while let Some(m) = todo.pop() {
                for e in brain.edges.get(&m).into_iter().flatten() {
                    if seen.insert(e.to_map) {
                        todo.push(e.to_map);
                    }
                }
            }
            let open: Vec<u32> = seen.iter().copied().filter(|m| !data.travel.is_instance(*m) && *m != start).collect();
            let lost: Vec<u32> = open.iter().copied().filter(|m| brain.route(&world, &[*m]).is_none()).collect();
            eprintln!("{race:?}: {} open maps in the graph, lost without instances: {lost:?}", open.len());
            assert!(lost.is_empty(), "{race:?}: only through instances: {lost:?}");
        }
        // Morheim, poor: bot 533's route through Nochsana's portal 800510 is gone
        let brain = Brain::new(data.clone(), QuestFocus::CampaignFirst, Race::Asmodian, 11);
        let mut world = World::new(1, 220020000, Position::default());
        world.stats.level = 20;
        world.inventory.insert(7, (KINAH, 1661));
        assert!(brain.route(&world, &[220030000]).is_none_or(|(npc, _)| npc != 800510));
    }

    #[test]
    fn gathered_items_are_gathered_even_with_unspawned_sources() {
        let mut q = aion_data::QuestData::default();
        q.gatherables.insert(400601); // 400603 yields the same item but has no spawns
        assert!(matches!(collect_task(&q, 1206, vec![400601, 400603], true), Task::Gather { .. }));
        assert!(matches!(collect_task(&q, 1206, vec![400601], false), Task::Gather { .. }));
        // a quest drop from monsters stays a kill
        assert!(matches!(collect_task(&q, 1, vec![210411], false), Task::Kill { .. }));
    }

    #[test]
    fn starting_zone_teleporters_need_ascension() {
        use aion_data::{Point, Spot, TeleLocation, TeleportKind};
        let mut data = GameData {
            skills: Default::default(),
            motions: Default::default(),
            quests: Default::default(),
            travel: Default::default(),
            items: Default::default(),
            decomposables: Default::default(),
            doors: Default::default(),
            solo_quests: Default::default(),
            group_quests: Default::default(),
            siege: Default::default(),
            recipes: Default::default(),
            xp: Default::default(),
        };
        let loc = TeleLocation { loc_id: 4, kind: TeleportKind::Regular, teleport_id: 0, price: 800, required_quest: None };
        for npc in [203194, 900] {
            data.quests.spawns.insert(npc, vec![Spot { map_id: 1, x: 0.0, y: 0.0, z: 0.0 }]);
            data.travel.teleporters.insert(npc, vec![loc]);
        }
        data.travel.teleport_locations.insert(4, Point { map_id: 2, x: 0.0, y: 0.0, z: 0.0 });
        let edges = travel_edges(&data, QuestRace::All);
        let need = |npc| edges[&1].iter().find(|e| e.npc == npc).map(|e| e.quest_reqs.clone());
        assert_eq!(need(203194), Some(vec![QuestReq::done(1006)]));
        assert_eq!(need(900), Some(vec![]));
    }

    /// Teleports that stay on the map (the Abyss landings' teleporters) are shortcuts like
    /// flight transports; those into a fortress only for the race that holds it.
    #[test]
    fn teleports_within_a_map_are_shortcuts() {
        use aion_data::{Point, Spot, TeleLocation, TeleportKind};
        use aion_proto::game::sm::SiegeLoc;
        let mut data = GameData {
            skills: Default::default(),
            motions: Default::default(),
            quests: Default::default(),
            travel: Default::default(),
            items: Default::default(),
            decomposables: Default::default(),
            doors: Default::default(),
            solo_quests: Default::default(),
            group_quests: Default::default(),
            siege: Default::default(),
            recipes: Default::default(),
            xp: Default::default(),
        };
        let loc = |loc_id, price| TeleLocation { loc_id, kind: TeleportKind::Regular, teleport_id: 0, price, required_quest: None };
        // the teleporter stands on map 4: to an island on it (loc 42), into a fortress on it
        // (loc 36: Siel's Western, 1131), to another map (loc 4), and a flight with no path
        data.quests.spawns.insert(900, vec![Spot { map_id: 4, x: 10.0, y: 20.0, z: 30.0 }]);
        data.travel.teleporters.insert(900, vec![loc(42, 1500), loc(36, 2300), loc(4, 500), TeleLocation { loc_id: 43, kind: TeleportKind::Flight, teleport_id: 43001, price: 1200, required_quest: None }]);
        data.travel.teleport_locations.insert(42, Point { map_id: 4, x: 900.0, y: 800.0, z: 70.0 });
        data.travel.teleport_locations.insert(36, Point { map_id: 4, x: 500.0, y: 500.0, z: 50.0 });
        data.travel.teleport_locations.insert(4, Point { map_id: 2, x: 0.0, y: 0.0, z: 0.0 });
        data.travel.teleport_locations.insert(43, Point { map_id: 4, x: 0.0, y: 0.0, z: 0.0 });
        let all = flights(&data, QuestRace::Elyos);
        assert_eq!(all.keys().copied().collect::<Vec<_>>(), vec![4], "nothing for the other map");
        let mut locs: Vec<(u32, Option<u32>)> = all[&4].iter().map(|f| (f.loc_id, f.fortress)).collect();
        locs.sort_unstable();
        assert_eq!(locs, vec![(36, Some(1131)), (42, None)]);
        let island = all[&4].iter().find(|f| f.loc_id == 42).unwrap();
        assert_eq!((island.npc, island.price, island.seconds), (900, 1500, TELEPORT_SECONDS));
        assert_eq!((island.start.x, island.start.z, island.end.x, island.end.z), (10.0, 30.0, 900.0, 70.0));
        // the travel graph between maps still has only the hop to map 2
        let edges = travel_edges(&data, QuestRace::Elyos);
        assert_eq!(edges[&4].iter().map(|e| e.to_map).collect::<Vec<_>>(), vec![2]);

        let usable = |world: &World, race| {
            let mut v: Vec<u32> = usable_flights(&all, world, race).map(|f| f.loc_id).collect();
            v.sort_unstable();
            v
        };
        let mut world = World::new(1, 4, Position::default());
        assert!(usable(&world, QuestRace::Elyos).is_empty(), "no kinah");
        let race = |world: &World| open_flights(&all, world, QuestRace::Elyos).map(|f| f.loc_id).collect::<Vec<_>>();
        assert_eq!(race(&world), vec![42], "one with kinah may take it");
        world.inventory.insert(7, (KINAH, 2000));
        assert_eq!(usable(&world, QuestRace::Elyos), vec![42], "the fortress costs more, and isn't ours");
        world.inventory.insert(7, (KINAH, 50_000));
        assert_eq!(usable(&world, QuestRace::Elyos), vec![42], "no siege state: not ours");
        let held = |race, can_teleport| SiegeLoc { id: 1131, legion_id: 0, race, vulnerable: false, can_teleport, next_state: 0 };
        world.sieges.insert(1131, held(0, true));
        assert_eq!(usable(&world, QuestRace::Elyos), vec![36, 42]);
        assert_eq!(usable(&world, QuestRace::Asmodians), vec![42], "held by the other race");
        world.sieges.insert(1131, held(0, false));
        assert_eq!(usable(&world, QuestRace::Elyos), vec![42], "ours, but it takes no teleports now");
        // on another map: none of them
        world.world_id = 2;
        assert!(usable(&world, QuestRace::Elyos).is_empty());
    }

    /// Map 1 (here) has a teleporter to map 2 (500 kinah) and map 3 (50 000 kinah). Quest 10
    /// starts here (level 3), 20 on map 2 (level 10), 30 on map 3 (level 11), 40 on map 2
    /// (level 11, needs quest 99 done).
    fn world_quests() -> (Brain, World) {
        use aion_data::{Point, Spot, TeleLocation, TeleportKind};
        let mut data = GameData {
            skills: Default::default(),
            motions: Default::default(),
            quests: Default::default(),
            travel: Default::default(),
            items: Default::default(),
            decomposables: Default::default(),
            doors: Default::default(),
            solo_quests: Default::default(),
            group_quests: Default::default(),
            siege: Default::default(),
            recipes: Default::default(),
            xp: Default::default(),
        };
        for (id, min_level, npc, map, requires) in [(10, 3, 100, 1, None), (20, 10, 200, 2, None), (30, 11, 300, 3, None), (40, 11, 400, 2, Some(99))] {
            let mut t = QuestTemplate::new(id);
            t.category = "QUEST".into();
            t.min_level = min_level;
            t.requires.extend(requires);
            t.start_conditions.extend(requires.map(|r| aion_data::StartCondition { finished: vec![r], ..Default::default() }));
            t.script.kind = "report_to".into();
            t.script.start_npcs = vec![npc];
            t.script.talk_npcs = vec![npc];
            data.quests.quests.insert(id, t);
            data.quests.spawns.insert(npc, vec![Spot { map_id: map, x: 0.0, y: 0.0, z: 0.0 }]);
        }
        data.quests.spawns.insert(900, vec![Spot { map_id: 1, x: 5.0, y: 0.0, z: 0.0 }]);
        let loc = |loc_id, price| TeleLocation { loc_id, kind: TeleportKind::Regular, teleport_id: 0, price, required_quest: None };
        data.travel.teleporters.insert(900, vec![loc(1, 500), loc(2, 50_000)]);
        data.travel.teleport_locations.insert(1, Point { map_id: 2, x: 0.0, y: 0.0, z: 0.0 });
        data.travel.teleport_locations.insert(2, Point { map_id: 3, x: 0.0, y: 0.0, z: 0.0 });
        let brain = Brain::new(Arc::new(data), QuestFocus::All, Race::Elyos, 0);
        let mut world = World::new(1, 1, Position { x: 0.0, y: 0.0, z: 0.0, heading: 0 });
        world.stats.level = 11;
        world.nearby_quests = vec![(10, true)];
        world.inventory.insert(7, (KINAH, 1_000));
        (brain, world)
    }

    /// The stigma quests' step: at the whole var value 99 with the quest stigma in the cube,
    /// equip it; at another step, or once tried, not.
    #[test]
    fn equip_step_of_the_stigma_quest() {
        let (mut brain, mut world) = world_quests();
        let mut t = QuestTemplate::new(50);
        t.category = "MISSION".into();
        t.script.kind = "java".into();
        t.script.talk_npcs = vec![100];
        t.script.npc_vars = vec![(100, vec![99 & 0x3f])];
        t.script.equip_items = vec![140000001, 140000002];
        t.script.equip_vars = vec![(99, 97)];
        Arc::get_mut(&mut brain.data).expect("only the brain holds the data").quests.quests.insert(50, t);
        world.inventory.insert(8, (140000002, 1));
        let q = QuestEntry { quest_id: 50, status: quest_status::START, vars: 99 };
        world.quests.insert(50, q);
        assert_eq!(brain.active_task(&world, &q), Some(Task::EquipItem { quest: 50, item: 140000002 }));
        brain.item_used(&world, 50, 140000002);
        assert_ne!(brain.active_task(&world, &q), Some(Task::EquipItem { quest: 50, item: 140000002 }));
        let q = QuestEntry { quest_id: 50, status: quest_status::START, vars: 4 };
        assert!(!matches!(brain.active_task(&world, &q), Some(Task::EquipItem { .. })));
    }

    /// Quest 1131's handler: three talk NPCs without var checks, the middle one steps var 0 on
    /// every talk. After it advanced the quest the others come first, and after three advances in
    /// a row it isn't talked to again (the server counted 1131's var past 63 that way).
    #[test]
    fn npc_that_steps_the_var_on_every_talk() {
        use aion_data::Spot;
        let (mut brain, mut world) = world_quests();
        let mut t = QuestTemplate::new(60);
        t.category = "QUEST".into();
        t.script.kind = "java".into();
        t.script.start_npcs = vec![501];
        t.script.talk_npcs = vec![501, 502, 503];
        let data = Arc::get_mut(&mut brain.data).expect("only the brain holds the data");
        data.quests.quests.insert(60, t);
        for (npc, x) in [(501, 30.0), (502, 1.0), (503, 50.0)] {
            data.quests.spawns.insert(npc, vec![Spot { map_id: 1, x, y: 0.0, z: 0.0 }]);
        }
        let talk = |npc| Some(Task::Talk { quest: 60, npc, accept: false });
        let mut q = QuestEntry { quest_id: 60, status: quest_status::START, vars: 0 };
        world.quests.insert(60, q);
        assert_eq!(brain.active_task(&world, &q), talk(502), "nearest first");

        q.vars = 1;
        world.quests.insert(60, q);
        brain.talk_advanced(60, 502);
        assert_eq!(brain.active_task(&world, &q), talk(501), "the others before the one that just advanced it");
        brain.npc_useless(&world, 60, 501);
        assert_eq!(brain.active_task(&world, &q), talk(503));
        brain.npc_useless(&world, 60, 503);
        assert_eq!(brain.active_task(&world, &q), talk(502), "back to it once the others didn't help");

        for vars in 2..=3 {
            q.vars = vars;
            world.quests.insert(60, q);
            brain.talk_advanced(60, 502);
        }
        brain.npc_useless(&world, 60, 501);
        brain.npc_useless(&world, 60, 503);
        assert_ne!(brain.active_task(&world, &q), talk(502), "three advances in a row: not again");

        brain.advanced_otherwise(60);
        assert_eq!(brain.active_task(&world, &q), talk(502), "streak over");
    }

    /// Against the server data (`AION_STATIC_DATA`): a level 11 character whose quests below
    /// level 10 are done leaves its starting map for quests of its level.
    #[test]
    fn next_map_with_server_data() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        for (race, start, next) in [(Race::Asmodian, 220010000, 220030000), (Race::Elyos, 210010000, 210030000)] {
            let started = Instant::now();
            let mut brain = Brain::new(data.clone(), QuestFocus::CampaignFirst, race, 11);
            let built = started.elapsed();
            let mut world = World::new(1, start, Position { x: 0.0, y: 0.0, z: 0.0, heading: 0 });
            world.stats.level = 11;
            world.inventory.insert(7, (KINAH, 20_000));
            for t in data.quests.quests.values().filter(|t| t.min_level < 10) {
                world.completed.insert(t.id, 1);
            }
            assert!(brain.route(&world, &[next]).is_some(), "{race:?}: no way from {start} to {next}");
            let (task, map, hops) = brain.world_offer(&world, |_| true).expect("a quest elsewhere");
            let t = data.quests.get(task.quest()).unwrap();
            eprintln!("{race:?}: {} {:?} (level {}, {}) on {map}, {hops} hops; pickups {} built in {built:?}", t.id, t.name, t.min_level, t.category, brain.pickups.len());
            assert!(map != start && t.min_level >= 10 - LEVEL_FIT, "{race:?}: {task:?} on {map}");
            assert!(matches!(brain.next_task(&world), Some(Task::Talk { accept: true, .. })));
        }
    }

    #[test]
    fn quests_the_server_does_not_offer_are_not_fetched() {
        let far = |b: &Brain, w: &World| b.world_offer(w, |_| true).map(|(t, map, _)| (t.quest(), map));
        let (mut brain, mut world) = world_quests();
        assert_eq!(far(&brain, &world), Some((20, 2)));
        // on map 2 the server's list leaves 20 out: not worth coming back for
        world.world_id = 2;
        world.nearby_quests = Vec::new();
        world.nearby_quests_map = Some(2);
        brain.note_offers(&world);
        world.world_id = 1;
        world.nearby_quests_map = Some(1);
        assert_ne!(far(&brain, &world).map(|(q, _)| q), Some(20));

        // the list from before a map change proves nothing
        let (mut brain, mut world) = world_quests();
        world.world_id = 2;
        world.nearby_quests_map = Some(1);
        brain.note_offers(&world);
        world.world_id = 1;
        assert_eq!(far(&brain, &world), Some((20, 2)));

        // `<unfinished>`: 20 only for those who never did 10 (like 24016 with 2200 and 2022)
        let (mut brain, mut world) = world_quests();
        let data = Arc::get_mut(&mut brain.data).expect("only the brain holds the data");
        data.quests.quests.get_mut(&20).unwrap().start_conditions.push(aion_data::StartCondition { unfinished: vec![10], ..Default::default() });
        assert_eq!(far(&brain, &world), Some((20, 2)));
        world.completed.insert(10, 1);
        assert_ne!(far(&brain, &world).map(|(q, _)| q), Some(20));
        assert!(!brain.would_take(&world, 20, false));
    }

    /// `world_quests` with quest 20 made a `[Group]` quest and quest 30 one in group instance 3
    /// (levels 11-12).
    /// Instance entries used up (SM_INSTANCE_INFO): the instance's quests wait and nobody is
    /// recruited for it, until the reset, except while we or a member are inside.
    #[test]
    fn instance_with_no_entry_left() {
        use aion_proto::game::sm::{InstanceEntries, InstanceEntry, ServerPacket};
        let (brain, mut world) = party_quests();
        let mut brain = Brain::new(
            Arc::new({
                let mut d = Arc::try_unwrap(brain.data).ok().unwrap();
                let m = d.travel.maps.get_mut(&3).unwrap();
                (m.cooltime_id, m.max_entries) = (8, 2);
                d
            }),
            QuestFocus::All,
            Race::Elyos,
            0,
        );
        brain.set_party(Party { size: 3, player_led: false, enabled: true });
        world.stats.level = 11;
        let me = world.me;
        let entries = |used, seconds_left| ServerPacket::InstanceInfo {
            update: 2,
            players: vec![InstanceEntries { object_id: me, name: "x".into(), entries: vec![InstanceEntry { cooltime_id: 8, seconds_left, max: 2, used }] }],
        };
        world.apply(&entries(1, 3600));
        assert!(brain.instance_open(&world, 3) && !brain.held(&world, 30));
        world.apply(&entries(2, 3600));
        assert!(brain.entry_blocked(&world, 3).is_some_and(|d| d > Duration::from_secs(3500)));
        assert!(!brain.instance_open(&world, 3) && brain.held(&world, 30));
        // inside it we stay "open": the quests there go on
        let outside = world.world_id;
        world.world_id = 3;
        assert!(brain.instance_open(&world, 3) && !brain.held(&world, 30));
        world.world_id = outside;
        // the reset passed
        world.apply(&entries(2, 0));
        assert!(brain.instance_open(&world, 3));
    }

    fn party_quests() -> (Brain, World) {
        let (brain, mut world) = world_quests();
        let mut data = GameData {
            skills: Default::default(),
            motions: Default::default(),
            quests: Default::default(),
            travel: Default::default(),
            items: Default::default(),
            decomposables: Default::default(),
            doors: Default::default(),
            solo_quests: Default::default(),
            group_quests: Default::default(),
            siege: Default::default(),
            recipes: Default::default(),
            xp: Default::default(),
        };
        data.quests = aion_data::QuestData { quests: brain.data.quests.quests.clone(), spawns: brain.data.quests.spawns.clone(), ..Default::default() };
        data.travel.teleporters = brain.data.travel.teleporters.clone();
        data.travel.teleport_locations = brain.data.travel.teleport_locations.clone();
        data.travel.maps.insert(3, aion_data::MapInfo { instance: true, max_members: Some(6), enter_levels: [(11, 12); 2], ..Default::default() });
        data.group_quests.insert(20, aion_data::GroupNeed { instance: None, alliance: false, group_tag: true, elite_level: None });
        // (40: its targets are level-12 elites)
        data.group_quests.insert(40, aion_data::GroupNeed { elite_level: Some(12), ..Default::default() });
        data.group_quests.insert(30, aion_data::GroupNeed { instance: Some(3), ..Default::default() });
        data.group_quests.insert(10, aion_data::GroupNeed { alliance: true, ..Default::default() });
        world.inventory.insert(7, (KINAH, 100_000));
        world.nearby_quests = vec![(10, true), (20, true), (30, true)];
        (Brain::new(Arc::new(data), QuestFocus::All, Race::Elyos, 0), world)
    }

    #[test]
    fn group_quests_wait_for_a_party() {
        let (mut brain, mut world) = party_quests();
        let party = |size, enabled| Party { size, player_led: false, enabled };
        // bots don't form parties (`--no-instances`): [Group] quests are played as before, the
        // instance quest is not, and nobody is asked for
        brain.set_party(party(1, false));
        assert!(!brain.held(&world, 20) && brain.held(&world, 30) && !brain.held(&world, 10));
        assert_eq!(brain.party_quest(&world), None);
        assert!(brain.would_take(&world, 20, false) && !brain.would_take(&world, 30, false));
        // they do: alone, both wait and one is what we want a party for (the offered instance
        // quest before the open-world one); alliance quests are never taken
        brain.set_party(party(1, true));
        assert!(brain.held(&world, 20) && brain.held(&world, 30) && brain.held(&world, 10));
        assert_eq!(brain.party_quest(&world), Some((30, Some(3))));
        assert!(!brain.would_take(&world, 20, false));
        assert!(brain.next_task(&world).is_none(), "{:?}", brain.next_task(&world));
        // one in progress comes first
        world.quests.insert(20, QuestEntry { quest_id: 20, status: quest_status::START, vars: 0 });
        assert_eq!(brain.party_quest(&world), Some((20, None)));
        assert!(brain.next_task(&world).is_none());
        // a pair is no party; three are, and then nothing is asked for and the quests are on
        brain.set_party(party(2, true));
        assert!(brain.held(&world, 20));
        brain.set_party(party(3, true));
        assert!(!brain.held(&world, 20) && !brain.held(&world, 30) && brain.held(&world, 10));
        assert_eq!(brain.party_quest(&world), None);
        assert!(matches!(brain.next_task(&world), Some(t) if t.quest() == 20));
        assert!(brain.would_take(&world, 30, false));
        // in the party, but not with it: the open-world one waits, the instance one only when we are on our own
        brain.set_company(Company::Apart);
        assert!(brain.held(&world, 20) && !brain.held(&world, 30));
        brain.set_company(Company::OnOwn);
        assert!(brain.held(&world, 20) && brain.held(&world, 30) && brain.would_take(&world, 30, false));
        brain.set_company(Company::Near);
        // the instance has a level range (11-12) and its door may have said no
        world.stats.level = 13;
        assert!(brain.held(&world, 30));
        world.stats.level = 11;
        brain.refuse_instance(3, Duration::from_secs(60));
        assert!(brain.held(&world, 30));
        brain.set_party(party(1, true));
        world.quests.clear();
        assert_eq!(brain.party_quest(&world), Some((20, None)), "a refused instance is not recruited for");
        // a player's party is one at any size
        brain.forget_refused_instances();
        brain.set_party(Party { size: 2, player_led: true, enabled: false });
        assert!(!brain.held(&world, 20) && !brain.held(&world, 30));
        // elites to kill: not alone, a pair will do; far above their level they are easy
        brain.set_party(party(1, true));
        assert!(brain.held(&world, 40));
        brain.set_party(party(2, true));
        assert!(!brain.held(&world, 40));
        brain.set_party(party(1, false));
        assert!(!brain.held(&world, 40), "bots that form no parties play it as before");
        brain.set_party(party(1, true));
        world.stats.level = 18;
        assert!(!brain.held(&world, 40));
    }

    /// Every group instance our quests go to can be entered through a portal from an open map and
    /// left through one.
    #[test]
    fn group_instances_have_a_way_in_and_out() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        for (race, start) in [(Race::Asmodian, 220010000), (Race::Elyos, 210010000)] {
            let mut brain = Brain::new(data.clone(), QuestFocus::CampaignFirst, race, 11);
            brain.set_party(Party { size: 6, player_led: false, enabled: true });
            let mut world = World::new(1, start, Position::default());
            world.inventory.insert(7, (KINAH, 100_000_000));
            for t in data.quests.quests.values() {
                world.completed.insert(t.id, 1);
            }
            let side = if race == Race::Elyos { QuestRace::Elyos } else { QuestRace::Asmodians };
            let mut instances: Vec<u32> = data
                .group_quests
                .iter()
                .filter(|(q, n)| !n.alliance && data.quests.get(**q).is_some_and(|t| t.race == QuestRace::All || t.race == side))
                .filter_map(|(_, n)| n.instance)
                .collect();
            instances.sort_unstable();
            instances.dedup();
            let (mut no_way_in, mut no_way_out) = (Vec::new(), Vec::new());
            for &m in &instances {
                world.world_id = start;
                world.stats.level = data.travel.instance_levels(m, race == Race::Elyos).0.max(10) as _;
                if brain.route(&world, &[m]).is_none() {
                    no_way_in.push(m);
                }
                world.world_id = m;
                if brain.route(&world, &[start]).is_none() {
                    no_way_out.push(m);
                }
            }
            eprintln!("{race:?}: {} group instances with quests; no way in: {no_way_in:?}; no exit portal: {no_way_out:?}", instances.len());
            // the first ones the bots meet
            for m in [300030000, 320100000] {
                assert!(!no_way_in.contains(&m), "{race:?}: no way into {m}");
            }
        }
    }

    #[test]
    fn shared_quests_we_would_take() {
        let (brain, mut world) = world_quests();
        assert!(brain.would_take(&world, 20, false));
        // 10 is 8 levels below us: outleveled
        assert!(!brain.would_take(&world, 10, false));
        // 40 needs 99 first; unknown quests never
        assert!(!brain.would_take(&world, 40, false) && !brain.would_take(&world, 12345, false));
        world.stats.level = 7;
        assert!(!brain.would_take(&world, 20, false) && brain.would_take(&world, 10, false));
        world.completed.insert(10, 1);
        assert!(!brain.would_take(&world, 10, false));
    }

    #[test]
    fn outleveled_quests_in_progress_wait() {
        let talk = |quest, npc, accept| Some(Task::Talk { quest, npc, accept });
        for focus in [QuestFocus::All, QuestFocus::CampaignFirst] {
            let (mut brain, mut world) = world_quests();
            brain.focus = focus;
            // quest 10 (level 3) started long ago, 8 levels below us: 20 on map 2 fits first
            world.quests.insert(10, QuestEntry { quest_id: 10, status: quest_status::START, vars: 0 });
            assert_eq!(brain.next_task(&world), talk(20, 200, true), "{focus:?}");
            // once 20 is done (and 30, 40 are out of reach) the old quest comes back
            world.completed.insert(20, 1);
            assert_eq!(brain.next_task(&world), talk(10, 100, false), "{focus:?}");
            // at a level it fits, it goes first
            world.completed.remove(&20);
            world.stats.level = 7;
            assert_eq!(brain.next_task(&world), talk(10, 100, false), "{focus:?}");
        }
    }

    #[test]
    fn quests_on_other_maps_by_level() {
        let talk = |quest, npc| Some(Task::Talk { quest, npc, accept: true });
        let (mut brain, mut world) = world_quests();
        // quest 10 here is 8 levels below us: 20 on map 2 (one affordable teleport) fits better;
        // 30 fits best but its teleport costs more than we have; 40 needs 99 first
        assert_eq!(brain.next_task(&world), talk(20, 200));
        assert_eq!(brain.hops_to(&world, 3), None);
        world.inventory.insert(7, (KINAH, 100_000));
        assert_eq!(brain.hops_to(&world, 3), Some(1));
        assert_eq!(brain.next_task(&world), talk(30, 300));
        // done with 30 and 99: 40 on map 2
        world.completed.insert(30, 1);
        world.completed.insert(99, 1);
        assert_eq!(brain.next_task(&world), talk(40, 400));
        // a quest here within LEVEL_FIT levels goes before travelling
        world.stats.level = 6;
        assert_eq!(brain.next_task(&world), talk(10, 100));
        // nothing within reach at all: the old quest here
        world.stats.level = 11;
        world.completed.insert(20, 1);
        world.completed.insert(40, 1);
        assert_eq!(brain.next_task(&world), talk(10, 100));
    }

    /// Level 10 on map 1 at the origin. Side quests 50 (1000 XP, starter 10 m away) and 51
    /// (20 000 XP, 300 m away), mission 60 (2000 XP, level 10, 50 m away), kill quest 52 (five of
    /// monster 700), and five level-10 monsters 700 (3000 HP) around (100, 100).
    fn leveling() -> (Brain, World) {
        leveling_with(|_| ())
    }

    fn leveling_with(change: impl FnOnce(&mut GameData)) -> (Brain, World) {
        use aion_data::{NpcTemplate, QuestKill, Spot};
        let mut data = GameData::default();
        for (id, category, exp, npc, x) in [(50, "QUEST", 1000, 500, 10.0), (51, "QUEST", 20_000, 510, 300.0), (60, "MISSION", 2000, 520, 50.0), (52, "QUEST", 500, 530, 120.0)] {
            let mut t = QuestTemplate::new(id);
            t.category = category.into();
            t.min_level = 10;
            t.reward_exp = exp;
            t.script.kind = "report_to".into();
            t.script.start_npcs = vec![npc];
            t.script.talk_npcs = vec![npc];
            data.quests.quests.insert(id, t);
            data.quests.spawns.insert(npc, vec![Spot { map_id: 1, x, y: 0.0, z: 0.0 }]);
        }
        data.quests.quests.get_mut(&52).unwrap().kills = vec![QuestKill { var: 0, count: 5, npc_ids: vec![700], step: 0 }];
        data.quests.npcs.insert(
            700,
            NpcTemplate {
                bound: 0.25,
                attack: None,
                matk: None,
                name: "monster".into(),
                ai: "general".into(),
                level: 10,
                tribe: String::new(),
                func_dialogs: Vec::new(),
                abyss_type: String::new(),
                rating: "NORMAL".into(),
                rank: 1,
                max_hp: 3000,
                monster: true, aggro_range: 10, aggro_angle: 240, attack_range: 2,
            },
        );
        data.quests.spawns.insert(700, (0..5).map(|i| Spot { map_id: 1, x: 90.0 + 5.0 * i as f32, y: 100.0, z: 0.0 }).collect());
        change(&mut data);
        let brain = Brain::new(Arc::new(data), QuestFocus::Fastest, Race::Elyos, 0);
        let mut world = World::new(1, 1, Position { x: 0.0, y: 0.0, z: 0.0, heading: 0 });
        world.stats.level = 10;
        world.nearby_quests = vec![(50, true), (51, true), (60, true)];
        (brain, world)
    }

    /// `leveling` plus gear quests far below our level 10. Dark blue 80 (level 2, 200 m away) gives
    /// torso 1 after side quest 81; mission 82 (level 3) gives torso 2 once 83 is done, which the
    /// server starts on entering map 2 (a free teleport from NPC 900).
    fn gear_quests_below_us() -> (Brain, World) {
        use aion_data::{ItemTemplate, Point, Spot, StartCondition, TeleLocation, TeleportKind};
        let (brain, mut world) = leveling_with(|data| {
            for id in [1, 2] {
                let torso = ItemTemplate {
                    id,
                    name: format!("torso {id}"),
                    level: 1,
                    group: "CH_TORSO".into(),
                    race: None,
                    restrict: [1; 17],
                    restrict_max: None,
                    weapon: None,
                    modifiers: vec![("PHYSICAL_DEFENSE".into(), 50.0)],
                    price: 0,
                    max_stack: 1,
                    mask: 0,
                    quality: "RARE".into(),
                    cname: String::new(),
                    use_skill: None,
                    use_delay_ms: 0,
                    use_delay_id: 0,
                    use_area: None,
                    stigma: None,
                    extra_inventory: None,
                    coin_price: None,
                };
                data.items.items.insert(id, torso);
            }
            for (id, category, level, npc, map_id, x) in
                [(80, "IMPORTANT", 2, 580, 1, 200.0), (81, "QUEST", 1, 581, 1, 250.0), (82, "MISSION", 3, 582, 2, 10.0), (83, "MISSION", 3, 583, 2, 20.0)]
            {
                let mut t = QuestTemplate::new(id);
                t.category = category.into();
                t.min_level = level;
                t.script.talk_npcs = vec![npc];
                if category == "MISSION" {
                    t.script.kind = "java".into();
                    t.script.events = vec!["OnLevelChanged".into()];
                } else {
                    t.script.kind = "report_to".into();
                    t.script.start_npcs = vec![npc];
                }
                data.quests.quests.insert(id, t);
                data.quests.spawns.insert(npc, vec![Spot { map_id, x, y: 0.0, z: 0.0 }]);
            }
            let quests = &mut data.quests.quests;
            let blue = quests.get_mut(&80).unwrap();
            blue.reward_items = vec![vec![1]];
            blue.requires = vec![81];
            blue.start_conditions = vec![StartCondition { finished: vec![81], ..Default::default() }];
            let mission = quests.get_mut(&82).unwrap();
            mission.fixed_rewards = vec![vec![2]];
            mission.script.pre_quests = vec![83];
            quests.get_mut(&83).unwrap().script.starts_on_enter = true;
            data.quests.spawns.insert(900, vec![Spot { map_id: 1, x: 5.0, y: 0.0, z: 0.0 }]);
            data.travel.teleporters.insert(900, vec![TeleLocation { loc_id: 1, kind: TeleportKind::Regular, teleport_id: 0, price: 0, required_quest: None }]);
            data.travel.teleport_locations.insert(1, Point { map_id: 2, x: 0.0, y: 0.0, z: 0.0 });
        });
        world.nearby_quests.push((81, true));
        (brain, world)
    }

    fn started(quest_id: u32) -> QuestEntry {
        QuestEntry { quest_id, status: quest_status::START, vars: 0 }
    }

    /// Under-geared, the quests that lead to better gear go before those that pay more or fit our
    /// level, in every focus; with the gear got, or none of it better, nothing changes.
    #[test]
    fn gear_quests_first_while_under_geared() {
        let talk = |quest, npc, accept| Some(Task::Talk { quest, npc, accept });
        for focus in [QuestFocus::Fastest, QuestFocus::CampaignFirst, QuestFocus::All] {
            let (mut brain, mut world) = gear_quests_below_us();
            brain.focus = focus;
            assert_eq!(brain.gear_reward_items(&world), vec![1, 2]);
            let usual = brain.next_task(&world).map(|t| t.quest());
            assert!(![Some(80), Some(81)].contains(&usual), "{focus:?}: {usual:?}");
            // nothing better than what we wear
            brain.set_under_geared(true);
            assert_eq!(brain.next_task(&world).map(|t| t.quest()), usual, "{focus:?}");
            assert!(!brain.gear_quest_ready());
            // the dark blue one: the side quest before it first, then itself
            brain.set_gear_upgrades(HashSet::from([1]));
            assert_eq!(brain.next_task(&world), talk(81, 581, true), "{focus:?}");
            assert!(brain.gear_quest_ready());
            world.quests.insert(81, started(81));
            assert_eq!(brain.next_task(&world), talk(81, 581, false), "{focus:?}");
            world.quests.remove(&81);
            world.completed.insert(81, 1);
            world.nearby_quests.push((80, true));
            assert_eq!(brain.next_task(&world), talk(80, 580, true), "{focus:?}");
            // no longer under-geared
            brain.set_under_geared(false);
            assert_ne!(brain.next_task(&world).map(|t| t.quest()), Some(80), "{focus:?}");
            assert!(!brain.gear_quest_ready());
            // done
            brain.set_under_geared(true);
            world.completed.insert(80, 1);
            assert_eq!(brain.gear_reward_items(&world), vec![2]);
            assert_ne!(brain.next_task(&world).map(|t| t.quest()), Some(80), "{focus:?}");
            assert!(!brain.gear_quest_ready());
        }
    }

    /// A mission waits for the one before it, which the server starts on the map it opens: there
    /// first; and not over and over when entering didn't start it.
    #[test]
    fn missions_with_gear_start_on_their_map() {
        let (mut brain, mut world) = gear_quests_below_us();
        brain.set_under_geared(true);
        brain.set_gear_upgrades(HashSet::from([2]));
        let way = brain.steps_to(&world, 82, &mut Vec::new()).unwrap();
        assert_eq!((way.now, way.quests), (vec![83], 2));
        assert_eq!(brain.next_task(&world), Some(Task::Travel { quest: 83, npc: 900, hop: Hop::Teleporter { loc_id: 1 } }));
        // there, the server's quests still to come: no verdict yet
        world.world_id = 2;
        world.nearby_quests.clear();
        world.nearby_quests_map = None;
        assert_eq!(brain.gear_task(&world), None);
        assert!(!brain.shelved(83));
        world.quests.insert(83, started(83));
        assert!(matches!(brain.next_task(&world), Some(Task::Talk { quest: 83, npc: 583, .. })));
        world.quests.remove(&83);
        world.completed.insert(83, 1);
        world.quests.insert(82, started(82));
        assert!(matches!(brain.next_task(&world), Some(Task::Talk { quest: 82, npc: 582, .. })));
        assert!(brain.gear_quest_ready());
        // entered, and it didn't start
        world.quests.remove(&82);
        world.completed.remove(&83);
        world.nearby_quests_map = Some(2);
        assert_eq!(brain.gear_task(&world), None);
        assert!(brain.shelved(83));
        world.world_id = 1;
        assert_eq!(brain.gear_task(&world), None);
    }

    /// An NPC following us is led to its place before anything else, and only at that step; when
    /// nothing comes of it, the quest's other ways are tried.
    #[test]
    fn escorts_go_first() {
        let (mut brain, mut world) = leveling_with(|data| {
            let mut t = QuestTemplate::new(85);
            t.category = "QUEST".into();
            t.min_level = 10;
            t.script.kind = "java".into();
            t.script.talk_npcs = vec![585];
            t.script.escorts = vec![(3, EscortTo::At([100.0, 7.0, 0.0]))];
            data.quests.quests.insert(85, t);
            data.quests.spawns.insert(585, vec![aion_data::Spot { map_id: 1, x: 900.0, y: 0.0, z: 0.0 }]);
        });
        let escort = Some(Task::Escort { quest: 85, to: Position { x: 100.0, y: 7.0, z: 0.0, heading: 0 } });
        world.quests.insert(85, QuestEntry { vars: 2, ..started(85) });
        assert_ne!(brain.next_task(&world), escort);
        world.quests.insert(85, QuestEntry { vars: 3, ..started(85) });
        assert_eq!(brain.next_task(&world), escort);
        for _ in 0..ESCORT_WAITS {
            assert_eq!(brain.next_task(&world), escort);
            brain.escort_waited(&world, 85);
        }
        assert_ne!(brain.next_task(&world), escort);
        // lost, and fetched again: a new escort
        world.quests.insert(85, QuestEntry { vars: 2, ..started(85) });
        assert_ne!(brain.next_task(&world), escort);
        let q = QuestEntry { vars: 2, ..started(85) };
        brain.attempts(&q);
        world.quests.insert(85, QuestEntry { vars: 3, ..started(85) });
        assert_eq!(brain.next_task(&world), escort);
        brain.escort_given_up(&world, 85);
        assert_ne!(brain.next_task(&world), escort);
    }

    /// A gear quest we keep failing is shelved like any other, and after `GEAR_GIVE_UPS` of those no
    /// longer goes first until the next level; one that keeps killing us is held back.
    #[test]
    fn gear_quests_do_not_trap_us() {
        let (mut brain, mut world) = gear_quests_below_us();
        brain.set_under_geared(true);
        brain.set_gear_upgrades(HashSet::from([1]));
        world.quests.insert(81, started(81));
        for _ in 0..GEAR_GIVE_UPS {
            assert_eq!(brain.next_task(&world).map(|t| t.quest()), Some(81));
            assert!(brain.gear_quest_ready());
            for _ in 0..MAX_FAILURES {
                brain.failed(81, "talks lead nowhere");
            }
            assert_ne!(brain.next_task(&world).map(|t| t.quest()), Some(81));
            assert!(!brain.gear_quest_ready());
            brain.shelved.clear();
        }
        assert_eq!(brain.gear_task(&world), None);
        world.stats.level = 11;
        assert_eq!(brain.gear_task(&world).map(|t| t.quest()), Some(81));

        for _ in 1..MAX_DEATHS {
            brain.died_on(81);
        }
        assert!(!brain.shelved(81));
        brain.died_on(81);
        // a kill that counts for it doesn't end that
        brain.progressed(&started(81), Some(&started(81)));
        assert!(brain.shelved(81));
        assert_eq!(brain.gear_task(&world), None);
        // Ascension is never given up for it
        for _ in 0..MAX_DEATHS {
            brain.died_on(1006);
        }
        assert!(!brain.shelved(1006));
    }

    /// The server's data: a level-40 Asmodian gladiator who skipped Morheim's campaign starts it
    /// for the gear of 24024, however far below its level that is.
    #[test]
    fn gear_quests_with_server_data() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut brain = Brain::new(data.clone(), QuestFocus::Fastest, Race::Asmodian, 1);
        let mut world = World::new(1, 220020000, Position::default());
        world.stats.level = 40;
        let gear: HashSet<u32> = data.quests.get(24024).unwrap().reward_item_ids("fighter").filter(|i| is_gear(&data, *i)).collect();
        let offered = brain.gear_reward_items(&world);
        assert!(!gear.is_empty() && gear.iter().all(|i| offered.contains(i)), "{gear:?} {offered:?}");
        let way = brain.steps_to(&world, 24024, &mut Vec::new()).unwrap();
        assert_eq!((way.now, way.quests), (vec![24020], 2));
        brain.set_under_geared(true);
        brain.set_gear_upgrades(gear);
        world.completed.insert(24020, 1);
        world.quests.insert(24024, started(24024));
        assert_eq!(brain.next_task(&world).map(|t| t.quest()), Some(24024));
        assert!(brain.gear_quest_ready());
    }

    /// A portal only a quest opens (two of them, either one, one by its step, as Verteron's Abyss
    /// gates): no route past it, `locked_by` names them, and while the way to the player leading
    /// us is shut, the quests before the one that opens it are all we do.
    #[test]
    fn quest_locked_ways_and_the_quests_that_open_them() {
        use aion_data::{Point, PortalPath, Spot};
        let (mut brain, mut world) = leveling_with(|data| {
            data.quests.spawns.insert(900, vec![Spot { map_id: 1, x: 0.0, y: 0.0, z: 0.0 }]);
            let quest_reqs = vec![QuestReq { quest: 72, step: 0 }, QuestReq { quest: 73, step: 2 }];
            data.travel.portals.insert(900, vec![PortalPath { loc_id: 20, race: None, dialog: None, min_level: 0, price: 0, quest_reqs }]);
            data.travel.portal_locations.insert(20, Point { map_id: 2, x: 0.0, y: 0.0, z: 0.0 });
            // 70 → 71 → 72, the last one opening the portal
            for (id, before) in [(70, None), (71, Some(70)), (72, Some(71)), (73, None)] {
                let mut t = QuestTemplate::new(id);
                t.category = "MISSION".into();
                t.min_level = 10;
                t.script.kind = "report_to".into();
                t.script.start_npcs = vec![540];
                t.script.talk_npcs = vec![540];
                t.requires = before.into_iter().collect();
                data.quests.quests.insert(id, t);
            }
            data.quests.spawns.insert(540, vec![Spot { map_id: 1, x: 20.0, y: 0.0, z: 0.0 }]);
        });
        brain.set_pace(FAST);
        assert_eq!(brain.route_following(&world, &[2]), None);
        assert_eq!(brain.locked_by(&world, &[2]), Some(vec![72, 73]));
        // the other requirement, by its step: open
        world.quests.insert(73, QuestEntry { quest_id: 73, status: quest_status::START, vars: 1 });
        assert_eq!(brain.locked_by(&world, &[2]), Some(vec![72, 73]));
        world.quests.insert(73, QuestEntry { quest_id: 73, status: quest_status::START, vars: 2 });
        assert_eq!(brain.route_following(&world, &[2]), Some((900, Hop::Portal { dialog: None })));
        assert_eq!(brain.locked_by(&world, &[2]), None);
        world.quests.remove(&73);
        // under way with 71: that one, not the quests that pay more
        world.completed.insert(70, 1);
        world.quests.insert(71, QuestEntry { quest_id: 71, status: quest_status::START, vars: 0 });
        assert_eq!(brain.unlock_chain(&[72, 73]), vec![72, 73, 71, 70]);
        let theirs = brain.next_task(&world).map(|t| t.quest());
        assert_ne!(theirs, Some(71));
        brain.set_unlock(vec![72, 73]);
        assert!(matches!(brain.next_task(&world), Some(t) if t.quest() == 71));
        // none of them can move: nothing (the bot waits for the player)
        world.quests.remove(&71);
        world.completed.insert(71, 1);
        world.completed.insert(72, 1);
        world.completed.insert(73, 1);
        assert_eq!(brain.unlock_task(&world, &[72, 73]), None);
        brain.set_unlock(Vec::new());
        assert_eq!(brain.next_task(&world).map(|t| t.quest()), theirs);
    }

    /// The server's data: every Abyss gate wants 2042 (Asmodians) or 1044 (Elyos) done. A
    /// level-39 Asmodian in Morheim on 2945 can't follow a player into Reshanta, is told why, and
    /// works back from 2042 to the 2945 it has; with 2042 done, it goes.
    #[test]
    fn the_abyss_gates_wait_for_the_abyss_entry_quests() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        for (race, map, last, first) in [(Race::Asmodian, 220020000, 2042, 2945), (Race::Elyos, 210020000, 1044, 1920)] {
            let mut brain = Brain::new(data.clone(), QuestFocus::Fastest, race, 0);
            let mut world = World::new(1, map, Position::default());
            world.stats.level = 39;
            world.group = Some(Default::default());
            world.inventory.insert(7, (KINAH, 1_000_000));
            assert_eq!(brain.route_following(&world, &[400010000]), None, "{race:?}");
            assert_eq!(brain.locked_by(&world, &[400010000]), Some(vec![last]), "{race:?}");
            assert!(opens_abyss(&[last]));
            let chain = brain.unlock_chain(&[last]);
            assert!(chain.contains(&first), "{race:?}: {chain:?}");
            world.quests.insert(first, QuestEntry { quest_id: first, status: quest_status::START, vars: 0 });
            brain.set_unlock(vec![last]);
            assert!(matches!(brain.next_task(&world), Some(t) if t.quest() == first), "{race:?}");
            world.quests.clear();
            world.completed.insert(last, 1);
            assert!(brain.route_following(&world, &[400010000]).is_some(), "{race:?}");
        }
    }

    /// The maps a siege trip (`route_errand_but`) goes through from `from` to `to`, hop by hop, with where the
    /// last one lands. `None`: no way.
    fn siege_trip(brain: &Brain, world: &mut World, from: u32, to: u32, closed: &[(u32, Hop)]) -> Option<(Vec<u32>, aion_data::Point)> {
        world.world_id = from;
        let (mut maps, mut land) = (Vec::new(), None);
        while world.world_id != to {
            let (npc, hop) = brain.route_errand_but(world, &[to], closed).filter(|_| maps.len() < 10)?;
            let travel = &brain.data.travel;
            land = match hop {
                Hop::Teleporter { loc_id } => travel.teleport_locations.get(&loc_id).copied(),
                Hop::Portal { dialog } => {
                    let race = if brain.elyos() { "ELYOS" } else { "ASMODIANS" };
                    let path = travel.portals[&npc].iter().find(|p| p.dialog == dialog && p.race.as_deref().is_none_or(|r| r == race));
                    path.and_then(|p| travel.portal_locations.get(&p.loc_id)).copied()
                }
            };
            world.world_id = land?.map_id;
            eprintln!("    {npc} {hop:?} -> {land:?}");
            maps.push(world.world_id);
        }
        land.map(|l| (maps, l))
    }

    /// The server's data: the ways to the sieges of Inggison, Gelkmaros and Kaldor, for both races, from the
    /// capital and from Reshanta. The other race's map is reached through Silentera Canyon. The capitals'
    /// teleporters ask for no quest (only the aerolinks next to them do), nor does Kaldor for a level.
    /// (Map changes only: whether the walks between them can be walked is the navmesh's.)
    #[test]
    fn ways_to_the_sieges_of_balaurea() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        const CANYON: u32 = 600010000;
        const KALDOR: u32 = 600090000;
        const LEVINSHOR: u32 = 600100000;
        let mut wrong = Vec::new();
        // capital, its teleporter and aerolink, our map, theirs, the map the way to Kaldor goes by
        for (race, capital, teleporter, aerolink, ours, theirs, by, first, entry) in [
            (Race::Elyos, 110010000, 203726, 730218, 210050000, 220070000, 210070000, 1044, [10001, 10031]),
            (Race::Asmodian, 120010000, 204191, 730219, 220070000, 210050000, 220080000, 2042, [20001, 20031]),
        ] {
            let brain = Brain::new(data.clone(), QuestFocus::Fastest, race, 0);
            let mut world = World::new(1, capital, Position::default());
            world.inventory.insert(7, (KINAH, 1_000_000));
            world.completed.insert(first, 1);
            let ways_of = |npcs: &[u32]| -> Vec<(u32, Hop)> { brain.edges.values().flatten().filter(|e| npcs.contains(&e.npc)).map(|e| (e.npc, e.hop)).collect() };
            for quests in [false, true] {
                if quests {
                    world.completed.extend(entry.map(|q| (q, 1)));
                }
                for level in [58, 65] {
                    world.stats.level = level;
                    for from in [capital, 400010000] {
                        for (to, last) in [(ours, vec![ours]), (theirs, vec![ours, CANYON, theirs]), (KALDOR, vec![by, KALDOR])] {
                            eprintln!("{race:?} level {level}, entry quests {quests}: {from} to {to}");
                            let trip = siege_trip(&brain, &mut world, from, to, &[]);
                            if trip.as_ref().is_none_or(|(maps, _)| !maps.ends_with(&last)) {
                                wrong.push(format!("{race:?} {level} {quests}: {from} to {to} by {trip:?}, not {last:?}"));
                            }
                        }
                    }
                    // with the teleporter out of reach: the aerolink, for the quests
                    world.world_id = capital;
                    let next = brain.route_errand_but(&world, &[ours], &ways_of(&[teleporter]));
                    let wants = quests.then_some((aerolink, Hop::Portal { dialog: Some(10000) }));
                    if next != wants {
                        wrong.push(format!("{race:?} {level} {quests}: past the teleporter {next:?}, not {wants:?}"));
                    }
                    // with the ways out of the canyon shut: by Levinshor, whose portals want level 65
                    eprintln!("{race:?} level {level}, entry quests {quests}: {capital} to {theirs}, not by the canyon");
                    let canyon: Vec<_> = brain.edges[&CANYON].iter().map(|e| (e.npc, e.hop)).collect();
                    let trip = siege_trip(&brain, &mut world, capital, theirs, &canyon).map(|(maps, _)| maps);
                    let wants = (level >= 65).then(|| vec![by, LEVINSHOR, theirs]);
                    if trip != wants {
                        wrong.push(format!("{race:?} {level} {quests}: past the canyon {trip:?}, not {wants:?}"));
                    }
                }
            }
            // the aerolinks' buttons only: asked for the teleporters' map they say nothing
            let asked = |npc: u32| brain.edges.values().flatten().any(|e| e.npc == npc && matches!(e.hop, Hop::Teleporter { .. }));
            wrong.extend([730218, 730219, 730220, 730221, 730529, 730530].into_iter().filter(|n| asked(*n)).map(|n| format!("{race:?}: {n} as a teleporter")));
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    const SLOW: PaceView = PaceView { dps: 10.0, overhead: 30.0, speed: 6.0 };
    const FAST: PaceView = PaceView { dps: 300.0, overhead: 8.0, speed: 6.0 };

    #[test]
    fn fastest_takes_what_pays_most() {
        let talk = |quest, npc| Some(Task::Talk { quest, npc, accept: true });
        let (mut brain, mut world) = leveling();
        // a slow fighter: the far quest's 20 000 XP beat the near 1000, the mission's doubled
        // 2000, and hunting
        brain.set_pace(SLOW);
        assert_eq!(brain.next_task(&world), talk(51, 510));
        // two levels past the mission's level: the campaign goes first
        world.stats.level = 12;
        assert_eq!(brain.next_task(&world), talk(60, 520));
        // far past it (an old mission of the starting zone): it only competes, and side quests that old are left
        world.stats.level = 15;
        assert_eq!(brain.next_task(&world), talk(60, 520));
        assert!(brain.outgrown(&world, brain.data.quests.get(51).unwrap()));
        world.stats.level = 12;
        assert_eq!(brain.next_task(&world), talk(60, 520));
        // with the mission done, back to what pays
        world.completed.insert(60, 1);
        assert_eq!(brain.next_task(&world), talk(51, 510));
        // bots took over an hour for 51 every time: it isn't worth that
        let (mut brain, world) = leveling();
        brain.set_pace(SLOW);
        for _ in 0..3 {
            brain.ledger.lock().unwrap().done(51, 5000);
        }
        assert_eq!(brain.next_task(&world), talk(60, 520));
    }

    /// A mission behind our level goes first, until there is no way to its NPC: then it competes, until
    /// the next level or until it moves on.
    #[test]
    fn a_mission_out_of_reach_does_not_go_first() {
        let (mut brain, mut world) = leveling();
        brain.set_pace(SLOW);
        world.stats.level = 12;
        world.quests.insert(60, started(60));
        let quest = |b: &mut Brain, w: &World| b.next_task(w).map(|t| t.quest());
        assert_eq!(quest(&mut brain, &world), Some(60));
        // given up for another reason: first again once it is back
        brain.shelve(60, "talks lead nowhere");
        brain.shelved.clear();
        assert_eq!(quest(&mut brain, &world), Some(60));
        // no path
        brain.spot_unreachable(&world, 520, Position { x: 50.0, y: 0.0, z: 0.0, heading: 0 });
        brain.shelve(60, "no target");
        brain.bad_spots.clear();
        brain.shelved.clear();
        assert_eq!(quest(&mut brain, &world), Some(51));
        world.stats.level = 13;
        assert_eq!(quest(&mut brain, &world), Some(60));
        // the quest moves on
        brain.out_of_reach.insert(60, (13, 1));
        assert_eq!(quest(&mut brain, &world), Some(51));
        brain.progressed(&started(60), None);
        assert_eq!(quest(&mut brain, &world), Some(60));
    }

    /// Under-geared: a gear quest without a safe way is out until the next level or more helpers.
    #[test]
    fn gear_quests_out_of_reach() {
        let (mut brain, mut world) = gear_quests_below_us();
        brain.set_under_geared(true);
        brain.set_gear_upgrades(HashSet::from([1]));
        world.quests.insert(81, started(81));
        let quest = |b: &mut Brain, w: &World| {
            b.next_task(w);
            b.gear_task(w).map(|t| t.quest())
        };
        assert_eq!(quest(&mut brain, &world), Some(81));
        let again = |b: &mut Brain| {
            b.holds.clear();
            b.shelved.clear();
        };
        brain.hold_for_group(81, 1, None, SHELVE_LONG);
        again(&mut brain);
        assert_eq!(quest(&mut brain, &world), None);
        brain.hold_for_group(81, 1, None, SHELVE_LONG);
        brain.group_holds.get_mut(&81).unwrap().1 -= GROUP_HOLD_MIN;
        brain.more_helpers(2);
        assert_eq!(quest(&mut brain, &world), Some(81));
        brain.hold_for_group(81, 1, None, SHELVE_LONG);
        again(&mut brain);
        world.stats.level = 11;
        assert_eq!(quest(&mut brain, &world), Some(81));
    }

    /// A good quest elsewhere beats a poor one here, not only the one nearest our level; Beluslan's from 35.
    #[test]
    fn fastest_compares_the_quests_of_other_maps() {
        use aion_data::{Point, Spot, TeleLocation, TeleportKind};
        const BELUSLAN: u32 = 220040000;
        let (mut brain, mut world) = leveling_with(|data| {
            // 90: nearest our level but poor, the one `world_offer` takes; 91: what pays
            for (id, level, exp, npc) in [(90, 34, 10, 590), (91, 33, 500_000, 591)] {
                let mut t = QuestTemplate::new(id);
                t.category = "QUEST".into();
                t.min_level = level;
                t.reward_exp = exp;
                t.script.kind = "report_to".into();
                t.script.start_npcs = vec![npc];
                t.script.talk_npcs = vec![npc];
                data.quests.quests.insert(id, t);
                data.quests.spawns.insert(npc, vec![Spot { map_id: BELUSLAN, x: 10.0, y: 0.0, z: 0.0 }]);
            }
            data.quests.spawns.insert(900, vec![Spot { map_id: 1, x: 5.0, y: 0.0, z: 0.0 }]);
            data.travel.teleporters.insert(900, vec![TeleLocation { loc_id: 1, kind: TeleportKind::Regular, teleport_id: 0, price: 0, required_quest: None }]);
            data.travel.teleport_locations.insert(1, Point { map_id: BELUSLAN, x: 0.0, y: 0.0, z: 0.0 });
        });
        brain.set_pace(SLOW);
        world.completed.insert(60, 1);
        world.stats.level = 34;
        assert_eq!(brain.world_offer(&world, |t| !t.is_campaign()).map(|(t, ..)| t.quest()), Some(90));
        // no level of its own for any map, but one whose monsters are far above us doesn't draw us
        brain.map_levels.insert(BELUSLAN, 34 + FAR_ABOVE + 1);
        assert_eq!(brain.next_task(&world), None);
        brain.map_levels.insert(BELUSLAN, 34 + FAR_ABOVE);
        assert_eq!(brain.next_task(&world).map(|t| t.quest()), Some(91));
        // one hop: two `HOP_SECS`, the trip counted once
        let task = Task::Talk { quest: 91, npc: 591, accept: true };
        let logged = brain.best_offers(&world).into_iter().find(|(t, ..)| *t == task).unwrap();
        assert_eq!((logged.1, logged.2), (BELUSLAN, 1));
        let secs = brain.estimate(&world, &SLOW, &task, 0.0).secs;
        assert!((2.0 * xp::HOP_SECS..3.5 * xp::HOP_SECS).contains(&secs), "{secs}");
    }

    /// Against the server data: what Asmodians of level 28 to 40 in Morheim are offered elsewhere, and how
    /// long the look at all of it takes.
    #[test]
    fn offers_from_morheim() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        for level in [28, 29, 30, 31, 32, 33, 34, 35, 40] {
            let mut brain = Brain::new(data.clone(), QuestFocus::Fastest, Race::Asmodian, 1);
            let mut world = World::new(1, 220020000, Position { x: 2700.0, y: 1800.0, z: 95.0, heading: 0 });
            world.stats.level = level;
            world.inventory.insert(7, (KINAH, 1_000_000));
            let offers = brain.best_offers(&world);
            // (Beluslan: as soon as a quarter of its aggressive monsters are no more than `FAR_ABOVE` above us)
            let beluslan = brain.map_levels[&220040000] <= level as u8 + FAR_ABOVE;
            assert_eq!(offers.iter().any(|(_, map, _)| *map == 220040000), beluslan, "{level}: {offers:?}");
            eprintln!("Beluslan {}, open {beluslan}: {:?}", brain.map_levels[&220040000], offers.iter().filter(|o| o.1 == 220040000).map(|o| o.0.quest()).collect::<Vec<_>>());
            let started = Instant::now();
            let task = brain.fastest_task(&world);
            eprintln!("level {level}: {} offers elsewhere, {task:?} in {:?}", offers.len(), started.elapsed());
        }
    }

    /// `leveling` with 91 (500,000 XP, level 10) offered on map 2, a free teleport away.
    fn two_maps() -> (Brain, World) {
        use aion_data::{Point, Spot, TeleLocation, TeleportKind};
        let (mut brain, mut world) = leveling_with(|data| {
            let mut t = QuestTemplate::new(91);
            t.category = "QUEST".into();
            t.min_level = 10;
            t.reward_exp = 500_000;
            t.script.kind = "report_to".into();
            t.script.start_npcs = vec![591];
            t.script.talk_npcs = vec![591];
            data.quests.quests.insert(91, t);
            data.quests.spawns.insert(591, vec![Spot { map_id: 2, x: 10.0, y: 0.0, z: 0.0 }]);
            for (npc, map, to) in [(900, 1, 2), (901, 2, 1)] {
                data.quests.spawns.insert(npc, vec![Spot { map_id: map, x: 5.0, y: 0.0, z: 0.0 }]);
                data.travel.teleporters.insert(npc, vec![TeleLocation { loc_id: to, kind: TeleportKind::Regular, teleport_id: 0, price: 0, required_quest: None }]);
                data.travel.teleport_locations.insert(to, Point { map_id: to, x: 0.0, y: 0.0, z: 0.0 });
            }
        });
        brain.set_pace(SLOW);
        world.completed.insert(60, 1);
        (brain, world)
    }

    /// No way to an NPC on its map: not a good offer again as soon as we are back on ours (Bottu, 3910 and 1452,
    /// 2026-12-26).
    #[test]
    fn unreachable_elsewhere_stays_unreachable() {
        let (mut brain, mut world) = two_maps();
        assert_eq!(brain.next_task(&world).map(|t| t.quest()), Some(91));
        world.world_id = 2;
        world.nearby_quests = vec![(91, true)];
        assert_eq!(brain.next_task(&world).map(|t| t.quest()), Some(91));
        assert!(!brain.spot_unreachable(&world, 591, Position { x: 10.0, y: 0.0, z: 0.0, heading: 0 }));
        brain.npc_useless(&world, 91, 591);
        assert_ne!(brain.next_task(&world).map(|t| t.quest()), Some(91));
        world.world_id = 1;
        world.nearby_quests = vec![(50, true), (51, true)];
        assert_ne!(brain.next_task(&world).map(|t| t.quest()), Some(91));
        assert!(brain.best_offers(&world).is_empty());
        // the second time counts for longer
        brain.shelved.clear();
        world.world_id = 2;
        brain.spot_unreachable(&world, 591, Position { x: 10.0, y: 0.0, z: 0.0, heading: 0 });
        brain.npc_useless(&world, 91, 591);
        assert_eq!(brain.attempts[&91].unreached.last().unwrap().1.lasts, BAD_SPOT_FOR * 3);
    }

    /// A quest that takes us to another map is kept on the way and there, whatever pays more meanwhile; until we die on
    /// it, and through a time when we have to stay on a map.
    #[test]
    fn a_trip_is_seen_through() {
        let quest = |b: &mut Brain, w: &World| b.next_task(w).map(|t| t.quest());
        let (mut brain, mut world) = two_maps();
        assert_eq!(quest(&mut brain, &world), Some(91));
        // hunting pays far more all of a sudden
        let better = |b: &mut Brain| b.ledger.lock().unwrap().lost(91, LOST);
        const LOST: u32 = 6 * 3600;
        better(&mut brain);
        assert_eq!(quest(&mut brain, &world), Some(91));
        world.position.x = 4.0;
        assert_eq!(quest(&mut brain, &world), Some(91));
        // the leader is out of reach for a while: something else here, then on with it
        brain.set_stay(Some(1));
        brain.choice.as_mut().unwrap().quest = 91;
        let task = brain.fastest_task(&world);
        assert!(task.is_some());
        brain.set_stay(None);
        assert_eq!(quest(&mut brain, &world), Some(91));
        brain.died_on(91);
        assert_ne!(quest(&mut brain, &world), Some(91));
        // dropped right where it is given: not back for it in a minute
        let (mut brain, mut world) = two_maps();
        assert_eq!(quest(&mut brain, &world), Some(91));
        world.world_id = 2;
        world.nearby_quests = vec![(91, true)];
        assert_eq!(quest(&mut brain, &world), Some(91));
        let choice = brain.choice.unwrap();
        assert!(choice.arrived);
        brain.leave_choice(&world, choice);
        assert!(brain.shelved(91));
    }

    /// 2733 (its stones are sold in Morheim, its giver stands in Reshanta) is worth about the same from both maps: the trips
    /// differ by one, not by three.
    #[test]
    fn a_trip_costs_the_same_from_both_sides() {
        let (brain, mut world) = two_maps();
        let there = Place { map: 2, at: Position::default() };
        // on from map 2 to its NPC: a walk; back to ours: a trip
        let mut from = there;
        assert!(brain.leg(&world, &SLOW, &mut from, 591) < 10.0);
        let mut from = there;
        assert!(brain.leg(&world, &SLOW, &mut from, 510) > 2.0 * xp::HOP_SECS);
        assert_eq!(from.map, 1);
        // there and back, seen from either map
        let round = |b: &Brain, w: &World, npcs: [u32; 2]| {
            let mut from = Place { map: w.world_id, at: w.position };
            npcs.iter().map(|n| b.leg(w, &SLOW, &mut from, *n)).sum::<f64>()
        };
        let one = round(&brain, &world, [591, 510]);
        world.world_id = 2;
        let other = round(&brain, &world, [510, 591]);
        assert!((one - other).abs() < 0.5 * one, "{one} {other}");
        // a seller who stands nowhere isn't the nearest
        assert_eq!(brain.nearest_spawned(&there, &[12345, 510]).map(|(n, _)| n), Some(510));
    }

    /// Side quests 5 or more levels below us are left, but for what a mission or a fitting quest needs first and for
    /// gear while under-geared; missions stay, and a hand-in is done.
    #[test]
    fn outgrown_quests_are_left() {
        let old = |data: &mut GameData, id: u32| {
            let mut t = data.quests.quests[&51].clone();
            (t.id, t.min_level) = (id, 5);
            data.quests.quests.insert(id, t);
        };
        let (mut brain, mut world) = leveling_with(|data| {
            for id in [70, 71, 72, 73] {
                old(data, id);
            }
            // 71 has to come before 51, which fits, and 72 before 71; 73 before the mission
            for (id, before) in [(51, 71), (71, 72), (60, 73)] {
                let t = data.quests.quests.get_mut(&id).unwrap();
                t.requires = vec![before];
                t.start_conditions = vec![aion_data::StartCondition { finished: vec![before], ..Default::default() }];
            }
        });
        brain.set_pace(SLOW);
        let outgrown = |b: &mut Brain, w: &World| -> Vec<u32> {
            b.note_needed(w);
            [50, 51, 60, 70, 71, 72, 73].into_iter().filter(|q| b.outgrown(w, b.data.quests.get(*q).unwrap())).collect()
        };
        assert_eq!(outgrown(&mut brain, &world), vec![70]);
        world.nearby_quests = vec![(70, true)];
        assert_ne!(brain.next_task(&world).map(|t| t.quest()), Some(70));
        world.quests.insert(70, started(70));
        assert_ne!(brain.next_task(&world).map(|t| t.quest()), Some(70));
        world.quests.insert(70, QuestEntry { status: quest_status::REWARD, ..started(70) });
        assert!(brain.offers(&world, &|_| false, &|_| true).is_empty());
        // 4 below still fits
        world.stats.level = 9;
        assert_eq!(outgrown(&mut brain, &world), Vec::<u32>::new());
        // once 51 is done nothing needs 71 and 72
        world.stats.level = 10;
        world.completed.insert(51, 1);
        assert_eq!(outgrown(&mut brain, &world), vec![70, 71, 72]);
        // gear
        brain.under_geared = true;
        brain.gear_steps = vec![70];
        assert_eq!(outgrown(&mut brain, &world), vec![71, 72]);
        // the other orders keep their own rules
        brain.focus = QuestFocus::All;
        assert!(!brain.outgrown(&world, brain.data.quests.get(71).unwrap()));
    }

    /// The log at 38, where pickups stop: room is made there too, and the outgrown quests go from 30 on.
    #[test]
    fn old_quests_make_room() {
        let (mut brain, mut world) = leveling_with(|data| {
            for id in 1000..1040 {
                let mut t = QuestTemplate::new(id);
                t.category = "QUEST".into();
                t.min_level = if id < 1020 { 3 } else { 10 };
                data.quests.quests.insert(id, t);
            }
        });
        let add = |w: &mut World, ids: std::ops::Range<u32>| w.quests.extend(ids.map(|id| (id, started(id))));
        add(&mut world, 1011..1040);
        brain.note_needed(&world);
        assert_eq!((brain.quests_in_log(&world), brain.quest_to_drop(&world).map(|d| d.0)), (29, None));
        add(&mut world, 1010..1011);
        assert_eq!(brain.quest_to_drop(&world).map(|d| d.0), Some(1010));
        // one that something needs goes last
        brain.needed.insert(1010);
        assert_eq!(brain.quest_to_drop(&world).map(|d| d.0), Some(1011));
        // 38 quests that all fit: none goes, but for one that gets nowhere
        world.quests.clear();
        world.stats.level = 7;
        add(&mut world, 1002..1040);
        assert_eq!(brain.quests_in_log(&world), 38);
        assert_eq!(brain.quest_to_drop(&world), None);
        brain.shelve(1030, "no target");
        assert_eq!(brain.quest_to_drop(&world).map(|d| d.0), Some(1030));
        world.quests.remove(&1002);
        assert_eq!(brain.quest_to_drop(&world), None);
    }

    /// 10 levels below us: given up from an empty log too, whether they count or not; not a hand-in, a work order,
    /// nor what a higher quest needs. One that an item started goes like any other.
    #[test]
    fn quests_far_below_us_go() {
        let (mut brain, mut world) = leveling_with(|data| {
            for (id, level, category) in [(3000, 10, "QUEST"), (3001, 11, "QUEST"), (3002, 10, "COIN_QUEST"), (3003, 10, "TASK"), (3004, 10, "MISSION"), (3005, 10, "QUEST"), (3006, 9, "QUEST"), (3007, 9, "QUEST"), (3008, 40, "QUEST")] {
                let mut t = QuestTemplate::new(id);
                (t.category, t.min_level) = (category.into(), level);
                data.quests.quests.insert(id, t);
            }
            data.quests.quests.get_mut(&3005).unwrap().script.item_start = true;
            // 3006 before 3007 before 3008, of level 40
            data.quests.quests.get_mut(&3007).unwrap().requires = vec![3006];
            data.quests.quests.get_mut(&3008).unwrap().requires = vec![3007];
        });
        world.stats.level = 20;
        world.quests.clear();
        let gone = |brain: &mut Brain, w: &mut World| {
            let mut out = Vec::new();
            while let Some((id, why)) = brain.quest_to_drop(w) {
                assert_eq!(why, "far below our level");
                w.quests.remove(&id);
                out.push(id);
            }
            out
        };
        let fill = |w: &mut World| w.quests.extend((3000..3008).map(|id| (id, started(id))));
        fill(&mut world);
        assert_eq!(gone(&mut brain, &mut world), vec![3000, 3002, 3005]);
        // under-geared, from the first moment on: what may lead to gear stays
        fill(&mut world);
        brain.under_geared = true;
        brain.gear_ways.insert(3000);
        assert_eq!(gone(&mut brain, &mut world), vec![3002, 3005]);
        brain.under_geared = false;
        // 3008 is done
        fill(&mut world);
        world.completed.insert(3008, 1);
        world.quests.insert(3000, QuestEntry { status: quest_status::REWARD, ..started(3000) });
        assert_eq!(gone(&mut brain, &mut world), vec![3006, 3007, 3002, 3005]);
    }

    /// The server's data: an item starts a quest when we would pick it up from an NPC too, and isn't used again for it.
    #[test]
    fn quests_from_items() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        assert!(data.items.quest_starts.len() > 150);
        let mut brain = Brain::new(data.clone(), QuestFocus::Fastest, Race::Elyos, 1);
        let mut world = World::new(1, 210040000, Position::default());
        world.stats.level = 39;
        let (diary, of) = (182201770, 1670); // "Invisible Bridges", level 38
        assert_eq!(brain.quest_from_item(&world), None);
        world.inventory.insert(7, (diary, 1));
        assert_eq!(brain.quest_from_item(&world), Some((of, diary, 7)));
        // 1607 (level 40) is above us; 2847 is for Asmodians
        world.inventory.extend([(8, (182201744, 1)), (9, (182205678, 1))]);
        assert_eq!(brain.quest_from_item(&world), Some((of, diary, 7)));
        // 3058 and 30264 need somebody in Sanctum's upper hall: a lift goes there
        for (level, item, quest) in [(49, 182208041, 3058), (50, 182209802, 30264)] {
            let mut w = World::new(1, 210060000, Position::default());
            w.stats.level = level;
            w.inventory.insert(7, (item, 1));
            assert_eq!(brain.quest_from_item(&w), Some((quest, item, 7)));
        }
        // far below us, too low, done, shelved
        for level in [37, 50] {
            world.stats.level = level;
            assert!(brain.quest_from_item(&world).is_none_or(|(q, ..)| q != of), "{level}");
        }
        world.stats.level = 39;
        world.completed.insert(of, 1);
        assert_eq!(brain.quest_from_item(&world), None);
        world.completed.clear();
        brain.shelve(of, "test");
        assert_eq!(brain.quest_from_item(&world), None);
        brain.shelved.clear();
        // in the log: not again, and no use of the item for it
        let q = started(of);
        world.quests.insert(of, q);
        assert_eq!(brain.quest_from_item(&world), None);
        let task = brain.active_task(&world, &q);
        assert!(task.is_some() && !matches!(task, Some(Task::UseItem { .. })), "{task:?}");
    }

    /// The server's data: Lavirintos in Sanctum's upper hall has 3933 for a level-45 Elyos who can pay for its Oath Stone,
    /// which is bought at the last step; and what we rode up for is at hand only up there.
    #[test]
    fn the_upper_hall() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let buys = |q: u32| data.quests.get(q).unwrap().step_buys.clone();
        assert_eq!((buys(3933), buys(3934)), (vec![(186000080, 6)], vec![(186000080, 8)]));
        assert_eq!((buys(4937), buys(4938)), (vec![(186000084, 6)], vec![(186000084, 8)]));
        let all: Vec<_> = data.quests.quests.values().filter(|t| t.step_buys.iter().any(|(i, _)| data.quests.sold_by.contains_key(i))).map(|t| t.id).collect();
        eprintln!("something to buy at a step: {all:?}");

        let mut brain = Brain::new(data.clone(), QuestFocus::Fastest, Race::Elyos, 1);
        let hall = Position { x: 1868.75, y: 1515.76, z: 805.6, heading: 0 };
        let mut world = World::new(1, 110010000, hall);
        world.stats.level = 45;
        world.nearby_quests = vec![(3933, true)];
        world.inventory.insert(1, (KINAH, 5_000_000));
        assert_eq!(brain.offer(&world, &|_| false, &|t| t.id == 3933), None, "too dear");
        world.inventory.insert(1, (KINAH, 50_000_000));
        let ask = Some(Task::Talk { quest: 3933, npc: 203701, accept: true });
        assert_eq!(brain.offer(&world, &|_| false, &|t| t.id == 3933), ask);
        assert_eq!(brain.talk_at_hand(&world, 3933), ask);
        world.position = Position { x: 1860.5, y: 1511.0, z: 590.6, heading: 0 };
        assert_eq!(brain.talk_at_hand(&world, 3933), None, "from the lower hall");
        // the signatures up there, then the stone, then Jucleas with it
        world.position = hall;
        let at = |var: u32| QuestEntry { quest_id: 3933, status: quest_status::START, vars: var };
        for (var, npc) in [(1, 203705), (2, 203706), (3, 203707), (4, 801214), (5, 801215)] {
            world.quests.insert(3933, at(var));
            assert_eq!(brain.talk_at_hand(&world, 3933), Some(Task::Talk { quest: 3933, npc, accept: false }), "{var}");
        }
        world.quests.insert(3933, at(6));
        let task = brain.active_task(&world, &at(6));
        assert!(matches!(task, Some(Task::Buy { quest: 3933, item: 186000080, count: 1, .. })), "{task:?}");
        world.inventory.insert(2, (186000080, 1));
        assert_eq!(brain.active_task(&world, &at(6)), Some(Task::Talk { quest: 3933, npc: 203752, accept: false }));
        // quests we have no target or no item for
        for quest in [3910, 3912, 3926, 3927] {
            assert!(not_yet(quest, 0, 45));
        }
        assert!(!brain.pickups.iter().any(|p| p.quest == 3935), "its ten medals come from nowhere");
        assert!(brain.pickups.iter().any(|p| p.quest == 3933) && brain.pickups.iter().any(|p| p.quest == 3934));
    }

    /// A shared quest goes into a log of 30 only when the group is at it or something needs it.
    #[test]
    fn shared_quests_leave_room() {
        let (mut brain, mut world) = world_quests();
        {
            let data = &mut Arc::get_mut(&mut brain.data).expect("only the brain holds the data").quests;
            for id in 1000..1040 {
                let mut t = QuestTemplate::new(id);
                t.category = "QUEST".into();
                data.quests.insert(id, t);
            }
            data.quests.get_mut(&20).unwrap().category = "QUEST".into();
        }
        world.quests.extend((1000..1029).map(|id| (id, started(id))));
        assert_eq!(brain.quests_in_log(&world), 29);
        assert!(brain.would_take(&world, 20, false));
        world.quests.insert(1029, started(1029));
        assert!(!brain.would_take(&world, 20, false) && brain.would_take(&world, 20, true));
        brain.needed.insert(20);
        assert!(brain.would_take(&world, 20, false));
        world.quests.extend((1030..1038).map(|id| (id, started(id))));
        assert!(!brain.would_take(&world, 20, true));
    }

    /// The server's data, both races, levels 25 to 65, every quest in the log: no mission, no Abyss entry quest and
    /// nothing that one of them, or a quest of our level or higher, needs first is ever given up.
    #[test]
    fn nothing_ahead_loses_its_way() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        for (race, ours, class) in [(Race::Elyos, QuestRace::Elyos, 1), (Race::Asmodian, QuestRace::Asmodians, 7)] {
            let mut brain = Brain::new(data.clone(), QuestFocus::Fastest, race, class);
            let own = |t: &&QuestTemplate| (t.race == QuestRace::All || t.race == ours) && (t.classes.is_empty() || t.classes.contains(&brain.class_name.to_string()));
            let all: Vec<&QuestTemplate> = data.quests.quests.values().filter(own).collect();
            for level in 25..=65u8 {
                let mut world = World::new(1, 110010000, Position::default());
                world.stats.level = level as _;
                world.quests = all.iter().map(|t| (t.id, started(t.id))).collect();
                // (worked out here in another way: from every quest forward to what it leads to)
                let goal = |t: &QuestTemplate| t.is_campaign() || tidied(t) && t.min_level + LEVEL_FIT >= level && (t.max_level == 0 || level <= t.max_level);
                let mut must: HashSet<u32> = all.iter().filter(|t| goal(t)).map(|t| t.id).collect();
                loop {
                    let n = must.len();
                    for t in all.iter().filter(|t| must.contains(&t.id)).copied().collect::<Vec<_>>() {
                        must.extend(t.requires.iter().chain(&t.script.pre_quests).chain(t.start_conditions.iter().flat_map(|c| &c.acquired)));
                    }
                    if must.len() == n {
                        break;
                    }
                }
                let fitting: HashSet<u32> = all.iter().filter(|t| goal(t) && !t.is_campaign()).map(|t| t.id).collect();
                let needed_by_others: HashSet<u32> = all.iter().filter(|t| must.contains(&t.id)).flat_map(|t| t.requires.iter().chain(&t.script.pre_quests)).copied().collect();
                let mut given_up = 0;
                brain.quest_to_drop(&world);
                for t in &all {
                    let kept = brain.keeps(t);
                    given_up += brain.old(&world, t) as usize;
                    assert!(kept || !(t.is_campaign() || comes_first(t.id) || needed_by_others.contains(&t.id)), "{ours:?} {level}: {} {}", t.id, t.name);
                    assert!(!brain.old(&world, t) || !must.contains(&t.id) && !fitting.contains(&t.id), "{ours:?} {level}: {} {}", t.id, t.name);
                }
                for id in ABYSS_ENTRY.into_iter().chain(ASCENSION).chain([1636]) {
                    if let Some(t) = all.iter().find(|t| t.id == id) {
                        assert!(brain.keeps(t), "{ours:?} {level}: {id}");
                    }
                }
                // a full log with nothing done: what goes is never one of those
                let mut left = 200;
                while let Some((id, _)) = brain.quest_to_drop(&world).filter(|_| left > 0) {
                    assert!(!needed_by_others.contains(&id) && !data.quests.get(id).unwrap().is_campaign(), "{ours:?} {level}: {id}");
                    world.quests.remove(&id);
                    left -= 1;
                }
                if level % 10 == 5 {
                    let below = all.iter().filter(|t| tidied(t) && t.min_level + LOG_OLD <= level).count();
                    eprintln!("{ours:?} {level}: {given_up} of {below} side quests {LOG_OLD}+ below may go");
                    assert!(given_up * 2 > below);
                }
            }
        }
    }

    /// Talks that end where they began (2989 without divine power).
    #[test]
    fn talks_that_go_round_end() {
        let (mut brain, mut world) = leveling();
        let at = |vars| QuestEntry { vars, ..started(51) };
        // forward with the same NPC, step after step
        for var in 0..6 {
            world.quests.insert(51, at(var));
            brain.talk_ended(&world, 51, 510);
        }
        assert!(!brain.shelved(51));
        for _ in 0..TALK_ROUNDS {
            assert!(!brain.shelved(51));
            brain.talk_ended(&world, 51, 510);
        }
        assert!(brain.on_hold(51));
    }

    /// Handed in each time, a repeatable quest ends its talks in the same state (work orders were shelved
    /// after the third, 2026-12-26).
    #[test]
    fn talks_that_finish_the_quest_are_no_circle() {
        let (mut brain, mut world) = leveling();
        let at = started(51);
        world.quests.insert(51, at);
        for _ in 0..2 * TALK_ROUNDS {
            brain.progressed(&QuestEntry { status: quest_status::COMPLETE, ..at }, Some(&at));
            brain.talk_ended(&world, 51, 510);
        }
        assert!(!brain.shelved(51) && !brain.on_hold(51));
    }

    /// Repeatable quests: again while the server lets us, and as a prerequisite only once done for good.
    #[test]
    fn repeatable_quests() {
        let (mut brain, mut world) = leveling_with(|data| {
            let t = data.quests.quests.get_mut(&52).unwrap();
            (t.max_repeat, t.reward_exp) = (3, 900_000);
            let t = data.quests.quests.get_mut(&51).unwrap();
            t.start_conditions = vec![aion_data::StartCondition { finished: vec![52], ..Default::default() }];
            // nothing to hunt or bring: an exchange
            data.quests.quests.get_mut(&50).unwrap().max_repeat = 255;
        });
        assert_eq!(brain.repeats, HashSet::from([52]));
        brain.set_pace(SLOW);
        world.nearby_quests = vec![(50, true), (52, true)];
        for done in 0..3u8 {
            if done > 0 {
                world.completed.insert(52, done);
            }
            assert!(!brain.is_done(&world, 52) && !startable(&brain.data, &world, brain.data.quests.get(51).unwrap()), "{done}");
            assert_eq!(brain.next_task(&world).map(|t| t.quest()), Some(52), "{done}");
        }
        world.completed.insert(52, 3);
        assert!(brain.is_done(&world, 52) && startable(&brain.data, &world, brain.data.quests.get(51).unwrap()));
        assert_ne!(brain.next_task(&world).map(|t| t.quest()), Some(52));
    }

    /// Against the server data: whose quests they are, what no NPC gives, what waits, and the repeatable ones.
    #[test]
    fn quests_not_for_us() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        // the Preceptors' tests: each class its own (a Chanter went for the Cleric's all night, 2026-12-26)
        for (class, own, other) in [(10, 4928, 4929), (11, 4929, 4928), (4, 4925, 4924)] {
            let b = Brain::new(data.clone(), QuestFocus::Fastest, Race::Asmodian, class);
            assert!(b.wanted(data.quests.get(own).unwrap()) && !b.wanted(data.quests.get(other).unwrap()), "{class}");
        }
        let elyos = Brain::new(data.clone(), QuestFocus::Fastest, Race::Elyos, 1);
        let asmodian = Brain::new(data.clone(), QuestFocus::Fastest, Race::Asmodian, 1);
        let picks = |b: &Brain, q: u32| b.pickups.iter().any(|p| p.quest == q);
        for q in [1355, 1514, 1391, 1845, 1644, 1559, 2670, 2846, 2343] {
            assert!(!picks(&elyos, q) && !picks(&asmodian, q), "{q}");
        }
        // (up a lift: theirs again, but for the casts 3910 wants)
        assert!(picks(&elyos, 3922) && not_yet(3910, 0, 17));
        assert!(picks(&elyos, 1385) && picks(&asmodian, 2950));
        assert!(picks(&elyos, 1767) && picks(&elyos, 3303) && picks(&asmodian, 4303), "repeatable hunts");
        eprintln!("repeatable: {} Elyos, {} Asmodians", elyos.repeats.len(), asmodian.repeats.len());
        // beyond our skill, though a merchant of nobody's sells it
        let mut world = World::new(1, 210020000, Position::default());
        world.stats.level = 33;
        assert!(elyos.gathering_beyond_us(&world, data.quests.get(1444).unwrap()));
        world.skill_levels.insert(30002, 499);
        assert!(!elyos.gathering_beyond_us(&world, data.quests.get(1444).unwrap()));
        // 24024 at 2: to the altar's zone in Morheim, not to 278004 in Reshanta, who has no button for it
        let mut brain = Brain::new(data.clone(), QuestFocus::Fastest, Race::Asmodian, 1);
        let mut world = World::new(1, 220020000, Position { x: 2700.0, y: 1800.0, z: 95.0, heading: 0 });
        world.stats.level = 37;
        let q = QuestEntry { quest_id: 24024, status: quest_status::START, vars: 2 };
        world.quests.insert(24024, q);
        let task = brain.active_task(&world, &q);
        assert!(matches!(&task, Some(Task::Visit { zone, .. }) if zone.starts_with("ALTAR_OF_THE_BLACK_DRAGON")), "{task:?}");
        // 1393 once its round trip was flown: on foot to the bastion
        let mut brain = Brain::new(data, QuestFocus::Fastest, Race::Elyos, 1);
        let mut world = World::new(1, 210020000, Position { x: 2415.0, y: 2728.0, z: 300.0, heading: 0 });
        world.stats.level = 34;
        let q = QuestEntry { quest_id: 1393, status: quest_status::START, vars: 0 };
        world.quests.insert(1393, q);
        assert!(matches!(brain.active_task(&world, &q), Some(Task::Talk { npc: 204041, .. })));
        brain.npc_useless(&world, 1393, 204041);
        let task = brain.active_task(&world, &q);
        assert!(matches!(&task, Some(Task::Visit { zone, .. }) if zone.starts_with("LEPHARIST_BASTION")), "{task:?}");
    }

    #[test]
    fn fastest_hunts_when_that_pays_more() {
        let talk = |quest, npc| Some(Task::Talk { quest, npc, accept: true });
        let (mut brain, mut world) = leveling();
        // a kill every 18 s at 9000 XP: more than any quest here
        brain.set_pace(FAST);
        let Some(Task::Grind { npcs, at }) = brain.next_task(&world) else { panic!("not hunting") };
        assert_eq!(npcs, vec![700]);
        assert_eq!((at.x, at.y), (100.0, 100.0));
        // a hunting spot is kept for a while even when it pays less all of a sudden …
        brain.set_pace(SLOW);
        assert!(matches!(brain.next_task(&world), Some(Task::Grind { .. })));
        // … until the level-up
        world.stats.level = 11;
        assert_eq!(brain.next_task(&world), talk(51, 510));
        // nothing to hunt there, or no way: the spot is left alone
        let (mut brain, mut world) = leveling();
        brain.set_pace(FAST);
        assert!(matches!(brain.next_task(&world), Some(Task::Grind { .. })));
        brain.failed(0, "no target");
        assert_eq!(brain.next_task(&world), talk(51, 510));
        // a full experience bar (the level cap before Ascension): kills give nothing
        let (mut brain, _) = leveling();
        brain.set_pace(FAST);
        world.stats.level = 10;
        world.exp = Some((400, 400));
        assert_eq!(brain.next_task(&world), talk(51, 510));
    }

    /// Three deaths at a hunting spot: another one, or a quest. Deaths elsewhere don't count.
    #[test]
    fn a_hunting_spot_that_keeps_killing_us() {
        let (mut brain, mut world) = leveling();
        world.stats.level = 10;
        brain.set_pace(FAST);
        let Some(Task::Grind { at, .. }) = brain.next_task(&world) else { panic!("not hunting") };
        for _ in 0..MAX_DEATHS {
            brain.died_hunting(&Position { x: at.x + 500.0, ..at });
        }
        brain.died_hunting(&at);
        brain.died_hunting(&at);
        assert!(matches!(brain.next_task(&world), Some(Task::Grind { .. })));
        brain.died_hunting(&at);
        assert!(!matches!(brain.next_task(&world), Some(Task::Grind { at: a, .. }) if a == at));
    }

    /// Against the server data: 548's free portal from Verteron to Reshanta, 2118 kinah from any way off it. From
    /// there home it goes with what the way costs, though Verteron has a fare too.
    #[test]
    fn no_trip_without_the_fare_back() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let brain = Brain::new(data, QuestFocus::Fastest, Race::Elyos, 8);
        let mut world = World::new(1, 210030000, Position { x: 1668.9, y: 1506.0, z: 157.2, heading: 0 });
        world.stats.level = 29;
        for q in brain.data.quests.quests.keys() {
            world.completed.insert(*q, 1);
        }
        let off = brain.fare_off(&world, 400010000).unwrap();
        world.inventory.insert(7, (KINAH, 703));
        assert!(off > 703, "{off}");
        assert_eq!(brain.route(&world, &[400010000]), None);
        assert!(brain.route_following(&world, &[400010000]).is_some(), "after a player all the same");
        world.inventory.insert(7, (KINAH, 50_000));
        assert!(brain.route(&world, &[400010000]).is_some());
        world.world_id = 400010000;
        world.inventory.insert(7, (KINAH, off + 10));
        assert!([210020000, 210030000, 110010000].iter().any(|m| brain.route(&world, &[*m]).is_some()));
    }

    /// Against the server data: the quests whose monsters count only near a place, and one near enough to lead.
    #[test]
    fn monsters_to_lead_somewhere() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut found: Vec<(u32, f32)> = data.quests.quests.values().filter_map(|t| Some((t.id, t.script.lure?.radius))).collect();
        found.sort_by_key(|f| f.0);
        eprintln!("{found:?}");
        for (quest, race, map, radius) in [(24043, Race::Asmodian, 400010000, 15.0), (1157, Race::Elyos, 210030000, 13.0), (1604, Race::Elyos, 210040000, 30.0), (3057, Race::Elyos, 210060000, 30.0), (4077, Race::Asmodian, 220050000, 10.0)] {
            assert!(found.contains(&(quest, radius)), "{quest}");
            let brain = Brain::new(data.clone(), QuestFocus::Fastest, race, 1);
            let spot = brain.lure_spot(&World::new(1, map, Position::default()), quest);
            assert!(spot.is_some_and(|(_, r)| r == radius), "{quest}: {spot:?}");
        }
        assert!(data.quests.quests[&1006].script.lure.is_none());
    }

    /// The quests that got nowhere on 2026-12-25 (TODO 61), at the steps where they were stuck.
    #[test]
    fn stuck_steps_with_server_data() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let at = |quest: u32, var: u32| QuestEntry { quest_id: quest, status: quest_status::START, vars: var };
        let setup = |race: Race, map: u32, near: u32, level: u16| {
            let brain = Brain::new(data.clone(), QuestFocus::Fastest, race, 1);
            let spot = *data.quests.spots(near, map).next().unwrap();
            let mut world = World::new(1, map, Position { x: spot.x, y: spot.y, z: spot.z, heading: 0 });
            world.stats.level = level;
            (brain, world)
        };
        // 14052: the four hand their items over in a talk, whatever the drop list says; then the one who takes them
        let (mut brain, mut world) = setup(Race::Elyos, 210040000, 204628, 42);
        for (k, (npc, item)) in [(204628, 182215340), (204627, 182215341), (204626, 182215342), (204622, 182215343)].into_iter().enumerate() {
            let task = brain.active_task(&world, &at(14052, 2));
            assert!(matches!(task, Some(Task::Talk { npc: n, .. }) if n == npc), "{task:?}");
            world.inventory.insert(k as u32 + 1, (item, 1));
        }
        let task = brain.active_task(&world, &at(14052, 2));
        assert!(matches!(task, Some(Task::Talk { npc: 204625, .. })), "{task:?}");
        // 1470: Kromede can't be got at (no party for the temple): not to the giver
        let (mut brain, world) = setup(Race::Elyos, 210020000, 790004, 33);
        assert_eq!(brain.active_task(&world, &at(1470, 0)), None);
        // 2333: the bucket from its monster, filled in its zone
        let (mut brain, mut world) = setup(Race::Asmodian, 220020000, 798084, 30);
        brain.attempts(&at(2333, 0)).tried_npcs.push(798084);
        let task = brain.active_task(&world, &at(2333, 0));
        assert!(matches!(&task, Some(Task::Kill { npcs, .. }) if npcs == &[212420]), "{task:?}");
        world.inventory.insert(1, (182204130, 1));
        let task = brain.active_task(&world, &at(2333, 0));
        assert!(matches!(&task, Some(Task::Visit { zone, .. }) if zone.starts_with("DF2_ITEMUSEAREA_Q2333")), "{task:?}");
        world.inventory.insert(2, (182204131, 1));
        let task = brain.active_task(&world, &at(2333, 0));
        assert!(matches!(task, Some(Task::Talk { npc: 798084, .. })), "{task:?}");
        // 24016 at 1: into the map that moves it on, not to its NPCs
        let (mut brain, mut world) = setup(Race::Asmodian, 220030000, 203557, 20);
        world.quests.insert(24016, at(24016, 1));
        assert_eq!(brain.data.quests.get(24016).unwrap().script.enter_vars, vec![(320030000, 1)]);
        let task = brain.active_task(&world, &at(24016, 1));
        assert!(matches!(task, Some(Task::Travel { quest: 24016, .. })), "{task:?}");
        // 24023: left alone, but handed in
        let (mut brain, world) = setup(Race::Asmodian, 220020000, 204372, 32);
        assert_eq!(brain.active_task(&world, &at(24023, 1)), None);
        assert!(brain.shelved(24023) && brain.out_of_reach.contains_key(&24023));
        let done = QuestEntry { status: quest_status::REWARD, ..at(24023, 3) };
        let task = brain.active_task(&world, &done);
        assert!(matches!(task, Some(Task::Talk { npc: 204372, .. })), "{task:?}");
        // 24052 at 1 without the item: held, nobody gives it again
        let (mut brain, world) = setup(Race::Asmodian, 220040000, 204753, 42);
        assert_eq!(brain.active_task(&world, &at(24052, 1)), None);
        assert!(brain.shelved(24052));
        // 1971 past its last step
        let (brain, mut world) = setup(Race::Elyos, 110010000, 203812, 33);
        world.quests.insert(1971, at(1971, 1));
        assert_eq!(brain.quest_past_its_end(&world), None);
        world.quests.insert(1971, at(1971, 2));
        assert_eq!(brain.quest_past_its_end(&world), Some(1971));
    }

    /// Monsters without a way: the mission stops going first too, though no NPC was named.
    #[test]
    fn a_mission_whose_monsters_are_out_of_reach_does_not_go_first() {
        let (mut brain, mut world) = leveling();
        brain.set_pace(SLOW);
        world.stats.level = 12;
        world.quests.insert(60, started(60));
        assert_eq!(brain.next_task(&world).map(|t| t.quest()), Some(60));
        for _ in 0..MAX_FAILURES {
            brain.failed(60, UNREACHABLE);
        }
        brain.shelved.clear();
        assert_eq!(brain.next_task(&world).map(|t| t.quest()), Some(51));
    }

    /// A quest under way isn't rated better than what it was measured to take.
    #[test]
    fn started_quests_take_their_measured_time() {
        let mut t = QuestTemplate::new(1);
        assert_eq!(share_left(&t, &started(1)), 1.0);
        t.script.max_step = Some(3);
        let q = |vars, status| QuestEntry { quest_id: 1, status, vars };
        assert_eq!(share_left(&t, &q(2, quest_status::START)), 0.5);
        assert_eq!(share_left(&t, &q(2, quest_status::REWARD)), 0.0);
    }

    /// A dangerous mission waits for more members, not for the clock.
    #[test]
    fn dangerous_missions_wait_for_the_group() {
        let (mut brain, _) = leveling();
        brain.hold_for_group(60, 1, None, SHELVE_LONG);
        let later = |b: &mut Brain| b.group_holds.get_mut(&60).unwrap().1 -= GROUP_HOLD_MIN;
        // somebody passing by just then
        brain.more_helpers(2);
        assert!(brain.shelved(60));
        later(&mut brain);
        brain.more_helpers(1);
        assert!(brain.shelved(60));
        brain.more_helpers(2);
        assert!(!brain.shelved(60));
        // two weren't enough: refused again, it takes three
        brain.hold_for_group(60, 0, None, SHELVE_LONG);
        later(&mut brain);
        brain.more_helpers(2);
        assert!(brain.shelved(60));
        brain.more_helpers(3);
        assert!(!brain.shelved(60));
    }

    /// Quests behind the same guards are held together, and come back together once enough of us are near.
    #[test]
    fn quests_behind_the_same_guards_wait_together() {
        let p = |x, y| Position { x, y, z: 0.0, heading: 0 };
        let (mut brain, mut world) = leveling();
        // 50's NPC is at 10, 60's at 50, 51's at 300; 52's monsters are around (100, 100)
        assert_eq!(brain.behind_guards(&world, 50, 1, p(10.0, 0.0)), [60]);
        assert_eq!(brain.behind_guards(&world, 50, 2, p(10.0, 0.0)), [0u32; 0], "another map");
        assert_eq!(brain.behind_guards(&world, 51, 1, p(300.0, 0.0)), [0u32; 0]);
        world.quests.insert(52, started(52));
        assert_eq!(brain.behind_guards(&world, 51, 1, p(100.0, 100.0)), [52]);
        // (some of them stand farther off: there are others to hunt)
        assert_eq!(brain.behind_guards(&world, 51, 1, p(100.0, 159.5)), [0u32; 0]);

        for quest in [50, 60] {
            brain.hold_for_group(quest, 1, Some(4), SHELVE_LONG);
        }
        assert_eq!(brain.behind_guards(&world, 51, 1, p(10.0, 0.0)), [0u32; 0], "held already");
        for quest in [50, 60] {
            brain.group_holds.get_mut(&quest).unwrap().1 -= GROUP_HOLD_MIN;
        }
        brain.more_helpers(3);
        assert!(brain.shelved(50) && brain.shelved(60), "more than last time, but too few");
        brain.more_helpers(4);
        assert!(!brain.shelved(50) && !brain.shelved(60));
        // enough by the count and refused all the same: one more
        brain.hold_for_group(50, 4, Some(4), SHELVE_LONG);
        brain.group_holds.get_mut(&50).unwrap().1 -= GROUP_HOLD_MIN;
        brain.more_helpers(4);
        assert!(brain.shelved(50));
        // held longer for something else meanwhile: that hold stays
        brain.hold(50, "keeps killing us", SHELVE_LONG * 2);
        brain.more_helpers(5);
        assert!(brain.shelved(50));
    }

    /// An NPC no way leads to from two places far apart: its quests are out, for all bots of the race and also after
    /// "stuck".
    #[test]
    fn quests_without_a_way_stay_out() {
        let p = |x, y| Position { x, y, z: 0.0, heading: 0 };
        let (mut brain, world) = leveling_with(|data| data.quests.quests.get_mut(&52).unwrap().script.end_npcs = vec![530]);
        let talk = |quest, npc| Task::Talk { quest, npc, accept: true };
        let at = p(300.0, 0.0);
        assert!(!brain.no_way_is_news(&world, &talk(51, 510), p(0.0, 0.0), p(200.0, 0.0)), "not at its spot: a portal on the way");
        assert!(brain.no_way_is_news(&world, &talk(51, 510), p(0.0, 0.0), at));
        brain.no_way_from(&world, &talk(51, 510), p(0.0, 0.0), at);
        assert!(!brain.shelved(51));
        assert!(!brain.no_way_is_news(&world, &talk(51, 510), p(150.0, 0.0), at), "too near to the first place");
        brain.no_way_from(&world, &talk(51, 510), p(150.0, 0.0), at);
        assert!(!brain.shelved(51));
        brain.no_way_from(&world, &talk(51, 510), p(0.0, 250.0), at);
        assert!(brain.shelved(51) && !brain.shelved(50) && !brain.shelved(60));
        assert_eq!(brain.locate(&world, 510), None);
        brain.forget_unreachable();
        brain.set_pace(SLOW);
        assert_ne!(brain.next_task(&world).map(|t| t.quest()), Some(51));
        assert!(brain.shelved(51));
        // the next bot knows, one of the other race doesn't
        for (race, out) in [(Race::Elyos, true), (Race::Asmodian, false)] {
            let mut other = Brain::new(brain.data.clone(), QuestFocus::Fastest, race, 0);
            other.set_no_ways(brain.no_ways.clone());
            other.sync_no_ways(&world);
            assert_eq!(other.shelved(51), out, "{race:?}");
        }

        // under way: 52 can't be handed in, though its monsters are in reach
        let mut world = world;
        world.quests.insert(52, started(52));
        for from in [p(0.0, 0.0), p(0.0, 250.0)] {
            brain.no_way_from(&world, &talk(52, 530), from, p(120.0, 0.0));
        }
        assert!(brain.shelved(52));
    }

    /// One of two spots without a way: the other one is gone to.
    #[test]
    fn an_npc_with_another_spot_is_not_out() {
        let p = |x, y| Position { x, y, z: 0.0, heading: 0 };
        let (mut brain, world) =
            leveling_with(|data| data.quests.spawns.get_mut(&510).unwrap().push(aion_data::Spot { map_id: 1, x: 300.0, y: 300.0, z: 0.0 }));
        for from in [p(0.0, 0.0), p(0.0, 250.0)] {
            brain.no_way_from(&world, &Task::Talk { quest: 51, npc: 510, accept: true }, from, p(300.0, 0.0));
        }
        assert!(brain.no_way_to(1, &p(300.0, 0.0)) && !brain.shelved(51));
        assert_eq!(brain.locate(&world, 510), Some(Location::Spot(p(300.0, 300.0))));
    }

    /// Against the server data: 3038, in the log already (shared), with its NPC 798200 in a crater without a way in.
    #[test]
    fn the_doctor_in_the_crater_is_left_out() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut brain = Brain::new(data, QuestFocus::Fastest, Race::Elyos, 11);
        let p = |x, y, z| Position { x, y, z, heading: 0 };
        let mut world = World::new(1, 210060000, p(2231.0, 2264.6, 47.6));
        world.stats.level = 47;
        world.quests.insert(3038, started(3038));
        let task = Task::Talk { quest: 3038, npc: 798200, accept: false };
        let to = p(2707.04, 1655.61, 48.625);
        brain.no_way_from(&world, &task, p(2231.0, 2264.6, 47.6), to);
        assert!(!brain.shelved(3038));
        brain.no_way_from(&world, &task, p(1396.1, 1559.9, 30.9), to);
        assert!(brain.shelved(3038));
        world.quests.clear();
        brain.forget_unreachable();
        brain.sync_no_ways(&world);
        assert!(brain.shelved(3038) && !brain.shelved(3032));
    }

    #[test]
    fn fastest_keeps_at_it_and_the_campaign_in_order() {
        let (mut brain, mut world) = leveling();
        brain.set_pace(SLOW);
        // 51 in progress, and we walked off towards the near quest: a little better isn't
        // enough to switch …
        world.quests.insert(51, QuestEntry { quest_id: 51, status: quest_status::START, vars: 0 });
        assert!(matches!(brain.next_task(&world), Some(t) if t.quest() == 51));
        world.position.x = 250.0;
        assert!(matches!(brain.next_task(&world), Some(t) if t.quest() == 51));
        // Ascension before everything
        let (mut brain, mut world) = leveling_with(|data| {
            let mut t = QuestTemplate::new(1006);
            t.category = "MISSION".into();
            t.script.talk_npcs = vec![510];
            data.quests.quests.insert(1006, t);
        });
        brain.set_pace(FAST);
        world.quests.insert(1006, QuestEntry { quest_id: 1006, status: quest_status::START, vars: 0 });
        assert!(matches!(brain.next_task(&world), Some(t) if t.quest() == 1006));
        // the Abyss entry quests too, however far outleveled (a bot a GM leveled), in every order
        for focus in [QuestFocus::Fastest, QuestFocus::CampaignFirst, QuestFocus::All] {
            let (mut brain, mut world) = leveling_with(|data| {
                let mut t = QuestTemplate::new(1920);
                t.category = "MISSION".into();
                t.min_level = 25;
                t.script.talk_npcs = vec![510];
                data.quests.quests.insert(1920, t);
            });
            brain.focus = focus;
            brain.set_pace(FAST);
            world.stats.level = 55;
            world.quests.insert(51, QuestEntry { quest_id: 51, status: quest_status::START, vars: 0 });
            world.quests.insert(1920, QuestEntry { quest_id: 1920, status: quest_status::START, vars: 0 });
            assert!(matches!(brain.next_task(&world), Some(t) if t.quest() == 1920), "{focus:?}");
        }
    }

    #[test]
    fn quest_estimates() {
        let (brain, mut world) = leveling();
        let task = Task::Kill { quest: 52, npcs: vec![700] };
        // two of the five killed: three kills of 9000 XP and the reward
        world.quests.insert(52, QuestEntry { quest_id: 52, status: quest_status::START, vars: 2 });
        let e = brain.estimate(&world, &FAST, &task, 0.0);
        assert_eq!(e.xp, 500.0 + 3.0 * 9000.0);
        // three fights of 18 s, the walk there, the talk and the way to the far end NPC not counted twice; and
        // about as much again for the tries that come to nothing (`Ledger::cost`)
        assert!(e.secs > 108.0 && e.secs < 300.0, "{e:?}");
        // handing in: only the reward, only the way
        world.quests.insert(52, QuestEntry { quest_id: 52, status: quest_status::REWARD, vars: 5 });
        let e = brain.estimate(&world, &FAST, &Task::Talk { quest: 52, npc: 500, accept: false }, 0.0);
        assert_eq!(e.xp, 500.0);
        assert!(e.secs < 15.0, "{e:?}");
        // another map costs
        let far = brain.estimate(&world, &FAST, &Task::Talk { quest: 50, npc: 500, accept: true }, 3.0 * xp::HOP_SECS);
        let near = brain.estimate(&world, &FAST, &Task::Talk { quest: 50, npc: 500, accept: true }, 0.0);
        assert!((far.secs - near.secs - 3.0 * xp::HOP_SECS).abs() < 10.0);
    }

    fn action_of(step: &TalkStep) -> u16 {
        let TalkStep::Send(p) = step else { panic!("{step:?}") };
        let mut r = Reader::new(&p[5..]);
        r.u32().unwrap();
        r.u16().unwrap()
    }

    #[test]
    fn steps_of_pages() {
        assert_eq!(step_of(1011), Some(1));
        assert_eq!(step_of(1012), Some(1));
        assert_eq!(step_of(1352), Some(2));
        assert_eq!(step_of(1693), Some(3));
        assert_eq!(step_of(4080), Some(10));
        assert_eq!(step_of(10), None);
        assert_eq!(candidates(1693, quest_status::START)[0], act::SETPRO1 + 2);
        assert_eq!(candidates(1011, quest_status::NONE)[0], act::QUEST_ACCEPT_1);
    }

    #[test]
    fn accept_flow() {
        let st = |_| quest_status::NONE;
        let (mut run, _) = TalkRun::start(77, 203057, 1102, 0, vec![], 0);
        // NPC quest list → select the quest
        let s = run.on_page(Dialog { object_id: 77, page: 10, quest_id: 0 }, &st);
        assert_eq!(action_of(&s), act::QUEST_SELECT);
        // start page → accept
        let s = run.on_page(Dialog { object_id: 77, page: 4762, quest_id: 1102 }, &st);
        assert_eq!(action_of(&s), act::QUEST_ACCEPT_1);
        run.on_quest(&QuestEntry { quest_id: 1102, status: quest_status::START, vars: 0 });
        assert!(run.progressed);
        assert_eq!(run.on_page(Dialog { object_id: 77, page: 1003, quest_id: 1102 }, &st), TalkStep::Done);
    }

    #[test]
    fn item_check_before_the_handlers_other_buttons() {
        // 24014 at var 5, Hadur (203668): the handler takes SETPRO3 at 1 and 5 (into 6, which
        // nothing handles) and the item check at 5
        let st = |_| quest_status::START;
        let talk = |has_items: bool, avoid: Vec<u16>| QuestTalk {
            buttons: vec![(act::CHECK_USER_HAS_QUEST_ITEM, vec![5]), (act::SETPRO1 + 1, vec![1, 5]), (act::SETPRO1 + 2, vec![1, 5])],
            var: 5,
            has_items,
            avoid,
            actions: vec![act::CHECK_USER_HAS_QUEST_ITEM, act::SETPRO1 + 1, act::SETPRO1 + 2],
            ..Default::default()
        };
        let (mut run, _) = TalkRun::start(9, 203668, 24014, 0, vec![], 0);
        run.set_quest_talk(talk(true, vec![]));
        let s = run.on_page(Dialog { object_id: 9, page: 2716, quest_id: 24014 }, &st);
        assert_eq!(action_of(&s), act::CHECK_USER_HAS_QUEST_ITEM);
        // without the item (the caller avoids the step's SETPROs): never SETPRO2/3
        let (mut run, _) = TalkRun::start(9, 203668, 24014, 0, vec![], 0);
        run.set_quest_talk(talk(false, vec![act::SETPRO1 + 1, act::SETPRO1 + 2]));
        let mut page = 2716;
        for _ in 0..MAX_ACTIONS {
            let s = run.on_page(Dialog { object_id: 9, page, quest_id: 24014 }, &st);
            if s == TalkStep::Done {
                break;
            }
            let a = action_of(&s);
            assert!(a != act::SETPRO1 + 1 && a != act::SETPRO1 + 2, "pressed {a}");
            page = a; // echoed: nothing took it
        }
    }

    #[test]
    fn handler_sub_page_before_guesses() {
        // 24015 at Taora: SELECT1_1_1 starts the quest's movie and sets var 1; SETPRO1 only closes
        let st = |_| quest_status::START;
        let (mut run, _) = TalkRun::start(4, 203669, 24015, 0, vec![], 0);
        run.set_quest_talk(QuestTalk { actions: vec![1013, act::SETPRO1, 2034 + 1], ..Default::default() });
        let s = run.on_page(Dialog { object_id: 4, page: 1011, quest_id: 24015 }, &st);
        assert_eq!(action_of(&s), 1013);
        // echoed: next the handler's SETPRO1; another step's sub-page (SELECT4_1) never from here
        let s = run.on_page(Dialog { object_id: 4, page: 1013, quest_id: 24015 }, &st);
        assert_eq!(action_of(&s), act::SETPRO1);
        // 2493: SET_SUCCEED at the first spot
        let (mut run, _) = TalkRun::start(4, 204435, 2493, 0, vec![], 0);
        run.set_quest_talk(QuestTalk { actions: vec![act::SETPRO1 + 255], ..Default::default() });
        let s = run.on_page(Dialog { object_id: 4, page: 1011, quest_id: 2493 }, &st);
        assert_eq!(action_of(&s), act::SETPRO1 + 255);
    }

    #[test]
    fn unhandled_button_echo_tries_the_next() {
        let st = |_| quest_status::START;
        let (mut run, _) = TalkRun::start(5, 203071, 1001, 3, vec![], 0);
        let s = run.on_page(Dialog { object_id: 5, page: 1693, quest_id: 1001 }, &st);
        assert_eq!(action_of(&s), act::SETPRO1 + 2);
        // server: no handler took SETPRO3 → page 10002 echoed
        let s = run.on_page(Dialog { object_id: 5, page: act::SETPRO1 + 2, quest_id: 1001 }, &st);
        assert_eq!(action_of(&s), act::SELECT_QUEST_REWARD);
        // reward window → pick the first reward
        let s = run.on_page(Dialog { object_id: 5, page: 5, quest_id: 1001 }, &st);
        assert_eq!(action_of(&s), act::SELECTED_QUEST_REWARD1);
    }

    #[test]
    fn dialog_switch_drops_the_other_quests_reward_choice() {
        let st = |_| quest_status::REWARD;
        // came for 1005 with reward 3 of 3 chosen; the NPC shows 1123's reward (no choices) first
        let (mut run, _) = TalkRun::start(5, 203075, 1005, 3, vec![], 0);
        run.reward_index = 2;
        let d = Dialog { object_id: 5, page: 5, quest_id: 1123 };
        assert!(run.switches_quest(&d));
        run.switch_quest(1123, QuestTalk::default());
        assert_eq!(action_of(&run.on_page(d, &st)), act::SELECTED_QUEST_NOREWARD);
        // the same without the caller's switch
        let (mut run, _) = TalkRun::start(5, 203075, 1005, 3, vec![], 0);
        run.reward_index = 2;
        assert_eq!(action_of(&run.on_page(d, &st)), act::SELECTED_QUEST_NOREWARD);
    }

    #[test]
    fn button_for_the_current_var_first() {
        // 1002, Daminu at var 14: SETPRO6 (hand in, var 14) before SETPRO5 (step guess from the page)
        let st = |_| quest_status::START;
        let (mut run, _) = TalkRun::start(8, 730008, 1002, 0, vec![(act::SETPRO1 + 5, vec![14]), (act::SETPRO1 + 2, vec![3])], 14);
        let s = run.on_page(Dialog { object_id: 8, page: 2461, quest_id: 1002 }, &st);
        assert_eq!(action_of(&s), act::SETPRO1 + 5);
        // without a match: the page's guess, and buttons of other vars after everything else
        let (mut run, _) = TalkRun::start(8, 730008, 1002, 0, vec![(act::SETPRO1 + 4, vec![3])], 14);
        let s = run.on_page(Dialog { object_id: 8, page: 2461, quest_id: 1002 }, &st);
        assert_ne!(action_of(&s), act::SETPRO1 + 4);
    }

    /// 1929, Ecus at the whole var value 98 (var 0 shows 34): SELECT5_3 (2546), the handler's button
    /// for 98, comes first on its page 2375 (2026-11-27: never pressed, compared with 34).
    #[test]
    fn button_for_a_step_past_63() {
        let st = |_| quest_status::START;
        let (mut run, _) = TalkRun::start(6, 205111, 1929, 0, vec![], 0);
        let q = QuestEntry { quest_id: 1929, status: quest_status::START, vars: 98 };
        assert_eq!(q.var(0), 34);
        run.set_quest_talk(QuestTalk { buttons: vec![(2546, vec![98]), (2720, vec![96])], var: q.var(0), vars: q.vars, actions: vec![2546, 2720], ..Default::default() });
        let s = run.on_page(Dialog { object_id: 6, page: 2375, quest_id: 1929 }, &st);
        assert_eq!(action_of(&s), 2546);
        // steps of 63 or less are var 0 alone
        assert!(q.at_step(98) && q.at_step(34) && !q.at_step(96));
    }

    #[test]
    fn item_handed_over_then_checked() {
        // 2004, Derot at var 1: SETPRO2 gives the cube and shows the quest list; reopen the
        // quest and go on to the item check
        let st = |_| quest_status::START;
        let (mut run, _) = TalkRun::start(3, 203539, 2004, 0, vec![], 1);
        let s = run.on_page(Dialog { object_id: 3, page: 10, quest_id: 0 }, &st);
        assert_eq!(action_of(&s), act::QUEST_SELECT);
        let s = run.on_page(Dialog { object_id: 3, page: 1352, quest_id: 2004 }, &st);
        assert_eq!(action_of(&s), act::SETPRO1 + 1);
        run.on_item();
        let s = run.on_page(Dialog { object_id: 3, page: 10, quest_id: 0 }, &st);
        assert_eq!(action_of(&s), act::QUEST_SELECT);
        let mut s = run.on_page(Dialog { object_id: 3, page: 1352, quest_id: 2004 }, &st);
        // unhandled buttons come back as echoes until the item check
        while action_of(&s) != act::CHECK_USER_HAS_QUEST_ITEM {
            s = run.on_page(Dialog { object_id: 3, page: action_of(&s), quest_id: 2004 }, &st);
        }
        assert!(run.progressed);
    }

    #[test]
    fn advanced_class_plans() {
        assert_eq!(planned_advanced_class("mixed", 0, 0), Some("GLADIATOR"));
        assert_eq!(planned_advanced_class("mixed", 0, 1), Some("TEMPLAR"));
        assert_eq!(planned_advanced_class("mixed", 0, 2), Some("GLADIATOR"));
        assert_eq!(planned_advanced_class("second", 9, 1), Some("CHANTER"));
        assert_eq!(planned_advanced_class("templar,ranger,sorcerer,cleric,gunner,bard", 3, 7), Some("RANGER"));
        assert_eq!(planned_advanced_class("second", 15, 0), Some("BARD"));
        assert_eq!(planned_advanced_class("mixed", 1, 0), None);
        // the other classes' buttons are skipped
        let st = |_| quest_status::START;
        let (mut run, _) = TalkRun::start(4, 203067, 1006, 0, vec![(10004, vec![5]), (10005, vec![5])], 5);
        run.avoid = vec![10004];
        let s = run.on_page(Dialog { object_id: 4, page: 2375, quest_id: 1006 }, &st);
        assert_eq!(action_of(&s), 10005);
    }

    #[test]
    fn npc_without_the_quest() {
        let st = |_| quest_status::REWARD;
        let (mut run, _) = TalkRun::start(9, 203088, 1205, 0, vec![], 0);
        let s = run.on_page(Dialog { object_id: 9, page: 10, quest_id: 0 }, &st);
        assert_eq!(action_of(&s), act::QUEST_SELECT);
        assert_eq!(run.on_page(Dialog { object_id: 9, page: act::QUEST_SELECT, quest_id: 1205 }, &st), TalkStep::Done);
    }

    #[test]
    fn class_tables() {
        assert_eq!(class_name(8), "SPIRIT_MASTER");
        assert_eq!(class_reward_group(1), "fighter");
        assert_eq!(class_reward_group(0), "");
    }

    /// 1929 (A Sliver of Darkness): the bots lost its instance at vars 93-98 and tried a portal
    /// that does nothing; its handler puts those vars back to 2 on entering the world outside.
    #[test]
    fn relog_for_a_quest_stuck_outside_its_instance() {
        let mut data = GameData::default();
        let mut q = QuestTemplate::new(1929);
        q.script.private_instances = vec!["IDLF1B_STIGMA".into()];
        q.script.events = vec!["OnEnterWorld".into()];
        data.quests.quests.insert(1929, q);
        let mut plain = QuestTemplate::new(1930);
        plain.script.private_instances = vec!["IDLF1B_STIGMA".into()];
        data.quests.quests.insert(1930, plain);
        let mut brain = Brain::new(Arc::new(data), QuestFocus::All, Race::Elyos, 0);
        let mut world = World::new(1, 1, Position::default());
        world.quests.insert(1929, QuestEntry { quest_id: 1929, status: quest_status::START, vars: 93 });
        brain.instance_hop_failed(1929, &world);
        assert_eq!(brain.take_relog(), None, "one failure");
        brain.instance_hop_failed(1929, &world);
        assert_eq!(brain.take_relog(), Some(1929));
        assert_eq!(brain.take_relog(), None, "once");
        brain.instance_hop_failed(1929, &world);
        brain.instance_hop_failed(1929, &world);
        assert_eq!(brain.take_relog(), None, "not again within half an hour");
        // no reset on entering the world: a relog wouldn't help
        brain.instance_hop_failed(1930, &world);
        brain.instance_hop_failed(1930, &world);
        assert_eq!(brain.take_relog(), None);
        if let Some(dir) = std::env::var_os("AION_STATIC_DATA") {
            let data = GameData::load(std::path::Path::new(&dir)).unwrap();
            assert!(data.quests.get(1929).unwrap().script.resets_on_relog());
            let n = data.quests.quests.values().filter(|q| q.script.resets_on_relog()).count();
            assert!((10..=30).contains(&n), "{n} quests reset on a relog");
        }
    }

    /// Selects `quest` from the NPC's list with what `t` knows, on the way to its first page.
    fn talk_opened(quest: u32, t: QuestTalk) -> TalkRun {
        let (mut run, _) = TalkRun::start(7, 1, quest, 0, vec![], 0);
        run.set_quest_talk(t);
        let s = run.on_page(Dialog { object_id: 7, page: 10, quest_id: 0 }, &|_| quest_status::START);
        assert_eq!(action_of(&s), act::QUEST_SELECT);
        run
    }

    /// 1393 (New Flight Path) shows page 1003 at its first step: SETPRO1 there starts the flight.
    #[test]
    fn page_1003_of_a_started_quest_is_a_step() {
        let st = |_| quest_status::START;
        let page = |page, quest_id| Dialog { object_id: 7, page, quest_id };
        let mut run = talk_opened(1393, QuestTalk { actions: vec![act::SETPRO1], ..Default::default() });
        assert_eq!(action_of(&run.on_page(page(1003, 1393), &st)), act::SETPRO1);
        // no button of the handler here: nothing to press
        let mut run = talk_opened(1393, QuestTalk::default());
        assert_eq!(run.on_page(page(1003, 1393), &st), TalkStep::Done);
        // 2367: SELECT1_1 hands over the box, then SETPRO10 takes that way
        let ways = vec![1012, 1097, act::SETPRO1 + 9, act::SETPRO1 + 19];
        let mut run = talk_opened(2367, QuestTalk { actions: ways, item_buttons: vec![1012], ..Default::default() });
        assert_eq!(action_of(&run.on_page(page(1003, 2367), &st)), 1012);
        // 2303 greets us with the page and stays on another after SETPRO10: never SETPRO20 too
        let ways = vec![act::SETPRO1 + 9, act::SETPRO1 + 19];
        let (mut run, _) = TalkRun::start(7, 798082, 2303, 0, vec![], 0);
        run.set_quest_talk(QuestTalk { actions: ways, ..Default::default() });
        assert_eq!(action_of(&run.on_page(page(1003, 2303), &st)), act::SETPRO1 + 9);
        run.on_quest(&QuestEntry { quest_id: 2303, status: quest_status::START, vars: 11 });
        let mut s = run.on_page(page(1012, 2303), &st);
        while s != TalkStep::Done {
            assert_ne!(action_of(&s), act::SETPRO1 + 19);
            s = run.on_page(page(action_of(&s), 2303), &st);
        }
    }

    /// After an accept page 1003 is only the acknowledgement, whatever buttons the NPC has.
    #[test]
    fn page_1003_after_an_accept_ends_the_talk() {
        let page = |page| Dialog { object_id: 7, page, quest_id: 1393 };
        let (mut run, _) = TalkRun::start(7, 204041, 1393, 0, vec![], 0);
        run.set_quest_talk(QuestTalk { actions: vec![act::SETPRO1], ..Default::default() });
        let s = run.on_page(page(1011), &|_| quest_status::NONE);
        assert_eq!(action_of(&s), act::QUEST_ACCEPT_1);
        run.on_quest(&QuestEntry { quest_id: 1393, status: quest_status::START, vars: 0 });
        assert_eq!(run.on_page(page(1003), &|_| quest_status::START), TalkStep::Done);
    }

    /// 24052 (A Frozen City): SELECT1_2 hands over the item, SETPRO1 moves on without it too.
    #[test]
    fn item_button_before_the_step_button() {
        let st = |_| quest_status::START;
        let page = |page, quest_id| Dialog { object_id: 7, page, quest_id };
        let talk = |item_buttons: Vec<u16>| QuestTalk {
            buttons: vec![(1097, vec![0]), (act::SETPRO1, vec![0])],
            actions: vec![1012, 1097, act::SETPRO1],
            item_buttons,
            ..Default::default()
        };
        let mut run = talk_opened(24052, talk(vec![1097]));
        assert_eq!(action_of(&run.on_page(page(1011, 24052), &st)), 1097);
        run.on_item();
        assert_eq!(action_of(&run.on_page(page(1097, 24052), &st)), act::SETPRO1);
        // we hold it already
        let mut run = talk_opened(24052, talk(vec![]));
        assert_eq!(action_of(&run.on_page(page(1011, 24052), &st)), act::SETPRO1);
        // not from another step's page
        let mut run = talk_opened(24052, QuestTalk { actions: vec![1097], item_buttons: vec![1097], ..Default::default() });
        assert_eq!(action_of(&run.on_page(page(1352, 24052), &st)), act::SETPRO1 + 1);
        // 24023, 204408 at var 1: SETPRO2 gives the item and moves on in one
        let t = QuestTalk {
            buttons: vec![(act::CHECK_USER_HAS_QUEST_ITEM, vec![3]), (act::SETPRO1 + 1, vec![1])],
            var: 1,
            actions: vec![1354, act::CHECK_USER_HAS_QUEST_ITEM, act::SETPRO1 + 1],
            item_buttons: vec![act::SETPRO1 + 1],
            ..Default::default()
        };
        let mut run = talk_opened(24023, t);
        assert_eq!(action_of(&run.on_page(page(1352, 24023), &st)), act::SETPRO1 + 1);
    }

    /// 1971 (`report_to_many`): a SETPRO at the last NPC steps past the end, where the quest is stuck.
    #[test]
    fn last_step_of_report_to_many_takes_no_setpro() {
        let st = |_| quest_status::START;
        let page = |page| Dialog { object_id: 7, page, quest_id: 1971 };
        // (2375, or 10002 for data-driven quests)
        for last_page in [2375, 10002] {
            let mut run = talk_opened(1971, QuestTalk { var: 1, last_step: true, ..Default::default() });
            let mut s = run.on_page(page(last_page), &st);
            assert_eq!(action_of(&s), act::SELECT_QUEST_REWARD);
            while s != TalkStep::Done {
                let a = action_of(&s);
                assert!(!(act::SETPRO1..act::SETPRO1 + 255).contains(&a), "pressed {a}");
                s = run.on_page(page(a), &st);
            }
        }
        // an earlier step: its SETPRO as ever
        let mut run = talk_opened(1971, QuestTalk::default());
        assert_eq!(action_of(&run.on_page(page(1352), &st)), act::SETPRO1 + 1);
    }
}
