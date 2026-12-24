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
//! A shut door that stood in our way is worked on before the quests go on (`unlock_step`): the
//! monster that drops its key is hunted (the key is looted like anything else, and the door then
//! opens for us), or what makes the instance's script open it is done — a monster killed, a
//! lever used (`DoorData::unlocks`). When that can't be reached or isn't known, the door stays a
//! wall and the quests behind it give up as before. The way to it can be shut by another door
//! (Kromede's Trial: the captain with the key of door 325 stands behind door 326): that one comes
//! first, then the one behind it (`DoorPlan::chain`).
//!
//! Door states come with SM_GATHERABLE_INFO as doors come into sight (`World::doors`); a door
//! not seen yet has no say, the bot walks up and looks. What we noted about an instance's doors
//! goes when we come into it anew (`DoorPlan::stale`). The boxes of the doors' meshes are in
//! `nav/doors.txt` (`aion-nav-build --doors`); without that file doors are ignored.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_data::{DoorTemplate, Unlock};
use aion_nav::DoorBox;
use aion_proto::game::cm;
use aion_proto::game::types::Position;
use tracing::{debug, info};

use super::{Bot, State};
use crate::quests::{Brain, Task};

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

/// A shut door that stood in our way is worked on for this long after we last ran into it.
const BLOCKING_FOR: Duration = Duration::from_secs(2 * 60);
/// A door whose opener we couldn't get at is left alone for this long.
const UNLOCK_RETRY: Duration = Duration::from_secs(10 * 60);
/// So many doors at most, each on the way to what opens the one before.
const MAX_CHAIN: usize = 4;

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

/// The first of `doors` that the way from `from` along `corners` goes through.
fn first_crossed(doors: &[DoorBox], from: [f32; 3], corners: &[[f32; 3]], ground: impl Fn(f32, f32, f32) -> Option<f32>) -> Option<u32> {
    let mut a = from;
    corners.iter().find_map(|&b| {
        let start = std::mem::replace(&mut a, b);
        // (two on one straight leg: by how far along it they stand)
        let along = |d: &DoorBox| (d.center[0] - start[0]) * (b[0] - start[0]) + (d.center[1] - start[1]) * (b[1] - start[1]);
        doors.iter().filter(|d| d.crossed_along(start, &[b], DOOR_PAD, &ground)).min_by(|x, y| along(x).total_cmp(&along(y))).map(|d| d.id)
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
    /// The shut door a path of ours last ran into, and when.
    blocking: Option<(u32, Instant)>,
    /// The doors we are getting open: the one that stood in our way, then the one on the way to
    /// what opens it, and so on. The last one is worked on.
    chain: Vec<u32>,
    /// When we last set out for what opens the last of them.
    worked: Option<Instant>,
    /// The door we last logged as being worked on.
    unlocking: Option<u32>,
    /// Doors whose key or opener we couldn't get at, and when.
    unlock_failed: HashMap<u32, Instant>,
}

impl DoorPlan {
    /// Whether these notes are about another visit: another map, or a door noted here that isn't
    /// known any more. (The world forgets its doors on SM_PLAYER_SPAWN only, which the server sends
    /// for another map or instance, not for a teleport or revive within one.)
    fn stale(&self, map: u32, seen: &HashMap<u32, bool>) -> bool {
        let mut noted = self.asked.keys().chain(self.refused.keys()).chain(self.unlock_failed.keys()).chain(&self.chain).chain(&self.logged);
        self.map != map || noted.any(|d| !seen.contains_key(d)) || self.blocking.is_some_and(|(d, _)| !seen.contains_key(&d))
    }

    /// Takes the first door of the chain that is no longer shut off it, and those after it (they
    /// were only in the way to its key). Returns that door.
    fn settle(&mut self, standing: impl Fn(u32) -> Standing) -> Option<(u32, Standing)> {
        let (i, door, now) = self.chain.iter().enumerate().map(|(i, &d)| (i, d, standing(d))).find(|(_, _, now)| *now != Standing::Shut)?;
        self.chain.truncate(i);
        Some((door, now))
    }

    /// The way to what opens the last door of the chain is shut by `door`: that one first. False
    /// when that leads nowhere: it is waiting for us in the chain itself (each behind the other),
    /// we failed at it lately, or there are too many.
    fn go_deeper(&mut self, door: u32) -> bool {
        let ok = self.chain.len() < MAX_CHAIN && !self.chain.contains(&door) && !self.failed_lately(door);
        if ok {
            self.chain.push(door);
        }
        ok
    }

    fn failed_lately(&self, door: u32) -> bool {
        self.unlock_failed.get(&door).is_some_and(|t| t.elapsed() < UNLOCK_RETRY)
    }

    /// Nothing gets the last door of the chain open, so none before it either.
    fn give_up(&mut self) {
        let now = Instant::now();
        self.unlock_failed.extend(self.chain.drain(..).map(|d| (d, now)));
        self.blocking = None;
        self.unlocking = None;
    }
}

/// What to do for a shut door: use a lever when there is one, else kill what opens it or drops
/// its key. `here` says whether an NPC is to be found on this map.
fn unlock_task(unlocks: &[Unlock], here: impl Fn(u32) -> bool) -> Option<Task> {
    let pick = |want: fn(&Unlock) -> bool| -> Vec<u32> { unlocks.iter().filter(|u| want(u) && here(u.npc())).map(|u| u.npc()).collect() };
    let uses = pick(|u| matches!(u, Unlock::Use(_)));
    if !uses.is_empty() {
        return Some(Task::Use { quest: 0, npcs: uses });
    }
    let kills = pick(|u| matches!(u, Unlock::Kill(_)));
    (!kills.is_empty()).then_some(Task::Kill { quest: 0, npcs: kills })
}

fn xyz(p: &Position) -> [f32; 3] {
    [p.x, p.y, p.z]
}

impl Bot<'_> {
    fn door_notes(&mut self) -> &mut DoorPlan {
        let map = self.world.world_id;
        if self.doors.stale(map, &self.world.doors) {
            if self.doors.map == map {
                debug!(map, chain = ?self.doors.chain, "in here anew: forgetting what we noted about its doors");
            }
            self.doors = DoorPlan { map, ..Default::default() };
        }
        &mut self.doors
    }

    fn door_standing(&self, id: u32) -> Standing {
        // (not through the brain: it is taken out of the bot while a quest task runs)
        let template = self.travel.as_ref().and_then(|t| t.data.doors.get(self.world.world_id, id));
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

    /// The first door we know to be shut for us that a path from `from` goes through (not one whose
    /// doorway we already stand in: then the way leads out of it).
    pub(super) fn shut_door_on(&mut self, from: Position, corners: &[[f32; 3]]) -> Option<u32> {
        let from = xyz(&from);
        let nav = self.nav_map()?;
        let shut: Vec<DoorBox> = self.closed_doors().into_iter().filter(|d| !d.near(from, DOOR_PAD) && self.door_standing(d.id) == Standing::Shut).collect();
        let door = first_crossed(&shut, from, corners, |x, y, z| nav.ground_z(x, y, z))?;
        let map = self.world.world_id;
        let notes = self.door_notes();
        if notes.logged.replace(door) != Some(door) {
            info!(map, door, "a shut door on the way: no path through it");
        }
        notes.blocking = Some((door, Instant::now()));
        Some(door)
    }

    /// Before the quests: the shut door our way last ran into, when we know what opens it —
    /// hunt the monster with its key, kill what the instance opens it for, or use its lever. A
    /// shut door on the way there is opened first.
    pub(super) fn unlock_step(&mut self, s: &Session, brain: &mut Brain) -> Result<bool, ClientError> {
        let map = self.world.world_id;
        self.door_notes();
        let now: HashMap<u32, Standing> = self.doors.chain.iter().map(|&d| (d, self.door_standing(d))).collect();
        if let Some((door, now)) = self.doors.settle(|d| now[&d]) {
            info!(map, door, open = now == Standing::Open, left = ?self.doors.chain, "the door no longer stops us");
            self.doors.unlocking = None;
        }
        if self.doors.worked.is_none_or(|t| t.elapsed() > BLOCKING_FOR) {
            self.doors.chain.clear();
        }
        if self.doors.chain.is_empty() {
            let Some((door, seen)) = self.doors.blocking else { return Ok(false) };
            if seen.elapsed() > BLOCKING_FOR || self.door_standing(door) != Standing::Shut {
                self.doors.blocking = None;
                return Ok(false);
            }
            if !self.doors.go_deeper(door) {
                return Ok(false);
            }
        }
        // (ends: every round makes the chain longer or gives it up)
        while let Some(&door) = self.doors.chain.last() {
            let data = brain.data();
            let unlocks = data.doors.unlocks(map, door);
            let key = data.doors.get(map, door).and_then(|t| t.key_item());
            let here = |npc: u32| data.quests.spots(npc, map).next().is_some() || self.world.npcs.values().any(|n| n.info.template_id == npc);
            let Some(task) = unlock_task(&unlocks, here) else {
                debug!(map, door, ?key, known = unlocks.len(), "nothing we know opens this door");
                break;
            };
            if self.doors.unlocking.replace(door) != Some(door) {
                info!(map, door, ?key, ?task, chain = ?self.doors.chain, "getting the shut door open");
            }
            let since = Instant::now();
            self.doors.blocking = None;
            let started = self.do_task(s, brain, task)?;
            // (a hunt counts as started also when the way to a target in sight was refused)
            let met = self.doors.blocking.take().map(|(d, _)| d);
            if started && (met.is_none() || self.on_the_way() || !matches!(self.state, State::Idle { .. })) {
                self.doors.worked = Some(Instant::now());
                return Ok(true);
            }
            let Some(inner) = met.filter(|&d| self.doors.go_deeper(d)) else {
                info!(map, door, ?key, ?met, "can't get at what opens the door");
                break;
            };
            debug!(map, door, inner, "another shut door on the way to what opens this one: that one first");
            // the door was in the way, nothing is wrong with the target or its spot
            self.blacklist.retain(|_, t| *t < since);
            self.visited_spots.retain(|(_, t)| *t < since);
        }
        self.doors.give_up();
        self.quest_task = None;
        Ok(false)
    }

    /// While walking: opens the closed door our way leads through once we are close, or stops in
    /// front of one that is shut for us.
    pub(super) fn door_step(&mut self, s: &Session) -> Result<(), ClientError> {
        // (every step, wherever we are: this is where we notice that we changed maps)
        self.door_notes();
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
                let key = self.travel.as_ref().and_then(|t| t.data.doors.get(map, door.id)).and_then(|t| t.key_item());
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
    fn what_to_do_for_a_shut_door() {
        let all = |_: u32| true;
        // a lever before a kill; only what is on this map
        assert_eq!(unlock_task(&[Unlock::Kill(5), Unlock::Use(7)], all), Some(Task::Use { quest: 0, npcs: vec![7] }));
        assert_eq!(unlock_task(&[Unlock::Kill(5), Unlock::Kill(6), Unlock::Use(7)], |n| n != 7), Some(Task::Kill { quest: 0, npcs: vec![5, 6] }));
        assert_eq!(unlock_task(&[Unlock::Kill(5)], |_| false), None);
        assert_eq!(unlock_task(&[], all), None);
    }

    fn plan(chain: &[u32]) -> DoorPlan {
        DoorPlan { map: 1, chain: chain.to_vec(), ..Default::default() }
    }

    #[test]
    fn a_door_behind_a_door() {
        // Kromede's Trial: the key of 325 is behind 326, whose key lies open
        let mut p = plan(&[]);
        assert!(p.go_deeper(325) && p.go_deeper(326));
        assert_eq!(p.chain, [325, 326]);
        let shut = |_: u32| Standing::Shut;
        assert_eq!(p.settle(shut), None);
        // its key in the cube: back to the first one
        assert_eq!(p.settle(|d| if d == 326 { Standing::Opens } else { Standing::Shut }), Some((326, Standing::Opens)));
        assert_eq!(p.chain, [325]);
        assert_eq!(p.settle(|_| Standing::Open), Some((325, Standing::Open)));
        assert!(p.chain.is_empty());
        // the first one open: no need for the others
        let mut p = plan(&[1, 2, 3]);
        assert_eq!(p.settle(|d| if d == 1 { Standing::Open } else { Standing::Shut }), Some((1, Standing::Open)));
        assert!(p.chain.is_empty());
    }

    #[test]
    fn doors_that_need_each_other() {
        let mut p = plan(&[]);
        assert!(p.go_deeper(1) && p.go_deeper(2));
        assert!(!p.go_deeper(1) && !p.go_deeper(2), "each behind the other, or behind itself");
        p.give_up();
        assert!(p.chain.is_empty() && p.failed_lately(1) && p.failed_lately(2));
        assert!(!p.go_deeper(1), "not again for a while");
        // and not without end
        let mut p = plan(&[]);
        assert_eq!((10..100).take_while(|&d| p.go_deeper(d)).count(), MAX_CHAIN);
    }

    #[test]
    fn notes_of_another_visit() {
        let seen: HashMap<u32, bool> = [(2, false), (3, true)].into();
        let now = Instant::now();
        assert!(!plan(&[]).stale(1, &seen) && !plan(&[]).stale(1, &HashMap::new()));
        assert!(plan(&[]).stale(5, &seen), "another map");
        assert!(!plan(&[2]).stale(1, &seen));
        // the same map, its doors not seen yet: a new instance
        assert!(plan(&[2]).stale(1, &HashMap::new()));
        assert!(DoorPlan { map: 1, blocking: Some((4, now)), ..Default::default() }.stale(1, &seen));
        assert!(DoorPlan { map: 1, unlock_failed: [(4, now)].into(), ..Default::default() }.stale(1, &seen));
        assert!(!DoorPlan { map: 1, blocking: Some((3, now)), logged: Some(2), ..Default::default() }.stale(1, &seen));
    }

    #[test]
    fn the_first_door_along_the_way() {
        // two across a corridor along x, listed the wrong way round, and one round the corner
        let door = |id, x: f32| DoorBox::upright(id, [x - 0.2, 0.0, 100.0], [x + 0.2, 3.0, 104.0]);
        let doors = [door(9, 20.0), door(5, 10.0), DoorBox::upright(1, [28.0, 9.8, 100.0], [32.0, 10.2, 104.0])];
        let first = |from: [f32; 3], corners: &[[f32; 3]]| first_crossed(&doors, from, corners, |_, _, _| Some(100.0));
        let (west, bend, north) = ([0.0, 1.5, 100.0], [30.0, 1.5, 100.0], [30.0, 20.0, 100.0]);
        // on one leg, on two, on a later one, and the way back
        assert_eq!(first(west, &[bend, north]), Some(5));
        assert_eq!(first(west, &[[15.0, 1.5, 100.0], bend]), Some(5));
        assert_eq!(first([15.0, 1.5, 100.0], &[bend, north]), Some(9));
        assert_eq!(first(bend, &[north]), Some(1));
        assert_eq!(first(north, &[bend, west]), Some(1));
        assert_eq!(first(bend, &[west]), Some(9));
        assert_eq!(first(west, &[[5.0, 1.5, 100.0]]), None);
    }

    #[test]
    fn paths_through_doorways() {
        // a door across a corridor along x, at x = 10
        let door = DoorBox::upright(5, [9.8, 0.0, 100.0], [10.2, 3.0, 104.0]);
        let from = [0.0, 1.5, 100.0];
        assert!(path_crosses(&door, from, &[[5.0, 1.5, 100.0], [20.0, 1.5, 100.0]]));
        assert!(!path_crosses(&door, from, &[[5.0, 1.5, 100.0], [9.0, 1.5, 100.0]]));
        // around a corner before it
        assert!(!path_crosses(&door, from, &[[5.0, 1.5, 100.0], [5.0, 20.0, 100.0]]));
        assert!(!path_crosses(&door, from, &[]));
    }
}
