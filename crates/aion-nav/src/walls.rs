//! What is solid between two points in the air: the server's geodata at run time.
//!
//! The navmesh only knows the ground, so a flight or glide planned on it goes through whatever stands
//! between its ends (2026-12-25: bots flew through the rock and the walls round Sulfur Fortress, and out of
//! its hall through the roof). [`Walls`] holds a map's collision meshes and terrain. Every model is kept once, in
//! its own space, with a tree of boxes over its triangles, and a second tree is laid over the placed ones: a ray is
//! turned into the space of the few models it comes near.
//!
//! In it is what always stands, and the placed objects that come and go with an NPC (`PlaceableNode`), which
//! only count when the caller names their id: the gates of a fortress. Fortress shields are left out
//! (`shields`), and so are doors (`doors`) and the invisible obstacles for walkers.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use crate::geo::{self, intention, Aabb, GeoMap, Instance, Model, Models, Terrain, TERRAIN_STEP};
use crate::shields::{segment_hits, SHIELD_MATERIAL};
use crate::Result;

/// A leaf of a box tree has at most this many things in it.
const LEAF: usize = 4;
/// Half the width of a body in the air, and the heights over its feet that are looked along.
const SIDE: f32 = 0.45;
const LOW: f32 = 0.4;
const MIDDLE: f32 = 1.0;
const HIGH: f32 = 1.7;
/// This much at both ends of a leg only the middle of the body counts: a slope, a step or a wall beside
/// the place one takes off from or lands on isn't in the way.
const ENDS: f32 = 1.5;
/// Half the width looked at for a leap, and how high one jumps over something at the edge.
const LEAP_SIDE: f32 = 0.25;
const HOP: f32 = 1.0;

/// A box of a [`Tree`]: `count` items from `first` on; with none, two boxes: the next one and `first`.
#[derive(Debug)]
struct Node {
    min: [f32; 3],
    max: [f32; 3],
    first: u32,
    count: u32,
}

/// Boxes in boxes, to find what a ray may meet.
#[derive(Debug)]
struct Tree {
    nodes: Vec<Node>,
    items: Vec<u32>,
}

impl Tree {
    fn new(boxes: &[Aabb]) -> Self {
        let mut tree = Self { nodes: Vec::new(), items: (0..boxes.len() as u32).collect() };
        if !boxes.is_empty() {
            tree.split(boxes, 0, boxes.len());
        }
        tree
    }

    /// The box of the items `from..to`, and those inside it.
    fn split(&mut self, boxes: &[Aabb], from: usize, to: usize) {
        let mut b = Aabb::EMPTY;
        for &i in &self.items[from..to] {
            b.union(&boxes[i as usize]);
        }
        let at = self.nodes.len();
        self.nodes.push(Node { min: b.min, max: b.max, first: from as u32, count: (to - from) as u32 });
        if to - from <= LEAF {
            return;
        }
        // half of them each, along the longest side
        let size = |i: usize| b.max[i] - b.min[i];
        let axis = (0..3).max_by(|&i, &j| size(i).total_cmp(&size(j))).unwrap_or(0);
        let mid = (from + to) / 2;
        let center = |i: &u32| boxes[*i as usize].min[axis] + boxes[*i as usize].max[axis];
        self.items[from..to].select_nth_unstable_by(mid - from, |i, j| center(i).total_cmp(&center(j)));
        self.split(boxes, from, mid);
        let second = self.nodes.len() as u32;
        self.split(boxes, mid, to);
        self.nodes[at].first = second;
        self.nodes[at].count = 0;
    }

    /// Whether `hit` holds for one of the items whose box the way from `a` along `d` touches.
    fn any(&self, a: [f32; 3], d: [f32; 3], mut hit: impl FnMut(u32) -> bool) -> bool {
        if self.nodes.is_empty() {
            return false;
        }
        // (halved every time: never as deep as this)
        let mut stack = [0u32; 64];
        let mut left = 1;
        while left > 0 {
            left -= 1;
            let at = stack[left];
            let node = &self.nodes[at as usize];
            if !meets(node, a, d) {
                continue;
            }
            let first = node.first as usize;
            if node.count > 0 {
                if self.items[first..first + node.count as usize].iter().any(|&i| hit(i)) {
                    return true;
                }
            } else {
                stack[left] = node.first;
                stack[left + 1] = at + 1;
                left += 2;
            }
        }
        false
    }
}

/// Whether the way from `a` along `d` (all of it, not farther) goes through the box.
fn meets(node: &Node, a: [f32; 3], d: [f32; 3]) -> bool {
    let (mut from, mut to) = (0f32, 1f32);
    for i in 0..3 {
        if d[i].abs() < 1e-9 {
            if a[i] < node.min[i] || a[i] > node.max[i] {
                return false;
            }
        } else {
            let (p, q) = ((node.min[i] - a[i]) / d[i], (node.max[i] - a[i]) / d[i]);
            from = from.max(p.min(q));
            to = to.min(p.max(q));
        }
    }
    // (flat boxes: a little room for rounding)
    from <= to + 1e-4
}

/// The solid triangles of a model, in its own space.
#[derive(Debug)]
struct Solid {
    vertices: Vec<[f32; 3]>,
    triangles: Vec<[u32; 3]>,
    tree: Tree,
}

impl Solid {
    /// `None` when nothing in it stops a body.
    fn new(model: &Model) -> Option<Self> {
        let (mut vertices, mut triangles) = (Vec::new(), Vec::new());
        for m in model.meshes.iter().filter(|m| m.intentions & intention::SOLID != 0 && m.material != SHIELD_MATERIAL) {
            let base = vertices.len() as u32;
            vertices.extend_from_slice(&m.vertices);
            triangles.extend(m.triangles.iter().map(|t| t.map(|i| base + i)));
        }
        if triangles.is_empty() {
            return None;
        }
        vertices.shrink_to_fit();
        triangles.shrink_to_fit();
        let boxes: Vec<Aabb> = triangles
            .iter()
            .map(|t| {
                let mut b = Aabb::EMPTY;
                t.iter().for_each(|&i| b.add(vertices[i as usize]));
                b
            })
            .collect();
        Some(Self { tree: Tree::new(&boxes), vertices, triangles })
    }

    fn hit(&self, a: [f32; 3], d: [f32; 3]) -> bool {
        let b = [a[0] + d[0], a[1] + d[1], a[2] + d[2]];
        self.tree.any(a, d, |i| segment_hits(a, b, &self.triangles[i as usize].map(|v| self.vertices[v as usize])))
    }
}

/// A model where it stands: model space = `inv · (world − t)`.
#[derive(Debug)]
struct Placed {
    solid: u32,
    inv: [[f32; 3]; 3],
    t: [f32; 3],
    /// It only stands while the NPC with this static id does.
    id: Option<u32>,
}

/// The solid geometry of one map.
#[derive(Debug)]
pub struct Walls {
    solids: Vec<Solid>,
    placed: Vec<Placed>,
    tree: Tree,
    terrain: Option<Terrain>,
}

impl Walls {
    /// Reads the map's geodata, of `models.mesh` only the models that stand on it.
    pub fn load(geo_dir: &Path, map_id: u32) -> Result<Self> {
        let models = Models::load_for(geo_dir, &geo::model_names(geo_dir, map_id)?)?;
        Ok(Self::new(GeoMap::load(geo_dir, map_id, &models)?))
    }

    pub fn new(map: GeoMap) -> Self {
        let mut solids: Vec<Solid> = Vec::new();
        let mut known: HashMap<*const Model, Option<u32>> = HashMap::new();
        let (mut placed, mut boxes) = (Vec::new(), Vec::new());
        let all = map.instances.iter().map(|i| (None, i)).chain(map.placeables.iter().map(|(id, i)| (Some(*id), i)));
        for (id, inst) in all {
            let Some(inv) = inverse(&inst.m) else { continue };
            let solid = *known.entry(Arc::as_ptr(&inst.model)).or_insert_with(|| {
                solids.push(Solid::new(&inst.model)?);
                Some(solids.len() as u32 - 1)
            });
            if let Some(solid) = solid {
                placed.push(Placed { solid, inv, t: inst.t, id });
                boxes.push(inst.bounds);
            }
        }
        Self { solids, placed, tree: Tree::new(&boxes), terrain: map.terrain }
    }

    /// How many triangles it holds (each model once) and how many models stand on the map.
    pub fn size(&self) -> (usize, usize) {
        (self.solids.iter().map(|s| s.triangles.len()).sum(), self.placed.len())
    }

    /// Whether something solid is on the straight line from `a` to `b`: also the placeable objects with the
    /// ids in `standing`.
    pub fn between(&self, a: [f32; 3], b: [f32; 3], standing: &[u32]) -> bool {
        let d = sub(b, a);
        self.tree.any(a, d, |i| {
            let p = &self.placed[i as usize];
            p.id.is_none_or(|id| standing.contains(&id)) && self.solids[p.solid as usize].hit(turn(&p.inv, sub(a, p.t)), turn(&p.inv, d))
        }) || self.terrain.as_ref().is_some_and(|t| crosses_ground(t, a, b))
    }

    /// Whether a body flying straight from `a` to `b` (its feet there) runs into something solid.
    pub fn in_the_way(&self, a: [f32; 3], b: [f32; 3], standing: &[u32]) -> bool {
        let d = sub(b, a);
        let flat = d[0].hypot(d[1]);
        let len = flat.hypot(d[2]);
        let at = |k: f32, off: [f32; 3]| [a[0] + d[0] * k + off[0], a[1] + d[1] * k + off[1], a[2] + d[2] * k + off[2]];
        let line = |from: f32, off: [f32; 3]| self.between(at(from, off), at(1.0 - from, off), standing);
        if line(0.0, [0.0, 0.0, MIDDLE]) {
            return true;
        }
        if len <= 2.0 * ENDS {
            return false;
        }
        let ends = ENDS / len;
        // forward on the ground; straight up any direction will do
        let (fx, fy) = if flat > 0.1 { (d[0] / flat, d[1] / flat) } else { (1.0, 0.0) };
        let beside = [-1.0f32, 1.0].iter().any(|s| [LOW, HIGH].iter().any(|h| line(ends, [-fy * SIDE * s, fx * SIDE * s, *h])));
        // (level, those in front and behind go along the middle)
        beside || (d[2].abs() > flat && [-1.0f32, 1.0].iter().any(|s| line(ends, [fx * SIDE * s, fy * SIDE * s, MIDDLE])))
    }

    /// Whether a jump, drop or glide from `from` to `to` runs into something solid: neither out over the
    /// edge and then down (or up and then onto the ledge), with a hop or without, nor straight across is free.
    pub fn leap_blocked(&self, from: [f32; 3], to: [f32; 3], standing: &[u32]) -> bool {
        let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
        let len = dx.hypot(dy).max(0.01);
        let (sx, sy) = (-dy / len * LEAP_SIDE, dx / len * LEAP_SIDE);
        let free = |way: &[[f32; 3]]| {
            way.windows(2).all(|w| {
                [0.0f32, 1.0, -1.0].iter().all(|s| {
                    let p = |q: [f32; 3]| [q[0] + sx * s, q[1] + sy * s, q[2] + MIDDLE];
                    !self.between(p(w[0]), p(w[1]), standing)
                })
            })
        };
        let over = |hop: f32| {
            let top = from[2].max(to[2]) + hop;
            free(&[from, [from[0], from[1], top], [to[0], to[1], top], to])
        };
        !(over(0.0) || over(HOP) || free(&[from, to]))
    }
}

/// Whether the line from `a` to `b` goes through the ground: above it here and below it there, without a
/// hole (a cave's mouth) in between.
fn crosses_ground(t: &Terrain, a: [f32; 3], b: [f32; 3]) -> bool {
    let d = sub(b, a);
    let steps = (d[0].hypot(d[1]) / (TERRAIN_STEP / 2.0)).ceil().max(1.0) as u32;
    let mut before: Option<bool> = None;
    (0..=steps).any(|i| {
        let k = i as f32 / steps as f32;
        let over = ground(t, a[0] + d[0] * k, a[1] + d[1] * k).map(|z| a[2] + d[2] * k >= z);
        let last = std::mem::replace(&mut before, over);
        last.zip(over).is_some_and(|(l, o)| l != o)
    })
}

/// The terrain's height at a point, `None` in a hole or outside.
fn ground(t: &Terrain, x: f32, y: f32) -> Option<f32> {
    let (x, y) = (x / TERRAIN_STEP, y / TERRAIN_STEP);
    let (xi, yi) = (x.floor() as i64, y.floor() as i64);
    if t.is_cutout(xi, yi) {
        return None;
    }
    // the two triangles of a cell, as in `Terrain::triangles_in`
    let (u, v) = (x - xi as f32, y - yi as f32);
    let (p2, p3) = (t.z(xi, yi + 1)?, t.z(xi + 1, yi)?);
    Some(if u + v <= 1.0 {
        let p1 = t.z(xi, yi)?;
        p1 + (p3 - p1) * u + (p2 - p1) * v
    } else {
        let p4 = t.z(xi + 1, yi + 1)?;
        p4 + (p2 - p4) * (1.0 - u) + (p3 - p4) * (1.0 - v)
    })
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn turn(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

/// `None` for a model squashed flat.
fn inverse(m: &[[f32; 3]; 3]) -> Option<[[f32; 3]; 3]> {
    let minor = |r: usize, c: usize| {
        let (r1, r2, c1, c2) = ((r + 1) % 3, (r + 2) % 3, (c + 1) % 3, (c + 2) % 3);
        m[r1][c1] * m[r2][c2] - m[r1][c2] * m[r2][c1]
    };
    let det = (0..3).map(|c| m[0][c] * minor(0, c)).sum::<f32>();
    if det.abs() < 1e-9 {
        return None;
    }
    Some([0, 1, 2].map(|i| [0, 1, 2].map(|j| minor(j, i) / det)))
}

/// A placed box, for tests here and of what flies round them.
pub fn block(min: [f32; 3], max: [f32; 3]) -> Instance {
    let vertices: Vec<[f32; 3]> = (0..8usize).map(|i| [0, 1, 2].map(|k| if i >> k & 1 == 0 { 0.0 } else { max[k] - min[k] })).collect();
    let sides = [[0, 1, 3, 2], [4, 5, 7, 6], [0, 1, 5, 4], [2, 3, 7, 6], [0, 2, 6, 4], [1, 3, 7, 5]];
    let triangles = sides.iter().flat_map(|s| [[s[0], s[1], s[2]], [s[0], s[2], s[3]]]).collect();
    let mut bounds = Aabb::EMPTY;
    vertices.iter().for_each(|&v| bounds.add(v));
    let mesh = geo::ModelMesh { vertices, triangles, material: 0, intentions: intention::PHYSICAL };
    Instance::new(Arc::new(Model { meshes: vec![mesh], bounds }), [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], [1.0; 3], min)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wall 1 m thick at x = 10..11, y 0..20, z 100..120, and a gate (id 7) beside it, y 20..30.
    fn walls() -> Walls {
        let mut map = GeoMap::from_parts(1, vec![block([10.0, 0.0, 100.0], [11.0, 20.0, 120.0])], None);
        map.placeables.push((7, block([10.0, 20.0, 100.0], [11.0, 30.0, 110.0])));
        Walls::new(map)
    }

    #[test]
    fn past_through_and_over_a_wall() {
        let w = walls();
        assert_eq!(w.size(), (24, 2));
        assert!(w.in_the_way([0.0, 10.0, 105.0], [20.0, 10.0, 105.0], &[]));
        assert!(w.in_the_way([20.0, 10.0, 118.0], [0.0, 3.0, 118.0], &[]), "from the other side");
        assert!(!w.in_the_way([0.0, 10.0, 105.0], [9.0, 10.0, 105.0], &[]), "up to it");
        assert!(!w.in_the_way([0.0, 10.0, 121.0], [20.0, 10.0, 121.0], &[]), "over it");
        // room for the body: 0.3 m beside its end, or its feet a hand below the top, is no way
        assert!(w.in_the_way([0.0, -0.3, 105.0], [20.0, -0.3, 105.0], &[]));
        assert!(!w.in_the_way([0.0, -0.6, 105.0], [20.0, -0.6, 105.0], &[]));
        assert!(w.in_the_way([0.0, 10.0, 119.4], [20.0, 10.0, 119.4], &[]));
        // straight up, half a metre beside it, and up through it
        assert!(!w.in_the_way([9.5, 10.0, 101.0], [9.5, 10.0, 130.0], &[]));
        assert!(w.in_the_way([10.5, 10.0, 90.0], [10.5, 10.0, 130.0], &[]));
    }

    #[test]
    fn a_gate_is_a_wall_while_it_stands() {
        let w = walls();
        let (a, b) = ([0.0, 25.0, 103.0], [20.0, 25.0, 103.0]);
        assert!(w.in_the_way(a, b, &[7]) && w.in_the_way(a, b, &[3, 7]));
        assert!(!w.in_the_way(a, b, &[]) && !w.in_the_way(a, b, &[3]));
    }

    /// Turned by 90° and three times as long: model x (0..1 m) is world y (0..3 m).
    #[test]
    fn a_turned_and_stretched_model() {
        let plain = block([0.0; 3], [1.0, 0.2, 5.0]);
        let turned = Instance::new(plain.model.clone(), [[0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]], [3.0, 1.0, 1.0], [50.0, 60.0, 0.0]);
        let w = Walls::new(GeoMap::from_parts(1, vec![turned], None));
        assert!(w.between([45.0, 62.5, 1.0], [55.0, 62.5, 1.0], &[]));
        assert!(!w.between([45.0, 63.5, 1.0], [55.0, 63.5, 1.0], &[]));
        assert!(!w.between([45.0, 62.5, 6.0], [55.0, 62.5, 6.0], &[]));
    }

    #[test]
    fn leaps_off_a_floor_not_through_it() {
        // a floor at z 20 with an edge at x = 10, and a railing 1.2 m high along part of the edge
        let floor = block([-20.0, -20.0, 19.0], [10.0, 20.0, 20.0]);
        let railing = block([9.8, 0.0, 20.0], [10.0, 20.0, 21.2]);
        let w = Walls::new(GeoMap::from_parts(1, vec![floor, railing], None));
        assert!(!w.leap_blocked([9.5, -5.0, 20.0], [11.0, -5.0, 5.0], &[]), "off the edge");
        assert!(w.leap_blocked([5.0, -5.0, 20.0], [6.5, -5.0, 5.0], &[]), "through the floor");
        assert!(!w.leap_blocked([9.5, 5.0, 20.0], [11.0, 5.0, 5.0], &[]), "over the railing");
        assert!(!w.leap_blocked([11.0, -5.0, 19.0], [9.5, -5.0, 20.0], &[]), "up onto it");
    }

    #[test]
    fn the_ground_and_a_hole_in_it() {
        // flat ground at z 100, one cell (x 10..12, y 10..12) open
        let mut heights = vec![(100.0f32 * 32.0) as u16; 400];
        heights[5 + 5 * 20] |= 1;
        let t = Terrain { x_size: 20, y_size: 20, heights };
        let w = Walls::new(GeoMap::from_parts(1, Vec::new(), Some(t)));
        assert!(w.between([20.0, 20.0, 110.0], [20.0, 20.0, 90.0], &[]), "straight down");
        assert!(w.between([6.0, 20.0, 110.0], [30.0, 20.0, 95.0], &[]), "slanting");
        assert!(!w.between([6.0, 20.0, 110.0], [30.0, 20.0, 101.0], &[]));
        assert!(!w.between([11.0, 11.0, 110.0], [11.0, 11.0, 90.0], &[]), "down the hole");
        assert!(!w.between([20.0, 20.0, 90.0], [30.0, 20.0, 80.0], &[]), "in the cave below");
    }
}
