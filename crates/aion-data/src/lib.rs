//! Reads the Beyond Aion server's static data (`game-server/data/static_data`) so a client can
//! make the same timing decisions the server checks: skill properties from
//! `skills/skill_templates.xml` and animation hit times from `skills/motion_times.xml`; and
//! what quests ask for and where their NPCs are (`quests`).
//!
//! The retail client gets the same numbers from its own data files (skill tables and the
//! animation files' hit events); the server data mirrors them.

pub mod items;
pub mod motion;
pub mod quests;
pub mod skills;
pub mod travel;

use std::path::{Path, PathBuf};

use thiserror::Error;

pub use motion::{weapon_key, BodyType, MotionData, Times};
pub use quests::{NpcTemplate, QuestData, QuestDrop, QuestKill, QuestRace, QuestScript, QuestTemplate, Spot, ZoneCenter};
pub use travel::{FlyPath, FlyRing, MapInfo, Point, PortalPath, Prism, TeleLocation, TeleportKind, TravelData, WindstreamPoint};
pub use items::{group_gear, is_magical_class, slot, Gear, ItemData, ItemTemplate, WeaponStats};
pub use skills::{Activation, Chain, Mastery, SkillData, SkillMotion, SkillTemplate};

#[derive(Debug, Error)]
pub enum DataError {
    #[error("reading {path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("parsing {path}: {message}")]
    Xml { path: PathBuf, message: String },
}

pub type Result<T> = std::result::Result<T, DataError>;

/// Everything loaded from one static_data directory.
#[derive(Debug)]
pub struct GameData {
    pub skills: SkillData,
    pub motions: MotionData,
    pub quests: QuestData,
    pub travel: TravelData,
    pub items: ItemData,
}

impl GameData {
    pub fn load(static_data: &Path) -> Result<Self> {
        Ok(Self {
            skills: SkillData::load(&static_data.join("skills/skill_templates.xml"))?,
            motions: MotionData::load(&static_data.join("skills/motion_times.xml"))?,
            quests: QuestData::load(static_data)?,
            travel: TravelData::load(static_data)?,
            items: ItemData::load(&static_data.join("items/item_templates.xml"))?,
        })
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

pub(crate) fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).map_err(|source| DataError::Io { path: path.to_path_buf(), source })
}
