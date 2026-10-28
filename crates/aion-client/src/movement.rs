//! Point-to-point movement the way a mouse-click move looks to the server: CM_MOVE
//! START_TO_POINT with the destination, position updates while running, CM_MOVE STOP on arrival.
//! Straight lines with linearly interpolated z (no geodata yet).

use std::time::{Duration, Instant};

use aion_proto::game::cm::{self, move_type};
use aion_proto::game::types::Position;

/// Default player run speed in m/s (server base movement speed).
pub const RUN_SPEED: f32 = 6.0;
/// Minimum gap between CM_MOVE updates (`Player_UpdateMovement` coalesces to 150 ms).
pub const UPDATE_INTERVAL: Duration = Duration::from_millis(1000);

#[derive(Debug, Clone)]
pub struct Mover {
    from: Position,
    to: Position,
    started: Instant,
    duration: Duration,
    last_update: Instant,
}

impl Mover {
    /// Starts a move from `from` to `to`. Returns the mover and the START packet.
    pub fn start(from: Position, mut to: Position, speed: f32) -> (Self, Vec<u8>) {
        let heading = from.heading_towards(&to);
        to.heading = heading;
        let mut start = from;
        start.heading = heading;
        let dist = from.distance(&to);
        let duration = Duration::from_secs_f32(dist / speed.max(0.5));
        let now = Instant::now();
        let packet = cm::move_packet(&start, move_type::START_TO_POINT, Some((to.x, to.y, to.z)));
        (Self { from: start, to, started: now, duration, last_update: now }, packet)
    }

    pub fn destination(&self) -> Position {
        self.to
    }

    /// Interpolated current position.
    pub fn position(&self) -> Position {
        let t = if self.duration.is_zero() {
            1.0
        } else {
            (self.started.elapsed().as_secs_f32() / self.duration.as_secs_f32()).min(1.0)
        };
        Position {
            x: self.from.x + (self.to.x - self.from.x) * t,
            y: self.from.y + (self.to.y - self.from.y) * t,
            z: self.from.z + (self.to.z - self.from.z) * t,
            heading: self.to.heading,
        }
    }

    pub fn arrived(&self) -> bool {
        self.started.elapsed() >= self.duration
    }

    /// Packet to send now, if any: the STOP on arrival, else a periodic position update.
    /// Returns `(packet, finished)`.
    pub fn tick(&mut self) -> (Option<Vec<u8>>, bool) {
        if self.arrived() {
            return (Some(cm::move_packet(&self.to, move_type::STOP, None)), true);
        }
        if self.last_update.elapsed() >= UPDATE_INTERVAL {
            self.last_update = Instant::now();
            return (Some(cm::move_packet(&self.position(), move_type::UPDATE_TO_POINT, None)), false);
        }
        (None, false)
    }

    /// Stops where we are now.
    pub fn stop_here(&self) -> (Position, Vec<u8>) {
        let p = self.position();
        (p, cm::move_packet(&p, move_type::STOP, None))
    }
}

/// A point `range` meters short of `target` on the line from `from`.
pub fn approach_point(from: &Position, target: &Position, range: f32) -> Position {
    let d = from.distance_2d(target);
    if d <= range {
        return *from;
    }
    let k = (d - range) / d;
    Position {
        x: from.x + (target.x - from.x) * k,
        y: from.y + (target.y - from.y) * k,
        z: from.z + (target.z - from.z) * k,
        heading: from.heading_towards(target),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approach_stops_short() {
        let a = Position { x: 0.0, y: 0.0, z: 0.0, heading: 0 };
        let b = Position { x: 10.0, y: 0.0, z: 0.0, heading: 0 };
        let p = approach_point(&a, &b, 2.0);
        assert!((p.x - 8.0).abs() < 1e-4);
        assert_eq!(a.heading_towards(&b), 0);
        let c = Position { x: 0.0, y: 10.0, z: 0.0, heading: 0 };
        assert_eq!(a.heading_towards(&c), 30);
    }
}
