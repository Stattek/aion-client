//! Why two places that should be joined aren't (TODO 20). With `--from`/`--to` it rebuilds the
//! tiles of the box around both points and `--at` (one tile of margin: a route that leaves the
//! box isn't seen, so "no path" here means only within the box), as built for the `.nav` and
//! again without the walk-obstacle meshes, and for each prints:
//! - the pieces (polygons joined by shared edges) around `--at` as letters, with heights;
//! - which piece each point is on, and the last point's near misses (boundary edges within
//!   3 m of another piece's);
//! - the shortest chain of gaps (`GAP` m across, `DZ` m in height) between the two pieces;
//! - tile edges the stitch pass left unmatched;
//! - `POLYS="x y;…"`: every polygon over those points; `POLYDUMP=file`: the box's polygons.
//!
//! Without them: the geodata meshes around `--at`; `--probe x y` every triangle straight above
//! or below a point (skipped and model-less instances too); `--tris x0 y0 x1 y1 z0 z1` the
//! triangles in a box. `AGENT_HEIGHT`/`AGENT_RADIUS`/`CLIMB` override the build parameters, and
//! `RUST_LOG=debug` shows the polygons the build drops.
//!
//! `cargo run --release -p aion-nav --example cut -- --geo <geo> --map 120010000 --at 1003 1541 223 \
//!   --from 1198.1 1587.4 214.3 --to 933.43 1601.21 223.77`

use std::collections::HashMap;
use std::sync::Arc;

use aion_nav::geo::{intention, GeoMap, Instance, Model, Models};
use aion_nav::{build, BuildParams, NavFile, NavMap, TileGrid};
use anyhow::Context;
use rayon::prelude::*;

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_target(false)
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str, n: usize| -> Option<Vec<f32>> {
        let i = args.iter().position(|a| a == name)?;
        Some(args[i + 1..i + 1 + n].iter().map(|v| v.parse().expect(name)).collect())
    };
    let geo = args.iter().position(|a| a == "--geo").map(|i| args[i + 1].clone()).context("--geo <dir>")?;
    let map_id = flag("--map", 1).context("--map <id>")?[0] as u32;
    let at = flag("--at", 3).context("--at x y z")?;
    let radius = flag("--radius", 1).map_or(15.0, |v| v[0]);
    let from = flag("--from", 3).map(|v| [v[0], v[1], v[2]]);
    let to = flag("--to", 3).map(|v| [v[0], v[1], v[2]]);

    let geo = std::path::Path::new(&geo);
    let models = Models::load(geo)?;
    let map = GeoMap::load(geo, map_id, &models)?;
    let name_of = |m: &Arc<Model>| {
        models.by_name.iter().find(|(_, v)| Arc::ptr_eq(v, m)).map_or("?", |(k, _)| k.as_str()).to_string()
    };

    println!("meshes within {radius} m of {at:?}:");
    let (min, max) = ([at[0] - radius, at[1] - radius], [at[0] + radius, at[1] + radius]);
    for (i, inst) in map.instances.iter().enumerate() {
        if !inst.bounds.overlaps_xy(min, max) {
            continue;
        }
        let b = inst.bounds;
        println!(
            "  #{i} {} box ({:.1} {:.1} {:.1})-({:.1} {:.1} {:.1})",
            name_of(&inst.model),
            b.min[0],
            b.min[1],
            b.min[2],
            b.max[0],
            b.max[1],
            b.max[2]
        );
        for (j, m) in inst.model.meshes.iter().enumerate() {
            let kind = if m.intentions & intention::SOLID != 0 {
                "solid"
            } else if m.intentions & intention::WALK != 0 {
                "BLOCKER"
            } else {
                "ignored"
            };
            println!("     mesh {j}: {kind} intentions={:#010b} material={} tris={}", m.intentions, m.material, m.triangles.len());
        }
    }

    // `--probe x y`: every triangle straight above or below the point, top down
    if let Some(p) = flag("--probe", 2) {
        let (x, y) = (p[0], p[1]);
        let mut hits = Vec::new();
        for inst in &map.instances {
            if !inst.bounds.overlaps_xy([x, y], [x, y]) {
                continue;
            }
            for (j, m) in inst.model.meshes.iter().enumerate() {
                let w: Vec<[f32; 3]> = m.vertices.iter().map(|&v| inst.apply(v)).collect();
                for t in &m.triangles {
                    let [a, b, c] = t.map(|i| w[i as usize]);
                    if let Some((z, nz)) = ray_z(a, b, c, x, y) {
                        hits.push((z, nz, format!("{} mesh {j} intentions={:#010b}", name_of(&inst.model), m.intentions)));
                    }
                }
            }
        }
        if let Some(t) = &map.terrain {
            let mut soup = aion_nav::geo::TriSoup::default();
            t.triangles_in([x - 1.0, y - 1.0], [x + 1.0, y + 1.0], &mut soup);
            for tri in &soup.triangles {
                let [a, b, c] = tri.map(|i| soup.vertices[i as usize]);
                if let Some((z, nz)) = ray_z(a, b, c, x, y) {
                    hits.push((z, nz, "terrain".into()));
                }
            }
        }
        // the instances the loader skips (kind > 0: they can despawn) or has no model for
        let data = std::fs::read(geo.join(format!("{map_id}.geo")))?;
        let mut c = 0usize;
        let mut take = |n: usize| {
            let s = &data[c..c + n];
            c += n;
            s
        };
        let f = |b: &[u8]| f32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        let mut pos = 0;
        while pos < data.len() {
            let len = u16::from_be_bytes(take(2).try_into().unwrap()) as usize;
            let name = String::from_utf8_lossy(take(len)).into_owned();
            // placements are grouped by model (`GeoMap::parse_instances`)
            let count = u16::from_be_bytes(take(2).try_into().unwrap());
            pos += 2 + len + 2;
            let model = models.by_name.get(&name);
            for _ in 0..count {
                let mut v: Vec<f32> = (0..12).map(|_| f(take(4))).collect();
                let kind_and_flags = take(1)[0];
                let kind = kind_and_flags & 0x7f;
                if kind_and_flags & 0x80 != 0 {
                    v.extend([1.0; 3]);
                } else {
                    v.extend((0..3).map(|_| f(take(4))));
                    pos += 12;
                }
                let id = u16::from_be_bytes(take(2).try_into().unwrap());
                let level = take(1)[0];
                pos += 48 + 1 + 3;
                if kind == 0 && model.is_some() {
                    continue;
                }
                let Some(model) = model else {
                    if (v[0] - x).abs() < 40.0 && (v[1] - y).abs() < 40.0 {
                        println!("  no model: {name} at ({:.1} {:.1} {:.1})", v[0], v[1], v[2]);
                    }
                    continue;
                };
                let r = [[v[3], v[4], v[5]], [v[6], v[7], v[8]], [v[9], v[10], v[11]]];
                let inst = Instance::new(model.clone(), r, [v[12], v[13], v[14]], [v[0], v[1], v[2]]);
                if !inst.bounds.overlaps_xy([x, y], [x, y]) {
                    continue;
                }
                for (j, m) in model.meshes.iter().enumerate() {
                    let w: Vec<[f32; 3]> = m.vertices.iter().map(|&v| inst.apply(v)).collect();
                    for t in &m.triangles {
                        let [a, b, c] = t.map(|i| w[i as usize]);
                        if let Some((z, nz)) = ray_z(a, b, c, x, y) {
                            hits.push((z, nz, format!("SKIPPED kind={kind} id={id} town_level={level} {name} mesh {j} intentions={:#010b}", m.intentions)));
                        }
                    }
                }
            }
        }
        hits.sort_by(|a, b| b.0.total_cmp(&a.0));
        println!("triangles at ({x}, {y}):");
        for (z, nz, what) in hits {
            println!("  z {z:8.2} slope {:4.0}° {what}", nz.abs().acos().to_degrees());
        }
    }

    // `--tris x0 y0 x1 y1 z0 z1`: the kept triangles touching that box
    if let Some(b) = flag("--tris", 6) {
        println!("triangles in ({}, {}, {})-({}, {}, {}):", b[0], b[1], b[4], b[2], b[3], b[5]);
        for inst in &map.instances {
            if !inst.bounds.overlaps_xy([b[0], b[1]], [b[2], b[3]]) {
                continue;
            }
            for (j, m) in inst.model.meshes.iter().enumerate() {
                let w: Vec<[f32; 3]> = m.vertices.iter().map(|&v| inst.apply(v)).collect();
                for t in &m.triangles {
                    let tri = t.map(|i| w[i as usize]);
                    let lo = |k: usize| tri.iter().map(|v| v[k]).fold(f32::MAX, f32::min);
                    let hi = |k: usize| tri.iter().map(|v| v[k]).fold(f32::MIN, f32::max);
                    if hi(0) < b[0] || lo(0) > b[2] || hi(1) < b[1] || lo(1) > b[3] || hi(2) < b[4] || lo(2) > b[5] {
                        continue;
                    }
                    let f = |v: [f32; 3]| format!("({:.2} {:.2} {:.2})", v[0], v[1], v[2]);
                    println!("  {} mesh {j} intentions={:#010b}: {} {} {}", name_of(&inst.model), m.intentions, f(tri[0]), f(tri[1]), f(tri[2]));
                }
            }
        }
    }

    let (Some(from), Some(to)) = (from, to) else { return Ok(()) };
    let mut params = BuildParams::default();
    let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<f32>().ok());
    if let Some(v) = env("AGENT_HEIGHT") { params.agent_height = v; }
    if let Some(v) = env("AGENT_RADIUS") { params.agent_radius = v; }
    if let Some(v) = env("CLIMB") { params.walkable_climb = v; }
    println!("{params:?}");
    let grid = TileGrid::for_map(&map, &params).context("empty map")?;
    let tiles = tiles_between(&grid, from, to, &at);
    println!("{} tiles between the points", tiles.len());
    let normal = build_and_query(map_id, &map, &params, &grid, &tiles, from, to, "as built", &at, radius);

    // the same without walk-obstacle meshes
    let stripped: Vec<Instance> = map
        .instances
        .iter()
        .filter_map(|inst| {
            let meshes: Vec<_> =
                inst.model.meshes.iter().filter(|m| m.intentions & intention::SOLID != 0).cloned().collect();
            (!meshes.is_empty()).then(|| Instance {
                model: Arc::new(Model { meshes, bounds: inst.model.bounds }),
                m: inst.m,
                t: inst.t,
                bounds: inst.bounds,
            })
        })
        .collect();
    let bare = GeoMap::from_parts(map_id, stripped, map.terrain.clone());
    let no_blockers = build_and_query(map_id, &bare, &params, &grid, &tiles, from, to, "without walk obstacles", &at, radius);
    println!("as built: {normal}, without walk obstacles: {no_blockers}");
    Ok(())
}

/// The tiles of the box around both points and `at`, one tile of margin.
fn tiles_between(grid: &TileGrid, from: [f32; 3], to: [f32; 3], at: &[f32]) -> Vec<(u32, u32)> {
    let xs = [from[0], to[0], at[0]];
    let ys = [from[1], to[1], at[1]];
    let lo = grid.tile_at(xs.iter().cloned().fold(f32::MAX, f32::min), ys.iter().cloned().fold(f32::MAX, f32::min)).unwrap();
    let hi = grid.tile_at(xs.iter().cloned().fold(f32::MIN, f32::max), ys.iter().cloned().fold(f32::MIN, f32::max)).unwrap();
    let (x0, y0) = (lo.0.saturating_sub(1), lo.1.saturating_sub(1));
    let (x1, y1) = ((hi.0 + 1).min(grid.tiles_x - 1), (hi.1 + 1).min(grid.tiles_y - 1));
    (x0..=x1).flat_map(|x| (y0..=y1).map(move |y| (x, y))).collect()
}

#[allow(clippy::too_many_arguments)]
fn build_and_query(
    map_id: u32,
    map: &GeoMap,
    params: &BuildParams,
    grid: &TileGrid,
    keys: &[(u32, u32)],
    from: [f32; 3],
    to: [f32; 3],
    label: &str,
    at: &[f32],
    radius: f32,
) -> bool {
    let mut tiles: aion_nav::Tiles = keys
        .par_iter()
        .filter_map(|&(tx, ty)| match build::build_tile(map, params, grid, tx, ty) {
            Ok(Some(t)) => Some(((tx, ty), t)),
            Ok(None) => None,
            Err(e) => {
                eprintln!("tile {tx},{ty}: {e}");
                None
            }
        })
        .collect();
    tiles.sort_by_key(|(k, _)| *k);
    aion_nav::stitch::stitch(&mut tiles, grid, params.agent_height);
    seams(&tiles, grid);
    let nav = NavMap::new(NavFile::new(map_id, *params, *grid, &tiles));
    nav.load_all();
    let path = nav.find_path(from, to);
    println!(
        "{label}: snap from {:?} to {:?}, path {}",
        nav.snap(from),
        nav.snap(to),
        path.as_ref().map_or("none".to_string(), |p| format!("{} corners {:.0} m", p.len(), aion_nav::query::path_len(from, p)))
    );
    print_pieces(&tiles, at, radius, &[from, to]);
    path.is_some()
}

/// Polygons joined by a shared edge (same end points to 1 cm, as landmass links tiles) are one
/// piece. Prints the pieces around `at` as letters, the biggest piece of the box first.
fn print_pieces(tiles: &aion_nav::Tiles, at: &[f32], radius: f32, points: &[[f32; 3]]) {
    let polys: Vec<(usize, usize)> =
        tiles.iter().enumerate().flat_map(|(t, (_, m))| (0..m.polygons.len()).map(move |p| (t, p))).collect();
    let mut parent: Vec<usize> = (0..polys.len()).collect();
    fn find(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    let q = |v: [f32; 3]| [(v[0] * 100.0).round() as i64, (v[1] * 100.0).round() as i64, (v[2] * 100.0).round() as i64];
    let mut edges: HashMap<([i64; 3], [i64; 3]), usize> = HashMap::new();
    for (i, &(t, p)) in polys.iter().enumerate() {
        let m = &tiles[t].1;
        let poly = &m.polygons[p];
        for j in 0..poly.len() {
            let (a, b) = (q(m.vertices[poly[j] as usize]), q(m.vertices[poly[(j + 1) % poly.len()] as usize]));
            let key = if a < b { (a, b) } else { (b, a) };
            if let Some(&o) = edges.get(&key) {
                let (ra, rb) = (find(&mut parent, i), find(&mut parent, o));
                parent[ra] = rb;
            } else {
                edges.insert(key, i);
            }
        }
    }
    // polygons in the box, and the piece of each
    let (x0, y0) = (at[0] - radius, at[1] - radius);
    let inside = |m: &aion_nav::TileMesh, p: &[u16], x: f32, y: f32| {
        let n = p.len();
        (0..n).all(|j| {
            let a = m.vertices[p[j] as usize];
            let b = m.vertices[p[(j + 1) % n] as usize];
            (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0]) >= -1e-4
        })
    };
    let mut sizes: HashMap<usize, (usize, f32, f32)> = HashMap::new();
    let mut cells = Vec::new();
    let steps = (radius * 2.0) as usize;
    for row in 0..=steps {
        let y = y0 + (steps - row) as f32;
        let mut line = Vec::new();
        for col in 0..=steps {
            let x = x0 + col as f32;
            let mut best: Option<(f32, usize, f32)> = None;
            for (i, &(t, p)) in polys.iter().enumerate() {
                let m = &tiles[t].1;
                let poly = &m.polygons[p];
                if !inside(m, poly, x, y) {
                    continue;
                }
                let z = poly.iter().map(|&v| m.vertices[v as usize][2]).sum::<f32>() / poly.len() as f32;
                let dz = (z - at[2]).abs();
                if dz < 15.0 && best.is_none_or(|b| dz < b.0) {
                    best = Some((dz, find(&mut parent, i), z));
                }
            }
            if let Some((_, piece, z)) = best {
                let e = sizes.entry(piece).or_insert((0, f32::MAX, f32::MIN));
                e.0 += 1;
                e.1 = e.1.min(z);
                e.2 = e.2.max(z);
            }
            line.push(best.map(|b| (b.1, b.2)));
        }
        cells.push(line);
    }
    let mut order: Vec<_> = sizes.iter().collect();
    order.sort_by_key(|(_, s)| std::cmp::Reverse(s.0));
    let letter: HashMap<usize, char> =
        order.iter().enumerate().map(|(i, (k, _))| (**k, (b'A' + (i as u8).min(25)) as char)).collect();
    let letter_of = |r: usize| letter.get(&r).copied().unwrap_or('?');
    // the pieces the given points stand on (the polygon under them nearest in height)
    let mut point_pieces = Vec::new();
    for p in points {
        let mut best: Option<(f32, usize)> = None;
        for (i, &(t, pi)) in polys.iter().enumerate() {
            let m = &tiles[t].1;
            let poly = &m.polygons[pi];
            if inside(m, poly, p[0], p[1]) {
                let z = poly.iter().map(|&v| m.vertices[v as usize][2]).sum::<f32>() / poly.len() as f32;
                if best.is_none_or(|b| (z - p[2]).abs() < b.0) {
                    best = Some(((z - p[2]).abs(), find(&mut parent, i)));
                }
            }
        }
        let size = |r: usize| polys.iter().enumerate().filter(|(i, _)| find(&mut parent.clone(), *i) == r).count();
        match best {
            Some((_, r)) => {
                point_pieces.push(r);
                println!("  {p:?} is on piece {} ({} polygons)", letter_of(r), size(r))
            }
            None => println!("  {p:?} is on no polygon"),
        }
    }
    // near misses: boundary edges of the last point's piece with another piece's boundary edge
    // within 3 m across and 1.5 m in height
    if let Some(&target) = point_pieces.last() {
        let mut boundary: Vec<(usize, [f32; 3], [f32; 3])> = Vec::new();
        let mut count: HashMap<([i64; 3], [i64; 3]), usize> = HashMap::new();
        for &(t, p) in &polys {
            let m = &tiles[t].1;
            let poly = &m.polygons[p];
            for j in 0..poly.len() {
                let (a, b) = (q(m.vertices[poly[j] as usize]), q(m.vertices[poly[(j + 1) % poly.len()] as usize]));
                *count.entry(if a < b { (a, b) } else { (b, a) }).or_default() += 1;
            }
        }
        for (i, &(t, p)) in polys.iter().enumerate() {
            let m = &tiles[t].1;
            let poly = &m.polygons[p];
            for j in 0..poly.len() {
                let (va, vb) = (m.vertices[poly[j] as usize], m.vertices[poly[(j + 1) % poly.len()] as usize]);
                let (a, b) = (q(va), q(vb));
                if count[&if a < b { (a, b) } else { (b, a) }] == 1 {
                    boundary.push((find(&mut parent, i), va, vb));
                }
            }
        }
        let seg_dist = |p: [f32; 3], a: [f32; 3], b: [f32; 3]| {
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let l = dx * dx + dy * dy;
            let k = if l > 0.0 { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l).clamp(0.0, 1.0) } else { 0.0 };
            let c = [a[0] + k * dx, a[1] + k * dy, a[2] + k * (b[2] - a[2])];
            (((p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2)).sqrt(), (p[2] - c[2]).abs())
        };
        let ours: Vec<_> = boundary.iter().filter(|e| e.0 == target).collect();
        let theirs: Vec<_> = boundary.iter().filter(|e| e.0 != target).collect();
        let mut misses: Vec<(f32, [f32; 3], usize, [f32; 3])> = Vec::new();
        for o in &ours {
            let mid = [(o.1[0] + o.2[0]) / 2.0, (o.1[1] + o.2[1]) / 2.0, (o.1[2] + o.2[2]) / 2.0];
            let mut best: Option<(f32, usize, [f32; 3])> = None;
            for t in &theirs {
                let (d, dz) = seg_dist(mid, t.1, t.2);
                if d <= 3.0 && dz <= 1.5 && best.is_none_or(|b| d < b.0) {
                    best = Some((d, t.0, [(t.1[0] + t.2[0]) / 2.0, (t.1[1] + t.2[1]) / 2.0, (t.1[2] + t.2[2]) / 2.0]));
                }
            }
            if let Some((d, r, other)) = best {
                misses.push((d, mid, r, other));
            }
        }
        misses.sort_by(|a, b| a.0.total_cmp(&b.0));
        println!("  {} boundary edges of the piece come within 3 m of another piece:", misses.len());
        for (d, mid, r, other) in misses.iter().take(40) {
            let n = polys.iter().enumerate().filter(|(i, _)| find(&mut parent.clone(), *i) == *r).count();
            println!("    {d:.2} m: ({:.1} {:.1} {:.1}) -> piece {} ({n} polygons) at ({:.1} {:.1} {:.1})", mid[0], mid[1], mid[2], letter_of(*r), other[0], other[1], other[2]);
        }
    }
    // the chain of near misses (≤ GAP m across, ≤ 1 m in height) from the first point's piece
    // to the last's: where the cuts are
    if let [first, .., last] = point_pieces[..] {
        let gap: f32 = std::env::var("GAP").ok().and_then(|g| g.parse().ok()).unwrap_or(2.5);
        let max_dz: f32 = std::env::var("DZ").ok().and_then(|g| g.parse().ok()).unwrap_or(1.0);
        let mut count: HashMap<([i64; 3], [i64; 3]), usize> = HashMap::new();
        for &(t, p) in &polys {
            let m = &tiles[t].1;
            let poly = &m.polygons[p];
            for j in 0..poly.len() {
                let (a, b) = (q(m.vertices[poly[j] as usize]), q(m.vertices[poly[(j + 1) % poly.len()] as usize]));
                *count.entry(if a < b { (a, b) } else { (b, a) }).or_default() += 1;
            }
        }
        let mut mids: Vec<(usize, [f32; 3])> = Vec::new();
        for (i, &(t, p)) in polys.iter().enumerate() {
            let m = &tiles[t].1;
            let poly = &m.polygons[p];
            for j in 0..poly.len() {
                let (va, vb) = (m.vertices[poly[j] as usize], m.vertices[poly[(j + 1) % poly.len()] as usize]);
                let (a, b) = (q(va), q(vb));
                if count[&if a < b { (a, b) } else { (b, a) }] == 1 {
                    // points every metre along the edge
                    let len = ((vb[0] - va[0]).powi(2) + (vb[1] - va[1]).powi(2)).sqrt();
                    let n = (len.ceil() as usize).max(1);
                    for k in 0..=n {
                        let f = k as f32 / n as f32;
                        mids.push((find(&mut parent, i), [va[0] + f * (vb[0] - va[0]), va[1] + f * (vb[1] - va[1]), va[2] + f * (vb[2] - va[2])]));
                    }
                }
            }
        }
        let mut cell: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
        for (i, (_, p)) in mids.iter().enumerate() {
            cell.entry(((p[0] / gap).floor() as i32, (p[1] / gap).floor() as i32)).or_default().push(i);
        }
        // piece -> (other piece, gap, here, there)
        let mut links: HashMap<usize, HashMap<usize, (f32, [f32; 3], [f32; 3])>> = HashMap::new();
        for (i, (r, p)) in mids.iter().enumerate() {
            let (cx, cy) = ((p[0] / gap).floor() as i32, (p[1] / gap).floor() as i32);
            for dx in -1..=1 {
                for dy in -1..=1 {
                    for &j in cell.get(&(cx + dx, cy + dy)).into_iter().flatten() {
                        let (r2, p2) = mids[j];
                        if r2 == *r || j < i {
                            continue;
                        }
                        let d = ((p[0] - p2[0]).powi(2) + (p[1] - p2[1]).powi(2)).sqrt();
                        if d > gap || (p[2] - p2[2]).abs() > max_dz {
                            continue;
                        }
                        for (a, b, pa, pb) in [(*r, r2, *p, p2), (r2, *r, p2, *p)] {
                            let e = links.entry(a).or_default().entry(b).or_insert((f32::MAX, pa, pb));
                            if d < e.0 {
                                *e = (d, pa, pb);
                            }
                        }
                    }
                }
            }
        }
        // fewest gaps first, then the narrowest
        let mut prev: HashMap<usize, usize> = HashMap::new();
        let mut queue = std::collections::VecDeque::from([first]);
        prev.insert(first, first);
        while let Some(r) = queue.pop_front() {
            if r == last {
                break;
            }
            let mut next: Vec<_> = links.get(&r).into_iter().flatten().collect();
            next.sort_by(|a, b| a.1 .0.total_cmp(&b.1 .0));
            for (&o, _) in next {
                if !prev.contains_key(&o) {
                    prev.insert(o, r);
                    queue.push_back(o);
                }
            }
        }
        if prev.contains_key(&last) {
            let mut chain = vec![last];
            while *chain.last().unwrap() != first {
                chain.push(prev[chain.last().unwrap()]);
            }
            chain.reverse();
            println!("  chain of {} gaps (≤ {gap} m) from the first point's piece to the last's:", chain.len() - 1);
            for w in chain.windows(2) {
                let (d, a, b) = links[&w[0]][&w[1]];
                let n = polys.iter().enumerate().filter(|(i, _)| find(&mut parent.clone(), *i) == w[1]).count();
                println!("    {d:.2} m from ({:.1} {:.1} {:.1}) to ({:.1} {:.1} {:.1}), into a piece of {n} polygons", a[0], a[1], a[2], b[0], b[1], b[2]);
            }
        } else {
            println!("  no chain of gaps ≤ {gap} m between the points' pieces");
        }
    }
    // `POLYDUMP=file`: every polygon in the box as `piece x y z x y z ...`
    if let Ok(path) = std::env::var("POLYDUMP") {
        use std::io::Write;
        let mut w = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
        let city = point_pieces.first().copied();
        let therf = point_pieces.last().copied();
        for (i, &(t, pi)) in polys.iter().enumerate() {
            let m = &tiles[t].1;
            let poly = &m.polygons[pi];
            let vs: Vec<[f32; 3]> = poly.iter().map(|&k| m.vertices[k as usize]).collect();
            if vs.iter().all(|v| (v[0] - at[0]).abs() > radius || (v[1] - at[1]).abs() > radius) {
                continue;
            }
            let r = find(&mut parent, i);
            let tag = if Some(r) == city { "CITY".to_string() } else if Some(r) == therf { "THERF".to_string() } else { r.to_string() };
            write!(w, "{tag}").unwrap();
            for v in vs {
                write!(w, " {:.2} {:.2} {:.2}", v[0], v[1], v[2]).unwrap();
            }
            writeln!(w).unwrap();
        }
    }
    let _ = point_pieces;
    // `POLYS="x y;x y"`: every polygon over those points
    if let Ok(list) = std::env::var("POLYS") {
        for xy in list.split(';') {
            let v: Vec<f32> = xy.split_whitespace().map(|a| a.parse().unwrap()).collect();
            println!("  polygons over ({}, {}):", v[0], v[1]);
            for (i, &(t, pi)) in polys.iter().enumerate() {
                let m = &tiles[t].1;
                let poly = &m.polygons[pi];
                if inside(m, poly, v[0], v[1]) {
                    let zs: Vec<f32> = poly.iter().map(|&k| m.vertices[k as usize][2]).collect();
                    let r = find(&mut parent, i);
                    let xs: Vec<String> = poly.iter().map(|&k| { let p = m.vertices[k as usize]; format!("({:.1} {:.1} {:.1})", p[0], p[1], p[2]) }).collect();
                    println!("    tile {:?} poly {pi} piece {} z {:.2}..{:.2}: {}", tiles[t].0, letter_of(r),
                        zs.iter().cloned().fold(f32::MAX, f32::min), zs.iter().cloned().fold(f32::MIN, f32::max), xs.join(" "));
                }
            }
        }
    }
    for (k, s) in &order {
        println!("  piece {}: {} cells, z {:.1}..{:.1}", letter[k], s.0, s.1, s.2);
    }
    println!("  x {x0:.0}.. (1 m a column), y from {:.0} down", y0 + steps as f32);
    // heights next to the pieces: one character a metre from 10 m below `at` ('0'), '.' none
    const Z: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    for line in &cells {
        let s: String = line.iter().map(|c| c.map_or('.', |(p, _)| letter[&p])).collect();
        let h: String = line
            .iter()
            .map(|c| c.map_or('.', |(_, z)| Z[((z - at[2] + 10.0).floor().clamp(0.0, 35.0)) as usize] as char))
            .collect();
        println!("  {s}   {h}");
    }
}

/// Height of the triangle at (x, y) and its normal's z, if the point is inside it seen from above.
fn ray_z(a: [f32; 3], b: [f32; 3], c: [f32; 3], x: f32, y: f32) -> Option<(f32, f32)> {
    let d = (b[1] - c[1]) * (a[0] - c[0]) + (c[0] - b[0]) * (a[1] - c[1]);
    if d.abs() < 1e-9 {
        return None;
    }
    let l1 = ((b[1] - c[1]) * (x - c[0]) + (c[0] - b[0]) * (y - c[1])) / d;
    let l2 = ((c[1] - a[1]) * (x - c[0]) + (a[0] - c[0]) * (y - c[1])) / d;
    let l3 = 1.0 - l1 - l2;
    if l1 < 0.0 || l2 < 0.0 || l3 < 0.0 {
        return None;
    }
    let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    Some((l1 * a[2] + l2 * b[2] + l3 * c[2], if len > 0.0 { n[2] / len } else { 0.0 }))
}

/// Tile edges after stitching: polygon edges on a shared tile line that have no edge with the
/// same end points (1 cm) in the neighbour, while the neighbour has ground there at about the
/// same height. landmass links only exact matches, so these are cuts.
fn seams(tiles: &aion_nav::Tiles, grid: &TileGrid) {
    let index: HashMap<(u32, u32), usize> = tiles.iter().enumerate().map(|(i, (k, _))| (*k, i)).collect();
    let q = |v: [f32; 3]| [(v[0] * 100.0).round() as i64, (v[1] * 100.0).round() as i64, (v[2] * 100.0).round() as i64];
    let on_line = |t: &aion_nav::TileMesh, axis: usize, c: f32| {
        let mut out = Vec::new();
        for p in &t.polygons {
            for i in 0..p.len() {
                let (a, b) = (t.vertices[p[i] as usize], t.vertices[p[(i + 1) % p.len()] as usize]);
                if (a[axis] - c).abs() < 0.01 && (b[axis] - c).abs() < 0.01 {
                    out.push((a, b));
                }
            }
        }
        out
    };
    let mut bad = 0;
    for ((tx, ty), t) in tiles.iter() {
        for (axis, nb) in [(0usize, (tx + 1, *ty)), (1, (*tx, ty + 1))] {
            let Some(&j) = index.get(&nb) else { continue };
            let c = grid.tile_min(nb.0, nb.1)[axis];
            let (ea, eb) = (on_line(t, axis, c), on_line(&tiles[j].1, axis, c));
            let s = 1 - axis;
            for (mine, theirs, who) in [(&ea, &eb, (tx, ty)), (&eb, &ea, (&nb.0, &nb.1))] {
                let keys: std::collections::HashSet<_> =
                    theirs.iter().map(|(a, b)| { let (a, b) = (q(*a), q(*b)); if a < b { (a, b) } else { (b, a) } }).collect();
                for (a, b) in mine.iter() {
                    let (ka, kb) = (q(*a), q(*b));
                    if keys.contains(&if ka < kb { (ka, kb) } else { (kb, ka) }) {
                        continue;
                    }
                    // does the neighbour have ground along this edge at about this height?
                    let mid = [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0, (a[2] + b[2]) / 2.0];
                    let near = theirs.iter().find(|(c0, c1)| {
                        let (lo, hi) = (c0[s].min(c1[s]), c0[s].max(c1[s]));
                        let (l2, h2) = (a[s].min(b[s]), a[s].max(b[s]));
                        let overlap = hi.min(h2) - lo.max(l2);
                        overlap > 0.05 && ((c0[2] + c1[2]) / 2.0 - mid[2]).abs() < 1.0
                    });
                    if let Some((c0, c1)) = near {
                        bad += 1;
                        if bad <= 30 {
                            println!(
                                "  seam: tile {who:?} edge ({:.2} {:.2} {:.2})-({:.2} {:.2} {:.2}) vs ({:.2} {:.2} {:.2})-({:.2} {:.2} {:.2})",
                                a[0], a[1], a[2], b[0], b[1], b[2], c0[0], c0[1], c0[2], c1[0], c1[1], c1[2]
                            );
                        }
                    }
                }
            }
        }
    }
    println!("  {bad} tile-edge polygon edges unmatched with ground beside them");
}
