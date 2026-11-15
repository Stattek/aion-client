//! Fortress shields: the meshes with material 11 in the server's geodata (`SiegeShield`).
//!
//! While a fortress is under its shield, a player of another race whose movement crosses one
//! of these meshes dies (`CollisionDieActor`). The navmesh knows nothing of them, so
//! `aion-nav-build --shields` writes their triangles to `<dir>/shields.txt`, one
//! `map shield x0 y0 z0 x1 y1 z1 x2 y2 z2` per line (`shield`: a running number per map), and
//! the bots test their flights and walks against them.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The server's material id of shield meshes.
pub const SHIELD_MATERIAL: u8 = 11;

/// Shield meshes the server doesn't attach to a fortress (`ShieldService.IGNORED_SHIELDS_BY_MAP_ID`:
/// the artifact bases of Reshanta), by map and model file name.
const IGNORED: [(u32, &str); 1] = [(400010000, "bu_ab_samjung_base_01_shield.cgf")];

pub fn ignored(map_id: u32, model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    IGNORED.iter().any(|(m, n)| *m == map_id && model.ends_with(n))
}

type Triangle = [[f32; 3]; 3];

/// One shield mesh in the world.
#[derive(Debug, Clone, PartialEq)]
pub struct Shield {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub triangles: Vec<[[f32; 3]; 3]>,
}

impl Shield {
    pub fn new(triangles: Vec<[[f32; 3]; 3]>) -> Self {
        let (mut min, mut max) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
        for p in triangles.iter().flatten() {
            for i in 0..3 {
                min[i] = min[i].min(p[i]);
                max[i] = max[i].max(p[i]);
            }
        }
        Self { min, max, triangles }
    }

    pub fn center(&self) -> [f32; 3] {
        [(self.min[0] + self.max[0]) / 2.0, (self.min[1] + self.max[1]) / 2.0, (self.min[2] + self.max[2]) / 2.0]
    }

    /// Whether the straight line from `a` to `b` goes through the mesh.
    pub fn crossed_by(&self, a: [f32; 3], b: [f32; 3]) -> bool {
        if (0..3).any(|i| a[i].max(b[i]) < self.min[i] || a[i].min(b[i]) > self.max[i]) {
            return false;
        }
        self.triangles.iter().any(|t| segment_hits(a, b, t))
    }

    /// Whether a path from `from` along `corners` goes through the mesh.
    pub fn crossed_by_path(&self, from: [f32; 3], corners: &[[f32; 3]]) -> bool {
        let mut prev = from;
        corners.iter().any(|&c| {
            let hit = self.crossed_by(prev, c);
            prev = c;
            hit
        })
    }
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Möller–Trumbore, for the segment `a`..`b`.
fn segment_hits(a: [f32; 3], b: [f32; 3], t: &[[f32; 3]; 3]) -> bool {
    let d = sub(b, a);
    let (e1, e2) = (sub(t[1], t[0]), sub(t[2], t[0]));
    let h = cross(d, e2);
    let det = dot(e1, h);
    if det.abs() < 1e-9 {
        return false;
    }
    let inv = 1.0 / det;
    let s = sub(a, t[0]);
    let u = dot(s, h) * inv;
    if !(0.0..=1.0).contains(&u) {
        return false;
    }
    let q = cross(s, e1);
    let v = dot(d, q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return false;
    }
    let k = dot(e2, q) * inv;
    (0.0..=1.0).contains(&k)
}

/// Where `aion-nav-build --shields` writes the triangles.
pub fn shields_path(dir: &Path) -> PathBuf {
    dir.join("shields.txt")
}

pub fn write_shields(dir: &Path, maps: &[(u32, Vec<Shield>)]) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = shields_path(dir);
    let mut w = std::io::BufWriter::new(std::fs::File::create(&path)?);
    writeln!(w, "# map shield x0 y0 z0 x1 y1 z1 x2 y2 z2 (aion-nav-build --shields)")?;
    for (map, shields) in maps {
        for (i, s) in shields.iter().enumerate() {
            for t in &s.triangles {
                write!(w, "{map} {i}")?;
                for v in t.iter().flatten() {
                    write!(w, " {v}")?;
                }
                writeln!(w)?;
            }
        }
    }
    w.flush()?;
    Ok(path)
}

/// The shields by map; empty when the file is missing (shields are then unknown to the bots).
pub fn read_shields(dir: &Path) -> HashMap<u32, Vec<Shield>> {
    let mut tris: HashMap<u32, Vec<(u32, Vec<Triangle>)>> = HashMap::new();
    let Ok(text) = std::fs::read_to_string(shields_path(dir)) else { return HashMap::new() };
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let mut f = line.split_whitespace();
        let (Some(map), Some(id)) = (f.next().and_then(|v| v.parse::<u32>().ok()), f.next().and_then(|v| v.parse::<u32>().ok())) else { continue };
        let n: Vec<f32> = f.filter_map(|v| v.parse().ok()).collect();
        if n.len() != 9 {
            continue;
        }
        let t = [[n[0], n[1], n[2]], [n[3], n[4], n[5]], [n[6], n[7], n[8]]];
        let list = tris.entry(map).or_default();
        match list.iter_mut().find(|(i, _)| *i == id) {
            Some((_, v)) => v.push(t),
            None => list.push((id, vec![t])),
        }
    }
    tris.into_iter().map(|(map, list)| (map, list.into_iter().map(|(_, t)| Shield::new(t)).collect())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wall in the plane x = 10, 20 m wide (y 0..20) and 20 m high (z 100..120).
    fn wall() -> Shield {
        let (a, b, c, d) = ([10.0, 0.0, 100.0], [10.0, 20.0, 100.0], [10.0, 20.0, 120.0], [10.0, 0.0, 120.0]);
        Shield::new(vec![[a, b, c], [a, c, d]])
    }

    #[test]
    fn segments_through_and_past_a_shield() {
        let s = wall();
        assert_eq!((s.min, s.max), ([10.0, 0.0, 100.0], [10.0, 20.0, 120.0]));
        // straight through; stopping short; past its side; over the top; under it
        assert!(s.crossed_by([0.0, 10.0, 110.0], [20.0, 10.0, 110.0]));
        assert!(!s.crossed_by([0.0, 10.0, 110.0], [9.0, 10.0, 110.0]));
        assert!(!s.crossed_by([0.0, 25.0, 110.0], [20.0, 25.0, 110.0]));
        assert!(!s.crossed_by([0.0, 10.0, 125.0], [20.0, 10.0, 125.0]));
        assert!(!s.crossed_by([0.0, 10.0, 95.0], [20.0, 10.0, 95.0]));
        // slanting down through it; along it
        assert!(s.crossed_by([0.0, 10.0, 130.0], [20.0, 10.0, 100.0]));
        assert!(!s.crossed_by([5.0, 0.0, 110.0], [5.0, 20.0, 110.0]));
        // a path whose second leg goes through
        assert!(s.crossed_by_path([0.0, 30.0, 110.0], &[[5.0, 10.0, 110.0], [15.0, 10.0, 110.0]]));
        assert!(!s.crossed_by_path([0.0, 30.0, 110.0], &[[5.0, 10.0, 110.0], [5.0, 0.0, 110.0]]));
    }

    #[test]
    fn the_file_and_the_ignored_ones() {
        let dir = std::env::temp_dir().join(format!("aion-shields-test-{}", std::process::id()));
        let other = Shield::new(vec![[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.5]]]);
        write_shields(&dir, &[(400, vec![wall(), other.clone()])]).unwrap();
        assert_eq!(read_shields(&dir).get(&400), Some(&vec![wall(), other]));
        std::fs::remove_dir_all(&dir).ok();
        assert!(read_shields(&dir).is_empty());
        assert!(ignored(400010000, "levels/common/abyss/abcastle/castle_samjung/BU_AB_Samjung_Base_01_Shield.cgf"));
        assert!(!ignored(400010000, "levels/common/abyss/abcastle/castleshield/bu_ab_castleshield_halfmoon_02b.cgf"));
        assert!(!ignored(210050000, "bu_ab_samjung_base_01_shield.cgf"));
    }
}
