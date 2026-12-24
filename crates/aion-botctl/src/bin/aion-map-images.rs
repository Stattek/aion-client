//! Turns pictures of the game's maps into the grids the World tab draws in ASCII: `aion-map-images`
//! reads `map-images.json` and writes `maps/<map id>.map` (`<map id>-<layer>.map` for Reshanta).
//!
//! A picture that is already in `maps/images` is used as it is; only the missing ones are downloaded.
//!
//! Only the map itself is kept: the crop leaves out window frames, and icons (`hide`) and printed
//! names are filled in from what is around them.

use std::path::{Path, PathBuf};
use std::process::Command;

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
    /// Leave out the maps whose pictures are missing instead of downloading them.
    #[arg(long)]
    no_download: bool,
}

/// The picture of one place.
#[derive(Debug, Deserialize)]
struct Entry {
    /// The maps that look like this.
    maps: Vec<u32>,
    name: String,
    /// `lower`, `core` or `upper`, on a map whose layers have pictures of their own.
    layer: Option<String>,
    image: Picture,
    /// Game coordinates of the crop's north-west corner (x, y), and its meters south and east.
    north_west: [f32; 2],
    size: [f32; 2],
    /// Degrees to turn the picture clockwise to have north up: 0, 90, 180 or 270. `size` is of the turned one.
    #[serde(default)]
    turned: u32,
    /// Islands in a blue sky: only the red counts for the brightness, which the sky has next to none of.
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
        let picture = args.images.join(&e.image.file);
        if !picture.is_file() {
            let got = if args.no_download { Err(anyhow::anyhow!("not downloaded")) } else { download(&e.image.source, &picture) };
            if let Err(why) = got {
                println!("{}: no {} (from {}): {why:#}", e.name, picture.display(), e.image.source);
                missing += 1;
                continue;
            }
            println!("{}: downloaded {}", e.name, picture.display());
        }
        let grid = convert(e, &args.images).with_context(|| e.name.clone())?;
        for map in &e.maps {
            let to = args.out.join(format!("{map}{}.map", e.layer.as_ref().map_or(String::new(), |l| format!("-{l}"))));
            std::fs::write(&to, &grid).with_context(|| format!("writing {}", to.display()))?;
        }
        println!("{}: {:?}", e.name, e.maps);
    }
    println!("{} of {} done", list.len() - missing, list.len());
    Ok(())
}

/// Fetches a picture with `curl`. Only a whole one that reads as what its name says is kept.
fn download(source: &str, to: &Path) -> anyhow::Result<()> {
    let got = Command::new("curl")
        .args(["--fail", "--silent", "--show-error", "--location", "--proto", "=https", "--max-time", "60", "--", source])
        .output()
        .context("running curl")?;
    ensure!(got.status.success(), "{}", String::from_utf8_lossy(&got.stderr).trim());
    keep(&got.stdout, to)
}

fn keep(picture: &[u8], to: &Path) -> anyhow::Result<()> {
    image::load_from_memory_with_format(picture, image::ImageFormat::from_path(to)?).context("not the picture expected")?;
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let part = to.with_extension("part");
    std::fs::write(&part, picture)?;
    std::fs::rename(&part, to)?;
    Ok(())
}

/// A line of text (corner x and y, meters per cell, rows, columns), then four bytes per cell, row
/// by row: the brightness, evened out, and the picture's own red, green and blue.
fn convert(e: &Entry, images: &Path) -> anyhow::Result<Vec<u8>> {
    let p = &e.image;
    let mut img = on_black(&image::open(images.join(&p.file))?);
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
    img = match e.turned {
        0 => img,
        90 => image::imageops::rotate90(&img),
        180 => image::imageops::rotate180(&img),
        270 => image::imageops::rotate270(&img),
        other => anyhow::bail!("turned: {other} is not a quarter turn"),
    };
    let cell = (e.size[1] / img.width() as f32).max(e.size[0].max(e.size[1]) / CELLS);
    let (rows, cols) = ((e.size[0] / cell).round() as u32, (e.size[1] / cell).round() as u32);
    let small = image::imageops::resize(&img, cols, rows, image::imageops::FilterType::Triangle);
    let weights = if e.blue_sky { [1.0, 0.0, 0.0] } else { [0.3, 0.59, 0.11] };
    let mut light: Vec<f32> = small.pixels().map(|p| weights.iter().zip(p.0).map(|(w, v)| w * v as f32).sum()).collect();
    if e.blue_sky {
        // the sky's glow is smooth and wide: what stands out of it stays
        let sky = glow(&light, cols as usize, cols as usize / 16);
        light.iter_mut().zip(sky).for_each(|(l, s)| *l -= s);
    }
    let light = even_out(light);
    let mut out = format!("{} {} {cell} {rows} {cols}\n", e.north_west[0], e.north_west[1]).into_bytes();
    for (l, p) in light.iter().zip(small.pixels()) {
        out.push((l * 255.0).round() as u8);
        out.extend(p.0);
    }
    Ok(out)
}

/// The picture with black, which is no ground, wherever one sees through it.
fn on_black(img: &image::DynamicImage) -> RgbImage {
    let img = img.to_rgba8();
    RgbImage::from_fn(img.width(), img.height(), |x, y| {
        let [r, g, b, a] = img.get_pixel(x, y).0;
        image::Rgb([r, g, b].map(|v| (v as u32 * a as u32 / 255) as u8))
    })
}

/// The brightness without anything narrower than `2 * r` cells: the least around each cell, then
/// the most of those.
fn glow(light: &[f32], cols: usize, r: usize) -> Vec<f32> {
    let rows = light.len() / cols;
    // over a window along the rows, then along the columns
    let around = |from: &[f32], pick: fn(f32, f32) -> f32| {
        let mut across = from.to_vec();
        for (i, v) in across.iter_mut().enumerate() {
            let (y, x) = (i / cols, i % cols);
            *v = (x.saturating_sub(r)..=(x + r).min(cols - 1)).map(|x| from[y * cols + x]).reduce(pick).unwrap_or(*v);
        }
        let mut all = across.clone();
        for (i, v) in all.iter_mut().enumerate() {
            let (y, x) = (i / cols, i % cols);
            *v = (y.saturating_sub(r)..=(y + r).min(rows - 1)).map(|y| across[y * cols + x]).reduce(pick).unwrap_or(*v);
        }
        all
    };
    around(&around(light, f32::min), f32::max)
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
    // (what was cut away is black, and says nothing about the rest)
    let mut sorted: Vec<f32> = light.iter().copied().filter(|v| *v > 0.0).collect();
    if sorted.is_empty() {
        return light;
    }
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

    /// A glow over half the sky is found whole, the island in it is not part of it.
    #[test]
    fn the_glow_of_the_sky() {
        let sky = |i: usize| if i % 40 < 20 { 10.0 } else { 50.0 };
        let light: Vec<f32> = (0..1600).map(|i| if (28..32).contains(&(i % 40)) && (18..22).contains(&(i / 40)) { 200.0 } else { sky(i) }).collect();
        assert_eq!(glow(&light, 40, 4), (0..1600).map(sky).collect::<Vec<_>>());
    }

    /// What one sees through counts as cut away, whatever color it has.
    #[test]
    fn see_through_is_black() {
        let img = image::RgbaImage::from_fn(2, 1, |x, _| image::Rgba([255, 200, 100, if x == 0 { 0 } else { 255 }]));
        let img = on_black(&img.into());
        assert_eq!((img.get_pixel(0, 0).0, img.get_pixel(1, 0).0), ([0; 3], [255, 200, 100]));
    }

    #[test]
    fn inside_an_outline() {
        let l = [[0.0, 0.0], [10.0, 0.0], [10.0, 5.0], [5.0, 5.0], [5.0, 10.0], [0.0, 10.0]];
        assert!(within(&l, 2.0, 8.0) && within(&l, 8.0, 2.0));
        assert!(!within(&l, 8.0, 8.0) && !within(&l, -1.0, 2.0));
    }

    /// An error page or half a picture is not kept.
    #[test]
    fn only_whole_pictures() {
        let dir = std::env::temp_dir().join(format!("aion-map-images-{}", std::process::id()));
        let to = dir.join("images").join("a.png");
        let mut png = std::io::Cursor::new(Vec::new());
        RgbImage::from_pixel(40, 40, image::Rgb([1, 2, 3])).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png = png.into_inner();
        assert!(keep(b"<html>not found</html>", &to).is_err() && keep(&png[..png.len() / 2], &to).is_err());
        assert!(!to.exists());
        keep(&png, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), png);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The committed list reads, and no two entries claim a map.
    #[test]
    fn the_list_is_sound() {
        let list: Vec<Entry> = serde_json::from_str(include_str!("../../map-images.json")).unwrap();
        let mut maps: Vec<(u32, Option<&str>)> = list.iter().flat_map(|e| e.maps.iter().map(|m| (*m, e.layer.as_deref()))).collect();
        let n = maps.len();
        maps.sort_unstable();
        maps.dedup();
        assert_eq!((maps.len(), n), (84, 84));
        assert!(list.iter().all(|e| e.image.source.starts_with("https://") && e.size[0] > 0.0 && e.size[1] > 0.0));
    }
}
