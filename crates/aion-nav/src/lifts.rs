//! Lifts: platforms that carry players up and down a shaft between two pieces of navmesh no walk
//! joins (Sanctum's upper hall, Eltnen's town).
//!
//! The server doesn't know them: the client moves the platform and reports its own height, and the
//! server only counts a fall from the height lost between two moves (damage above 10 m). So a ride
//! is our own: onto the middle of the shaft, up or down at the lift's speed, off again. Where the
//! platform is just then isn't known here (`lifts.txt`).

use std::collections::HashMap;
use std::sync::LazyLock;

use crate::query::path_len;
use crate::NavMap;

/// Crossing between the shaft's middle and the floor around it (m/s, the running speed).
const STEP_SPEED: f32 = 6.0;
/// The floor around the shaft: looked for this far outside its edge.
const RIM: [f32; 3] = [1.0, 2.0, 3.0];

#[derive(Debug, Clone, PartialEq)]
pub struct Lift {
    pub name: String,
    /// The middle of the shaft.
    pub x: f32,
    pub y: f32,
    pub radius: f32,
    /// The heights of the floors it stops at.
    pub low: f32,
    pub high: f32,
    /// m/s
    pub speed: f32,
}

/// One ride, from the floor beside the shaft to the floor beside it at the other stop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ride {
    pub from: [f32; 3],
    /// The middle of the shaft at the first and at the last stop.
    pub on: [f32; 3],
    pub off: [f32; 3],
    pub to: [f32; 3],
    pub speed: f32,
}

/// Which part of a [`Ride`] we are on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RidePart {
    SteppingOn,
    Riding,
    SteppingOff,
    Done,
}

impl Ride {
    fn legs(&self) -> [([f32; 3], [f32; 3], f32); 3] {
        let secs = |a: [f32; 3], b: [f32; 3], v: f32| ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2) + (b[2] - a[2]).powi(2)).sqrt() / v;
        [
            (self.from, self.on, secs(self.from, self.on, STEP_SPEED)),
            (self.on, self.off, secs(self.on, self.off, self.speed)),
            (self.off, self.to, secs(self.off, self.to, STEP_SPEED)),
        ]
    }

    /// Where we are `secs` after setting out.
    pub fn at(&self, mut secs: f32) -> (RidePart, [f32; 3]) {
        for ((a, b, t), part) in self.legs().into_iter().zip([RidePart::SteppingOn, RidePart::Riding, RidePart::SteppingOff]) {
            if secs < t {
                let k = secs / t;
                return (part, [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k, a[2] + (b[2] - a[2]) * k]);
            }
            secs -= t;
        }
        (RidePart::Done, self.to)
    }

    /// Where `part` of the ride leads.
    pub fn end_of(&self, part: RidePart) -> [f32; 3] {
        match part {
            RidePart::SteppingOn => self.on,
            RidePart::Riding => self.off,
            RidePart::SteppingOff | RidePart::Done => self.to,
        }
    }

    /// Seconds from the floor to the floor.
    pub fn seconds(&self) -> f32 {
        self.legs().iter().map(|l| l.2).sum()
    }
}

impl Lift {
    /// Inside the shaft, between its floors (someone riding).
    pub fn carries(&self, p: [f32; 3]) -> bool {
        (p[0] - self.x).hypot(p[1] - self.y) <= self.radius && p[2] > self.low + 2.0 && p[2] < self.high - 2.0
    }

    /// A spot beside the shaft on the floor nearer to someone at height `z` in it.
    pub fn nearest_floor(&self, nav: &NavMap, z: f32) -> Option<[f32; 3]> {
        let floor = if z - self.low < self.high - z { self.low } else { self.high };
        self.rim(nav, floor, [self.x, self.y, floor]).first().copied()
    }

    /// The floor beside the shaft at height `z`, nearest to `near` first.
    fn rim(&self, nav: &NavMap, z: f32, near: [f32; 3]) -> Vec<[f32; 3]> {
        let mut out: Vec<[f32; 3]> = (0..12)
            .filter_map(|i| {
                let (sin, cos) = (i as f32 * std::f32::consts::TAU / 12.0).sin_cos();
                RIM.iter().find_map(|gap| {
                    let r = self.radius + gap;
                    nav.snap([self.x + r * cos, self.y + r * sin, z]).filter(|p| (p[2] - z).abs() < 1.5 && (p[0] - self.x).hypot(p[1] - self.y) > self.radius)
                })
            })
            .collect();
        let d = |p: &[f32; 3]| (p[0] - near[0]).hypot(p[1] - near[1]);
        out.sort_by(|a, b| d(a).total_cmp(&d(b)));
        out
    }

    /// The way from `from` to `to` with this lift: the walk to it, the ride and how far the walk
    /// from there is.
    fn way(&self, nav: &NavMap, from: [f32; 3], to: [f32; 3]) -> Option<(Vec<[f32; 3]>, Ride, f32)> {
        [(self.low, self.high), (self.high, self.low)].into_iter().find_map(|(a, b)| {
            // (four sides each: a pillar may stand on one)
            let (path, start) = self.rim(nav, a, from).into_iter().take(4).find_map(|p| Some((nav.find_path(from, p)?, p)))?;
            let (rest, end) = self.rim(nav, b, to).into_iter().take(4).find_map(|p| Some((path_len(p, &nav.find_path(p, to)?), p)))?;
            let ride = Ride { from: start, on: [self.x, self.y, a], off: [self.x, self.y, b], to: end, speed: self.speed };
            Some((path, ride, rest))
        })
    }
}

fn parse(text: &str) -> HashMap<u32, Vec<Lift>> {
    let mut out: HashMap<u32, Vec<Lift>> = HashMap::new();
    for line in text.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
        let f: Vec<&str> = line.split_whitespace().collect();
        let n: Vec<f32> = f.iter().skip(1).take(6).filter_map(|v| v.parse().ok()).collect();
        if let (Some(map), &[x, y, radius, low, high, speed]) = (f.first().and_then(|v| v.parse().ok()), n.as_slice()) {
            out.entry(map).or_default().push(Lift { name: f[7..].join(" "), x, y, radius, low, high, speed });
        }
    }
    out
}

static LIFTS: LazyLock<HashMap<u32, Vec<Lift>>> = LazyLock::new(|| parse(include_str!("../lifts.txt")));

/// The lifts of a map.
pub fn lifts(map_id: u32) -> &'static [Lift] {
    LIFTS.get(&map_id).map_or(&[], Vec::as_slice)
}

impl NavMap {
    /// A lift that joins `from` and `to`: the walk to it, the ride, and the length of the walk after
    /// it. The shortest way when there are several.
    pub fn find_lift(&self, from: [f32; 3], to: [f32; 3]) -> Option<(Vec<[f32; 3]>, Ride, f32)> {
        let total = |(path, ride, rest): &(Vec<[f32; 3]>, Ride, f32)| path_len(from, path) + ride.seconds() * STEP_SPEED + rest;
        lifts(self.map_id()).iter().filter_map(|l| l.way(self, from, to)).min_by(|a, b| total(a).total_cmp(&total(b)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NavFile;

    #[test]
    fn the_file_is_read() {
        let lines = include_str!("../lifts.txt").lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()).count();
        assert_eq!(LIFTS.values().map(Vec::len).sum::<usize>(), lines);
        for l in LIFTS.values().flatten() {
            assert!(l.high > l.low + 5.0 && l.radius > 1.0 && l.speed > 1.0 && !l.name.is_empty(), "{l:?}");
        }
    }

    /// Every part in turn, and never 10 m of height between two reports half a second apart (the
    /// server would call that a fall).
    #[test]
    fn a_ride_down() {
        let ride = Ride { from: [6.0, 0.0, 215.0], on: [0.0, 0.0, 215.0], off: [0.0; 3], to: [0.0, 6.0, 0.0], speed: 8.0 };
        assert_eq!(ride.at(0.5), (RidePart::SteppingOn, [3.0, 0.0, 215.0]));
        assert_eq!(ride.at(2.0), (RidePart::Riding, [0.0, 0.0, 207.0]));
        assert_eq!(ride.at(ride.seconds() - 0.5).0, RidePart::SteppingOff);
        assert_eq!(ride.at(ride.seconds() + 0.1), (RidePart::Done, [0.0, 6.0, 0.0]));
        let steps = (ride.seconds() * 2.0) as usize + 2;
        assert!((1..steps).all(|i| ride.at(i as f32 * 0.5 - 0.5).1[2] - ride.at(i as f32 * 0.5).1[2] < 9.0));
    }

    /// Needs the built navmeshes; skipped without them.
    #[test]
    fn lifts_join_what_no_walk_does() {
        let nav = |map: u32| {
            let path = NavFile::path(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav"), map);
            path.is_file().then(|| NavMap::new(NavFile::read(&path).unwrap()))
        };
        for (map, lifts) in LIFTS.iter() {
            let Some(nav) = nav(*map) else {
                eprintln!("no navmesh of {map}, skipping");
                continue;
            };
            for l in lifts {
                let (low, high) = (l.rim(&nav, l.low, [l.x, l.y, l.low])[0], l.rim(&nav, l.high, [l.x, l.y, l.high])[0]);
                assert!(nav.find_path(low, high).is_none(), "{}: a walk joins the floors", l.name);
                for (from, to) in [(low, high), (high, low)] {
                    let (_, ride, _) = nav.find_lift(from, to).unwrap_or_else(|| panic!("{}: no ride", l.name));
                    assert!((ride.from[2] - from[2]).abs() < 2.0 && (ride.to[2] - to[2]).abs() < 2.0, "{ride:?}");
                }
            }
        }
        // from Sanctum's hall to Fasimedes, and back
        let Some(nav) = nav(110010000) else { return };
        let hall = [1843.9, 1539.2, 590.2];
        let npcs = [
            [1876.29, 1511.2, 812.675],
            [1878.26, 1513.74, 812.675],
            [1856.5, 1500.79, 805.5178],
            [1856.42, 1521.3, 805.5178],
            [1880.06, 1506.87, 805.518],
            [1879.99, 1515.26, 805.518],
            [1867.6, 1526.85, 805.5178],
            [1867.6, 1494.21, 805.5178],
        ];
        for npc in npcs {
            assert!(nav.find_path(hall, npc).is_none());
            assert!(nav.find_lift(hall, npc).is_some() && nav.find_lift(npc, hall).is_some(), "{npc:?}");
        }
        // no lift to somewhere it doesn't go
        assert!(nav.find_lift(hall, [1741.0, 2059.0, 518.0]).is_none());
    }
}
