//! Checks against the real server geodata. Set `AION_GEO` to `game-server/data/geo`; the tests
//! are skipped when it is unset. Run with `--release` (models.mesh is 70 MB).

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use aion_nav::geo::{GeoMap, Models};
use aion_nav::{build, BuildParams, NavFile, NavMap, TileGrid};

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
