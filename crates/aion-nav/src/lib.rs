//! Navmeshes for Aion maps, built offline from the Beyond Aion server's geodata
//! (`game-server/data/geo`) with rerecast, and path/height queries on them with landmass.
//!
//! `aion-nav-build` writes one `<mapId>.nav` per map; [`NavRegistry`] loads them lazily and
//! [`NavMap`] answers queries, pulling in the tiles around each query as needed.

pub mod build;
pub mod doors;
pub mod geo;
pub mod links;
pub mod query;
pub mod shields;
pub mod stitch;
pub mod store;

use std::path::PathBuf;

use landmass::{HeightNavigationMesh, HeightPolygon, NavigationMesh, Vec3, XYZ};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use build::{BuildParams, TileGrid};
pub use doors::DoorBox;
pub use links::{Leap, LeapKind, LeapLimits};
pub use query::{NavMap, NavRegistry};
pub use shields::Shield;
pub use store::NavFile;

#[derive(Debug, Error)]
pub enum NavError {
    #[error("reading {path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("{path}: {message}")]
    Format { path: PathBuf, message: String },
    #[error("no geodata for map {0}")]
    NoGeo(u32),
    #[error("navmesh build: {0}")]
    Build(String),
}

pub type Result<T> = std::result::Result<T, NavError>;

/// Built tiles of a map by tile coordinates.
pub type Tiles = Vec<((u32, u32), TileMesh)>;

/// One navmesh tile in Aion coordinates (z up), as stored in a `.nav` file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TileMesh {
    pub vertices: Vec<[f32; 3]>,
    /// Convex, counter-clockwise polygons (indices into `vertices`).
    pub polygons: Vec<Vec<u16>>,
    /// Recast area per polygon (used as the landmass type index).
    pub areas: Vec<u8>,
    /// Detail mesh per polygon: base vertex, vertex count, base triangle, triangle count.
    pub height_polygons: Vec<[u32; 4]>,
    pub height_vertices: Vec<[f32; 3]>,
    pub height_triangles: Vec<[u8; 3]>,
}

impl TileMesh {
    pub fn to_landmass(&self) -> NavigationMesh<XYZ> {
        NavigationMesh {
            vertices: self.vertices.iter().map(|&v| Vec3::from(v)).collect(),
            polygons: self.polygons.iter().map(|p| p.iter().map(|&i| i as usize).collect()).collect(),
            polygon_type_indices: self.areas.iter().map(|&a| a as usize).collect(),
            height_mesh: (!self.height_polygons.is_empty()).then(|| HeightNavigationMesh {
                polygons: self
                    .height_polygons
                    .iter()
                    .map(|&[base_vertex_index, vertex_count, base_triangle_index, triangle_count]| HeightPolygon {
                        base_vertex_index,
                        vertex_count,
                        base_triangle_index,
                        triangle_count,
                    })
                    .collect(),
                vertices: self.height_vertices.iter().map(|&v| Vec3::from(v)).collect(),
                triangles: self.height_triangles.clone(),
            }),
        }
    }
}
