//! Groups: asking for help after repeated deaths (a recruitment on the group finder board, then
//! inviting the players who applied), answering other bots' recruitments, accepting invites, and
//! playing as a member: healing whoever is tanking, fighting what the leader fights, following it.
//!
//! The board is per race (`FindGroupService`): CM_FIND_GROUP 2 posts a recruitment, 0 lists them,
//! 6 posts an application, 4 lists the applications. Joining a group takes our entries down.
//! Invites: CM_INVITE_TO_GROUP by name → SM_QUESTION_WINDOW 60000 → CM_QUESTION_RESPONSE.
//! Members' HP and positions come from SM_GROUP_MEMBER_INFO (every 2 s while they move).
//!
//! Solo quests (`GameData::solo`: the quest sends the player into an instance of their own, which
//! the group can't enter): a member whose next goal is one steps away. It stays in the group
//! but never drives, nobody follows or waits for it, and it doesn't use the board while solo.
//! It leaves after `AWAY_LIMIT`. A member also leaves a group that stopped helping
//! (`leave_reason`): outleveled, stuck on another map than the leader, or its own quests standing
//! still. It then keeps out of groups of bots for `REJOIN_AFTER`. Groups led by players are only
//! left when the player goes offline (or a member whispers `\\leaveparty`, see `commands`), and
//! players' invites are always accepted.
//!
//! Parties led by a player: the bot stays with the player. It runs no errands (sieges, broker,
//! merchants, binding), follows them to other maps and into group instances (the server puts a
//! member taking the same portal into the group's instance, `PortalService`), leaves an instance
//! when the player has left it (CM_INSTANCE_LEAVE), and when it can't get to them (no route, no
//! path, they fly, they are in a solo instance) it waits where it is, fighting what attacks, and
//! tries again every turn instead of going off on its own quests.
//!
//! Staying together (TODO 40; 2026-12-23: 72 of 166 deaths were over 100 m from the nearest member, 49
//! without a group): when most members that can come are over `MEET_FAR` from the driver, it calls a
//! meeting (`Bot::meet_step`, `coord::Meeting`) where most are, at an obelisk or at a member, before
//! it heads for a quest. A follower far behind has `CHASE_MOST` to catch up, and then does its own
//! quests on that map for `OWN_FOR` (`Chase`). Neither goes for players' parties and instance runs.
//!
//! Party quests (`instance.rs`, `Brain::held`): a bot with a `[Group]` quest or a quest in a group
//! instance and no party of `PARTY_MIN` recruits for it by name (`LFG <instance> #<map> @<map>`);
//! bots wanting the same instance apply from other maps too and travel to the leader. The
//! coordinator lets party goals drive first, keeps the driver inside an instance while a member
//! has something to do there, and the leave rules rest during a run. Being in the party isn't enough for a
//! `[Group]` quest of the open world: enough members have to be near (`Bot::company`), or we do other quests
//! (2026-12-28: up to 98 deaths of a run with the others far away). They get near as always: whoever drives another quest, or
//! the leader when nobody has one, is followed, and calls a meeting when most are far away.
//!
//! Quest sharing (retail's quest journal "share"): while grouped with another of our bots, a bot
//! shares its active quests one at a time (CM_QUEST_SHARE); a member that would take one answers
//! the offer (SM_QUEST_ACTION type 5) with CM_DIALOG_SELECT(sharer, QUEST_ACCEPT_1, 1, 4, quest)
//! and the server starts it (`PlayerController.onDialogSelect`, within 100 m). The group then
//! has the same quests and the coordinator's driver advances them for everyone.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use aion_client::combat::{is_rage_spell, Choice, PartyNear, Refusal, SkillTarget, Wound, PARTY_HEAL_RANGE};
use aion_client::world::DISEASE;
use aion_client::{ClientError, Session, WorldEvent};
use aion_proto::game::cm::{self, find_group};
use aion_proto::game::sm::{Application, QuestEntry, Recruitment};
use aion_data::QuestRace;
use aion_proto::game::types::{Position, Race};
use rand::Rng;
use tracing::{debug, info, warn};

use super::ways::Trip;
use super::{AirRoute, Bot, Goal, State};
use crate::coord::{Aside, BotName, HealAsk, QuestView, Ride, Want, COORD};
use crate::quests::{Brain, Company, Location, Task, PARTY_MIN};
use crate::Behavior;

/// This many deaths within `STRUGGLE_WINDOW` while solo: recruit at once instead of looking
/// at the board first.
const STRUGGLE_DEATHS: usize = 3;
const STRUGGLE_WINDOW: Duration = Duration::from_secs(20 * 60);
/// The server's group size (itself included).
const GROUP_SIZE: usize = 6;
/// Applicants and recruitments within this many levels.
const LEVEL_SPREAD: i32 = 3;
/// A solo recruitment nobody answered is dropped after this long.
const RECRUIT_FOR: Duration = Duration::from_secs(15 * 60);
const APPLICATIONS_EVERY: Duration = Duration::from_secs(20);
/// Solo bots look at the board this often (recruiters too, for the tie-break).
const BOARD_EVERY: Duration = Duration::from_secs(60);
/// A leader of a group that isn't full posts its recruitment again this often (joining a
/// group takes the solo recruitment down).
const REPOST_EVERY: Duration = Duration::from_secs(120);
/// An application without an invite is withdrawn after this long.
const APPLY_FOR: Duration = Duration::from_secs(3 * 60);
const RETRY_RECRUITMENT_AFTER: Duration = Duration::from_secs(10 * 60);
/// A member keeps within this distance of the leader.
const FOLLOW_DIST: f32 = 6.0;
/// A player this far from where a flight to them was planned went elsewhere.
const LEADER_MOVED: f32 = 150.0;
/// In the air: fly to a leader farther off than this (3D), hover or land within it.
const AIR_FOLLOW_DIST: f32 = 8.0;
/// How close a flying follower gets to the leader.
const AIR_FOLLOW_STOP: f32 = 4.0;
/// How long after the landing of a flight transport the leader took we still go after it (the
/// walk to its NPC and our own flight take that long).
const LEADER_FLIGHT_FOR: Duration = Duration::from_secs(120);
/// A bot's flight transport: its landing still counts this long after it (then its own place does).
const GUIDE_LANDS: Duration = Duration::from_secs(5);
/// Before guards everyone comes this near to the meeting place (so they are in `HELP_RANGE` of each other).
const GUARDS_MEET_NEAR: f32 = 12.0;
/// … give or take this.
const GUARDS_MEET_ROOM: f32 = 4.0;
/// Members count as gathered before guards within this, with this much HP (%).
const GUARDS_GATHERED: f32 = 28.0;
const GUARDS_HP: u32 = 85;
/// The group keeps together from this far before the guards until this far past them …
const GUARDS_NEAR: f32 = 120.0;
/// … where it has been at them once this near …
const GUARDS_AT: f32 = 30.0;
/// … for this long at most.
const GUARDS_FOR: Duration = Duration::from_secs(15 * 60);
/// We look for more members for a quest behind guards this long after they turned us back.
const GUARDS_WANT: Duration = Duration::from_secs(30 * 60);
/// The leader waits (at most `WAIT_FOR_GROUP`) for members on its map farther than this.
const GROUP_SPREAD: f32 = 30.0;
/// … and it goes on after this long without any of them getting nearer (or healthier).
const WAIT_FOR_GROUP: Duration = Duration::from_secs(30);
/// Without a healer in the group it waits this long at most while they do get nearer (one coming
/// back from the obelisk) …
const WAIT_NO_HEALER: Duration = Duration::from_secs(180);
/// … and with a healer this long (30 s until 2026-12-23, when 138 of 182 waits ended without the
/// others: catching up from over 100 m takes 107 s in the median).
const WAIT_HEALER: Duration = Duration::from_secs(90);
/// … and after giving up, only this much later again (or once everyone had caught up).
const WAIT_AGAIN: Duration = Duration::from_secs(5 * 60);
/// This much nearer (m, plus HP %) is progress.
const WAIT_PROGRESS: f32 = 5.0;
/// Not asked for this long (a fight, an errand): a new wait.
const WAIT_STALE: Duration = Duration::from_secs(30);
/// No healer near: rest before the next fight below this (HP; casters MP, %). `wants_rest` waits
/// for 50 / 30 %, which leaves nothing for a second monster, and nobody heals in the fight (82 of
/// the 92 level 40+ deaths of 2026-12-22 were without a healer in the group).
const NO_HEALER_HP: u32 = 70;
const NO_HEALER_MP: u32 = 50;
/// A member we wait for is well again from here (`wants_rest` sits until 85 %).
const MEMBER_WELL_HP: u32 = 85;
/// Trying to rest for longer than this without getting there: go on.
const EARLY_REST_MOST: Duration = Duration::from_secs(45);
/// A member this near a monster (m), with this much HP (%), is there to help with it: below half
/// it rests first.
const HELP_RANGE: f32 = 30.0;
const HELPER_HP: u32 = 50;
/// The monsters listed in the `killed by` line turned on us within this.
const DEATH_ATTACKERS: Duration = Duration::from_secs(60);
/// The driver calls a meeting when most members that can come are farther from it than this (m) …
const MEET_FAR: f32 = 100.0;
/// … and a member is there within this.
const MEET_NEAR: f32 = 40.0;
/// Nobody is called from farther than this (as the crow flies; 200 s of running, `MEET_MOST` is 240).
const MEET_REACH: f32 = 1200.0;
/// An obelisk may be this much farther than a member's place in the open.
const MEET_SAFER: f32 = 300.0;
/// A follower farther from the driver than this has fallen behind (`Chase`) …
const CHASE_FAR: f32 = 100.0;
/// … and one doing its own quests meanwhile joins in again when the group is this near.
const CHASE_NEAR: f32 = 60.0;
/// Time to catch up: nine in ten that did on 2026-12-23 took less …
const CHASE_MOST: Duration = Duration::from_secs(5 * 60);
/// … and time to go without getting nearer by `CHASE_PROGRESS` (the driver runs as fast as we do).
const CHASE_IDLE: Duration = Duration::from_secs(60);
const CHASE_PROGRESS: f32 = 20.0;
/// This much farther from one look (a second or so) to the next: revived, teleported, or another driver.
const CHASE_JUMP: f32 = 60.0;
/// Dying this often on the way: no more chasing (19 of 50 that set out after a revive died again).
const CHASE_DEATHS: u32 = 2;
/// Couldn't catch up: our own quests for this long, then we try again.
const OWN_FOR: Duration = Duration::from_secs(5 * 60);
/// No path to where the group is: we wait and look again for this long (it moves on, or the leader stood
/// on a rock; 2026-12-27: 2 591 times off to a quest of our own after a single look, 158 of them by air
/// and straight back), and then do our own quests for `OWN_FOR`.
const NO_WAY_FOR: Duration = Duration::from_secs(30);
/// How often we look (four times in all: from `STUCK_AFTER` on we count as stuck).
const NO_WAY_AGAIN: Duration = Duration::from_secs(8);
/// A `[Group]` quest goes on this long without enough members near: they revive and walk back, or
/// take the same flight after us.
const COMPANY_FOR: Duration = Duration::from_secs(3 * 60);
/// Far enough behind for a flight transport to be worth a look.
const CHASE_FLY: f32 = 400.0;
/// A flight we set out for keeps its walk this long; the next one only after `CHASE_FLY_AGAIN`
/// (2026-12-23: 96 of 203 flights came within 5 min of the bot's last one).
const CHASE_FLY_FOR: Duration = Duration::from_secs(2 * 60);
const CHASE_FLY_AGAIN: Duration = Duration::from_secs(10 * 60);
/// How often `group_tick` looks at the chase.
const CHASE_EVERY: Duration = Duration::from_secs(1);
/// A quest shared before isn't shared again within this, even for a member who joined since.
const RESHARE_AFTER: Duration = Duration::from_secs(5 * 60);
/// The server shares a quest only with members this close (`gameserver.playergroup.maxdistance`
/// 100, CM_QUEST_SHARE), a little less for the members' positions lagging.
const SHARE_RANGE: f32 = 90.0;
/// How often a bot in a group publishes its quests to the coordinator.
const QUEST_PUBLISH_EVERY: Duration = Duration::from_secs(10);
/// Between two leave requests for the same group (`group_tick`).
const LEAVE_RETRY: Duration = Duration::from_secs(10);
/// Whoever is under this HP % gets healed; the tank and healers have their own.
const HEAL_BELOW: u32 = 75;
const HEAL_TANK_BELOW: u32 = 80;
const HEAL_HEALER_BELOW: u32 = 70;
/// About to die under this (%) …
const HEAL_URGENT: u32 = 35;
/// … with a tough foe on them under this (its normal hits took 29 % each, 2.1 s apart, at Sulfur's
/// boss), and a healer hit by one or by a player heals itself under `HEAL_SELF_HIT`.
const HEAL_URGENT_HIT: u32 = 50;
const HEAL_SELF_HIT: u32 = 45;
/// Members below this HP percent count for the heals kept for when several are low (`SkillBook::party_rescue`).
const RESCUE_BELOW: u32 = 50;
/// What an area attack about to land may cost (%): it could kill whoever has no more than
/// `AREA_KILLS`, and the others are healed as if it had hit them already.
const AREA_COSTS: u32 = 30;
const AREA_KILLS: u32 = 40;
/// Nobody above this (%) needs a heal, whatever is about to land.
const HEAL_WELL: u32 = 90;
/// How far members and other players of our race are looked at (heals reach 25 m).
const HEAL_REACH: f32 = 40.0;
const HEAL_REACH_OTHERS: f32 = 30.0;
/// A tough foe this near: everyone of our race is healed.
const HEAL_ALL_NEAR: f32 = 40.0;
/// The next hit of a tough foe on its target comes within this.
const NEXT_HIT: Duration = Duration::from_millis(2000);
/// The server refused a heal (not for sight or range: `Blocked`) or didn't answer: that target waits
/// this long.
const HEAL_REFUSED_SKIP: Duration = Duration::from_secs(3);
/// A heal refused for no line of sight: that target is left to others until it or we moved this far
/// (2026-12-25: 118 of about 1 000 heals went into walls, from the same spot every 4 s) …
const BLOCKED_MOVED: f32 = 5.0;
/// … one refused as too far until it is this much nearer, either no longer than this.
const BLOCKED_NEARER: f32 = 2.0;
const BLOCKED_MOST: Duration = Duration::from_secs(20);
/// Our heals reach this far when the data doesn't say; members this much nearer count as in range of
/// a spot (they move).
const HEAL_RANGE: f32 = 25.0;
const RANGE_MARGIN: f32 = 2.0;
/// Members this near belong to the fight.
const TEAM_NEAR: f32 = 50.0;
/// How often a healer looks for a better place or for someone out of reach (paths cost time), and
/// changes its place at most.
const LOOK_EVERY: Duration = Duration::from_secs(1);
const PLACE_EVERY: Duration = Duration::from_secs(5);
/// Places around the foe: every so many degrees, this far from others (as `stance`), so many of the
/// best looked at on the navmesh.
const PLACE_TURN: f32 = 20.0;
const PLACE_APART: f32 = 6.0;
const PLACES_CHECKED: usize = 4;
/// No longer walks than this to heal.
const HEAL_WALK_MOST: f32 = 40.0;
/// Kept from an area attack that is coming.
const AREA_MARGIN: f32 = 2.0;
/// No answer to a cast this long after it should have landed: there won't be one (`SkillBook::tick`).
const HEAL_ANSWER: Duration = Duration::from_millis(3500);
/// Going after someone too far for a heal: this near.
const HEAL_STEP_TO: f32 = 18.0;
/// Class ids (`quests::class_name`'s order).
const CLERIC: u32 = 10;
const CHANTER: u32 = 11;
/// A Cleric with less mana than this (%) can't be left to heal the group alone.
const CLERIC_OUT_OF_MP: u32 = 15;
/// A Chanter's heal shows among its target's effects within this after its cast (2026-12-31: Healing Light
/// 0.7 s after Word of Revival).
const HEAL_SHOWS: Duration = Duration::from_secs(2);
/// A Chanter goes from damage to healing, or back, once that has fit for this long: groups come and go,
/// and Rage Spell costs 379 MP each time.
const ROLE_HOLDS: Duration = Duration::from_secs(60);
/// Rage Spell goes out from this much mana (%) on.
const RAGE_FROM_MP: u32 = 50;
/// Taking it off is tried again after this.
const RAGE_OFF_AGAIN: Duration = Duration::from_secs(10);
/// A monster so many levels above us is a tough one, whatever its rating.
const FAR_ABOVE: u8 = 3;
/// Bards sing for mana under this (%), their own first.
const SONG_BELOW_MP: u32 = 60;
/// Healers sit down in a long fight under this mana (%), up to that much or for so long …
const FIGHT_REST_MP: u32 = 25;
const FIGHT_RESTED_MP: u32 = 50;
const FIGHT_REST_MOST: Duration = Duration::from_secs(40);
/// … and not again for this long.
const FIGHT_REST_AGAIN: Duration = Duration::from_secs(60);
/// `Bot::heals_wasted`: this many heals over this long without the HP rising this many points
/// leave the target for `HEAL_SKIP`; a watch older than `HEAL_WATCH_RESET` starts over.
const HEAL_WASTED_CASTS: u32 = 5;
const HEAL_WASTED_AFTER: Duration = Duration::from_secs(30);
const HEAL_RISE: u32 = 5;
const HEAL_SKIP: Duration = Duration::from_secs(60);
const HEAL_WATCH_RESET: Duration = Duration::from_secs(120);

/// Counts a heal that landed on `target`, cast at `hp` % (`Bot::heals_wasted`); the watch, taken out, when the
/// heals so far are wasted.
fn heal_watch_step(watch: &mut HashMap<u32, HealWatch>, target: u32, hp: u32, now: Instant) -> Option<HealWatch> {
    let w = watch.entry(target).or_insert(HealWatch { since: now, start_hp: hp, casts: 0 });
    if hp >= w.start_hp + HEAL_RISE || now.duration_since(w.since) > HEAL_WATCH_RESET {
        *w = HealWatch { since: now, start_hp: hp, casts: 0 };
    }
    w.casts += 1;
    if w.casts < HEAL_WASTED_CASTS || now.duration_since(w.since) < HEAL_WASTED_AFTER {
        return None;
    }
    watch.remove(&target)
}

/// Heals cast on one target since its HP last rose (`Bot::heals_wasted`).
#[derive(Debug, Clone, Copy)]
pub(super) struct HealWatch {
    since: Instant,
    start_hp: u32,
    casts: u32,
}

/// The last heal (or mana song) we cast, until we know what became of it.
#[derive(Debug, Clone, Copy)]
struct SentHeal {
    target: u32,
    /// The target's HP % then.
    hp: u32,
    sent: Instant,
    cast: Duration,
    urgent: bool,
    /// Counts for `heals_wasted` when it lands.
    counts: bool,
}

#[derive(Debug, Default)]
struct HealPlan {
    last: Option<SentHeal>,
    /// Whom the last heal went to, with which skill and when: it may not show among its effects yet.
    given: Option<(u32, u16, Instant)>,
    /// Whom our heals didn't reach from here.
    blocked: HashMap<u32, Blocked>,
    /// Walking to a spot from which we reach that one.
    after: Option<(u32, Position)>,
    /// When we last looked where to go, and last changed our place in a fight.
    looked: Option<Instant>,
    moved: Option<Instant>,
    /// Sitting in a fight for mana, since; and when we last got up from that.
    resting: Option<Instant>,
    rested: Option<Instant>,
}

/// Someone a heal of ours didn't reach: no use trying again before something changes.
#[derive(Debug, Clone, Copy)]
struct Blocked {
    /// No line of sight, else too far.
    sight: bool,
    /// Where we and they were then.
    from: Position,
    at: Position,
    until: Instant,
}

impl Blocked {
    /// Whether to try again, with us at `me` and them at `at` now.
    fn over(&self, me: &Position, at: Option<&Position>, now: Instant) -> bool {
        now >= self.until
            || if self.sight {
                me.distance(&self.from) >= BLOCKED_MOVED || at.is_some_and(|at| at.distance(&self.at) >= BLOCKED_MOVED)
            } else {
                at.is_some_and(|at| at.distance(me) + BLOCKED_NEARER <= self.at.distance(&self.from))
            }
    }
}

/// A member of our group, as a healer looking for a place sees it.
#[derive(Debug, Clone, Copy)]
struct Mate {
    at: Position,
    /// Out of sight from there.
    hidden: Option<Position>,
}

/// How many of `team` a healer at `p` reaches with heals of `range`. Those hidden from a spot are
/// from all around it.
fn in_healing_range(team: &[Mate], p: &Position, range: f32) -> usize {
    team.iter().filter(|m| m.at.distance(p) <= range - RANGE_MARGIN && m.hidden.is_none_or(|h| h.distance(p) >= BLOCKED_MOVED)).count()
}

/// Whether a healer who has `here` members in range changes its place for one with `there`.
fn clearly_better(here: usize, there: usize) -> bool {
    there >= here + 2 || (here <= 1 && there > here)
}

/// Whether a healer with `reached` members in range still has most of its group (`all` near) there.
fn keeps_most(reached: usize, all: usize) -> bool {
    all == 0 || reached * 2 > all
}

/// The spots `range` from `foe` other than ours at `me`, to either side.
fn ring(foe: Position, me: Position, range: f32) -> impl Iterator<Item = Position> {
    let base = (me.y - foe.y).atan2(me.x - foe.x);
    let most = (180.0 / PLACE_TURN) as i32;
    (1 - most..=most).filter(|k| *k != 0).map(move |k| {
        let a = base + (k as f32 * PLACE_TURN).to_radians();
        Position { x: foe.x + range * a.cos(), y: foe.y + range * a.sin(), z: foe.z, heading: 0 }
    })
}

/// Points a metre apart on the way from `from` along `corners`, the last one included, with how far
/// it is to each.
pub(super) fn along(from: &Position, corners: &[[f32; 3]]) -> Vec<(Position, f32)> {
    let mut points = Vec::new();
    let (mut last, mut walked) = (*from, 0.0);
    for &[x, y, z] in corners {
        let corner = Position { x, y, z, heading: 0 };
        let d = last.distance(&corner);
        let steps = d.ceil().max(1.0);
        for k in 1..=steps as u32 {
            let part = k as f32 / steps;
            let p = Position { x: last.x + (x - last.x) * part, y: last.y + (y - last.y) * part, z: last.z + (z - last.z) * part, heading: 0 };
            points.push((p, walked + d * part));
        }
        walked += d;
        last = corner;
    }
    points
}

/// Whether anyone in `range` of us (we included) that our heals get to needs one.
fn needed_here(turns: &[Patient], range: f32, blocked: impl Fn(u32) -> bool) -> bool {
    turns.iter().any(|p| p.distance <= range && !blocked(p.id))
}

/// Someone who may need a heal (`Bot::patients`).
#[derive(Debug, Clone, Default)]
struct Patient {
    id: u32,
    me: bool,
    /// In our group (we too).
    member: bool,
    hp: u32,
    max_hp: u32,
    /// HP lost lately.
    damage: u32,
    distance: f32,
    at: Position,
    /// Hit lately by a player of the other race.
    by_player: bool,
    /// A tough foe is on it.
    foe: bool,
    /// Holds the monsters: the party's puller, or a tank losing HP.
    tank: bool,
    healer: bool,
    /// A dangerous area attack lands on it then, if it stays where it is.
    area: Option<Duration>,
    /// Healed below this HP (%) instead of `HEAL_BELOW`: it goes back to a boss only from there on
    /// (`stance::hp_needed`).
    heal_below: Option<u32>,
}

impl Patient {
    /// About to die: heal it at once.
    fn dying(&self) -> bool {
        let limit = match (self.me, self.foe, self.by_player) {
            (true, true, _) | (true, _, true) => HEAL_SELF_HIT,
            (false, true, _) => HEAL_URGENT_HIT,
            _ => HEAL_URGENT,
        };
        self.hp < limit || (self.area.is_some() && self.hp <= AREA_KILLS)
    }

    /// Losing HP, or about to.
    fn in_a_fight(&self) -> bool {
        self.damage > 0 || self.foe || self.by_player || self.area.is_some()
    }

    /// Its turn, lowest first: ourselves close to dying (a dead healer heals nobody), others about to
    /// die, whoever a player attacks, whoever holds the monsters, healers, the rest. `None`: well enough.
    fn turn(&self) -> Option<u8> {
        let hp = if self.area.is_some() { self.hp.saturating_sub(AREA_COSTS) } else { self.hp };
        if self.dying() {
            Some(if self.me { 0 } else { 1 })
        } else if self.by_player && hp < HEAL_BELOW {
            Some(2)
        } else if (self.foe || self.tank) && hp < HEAL_TANK_BELOW {
            Some(3)
        } else if self.healer && hp < HEAL_HEALER_BELOW {
            Some(4)
        } else if hp < self.heal_below.unwrap_or(HEAL_BELOW) {
            Some(5)
        } else {
            None
        }
    }

    /// When the next big hit on it is due.
    fn next_hit(&self) -> Option<Duration> {
        let hit = self.foe.then_some(NEXT_HIT);
        match (hit, self.area) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

/// Those who need a heal, in the order they get it: by `Patient::turn`, among tanks whoever a tough
/// foe is on, then the lowest.
fn heal_order(patients: Vec<Patient>) -> Vec<Patient> {
    let mut turns: Vec<(u8, Patient)> = patients.into_iter().filter_map(|p| p.turn().map(|t| (t, p))).collect();
    turns.sort_by_key(|(turn, p)| (*turn, *turn == 3 && !p.foe, p.hp, p.id));
    turns.into_iter().map(|(_, p)| p).collect()
}

/// A Cleric of our group, as a Chanter beside it sees it.
#[derive(Debug, Clone, Copy)]
struct Cleric {
    at: Position,
    /// `None`: not known.
    mp_percent: Option<u32>,
    resting: bool,
}

impl Cleric {
    /// Whether it can see to someone at `at`.
    fn heals_at(&self, at: &Position) -> bool {
        !self.resting && self.mp_percent.is_none_or(|mp| mp >= CLERIC_OUT_OF_MP) && self.at.distance(at) <= HEAL_RANGE
    }
}

/// Whether a Chanter leaves `p` to a Cleric of the group: all but itself and whoever is about to die.
fn left_to_cleric(clerics: &[Cleric], p: &Patient) -> bool {
    !p.me && !p.dying() && clerics.iter().any(|c| c.heals_at(&p.at))
}

/// What a Chanter is there for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Duty {
    /// Alone, or beside a Cleric that can heal: with Rage Spell.
    Damage,
    /// The one who heals the group: without it, for quicker heals.
    Healing,
}

fn duty(members_near: bool, clerics: &[Cleric], here: &Position) -> Duty {
    if members_near && !clerics.iter().any(|c| c.heals_at(here)) {
        Duty::Healing
    } else {
        Duty::Damage
    }
}

#[derive(Debug, Default)]
struct DutyPlan {
    /// `None` until one has held for `ROLE_HOLDS`: Rage Spell stays as it is.
    duty: Option<Duty>,
    /// What fits now if it isn't `duty`, and since when.
    turning: Option<(Duty, Instant)>,
    /// When we last took Rage Spell off.
    off_sent: Option<Instant>,
}

impl DutyPlan {
    /// `fits` is what we would be there for now: true when that has just become our duty.
    fn see(&mut self, fits: Duty, now: Instant) -> bool {
        if self.duty == Some(fits) {
            self.turning = None;
            return false;
        }
        let since = self.turning.filter(|(d, _)| *d == fits).map_or(now, |(_, t)| t);
        self.turning = Some((fits, since));
        if now.duration_since(since) < ROLE_HOLDS {
            return false;
        }
        *self = Self { duty: Some(fits), ..Default::default() };
        true
    }
}

/// Classes whose skills mostly take time to cast: mages, Priest and Cleric, Artist and Bard. (The Chanter's
/// Healing Light alone isn't worth a Word of Quickness.)
fn has_cast_times(class_id: u32) -> bool {
    matches!(class_id, 6..=10 | 15 | 16)
}

/// Those of our group (class, how far away) whom our group Words reach.
fn party_within_words(members: impl Iterator<Item = (u32, f32)>) -> PartyNear {
    members.filter(|(_, d)| *d <= PARTY_HEAL_RANGE).fold(PartyNear::default(), |p, (class, _)| PartyNear {
        members: p.members + 1,
        casters: p.casters + has_cast_times(class) as usize,
    })
}

/// Max HP of a player whose real one we don't know (4 300 was usual at level 45).
fn assumed_max_hp(level: u8) -> u32 {
    (level as u32 * 100).max(300)
}

/// Whether a healer sits down for mana in a long fight, or stays down (`since`).
fn fight_rest(since: Option<Instant>, rested: Option<Instant>, mp: u32, now: Instant) -> bool {
    match since {
        Some(t) => mp < FIGHT_RESTED_MP && now.duration_since(t) < FIGHT_REST_MOST,
        None => mp < FIGHT_REST_MP && rested.is_none_or(|t| now.duration_since(t) >= FIGHT_REST_AGAIN),
    }
}
/// A member's target or attacker counts for this long.
const FIGHT_FRESH: Duration = Duration::from_secs(8);
/// A member that lost HP this recently is hurt (`group_enemy`)…
const HURT_FRESH: Duration = Duration::from_secs(3);
/// … and its last fight counts this long.
const FIGHT_FRESH_HURT: Duration = Duration::from_secs(30);
/// The new leader comes a moment before the news that the old one is offline.
const HANDED_OVER: Duration = Duration::from_secs(5);
/// Leave a group whose leader has been offline this long.
const LEADER_GONE: Duration = Duration::from_secs(180);
/// CM_INSTANCE_LEAVE again after this long if we are still in the instance.
const LEAVE_INSTANCE_AGAIN: Duration = Duration::from_secs(30);
/// Waiting for a player we can't get to: whisper them after this long, then at most this often.
const CANT_FOLLOW_AFTER: Duration = Duration::from_secs(20);
const CANT_FOLLOW_EVERY: Duration = Duration::from_secs(5 * 60);

/// A member's own goal this close to it is done while the group stands nearby.
const OWN_GOAL_NEARBY: f32 = 25.0;
/// Away on a solo quest longer than this: leave the group.
const AWAY_LIMIT: Duration = Duration::from_secs(20 * 60);
/// On another map than the leader (neither away) this long: leave.
const SEPARATED_LIMIT: Duration = Duration::from_secs(10 * 60);
/// None of our quests moved for this long while we had something to do: leave. (30 min until
/// 2026-12-23: with six members taking turns of 4 to 10 min that is before some ever drive. 56 of 63
/// leaves were for this, and 34 of the 49 deaths without a group came within 10 min of one.)
const STALLED_LIMIT: Duration = Duration::from_secs(60 * 60);
/// Our leader, one of our bots, says it is in another group or in none for this long: leave.
const LEADER_ELSEWHERE: Duration = Duration::from_secs(10);
/// The first invite has this long to be answered before the next one goes out.
const FIRST_INVITE: Duration = Duration::from_secs(15);
/// After leaving a group for one of these reasons, keep out of groups this long …
const REJOIN_AFTER: Duration = Duration::from_secs(10 * 60);
/// … but after `Stalled`, where any other group will do, not alone for longer than it takes.
const REJOIN_STALLED: Duration = Duration::from_secs(2 * 60);

/// Why a member leaves its group on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeaveReason {
    AwayTooLong,
    LeaderElsewhere,
    Outleveled,
    Separated,
    Stalled,
}

impl LeaveReason {
    /// How long to keep out of groups afterwards.
    fn rejoin_after(self) -> Duration {
        if matches!(self, Self::Stalled | Self::LeaderElsewhere) { REJOIN_STALLED } else { REJOIN_AFTER }
    }
}

/// What `leave_reason` looks at.
#[derive(Debug, Default)]
struct Standing {
    /// Our leader has been in another group, or none, for (`Coordinator::elsewhere_for`).
    leader_elsewhere: Option<Duration>,
    /// Away on a solo quest for.
    away_for: Option<Duration>,
    my_level: i32,
    /// The leader's level (none when we lead).
    leader_level: Option<i32>,
    /// On another map than the leader for.
    separated_for: Option<Duration>,
    /// Our quests haven't moved for (none when we have nothing to do anyway).
    stalled_for: Option<Duration>,
    /// The group is on an instance run or gathering at its door: nobody walks off.
    party_run: bool,
}

/// How many of the applicants to invite now, `size` of us in the group (1: alone). Alone one at a
/// time: the server makes a new group for each invite answered while we are in none, all led by us, and
/// only the last one is ours (2026-12-25: 5 of 23 groups; 9 of the bots in them got no experience for 30 to 67 min).
fn invites_now(size: usize, asked_ago: Option<Duration>) -> usize {
    match asked_ago {
        _ if size > 1 => GROUP_SIZE.saturating_sub(size),
        Some(t) if t < FIRST_INVITE => 0,
        _ => 1,
    }
}

fn leave_reason(st: &Standing) -> Option<LeaveReason> {
    if st.leader_elsewhere.is_some_and(|d| d > LEADER_ELSEWHERE) {
        return Some(LeaveReason::LeaderElsewhere);
    }
    if st.away_for.is_some_and(|d| d > AWAY_LIMIT) {
        return Some(LeaveReason::AwayTooLong);
    }
    if st.away_for.is_some() || st.party_run {
        // the other reasons don't count while we are off on our own, or on an instance run
        return None;
    }
    if st.leader_level.is_some_and(|l| !level_fits(l, st.my_level)) {
        return Some(LeaveReason::Outleveled);
    }
    if st.separated_for.is_some_and(|d| d > SEPARATED_LIMIT) {
        return Some(LeaveReason::Separated);
    }
    if st.stalled_for.is_some_and(|d| d > STALLED_LIMIT) {
        return Some(LeaveReason::Stalled);
    }
    None
}

/// Changes whenever any of our quests moves (status, vars, `items` collected for them) or one is
/// finished.
fn quests_fingerprint(world: &aion_client::World, items: u64) -> u64 {
    let moving = world.quests.values().fold(0u64, |h, q| {
        h ^ (q.quest_id as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ ((q.status as u64) << 32 | q.vars as u64)
    });
    moving ^ (world.completed.len() as u64) << 48 ^ items.wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// What a bot in a group does this turn.
pub(super) enum GroupTurn {
    /// Moving, fighting or waiting: nothing more this turn.
    Busy,
    /// Do our own quest tasks (we drive, or our goal is close by).
    Drive,
    /// Not coordinated right now (no group, the guide can't be reached): play on our own.
    Free,
}

/// How a member gets to the leader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Follow {
    /// Same map: walk.
    Walk,
    /// Another map: teleporters and portals (into a group instance too).
    Travel,
    /// We are in an instance the leader isn't in: out through its exit portal, else by its
    /// leave button (a player's party) or by leaving the group (the server moves us out).
    LeaveInstance,
    /// The leader is in a solo instance: entering would give us our own copy.
    Wait,
}

/// Whether bots a player leads go on a siege themselves, as they do on their own, rather than stay
/// with the player: when they are on its map (`leader`, none when offline). In the siege of
/// 2026-12-24 21 bots in a player's alliance only followed, and none of them fought.
fn with_leader(leader: Option<u32>, siege: Option<u32>) -> bool {
    leader.is_some() && leader == siege
}

fn follow_action(
    my_map: u32,
    leader_map: u32,
    leader_in_solo_instance: bool,
    i_am_in_instance: bool,
) -> Follow {
    if my_map == leader_map {
        Follow::Walk
    } else if leader_in_solo_instance {
        Follow::Wait
    } else if i_am_in_instance {
        Follow::LeaveInstance
    } else {
        Follow::Travel
    }
}

/// What a member did on its turn.
pub(super) enum FollowerTurn {
    /// Fighting, or on the way to the leader.
    Busy,
    /// Next to the leader with nothing to fight: wait.
    WithLeader,
    /// The leader is offline or somewhere we can't get to: do our own things meanwhile.
    LeaderOutOfReach,
}

/// Whether a class heals others: priest, cleric, chanter, artist, bard (`quests::class_name`'s order).
pub(super) fn heals(class_id: u32) -> bool {
    matches!(class_id, 9..=11 | 15 | 16)
}

/// A member the driver waits for: its object id, and what is left until it is with us and well
/// (metres to go plus HP % missing); `None` while it is dead.
type Behind = (u32, Option<f32>);

/// The driver's wait for its members. Only the driver waits (the others follow it or rest), so
/// two members never wait for each other; and it always ends: `WAIT_FOR_GROUP` without progress,
/// or `most` in all.
#[derive(Debug, Default)]
struct GroupWait {
    since: Option<Instant>,
    /// Someone last got nearer.
    progress: Option<Instant>,
    /// The last call.
    asked: Option<Instant>,
    /// The least that was left for each member (`Behind`).
    best: HashMap<u32, Option<f32>>,
    gave_up: Option<Instant>,
}

impl GroupWait {
    /// Not driving now: the wait is off, but one given up stays so for `WAIT_AGAIN`.
    fn pause(&mut self) {
        *self = Self { gave_up: self.gave_up, ..Default::default() };
    }

    /// Whether to wait (on) for `behind`.
    fn step(&mut self, behind: &[Behind], most: Duration, now: Instant) -> bool {
        if behind.is_empty() {
            *self = Self::default();
            return false;
        }
        if let Some(t) = self.gave_up {
            if now.duration_since(t) < WAIT_AGAIN {
                return false;
            }
            *self = Self::default();
        }
        if self.asked.is_some_and(|t| now.duration_since(t) > WAIT_STALE) {
            self.pause();
        }
        self.asked = Some(now);
        let since = *self.since.get_or_insert(now);
        for (id, left) in behind {
            let nearer = match (self.best.get(id).copied(), left) {
                (None, _) => true,
                // revived: from wherever that is
                (Some(None), Some(_)) => true,
                (Some(Some(best)), Some(left)) => *left <= best - WAIT_PROGRESS,
                // died while we wait (its clock starts over only once it is up again)
                (Some(Some(_)), None) => {
                    self.best.insert(*id, None);
                    false
                }
                (Some(None), None) => false,
            };
            if nearer {
                self.best.insert(*id, *left);
                self.progress = Some(now);
            }
        }
        let stalled = self.progress.is_some_and(|t| now.duration_since(t) >= WAIT_FOR_GROUP);
        if stalled || now.duration_since(since) >= most {
            self.pause();
            self.gave_up = Some(now);
            return false;
        }
        true
    }
}

/// A follower's way back to a group it has fallen behind. Only time on the way counts (not
/// fights or errands), and it always ends: `CHASE_MOST` in all, `CHASE_IDLE` without getting nearer,
/// or `CHASE_DEATHS`. Then its own quests for `OWN_FOR`, unless the group comes by, so it changes
/// its mind every few minutes at most.
#[derive(Debug, Default)]
struct Chase {
    /// On the way, in all and since we last got nearer.
    chased: Duration,
    idle: Duration,
    /// The nearest we got, and the last distance (none on another map).
    best: Option<f32>,
    last: Option<f32>,
    /// Behind now (or on another map).
    behind: bool,
    deaths: u32,
    looked: Option<Instant>,
    /// Doing our own quests since.
    own: Option<Instant>,
    /// … because no path leads to the group: however near it is, that says nothing.
    cut_off: bool,
    /// Set out for a flight transport.
    flight: Option<Instant>,
}

impl Chase {
    /// With the group, or nobody to follow. (The last flight still counts.)
    fn reset(&mut self) {
        *self = Self { flight: self.flight, ..Default::default() };
    }

    /// `distance` to where we follow to (none on another map), `on_the_way` there now. True when
    /// we just gave it up.
    fn step(&mut self, distance: Option<f32>, on_the_way: bool, now: Instant) -> bool {
        let spent = self.looked.map_or(Duration::ZERO, |t| now.saturating_duration_since(t)).min(CHASE_EVERY * 5);
        let near = if self.own.is_some() { CHASE_NEAR } else { CHASE_FAR };
        if (!self.cut_off && distance.is_some_and(|d| d <= near)) || self.own.is_some_and(|t| now.saturating_duration_since(t) >= OWN_FOR) {
            self.reset();
            return false;
        }
        self.looked = Some(now);
        self.behind = true;
        if self.own.is_some() {
            return false;
        }
        if let Some(d) = distance {
            let jumped = self.last.is_none_or(|l| d > l + CHASE_JUMP);
            if jumped || self.best.is_none_or(|b| d <= b - CHASE_PROGRESS) {
                self.best = Some(d);
                self.idle = Duration::ZERO;
            }
        }
        self.last = distance;
        if on_the_way {
            self.chased += spent;
            // (the way to a teleporter or a flight may lead away from the group)
            if distance.is_some() && !self.flying_soon(now) {
                self.idle += spent;
            }
        }
        if self.chased >= CHASE_MOST || self.idle >= CHASE_IDLE || self.deaths >= CHASE_DEATHS {
            self.own = Some(now);
            return true;
        }
        false
    }

    fn died(&mut self) {
        if self.behind {
            self.deaths += 1;
        }
    }

    fn flying_soon(&self, now: Instant) -> bool {
        self.flight.is_some_and(|t| now.saturating_duration_since(t) < CHASE_FLY_FOR)
    }

    /// Setting out for, or on, a flight transport.
    fn took_flight(&mut self, now: Instant) {
        if self.flight.is_none_or(|t| now.saturating_duration_since(t) >= CHASE_FLY_AGAIN) {
            self.flight = Some(now);
        }
    }

    /// Whether a flight transport may shorten the way.
    fn may_fly(&self, now: Instant) -> bool {
        self.own.is_none()
            && self.last.is_some_and(|d| d >= CHASE_FLY)
            && (self.flying_soon(now) || self.flight.is_none_or(|t| now.saturating_duration_since(t) >= CHASE_FLY_AGAIN))
    }
}

/// What to do about the way to the group this turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Look {
    Now,
    Later,
    GiveUp,
}

/// No path to where we follow to: since when, and when we last looked.
#[derive(Debug, Default)]
struct NoWay(Option<(Instant, Instant)>);

impl NoWay {
    fn step(&mut self, now: Instant) -> Look {
        let Some((since, looked)) = self.0 else { return Look::Now };
        let ago = now.saturating_duration_since(looked);
        // (something else came up meanwhile, a fight or an errand: from the start)
        if ago >= NO_WAY_FOR {
            self.0 = None;
            return Look::Now;
        }
        if now.saturating_duration_since(since) >= NO_WAY_FOR {
            self.0 = None;
            return Look::GiveUp;
        }
        if ago >= NO_WAY_AGAIN { Look::Now } else { Look::Later }
    }

    /// Looked, and found none.
    fn blocked(&mut self, now: Instant) {
        self.0 = Some((self.0.map_or(now, |(since, _)| since), now));
    }
}

/// Whether enough of the party is with us for a `[Group]` quest: `near` members now, or within
/// `COMPANY_FOR` (`seen`: when they last were). On our own quests we are alone at once.
fn company(seen: &mut Option<Instant>, near: usize, on_own: bool, now: Instant) -> Company {
    if on_own {
        *seen = None;
        return Company::OnOwn;
    }
    if near + 1 >= PARTY_MIN {
        *seen = Some(now);
    }
    if seen.is_some_and(|t| now.saturating_duration_since(t) < COMPANY_FOR) { Company::Near } else { Company::Apart }
}

/// Where a spread-out group meets, and what is there: with most of `people` (the driver first)
/// when they stand together, else the obelisk or the member's place with the shortest longest way.
/// None when most, or the driver, would have farther than `MEET_REACH`.
fn meeting_point(people: &[Position], obelisks: &[Position]) -> Option<(Position, &'static str)> {
    let most = |n: usize| n * 2 > people.len();
    let around = |p: &Position, r: f32| people.iter().filter(|q| q.distance(p) <= r).count();
    let me = people.first()?;
    if let Some(p) = people.iter().filter(|p| most(around(p, MEET_FAR)) && p.distance(me) <= MEET_REACH).max_by_key(|p| around(p, MEET_FAR)) {
        return Some((*p, "most of us"));
    }
    let safe = obelisks.iter().map(|p| (*p, "an obelisk", 0.0));
    let open = people.iter().map(|p| (*p, "a member", MEET_SAFER));
    safe.chain(open)
        .filter(|(p, ..)| p.distance(me) <= MEET_REACH && most(around(p, MEET_REACH)))
        .min_by(|a, b| {
            let left_out = |p: &Position| people.len() - around(p, MEET_REACH);
            let way = |p: &Position| people.iter().map(|q| q.distance(p)).filter(|d| *d <= MEET_REACH).fold(0.0, f32::max);
            left_out(&a.0).cmp(&left_out(&b.0)).then((way(&a.0) + a.2).total_cmp(&(way(&b.0) + b.2)))
        })
        .map(|(p, what, _)| (p, what))
}

/// Whether too many of the members that can come are missing (`far` of `able`).
fn most_missing(far: usize, able: usize) -> bool {
    far * 2 > able
}

/// Whether to rest early now (`low`), `since` when we have been trying: until well, or for
/// `EARLY_REST_MOST` (then not again before we were well once).
fn early_rest(since: &mut Option<Instant>, low: bool, now: Instant) -> bool {
    if !low {
        *since = None;
        return false;
    }
    now.duration_since(*since.get_or_insert(now)) < EARLY_REST_MOST
}

/// The hits of our last seconds, oldest first: `-820@6.2s` = 820 HP lost 6.2 s before `now`.
fn hits_text(damage: &[(Instant, u32)], now: Instant) -> String {
    let hits: Vec<String> = damage.iter().map(|(at, d)| format!("-{d}@{:.1}s", now.duration_since(*at).as_secs_f32())).collect();
    hits.join(" ")
}

#[derive(Debug)]
pub(super) struct GroupPlan {
    /// Damage or healing, for a Chanter (`rage_step`).
    duty: DutyPlan,
    /// The player who led us, when last seen leading: the server passes the lead on at once when they
    /// disconnect (`PlayerDisconnectedEvent`), to one of us as a rule.
    led_by: Option<(u32, Instant)>,
    /// Walking to a take-off point after the player leading us: where the flight goes, and where
    /// they were then.
    take_off_for: Option<(Position, Position)>,
    /// Our own quests stay on this map (the leader's, out of reach): as the last turn that got to
    /// decide it left it.
    stay: Option<u32>,
    deaths: Vec<Instant>,
    /// Our recruitment is up since (solo), or we keep one up as leader.
    recruiting: Option<Instant>,
    /// Applied to this recruitment, since.
    applied: Option<(u32, Instant)>,
    /// Recruitments already tried.
    tried: HashMap<u32, Instant>,
    /// Applicants already invited.
    invited: HashMap<String, Instant>,
    next_board: Instant,
    next_applications: Instant,
    next_repost: Instant,
    leader_offline_since: Option<Instant>,
    /// Off on a solo quest since (still in the group).
    away_since: Option<Instant>,
    /// On another map than the leader since.
    separated_since: Option<Instant>,
    /// Our quests' fingerprint and when it last changed.
    progress: (u64, Instant),
    /// We had a quest goal at our last group turn.
    has_goal: bool,
    /// Keep out of groups until then (left one that wasn't helping).
    no_group_until: Instant,
    /// The driver's wait for its members.
    wait: GroupWait,
    /// … and at a meeting it called.
    meet: GroupWait,
    /// On our way to the group's meeting (not a pull).
    to_meeting: bool,
    /// Catching up with the group, or our own quests meanwhile.
    chase: Chase,
    no_way: NoWay,
    /// When enough of the party for a `[Group]` quest was last near (`company`).
    company: Option<Instant>,
    /// Trying to rest early, without a healer near, since.
    resting_since: Option<Instant>,
    /// Our character name (our own entries on the board carry it).
    name: String,
    /// The group we are in (to leave the coordinator when it ends).
    group_id: Option<u32>,
    next_touch: Instant,
    /// Quests shared with the group so far, when, and when to share next; a quest goes out again
    /// only for a member who joined since, and not within `RESHARE_AFTER`.
    shared: HashMap<u32, Instant>,
    next_share: Instant,
    /// When to publish our quests to the coordinator next (`QuestView`).
    next_publish: Instant,
    /// When a member last joined (`members_seen` grew).
    joined_at: Option<Instant>,
    /// Members of the group last time (a new one gets our quests offered again).
    members_seen: usize,
    /// Waiting for a player leader we can't get to (or working on the quest that opens the way
    /// to them), since.
    held_since: Option<Instant>,
    /// The way to the player leading us is shut by a quest of ours: the quests one of which
    /// opens it (`Brain::locked_by`), as found by the last `follower_step`.
    leader_lock: Option<Vec<u32>>,
    /// Last whisper to them about it.
    cant_follow_said: Option<Instant>,
    /// Last CM_INSTANCE_LEAVE to follow the leader out.
    left_instance_at: Option<Instant>,
    /// We wanted a party for a quest or an instance at the last tick.
    wanted_party: bool,
    /// The flight transport the player leading us took (`LeaderFlight`).
    leader_flight: Option<LeaderFlight>,
    /// When we last took a flight transport ourselves.
    rode: Option<Instant>,
    /// The elite guards we lead the group past now.
    guards: Option<Guards>,
    /// A quest behind guards our party is too small for, and when we last stood before them: we want more
    /// members (`party_goal`).
    guards_quest: Option<(u32, Instant)>,
    /// Leave requests sent: (group id, when the last went out, how many).
    leaving: Option<(u32, Instant, u8)>,
    /// Healing, in a group or not (`Bot::try_heal_group`).
    heal: HealPlan,
}

/// What to whisper the player leading us when a quest of ours shuts the way to them (`opens`,
/// `Brain::locked_by`): that we are doing it (`doing`), or that we can't go yet.
fn cant_follow_lines(opens: &[u32], doing: bool) -> &'static [&'static str] {
    use super::chat_lines::{ABYSS_LOCKED, ABYSS_UNLOCKING, QUEST_LOCKED, QUEST_UNLOCKING};
    match (crate::quests::opens_abyss(opens), doing) {
        (true, true) => ABYSS_UNLOCKING,
        (true, false) => ABYSS_LOCKED,
        (false, true) => QUEST_UNLOCKING,
        (false, false) => QUEST_LOCKED,
    }
}

/// A flight transport the player leading us was seen taking: until we have taken it too, or
/// `LEADER_FLIGHT_FOR` past its landing, we follow to where it lands, not to the leader in
/// mid-air (which nothing reaches, and which would pick any transport or none).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct LeaderFlight {
    pub(super) map: u32,
    pub(super) end: Position,
    pub(super) seconds: f32,
    pub(super) since: Instant,
    /// How long after the landing it still counts: a player's `LEADER_FLIGHT_FOR`; a bot, whose place we
    /// always know, is followed itself once it has landed.
    pub(super) late: Duration,
}

impl LeaderFlight {
    /// Where to follow to on `map` at `now`, while this is worth following.
    fn target(&self, map: u32, now: Instant) -> Option<Position> {
        (self.map == map
            && now.duration_since(self.since)
                < Duration::from_secs_f32(self.seconds) + self.late)
            .then_some(self.end)
    }
}

/// Elite guards on the way to a quest, which we (the driver) lead the group past.
#[derive(Debug, Clone, Copy)]
struct Guards {
    map: u32,
    spot: Position,
    since: Instant,
    /// We got to them.
    reached: bool,
}

impl Guards {
    /// Whether the group has to keep together at `here` (on `map`): None once it is past them.
    fn step(&mut self, map: u32, here: &Position, now: Instant) -> Option<bool> {
        let d = self.spot.distance(here);
        self.reached |= d <= GUARDS_AT;
        let over = map != self.map || now.saturating_duration_since(self.since) >= GUARDS_FOR || (self.reached && d > GUARDS_NEAR);
        (!over).then_some(d <= GUARDS_NEAR)
    }
}

/// What a follower in the air does about the player leading it (`Bot::fly_with_leader`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AirFollow {
    /// The leader is up here, close by: stay.
    Hover,
    /// Fly to the leader (in the air, or on the ground farther off).
    FlyTo,
    /// The leader stands on the ground right here: land.
    Land,
}

pub(super) fn air_follow(leader_aloft: bool, distance: f32) -> AirFollow {
    if distance > AIR_FOLLOW_DIST {
        AirFollow::FlyTo
    } else if leader_aloft {
        AirFollow::Hover
    } else {
        AirFollow::Land
    }
}

/// Whose being offline makes us leave: the leader, or the player who led us until they went offline
/// (not one who handed the lead over). `player`: a player leads us now. `online`: a member's state
/// (`None`: not in the group).
fn watched_leader(led_by: &mut Option<(u32, Instant)>, leader: u32, player: bool, online: impl Fn(u32) -> Option<bool>, now: Instant) -> u32 {
    if player {
        *led_by = Some((leader, now));
    } else if led_by.is_some_and(|(who, at)| online(who) != Some(false) && now.duration_since(at) > HANDED_OVER) {
        *led_by = None;
    }
    led_by.map_or(leader, |(who, _)| who)
}

/// Whether somebody we invited may still answer.
fn invite_out(invited: &HashMap<String, Instant>) -> bool {
    invited.values().any(|t| t.elapsed() < FIRST_INVITE)
}

impl GroupPlan {
    /// `recruit_now`: post a recruitment right away (testing).
    pub(super) fn new(recruit_now: bool, name: String) -> Self {
        let now = Instant::now();
        COORD.add_bot_name(&name);
        // spread the first board look so bots that log in together don't all recruit at once
        let first = if recruit_now {
            5
        } else {
            rand::thread_rng().gen_range(5..30)
        };
        Self {
            led_by: None,
            take_off_for: None,
            stay: None,
            // as if it had died enough already
            deaths: if recruit_now {
                vec![now; STRUGGLE_DEATHS]
            } else {
                Vec::new()
            },
            recruiting: None,
            applied: None,
            tried: HashMap::new(),
            invited: HashMap::new(),
            next_board: now + Duration::from_secs(first),
            next_applications: now,
            next_repost: now + REPOST_EVERY,
            leader_offline_since: None,
            away_since: None,
            separated_since: None,
            progress: (0, now),
            has_goal: false,
            no_group_until: now,
            wait: GroupWait::default(),
            meet: GroupWait::default(),
            to_meeting: false,
            chase: Chase::default(),
            no_way: NoWay::default(),
            company: None,
            resting_since: None,
            group_id: None,
            next_touch: now,
            shared: HashMap::new(),
            next_share: now,
            next_publish: now,
            joined_at: None,
            members_seen: 0,
            held_since: None,
            leader_lock: None,
            cant_follow_said: None,
            left_instance_at: None,
            wanted_party: false,
            leader_flight: None,
            rode: None,
            guards: None,
            guards_quest: None,
            leaving: None,
            heal: HealPlan::default(),
            duty: DutyPlan::default(),
            name,
        }
    }

    /// Where the flight transport the leader took lands, while we still go after it on `map`.
    pub(super) fn leader_flight_end(&self, map: u32) -> Option<Position> {
        self.leader_flight
            .and_then(|f| f.target(map, Instant::now()))
    }

    pub(super) fn died(&mut self) {
        self.chase.died();
        self.deaths.push(Instant::now());
        self.deaths.retain(|t| t.elapsed() < STRUGGLE_WINDOW);
    }
}

fn level_fits(a: i32, b: i32) -> bool {
    (a - b).abs() <= LEVEL_SPREAD
}

/// The map a bot's board text names (`… @<mapId>`); players' texts usually name none.
fn map_of(message: &str) -> Option<u32> {
    let (_, rest) = message.rsplit_once('@')?;
    rest.trim().parse().ok()
}

/// The instance a bot's board text names (`… #<mapId> …`): what it wants the party for.
fn instance_of(message: &str) -> Option<u32> {
    message
        .split_whitespace()
        .find_map(|w| w.strip_prefix('#')?.parse().ok())
}

/// Whether a board text is for us: it names our map (or none), or the instance we want a party
/// for ourselves (`instance`), wherever its writer is.
fn text_fits(message: &str, map: u32, instance: Option<u32>) -> bool {
    map_of(message).is_none_or(|m| m == map)
        || instance.is_some_and(|i| instance_of(message) == Some(i))
}

/// A recruitment we could join: not ours, room left, its levels near ours, and our map (when
/// it names one) or the instance we want to go to.
fn recruitment_fits(
    r: &Recruitment,
    me: u32,
    my_name: &str,
    level: i32,
    map: u32,
    instance: Option<u32>,
) -> bool {
    r.id != me
        && r.name != my_name
        && (r.size as usize) < GROUP_SIZE
        && level_fits(r.min_level as i32, level)
        && level_fits(r.max_level as i32, level)
        && text_fits(&r.message, map, instance)
}

/// The recruitment to join: groups before solo recruiters, bigger ones first, then the lowest id.
fn best<'a>(rs: impl Iterator<Item = &'a Recruitment>) -> Option<&'a Recruitment> {
    rs.max_by_key(|r| (!r.solo, r.size, std::cmp::Reverse(r.id)))
}

/// An applicant to invite: near our level, and on our map (when the text names one) or after
/// the instance we recruit for.
fn applicant_fits(a: &Application, me: u32, level: i32, map: u32, instance: Option<u32>) -> bool {
    a.player != me && level_fits(a.level as i32, level) && text_fits(&a.message, map, instance)
}

impl Bot<'_> {
    /// In a party a player leads (not us, not one of our bots).
    pub(super) fn player_led(&self) -> bool {
        let Some(g) = self.world.group.as_ref() else {
            return false;
        };
        // (a leader whose name we never got is a bot when it posts goals to the coordinator:
        // 538 took one for a player, 2026-11-22)
        g.leader != self.world.me
            && !g
                .members
                .get(&g.leader)
                .and_then(|m| m.info.name.as_deref())
                .is_some_and(|n| COORD.is_bot_name(n))
            && !COORD.is_bot(g.id, g.leader)
    }

    /// Leaves our party, a group or an alliance.
    pub(super) fn leave_party(&self, s: &Session) -> Result<(), ClientError> {
        let alliance = self.world.group.as_ref().is_some_and(|g| g.alliance);
        s.send(cm::leave_party(self.world.me, alliance))
    }

    /// The player leading our party, when online and on this map: where they are, and whether
    /// they are up in the air (flying, or with no ground under them).
    pub(super) fn led_by(&self) -> Option<(Position, bool)> {
        if !self.player_led() {
            return None;
        }
        let g = self.world.group.as_ref()?;
        let m = g
            .members
            .get(&g.leader)
            .filter(|m| m.online && m.info.map_id == self.world.world_id)?;
        let at = m.info.position;
        Some((at, m.info.flying || self.in_the_air(at)))
    }

    /// The player leading us started a flight transport (`path`, seen as SM_EMOTION): where it
    /// lands is where we follow to, which takes us onto the same transport.
    pub(super) fn leader_took_flight(&mut self, sender: u32, path: u32) {
        let leads = self.player_led()
            && self
                .world
                .group
                .as_ref()
                .is_some_and(|g| g.leader == sender);
        if !leads {
            return;
        }
        let Some(t) = self
            .brain
            .as_ref()
            .and_then(|b| b.data().travel.flypath(path).cloned())
        else {
            return;
        };
        info!(path, secs = t.seconds, to = ?(t.end.x, t.end.y, t.end.z), "the leader took a flight transport: following to its landing");
        self.group_plan.leader_flight = Some(LeaderFlight {
            map: t.end.map_id,
            end: Position {
                x: t.end.x,
                y: t.end.y,
                z: t.end.z,
                heading: 0,
            },
            seconds: t.seconds,
            since: Instant::now(),
            late: LEADER_FLIGHT_FOR,
        });
    }

    /// The bot we follow took a flight transport: its landing, not the bot in mid-air, is where we go (117
    /// of 126 bots "stuck" in 2 h on 2027-01-01 were looking for a path up there). It says so itself
    /// (`took_flight`), however far off we are.
    fn guide_took_flight(&mut self, gid: u32, guide: u32) {
        let Some(r) = COORD.ride(gid, guide) else { return };
        // (the one we took too, or an old one)
        if self.group_plan.rode.is_some_and(|t| t >= r.since) || self.group_plan.leader_flight.is_some_and(|f| f.since == r.since) {
            return;
        }
        let f = LeaderFlight { map: r.map, end: r.end, seconds: r.seconds, since: r.since, late: GUIDE_LANDS };
        if f.target(self.world.world_id, Instant::now()).is_some() {
            debug!(secs = r.seconds, to = ?(r.end.x, r.end.y, r.end.z), "the driver took a flight transport: following to its landing");
            self.group_plan.leader_flight = Some(f);
        }
    }

    /// We are on a flight transport ourselves (`path`): the leader's is taken, or no longer the way. Those
    /// who follow us learn where it lands.
    pub(super) fn took_flight(&mut self, path: u32) {
        let now = Instant::now();
        self.group_plan.leader_flight = None;
        self.group_plan.rode = Some(now);
        let end = self.brain.as_ref().and_then(|b| b.data().travel.flypath(path)).map(|t| (t.end.map_id, Position { x: t.end.x, y: t.end.y, z: t.end.z, heading: 0 }, t.seconds));
        if let (Some((map, end, seconds)), Some(g)) = (end, self.world.group.as_ref()) {
            COORD.rides(g.id, self.world.me, Ride { map, end, seconds, since: now });
        }
    }

    /// Where the flight transport the leader took lands, while we still go after it.
    pub(super) fn leader_flight_end(&self) -> Option<Position> {
        self.group_plan.leader_flight_end(self.world.world_id)
    }

    /// Flying, in a party a player leads: stay with them. Up to them when they are farther off,
    /// hovering when they are up here, down to land when they stand on the ground. False when
    /// no player leads us on this map or the way to them is out of the fly area (the caller
    /// flies down and lands; on the ground we follow on foot).
    pub(super) fn fly_with_leader(&mut self, s: &Session) -> Result<bool, ClientError> {
        let Some((to, aloft)) = self.led_by() else {
            return Ok(false);
        };
        // (on a flight transport: nothing to fly after, we take it from the ground)
        if self.leader_flight_end().is_some() {
            return Ok(false);
        }
        let at = self.world.position;
        match air_follow(aloft, at.distance(&to)) {
            AirFollow::Hover => {
                self.state = State::Idle {
                    until: Instant::now() + Duration::from_millis(500),
                };
            }
            // beside the edge they stand behind (2026-12-26: five came down 100 m below): right to them,
            // else to the nearest ground (the caller)
            AirFollow::Land if !self.can_land_at(at) => {
                let over = Position { z: to.z + 1.0, ..to };
                if at.distance_2d(&to) <= 1.0 || !self.can_fly_at(over) {
                    return Ok(false);
                }
                let Some(way) = self.air_way(at, over) else { return Ok(false) };
                self.fly_through(s, &way, Goal::Follow)?;
            }
            AirFollow::Land => {
                debug!("the leader is on the ground here: landing");
                self.land(s)?;
                self.state = State::Idle {
                    until: Instant::now() + Duration::from_millis(1500),
                };
            }
            AirFollow::FlyTo => {
                let d = at.distance(&to);
                let k = (d - AIR_FOLLOW_STOP) / d;
                let stop = Position {
                    x: at.x + (to.x - at.x) * k,
                    y: at.y + (to.y - at.y) * k,
                    // (a leader on the ground: down to just above it)
                    z: at.z + (to.z - at.z) * k + if aloft { 0.0 } else { 1.0 },
                    heading: at.heading_towards(&to),
                };
                if !self.can_fly_at(stop) {
                    return Ok(false);
                }
                // (round walls and rock)
                let Some(way) = self.air_way(at, stop) else { return Ok(false) };
                self.fly_through(s, &way, Goal::Follow)?;
            }
        }
        Ok(true)
    }

    /// On the ground, no walk to the player leading us, who is up in the air: take off and fly
    /// to them (waiting for flight time first when it takes that). False when flying can't help.
    pub(super) fn fly_up_to_leader(
        &mut self,
        s: &Session,
        from: Position,
        to: Position,
    ) -> Result<bool, ClientError> {
        if self.world.flying || self.leader_flight_end().is_some() {
            return Ok(false);
        }
        if !self.led_by().is_some_and(|(_, aloft)| aloft) {
            return Ok(false);
        }
        let d = from.distance(&to).max(0.1);
        let k = ((d - AIR_FOLLOW_STOP) / d).max(0.0);
        let stop = Position {
            x: from.x + (to.x - from.x) * k,
            y: from.y + (to.y - from.y) * k,
            z: from.z + (to.z - from.z) * k,
            heading: 0,
        };
        match self.air_route_anyhow(from, stop) {
            Some(AirRoute::Go(corners)) => {
                info!(?to, fp = self.world.fp, "flying up to the leader");
                self.take_off(s, corners, Goal::Follow)?;
                Ok(true)
            }
            Some(AirRoute::Wait(wait)) => {
                info!(
                    fp = self.world.fp,
                    wait_s = wait.as_secs(),
                    "the leader is in the air: waiting for flight time"
                );
                self.state = State::Idle {
                    until: Instant::now() + wait,
                };
                self.fly_wait_until = Some(Instant::now() + wait);
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Refuse bots' invites and keep off the group board for `d` (players may still invite us).
    pub(super) fn keep_out_of_bot_groups(&mut self, d: Duration) {
        let p = &mut self.group_plan;
        p.no_group_until = p.no_group_until.max(Instant::now() + d);
    }

    fn grouping_allowed(&self) -> bool {
        matches!(self.behavior, Behavior::Quest | Behavior::Hunt)
    }

    fn in_solo_instance(&self, map: u32) -> bool {
        self.brain
            .as_ref()
            .is_some_and(|b| b.data().travel.solo_instance(map))
    }

    /// Playing on our own right now: in an instance only we can be in, or on a solo quest.
    fn solo_now(&self) -> bool {
        self.in_solo_instance(self.world.world_id)
            || self.brain.as_ref().is_some_and(|b| {
                self.quest_task
                    .as_ref()
                    .is_some_and(|t| b.data().solo(t.quest()))
            })
    }

    /// A member off on a solo quest, or in an instance we can't enter.
    fn member_away(&self, group: u32, member: u32) -> bool {
        COORD.away(group, member)
            || self
                .world
                .group
                .as_ref()
                .and_then(|g| g.members.get(&member))
                .is_some_and(|m| {
                    self.in_solo_instance(m.info.map_id) && m.info.map_id != self.world.world_id
                })
    }

    /// The member we follow now: the group's quest driver, or a player leading the group.
    fn guide_id(&self) -> Option<u32> {
        let g = self.world.group.as_ref()?;
        self.guide
            .filter(|d| *d != self.world.me && g.members.contains_key(d))
    }

    /// Our next quest goal, for the group's coordination.
    fn my_want(&mut self) -> Option<Want> {
        let inside = self.in_group_instance();
        let quests: Vec<u32> = self.world.quests.keys().copied().collect();
        // `--instance-first`: the instance is our goal while we lead the party to it
        if let Some(instance) = self.instance.first_target() {
            let at = self.world.position;
            return Some(Want {
                quest: 0,
                map: self.world.world_id,
                at,
                here: at,
                progress: 0,
                quests,
                solo: false,
                party: true,
                instance: Some(instance),
                inside,
                leaves: false,
                by_hop: false,
                outleveled: false,
                distance: 0.0,
            });
        }
        let mut brain = self.brain.take()?;
        let task = brain.next_task(&self.world);
        let at = task.as_ref().and_then(|t| self.task_position(&brain, t));
        self.brain = Some(brain);
        let (task, (at, by_hop)) = (task?, at?);
        let quest = task.quest();
        // (what the quest collects too: it doesn't show in the vars, and a member picking up item
        // after item isn't stalled, `coord::STALLED_AFTER`)
        let items: u64 = self
            .brain
            .as_ref()
            .and_then(|b| b.data().quests.get(quest))
            .map_or(0, |t| t.collect.iter().map(|(item, _)| self.world.item_count(*item)).sum());
        let progress = self
            .world
            .quest(quest)
            .map_or(0, |q| (q.status as u64) << 32 | q.vars as u64)
            ^ items.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        // (rings are flown alone, and on a timer for the Abyss entry quests: 2026-11-29 a member
        // talked the 70 s timer on and went back to following, 166 times)
        let solo = self.brain.as_ref().is_some_and(|b| b.data().solo(quest))
            || self.in_solo_instance(self.world.world_id)
            // (the one following us is ours alone, and lost if we go after the group)
            || matches!(task, Task::Rings { .. } | Task::Escort { .. })
            // (a work order at our master, 2026-12-22: 537 led its group round the crafting hall,
            // and 538, 572 followed theirs away with the order taken or even crafted, and handed it
            // in 25 to 46 min later)
            || (!self.player_led() && self.brain.as_ref().is_some_and(|b| b.work_order() == Some(quest)));
        // (a monster led somewhere would be killed on the way by the group)
        let solo = solo || (matches!(task, Task::Kill { .. }) && self.brain.as_ref().is_some_and(|b| b.lure_spot(&self.world, quest).is_some()));
        let need = self.brain.as_ref().and_then(|b| b.data().group_need(quest));
        let outleveled = self.world.group.as_ref().is_some_and(|g| {
            let levels: Vec<u32> = g.members.values().map(|m| m.info.level as u32).filter(|l| *l > 0).collect();
            let level = levels.iter().sum::<u32>() / levels.len().max(1) as u32;
            self.brain.as_ref().is_some_and(|b| !b.suits(quest, level.min(255) as u8))
        });
        let distance = at.distance(&self.world.position);
        Some(Want {
            quest,
            map: self.world.world_id,
            at,
            here: self.world.position,
            progress,
            quests,
            solo,
            party: need.is_some(),
            instance: need.and_then(|n| n.instance),
            inside,
            leaves: inside && by_hop,
            by_hop,
            outleveled,
            distance,
        })
    }

    /// Where a task takes us on this map (our own position for tasks done on the spot), and
    /// whether that is a teleporter or portal on the way to another map.
    fn task_position(&self, brain: &Brain, task: &Task) -> Option<(Position, bool)> {
        let npcs: Vec<u32> = match task {
            Task::Talk { npc, .. } | Task::Approach { npc, .. } | Task::Travel { npc, .. } => {
                vec![*npc]
            }
            Task::Kill { npcs, .. }
            | Task::Use { npcs, .. }
            | Task::Gather { npcs, .. }
            | Task::Buy { npcs, .. } => npcs.clone(),
            Task::Visit { at, .. } | Task::Grind { at, .. } | Task::Escort { to: at, .. } => return Some((*at, false)),
            _ => return Some((self.world.position, false)),
        };
        let travels = matches!(task, Task::Travel { .. });
        let here = self.world.position;
        npcs.iter()
            .filter_map(|&n| match brain.locate(&self.world, n)? {
                Location::Visible { position, .. } | Location::Spot(position) => {
                    Some((position, travels))
                }
                Location::Travel { npc, .. } => match brain.locate(&self.world, npc)? {
                    Location::Visible { position, .. } | Location::Spot(position) => {
                        Some((position, true))
                    }
                    Location::Travel { .. } => None,
                },
            })
            .min_by(|a, b| {
                a.1.cmp(&b.1)
                    .then(a.0.distance(&here).total_cmp(&b.0.distance(&here)))
            })
    }

    /// The text of our recruitment on the board: what we want a party for (the instance by map
    /// id too, for bots on other maps who want the same), else `lead`; always with our map.
    fn board_text(&self, lead: &str) -> String {
        let map = self.world.world_id;
        match self.party_goal() {
            Some((Some(instance), name)) => format!("LFG {name} #{instance} @{map}"),
            Some((None, name)) => format!("LFG {name} @{map}"),
            None => format!("{lead} @{map}"),
        }
    }

    /// The instance we want a party for, if any.
    fn party_instance(&self) -> Option<u32> {
        self.party_goal().and_then(|(instance, _)| instance)
    }

    /// In a group: who drives our quests now, and what we do this turn. (Our own quests stay
    /// on this map as long as the turns that decide it say so: `GroupPlan::stay`.)
    pub(super) fn group_turn(&mut self, s: &Session) -> Result<GroupTurn, ClientError> {
        // (on another map now: that stay is over)
        let here = self.world.world_id;
        self.group_plan.stay = self.group_plan.stay.filter(|m| *m == here);
        let turn = self.group_turn_inner(s);
        self.set_stay(self.group_plan.stay);
        turn
    }

    fn group_turn_inner(&mut self, s: &Session) -> Result<GroupTurn, ClientError> {
        let Some((gid, leader, mut members)) = self.world.group.as_ref().map(|g| {
            (
                g.id,
                g.leader,
                g.members.keys().copied().collect::<Vec<u32>>(),
            )
        }) else {
            self.guide = None;
            self.group_plan.stay = None;
            return Ok(GroupTurn::Free);
        };
        // (a rest decides nothing: the stay goes on. 2026-12-25: every rest ended it, and with it what
        // was shelved for it, so the next turn chose a quest elsewhere and then one here again)
        if self.early_rest_step(s)? {
            return Ok(GroupTurn::Busy);
        }
        let me = self.world.me;
        members.push(me);
        let want = if self.behavior == Behavior::Quest {
            self.my_want()
        } else {
            None
        };
        let (want_quest, want_near) = (
            want.as_ref().map(|w| w.quest),
            want.as_ref().is_some_and(|w| goal_nearby(w, self.world.world_id, &self.world.position)),
        );
        // a solo quest (or an instance only we are in, even with nothing left to do here): play
        // on our own while still in the group
        let away =
            want.as_ref().is_some_and(|w| w.solo) || self.in_solo_instance(self.world.world_id);
        self.group_plan.has_goal = want.is_some();
        COORD.post(gid, me, want);
        // from here on the turn decides (our goal above was still chosen with the last stay)
        self.group_plan.stay = None;
        // (errands come before the group's turn: whatever we were off for is done, or waits)
        if self.group_plan.chase.own.is_none() {
            COORD.set_aside(gid, me, None);
        }
        self.group_plan.to_meeting = false;
        if away {
            if self.group_plan.away_since.is_none() {
                info!(
                    quest = want_quest,
                    "solo quest: stepping away from the group"
                );
                self.group_plan.away_since = Some(Instant::now());
            }
            self.guide = None;
            self.group_plan.wait.pause();
            return Ok(GroupTurn::Drive);
        }
        if let Some(since) = self.group_plan.away_since.take() {
            info!(away_s = since.elapsed().as_secs(), "back from a solo quest");
        }
        // a group led by a player follows the player; among bots, the coordinator decides (the
        // leader when no bot has a goal, unless it is off on a solo quest)
        let driver = if leader == me || COORD.is_bot(gid, leader) {
            COORD
                .driver(gid, &members)
                .or(Some(leader).filter(|l| *l == me || !self.member_away(gid, *l)))
        } else {
            Some(leader)
        };
        if driver == Some(me) {
            if self.guide.is_some() {
                info!(quest = want_quest, "driving the group's quests");
            }
            self.guide = None;
            if self.meet_step(s)? {
                return Ok(GroupTurn::Busy);
            }
            // (at an instance's door the rally does the waiting: this one kept us from looking at it)
            if !self.rallying() && self.wait_for_group() {
                COORD.hold_wheel(gid, me);
                // (resting meanwhile, as in a wait for a pull)
                if self.world.hp_percent() < 98 || self.mp_percent() < 98 {
                    self.sit_down(s)?;
                }
                self.state = State::Idle {
                    until: Instant::now() + Duration::from_secs(1),
                };
                return Ok(GroupTurn::Busy);
            }
            return Ok(GroupTurn::Drive);
        }
        if self.guide != driver {
            if self.guide.is_none() && COORD.gave_up(gid, me) {
                let name = driver.and_then(|d| self.world.group.as_ref()?.members.get(&d)?.info.name.clone()).unwrap_or_default();
                info!(quest = want_quest, driver = %BotName(&name), "our quest gets nowhere: another member drives");
            }
            debug!(driver = ?driver, "following the group's driver");
        }
        self.guide = driver;
        self.group_plan.wait.pause();
        let turn = match self.follower_step(s)? {
            FollowerTurn::Busy => GroupTurn::Busy,
            FollowerTurn::WithLeader => {
                // the group is here: do our own goal if it is close (a hand-in, an object nearby)
                if want_near {
                    GroupTurn::Drive
                } else {
                    self.rest_with_leader(s)?;
                    self.state = State::Idle {
                        until: Instant::now() + Duration::from_millis(800),
                    };
                    GroupTurn::Busy
                }
            }
            // a player's party: wait for a way to them rather than wander off on our own, unless
            // a quest of ours shuts it (the Abyss gates): then that quest, when it can move now
            FollowerTurn::LeaderOutOfReach if self.player_led() => {
                let lock = self.group_plan.leader_lock.clone();
                if let Some(opens) = lock {
                    let doable = self
                        .brain
                        .as_mut()
                        .is_some_and(|b| b.unlock_task(&self.world, &opens).is_some());
                    self.tell_leader(cant_follow_lines(&opens, doable), !doable);
                    if doable {
                        self.set_unlock(opens);
                        return Ok(GroupTurn::Drive);
                    }
                } else {
                    self.tell_leader(super::chat_lines::CANT_FOLLOW, true);
                }
                self.set_unlock(Vec::new());
                self.rest_with_leader(s)?;
                self.state = State::Idle {
                    until: Instant::now() + Duration::from_secs(2),
                };
                return Ok(GroupTurn::Busy);
            }
            // among bots: our own things meanwhile, here when we are on the leader's map (a quest
            // elsewhere and the way back to the leader make a loop)
            FollowerTurn::LeaderOutOfReach => {
                // (the one we follow, the driver, need not be the group's leader: 532 led its
                // group, followed 564 and went back and forth 51 times, 2026-12-14)
                let guide = self.guide_id();
                let leader_map = self.world.group.as_ref().and_then(|g| g.members.get(&guide?)).map(|m| m.info.map_id);
                let here = self.world.world_id;
                self.group_plan.held_since = None;
                self.set_unlock(Vec::new());
                self.group_plan.stay = Some(here).filter(|m| leader_map == Some(*m));
                // (no `[Group]` quest for one alone: we choose this very turn)
                self.sync_party();
                return Ok(GroupTurn::Free);
            }
        };
        // (waiting for our turn to search for the way to them, we may not get there either)
        if !self.waits_for_turn() {
            self.group_plan.held_since = None;
        }
        self.set_unlock(Vec::new());
        Ok(turn)
    }

    /// Our own quests on `map` only, or anywhere again (`Brain::set_stay`).
    pub(super) fn set_stay(&mut self, map: Option<u32>) {
        self.group_plan.stay = map;
        if let Some(brain) = self.brain.as_mut() {
            brain.set_stay(map);
        }
    }

    /// Our quests work only towards these (`Brain::set_unlock`; empty: as usual).
    pub(super) fn set_unlock(&mut self, opens: Vec<u32>) {
        if let Some(brain) = self.brain.as_mut() {
            brain.set_unlock(opens);
        }
    }

    /// We can't get to the player leading us (`waiting`: we wait here, fighting what attacks
    /// us, see `choose_next`, and try again next turn; else we work on the quest that opens the
    /// way): after a while tell them, with a line from `pool`.
    fn tell_leader(&mut self, pool: &'static [&'static str], waiting: bool) {
        let now = Instant::now();
        let leader = self
            .world
            .group
            .as_ref()
            .and_then(|g| g.members.get(&g.leader))
            .map(|m| {
                (
                    m.info.name.clone().unwrap_or_default(),
                    m.info.map_id,
                    m.online,
                )
            });
        let (name, map, online) = leader.unwrap_or_default();
        let p = &mut self.group_plan;
        let since = *p.held_since.get_or_insert_with(|| {
            info!(leader = %BotName(&name), map, online, waiting, lock = ?p.leader_lock, "can't reach the leader");
            now
        });
        let tell = online
            && !name.is_empty()
            && now.duration_since(since) > CANT_FOLLOW_AFTER
            && p.cant_follow_said
                .is_none_or(|t| now.duration_since(t) > CANT_FOLLOW_EVERY);
        if tell {
            p.cant_follow_said = Some(now);
            self.chat_whisper_line(&name, pool);
        }
    }

    fn group_size(&self) -> usize {
        self.world.group.as_ref().map_or(1, |g| g.members.len() + 1)
    }

    /// Group events from the world.
    pub(super) fn on_group_event(
        &mut self,
        s: &Session,
        ev: WorldEvent,
    ) -> Result<(), ClientError> {
        match ev {
            WorldEvent::GroupInvite {
                inviter,
                code,
                sender_id,
            } => {
                // accept invites from anyone (bots answering our recruitment, or players); a bot's
                // only when we don't play solo now and didn't just leave a group that wasn't helping
                let player = !COORD.is_bot_name(&inviter);
                // a player's alliance invite reaches us in a group only as its leader, for the
                // whole group (`PlayerAllianceInvite`): we bring it along, unless a player leads
                // it (then they are asked, not us)
                let alliance = code == aion_client::world::ALLIANCE_INVITE;
                let free = self.world.group.is_none() || (alliance && player && self.world.is_leader());
                let yes = free
                    && self.grouping_allowed()
                    && (player
                        || (!self.solo_now() && Instant::now() >= self.group_plan.no_group_until));
                info!(inviter = %BotName(&inviter), yes, alliance, "group invite");
                s.send(cm::question_response(code, yes, sender_id))?;
            }
            WorldEvent::GroupChanged => {
                let size = self.group_size();
                let leader = self.world.is_leader();
                COORD.set_party(self.world.me, self.world.group.as_ref().map(|g| g.id));
                let me = self.world.me;
                let p = &mut self.group_plan;
                match &self.world.group {
                    Some(g) => {
                        // (one that reached the server after the group formed stays on the board, and
                        // others went on inviting us: `addApplication`)
                        if p.applied.take().is_some() {
                            s.send(find_group::withdraw(me))?;
                        }
                        if p.group_id != Some(g.id) {
                            p.leaving = None;
                            p.led_by = None;
                            // a new group: its time without progress starts now, nothing shared yet
                            p.progress.1 = Instant::now();
                            p.separated_since = None;
                            p.wait = GroupWait::default();
                            p.shared.clear();
                            p.joined_at = None;
                            // (the other applicants were kept waiting: `invites_now`)
                            p.next_applications = Instant::now() + Duration::from_secs(1);
                        }
                        p.group_id = Some(g.id);
                        // a member stops recruiting; a leader keeps filling up to six, posting
                        // again right away (forming the group took the solo recruitment down)
                        if !leader || size >= GROUP_SIZE {
                            p.recruiting = None;
                        } else if p.recruiting.is_some()
                            && p.next_repost > Instant::now() + Duration::from_secs(2)
                        {
                            p.next_repost = Instant::now() + Duration::from_secs(2);
                        }
                        let names: Vec<String> = g
                            .members
                            .values()
                            .filter_map(|m| m.info.name.as_deref().map(|n| BotName(n).to_string()))
                            .collect();
                        info!(leader, members = ?names, "group");
                    }
                    None => {
                        info!("left the group");
                        if let Some(id) = p.group_id.take() {
                            COORD.leave(id, self.world.me);
                        }
                        self.guide = None;
                        let p = &mut self.group_plan;
                        p.leader_offline_since = None;
                        // (left for good: kept, the next leave of the same group began as a second try, the
                        // wrong way, and the server had us in it for hours: 108 bots, 2026-12-25)
                        p.leaving = None;
                        p.led_by = None;
                        p.away_since = None;
                        p.separated_since = None;
                        p.recruiting = None;
                        if matches!(
                            self.state,
                            State::Moving {
                                goal: Goal::Follow,
                                ..
                            }
                        ) {
                            self.state = State::Idle {
                                until: Instant::now(),
                            };
                        }
                    }
                }
            }
            WorldEvent::Applications(list) => self.invite_applicants(s, &list)?,
            WorldEvent::QuestShareOffer { quest, sharer } => {
                let member = self
                    .world
                    .group
                    .as_ref()
                    .is_some_and(|g| g.members.contains_key(&sharer));
                let driven = self.world.group.as_ref().and_then(|g| COORD.driven_quest(g.id)) == Some(quest);
                let take = member
                    && self
                        .brain
                        .as_ref()
                        .is_some_and(|b| b.would_take(&self.world, quest, driven));
                let name = self
                    .brain
                    .as_ref()
                    .map(|b| b.name(quest).to_string())
                    .unwrap_or_default();
                // (a full log declines everything: `Brain::log_has_room`)
                let in_log = self.brain.as_ref().map_or(0, |b| b.quests_in_log(&self.world));
                info!(quest, %name, sharer, take, in_log, "shared quest offered");
                if take {
                    // (one place less in the log: tell the others soon, when the server has answered)
                    self.group_plan.next_publish = Instant::now() + Duration::from_secs(1);
                    // retail's "yes": CM_DIALOG_SELECT to the sharer (`Quest_ShowShareInvite`); "no" sends nothing
                    s.send(cm::dialog_select(
                        sharer,
                        cm::dialog_action::QUEST_ACCEPT_1,
                        1,
                        4,
                        quest,
                    ))?;
                }
            }
            WorldEvent::Recruitments(list) => self.answer_recruitments(s, &list)?,
            _ => {}
        }
        Ok(())
    }

    fn invite_applicants(&mut self, s: &Session, list: &[Application]) -> Result<(), ClientError> {
        if self.group_plan.recruiting.is_none() {
            return Ok(());
        }
        let size = self.group_size();
        let (me, level, map) = (
            self.world.me,
            self.world.stats.level as i32,
            self.world.world_id,
        );
        let instance = self.party_instance();
        let p = &mut self.group_plan;
        p.invited
            .retain(|_, t| t.elapsed() < Duration::from_secs(120));
        let fresh: Vec<&Application> = list
            .iter()
            .filter(|a| {
                applicant_fits(a, me, level, map, instance) && !p.invited.contains_key(&a.name)
            })
            .collect();
        let most = invites_now(size, p.invited.values().map(|t| t.elapsed()).min());
        for a in fresh.into_iter().take(most) {
            info!(name = %BotName(&a.name), level = a.level, "inviting applicant");
            s.send(cm::invite_to_group(&a.name))?;
            p.invited.insert(a.name.clone(), Instant::now());
        }
        Ok(())
    }

    /// Solo: join a fitting recruitment, or recruit ourselves when there is none. A solo
    /// recruiter that sees another fitting recruitment from a bot with a lower object id joins that
    /// one instead, so two small groups don't form side by side.
    fn answer_recruitments(
        &mut self,
        s: &Session,
        list: &[Recruitment],
    ) -> Result<(), ClientError> {
        if self.world.group.is_some() || self.group_plan.applied.is_some() {
            return Ok(());
        }
        // (one of ours may form our own group any moment)
        if self.group_plan.recruiting.is_some() && invite_out(&self.group_plan.invited) {
            return Ok(());
        }
        let (me, level, map) = (
            self.world.me,
            self.world.stats.level as i32,
            self.world.world_id,
        );
        let class = self.class_now() as u8;
        let instance = self.party_instance();
        let recruit_text = self.board_text("Group up");
        let apply_text = match instance {
            Some(i) => format!("Can help #{i} @{map}"),
            None => format!("Can help @{map}"),
        };
        let p = &mut self.group_plan;
        p.tried.retain(|_, t| t.elapsed() < RETRY_RECRUITMENT_AFTER);
        let fits = |r: &&Recruitment| {
            recruitment_fits(r, me, &p.name, level, map, instance) && !p.tried.contains_key(&r.id)
        };
        // groups first (largest), then other solo recruiters
        let pick = match p.recruiting {
            // already recruiting: defer to an existing group, or a solo recruiter with a lower id
            Some(_) => best(list.iter().filter(fits).filter(|r| !r.solo || r.id < me)),
            None => best(list.iter().filter(fits)),
        };
        match pick {
            Some(r) => {
                if p.recruiting.take().is_some() {
                    debug!(other = %BotName(&r.name), "joining another recruitment instead of ours");
                    s.send(find_group::remove_recruitment(me))?;
                }
                info!(recruiter = %BotName(&r.name), message = %r.message, "applying to a recruitment");
                s.send(find_group::apply(
                    me,
                    &apply_text,
                    class,
                    level.clamp(1, 255) as u8,
                ))?;
                p.applied = Some((r.id, Instant::now()));
                p.tried.insert(r.id, Instant::now());
            }
            None if p.recruiting.is_none() => {
                info!(message = %recruit_text, "no group to join: recruiting");
                s.send(find_group::recruit(me, &recruit_text))?;
                p.recruiting = Some(Instant::now());
                p.next_applications = Instant::now() + Duration::from_secs(10);
            }
            None => {}
        }
        Ok(())
    }

    /// Board and membership timers; called every step.
    pub(super) fn group_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        if !self.grouping_allowed() {
            return Ok(());
        }
        let now = Instant::now();
        let me = self.world.me;
        let map = self.world.world_id;
        let size = self.group_size();
        if let Some(gid) = self.world.group.as_ref().map(|g| g.id) {
            self.share_quests(s, now)?;
            self.chase_tick(s, gid, now)?;
            self.guards_tick(s, gid)?;
            self.take_off_check(s)?;
            if self.on_flight_trip() {
                COORD.on_trip(gid, me);
            }
            // our quest goal stays posted while we are busy (it is recomputed between tasks)
            if now >= self.group_plan.next_touch {
                COORD.touch(gid, me);
                self.group_plan.next_touch = now + Duration::from_secs(10);
                let fp = quests_fingerprint(&self.world, self.collected_items());
                if fp != self.group_plan.progress.0 {
                    self.group_plan.progress = (fp, now);
                }
            }
            if let Some(reason) = self.leave_check(now) {
                // one request at a time: the server ignores a leave from someone it has in no
                // team (or in another kind of team), and 538 sent one every step for 4 min
                // (2026-11-22): again the other way (group/alliance), then drop the group here
                let tries = match self.group_plan.leaving {
                    Some((g, at, n)) if g == gid => {
                        if now.duration_since(at) < LEAVE_RETRY {
                            return Ok(());
                        }
                        n
                    }
                    _ => 0,
                };
                let alliance = self.world.group.as_ref().is_some_and(|g| g.alliance);
                match tries {
                    0 => {
                        info!(?reason, "leaving the group");
                        self.leave_party(s)?;
                    }
                    1 => {
                        info!(?reason, alliance = !alliance, "still in the group: leaving again the other way");
                        s.send(cm::leave_party(me, !alliance))?;
                    }
                    _ => {
                        warn!(group = gid, ?reason, "the server doesn't take our leave: dropping the group on our side");
                        self.world.group = None;
                        self.group_plan.leaving = None;
                        // as if the server had said so: out of COORD (we may have been its driver),
                        // no guide, no recruiting (TODO 34.15)
                        self.on_group_event(s, WorldEvent::GroupChanged)?;
                        return Ok(());
                    }
                }
                self.group_plan.leaving = Some((gid, now, tries + 1));
                let p = &mut self.group_plan;
                p.no_group_until = now + reason.rejoin_after();
                p.away_since = None;
                p.separated_since = None;
                return Ok(());
            }
            let led = self.player_led();
            let Some(g) = &self.world.group else {
                return Ok(());
            };
            // a group whose leader stays offline is no use, nor one whose player is gone and left the
            // lead to one of us (unless another player is still in it)
            let named = g.members.get(&g.leader).is_some_and(|m| m.info.name.is_some());
            let player_here = g.members.values().any(|m| m.online && m.info.name.as_deref().is_some_and(|n| !COORD.is_bot_name(n)));
            let watched = watched_leader(&mut self.group_plan.led_by, g.leader, led && named, |id| g.members.get(&id).map(|m| m.online), now);
            let watched = if player_here { g.leader } else { watched };
            let leader_online = watched == me || g.members.get(&watched).is_some_and(|m| m.online);
            let leader = g.leader == me;
            let repost_text = self.board_text("Group up");
            let p = &mut self.group_plan;
            match (leader_online, p.leader_offline_since) {
                (true, _) => p.leader_offline_since = None,
                (false, None) => p.leader_offline_since = Some(now),
                (false, Some(t)) if t.elapsed() > LEADER_GONE => {
                    info!("leader offline: leaving the group");
                    s.send(cm::leave_party(me, g.alliance))?;
                    p.leader_offline_since = None;
                }
                _ => {}
            }
            // a leader fills the group up to six: the recruitment again (as the group), applications
            // (not while it is off on a solo quest: the board text would name its instance)
            if leader && size < GROUP_SIZE && p.away_since.is_none() && p.leader_offline_since.is_none() {
                if now >= p.next_repost {
                    s.send(find_group::recruit(me, &repost_text))?;
                    p.recruiting = Some(now);
                    p.next_repost = now + REPOST_EVERY;
                }
                if p.recruiting.is_some() && now >= p.next_applications {
                    s.send(find_group::list_applications())?;
                    p.next_applications = now + APPLICATIONS_EVERY;
                }
            }
            return Ok(());
        }
        // solo quest, or just out of a group that didn't help: off the board
        let solo = self.solo_now();
        let wants_party = self.party_goal().is_some();
        let p = &mut self.group_plan;
        // something to get a party for turned up: look at the board now, not at the next round
        if wants_party && !p.wanted_party && p.recruiting.is_none() && p.applied.is_none() {
            p.next_board = now;
        }
        p.wanted_party = wants_party;
        p.deaths.retain(|t| t.elapsed() < STRUGGLE_WINDOW);
        if solo || now < p.no_group_until {
            if p.recruiting.take().is_some() {
                s.send(find_group::remove_recruitment(me))?;
            }
            if p.applied.take().is_some() {
                s.send(find_group::withdraw(me))?;
            }
            return Ok(());
        }
        if let Some(since) = p.recruiting {
            if since.elapsed() > RECRUIT_FOR {
                info!("nobody answered the recruitment");
                s.send(find_group::remove_recruitment(me))?;
                p.recruiting = None;
                p.next_board = now + BOARD_EVERY;
                return Ok(());
            }
            if now >= p.next_applications {
                s.send(find_group::list_applications())?;
                p.next_applications = now + APPLICATIONS_EVERY;
            }
        } else if let Some((_, since)) = p.applied {
            if since.elapsed() > APPLY_FOR {
                debug!("no invite: withdrawing the application");
                s.send(find_group::withdraw(me))?;
                p.applied = None;
            }
            return Ok(());
        } else if p.deaths.len() >= STRUGGLE_DEATHS {
            // dying a lot: recruit right away
            let what = self
                .quest_task
                .as_ref()
                .and_then(|t| self.brain.as_ref().map(|b| b.name(t.quest()).to_string()));
            let message = match what {
                Some(q) => format!("Need help with {q} @{map}"),
                None => format!("Need a group @{map}"),
            };
            info!(deaths = p.deaths.len(), %message, "dying too often: recruiting");
            s.send(find_group::recruit(me, &message))?;
            p.recruiting = Some(now);
            p.next_applications = now + Duration::from_secs(10);
            return Ok(());
        }
        // solo (recruiting or not): look at the board
        let p = &mut self.group_plan;
        if now >= p.next_board {
            s.send(find_group::list_recruitments())?;
            p.next_board = now + BOARD_EVERY;
        }
        Ok(())
    }

    /// Shares our next active quest with the group (one every 2 s) while another of our bots is
    /// in it; a member joining gets them all offered again.
    fn share_quests(&mut self, s: &Session, now: Instant) -> Result<(), ClientError> {
        // what we have, and what we would take of what the others have, for the bots sharing with us
        if now >= self.group_plan.next_publish && !self.group_plan.name.is_empty() {
            if let Some(g) = &self.world.group {
                let started = |q: &&QuestEntry| q.status == aion_proto::game::sm::quest_status::START;
                let active: HashSet<u32> = self.world.quests.values().filter(started).map(|q| q.quest_id).collect();
                let mut takes = COORD.active_quests(g.members.values().filter_map(|m| m.info.name.as_deref()));
                let driven = COORD.driven_quest(g.id);
                takes.retain(|q| !active.contains(q) && self.brain.as_ref().is_some_and(|b| b.would_take(&self.world, *q, driven == Some(*q))));
                COORD.publish_quests(&self.group_plan.name, QuestView::new(active, takes));
                self.group_plan.next_publish = now + QUEST_PUBLISH_EVERY;
            }
        }
        // sharing quests is annoying to players
        if self.player_led() {
            return Ok(());
        }
        let Some(g) = self.world.group.as_ref() else {
            return Ok(());
        };
        let size = g.members.len();
        let bots = g
            .members
            .values()
            .any(|m| m.info.name.as_deref().is_some_and(|n| COORD.is_bot_name(n)));
        // the bots the server would share with now: online, on our map, in range (2026-11-27: 1 493
        // of ~2 750 shares answered "no group members to share the quest with")
        let (map, pos) = (self.world.world_id, self.world.position);
        // (with what they say they would take; one that hasn't said so yet will within seconds)
        let near: Vec<QuestView> = g
            .members
            .values()
            .filter(|m| m.online && m.info.map_id == map && m.info.position.distance(&pos) <= SHARE_RANGE)
            .filter_map(|m| m.info.name.as_deref().filter(|n| COORD.is_bot_name(n)).and_then(|n| COORD.quest_view(n)))
            .collect();
        let p = &mut self.group_plan;
        if size > p.members_seen {
            p.joined_at = Some(now);
        }
        p.members_seen = size;
        if !bots || near.is_empty() || now < p.next_share || self.behavior != Behavior::Quest {
            return Ok(());
        }
        let Some(brain) = self.brain.as_ref() else {
            return Ok(());
        };
        let data = brain.data();
        // (20 693 shares in 2.5 h on 2026-11-22: every quest, whatever its level, and all of them
        // again whenever the group grew)
        let joined_at = p.joined_at;
        let due = |id: u32| match p.shared.get(&id) {
            None => true,
            Some(at) => joined_at.is_some_and(|j| j > *at) && now.duration_since(*at) > RESHARE_AFTER,
        };
        let next = self
            .world
            .quests
            .values()
            .filter(|q| q.status == aion_proto::game::sm::quest_status::START && due(q.quest_id))
            .map(|q| q.quest_id)
            .filter(|&id| data.quests.get(id).is_some_and(|t| !t.cannot_share && near.iter().any(|v| v.takes(id))) && !data.solo(id) && brain.worth_sharing(&self.world, id))
            .min();
        if let Some(quest) = next {
            info!(quest, name = brain.name(quest), "sharing quest");
            s.send(cm::quest_share(quest))?;
            p.shared.insert(quest, now);
            p.next_share = now + Duration::from_secs(2);
        }
        Ok(())
    }

    /// Whether we leave the group now, and why (`leave_reason`); keeps the separation timer.
    fn leave_check(&mut self, now: Instant) -> Option<LeaveReason> {
        // time with nothing to do isn't time stalled: the clock starts with a goal (a follower that
        // got one after 35 idle minutes left at once, TODO 34.14)
        if !self.group_plan.has_goal {
            self.group_plan.progress.1 = now;
        }
        let g = self.world.group.as_ref()?;
        let me = self.world.me;
        // a player's group is theirs to run: we leave it only when they go offline (`LEADER_GONE`)
        if self.player_led() {
            return None;
        }
        let leader = (g.leader != me)
            .then(|| g.members.get(&g.leader))
            .flatten()
            .filter(|m| m.online)
            .map(|m| (m.info.level as i32, m.info.map_id));
        let leader_away = g.leader != me && self.member_away(g.id, g.leader);
        let p = &self.group_plan;
        let away_for = p.away_since.map(|t| now.duration_since(t));
        let apart = leader.is_some_and(|(_, map)| map != self.world.world_id)
            && away_for.is_none()
            && !leader_away;
        let separated_since = if apart {
            Some(p.separated_since.unwrap_or(now))
        } else {
            None
        };
        let st = Standing {
            leader_elsewhere: COORD.elsewhere_for(g.id, g.leader).filter(|_| g.leader != me),
            away_for,
            my_level: self.world.stats.level as i32,
            leader_level: leader.map(|(level, _)| level),
            separated_for: separated_since.map(|t| now.duration_since(t)),
            stalled_for: (self.behavior == Behavior::Quest && p.has_goal)
                .then(|| now.duration_since(p.progress.1)),
            party_run: self.party_run(),
        };
        self.group_plan.separated_since = separated_since;
        leave_reason(&st)
    }

    /// The driver waits for members that fell behind on its map; without a healer in the group also
    /// for those that died, just revived or are resting (`GroupWait`: always for a limited time).
    pub(super) fn wait_for_group(&mut self) -> bool {
        let Some(g) = self.world.group.as_ref().filter(|_| self.guide.is_none()) else {
            self.group_plan.wait.pause();
            return false;
        };
        let here = self.world.position;
        // without a healer also for the dead (they revive and walk back) and for those resting
        // (and at elite guards, healer or not)
        let healer = !self.at_guards()
            && (heals(self.class_now())
                || g.members.values().any(|m| m.online && m.info.map_id == self.world.world_id && heals(m.info.class_id as u32)));
        let waiting = self.group_plan.wait.since.is_some();
        let well = if waiting { MEMBER_WELL_HP } else { NO_HEALER_HP };
        let mut names: Vec<String> = Vec::new();
        let behind: Vec<Behind> = g
            .members
            .values()
            .filter(|m| {
                m.online
                    && m.info.map_id == self.world.world_id
                    && !COORD.away(g.id, m.info.object_id)
                    && !COORD.aside(g.id, m.info.object_id)
            })
            .filter_map(|m| {
                let left = if m.info.hp == 0 {
                    if healer {
                        return None;
                    }
                    None
                } else {
                    let d = m.info.position.distance(&here);
                    let far = d > GROUP_SPREAD;
                    let hp = m.hp_percent();
                    if !far && (healer || hp >= well) {
                        return None;
                    }
                    let to_go = if far { d } else { 0.0 };
                    Some(to_go + 100u32.saturating_sub(hp) as f32)
                };
                if !waiting {
                    names.push(BotName(m.info.name.as_deref().unwrap_or("?")).to_string());
                }
                Some((m.info.object_id, left))
            })
            .collect();
        let most = if healer { WAIT_HEALER } else { WAIT_NO_HEALER };
        let wait = self.group_plan.wait.step(&behind, most, Instant::now());
        if wait && !waiting {
            debug!(behind = ?names, healer, "waiting for the group");
        } else if waiting && !wait {
            debug!(caught_up = behind.is_empty(), "no longer waiting for the group");
        }
        wait
    }

    /// What we hold of everything our quests collect.
    fn collected_items(&self) -> u64 {
        let Some(brain) = self.brain.as_ref() else { return 0 };
        self.world
            .quests
            .keys()
            .filter_map(|q| brain.data().quests.get(*q))
            .flat_map(|t| t.collect.iter())
            .map(|(item, _)| self.world.item_count(*item))
            .sum()
    }

    /// Whether we are in any instance.
    fn in_instance(&self) -> bool {
        self.brain.as_ref().is_some_and(|b| b.data().travel.is_instance(self.world.world_id))
    }

    /// The obelisks of our race on this map (in towns and camps).
    fn obelisk_spots(&self) -> Vec<Position> {
        let Some(brain) = self.brain.as_ref() else { return Vec::new() };
        let data = brain.data();
        let race = if self.race == Race::Asmodian { QuestRace::Asmodians } else { QuestRace::Elyos };
        data.travel
            .bind_points
            .keys()
            .filter(|npc| data.quests.npc(**npc).is_none_or(|t| t.serves(race)))
            .flat_map(|npc| data.quests.spots(*npc, self.world.world_id))
            .map(|s| Position { x: s.x, y: s.y, z: s.z, heading: 0 })
            .collect()
    }

    /// We drive, and most members that can come are far away: the group meets first. Always over
    /// after `MEET_MOST`, or `WAIT_FOR_GROUP` without anyone getting nearer, and not again for a
    /// while (`coord`), so nothing hangs on it. Returns true when it took the turn.
    fn meet_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let Some(gid) = self.world.group.as_ref().map(|g| g.id) else { return Ok(false) };
        if self.behavior != Behavior::Quest || self.party_run() || self.in_instance() {
            COORD.end_meeting(gid);
            return Ok(false);
        }
        let (map, here) = (self.world.world_id, self.world.position);
        // (players in the group don't know of it; the dead come from their obelisk, and count then)
        let able: Vec<(u32, Position)> = self
            .world
            .group
            .iter()
            .flat_map(|g| g.members.values())
            .filter(|m| m.online && m.info.map_id == map && m.info.hp > 0)
            .map(|m| (m.info.object_id, m.info.position))
            .filter(|(id, _)| COORD.is_bot(gid, *id) && !COORD.away(gid, *id) && !COORD.aside(gid, *id))
            .collect();
        let meeting = match COORD.meeting(gid) {
            Some(m) if m.map != map => {
                COORD.end_meeting(gid);
                return Ok(false);
            }
            Some(m) => m,
            None => {
                let far = able.iter().filter(|(_, p)| p.distance(&here) > MEET_FAR).count();
                if !most_missing(far, able.len()) || !COORD.may_meet(gid) {
                    return Ok(false);
                }
                let people: Vec<Position> = std::iter::once(here).chain(able.iter().map(|(_, p)| *p)).collect();
                // (somewhere we get to without dying on the way: another place, or no meeting)
                let mut places = self.obelisk_spots();
                let mut found = None;
                for _ in 0..3 {
                    let Some((at, what)) = meeting_point(&people, &places) else { break };
                    if !self.walk_too_dangerous(at) {
                        found = Some((at, what));
                        break;
                    }
                    debug!(what, ?at, "the way to that meeting place is too dangerous");
                    let before = places.len();
                    places.retain(|p| p.distance(&at) > 1.0);
                    if places.len() == before {
                        break;
                    }
                }
                let Some((at, what)) = found else { return Ok(false) };
                let Some(m) = COORD.call_meeting(gid, map, at) else { return Ok(false) };
                self.group_plan.meet = GroupWait::default();
                info!(far, able = able.len(), what, ?at, distance = at.distance(&here), "the group is spread out: meeting first");
                m
            }
        };
        COORD.keep_meeting(gid);
        let to_go = meeting.at.distance(&here);
        let near = if meeting.need.is_some() { GUARDS_MEET_NEAR } else { MEET_NEAR };
        let mut behind: Vec<Behind> =
            able.iter().map(|(id, p)| (*id, Some(p.distance(&meeting.at)))).filter(|(_, d)| d.is_some_and(|d| d > near + GUARDS_MEET_ROOM * meeting.need.is_some() as u8 as f32)).collect();
        let missing = behind.len();
        // (before guards everyone who can come, and well; when that takes too long, those who make it enough)
        let ready = self.gathered();
        let met = match meeting.need {
            Some(need) => to_go <= near && ready >= need.max(able.len()),
            None => to_go <= near && !most_missing(missing, able.len()),
        };
        let too_few = meeting.need.is_some_and(|need| able.len() < need);
        if meeting.need.is_some() && behind.is_empty() && !met {
            // (here but not well yet: waited for too)
            behind.extend(able.iter().map(|(id, _)| (*id, Some(100.0 - self.member_hp(*id) as f32))));
        }
        if to_go > near {
            behind.push((self.world.me, Some(to_go)));
        }
        if met || too_few || !self.group_plan.meet.step(&behind, meeting.most(), Instant::now()) {
            info!(met, missing, able = able.len(), need = ?meeting.need, ready, "the meeting is over");
            COORD.end_meeting(gid);
            let met = met || meeting.need.is_some_and(|need| to_go <= near && ready >= need);
            if meeting.need.is_some() {
                // (not met: no walk past them, which the next look at the way says too)
                self.group_plan.guards = self.group_plan.guards.filter(|_| met).map(|g| Guards { since: Instant::now(), ..g });
                // (a wait given up before this has nothing to do with them)
                self.group_plan.wait = GroupWait::default();
            }
            return Ok(false);
        }
        if to_go > near {
            self.group_plan.to_meeting = true;
            self.move_to(s, meeting.at, FOLLOW_DIST / 2.0, Goal::Rally)?;
            if !self.on_the_way() {
                info!(at = ?meeting.at, "no way to the meeting: calling it off");
                COORD.end_meeting(gid);
            }
            return Ok(true);
        }
        if self.world.hp_percent() < 98 || self.mp_percent() < 98 {
            self.sit_down(s)?;
        }
        self.state = State::Idle { until: Instant::now() + Duration::from_secs(1) };
        Ok(true)
    }

    /// How many members are gathered here, well enough for elites.
    fn gathered(&self) -> usize {
        let Some(g) = self.world.group.as_ref() else { return 0 };
        g.members
            .values()
            .filter(|m| m.online && self.world.is_here(&m.info) && m.info.hp > 0 && m.hp_percent() >= GUARDS_HP)
            .filter(|m| m.info.position.distance(&self.world.position) <= GUARDS_GATHERED && !COORD.away(g.id, m.info.object_id))
            .count()
    }

    fn member_hp(&self, id: u32) -> u32 {
        self.world.group.as_ref().and_then(|g| g.members.get(&id)).map_or(100, |m| m.hp_percent().min(100))
    }

    /// The way to `quest` was refused for its guards (`Dares::refusal`). When we drive and the members who
    /// can come are enough for them, the group is called together before them, and goes on from there
    /// (`meet_step`): true. Else we want a bigger party.
    pub(super) fn gather_for_guards(&mut self, quest: u32) -> bool {
        let Some(r) = self.dares.refusal.filter(|_| self.dares.refused && !self.player_led()) else { return false };
        let Some(gid) = self.world.group.as_ref().map(|g| g.id) else {
            self.want_more_for(quest, r.need);
            return false;
        };
        let map = self.world.world_id;
        let bots = |aside: bool| {
            let g = self.world.group.as_ref();
            g.map_or(0, |g| {
                let can = |id: u32| COORD.is_bot(gid, id) && !COORD.away(gid, id) && (aside || !COORD.aside(gid, id));
                g.members.values().filter(|m| m.online && m.info.map_id == map && (aside || m.info.hp > 0) && can(m.info.object_id)).count()
            })
        };
        if bots(true) < r.need {
            self.want_more_for(quest, r.need);
            return false;
        }
        if self.guide.is_some() || bots(false) < r.need {
            return false;
        }
        if COORD.call_guards_meeting(gid, map, r.stage, r.need).is_none() {
            return false;
        }
        self.group_plan.meet = GroupWait::default();
        self.group_plan.guards = Some(Guards { map, spot: r.spot, since: Instant::now(), reached: false });
        info!(quest, need = r.need, at = ?r.stage, guards = ?r.spot, distance = r.stage.distance(&self.world.position), "elite guards on the way: gathering before them");
        true
    }

    /// Our party is too small for the guards before `quest`: off to the board with it, unless no party is
    /// big enough.
    fn want_more_for(&mut self, quest: u32, need: usize) {
        if need < GROUP_SIZE {
            self.group_plan.guards_quest = Some((quest, Instant::now()));
        }
    }

    /// The quest behind guards we want more members for.
    pub(super) fn guards_quest(&self) -> Option<u32> {
        self.group_plan.guards_quest.filter(|(_, t)| t.elapsed() < GUARDS_WANT).map(|(q, _)| q)
    }

    /// Leading the group past elite guards, and near them.
    fn at_guards(&self) -> bool {
        self.group_plan.guards.is_some_and(|mut g| g.step(self.world.world_id, &self.world.position, Instant::now()) == Some(true))
    }

    /// Leading the group past elite guards: nobody walks on while a member is behind, down or hurt
    /// (`wait_for_group` waits, for a limited time; after that the way is judged again with those left).
    fn guards_tick(&mut self, s: &Session, gid: u32) -> Result<(), ClientError> {
        let Some(mut g) = self.group_plan.guards else { return Ok(()) };
        // (still gathering)
        if COORD.meeting(gid).is_some() {
            return Ok(());
        }
        let near = g.step(self.world.world_id, &self.world.position, Instant::now());
        if near.is_none() || self.guide.is_some() {
            debug!(reached = g.reached, "no longer leading the group past guards");
            self.group_plan.guards = None;
            return Ok(());
        }
        self.group_plan.guards = Some(g);
        COORD.on_trip(gid, self.world.me);
        if near != Some(true) || !matches!(&self.state, State::Moving { goal: Goal::Reach { .. }, .. }) {
            return Ok(());
        }
        let here = self.world.position;
        let map = self.world.world_id;
        let behind = self.world.group.as_ref().is_some_and(|g| {
            g.members
                .values()
                .filter(|m| m.online && m.info.map_id == map && !COORD.away(gid, m.info.object_id) && !COORD.aside(gid, m.info.object_id))
                .any(|m| m.info.hp == 0 || m.hp_percent() < NO_HEALER_HP || m.info.position.distance(&here) > GROUP_SPREAD)
        });
        if !behind {
            return Ok(());
        }
        // (waited long enough: with fewer of us the way is refused again, and we gather or leave it)
        if self.group_plan.wait.gave_up.is_some_and(|t| t.elapsed() < WAIT_AGAIN) {
            info!("the group didn't keep together at the guards: looking at the way again");
            self.group_plan.guards = None;
        } else {
            debug!("at the guards, and not all of us together: stopping");
        }
        self.stop_moving(s)?;
        self.state = State::Idle { until: Instant::now() };
        Ok(())
    }

    /// On the way to where a flight for a quest of ours starts, or on that flight (not after a player,
    /// nor a siege's: quest 0). The driver keeps the wheel meanwhile (`Coordinator::on_trip`).
    fn on_flight_trip(&self) -> bool {
        matches!(
            &self.state,
            State::Moving { goal: Goal::TakeOff { quest, .. } | Goal::FlyTo { quest } | Goal::Flight { quest, .. }, .. }
                | State::TakingOff { goal: Goal::TakeOff { quest, .. } | Goal::FlyTo { quest }, .. } if *quest != 0
        )
    }

    /// Off on an errand: walking to it, or at it.
    fn on_errand(&self) -> bool {
        match &self.state {
            State::Moving { goal, .. } => matches!(
                goal,
                Goal::Sell { .. } | Goal::Broker { .. } | Goal::Warehouse { .. } | Goal::Train { .. } | Goal::Bind { .. } | Goal::SoulHeal { .. } | Goal::Siege { .. }
            ),
            State::Selling { .. } | State::Brokering { .. } | State::Storing { .. } | State::Training { .. } | State::Binding { .. } | State::SoulHealing { .. } => true,
            _ => false,
        }
    }

    /// On the walk to a take-off point after the player leading us (it can be a long one): they
    /// left the map or went far off, so where they are now instead.
    fn take_off_check(&mut self, s: &Session) -> Result<(), ClientError> {
        let Some((to, then)) = self.group_plan.take_off_for else { return Ok(()) };
        // (not a siege's walk, or a quest's)
        if !matches!(&self.state, State::Moving { goal: Goal::TakeOff { to: goal, .. }, .. } if *goal == to) {
            return Ok(());
        }
        if self.leader_at().is_some_and(|(map, at)| map == self.world.world_id && at.distance(&then) <= LEADER_MOVED) {
            return Ok(());
        }
        debug!("the leader went elsewhere: not to that take-off point");
        self.group_plan.take_off_for = None;
        self.stop_moving(s)?;
        self.state = State::Idle { until: Instant::now() };
        Ok(())
    }

    /// Where the leader of our party is, when online.
    fn leader_at(&self) -> Option<(u32, Position)> {
        let g = self.world.group.as_ref()?;
        g.members.get(&g.leader).filter(|m| m.online).map(|m| (m.info.map_id, m.info.position))
    }

    /// With a player leading us: whether a siege goes before following them (`with_leader`). Off
    /// it, free to join it again, when they are elsewhere.
    pub(super) fn siege_with_leader(&mut self) -> bool {
        if !self.player_led() {
            return false;
        }
        let with = with_leader(self.leader_at().map(|(map, _)| map), self.siege_map());
        if !with {
            self.drop_siege("the player leading us is elsewhere");
        }
        with
    }

    /// Whatever we do: tells the others when we can't come along (`Aside`), keeps a meeting we
    /// called going while we walk or fight, and watches how our way back to the group goes.
    fn chase_tick(&mut self, s: &Session, gid: u32, now: Instant) -> Result<(), ClientError> {
        if self.group_plan.chase.looked.is_some_and(|t| now.saturating_duration_since(t) < CHASE_EVERY) {
            return Ok(());
        }
        let me = self.world.me;
        let errand = self.on_errand();
        if errand {
            COORD.set_aside(gid, me, Some(Aside::Errand));
        }
        let Some(guide) = self.guide_id() else {
            if !errand && self.group_plan.away_since.is_none() {
                COORD.keep_meeting(gid);
            }
            self.group_plan.chase.reset();
            // (looked at, for `CHASE_EVERY`)
            self.group_plan.chase.looked = Some(now);
            return Ok(());
        };
        if self.player_led() || self.party_run() || self.in_instance() {
            self.group_plan.chase.reset();
            self.group_plan.chase.looked = Some(now);
            return Ok(());
        }
        let map = self.world.world_id;
        let meeting = COORD.meeting(gid).filter(|m| m.map == map);
        let to = meeting.map(|m| m.at).or_else(|| {
            let m = self.world.group.as_ref()?.members.get(&guide)?;
            (m.info.map_id == map).then_some(m.info.position)
        });
        let distance = to.map(|p| p.distance(&self.world.position));
        let (follows, rallies, rides) = match &self.state {
            State::Moving { goal: Goal::Follow, .. } => (true, false, false),
            State::Moving { goal: Goal::Rally, .. } => (false, self.group_plan.to_meeting, false),
            State::Moving { goal: Goal::Flight { quest: 0, .. }, .. } => (false, false, !errand),
            _ => (false, false, false),
        };
        let hops = matches!(&self.state, State::Moving { goal: Goal::Hop { quest: 0, .. }, .. });
        let p = &mut self.group_plan;
        if rides {
            p.chase.took_flight(now);
        }
        let gave_up = p.chase.step(distance, follows || rallies || rides || hops, now);
        p.chase.looked = Some(now);
        if gave_up {
            info!(?distance, chased_s = p.chase.chased.as_secs(), deaths = p.chase.deaths, "can't catch up with the group: own quests meanwhile");
        }
        if p.chase.own.is_some() {
            COORD.set_aside(gid, me, Some(Aside::OwnQuests));
        }
        // on the wrong way now: given up, called to a meeting, or the meeting we walk to is over
        let called = follows && meeting.is_some() && distance.is_some_and(|d| d > MEET_NEAR);
        let over = rallies && meeting.is_none();
        if (gave_up && (follows || rallies || rides || hops) || called || over) && !self.world.flying {
            self.group_plan.to_meeting = false;
            self.stop_moving(s)?;
            self.state = State::Idle { until: now };
        }
        Ok(())
    }

    /// Far enough behind the bot we follow for a flight transport to be worth taking, and not
    /// just off another one.
    pub(super) fn far_behind(&self) -> bool {
        self.guide.is_some() && !self.player_led() && self.group_plan.chase.may_fly(Instant::now())
    }

    /// Without a healer near, sits down to rest before the next fight already at `NO_HEALER_HP`
    /// (from there `wants_rest` keeps the seat until rested). Not in a player's party: we stay
    /// with the player. Returns true when it took the turn.
    fn early_rest_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let caster = self.skills.as_ref().is_some_and(|b| b.preferred_range().is_some());
        let low = self.world.hp_percent() < NO_HEALER_HP || (caster && self.mp_percent() < NO_HEALER_MP);
        let rest = low && !self.player_led() && !self.world.flying && !self.healer_near();
        if !early_rest(&mut self.group_plan.resting_since, rest, Instant::now()) {
            return Ok(false);
        }
        self.stop_moving(s)?;
        self.sit_down(s)?;
        self.state = State::Idle {
            until: Instant::now() + Duration::from_secs(2),
        };
        Ok(true)
    }

    /// Someone who heals (we included) is with us.
    fn healer_near(&self) -> bool {
        heals(self.class_now())
            || self.world.group.as_ref().is_some_and(|g| {
                g.members.values().any(|m| {
                    m.online
                        && m.info.hp > 0
                        && self.world.is_here(&m.info)
                        && heals(m.info.class_id as u32)
                        && m.info.position.distance(&self.world.position) <= GROUP_SPREAD
                })
            })
    }

    /// The way to the group is too dangerous: our own quests for a while (`Chase`).
    fn own_quests_if_refused(&mut self) {
        if self.dares.refused && !self.player_led() {
            info!("the way to the group is too dangerous: own quests meanwhile");
            self.group_plan.chase.behind = true;
            self.group_plan.chase.own = Some(Instant::now());
        }
    }

    /// Whether enough of the party is with us (`company`): members on their own errands or quests aren't.
    pub(super) fn company(&mut self) -> Company {
        let near = self.world.group.as_ref().map_or(0, |g| {
            g.members
                .values()
                .filter(|m| {
                    m.online
                        && m.info.hp > 0
                        && self.world.is_here(&m.info)
                        && m.info.position.distance(&self.world.position) <= CHASE_FAR
                        && !COORD.away(g.id, m.info.object_id)
                        && !COORD.aside(g.id, m.info.object_id)
                })
                .count()
        });
        let p = &mut self.group_plan;
        let on_own = p.chase.own.is_some() || p.stay.is_some();
        company(&mut p.company, near, on_own, Instant::now())
    }

    /// Walks to the group, its driver or its meeting. With no path there we wait and look again
    /// (`NoWay`), then do our own quests for a while, near the group or not.
    fn walk_to_group(&mut self, s: &Session, to: Position, goal: Goal) -> Result<FollowerTurn, ClientError> {
        // (a player's party has its own wait, `tell_leader`; in an instance our own quests are near)
        let waits = !self.player_led() && !self.in_instance();
        let look = if waits { self.group_plan.no_way.step(Instant::now()) } else { Look::Now };
        if look == Look::GiveUp {
            info!(?to, distance = to.distance(&self.world.position), "still no way to the group: own quests meanwhile");
            self.group_plan.chase.own = Some(Instant::now());
            self.group_plan.chase.cut_off = true;
            return Ok(FollowerTurn::LeaderOutOfReach);
        }
        if look == Look::Now {
            self.move_to(s, to, FOLLOW_DIST / 2.0, goal)?;
            self.own_quests_if_refused();
            if self.on_the_way() {
                // (waiting for our turn to search says nothing yet)
                if !self.waits_for_turn() {
                    self.group_plan.no_way = NoWay::default();
                }
                return Ok(FollowerTurn::Busy);
            }
            if !waits || self.group_plan.chase.own.is_some() {
                return Ok(FollowerTurn::LeaderOutOfReach);
            }
            self.group_plan.no_way.blocked(Instant::now());
        }
        // (a second at a time: we still help the others, and fight what attacks us)
        self.state = State::Idle { until: Instant::now() + Duration::from_secs(1) };
        Ok(FollowerTurn::Busy)
    }

    /// How many group members are close enough to a fight at `at` to help with it: on our map,
    /// alive and not about to rest, within `HELP_RANGE`, not off on a solo quest.
    pub(super) fn helpers_near(&self, at: Position) -> usize {
        self.world.group.as_ref().map_or(0, |g| {
            g.members
                .values()
                .filter(|m| {
                    m.online
                        && m.info.hp > 0
                        && m.hp_percent() >= HELPER_HP
                        && self.world.is_here(&m.info)
                        && m.info.position.distance(&at) <= HELP_RANGE
                        && !COORD.away(g.id, m.info.object_id)
                })
                .count()
        })
    }

    /// The `killed by` line, with what it takes to judge the death afterwards: the hits of our
    /// last 10 s, what had turned on us, and where the group was. (Of the 92 level 40+ deaths of
    /// 2026-12-22 the log said how far the leader was for 15.) `killer`: what hit us last, if
    /// it was lately. Before anything about the fight is cleared.
    /// `area`: the area attack (caster, skill) that landed on us just now. The server names only its
    /// first target, so for all others nothing had hit us (30 deaths of 2026-12-25).
    pub(super) fn log_death(&self, killer: Option<u32>, area: Option<(u32, u16)>) {
        let now = Instant::now();
        let killer = area.map(|(caster, _)| caster).or(killer);
        let area = area.map(|(_, skill)| {
            let name = self.travel.as_ref().and_then(|t| t.data.skills.get(skill)).map_or("?", |t| t.name.as_str());
            format!("{name}({skill})")
        });
        let here = self.world.position;
        let mut ids: Vec<u32> = self.world.targeting_me(DEATH_ATTACKERS).map(|n| n.info.object_id).collect();
        ids.extend(killer.filter(|k| !ids.contains(k)));
        let attackers: Vec<String> = ids
            .iter()
            .filter_map(|id| self.world.npcs.get(id))
            .map(|n| {
                let name = self.travel.as_ref().and_then(|t| t.data.quests.npc(n.info.template_id)).map_or("?", |t| t.name.as_str());
                let kind = if n.info.player { "a player" } else { name };
                format!("{kind}(id={} template={} level={} hp={}% {:.0}m)", n.info.object_id, n.info.template_id, n.info.level, n.hp_percent, n.position.distance(&here))
            })
            .collect();
        let mut nearest: Option<f32> = None;
        let mut members: Vec<String> = Vec::new();
        for m in self.world.group.iter().flat_map(|g| g.members.values()) {
            let name = BotName(m.info.name.as_deref().unwrap_or("?"));
            members.push(if !m.online {
                format!("{name} offline")
            } else if m.info.map_id != self.world.world_id {
                format!("{name} on map {}", m.info.map_id)
            } else if !self.world.is_here(&m.info) {
                format!("{name} in another copy of the map")
            } else {
                let d = m.info.position.distance(&here);
                if m.info.hp > 0 {
                    nearest = Some(nearest.map_or(d, |n| n.min(d)));
                }
                format!("{name} {d:.0}m hp={}%", m.hp_percent())
            });
        }
        let hits = hits_text(&self.world.damage, now);
        let (level, max_hp, mp) = (self.world.stats.level, self.world.stats.max_hp, self.mp_percent());
        let (map, at) = (self.world.world_id, (here.x as i32, here.y as i32, here.z as i32));
        let group = self.group_size();
        let (helpers, healer) = (self.helpers_near(here), self.healer_near());
        let lost = self.world.recent_damage();
        // (`killed by killer=<id>`: the run scripts look for it)
        if let Some(killer) = killer {
            debug!(killer, area, level, max_hp, mp, lost_10s = lost, hits, ?attackers, group, nearest_m = ?nearest.map(|d| d as i32), helpers, healer, ?members, map, ?at, "killed by");
        } else {
            debug!(level, max_hp, mp, lost_10s = lost, hits, ?attackers, group, nearest_m = ?nearest.map(|d| d as i32), helpers, healer, ?members, map, ?at, "died, nothing hit us lately");
        }
    }

    /// Counts a heal that landed on `target`, cast at `hp` %. When `HEAL_WASTED_CASTS` heals over
    /// `HEAL_WASTED_AFTER` haven't raised its HP by `HEAL_RISE` points, the target is left for
    /// `HEAL_SKIP` (and we say so once, with what we saw).
    fn heals_wasted(&mut self, target: u32, hp: u32, now: Instant) {
        let Some(w) = heal_watch_step(&mut self.heal_watch, target, hp, now) else {
            return;
        };
        warn!(
            target,
            name = %BotName(self.name_of(target)),
            me = target == self.world.me,
            casts = w.casts,
            start_hp = w.start_hp,
            hp,
            secs = now.duration_since(w.since).as_secs(),
            max_hp = self.world.stats.max_hp,
            "heals don't raise its HP: leaving it a while"
        );
        self.heal_skip.insert(target, now + HEAL_SKIP);
    }

    /// The name of a player of our race (ours, a member's, or one in sight).
    pub(super) fn name_of(&self, id: u32) -> &str {
        if id == self.world.me {
            return &self.group_plan.name;
        }
        let member = || self.world.group.as_ref()?.members.get(&id)?.info.name.as_deref();
        self.world.friends.get(&id).map(|f| f.name.as_str()).or_else(member).unwrap_or("?")
    }

    /// The cast is over and nobody told us otherwise (`heal_refused`, `heal_broken_off`): it landed.
    fn settle_heal(&mut self, now: Instant) {
        let Some(h) = self.group_plan.heal.last.take() else { return };
        if h.counts {
            self.heals_wasted(h.target, h.hp, now);
        }
    }

    /// The server refused our last cast: whether that was a heal or a mana song, which says nothing
    /// about the enemy we fight. One it didn't reach is left to others until something changed
    /// (`Blocked`).
    pub(super) fn heal_refused(&mut self, reason: Refusal) -> bool {
        let Some(h) = self.group_plan.heal.last.take().filter(|h| h.sent.elapsed() < h.cast + HEAL_ANSWER) else {
            return false;
        };
        COORD.release_heal(self.world.me);
        self.aid_failed(Some(reason));
        debug!(target = h.target, name = %BotName(self.name_of(h.target)), ?reason, urgent = h.urgent, "heal refused");
        self.group_plan.heal.given = None;
        if h.target == self.world.me || !matches!(reason, Refusal::Obstacle | Refusal::TooFar | Refusal::InvalidTarget) {
            return true;
        }
        match self.world.position_of(h.target).filter(|_| reason != Refusal::InvalidTarget) {
            Some(at) => {
                let b = Blocked { sight: reason == Refusal::Obstacle, from: self.world.position, at, until: Instant::now() + BLOCKED_MOST };
                self.group_plan.heal.blocked.insert(h.target, b);
            }
            None => self.skip_heals_for(h.target),
        }
        true
    }

    /// The server never answered our last cast (`SkillBook::tick`): whether that was a heal.
    pub(super) fn heal_unanswered(&mut self) -> bool {
        let Some(h) = self.group_plan.heal.last.take() else { return false };
        COORD.release_heal(self.world.me);
        self.aid_failed(None);
        self.group_plan.heal.given = None;
        if h.target != self.world.me {
            self.skip_heals_for(h.target);
        }
        true
    }

    /// Our cast was broken off (a hit, a dodge, our death): if it was a heal, it won't land.
    pub(super) fn heal_broken_off(&mut self) {
        if self.group_plan.heal.last.take().is_some() {
            self.aid_failed(None);
            self.group_plan.heal.given = None;
            COORD.release_heal(self.world.me);
        }
    }

    /// A cast for somebody that is no heal (`rescue`): what the server says to it says nothing about the enemy we fight
    /// either.
    pub(super) fn note_aid(&mut self, target: u32, cast: Duration) {
        self.group_plan.heal.given = None;
        self.group_plan.heal.last = Some(SentHeal { target, hp: 100, sent: Instant::now(), cast, urgent: false, counts: false });
    }

    /// … and it was answered.
    pub(super) fn aid_answered(&mut self) {
        self.group_plan.heal.last = None;
    }

    /// Casts something of `rescue` for `target` (ourselves for what goes out around us).
    pub(super) fn cast_aid_on(&mut self, s: &Session, choice: &Choice, target: u32) -> Result<(), ClientError> {
        let sent = SentHeal { target, hp: 100, sent: Instant::now(), cast: Duration::from_millis(choice.cast_ms as u64), urgent: false, counts: false };
        self.cast_on_friend(s, choice, sent)
    }

    fn skip_heals_for(&mut self, target: u32) {
        let until = Instant::now() + HEAL_REFUSED_SKIP;
        let entry = self.heal_skip.entry(target).or_insert(until);
        *entry = until.max(*entry);
    }

    /// Whether to heal everyone of our race, not only our group: in a siege, by a tough foe, or when
    /// one is on any of `others`.
    fn heals_everyone(&self, others: &[u32], victims: &[u32]) -> bool {
        let here = self.world.position;
        others.iter().any(|id| victims.contains(id))
            || self.siege_goes_on() == Some(self.world.world_id)
            || self.world.npcs.iter().any(|(id, n)| !n.dead && n.position.distance(&here) <= HEAL_ALL_NEAR && self.tough_foe(*id))
    }

    /// Whoever of us may need a heal: ourselves, our group, and the other players of our race where
    /// `heals_everyone`. The few that are hurt first, all the rest is looked up for them only.
    fn patients(&self) -> Vec<Patient> {
        let w = &self.world;
        let here = w.position;
        let by_player = |hit: &Option<(u32, Instant)>| {
            hit.is_some_and(|(id, at)| at.elapsed() < FIGHT_FRESH && w.npcs.get(&id).is_some_and(|n| n.info.is_enemy_player()))
        };
        let mut hurt: Vec<Patient> = Vec::new();
        if !w.dead && w.hp_percent() <= HEAL_WELL {
            hurt.push(Patient {
                id: w.me,
                me: true,
                member: true,
                hp: w.hp_percent(),
                max_hp: w.stats.max_hp,
                damage: w.recent_damage(),
                at: here,
                by_player: by_player(&w.attacked_by),
                healer: heals(self.class_now()),
                ..Default::default()
            });
        }
        let members = w.group.as_ref().map(|g| &g.members);
        for m in members.into_iter().flat_map(|m| m.values()) {
            if !m.online || m.info.hp == 0 || m.info.map_id != w.world_id || m.hp_percent() > HEAL_WELL {
                continue;
            }
            let id = m.info.object_id;
            // (in sight we know better where it is)
            let at = w.friends.get(&id).map_or(m.info.position, |f| f.position);
            let distance = at.distance(&here);
            if distance >= HEAL_REACH {
                continue;
            }
            hurt.push(Patient {
                id,
                member: true,
                hp: m.hp_percent(),
                max_hp: m.info.max_hp,
                damage: m.recent_damage(),
                distance,
                at,
                by_player: by_player(&m.attacked_by),
                healer: heals(m.info.class_id as u32),
                ..Default::default()
            });
        }
        for f in w.friends.values() {
            if f.dead || f.hp_percent > HEAL_WELL || members.is_some_and(|m| m.contains_key(&f.object_id)) {
                continue;
            }
            let distance = f.position.distance(&here);
            if distance >= HEAL_REACH_OTHERS {
                continue;
            }
            let max_hp = if f.max_hp > 0 { f.max_hp } else { assumed_max_hp(if f.level > 0 { f.level } else { self.my_level() }) };
            hurt.push(Patient {
                id: f.object_id,
                hp: f.hp_percent,
                max_hp,
                damage: f.recent_damage() * max_hp / 100,
                distance,
                at: f.position,
                by_player: by_player(&f.attacked_by),
                healer: heals(f.class_id),
                ..Default::default()
            });
        }
        if hurt.is_empty() {
            return hurt;
        }
        // whom tough foes are on
        let victims: Vec<u32> = w
            .npcs
            .iter()
            .filter(|(_, n)| !n.dead)
            .filter_map(|(id, _)| self.foe_target(*id).filter(|t| hurt.iter().any(|p| p.id == *t)).filter(|_| self.tough_foe(*id)))
            .collect();
        let others: Vec<u32> = hurt.iter().filter(|p| !p.member).map(|p| p.id).collect();
        if !others.is_empty() && !self.heals_everyone(&others, &victims) {
            hurt.retain(|p| p.member);
        }
        let puller = self.puller();
        // (melee bots wait outside its areas until they have HP for two)
        let wanted = self.area_foe().map(|f| ((super::stance::hp_needed(f.share).0 * 100.0).round() as u32).max(HEAL_BELOW));
        for p in &mut hurt {
            p.heal_below = wanted.filter(|_| self.world.friends.get(&p.id).is_some_and(|f| super::stance::waits_outside(f.class_id)));
            p.foe = victims.contains(&p.id);
            p.tank = puller.is_some_and(|t| t == p.id && members.is_some_and(|m| !m.is_empty())) || ((p.damage > 0 || p.foe) && self.is_tank(p.id));
            p.area = self.area_hits_soon(p.id);
        }
        hurt
    }

    /// The others of our group that are alive and with us: object id, class, how far away.
    pub(super) fn members_here(&self) -> impl Iterator<Item = (u32, u32, f32)> + '_ {
        let w = &self.world;
        let members = w.group.iter().flat_map(|g| g.members.values());
        members.filter(move |m| m.info.object_id != w.me && m.online && m.info.hp > 0 && w.is_here(&m.info)).map(move |m| {
            let id = m.info.object_id;
            // (in sight we know better where it is)
            let at = w.friends.get(&id).map_or(m.info.position, |f| f.position);
            (id, m.info.class_id as u32, at.distance(&w.position))
        })
    }

    /// Whom our group Words reach (`Context::party`).
    pub(super) fn party_near(&self) -> PartyNear {
        party_within_words(self.members_here().map(|(_, class, d)| (class, d)))
    }

    /// Whether `target`, or whatever hit us lately when we have none, is a tough one (`Context::tough`): an
    /// elite or boss, one far above our level, or a player.
    pub(super) fn tough_fight(&self, target: Option<u32>) -> bool {
        let hitter = || self.world.attacked_by.filter(|(_, at)| at.elapsed() < FIGHT_FRESH).map(|(id, _)| id);
        let Some(id) = target.or_else(hitter) else { return false };
        self.tough_foe(id) || self.world.npcs.get(&id).is_some_and(|n| n.info.is_enemy_player() || n.info.level >= self.my_level().saturating_add(FAR_ABOVE))
    }

    /// Whether our buffs and attacks leave mana for heals (`Context::keep_for_heals`): a Chanter with
    /// members near. (Clerics and Bards stop attacking tough monsters when low, `healer_stance`.)
    pub(super) fn keeps_mp_for_heals(&self) -> bool {
        self.class_now() == CHANTER && self.members_here().any(|(_, _, d)| d <= HEAL_REACH)
    }

    /// Whether a Chanter casts Rage Spell now (`Context::rage`).
    pub(super) fn wants_rage(&self) -> bool {
        self.group_plan.duty.duty == Some(Duty::Damage) && self.mp_percent() >= RAGE_FROM_MP
    }

    /// Every step: what a Chanter is there for, and Rage Spell off when that is healing.
    pub(super) fn rage_step(&mut self, s: &Session) -> Result<(), ClientError> {
        if self.class_now() != CHANTER || self.world.dead {
            return Ok(());
        }
        let now = Instant::now();
        let members = self.members_here().filter(|(_, _, d)| *d <= HEAL_REACH).count();
        let clerics = self.clerics_here();
        if self.group_plan.duty.see(duty(members > 0, &clerics, &self.world.position), now) {
            info!(duty = ?self.group_plan.duty.duty, members, clerics = clerics.len(), "Chanter: what we are there for");
        }
        if self.group_plan.duty.duty != Some(Duty::Healing) || self.group_plan.duty.off_sent.is_some_and(|t| now.duration_since(t) < RAGE_OFF_AGAIN) {
            return Ok(());
        }
        let Some(data) = self.travel.as_ref().map(|t| &t.data) else { return Ok(()) };
        let rage = self.world.effects.iter().map(|e| e.skill).find(|id| data.skills.get(*id).is_some_and(is_rage_spell));
        if let Some(skill) = rage {
            info!(skill, "taking Rage Spell off: we heal the group");
            s.send(cm::remove_effect(skill))?;
            self.group_plan.duty.off_sent = Some(now);
        }
        Ok(())
    }

    /// Before running from `from` (standing still): a skill that slows it (Binding Word), else a shield for
    /// us when it hits us (Protective Ward). Chanters only. One a call; true when one went out.
    pub(super) fn shake_off(&mut self, s: &Session, from: u32) -> Result<bool, ClientError> {
        if self.class_now() != CHANTER {
            return Ok(false);
        }
        let Some(at) = self.world.npcs.get(&from).filter(|n| !n.dead).map(|n| n.position_now()) else { return Ok(false) };
        let distance = at.distance(&self.world.position);
        let on_me: Vec<u16> = self.world.effects.iter().map(|e| e.skill).collect();
        let hit = self.world.attacked_by.is_some_and(|(_, t)| t.elapsed() < HURT_FRESH);
        let (mp, abnormals, reach) = (self.world.stats.mp, self.world.abnormals, self.attack_range());
        let Some(book) = self.skills.as_ref() else { return Ok(false) };
        let snare = book.snare_choice(distance, reach, mp, abnormals, &self.world.inventory);
        let ward = || book.ward_choice(mp, abnormals, &on_me, &self.world.inventory).filter(|_| hit);
        let Some(choice) = snare.or_else(ward) else { return Ok(false) };
        let target = if choice.target == SkillTarget::Me { self.world.me } else { from };
        debug!(skill = choice.skill_id, name = choice.name, chaser = from, distance, mp, "shaking off a chaser");
        self.stand_up(s)?;
        if target == from {
            self.face(s, &at)?;
            // (the server casts at the selected target)
            if self.world.target != Some(from) {
                s.send(cm::target_select(from, false))?;
                self.world.target = Some(from);
            }
        }
        s.send(cm::cast_spell(choice.skill_id, choice.level, target, choice.hit_time_ms))?;
        if let Some(book) = self.skills.as_mut() {
            book.on_sent(&choice);
        }
        crate::stats::Stats::inc(&self.stats.casts);
        Ok(true)
    }

    /// The Clerics of our group that are alive and with us.
    fn clerics_here(&self) -> Vec<Cleric> {
        let w = &self.world;
        let clerics = self.members_here().filter(|(_, class, _)| *class == CLERIC);
        clerics
            .filter_map(|(id, ..)| {
                let m = &w.group.as_ref()?.members.get(&id)?.info;
                let f = w.friends.get(&id);
                (!f.is_some_and(|f| f.dead)).then(|| Cleric {
                    at: f.map_or(m.position, |f| f.position),
                    mp_percent: (m.max_mp > 0).then(|| m.mp * 100 / m.max_mp),
                    resting: f.is_some_and(|f| f.resting),
                })
            })
            .collect()
    }

    /// What a heal gives a target with `max_hp`, now and over time.
    fn heal_amount(&self, skill: u16, max_hp: u32) -> u32 {
        let Some(t) = self.skills.as_ref().and_then(|b| b.known().find(|t| t.id == skill)) else { return 0 };
        let slowly = t.heal_over_time.as_ref().map_or(0, |h| h.amount * (h.for_ms / h.every_ms.max(1)));
        t.heal_now + t.heal_percent * max_hp / 100 + slowly
    }

    /// Heals whoever needs it most (`heal_order`), ourselves included, in a group or not; with nobody
    /// to heal a mana song, or a rest in a long fight. Returns true if it took the turn.
    pub(super) fn try_heal_group(&mut self, s: &Session) -> Result<bool, ClientError> {
        let now = Instant::now();
        if !self.skills.as_ref().is_some_and(|b| !b.busy() && b.has_friend_heal()) {
            return Ok(false);
        }
        self.settle_heal(now);
        // heals that don't raise a target's HP (a chanter healed itself 2 646 times at 52-74 %
        // in 2 h, 2026-11-22), or that were refused: leave that target a while
        self.heal_skip.retain(|_, until| now < *until);
        let (here, world) = (self.world.position, &self.world);
        self.group_plan.heal.blocked.retain(|id, b| !b.over(&here, world.position_of(*id).as_ref(), now));
        let mut turns = heal_order(self.patients());
        let urgent = turns.iter().any(|p| p.dying());
        let me_dying = turns.iter().any(|p| p.me && p.dying());
        turns.retain(|p| !self.heal_skip.contains_key(&p.id));
        // (a Chanter fights beside a Cleric that can heal, and helps out when it gets close)
        if self.class_now() == CHANTER && turns.iter().any(|p| !p.me) {
            let clerics = self.clerics_here();
            turns.retain(|p| !left_to_cleric(&clerics, p));
        }
        let range = self.heal_range();
        let walking = self.still_after(s, &turns, range)?;
        // (sitting in a fight: up only for someone about to die)
        let resting = self.group_plan.heal.resting.is_some();
        let blocked = &self.group_plan.heal.blocked;
        let open: Vec<Patient> = turns.iter().filter(|p| !blocked.contains_key(&p.id) && (!resting || p.dying())).cloned().collect();
        let looks = !walking && !me_dying && self.group_plan.heal.looked.is_none_or(|t| now.duration_since(t) >= LOOK_EVERY);
        if looks {
            self.group_plan.heal.looked = Some(now);
            // (before the heals: in a long fight there is always someone to heal)
            if !resting && !open.iter().any(|p| p.dying() && p.distance <= range) && self.better_place(s, range, now)? {
                return Ok(true);
            }
        }
        // (a disease, silence or sleep off somebody, or a body raised, before the next heal: there is always someone
        // to heal in a long fight)
        let dying = turns.iter().any(|p| p.dying() && !self.is_diseased(p.id));
        if !dying && !resting && self.aid_before_heals(s)? {
            self.end_fight_rest(now);
            return Ok(true);
        }
        // the most needy one our heals reach and nobody else is healing: one out of range (heals
        // reach 25 m, members count to 40 m) doesn't stop every heal, ours included (TODO 34.8)
        let Some((p, choice, amount)) = self.next_heal(&open) else {
            if walking {
                return Ok(false);
            }
            if looks && self.go_after(s, &turns, range)? {
                self.end_fight_rest(now);
                return Ok(true);
            }
            if urgent {
                self.end_fight_rest(now);
                return Ok(false);
            }
            return Ok(self.mana_song(s, now)? || self.fight_rest_step(s, now)?);
        };
        self.end_fight_rest(now);
        // (not a member who is being hit: 2026-11-27 Chanter 549 left its Assassin under 9081 for
        // that, and the Assassin died; nor ourselves while something attacks us)
        let attacked = self.world.attacked_by.is_some_and(|(_, at)| at.elapsed() < FIGHT_FRESH);
        let sent = SentHeal {
            target: p.id,
            hp: p.hp,
            sent: now,
            cast: Duration::from_millis(choice.cast_ms as u64),
            urgent: p.dying(),
            counts: heal_guard_applies(p.me, attacked, p.damage),
        };
        debug!(
            skill = choice.skill_id,
            name = choice.name,
            target = p.id,
            who = %BotName(self.name_of(p.id)),
            hp = p.hp,
            damage = p.damage,
            mp = self.mp_percent(),
            distance = p.distance,
            amount,
            urgent = sent.urgent,
            in_group = p.member,
            "group heal"
        );
        self.cast_on_friend(s, &choice, sent)?;
        Ok(true)
    }

    /// The first of `turns` we have a heal for that `COORD` lets us cast, with what it gives.
    fn next_heal(&self, turns: &[Patient]) -> Option<(Patient, Choice, u32)> {
        let book = self.skills.as_ref()?;
        let hurt = |hp: u32, d: f32| hp > 0 && hp < HEAL_BELOW && d <= PARTY_HEAL_RANGE;
        let team_hurt = hurt(self.world.hp_percent(), 0.0) as usize
            + self.world.group.as_ref().map_or(0, |g| {
                g.members.values().filter(|m| m.online && m.info.map_id == self.world.world_id && hurt(m.hp_percent(), m.info.position.distance(&self.world.position))).count()
            });
        // (and how many are low enough for what is kept for that, `SkillBook::party_rescue`)
        let low = |hp: u32, d: f32| hp > 0 && hp < RESCUE_BELOW && d <= PARTY_HEAL_RANGE;
        let team_low = low(self.world.hp_percent(), 0.0) as usize + self.members_here().filter(|(id, _, d)| low(self.hp_of(*id), *d)).count();
        let we_lack = self.world.stats.max_hp.saturating_sub(self.world.stats.hp);
        let now = Instant::now();
        let chanter = self.class_now() == CHANTER;
        let alone = self.party_near().members == 0;
        let hit = self.world.attacked_by.is_some_and(|(_, at)| at.elapsed() < FIGHT_FRESH);
        turns.iter().find_map(|p| {
            let friend = self.world.friends.get(&p.id);
            // (no heal works on it now)
            if (if p.me { self.world.abnormals as u32 } else { friend.map_or(0, |f| f.abnormals) }) & DISEASE != 0 {
                return None;
            }
            let on = if p.me { Some(&self.world.effects) } else { friend.map(|f| &f.effects) };
            let mut effects: Vec<u16> = on.into_iter().flatten().map(|e| e.skill).collect();
            // a Chanter's direct heals wait for what the heals over time still give
            let coming = if chanter {
                let mut running: Vec<(u16, Duration)> = on.into_iter().flatten().map(|e| (e.skill, e.left(now).unwrap_or_default())).collect();
                let given = self.group_plan.heal.given.filter(|(id, skill, at)| *id == p.id && now.duration_since(*at) < HEAL_SHOWS && !effects.contains(skill));
                if let Some((_, skill, _)) = given {
                    effects.push(skill);
                    running.push((skill, Duration::MAX));
                }
                book.still_heals(&running)
            } else {
                0
            };
            let wound = Wound {
                distance: p.distance,
                hp: p.max_hp * p.hp / 100,
                max_hp: p.max_hp,
                me: p.me,
                same_team: p.member,
                urgent: p.dying(),
                lands_within: p.next_hit(),
                effects: &effects,
                team_hurt,
                alone,
                coming,
                losing: p.damage,
            };
            let (mp, bag) = (self.world.stats.mp, &self.world.inventory);
            let counted = |c: Choice| {
                let gives = self.heal_amount(c.skill_id, p.max_hp);
                (c, gives)
            };
            let charged = || book.choose_charged_heal(mp, &wound, hit, bag);
            let plain = || book.choose_heal(mp, &wound, bag).map(counted);
            // (a charged heal gives more for its mana, but takes seconds)
            let (choice, amount) = book
                .party_rescue(mp, self.world.dp, team_low, &wound, bag)
                .or_else(|| book.heal_for_two(mp, we_lack, &wound, bag))
                .map(counted)
                .or_else(|| if wound.urgent { plain().or_else(charged) } else { charged().or_else(plain) })?;
            let area = if p.area.is_some() { AREA_COSTS } else { 0 };
            let ask = HealAsk {
                healer: self.world.me,
                target: p.id,
                amount,
                missing: p.max_hp * (100 - p.hp.min(100) + area) / 100,
                hp: p.hp,
                tank: p.tank,
                urgent: p.dying(),
                cast: Duration::from_millis(choice.cast_ms as u64),
            };
            COORD.claim_heal(&ask).then(|| (p.clone(), choice, amount))
        })
    }

    /// How far our heals reach.
    fn heal_range(&self) -> f32 {
        let heals = self.skills.iter().flat_map(|b| b.known()).filter(|t| t.is_friend_heal());
        heals.map(|t| t.range.unwrap_or(HEAL_RANGE)).reduce(f32::max).unwrap_or(HEAL_RANGE)
    }

    /// The members of our group on this map, alive and near `at`.
    fn team_near(&self, at: &Position) -> Vec<Mate> {
        let w = &self.world;
        let members = w.group.iter().flat_map(|g| g.members.values());
        members
            .filter(|m| m.online && m.info.hp > 0 && m.info.map_id == w.world_id)
            .map(|m| {
                let id = m.info.object_id;
                let hidden = self.group_plan.heal.blocked.get(&id).filter(|b| b.sight).map(|b| b.from);
                Mate { at: w.friends.get(&id).map_or(m.info.position, |f| f.position), hidden }
            })
            .filter(|m| m.at.distance(at) <= TEAM_NEAR)
            .collect()
    }

    /// Whether an enemy's area attack is coming down at `p` or close to it, however it is shaped.
    fn area_coming_at(&self, p: &Position) -> bool {
        let Some(t) = self.travel.as_ref() else { return false };
        self.world.enemy_casts_now().any(|c| {
            let skill = t.data.skills.get(c.skill_id).filter(|k| matches!(k.target_relation.as_str(), "ENEMY" | "ALL"));
            let Some(shape) = skill.and_then(|k| k.shape) else { return false };
            let around = [Some(c.caster), c.target];
            around.into_iter().flatten().filter_map(|id| self.world.position_of(id)).any(|at| at.distance(p) <= shape.radius.max(shape.dist) + AREA_MARGIN)
        })
    }

    /// Whether going to `p` brings us near an aggressive monster that has no fight yet.
    pub(super) fn wakes_monsters(&self, p: &Position) -> bool {
        self.world.npcs.values().any(|n| {
            let near = || self.reach_of(n) + 1.0;
            n.info.creature_type == 8
                && !n.dead
                && n.position.distance(p) <= near()
                && n.position.distance(&self.world.position) > near()
                && self.foe_target(n.info.object_id).is_none()
        })
    }

    /// In a tough fight: to the spot at our distance from the foe with the most of our group in
    /// healing range, when it is clearly better than here. (No line of sight in the navmesh: whoever
    /// we were refused from here counts as out of sight.) True when we set out.
    fn better_place(&mut self, s: &Session, range: f32, now: Instant) -> Result<bool, ClientError> {
        let State::Attacking { target, .. } = self.state else { return Ok(false) };
        if self.world.flying || self.group_plan.heal.moved.is_some_and(|t| now.duration_since(t) < PLACE_EVERY) || self.area_hits_soon(self.world.me).is_some() {
            return Ok(false);
        }
        let Some((stance, _)) = self.healer_stance_at(target) else { return Ok(false) };
        let Some(foe) = self.world.npcs.get(&target).filter(|n| !n.dead).map(|n| n.position) else { return Ok(false) };
        let me = self.world.position;
        let team = self.team_near(&foe);
        let here = in_healing_range(&team, &me, range);
        if here == team.len() {
            return Ok(false);
        }
        let Some(nav) = self.nav_map() else { return Ok(false) };
        let others: Vec<Position> = self.world.friends.values().filter(|f| !f.dead).map(|f| f.position).collect();
        let mut spots: Vec<(usize, f32, Position)> = ring(foe, me, stance)
            .filter_map(|p| {
                let z = nav.ground_z(p.x, p.y, p.z).filter(|z| (z - foe.z).abs() < 6.0)?;
                let p = Position { z, ..p };
                let there = in_healing_range(&team, &p, range);
                let fits = clearly_better(here, there) && !others.iter().any(|o| o.distance(&p) < PLACE_APART) && !self.wakes_monsters(&p);
                fits.then(|| (there, p.distance(&me), p))
            })
            .collect();
        spots.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.total_cmp(&b.1)));
        for (there, straight, spot) in spots.into_iter().take(PLACES_CHECKED) {
            let to = [spot.x, spot.y, spot.z];
            let Some(way) = nav.find_path([me.x, me.y, me.z], to) else { continue };
            // (a long way round to the foe: a wall between, as in `spread_spot`)
            let Some(back) = nav.find_path(to, [foe.x, foe.y, foe.z]) else { continue };
            let long = super::path_len([me.x, me.y, me.z], &way) > (straight * 1.6).min(HEAL_WALK_MOST) || super::path_len(to, &back) > stance * 1.2 + 2.0;
            if long || along(&me, &way).iter().any(|(p, _)| self.area_coming_at(p)) || self.route_blocked(me, &way) {
                continue;
            }
            debug!(target, here, there, team = team.len(), walk = straight, "a better place to heal from");
            self.group_plan.heal.moved = Some(now);
            self.move_to(s, spot, 0.5, Goal::Attack(target))?;
            if self.on_the_way() {
                return Ok(true);
            }
            // (`move_to` gives a target up that it finds no way to)
            self.blacklist.remove(&target);
            return Ok(false);
        }
        Ok(false)
    }

    /// Whether we are walking to someone out of reach (`go_after`) and go on: no longer once anyone
    /// in reach needs a heal, or that one doesn't.
    fn still_after(&mut self, s: &Session, turns: &[Patient], range: f32) -> Result<bool, ClientError> {
        let Some((id, spot)) = self.group_plan.heal.after else { return Ok(false) };
        let on = matches!(&self.state, State::Moving { mover, goal: Goal::Rally } if mover.destination().distance(&spot) < 1.5);
        let blocked = &self.group_plan.heal.blocked;
        if on && turns.iter().any(|p| p.id == id) && !needed_here(turns, range, |id| blocked.contains_key(&id)) {
            return Ok(true);
        }
        self.group_plan.heal.after = None;
        if on {
            self.stop_moving(s)?;
            self.state = State::Idle { until: Instant::now() };
        }
        Ok(false)
    }

    /// Nobody in reach needs a heal: towards the first who does out of reach or sight, only as far
    /// as most of our group stays in healing range. Outside a group only to someone about to die
    /// whom a heal of ours didn't reach. True when we set out.
    fn go_after(&mut self, s: &Session, turns: &[Patient], range: f32) -> Result<bool, ClientError> {
        let free = match &self.state {
            State::Idle { .. } | State::Attacking { .. } => true,
            State::Moving { goal, .. } => matches!(goal, Goal::Attack(_) | Goal::Rally | Goal::Follow | Goal::Wander),
            _ => false,
        };
        if !free || self.world.flying || self.area_hits_soon(self.world.me).is_some() {
            return Ok(false);
        }
        let plan = &self.group_plan.heal;
        let any_hurt = self.world.group.is_some() && plan.resting.is_none();
        let blocked = |id: u32| plan.blocked.contains_key(&id);
        if needed_here(turns, range, blocked) {
            return Ok(false);
        }
        let wanted = |p: &&Patient| if any_hurt { p.dying() || p.in_a_fight() } else { p.dying() && (blocked(p.id) || self.world.group.is_some()) };
        let Some(p) = turns.iter().find(wanted) else { return Ok(false) };
        // (out of sight: nearer, and far enough from here to try again)
        let sight = plan.blocked.get(&p.id).is_some_and(|b| b.sight);
        let (stop, least) = if sight { (p.distance * 0.5, BLOCKED_MOVED + 0.5) } else { (HEAL_STEP_TO.min(p.distance * 0.8), BLOCKED_NEARER) };
        let me = self.world.position;
        let Some(nav) = self.nav_map() else { return Ok(false) };
        let Some(way) = nav.find_path([me.x, me.y, me.z], [p.at.x, p.at.y, p.at.z]) else { return Ok(false) };
        let points = along(&me, &way);
        let Some(end) = points.iter().position(|(at, walked)| *walked >= least && at.distance(&p.at) <= stop) else { return Ok(false) };
        let (spot, walk) = points[end];
        let team = self.team_near(&me);
        if walk > HEAL_WALK_MOST
            || !keeps_most(in_healing_range(&team, &spot, range), team.len())
            || points[..=end].iter().any(|(at, _)| self.area_coming_at(at))
            || self.wakes_monsters(&spot)
            || self.route_blocked(me, &way)
        {
            return Ok(false);
        }
        debug!(target = p.id, name = %BotName(self.name_of(p.id)), distance = p.distance, walk, sight, "nobody in reach needs a heal: closer to one out of reach");
        self.group_plan.to_meeting = false;
        self.move_to(s, spot, 0.5, Goal::Rally)?;
        if self.on_the_way() {
            self.group_plan.heal.after = Some((p.id, spot));
            return Ok(true);
        }
        Ok(false)
    }

    /// A Bard's mana song: for itself, else for the healer of the group (its members' mana is all
    /// we know) with the least.
    fn mana_song(&mut self, s: &Session, now: Instant) -> Result<bool, ClientError> {
        if !matches!(self.class_now(), 15 | 16) || self.resting_for_ourselves() {
            return Ok(false);
        }
        let w = &self.world;
        let mine = self.mp_percent();
        let (target, mp, hp, distance) = if mine < SONG_BELOW_MP {
            (w.me, mine, w.hp_percent(), 0.0)
        } else {
            let low = w
                .group
                .iter()
                .flat_map(|g| g.members.values())
                .filter(|m| m.online && m.info.hp > 0 && m.info.map_id == w.world_id && m.info.max_mp > 0 && heals(m.info.class_id as u32))
                .filter(|m| !self.heal_skip.contains_key(&m.info.object_id) && !self.group_plan.heal.blocked.contains_key(&m.info.object_id))
                .map(|m| (m.info.object_id, m.info.mp * 100 / m.info.max_mp, m.hp_percent(), m.info.position.distance(&w.position)))
                .filter(|(_, mp, _, d)| *mp < SONG_BELOW_MP && *d <= HEAL_REACH_OTHERS)
                .min_by_key(|(_, mp, ..)| *mp);
            let Some(low) = low else { return Ok(false) };
            low
        };
        let Some(choice) = self.skills.as_ref().and_then(|b| b.choose_mana_song(distance, target == w.me)) else {
            return Ok(false);
        };
        debug!(skill = choice.skill_id, name = choice.name, target, who = %BotName(self.name_of(target)), its_mp = mp, mp = mine, distance, "mana song");
        let sent = SentHeal { target, hp, sent: now, cast: Duration::from_millis(choice.cast_ms as u64), urgent: false, counts: false };
        self.cast_on_friend(s, &choice, sent)?;
        Ok(true)
    }

    /// Casts a heal or mana song.
    fn cast_on_friend(&mut self, s: &Session, choice: &Choice, sent: SentHeal) -> Result<(), ClientError> {
        // (what we did for somebody before this was answered)
        self.aid_landed();
        if choice.cast_ms > 0 {
            // moving cancels a cast
            self.stop_moving(s)?;
            if self.on_the_way() {
                self.state = State::Idle {
                    until: Instant::now() + Duration::from_millis(choice.cast_ms as u64 + 300),
                };
            }
        }
        let target_id = if choice.target == SkillTarget::Me { self.world.me } else { sent.target };
        // the server casts at our selected target, not the id in CM_CASTSPELL (`useSkill` uses
        // `player.getTarget()`; TARGETORME falls back to us on an enemy): select the member first,
        // and the enemy again after the heal
        let enemy = match self.state {
            State::Attacking { target, .. } => Some(target),
            _ => self
                .world
                .target
                .filter(|t| self.world.npcs.contains_key(t)),
        };
        if self.world.target != Some(target_id) {
            s.send(cm::target_select(target_id, false))?;
            self.world.target = Some(target_id);
        }
        self.retarget = enemy.filter(|e| *e != target_id);
        self.stand_up(s)?;
        s.send(cm::cast_spell(
            choice.skill_id,
            choice.level,
            target_id,
            choice.hit_time_ms,
        ))?;
        if let Some(book) = self.skills.as_mut() {
            book.on_sent(choice);
        }
        self.charge_sent(choice, None);
        self.group_plan.heal.given = Some((sent.target, choice.skill_id, sent.sent + sent.cast));
        self.group_plan.heal.last = Some(sent);
        crate::stats::Stats::inc(&self.stats.casts);
        Ok(())
    }

    /// Sits down for mana in the middle of a fight with a tough foe that isn't on us, when enough
    /// other healers stay up (`Coordinator::rest_healer`). Only with nobody about to die.
    fn fight_rest_step(&mut self, s: &Session, now: Instant) -> Result<bool, ClientError> {
        let plan = &self.group_plan.heal;
        let wants = fight_rest(plan.resting, plan.rested, self.mp_percent(), now) && heals(self.class_now()) && !self.world.flying;
        let me = self.world.me;
        let quiet = wants
            && matches!(self.state, State::Attacking { target, .. } if self.tough_foe(target) && self.foe_target(target) != Some(me))
            && !self.world.attacked_by.is_some_and(|(_, at)| at.elapsed() < FIGHT_FRESH)
            && !self.world.damaged_within(FIGHT_FRESH)
            && self.area_hits_soon(me).is_none();
        let here = self.world.position;
        let healers = || -> Vec<u32> {
            self.world.friends.values().filter(|f| !f.dead && heals(f.class_id) && f.position.distance(&here) <= HEAL_ALL_NEAR).map(|f| f.object_id).collect()
        };
        if !quiet || !COORD.rest_healer(me, &healers()) {
            self.end_fight_rest(now);
            return Ok(false);
        }
        self.sit_down(s)?;
        if self.group_plan.heal.resting.is_none() {
            debug!(mp = self.mp_percent(), "a healer's turn to rest");
            self.group_plan.heal.resting = Some(now);
        }
        // (the target isn't given up for this)
        if let State::Attacking { since, .. } = &mut self.state {
            *since = now;
        }
        Ok(true)
    }

    /// Back to work (`stand_up` comes with the next cast or attack).
    fn end_fight_rest(&mut self, now: Instant) {
        if self.group_plan.heal.resting.take().is_some() {
            self.group_plan.heal.rested = Some(now);
            COORD.healer_up(self.world.me);
        }
    }

    /// An NPC a member fights or is hit by (the leader's target first), alive and in reach.
    pub(super) fn group_enemy(&self) -> Option<(u32, Position)> {
        self.group_enemy_but(&[])
    }

    /// `group_enemy`, none of `skip`.
    pub(super) fn group_enemy_but(&self, skip: &[u32]) -> Option<(u32, Position)> {
        let g = self.world.group.as_ref()?;
        let fresh = |t: &Option<(u32, Instant)>| {
            t.filter(|(_, at)| at.elapsed() < FIGHT_FRESH)
                .map(|(id, _)| id)
        };
        // a member still losing HP is still in its fight, though it hasn't swung lately (feared,
        // buffing; 2026-11-27 the leading Chanter walked on while its Assassin died to its pull)
        let now = Instant::now();
        let fresh_for = |m: &aion_client::world::Member, t: &Option<(u32, Instant)>| {
            let hurt = m.damage.iter().map(|(at, _)| *at).max();
            t.filter(|(_, at)| member_still_fighting(*at, hurt, now)).map(|(id, _)| id)
        };
        let mut candidates: Vec<u32> = Vec::new();
        // the puller's target first: the party kills a pack in its tank's order
        if let Some(puller) = self.puller().and_then(|p| g.members.get(&p)) {
            candidates.extend(fresh(&puller.target));
        }
        if let Some(guide) = self
            .guide_id()
            .or(Some(g.leader))
            .and_then(|d| g.members.get(&d))
        {
            candidates.extend(fresh(&guide.target));
        }
        candidates.extend(g.members.values().filter_map(|m| fresh_for(m, &m.attacked_by)));
        candidates.extend(g.members.values().filter_map(|m| fresh_for(m, &m.target)));
        candidates.extend(fresh(&self.world.attacked_by));
        candidates.into_iter().filter(|id| !skip.contains(id)).find_map(|id| {
            let n = self.world.npcs.get(&id)?;
            // (a player of the other race who attacks one of us, or whom one of us attacks, is
            // fought by all of us, unless `--pvp off`)
            (super::pvp::group_may_fight(&n.info, self.pvp.enabled)
                && !self.pvp_given_up(id)
                && !n.dead
                && n.hp_percent > 0
                && !self.blacklisted(id)
                && n.position.distance(&self.world.position) < 40.0)
                .then_some((id, n.position))
        })
    }

    /// A member's turn: fight with the group, else stay with the leader (travelling to its map
    /// if it is elsewhere).
    pub(super) fn follower_step(&mut self, s: &Session) -> Result<FollowerTurn, ClientError> {
        self.group_plan.leader_lock = None;
        if let Some((id, pos)) = self.group_enemy() {
            debug!(target = id, "assisting the group");
            self.engage(s, id, pos)?;
            return Ok(FollowerTurn::Busy);
        }
        let guide = self.guide_id();
        let Some(leader) = guide
            .and_then(|d| self.world.group.as_ref()?.members.get(&d))
            .filter(|m| m.online)
            .map(|m| m.info.clone())
        else {
            return Ok(FollowerTurn::LeaderOutOfReach);
        };
        // a player leads: wherever they are, group instances included, we go (the server puts us
        // into their instance and says so if we may not enter)
        let player = self.player_led();
        if player {
            self.leader_moved(leader.map_id);
        }
        // fallen too far behind: our own quests for a while (`Chase`)
        if !player && self.group_plan.chase.own.is_some() {
            return Ok(FollowerTurn::LeaderOutOfReach);
        }
        let travel = self.brain.as_ref().map(|b| &b.data().travel);
        // (an instance for an alliance takes no group either)
        let leader_solo = travel
            .is_some_and(|t| t.solo_instance(leader.map_id) || t.alliance_instance(leader.map_id));
        let in_instance = travel.is_some_and(|t| t.is_instance(self.world.world_id));
        match follow_action(self.world.world_id, leader.map_id, leader_solo, in_instance) {
            Follow::Walk | Follow::Travel => {}
            Follow::Wait => return Ok(FollowerTurn::LeaderOutOfReach),
            Follow::LeaveInstance => {
                // through its exit portal, when the data has one
                if let Some(brain) = self.brain.take() {
                    let way = if player {
                        brain.route_following(&self.world, &[leader.map_id])
                    } else {
                        brain.route(&self.world, &[leader.map_id])
                    };
                    let r = match way.or_else(|| brain.exit_of(self.world.world_id)) {
                        Some((npc, hop)) => {
                            debug!(
                                map = self.world.world_id,
                                leader_map = leader.map_id,
                                npc,
                                "following the leader out of the instance"
                            );
                            self.go(
                                s,
                                &brain,
                                0,
                                npc,
                                Location::Travel { npc, hop },
                                |object_id| {
                                    (
                                        Goal::Hop {
                                            object_id,
                                            hop,
                                            quest: 0,
                                        },
                                        1.5,
                                    )
                                },
                            )
                        }
                        None => Ok(false),
                    };
                    self.brain = Some(brain);
                    if r? {
                        return Ok(FollowerTurn::Busy);
                    }
                }
                let now = Instant::now();
                if self
                    .group_plan
                    .left_instance_at
                    .is_none_or(|t| now.duration_since(t) > LEAVE_INSTANCE_AGAIN)
                {
                    info!(
                        map = self.world.world_id,
                        leader_map = leader.map_id,
                        "the leader is out of this instance: leaving it"
                    );
                    if !player && self.in_group_instance() {
                        // among bots: out of the group, and the server moves us to the exit
                        self.leave_to_get_out(s)?;
                    } else {
                        s.send(cm::instance_leave())?;
                    }
                    self.group_plan.left_instance_at = Some(now);
                }
                self.state = State::Idle {
                    until: now + Duration::from_secs(1),
                };
                return Ok(FollowerTurn::Busy);
            }
        }
        if leader.map_id != self.world.world_id {
            let Some(brain) = self.brain.take() else {
                return Ok(FollowerTurn::LeaderOutOfReach);
            };
            // (one out of reach left out, the next one taken: `ways`)
            let map = leader.map_id;
            let trip = self.travel_towards(s, &brain, map, |w, closed| {
                if player {
                    brain.route_following_but(w, &[map], closed)
                } else {
                    brain.route_but(w, &[map], closed)
                }
            });
            // (no way, but there would be one with a quest done)
            if player && matches!(trip, Ok(Trip::NoWay { closed: false })) {
                self.group_plan.leader_lock = brain.locked_by(&self.world, &[map]);
            }
            self.brain = Some(brain);
            return Ok(if trip? == Trip::Going {
                FollowerTurn::Busy
            } else {
                FollowerTurn::LeaderOutOfReach
            });
        }
        // the group meets somewhere: there, not after the driver
        let gid = self.world.group.as_ref().map(|g| g.id);
        if let Some(m) = gid.and_then(|g| COORD.meeting(g)).filter(|m| !player && m.map == self.world.world_id) {
            let distance = m.at.distance(&self.world.position);
            if distance <= if m.need.is_some() { GUARDS_MEET_NEAR } else { MEET_NEAR / 2.0 } {
                return Ok(FollowerTurn::WithLeader);
            }
            debug!(distance, "to the group's meeting");
            self.group_plan.to_meeting = true;
            return self.walk_to_group(s, m.at, Goal::Rally);
        }
        // (whoever took a flight transport: to where it lands, by the same transport)
        if let Some((gid, guide)) = gid.zip(guide).filter(|_| !player) {
            self.guide_took_flight(gid, guide);
        }
        let to = self.leader_flight_end().unwrap_or(leader.position);
        if to.distance(&self.world.position) > FOLLOW_DIST {
            debug!(
                distance = to.distance(&self.world.position),
                "following the leader"
            );
            // (no path to the leader: it flies, or is across a gap)
            let turn = self.walk_to_group(s, to, Goal::Follow)?;
            // (a walk to where a flight to them can start)
            self.group_plan.take_off_for = match &self.state {
                State::Moving { goal: Goal::TakeOff { to: goal, .. }, .. } => Some((*goal, leader.position)),
                _ => None,
            };
            return Ok(turn);
        }
        self.group_plan.no_way = NoWay::default();
        Ok(FollowerTurn::WithLeader)
    }
}

/// Whether a follower's own goal is close enough to do it while with its leader. A teleporter off
/// this map isn't, however near: the way back to the leader follows at once (2026-12-14: 540 took
/// the one 17 m from its leader 30 times in 10 min).
fn goal_nearby(want: &Want, map: u32, here: &Position) -> bool {
    !want.by_hop && want.map == map && want.at.distance(here) <= OWN_GOAL_NEARBY
}

/// Whether the heal guard (`heals_wasted`) may leave a target: a member only while nothing hurts
/// it, ourselves only while nothing attacks us (heals that can't keep up are needed most then).
fn heal_guard_applies(me: bool, attacked: bool, damage: u32) -> bool {
    if me {
        !attacked
    } else {
        damage == 0
    }
}

/// Whether a member's fight seen at `seen` (its target, or what hit it) is still on at `now`:
/// `FIGHT_FRESH`, or `FIGHT_FRESH_HURT` while it lost HP within `HURT_FRESH` (`hurt`: last loss).
fn member_still_fighting(seen: Instant, hurt: Option<Instant>, now: Instant) -> bool {
    let window = if hurt.is_some_and(|h| now.duration_since(h) < HURT_FRESH) { FIGHT_FRESH_HURT } else { FIGHT_FRESH };
    now.duration_since(seen) < window
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_the_siege_with_the_player() {
        const RESHANTA: u32 = 400010000;
        assert!(with_leader(Some(RESHANTA), Some(RESHANTA)));
        assert!(!with_leader(Some(220020000), Some(RESHANTA)), "they are elsewhere: after them");
        assert!(!with_leader(Some(RESHANTA), None), "no siege we can join, or it is over");
        assert!(!with_leader(None, Some(RESHANTA)), "offline");
        assert!(!with_leader(None, None));
    }

    /// The driver waits while someone gets nearer, never for long without that, and not again at once.
    #[test]
    fn waiting_for_members_ends() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let most = WAIT_NO_HEALER;
        // nobody behind
        assert!(!GroupWait::default().step(&[], most, t0));
        // one that stays where it is: 30 s, then not again for five minutes
        let mut w = GroupWait::default();
        assert!((0..30).all(|s| w.step(&[(1, Some(500.0))], most, at(s))));
        assert!((30..330).all(|s| !w.step(&[(1, Some(500.0))], most, at(s))));
        assert!(w.step(&[(1, Some(500.0))], most, at(330)));
        // caught up in between: at once
        let mut w = GroupWait { gave_up: Some(t0), ..Default::default() };
        assert!(!w.step(&[(1, Some(50.0))], most, at(1)));
        assert!(!w.step(&[], most, at(2)) && w.step(&[(1, Some(50.0))], most, at(3)));
        // one that walks up at 6 m/s from far off: up to the most, with a healer 30 s
        let walk = |s: u64| [(1, Some(2000.0 - 6.0 * s as f32))];
        let waited = |most: Duration| {
            let mut w = GroupWait::default();
            (0..400).take_while(|&s| w.step(&walk(s), most, at(s))).count()
        };
        assert_eq!((waited(WAIT_NO_HEALER), waited(WAIT_FOR_GROUP)), (180, 30));
    }

    /// A dead member gets the time to revive, then the time to walk back; following for a while
    /// doesn't bring a wait given up back.
    #[test]
    fn waiting_for_the_revived() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut w = GroupWait::default();
        assert!(w.step(&[(1, Some(40.0))], WAIT_NO_HEALER, at(0)));
        assert!((1..25).all(|s| w.step(&[(1, None)], WAIT_NO_HEALER, at(s))));
        // up again at the obelisk, 400 m away: the 30 s start over
        assert!((25..54).all(|s| w.step(&[(1, Some(400.0))], WAIT_NO_HEALER, at(s))));
        assert!(!w.step(&[(1, Some(400.0))], WAIT_NO_HEALER, at(55)));
        w.pause();
        assert!(!w.step(&[(1, Some(400.0))], WAIT_NO_HEALER, at(60)));
        // a wait left for an errand starts afresh
        let mut w = GroupWait::default();
        assert!(w.step(&[(1, Some(100.0))], WAIT_NO_HEALER, at(0)));
        assert!(w.step(&[(1, Some(100.0))], WAIT_NO_HEALER, at(200)) && w.since == Some(at(200)));
    }

    /// Runs a chase second by second, `distance(s)` away; when it was given up, for how long our
    /// own quests ran each time.
    fn chase(secs: u64, distance: &dyn Fn(u64) -> Option<f32>) -> (Vec<u64>, u64) {
        let t0 = Instant::now();
        let mut c = Chase::default();
        let (mut gave_up, mut own) = (Vec::new(), 0);
        for s in 0..secs {
            let on_the_way = c.own.is_none();
            if c.step(distance(s), on_the_way, t0 + Duration::from_secs(s)) {
                gave_up.push(s);
            }
            own += u64::from(c.own.is_some());
        }
        (gave_up, own)
    }

    /// (TODO 40) Catching up ends one way or the other, and we don't change our mind all the time.
    #[test]
    fn chasing_the_group_ends() {
        // it waits: caught up from 1200 m at 6 m/s
        assert_eq!(chase(300, &|s| Some((1200.0 - 6.0 * s as f32).max(5.0))), (vec![], 0));
        // it runs on as fast as we do: a minute, five of our own quests, and so on
        let (gave_up, _) = chase(1500, &|_| Some(800.0));
        assert_eq!(gave_up[0], 60);
        assert!(gave_up.windows(2).all(|w| w[1] - w[0] >= OWN_FOR.as_secs() + 60), "{gave_up:?}");
        // nearer all the time, but endless; and another map
        assert_eq!(chase(302, &|s| Some(3000.0 - s as f32)).0, vec![300]);
        assert_eq!(chase(302, &|_| None).0, vec![300]);
        // it comes by while we do our own quests: with it again, without going back and forth at the edge
        let (gave_up, own) = chase(900, &|s| Some(if s < 100 { 500.0 } else if s < 200 { 90.0 } else { 30.0 }));
        assert_eq!((gave_up, own), (vec![60], 140));
    }

    /// No path to the group: we look again for 30 s, a few times, and give up once; a way found or a fight
    /// in between starts it over.
    #[test]
    fn no_way_to_the_group() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut w = NoWay::default();
        let mut looks = Vec::new();
        for s in 0..30 {
            match w.step(at(s)) {
                Look::Now => {
                    looks.push(s);
                    w.blocked(at(s));
                }
                Look::Later => {}
                Look::GiveUp => panic!("gave up after {s} s"),
            }
        }
        assert_eq!(looks, [0, 8, 16, 24]);
        assert_eq!((w.step(at(30)), w.step(at(31))), (Look::GiveUp, Look::Now));
        w.blocked(at(31));
        assert_eq!(w.step(at(31 + NO_WAY_FOR.as_secs())), Look::Now, "back from a fight: looks first");
    }

    /// Cut off from a group close by, our own quests go on for their five minutes.
    #[test]
    fn cut_off_near_the_group() {
        let t0 = Instant::now();
        let mut c = Chase { own: Some(t0), cut_off: true, ..Default::default() };
        let own = (1..1000).take_while(|&s| {
            c.step(Some(37.0), false, t0 + Duration::from_secs(s));
            c.own.is_some()
        });
        assert_eq!(own.count() as u64, OWN_FOR.as_secs() - 1);
        assert!(!c.cut_off);
    }

    /// A `[Group]` quest takes three of us near, goes on while some stray for a moment, and is nothing for one alone.
    #[test]
    fn company_for_group_quests() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut seen = None;
        assert_eq!(company(&mut seen, 1, false, at(0)), Company::Apart, "in a party, but not together");
        assert_eq!(company(&mut seen, 2, false, at(1)), Company::Near);
        assert_eq!(company(&mut seen, 0, false, at(180)), Company::Near);
        assert_eq!(company(&mut seen, 0, false, at(181)), Company::Apart);
        assert_eq!(company(&mut seen, 2, false, at(200)), Company::Near);
        assert_eq!(company(&mut seen, 2, true, at(201)), Company::OnOwn);
        assert_eq!(company(&mut seen, 1, false, at(202)), Company::Apart, "not from before");
    }

    /// Fights and errands on the way don't count, a revive starts the minute over, two deaths end it.
    #[test]
    fn a_chase_counts_the_way_only() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut c = Chase::default();
        assert!((0..500).all(|s| !c.step(Some(500.0), false, at(s))));
        assert!((500..550).all(|s| !c.step(Some(500.0), true, at(s))));
        c.died();
        assert!((550..605).all(|s| !c.step(Some(900.0), true, at(s))), "from the obelisk");
        c.died();
        assert!(c.step(Some(900.0), true, at(605)) && c.own.is_some());
        // near the group, a death isn't the way's fault
        let mut c = Chase::default();
        c.step(Some(20.0), false, at(0));
        c.died();
        c.died();
        assert!(!c.step(Some(300.0), true, at(1)));
    }

    /// One flight at a time: its walk may lead away, and none back at once.
    #[test]
    fn flights_of_a_chase() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut c = Chase::default();
        c.step(Some(300.0), true, at(0));
        assert!(!c.may_fly(at(0)), "near enough to walk");
        c.step(Some(900.0), true, at(1));
        assert!(c.may_fly(at(1)));
        c.took_flight(at(1));
        assert!((2..100).all(|s| !c.step(Some(900.0 + s as f32), true, at(s))), "walking to the transport");
        assert!(c.may_fly(at(100)) && !c.may_fly(at(121)));
        c.took_flight(at(110));
        c.reset();
        c.step(Some(900.0), true, at(400));
        assert!(!c.may_fly(at(400)) && c.may_fly(at(601)));
    }

    #[test]
    fn where_to_meet() {
        let p = |x: f32| Position { x, y: 0.0, z: 0.0, heading: 0 };
        // three of five stand together: there, though an obelisk is nearer to us
        let (at, what) = meeting_point(&[p(0.0), p(500.0), p(510.0), p(520.0), p(900.0)], &[p(50.0)]).unwrap();
        assert!((500.0..=520.0).contains(&at.x) && what == "most of us");
        // all over the place: the obelisk between them, or a member when that is much nearer
        let people = [p(0.0), p(400.0), p(1000.0)];
        assert_eq!(meeting_point(&people, &[p(700.0), p(5000.0)]), Some((p(700.0), "an obelisk")));
        assert_eq!(meeting_point(&people, &[p(-900.0)]), Some((p(400.0), "a member")));
        // too far for one of them: without it; too far for most: no meeting
        assert_eq!(meeting_point(&[p(0.0), p(300.0), p(9000.0)], &[]).map(|(_, w)| w), Some("a member"));
        assert_eq!(meeting_point(&[p(0.0), p(5000.0), p(9000.0)], &[p(4000.0)]), None);
        // "most": one of one, two of three, not one of two
        assert!(most_missing(1, 1) && most_missing(2, 3) && !most_missing(1, 2) && !most_missing(0, 0));
    }

    #[test]
    fn resting_early_ends() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut since = None;
        assert!(early_rest(&mut since, true, at(0)) && early_rest(&mut since, true, at(44)));
        assert!(!early_rest(&mut since, true, at(45)) && !early_rest(&mut since, true, at(500)));
        assert!(!early_rest(&mut since, false, at(501)) && early_rest(&mut since, true, at(502)));
        assert!(heals(9) && heals(10) && heals(11) && heals(15) && heals(16) && !heals(8) && !heals(12) && !heals(14));
    }

    #[test]
    fn hits_in_the_death_line() {
        let t0 = Instant::now();
        let now = t0 + Duration::from_secs(8);
        assert_eq!(hits_text(&[(t0, 820), (t0 + Duration::from_millis(6500), 90)], now), "-820@8.0s -90@1.5s");
        assert_eq!(hits_text(&[], now), "");
    }

    /// 2026-11-27: Chanter 549 dropped its Assassin (69 -> 45 % under 9081) as "heals don't raise
    /// its HP", sat down, then walked on to its quest; the Assassin died, then the Chanter.
    #[test]
    fn healers_stay_with_a_member_in_trouble() {
        // the guard: never for a member losing HP, nor for us while attacked
        assert!(!heal_guard_applies(false, false, 952));
        assert!(heal_guard_applies(false, true, 0));
        assert!(!heal_guard_applies(true, true, 600));
        assert!(heal_guard_applies(true, false, 600));
        // a member's fight: 8 s after its last swing, 30 s while it keeps losing HP
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert!(!member_still_fighting(t0, None, at(17)));
        assert!(member_still_fighting(t0, Some(at(16)), at(17)));
        assert!(!member_still_fighting(t0, Some(at(10)), at(17)), "not hurt lately");
        assert!(!member_still_fighting(t0, Some(at(30)), at(31)), "30 s is the most");
    }

    fn patient(id: u32, hp: u32) -> Patient {
        Patient { id, hp, max_hp: 4000, member: true, ..Default::default() }
    }

    fn order(patients: &[Patient]) -> Vec<u32> {
        heal_order(patients.to_vec()).iter().map(|p| p.id).collect()
    }

    #[test]
    fn a_member_a_player_attacks_is_healed_before_the_tank() {
        // the tank (1) holds a monster; member 2 is hit by a player
        let tank = Patient { tank: true, damage: 900, ..patient(1, 60) };
        let hunted = Patient { by_player: true, damage: 300, ..patient(2, 70) };
        assert_eq!(order(&[tank.clone(), hunted.clone()]), [2, 1]);
        // without a player in it: the tank
        assert_eq!(order(&[tank.clone(), patient(2, 50)]), [1, 2]);
        // anyone about to die comes first all the same
        assert_eq!(order(&[hunted, Patient { hp: 20, ..tank }]), [1, 2]);
    }

    #[test]
    fn who_is_healed_first() {
        let me = Patient { me: true, healer: true, ..patient(1, 34) };
        let victim = Patient { foe: true, ..patient(2, 49) };
        let tank = Patient { tank: true, ..patient(3, 79) };
        let healer = Patient { healer: true, ..patient(4, 69) };
        let all = [patient(6, 40), patient(5, 74), healer.clone(), tank.clone(), victim.clone(), me.clone()];
        assert_eq!(order(&all), [1, 2, 3, 4, 6, 5]);
        // whoever the boss is on before the other tanks, however they are
        assert_eq!(order(&[tank, Patient { hp: 78, ..victim }]), [2, 3]);
        // well enough
        let tank = Patient { tank: true, ..patient(3, 80) };
        assert!(order(&[patient(5, 75), tank, Patient { hp: 75, ..healer }]).is_empty());
    }

    /// Healers died with 87 to 94 % mana left at Sulfur's boss (2026-12-25).
    #[test]
    fn healers_save_themselves_first() {
        let dying = patient(2, 5);
        let me = |hp: u32| Patient { me: true, healer: true, ..patient(1, hp) };
        assert_eq!(order(&[dying.clone(), me(34)]), [1, 2]);
        assert_eq!(order(&[dying.clone(), me(35)]), [2, 1], "nothing on us: the others about to die first");
        // hit by a boss or a player
        assert_eq!(order(&[dying.clone(), Patient { foe: true, ..me(44) }]), [1, 2]);
        assert_eq!(order(&[dying.clone(), Patient { by_player: true, ..me(44) }]), [1, 2]);
        assert_eq!(order(&[dying.clone(), Patient { foe: true, ..me(45) }]), [2, 1]);
        // an area attack that could kill us
        let area = Some(Duration::from_secs(1));
        assert_eq!(order(&[dying.clone(), Patient { area, ..me(40) }]), [1, 2]);
        assert_eq!(order(&[dying, Patient { area, ..me(41) }]), [2, 1]);
    }

    #[test]
    fn healed_before_the_area_lands() {
        let area = Some(Duration::from_millis(1200));
        assert!(order(&[patient(1, 90)]).is_empty());
        assert_eq!(order(&[Patient { area, ..patient(1, 90) }]), [1]);
        assert!(!Patient { area, ..patient(1, 60) }.dying() && Patient { area, ..patient(1, 40) }.dying());
        assert_eq!(Patient { area, foe: true, ..patient(1, 60) }.next_hit(), area);
        assert_eq!(Patient { foe: true, ..patient(1, 60) }.next_hit(), Some(NEXT_HIT));
        assert_eq!(patient(1, 60).next_hit(), None);
    }

    #[test]
    fn chanters_leave_the_rest_to_a_cleric() {
        let cleric = Cleric { at: spot(0.0, 0.0), mp_percent: Some(60), resting: false };
        let hurt = Patient { at: spot(20.0, 0.0), ..patient(2, 60) };
        let left = |c: Cleric, p: &Patient| left_to_cleric(&[c], p);
        assert!(left(cleric, &hurt) && !left_to_cleric(&[], &hurt));
        assert!(!left(cleric, &Patient { me: true, ..hurt.clone() }), "ourselves");
        assert!(!left(cleric, &Patient { hp: 30, ..hurt.clone() }), "about to die");
        assert!(!left(cleric, &Patient { at: spot(30.0, 0.0), ..hurt.clone() }), "out of its reach");
        assert!(!left(Cleric { mp_percent: Some(14), ..cleric }, &hurt), "out of mana");
        assert!(left(Cleric { mp_percent: None, ..cleric }, &hurt), "not known");
        assert!(!left(Cleric { resting: true, ..cleric }, &hurt));
        // another one that can
        assert!(left_to_cleric(&[Cleric { resting: true, ..cleric }, cleric], &hurt));
    }

    #[test]
    fn what_a_chanter_is_there_for() {
        let here = spot(0.0, 0.0);
        let cleric = Cleric { at: spot(10.0, 0.0), mp_percent: Some(60), resting: false };
        assert_eq!(duty(false, &[], &here), Duty::Damage, "alone");
        assert_eq!(duty(true, &[cleric], &here), Duty::Damage, "beside a Cleric");
        assert_eq!(duty(true, &[], &here), Duty::Healing);
        assert_eq!(duty(true, &[Cleric { mp_percent: Some(5), ..cleric }], &here), Duty::Healing, "out of mana");
        assert_eq!(duty(true, &[Cleric { at: spot(35.0, 0.0), ..cleric }], &here), Duty::Healing, "out of reach");
        // nothing for the first minute, nor for a moment without the Cleric
        let (mut p, t) = (DutyPlan::default(), Instant::now());
        let at = |s| t + Duration::from_secs(s);
        assert!(!p.see(Duty::Damage, at(0)) && !p.see(Duty::Damage, at(59)) && p.duty.is_none());
        assert!(p.see(Duty::Damage, at(60)) && !p.see(Duty::Damage, at(61)));
        assert!(!p.see(Duty::Healing, at(70)) && !p.see(Duty::Damage, at(100)) && !p.see(Duty::Healing, at(101)) && !p.see(Duty::Healing, at(160)));
        assert_eq!(p.duty, Some(Duty::Damage));
        assert!(p.see(Duty::Healing, at(161)) && p.duty == Some(Duty::Healing));
    }

    #[test]
    fn whom_group_words_reach() {
        let near = |members: &[(u32, f32)]| party_within_words(members.iter().copied());
        assert_eq!(near(&[]), PartyNear::default());
        // a Templar, a Sorcerer, a Cleric too far away, a Chanter
        assert_eq!(near(&[(2, 5.0), (7, 20.0), (10, 21.0), (11, 3.0)]), PartyNear { members: 3, casters: 1 });
        assert!([7, 8, 10, 16].into_iter().all(has_cast_times) && ![1, 2, 4, 5, 11, 13, 14].into_iter().any(has_cast_times));
    }

    fn spot(x: f32, y: f32) -> Position {
        Position { x, y, z: 0.0, heading: 0 }
    }

    /// Botvf healed Botuz through a wall four times in 12 s from the same spot (2026-12-25).
    #[test]
    fn heals_refused_wait_for_a_change() {
        let now = Instant::now();
        let (me, them) = (spot(0.0, 0.0), spot(20.0, 0.0));
        let wall = Blocked { sight: true, from: me, at: them, until: now + BLOCKED_MOST };
        assert!(!wall.over(&me, Some(&them), now + Duration::from_secs(19)));
        assert!(!wall.over(&spot(0.0, 4.0), Some(&spot(20.0, 4.0)), now), "neither moved far");
        assert!(wall.over(&spot(0.0, 5.0), Some(&them), now) && wall.over(&me, Some(&spot(20.0, 5.0)), now));
        assert!(!wall.over(&me, None, now) && wall.over(&me, None, now + BLOCKED_MOST), "nobody is forgotten");
        let far = Blocked { sight: false, ..wall };
        assert!(!far.over(&spot(0.0, 6.0), Some(&them), now), "moved, but no nearer");
        assert!(!far.over(&spot(1.0, 0.0), Some(&them), now) && far.over(&spot(2.0, 0.0), Some(&them), now));
        assert!(far.over(&me, Some(&them), now + BLOCKED_MOST));
    }

    #[test]
    fn whom_heals_reach_from_a_spot() {
        let mate = |x: f32| Mate { at: spot(x, 0.0), hidden: None };
        let me = spot(0.0, 0.0);
        let team = [mate(10.0), mate(23.0), mate(24.0), Mate { hidden: Some(me), ..mate(5.0) }];
        assert_eq!(in_healing_range(&team, &me, 25.0), 2);
        assert_eq!(in_healing_range(&team, &spot(0.0, 4.0), 25.0), 1, "still behind the wall, and one too far now");
        assert_eq!(in_healing_range(&team, &spot(5.0, 0.0), 25.0), 4);
        assert_eq!(in_healing_range(&[], &me, 25.0), 0);
    }

    #[test]
    fn healers_move_for_clearly_better_places() {
        assert!(clearly_better(0, 1) && clearly_better(1, 2) && clearly_better(2, 4));
        assert!(!clearly_better(2, 3) && !clearly_better(0, 0) && !clearly_better(1, 1) && !clearly_better(4, 3));
        // going after one: most of the group stays in range, half isn't most
        assert!(keeps_most(3, 5) && keeps_most(1, 1) && keeps_most(0, 0));
        assert!(!keeps_most(2, 5) && !keeps_most(1, 2) && !keeps_most(0, 1));
    }

    #[test]
    fn places_around_the_foe() {
        let (foe, me) = (spot(100.0, 0.0), spot(80.0, 0.0));
        let places: Vec<Position> = ring(foe, me, 20.0).collect();
        assert_eq!(places.len(), 17);
        assert!(places.iter().all(|p| (p.distance(&foe) - 20.0).abs() < 0.01 && p.distance(&me) > 6.0));
        assert!(places.iter().any(|p| p.distance(&spot(120.0, 0.0)) < 0.1), "the far side too");
    }

    #[test]
    fn points_on_the_way() {
        let points = along(&spot(0.0, 0.0), &[[3.0, 0.0, 0.0], [3.0, 2.5, 0.0]]);
        assert_eq!(points.len(), 6);
        assert_eq!(points[0], (spot(1.0, 0.0), 1.0));
        let (end, walked) = points[5];
        assert!(end.distance(&spot(3.0, 2.5)) < 0.01 && (walked - 5.5).abs() < 0.01);
        assert!(along(&spot(0.0, 0.0), &[]).is_empty());
    }

    #[test]
    fn those_in_reach_come_first() {
        let far = Patient { distance: 30.0, ..patient(1, 20) };
        let near = Patient { distance: 10.0, ..patient(2, 70) };
        let none = |_: u32| false;
        assert!(needed_here(&[far.clone(), near.clone()], 25.0, none));
        assert!(!needed_here(&[far.clone()], 25.0, none));
        assert!(!needed_here(&[far, near.clone()], 25.0, |id| id == 2), "behind a wall: no heal of ours gets there");
        // we too: nobody runs off hurt
        assert!(needed_here(&[Patient { me: true, distance: 0.0, ..near }], 25.0, none));
    }

    #[test]
    fn healers_sit_down_in_long_fights() {
        let t0 = Instant::now();
        assert!(fight_rest(None, None, 24, t0) && !fight_rest(None, None, 25, t0));
        // down: until half full, but not for ever
        assert!(fight_rest(Some(t0), None, 49, t0) && !fight_rest(Some(t0), None, 50, t0));
        assert!(!fight_rest(Some(t0), None, 30, t0 + FIGHT_REST_MOST));
        assert!(!fight_rest(None, Some(t0), 10, t0 + Duration::from_secs(59)));
        assert!(fight_rest(None, Some(t0), 10, t0 + FIGHT_REST_AGAIN));
    }

    #[test]
    fn locked_out_followers_say_why() {
        use super::super::chat_lines::{
            ABYSS_LOCKED, ABYSS_UNLOCKING, QUEST_LOCKED, QUEST_UNLOCKING,
        };
        assert_eq!(cant_follow_lines(&[2042], true), ABYSS_UNLOCKING);
        assert_eq!(cant_follow_lines(&[1044], false), ABYSS_LOCKED);
        assert_eq!(cant_follow_lines(&[1020, 14016], true), QUEST_UNLOCKING);
        assert_eq!(cant_follow_lines(&[1020, 14016], false), QUEST_LOCKED);
    }

    #[test]
    fn teleporters_away_are_no_goal_nearby() {
        let at = Position { x: 10.0, ..Default::default() };
        let want = Want { quest: 1465, map: 5, at, here: at, progress: 0, quests: vec![], solo: false, party: false, instance: None, inside: false, leaves: false, by_hop: false, outleveled: false, distance: 10.0 };
        let here = Position::default();
        assert!(goal_nearby(&want, 5, &here));
        assert!(!goal_nearby(&want, 6, &here));
        assert!(!goal_nearby(&Want { by_hop: true, ..want.clone() }, 5, &here));
        assert!(!goal_nearby(&want, 5, &Position { x: 60.0, ..Default::default() }));
    }

    #[test]
    fn flying_followers_stay_with_the_leader() {
        // up here with us
        assert_eq!(air_follow(true, 3.0), AirFollow::Hover);
        // flown on, or higher up
        assert_eq!(air_follow(true, 40.0), AirFollow::FlyTo);
        // landed over there: to them first, then down
        assert_eq!(air_follow(false, 40.0), AirFollow::FlyTo);
        assert_eq!(air_follow(false, 5.0), AirFollow::Land);
    }

    /// A player's party ends for us when they go offline, not when they hand the lead over.
    #[test]
    fn whose_absence_counts() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut led = None;
        assert_eq!(watched_leader(&mut led, 5, true, |_| Some(true), at(0)), 5);
        assert_eq!(watched_leader(&mut led, 9, false, |_| Some(true), at(1)), 5, "not known yet");
        assert_eq!(watched_leader(&mut led, 9, false, |_| Some(false), at(170)), 5, "offline");
        assert_eq!(watched_leader(&mut led, 9, false, |_| Some(true), at(171)), 9, "back: handed over");
        let mut led = Some((5, at(0)));
        assert_eq!(watched_leader(&mut led, 9, false, |_| None, at(6)), 9, "left the group");
        assert_eq!(led, None);
        let old = Instant::now().checked_sub(FIRST_INVITE + Duration::from_secs(1));
        assert!(invite_out(&HashMap::from([("A".into(), Instant::now())])));
        assert!(!invite_out(&old.map(|t| ("A".into(), t)).into_iter().collect()));
    }

    #[test]
    fn the_leaders_flight_is_followed_to_its_landing_for_a_while() {
        let t0 = Instant::now();
        let end = Position {
            x: 100.0,
            y: 200.0,
            z: 300.0,
            heading: 0,
        };
        let f = LeaderFlight {
            map: 210020000,
            end,
            seconds: 40.0,
            since: t0,
            late: LEADER_FLIGHT_FOR,
        };
        assert_eq!(f.target(210020000, t0), Some(end));
        // while they fly, and while we walk to the NPC and fly after them
        assert_eq!(f.target(210020000, t0 + Duration::from_secs(150)), Some(end));
        assert_eq!(f.target(210020000, t0 + Duration::from_secs(161)), None);
        // we are on another map
        assert_eq!(f.target(220020000, t0), None);
        // a bot, once landed, is followed itself
        let bot = LeaderFlight { late: GUIDE_LANDS, ..f };
        assert_eq!(bot.target(210020000, t0 + Duration::from_secs(44)), Some(end));
        assert_eq!(bot.target(210020000, t0 + Duration::from_secs(45)), None);
    }

    /// Together from 120 m before the guards until 120 m past them, and never for ever.
    #[test]
    fn the_group_keeps_together_at_the_guards() {
        let t0 = Instant::now();
        let at = |x: f32| Position { x, y: 0.0, z: 0.0, heading: 0 };
        let mut g = Guards { map: 5, spot: at(500.0), since: t0, reached: false };
        assert_eq!(g.step(5, &at(0.0), t0), Some(false));
        assert_eq!(g.step(5, &at(400.0), t0), Some(true));
        assert_eq!(g.step(5, &at(480.0), t0), Some(true));
        assert_eq!(g.step(5, &at(610.0), t0), Some(true));
        assert_eq!(g.step(5, &at(630.0), t0), None);
        let mut g = Guards { reached: false, ..g };
        assert_eq!(g.step(6, &at(400.0), t0), None);
        assert_eq!(g.step(5, &at(400.0), t0 + GUARDS_FOR), None);
    }

    fn rec(id: u32, message: &str, size: u8, min: u8, max: u8) -> Recruitment {
        Recruitment {
            id,
            solo: size == 1,
            message: message.into(),
            name: format!("r{id}"),
            size,
            min_level: min,
            max_level: max,
        }
    }

    #[test]
    fn the_first_member_is_invited_alone() {
        let secs = |s| Some(Duration::from_secs(s));
        assert_eq!(invites_now(1, None), 1);
        assert_eq!(invites_now(1, secs(3)), 0, "they haven't answered yet");
        assert_eq!(invites_now(1, secs(20)), 1);
        assert_eq!(invites_now(2, secs(1)), 4);
        assert_eq!(invites_now(GROUP_SIZE, None), 0);
    }

    #[test]
    fn leaving() {
        let min = |m: u64| Some(Duration::from_secs(m * 60));
        let st = |away, leader, separated, stalled| Standing {
            leader_elsewhere: None,
            away_for: away,
            my_level: 10,
            leader_level: leader,
            separated_for: separated,
            stalled_for: stalled,
            party_run: false,
        };
        assert_eq!(leave_reason(&st(None, Some(11), min(2), min(5))), None);
        assert_eq!(leave_reason(&st(None, Some(11), None, min(40))), None, "not everyone has driven yet");
        assert!(LeaveReason::Stalled.rejoin_after() < LeaveReason::Outleveled.rejoin_after());
        assert_eq!(
            leave_reason(&st(min(21), Some(11), None, None)),
            Some(LeaveReason::AwayTooLong)
        );
        // away for a while: nothing else counts
        assert_eq!(leave_reason(&st(min(5), Some(20), min(15), min(70))), None);
        assert_eq!(
            leave_reason(&st(None, Some(14), None, None)),
            Some(LeaveReason::Outleveled)
        );
        // the leader isn't in this group: out at once, whatever else is true
        let lost = |secs| Standing { leader_elsewhere: Some(Duration::from_secs(secs)), party_run: true, ..st(min(5), Some(11), None, None) };
        assert_eq!(leave_reason(&lost(5)), None, "the news may be on its way");
        assert_eq!(leave_reason(&lost(11)), Some(LeaveReason::LeaderElsewhere));
        // on an instance run nobody walks off, whatever else is true
        let run = Standing {
            party_run: true,
            ..st(None, Some(14), min(15), min(70))
        };
        assert_eq!(leave_reason(&run), None);
        assert_eq!(
            leave_reason(&st(None, Some(13), min(11), None)),
            Some(LeaveReason::Separated)
        );
        assert_eq!(
            leave_reason(&st(None, None, None, min(61))),
            Some(LeaveReason::Stalled)
        );
    }

    #[test]
    fn following() {
        let (town, field, inst) = (110010000, 210010000, 300010000);
        assert_eq!(follow_action(field, field, false, false), Follow::Walk);
        assert_eq!(follow_action(inst, inst, false, true), Follow::Walk);
        assert_eq!(follow_action(town, field, false, false), Follow::Travel);
        assert_eq!(follow_action(field, inst, false, false), Follow::Travel);
        assert_eq!(follow_action(field, inst, true, false), Follow::Wait);
        assert_eq!(
            follow_action(inst, field, false, true),
            Follow::LeaveInstance
        );
        // a leader inside a group instance: we travel there (through its door), from the field or
        // from another instance's exit first
        assert_eq!(follow_action(field, inst, false, false), Follow::Travel);
        assert_eq!(
            follow_action(inst + 1, inst, false, true),
            Follow::LeaveInstance
        );
        // (an alliance's instance is as closed to us as a solo one)
        assert_eq!(follow_action(field, inst, true, false), Follow::Wait);
        assert_eq!(follow_action(inst, 300020000, true, true), Follow::Wait);
    }

    #[test]
    fn board_decisions() {
        assert_eq!(map_of("Group up @220010000"), Some(220010000));
        assert_eq!(map_of("Need help with Rae @210010000"), Some(210010000));
        assert_eq!(map_of("LFG anyone"), None);
        let map = 220010000;
        // same map, levels within 3, room left
        assert!(recruitment_fits(
            &rec(5, "Group up @220010000", 2, 7, 9),
            1,
            "me",
            8,
            map,
            None
        ));
        assert!(!recruitment_fits(
            &rec(5, "Group up @210010000", 2, 7, 9),
            1,
            "me",
            8,
            map,
            None
        ));
        assert!(!recruitment_fits(
            &rec(5, "Group up @220010000", 2, 4, 9),
            1,
            "me",
            8,
            map,
            None
        ));
        assert!(!recruitment_fits(
            &rec(5, "Group up @220010000", 6, 8, 8),
            1,
            "me",
            8,
            map,
            None
        ));
        assert!(!recruitment_fits(
            &rec(1, "Group up @220010000", 1, 8, 8),
            1,
            "me",
            8,
            map,
            None
        ));
        // our own group's recruitment (team id, our name)
        assert!(!recruitment_fits(
            &rec(77, "Group up @220010000", 3, 8, 8),
            1,
            "r77",
            8,
            map,
            None
        ));
        // a player's recruitment without a map: levels only
        assert!(recruitment_fits(
            &rec(5, "LFG", 3, 6, 9),
            1,
            "me",
            8,
            map,
            None
        ));
        let app = |player, message: &str, level| Application {
            player,
            message: message.into(),
            name: format!("a{player}"),
            class_id: 9,
            level,
        };
        assert!(applicant_fits(
            &app(7, "Can help @220010000", 10),
            1,
            8,
            map,
            None
        ));
        assert!(!applicant_fits(
            &app(7, "Can help @220010000", 12),
            1,
            8,
            map,
            None
        ));
        assert!(!applicant_fits(
            &app(7, "Can help @210010000", 8),
            1,
            8,
            map,
            None
        ));
        // bots after the same instance find each other across maps
        let inst = Some(320100000);
        assert_eq!(instance_of("LFG Fire Temple #320100000 @210020000"), inst);
        assert_eq!(
            map_of("LFG Fire Temple #320100000 @210020000"),
            Some(210020000)
        );
        assert_eq!(instance_of("Group up @210020000"), None);
        assert!(recruitment_fits(
            &rec(5, "LFG Fire Temple #320100000 @210020000", 2, 7, 9),
            1,
            "me",
            8,
            map,
            inst
        ));
        assert!(!recruitment_fits(
            &rec(5, "LFG Fire Temple #320100000 @210020000", 2, 7, 9),
            1,
            "me",
            8,
            map,
            None
        ));
        assert!(!recruitment_fits(
            &rec(5, "LFG Nochsana #300030000 @210020000", 2, 7, 9),
            1,
            "me",
            8,
            map,
            inst
        ));
        assert!(applicant_fits(
            &app(7, "Can help #320100000 @210010000", 8),
            1,
            8,
            map,
            inst
        ));
        assert!(!applicant_fits(
            &app(7, "Can help #320100000 @210010000", 12),
            1,
            8,
            map,
            inst
        ));
    }

    #[test]
    fn heals_that_dont_raise_hp_are_wasted() {
        let mut watch = HashMap::new();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        // 549, 2026-11-22: a heal every 3 s, HP staying at 70-74 %
        for (i, hp) in [72, 71, 73, 74].into_iter().enumerate() {
            assert!(heal_watch_step(&mut watch, 7, hp, at(3 * i as u64)).is_none());
        }
        assert!(heal_watch_step(&mut watch, 7, 72, at(15)).is_none(), "5 casts, but only 15 s");
        let w = heal_watch_step(&mut watch, 7, 73, at(33)).expect("30 s, 6 casts, no rise");
        assert_eq!((w.start_hp, w.casts), (72, 6));
        // heals that work: the HP rises, the count starts over
        for (i, hp) in [40, 46, 52, 58, 64, 70].into_iter().enumerate() {
            assert!(heal_watch_step(&mut watch, 8, hp, at(10 * i as u64)).is_none());
        }
    }
}
