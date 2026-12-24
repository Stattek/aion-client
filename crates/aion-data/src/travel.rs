//! Ways between and around maps: teleporter NPCs (`npc_teleporter.xml` + `teleport_location.xml`),
//! portals (`portals/portal_template2.xml` + `portal_loc.xml`), flight paths and windstreams
//! (`flypath_template.xml`), flying rings (`fly_rings/fly_rings.xml`), the map list
//! (`world_maps.xml`, how many players an instance takes from `instance_cooltimes.xml`) and where players may fly (`FLY` map flag, `FLY`/`NO_FLY` zones in
//! `zones/*.xml`).

use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;

use quick_xml::events::Event;
use quick_xml::Reader;
use regex::Regex;

use crate::motion::attr;
use crate::{read, DataError, Result};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub map_id: u32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeleportKind {
    /// Teleport with an animation (SM_TELEPORT_LOC → CM_TELEPORT_ANIMATION_DONE).
    Regular,
    /// Flight transport along a path (SM_EMOTION START_FLYTELEPORT → CM_MOVE_IN_AIR … → CM_EMOTION 7).
    Flight,
}

/// One destination of a teleporter NPC.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TeleLocation {
    pub loc_id: u32,
    pub kind: TeleportKind,
    /// Flight: the flight teleport id (template id × 1000 + n).
    pub teleport_id: u32,
    pub price: u32,
    /// Quest that must be completed first.
    pub required_quest: Option<u32>,
}

/// A teleport the server hard-codes for one NPC's dialog action (`DialogService.onDialogSelect`)
/// rather than taking from the static data. Instant (`TeleportAnimation.NONE`): no
/// SM_TELEPORT_LOC, the arrival is the own SM_PLAYER_INFO.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DialogTeleport {
    pub npc: u32,
    /// The dialog action that starts it (the NPC must offer it in `func_dialogs`, or the
    /// server drops the request).
    pub action: u16,
    pub to: Point,
}

/// `DialogAction.ENTER_PVP` / `LEAVE_PVP`.
pub const ENTER_PVP: u16 = 36;
pub const LEAVE_PVP: u16 = 37;

/// The capitals' (and Eltnen's) training arenas: walled in, entered and left only through
/// these NPCs. Pandaemonium: Garm takes you in, Gunnar out (Therf, quest 2945, is inside).
pub const DIALOG_TELEPORTS: [DialogTeleport; 6] = [
    DialogTeleport { npc: 204089, action: ENTER_PVP, to: Point { map_id: 120010000, x: 984.0, y: 1543.0, z: 222.1 } },
    DialogTeleport { npc: 204087, action: LEAVE_PVP, to: Point { map_id: 120010000, x: 1005.1, y: 1528.9, z: 222.1 } },
    DialogTeleport { npc: 203764, action: ENTER_PVP, to: Point { map_id: 110010000, x: 1462.5, y: 1326.1, z: 564.1 } },
    DialogTeleport { npc: 203875, action: LEAVE_PVP, to: Point { map_id: 110010000, x: 1470.3, y: 1343.5, z: 563.7 } },
    DialogTeleport { npc: 203981, action: ENTER_PVP, to: Point { map_id: 210020000, x: 439.3, y: 422.2, z: 274.3 } },
    DialogTeleport { npc: 203982, action: LEAVE_PVP, to: Point { map_id: 210020000, x: 446.2, y: 431.1, z: 274.5 } },
];

/// A portal NPC's destination.
#[derive(Debug, Clone, PartialEq)]
pub struct PortalPath {
    pub loc_id: u32,
    /// `ELYOS`, `ASMODIANS` or none (both).
    pub race: Option<String>,
    /// `portal_dialog`: the dialog action that starts the teleport; `portal_use`: none (the use bar does).
    pub dialog: Option<u16>,
    pub min_level: u8,
    /// `kinah` the portal takes.
    pub price: u32,
    /// `<quest_req>`s: quests one of which must be completed (or `step` reached) first (the Abyss
    /// gate statues: 1044 / 2042). Empty: open to all.
    pub quest_reqs: Vec<QuestReq>,
}

/// A portal path's `<quest_req>` (`PortalService.checkQuests`): met when the quest is complete,
/// or, with a `step` above 0, when the quest's var 0 has reached it. One met requirement of a
/// path's list opens it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuestReq {
    pub quest: u32,
    pub step: u8,
}

impl QuestReq {
    /// Done: `quest` completed (as a teleporter's `required_quest` wants it).
    pub fn done(quest: u32) -> Self {
        Self { quest, step: 0 }
    }
}

/// A flight path or windstream.
#[derive(Debug, Clone, PartialEq)]
pub struct FlyPath {
    pub start: Point,
    pub end: Point,
    pub seconds: f32,
    /// Windstreams: one point per second of the flight, with the points where it may be entered
    /// or left.
    pub windstream: Vec<WindstreamPoint>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindstreamPoint {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub entry: bool,
    pub exit: bool,
}

impl FlyPath {
    pub fn is_windstream(&self) -> bool {
        !self.windstream.is_empty()
    }

    /// Position after `ms` of flight: along the windstream points, or straight from start to end.
    pub fn position_at(&self, ms: u32) -> (f32, f32, f32) {
        if self.windstream.is_empty() {
            let t = (ms as f32 / (self.seconds * 1000.0).max(1.0)).min(1.0);
            let (s, e) = (self.start, self.end);
            return (s.x + (e.x - s.x) * t, s.y + (e.y - s.y) * t, s.z + (e.z - s.z) * t);
        }
        let i = (ms / 1000) as usize;
        let w = &self.windstream;
        if i + 1 >= w.len() {
            let p = w[w.len() - 1];
            return (p.x, p.y, p.z);
        }
        let t = (ms % 1000) as f32 / 1000.0;
        let (a, b) = (w[i], w[i + 1]);
        (a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t, a.z + (b.z - a.z) * t)
    }
}

/// A flying ring: passed by crossing its plane within `radius` of `center`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlyRing {
    pub map_id: u32,
    pub center: [f32; 3],
    /// Unit normal of the ring's plane (from its two in-plane points).
    pub normal: [f32; 3],
    pub radius: f32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MapInfo {
    pub name: String,
    pub instance: bool,
    /// Flying allowed on the whole map (`FLY` flag: the Abyss maps), except in `NO_FLY` zones.
    pub fly: bool,
    /// Instances: how many players may enter one (`instance_cooltimes.xml` `max_member_light/dark`,
    /// the smaller); `None` when not listed.
    pub max_members: Option<u8>,
    /// Instances: the levels that may enter, Elyos then Asmodians (`enter_min_level_light/dark`,
    /// `enter_max_level_light/dark`; 0 = no limit).
    pub enter_levels: [(u8, u8); 2],
    /// Instances: the id the server names its entry cooldown by (`instance_cooltime id`, as in
    /// SM_INSTANCE_INFO); 0 when not listed.
    pub cooltime_id: u32,
    /// Instances: entries allowed until the cooldown resets (`maxcount`); 0 = no limit (the
    /// server keeps no cooldown for them, `calculateInstanceEntranceCooltime`).
    pub max_entries: u32,
    /// The region (`world_type`): `ELYSEA`, `ASMODAE`, `ABYSS`, `BALAUREA`, `PANESTERRA`; empty
    /// when the server gives none (most instances, housing, Griffoen/Habrok).
    pub world_type: String,
}

/// Whether (x, y) is in the polygon.
pub(crate) fn in_polygon(points: &[[f32; 2]], x: f32, y: f32) -> bool {
    // even-odd ray cast (same as `Path2D.contains` for simple polygons)
    let mut inside = false;
    let n = points.len();
    for i in 0..n {
        let ([xi, yi], [xj, yj]) = (points[i], points[(i + n - 1) % n]);
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
    }
    inside
}

/// A polygon zone: inside when `bottom <= z <= top` and (x, y) is in the polygon (`PolyArea`).
#[derive(Debug, Clone, PartialEq)]
pub struct Prism {
    pub points: Vec<[f32; 2]>,
    pub bottom: f32,
    pub top: f32,
}

impl Prism {
    pub fn contains(&self, x: f32, y: f32, z: f32) -> bool {
        if z < self.bottom || z > self.top {
            return false;
        }
        in_polygon(&self.points, x, y)
    }
}

#[derive(Debug, Default)]
pub struct TravelData {
    /// Teleporter NPC id → destinations.
    pub teleporters: HashMap<u32, Vec<TeleLocation>>,
    pub teleport_locations: HashMap<u32, Point>,
    /// Portal NPC id → destinations.
    pub portals: HashMap<u32, Vec<PortalPath>>,
    pub portal_locations: HashMap<u32, Point>,
    /// Flight path / windstream template id (= flight teleport id / 1000) → path.
    pub flypaths: HashMap<u32, FlyPath>,
    pub rings: HashMap<String, FlyRing>,
    pub maps: HashMap<u32, MapInfo>,
    /// Obelisk NPC id → price of binding there (`bind_points/bind_points.xml`; -1 = free).
    pub bind_points: HashMap<u32, u32>,
    /// Map → `FLY` zones (flying allowed inside) and `NO_FLY` zones (never allowed inside).
    pub fly_zones: HashMap<u32, Vec<Prism>>,
    pub no_fly_zones: HashMap<u32, Vec<Prism>>,
}

fn xml_error(path: &Path, e: impl std::fmt::Display) -> DataError {
    DataError::Xml { path: path.into(), message: e.to_string() }
}

pub(crate) fn parse<T: std::str::FromStr>(e: &quick_xml::events::BytesStart, key: &[u8]) -> Option<T> {
    attr(e, key).and_then(|v| v.parse().ok())
}

/// Calls `f(tag, element, is_start)` for every element of an XML file (missing files are skipped).
pub(crate) fn each_element(path: &Path, mut f: impl FnMut(&[u8], &quick_xml::events::BytesStart, bool)) -> Result<()> {
    let Ok(text) = read(path) else { return Ok(()) };
    let mut reader = Reader::from_str(&text);
    loop {
        match reader.read_event().map_err(|e| xml_error(path, e))? {
            Event::Eof => return Ok(()),
            Event::Start(e) => f(e.name().as_ref(), &e, true),
            Event::Empty(e) => f(e.name().as_ref(), &e, false),
            _ => {}
        }
    }
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

impl TravelData {
    pub fn load(static_data: &Path) -> Result<Self> {
        let mut d = TravelData::default();

        let mut npcs: Vec<u32> = Vec::new();
        each_element(&static_data.join("npc_teleporter.xml"), |tag, e, _| match tag {
            b"teleporter_template" => npcs = attr(e, b"npc_ids").map(|v| v.split_whitespace().filter_map(|n| n.parse().ok()).collect()).unwrap_or_default(),
            b"telelocation" => {
                let loc = TeleLocation {
                    loc_id: parse(e, b"loc_id").unwrap_or(0),
                    kind: if attr(e, b"type").as_deref() == Some("FLIGHT") { TeleportKind::Flight } else { TeleportKind::Regular },
                    teleport_id: parse(e, b"teleportid").unwrap_or(0),
                    price: parse(e, b"price").unwrap_or(0),
                    required_quest: parse(e, b"required_quest"),
                };
                for n in &npcs {
                    d.teleporters.entry(*n).or_default().push(loc);
                }
            }
            _ => {}
        })?;
        each_element(&static_data.join("teleport_location.xml"), |tag, e, _| {
            if tag == b"teleloc_template" {
                if let Some(id) = parse(e, b"loc_id") {
                    let p = Point {
                        map_id: parse(e, b"mapid").unwrap_or(0),
                        x: parse(e, b"posX").unwrap_or(0.0),
                        y: parse(e, b"posY").unwrap_or(0.0),
                        z: parse(e, b"posZ").unwrap_or(0.0),
                    };
                    d.teleport_locations.insert(id, p);
                }
            }
        })?;

        let mut portal: Option<(u32, bool)> = None;
        each_element(&static_data.join("portals/portal_template2.xml"), |tag, e, _| match tag {
            b"portal_use" | b"portal_dialog" => portal = parse(e, b"npc_id").map(|n| (n, tag == b"portal_dialog")),
            // return scrolls (items, not NPCs): their paths used to go to the last dialog NPC
            b"portal_scroll" => portal = None,
            b"portal_path" => {
                if let Some((npc, is_dialog)) = portal {
                    d.portals.entry(npc).or_default().push(PortalPath {
                        loc_id: parse(e, b"loc_id").unwrap_or(0),
                        race: attr(e, b"race"),
                        dialog: if is_dialog { parse(e, b"dialog") } else { None },
                        min_level: parse(e, b"min_level").unwrap_or(0),
                        price: parse(e, b"kinah").unwrap_or(0),
                        quest_reqs: Vec::new(),
                    });
                }
            }
            b"quest_req" => {
                if let Some(path) = portal.and_then(|(npc, _)| d.portals.get_mut(&npc)).and_then(|p| p.last_mut()) {
                    if let Some(quest) = parse(e, b"quest_id") {
                        path.quest_reqs.push(QuestReq { quest, step: parse(e, b"quest_step").unwrap_or(0) });
                    }
                }
            }
            _ => {}
        })?;
        each_element(&static_data.join("portals/portal_loc.xml"), |tag, e, _| {
            if tag == b"portal_loc" {
                if let Some(id) = parse(e, b"loc_id") {
                    let p = Point {
                        map_id: parse(e, b"world_id").unwrap_or(0),
                        x: parse(e, b"x").unwrap_or(0.0),
                        y: parse(e, b"y").unwrap_or(0.0),
                        z: parse(e, b"z").unwrap_or(0.0),
                    };
                    d.portal_locations.insert(id, p);
                }
            }
        })?;

        let mut current: Option<u32> = None;
        each_element(&static_data.join("flypath_template.xml"), |tag, e, _| match tag {
            b"flypath_location" => {
                current = parse(e, b"id");
                if let Some(id) = current {
                    let f = |k: &[u8]| parse::<f32>(e, k).unwrap_or(0.0);
                    d.flypaths.insert(
                        id,
                        FlyPath {
                            start: Point { map_id: parse(e, b"sworld").unwrap_or(0), x: f(b"sx"), y: f(b"sy"), z: f(b"sz") },
                            end: Point { map_id: parse(e, b"eworld").unwrap_or(0), x: f(b"ex"), y: f(b"ey"), z: f(b"ez") },
                            seconds: f(b"time"),
                            windstream: Vec::new(),
                        },
                    );
                }
            }
            b"windstream_point" => {
                if let Some(p) = current.and_then(|id| d.flypaths.get_mut(&id)) {
                    p.windstream.push(WindstreamPoint {
                        x: parse(e, b"x").unwrap_or(0.0),
                        y: parse(e, b"y").unwrap_or(0.0),
                        z: parse(e, b"z").unwrap_or(0.0),
                        // both default to true (`WindstreamPoint`)
                        entry: attr(e, b"entry").as_deref() != Some("false"),
                        exit: attr(e, b"exit").as_deref() != Some("false"),
                    });
                }
            }
            _ => {}
        })?;

        let mut ring: Option<(String, FlyRing, [f32; 3])> = None;
        each_element(&static_data.join("fly_rings/fly_rings.xml"), |tag, e, _| {
            let p = |e: &quick_xml::events::BytesStart| [parse(e, b"x").unwrap_or(0.0), parse(e, b"y").unwrap_or(0.0), parse(e, b"z").unwrap_or(0.0f32)];
            match tag {
                b"fly_ring" => {
                    let r = FlyRing { map_id: parse(e, b"map").unwrap_or(0), center: [0.0; 3], normal: [0.0, 0.0, 1.0], radius: parse(e, b"radius").unwrap_or(5.0) };
                    ring = Some((attr(e, b"name").unwrap_or_default(), r, [0.0; 3]));
                }
                b"center" => {
                    if let Some((_, r, _)) = ring.as_mut() {
                        r.center = p(e);
                    }
                }
                b"p1" => {
                    if let Some((_, _, p1)) = ring.as_mut() {
                        *p1 = p(e);
                    }
                }
                b"p2" => {
                    if let Some((name, mut r, p1)) = ring.take() {
                        let (a, b) = (sub(p1, r.center), sub(p(e), r.center));
                        let n = [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
                        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                        if len > 0.0 {
                            r.normal = [n[0] / len, n[1] / len, n[2] / len];
                        }
                        d.rings.insert(name, r);
                    }
                }
                _ => {}
            }
        })?;

        each_element(&static_data.join("world_maps.xml"), |tag, e, _| {
            if tag == b"map" {
                if let Some(id) = parse(e, b"id") {
                    let name = attr(e, b"name").or_else(|| attr(e, b"cName")).unwrap_or_default();
                    let fly = attr(e, b"flags").is_some_and(|f| f.split_whitespace().any(|f| f == "FLY"));
                    let world_type = attr(e, b"world_type").unwrap_or_default();
                    d.maps.insert(id, MapInfo { name, instance: attr(e, b"instance").as_deref() == Some("true"), fly, max_members: None, enter_levels: [(0, 0); 2], cooltime_id: 0, max_entries: 0, world_type });
                }
            }
        })?;
        d.load_instance_caps(&static_data.join("instance_cooltimes/instance_cooltimes.xml"));
        d.load_fly_zones(&static_data.join("zones"))?;
        each_element(&static_data.join("bind_points/bind_points.xml"), |tag, e, _| {
            if tag == b"bind_point" {
                if let Some(npc) = parse(e, b"npcid") {
                    d.bind_points.insert(npc, parse::<i64>(e, b"price").unwrap_or(0).max(0) as u32);
                }
            }
        })?;
        Ok(d)
    }

    /// `<instance_cooltime worldId=… id=…>…<maxcount>c</maxcount><max_member_light>n</max_member_light>
    /// <max_member_dark>m</…>`.
    fn load_instance_caps(&mut self, path: &Path) {
        static RE_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^<instance_cooltime [^>]*\sid="(\d+)""#).unwrap());
        static RE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?s)<instance_cooltime [^>]*worldId="(\d+)".*?</instance_cooltime>"#).unwrap()
        });
        static RE_MAX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<max_member_(?:light|dark)>(\d+)<").unwrap());
        let Ok(text) = read(path) else { return };
        for c in RE.captures_iter(&text) {
            let Ok(id) = c[1].parse::<u32>() else { continue };
            let cap = RE_MAX.captures_iter(&c[0]).filter_map(|m| m[1].parse::<u32>().ok()).min();
            let level = |tag: &str| -> u8 {
                let open = format!("<{tag}>");
                c[0].split_once(&open).and_then(|(_, rest)| rest.split('<').next()).and_then(|v| v.trim().parse::<u32>().ok()).map_or(0, |v| v.min(255) as u8)
            };
            let cooltime_id = RE_ID.captures(&c[0]).and_then(|m| m[1].parse::<u32>().ok()).unwrap_or(0);
            let number = |tag: &str| -> u32 {
                let open = format!("<{tag}>");
                c[0].split_once(&open).and_then(|(_, rest)| rest.split('<').next()).and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0)
            };
            if let Some(m) = self.maps.get_mut(&id) {
                m.cooltime_id = cooltime_id;
                m.max_entries = number("maxcount");
            }
            if let (Some(m), Some(cap)) = (self.maps.get_mut(&id), cap) {
                m.max_members = Some(cap.min(255) as u8);
                m.enter_levels = [
                    (level("enter_min_level_light"), level("enter_max_level_light")),
                    (level("enter_min_level_dark"), level("enter_max_level_dark")),
                ];
            }
        }
    }

    fn load_fly_zones(&mut self, dir: &Path) -> Result<()> {
        let Ok(entries) = std::fs::read_dir(dir) else { return Ok(()) };
        let mut files: Vec<_> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "xml")).collect();
        files.sort();
        for path in files {
            // (map, no-fly, zone)
            let mut cur: Option<(u32, bool, Prism)> = None;
            let (fly, no_fly) = (&mut self.fly_zones, &mut self.no_fly_zones);
            each_element(&path, |tag, e, _| match tag {
                b"zone" => {
                    if let Some((map, nf, p)) = cur.take() {
                        (if nf { &mut *no_fly } else { &mut *fly }).entry(map).or_default().push(p);
                    }
                    cur = match attr(e, b"zone_type").as_deref() {
                        Some(t @ ("FLY" | "NO_FLY")) => {
                            parse(e, b"mapid").map(|m| (m, t == "NO_FLY", Prism { points: Vec::new(), bottom: 0.0, top: 0.0 }))
                        }
                        _ => None,
                    };
                }
                b"points" => {
                    if let Some((_, _, p)) = cur.as_mut() {
                        p.bottom = parse(e, b"bottom").unwrap_or(0.0);
                        p.top = parse(e, b"top").unwrap_or(0.0);
                    }
                }
                b"point" => {
                    if let Some((_, _, p)) = cur.as_mut() {
                        p.points.push([parse(e, b"x").unwrap_or(0.0), parse(e, b"y").unwrap_or(0.0)]);
                    }
                }
                _ => {}
            })?;
            if let Some((map, nf, p)) = cur.take() {
                (if nf { &mut self.no_fly_zones } else { &mut self.fly_zones }).entry(map).or_default().push(p);
            }
        }
        Ok(())
    }

    /// Whether a Daeva may fly at this point (`Creature.isInsideFlyZone`): not in a `NO_FLY` zone,
    /// and in a `FLY` zone or on a map with the `FLY` flag.
    pub fn can_fly_at(&self, map_id: u32, x: f32, y: f32, z: f32) -> bool {
        let inside = |zones: &HashMap<u32, Vec<Prism>>| zones.get(&map_id).is_some_and(|zs| zs.iter().any(|p| p.contains(x, y, z)));
        if inside(&self.no_fly_zones) {
            return false;
        }
        self.maps.get(&map_id).is_some_and(|m| m.fly) || inside(&self.fly_zones)
    }

    pub fn is_instance(&self, map_id: u32) -> bool {
        self.maps.get(&map_id).is_some_and(|m| m.instance)
    }

    /// For an instance, how many players may enter one (0 when not listed: no limit, no group
    /// needed); `None` for an open map.
    pub fn instance_cap(&self, map_id: u32) -> Option<u8> {
        self.maps.get(&map_id).filter(|m| m.instance).map(|m| m.max_members.unwrap_or(0))
    }

    /// An instance only one player may enter: a group can't come along.
    pub fn solo_instance(&self, map_id: u32) -> bool {
        self.maps.get(&map_id).is_some_and(|m| m.instance && m.max_members.is_some_and(|n| n <= 1))
    }

    /// An instance a group (not an alliance) enters: the server's `PortalService` takes exactly
    /// 3 and 6 players as group instances, anything else above one wants an alliance or league.
    pub fn group_instance(&self, map_id: u32) -> bool {
        self.maps.get(&map_id).is_some_and(|m| m.instance && matches!(m.max_members, Some(3 | 6)))
    }

    /// An instance that takes an alliance or a league (no group gets in).
    pub fn alliance_instance(&self, map_id: u32) -> bool {
        self.maps.get(&map_id).is_some_and(|m| m.instance && m.max_members.is_some_and(|n| n > 1 && n != 3 && n != 6))
    }

    /// The levels that may enter an instance (min, max; 0 = no limit), `(0, 0)` for other maps.
    pub fn instance_levels(&self, map_id: u32, elyos: bool) -> (u8, u8) {
        self.maps.get(&map_id).filter(|m| m.instance).map_or((0, 0), |m| m.enter_levels[if elyos { 0 } else { 1 }])
    }

    /// Whether a character of this level may enter the instance (`PortalService.checkEnterLevel`,
    /// without the portal path's own minimum).
    pub fn instance_level_ok(&self, map_id: u32, elyos: bool, level: u8) -> bool {
        let (min, max) = self.instance_levels(map_id, elyos);
        level >= min && (max == 0 || level <= max)
    }

    /// The id of an instance's entry cooldown (SM_INSTANCE_INFO) when it limits entries at all.
    pub fn instance_cooltime(&self, map_id: u32) -> Option<u32> {
        self.maps.get(&map_id).filter(|m| m.instance && m.cooltime_id != 0 && m.max_entries != 0).map(|m| m.cooltime_id)
    }

    /// The instance an entry cooldown id belongs to.
    pub fn instance_of_cooltime(&self, cooltime_id: u32) -> Option<u32> {
        self.maps.iter().find(|(_, m)| m.instance && m.cooltime_id == cooltime_id && cooltime_id != 0).map(|(id, _)| *id)
    }

    /// The flight path of a flight teleport id (`FlyPathEntry` = id / 1000).
    pub fn flypath(&self, teleport_id: u32) -> Option<&FlyPath> {
        self.flypaths.get(&(teleport_id / 1000))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prism_contains() {
        let p = Prism { points: vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]], bottom: 100.0, top: 200.0 };
        assert!(p.contains(5.0, 5.0, 150.0));
        assert!(!p.contains(5.0, 5.0, 99.0));
        assert!(!p.contains(11.0, 5.0, 150.0));
        let mut d = TravelData::default();
        d.maps.insert(1, MapInfo { fly: true, ..Default::default() });
        d.no_fly_zones.insert(1, vec![p.clone()]);
        d.fly_zones.insert(2, vec![p]);
        assert!(d.can_fly_at(1, 50.0, 50.0, 150.0) && !d.can_fly_at(1, 5.0, 5.0, 150.0));
        assert!(d.can_fly_at(2, 5.0, 5.0, 150.0) && !d.can_fly_at(2, 50.0, 5.0, 150.0));
    }

    #[test]
    fn windstream_positions() {
        let p = |x| WindstreamPoint { x, y: 0.0, z: 0.0, entry: false, exit: false };
        let path = FlyPath {
            start: Point { map_id: 1, x: 0.0, y: 0.0, z: 0.0 },
            end: Point { map_id: 1, x: 20.0, y: 0.0, z: 0.0 },
            seconds: 2.0,
            windstream: vec![p(0.0), p(10.0), p(20.0)],
        };
        assert_eq!(path.position_at(1500).0, 15.0);
        assert_eq!(path.position_at(9000).0, 20.0);
        let flight = FlyPath { windstream: vec![], ..path };
        assert_eq!(flight.position_at(1000).0, 10.0);
    }
}
