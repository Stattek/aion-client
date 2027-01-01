//! Lifts between parts of a map no walk joins: Sanctum's upper hall, Eltnen's town (`aion_nav::lifts`,
//! TODO 66). 2025-12-25: 803 "no path" lines to the NPCs of that hall in one night.
//!
//! The server knows no lifts and takes the height we report, as long as we don't lose more than 10 m
//! between two moves (fall damage). When the platform is where isn't known, so we ride on our own
//! schedule: players may see us beside it. Our moves say nothing about the platform (`VEHICLE`):
//! its id comes from the client's files; `platform_seen` logs the ones players ride on.

use std::time::{Duration, Instant};

use aion_client::movement::{Mover, RUN_SPEED};
use aion_client::{ClientError, Session};
use aion_nav::{lifts, query::path_len, NavMap, Ride, RidePart};
use aion_proto::game::cm::{self, move_type};
use aion_proto::game::types::{Platform, Position};
use tracing::{debug, info};

use super::{Bot, Goal, State, FLIGHT_GAIN, FLIGHT_MIN_WALK};
use crate::stats::Stats;

/// Between two position reports on the way.
const REPORT_EVERY: Duration = Duration::from_millis(500);
/// A late report goes on from the last one by at most this, or the server sees a fall.
const LONGEST_STEP: Duration = Duration::from_millis(900);
/// So many rides within `RIDES_WITHIN` are going back and forth for nothing: no more until the first
/// are longer ago. (Errands upstairs and down again take a few.)
const MANY_RIDES: usize = 8;
const RIDES_WITHIN: Duration = Duration::from_secs(10 * 60);

/// So long after a ride for a talk nothing but that talk is begun (`lift_errand_step`).
const ERRAND_MAX: Duration = Duration::from_secs(120);

/// The talk we ride a lift for; `until` from the moment we are off it.
#[derive(Debug, Clone, Copy)]
pub(super) struct LiftErrand {
    quest: u32,
    map: u32,
    until: Option<Instant>,
}

fn position([x, y, z]: [f32; 3], heading: u8) -> Position {
    Position { x, y, z, heading }
}

impl Bot<'_> {
    /// The walk to a lift and the ride, when that is the way to `to`: nothing else walks there
    /// (`walk`: how far it is on foot), or it is a long way round.
    pub(super) fn lift_on_the_way(&mut self, nav: &NavMap, from: Position, to: Position, walk: Option<f32>, goal: &Goal) -> Option<(Vec<[f32; 3]>, Ride)> {
        let lifts = lifts(nav.map_id());
        if lifts.is_empty() || self.world.flying || !goal.on_foot() || matches!(goal, Goal::Wander | Goal::Leap { .. } | Goal::Lift { .. } | Goal::Siege { .. }) {
            return None;
        }
        // straight lines first: most walks pass no lift
        let least = |l: &aion_nav::Lift| (l.x - from.x).hypot(l.y - from.y) + (l.x - to.x).hypot(l.y - to.y);
        if walk.is_some_and(|w| w < FLIGHT_MIN_WALK || lifts.iter().all(|l| least(l) > w * FLIGHT_GAIN)) {
            return None;
        }
        let (path, ride, rest) = nav.find_lift([from.x, from.y, from.z], [to.x, to.y, to.z])?;
        let cost = path_len([from.x, from.y, from.z], &path) + ride.seconds() * RUN_SPEED + rest;
        if walk.is_some_and(|w| cost > w * FLIGHT_GAIN) || self.rode_enough() || self.route_blocked(from, &path) {
            return None;
        }
        // a flight transport that is much quicker (the quests' walks look for one next)
        if walk.is_none() && cost > FLIGHT_MIN_WALK && goal.detour_quest().is_some() && self.flight_detour(nav, from, to, Some(cost), None, goal.talks_to_npc()).is_some() {
            return None;
        }
        info!(?goal, from = ?ride.on, to = ?ride.off, walk = ?walk.map(|w| w as i32), cost = cost as i32, "taking a lift");
        Some((path, ride))
    }

    /// What the ride is for: a talk, or nothing that has to be done before all else.
    pub(super) fn note_lift_errand(&mut self, goal: &Goal) {
        self.lift_errand = match goal {
            Goal::Reach { quest, npc: Some(_) } | Goal::Talk { quest, .. } if *quest != 0 => Some(LiftErrand { quest: *quest, map: self.world.world_id, until: None }),
            _ => None,
        };
    }

    /// Off the lift: the talk we came for first, before a job, a meeting or the group's next quest (6 of 20 bots rode up to
    /// Sanctum's hall and straight down again, 2026-12-31). Not with a player leading us.
    pub(super) fn lift_errand_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let Some(LiftErrand { quest, map, until: Some(until) }) = self.lift_errand else { return Ok(false) };
        self.lift_errand = None;
        if Instant::now() >= until || map != self.world.world_id || self.player_led() {
            return Ok(false);
        }
        let Some(mut brain) = self.brain.take() else { return Ok(false) };
        let done = match brain.talk_at_hand(&self.world, quest) {
            Some(task) => self.do_task(s, &mut brain, task),
            None => Ok(false),
        };
        self.brain = Some(brain);
        let started = done?;
        if started {
            self.lift_errand = Some(LiftErrand { quest, map, until: Some(until) });
        }
        Ok(started)
    }

    fn rode_enough(&mut self) -> bool {
        self.lift_rides.retain(|t| t.elapsed() < RIDES_WITHIN);
        self.lift_rides.len() >= MANY_RIDES
    }

    /// Someone we follow is on a lift: to the floor they are nearer to, not into the shaft.
    pub(super) fn off_the_lift(&self, nav: &NavMap, to: Position) -> Position {
        let p = [to.x, to.y, to.z];
        let stop = lifts(nav.map_id()).iter().find(|l| l.carries(p)).and_then(|l| l.nearest_floor(nav, to.z));
        stop.map_or(to, |at| position(at, to.heading))
    }

    pub(super) fn walk_then_ride(&mut self, s: &Session, nav: &NavMap, from: Position, path: Vec<[f32; 3]>, ride: Ride, quest: Option<u32>) -> Result<(), ClientError> {
        self.trap.flew(Instant::now());
        if path_len([from.x, from.y, from.z], &path) < 0.5 {
            self.state = self.start_ride(s, ride)?;
            return Ok(());
        }
        let corners: Vec<Position> = path.into_iter().map(|p| position(p, 0)).collect();
        let (mover, packet) = Mover::start_path(from, &corners, self.speed_now(), |x, y, z| nav.ground_z(x, y, z));
        self.set_out(s, mover, packet, Goal::Lift { ride, quest })
    }

    /// Beside the shaft: onto the lift.
    pub(super) fn start_ride(&mut self, s: &Session, ride: Ride) -> Result<State, ClientError> {
        let now = Instant::now();
        self.lift_rides.push(now);
        info!(from = ?ride.from, to = ?ride.to, secs = ride.seconds() as u32, "riding a lift");
        self.ride_leg(s, ride.from, ride.on)?;
        Ok(State::Lifting { ride, part: RidePart::SteppingOn, secs: 0.0, last: now })
    }

    /// Sets out from `at` for `to` in a straight line.
    fn ride_leg(&mut self, s: &Session, at: [f32; 3], to: [f32; 3]) -> Result<(), ClientError> {
        let to = position(to, 0);
        let mut here = position(at, self.world.position.heading);
        // (straight up or down: no turning)
        if here.distance_2d(&to) > 0.5 {
            here.heading = here.heading_towards(&to);
        }
        self.world.position = here;
        s.send(cm::move_packet(&here, move_type::START_TO_POINT, Some((to.x, to.y, to.z))))?;
        Stats::inc(&self.stats.moves);
        Ok(())
    }

    pub(super) fn lift_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        let State::Lifting { ride, part, secs, last } = &mut self.state else { return Ok(()) };
        if last.elapsed() < REPORT_EVERY {
            return Ok(());
        }
        *secs += last.elapsed().min(LONGEST_STEP).as_secs_f32();
        *last = Instant::now();
        let ride = *ride;
        let (now_at, p) = ride.at(*secs);
        let new_leg = std::mem::replace(part, now_at) != now_at;
        let here = position(p, self.world.position.heading);
        if now_at == RidePart::Done {
            s.send(cm::move_packet(&here, move_type::STOP, None))?;
            self.home = here;
            debug!(at = ?here, "off the lift");
            if let Some(e) = &mut self.lift_errand {
                e.until = Some(Instant::now() + ERRAND_MAX);
            }
            self.state = State::Idle { until: Instant::now() + Duration::from_millis(400) };
        } else if new_leg {
            return self.ride_leg(s, p, ride.end_of(now_at));
        } else {
            s.send(cm::move_packet(&here, move_type::UPDATE_TO_POINT, None))?;
        }
        self.world.position = here;
        Ok(())
    }

    /// A player on a moving platform: which one, and where it is. What `lifts.txt` still lacks
    /// (stops, times, the platform's id) can be read off these lines.
    pub(super) fn platform_seen(&self, player: u32, at: Position, on: &Platform) {
        debug!(player, map = self.world.world_id, id = on.id, part = on.part, ?at, on_it = ?on.at, "a player on a platform");
    }
}
