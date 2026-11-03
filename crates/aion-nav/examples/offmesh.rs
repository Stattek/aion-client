//! Which positions are off the navmesh, and the ground nearest to them: reads `map x y z` lines
//! (e.g. bots' last positions from a log) and prints, per line, `on` or `OFF` with
//! [`NavMap::nearest_ground`]:
//! `cargo run --release -p aion-nav --example offmesh -- nav < positions.txt`

use std::collections::HashMap;
use std::io::BufRead;
use std::path::Path;

use aion_nav::{NavFile, NavMap};

fn main() -> anyhow::Result<()> {
    let dir = std::env::args().nth(1).unwrap_or_else(|| "nav".into());
    let mut maps: HashMap<String, NavMap> = HashMap::new();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let f: Vec<&str> = line.split_whitespace().collect();
        let [map, x, y, z] = f[..] else {
            eprintln!("skipped: {line}");
            continue;
        };
        let p = [x.parse()?, y.parse()?, z.parse()?];
        if !maps.contains_key(map) {
            maps.insert(map.to_string(), NavMap::new(NavFile::read(&Path::new(&dir).join(format!("{map}.nav")))?));
        }
        let nav = &maps[map];
        match nav.snap(p) {
            Some(_) => println!("{line} on"),
            None => match nav.nearest_ground(p) {
                Some(g) => println!("{line} OFF ground={g:?} dz={:+.1}", g[2] - p[2]),
                None => println!("{line} OFF no ground within range"),
            },
        }
    }
    Ok(())
}
