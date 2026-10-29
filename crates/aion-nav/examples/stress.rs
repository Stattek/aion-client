//! Random path queries on a navmesh, to find queries that hang or eat memory:
//! `cargo run --release -p aion-nav --example stress -- nav/210010000.nav [queries] [seed]`
//! Each query is printed before it runs, so the last line names the one that hung.

use std::io::Write;
use std::time::Instant;

use aion_nav::{NavFile, NavMap};

/// Small deterministic generator (no extra dependency).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
}

fn rss_mb() -> u64 {
    std::fs::read_to_string("/proc/self/statm").ok().and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok()).unwrap_or(0) * 4096 / 1_000_000
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    anyhow::ensure!(!args.is_empty(), "usage: stress <file.nav> [queries] [seed]");
    let queries: usize = args.get(1).map(|v| v.parse()).transpose()?.unwrap_or(2000);
    let mut rng = Lcg(args.get(2).map(|v| v.parse()).transpose()?.unwrap_or(1));
    let nav = NavMap::new(NavFile::read(std::path::Path::new(&args[0]))?);
    nav.load_all();
    println!("loaded {} tiles, {} MB", nav.loaded_tiles(), rss_mb());
    // points on the mesh (random x, y over the map, a few heights tried) and some off it
    let mut on_mesh = Vec::new();
    while on_mesh.len() < 400 {
        let (x, y) = (rng.next() * 3000.0, rng.next() * 3000.0);
        if let Some(p) = (0..12).find_map(|i| nav.snap([x, y, i as f32 * 50.0])) {
            on_mesh.push(p);
        }
    }
    let mut slowest = 0.0f32;
    for q in 0..queries {
        let a = on_mesh[(rng.next() * on_mesh.len() as f32) as usize % on_mesh.len()];
        let mut b = on_mesh[(rng.next() * on_mesh.len() as f32) as usize % on_mesh.len()];
        if q % 3 == 0 {
            // detour-like waypoint: 25-40 m beside a point, maybe off the mesh
            b = [a[0] + (rng.next() - 0.5) * 80.0, a[1] + (rng.next() - 0.5) * 80.0, a[2]];
        }
        print!("{q} {a:?} -> {b:?} ... ");
        std::io::stdout().flush()?;
        let t = Instant::now();
        let r = nav.find_path(a, b).map(|p| p.len());
        let s = t.elapsed().as_secs_f32();
        slowest = slowest.max(s);
        println!("{r:?} {:.3}s {} MB", s, rss_mb());
    }
    println!("done: slowest {slowest:.3}s, {} MB", rss_mb());
    Ok(())
}
