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

use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_proto::game::cm;
use tracing::{debug, info};

use super::{path_threat, Bot, State};
use crate::stats::Stats;

pub(super) const RETURN_SKILL: u16 = 243;
pub(super) const ESCAPE_SKILL: u16 = 302;
/// No way out found for this long: cast.
const TRAPPED_FOR: Duration = Duration::from_secs(5 * 60);
/// After a cast that didn't take us away (or with both on cooldown), look again this much later.
const RETRY_AFTER: Duration = Duration::from_secs(60);
/// The bound obelisk this close on the same map: Return would put us where we are.
const BIND_HERE: f32 = 30.0;
/// Waited past the cast time for the teleport before giving up on a cast.
const CAST_SLACK: Duration = Duration::from_secs(5);
/// Flights or leaps in a row without a walk found afterwards: where they lead is no way out
/// either (hopping between ledges). One alone isn't suspicious: the next walk usually follows.
const HOPS_TO_TRAP: u8 = 2;

#[derive(Debug, Default)]
pub(super) struct Trap {
    /// Since when no goal that leads elsewhere has found a path.
    since: Option<Instant>,
    /// Flights and leaps since the last way out.
    hops: u8,
    tried_at: Option<Instant>,
    /// A Return cast didn't take us away (the server thinks we fly): Escape next time.
    return_failed: bool,
    /// "Can't cast" logged since the last way out.
    logged: bool,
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
        self.hops = 0;
        self.return_failed = false;
        self.logged = false;
    }

    fn due(&self, now: Instant) -> bool {
        if self.tried_at.is_some_and(|t| now.duration_since(t) < RETRY_AFTER) {
            return false;
        }
        self.test || self.since.is_some_and(|t| now.duration_since(t) >= TRAPPED_FOR)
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
    /// Trapped for long enough: cast Return or Escape. True when a cast started.
    pub(super) fn escape_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let now = Instant::now();
        if !self.trap.due(now) {
            return Ok(false);
        }
        // instances: the stranded logic leaves them (CM_INSTANCE_LEAVE, then a relog)
        if self.travel.as_ref().is_some_and(|t| t.data.travel.is_instance(self.world.world_id)) {
            return Ok(false);
        }
        let at = self.world.position;
        if let Some((map, bind)) = self.world.bind_point {
            if map == self.world.world_id && bind.distance(&at) <= BIND_HERE {
                self.cant_escape(now, "the bound obelisk is right here");
                return Ok(false);
            }
        }
        let Some(book) = self.skills.as_ref() else { return Ok(false) };
        let flying = self.world.flying || self.trap.return_failed;
        let Some(skill) = pick_escape(flying, book.ready_to_cast(RETURN_SKILL), book.ready_to_cast(ESCAPE_SKILL)) else {
            self.cant_escape(now, "Return and Escape not ready");
            return Ok(false);
        };
        let cast = Duration::from_millis(book.cast_ms(skill).unwrap_or(20_000) as u64);
        self.stop_moving(s)?;
        info!(skill, name = if skill == RETURN_SKILL { "Return" } else { "Escape" }, map = self.world.world_id, ?at, bind = ?self.world.bind_point, "no way out: casting");
        s.send(cm::cast_spell(skill, 1, self.world.me, 0))?;
        self.trap.tried(now);
        self.state = State::Returning { skill, until: now + cast + CAST_SLACK };
        Ok(true)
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
        self.trap.cleared();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn return_on_the_ground_escape_otherwise() {
        assert_eq!(pick_escape(false, true, true), Some(RETURN_SKILL));
        assert_eq!(pick_escape(true, true, true), Some(ESCAPE_SKILL));
        assert_eq!(pick_escape(false, false, true), Some(ESCAPE_SKILL));
        assert_eq!(pick_escape(true, true, false), None);
        assert_eq!(pick_escape(false, false, false), None);
    }
}
