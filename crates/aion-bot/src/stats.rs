//! Counters shared by all bots.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};

#[derive(Debug, Default)]
pub struct Stats {
    pub in_world: AtomicI64,
    pub logins: AtomicU64,
    pub login_failures: AtomicU64,
    pub disconnects: AtomicU64,
    pub kills: AtomicU64,
    pub deaths: AtomicU64,
    pub attacks: AtomicU64,
    pub attack_rejects: AtomicU64,
    pub casts: AtomicU64,
    pub skill_hits: AtomicU64,
    pub loots: AtomicU64,
    pub moves: AtomicU64,
    /// Moves given up because the navmesh had no (short enough) path.
    pub no_path: AtomicU64,
    /// SM_QUEST_ACTION add/update/complete for the bot's quests.
    pub quest_updates: AtomicU64,
    pub quests_done: AtomicU64,
    /// Potions and scrolls used.
    pub consumables: AtomicU64,
    /// Item stacks sold to merchants.
    pub sold: AtomicU64,
    /// Broker listings made, stacks put together for a listing (`relisted`: the name stayed), and purchases.
    pub listed: AtomicU64,
    pub relisted: AtomicU64,
    pub bought: AtomicU64,
    /// Return/Escape casts that took a trapped bot to its obelisk.
    pub escapes: AtomicU64,
    /// Sieges joined, and siege NPCs we went for that died (gates, generators, bosses, guards).
    pub siege_joins: AtomicU64,
    pub siege_kills: AtomicU64,
    /// Fights back against players of the other race who attacked us, and those we killed.
    pub pvp_fights: AtomicU64,
    pub pvp_kills: AtomicU64,
    /// Runs from players (`pvp`), and Return/Escape casts after one.
    pub pvp_runs: AtomicU64,
    pub pvp_returns: AtomicU64,
    /// Legion invites accepted.
    pub legion_joins: AtomicU64,
    /// Chat lines said, and of those queued, the answers to someone (`--chat`).
    pub chat_said: AtomicU64,
    pub chat_replies: AtomicU64,
    /// Deaths ended by someone's resurrection (instead of the bind point).
    pub resurrected: AtomicU64,
    /// Gatherings that gave an item, gathering/crafting skill levels gained, grades bought from masters.
    pub gathers: AtomicU64,
    pub skill_ups: AtomicU64,
    pub trained: AtomicU64,
    /// Items crafted, crafts that failed, work orders handed in.
    pub crafts: AtomicU64,
    pub craft_fails: AtomicU64,
    pub work_orders: AtomicU64,
    /// Group instances a party's driver led its party into, and party wipes inside.
    pub instance_runs: AtomicU64,
    pub instance_wipes: AtomicU64,
    /// Group loot rolls we took part in (not passes), and the ones we won.
    pub rolls: AtomicU64,
    pub rolls_won: AtomicU64,
    /// Fights with elites and bosses a party started together, and times a bot sat down to rest.
    pub pulls: AtomicU64,
    pub rests: AtomicU64,
    /// Spirits summoned (TODO 32).
    pub summons: AtomicU64,
    /// Spirit commands carried out by our spirit (CM_SUMMON_CASTSPELL).
    pub spirit_orders: AtomicU64,
    /// Experience all bots gained.
    pub xp: AtomicU64,
    pub packets_in: AtomicU64,
}

impl Stats {
    pub fn inc(c: &AtomicU64) {
        c.fetch_add(1, Relaxed);
    }

    /// Every counter by name, in the status line's order.
    pub fn counters(&self) -> Vec<(&'static str, i64)> {
        vec![
            ("in_world", self.in_world.load(Relaxed)),
            ("logins", self.logins.load(Relaxed) as i64),
            ("login_failures", self.login_failures.load(Relaxed) as i64),
            ("disconnects", self.disconnects.load(Relaxed) as i64),
            ("kills", self.kills.load(Relaxed) as i64),
            ("deaths", self.deaths.load(Relaxed) as i64),
            ("resurrected", self.resurrected.load(Relaxed) as i64),
            ("attacks", self.attacks.load(Relaxed) as i64),
            ("attack_rejects", self.attack_rejects.load(Relaxed) as i64),
            ("casts", self.casts.load(Relaxed) as i64),
            ("skill_hits", self.skill_hits.load(Relaxed) as i64),
            ("loots", self.loots.load(Relaxed) as i64),
            ("moves", self.moves.load(Relaxed) as i64),
            ("no_path", self.no_path.load(Relaxed) as i64),
            ("quest_updates", self.quest_updates.load(Relaxed) as i64),
            ("quests_done", self.quests_done.load(Relaxed) as i64),
            ("consumables", self.consumables.load(Relaxed) as i64),
            ("sold", self.sold.load(Relaxed) as i64),
            ("listed", self.listed.load(Relaxed) as i64),
            ("relisted", self.relisted.load(Relaxed) as i64),
            ("bought", self.bought.load(Relaxed) as i64),
            ("escapes", self.escapes.load(Relaxed) as i64),
            ("siege_joins", self.siege_joins.load(Relaxed) as i64),
            ("siege_kills", self.siege_kills.load(Relaxed) as i64),
            ("pvp_fights", self.pvp_fights.load(Relaxed) as i64),
            ("pvp_kills", self.pvp_kills.load(Relaxed) as i64),
            ("pvp_runs", self.pvp_runs.load(Relaxed) as i64),
            ("pvp_returns", self.pvp_returns.load(Relaxed) as i64),
            ("legion_joins", self.legion_joins.load(Relaxed) as i64),
            ("chat_said", self.chat_said.load(Relaxed) as i64),
            ("chat_replies", self.chat_replies.load(Relaxed) as i64),
            ("gathers", self.gathers.load(Relaxed) as i64),
            ("skill_ups", self.skill_ups.load(Relaxed) as i64),
            ("trained", self.trained.load(Relaxed) as i64),
            ("crafts", self.crafts.load(Relaxed) as i64),
            ("craft_fails", self.craft_fails.load(Relaxed) as i64),
            ("work_orders", self.work_orders.load(Relaxed) as i64),
            ("instance_runs", self.instance_runs.load(Relaxed) as i64),
            ("instance_wipes", self.instance_wipes.load(Relaxed) as i64),
            ("rolls", self.rolls.load(Relaxed) as i64),
            ("rolls_won", self.rolls_won.load(Relaxed) as i64),
            ("pulls", self.pulls.load(Relaxed) as i64),
            ("rests", self.rests.load(Relaxed) as i64),
            ("summons", self.summons.load(Relaxed) as i64),
            ("spirit_orders", self.spirit_orders.load(Relaxed) as i64),
            ("xp", self.xp.load(Relaxed) as i64),
            ("packets_in", self.packets_in.load(Relaxed) as i64),
        ]
    }

    pub fn summary(&self) -> String {
        self.counters().iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join(" ")
    }
}
