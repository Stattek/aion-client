//! `aion-bot --audit-quests`: what every campaign and side quest of each race needs, and which of
//! those needs the bot handles. Built from the same server data the planner uses.

use std::collections::{BTreeMap, BTreeSet};

use aion_data::{GameData, QuestRace, QuestTemplate};
use aion_nav::NavRegistry;

/// Something a quest asks of the player.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Need {
    /// Talk to NPCs (start, steps, hand-in).
    Talk,
    /// Kill specific NPCs (kill counters or kill events).
    Kill,
    /// Collect items monsters drop.
    CollectLoot,
    /// Collect items by using objects lying around.
    CollectObject,
    /// Collect items by gathering (ore, plants).
    Gather,
    /// Walk into a quest zone.
    Zone,
    /// Walk close to an NPC (at-distance event).
    Approach,
    /// Use a quest item (`registerQuestItem`).
    UseItem,
    /// Equip an item (`registerOnEquipItem`: the stigma quests' quest stigma).
    EquipItem,
    /// Lead a following NPC to a target NPC.
    Escort,
    /// Its NPCs are on more than one map: teleporters, portals or flight transports.
    Travel,
    /// Some of it happens in an instance (portal entry).
    Instance,
    /// It takes a party: a `[Group]` quest, or part of it happens in a group instance (bots get
    /// three or more together first, `--instances`).
    Group,
    /// It takes an alliance or a league (the name says so, or its instance takes more than six).
    Alliance,
    /// A quest flight (SM_EMOTION START_FLYTELEPORT) whose end advances the quest.
    FlightPath,
    /// Ride a windstream.
    Windstream,
    /// Fly through flying rings.
    FlyingRings,
    /// Use a specific skill.
    Skill,
    /// Buy an item from a merchant.
    Buy,
    /// Craft an item: one of the crafts a master teaches makes it (the bots whose craft that
    /// is do these quests, `--craft`).
    Craft,
    /// Get an item some other way: handed out by the quest's Java handler during a dialog (not
    /// parsed), or the reward of another quest.
    GetItem,
    /// Kill enemy players (of an abyss rank, on a map or in a zone): the server fires these events
    /// only from `PvpService`, so monsters don't count.
    PvpKill,
    /// Timed.
    Timer,
    /// An NPC it needs has no spawn in the data (spawned by the quest script itself).
    ScriptSpawn,
    /// No server logic for the quest: the server can't run it either.
    NoLogic,
}

impl Need {
    /// Whether the bot does this.
    pub fn supported(self) -> bool {
        !matches!(self, Need::NoLogic | Need::GetItem | Need::PvpKill | Need::Alliance)
    }
}

/// The needs of one quest.
pub fn needs(data: &GameData, t: &QuestTemplate, race: QuestRace) -> BTreeSet<Need> {
    let q = &data.quests;
    let s = &t.script;
    let mut n = BTreeSet::new();
    if s.kind.is_empty() {
        n.insert(Need::NoLogic);
        return n;
    }
    if !s.talk_npcs.is_empty() || !s.start_npcs.is_empty() {
        n.insert(Need::Talk);
    }
    if !t.kills.is_empty() || !s.kill_npcs.is_empty() {
        n.insert(Need::Kill);
    }
    for d in &t.drops {
        if q.gatherables.contains(&d.npc) {
            n.insert(Need::Gather);
        } else if q.npc(d.npc).is_some_and(|n| n.is_object()) {
            n.insert(Need::CollectObject);
        } else {
            n.insert(Need::CollectLoot);
        }
    }
    if !s.zones.is_empty() {
        n.insert(Need::Zone);
    }
    if !s.approach_npcs.is_empty() {
        n.insert(Need::Approach);
    }
    if !s.use_items.is_empty() {
        n.insert(Need::UseItem);
    }
    if !s.equip_items.is_empty() {
        n.insert(Need::EquipItem);
    }
    if !s.escort_targets.is_empty() || s.events.iter().any(|e| e == "Escort") {
        n.insert(Need::Escort);
    }
    if !s.skills.is_empty() {
        n.insert(Need::Skill);
    }
    // items to bring that no monster drops: gathered, handed out at the start, or got elsewhere
    for (item, _) in &t.collect {
        if t.drops.iter().any(|d| d.item == *item) || t.work_items.contains(item) {
            continue;
        }
        let gathered = q.gather_sources.get(item).is_some_and(|g| g.iter().any(|g| q.spawns.contains_key(g)));
        let sold = q.sold_by.get(item).is_some_and(|npcs| npcs.iter().any(|n| q.spawns.contains_key(n) && q.npc(*n).is_none_or(|npc| npc.serves(race))));
        n.insert(if gathered {
            Need::Gather
        } else if sold {
            Need::Buy
        } else if data.recipes.making(*item).any(|r| aion_data::professions::CRAFTS.contains(&r.skill) && r.for_race(race) && !r.limited && r.dp == 0 && r.skillpoint <= 399) {
            Need::Craft
        } else {
            Need::GetItem
        });
    }
    if t.step_buys.iter().any(|(i, _)| q.sold_by.contains_key(i)) {
        n.insert(Need::Buy);
    }
    // items with a get event: covered by the collect logic when dropped, gathered or handed out
    let covered = |i: &u32| t.work_items.contains(i) || t.drops.iter().any(|d| d.item == *i) || q.gather_sources.contains_key(i);
    if s.get_items.iter().any(|i| !covered(i)) {
        n.insert(Need::GetItem);
    }
    if !s.rings.is_empty() {
        n.insert(Need::FlyingRings);
    }
    for e in &s.events {
        match e.as_str() {
            "OnFlightPathEnd" => n.insert(Need::FlightPath),
            "OnEnterWindStream" => n.insert(Need::Windstream),
            "OnKillRanked" | "OnKillInWorld" | "OnKillInZone" => n.insert(Need::PvpKill),
            "OnQuestTimerEnd" => n.insert(Need::Timer),
            _ => false,
        };
    }
    if matches!(s.kind.as_str(), "kill_in_world" | "kill_in_zone") {
        n.insert(Need::PvpKill);
    }
    // maps of everything it involves
    let mut maps = BTreeSet::new();
    let npcs = s
        .start_npcs
        .iter()
        .chain(&s.end_npcs)
        .chain(&s.talk_npcs)
        .chain(&s.kill_npcs)
        .chain(&s.approach_npcs)
        .chain(&s.escort_targets)
        .chain(t.kills.iter().flat_map(|k| &k.npc_ids))
        .chain(t.drops.iter().map(|d| &d.npc));
    for &npc in npcs {
        if let Some(spots) = q.spawns.get(&npc) {
            maps.extend(spots.iter().map(|s| s.map_id));
        }
    }
    // a whole group without spawns: the quest script spawns them (found once in sight)
    let unspawned = |ids: &[u32]| !ids.is_empty() && ids.iter().all(|i| !q.spawns.contains_key(i));
    let drop_groups = t.collect.iter().map(|(item, _)| t.drops.iter().filter(|d| d.item == *item).map(|d| d.npc).collect::<Vec<u32>>());
    if unspawned(&s.start_npcs) || t.kills.iter().any(|k| unspawned(&k.npc_ids)) || drop_groups.into_iter().any(|g| unspawned(&g)) {
        n.insert(Need::ScriptSpawn);
    }
    if maps.len() > 1 {
        n.insert(Need::Travel);
    }
    if maps.iter().any(|m| data.travel.is_instance(*m)) {
        n.insert(Need::Instance);
    }
    // (quests that only have elites to kill are played, with a party: no need of their own)
    if let Some(need) = data.group_need(t.id).filter(|n| n.alliance || n.group_tag || n.instance.is_some()) {
        n.insert(if need.alliance { Need::Alliance } else { Need::Group });
    }
    n
}

pub fn wanted(t: &QuestTemplate, race: QuestRace) -> bool {
    (t.race == QuestRace::All || t.race == race) && (t.is_campaign() || t.is_side()) && !t.is_repeatable()
}

/// Flight transports and windstreams against the data the server checks them with.
fn travel_report(data: &GameData) -> String {
    let t = &data.travel;
    let mut out = String::from("== Travel\n");
    let flights: Vec<(u32, u32)> = t
        .teleporters
        .iter()
        .flat_map(|(npc, locs)| locs.iter().filter(|l| l.kind == aion_data::TeleportKind::Flight).map(move |l| (*npc, l.teleport_id)))
        .collect();
    let mut ids: Vec<u32> = flights.iter().map(|(_, id)| *id).collect();
    ids.sort_unstable();
    ids.dedup();
    let missing: Vec<u32> = ids.iter().copied().filter(|id| t.flypath(*id).is_none()).collect();
    out += &format!(
        "  flight transports: {} routes on {} teleporters, {} paths; without path data (the server refuses them): {:?}\n",
        flights.len(),
        flights.iter().map(|(n, _)| n).collect::<BTreeSet<_>>().len(),
        ids.len(),
        missing
    );
    let unspawned: BTreeSet<u32> = t.teleporters.keys().copied().filter(|n| !data.quests.spawns.contains_key(n)).collect();
    out += &format!("  teleporter NPCs without spawns: {}\n", unspawned.len());
    let streams: Vec<(&u32, &aion_data::FlyPath)> = t.flypaths.iter().filter(|(_, p)| p.is_windstream()).collect();
    let no_entry: Vec<u32> = streams.iter().filter(|(_, p)| !p.windstream.iter().any(|w| w.entry)).map(|(id, _)| **id).collect();
    let no_exit: Vec<u32> = streams.iter().filter(|(_, p)| !p.windstream.iter().any(|w| w.exit)).map(|(id, _)| **id).collect();
    out += &format!(
        "  windstreams: {} (entered at the first point that allows it, left at the last); without an entry point: {}, without an exit point: {}\n",
        streams.len(),
        no_entry.len(),
        no_exit.len()
    );
    let portals: usize = t.portals.values().map(|p| p.len()).sum();
    let no_loc = t.portals.values().flatten().filter(|p| !t.portal_locations.contains_key(&p.loc_id)).count();
    out += &format!("  portals: {} NPCs, {} destinations, {} without a location\n", t.portals.len(), portals, no_loc);
    out
}

/// Whether the bot can walk on and off every flight transport and arrive by teleport: the
/// teleporter's spawn spot and the landing on the navmesh, teleport destinations on the navmesh.
fn nav_report(data: &GameData, nav: &NavRegistry) -> String {
    let on_mesh = |map: u32, x: f32, y: f32, z: f32| nav.get(map).map(|m| m.snap([x, y, z]).is_some());
    let mut out = String::new();
    for (race, name) in [(QuestRace::Elyos, "Elyos"), (QuestRace::Asmodians, "Asmodians")] {
        let flights = crate::quests::flights(data, race);
        let (mut total, mut ok, mut no_mesh) = (0, 0, 0);
        let mut bad: Vec<String> = Vec::new();
        for (&map, list) in &flights {
            for f in list {
                total += 1;
                let start = on_mesh(map, f.start.x, f.start.y, f.start.z);
                let end = on_mesh(map, f.end.x, f.end.y, f.end.z);
                match (start, end) {
                    (Some(true), Some(true)) => ok += 1,
                    (None, _) | (_, None) => no_mesh += 1,
                    (s, e) => bad.push(format!("npc {} loc {} on {map} (start {}, landing {})", f.npc, f.loc_id, ok_str(s), ok_str(e))),
                }
            }
        }
        out += &format!("  {name} flight transports: {total} (route × teleporter spawn), {ok} walkable at both ends, {no_mesh} on maps without a navmesh, {} not:\n", bad.len());
        for b in &bad {
            out += &format!("    {b}\n");
        }
    }
    let t = &data.travel;
    let mut locs: Vec<u32> = t.teleporters.values().flatten().filter(|l| l.kind == aion_data::TeleportKind::Regular).map(|l| l.loc_id).collect();
    locs.sort_unstable();
    locs.dedup();
    let off: Vec<u32> = locs
        .iter()
        .copied()
        .filter(|id| t.teleport_locations.get(id).is_some_and(|p| on_mesh(p.map_id, p.x, p.y, p.z) == Some(false)))
        .collect();
    out += &format!("  teleport destinations: {}, off the navmesh: {:?}\n", locs.len(), off);
    out
}

fn ok_str(v: Option<bool>) -> &'static str {
    match v {
        Some(true) => "ok",
        Some(false) => "off mesh",
        None => "no mesh",
    }
}

/// `--audit-xp`: for each race at `level`, the quests and hunting spots that give the most
/// experience per hour as `--quests fastest` estimates them (before anything is measured; quest
/// times bots measured, from the ledger, are used when loaded).
pub fn xp_report(data: &std::sync::Arc<GameData>, level: u8) -> String {
    use std::fmt::Write;
    use aion_proto::game::types::Race;
    let mut out = String::new();
    let need = data.xp.need(level);
    for (race, name) in [(Race::Elyos, "Elyos"), (Race::Asmodian, "Asmodians")] {
        let mut brain = crate::quests::Brain::new(data.clone(), crate::quests::QuestFocus::Fastest, race, 0);
        brain.set_ledger(crate::xp::LEDGER.clone());
        let (quests, spots) = brain.xp_table(level);
        let _ = writeln!(out, "== {name}, level {level} ({need} XP to the next) ==");
        let _ = writeln!(out, "quests ({} startable within reach of the level), best first:", quests.len());
        let _ = writeln!(out, "{:>7} {:>10} {:>6} {:>10}  {:<8} name", "quest", "xp", "secs", "xp/hour", "kind");
        for (quest, e) in quests.iter().take(25) {
            let t = &data.quests.quests[quest];
            let kind = if t.is_campaign() { "mission" } else { "side" };
            let _ = writeln!(out, "{quest:>7} {:>10} {:>6} {:>10}  {kind:<8} {}", e.xp as u64, e.secs as u64, e.per_hour() as u64, t.name);
        }
        let _ = writeln!(out, "hunting spots ({}), best first:", spots.len());
        let _ = writeln!(out, "{:>10} {:>6} {:>6} {:>8} {:>10}  {:<5} monsters", "map", "x", "y", "xp/kill", "xp/hour", "packs");
        for (map, s, e) in spots.iter().take(15) {
            let names: Vec<String> = s.npcs.iter().filter_map(|n| data.quests.npc(*n)).map(|n| format!("{} ({})", n.name, n.level)).collect();
            let _ = writeln!(out, "{map:>10} {:>6} {:>6} {:>8} {:>10}  {:<5} {} spawns: {}", s.at.x as i32, s.at.y as i32, s.xp as u64, e.per_hour() as u64, if s.packed { "yes" } else { "no" }, s.spawns, names.join(", "));
        }
        out.push('\n');
    }
    out
}

pub fn report(data: &GameData, nav: Option<&NavRegistry>) -> String {
    let mut out = travel_report(data);
    if let Some(nav) = nav {
        out += &nav_report(data, nav);
    }
    for (race, name) in [(QuestRace::Elyos, "Elyos"), (QuestRace::Asmodians, "Asmodians")] {
        let mut quests: Vec<&QuestTemplate> = data.quests.quests.values().filter(|t| wanted(t, race)).collect();
        quests.sort_by_key(|t| t.id);
        // quests without server logic can't be started (the server never offers them)
        let no_logic = quests.iter().filter(|t| t.script.kind.is_empty()).count();
        quests.retain(|t| !t.script.kind.is_empty());
        let mut by_need: BTreeMap<Need, Vec<u32>> = BTreeMap::new();
        let (mut campaign, mut side, mut supported) = (0, 0, 0);
        let mut unsupported: Vec<(u32, String, Vec<Need>)> = Vec::new();
        for t in &quests {
            if t.is_campaign() {
                campaign += 1;
            } else {
                side += 1;
            }
            let n = needs(data, t, race);
            for need in &n {
                by_need.entry(*need).or_default().push(t.id);
            }
            let missing: Vec<Need> = n.iter().copied().filter(|n| !n.supported()).collect();
            if missing.is_empty() {
                supported += 1;
            } else {
                unsupported.push((t.id, t.name.clone(), missing));
            }
        }
        out += &format!(
            "== {name}: {} quests with server logic ({campaign} campaign, {side} side), {supported} supported, {} not; {no_logic} more without server logic (never offered)\n",
            quests.len(),
            unsupported.len()
        );
        for (need, ids) in &by_need {
            let mark = if need.supported() { "ok" } else { "--" };
            let sample: Vec<String> = ids.iter().take(6).map(|i| i.to_string()).collect();
            out += &format!("  {mark} {:<14} {:>5}  e.g. {}\n", format!("{need:?}"), ids.len(), sample.join(" "));
        }
        for (id, name, missing) in unsupported.iter().take(15) {
            out += &format!("  not supported: {id} {name}: {missing:?}\n");
        }
    }
    out
}
