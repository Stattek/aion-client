//! Experience: what a level takes (`player_experience_table.xml`) and what a kill gives.
//!
//! Server (`StatFunctions.calculateExperienceReward`): a monster's base experience is
//! `maxHp × (rating multiplier + 0.2 × rank ordinal)`, times a map multiplier (1.25 on open maps,
//! 1.5 in instances, and in group instances of 2-6 players again times that player count), times
//! a percentage by the level difference monster − player (`XPRewardEnum`). The hunting rate
//! (`gameserver.rates.xp.solo`) comes on top, like the quest rate on quest rewards; both are 1 by
//! default, so they are left out here.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use crate::{read, NpcTemplate, Result};

/// Experience per level.
#[derive(Debug, Default, Clone)]
pub struct XpTable {
    /// Total experience at the end of each level (index = level; level 0 = 0).
    totals: Vec<u64>,
}

impl XpTable {
    pub fn load(path: &Path) -> Result<Self> {
        static EXP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<exp>(\d+)</exp>").unwrap());
        let text = read(path)?;
        Ok(Self { totals: EXP.captures_iter(&text).filter_map(|c| c[1].parse().ok()).collect() })
    }

    pub fn from_totals(totals: Vec<u64>) -> Self {
        Self { totals }
    }

    /// Experience from the start of `level` to the next; 0 for levels the table doesn't have.
    pub fn need(&self, level: u8) -> u64 {
        let l = level as usize;
        if l == 0 || l >= self.totals.len() {
            return 0;
        }
        self.totals[l] - self.totals[l - 1]
    }
}

/// Percent of a monster's experience by `monster level − player level` (`XPRewardEnum`).
pub fn level_percent(diff: i32) -> u32 {
    match diff {
        i32::MIN..=-11 => 0,
        -10 => 1,
        -9 => 10,
        -8 => 20,
        -7 => 30,
        -6 => 40,
        -5 => 50,
        -4 => 60,
        -3 => 90,
        -2..=0 => 100,
        1 => 105,
        2 => 110,
        3 => 115,
        _ => 120,
    }
}

/// The map's share (`InstanceHandler.getExpMultiplier`, and the group instance factor):
/// `instance_cap` is `None` on an open map, else the players one instance takes (0 = not listed).
pub fn map_multiplier(instance_cap: Option<u8>) -> f32 {
    match instance_cap {
        None => 1.25,
        Some(n @ 2..=6) => 1.5 * n as f32,
        Some(_) => 1.5,
    }
}

/// A monster's experience before map and level (`calculateBaseExp`); 0 for templates without
/// hit points or with a rating the server doesn't reward.
pub fn base_xp(npc: &NpcTemplate) -> u64 {
    let rating = match npc.rating.as_str() {
        "JUNK" => 2.0f32,
        "NORMAL" => 2.2,
        "ELITE" => 4.0,
        "HERO" => 5.4,
        "LEGENDARY" => 6.4,
        _ => return 0,
    };
    (npc.max_hp as f32 * (rating + npc.rank as f32 * 0.2)).round() as u64
}

/// What killing `npc` alone gives a player of `player_level`.
pub fn kill_xp(npc: &NpcTemplate, player_level: u8, map_multiplier: f32) -> u64 {
    let percent = level_percent(npc.level as i32 - player_level as i32);
    (base_xp(npc) as f32 * map_multiplier * (percent as f32 / 100.0)).round() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monster(level: u8, max_hp: u32, rating: &str, rank: u8) -> NpcTemplate {
        NpcTemplate {
            name: String::new(),
            ai: String::new(),
            level,
            tribe: String::new(),
            func_dialogs: Vec::new(),
            abyss_type: String::new(),
            rating: rating.into(),
            rank,
            max_hp,
            monster: true, aggro_range: 10, aggro_angle: 240, attack_range: 2, bound: 0.25, attack: None, matk: None,
        }
    }

    #[test]
    fn kill_experience_like_the_server() {
        // striped kerub 210133: level 1, 143 HP, NORMAL, DISCIPLINED
        let kerub = monster(1, 143, "NORMAL", 1);
        assert_eq!(base_xp(&kerub), 343);
        assert_eq!(kill_xp(&kerub, 1, map_multiplier(None)), 429);
        // three levels above it: 90 %; eleven: nothing
        assert_eq!(kill_xp(&kerub, 4, 1.25), 386);
        assert_eq!(kill_xp(&kerub, 12, 1.25), 0);
        // monsters above us: +5 % a level, capped at +20 %
        assert_eq!(kill_xp(&monster(9, 1000, "ELITE", 0), 5, 1.0), 4800);
        assert_eq!(kill_xp(&monster(30, 1000, "ELITE", 0), 5, 1.0), 4800);
        assert_eq!(base_xp(&monster(1, 100, "", 0)), 0);
    }

    #[test]
    fn maps() {
        assert_eq!(map_multiplier(None), 1.25);
        assert_eq!(map_multiplier(Some(1)), 1.5);
        assert_eq!(map_multiplier(Some(6)), 9.0);
        assert_eq!(map_multiplier(Some(12)), 1.5);
    }

    #[test]
    fn levels() {
        let t = XpTable::from_totals(vec![0, 400, 1433, 3820]);
        assert_eq!(t.need(1), 400);
        assert_eq!(t.need(3), 2387);
        assert_eq!(t.need(0), 0);
        assert_eq!(t.need(4), 0);
    }
}
