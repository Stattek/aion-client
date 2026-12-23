//! Pictures of the game's maps for the World tab, as `aion-map-images` writes them.

use std::path::Path;

/// Characters from dark to bright.
const RAMP: &[u8] = b" .,:;-=+*#%@";

/// How bright the darkest and the brightest places are drawn (0 to 255), how much stronger than the
/// picture's the colors are, and how far a channel may be from grey (1: twice as bright).
const FAINT: (f32, f32) = (46.0, 118.0);
/// Likewise behind the characters.
const BEHIND: (f32, f32) = (10.0, 48.0);
const TINT: f32 = 2.4;
const TINT_MOST: f32 = 0.75;

/// A map from above. Rows go south, columns east.
#[derive(Debug, Clone, PartialEq)]
pub struct Art {
    /// The north-west corner.
    pub origin: [f32; 2],
    /// Meters per cell.
    cell: f32,
    rows: usize,
    cols: usize,
    /// The sums of the cells north-west of each corner (brightness, red, green, blue), for the mean
    /// of any box at once.
    sums: Vec<[u32; 4]>,
}

impl Art {
    /// `<name>.map` in `dir`; `None` without one that holds together (or an old one without color).
    pub fn load(dir: &Path, name: &str) -> Option<Self> {
        Self::read(&std::fs::read(dir.join(format!("{name}.map"))).ok()?)
    }

    pub fn read(data: &[u8]) -> Option<Self> {
        let end = data.iter().position(|b| *b == b'\n')?;
        let mut head = std::str::from_utf8(&data[..end]).ok()?.split(' ');
        let mut meters = || head.next()?.parse::<f32>().ok().filter(|v| v.is_finite());
        let (origin, cell) = ([meters()?, meters()?], meters()?);
        let (rows, cols): (usize, usize) = (head.next()?.parse().ok()?, head.next()?.parse().ok()?);
        let cells = &data[end + 1..];
        // (4000 either way: the sums fit)
        if cell <= 0.0 || !(1..=4000).contains(&rows) || !(1..=4000).contains(&cols) || cells.len() != rows * cols * 4 {
            return None;
        }
        let mut sums = vec![[0; 4]; (rows + 1) * (cols + 1)];
        for r in 0..rows {
            let mut row = [0; 4];
            for c in 0..cols {
                for i in 0..4 {
                    row[i] += cells[(r * cols + c) * 4 + i] as u32;
                    sums[(r + 1) * (cols + 1) + c + 1][i] = sums[r * (cols + 1) + c + 1][i] + row[i];
                }
            }
        }
        Some(Self { origin, cell, rows, cols, sums })
    }

    /// Meters south and east.
    pub fn size(&self) -> [f32; 2] {
        [self.rows as f32 * self.cell, self.cols as f32 * self.cell]
    }

    /// The mean brightness (0 to 1) and color of a box from its north-west corner; `None` when its
    /// middle is off the picture.
    pub fn at(&self, corner: [f32; 2], size: [f32; 2]) -> Option<(f32, [u8; 3])> {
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
        let (a, b, c, d) = (sum(bottom, right), sum(top, left), sum(top, right), sum(bottom, left));
        let n = ((bottom - top) * (right - left)) as f32;
        let [light, red, green, blue] = std::array::from_fn(|i| (a[i] - c[i] - (d[i] - b[i])) as f32 / n);
        Some((light / 255.0, [red, green, blue].map(|v| v.round() as u8)))
    }
}

/// How bright a color looks, 0 to 255.
fn luma(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

/// The picture's color as a background: its hue, as faint as every map at this brightness.
pub fn faint(light: f32, color: [u8; 3]) -> [u8; 3] {
    toned(FAINT.0 + (FAINT.1 - FAINT.0) * light, color)
}

/// The same behind the characters: very dark. `None` where the picture is black (cut away): a dark
/// place still has its color, or the map would have holes.
pub fn tint(light: f32, color: [u8; 3]) -> Option<[u8; 3]> {
    (color.iter().any(|c| *c > 4)).then(|| toned(BEHIND.0 + (BEHIND.1 - BEHIND.0) * light, color))
}

/// A color's hue at brightness `to`.
pub fn toned(to: f32, color: [u8; 3]) -> [u8; 3] {
    let c = color.map(|v| v as f32);
    let own = luma(c);
    // the differences between the channels, kept within what is still muted
    let tint = c.map(|v| if own > 1.0 { (v / own - 1.0) * TINT } else { 0.0 });
    let most = tint.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let less = (TINT_MOST / most.max(0.01)).min(1.0);
    tint.map(|v| (to * (1.0 + v * less)).round().clamp(0.0, 255.0) as u8)
}

/// Whether a color is water's (or ice's).
pub fn is_water([r, g, b]: [u8; 3]) -> bool {
    let (r, g, b) = (r as f32, g as f32, b as f32);
    b > 45.0 && b > r * 1.5 && b > g * 0.95
}

/// Where the maps have lava: map, and its smallest and biggest x and y. Its color alone doesn't tell:
/// Morheim's windmills and Marchutan's carpets are as red.
const LAVA: [(u32, [f32; 2], [f32; 2]); 4] = [
    (210020000, [1950.0, 340.0], [2700.0, 1640.0]),  // Eltnen
    (220020000, [1400.0, 910.0], [2170.0, 2970.0]),  // Morheim
    (220080000, [2590.0, 0.0], [3072.0, 700.0]),     // Enshar
    (600090000, [0.0, 0.0], [1536.0, 1536.0]),       // Kaldor
];

/// Whether a color at a place of a map is lava's.
pub fn is_lava(map: u32, at: [f32; 2], [r, g, b]: [u8; 3]) -> bool {
    let (r, g, b) = (r as f32, g as f32, b as f32);
    r > 60.0 && r > g * 1.3 && r > b * 1.5 && LAVA.iter().any(|(m, low, high)| *m == map && (0..2).all(|i| (low[i]..high[i]).contains(&at[i])))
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
        for light in [0, 255, 255, 0, 255, 0] {
            data.extend([light, 200, light, 10]);
        }
        let a = Art::read(&data).unwrap();
        let light = |corner, size| a.at(corner, size).map(|(l, _)| l);
        assert_eq!((a.origin, a.size()), ([100.0, 200.0], [20.0, 30.0]));
        assert_eq!(a.at([100.0, 200.0], [20.0, 10.0]), Some((0.0, [200, 0, 10])));
        assert_eq!(a.at([100.0, 210.0], [20.0, 20.0]), Some((0.75, [200, 191, 10])));
        assert_eq!(light([104.0, 223.0], [1.0, 1.0]), Some(1.0), "smaller than a cell");
        assert_eq!(light([115.0, 225.0], [40.0, 40.0]), None, "its middle is outside");
        assert_eq!(light([95.0, 195.0], [10.0, 10.0]), Some(0.0), "half outside");
        assert_eq!(light([f32::NAN, 0.0], [1.0, 1.0]), None);
        assert_eq!((letter(0.0), letter(1.0)), (' ', '@'));
    }

    /// Every hue as faint as the others: only the brightness of the place counts.
    #[test]
    fn faint_colors() {
        for color in [[20, 90, 30], [200, 180, 120], [250, 250, 255], [10, 40, 120], [0, 0, 0], [255, 0, 0]] {
            for light in [0.0, 0.5, 1.0] {
                let f = faint(light, color);
                let to = FAINT.0 + (FAINT.1 - FAINT.0) * light;
                assert!((luma(f.map(|v| v as f32)) - to).abs() < 1.5, "{color:?} at {light}: {f:?}");
                assert!(f.iter().all(|v| *v as f32 <= to * (1.0 + TINT_MOST) + 1.0), "{color:?}: {f:?}");
            }
        }
        let [r, g, b] = faint(0.7, [40, 90, 30]);
        assert!(g > r && r > b, "a wood stays green");
        assert_eq!(faint(1.0, [99, 99, 99]), [118; 3]);
    }

    #[test]
    fn water() {
        assert!(is_water([74, 188, 210]) && is_water([30, 70, 120]));
        assert!(!is_water([90, 140, 70]) && !is_water([200, 210, 230]) && !is_water([10, 12, 30]) && !is_water([150, 120, 80]));
        assert!(tint(0.0, [0, 0, 0]).is_none() && tint(0.0, [9, 9, 9]).is_some(), "no holes in the shadows");
        assert!(luma(tint(1.0, [200, 180, 120]).unwrap().map(|v| v as f32)) < 50.0);
    }

    #[test]
    fn lava() {
        let orange = [200, 80, 20];
        assert!(is_lava(600090000, [700.0, 100.0], orange) && is_lava(220020000, [1700.0, 1700.0], orange));
        assert!(!is_lava(600090000, [700.0, 100.0], [120, 110, 100]), "rock");
        assert!(!is_lava(220020000, [2800.0, 2200.0], orange), "a windmill");
        assert!(!is_lava(120080000, [700.0, 700.0], orange), "a carpet");
    }

    #[test]
    fn broken_files() {
        for bad in [&b""[..], b"1 2 3 4 5", b"0 0 1 2 2\nabc", b"0 0 1 1 1\na", b"0 0 0 1 1\nabcd", b"0 0 1 0 0\n", b"0 0 1 99999999 99999999\na", b"NaN 0 1 1 1\nabcd"] {
            assert_eq!(Art::read(bad), None);
        }
    }
}
