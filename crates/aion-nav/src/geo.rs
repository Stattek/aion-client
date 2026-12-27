//! Loads the server's geodata (`game-server/data/geo`) the way `GeoWorldLoader` does: model
//! meshes from `models.mesh`, placed instances from `<mapId>.geo` and the terrain heightmap from
//! `<mapIds>.png`. All binary data is big-endian (Java `MappedByteBuffer` default).
//!
//! Coordinates are Aion's: x/y horizontal, z up.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::{NavError, Result};

/// `CollisionIntention` bits on each mesh.
pub mod intention {
    pub const PHYSICAL: u8 = 1 << 0;
    pub const MATERIAL: u8 = 1 << 1;
    pub const SKILL: u8 = 1 << 2;
    /// Invisible walk/no-walk walls (`collision_wall/walk_obstacle*.cgf`).
    pub const WALK: u8 = 1 << 3;
    pub const DOOR: u8 = 1 << 4;
    pub const EVENT: u8 = 1 << 5;
    pub const MOVEABLE: u8 = 1 << 6;
    pub const PHYSICAL_SEE_THROUGH: u8 = 1 << 7;
    /// What blocks a walking player (`DEFAULT_COLLISIONS`).
    pub const SOLID: u8 = PHYSICAL | DOOR | PHYSICAL_SEE_THROUGH;
}

/// Terrain grid step in meters (`Terrain.HEIGHTMAP_UNIT_SIZE`).
pub const TERRAIN_STEP: f32 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl Aabb {
    pub const EMPTY: Aabb = Aabb { min: [f32::INFINITY; 3], max: [f32::NEG_INFINITY; 3] };

    pub fn add(&mut self, p: [f32; 3]) {
        for (i, v) in p.into_iter().enumerate() {
            self.min[i] = self.min[i].min(v);
            self.max[i] = self.max[i].max(v);
        }
    }

    pub fn union(&mut self, o: &Aabb) {
        self.add(o.min);
        self.add(o.max);
    }

    pub fn is_empty(&self) -> bool {
        self.min[0] > self.max[0]
    }

    /// Overlap on the horizontal plane.
    pub fn overlaps_xy(&self, min: [f32; 2], max: [f32; 2]) -> bool {
        self.min[0] <= max[0] && self.max[0] >= min[0] && self.min[1] <= max[1] && self.max[1] >= min[1]
    }
}

/// Big-endian cursor over a geodata file.
struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
    path: &'a Path,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8], path: &'a Path) -> Self {
        Self { data, pos: 0, path }
    }

    fn has_remaining(&self) -> bool {
        self.pos < self.data.len()
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.data.len()).ok_or_else(|| NavError::Format {
            path: self.path.to_path_buf(),
            message: format!("truncated at byte {}", self.pos),
        })?;
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn f32(&mut self) -> Result<f32> {
        let b = self.take(4)?;
        Ok(f32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn name(&mut self) -> Result<Cow<'a, str>> {
        let len = self.u16()? as usize;
        Ok(String::from_utf8_lossy(self.take(len)?))
    }

    fn vec3(&mut self) -> Result<[f32; 3]> {
        Ok([self.f32()?, self.f32()?, self.f32()?])
    }

    /// Where something is placed and how it is turned.
    fn place(&mut self) -> Result<([f32; 3], [[f32; 3]; 3])> {
        Ok((self.vec3()?, [self.vec3()?, self.vec3()?, self.vec3()?]))
    }

    /// The end of a placement: its id and town level.
    fn placement(&mut self, name: Cow<'a, str>, t: [f32; 3], r: [[f32; 3]; 3], scale: [f32; 3], kind: u8) -> Result<Placement<'a>> {
        if kind > 7 {
            return Err(NavError::Format { path: self.path.to_path_buf(), message: format!("despawnable type {kind} of {name}") });
        }
        Ok(Placement { name, t, r, scale, kind, id: self.u16()?, town_level: self.u8()? })
    }
}

#[derive(Debug, Clone)]
pub struct ModelMesh {
    pub vertices: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
    pub material: u8,
    pub intentions: u8,
}

#[derive(Debug, Clone)]
pub struct Model {
    pub meshes: Vec<ModelMesh>,
    /// Bounds in model space.
    pub bounds: Aabb,
}

/// All models from `models.mesh`, by their `.cgf` path.
#[derive(Debug, Default)]
pub struct Models {
    pub by_name: HashMap<String, Arc<Model>>,
}

impl Models {
    pub fn load(geo_dir: &Path) -> Result<Self> {
        let path = geo_dir.join("models.mesh");
        let data = read(&path)?;
        Self::parse(&data, &path)
    }

    /// Only the models with one of these names.
    pub fn load_for(geo_dir: &Path, names: &HashSet<String>) -> Result<Self> {
        let path = geo_dir.join("models.mesh");
        let data = read(&path)?;
        Self::parse_some(&data, &path, |n| names.contains(n))
    }

    pub fn parse(data: &[u8], path: &Path) -> Result<Self> {
        Self::parse_some(data, path, |_| true)
    }

    fn parse_some(data: &[u8], path: &Path, wanted: impl Fn(&str) -> bool) -> Result<Self> {
        let mut by_name = HashMap::new();
        let mut c = Cursor::new(data, path);
        while c.has_remaining() {
            let name = c.name()?;
            let count = c.u8()?;
            if !name.split('|').any(&wanted) {
                for _ in 0..count {
                    let vertices = c.u16()? as usize;
                    c.take(vertices * 12)?;
                    let faces = c.u16()? as usize;
                    let index_size = c.u8()? as usize;
                    // (the indices, then the material and the intentions)
                    c.take(faces * 3 * index_size + 2)?;
                }
                continue;
            }
            let mut meshes = Vec::with_capacity(count as usize);
            let mut bounds = Aabb::EMPTY;
            for _ in 0..count {
                let n_vertices = c.u16()? as usize;
                let mut vertices = Vec::with_capacity(n_vertices);
                for _ in 0..n_vertices {
                    let v = [c.f32()?, c.f32()?, c.f32()?];
                    bounds.add(v);
                    vertices.push(v);
                }
                let n_faces = c.u16()? as usize;
                let index_size = c.u8()?;
                let mut triangles = Vec::with_capacity(n_faces);
                for _ in 0..n_faces {
                    let mut t = [0u32; 3];
                    for i in &mut t {
                        *i = match index_size {
                            1 => c.u8()? as u32,
                            2 => c.u16()? as u32,
                            n => {
                                return Err(NavError::Format {
                                    path: path.to_path_buf(),
                                    message: format!("index size {n} in {name}"),
                                })
                            }
                        };
                    }
                    if t.iter().all(|&i| (i as usize) < n_vertices) {
                        triangles.push(t);
                    }
                }
                let material = c.u8()?;
                let intentions = c.u8()?;
                meshes.push(ModelMesh { vertices, triangles, material, intentions });
            }
            let model = Arc::new(Model { meshes, bounds });
            // "a.cgf|b.cgf" names one model under several paths
            for n in name.split('|').filter(|n| wanted(n)) {
                by_name.insert(n.to_string(), model.clone());
            }
        }
        Ok(Self { by_name })
    }
}

/// One placed model: world = `m · v + t` (`m` = rotation with the scale folded into its columns).
#[derive(Debug, Clone)]
pub struct Instance {
    pub model: Arc<Model>,
    pub m: [[f32; 3]; 3],
    pub t: [f32; 3],
    pub bounds: Aabb,
}

impl Instance {
    pub fn new(model: Arc<Model>, rotation: [[f32; 3]; 3], scale: [f32; 3], t: [f32; 3]) -> Self {
        let mut m = rotation;
        for row in &mut m {
            for (j, v) in row.iter_mut().enumerate() {
                *v *= scale[j];
            }
        }
        let mut inst = Self { model, m, t, bounds: Aabb::EMPTY };
        let b = inst.model.bounds;
        if !b.is_empty() {
            for i in 0..8 {
                let corner = [
                    if i & 1 == 0 { b.min[0] } else { b.max[0] },
                    if i & 2 == 0 { b.min[1] } else { b.max[1] },
                    if i & 4 == 0 { b.min[2] } else { b.max[2] },
                ];
                let w = inst.apply(corner);
                inst.bounds.add(w);
            }
        }
        inst
    }

    pub fn apply(&self, v: [f32; 3]) -> [f32; 3] {
        let m = &self.m;
        [
            m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2] + self.t[0],
            m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2] + self.t[1],
            m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2] + self.t[2],
        ]
    }

    /// The vertices of all its meshes in the world.
    pub fn points(&self) -> Vec<[f32; 3]> {
        self.model.meshes.iter().flat_map(|m| &m.vertices).map(|&v| self.apply(v)).collect()
    }
}

/// Bit 0 of a height marks its cell (the one towards +x/+y) as a hole; the height is the rest
/// (`TerrainHeightmap.CUTOUT_BIT`, server geodata since 2026-12-22).
const CUTOUT_BIT: u16 = 1;
/// In older geodata a point of this height is a hole itself: no triangle uses it. (No real height is: 2048 m.)
const HOLE: u16 = 0xFFFF;

/// Terrain heightmap (`TerrainHeightmap`): a grid of points 2 m apart, x index = image row.
#[derive(Debug, Clone)]
pub struct Terrain {
    pub x_size: usize,
    pub y_size: usize,
    pub heights: Vec<u16>,
}

impl Terrain {
    /// z of grid point (xi, yi), `None` outside the grid and in a `HOLE`. Points on the perimeter are always 0,
    /// as the client renders them.
    pub fn z(&self, xi: i64, yi: i64) -> Option<f32> {
        let (xs, ys) = (self.x_size as i64, self.y_size as i64);
        if xi < 0 || yi < 0 || xi > xs || yi > ys {
            return None;
        }
        if xi == 0 || yi == 0 || xi == xs || yi == ys {
            return Some(0.0);
        }
        let h = *self.heights.get((yi + xi * ys) as usize).filter(|h| **h != HOLE)?;
        Some((h & !CUTOUT_BIT) as f32 * 2048.0 / 65536.0)
    }

    /// Whether the cell between grid points (xi, yi) and (xi + 1, yi + 1) is a hole or outside.
    pub fn is_cutout(&self, xi: i64, yi: i64) -> bool {
        let (xs, ys) = (self.x_size as i64, self.y_size as i64);
        if xi < 0 || yi < 0 || xi >= xs || yi >= ys {
            return true;
        }
        // the perimeter's own samples are ignored, flag included
        xi > 0 && yi > 0 && self.heights.get((yi + xi * ys) as usize).is_none_or(|h| h & CUTOUT_BIT != 0)
    }

    pub fn extent(&self) -> [f32; 2] {
        [self.x_size as f32 * TERRAIN_STEP, self.y_size as f32 * TERRAIN_STEP]
    }

    /// Triangles of the cells overlapping the box, as in `Terrain.collideNearXY`: (p1, p2, p3) and
    /// (p2, p3, p4) with p1 = (x, y), p2 = (x, y+1), p3 = (x+1, y), p4 = (x+1, y+1).
    pub fn triangles_in(&self, min: [f32; 2], max: [f32; 2], out: &mut TriSoup) {
        let x0 = ((min[0] / TERRAIN_STEP).floor() as i64).max(0);
        let y0 = ((min[1] / TERRAIN_STEP).floor() as i64).max(0);
        let x1 = ((max[0] / TERRAIN_STEP).ceil() as i64).min(self.x_size as i64);
        let y1 = ((max[1] / TERRAIN_STEP).ceil() as i64).min(self.y_size as i64);
        let p = |xi: i64, yi: i64| self.z(xi, yi).map(|z| [xi as f32 * TERRAIN_STEP, yi as f32 * TERRAIN_STEP, z]);
        for xi in x0..x1 {
            for yi in y0..y1 {
                if self.is_cutout(xi, yi) {
                    continue;
                }
                let (Some(p2), Some(p3)) = (p(xi, yi + 1), p(xi + 1, yi)) else { continue };
                if let Some(p1) = p(xi, yi) {
                    out.push([p1, p2, p3], false);
                }
                if let Some(p4) = p(xi + 1, yi + 1) {
                    out.push([p2, p3, p4], false);
                }
            }
        }
    }
}

/// Triangles in world space, each flagged as a blocker (rasterized but never walkable).
#[derive(Debug, Default, Clone)]
pub struct TriSoup {
    pub vertices: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
    pub blocker: Vec<bool>,
}

impl TriSoup {
    pub fn push(&mut self, tri: [[f32; 3]; 3], blocker: bool) {
        let base = self.vertices.len() as u32;
        self.vertices.extend_from_slice(&tri);
        self.triangles.push([base, base + 1, base + 2]);
        self.blocker.push(blocker);
    }

    pub fn is_empty(&self) -> bool {
        self.triangles.is_empty()
    }
}

/// Flag on a placement's type byte: its scale is 1 and not stored.
const UNIT_SCALE: u8 = 0x80;

/// Where players can be, with a margin (m): the server clamps x and y to 0..world size
/// (`WorldMap2DInstance`), and the largest map is 4096 m. Misplaced props lie far outside
/// (Inggison, 2026-12-23: from -21420 to 19500), and a tile grid spanning them has 548 000 tiles
/// for a map of 2 700.
pub(crate) const WORLD_XY: (f32, f32) = (-60.0, 4096.0 + 60.0);

/// Index cell size for instance lookups.
const GRID: f32 = 64.0;

/// One map's static collision geometry.
#[derive(Debug, Default)]
pub struct GeoMap {
    pub map_id: u32,
    pub instances: Vec<Instance>,
    pub terrain: Option<Terrain>,
    grid: HashMap<(i32, i32), Vec<u32>>,
    /// Instances skipped because they can despawn (doors, town objects, event objects, …).
    pub despawnable: usize,
    pub missing_models: usize,
    /// The door meshes among them (`DespawnableType` 6 and 7: a door's closed and open state).
    pub doors: Vec<crate::doors::GeoDoor>,
    /// And the ones that stand while an NPC with this static id does (type 2, `PlaceableNode`): fortress
    /// gates, artifacts.
    pub placeables: Vec<(u32, Instance)>,
    /// Fortress shields: the meshes with material 11, whatever else their instance is.
    pub shields: Vec<crate::shields::Shield>,
}

impl GeoMap {
    pub fn load(geo_dir: &Path, map_id: u32, models: &Models) -> Result<Self> {
        let mut map = GeoMap { map_id, ..Default::default() };
        let geo = geo_dir.join(format!("{map_id}.geo"));
        if geo.is_file() {
            let data = read(&geo)?;
            map.parse_instances(&data, &geo, models)?;
        }
        map.terrain = load_terrain(geo_dir, map_id)?;
        if map.instances.is_empty() && map.terrain.is_none() {
            return Err(NavError::NoGeo(map_id));
        }
        map.index();
        Ok(map)
    }

    /// The map's mesh instances and doors only (no terrain, no index).
    pub fn load_instances(geo_dir: &Path, map_id: u32, models: &Models) -> Result<Self> {
        let mut map = GeoMap { map_id, ..Default::default() };
        let geo = geo_dir.join(format!("{map_id}.geo"));
        let data = read(&geo)?;
        map.parse_instances(&data, &geo, models)?;
        Ok(map)
    }

    /// A map from given parts (tests and tools).
    pub fn from_parts(map_id: u32, instances: Vec<Instance>, terrain: Option<Terrain>) -> Self {
        let mut map = GeoMap { map_id, instances, terrain, ..Default::default() };
        map.index();
        map
    }

    fn parse_instances(&mut self, data: &[u8], path: &Path, models: &Models) -> Result<()> {
        for Placement { name, t, r, scale, kind, id, .. } in placements(data, path)? {
            let model = models.by_name.get(name.as_ref());
            let is_shield = model.is_some_and(|m| m.meshes.iter().any(|m| m.material == crate::shields::SHIELD_MATERIAL))
                && !crate::shields::ignored(self.map_id, &name);
            let inst = model.map(|m| Instance::new(m.clone(), r, scale, t));
            if let (true, Some(inst)) = (is_shield, &inst) {
                let mut triangles = Vec::new();
                for m in inst.model.meshes.iter().filter(|m| m.material == crate::shields::SHIELD_MATERIAL) {
                    triangles.extend(m.triangles.iter().map(|t| t.map(|i| inst.apply(m.vertices[i as usize]))));
                }
                if !triangles.is_empty() {
                    self.shields.push(crate::shields::Shield::new(triangles));
                }
            }
            if kind > 0 {
                self.despawnable += 1;
                match (kind, inst) {
                    (6 | 7, Some(inst)) => self.doors.push(crate::doors::GeoDoor { id: id as u32, open_state: kind == 7, points: inst.points() }),
                    (2, Some(inst)) => self.placeables.push((id as u32, inst)),
                    _ => {}
                }
                continue;
            }
            match inst {
                Some(inst) => self.instances.push(inst),
                None => self.missing_models += 1,
            }
        }
        Ok(())
    }

    fn index(&mut self) {
        self.grid.clear();
        for (i, inst) in self.instances.iter().enumerate() {
            if inst.bounds.is_empty() {
                continue;
            }
            let (x0, y0) = grid_cell(inst.bounds.min[0], inst.bounds.min[1]);
            let (x1, y1) = grid_cell(inst.bounds.max[0], inst.bounds.max[1]);
            // (one cell more than tiles ask for; a broken placement would fill the memory)
            let (lo, hi) = (grid_cell(WORLD_XY.0, 0.0).0 - 1, grid_cell(WORLD_XY.1, 0.0).0 + 1);
            for gx in x0.max(lo)..=x1.min(hi) {
                for gy in y0.max(lo)..=y1.min(hi) {
                    self.grid.entry((gx, gy)).or_default().push(i as u32);
                }
            }
        }
    }

    /// Horizontal extent of everything on the map.
    pub fn bounds(&self) -> Aabb {
        let mut b = Aabb::EMPTY;
        for inst in &self.instances {
            if !inst.bounds.is_empty() {
                b.union(&inst.bounds);
            }
        }
        if let Some(t) = &self.terrain {
            let [x, y] = t.extent();
            b.add([0.0, 0.0, 0.0]);
            b.add([x, y, 2048.0]);
        }
        b
    }

    /// Collision triangles overlapping the horizontal box: terrain, solid meshes, and
    /// walk-obstacle meshes (as blockers). Material and skill-only meshes are left out.
    pub fn triangles_in(&self, min: [f32; 2], max: [f32; 2]) -> TriSoup {
        let mut out = TriSoup::default();
        if let Some(t) = &self.terrain {
            t.triangles_in(min, max, &mut out);
        }
        let (x0, y0) = grid_cell(min[0], min[1]);
        let (x1, y1) = grid_cell(max[0], max[1]);
        let mut ids = Vec::new();
        for gx in x0..=x1 {
            for gy in y0..=y1 {
                if let Some(v) = self.grid.get(&(gx, gy)) {
                    ids.extend_from_slice(v);
                }
            }
        }
        ids.sort_unstable();
        ids.dedup();
        let mut world = Vec::new();
        for id in ids {
            let inst = &self.instances[id as usize];
            if !inst.bounds.overlaps_xy(min, max) {
                continue;
            }
            for mesh in &inst.model.meshes {
                let blocker = if mesh.intentions & intention::SOLID != 0 {
                    false
                } else if mesh.intentions & intention::WALK != 0 {
                    true
                } else {
                    continue;
                };
                world.clear();
                world.extend(mesh.vertices.iter().map(|&v| inst.apply(v)));
                for t in &mesh.triangles {
                    let tri = [world[t[0] as usize], world[t[1] as usize], world[t[2] as usize]];
                    let mut b = Aabb::EMPTY;
                    tri.iter().for_each(|&p| b.add(p));
                    if b.overlaps_xy(min, max) {
                        out.push(tri, blocker);
                    }
                }
            }
        }
        out
    }
}

/// The names of the models placed on a map (none without a `.geo` file).
pub fn model_names(geo_dir: &Path, map_id: u32) -> Result<HashSet<String>> {
    let path = geo_dir.join(format!("{map_id}.geo"));
    if !path.is_file() {
        return Ok(HashSet::new());
    }
    placed_names(&read(&path)?, &path)
}

fn placed_names(data: &[u8], path: &Path) -> Result<HashSet<String>> {
    Ok(placements(data, path)?.into_iter().map(|p| p.name.into_owned()).collect())
}

/// One model placed on a map, as a `.geo` file has it.
#[derive(Debug, Clone, PartialEq)]
pub struct Placement<'a> {
    pub name: Cow<'a, str>,
    pub t: [f32; 3],
    pub r: [[f32; 3]; 3],
    pub scale: [f32; 3],
    /// `DespawnableType`: 0 for what always stands.
    pub kind: u8,
    pub id: u16,
    pub town_level: u8,
}

/// What a `.geo` file places. Servers have one of two layouts, which nothing in the file names: grouped by
/// model (since 2026-12), or before that a record for each. Read as the wrong one a file doesn't come out
/// even (checked with the 151 files of each).
pub fn placements<'a>(data: &'a [u8], path: &'a Path) -> Result<Vec<Placement<'a>>> {
    grouped(data, path).or_else(|e| one_by_one(data, path).map_err(|_| e))
}

/// By model: its name, how many, then each one, its scale only when it isn't 1.
fn grouped<'a>(data: &'a [u8], path: &'a Path) -> Result<Vec<Placement<'a>>> {
    let mut out = Vec::new();
    let mut c = Cursor::new(data, path);
    while c.has_remaining() {
        let name = c.name()?;
        for _ in 0..c.u16()? {
            let (t, r) = c.place()?;
            let kind_and_flags = c.u8()?;
            let scale = if kind_and_flags & UNIT_SCALE != 0 { [1.0; 3] } else { c.vec3()? };
            out.push(c.placement(name.clone(), t, r, scale, kind_and_flags & !UNIT_SCALE)?);
        }
    }
    Ok(out)
}

/// The older layout: the name with every one, and always a scale, before the type.
fn one_by_one<'a>(data: &'a [u8], path: &'a Path) -> Result<Vec<Placement<'a>>> {
    let mut out = Vec::new();
    let mut c = Cursor::new(data, path);
    while c.has_remaining() {
        let name = c.name()?;
        let (t, r) = c.place()?;
        let scale = c.vec3()?;
        let kind = c.u8()?;
        out.push(c.placement(name, t, r, scale, kind)?);
    }
    Ok(out)
}

fn grid_cell(x: f32, y: f32) -> (i32, i32) {
    ((x / GRID).floor() as i32, (y / GRID).floor() as i32)
}

fn read(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|source| NavError::Io { path: path.to_path_buf(), source })
}

/// Map ids that have geodata in the directory (`<id>.geo` or a heightmap naming them).
pub fn map_ids(geo_dir: &Path) -> Result<Vec<u32>> {
    let mut ids = Vec::new();
    let entries = std::fs::read_dir(geo_dir).map_err(|source| NavError::Io { path: geo_dir.to_path_buf(), source })?;
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let stem = match name.strip_suffix(".geo").or_else(|| name.strip_suffix(".png")) {
            Some(s) => s,
            None => continue,
        };
        if stem.ends_with("_materials") {
            continue;
        }
        ids.extend(stem.split(',').filter_map(|s| s.parse::<u32>().ok()));
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

/// The 16-bit heightmap whose comma-separated name lists the map (8-bit material maps are skipped).
fn load_terrain(geo_dir: &Path, map_id: u32) -> Result<Option<Terrain>> {
    let id = map_id.to_string();
    let entries = std::fs::read_dir(geo_dir).map_err(|source| NavError::Io { path: geo_dir.to_path_buf(), source })?;
    let mut candidates: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")))
        .filter(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            name.split(',').any(|part| part.starts_with(&id))
        })
        .collect();
    candidates.sort();
    for path in candidates {
        if let Some(t) = read_heightmap(&path)? {
            return Ok(Some(t));
        }
    }
    Ok(None)
}

fn read_heightmap(path: &Path) -> Result<Option<Terrain>> {
    let fmt = |message: String| NavError::Format { path: path.to_path_buf(), message };
    let file = std::fs::File::open(path).map_err(|source| NavError::Io { path: path.to_path_buf(), source })?;
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(png::Transformations::IDENTITY);
    let mut reader = decoder.read_info().map_err(|e| fmt(e.to_string()))?;
    let info = reader.info();
    if info.bit_depth != png::BitDepth::Sixteen || info.color_type != png::ColorType::Grayscale {
        return Ok(None); // terrain materials
    }
    let (width, height) = (info.width as usize, info.height as usize);
    let mut buf = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut buf).map_err(|e| fmt(e.to_string()))?;
    let heights: Vec<u16> = buf[..frame.buffer_size()].chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]])).collect();
    if heights.len() != width * height {
        return Err(fmt(format!("{} samples for {width}x{height}", heights.len())));
    }
    Ok(Some(Terrain { x_size: width, y_size: height, heights }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_big_endian_models_and_aliases() {
        let mut d = Vec::new();
        let name = b"a.cgf|b.cgf";
        d.extend((name.len() as u16).to_be_bytes());
        d.extend(name);
        d.push(1); // one mesh
        d.extend(3u16.to_be_bytes());
        for v in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            d.extend(v.to_be_bytes());
        }
        d.extend(1u16.to_be_bytes());
        d.push(1);
        d.extend([0, 1, 2]);
        d.push(0); // material
        d.push(intention::PHYSICAL);
        let models = Models::parse(&d, Path::new("test")).unwrap();
        let a = &models.by_name["a.cgf"];
        assert!(Arc::ptr_eq(a, &models.by_name["b.cgf"]));
        assert_eq!(a.meshes[0].vertices[1], [1.0, 0.0, 0.0]);
        assert_eq!(a.meshes[0].triangles, vec![[0, 1, 2]]);
        assert_eq!(a.meshes[0].intentions, intention::PHYSICAL);
        // only some of them
        let some = |n: &str| Models::parse_some(&d, Path::new("test"), |m| m == n).unwrap().by_name.into_keys().collect::<Vec<_>>();
        assert_eq!(some("b.cgf"), ["b.cgf"]);
        assert!(some("c.cgf").is_empty());
    }

    #[test]
    fn instance_transform_scales_columns_then_rotates() {
        let model = Arc::new(Model {
            meshes: vec![],
            bounds: Aabb { min: [0.0; 3], max: [1.0; 3] },
        });
        // 90° around z: x -> y
        let r = [[0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]];
        let inst = Instance::new(model, r, [2.0, 3.0, 4.0], [10.0, 20.0, 30.0]);
        assert_eq!(inst.apply([1.0, 0.0, 0.0]), [10.0, 22.0, 30.0]);
        assert_eq!(inst.apply([0.0, 1.0, 1.0]), [7.0, 20.0, 34.0]);
        assert_eq!(inst.bounds.min, [7.0, 20.0, 30.0]);
        assert_eq!(inst.bounds.max, [10.0, 22.0, 34.0]);
    }

    #[test]
    fn parses_placements_grouped_by_model() {
        let mesh = ModelMesh { vertices: vec![[0.0; 3], [1.0; 3]], triangles: vec![], material: 0, intentions: intention::DOOR };
        let model = Arc::new(Model { meshes: vec![mesh], bounds: Aabb { min: [0.0; 3], max: [1.0; 3] } });
        let models = Models { by_name: HashMap::from([("a.cgf".to_string(), model)]) };
        let mut d = Vec::new();
        let floats = |d: &mut Vec<u8>, v: &[f32]| v.iter().for_each(|f| d.extend(f.to_be_bytes()));
        let turn = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        d.extend(5u16.to_be_bytes());
        d.extend(b"a.cgf");
        d.extend(2u16.to_be_bytes());
        // a fixed one with scale 1 (not stored), then an open door scaled by 2
        floats(&mut d, &[10.0, 20.0, 30.0]);
        floats(&mut d, &turn);
        d.extend([UNIT_SCALE, 0, 0, 0]);
        floats(&mut d, &[1.0, 2.0, 3.0]);
        floats(&mut d, &turn);
        d.push(7);
        floats(&mut d, &[2.0, 2.0, 2.0]);
        d.extend([0, 9, 0]);
        let mut map = GeoMap::default();
        map.parse_instances(&d, Path::new("test"), &models).unwrap();
        assert_eq!(map.instances.len(), 1);
        assert_eq!(map.instances[0].bounds.max, [11.0, 21.0, 31.0]);
        assert_eq!((map.doors.len(), map.doors[0].id, map.doors[0].open_state), (1, 9, true));
        assert_eq!(map.doors[0].points, [[1.0, 2.0, 3.0], [3.0, 4.0, 5.0]]);
        assert_eq!(placed_names(&d, Path::new("test")).unwrap(), HashSet::from(["a.cgf".to_string()]));
        // a cut-off file is an error, not a map with less on it
        assert!(GeoMap::default().parse_instances(&d[..d.len() - 1], Path::new("test"), &models).is_err());

        // the same two in the older layout: each with its name and scale
        let mut old = Vec::new();
        for (t, scale, kind, id) in [([10.0, 20.0, 30.0], [1.0; 3], 0, 0), ([1.0, 2.0, 3.0], [2.0; 3], 7, 9)] {
            old.extend(5u16.to_be_bytes());
            old.extend(b"a.cgf");
            floats(&mut old, &t);
            floats(&mut old, &turn);
            floats(&mut old, &scale);
            old.extend([kind, 0, id, 0]);
        }
        let path = Path::new("test");
        assert_eq!(placements(&old, path).unwrap(), placements(&d, path).unwrap());
        assert_eq!(placed_names(&old, path).unwrap(), HashSet::from(["a.cgf".to_string()]));
        assert!(placements(&old[..old.len() - 1], path).is_err());
        let kind = old.len() - 4;
        old[kind] = 8;
        assert!(placements(&old, path).is_err(), "no such type");
    }

    /// Geodata from before the cut-out bit: a point of 0xFFFF is a hole, with all the triangles that use it.
    #[test]
    fn holes_of_older_terrain() {
        let mut heights = vec![0x8000u16; 25];
        heights[2 + 2 * 5] = HOLE;
        let t = Terrain { x_size: 5, y_size: 5, heights };
        assert_eq!(t.z(2, 2), None);
        assert!(t.is_cutout(2, 2));
        let mut soup = TriSoup::default();
        t.triangles_in([0.0, 0.0], [10.0, 10.0], &mut soup);
        assert!(!soup.is_empty());
        assert!(soup.vertices.iter().all(|p| p[..2] != [4.0, 4.0]));
    }

    #[test]
    fn terrain_edges_holes_and_triangles() {
        // 4x4 grid, all inner points at 0x8000 (1024 m), the cell at (2, 2) cut out; the flag on a
        // perimeter sample counts for nothing
        let mut heights = vec![0x8000u16; 16];
        heights[2 + 2 * 4] |= CUTOUT_BIT;
        heights[2] |= CUTOUT_BIT;
        let t = Terrain { x_size: 4, y_size: 4, heights };
        assert_eq!(t.z(0, 2), Some(0.0));
        assert_eq!(t.z(4, 4), Some(0.0));
        assert_eq!(t.z(5, 1), None);
        assert_eq!(t.z(1, 1), Some(1024.0));
        assert_eq!(t.z(2, 2), Some(1024.0), "the point stays, its neighbour cells use it");
        assert!(t.is_cutout(2, 2) && !t.is_cutout(0, 2) && !t.is_cutout(1, 2) && t.is_cutout(4, 0));
        let mut soup = TriSoup::default();
        t.triangles_in([0.0, 0.0], [8.0, 8.0], &mut soup);
        // 16 cells x 2, minus the hole's own two
        assert_eq!(soup.triangles.len(), 32 - 2);
        let in_hole = soup.vertices.chunks(3).filter(|tri| tri.iter().all(|p| p[0] >= 4.0 && p[0] <= 6.0 && p[1] >= 4.0 && p[1] <= 6.0)).count();
        assert_eq!(in_hole, 0);
        assert!(soup.blocker.iter().all(|b| !b));
    }
}
