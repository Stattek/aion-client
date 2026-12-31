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
    // the kill handler steps itself at 54 (last raider) and 4 (the boss)
    let asc = &q.get(1006).unwrap().script;
    assert!(asc.kill_vars.contains(&(51, 54)) && asc.kill_vars.contains(&(54, 55)) && asc.kill_vars.contains(&(4, 5)), "{:?}", asc.kill_vars);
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
    // gathering skill: Big Vortex wants aethertapping 100
    assert_eq!(q.gather_skill.get(&401007), Some(&(30003, 100)));
    // level limits: Zeyla wants character level 30, Kukuru none
    assert_eq!(q.gather_limits.get(&400007).map(|l| l.level), Some(30));
    assert_eq!(q.gather_limits.get(&400001), Some(&aion_data::GatherLimits::default()));
    // masters: each is an NPC of its side offering its dialog action, and stands somewhere
    for m in aion_data::professions::MASTERS {
        let t = q.npc(m.npc).unwrap_or_else(|| panic!("master {} has no template", m.npc));
        assert!(t.func_dialogs.contains(&m.action()), "master {} lacks action {}: {:?}", m.npc, m.action(), t.func_dialogs);
        assert!(t.serves(m.race), "master {} doesn't serve {:?}", m.npc, m.race);
    }
    for skill in [aion_data::professions::ESSENCETAPPING, aion_data::professions::AETHERTAPPING, aion_data::professions::ALCHEMY] {
        for race in [aion_data::QuestRace::Elyos, aion_data::QuestRace::Asmodians] {
            assert!(aion_data::professions::masters(skill, race).any(|m| q.spawns.contains_key(&m.npc)), "no spawned master of {skill} for {race:?}");
        }
    }

    // craft tools stand in the capitals (static objects)
    for skill in aion_data::professions::CRAFTS {
        let tool = aion_data::recipes::tool(skill).unwrap();
        assert!(q.spots(tool, 110010000).next().is_some() && q.spots(tool, 120010000).next().is_some(), "tool {tool} of {skill}");
    }
    let alchemy_quest = q.get(1972).unwrap();
    assert_eq!((alchemy_quest.combine_skill, alchemy_quest.combine_skillpoint), (Some(40002), 399));

    // every button a handler takes per NPC: 24015's SELECT1_1_1 at Taora, 2493's SET_SUCCEED
    assert!(q.get(24015).unwrap().script.npc_actions.contains(&(203669, 1013)), "{:?}", q.get(24015).unwrap().script.npc_actions);
    assert!(q.get(2493).unwrap().script.npc_actions.contains(&(204435, 10255)), "{:?}", q.get(2493).unwrap().script.npc_actions);
    // 24014 at 203668: the item check at 5, and SETPRO3 at 1 and 5 (into 6, which nothing handles)
    let plot = &q.get(24014).unwrap().script;
    assert!(plot.button_vars.contains(&(203668, 39, vec![5])), "{:?}", plot.button_vars);
    assert!(plot.button_vars.contains(&(203668, 10002, vec![1, 5])), "{:?}", plot.button_vars);
    assert_eq!(plot.max_step, Some(5));
    // 2288's hand-in at var 4 is an inline `qs.getQuestVarById(0) == 4` (TODO 34.7)
    assert_eq!(q.get(2288).unwrap().script.max_step, Some(4));

    // side quests: XML scripts
    let hunt = q.get(1102).unwrap();
    assert!(hunt.is_side() && hunt.can_report);
    assert_eq!(hunt.script.kind, "monster_hunt");
    assert_eq!(hunt.script.start_npcs, vec![203057]);
    assert_eq!(hunt.kills[0].npc_ids, vec![210133, 210134]);
    // data-driven kills: 20031 counts 10 in var 1 at step 8 only; seq replaces var; counts past 255
    let gelk = q.get(20031).unwrap();
    assert!(gelk.data_driven);
    assert_eq!((gelk.kills[0].step, gelk.kills[0].var, gelk.kills[0].count), (8, 1, 10));
    assert!(q.quests.values().flat_map(|t| &t.kills).any(|k| k.count == 500), "count 500 parsed");
    // 2501's last check is step 2, but its giver 204701 checks none and takes it at 3; Hierni
    // 204003 would lead 14024 into step 4, where nothing goes on
    let fragments = &q.get(2501).unwrap().script;
    assert_eq!(fragments.max_step, Some(2));
    assert_eq!(fragments.npc_vars, vec![(204713, vec![0]), (204719, vec![1]), (204733, vec![2])]);
    assert!(fragments.start_npcs.contains(&204701));
    let krall = &q.get(14024).unwrap().script;
    assert!(!krall.talk_npcs.contains(&204003) && krall.npc_vars.iter().any(|(n, v)| *n == 204004 && v == &[2]));
    // 1762 hangs on 1761's reward choice (TODO 34.35)
    assert!(q.get(1762).unwrap().reward_dependent() && !q.get(1761).unwrap().reward_dependent());
    let collect = q.get(1103).unwrap();
    assert_eq!(collect.script.end_npcs, vec![203057]);
    assert_eq!(collect.drops, vec![aion_data::QuestDrop { npc: 700105, item: 182200201, step: None, chance: 100 }]);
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
    // class rewards: the weapons of 1043, picked from the class group's own list
    let t = q.get(1043).unwrap();
    assert!(t.use_class_reward && t.reward_list("").is_empty());
    for group in ["fighter", "knight", "assassin", "ranger", "wizard", "elementalist", "priest", "chanter", "rider", "gunner", "bard"] {
        assert!(!t.reward_list(group).is_empty(), "{group}");
    }
    // plenty of campaign and dark blue quests give gear (TODO 36: what an under-geared bot does first)
    let gear = |t: &&aion_data::QuestTemplate| t.reward_item_ids("fighter").any(|i| items.get(i).is_some_and(|i| i.gear().is_some()));
    let count = |f: fn(&aion_data::QuestTemplate) -> bool| q.quests.values().filter(|t| f(t)).filter(gear).count();
    let (campaign, blue) = (count(|t| t.is_campaign()), count(|t| t.is_dark_blue()));
    assert!(campaign > 100 && blue > 50, "campaign {campaign}, dark blue {blue}");
}

/// Every escort has its step and a destination we can find.
#[test]
fn escorts_have_a_destination() {
    use aion_data::EscortTo;
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let q = aion_data::QuestData::load(&dir).unwrap();
    let of = |id: u32| q.get(id).unwrap().script.escorts.clone();
    assert_eq!(of(24053), vec![(3, EscortTo::Npc(204813))]);
    assert_eq!(of(2634), vec![(1, EscortTo::Npc(204828))]);
    assert_eq!(of(1364), vec![(1, EscortTo::Npc(790007))]);
    assert_eq!(of(1614), vec![(2, EscortTo::At([376.0, 529.0, 133.0]))]);
    assert_eq!(of(4212), vec![(3, EscortTo::At([505.69427, 437.69382, 885.1844]))]);
    assert_eq!(of(2394), vec![(1, EscortTo::Zone("HALABANA_HOT_SPRINGS_220020000".into()))]);
    let all: Vec<_> = q.quests.values().filter(|t| !t.script.escorts.is_empty()).collect();
    assert_eq!(all.len(), 20, "{:?}", all.iter().map(|t| t.id).collect::<Vec<_>>());
    for t in all {
        for (_, to) in &t.script.escorts {
            let found = match to {
                EscortTo::Npc(n) => q.spawns.contains_key(n),
                EscortTo::Zone(z) => q.zones.contains_key(z),
                EscortTo::At(_) => true,
            };
            assert!(found, "{}: {to:?}", t.id);
        }
    }
}

/// What the server starts missions by: the quests its handlers wait for, and the maps whose
/// campaign opens on entering them.
#[test]
fn missions_the_server_starts() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let q = aion_data::QuestData::load(&dir).unwrap();
    let pre = |id: u32| q.get(id).unwrap().script.pre_quests.clone();
    assert_eq!(pre(14052), vec![14050]);
    assert_eq!(pre(24014), vec![24010]);
    assert_eq!(pre(14016), vec![14015, 14014, 14013, 14012, 14011, 14010]);
    for id in [14010, 24010, 14020, 24020, 14040, 14050, 24050] {
        let s = &q.get(id).unwrap().script;
        assert!(s.starts_on_enter && s.start_npcs.is_empty() && !s.talk_npcs.is_empty(), "{id}: {s:?}");
    }
    assert!(!q.get(14024).unwrap().script.starts_on_enter);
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

    // 24016 (Altgard, custom): only for players who did neither 2200 nor 2022
    use aion_data::QuestProgress::*;
    let t = q.get(24016).unwrap();
    assert_eq!(t.start_conditions.len(), 2);
    assert_eq!(t.start_conditions[0].unfinished, vec![2200]);
    assert_eq!(t.start_conditions[0].noacquired, vec![2200]);
    assert!(t.start_conditions_met(|_| Unknown));
    assert!(!t.start_conditions_met(|id| if id == 2022 { Complete } else { Unknown }));
    assert!(!t.start_conditions_met(|id| if id == 2200 { Active } else { Unknown }));
    // 2922 needs 2921 done
    let t = q.get(2922).unwrap();
    assert!(!t.start_conditions_met(|_| Unknown));
    assert!(t.start_conditions_met(|id| if id == 2921 { Complete } else { Unknown }));
}

#[test]
fn solo_quests() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let data = GameData::load(&dir).unwrap();
    // instance member caps: Karamatis takes one player, Dark Poeta six; Poeta is no instance
    assert!(data.travel.solo_instance(310010000));
    assert_eq!(data.travel.maps[&300040000].max_members, Some(6));
    // entry cooldowns (`instance_cooltime id` + `maxcount`): Nochsana 5 a day, Fire Temple unlimited
    assert_eq!((data.travel.maps[&300030000].cooltime_id, data.travel.maps[&300030000].max_entries), (8, 5));
    assert_eq!(data.travel.instance_cooltime(300030000), Some(8));
    assert_eq!(data.travel.instance_of_cooltime(8), Some(300030000));
    assert_eq!((data.travel.maps[&320100000].cooltime_id, data.travel.maps[&320100000].max_entries), (3, 0));
    // regions (`world_type`): Altgard Asmodae, Verteron Elysea, Reshanta Abyss, Inggison Balaurea; Griffoen none
    let region = |id: u32| data.travel.maps[&id].world_type.as_str();
    assert_eq!((region(220030000), region(210030000), region(400010000), region(210050000), region(210080000)), ("ASMODAE", "ELYSEA", "ABYSS", "BALAUREA", ""));
    assert_eq!(data.travel.instance_cooltime(320100000), None);
    assert!(!data.travel.solo_instance(300040000) && !data.travel.solo_instance(210010000));
    // quests that teleport the player into an instance of their own
    let private = |id: u32| data.quests.get(id).unwrap().script.private_instances.clone();
    assert_eq!(private(1002), vec!["KARAMATIS".to_string()]);
    assert_eq!(private(1006), vec!["KARAMATIS_B".to_string()]);
    assert_eq!(private(2008), vec!["ATAXIAR_B".to_string()]);
    // 2002 sends the player into Ataxiar, the Asmodian Karamatis
    assert_eq!(private(2002), vec!["ATAXIAR".to_string()]);
    assert!(data.solo(1002) && data.solo(1006) && data.solo(2008) && data.solo(2002) && data.solo(3200));
    // plain Poeta and Ishalgen quests are not
    assert!(!data.solo(1101) && !data.solo(1001) && !data.solo(2001));
    eprintln!("solo quests: {}", data.solo_quests.len());
}

#[test]
fn consumables_and_merchants() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let t = std::time::Instant::now();
    let data = GameData::load(&dir).unwrap();
    eprintln!("{} item templates; everything loaded in {:?}", data.items.items.len(), t.elapsed());
    use aion_data::{Buff, Consumable};
    // the shops' Minor Life Serum: a potion that sells and can be thrown away
    let serum = data.items.get(162000012).unwrap();
    assert_eq!(serum.consumable(), Some(Consumable::Hp));
    assert!(serum.sellable() && serum.breakable() && serum.price == 350, "{serum:?}");
    assert_eq!(serum.use_delay_id, 11);
    assert_eq!(data.items.get(162000017).unwrap().consumable(), Some(Consumable::Mp));
    assert_eq!(data.items.get(164000071).unwrap().consumable(), Some(Consumable::Buff(Buff::AttackSpeed)));
    // running scrolls: 5 min each, one cooldown of 15 s, the arenas' own left out
    for (id, rank) in [(164000074, 1), (164000075, 2), (164000076, 3)] {
        let t = data.items.get(id).unwrap();
        assert_eq!(t.consumable(), Some(Consumable::Buff(Buff::RunSpeed)));
        assert!(t.tradeable() && t.use_skill == Some((9960, rank)) && (t.use_delay_id, t.use_delay_ms) == (35, 15_000), "{t:?}");
    }
    assert_eq!(data.items.get(164000156).unwrap().consumable(), None);
    let run = data.skills.get(9960).unwrap();
    assert_eq!((run.cast_ms, run.buff_ms), (0, 300_000));
    // reading one ends another scroll's effect and even a faster Worg form (one effect id), not
    // Power Sprint
    assert!([9960, 9937, 10858].iter().all(|id| run.replaces(data.skills.get(*id).unwrap())));
    let sprint = data.skills.get(3903).unwrap();
    assert!(!run.replaces(sprint) && !run.beaten_by(sprint));
    // return scrolls are no buff
    assert_eq!(data.items.get(164000090).unwrap().consumable(), None);
    // shops that only sell (coin vendors, Altgard's 799917) don't buy
    assert!(!data.quests.npc(804518).unwrap().buys());
    assert!(!data.quests.npc(799917).unwrap().buys());
    assert!(data.quests.npc(203131).unwrap().buys());
    // merchants buying loot on both starting maps, for their own race
    for (map, race) in [(210010000, aion_data::QuestRace::Elyos), (220010000, aion_data::QuestRace::Asmodians)] {
        let merchants: Vec<u32> = data
            .quests
            .spawns
            .iter()
            .filter(|(npc, spots)| spots.iter().any(|s| s.map_id == map) && data.quests.npc(**npc).is_some_and(|t| t.buys() && t.serves(race)))
            .map(|(npc, _)| *npc)
            .collect();
        eprintln!("{map}: {} merchants", merchants.len());
        assert!(!merchants.is_empty(), "no merchant on {map}");
    }
}

#[test]
fn dual_wield_skills() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let skills = aion_data::SkillData::load(&dir.join("skills/skill_templates.xml")).unwrap();
    // Advanced Dual-Wielding I (scouts at 5) and II (assassins/rangers at 9)
    assert!(skills.get(55).unwrap().dual_wield && skills.get(171).unwrap().dual_wield);
    // Ferocious Strike isn't
    assert!(!skills.get(2864).unwrap().dual_wield);
}

#[test]
fn quest_sharing_flags() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let q = aion_data::QuestData::load(&dir).unwrap();
    // campaign quests can't be shared, Altgard's side quests can
    assert!(q.get(2007).unwrap().cannot_share);
    assert!(!q.get(2202).unwrap().cannot_share);
}

#[test]
fn item_use_zones() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let data = GameData::load(&dir).unwrap();
    // Ascension (Elyos): the bottle is filled only on the island in Cliona Lake
    let q = data.quests.get(1006).expect("Ascension");
    assert_eq!(q.script.use_zones, vec!["LF1_ITEMUSEAREA_Q1006".to_string()]);
    let z = data.quests.zones.get("LF1_ITEMUSEAREA_Q1006_210010000").expect("zone");
    assert_eq!((z.map_id, z.bottom, z.top), (210010000, 95.0, 145.0));
    // 2333's bucket: its zone is in the item's own limits, its handler names none
    let area = data.items.items[&182204130].use_area.as_deref();
    assert_eq!(area, Some("DF2_ITEMUSEAREA_Q2333"));
    assert_eq!(data.quests.zones["DF2_ITEMUSEAREA_Q2333_220020000"].map_id, 220020000);
}

/// What the dialogs of the missions the bots got stuck in say (2026-12-25).
#[test]
fn mission_steps_and_items() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let q = aion_data::QuestData::load(&dir).unwrap();
    let script = |id: u32| &q.get(id).unwrap().script;
    // `npc_ids[N]`: each NPC only its own step
    let s = script(14047);
    assert_eq!(s.npc_vars, vec![(203704, vec![0]), (204574, vec![2]), (798154, vec![1]), (802051, vec![3, 6]), (802052, vec![4])]);
    assert_eq!(s.npc_actions.iter().filter(|(n, _)| *n == 203704).collect::<Vec<_>>(), vec![&(203704, 10000)]);
    assert_eq!(s.reward_npcs, vec![278500]);
    // leaving its instance puts it back to 2: no step of ours
    assert!(s.enter_vars.is_empty());
    assert_eq!(script(1479).start_npcs.len(), 1);

    let s = script(24023);
    assert_eq!(s.enter_vars, vec![(320050000, 2)]);
    assert_eq!(s.item_buttons, vec![(204408, 10001, 182215369, vec![1])]);
    assert_eq!(script(14016).enter_vars, vec![(310030000, 1)]);
    assert_eq!(script(24016).enter_vars, vec![(320030000, 1)]);
    let mut all: Vec<u32> = q.quests.values().filter(|t| !t.script.enter_vars.is_empty()).map(|t| t.id).collect();
    all.sort();
    assert_eq!(all, vec![14016, 24016, 24023, 30700, 30750]);

    let ghosts = [(204628, 182215340), (204627, 182215341), (204626, 182215342), (204622, 182215343)];
    assert_eq!(script(14052).item_buttons, ghosts.map(|(npc, item)| (npc, 10002, item, vec![2])).to_vec());
    assert_eq!(script(24052).item_buttons, vec![(204753, 1097, 182215378, vec![0])]);

    let s = script(1971);
    assert_eq!((s.kind.as_str(), s.max_step), ("report_to_many", Some(1)));
    assert_eq!(s.npc_vars, vec![(203820, vec![0]), (203812, vec![1])]);
}

#[test]
fn kill_var_ranges() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let data = GameData::load(&dir).unwrap();
    // Funny Floating Fungus: fungus kills count at vars 1..5 (`var > 0 && var < 6`), the one at 6 rewards
    let q = data.quests.get(24011).expect("24011");
    let mut vars = q.script.kill_vars.clone();
    vars.sort();
    assert_eq!(vars, vec![(1, 6), (6, 7)]);
}

#[test]
fn dp_skills_need_their_dp() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let data = GameData::load(&dir).unwrap();
    // Minstrel's Flair: `<startconditions><dp value="2000"/>`
    assert_eq!(data.skills.get(4457).expect("Minstrel's Flair").dp_cost, 2000);
}

#[test]
fn counter_and_item_skills() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let data = GameData::load(&dir).unwrap();
    // Scout's Counterattack: only after a dodge
    let counter = data.skills.get(3209).expect("Counterattack");
    assert_eq!(counter.counter, Some(aion_data::Counter::Dodge));
    assert!(counter.items.is_empty());
    // Bandage Heal uses up a bandage
    let bandage = data.skills.get(245).expect("Bandage Heal");
    assert_eq!(bandage.items, vec![(169300002, 1)]);
    assert_eq!(bandage.counter, None);
}

#[test]
fn stigmas_bundles_and_the_stigma_quests() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let data = GameData::load(&dir).unwrap();
    // Crippling Cut (Inert): a gladiator stigma giving the FI_CRIPPLINGCUT skills
    let s = data.items.get(140001304).expect("Crippling Cut (Inert)");
    assert!(s.is_stigma());
    assert_eq!(s.stigma.as_ref().unwrap().groups, vec!["FI_CRIPPLINGCUT".to_string()]);
    assert!(data.skills.in_group("FI_CRIPPLINGCUT").count() > 0);
    assert_eq!(s.restrict[1], 20);
    // LEGEND stigmas cost more to equip
    assert_eq!(data.items.get(140001103).unwrap().stigma_fee(), 50_000);
    // the stigma quests' reward bundle: pick one
    let bundle = data.decomposables.get(188053787).expect("Stigma Support Bundle");
    assert!(bundle.selectable && bundle.items.contains(&140001304));
    // a Stigma Sack opens into bundles
    assert!(data.decomposables.get(188053783).is_some_and(|d| !d.selectable && d.items.contains(&188053784)));
    // the quest stigma's equip step
    let asmo = &data.quests.get(2900).expect("No Escaping Destiny").script;
    assert_eq!(asmo.equip_vars, vec![(99, 97)]);
    assert_eq!(asmo.equip_items, vec![140000001, 140000002, 140000003, 140000004]);
    let ely = &data.quests.get(1929).expect("A Sliver of Darkness").script;
    assert_eq!(ely.equip_vars, vec![(98, 96)]);
    assert_eq!(ely.equip_items.len(), 4);
}

/// Return (243) and Escape (302), the bots' way out of places they can't walk out of
/// (`aion-bot` `escape`): cast times and cooldowns as the bot expects them.
#[test]
fn return_and_escape() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let data = GameData::load(&dir).unwrap();
    let ret = data.skills.get(243).expect("Return");
    assert_eq!((ret.name.as_str(), ret.cast_ms, ret.cooldown), ("Return", 6000, 12000));
    let esc = data.skills.get(302).expect("Escape");
    assert_eq!((esc.name.as_str(), esc.cast_ms, esc.cooldown), ("Escape", 20000, 36000));
    assert_ne!(ret.cooldown_key(), esc.cooldown_key(), "separate cooldowns");
    // both autolearned at level 1, so every bot has them
    let tree = std::fs::read_to_string(dir.join("skill_tree/skill_tree.xml")).unwrap();
    for id in [243, 302] {
        assert!(tree.contains(&format!("<skill skillId=\"{id}\" minLevel=\"1\" autolearn=\"true\" />")), "{id} not autolearned");
    }
}

/// Portals into Reshanta: the Abyss gate statues need the race's flight quest (1044 / 2042), the
/// Cygnea/Enshar portals cost kinah, and return scrolls (`portal_scroll`) are no NPC's paths (they
/// used to land on Enshar's 833046, a free Reshanta portal for Asmodians).
#[test]
fn abyss_portals_need_their_quest() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let data = GameData::load(&dir).unwrap();
    let t = &data.travel;
    let to_abyss = |npc: u32| -> Vec<_> {
        t.portals.get(&npc).into_iter().flatten().filter(|p| t.portal_locations.get(&p.loc_id).is_some_and(|l| l.map_id == 400010000)).cloned().collect()
    };
    for (npc, quest) in [(730059, 1044), (730060, 1044), (730061, 1044), (730062, 2042), (730063, 2042), (730064, 2042)] {
        let paths = to_abyss(npc);
        assert!(!paths.is_empty(), "{npc}: no Reshanta path");
        assert!(paths.iter().all(|p| p.quest_reqs == [aion_data::QuestReq::done(quest)]), "{npc}: {paths:?}");
    }
    assert!(to_abyss(805260).iter().any(|p| p.price == 36000 && !p.quest_reqs.is_empty()), "{:?}", to_abyss(805260));
    assert!(to_abyss(833046).is_empty(), "scroll paths credited to 833046: {:?}", to_abyss(833046));
    // a path with two requirements, either one reached by a step (Verteron's Abyss gate to Aerdina)
    let aerdina = t.portals.get(&700088).and_then(|p| p.first()).expect("700088");
    assert_eq!(aerdina.quest_reqs, [aion_data::QuestReq { quest: 1020, step: 1 }, aion_data::QuestReq { quest: 14016, step: 1 }]);
}

/// The lower Abyss fortresses as the bots attack them: Balaur boss, gates with their geo doors,
/// shield generator, and the FORT zone that counts for siege rewards.
#[test]
fn lower_abyss_fortresses() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let data = GameData::load(&dir).unwrap();
    let forts = &data.siege.fortresses;
    let siel = &forts[&1131];
    assert_eq!((siel.world, siel.boss_level), (400010000, 40));
    let set = &siel.sets[&aion_data::SiegeRace::Balaur];
    let boss = set.bosses.iter().find(|b| b.npc == 263011).expect("Ulsaruk");
    assert!((boss.x - 2789.92).abs() < 0.1 && (boss.y - 2608.72).abs() < 0.1, "{boss:?}");
    let mut statics: Vec<_> = set.gates.iter().filter(|g| g.npc == 275105).filter_map(|g| g.static_id).collect();
    statics.sort();
    assert_eq!(statics, [25, 53]);
    assert!(set.generators.iter().any(|g| g.npc == 263510), "{:?}", set.generators);
    assert!(siel.inside(boss.x, boss.y, boss.z), "boss outside the FORT zone");
    assert!(!siel.inside(2846.0, 931.0, 1534.0), "Teminon inside the FORT zone");

    let sulfur = &forts[&1141];
    let set = &sulfur.sets[&aion_data::SiegeRace::Balaur];
    assert!(set.bosses.iter().any(|b| b.npc == 264511));
    assert_eq!(set.gates.iter().filter(|g| g.npc == 275402).count(), 2);
    assert!(set.generators.iter().any(|g| g.npc == 264710));
    // lower fortresses by boss level: exactly 1131, 1132, 1141 in Reshanta
    let mut lower: Vec<u32> = forts.values().filter(|f| f.world == 400010000 && f.boss_level > 0 && f.boss_level <= 45).map(|f| f.id).collect();
    lower.sort();
    assert_eq!(lower, [1131, 1132, 1141]);
}

/// The artifacts bots can take before a siege: a protector and guards for whoever owns them, and which
/// stand where a siege's start destroys kisks (FORT zones) or where none can be placed.
#[test]
fn stand_alone_artifacts() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    use aion_data::SiegeRace;
    let data = GameData::load(&dir).unwrap();
    let siege = &data.siege;
    assert_eq!(siege.artifacts.len(), 49);
    for (map, want) in [(400010000, 34), (210050000, 6), (220070000, 6), (600090000, 3)] {
        assert_eq!(siege.artifacts.values().filter(|a| a.world == map).count(), want, "{map}");
    }
    // the guards of the upper Abyss ones have no abyss_type
    let untyped = [1222, 1223, 1224, 1232, 1233, 1242, 1243, 1401, 1402, 1403];
    let (mut in_fort, mut no_kisk) = (Vec::new(), Vec::new());
    for (id, a) in &siege.artifacts {
        assert_eq!(*id, a.id);
        assert!(!siege.fortresses.contains_key(id), "{id} is a fortress too");
        assert_eq!(a.sets.len(), 3, "{id}");
        for (race, set) in &a.sets {
            assert_eq!(set.bosses.len(), 1, "{id} {race:?}: {:?}", set.bosses);
            assert!(set.gates.is_empty() && set.generators.is_empty(), "{id} {race:?}");
            let others: Vec<_> = set.others.iter().filter_map(|o| data.quests.npc(o.npc)).collect();
            assert_eq!(others.iter().filter(|t| t.abyss_type == "ARTIFACT").count(), 1, "{id} {race:?}: the stone");
            assert!(others.iter().any(|t| t.ai == "aggressive"), "{id} {race:?}: no guards");
            let typed = others.iter().any(|t| matches!(t.abyss_type.as_str(), "GUARD" | "DEFENDER"));
            assert_eq!(typed, !untyped.contains(id), "{id} {race:?}");
        }
        // the protector stands at the same place whoever owns it
        let b = a.sets[&SiegeRace::Balaur].bosses[0];
        for set in a.sets.values() {
            let o = set.bosses[0];
            assert!((o.x - b.x).abs() < 1.0 && (o.y - b.y).abs() < 1.0 && (o.z - b.z).abs() < 1.0, "{id}: {b:?} {o:?}");
        }
        if siege.fortresses.values().any(|f| f.world == a.world && f.inside(b.x, b.y, b.z)) {
            in_fort.push(*id);
        }
        if siege.kisk_forbidden(a.world, b.x, b.y, b.z) {
            no_kisk.push(*id);
        }
    }
    in_fort.sort();
    no_kisk.sort();
    assert_eq!(in_fort, [1142, 1212, 1213, 1223, 1233, 7012, 7013, 7014]);
    assert_eq!(no_kisk, [1222, 1223, 1224, 1232, 1233, 1242, 1243, 1254, 1401, 1402, 1403, 7012, 7013, 7014]);
}

#[test]
fn recipes_and_work_orders() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        return;
    };
    use aion_data::professions::{ALCHEMY, WEAPONSMITHING};
    let recipes = aion_data::RecipeData::load(&dir).unwrap();
    let quests = aion_data::QuestData::load(&dir).unwrap();
    assert!(recipes.recipes.len() > 12000, "{}", recipes.recipes.len());
    // [Craft] The Basics of Alchemy (2909) wants 152025112: an alchemy recipe every Asmodian
    // alchemist knows from skill 1, made from something a merchant sells
    let item = quests.get(2909).unwrap().collect[0].0;
    let r = recipes.making(item).find(|r| r.autolearn).unwrap();
    assert_eq!((r.skill, r.skillpoint), (ALCHEMY, 1));
    assert!(r.for_race(aion_data::QuestRace::Asmodians) && !r.for_race(aion_data::QuestRace::Elyos));
    assert!(r.components[0].iter().all(|(i, _)| quests.sold_by.contains_key(i)), "{:?}", r.components);
    // work order 5000 (Steel Chisel Supplies): weaponsmithing 1, its recipe makes what the quest
    // collects from the material it hands out
    let order = recipes.work_orders.get(&5000).unwrap();
    assert_eq!((order.recipe, order.given.clone()), (155004001, vec![(182290000, 4)]));
    assert!(order.start_npcs.contains(&203788));
    let t = quests.get(5000).unwrap();
    assert_eq!((t.combine_skill, t.combine_skillpoint), (Some(WEAPONSMITHING as i32), 1));
    let r = recipes.get(order.recipe).unwrap();
    assert_eq!(t.collect[0].0, r.product);
    assert!(!r.autolearn && r.skill == WEAPONSMITHING);
    // every work order's recipe exists, and what it doesn't hand out is sold
    assert_eq!(recipes.work_orders.len(), 574);
    for o in recipes.work_orders.values() {
        let r = recipes.get(o.recipe).unwrap_or_else(|| panic!("order {} recipe {}", o.quest, o.recipe));
        for (item, _) in &r.components[0] {
            assert!(o.given.iter().any(|(g, _)| g == item) || quests.sold_by.contains_key(item), "order {} component {item}", o.quest);
        }
    }
}

#[test]
fn group_quests() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let data = GameData::load(&dir).unwrap();
    let t = &data.travel;
    // Fire Temple and Nochsana take a group of six from 27 and 25; Karamatis is solo, Poeta open
    assert!(t.group_instance(320100000) && t.group_instance(300030000));
    assert!(!t.group_instance(310010000) && !t.group_instance(210010000));
    assert_eq!(t.instance_levels(320100000, true), (27, 0));
    assert_eq!(t.instance_levels(300030000, false), (25, 0));
    assert!(t.instance_level_ok(320100000, true, 27) && !t.instance_level_ok(320100000, true, 26));
    // the Dredgion has an upper limit too
    assert_eq!(t.instance_levels(300110000, true), (46, 50));
    assert!(!t.instance_level_ok(300110000, true, 51));
    // quests inside them, and ones only the name gives away
    let need = |q: u32| data.group_need(q);
    assert_eq!(need(1469).and_then(|n| n.instance), Some(320100000), "{:?}", data.quests.get(1469).map(|q| &q.name));
    assert_eq!(need(3702).and_then(|n| n.instance), Some(300030000));
    assert!(need(1491).is_some_and(|n| !n.alliance), "[Group] Korumonerk in Danger");
    assert!(need(1736).is_some_and(|n| n.alliance), "an [Alliance] quest");
    assert!(need(1101).is_none() && need(1001).is_none());
    // never both solo and group
    assert!(data.group_quests.keys().all(|q| !data.solo(*q)));
    let (inst, alliance) = (data.group_quests.values().filter(|n| n.instance.is_some()).count(), data.group_quests.values().filter(|n| n.alliance).count());
    let elite = data.group_quests.values().filter(|n| n.elite_level.is_some()).count();
    let elite_only = data.group_quests.values().filter(|n| n.elite_level.is_some() && !n.alliance && !n.group_tag && n.instance.is_none()).count();
    eprintln!("group quests: {} ({inst} in a group instance, {alliance} for an alliance, {elite} with elites to kill, {elite_only} of them not group quests otherwise)", data.group_quests.len());
    assert!(need(1491).is_some_and(|n| n.group_tag));
    assert!(elite_only > 0);
    // (a sample of them, for the eye)
    let mut sample: Vec<_> = data.group_quests.iter().filter(|(_, n)| n.elite_level.is_some() && !n.alliance && !n.group_tag && n.instance.is_none()).map(|(q, n)| (*q, n.elite_level)).collect();
    sample.sort_unstable();
    for (q, level) in sample.iter().take(12) {
        eprintln!("  elites to kill: {q} {:?} (min level {:?}, elite level {level:?})", data.quests.get(*q).map(|t| &t.name), data.quests.get(*q).map(|t| t.min_level));
    }
    let mut per: std::collections::BTreeMap<u32, usize> = Default::default();
    for n in data.group_quests.values().filter(|n| !n.alliance) {
        if let Some(m) = n.instance {
            *per.entry(m).or_default() += 1;
        }
    }
    for (m, n) in per {
        eprintln!("  {m} {:<28} {n:>3} quests, levels {:?}", t.maps[&m].name, t.instance_levels(m, true));
    }
}

/// Doors that don't open by a click: where their keys drop and what the instance scripts open
/// (`DoorData::load_all`, used by `aion-bot` `doors`).
#[test]
fn door_unlocks() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    let d = aion_data::DoorData::load_all(&dir).unwrap();
    let (mut keyed, mut keyed_known, mut script, mut script_known) = (0, 0, 0, 0);
    let mut maps = std::collections::BTreeMap::<u32, (u32, u32)>::new();
    for (map, doors) in &d.by_map {
        for t in doors.iter().filter(|t| !t.starts_open()) {
            let known = !d.unlocks(*map, t.id).is_empty();
            if t.key_item().is_some() {
                keyed += 1;
                keyed_known += known as u32;
            } else if !t.clickable() {
                script += 1;
                script_known += known as u32;
            } else {
                continue;
            }
            let e = maps.entry(*map).or_default();
            e.0 += 1;
            e.1 += known as u32;
        }
    }
    eprintln!("locked doors: {keyed}, {keyed_known} with a known key drop on their map; script doors: {script}, {script_known} with a known kill or use");
    eprintln!("per map (doors that don't open by a click, of those with a way known): {maps:?}");
    // Steel Rake: the tavern key drops from Madame Bovariki
    assert!(d.key_sources[&185000044].iter().any(|(_, npc)| *npc == 219032));
    // Taloc's Hollow: Kinquid's death opens doors 48 and 49
    assert_eq!(d.unlocks(300190000, 48), [aion_data::Unlock::Kill(215467)]);
    assert!(keyed_known > 0 && script_known > 0);
}

/// Spiritmaster skills (TODO 32): the summons carry their spirit, spirit commands are marked, and
/// buff durations come from the effects.
#[test]
fn spirit_skills_and_buff_times() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        eprintln!("AION_STATIC_DATA not set, skipping");
        return;
    };
    use aion_data::Spirit;
    let skills = aion_data::SkillData::load(&dir.join("skills/skill_templates.xml")).unwrap();
    let get = |id: u16| skills.get(id).unwrap();
    // Summon: Earth Spirit I (Elyos) / Fire Spirit (Asmodian, level 10); Lava (FIRE element) and
    // Tempest (WATER) told apart by group
    assert_eq!(get(3644).summon, Some((833287, Spirit::Earth)));
    assert_eq!(get(3707).summon.map(|s| s.1), Some(Spirit::Fire));
    assert_eq!(get(3783).summon, Some((833366, Spirit::Magma)));
    assert_eq!(get(3782).summon, Some((833365, Spirit::Tempest)));
    // Spirit Erosion: a spirit command at an enemy; Command: Kamikaze lets the spirit go;
    // Spirit's Empowerment gives it up; Replenish Element heals it
    assert!(get(3643).is_spirit_command() && !get(3643).is_offensive());
    assert!(get(3838).pet_order && get(3838).pet_release && !get(3838).is_spirit_command());
    assert!(get(3541).unsummons);
    assert!(get(3630).is_pet_heal() && get(3855).is_pet_buff());
    // Wind Servant goes for the target on its own (server AI): offensive
    assert!(get(3810).is_offensive());
    // Stone Skin: 5 min shield (`duration2`), a long buff, as Etude (1 h); Berserking (30 s) and
    // Soaring Sonnet (15 s) are short: for fights
    assert_eq!(get(1155).buff_ms, 300_000);
    assert!(get(1155).is_long_buff() && get(4444).is_long_buff());
    assert_eq!((get(598).buff_ms, get(4580).buff_ms), (30_000, 15_000));
    assert!(!get(598).is_long_buff());
}

/// The kisk table against the item and NPC templates, where they are sold in Reshanta, and the zones
/// that forbid placing them.
#[test]
fn kisks_as_the_server_has_them() {
    let Some(dir) = std::env::var_os("AION_STATIC_DATA").map(PathBuf::from) else {
        return;
    };
    use aion_data::kisks::{for_race, KiskKind, KISKS};
    use aion_data::QuestRace;
    let items = std::fs::read_to_string(dir.join("items/item_templates.xml")).unwrap();
    let npcs = std::fs::read_to_string(dir.join("npcs/npc_templates.xml")).unwrap();
    for k in KISKS {
        let block = |text: &str, start: String, end: &str| {
            let from = text.find(&start).unwrap_or_else(|| panic!("{start}"));
            text[from..from + text[from..].find(end).unwrap()].to_string()
        };
        let item = block(&items, format!("<item_template id=\"{}\"", k.item), "</item_template>");
        assert!(item.contains(&format!("race=\"{}\"", if k.asmodian { "ASMODIANS" } else { "ELYOS" })), "{item}");
        assert!(item.contains(&format!("<toypetspawn npcid=\"{}\"", k.npc)) && item.contains("casting_delay=\"10000\"") && item.contains("usedelay=\"1800000\""), "{item}");
        let npc = block(&npcs, format!("<npc_template npc_id=\"{}\"", k.npc), "</npc_template>");
        assert!(npc.contains(&format!("<kisk_stats resurrects=\"{}\" members=\"{}\" usemask=\"{}\"", k.revives, k.members, k.use_mask)), "{npc}");
    }
    let data = GameData::load(&dir).unwrap();
    let map = 400010000;
    let sold = |item: u32, race| {
        let sellers = data.quests.sold_by.get(&item).into_iter().flatten();
        let mut sellers: Vec<u32> = sellers.filter(|n| data.quests.npc(**n).is_some_and(|t| t.serves(race)) && data.quests.spots(**n, map).next().is_some()).copied().collect();
        sellers.sort();
        sellers
    };
    for (race, want) in [(QuestRace::Asmodians, vec![278007, 278054, 279026]), (QuestRace::Elyos, vec![278507, 278554, 279020, 279025])] {
        for kind in [KiskKind::Group, KiskKind::Alliance] {
            assert_eq!(sold(for_race(kind, race).item, race), want, "{race:?} {kind:?}");
        }
        assert!(sold(for_race(KiskKind::Personal, race).item, race).is_empty());
    }
    // at the bosses of the lower fortresses and at both landings, but not off the fortress on its island
    for f in [1131, 1132, 1141] {
        let b = data.siege.fortresses[&f].sets[&aion_data::SiegeRace::Balaur].bosses[0];
        assert!(data.siege.kisk_forbidden(map, b.x, b.y, b.z), "{f}");
    }
    assert!(data.siege.kisk_forbidden(map, 2846.0, 931.0, 1534.0) && data.siege.kisk_forbidden(map, 1078.0, 2839.0, 1636.0));
    assert!(!data.siege.kisk_forbidden(map, 3317.0, 2692.5, 1490.6));
}
