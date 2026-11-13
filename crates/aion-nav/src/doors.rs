//! Doors: the boxes of the door meshes in the server's geodata, by map and door id.
//!
//! The navmesh is built without anything that can despawn, doors included, so paths run through
//! doorways whether the door is open or not. `aion-nav-build --doors` writes the world bounds of
//! every door's mesh (its closed state, `DespawnableType.DOOR_STATE1`; the open state's when the
//! data has no other) to `<dir>/doors.txt`, one `map id minx miny minz maxx maxy maxz` per line.
//! The server measures "near enough to open" against the same bounds
//! (`StaticDoorService.isNearDoor`: within 5 m of them).

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::geo::Aabb;

/// A door mesh instance in a map's geodata.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeoDoor {
    pub id: u32,
    /// The mesh of the open door (`DOOR_STATE2`), not the closed one.
    pub open_state: bool,
    pub bounds: Aabb,
}

/// A door's box in the world.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DoorBox {
    pub id: u32,
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl DoorBox {
    pub fn center(&self) -> [f32; 3] {
        [(self.min[0] + self.max[0]) / 2.0, (self.min[1] + self.max[1]) / 2.0, (self.min[2] + self.max[2]) / 2.0]
    }

    /// Whether `p` is inside the box grown by `pad` on every side.
    pub fn near(&self, p: [f32; 3], pad: f32) -> bool {
        (0..3).all(|i| p[i] >= self.min[i] - pad && p[i] <= self.max[i] + pad)
    }

    /// Whether the straight line from `a` to `b` passes through the box grown by `pad` sideways
    /// (x, y); in height the box counts from `pad` below its floor to its top, since paths run on
    /// the ground under the door's mesh.
    pub fn crossed_by(&self, a: [f32; 3], b: [f32; 3], pad: f32) -> bool {
        let min = [self.min[0] - pad, self.min[1] - pad, self.min[2] - pad];
        let max = [self.max[0] + pad, self.max[1] + pad, self.max[2]];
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

/// Where `aion-nav-build --doors` writes the boxes.
pub fn doors_path(dir: &Path) -> PathBuf {
    dir.join("doors.txt")
}

/// One box per door: the closed state's mesh, else the open state's; several meshes of one
/// state are joined.
pub fn door_boxes(doors: &[GeoDoor]) -> Vec<DoorBox> {
    let mut by_id: HashMap<u32, (Option<Aabb>, Option<Aabb>)> = HashMap::new();
    for d in doors.iter().filter(|d| !d.bounds.is_empty()) {
        let e = by_id.entry(d.id).or_default();
        let slot = if d.open_state { &mut e.1 } else { &mut e.0 };
        let b = slot.get_or_insert(Aabb::EMPTY);
        b.add(d.bounds.min);
        b.add(d.bounds.max);
    }
    let mut out: Vec<DoorBox> = by_id.into_iter().filter_map(|(id, (closed, open))| closed.or(open).map(|b| DoorBox { id, min: b.min, max: b.max })).collect();
    out.sort_by_key(|d| d.id);
    out
}

pub fn write_doors(dir: &Path, maps: &[(u32, Vec<DoorBox>)]) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = doors_path(dir);
    let mut w = std::io::BufWriter::new(std::fs::File::create(&path)?);
    writeln!(w, "# map door minx miny minz maxx maxy maxz (aion-nav-build --doors)")?;
    for (map, doors) in maps {
        for d in doors {
            writeln!(w, "{map} {} {} {} {} {} {} {}", d.id, d.min[0], d.min[1], d.min[2], d.max[0], d.max[1], d.max[2])?;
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
        if n.len() == 6 {
            out.entry(map).or_default().push(DoorBox { id, min: [n[0], n[1], n[2]], max: [n[3], n[4], n[5]] });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_and_crossings() {
        let aabb = |min, max| Aabb { min, max };
        let doors = [
            GeoDoor { id: 7, open_state: true, bounds: aabb([0.0, 0.0, 0.0], [1.0, 9.0, 3.0]) },
            GeoDoor { id: 7, open_state: false, bounds: aabb([10.0, 0.0, 100.0], [10.4, 4.0, 104.0]) },
            GeoDoor { id: 9, open_state: true, bounds: aabb([50.0, 50.0, 0.0], [54.0, 50.5, 4.0]) },
        ];
        let boxes = door_boxes(&doors);
        // the closed mesh where there is one, the open one otherwise
        assert_eq!(boxes.len(), 2);
        assert_eq!((boxes[0].id, boxes[0].min, boxes[0].max), (7, [10.0, 0.0, 100.0], [10.4, 4.0, 104.0]));
        assert_eq!(boxes[1].id, 9);
        let d = boxes[0];
        // straight through the doorway, on the floor; past its side; on the floor below
        assert!(d.crossed_by([5.0, 2.0, 100.0], [15.0, 2.0, 100.2], 0.3));
        assert!(!d.crossed_by([5.0, 6.0, 100.0], [15.0, 6.0, 100.0], 0.3));
        assert!(!d.crossed_by([5.0, 2.0, 90.0], [15.0, 2.0, 90.0], 0.3));
        // stopping short of it; walking along it
        assert!(!d.crossed_by([5.0, 2.0, 100.0], [9.0, 2.0, 100.0], 0.3));
        assert!(!d.crossed_by([9.0, -3.0, 100.0], [9.0, 8.0, 100.0], 0.3));
        assert!(d.near([8.0, 2.0, 101.0], 5.0) && !d.near([2.0, 2.0, 101.0], 5.0));
        // the file
        let dir = std::env::temp_dir().join(format!("aion-doors-test-{}", std::process::id()));
        write_doors(&dir, &[(300, boxes.clone())]).unwrap();
        assert_eq!(read_doors(&dir).get(&300), Some(&boxes));
        std::fs::remove_dir_all(&dir).ok();
        assert!(read_doors(&dir).is_empty());
    }
}
