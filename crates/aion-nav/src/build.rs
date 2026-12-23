//! Navmesh tiles from geodata with rerecast, following Recast's `Sample_TileMesh`: each tile
//! is rasterized with a border of extra cells so that the polygons of neighbouring tiles meet
//! exactly on the shared tile edge.
//!
//! Recast is y-up, Aion z-up: `(x, y, z)` goes in as `(x, z, y)` and comes back swapped.

use std::collections::HashMap;

use glam::{UVec3, Vec3, Vec3A};
use rayon::prelude::*;
use rerecast::{
    AreaType, CompactHeightfield, Config, ConfigBuilder, DetailNavmesh, Heightfield, HeightfieldBuilder, PolygonNavmesh, TriMesh,
};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::geo::{GeoMap, WORLD_XY};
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
    /// The tiles over everything on the map that lies where players can be (`WORLD_XY`).
    pub fn for_map(map: &GeoMap, params: &BuildParams) -> Option<Self> {
        let mut b = map.bounds();
        for i in 0..2 {
            b.min[i] = b.min[i].max(WORLD_XY.0);
            b.max[i] = b.max[i].min(WORLD_XY.1);
        }
        if b.min[0] > b.max[0] || b.min[1] > b.max[1] {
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
    let high = high_ceilings(&hf);
    let mut chf = hf.into_compact(config.walkable_height, config.walkable_climb).map_err(|e| err("compact", e.to_string()))?;
    chf.erode_walkable_area(config.walkable_radius);
    chf.build_distance_field();
    chf.build_regions(config.border_size, config.min_region_area, config.merge_region_area)
        .map_err(|e| err("regions", e.to_string()))?;
    let contours = chf.build_contours(config.max_simplification_error, config.max_edge_len, config.contour_flags);
    // (rerecast 0.5.1, as Recast, keeps the triangles it could make of a contour it can't fully
    // triangulate and skips holes it can't merge; 0.5.0 failed the whole tile)
    let poly = contours.into_polygon_mesh(config.max_vertices_per_polygon).map_err(|e| err("polygons", e.to_string()))?;
    if poly.polygon_count() == 0 {
        return Ok(None);
    }
    let detail = DetailNavmesh::new(&poly, &chf, config.detail_sample_dist, config.detail_sample_max_error)
        .map_err(|e| err("detail", format!("{e:?}")))?;
    let mut tile = convert(&poly, &detail);
    tile.ceilings = ceilings(&tile, &chf, &high);
    make_valid(tile).map_err(|e| err("validate", format!("{e:?}")))
}

/// Catches bad meshes at build time rather than in every bot: takes out the polygons landmass
/// refuses until it takes the rest; `None` when nothing is left. Every round takes something out,
/// so it ends. (Until 2026-12-23 it gave up after 16 rounds without looking at what the last one
/// left: a tile with 16 bad polygons was lost whole.)
fn make_valid(mut tile: TileMesh) -> std::result::Result<Option<TileMesh>, landmass::ValidationError> {
    use landmass::ValidationError::*;
    while !tile.polygons.is_empty() {
        match tile.to_landmass().validate() {
            Ok(_) => return Ok(Some(tile)),
            // a degenerate polygon: lose just that one
            Err(e @ (ConcavePolygon(i) | NotEnoughVerticesInPolygon(i) | InvalidVertexIndexInPolygon(i) | DegenerateEdgeInPolygon(i))) => {
                debug!("dropping a polygon: {e:?}");
                tile.polygons.remove(i);
                tile.areas.remove(i);
                tile.ceilings.remove(i);
                if i < tile.height_polygons.len() {
                    tile.height_polygons.remove(i);
                }
            }
            // a degenerate detail triangle: fall back to the polygons' own heights
            Err(e @ HeightMeshError(_)) if !tile.height_polygons.is_empty() => {
                debug!("dropping detail mesh: {e:?}");
                tile.height_polygons.clear();
                tile.height_vertices.clear();
                tile.height_triangles.clear();
            }
            Err(e) => return Err(e),
        }
    }
    Ok(None)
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
        ceilings: Vec::new(),
    }
}

/// How far from a polygon's height the span under a sample point may be (sloped polygons, the
/// detail mesh's lift).
const CEILING_SPAN_DZ: f32 = 1.5;

/// Ceilings the compact heightfield can't tell (it stores the clearance in a byte, 51 m): by
/// column and floor (cells), the bottom of the next solid span up.
type HighCeilings = HashMap<(u16, u16, u16), u16>;

fn high_ceilings(hf: &Heightfield) -> HighCeilings {
    let mut high = HashMap::new();
    for z in 0..hf.height {
        for x in 0..hf.width {
            let mut key = hf.span_key_at(x, z);
            while let Some(k) = key {
                let span = hf.span(k);
                key = span.next;
                let Some(above) = span.next.map(|n| hf.span(n).min) else { continue };
                if span.area.is_walkable() && above.saturating_sub(span.max) >= u8::MAX as u16 {
                    high.insert((x, z, span.max), above);
                }
            }
        }
    }
    high
}

/// Per polygon of `tile`: the lowest ceiling over it, from the clearance above the span its centre
/// and its corners (pulled a third of the way in) stand on. A ceiling 51 m or more up counts only
/// when every one of those points has one, and then the highest: a large piece of open ground
/// reaching under a bridge, a tree or a floating town far above is still ground to glide down to.
/// (2026-12-23: such ceilings were left out, and bots glided through the floor of the Abyss gate's
/// chamber under Eltnen's town, z 142.8, to the terrain below it, z 0.2.)
fn ceilings(tile: &TileMesh, chf: &CompactHeightfield, high: &HighCeilings) -> Vec<f32> {
    tile.polygons
        .iter()
        .map(|p| {
            let vs: Vec<[f32; 3]> = p.iter().map(|&i| tile.vertices[i as usize]).collect();
            let n = vs.len() as f32;
            let c = [0, 1, 2].map(|k| vs.iter().map(|v| v[k]).sum::<f32>() / n);
            let inward = vs.iter().map(|v| [0, 1, 2].map(|k| v[k] + (c[k] - v[k]) / 3.0));
            lowest_ceiling(std::iter::once(c).chain(inward).filter_map(|q| ceiling_at(chf, high, q)))
        })
        .collect()
}

/// What a ceiling over one point is worth for its polygon (see [`ceilings`]).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Ceiling {
    Near(f32),
    /// 51 m or more above the ground.
    High(f32),
    Open,
}

fn lowest_ceiling(points: impl Iterator<Item = Ceiling>) -> f32 {
    let (mut near, mut high, mut open) = (f32::INFINITY, f32::NEG_INFINITY, false);
    for c in points {
        match c {
            Ceiling::Near(z) => near = near.min(z),
            Ceiling::High(z) => high = high.max(z),
            Ceiling::Open => open = true,
        }
    }
    if near.is_finite() || open || !high.is_finite() {
        near
    } else {
        high
    }
}

/// The ceiling over the walkable span nearest in height to `p` (Aion coordinates) in `chf`:
/// the bottom of the next solid span up.
fn ceiling_at(chf: &CompactHeightfield, high: &HighCeilings, p: [f32; 3]) -> Option<Ceiling> {
    // Recast is y-up: Aion (x, y, z) is (x, z, y) there
    let ix = ((p[0] - chf.aabb.min.x) / chf.cell_size).floor();
    let iz = ((p[1] - chf.aabb.min.z) / chf.cell_size).floor();
    if ix < 0.0 || iz < 0.0 || ix >= chf.width as f32 || iz >= chf.height as f32 {
        return None;
    }
    let height = |cells: u16| chf.aabb.min.y + cells as f32 * chf.cell_height;
    let cell = &chf.cells[ix as usize + iz as usize * chf.width as usize];
    let span = chf.spans[cell.index_range()]
        .iter()
        .filter(|s| (height(s.y) - p[2]).abs() <= CEILING_SPAN_DZ)
        .min_by(|a, b| (height(a.y) - p[2]).abs().total_cmp(&(height(b.y) - p[2]).abs()))?;
    Some(if span.height() < u8::MAX {
        Ceiling::Near(height(span.y + span.height() as u16))
    } else {
        high.get(&(ix as u16, iz as u16, span.y)).map_or(Ceiling::Open, |&c| Ceiling::High(height(c)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// However many polygons are bad, the good ones stay, the last one taken out included.
    #[test]
    fn bad_polygons_are_taken_out_one_by_one() {
        let mut tile = TileMesh::default();
        for i in 0..21u16 {
            let (x, v) = (i as f32 * 3.0, i * 3);
            tile.vertices.extend([[x, 0.0, 0.0], [x + 2.0, 0.0, 0.0], [x, 2.0, 0.0]]);
            // clockwise, one with an edge of no length, and the good one last
            tile.polygons.push(match i {
                20 => vec![v, v + 1, v + 2],
                7 => vec![v, v, v + 1],
                _ => vec![v, v + 2, v + 1],
            });
            tile.areas.push(0);
            tile.ceilings.push(i as f32);
        }
        let mut bad = tile.clone();
        let fixed = make_valid(tile).unwrap().unwrap();
        assert_eq!((fixed.polygons, fixed.ceilings, fixed.areas), (vec![vec![60, 61, 62]], vec![20.0], vec![0]));
        bad.polygons.pop();
        bad.areas.pop();
        bad.ceilings.pop();
        assert_eq!(make_valid(bad).unwrap(), None, "nothing left");
    }

    #[test]
    fn high_ceilings_count_only_when_they_cover_the_whole_polygon() {
        use Ceiling::*;
        let z = |c: &[Ceiling]| lowest_ceiling(c.iter().copied());
        assert_eq!(z(&[Near(20.0), Open, High(90.0)]), 20.0);
        assert_eq!(z(&[High(90.0), High(95.0)]), 95.0);
        assert_eq!(z(&[High(90.0), Open]), f32::INFINITY);
        assert_eq!(z(&[]), f32::INFINITY);
    }
}
