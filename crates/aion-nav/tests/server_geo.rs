//! Checks against the real server geodata. Set `AION_GEO` to `game-server/data/geo`; the tests
//! are skipped when it is unset. Run with `--release` (models.mesh is 70 MB).

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use aion_nav::geo::{GeoMap, Models};
use aion_nav::{build, BuildParams, LeapLimits, NavFile, NavMap, TileGrid};

const POETA: u32 = 210010000;

fn geo_dir() -> Option<PathBuf> {
    let dir = std::env::var_os("AION_GEO").map(PathBuf::from);
    if dir.is_none() {
        eprintln!("AION_GEO not set, skipping");
    }
    dir
}

/// Builds the given tiles of a map, each within a time limit.
fn build_tiles(dir: &Path, map_id: u32, tiles: &[(u32, u32)]) -> (BuildParams, TileGrid, aion_nav::Tiles) {
    let models = Models::load(dir).unwrap();
    let map = GeoMap::load(dir, map_id, &models).unwrap();
    let params = BuildParams::default();
    let grid = TileGrid::for_map(&map, &params).unwrap();
    let map = std::sync::Arc::new(map);
    let mut built = Vec::new();
    for &(tx, ty) in tiles {
        let (send, recv) = mpsc::channel();
        let m = map.clone();
        std::thread::spawn(move || send.send(build::build_tile(&m, &params, &grid, tx, ty)).unwrap());
        match recv.recv_timeout(Duration::from_secs(60)) {
            Ok(r) => {
                if let Some(t) = r.unwrap() {
                    built.push(((tx, ty), t));
                }
            }
            Err(_) => panic!("tile {tx},{ty} did not finish within 60 s"),
        }
    }
    aion_nav::stitch::stitch(&mut built, &grid, params.agent_height);
    (params, grid, built)
}

#[test]
fn poeta_start_area_is_walkable() {
    let Some(dir) = geo_dir() else { return };
    // Elyos start spawn in Poeta (player_initial_data.xml)
    let spawn = [1212.9423f32, 1044.8516, 140.75];
    let models = Models::load(&dir).unwrap();
    let map = GeoMap::load(&dir, POETA, &models).unwrap();
    assert!(map.terrain.is_some());
    let params = BuildParams::default();
    let grid = TileGrid::for_map(&map, &params).unwrap();
    let (tx, ty) = grid.tile_at(spawn[0], spawn[1]).unwrap();
    drop(map);
    let keys: Vec<(u32, u32)> = (tx - 1..=tx + 1).flat_map(|x| (ty - 1..=ty + 1).map(move |y| (x, y))).collect();
    let (params, grid, tiles) = build_tiles(&dir, POETA, &keys);
    let nav = NavMap::new(NavFile::new(POETA, params, grid, &tiles));
    let snapped = nav.snap(spawn).expect("spawn point is on the navmesh");
    assert!((snapped[2] - spawn[2]).abs() < 1.5, "{snapped:?}");
    // the spawn is 13 m east of a tile edge: going 20 m west must cross it directly
    let west = [spawn[0] - 20.0, spawn[1], spawn[2]];
    let path = nav.find_path(spawn, west).expect("path across the tile edge");
    let len = aion_nav::query::path_len(spawn, &path);
    assert!(len < 22.0, "detour of {len} m: {path:?}");
    let z = nav.ground_z(west[0], west[1], west[2] + 2.0).unwrap();
    assert!((path.last().unwrap()[2] - z).abs() < 0.5);
}

/// Tiles that once hung or failed the build (contours that can't be triangulated). `AION_GEO_TILES=x,y;x,y`
/// checks other tiles of Poeta.
#[test]
fn problem_tiles_finish() {
    let Some(dir) = geo_dir() else { return };
    let tiles: Vec<(u32, u32)> = std::env::var("AION_GEO_TILES")
        .unwrap_or_else(|_| "4,15;21,16".into())
        .split(';')
        .map(|t| {
            let (x, y) = t.split_once(',').unwrap();
            (x.trim().parse().unwrap(), y.trim().parse().unwrap())
        })
        .collect();
    build_tiles(&dir, POETA, &tiles);
}


/// A Daeva on a 3 m piece of navmesh at Altgard's arrival point (bot 401, 2026-10-29): the jump
/// off it has to be found with glide limits too. The glide band (45 m below) used to be sampled
/// as one band, which picked ground far below instead of the ledge right next to the edge.
/// Needs the built `nav/220030000.nav` (`make nav`); skipped without it.
#[test]
fn daeva_jumps_off_a_small_piece() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav/220030000.nav");
    if !path.exists() {
        eprintln!("{} not built, skipping", path.display());
        return;
    }
    let nav = NavMap::new(NavFile::read(&path).unwrap());
    let (from, to) = ([1670.82, 1755.32, 261.065], [1754.08, 1805.14, 255.917]);
    assert!(nav.find_path(from, to).is_none(), "the piece is joined now: pick another spot");
    for glide in [None, Some((45.0, 16.0))] {
        let (_, leap) = nav.find_leap(from, to, &aion_nav::LeapLimits { glide, ..Default::default() }).unwrap_or_else(|| panic!("no leap with glide {glide:?}"));
        assert_eq!(leap.kind, aion_nav::LeapKind::Jump, "{leap:?}");
    }
}

/// The ledges the [Spy] quests teleport onto (2422: Eltnen; 1430 and 1482: Morheim), where bots
/// with no quest left wandered for hours (2026-11-14): they lead nowhere, a Daeva glides off
/// them (from Eltnen's straight to open ground, from Morheim's by a ledge in between), and
/// nobody gets off on foot onto ground that leads anywhere.
/// Needs the built `nav/210020000.nav` and `nav/220020000.nav` (`make nav`); skipped without them.
#[test]
fn daeva_glides_off_the_spy_quest_ledges() {
    let glide = aion_nav::LeapLimits { glide: Some((200.0, 60.0)), ..Default::default() };
    for (map, ledge, hops) in [(210020000, [535.46, 2555.62, 326.636], 1), (220020000, [638.0, 2337.0, 425.0], 2)] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../nav/{map}.nav"));
        if !path.exists() {
            eprintln!("{} not built, skipping", path.display());
            continue;
        }
        let nav = NavMap::new(NavFile::read(&path).unwrap());
        assert!(nav.confined(ledge, 100.0), "{map}: the ledge is joined now: pick another spot");
        assert!(nav.find_way_off(ledge, &aion_nav::LeapLimits::default()).is_none_or(|(_, leap)| nav.confined(leap.to, 100.0)), "{map}: a way off on foot");
        let mut at = ledge;
        for hop in 1..=hops {
            let (_, leap) = nav.find_way_off(at, &glide).unwrap_or_else(|| panic!("{map}: no way off {at:?}"));
            assert_eq!(leap.kind, aion_nav::LeapKind::Glide, "{map}: {leap:?}");
            assert!(nav.find_path(leap.to, at).is_none(), "{map}: {leap:?} lands on the same piece");
            assert_eq!(nav.confined(leap.to, 100.0), hop < hops, "{map}: hop {hop} {leap:?}");
            at = leap.to;
        }
    }
}

/// Bots log in at (208, 1610) in Poeta on a piece only a 7.5 m crossing leaves (ground the
/// builder missed): no jump for a non-Daeva, but the bots' stuck fallback (8 m gap) finds it.
#[test]
fn stuck_bot_walks_off_poeta_ledge() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav/210010000.nav");
    if !path.exists() {
        eprintln!("{} not built, skipping", path.display());
        return;
    }
    let nav = NavMap::new(NavFile::read(&path).unwrap());
    let (from, to) = ([208.435, 1613.09, 104.852], [423.158, 1748.39, 120.01]);
    assert!(nav.find_path(from, to).is_none(), "the piece is joined now: pick another spot");
    assert!(nav.find_leap(from, to, &aion_nav::LeapLimits::default()).is_none());
    assert!(nav.find_leap(from, to, &aion_nav::LeapLimits { gap: 8.0, ..Default::default() }).is_some());
}

/// Bots left 8-13 m under the Verteron Citadel floor or above Altgard's ground (2026-11-01: a long
/// path leg's straight line ran through the citadel and the bot stopped on it; the server saved
/// that z). `snap` doesn't reach them, `nearest_ground` does, and from there the map is walkable.
/// Needs the built `nav/210030000.nav` and `nav/220030000.nav`; skipped without them.
#[test]
fn stranded_bots_find_the_ground() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
    let cases: [(u32, [f32; 3], [f32; 3], f32); 3] = [
        // Verteron Citadel, under the floor (bot 502)
        (210030000, [1315.09, 2016.13, 132.381], [1670.61, 1523.0, 119.0], 145.06),
        // Altgard, above the ground (bot 559)
        (220030000, [1751.72, 1234.92, 275.596], [1743.17, 1223.93, 265.5], 266.57),
        // Altgard (bot 509)
        (220030000, [1636.76, 1099.04, 263.633], [1743.17, 1223.93, 265.5], 255.18),
    ];
    for (map, at, elsewhere, ground) in cases {
        let path = dir.join(format!("{map}.nav"));
        if !path.exists() {
            eprintln!("{} not built, skipping", path.display());
            continue;
        }
        let nav = NavMap::new(NavFile::read(&path).unwrap());
        assert!(nav.snap(at).is_none(), "{at:?} snaps now: pick another spot");
        let g = nav.nearest_ground(at).unwrap_or_else(|| panic!("no ground near {at:?}"));
        assert!((g[2] - ground).abs() < 0.5, "{at:?}: ground {g:?}");
        assert!(nav.find_path(g, elsewhere).is_some(), "{g:?} cut off from {elsewhere:?}");
    }
}

/// The path that took bot 502 under the citadel floor: following the ground from one 2 m sample
/// to the next (what the bot's mover does) stays on it all the way; the straight line between
/// the corners of its 188 m leg is 11 m under the floor halfway.
#[test]
fn ground_follows_a_long_leg_through_verteron_citadel() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav/210030000.nav");
    if !path.exists() {
        eprintln!("{} not built, skipping", path.display());
        return;
    }
    let nav = NavMap::new(NavFile::read(&path).unwrap());
    let from = [1292.22, 2166.55, 150.856];
    let corners = nav.find_path(from, [1670.69, 1523.03, 115.02]).expect("path");
    let (mut prev, mut z) = (from, from[2]);
    let mut worst_line = 0.0f32;
    for c in corners {
        let n = (((c[0] - prev[0]).hypot(c[1] - prev[1])) / 2.0).ceil() as usize;
        for k in 1..n {
            let t = k as f32 / n as f32;
            let (x, y) = (prev[0] + (c[0] - prev[0]) * t, prev[1] + (c[1] - prev[1]) * t);
            z = nav.ground_z(x, y, z).unwrap_or_else(|| panic!("lost the ground at ({x}, {y}) near z {z}"));
            worst_line = worst_line.max((prev[2] + (c[2] - prev[2]) * t - z).abs());
        }
        prev = c;
        z = c[2];
    }
    assert!(worst_line > 8.0, "the straight line stays near the ground now ({worst_line} m): the test shows nothing");
}

/// Gunnar stands on Pandaemonium's walled arena floor (z 222.2); Garm outside it. The leap
/// search used to "drop" off the floor's edge to the underside of a stair 8 m under that same
/// floor (the navmesh had lost the floor over it to a signboard's erosion). Needs a navmesh
/// built with ceilings (version 2).
#[test]
fn no_leap_through_the_pandaemonium_arena_floor() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav/120010000.nav");
    if !path.exists() {
        eprintln!("{} not built, skipping", path.display());
        return;
    }
    let nav = NavMap::new(NavFile::read(&path).unwrap());
    nav.load_all();
    let (gunnar, garm) = ([987.53, 1546.93, 222.1], [1001.38, 1528.27, 222.19]);
    let (edge, under) = ([987.3, 1546.5, 222.5], [987.3, 1543.9, 214.1]);
    if nav.ceiling(under).is_none() {
        eprintln!("navmesh without ceilings (version 1), skipping");
        return;
    }
    // the stair's underside is roofed by the floor; the arena floor is open to the hall's roof
    assert!(nav.ceiling(under).unwrap() < 222.5, "{:?}", nav.ceiling(under));
    assert!(nav.ceiling(gunnar).unwrap() > 230.0, "{:?}", nav.ceiling(gunnar));
    assert!(nav.through_floor(edge, under));
    assert!(!nav.through_floor(under, under));
    if let Some((_, leap)) = nav.find_leap(gunnar, garm, &LeapLimits::default()) {
        assert!(leap.to[2] > 220.0, "a leap under the arena floor: {leap:?}");
    }
}

/// The Abyss gate's chamber (z 142.8) under Eltnen's town: Daevas glide into it off the bridge
/// (z 186; no other way in is known), which must go on working. From inside, the search for a way
/// off found the navmesh's hole round the gate's frame and "glided" through the floor to z 0.2
/// (bot 400, 2026-12-23). The long glides off the town itself are fine.
#[test]
fn no_way_through_the_floor_of_eltnens_abyss_gate() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav/210020000.nav");
    if !path.exists() {
        eprintln!("{} not built, skipping", path.display());
        return;
    }
    let nav = NavMap::new(NavFile::read(&path).unwrap());
    nav.load_all();
    let gate = [287.86, 2770.78, 143.77];
    let glide = |drop, gap| LeapLimits { glide: Some((drop, gap)), ..Default::default() };
    let (_, leap) = nav.find_leap([300.0, 2763.0, 185.7], gate, &glide(45.0, 16.0)).expect("into the chamber");
    assert!((leap.to[2] - 142.8).abs() < 1.0, "{leap:?}");
    assert!(nav.through_floor([290.25, 2769.9, 142.8], [291.2649, 2770.0017, 0.2]));
    // (nor a hop to the next piece round the gate's frame: only the gate or Return leads out)
    let chamber = [290.02, 2769.15, 142.8];
    assert!(nav.confined(chamber, 100.0));
    assert_eq!(nav.find_way_off(chamber, &glide(200.0, 60.0)).map(|(_, leap)| leap), None);
    assert!(!nav.through_floor([345.0, 2720.25, 264.8], [352.4373, 2660.713, 169.48]));
    assert!(!nav.through_floor([321.9, 2797.35, 270.6], [336.45428, 2855.558, 157.98]));
}
