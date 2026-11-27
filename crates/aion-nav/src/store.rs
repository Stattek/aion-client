//! `<mapId>.nav`: bincode of [`NavFile`]. Tiles stay encoded until a query needs them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{BuildParams, NavError, Result, TileGrid, TileMesh};

/// 2: tiles carry `ceilings`. Version 1 files still load (without them).
pub const VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NavFile {
    pub version: u32,
    pub map_id: u32,
    pub params: BuildParams,
    pub grid: TileGrid,
    /// bincode of each non-empty [`TileMesh`].
    pub tiles: BTreeMap<(u32, u32), Vec<u8>>,
}

impl NavFile {
    pub fn new(map_id: u32, params: BuildParams, grid: TileGrid, tiles: &[((u32, u32), TileMesh)]) -> Self {
        let tiles = tiles.iter().map(|(k, t)| (*k, bincode::serialize(t).expect("tile encodes"))).collect();
        Self { version: VERSION, map_id, params, grid, tiles }
    }

    pub fn path(dir: &Path, map_id: u32) -> PathBuf {
        dir.join(format!("{map_id}.nav"))
    }

    pub fn write(&self, dir: &Path) -> Result<PathBuf> {
        let path = Self::path(dir, self.map_id);
        let io = |source| NavError::Io { path: path.clone(), source };
        std::fs::create_dir_all(dir).map_err(io)?;
        let bytes = bincode::serialize(self).map_err(|e| NavError::Build(e.to_string()))?;
        // write then rename, so bots never read a half-written file
        let tmp = path.with_extension("nav.tmp");
        std::fs::write(&tmp, bytes).map_err(io)?;
        std::fs::rename(&tmp, &path).map_err(io)?;
        Ok(path)
    }

    pub fn read(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).map_err(|source| NavError::Io { path: path.to_path_buf(), source })?;
        let fmt = |message: String| NavError::Format { path: path.to_path_buf(), message };
        let file: NavFile = bincode::deserialize(&bytes).map_err(|e| fmt(e.to_string()))?;
        if file.version != VERSION && file.version != 1 {
            return Err(fmt(format!("version {} (expected {VERSION}); rebuild it", file.version)));
        }
        Ok(file)
    }

    pub fn tile(&self, key: (u32, u32)) -> Option<Result<TileMesh>> {
        let bytes = self.tiles.get(&key)?;
        let decoded = if self.version == 1 {
            bincode::deserialize::<crate::TileMeshV1>(bytes).map(TileMesh::from)
        } else {
            bincode::deserialize(bytes)
        };
        Some(decoded.map_err(|e| NavError::Format {
            path: PathBuf::from(format!("{}.nav", self.map_id)),
            message: format!("tile {key:?}: {e}"),
        }))
    }
}
