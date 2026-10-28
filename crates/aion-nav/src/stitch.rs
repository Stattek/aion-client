//! Makes neighbouring tiles agree along their shared edge.
//!
//! Recast splits a tile's border edges where that tile's regions change, so two neighbours
//! usually split the same stretch of ground differently, and on a slope their edges differ in
//! height by up to a meter. Detour links tiles with a 2D overlap test; landmass needs the
//! edges to match in 3D (within 1 cm). So each tile gets the other's split points inserted
//! into its border edges, and both take the same (averaged) height at every split point.

use std::collections::{HashMap, HashSet};

use crate::{TileGrid, TileMesh};

/// Same point along the tile edge.
const EPS: f32 = 0.01;

/// Stitches every pair of neighbouring tiles. Returns the number of matched edge pairs.
pub fn stitch(tiles: &mut [((u32, u32), TileMesh)], grid: &TileGrid, max_dz: f32) -> usize {
    let index: HashMap<(u32, u32), usize> = tiles.iter().enumerate().map(|(i, (k, _))| (*k, i)).collect();
    // vertices whose height an earlier pair settled (tile corners are on two edges)
    let mut locked: Vec<HashSet<u16>> = vec![HashSet::new(); tiles.len()];
    let mut matched = 0;
    for i in 0..tiles.len() {
        let (tx, ty) = tiles[i].0;
        for (axis, nb) in [(0usize, (tx + 1, ty)), (1, (tx, ty + 1))] {
            let Some(&j) = index.get(&nb) else { continue };
            let c = grid.tile_min(nb.0, nb.1)[axis];
            let (a, b) = pair_mut(tiles, i, j);
            let (la, lb) = pair_mut(&mut locked, i, j);
            matched += stitch_pair(&mut a.1, &mut b.1, la, lb, axis, c, max_dz);
        }
    }
    matched
}

fn pair_mut<T>(v: &mut [T], i: usize, j: usize) -> (&mut T, &mut T) {
    assert_ne!(i, j);
    if i < j {
        let (l, r) = v.split_at_mut(j);
        (&mut l[i], &mut r[0])
    } else {
        let (l, r) = v.split_at_mut(i);
        (&mut r[0], &mut l[j])
    }
}

/// A polygon edge lying on the tile edge: from vertex `va` (at `s0` along the line) to `vb`.
#[derive(Debug, Clone, Copy)]
struct Edge {
    poly: usize,
    i: usize,
    va: u16,
    vb: u16,
    s0: f32,
    s1: f32,
    z0: f32,
    z1: f32,
}

impl Edge {
    fn lo(&self) -> f32 {
        self.s0.min(self.s1)
    }
    fn hi(&self) -> f32 {
        self.s0.max(self.s1)
    }
    fn z_at(&self, s: f32) -> f32 {
        let d = self.s1 - self.s0;
        if d.abs() < 1e-6 {
            self.z0
        } else {
            self.z0 + (self.z1 - self.z0) * ((s - self.s0) / d).clamp(0.0, 1.0)
        }
    }
    fn interior(&self, s: f32) -> bool {
        s > self.lo() + EPS && s < self.hi() - EPS
    }
    fn covers(&self, s: f32) -> bool {
        s >= self.lo() - EPS && s <= self.hi() + EPS
    }
}

fn edges_on(t: &TileMesh, axis: usize, c: f32) -> Vec<Edge> {
    let s_axis = 1 - axis;
    let mut out = Vec::new();
    for (poly, p) in t.polygons.iter().enumerate() {
        for i in 0..p.len() {
            let (va, vb) = (p[i], p[(i + 1) % p.len()]);
            let (a, b) = (t.vertices[va as usize], t.vertices[vb as usize]);
            if (a[axis] - c).abs() < EPS && (b[axis] - c).abs() < EPS {
                out.push(Edge { poly, i, va, vb, s0: a[s_axis], s1: b[s_axis], z0: a[2], z1: b[2] });
            }
        }
    }
    out
}

/// Pending changes to one tile.
#[derive(Default)]
struct Changes {
    z: HashMap<u16, f32>,
    /// (polygon, edge index) -> points (s, z) to insert into that edge
    inserts: HashMap<(usize, usize), Vec<(f32, f32)>>,
}

impl Changes {
    fn set_z(&mut self, v: u16, z: f32) {
        self.z.entry(v).or_insert(z);
    }

    fn insert(&mut self, e: &Edge, s: f32, z: f32) {
        let list = self.inserts.entry((e.poly, e.i)).or_default();
        if !list.iter().any(|&(o, _)| (o - s).abs() < EPS) {
            list.push((s, z));
        }
    }

    fn apply(self, t: &mut TileMesh, edges: &[Edge], axis: usize, locked: &mut HashSet<u16>) {
        for (v, z) in self.z {
            t.vertices[v as usize][2] = z;
        }
        let s_axis = 1 - axis;
        type EdgeInserts = Vec<(usize, Vec<(f32, f32)>)>;
        let mut by_poly: HashMap<usize, EdgeInserts> = HashMap::new();
        for ((poly, i), pts) in self.inserts {
            by_poly.entry(poly).or_default().push((i, pts));
        }
        for (poly, mut edge_inserts) in by_poly {
            edge_inserts.sort_by_key(|(i, _)| *i);
            let old = t.polygons[poly].clone();
            let mut new = Vec::with_capacity(old.len() + 4);
            for (i, &v) in old.iter().enumerate() {
                new.push(v);
                let Some((_, pts)) = edge_inserts.iter_mut().find(|(e, _)| *e == i) else { continue };
                let start = t.vertices[v as usize];
                let dir = t.vertices[old[(i + 1) % old.len()] as usize][s_axis] - start[s_axis];
                pts.sort_by(|a, b| ((a.0 - start[s_axis]) * dir.signum()).total_cmp(&((b.0 - start[s_axis]) * dir.signum())));
                for &(s, z) in pts.iter() {
                    let mut p = start; // same line coordinate, so the polygon stays exactly convex
                    p[s_axis] = s;
                    p[2] = z;
                    t.vertices.push(p);
                    let id = (t.vertices.len() - 1) as u16;
                    locked.insert(id);
                    new.push(id);
                }
            }
            t.polygons[poly] = new;
        }
        for e in edges {
            locked.insert(e.va);
            locked.insert(e.vb);
        }
    }
}

fn stitch_pair(
    a: &mut TileMesh,
    b: &mut TileMesh,
    locked_a: &mut HashSet<u16>,
    locked_b: &mut HashSet<u16>,
    axis: usize,
    c: f32,
    max_dz: f32,
) -> usize {
    let (ea, eb) = (edges_on(a, axis, c), edges_on(b, axis, c));
    if ea.is_empty() || eb.is_empty() || a.vertices.len() + eb.len() * 2 > u16::MAX as usize || b.vertices.len() + ea.len() * 2 > u16::MAX as usize {
        return 0;
    }
    let (mut ca, mut cb) = (Changes::default(), Changes::default());
    let mut matched = 0;
    for x in &ea {
        for y in &eb {
            let (lo, hi) = (x.lo().max(y.lo()), x.hi().min(y.hi()));
            if hi - lo < EPS {
                continue;
            }
            let mid = (lo + hi) / 2.0;
            if (x.z_at(mid) - y.z_at(mid)).abs() > max_dz {
                continue; // another floor
            }
            matched += 1;
            // y's end points on x, and x's on y
            meet(x, y, locked_a, locked_b, &mut ca, &mut cb);
            meet(y, x, locked_b, locked_a, &mut cb, &mut ca);
        }
    }
    ca.apply(a, &ea, axis, locked_a);
    cb.apply(b, &eb, axis, locked_b);
    matched
}

/// Brings the end points of `y` onto `x`: inserted into `x` where they fall inside it, or
/// merged with `x`'s own end point where they coincide; both sides get the same height.
fn meet(x: &Edge, y: &Edge, locked_x: &HashSet<u16>, locked_y: &HashSet<u16>, cx: &mut Changes, cy: &mut Changes) {
    for (s, v, z) in [(y.s0, y.va, y.z0), (y.s1, y.vb, y.z1)] {
        if !x.covers(s) {
            continue;
        }
        if x.interior(s) {
            let target = if locked_y.contains(&v) { z } else { (x.z_at(s) + z) / 2.0 };
            cx.insert(x, s, target);
            if !locked_y.contains(&v) {
                cy.set_z(v, target);
            }
        } else {
            let (xv, xz) = if (s - x.s0).abs() <= (s - x.s1).abs() { (x.va, x.z0) } else { (x.vb, x.z1) };
            let target = match (locked_x.contains(&xv), locked_y.contains(&v)) {
                (true, _) => xz,
                (false, true) => z,
                (false, false) => (xz + z) / 2.0,
            };
            if !locked_x.contains(&xv) {
                cx.set_z(xv, target);
            }
            if !locked_y.contains(&v) {
                cy.set_z(v, target);
            }
        }
    }
}
