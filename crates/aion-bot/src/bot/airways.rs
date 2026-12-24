//! Getting across open air (the Abyss): a route of flights from island to island.
//!
//! One flight lasts as long as the flight time (60 s at first), so a goal farther off is flown
//! to in hops: land, wait for the flight time to come back, take off again. The islands of
//! Reshanta don't lie on straight lines, so the hops are searched (A*) over landing spots all
//! over the map (`NavMap::landing_spots`), each leg a flight `plan_air_route_with` accepts: inside
//! the fly area, within a full flight time, and not through the shield of a fortress that isn't
//! ours (the server kills who touches one). A teleporter or flight transport on the island we
//! stand on is another way to start: the search begins at its landing as well, with what it
//! takes to get there as a head start to make up for.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::sync::{Arc, LazyLock, Mutex};

use aion_nav::NavMap;
use aion_proto::game::types::Position;
use tracing::info;

use super::{plan_air_route_with, AirRoute, Bot, BASE_FLY_TIME, FLY_REUSE, FP_MARGIN, RUN_SPEED};
use crate::quests::Flight;

/// Landing spots: one per box of this many meters (horizontal, height) with navmesh in it.
const SPOT_CELL: f32 = 40.0;
const SPOT_CELL_Z: f32 = 30.0;
/// Index cell of the spots.
const GRID: f32 = 128.0;
/// Flight time comes back at 1 per 2 s on the ground: a second flown costs three.
const REGEN_FACTOR: f32 = 3.0;
/// Nodes looked at before a search gives up.
const MAX_EXPANSIONS: usize = 6000;
/// Dialog, animation and loading of a teleport, in seconds.
const TELEPORT_SECS: f32 = 15.0;
/// A plan is followed while we are this close to where its last hop should have landed us.
const ON_PLAN: f32 = 20.0;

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

#[derive(PartialEq)]
struct Open {
    f: f32,
    g: f32,
    node: usize,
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

/// The quickest chain of flights to `to` from one of `starts` (a position and the seconds it
/// takes to get there first). `flight(a, b)`: the seconds in the air of a flight from `a` to
/// `b`, `None` when there is none; `reach`: no flight spans more; `speed`: for the estimate of
/// what is left. A hop costs its flight, the wait for the flight time it used, and `per_hop`.
pub(super) fn plan_trip(
    graph: &AirGraph,
    starts: &[([f32; 3], f32)],
    to: [f32; 3],
    reach: f32,
    speed: f32,
    per_hop: f32,
    flight: impl Fn([f32; 3], [f32; 3]) -> Option<f32>,
) -> Option<Trip> {
    let n = graph.nodes.len();
    // node ids: spots, then the goal, then the starts
    let goal = n;
    let pos = |i: usize| if i < n { graph.nodes[i] } else if i == goal { to } else { starts[i - n - 1].0 };
    // (the least a meter costs: flown at `speed`, no waiting)
    let h = |i: usize| dist(pos(i), to) / speed.max(0.1);
    let mut best: HashMap<usize, f32> = HashMap::new();
    let mut prev: HashMap<usize, usize> = HashMap::new();
    let mut open = BinaryHeap::new();
    for (i, (_, head)) in starts.iter().enumerate() {
        let id = n + 1 + i;
        best.insert(id, *head);
        open.push(Open { f: head + h(id), g: *head, node: id });
    }
    let mut expanded = 0;
    while let Some(Open { g, node, .. }) = open.pop() {
        if best.get(&node).is_some_and(|b| g > *b) {
            continue;
        }
        if node == goal {
            let mut stops = Vec::new();
            let mut at = goal;
            while at <= goal {
                stops.push(pos(at));
                at = prev[&at];
            }
            stops.reverse();
            return Some(Trip { start: at - n - 1, stops, secs: g });
        }
        expanded += 1;
        if expanded > MAX_EXPANSIONS {
            return None;
        }
        let here = pos(node);
        let mut next: Vec<usize> = graph.near(here, reach).into_iter().map(|i| i as usize).filter(|i| *i != node).collect();
        if dist(here, to) <= reach {
            next.push(goal);
        }
        for m in next {
            // (cheapest possible first: skips the flight check for what can't improve)
            let least = g + dist(here, pos(m)) / speed.max(0.1) * REGEN_FACTOR + per_hop;
            if best.get(&m).is_some_and(|b| *b <= least) {
                continue;
            }
            let Some(secs) = flight(here, pos(m)) else { continue };
            let cost = g + secs * REGEN_FACTOR + per_hop;
            if best.get(&m).is_none_or(|b| cost < *b) {
                best.insert(m, cost);
                prev.insert(m, node);
                open.push(Open { f: cost + h(m), g: cost, node: m });
            }
        }
    }
    None
}

/// `plan_trip` with the game's flights: inside the fly area of `map`, within a full flight time
/// `max_fp` at `speed`, clear of `shields`.
#[allow(clippy::too_many_arguments)]
pub(super) fn plan_flights(
    t: &aion_data::TravelData,
    map: u32,
    graph: &AirGraph,
    shields: &[&aion_nav::Shield],
    starts: &[([f32; 3], f32)],
    to: [f32; 3],
    max_fp: u32,
    speed: f32,
) -> Option<Trip> {
    let flight = |a: [f32; 3], b: [f32; 3]| match plan_air_route_with(t, map, at(a), at(b), max_fp, max_fp, speed, |p, q| shields.iter().all(|s| !s.crossed_by(p, q))) {
        Some(AirRoute::Go(c)) => Some(aion_nav::query::path_len(a, &c.iter().map(|p| xyz(*p)).collect::<Vec<_>>()) / speed),
        _ => None,
    };
    let reach = (max_fp as f32 - FP_MARGIN) * speed;
    plan_trip(graph, starts, to, reach, speed, FLY_REUSE.as_secs_f32(), flight)
}

/// The landing spots by map, built from the navmesh the first time a bot needs them.
static GRAPHS: LazyLock<Mutex<HashMap<u32, Arc<AirGraph>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) fn graph_of(nav: &NavMap) -> Arc<AirGraph> {
    let mut graphs = GRAPHS.lock().unwrap();
    graphs
        .entry(nav.map_id())
        .or_insert_with(|| {
            let g = AirGraph::new(nav.landing_spots(SPOT_CELL, SPOT_CELL_Z));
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
}

/// The trip we are on: its goal and the landings still ahead.
#[derive(Debug, Default)]
pub(super) struct AirPlan {
    to: Option<Position>,
    ahead: Vec<Position>,
    /// Where the hop we last took lands.
    landing: Option<Position>,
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
                if let Some(route) = self.air_route(from, stop) {
                    if matches!(route, AirRoute::Go(_)) {
                        self.air_plan.ahead.remove(0);
                        self.air_plan.landing = Some(stop);
                    }
                    return Some(AirStep::Fly(stop, route));
                }
            }
        }
        self.air_plan = AirPlan::default();
        let max_fp = if self.world.max_fp > 0 { self.world.max_fp } else { BASE_FLY_TIME };
        let speed = self.fly_speed();
        let graph = graph_of(nav);
        // teleports and flight transports whose NPC we can walk to
        let now = std::time::Instant::now();
        let mut rides: Vec<(Flight, f32)> = Vec::new();
        let mut walks: HashMap<u32, Option<f32>> = HashMap::new();
        for f in travel.flights(&self.world) {
            if self.bad_flights.get(&(f.npc, f.loc_id)).is_some_and(|t| now.duration_since(*t) < super::BAD_FLIGHT_FOR) || self.ridden_in_vain(f, to) {
                continue;
            }
            let key = (f.start.x as i32 as u32) ^ (f.start.y as i32 as u32).rotate_left(16) ^ f.npc;
            let walk = *walks.entry(key).or_insert_with(|| nav.find_path(xyz(from), xyz(f.start)).map(|c| aion_nav::query::path_len(xyz(from), &c)));
            if let Some(walk) = walk {
                rides.push((*f, walk / RUN_SPEED + f.seconds + TELEPORT_SECS));
            }
        }
        let mut starts = vec![(xyz(from), 0.0)];
        starts.extend(rides.iter().map(|(f, secs)| (xyz(f.end), *secs)));
        let shields = self.enemy_shields();
        let trip = plan_flights(&travel.data.travel, self.world.world_id, &graph, &shields, &starts, xyz(to), max_fp, speed)?;
        info!(?from, ?to, hops = trip.stops.len(), secs = trip.secs as u32, ride = trip.start > 0, "a way through the air");
        if trip.start > 0 {
            return Some(AirStep::Ride(rides[trip.start - 1].0));
        }
        let stop = at(trip.stops[0]);
        let route = self.air_route(from, stop)?;
        self.air_plan.to = Some(to);
        self.air_plan.ahead = trip.stops.iter().skip(1).map(|p| at(*p)).collect();
        if matches!(route, AirRoute::Go(_)) {
            self.air_plan.landing = Some(stop);
        } else {
            // (still here when the wait is over: the plan is made again)
            self.air_plan = AirPlan::default();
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
        plan_trip(graph, starts, to, 300.0, 10.0, 11.0, flight)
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
    fn spots_near_a_point() {
        let g = AirGraph::new(vec![[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [0.0, 0.0, 400.0], [900.0, 900.0, 0.0]]);
        assert_eq!(g.len(), 4);
        let mut near = g.near([10.0, 0.0, 0.0], 150.0);
        near.sort_unstable();
        assert_eq!(near, vec![0, 1]);
        assert!(g.near([5000.0, 5000.0, 0.0], 100.0).is_empty());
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
        let nav = NavMap::new(file);
        nav.load_all();
        let graph = AirGraph::new(nav.landing_spots(SPOT_CELL, SPOT_CELL_Z));
        let from = [1078.0, 2839.0, 1636.0];
        for player in [[2490.858, 2752.3533, 1563.5763], [2499.0176, 2746.2039, 1567.3938]] {
            assert!(nav.find_path(from, player).is_none());
            let ground = graph.nearest(player, |n| super::super::siege::open_sky(&shields, n)).unwrap();
            let trip = plan_flights(&data.travel, map, &graph, &shields, &[(from, 0.0)], ground, BASE_FLY_TIME, RUN_SPEED).unwrap_or_else(|| panic!("no way to {player:?}"));
            eprintln!("to {player:?}: {} flights, {:.0} min, the last to {ground:?}, {:.0} m from them", trip.stops.len(), trip.secs / 60.0, at(ground).distance(&at(player)));
            assert!(trip.stops.len() >= 2);
            assert!(at(ground).distance(&at(player)) < 150.0);
        }
    }

    /// Against the server data and the Reshanta navmesh (`AION_STATIC_DATA`, `nav/400010000.nav`,
    /// `nav/shields.txt`): from each race's landing to the gate of every lower fortress, as the
    /// siege code goes there.
    #[test]
    fn abyss_landings_to_the_lower_fortresses() {
        use super::super::siege::{gather_spot, open_sky, siege_foes};
        use aion_data::{QuestRace, SiegeRace};
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let navdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let map = 400010000u32;
        let (Ok(file), shields) = (aion_nav::NavFile::read(&aion_nav::NavFile::path(&navdir, map)), aion_nav::shields::read_shields(&navdir)) else {
            eprintln!("no nav/{map}.nav, skipping");
            return;
        };
        let Some(shields) = shields.get(&map) else {
            eprintln!("no nav/shields.txt (aion-nav-build --shields), skipping");
            return;
        };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let nav = NavMap::new(file);
        nav.load_all();
        let started = std::time::Instant::now();
        let graph = AirGraph::new(nav.landing_spots(SPOT_CELL, SPOT_CELL_Z));
        eprintln!("{} landing spots ({} ms), {} shields", graph.len(), started.elapsed().as_millis(), shields.len());
        assert!(graph.len() > 500);
        // every fortress Balaur-held: all shields are deadly
        let shields: Vec<&aion_nav::Shield> = shields.iter().collect();
        let t = &data.travel;
        let clear = |a: [f32; 3], b: [f32; 3]| shields.iter().all(|s| !s.crossed_by(a, b));
        for (race, name, landing) in [(QuestRace::Elyos, "Teminon", 35u32), (QuestRace::Asmodians, "Primum", 38)] {
            let l = t.teleport_locations[&landing];
            let here = [l.x, l.y, l.z];
            // teleports and flight transports of the landing's teleporters (not into fortresses)
            let flights = crate::quests::flights(&data, race);
            let rides: Vec<&Flight> = flights[&map]
                .iter()
                .filter(|f| f.fortress.is_none() && (f.end.x, f.end.y) != (0.0, 0.0))
                .filter(|f| nav.find_path(here, xyz(f.start)).is_some())
                .collect();
            assert!(rides.iter().any(|f| f.seconds == 8.0), "{name}: a teleport within the Abyss, {rides:?}");
            for fort in [1131u32, 1132, 1141] {
                let f = &data.siege.fortresses[&fort];
                let set = &f.sets[&SiegeRace::Balaur];
                // (as `siege::muster_spot`: at the gate nearest to where they come from)
                let gate = set.gates.iter().map(|g| at([g.x, g.y, g.z])).min_by(|a, b| a.distance(&at(here)).total_cmp(&b.distance(&at(here)))).unwrap();
                let mut foes = siege_foes(&data.quests, set);
                foes.extend(super::super::danger::notice_ranges(&super::super::danger::foes(&data.quests, map, race)));
                let b = &set.bosses[0];
                let clear_walk = |a: [f32; 3], w: &[[f32; 3]]| shields.iter().all(|s| !s.crossed_by_path(a, w));
                let spot = gather_spot(&nav, xyz(gate), [b.x, b.y, b.z], &foes, |g| open_sky(&shields, g), clear_walk).unwrap_or_else(|| panic!("{name} -> {fort}: nowhere to gather"));
                for speed in [RUN_SPEED, 9.0] {
                    let mut starts = vec![(here, 0.0)];
                    starts.extend(rides.iter().map(|r| (xyz(r.end), 60.0 + r.seconds + TELEPORT_SECS)));
                    let started = std::time::Instant::now();
                    let trip = plan_flights(t, map, &graph, &shields, &starts, xyz(spot), BASE_FLY_TIME, speed);
                    let ms = started.elapsed().as_millis();
                    let Some(trip) = trip else { panic!("{name} -> {fort} at {speed} m/s: no way ({ms} ms)") };
                    eprintln!(
                        "{name} -> {fort} at {speed} m/s: {} flights, {:.0} min{} ({ms} ms)",
                        trip.stops.len(),
                        trip.secs / 60.0,
                        if trip.start > 0 { format!(", after the teleport to loc {}", rides[trip.start - 1].loc_id) } else { String::new() }
                    );
                    assert!(ms < 5000, "{name} -> {fort}: planning took {ms} ms");
                    assert_eq!(trip.stops.last(), Some(&xyz(spot)));
                    // every leg is a flight of one flight time that stays clear of the shields,
                    // and every landing but the last is on the navmesh
                    let mut prev = starts[trip.start].0;
                    for (i, stop) in trip.stops.iter().enumerate() {
                        let Some(AirRoute::Go(c)) = plan_air_route_with(t, map, at(prev), at(*stop), BASE_FLY_TIME, BASE_FLY_TIME, speed, clear) else {
                            panic!("{name} -> {fort}: leg {i} {prev:?} -> {stop:?} is no flight")
                        };
                        let corners: Vec<[f32; 3]> = c.iter().map(|p| xyz(*p)).collect();
                        assert!(aion_nav::query::path_len(prev, &corners) / speed + FP_MARGIN <= BASE_FLY_TIME as f32);
                        assert!(shields.iter().all(|s| !s.crossed_by_path([prev[0], prev[1], prev[2] + 1.0], &corners)));
                        assert!(nav.snap(*stop).is_some(), "{name} -> {fort}: landing {stop:?} is off the navmesh");
                        prev = *stop;
                    }
                }
                // from the gathering spot on foot: to the gate, clear of the shield
                let path = nav.find_path(xyz(spot), xyz(gate)).unwrap_or_else(|| panic!("{name} -> {fort}: no walk from {spot:?} to the gate"));
                assert!(shields.iter().all(|s| !s.crossed_by_path(xyz(spot), &path)), "{name} -> {fort}: the walk to the gate goes through the shield");
                // and on through the gate to the shield's generator
                let generator = set.generators.first().unwrap();
                let walk = nav.find_path(xyz(gate), [generator.x, generator.y, generator.z]).unwrap_or_else(|| panic!("{name} -> {fort}: no walk from the gate to the generator"));
                assert!(shields.iter().all(|s| !s.crossed_by_path(xyz(gate), &walk)), "{name} -> {fort}: the walk to the generator goes through the shield");
            }
        }
    }
}
