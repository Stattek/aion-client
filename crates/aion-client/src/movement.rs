//! Movement the way mouse-click moves look to the server: CM_MOVE START_TO_POINT with the
//! destination, position updates while running, CM_MOVE STOP on arrival. A path with corners
//! (from a navmesh) is walked as one click per corner. Without ground heights the z between
//! corners is interpolated linearly.

use std::time::{Duration, Instant};

use aion_proto::game::cm::{self, move_type};
use aion_proto::game::types::Position;

/// Default player run speed in m/s (server base movement speed).
pub const RUN_SPEED: f32 = 6.0;
/// Usual gap between CM_MOVE updates (`Player_UpdateMovement` coalesces to 150 ms).
pub const UPDATE_INTERVAL: Duration = Duration::from_millis(1000);
/// The shortest gap between them (`Player_UpdateMovement`).
pub const MIN_UPDATE_INTERVAL: Duration = Duration::from_millis(150);
/// The client tells of a speed change on the way only above this (m/s, 0x1001ccc5); its next update tells the rest.
const SPEED_TOLD: f32 = 0.3;
/// Spacing of the ground-height samples between corners.
const SAMPLE_STEP: f32 = 2.0;

#[derive(Debug, Clone)]
pub struct Mover {
    /// The path from the start, with ground samples between the corners.
    points: Vec<Position>,
    /// Distance along `points` up to each point.
    along: Vec<f32>,
    /// Indices into `points` of the corners (the last one is the destination).
    corners: Vec<usize>,
    /// Corner currently walked towards.
    leg: usize,
    /// Never faster than this (an escort, whose NPC has to keep up).
    limit: Option<f32>,
    /// 0: held where we are, nothing is sent.
    speed: f32,
    /// The speed at our last START.
    told: f32,
    /// How far along the path we were at `since`; at `speed` from then on.
    walked: f32,
    since: Instant,
    last_update: Instant,
    /// Gap between position updates.
    update_every: Duration,
    /// Moving our summon, not ourselves: CM_SUMMON_MOVE with its object id instead of CM_MOVE.
    summon: Option<u32>,
}

impl Mover {
    /// Starts a straight move from `from` to `to`. Returns the mover and the START packet.
    pub fn start(from: Position, to: Position, speed: f32) -> (Self, Vec<u8>) {
        Self::start_path(from, &[to], speed, |_, _, _| None)
    }

    /// Starts walking through `corners` (the last is the destination). `ground(x, y, z)` gives
    /// the ground height near `z`, used every couple of meters so reported positions follow
    /// the terrain.
    pub fn start_path(from: Position, corners: &[Position], speed: f32, ground: impl Fn(f32, f32, f32) -> Option<f32>) -> (Self, Vec<u8>) {
        Self::start_path_of(None, from, corners, speed, ground)
    }

    /// `start_path` for our summon `summon` (its packets are CM_SUMMON_MOVE).
    pub fn start_summon(summon: u32, from: Position, corners: &[Position], speed: f32, ground: impl Fn(f32, f32, f32) -> Option<f32>) -> (Self, Vec<u8>) {
        Self::start_path_of(Some(summon), from, corners, speed, ground)
    }

    fn start_path_of(summon: Option<u32>, from: Position, corners: &[Position], speed: f32, ground: impl Fn(f32, f32, f32) -> Option<f32>) -> (Self, Vec<u8>) {
        // no corners: a move to where we stand (indexing `corners` below would panic, TODO 34.23)
        if corners.is_empty() {
            return Self::start_path_of(summon, from, &[from], speed, ground);
        }
        let mut points = vec![from];
        let mut along = vec![0.0];
        let mut corner_idx = Vec::with_capacity(corners.len());
        let mut prev = from;
        for &c in corners {
            let d = prev.distance_2d(&c);
            let n = (d / SAMPLE_STEP).ceil() as usize;
            for k in 1..n {
                let t = k as f32 / n as f32;
                let (x, y) = (prev.x + (c.x - prev.x) * t, prev.y + (c.y - prev.y) * t);
                // The ground is looked for near the last sample, not near the straight line between
                // the corners: on a long leg over a rise or a dip that line runs well inside or above
                // the ground (11 m under the Verteron Citadel floor), out of the ground lookup's
                // reach, and a bot stopping there was left off the navmesh for good. Without ground
                // here, head straight from the last sample for the corner.
                let last = points[points.len() - 1];
                let towards = last.z + (c.z - last.z) / (n - k + 1) as f32;
                let z = ground(x, y, last.z).or_else(|| ground(x, y, towards)).unwrap_or(towards);
                points.push(Position { x, y, z, heading: 0 });
            }
            points.push(c);
            corner_idx.push(points.len() - 1);
            prev = c;
        }
        for i in 1..points.len() {
            along.push(along[i - 1] + points[i - 1].distance(&points[i]));
        }
        let now = Instant::now();
        let speed = speed.max(0.0);
        let mut mover = Self { points, along, corners: corner_idx, leg: 0, limit: None, speed, told: speed, walked: 0.0, since: now, last_update: now, update_every: UPDATE_INTERVAL, summon };
        let packet = mover.leg_packet(from);
        (mover, packet)
    }

    /// START_TO_POINT from `here` towards the current corner.
    fn leg_packet(&mut self, mut here: Position) -> Vec<u8> {
        let to = self.points[self.corners[self.leg]];
        here.heading = here.heading_towards(&to);
        self.told = self.speed;
        self.packet(&here, move_type::START_TO_POINT, Some((to.x, to.y, to.z)))
    }

    fn packet(&self, pos: &Position, move_type: u8, dest: Option<(f32, f32, f32)>) -> Vec<u8> {
        match self.summon {
            Some(id) => cm::summon_move(id, pos, move_type, dest),
            None => cm::move_packet(pos, move_type, dest),
        }
    }

    pub fn destination(&self) -> Position {
        let mut d = *self.points.last().unwrap();
        let prev = self.points[self.points.len().saturating_sub(2)];
        if self.points.len() > 1 {
            d.heading = prev.heading_towards(&d);
        }
        d
    }

    pub fn limit(&self) -> Option<f32> {
        self.limit
    }

    /// From the start on no faster than `limit`.
    pub fn limited(mut self, limit: Option<f32>) -> Self {
        self.limit = limit;
        self.speed = limit.map_or(self.speed, |l| self.speed.min(l));
        self.told = self.speed;
        self
    }

    /// Held where we are: the server gave us no speed, or a root, stun, … keeps us.
    pub fn paused(&self) -> bool {
        self.speed == 0.0
    }

    pub fn speed(&self) -> f32 {
        self.speed
    }

    /// Goes on at another speed (a slow came or went) from where we are now. Returns the packet for it: a
    /// STOP when we can't go on (0), else a new START from here if it is much of a change. (The client's START
    /// has a direction; ours the next corner, like all our walks: uphill the server takes one with a direction
    /// for a jump.)
    pub fn set_speed(&mut self, speed: f32) -> Option<Vec<u8>> {
        let speed = self.limit.map_or(speed, |l| speed.min(l)).max(0.0);
        if (speed - self.speed).abs() < 1e-4 {
            return None;
        }
        let d = self.travelled();
        (self.walked, self.since, self.speed) = (d, Instant::now(), speed);
        if d >= self.total() {
            return None; // (there: `tick` sends the STOP)
        }
        let here = self.position_at(d);
        if speed == 0.0 {
            self.told = 0.0;
            return Some(self.packet(&here, move_type::STOP, None));
        }
        if (speed - self.told).abs() <= SPEED_TOLD && self.told > 0.0 {
            return None;
        }
        self.last_update = Instant::now();
        self.leg = self.leg_at(d);
        Some(self.leg_packet(here))
    }

    fn leg_at(&self, d: f32) -> usize {
        self.corners.iter().position(|&c| self.along[c] > d).unwrap_or(self.corners.len() - 1)
    }

    /// Tells the server where we are this often (not under `MIN_UPDATE_INTERVAL`): it knows only
    /// our last CM_MOVE, up to 6 m behind us at the usual gap.
    pub fn set_update_interval(&mut self, every: Duration) {
        self.update_every = every.max(MIN_UPDATE_INTERVAL);
    }

    fn total(&self) -> f32 {
        *self.along.last().unwrap()
    }

    fn travelled(&self) -> f32 {
        (self.walked + self.since.elapsed().as_secs_f32() * self.speed).min(self.total())
    }

    /// Position after walking `d` meters along the path.
    fn position_at(&self, d: f32) -> Position {
        if self.points.len() == 1 || d >= self.total() {
            return self.destination();
        }
        let i = self.along.partition_point(|&a| a <= d).clamp(1, self.points.len() - 1);
        let (a, b) = (self.points[i - 1], self.points[i]);
        let seg = self.along[i] - self.along[i - 1];
        let t = if seg > 0.0 { (d - self.along[i - 1]) / seg } else { 1.0 };
        let corner = self.points[self.corners[self.corners.partition_point(|&c| c < i).min(self.corners.len() - 1)]];
        Position {
            x: a.x + (b.x - a.x) * t,
            y: a.y + (b.y - a.y) * t,
            z: a.z + (b.z - a.z) * t,
            heading: a.heading_towards(&corner),
        }
    }

    /// Interpolated current position.
    pub fn position(&self) -> Position {
        self.position_at(self.travelled())
    }

    /// Where the path will be `d` meters further on (the destination past its end).
    pub fn ahead(&self, d: f32) -> Position {
        self.position_at(self.travelled() + d)
    }

    /// Metres still to go.
    pub fn left(&self) -> f32 {
        self.total() - self.travelled()
    }

    pub fn arrived(&self) -> bool {
        self.travelled() >= self.total()
    }

    /// Packet to send now, if any: the STOP on arrival, a new START when a corner is passed,
    /// else a periodic position update. Returns `(packet, finished)`.
    pub fn tick(&mut self) -> (Option<Vec<u8>>, bool) {
        if self.arrived() {
            return (Some(self.packet(&self.destination(), move_type::STOP, None)), true);
        }
        if self.paused() {
            return (None, false);
        }
        let d = self.travelled();
        let leg = self.leg_at(d);
        if leg != self.leg {
            self.leg = leg;
            self.last_update = Instant::now();
            let here = self.position_at(d);
            return (Some(self.leg_packet(here)), false);
        }
        if self.last_update.elapsed() >= self.update_every {
            self.last_update = Instant::now();
            return (Some(self.packet(&self.position(), move_type::UPDATE_TO_POINT, None)), false);
        }
        (None, false)
    }

    /// Stops where we are now.
    pub fn stop_here(&self) -> (Position, Vec<u8>) {
        let p = self.position();
        (p, self.packet(&p, move_type::STOP, None))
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

    /// No corners: no panic, and we are there at once (TODO 34.23).
    #[test]
    fn empty_path_is_already_there() {
        let a = Position { x: 5.0, y: 5.0, z: 1.0, heading: 0 };
        let (mut m, _) = Mover::start_path(a, &[], 6.0, |_, _, _| None);
        let _ = m.tick();
        assert!(m.arrived());
    }

    #[test]
    fn path_follows_corners_and_ground() {
        // ground rises 1 m per meter of x
        let p = |x: f32, y: f32| Position { x, y, z: x, heading: 0 };
        let (m, _) = Mover::start_path(p(0.0, 0.0), &[p(10.0, 0.0), p(10.0, 10.0)], 6.0, |x, _, _| Some(x));
        assert_eq!(m.corners.len(), 2);
        assert!((m.total() - (10f32.hypot(10.0) + 10.0)).abs() < 0.5, "{}", m.total());
        let mid = m.position_at(m.along[m.corners[0]] / 2.0);
        assert!((mid.x - 5.0).abs() < 0.01 && (mid.z - 5.0).abs() < 0.01, "{mid:?}");
        assert_eq!(mid.heading, 0, "facing the first corner");
        let second = m.position_at(m.along[m.corners[0]] + 5.0);
        assert!((second.y - 5.0).abs() < 0.01 && second.heading == 30, "{second:?}");
        assert_eq!(m.position_at(1e9).y, 10.0);
    }

    #[test]
    fn long_leg_follows_ground_far_from_the_straight_line() {
        // Verteron Citadel: one 188 m leg from z 139.8 down to z 124.6, while the floor in between
        // ramps up to 145. The ground lookup (like the navmesh's) only answers within 4 m of the
        // height asked about.
        let ramp = |_x: f32, y: f32, near: f32| {
            let g = if y > 2060.0 { 139.8 + (2107.8 - y) * 0.11 } else if y >= 1960.0 { 145.0 } else { 145.0 - (1960.0 - y) * 0.5 };
            Some(g).filter(|g: &f32| (g - near).abs() <= 4.0)
        };
        let p = |y: f32, z: f32| Position { x: 1315.0, y, z, heading: 0 };
        let (m, _) = Mover::start_path(p(2107.8, 139.8), &[p(1920.0, 124.6)], 6.0, ramp);
        let mid = m.points.iter().find(|q| (q.y - 2011.0).abs() < 1.0).unwrap();
        assert!((mid.z - 145.0).abs() < 0.01, "on the floor, not inside it: {mid:?}");
        assert!(m.points.iter().all(|q| q.z >= 124.0 && q.z <= 145.01), "{:?}", m.points);
        // a lookup that never finds ground: straight on for the corner, as before
        let (m, _) = Mover::start_path(p(2107.8, 139.8), &[p(1920.0, 124.6)], 6.0, |_, _, _| None);
        let mid = m.points[m.points.len() / 2];
        assert!((mid.z - 132.2).abs() < 0.5, "{mid:?}");
    }

    #[test]
    fn speed_change_keeps_the_distance_walked() {
        let from = Position { x: 0.0, y: 0.0, z: 0.0, heading: 0 };
        let to = Position { x: 100.0, y: 0.0, z: 0.0, heading: 0 };
        let (mut m, _) = Mover::start(from, to, 6.0);
        m.since -= Duration::from_secs(2);
        for speed in [3.0, 0.6, 12.0] {
            let before = m.position().x;
            assert!(m.set_speed(speed).is_some() && m.set_speed(speed).is_none(), "said once");
            assert!((m.position().x - before).abs() < 0.05, "{} vs {before}", m.position().x);
            assert_eq!(m.speed(), speed);
        }
    }

    /// Small changes are walked at once but told only when they add up.
    #[test]
    fn small_changes_are_not_told() {
        let to = Position { x: 100.0, y: 0.0, z: 0.0, heading: 0 };
        let (mut m, _) = Mover::start(Position::default(), to, 6.0);
        assert!(m.set_speed(6.2).is_none() && m.speed() == 6.2);
        assert!(m.set_speed(6.4).is_some() && m.speed() == 6.4);
    }

    /// Rooted: a STOP, then nothing, and on from the same place; rooted at the start too.
    #[test]
    fn held_on_the_way() {
        let from = Position { x: 0.0, y: 0.0, z: 0.0, heading: 0 };
        let to = Position { x: 100.0, y: 0.0, z: 0.0, heading: 0 };
        let (mut m, _) = Mover::start(from, to, 6.0);
        m.since -= Duration::from_secs(2);
        assert_eq!(m.set_speed(0.0), Some(m.stop_here().1));
        let at = m.position().x;
        m.since -= Duration::from_secs(5);
        m.last_update -= Duration::from_secs(5);
        assert!(m.paused() && m.tick() == (None, false) && m.position().x == at);
        assert!(m.set_speed(6.0).is_some() && (m.position().x - at).abs() < 0.05);
        let (mut m, _) = Mover::start(from, to, 0.0);
        m.since -= Duration::from_secs(5);
        assert!(m.tick() == (None, false) && m.position().x == 0.0);
    }

    /// An escort isn't left behind by a speed buff, and a slow counts for it too.
    #[test]
    fn no_faster_than_the_limit() {
        let to = Position { x: 100.0, y: 0.0, z: 0.0, heading: 0 };
        let (m, _) = Mover::start(Position::default(), to, 6.0);
        let mut m = m.limited(Some(3.5));
        assert_eq!(m.speed(), 3.5);
        assert!(m.set_speed(12.0).is_none() && m.speed() == 3.5);
        assert!(m.set_speed(2.0).is_some() && m.speed() == 2.0);
    }

    #[test]
    fn updates_as_often_as_asked() {
        let from = Position { x: 0.0, y: 0.0, z: 0.0, heading: 0 };
        let to = Position { x: 100.0, y: 0.0, z: 0.0, heading: 0 };
        let (mut m, _) = Mover::start(from, to, 6.0);
        m.last_update -= Duration::from_millis(200);
        assert!(m.tick().0.is_none(), "once a second");
        m.set_update_interval(Duration::from_millis(1));
        assert_eq!(m.update_every, MIN_UPDATE_INTERVAL);
        assert!(m.tick().0.is_some());
        assert!(m.tick().0.is_none(), "not twice within the gap");
    }

    #[test]
    fn straight_move_is_one_leg() {
        let from = Position { x: 0.0, y: 0.0, z: 0.0, heading: 0 };
        let to = Position { x: 3.0, y: 4.0, z: 2.0, heading: 0 };
        let (m, _) = Mover::start(from, to, 6.0);
        assert_eq!(m.corners.len(), 1);
        let half = m.position_at(m.total() / 2.0);
        assert!((half.z - 1.0).abs() < 0.01);
    }
}
