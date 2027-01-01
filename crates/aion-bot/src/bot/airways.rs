//! Getting across open air (the Abyss): a route of flights from island to island.
//!
//! One flight lasts as long as the flight time (60 s at first), so a goal farther off is flown
//! to in hops: land, wait for the flight time to come back, take off again. The islands of
//! Reshanta don't lie on straight lines, so the hops are searched (A*) over landing spots all
//! over the map (`NavMap::landing_spots`), each leg a flight `plan_air_route_with` accepts: inside
//! the fly area, within a full flight time, and clear of what is in the sky ([`Sky`]): walls and
//! rock, the gates of a fortress while they stand, and the shield of one that isn't ours (the
//! server kills who touches one), and the flame shell round Reshanta's core ([`through_core`]).
//! A teleporter or flight transport on the island we stand on is another way to start: the search
//! begins at its landing as well, with what it takes to get there as a head start to make up for.
//! With no way from there either, the trip goes to one that starts on another island first.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use aion_nav::{NavMap, Walls};
use aion_proto::game::types::Position;
use tracing::info;

use super::bags::KINAH;
use super::search::{searching, shut_on_foot, InVain, Search, Shut, SHUT};
use super::{plan_air_route_with, AirRoute, Bot, BASE_FLY_TIME, FLY_REUSE, FP_MARGIN, RUN_SPEED};
use crate::quests::Flight;

/// Landing spots: one per box of this many meters (horizontal, height) with navmesh in it.
const SPOT_CELL: f32 = 40.0;
const SPOT_CELL_Z: f32 = 30.0;
/// Index cell of the spots.
const GRID: f32 = 128.0;
/// Flight time comes back at 1 per 2 s on the ground: a second flown costs three.
const REGEN_FACTOR: f32 = 3.0;
/// A search gives up after going on from this many nodes, or checking this many flights (the way from
/// Primum to Siel's fortresses (1131, 1132) at the slowest takes 140 and 6,000).
const MAX_EXPANSIONS: usize = 1000;
const MAX_FLIGHTS: usize = 12_000;
/// Before that the way is looked at from its other end: the ground flights lead from to the goal, up to this
/// many places and flights. Runs it out before that, the goal is cut off, and the search from here would
/// only find that out after all its flights (Reshanta's agents' islet, 2026-12-25: 712 m from any ground).
const BACK_NODES: usize = 24;
const BACK_FLIGHTS: usize = 400;
/// What is left counts for more than it can cost at best: ways up to this much longer than the shortest
/// (1 % in the test's), for a tenth of the flights to check.
const GREED: f32 = 1.25;
/// A landing spot is free this far up (as high as the first choice of a flight climbs), and what has
/// nothing over it this far is under no roof (the hall of 1141 is 30 m high).
const CLIMB: f32 = 25.0;
const ROOF: f32 = 60.0;
/// Whether one can land somewhere: tried from this many of the landing spots nearest, at most this far off.
const LANDS_FROM: usize = 40;
const LANDS_WITHIN: f32 = 120.0;
/// From (or to) a place under a roof one walks to open ground at most this far off, of the nearest this many.
const ROOF_WALK: f32 = 150.0;
const ROOF_SPOTS: usize = 12;
/// Dialog, animation and loading of a teleport, in seconds.
const TELEPORT_SECS: f32 = 15.0;
/// From where a teleport ends one walks at most this far to the next flight transport (a straight line).
const NEXT_RIDE: f32 = 60.0;
/// A plan is followed while we are this close to where its last hop should have landed us.
const ON_PLAN: f32 = 20.0;

/// Reshanta's core, "the Eye": a shell of flame that kills whoever passes through it, in or out, of either race
/// and siege or not (`PassByMaterialService`: material 16, skill 12054; inside it and out one is safe). In the
/// server's geodata it is the mesh `na_ab_lmark_col_01a.cgf`, a sphere of 28 sides with a ring every 1/28 turn,
/// open at the top: the last ring (radius, height) is the rim of the only way in and out. 2026-12-27/28: 512,
/// 516, 525, 554 and 560 died within 3 m of where their flight met it, and nobody on the 72 flights near it
/// that didn't. The zones CORE and CORE2 there (r = 650, 450) only limit items.
pub(super) const CORE_MAP: u32 = 400010000;
const CORE: [f32; 3] = [2140.104, 1925.5823, 2303.9];
const CORE_RADIUS: f32 = 600.8;
const CORE_SIDES: usize = 28;
const CORE_RIM: (f32, f32) = (122.2, 2897.3);
/// The hole is full of rock but for a few shafts down to the fortress: these, from the middle, have 10 m of room on every
/// side (`the_shafts_of_the_core`). Flown into at one of the heights above, and left below at one of the others, when
/// what hangs there allows.
const CORE_SHAFTS: [(f32, f32); 3] = [(-20.0, 0.0), (20.0, 20.0), (20.0, -10.0)];
const CORE_ABOVE: [f32; 2] = [2945.0, 3000.0];
const CORE_BELOW: [f32; 3] = [2600.0, 2500.0, 2420.0];
/// And from there straight to the goal (0), or to this far above it first.
const CORE_INSIDE: [f32; 2] = [0.0, 70.0];
/// The rocks at the hole that the flights through it start from or end on: this many, so near it; and with how many of
/// them a whole trip is looked for.
const CORE_ROCKS: usize = 80;
const CORE_ROCKS_WITHIN: f32 = 400.0;
const CORE_TRIES: usize = 4;
/// The flight from such a rock to where the bots gather at the fortress inside (1011), in metres: 724 and 738 to its
/// two gates (`abyss_landings_to_the_upper_fortresses`), with something to spare for who stands on the nearest one.
const CORE_FLIGHT: f32 = 785.0;

static CORE_SHELL: LazyLock<aion_nav::Shield> = LazyLock::new(|| {
    let step = std::f32::consts::TAU / CORE_SIDES as f32;
    // the rings (radius, height) from the bottom up
    let mut rings: Vec<(f32, f32)> = (0..CORE_SIDES / 2 - 1)
        .map(|i| i as f32 * step - std::f32::consts::FRAC_PI_2)
        .map(|a| (CORE_RADIUS * a.cos(), CORE[2] + CORE_RADIUS * a.sin()))
        .collect();
    rings.push(CORE_RIM);
    let corner = |(r, z): (f32, f32), side: usize| {
        let a = (side % CORE_SIDES) as f32 * step;
        [CORE[0] + r * a.cos(), CORE[1] + r * a.sin(), z]
    };
    let mut triangles = Vec::new();
    for pair in rings.windows(2) {
        for side in 0..CORE_SIDES {
            let (a, b) = (corner(pair[0], side), corner(pair[0], side + 1));
            let (c, d) = (corner(pair[1], side + 1), corner(pair[1], side));
            triangles.extend([[a, b, c], [a, c, d]]);
        }
    }
    aion_nav::Shield::new(triangles)
});

/// Whether a straight flight from `a` to `b` in Reshanta goes through the shell round the core. (The distances
/// first: most flights are nowhere near it. Its sides lie 593 to 606 m from the middle.)
pub(super) fn through_core(a: [f32; 3], b: [f32; 3]) -> bool {
    if dist(a, CORE).max(dist(b, CORE)) < CORE_RADIUS - 10.0 {
        return false;
    }
    let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let along: f32 = (0..3).map(|i| (CORE[i] - a[i]) * d[i]).sum();
    let k = (along / (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).max(0.01)).clamp(0.0, 1.0);
    let nearest = [a[0] + d[0] * k, a[1] + d[1] * k, a[2] + d[2] * k];
    dist(nearest, CORE) < CORE_RADIUS + 10.0 && CORE_SHELL.crossed_by(a, b)
}

/// Inside the core's shell (in Reshanta).
fn in_core(p: [f32; 3]) -> bool {
    dist(p, CORE) < CORE_RADIUS - 5.0
}

/// The ways through the hole at the top of the core's shell, for a flight into it or out of it: over one of its
/// shafts, down it, and on to `to` (the other way round going out). Without the ends; none when both are on the same side.
pub(super) fn core_ways(from: [f32; 3], to: [f32; 3]) -> Vec<Vec<[f32; 3]>> {
    let (within, outside) = match (in_core(from), in_core(to)) {
        (false, true) => (to, from),
        (true, false) => (from, to),
        _ => return Vec::new(),
    };
    let mut ways = Vec::new();
    for (dx, dy) in CORE_SHAFTS {
        let shaft = |z: f32| [CORE[0] + dx, CORE[1] + dy, z];
        for above in CORE_ABOVE {
            // (from below the top: up first)
            let up = (outside[2] < above).then_some([outside[0], outside[1], above]);
            for below in CORE_BELOW {
                for h in CORE_INSIDE {
                    let over = (h > 0.0).then_some([within[0], within[1], within[2] + h]);
                    let way: Vec<[f32; 3]> = up.into_iter().chain([shaft(above), shaft(below)]).chain(over).collect();
                    ways.push(if in_core(to) { way } else { way.into_iter().rev().collect() });
                }
            }
        }
    }
    ways
}

/// What a flight has to stay clear of.
pub(super) struct Sky<'a> {
    /// The fortress shields that kill us.
    pub shields: Vec<&'a aion_nav::Shield>,
    /// `None` without the server's geodata.
    pub walls: Option<&'a Walls>,
    /// The fortress gates that stand (their `static_id`).
    pub gates: Vec<u32>,
    /// On Reshanta: the shell round its core.
    pub core: bool,
}

impl Sky<'_> {
    /// Whether nothing is in the way of a straight flight from `a` to `b`.
    pub(super) fn clear(&self, a: [f32; 3], b: [f32; 3]) -> bool {
        !(self.core && through_core(a, b)) && !self.walls.is_some_and(|w| w.in_the_way(a, b, &self.gates)) && self.shields.iter().all(|s| !s.crossed_by(a, b))
    }
}

/// Whether one can climb `up` m from the ground at `p`: not under a roof, or in a hollow of the rock (of
/// Reshanta's landing spots of old 12 % were, and flights left them through the stone).
fn open_above(walls: Option<&Walls>, p: [f32; 3], up: f32) -> bool {
    walls.is_none_or(|w| !w.in_the_way([p[0], p[1], p[2] + 1.0], [p[0], p[1], p[2] + up], &[]))
}

/// The landing spots of a map.
#[derive(Debug, Default)]
pub(super) struct AirGraph {
    nodes: Vec<[f32; 3]>,
    cells: HashMap<(i32, i32), Vec<u32>>,
}

impl AirGraph {
    pub(super) fn new(nodes: Vec<[f32; 3]>) -> Self {
        let mut cells: HashMap<(i32, i32), Vec<u32>> = HashMap::new();
        for (i, n) in nodes.iter().enumerate() {
            cells.entry(Self::cell(n[0], n[1])).or_default().push(i as u32);
        }
        Self { nodes, cells }
    }

    pub(super) fn len(&self) -> usize {
        self.nodes.len()
    }

    fn cell(x: f32, y: f32) -> (i32, i32) {
        ((x / GRID).floor() as i32, (y / GRID).floor() as i32)
    }

    /// The spot nearest to `p` (3D) that is `ok`.
    fn nearest(&self, p: [f32; 3], ok: impl Fn(&[f32; 3]) -> bool) -> Option<[f32; 3]> {
        let d = |n: &[f32; 3]| (n[0] - p[0]).powi(2) + (n[1] - p[1]).powi(2) + (n[2] - p[2]).powi(2);
        let mut best: Option<[f32; 3]> = None;
        for n in &self.nodes {
            if best.is_none_or(|b| d(n) < d(&b)) && ok(n) {
                best = Some(*n);
            }
        }
        best
    }

    /// Whether the search from the other end finds the goal cut off: no flight to it, or only from ground
    /// that none of `starts` and no other ground leads to.
    fn cut_off(&self, starts: &[([f32; 3], f32)], to: [f32; 3], reach: f32, flight: &impl Fn([f32; 3], [f32; 3]) -> Option<f32>) -> Option<NoTrip> {
        let mut found: Vec<u32> = Vec::new();
        let mut ends = vec![to];
        let mut flights = 0;
        while let Some(end) = ends.pop() {
            for (start, _) in starts.iter().filter(|(s, _)| dist(*s, end) <= reach) {
                flights += 1;
                if flight(*start, end).is_some() {
                    return None;
                }
            }
            for i in self.near(end, reach) {
                if found.contains(&i) {
                    continue;
                }
                if found.len() >= BACK_NODES || flights >= BACK_FLIGHTS {
                    return None;
                }
                flights += 1;
                if flight(self.nodes[i as usize], end).is_some() {
                    found.push(i);
                    ends.push(self.nodes[i as usize]);
                }
            }
        }
        Some(NoTrip::CutOff { spots: found.len(), flights })
    }

    /// The spots within `reach` of `p`, the nearest first.
    fn nearest_first(&self, p: [f32; 3], reach: f32) -> Vec<[f32; 3]> {
        let mut spots: Vec<[f32; 3]> = self.near(p, reach).into_iter().map(|i| self.nodes[i as usize]).collect();
        spots.sort_by(|a, b| dist(*a, p).total_cmp(&dist(*b, p)));
        spots
    }

    /// The spots within `reach` of `p` (3D).
    fn near(&self, p: [f32; 3], reach: f32) -> Vec<u32> {
        let (x0, y0) = Self::cell(p[0] - reach, p[1] - reach);
        let (x1, y1) = Self::cell(p[0] + reach, p[1] + reach);
        let mut out = Vec::new();
        for x in x0..=x1 {
            for y in y0..=y1 {
                for &i in self.cells.get(&(x, y)).into_iter().flatten() {
                    if dist(self.nodes[i as usize], p) <= reach {
                        out.push(i);
                    }
                }
            }
        }
        out
    }
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// A way found: which start it leaves from, the landings in order (the last is the goal), and
/// what it takes in seconds (the start's head start included).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Trip {
    pub start: usize,
    pub stops: Vec<[f32; 3]>,
    pub secs: f32,
}

/// Why there is no [`Trip`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum NoTrip {
    /// Only so many landing spots lead to the goal, and nothing leads to them.
    CutOff { spots: usize, flights: usize },
    /// Every place that can be got to from here is known, and the goal isn't among them.
    NoEdges { places: usize, flights: usize },
    /// Given up: `MAX_EXPANSIONS` places looked on from.
    TooManyPlaces { flights: usize },
    /// Given up: `MAX_FLIGHTS` flights checked.
    TooManyFlights { places: usize },
    /// The goal is under a roof, and no walk leads out from there.
    UnderRoof,
}

impl NoTrip {
    /// Whether it may be due to where we are, not to the goal alone.
    fn about_here(self) -> bool {
        !matches!(self, NoTrip::CutOff { .. } | NoTrip::UnderRoof)
    }

    /// Whether no flight at all leaves where we stand, whatever the goal.
    fn nowhere(self) -> bool {
        matches!(self, NoTrip::NoEdges { places: 1, .. })
    }
}

/// A way to `node`: flown from `prev`, or (`flown` false) a flight from there still to be checked, with
/// the least it can cost.
#[derive(PartialEq)]
struct Open {
    f: f32,
    g: f32,
    node: usize,
    prev: usize,
    flown: bool,
}

impl Eq for Open {}

impl Ord for Open {
    fn cmp(&self, o: &Self) -> Ordering {
        o.f.total_cmp(&self.f).then(o.node.cmp(&self.node))
    }
}

impl PartialOrd for Open {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// A quick chain of flights to `to` from one of `starts` (a position and the seconds it
/// takes to get there first). `flight(a, b)`: the seconds in the air of a flight from `a` to
/// `b`, `None` when there is none; `reach`: no flight spans more; `speed`: for the estimate of
/// what is left. A hop costs its flight, the wait for the flight time it used, and `per_hop`.
/// Checking a flight is what takes time: each only when its turn comes.
pub(super) fn plan_trip(
    graph: &AirGraph,
    starts: &[([f32; 3], f32)],
    to: [f32; 3],
    reach: f32,
    speed: f32,
    per_hop: f32,
    flight: impl Fn([f32; 3], [f32; 3]) -> Option<f32>,
) -> Result<Trip, NoTrip> {
    if let Some(why) = graph.cut_off(starts, to, reach, &flight) {
        return Err(why);
    }
    let n = graph.nodes.len();
    // node ids: spots, then the goal, then the starts
    let goal = n;
    let pos = |i: usize| if i < n { graph.nodes[i] } else if i == goal { to } else { starts[i - n - 1].0 };
    // (the least a flight of `d` meters costs)
    let least = |d: f32| d / speed.max(0.1) * REGEN_FACTOR;
    let h = |i: usize| {
        let d = dist(pos(i), to);
        GREED * (least(d) + per_hop * (d / reach.max(0.1)).ceil())
    };
    // how we got to a node, and the cheapest flight to it known
    let mut done: HashMap<usize, (f32, usize)> = HashMap::new();
    let mut known: HashMap<usize, f32> = HashMap::new();
    let mut open = BinaryHeap::new();
    for (i, (_, head)) in starts.iter().enumerate() {
        let id = n + 1 + i;
        open.push(Open { f: head + h(id), g: *head, node: id, prev: id, flown: true });
    }
    let mut checked = 0;
    while let Some(Open { g, node, prev, flown, .. }) = open.pop() {
        if done.contains_key(&node) {
            continue;
        }
        if !flown {
            if known.get(&node).is_some_and(|k| *k <= g) {
                continue;
            }
            checked += 1;
            if checked > MAX_FLIGHTS {
                return Err(NoTrip::TooManyFlights { places: done.len() });
            }
            let Some(secs) = flight(pos(prev), pos(node)) else { continue };
            let g = done[&prev].0 + secs * REGEN_FACTOR + per_hop;
            if known.get(&node).is_none_or(|k| g < *k) {
                known.insert(node, g);
                open.push(Open { f: g + h(node), g, node, prev, flown: true });
            }
            continue;
        }
        done.insert(node, (g, prev));
        if node == goal {
            let mut stops = Vec::new();
            let mut at = goal;
            while at <= goal {
                stops.push(pos(at));
                at = done[&at].1;
            }
            stops.reverse();
            return Ok(Trip { start: at - n - 1, stops, secs: g });
        }
        if done.len() > MAX_EXPANSIONS {
            return Err(NoTrip::TooManyPlaces { flights: checked });
        }
        let here = pos(node);
        let mut next: Vec<usize> = graph.near(here, reach).into_iter().map(|i| i as usize).collect();
        if dist(here, to) <= reach {
            next.push(goal);
        }
        for m in next.into_iter().filter(|m| !done.contains_key(m)) {
            let g = g + least(dist(here, pos(m))) + per_hop;
            if known.get(&m).is_none_or(|k| g < *k) {
                open.push(Open { f: g + h(m), g, node: m, prev: node, flown: false });
            }
        }
    }
    Err(NoTrip::NoEdges { places: done.len(), flights: checked })
}

/// `plan_trip` with the game's flights: inside the fly area of `map`, within a full flight time
/// `max_fp` at `speed`, every leg `clear` ([`Sky::clear`]).
#[allow(clippy::too_many_arguments)]
pub(super) fn plan_flights(
    t: &aion_data::TravelData,
    map: u32,
    graph: &AirGraph,
    clear: impl Fn([f32; 3], [f32; 3]) -> bool,
    starts: &[([f32; 3], f32)],
    to: [f32; 3],
    max_fp: u32,
    speed: f32,
) -> Result<Trip, NoTrip> {
    let flight = |a: [f32; 3], b: [f32; 3]| match plan_air_route_with(t, map, at(a), at(b), max_fp, max_fp, speed, &clear) {
        Some(AirRoute::Go(c)) => Some(aion_nav::query::path_len(a, &c.iter().map(|p| xyz(*p)).collect::<Vec<_>>()) / speed),
        _ => None,
    };
    let reach = (max_fp as f32 - FP_MARGIN) * speed;
    let trip = |starts: &[([f32; 3], f32)], to: [f32; 3]| plan_trip(graph, starts, to, reach, speed, FLY_REUSE.as_secs_f32(), flight);
    let all_in = starts.iter().all(|(p, _)| in_core(*p));
    if map != CORE_MAP || starts.is_empty() || all_in == in_core(to) || (in_core(to) && starts.iter().any(|(p, _)| in_core(*p))) {
        return trip(starts, to);
    }
    // into the core, or out of it: by a rock at the hole, and that flight is the one to find first. (Searched for like
    // any other, all the rocks round the shell come first, and none of them leads in.)
    let per_hop = |secs: f32| secs * REGEN_FACTOR + FLY_REUSE.as_secs_f32();
    let mouth = [CORE[0], CORE[1], CORE_ABOVE[0]];
    let rocks = || graph.nearest_first(mouth, CORE_ROCKS_WITHIN).into_iter().filter(|s| !in_core(*s)).take(CORE_ROCKS);
    let mut why = NoTrip::NoEdges { places: 0, flights: 0 };
    if in_core(to) {
        let mut last: Vec<([f32; 3], f32)> = rocks().filter_map(|s| Some((s, flight(s, to)?))).collect();
        last.sort_by(|a, b| a.1.total_cmp(&b.1));
        for (rock, secs) in spread(last) {
            match trip(starts, rock) {
                Ok(mut t) => {
                    t.stops.push(to);
                    t.secs += per_hop(secs);
                    return Ok(t);
                }
                // (given up: from the next rock it would be the same)
                Err(e @ (NoTrip::TooManyFlights { .. } | NoTrip::TooManyPlaces { .. })) => return Err(e),
                Err(e) => why = e,
            }
        }
    } else {
        for (i, (from, head)) in starts.iter().enumerate() {
            let mut first: Vec<([f32; 3], f32)> = rocks().filter_map(|s| Some((s, flight(*from, s)?))).collect();
            first.sort_by(|a, b| a.1.total_cmp(&b.1));
            for (rock, secs) in spread(first) {
                match trip(&[(rock, head + per_hop(secs))], to) {
                    Ok(mut t) => {
                        t.stops.insert(0, rock);
                        t.start = i;
                        return Ok(t);
                    }
                    // (given up: from the next rock it would be the same)
                    Err(e @ (NoTrip::TooManyFlights { .. } | NoTrip::TooManyPlaces { .. })) => return Err(e),
                    Err(e) => why = e,
                }
            }
        }
    }
    Err(why)
}

/// The first few of `rocks` that aren't next to each other.
fn spread(rocks: Vec<([f32; 3], f32)>) -> Vec<([f32; 3], f32)> {
    let mut out: Vec<([f32; 3], f32)> = Vec::new();
    for r in rocks {
        if out.len() < CORE_TRIES && out.iter().all(|o| dist(o.0, r.0) > 40.0) {
            out.push(r);
        }
    }
    out
}

/// The landing spots by map, built from the navmesh the first time a bot needs them.
static GRAPHS: LazyLock<Mutex<HashMap<u32, Arc<AirGraph>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// The landing spots on the map that one can also climb from.
fn open_spots(nav: &NavMap) -> Vec<[f32; 3]> {
    nav.landing_spots(SPOT_CELL, SPOT_CELL_Z, |p| open_above(nav.walls(), p, CLIMB))
}

pub(super) fn graph_of(nav: &NavMap) -> Arc<AirGraph> {
    let mut graphs = GRAPHS.lock().unwrap();
    graphs
        .entry(nav.map_id())
        .or_insert_with(|| {
            let g = AirGraph::new(open_spots(nav));
            info!(map = nav.map_id(), spots = g.len(), "landing spots for island hopping");
            Arc::new(g)
        })
        .clone()
}

/// The next thing to do on a way through the air.
pub(super) enum AirStep {
    /// Fly to this landing (or wait for the flight time first).
    Fly(Position, AirRoute),
    /// Take this teleport or flight transport first.
    Ride(Flight),
    /// Not looked for yet: others search (`Bot::wait_for_turn`).
    Wait,
}

/// The trip we are on: its goal and the landings still ahead.
#[derive(Debug, Default)]
pub(super) struct AirPlan {
    to: Option<Position>,
    ahead: Vec<Position>,
    /// Where the hop we last took lands.
    landing: Option<Position>,
    /// Flight time from wind serums the plan counts on: 0 when it does without.
    extra: u32,
    /// Our searches that found no way.
    pub(super) in_vain: InVain,
    /// The last search found that no flight at all leaves from here, nor a teleport or flight transport.
    nowhere: Option<Position>,
}

/// Of the rides that start out of walking reach, the way to this many is looked for.
const FAR_RIDES: usize = 2;

/// Those of `rides` that end nearer to `to` than `from` is, the shortest way round first.
fn nearer_rides(rides: impl Iterator<Item = Flight>, from: Position, to: Position) -> Vec<Flight> {
    let round = |f: &Flight| from.distance(&f.start) + f.end.distance(&to);
    let mut rides: Vec<Flight> = rides.filter(|f| f.end.distance(&to) < from.distance(&to)).collect();
    rides.sort_by(|a, b| round(a).total_cmp(&round(b)));
    rides.truncate(FAR_RIDES);
    rides
}

/// Someone this far from where a trip to them goes is still there.
const STILL_THERE: f32 = 40.0;

fn steady(planned: Option<Position>, to: Position) -> Position {
    planned.filter(|p| p.distance(&to) <= STILL_THERE).unwrap_or(to)
}

fn at(p: [f32; 3]) -> Position {
    Position { x: p[0], y: p[1], z: p[2], heading: 0 }
}

fn xyz(p: Position) -> [f32; 3] {
    [p.x, p.y, p.z]
}

impl Bot<'_> {
    /// What is in the sky here for us (`nav`: this map's, `Bot::nav_map`).
    pub(super) fn sky<'b>(&'b self, nav: Option<&'b NavMap>) -> Sky<'b> {
        Sky { shields: self.enemy_shields(), walls: nav.and_then(NavMap::walls), gates: self.standing_gates(), core: self.world.world_id == CORE_MAP }
    }

    /// Stands for what is in the way here, for us: gates and shields. Another one once a siege begins or ends, or a
    /// gate breaks.
    pub(super) fn sky_key(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        self.standing_gates().hash(&mut h);
        // (each stays where it was read to)
        self.enemy_shields().iter().for_each(|s| std::ptr::from_ref(*s).hash(&mut h));
        h.finish()
    }

    /// Whether we get to the fortress in Reshanta's core: in there already, or with the flight time for the way in, wind
    /// serums included.
    pub(super) fn flies_into_core(&self) -> bool {
        let max_fp = if self.world.max_fp > 0 { self.world.max_fp } else { BASE_FLY_TIME } + self.serum_extra(false);
        (self.world.world_id == CORE_MAP && in_core(xyz(self.world.position))) || (max_fp as f32 - FP_MARGIN) * self.fly_speed() >= CORE_FLIGHT
    }

    /// Where we are, for `search::SHUT`.
    fn shut_here(&self, from: Position) -> Shut {
        let max_fp = if self.world.max_fp > 0 { self.world.max_fp } else { BASE_FLY_TIME } + self.serum_extra(true);
        Shut { map: self.world.world_id, race: self.race, sky: self.sky_key(), at: from, reach: (max_fp as f32 - FP_MARGIN) * self.fly_speed() }
    }

    /// Whether nothing leads out of where we are, as we or another bot of our race found just now. The way out is
    /// Return or Escape then (`escape`).
    pub(super) fn shut_in(&mut self, nav: &NavMap, from: Position) -> bool {
        let here = self.shut_here(from);
        let joined = |a: Position, b: Position| nav.find_path(xyz(a), xyz(b)).is_some();
        let shut = SHUT.lock().unwrap_or_else(|e| e.into_inner()).has(&here, Instant::now(), joined);
        if shut {
            self.trap.shut_in(Instant::now(), here.sky, from);
        }
        shut
    }

    /// Whether we are still where we were shut in (`Trap::shut_in`): what was in the way is, and one can walk back.
    pub(super) fn still_shut_in(&self, sky: u64, at: Position) -> bool {
        self.sky_key() == sky && self.nav_map().is_some_and(|nav| nav.find_path(xyz(self.world.position), xyz(at)).is_some())
    }

    /// After every search for a way from here to a goal failed: whether that is so for any goal, and if so, all of
    /// our race here know it.
    pub(super) fn note_shut(&mut self, nav: &NavMap, from: Position) {
        if !self.air_plan.nowhere.take().is_some_and(|p| p.distance(&from) < 3.0) || self.out_from_roof(nav, from).is_some() || !shut_on_foot(nav, xyz(from), super::escape::WAY_OFF_GLIDE) {
            return;
        }
        info!(map = self.world.world_id, at = ?from, "no way out of here by foot, leap or flight, wherever to");
        let here = self.shut_here(from);
        SHUT.lock().unwrap_or_else(|e| e.into_inner()).add(here, Instant::now());
        self.trap.shut_in(Instant::now(), here.sky, from);
    }

    /// The gates on this map that stand, as far as our bots know: of the fortresses under siege (at peace
    /// they have none) those nobody saw broken.
    pub(super) fn standing_gates(&self) -> Vec<u32> {
        let Some(t) = self.travel.as_ref() else { return Vec::new() };
        let on = |id: &u32| self.world.sieges.get(id).is_some_and(|st| st.vulnerable);
        let mut ids = Vec::new();
        for f in t.data.siege.fortresses.values().filter(|f| f.world == self.world.world_id && on(&f.id)) {
            for set in f.sets.values() {
                ids.extend(set.more_gates.iter().filter_map(|g| g.static_id));
                ids.extend(set.gates.iter().enumerate().filter(|(i, _)| !super::siege::gate_open(f.id, *i)).filter_map(|(_, g)| g.static_id));
            }
        }
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// The way for us in the air at `from` to `to`: straight, else over or round what is in between.
    /// `None` when there is none, or the flight time doesn't last.
    pub(super) fn air_way(&self, from: Position, to: Position) -> Option<Vec<Position>> {
        let nav = self.nav_map();
        let sky = self.sky(nav.as_deref());
        if sky.clear(xyz(from), xyz(to)) {
            return Some(vec![to]);
        }
        let travel = self.travel.as_ref()?;
        let fp = if self.world.max_fp > 0 { self.world.fp } else { BASE_FLY_TIME };
        match plan_air_route_with(&travel.data.travel, self.world.world_id, from, to, fp, fp, self.fly_speed(), |a, b| sky.clear(a, b))? {
            AirRoute::Go(corners) => Some(corners),
            AirRoute::Wait(_) => None,
        }
    }

    /// The open ground nearest to `p`, which is under a roof, that a walk joins with it (and the walk
    /// from `p` there); `None` when `p` is in the open.
    pub(super) fn out_from_roof(&self, nav: &NavMap, p: Position) -> Option<(Position, Vec<[f32; 3]>)> {
        // (as in `air_hop`: only where one may fly everywhere are there landing spots)
        let hops = self.travel.as_ref().and_then(|t| t.data.travel.maps.get(&self.world.world_id)).is_some_and(|m| m.fly);
        if !hops || open_above(nav.walls(), xyz(p), ROOF) {
            return None;
        }
        let shields = self.enemy_shields();
        graph_of(nav)
            .nearest_first(xyz(p), ROOF_WALK)
            .into_iter()
            .filter(|s| super::siege::open_sky(&shields, s) && open_above(nav.walls(), *s, ROOF))
            .take(ROOF_SPOTS)
            .find_map(|s| Some((at(s), nav.find_path(xyz(p), s).filter(|way| aion_nav::query::path_len(xyz(p), way) <= 2.0 * ROOF_WALK)?)))
    }

    /// The ground nearest to a player in the air at `p`: below them, or the nearest landing spot
    /// that isn't behind a fortress shield.
    pub(super) fn ground_near(&self, nav: &NavMap, p: Position) -> Option<Position> {
        let shields = self.enemy_shields();
        // (landing spots all over the map only where one may fly everywhere, as in `air_hop`)
        let hops = self.travel.as_ref().and_then(|t| t.data.travel.maps.get(&self.world.world_id)).is_some_and(|m| m.fly);
        let spot = hops.then(|| graph_of(nav).nearest(xyz(p), |n| super::siege::open_sky(&shields, n))).flatten().map(at);
        let below = self.ground_below(p).filter(|g| super::siege::open_sky(&shields, &xyz(*g)));
        [spot, below].into_iter().flatten().min_by(|a, b| a.distance(&p).total_cmp(&b.distance(&p)))
    }

    /// Where a trip through the air to somebody at `to` goes: on to where the one under way does,
    /// while they are still about there (a new plan for every step they take is no use).
    pub(super) fn steady_goal(&self, to: Position) -> Position {
        steady(self.air_plan.to, to)
    }

    /// The server refused this teleport or flight transport lately, or it got us no nearer to `to`.
    fn ride_refused(&self, f: &Flight, to: Position) -> bool {
        self.bad_flights.get(&(f.npc, f.loc_id)).is_some_and(|t| t.elapsed() < super::BAD_FLIGHT_FOR) || self.ridden_in_vain(f, to)
    }

    /// The teleports and flight transports whose NPC we can walk to, and the seconds until each has landed.
    pub(super) fn rides_from(&self, nav: &NavMap, from: Position, to: Position) -> Vec<(Flight, f32)> {
        let Some(travel) = self.travel.as_ref() else { return Vec::new() };
        let mut rides = Vec::new();
        let mut walks: HashMap<u32, Option<f32>> = HashMap::new();
        for f in travel.flights(&self.world).filter(|f| !self.ride_refused(f, to)) {
            let key = (f.start.x as i32 as u32) ^ (f.start.y as i32 as u32).rotate_left(16) ^ f.npc;
            let walk = *walks.entry(key).or_insert_with(|| nav.find_path(xyz(from), xyz(f.start)).map(|c| aion_nav::query::path_len(xyz(from), &c)));
            if let Some(walk) = walk {
                rides.push((*f, walk / RUN_SPEED + f.seconds + TELEPORT_SECS));
            }
        }
        rides
    }

    /// No flight reaches `to` and no walk gets closer (islands in the air, as in Reshanta): the
    /// first step of the quickest chain of flights there, by a teleport or flight transport
    /// from this island when that is quicker. The rest of the chain is kept for the next call.
    pub(super) fn air_hop(&mut self, nav: &NavMap, from: Position, to: Position) -> Option<AirStep> {
        let travel = self.travel.clone()?;
        if !self.is_daeva() || self.world.flying || !travel.data.travel.maps.get(&self.world.world_id).is_some_and(|m| m.fly) {
            return None;
        }
        // on with the plan made before, while it still holds
        let on_plan = self.air_plan.to.is_some_and(|t| t.distance(&to) < 5.0) && self.air_plan.landing.is_some_and(|l| l.distance(&from) < ON_PLAN);
        if on_plan {
            if let Some(stop) = self.air_plan.ahead.first().copied() {
                // (with the serums that are left)
                let extra = self.air_plan.extra.min(self.serum_extra(true));
                if let Some(route) = self.air_route(from, stop).or_else(|| (extra > 0).then(|| self.air_route_by(from, stop, false, extra))?) {
                    if matches!(route, AirRoute::Go(_)) {
                        self.air_plan.ahead.remove(0);
                        self.air_plan.landing = Some(stop);
                    }
                    return Some(AirStep::Fly(stop, route));
                }
            }
        }
        // (looked for just now, by a bot that has nothing better to do than to ask again)
        self.air_plan = AirPlan { in_vain: std::mem::take(&mut self.air_plan.in_vain), ..Default::default() };
        let sky_key = self.sky_key();
        if self.air_plan.in_vain.has(Search::Flights, sky_key, from, to, Instant::now()) {
            return None;
        }
        if !self.turn.ask() {
            return Some(AirStep::Wait);
        }
        searching("flights", || {
            // (without wind serums first)
            let extra = self.serum_extra(true);
            self.new_air_hop(nav, &travel, from, to, sky_key, 0, extra == 0).or_else(|| {
                let step = (extra > 0).then(|| self.new_air_hop(nav, &travel, from, to, sky_key, extra, true))??;
                info!(extra, max_fp = self.world.max_fp, "only with wind serums");
                Some(step)
            })
        })
    }

    /// `air_hop` without a plan to go on with, with `extra` flight time from wind serums. `last`: no other try follows.
    #[allow(clippy::too_many_arguments)]
    fn new_air_hop(&mut self, nav: &NavMap, travel: &crate::quests::Travel, from: Position, to: Position, sky_key: u64, extra: u32, last: bool) -> Option<AirStep> {
        // (another bot found out while we waited for our turn)
        if self.shut_in(nav, from) {
            return None;
        }
        let max_fp = if self.world.max_fp > 0 { self.world.max_fp } else { BASE_FLY_TIME } + extra;
        let speed = self.fly_speed();
        let graph = graph_of(nav);
        // (the first ride to take, where the last one lands, and the seconds until then)
        let direct = self.rides_from(nav, from, to);
        let mut rides: Vec<(Flight, Position, f32)> = direct.iter().map(|(f, secs)| (*f, f.end, *secs)).collect();
        // and those one gets to by another: 2026-12-25 bots at Reshanta's landings found no way to the upper
        // islands, which a transport from the Western Shard goes up to, and a teleport there
        let kinah = self.world.item_count(KINAH);
        let on = direct
            .iter()
            .flat_map(|(first, secs)| travel.flights(&self.world).map(move |next| (*first, *secs, *next)))
            .filter(|(first, _, next)| first.end.distance(&next.start) <= NEXT_RIDE && kinah >= self.world.service_price((first.price + next.price) as u64))
            .filter(|(_, _, next)| !self.ride_refused(next, to))
            .filter_map(|(first, secs, next)| {
                let walk = aion_nav::query::path_len(xyz(first.end), &nav.find_path(xyz(first.end), xyz(next.start))?);
                Some((first, next.end, secs + walk / RUN_SPEED + next.seconds + TELEPORT_SECS))
            });
        rides.extend(on);
        let mut starts = vec![(xyz(from), 0.0)];
        starts.extend(rides.iter().map(|(_, end, secs)| (xyz(*end), *secs)));
        // (into a hall nobody flies: to the open ground outside, and the rest is a walk)
        let lands = {
            let sky = self.sky(Some(nav));
            // (from outside: a spot in the same hall says nothing)
            let near: Vec<[f32; 3]> = graph.nearest_first(xyz(to), LANDS_WITHIN).into_iter().filter(|s| open_above(nav.walls(), *s, ROOF)).take(LANDS_FROM).collect();
            let flies = |s: &[f32; 3]| plan_air_route_with(&travel.data.travel, self.world.world_id, at(*s), to, max_fp, max_fp, speed, |a, b| sky.clear(a, b)).is_some();
            near.is_empty() || near.iter().any(flies)
        };
        let land = if lands { Some(to) } else { self.out_from_roof(nav, to).map(|(spot, _)| spot) };
        let fly_to = |land: Position| {
            let sky = self.sky(Some(nav));
            plan_flights(&travel.data.travel, self.world.world_id, &graph, |a, b| sky.clear(a, b), &starts, xyz(land), max_fp, speed)
        };
        // (else first to a ride that starts on another island: 2026-12-28 564 went round and round on Reshanta's
        // upper islands for two and a half hours, two flights from the transport down to the Western Shard)
        let trip = land.ok_or(NoTrip::UnderRoof).and_then(&fly_to).or_else(|why| {
            let far = travel.flights(&self.world).filter(|f| !self.ride_refused(f, to) && !direct.iter().any(|(d, _)| d == *f)).copied();
            let rides = if why.about_here() { nearer_rides(far, from, to) } else { Vec::new() };
            rides
                .into_iter()
                .find_map(|ride| {
                    let trip = fly_to(ride.start).ok()?;
                    info!(npc = ride.npc, loc = ride.loc_id, ?to, "no way by flights alone: to a teleport or flight transport on another island");
                    Some(trip)
                })
                .ok_or(why)
        });
        let trip = match trip {
            Ok(trip) => trip,
            Err(_) if !last => return None,
            Err(why) => {
                info!(?from, ?to, ?why, max_fp, speed, rides = rides.len(), "no way through the air");
                self.air_plan.in_vain.add(Search::Flights, sky_key, from, to, Instant::now());
                // (a ride refused lately is a way out all the same, later on; one we have no kinah or quest for is one
                // for others of our race, who will hear of this place)
                let ride = |f: &Flight| nav.find_path(xyz(from), xyz(f.start)).is_some();
                self.air_plan.nowhere = (why.nowhere() && rides.is_empty() && !travel.flights_of_race(&self.world).any(ride)).then_some(from);
                if why.about_here() {
                    self.trap.no_air_way(Instant::now());
                }
                return None;
            }
        };
        info!(?from, ?to, hops = trip.stops.len(), secs = trip.secs as u32, ride = trip.start > 0, "a way through the air");
        if trip.start > 0 {
            return Some(AirStep::Ride(rides[trip.start - 1].0));
        }
        let stop = at(trip.stops[0]);
        let route = self.air_route_by(from, stop, false, extra)?;
        self.air_plan.extra = extra;
        self.air_plan.to = Some(to);
        self.air_plan.ahead = trip.stops.iter().skip(1).map(|p| at(*p)).collect();
        if matches!(route, AirRoute::Go(_)) {
            self.air_plan.landing = Some(stop);
        } else {
            // (still here when the wait is over: the plan is made again)
            self.air_plan.to = None;
            self.air_plan.ahead.clear();
        }
        Some(AirStep::Fly(stop, route))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Flights of up to `max` meters at 10 m/s, unless `blocked`.
    fn flights(max: f32, blocked: impl Fn([f32; 3], [f32; 3]) -> bool) -> impl Fn([f32; 3], [f32; 3]) -> Option<f32> {
        move |a, b| (dist(a, b) <= max && !blocked(a, b)).then(|| dist(a, b) / 10.0)
    }

    fn plan(graph: &AirGraph, starts: &[([f32; 3], f32)], to: [f32; 3], flight: impl Fn([f32; 3], [f32; 3]) -> Option<f32>) -> Option<Trip> {
        plan_trip(graph, starts, to, 300.0, 10.0, 11.0, flight).ok()
    }

    #[test]
    fn islands_on_a_line() {
        // every 250 m; a flight spans 300 m
        let g = AirGraph::new((1..8).map(|i| [i as f32 * 250.0, 0.0, 100.0]).collect());
        let trip = plan(&g, &[([0.0, 0.0, 100.0], 0.0)], [2000.0, 0.0, 100.0], flights(300.0, |_, _| false)).unwrap();
        assert_eq!(trip.stops.len(), 8, "{trip:?}");
        assert_eq!(trip.stops.last(), Some(&[2000.0, 0.0, 100.0]));
        assert_eq!(trip.start, 0);
        // 2000 m at 10 m/s, three times over for the waits, and 8 take-offs
        assert!((trip.secs - (600.0 + 88.0)).abs() < 0.5, "{trip:?}");
        // a goal within one flight: no stop on the way
        let near = plan(&g, &[([0.0, 0.0, 100.0], 0.0)], [200.0, 50.0, 100.0], flights(300.0, |_, _| false)).unwrap();
        assert_eq!(near.stops, vec![[200.0, 50.0, 100.0]]);
    }

    #[test]
    fn around_a_gap_the_straight_line_cant_cross() {
        // no island between x = 250 and the goal at x = 1000 on the line, but an arc to the north
        let mut spots = vec![[250.0, 0.0, 100.0]];
        spots.extend([[400.0, 220.0, 100.0], [650.0, 300.0, 100.0], [880.0, 180.0, 100.0]]);
        let g = AirGraph::new(spots);
        let trip = plan(&g, &[([0.0, 0.0, 100.0], 0.0)], [1000.0, 0.0, 100.0], flights(300.0, |_, _| false)).unwrap();
        assert!(trip.stops.iter().any(|s| s[1] > 200.0), "{trip:?}");
        assert_eq!(trip.stops.last(), Some(&[1000.0, 0.0, 100.0]));
        // without the arc there is no way
        let g = AirGraph::new(vec![[250.0, 0.0, 100.0]]);
        assert_eq!(plan(&g, &[([0.0, 0.0, 100.0], 0.0)], [1000.0, 0.0, 100.0], flights(300.0, |_, _| false)), None);
    }

    #[test]
    fn not_through_what_blocks_a_leg() {
        // a wall at x = 500 from y = -100 to 100 (a shield): the way goes round its end
        let g = AirGraph::new(vec![[250.0, 0.0, 100.0], [500.0, 0.0, 100.0], [450.0, 150.0, 100.0], [600.0, 150.0, 100.0], [750.0, 0.0, 100.0]]);
        let wall = |a: [f32; 3], b: [f32; 3]| {
            if (a[0] < 500.0) == (b[0] < 500.0) {
                return false;
            }
            let k = (500.0 - a[0]) / (b[0] - a[0]);
            (a[1] + (b[1] - a[1]) * k).abs() <= 100.0
        };
        let to = [1000.0, 0.0, 100.0];
        let open = plan(&g, &[([0.0, 0.0, 100.0], 0.0)], to, flights(300.0, |_, _| false)).unwrap();
        assert!(open.stops.iter().all(|s| s[1] == 0.0), "{open:?}");
        let walled = plan(&g, &[([0.0, 0.0, 100.0], 0.0)], to, flights(300.0, wall)).unwrap();
        assert!(walled.stops.contains(&[450.0, 150.0, 100.0]) && walled.stops.contains(&[600.0, 150.0, 100.0]), "{walled:?}");
        assert!(walled.secs > open.secs);
    }

    #[test]
    fn a_teleport_when_it_is_quicker() {
        let g = AirGraph::new((1..8).map(|i| [i as f32 * 250.0, 0.0, 100.0]).collect());
        let here = ([0.0, 0.0, 100.0], 0.0);
        let to = [2000.0, 0.0, 100.0];
        // a teleport to 1750 m, 40 s away: 6 hops saved
        let far = ([1750.0, 0.0, 100.0], 40.0);
        let trip = plan(&g, &[here, far], to, flights(300.0, |_, _| false)).unwrap();
        assert_eq!((trip.start, trip.stops.len()), (1, 1), "{trip:?}");
        // one that only saves a hop but takes 10 minutes: we fly
        let slow = ([250.0, 0.0, 100.0], 600.0);
        let trip = plan(&g, &[here, slow], to, flights(300.0, |_, _| false)).unwrap();
        assert_eq!(trip.start, 0);
        // the only way: from where we stand nothing is in reach
        let g = AirGraph::new(vec![[1800.0, 0.0, 100.0]]);
        let trip = plan(&g, &[here, ([1600.0, 0.0, 100.0], 600.0)], to, flights(300.0, |_, _| false)).unwrap();
        assert_eq!(trip.start, 1);
    }

    #[test]
    fn says_why_there_is_no_way() {
        let fly = |a, b| flights(300.0, |_, _| false)(a, b);
        let here = [([0.0, 0.0, 100.0], 0.0)];
        // an islet farther from any ground than a flight goes: found out from its end, in no time
        let mut spots: Vec<[f32; 3]> = (0..40).map(|i| [i as f32 * 100.0, 0.0, 100.0]).collect();
        spots.extend([[2000.0, 900.0, 100.0], [2050.0, 900.0, 100.0]]);
        let g = AirGraph::new(spots);
        let why = plan_trip(&g, &here, [2020.0, 920.0, 100.0], 300.0, 10.0, 11.0, fly).unwrap_err();
        assert!(matches!(why, NoTrip::CutOff { spots: 2, flights } if flights < 10), "{why:?}");
        // land enough at the goal, but none that leads there from us
        let mut spots: Vec<[f32; 3]> = (0..30).map(|i| [i as f32 * 100.0, 0.0, 100.0]).collect();
        spots.extend((0..60).map(|i| [i as f32 * 100.0, 900.0, 100.0]));
        let why = plan_trip(&AirGraph::new(spots), &here, [3000.0, 900.0, 100.0], 300.0, 10.0, 11.0, fly).unwrap_err();
        assert!(matches!(why, NoTrip::NoEdges { places: 31, .. }), "{why:?}");
    }

    /// Reshanta's agents (279023, 279024: 14045, 24045) stand on an islet 712 m from any other ground:
    /// not to be reached with the flight time one starts with, from where each race's transport up from the
    /// lower islands lands. (With 76 s there is a way on paper, but the search runs into `MAX_FLIGHTS`.)
    #[test]
    fn to_the_agents_islet() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let map = 400010000u32;
        let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, map)) else {
            eprintln!("no nav/{map}.nav, skipping");
            return;
        };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let nav = NavMap::new(file).with_geo(Some(geo_of(&dir)));
        nav.load_all();
        let graph = AirGraph::new(open_spots(&nav));
        let shields = aion_nav::shields::read_shields(&navdir).remove(&map).unwrap_or_default();
        let sky = Sky { shields: shields.iter().collect(), walls: nav.walls(), gates: Vec::new(), core: true };
        let agent = [587.52057, 1162.4762, 2836.5127];
        for (name, up) in [("Elyos", [2055.9, 662.4, 2845.3]), ("Asmodians", [1599.7, 2950.4, 2945.3])] {
            let plan = |max_fp, speed| {
                let started = Instant::now();
                let trip = plan_flights(&data.travel, map, &graph, |a, b| sky.clear(a, b), &[(up, 0.0)], agent, max_fp, speed);
                eprintln!("{name}, {max_fp} s at {speed} m/s: {trip:?} ({:?})", started.elapsed());
                trip
            };
            // (found out from its end, in no time)
            assert!(matches!(plan(60, 12.6), Err(NoTrip::CutOff { .. })), "{name}");
        }
    }

    #[test]
    fn round_the_core_or_in_from_the_top() {
        // the five deaths of 2026-12-27/28: from where, to where
        for (n, from, to) in [
            (512, [1637.5, 1397.05, 1542.8], [2155.35, 1550.15, 2279.6]),
            (516, [2678.7, 1382.2, 2608.1], [2409.3, 1795.15, 2193.57]),
            (525, [2680.75, 1671.2, 2690.66], [2156.34, 2134.44, 2244.42]),
            (554, [2678.7, 1382.2, 2608.1], [2416.15, 1809.2, 2260.57]),
            (560, [1519.98, 1237.08, 1691.94], [1971.12, 1638.3, 2247.64]),
        ] {
            assert!(through_core(from, to) && through_core(to, from), "{n}");
        }
        // 564 lived: off the rock that lies on the shell, 614 m from the middle
        assert!(!through_core([2333.25, 1798.13, 2869.3], [2446.75, 1650.15, 2935.83]));
        // in and out through the hole at the top, and about inside; not out at the side
        let (over, inside) = ([2140.0, 1926.0, 2925.0], [2111.0, 1887.0, 2512.5]);
        assert!(!through_core(over, inside) && !through_core(inside, over));
        assert!(!through_core(inside, [2155.35, 1550.15, 2271.6]));
        assert!(through_core(inside, [2800.0, 1900.0, 2500.0]));
        // under it
        assert!(!through_core([1900.0, 1900.0, 1600.0], [2400.0, 1950.0, 1600.0]));
        // only on Reshanta
        let sky = |core| Sky { shields: Vec::new(), walls: None, gates: Vec::new(), core };
        assert!(!sky(true).clear(inside, [2800.0, 1900.0, 2500.0]) && sky(false).clear(inside, [2800.0, 1900.0, 2500.0]));
    }

    /// Down from Reshanta's upper islands, where 564 (Elyos) went round and round on 2026-12-28: the flights
    /// alone are too long a search, but the transport down starts on an island they do get to.
    #[test]
    fn down_from_the_upper_islands_by_transport() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let map = CORE_MAP;
        let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, map)) else {
            eprintln!("no nav/{map}.nav, skipping");
            return;
        };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let nav = NavMap::new(file).with_geo(Some(geo_of(&dir)));
        nav.load_all();
        let graph = AirGraph::new(open_spots(&nav));
        let sky = Sky { shields: Vec::new(), walls: nav.walls(), gates: Vec::new(), core: true };
        let (from, to) = ([2542.0, 1152.0, 2800.4], [2886.0, 1014.0, 1528.0]);
        let flights = crate::quests::flights(&data, aion_data::QuestRace::Elyos);
        let rides = nearer_rides(flights[&map].iter().filter(|f| f.fortress.is_none()).copied(), at(from), at(to));
        let ride = rides.first().expect("a ride that ends nearer");
        assert_eq!(ride.npc, 278514, "{rides:?}");
        let plan = |starts: &[([f32; 3], f32)], to| plan_flights(&data.travel, map, &graph, |a, b| sky.clear(a, b), starts, to, 72, 12.42);
        let there = plan(&[(from, 0.0)], xyz(ride.start)).unwrap_or_else(|e| panic!("no way to the transport: {e:?}"));
        let on = plan(&[(xyz(ride.start), 0.0), (xyz(ride.end), ride.seconds + TELEPORT_SECS)], to).unwrap_or_else(|e| panic!("no way on from there: {e:?}"));
        eprintln!("{} flights to the transport, {} after it", there.stops.len(), on.stops.len());
        assert_eq!(on.start, 1, "down by the transport: {on:?}");
    }

    #[test]
    fn spots_near_a_point() {
        let g = AirGraph::new(vec![[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [0.0, 0.0, 400.0], [900.0, 900.0, 0.0]]);
        assert_eq!(g.len(), 4);
        let mut near = g.near([10.0, 0.0, 0.0], 150.0);
        near.sort_unstable();
        assert_eq!(near, vec![0, 1]);
        assert!(g.near([5000.0, 5000.0, 0.0], 100.0).is_empty());
    }

    fn geo_of(static_data: &std::ffi::OsStr) -> std::path::PathBuf {
        std::path::Path::new(static_data).with_file_name("geo")
    }

    /// The first leg of a flight with something solid on it (the middle of the body only: apart from what
    /// the planner asks).
    fn runs_into(sky: &Sky, from: [f32; 3], corners: &[[f32; 3]]) -> Option<([f32; 3], [f32; 3])> {
        let walls = sky.walls.unwrap();
        let body = |p: [f32; 3]| [p[0], p[1], p[2] + 1.0];
        let mut prev = from;
        corners.iter().find_map(|&c| {
            let leg = (std::mem::replace(&mut prev, c), c);
            walls.between(body(leg.0), body(leg.1), &sky.gates).then_some(leg)
        })
    }

    #[test]
    fn no_way_and_no_endless_search() {
        // the goal is walled in: every flight there is blocked
        let g = AirGraph::new((0..60).flat_map(|x| (0..60).map(move |y| [x as f32 * 40.0, y as f32 * 40.0, 100.0])).collect());
        let to = [1200.0, 1200.0, 100.0];
        let asked = std::cell::Cell::new(0);
        let fly = |a: [f32; 3], b: [f32; 3]| {
            asked.set(asked.get() + 1);
            (b != to).then(|| dist(a, b) / 10.0)
        };
        assert_eq!(plan(&g, &[([0.0, 0.0, 100.0], 0.0)], to, fly), None);
        assert!(asked.get() <= MAX_FLIGHTS);
    }

    /// Reshanta with the walls of Sulfur Fortress (1141): in the siege of 2026-12-25 bots flew out of its hall
    /// through the roof, and to its gates through the rock.
    #[test]
    fn no_flight_through_the_walls_of_1141() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let map = 400010000u32;
        let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, map)) else {
            eprintln!("no nav/{map}.nav, skipping");
            return;
        };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let nav = NavMap::new(file).with_geo(Some(geo_of(&dir)));
        let walls = nav.walls().expect("geodata next to the static data");
        let fort = &data.siege.fortresses[&1141];
        let gates: Vec<u32> = fort.sets.values().flat_map(|s| &s.gates).filter_map(|g| g.static_id).collect();
        assert!(gates.contains(&49) && gates.contains(&50), "{gates:?}");
        let sky = Sky { shields: Vec::new(), walls: Some(walls), gates, core: true };
        let fly = |a: [f32; 3], b: [f32; 3]| match plan_air_route_with(&data.travel, map, at(a), at(b), 60, 60, 12.0, |p, q| sky.clear(p, q)) {
            Some(AirRoute::Go(c)) => Some(c.into_iter().map(xyz).collect::<Vec<_>>()),
            _ => None,
        };
        // where they landed, the hall, the courtyard inside each gate, and islands they flew from and to
        let hall = [1387.0, 1193.0, 1469.0];
        let landings = [[1273.2, 1155.453, 1507.9], [1473.372, 1217.886, 1511.773]];
        let inside = [[1345.0, 1163.0, 1513.5], [1411.0, 1213.0, 1513.5]];
        let islands = [[1706.94, 1014.84, 1497.16], [1748.0, 1049.0, 1447.0], [1282.0, 1388.0, 1509.0], [1544.0, 1005.0, 1478.0]];
        let mut places = vec![hall];
        places.extend(landings.iter().chain(&inside).chain(&islands).copied());
        let mut flown = 0;
        for a in &places {
            for b in places.iter().filter(|b| *b != a) {
                if let Some(c) = fly(*a, *b) {
                    flown += 1;
                    assert_eq!(runs_into(&sky, [a[0], a[1], a[2] + 1.0], &c), None, "{a:?} -> {b:?}");
                }
            }
        }
        eprintln!("{flown} flights between {} places", places.len());
        // out of the hall (06:04:24 to 06:04:28) there is none
        assert!(!open_above(Some(walls), hall, ROOF));
        for b in landings.iter().chain(&islands) {
            assert_eq!(fly(hall, *b), None, "out of the hall to {b:?}");
            assert_eq!(fly(*b, hall), None, "into the hall from {b:?}");
        }
        // no gate is flown through, but for a broken one
        let through = |gate: [f32; 3], s: &Sky| {
            let (x, y) = (gate[0] - hall[0], gate[1] - hall[1]);
            let len = x.hypot(y);
            let beside = |m: f32| [gate[0] + x / len * m, gate[1] + y / len * m, gate[2] + 2.0];
            s.clear(beside(4.0), beside(-4.0))
        };
        let open = Sky { shields: Vec::new(), walls: Some(walls), gates: Vec::new(), core: true };
        for g in &fort.sets.values().next().unwrap().gates {
            assert!(!through([g.x, g.y, g.z], &sky) && through([g.x, g.y, g.z], &open), "{g:?}");
        }
        // and what is open is flown as before: from the island east of it to the gate, over the rock in between
        assert!(fly(islands[0], landings[1]).is_some());
        assert!(fly(islands[3], landings[0]).is_some());
        // the drop to the boss through the hole in the courtyard, not the glides through the hall's floor
        assert!(!walls.leap_blocked([1382.4751, 1175.4751, 1514.4], [1381.6161, 1176.825, 1507.6], &sky.gates));
        assert!(walls.leap_blocked([1421.4001, 1171.3501, 1467.4], [1406.1077, 1166.6449, 1321.0554], &sky.gates));
        assert!(walls.leap_blocked([1389.7501, 1174.9501, 1469.0], [1382.1027, 1160.986, 1297.4086], &sky.gates));
    }

    /// The boss's room under the hall of 1141, where some 20 bots stood after the siege of 2026-12-31 and looked for
    /// ways to one goal after the other: no flight leaves it, nor a walk or leap. Found once, asking again costs nothing.
    #[test]
    fn nothing_leads_out_of_the_room_under_1141() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let map = CORE_MAP;
        let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, map)) else {
            eprintln!("no nav/{map}.nav, skipping");
            return;
        };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let nav = NavMap::new(file).with_geo(Some(geo_of(&dir)));
        nav.load_all();
        let graph = AirGraph::new(open_spots(&nav));
        let shields = aion_nav::shields::read_shields(&navdir).remove(&map).unwrap_or_default();
        let sky = Sky { shields: shields.iter().collect(), walls: nav.walls(), gates: Vec::new(), core: true };
        let glide = super::super::escape::WAY_OFF_GLIDE;
        // where they stood, and goals of theirs all over the map
        let (room, beside) = ([1354.0907, 1171.8586, 1507.6], [1357.21, 1164.3002, 1507.6]);
        for to in [[3384.32, 2431.38, 2766.72], [886.309, 788.0, 1675.05], [1630.12, 1661.14, 2918.59], [917.547, 3003.08, 1655.35]] {
            for max_fp in [60, 72] {
                let why = plan_flights(&data.travel, map, &graph, |a, b| sky.clear(a, b), &[(room, 0.0)], to, max_fp, 13.05).unwrap_err();
                assert!(why.nowhere(), "{to:?}: {why:?}");
            }
        }
        assert!(shut_on_foot(&nav, room, glide));
        // the courtyard above it isn't shut, nor open ground elsewhere
        for open in [[1365.7201, 1197.9602, 1514.4], [1335.4801, 1197.54, 1530.7156], [2794.8, 2595.9, 1504.1]] {
            assert!(!shut_on_foot(&nav, open, glide), "{open:?}");
        }
        // known from now on, for the others there too
        let mut places = super::super::search::ShutPlaces::default();
        let here = |p| Shut { map, race: aion_proto::game::types::Race::Asmodian, sky: 0, at: at(p), reach: 700.0 };
        let joined = |a: Position, b: Position| nav.find_path(xyz(a), xyz(b)).is_some();
        places.add(here(room), Instant::now());
        let asked = Instant::now();
        assert!(places.has(&here(room), asked, joined) && places.has(&here(beside), asked, joined));
        let took = asked.elapsed();
        eprintln!("two looks: {took:?}");
        assert!(took.as_millis() < 5, "{took:?}");
        // (over it, 7 m up: not the same place)
        assert!(!places.has(&here([1358.0, 1172.0, 1514.4]), Instant::now(), joined));
    }

    #[test]
    fn a_trip_to_someone_walking_about() {
        let p = |x: f32| at([x, 0.0, 0.0]);
        assert_eq!(steady(None, p(5.0)).x, 5.0);
        assert_eq!(steady(Some(p(0.0)), p(30.0)).x, 0.0, "on to where they were");
        assert_eq!(steady(Some(p(0.0)), p(90.0)).x, 90.0);
    }

    /// A bot in a player's alliance in the siege of 2026-12-24 (401): it stood where the Abyss gate
    /// put it, 1.4 km from the player, with "no path" until it was thrown out. There is a way by air,
    /// and one to the ground near them when they hover over nothing.
    #[test]
    fn to_a_player_across_the_abyss() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let map = 400010000u32;
        let (Ok(file), shields) = (aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, map)), aion_nav::shields::read_shields(&navdir)) else {
            eprintln!("no nav/{map}.nav, skipping");
            return;
        };
        let Some(shields) = shields.get(&map) else {
            eprintln!("no nav/shields.txt, skipping");
            return;
        };
        let shields: Vec<&aion_nav::Shield> = shields.iter().collect();
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let nav = NavMap::new(file).with_geo(Some(geo_of(&dir)));
        nav.load_all();
        let graph = AirGraph::new(open_spots(&nav));
        let sky = Sky { shields: shields.clone(), walls: nav.walls(), gates: Vec::new(), core: true };
        let from = [1078.0, 2839.0, 1636.0];
        for player in [[2490.858, 2752.3533, 1563.5763], [2499.0176, 2746.2039, 1567.3938]] {
            assert!(nav.find_path(from, player).is_none());
            let ground = graph.nearest(player, |n| super::super::siege::open_sky(&shields, n)).unwrap();
            let trip = plan_flights(&data.travel, map, &graph, |a, b| sky.clear(a, b), &[(from, 0.0)], ground, BASE_FLY_TIME, RUN_SPEED).unwrap_or_else(|e| panic!("no way to {player:?}: {e:?}"));
            eprintln!("to {player:?}: {} flights, {:.0} min, the last to {ground:?}, {:.0} m from them", trip.stops.len(), trip.secs / 60.0, at(ground).distance(&at(player)));
            assert!(trip.stops.len() >= 2);
            assert!(at(ground).distance(&at(player)) < 150.0);
        }
    }

    /// Reshanta with every fortress Balaur-held and under siege: all shields are deadly, all gates stand.
    struct Reshanta {
        data: aion_data::GameData,
        nav: NavMap,
        graph: AirGraph,
        shields: Vec<aion_nav::Shield>,
        gates: Vec<u32>,
    }

    /// Flights from the first place to the others, one after the other.
    type Hops = ([f32; 3], Vec<[f32; 3]>);

    impl Reshanta {
        /// From `AION_STATIC_DATA`, `nav/400010000.nav` and `nav/shields.txt`; `None` without them.
        fn load() -> Option<Self> {
            let dir = std::env::var_os("AION_STATIC_DATA")?;
            let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
            let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, CORE_MAP)) else {
                eprintln!("no nav/{CORE_MAP}.nav, skipping");
                return None;
            };
            let Some(shields) = aion_nav::shields::read_shields(&navdir).remove(&CORE_MAP) else {
                eprintln!("no nav/shields.txt (aion-nav-build), skipping");
                return None;
            };
            let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
            let nav = NavMap::new(file).with_geo(Some(geo_of(&dir)));
            nav.load_all();
            let started = Instant::now();
            assert!(nav.walls().is_some());
            eprintln!("walls: {} ms", started.elapsed().as_millis());
            let started = Instant::now();
            let graph = AirGraph::new(open_spots(&nav));
            eprintln!("{} landing spots ({} ms), {} shields", graph.len(), started.elapsed().as_millis(), shields.len());
            assert!(graph.len() > 500);
            let gates = data.siege.fortresses.values().flat_map(|f| f.sets.values()).flat_map(|s| &s.gates).filter_map(|g| g.static_id).collect();
            Some(Self { data, nav, graph, shields, gates })
        }

        fn sky(&self) -> Sky<'_> {
            Sky { shields: self.shields.iter().collect(), walls: self.nav.walls(), gates: self.gates.clone(), core: true }
        }

        /// The teleports and flight transports of `race` (not into fortresses).
        fn flights(&self, race: aion_data::QuestRace) -> Vec<Flight> {
            let flights = crate::quests::flights(&self.data, race).remove(&CORE_MAP).unwrap_or_default();
            flights.into_iter().filter(|f| f.fortress.is_none() && (f.end.x, f.end.y) != (0.0, 0.0)).collect()
        }

        fn clear_walk(&self, from: [f32; 3], way: &[[f32; 3]]) -> bool {
            self.shields.iter().all(|s| !s.crossed_by_path(from, way))
        }

        /// Every leg is a flight of one flight time that stays clear of the shields and all else in the sky,
        /// and every landing is on the navmesh.
        fn check_hops(&self, (from, stops): &Hops, max_fp: u32, speed: f32) -> Result<(), String> {
            let sky = self.sky();
            let mut prev = *from;
            for (i, stop) in stops.iter().enumerate() {
                let Some(AirRoute::Go(c)) = plan_air_route_with(&self.data.travel, CORE_MAP, at(prev), at(*stop), max_fp, max_fp, speed, |a, b| sky.clear(a, b)) else {
                    return Err(format!("leg {i} {prev:?} -> {stop:?} is no flight"));
                };
                let corners: Vec<[f32; 3]> = c.iter().map(|p| xyz(*p)).collect();
                let off = [prev[0], prev[1], prev[2] + 1.0];
                if aion_nav::query::path_len(prev, &corners) / speed + FP_MARGIN > max_fp as f32 {
                    return Err(format!("leg {i} {prev:?} -> {stop:?} takes longer than the flight time"));
                }
                if !self.clear_walk(off, &corners) {
                    return Err(format!("leg {i} {prev:?} -> {stop:?} goes through a shield"));
                }
                if let Some(hit) = runs_into(&sky, off, &corners) {
                    return Err(format!("leg {i} {prev:?} -> {stop:?} runs into something: {hit:?}"));
                }
                if self.nav.snap(*stop).is_none() {
                    return Err(format!("landing {stop:?} is off the navmesh"));
                }
                prev = *stop;
            }
            Ok(())
        }

        /// The way as `Bot::new_air_hop` looks for it, step by step: by flights, the rides from where we are and
        /// those one gets to by another, else first to a ride on another island. The flights between the rides,
        /// what it all takes in seconds, and the time of every search (ms).
        fn journey(&self, rides: &[Flight], from: [f32; 3], to: [f32; 3], max_fp: u32, speed: f32) -> (Result<(Vec<Hops>, f32), String>, Vec<u128>) {
            let (nav, sky) = (&self.nav, self.sky());
            let walk = |a: Position, b: Position| nav.find_path(xyz(a), xyz(b)).map(|w| aion_nav::query::path_len(xyz(a), &w) / RUN_SPEED);
            let (mut here, mut parts, mut secs, mut took) = (from, Vec::new(), 0.0, Vec::new());
            for _ in 0..4 {
                let direct: Vec<(Flight, f32)> = rides.iter().filter_map(|f| Some((*f, walk(at(here), f.start)? + f.seconds + TELEPORT_SECS))).collect();
                let mut starts = vec![(here, 0.0)];
                starts.extend(direct.iter().map(|(f, secs)| (xyz(f.end), *secs)));
                for (first, secs) in &direct {
                    let on = rides.iter().filter(|next| first.end.distance(&next.start) <= NEXT_RIDE);
                    starts.extend(on.filter_map(|next| Some((xyz(next.end), secs + walk(first.end, next.start)? + next.seconds + TELEPORT_SECS))));
                }
                let mut plan = |goal: [f32; 3]| {
                    let started = Instant::now();
                    let trip = plan_flights(&self.data.travel, CORE_MAP, &self.graph, |a, b| sky.clear(a, b), &starts, goal, max_fp, speed);
                    took.push(started.elapsed().as_millis());
                    trip
                };
                let why = match plan(to) {
                    Ok(trip) => {
                        parts.push((starts[trip.start].0, trip.stops));
                        return (Ok((parts, secs + trip.secs)), took);
                    }
                    Err(why) => why,
                };
                let far = rides.iter().filter(|f| !direct.iter().any(|(d, _)| d == *f)).copied();
                let far = if why.about_here() { nearer_rides(far, at(here), at(to)) } else { Vec::new() };
                let Some((ride, trip)) = far.into_iter().find_map(|f| Some((f, plan(xyz(f.start)).ok()?))) else {
                    return (Err(format!("no way from {here:?}: {why:?}")), took);
                };
                secs += trip.secs;
                parts.push((starts[trip.start].0, trip.stops));
                here = xyz(ride.start);
            }
            (Err(format!("from ride to ride without end, last at {here:?}")), took)
        }
    }

    /// Each race's landing on Reshanta.
    const LANDINGS: [(aion_data::QuestRace, &str, u32); 2] = [(aion_data::QuestRace::Elyos, "Teminon", 35), (aion_data::QuestRace::Asmodians, "Primum", 38)];

    /// Against the server data and the Reshanta navmesh: from each race's landing to the gate of every lower
    /// fortress, as the siege code goes there.
    #[test]
    fn abyss_landings_to_the_lower_fortresses() {
        use super::super::siege::{gather_spot, open_sky, siege_foes};
        use aion_data::SiegeRace;
        let Some(r) = Reshanta::load() else { return };
        let (data, nav, sky) = (&r.data, &r.nav, r.sky());
        for (race, name, landing) in LANDINGS {
            let l = data.travel.teleport_locations[&landing];
            let here = [l.x, l.y, l.z];
            let rides: Vec<Flight> = r.flights(race).into_iter().filter(|f| nav.find_path(here, xyz(f.start)).is_some()).collect();
            assert!(rides.iter().any(|f| f.seconds == 8.0), "{name}: a teleport within the Abyss, {rides:?}");
            for fort in [1131u32, 1132, 1141] {
                let set = &data.siege.fortresses[&fort].sets[&SiegeRace::Balaur];
                // (as `siege::muster_spot`: at the gate nearest to where they come from)
                let gate = set.gates.iter().map(|g| at([g.x, g.y, g.z])).min_by(|a, b| a.distance(&at(here)).total_cmp(&b.distance(&at(here)))).unwrap();
                let mut foes = siege_foes(&data.quests, set);
                foes.extend(super::super::danger::notice_ranges(&super::super::danger::foes(&data.quests, CORE_MAP, race)));
                let b = &set.bosses[0];
                let spot = gather_spot(nav, xyz(gate), [b.x, b.y, b.z], &foes, |g| open_sky(&sky.shields, g), |a, w| r.clear_walk(a, w)).unwrap_or_else(|| panic!("{name} -> {fort}: nowhere to gather"));
                for speed in [RUN_SPEED, 9.0] {
                    let mut starts = vec![(here, 0.0)];
                    starts.extend(rides.iter().map(|r| (xyz(r.end), 60.0 + r.seconds + TELEPORT_SECS)));
                    let started = Instant::now();
                    let trip = plan_flights(&data.travel, CORE_MAP, &r.graph, |a, b| sky.clear(a, b), &starts, xyz(spot), BASE_FLY_TIME, speed);
                    let ms = started.elapsed().as_millis();
                    let trip = trip.unwrap_or_else(|e| panic!("{name} -> {fort} at {speed} m/s: {e:?} ({ms} ms)"));
                    eprintln!(
                        "{name} -> {fort} at {speed} m/s: {} flights, {:.0} min{} ({ms} ms)",
                        trip.stops.len(),
                        trip.secs / 60.0,
                        if trip.start > 0 { format!(", after the teleport to loc {}", rides[trip.start - 1].loc_id) } else { String::new() }
                    );
                    assert!(ms < 5000, "{name} -> {fort}: planning took {ms} ms");
                    assert_eq!(trip.stops.last(), Some(&xyz(spot)));
                    r.check_hops(&(starts[trip.start].0, trip.stops), BASE_FLY_TIME, speed).unwrap_or_else(|e| panic!("{name} -> {fort}: {e}"));
                }
                // from the gathering spot on foot: to the gate, clear of the shield
                let path = nav.find_path(xyz(spot), xyz(gate)).unwrap_or_else(|| panic!("{name} -> {fort}: no walk from {spot:?} to the gate"));
                assert!(r.clear_walk(xyz(spot), &path), "{name} -> {fort}: the walk to the gate goes through the shield");
                // and on through the gate to the shield's generator
                let generator = set.generators.first().unwrap();
                let walk = nav.find_path(xyz(gate), [generator.x, generator.y, generator.z]).unwrap_or_else(|| panic!("{name} -> {fort}: no walk from the gate to the generator"));
                assert!(r.clear_walk(xyz(gate), &walk), "{name} -> {fort}: the walk to the generator goes through the shield");
            }
        }
    }

    /// Against the server's geodata: the shafts in the core's hole are free from top to bottom, with room around them.
    #[test]
    fn the_shafts_of_the_core() {
        let Some(r) = Reshanta::load() else { return };
        let sky = r.sky();
        for (dx, dy) in CORE_SHAFTS {
            for (x, y) in [(0.0, 0.0), (8.0, 0.0), (-8.0, 0.0), (0.0, 8.0), (0.0, -8.0)] {
                let at = |z: f32| [CORE[0] + dx + x, CORE[1] + dy + y, z];
                assert!(sky.clear(at(CORE_ABOVE[1]), at(CORE_BELOW[2])), "shaft {dx},{dy} at {x},{y}");
            }
        }
    }

    /// The same for the upper fortresses and the one in the core: to every gate that leads in from outside, without
    /// anything that makes one faster (9 m/s) and at the speed most bots had in the runs of 2026-12-31. To 1011 with the
    /// least flight time the bots go there with, and out again. All that fails is told at the end.
    #[test]
    fn abyss_landings_to_the_upper_fortresses() {
        use super::super::siege::{entrances, gather_spot, open_sky, siege_foes, staging_spot};
        use aion_data::{SiegeRace, SiegeSet};
        let Some(r) = Reshanta::load() else { return };
        let (data, nav, sky) = (&r.data, &r.nav, r.sky());
        let mut failed: Vec<String> = Vec::new();
        for (race, name, landing) in LANDINGS {
            let l = data.travel.teleport_locations[&landing];
            let here = [l.x, l.y, l.z];
            let rides = r.flights(race);
            let around = super::super::danger::notice_ranges(&super::super::danger::foes(&data.quests, CORE_MAP, race));
            for fort in [1211u32, 1251, 1221, 1231, 1241, 1011] {
                let set = &data.siege.fortresses[&fort].sets[&SiegeRace::Balaur];
                let gate_at = |i: usize| [set.gates[i].x, set.gates[i].y, set.gates[i].z];
                let b = &set.bosses[0];
                let mut foes = siege_foes(&data.quests, set);
                foes.extend(around.iter().copied());
                // (as `Bot::approach`)
                let doors = entrances(nav, set);
                let gather = |i: usize| gather_spot(nav, gate_at(i), [b.x, b.y, b.z], &foes, |g| open_sky(&sky.shields, g), |a, w| r.clear_walk(a, w));
                let mut places: Vec<(usize, Position, &str)> = doors.iter().filter_map(|&i| Some((i, gather(i)?, "safe"))).collect();
                if places.is_empty() {
                    let outside = SiegeSet { gates: doors.iter().map(|&i| set.gates[i]).collect(), ..set.clone() };
                    let spot = staging_spot(&outside, at(here), |p| nav.nearest_ground(p).filter(|g| open_sky(&sky.shields, g)));
                    places.extend(spot.and_then(|s| {
                        let gate = doors.iter().copied().min_by(|a, b| dist(gate_at(*a), xyz(s)).total_cmp(&dist(gate_at(*b), xyz(s))))?;
                        Some((gate, s, "right outside"))
                    }));
                }
                if places.is_empty() {
                    failed.push(format!("{name} -> {fort}: nowhere to land, gates {doors:?}"));
                }
                let mut line = Vec::new();
                for (gate, spot, kind) in places {
                    let mut fail = |what: String| failed.push(format!("{name} -> {fort} gate {gate}, {kind} at {:?}: {what}", xyz(spot)));
                    line.push(format!("gate {gate} ({kind})"));
                    match nav.find_path(xyz(spot), gate_at(gate)) {
                        None => fail("no walk to the gate".into()),
                        Some(walk) if !r.clear_walk(xyz(spot), &walk) => fail("the walk to the gate goes through the shield".into()),
                        Some(_) => {}
                    }
                    for (max_fp, speed) in [9.0f32, 12.42].map(|speed| (if fort == 1011 { (CORE_FLIGHT / speed + FP_MARGIN).ceil() as u32 } else { BASE_FLY_TIME }, speed)) {
                        // (`Bot::new_air_hop` takes it for a hall when none of the nearest ground has a flight to it)
                        let near: Vec<[f32; 3]> = r.graph.nearest_first(xyz(spot), LANDS_WITHIN).into_iter().filter(|s| open_above(nav.walls(), *s, ROOF)).take(LANDS_FROM).collect();
                        let flies = |s: &[f32; 3]| plan_air_route_with(&data.travel, CORE_MAP, at(*s), spot, max_fp, max_fp, speed, |a, b| sky.clear(a, b)).is_some();
                        if !near.is_empty() && !near.iter().any(flies) {
                            fail(format!("at {speed} m/s the bots think nobody can land there"));
                        }
                        let (way, took) = r.journey(&rides, here, xyz(spot), max_fp, speed);
                        let (slowest, all) = (took.iter().copied().max().unwrap_or(0), took.iter().sum::<u128>());
                        if slowest >= 5000 {
                            fail(format!("at {speed} m/s planning took {slowest} ms"));
                        }
                        // out of the core again
                        if fort == 1011 {
                            let (out, took) = r.journey(&rides, xyz(spot), here, max_fp, speed);
                            match out {
                                Ok((parts, secs)) => {
                                    line.push(format!("out {:.0} min ({} ms)", secs / 60.0, took.iter().sum::<u128>()));
                                    parts.iter().filter_map(|p| r.check_hops(p, max_fp, speed).err()).for_each(|e| fail(format!("out at {speed} m/s: {e}")));
                                }
                                Err(e) => fail(format!("no way out at {speed} m/s: {e} ({took:?} ms)")),
                            }
                        }
                        match way {
                            Ok((parts, secs)) => {
                                line.push(format!("{max_fp} s {speed} m/s: {} flights, {:.0} min ({all} ms)", parts.iter().map(|p| p.1.len()).sum::<usize>(), secs / 60.0));
                                for part in &parts {
                                    if let Err(e) = r.check_hops(part, max_fp, speed) {
                                        fail(format!("at {speed} m/s: {e}"));
                                    }
                                }
                            }
                            Err(e) => {
                                line.push(format!("{max_fp} s {speed} m/s: no way ({all} ms)"));
                                fail(format!("at {speed} m/s: {e}"));
                            }
                        }
                    }
                }
                eprintln!("{name} -> {fort}: {}", line.join(", "));
            }
        }
        assert!(failed.is_empty(), "{} failed:\n{}", failed.len(), failed.join("\n"));
    }

    /// Against the server data and the navmeshes: which artifacts the bots could take before the siege of each
    /// fortress, Balaur-held: ground for a kisk with a walk or one flight to the gate, and a place to gather. For the lower
    /// fortresses also the way there from each race's landing.
    #[test]
    fn artifacts_before_the_sieges() {
        use super::super::{artifact, danger, siege};
        use aion_data::{QuestRace, SiegeRace};
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let all_shields = aion_nav::shields::read_shields(&navdir);
        for map in [400010000u32, 210050000, 220070000, 600090000] {
            let Ok(file) = aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, map)) else {
                eprintln!("no nav/{map}.nav, skipping");
                continue;
            };
            let nav = NavMap::new(file).with_geo(Some(geo_of(&dir)));
            nav.load_all();
            let shields: Vec<&aion_nav::Shield> = all_shields.get(&map).into_iter().flatten().collect();
            let mut forts: Vec<_> = data.siege.fortresses.values().filter(|f| f.world == map).collect();
            forts.sort_by_key(|f| f.id);
            for race in [QuestRace::Elyos, QuestRace::Asmodians] {
                let mut foes = danger::notice_ranges(&danger::foes(&data.quests, map, race));
                for a in data.siege.artifacts.values().filter(|a| a.world == map) {
                    foes.extend(siege::siege_foes(&data.quests, &a.sets[&SiegeRace::Balaur]));
                }
                for f in &forts {
                    let Some(set) = f.sets.get(&SiegeRace::Balaur).filter(|s| !s.bosses.is_empty()) else { continue };
                    let mut foes = foes.clone();
                    foes.extend(siege::siege_foes(&data.quests, set));
                    let boss = [set.bosses[0].x, set.bosses[0].y, set.bosses[0].z];
                    let gates: Vec<_> = set.gates.iter().map(|g| [g.x, g.y, g.z]).collect();
                    let clear = |a: [f32; 3], w: &[[f32; 3]]| shields.iter().all(|s| !s.crossed_by_path(a, w));
                    let landings: Vec<_> = gates.iter().map(|g| siege::gather_spot(&nav, *g, boss, &foes, |q| siege::open_sky(&shields, q), clear)).collect();
                    let landing = landings.iter().flatten().next().map_or(gates[0], |p| xyz(*p));
                    let doors = data.siege.fortresses.values().flat_map(|f| f.sets.values()).flat_map(|s| &s.gates).filter_map(|g| g.static_id).collect();
                    let sky = Sky { shields: shields.clone(), walls: nav.walls(), gates: doors, core: true };
                    let flight = |a: [f32; 3], b: [f32; 3]| match plan_air_route_with(&data.travel, map, at(a), at(b), BASE_FLY_TIME, BASE_FLY_TIME, 9.0, |a, b| sky.clear(a, b)) {
                        Some(AirRoute::Go(c)) => Some(aion_nav::query::path_len(a, &c.iter().map(|p| xyz(*p)).collect::<Vec<_>>())),
                        _ => None,
                    };
                    let started = std::time::Instant::now();
                    let found = artifact::options(&data, &nav, &shields, f.id, boss, &gates, landing, &foes, |_| SiegeRace::Balaur, flight);
                    let ms = started.elapsed().as_millis();
                    eprintln!("{} {race:?}: {} artifacts ({ms} ms)", f.id, found.len());
                    for p in &found {
                        eprintln!("    {}: kisk {:?}, {:.0} m to the gate{}, gather {:?}", p.id, p.kisk, p.way, if p.by_air { " by air" } else { "" }, p.gather);
                        let k = xyz(p.kisk);
                        assert!(!data.siege.kisk_forbidden(map, k[0], k[1], k[2]) && !forts.iter().any(|f| f.inside(k[0], k[1], k[2])));
                    }
                    if ![1131, 1132, 1141].contains(&f.id) {
                        continue;
                    }
                    assert!(found.len() >= 2, "{} {race:?}: {found:?}", f.id);
                    // (why the others near it won't do)
                    for a in data.siege.artifacts.values().filter(|a| a.world == map && !found.iter().any(|p| p.id == a.id)) {
                        let b = &a.sets[&SiegeRace::Balaur].bosses[0];
                        let from = [b.x, b.y, b.z];
                        let straight = gates.iter().map(|g| aion_nav::query::path_len(from, &[*g])).fold(f32::MAX, f32::min);
                        if straight <= 600.0 {
                            let walk = nav.nearest_ground(from).and_then(|p| gates.iter().filter_map(|g| Some(aion_nav::query::path_len(p, &nav.find_path(p, *g)?))).min_by(f32::total_cmp));
                            let by_air = nav.nearest_ground(from).and_then(|p| flight(p, landing));
                            eprintln!("    not {}: walk to a gate {walk:?}, by air {by_air:?}, {straight:.0} m straight", a.id);
                        }
                    }
                    // (the artifacts' guards count among the foes: there must still be ground to land on)
                    assert!(landings.iter().all(|l| l.is_some()), "{}: nowhere to land off a gate: {landings:?}", f.id);
                    let graph = AirGraph::new(open_spots(&nav));
                    let l = &data.travel.teleport_locations[if race == QuestRace::Elyos { &35 } else { &38 }];
                    let here = [l.x, l.y, l.z];
                    let mut starts = vec![(here, 0.0)];
                    let flights = crate::quests::flights(&data, race);
                    starts.extend(flights[&map].iter().filter(|f| f.fortress.is_none() && (f.end.x, f.end.y) != (0.0, 0.0) && nav.find_path(here, xyz(f.start)).is_some()).map(|f| (xyz(f.end), 60.0)));
                    for p in &found {
                        let trip = plan_flights(&data.travel, map, &graph, |a, b| sky.clear(a, b), &starts, xyz(p.gather), BASE_FLY_TIME, RUN_SPEED);
                        let trip = trip.unwrap_or_else(|e| panic!("{race:?} -> {}: {e:?}", p.id));
                        eprintln!("    {}: {:.0} min from the landing", p.id, trip.secs / 60.0);
                    }
                }
            }
        }
    }
}
