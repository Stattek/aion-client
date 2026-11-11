//! Gathering and crafting skills ("professions") and the masters who teach them.
//!
//! The server keeps the masters in code (`CraftSkillUpdateService.professionByNpc`), not in its
//! data, so the table is repeated here. A master teaches with dialog action 45
//! (`GATHER_SKILL_LEVELUP`) or 46 (`COMBINE_SKILL_LEVELUP`): the first grade from character
//! level 10, each next grade when the skill sits at its cap (99, 199, 299, crafts also 449).
//! Without the next grade the skill gains nothing (`PlayerSkillList.addSkillXp`).

use crate::quests::QuestRace;

pub const ESSENCETAPPING: u16 = 30002;
pub const AETHERTAPPING: u16 = 30003;
pub const COOKING: u16 = 40001;
pub const WEAPONSMITHING: u16 = 40002;
pub const ARMORSMITHING: u16 = 40003;
pub const TAILORING: u16 = 40004;
pub const ALCHEMY: u16 = 40007;
pub const HANDICRAFTING: u16 = 40008;
pub const CONSTRUCTION: u16 = 40010;

/// The crafts a master teaches (not morphing 40009, which every Daeva has).
pub const CRAFTS: [u16; 7] = [COOKING, WEAPONSMITHING, ARMORSMITHING, TAILORING, ALCHEMY, HANDICRAFTING, CONSTRUCTION];

/// Dialog actions that buy the next grade (`DialogAction`).
pub const GATHER_SKILL_LEVELUP: u32 = 45;
pub const COMBINE_SKILL_LEVELUP: u32 = 46;
/// SM_QUESTION_WINDOW `STR_CRAFT_ADDSKILL_CONFIRM`: the master's "learn this for N kinah?".
pub const LEARN_QUESTION: u32 = 900852;
/// Character level a master wants (`CraftSkillUpdateService.learnSkill`).
pub const MIN_LEVEL: u8 = 10;
/// A node or recipe more than this far below the skill gives it nothing (`addSkillXp`).
pub const XP_WINDOW: u16 = 40;

pub fn is_crafting(skill: u16) -> bool {
    (40001..=40010).contains(&skill)
}

pub fn is_gathering(skill: u16) -> bool {
    skill == ESSENCETAPPING || skill == AETHERTAPPING
}

pub fn name(skill: u16) -> &'static str {
    match skill {
        ESSENCETAPPING => "essencetapping",
        AETHERTAPPING => "aethertapping",
        COOKING => "cooking",
        WEAPONSMITHING => "weaponsmithing",
        ARMORSMITHING => "armorsmithing",
        TAILORING => "tailoring",
        ALCHEMY => "alchemy",
        HANDICRAFTING => "handicrafting",
        CONSTRUCTION => "construction",
        _ => "?",
    }
}

/// What the next grade costs at a master with the skill at `level` (0: not learned yet), as
/// `Profession.getUpgradeCost`. `None`: no grade to buy at this level (from 399 on the grades
/// come from quests; gathering has none at 449).
pub fn upgrade_cost(skill: u16, level: u16) -> Option<u32> {
    match level {
        0 => Some(3_500),
        99 => Some(17_000),
        199 => Some(115_000),
        299 => Some(460_000),
        449 if is_crafting(skill) => Some(6_004_900),
        _ => None,
    }
}

/// The skill gains nothing at this level until the next grade is bought or earned.
pub fn capped(level: u16) -> bool {
    matches!(level, 99 | 199 | 299 | 399 | 449 | 499 | 549)
}

/// Whether gathering a node or crafting a recipe of `object_level` still raises a skill at
/// `level` (`addSkillXp`: not at a cap, and not more than `XP_WINDOW` above the object).
pub fn gains(level: u16, object_level: u16) -> bool {
    !capped(level) && level >= object_level && level - object_level <= XP_WINDOW
}

/// A master: the NPC, its race's side, the skill it teaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Master {
    pub npc: u32,
    pub race: QuestRace,
    pub skill: u16,
}

impl Master {
    /// The dialog action that buys a grade from this master.
    pub fn action(&self) -> u32 {
        if is_crafting(self.skill) {
            COMBINE_SKILL_LEVELUP
        } else {
            GATHER_SKILL_LEVELUP
        }
    }
}

const fn m(npc: u32, race: QuestRace, skill: u16) -> Master {
    Master { npc, race, skill }
}

/// `CraftSkillUpdateService.professionByNpc`: the masters in Pandaemonium and Sanctum, and
/// their stand-ins in the housing districts (830xxx, Pernon and Oriel).
pub const MASTERS: [Master; 36] = [
    m(204096, QuestRace::Asmodians, ESSENCETAPPING),
    m(830150, QuestRace::Asmodians, ESSENCETAPPING),
    m(204257, QuestRace::Asmodians, AETHERTAPPING),
    m(830148, QuestRace::Asmodians, AETHERTAPPING),
    m(204100, QuestRace::Asmodians, COOKING),
    m(830142, QuestRace::Asmodians, COOKING),
    m(204104, QuestRace::Asmodians, WEAPONSMITHING),
    m(830146, QuestRace::Asmodians, WEAPONSMITHING),
    m(204106, QuestRace::Asmodians, ARMORSMITHING),
    m(830144, QuestRace::Asmodians, ARMORSMITHING),
    m(204110, QuestRace::Asmodians, TAILORING),
    m(830136, QuestRace::Asmodians, TAILORING),
    m(204102, QuestRace::Asmodians, ALCHEMY),
    m(830138, QuestRace::Asmodians, ALCHEMY),
    m(204108, QuestRace::Asmodians, HANDICRAFTING),
    m(830140, QuestRace::Asmodians, HANDICRAFTING),
    m(798452, QuestRace::Asmodians, CONSTRUCTION),
    m(798456, QuestRace::Asmodians, CONSTRUCTION),
    m(203780, QuestRace::Elyos, ESSENCETAPPING),
    m(830066, QuestRace::Elyos, ESSENCETAPPING),
    m(203782, QuestRace::Elyos, AETHERTAPPING),
    m(830064, QuestRace::Elyos, AETHERTAPPING),
    m(203784, QuestRace::Elyos, COOKING),
    m(830058, QuestRace::Elyos, COOKING),
    m(203788, QuestRace::Elyos, WEAPONSMITHING),
    m(830062, QuestRace::Elyos, WEAPONSMITHING),
    m(203790, QuestRace::Elyos, ARMORSMITHING),
    m(830060, QuestRace::Elyos, ARMORSMITHING),
    m(203793, QuestRace::Elyos, TAILORING),
    m(830052, QuestRace::Elyos, TAILORING),
    m(203786, QuestRace::Elyos, ALCHEMY),
    m(830054, QuestRace::Elyos, ALCHEMY),
    m(203792, QuestRace::Elyos, HANDICRAFTING),
    m(830056, QuestRace::Elyos, HANDICRAFTING),
    m(798450, QuestRace::Elyos, CONSTRUCTION),
    m(798454, QuestRace::Elyos, CONSTRUCTION),
];

/// The masters of `skill` for `race`.
pub fn masters(skill: u16, race: QuestRace) -> impl Iterator<Item = Master> {
    MASTERS.into_iter().filter(move |m| m.skill == skill && m.race == race)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grades_and_gains() {
        assert_eq!(upgrade_cost(ESSENCETAPPING, 0), Some(3_500));
        assert_eq!(upgrade_cost(AETHERTAPPING, 99), Some(17_000));
        assert_eq!(upgrade_cost(ALCHEMY, 199), Some(115_000));
        assert_eq!(upgrade_cost(ALCHEMY, 150), None);
        // expert comes from a quest; gathering has no grade at 449
        assert_eq!(upgrade_cost(ALCHEMY, 399), None);
        assert_eq!(upgrade_cost(ESSENCETAPPING, 449), None);
        assert!(upgrade_cost(COOKING, 449).is_some());
        // a node gives skill only from its level up to 40 above it, and never at a cap
        assert!(gains(1, 1) && gains(41, 1) && !gains(42, 1));
        assert!(!gains(10, 15));
        assert!(!gains(99, 80) && gains(100, 80));
        assert!(is_crafting(CONSTRUCTION) && !is_crafting(AETHERTAPPING) && is_gathering(AETHERTAPPING));
        assert_eq!(masters(AETHERTAPPING, QuestRace::Elyos).map(|m| m.npc).collect::<Vec<_>>(), vec![203782, 830064]);
        assert_eq!(masters(COOKING, QuestRace::Asmodians).next().map(|m| m.action()), Some(COMBINE_SKILL_LEVELUP));
        assert_eq!(masters(ESSENCETAPPING, QuestRace::Elyos).next().map(|m| m.action()), Some(GATHER_SKILL_LEVELUP));
    }
}
