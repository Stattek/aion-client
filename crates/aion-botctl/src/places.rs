//! The names of places on the game's maps, with where they are: `map-names.json`, spelled as on the
//! game's own maps and outlined as in the server's zones.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct Place {
    pub name: String,
    /// Where its name stands (x, y).
    pub at: [f32; 2],
    /// Lowest and highest z.
    z: [f32; 2],
    /// Its corners.
    area: Vec<[f32; 2]>,
    /// 1: named on the game's map; 2: smaller; 0: another part of one already named.
    pub rank: u8,
    /// `lower`, `core` or `upper` in Reshanta.
    pub layer: Option<String>,
}

impl Place {
    fn contains(&self, x: f32, y: f32) -> bool {
        let mut inside = false;
        for (i, a) in self.area.iter().enumerate() {
            let b = self.area[(i + 1) % self.area.len()];
            if (a[1] > y) != (b[1] > y) && x < a[0] + (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]) {
                inside = !inside;
            }
        }
        inside
    }
}

/// The places of a map, the biggest first.
pub fn on(map: u32) -> &'static [Place] {
    static ALL: OnceLock<HashMap<u32, Vec<Place>>> = OnceLock::new();
    // (a test reads it: never empty for a reader)
    ALL.get_or_init(|| serde_json::from_str(include_str!("../map-names.json")).unwrap_or_default()).get(&map).map_or(&[], |v| v)
}

/// The smallest place around a point.
pub fn around(map: u32, [x, y, z]: [f32; 3]) -> Option<&'static str> {
    on(map).iter().rev().find(|p| (p.z[0]..=p.z[1]).contains(&z) && p.contains(x, y)).map(|p| p.name.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_of_the_game() {
        let all: HashMap<u32, Vec<Place>> = serde_json::from_str(include_str!("../map-names.json")).unwrap();
        assert_eq!(all.len(), 104);
        for (map, places) in &all {
            assert!(places.iter().any(|p| p.rank == 1), "{map}");
            for p in places {
                assert!(p.area.len() >= 3 && p.z[0] < p.z[1] && p.at.iter().all(|v| (0.0..4096.0).contains(v)), "{map} {}", p.name);
                assert_eq!(p.layer.is_some(), *map == 400010000, "{}", p.name);
            }
        }
    }

    /// Spawns of the server: the smallest place counts, on the right layer.
    #[test]
    fn where_things_are() {
        assert_eq!(around(400010000, [2136.0, 1931.0, 2323.0]), Some("Divine Fortress"));
        assert_eq!(around(400010000, [2136.0, 1931.0, 100.0]), None);
        assert_eq!(around(210020000, [-5.0, 0.0, 0.0]), None);
        // (instances: the treasury's middle and Nochsana's fortress; Fire Temple has no named places)
        assert_eq!(around(300230000, [640.0, 775.0, 220.0]), Some("Kaliga Treasury"));
        assert!(on(300030000).iter().any(|p| p.name == "Nochsana Training Fortress" && p.rank == 1));
        assert!(on(320100000).is_empty());
    }
}
