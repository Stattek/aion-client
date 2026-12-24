//! Hand-written guides through instances whose way the quest data doesn't tell: which boss
//! carries the key to which door, who must be dead before a room is entered. A guide is a list of
//! steps in order, each with the facts that show it is done; `Guide::next_step` is the first one
//! that isn't. What a bot does about a step is not decided here.
//!
//! From the server: the instance handler (`handlers/instance/*.java`), the quest handlers, the
//! spawns, the key drops, `staticdoors`, `portals` and the zones. The tests hold the guides
//! against those files; `crates/aion-bot/tests/guide_routes.rs` walks them on the navmesh.

use crate::travel::in_polygon;

/// x, y, z.
pub type Place = [f32; 3];

/// A zone of the map: a polygon on the ground between two heights.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    /// The zone's name in `zones/*.xml`.
    pub zone: &'static str,
    pub points: &'static [[f32; 2]],
    pub bottom: f32,
    pub top: f32,
}

impl Area {
    pub fn contains(&self, [x, y, z]: Place) -> bool {
        (self.bottom..=self.top).contains(&z) && in_polygon(self.points, x, y)
    }
}

/// Something that can be true in a run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fact {
    /// The item is in the cube. (Keys go when their door is opened, or when they are handed over.)
    Holds(u32),
    /// The door was seen open. (Out of sight its state is unknown: that says nothing.)
    Open(u32),
    /// The NPC is dead (`Run::dead`).
    Dead(u32),
    /// The NPC was seen (`Run::seen`).
    Seen(u32),
    /// The quest's var 0 is this or more, or the quest is ready to hand in.
    Var(u8),
    /// The quest is ready to hand in.
    Reward,
    /// We stand in there.
    In(&'static Area),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// Kill the NPC, and loot what it drops.
    Kill,
    /// Talk to the NPC (or use the object) about the quest.
    Talk,
    /// Go through the portal, to elsewhere on this map.
    Portal,
    /// Go through the portal, out of the instance.
    Exit,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    pub name: &'static str,
    pub act: Act,
    pub npc: u32,
    /// Where the NPC is (some are in no spawn list: the instance's script puts them there).
    pub at: Place,
    /// Where the step puts us, when it teleports us on this map.
    pub lands: Option<Place>,
    /// Any one of these shows that the step is done, or no longer needed: what it gives us and
    /// what only comes after it.
    pub done: &'static [Fact],
}

/// How far the guide's quest is, once it is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// Status START, with this in var 0.
    At(u8),
    /// Status REWARD.
    Reward,
}

/// What we know of a run through the instance. NPCs by template id; what was seen counts for
/// this visit only, and a new instance starts afresh.
pub trait Run {
    /// Where the guide's quest stands; `None`: not taken.
    fn progress(&self) -> Option<Progress>;
    fn holds(&self, item: u32) -> bool;
    /// The door's state as last seen; `None`: not seen.
    fn door_open(&self, door: u32) -> Option<bool>;
    /// Seen dead, or not there when we looked (nothing respawns in there, and the instance's
    /// script takes a missing NPC for a dead one too).
    fn dead(&self, npc: u32) -> bool;
    /// Seen at any time, dead or alive.
    fn seen(&self, npc: u32) -> bool;
    fn position(&self) -> Place;
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Guide {
    pub map: u32,
    /// The quests it is for (one per race).
    pub quests: &'static [u32],
    /// Where the instance starts.
    pub entrance: Place,
    /// In order. The last one is the way out.
    pub steps: &'static [Step],
    /// Any of these, with the quest not ready to hand in: it can't be finished in this instance.
    pub lost: &'static [Fact],
}

impl Fact {
    pub fn holds(&self, run: &impl Run) -> bool {
        match *self {
            Fact::Holds(item) => run.holds(item),
            Fact::Open(door) => run.door_open(door) == Some(true),
            Fact::Dead(npc) => run.dead(npc),
            Fact::Seen(npc) => run.seen(npc),
            Fact::Var(n) => match run.progress() {
                Some(Progress::At(var)) => var >= n,
                Some(Progress::Reward) => true,
                None => false,
            },
            Fact::Reward => run.progress() == Some(Progress::Reward),
            Fact::In(area) => area.contains(run.position()),
        }
    }
}

impl Step {
    pub fn done(&self, run: &impl Run) -> bool {
        self.done.iter().any(|f| f.holds(run))
    }
}

impl Guide {
    /// The first step not done. `None` when the quest isn't on its way in here (not taken, or set
    /// back to var 0 by a death: only its giver starts it again, with a new instance), and when
    /// the run is lost.
    ///
    /// A `Kill` step can come up with its target dead already: the key is still on the corpse, or
    /// lost. Whoever follows the guide loots, and gives up when that doesn't help.
    pub fn next_step(&self, run: &impl Run) -> Option<&'static Step> {
        if matches!(run.progress(), None | Some(Progress::At(0))) || self.is_lost(run) {
            return None;
        }
        self.steps.iter().find(|s| !s.done(run))
    }

    /// Whether the quest can't be finished in this instance any more: out, and in again.
    pub fn is_lost(&self, run: &impl Run) -> bool {
        run.progress() != Some(Progress::Reward) && self.lost.iter().any(|f| f.holds(run))
    }

    /// The items its steps are about: keys, to be kept whatever they are worth.
    pub fn items(&self) -> impl Iterator<Item = u32> {
        self.steps.iter().flat_map(|s| s.done).filter_map(|f| match f {
            Fact::Holds(item) => Some(*item),
            _ => None,
        })
    }

    /// The way out of the instance.
    pub fn exit(&self) -> Option<&'static Step> {
        self.steps.iter().find(|s| s.act == Act::Exit)
    }
}

/// The guide for an instance map.
pub fn on_map(map: u32) -> Option<&'static Guide> {
    GUIDES.iter().find(|g| g.map == map)
}

pub static GUIDES: &[Guide] = &[KROMEDES_TRIAL];

/// The first one in here makes the script look who is dead, once.
static KALIGA_TREASURY: Area = Area {
    zone: "KALIGA_TREASURY_300230000",
    points: &[[590.28046, 748.45013], [588.5273, 770.65393], [588.5683, 782.9291], [591.99005, 799.6043], [689.82495, 802.2529], [689.9458, 749.43054]],
    bottom: 213.5559,
    top: 243.5559,
};

/// Kromede's Trial, for "Nightmare in Shining Armor" (Elyos) and "Into the Unknown" (Asmodians).
/// Entering puts the quest at var 1; a death puts it back to 0 and revives us inside.
///
/// Hamam, Angerr and Wyr must be dead when the treasury is first entered. Then Shadow Judge
/// Kaliga (217005) comes, whom the quest counts; else Kaliga the Unjust (217006), whom it doesn't.
/// All three are elites, so they come after Robstin's corpse, which gives an hour of 1000 more HP
/// and MP (skill 19288).
const KROMEDES_TRIAL: Guide = Guide {
    map: 300230000,
    quests: &[18602, 28602],
    entrance: [244.98566, 244.14162, 189.52058],
    steps: &[
        Step {
            name: "Petrahulk Gatekeeper, for the key of the temple vault",
            act: Act::Kill,
            npc: 216967,
            at: [392.146, 209.73, 145.892],
            lands: None,
            done: &[Fact::Holds(185000098), Fact::Open(2), Fact::Holds(185000109), Fact::Var(2)],
        },
        Step {
            name: "Divine Hisen, for the Relic Key",
            act: Act::Kill,
            npc: 216968,
            at: [352.21, 170.31, 146.22],
            lands: None,
            done: &[Fact::Holds(185000109), Fact::Var(2)],
        },
        Step {
            name: "Maga's Potion, to the manor",
            act: Act::Talk,
            npc: 730308,
            at: [350.282, 168.371, 148.178],
            lands: Some([687.56116, 681.68225, 200.28648]),
            done: &[Fact::Var(2)],
        },
        Step {
            name: "Warden Baal, for the key of the dungeon grate",
            act: Act::Kill,
            npc: 216980,
            at: [688.73, 643.12, 200.1199],
            lands: None,
            done: &[Fact::Holds(185000099), Fact::Open(326), Fact::Holds(185000100), Fact::Open(325), Fact::Var(3)],
        },
        Step {
            name: "Manor Guard Captain, for the key of the dungeon door",
            act: Act::Kill,
            npc: 216981,
            at: [739.618, 532.058, 199.318],
            lands: None,
            done: &[Fact::Holds(185000100), Fact::Open(325), Fact::Var(3)],
        },
        Step {
            name: "Robstin's Corpse",
            act: Act::Talk,
            npc: 700939,
            at: [656.92, 585.74, 199.04],
            lands: None,
            done: &[Fact::Var(3)],
        },
        Step {
            name: "Hamam the Torturer",
            act: Act::Kill,
            npc: 216982,
            at: [750.314, 625.116, 197.545],
            lands: None,
            done: &[Fact::Dead(216982), Fact::In(&KALIGA_TREASURY), Fact::Reward],
        },
        Step {
            name: "Lady Angerr",
            act: Act::Kill,
            npc: 217000,
            at: [512.492, 571.46, 216.889],
            lands: None,
            done: &[Fact::Dead(217000), Fact::In(&KALIGA_TREASURY), Fact::Reward],
        },
        Step {
            name: "Justicetaker Wyr",
            act: Act::Kill,
            npc: 217002,
            at: [567.989, 835.774, 225.826],
            lands: None,
            done: &[Fact::Dead(217002), Fact::In(&KALIGA_TREASURY), Fact::Reward],
        },
        Step {
            name: "Secret Safe Door, into the treasury",
            act: Act::Portal,
            npc: 700924,
            at: [588.077, 774.257, 217.883],
            lands: Some([593.46, 774.0, 215.58]),
            done: &[Fact::In(&KALIGA_TREASURY), Fact::Reward],
        },
        Step {
            name: "Shadow Judge Kaliga",
            act: Act::Kill,
            npc: 217005,
            at: [669.214, 774.387, 216.88],
            lands: None,
            done: &[Fact::Reward],
        },
        Step { name: "Emergency Exit", act: Act::Exit, npc: 700928, at: [679.964, 774.286, 216.854], lands: None, done: &[] },
    ],
    lost: &[Fact::Seen(217006)],
};

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;

    use regex::Regex;

    use super::*;
    use crate::{DoorData, QuestData, TravelData};

    #[derive(Clone)]
    struct Visit {
        progress: Option<Progress>,
        items: HashSet<u32>,
        doors: HashMap<u32, bool>,
        dead: HashSet<u32>,
        seen: HashSet<u32>,
        at: Place,
    }

    impl Run for Visit {
        fn progress(&self) -> Option<Progress> {
            self.progress
        }
        fn holds(&self, item: u32) -> bool {
            self.items.contains(&item)
        }
        fn door_open(&self, door: u32) -> Option<bool> {
            self.doors.get(&door).copied()
        }
        fn dead(&self, npc: u32) -> bool {
            self.dead.contains(&npc)
        }
        fn seen(&self, npc: u32) -> bool {
            self.seen.contains(&npc)
        }
        fn position(&self) -> Place {
            self.at
        }
    }

    fn kromede() -> &'static Guide {
        on_map(300230000).unwrap()
    }

    fn at_the_start() -> Visit {
        Visit { progress: Some(Progress::At(1)), items: HashSet::new(), doors: HashMap::new(), dead: HashSet::new(), seen: HashSet::new(), at: kromede().entrance }
    }

    fn next(v: &Visit) -> Option<u32> {
        kromede().next_step(v).map(|s| s.npc)
    }

    #[test]
    fn a_run_from_start_to_end() {
        let mut v = at_the_start();
        assert_eq!(next(&v), Some(216967));
        // dead, its key not looted yet: still at it
        v.dead.insert(216967);
        v.doors.insert(2, false);
        assert_eq!(next(&v), Some(216967));
        v.items.insert(185000098);
        assert_eq!(next(&v), Some(216968));
        // the door takes the key
        v.items.clear();
        v.doors.insert(2, true);
        assert_eq!(next(&v), Some(216968));
        v.items.insert(185000109);
        assert_eq!(next(&v), Some(730308));
        // the potion takes the Relic Key and puts us in the manor
        v.items.clear();
        v.progress = Some(Progress::At(2));
        v.at = [687.56, 681.68, 200.29];
        assert_eq!(next(&v), Some(216980));
        v.items.insert(185000099);
        assert_eq!(next(&v), Some(216981));
        v.items.clear();
        v.doors.extend([(326, true), (325, false)]);
        assert_eq!(next(&v), Some(216981));
        v.items.insert(185000100);
        assert_eq!(next(&v), Some(700939));
        v.items.clear();
        v.doors.insert(325, true);
        assert_eq!(next(&v), Some(700939));
        v.progress = Some(Progress::At(3));
        for (npc, then) in [(216982, 217000), (217000, 217002), (217002, 700924)] {
            assert_eq!(next(&v), Some(npc));
            v.dead.insert(npc);
            assert_eq!(next(&v), Some(then));
        }
        v.at = [593.46, 774.0, 215.58];
        assert_eq!(next(&v), Some(217005));
        v.progress = Some(Progress::Reward);
        assert_eq!(next(&v), Some(700928));
        assert_eq!(kromede().exit().unwrap().npc, 700928);
    }

    #[test]
    fn with_doors_out_of_sight() {
        // no door seen: the quest and the keys have to tell
        let mut v = at_the_start();
        v.items.insert(185000109);
        assert_eq!(next(&v), Some(730308), "the Relic Key is behind door 2");
        v.items.clear();
        v.progress = Some(Progress::At(2));
        v.items.insert(185000100);
        assert_eq!(next(&v), Some(700939), "the captain is behind door 326");
        v.items.clear();
        v.doors.insert(325, true);
        assert_eq!(next(&v), Some(700939), "its key is from the captain");
        v.doors.clear();
        v.progress = Some(Progress::At(3));
        assert_eq!(next(&v), Some(216982), "the corpse is behind both");
        // a door seen shut is no proof either
        v.progress = Some(Progress::At(2));
        v.doors.insert(326, false);
        assert_eq!(next(&v), Some(216980));
    }

    #[test]
    fn the_three_elites_in_any_order() {
        let mut v = at_the_start();
        v.progress = Some(Progress::At(3));
        v.dead.insert(217002);
        assert_eq!(next(&v), Some(216982));
        v.dead.insert(216982);
        assert_eq!(next(&v), Some(217000), "not into the treasury with one alive");
        v.dead.insert(217000);
        assert_eq!(next(&v), Some(700924));
        // one killed early doesn't bring the others forward
        v.progress = Some(Progress::At(2));
        assert_eq!(next(&v), Some(216980));
    }

    #[test]
    fn no_step_after_a_death_or_without_the_quest() {
        let mut v = at_the_start();
        v.dead.extend([216967, 216968]);
        v.doors.insert(2, true);
        v.items.insert(185000109);
        assert_eq!(next(&v), Some(730308));
        v.progress = Some(Progress::At(0));
        assert_eq!(next(&v), None);
        v.progress = None;
        assert_eq!(next(&v), None);
        assert!(!kromede().is_lost(&v));
    }

    #[test]
    fn the_wrong_kaliga() {
        let mut v = at_the_start();
        v.progress = Some(Progress::At(3));
        v.at = [593.46, 774.0, 215.58];
        v.seen.insert(217005);
        assert!(!kromede().is_lost(&v));
        assert_eq!(next(&v), Some(217005));
        v.seen.insert(217006);
        assert!(kromede().is_lost(&v));
        assert_eq!(next(&v), None);
        v.progress = Some(Progress::Reward);
        assert!(!kromede().is_lost(&v));
        assert_eq!(next(&v), Some(700928));
    }

    #[test]
    fn inside_the_treasury() {
        assert!(KALIGA_TREASURY.contains([593.46, 774.0, 215.58]) && KALIGA_TREASURY.contains([669.2, 774.4, 216.9]));
        // in front of the safe door; the floor above the treasury's height
        assert!(!KALIGA_TREASURY.contains([586.6, 774.3, 215.6]) && !KALIGA_TREASURY.contains([640.0, 774.0, 250.0]));
    }

    fn near(a: Place, b: Place) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() < 0.5)
    }

    fn static_data() -> Option<PathBuf> {
        std::env::var_os("AION_STATIC_DATA").map(PathBuf::from)
    }

    /// Spawns, talks, portals and zones of every guide against the server's data.
    #[test]
    fn guides_match_the_server() {
        let Some(dir) = static_data() else { return };
        let quests = QuestData::load(&dir).unwrap();
        let travel = TravelData::load(&dir).unwrap();
        for g in GUIDES {
            assert!(travel.is_instance(g.map));
            assert!(travel.portal_locations.values().any(|p| p.map_id == g.map && near([p.x, p.y, p.z], g.entrance)), "entrance");
            assert_eq!(g.steps.last().map(|s| s.act), Some(Act::Exit));
            for step in g.steps {
                let npc = quests.npc(step.npc).unwrap_or_else(|| panic!("{step:?}"));
                assert!(step.name.to_lowercase().starts_with(&npc.name.to_lowercase()), "{} is {}", step.name, npc.name);
                let fights = matches!(npc.ai.as_str(), "aggressive" | "summoner");
                assert_eq!(fights, step.act == Act::Kill, "{} is {}", step.name, npc.ai);
                let spots: Vec<Place> = quests.spots(step.npc, g.map).map(|s| [s.x, s.y, s.z]).collect();
                match &spots[..] {
                    [at] => assert!(near(*at, step.at), "{} is at {at:?}", step.name),
                    // (`kaligas_script` has where)
                    [] => assert_eq!(step.npc, 217005, "{} is in no spawn list", step.name),
                    _ => panic!("{} has several spots", step.name),
                }
                let portals: Vec<_> = travel.portals.get(&step.npc).into_iter().flatten().map(|p| travel.portal_locations[&p.loc_id]).collect();
                match step.act {
                    Act::Portal => assert!(portals.len() == 1 && portals.iter().all(|p| p.map_id == g.map && near([p.x, p.y, p.z], step.lands.unwrap()))),
                    Act::Exit => assert!(!portals.is_empty() && portals.iter().all(|p| p.map_id != g.map)),
                    Act::Kill | Act::Talk => assert!(portals.is_empty()),
                }
                if step.act == Act::Talk {
                    for q in g.quests {
                        assert!(quests.quests[q].script.talk_npcs.contains(&step.npc), "{q}: {}", step.name);
                    }
                }
            }
            let zones = std::fs::read_to_string(dir.join(format!("zones/zones_{}.xml", g.map))).unwrap();
            for area in g.steps.iter().flat_map(|s| s.done).filter_map(|f| if let Fact::In(a) = f { Some(*a) } else { None }) {
                let zone = zones.split("</zone>").find(|z| z.contains(&format!("name=\"{}\"", area.zone))).unwrap();
                let numbers = |re: &str| -> Vec<Vec<f32>> {
                    Regex::new(re).unwrap().captures_iter(zone).map(|c| c.iter().skip(1).map(|v| v.unwrap().as_str().parse().unwrap()).collect()).collect()
                };
                assert_eq!(numbers(r#"<points bottom="([\d.]+)" top="([\d.]+)""#), [[area.bottom, area.top]]);
                assert_eq!(numbers(r#"<point x="([\d.]+)" y="([\d.]+)""#), area.points);
            }
        }
    }

    /// Every key a guide waits for drops from the step's monster, always, and opens the door the
    /// guide takes as the sign of its use.
    #[test]
    fn keys_drop_where_the_guides_say() {
        let Some(dir) = static_data() else { return };
        let doors = DoorData::load_all(&dir).unwrap();
        let rules = std::fs::read_to_string(dir.join("global_drops/rules/instances/rules_map_kromedes_trial.xml")).unwrap();
        let g = kromede();
        let mut found = Vec::new();
        for step in g.steps.iter().filter(|s| s.act == Act::Kill) {
            let Some(Fact::Holds(key)) = step.done.first() else { continue };
            let mut drops = DoorData::default();
            drops.add_drops(&rules, &[*key].into_iter().collect());
            assert_eq!(drops.key_sources[key], [(g.map, step.npc)], "{}", step.name);
            let rule = rules.split("</gd_rule>").find(|r| r.contains(&format!("gd_item id=\"{key}\""))).unwrap();
            assert!(rule.contains("chance=\"100\""), "{}", step.name);
            let door = doors.on_map(g.map).iter().find(|d| d.key_item() == Some(*key)).map(|d| d.id);
            if let Some(door) = door {
                assert_eq!(step.done[1], Fact::Open(door), "{}", step.name);
            }
            found.push((*key, door));
        }
        assert_eq!(found, [(185000098, Some(2)), (185000109, None), (185000099, Some(326)), (185000100, Some(325))]);
    }

    /// The instance's script: who comes in the treasury, and what it wants dead for that.
    #[test]
    fn kaligas_script() {
        let Some(dir) = static_data() else { return };
        let java = std::fs::read_to_string(dir.join("../handlers/instance/KromedesTrialInstance.java")).unwrap();
        let g = kromede();
        let kaliga = g.steps.iter().find(|s| s.npc == 217005).unwrap();
        let treasury = java.split("case \"").find(|c| c.starts_with(KALIGA_TREASURY.zone)).and_then(|c| c.split("break;").next()).unwrap();
        let ids = |re: &str| -> HashSet<u32> { Regex::new(re).unwrap().captures_iter(treasury).map(|c| c[1].parse().unwrap()).collect() };
        let elites: HashSet<u32> = g.steps.iter().filter(|s| matches!(s.done.first(), Some(Fact::Dead(n)) if *n == s.npc)).map(|s| s.npc).collect();
        assert_eq!(ids(r"instance\.getNpc\((\d+)\)"), elites);
        let spawn = Regex::new(r"spawn\((\d+), ([\d.]+)f, ([\d.]+)f, ([\d.]+)f").unwrap();
        let at = |npc: u32| spawn.captures_iter(treasury).find(|c| c[1].parse() == Ok(npc)).map(|c| [2, 3, 4].map(|i| c[i].parse::<f32>().unwrap()));
        assert!(near(at(kaliga.npc).unwrap(), kaliga.at));
        for f in g.lost {
            let Fact::Seen(npc) = f else { panic!("{f:?}") };
            assert!(at(*npc).is_some());
        }
    }
}
