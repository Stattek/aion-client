//! Group instances (`--instances`): a party of bots gathers at the door, goes in together, comes
//! back to the start after deaths, gives a run up after too many wipes, and gets out again.
//! Bots in a party a player leads go where the player goes, whatever the switch says.
//!
//! Server (`PortalService.port`): an instance for 3 or 6 players takes a group; the first member
//! through the door makes the instance for the group's team id and every other member taking the
//! same portal lands in it. Entering counts against the instance's cooldown unless the group's
//! instance already has us (coming back in is free). Refusals come as system messages
//! (`MSG_*` below) or, from an NPC with a dialog, as page `NO_RIGHT`.
//! `PlayerReviveService.instanceRevive` (CM_REVIVE 6) revives at the instance's start with a
//! quarter of HP and MP. A member who leaves the group inside its instance is moved to the
//! instance's exit 30 s later (`PlayerLeavedEvent`): the way out of instances without an exit
//! portal in the data.
//!
//! Which quests take a party is `GameData::group_need`; the quest planner holds them back until
//! `Party::ready` (`Brain::held`), and `group.rs` recruits for the one `Brain::party_quest` names.

use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_proto::game::cm;
use aion_proto::game::sm::ServerPacket;
use tracing::{debug, info, warn};

use super::{Bot, Goal, State};
use crate::coord::COORD;
use crate::quests::{Hop, Location, Party, PARTY_MIN};
use crate::stats::Stats;

/// `STR_MSG_ENTER_ONLY_PARTY_DON`: the instance takes a group.
const MSG_PARTY_ONLY: u32 = 1390256;
/// `STR_MSG_CANNOT_MAKE_INSTANCE_COOL_TIME`: our entry cooldown for it still runs.
const MSG_COOLDOWN: u32 = 1400043;
/// `STR_MSG_CANT_INSTANCE_ENTER_LEVEL`.
const MSG_LEVEL: u32 = 1400179;
/// `STR_MSG_ENTER_ONLY_FORCE_DON`: it takes an alliance.
const MSG_ALLIANCE_ONLY: u32 = 1400544;
/// `DialogPage.NO_RIGHT`: the portal NPC's "you may not" page (quest, title, rank, race).
pub(super) const PAGE_NO_RIGHT: u16 = 27;

/// Members this close to the driver at the door are there.
const AT_THE_DOOR: f32 = 30.0;
/// The driver waits this long at the door for members still on their way.
const RALLY_WAIT: Duration = Duration::from_secs(3 * 60);
/// A door rally not looked at for this long is over (as COORD's).
const RALLY_STALE: Duration = Duration::from_secs(30);
/// A quest whose party didn't gather at the door waits this long.
const NO_PARTY_HOLD: Duration = Duration::from_secs(10 * 60);
/// A run is given up after this many wipes (everyone in the instance dead at once) …
const MAX_WIPES: u32 = 3;
/// … or after this long inside.
const RUN_LIMIT: Duration = Duration::from_secs(45 * 60);
/// The instance's quests wait this long after a run was given up.
const GIVEN_UP_HOLD: Duration = Duration::from_secs(60 * 60);
/// How long routes leave an instance out after its door refused us.
const COOLDOWN_HOLD: Duration = Duration::from_secs(15 * 60);
const NO_PARTY_REFUSED: Duration = Duration::from_secs(5 * 60);
const NO_RIGHT_HOLD: Duration = Duration::from_secs(60 * 60);
/// … when we were following a player (they may sort it out: mentor, another instance).
const FOLLOW_HOLD: Duration = Duration::from_secs(5 * 60);
/// `--instance-first`: with nothing to do inside, hunt there this long before walking out.
const FIRST_STAY: Duration = Duration::from_secs(10 * 60);

/// The members' instance entries (CM_INSTANCE_INFO) are asked for at most this often.
const ASK_ENTRIES_EVERY: Duration = Duration::from_secs(60);

/// What the driver does at an instance's door.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rally {
    Enter,
    Wait,
    GiveUp,
}

/// Whether to go in, given who is at the door: `present` and `expected` count the members who
/// could come in with us (not us). `shut_out`: members were left out of `expected` for having
/// no entry left; when the rest is too few there is nobody to wait for.
fn rally_decision(present: usize, expected: usize, waited: Duration, shut_out: bool) -> Rally {
    if present >= expected && present + 1 >= PARTY_MIN {
        Rally::Enter
    } else if shut_out && expected + 1 < PARTY_MIN {
        Rally::GiveUp
    } else if waited < RALLY_WAIT {
        Rally::Wait
    } else if present + 1 >= PARTY_MIN {
        Rally::Enter
    } else {
        Rally::GiveUp
    }
}

/// Why a door refused us, and for how long routes leave the instance out.
fn refusal(msg_id: u32) -> Option<(&'static str, Duration)> {
    match msg_id {
        MSG_PARTY_ONLY => Some(("it takes a group", NO_PARTY_REFUSED)),
        MSG_COOLDOWN => Some(("entry cooldown", COOLDOWN_HOLD)),
        MSG_LEVEL => Some(("level", NO_RIGHT_HOLD)),
        MSG_ALLIANCE_ONLY => Some(("it takes an alliance", NO_RIGHT_HOLD)),
        _ => None,
    }
}

/// The instance run we are on.
#[derive(Debug)]
struct Run {
    map: u32,
    since: Instant,
    wipes: u32,
    /// This death was counted (or wasn't a wipe).
    death_seen: bool,
    given_up: bool,
}

/// `--instance-first`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum First {
    No,
    /// Pick the nearest group instance of our level.
    Pick,
    /// Get a party and go there.
    Go(u32),
    /// Inside since.
    Inside(u32, Instant),
}

#[derive(Debug)]
pub(super) struct InstancePlan {
    /// `--instances`.
    enabled: bool,
    first: First,
    /// Waiting at the door of this instance since.
    rally: Option<(u32, Instant)>,
    /// When `rally` last ran: a rally not looked at for `RALLY_STALE` is over (TODO 34.30).
    rally_seen: Option<Instant>,
    run: Option<Run>,
    /// The map of the player we follow, last time we looked.
    leader_map: Option<u32>,
    /// We left the group to be moved out of the instance, at.
    left_to_get_out: Option<Instant>,
    /// When we last asked the server for the group's instance entries.
    asked_entries: Option<Instant>,
}

impl InstancePlan {
    pub(super) fn new(enabled: bool, first: bool) -> Self {
        Self { enabled, first: if first { First::Pick } else { First::No }, rally: None, rally_seen: None, run: None, leader_map: None, left_to_get_out: None, asked_entries: None }
    }

    /// The instance `--instance-first` sends us to, while we aren't in it.
    pub(super) fn first_target(&self) -> Option<u32> {
        match self.first {
            First::Go(map) => Some(map),
            _ => None,
        }
    }
}

impl Bot<'_> {
    fn group_instance(&self, map: u32) -> bool {
        self.brain.as_ref().is_some_and(|b| b.data().travel.group_instance(map))
    }

    /// In an instance a group shares (ours, if we got in).
    pub(super) fn in_group_instance(&self) -> bool {
        self.group_instance(self.world.world_id)
    }

    /// We or a member of our group are on an instance run, or the group gathers at a door.
    pub(super) fn party_run(&self) -> bool {
        let Some(g) = self.world.group.as_ref() else { return false };
        self.in_group_instance() || self.rallying() || COORD.rallying(g.id) || g.members.values().any(|m| m.online && self.group_instance(m.info.map_id))
    }

    /// Waiting at an instance's door now: the rally was looked at lately.
    pub(super) fn rallying(&self) -> bool {
        self.instance.rally.is_some() && self.instance.rally_seen.is_some_and(|t| t.elapsed() < RALLY_STALE)
    }

    /// In a group instance with the member we follow (the party's driver, or the player who
    /// leads us): we are not stranded there, whatever our own quests say.
    pub(super) fn with_guide_in_instance(&self) -> bool {
        let Some(g) = self.world.group.as_ref() else { return false };
        let guide = if self.player_led() { Some(g.leader) } else { self.guide };
        self.in_group_instance() && guide.and_then(|d| g.members.get(&d)).is_some_and(|m| m.online && m.info.map_id == self.world.world_id)
    }

    /// `--instance-first` got us into an instance we have no quest in: hunt there for a while.
    pub(super) fn staying_in_instance(&self) -> bool {
        matches!(self.instance.first, First::Inside(_, since) if since.elapsed() < FIRST_STAY)
    }

    /// Tells the quest planner what group we are in, and whether enough of it is with us.
    pub(super) fn sync_party(&mut self) {
        let size = 1 + self.world.group.as_ref().map_or(0, |g| g.members.values().filter(|m| m.online).count());
        let party = Party { size, player_led: self.player_led(), enabled: self.instance.enabled };
        let company = self.company();
        if let Some(b) = self.brain.as_mut() {
            if b.party() != party {
                debug!(?party, "party");
                b.set_party(party);
            }
            b.set_company(company);
        }
    }

    /// At a portal or teleporter we are about to take: go, or (the driver of a party of bots at
    /// the door of a group instance) wait for the members first.
    pub(super) fn rally(&mut self, object_id: u32, hop: Hop, quest: u32) -> Rally {
        let npc = self.world.npcs.get(&object_id).map(|n| n.info.template_id);
        let map = npc.and_then(|n| self.brain.as_ref()?.hop_map(n, hop)).filter(|m| self.group_instance(*m));
        let (Some(map), Some(g)) = (map, self.world.group.as_ref()) else {
            self.end_rally();
            return Rally::Enter;
        };
        // following someone, or members are inside already: just go
        if self.guide.is_some() || self.player_led() || g.members.values().any(|m| m.online && m.info.map_id == map) {
            self.end_rally();
            return Rally::Enter;
        }
        let gid = g.id;
        let elyos = self.race != aion_proto::game::types::Race::Asmodian;
        let here = self.world.position;
        let fits = |level: u8| self.brain.as_ref().is_some_and(|b| b.data().travel.instance_level_ok(map, elyos, level));
        // members with no entry left until the reset (nobody is inside yet, so it is an entry)
        let cooltime = self.brain.as_ref().and_then(|b| b.data().travel.instance_cooltime(map));
        let shut = |member: u32| cooltime.is_some_and(|c| self.world.entry_blocked(member, c).is_some());
        let could: Vec<_> = g.members.values().filter(|m| m.online && fits(m.info.level) && !COORD.away(gid, m.info.object_id)).collect();
        let shut_out: Vec<u32> = could.iter().map(|m| m.info.object_id).filter(|m| shut(*m)).collect();
        let expected: Vec<_> = could.into_iter().filter(|m| !shut_out.contains(&m.info.object_id)).collect();
        let present = expected.iter().filter(|m| m.info.hp > 0 && m.info.map_id == self.world.world_id && m.info.position.distance(&here) <= AT_THE_DOOR).count();
        let expected = expected.len();
        let now = Instant::now();
        // (a rally left for a while, for a fight or another goal, starts again on arrival)
        if !self.rallying() || self.instance.rally.is_none_or(|(m, _)| m != map) {
            info!(map, present, expected, no_entries_left = ?shut_out, "at the instance's door: waiting for the party");
            self.instance.rally = Some((map, now));
        }
        self.instance.rally_seen = Some(now);
        COORD.set_rally(gid, true);
        let waited = self.instance.rally.map_or(Duration::ZERO, |(_, t)| now.duration_since(t));
        let decision = rally_decision(present, expected, waited, !shut_out.is_empty());
        match decision {
            Rally::Wait => {}
            Rally::Enter => {
                info!(map, present, expected, waited_s = waited.as_secs(), "entering the instance");
                self.end_rally();
            }
            Rally::GiveUp => {
                warn!(map, present, expected, "the party didn't gather at the door");
                self.end_rally();
                if let Some(b) = self.brain.as_mut() {
                    if quest != 0 {
                        b.hold(quest, "no party at the door", NO_PARTY_HOLD);
                    }
                    for q in b.quests_in_instance(&self.world, map) {
                        b.hold(q, "no party at the door", NO_PARTY_HOLD);
                    }
                }
                if self.instance.first == First::Go(map) {
                    self.instance.first = First::No;
                }
            }
        }
        decision
    }

    fn end_rally(&mut self) {
        if self.instance.rally.take().is_some() {
            if let Some(g) = self.world.group.as_ref() {
                COORD.set_rally(g.id, false);
            }
        }
    }

    /// A system message while we ask a portal to take us: the door's refusals.
    pub(super) fn on_instance_message(&mut self, s: &Session, msg_id: u32) -> Result<(), ClientError> {
        if let Some((why, hold)) = refusal(msg_id) {
            let cooldown = msg_id == MSG_COOLDOWN;
            if cooldown && matches!(self.state, State::Hopping { .. }) {
                // our count was off (or never came): ask again
                self.instance.asked_entries = None;
                self.ask_entries(s)?;
            }
            self.door_refused(why, hold, cooldown);
        }
        Ok(())
    }

    /// Asks the server for the instance entries of everyone in the group (ours come at login,
    /// a member's only when they enter something while we are grouped).
    pub(super) fn ask_entries(&mut self, s: &Session) -> Result<(), ClientError> {
        if self.world.group.is_none() || self.instance.asked_entries.is_some_and(|t| t.elapsed() < ASK_ENTRIES_EVERY) {
            return Ok(());
        }
        self.instance.asked_entries = Some(Instant::now());
        s.send(cm::instance_info(1))
    }

    /// SM_INSTANCE_INFO: logs what it says about us (the world keeps it).
    pub(super) fn on_instance_info(&self, packet: &ServerPacket) {
        let ServerPacket::InstanceInfo { players, .. } = packet else { return };
        let Some(travel) = self.brain.as_ref().map(|b| &b.data().travel) else { return };
        for p in players.iter().filter(|p| p.object_id == self.world.me) {
            let used: Vec<_> = p.entries.iter().filter(|e| e.used > 0).map(|e| (travel.instance_of_cooltime(e.cooltime_id).unwrap_or(e.cooltime_id), e.used, e.max, e.seconds_left)).collect();
            debug!(instances = p.entries.len(), ?used, "instance entries (map, used, of, reset in s)");
            for e in p.entries.iter().filter(|e| e.max > 0 && e.used >= e.max && e.seconds_left > 0) {
                info!(map = travel.instance_of_cooltime(e.cooltime_id), used = e.used, of = e.max, reset_in_min = e.seconds_left / 60, "no entry left for this instance until the reset");
            }
        }
    }

    /// The portal we asked said no: routes leave its instance out for a while (shorter when we
    /// were following a player), and the bot looks for something else right away.
    pub(super) fn door_refused(&mut self, why: &str, hold: Duration, cooldown: bool) {
        let State::Hopping { object_id, hop, quest, .. } = self.state else { return };
        let npc = self.world.npcs.get(&object_id).map(|n| n.info.template_id);
        let Some(map) = npc.and_then(|n| self.brain.as_ref()?.hop_map(n, hop)).filter(|m| self.brain.as_ref().is_some_and(|b| b.data().travel.is_instance(*m))) else {
            return;
        };
        // an entry cooldown: until the reset, when the server told us when that is
        let known = self.brain.as_ref().and_then(|b| b.entry_blocked(&self.world, map)).filter(|_| cooldown);
        let hold = if self.player_led() { hold.min(FOLLOW_HOLD) } else { known.unwrap_or(hold) };
        warn!(map, quest, why, hold_s = hold.as_secs(), "the instance's door refused us");
        if let Some(b) = self.brain.as_mut() {
            b.refuse_instance(map, hold);
        }
        if self.instance.first == First::Go(map) {
            self.instance.first = First::No;
        }
        self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
    }

    /// Following a player: when they move to another map, what a door told us earlier may no
    /// longer hold.
    pub(super) fn leader_moved(&mut self, map: u32) {
        if self.instance.leader_map.replace(map) != Some(map) {
            if let Some(b) = self.brain.as_mut() {
                b.forget_refused_instances();
            }
        }
    }

    /// Every step: notices entering and leaving a group instance, counts wipes, gives a run up.
    pub(super) fn instance_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        // a party of bots plans with every member's instance entries: ask for the ones we lack
        if self.instance.enabled && self.world.group.as_ref().is_some_and(|g| g.members.values().any(|m| m.online && !self.world.instance_entries.contains_key(&m.info.object_id))) {
            self.ask_entries(s)?;
        }
        let map = self.world.world_id;
        let inside = self.in_group_instance();
        if !inside {
            if let Some(run) = self.instance.run.take() {
                info!(map = run.map, minutes = run.since.elapsed().as_secs() / 60, wipes = run.wipes, "out of the instance");
            }
            if let First::Inside(..) = self.instance.first {
                self.instance.first = First::No;
            }
            self.instance.left_to_get_out = None;
            return Ok(());
        }
        if self.instance.run.as_ref().is_none_or(|r| r.map != map) {
            let driving = self.guide.is_none() && !self.player_led();
            info!(map, driving, group = self.world.group.as_ref().map(|g| g.members.len() + 1), "in a group instance");
            if driving {
                Stats::inc(&self.stats.instance_runs);
            }
            self.instance.run = Some(Run { map, since: Instant::now(), wipes: 0, death_seen: false, given_up: false });
            if self.instance.first == First::Go(map) {
                self.instance.first = First::Inside(map, Instant::now());
            }
            self.end_rally();
        }
        let dead = matches!(self.state, State::Dead { .. });
        let others_alive = self.world.group.as_ref().is_some_and(|g| g.members.values().any(|m| m.online && m.info.map_id == map && m.info.hp > 0));
        let player_led = self.player_led();
        let gid = self.world.group.as_ref().map(|g| g.id);
        let Some(run) = self.instance.run.as_mut() else { return Ok(()) };
        if !dead {
            run.death_seen = false;
        } else if !run.death_seen && !others_alive {
            run.death_seen = true;
            run.wipes += 1;
            Stats::inc(&self.stats.instance_wipes);
            info!(map, wipes = run.wipes, "the party wiped");
        }
        // a player decides how long their run goes on
        if !player_led && !run.given_up && (run.wipes >= MAX_WIPES || run.since.elapsed() > RUN_LIMIT) {
            run.given_up = true;
            warn!(map, wipes = run.wipes, minutes = run.since.elapsed().as_secs() / 60, "giving the instance run up");
            if let Some(b) = self.brain.as_mut() {
                for q in b.quests_in_instance(&self.world, map) {
                    b.hold(q, "instance run given up", GIVEN_UP_HOLD);
                }
            }
        }
        // the group's run is over and this instance has no exit to walk to: out by leaving the
        // group, like the member who called it
        if !player_led && !dead && gid.is_some_and(|g| COORD.run_ended(g) == Some(map)) {
            self.leave_to_get_out(s)?;
        }
        Ok(())
    }

    /// Leaves the group so that the server moves us to the instance's exit (30 s later).
    pub(super) fn leave_to_get_out(&mut self, s: &Session) -> Result<(), ClientError> {
        if self.instance.left_to_get_out.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
            return Ok(());
        }
        info!(map = self.world.world_id, "no exit portal: leaving the group to be moved out of the instance");
        self.leave_party(s)?;
        self.instance.left_to_get_out = Some(Instant::now());
        Ok(())
    }

    /// Nothing left to do in this group instance (`choose_next` found no quest task for a
    /// while): walk to its exit portal, or without one leave the group to be moved out, telling
    /// the other bots of the group. Returns true when it took the turn. Not in a player's party
    /// (they decide when to leave) and not for other instances (those log out, see `STRANDED`).
    pub(super) fn leave_group_instance(&mut self, s: &Session) -> Result<bool, ClientError> {
        let map = self.world.world_id;
        if !self.in_group_instance() || self.player_led() {
            return Ok(false);
        }
        if self.staying_in_instance() {
            return Ok(false);
        }
        let Some(brain) = self.brain.take() else { return Ok(false) };
        let exit = brain.exit_of(map);
        let r = match exit {
            Some((npc, hop)) => {
                debug!(map, npc, "nothing left to do in the instance: walking to its exit");
                self.go(s, &brain, 0, npc, Location::Travel { npc, hop }, |object_id| (Goal::Hop { object_id, hop, quest: 0 }, 1.5))
            }
            None => Ok(false),
        };
        self.brain = Some(brain);
        if r? {
            return Ok(true);
        }
        if let Some(g) = self.world.group.as_ref() {
            COORD.end_run(g.id, map);
            self.leave_to_get_out(s)?;
            self.state = State::Idle { until: Instant::now() + Duration::from_secs(5) };
            return Ok(true);
        }
        Ok(false)
    }

    /// `--instance-first`: the first bot picks the nearest group instance of its level, and once
    /// it has a party goes there as if a quest sent it. Returns true when it took the turn.
    pub(super) fn instance_first_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        if self.instance.first == First::Pick {
            let Some(brain) = self.brain.as_ref() else { return Ok(false) };
            // (not before the first stats: level 0 fits no instance)
            if self.world.stats.level == 0 {
                return Ok(false);
            }
            match brain.instances_in_reach(&self.world).first() {
                Some(&(map, hops)) => {
                    info!(map, hops, level = self.world.stats.level, "--instance-first: going to this instance with a party");
                    self.instance.first = First::Go(map);
                }
                None => {
                    warn!(level = self.world.stats.level, "--instance-first: no group instance of our level in reach");
                    self.instance.first = First::No;
                }
            }
        }
        let First::Go(map) = self.instance.first else { return Ok(false) };
        // a party first (`group.rs` recruits for it), and we lead the way
        if self.guide.is_some() || !self.brain.as_ref().is_some_and(|b| b.party().ready()) {
            return Ok(false);
        }
        let Some(brain) = self.brain.take() else { return Ok(false) };
        let r = match brain.route_with_party(&self.world, &[map]) {
            Some((npc, hop)) => self.go(s, &brain, 0, npc, Location::Travel { npc, hop }, |object_id| (Goal::Hop { object_id, hop, quest: 0 }, 1.5)),
            None => Ok(false),
        };
        self.brain = Some(brain);
        let going = r?;
        if !going {
            warn!(map, "--instance-first: no way to the instance from here");
            self.instance.first = First::No;
        }
        Ok(going)
    }

    /// The instance we want a party for: `--instance-first`'s, or our party quest's.
    pub(super) fn party_goal(&self) -> Option<(Option<u32>, String)> {
        let brain = self.brain.as_ref()?;
        let map_name = |m: u32| brain.data().travel.maps.get(&m).map(|i| i.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| m.to_string());
        if let Some(map) = self.instance.first_target() {
            return Some((Some(map), map_name(map)));
        }
        // (or one behind elite guards, which takes more of us than we are)
        let (quest, instance) = brain.party_quest(&self.world).or_else(|| self.guards_quest().map(|q| (q, None)))?;
        // (the quest's name without its `[Group]` tag)
        let quest_name = || brain.name(quest).rsplit(']').next().unwrap_or_default().trim().to_string();
        Some((instance, instance.map_or_else(quest_name, map_name)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rally_at_the_door() {
        let s = Duration::from_secs;
        // everyone there: in (a pair is no party even then: wait for more, then give up)
        assert_eq!(rally_decision(5, 5, s(0), false), Rally::Enter);
        assert_eq!(rally_decision(2, 2, s(0), false), Rally::Enter);
        assert_eq!(rally_decision(1, 1, s(0), false), Rally::Wait);
        assert_eq!(rally_decision(1, 1, RALLY_WAIT, false), Rally::GiveUp);
        // some on their way: wait, then go with three or more of us
        assert_eq!(rally_decision(2, 5, s(60), false), Rally::Wait);
        assert_eq!(rally_decision(2, 5, RALLY_WAIT, false), Rally::Enter);
        assert_eq!(rally_decision(1, 5, RALLY_WAIT, false), Rally::GiveUp);
        assert_eq!(rally_decision(0, 0, RALLY_WAIT, false), Rally::GiveUp);
        // members without an entry left aren't waited for: with too few others, give up at once
        assert_eq!(rally_decision(1, 1, s(0), true), Rally::GiveUp);
        assert_eq!(rally_decision(1, 2, s(0), true), Rally::Wait);
        assert_eq!(rally_decision(2, 2, s(0), true), Rally::Enter);
    }

    #[test]
    fn door_refusals() {
        assert_eq!(refusal(MSG_COOLDOWN).map(|r| r.1), Some(COOLDOWN_HOLD));
        assert!(refusal(MSG_PARTY_ONLY).is_some() && refusal(MSG_LEVEL).is_some() && refusal(MSG_ALLIANCE_ONLY).is_some());
        assert_eq!(refusal(1300762), None);
    }
}
