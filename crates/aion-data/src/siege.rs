//! Fortresses, artifacts and their siege spawns: `siege/siege_locations.xml` (which locations are
//! fortresses or artifacts, on which map), `spawns/Sieges/*.xml` (what spawns per location, owner race and
//! mode) and the fortress zones (`zones/*.xml`, `zone_type="FORT"` with a `siege_id`).
//!
//! Server (`FortressSiege.onSiegeStart`): when a fortress turns vulnerable, the PEACE set of its
//! owner race goes and the SIEGE set comes: the boss (`abyss_type="BOSS"`), the gates
//! (`abyss_type="DOOR"`, `ai=fortressgate`, with the `static_id` of their geo door), the field
//! generator (`ai=siege_shieldnpc`: while it lives a shield kills enemies flying through it) and
//! guards. Of a fortress only the SIEGE sets are kept here. The race whose players do the most damage to the
//! boss before it dies takes the fortress; siege rewards go by abyss points earned inside the
//! FORT zone while the fortress is vulnerable.
//!
//! A stand-alone artifact (`ArtifactLocation.isStandAlone`: no fortress has its id) is always
//! vulnerable, and its PEACE set always stands: its SIEGE sets are empty, so PEACE is kept. Who does the
//! most damage to its protector (`abyss_type="BOSS"` too) takes it, and the new owner's set comes.

use std::collections::HashMap;
use std::path::Path;

use crate::quests::NpcTemplate;
use crate::travel::{each_element, parse, Prism};
use crate::motion::attr;
use crate::Result;

/// Who holds a fortress (`SiegeRace`, also the race byte of SM_SIEGE_LOCATION_INFO: 0, 1, 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SiegeRace {
    Elyos,
    Asmodians,
    Balaur,
}

impl SiegeRace {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "ELYOS" => Some(Self::Elyos),
            "ASMODIANS" => Some(Self::Asmodians),
            "BALAUR" => Some(Self::Balaur),
            _ => None,
        }
    }

    /// The race byte of SM_SIEGE_LOCATION_INFO.
    pub fn from_id(id: u8) -> Option<Self> {
        match id {
            0 => Some(Self::Elyos),
            1 => Some(Self::Asmodians),
            2 => Some(Self::Balaur),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SiegeSpawn {
    pub npc: u32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    /// The geo object the NPC stands for (gates: their door).
    pub static_id: Option<u32>,
}

/// What spawns in a fortress during a siege, or at an artifact, for one owner race.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SiegeSet {
    pub bosses: Vec<SiegeSpawn>,
    pub gates: Vec<SiegeSpawn>,
    /// Gates of another `abyss_type`, no way in of their own: the inner ones of 1221, the upper ones and pickets of 7011.
    pub more_gates: Vec<SiegeSpawn>,
    pub generators: Vec<SiegeSpawn>,
    /// Everything else (guards, towers, mines, gate stones, …).
    pub others: Vec<SiegeSpawn>,
}

impl SiegeSet {
    pub fn npc_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.bosses.iter().chain(&self.gates).chain(&self.more_gates).chain(&self.generators).chain(&self.others).map(|s| s.npc)
    }

    /// Files a spawn by what its NPC is in a siege.
    fn add(&mut self, spawn: SiegeSpawn, npc: Option<&NpcTemplate>) {
        let list = match (npc.map(|t| t.abyss_type.as_str()), npc.map(|t| t.ai.as_str())) {
            (Some("BOSS"), _) => &mut self.bosses,
            (Some("DOOR"), _) => &mut self.gates,
            (_, Some("fortressgate")) => &mut self.more_gates,
            (_, Some("siege_shieldnpc")) => &mut self.generators,
            _ => &mut self.others,
        };
        list.push(spawn);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fortress {
    pub id: u32,
    pub world: u32,
    /// The FORT zone (abyss points earned in it count for the siege).
    pub zone: Option<Prism>,
    /// SIEGE spawn set per owner race.
    pub sets: HashMap<SiegeRace, SiegeSet>,
    /// Level of the Balaur boss (the lower Abyss fortresses: 40; upper ones 50).
    pub boss_level: u8,
}

impl Fortress {
    pub fn inside(&self, x: f32, y: f32, z: f32) -> bool {
        self.zone.as_ref().is_some_and(|p| p.contains(x, y, z))
    }
}

/// An artifact that belongs to no fortress.
#[derive(Debug, Clone, PartialEq)]
pub struct Artifact {
    pub id: u32,
    pub world: u32,
    /// PEACE spawn set per owner race: `bosses` is the protector, `others` its guards and the artifact
    /// stone. The guards of the upper Abyss ones (1222 to 1243, 1401 to 1403) have no `abyss_type`.
    pub sets: HashMap<SiegeRace, SiegeSet>,
}

/// The fortress a teleport destination belongs to (`SiegeService.getSiegeIdByLocId`): the
/// server lets only the race holding it teleport there (`SiegeLocation.isCanTeleport`).
pub fn teleport_fortress(loc_id: u32) -> Option<u32> {
    Some(match loc_id {
        49 | 61 => 1011,
        36 | 54 => 1131,
        37 | 55 => 1132,
        39 | 56 => 1141,
        44 | 62 => 1211,
        45 | 57 | 72 | 75 => 1221,
        46 | 58 | 73 | 76 => 1231,
        47 | 59 | 74 | 77 => 1241,
        48 | 60 => 1251,
        90 => 2011,
        91 => 2021,
        93 => 3011,
        94 => 3021,
        322 | 323 | 358 | 359 => 7011,
        316 | 317 | 368 | 369 => 7012,
        370 | 371 => 7013,
        372 | 373 => 7014,
        _ => return None,
    })
}

#[derive(Debug, Clone, Default)]
pub struct SiegeData {
    pub fortresses: HashMap<u32, Fortress>,
    pub artifacts: HashMap<u32, Artifact>,
    /// Map → the zones no kisk may be placed in (`no_bind`).
    pub no_bind: HashMap<u32, Vec<Prism>>,
}

/// A zone with `flags` that forbid placing a kisk in it (`ToyPetSpawnAction.isPutKiskZone`: flags
/// above 0 without `ZoneAttributes.BIND`, bit 0; most zones have none).
fn no_bind(flags: i32) -> bool {
    flags > 0 && flags & 1 == 0
}

impl SiegeData {
    pub fn load(static_data: &Path, npcs: &HashMap<u32, NpcTemplate>) -> Result<Self> {
        let mut fortresses: HashMap<u32, Fortress> = HashMap::new();
        let mut artifacts: HashMap<u32, Artifact> = HashMap::new();
        each_element(&static_data.join("siege/siege_locations.xml"), |tag, e, _| {
            if tag != b"siege_location" {
                return;
            }
            let (Some(id), Some(world)) = (parse(e, b"id"), parse(e, b"world")) else { return };
            match attr(e, b"type").as_deref() {
                Some("FORTRESS") => {
                    fortresses.insert(id, Fortress { id, world, zone: None, sets: HashMap::new(), boss_level: 0 });
                }
                Some("ARTIFACT") => {
                    artifacts.insert(id, Artifact { id, world, sets: HashMap::new() });
                }
                _ => {}
            }
        })?;
        // spawns: <siege_spawn siege_id><siege_race race><siege_mod mod><spawn npc_id><spot …/>
        for path in xml_files(&static_data.join("spawns/Sieges")) {
            let (mut siege, mut race, mut mode, mut npc) = (None::<u32>, None::<SiegeRace>, None::<String>, None::<u32>);
            each_element(&path, |tag, e, _| match tag {
                b"siege_spawn" => siege = parse(e, b"siege_id"),
                b"siege_race" => race = attr(e, b"race").as_deref().and_then(SiegeRace::parse),
                b"siege_mod" => mode = attr(e, b"mod"),
                b"spawn" => npc = parse(e, b"npc_id"),
                b"spot" => {
                    let (Some(id), Some(race), Some(npc)) = (siege, race, npc) else { return };
                    let sets = match mode.as_deref() {
                        Some("SIEGE") => fortresses.get_mut(&id).map(|f| &mut f.sets),
                        Some("PEACE") => artifacts.get_mut(&id).map(|a| &mut a.sets),
                        _ => None,
                    };
                    let Some(sets) = sets else { return };
                    let spawn = SiegeSpawn {
                        npc,
                        x: parse(e, b"x").unwrap_or(0.0),
                        y: parse(e, b"y").unwrap_or(0.0),
                        z: parse(e, b"z").unwrap_or(0.0),
                        static_id: parse(e, b"static_id"),
                    };
                    sets.entry(race).or_default().add(spawn, npcs.get(&npc));
                }
                _ => {}
            })?;
        }
        // FORT zones: <zone siege_id zone_type="FORT"><points bottom top><point x y/>, and those where no
        // kisk may stand: <zone mapid flags>
        let mut no_bind_zones: HashMap<u32, Vec<Prism>> = HashMap::new();
        for path in xml_files(&static_data.join("zones")) {
            let mut cur: Option<(ZoneFor, Prism)> = None;
            let mut done: Vec<(ZoneFor, Prism)> = Vec::new();
            each_element(&path, |tag, e, _| match tag {
                b"zone" => {
                    done.extend(cur.take());
                    let zone = if attr(e, b"zone_type").as_deref() == Some("FORT") {
                        parse(e, b"siege_id").map(ZoneFor::Fort)
                    } else if parse(e, b"flags").is_some_and(no_bind) {
                        parse(e, b"mapid").map(ZoneFor::NoBind)
                    } else {
                        None
                    };
                    cur = zone.map(|z| (z, Prism { points: Vec::new(), bottom: 0.0, top: 0.0 }));
                }
                b"points" => {
                    if let Some((_, p)) = cur.as_mut() {
                        p.bottom = parse(e, b"bottom").unwrap_or(0.0);
                        p.top = parse(e, b"top").unwrap_or(0.0);
                    }
                }
                b"point" => {
                    if let Some((_, p)) = cur.as_mut() {
                        p.points.push([parse(e, b"x").unwrap_or(0.0), parse(e, b"y").unwrap_or(0.0)]);
                    }
                }
                _ => {}
            })?;
            done.extend(cur.take());
            for (zone, prism) in done {
                match zone {
                    ZoneFor::Fort(id) => {
                        if let Some(f) = fortresses.get_mut(&id) {
                            f.zone.get_or_insert(prism);
                        }
                    }
                    ZoneFor::NoBind(map) => no_bind_zones.entry(map).or_default().push(prism),
                }
            }
        }
        for f in fortresses.values_mut() {
            let boss = f.sets.get(&SiegeRace::Balaur).and_then(|s| s.bosses.first()).or_else(|| f.sets.values().find_map(|s| s.bosses.first()));
            f.boss_level = boss.and_then(|b| npcs.get(&b.npc)).map_or(0, |t| t.level);
        }
        Ok(Self { fortresses, artifacts, no_bind: no_bind_zones })
    }

    /// Whether a zone there forbids placing a kisk.
    pub fn kisk_forbidden(&self, map: u32, x: f32, y: f32, z: f32) -> bool {
        self.no_bind.get(&map).is_some_and(|zones| zones.iter().any(|p| p.contains(x, y, z)))
    }
}

/// What a zone is loaded for: a fortress's FORT zone (siege id), or one without kisks (map).
enum ZoneFor {
    Fort(u32),
    NoBind(u32),
}

fn xml_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<_> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "xml")).collect();
    files.sort();
    files
}
