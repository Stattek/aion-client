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

#[test]
fn poeta_quests() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let started = std::time::Instant::now();
    let q = aion_data::QuestData::load(&dir).unwrap();
    eprintln!("quests={} spawned npcs={} npcs={} zones={} in {:?}", q.quests.len(), q.spawns.len(), q.npcs.len(), q.zones.len(), started.elapsed());

    // campaign: Java handler
    let m = q.get(1001).unwrap();
    assert!(m.is_campaign());
    assert_eq!(m.script.kind, "java");
    assert_eq!(m.script.talk_npcs, vec![203071, 203067]);
    assert_eq!(m.script.kill_npcs, vec![210670]);
    assert_eq!(m.collect, vec![(182200001, 3)]);
    assert_eq!(m.selectable_rewards, 3);
    eprintln!("1001 npc_vars {:?}", m.script.npc_vars);
    eprintln!("1002 {:?}", q.get(1002).unwrap().script);
    // which button applies at which var: Daminu's SETPRO6 hands in at 14 (SETPRO5 re-enters Karamatis)
    let b = &q.get(1002).unwrap().script.button_vars;
    assert!(b.contains(&(730008, 10005, vec![14])), "{b:?}");
    assert!(b.contains(&(730007, 10001, vec![1])), "{b:?}");
    // 2002: kills count at vars 3..10; at var 14 the handler wants object 203538 (changeQuestStep(env, 14, 15))
    let rae = &q.get(2002).unwrap().script;
    assert_eq!(rae.kill_vars, vec![(3, 10)]);
    assert!(rae.npc_vars.iter().any(|(n, v)| *n == 203538 && v.contains(&14)), "{:?}", rae.npc_vars);
    // hand-ins named in the REWARD branch: 2006 at Ulgorn, 1004 at Kalio
    assert_eq!(q.get(2006).unwrap().script.reward_npcs, vec![203516]);
    assert_eq!(q.get(1004).unwrap().script.reward_npcs, vec![203067]);
    // class choice buttons of the Ascension quests
    let ely = &q.get(1006).unwrap().script.class_buttons;
    assert!(ely.contains(&(10004, "GLADIATOR".into())) && ely.contains(&(10014, "RIDER".into())), "{ely:?}");
    let asmo = &q.get(2008).unwrap().script.class_buttons;
    assert!(asmo.contains(&(10006, "GLADIATOR".into())) && asmo.contains(&(10012, "CHANTER".into())), "{asmo:?}");
    // shops, gathering and crafting
    assert!(!q.sold_by.is_empty() && !q.gather_sources.is_empty() && !q.crafted.is_empty());

    // side quests: XML scripts
    let hunt = q.get(1102).unwrap();
    assert!(hunt.is_side() && hunt.can_report);
    assert_eq!(hunt.script.kind, "monster_hunt");
    assert_eq!(hunt.script.start_npcs, vec![203057]);
    assert_eq!(hunt.kills[0].npc_ids, vec![210133, 210134]);
    let collect = q.get(1103).unwrap();
    assert_eq!(collect.script.end_npcs, vec![203057]);
    assert_eq!(collect.drops, vec![aion_data::QuestDrop { npc: 700105, item: 182200201, step: None }]);
    assert_eq!(m.drops[0].step, Some(7));
    assert!(q.npc(700105).unwrap().is_object());
    assert!(q.spots(203071, 210010000).next().is_some());
    assert!(q.zones.contains_key("QUEST_1123_210010000"));
}

#[test]
fn fly_areas() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let t = aion_data::TravelData::load(&dir).unwrap();
    // the Abyss: anywhere; Poeta: nowhere; Morheim: only in its FLY zones
    assert!(t.can_fly_at(400010000, 1000.0, 1000.0, 2000.0));
    assert!(!t.can_fly_at(210010000, 1000.0, 1000.0, 200.0));
    assert!(t.can_fly_at(220020000, 300.0, 2250.0, 500.0));
    assert!(!t.can_fly_at(220020000, 300.0, 2250.0, 300.0));
    // Disillon has a NO_FLY zone inside a FLY map
    assert!(t.no_fly_zones.contains_key(&400060000) && t.maps[&400060000].fly);
}

#[test]
fn equipment() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let t = std::time::Instant::now();
    let items = aion_data::ItemData::load(&dir.join("items/item_templates.xml")).unwrap();
    eprintln!("{} equipment templates in {:?}", items.items.len(), t.elapsed());
    let hauberk = items.get(110500003).unwrap();
    assert_eq!(hauberk.gear(), Some((aion_data::slot::TORSO, aion_data::Gear::Armor { armor: Some("CHAIN") })));
    assert!(hauberk.wearable_by(0, 1, false) && hauberk.score(false) > 0.0);
    let sword = items.get(100000001).unwrap();
    assert!(sword.weapon.is_some() && sword.score(false) > 0.0);
    let skills = aion_data::SkillData::load(&dir.join("skills/skill_templates.xml")).unwrap();
    assert!(skills.iter().any(|s| s.mastery == Some(aion_data::Mastery::Armor("CHAIN".into()))));
    let q = aion_data::QuestData::load(&dir).unwrap();
    let rewards = &q.get(1001).unwrap().reward_items;
    assert!(rewards.iter().any(|r| r.contains(&114100806)), "{rewards:?}");
}

#[test]
fn quest_prerequisites() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let q = aion_data::QuestData::load(&dir).unwrap();
    // quests after Ascension need it finished
    assert!(q.quests.values().any(|t| t.requires.contains(&1006)));
    assert!(q.get(1001).unwrap().requires.is_empty() || !q.get(1001).unwrap().requires.contains(&1001));
}
