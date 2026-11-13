//! Doors. The navmesh has none (door meshes can despawn and are left out when it is built), so
//! a path runs through a doorway whether the door is open or not, and the server doesn't stop a
//! character from walking through a closed one either. A player couldn't, so:
//!
//! - a closed door we can open (clickable, no key or its key in the cube) is opened when our way
//!   leads through it and we are close: CM_OPEN_STATICDOOR with its static id. The server wants
//!   us within 5 m of the door's mesh, takes the key on the first opening and tells everyone
//!   around with SM_EMOTION OPEN_DOOR;
//! - a closed door we can't open (a script's door: a boss must die or a lever be pulled first; a
//!   locked one whose key we don't have) is a wall: paths through it count as no path, and a
//!   walk that comes up to one stops there.
//!
//! Door states come with SM_GATHERABLE_INFO as doors come into sight (`World::doors`); a door
//! not seen yet has no say, the bot walks up and looks. The boxes of the doors' meshes are in
//! `nav/doors.txt` (`aion-nav-build --doors`); without that file doors are ignored.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_data::DoorTemplate;
use aion_nav::DoorBox;
use aion_proto::game::cm;
use aion_proto::game::types::Position;
use tracing::{debug, info};

use super::{Bot, State};

/// `STR_CANNOT_OPEN_DOOR_NEED_KEY_ITEM`.
pub(super) const MSG_NEED_KEY: u32 = 1300723;
/// A path within this distance of a door's mesh (sideways) goes through its doorway.
const DOOR_PAD: f32 = 0.4;
/// We open a door from this close to its mesh (the server allows 5 m).
const OPEN_FROM: f32 = 4.0;
/// How far along our way we look for doors.
const LOOK_AHEAD: [f32; 4] = [1.5, 3.0, 4.5, 6.0];
/// A door asked to open is asked again after this long if it still stands closed in our way.
const ASK_AGAIN: Duration = Duration::from_secs(3);
/// A door the server wouldn't open for us counts as shut for this long.
const REFUSED_FOR: Duration = Duration::from_secs(5 * 60);

/// What a door is to us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Standing {
    /// Not seen yet: no say.
    Unknown,
    Open,
    /// Closed, and ours to open.
    Opens,
    /// Closed for us: a wall.
    Shut,
}

/// `open`: the door's state as last seen; `refused`: the server wouldn't open it for us lately.
pub(super) fn standing(template: Option<&DoorTemplate>, open: Option<bool>, has_key: impl Fn(u32) -> bool, refused: bool) -> Standing {
    match (open, template) {
        (None, _) => Standing::Unknown,
        (Some(true), _) => Standing::Open,
        (Some(false), Some(t)) if !refused && t.opens_for(has_key) => Standing::Opens,
        (Some(false), _) => Standing::Shut,
    }
}

/// Whether the way from `from` along `corners` goes through the door's box.
pub(super) fn path_crosses(door: &DoorBox, from: [f32; 3], corners: &[[f32; 3]]) -> bool {
    let mut a = from;
    corners.iter().any(|&b| {
        let hit = door.crossed_by(a, b, DOOR_PAD);
        a = b;
        hit
    })
}

#[derive(Debug, Default)]
pub(super) struct DoorPlan {
    /// The map the notes below are about.
    map: u32,
    /// Doors we asked to open, and when.
    asked: HashMap<u32, Instant>,
    /// Doors the server wouldn't open for us (no key after all), and when.
    refused: HashMap<u32, Instant>,
    /// The door of our last request.
    last_asked: Option<u32>,
    /// The shut door last logged as in our way.
    logged: Option<u32>,
}

fn xyz(p: &Position) -> [f32; 3] {
    [p.x, p.y, p.z]
}

impl Bot<'_> {
    fn door_notes(&mut self) -> &mut DoorPlan {
        if self.doors.map != self.world.world_id {
            self.doors = DoorPlan { map: self.world.world_id, ..Default::default() };
        }
        &mut self.doors
    }

    fn door_standing(&self, id: u32) -> Standing {
        let template = self.brain.as_ref().and_then(|b| b.data().doors.get(self.world.world_id, id));
        let refused = self.doors.map == self.world.world_id && self.doors.refused.get(&id).is_some_and(|t| t.elapsed() < REFUSED_FOR);
        standing(template, self.world.doors.get(&id).copied(), |key| self.world.item_count(key) > 0, refused)
    }

    /// The boxes of this map's doors that stand closed (as last seen).
    fn closed_doors(&self) -> Vec<DoorBox> {
        if self.world.doors.values().all(|open| *open) {
            return Vec::new();
        }
        let Some(nav) = self.nav.as_ref() else { return Vec::new() };
        nav.doors(self.world.world_id).iter().filter(|d| self.world.doors.get(&d.id) == Some(&false)).copied().collect()
    }

    /// A door we know to be shut for us that a path from `from` goes through (not one whose
    /// doorway we already stand in: then the way leads out of it).
    pub(super) fn shut_door_on(&mut self, from: Position, corners: &[[f32; 3]]) -> Option<u32> {
        let from = xyz(&from);
        let door = self
            .closed_doors()
            .into_iter()
            .find(|d| !d.near(from, DOOR_PAD) && path_crosses(d, from, corners) && self.door_standing(d.id) == Standing::Shut)?;
        let map = self.world.world_id;
        let notes = self.door_notes();
        if notes.logged.replace(door.id) != Some(door.id) {
            info!(map, door = door.id, "a shut door on the way: no path through it");
        }
        Some(door.id)
    }

    /// While walking: opens the closed door our way leads through once we are close, or stops in
    /// front of one that is shut for us.
    pub(super) fn door_step(&mut self, s: &Session) -> Result<(), ClientError> {
        let State::Moving { mover, .. } = &self.state else { return Ok(()) };
        if self.world.flying || self.world.doors.is_empty() {
            return Ok(());
        }
        let here = xyz(&mover.position());
        let ahead: Vec<[f32; 3]> = LOOK_AHEAD.iter().map(|d| xyz(&mover.ahead(*d))).collect();
        let Some(door) = self.closed_doors().into_iter().find(|d| d.near(here, OPEN_FROM) && !d.near(here, 0.0) && path_crosses(d, here, &ahead)) else {
            return Ok(());
        };
        let map = self.world.world_id;
        match self.door_standing(door.id) {
            Standing::Opens => {
                let key = self.brain.as_ref().and_then(|b| b.data().doors.get(map, door.id)).and_then(|t| t.key_item());
                let notes = self.door_notes();
                if notes.asked.get(&door.id).is_none_or(|t| t.elapsed() > ASK_AGAIN) {
                    info!(map, door = door.id, ?key, "opening the door on the way");
                    notes.asked.insert(door.id, Instant::now());
                    notes.last_asked = Some(door.id);
                    s.send(cm::open_static_door(door.id))?;
                }
            }
            Standing::Shut => {
                // it closed, or we only now see that it is: stop here and plan again
                debug!(map, door = door.id, "the door ahead is shut: stopping");
                self.stop_moving(s)?;
                self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
            }
            Standing::Open | Standing::Unknown => {}
        }
        Ok(())
    }

    /// The server's answer to opening a locked door without its key.
    pub(super) fn on_door_message(&mut self, msg_id: u32) {
        if msg_id != MSG_NEED_KEY {
            return;
        }
        let map = self.world.world_id;
        let notes = self.door_notes();
        if let Some(door) = notes.last_asked.take() {
            info!(map, door, "the door needs a key we don't have");
            notes.refused.insert(door, Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aion_data::doors::door_state::{CLICKABLE, CLOSEABLE, ONEWAY};

    #[test]
    fn what_a_door_is_to_us() {
        let door = |key, state| DoorTemplate { id: 1, key, state, ..Default::default() };
        let (plain, locked, script) = (door(0, CLICKABLE | CLOSEABLE), door(185000044, CLICKABLE | ONEWAY), door(1, CLOSEABLE));
        let no_key = |_: u32| false;
        // not seen yet, or open: nothing to do
        assert_eq!(standing(Some(&script), None, no_key, false), Standing::Unknown);
        assert_eq!(standing(Some(&script), Some(true), no_key, false), Standing::Open);
        // closed: a plain door opens, a locked one with its key, a script's door never
        assert_eq!(standing(Some(&plain), Some(false), no_key, false), Standing::Opens);
        assert_eq!(standing(Some(&locked), Some(false), no_key, false), Standing::Shut);
        assert_eq!(standing(Some(&locked), Some(false), |k| k == 185000044, false), Standing::Opens);
        assert_eq!(standing(Some(&script), Some(false), |_| true, false), Standing::Shut);
        assert_eq!(standing(Some(&door(0, 0)), Some(false), no_key, false), Standing::Shut);
        // the server said no; a door our data doesn't know
        assert_eq!(standing(Some(&locked), Some(false), |_| true, true), Standing::Shut);
        assert_eq!(standing(None, Some(false), no_key, false), Standing::Shut);
    }

    /// The server's door templates against the boxes from its geodata (`nav/doors.txt`).
    #[test]
    fn templates_have_boxes() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let nav = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../nav");
        let boxes = aion_nav::doors::read_doors(&nav);
        if boxes.is_empty() {
            eprintln!("no nav/doors.txt (aion-nav-build --doors), skipping");
            return;
        }
        let data = aion_data::DoorData::load(&std::path::Path::new(&dir).join("staticdoors/staticdoor_templates.xml")).unwrap();
        let travel = aion_data::TravelData::load(std::path::Path::new(&dir)).unwrap();
        let (mut doors, mut boxed, mut clickable, mut keyed, mut far, mut open_maps) = (0, 0, 0, 0, 0, Vec::new());
        for (map, list) in &data.by_map {
            if !travel.is_instance(*map) {
                open_maps.push((*map, list.len()));
            }
            for t in list {
                doors += 1;
                clickable += t.clickable() as u32;
                keyed += t.key_item().is_some() as u32;
                match boxes.get(map).and_then(|b| b.iter().find(|b| b.id == t.id)) {
                    Some(b) => {
                        boxed += 1;
                        // the template's position is at the door (its hinge, usually)
                        far += !b.near([t.x, t.y, t.z], 6.0) as u32;
                    }
                    None if t.clickable() => eprintln!("  clickable door without a mesh: map {map} door {}", t.id),
                    None => {}
                }
            }
        }
        open_maps.sort_unstable();
        eprintln!("doors: {doors} on {} maps, {boxed} with a mesh, {clickable} clickable, {keyed} with a key, {far} whose template position is over 6 m from the mesh", data.by_map.len());
        eprintln!("maps with doors that are no instances: {open_maps:?}");
        assert!(boxed * 10 >= doors * 9, "{boxed} of {doors} doors have a mesh");
        assert!(far * 20 <= boxed, "{far} of {boxed} boxes are far from their door");
        // Steel Rake's first locked door
        let rake = data.get(300100000, 39).unwrap();
        assert!(rake.clickable() && rake.key_item() == Some(185000044));
        assert!(boxes[&300100000].iter().any(|b| b.id == 39 && b.near([rake.x, rake.y, rake.z], 1.0)));
    }

    #[test]
    fn paths_through_doorways() {
        // a door across a corridor along x, at x = 10
        let door = DoorBox { id: 5, min: [9.8, 0.0, 100.0], max: [10.2, 3.0, 104.0] };
        let from = [0.0, 1.5, 100.0];
        assert!(path_crosses(&door, from, &[[5.0, 1.5, 100.0], [20.0, 1.5, 100.0]]));
        assert!(!path_crosses(&door, from, &[[5.0, 1.5, 100.0], [9.0, 1.5, 100.0]]));
        // around a corner before it
        assert!(!path_crosses(&door, from, &[[5.0, 1.5, 100.0], [5.0, 20.0, 100.0]]));
        assert!(!path_crosses(&door, from, &[]));
    }
}
