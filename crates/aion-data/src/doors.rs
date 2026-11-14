//! `staticdoors/staticdoor_templates.xml`: the doors of each map, by their static id.
//!
//! Server (`StaticDoor`, `StaticDoorService`): a door is spawned closed unless its `state` has
//! `OPENED`; a player opens one with CM_OPEN_STATICDOOR from within 5 m of its mesh. `keyid` 0
//! needs no key, 1 can't be opened by players at all (scripts open it: a boss died, a lever was
//! pulled), anything else is the item the first opening takes from the inventory. The server
//! doesn't look at `CLICKABLE` when a player asks; the client only offers clickable doors, and so
//! do we.
//!
//! What gets a door open that doesn't open for us as it stands (`DoorData::unlocks`):
//! - a locked door's key drops from monsters named in the drop rules
//!   (`global_drops/rules/**/*.xml` `gd_rule` with `gd_npcs`, `custom_drop/custom_drop.xml`);
//! - a script's door is opened by the instance's handler (`handlers/instance/**/*.java`:
//!   `instance.setDoorState(id, true)` or `openDoor(id)`) when a monster dies (`onDie`) or an
//!   object is used (`handleUseItemFinish`, a dialog). The handlers are read with patterns, not a
//!   parser: the NPC is the `case` label or `getNpcId() == n` the call stands under. Calls
//!   outside those (timers, instance start, waves) are not ours to bring about.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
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

/// Something a player can do that gets a door open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unlock {
    /// Kill this monster: it drops the door's key, or the instance opens the door when it dies.
    Kill(u32),
    /// Use this object (a lever, a switch).
    Use(u32),
}

impl Unlock {
    pub fn npc(&self) -> u32 {
        match *self {
            Unlock::Kill(n) | Unlock::Use(n) => n,
        }
    }
}

#[derive(Debug, Default)]
pub struct DoorData {
    pub by_map: HashMap<u32, Vec<DoorTemplate>>,
    /// Key item → the monsters that drop it, with the map the rule is for (0 = any).
    pub key_sources: HashMap<u32, Vec<(u32, u32)>>,
    /// (map, door) → what makes the instance's script open it.
    pub scripts: HashMap<(u32, u32), Vec<Unlock>>,
}

fn files_under(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for p in entries.flatten().map(|e| e.path()) {
        if p.is_dir() {
            files_under(&p, ext, out);
        } else if p.extension().is_some_and(|e| e == ext) {
            out.push(p);
        }
    }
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

    /// The templates, plus where keys drop and what the instance scripts open
    /// (`static_data` is `game-server/data/static_data`, the handlers are its sibling).
    pub fn load_all(static_data: &Path) -> Result<Self> {
        let mut data = Self::load(&static_data.join("staticdoors/staticdoor_templates.xml"))?;
        let keys: std::collections::HashSet<u32> = data.by_map.values().flatten().filter_map(|d| d.key_item()).collect();
        let mut files = Vec::new();
        files_under(&static_data.join("global_drops/rules"), "xml", &mut files);
        files.push(static_data.join("custom_drop/custom_drop.xml"));
        for f in files {
            if let Ok(text) = read(&f) {
                data.add_drops(&text, &keys);
            }
        }
        let mut handlers = Vec::new();
        files_under(&static_data.join("../handlers/instance"), "java", &mut handlers);
        for f in handlers {
            if let Ok(text) = read(&f) {
                data.add_handler(&text);
            }
        }
        Ok(data)
    }

    /// Drop rules: `<gd_rule>` with `<gd_map map_id>`, `<gd_npc npc_id>` and `<gd_item id>`
    /// (rules without NPCs go by rank or tribe: nobody to look for), and `<npc_drop npc_id>` with
    /// `<drop item_id>`. Only `keys` are kept.
    pub fn add_drops(&mut self, text: &str, keys: &std::collections::HashSet<u32>) {
        static RE_RULE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<gd_rule\b.*?</gd_rule>").unwrap());
        static RE_NPC_DROP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?s)<npc_drop npc_id="(\d+)".*?</npc_drop>"#).unwrap());
        static RE_MAP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<gd_map map_id="(\d+)""#).unwrap());
        static RE_NPC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<gd_npc npc_id="(\d+)""#).unwrap());
        static RE_ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<(?:gd_item id|drop item_id)="(\d+)""#).unwrap());
        let ids = |re: &Regex, s: &str| -> Vec<u32> { re.captures_iter(s).filter_map(|c| c[1].parse().ok()).collect() };
        let add = |this: &mut Self, items: Vec<u32>, maps: Vec<u32>, npcs: Vec<u32>| {
            for item in items.into_iter().filter(|i| keys.contains(i)) {
                let list = this.key_sources.entry(item).or_default();
                for &npc in &npcs {
                    for &map in if maps.is_empty() { &[0][..] } else { &maps[..] } {
                        if !list.contains(&(map, npc)) {
                            list.push((map, npc));
                        }
                    }
                }
            }
        };
        for r in RE_RULE.find_iter(text) {
            add(self, ids(&RE_ITEM, r.as_str()), ids(&RE_MAP, r.as_str()), ids(&RE_NPC, r.as_str()));
        }
        for c in RE_NPC_DROP.captures_iter(text) {
            add(self, ids(&RE_ITEM, &c[0]), Vec::new(), c[1].parse().ok().into_iter().collect());
        }
    }

    /// One instance handler's Java source.
    pub fn add_handler(&mut self, java: &str) {
        static RE_MAP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"@InstanceID\((\d+)\)").unwrap());
        static RE_METHOD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*(?:public|protected|private)\s+(?:[\w<>\[\], ]+\s+)?(\w+)\s*\([^;]*$").unwrap());
        static RE_CASE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*case\s+([\d,\s]+)(:|->)(.*)$").unwrap());
        static RE_IS_NPC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"getNpcId\(\)\s*==\s*(\d+)").unwrap());
        static RE_OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:setDoorState\((\d+),\s*true\)|\bopenDoor\((\d+)\))").unwrap());
        let Some(map) = RE_MAP.captures(java).and_then(|c| c[1].parse::<u32>().ok()) else { return };
        let (mut method, mut npcs, mut labels_open) = (String::new(), Vec::<u32>::new(), false);
        for line in java.lines() {
            let code = line.split("//").next().unwrap_or("");
            if let Some(m) = RE_METHOD.captures(code) {
                method = m[1].to_string();
                npcs.clear();
                labels_open = false;
                continue;
            }
            let mut rest = code;
            if let Some(c) = RE_CASE.captures(code) {
                // `case a:` lines in a row share the body that follows
                if !labels_open {
                    npcs.clear();
                }
                npcs.extend(c[1].split(',').filter_map(|n| n.trim().parse::<u32>().ok()));
                rest = c.get(3).map_or("", |m| m.as_str());
                labels_open = rest.trim().is_empty();
            } else if code.contains("default") && (code.contains("default:") || code.contains("default ->")) {
                npcs.clear();
                labels_open = false;
            } else if RE_IS_NPC.is_match(code) {
                npcs = RE_IS_NPC.captures_iter(code).filter_map(|c| c[1].parse().ok()).collect();
                labels_open = false;
            } else if !code.trim().is_empty() {
                labels_open = false;
            }
            let unlock: fn(u32) -> Unlock = match method.as_str() {
                "onDie" => Unlock::Kill,
                m if m.contains("UseItem") || m == "onDialog" || m == "onOpenDoor" => Unlock::Use,
                _ => continue,
            };
            for c in RE_OPEN.captures_iter(rest) {
                let Some(door) = c.get(1).or(c.get(2)).and_then(|d| d.as_str().parse::<u32>().ok()) else { continue };
                let list = self.scripts.entry((map, door)).or_default();
                for &npc in &npcs {
                    if !list.contains(&unlock(npc)) {
                        list.push(unlock(npc));
                    }
                }
            }
        }
        self.scripts.retain(|_, l| !l.is_empty());
    }

    /// What a player can do on `map` to get this door open when it doesn't open for them: get
    /// its key from a monster of the map, or what makes the instance's script open it.
    pub fn unlocks(&self, map: u32, id: u32) -> Vec<Unlock> {
        let Some(t) = self.get(map, id) else { return Vec::new() };
        if let Some(key) = t.key_item() {
            return self.key_sources.get(&key).into_iter().flatten().filter(|(m, _)| *m == 0 || *m == map).map(|(_, npc)| Unlock::Kill(*npc)).collect();
        }
        self.scripts.get(&(map, id)).cloned().unwrap_or_default()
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
    fn where_keys_drop() {
        let mut d = DoorData::parse(r#"<world world="300460000"><staticdoor id="39" keyid="185000044" x="1" y="2" z="3" state="10"/><staticdoor id="40" keyid="185000224" state="2"/></world>"#);
        let keys = [185000044, 185000224].into_iter().collect();
        d.add_drops(
            r#"<gd_rule rule_name="Named Key (Rare)" chance="20">
		<gd_maps><gd_map map_id="300460000" /></gd_maps>
		<gd_npcs><gd_npc npc_id="219032" /><gd_npc npc_id="219033" /></gd_npcs>
		<gd_items><gd_item id="185000044" /></gd_items>
	</gd_rule>
	<gd_rule rule_name="Other map"><gd_maps><gd_map map_id="5" /></gd_maps><gd_npcs><gd_npc npc_id="7" /></gd_npcs><gd_items><gd_item id="185000044" /></gd_items></gd_rule>
	<gd_rule rule_name="No key"><gd_npcs><gd_npc npc_id="8" /></gd_npcs><gd_items><gd_item id="100" /></gd_items></gd_rule>
	<npc_drop npc_id="702700"><drop_group><drop item_id="185000224" chance="22" /></drop_group></npc_drop>"#,
            &keys,
        );
        assert_eq!(d.unlocks(300460000, 39), [Unlock::Kill(219032), Unlock::Kill(219033)]);
        assert_eq!(d.unlocks(300460000, 40), [Unlock::Kill(702700)]);
        assert!(d.unlocks(300460000, 41).is_empty());
    }

    #[test]
    fn what_scripts_open() {
        let mut d = DoorData::parse(r#"<world world="300190000"><staticdoor id="48" keyid="1" state="0"/><staticdoor id="49" state="0"/><staticdoor id="7" state="0"/><staticdoor id="90" state="0"/><staticdoor id="5" state="0"/><staticdoor id="6" state="0"/></world>"#);
        d.add_handler(
            r#"@InstanceID(300190000)
public class TalocsHollowInstance extends GeneralInstanceHandler {
	@Override
	public void onAggro(Npc npc) {
		if (npc.getNpcId() == 215480)
			instance.setDoorState(7, false);
	}
	@Override
	public void onDie(Npc npc) {
		switch (npc.getNpcId()) {
			case 215467: // kinquid
				instance.setDoorState(48, true);
				instance.setDoorState(49, true);
				break;
			case 215457:
				deleteAliveNpcs(700633);
				break;
			case 215480:
			case 215481:
				instance.setDoorState(7, true);
				break;
			case 1, 2 -> openDoor(5);
			default:
				instance.setDoorState(6, true);
		}
	}
	@Override
	public void onInstanceCreate() {
		instance.setDoorState(48, true);
	}
	@Override
	public void handleUseItemFinish(Player player, Npc npc) {
		if (npc.getNpcId() == 730410) {
			instance.setDoorState(90, true);
		}
	}
}"#,
        );
        assert_eq!(d.unlocks(300190000, 48), [Unlock::Kill(215467)]);
        assert_eq!(d.unlocks(300190000, 49), [Unlock::Kill(215467)]);
        assert_eq!(d.unlocks(300190000, 7), [Unlock::Kill(215480), Unlock::Kill(215481)]);
        assert_eq!(d.unlocks(300190000, 5), [Unlock::Kill(1), Unlock::Kill(2)]);
        assert_eq!(d.unlocks(300190000, 90), [Unlock::Use(730410)]);
        assert!(d.unlocks(300190000, 6).is_empty(), "a default branch names nobody");
    }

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
