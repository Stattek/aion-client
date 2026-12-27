//! The parts of a map no walk joins, by the NPCs standing on them, and the shafts between them: a
//! round hole in one part's floor straight above ground of another, as lifts run in.
//! `cargo run --release -p aion-nav --example islands -- nav/110010000.nav <spawns.xml> <npc_templates.xml>`

use std::collections::HashMap;

use aion_nav::{NavFile, NavMap};

fn attr<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let key = format!(" {name}=\"");
    let i = line.find(&key)? + key.len();
    Some(&line[i..i + line[i..].find('"')?])
}

/// The hole around (x, y) at height z: ground 6 m away on at least 10 of 12 sides, none within 2 m.
fn hole(nav: &NavMap, x: f32, y: f32, z: f32) -> bool {
    let ground = |x: f32, y: f32| nav.snap([x, y, z]).is_some_and(|p| (p[0] - x).hypot(p[1] - y) < 0.6 && (p[2] - z).abs() < 2.5);
    if [(0.0, 0.0), (2.0, 0.0), (-2.0, 0.0), (0.0, 2.0), (0.0, -2.0)].iter().any(|(dx, dy)| ground(x + dx, y + dy)) {
        return false;
    }
    (0..12).filter(|i| { let a = *i as f32 * std::f32::consts::TAU / 12.0; ground(x + 6.5 * a.cos(), y + 6.5 * a.sin()) }).count() >= 10
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    anyhow::ensure!(args.len() == 3, "usage: islands <file.nav> <spawns.xml> <npc_templates.xml>");
    let nav = NavMap::new(NavFile::read(std::path::Path::new(&args[0]))?);
    nav.load_all();
    let mut names = HashMap::new();
    for line in std::fs::read_to_string(&args[2])?.lines().filter(|l| l.contains("<npc_template ")) {
        if let (Some(id), Some(name)) = (attr(line, "npc_id"), attr(line, "name")) {
            names.insert(id.to_string(), name.to_string());
        }
    }
    let mut npc = String::new();
    let mut parts: Vec<([f32; 3], Vec<(String, [f32; 3])>)> = Vec::new();
    let mut seen: Vec<[f32; 3]> = Vec::new();
    for line in std::fs::read_to_string(&args[1])?.lines() {
        if line.contains("<spawn ") {
            npc = attr(line, "npc_id").unwrap_or("").to_string();
        }
        let (Some(x), Some(y), Some(z)) = (attr(line, "x"), attr(line, "y"), attr(line, "z")) else { continue };
        let Some(p) = nav.snap([x.parse()?, y.parse()?, z.parse()?]) else { continue };
        // one spawn per 15 m says enough
        if seen.iter().any(|q| (q[0] - p[0]).hypot(q[1] - p[1]) < 15.0 && (q[2] - p[2]).abs() < 3.0) {
            continue;
        }
        seen.push(p);
        let name = names.get(&npc).cloned().unwrap_or_else(|| npc.clone());
        parts.sort_by_key(|(_, n)| std::cmp::Reverse(n.len()));
        match parts.iter_mut().take(40).find(|(q, _)| nav.find_path(*q, p).is_some()) {
            Some((_, n)) => n.push((name, p)),
            None => parts.push((p, vec![(name, p)])),
        }
    }
    parts.sort_by_key(|(_, n)| std::cmp::Reverse(n.len()));
    println!("{} parts, sizes {:?}", parts.len(), parts.iter().map(|(_, n)| n.len()).take(20).collect::<Vec<_>>());
    // holes within 40 m of the NPCs of each cut-off part (the small ones: a whole second half of a map
    // takes hours), on their level or above them
    let mut found: Vec<[f32; 4]> = Vec::new();
    let mut looked = std::collections::HashSet::new();
    for (_, p) in parts.iter().skip(1).filter(|(_, n)| (2..=60).contains(&n.len())).flat_map(|(_, n)| n) {
        for (iy, ix) in (-20..=20).flat_map(|iy| (-20..=20).map(move |ix| (iy, ix))) {
            let (cx, cy) = ((p[0] / 2.0).round() as i32 + ix, (p[1] / 2.0).round() as i32 + iy);
            if !looked.insert((cx, cy, (p[2] / 4.0) as i32)) {
                continue;
            }
            let (x, y) = (cx as f32 * 2.0, cy as f32 * 2.0);
            // floors beside this spot, from our level up
            let mut floors: Vec<f32> = Vec::new();
            for k in 0..100 {
                if let Some(z) = nav.ground_z(x + 6.5, y, p[2] + k as f32 * 2.5) {
                    if z > p[2] - 3.0 && !floors.iter().any(|f| (f - z).abs() < 2.0) {
                        floors.push(z);
                    }
                }
            }
            for z in floors {
                if found.iter().any(|f| (f[0] - x).hypot(f[1] - y) < 8.0 && (f[2] - z).abs() < 6.0) || !hole(&nav, x, y, z) {
                    continue;
                }
                let low = (4..100).find_map(|k| nav.ground_z(x, y, z - 2.5 * k as f32).filter(|l| *l < z - 10.0));
                if let Some(low) = low.filter(|l| nav.find_path([x + 6.5, y, z], [x, y, *l]).is_none()) {
                    println!("shaft x {x:.0} y {y:.0} from {low:.1} up to {z:.1}");
                    found.push([x, y, z, low]);
                }
            }
        }
    }
    for (_, npcs) in parts.iter().skip(1).filter(|(_, n)| n.len() >= 2).take(15) {
        let c = npcs[0].1;
        println!("  part of {} at {:.0} {:.0} {:.0}: {}", npcs.len(), c[0], c[1], c[2], npcs.iter().take(6).map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", "));
    }
    Ok(())
}
