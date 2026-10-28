//! Navmesh tiles from geodata with rerecast, following Recast's `Sample_TileMesh`: each tile
//! is rasterized with a border of extra cells so that the polygons of neighbouring tiles meet
//! exactly on the shared tile edge.
//!
//! Recast is y-up, Aion z-up: `(x, y, z)` goes in as `(x, z, y)` and comes back swapped.

use glam::{UVec3, Vec3, Vec3A};
use rayon::prelude::*;
use rerecast::{
    AreaType, Config, ConfigBuilder, Contour, ContourSet, DetailNavmesh, HeightfieldBuilder, PolygonNavmesh, RegionVertexId,
    TriMesh,
};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::geo::GeoMap;
use crate::stitch;
use crate::{NavError, Result, TileMesh, Tiles};

/// Vertical range rasterized (m); Aion terrain heights are 0..2048.
const MIN_Z: f32 = -1000.0;
const MAX_Z: f32 = 5000.0;

/// Navmesh generation settings, sized for an Aion player.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BuildParams {
    pub agent_radius: f32,
    pub agent_height: f32,
    /// Highest step the agent walks up (m).
    pub walkable_climb: f32,
    /// Steepest walkable slope; the server treats more than 45° as not safe to stand on.
    pub walkable_slope_deg: f32,
    pub cell_size: f32,
    pub cell_height: f32,
    /// Tile edge in cells.
    pub tile_cells: u16,
}

impl Default for BuildParams {
    fn default() -> Self {
        Self {
            agent_radius: 0.5,
            agent_height: 2.0,
            walkable_climb: 1.0,
            walkable_slope_deg: 45.0,
            cell_size: 0.3,
            cell_height: 0.2,
            tile_cells: 200,
        }
    }
}

impl BuildParams {
    pub fn tile_size(&self) -> f32 {
        self.tile_cells as f32 * self.cell_size
    }

    fn config(&self, aabb: rerecast::Aabb3d) -> Config {
        ConfigBuilder {
            cell_size_fraction: self.agent_radius / self.cell_size,
            cell_height_fraction: self.agent_radius / self.cell_height,
            agent_height: self.agent_height,
            agent_radius: self.agent_radius,
            walkable_climb: self.walkable_climb,
            walkable_slope_angle: self.walkable_slope_deg.to_radians(),
            tile_size: self.tile_cells,
            tiling: true,
            aabb,
            ..Default::default()
        }
        .build()
    }
}

/// The tile grid of a map: tile (tx, ty) covers `origin + (tx, ty) * tile_size` to the next corner.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TileGrid {
    pub origin: [f32; 2],
    pub tile_size: f32,
    pub tiles_x: u32,
    pub tiles_y: u32,
}

impl TileGrid {
    pub fn for_map(map: &GeoMap, params: &BuildParams) -> Option<Self> {
        let b = map.bounds();
        if b.is_empty() {
            return None;
        }
        let ts = params.tile_size();
        let origin = [(b.min[0] / ts).floor() * ts, (b.min[1] / ts).floor() * ts];
        Some(Self {
            origin,
            tile_size: ts,
            tiles_x: ((b.max[0] - origin[0]) / ts).ceil().max(1.0) as u32,
            tiles_y: ((b.max[1] - origin[1]) / ts).ceil().max(1.0) as u32,
        })
    }

    pub fn tile_min(&self, tx: u32, ty: u32) -> [f32; 2] {
        [self.origin[0] + tx as f32 * self.tile_size, self.origin[1] + ty as f32 * self.tile_size]
    }

    /// Tile containing a point, if it is on the grid.
    pub fn tile_at(&self, x: f32, y: f32) -> Option<(u32, u32)> {
        let tx = ((x - self.origin[0]) / self.tile_size).floor();
        let ty = ((y - self.origin[1]) / self.tile_size).floor();
        (tx >= 0.0 && ty >= 0.0 && tx < self.tiles_x as f32 && ty < self.tiles_y as f32).then_some((tx as u32, ty as u32))
    }
}

/// Builds every tile of the map in parallel. Tiles without walkable ground are left out.
pub fn build_map(map: &GeoMap, params: &BuildParams) -> Result<(TileGrid, Tiles)> {
    let grid = TileGrid::for_map(map, params).ok_or(NavError::NoGeo(map.map_id))?;
    let coords: Vec<(u32, u32)> = (0..grid.tiles_x).flat_map(|x| (0..grid.tiles_y).map(move |y| (x, y))).collect();
    let mut tiles: Tiles = coords
        .into_par_iter()
        .filter_map(|(tx, ty)| {
            // rerecast panics on some inputs; lose the tile, not the map
            let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| build_tile(map, params, &grid, tx, ty)));
            match built {
                Ok(Ok(Some(t))) => Some(((tx, ty), t)),
                Ok(Ok(None)) => None,
                Ok(Err(e)) => {
                    warn!(map = map.map_id, tx, ty, "tile failed: {e}");
                    None
                }
                Err(_) => {
                    warn!(map = map.map_id, tx, ty, "tile failed: rerecast panicked");
                    None
                }
            }
        })
        .collect();
    tiles.sort_by_key(|(k, _)| *k);
    let unstitched = tiles.clone();
    let matched = stitch::stitch(&mut tiles, &grid, params.agent_height);
    debug!(map = map.map_id, matched, "stitched tile edges");
    for (t, (key, original)) in tiles.iter_mut().zip(unstitched) {
        if let Err(e) = t.1.to_landmass().validate() {
            warn!(map = map.map_id, ?key, "stitched tile invalid, keeping it unstitched: {e:?}");
            t.1 = original;
        }
    }
    Ok((grid, tiles))
}

pub fn build_tile(map: &GeoMap, params: &BuildParams, grid: &TileGrid, tx: u32, ty: u32) -> Result<Option<TileMesh>> {
    let err = |stage: &str, e: String| NavError::Build(format!("tile {tx},{ty} {stage}: {e}"));
    let min = grid.tile_min(tx, ty);
    let max = [min[0] + grid.tile_size, min[1] + grid.tile_size];
    // the config only depends on the aabb for its size, so get the border from a dummy first
    let border = params.config(rerecast::Aabb3d::default()).border_size as f32 * params.cell_size;
    let qmin = [min[0] - border, min[1] - border];
    let qmax = [max[0] + border, max[1] + border];
    let soup = map.triangles_in(qmin, qmax);
    if soup.is_empty() {
        return Ok(None);
    }

    let slope_cos = params.walkable_slope_deg.to_radians().cos();
    let mut trimesh = TriMesh {
        vertices: soup.vertices.iter().map(|&[x, y, z]| Vec3A::new(x, z, y)).collect(),
        indices: Vec::with_capacity(soup.triangles.len()),
        area_types: Vec::with_capacity(soup.triangles.len()),
    };
    let (mut zmin, mut zmax) = (f32::INFINITY, f32::NEG_INFINITY);
    for (t, &blocker) in soup.triangles.iter().zip(&soup.blocker) {
        let [a, b, c] = t.map(|i| trimesh.vertices[i as usize]);
        // geodata winding is arbitrary (the server's collision is two-sided): face every triangle up
        let mut n = (b - a).cross(c - a).normalize_or_zero();
        let idx = if n.y < 0.0 {
            n = -n;
            UVec3::new(t[0], t[2], t[1])
        } else {
            UVec3::new(t[0], t[1], t[2])
        };
        for v in [a, b, c] {
            zmin = zmin.min(v.y);
            zmax = zmax.max(v.y);
        }
        trimesh.indices.push(idx);
        trimesh.area_types.push(if !blocker && n.y > slope_cos { AreaType::DEFAULT_WALKABLE } else { AreaType::NOT_WALKABLE });
    }
    // a few objects reach far above or below the world (sky domes, misplaced props); rerecast's
    // span heights are u16 cells, so keep the box inside the playable range
    let (zmin, zmax) = (zmin.max(MIN_Z), zmax.min(MAX_Z));
    if zmin > zmax {
        return Ok(None);
    }
    // all tiles share one height lattice, so the vertices on a shared tile edge get the same
    // heights in both tiles and landmass can link them
    let base = ((zmin - 1.0) / params.cell_height).floor() * params.cell_height;
    let aabb = rerecast::Aabb3d {
        min: Vec3::new(qmin[0], base, qmin[1]),
        max: Vec3::new(qmax[0], zmax + params.agent_height + 1.0, qmax[1]),
    };
    let config = params.config(aabb);

    let mut hf = HeightfieldBuilder { aabb: config.aabb, cell_size: config.cell_size, cell_height: config.cell_height }
        .build()
        .map_err(|e| err("heightfield", e.to_string()))?;
    hf.rasterize_triangles(&trimesh, config.walkable_climb).map_err(|e| err("rasterize", e.to_string()))?;
    hf.filter_low_hanging_walkable_obstacles(config.walkable_climb);
    hf.filter_ledge_spans(config.walkable_height, config.walkable_climb);
    hf.filter_walkable_low_height_spans(config.walkable_height);
    let mut chf = hf.into_compact(config.walkable_height, config.walkable_climb).map_err(|e| err("compact", e.to_string()))?;
    chf.erode_walkable_area(config.walkable_radius);
    chf.build_distance_field();
    chf.build_regions(config.border_size, config.min_region_area, config.merge_region_area)
        .map_err(|e| err("regions", e.to_string()))?;
    let contours = chf.build_contours(config.max_simplification_error, config.max_edge_len, config.contour_flags);
    let poly = match contours.clone().into_polygon_mesh(config.max_vertices_per_polygon) {
        Ok(p) => p,
        Err(e) if is_invalid_contour(&e) => {
            drop_bad_contours(contours, config.max_vertices_per_polygon, tx, ty).map_err(|e| err("polygons", e))?
        }
        Err(e) => return Err(err("polygons", e.to_string())),
    };
    if poly.polygon_count() == 0 {
        return Ok(None);
    }
    let detail = DetailNavmesh::new(&poly, &chf, config.detail_sample_dist, config.detail_sample_max_error)
        .map_err(|e| err("detail", format!("{e:?}")))?;
    let mut tile = convert(&poly, &detail);
    // catch bad meshes at build time rather than in every bot
    for _ in 0..16 {
        match tile.to_landmass().validate() {
            Ok(_) => return Ok(Some(tile)),
            // a degenerate polygon: lose just that one
            Err(landmass::ValidationError::ConcavePolygon(i)) => {
                debug!(tx, ty, polygon = i, "dropping a concave polygon");
                tile.polygons.remove(i);
                tile.areas.remove(i);
                if i < tile.height_polygons.len() {
                    tile.height_polygons.remove(i);
                }
            }
            // a degenerate detail triangle: fall back to the polygons' own heights
            Err(e @ landmass::ValidationError::HeightMeshError(_)) if !tile.height_polygons.is_empty() => {
                debug!(tx, ty, "dropping detail mesh: {e:?}");
                tile.height_polygons.clear();
                tile.height_vertices.clear();
                tile.height_triangles.clear();
            }
            Err(e) => return Err(err("validate", format!("{e:?}"))),
        }
    }
    Err(err("validate", "too many bad polygons".into()))
}

/// Recast logs "bad triangulation" and skips a contour it can't triangulate (usually a
/// self-overlapping one); rerecast fails the whole tile instead. Find those contours by
/// triangulating each alone, and build the tile without them.
fn drop_bad_contours(mut contours: ContourSet, nvp: u16, tx: u32, ty: u32) -> std::result::Result<PolygonNavmesh, String> {
    let all = std::mem::take(&mut contours.contours);
    let mut probe = ContourSet { contours: Vec::new(), ..contours.clone() };
    let border = RegionVertexId::BORDER_VERTEX.bits();
    let (good, bad): (Vec<Contour>, Vec<Contour>) = all.into_iter().partition(|c| {
        // without the border flags: removing border vertices from a lone contour can loop
        // forever in rerecast, and the triangulation doesn't look at them
        let mut c = c.clone();
        c.vertices.iter_mut().for_each(|(_, r)| *r &= !border);
        probe.contours = vec![c];
        !probe.clone().into_polygon_mesh(nvp).is_err_and(|e| is_invalid_contour(&e))
    });
    for c in &bad {
        debug!(tx, ty, vertices = c.vertices.len(), region = ?c.region, "skipping a contour that can't be triangulated");
    }
    contours.contours = good;
    contours.into_polygon_mesh(nvp).map_err(|e| e.to_string())
}

/// `PolygonNavmeshError::InvalidContour` (rerecast doesn't export the error type).
fn is_invalid_contour(e: &impl std::fmt::Display) -> bool {
    e.to_string().starts_with("Invalid contour")
}

/// rerecast meshes to the stored tile format, in Aion coordinates
/// (after `landmass_rerecast::convert_rerecast_navmesh_to_landmass_navmesh`).
fn convert(poly: &PolygonNavmesh, detail: &DetailNavmesh) -> TileMesh {
    let orig = poly.aabb.min;
    let (cs, ch) = (poly.cell_size, poly.cell_height);
    let nvp = poly.max_vertices_per_polygon as usize;
    let swap = |v: Vec3| [v.x, v.z, v.y];
    TileMesh {
        vertices: poly.vertices.iter().map(|v| swap(orig + v.as_vec3() * Vec3::new(cs, ch, cs))).collect(),
        // reversed (and the detail triangles below flipped) into landmass's counter-clockwise
        // order, as landmass_rerecast does; pinned by the tests
        polygons: (0..poly.polygon_count())
            .map(|i| poly.polygons[i * nvp..][..nvp].iter().rev().copied().filter(|&i| i != PolygonNavmesh::NO_INDEX).collect())
            .collect(),
        areas: poly.areas.iter().map(|a| a.0).collect(),
        height_polygons: detail
            .meshes
            .iter()
            .map(|m| [m.base_vertex_index, m.vertex_count, m.base_triangle_index, m.triangle_count])
            .collect(),
        // Recast lifts the detail mesh one cell above the spans "so it lies on the surface"; take
        // that back off so heights match the server's geodata (players stand on the ground)
        height_vertices: detail.vertices.iter().map(|&v| swap(v - Vec3::new(0.0, ch, 0.0))).collect(),
        height_triangles: detail.triangles.iter().map(|&[a, b, c]| [a, c, b]).collect(),
    }
}
