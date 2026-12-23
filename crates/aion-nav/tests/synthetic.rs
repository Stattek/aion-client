//! Builds a navmesh from made-up geometry: a 120 × 40 m floor at z = 10 (two 60 m tiles) with a
//! wall across most of it inside the first tile.

use std::sync::Arc;

use aion_nav::geo::{intention, Aabb, GeoMap, Instance, Model, ModelMesh};
use aion_nav::query::path_len;
use aion_nav::{build, BuildParams, NavFile, NavMap};

const IDENTITY: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

fn quad(mesh: &mut ModelMesh, p: [[f32; 3]; 4]) {
    let base = mesh.vertices.len() as u32;
    mesh.vertices.extend_from_slice(&p);
    mesh.triangles.push([base, base + 1, base + 2]);
    mesh.triangles.push([base, base + 2, base + 3]);
}

/// Axis-aligned box from `min` to `max`, all six faces.
fn cuboid(mesh: &mut ModelMesh, min: [f32; 3], max: [f32; 3]) {
    let c = |i: usize| {
        [
            if i & 1 == 0 { min[0] } else { max[0] },
            if i & 2 == 0 { min[1] } else { max[1] },
            if i & 4 == 0 { min[2] } else { max[2] },
        ]
    };
    for f in [[0, 1, 3, 2], [4, 5, 7, 6], [0, 1, 5, 4], [2, 3, 7, 6], [0, 2, 6, 4], [1, 3, 7, 5]] {
        quad(mesh, f.map(c));
    }
}

fn model(mesh: ModelMesh) -> Arc<Model> {
    let mut bounds = Aabb::EMPTY;
    mesh.vertices.iter().for_each(|&v| bounds.add(v));
    Arc::new(Model { meshes: vec![mesh], bounds })
}

fn world() -> GeoMap {
    let mut floor = ModelMesh { vertices: vec![], triangles: vec![], material: 0, intentions: intention::PHYSICAL };
    // clockwise seen from above on purpose: winding must not matter
    quad(&mut floor, [[0.0, 0.0, 10.0], [0.0, 40.0, 10.0], [120.0, 40.0, 10.0], [120.0, 0.0, 10.0]]);
    let mut wall = ModelMesh { vertices: vec![], triangles: vec![], material: 0, intentions: intention::PHYSICAL };
    cuboid(&mut wall, [29.5, 0.0, 9.0], [30.5, 30.0, 15.0]);
    let instances = vec![
        Instance::new(model(floor), IDENTITY, [1.0; 3], [0.0; 3]),
        Instance::new(model(wall), IDENTITY, [1.0; 3], [0.0; 3]),
    ];
    GeoMap::from_parts(1, instances, None)
}

fn nav() -> NavMap {
    let params = BuildParams::default();
    let map = world();
    let (grid, tiles) = build::build_map(&map, &params).unwrap();
    assert_eq!((grid.tiles_x, grid.tiles_y), (2, 1));
    assert_eq!(tiles.len(), 2, "both tiles have walkable ground");
    NavMap::new(NavFile::new(1, params, grid, &tiles))
}

#[test]
fn path_goes_around_the_wall_and_across_tiles() {
    let nav = nav();
    let from = [10.0, 10.0, 10.0];
    let to = [100.0, 10.0, 10.0];
    let path = nav.find_path(from, to).expect("connected across the tile edge");
    let len = path_len(from, &path);
    assert!(path.iter().any(|p| p[1] > 30.0), "detours past the wall end: {path:?}");
    assert!(len > 95.0, "longer than the straight line: {len}");
    let end = path.last().unwrap();
    assert!((end[0] - 100.0).abs() < 0.5 && (end[1] - 10.0).abs() < 0.5, "{end:?}");
    for p in &path {
        assert!((p[2] - 10.0).abs() < 0.5, "on the floor: {p:?}");
    }
}

#[test]
fn heights_and_snapping() {
    let nav = nav();
    let z = nav.ground_z(80.0, 20.0, 11.0).expect("floor under the point");
    assert!((z - 10.0).abs() < 0.3, "{z}");
    // inside the wall: no ground within half a meter, snapping moves out of it
    let snapped = nav.snap([30.0, 10.0, 10.0]).expect("snaps next to the wall");
    assert!((snapped[0] - 30.0).abs() > 0.5, "{snapped:?}");
}

#[test]
fn file_round_trip() {
    let params = BuildParams::default();
    let (grid, tiles) = build::build_map(&world(), &params).unwrap();
    let file = NavFile::new(1, params, grid, &tiles);
    let dir = std::env::temp_dir().join(format!("aion-nav-test-{}", std::process::id()));
    let path = file.write(&dir).unwrap();
    let back = NavFile::read(&path).unwrap();
    assert_eq!(back.tile((0, 0)).unwrap().unwrap(), tiles.iter().find(|(k, _)| *k == (0, 0)).unwrap().1);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The world's floor (z 10) with a second one 90 m above it up to `x1`, a post standing on that
/// at (20, 20).
fn two_floors(x1: f32) -> aion_nav::Tiles {
    let mut solid = ModelMesh { vertices: vec![], triangles: vec![], material: 0, intentions: intention::PHYSICAL };
    quad(&mut solid, [[0.0, 0.0, 10.0], [120.0, 0.0, 10.0], [120.0, 40.0, 10.0], [0.0, 40.0, 10.0]]);
    quad(&mut solid, [[0.0, 0.0, 100.0], [x1, 0.0, 100.0], [x1, 40.0, 100.0], [0.0, 40.0, 100.0]]);
    cuboid(&mut solid, [19.5, 19.5, 99.5], [20.5, 20.5, 105.0]);
    let map = GeoMap::from_parts(1, vec![Instance::new(model(solid), IDENTITY, [1.0; 3], [0.0; 3])], None);
    build::build_map(&map, &BuildParams::default()).unwrap().1
}

fn nav_of(tiles: &aion_nav::Tiles) -> NavMap {
    let grid = aion_nav::TileGrid { origin: [0.0; 2], tile_size: BuildParams::default().tile_size(), tiles_x: 2, tiles_y: 1 };
    NavMap::new(NavFile::new(1, BuildParams::default(), grid, tiles))
}

/// The navmesh of the upper floor has a hole round the post; the floor doesn't (the Abyss gate's
/// chamber under Eltnen's town, 2026-12-23). Off the floor's rim the same fall is fine.
#[test]
fn no_deep_fall_through_the_floor_round_a_post() {
    let mut tiles = two_floors(40.0);
    // as in files built before high ceilings were stored
    tiles.iter_mut().for_each(|(_, t)| t.ceilings.iter_mut().for_each(|c| *c = f32::INFINITY));
    let nav = nav_of(&tiles);
    assert!(nav.ground_z(20.0, 20.0, 100.0).is_none(), "a hole in the navmesh round the post");
    assert!(nav.through_floor([18.8, 20.0, 100.0], [20.0, 20.0, 10.0]));
    assert!(!nav.through_floor([39.3, 20.0, 100.0], [41.0, 20.0, 10.0]), "straight down off the rim");
    assert!(!nav.through_floor([39.3, 20.0, 100.0], [56.0, 20.0, 10.0]), "a glide off the rim");
}

/// A ceiling more than 51 m up is stored when it covers a whole polygon, not when only a part.
#[test]
fn high_ceilings_are_stored() {
    let nav = nav_of(&two_floors(120.0));
    let c = nav.ceiling([20.0, 20.0, 10.0]).unwrap();
    assert!((99.0..101.0).contains(&c), "{c}");
    let nav = nav_of(&two_floors(40.0));
    assert_eq!(nav.ceiling([100.0, 20.0, 10.0]), Some(f32::INFINITY));
    assert!(!nav.through_floor([39.3, 20.0, 100.0], [41.0, 20.0, 10.0]), "open ground partly under the floor");
}

/// Two platforms 10 m square, 1 m apart, the second at height `z`, with nothing else around.
fn platforms(z: f32) -> NavMap {
    let mut solid = ModelMesh { vertices: vec![], triangles: vec![], material: 0, intentions: intention::PHYSICAL };
    quad(&mut solid, [[10.0, 10.0, 10.0], [20.0, 10.0, 10.0], [20.0, 20.0, 10.0], [10.0, 20.0, 10.0]]);
    quad(&mut solid, [[21.0, 10.0, z], [31.0, 10.0, z], [31.0, 20.0, z], [21.0, 20.0, z]]);
    let map = GeoMap::from_parts(1, vec![Instance::new(model(solid), IDENTITY, [1.0; 3], [0.0; 3])], None);
    let params = BuildParams::default();
    let (grid, tiles) = build::build_map(&map, &params).unwrap();
    NavMap::new(NavFile::new(1, params, grid, &tiles))
}

/// Off a ledge onto another that leads nowhere: only downwards, not to and fro on one height.
#[test]
fn no_hopping_between_ledges_of_one_height() {
    let limits = aion_nav::LeapLimits::default();
    let from = [15.0, 15.0, 10.0];
    let level = platforms(10.0);
    assert!(level.confined(from, 100.0));
    assert!(level.find_path(from, [26.0, 15.0, 10.0]).is_none(), "two pieces");
    assert!(level.find_way_off(from, &limits).is_none());
    let (_, leap) = platforms(7.0).find_way_off(from, &limits).expect("down to the lower one");
    assert!((leap.to[2] - 7.0).abs() < 0.5, "{leap:?}");
}

/// Props placed far outside the world don't stretch the tile grid (Inggison, 2026-12-23).
#[test]
fn far_props_leave_the_grid_alone() {
    let mut map = world();
    let mut prop = ModelMesh { vertices: vec![], triangles: vec![], material: 0, intentions: intention::PHYSICAL };
    quad(&mut prop, [[0.0, 0.0, 10.0], [50.0, 0.0, 10.0], [50.0, 50.0, 10.0], [0.0, 50.0, 10.0]]);
    let prop = model(prop);
    for t in [[-21_400.0, 23_700.0, 0.0], [19_400.0, -24_400.0, 0.0]] {
        map.instances.push(Instance::new(prop.clone(), IDENTITY, [1.0; 3], t));
    }
    let map = GeoMap::from_parts(1, map.instances, None);
    let (grid, tiles) = build::build_map(&map, &BuildParams::default()).unwrap();
    assert!(grid.tiles_x <= 71 && grid.tiles_y <= 71, "{grid:?}");
    assert_eq!(tiles.len(), 2, "only the world's own");
    // nothing but far props: no map
    let far = GeoMap::from_parts(1, vec![Instance::new(prop, IDENTITY, [1.0; 3], [-21_400.0, 100.0, 0.0])], None);
    assert!(build::build_map(&far, &BuildParams::default()).is_err());
}
