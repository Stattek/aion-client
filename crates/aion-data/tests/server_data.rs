//! Checks against the real server data. Set `AION_STATIC_DATA` to `game-server/data/static_data`;
//! the test is skipped when it is unset.

use std::path::PathBuf;

use aion_data::{Activation, BodyType, GameData};

#[test]
fn starting_skills_and_hit_times() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let data = GameData::load(&dir).unwrap();

    let ferocious = data.skills.get(2864).expect("Ferocious Strike");
    assert_eq!(ferocious.name, "Ferocious Strike");
    assert_eq!(ferocious.activation, Activation::Active);
    assert!(ferocious.is_offensive());
    assert_eq!(ferocious.chain.as_ref().unwrap().category, "W_CHAINA_1TH_1");
    assert_eq!(ferocious.weapons.as_ref().unwrap().len(), 6);
    // chainatk2, 1hand: min 0.8 s at speed 100
    assert_eq!(data.skill_hit_times(ferocious, BodyType::ElyosMale, "1hand", 1.0, 1.0), Some((800, 800)));

    let robust = data.skills.get(2877).unwrap();
    assert_eq!(robust.chain.as_ref().unwrap().precategory.as_deref(), Some("W_CHAINA_1TH_1"));
    assert_eq!(robust.chain.as_ref().unwrap().time_ms, 3000);

    let flame_bolt = data.skills.get(1282).unwrap();
    assert_eq!(flame_bolt.cast_ms, 2000);
    assert_eq!(flame_bolt.mp_cost, 19);
    assert_eq!(flame_bolt.range, Some(25.0));
    // pointfire, book: 0.4 s + 15 m / 30 m/s ammo flight
    assert_eq!(data.skill_hit_times(flame_bolt, BodyType::ElyosMale, "book", 1.0, 15.0), Some((900, 400)));

    let stealth = data.skills.get(3222).unwrap();
    assert_eq!(stealth.unsupported_condition.as_deref(), Some("combatcheck"));
}
