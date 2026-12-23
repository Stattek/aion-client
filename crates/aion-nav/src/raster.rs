//! A small picture of a map's walkable ground from above, for the bot viewer (`aion-botctl`).

use crate::NavFile;

/// Steps of height in a [`Terrain`]: 1 (lowest) to this.
pub const LEVELS: u8 = 20;
/// Where maps lie (Reshanta, the biggest, is 4096 m): some geodata has stray pieces far outside.
const INSIDE: (f32, f32) = (0.0, 4200.0);

/// The ground from above, over the box that has any: `heights[row * cols + col]`, 0 for none.
/// Rows go along x (south on the game's map), columns along y (east).
#[derive(Debug, Clone, PartialEq)]
pub struct Terrain {
    /// The corner of the first cell (its smallest x and y).
    pub origin: [f32; 2],
    /// Meters per cell.
    pub cell: f32,
    pub rows: u32,
    pub cols: u32,
    pub heights: Vec<u8>,
}

/// Draws `file`'s polygons at most `size` cells wide and high, the highest ground on top. `None`
/// when it has no ground.
pub fn terrain(file: &NavFile, size: u32) -> Option<Terrain> {
    let g = &file.grid;
    // the box that has tiles, so that a city in a corner of its map fills the picture
    let inside = |v: f32| v + g.tile_size > INSIDE.0 && v < INSIDE.1;
    let keys = || file.tiles.keys().filter(|k| g.tile_min(k.0, k.1).into_iter().all(inside));
    let (x0, x1) = (keys().map(|k| k.0).min()?, keys().map(|k| k.0).max()? + 1);
    let (y0, y1) = (keys().map(|k| k.1).min()?, keys().map(|k| k.1).max()? + 1);
    let origin = g.tile_min(x0, y0);
    let span = [(x1 - x0) as f32 * g.tile_size, (y1 - y0) as f32 * g.tile_size];
    let cell = (span[0].max(span[1]) / size.max(1) as f32).max(1.0);
    let (rows, cols) = ((span[0] / cell).ceil() as usize, (span[1] / cell).ceil() as usize);
    let mut top = vec![f32::NEG_INFINITY; rows * cols];
    let mut points: Vec<[f32; 3]> = Vec::new();
    for key in keys() {
        let Some(Ok(tile)) = file.tile(*key) else { continue };
        for poly in &tile.polygons {
            points.clear();
            // (in cells)
            points.extend(poly.iter().filter_map(|&i| tile.vertices.get(i as usize)).map(|v| [(v[0] - origin[0]) / cell, (v[1] - origin[1]) / cell, v[2]]));
            if points.len() >= 3 {
                fill(&points, rows, cols, &mut top);
            }
        }
    }
    let mut found: Vec<f32> = top.iter().copied().filter(|z| z.is_finite()).collect();
    if found.is_empty() {
        return None;
    }
    // (a lone peak or pit doesn't flatten the rest)
    found.sort_by(f32::total_cmp);
    let (low, high) = (found[found.len() / 50], found[found.len() - 1 - found.len() / 50]);
    let level = |z: f32| 1 + ((z - low) / (high - low).max(1.0) * (LEVELS - 1) as f32).round().clamp(0.0, (LEVELS - 1) as f32) as u8;
    let heights = top.into_iter().map(|z| if z.is_finite() { level(z) } else { 0 }).collect();
    Some(Terrain { origin, cell, rows: rows as u32, cols: cols as u32, heights })
}

/// Raises the cells whose middle lies in the convex polygon to its mean height; one that covers no
/// middle still marks the cell it is in.
fn fill(points: &[[f32; 3]], rows: usize, cols: usize, top: &mut [f32]) {
    let n = points.len() as f32;
    let mean = |i: usize| points.iter().map(|p| p[i]).sum::<f32>() / n;
    let z = mean(2);
    let mut put = |r: f32, c: f32| {
        if r >= 0.0 && c >= 0.0 && (r as usize) < rows && (c as usize) < cols {
            let at = &mut top[r as usize * cols + c as usize];
            *at = at.max(z);
        }
    };
    put(mean(0), mean(1));
    let low = points.iter().map(|p| p[0]).fold(f32::INFINITY, f32::min).max(0.0);
    let high = points.iter().map(|p| p[0]).fold(f32::NEG_INFINITY, f32::max).min(rows as f32);
    let mut r = (low - 0.5).ceil().max(0.0);
    while r + 0.5 <= high {
        // where the row's middle line crosses the edges
        let (mut from, mut to) = (f32::INFINITY, f32::NEG_INFINITY);
        for (i, a) in points.iter().enumerate() {
            let b = points[(i + 1) % points.len()];
            let (da, db) = (a[0] - (r + 0.5), b[0] - (r + 0.5));
            if (da <= 0.0) != (db <= 0.0) {
                let c = a[1] + (b[1] - a[1]) * da / (da - db);
                (from, to) = (from.min(c), to.max(c));
            }
        }
        let mut c = (from - 0.5).ceil();
        while c + 0.5 <= to {
            put(r, c);
            c += 1.0;
        }
        r += 1.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BuildParams, TileGrid, TileMesh};

    /// Two tiles: the box starts at the first one with ground; a hill in the south-east is higher,
    /// and the ground on top of another wins.
    #[test]
    fn from_above() {
        let quad = |x0: f32, y0: f32, x1: f32, y1: f32, z: f32| [[x0, y0, z], [x1, y0, z], [x1, y1, z], [x0, y1, z]];
        let tile = |quads: &[[[f32; 3]; 4]]| TileMesh {
            vertices: quads.iter().flatten().copied().collect(),
            polygons: (0..quads.len() as u16).map(|q| (0..4).map(|i| q * 4 + i).collect()).collect(),
            ..Default::default()
        };
        let grid = TileGrid { origin: [0.0, 0.0], tile_size: 10.0, tiles_x: 4, tiles_y: 4 };
        let tiles = vec![((1, 1), tile(&[quad(10.0, 10.0, 20.0, 15.0, 5.0)])), ((2, 2), tile(&[quad(20.0, 20.0, 30.0, 30.0, 0.0), quad(28.0, 28.0, 30.0, 30.0, 100.0)]))];
        let t = terrain(&NavFile::new(1, BuildParams::default(), grid, &tiles), 20).unwrap();
        assert_eq!((t.origin, t.cell, t.rows, t.cols), ([10.0, 10.0], 1.0, 20, 20));
        let at = |x: usize, y: usize| t.heights[(x - 10) * 20 + y - 10];
        assert!(at(12, 12) > 0 && at(12, 16) == 0 && at(19, 14) > 0, "half the first tile");
        assert!(at(25, 25) > 0 && at(25, 15) == 0 && at(15, 25) == 0);
        assert!(at(29, 29) > at(25, 25), "the hill, not what is under it");
        let stray = TileGrid { origin: [-1000.0, 0.0], tile_size: 10.0, tiles_x: 200, tiles_y: 4 };
        let tiles = vec![((0, 1), tiles[0].1.clone()), ((101, 1), tiles[0].1.clone())];
        let t = terrain(&NavFile::new(1, BuildParams::default(), stray, &tiles), 20).unwrap();
        assert_eq!((t.origin, t.rows), ([10.0, 10.0], 10), "far outside the map");
        assert!(terrain(&NavFile::new(1, BuildParams::default(), grid, &[]), 20).is_none());
    }
}
