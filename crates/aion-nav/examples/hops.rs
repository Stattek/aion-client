//! Finds where a straight line stops being walkable: paths between points every `step` meters.
//! `cargo run --release -p aion-nav --example hops -- nav/210010000.nav x y z x y z [step]`

use aion_nav::{NavFile, NavMap};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let v: Vec<f32> = args[1..7].iter().map(|a| a.parse()).collect::<Result<_, _>>()?;
    let step: f32 = args.get(7).map(|s| s.parse()).transpose()?.unwrap_or(20.0);
    let nav = NavMap::new(NavFile::read(std::path::Path::new(&args[0]))?);
    let (a, b) = ([v[0], v[1], v[2]], [v[3], v[4], v[5]]);
    let len = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
    let n = (len / step).ceil() as usize;
    let mut prev: Option<[f32; 3]> = nav.snap(a);
    for i in 1..=n {
        let t = i as f32 / n as f32;
        let p = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
        let z = nav.ground_z(p[0], p[1], p[2] + 50.0).or_else(|| nav.snap(p).map(|s| s[2]));
        let Some(z) = z else {
            println!("{:>4.0} m  ({:.0},{:.0}) off mesh", t * len, p[0], p[1]);
            continue;
        };
        let here = [p[0], p[1], z];
        let ok = prev.and_then(|q| nav.find_path(q, here)).is_some();
        println!("{:>4.0} m  ({:.0},{:.0},{:.1}) {}", t * len, p[0], p[1], z, if ok { "ok" } else { "NO PATH from previous" });
        prev = Some(here);
    }
    Ok(())
}
