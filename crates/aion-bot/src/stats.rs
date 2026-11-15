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
    /// Experience all bots gained.
    pub xp: AtomicU64,
    pub packets_in: AtomicU64,
}

impl Stats {
    pub fn inc(c: &AtomicU64) {
        c.fetch_add(1, Relaxed);
    }

    pub fn summary(&self) -> String {
        format!(
            "in_world={} logins={} login_failures={} disconnects={} kills={} deaths={} resurrected={} attacks={} attack_rejects={} casts={} skill_hits={} loots={} moves={} no_path={} quest_updates={} quests_done={} consumables={} sold={} listed={} relisted={} bought={} escapes={} siege_joins={} siege_kills={} pvp_fights={} pvp_kills={} pvp_runs={} pvp_returns={} legion_joins={} chat_said={} chat_replies={} gathers={} skill_ups={} trained={} crafts={} craft_fails={} work_orders={} instance_runs={} instance_wipes={} rolls={} rolls_won={} pulls={} rests={} xp={} packets_in={}",
            self.in_world.load(Relaxed),
            self.logins.load(Relaxed),
            self.login_failures.load(Relaxed),
            self.disconnects.load(Relaxed),
            self.kills.load(Relaxed),
            self.deaths.load(Relaxed),
            self.resurrected.load(Relaxed),
            self.attacks.load(Relaxed),
            self.attack_rejects.load(Relaxed),
            self.casts.load(Relaxed),
            self.skill_hits.load(Relaxed),
            self.loots.load(Relaxed),
            self.moves.load(Relaxed),
            self.no_path.load(Relaxed),
            self.quest_updates.load(Relaxed),
            self.quests_done.load(Relaxed),
            self.consumables.load(Relaxed),
            self.sold.load(Relaxed),
            self.listed.load(Relaxed),
            self.relisted.load(Relaxed),
            self.bought.load(Relaxed),
            self.escapes.load(Relaxed),
            self.siege_joins.load(Relaxed),
            self.siege_kills.load(Relaxed),
            self.pvp_fights.load(Relaxed),
            self.pvp_kills.load(Relaxed),
            self.pvp_runs.load(Relaxed),
            self.pvp_returns.load(Relaxed),
            self.legion_joins.load(Relaxed),
            self.chat_said.load(Relaxed),
            self.chat_replies.load(Relaxed),
            self.gathers.load(Relaxed),
            self.skill_ups.load(Relaxed),
            self.trained.load(Relaxed),
            self.crafts.load(Relaxed),
            self.craft_fails.load(Relaxed),
            self.work_orders.load(Relaxed),
            self.instance_runs.load(Relaxed),
            self.instance_wipes.load(Relaxed),
            self.rolls.load(Relaxed),
            self.rolls_won.load(Relaxed),
            self.pulls.load(Relaxed),
            self.rests.load(Relaxed),
            self.xp.load(Relaxed),
            self.packets_in.load(Relaxed),
        )
    }
}
