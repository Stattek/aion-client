//! Builds `<mapId>.nav` navmeshes from the server's geodata.
//!
//! `cargo run --release -p aion-nav --bin aion-nav-build -- --geo <server>/game-server/data/geo --out nav --map 210010000`

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use aion_nav::geo::{self, GeoMap, Models};
use aion_nav::{build, BuildParams, NavError, NavFile, TileMesh};
use anyhow::Context;
use clap::Parser;
use tracing::{info, warn};

#[derive(Debug, Parser)]
#[command(about = "Builds navmeshes for Aion maps from the Beyond Aion server's geodata")]
struct Args {
    /// The server's `game-server/data/geo` directory.
    #[arg(long, env = "AION_GEO")]
    geo: PathBuf,
    /// Output directory for `<mapId>.nav`.
    #[arg(long, default_value = "nav")]
    out: PathBuf,
    /// Map ids to build (repeatable).
    #[arg(long = "map")]
    maps: Vec<u32>,
    /// Build every map that has geodata.
    #[arg(long)]
    all: bool,
    /// Also write `<mapId>.obj` of the navmesh polygons here, for viewing in Blender/MeshLab.
    #[arg(long)]
    obj: Option<PathBuf>,
    /// Skip maps whose `.nav` already exists.
    #[arg(long)]
    skip_existing: bool,
    /// Only write `doors.txt` (the boxes of every door mesh, by map and door id) for all maps
    /// with geodata; no navmesh is built.
    #[arg(long)]
    doors: bool,
    /// Only write `shields.txt` (the triangles of every fortress shield mesh, by map) for all
    /// maps with geodata; no navmesh is built.
    #[arg(long)]
    shields: bool,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,rerecast=error".into()))
        .with_target(false)
        .init();
    let args = Args::parse();
    let maps = if args.all || args.doors || args.shields { geo::map_ids(&args.geo)? } else { args.maps.clone() };
    anyhow::ensure!(!maps.is_empty(), "nothing to build: pass --map <id> or --all");

    let started = Instant::now();
    let models = Models::load(&args.geo).context("loading models.mesh")?;
    info!(models = models.by_name.len(), ms = started.elapsed().as_millis() as u64, "models loaded");
    if args.doors {
        let mut out = Vec::new();
        for map_id in maps {
            if !args.geo.join(format!("{map_id}.geo")).is_file() {
                continue; // terrain only
            }
            // unreadable geodata must not replace the file with one that lacks the map
            let map = GeoMap::load_instances(&args.geo, map_id, &models)?;
            let boxes = aion_nav::doors::door_boxes(&map.doors);
            if !boxes.is_empty() {
                info!(map_id, doors = boxes.len(), meshes = map.doors.len(), "doors");
                out.push((map_id, boxes));
            }
        }
        let path = aion_nav::doors::write_doors(&args.out, &out)?;
        info!(maps = out.len(), doors = out.iter().map(|(_, d)| d.len()).sum::<usize>(), "wrote {}", path.display());
        return Ok(());
    }
    if args.shields {
        let mut out = Vec::new();
        for map_id in maps {
            if !args.geo.join(format!("{map_id}.geo")).is_file() {
                continue; // terrain only
            }
            // unreadable geodata must not replace the file with one that lacks the map
            let map = GeoMap::load_instances(&args.geo, map_id, &models)?;
            if !map.shields.is_empty() {
                info!(map_id, shields = map.shields.len(), triangles = map.shields.iter().map(|s| s.triangles.len()).sum::<usize>(), "shields");
                out.push((map_id, map.shields));
            }
        }
        let path = aion_nav::shields::write_shields(&args.out, &out)?;
        info!(maps = out.len(), shields = out.iter().map(|(_, s)| s.len()).sum::<usize>(), "wrote {}", path.display());
        return Ok(());
    }
    let params = BuildParams::default();
    for map_id in maps {
        if args.skip_existing && NavFile::path(&args.out, map_id).is_file() {
            continue;
        }
        let t = Instant::now();
        let map = match GeoMap::load(&args.geo, map_id, &models) {
            Ok(m) => m,
            Err(e @ NavError::NoGeo(_)) => {
                warn!(map_id, "skipped: {e}");
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let (grid, tiles) = build::build_map(&map, &params)?;
        let file = NavFile::new(map_id, params, grid, &tiles);
        let path = file.write(&args.out)?;
        let polygons: usize = tiles.iter().map(|(_, t)| t.polygons.len()).sum();
        info!(
            map_id,
            instances = map.instances.len(),
            skipped_despawnable = map.despawnable,
            missing_models = map.missing_models,
            terrain = map.terrain.is_some(),
            tiles = tiles.len(),
            grid = grid.tiles_x * grid.tiles_y,
            polygons,
            secs = t.elapsed().as_secs_f32(),
            "built {}",
            path.display()
        );
        if let Some(dir) = &args.obj {
            write_obj(dir, map_id, &tiles)?;
        }
    }
    Ok(())
}

/// Polygons as OBJ faces, z-up converted to the y-up most viewers expect.
fn write_obj(dir: &Path, map_id: u32, tiles: &[((u32, u32), TileMesh)]) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{map_id}.obj"));
    let mut w = std::io::BufWriter::new(std::fs::File::create(&path)?);
    let mut base = 1;
    for ((tx, ty), t) in tiles {
        writeln!(w, "o tile_{tx}_{ty}")?;
        for v in &t.vertices {
            writeln!(w, "v {} {} {}", v[0], v[2], -v[1])?;
        }
        for p in &t.polygons {
            write!(w, "f")?;
            for &i in p {
                write!(w, " {}", base + i as usize)?;
            }
            writeln!(w)?;
        }
        base += t.vertices.len();
    }
    info!("wrote {}", path.display());
    Ok(())
}
