//! Pictures of the game's maps for the World tab, as `aion-map-images` writes them.

use std::path::Path;

/// Characters from dark to bright.
const RAMP: &[u8] = b" .,:;-=+*#%@";

/// A map's brightness from above. Rows go south, columns east.
#[derive(Debug, Clone, PartialEq)]
pub struct Art {
    /// The north-west corner.
    pub origin: [f32; 2],
    /// Meters per cell.
    cell: f32,
    rows: usize,
    cols: usize,
    /// The sum of the cells north-west of each corner, for the mean of any box at once.
    sums: Vec<u32>,
}

impl Art {
    /// `<map>.map` in `dir`; `None` without one that holds together.
    pub fn load(dir: &Path, map: u32) -> Option<Self> {
        Self::read(&std::fs::read(dir.join(format!("{map}.map"))).ok()?)
    }

    pub fn read(data: &[u8]) -> Option<Self> {
        let end = data.iter().position(|b| *b == b'\n')?;
        let mut head = std::str::from_utf8(&data[..end]).ok()?.split(' ');
        let mut meters = || head.next()?.parse::<f32>().ok().filter(|v| v.is_finite());
        let (origin, cell) = ([meters()?, meters()?], meters()?);
        let (rows, cols): (usize, usize) = (head.next()?.parse().ok()?, head.next()?.parse().ok()?);
        let light = &data[end + 1..];
        // (4000 either way: the sums fit)
        if cell <= 0.0 || !(1..=4000).contains(&rows) || !(1..=4000).contains(&cols) || light.len() != rows * cols {
            return None;
        }
        let mut sums = vec![0; (rows + 1) * (cols + 1)];
        for r in 0..rows {
            let mut row = 0;
            for c in 0..cols {
                row += light[r * cols + c] as u32;
                sums[(r + 1) * (cols + 1) + c + 1] = sums[r * (cols + 1) + c + 1] + row;
            }
        }
        Some(Self { origin, cell, rows, cols, sums })
    }

    /// Meters south and east.
    pub fn size(&self) -> [f32; 2] {
        [self.rows as f32 * self.cell, self.cols as f32 * self.cell]
    }

    /// The mean brightness (0 to 1) of a box from its north-west corner; `None` when its middle is
    /// off the picture.
    pub fn light(&self, corner: [f32; 2], size: [f32; 2]) -> Option<f32> {
        let n = [self.rows, self.cols];
        let mut span = [(0, 0); 2];
        for i in 0..2 {
            let from = (corner[i] - self.origin[i]) / self.cell;
            let middle = from + size[i] / self.cell / 2.0;
            if !(middle >= 0.0 && middle < n[i] as f32) {
                return None;
            }
            // (at least the cell in the middle)
            let low = (from.round().max(0.0) as usize).min(middle as usize);
            let high = ((from + size[i] / self.cell).round() as usize).clamp(middle as usize + 1, n[i]);
            span[i] = (low, high);
        }
        let [(top, bottom), (left, right)] = span;
        let sum = |r: usize, c: usize| self.sums[r * (self.cols + 1) + c];
        let total = sum(bottom, right) + sum(top, left) - sum(top, right) - sum(bottom, left);
        Some(total as f32 / ((bottom - top) * (right - left)) as f32 / 255.0)
    }
}

/// The character for a brightness from 0 to 1.
pub fn letter(light: f32) -> char {
    RAMP[((light * RAMP.len() as f32) as usize).min(RAMP.len() - 1)] as char
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn means_of_boxes() {
        let mut data = b"100 200 10 2 3\n".to_vec();
        data.extend([0, 255, 255, 0, 255, 0]);
        let a = Art::read(&data).unwrap();
        assert_eq!((a.origin, a.size()), ([100.0, 200.0], [20.0, 30.0]));
        assert_eq!(a.light([100.0, 200.0], [20.0, 10.0]), Some(0.0));
        assert_eq!(a.light([100.0, 210.0], [20.0, 20.0]), Some(0.75));
        assert_eq!(a.light([104.0, 223.0], [1.0, 1.0]), Some(1.0), "smaller than a cell");
        assert_eq!(a.light([115.0, 225.0], [40.0, 40.0]), None, "its middle is outside");
        assert_eq!(a.light([95.0, 195.0], [10.0, 10.0]), Some(0.0), "half outside");
        assert_eq!(a.light([f32::NAN, 0.0], [1.0, 1.0]), None);
        assert_eq!((letter(0.0), letter(1.0)), (' ', '@'));
    }

    #[test]
    fn broken_files() {
        for bad in [&b""[..], b"1 2 3 4 5", b"0 0 1 2 2\nabc", b"0 0 0 1 1\na", b"0 0 1 0 0\n", b"0 0 1 99999999 99999999\na", b"NaN 0 1 1 1\na"] {
            assert_eq!(Art::read(bad), None);
        }
    }
}
