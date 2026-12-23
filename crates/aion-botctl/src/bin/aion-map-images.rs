//! Turns pictures of the game's maps into the brightness grids the World tab draws in ASCII:
//! `aion-map-images` reads `map-images.json` and writes `maps/<map id>.map`.
//!
//! Only the map itself is kept: the crop leaves out window frames, and icons (`hide`) and printed
//! names are filled in from what is around them.

use std::path::{Path, PathBuf};

use anyhow::{ensure, Context};
use clap::Parser;
use image::RgbImage;
use serde::Deserialize;

/// The most cells a grid has either way.
const CELLS: f32 = 768.0;

#[derive(Debug, Parser)]
#[command(about = "Turns pictures of the game's maps into what aion-botctl's World tab draws")]
struct Args {
    /// What the pictures show and where it lies.
    #[arg(long, default_value = "crates/aion-botctl/map-images.json")]
    list: PathBuf,
    /// Where the pictures are.
    #[arg(long, default_value = "maps/images")]
    images: PathBuf,
    /// Where the grids go.
    #[arg(long, default_value = "maps")]
    out: PathBuf,
}

/// The pictures of one place.
#[derive(Debug, Deserialize)]
struct Entry {
    /// The maps that look like this.
    maps: Vec<u32>,
    name: String,
    /// Several lie on top of each other: the brighter one shows.
    images: Vec<Picture>,
    /// Game coordinates of the crop's north-west corner (x, y), and its meters south and east.
    north_west: [f32; 2],
    size: [f32; 2],
    /// South is up in the picture.
    #[serde(default)]
    turned: bool,
    /// Islands in a blue sky: only the red counts, which the sky has next to none of.
    #[serde(default)]
    blue_sky: bool,
}

#[derive(Debug, Deserialize)]
struct Picture {
    file: String,
    source: String,
    /// The map in the picture, in its pixels: left, top, right, bottom.
    crop: [u32; 4],
    /// Icons, likewise.
    #[serde(default)]
    hide: Vec<[i64; 4]>,
    /// The corners of the map, for one drawn on something else: what is outside goes.
    #[serde(default)]
    outline: Vec<[f32; 2]>,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let list = std::fs::read_to_string(&args.list).with_context(|| format!("reading {}", args.list.display()))?;
    let list: Vec<Entry> = serde_json::from_str(&list).context("the list of pictures")?;
    let mut missing = 0;
    for e in &list {
        if let Some(p) = e.images.iter().find(|p| !args.images.join(&p.file).is_file()) {
            println!("{}: no {} (from {})", e.name, args.images.join(&p.file).display(), p.source);
            missing += 1;
            continue;
        }
        let grid = convert(e, &args.images).with_context(|| e.name.clone())?;
        for map in &e.maps {
            let to = args.out.join(format!("{map}.map"));
            std::fs::write(&to, &grid).with_context(|| format!("writing {}", to.display()))?;
        }
        println!("{}: {:?}", e.name, e.maps);
    }
    println!("{} of {} done", list.len() - missing, list.len());
    Ok(())
}

/// A line of text (corner x and y, meters per cell, rows, columns), then a byte of brightness per
/// cell, row by row.
fn convert(e: &Entry, images: &Path) -> anyhow::Result<Vec<u8>> {
    let weights = if e.blue_sky { [1.0, 0.0, 0.0] } else { [0.3, 0.59, 0.11] };
    let mut grid: Option<(f32, usize, usize, Vec<f32>)> = None;
    for p in &e.images {
        let mut img = image::open(images.join(&p.file))?.to_rgb8();
        let [l, t, r, b] = p.crop;
        ensure!(l < r && t < b && r <= img.width() && b <= img.height(), "{}: the crop is outside the picture", p.file);
        clean(&mut img, &p.hide);
        if !p.outline.is_empty() {
            for (x, y, c) in img.enumerate_pixels_mut() {
                if !within(&p.outline, x as f32 + 0.5, y as f32 + 0.5) {
                    *c = image::Rgb([0; 3]);
                }
            }
        }
        let mut img = image::imageops::crop_imm(&img, l, t, r - l, b - t).to_image();
        if e.turned {
            img = image::imageops::rotate180(&img);
        }
        let (cell, rows, cols) = match &grid {
            Some(g) => (g.0, g.1, g.2),
            None => {
                let cell = (e.size[1] / img.width() as f32).max(e.size[0].max(e.size[1]) / CELLS);
                (cell, (e.size[0] / cell).round() as usize, (e.size[1] / cell).round() as usize)
            }
        };
        let small = image::imageops::resize(&img, cols as u32, rows as u32, image::imageops::FilterType::Triangle);
        let light = even_out(small.pixels().map(|p| weights.iter().zip(p.0).map(|(w, v)| w * v as f32).sum()).collect());
        match &mut grid {
            Some(g) => g.3.iter_mut().zip(light).for_each(|(a, b)| *a = a.max(b)),
            None => grid = Some((cell, rows, cols, light)),
        }
    }
    let (cell, rows, cols, light) = grid.context("no pictures")?;
    let mut out = format!("{} {} {cell} {rows} {cols}\n", e.north_west[0], e.north_west[1]).into_bytes();
    out.extend(light.iter().map(|v| (v * 255.0).round() as u8));
    Ok(out)
}

/// Whether the place lies in the polygon.
fn within(corners: &[[f32; 2]], x: f32, y: f32) -> bool {
    let mut inside = false;
    for (i, a) in corners.iter().enumerate() {
        let b = corners[(i + 1) % corners.len()];
        if (a[1] > y) != (b[1] > y) && x < a[0] + (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]) {
            inside = !inside;
        }
    }
    inside
}

/// Brightness from 0 to 1, whatever the picture's own range (a few extremes don't count).
fn even_out(mut light: Vec<f32>) -> Vec<f32> {
    let mut sorted = light.clone();
    sorted.sort_by(f32::total_cmp);
    let (low, high) = (sorted[sorted.len() / 50], sorted[sorted.len() - 1 - sorted.len() / 50]);
    for v in &mut light {
        *v = ((*v - low) / (high - low).max(1.0)).clamp(0.0, 1.0);
    }
    light
}

/// Fills the icons and the printed names in from around them.
fn clean(img: &mut RgbImage, hide: &[[i64; 4]]) {
    let (w, h) = (img.width() as i64, img.height() as i64);
    let at = |x: i64, y: i64| (y * w + x) as usize;
    let mut gone = vec![false; (w * h) as usize];
    let near = |x: i64, y: i64, r: i64| ((y - r).max(0)..(y + r + 1).min(h)).flat_map(move |y| ((x - r).max(0)..(x + r + 1).min(w)).map(move |x| (x, y)));
    for y in 0..h {
        for x in 0..w {
            // the game prints names in white or gold with a black edge
            let [r, g, b] = img.get_pixel(x as u32, y as u32).0.map(|v| v as i32);
            let white = r.min(g).min(b) > 165 && r.max(g).max(b) - r.min(g).min(b) < 45;
            let gold = r > 170 && g > 130 && b < 110 && r - b > 90;
            if (white || gold) && near(x, y, 2).filter(|p| img.get_pixel(p.0 as u32, p.1 as u32).0.iter().all(|v| *v < 60)).count() >= 4 {
                near(x, y, 2).for_each(|p| gone[at(p.0, p.1)] = true);
            }
        }
    }
    for [l, t, r, b] in hide {
        for y in (*t).max(0)..(*b).min(h) {
            for x in (*l).max(0)..(*r).min(w) {
                gone[at(x, y)] = true;
            }
        }
    }
    // from the rims inwards, a ring at a time
    let mut left: Vec<(i64, i64)> = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).filter(|p| gone[at(p.0, p.1)]).collect();
    while !left.is_empty() {
        let ring: Vec<((i64, i64), image::Rgb<u8>)> = left
            .iter()
            .filter_map(|&(x, y)| {
                let (mut n, mut sum) = (0, [0u32; 3]);
                for p in near(x, y, 2).filter(|p| !gone[at(p.0, p.1)]) {
                    n += 1;
                    let c = img.get_pixel(p.0 as u32, p.1 as u32).0;
                    (0..3).for_each(|i| sum[i] += c[i] as u32);
                }
                (n > 0).then(|| ((x, y), image::Rgb(sum.map(|s| (s / n) as u8))))
            })
            .collect();
        if ring.is_empty() {
            return; // (nothing to go by)
        }
        for ((x, y), c) in ring {
            img.put_pixel(x as u32, y as u32, c);
            gone[at(x, y)] = false;
        }
        left.retain(|p| gone[at(p.0, p.1)]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name and an icon leave no trace; the ground beside them stays as it was.
    #[test]
    fn names_and_icons_go() {
        let ground = image::Rgb([90, 100, 80]);
        let mut img = RgbImage::from_pixel(60, 40, ground);
        for x in 10..30 {
            for y in 9..12 {
                img.put_pixel(x, y, image::Rgb(if y == 10 { [240, 240, 235] } else { [5, 5, 5] }));
            }
        }
        for (x, y) in (40..50).flat_map(|x| (20..30).map(move |y| (x, y))) {
            img.put_pixel(x, y, image::Rgb([200, 20, 20]));
        }
        img.put_pixel(5, 35, image::Rgb([250, 250, 250])); // snow: no black edge
        clean(&mut img, &[[40, 20, 50, 30], [-5, -5, 0, 0]]);
        assert_eq!(*img.get_pixel(20, 10), ground);
        assert_eq!(*img.get_pixel(45, 25), ground);
        assert_eq!(img.get_pixel(5, 35).0, [250; 3]);
    }

    #[test]
    fn inside_an_outline() {
        let l = [[0.0, 0.0], [10.0, 0.0], [10.0, 5.0], [5.0, 5.0], [5.0, 10.0], [0.0, 10.0]];
        assert!(within(&l, 2.0, 8.0) && within(&l, 8.0, 2.0));
        assert!(!within(&l, 8.0, 8.0) && !within(&l, -1.0, 2.0));
    }

    /// The committed list reads, and no two entries claim a map.
    #[test]
    fn the_list_is_sound() {
        let list: Vec<Entry> = serde_json::from_str(include_str!("../../map-images.json")).unwrap();
        let mut maps: Vec<u32> = list.iter().flat_map(|e| e.maps.clone()).collect();
        let n = maps.len();
        maps.sort_unstable();
        maps.dedup();
        assert_eq!((maps.len(), n), (26, 26));
        assert!(list.iter().all(|e| e.size[0] > 0.0 && e.size[1] > 0.0 && !e.images.is_empty()));
    }
}
