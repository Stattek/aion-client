//! Reads the Beyond Aion server's static data (`game-server/data/static_data`) so a client can
//! make the same timing decisions the server checks: skill properties from
//! `skills/skill_templates.xml` and animation hit times from `skills/motion_times.xml`; and
//! what quests ask for and where their NPCs are (`quests`).
//!
//! The retail client gets the same numbers from its own data files (skill tables and the
//! animation files' hit events); the server data mirrors them.

pub mod decompose;
pub mod items;
pub mod motion;
pub mod professions;
pub mod quests;
pub mod recipes;
pub mod siege;
pub mod skills;
pub mod travel;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use thiserror::Error;

pub use motion::{weapon_key, BodyType, MotionData, Times};
pub use quests::{GatherLimits, NpcTemplate, QuestData, QuestDrop, QuestKill, QuestProgress, QuestRace, QuestScript, QuestTemplate, Spot, StartCondition, ZoneCenter};
pub use travel::{FlyPath, FlyRing, MapInfo, Point, PortalPath, Prism, TeleLocation, TeleportKind, TravelData, WindstreamPoint};
pub use siege::{Fortress, SiegeData, SiegeRace, SiegeSet, SiegeSpawn};
pub use decompose::{Decomposable, DecomposableData};
pub use recipes::{Recipe, RecipeData, WorkOrder};
pub use items::{group_gear, is_magical_class, mask, slot, Buff, Consumable, Gear, ItemData, ItemTemplate, StigmaInfo, WeaponStats};
pub use skills::{Activation, Chain, Counter, Mastery, SkillData, SkillMotion, SkillTemplate};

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
    /// Quests done alone: they send the player into an instance of their own, or need NPCs
    /// found only in instances one player may enter (`solo`).
    pub solo_quests: HashSet<u32>,
    /// Fortresses and what spawns in them during a siege.
    pub siege: SiegeData,
    /// Crafting recipes and work orders.
    pub recipes: RecipeData,
}

impl GameData {
    pub fn load(static_data: &Path) -> Result<Self> {
        let quests = QuestData::load(static_data)?;
        let travel = TravelData::load(static_data)?;
        let solo_quests = solo_quests(&quests, &travel);
        let siege = SiegeData::load(static_data, &quests.npcs)?;
        Ok(Self {
            skills: SkillData::load(&static_data.join("skills/skill_templates.xml"))?,
            motions: MotionData::load(&static_data.join("skills/motion_times.xml"))?,
            quests,
            travel,
            items: ItemData::load(&static_data.join("items/item_templates.xml"))?,
            decomposables: DecomposableData::load(&static_data.join("decomposable_items/decomposable_items.xml"))?,
            solo_quests,
            siege,
            recipes: RecipeData::load(static_data)?,
        })
    }

    /// Whether a quest is played alone: a group can't come along into its instance.
    pub fn solo(&self, quest: u32) -> bool {
        self.solo_quests.contains(&quest)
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

pub(crate) fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).map_err(|source| DataError::Io { path: path.to_path_buf(), source })
}
