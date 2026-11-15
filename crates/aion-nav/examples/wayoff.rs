//! The way off the piece of navmesh `x y z` stands on (`NavMap::find_way_off`), as a Daeva
//! gliding up to `drop` m down and `gap` m across (default 200 and 60), and whether the piece
//! leads nowhere (`NavMap::confined`):
//! `cargo run --release -p aion-nav --example wayoff -- nav/210020000.nav x y z [drop gap]`

use aion_nav::query::path_len;
use aion_nav::{LeapLimits, NavFile, NavMap};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    anyhow::ensure!(args.len() == 4 || args.len() == 6, "usage: wayoff <file.nav> x y z [drop gap]");
    let v: Vec<f32> = args[1..].iter().map(|a| a.parse()).collect::<Result<_, _>>()?;
    let nav = NavMap::new(NavFile::read(std::path::Path::new(&args[0]))?);
    let from = [v[0], v[1], v[2]];
    let glide = (v.get(3).copied().unwrap_or(200.0), v.get(4).copied().unwrap_or(60.0));
    println!("snap {:?}", nav.snap(from));
    let t = std::time::Instant::now();
    println!("confined (100 m): {} ({:?})", nav.confined(from, 100.0), t.elapsed());
    for (who, limits) in [("on foot", LeapLimits::default()), ("gliding", LeapLimits { glide: Some(glide), ..Default::default() })] {
        let t = std::time::Instant::now();
        match nav.find_way_off(from, &limits) {
            Some((p, leap)) => println!("{who}: {leap:?} after {:.0} m, lands confined: {}, found in {:?}", path_len(from, &p), nav.confined(leap.to, 100.0), t.elapsed()),
            None => println!("{who}: no way off ({:?})", t.elapsed()),
        }
    }
    Ok(())
}
