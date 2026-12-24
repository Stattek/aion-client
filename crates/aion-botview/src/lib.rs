//! What the bot status API (`aion-bot --api`) sends, as JSON:
//! - `GET /api/bots` → `Vec<BotSummary>`, one row per bot,
//! - `GET /api/bots/{index}` → `BotDetail`,
//! - `GET /api/process` → `ProcessView`,
//! - `GET /api/time` → `TimeView`: time spent per activity, per bot,
//! - `GET /api/deaths/{from}` → `DeathsView`: this run's deaths but the first `from`,
//! - `GET /api/terrain/{map}` → `TerrainView`, 404 for a map without a navmesh.
//!
//! Shared by the bot process and `aion-botctl`, so both read and write the same types.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Where a bot's connection is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Conn {
    /// Logging in, choosing or creating the character, entering the world.
    #[default]
    Connecting,
    InWorld,
    /// The session ended; the next login is `in_s` seconds away.
    Reconnecting { in_s: u64, last_error: String },
    /// The bot is done (run over, Ctrl-C, or no `--reconnect`).
    Stopped { last_error: Option<String> },
}

impl Conn {
    pub fn label(&self) -> &'static str {
        match self {
            Conn::Connecting => "connecting",
            Conn::InWorld => "in world",
            Conn::Reconnecting { .. } => "reconnecting",
            Conn::Stopped { .. } => "stopped",
        }
    }
}

/// What a bot spends its time on. Walking or flying to something counts as that thing (a long
/// walk to a merchant is `Sell`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Default)]
pub enum Activity {
    Quest,
    /// Hunting for experience (`--quests fastest` grind spots, `--behavior hunt`).
    Grind,
    Siege,
    /// In a group instance, or gathering at its door.
    Instance,
    Sell,
    Broker,
    /// Storing or taking out stigmas and bundles.
    Warehouse,
    CoinShop,
    Train,
    Gather,
    WorkOrder,
    Bind,
    /// Casting Return/Escape out of a place with no way out.
    Escape,
    Rest,
    /// Following a group's driver or a player leading the party.
    FollowGroup,
    /// Running from a player (`pvp`).
    Flee,
    Dead,
    #[default]
    Idle,
    /// Logging in or waiting to reconnect.
    Offline,
}

impl Activity {
    pub const ALL: [Activity; 19] = [
        Activity::Quest,
        Activity::Grind,
        Activity::Siege,
        Activity::Instance,
        Activity::Sell,
        Activity::Broker,
        Activity::Warehouse,
        Activity::CoinShop,
        Activity::Train,
        Activity::Gather,
        Activity::WorkOrder,
        Activity::Bind,
        Activity::Escape,
        Activity::Rest,
        Activity::FollowGroup,
        Activity::Flee,
        Activity::Dead,
        Activity::Idle,
        Activity::Offline,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Activity::Quest => "quest",
            Activity::Grind => "grind",
            Activity::Siege => "siege",
            Activity::Instance => "instance",
            Activity::Sell => "sell",
            Activity::Broker => "broker",
            Activity::Warehouse => "warehouse",
            Activity::CoinShop => "coin shop",
            Activity::Train => "train",
            Activity::Gather => "gather",
            Activity::WorkOrder => "work order",
            Activity::Bind => "bind",
            Activity::Escape => "escape",
            Activity::Rest => "rest",
            Activity::FollowGroup => "follow group",
            Activity::Flee => "flee",
            Activity::Dead => "dead",
            Activity::Idle => "idle",
            Activity::Offline => "offline",
        }
    }
}

/// What the bot's body is doing, whatever it is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Default)]
pub enum Motion {
    Fighting,
    Walking,
    /// Flying, gliding, jumping, on a flight transport or in a windstream.
    Flying,
    /// At an NPC: dialogs, shops, brokers, masters, teleporters, obelisks.
    Npc,
    Looting,
    Gathering,
    Crafting,
    /// Using a quest object.
    Using,
    /// Teleport animation, Return/Escape cast.
    Teleporting,
    Dead,
    #[default]
    Idle,
    Offline,
}

impl Motion {
    pub const ALL: [Motion; 12] = [
        Motion::Fighting,
        Motion::Walking,
        Motion::Flying,
        Motion::Npc,
        Motion::Looting,
        Motion::Gathering,
        Motion::Crafting,
        Motion::Using,
        Motion::Teleporting,
        Motion::Dead,
        Motion::Idle,
        Motion::Offline,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Motion::Fighting => "fighting",
            Motion::Walking => "walking",
            Motion::Flying => "flying",
            Motion::Npc => "at an NPC",
            Motion::Looting => "looting",
            Motion::Gathering => "gathering",
            Motion::Crafting => "crafting",
            Motion::Using => "using",
            Motion::Teleporting => "teleporting",
            Motion::Dead => "dead",
            Motion::Idle => "idle",
            Motion::Offline => "offline",
        }
    }
}

/// A bot's place in a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Default)]
pub enum GroupRole {
    #[default]
    Solo,
    /// Leads its group or alliance.
    Leader,
    Member,
}

/// One row of the bot list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct BotSummary {
    /// Bot index (account `bot<index:04>`).
    pub index: u32,
    pub account: String,
    /// Character name (empty until the character is chosen).
    pub name: String,
    /// `PlayerClass` name, e.g. `CLERIC` (empty until known).
    pub class: String,
    /// `Elyos` / `Asmodian` (empty until known).
    pub race: String,
    pub level: u16,
    /// Experience within the level, 0-100 (`None` until the server says).
    pub exp_pct: Option<f32>,
    pub conn: Conn,
    pub map_id: u32,
    pub map_name: String,
    /// The map's region as the server names it (`ELYSEA`, `ASMODAE`, `ABYSS`, `BALAUREA`,
    /// `PANESTERRA`), empty when it gives none.
    #[serde(default)]
    pub map_type: String,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub hp: u32,
    pub max_hp: u32,
    pub mp: u32,
    pub max_mp: u32,
    pub dp: u32,
    /// Flight time left and maximum, in seconds.
    pub fp: u32,
    pub max_fp: u32,
    pub flying: bool,
    pub dead: bool,
    pub resting: bool,
    #[serde(default)]
    pub group_role: GroupRole,
    pub activity: Activity,
    pub motion: Motion,
    /// What the bot is doing now, in a few words ("attacking Mosbear (62 %)").
    pub doing: String,
    /// What it is working towards: the quest, the job, the grind spot.
    pub focus: String,
    /// Deaths this run and experience gained this session (`None` from an aion-bot older than
    /// 2026-12-23, which only had them in `BotDetail`).
    #[serde(default)]
    pub deaths: Option<u64>,
    #[serde(default)]
    pub xp_gained: Option<u64>,
    /// The group's id, the same for all its members (`None`: solo, or an aion-bot older than
    /// 2026-12-23).
    #[serde(default)]
    pub group: Option<u32>,
}

impl BotSummary {
    pub fn hp_pct(&self) -> u32 {
        pct(self.hp, self.max_hp)
    }

    pub fn mp_pct(&self) -> u32 {
        pct(self.mp, self.max_mp)
    }
}

/// `v` of `max` in percent (100 when `max` is 0, as before the first stats packet).
pub fn pct(v: u32, max: u32) -> u32 {
    if max == 0 {
        100
    } else {
        (v as u64 * 100 / max as u64).min(100) as u32
    }
}

/// A buff or debuff on the bot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectView {
    pub skill: u16,
    pub name: String,
    pub level: u8,
    /// Seconds left (`None`: no end shown).
    pub secs_left: Option<u32>,
    pub debuff: bool,
    /// Cast by the bot itself.
    pub own: bool,
}

/// The bot's target, or what attacks it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TargetView {
    pub object_id: u32,
    pub name: String,
    pub level: u8,
    pub hp_pct: u8,
    /// A player of the other race.
    pub player: bool,
    /// Meters from the bot.
    pub distance: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemberView {
    pub object_id: u32,
    pub name: String,
    pub class: String,
    pub level: u8,
    pub hp_pct: u32,
    pub mp_pct: u32,
    pub map_id: u32,
    pub online: bool,
    pub flying: bool,
    /// One of our bots (not a player).
    pub bot: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupView {
    pub id: u32,
    pub leader: u32,
    pub alliance: bool,
    /// Other members (not the bot).
    pub members: Vec<MemberView>,
    /// The member the bot follows now (driver or player leader).
    pub following: Option<u32>,
}

/// Everything about one bot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct BotDetail {
    pub summary: BotSummary,
    /// The AI's state ("Moving", "Attacking", …) with its details.
    pub state: String,
    /// Where a walk is headed and why.
    pub goal: Option<String>,
    /// The quest task under way.
    pub task: Option<String>,
    /// The job running (`jobs`), and the jobs waiting with how long they have waited.
    pub job: Option<String>,
    pub jobs_waiting: String,
    /// Jobs done this session: `kind runs/overdue avg-wait/max-wait`.
    pub jobs_ran: String,
    pub target: Option<TargetView>,
    /// What last hit the bot, seconds ago.
    pub attacked_by: Option<(TargetView, u32)>,
    /// Monsters that have the bot as their target now.
    pub targeted_by: u32,
    pub group: Option<GroupView>,
    pub effects: Vec<EffectView>,
    /// `AbnormalState` bits (stun, root, …) from the server.
    pub abnormals: u64,
    pub heading: u8,
    pub ground_speed: Option<f32>,
    pub fly_speed: Option<f32>,
    pub on_transport: bool,
    /// The obelisk the bot revives at: map name and position.
    pub bind_point: Option<String>,
    /// A Spiritmaster's spirit: which, its HP, what it does (TODO 32).
    #[serde(default)]
    pub spirit: Option<String>,
    /// How it treats players of the other race now: `off`, `defend` or `pvp` (empty from an
    /// aion-bot older than 2026-12-24).
    #[serde(default)]
    pub pvp: String,
    pub kinah: u64,
    pub free_slots: u32,
    pub quests_active: u32,
    /// This run (across reconnects).
    pub kills: u64,
    pub deaths: u64,
    /// Experience gained this session.
    pub xp_gained: u64,
    /// Seconds since this session entered the world.
    pub session_s: u64,
    /// Seconds spent per activity and per motion this run.
    pub activity_s: BTreeMap<Activity, f64>,
    pub motion_s: BTreeMap<Motion, f64>,
}

/// Process-wide counters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ProcessView {
    pub uptime_s: u64,
    pub rss_mb: u64,
    pub bots: u32,
    pub in_world: i64,
    /// `Stats` counters by name (kills, deaths, xp, quests_done, …), in the status line's order.
    pub counters: Vec<(String, i64)>,
}

impl ProcessView {
    pub fn counter(&self, name: &str) -> i64 {
        self.counters.iter().find(|(n, _)| n == name).map_or(0, |(_, v)| *v)
    }
}

/// One bot's time this run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct BotTime {
    pub index: u32,
    pub name: String,
    pub race: String,
    pub class: String,
    pub level: u16,
    pub activity: Activity,
    pub motion: Motion,
    pub activity_s: BTreeMap<Activity, f64>,
    pub motion_s: BTreeMap<Motion, f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TimeView {
    pub uptime_s: u64,
    pub bots: Vec<BotTime>,
}

/// One death of a bot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DeathView {
    /// Seconds into the run (`DeathsView::uptime_s`).
    pub at_s: f64,
    pub index: u32,
    pub name: String,
    pub level: u16,
    pub map_id: u32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    /// What killed it ("a player" for one), empty when unknown.
    pub killer: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DeathsView {
    pub uptime_s: f64,
    /// In the order they happened.
    pub deaths: Vec<DeathView>,
}

/// A map's walkable ground from above, over the box that has any. Rows go along x (south on the
/// game's map), columns along y (east).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TerrainView {
    pub map_id: u32,
    /// The first cell's corner: its smallest x and y.
    pub origin: [f32; 2],
    /// Meters per cell.
    pub cell: f32,
    pub rows: u32,
    pub cols: u32,
    /// The highest ground in each cell, row by row: a space for none, else a letter from `a`
    /// (lowest) to `TerrainView::TOP`.
    pub heights: String,
}

impl TerrainView {
    pub const TOP: u8 = b't';
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_round_trip() {
        let mut d = BotDetail::default();
        d.summary.index = 400;
        d.summary.conn = Conn::Reconnecting { in_s: 60, last_error: "login failed: reason 7".into() };
        d.activity_s.insert(Activity::Quest, 12.5);
        d.activity_s.insert(Activity::WorkOrder, 3.0);
        d.motion_s.insert(Motion::Npc, 1.0);
        d.effects.push(EffectView { skill: 1, name: "Blessing".into(), level: 2, secs_left: Some(30), debuff: false, own: true });
        let json = serde_json::to_string(&d).unwrap();
        assert!(json.contains("\"WorkOrder\":3.0"), "{json}");
        let back: BotDetail = serde_json::from_str(&json).unwrap();
        assert_eq!(back, d);
    }

    /// A row from an older aion-bot, without deaths and experience, still reads.
    #[test]
    fn older_rows_still_read() {
        let mut v = serde_json::to_value(BotSummary { index: 400, deaths: Some(3), xp_gained: Some(9), ..Default::default() }).unwrap();
        let o = v.as_object_mut().unwrap();
        assert!(o.remove("deaths").is_some() && o.remove("xp_gained").is_some());
        let back: BotSummary = serde_json::from_value(v).unwrap();
        assert_eq!((back.index, back.deaths, back.xp_gained), (400, None, None));
    }

    #[test]
    fn percentages() {
        assert_eq!(pct(50, 200), 25);
        assert_eq!(pct(5, 0), 100);
        assert_eq!(pct(300, 200), 100);
    }
}
