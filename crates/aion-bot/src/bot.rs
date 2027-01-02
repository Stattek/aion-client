//! One bot: connect, make sure a character exists, enter the world and play.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use aion_client::combat::{auto_attack_hit_ms, Attacks, Context, Other, Refusal, Scene, SkillBook, SkillTarget, Hate};
use aion_client::movement::{approach_point, Mover, RUN_SPEED};
use aion_client::world::Dialog;
use aion_client::{ClientError, Identity, Session, World, WorldEvent};
use aion_proto::game::cm;
use aion_data::{Counter, GameData};
use aion_nav::{query::path_len, Leap, LeapKind, LeapLimits, NavMap, NavRegistry, Ride, RidePart};
use aion_proto::game::cm::{dialog_action, emotion_type, move_type};
use aion_proto::game::sm::{at_step, counter_flag, quest_status, PlayMovie, QuestEntry, ServerPacket};
use aion_proto::game::types::{Gender, Position, Race, StartClass};
use rand::Rng;
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::quests::{Brain, Flight, Hop, Location, QuestTalk, TalkRun, TalkStep, Task, Travel};
use bags::{BagPlan, SellStage};
use bind::BindPlan;
use consumables::ConsumablePlan;
use crafting::CraftPlan;
use gathering::{GatherPlan, TrainStage};
use gear::GearPlan;
use market::{MarketPlan, MarketStage};
pub(crate) use market::{load_listings, save_listings};
use search::{searching, Search};
pub(crate) use search::set_most_searches;
use stigma::StigmaPlan;
use group::{GroupPlan, GroupTurn};
use instance::{InstancePlan, Rally};

mod aggro;
mod airways;
mod artifact;
mod bags;
mod bind;
mod buffs;
mod chat;
mod chat_lines;
mod coins;
mod commands;
mod consumables;
mod crafting;
mod crowd;
mod danger;
mod dodge;
mod doors;
mod escape;
mod gathering;
mod siege;
mod soul_heal;
// the kinds of skills with their own rules (TODO 85)
mod areas;
mod charge;
mod getaway;
mod mana;
mod rescue;
mod servants;
mod special;
mod stealth;
mod toggles;
mod traps;
mod stance;
mod gear;
mod market;
mod stigma;
mod group;
mod guide;
mod hands;
mod hate;
mod instance;
mod jobs;
mod kisk;
mod lift;
mod lure;
mod mantras;
mod pace;
mod pulls;
mod pvp;
mod rest;
mod rolls;
mod search;
mod status_view;
mod summon;
mod warehouse;
mod ways;
use aion_data::FlyPath;
use crate::stats::Stats;
use crate::status::STATUS;
use crate::{Args, Behavior, ClassChoice, RaceChoice};

/// How often our gear is weighed against the gear quests' rewards.
const GEAR_SYNC: Duration = Duration::from_secs(15);
/// A quest whose way is too dangerous is looked at again after this long, twice as long after each
/// further refusal at the same level, at most `WAY_HOLD_MOST` (`way_hold`).
const WAY_HOLD: Duration = Duration::from_secs(5 * 60);
const WAY_HOLD_MOST: Duration = Duration::from_secs(60 * 60);
const MISSION_HOLD: Duration = Duration::from_secs(45 * 60);
const MAP_LOAD: Duration = Duration::from_secs(3);
const HUNT_RADIUS: f32 = 30.0;
/// Hunting for experience (`Task::Grind`): this far from the spot's middle we walk back to it.
const GRIND_REACH: f32 = 45.0;
const WANDER_RADIUS: f32 = 15.0;
/// This many paths in a row not found while within `STUCK_RADIUS` of where the first failed: we
/// stand on a bit of navmesh cut off from the rest. Forget the spots and quests given up as out
/// of reach, wander farther and let wandering leap off.
const STUCK_AFTER: u32 = 5;
/// Whether we are still at the loot of `corpse` (opened, waiting for its list): then it stays open.
fn loot_still_open(state: &State, corpse: u32) -> bool {
    matches!(state, State::Looting { corpse: c, .. } if *c == corpse)
}

/// `STR_TELEPORT_NEED_CONFIRM`: "teleport to <place> for <price> kinah?", asked by the teleport
/// towers of the Abyss (Teminon, Primum: 730073-730078, server AI `portal_request`) once their use
/// bar is over; they teleport only on a yes (2026-11-28: no bot ever got through one, 45 of 45
/// tries timed out as "did nothing").
const TELEPORT_CONFIRM_QUESTION: u32 = 160013;

/// Whether a teleport question from `sender_id` is the one we are waiting for: we are using that
/// tower as a teleporter hop.
fn teleport_wanted(state: &State, sender_id: u32) -> bool {
    matches!(state, State::Hopping { object_id, hop: Hop::Teleporter { .. }, .. } if *object_id == sender_id)
}

/// Stuck this soon after arriving: the server put us somewhere off the navmesh (2026-11-27: the
/// Asmodian exit of the Triniel arena, 320090000, is the arena's own start point in Pandaemonium,
/// (275.9, 295.7, 163.5); bots logging in there waited 5 min for `escape::TRAPPED_FOR`).
const LANDED_STUCK: Duration = Duration::from_secs(120);
/// Deaths in a solo instance on one quest within `SOLO_DEATHS_WITHIN` that hold the quest for
/// `SOLO_DEATHS_HOLD`.
const SOLO_DEATHS: usize = 2;
const SOLO_DEATHS_WITHIN: Duration = Duration::from_secs(30 * 60);
const SOLO_DEATHS_HOLD: Duration = Duration::from_secs(30 * 60);
/// The longest "keeps dying" hold: each one doubles the last (2026-11-28: 35 bots went back into
/// the Triniel arena every 30 min for 8.7 h, ~10 times each, none won).
const SOLO_DEATHS_HOLD_MAX: Duration = Duration::from_secs(4 * 3600);

/// Quests whose solo instance is a long fight all the way: every death in there counts, whatever we
/// were at (a door's key, a boss) and however long ago the last was, and the `SOLO_DEATHS`th at one
/// level holds the quest until we are stronger (`Brain::hold_until_level`). Kromede's Trial
/// (2026-12-24: 8 deaths in 16 entries, all at level 40, 7 of them before any boss).
const HOLD_UNTIL_LEVEL: [(u32, u32); 2] = [(18602, 300230000), (28602, 300230000)];

/// What a character's sessions share about a `HOLD_UNTIL_LEVEL` quest: the bot and its brain are
/// made anew at each login, and the way out of these instances may be a logout.
#[derive(Debug, Default, Clone, Copy)]
struct TooHard {
    /// Deaths in its instance since the last hold, and our level then.
    deaths: (usize, u8),
    /// Held at this level, and whether our gear was behind it (`Brain::hold_until_level`).
    held: Option<(u8, bool)>,
}

/// By character and quest.
static TOO_HARD: LazyLock<Mutex<HashMap<(u32, u32), TooHard>>> = LazyLock::new(Mutex::default);

/// One more death at `level` in the instance of a `HOLD_UNTIL_LEVEL` quest; `deaths`: how many and
/// at which level so far. Whether the quest is held now (the count starts again).
fn too_hard_for_now(deaths: &mut (usize, u8), level: u8) -> bool {
    if level > deaths.1 {
        *deaths = (0, level);
    }
    deaths.0 += 1;
    if deaths.0 < SOLO_DEATHS {
        return false;
    }
    deaths.0 = 0;
    true
}

/// The next "keeps dying" hold for a quest held `held.0` times so far, the last time at level
/// `held.1`: doubling from `SOLO_DEATHS_HOLD` up to `SOLO_DEATHS_HOLD_MAX`, from the start again
/// once we levelled since. Counts this hold in.
fn solo_deaths_hold(held: &mut (u32, u8), level: u8) -> Duration {
    if level > held.1 {
        held.0 = 0;
    }
    held.1 = level;
    let hold = SOLO_DEATHS_HOLD.saturating_mul(1 << held.0.min(8)).min(SOLO_DEATHS_HOLD_MAX);
    held.0 += 1;
    hold
}

/// Being at this says there is something to do in the instance we are in: on the way somewhere (a
/// goal that takes us elsewhere, `Goal::way_out`), not hunting, looting or wandering about.
fn has_business(state: &State) -> bool {
    matches!(state, State::Moving { goal, .. } | State::TakingOff { goal, .. } if goal.way_out())
}

/// Stranded since `since`: time to log out. Not in the middle of leaving another way.
fn gives_up_on_instance(since: Instant, state: &State, now: Instant) -> bool {
    now.duration_since(since) > STRANDED_RELOG && !matches!(state, State::Returning { .. } | State::Teleporting { .. } | State::Hopping { .. })
}

/// The quest we are on in a solo instance, and its vars as last seen in there. Once out, an
/// update whose counters went down says the try failed and started over (2947: the arena's timer
/// or our death sets var0 6 and var4, the kill count, back to 0). The instance's monsters killed
/// in that try don't come back, so the next try there can't make it (2026-11-28: back in within
/// 2 min, the same monsters' ids, 25 tries with no kill at all): stay out until it is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InstanceRun {
    map: u32,
    quest: u32,
    vars: u32,
}

/// Whether one of the quest's 6-bit vars (the top one included: 2947 counts its kills in var4,
/// bits 24-29) is lower in `now` than in `before`.
fn vars_went_back(before: u32, now: u32) -> bool {
    (0..5).any(|n| (now >> (6 * n) & 0x3f) < (before >> (6 * n) & 0x3f))
}
/// `STR_QUEST_ACQUIRE_ERROR_MAX_NORMAL` "You cannot receive any more quests" (the log is full).
const MSG_QUEST_LOG_FULL: u32 = 1300622;
/// A flight whose ends are this near to each other (metres) leads nowhere.
const ROUND_TRIP: f32 = 30.0;
/// No quest is given up before this long after the start: our gear, bag and finished quests must be known first.
const LOG_DROP_FIRST: Duration = Duration::from_secs(30);
/// Between two tries to start a quest with an item.
const ITEM_QUEST_EVERY: Duration = Duration::from_secs(20);
/// Between two quests given up for room in the log.
const LOG_DROP_EVERY: Duration = Duration::from_secs(5);
/// A quest given up for room isn't picked up again for this long.
const LOG_DROP_HOLD: Duration = Duration::from_secs(60 * 60);
const STUCK_RADIUS: f32 = 10.0;
/// Widest gap a stuck bot walks straight across (a normal jump clears `LeapLimits::gap`, 3.5 m).
const STUCK_GAP: f32 = 8.0;
const TARGET_TIMEOUT: Duration = Duration::from_secs(60);
const BLACKLIST_FOR: Duration = Duration::from_secs(120);
/// A quest kill target we gave up on is tried again after this long when it is the only one left
/// (e.g. quest-spawned assassins that hid mid-fight), up to `QUEST_TARGET_RETRIES` times.
const QUEST_TARGET_RETRY: Duration = Duration::from_secs(15);
const QUEST_TARGET_RETRIES: u8 = 3;
/// How close we walk up to a target after a cast at it was refused for no line of sight.
const SIGHT_CLOSE_IN: f32 = 2.0;
/// Whether a class fights from afar with most of its skills: Ranger, mages, Priest and Cleric, Engineer
/// and Gunner, Artist and Bard. The others have a long-range skill or two at most.
fn ranged_class(class_id: u32) -> bool {
    matches!(class_id, 5..=10 | 12 | 14..=16)
}

/// Flying speed of every class without wings that change it (`PlayerGameStats.getFlySpeed`).
const FLY_SPEED: f32 = 9.0;

/// So many skills in a row refused as too far: a monster that isn't at us is left.
const TOO_FAR_MOST: u32 = 8;

/// How long a melee class waits for a monster it has pulled out of its pack before it goes there.
const PULLED_COMES: Duration = Duration::from_secs(4);

/// What a bot attacks with. A melee class (not `from_afar`) opens with one long-range attack and its
/// follow-ups, then it is right up to the target (2026-12-26: Chanters stood off for 4 casts and
/// more, a third of their fights to the end). `stuck_here`: no way to get closer, or it comes to us.
fn attacks_for(from_afar: bool, stuck_here: bool, in_reach: bool, opened: bool) -> Attacks {
    match (from_afar || stuck_here, in_reach, opened) {
        (true, ..) => Attacks::Any,
        (_, false, true) => Attacks::FollowUps,
        _ => Attacks::NoFillers,
    }
}

/// Ranged classes fight from this much inside their longest attack's range.
const EDGE_MARGIN: f32 = 2.0;
/// How far a kill task looks for its targets in a solo instance: all of it.
const SOLO_INSTANCE_RADIUS: f32 = 1000.0;
/// Run time before a bot gives up waiting for the server to answer a revive.
const REVIVE_RETRY: Duration = Duration::from_secs(30);
/// Dead: wait this long for someone (a cleric) to resurrect us before reviving at the bind point.
const RES_WAIT: Duration = Duration::from_secs(30);
/// A resurrection we took that didn't bring us back within this long: go on waiting / revive.
const RES_ANSWER_WAIT: Duration = Duration::from_secs(10);
/// Minimum time between re-paths while chasing a moving target.
const REPATH_EVERY: Duration = Duration::from_secs(1);
/// Time without attacking or casting before the bot sheathes its weapon.
const SHEATHE_AFTER: Duration = Duration::from_secs(10);
/// How long a quest object stays "used" (its use bar runs; the server answers when it ends).
const USE_WAIT: Duration = Duration::from_secs(8);
/// Walking pace when leading an escorted NPC (it is lost if the player gets too far ahead).
const ESCORT_SPEED: f32 = 3.5;
/// Held (rooted, stunned, …), we look again this soon.
const HELD_WAIT: Duration = Duration::from_millis(300);
/// How long a jump keeps us in the air (s), for how far one gets us when slowed.
const JUMP_AIR: f32 = 0.6;
/// Flights are planned with no more than this much of a slow: it won't last that long.
const SLOWEST_PLAN: f32 = 0.2;
/// This near the escort's destination we are there (the server wants the follower within 20 m).
const ESCORT_END: f32 = 4.0;
/// Walks shorter than this never look for a flight transport.
const FLIGHT_MIN_WALK: f32 = 400.0;
/// A flight is taken when walk + flight (as meters at running speed) + this is under
/// `FLIGHT_GAIN` of the walk alone (dialog, take-off and landing time).
const FLIGHT_OVERHEAD: f32 = 60.0;
const FLIGHT_GAIN: f32 = 0.7;
/// In an instance with no quest to advance for this long: CM_INSTANCE_LEAVE …
const STRANDED_LEAVE: Duration = Duration::from_secs(30);
/// … then out by an exit we can walk to, or by Return (`Bot::leave_instance_step`), and if still
/// there after this long, log out until the server has destroyed the empty instance, then log in
/// at its exit.
const STRANDED_RELOG: Duration = Duration::from_secs(180);
/// The server destroys an empty instance `gameserver.instance.destroy_delay_seconds` (600 s)
/// after the last player left, checked once a minute (`EmptyInstanceCheckerTask`): gone 600-660 s
/// after we log out (620 s was too short for 538 on 2026-11-27).
const INSTANCE_DESTROY_WAIT: u64 = 675;
const STRANDED: &str = "stranded in an instance";
/// Relogging so the server puts a quest stuck outside its instance back a step
/// (`Brain::instance_hop_failed`).
const QUEST_RELOG: &str = "relogging to reset quest";
/// Flying (Daevas only: after the Ascension quest, 1006 / 2008): fly over what the navmesh can't
/// reach, staying inside fly areas (`TravelData::can_fly_at`). The server lands a player who
/// leaves the fly area or runs out of flight time, and refuses a take-off within 10 s of the last.
const ASCENSION_QUESTS: [u32; 2] = [1006, 2008];
const FLY_REUSE: Duration = Duration::from_secs(11);
/// A flight for an object (`Bot::fly_then`) that ends this close to it gets to it.
const FLY_THEN_REACH: f32 = 6.0;
/// Cruise heights above the higher end tried, highest first; the last two over rock and walls that
/// stand in the way of the others.
const CRUISE_HEIGHTS: [f32; 6] = [25.0, 15.0, 8.0, 4.0, 45.0, 70.0];
/// And round them: this far off to the side halfway, at these heights.
const DETOUR_SIDES: [f32; 4] = [25.0, -25.0, 50.0, -50.0];
const DETOUR_HEIGHTS: [f32; 2] = [25.0, 8.0];
/// Falls shorter than 10 m do no damage (`PlayerMoveController.MIN_FALL_DAMAGE_HEIGHT`): the
/// landing may be this far above the ground when the fly area ends higher up.
const SAFE_DROP: f32 = 8.0;
/// This near the ground below a player leading us up in the air we wait for them.
const UNDER_LEADER: f32 = 10.0;
const UNDER_LEADER_WAIT: Duration = Duration::from_secs(2);
/// Flight time kept in reserve (seconds).
const FP_MARGIN: f32 = 8.0;
/// Without SM_FLY_TIME yet: the server's base flight time (`gameserver.base.flytime`).
const BASE_FLY_TIME: u32 = 60;
/// Points a flight is planned from or to at most (`take_off_point`, `landing_point`).
const FLY_POINTS_TRIED: u32 = 12;
/// Flight time to have before flying up to a monster in the air: the way up, the fight and the
/// way down.
const AERIAL_FIGHT_FP: u32 = 45;
/// Flight time kept for fighting at a destination in the air (besides the way down from it).
const AERIAL_RESERVE_FP: f32 = 15.0;
const LANDING_RECHECK: f32 = 8.0;
/// Gliding (Daevas): highest drop and widest gap.
const GLIDE_LIMITS: (f32, f32) = (45.0, 16.0);
const GRAVITY: f32 = 9.8;

/// Walking: how often to look for monsters on the way, how far ahead along the path, and how
/// close to it an aggressive monster has to be to get pulled first.
const THREAT_CHECK_EVERY: Duration = Duration::from_millis(500);
const THREAT_LOOKAHEAD: [f32; 4] = [0.0, 5.0, 10.0, 15.0];
const THREAT_RADIUS: f32 = 10.0;
/// Aggressive monsters this close together are a pack; a detour around one may be this many
/// times as long as the direct path.
const PACK_RADIUS: f32 = 8.0;
/// Looked this far along the path for packs to walk around (`aggro`, re-planned while walking).
const PACK_LOOKAHEAD: [f32; 7] = [0.0, 5.0, 10.0, 15.0, 20.0, 25.0, 30.0];
/// Added to a monster's aggro range when keeping clear of it (the path wobbles, it walks about).
const REACH_MARGIN: f32 = 3.0;
const DETOUR_MAX: f32 = 1.6;
/// A goal the navmesh can't reach is walked to straight from a reachable point this close.
const LAST_STRETCH: f32 = 45.0;
/// Heights tried at each point around a stranded goal (`NavMap::snap` reaches 8 m up and down).
const STRETCH_DZ: [f32; 5] = [0.0, 8.0, -8.0, 16.0, -16.0];
/// A hit from a monster counts as "it is attacking us" for this long.
const ATTACKED_FRESH: Duration = Duration::from_secs(3);
/// The last attacker within this before we died killed us (`Bot::killers`), avoided for
/// `KILLER_AVOID`.
const KILLER_FRESH: Duration = Duration::from_secs(10);
const KILLER_AVOID: Duration = Duration::from_secs(10 * 60);
/// Hit this recently: a long cast is likely to be cancelled (`Context::hit_lately`).
const HIT_LATELY: Duration = Duration::from_secs(3);
/// A monster that hit us this recently is in a fight with us (an unanswered cast doesn't drop it).
const FIGHT_FRESH: Duration = Duration::from_secs(10);
/// Kills for a quest's kill task that change neither the quest nor the inventory before the
/// quest is shelved (the handler doesn't count them at this step).
const USELESS_KILLS: u32 = 8;
/// Spawn spots of quest monsters already checked are skipped for this long.
const SPOT_MEMORY: Duration = Duration::from_secs(300);
/// A flight transport that did nothing isn't tried again for this long.
/// The same ride towards about the same place (`RIDE_SAME` m) this often within `BAD_FLIGHT_FOR`: it got us
/// nowhere, and is left alone as long.
const RIDES_IN_VAIN: usize = 2;
const RIDE_SAME: f32 = 60.0;
const BAD_FLIGHT_FOR: Duration = Duration::from_secs(20 * 60);
/// `STR_GATHER_INCORRECT_SKILL`, `STR_GATHER_LEARN_SKILL`, `STR_GATHER_OUT_OF_SKILL_POINT`, and
/// `STR_MSG_CANT_GATHERING_B_ITEM_CHECK`: an item the node needs that we don't have (quest 28819, 2026-12-28).
const GATHER_REFUSALS: [u32; 4] = [1330066, 1330054, 1330001, 1400376];
/// `STR_MSG_NOT_ENOUGH_MONEY` (`TradeService.buyFromShop`; not the stigma one, 1300413).
const MSG_BUY_NOT_ENOUGH_KINAH: u32 = 1300759;

pub async fn run(
    args: Arc<Args>,
    index: u32,
    data: Option<Arc<GameData>>,
    nav: Option<Arc<NavRegistry>>,
    stats: Arc<Stats>,
    mut stop: watch::Receiver<bool>,
) {
    let identity = Identity::for_bot(&args.prefix, index, &args.password);
    // sessions in a row that ended within `QUICK_FAILURE` (548 failed to enter the world 226
    // times, every 40 s, 2026-11-22): the waits between them double
    let mut quick_failures = 0u32;
    loop {
        STATUS.connecting(index, &identity.account);
        let started = Instant::now();
        // each session runs in its own task so a panic only costs a reconnect
        let session_task = {
            let (args, identity, data, nav, stats, mut stop) =
                (args.clone(), identity.clone(), data.clone(), nav.clone(), stats.clone(), stop.clone());
            async move { session(&args, index, identity, data, nav, &stats, &mut stop).await }
        };
        let result = match tokio::spawn(tracing::Instrument::in_current_span(session_task)).await {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(account = %identity.account, "bot session panicked: {e}");
                Err(ClientError::Unexpected(format!("session panicked: {e}")))
            }
        };
        match &result {
            Ok(()) => {
                STATUS.stopped(index, &identity.account, None);
                return;
            }
            // (logged out on purpose, see `STRANDED`)
            Err(ClientError::Unexpected(m)) if m == STRANDED => {
                info!(account = %identity.account, wait_s = INSTANCE_DESTROY_WAIT, "logged out until the instance is gone")
            }
            Err(ClientError::Unexpected(m)) if m.starts_with(QUEST_RELOG) => info!(account = %identity.account, "logged out to relog"),
            Err(e) => warn!(account = %identity.account, "bot stopped: {e}"),
        }
        if *stop.borrow() || !args.reconnect {
            STATUS.stopped(index, &identity.account, result.err().map(|e| e.to_string()));
            return;
        }
        // the login server keeps a play key alive for a while after a dropped game connection
        let base = match &result {
            Err(ClientError::LoginFailed(m)) if m.contains("reason 7") => 60,
            Err(ClientError::Unexpected(m)) if m == STRANDED => INSTANCE_DESTROY_WAIT,
            _ => 10,
        };
        // (a logout on purpose is no failure)
        let planned = matches!(&result, Err(ClientError::Unexpected(m)) if m == STRANDED || m.starts_with(QUEST_RELOG));
        quick_failures = if planned {
            quick_failures
        } else if started.elapsed() < QUICK_FAILURE {
            quick_failures + 1
        } else {
            0
        };
        let wait = backoff(base, quick_failures);
        if wait > base {
            warn!(account = %identity.account, failures = quick_failures, wait_s = wait, "failing again and again: waiting longer");
        }
        STATUS.reconnecting(index, &identity.account, wait, result.err().map(|e| e.to_string()).unwrap_or_default());
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
            _ = stop.changed() => {
                STATUS.stopped(index, &identity.account, None);
                return;
            }
        }
    }
}

/// How often a bot in the world publishes its status (`status_view`).
const STATUS_EVERY: Duration = Duration::from_secs(1);

/// A session shorter than this that ends in an error counts towards the back-off.
const QUICK_FAILURE: Duration = Duration::from_secs(5 * 60);
/// The longest wait between reconnects.
const MAX_RECONNECT_WAIT: u64 = 600;

/// Seconds to wait before reconnecting after `quick_failures` short sessions in a row: `base`
/// for the first two, then doubling up to `MAX_RECONNECT_WAIT`.
fn backoff(base: u64, quick_failures: u32) -> u64 {
    if quick_failures <= 2 {
        return base;
    }
    base.saturating_mul(1u64 << (quick_failures - 2).min(16)).min(MAX_RECONNECT_WAIT.max(base))
}

/// Character name for bot `index`: "Bot" + the index in base 26 letters (names are [a-zA-Z]{2,16}).
fn character_name(index: u32, attempt: u32) -> String {
    let mut n = index;
    let mut letters = String::new();
    loop {
        letters.insert(0, (b'a' + (n % 26) as u8) as char);
        n /= 26;
        if n == 0 {
            break;
        }
    }
    let suffix: String = (0..attempt).map(|i| (b'a' + ((index + i * 7) % 26) as u8) as char).collect();
    format!("Bot{letters}{suffix}")
}

const ALL_CLASSES: [StartClass; 6] =
    [StartClass::Warrior, StartClass::Scout, StartClass::Mage, StartClass::Priest, StartClass::Engineer, StartClass::Artist];

/// Bot `index`'s place among the bots of its own race: with `--race mixed` the races alternate,
/// so every second index. Classes cycle over this, not over `index`, so each race gets all six
/// (cycling over `index` gave the even, Elyos indices only Warrior/Mage/Engineer).
fn race_slot(race: RaceChoice, index: u32) -> u32 {
    match race {
        RaceChoice::Mixed => index / 2,
        RaceChoice::Elyos | RaceChoice::Asmodian => index,
    }
}

/// Bot `index`'s place among the bots of its own race and starting class, for alternating the
/// advanced classes at Ascension.
fn class_slot(race: RaceChoice, class: ClassChoice, index: u32) -> u32 {
    let slot = race_slot(race, index);
    match class {
        ClassChoice::Mixed => slot / ALL_CLASSES.len() as u32,
        _ => slot,
    }
}

fn start_class(choice: ClassChoice, race: RaceChoice, index: u32) -> StartClass {
    match choice {
        ClassChoice::Warrior => StartClass::Warrior,
        ClassChoice::Scout => StartClass::Scout,
        ClassChoice::Mage => StartClass::Mage,
        ClassChoice::Priest => StartClass::Priest,
        ClassChoice::Engineer => StartClass::Engineer,
        ClassChoice::Artist => StartClass::Artist,
        ClassChoice::Mixed => ALL_CLASSES[race_slot(race, index) as usize % ALL_CLASSES.len()],
    }
}

async fn session(
    args: &Args,
    index: u32,
    identity: Identity,
    data: Option<Arc<GameData>>,
    nav: Option<Arc<NavRegistry>>,
    stats: &Stats,
    stop: &mut watch::Receiver<bool>,
) -> Result<(), ClientError> {
    let account = identity.account.clone();
    let mut s = match Session::connect(&args.login, identity, args.server).await {
        Ok(s) => s,
        Err(e) => {
            Stats::inc(&stats.login_failures);
            return Err(e);
        }
    };
    Stats::inc(&stats.logins);

    let character = match s.characters.iter().find(|c| c.deletion_time == 0).cloned() {
        Some(c) => c,
        None => {
            let race = match args.race {
                RaceChoice::Elyos => Race::Elyos,
                RaceChoice::Asmodian => Race::Asmodian,
                RaceChoice::Mixed if index % 2 == 0 => Race::Elyos,
                RaceChoice::Mixed => Race::Asmodian,
            };
            let mut created = None;
            for attempt in 0..4 {
                let name = character_name(index, attempt);
                let class = start_class(args.class, args.race, index);
                match s.create_character(&name, Gender::Male, race, class).await {
                    Ok(c) => {
                        info!(%account, name, ?class, "created character");
                        created = Some(c);
                        break;
                    }
                    Err(e) => warn!(%account, name, "character creation failed: {e}"),
                }
            }
            created.ok_or_else(|| ClientError::LoginFailed("could not create a character".into()))?
        }
    };

    let advanced_class = crate::quests::planned_advanced_class(&args.advanced_class, character.class_id, class_slot(args.race, args.class, index));
    // (the bot's span: from here on every line shows the name next to the index)
    tracing::Span::current().record("name", tracing::field::display(&character.name));
    crate::coord::COORD.note_bot_index(&character.name, index);
    info!(%account, name = %character.name, object_id = character.object_id, level = character.level, race = ?character.race, class = character.class_id, ascend_as = ?advanced_class, map = character.map_id, "character");
    let brain = match (&data, args.behavior) {
        (Some(d), Behavior::Quest) => {
            let mut brain = Brain::new(d.clone(), args.quests, character.race, character.class_id);
            brain.set_craft(args.craft.then(|| crafting::craft_of(index)));
            brain.set_ledger(crate::xp::LEDGER.clone());
            brain.set_no_ways(crate::quests::NO_WAYS.clone());
            Some(brain)
        }
        _ => None,
    };
    let skills = data.map(|d| SkillBook::new(d, character.race == Race::Asmodian, character.gender == 1, character.class_id));
    let (world_id, spawn) = s.enter_world(character.object_id, MAP_LOAD).await?;
    let in_world = InWorld::new(stats);
    let world = World::new(character.object_id, world_id, spawn);
    let first = args.bots.as_ref().and_then(|b| b.0.first().copied()).unwrap_or(args.first);
    let elite_now = args.elite_first && index == first;
    // (`--elite-first` needs a group: it recruits at once too)
    let recruit_now = (args.recruit_first || args.elite_first) && index == first;
    let bind_now = args.bind_first && index == first;
    let sell_now = args.sell_first && index == first;
    let broker_now = args.broker_first && index == first;
    let escape_now = args.escape_first && index == first;
    let siege_now = args.siege_first && index == first;
    let craft = args.craft.then(|| crafting::craft_of(index));
    let gathering = GatherPlan::new(args.gather, args.aethertap, craft, args.train_first && index == first);
    let crafting = CraftPlan::new(args.craft_first && index == first);
    let instance = InstancePlan::new(!args.no_instances, args.instance_first && index == first);
    let result = play(args, index, &mut s, world, skills, brain, nav, stats, stop, character.class_id, character.race, recruit_now, bind_now, sell_now, broker_now, escape_now, siege_now, elite_now, gathering, crafting, instance, character.name.clone(), advanced_class).await;
    drop(in_world);
    siege::session_over(character.object_id);
    match result {
        Ok(()) => {
            info!(%account, "logging out");
            s.quit(false).await
        }
        Err(ClientError::Unexpected(m)) if m == STRANDED => {
            info!(%account, wait_s = INSTANCE_DESTROY_WAIT, "nothing to do in this instance: logging out until it is destroyed");
            s.quit(false).await?;
            Err(ClientError::Unexpected(m))
        }
        // a relog on purpose: a proper logout, so the play key is gone at the next login, and no
        // disconnect (TODO 34.26)
        Err(ClientError::Unexpected(m)) if m.starts_with(QUEST_RELOG) => {
            info!(%account, "{m}: logging out");
            s.quit(false).await?;
            Err(ClientError::Unexpected(m))
        }
        Err(e) => {
            Stats::inc(&stats.disconnects);
            Err(e)
        }
    }
}

/// Counts the bot as in the world until dropped (also on panic).
struct InWorld<'a>(&'a Stats);

impl<'a> InWorld<'a> {
    fn new(stats: &'a Stats) -> Self {
        stats.in_world.fetch_add(1, Relaxed);
        Self(stats)
    }
}

impl Drop for InWorld<'_> {
    fn drop(&mut self) {
        self.0.in_world.fetch_sub(1, Relaxed);
    }
}

#[derive(Debug)]
enum Goal {
    Attack(u32),
    /// To where a monster has to be led, with it after us (`lure`).
    Lure(u32),
    Loot(u32),
    Wander,
    /// Talk to an NPC about a quest.
    Talk { object_id: u32, npc: u32, quest: u32 },
    /// Use a quest object.
    Use { object_id: u32, quest: u32 },
    /// Walk to a quest NPC's spawn spot or a quest zone (`npc`: the NPC that should be there).
    Reach { quest: u32, npc: Option<u32> },
    /// Walk to a teleporter or portal NPC and use it.
    Hop { object_id: u32, hop: Hop, quest: u32 },
    /// Gather from a gatherable (`quest` 0: for the gathering skill, see `gathering`).
    Gather { object_id: u32, quest: u32 },
    /// A master to buy a skill's next grade from (0: only its spawn spot).
    Train { object_id: u32 },
    /// The craft's tool (forge, loom, …) to craft `recipe` at.
    Craft { object_id: u32, quest: u32, recipe: u32 },
    /// Walk up to an NPC (at-distance quest event).
    Approach { quest: u32, npc: u32 },
    /// Fly through flying rings, then land.
    Rings { quest: u32 },
    /// Fly to a windstream's entry point, then enter it.
    WindEntry { quest: u32, id: u32 },
    /// Walk to a flight transport NPC, then take the flight (a shortcut on the way to a quest goal).
    Flight { quest: u32, flight: Flight },
    /// Walk to a merchant and buy a quest item.
    Buy { object_id: u32, quest: u32, item: u32, count: u64 },
    /// Walk to where a jump, drop or glide starts (on the way to a quest goal), then do it.
    Leap { leap: Leap, quest: Option<u32> },
    /// Walk to a lift (on the way to anything), then ride it.
    Lift { ride: Ride, quest: Option<u32> },
    /// Fly to a point the navmesh can't reach, then land.
    FlyTo { quest: u32 },
    /// Walk to where a flight to `to` (too far to fly from where we were) can start, then fly.
    TakeOff { quest: u32, to: Position },
    /// Keep up with the group leader.
    Follow,
    /// To where the party waits for a pull (`pulls`), or to a called pull.
    Rally,
    /// Walk to an obelisk and bind there (`object_id` 0: only its spawn spot is known).
    Bind { object_id: u32 },
    /// To a soul healer (0: only its spawn spot).
    SoulHeal { object_id: u32 },
    /// A merchant to sell to (0: only its spawn spot).
    Sell { object_id: u32 },
    /// A broker to visit (0: only its spawn spot).
    Broker { object_id: u32 },
    /// A warehouse keeper (0: only its spawn spot).
    Warehouse { object_id: u32 },
    /// To or into a fortress under siege (`on_foot`: no flying on the way).
    Siege { loc: u32, on_foot: bool },
    /// Running from a player (`pvp`): to guards, the group, or away.
    Flee { from: u32 },
    /// Out of the way of an area attack (`dodge`), to wait there `until` it has landed.
    Dodge { until: Instant },
}

/// What flying can do for a walk the navmesh can't make.
enum AirRoute {
    /// Take off and fly along these corners (up, across, down to the landing).
    Go(Vec<Position>),
    /// Enough flight time once regenerated (3 per 6 s on the ground): wait this long first.
    Wait(Duration),
}

impl Goal {
    /// Goals worth a jump, drop or glide when walking can't get there (`distance`: how far the
    /// goal is; a leader standing close on a bit of ground the navmesh doesn't join isn't worth it).
    /// Goals that end in a dialog with an NPC (in reach of it, not on its spot).
    fn talks_to_npc(&self) -> bool {
        matches!(
            self,
            Goal::Talk { .. }
                | Goal::Reach { npc: Some(_), .. }
                | Goal::Hop { .. }
                | Goal::Train { .. }
                | Goal::Flight { .. }
                | Goal::Buy { .. }
                | Goal::Bind { .. }
                | Goal::SoulHeal { .. }
                | Goal::Sell { .. }
                | Goal::Broker { .. }
                | Goal::Warehouse { .. }
        )
    }

    fn leaps(&self, distance: f32) -> bool {
        match self {
            Goal::Follow => distance > 15.0,
            _ => self.on_foot() && !matches!(self, Goal::Wander | Goal::Leap { .. } | Goal::Lift { .. }),
        }
    }

    /// Walking on the ground (not fighting, looting or flying), where monsters on the way matter.
    fn on_foot(&self) -> bool {
        // (running from a player: no stopping for monsters, no detours round packs)
        !matches!(self, Goal::Attack(_) | Goal::Lure(_) | Goal::Loot(_) | Goal::FlyTo { .. } | Goal::Rings { .. } | Goal::WindEntry { .. } | Goal::Flee { .. } | Goal::Dodge { .. })
    }

    /// The quest a walk is for, when flying may replace it (also teleporters/portals out of reach).
    fn fly_quest(&self) -> Option<u32> {
        match self {
            Goal::Hop { quest, .. } | Goal::FlyTo { quest } | Goal::TakeOff { quest, .. } | Goal::Rings { quest } | Goal::WindEntry { quest, .. } => Some(*quest),
            Goal::Leap { quest, .. } | Goal::Lift { quest, .. } => *quest,
            // (quest 0, like the way down after a flight)
            Goal::Siege { on_foot: false, .. } => Some(0),
            _ => self.detour_quest(),
        }
    }

    /// Walks that are given up when the way is too dangerous (`danger`): the quests', to the group.
    /// Errands ask beforehand, but for binding.
    fn waits_for_safety(&self) -> bool {
        self.detour_quest().is_some() || matches!(self, Goal::Follow | Goal::Rally | Goal::Hop { .. } | Goal::Flight { .. } | Goal::Buy { .. } | Goal::TakeOff { .. } | Goal::Bind { .. })
    }

    /// A walk to an NPC for an errand: with no path a flight may do, and the last bit straight.
    fn errand_npc(&self) -> bool {
        matches!(self, Goal::Sell { .. } | Goal::Broker { .. } | Goal::Warehouse { .. } | Goal::Train { .. } | Goal::Buy { .. } | Goal::Bind { .. } | Goal::SoulHeal { .. })
    }

    /// Goals that take us somewhere else: when none finds a path for long, we are trapped
    /// (`escape`). Not wandering, fights or loot: those fail on open maps too (cliffs).
    fn way_out(&self) -> bool {
        self.fly_quest().is_some()
            || matches!(self, Goal::Follow | Goal::Bind { .. } | Goal::Sell { .. } | Goal::Broker { .. } | Goal::Warehouse { .. } | Goal::Train { .. } | Goal::Buy { .. } | Goal::Flight { .. } | Goal::Siege { .. })
    }

    /// The quest a walk is for, when a flight transport may shorten it.
    fn detour_quest(&self) -> Option<u32> {
        match self {
            Goal::Talk { quest, .. } | Goal::Use { quest, .. } | Goal::Reach { quest, .. } | Goal::Gather { quest, .. } | Goal::Craft { quest, .. } | Goal::Approach { quest, .. } => Some(*quest),
            _ => None,
        }
    }
}

/// The object goal a flight to it keeps for its end (`Bot::fly_then`): a portal, a talk, a use.
fn then_goal(goal: &Goal) -> Option<Goal> {
    match *goal {
        Goal::Hop { object_id, hop, quest } => Some(Goal::Hop { object_id, hop, quest }),
        Goal::Talk { object_id, npc, quest } => Some(Goal::Talk { object_id, npc, quest }),
        Goal::Use { object_id, quest } => Some(Goal::Use { object_id, quest }),
        _ => None,
    }
}

/// When a fight last got anywhere: `TARGET_TIMEOUT` counts from here.
#[derive(Debug, Clone, Copy)]
struct FightClock {
    target: u32,
    since: Instant,
    /// The target's lowest HP so far.
    hp: u8,
}

/// The clock on arriving at `target` with `hp` percent left: it keeps running through
/// re-approaches (a target we can't get closer to, as one hovering overhead, would otherwise
/// never time out) and restarts when the target has lost HP or is another one.
fn fight_clock(clock: Option<FightClock>, target: u32, hp: u8, now: Instant) -> FightClock {
    match clock {
        Some(c) if c.target == target && hp >= c.hp => c,
        _ => FightClock { target, since: now, hp },
    }
}

/// One bot's turn (`Bot::step`) that takes this long is logged: too much of it and the others don't get theirs.
const SLOW_TURN: Duration = Duration::from_secs(1);

impl State {
    /// What we are at, in short, for the log.
    fn doing(&self) -> String {
        let all = match self {
            State::Moving { goal, .. } => format!("Moving {goal:?}"),
            _ => format!("{self:?}"),
        };
        all.chars().take(80).collect()
    }
}

#[derive(Debug)]
enum State {
    Idle { until: Instant },
    Moving { mover: Mover, goal: Goal },
    Attacking { target: u32, since: Instant, next_hit: Instant },
    Looting { corpse: u32, since: Instant },
    /// `res_taken`: when we accepted someone's resurrection (CM_REVIVE `SKILL`).
    Dead { since: Instant, revive_sent: Option<Instant>, res_taken: Option<Instant> },
    Talking(TalkRun),
    /// Waiting for a quest object's use bar; done early when the quest or the inventory changes.
    /// `starts`: an item that offers its quest (`item_quest_step`): done with the quest or the time only.
    Using { quest: u32, until: Instant, items: u64, starts: bool },
    /// On a flight transport (SM_EMOTION START_FLYTELEPORT): CM_MOVE_IN_AIR along the path every
    /// second, then the landing (CM_MOVE_IN_AIR at the end + CM_EMOTION LAND_FLYTELEPORT).
    Flying { id: u32, started: Instant, last_update: Instant, path: Option<FlyPath> },
    /// Using a teleporter or portal NPC.
    Hopping { object_id: u32, hop: Hop, quest: u32, since: Instant, asked: bool },
    /// Casting Return or Escape (`escape`) until the teleport comes, or `until`.
    Returning { skill: u16, until: Instant },
    /// Teleport animation playing (SM_TELEPORT_LOC); CM_TELEPORT_ANIMATION_DONE at `until`.
    Teleporting { until: Instant },
    /// Gathering (CM_GATHER) until SM_GATHER_UPDATE says done.
    Gathering { object_id: u32, quest: u32, since: Instant },
    /// In a windstream (see `step`).
    Windstream(WindstreamRun),
    /// Talking to an obelisk: answer its bind question, wait for SM_BIND_POINT_INFO.
    Binding { since: Instant },
    /// At a soul healer (`asked`: for the healing).
    SoulHealing { object_id: u32, asked: bool, since: Instant },
    /// In the air between pieces of navmesh: jumping, dropping or gliding (see `step_leap`).
    /// `total`: how long it takes at the speed we left the ground with.
    Leaping { leap: Leap, started: Instant, updates: u32, total: Duration },
    /// On a lift, `part` of the way, `secs` after setting out as last reported at `last` (`lift`).
    Lifting { ride: Ride, part: RidePart, secs: f32, last: Instant },
    /// CM_EMOTION FLY sent: fly along `corners` once the server confirms (own SM_EMOTION FLY).
    TakingOff { corners: Vec<Position>, goal: Goal, since: Instant },
    /// At a merchant: dialog → BUY (SM_TRADELIST) → CM_BUY_ITEM, until the item arrives.
    Shopping { object_id: u32, quest: u32, item: u32, count: u64, had: u64, stage: ShopStage, since: Instant },
    /// At a merchant selling loot (and buying potions), see `bags`.
    Selling { object_id: u32, stage: SellStage, since: Instant, free_before: usize, kinah_before: u64 },
    /// At a broker: settle, relist, list, buy, see `market`.
    Brokering { object_id: u32, stage: MarketStage, since: Instant },
    /// At a warehouse keeper, see `warehouse`.
    Storing { object_id: u32, stage: warehouse::StoreStage, since: Instant },
    /// Crafting (CM_CRAFT) until SM_CRAFT_UPDATE says made or failed, see `crafting`.
    Crafting { quest: u32, recipe: u32, since: Instant },
    /// At a master buying the next grade of `skill` (at level `before`), see `gathering`.
    Training { object_id: u32, skill: u16, before: u16, stage: TrainStage, since: Instant },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShopStage {
    /// CM_SHOW_DIALOG sent, waiting for the merchant's page.
    Dialog,
    /// BUY pressed, waiting for SM_TRADELIST.
    List,
    /// CM_BUY_ITEM sent, waiting for the item.
    Bought,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindStage {
    /// CM_WINDSTREAM ENTER sent.
    Entering,
    /// Riding: CM_MOVE_IN_AIR along the path.
    Riding,
    /// CM_WINDSTREAM LEAVE sent.
    Leaving,
}

/// A windstream ride (retail: ENTER → SM_WINDSTREAM → ENTERED, CM_MOVE_IN_AIR every second,
/// LEAVE → SM_WINDSTREAM → LEFT; `FUN_1042e890`, `FUN_100324c0`, `SM_WINDSTREAM_Handler`).
#[derive(Debug)]
struct WindstreamRun {
    quest: u32,
    id: u32,
    path: FlyPath,
    stage: WindStage,
    entry_ms: u32,
    exit_ms: u32,
    started: Instant,
    last_update: Instant,
    progress: u32,
}

struct Bot<'a> {
    /// Bot index (account `bot<index:04>`).
    index: u32,
    /// Character name.
    name: String,
    /// When we last published our status (`status_view`), and entered the world this session.
    status_at: Instant,
    entered_at: Instant,
    behavior: Behavior,
    world: World,
    home: Position,
    state: State,
    attack_no: u8,
    blacklist: HashMap<u32, Instant>,
    /// Monsters that killed us, and when: not picked as "on the way" fights for `KILLER_AVOID`
    /// (506 went back to the one that killed it three times, 2026-11-22).
    killers: HashMap<u32, Instant>,
    /// The tough monster we wait to pull with the party (`pulls`).
    pulls: pulls::PullPlan,
    /// Sitting down to rest (`rest`).
    rest: rest::RestPlan,
    /// Group loot rolls to answer (`rolls`).
    rolls: rolls::RollPlan,
    /// Quest kill targets taken off the blacklist early, and how often.
    quest_target_retries: HashMap<u32, u8>,
    /// Targets we walked up to after a cast was refused for no line of sight, and when
    /// (`close_in_for_sight`).
    sight_tries: HashMap<u32, (Instant, u8)>,
    /// A monster hitting us that we have no path to, fought from where we stand
    /// (`start_attacking` from the no-path branch): no walking up to it while it is in reach.
    holding_ground: Option<u32>,
    /// A melee class: the target we last used something on from afar, and since when. From there
    /// on it is right up to it (`attacks_at`).
    opened: Option<(u32, Instant)>,
    /// The target we fight from a pull point: it comes to us first (`PULLED_COMES`).
    pulled: Option<u32>,
    /// Area attacks to get out of (`dodge`).
    dodge: dodge::Dodge,
    /// Long buffs for others (`buffs`).
    buffs: buffs::BuffPlan,
    /// Which mantras are on (`mantras`).
    mantras: mantras::MantraPlan,
    /// Where and when to fight tough foes from (`stance`).
    stance: stance::Stance,
    /// Taunts and sheds sent lately (`hate`).
    hate_tries: Vec<hate::HateTry>,
    /// Quest targets seen alive in the solo instance we are in, by object id: map, where, and
    /// whether we went looking there already (`go_to_spawns` does before calling it cleared).
    seen_targets: HashMap<u32, (u32, Position, bool)>,
    /// SM_ATTACK_RESPONSE rejections per target.
    rejects: HashMap<u32, u32>,
    /// Skills in a row the server found too far from this target.
    too_far: (u32, u32),
    /// A target the server called invalid just now: dying of a blow under way, more often than not.
    dropped: Option<(u32, Instant)>,
    /// Gatherable templates the server told us we can't gather (no skill, or too low).
    cant_gather: std::collections::HashSet<u32>,
    /// Flight transports (NPC, location) that did nothing, and when (the server's price can be
    /// above the one in its data: `PricesService`).
    bad_flights: HashMap<(u32, u32), Instant>,
    /// Where the ride we walk to should take us, and the rides taken: (NPC, location, towards, when).
    ride_to: Option<Position>,
    /// The zone of a quest we are walking to (`Task::Visit`).
    visiting: Option<(u32, String)>,
    /// Quests whose way was too dangerous: how often at this level (`way_hold`).
    way_refusals: HashMap<u32, u32>,
    way_refusals_level: u32,
    rides: Vec<(u32, u32, Position, Instant)>,
    /// The monster we are leading somewhere (`lure`).
    lure: Option<lure::Lured>,
    /// When we last rode lifts (`lift`).
    lift_rides: Vec<Instant>,
    lift_errand: Option<lift::LiftErrand>,
    /// Leaps carried out (rounded ends, when): one needed again soon after didn't get us
    /// anywhere (`leap_refused`).
    leaps_done: Vec<([i32; 6], Instant)>,
    /// Heals per target since its HP last rose, and targets left alone for now
    /// (`heals_wasted`).
    heal_watch: HashMap<u32, group::HealWatch>,
    heal_skip: HashMap<u32, Instant>,
    /// The one we fight is feared, since when (`note_fear`).
    feared_since: Option<(u32, Instant)>,
    /// What each kind of special skill keeps in mind (`special`).
    toggles: toggles::TogglesPlan,
    rescue: rescue::RescuePlan,
    charge: charge::ChargePlan,
    servants: servants::ServantsPlan,
    getaway: getaway::GetawayPlan,
    stealth: stealth::StealthPlan,
    /// The fight going on, across re-approaches (`fight_clock`).
    fight: Option<FightClock>,
    /// Cutscene being "watched" and when to send CM_PLAY_MOVIE_END.
    movie: Option<(PlayMovie, Instant)>,
    /// A dialog page that came with a cutscene in the middle of a talk: handled once it ends.
    movie_page: Option<WorldEvent>,
    skills: Option<SkillBook>,
    /// Last skill refusal, handled on the next step.
    refusal: Option<Refusal>,
    attack_hit_ms: Option<u16>,
    /// Weapon drawn with CM_EMOTION ATTACKMODE; observers see the swings without it otherwise.
    weapon_drawn: bool,
    /// Last attack or cast, for sheathing the weapon after a fight.
    last_fight: Instant,
    /// Navmeshes; without them (or for a map without one) the bot walks in straight lines.
    nav: Option<Arc<NavRegistry>>,
    last_path: Instant,
    /// Quest planner (behavior `quest`).
    brain: Option<Brain>,
    /// What moving needs from the game data; unlike the brain (taken out while a quest task
    /// runs), always here.
    travel: Option<Travel>,
    quest_task: Option<Task>,
    /// The quest this turn's work is for, 0 outside quest work (`quest_task` stays while a siege, a
    /// job or the group has us): a death counts against it (`Brain::died_on`).
    working_on: u32,
    /// When to weigh our gear against the quests' rewards again (`sync_gear_quests`).
    next_gear_sync: Instant,
    /// Fight pace, experience per hour, time per quest.
    pace: pace::Pace,
    /// Quest objects used recently.
    used: HashMap<u32, Instant>,
    /// Spawn spots of quest monsters already checked.
    visited_spots: Vec<(Position, Instant)>,
    stats: &'a Stats,
    /// Since when the bot has been in an instance with no quest to advance, and whether
    /// CM_INSTANCE_LEAVE was sent.
    stranded: Option<(Instant, bool)>,
    /// No take-off before this (server reuse time, or after a refusal).
    fly_ready_at: Instant,
    /// Standing still until then for flight time to come back, before a flight a walk needs.
    fly_wait_until: Option<Instant>,
    /// What a flight is for when it flies to an object no walk reaches (a portal up in the air,
    /// 730061's Heiron gate 47 m up): that goal, and where it is. Taken at the flight's end.
    fly_then: Option<(Goal, Position)>,
    /// Our flying speed without slows, worked out at the last take-off.
    fly_base: Option<f32>,
    /// The chain of flights we are on (island hopping).
    air_plan: airways::AirPlan,
    /// Our turn to search for a way that is hard to find, and until when we stand idle for it.
    turn: search::Turn,
    turn_wait: Option<Instant>,
    /// Where we last took off (somewhere to fly down to when there is no ground below).
    took_off_at: Option<Position>,
    /// `landing_spot` for a position (recomputed after moving `LANDING_RECHECK` meters).
    landing_cache: std::cell::Cell<Option<(Position, Option<Position>)>>,
    last_threat_check: Instant,
    /// Group finder board, deaths, membership.
    group_plan: GroupPlan,
    /// Character class (for group applications).
    class_id: u8,
    race: Race,
    /// Deaths far from the bind point, and the obelisk to bind at.
    bind: BindPlan,
    /// Soul sickness after a revive.
    soul_heal: soul_heal::SoulHealPlan,
    /// Where we keep dying, and dangerous ways refused.
    dares: danger::Dares,
    /// Selling loot before the cube fills up.
    bags: BagPlan,
    warehouse: warehouse::WarehousePlan,
    /// The long-running errands, after the quests (`jobs`).
    jobs: jobs::JobQueue,
    /// Gear to buy with coins (`coins`).
    coins: coins::CoinPlan,
    /// The broker.
    market: MarketPlan,
    /// Potion and scroll cooldowns.
    consumables: ConsumablePlan,
    /// The enemy to select again once a heal on a group member is out.
    retarget: Option<u32>,
    /// The advanced class to pick at Ascension (`--advanced-class`).
    advanced_class: Option<&'static str>,
    /// The class last seen (to notice Ascension).
    class_seen: u8,
    class_logged: bool,
    /// Putting on better gear.
    gear: GearPlan,
    /// Stigma bundles opened, waiting for kinah to equip stigmas.
    stigma: StigmaPlan,
    /// Gathering skills and their masters (`--gather`, `--aethertap`).
    gathering: GatherPlan,
    /// Work orders (`--craft`).
    crafting: CraftPlan,
    /// Group instances: the door, the run, the way out (`--instances`).
    instance: InstancePlan,
    /// Doors asked to open, doors that wouldn't.
    doors: doors::DoorPlan,
    /// The visit of an instance we have a guide for (`aion_data::guide`).
    guided: guide::GuidePlan,
    /// In a group: the member we follow now (the quest driver, or a player leading); none when we
    /// drive or play alone.
    guide: Option<u32>,
    /// Kill task watch: quest, its status/vars and the inventory total when last changed, kills since.
    kill_watch: Option<(u32, (u8, u32), u64, u32)>,
    /// Paths not found in a row, and where the first of them started (`STUCK_AFTER`).
    no_paths: (u32, Position),
    /// A corpse we sent CM_START_LOOT OPEN for and no CLOSE yet (`close_left_loot`).
    loot_open: Option<u32>,
    /// Pack members a walk was planned again for (`PACK_LOOKAHEAD`): once per pack.
    replanned_for: HashSet<u32>,
    /// When we last came into the world or onto a map (login, teleport, revive): stuck right
    /// after that is a bad landing (`LANDED_STUCK`).
    arrived_at: Instant,
    /// Deaths in a solo instance per quest we were on, when (`SOLO_DEATHS`).
    solo_deaths: HashMap<u32, Vec<Instant>>,
    /// Set while the brain is taken out (`do_task`), told it afterwards: we are stuck (its
    /// `forget_unreachable`), the last spawn spot has no way to it (`UNREACHABLE`), or the teleporter
    /// at this place hasn't.
    forget_later: bool,
    no_way_there: bool,
    way_shut: Option<(u32, Position)>,
    /// The last walk of this task found no way at all (`no_way_at_all`): from where, and to where.
    no_way_at: Option<(Position, Position)>,
    /// The map the errand plans were made on.
    plans_map: u32,
    /// Alive again though `State::Dead`, since.
    alive_since: Option<Instant>,
    /// "Keeps dying" holds per quest so far, and our level at the last one (`SOLO_DEATHS_HOLD`
    /// doubles with each).
    solo_death_holds: HashMap<u32, (u32, u8)>,
    /// Our spirit, when we are a Spiritmaster (`summon`).
    summons: summon::SummonPlan,
    /// The quest we are on in a solo instance and its vars as last seen there (`InstanceRun`).
    instance_run: Option<InstanceRun>,
    /// No quest given up for room in the log before then (`log_room_step`).
    next_log_drop: Instant,
    /// No item used to start a quest before then (`item_quest_step`).
    next_item_quest: Instant,
    /// How long no way out has been found (`escape`).
    trap: escape::Trap,
    /// The fortress siege we take part in (`siege`).
    siege: siege::SiegePlan,
    kisk: kisk::KiskPlan,
    /// Teleporters and portals out of reach, on the way to another map.
    ways: ways::Ways,
    /// Where the last walk to a quest goal led (logged once per target).
    quest_walk: Option<Position>,
    /// Small talk (`--chat`).
    chat: Option<chat::ChatPlan>,
    /// Commands players whispered (`commands`), to carry out on the next step.
    commands: std::collections::VecDeque<(String, commands::Command)>,
    /// When we last answered one.
    command_answered: Option<Instant>,
    /// The server's `.noexp` we used for a player, until they are told what came of it.
    noexp_asked: Option<commands::NoExpAsked>,
    /// Fighting players or running from them (`--pvp`).
    pvp: pvp::PvpPlan,
}

async fn play(
    args: &Args,
    index: u32,
    s: &mut Session,
    world: World,
    skills: Option<SkillBook>,
    brain: Option<Brain>,
    nav: Option<Arc<NavRegistry>>,
    stats: &Stats,
    stop: &mut watch::Receiver<bool>,
    class_id: u32,
    race: Race,
    recruit_now: bool,
    bind_now: bool,
    sell_now: bool,
    broker_now: bool,
    escape_now: bool,
    siege_now: bool,
    elite_now: bool,
    gathering: GatherPlan,
    crafting: CraftPlan,
    instance: InstancePlan,
    name: String,
    advanced_class: Option<&'static str>,
) -> Result<(), ClientError> {
    let mut bot = Bot {
        index,
        name: name.clone(),
        status_at: Instant::now(),
        entered_at: Instant::now(),
        behavior: args.behavior,
        home: world.position,
        world,
        state: State::Idle { until: Instant::now() + Duration::from_secs(2) },
        attack_no: 0,
        blacklist: HashMap::new(),
        killers: HashMap::new(),
        rolls: rolls::RollPlan::new(args.player_loot),
        pulls: pulls::PullPlan::new(elite_now),
        rest: Default::default(),
        quest_target_retries: HashMap::new(),
        sight_tries: HashMap::new(),
        holding_ground: None,
        opened: None,
        pulled: None,
        dodge: Default::default(),
        buffs: Default::default(),
        mantras: Default::default(),
        stance: Default::default(),
        hate_tries: Vec::new(),
        seen_targets: HashMap::new(),
        cant_gather: Default::default(),
        bad_flights: HashMap::new(),
        ride_to: None,
        visiting: None,
        way_refusals: HashMap::new(),
        way_refusals_level: 0,
        rides: Vec::new(),
        lure: None,
        leaps_done: Vec::new(),
        lift_rides: Vec::new(),
        lift_errand: None,
        feared_since: None,
        toggles: Default::default(),
        rescue: Default::default(),
        charge: Default::default(),
        servants: Default::default(),
        getaway: Default::default(),
        stealth: Default::default(),
        heal_watch: HashMap::new(),
        heal_skip: HashMap::new(),
        fight: None,
        rejects: HashMap::new(),
        too_far: (0, 0),
        dropped: None,
        movie: None,
        movie_page: None,
        skills,
        refusal: None,
        attack_hit_ms: args.attack_hit_ms,
        weapon_drawn: false,
        last_fight: Instant::now(),
        nav,
        last_path: Instant::now(),
        travel: brain.as_ref().map(|b| b.travel()),
        brain,
        quest_task: None,
        working_on: 0,
        next_gear_sync: Instant::now(),
        pace: pace::Pace::default(),
        used: HashMap::new(),
        visited_spots: Vec::new(),
        stranded: None,
        kill_watch: None,
        no_paths: (0, Position::default()),
        loot_open: None,
        replanned_for: HashSet::new(),
        arrived_at: Instant::now(),
        solo_deaths: HashMap::new(),
        forget_later: false,
        no_way_there: false,
        way_shut: None,
        no_way_at: None,
        plans_map: 0,
        alive_since: None,
        solo_death_holds: HashMap::new(),
        summons: Default::default(),
        instance_run: None,
        next_log_drop: Instant::now() + LOG_DROP_FIRST,
        next_item_quest: Instant::now() + LOG_DROP_FIRST,
        trap: escape::Trap::new(escape_now),
        siege: siege::SiegePlan::new(siege_now),
        kisk: Default::default(),
        ways: ways::Ways::default(),
        quest_walk: None,
        fly_ready_at: Instant::now(),
        fly_wait_until: None,
        fly_then: None,
        fly_base: None,
        air_plan: airways::AirPlan::default(),
        turn: search::Turn::new(),
        turn_wait: None,
        took_off_at: None,
        landing_cache: std::cell::Cell::new(None),
        last_threat_check: Instant::now(),
        group_plan: GroupPlan::new(recruit_now, name.clone()),
        class_id: class_id as u8,
        race,
        bind: BindPlan::new(bind_now),
        soul_heal: Default::default(),
        dares: Default::default(),
        bags: BagPlan::new(sell_now),
        warehouse: Default::default(),
        jobs: jobs::JobQueue::default(),
        coins: coins::CoinPlan::new(),
        market: MarketPlan::new(broker_now, args.broker_price_factor, args.broker_relist_hours, args.broker_relist_percent.clamp(1, 100), name.clone()),
        consumables: ConsumablePlan::default(),
        retarget: None,
        advanced_class,
        class_seen: class_id as u8,
        class_logged: false,
        gear: GearPlan::default(),
        stigma: StigmaPlan::default(),
        gathering,
        crafting,
        instance,
        doors: doors::DoorPlan::default(),
        guided: Default::default(),
        guide: None,
        chat: args.chat.then(|| chat::ChatPlan::new(name.clone())),
        commands: std::collections::VecDeque::new(),
        command_answered: None,
        noexp_asked: None,
        pvp: pvp::PvpPlan::new(args.pvp, &name),
        stats,
    };
    for ((_, quest), known) in TOO_HARD.lock().unwrap().iter().filter(|((me, _), _)| *me == bot.world.me) {
        if let (Some(b), Some((level, weak))) = (bot.brain.as_mut(), known.held) {
            b.resume_level_hold(*quest, level, weak);
        }
    }
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            p = s.next_packet() => {
                let p = p?;
                Stats::inc(&stats.packets_in);
                match p.decode() {
                    Ok(packet) => {
                        bot.on_skill_packet(&packet);
                        bot.on_chat_packet(&packet);
                        bot.on_flight(&packet);
                        bot.on_trade_list(s, &packet)?;
                        bot.on_bag_packet(s, &packet)?;
                        bot.on_warehouse_packet(&packet);
                        bot.on_market_packet(s, &packet)?;
                        bot.on_stigma_packet(s, &packet)?;
                        if let ServerPacket::SystemMessage { msg_id, .. } = &packet {
                            bot.on_instance_message(s, *msg_id)?;
                            if *msg_id == rolls::MSG_WON_CUBE_FULL {
                                bot.on_won_cube_full();
                            }
                            bot.on_door_message(*msg_id);
                            bot.on_gear_message(*msg_id);
                            bot.on_shop_message(s, *msg_id)?;
                            bot.on_kisk_message(*msg_id);
                        }
                        bot.on_instance_info(&packet);
                        if let ServerPacket::Move { object_id, position, platform: Some(platform), .. } = &packet {
                            bot.platform_seen(*object_id, *position, platform);
                        }
                        let before = bot.world.position;
                        let ev = bot.world.apply(&packet);
                        // (a teleport or revive has its own event)
                        if !matches!(ev, Some(WorldEvent::Respawned)) {
                            bot.moved_by_server(s, before)?;
                        }
                        bot.on_glide_end(s, &packet)?;
                        if let Some(ev) = ev {
                            bot.on_event(s, ev)?;
                        }
                        bot.match_speed(s)?;
                    }
                    Err(e) => debug!(name = p.name(), "undecodable packet: {e}"),
                }
            }
            _ = tick.tick() => {
                if s.conn.ms_since_last_packet() > aion_client::game::SILENCE_TIMEOUT.as_millis() as u64 {
                    // retail: g_auto_disconnect after 300 s without any server packet
                    let _ = s.send(cm::disconnect());
                    return Err(ClientError::Timeout("server packets (300 s silence)"));
                }
                bot.timed_step(s).await?;
                if bot.status_at.elapsed() >= STATUS_EVERY {
                    bot.publish_status();
                }
                // (not while we are in there with someone we follow: a player's party, a driver)
                // (nor once out of the instance: the brain block that also clears it may not run
                // for minutes after the leave, a sale or a rest first, TODO 34.9)
                let out = bot.travel.as_ref().is_some_and(|t| !t.data.travel.is_instance(bot.world.world_id));
                // (nor on the way somewhere: an errand or the group took the turn before the brain
                // block was reached, 2026-12-24)
                if out || bot.with_guide_in_instance() || has_business(&bot.state) {
                    bot.not_stranded();
                }
                if bot.stranded.is_some_and(|(since, _)| gives_up_on_instance(since, &bot.state, Instant::now())) {
                    return Err(ClientError::Unexpected(STRANDED.into()));
                }
                if let Some(quest) = bot.brain.as_mut().and_then(|b| b.take_relog()) {
                    return Err(ClientError::Unexpected(format!("{QUEST_RELOG} {quest}")));
                }
            }
            _ = bot.turn.comes(), if bot.turn.waits() => {
                if bot.wants_turn() {
                    bot.timed_step(s).await?;
                }
            }
            _ = stop.changed() => return Ok(()),
        }
        bot.turn.over(matches!(bot.state, State::Idle { .. }));
    }
}

impl Bot<'_> {
    /// Something to do in this instance got under way: the clock to the logout (`STRANDED_RELOG`)
    /// is off until nothing is found again. For a step that takes the turn before the quests do
    /// (2026-12-24: 7 of 8 logouts hit a bot on its way to a door's key, `unlock_step`).
    pub(super) fn not_stranded(&mut self) {
        self.stranded = None;
    }

    fn my_level(&self) -> u8 {
        self.world.stats.level.clamp(1, 255) as u8
    }

    fn attack_range(&self) -> f32 {
        let r = self.world.stats.attack_range;
        if r > 0.5 {
            r
        } else {
            1.5
        }
    }

    /// Whether we are a melee class that has used its opener on `id`.
    fn opened_on(&self, id: u32) -> bool {
        self.opened.is_some_and(|(t, _)| t == id) && !ranged_class(self.class_now()) && !self.world.flying
    }

    /// Waiting for a monster pulled out of its pack to come to us.
    fn pulled_comes(&self, id: u32) -> bool {
        self.pulled == Some(id) && self.opened.is_some_and(|(t, at)| t == id && at.elapsed() < PULLED_COMES)
    }

    /// What we attack `id` with from `dist` away.
    fn attacks_at(&self, id: u32, dist: f32) -> Attacks {
        // (not in the fight itself: standing out of the way of an area attack, `dodge`)
        let aside = !matches!(self.state, State::Attacking { .. });
        let stuck_here = self.holding_ground == Some(id) || self.world.flying || aside;
        let in_reach = dist <= self.attack_range() + 1.0;
        // (one coming to us: whatever is ready, but nothing slow)
        let opened = self.opened_on(id) && !self.pulled_comes(id);
        attacks_for(ranged_class(self.class_now()), stuck_here && !in_reach, in_reach, opened)
    }

    /// Distance the bot fights from: just inside its best ranged skill, else melee.
    fn engage_range(&self) -> f32 {
        let melee = self.attack_range() * 0.7;
        match self.skills.as_ref().and_then(|b| b.preferred_range()) {
            // at the edge of it, to get away from area attacks (15 m at most until 2026-12-25: inside
            // the 17 m ones of the fortress bosses)
            Some(r) if self.world.stats.mp >= 20 && ranged_class(self.class_now()) => (r - EDGE_MARGIN).max(melee),
            // (a melee class with a long pull, like Aether Leash: that first, then right up to it)
            Some(r) if self.world.stats.mp >= 20 => (r - 3.0).min(15.0).max(melee),
            _ => melee,
        }
    }

    /// Own flight teleport start: retail flies the path and reports the landing (CM_EMOTION 7);
    /// the server checks the time and the landing spot (paths in `flypath_template.xml`).
    fn on_flight(&mut self, packet: &ServerPacket) {
        if let ServerPacket::Emotion { sender, emotion: aion_proto::game::sm::emotion::CHANGE_SPEED, state, speed, .. } = packet {
            if *sender == self.world.me {
                debug!(speed, state, flying = self.world.flying, "speed changed");
            }
        }
        let ServerPacket::Emotion { sender, emotion: aion_proto::game::sm::emotion::START_FLYTELEPORT, target: Some(path), .. } = packet else {
            return;
        };
        if *sender != self.world.me {
            self.leader_took_flight(*sender, *path);
            return;
        }
        self.took_flight(*path);
        let template = self.travel.as_ref().and_then(|t| t.data.travel.flypath(*path).cloned());
        info!(id = path, secs = template.as_ref().map(|t| t.seconds), "flight transport");
        // a sightseeing flight that ends where it began moves nothing on by itself, and the talk that started it
        // never ends as one that led nowhere (2026-12-26: 1393, 7,223 flights of 40 s): its zone is for walking to
        let round = template.as_ref().is_some_and(|t| t.start.map_id == t.end.map_id && (t.start.x - t.end.x).hypot(t.start.y - t.end.y) < ROUND_TRIP);
        let talk = match &self.state {
            State::Talking(run) => Some((run.quest, run.npc, run.progressed)),
            _ => None,
        };
        if let (true, Some((quest, npc, false)), Some(b)) = (round, talk, self.brain.as_mut()) {
            debug!(quest, npc, "a round trip: not again for this step");
            b.npc_useless(&self.world, quest, npc);
        }
        let now = Instant::now();
        self.state = State::Flying { id: *path, started: now, last_update: now, path: template };
    }

    /// SM_TRADELIST while shopping: buy what the quest needs.
    fn on_trade_list(&mut self, s: &Session, packet: &ServerPacket) -> Result<(), ClientError> {
        if !matches!(packet, ServerPacket::Other { index: aion_proto::game::opcodes::sm::TRADELIST }) {
            return Ok(());
        }
        if let State::Shopping { object_id, item, count, stage, since, .. } = &mut self.state {
            if *stage == ShopStage::List {
                debug!(item = *item, count = *count, "buying");
                s.send(cm::buy_item(*object_id, &[(*item, *count)]))?;
                *stage = ShopStage::Bought;
                *since = Instant::now();
            }
        }
        Ok(())
    }

    /// The merchant refused a quest purchase (`TradeService.buyFromShop`): not enough kinah, or
    /// no free cube slot. Asking again changes nothing, so the quest waits (shelved) while the
    /// bag errand makes room or loot brings kinah.
    fn on_shop_message(&mut self, s: &Session, msg_id: u32) -> Result<(), ClientError> {
        if msg_id == bags::MSG_FULL_INVENTORY {
            self.on_cube_full();
        }
        let State::Shopping { object_id, quest, item, stage: ShopStage::Bought, .. } = self.state else { return Ok(()) };
        let why = match msg_id {
            MSG_BUY_NOT_ENOUGH_KINAH => "not enough kinah",
            bags::MSG_FULL_INVENTORY => "cube full",
            _ => return Ok(()),
        };
        warn!(quest, item, kinah = self.world.item_count(bags::KINAH), why, "merchant refused the purchase");
        if !self.kisk_bought(item, false) {
            if let Some(b) = self.brain.as_mut() {
                b.shelve(quest, why);
            }
        }
        s.send(cm::close_dialog(object_id))?;
        self.state = State::Idle { until: Instant::now() + Duration::from_millis(700) };
        Ok(())
    }

    fn on_skill_packet(&mut self, packet: &ServerPacket) {
        let me = self.world.me;
        // pulled or knocked away: the walk under way started somewhere else
        let moved = match packet {
            ServerPacket::ForcedMove { target, .. } => *target == me,
            ServerPacket::CastSpellResult { effector, dash, .. } => *effector == me && dash.is_some(),
            _ => false,
        };
        if moved && matches!(self.state, State::Moving { goal: Goal::Attack(_) | Goal::Dodge { .. } | Goal::Siege { .. }, .. }) {
            self.state = State::Idle { until: Instant::now() };
        }
        let Some(book) = self.skills.as_mut() else { return };
        // a hit ends a hold on a monster
        match packet {
            ServerPacket::Attack { attacker, target, .. } => book.on_hit(*attacker, *target),
            ServerPacket::CastSpellResult { effector, target: Some(target), .. } => book.on_hit(*effector, *target),
            _ => {}
        }
        match packet {
            ServerPacket::SkillList { skills } => book.learn(skills),
            // (how long a charge takes at our speed)
            ServerPacket::CastSpell { effector, skill_id, cast_ms, .. } if *effector == me => book.on_charge_start(*skill_id, *cast_ms),
            ServerPacket::CastSpellResult { effector, skill_id, cooldown, chain_success, target, .. } if *effector == me => {
                if self.retarget.is_some() {
                    debug!(skill = skill_id, ?target, "heal or hold landed");
                }
                Stats::inc(&self.stats.skill_hits);
                self.too_far = (0, 0);
                book.on_result(*skill_id, *cooldown, *chain_success);
            }
            ServerPacket::SkillCancel { effector, skill_id } if *effector == me => {
                book.on_cancel(*skill_id);
                self.heal_broken_off();
            }
            ServerPacket::RideRobot { object_id, robot_id } if *object_id == me => {
                info!(robot = robot_id, "mech: {}", if *robot_id != 0 { "in" } else { "out" });
                book.set_riding(*robot_id != 0);
            }
            ServerPacket::SkillRemove { skill_id, .. } => {
                debug!(skill = skill_id, "skill removed");
                book.forget(*skill_id);
            }
            // a hit on us we dodged/parried/blocked/resisted opens up the counter skills
            ServerPacket::Attack { target, counter, .. } if *target == me => {
                let c = match *counter {
                    counter_flag::DODGE => Some(Counter::Dodge),
                    counter_flag::PARRY => Some(Counter::Parry),
                    counter_flag::BLOCK => Some(Counter::Block),
                    counter_flag::RESIST => Some(Counter::Resist),
                    _ => None,
                };
                if let Some(c) = c {
                    tracing::trace!(?c, "counter chance");
                    book.on_counter(c);
                }
            }
            ServerPacket::SkillCooldown { cooldowns } => book.on_cooldowns(cooldowns),
            // ids: `SM_SYSTEM_MESSAGE` factories in the server (e.g. skill refusals right after a cast)
            ServerPacket::SystemMessage { msg_id, .. } => {
                debug!(msg_id, "system message");
                // the server won't let us gather this kind of plant or ore: not worth standing there
                if GATHER_REFUSALS.contains(msg_id) {
                    if let State::Gathering { object_id, .. } = self.state {
                        if let Some((template, _)) = self.world.gatherables.get(&object_id) {
                            debug!(template = *template, msg_id, "can't gather this kind");
                            self.cant_gather.insert(*template);
                        }
                        self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
                    }
                }
                // (the cube filled up on the way to the node: selling comes first; too far or
                // something in the way: the node stays in `used` for a while)
                if (*msg_id == gathering::MSG_GATHER_CUBE_FULL || gathering::GATHER_MISSES.contains(msg_id)) && matches!(self.state, State::Gathering { .. }) {
                    debug!(msg_id, "gathering refused from here");
                    self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
                }
                if *msg_id == MSG_QUEST_LOG_FULL {
                    if let Some(b) = self.brain.as_mut() {
                        b.log_full();
                    }
                }
                if let Some(reason) = book.on_system_message(*msg_id) {
                    self.refusal = Some(reason);
                }
            }
            _ => {}
        }
    }

    /// Picks and sends a skill for the current situation. Returns true if one was cast.
    fn try_skill(&mut self, s: &Session, target: Option<(u32, f32)>) -> Result<bool, ClientError> {
        // (a feared one we leave alone: only what is for us)
        let target = target.filter(|(id, _)| !self.waits_out_fear(*id, &self.world.position));
        let crowd = target.and_then(|(id, _)| self.crowd_at(id));
        // a fight on: a target engaged, or something hitting us or turned on us
        let in_fight = target.is_some()
            || matches!(self.state, State::Attacking { .. })
            || self.world.attacked_by.is_some_and(|(_, t)| t.elapsed() < FIGHT_FRESH)
            || self.world.targeting_me(Duration::from_secs(10)).next().is_some();
        // the other monsters on us, to hold (not players, nor what the group is fighting)
        let others: Vec<Other> = self
            .world
            .targeting_me(aggro::TARGETED_FRESH)
            .filter(|n| !n.dead && !n.info.player && target.is_none_or(|(id, _)| id != n.info.object_id))
            .filter(|n| !self.blacklisted(n.info.object_id) && !self.member_fights(n.info.object_id))
            .map(|n| Other { id: n.info.object_id, distance: n.position.distance(&self.world.position), hp_percent: n.hp_percent as u32 })
            .collect();
        let now = Instant::now();
        let effects = &self.world.effects;
        let on_me: Vec<u16> = effects.iter().map(|e| e.skill).collect();
        let foe = target.and_then(|(id, _)| self.world.npcs.get(&id));
        let on_target: Vec<u16> = foe.map(|n| n.effects.iter().map(|e| e.skill).collect()).unwrap_or_default();
        let foes = self.foes_in_fight(target.map(|(id, _)| id));
        let toggles: Vec<u16> = self.world.toggles.iter().copied().collect();
        let hate = target.map_or(Hate::Any, |(id, _)| self.hate_for(id));
        let (take, shed) = (self.to_take(target.map(|(id, _)| id)), self.to_shed());
        let buff_left = |skill: u16| effects.iter().find(|e| e.skill == skill && !e.is_debuff()).map(|e| e.left(now).unwrap_or(Duration::MAX));
        let ctx = Context {
            hp_percent: self.world.hp_percent(),
            mp: self.world.stats.mp,
            dp: self.world.dp,
            target_distance: target.map(|(_, d)| d),
            target_max_distance: target.and_then(|(id, _)| self.world.npcs.get(&id)).map(|n| n.max_distance(&self.world.position)),
            attack_range: self.attack_range(),
            inventory: &self.world.inventory,
            in_fight,
            resting: target.is_none() && self.resting_for_ourselves() && self.wants_rest(),
            summon_hp: self.world.summon.map(|s| s.hp_percent()),
            buff_left: &buff_left,
            others: &others,
            hit_lately: self.world.attacked_by.is_some_and(|(_, t)| t.elapsed() < HIT_LATELY),
            abnormals: self.world.abnormals,
            target_abnormals: target.and_then(|(id, _)| self.world.npcs.get(&id)).map_or(0, |n| n.abnormals as u64),
            on_me: &on_me,
            hate,
            take: &take,
            shed: &shed,
            enemy_player: self.enemy_player_near(),
            attacks: target.map_or(Attacks::Any, |(id, dist)| self.attacks_at(id, dist)),
            party: self.party_near(),
            tough: self.tough_fight(target.map(|(id, _)| id)),
            rage: self.wants_rage(),
            keep_for_heals: self.keeps_mp_for_heals(),
            crowd: crowd.as_ref(),
            scene: Scene {
                mp_percent: self.mp_percent(),
                max_hp: self.world.stats.max_hp,
                target_hp: foe.map_or(100, |n| n.hp_percent as u32),
                target_effects: &on_target,
                pvp: foe.is_some_and(|n| n.info.is_enemy_player()),
                flying: self.world.flying,
                flight_percent: if self.world.max_fp == 0 { 100 } else { self.world.fp * 100 / self.world.max_fp },
                in_party: self.in_party(),
                level: self.my_level(),
                foes: &foes,
                since_fight: Some(self.last_fight.elapsed().min(self.world.attacked_by.map_or(Duration::MAX, |(_, t)| t.elapsed()))),
                toggles: &toggles,
            },
        };
        let reach = self.attack_range() + 1.0;
        let urgent = self.urgent_special(&ctx, target);
        let choice = urgent.or_else(|| self.skills.as_ref().and_then(|b| b.choose_with(&ctx, |follow_up| self.special_choice(&ctx, target, follow_up))));
        let Some(mut choice) = choice else { return Ok(false) };
        // (a taunt or shed names its monster, which may be the one we fight)
        if target.is_some_and(|(id, _)| choice.target == SkillTarget::Other(id)) {
            choice.target = SkillTarget::Enemy;
        }
        let me = self.world.me;
        let target_id = match choice.target {
            SkillTarget::Me => self.world.me,
            SkillTarget::Enemy => target.map(|(id, _)| id).unwrap_or(self.world.me),
            SkillTarget::Friend => self.world.me,
            SkillTarget::Pet => self.world.summon.map_or(self.world.me, |s| s.object_id),
            SkillTarget::Other(id) | SkillTarget::Player(id) => id,
            SkillTarget::Place(_) => self.world.me,
        };
        // (a fear or an area skill: how many not in the fight it may bring, and why the fear goes out)
        let template = self.skills.as_ref().and_then(|b| b.known().chain(b.special()).find(|t| t.id == choice.skill_id));
        let kind = template.and_then(aion_client::combat::kind);
        let (unpulled, why) = crowd.as_ref().zip(template).map_or((None, None), |(c, t)| match &t.shape {
            _ if t.fears && c.player => (Some(c.in_its_way()), Some("a player")),
            shape if t.fears && c.overwhelmed(ctx.hp_percent) => (Some(shape.as_ref().map_or(c.in_its_way(), |s| c.in_area(s))), Some("overwhelmed")),
            _ if t.fears => (Some(c.in_its_way()), Some("nobody in its way")),
            Some(s) => (Some(c.in_area(s)), None),
            None => (None, None),
        });
        let changes_hate = template.filter(|t| t.taunt || t.shed).map(|t| (t.taunt, t.shape.map_or(0.0, |s| s.radius)));
        let on_us = why.and(crowd.as_ref()).map(|c| c.on_us.len() + usize::from(c.target_on_us));
        debug!(skill = choice.skill_id, name = choice.name, hit = choice.hit_time_ms, cast = choice.cast_ms, ?choice.target, distance = target.map(|(_, d)| d), mp = self.world.stats.mp, dp = self.world.dp, unpulled, why, on_us, ?kind, "cast");
        self.stand_up(s)?;
        // the server casts at the selected target; `retarget` selects the enemy again afterwards
        if let SkillTarget::Other(id) = choice.target {
            if changes_hate.is_none() {
                debug!(id, skill = choice.name, "holding another monster");
            }
            s.send(cm::target_select(id, false))?;
            self.world.target = Some(id);
            self.retarget = target.map(|(t, _)| t);
        }
        if let SkillTarget::Player(id) = choice.target {
            s.send(cm::target_select(id, false))?;
            self.world.target = Some(id);
            self.retarget = target.map(|(t, _)| t);
        }
        // a blessing for us goes to whoever is selected, if they are friendly: us then
        if choice.target == SkillTarget::Me && self.world.target.is_some_and(|t| t != me && self.world.npcs.get(&t).is_none_or(|n| !n.info.is_attackable() && !n.info.is_enemy_player())) {
            s.send(cm::target_select(me, false))?;
            self.world.target = Some(me);
            self.retarget = target.map(|(t, _)| t);
        }
        if kind == Some(aion_client::combat::Kind::Leap) {
            self.turn_to_leap(s)?;
        }
        s.send(match choice.target {
            SkillTarget::Place(at) => cm::cast_spell_at(choice.skill_id, choice.level, &at, choice.hit_time_ms),
            _ => cm::cast_spell(choice.skill_id, choice.level, target_id, choice.hit_time_ms),
        })?;
        if let Some(book) = self.skills.as_mut() {
            book.on_sent(&choice);
        }
        if let Some(kind) = kind {
            self.special_sent(kind, &choice, target);
        }
        if let Some((taunt, radius)) = changes_hate {
            // (one around us: all it was for)
            let foes = if taunt { &take } else { &shed };
            let hit = foes.iter().filter(|f| f.id == target_id || f.distance <= radius);
            for f in hit {
                self.note_hate_try(&choice, f.id, taunt);
            }
        }
        if matches!(choice.target, SkillTarget::Enemy | SkillTarget::Other(_)) {
            self.last_fight = Instant::now();
        }
        if let Some((id, _)) = target.filter(|(id, dist)| choice.target == SkillTarget::Enemy && *dist > reach && self.opened.is_none_or(|(t, _)| t != *id)) {
            self.opened = Some((id, Instant::now()));
        }
        Stats::inc(&self.stats.casts);
        Ok(true)
    }

    /// What talking to `npc` about `quest` needs: its buttons and reward count from the game data,
    /// our quest var and items, the reward that suits our gear, and (Ascension) the other classes'
    /// buttons to avoid.
    fn quest_talk(&self, quest: u32, npc: u32) -> QuestTalk {
        let Some(b) = self.brain.as_ref() else { return QuestTalk::default() };
        let mut t = QuestTalk {
            reward_choices: b.reward_choices(quest),
            buttons: b.buttons(quest, npc),
            var: self.world.quest(quest).map(|q| q.var(0)).unwrap_or(0),
            vars: self.world.quest(quest).map(|q| q.vars).unwrap_or(0),
            has_items: b.collect_done(&self.world, quest),
            reward_index: self.best_reward(quest),
            avoid: Vec::new(),
            actions: b.npc_actions(quest, npc),
            item_buttons: Vec::new(),
            last_step: false,
        };
        // buttons that hand over one of the items to bring
        let mut brings: Vec<u16> = Vec::new();
        if let Some(q) = b.data().quests.get(quest) {
            for (_, action, item, vars) in q.script.item_buttons.iter().filter(|(n, ..)| *n == npc) {
                let now = vars.is_empty() || vars.iter().any(|&step| at_step(t.vars, step));
                if !now || self.world.item_count(*item) > 0 {
                    continue;
                }
                if !t.item_buttons.contains(action) {
                    t.item_buttons.push(*action);
                }
                if q.collect.iter().any(|(i, _)| i == item) {
                    brings.push(*action);
                }
            }
            t.last_step = q.script.kind == "report_to_many" && q.script.max_step.is_some_and(|last| t.var >= last);
        }
        // the step's items still to loot: its buttons are for after (24014 at 5 takes SETPRO3
        // without them, into a step nothing handles), but for one that hands such an item over
        // (14052's SETPRO3)
        if b.step_items_missing(&self.world, quest) {
            let var = t.var;
            t.avoid.extend(t.buttons.iter().filter(|(a, v)| (cm::dialog_action::SETPRO1..=cm::dialog_action::SETPRO1 + 255).contains(a) && !brings.contains(a) && v.iter().any(|&step| at_step(t.vars, step))).map(|(a, _)| *a));
            debug!(quest, var, avoid = ?t.avoid, "items of this step still to loot");
        }
        if let Some(target) = self.advanced_class {
            let classes = b.class_buttons(quest);
            if let Some(&(mine, _)) = classes.iter().find(|(_, c)| c == target) {
                t.avoid = classes.iter().map(|(a, _)| *a).filter(|a| *a != mine).collect();
                debug!(quest, class = target, button = mine, "class choice");
            }
        }
        if t.reward_index > 0 {
            debug!(quest, index = t.reward_index, "reward chosen for our gear");
        }
        t
    }

    /// Draws the weapon (CM_EMOTION ATTACKMODE) unless it is out already. Skipped while a skill
    /// is in progress: the server cancels the current skill on any of these emotions.
    fn draw_weapon(&mut self, s: &Session, moving: bool) -> Result<(), ClientError> {
        if self.weapon_drawn || self.skills.as_ref().is_some_and(|b| b.busy()) {
            return Ok(());
        }
        let t = if moving { emotion_type::ATTACKMODE_IN_MOVE } else { emotion_type::ATTACKMODE_IN_STANDING };
        s.send(cm::emotion(t))?;
        self.weapon_drawn = true;
        self.last_fight = Instant::now();
        Ok(())
    }

    /// Puts the weapon away once the bot has not fought for a while.
    fn maybe_sheathe(&mut self, s: &Session, moving: bool) -> Result<(), ClientError> {
        if self.last_fight.elapsed() < SHEATHE_AFTER {
            return Ok(());
        }
        self.sheathe(s, moving)
    }

    /// Puts the weapon away if it is out (and no skill is in progress).
    fn sheathe(&mut self, s: &Session, moving: bool) -> Result<(), ClientError> {
        if !self.weapon_drawn || self.skills.as_ref().is_some_and(|b| b.busy()) {
            return Ok(());
        }
        let t = if moving { emotion_type::NEUTRALMODE_IN_MOVE } else { emotion_type::NEUTRALMODE_IN_STANDING };
        s.send(cm::emotion(t))?;
        self.weapon_drawn = false;
        Ok(())
    }

    /// Turns in place to face `target` (CM_MOVE STOP with the new heading), as the retail client
    /// does before swinging.
    fn face(&mut self, s: &Session, target: &Position) -> Result<(), ClientError> {
        let heading = self.world.position.heading_towards(target);
        // (held, we can't turn either; nor in the middle of a leap, which that would undo)
        if heading != self.world.position.heading && !self.world.held() && !self.getaway.leaping(&self.world.position) {
            self.world.position.heading = heading;
            s.send(cm::move_packet(&self.world.position, move_type::STOP, None))?;
        }
        Ok(())
    }

    fn blacklisted(&self, id: u32) -> bool {
        self.blacklist.get(&id).is_some_and(|t| t.elapsed() < BLACKLIST_FOR)
    }

    /// Whether `id` is fighting us: it hit us lately, or turned on us (SM_LOOKATOBJECT).
    fn fighting_us(&self, id: u32) -> bool {
        self.world.attacked_by.is_some_and(|(a, t)| a == id && t.elapsed() < FIGHT_FRESH)
            || self.world.targeting_me(aggro::TARGETED_FRESH).any(|n| n.info.object_id == id)
    }

    /// How far we hit from: our ranged skills (with the mana for them), else melee.
    fn reach(&self) -> f32 {
        let ranged = self.skills.as_ref().and_then(|b| b.preferred_range()).filter(|_| self.world.stats.mp >= 20).unwrap_or(0.0);
        ranged.max(self.attack_range())
    }

    /// Whether hunting `n` where it stands would be deadly (`danger::FightRisk`); not one at us already.
    fn too_risky(&self, risk: &Option<danger::FightRisk>, n: &aion_client::world::Npc) -> bool {
        risk.as_ref().is_some_and(|r| r.deadly(&n.position)) && !self.fighting_us(n.info.object_id)
    }

    /// `fight_risk` for a quest's monsters, when some of them spawn here where it isn't too much: we go for
    /// those. Else there is no choice (17 of Morheim's 63 kill quests).
    fn risk_to_avoid(&self, brain: &Brain, npcs: &[u32]) -> Option<danger::FightRisk> {
        let map = self.world.world_id;
        self.fight_risk().filter(|r| npcs.iter().flat_map(|n| brain.data().quests.spots(*n, map)).any(|s| !r.too_much(&Position { x: s.x, y: s.y, z: s.z, heading: 0 })))
    }

    /// Fights `target` from where we stand.
    fn start_attacking(&mut self, s: &Session, target: u32) -> Result<(), ClientError> {
        let now = Instant::now();
        s.send(cm::target_select(target, false))?;
        self.world.target = Some(target);
        let hp = self.world.npcs.get(&target).map_or(100, |n| n.hp_percent);
        if self.fight.is_none_or(|f| f.target != target) {
            self.rejects.remove(&target);
        }
        let clock = fight_clock(self.fight, target, hp, now);
        self.fight = Some(clock);
        self.state = State::Attacking { target, since: clock.since, next_hit: now };
        self.draw_weapon(s, false)
    }

    /// A cast at `target` refused for no line of sight: the first time (per `BLACKLIST_FOR`),
    /// walk up to it instead of giving it up. The walk goes through the doorway and opens the
    /// door on the way (`door_step`); 2026-11-28 the three spirits behind the Triniel arena's
    /// door 1 were given up at once, every try, and 2947 never got its 10 kills.
    /// From far off it first comes only part of the way: how close, `None` when it has tried both.
    fn close_in_for_sight(&mut self, target: u32) -> Option<f32> {
        let now = Instant::now();
        self.sight_tries.retain(|_, (t, _)| t.elapsed() < BLACKLIST_FOR);
        let away = self.world.npcs.get(&target)?.position.distance(&self.world.position);
        let tries = self.sight_tries.get(&target).map_or(0, |(_, n)| *n);
        let short = match tries {
            0 | 1 if away > 12.0 => away * 0.6,
            0..=2 => SIGHT_CLOSE_IN,
            _ => return None,
        };
        self.sight_tries.insert(target, (now, if short == SIGHT_CLOSE_IN { 3 } else { tries + 1 }));
        Some(short)
    }

    fn nav_map(&self) -> Option<Arc<NavMap>> {
        self.nav.as_ref()?.get(self.world.world_id)
    }

    /// Walks to `stop_short` meters before `to`: along the navmesh when the map has one, else
    /// in a straight line. A goal that can't be reached (or only by a long detour) is given up:
    /// targets are blacklisted, wandering picks another point next time.
    fn move_to(&mut self, s: &Session, to: Position, stop_short: f32, goal: Goal) -> Result<(), ClientError> {
        self.move_to_at(s, to, stop_short, goal, None)
    }

    /// Walks `path` (from `from`) to where `leap` starts; the leap itself follows on arrival.
    /// Whether we are fast enough for `leap` now: the server lets nobody glide snared or slowed, and a
    /// slowed jump falls short.
    fn leap_carries(&self, leap: &Leap) -> bool {
        match leap.kind {
            LeapKind::Glide => self.world.can_glide(),
            LeapKind::Jump => jump_carries(leap, self.run_speed()),
            LeapKind::Drop => true,
        }
    }

    /// A leap we carried out `LEAP_AGAIN` times within `LEAP_AGAIN_WITHIN` and are asked for
    /// again: it doesn't get us anywhere (seen 2026-11-22: the same jump ~600 times each by
    /// three bots); refused until `LEAP_BAN` after the last of them.
    fn leap_refused(&self, leap: &Leap) -> bool {
        if !self.leap_carries(leap) {
            return true;
        }
        let key = leap_key(leap);
        let now = Instant::now();
        let recent: Vec<Instant> = self.leaps_done.iter().filter(|(k, _)| *k == key).map(|(_, t)| *t).collect();
        let refused = recent.len() >= LEAP_AGAIN as usize
            && recent.windows(LEAP_AGAIN as usize).any(|w| w[w.len() - 1].duration_since(w[0]) < LEAP_AGAIN_WITHIN)
            && recent.last().is_some_and(|t| now.duration_since(*t) < LEAP_BAN);
        if refused {
            debug!(from = ?leap.from, to = ?leap.to, "leap refused: it got us nowhere before");
        }
        refused
    }

    fn walk_then_leap(&mut self, s: &Session, nav: &NavMap, from: Position, path: Vec<[f32; 3]>, leap: Leap, quest: Option<u32>) -> Result<(), ClientError> {
        let goal = Goal::Leap { leap, quest };
        self.trap.flew(Instant::now());
        if path.is_empty() || path_len([from.x, from.y, from.z], &path) < 0.5 {
            let next = self.start_leap(s, leap)?;
            self.state = next;
            return Ok(());
        }
        let corners: Vec<Position> = path.into_iter().map(|[x, y, z]| Position { x, y, z, heading: 0 }).collect();
        let (mover, packet) = Mover::start_path(from, &corners, self.speed_now(), |x, y, z| nav.ground_z(x, y, z));
        self.set_out(s, mover, packet, goal)
    }

    /// Starts a jump, drop or glide at `leap.from`:
    /// - drop: CM_MOVE towards the landing (walking off the edge);
    /// - jump: CM_MOVE with a rising direction vector (the server's `jumping`: not flying,
    ///   POSITION|MANUAL without ABSOLUTE, the end higher than the start);
    /// - glide (Daevas): CM_MOVE GLIDE towards the landing (`switchToGliding`).
    fn start_leap(&mut self, s: &Session, leap: Leap) -> Result<State, ClientError> {
        let now = Instant::now();
        // (slowed or held since we set out for it: planned again in a moment)
        if self.world.held() || !self.leap_carries(&leap) {
            debug!(kind = ?leap.kind, speed = self.run_speed(), abnormals = self.world.abnormals, "too slow for the leap, or held: not now");
            return Ok(State::Idle { until: now + HELD_WAIT });
        }
        self.leaps_done.retain(|(_, t)| now.duration_since(*t) < LEAP_BAN);
        self.leaps_done.push((leap_key(&leap), now));
        let [fx, fy, fz] = leap.from;
        let [tx, ty, tz] = leap.to;
        let mut at = Position { x: fx, y: fy, z: fz, heading: 0 };
        at.heading = at.heading_towards(&Position { x: tx, y: ty, z: tz, heading: 0 });
        self.world.position = at;
        match leap.kind {
            LeapKind::Drop => s.send(cm::move_packet(&at, move_type::START_TO_POINT, Some((tx, ty, tz))))?,
            LeapKind::Jump => {
                let (dx, dy) = (tx - fx, ty - fy);
                let len = (dx * dx + dy * dy).sqrt().max(0.01);
                let v = self.run_speed();
                s.send(cm::move_packet(&at, move_type::START_DIRECTION, Some((dx / len * v, dy / len * v, 2.5))))?;
            }
            LeapKind::Glide => {
                s.send(cm::move_packet(&at, move_type::START_GLIDE, Some((tx, ty, tz))))?;
                self.fly_ready_at = Instant::now() + FLY_REUSE;
            }
        }
        debug!(kind = ?leap.kind, ?leap.from, ?leap.to, "leap");
        Stats::inc(&self.stats.moves);
        Ok(State::Leaping { leap, started: Instant::now(), updates: 0, total: Self::leap_time(&leap, self.run_speed()) })
    }

    /// How long a leap takes: across at `run` (our running speed), plus the fall (a glide sinks slowly).
    fn leap_time(leap: &Leap, run: f32) -> Duration {
        let [fx, fy, fz] = leap.from;
        let [tx, ty, tz] = leap.to;
        let across = ((tx - fx).powi(2) + (ty - fy).powi(2)).sqrt();
        let down = (fz - tz).max(0.0);
        let run = run.max(0.1);
        let secs = match leap.kind {
            LeapKind::Glide => across.max(down * 1.5) / run,
            LeapKind::Jump => across / run + (2.0 * (down + 1.0) / GRAVITY).sqrt(),
            LeapKind::Drop => across / run + (2.0 * down / GRAVITY).sqrt(),
        };
        Duration::from_secs_f32(secs.max(0.4))
    }

    /// In the air: position updates (FALL, or GLIDE every second), then the landing — FALL at
    /// the landing ends a glide; a move without FALL (STOP) ends the fall (fall damage only above
    /// 10 m, none after gliding).
    fn step_leap(&mut self, s: &Session, leap: Leap, started: Instant, updates: u32, total: Duration) -> Result<(), ClientError> {
        let t = started.elapsed();
        let [tx, ty, tz] = leap.to;
        let heading = self.world.position.heading;
        if t >= total {
            let land = Position { x: tx, y: ty, z: tz, heading };
            if leap.kind == LeapKind::Glide {
                s.send(cm::move_packet(&land, move_type::FALL_UPDATE, None))?;
            }
            s.send(cm::move_packet(&land, move_type::STOP, None))?;
            self.world.position = land;
            self.home = land;
            debug!(kind = ?leap.kind, "landed");
            self.state = State::Idle { until: Instant::now() + Duration::from_millis(400) };
            return Ok(());
        }
        // one update per second (at least one mid-air)
        let want = (t.as_secs_f32().floor() as u32 + 1).min(total.as_secs_f32().ceil().max(1.0) as u32);
        if updates < want && t.as_secs_f32() >= 0.3 {
            let k = (t.as_secs_f32() / total.as_secs_f32()).min(1.0);
            let [fx, fy, fz] = leap.from;
            // jumps rise a little first; falls drop faster towards the end
            let z = match leap.kind {
                LeapKind::Glide => fz + (tz - fz) * k,
                _ => fz + (tz - fz) * k * k + if leap.kind == LeapKind::Jump { 1.0 * (1.0 - (2.0 * k - 1.0).powi(2)) } else { 0.0 },
            };
            let p = Position { x: fx + (tx - fx) * k, y: fy + (ty - fy) * k, z, heading };
            let kind = if leap.kind == LeapKind::Glide { move_type::GLIDE_UPDATE } else { move_type::FALL_UPDATE };
            s.send(cm::move_packet(&p, kind, None))?;
            self.world.position = p;
            if let State::Leaping { updates, .. } = &mut self.state {
                *updates += 1;
            }
        }
        Ok(())
    }

    /// The class now (SM_STATS_INFO; the starting class until it says otherwise).
    pub(super) fn class_now(&self) -> u32 {
        self.world.stats.class_id.unwrap_or(self.class_id as u32)
    }

    /// Notices a class change (Ascension) and lets the planner follow it.
    fn check_class(&mut self) {
        if !self.class_logged && self.world.stats.class_id.is_some() {
            self.class_logged = true;
            debug!(decoded = ?self.world.stats.class_id, character = self.class_id, "class from SM_STATS_INFO");
        }
        let now = self.class_now();
        if now as u8 != self.class_seen {
            info!(from = self.class_seen, to = now, "class changed");
            self.class_seen = now as u8;
            if let Some(b) = self.brain.as_mut() {
                b.set_class(now);
            }
        }
    }

    /// A Daeva (the server lets only them fly or glide).
    fn is_daeva(&self) -> bool {
        ASCENSION_QUESTS.iter().any(|q| self.world.is_completed(*q))
    }

    fn can_take_off(&self) -> bool {
        self.is_daeva() && Instant::now() >= self.fly_ready_at && !self.world.flying
    }

    /// A flight from `from` to `to` that stays inside the fly area all the way (take-off point,
    /// cruise, landing at most `SAFE_DROP` above `to`), clear of walls and shields, and fits the flight time.
    /// Right after a landing (`FLY_REUSE`) a route that would do comes back as a wait.
    fn air_route(&self, from: Position, to: Position) -> Option<AirRoute> {
        self.air_route_by(from, to, false, 0)
    }

    /// How long one flight from `from` to `to` is, for anyone with the flight time everybody has: whether it gets there
    /// says nothing about us or our flight time now.
    fn flight_length(&self, from: Position, to: Position) -> Option<f32> {
        let travel = self.travel.as_ref()?;
        let nav = self.nav_map();
        let sky = self.sky(nav.as_deref());
        let route = plan_air_route_with(&travel.data.travel, self.world.world_id, from, to, BASE_FLY_TIME, BASE_FLY_TIME, FLY_SPEED, |a, b| sky.clear(a, b))?;
        let AirRoute::Go(corners) = route else { return None };
        Some(path_len([from.x, from.y, from.z], &corners.iter().map(|p| [p.x, p.y, p.z]).collect::<Vec<_>>()))
    }

    /// `air_route`, else one through walls and rock (never through a shield): for when nothing else gets us there.
    /// Many offices in towns have no way in that we know of but through the roof (2026-12-27: 167 of 193 flights in
    /// the logs). Not where one may fly everywhere: there `air_hop` finds a way round.
    fn air_route_anyhow(&self, from: Position, to: Position) -> Option<AirRoute> {
        self.air_route(from, to).or_else(|| self.through_walls_here().then(|| self.air_route_by(from, to, true, 0))?)
    }

    /// On a map where flying is allowed everywhere (Reshanta).
    fn flies_everywhere(&self) -> bool {
        self.travel.as_ref().and_then(|t| t.data.travel.maps.get(&self.world.world_id)).is_some_and(|m| m.fly)
    }

    /// Whether `air_route_anyhow` can find more than `air_route` on this map.
    fn through_walls_here(&self) -> bool {
        !self.flies_everywhere() && self.nav_map().is_some_and(|nav| nav.walls().is_some())
    }

    /// The flight from here to a goal no walk leads to: through a wall only when we can't walk to where a
    /// clear one starts, nor fly to ground that leads there.
    fn flight_to_goal(&self, nav: &NavMap, from: Position, to: Position) -> Option<AirRoute> {
        self.air_route(from, to).or_else(|| {
            let route = self.air_route_anyhow(from, to)?;
            if self.take_off_point(nav, from, to, false).is_some() || self.landing_point(nav, from, to, false).is_some() {
                return None;
            }
            info!(?from, ?to, "flying through a wall: no other way");
            Some(route)
        })
    }

    /// `extra`: flight time from wind serums on the way (`serum_extra`).
    fn air_route_by(&self, from: Position, to: Position, through_walls: bool, extra: u32) -> Option<AirRoute> {
        let travel = self.travel.as_ref()?;
        if !self.is_daeva() || self.world.flying {
            return None;
        }
        let (fp, max_fp) = if self.world.max_fp > 0 { (self.world.fp, self.world.max_fp) } else { (BASE_FLY_TIME, BASE_FLY_TIME) };
        // a destination in the air (aerial spawns): keep the time to fight there and get down
        let reserve = if self.in_the_air(to) {
            let way_down = self.landing_spot(to).map_or(60.0, |g| g.distance(&to));
            (way_down / self.fly_speed() + AERIAL_RESERVE_FP).ceil() as u32
        } else {
            0
        };
        if max_fp <= reserve {
            return None;
        }
        let nav = self.nav_map();
        let sky = self.sky(nav.as_deref().filter(|_| !through_walls));
        let clear = |a: [f32; 3], b: [f32; 3]| sky.clear(a, b);
        let route = plan_air_route_with(&travel.data.travel, self.world.world_id, from, to, (fp + extra).saturating_sub(reserve), max_fp + extra - reserve, self.fly_speed(), clear)?;
        let cooldown = self.fly_ready_at.saturating_duration_since(Instant::now());
        if cooldown.is_zero() {
            return Some(route);
        }
        Some(match route {
            AirRoute::Go(_) => AirRoute::Wait(cooldown),
            AirRoute::Wait(w) => AirRoute::Wait(w.max(cooldown)),
        })
    }

    /// Our running (and gliding) speed now, as the server has it: slows and speed buffs included.
    fn run_speed(&self) -> f32 {
        self.world.ground_speed.unwrap_or(RUN_SPEED)
    }

    /// The speed we move at now, on the ground or in the air; 0 while we are held. Other players' clients
    /// walk us at the server's speed: at any other they see us jump.
    fn speed_now(&self) -> f32 {
        // (a move sent before we know where a leap took us would take us back)
        if self.world.held() || self.getaway.leaping(&self.world.position) {
            0.0
        } else if self.world.flying {
            self.world.fly_speed.unwrap_or_else(|| self.fly_speed())
        } else {
            self.run_speed()
        }
    }

    /// Starts a move (`packet`: its START, not sent while we are held).
    fn set_out(&mut self, s: &Session, mover: Mover, packet: Vec<u8>, goal: Goal) -> Result<(), ClientError> {
        if !mover.paused() {
            s.send(packet)?;
            Stats::inc(&self.stats.moves);
        }
        self.state = State::Moving { mover, goal };
        Ok(())
    }

    /// Goes on at the speed we have now, if we are on our way: called after every packet, so a slow, a
    /// speed buff or a root counts at once, as in the retail client.
    fn match_speed(&mut self, s: &Session) -> Result<(), ClientError> {
        let speed = self.speed_now();
        let State::Moving { mover, goal } = &mut self.state else { return Ok(()) };
        let was = mover.speed();
        if let Some(packet) = mover.set_speed(speed) {
            debug!(was, now = mover.speed(), ?goal, "going on at another speed");
            self.world.position = mover.position();
            // (thrown, pulled or feared: the server knows where we are)
            if !(mover.paused() && self.world.carried()) {
                s.send(packet)?;
            }
        }
        Ok(())
    }

    /// Held: waits a moment where we are. Counts as on the way (`on_the_way`), the goal isn't out of reach.
    fn wait_held(&mut self) {
        let until = Instant::now() + HELD_WAIT;
        self.state = State::Idle { until };
        self.fly_wait_until = Some(until);
    }

    /// The server put us somewhere else than `before` (knocked back, pulled, feared): the walk we were on
    /// starts from there, once we are free again.
    fn moved_by_server(&mut self, s: &Session, before: Position) -> Result<(), ClientError> {
        let here = self.world.position;
        if self.world.dead || !matches!(self.state, State::Moving { .. }) || here.distance(&before) < 0.01 {
            return Ok(());
        }
        let State::Moving { mover, goal } = std::mem::replace(&mut self.state, State::Idle { until: Instant::now() }) else { return Ok(()) };
        debug!(from = ?before, to = ?here, ?goal, "moved by the server: planning the walk again");
        // (flights and walks to a leap, lift or take-off belong to a plan made from elsewhere)
        if self.world.flying || !goal.on_foot() || matches!(goal, Goal::Leap { .. } | Goal::Lift { .. } | Goal::TakeOff { .. } | Goal::Dodge { .. }) {
            return Ok(());
        }
        let (to, limit) = (mover.destination(), mover.limit());
        self.move_to_at(s, to, 0.0, goal, limit)
    }

    /// The server refused our glide or ended it (a snare, a stun): we fall.
    fn on_glide_end(&mut self, s: &Session, packet: &ServerPacket) -> Result<(), ClientError> {
        let ended = matches!(packet, ServerPacket::Emotion { sender, emotion: aion_proto::game::sm::emotion::STOP_GLIDE, .. } if *sender == self.world.me);
        if ended && matches!(&self.state, State::Leaping { leap, .. } if leap.kind == LeapKind::Glide) {
            info!(speed = self.run_speed(), abnormals = self.world.abnormals, "glide ended by the server");
            self.drop_to_ground(s)?;
            self.state = State::Idle { until: Instant::now() + Duration::from_secs(1) };
        }
        Ok(())
    }

    /// Flying speed to plan with: our unslowed flying speed from the last take-off (`FLY_SPEED`
    /// before the first one), times the slows on us now.
    fn fly_speed(&self) -> f32 {
        // (running faster doesn't make us fly faster: scrolls and sprints raise the ground speed alone)
        self.fly_base.unwrap_or(FLY_SPEED) * (self.run_speed() / RUN_SPEED).clamp(SLOWEST_PLAN, 1.0)
    }

    /// CM_EMOTION FLY; the move starts on the server's SM_EMOTION FLY (none comes if it refuses).
    fn take_off(&mut self, s: &Session, corners: Vec<Position>, goal: Goal) -> Result<(), ClientError> {
        self.trap.cleared();
        self.state = self.taking_off(s, corners, goal)?;
        Ok(())
    }

    fn taking_off(&mut self, s: &Session, corners: Vec<Position>, goal: Goal) -> Result<State, ClientError> {
        self.took_off_at = Some(self.world.position);
        debug!(from = ?self.world.position, ?corners, "taking off");
        s.send(cm::emotion(emotion_type::FLY))?;
        self.fly_ready_at = Instant::now() + FLY_REUSE;
        Ok(State::TakingOff { corners, goal, since: Instant::now() })
    }

    /// The ground under `p`: the highest navmesh below it (or just above, within the snap range).
    fn ground_below(&self, p: Position) -> Option<Position> {
        let nav = self.nav_map()?;
        (0..70).find_map(|i| nav.snap([p.x, p.y, p.z - i as f32 * 6.0])).filter(|g| g[2] <= p.z + 2.0).map(|[x, y, z]| Position { x, y, z, heading: 0 })
    }

    /// The ground straight below `p`, where `drop_to_ground` puts us (`ground_below` looks 3 m around).
    fn ground_under(&self, p: Position) -> Option<f32> {
        let nav = self.nav_map()?;
        (0..40).find_map(|i| nav.ground_z(p.x, p.y, p.z - i as f32 * 4.0))
    }

    fn can_land_at(&self, p: Position) -> bool {
        !up_in_the_air(p.z, self.ground_under(p))
    }

    /// Up in the air: no ground within `SAFE_DROP` below (aerial spawns, or where we fly).
    fn in_the_air(&self, p: Position) -> bool {
        up_in_the_air(p.z, self.ground_below(p).map(|g| g.z))
    }

    /// Whether a flight along `corners` ends up in the air (`Goal::FlyTo` stays up there then): asked of its
    /// end, not of the object it goes to, which is a little lower. 2026-12-25: bot 519 hovered 0.5 m over portal
    /// 730062, itself 7.8 m over the ground, came down, and flew up again, for as long as it ran.
    fn ends_in_the_air(&self, corners: &[Position]) -> bool {
        corners.last().is_some_and(|end| self.in_the_air(*end))
    }

    /// Walks along `path` to where the flight to `to` starts, round the dangerous
    /// spots too: 16 of the 22 deaths on the way to the siege of 2026-12-24 were on such walks, 8 of them
    /// two bots'. `then`: the object goal to go on with up there.
    #[allow(clippy::too_many_arguments)]
    fn walk_to_take_off(&mut self, s: &Session, nav: &NavMap, from: Position, path: Vec<[f32; 3]>, quest: u32, to: Position, then: Option<Goal>) -> Result<(), ClientError> {
        let Some(path) = self.safe_way(nav, from, path, &Goal::TakeOff { quest, to }) else {
            self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
            return Ok(());
        };
        let corners: Vec<Position> = path.into_iter().map(|[x, y, z]| Position { x, y, z, heading: 0 }).collect();
        let (mover, packet) = Mover::start_path(from, &corners, self.speed_now(), |x, y, z| nav.ground_z(x, y, z));
        self.fly_then = then.map(|g| (g, to));
        self.set_out(s, mover, packet, Goal::TakeOff { quest, to })
    }

    fn can_fly_at(&self, p: Position) -> bool {
        self.travel.as_ref().is_some_and(|t| t.data.travel.can_fly_at(self.world.world_id, p.x, p.y, p.z))
    }

    /// Where to fly down to from `p`: the nearest ground under or around it with nothing in between, else where
    /// we took off.
    fn landing_spot(&self, p: Position) -> Option<Position> {
        if let Some((at, spot)) = self.landing_cache.get() {
            if at.distance(&p) < LANDING_RECHECK {
                return spot;
            }
        }
        let mut spots: Vec<Position> = self.ground_below(p).into_iter().collect();
        for r in [15.0f32, 30.0, 50.0] {
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::FRAC_PI_4;
                spots.extend(self.ground_below(Position { x: p.x + r * a.cos(), y: p.y + r * a.sin(), ..p }));
            }
        }
        spots.sort_by(|a, b| a.distance(&p).total_cmp(&b.distance(&p)));
        // (not through a wall or a shield, unless there is no other)
        let nav = self.nav_map();
        let sky = self.sky(nav.as_deref());
        let free = |g: &Position| sky.clear([p.x, p.y, p.z], [g.x, g.y, g.z + 1.0]);
        let spot = spots.iter().copied().find(|g| free(g)).or_else(|| self.took_off_at.filter(|g| free(g))).or(spots.first().copied()).or(self.took_off_at);
        self.landing_cache.set(Some((p, spot)));
        spot
    }

    /// Flying: too little flight time left beyond what getting down to the landing spot takes.
    fn flight_time_low(&self) -> bool {
        if self.world.max_fp == 0 {
            return false;
        }
        let p = self.world.position;
        let way = self.landing_spot(p).map_or(60.0, |g| g.distance(&p));
        (self.world.fp as f32) < way / self.fly_speed() + FP_MARGIN
    }

    /// Flies down to the nearest ground (or back to where we took off) and lands there.
    fn descend(&mut self, s: &Session) -> Result<(), ClientError> {
        let p = self.world.position;
        let ground = self.landing_spot(p).unwrap_or(p);
        let to = Position { z: ground.z + 1.0, ..ground };
        info!(fp = self.world.fp, from = ?p, ?to, "flying down to land");
        let (mover, packet) = Mover::start(p, to, self.speed_now());
        self.set_out(s, mover, packet, Goal::FlyTo { quest: 0 })
    }

    /// Flying with nothing to walk to: fight our kill task's monsters up here (or what attacks
    /// us), else fly down and land. Ground goals wait until then.
    fn airborne_step(&mut self, s: &Session) -> Result<(), ClientError> {
        let max_level = self.my_level().saturating_add(2);
        // (in a player's party our own quests wait, up here as on the ground)
        let led = self.player_led();
        let npcs = match &self.quest_task {
            Some(Task::Kill { quest, npcs }) if !led && self.world.quest(*quest).is_some_and(|q| q.status == quest_status::START) => npcs.clone(),
            _ => Vec::new(),
        };
        let target = self
            .world
            .best_target(&npcs, 40.0, &|n| n.info.is_attackable() && !n.dead && n.hp_percent > 0 && n.info.level <= max_level && !self.blacklisted(n.info.object_id))
            .map(|n| (n.info.object_id, n.position))
            .or_else(|| next_threat(&self.world, &self.out_of_it(), &self.blacklist, 0, &[]));
        match target {
            Some((id, pos)) => self.engage(s, id, pos),
            None => {
                // with the player leading us: up to them, hovering with them, down when they land
                if self.fly_with_leader(s)? {
                    return Ok(());
                }
                // a node up here: our gather task's, or one for the skill
                if let Some((object_id, node, quest)) = self.node_in_the_air() {
                    if self.fly_to_node(s, object_id, node, quest)? {
                        return Ok(());
                    }
                    self.used.insert(object_id, Instant::now());
                }
                self.descend(s)
            }
        }
    }

    /// A monster walking can't reach (it floats in the air): fly to it to fight, straight there
    /// when flying already, else taking off with enough flight time for the fight and the way
    /// down (waiting for it on the ground). False when flying can't help.
    fn fly_to_fight(&mut self, s: &Session, from: Position, to: Position, range: f32, target: u32) -> Result<bool, ClientError> {
        let d = from.distance(&to);
        let k = if d > range { (d - range) / d } else { 0.0 };
        let at = Position { x: from.x + (to.x - from.x) * k, y: from.y + (to.y - from.y) * k, z: from.z + (to.z - from.z) * k, heading: from.heading_towards(&to) };
        if self.world.flying {
            if !self.can_fly_at(at) {
                return Ok(false);
            }
            let Some(corners) = self.air_way(from, at) else {
                debug!(target, ?to, "a wall between us and it, and no way round");
                return Ok(false);
            };
            self.fly_through(s, &corners, Goal::Attack(target))?;
            return Ok(true);
        }
        if !self.is_daeva() || !self.in_the_air(to) {
            return Ok(false);
        }
        let fp = if self.world.max_fp > 0 { self.world.fp } else { BASE_FLY_TIME };
        let max_fp = if self.world.max_fp > 0 { self.world.max_fp } else { BASE_FLY_TIME };
        match self.air_route_anyhow(from, at) {
            Some(AirRoute::Go(corners)) if fp >= AERIAL_FIGHT_FP.min(max_fp) => {
                info!(target, ?to, fp, "monster in the air: flying up to fight it");
                self.take_off(s, corners, Goal::Attack(target))?;
                Ok(true)
            }
            Some(route) => {
                let short = Duration::from_secs((AERIAL_FIGHT_FP.min(max_fp).saturating_sub(fp) * 2 + 2) as u64);
                let wait = match route {
                    AirRoute::Wait(w) => w.max(short),
                    AirRoute::Go(_) => short,
                };
                info!(target, fp, wait_s = wait.as_secs(), "monster in the air: waiting for flight time");
                self.state = State::Idle { until: Instant::now() + wait };
                self.fly_wait_until = Some(Instant::now() + wait);
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// No flight from here reaches `to` (too long for the flight time): the walkable point
    /// nearest to it from which one does, and the path there. Of the points we can walk to
    /// (`fly_points`), a few flights at most are planned.
    /// Under a roof first out into the open: from there a flight, or the first of several, may do.
    /// (`anyhow`: through walls too, `air_route_anyhow`.)
    fn take_off_point(&self, nav: &NavMap, from: Position, to: Position, anyhow: bool) -> Option<(Position, Vec<[f32; 3]>)> {
        if let Some(out) = self.out_from_roof(nav, from) {
            return Some(out);
        }
        self.take_off_among(nav, &self.fly_points_near(nav, to, from.z), from, to, anyhow)
    }

    /// The first of `points` we can walk to from which a flight reaches `to`, and the path there.
    fn take_off_among(&self, nav: &NavMap, points: &[Position], from: Position, to: Position, anyhow: bool) -> Option<(Position, Vec<[f32; 3]>)> {
        // (the path first: between pieces that aren't joined it fails at once. 2026-12-25: 24023's
        // 204408 is 334 m from the nearest ground in its fly area one can walk to)
        let mut tried = 0;
        for p in points {
            let Some(path) = nav.find_path([from.x, from.y, from.z], [p.x, p.y, p.z]) else { continue };
            let route = if anyhow { self.air_route_anyhow(*p, to) } else { self.air_route(*p, to) };
            if route.is_some() {
                return Some((*p, path));
            }
            tried += 1;
            if tried >= FLY_POINTS_TRIED {
                return None;
            }
        }
        None
    }

    /// The way back: we stand in a fly area that `to` is outside of, on a piece of navmesh nothing
    /// leads off. The ground nearest to us with a path to `to`, and the flight there.
    fn landing_point(&self, nav: &NavMap, from: Position, to: Position, anyhow: bool) -> Option<(Position, AirRoute)> {
        if !self.can_fly_at(Position { z: from.z + 1.0, ..from }) {
            return None;
        }
        let mut tried = 0;
        for p in self.fly_points_near(nav, from, to.z) {
            if nav.find_path([p.x, p.y, p.z], [to.x, to.y, to.z]).is_none() {
                continue;
            }
            let route = if anyhow { self.air_route_anyhow(from, p) } else { self.air_route(from, p) };
            if let Some(route) = route {
                return Some((p, route));
            }
            tried += 1;
            if tried >= FLY_POINTS_TRIED {
                return None;
            }
        }
        None
    }

    /// `fly_points` around `center`, as far as our flight time reaches.
    fn fly_points_near(&self, nav: &NavMap, center: Position, other_z: f32) -> Vec<Position> {
        let Some(travel) = self.travel.as_ref() else { return Vec::new() };
        let t = &travel.data.travel;
        let max_fp = if self.world.max_fp > 0 { self.world.max_fp } else { BASE_FLY_TIME };
        // (where one may fly everywhere `air_hop` finds the far ones)
        let everywhere = t.maps.get(&self.world.world_id).is_some_and(|m| m.fly);
        let reach = if everywhere { 190.0 } else { (max_fp as f32 - FP_MARGIN) * self.fly_speed() };
        let heights = if everywhere {
            (center.z.min(other_z) - 60.0, center.z.max(other_z))
        } else {
            let Some(heights) = zone_heights(t, self.world.world_id, center) else { return Vec::new() };
            heights
        };
        fly_points(t, self.world.world_id, center, reach, heights, |p| nav.snap(p))
    }

    /// Lands where we are (CM_EMOTION LAND); the server lets us fall to the ground.
    fn land(&mut self, s: &Session) -> Result<(), ClientError> {
        s.send(cm::emotion(emotion_type::LAND))?;
        self.world.flying = false;
        self.fly_ready_at = Instant::now() + FLY_REUSE;
        self.drop_to_ground(s)
    }

    /// After a landing: our position on the ground below (the server lets us fall there).
    fn drop_to_ground(&mut self, s: &Session) -> Result<(), ClientError> {
        let p = self.world.position;
        if let Some(z) = self.ground_under(p) {
            self.world.position.z = z;
            s.send(cm::move_packet(&self.world.position, move_type::STOP, None))?;
        }
        Ok(())
    }

    /// Straight through the air (flying), no navmesh and no ground heights.
    fn fly_through(&mut self, s: &Session, corners: &[Position], goal: Goal) -> Result<(), ClientError> {
        let (mover, packet) = Mover::start_path(self.world.position, corners, self.speed_now(), |_, _, _| None);
        self.set_out(s, mover, packet, goal)
    }

    /// Whether a move just asked for is under way: walking, taking off or flying, a jump, drop
    /// or glide, or waiting on the ground for the flight time it needs. Callers that see false
    /// count the goal as out of reach and do something else.
    pub(super) fn on_the_way(&self) -> bool {
        match self.state {
            State::Moving { .. } | State::TakingOff { .. } | State::Leaping { .. } | State::Lifting { .. } => true,
            State::Idle { .. } => self.fly_wait_until.is_some_and(|t| Instant::now() < t),
            _ => false,
        }
    }

    /// The ground at a zone's center: the lowest navmesh found from its bottom up (a zone's center
    /// is halfway up its height range, often well above the ground).
    fn zone_ground(&self, z: &aion_data::ZoneCenter) -> Option<Position> {
        let nav = self.nav_map()?;
        let steps = ((z.top - z.bottom) / 12.0).ceil().clamp(0.0, 200.0) as usize;
        (0..=steps).find_map(|i| nav.snap([z.x, z.y, z.bottom + 4.0 + i as f32 * 12.0])).map(|[x, y, z]| Position { x, y, z, heading: 0 })
    }

    fn stuck(&self) -> bool {
        self.no_paths.0 >= STUCK_AFTER
    }

    /// A monster turned on us (SM_LOOKATOBJECT): on our way somewhere on foot, stop and take it
    /// on here, where it comes alone, rather than walk on and bring more along. Fights, talks and
    /// the rest go on (`path_threat` picks it up at the next look).
    fn on_targeted(&mut self, s: &Session, id: u32) -> Result<(), ClientError> {
        let Some(n) = self.world.npcs.get(&id) else { return Ok(()) };
        if n.info.player || !n.info.is_attackable() || n.dead {
            return Ok(());
        }
        let (pos, level, distance) = (n.position, n.info.level, n.position.distance(&self.world.position));
        let others = self.world.targeting_me(aggro::TARGETED_FRESH).count();
        debug!(npc = id, template = n.info.template_id, level, distance = distance as i32, at_us = others, "aggro'd: a monster turned on us");
        let walking = matches!(&self.state, State::Moving { goal, .. } if goal.on_foot() && !matches!(goal, Goal::Attack(_) | Goal::Loot(_) | Goal::Flee { .. }));
        if walking && !self.blacklisted(id) {
            self.stop_moving(s)?;
            return self.engage(s, id, pos);
        }
        Ok(())
    }

    /// CM_START_LOOT CLOSE for a corpse we opened, unless we are still looting it. The server keeps
    /// us LOOTING until then, and everyone around sees the looting animation go on while we walk
    /// and fight (2026-11-27): left open when the bot went on before the list came (a heal, the
    /// group, the corpse gone) or a corpse opened again gave no `LootListOpened`.
    fn close_left_loot(&mut self, s: &Session) -> Result<(), ClientError> {
        let Some(corpse) = self.loot_open else { return Ok(()) };
        if loot_still_open(&self.state, corpse) {
            return Ok(());
        }
        debug!(corpse, "loot left open: closing it");
        self.send_loot_close(s, corpse)
    }

    fn send_loot_close(&mut self, s: &Session, corpse: u32) -> Result<(), ClientError> {
        s.send(cm::start_loot(corpse, true))?;
        if self.loot_open == Some(corpse) {
            self.loot_open = None;
        }
        Ok(())
    }

    /// With an old quest in the log, or a full one (`Brain::quest_to_drop`), gives one up (CM_DELETE_QUEST), at
    /// most one every `LOG_DROP_EVERY` (the server's quest update comes in between).
    fn log_room_step(&mut self, s: &Session) -> Result<(), ClientError> {
        let now = Instant::now();
        if now < self.next_log_drop {
            return Ok(());
        }
        let Some(b) = self.brain.as_mut() else { return Ok(()) };
        if let Some(quest) = b.quest_past_its_end(&self.world) {
            info!(quest, name = b.name(quest), "quest past its last step: giving it up to take it again");
            s.send(cm::delete_quest(quest))?;
            self.next_log_drop = now + LOG_DROP_EVERY;
            return Ok(());
        }
        if let Some((quests, in_log, far_below, kept)) = b.log_summary(&self.world) {
            info!(quests, in_log, far_below, kept, level = self.world.stats.level, "quests in the log");
        }
        let Some((quest, why)) = b.quest_to_drop(&self.world) else { return Ok(()) };
        info!(quest, name = b.name(quest), quest_level = b.quest_level(quest), level = self.world.stats.level, in_log = b.quests_in_log(&self.world), why, "giving a quest up to make room");
        b.hold(quest, "given up for room in the quest log", LOG_DROP_HOLD);
        b.made_room();
        s.send(cm::delete_quest(quest))?;
        self.next_log_drop = now + LOG_DROP_EVERY;
        Ok(())
    }

    /// Uses an item in the bag that starts a quest worth doing (`Brain::quest_from_item`); the server then asks whether
    /// we take it (page 4 of no NPC, see `on_event`). At most one try every `ITEM_QUEST_EVERY`.
    fn item_quest_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let now = Instant::now();
        if now < self.next_item_quest || self.world.flying {
            return Ok(false);
        }
        let Some(b) = self.brain.as_ref() else { return Ok(false) };
        let Some((quest, item, object_id)) = b.quest_from_item(&self.world) else { return Ok(false) };
        info!(quest, name = b.name(quest), item, "taking a quest from an item");
        self.next_item_quest = now + ITEM_QUEST_EVERY;
        self.stop_moving(s)?;
        s.send(cm::use_item(object_id))?;
        self.state = State::Using { quest, until: now + Duration::from_secs(6), items: self.inventory_total(), starts: true };
        Ok(true)
    }

    /// Died in a solo instance on a quest: the `SOLO_DEATHS`th time within `SOLO_DEATHS_WITHIN`, the
    /// quest is held for `SOLO_DEATHS_HOLD` (2026-11-27: 24 of 34 tries at 2947's arena ended in
    /// death, bots going straight back in after each). Gear for under-geared bots: TODO 24.
    /// On no quest just then (a door's key, hunting): the one quest that brings us in there.
    /// `HOLD_UNTIL_LEVEL` quests have their own rule.
    fn died_in_solo_instance(&mut self, killer: Option<u32>) {
        let map = self.world.world_id;
        let task = self.quest_task.as_ref().map_or(0, |t| t.quest());
        let private = self.brain.as_ref().and_then(|b| b.private_quest_died(&self.world, task, killer));
        if private.is_none() && !self.travel.as_ref().is_some_and(|t| t.data.travel.solo_instance(map)) {
            return;
        }
        let level = self.my_level();
        let under_way = |q: u32| self.world.quest(q).is_some_and(|q| q.status == quest_status::START);
        if let Some(quest) = HOLD_UNTIL_LEVEL.iter().find(|(q, m)| *m == map && under_way(*q)).map(|(q, _)| *q) {
            let mut known = TOO_HARD.lock().unwrap();
            let known = known.entry((self.world.me, quest)).or_default();
            if too_hard_for_now(&mut known.deaths, level) {
                info!(quest, map, level, "died in its instance again: leaving the quest until the next level");
                known.held = self.brain.as_mut().map(|b| (level, b.hold_until_level(quest, "too hard at our level", level)));
            } else {
                info!(quest, map, level, deaths = known.deaths.0, "died in its instance");
            }
            return;
        }
        let quest = private.or(Some(task).filter(|q| *q != 0)).or_else(|| {
            match self.brain.as_ref()?.solo_quests_here(&self.world)[..] {
                [quest] => Some(quest),
                _ => None,
            }
        });
        let Some(quest) = quest else { return };
        let now = Instant::now();
        let deaths = self.solo_deaths.entry(quest).or_default();
        deaths.retain(|t| now.duration_since(*t) < SOLO_DEATHS_WITHIN);
        deaths.push(now);
        if deaths.len() >= SOLO_DEATHS {
            deaths.clear();
            let held = self.solo_death_holds.entry(quest).or_insert((0, level));
            let hold = solo_deaths_hold(held, level);
            info!(quest, map, hold_s = hold.as_secs(), holds = held.0, "keeps dying in its instance: leaving the quest a while");
            if let Some(b) = self.brain.as_mut() {
                b.hold(quest, "keeps dying in its instance", hold);
            }
        }
    }

    /// A quest update: follows a timed quest's try in its solo instance (`InstanceRun`). A try
    /// that started over after kills there leaves the instance used up: not back in until the
    /// server has destroyed it, the quest held as long.
    fn note_instance_run(&mut self, q: &QuestEntry) {
        let map = self.world.world_id;
        if let Some(run) = self.instance_run.filter(|r| r.quest == q.quest_id) {
            if q.status == quest_status::START && vars_went_back(run.vars, q.vars) {
                self.instance_run = None;
                let gone = Duration::from_secs(INSTANCE_DESTROY_WAIT);
                info!(quest = run.quest, map = run.map, wait_s = gone.as_secs(), "the try started over: its instance is used up, not back in until it is gone");
                if let Some(b) = self.brain.as_mut() {
                    b.refuse_instance(run.map, gone);
                    b.hold(run.quest, "instance used up", gone);
                }
                return;
            }
            if run.map != map {
                // out with the counters kept: done in there
                self.instance_run = None;
                return;
            }
        }
        let on_it = self.quest_task.as_ref().is_some_and(|t| t.quest() == q.quest_id);
        let timed = self.travel.as_ref().is_some_and(|t| {
            t.data.travel.solo_instance(map) && t.data.quests.quests.get(&q.quest_id).is_some_and(|tpl| tpl.script.timed())
        });
        if on_it && timed && q.status == quest_status::START {
            self.instance_run = Some(InstanceRun { map, quest: q.quest_id, vars: q.vars });
        }
    }

    /// Whether the walk from `from` to `to` that just found no path has no other way either: every search for a
    /// flight, a leap and a straight last stretch was in vain. Not for who can't glide or take off yet, nor where
    /// one flies everywhere: there is no main ground to judge from, and the next wings may reach further.
    fn no_way_at_all(&self, from: Position, to: Position) -> bool {
        if self.stuck() || !self.is_daeva() || self.world.flying || self.flies_everywhere() {
            return false;
        }
        let (sky, now) = (self.sky_key(), Instant::now());
        [Search::TakeOff, Search::Leap, Search::Stretch].into_iter().all(|what| self.air_plan.in_vain.has(what, sky, from, to, now))
    }

    /// `task`'s walk from `from` to `to` found no way at all: when `from` is on the map's main ground and nothing
    /// that lands on this map gets there either, the spot counts as having none (`Brain::no_way_from`).
    fn judge_no_way(&mut self, brain: &mut Brain, task: &Task, from: Position, to: Position) {
        if !brain.no_way_is_news(&self.world, task, from, to) {
            return;
        }
        let Some(nav) = self.nav_map() else { return };
        // (our turn from the walk's searches; without it the next try says so again)
        if !self.turn.ask() {
            return;
        }
        let map = self.world.world_id;
        let spawns = brain.spawns_across(map, MAIN_GROUND_LOOKS);
        let mut landings = brain.landings(map);
        landings.extend(self.travel.iter().flat_map(|t| t.flights_of_race(&self.world)).map(|f| f.end));
        if searching("no way from the main ground", || on_main_ground(&nav, from, &spawns) && !leads_to(&nav, &landings, to)) {
            brain.no_way_from(&self.world, task, from, to);
        }
    }

    /// The way to `quest` was refused as too dangerous: it waits, and with it every other quest that starts or goes
    /// on behind the same guards (2671, 2635, 2674 and 2676 all start at 802053, and were refused one by one).
    /// Until enough of us are near (`Brain::more_helpers`), a mission for `MISSION_HOLD`, the others longer and longer.
    fn hold_behind_guards(&mut self, brain: &mut Brain, quest: u32) {
        let helpers = self.helpers_near(self.world.position);
        let refusal = self.dares.refusal;
        let others = refusal.map(|r| brain.behind_guards(&self.world, quest, r.map, r.to)).unwrap_or_default();
        let need = refusal.map(|r| r.need);
        if !others.is_empty() {
            info!(quest, ?others, helpers, need, to = ?refusal.map(|r| r.to), "behind the same guards: these quests wait together");
        }
        for q in std::iter::once(quest).chain(others) {
            let d = if brain.is_campaign(q) {
                MISSION_HOLD
            } else {
                let n = self.way_refusals.entry(q).or_default();
                *n += 1;
                way_hold(*n)
            };
            brain.hold_for_group(q, helpers, need, d);
        }
    }

    /// Counts a path not found from `from`; on becoming stuck, the spots and quests given up as
    /// out of reach meanwhile get another chance (they were out of reach only from here).
    fn no_path_from(&mut self, from: Position) {
        if self.no_paths.0 == 0 || self.no_paths.1.distance(&from) > STUCK_RADIUS {
            self.no_paths = (0, from);
        }
        self.no_paths.0 += 1;
        if self.no_paths.0 == STUCK_AFTER {
            info!(map = self.world.world_id, at = ?from, "stuck on a small piece of navmesh: retrying given-up quests, leaping off");
            match self.brain.as_mut() {
                Some(b) => b.forget_unreachable(),
                None => self.forget_later = true,
            }
            if self.arrived_at.elapsed() < LANDED_STUCK {
                info!(map = self.world.world_id, at = ?from, "stuck where the server put us: Return or Escape soon");
                self.trap.landed();
            }
        }
    }

    /// On foot somewhere the navmesh doesn't reach (more than its snap range above or below:
    /// a z saved inside the ground or in mid-air, which the server keeps across logins): every
    /// path from here would fail, so step onto the nearest navmesh straight up or down. The
    /// server takes the client's z (its movement checks are horizontal only), like a real
    /// client falling to the ground or being put back on it.
    fn settle_on_mesh(&mut self, s: &Session, nav: &NavMap) -> Result<(), ClientError> {
        let p = self.world.position;
        if self.world.flying || self.world.held() || nav.snap([p.x, p.y, p.z]).is_some() {
            return Ok(());
        }
        let Some([x, y, z]) = nav.nearest_ground([p.x, p.y, p.z]) else {
            // nothing to stand on near here (stuck in mid-air): only Return or Escape helps
            self.trap.blocked(Instant::now());
            return Ok(());
        };
        info!(map = self.world.world_id, from = ?p, to = ?(x, y, z), dz = z - p.z, "off the navmesh: stepping onto it");
        self.world.position = Position { x, y, z, heading: p.heading };
        s.send(cm::move_packet(&self.world.position, move_type::STOP, None))?;
        self.no_paths.0 = 0;
        Ok(())
    }

    /// A walk from `from` along `path` runs into a door shut for us or an enemy fortress shield
    /// (the navmesh has neither). Every route we take is checked, not only the first path
    /// (TODO 34.6).
    pub(super) fn route_blocked(&mut self, from: Position, path: &[[f32; 3]]) -> bool {
        self.shut_door_on(from, path).is_some() || self.shield_on(from, path)
    }

    /// The same for a walk to a leap and the leap itself.
    pub(super) fn leap_blocked(&mut self, from: Position, path: &[[f32; 3]], leap: &Leap) -> bool {
        let mut all = path.to_vec();
        all.extend([leap.from, leap.to]);
        // (`find_leap` knows the walls, but not which gates stand)
        let gates = self.standing_gates();
        let gate = !gates.is_empty() && self.nav_map().is_some_and(|nav| nav.walls().is_some_and(|w| w.leap_blocked(leap.from, leap.to, &gates)));
        gate || self.route_blocked(from, &all)
    }

    fn move_to_at(&mut self, s: &Session, to: Position, stop_short: f32, goal: Goal, limit: Option<f32>) -> Result<(), ClientError> {
        self.dares.clear();
        // held: only a fight goes on (with what comes to us); anything else waits here until we are free
        if self.world.held() && !matches!(goal, Goal::Attack(_)) {
            self.stop_moving(s)?;
            self.wait_held();
            return Ok(());
        }
        self.stand_up(s)?;
        if let Some(nav) = self.nav_map() {
            self.settle_on_mesh(s, &nav)?;
        }
        let from = self.world.position;
        self.last_path = Instant::now();
        // a new move: an old wait for flight time (cut short by a fight) is no longer one; the
        // waits below set it again (TODO 34.27)
        self.fly_wait_until = None;
        let speed = self.speed_now();
        let (mover, packet) = match self.nav_map() {
            None => Mover::start(from, approach_point(&from, &to, stop_short), speed),
            Some(nav) => {
                let to = if matches!(goal, Goal::Follow | Goal::Rally) { self.off_the_lift(&nav, to) } else { to };
                let mut raw = nav.find_path([from.x, from.y, from.z], [to.x, to.y, to.z]);
                // (there is a way, though a shut door or a shield may be on it: `no_way_at_all`)
                let mut walkable = raw.is_some();
                // a straight walk onto (or off) a cut-off piece: only when no flight gets there
                let mut stretch = None;
                // around packs of aggressive monsters rather than through them
                if goal.on_foot() && !matches!(goal, Goal::Siege { on_foot: true, .. }) {
                    if let Some(direct) = raw.as_ref() {
                        let reach = |n: &aion_client::world::Npc| (self.reach_of(n) + REACH_MARGIN).max(THREAT_RADIUS);
                        if let Some(detour) = pack_detour(&self.world, &nav, from, to, direct, &reach) {
                            raw = Some(detour);
                        }
                    }
                }
                // a door that is shut for us is a wall the navmesh doesn't have
                if raw.as_ref().is_some_and(|path| self.shut_door_on(from, path).is_some()) {
                    raw = None;
                }
                // nor is the shield of a fortress that isn't ours (walking through it kills)
                if raw.as_ref().is_some_and(|path| self.shield_on(from, path)) {
                    debug!(?goal, ?to, "a fortress shield on the way: no path through it");
                    raw = None;
                }
                // an NPC we only have to talk to: close enough is enough (a broker on a booth the
                // navmesh doesn't reach was jumped at from 900 m away, ~600 times, 2026-11-22)
                if raw.is_none() && goal.talks_to_npc() {
                    let near = within_reach(&nav, from, to, NPC_REACH);
                    walkable |= near.is_some();
                    if let Some(path) = near.filter(|p| !self.route_blocked(from, p)) {
                        debug!(?goal, ?to, "no path to the NPC's spot: to the nearest point within reach");
                        raw = Some(path);
                    }
                }
                // a lift, where walking doesn't get there or is a long way round
                if limit.is_none() {
                    let walk = raw.as_ref().map(|c| path_len([from.x, from.y, from.z], c));
                    if let Some((path, ride)) = self.lift_on_the_way(&nav, from, to, walk, &goal) {
                        self.note_lift_errand(&goal);
                        return self.walk_then_ride(s, &nav, from, path, ride, goal.fly_quest());
                    }
                }
                // can't walk there: fly (Daevas, in fly areas) before looking for a flight transport
                if raw.is_none() {
                    if let Goal::Attack(target) = goal {
                        if self.fly_to_fight(s, from, to, stop_short, target)? {
                            return Ok(());
                        }
                    }
                    // the player leading us is up in the air: after them
                    let led = matches!(goal, Goal::Follow) && self.player_led();
                    if led && self.in_the_air(to) {
                        if self.fly_up_to_leader(s, from, to)? {
                            return Ok(());
                        }
                        // too far, or no flying: to the ground nearest to them
                        if let Some(ground) = self.ground_near(&nav, to) {
                            if ground.distance(&from) > UNDER_LEADER {
                                debug!(?to, ?ground, "the leader is up in the air: to the ground nearest to them");
                                return self.move_to_at(s, ground, stop_short, goal, limit);
                            }
                            debug!(?to, "the leader is up in the air: waiting below");
                            self.state = State::Idle { until: Instant::now() + UNDER_LEADER_WAIT };
                            self.fly_wait_until = Some(Instant::now() + UNDER_LEADER_WAIT);
                            return Ok(());
                        }
                    }
                    // nothing leads out of here, and that was found out before
                    let shut = self.shut_in(&nav, from);
                    let sky = self.sky_key();
                    // (to the player leading us as to a quest goal, island by island)
                    if let Some(quest) = goal.fly_quest().or(led.then_some(0)).filter(|_| limit.is_none()) {
                        // (whether only a way through a wall is left takes a search as well)
                        let looks = self.can_take_off() && self.through_walls_here() && self.air_route(from, to).is_none();
                        if looks && !self.air_plan.in_vain.has(Search::TakeOff, sky, from, to, Instant::now()) && !self.turn.ask() {
                            return self.wait_for_turn(s, &goal);
                        }
                        let route = if looks { searching("a clear flight", || self.flight_to_goal(&nav, from, to)) } else { self.flight_to_goal(&nav, from, to) };
                        match route {
                            Some(AirRoute::Go(corners)) => {
                                info!(quest, ?to, "no path: flying");
                                // the object we fly to is used up there, not landed under
                                // (2026-11-29: 552 flew to the floating Heiron gate 65 times, hovered,
                                // landed, and walked back to fly again)
                                // (on the ground the landing and a last walk do; up in the air
                                // there is nothing to walk on)
                                self.fly_then = then_goal(&goal).filter(|_| self.ends_in_the_air(&corners)).map(|g| (g, to));
                                // (quest 0: sieges, which plan their own way)
                                if quest == 0 {
                                    return self.take_off(s, corners, Goal::FlyTo { quest });
                                }
                                self.trap.flew(Instant::now());
                                self.state = self.taking_off(s, corners, Goal::FlyTo { quest })?;
                                return Ok(());
                            }
                            Some(AirRoute::Wait(wait)) => {
                                info!(quest, fp = self.world.fp, wait_s = wait.as_secs(), "no path: waiting for flight time");
                                self.state = State::Idle { until: Instant::now() + wait };
                                self.fly_wait_until = Some(Instant::now() + wait);
                                return Ok(());
                            }
                            // too far to fly from here: walk to where a flight can start
                            None if self.is_daeva() && !self.world.flying && !matches!(goal, Goal::TakeOff { .. }) => {
                                // farther than one flight, over open air (Reshanta): island by island,
                                // or by a teleport or flight transport from this island first
                                // (a player walks about: where they were when we planned the trip is
                                // near enough)
                                let to = if led { self.steady_goal(to) } else { to };
                                match if shut { None } else { self.air_hop(&nav, from, to) } {
                                    Some(airways::AirStep::Fly(stop, AirRoute::Go(corners))) => {
                                        info!(quest, ?stop, ?to, "no path: flying to an island on the way");
                                        return self.take_off(s, corners, Goal::FlyTo { quest });
                                    }
                                    Some(airways::AirStep::Fly(_, AirRoute::Wait(wait))) => {
                                        info!(quest, fp = self.world.fp, wait_s = wait.as_secs(), "island on the way: waiting for flight time");
                                        self.state = State::Idle { until: Instant::now() + wait };
                                        self.fly_wait_until = Some(Instant::now() + wait);
                                        return Ok(());
                                    }
                                    Some(airways::AirStep::Wait) => return self.wait_for_turn(s, &goal),
                                    Some(airways::AirStep::Ride(flight)) => {
                                        info!(quest, npc = flight.npc, loc = flight.loc_id, ?to, "no path: a teleport or flight transport towards it first");
                                        let at = self.world.nearest_with_template(&[flight.npc], 150.0, &|_| true).map(|n| n.position).unwrap_or(flight.start);
                                        self.ride_to = Some(to);
                            return self.move_to_at(s, at, 1.5, Goal::Flight { quest, flight }, limit);
                                    }
                                    None => {}
                                }
                                if !self.can_take_off() {
                                    // (just landed: the next call looks again)
                                    if led {
                                        // (still on the way to them, not "can't get to you")
                                        self.state = State::Idle { until: self.fly_ready_at };
                                        self.fly_wait_until = Some(self.fly_ready_at);
                                        return Ok(());
                                    }
                                } else if !shut && !self.air_plan.in_vain.has(Search::TakeOff, sky, from, to, Instant::now()) {
                                    if !self.turn.ask() {
                                        return self.wait_for_turn(s, &goal);
                                    }
                                    // (through walls when nothing else does)
                                    for anyhow in [false, true] {
                                        if anyhow && !self.through_walls_here() {
                                            break;
                                        }
                                        // (another bot may have found the place shut while we waited for our turn)
                                        let take_off = searching("take-off point", || if self.shut_in(&nav, from) { None } else { self.take_off_point(&nav, from, to, anyhow) });
                                        if let Some((p, path)) = take_off {
                                            info!(quest, at = ?p, ?to, walk_m = path_len([from.x, from.y, from.z], &path) as i32, through_wall = anyhow, "no path: walking to a take-off point");
                                            return self.walk_to_take_off(s, &nav, from, path, quest, to, then_goal(&goal));
                                        }
                                        match searching("landing point", || if self.shut_in(&nav, from) { None } else { self.landing_point(&nav, from, to, anyhow) }) {
                                            Some((p, AirRoute::Go(corners))) => {
                                                info!(quest, at = ?p, ?to, through_wall = anyhow, "no path: flying to ground that leads there");
                                                return self.take_off(s, corners, Goal::FlyTo { quest });
                                            }
                                            Some((_, AirRoute::Wait(wait))) => {
                                                info!(quest, fp = self.world.fp, wait_s = wait.as_secs(), "no path: waiting for flight time to get off here");
                                                self.state = State::Idle { until: Instant::now() + wait };
                                                self.fly_wait_until = Some(Instant::now() + wait);
                                                return Ok(());
                                            }
                                            None => {}
                                        }
                                    }
                                    self.air_plan.in_vain.add(Search::TakeOff, sky, from, to, Instant::now());
                                    searching("a way out", || self.note_shut(&nav, from));
                                }
                                debug!(quest, fp = self.world.fp, max_fp = self.world.max_fp, ?from, ?to, "no air route, no take-off point");
                            }
                            None => {}
                        }
                    }
                    // a jump, drop or glide (Daevas) between pieces of navmesh walking doesn't join
                    // (someone we follow doesn't stay: what was in vain says little. Where nothing leads out only near by)
                    let remembers = !matches!(goal, Goal::Follow | Goal::Rally);
                    let far = shut && from.distance(&to) > search::SHUT_REACH;
                    if !far && (goal.leaps(from.distance(&to)) || (matches!(goal, Goal::Wander) && self.stuck())) {
                        let glide = (self.is_daeva() && self.world.can_glide() && Instant::now() >= self.fly_ready_at).then_some(GLIDE_LIMITS);
                        let known = remembers && self.air_plan.in_vain.has(Search::Leap, sky, from, to, Instant::now());
                        if !known && !self.turn.ask() {
                            return self.wait_for_turn(s, &goal);
                        }
                        // (one that is there, but blocked by a shut door or refused just now, isn't in vain for long)
                        let limits = LeapLimits { glide, ..Default::default() };
                        let found = if known { None } else { searching("leap", || nav.find_leap([from.x, from.y, from.z], [to.x, to.y, to.z], &limits)) };
                        let none = found.is_none();
                        if let Some((path, leap)) = found.filter(|(p, l)| !self.leap_refused(l) && !self.leap_blocked(from, p, l)) {
                            info!(kind = ?leap.kind, from = ?leap.from, to = ?leap.to, ?goal, "no path: leaping");
                            let quest = goal.fly_quest();
                            return self.walk_then_leap(s, &nav, from, path, leap, quest);
                        }
                        // (wings back in a moment: another look then)
                        if none && (glide.is_some() || !self.is_daeva()) {
                            self.air_plan.in_vain.add(Search::Leap, sky, from, to, Instant::now());
                        }
                        // stuck where nothing joins: most likely ground the navmesh builder missed (a
                        // slope players walk down); walk straight across a gap of up to STUCK_GAP
                        if self.stuck() {
                            let wide = LeapLimits { gap: STUCK_GAP, ..Default::default() };
                            let known = remembers && self.air_plan.in_vain.has(Search::WideLeap, sky, from, to, Instant::now());
                            if !known && !self.turn.ask() {
                                return self.wait_for_turn(s, &goal);
                            }
                            let found = if known {
                                None
                            } else {
                                searching("wide leap", || nav.find_leap([from.x, from.y, from.z], [to.x, to.y, to.z], &wide))
                            };
                            let none = found.is_none();
                            if let Some((path, leap)) = found.filter(|(p, l)| !self.leap_refused(l) && !self.leap_blocked(from, p, l)) {
                                info!(from = ?leap.from, to = ?leap.to, ?goal, "stuck: walking straight off this piece");
                                let leap = Leap { kind: LeapKind::Drop, ..leap };
                                return self.walk_then_leap(s, &nav, from, path, leap, goal.fly_quest());
                            }
                            if none {
                                self.air_plan.in_vain.add(Search::WideLeap, sky, from, to, Instant::now());
                            }
                            // nothing joins towards the goal: off this piece wherever that leads,
                            // when it leads nowhere itself (a ledge we were teleported onto)
                            if !shut && self.way_off(s, &nav, "stuck")? {
                                return Ok(());
                            }
                        }
                    }
                    // the goal stands on a bit of navmesh cut off from the rest (stairs or a ramp
                    // the builder missed): walk to the nearest reachable point, then straight on
                    // (errands too: a flight is taken where only the last bit is missing, `flight_detour`;
                    // without this they landed next to merchant 203108 and flew back, 2026-12-28)
                    if (goal.detour_quest().is_some() || goal.errand_npc()) && !self.air_plan.in_vain.has(Search::Stretch, sky, from, to, Instant::now()) {
                        if !self.turn.ask() {
                            return self.wait_for_turn(s, &goal);
                        }
                        let mut blocked = false;
                        let mut open = |r: &Vec<[f32; 3]>| {
                            let shut = self.route_blocked(from, r);
                            blocked |= shut;
                            !shut
                        };
                        stretch = searching("last stretch", || {
                            if let Some(route) = last_stretch(&nav, from, to).filter(&mut open) {
                                Some((route, "no path: walking the last stretch straight"))
                            } else if let Some(route) = first_stretch(&nav, from, to).filter(&mut open) {
                                Some((route, "no path: walking straight off this piece first"))
                            } else {
                                let route = both_stretches(&nav, from, to).filter(&mut open)?;
                                Some((route, "no path: straight off this piece and the last stretch straight"))
                            }
                        });
                        if stretch.is_none() && !blocked {
                            self.air_plan.in_vain.add(Search::Stretch, sky, from, to, Instant::now());
                        }
                    }
                }
                // (following a player too: the transport they took, `leader_flight_end`, or one
                // that catches up with them)
                // (with no path at all also behind a bot and for errands: Eltnen's town is only
                // joined to the land outside by flights (its lift goes to the Abyss gate);
                // 2026-12-22: 186 "no path" lines following between the two)
                // (to an obelisk also where it is only quicker: those walks lead past what killed us)
                // (to a siege too where we can't fly: in Inggison and Gelkmaros the capital is joined to the land by flights only)
                let siege = matches!(goal, Goal::Siege { .. }) && !self.flies_everywhere();
                let cut_off = (raw.is_none() && (matches!(goal, Goal::Follow) || goal.errand_npc() || siege)) || matches!(goal, Goal::Bind { .. });
                // (a follower far behind its group too, where that is quicker: TODO 40)
                let catching_up = matches!(goal, Goal::Follow | Goal::Rally) && self.far_behind();
                let detour = goal.detour_quest().or_else(|| (cut_off || catching_up || (matches!(goal, Goal::Follow) && self.player_led())).then_some(0));
                if let Some(quest) = detour.filter(|_| limit.is_none()) {
                    let walk = raw.as_ref().map(|c| path_len([from.x, from.y, from.z], c));
                    if walk.is_none_or(|w| w > FLIGHT_MIN_WALK) {
                        let straight = stretch.as_ref().map(|(r, _)| path_len([from.x, from.y, from.z], r));
                        if let Some(flight) = self.flight_detour(&nav, from, to, walk, straight, goal.talks_to_npc()) {
                            info!(quest, npc = flight.npc, loc = flight.loc_id, dialog = ?flight.dialog, ?walk, "taking a flight transport");
                            let at = self.world.nearest_with_template(&[flight.npc], 150.0, &|_| true).map(|n| n.position).unwrap_or(flight.start);
                            self.ride_to = Some(to);
                            return self.move_to_at(s, at, 1.5, Goal::Flight { quest, flight }, limit);
                        }
                    }
                }
                if let Some((route, why)) = stretch {
                    debug!(?goal, ?from, ?to, "{why}");
                    raw = Some(route);
                }
                // round the dangerous spots, and not at all where that isn't enough
                // (not on an escort: slower, and with a follower to keep)
                if let Some(path) = raw.take() {
                    raw = if limit.is_none() { self.safe_way(&nav, from, path, &goal) } else { Some(path) };
                    if raw.is_none() {
                        self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
                        return Ok(());
                    }
                }
                let corners = raw
                    .map(|c| trim_path(from, c.into_iter().map(|[x, y, z]| Position { x, y, z, heading: 0 }).collect(), stop_short))
                    .filter(|c| match goal {
                        Goal::Attack(_) if ends_short(c, from.distance(&to), stop_short) => false,
                        Goal::Attack(t) => walk_worth_it(path_len([from.x, from.y, from.z], &to_points(c)), from.distance(&to), self.siege_target(t) || self.guide_target(t)),
                        _ => true,
                    });
                let Some(corners) = corners else {
                    debug!(?goal, from = ?from, to = ?to, "no path");
                    Stats::inc(&self.stats.no_path);
                    // (before this one counts: not while we are stuck ourselves)
                    if !walkable && goal.detour_quest().is_some_and(|q| q != 0) && self.no_way_at_all(from, to) {
                        self.no_way_at = Some((from, to));
                    }
                    if says_where_we_stand(&goal, nav.snap([to.x, to.y, to.z]).is_some()) {
                        self.no_path_from(from);
                    }
                    if goal.way_out() {
                        self.trap.blocked(Instant::now());
                    }
                    match goal {
                        // (`lure_tick` gives it up)
                        Goal::Lure(_) => {}
                        // one hitting us within our reach: fight it from here. Given up, it kept
                        // hitting us while we walked off into the next pack (2026-11-28, 155 of
                        // the 452 deaths in the Triniel arena came after such a "no path")
                        Goal::Attack(t) if self.fighting_us(t) => {
                            let reach = self.reach();
                            if self.world.npcs.get(&t).is_some_and(|n| n.position.distance(&from) <= reach) {
                                debug!(target = t, reach, "no path to a monster hitting us: fighting it from here");
                                self.holding_ground = Some(t);
                                return self.start_attacking(s, t);
                            }
                            self.blacklist.insert(t, Instant::now());
                        }
                        Goal::Attack(t) | Goal::Loot(t) => {
                            self.blacklist.insert(t, Instant::now());
                        }
                        Goal::Talk { npc, quest, .. } | Goal::Reach { quest, npc: Some(npc) } => {
                            // that spot is out of reach: another spot of the NPC, else give it up
                            if let Some(b) = self.brain.as_mut() {
                                if !b.spot_unreachable(&self.world, npc, to) {
                                    b.npc_useless(&self.world, quest, npc);
                                }
                            }
                        }
                        Goal::Use { quest, .. }
                        | Goal::Reach { quest, npc: None }
                        | Goal::Hop { quest, .. }
                        | Goal::Gather { quest, .. }
                        | Goal::Craft { quest, .. }
                        | Goal::Rings { quest }
                        | Goal::WindEntry { quest, .. }
                        | Goal::Flight { quest, .. }
                        | Goal::Buy { quest, .. }
                        | Goal::FlyTo { quest }
                        | Goal::TakeOff { quest, .. } => {
                            if let Some(b) = self.brain.as_mut() {
                                b.failed(quest, crate::quests::UNREACHABLE);
                            }
                        }
                        Goal::Approach { quest, npc } => {
                            if let Some(b) = self.brain.as_mut() {
                                b.npc_useless(&self.world, quest, npc);
                            }
                        }
                        Goal::Follow | Goal::Bind { .. } | Goal::SoulHeal { .. } | Goal::Rally | Goal::Flee { .. } | Goal::Dodge { .. } => {}
                        Goal::Sell { .. } => self.merchant_failed(),
                        Goal::Broker { .. } => self.broker_failed(),
                        Goal::Warehouse { .. } => self.warehouse_failed(),
                        Goal::Train { .. } => self.train_failed(),
                        Goal::Siege { loc, on_foot } => self.siege_unreachable(loc, on_foot),
                        Goal::Leap { quest, .. } | Goal::Lift { quest, .. } => {
                            if let (Some(b), Some(q)) = (self.brain.as_mut(), quest) {
                                b.failed(q, "leap or lift out of reach");
                            }
                        }
                        Goal::Wander => {
                            // home itself is out of reach (moved by a teleport or flight): wander here
                            self.home = from;
                        }
                    }
                    // on a small piece of navmesh most wander points are out of reach: don't retry at once
                    let wait = if matches!(goal, Goal::Wander) { 3000 } else { 500 };
                    self.state = State::Idle { until: Instant::now() + Duration::from_millis(wait) };
                    return Ok(());
                };
                self.no_paths.0 = 0;
                if goal.way_out() {
                    self.trap.cleared();
                }
                if !matches!(goal, Goal::Wander) {
                    self.trap.busy();
                }
                if let Some(quest) = goal.detour_quest() {
                    if self.quest_walk.is_none_or(|w| w.distance(&to) > 10.0) {
                        let walk = path_len([from.x, from.y, from.z], &to_points(&corners));
                        info!(quest, ?goal, from = ?(from.x as i32, from.y as i32), to = ?(to.x as i32, to.y as i32, to.z as i32), walk_m = walk as i32, "walking to a quest goal");
                        self.quest_walk = Some(to);
                    }
                }
                if corners.is_empty() {
                    // already there
                    Mover::start(from, from, speed)
                } else {
                    Mover::start_path(from, &corners, speed, |x, y, z| nav.ground_z(x, y, z))
                }
            }
        };
        self.set_out(s, mover.limited(limit), packet, goal)
    }

    /// A flight transport on this map that gets from `from` to `to` when walking can't (`walk`
    /// None), or much faster: its NPC reachable on foot from here, `to` reachable from its landing.
    /// `near`: ending in reach of `to` will do (an NPC off the navmesh; 2026-12-22: 204004 of quest
    /// 1498, out of Eltnen's town).
    fn flight_detour(&self, nav: &NavMap, from: Position, to: Position, walk: Option<f32>, stretch: Option<f32>, near: bool) -> Option<Flight> {
        let travel = self.travel.as_ref()?;
        let p = |q: Position| [q.x, q.y, q.z];
        let walk_len = |a: Position, b: Position| nav.find_path(p(a), p(b)).map(|c| path_len(p(a), &c));
        let cost = |a: f32, f: &Flight, b: f32| a + f.seconds * RUN_SPEED + FLIGHT_OVERHEAD + b;
        let good = |c: f32| ride_pays(walk, stretch, c, false);
        // straight lines first: a lower bound of the cost, so the search can stop early
        let now = Instant::now();
        let refused = |f: &&Flight| self.bad_flights.get(&(f.npc, f.loc_id)).is_some_and(|t| now.duration_since(*t) < BAD_FLIGHT_FOR);
        let mut flights: Vec<(f32, Flight)> =
            travel.flights(&self.world).filter(|f| !refused(f) && !self.ridden_in_vain(f, to)).map(|f| (cost(f.start.distance(&from), f, f.end.distance(&to)), *f)).collect();
        flights.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (bound, f) in flights.into_iter().take(8) {
            if !good(bound) {
                break;
            }
            let Some(a) = walk_len(from, f.start).filter(|a| good(cost(*a, &f, f.end.distance(&to)))) else { continue };
            // (nor on a piece cut off from the rest, which the walk from there crosses straight:
            // 2026-12-23, 14022's Kimeia 203996, given up from Eltnen's town by five bots)
            let end = walk_len(f.end, to).or_else(|| near.then(|| within_reach(nav, f.end, to, NPC_REACH)).flatten().map(|c| path_len(p(f.end), &c))).map(|b| (b, false));
            let end = end.or_else(|| (near && walk.is_none()).then(|| last_stretch(nav, f.end, to)).flatten().map(|c| (path_len(p(f.end), &c), true)));
            let Some((b, straight)) = end else { continue };
            if ride_pays(walk, stretch, cost(a, &f, b), straight) {
                return Some(f);
            }
        }
        None
    }

    /// Taken `RIDES_IN_VAIN` times lately towards `to`, and we are still not there.
    pub(super) fn ridden_in_vain(&self, f: &Flight, to: Position) -> bool {
        let same = |r: &&(u32, u32, Position, Instant)| r.0 == f.npc && r.1 == f.loc_id && r.2.distance(&to) <= RIDE_SAME && r.3.elapsed() < BAD_FLIGHT_FOR;
        self.rides.iter().filter(same).count() >= RIDES_IN_VAIN
    }

    fn stop_moving(&mut self, s: &Session) -> Result<(), ClientError> {
        if let State::Moving { mover, .. } = &self.state {
            let (pos, packet) = mover.stop_here();
            // (paused: stopped already, and perhaps moved by the server since)
            if !mover.paused() {
                self.world.position = pos;
                s.send(packet)?;
            }
        }
        Ok(())
    }

    /// A quest object with a use bar shows its page once the bar is over (`QuestItemNpcAI`): the talk
    /// that the bar interrupted goes on with it.
    fn resume_talk(&mut self, d: &Dialog) {
        if !page_after_bar(&self.state, d) {
            return;
        }
        let Some(npc) = self.world.npcs.get(&d.object_id).map(|n| n.info.template_id) else { return };
        debug!(quest = d.quest_id, npc, page = d.page, "a page after the use bar");
        // (the object has shown its page already: nothing to ask it for)
        let (mut run, _) = TalkRun::start(d.object_id, npc, d.quest_id, 0, Vec::new(), 0);
        run.items = self.inventory_total();
        run.set_quest_talk(self.quest_talk(d.quest_id, npc));
        self.state = State::Talking(run);
    }

    /// Alive again where we died.
    fn back_to_life(&mut self) {
        info!("resurrected where we died");
        Stats::inc(&self.stats.resurrected);
        self.after_revive();
        self.weapon_drawn = false;
        self.home = self.world.position;
        self.state = State::Idle { until: Instant::now() + Duration::from_secs(1) };
    }

    fn on_event(&mut self, s: &Session, ev: WorldEvent) -> Result<(), ClientError> {
        if let WorldEvent::DialogPage(d) = &ev {
            self.resume_talk(d);
        }
        match ev {
            WorldEvent::IDied => {
                if matches!(self.state, State::Dead { .. }) {
                    return Ok(()); // SM_DIE after the death emotion
                }
                self.stop_moving(s)?;
                let area = self.dodge_died();
                self.heal_broken_off();
                self.weapon_drawn = false;
                // an identify or soul bind dies with us
                self.gear.cancel();
                Stats::inc(&self.stats.deaths);
                let killer = self.world.attacked_by.filter(|(_, at)| at.elapsed() < KILLER_FRESH);
                self.publish_death(killer.map(|(id, _)| id));
                self.log_death(killer.map(|(id, _)| id), area);
                if let Some((killer, at)) = killer {
                    self.killers.retain(|_, t| t.elapsed() < KILLER_AVOID);
                    self.killers.insert(killer, at);
                }
                self.died_in_solo_instance(killer.and_then(|(id, _)| self.world.npcs.get(&id)).map(|n| n.info.template_id));
                self.group_plan.died();
                self.siege.died();
                self.kisk.died();
                self.ways.clear();
                // (a death is why the same leap is needed again: the drop to Sulfur's boss, 2026-12-24)
                self.leaps_done.clear();
                if let Some(brain) = self.brain.as_mut() {
                    brain.died_on(self.working_on);
                    if self.working_on == 0 {
                        brain.died_hunting(&self.world.position);
                    }
                }
                self.died_on_job();
                self.died_on_sale_trip();
                if let Some(npc) = self.bind.died(self.world.world_id, self.world.position) {
                    info!(npc, "died on the way to the obelisk: leaving it alone for a while");
                }
                self.dares.died(self.world.world_id, self.world.position, Instant::now());
                self.soul_heal.died();
                self.state = State::Dead { since: Instant::now(), revive_sent: None, res_taken: None };
                self.chat_died();
            }
            WorldEvent::SummonUp(id) => self.on_summon_up(id),
            WorldEvent::SummonGone(id) => self.on_summon_gone(id),
            WorldEvent::SummonOrder { skill, level, target, .. } => self.on_summon_order(skill, level, target),
            WorldEvent::NpcDied(id) => {
                if let Some(n) = self.world.npcs.get(&id).filter(|n| !n.info.player) {
                    self.guided.npc_died(n.info.template_id);
                }
                self.on_siege_npc_died(id);
                self.pvp_player_died(id);
                self.seen_targets.remove(&id);
                let current = matches!(self.state, State::Attacking { target, .. } if target == id)
                    || matches!(self.state, State::Moving { goal: Goal::Attack(t), .. } if t == id);
                // (given up on while alive: its corpse is another matter, 2026-12-27: one kill in eight
                // was never looted; players come back)
                if self.world.npcs.get(&id).is_some_and(|n| !n.info.player) {
                    self.blacklist.remove(&id);
                }
                let dropped = self.dropped.take_if(|(t, at)| just_dropped(*t, at.elapsed(), id)).is_some();
                if current || dropped {
                    Stats::inc(&self.stats.kills);
                    STATUS.note_kill(self.index);
                    if self.world.npcs.get(&id).is_some_and(|n| n.info.player) {
                        Stats::inc(&self.stats.pvp_kills);
                        info!(player = id, "killed the player we fought");
                    }
                    self.pace_kill(id);
                    self.watch_kill(id);
                }
                // (else we are on to something else already)
                if current {
                    self.stop_moving(s)?;
                    self.state = State::Idle { until: Instant::now() + Duration::from_millis(800) };
                }
            }
            WorldEvent::NpcRemoved(id) => {
                let current = match &self.state {
                    State::Attacking { target, .. } => Some(*target),
                    State::Moving { goal: Goal::Attack(t) | Goal::Loot(t), .. } => Some(*t),
                    State::Moving {
                        goal: Goal::Talk { object_id, .. } | Goal::Use { object_id, .. } | Goal::Gather { object_id, .. } | Goal::Buy { object_id, .. },
                        ..
                    } => {
                        Some(*object_id)
                    }
                    State::Looting { corpse, .. } => Some(*corpse),
                    _ => None,
                };
                if current == Some(id) {
                    self.stop_moving(s)?;
                    self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
                }
            }
            WorldEvent::TargetedBy(id) => self.on_targeted(s, id)?,
            WorldEvent::LootListOpened(corpse) => {
                if let Some((c, items)) = self.world.open_loot.take() {
                    debug!(corpse = c, items = items.len(), "looting");
                    // no room for all of it: our least valuable stacks go for drops worth more
                    let leave = self.room_for_loot(s, &items)?;
                    for item in items.into_iter().filter(|i| !leave.contains(&i.index)) {
                        s.send(cm::loot_item(c, item.index))?;
                        Stats::inc(&self.stats.loots);
                    }
                }
                self.send_loot_close(s, corpse)?;
                if let Some(npc) = self.world.npcs.get_mut(&corpse) {
                    npc.lootable = false;
                }
                // the server re-enables the sparkle when an item can't be taken (e.g. a lore item
                // already owned): don't come back to it
                self.blacklist.insert(corpse, Instant::now());
                self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
            }
            WorldEvent::AttackRejected(message) => {
                Stats::inc(&self.stats.attack_rejects);
                let target = match self.state {
                    State::Attacking { target, .. } | State::Moving { goal: Goal::Attack(target), .. } => target,
                    _ => return Ok(()),
                };
                // too fast, or we are stunned: wait (it says nothing about the target; counted, two stuns
                // and one "too far" had us leave a monster that was hitting us, 2026-12-26)
                if message == 7 {
                    debug!(message, target, "attack rejected");
                    return Ok(());
                }
                let rejects = self.rejects.entry(target).or_insert(0);
                *rejects += 1;
                debug!(
                    message,
                    target,
                    rejects = *rejects,
                    me = ?self.world.position,
                    npc = ?self.world.npcs.get(&target).map(|n| (n.position, n.info.level, n.info.creature_type)),
                    "attack rejected"
                );
                // SM_ATTACK_RESPONSE: 4 too far, else obstacle/invalid/other area/too close
                match message {
                    4 if *rejects < 3 => {
                        if let Some(npc) = self.world.npcs.get(&target) {
                            let (to, short) = (npc.position, self.attack_range() * 0.5);
                            self.move_to(s, to, short, Goal::Attack(target))?;
                        }
                    }
                    _ => {
                        if message == 2 {
                            self.dropped = Some((target, Instant::now()));
                        }
                        self.stop_moving(s)?;
                        self.blacklist.insert(target, Instant::now());
                        self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
                    }
                }
            }
            ev @ (WorldEvent::GroupInvite { .. } | WorldEvent::GroupChanged | WorldEvent::Recruitments(_) | WorldEvent::Applications(_) | WorldEvent::QuestShareOffer { .. }) => {
                self.on_group_event(s, ev)?;
            }
            // a legion invite: always taken (the server asks only who is in no legion)
            WorldEvent::LegionInvite { legion, inviter, sender_id } => {
                info!(%legion, inviter = %crate::coord::BotName(&inviter), "legion invite: accepting");
                Stats::inc(&self.stats.legion_joins);
                s.send(cm::question_response(aion_client::world::LEGION_INVITE, true, sender_id))?;
            }
            WorldEvent::Question { code: gear::SOUL_BIND_QUESTION, sender_id } => self.on_soul_bind_question(s, sender_id)?,
            WorldEvent::Question { code: aion_data::professions::LEARN_QUESTION, sender_id } => self.on_learn_question(s, sender_id)?,
            WorldEvent::Question { code: TELEPORT_CONFIRM_QUESTION, sender_id } => {
                let yes = teleport_wanted(&self.state, sender_id);
                debug!(yes, sender_id, "teleport question");
                s.send(cm::question_response(TELEPORT_CONFIRM_QUESTION, yes, sender_id))?;
            }
            WorldEvent::Question { code: soul_heal::HEAL_QUESTION, sender_id } => self.on_soul_heal_question(s, sender_id)?,
            ev @ (WorldEvent::Question { code: kisk::KISK_QUESTION, .. } | WorldEvent::KiskBound(_) | WorldEvent::KiskUpdated(_) | WorldEvent::KiskGone(_)) => self.on_kisk_event(s, &ev)?,
            ev @ (WorldEvent::Question { .. } | WorldEvent::BindPointChanged) => self.on_bind_event(s, &ev)?,
            WorldEvent::TookOff => {
                // the flying speed without the slows on us now, for planning later flights
                if let Some(v) = self.world.fly_speed.filter(|v| *v > 0.0) {
                    self.fly_base = Some(fly_base(v, self.world.ground_speed));
                }
                if let State::TakingOff { .. } = self.state {
                    let State::TakingOff { corners, goal, .. } = std::mem::replace(&mut self.state, State::Idle { until: Instant::now() }) else { unreachable!() };
                    debug!(?goal, speed = ?self.world.fly_speed, ground_speed = ?self.world.ground_speed, base = ?self.fly_base, "took off");
                    self.fly_through(s, &corners, goal)?;
                }
            }
            WorldEvent::Landed => {
                // the server ended our flight (flight time, fly area): we fall
                let quest = match &self.state {
                    State::Moving { goal: Goal::FlyTo { quest } | Goal::Rings { quest } | Goal::WindEntry { quest, .. }, mover } => {
                        self.world.position = mover.position();
                        Some(*quest)
                    }
                    State::TakingOff { goal, .. } => goal.fly_quest().or(Some(0)),
                    // (to a monster or node up here)
                    State::Moving { goal: Goal::Attack(_) | Goal::Gather { .. }, mover } => {
                        self.world.position = mover.position();
                        Some(0)
                    }
                    // (flying with the player leading us)
                    State::Moving { goal: Goal::Follow, mover } => {
                        self.world.position = mover.position();
                        Some(0)
                    }
                    _ => None,
                };
                if let Some(quest) = quest {
                    warn!(quest, fp = self.world.fp, "flight ended by the server");
                    if let Some(b) = self.brain.as_mut() {
                        b.failed(quest, "flight ended");
                    }
                    self.fly_ready_at = Instant::now() + FLY_REUSE;
                    self.drop_to_ground(s)?;
                    self.state = State::Idle { until: Instant::now() + Duration::from_secs(2) };
                }
            }
            WorldEvent::ResurrectOffered { by } => {
                if let State::Dead { res_taken, revive_sent, .. } = &mut self.state {
                    // (not after asking for the bind point: the server may have moved us already)
                    let take = revive_sent.is_none();
                    info!(%by, take, "resurrection offered");
                    if take {
                        s.send(cm::revive(cm::revive_type::SKILL))?;
                        *res_taken = Some(Instant::now());
                        self.chat_thank_res(&by);
                    }
                }
            }
            WorldEvent::Resurrected => {
                // alive where we died; a bind point revive teleports next (`Respawned`)
                if matches!(self.state, State::Dead { res_taken: Some(_), revive_sent: None, .. }) {
                    self.back_to_life();
                }
            }
            WorldEvent::Respawned => {
                self.arrived_at = Instant::now();
                self.replanned_for.clear();
                // (another instance next time, even of the same map)
                self.seen_targets.clear();
                // (not for a teleport or revive within it)
                if self.world.respawned {
                    self.guided = Default::default();
                }
                self.trap.arrived();
                self.kisk.arrived();
                // moved while dead (a siege clears its fortress): still to be revived
                if self.world.dead {
                    self.world.flying = false;
                    self.home = self.world.position;
                    return Ok(());
                }
                if self.kisk.revived_there() && self.world.kisk.is_some_and(|k| k.map == self.world.world_id && k.position.distance(&self.world.position) < 30.0) {
                    info!(revives = self.world.bound_kisk().map(|(_, k)| k.revives), "back to life at our kisk");
                    self.bind.forget_death();
                }
                // (also how a Return / Escape teleport arrives: before the state is reset)
                self.on_escape_teleport();
                self.after_revive();
                self.world.flying = false;
                self.weapon_drawn = false;
                self.home = self.world.position;
                self.state = State::Idle { until: Instant::now() + MAP_LOAD };
            }
            WorldEvent::MovieStarted(movie) => {
                // retail plays the cutscene, then sends CM_PLAY_MOVIE_END; moves are dropped meanwhile
                self.stop_moving(s)?;
                let watch = if movie.no_skip == 0 { Duration::from_secs(5) } else { Duration::from_secs(20) };
                debug!(movie = movie.movie_id, quest = movie.quest_id, "watching cutscene");
                self.movie = Some((movie, Instant::now() + watch));
                // a talk goes on after it (quest hand-ins play one before the reward page; dropping
                // the talk meant talking again, which played it again, forever)
                if !matches!(self.state, State::Talking(_)) {
                    self.state = State::Idle { until: Instant::now() + watch + Duration::from_secs(1) };
                }
            }
            WorldEvent::DialogPage(d) if matches!(self.state, State::Selling { .. }) => self.on_merchant_page(s, d.object_id, d.page)?,
            WorldEvent::DialogPage(d) if matches!(self.state, State::SoulHealing { .. }) => self.on_soul_healer_page(s, d.object_id, d.page)?,
            WorldEvent::DialogPage(d) if matches!(self.state, State::Storing { .. }) => self.on_warehouse_page(s, d.object_id, d.page)?,
            WorldEvent::DialogPage(d) if matches!(self.state, State::Brokering { .. }) => self.on_broker_page(s, d.object_id, d.page)?,
            WorldEvent::DialogPage(d) if matches!(self.state, State::Training { .. }) => self.on_master_page(s, d.object_id)?,
            WorldEvent::DialogPage(d) if matches!(self.state, State::Shopping { stage: ShopStage::Dialog, .. }) => {
                if let State::Shopping { object_id, stage, since, .. } = &mut self.state {
                    if d.object_id == *object_id && d.page != 0 {
                        s.send(cm::dialog_select(*object_id, dialog_action::BUY, 0, d.page, 0))?;
                        *stage = ShopStage::List;
                        *since = Instant::now();
                    }
                }
            }
            WorldEvent::DialogPage(d) if matches!(self.state, State::Hopping { .. }) => {
                // the portal's "you may not" (a quest, title or rank it wants)
                if matches!(self.state, State::Hopping { object_id, hop: Hop::Portal { .. }, .. } if object_id == d.object_id) && d.page == instance::PAGE_NO_RIGHT {
                    self.door_refused("no right", Duration::from_secs(60 * 60), false);
                }
                if let State::Hopping { object_id, hop, asked, .. } = &mut self.state {
                    if d.object_id == *object_id && d.page != 0 && !*asked {
                        // teleporter: "flight and teleport" opens its map; portal: its button
                        let action = match hop {
                            Hop::Teleporter { .. } => Some(dialog_action::AIRLINE_SERVICE),
                            Hop::Portal { dialog } => *dialog,
                        };
                        if let Some(action) = action {
                            s.send(cm::dialog_select(*object_id, action, 0, d.page, 0))?;
                            *asked = true;
                        }
                    }
                }
            }
            WorldEvent::TeleportMap { npc } => {
                if let State::Hopping { object_id, hop: Hop::Teleporter { loc_id }, .. } = self.state {
                    if object_id == npc {
                        debug!(npc, loc_id, "teleport select");
                        s.send(cm::teleport_select(npc, loc_id as u16))?;
                    }
                }
            }
            WorldEvent::TeleportStarted => {
                self.on_escape_teleport();
                // retail answers when the animation has played (`FUN_1014d100` case 1)
                self.state = State::Teleporting { until: Instant::now() + Duration::from_millis(2500) };
            }
            WorldEvent::Craft(action) => self.on_craft(action),
            WorldEvent::Gather(action) => {
                if let State::Gathering { object_id, quest, .. } = self.state {
                    match action {
                        6 => {
                            debug!(quest, "gathered");
                            Stats::inc(&self.stats.gathers);
                            if quest == 0 {
                                self.skill_gather_over(object_id);
                            }
                            self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
                        }
                        // someone else is gathering it (groups go for the same plant): another one
                        8 => {
                            self.used.insert(object_id, Instant::now());
                            self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
                        }
                        5 | 7 => {
                            debug!(action, quest, "gathering over without an item");
                            if let Some(b) = self.brain.as_mut().filter(|_| quest != 0) {
                                b.failed(quest, "gathering failed");
                            }
                            self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
                        }
                        // still going (a low skill takes over 30 s, an update every 2.5 s)
                        _ => {
                            if let State::Gathering { since, .. } = &mut self.state {
                                *since = Instant::now();
                            }
                        }
                    }
                }
            }
            WorldEvent::ItemUse { cast_ms, .. } => {
                if let State::Using { until, .. } = &mut self.state {
                    *until = Instant::now() + Duration::from_millis(cast_ms as u64 + 1500);
                }
            }
            WorldEvent::Windstream { state, success } => self.on_windstream(s, state, success)?,
            ev @ WorldEvent::DialogPage(_) if self.movie.is_some() && matches!(self.state, State::Talking(_)) => {
                // retail shows the page once the cutscene is over
                self.movie_page = Some(ev);
            }
            // an item we used offers its quest (`item_quest_step`): yes
            WorldEvent::DialogPage(d) if offered_by_item(&self.state, &d) => {
                s.send(cm::dialog_select(0, dialog_action::QUEST_ACCEPT_1, 1, d.page, d.quest_id))?;
                if let State::Using { until, .. } = &mut self.state {
                    *until = Instant::now() + Duration::from_secs(3);
                }
            }
            WorldEvent::DialogPage(d) => {
                let items = self.inventory_total();
                let switch = match &self.state {
                    State::Talking(run) if run.switches_quest(&d) => Some(self.quest_talk(d.quest_id, run.npc)),
                    _ => None,
                };
                let world = &self.world;
                if let State::Talking(run) = &mut self.state {
                    if let Some(t) = switch {
                        run.switch_quest(d.quest_id, t);
                    }
                    if items != run.items {
                        run.items = items;
                        run.on_item();
                    }
                    let status = |q: u32| world.quest(q).map(|e| e.status).unwrap_or(quest_status::NONE);
                    let step = run.on_page(d, &status);
                    self.talk_step(s, step)?;
                }
            }
            WorldEvent::QuestChanged(q, before) => {
                let name = self.brain.as_ref().map(|b| b.name(q.quest_id).to_string()).unwrap_or_default();
                info!(quest = q.quest_id, name, status = q.status, var0 = q.var(0), vars = q.vars, "quest update");
                // getting something done: not trapped (a quest dropped or given up is no way out:
                // 529 on 2026-11-27 lost its "landed" clock to a work order it let go)
                if q.status != quest_status::NONE {
                    self.trap.progress();
                }
                Stats::inc(&self.stats.quest_updates);
                self.pace_quest(q.quest_id, q.status, before.is_none());
                if q.status == quest_status::COMPLETE {
                    Stats::inc(&self.stats.quests_done);
                    self.on_quest_done(q.quest_id);
                    // errands may go further now (`bags::ERRAND_WINDOW`)
                    self.bags.quest_done_at = Some(Instant::now());
                }
                if let Some(b) = self.brain.as_mut() {
                    b.progressed(&q, before.as_ref());
                    // a talk's own advance is counted when the talk is over (`talk_step`)
                    let talking = matches!(&self.state, State::Talking(run) if run.quest == q.quest_id);
                    if !talking || q.status != quest_status::START {
                        b.advanced_otherwise(q.quest_id);
                    }
                }
                self.note_instance_run(&q);
                match &mut self.state {
                    State::Talking(run) => run.on_quest(&q),
                    State::Using { quest, .. } if *quest == q.quest_id => {
                        self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
                    }
                    _ => {}
                }
            }
            WorldEvent::UseBar { target, time_ms } => {
                let now = Instant::now();
                match (&mut self.state, time_ms) {
                    // talking to a quest object starts its use bar instead of a dialog: stand still
                    (State::Talking(run), Some(ms)) if run.object_id == target => {
                        debug!(quest = run.quest, target, ms, "use bar");
                        let quest = run.quest;
                        if let (Some(b), Some(n)) = (self.brain.as_mut(), self.world.npcs.get(&target)) {
                            b.object_used(&self.world, quest, target, n.position);
                        }
                        let items = self.inventory_total();
                        self.state = State::Using { quest, until: now + Duration::from_millis(ms as u64 + 1500), items, starts: false };
                    }
                    (State::Using { until, .. }, Some(ms)) => *until = now + Duration::from_millis(ms as u64 + 1500),
                    // portal use bar: the teleport follows
                    (State::Hopping { since, .. }, Some(ms)) => *since = now + Duration::from_millis(ms as u64),
                    // bar over: the quest update follows right away, if any
                    (State::Using { until, .. }, None) => *until = (*until).min(now + Duration::from_millis(1500)),
                    _ => {}
                }
            }
            WorldEvent::LootAvailable(_) | WorldEvent::HpChanged => {}
            WorldEvent::RollOffered(offer) => self.on_roll_offered(offer),
            WorldEvent::RollEnded { corpse, item_id, won, passed } => self.on_roll_ended(corpse, item_id, won, passed),
            WorldEvent::SiegeChanged(id) => {
                if let Some(l) = self.world.sieges.get(&id) {
                    debug!(id, race = l.race, vulnerable = l.vulnerable, "siege location changed");
                }
            }
        }
        Ok(())
    }

    /// Carries out a dialog step; when the conversation is over, closes the window and tells the
    /// planner whether the NPC helped.
    fn talk_step(&mut self, s: &Session, step: TalkStep) -> Result<(), ClientError> {
        match step {
            TalkStep::Send(p) => s.send(p)?,
            TalkStep::Wait => {}
            TalkStep::Done => {
                let State::Talking(run) = std::mem::replace(&mut self.state, State::Idle { until: Instant::now() + Duration::from_millis(700) })
                else {
                    return Ok(());
                };
                if self.world.dialog.is_some_and(|d| d.object_id == run.object_id) {
                    s.send(cm::close_dialog(run.object_id))?;
                    self.world.dialog = None;
                }
                debug!(quest = run.quest, npc = run.npc, progressed = run.progressed, "talk over");
                if let Some(b) = self.brain.as_mut() {
                    if run.progressed {
                        b.talk_advanced(run.quest, run.npc);
                        b.talk_ended(&self.world, run.quest, run.npc);
                    } else {
                        b.npc_useless(&self.world, run.quest, run.npc);
                    }
                }
            }
        }
        Ok(())
    }

    /// Counts a kill made for a quest kill task; shelves the quest after `USELESS_KILLS` kills
    /// that changed nothing.
    fn watch_kill(&mut self, id: u32) {
        let Some(Task::Kill { quest, npcs }) = &self.quest_task else { return };
        let quest = *quest;
        // (something else that attacked us on the way says nothing)
        if !self.world.npcs.get(&id).is_some_and(|n| npcs.contains(&n.info.template_id)) {
            return;
        }
        // kills the quest counts itself, no item to drop: loot is no progress (14013, 2026-12-28)
        let counts_only = self.brain.as_ref().is_some_and(|b| {
            let monsters = b.quest_monsters(quest);
            npcs.iter().all(|n| monsters.contains(n)) && !b.data().quests.get(quest).is_some_and(|t| t.drops.iter().any(|d| npcs.contains(&d.npc)))
        });
        let state = self.world.quest(quest).map(|q| (q.status, q.vars)).unwrap_or_default();
        let inv = if counts_only { 0 } else { self.inventory_total() };
        match &mut self.kill_watch {
            Some((q, st, i, n)) if *q == quest && *st == state && *i == inv => {
                *n += 1;
                if *n >= USELESS_KILLS {
                    if let Some(b) = self.brain.as_mut() {
                        b.shelve(quest, "kills don't count");
                    }
                    self.kill_watch = None;
                }
            }
            w => *w = Some((quest, state, inv, 0)),
        }
    }

    fn inventory_total(&self) -> u64 {
        self.world.inventory.values().map(|(_, n)| n).sum()
    }

    /// Targets a monster and walks into fighting range, drawing the weapon on the way.
    /// Gets an Aethertech into its mech (the toggle skill Embark: standing still, a KEYBLADE in
    /// hand) when it isn't in. True when the cast went out (the caller waits for it).
    fn mount_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let mp = self.world.stats.mp;
        let Some(choice) = self.skills.as_ref().and_then(|b| b.mount_choice(mp)) else {
            return Ok(false);
        };
        self.stop_moving(s)?;
        self.stand_up(s)?;
        info!(skill = choice.skill_id, name = choice.name, "mech: getting in");
        s.send(cm::cast_spell(choice.skill_id, choice.level, self.world.me, 0))?;
        if let Some(book) = self.skills.as_mut() {
            book.on_sent(&choice);
        }
        Stats::inc(&self.stats.casts);
        self.state = State::Idle { until: Instant::now() + Duration::from_millis(choice.cast_ms as u64 + 1200) };
        Ok(true)
    }

    fn engage(&mut self, s: &Session, id: u32, pos: Position) -> Result<(), ClientError> {
        // a player: fight only when `--pvp` allows it and the odds do, else run
        if !self.pvp_gate(s, id)? {
            return Ok(());
        }
        // elites and bosses: with the party, gathered and rested, or not at all
        match self.pull_gate(id, pos) {
            pulls::Pull::Go => self.trap.busy(),
            // near it, out of its reach, sitting until rested: the party's puller starts it
            pulls::Pull::Wait => return self.hold_for_pull(s, pos),
            pulls::Pull::Skip => {
                // (the blacklist runs BLACKLIST_FOR; a fight that comes to us is joined anyway)
                self.blacklist.insert(id, Instant::now());
                self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
                return Ok(());
            }
        }
        // an Aethertech fights from its mech (most of its skills work only in there)
        if self.mount_step(s)? {
            return Ok(());
        }
        debug!(target = id, "hunting");
        self.holding_ground = None;
        self.pulled = None;
        // (the same one again much later is a new fight)
        self.opened = self.opened.filter(|(t, at)| *t == id && at.elapsed() < TARGET_TIMEOUT);
        if self.world.npcs.get(&id).is_some_and(|n| n.info.player) {
            info!(player = id, hp = self.world.hp_percent(), attacked = self.fighting_us(id), "fighting a player");
            Stats::inc(&self.stats.pvp_fights);
        }
        self.stand_up(s)?;
        self.pace.fight_started(id, Instant::now());
        self.fight = None;
        s.send(cm::target_select(id, false))?;
        // (healers keep their distance from elites and bosses)
        let engage = self.engage_range_for(id);
        let moving = pos.distance_2d(&self.world.position) > engage + 0.1;
        // one of a pack: from where the others' aggro ranges don't reach, so it comes alone (not
        // one already at us: its pack is coming anyway)
        // (nor in a siege: there we come as a force, and the point may be a floor above)
        let pull = if self.fighting_us(id) || self.siege_target(id) { None } else { self.pull_point(id, engage) };
        match pull {
            Some(at) => {
                debug!(target = id, ?at, "pulling it out of its pack from here");
                self.pulled = Some(id);
                let listed = self.blacklist.contains_key(&id);
                self.move_to(s, at, 0.5, Goal::Attack(id))?;
                // the stand point can be a piece of navmesh of its own (a door frame's foot in the
                // Triniel arena, 2026-11-28): the plain approach then
                if matches!(self.state, State::Idle { .. }) {
                    debug!(target = id, ?at, "no way to the pull point: going at it directly");
                    self.pulled = None;
                    if !listed {
                        self.blacklist.remove(&id);
                    }
                    self.move_to(s, pos, engage, Goal::Attack(id))?;
                }
            }
            // (a tough one: beside the others, not on top of them)
            None => match self.spread_spot(id, pos, engage) {
                Some(at) => {
                    self.move_to(s, at, 0.5, Goal::Attack(id))?;
                    if matches!(self.state, State::Idle { .. }) {
                        self.blacklist.remove(&id);
                        self.move_to(s, pos, engage, Goal::Attack(id))?;
                    }
                }
                None => self.move_to(s, pos, engage, Goal::Attack(id))?,
            },
        }
        if !matches!(self.state, State::Moving { goal: Goal::Attack(_), .. }) {
            return Ok(()); // unreachable
        }
        // retail draws the weapon as soon as it engages, so it comes out while running in
        self.draw_weapon(s, moving)
    }

    /// Goes towards whatever a location says: a visible object (`at_object` builds the goal), a
    /// spawn spot, or the teleporter/portal on the way to another map. Returns false if no move
    /// started.
    fn go(&mut self, s: &Session, brain: &Brain, quest: u32, npc: u32, loc: Location, at_object: impl FnOnce(u32) -> (Goal, f32)) -> Result<bool, ClientError> {
        match loc {
            Location::Visible { object_id, position } => {
                let (goal, short) = at_object(object_id);
                self.move_to(s, position, short, goal)?;
            }
            Location::Spot(p) => self.move_to(s, p, 2.0, Goal::Reach { quest, npc: Some(npc) })?,
            Location::Travel { npc, hop } => {
                let (hop_npc, hop) = self.nearest_way(brain, npc, hop);
                let at = match brain.locate(&self.world, hop_npc) {
                    Some(Location::Visible { object_id, position }) => {
                        debug!(quest, hop_npc, ?hop, "travelling");
                        self.move_to(s, position, 1.5, Goal::Hop { object_id, hop, quest })?;
                        position
                    }
                    Some(Location::Spot(p)) => {
                        self.move_to(s, p, 2.0, Goal::Reach { quest, npc: None })?;
                        p
                    }
                    _ => return Ok(false),
                };
                // (2026-12-26: the far NPC was given up on for it, for good; 502 lost 39 quests on one
                // island)
                if !self.on_the_way() && !self.dares.refused {
                    self.way_shut = Some((hop_npc, at));
                }
            }
        }
        Ok(self.on_the_way())
    }

    /// Of the teleporters and portals that do the same as `hop` from `npc`, the nearest we can walk
    /// to; that one when there is no other, or no walk to any (`move_to` knows more ways).
    /// 2026-12-24: 556 stood 18 m from Kromede's Trial's exit and tried only the other one, in the
    /// treasury, until it was logged out.
    fn nearest_way(&mut self, brain: &Brain, npc: u32, hop: Hop) -> (u32, Hop) {
        if self.world.flying || brain.same_ways(&self.world, npc, hop).len() < 2 {
            return (npc, hop);
        }
        self.way_in_reach(brain, npc, hop).unwrap_or((npc, hop))
    }

    /// The nearest of those that we can walk to, if any.
    fn way_in_reach(&mut self, brain: &Brain, npc: u32, hop: Hop) -> Option<(u32, Hop)> {
        let nav = self.nav_map()?;
        let from = self.world.position;
        brain.same_ways(&self.world, npc, hop).into_iter().take(WAYS_TRIED).find(|(_, at)| self.walk_to_npc(&nav, from, *at)).map(|(way, _)| way)
    }

    /// Whether an NPC at `at` can be walked up to from `from`.
    fn walk_to_npc(&mut self, nav: &NavMap, from: Position, at: Position) -> bool {
        let direct = nav.find_path([from.x, from.y, from.z], [at.x, at.y, at.z]);
        if direct.is_some_and(|path| !self.route_blocked(from, &path)) {
            return true;
        }
        within_reach(nav, from, at, NPC_REACH).is_some_and(|path| !self.route_blocked(from, &path))
    }

    /// Starts on a quest task. Returns false if there was nothing to do for it right now.
    fn do_task(&mut self, s: &Session, brain: &mut Brain, task: Task) -> Result<bool, ClientError> {
        let now = Instant::now();
        // (only a walk of this task counts)
        self.dares.clear();
        self.no_way_there = false;
        self.way_shut = None;
        self.no_way_at = None;
        self.visiting = None;
        if self.quest_task.as_ref() != Some(&task) {
            info!(quest = task.quest(), name = brain.name(task.quest()), ?task, "quest task");
        }
        self.quest_task = Some(task.clone());
        self.working_on = task.quest();
        match task {
            Task::Report { quest } => {
                // quest journal "report": no NPC needed
                s.send(cm::dialog_select(self.world.me, dialog_action::SELECTED_QUEST_AUTO_REWARD, 0, 0, quest))?;
                brain.reported(&self.world, quest);
                self.state = State::Idle { until: now + Duration::from_secs(2) };
            }
            Task::Talk { quest, npc, .. } => {
                let loc = brain.locate_for(&self.world, quest, npc);
                let at = loc.as_ref().and_then(Location::position);
                let started = match loc {
                    Some(loc) => self.go(s, brain, quest, npc, loc, |object_id| (Goal::Talk { object_id, npc, quest }, 1.5))?,
                    None => false,
                };
                if !started && (self.dares.refused || self.way_shut.is_some()) {
                    return Ok(false);
                }
                if !started {
                    // not there and no way there: another spot of the NPC first (move_to_at can't
                    // tell the brain, it is taken out while we are here, TODO 34.13)
                    if !at.is_some_and(|at| brain.spot_unreachable(&self.world, npc, at)) {
                        brain.npc_useless(&self.world, quest, npc);
                    }
                    return Ok(false);
                }
            }
            Task::Approach { quest, npc } => {
                let loc = brain.locate(&self.world, npc);
                let at = loc.as_ref().and_then(Location::position);
                let started = match loc {
                    Some(loc) => self.go(s, brain, quest, npc, loc, |_| (Goal::Approach { quest, npc }, 2.0))?,
                    None => false,
                };
                if !started && (self.dares.refused || self.way_shut.is_some()) {
                    return Ok(false);
                }
                if !started {
                    if !at.is_some_and(|at| brain.spot_unreachable(&self.world, npc, at)) {
                        brain.npc_useless(&self.world, quest, npc);
                    }
                    return Ok(false);
                }
            }
            Task::Kill { quest, npcs } => {
                if let Some((to, _)) = brain.lure_spot(&self.world, quest) {
                    return self.lure_task(s, brain, quest, &npcs, to);
                }
                let max_level = self.my_level().saturating_add(2);
                let risk = self.risk_to_avoid(brain, &npcs);
                // a solo instance is small and what is in it is all ours: every target in it, not
                // just those near (2026-11-28: the Triniel arena's three spirits behind door 1, 80 m
                // off, never tried again, and the instance was called cleared with them in it)
                let solo = brain.data().travel.solo_instance(self.world.world_id);
                let radius = if solo { SOLO_INSTANCE_RADIUS } else { 60.0 };
                if solo {
                    self.remember_targets(&npcs);
                }
                let target = self
                    .world
                    .best_target(&npcs, radius, &|n| {
                        n.info.is_attackable() && !n.dead && n.hp_percent > 0 && n.info.level <= max_level && !self.blacklisted(n.info.object_id) && !self.too_many_at(n.info.object_id) && !risk.as_ref().is_some_and(|r| r.too_much(&n.position) && !self.fighting_us(n.info.object_id))
                    })
                    .map(|n| (n.info.object_id, n.position));
                if let Some((id, pos)) = target {
                    self.engage(s, id, pos)?;
                    return Ok(true);
                }
                // only targets we gave up on are in sight: without them the quest can't go on,
                // so try them again soon rather than shelve it (and leave its instance)
                let blacklisted = self
                    .world
                    .best_target(&npcs, radius, &|n| {
                        n.info.is_attackable()
                            && !n.dead
                            && n.hp_percent > 0
                            && n.info.level <= max_level
                            && self.quest_target_retries.get(&n.info.object_id).is_none_or(|r| *r < QUEST_TARGET_RETRIES)
                    })
                    .map(|n| (n.info.object_id, n.position));
                let Some((id, pos)) = blacklisted else { return self.go_to_spawns(s, brain, quest, &npcs) };
                // spawn spots not checked yet before those: they may be out of reach where they are
                // (2026-11-27, 2947 on its arena timer: three monsters behind a closed door tried
                // three times each for two minutes, the door on the way to the next spot opened after)
                if self.unvisited_spot(brain, &npcs).is_some() && self.go_to_spawns(s, brain, quest, &npcs)? {
                    return Ok(true);
                }
                if self.blacklist.get(&id).is_some_and(|t| t.elapsed() < QUEST_TARGET_RETRY) {
                    self.state = State::Idle { until: now + Duration::from_secs(2) };
                    return Ok(true);
                }
                let tries = self.quest_target_retries.entry(id).or_insert(0);
                *tries += 1;
                debug!(quest, target = id, try_no = *tries, "trying a blacklisted quest target again");
                self.blacklist.remove(&id);
                self.engage(s, id, pos)?;
            }
            Task::Grind { npcs, at } => {
                // one level above us at most: hunting should be safe
                let max_level = self.my_level().saturating_add(1);
                let risk = self.fight_risk();
                // (not a failure at the spot itself: `Brain::failed` leaves it alone for a while)
                if risk.as_ref().is_some_and(|r| r.deadly(&at)) {
                    debug!(?at, "too dangerous a spot to hunt at");
                    return Ok(false);
                }
                let fair = |n: &aion_client::world::Npc| {
                    n.info.is_attackable() && !n.dead && n.hp_percent > 0 && n.info.level <= max_level && !self.blacklisted(n.info.object_id) && !self.too_many_at(n.info.object_id) && !self.too_risky(&risk, n)
                };
                // (those that stand apart first)
                let target = self
                    .world
                    .best_target(&npcs, 60.0, &|n| fair(n) && !risk.as_ref().is_some_and(|r| r.too_much(&n.position)))
                    .or_else(|| self.world.best_target(&npcs, 60.0, &fair))
                    .map(|n| (n.info.object_id, n.position));
                if let Some((id, pos)) = target {
                    self.engage(s, id, pos)?;
                    return Ok(true);
                }
                if self.world.position.distance_2d(&at) > GRIND_REACH {
                    self.move_to(s, at, 5.0, Goal::Reach { quest: 0, npc: None })?;
                    return Ok(self.on_the_way());
                }
                // at the spot with nothing in sight: its spawn points, one after the other
                return self.go_to_spawns(s, brain, 0, &npcs);
            }
            Task::Use { quest, npcs } => {
                self.used.retain(|_, t| t.elapsed() < Duration::from_secs(60));
                let used = &self.used;
                let object = self
                    .world
                    .nearest_with_template(&npcs, 80.0, &|n| !n.dead && !used.contains_key(&n.info.object_id))
                    .map(|n| (n.info.object_id, n.position));
                if let Some((object_id, pos)) = object {
                    self.move_to(s, pos, 1.0, Goal::Use { object_id, quest })?;
                    if !self.on_the_way() {
                        self.used.insert(object_id, now);
                        return Ok(false);
                    }
                } else {
                    return self.go_to_spawns(s, brain, quest, &npcs);
                }
            }
            Task::Gather { quest, npcs } => {
                let npcs: Vec<u32> = npcs.iter().copied().filter(|t| !self.cant_gather.contains(t)).collect();
                self.used.retain(|_, t| t.elapsed() < Duration::from_secs(60));
                let me = self.world.position;
                let object = self
                    .world
                    .gatherables
                    .iter()
                    .filter(|(id, (t, _))| npcs.contains(t) && !self.used.contains_key(id))
                    .map(|(id, (_, p))| (*id, *p))
                    .min_by(|a, b| a.1.distance(&me).total_cmp(&b.1.distance(&me)));
                if let Some((object_id, pos)) = object {
                    // a node in the air (aether): Daevas fly up to it
                    if self.is_daeva() && self.in_the_air(pos) {
                        if self.fly_up_to_node(s, object_id, pos, quest)? {
                            return Ok(true);
                        }
                        self.used.insert(object_id, now);
                        return Ok(false);
                    }
                    self.move_to(s, pos, 1.0, Goal::Gather { object_id, quest })?;
                    if !self.on_the_way() {
                        self.used.insert(object_id, now);
                        return Ok(false);
                    }
                } else {
                    return self.go_to_spawns(s, brain, quest, &npcs);
                }
            }
            Task::Craft { quest, recipe } => {
                let Some(tool) = crafting::tool_of(brain.data(), recipe) else { return Ok(false) };
                let started = match brain.locate(&self.world, tool) {
                    Some(loc) => self.go(s, brain, quest, tool, loc, |object_id| (Goal::Craft { object_id, quest, recipe }, 2.0))?,
                    None => false,
                };
                if !started {
                    return Ok(false);
                }
            }
            Task::UseItem { quest, item } => {
                brain.item_used(&self.world, quest, item);
                let Some(object_id) = self.world.inventory.iter().find(|(_, (id, n))| *id == item && *n > 0).map(|(o, _)| *o) else {
                    return Ok(false);
                };
                s.send(cm::use_item(object_id))?;
                self.state = State::Using { quest, until: now + Duration::from_secs(6), items: self.inventory_total(), starts: false };
            }
            Task::EquipItem { quest, item } => {
                brain.item_used(&self.world, quest, item);
                let Some(object_id) = self.world.inventory.iter().find(|(o, (id, n))| *id == item && *n > 0 && !self.world.equipped.contains_key(o)).map(|(o, _)| *o)
                else {
                    return Ok(false);
                };
                // a quest stigma: the first free stigma slot (the quest opens one)
                let bit = self.free_stigma_slots().first().copied().unwrap_or(aion_data::slot::STIGMAS[0]);
                info!(quest, item, slot = bit, "equipping a quest item");
                self.stop_moving(s)?;
                s.send(cm::equip_item(object_id, bit))?;
                self.gear.pending = Some((object_id, bit, now));
                self.state = State::Idle { until: now + Duration::from_millis(1500) };
            }
            Task::Buy { quest, item, count, npcs } => {
                let Some(npc) = brain.nearest_npc(&self.world, &[&npcs], &[]) else { return Ok(false) };
                let started = match brain.locate(&self.world, npc) {
                    Some(loc) => self.go(s, brain, quest, npc, loc, |object_id| (Goal::Buy { object_id, quest, item, count }, 1.5))?,
                    None => false,
                };
                if !started {
                    if !self.dares.refused && self.way_shut.is_none() {
                        brain.npc_useless(&self.world, quest, npc);
                    }
                    return Ok(false);
                }
            }
            Task::Travel { quest, npc, hop } => {
                if !self.go(s, brain, quest, npc, Location::Travel { npc, hop }, |object_id| (Goal::Hop { object_id, hop, quest }, 1.5))? {
                    return Ok(false);
                }
            }
            Task::Visit { quest, zone, at } => {
                let at = brain.data().quests.zones.get(&zone).and_then(|z| self.zone_ground(z)).unwrap_or(at);
                self.move_to(s, at, 0.0, Goal::Reach { quest, npc: None })?;
                if !self.on_the_way() {
                    // (no way there: another zone next time)
                    if !self.dares.refused {
                        brain.visited(&self.world, quest, &zone);
                    }
                    return Ok(false);
                }
                self.visiting = Some((quest, zone));
            }
            Task::CastSkill { quest, skill, npcs } => {
                brain.skill_cast(&self.world, quest, skill);
                let target = self.world.nearest_with_template(&npcs, 25.0, &|n| !n.dead).map(|n| n.info.object_id).unwrap_or(self.world.me);
                debug!(quest, skill, target, "quest skill");
                s.send(cm::cast_spell(skill as u16, 1, target, 0))?;
                self.state = State::Idle { until: now + Duration::from_secs(3) };
            }
            Task::Escort { quest, to } => {
                if self.world.position.distance_2d(&to) <= ESCORT_END {
                    // the server looks every second whether the follower is here
                    brain.escort_waited(&self.world, quest);
                    self.state = State::Idle { until: now + Duration::from_secs(2) };
                    return Ok(true);
                }
                // (slower than running: no flight transport on the way either, `move_to_at`)
                self.move_to_at(s, to, 0.0, Goal::Reach { quest, npc: None }, Some(ESCORT_SPEED))?;
                if !self.on_the_way() {
                    brain.escort_given_up(&self.world, quest);
                    return Ok(false);
                }
            }
            Task::Rings { quest, rings } => {
                // just landed: wait out the few seconds rather than wander off hunting (a ring
                // run is on a timer; 2026-11-29 that cost 20-30 s per try)
                if self.is_daeva() && !self.world.flying && now < self.fly_ready_at {
                    info!(quest, wait_ms = (self.fly_ready_at - now).as_millis() as u64, "rings: waiting to take off");
                    self.state = State::Idle { until: self.fly_ready_at };
                    return Ok(true);
                }
                if !self.can_take_off() {
                    return Ok(false);
                }
                brain.rings_flown(&self.world, quest);
                // take off, then straight through every ring along its axis
                let corners: Vec<Position> = rings
                    .iter()
                    .flat_map(|(c, n)| {
                        let p = |k: f32| Position { x: c[0] + n[0] * k, y: c[1] + n[1] * k, z: c[2] + n[2] * k, heading: 0 };
                        [p(-8.0), p(8.0)]
                    })
                    .collect();
                self.take_off(s, corners, Goal::Rings { quest })?;
            }
            Task::Windstream { quest, id } => {
                if !self.can_take_off() {
                    return Ok(false);
                }
                brain.windstream_ridden(&self.world, quest, id);
                let Some(path) = brain.data().travel.flypath(id) else { return Ok(false) };
                let entry = path.windstream.iter().position(|p| p.entry).unwrap_or(0);
                let p = path.windstream.get(entry).copied();
                let Some(p) = p else { return Ok(false) };
                self.take_off(s, vec![Position { x: p.x, y: p.y, z: p.z, heading: 0 }], Goal::WindEntry { quest, id })?;
            }
        }
        Ok(true)
    }

    /// No target in sight: walk to an unchecked spawn spot here, or travel to a map they spawn on.
    fn go_to_spawns(&mut self, s: &Session, brain: &mut Brain, quest: u32, npcs: &[u32]) -> Result<bool, ClientError> {
        let now = Instant::now();
        // (a spot with a dangerous way: another one, if they spawn elsewhere too)
        for _ in 0..3 {
            let Some(spot) = self.unvisited_spot(brain, npcs) else { break };
            self.move_to(s, spot, 3.0, Goal::Reach { quest, npc: None })?;
            if self.on_the_way() {
                return Ok(true);
            }
            self.visited_spots.push((spot, now)); // unreachable: try another spot next time
            if !self.dares.refused {
                self.no_way_there = self.unvisited_spot(brain, npcs).is_none();
                return Ok(false);
            }
        }
        if self.dares.refused {
            return Ok(false);
        }
        let here = npcs.iter().any(|&n| brain.data().quests.spots(n, self.world.world_id).next().is_some());
        if here {
            // every spot checked: wait for respawns. Not in a solo instance: nothing comes back
            // there until the server destroys it (2026-11-27: back into the Triniel arena for 2947
            // within 10 min, bots walked between empty spots for the whole four-minute timer)
            let map = self.world.world_id;
            if quest != 0 && brain.data().travel.solo_instance(map) {
                // not while targets seen in here may still be alive where we saw them last (out of
                // sight now: the server forgets them for us)
                while let Some((id, at)) = self.unsought_target() {
                    debug!(quest, target = id, ?at, "a target seen in here may still be about: going where it was");
                    self.move_to(s, at, 3.0, Goal::Reach { quest, npc: None })?;
                    if self.on_the_way() {
                        // (not looked at yet)
                        if self.waits_for_turn() {
                            self.seen_targets.entry(id).and_modify(|e| e.2 = false);
                        }
                        return Ok(true);
                    }
                }
                info!(quest, map, "every spawn spot of this instance checked, nothing left: not back in until it is gone");
                let gone = Duration::from_secs(INSTANCE_DESTROY_WAIT);
                brain.refuse_instance(map, gone);
                brain.hold(quest, "instance cleared", gone);
            }
            self.visited_spots.clear();
            return Ok(false);
        }
        let maps: Vec<u32> = npcs.iter().flat_map(|n| brain.data().quests.spawns.get(n).into_iter().flatten().map(|s| s.map_id)).collect();
        match brain.route(&self.world, &maps) {
            Some((npc, hop)) => self.go(s, brain, quest, npc, Location::Travel { npc, hop }, |object_id| (Goal::Hop { object_id, hop, quest }, 1.5)),
            None => Ok(false),
        }
    }

    /// Notes the living targets of `npcs` in sight (in a solo instance: `seen_targets`).
    fn remember_targets(&mut self, npcs: &[u32]) {
        let map = self.world.world_id;
        self.seen_targets.retain(|id, (m, _, _)| *m == map && !self.world.npcs.get(id).is_some_and(|n| n.dead || n.hp_percent == 0));
        for n in self.world.npcs.values().filter(|n| npcs.contains(&n.info.template_id) && !n.dead && n.hp_percent > 0) {
            let e = self.seen_targets.entry(n.info.object_id).or_insert((map, n.position, false));
            e.1 = n.position;
        }
    }

    /// The nearest target seen alive on this map, out of sight now, whose last place we haven't
    /// looked at yet; marked as looked at.
    fn unsought_target(&mut self) -> Option<(u32, Position)> {
        let (map, me) = (self.world.world_id, self.world.position);
        let (id, at) = self
            .seen_targets
            .iter()
            .filter(|(id, (m, _, sought))| *m == map && !*sought && !self.world.npcs.contains_key(id))
            .map(|(id, (_, p, _))| (*id, *p))
            .min_by(|a, b| a.1.distance(&me).total_cmp(&b.1.distance(&me)))?;
        if let Some(e) = self.seen_targets.get_mut(&id) {
            e.2 = true;
        }
        Some((id, at))
    }

    /// Nearest spawn spot of any of `npcs` not checked recently, those too dangerous to fight at last.
    fn unvisited_spot(&mut self, brain: &Brain, npcs: &[u32]) -> Option<Position> {
        self.visited_spots.retain(|(_, t)| t.elapsed() < SPOT_MEMORY);
        let me = self.world.position;
        let risk = self.fight_risk();
        let much = |p: &Position| risk.as_ref().is_some_and(|r| r.too_much(p));
        npcs.iter()
            .flat_map(|&n| brain.data().quests.spots(n, self.world.world_id))
            .map(|s| Position { x: s.x, y: s.y, z: s.z, heading: 0 })
            .filter(|p| !brain.no_way_to(self.world.world_id, p))
            .filter(|p| p.distance_2d(&me) > 10.0 && !self.visited_spots.iter().any(|(v, _)| v.distance_2d(p) < 15.0))
            .map(|p| (much(&p), p))
            .min_by(|a, b| a.0.cmp(&b.0).then(a.1.distance(&me).total_cmp(&b.1.distance(&me))))
            .map(|(_, p)| p)
    }

    /// SM_WINDSTREAM answers (see [`WindstreamRun`]).
    fn on_windstream(&mut self, s: &Session, state: u32, success: bool) -> Result<(), ClientError> {
        use aion_proto::game::cm::windstream_state as ws;
        let State::Windstream(run) = &mut self.state else { return Ok(()) };
        let now = Instant::now();
        match (run.stage, state) {
            (WindStage::Entering, ws::ENTER) if success => {
                s.send(cm::windstream(run.id, run.entry_ms, ws::ENTERED))?;
                run.stage = WindStage::Riding;
                run.started = now;
                run.last_update = now;
                run.progress = run.entry_ms;
            }
            (WindStage::Leaving, ws::LEAVE) if success => {
                s.send(cm::windstream(run.id, run.progress, ws::LEFT))?;
                let (x, y, z) = run.path.position_at(run.progress);
                let quest = run.quest;
                // fall to the ground below the exit
                let ground = self.nav_map().and_then(|n| n.ground_z(x, y, z - 5.0)).unwrap_or(z);
                self.world.position = Position { x, y, z: ground, heading: self.world.position.heading };
                s.send(cm::move_packet(&self.world.position, move_type::STOP, None))?;
                info!(quest, "left windstream");
                self.state = State::Idle { until: now + Duration::from_secs(1) };
            }
            (_, _) if !success => {
                warn!(state, "windstream refused");
                let quest = run.quest;
                if let Some(b) = self.brain.as_mut() {
                    b.failed(quest, "windstream refused");
                }
                s.send(cm::emotion(emotion_type::LAND))?;
                self.state = State::Idle { until: now + Duration::from_secs(1) };
            }
            _ => {}
        }
        Ok(())
    }

    /// `step`, and a line in the log when it took long.
    async fn timed_step(&mut self, s: &mut Session) -> Result<(), ClientError> {
        let (started, before) = (Instant::now(), self.state.doing());
        self.step(s).await?;
        let took = started.elapsed();
        if took >= SLOW_TURN {
            warn!(ms = took.as_millis() as u64, before, after = self.state.doing(), "a slow turn");
        }
        Ok(())
    }

    /// Others search for a way just now: idle until it is our turn, when the next step asks for the same way again. Counts
    /// as on the way (`on_the_way`), the goal isn't out of reach.
    fn wait_for_turn(&mut self, s: &Session, goal: &Goal) -> Result<(), ClientError> {
        self.stop_moving(s)?;
        // (a node by the way isn't worth a wait: as good as out of reach)
        if matches!(goal, Goal::Gather { quest: 0, .. }) {
            self.turn.over(false);
            self.state = State::Idle { until: Instant::now() };
            return Ok(());
        }
        self.idle_for_turn();
        Ok(())
    }

    fn idle_for_turn(&mut self) {
        let until = Instant::now() + search::ASK_AGAIN;
        self.state = State::Idle { until };
        self.fly_wait_until = Some(until);
        self.turn_wait = Some(until);
    }

    /// Whether we stand idle until it is our turn to search. What asked for the way hears nothing about it yet: neither
    /// a try nor a success.
    pub(super) fn waits_for_turn(&self) -> bool {
        matches!(self.state, State::Idle { until } if self.turn_wait == Some(until) && Instant::now() < until)
    }

    /// It is our turn to search: whether we still stand idle for that. Then the wait is over.
    fn wants_turn(&mut self) -> bool {
        let waited = self.turn_wait.take();
        let State::Idle { until } = &mut self.state else { return false };
        // (idle for something else by now, a heal say: it isn't cut short)
        if self.world.respawned || waited != Some(*until) {
            return false;
        }
        *until = Instant::now();
        self.fly_wait_until = None;
        true
    }

    async fn step(&mut self, s: &mut Session) -> Result<(), ClientError> {
        if self.world.respawned {
            // revived or teleported: the client reloads the map and reports ready again
            self.world.respawned = false;
            self.home = self.world.position;
            if self.plans_map != self.world.world_id {
                self.plans_map = self.world.world_id;
                self.bags.drop_plan();
                self.market.drop_plan();
                self.warehouse.drop_plan();
                self.coins.drop_plan();
            }
            // (a Return to an obelisk on the same map comes without a teleport animation)
            self.on_escape_teleport();
            self.no_paths = (0, self.world.position);
            tokio::time::sleep(MAP_LOAD).await;
            s.send(cm::level_ready())?;
            if !self.world.dead {
                self.state = State::Idle { until: Instant::now() + Duration::from_secs(1) };
            }
            return Ok(());
        }
        let now = Instant::now();
        // (a cutscene or a loot list took the state of a dead bot: nothing would revive it)
        if self.world.dead && !matches!(self.state, State::Dead { .. }) {
            warn!("dead, but busy with something else: waiting for the revive");
            self.state = State::Dead { since: now, revive_sent: None, res_taken: None };
        }
        // (raised late, or by a GM; a revive at a bind point teleports right with it)
        if !self.world.dead && matches!(self.state, State::Dead { .. }) {
            if self.alive_since.get_or_insert(now).elapsed() > Duration::from_secs(3) {
                self.back_to_life();
            }
        } else {
            self.alive_since = None;
        }
        self.close_left_loot(s)?;
        if let Some((movie, due)) = self.movie {
            if now >= due {
                s.send(cm::play_movie_end(&movie))?;
                self.movie = None;
                if let Some(ev) = self.movie_page.take() {
                    self.on_event(s, ev)?;
                }
            }
            return Ok(());
        }
        self.pace_step();
        // chat goes on whatever we do (dead players talk too)
        self.chat_step(s)?;
        self.command_step(s)?;
        // loot rolls have 17 s: answered whatever we do
        self.roll_step(s)?;
        // on a lift for up to half a minute: whatever comes up waits for the floor (a walk or a fight
        // from the middle of the shaft would end in a fall)
        if matches!(self.state, State::Lifting { .. }) {
            self.sync_party();
            self.summon_tick(s)?;
            return self.lift_tick(s);
        }
        // a wind serum when the flight time runs short (instant: what we do goes on)
        self.serum_step(s)?;
        // flying: keep the flight time for the way down (a fight up there ends early for it)
        if self.world.flying
            && !matches!(self.state, State::TakingOff { .. } | State::Leaping { .. } | State::Moving { goal: Goal::FlyTo { .. }, .. })
            && self.flight_time_low()
        {
            if matches!(self.state, State::Gathering { .. }) {
                debug!(fp = self.world.fp, "flight time low: leaving the node");
                s.send(cm::gather(false))?;
            }
            return self.descend(s);
        }
        // time out unanswered casts in every state, not only while fighting
        // (a heal's or a mantra's refusal says nothing about the enemy we fight)
        let refused = self.refusal.take().filter(|r| !self.mantra_refused() && !self.heal_refused(*r) && !self.buff_refused(*r));
        let unanswered = self.skills.as_mut().and_then(|b| b.tick()).is_some_and(|id| !self.is_mantra(id)) && !self.heal_unanswered();
        let bad_target = matches!(refused, Some(Refusal::Obstacle | Refusal::InvalidTarget));
        let range = self.attack_range();
        let engage = self.engage_range();
        self.sync_party();
        self.siege_tick(s)?;
        self.rest_tick(s)?;
        self.instance_tick(s)?;
        // running from a player, or the odds against one we fight turned
        if self.pvp_tick(s)? {
            return Ok(());
        }
        // a player attacks us while we fight a monster: the player first (or run from it)
        if let State::Attacking { target, .. } = self.state {
            if let Some((id, pos)) = player_attacker(&self.world, &self.blacklist).filter(|(id, _)| *id != target) {
                if !self.world.npcs.get(&target).is_some_and(|n| n.info.player) {
                    return self.engage(s, id, pos);
                }
            }
        }
        if !matches!(self.state, State::Dead { .. }) {
            self.check_class();
            self.group_tick(s)?;
            self.gear_tick(s)?;
            self.profession_tick();
        }
        // identifying or soul-binding an item: stand still (moving, attacking or casting cancels it;
        // never while dead: gear_tick, which times it out, doesn't run then - TODO 34.1)
        if self.gear.busy() && !matches!(self.state, State::Dead { .. }) {
            return Ok(());
        }
        // a stigma bundle opening: nothing else until it is done (almost any packet cancels it;
        // after `gear_tick`, which starts it, or the rest of this step would)
        if self.bundle_opening() && !matches!(self.state, State::Dead { .. }) {
            return Ok(());
        }
        // a kisk being placed: a move or a cast would break it off
        if self.kisk_casting() && !matches!(self.state, State::Dead { .. }) {
            return Ok(());
        }
        // (before we dodge: that waits for a heal under way, which may be one that has to be let go)
        self.charge_tick(s)?;
        // an area attack about to land on us: out of its way before anything else
        if !matches!(self.state, State::Dead { .. }) && self.dodge_tick(s)? {
            return Ok(());
        }
        if matches!(self.state, State::Idle { .. } | State::Moving { .. } | State::Attacking { .. } | State::Looting { .. }) && self.try_heal_group(s)? {
            return Ok(());
        }
        // a Chanter's mantras, for what we do now (instant: a walk or a fight goes on this step)
        if self.mantra_step(s, false)? {
            return Ok(());
        }
        // … and Rage Spell off when the group needs quick heals of it
        self.rage_step(s)?;
        // long buffs for whoever of our race is near without them
        if matches!(self.state, State::Idle { .. } | State::Moving { .. }) && self.buff_others_step(s)? {
            return Ok(());
        }
        // potions and scrolls in a fight (instant: the fight goes on this step)
        if matches!(self.state, State::Attacking { .. } | State::Moving { goal: Goal::Attack(_), .. }) {
            self.consumable_step(s)?;
        }
        // a closed door on our way: open it, or stop in front of it
        self.door_step(s)?;
        // a monster to be led somewhere: not killed before it is there
        if self.lure_tick(s)? {
            return Ok(());
        }
        // the one we go for runs in fear, to others: not after it
        self.note_fear();
        self.hate_tick();
        self.special_tick(s)?;
        if let State::Moving { goal: Goal::Attack(t), .. } = &self.state {
            let t = *t;
            if self.waits_out_fear(t, &self.world.position) {
                self.stop_moving(s)?;
                self.start_attacking(s, t)?;
            }
        }
        // our spirit: after us, at our target, its orders
        self.summon_tick(s)?;
        // heal out: back to the enemy before the next attack or offensive skill
        if self.retarget.is_some() && !self.skills.as_ref().is_some_and(|b| b.busy()) {
            if let Some(enemy) = self.retarget.take().filter(|e| self.world.npcs.get(e).is_some_and(|n| !n.dead)) {
                s.send(cm::target_select(enemy, false))?;
                self.world.target = Some(enemy);
            }
        }
        // a node by the way that raises a gathering skill: gather it, the walk resumes afterwards
        // (not while hidden: gathering would use up the time we have past them)
        if let Some((object_id, pos)) = self.node_on_the_way().filter(|_| !self.stealth.unseen()) {
            debug!(object_id, "a node on the way: gathering for the skill");
            self.stop_moving(s)?;
            self.move_to(s, pos, 1.0, Goal::Gather { object_id, quest: 0 })?;
            if !self.on_the_way() {
                self.used.insert(object_id, now);
            }
            return Ok(());
        }
        // a long walk ahead: a running scroll (read on the way)
        let left = match &self.state {
            State::Moving { mover, goal } if goal.on_foot() && mover.limit().is_none() => mover.left(),
            _ => 0.0,
        };
        self.run_scroll_step(s, left)?;
        // (a landing of our own changes the speed without a packet)
        self.match_speed(s)?;
        let in_group_instance = self.in_group_instance();
        let at_kisk = matches!(self.state, State::Dead { .. }) && self.revives_at_kisk();
        // (dead, and somebody is on the way to raise us: we wait longer, `rescue`)
        let help = matches!(&self.state, State::Dead { since, .. } if crate::coord::COORD.help_comes(self.world.me, *since));
        // (healers keep their distance from elites and bosses)
        let attack_engage = match &self.state {
            State::Moving { goal: Goal::Attack(t), .. } => self.engage_range_for(*t),
            _ => engage,
        };
        let looks = matches!(self.state, State::Moving { .. }) && self.last_threat_check.elapsed() >= THREAT_CHECK_EVERY;
        let left_alone = if looks { self.left_alone() } else { Vec::new() };
        let out_of_it = if looks { self.out_of_it() } else { Vec::new() };
        // (waiting for our turn to search we fight back at once, `choose_turn`)
        let hit_waiting = self.waits_for_turn() && {
            let held = self.out_of_it();
            next_threat(&self.world, &held, &self.blacklist, 0, &[]).is_some()
        };
        match &mut self.state {
            State::Dead { since, revive_sent, res_taken } => {
                // give a cleric time to resurrect us first (and a resurrection we took time to land)
                let res_pending = res_taken.is_some_and(|t| t.elapsed() < RES_ANSWER_WAIT);
                // at our kisk in a siege, as soon as the client offers it (once: when that doesn't
                // work, at the bind point)
                let at_kisk = at_kisk && revive_sent.is_none();
                let wait = if at_kisk { kisk::REVIVE_WAIT } else { RES_WAIT };
                if since.elapsed() > wait && !res_pending && !help && revive_sent.is_none_or(|t| t.elapsed() > REVIVE_RETRY) {
                    // in a group's instance: back at its start, where the party gathers again
                    s.send(cm::revive(match (in_group_instance, at_kisk) {
                        (true, _) => cm::revive_type::INSTANCE,
                        (_, true) => cm::revive_type::KISK,
                        _ => cm::revive_type::BIND_POINT,
                    }))?;
                    if at_kisk && !in_group_instance {
                        self.kisk.revives_there();
                    }
                    *revive_sent = Some(now);
                }
            }
            State::Idle { until } => {
                if now >= *until || hit_waiting {
                    self.choose_next(s)?;
                }
                if matches!(self.state, State::Idle { .. } | State::Moving { goal: Goal::Wander, .. }) {
                    let moving = self.on_the_way();
                    self.maybe_sheathe(s, moving)?;
                }
            }
            State::Moving { mover, goal } => {
                // follow a target that moved away from the point we are walking to
                if let Goal::Attack(t) = goal {
                    let t = *t;
                    match self.world.npcs.get(&t) {
                        Some(npc) if !npc.dead => {
                            let engage = attack_engage;
                            let to = npc.position_now();
                            // held, and it came to us: nothing to walk any more
                            let came = mover.paused() && !mover.arrived() && self.last_path.elapsed() >= HELD_WAIT && to.distance(&mover.position()) <= engage;
                            if came || (to.distance_2d(&mover.destination()) > engage + 2.0 && self.last_path.elapsed() >= REPATH_EVERY) {
                                self.world.position = mover.position();
                                return self.move_to(s, to, engage, Goal::Attack(t));
                            }
                        }
                        _ => {
                            self.stop_moving(s)?;
                            self.state = State::Idle { until: now };
                            return Ok(());
                        }
                    }
                }
                // monsters on the way: fight the one that hits us, or pull an aggressive one near
                // the path, one at a time, instead of walking on and dragging a pack along
                if goal.on_foot() && self.last_threat_check.elapsed() >= THREAT_CHECK_EVERY {
                    self.last_threat_check = now;
                    // group members leave pulling to the leader (they assist it), but fight what hits them
                    // (nor does anyone unseen, who goes past them)
                    let follower = (self.guide.is_some() && self.world.group.is_some()) || self.stealth.unseen();
                    let ahead: Vec<Position> =
                        if follower { Vec::new() } else { THREAT_LOOKAHEAD.iter().map(|&d| mover.ahead(d)).collect() };
                    // (with the force inside a fortress: guards of any level, and those that killed us)
                    let storming = matches!(goal, Goal::Siege { on_foot: true, .. });
                    let max_level = if storming { u8::MAX } else { self.world.stats.level.clamp(1, 255) as u8 };
                    // (not one that killed us lately, unless it is at us now)
                    let attacker = self.world.attacked_by.filter(|(_, t)| t.elapsed() < ATTACKED_FRESH).map(|(id, _)| id);
                    let mut avoid = self.blacklist.clone();
                    avoid.extend(self.killers.iter().filter(|(id, t)| !storming && t.elapsed() < KILLER_AVOID && Some(**id) != attacker).map(|(id, _)| (*id, now)));
                    // (nor an artifact's guards once our siege is on)
                    avoid.extend(left_alone.iter().copied().filter(|id| Some(*id) != attacker).map(|id| (id, now)));
                    if let Some((id, pos)) = next_threat(&self.world, &out_of_it, &avoid, max_level.saturating_add(2), &ahead) {
                        debug!(target = id, ?goal, "monster on the way: fighting it first");
                        self.world.position = mover.position();
                        self.stop_moving(s)?;
                        return self.engage(s, id, pos);
                    }
                    // a pack come into view ahead (the walk's detour was planned with what we saw
                    // when it started): plan again from here, around it (once per pack)
                    if !follower && self.last_path.elapsed() >= Duration::from_secs(2) {
                        let ahead: Vec<[f32; 3]> = PACK_LOOKAHEAD.iter().map(|&d| mover.ahead(d)).map(|p| [p.x, p.y, p.z]).collect();
                        // (the brain's data alone: the state is borrowed here)
                        let data = self.brain.as_ref().map(|b| b.data());
                        let reach = |n: &aion_client::world::Npc| aggro::aggro_reach(data.and_then(|d| d.quests.npc(n.info.template_id))) + REACH_MARGIN;
                        let exposed = pack_exposure(&self.world, &ahead, &reach);
                        if exposed.len() >= 2 && !exposed.iter().all(|id| self.replanned_for.contains(id)) {
                            self.replanned_for.extend(exposed.iter().copied());
                            debug!(pack = exposed.len(), ?goal, "a pack ahead: planning the walk again around it");
                            let (to, limit) = (mover.destination(), mover.limit());
                            let goal = std::mem::replace(goal, Goal::Wander);
                            self.world.position = mover.position();
                            return self.move_to_at(s, to, 0.0, goal, limit);
                        }
                    }
                }
                // an NPC who walks a route (Ludina, 203852 in Sanctum): after them, or the server
                // answers "You are too far to have a conversation" (1300346, 6 talks of 1929 on
                // 2026-11-27 ended so)
                if let Goal::Talk { object_id, .. } = goal {
                    let at = self.world.npcs.get(object_id).map(|n| n.position);
                    if let Some(to) = at.filter(|to| to.distance_2d(&mover.destination()) > TALK_DRIFT && self.last_path.elapsed() >= Duration::from_secs(2)) {
                        let goal = std::mem::replace(goal, Goal::Wander);
                        self.world.position = mover.position();
                        return self.move_to(s, to, 2.0, goal);
                    }
                }
                // keep up with a leader that moved on
                if matches!(goal, Goal::Follow) && self.last_path.elapsed() >= Duration::from_secs(2) {
                    let map = self.world.world_id;
                    let guide = self.guide;
                    let leader = self.world.group.as_ref().and_then(|g| g.members.get(&guide?)).filter(|m| m.info.map_id == map).map(|m| m.info.position);
                    if let Some(to) = leader {
                        // (in the air the height counts, and there is no path to walk)
                        if self.world.flying {
                            if to.distance(&mover.destination()) > 6.0 {
                                self.world.position = mover.position();
                                self.last_path = now;
                                if !self.fly_with_leader(s)? {
                                    self.descend(s)?;
                                }
                                return Ok(());
                            }
                        } else if to.distance_2d(&mover.destination()) > 6.0 && self.group_plan.leader_flight_end(map).is_none() {
                            self.world.position = mover.position();
                            return self.move_to(s, to, 3.0, Goal::Follow);
                        }
                    }
                }
                self.world.position = mover.position();
                let (packet, finished) = mover.tick();
                if let Some(p) = packet {
                    s.send(p)?;
                }
                if finished {
                    self.world.position = mover.destination();
                    let goal = std::mem::replace(goal, Goal::Wander);
                    // a flight that was for an object: that object's goal now, if we got to it
                    let goal = match goal {
                        Goal::FlyTo { quest } => match self.fly_then.take() {
                            Some((then, at)) if at.distance(&self.world.position) <= FLY_THEN_REACH => {
                                debug!(quest, goal = ?then, "flown to the goal");
                                then
                            }
                            _ => Goal::FlyTo { quest },
                        },
                        goal => goal,
                    };
                    self.state = match goal {
                        Goal::Attack(target) => return self.start_attacking(s, target),
                        // (`lure_tick` goes on from here)
                        Goal::Lure(_) => State::Idle { until: now + Duration::from_secs(1) },
                        Goal::Loot(corpse) => {
                            s.send(cm::start_loot(corpse, false))?;
                            self.loot_open = Some(corpse);
                            // (a corpse looted before: its list counts as an opening again)
                            self.world.loot_taken.retain(|c| *c != corpse);
                            State::Looting { corpse, since: now }
                        }
                        Goal::Wander => State::Idle { until: now + Duration::from_millis(rand::thread_rng().gen_range(1000..4000)) },
                        Goal::Talk { object_id, npc, quest } => {
                            if let Some(n) = self.world.npcs.get(&object_id) {
                                let p = n.position;
                                // walked on meanwhile (the last path ended where they were)
                                if p.distance(&self.world.position) > NPC_REACH + 1.0 && self.last_path.elapsed() >= Duration::from_secs(1) {
                                    debug!(npc, quest, dist = p.distance(&self.world.position), "the NPC walked on: after them");
                                    return self.move_to(s, p, 2.0, Goal::Talk { object_id, npc, quest });
                                }
                                self.face(s, &p)?;
                                // like the client: some objects answer only their user's target (24012's
                                // cart, `useQuestObject`)
                                s.send(cm::target_select(object_id, false))?;
                                self.world.target = Some(object_id);
                            }
                            let (mut run, packet) = TalkRun::start(object_id, npc, quest, 0, Vec::new(), 0);
                            run.items = self.inventory_total();
                            run.set_quest_talk(self.quest_talk(quest, npc));
                            s.send(packet)?;
                            State::Talking(run)
                        }
                        Goal::Use { object_id, quest } => {
                            s.send(cm::target_select(object_id, false))?;
                            self.world.target = Some(object_id);
                            s.send(cm::show_dialog(object_id))?;
                            self.used.insert(object_id, now);
                            if let (Some(b), Some(n)) = (self.brain.as_mut(), self.world.npcs.get(&object_id)) {
                                b.object_used(&self.world, quest, object_id, n.position);
                            }
                            State::Using { quest, until: now + USE_WAIT, items: self.inventory_total(), starts: false }
                        }
                        // (the driver of a party waits at an instance's door for its members)
                        Goal::Hop { object_id, hop, quest } => match self.rally(object_id, hop, quest) {
                            Rally::Enter => {
                                s.send(cm::show_dialog(object_id))?;
                                State::Hopping { object_id, hop, quest, since: now, asked: false }
                            }
                            Rally::Wait => State::Idle { until: now + Duration::from_secs(2) },
                            Rally::GiveUp => State::Idle { until: now },
                        },
                        Goal::Buy { object_id, quest, item, count } => {
                            s.send(cm::show_dialog(object_id))?;
                            let had = self.world.item_count(item);
                            State::Shopping { object_id, quest, item, count, had, stage: ShopStage::Dialog, since: now }
                        }
                        Goal::Flight { quest, flight } => match self.world.nearest_with_template(&[flight.npc], 12.0, &|_| true) {
                            // the same dialog as a teleporter hop; the server starts the flight (START_FLYTELEPORT)
                            Some(n) => {
                                let object_id = n.info.object_id;
                                s.send(cm::show_dialog(object_id))?;
                                self.rides.retain(|r| r.3.elapsed() < BAD_FLIGHT_FOR);
                                self.rides.extend(self.ride_to.take().map(|to| (flight.npc, flight.loc_id, to, now)));
                                State::Hopping { object_id, hop: flight.hop(), quest, since: now, asked: false }
                            }
                            None => {
                                warn!(quest, npc = flight.npc, "flight transport NPC not here");
                                // (or the same flight is picked again every second)
                                self.bad_flights.insert((flight.npc, flight.loc_id), now);
                                if let Some(b) = self.brain.as_mut() {
                                    b.failed(quest, "flight NPC missing");
                                }
                                State::Idle { until: now + Duration::from_secs(1) }
                            }
                        },
                        Goal::Gather { object_id, quest } => {
                            if quest == 0 {
                                self.skill_gather_started(object_id);
                            }
                            self.used.insert(object_id, now);
                            s.send(cm::target_select(object_id, false))?;
                            s.send(cm::gather(true))?;
                            State::Gathering { object_id, quest, since: now }
                        }
                        Goal::Approach { quest, npc } => {
                            // the at-distance event fires on arrival, if this is the step for it
                            if let Some(b) = self.brain.as_mut() {
                                b.npc_useless(&self.world, quest, npc);
                            }
                            State::Idle { until: now + Duration::from_secs(2) }
                        }
                        Goal::Rings { .. } => {
                            self.land(s)?;
                            State::Idle { until: now + Duration::from_secs(2) }
                        }
                        Goal::Follow => State::Idle { until: now + Duration::from_millis(500) },
                        Goal::Rally => State::Idle { until: now + Duration::from_millis(300) },
                        Goal::Dodge { until } => State::Idle { until: until.max(now) },
                        // (`pvp_tick` decides what comes next)
                        Goal::Flee { from } => {
                            debug!(player = from, "ran to a refuge");
                            State::Idle { until: now }
                        }
                        Goal::Bind { object_id } => self.arrive_at_obelisk(s, object_id)?,
                        Goal::SoulHeal { object_id } => self.arrive_at_soul_healer(s, object_id)?,
                        Goal::Sell { object_id } => self.arrive_at_merchant(s, object_id)?,
                        Goal::Broker { object_id } => self.arrive_at_broker(s, object_id)?,
                        Goal::Warehouse { object_id } => self.arrive_at_warehouse(s, object_id)?,
                        Goal::Train { object_id } => self.arrive_at_master(s, object_id)?,
                        Goal::Craft { object_id, quest, recipe } => self.arrive_at_tool(s, object_id, quest, recipe)?,
                        Goal::Siege { .. } => State::Idle { until: now },
                        Goal::Leap { leap, .. } => self.start_leap(s, leap)?,
                        Goal::Lift { ride, .. } => self.start_ride(s, ride)?,
                        Goal::TakeOff { quest, to } => match self.air_route_anyhow(self.world.position, to) {
                            Some(AirRoute::Go(corners)) => {
                                info!(quest, ?to, "flying from the take-off point");
                                // (landing, one walks to the object from there)
                                if !self.ends_in_the_air(&corners) {
                                    self.fly_then = None;
                                }
                                self.trap.flew(now);
                                self.taking_off(s, corners, Goal::FlyTo { quest })?
                            }
                            Some(AirRoute::Wait(wait)) => {
                                info!(quest, fp = self.world.fp, wait_s = wait.as_secs(), "at the take-off point: waiting for flight time");
                                self.fly_wait_until = Some(now + wait);
                                State::Idle { until: now + wait }
                            }
                            // (out from under a roof: maybe island by island from here)
                            None => match self.nav_map().and_then(|nav| self.air_hop(&nav, self.world.position, to)) {
                                Some(airways::AirStep::Fly(stop, AirRoute::Go(corners))) => {
                                    info!(quest, ?stop, ?to, "flying to an island from the take-off point");
                                    self.trap.cleared();
                                    self.taking_off(s, corners, Goal::FlyTo { quest })?
                                }
                                Some(airways::AirStep::Wait) => return Ok(self.idle_for_turn()),
                                // (the next step waits for the flight time, or takes the teleport)
                                Some(_) => State::Idle { until: now + Duration::from_millis(500) },
                                None => {
                                    if let Some(b) = self.brain.as_mut() {
                                        b.failed(quest, "no flight from the take-off point");
                                    }
                                    State::Idle { until: now + Duration::from_secs(1) }
                                }
                            },
                        },
                        // the end of a flight is in the air when the goal floats (aerial spawns):
                        // stay up there, landing would be a fall
                        Goal::FlyTo { quest } if self.in_the_air(self.world.position) => {
                            debug!(quest, "flight over, staying up");
                            self.visited_spots.push((self.world.position, now));
                            State::Idle { until: now + Duration::from_millis(300) }
                        }
                        // the ground is beside us, not below (landing dropped 531 by 147 m, 2026-12-26): over
                        // it first
                        Goal::FlyTo { quest } if !self.can_land_at(self.world.position) && self.landing_spot(self.world.position).is_some_and(|g| g.distance_2d(&self.world.position) > 0.5) => {
                            debug!(quest, "no ground right below: landing beside");
                            self.visited_spots.push((self.world.position, now));
                            return self.descend(s);
                        }
                        Goal::FlyTo { quest } => {
                            debug!(quest, "landing");
                            // a spawn spot flown to is checked, like one walked to
                            self.visited_spots.push((self.world.position, now));
                            self.land(s)?;
                            State::Idle { until: now + Duration::from_millis(1500) }
                        }
                        Goal::WindEntry { quest, id } => {
                            match self.travel.as_ref().and_then(|t| t.data.travel.flypath(id).cloned()) {
                                Some(path) => {
                                    let entry = path.windstream.iter().position(|p| p.entry).unwrap_or(0) as u32;
                                    let exit = path.windstream.iter().rposition(|p| p.exit).unwrap_or(path.windstream.len().saturating_sub(1)) as u32;
                                    let entry_ms = entry * 1000;
                                    s.send(cm::windstream(id, entry_ms, aion_proto::game::cm::windstream_state::ENTER))?;
                                    State::Windstream(WindstreamRun {
                                        quest,
                                        id,
                                        path,
                                        stage: WindStage::Entering,
                                        entry_ms,
                                        exit_ms: exit.max(entry + 1) * 1000,
                                        started: now,
                                        last_update: now,
                                        progress: entry_ms,
                                    })
                                }
                                None => State::Idle { until: now },
                            }
                        }
                        Goal::Reach { quest, npc } => {
                            self.visited_spots.push((self.world.position, now));
                            // (only now: a fight or a death on the way left the zone unseen for good, 24024)
                            if let Some((_, zone)) = self.visiting.take_if(|(q, _)| *q == quest && npc.is_none()) {
                                if let Some(b) = self.brain.as_mut() {
                                    b.visited(&self.world, quest, &zone);
                                }
                            }
                            if let Some(npc) = npc {
                                let visible = self.world.nearest_with_template(&[npc], 150.0, &|n| !n.dead).is_some();
                                if !visible {
                                    if let Some(b) = self.brain.as_mut() {
                                        b.npc_useless(&self.world, quest, npc);
                                    }
                                }
                            }
                            State::Idle { until: now + Duration::from_millis(300) }
                        }
                    };
                }
            }
            State::Attacking { target, since, next_hit } => {
                let (target, since_t, next_hit_t) = (*target, *since, *next_hit);
                if refused == Some(Refusal::TooFar) {
                    let n = if self.too_far.0 == target { self.too_far.1 + 1 } else { 1 };
                    self.too_far = (target, n);
                    if let Some(to) = self.world.npcs.get(&target).map(|n| n.position_now()) {
                        // (it isn't where we think it is: not for a minute on the same spot)
                        if n >= TOO_FAR_MOST && !self.fighting_us(target) {
                            debug!(target, n, "too far again and again: leaving it");
                            self.blacklist.insert(target, now);
                            self.state = State::Idle { until: now + Duration::from_millis(300) };
                            return Ok(());
                        }
                        let short = if n >= 3 { (range * 0.7).min(SIGHT_CLOSE_IN) } else { range * 0.7 };
                        return self.move_to(s, to, short, Goal::Attack(target));
                    }
                }
                // the server refused the cast (no line of sight, target gone), or ignored it. An
                // ignored cast on a monster already fighting us says nothing about the target (an
                // unmet skill condition: the skill book backs off that skill): fight on, since
                // walking off to another monster brings both
                let fighting = self.fighting_us(target) || self.world.npcs.get(&target).is_some_and(|n| n.hp_percent < 100);
                // no line of sight: a door or a corner between us; come closer first
                if let Some(short) = (refused == Some(Refusal::Obstacle)).then(|| self.close_in_for_sight(target)).flatten() {
                    if let Some(to) = self.world.npcs.get(&target).filter(|n| !n.dead).map(|n| n.position_now()) {
                        debug!(target, short, "no line of sight: closing in");
                        // (in the end right up to it: a Bard's or Gunner's "melee" range is 10 m and more,
                        // and they stayed where they were, 2026-11-28, 244 refusals again within 1.5 s)
                        return self.move_to(s, to, short, Goal::Attack(target));
                    }
                }
                if refused == Some(Refusal::InvalidTarget) && !self.fighting_us(target) {
                    self.siege_npc_gone(target);
                }
                if refused == Some(Refusal::InvalidTarget) {
                    self.dropped = Some((target, now));
                }
                if bad_target || (unanswered && !fighting) {
                    self.blacklist.insert(target, now);
                    self.state = State::Idle { until: now + Duration::from_millis(300) };
                    return Ok(());
                }
                if let Some(book) = self.skills.as_ref() {
                    if book.is_casting() {
                        return Ok(()); // standing still until the cast finishes
                    }
                }
                let Some(mut npc) = self.world.npcs.get(&target).cloned() else {
                    self.state = State::Idle { until: now };
                    return Ok(());
                };
                npc.position = npc.position_now();
                if npc.dead || npc.hp_percent == 0 || since_t.elapsed() > TARGET_TIMEOUT {
                    // (a gate loses less than 1 % a minute to few of us, and a boss nothing while its towers stand)
                    if !npc.dead && !(self.siege_takes_long(target) && npc.position.distance(&self.world.position) <= self.reach() + 1.0) {
                        self.blacklist.insert(target, now);
                    }
                    self.state = State::Idle { until: now + Duration::from_millis(500) };
                    return Ok(());
                }
                // feared, and it would bring others: another one on us or the group meanwhile, else it comes back by itself
                if self.waits_out_fear(target, &self.world.position) {
                    if let Some((id, pos)) = self.meanwhile(target) {
                        debug!(target, id, "the target runs in fear: another meanwhile");
                        return self.engage(s, id, pos);
                    }
                    // (the target isn't given up for this)
                    if let State::Attacking { since, .. } = &mut self.state {
                        *since = now;
                    }
                    if let Some(f) = self.fight.as_mut().filter(|f| f.target == target) {
                        f.since = now;
                    }
                    self.try_skill(s, None)?;
                    return Ok(());
                }
                let dist = npc.position.distance(&self.world.position);
                // a healer facing an elite or a boss stays back, and keeps its mana for heals
                let stance = self.healer_stance_at(target);
                let engage = stance.map_or(engage, |(r, _)| r);
                // (one we have no path to, in reach of our skills: from here; 2026-11-28 walking up to
                // it found no path again, ten times a second for a minute, and no cast went out)
                let holding = self.holding_ground == Some(target) && dist <= self.reach() + 1.0;
                if dist > engage.max(range) + 1.5 && !holding {
                    debug!(dist, engage, me = ?self.world.position, npc = ?npc.position, "re-approach");
                    let short = if self.opened_on(target) && stance.is_none() { range * 0.7 } else { engage };
                    return self.move_to(s, npc.position, short, Goal::Attack(target));
                }
                self.face(s, &npc.position)?;
                // safety net (e.g. the draw was skipped while a buff was casting)
                self.draw_weapon(s, false)?;
                // a tough one: the tank first
                if self.leave_it_to_the_tank(target) {
                    return Ok(());
                }
                if stance.is_none_or(|(_, attack)| attack) && self.try_skill(s, Some((target, dist)))? {
                    return Ok(());
                }
                let busy = self.skills.as_ref().is_some_and(|b| b.busy());
                if !busy && now >= next_hit_t {
                    if dist > range + 1.0 && (stance.is_some() || holding) {
                        // (no closing in for auto-attacks: the heals are what it is here for, or there is no
                        // path to it)
                        return Ok(());
                    }
                    if dist > range + 1.0 && !ranged_class(self.class_now()) && self.pulled_comes(target) {
                        return Ok(());
                    }
                    if dist > range + 1.0 {
                        let to = npc.position;
                        // a ranged class: from here as long as something that reaches is nearly ready,
                        // closer for a shorter skill, right up to it only without any
                        // (2026-12-25: Templars stood 12 m from a guard for 30 s, until Aether Leash was ready again)
                        let from_afar = ranged_class(self.class_now());
                        let crowd = self.crowd_at(target);
                        match self.skills.as_ref().filter(|_| from_afar).and_then(|b| b.next_range(dist, self.world.stats.mp, stance::WAIT_FOR_RANGED, crowd.as_ref())) {
                            Some(r) if r >= dist => return Ok(()),
                            Some(r) => return self.move_to(s, to, (r - 1.0).max(range * 0.7), Goal::Attack(target)),
                            // (against a tough one a caster has nothing to gain from up close)
                            None if from_afar && self.skills.as_ref().is_some_and(|b| b.preferred_range().is_some()) && self.world.stats.mp >= 20 && self.tough_foe(target) => return Ok(()),
                            None => {}
                        }
                        return self.move_to(s, to, range * 0.7, Goal::Attack(target));
                    }
                    let speed = self.world.stats.attack_speed.clamp(500, 5000);
                    let hit = self.attack_hit_ms.unwrap_or_else(|| auto_attack_hit_ms(speed));
                    self.attack_no = self.attack_no.wrapping_add(1);
                    s.send(cm::attack(target, self.attack_no, hit))?;
                    self.last_fight = now;
                    Stats::inc(&self.stats.attacks);
                    if let State::Attacking { next_hit, .. } = &mut self.state {
                        *next_hit = now + Duration::from_millis(speed as u64 + 50);
                    }
                }
            }
            State::Talking(run) => {
                let status = self.world.quest(run.quest).map(|e| e.status).unwrap_or(quest_status::NONE);
                let step = run.tick(status);
                self.talk_step(s, step)?;
            }
            State::Using { quest, until, items, starts } => {
                let (quest, until, items, starts) = (*quest, *until, *items, *starts);
                // objects that spawn the quest's monster (2004's tombstone) work too
                let monsters = self.brain.as_ref().map(|b| b.quest_monsters(quest)).unwrap_or_default();
                let spawned = self.world.npcs.values().any(|n| {
                    monsters.contains(&n.info.template_id) && !n.dead && n.seen.elapsed() < Duration::from_secs(10) && n.position.distance(&self.world.position) < 25.0
                });
                // (an item's question is still to come, whatever else spawns or is looted)
                if !starts && (self.inventory_total() != items || spawned) {
                    self.state = State::Idle { until: now + Duration::from_millis(500) };
                } else if now >= until {
                    if let Some(b) = self.brain.as_mut() {
                        b.failed(quest, "object use without effect");
                    }
                    self.state = State::Idle { until: now };
                }
            }
            State::Flying { id, started, last_update, path } => {
                let elapsed = started.elapsed().as_millis() as u32;
                let world = self.world.client_world_id;
                match path {
                    Some(p) => {
                        let total = (p.seconds * 1000.0) as u32;
                        if elapsed >= total + 300 {
                            // retail: CM_MOVE_IN_AIR at the end, then the landing (`FUN_104056e0`)
                            let e = p.end;
                            let end = Position { x: e.x, y: e.y, z: e.z, heading: self.world.position.heading };
                            s.send(cm::move_in_air(world, &end, total))?;
                            self.world.position = end;
                            debug!(id = *id, "landing");
                            self.home = end;
                            s.send(cm::emotion(emotion_type::LAND_FLYTELEPORT))?;
                            self.state = State::Idle { until: now + Duration::from_secs(2) };
                        } else if last_update.elapsed() >= Duration::from_secs(1) {
                            *last_update = now;
                            let (x, y, z) = p.position_at(elapsed);
                            let here = Position { x, y, z, heading: 0 };
                            let (nx, ny, nz) = p.position_at(elapsed + 1000);
                            let pos = Position { heading: here.heading_towards(&Position { x: nx, y: ny, z: nz, heading: 0 }), ..here };
                            self.world.position = pos;
                            s.send(cm::move_in_air(world, &pos, elapsed))?;
                        }
                    }
                    // no path data: the server can't check the landing either
                    None if elapsed >= 10_000 => {
                        s.send(cm::emotion(emotion_type::LAND_FLYTELEPORT))?;
                        self.state = State::Idle { until: now + Duration::from_secs(2) };
                    }
                    None => {}
                }
            }
            State::TakingOff { goal, since, .. } => {
                if since.elapsed() > Duration::from_secs(3) {
                    // refused (not a Daeva, not a fly area, reuse time, stance): no SM_EMOTION FLY
                    let quest = goal.fly_quest();
                    warn!(?quest, "take-off refused");
                    if let (Some(b), Some(q)) = (self.brain.as_mut(), quest) {
                        b.failed(q, "take-off refused");
                    }
                    self.fly_ready_at = now + Duration::from_secs(60);
                    self.state = State::Idle { until: now };
                }
            }
            State::Leaping { leap, started, updates, total } => {
                let (leap, started, updates, total) = (*leap, *started, *updates, *total);
                self.step_leap(s, leap, started, updates, total)?;
            }
            // (above)
            State::Lifting { .. } => {}
            State::Binding { since } => {
                let since = *since;
                self.binding_tick(since);
            }
            State::SoulHealing { since, .. } => {
                let since = *since;
                self.soul_healing_tick(since);
            }
            State::Selling { .. } => self.selling_tick(s)?,
            State::Brokering { .. } => self.market_tick(s)?,
            State::Storing { .. } => self.warehouse_tick(s)?,
            State::Training { .. } => self.training_tick(s)?,
            State::Crafting { .. } => self.crafting_tick(),
            State::Shopping { object_id, quest, item, had, stage, since, .. } => {
                let (object_id, quest) = (*object_id, *quest);
                let got = self.world.item_count(*item) > *had;
                if got || since.elapsed() > Duration::from_secs(6) {
                    let item = *item;
                    if !got {
                        warn!(quest, item, ?stage, "purchase failed");
                        // (quest 0: a coin purchase; `failed(0)` would give up a hunting spot)
                        if let Some(b) = self.brain.as_mut().filter(|_| quest != 0) {
                            b.failed(quest, "purchase failed");
                        }
                    } else if quest == 0 && aion_data::kisks::by_item(item).is_none() {
                        info!(item, "bought with coins");
                    }
                    if quest == 0 && !self.kisk_bought(item, got) {
                        self.coins.done(item, got);
                    }
                    s.send(cm::close_dialog(object_id))?;
                    self.state = State::Idle { until: now + Duration::from_millis(700) };
                }
            }
            State::Hopping { object_id, hop, quest, since, .. } => {
                if now > *since && now.duration_since(*since) > Duration::from_secs(20) {
                    let (object_id, hop, quest) = (*object_id, *hop, *quest);
                    let npc = self.world.npcs.get(&object_id).map(|n| n.info.template_id);
                    warn!(quest, ?npc, ?hop, "teleporter/portal did nothing");
                    if let Some(b) = self.brain.as_mut() {
                        b.failed(quest, "travel failed");
                        // whatever refused it would refuse the next quest going this way too
                        if let Some(npc) = npc {
                            b.hop_failed(npc, hop);
                        }
                        // a quest stuck on a step inside an instance we lost: a relog resets it
                        b.instance_hop_failed(quest, &self.world);
                    }
                    // (flight transports are picked while the brain is away on a quest task)
                    match (npc, hop) {
                        (Some(npc), Hop::Teleporter { loc_id }) => {
                            self.bad_flights.insert((npc, loc_id), now);
                        }
                        // a dialog teleport (the training arenas): `Flight.loc_id` 0
                        (Some(npc), Hop::Portal { dialog: Some(_) }) if aion_data::travel::DIALOG_TELEPORTS.iter().any(|t| t.npc == npc) => {
                            self.bad_flights.insert((npc, 0), now);
                        }
                        _ => {}
                    }
                    self.state = State::Idle { until: now };
                }
            }
            State::Returning { skill, until } => {
                let (skill, until) = (*skill, *until);
                self.step_returning(skill, until);
            }
            State::Teleporting { until } => {
                if now >= *until {
                    s.send(cm::teleport_animation_done())?;
                    // the spawn (SM_PLAYER_SPAWN / SM_PLAYER_INFO) follows
                    self.state = State::Idle { until: now + Duration::from_secs(5) };
                }
            }
            State::Gathering { since, .. } => {
                if since.elapsed() > Duration::from_secs(30) {
                    s.send(cm::gather(false))?;
                    self.state = State::Idle { until: now };
                }
            }
            State::Windstream(run) => {
                use aion_proto::game::cm::windstream_state as ws;
                match run.stage {
                    WindStage::Riding => {
                        // never ahead of real time (`FlightPath.isProgressReachable`)
                        run.progress = run.entry_ms + run.started.elapsed().as_millis() as u32;
                        let world = self.world.client_world_id;
                        if run.progress >= run.exit_ms {
                            run.progress = run.exit_ms;
                            let (x, y, z) = run.path.position_at(run.progress);
                            let pos = Position { x, y, z, heading: self.world.position.heading };
                            s.send(cm::move_in_air(world, &pos, run.progress))?;
                            s.send(cm::windstream(run.id, run.progress, ws::LEAVE))?;
                            self.world.position = pos;
                            run.stage = WindStage::Leaving;
                            run.last_update = now;
                        } else if run.last_update.elapsed() >= Duration::from_secs(1) {
                            run.last_update = now;
                            let (x, y, z) = run.path.position_at(run.progress);
                            let pos = Position { x, y, z, heading: self.world.position.heading };
                            self.world.position = pos;
                            s.send(cm::move_in_air(world, &pos, run.progress))?;
                        }
                    }
                    WindStage::Entering | WindStage::Leaving => {
                        if run.last_update.elapsed() > Duration::from_secs(10) {
                            let quest = run.quest;
                            warn!(quest, stage = ?run.stage, "no windstream answer");
                            if let Some(b) = self.brain.as_mut() {
                                b.failed(quest, "windstream timeout");
                            }
                            self.state = State::Idle { until: now };
                        }
                    }
                }
            }
            State::Looting { corpse, since } => {
                if since.elapsed() > Duration::from_secs(3) {
                    let corpse = *corpse;
                    self.send_loot_close(s, corpse)?;
                    if let Some(npc) = self.world.npcs.get_mut(&corpse) {
                        npc.lootable = false;
                    }
                    self.blacklist.insert(corpse, now);
                    self.state = State::Idle { until: now };
                }
            }
        }
        Ok(())
    }

    /// What to do next. A turn that isn't a rest ends the rest: the bot stands up.
    fn choose_next(&mut self, s: &Session) -> Result<(), ClientError> {
        self.rest_turn();
        let r = self.choose_turn(s);
        self.rest_turn_end(s)?;
        r
    }

    /// Tells the brain whether our gear is behind our level and which quest rewards would be better
    /// (`Brain::gear_task`). Before the coin errand and the choice of quest, with the brain in place.
    fn sync_gear_quests(&mut self) {
        let now = Instant::now();
        if now < self.next_gear_sync {
            return;
        }
        self.next_gear_sync = now + GEAR_SYNC;
        let weak = self.under_geared();
        let Some(brain) = self.brain.as_ref() else { return };
        let upgrades: HashSet<u32> = if weak {
            brain
                .gear_reward_items(&self.world)
                .into_iter()
                .filter(|i| self.template(*i).and_then(|t| self.gear_gain(t)).is_some_and(|(_, new, current)| gear::worth_it(new, current)))
                .collect()
        } else {
            HashSet::new()
        };
        if let Some(brain) = self.brain.as_mut() {
            brain.set_under_geared(weak);
            brain.set_gear_upgrades(upgrades);
        }
    }

    fn choose_turn(&mut self, s: &Session) -> Result<(), ClientError> {
        self.release_jobs();
        let mut rng = rand::thread_rng();
        if self.behavior == Behavior::Idle {
            self.state = State::Idle { until: Instant::now() + Duration::from_secs(10) };
            return Ok(());
        }
        if self.world.flying {
            return self.airborne_step(s);
        }
        if matches!(self.behavior, Behavior::Hunt | Behavior::Quest) {
            if self.skills.as_ref().is_some_and(|b| b.busy()) {
                tracing::trace!("idle: skill busy");
                self.state = State::Idle { until: Instant::now() + Duration::from_millis(300) };
                return Ok(());
            }
            if self.try_skill(s, None)? {
                // self buff / heal before pulling
                self.state = State::Idle { until: Instant::now() + Duration::from_millis(300) };
                return Ok(());
            }
            // something is hitting us: fight it before resting, looting or walking off
            let held = self.out_of_it();
            if let Some((id, pos)) = next_threat(&self.world, &held, &self.blacklist, 0, &[]) {
                debug!(target = id, "attacked: fighting back");
                return self.engage(s, id, pos);
            }
            if self.raise_step(s)? {
                return Ok(());
            }
            // a Spiritmaster's spirit, before anything else out of a fight
            if self.summon_step(s)? {
                return Ok(());
            }
            // soul sick after a revive: a soul healer, or wait it out
            if self.soul_heal_step(s)? {
                return Ok(());
            }
            if self.wants_rest() {
                tracing::trace!(hp = self.world.stats.hp, max = self.world.stats.max_hp, dead = self.world.dead, "idle: resting");
                // rest before the next fight, sitting: regeneration is eight times as fast
                self.sit_down(s)?;
                self.state = State::Idle { until: Instant::now() + Duration::from_secs(if self.sitting() { 2 } else { 5 }) };
                return Ok(());
            }
            let me = self.world.position;
            let corpse = self
                .world
                .npcs
                .values()
                .filter(|n| n.lootable && !self.blacklisted(n.info.object_id) && n.position.distance(&me) <= 20.0)
                .min_by(|a, b| a.position.distance(&me).total_cmp(&b.position.distance(&me)))
                .map(|n| (n.info.object_id, n.position));
            if let Some(corpse) = corpse {
                return self.move_to(s, corpse.1, 1.5, Goal::Loot(corpse.0));
            }
            // trapped where no goal finds a way out: Return / Escape to the bound obelisk
            if self.escape_step(s)? {
                return Ok(());
            }
            // an instance we have a guide for: its next step, before errands and other quests
            if self.guide_step(s)? {
                return Ok(());
            }
            // errands, not while a player leads our party (we stay with them: a siege they go to
            // we follow them into, a full cube only stops looting)
            let errands = !self.player_led();
            self.working_on = 0;
            self.sync_gear_quests();
            // a fortress siege to join or go on with (before errands and quests; also with a player
            // leading us, when they are there)
            if (errands || self.siege_with_leader()) && self.siege_step(s)? {
                if !errands {
                    // (no follower now: we pull and fight as on our own)
                    self.guide = None;
                }
                return Ok(());
            }
            // what a lift just took us up for
            if self.lift_errand_step(s)? {
                return Ok(());
            }
            // a full cube: the merchant first, wherever the broker is (bots crossed the map to a
            // broker with 0 free slots, looting nothing meanwhile: 2026-11-22)
            let cube_full = self.free_slots() <= CUBE_FULL || self.server_full();
            if errands && cube_full && self.bag_step(s)? {
                return Ok(());
            }
            // the broker first (it takes what is worth more there), then merchants
            if errands && self.market_step(s)? {
                return Ok(());
            }
            // sell loot before the cube fills up
            if errands && self.bag_step(s)? {
                return Ok(());
            }
            // stigmas and bundles to or from the warehouse (after a sale, with its keeper near)
            if errands && self.warehouse_step(s)? {
                return Ok(());
            }
            // gear the coins in the cube buy
            if errands && self.coin_step(s)? {
                return Ok(());
            }
            // bind near where we keep dying, before going back to it
            if errands && self.bind_step(s)? {
                return Ok(());
            }
            // a skill's next grade from its master, and nodes close by that raise a gathering skill
            if errands && self.train_step(s)? {
                return Ok(());
            }
            if errands && self.gather_step(s)? {
                return Ok(());
            }
            // room in the quest log first: with it full nothing starts, missions and work orders neither
            self.log_room_step(s)?;
            if self.item_quest_step(s)? {
                return Ok(());
            }
            // work orders while at our craft's master (the quest loop below carries them out)
            if errands && self.craft_step(s)? {
                return Ok(());
            }
            // in a group: help members that are being hit first, then either drive the group's
            // quests (ours), follow the member who drives, or do a goal of ours close by
            if self.world.group.is_some() {
                if let Some((id, pos)) = self.group_enemy() {
                    return self.engage(s, id, pos);
                }
                // a member called a pull and we are the party's puller: go and start it
                if self.pull_call_step(s)? {
                    return Ok(());
                }
                if let GroupTurn::Busy = self.group_turn(s)? {
                    return Ok(());
                }
            } else {
                // (out of the party: no leader to open a way to, nor to stay near)
                self.set_unlock(Vec::new());
                self.set_stay(None);
            }
            // `--instance-first`: with a party, to the instance
            if self.instance_first_step(s)? {
                return Ok(());
            }
            // `--elite-first`: with a group, to the nearest elite
            if self.elite_first_step(s)? {
                return Ok(());
            }
            if let Some(mut brain) = self.brain.take() {
                // a shut door in the way of what we were after: its key, its lever, its guardian
                // (not for a quest we gave up in here: out, not on to the next death)
                let unlocking = if brain.given_up_here(&self.world) { Ok(false) } else { self.unlock_step(s, &mut brain) };
                match unlocking {
                    Ok(true) => {
                        self.brain = Some(brain);
                        self.not_stranded();
                        return Ok(());
                    }
                    Ok(false) => {}
                    Err(e) => {
                        self.brain = Some(brain);
                        return Err(e);
                    }
                }
                // quests first; grind when none can be advanced right now
                brain.more_helpers(self.helpers_near(self.world.position));
                let mut started = false;
                let mut tasks = 0;
                // (stronger now: the ways that were too dangerous are looked at again)
                if self.way_refusals_level != self.world.stats.level as u32 {
                    self.way_refusals_level = self.world.stats.level as u32;
                    for (quest, _) in self.way_refusals.drain() {
                        brain.end_hold(quest);
                    }
                }
                for _ in 0..3 {
                    let Some(task) = brain.next_task(&self.world) else { break };
                    tasks += 1;
                    let quest = task.quest();
                    let r = self.do_task(s, &mut brain, task.clone());
                    if std::mem::take(&mut self.forget_later) {
                        brain.forget_unreachable();
                    }
                    if let Some((via, at)) = self.way_shut.take() {
                        brain.spot_unreachable(&self.world, via, at);
                    }
                    let no_way = std::mem::take(&mut self.no_way_there);
                    if let (Ok(false), Some((from, to))) = (&r, self.no_way_at.take()) {
                        self.judge_no_way(&mut brain, &task, from, to);
                    }
                    match r {
                        Ok(true) => {
                            started = true;
                            break;
                        }
                        // (no failure: the group gathers before the guards, or again later, or when enough of us are near)
                        Ok(false) if self.dares.refused && quest != 0 => {
                            if self.gather_for_guards(quest) {
                                self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
                                started = true;
                                break;
                            }
                            self.hold_behind_guards(&mut brain, quest);
                        }
                        Ok(false) => brain.failed(quest, if no_way { crate::quests::UNREACHABLE } else { "no target" }),
                        Err(e) => {
                            self.brain = Some(brain);
                            return Err(e);
                        }
                    }
                }
                let in_instance = brain.data().travel.is_instance(self.world.world_id);
                self.brain = Some(brain);
                // (`--instance-first` stays a while in an instance it has no quest in)
                if started || !in_instance || self.staying_in_instance() {
                    self.not_stranded();
                }
                if started {
                    return Ok(());
                }
                // no quest at all for where we are, on the other race's land: home
                if tasks == 0 {
                    self.abroad_step();
                }
                self.working_on = 0;
                if self.quest_task.take().is_some() {
                    info!("no quest to advance here: hunting");
                }
                // a group's instance: out through its exit, or by leaving the group
                if in_instance && self.stranded.is_some_and(|(since, _)| since.elapsed() > STRANDED_LEAVE) && self.leave_group_instance(s)? {
                    return Ok(());
                }
                if in_instance && !self.staying_in_instance() {
                    let (since, left) = self.stranded.get_or_insert((Instant::now(), false));
                    if !*left && since.elapsed() > STRANDED_LEAVE {
                        info!(map = self.world.world_id, "no quest to advance in this instance: leaving");
                        s.send(cm::instance_leave())?;
                        *left = true;
                    } else if *left && self.leave_instance_step(s)? {
                        return Ok(());
                    }
                }
            }
            let max_level = self.my_level().saturating_add(2);
            let risk = self.fight_risk();
            let skip = |id: u32| self.blacklisted(id) || self.too_many_at(id) || self.world.npcs.get(&id).is_some_and(|n| self.too_risky(&risk, n));
            let target = self.world.nearest_attackable(HUNT_RADIUS, max_level, &skip).map(|n| (n.info.object_id, n.position));
            if let Some((id, pos)) = target {
                return self.engage(s, id, pos);
            }
        }
        // nothing to do but wander, on a ledge that leads nowhere: down from it
        if self.way_off_step(s)? {
            return Ok(());
        }
        let angle = rng.gen_range(0.0..std::f32::consts::TAU);
        // stuck on a small piece: points farther off, where a leap may land
        let r = if self.stuck() { rng.gen_range(30.0..40.0) } else { rng.gen_range(3.0..WANDER_RADIUS) };
        let to = Position {
            x: self.home.x + r * angle.cos(),
            y: self.home.y + r * angle.sin(),
            z: self.home.z,
            heading: 0,
        };
        self.move_to(s, to, 0.0, Goal::Wander)
    }
}

/// A player of the other race who hit us in the last `FIGHT_FRESH`
/// (longer than for monsters: players cast, kite and come back), alive and not given up as out
/// of reach. (`pvp::pvp_look` picks the ones to attack unasked.)
fn player_attacker(world: &World, blacklist: &HashMap<u32, Instant>) -> Option<(u32, Position)> {
    let (id, at) = world.attacked_by?;
    let n = world.npcs.get(&id)?;
    (at.elapsed() < FIGHT_FRESH && n.info.is_enemy_player() && !n.dead && n.hp_percent > 0 && blacklist.get(&id).is_none_or(|t| t.elapsed() >= BLACKLIST_FOR))
        .then_some((id, n.position))
}

/// `path_threat`, but a monster we hold (`held`: asleep or rooted) only when no other is on us: a
/// hit would wake it (2026-12-23).
fn next_threat(world: &World, held: &[u32], blacklist: &HashMap<u32, Instant>, max_level: u8, ahead: &[Position]) -> Option<(u32, Position)> {
    let first = path_threat(world, blacklist, max_level, ahead)?;
    if !held.contains(&first.0) {
        return Some(first);
    }
    let now = Instant::now();
    let mut avoid = blacklist.clone();
    avoid.extend(held.iter().map(|id| (*id, now)));
    path_threat(world, &avoid, 0, &[]).or(Some(first))
}

/// A monster to deal with before walking on: one that hit us in the last seconds, else the
/// nearest aggressive one (that we can take: level ≤ `max_level`) within `THREAT_RADIUS` of the
/// path points `ahead`.
fn path_threat(world: &World, blacklist: &HashMap<u32, Instant>, max_level: u8, ahead: &[Position]) -> Option<(u32, Position)> {
    let usable = |n: &&aion_client::world::Npc| {
        n.info.is_attackable() && !n.dead && n.hp_percent > 0 && blacklist.get(&n.info.object_id).is_none_or(|t| t.elapsed() >= BLACKLIST_FOR)
    };
    if let Some(player) = player_attacker(world, blacklist) {
        return Some(player);
    }
    // one given up on that came at us after that is a threat again (2026-11-28: the first spirit
    // of each Triniel arena cell, blacklisted for a cast lost on its door, stood next to the bot
    // hitting it while the bot walked on to the next cell)
    let came_back = |n: &&aion_client::world::Npc, at: Instant| {
        n.info.is_attackable() && !n.dead && n.hp_percent > 0 && blacklist.get(&n.info.object_id).is_some_and(|t| at > *t)
    };
    if let Some(n) = world
        .attacked_by
        .filter(|(_, t)| t.elapsed() < ATTACKED_FRESH)
        .and_then(|(id, at)| world.npcs.get(&id).map(|n| (n, at)))
        .filter(|(n, at)| usable(n) || came_back(n, *at))
        .map(|(n, _)| n)
    {
        return Some((n.info.object_id, n.position));
    }
    // turned on us (SM_LOOKATOBJECT) and coming: the nearest, before it hits
    let turned_since = |n: &&aion_client::world::Npc| world.targeted_by.get(&n.info.object_id).is_some_and(|at| came_back(n, *at));
    if let Some(n) = world
        .targeting_me(aggro::TARGETED_FRESH)
        .filter(|n| (usable(n) || turned_since(n)) && !n.info.player)
        .min_by(|a, b| a.position.distance(&world.position).total_cmp(&b.position.distance(&world.position)))
    {
        return Some((n.info.object_id, n.position));
    }
    // only lone ones: pulling one out of a pack brings the pack (walking goes around those)
    world
        .npcs
        .values()
        .filter(usable)
        .filter(|n| n.info.creature_type == 8 && n.info.level <= max_level)
        .filter(|n| world.aggressive_near(&n.position, PACK_RADIUS, n.info.object_id) == 0)
        .filter_map(|n| ahead.iter().map(|p| n.position.distance(p)).min_by(f32::total_cmp).filter(|d| *d <= THREAT_RADIUS).map(|_| n))
        .min_by(|a, b| a.position.distance(&world.position).total_cmp(&b.position.distance(&world.position)))
        .map(|n| (n.info.object_id, n.position))
}

/// Rings around `at` (8 points, 16 from 18 m out), every height the navmesh has there within
/// `STRETCH_DZ` (not just the first: around a sunken floor that is the floor itself, and the
/// ground that leads somewhere is the ledge above), nearest rings first. Steps up or down to
/// `at` that no one could climb (more than the ring's radius) are left out.
/// Free cube slots at which selling to a merchant goes before a broker visit.
const CUBE_FULL: usize = 2;

/// The same leap carried out this many times within `LEAP_AGAIN_WITHIN` gets refused for
/// `LEAP_BAN` (`Bot::leap_refused`).
const LEAP_AGAIN: u32 = 2;
const LEAP_AGAIN_WITHIN: Duration = Duration::from_secs(10 * 60);
const LEAP_BAN: Duration = Duration::from_secs(30 * 60);

/// A leap's ends, rounded to half a metre.
fn leap_key(leap: &Leap) -> [i32; 6] {
    let r = |v: f32| (v * 2.0).round() as i32;
    [r(leap.from[0]), r(leap.from[1]), r(leap.from[2]), r(leap.to[0]), r(leap.to[1]), r(leap.to[2])]
}

/// Of several portals to the same map, at most this many are looked at for a walk to them.
const WAYS_TRIED: usize = 4;

/// How long a quest is left alone after its way was too dangerous for the `n`th time at this level.
fn way_hold(n: u32) -> Duration {
    (WAY_HOLD * 2u32.pow(n.saturating_sub(1).min(8))).min(WAY_HOLD_MOST)
}

/// Whether a ride that gets us to the goal at `cost` (m) beats going there from here: a `walk`, or none but a
/// `stretch` of it straight. From the ride's end it may go `straight` too: then it has to beat ours, or we ride
/// back and forth between two such ends.
fn ride_pays(walk: Option<f32>, stretch: Option<f32>, cost: f32, straight: bool) -> bool {
    let ours = walk.or(stretch.filter(|_| straight));
    ours.is_none_or(|w| cost < w * FLIGHT_GAIN)
}

/// How near an NPC's spot is near enough to talk to it: the server allows the template's talk
/// distance + 1 m (`PositionUtil.isInTalkRange`; 5 m and up, so 6 m), without a line of sight.
const NPC_REACH: f32 = 5.0;
/// A talk partner this far from where our walk ends has walked on: path to them again (a walk
/// may end up to `NPC_REACH` short of them on purpose, `within_reach`).
const TALK_DRIFT: f32 = NPC_REACH + 3.0;

/// A path to a point of the navmesh within `reach` m of `at` (`at` itself off the walkable
/// mesh: an NPC on a booth, a counter, a step), nearest rings first.
fn within_reach(nav: &NavMap, from: Position, at: Position, reach: f32) -> Option<Vec<[f32; 3]>> {
    let start = [from.x, from.y, from.z];
    for r in [1.0f32, 2.0, 3.0, 4.0, reach - 0.2] {
        for i in 0..12 {
            let a = i as f32 * std::f32::consts::TAU / 12.0;
            for dz in [0.0f32, 1.5, -1.5, 3.0, -3.0] {
                let Some(p) = nav.snap([at.x + r * a.cos(), at.y + r * a.sin(), at.z + dz]) else { continue };
                let d = ((p[0] - at.x).powi(2) + (p[1] - at.y).powi(2)).sqrt();
                if d > reach || (p[2] - at.z).abs() > 3.0 {
                    continue;
                }
                if let Some(path) = nav.find_path(start, p) {
                    return Some(path);
                }
            }
        }
    }
    None
}

/// Spawn spots across a map that are tried for whether we stand on its main ground.
const MAIN_GROUND_LOOKS: usize = 16;

/// Whether `from` is on the main ground of its map: at least half of `spawns`, spots all over it, can be walked to.
fn on_main_ground(nav: &NavMap, from: Position, spawns: &[Position]) -> bool {
    let reached = spawns.iter().filter(|p| nav.find_path([from.x, from.y, from.z], [p.x, p.y, p.z]).is_some()).count();
    !spawns.is_empty() && reached * 2 >= spawns.len()
}

/// Whether one can walk to `to` from one of `landings`, where flights, teleports and portals put us down.
/// (Searched from `to`: on a small piece of navmesh that is over at once.)
fn leads_to(nav: &NavMap, landings: &[Position], to: Position) -> bool {
    // (off the navmesh: from the ground beside it)
    let Some(start) = nav.snap([to.x, to.y, to.z]).or_else(|| stretch_points(nav, to).into_iter().next()) else { return false };
    landings.iter().any(|p| nav.find_path(start, [p.x, p.y, p.z]).is_some())
}

/// Whether finding no path for `goal` says something about where we stand (`STUCK_AFTER`). Monsters and corpses out
/// of reach don't, nor does somebody we follow who isn't on the navmesh (`there`) himself: 117 of 126 "stuck on a
/// small piece of navmesh" were bots after a leader on a flight transport, and brought back the quests given up as
/// out of reach (2026-12-31).
fn says_where_we_stand(goal: &Goal, there: bool) -> bool {
    goal.on_foot() && (there || !matches!(goal, Goal::Follow | Goal::Rally))
}

fn stretch_points(nav: &NavMap, at: Position) -> Vec<[f32; 3]> {
    let mut out: Vec<[f32; 3]> = Vec::new();
    for r in [4.0f32, 8.0, 12.0, 18.0, 24.0, 30.0, 38.0, LAST_STRETCH] {
        let n = if r < 18.0 { 8 } else { 16 };
        for i in 0..n {
            let a = i as f32 * std::f32::consts::TAU / n as f32;
            let (x, y) = (at.x + r * a.cos(), at.y + r * a.sin());
            for dz in STRETCH_DZ {
                let Some(p) = nav.snap([x, y, at.z + dz]) else { continue };
                if (p[2] - at.z).abs() > r.max(6.0) || out.iter().any(|q| (q[0] - p[0]).abs() + (q[1] - p[1]).abs() + (q[2] - p[2]).abs() < 1.0) {
                    continue;
                }
                out.push(p);
            }
        }
    }
    out
}

/// For a goal the navmesh can't reach: a path to the reachable point nearest to it (within
/// `LAST_STRETCH` m), then straight to it. The server doesn't check walking against the terrain,
/// like a player taking stairs the navmesh misses. Seen 2026-11-15: Therf (2945) stands in
/// Pandaemonium's sunken training ground, whose ramp the navmesh doesn't join; the seating
/// around it, 9 m up, is the nearest ground that leads anywhere.
fn last_stretch(nav: &NavMap, from: Position, to: Position) -> Option<Vec<[f32; 3]>> {
    // (a query between pieces that aren't joined fails at once: a few hundred are cheap)
    let (start, goal) = ([from.x, from.y, from.z], [to.x, to.y, to.z]);
    for p in stretch_points(nav, to) {
        // on the goal's own piece: no path from here either
        if nav.find_path(goal, p).is_some() {
            continue;
        }
        if let Some(mut path) = nav.find_path(start, p) {
            path.push(goal);
            return Some(path);
        }
    }
    None
}

/// The other way round: we stand on a piece of navmesh cut off from the goal (down in that
/// training ground after talking to Therf): straight to the nearest point within
/// `LAST_STRETCH` m that has a path to the goal, then along it.
fn first_stretch(nav: &NavMap, from: Position, to: Position) -> Option<Vec<[f32; 3]>> {
    let (start, goal) = ([from.x, from.y, from.z], [to.x, to.y, to.z]);
    for p in stretch_points(nav, from) {
        // on our own piece
        if nav.find_path(start, p).is_some() {
            continue;
        }
        if let Some(path) = nav.find_path(p, goal) {
            return Some(std::iter::once(p).chain(path).collect());
        }
    }
    None
}

/// Both: straight off the small piece we stand on, then `last_stretch` from the first open ground
/// (2026-12-23: from beside flight NPC 205250 in Eltnen to Kimeia 203996, each on its own bit).
fn both_stretches(nav: &NavMap, from: Position, to: Position) -> Option<Vec<[f32; 3]>> {
    let start = [from.x, from.y, from.z];
    let p = stretch_points(nav, from).into_iter().find(|&p| nav.find_path(start, p).is_none() && !nav.confined(p, 100.0))?;
    let path = last_stretch(nav, Position { x: p[0], y: p[1], z: p[2], heading: 0 }, to)?;
    Some(std::iter::once(p).chain(path).collect())
}

/// Points every `step` meters along a path from `from` through `corners`.
fn sample_path(from: [f32; 3], corners: &[[f32; 3]], step: f32) -> Vec<[f32; 3]> {
    let mut out = vec![from];
    let mut prev = from;
    for &c in corners {
        let d = ((c[0] - prev[0]).powi(2) + (c[1] - prev[1]).powi(2) + (c[2] - prev[2]).powi(2)).sqrt();
        let n = (d / step).ceil().max(1.0) as usize;
        out.extend((1..=n).map(|i| {
            let k = i as f32 / n as f32;
            [prev[0] + (c[0] - prev[0]) * k, prev[1] + (c[1] - prev[1]) * k, prev[2] + (c[2] - prev[2]) * k]
        }));
        prev = c;
    }
    out
}

/// Aggressive monsters in packs (another aggressive one within `PACK_RADIUS`) that come within
/// `THREAT_RADIUS` of the path: walking past wakes them together.
fn pack_exposure(world: &World, points: &[[f32; 3]], reach: &dyn Fn(&aion_client::world::Npc) -> f32) -> Vec<u32> {
    world
        .npcs
        .values()
        .filter(|n| n.info.creature_type == 8 && !n.dead && n.hp_percent > 0)
        .filter(|n| world.aggressive_near(&n.position, PACK_RADIUS, n.info.object_id) > 0)
        .filter(|n| {
            let r = reach(n);
            points.iter().any(|p| n.position.distance(&Position { x: p[0], y: p[1], z: p[2], heading: 0 }) <= r)
        })
        .map(|n| n.info.object_id)
        .collect()
}

/// A way around the packs `direct` passes: through a point 25 or 40 m to either side of their
/// centre, across the line of travel; the one passing the fewest pack monsters, at most
/// `DETOUR_MAX` × as long. `None` if the direct path passes no pack, or no detour is better.
fn pack_detour(world: &World, nav: &NavMap, from: Position, to: Position, direct: &[[f32; 3]], reach: &dyn Fn(&aion_client::world::Npc) -> f32) -> Option<Vec<[f32; 3]>> {
    let start = [from.x, from.y, from.z];
    let exposed = pack_exposure(world, &sample_path(start, direct, 4.0), reach);
    if exposed.len() < 2 {
        return None;
    }
    let n = exposed.len() as f32;
    let (cx, cy, cz) = exposed.iter().filter_map(|id| world.npcs.get(id)).fold((0.0, 0.0, 0.0), |a, m| (a.0 + m.position.x / n, a.1 + m.position.y / n, a.2 + m.position.z / n));
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let len = (dx * dx + dy * dy).sqrt().max(0.1);
    let (px, py) = (-dy / len, dx / len);
    let max_len = path_len(start, direct) * DETOUR_MAX;
    let mut best: Option<(usize, Vec<[f32; 3]>)> = None;
    for off in [25.0, -25.0, 40.0, -40.0] {
        let Some(w) = nav.snap([cx + px * off, cy + py * off, cz]) else { continue };
        let (Some(a), Some(b)) = (nav.find_path(start, w), nav.find_path(w, [to.x, to.y, to.z])) else { continue };
        let route: Vec<[f32; 3]> = a.into_iter().chain(b).collect();
        if path_len(start, &route) > max_len {
            continue;
        }
        let e = pack_exposure(world, &sample_path(start, &route, 4.0), reach).len();
        if e < exposed.len() && best.as_ref().is_none_or(|(be, _)| e < *be) {
            best = Some((e, route));
        }
    }
    if let Some((e, _)) = &best {
        debug!(direct = exposed.len(), detour = e, "walking around a pack");
    }
    best.map(|(_, r)| r)
}

/// The heights for `fly_points` in the fly areas `center` is in (or just under, as `plan_air_route_with`
/// lands): from the lowest bottom to the highest top. `None` outside of them: no flight ends or starts there.
/// (Not from where we stand: we may look from much lower down.)
fn zone_heights(t: &aion_data::TravelData, map: u32, center: Position) -> Option<(f32, f32)> {
    let around = |z: &&aion_data::Prism| (0..=SAFE_DROP as i32).any(|dz| z.contains(center.x, center.y, center.z + 0.5 + dz as f32));
    // (`fly_points` looks 12 m over the upper one)
    t.fly_zones.get(&map)?.iter().filter(around).map(|z| (z.bottom, z.top - 12.0)).reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
}

/// Whether a jump at `run` m/s gets across: any does at the usual speed (what the navmesh links were
/// made for), a slower one only as far as we get while in the air.
fn jump_carries(leap: &Leap, run: f32) -> bool {
    let across = (leap.to[0] - leap.from[0]).hypot(leap.to[1] - leap.from[1]);
    run >= RUN_SPEED || across <= run * JUMP_AIR
}

/// Our flying speed without the slows on us at the take-off (`ground`: the running speed just before).
fn fly_base(fly: f32, ground: Option<f32>) -> f32 {
    match ground.filter(|v| *v > 0.0) {
        Some(g) => fly / (g / RUN_SPEED).clamp(SLOWEST_PLAN, 1.0),
        // (slowed or not: we don't know)
        None => fly.max(FLY_SPEED),
    }
}

/// Whether something at height `z` over `ground` (the navmesh below it) is up in the air: a fall down from
/// it would hurt.
fn up_in_the_air(z: f32, ground: Option<f32>) -> bool {
    ground.is_none_or(|g| z - g > SAFE_DROP)
}

/// Ground in the fly area around `center`, nearest first, up to `reach` metres off, at heights from
/// `low` to a little above `high`. `snap`: the walkable point near one.
fn fly_points(t: &aion_data::TravelData, map: u32, center: Position, reach: f32, (low, high): (f32, f32), snap: impl Fn([f32; 3]) -> Option<[f32; 3]>) -> Vec<Position> {
    let mut rings = vec![10.0f32, 25.0, 45.0, 70.0, 100.0, 140.0, 190.0];
    while rings[rings.len() - 1] + 30.0 <= reach {
        rings.push(rings[rings.len() - 1] + 30.0);
    }
    let mut out: Vec<Position> = Vec::new();
    for r in rings {
        let n = ((std::f32::consts::TAU * r / 30.0).ceil() as usize).max(12);
        for i in 0..n {
            let a = i as f32 * std::f32::consts::TAU / n as f32;
            let (x, y) = (center.x + r * a.cos(), center.y + r * a.sin());
            let mut z = low;
            while z <= high + 12.0 {
                // (`snap` reaches 8 m up and down)
                if [-7.0, 1.0, 9.0].iter().any(|d| t.can_fly_at(map, x, y, z + d)) {
                    if let Some([x, y, z]) = snap([x, y, z]).filter(|p| t.can_fly_at(map, p[0], p[1], p[2] + 1.0)) {
                        let p = Position { x, y, z, heading: 0 };
                        if out.last().is_none_or(|l| l.distance(&p) > 1.0) {
                            out.push(p);
                        }
                    }
                }
                z += 12.0;
            }
        }
    }
    out
}

/// A flight from `from` to `to` on `map` that stays inside the fly area all the way (take-off
/// point, cruise, landing at most `SAFE_DROP` above `to`) and fits the flight time `fp`
/// (or `max_fp` after waiting on the ground) at `speed`. Going down, a straight line to the
/// landing comes first; then per cruise height climbing straight towards the point over the
/// target, then climbing up, crossing over and coming down; going up, the straight line last
/// (it may cut through the edge the target stands on). Last of all, round what is in the way.
/// (Nothing to stay clear of: only the tests of the route shapes use this.)
#[cfg(test)]
fn plan_air_route(t: &aion_data::TravelData, map: u32, from: Position, to: Position, fp: u32, max_fp: u32, speed: f32) -> Option<AirRoute> {
    plan_air_route_with(t, map, from, to, fp, max_fp, speed, |_, _| true)
}

/// `plan_air_route` with something in the air to stay clear of: every leg has to be `clear`
/// (walls and rock, and the shields of fortresses, which kill who flies through them: `airways::Sky`).
#[allow(clippy::too_many_arguments)]
fn plan_air_route_with(t: &aion_data::TravelData, map: u32, from: Position, to: Position, fp: u32, max_fp: u32, speed: f32, clear: impl Fn([f32; 3], [f32; 3]) -> bool) -> Option<AirRoute> {
    let ok = |p: [f32; 3]| t.can_fly_at(map, p[0], p[1], p[2]);
    let start = [from.x, from.y, from.z + 1.0];
    if !ok(start) {
        return None;
    }
    // lowest flyable point over the target: fly zones can end above the ground
    let land_z = (0..=SAFE_DROP as i32).map(|dz| to.z + 0.5 + dz as f32).find(|z| ok([to.x, to.y, *z]))?;
    let inside = |corners: &[[f32; 3]]| {
        let mut prev = start;
        corners.iter().all(|&c| {
            let d = ((c[0] - prev[0]).powi(2) + (c[1] - prev[1]).powi(2) + (c[2] - prev[2]).powi(2)).sqrt();
            let steps = (d / 4.0).ceil().max(1.0) as usize;
            let all = clear(prev, c) && (1..=steps).all(|i| {
                let k = i as f32 / steps as f32;
                ok([prev[0] + (c[0] - prev[0]) * k, prev[1] + (c[1] - prev[1]) * k, prev[2] + (c[2] - prev[2]) * k])
            });
            prev = c;
            all
        })
    };
    let mut wait: Option<f32> = None;
    let straight = vec![[to.x, to.y, land_z]];
    let mut routes: Vec<Vec<[f32; 3]>> = Vec::new();
    if land_z < from.z {
        routes.push(straight.clone());
    }
    for h in CRUISE_HEIGHTS {
        let cruise = from.z.max(to.z) + h;
        routes.push(vec![[to.x, to.y, cruise], [to.x, to.y, land_z]]);
        routes.push(vec![[from.x, from.y, cruise], [to.x, to.y, cruise], [to.x, to.y, land_z]]);
    }
    if land_z >= from.z {
        routes.push(straight);
    }
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let len = dx.hypot(dy).max(0.1);
    for side in DETOUR_SIDES {
        for h in DETOUR_HEIGHTS {
            let cruise = from.z.max(to.z) + h;
            let halfway = [from.x + dx / 2.0 - dy / len * side, from.y + dy / 2.0 + dx / len * side, cruise];
            routes.push(vec![[from.x, from.y, cruise], halfway, [to.x, to.y, cruise], [to.x, to.y, land_z]]);
        }
    }
    if map == airways::CORE_MAP {
        let end = [to.x, to.y, land_z];
        let mut ways = airways::core_ways(start, end);
        ways.iter_mut().for_each(|w| w.push(end));
        ways.sort_by(|a, b| path_len(start, a).total_cmp(&path_len(start, b)));
        routes.extend(ways);
    }
    for corners in routes {
        // (the length first: looking for walls takes longer)
        let secs = path_len(start, &corners) / speed + FP_MARGIN;
        if secs > max_fp as f32 || (secs > fp as f32 && wait.is_some_and(|w| w <= secs)) || !inside(&corners) {
            continue;
        }
        if secs <= fp as f32 {
            return Some(AirRoute::Go(corners.iter().map(|&[x, y, z]| Position { x, y, z, heading: 0 }).collect()));
        }
        wait = Some(secs);
    }
    wait.map(|secs| AirRoute::Wait(Duration::from_secs_f32((secs - fp as f32) * 2.0 + 2.0)))
}

/// A quest's page while we wait for the effect of an object we used. (Page 0 closes a window; one
/// about no quest is the object's greeting.)
fn page_after_bar(state: &State, d: &Dialog) -> bool {
    matches!(state, State::Using { .. }) && d.page != 0 && d.quest_id != 0
}

/// The question whether we take the quest of the item we are using: page 4, from no NPC.
fn offered_by_item(state: &State, d: &Dialog) -> bool {
    matches!(state, State::Using { quest, starts: true, .. } if *quest == d.quest_id) && d.page == 4 && d.object_id == 0
}

/// Whether a monster `straight` m away is worth a walk of `walk` m: not one far round (behind a wall,
/// on another floor), unless it is what we came for (`wanted`: in a siege, a guide's step).
fn walk_worth_it(walk: f32, straight: f32, wanted: bool) -> bool {
    wanted || walk <= 2.0 * straight + 10.0
}

/// A path that is over at once although the target is `straight` m away: it leads below or above it
/// (2026-12-27: 54 walks on the spot under a monster 11 m up).
fn ends_short(path: &[Position], straight: f32, stop_short: f32) -> bool {
    path.is_empty() && straight > stop_short + 1.0
}

/// Whether the monster that died is the target the server called invalid a moment ago.
fn just_dropped(target: u32, since: Duration, died: u32) -> bool {
    target == died && since < Duration::from_secs(5)
}

fn to_points(path: &[Position]) -> Vec<[f32; 3]> {
    path.iter().map(|p| [p.x, p.y, p.z]).collect()
}

/// Cuts the last `short` meters off a path (stopping in weapon range of a target), and drops
/// corners on top of the start.
fn trim_path(from: Position, mut corners: Vec<Position>, short: f32) -> Vec<Position> {
    let mut left = short;
    while left > 0.0 && !corners.is_empty() {
        let end = corners[corners.len() - 1];
        let prev = if corners.len() >= 2 { corners[corners.len() - 2] } else { from };
        let seg = prev.distance(&end);
        if seg > left {
            let k = (seg - left) / seg;
            let last = corners.len() - 1;
            corners[last] = Position {
                x: prev.x + (end.x - prev.x) * k,
                y: prev.y + (end.y - prev.y) * k,
                z: prev.z + (end.z - prev.z) * k,
                heading: 0,
            };
            break;
        }
        left -= seg;
        corners.pop();
    }
    corners.retain(|c| c.distance_2d(&from) > 0.3);
    corners
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dangerous_ways_wait_longer() {
        let mins = |n| way_hold(n).as_secs() / 60;
        assert_eq!([mins(1), mins(2), mins(3), mins(4), mins(5), mins(40)], [5, 10, 20, 40, 60, 60]);
    }

    /// A leader in mid-air, on a flight transport, doesn't make the ground we stand on a small piece.
    #[test]
    fn no_path_to_someone_in_the_air_is_not_stuck() {
        let talk = Goal::Talk { object_id: 1, npc: 2, quest: 3 };
        assert!(!says_where_we_stand(&Goal::Follow, false) && !says_where_we_stand(&Goal::Rally, false));
        assert!(says_where_we_stand(&Goal::Follow, true) && says_where_we_stand(&Goal::Rally, true));
        // an NPC off the navmesh does count, a monster never
        assert!(says_where_we_stand(&talk, false) && says_where_we_stand(&Goal::Wander, false));
        assert!(!says_where_we_stand(&Goal::Attack(1), true));
    }

    /// Theobomos: 798200 (3038) stands in a crater whose walls are too steep to walk. No way there from the land
    /// around it or from a landing, and the crater isn't the map's main ground.
    #[test]
    fn a_crater_without_a_way_in() {
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, 210060000)) else {
            eprintln!("no nav/210060000.nav, skipping");
            return;
        };
        let nav = NavMap::new(file);
        nav.load_all();
        let p = |x, y, z| Position { x, y, z, heading: 0 };
        let (land, doctor) = (p(2542.9, 1590.9, 57.1), p(2707.04, 1655.61, 48.625));
        // monsters around the crater, one in it
        let spawns = [p(2636.0, 1882.95, 61.25), p(2669.28, 1629.96, 52.44), p(2673.8, 1512.95, 60.38), p(2854.66, 1437.5, 44.87)];
        assert!(on_main_ground(&nav, land, &spawns) && !on_main_ground(&nav, doctor, &spawns));
        assert!(!on_main_ground(&nav, land, &[]));
        // (the flight to the town, and a made-up one into the crater)
        let town = p(2234.9, 2284.5, 51.0);
        assert!(!leads_to(&nav, &[town, land], doctor));
        assert!(leads_to(&nav, &[town, p(2737.62, 1692.53, 53.43)], doctor));
    }

    #[test]
    fn errands_and_binding() {
        assert!(Goal::Sell { object_id: 0 }.errand_npc() && !Goal::Follow.errand_npc());
        assert!(Goal::Bind { object_id: 0 }.waits_for_safety() && !Goal::Sell { object_id: 0 }.waits_for_safety());
    }

    /// Against `nav/120010000.nav`: Therf (quest 2945) in Pandaemonium's walled training ground,
    /// which the navmesh doesn't join to the city (seen 2026-11-15: every Asmodian shelved 2945).
    /// No walk joins it in the server geodata either: it is an arena entered through Garm's
    /// dialog (`therf_through_the_arena_teleports`); the straight stretch is the fallback.
    /// An opened loot stays open only while we are at that corpse's loot; anything else (a fight,
    /// a heal, a walk) closes it (2026-11-27: bots walked on in the looting animation).
    /// The Abyss teleport towers ask before they teleport: yes only to the tower we are using as
    /// a teleporter hop (not a portal's, not another tower's, not when we've moved on).
    #[test]
    fn teleport_question_answered_for_our_tower_only() {
        let now = Instant::now();
        let hopping = |hop| State::Hopping { object_id: 7, hop, quest: 1472, since: now, asked: false };
        assert!(teleport_wanted(&hopping(Hop::Teleporter { loc_id: 5 }), 7));
        assert!(!teleport_wanted(&hopping(Hop::Teleporter { loc_id: 5 }), 8));
        assert!(!teleport_wanted(&hopping(Hop::Portal { dialog: None }), 7));
        assert!(!teleport_wanted(&State::Idle { until: now }, 7));
    }

    #[test]
    fn loot_left_open_gets_closed() {
        let now = Instant::now();
        assert!(loot_still_open(&State::Looting { corpse: 7, since: now }, 7));
        assert!(!loot_still_open(&State::Looting { corpse: 8, since: now }, 7));
        assert!(!loot_still_open(&State::Idle { until: now }, 7));
        assert!(!loot_still_open(&State::Attacking { target: 9, since: now, next_hit: now }, 7));
    }

    /// Kimeia (203996, quest 14022) stands on her own bit of navmesh, and so does flight NPC 205250
    /// at the other end of Eltnen (2026-12-23: 546 and 574 gave her up from there).
    #[test]
    fn from_one_bit_of_navmesh_to_another() {
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, 210020000)) else {
            eprintln!("no nav/210020000.nav, skipping");
            return;
        };
        let nav = NavMap::new(file);
        nav.load_all();
        let at = |x, y| nav.snap([x, y, 260.0]).or_else(|| [100.0, 150.0, 200.0, 300.0, 350.0, 400.0].iter().find_map(|&z| nav.snap([x, y, z])));
        let kimeia = Position { x: 178.628, y: 1218.71, z: 290.2959, heading: 0 };
        let from = at(928.0, 2224.0).map(|p| Position { x: p[0], y: p[1], z: p[2], heading: 0 }).expect("ground beside 205250");
        let t = Instant::now();
        let (last, first) = (last_stretch(&nav, from, kimeia).is_some(), first_stretch(&nav, from, kimeia).is_some());
        let failed = t.elapsed();
        let t = Instant::now();
        let both = both_stretches(&nav, from, kimeia);
        eprintln!("from {from:?}: last {last}, first {first} in {failed:?}; both {:?} corners in {:?}", both.as_ref().map(Vec::len), t.elapsed());
        assert!(last || first || both.is_some());
        // a goal nothing leads to costs little
        let nowhere = Position { z: kimeia.z + 400.0, ..kimeia };
        let t = Instant::now();
        assert!(both_stretches(&nav, from, nowhere).is_none() && last_stretch(&nav, from, nowhere).is_none());
        eprintln!("nowhere in {:?}", t.elapsed());
    }

    /// Rides against walks (`ride_pays`), as 553 stood in Pandaemonium: 3,333 teleports between two statues,
    /// a last stretch to the NPC from the end of each.
    #[test]
    fn rides_that_get_us_nearer() {
        // no walk at all from here: any ride that leads there
        assert!(ride_pays(None, None, 400.0, false) && ride_pays(None, None, 400.0, true));
        // a last stretch from here too: only a ride that saves much of it, or leads there by a real path
        assert!(!ride_pays(None, Some(197.0), 400.0, true) && ride_pays(None, Some(1935.0), 900.0, true));
        assert!(ride_pays(None, Some(197.0), 400.0, false));
        assert!(ride_pays(Some(1000.0), None, 600.0, false) && !ride_pays(Some(1000.0), None, 800.0, false));
    }

    /// Against the navmesh: both ends of the rides that 553 and 574 took back and forth have a last stretch to
    /// the NPC, so one of them walks.
    #[test]
    fn a_last_stretch_from_both_ends_of_the_rides() {
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let at = |x, y, z| Position { x, y, z, heading: 0 };
        for (map, npc, ends) in [
            (120010000, at(1112.78, 1291.11, 231.783), [at(1178.5159, 1170.1064, 207.97896), at(1034.8004, 1473.1919, 213.4775)]),
            (210020000, at(178.628, 1218.71, 290.2959), [at(1779.84, 883.6, 422.03), at(688.5, 432.85, 332.02)]),
        ] {
            let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, map)) else { return };
            let nav = NavMap::new(file);
            nav.load_all();
            let stretch = |f: Position| path_len([f.x, f.y, f.z], &last_stretch(&nav, f, npc).unwrap());
            let [a, b] = ends.map(stretch);
            let ride = 5.0 * RUN_SPEED + FLIGHT_OVERHEAD;
            assert!(!(ride_pays(None, Some(a), ride + b, true) && ride_pays(None, Some(b), ride + a, true)), "{map}: {a} {b}");
        }
    }

    #[test]
    fn into_and_out_of_the_pandaemonium_training_ground() {
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, 120010000)) else {
            eprintln!("no nav/120010000.nav, skipping");
            return;
        };
        let nav = NavMap::new(file);
        nav.load_all();
        let at = |x, y, z| Position { x, y, z, heading: 0 };
        let (city, therf, balder) = (at(1198.1, 1587.4, 214.3), at(933.43, 1601.21, 223.77), at(1469.0, 1466.0, 177.0));
        assert!(nav.find_path([city.x, city.y, city.z], [therf.x, therf.y, therf.z]).is_none(), "the navmesh joins it now: test no longer needed");
        let t = Instant::now();
        let down = last_stretch(&nav, city, therf).expect("a way down to Therf");
        eprintln!("down: {} corners in {:?}, last {:?}", down.len(), t.elapsed(), &down[down.len().saturating_sub(2)..]);
        assert_eq!(*down.last().unwrap(), [therf.x, therf.y, therf.z]);
        let straight = down[down.len() - 2];
        assert!(((straight[0] - therf.x).powi(2) + (straight[1] - therf.y).powi(2)).sqrt() <= LAST_STRETCH + 1.0);
        // and back out to Balder (the hand-in): no stretch near Balder helps, the start does
        assert!(last_stretch(&nav, therf, balder).is_none());
        let t = Instant::now();
        let up = first_stretch(&nav, therf, balder).expect("a way out of the training ground");
        eprintln!("up: {} corners in {:?}, first {:?}", up.len(), t.elapsed(), up[0]);
        assert!(nav.find_path(up[0], [balder.x, balder.y, balder.z]).is_some());
    }

    /// Against the server data and `nav/120010000.nav`: Therf (quest 2945) stands in the walled
    /// training arena, which Garm's dialog (ENTER_PVP) takes you into and Gunnar's (LEAVE_PVP)
    /// out of; both are same-map flights, each end walkable from where the bots come.
    #[test]
    fn therf_through_the_arena_teleports() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, 120010000)) else {
            eprintln!("no nav/120010000.nav, skipping");
            return;
        };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let nav = NavMap::new(file);
        nav.load_all();
        let flights = crate::quests::flights(&data, aion_data::QuestRace::Asmodians);
        let find = |npc: u32| *flights[&120010000].iter().find(|f| f.npc == npc).expect("arena flight");
        let (garm, gunnar) = (find(204089), find(204087));
        assert_eq!((garm.dialog, gunnar.dialog), (Some(36), Some(37)));
        assert_eq!(garm.hop(), Hop::Portal { dialog: Some(36) });
        let p = |q: Position| [q.x, q.y, q.z];
        let (therf, balder) = ([933.43, 1601.21, 223.77], [1469.0, 1466.0, 177.0]);
        assert!(nav.find_path(balder, therf).is_none(), "the navmesh joins the arena now");
        assert!(nav.find_path(balder, p(garm.start)).is_some(), "Balder to Garm");
        assert!(nav.find_path(p(garm.end), therf).is_some(), "into the arena to Therf");
        assert!(nav.find_path(therf, p(gunnar.start)).is_some(), "Therf to Gunnar");
        assert!(nav.find_path(p(gunnar.end), balder).is_some(), "out of the arena to Balder");
        // not for Elyos; theirs is in Sanctum
        let elyos = crate::quests::flights(&data, aion_data::QuestRace::Elyos);
        assert!(elyos.get(&120010000).is_none_or(|v| v.iter().all(|f| f.dialog.is_none())));
        assert!(elyos[&110010000].iter().any(|f| f.npc == 203764 && f.dialog == Some(36)));
    }

    /// Against `nav/210060000.nav`: Theobomos's broker Unirunerk (798218) stands on a spot the
    /// navmesh doesn't reach; bots jumped at it from 900 m away ~600 times each (2026-11-22).
    /// Talking needs only 5 m: a point within reach does.
    #[test]
    fn theobomos_broker_within_reach() {
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, 210060000)) else {
            eprintln!("no nav/210060000.nav, skipping");
            return;
        };
        let nav = NavMap::new(file);
        nav.load_all();
        let at = |x, y, z| Position { x, y, z, heading: 0 };
        let (broker, from) = (at(2209.1, 2099.74, 62.04), at(2206.9, 2096.2, 61.8));
        assert!(nav.find_path([from.x, from.y, from.z], [broker.x, broker.y, broker.z]).is_none(), "the navmesh reaches the spot now");
        let path = within_reach(&nav, from, broker, NPC_REACH).expect("a point within reach");
        let end = *path.last().unwrap();
        assert!(((end[0] - broker.x).powi(2) + (end[1] - broker.y).powi(2)).sqrt() <= NPC_REACH);
    }

    #[test]
    fn reconnects_back_off() {
        assert_eq!([0, 1, 2, 3, 4, 5, 8, 30].map(|n| backoff(10, n)), [10, 10, 10, 20, 40, 80, 600, 600]);
        // a longer base wait (stranded in an instance) is never cut short
        assert_eq!(backoff(INSTANCE_DESTROY_WAIT, 9), INSTANCE_DESTROY_WAIT.max(MAX_RECONNECT_WAIT));
    }

    #[test]
    fn runs_through_re_approaches_until_the_target_loses_hp() {
        let t0 = Instant::now();
        let later = t0 + Duration::from_secs(30);
        let first = fight_clock(None, 7, 100, t0);
        assert_eq!(first.since, t0);
        // no damage since: re-approaching doesn't restart it, nor does the target healing
        assert_eq!(fight_clock(Some(first), 7, 100, later).since, t0);
        let hurt = fight_clock(Some(first), 7, 90, later);
        assert_eq!(hurt.since, later);
        assert_eq!(fight_clock(Some(hurt), 7, 95, later + TARGET_TIMEOUT).since, later);
        // another target
        assert_eq!(fight_clock(Some(first), 8, 100, later).since, later);
    }

    #[test]
    fn mixed_bots_spread_every_class_over_both_races() {
        // any 12 consecutive indices: each race gets each starting class once
        for start in [0, 400, 501] {
            for (race, parity) in [(Race::Elyos, 0), (Race::Asmodian, 1)] {
                let classes: Vec<StartClass> = (start..start + 12)
                    .filter(|i| i % 2 == parity)
                    .map(|i| start_class(ClassChoice::Mixed, RaceChoice::Mixed, i))
                    .collect();
                for c in ALL_CLASSES {
                    assert_eq!(classes.iter().filter(|&&x| x == c).count(), 1, "{race:?} from {start}: {classes:?}");
                }
            }
        }
        // the two Asmodian mages among 24 bots ascend differently
        let mages: Vec<u32> = (0..24)
            .filter(|i| i % 2 == 1 && start_class(ClassChoice::Mixed, RaceChoice::Mixed, *i) == StartClass::Mage)
            .collect();
        assert_eq!(mages.len(), 2);
        let plans: Vec<_> = mages
            .iter()
            .map(|&i| crate::quests::planned_advanced_class("mixed", 6, class_slot(RaceChoice::Mixed, ClassChoice::Mixed, i)))
            .collect();
        assert_ne!(plans[0], plans[1]);
        // a single race still cycles every six
        assert_eq!(start_class(ClassChoice::Mixed, RaceChoice::Asmodian, 2), StartClass::Mage);
    }

    #[test]
    fn take_off_points_reach_across_the_fly_area() {
        use aion_data::{Prism, TravelData};
        let mut t = TravelData::default();
        t.fly_zones.insert(1, vec![Prism { points: vec![[0.0, 0.0], [500.0, 0.0], [500.0, 200.0], [0.0, 200.0]], bottom: 100.0, top: 220.0 }]);
        // an island round the goal, and the mainland from x = 420 on
        let snap = |p: [f32; 3]| {
            let z = if p[0] <= 100.0 { 200.0 } else if p[0] >= 420.0 { 180.0 } else { return None };
            ((p[2] - z).abs() <= 8.0).then_some([p[0], p[1], z])
        };
        let goal = Position { x: 60.0, y: 100.0, z: 200.0, heading: 0 };
        let far = |reach| fly_points(&t, 1, goal, reach, (140.0, 200.0), snap).into_iter().filter(|p| p.x >= 420.0).count();
        assert_eq!(far(190.0), 0);
        assert!(far(420.0) > 0);
        assert!(fly_points(&t, 1, goal, 420.0, (140.0, 200.0), snap).iter().all(|p| t.can_fly_at(1, p.x, p.y, p.z + 1.0)));
    }

    #[test]
    fn heights_of_the_fly_areas_around() {
        use aion_data::{Prism, TravelData};
        let square = |to: f32, bottom, top| Prism { points: vec![[0.0, 0.0], [to, 0.0], [to, to], [0.0, to]], bottom, top };
        let mut t = TravelData::default();
        t.fly_zones.insert(1, vec![square(100.0, 20.0, 300.0), square(50.0, 280.0, 500.0), square(100.0, 900.0, 990.0)]);
        let at = |x: f32, z: f32| Position { x, y: 10.0, z, heading: 0 };
        assert_eq!(zone_heights(&t, 1, at(80.0, 200.0)), Some((20.0, 288.0)));
        assert_eq!(zone_heights(&t, 1, at(10.0, 290.0)), Some((20.0, 488.0)));
        // just under one: a flight can end there
        assert_eq!(zone_heights(&t, 1, at(80.0, 14.0)), Some((20.0, 288.0)));
        assert_eq!(zone_heights(&t, 1, at(150.0, 200.0)), None);
        assert_eq!(zone_heights(&t, 2, at(80.0, 200.0)), None);
    }

    /// 2026-12-25, bot 519: portal 730062 floats 7.8 m over the ground, and a flight to it ends 0.5 m higher.
    #[test]
    fn a_flight_to_a_portal_just_over_the_ground() {
        let (portal, end) = (373.958, 374.458);
        let ground = portal - 7.76;
        // one landed under the portal's own height, the other stayed up: so the end of the flight says it
        assert!(!up_in_the_air(portal, Some(ground)));
        assert!(up_in_the_air(end, Some(ground)));
        assert!(!up_in_the_air(ground + 1.5, Some(ground)));
        assert!(up_in_the_air(portal, None));
    }

    /// Against the server data and Morheim's navmesh: 24023's 204408 stands on a roof only a flight from the
    /// north rim of its fly area reaches. In and out again, unhasted, and how long the look takes. (No walls:
    /// those need the geodata.)
    #[test]
    fn a_flight_to_the_roof_in_morheim() {
        const MORHEIM: u32 = 220020000;
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, MORHEIM)) else { return };
        let nav = NavMap::new(file);
        nav.load_all();
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let t = &data.travel;
        let xyz = |p: Position| [p.x, p.y, p.z];
        let from = Position { x: 2638.54, y: 1675.39, z: 97.77, heading: 0 };
        let roof = Position { x: 1728.0, y: 1120.0, z: 207.0, heading: 0 };
        assert!(nav.find_path(xyz(from), xyz(roof)).is_none());
        for speed in [6.78f32, 12.6] {
            let reach = (BASE_FLY_TIME as f32 - FP_MARGIN) * speed;
            for (name, center) in [("in", roof), ("out", roof)] {
                let started = Instant::now();
                let points = fly_points(t, MORHEIM, center, reach, zone_heights(t, MORHEIM, center).unwrap(), |p| nav.snap(p));
                let walkable: Vec<_> = points.iter().copied().filter(|p| nav.find_path(xyz(from), xyz(*p)).is_some()).collect();
                let looked = started.elapsed();
                let route = walkable.iter().take(FLY_POINTS_TRIED as usize).find(|&&p| {
                    let (a, b) = if name == "in" { (p, center) } else { (center, p) };
                    plan_air_route(t, MORHEIM, a, b, BASE_FLY_TIME, BASE_FLY_TIME, speed).is_some()
                });
                eprintln!("{name} at {speed}: {} points, {} we can walk to, {route:?}, {looked:?}", points.len(), walkable.len());
                assert!(route.is_some(), "{name} at {speed}");
            }
        }
    }

    #[test]
    fn air_routes_stay_in_the_fly_area() {
        use aion_data::{MapInfo, Prism, TravelData};
        let p = |x, y, z| Position { x, y, z, heading: 0 };
        let mut t = TravelData::default();
        // map 1: a fly zone from z 100 to 160 over x, y 0..200; map 2: fly map with a no-fly hole
        t.fly_zones.insert(1, vec![Prism { points: vec![[0.0, 0.0], [200.0, 0.0], [200.0, 200.0], [0.0, 200.0]], bottom: 100.0, top: 160.0 }]);
        t.maps.insert(2, MapInfo { fly: true, ..Default::default() });
        t.no_fly_zones.insert(2, vec![Prism { points: vec![[90.0, 0.0], [110.0, 0.0], [110.0, 200.0], [90.0, 200.0]], bottom: 0.0, top: 1000.0 }]);

        // climbing straight towards the point over the target, then down
        let Some(AirRoute::Go(c)) = plan_air_route(&t, 1, p(10.0, 10.0, 100.0), p(150.0, 150.0, 105.0), 60, 60, RUN_SPEED) else { panic!() };
        assert_eq!(c.len(), 2);
        assert!(c[0].z == 130.0 && c[0].x == 150.0 && c[1].z > 105.0);
        // cruise capped by the zone's top: 25 m above 140 leaves the zone, 15 m doesn't
        let Some(AirRoute::Go(c)) = plan_air_route(&t, 1, p(10.0, 10.0, 140.0), p(20.0, 20.0, 140.0), 60, 60, RUN_SPEED) else { panic!() };
        assert_eq!(c[0].z, 155.0);
        // ground 10 m under the zone: no take-off; target out of the zone: no landing
        assert!(plan_air_route(&t, 1, p(10.0, 10.0, 90.0), p(20.0, 20.0, 110.0), 60, 60, RUN_SPEED).is_none());
        assert!(plan_air_route(&t, 1, p(10.0, 10.0, 110.0), p(250.0, 20.0, 110.0), 60, 60, RUN_SPEED).is_none());
        // not enough flight time now, but after regenerating
        assert!(matches!(plan_air_route(&t, 1, p(10.0, 10.0, 100.0), p(190.0, 190.0, 100.0), 20, 60, RUN_SPEED), Some(AirRoute::Wait(_))));
        // the no-fly strip on map 2 blocks crossing it
        assert!(plan_air_route(&t, 2, p(50.0, 50.0, 10.0), p(150.0, 50.0, 10.0), 60, 60, RUN_SPEED).is_none());
        assert!(matches!(plan_air_route(&t, 2, p(10.0, 50.0, 10.0), p(80.0, 50.0, 10.0), 60, 60, RUN_SPEED), Some(AirRoute::Go(_))));
        // Altgard, quest 24011: an NPC 150 m up. Up, across and down (332 m) takes longer than
        // 60 s at run speed; the diagonal climb (~245 m) fits, and at a faster flying speed too
        t.fly_zones.insert(3, vec![Prism { points: vec![[1500.0, 1700.0], [1800.0, 1700.0], [1800.0, 2000.0], [1500.0, 2000.0]], bottom: 240.0, top: 440.0 }]);
        let (from, to) = (p(1740.2, 1867.6, 257.2), p(1620.7, 1806.7, 406.0));
        let Some(AirRoute::Go(c)) = plan_air_route(&t, 3, from, to, 60, 60, RUN_SPEED) else { panic!() };
        assert_eq!(c.len(), 2);
        assert!(matches!(plan_air_route(&t, 3, from, to, 60, 60, 9.0), Some(AirRoute::Go(_))));
        // going down, slowed (soul sickness: 4.5 m/s seen): the straight line, even with little
        // flight time left (after waiting)
        let (top, foot) = (p(1620.7, 1806.7, 406.0), p(1674.4, 1900.0, 256.8));
        let Some(AirRoute::Go(c)) = plan_air_route(&t, 3, top, foot, 60, 60, 4.5) else { panic!() };
        assert_eq!(c.len(), 1);
        assert!(matches!(plan_air_route(&t, 3, top, foot, 12, 60, 4.5), Some(AirRoute::Wait(_))));
    }

    #[test]
    fn monsters_on_the_way() {
        use aion_client::world::Npc;
        use aion_proto::game::sm::NpcInfo;
        let p = |x: f32, y: f32| Position { x, y, z: 0.0, heading: 0 };
        let npc = |id: u32, at: Position, creature_type: u8, level: u8| Npc {
            target: None,
            info: NpcInfo { object_id: id, template_id: 1, creature_type, state: 0, position: at, hp_percent: 100, max_hp: 100, level, player: false, creator: 0, speed: 0.0, attack_speed: 0 },
            position: at,
            destination: None,
            hp_percent: 100,
            dead: false,
            lootable: false,
            abnormals: 0,
            effects: Vec::new(),
            moved: Instant::now(),
            seen: Instant::now(),
        };
        let mut w = World::new(1, 1, p(0.0, 0.0));
        // aggressive 12 m off the start but 3 m off the path 15 m ahead; a passive one on the path;
        // a strong aggressive one on the path
        w.npcs.insert(10, npc(10, p(15.0, 3.0), 8, 5));
        w.npcs.insert(11, npc(11, p(5.0, 0.0), 0, 5));
        w.npcs.insert(12, npc(12, p(5.0, -2.0), 8, 20));
        let ahead = [p(0.0, 0.0), p(5.0, 0.0), p(10.0, 0.0), p(15.0, 0.0)];
        let none = HashMap::new();
        assert_eq!(path_threat(&w, &none, 7, &ahead).map(|t| t.0), Some(10));
        // blacklisted (unreachable): skipped
        let bl = HashMap::from([(10, Instant::now())]);
        assert_eq!(path_threat(&w, &bl, 7, &ahead), None);
        // given up on, then it hit us or turned on us: a threat again; a hit from before we gave
        // up on it doesn't count
        let before = Instant::now() - Duration::from_secs(1);
        let bl_before = HashMap::from([(10, before)]);
        w.attacked_by = Some((10, before));
        assert_eq!(path_threat(&w, &bl, 7, &ahead), None);
        w.attacked_by = Some((10, Instant::now()));
        assert_eq!(path_threat(&w, &bl_before, 7, &ahead).map(|t| t.0), Some(10));
        w.attacked_by = None;
        w.targeted_by.insert(10, Instant::now());
        assert_eq!(path_threat(&w, &bl_before, 0, &[]).map(|t| t.0), Some(10));
        w.targeted_by.insert(10, before);
        assert_eq!(path_threat(&w, &bl, 0, &[]), None);
        w.targeted_by.clear();
        // whatever hits us comes first, whatever its level
        w.attacked_by = Some((12, Instant::now()));
        assert_eq!(path_threat(&w, &none, 7, &ahead).map(|t| t.0), Some(12));
        assert_eq!(path_threat(&w, &none, 0, &[]).map(|t| t.0), Some(12));
        // one we hold: only when no other is on us
        w.targeted_by.insert(10, Instant::now());
        assert_eq!(next_threat(&w, &[12], &none, 0, &[]).map(|t| t.0), Some(10));
        w.targeted_by.clear();
        assert_eq!(next_threat(&w, &[12], &none, 0, &[]).map(|t| t.0), Some(12));

        // a player of the other race standing by: left alone, on the path or not
        let mut player = npc(20, p(5.0, 1.0), 0, 0);
        player.info.player = true;
        player.info.template_id = 0;
        assert!(player.info.is_enemy_player() && !player.info.is_attackable());
        w.npcs.insert(20, player);
        w.attacked_by = None;
        assert_eq!(path_threat(&w, &none, 7, &ahead).map(|t| t.0), Some(10));
        assert_eq!(player_attacker(&w, &none), None);
        // once it hits us it is fought back, before a monster that hits us too, and for longer
        w.attacked_by = Some((20, Instant::now()));
        assert_eq!(path_threat(&w, &none, 0, &[]).map(|t| t.0), Some(20));
        w.attacked_by = Some((20, Instant::now() - Duration::from_secs(6)));
        assert_eq!(player_attacker(&w, &none).map(|t| t.0), Some(20));
        w.attacked_by = Some((20, Instant::now() - Duration::from_secs(11)));
        assert_eq!(player_attacker(&w, &none), None);
        // not a dead one, not one given up as out of reach, not a friendly player
        w.attacked_by = Some((20, Instant::now()));
        assert_eq!(player_attacker(&w, &HashMap::from([(20, Instant::now())])), None);
        w.npcs.get_mut(&20).unwrap().dead = true;
        assert_eq!(player_attacker(&w, &none), None);
        w.npcs.get_mut(&20).unwrap().dead = false;
        w.npcs.get_mut(&20).unwrap().info.creature_type = 0x26;
        assert_eq!(player_attacker(&w, &none), None);

        // a pack (two aggressive ones 4 m apart) next to the path: not pulled, but counted as exposure
        let mut w = World::new(1, 1, p(0.0, 0.0));
        w.npcs.insert(30, npc(30, p(10.0, 3.0), 8, 5));
        w.npcs.insert(31, npc(31, p(12.0, 6.0), 8, 5));
        w.npcs.insert(32, npc(32, p(40.0, 30.0), 8, 5));
        assert_eq!(path_threat(&w, &none, 7, &ahead), None);
        let route = sample_path([0.0, 0.0, 0.0], &[[20.0, 0.0, 0.0]], 4.0);
        let mut exposed = pack_exposure(&w, &route, &|_| THREAT_RADIUS);
        exposed.sort();
        assert_eq!(exposed, vec![30, 31]);
        assert!(pack_exposure(&w, &sample_path([0.0, -30.0, 0.0], &[[20.0, -30.0, 0.0]], 4.0), &|_| THREAT_RADIUS).is_empty());

        // targets: a lone one 20 m away beats one 10 m away next to two aggressive ones
        let mut w = World::new(1, 1, p(0.0, 0.0));
        w.npcs.insert(20, npc(20, p(10.0, 0.0), 0, 5));
        w.npcs.insert(21, npc(21, p(12.0, 2.0), 8, 5));
        w.npcs.insert(22, npc(22, p(12.0, -2.0), 8, 5));
        w.npcs.insert(23, npc(23, p(-20.0, 0.0), 0, 5));
        assert_eq!(w.nearest_attackable(30.0, 7, &|id| id == 21 || id == 22).map(|n| n.info.object_id), Some(23));
    }

    /// The page a quest object shows after its use bar is answered (item 45); a window closing, a
    /// greeting, or a page while we aren't using anything changes nothing.
    #[test]
    fn a_page_after_the_use_bar() {
        let now = Instant::now();
        let using = State::Using { quest: 1141, until: now, items: 0, starts: false };
        let page = |page, quest_id| Dialog { object_id: 5, page, quest_id };
        assert!(page_after_bar(&using, &page(1352, 1141)));
        assert!(!page_after_bar(&using, &page(0, 1141)) && !page_after_bar(&using, &page(1011, 0)));
        assert!(!page_after_bar(&State::Idle { until: now }, &page(1352, 1141)));
        // an item's own question comes from no NPC
        assert!(!offered_by_item(&using, &Dialog { object_id: 0, page: 4, quest_id: 1141 }));
        let using = State::Using { quest: 1141, until: now, items: 0, starts: true };
        let asks = |object_id, page, quest_id| offered_by_item(&using, &Dialog { object_id, page, quest_id });
        assert!(asks(0, 4, 1141) && !asks(5, 4, 1141) && !asks(0, 4, 1142) && !asks(0, 0, 1141));
        // and the talk presses that page's button
        let (mut run, _) = TalkRun::start(5, 700000, 1141, 0, vec![(dialog_action::SETPRO1 + 1, vec![1])], 1);
        assert!(matches!(run.on_page(page(1352, 1141), &|_| quest_status::START), TalkStep::Send(_)));
    }

    #[test]
    fn trim_path_stops_short() {
        let p = |x: f32, y: f32| Position { x, y, z: 0.0, heading: 0 };
        let path = trim_path(p(0.0, 0.0), vec![p(0.0, 0.0), p(10.0, 0.0), p(10.0, 1.0)], 2.0);
        assert_eq!(path.len(), 1);
        assert!((path[0].x - 9.0).abs() < 1e-4 && path[0].y == 0.0, "{path:?}");
        assert!(trim_path(p(0.0, 0.0), vec![p(1.0, 0.0)], 5.0).is_empty());
    }

    #[test]
    fn air_routes_stay_clear_of_shields() {
        let p = |x: f32, y: f32, z: f32| Position { x, y, z, heading: 0 };
        let mut t = aion_data::TravelData::default();
        t.maps.insert(9, aion_data::MapInfo { fly: true, ..Default::default() });
        let (from, to) = (p(0.0, 0.0, 100.0), p(200.0, 0.0, 100.0));
        assert!(matches!(plan_air_route_with(&t, 9, from, to, 60, 60, RUN_SPEED, |_, _| true), Some(AirRoute::Go(_))));
        // a dome over the landing, up to 20 m above it: only the lowest cruise height gets under
        let dome = |_: [f32; 3], b: [f32; 3]| !(b[0] > 150.0 && b[2] > 106.0);
        let Some(AirRoute::Go(c)) = plan_air_route_with(&t, 9, from, to, 60, 60, RUN_SPEED, dome) else { panic!() };
        assert!(c.iter().all(|q| q.z <= 106.0), "{c:?}");
        // a wall all the way up between the two: no flight
        let wall = |a: [f32; 3], b: [f32; 3]| (a[0] < 100.0) == (b[0] < 100.0);
        assert!(plan_air_route_with(&t, 9, from, to, 60, 60, RUN_SPEED, wall).is_none());
    }

    #[test]
    fn air_routes_go_over_and_round_walls() {
        use aion_nav::{geo::GeoMap, walls::block, Walls};
        let p = |x: f32, y: f32, z: f32| Position { x, y, z, heading: 0 };
        let mut t = aion_data::TravelData::default();
        t.maps.insert(9, aion_data::MapInfo { fly: true, ..Default::default() });
        let (from, to) = (p(10.0, 200.0, 100.0), p(110.0, 200.0, 100.0));
        let route = |walls: &Walls| match plan_air_route_with(&t, 9, from, to, 60, 60, RUN_SPEED, |a, b| !walls.in_the_way(a, b, &[])) {
            Some(AirRoute::Go(c)) => Some(c),
            _ => None,
        };
        let walls = |blocks: Vec<_>| Walls::new(GeoMap::from_parts(9, blocks, None));
        // a wall 40 m high right before the target: over it
        let c = route(&walls(vec![block([90.0, 0.0, 90.0], [92.0, 400.0, 140.0])])).unwrap();
        assert!(c[0].z == 145.0 && c.len() == 3, "{c:?}");
        // a tower: round it
        let c = route(&walls(vec![block([50.0, 190.0, 0.0], [70.0, 210.0, 500.0])])).unwrap();
        assert!(c.len() == 4 && (c[1].y - 200.0).abs() == 25.0, "{c:?}");
        // a room with the target in it: no flight, nor out of it
        let room = vec![block([100.0, 190.0, 99.0], [120.0, 210.0, 99.5]), block([100.0, 190.0, 105.0], [120.0, 210.0, 106.0]), block([100.0, 190.0, 99.0], [101.0, 210.0, 106.0])];
        let room = walls(room);
        assert_eq!(route(&room), None);
        assert!(plan_air_route_with(&t, 9, to, from, 60, 60, RUN_SPEED, |a, b| !room.in_the_way(a, b, &[])).is_none());
    }

    #[test]
    fn way_out_goals_are_the_ones_leading_elsewhere() {
        assert!(!Goal::Wander.way_out());
        assert!(!Goal::Attack(1).way_out());
        assert!(!Goal::Loot(1).way_out());
        assert!(Goal::Follow.way_out());
        assert!(Goal::Reach { quest: 1, npc: None }.way_out());
        assert!(Goal::Talk { object_id: 1, npc: 2, quest: 3 }.way_out());
        assert!(Goal::Sell { object_id: 0 }.way_out());
    }

    #[test]
    fn names_are_letters_only() {
        assert_eq!(character_name(0, 0), "Bota");
        assert_eq!(character_name(27, 0), "Botbb");
        assert!(character_name(123456, 2).chars().all(|c| c.is_ascii_alphabetic()));
        assert!(character_name(123456, 3).len() <= 16);
    }

    /// "Keeps dying" holds double (30 min, 1 h, 2 h, 4 h, then 4 h) and start over after a
    /// level-up.
    #[test]
    fn solo_death_holds_double_until_a_level_up() {
        let mins = |d: Duration| d.as_secs() / 60;
        let mut held = (0, 26);
        let holds: Vec<u64> = (0..5).map(|_| mins(solo_deaths_hold(&mut held, 26))).collect();
        assert_eq!(holds, [30, 60, 120, 240, 240]);
        assert_eq!(mins(solo_deaths_hold(&mut held, 27)), 30, "levelled since the last one");
        assert_eq!(mins(solo_deaths_hold(&mut held, 27)), 60);
    }

    /// Two deaths in Kromede's Trial at one level hold its quest, however far apart; a level
    /// gained in between starts the count anew.
    #[test]
    fn two_deaths_at_a_level_are_too_hard() {
        let mut deaths = (0, 40);
        assert!(!too_hard_for_now(&mut deaths, 40));
        assert!(!too_hard_for_now(&mut deaths, 41), "levelled since the first");
        assert!(too_hard_for_now(&mut deaths, 41));
        assert!(!too_hard_for_now(&mut deaths, 41), "held once, counting anew");
    }

    /// The logout from an instance: not on the way somewhere (a door's key, an exit), nor while
    /// Return is being cast; hunting and wandering about don't put it off.
    #[test]
    fn stranded_only_with_nothing_to_do() {
        let now = Instant::now();
        let at = |x: f32| Position { x, y: 0.0, z: 0.0, heading: 0 };
        let moving = |goal| State::Moving { mover: Mover::start(at(0.0), at(50.0), RUN_SPEED).0, goal };
        assert!(has_business(&moving(Goal::Reach { quest: 0, npc: None })), "to a door's key");
        assert!(has_business(&moving(Goal::Hop { object_id: 7, hop: Hop::Portal { dialog: None }, quest: 0 })));
        assert!(has_business(&moving(Goal::Sell { object_id: 0 })));
        for goal in [Goal::Wander, Goal::Attack(7), Goal::Loot(7)] {
            assert!(!has_business(&moving(goal)));
        }
        assert!(!has_business(&State::Idle { until: now }));

        let (soon, late) = (now + STRANDED_LEAVE, now + STRANDED_RELOG + Duration::from_secs(1));
        let idle = State::Idle { until: now };
        assert!(!gives_up_on_instance(now, &idle, soon) && gives_up_on_instance(now, &idle, late));
        assert!(gives_up_on_instance(now, &moving(Goal::Wander), late));
        assert!(!gives_up_on_instance(now, &State::Returning { skill: escape::RETURN_SKILL, until: late }, late));
    }

    /// Against the server data and `nav/300230000.nav`: from where Kromede's Trial puts us after a
    /// death, its exit 700949 is a short walk from the entrance; from the manor there is no walk to
    /// either exit, so only Return is left.
    #[test]
    fn kromedes_trial_ways_out() {
        const MAP: u32 = 300230000;
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        for (quest, map) in HOLD_UNTIL_LEVEL {
            assert!(data.solo(quest) && data.travel.solo_instance(map), "{quest} in {map}");
        }
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, MAP)) else {
            eprintln!("no nav/{MAP}.nav, skipping");
            return;
        };
        let nav = NavMap::new(file);
        nav.load_all();
        let walk = |from: [f32; 3], npc: u32| {
            let s = data.quests.spots(npc, MAP).next().unwrap();
            let (from, at) = (Position { x: from[0], y: from[1], z: from[2], heading: 0 }, Position { x: s.x, y: s.y, z: s.z, heading: 0 });
            let direct = nav.find_path([from.x, from.y, from.z], [at.x, at.y, at.z]);
            direct.or_else(|| within_reach(&nav, from, at, NPC_REACH)).map(|p| path_len([from.x, from.y, from.z], &p))
        };
        let (entrance, manor) = ([248.0, 244.0, 189.0], [686.0, 676.0, 201.0]);
        assert!(walk(entrance, 700949).is_some_and(|m| m < 30.0));
        assert!(walk(entrance, 700928).is_none());
        assert!(walk(manor, 700949).is_none() && walk(manor, 700928).is_none());
    }

    /// 2947's arena try in vars (var0 step, var4 kills, bits 24-29): a timeout or death sets
    /// var0 6 and the kills back to 0 (started over); 10 kills, then Garm's var0 7, is not.
    #[test]
    fn arena_try_started_over() {
        let vars = |var0: u32, kills: u32| var0 | kills << 24;
        assert!(vars_went_back(vars(5, 3), vars(6, 0)), "timer or death");
        assert!(!vars_went_back(vars(5, 9), vars(5, 10)), "the tenth kill");
        assert!(!vars_went_back(vars(5, 10), vars(7, 10)), "Garm after the win");
        assert!(!vars_went_back(vars(5, 0), vars(6, 0)), "no kill, nothing used up");
    }

    /// Against the server data and `nav/320090000.nav`: 2947 and 1922 run on a quest timer in
    /// one-player arenas, and every spirit's spawn spot in the Triniel arena (three cells behind
    /// doors 1, 2 and 10) is walkable from the entrance (the bots shot at the east cell's three
    /// through its closed door, 2026-11-28, and never went in).
    #[test]
    fn triniel_arena_cells_reachable() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        for (quest, map) in [(2947, 320090000), (1922, 310080000)] {
            assert!(data.quests.quests[&quest].script.timed(), "{quest} timed");
            assert!(data.travel.solo_instance(map), "{map} a solo instance");
        }
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, 320090000)) else {
            eprintln!("no nav/320090000.nav, skipping");
            return;
        };
        let nav = NavMap::new(file);
        nav.load_all();
        let entrance = [275.9, 295.7, 163.5];
        let spots: Vec<[f32; 3]> = data.quests.quests[&2947]
            .script
            .kill_npcs
            .iter()
            .flat_map(|&n| data.quests.spots(n, 320090000))
            .map(|s| [s.x, s.y, s.z])
            .collect();
        assert_eq!(spots.len(), 11, "4 + 4 + 3 spirits");
        for to in spots {
            assert!(nav.find_path(entrance, to).is_some(), "entrance to {to:?}");
        }
    }

    /// Templars, Gladiators, Assassins, Chanters and Aethertechs go right up to it, whatever their pull reaches.
    #[test]
    fn slowed_leaps() {
        let jump = |across| Leap { kind: LeapKind::Jump, from: [0.0; 3], to: [across, 0.0, 0.0] };
        assert!(jump_carries(&jump(3.5), RUN_SPEED) && jump_carries(&jump(3.5), 12.0));
        assert!(!jump_carries(&jump(3.5), 3.0) && jump_carries(&jump(0.8), 3.0) && !jump_carries(&jump(0.8), 0.6));
        // a glide goes on at our own speed
        let glide = Leap { kind: LeapKind::Glide, from: [0.0; 3], to: [24.0, 0.0, 0.0] };
        assert_eq!((Bot::leap_time(&glide, 6.0).as_secs(), Bot::leap_time(&glide, 12.0).as_secs()), (4, 2));
    }

    #[test]
    fn flying_speed_without_slows() {
        assert_eq!((fly_base(12.24, None), fly_base(4.5, None)), (12.24, FLY_SPEED));
        assert_eq!((fly_base(12.24, Some(RUN_SPEED * 1.13)), fly_base(4.5, Some(RUN_SPEED / 2.0))), (12.24, 9.0));
    }

    #[test]
    fn who_fights_from_afar() {
        // under the monster: no way; next to it: there
        assert!(ends_short(&[], 11.0, 1.0) && !ends_short(&[], 1.2, 1.05) && !ends_short(&[Position::default()], 11.0, 1.0));
        assert!(just_dropped(7, Duration::from_secs(1), 7) && !just_dropped(7, Duration::from_secs(10), 7) && !just_dropped(7, Duration::ZERO, 8));
        // far off: an opener, then only its follow-up; up close no Smite
        assert_eq!(attacks_for(false, false, false, false), Attacks::NoFillers);
        assert_eq!(attacks_for(false, false, false, true), Attacks::FollowUps);
        assert_eq!(attacks_for(false, false, true, true), Attacks::NoFillers);
        // no way there, or a ranged class: anything
        assert_eq!(attacks_for(false, true, false, true), Attacks::Any);
        assert_eq!(attacks_for(true, false, false, true), Attacks::Any);
        assert!([1, 2, 4, 11, 13].iter().all(|c| !ranged_class(*c)));
        assert!([5, 7, 8, 10, 14, 16].iter().all(|c| ranged_class(*c)));
    }
}
