//! The guides (`aion_data::guide`) on the navmesh: every step can be walked to from the one
//! before, and the doors on the way open by then. Needs the built navmesh and `doors.txt` (`make
//! nav`) and the server's data (`AION_STATIC_DATA`); skipped without them.

use std::collections::HashSet;
use std::path::Path;

use aion_data::guide::{self, Act, Fact, Place};
use aion_data::DoorData;
use aion_nav::query::path_len;
use aion_nav::{NavFile, NavMap};

/// As the bots take doors (`bot/doors.rs` `DOOR_PAD`).
const PAD: f32 = 0.4;

/// Points along the way, a metre apart, on the ground.
fn walked(from: Place, way: &[Place], nav: &NavMap) -> Vec<Place> {
    let (mut a, mut z, mut out) = (from, from[2], vec![from]);
    for &b in way {
        let steps = (b[0] - a[0]).hypot(b[1] - a[1]).ceil().max(1.0);
        for i in 1..=steps as u32 {
            let t = i as f32 / steps;
            let (x, y) = (a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t);
            z = nav.ground_z(x, y, z).unwrap_or(z);
            out.push([x, y, z]);
        }
        a = b;
    }
    out
}

#[test]
fn every_step_is_reached_through_doors_that_open() {
    let Some(data) = std::env::var_os("AION_STATIC_DATA") else { return };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
    let boxes = aion_nav::doors::read_doors(&dir);
    let doors = DoorData::load_all(Path::new(&data)).unwrap();
    for g in guide::GUIDES {
        let path = NavFile::path(&dir, g.map);
        let Some(boxes) = boxes.get(&g.map).filter(|_| path.is_file()) else {
            eprintln!("no {} or no doors of it in doors.txt, skipping", path.display());
            continue;
        };
        let nav = NavMap::new(NavFile::read(&path).unwrap());
        nav.ensure_tiles([-1e5, -1e5], [1e5, 1e5]);
        let (mut from, mut keys, mut crossings) = (g.entrance, HashSet::new(), Vec::new());
        for (i, step) in g.steps.iter().enumerate() {
            let way = nav.find_path(from, step.at).unwrap_or_else(|| panic!("no way to {}", step.name));
            let mut crossed: Vec<u32> = boxes.iter().filter(|d| d.crossed_along(from, &way, PAD, |x, y, z| nav.ground_z(x, y, z))).map(|d| d.id).collect();
            crossed.sort_unstable();
            eprintln!("{}: {:.0} m, doors {crossed:?}", step.name, path_len(from, &way));
            for &door in &crossed {
                let t = doors.get(g.map, door).unwrap();
                assert!(t.opens_for(|key| keys.contains(&key)), "door {door} on the way to {}", step.name);
            }
            // not through the area a portal takes us to before we take it: entering it early can
            // spoil the run (Kromede's Trial's treasury)
            if let Some(portal) = g.steps[i..].iter().find(|s| s.act == Act::Portal) {
                for area in portal.done.iter().filter_map(|f| if let Fact::In(a) = f { Some(*a) } else { None }) {
                    assert!(area.contains(portal.lands.unwrap()));
                    assert!(!walked(from, &way, &nav).into_iter().any(|p| area.contains(p)), "the way to {} leads through {}", step.name, area.zone);
                }
            }
            if let Some(Fact::Holds(key)) = step.done.first() {
                keys.insert(*key);
            }
            crossings.push((step.npc, crossed));
            from = step.lands.unwrap_or(step.at);
        }
        if g.map == 300230000 {
            crossings.retain(|(_, doors)| !doors.is_empty());
            // (every other step has none)
            let expected: [(u32, &[u32]); 5] = [(216968, &[2]), (216981, &[326]), (700939, &[325]), (216982, &[325, 326]), (217000, &[81, 325, 326])];
            assert_eq!(crossings, expected.map(|(npc, d)| (npc, d.to_vec())));
        }
    }
}
