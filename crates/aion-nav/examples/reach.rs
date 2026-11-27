//! Which NPC spawns of a map a walker can reach from a point: reads the server's spawn file and
//! the NPC templates, and prints every spawn with no path from the start, by name.
//! `cargo run --release -p aion-nav --example reach -- nav/120010000.nav 1198.1 1587.4 214.3 \
//!   <static_data>/spawns/Npcs/120010000_Pandaemonium.xml <static_data>/npcs/npc_templates.xml`

use std::collections::HashMap;

use aion_nav::{NavFile, NavMap};

fn attr<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let key = format!(" {name}=\"");
    let i = line.find(&key)? + key.len();
    Some(&line[i..i + line[i..].find('"')?])
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    anyhow::ensure!(args.len() == 6, "usage: reach <file.nav> x y z <spawns.xml> <npc_templates.xml>");
    let nav = NavMap::new(NavFile::read(std::path::Path::new(&args[0]))?);
    nav.load_all();
    let from: Vec<f32> = args[1..4].iter().map(|a| a.parse()).collect::<Result<_, _>>()?;
    let from = [from[0], from[1], from[2]];
    let mut names = HashMap::new();
    for line in std::fs::read_to_string(&args[5])?.lines().filter(|l| l.contains("<npc_template ")) {
        if let (Some(id), Some(name)) = (attr(line, "npc_id"), attr(line, "name")) {
            names.insert(id.to_string(), (name.to_string(), attr(line, "type").unwrap_or("").to_string()));
        }
    }
    let (mut npc, mut ok, mut off) = (String::new(), 0, 0);
    let mut missing = Vec::new();
    for line in std::fs::read_to_string(&args[4])?.lines() {
        if line.contains("<spawn ") {
            npc = attr(line, "npc_id").unwrap_or("").to_string();
        }
        let (Some(x), Some(y), Some(z)) = (attr(line, "x"), attr(line, "y"), attr(line, "z")) else { continue };
        let p = [x.parse::<f32>()?, y.parse::<f32>()?, z.parse::<f32>()?];
        if nav.snap(p).is_none() {
            off += 1;
            continue;
        }
        if nav.find_path(from, p).is_some() {
            ok += 1;
        } else {
            let (name, kind) = names.get(&npc).cloned().unwrap_or_default();
            missing.push((npc.clone(), name, kind, p));
        }
    }
    println!("{ok} spawns reachable, {} not, {off} off the navmesh", missing.len());
    for (id, name, kind, p) in &missing {
        println!("  {id} {name} ({kind}) at {:.1} {:.1} {:.1}", p[0], p[1], p[2]);
    }
    Ok(())
}
