//! Jumps, drops and glides between parts of the navmesh that walking doesn't connect.
//!
//! The navmesh only has walkable ground: a ledge to jump onto, a drop to walk off or a gap to
//! jump over leaves two pieces with no path between them. [`NavMap::find_leap`] looks for one
//! such move near the two ends of a failed path query: at the open edges of the goal's piece
//! (or ours), a point just beyond the edge on the other piece, within the jump/drop/glide limits.
//! Tile seams count as open edges too: where the stitch pass couldn't join two tiles (heights
//! that don't match), the seam is exactly where walking stops. Seams that are joined only cost a
//! few probes, since a leap is only looked for when walking failed and its ends are checked.
//!
//! The server (`PlayerMoveController`) takes fall damage only beyond 10 m (lethal from 50 m) and
//! none while gliding; it doesn't check jumps against anything solid, so we do (`walls`).

use std::collections::HashMap;
use std::sync::Arc;

use landmass::{PointSampleDistance3d, Vec3};

use crate::query::{path_len, NavMap};
use crate::TileMesh;

/// An open edge of the navmesh (no polygon on its outer side within the tile), with the unit
/// outward normal in the horizontal plane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OpenEdge {
    pub a: [f32; 3],
    pub b: [f32; 3],
    pub out: [f32; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeapKind {
    /// Walk off an edge onto lower ground (no jump needed).
    Drop,
    /// Jump: up onto a ledge, or across a gap.
    Jump,
    /// Glide down (Daevas): long drops and wide gaps.
    Glide,
}

/// A move off the navmesh from `from` (on one piece) to `to` (on another).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Leap {
    pub from: [f32; 3],
    pub to: [f32; 3],
    pub kind: LeapKind,
}

/// What the character can do.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LeapLimits {
    /// Highest drop on foot (fall damage starts above 10 m).
    pub drop: f32,
    /// Highest ledge a jump reaches.
    pub jump_up: f32,
    /// Widest gap a jump crosses.
    pub gap: f32,
    /// Gliding (Daevas only): highest drop and widest gap.
    pub glide: Option<(f32, f32)>,
}

impl Default for LeapLimits {
    fn default() -> Self {
        Self { drop: 9.5, jump_up: 1.5, gap: 3.5, glide: None }
    }
}

/// Edges to look at around each end, and path queries to spend.
const SEARCH_RADIUS: f32 = 40.0;
const MAX_EDGES: usize = 60;
const MAX_QUERIES: usize = 40;
const JUMP_DISTANCES: [f32; 4] = [0.8, 1.6, 2.6, 3.5];
const GLIDE_DISTANCES: [f32; 4] = [5.0, 8.0, 12.0, 16.0];
/// Longer glides, only for getting off a piece with nowhere to go ([`NavMap::find_way_off`]).
const LONG_GLIDE_DISTANCES: [f32; 4] = [24.0, 32.0, 45.0, 60.0];
/// [`NavMap::through_floor`]: walkable ground this far above the lower end of a leap is a floor
/// or ceiling in the way (less is the lower end's own ground, or a step).
const CLEAR_ABOVE: f32 = 1.0;
/// … up to this far above the upper end (the upper end's own level counts: a floor going on
/// over the landing at the height we leave from is ground we'd stand on, not fall through).
const CLEAR_OVER: f32 = 0.5;
/// Room a fall needs over its landing above the height it starts from, and a jump up over its
/// start above the ledge (a body getting up there), against the builder's ceilings.
const FALL_ROOM: f32 = 0.3;
const JUMP_ROOM: f32 = 1.0;
/// Navmesh files built before 2026-12-23 know no ceiling this far or farther above the ground (a
/// byte of 0.2 m cells), and newer ones leave out those over only a part of a polygon.
const CEILING_SEEN: f32 = 51.0;
/// [`NavMap::narrow_opening`]: how far to each side of a fall its upper floor is looked for
/// (each look reaches 0.5 m around), and how much its height may differ there.
const OPENING_LOOKS: [f32; 2] = [0.6, 1.2];
const OPENING_DZ: f32 = 1.0;
/// [`NavMap::find_way_off`] looks for landings in bands this high (one tall band would only
/// find the surface nearest its middle).
const WAY_OFF_BAND: f32 = 8.0;
/// A landing that leads nowhere either is only taken this much lower down (m): between ledges of
/// one height the search would hop for ever (2026-12-23: in the Abyss gate's chamber under
/// Eltnen's town it jumped between the pieces round the gate's frame, 2 m apart).
const WAY_OFF_LOWER: f32 = 2.0;
/// Landings [`NavMap::find_way_off`] checks, lowest first, each this far from the others; one
/// from which ground this far away can be walked to leads somewhere.
const WAY_OFF_CHECKS: usize = 12;
const WAY_OFF_APART: f32 = 6.0;
const WAY_OFF_LEADS: f32 = 100.0;
/// [`NavMap::confined`]: directions looked in, and how far above and below.
const CONFINED_DIRECTIONS: usize = 12;
const CONFINED_UP: f32 = 60.0;
const CONFINED_DOWN: f32 = 240.0;

/// Edges of a tile that border no other polygon of the tile (seams with the neighbouring tile
/// included, see the module comment).
pub fn open_edges(tile: &TileMesh, _bounds: ([f32; 2], [f32; 2])) -> Vec<OpenEdge> {
    let mut count: HashMap<(u16, u16), (u32, (u16, u16))> = HashMap::new();
    for poly in &tile.polygons {
        for i in 0..poly.len() {
            let (p, q) = (poly[i], poly[(i + 1) % poly.len()]);
            count.entry((p.min(q), p.max(q))).or_insert((0, (p, q))).0 += 1;
        }
    }
    let mut out = Vec::new();
    for (_, (n, (p, q))) in count {
        if n != 1 {
            continue;
        }
        let (a, b) = (tile.vertices[p as usize], tile.vertices[q as usize]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len = (dx * dx + dy * dy).sqrt();
        if len < 0.3 {
            continue;
        }
        // counter-clockwise polygons: the outside is on the right of a → b
        out.push(OpenEdge { a, b, out: [dy / len, -dx / len] });
    }
    out
}

/// Classifies a move from `from` to `to` (`d`: horizontal distance) against the limits.
pub fn leap_kind(from: [f32; 3], to: [f32; 3], d: f32, l: &LeapLimits) -> Option<LeapKind> {
    let rise = to[2] - from[2];
    if d <= l.gap && rise <= l.jump_up && -rise <= l.drop {
        // a drop of more than a step with no gap to clear is just walking off the edge
        return Some(if rise < -0.6 && d <= 1.8 { LeapKind::Drop } else { LeapKind::Jump });
    }
    let (glide_drop, glide_gap) = l.glide?;
    // a glide loses height: at least a third of the distance flown, and some to start with
    (rise <= -2.0 && -rise <= glide_drop && d <= glide_gap && -rise >= d / 3.0).then_some(LeapKind::Glide)
}

fn edge_points(e: &OpenEdge) -> Vec<[f32; 3]> {
    let len = ((e.b[0] - e.a[0]).powi(2) + (e.b[1] - e.a[1]).powi(2)).sqrt();
    let n = if len > 6.0 { 3 } else if len > 2.5 { 2 } else { 1 };
    (0..n)
        .map(|i| {
            let k = (i as f32 + 0.5) / n as f32;
            [e.a[0] + (e.b[0] - e.a[0]) * k, e.a[1] + (e.b[1] - e.a[1]) * k, e.a[2] + (e.b[2] - e.a[2]) * k]
        })
        .collect()
}

impl NavMap {
    /// Open edges of the tiles within `radius` of `center` (cached per tile).
    pub fn open_edges_near(&self, center: [f32; 3], radius: f32) -> Vec<OpenEdge> {
        let g = &self.file.grid;
        let tile = |v: f32, o: f32, n: u32| (((v - o) / g.tile_size).floor().max(0.0) as u32).min(n.saturating_sub(1));
        let (x0, x1) = (tile(center[0] - radius, g.origin[0], g.tiles_x), tile(center[0] + radius, g.origin[0], g.tiles_x));
        let (y0, y1) = (tile(center[1] - radius, g.origin[1], g.tiles_y), tile(center[1] + radius, g.origin[1], g.tiles_y));
        let mut edges = Vec::new();
        for x in x0..=x1 {
            for y in y0..=y1 {
                let cached = self.edges.lock().unwrap().get(&(x, y)).cloned();
                let list = match cached {
                    Some(l) => l,
                    None => {
                        let min = [g.origin[0] + x as f32 * g.tile_size, g.origin[1] + y as f32 * g.tile_size];
                        let max = [min[0] + g.tile_size, min[1] + g.tile_size];
                        let l = Arc::new(match self.file.tile((x, y)) {
                            Some(Ok(t)) => open_edges(&t, (min, max)),
                            _ => Vec::new(),
                        });
                        self.edges.lock().unwrap().insert((x, y), l.clone());
                        l
                    }
                };
                edges.extend(list.iter().filter(|e| {
                    let m = [(e.a[0] + e.b[0]) / 2.0, (e.a[1] + e.b[1]) / 2.0];
                    (m[0] - center[0]).powi(2) + (m[1] - center[1]).powi(2) <= radius * radius
                }));
            }
        }
        edges
    }

    /// A navmesh point near `(x, y)` whose height is within `[z_min, z_max]`.
    fn sample_between(&self, x: f32, y: f32, z_min: f32, z_max: f32) -> Option<[f32; 3]> {
        let mid = (z_min + z_max) / 2.0;
        let half = (z_max - z_min) / 2.0;
        let dist = PointSampleDistance3d {
            horizontal_distance: 0.5,
            distance_above: half,
            distance_below: half,
            vertical_preference_ratio: 1.0,
            animation_link_max_vertical_distance: 0.5,
        };
        self.ensure_tiles([x, y], [x, y]);
        let loaded = self.loaded.read().unwrap();
        let p = loaded.archipelago.sample_point(Vec3::new(x, y, mid), &dist).ok()?.point().to_array();
        (p[2] >= z_min - 0.01 && p[2] <= z_max + 0.01).then_some(p)
    }

    /// Whether a leap from `from` to `to` would pass through solid geometry over its lower end:
    /// the builder's ceiling there (`TileMesh::ceilings`) below the upper end (a fall through a
    /// floor, a jump into a ceiling), or a navmesh layer between the two heights over it (files
    /// without ceilings). Seen 2026-11-27: a "drop" off Pandaemonium's arena floor to the
    /// underside of a stair 8 m under that same floor; a signboard by the edge had eroded the
    /// floor's polygons away over the landing, so only the ceiling shows it.
    /// And with the geodata at hand, whatever else is solid on the way ([`crate::Walls`]): 48 of the 79
    /// leaps off pieces that lead nowhere in the logs to 2026-12-25 went through a floor or wall.
    pub fn through_floor(&self, from: [f32; 3], to: [f32; 3]) -> bool {
        let (lo, hi, room) = if to[2] < from[2] { (to, from, FALL_ROOM) } else { (from, to, JUMP_ROOM) };
        if self.ceiling(lo).is_some_and(|c| c < hi[2] + room) {
            return true;
        }
        let (bottom, top) = (lo[2] + CLEAR_ABOVE, hi[2] + CLEAR_OVER);
        if top > bottom && self.sample_between(lo[0], lo[1], bottom, top).is_some() {
            return true;
        }
        (to[2] < from[2] && hi[2] - lo[2] >= CEILING_SEEN && self.narrow_opening(lo, hi[2])) || self.walls().is_some_and(|w| w.leap_blocked(from, to, &[]))
    }

    /// Whether the navmesh at height `level` lies close by on two opposite sides of `at` (within
    /// 1.7 m): the hole in it is the floor eroded round an obstacle standing on it, or too narrow to
    /// fall through. For falls so deep that no ceiling shows the floor. Seen 2026-12-23: bots in the
    /// Abyss gate's chamber under Eltnen's town (z 142.8) glided through its floor at the foot of the
    /// gate's frame, a 2 m hole in the navmesh, to the terrain 143 m below, walled in all round.
    fn narrow_opening(&self, at: [f32; 3], level: f32) -> bool {
        (0..4).any(|i| {
            let angle = i as f32 * std::f32::consts::FRAC_PI_4;
            [1.0, -1.0].iter().all(|side| {
                let (dx, dy) = (side * angle.cos(), side * angle.sin());
                OPENING_LOOKS.iter().any(|r| {
                    self.sample_between(at[0] + dx * r, at[1] + dy * r, level - OPENING_DZ, level + OPENING_DZ)
                        // (on that side, not beside or behind)
                        .is_some_and(|p| (p[0] - at[0]) * dx + (p[1] - at[1]) * dy > 0.2)
                })
            })
        })
    }

    /// When `from` can't walk to `to`: a path from `from` to the start of a jump, drop or glide
    /// that lands where `to` can be walked to (or from where it can), or `None`.
    pub fn find_leap(&self, from: [f32; 3], to: [f32; 3], limits: &LeapLimits) -> Option<(Vec<[f32; 3]>, Leap)> {
        // the longer distances for a glide, or for a gap wider than a jump's
        let distances: Vec<f32> = JUMP_DISTANCES
            .iter()
            .chain(GLIDE_DISTANCES.iter().filter(|d| limits.glide.is_some() || **d <= limits.gap))
            .copied()
            .collect();
        // heights below the edge to look at: a jump's (drop) first, then a glide's. Sampling one
        // tall band finds the surface nearest its middle, so a Daeva's 45 m band would miss the
        // ledge right below the edge.
        let bands: Vec<(f32, f32)> = std::iter::once((0.0, limits.drop))
            .chain(limits.glide.map(|(g, _)| g).filter(|g| *g > limits.drop).map(|g| (limits.drop, g)))
            .collect();
        let mut queries = 0;
        // 1. into the goal's piece: from a reachable point beyond one of its open edges
        let mut edges = self.open_edges_near(to, SEARCH_RADIUS);
        edges.sort_by(|a, b| dist2(mid(a), to).total_cmp(&dist2(mid(b), to)));
        'into: for e in edges.iter().take(MAX_EDGES) {
            for land in edge_points(e) {
                for &d in &distances {
                    let (x, y) = (land[0] + e.out[0] * d, land[1] + e.out[1] * d);
                    // we leap from up to `drop` above the landing to `jump_up` below it
                    let Some((start, kind)) = bands.iter().find_map(|&(lo, hi)| {
                        let start = self.sample_between(x, y, land[2] + if lo == 0.0 { -limits.jump_up } else { lo }, land[2] + hi)?;
                        Some((start, leap_kind(start, land, d, limits)?))
                    }) else {
                        continue;
                    };
                    if self.through_floor(start, land) {
                        continue;
                    }
                    if queries >= MAX_QUERIES {
                        // out of budget here: the other direction may still work
                        break 'into;
                    }
                    // the landing has to be on the goal's piece (other pieces lie around too)
                    queries += 1;
                    if dist2(land, to) > 9.0 && self.find_path(land, to).is_none() {
                        continue;
                    }
                    queries += 1;
                    if let Some(path) = self.find_path(from, start) {
                        return Some((path, Leap { from: start, to: land, kind }));
                    }
                }
            }
        }
        // 2. out of our piece: from one of its open edges (only ours: other pieces' edges lie
        // around too) to a point that can walk to the goal
        let mut edges = self.open_edges_near(from, SEARCH_RADIUS);
        edges.sort_by(|a, b| dist2(mid(a), from).total_cmp(&dist2(mid(b), from)));
        queries = 0;
        let mut ours = 0;
        for e in edges.iter() {
            if ours >= MAX_EDGES || queries >= MAX_QUERIES * 2 {
                break;
            }
            queries += 1;
            let Some(path_to_edge) = self.find_path(from, mid(e)) else { continue };
            ours += 1;
            for start in edge_points(e) {
                for &d in &distances {
                    let (x, y) = (start[0] + e.out[0] * d, start[1] + e.out[1] * d);
                    let Some((land, kind)) = bands.iter().find_map(|&(lo, hi)| {
                        let land = self.sample_between(x, y, start[2] - hi, start[2] + if lo == 0.0 { limits.jump_up } else { -lo })?;
                        Some((land, leap_kind(start, land, d, limits)?))
                    }) else {
                        continue;
                    };
                    if self.through_floor(start, land) {
                        continue;
                    }
                    if queries >= MAX_QUERIES * 2 {
                        return None;
                    }
                    queries += 1;
                    if self.find_path(land, to).is_some() {
                        let path = self.find_path(from, start).unwrap_or_else(|| path_to_edge.clone());
                        return Some((path, Leap { from: start, to: land, kind }));
                    }
                }
            }
        }
        None
    }

    /// Off the piece `from` stands on, wherever that leads: a path to one of its open edges and
    /// a jump, drop or glide from there to ground within the limits that doesn't walk back to
    /// `from`: the lowest that isn't [`Self::confined`] itself (ledges next to a ledge lead
    /// nowhere, the ground below does), else the lowest, if that is at least `WAY_OFF_LOWER` down.
    /// For someone with nothing to walk to on their piece; [`Self::find_leap`] wants a goal.
    pub fn find_way_off(&self, from: [f32; 3], limits: &LeapLimits) -> Option<(Vec<[f32; 3]>, Leap)> {
        let reach = limits.glide.map_or(limits.gap, |(_, gap)| gap.max(limits.gap));
        let deepest = limits.glide.map_or(limits.drop, |(drop, _)| drop.max(limits.drop));
        let distances: Vec<f32> = JUMP_DISTANCES.iter().chain(&GLIDE_DISTANCES).chain(&LONG_GLIDE_DISTANCES).copied().filter(|d| *d <= reach).collect();
        let mut edges = self.open_edges_near(from, SEARCH_RADIUS);
        edges.sort_by(|a, b| dist2(mid(a), from).total_cmp(&dist2(mid(b), from)));
        let mut landings: Vec<(Vec<[f32; 3]>, Leap)> = Vec::new();
        let (mut ours, mut queries) = (0, 0);
        for e in edges.iter() {
            if ours >= MAX_EDGES || queries >= MAX_QUERIES * 2 {
                break;
            }
            queries += 1;
            let Some(path_to_edge) = self.find_path(from, mid(e)) else { continue };
            ours += 1;
            let start = mid(e);
            for &d in &distances {
                let (x, y) = (start[0] + e.out[0] * d, start[1] + e.out[1] * d);
                // every surface under that point, down to the deepest drop
                let mut top = start[2] + limits.jump_up;
                while top > start[2] - deepest {
                    let bottom = (top - WAY_OFF_BAND).max(start[2] - deepest);
                    if let Some(land) = self.sample_between(x, y, bottom, top).filter(|l| !self.through_floor(start, *l)) {
                        if let Some(kind) = leap_kind(start, land, d, limits) {
                            landings.push((path_to_edge.clone(), Leap { from: start, to: land, kind }));
                        }
                    }
                    top = bottom;
                }
            }
        }
        landings.sort_by(|a, b| a.1.to[2].total_cmp(&b.1.to[2]));
        // the lowest landing that leads somewhere; else the lowest on another piece at all
        let mut checked: Vec<[f32; 3]> = Vec::new();
        let mut fallback = None;
        for (path, leap) in landings {
            if checked.len() >= WAY_OFF_CHECKS {
                break;
            }
            if checked.iter().any(|c| dist2(*c, leap.to) < WAY_OFF_APART * WAY_OFF_APART) {
                continue;
            }
            checked.push(leap.to);
            if self.find_path(leap.to, from).is_some() {
                continue;
            }
            if !self.confined(leap.to, WAY_OFF_LEADS) {
                return Some((path, leap));
            }
            if leap.to[2] <= leap.from[2] - WAY_OFF_LOWER {
                fallback.get_or_insert((path, leap));
            }
        }
        fallback
    }

    /// Whether `from` stands on a piece of navmesh that leads nowhere: no ground `reach` away,
    /// in any direction, can be walked to (a ledge, a platform, a roof). False off the navmesh.
    pub fn confined(&self, from: [f32; 3], reach: f32) -> bool {
        if self.snap(from).is_none() {
            return false;
        }
        for i in 0..CONFINED_DIRECTIONS {
            let angle = i as f32 / CONFINED_DIRECTIONS as f32 * std::f32::consts::TAU;
            let (x, y) = (from[0] + reach * angle.cos(), from[1] + reach * angle.sin());
            let mut top = from[2] + CONFINED_UP;
            while top > from[2] - CONFINED_DOWN {
                let bottom = top - WAY_OFF_BAND;
                if self.sample_between(x, y, bottom, top).is_some_and(|p| self.find_path(from, p).is_some()) {
                    return false;
                }
                top = bottom;
            }
        }
        true
    }
}

fn mid(e: &OpenEdge) -> [f32; 3] {
    [(e.a[0] + e.b[0]) / 2.0, (e.a[1] + e.b[1]) / 2.0, (e.a[2] + e.b[2]) / 2.0]
}

fn dist2(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

/// Length of a path to a leap plus the leap itself, for comparing with walking.
pub fn leap_route_len(from: [f32; 3], path: &[[f32; 3]], leap: &Leap) -> f32 {
    path_len(from, path) + dist2(leap.from, leap.to).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_edges_of_two_squares() {
        // two squares side by side (0..2 and 2..4 in x), counter-clockwise; tile bounds 0..10
        let tile = TileMesh {
            vertices: vec![[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [2.0, 2.0, 0.0], [0.0, 2.0, 0.0], [4.0, 0.0, 0.0], [4.0, 2.0, 0.0]],
            polygons: vec![vec![0, 1, 2, 3], vec![1, 4, 5, 2]],
            ..Default::default()
        };
        let edges = open_edges(&tile, ([0.0, -10.0], [10.0, 10.0]));
        // the shared edge 1-2 isn't open; the left edge (x = 0) on the tile bound is
        assert_eq!(edges.len(), 6);
        let right = edges.iter().find(|e| e.a[0] == 4.0 && e.b[0] == 4.0).unwrap();
        assert_eq!(right.out, [1.0, 0.0]);
        let bottom = edges.iter().find(|e| e.a[1] == 0.0 && e.b[1] == 0.0 && e.a[0] == 0.0).unwrap();
        assert_eq!(bottom.out, [0.0, -1.0]);
    }

    #[test]
    fn leap_kinds() {
        let l = LeapLimits::default();
        let g = LeapLimits { glide: Some((45.0, 16.0)), ..l };
        assert_eq!(leap_kind([0.0, 0.0, 10.0], [1.0, 0.0, 4.0], 1.0, &l), Some(LeapKind::Drop));
        assert_eq!(leap_kind([0.0, 0.0, 0.0], [1.0, 0.0, 1.2], 1.0, &l), Some(LeapKind::Jump));
        assert_eq!(leap_kind([0.0, 0.0, 0.0], [3.0, 0.0, 0.0], 3.0, &l), Some(LeapKind::Jump));
        assert_eq!(leap_kind([0.0, 0.0, 0.0], [1.0, 0.0, 2.5], 1.0, &l), None);
        assert_eq!(leap_kind([0.0, 0.0, 30.0], [1.0, 0.0, 0.0], 1.0, &l), None);
        assert_eq!(leap_kind([0.0, 0.0, 30.0], [1.0, 0.0, 0.0], 1.0, &g), Some(LeapKind::Glide));
        assert_eq!(leap_kind([0.0, 0.0, 3.0], [12.0, 0.0, 0.0], 12.0, &g), None);
        assert_eq!(leap_kind([0.0, 0.0, 8.0], [12.0, 0.0, 0.0], 12.0, &g), Some(LeapKind::Glide));
    }
}
