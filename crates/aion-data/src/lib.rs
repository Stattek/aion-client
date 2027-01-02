//! Reads the Beyond Aion server's static data (`game-server/data/static_data`) so a client can
//! make the same timing decisions the server checks: skill properties from
//! `skills/skill_templates.xml` and animation hit times from `skills/motion_times.xml`; and
//! what quests ask for and where their NPCs are (`quests`). Hand-written: the way through
//! instances whose data doesn't tell it (`guide`).
//!
//! The retail client gets the same numbers from its own data files (skill tables and the
//! animation files' hit events); the server data mirrors them.

pub mod decompose;
pub mod doors;
pub mod guide;
pub mod items;
pub mod loadout;
pub mod kisks;
pub mod motion;
pub mod professions;
pub mod quests;
pub mod recipes;
pub mod siege;
pub mod skills;
pub mod travel;
pub mod xp;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use thiserror::Error;

pub use motion::{weapon_key, BodyType, MotionData, Times};
pub use quests::{EscortTo, GatherLimits, NpcTemplate, QuestData, QuestDrop, QuestKill, QuestProgress, QuestRace, QuestScript, QuestTemplate, Spot, StartCondition, ZoneCenter};
pub use travel::{DialogTeleport, FlyPath, FlyRing, MapInfo, Point, PortalPath, Prism, QuestReq, TeleLocation, TeleportKind, TravelData, WindstreamPoint};
pub use siege::{Artifact, Fortress, SiegeData, SiegeRace, SiegeSet, SiegeSpawn};
pub use decompose::{Decomposable, DecomposableData};
pub use doors::{DoorData, DoorTemplate, Unlock};
pub use recipes::{Recipe, RecipeData, WorkOrder};
pub use items::{group_gear, is_magical_class, mask, slot, uses_mana, Buff, Consumable, Gear, ItemData, ItemTemplate, StigmaInfo, WeaponStats};
pub use loadout::{loadout, Loadout, Off};
pub use xp::XpTable;
pub use skills::{Activation, AreaShape, Centre, Chain, Charge, ChargeData, Cleanse, Counter, Dispel, HealOverTime, HitKind, Mantra, Mastery, Need, OffHandNeed, Placed, PlacedKind, SkillData, SkillMotion, SkillTemplate, Spirit, LONG_BUFF_MS};

#[cfg(test)]
mod tests {
    use super::name_tags;

    #[test]
    fn quest_name_tags() {
        assert_eq!(name_tags("[Group] Korumonerk in Danger").collect::<Vec<_>>(), ["Group"]);
        assert_eq!(name_tags("[Spy/Group] A Spy").collect::<Vec<_>>(), ["Spy", "Group"]);
        assert_eq!(name_tags("Fire Sword [Group]").count(), 0);
        assert_eq!(name_tags("").count(), 0);
    }
}

#[derive(Debug, Error)]
pub enum DataError {
    #[error("reading {path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("parsing {path}: {message}")]
    Xml { path: PathBuf, message: String },
}

pub type Result<T> = std::result::Result<T, DataError>;

/// Everything loaded from one static_data directory.
#[derive(Debug, Default)]
pub struct GameData {
    pub skills: SkillData,
    pub motions: MotionData,
    pub quests: QuestData,
    pub travel: TravelData,
    pub items: ItemData,
    /// Bundles and sacks: what they open into.
    pub decomposables: DecomposableData,
    /// Doors by map and static id.
    pub doors: DoorData,
    /// Quests done alone: they send the player into an instance of their own, or need NPCs
    /// found only in instances one player may enter (`solo`).
    pub solo_quests: HashSet<u32>,
    /// Quests that take a party: part of them happens in a group instance, or the name says so
    /// (`group_need`).
    pub group_quests: HashMap<u32, GroupNeed>,
    /// Fortresses and what spawns in them during a siege.
    pub siege: SiegeData,
    /// Crafting recipes and work orders.
    pub recipes: RecipeData,
    /// Experience per level and what kills give.
    pub xp: XpTable,
}

impl GameData {
    pub fn load(static_data: &Path) -> Result<Self> {
        let quests = QuestData::load(static_data)?;
        let travel = TravelData::load(static_data)?;
        let solo_quests = solo_quests(&quests, &travel);
        let group_quests = group_quests(&quests, &travel, &solo_quests);
        let siege = SiegeData::load(static_data, &quests.npcs)?;
        Ok(Self {
            skills: SkillData::load(&static_data.join("skills/skill_templates.xml"))?.with_charges(ChargeData::load(&static_data.join("skills/skill_charge.xml")).unwrap_or_default()),
            motions: MotionData::load(&static_data.join("skills/motion_times.xml"))?,
            quests,
            travel,
            items: ItemData::load(&static_data.join("items/item_templates.xml"))?,
            decomposables: DecomposableData::load(&static_data.join("decomposable_items/decomposable_items.xml"))?,
            doors: DoorData::load_all(static_data).unwrap_or_default(),
            solo_quests,
            group_quests,
            siege,
            recipes: RecipeData::load(static_data)?,
            xp: XpTable::load(&static_data.join("player_experience_table.xml")).unwrap_or_default(),
        })
    }

    /// Whether a quest is played alone: a group can't come along into its instance.
    pub fn solo(&self, quest: u32) -> bool {
        self.solo_quests.contains(&quest)
    }

    /// What kind of party a quest takes, if any.
    pub fn group_need(&self, quest: u32) -> Option<GroupNeed> {
        self.group_quests.get(&quest).copied()
    }

    /// `(first hit ms, last hit ms)` for a skill, as `Skill.updateHitTime` / `MotionData` compute
    /// them: `delay + min * speed * 10 * attackRate` (+ ammo flight for `distance`) and
    /// `max * speed * 10 * attackRate`. `None` for skills without motion data.
    pub fn skill_hit_times(&self, skill: &SkillTemplate, body: BodyType, weapon: &str, attack_rate: f32, distance: f32) -> Option<(u32, u32)> {
        let motion = skill.motion.as_ref()?;
        let times = self.motions.times(&motion.name, body, weapon, 1)?;
        let scale = motion.speed as f32 * 10.0 * attack_rate;
        let mut first = times.min * scale;
        if skill.ammo_speed > 0.0 {
            first += (distance / skill.ammo_speed * 1000.0).max(0.0);
        }
        Some((motion.delay + first.round() as u32, (times.max * scale) as u32))
    }
}

/// Quests whose handler enters a private instance, or with an NPC (to talk to, kill or use) that
/// spawns only on maps of instances that take one player.
fn solo_quests(quests: &QuestData, travel: &TravelData) -> HashSet<u32> {
    let only_in_solo_instances = |npc: &u32| {
        quests.spawns.get(npc).is_some_and(|spots| !spots.is_empty() && spots.iter().all(|s| travel.solo_instance(s.map_id)))
    };
    quests
        .quests
        .values()
        .filter(|q| {
            let s = &q.script;
            !s.private_instances.is_empty()
                || s.talk_npcs.iter().chain(&s.kill_npcs).chain(&s.end_npcs).chain(q.kills.iter().flat_map(|k| &k.npc_ids)).any(only_in_solo_instances)
        })
        .map(|q| q.id)
        .collect()
}

/// A quest a player doesn't do alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GroupNeed {
    /// The group instance (3 or 6 players) part of it happens in.
    pub instance: Option<u32>,
    /// It takes an alliance or a league: the name says so, or its instance takes more than a group.
    pub alliance: bool,
    /// The name carries a `Group` tag (the open world's group flag).
    pub group_tag: bool,
    /// Something it needs killed is only ever ELITE or tougher (`rating`): the lowest level of
    /// such a target. Nobody pulls those alone while they are near their level.
    pub elite_level: Option<u8>,
}

/// The tags in front of a quest name: `[Group] Korumonerk in Danger` → `Group`,
/// `[Spy/Group] …` → `Spy`, `Group`.
pub fn name_tags(name: &str) -> impl Iterator<Item = &str> {
    name.trim_start().strip_prefix('[').and_then(|rest| rest.split_once(']')).map(|(tags, _)| tags).unwrap_or("").split('/').map(str::trim).filter(|t| !t.is_empty())
}

/// Quests for a party: an NPC of theirs (to talk to, kill, loot or use) spawns only in instances
/// that take a group or more, or the name carries a `Group`, `Alliance` or `League` tag. Solo
/// quests (`solo_quests`) are left out.
fn group_quests(quests: &QuestData, travel: &TravelData, solo: &HashSet<u32>) -> HashMap<u32, GroupNeed> {
    // the one kind of instance all of an NPC's spawns are in
    let instance_of = |npc: &u32, kind: &dyn Fn(u32) -> bool| -> Option<u32> {
        let spots = quests.spawns.get(npc).filter(|s| !s.is_empty())?;
        spots.iter().all(|s| kind(s.map_id)).then(|| spots[0].map_id)
    };
    let mut out = HashMap::new();
    for q in quests.quests.values().filter(|q| !solo.contains(&q.id)) {
        let s = &q.script;
        let npcs = || {
            s.talk_npcs
                .iter()
                .chain(&s.kill_npcs)
                .chain(&s.end_npcs)
                .chain(q.kills.iter().flat_map(|k| &k.npc_ids))
                .chain(q.drops.iter().map(|d| &d.npc))
        };
        let instance = npcs().find_map(|n| instance_of(n, &|m| travel.group_instance(m)));
        let big = npcs().any(|n| instance_of(n, &|m| travel.alliance_instance(m)).is_some());
        let tagged = |t: &str| name_tags(&q.name).any(|tag| tag.eq_ignore_ascii_case(t));
        let alliance = big || tagged("Alliance") || tagged("League");
        // a kill or a drop every source of which is an elite (fortress NPCs are the sieges')
        let elite = |n: &u32| quests.npcs.get(n).filter(|t| t.monster && t.abyss_type.is_empty() && matches!(t.rating.as_str(), "ELITE" | "HERO" | "LEGENDARY")).map(|t| t.level);
        let all_elite = |ids: &mut dyn Iterator<Item = &u32>| -> Option<u8> {
            let levels: Vec<Option<u8>> = ids.map(elite).collect();
            if levels.is_empty() { None } else { levels.into_iter().collect::<Option<Vec<u8>>>()?.into_iter().min() }
        };
        let mut drops: HashMap<u32, Vec<u32>> = HashMap::new();
        for d in &q.drops {
            drops.entry(d.item).or_default().push(d.npc);
        }
        let elite_level = q
            .kills
            .iter()
            .filter_map(|k| all_elite(&mut k.npc_ids.iter()))
            .chain(drops.values().filter_map(|npcs| all_elite(&mut npcs.iter())))
            .chain(all_elite(&mut s.kill_npcs.iter()))
            .min();
        let group_tag = tagged("Group");
        if instance.is_some() || alliance || group_tag || elite_level.is_some() {
            out.insert(q.id, GroupNeed { instance, alliance, group_tag, elite_level });
        }
    }
    out
}

pub(crate) fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).map_err(|source| DataError::Io { path: path.to_path_buf(), source })
}
