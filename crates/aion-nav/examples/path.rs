//! Path query on a built navmesh: `cargo run --release -p aion-nav --example path -- nav/210010000.nav x y z x y z`

use aion_nav::query::path_len;
use aion_nav::{NavFile, NavMap};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    anyhow::ensure!(args.len() == 7, "usage: path <file.nav> x y z x y z");
    let v: Vec<f32> = args[1..].iter().map(|a| a.parse()).collect::<Result<_, _>>()?;
    let nav = NavMap::new(NavFile::read(std::path::Path::new(&args[0]))?);
    let (from, to) = ([v[0], v[1], v[2]], [v[3], v[4], v[5]]);
    if std::env::var_os("FULL").is_some() {
        // the whole map, not just the tiles around the two points
        let t = std::time::Instant::now();
        nav.ensure_tiles([-1e5, -1e5], [1e5, 1e5]);
        println!("loaded {} tiles in {:?}", nav.loaded_tiles(), t.elapsed());
    }
    println!("snap from {:?} to {:?}", nav.snap(from), nav.snap(to));
    println!("ceiling over from {:?}, over to {:?}", nav.ceiling(from), nav.ceiling(to));
    match nav.find_path(from, to) {
        Some(p) => println!("{} corners, {:.0} m: {p:?}", p.len(), path_len(from, &p)),
        None => {
            println!("no path ({} tiles loaded)", nav.loaded_tiles());
            // a jump, drop or glide (GLIDE=1: as a Daeva) that gets there
            let glide = std::env::var_os("GLIDE").is_some().then_some((45.0, 16.0));
            let t = std::time::Instant::now();
            match nav.find_leap(from, to, &aion_nav::LeapLimits { glide, ..Default::default() }) {
                Some((p, leap)) => println!("leap {:?} after {} corners, {:.0} m, found in {:?}", leap, p.len(), path_len(from, &p), t.elapsed()),
                None => println!("no leap either ({:?})", t.elapsed()),
            }
        }
    }
    Ok(())
}
