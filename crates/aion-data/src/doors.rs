//! `staticdoors/staticdoor_templates.xml`: the doors of each map, by their static id.
//!
//! Server (`StaticDoor`, `StaticDoorService`): a door is spawned closed unless its `state` has
//! `OPENED`; a player opens one with CM_OPEN_STATICDOOR from within 5 m of its mesh. `keyid` 0
//! needs no key, 1 can't be opened by players at all (scripts open it: a boss died, a lever was
//! pulled), anything else is the item the first opening takes from the inventory. The server
//! doesn't look at `CLICKABLE` when a player asks; the client only offers clickable doors, and so
//! do we.

use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use crate::{read, Result};

/// `StaticDoorState` flags.
pub mod door_state {
    pub const OPENED: u8 = 1;
    pub const CLICKABLE: u8 = 2;
    pub const CLOSEABLE: u8 = 4;
    pub const ONEWAY: u8 = 8;
}

/// `keyid` of doors only the server's scripts open.
pub const KEY_NEVER: u32 = 1;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DoorTemplate {
    pub id: u32,
    /// 0 none, `KEY_NEVER`, else the key item.
    pub key: u32,
    pub state: u8,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl DoorTemplate {
    /// A door players click to open.
    pub fn clickable(&self) -> bool {
        self.state & door_state::CLICKABLE != 0 && self.key != KEY_NEVER
    }

    /// Open when the map (or instance) starts.
    pub fn starts_open(&self) -> bool {
        self.state & door_state::OPENED != 0
    }

    /// The item its first opening takes, if any.
    pub fn key_item(&self) -> Option<u32> {
        (self.key > KEY_NEVER).then_some(self.key)
    }

    /// Whether a player can open it: clickable, and no key needed or `has_key` says we hold it.
    pub fn opens_for(&self, has_key: impl Fn(u32) -> bool) -> bool {
        self.clickable() && self.key_item().is_none_or(has_key)
    }
}

#[derive(Debug, Default)]
pub struct DoorData {
    pub by_map: HashMap<u32, Vec<DoorTemplate>>,
}

impl DoorData {
    pub fn load(path: &Path) -> Result<Self> {
        Ok(Self::parse(&read(path)?))
    }

    pub fn parse(text: &str) -> Self {
        static RE_WORLD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?s)<world world="(\d+)">(.*?)</world>"#).unwrap());
        static RE_DOOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<staticdoor ([^>]*?)/?>").unwrap());
        static RE_ATTR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(\w+)="([^"]*)""#).unwrap());
        let mut data = DoorData::default();
        for w in RE_WORLD.captures_iter(text) {
            let Ok(map) = w[1].parse::<u32>() else { continue };
            for d in RE_DOOR.captures_iter(&w[2]) {
                let mut t = DoorTemplate::default();
                for a in RE_ATTR.captures_iter(&d[1]) {
                    let v = &a[2];
                    match &a[1] {
                        "id" => t.id = v.parse().unwrap_or(0),
                        "keyid" => t.key = v.parse().unwrap_or(0),
                        "state" => t.state = v.parse::<u32>().unwrap_or(0) as u8,
                        "x" => t.x = v.parse().unwrap_or(0.0),
                        "y" => t.y = v.parse().unwrap_or(0.0),
                        "z" => t.z = v.parse().unwrap_or(0.0),
                        _ => {}
                    }
                }
                if t.id != 0 {
                    data.by_map.entry(map).or_default().push(t);
                }
            }
        }
        data
    }

    pub fn get(&self, map: u32, id: u32) -> Option<&DoorTemplate> {
        self.by_map.get(&map)?.iter().find(|d| d.id == id)
    }

    pub fn on_map(&self, map: u32) -> &[DoorTemplate] {
        self.by_map.get(&map).map_or(&[], Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates() {
        let d = DoorData::parse(
            r#"<staticdoor_templates>
	<world world="300040000">
		<staticdoor id="33" x="1215.4" y="414.2" z="142.5" state="2"/>
	</world>
	<world world="300100000">
		<staticdoor id="39" keyid="185000044" x="454.93" y="530.87" z="953.47" state="10"/>
		<staticdoor id="40" keyid="1" x="1" y="2" z="3" state="4"/>
		<staticdoor id="41" x="1" y="2" z="3" state="0"/>
		<staticdoor id="42" x="1" y="2" z="3" state="7"/>
	</world>
</staticdoor_templates>"#,
        );
        assert_eq!(d.on_map(300100000).len(), 4);
        assert!(d.on_map(1).is_empty());
        // a plain clickable door
        let plain = d.get(300040000, 33).unwrap();
        assert!(plain.clickable() && plain.key_item().is_none() && plain.opens_for(|_| false) && !plain.starts_open());
        // a locked one: with its key only
        let locked = d.get(300100000, 39).unwrap();
        assert_eq!(locked.key_item(), Some(185000044));
        assert!(!locked.opens_for(|_| false) && locked.opens_for(|k| k == 185000044));
        // script doors: never ours to open
        assert!(!d.get(300100000, 40).unwrap().opens_for(|_| true));
        assert!(!d.get(300100000, 41).unwrap().opens_for(|_| true));
        assert!(d.get(300100000, 42).unwrap().starts_open());
    }
}
