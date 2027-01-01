//! The way to another map, one teleporter or portal after the other (`Bot::travel_towards`), for
//! sieges and for following. One out of reach from where we stand, or that doesn't take us, is left
//! out for a while and the next way taken. In the siege of 2026-12-24 25 bots gave up at the first,
//! mostly a portal in the air on their map, with the capital's teleporter still open to them; in the
//! next one 19 bots in a player's alliance asked for such a portal 661 times.

use std::time::{Duration, Instant};

use aion_client::world::World;
use aion_client::{ClientError, Session};
use aion_proto::game::types::Position;
use tracing::{debug, info};

use super::{Bot, Goal};
use crate::quests::{Brain, Hop, Location};

/// This many tries at one teleporter or portal, for this long, without getting `STALL_NEAR` away:
/// it doesn't take us (509 flew up to Altgard's portal and landed again 127 times).
const STALL_TRIES: u32 = 8;
const STALL_FOR: Duration = Duration::from_secs(60);
const STALL_NEAR: f32 = 60.0;
/// One out of reach is left out this long: we may stand elsewhere by then.
const CLOSED_FOR: Duration = Duration::from_secs(5 * 60);

/// Tries at one teleporter or portal from about one place.
#[derive(Debug)]
struct Stall {
    way: (u32, Hop),
    at: Position,
    since: Instant,
    tries: u32,
}

/// The teleporters and portals out of reach on the way to a map.
#[derive(Debug, Default)]
pub(super) struct Ways {
    to: Option<u32>,
    closed: Vec<((u32, Hop), Instant)>,
    stall: Option<Stall>,
}

impl Ways {
    /// All open again (we died: we come back elsewhere).
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    /// Those left out on the way to `map`. (A new goal opens them all. A map change on the way
    /// doesn't: the shortest way from there may lead back to the one out of reach.)
    fn closed(&mut self, map: u32, now: Instant) -> Vec<(u32, Hop)> {
        if self.to != Some(map) {
            self.clear();
            self.to = Some(map);
        }
        self.closed.retain(|(_, t)| now.duration_since(*t) < CLOSED_FOR);
        self.closed.iter().map(|(w, _)| *w).collect()
    }

    fn close(&mut self, way: (u32, Hop), now: Instant) {
        self.closed.push((way, now));
        self.stall = None;
    }

    /// Counts a try at `way`; true when we have been at it in one place for too long.
    fn stalled(&mut self, way: (u32, Hop), at: Position, now: Instant) -> bool {
        match self.stall.as_mut().filter(|st| st.way == way && st.at.distance(&at) <= STALL_NEAR) {
            Some(st) => {
                st.tries += 1;
                st.tries >= STALL_TRIES && now.duration_since(st.since) >= STALL_FOR
            }
            None => {
                self.stall = Some(Stall { way, at, since: now, tries: 1 });
                false
            }
        }
    }

    /// The try just counted only waited for its turn to search for a way: no try.
    fn waited(&mut self) {
        if let Some(st) = self.stall.as_mut() {
            st.tries = st.tries.saturating_sub(1);
        }
    }
}

/// What came of `Bot::travel_towards`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Trip {
    Going,
    /// There is a way, too dangerous for now.
    Dangerous,
    /// None at all, or (`closed`) every one is out of reach.
    NoWay { closed: bool },
}

impl Bot<'_> {
    /// One teleport or portal towards `map`: the first of `route` (which leaves out those it is
    /// given) that we can get to.
    pub(super) fn travel_towards(
        &mut self,
        s: &Session,
        brain: &Brain,
        map: u32,
        route: impl Fn(&World, &[(u32, Hop)]) -> Option<(u32, Hop)>,
    ) -> Result<Trip, ClientError> {
        loop {
            let now = Instant::now();
            let closed = self.ways.closed(map, now);
            let Some((npc, hop)) = route(&self.world, &closed) else {
                return Ok(Trip::NoWay { closed: !closed.is_empty() });
            };
            if !self.ways.stalled((npc, hop), self.world.position, now) {
                debug!(map, npc, ?hop, from = self.world.world_id, "travelling to another map");
                if self.go(s, brain, 0, npc, Location::Travel { npc, hop }, |object_id| (Goal::Hop { object_id, hop, quest: 0 }, 1.5))? {
                    if self.waits_for_turn() {
                        self.ways.waited();
                    }
                    return Ok(Trip::Going);
                }
                if self.dares.refused {
                    return Ok(Trip::Dangerous);
                }
            }
            info!(npc, ?hop, map = self.world.world_id, "that teleporter or portal is out of reach, trying another way");
            self.ways.close((npc, hop), now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORTAL: (u32, Hop) = (730064, Hop::Portal { dialog: None });

    fn p(x: f32) -> Position {
        Position { x, y: 0.0, z: 0.0, heading: 0 }
    }

    #[test]
    fn closed_for_a_while() {
        let t = Instant::now();
        let mut w = Ways::default();
        assert!(w.closed(1, t).is_empty());
        w.close(PORTAL, t);
        assert_eq!(w.closed(1, t + Duration::from_secs(60)), vec![PORTAL]);
        assert!(w.closed(1, t + CLOSED_FOR).is_empty(), "nothing is shut for good");
        w.close(PORTAL, t);
        assert!(w.closed(2, t).is_empty(), "the leader is on another map now");
        w.close(PORTAL, t);
        w.clear();
        assert!(w.closed(2, t).is_empty(), "after a death");
    }

    #[test]
    fn a_portal_that_does_not_take_us() {
        let t = Instant::now();
        let mut w = Ways::default();
        // tried every 10 s in one place: given up at the eighth, not before a minute
        for i in 0..7 {
            assert!(!w.stalled(PORTAL, p(0.0), t + Duration::from_secs(10 * i)), "{i}");
        }
        assert!(w.stalled(PORTAL, p(5.0), t + Duration::from_secs(70)));
        // waiting for our turn to search for the way there is no try
        let mut w = Ways::default();
        for i in 0..40 {
            assert!(!w.stalled(PORTAL, p(0.0), t + Duration::from_secs(5 * i)), "{i}");
            w.waited();
        }
        // on a long walk to it, stopped by fights: getting on
        let mut w = Ways::default();
        for i in 0..20 {
            assert!(!w.stalled(PORTAL, p(100.0 * i as f32), t + Duration::from_secs(20 * i)));
        }
    }
}
