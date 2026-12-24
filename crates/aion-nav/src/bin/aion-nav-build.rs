//! Builds what the bots need to find their way from the server's geodata: `<mapId>.nav` navmeshes, `doors.txt`
//! and `shields.txt`. `make nav`, or from the repo root:
//!
//! `cargo run --release -p aion-nav --bin aion-nav-build` (missing navmeshes; `--map 210010000`: that one again)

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
    #[arg(long, env = "AION_GEO", default_value = "aion-server/game-server/data/geo")]
    geo: PathBuf,
    /// Output directory.
    #[arg(long, default_value = "nav")]
    out: PathBuf,
    /// Build only these maps' navmeshes, also when they exist (repeatable); default: every map
    /// with geodata whose `.nav` is missing.
    #[arg(long = "map")]
    maps: Vec<u32>,
    /// Build the navmeshes that exist again too.
    #[arg(long)]
    rebuild: bool,
    /// Also write `<mapId>.obj` of the navmesh polygons here, for viewing in Blender/MeshLab.
    #[arg(long)]
    obj: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,rerecast=error".into()))
        .with_target(false)
        .init();
    let args = Args::parse();
    let all = geo::map_ids(&args.geo).with_context(|| format!("no geodata in {}", args.geo.display()))?;
    anyhow::ensure!(!all.is_empty(), "no geodata in {}", args.geo.display());

    let started = Instant::now();
    let models = Models::load(&args.geo).context("loading models.mesh")?;
    info!(models = models.by_name.len(), ms = started.elapsed().as_millis() as u64, "models loaded");
    write_doors_and_shields(&args, &all, &models)?;

    // maps asked for by id are built again
    let again = args.rebuild || !args.maps.is_empty();
    let maps = if args.maps.is_empty() { all } else { args.maps.clone() };
    let params = BuildParams::default();
    for map_id in maps {
        if !again && NavFile::path(&args.out, map_id).is_file() {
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

/// `doors.txt` (the boxes of every door mesh, by map and door id) and `shields.txt` (the triangles of every
/// fortress shield mesh, by map), always for all maps: it takes seconds.
fn write_doors_and_shields(args: &Args, maps: &[u32], models: &Models) -> anyhow::Result<()> {
    let (mut doors, mut shields) = (Vec::new(), Vec::new());
    for &map_id in maps {
        if !args.geo.join(format!("{map_id}.geo")).is_file() {
            continue; // terrain only
        }
        // unreadable geodata must not replace the files with ones that lack the map
        let map = GeoMap::load_instances(&args.geo, map_id, models)?;
        let boxes = aion_nav::doors::door_boxes(&map.doors);
        if !boxes.is_empty() {
            doors.push((map_id, boxes));
        }
        if !map.shields.is_empty() {
            shields.push((map_id, map.shields));
        }
    }
    let path = aion_nav::doors::write_doors(&args.out, &doors)?;
    info!(maps = doors.len(), doors = doors.iter().map(|(_, d)| d.len()).sum::<usize>(), "wrote {}", path.display());
    let path = aion_nav::shields::write_shields(&args.out, &shields)?;
    info!(maps = shields.len(), shields = shields.iter().map(|(_, s)| s.len()).sum::<usize>(), "wrote {}", path.display());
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
