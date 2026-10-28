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
