//! Path and height queries. Tiles become landmass islands (all of a map's tiles when it is first
//! used, or the ones near a query with [`NavMap::ensure_tiles`]); landmass links islands along their
//! shared boundary edges. A whole map costs ~0.5 s and ~100 MB for a large zone, and long paths
//! often leave the area between their two ends (around ridges, through valleys).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use landmass::{
    Archipelago, ArchipelagoOptions, FromAgentRadius, Island, IslandId, PathStep, PermittedAnimationLinks,
    PointSampleDistance3d, Transform, Vec3, XYZ,
};
use tracing::{debug, info, warn};

use crate::{NavFile, Result, Walls};

/// How far off the mesh a destination may be and still snap onto it (NPCs stand inside
/// bushes, server z is a bit above the ground, …).
const SNAP: PointSampleDistance3d = PointSampleDistance3d {
    horizontal_distance: 3.0,
    distance_above: 8.0,
    distance_below: 8.0,
    vertical_preference_ratio: 2.0,
    animation_link_max_vertical_distance: 0.5,
};

/// For ground heights of points already on a path.
const GROUND: PointSampleDistance3d = PointSampleDistance3d {
    horizontal_distance: 0.5,
    distance_above: 4.0,
    distance_below: 4.0,
    vertical_preference_ratio: 1.0,
    animation_link_max_vertical_distance: 0.5,
};

/// How far up or down [`NavMap::nearest_ground`] looks.
pub const RESETTLE_RANGE: f32 = 30.0;

/// For a position farther off the mesh than [`SNAP`] reaches (a saved z inside or above the
/// ground): the nearest navmesh straight up or down.
const RESETTLE: PointSampleDistance3d = PointSampleDistance3d {
    horizontal_distance: 3.0,
    distance_above: RESETTLE_RANGE,
    distance_below: RESETTLE_RANGE,
    vertical_preference_ratio: 1.0,
    animation_link_max_vertical_distance: 0.5,
};

pub(crate) struct Loaded {
    pub(crate) archipelago: Archipelago<XYZ>,
    /// Tiles already looked at (also those with no mesh).
    tiles: HashSet<(u32, u32)>,
    all: bool,
    /// Each island's `TileMesh::ceilings` (by polygon; empty from version-1 files).
    ceilings: HashMap<IslandId, Arc<Vec<f32>>>,
}

/// Where the server's geodata is (as `aion-nav-build` takes it).
const GEO_DIR: &str = "aion-server/game-server/data/geo";

/// Of a box's polygons, how many [`NavMap::landing_spots`] asks about, the largest first.
const SPOT_TRIES: usize = 4;

/// The navmesh of one map.
pub struct NavMap {
    pub(crate) file: NavFile,
    pub(crate) loaded: RwLock<Loaded>,
    /// Open edges per tile, for jump/drop links (`links`).
    pub(crate) edges: Mutex<HashMap<(u32, u32), Arc<Vec<crate::links::OpenEdge>>>>,
    /// The geodata, and the map's solid geometry from it, read on first use.
    geo: Option<PathBuf>,
    walls: OnceLock<Option<Walls>>,
}

impl NavMap {
    pub fn new(file: NavFile) -> Self {
        let mut options = ArchipelagoOptions::<XYZ>::from_agent_radius(file.params.agent_radius);
        options.point_sample_distance = SNAP;
        Self {
            file,
            loaded: RwLock::new(Loaded { archipelago: Archipelago::new(options), tiles: HashSet::new(), all: false, ceilings: HashMap::new() }),
            edges: Mutex::new(HashMap::new()),
            geo: None,
            walls: OnceLock::new(),
        }
    }

    /// With the server's geodata, so that leaps and flights know what is solid ([`Self::walls`]).
    pub fn with_geo(mut self, geo_dir: Option<PathBuf>) -> Self {
        self.geo = geo_dir;
        self
    }

    /// What is solid on this map; `None` without geodata.
    pub fn walls(&self) -> Option<&Walls> {
        let load = || {
            let started = std::time::Instant::now();
            match Walls::load(self.geo.as_ref()?, self.map_id()) {
                Ok(w) => {
                    let (triangles, placed) = w.size();
                    info!(map_id = self.map_id(), triangles, placed, ms = started.elapsed().as_millis() as u64, "walls loaded");
                    Some(w)
                }
                Err(e) => {
                    warn!(map_id = self.map_id(), "no walls, flights and leaps may go through them: {e}");
                    None
                }
            }
        };
        self.walls.get_or_init(load).as_ref()
    }

    pub fn map_id(&self) -> u32 {
        self.file.map_id
    }

    pub fn loaded_tiles(&self) -> usize {
        self.loaded.read().unwrap().tiles.len()
    }

    /// Places to land on, spread over the whole map: per box of `cell` m (horizontal) by
    /// `cell_z` m (height) that has navmesh in it, the middle of its largest polygon that is `open`.
    pub fn landing_spots(&self, cell: f32, cell_z: f32, open: impl Fn([f32; 3]) -> bool) -> Vec<[f32; 3]> {
        let mut found: HashMap<(i32, i32, i32), Vec<(f32, [f32; 3])>> = HashMap::new();
        for key in self.file.tiles.keys() {
            let Some(Ok(tile)) = self.file.tile(*key) else { continue };
            for poly in &tile.polygons {
                let pts: Vec<[f32; 3]> = poly.iter().filter_map(|&i| tile.vertices.get(i as usize).copied()).collect();
                if pts.len() < 3 {
                    continue;
                }
                let n = pts.len() as f32;
                let c = [pts.iter().map(|p| p[0]).sum::<f32>() / n, pts.iter().map(|p| p[1]).sum::<f32>() / n, pts.iter().map(|p| p[2]).sum::<f32>() / n];
                // shoelace, on the horizontal plane
                let area = (0..pts.len()).map(|i| { let (a, b) = (pts[i], pts[(i + 1) % pts.len()]); a[0] * b[1] - b[0] * a[1] }).sum::<f32>().abs() / 2.0;
                let k = ((c[0] / cell).floor() as i32, (c[1] / cell).floor() as i32, (c[2] / cell_z).floor() as i32);
                if area >= 1.0 {
                    found.entry(k).or_default().push((area, c));
                }
            }
        }
        let mut out: Vec<[f32; 3]> = found
            .into_values()
            .filter_map(|mut spots| {
                spots.sort_by(|a, b| b.0.total_cmp(&a.0));
                spots.into_iter().take(SPOT_TRIES).map(|(_, c)| c).find(|c| open(*c))
            })
            .collect();
        out.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])).then(a[2].total_cmp(&b[2])));
        out
    }

    /// Loads every tile of the map.
    pub fn load_all(&self) {
        let keys: Vec<(u32, u32)> = self.file.tiles.keys().copied().collect();
        self.add_tiles(keys);
        self.loaded.write().unwrap().all = true;
    }

    /// Makes sure the tiles overlapping the horizontal box (plus one tile around it) are islands.
    pub fn ensure_tiles(&self, min: [f32; 2], max: [f32; 2]) {
        if self.loaded.read().unwrap().all {
            return;
        }
        let g = &self.file.grid;
        let margin = g.tile_size;
        let tile = |v: f32, o: f32, n: u32| (((v - o) / g.tile_size).floor().max(0.0) as u32).min(n.saturating_sub(1));
        let (x0, x1) = (tile(min[0] - margin, g.origin[0], g.tiles_x), tile(max[0] + margin, g.origin[0], g.tiles_x));
        let (y0, y1) = (tile(min[1] - margin, g.origin[1], g.tiles_y), tile(max[1] + margin, g.origin[1], g.tiles_y));
        let wanted: Vec<(u32, u32)> = (x0..=x1).flat_map(|x| (y0..=y1).map(move |y| (x, y))).collect();
        if wanted.iter().all(|k| self.loaded.read().unwrap().tiles.contains(k)) {
            return;
        }
        self.add_tiles(wanted);
    }

    fn add_tiles(&self, wanted: Vec<(u32, u32)>) {
        let mut loaded = self.loaded.write().unwrap();
        let mut added = 0;
        for key in wanted {
            if !loaded.tiles.insert(key) {
                continue;
            }
            let Some(tile) = self.file.tile(key) else { continue };
            let (mesh, ceilings) = match tile {
                Ok(t) => (t.to_landmass().validate(), t.ceilings),
                Err(e) => {
                    warn!(map = self.file.map_id, "{e}");
                    continue;
                }
            };
            match mesh {
                Ok(valid) => {
                    let island = Island::new(Transform { translation: Vec3::ZERO, rotation: 0.0 }, Arc::new(valid));
                    let id = loaded.archipelago.add_island(island);
                    loaded.ceilings.insert(id, Arc::new(ceilings));
                    added += 1;
                }
                Err(e) => warn!(map = self.file.map_id, ?key, "invalid tile: {e:?}"),
            }
        }
        if added > 0 {
            // links the new islands to their neighbours
            loaded.archipelago.update(0.0);
            debug!(map = self.file.map_id, added, total = loaded.tiles.len(), "navmesh tiles loaded");
        }
    }

    /// Nearest point on the navmesh, within a few meters.
    pub fn snap(&self, p: [f32; 3]) -> Option<[f32; 3]> {
        self.ensure_tiles([p[0], p[1]], [p[0], p[1]]);
        let loaded = self.loaded.read().unwrap();
        loaded.archipelago.sample_point(Vec3::from(p), &SNAP).ok().map(|s| s.point().to_array())
    }

    /// Nearest navmesh to `p` within [`RESETTLE_RANGE`] up or down (and 3 m sideways), for a
    /// position [`Self::snap`] doesn't reach.
    pub fn nearest_ground(&self, p: [f32; 3]) -> Option<[f32; 3]> {
        self.ensure_tiles([p[0], p[1]], [p[0], p[1]]);
        let loaded = self.loaded.read().unwrap();
        loaded.archipelago.sample_point(Vec3::from(p), &RESETTLE).ok().map(|s| s.point().to_array())
    }

    /// The height of the solid geometry over the navmesh polygon `p` stands on (the builder's
    /// `TileMesh::ceilings`): `INFINITY` for open sky, `None` off the mesh or when the file
    /// doesn't have it.
    pub fn ceiling(&self, p: [f32; 3]) -> Option<f32> {
        self.ensure_tiles([p[0], p[1]], [p[0], p[1]]);
        let loaded = self.loaded.read().unwrap();
        let s = loaded.archipelago.sample_point(Vec3::from(p), &GROUND).ok()?;
        loaded.ceilings.get(&s.island())?.get(s.polygon_index()).copied()
    }

    /// Ground height under (x, y) closest to `near_z`.
    pub fn ground_z(&self, x: f32, y: f32, near_z: f32) -> Option<f32> {
        self.ensure_tiles([x, y], [x, y]);
        let loaded = self.loaded.read().unwrap();
        loaded.archipelago.sample_point(Vec3::new(x, y, near_z), &GROUND).ok().map(|s| s.point().z)
    }

    /// Walkable path from `from` to `to`: the corner points after `from`, ending at `to` snapped
    /// to the mesh. `None` if either end is off the mesh or they are not connected.
    pub fn find_path(&self, from: [f32; 3], to: [f32; 3]) -> Option<Vec<[f32; 3]>> {
        self.ensure_tiles([from[0].min(to[0]), from[1].min(to[1])], [from[0].max(to[0]), from[1].max(to[1])]);
        let loaded = self.loaded.read().unwrap();
        let a = &loaded.archipelago;
        let start = a.sample_point(Vec3::from(from), &SNAP).ok()?;
        let end = a.sample_point(Vec3::from(to), &SNAP).ok()?;
        let steps = a.find_path(&start, &end, &HashMap::new(), PermittedAnimationLinks::All).ok()?;
        let mut corners: Vec<[f32; 3]> = steps
            .into_iter()
            .filter_map(|s| match s {
                PathStep::Waypoint(p) => Some(p.to_array()),
                PathStep::AnimationLink { .. } => None,
            })
            .collect();
        // landmass starts the list with the start point itself: the corners are the ones after
        // `from` (a Mover sent START to our own spot first, TODO 34.24)
        let first_away = corners.iter().position(|c| (c[0] - from[0]).powi(2) + (c[1] - from[1]).powi(2) > 0.09).unwrap_or(corners.len());
        corners.drain(..first_away);
        let end = end.point().to_array();
        if corners.last().is_none_or(|l| dist2(*l, end) > 0.01) {
            corners.push(end);
        }
        Some(corners)
    }
}

fn dist2(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

/// Length of a path starting at `from`.
pub fn path_len(from: [f32; 3], corners: &[[f32; 3]]) -> f32 {
    let mut prev = from;
    let mut len = 0.0;
    for &c in corners {
        len += dist2(prev, c).sqrt();
        prev = c;
    }
    len
}

/// Navmeshes by map id, loaded from `<dir>/<mapId>.nav` on first use and shared by all bots.
pub struct NavRegistry {
    dir: PathBuf,
    /// The server's geodata (`AION_GEO`, else in the submodule), for the maps' walls.
    geo: Option<PathBuf>,
    /// One cell per map, loaded outside the registry's lock (TODO 34.37).
    maps: Mutex<HashMap<u32, Arc<std::sync::OnceLock<Option<Arc<NavMap>>>>>>,
    /// Door boxes by map (`doors.txt`), read on first use.
    doors: std::sync::OnceLock<HashMap<u32, Vec<crate::doors::DoorBox>>>,
    /// Fortress shield meshes by map (`shields.txt`), read on first use.
    shields: std::sync::OnceLock<HashMap<u32, Vec<crate::shields::Shield>>>,
}

impl NavRegistry {
    pub fn new(dir: PathBuf) -> Self {
        let geo = std::env::var_os("AION_GEO").map_or_else(|| PathBuf::from(GEO_DIR), PathBuf::from);
        let geo = Some(geo).filter(|g| g.join("models.mesh").is_file());
        if geo.is_none() {
            warn!("no geodata (AION_GEO): flights and leaps don't see walls");
        }
        Self { dir, geo, maps: Mutex::new(HashMap::new()), doors: std::sync::OnceLock::new(), shields: std::sync::OnceLock::new() }
    }

    /// The boxes of a map's doors (`aion-nav-build`); none when that file is missing.
    pub fn doors(&self, map_id: u32) -> &[crate::doors::DoorBox] {
        let all = self.doors.get_or_init(|| {
            let doors = crate::doors::read_doors(&self.dir);
            if doors.is_empty() {
                warn!(dir = %self.dir.display(), "no doors.txt (aion-nav-build): doors are ignored");
            } else {
                info!(maps = doors.len(), doors = doors.values().map(Vec::len).sum::<usize>(), "door boxes loaded");
            }
            doors
        });
        all.get(&map_id).map_or(&[], Vec::as_slice)
    }

    /// A map's fortress shields (`aion-nav-build`); none when that file is missing.
    pub fn shields(&self, map_id: u32) -> &[crate::shields::Shield] {
        let all = self.shields.get_or_init(|| {
            let shields = crate::shields::read_shields(&self.dir);
            if shields.is_empty() {
                warn!(dir = %self.dir.display(), "no shields.txt (aion-nav-build): fortress shields are unknown");
            } else {
                info!(maps = shields.len(), shields = shields.values().map(Vec::len).sum::<usize>(), "fortress shields loaded");
            }
            shields
        });
        all.get(&map_id).map_or(&[], Vec::as_slice)
    }

    /// The map's navmesh, or `None` if it has no (readable) `.nav` file.
    /// (A map loads under its own cell, not the registry's lock: other bots' maps aren't held up
    /// meanwhile, and a panic while loading poisons nothing, TODO 34.37.)
    pub fn get(&self, map_id: u32) -> Option<Arc<NavMap>> {
        let cell = self.maps.lock().unwrap_or_else(|e| e.into_inner()).entry(map_id).or_default().clone();
        cell.get_or_init(|| match self.load(map_id) {
            Ok(m) => Some(Arc::new(m)),
            Err(e) => {
                warn!(map_id, "no navmesh, moving in straight lines: {e}");
                None
            }
        })
        .clone()
    }

    /// The map's ground from above (`raster`), at most `size` cells wide. A map no bot has loaded is
    /// read for this only and dropped again. Slow (a second or so for the biggest maps).
    pub fn terrain(&self, map_id: u32, size: u32) -> Option<crate::Terrain> {
        let cell = self.maps.lock().unwrap_or_else(|e| e.into_inner()).get(&map_id).cloned();
        match cell.as_ref().and_then(|c| c.get()) {
            Some(Some(map)) => crate::raster::terrain(&map.file, size),
            Some(None) => None,
            None => crate::raster::terrain(&NavFile::read(&NavFile::path(&self.dir, map_id)).ok()?, size),
        }
    }

    fn load(&self, map_id: u32) -> Result<NavMap> {
        let started = std::time::Instant::now();
        let file = NavFile::read(&NavFile::path(&self.dir, map_id))?;
        let tiles = file.tiles.len();
        let map = NavMap::new(file).with_geo(self.geo.clone());
        map.load_all();
        info!(map_id, tiles, ms = started.elapsed().as_millis() as u64, "navmesh loaded");
        Ok(map)
    }
}
