//! Getting out of places with no way out: a bot that has found no path for any goal that would
//! take it elsewhere (quest goals, teleporters, flights, its group leader, merchants, brokers,
//! obelisks) for `TRAPPED_FOR` casts Return, or Escape, and the server takes it to its bound
//! obelisk (or the race's starting spawn when it has none).
//!
//! Server (`skill_templates.xml`, both autolearned at level 1 in `skill_tree.xml`): Return (243)
//! casts 6 s, on the ground only (`selfflying restriction="GROUND"`), 20 min cooldown; Escape
//! (302) casts 20 s, flying or not, 1 h cooldown. Both are cast standing still and are cancelled
//! by hits; their effect is `TeleportService.moveToBindLocation`, which we follow like any
//! teleport: to another map SM_TELEPORT_LOC → `State::Teleporting` → respawn; on the same map
//! the respawn alone (seen live: no teleport animation).
//!
//! Before that, the way off (`way_off_step`): a bot with nothing but wandering to do for
//! `ADRIFT_FOR`, on a piece of navmesh that leads nowhere (`NavMap::confined`), leaps off it to
//! ground that does (`NavMap::find_way_off`; Daevas glide, as far down as their flight time
//! lasts). Seen live (2026-11-14): the [Spy] quests 2422 and 1430/1482 end with a teleport onto
//! a ledge high above Eltnen (535, 2555, 326) and Morheim (638, 2337, 425), where players glide
//! down; the bots, with no quest left there, wandered on the ledge for hours (wandering finds
//! paths on it, and isn't a goal that leads elsewhere, so they counted neither as stuck nor as
//! trapped). With no way off found the bot counts as trapped, and Return or Escape follows.
//!
//! And going home (`abroad_step`): on the other race's land (where only the [Spy] quests and
//! rifts take us) with no quest to advance there, Return or Escape is cast at once, as players
//! do when their spying is done; the way off is for when both are on cooldown.
//!
//! In an instance none of that applies: `leave_instance_step`, once there has been nothing to do in
//! it for a while, walks to an exit, or casts Return or Escape when it can't walk to any. The server
//! lets us cast both in there (`Skill.canUseSkill`, `PlayerRestrictions`: nothing about instances;
//! the maps' NO_RETURN_BATTLE flag is never read).
//!
//! On Reshanta's islands there is always some walk or flight, if only round and round (2026-12-28: 564 for
//! 156 minutes). There it counts how long no search finds the way through the air we want (`Trap::no_air_way`),
//! with nothing done for a quest and no teleport since.
//!
//! Where nothing at all leads out, whatever the goal (`search::Shut`: the hall of a fortress after its siege), it
//! doesn't take that long: `SHUT_IN_FOR`. Not on a siege (its gates may break) nor behind a player.
//!
//! The same for a bot alone that can't pay any way off its map (`Brain::fare_short`): Return is
//! free. Bound on that very map it needs the kinah instead (`needs_fare`).

use std::time::{Duration, Instant};

use aion_client::movement::RUN_SPEED;
use aion_client::{ClientError, Session};
use aion_nav::{LeapLimits, NavMap};
use aion_proto::game::cm;
use aion_proto::game::types::{Position, Race};
use tracing::{debug, info};

use super::bags::KINAH;
use super::{path_threat, Bot, Goal, State, BASE_FLY_TIME, FP_MARGIN, GLIDE_LIMITS};
use crate::quests::Location;
use crate::stats::Stats;

pub(super) const RETURN_SKILL: u16 = 243;
pub(super) const ESCAPE_SKILL: u16 = 302;
/// No way out found for this long: cast.
const TRAPPED_FOR: Duration = Duration::from_secs(5 * 60);
/// The same, stuck right where the server put us (`Trap::landed`).
const LANDED_TRAPPED_FOR: Duration = Duration::from_secs(60);
/// The same where nothing at all leads out (`Trap::shut_in`).
const SHUT_IN_FOR: Duration = Duration::from_secs(30);
/// After a cast that didn't take us away (or with both on cooldown), look again this much later.
const RETRY_AFTER: Duration = Duration::from_secs(60);
/// The bound obelisk this close on the same map: Return would put us where we are.
const BIND_HERE: f32 = 30.0;
/// This far from where we seemed trapped, we aren't: the clock starts anew from there (2026-12-23:
/// 548 was four islands into a planned way across the Abyss, and 557 and 545 had just flown up to
/// where their quest wanted them, when Return took them back: every "no path" to the leader on the
/// way had counted, and no walk was found that ended it).
const MOVED_ON: f32 = 150.0;
/// Waited past the cast time for the teleport before giving up on a cast.
const CAST_SLACK: Duration = Duration::from_secs(5);
/// Flights or leaps in a row without a walk found afterwards: where they lead is no way out
/// either (hopping between ledges). One alone isn't suspicious: the next walk usually follows.
const HOPS_TO_TRAP: u8 = 2;

/// Only wandering for this long: time to look whether where we stand leads anywhere.
const ADRIFT_FOR: Duration = Duration::from_secs(90);
/// No way off found: look again this much later (flight time comes back meanwhile).
const WAY_OFF_RETRY: Duration = Duration::from_secs(30);
/// A piece of navmesh from which no ground this far away can be walked to leads nowhere.
const CONFINED_REACH: f32 = 100.0;
/// Gliding off such a piece: farthest down (as far as the flight time lasts) and across.
pub(super) const WAY_OFF_GLIDE: (f32, f32) = (200.0, 60.0);

/// How far down a glide gets on `fp` seconds of flight time (`Bot::leap_time`: a glide sinks
/// `RUN_SPEED / 1.5` a second), at least the ordinary glide's drop and at most `WAY_OFF_GLIDE`'s.
/// The race whose land a map is: 21xxxxxxx Elysea and the Elyos side of Balaurea, 22xxxxxxx
/// Asmodae and the Asmodian side (the server's `world_maps.xml`); cities, the Abyss, instances
/// and the shared maps are nobody's.
fn land_of(map: u32) -> Option<Race> {
    match map / 10_000_000 {
        21 => Some(Race::Elyos),
        22 => Some(Race::Asmodian),
        _ => None,
    }
}

fn glide_drop(fp: u32) -> f32 {
    ((fp as f32 - FP_MARGIN) * RUN_SPEED / 1.5).clamp(GLIDE_LIMITS.0, WAY_OFF_GLIDE.0)
}

#[derive(Debug, Default)]
pub(super) struct Trap {
    /// Since when no goal that leads elsewhere has found a path.
    since: Option<Instant>,
    /// Where we were then (`moved_on`).
    from: Option<Position>,
    /// Since when `airways` has found no way for goals of ours; walks and flights don't end it (`progress`).
    no_way: Option<Instant>,
    /// Flights and leaps since the last way out.
    hops: u8,
    tried_at: Option<Instant>,
    /// A Return cast didn't take us away (the server thinks we fly): Escape next time.
    return_failed: bool,
    /// "Can't cast" logged since the last way out.
    logged: bool,
    /// Since when we have only been wandering (`way_off_step`).
    adrift: Option<Instant>,
    /// When no way off was found last.
    no_way_off_at: Option<Instant>,
    /// On the other race's land with no quest to advance there: due at once.
    abroad: bool,
    /// Nothing to do here, no kinah for a way off, and bound on another map: due at once.
    broke: bool,
    /// Nothing to do here, and the kinah the cheapest way off takes (`needs_fare`).
    fare: Option<u64>,
    /// On a piece of navmesh with no way off it, flight time full: due after `LANDED_TRAPPED_FOR`
    /// (2026-12-23: the Abyss gate's chamber under Eltnen's town).
    dead_end: bool,
    /// Stuck right after arriving (a broken instance exit, say): due after `LANDED_TRAPPED_FOR`.
    landed: bool,
    /// Since when we know that nothing leads out of where we are, whatever the goal: due after `SHUT_IN_FOR`.
    /// With what was in the way then (`Bot::sky_key`), and where we were.
    shut_in: Option<(Instant, u64, Position)>,
    /// Testing (`--escape-first`): due at once (after `RETRY_AFTER` between tries) until a cast
    /// has taken us away.
    test: bool,
}

impl Trap {
    pub(super) fn new(test: bool) -> Self {
        Self { test, ..Default::default() }
    }

    /// A goal that would take us elsewhere found no path.
    pub(super) fn blocked(&mut self, now: Instant) {
        self.since.get_or_insert(now);
    }

    /// A flight or leap started because walking found no path: it only counts as a way out if
    /// a walk is found from where it ends.
    pub(super) fn flew(&mut self, now: Instant) {
        self.hops = self.hops.saturating_add(1);
        if self.hops >= HOPS_TO_TRAP {
            self.blocked(now);
        }
    }

    /// A way out: a path for such a goal, quest progress, a flight that isn't just looking for
    /// ground (island hops, rings, windstreams, up to a monster), or we got teleported.
    pub(super) fn cleared(&mut self) {
        self.since = None;
        self.from = None;
        self.hops = 0;
        self.return_failed = false;
        self.logged = false;
        self.abroad = false;
        self.broke = false;
        self.dead_end = false;
        self.shut_in = None;
    }

    /// Nothing leads out of where we are, by foot, leap or flight.
    pub(super) fn shut_in(&mut self, now: Instant, sky: u64, at: Position) {
        if self.shut_in.is_none_or(|(_, s, _)| s != sky) {
            self.shut_in = Some((now, sky, at));
        }
    }

    /// Shut in for long enough to leave.
    fn shut_in_due(&self, now: Instant) -> bool {
        self.shut_in.is_some_and(|(t, ..)| now.duration_since(t) >= SHUT_IN_FOR)
    }

    /// Again no way through the air to where we want. `TRAPPED_FOR` after the first time we are trapped, however
    /// many walks and flights we found meanwhile. (Only when it happens again: a way there may turn up.)
    pub(super) fn no_air_way(&mut self, now: Instant) {
        let first = *self.no_way.get_or_insert(now);
        if now.duration_since(first) >= TRAPPED_FOR {
            self.since = Some(first);
            self.from = None;
        }
    }

    /// Something done for a quest, or a teleport: a way out for sure.
    pub(super) fn progress(&mut self) {
        self.no_way = None;
        self.cleared();
    }

    /// We are at `at` now: the clock starts anew once that is `MOVED_ON` from where it started.
    fn moved_on(&mut self, at: Position, now: Instant) {
        if self.since.is_none() {
            return;
        }
        let from = *self.from.get_or_insert(at);
        if from.distance_2d(&at) > MOVED_ON {
            self.since = Some(now);
            self.from = Some(at);
            self.hops = 0;
            self.dead_end = false;
            self.shut_in = None;
        }
    }

    /// Stuck right after arriving: nothing here was a way anywhere to begin with. Lasts until we
    /// arrive somewhere else (`arrived`), not just until the next way out.
    pub(super) fn landed(&mut self) {
        self.landed = true;
    }

    /// Arrived on a map (login, teleport, revive): where we were stuck is behind us.
    pub(super) fn arrived(&mut self) {
        self.landed = false;
        self.shut_in = None;
    }

    /// Something other than wandering got under way (a walk to a goal, a fight, a teleport).
    pub(super) fn busy(&mut self) {
        self.adrift = None;
    }

    /// Wandering for want of anything else: true once that has lasted `ADRIFT_FOR`.
    fn adrift(&mut self, now: Instant) -> bool {
        now.duration_since(*self.adrift.get_or_insert(now)) >= ADRIFT_FOR
    }

    /// Cast, or found we couldn't, less than `RETRY_AFTER` ago.
    fn tried_lately(&self, now: Instant) -> bool {
        self.tried_at.is_some_and(|t| now.duration_since(t) < RETRY_AFTER)
    }

    fn due(&self, now: Instant) -> bool {
        if self.tried_lately(now) {
            return false;
        }
        let wait = if self.landed || self.dead_end { LANDED_TRAPPED_FOR } else { TRAPPED_FOR };
        self.test || self.abroad || self.broke || self.since.is_some_and(|t| now.duration_since(t) >= wait) || self.shut_in_due(now)
    }

    fn tried(&mut self, now: Instant) {
        self.tried_at = Some(now);
    }

    pub(super) fn cast_failed(&mut self, skill: u16) {
        if skill == RETURN_SKILL {
            self.return_failed = true;
        }
    }
}

/// Return on the ground when it is ready, else Escape when it is ready.
fn pick_escape(flying: bool, return_ready: bool, escape_ready: bool) -> Option<u16> {
    if !flying && return_ready {
        Some(RETURN_SKILL)
    } else if escape_ready {
        Some(ESCAPE_SKILL)
    } else {
        None
    }
}

impl Bot<'_> {
    /// No quest to advance where we are: on the other race's land that means going home, by
    /// Return or Escape (`escape_step`, on the next idle step and until one has taken us away).
    pub(super) fn abroad_step(&mut self) {
        let abroad = land_of(self.world.world_id).is_some_and(|land| land != self.race) && !self.player_led();
        if abroad && !self.trap.abroad {
            info!(map = self.world.world_id, at = ?self.world.position, "no quest to advance on the other race's land: going home");
        }
        self.trap.abroad = abroad;
        self.broke_step();
    }

    /// Nothing to do here and too poor for any way off this map (not behind a player): Return to the bound
    /// obelisk when that is on another map; bound here, only kinah helps (2026-12-23: 563, with 129
    /// kinah in Pernon, and 541, with 1154 in Beluslan and bound there, gained nothing in any run
    /// since 2026-11-29; 2026-12-24: 548 led a group from Reshanta's landing for five hours).
    fn broke_step(&mut self) {
        let ours = !self.player_led();
        let fare = self.brain.as_ref().filter(|_| ours).and_then(|b| b.fare_short(&self.world));
        // (never bound: Return leads to the race's first map)
        let broke = fare.is_some() && self.world.bind_point.is_none_or(|(map, _)| map != self.world.world_id);
        if fare.is_some() && self.trap.fare.is_none() {
            info!(map = self.world.world_id, ?fare, bind = ?self.world.bind_point, returning = broke, "nothing to do here and too poor for any way off this map");
        }
        self.trap.fare = fare;
        self.trap.broke = broke;
    }

    /// The kinah we are short of for a way off a map with nothing to do for us: sell what we have
    /// at a merchant, and no broker fees.
    pub(super) fn needs_fare(&self) -> Option<u64> {
        self.trap.fare.filter(|fare| self.world.item_count(KINAH) < *fare)
    }

    /// About to wander because there is nothing else to do: after `ADRIFT_FOR` of that, off the
    /// piece of navmesh we stand on when it leads nowhere. True when a leap got under way.
    pub(super) fn way_off_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        if !self.trap.adrift(Instant::now()) || self.world.flying || self.player_led() {
            return Ok(false);
        }
        // instances: `leave_instance_step`
        if self.travel.as_ref().is_some_and(|t| t.data.travel.is_instance(self.world.world_id)) {
            return Ok(false);
        }
        let Some(nav) = self.nav_map() else { return Ok(false) };
        self.way_off(s, &nav, "nothing to do here")
    }

    /// Standing on a piece of navmesh that leads nowhere: walks to its edge and leaps to ground
    /// that does (or to the lowest ledge in reach, to look again from there). With no way off,
    /// we count as trapped (Return or Escape after `TRAPPED_FOR`). True when a leap got under way.
    pub(super) fn way_off(&mut self, s: &Session, nav: &NavMap, why: &str) -> Result<bool, ClientError> {
        let now = Instant::now();
        // (a glide just ended: wings again in a moment)
        if self.trap.no_way_off_at.is_some_and(|t| now.duration_since(t) < WAY_OFF_RETRY) || (self.is_daeva() && now < self.fly_ready_at) {
            return Ok(false);
        }
        let at = self.world.position;
        let from = [at.x, at.y, at.z];
        if !nav.confined(from, CONFINED_REACH) {
            self.trap.busy(); // open ground: look again after another `ADRIFT_FOR` of wandering
            return Ok(false);
        }
        let fp = if self.world.max_fp > 0 { self.world.fp } else { BASE_FLY_TIME };
        let glide = (self.is_daeva() && self.world.can_glide()).then(|| (glide_drop(fp), WAY_OFF_GLIDE.1));
        let Some((path, leap)) = nav.find_way_off(from, &LeapLimits { glide, ..Default::default() }) else {
            if self.trap.since.is_none() {
                info!(map = self.world.world_id, ?at, fp, why, "on a piece of navmesh that leads nowhere, and no way off it");
            }
            self.trap.no_way_off_at = Some(now);
            // (with flight time still coming back a longer glide may do)
            if glide.is_none() || self.world.max_fp == 0 || self.world.fp >= self.world.max_fp {
                self.trap.dead_end = true;
            }
            self.trap.blocked(now);
            return Ok(false);
        };
        // (not through a shut door or an enemy shield, TODO 34.6)
        if self.leap_blocked(at, &path, &leap) {
            self.trap.no_way_off_at = Some(now);
            return Ok(false);
        }
        let leads = !nav.confined(leap.to, CONFINED_REACH);
        // in an instance only to somewhere: ledge after ledge leads past its shut doors to monsters
        // meant for later, not out (2026-12-24: 556 glided from the temple of Kromede's Trial onto a
        // ledge over Divine Hisen's vault, dropped down to it past the shut door, and died)
        if !leads && self.travel.as_ref().is_some_and(|t| t.data.travel.is_instance(self.world.world_id)) {
            self.trap.no_way_off_at = Some(now);
            return Ok(false);
        }
        info!(map = self.world.world_id, kind = ?leap.kind, from = ?leap.from, to = ?leap.to, leads, fp, why, "on a piece of navmesh that leads nowhere: leaping off");
        self.walk_then_leap(s, nav, at, path, leap, None)?;
        if leads {
            // a way out (ledge after ledge counts as hopping, `Trap::flew`)
            self.trap.cleared();
            self.trap.busy();
        }
        Ok(true)
    }

    /// Trapped for long enough: cast Return or Escape. True when a cast started.
    pub(super) fn escape_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let now = Instant::now();
        self.trap.moved_on(self.world.position, now);
        // (the gates of a siege may break, and a player may have us stay: the clock starts once that is over)
        if self.on_a_siege() || self.player_led() {
            self.trap.shut_in = None;
        }
        // (out after all: a leap, or a gate that broke. A fight or a corpse outside is no sign of that for `Trap`)
        if self.trap.shut_in_due(now) && !self.trap.tried_lately(now) && !self.trap.shut_in.is_some_and(|(_, sky, at)| self.still_shut_in(sky, at)) {
            self.trap.shut_in = None;
        }
        if !self.trap.due(now) {
            return Ok(false);
        }
        // instances: `leave_instance_step`
        if self.travel.as_ref().is_some_and(|t| t.data.travel.is_instance(self.world.world_id)) {
            return Ok(false);
        }
        if self.near_bind_point() {
            self.cant_escape(now, "the bound obelisk is right here");
            return Ok(false);
        }
        if self.skills.is_none() {
            return Ok(false);
        }
        let Some(skill) = self.way_out_skill() else {
            self.cant_escape(now, "Return and Escape not ready");
            return Ok(false);
        };
        let why = match (self.trap.abroad, self.trap.broke) {
            (true, _) => "no way out (abroad)",
            (_, true) => "no kinah for a way out",
            _ => "no way out",
        };
        self.cast_way_out(s, skill, why)?;
        self.trap.tried(now);
        Ok(true)
    }

    /// Nothing to do in this instance and CM_INSTANCE_LEAVE did nothing (most handlers don't override
    /// `leaveInstance`): to an exit we can walk to, else Return or Escape (2026-12-24: Kromede's
    /// Trial puts its quest back on a death and revives us in its manor, with no walk to either
    /// exit). True when it took the turn; with false all along the logout follows
    /// (`STRANDED_RELOG`). Not for group instances (`leave_group_instance`), nor behind a player.
    pub(super) fn leave_instance_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        if self.in_group_instance() || self.player_led() {
            return Ok(false);
        }
        let map = self.world.world_id;
        let Some(brain) = self.brain.take() else { return Ok(false) };
        let exit = brain.exit_of(map).and_then(|(npc, hop)| self.way_in_reach(&brain, npc, hop));
        let r = match exit {
            Some((npc, hop)) => {
                info!(map, npc, "nothing to do in this instance: walking to its exit");
                self.go(s, &brain, 0, npc, Location::Travel { npc, hop }, |object_id| (Goal::Hop { object_id, hop, quest: 0 }, 1.5))
            }
            None => Ok(false),
        };
        self.brain = Some(brain);
        if r? {
            return Ok(true);
        }
        let now = Instant::now();
        if self.trap.tried_lately(now) || self.skills.is_none() {
            return Ok(false);
        }
        let Some(skill) = self.way_out_skill() else {
            self.cant_escape(now, "Return and Escape not ready");
            return Ok(false);
        };
        self.cast_way_out(s, skill, "stranded in an instance")?;
        self.trap.tried(now);
        Ok(true)
    }

    /// The bound obelisk is on this map within `BIND_HERE`: Return would put us where we are.
    pub(super) fn near_bind_point(&self) -> bool {
        self.world.bind_point.is_some_and(|(map, bind)| map == self.world.world_id && bind.distance(&self.world.position) <= BIND_HERE)
    }

    /// Return when it can be cast here and is ready, else Escape when it is ready.
    pub(super) fn way_out_skill(&self) -> Option<u16> {
        let book = self.skills.as_ref()?;
        let flying = self.world.flying || self.trap.return_failed;
        pick_escape(flying, book.ready_to_cast(RETURN_SKILL), book.ready_to_cast(ESCAPE_SKILL))
    }

    /// Casts Return or Escape standing still: `State::Returning` until the teleport (or not).
    pub(super) fn cast_way_out(&mut self, s: &Session, skill: u16, why: &str) -> Result<(), ClientError> {
        let now = Instant::now();
        let cast = Duration::from_millis(self.skills.as_ref().and_then(|b| b.cast_ms(skill)).unwrap_or(20_000) as u64);
        self.stop_moving(s)?;
        info!(skill, name = if skill == RETURN_SKILL { "Return" } else { "Escape" }, map = self.world.world_id, at = ?self.world.position, bind = ?self.world.bind_point, why, "casting");
        s.send(cm::cast_spell(skill, 1, self.world.me, 0))?;
        self.state = State::Returning { skill, until: now + cast + CAST_SLACK };
        Ok(())
    }

    fn cant_escape(&mut self, now: Instant, why: &str) {
        if !self.trap.logged {
            info!(map = self.world.world_id, at = ?self.world.position, why, "no way out, and no Return or Escape");
            self.trap.logged = true;
        }
        self.trap.tried(now);
    }

    /// `State::Returning`: standing still while the cast runs. Something hitting us comes first
    /// (the hit cancels the cast anyway); no teleport by the end means the cast didn't work.
    pub(super) fn step_returning(&mut self, skill: u16, until: Instant) {
        let now = Instant::now();
        if path_threat(&self.world, &self.blacklist, 0, &[]).is_some() {
            debug!(skill, "attacked while casting the way out");
            self.state = State::Idle { until: now };
        } else if now >= until {
            debug!(skill, "no teleport after the cast");
            self.trap.cast_failed(skill);
            self.state = State::Idle { until: now };
        }
    }

    /// A teleport or respawn: the way out a Return or Escape cast brings, or any other one.
    pub(super) fn on_escape_teleport(&mut self) {
        if let State::Returning { skill, .. } = self.state {
            info!(skill, "no way out: teleported to the bound obelisk");
            Stats::inc(&self.stats.escapes);
            self.trap.test = false;
        }
        self.trap.fare = None;
        self.trap.progress();
        self.trap.busy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Getting on over ledges, islands or flights without a walk is no trap; staying about is.
    #[test]
    fn moving_on_is_no_trap() {
        let t0 = Instant::now();
        let at = |x: f32| Position { x, y: 0.0, z: 0.0, heading: 0 };
        let mut trap = Trap::default();
        trap.blocked(t0);
        trap.moved_on(at(0.0), t0);
        trap.moved_on(at(100.0), t0 + Duration::from_secs(100));
        assert!(trap.due(t0 + TRAPPED_FOR), "still about there");
        let later = t0 + Duration::from_secs(250);
        trap.moved_on(at(320.0), later);
        assert!(!trap.due(t0 + TRAPPED_FOR), "the next island");
        trap.moved_on(at(320.0), later + TRAPPED_FOR);
        assert!(trap.due(later + TRAPPED_FOR), "and stuck there");
    }

    #[test]
    fn trapped_after_five_minutes_without_a_way_out() {
        let t0 = Instant::now();
        let mut trap = Trap::new(false);
        assert!(!trap.due(t0));
        trap.blocked(t0);
        trap.blocked(t0 + Duration::from_secs(200)); // the clock keeps its start
        assert!(!trap.due(t0 + Duration::from_secs(299)));
        assert!(trap.due(t0 + TRAPPED_FOR));
        // a way out resets it
        trap.cleared();
        assert!(!trap.due(t0 + Duration::from_secs(600)));
    }

    #[test]
    fn stuck_where_we_landed_is_a_trap_sooner() {
        let t0 = Instant::now();
        let mut trap = Trap::new(false);
        trap.blocked(t0);
        trap.landed();
        assert!(!trap.due(t0 + Duration::from_secs(59)));
        assert!(trap.due(t0 + LANDED_TRAPPED_FOR));
        // a way out (a path, a quest update) keeps the short wait: we are still where we landed
        trap.cleared();
        trap.blocked(t0 + Duration::from_secs(100));
        assert!(trap.due(t0 + Duration::from_secs(100) + LANDED_TRAPPED_FOR));
        // somewhere else: the ordinary wait again
        trap.arrived();
        trap.cleared();
        trap.blocked(t0 + Duration::from_secs(200));
        assert!(!trap.due(t0 + Duration::from_secs(200) + LANDED_TRAPPED_FOR));
    }

    #[test]
    fn shut_in_is_a_trap_in_half_a_minute() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut trap = Trap::new(false);
        let here = Position { x: 1354.0, y: 1172.0, z: 1507.6, heading: 0 };
        trap.shut_in(t0, 1, here);
        trap.shut_in(at(20), 1, here); // the clock keeps its start
        assert!(!trap.due(at(29)) && trap.due(at(30)));
        // something else in the way than before: it starts anew
        trap.shut_in(at(20), 2, here);
        assert!(!trap.due(at(49)) && trap.due(at(50)));
        trap.shut_in = None;
        trap.shut_in(t0, 1, here);
        // a cast broken off: again a while later
        trap.tried(at(30));
        assert!(!trap.due(at(60)) && trap.due(at(30) + RETRY_AFTER));
        // on a siege or behind a player `escape_step` stops the clock
        trap.shut_in = None;
        assert!(!trap.due(at(200)));
        // out after all, or taken elsewhere
        for out in [Trap::cleared, Trap::arrived, Trap::progress] {
            trap.shut_in(at(200), 1, here);
            out(&mut trap);
            assert!(!trap.due(at(300)));
        }
    }

    #[test]
    fn hopping_without_ever_walking_is_a_trap() {
        let t0 = Instant::now();
        let mut trap = Trap::new(false);
        trap.flew(t0); // one flight says nothing
        assert!(!trap.due(t0 + TRAPPED_FOR));
        trap.flew(t0 + Duration::from_secs(20));
        trap.flew(t0 + Duration::from_secs(40)); // the clock keeps its start
        assert!(!trap.due(t0 + TRAPPED_FOR));
        assert!(trap.due(t0 + Duration::from_secs(20) + TRAPPED_FOR));
        // a walk from where we landed: over, and the next flight starts counting anew
        trap.cleared();
        trap.flew(t0 + Duration::from_secs(400));
        assert!(!trap.due(t0 + Duration::from_secs(2000)));
    }

    #[test]
    fn retries_wait_and_the_test_flag_lasts_until_a_teleport() {
        let t0 = Instant::now();
        let mut trap = Trap::new(true);
        assert!(trap.due(t0));
        trap.tried(t0);
        assert!(!trap.due(t0 + Duration::from_secs(1)));
        // the cast was interrupted: try again after the wait
        assert!(trap.due(t0 + RETRY_AFTER));
        // a teleport took us away (`on_escape_teleport`): only a real trap is due now
        trap.test = false;
        trap.cleared();
        assert!(!trap.due(t0 + RETRY_AFTER));
        trap.blocked(t0);
        assert!(trap.due(t0 + TRAPPED_FOR));
    }

    #[test]
    fn return_failing_switches_to_escape() {
        let mut trap = Trap::new(false);
        trap.cast_failed(ESCAPE_SKILL);
        assert!(!trap.return_failed);
        trap.cast_failed(RETURN_SKILL);
        assert!(trap.return_failed);
        trap.cleared();
        assert!(!trap.return_failed);
    }

    #[test]
    fn abroad_is_due_at_once_until_a_way_out() {
        let t0 = Instant::now();
        let mut trap = Trap::new(false);
        trap.abroad = true;
        assert!(trap.due(t0));
        // a cast that was interrupted: again after the wait
        trap.tried(t0);
        assert!(!trap.due(t0 + Duration::from_secs(1)));
        assert!(trap.due(t0 + RETRY_AFTER));
        // the teleport home
        trap.cleared();
        assert!(!trap.due(t0 + RETRY_AFTER));
    }

    #[test]
    fn a_dead_end_is_a_trap_sooner() {
        let t0 = Instant::now();
        let mut trap = Trap::new(false);
        trap.blocked(t0);
        trap.dead_end = true;
        assert!(!trap.due(t0 + Duration::from_secs(59)) && trap.due(t0 + LANDED_TRAPPED_FOR));
        trap.cleared();
        trap.blocked(t0);
        assert!(!trap.due(t0 + LANDED_TRAPPED_FOR));
    }

    #[test]
    fn too_poor_to_leave_is_due_at_once_until_a_way_out() {
        let t0 = Instant::now();
        let mut trap = Trap::new(false);
        trap.broke = true;
        assert!(trap.due(t0));
        trap.tried(t0);
        assert!(!trap.due(t0 + Duration::from_secs(1)));
        trap.cleared();
        assert!(!trap.due(t0 + RETRY_AFTER));
    }

    #[test]
    fn lands_by_map_id() {
        assert_eq!(land_of(210020000), Some(Race::Elyos)); // Eltnen
        assert_eq!(land_of(220020000), Some(Race::Asmodian)); // Morheim
        assert_eq!(land_of(110010000), None); // Sanctum
        assert_eq!(land_of(400010000), None); // Reshanta
        assert_eq!(land_of(300030000), None); // an instance
    }

    #[test]
    fn round_and_round_the_islands_is_a_trap() {
        let t0 = Instant::now();
        let min = |m: u64| t0 + Duration::from_secs(m * 60);
        let spot = |x: f32| Position { x, y: 0.0, z: 2800.0, heading: 0 };
        let mut trap = Trap::new(false);
        // no way down; a flight to the next island, and again none from there
        trap.no_air_way(t0);
        trap.blocked(t0);
        trap.cleared();
        trap.moved_on(spot(500.0), min(3));
        trap.no_air_way(min(3));
        trap.blocked(min(3));
        assert!(!trap.due(min(3)));
        trap.cleared();
        // (with a way again we are on it, however long ago the first search was)
        assert!(!trap.due(min(6)));
        // back on the first island: trapped, wherever the clock was started
        trap.blocked(min(6));
        trap.moved_on(spot(500.0), min(6));
        trap.no_air_way(min(6));
        trap.moved_on(spot(0.0), min(6));
        assert!(trap.due(min(6)));
        // a quest got on, or we were teleported: from the start
        trap.progress();
        trap.no_air_way(min(7));
        trap.blocked(min(7));
        assert!(!trap.due(min(7)) && !trap.due(min(11)));
    }

    #[test]
    fn adrift_after_wandering_long_enough() {
        let t0 = Instant::now();
        let mut trap = Trap::new(false);
        assert!(!trap.adrift(t0));
        assert!(!trap.adrift(t0 + Duration::from_secs(60))); // the clock keeps its start
        assert!(trap.adrift(t0 + ADRIFT_FOR));
        // a fight, a walk to a goal: wandering starts anew
        trap.busy();
        assert!(!trap.adrift(t0 + ADRIFT_FOR + Duration::from_secs(1)));
        assert!(trap.adrift(t0 + ADRIFT_FOR * 2 + Duration::from_secs(1)));
    }

    #[test]
    fn glides_as_far_down_as_the_flight_time_lasts() {
        // a full minute: 208 m, capped
        assert_eq!(glide_drop(60), WAY_OFF_GLIDE.0);
        // 48 s: (48 - 8) s at 4 m/s
        assert_eq!(glide_drop(48), 160.0);
        // nearly none left: the ordinary glide
        assert_eq!(glide_drop(10), GLIDE_LIMITS.0);
        assert_eq!(glide_drop(0), GLIDE_LIMITS.0);
    }

    #[test]
    fn return_on_the_ground_escape_otherwise() {
        assert_eq!(pick_escape(false, true, true), Some(RETURN_SKILL));
        assert_eq!(pick_escape(true, true, true), Some(ESCAPE_SKILL));
        assert_eq!(pick_escape(false, false, true), Some(ESCAPE_SKILL));
        assert_eq!(pick_escape(true, true, false), None);
        assert_eq!(pick_escape(false, false, false), None);
    }
}
