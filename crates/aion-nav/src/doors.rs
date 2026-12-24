//! Doors: the turned boxes of the door meshes in the server's geodata, by map and door id.
//!
//! The navmesh is built without anything that can despawn, doors included, so paths run through
//! doorways whether the door is open or not. `aion-nav-build --doors` writes the box around every
//! door's mesh (its closed state, `DespawnableType.DOOR_STATE1`; the open state's when the data has
//! no other) to `<dir>/doors.txt`, one `map id x y z hx hy hz dx dy` per line: its center, half its
//! size along its own sides, and the direction of the first of them on the ground. Files from before
//! 2026-12-24 have the box along the map's axes instead (`map id minx miny minz maxx maxy maxz`) and
//! still load. A door that stands diagonally filled such a box from corner to corner: Kromede's
//! Trial's door 2, 15.3 x 2.1 m, took 12.6 x 12.3 m, with the monster that carries its key inside.
//!
//! The server measures "near enough to open" against the box along the axes
//! (`StaticDoorService.isNearDoor`: within 5 m of it).

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::geo::Aabb;

/// A box is only turned when that leaves less than this share of the ground it covers.
const TURN_BELOW: f32 = 0.9;

/// Steps (m) in which a path is followed along the ground at a door.
const GROUND_STEP: f32 = 1.0;

/// A door mesh instance in a map's geodata.
#[derive(Debug, Clone, PartialEq)]
pub struct GeoDoor {
    pub id: u32,
    /// The mesh of the open door (`DOOR_STATE2`), not the closed one.
    pub open_state: bool,
    /// The mesh's vertices in the world.
    pub points: Vec<[f32; 3]>,
}

/// A door's box in the world, turned with the door (upright, though: its height is along z).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DoorBox {
    pub id: u32,
    pub center: [f32; 3],
    /// Half its size along `dir`, across it, and in height.
    pub half: [f32; 3],
    /// Where its first side points on the ground (a unit vector).
    pub dir: [f32; 2],
}

impl DoorBox {
    /// A box along the map's axes.
    pub fn upright(id: u32, min: [f32; 3], max: [f32; 3]) -> Self {
        let mid = |i: usize| (min[i] + max[i]) / 2.0;
        let half = |i: usize| (max[i] - min[i]) / 2.0;
        Self { id, center: [mid(0), mid(1), mid(2)], half: [half(0), half(1), half(2)], dir: [1.0, 0.0] }
    }

    /// The smallest box around the points, whichever way it is turned; `None` without points.
    /// (Of the mesh itself, not of its model's axes, which it need not follow.) Round and square
    /// ones, for which turning gains nothing, stay along the map's axes.
    pub fn around(id: u32, points: &[[f32; 3]]) -> Option<Self> {
        let mut bounds = Aabb::EMPTY;
        points.iter().for_each(|&p| bounds.add(p));
        if bounds.is_empty() {
            return None;
        }
        let upright = Self::upright(id, bounds.min, bounds.max);
        let mut best = upright;
        // the smallest rectangle around a convex outline has a side along one of its edges
        let hull = hull(points);
        for (i, a) in hull.iter().enumerate() {
            let b = hull[(i + 1) % hull.len()];
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let len = dx.hypot(dy);
            if len < 1e-3 {
                continue;
            }
            let (dx, dy) = (dx / len, dy / len);
            let (mut lo, mut hi) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
            for p in &hull {
                for (k, v) in [p[0] * dx + p[1] * dy, p[1] * dx - p[0] * dy].into_iter().enumerate() {
                    lo[k] = lo[k].min(v);
                    hi[k] = hi[k].max(v);
                }
            }
            let half = [((hi[0] - lo[0]) / 2.0) as f32, ((hi[1] - lo[1]) / 2.0) as f32];
            if half[0] * half[1] < best.half[0] * best.half[1] {
                let (u, v) = ((lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0);
                best.center = [(u * dx - v * dy) as f32, (u * dy + v * dx) as f32, best.center[2]];
                best.half = [half[0], half[1], best.half[2]];
                best.dir = [dx as f32, dy as f32];
            }
        }
        let area = |b: &Self| b.half[0] * b.half[1];
        Some(if area(&best) < area(&upright) * TURN_BELOW { best } else { upright })
    }

    /// `p` from the box's center, along its own sides.
    fn local(&self, p: [f32; 3]) -> [f32; 3] {
        let [x, y, z] = [p[0] - self.center[0], p[1] - self.center[1], p[2] - self.center[2]];
        let [dx, dy] = self.dir;
        [x * dx + y * dy, y * dx - x * dy, z]
    }

    /// Whether `p` is inside the box grown by `pad` on every side.
    pub fn near(&self, p: [f32; 3], pad: f32) -> bool {
        let p = self.local(p);
        (0..3).all(|i| p[i].abs() <= self.half[i] + pad)
    }

    /// Whether the straight line from `a` to `b` passes through the box grown by `pad` sideways
    /// (along the ground); in height the box counts from `pad` below its floor to its top, since
    /// paths run on the ground under the door's mesh.
    pub fn crossed_by(&self, a: [f32; 3], b: [f32; 3], pad: f32) -> bool {
        self.crossed_between(a, b, pad, -self.half[2] - pad, self.half[2])
    }

    /// Whether the way from `from` along `corners` passes through the box (as in
    /// [`Self::crossed_by`]). A path only has corners where it turns, so on a slope the straight
    /// line between two of them runs above or below the floor: a leg that passes the door at the
    /// wrong height is followed along the `ground` (x, y, near z). (Miren Chamber's doors at the
    /// foot of a ramp, 2026-12-24.)
    pub fn crossed_along(&self, from: [f32; 3], corners: &[[f32; 3]], pad: f32, ground: impl Fn(f32, f32, f32) -> Option<f32>) -> bool {
        let mut a = from;
        corners.iter().any(|&b| {
            let start = std::mem::replace(&mut a, b);
            if self.crossed_by(start, b, pad) {
                return true;
            }
            if !self.crossed_between(start, b, pad, f32::NEG_INFINITY, f32::INFINITY) {
                return false;
            }
            let steps = ((b[0] - start[0]).hypot(b[1] - start[1]) / GROUND_STEP).ceil().max(1.0) as u32;
            let mut p = start;
            (1..=steps).any(|i| {
                let t = i as f32 / steps as f32;
                let (x, y) = (start[0] + (b[0] - start[0]) * t, start[1] + (b[1] - start[1]) * t);
                let q = [x, y, ground(x, y, p[2]).unwrap_or(p[2])];
                self.crossed_by(std::mem::replace(&mut p, q), q, pad)
            })
        })
    }

    /// Whether the line from `a` to `b` passes through the box grown by `pad` sideways, between
    /// the heights `low` and `high` over its center.
    fn crossed_between(&self, a: [f32; 3], b: [f32; 3], pad: f32, low: f32, high: f32) -> bool {
        let (a, b) = (self.local(a), self.local(b));
        let [hx, hy, _] = self.half;
        let min = [-hx - pad, -hy - pad, low];
        let max = [hx + pad, hy + pad, high];
        let (mut t0, mut t1) = (0.0f32, 1.0f32);
        for i in 0..3 {
            let d = b[i] - a[i];
            if d.abs() < 1e-6 {
                if a[i] < min[i] || a[i] > max[i] {
                    return false;
                }
                continue;
            }
            let (mut near, mut far) = ((min[i] - a[i]) / d, (max[i] - a[i]) / d);
            if near > far {
                std::mem::swap(&mut near, &mut far);
            }
            t0 = t0.max(near);
            t1 = t1.min(far);
            if t0 > t1 {
                return false;
            }
        }
        true
    }
}

/// The points' convex outline on the ground, counterclockwise.
fn hull(points: &[[f32; 3]]) -> Vec<[f64; 2]> {
    let mut sorted: Vec<[f64; 2]> = points.iter().map(|p| [p[0] as f64, p[1] as f64]).collect();
    sorted.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    sorted.dedup();
    let chain = |points: &mut dyn Iterator<Item = [f64; 2]>| {
        let mut out: Vec<[f64; 2]> = Vec::new();
        for p in points {
            while let [.., a, b] = out[..] {
                if (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]) > 0.0 {
                    break;
                }
                out.pop();
            }
            out.push(p);
        }
        out
    };
    let mut out = chain(&mut sorted.iter().copied());
    let back = chain(&mut sorted.iter().rev().copied());
    // (each chain ends where the other starts)
    out.pop();
    out.extend(&back[..back.len().saturating_sub(1)]);
    out
}

/// Where `aion-nav-build --doors` writes the boxes.
pub fn doors_path(dir: &Path) -> PathBuf {
    dir.join("doors.txt")
}

/// One box per door: around the closed state's mesh, else the open state's. Several meshes of
/// one state (two leaves, say) get one box around them all; the server's data has no such door
/// (2026-12-24).
pub fn door_boxes(doors: &[GeoDoor]) -> Vec<DoorBox> {
    let mut by_id: HashMap<u32, (Vec<[f32; 3]>, Vec<[f32; 3]>)> = HashMap::new();
    for d in doors {
        let e = by_id.entry(d.id).or_default();
        let slot = if d.open_state { &mut e.1 } else { &mut e.0 };
        slot.extend(&d.points);
    }
    let mut out: Vec<DoorBox> = by_id.into_iter().filter_map(|(id, (closed, open))| DoorBox::around(id, &closed).or_else(|| DoorBox::around(id, &open))).collect();
    out.sort_by_key(|d| d.id);
    out
}

pub fn write_doors(dir: &Path, maps: &[(u32, Vec<DoorBox>)]) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = doors_path(dir);
    let mut w = std::io::BufWriter::new(std::fs::File::create(&path)?);
    writeln!(w, "# map door x y z hx hy hz dx dy (aion-nav-build --doors)")?;
    for (map, doors) in maps {
        for d in doors {
            let ([x, y, z], [hx, hy, hz], [dx, dy]) = (d.center, d.half, d.dir);
            writeln!(w, "{map} {} {x} {y} {z} {hx} {hy} {hz} {dx} {dy}", d.id)?;
        }
    }
    w.flush()?;
    Ok(path)
}

/// The boxes by map; empty when the file is missing (doors then go by their template position).
pub fn read_doors(dir: &Path) -> HashMap<u32, Vec<DoorBox>> {
    let mut out: HashMap<u32, Vec<DoorBox>> = HashMap::new();
    let Ok(text) = std::fs::read_to_string(doors_path(dir)) else { return out };
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let mut f = line.split_whitespace();
        let (Some(map), Some(id)) = (f.next().and_then(|v| v.parse::<u32>().ok()), f.next().and_then(|v| v.parse::<u32>().ok())) else { continue };
        let n: Vec<f32> = f.filter_map(|v| v.parse().ok()).collect();
        let door = match n[..] {
            [x, y, z, hx, hy, hz, dx, dy] => DoorBox { id, center: [x, y, z], half: [hx, hy, hz], dir: [dx, dy] },
            // a file from before 2026-12-24
            [x0, y0, z0, x1, y1, z1] => DoorBox::upright(id, [x0, y0, z0], [x1, y1, z1]),
            _ => continue,
        };
        out.entry(map).or_default().push(door);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The corners of a box `size` big, turned by `deg` around its corner at `at`.
    fn slab(at: [f32; 3], size: [f32; 3], deg: f32) -> Vec<[f32; 3]> {
        let (sin, cos) = deg.to_radians().sin_cos();
        (0..8)
            .map(|i| {
                let [x, y, z] = [0, 1, 2].map(|k| if i >> k & 1 == 1 { size[k] } else { 0.0 });
                [at[0] + x * cos - y * sin, at[1] + x * sin + y * cos, at[2] + z]
            })
            .collect()
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    /// A folder of its own per test, removed by the caller.
    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("aion-doors-{name}-{}", std::process::id()))
    }

    #[test]
    fn boxes_and_crossings() {
        let doors = [
            GeoDoor { id: 7, open_state: true, points: slab([0.0; 3], [1.0, 9.0, 3.0], 0.0) },
            GeoDoor { id: 7, open_state: false, points: slab([10.0, 0.0, 100.0], [0.4, 4.0, 4.0], 0.0) },
            GeoDoor { id: 9, open_state: true, points: slab([50.0, 50.0, 0.0], [4.0, 0.5, 4.0], 0.0) },
            GeoDoor { id: 9, open_state: false, points: vec![] },
        ];
        let boxes = door_boxes(&doors);
        // the closed mesh where there is one, the open one otherwise
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[0], DoorBox::upright(7, [10.0, 0.0, 100.0], [10.4, 4.0, 104.0]));
        assert_eq!(boxes[1], DoorBox::upright(9, [50.0, 50.0, 0.0], [54.0, 50.5, 4.0]));
        let d = boxes[0];
        // straight through the doorway, on the floor; past its side; on the floor below
        assert!(d.crossed_by([5.0, 2.0, 100.0], [15.0, 2.0, 100.2], 0.3));
        assert!(!d.crossed_by([5.0, 6.0, 100.0], [15.0, 6.0, 100.0], 0.3));
        assert!(!d.crossed_by([5.0, 2.0, 90.0], [15.0, 2.0, 90.0], 0.3));
        // stopping short of it; walking along it
        assert!(!d.crossed_by([5.0, 2.0, 100.0], [9.0, 2.0, 100.0], 0.3));
        assert!(!d.crossed_by([9.0, -3.0, 100.0], [9.0, 8.0, 100.0], 0.3));
        assert!(d.near([8.0, 2.0, 101.0], 5.0) && !d.near([2.0, 2.0, 101.0], 5.0));
    }

    #[test]
    fn turned_boxes() {
        // 10 m long, 1 m thick, at 45 degrees: from (100, 200) towards +x and +y
        let d = DoorBox::around(3, &slab([100.0, 200.0, 50.0], [10.0, 1.0, 6.0], 45.0)).unwrap();
        let (long, thick) = (d.half[0].max(d.half[1]), d.half[0].min(d.half[1]));
        assert!(close(long, 5.0) && close(thick, 0.5) && close(d.half[2], 3.0), "{d:?}");
        assert!(d.near([103.5, 203.5, 51.0], 0.1), "in the slab");
        // in the corner of the box along the axes, 4 m in front of the slab
        assert!(!d.near([106.0, 201.0, 51.0], 1.0) && d.near([106.0, 201.0, 51.0], 4.0));
        // through it, on the floor and below its pad; along it, in front; stopping short; past its end
        assert!(d.crossed_by([106.0, 201.0, 50.0], [100.0, 207.0, 50.0], 0.4));
        assert!(!d.crossed_by([106.0, 201.0, 49.5], [100.0, 207.0, 49.5], 0.4));
        assert!(!d.crossed_by([106.0, 201.0, 56.1], [100.0, 207.0, 56.1], 0.4));
        assert!(!d.crossed_by([101.0, 199.0, 50.0], [108.0, 206.0, 50.0], 0.4));
        assert!(!d.crossed_by([106.0, 201.0, 50.0], [104.5, 202.5, 50.0], 0.4));
        assert!(!d.crossed_by([100.0, 198.0, 50.0], [98.0, 200.0, 50.0], 0.4));
        // two leaves in one wall are one door as wide as both
        let mut leaves = slab([100.0, 200.0, 50.0], [5.0, 1.0, 6.0], 45.0);
        let hinge = 5.0 * std::f32::consts::FRAC_1_SQRT_2;
        leaves.extend(slab([100.0 + hinge, 200.0 + hinge, 50.0], [5.0, 1.0, 6.0], 45.0));
        let both = DoorBox::around(3, &leaves).unwrap();
        assert!((0..3).all(|i| close(both.center[i], d.center[i])) && close(both.half[0] * both.half[1], 2.5), "{both:?}");
        // a square one gains little by turning a bit, a lot by turning a lot
        assert_eq!(DoorBox::around(3, &slab([0.0; 3], [4.0, 4.0, 3.0], 2.0)).unwrap().dir, [1.0, 0.0]);
        assert!(close(DoorBox::around(3, &slab([0.0; 3], [4.0, 4.0, 3.0], 45.0)).unwrap().half[0], 2.0));
        // a flat mesh, and none at all
        let flat = DoorBox::around(3, &slab([0.0; 3], [4.0, 0.0, 3.0], 30.0)).unwrap();
        assert!(close(flat.half[0].min(flat.half[1]), 0.0) && close(flat.half[0].max(flat.half[1]), 2.0), "{flat:?}");
        assert!(flat.crossed_by([0.0, 2.0, 0.0], [2.0, 0.0, 0.0], 0.0));
        assert_eq!(DoorBox::around(3, &[]), None);
    }

    #[test]
    fn paths_over_a_slope() {
        // level at 100 up to x = 10, then up at 45 degrees; a door across the way at x = 9
        let ground = |x: f32, _: f32, _: f32| Some(100.0 + (x - 10.0).max(0.0));
        let door = DoorBox::upright(1, [8.8, 0.0, 100.0], [9.2, 4.0, 103.0]);
        let (from, up) = ([0.0, 2.0, 100.0], [20.0, 2.0, 110.0]);
        // the straight line passes over it
        assert!(!door.crossed_by(from, up, 0.4));
        assert!(door.crossed_along(from, &[up], 0.4, ground) && door.crossed_along(up, &[from], 0.4, ground));
        assert!(!door.crossed_along(from, &[[8.0, 2.0, 100.0]], 0.4, ground), "short of it");
        assert!(!door.crossed_along([0.0, 6.0, 100.0], &[[20.0, 6.0, 110.0]], 0.4, ground), "beside it");
        // a floor below; and no ground known: the straight line has to do
        assert!(!door.crossed_along([0.0, 2.0, 90.0], &[[20.0, 2.0, 90.0]], 0.4, |_, _, _| Some(90.0)));
        assert!(door.crossed_along(from, &[[20.0, 2.0, 100.0]], 0.4, |_, _, _| None));
    }

    #[test]
    fn files_old_and_new() {
        let dir = temp("files");
        let boxes = vec![
            DoorBox::upright(1, [10.0, 0.0, 100.0], [10.4, 4.0, 104.0]),
            DoorBox::around(3, &slab([100.0, 200.0, 50.0], [10.0, 1.0, 6.0], 33.0)).unwrap(),
        ];
        write_doors(&dir, &[(300, boxes.clone())]).unwrap();
        assert_eq!(read_doors(&dir).get(&300), Some(&boxes));
        // from before the boxes were turned
        let old = "# map door minx miny minz maxx maxy maxz (aion-nav-build --doors)\n300 1 10 0 100 10.4 4 104\n300 2 1 2 3\n";
        std::fs::write(doors_path(&dir), old).unwrap();
        assert_eq!(read_doors(&dir).get(&300), Some(&boxes[..1].to_vec()));
        std::fs::remove_dir_all(&dir).ok();
        assert!(read_doors(&dir).is_empty());
    }

    /// Kromede's Trial (300230000): the Petrahulk Gatekeeper, who carries the key of door 2, stands
    /// in front of it, and the way on to Maga's Potion leads through it (Botvk, 2026-12-23: 144
    /// entries, its box along the axes had the Gatekeeper inside). Needs the built navmesh and
    /// `doors.txt` (`make nav`); skipped without them, or with a file of the old kind.
    #[test]
    fn kromedes_gatekeeper_is_in_front_of_his_door() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let path = dir.join("300230000.nav");
        let doors = read_doors(&dir);
        let Some(door) = doors.get(&300230000).and_then(|d| d.iter().find(|d| d.id == 2)).filter(|_| path.is_file()) else {
            eprintln!("no {} or door 2 in doors.txt, skipping", path.display());
            return;
        };
        if door.dir == [1.0, 0.0] {
            eprintln!("doors.txt is from before 2026-12-24 (make doors), skipping");
            return;
        }
        let nav = crate::NavMap::new(crate::NavFile::read(&path).unwrap());
        nav.ensure_tiles([-1e5, -1e5], [1e5, 1e5]);
        let crosses = |from: [f32; 3], to: [f32; 3]| {
            let path = nav.find_path(from, to).unwrap_or_else(|| panic!("no path to {to:?}"));
            door.crossed_along(from, &path, 0.4, |x, y, z| nav.ground_z(x, y, z))
        };
        let (entrance, gatekeeper, potion) = ([363.36, 264.25, 191.17], [392.146, 209.73, 145.892], [350.282, 168.371, 148.178]);
        assert!(!door.near(gatekeeper, 1.0), "{door:?}");
        assert!(!crosses(entrance, gatekeeper));
        assert!(crosses(entrance, potion) && crosses(gatekeeper, potion));
    }
}
