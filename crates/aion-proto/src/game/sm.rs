//! Server packet decoders. Packets the bot doesn't need stay `Other` (bodies are length-framed,
//! so skipping them is always safe). Decoders read only the leading fields they need.

use super::cm::move_type as mask;
use super::opcodes::sm;
use super::types::{CharacterInfo, Platform, Position, Race};
use crate::codec::{Reader, Result};

/// In a glide flag: one more byte follows (`GlideFlag.WIND_BOX`).
const WIND_BOX: u8 = 0x80;

/// The platform at the end of a player's SM_MOVE, after what its other bits bring.
fn platform(r: &mut Reader, move_type: u8) -> Result<Platform> {
    // (the destination is read already; without ABSOLUTE it is a direction)
    if move_type & mask::START_TO_POINT == mask::START_DIRECTION {
        r.skip(12)?;
    }
    // the glide flag, with a second byte in a wind box
    if move_type & mask::GLIDE != 0 && r.u8()? & WIND_BOX != 0 {
        r.skip(1)?;
    }
    Ok(Platform { id: r.u32()?, part: r.u32()?, at: [r.f32()?, r.f32()?, r.f32()?] })
}

#[derive(Debug, Clone, Default)]
pub struct VersionCheck {
    pub answer: u8,
    pub server_id: u8,
    /// Minimum ms between CM_CASTSPELL packets (`DAT_10e9d2ec` in the client).
    pub skill_packet_delay_ms: u16,
    pub channel_chat_level: u8,
    /// The server's local time minus UTC, in seconds, daylight saving included: its day, and the
    /// daily limits with it, starts at that midnight.
    pub utc_offset_secs: i32,
    pub chat_servers: Vec<([u8; 4], u16)>,
}

/// One fortress, artifact or outpost in SM_SIEGE_LOCATION_INFO (`SM_SIEGE_LOCATION_INFO.writeImpl`,
/// 40 bytes each).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SiegeLoc {
    pub id: u32,
    pub legion_id: u32,
    /// Owner: 0 Elyos, 1 Asmodians, 2 Balaur.
    pub race: u8,
    /// Under siege now (the server writes 2 for yes, 0 for no).
    pub vulnerable: bool,
    /// The owner race may teleport there.
    pub can_teleport: bool,
    /// 0 invulnerable, 1 vulnerable.
    pub next_state: u8,
}

/// SM_KISK_UPDATE (`SM_KISK_UPDATE.writeImpl`, 8 x u32).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KiskUpdate {
    pub object_id: u32,
    /// Who placed it.
    pub creator: u32,
    /// Who may bind: 0 anyone, 1 the race, 2 the legion, 3 the owner, 4 the owner's group, 5 the
    /// owner's group or alliance (`Kisk.isUseAllowed`).
    pub use_mask: u32,
    pub members: u32,
    pub max_members: u32,
    /// Revives left; it goes with the last one.
    pub revives: u32,
    pub max_revives: u32,
    /// Seconds it still lives (0: it is gone).
    pub seconds: u32,
}

/// SM_NPC_INFO leading fields (`SM_NPC_INFO.writeImpl`, client `NpcInfo_Parse` 0x1035fbb0).
#[derive(Debug, Clone)]
pub struct NpcInfo {
    pub object_id: u32,
    pub template_id: u32,
    /// `CreatureType`: 0 attackable, 2 peace, 8 aggressive, 10 invulnerable, 38 friend, 54 support.
    pub creature_type: u8,
    pub state: u16,
    pub position: Position,
    pub hp_percent: u8,
    pub max_hp: u32,
    pub level: u8,
    /// Not an NPC but a player of the other race (SM_PLAYER_INFO with the enemy flag), kept
    /// where the monsters are so that a fight with one works like any other. Template id and max
    /// HP are 0; the level comes from the packet's tail (0 when unknown).
    pub player: bool,
    /// Who made it (`creatorId`): the master of a summon (our spirit has our object id), a kisk's
    /// owner, … 0 for ordinary NPCs.
    pub creator: u32,
    /// Movement speed (m/s) and attack speed (ms) as the packet gives them; 0 when the packet's tail
    /// wasn't read (NPCs with override gear).
    pub speed: f32,
    pub attack_speed: u16,
}

impl NpcInfo {
    /// A monster we may attack. Not players: those are only fought back (`is_enemy_player`).
    pub fn is_attackable(&self) -> bool {
        !self.player && matches!(self.creature_type, 0 | 8)
    }

    pub fn is_enemy_player(&self) -> bool {
        self.player && self.creature_type == 0
    }
}

/// What SM_PLAYER_INFO says of a player after the position and id (`SM_PLAYER_INFO.writeImpl`).
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerDetails {
    /// The server's "enemy" byte: 0 for a player we may attack (the other race in a PvP area,
    /// a duel partner, …), 0x26 otherwise.
    pub enemy: bool,
    pub race: u8,
    pub class_id: u8,
    /// `CreatureState` bits (dead: 1 + 2 + 4).
    pub state: u16,
    pub name: String,
    pub hp_percent: u8,
    /// From the packet's fixed tail (`PLAYER_INFO_TAIL`); 0 when the tail didn't check out.
    pub level: u8,
    /// `AbyssRank` id (1 = soldier rank 9), 0 when unknown.
    pub abyss_rank: u16,
    /// The object the player has selected (0: none or unknown).
    pub target: u32,
    /// Its movement speed (m/s), when found (`player_info_speed`).
    pub speed: Option<f32>,
}

/// SM_PLAYER_INFO ends in a block of fixed size after the player's note: level H, display H,
/// deny H, abyss rank H, H, target D, C, team D, mentor C, house D, membership D, D, C (3 or 5),
/// C, C, C. What comes before it can't be walked: the equipment and looks, two strings, and an
/// 8-byte flight path only while the player rides a flight transporter or windstream
/// (`isUsingFlightTransporterOrWindstream`), with nothing saying so. So the tail is read from the end.
pub const PLAYER_INFO_TAIL: usize = 36;

/// (level, abyss rank, target) from the last `PLAYER_INFO_TAIL` bytes, if they look like it.
fn player_info_tail(tail: &[u8]) -> Option<(u8, u16, u32)> {
    if tail.len() != PLAYER_INFO_TAIL || !matches!(tail[PLAYER_INFO_TAIL - 4], 3 | 5) {
        return None;
    }
    let level = u16::from_le_bytes([tail[0], tail[1]]);
    let rank = u16::from_le_bytes([tail[6], tail[7]]);
    let target = u32::from_le_bytes([tail[10], tail[11], tail[12], tail[13]]);
    (1..=80).contains(&level).then_some((level as u8, rank, target))
}

/// The movement speed in `rest` (SM_PLAYER_INFO after the HP): it can't be walked to there either, but
/// the position `at` (the packet's first 12 bytes) comes again a fixed way behind it: speed F, attack speed
/// base H and current H, port animation C, store message S (empty without a store), direction 3 F, position 3 F.
fn player_info_speed(rest: &[u8], at: &[u8]) -> Option<f32> {
    const BACK: usize = 4 + 2 + 2 + 1 + 2 + 12;
    let i = rest.windows(12).rposition(|w| w == at)?.checked_sub(BACK)?;
    let speed = f32::from_le_bytes(rest[i..i + 4].try_into().ok()?);
    let attack = u16::from_le_bytes([rest[i + 4], rest[i + 5]]);
    // (with a store's message in between these are some other bytes)
    (rest[i + 9..i + 11] == [0, 0] && (500..=6000).contains(&attack) && (0.0..=50.0).contains(&speed)).then_some(speed)
}

impl PlayerDetails {
    pub fn dead(&self) -> bool {
        // (8 alone: died flying, FLOATING_CORPSE without ACTIVE)
        self.state & 7 == 7 || self.state & 0xF == 8
    }
}

/// Own stats from SM_STATS_INFO.
#[derive(Debug, Clone, Default)]
pub struct StatsInfo {
    pub object_id: u32,
    pub level: u16,
    pub max_hp: u32,
    pub hp: u32,
    pub max_mp: u32,
    pub mp: u32,
    /// Attack range in meters.
    pub attack_range: f32,
    /// Auto-attack interval in ms.
    pub attack_speed: u16,
    /// Current class (`PlayerClass` id; changes at Ascension), when the packet carries it.
    pub class_id: Option<u32>,
}

/// One instance in SM_INSTANCE_INFO: the cooldown id (`instance_cooltimes.xml` `id`), seconds
/// until the entry count resets (0 or less: no cooldown running), entries allowed per reset
/// and entries used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstanceEntry {
    pub cooltime_id: u32,
    pub seconds_left: i32,
    pub max: u32,
    pub used: u32,
}

/// One player's instance entries in SM_INSTANCE_INFO (we or a team member).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceEntries {
    pub object_id: u32,
    pub name: String,
    pub entries: Vec<InstanceEntry>,
}

/// SM_GROUP_LOOT: a roll or bid for a drop. `player` 0 opens it (answer with CM_GROUP_LOOT);
/// otherwise it reports `player`'s `value` (0 passed), or with `value` [`GROUP_LOOT_RESULT`]
/// the winner (`player` 1: everyone passed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupLoot {
    pub group: u32,
    pub index: u32,
    pub count: u32,
    pub item_id: u32,
    pub corpse: u32,
    /// 2 roll, 3 bid.
    pub mode: u8,
    pub player: u32,
    pub value: u32,
}

/// `SM_GROUP_LOOT.value` of the packet that ends a roll.
pub const GROUP_LOOT_RESULT: u32 = 0xFFFF_FFFF;

/// One of our own effects in SM_ABNORMAL_STATE (12 bytes; retail `SM_ABNORMAL_STATE_Handler`
/// `0x1036e030` reads them in this order and adds each with `World_AddOwnAbnormalEffect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AbnormalEffect {
    /// Who cast it (us for our own buffs).
    pub effector: u32,
    pub skill: u16,
    pub level: u8,
    /// `SkillTargetSlot` ordinal: 0 BUFF, 1 DEBUFF, 2 CHANT, 3 SPEC, 4 SPEC2 (soul sickness), 5 BOOST, 6 NOSHOW, 7 NONE.
    pub slot: u8,
    /// Time left in ms (0 or -1, `u32::MAX`: no end shown, like toggles and auras).
    pub remaining_ms: u32,
}

/// `AbnormalEffect::slot` values.
pub mod effect_slot {
    pub const BUFF: u8 = 0;
    pub const DEBUFF: u8 = 1;
    pub const CHANT: u8 = 2;
    pub const SPEC: u8 = 3;
    pub const SPEC2: u8 = 4;
    pub const BOOST: u8 = 5;
}

#[derive(Debug, Clone)]
pub struct LootItem {
    pub index: u8,
    pub item_id: u32,
    pub count: u32,
    pub needs_confirmation: bool,
}

/// SM_GROUP_MEMBER_INFO: a group member's state (sent on joins, stat changes and every 2 s
/// while the member moves).
#[derive(Debug, Clone, PartialEq)]
pub struct GroupMember {
    pub group_id: u32,
    pub object_id: u32,
    pub max_hp: u32,
    pub hp: u32,
    pub max_mp: u32,
    pub mp: u32,
    pub map_id: u32,
    /// Map + instance - 1: which copy of the map (a channel, an instance), like `World::client_world_id`.
    pub copy: u32,
    pub position: Position,
    pub class_id: u8,
    pub level: u8,
    /// `GroupEvent`: 0 leave, 1 movement, 3 disconnected, 5 join, 7 enter offline, 13 enter/update.
    pub event: u8,
    pub flying: bool,
    /// With join/enter/update events.
    pub name: Option<String>,
}

/// SM_FIND_GROUP 0: a recruitment on the group finder board (own race only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recruitment {
    /// Team id, or the recruiter's object id while solo.
    pub id: u32,
    pub solo: bool,
    pub message: String,
    pub name: String,
    pub size: u8,
    pub min_level: u8,
    pub max_level: u8,
}

/// SM_FIND_GROUP 4: a player looking for a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Application {
    pub player: u32,
    pub message: String,
    pub name: String,
    pub class_id: u8,
    pub level: u8,
}

pub mod group_event {
    pub const LEAVE: u8 = 0;
    pub const MOVEMENT: u8 = 1;
    pub const DISCONNECTED: u8 = 3;
}

/// Quest state as SM_QUEST_LIST / SM_QUEST_ACTION carry it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuestEntry {
    pub quest_id: u32,
    /// `QuestStatus`: see [`quest_status`].
    pub status: u8,
    /// Six 6-bit vars (var n = `vars >> (6 * n) & 0x3f`), flags in the top byte.
    pub vars: u32,
}

impl QuestEntry {
    pub fn var(&self, n: u8) -> u8 {
        ((self.vars & 0x00ff_ffff) >> (6 * n as u32) & 0x3f) as u8
    }

    /// Quest var `n` (0-4) as the server packs it (`QuestVars.getQuestVars`: var n at bits
    /// 6n..6n+5, the top byte included): handlers count kills in var 4 too (2947: the arena's
    /// kill count), which [`var`](Self::var) masks away.
    pub fn counter(&self, n: u8) -> u8 {
        if n > 4 {
            return 0;
        }
        (self.vars >> (6 * n as u32) & 0x3f) as u8
    }

    /// Whether the quest is at a handler's step `step` (see [`at_step`]).
    pub fn at_step(&self, step: u8) -> bool {
        at_step(self.vars, step)
    }
}

/// Whether quest vars `vars` are at a handler's step `step`: steps past 63 are the whole var
/// value (`changeQuestStep(env, 2, 93)` sets all vars at once, 1929's 93-98), lower ones var 0.
pub fn at_step(vars: u32, step: u8) -> bool {
    if step > 0x3f {
        vars & 0x00ff_ffff == step as u32
    } else {
        (vars & 0x3f) as u8 == step
    }
}

/// `QuestStatus` values.
pub mod quest_status {
    pub const NONE: u8 = 0;
    pub const START: u8 = 3;
    pub const REWARD: u8 = 4;
    pub const COMPLETE: u8 = 5;
    pub const LOCKED: u8 = 6;
}

/// `StorageType.REGULAR_WAREHOUSE`: the character warehouse, in the warehouse packets and CM_MOVE_ITEM.
pub const CHARACTER_WAREHOUSE: u8 = 1;

/// An inventory entry: object id, item template id and stack size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InventoryItem {
    pub object_id: u32,
    pub item_id: u32,
    pub count: u64,
    /// Equipment slot mask when equipped (EQUIPPED_SLOT blob entry), 0 otherwise.
    pub equipped: u64,
    /// Equipment only.
    pub state: Option<ItemState>,
}

#[derive(Debug, Clone)]
pub enum ServerPacket {
    Key { value: u32 },
    VersionCheck(VersionCheck),
    L2AuthLoginCheck { result: u32 },
    AccountProperties,
    CharacterList { play_ok2: u32, characters: Vec<CharacterInfo> },
    CreateCharacter { code: u32, character: Option<CharacterInfo> },
    EnterWorldCheck { msg: u8 },
    PlayerSpawn { client_world_id: u32, world_id: u32, position: Position },
    Pong { echo: bool },
    TimeCheck { server_uptime: u32, echo: u32 },
    QuitResponse { result: u8, value: u32 },
    NpcInfo(NpcInfo),
    Delete { object_id: u32, animation: u8 },
    /// `destination`: where a moving NPC is heading (absolute target point), if it is.
    /// `platform`: the lift or ship a player stands on.
    Move { object_id: u32, position: Position, move_type: u8, destination: Option<Position>, platform: Option<Platform> },
    StatsInfo(StatsInfo),
    StatUpdateHp { hp: u32, max_hp: u32 },
    AttackStatus { object_id: u32, value: i32, kind: u8, percent: u8 },
    /// `counter`: what the target did against the first hit, `counter_flag::*` (it lets a
    /// player target use a counter skill for 5 s, `Player.setLastCounterSkill`).
    Attack { attacker: u32, target: u32, target_hp_percent: u8, attacker_hp_percent: u8, counter: u16 },
    AttackResponse { message: u8, count: u8 },
    TargetSelected { object_id: u32, level: u16, max_hp: u32, hp: u32 },
    /// SM_LOOKATOBJECT (40, `[S_NPC_CHANGED_TARGET]`): an NPC's new target (0: none) and heading,
    /// sent by the server on every target change (`NpcController.onTargetChanged`): how a client
    /// sees a monster turn on it before the first hit.
    LookAt { object_id: u32, target: u32, heading: u8 },
    /// Own death: revive options (`SM_DIE.writeImpl`: u8 skill, u8 item, u32 seconds the kisk we are
    /// bound to still lives, 0 without one we may revive at, u8 instance revive, u8 invasion). Sent
    /// again when that kisk goes while we lie dead.
    Die { revive_by_skill: bool, revive_by_item: bool, kisk_seconds: u32 },
    /// SM_KISK_UPDATE: a kisk of our race in sight, or the one we are bound to.
    KiskUpdate(KiskUpdate),
    /// SM_FORTRESS_STATUS, every hour on the hour: `next_state` of each fortress (id, 1 = vulnerable),
    /// which it takes on in `seconds`.
    FortressStatus { seconds: u32, next_states: Vec<(u32, u8)> },
    /// `target`: the target object for DIE/START_LOOT/END_LOOT, the flight path id for START_FLYTELEPORT.
    /// `speed`: the sender's movement speed after the emotion (the fly speed after FLY).
    /// `state`: its `CreatureState` bits (`creature_state`), which say what kind of speed it is.
    Emotion { sender: u32, emotion: u8, state: u16, speed: f32, target: Option<u32> },
    /// SM_QUESTION_WINDOW: a yes/no question (`code` 60000: group invite, 70000: alliance invite,
    /// `params[0]` the inviter).
    QuestionWindow { code: u32, params: Vec<String>, sender_id: u32 },
    /// SM_GROUP_INFO: we are in a group (created, joined, leader or rules changed). Also
    /// SM_ALLIANCE_INFO (`alliance`): an alliance is a party like a group, of up to 24, and its
    /// members come as SM_ALLIANCE_MEMBER_INFO, laid out like SM_GROUP_MEMBER_INFO as far as we
    /// read it and decoded as [`ServerPacket::GroupMemberInfo`].
    GroupInfo { group_id: u32, leader_id: u32, alliance: bool },
    GroupMemberInfo(GroupMember),
    /// SM_LEAVE_GROUP_MEMBER: we left the group (or it was disbanded).
    LeftGroup,
    Recruitments(Vec<Recruitment>),
    Applications(Vec<Application>),
    /// SM_BIND_POINT_INFO: where we revive (`kind` 0 obelisk, 4 kisk; `kisk`: its object id, 0 when
    /// the one we were bound to is gone).
    BindPoint { kind: u8, map_id: u32, position: Position, kisk: u32 },
    /// SM_SIEGE_LOCATION_INFO: every siege location at login (`update` false), changed ones
    /// after a capture (`update` true).
    SiegeLocations { update: bool, locs: Vec<SiegeLoc> },
    /// SM_SIEGE_LOCATION_STATE: a siege started (`vulnerable`) or ended with the fortress held.
    SiegeState { id: u32, vulnerable: bool },
    /// SM_FLY_TIME: own flight time (FP) in seconds of flight.
    FlyTime { current: u32, max: u32 },
    /// SM_ABNORMAL_STATE (49): our own effects. `slots` is a mask of `1 << slot` (127 = all): the
    /// client first drops the effects it has in those slots, then adds `effects` (the server sends
    /// every shown effect each time, `PlayerEffectController.updatePlayerEffectIcons`).
    /// `abnormals`: the `AbnormalState` bit set (stun, root, sleep, …).
    AbnormalState { abnormals: u64, slots: u8, effects: Vec<AbnormalEffect> },
    /// SM_SKILL_ACTIVATION (46): one of our toggles went on or off (u16 skill, u32 1 for a removed
    /// stigma, else 0, u8 on).
    Toggled { skill: u16, on: bool },
    /// SM_MANTRA_EFFECT (208): a mantra of a player or monster in sight worked again, every 6.5 s;
    /// never one of ours (`broadcastPacket`). `aura` is its effect's skill, not the mantra's.
    MantraEffect { effector: u32, aura: u16 },
    /// SM_ABNORMAL_EFFECT (50): the `AbnormalState` bits of a creature in sight (sent whenever one
    /// of its effects starts or ends), and its effects, by slot as in `AbnormalState`. Who cast
    /// them (`effector`) is only there for players, 0 otherwise.
    CreatureState { object_id: u32, abnormals: u32, slots: u8, effects: Vec<AbnormalEffect> },
    /// SM_FORCED_MOVE (195): `target` is moved to `position` at once (pulled, knocked back or down, or
    /// put back by the server's movement checks), by `caster`. The packet has no heading (0).
    ForcedMove { caster: u32, target: u32, position: Position },
    /// SM_SUMMON_PANEL (153, S_ADD_PET): our summon is out (`SM_SUMMON_PANEL.writeImpl`: u32 obj,
    /// u16 level, 2 × u32 0, u32 hp, u32 max hp, …; client handler 0x10377b40).
    SummonPanel { object_id: u32, level: u16, hp: u32, max_hp: u32 },
    /// SM_SUMMON_UPDATE (155): our summon's level and HP (after every hit it takes).
    SummonUpdate { level: u8, hp: u32, max_hp: u32 },
    /// SM_SUMMON_OWNER_REMOVE (154, S_REMOVE_PET): our summon is gone.
    SummonRemoved { object_id: u32 },
    /// SM_SUMMON_USESKILL (162, S_ALLOW_PET_USE_SKILL): a spirit command was queued; carry it out
    /// with CM_SUMMON_CASTSPELL (client handler 0x100133c0).
    SummonUseSkill { summon: u32, skill: u16, level: u8, target: u32 },
    LootStatus { object_id: u32, status: u8 },
    LootItemList { corpse: u32, items: Vec<LootItem> },
    GroupLoot(GroupLoot),
    /// SM_INSTANCE_INFO: instance entry counts and cooldowns. `update` 0 replaces what we know
    /// of the players listed, 1 and 2 overwrite the instances listed. Our own full list comes at
    /// login; a team member's entry into an instance is sent to the whole team; CM_INSTANCE_INFO
    /// asks for more.
    InstanceInfo { update: u8, players: Vec<InstanceEntries> },
    /// Cutscene start. The server ignores CM_MOVE until the client answers CM_PLAY_MOVIE_END.
    PlayMovie(PlayMovie),
    StatUpdateMp { mp: u32, max_mp: u32 },
    /// SM_STATUPDATE_DP: divine power now (DP skills need it, `<dp value>`).
    StatUpdateDp { dp: u16 },
    /// SM_STATUPDATE_EXP: experience within the level, the part lost by dying that a soul healer
    /// gives back, and what the level takes (then repose energy now and at most, not kept).
    StatUpdateExp { shown: u64, recoverable: u64, need: u64 },
    /// Learned skills `(id, level)`; `append` is false for the full list sent on entering the world.
    SkillList { skills: Vec<(u16, u16)> },
    /// A cast with a cast time started (sent to everyone around the caster).
    CastSpell { effector: u32, skill_id: u16, level: u8, target: Option<u32>, cast_ms: u16 },
    /// A skill went off. `cooldown` is in 100 ms units; `chain_success` enables chain follow-ups.
    /// `dash`: where the skill took the caster (a dash, Retreating Slash). `moved`: where it put its
    /// targets (pulled, stumbled, knocked back): for monsters the server says so only here.
    CastSpellResult {
        effector: u32,
        target: Option<u32>,
        skill_id: u16,
        level: u8,
        cooldown: u32,
        hit_time: u16,
        chain_success: bool,
        dash: Option<Position>,
        moved: Vec<(u32, Position)>,
    },
    SkillCancel { effector: u32, skill_id: u16 },
    /// SM_RIDE_ROBOT: an Aethertech got into its mech (`robot_id` from the weapon's skin) or out
    /// of it (0). Most Aethertech skills work only inside (`ride_robot`).
    RideRobot { object_id: u32, robot_id: u32 },
    /// SM_PRICES: the price percentages services (teleports, flights) are charged at, Abyss
    /// influence included: `prices` × `modifier` × `taxes`, each rounded down
    /// (`PricesService.getPriceForService`).
    Prices { prices: u8, modifier: u8, taxes: u8 },
    /// SM_SKILL_REMOVE: a skill we lost (a stigma taken off, a temporary skill).
    SkillRemove { skill_id: u16, level: u8 },
    /// SM_SHOW_DECOMPOSABLE: the items a selectable bundle offers us, `(row index, item id, count)`.
    ShowDecomposable { object_id: u32, items: Vec<(u8, u32, u32)> },
    /// SM_SELECT_DECOMPOSABLE_RESULT: `granted` = the pick is in the cube and the bundle used up.
    SelectDecomposableResult { object_id: u32, granted: bool },
    /// `(skill id, remaining seconds)`.
    SkillCooldown { cooldowns: Vec<(u16, u32)> },
    /// SM_MESSAGE (handler 0x10369020): someone talks. `race` = sender race + 1 while cross-faction chat
    /// is off (0 for staff); `sender` is 0 for hidden players. SHOUT adds the sender position (dropped).
    Message { chat_type: u8, race: u8, sender: u32, name: String, text: String },
    /// SM_RESURRECT (handler 0x1037a960): `name` casts a resurrection on us (dead); the client
    /// offers it, and accepting is CM_REVIVE `SKILL`. The client keeps the name (26 chars), the
    /// skill and the u32 after it.
    Resurrect { name: String, skill_id: u16 },
    /// System message by id (`SM_SYSTEM_MESSAGE` static factories in the server name them).
    /// `params`: what the client fills into the message's text (names, numbers), in order.
    SystemMessage { chat_type: u8, sender: u32, msg_id: u32, params: Vec<String> },
    /// NPC dialog page to show (0 closes the window, 10 is the NPC's quest/function list).
    DialogWindow { object_id: u32, page: u16, quest_id: u32 },
    /// All quests in progress (sent on entering the world).
    QuestList { quests: Vec<QuestEntry> },
    /// Completed quests `(id, completion count)`; `replace` = the list is complete, else additions.
    /// `(quest, times completed, can be taken again now)`.
    QuestCompletedList { replace: bool, quests: Vec<(u32, u8, bool)> },
    /// SM_QUEST_ACTION: 1 ADD / 2 UPDATE carry the state, 3 ABANDON removes the quest.
    QuestAction { kind: u8, quest: QuestEntry },
    /// SM_QUEST_ACTION type 5: a group (or alliance) member shares a quest
    /// (`Quest_ShowShareInvite`; yes = CM_DIALOG_SELECT(sharer, QUEST_ACCEPT_1, 1, 4, quest)).
    QuestShareOffer { quest_id: u32, sharer: u32, alliance: bool },
    /// Quests that can be started on this map `(id, available now)`; not available = level too low
    /// (grey marker).
    NearbyQuests { quests: Vec<(u32, bool)> },
    /// SM_INVENTORY_INFO (`replace` on the first packet) and SM_INVENTORY_ADD_ITEM.
    InventoryItems { replace: bool, items: Vec<InventoryItem> },
    /// Stack size change of an item; `None` when the packet doesn't carry it (equipment).
    /// `equipped`: the slot mask after an equip/unequip (0 = taken off), when the update says.
    InventoryUpdate { object_id: u32, count: Option<u64>, equipped: Option<u64>, state: Option<ItemState> },
    DeleteItem { object_id: u32 },
    /// The character warehouse: SM_WAREHOUSE_INFO at login and after an expansion (`replace` on the
    /// first packet of a filled one, `expansions`: 8 slots each on top of 24) and
    /// SM_WAREHOUSE_ADD_ITEM. Account and legion warehouses, pet bags and house storage use the same
    /// packets: those come as `Other`.
    WarehouseItems { replace: bool, expansions: Option<u8>, items: Vec<InventoryItem> },
    /// Stack size change in the character warehouse (SM_WAREHOUSE_UPDATE_ITEM).
    WarehouseUpdate { object_id: u32, count: Option<u64> },
    /// Taken out of the character warehouse (SM_DELETE_WAREHOUSE_ITEM).
    WarehouseDelete { object_id: u32 },
    /// Use bar of an object (quest objects, chests): `action` 1 = started (runs `time_ms`), 2 = ended or cancelled.
    UseObject { player: u32, target: u32, time_ms: u32, action: u8 },
    /// A player in sight, or ourselves after a move on the same map (revive at a bind point here,
    /// same-map teleports: `TeleportService.spawnOnSameMap`, which sends no SM_PLAYER_SPAWN).
    /// `details`: `None` when the rest of the packet didn't read as expected.
    PlayerInfo { object_id: u32, position: Position, details: Option<PlayerDetails> },
    /// Teleport with an animation; answered with CM_TELEPORT_ANIMATION_DONE when it has played.
    TeleportLoc { animation: u8, map_id: u32, position: Position },
    /// A teleporter's destination map opened (`teleport_id`: the teleporter template).
    TeleportMap { npc: u32, teleport_id: u16 },
    /// Answer to CM_WINDSTREAM.
    Windstream { state: u32, success: bool },
    /// Gatherable (ore, plant) or static object in sight.
    /// `static_id`: its id in the map's data (doors are opened by it); `state`: 9 an open door,
    /// 10 a closed one, 1 anything else.
    GatherableInfo { object_id: u32, static_id: u32, template_id: u32, state: u16, position: Position },
    /// Gathering progress: action 0 start, 1-3 progress, 5 cancelled, 6 success, 7 failure, 8 taken by someone else.
    GatherUpdate { action: u8, item_id: u32 },
    /// Crafting progress (SM_CRAFT_UPDATE): action 0 start (and 3: a critical, starting over for
    /// the better product), 1-2 progress, 4 cancelled or refused, 5 success, 6 failure.
    CraftUpdate { skill: u16, action: u8, item_id: u32 },
    /// SM_RECIPE_LIST: every recipe we know (the answer to CM_RECIPE_LIST).
    RecipeList { recipes: Vec<u32> },
    /// SM_LEARN_RECIPE / SM_RECIPE_DELETE.
    LearnRecipe { recipe: u32 },
    RecipeDelete { recipe: u32 },
    /// An item use cast (`cast_ms` 0 = done).
    ItemUsageAnimation { player: u32, item_id: u32, cast_ms: u32 },
    Broker(BrokerPacket),
    Other { index: u16 },
}

/// SM_PLAY_MOVIE fields, echoed back in CM_PLAY_MOVIE_END.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayMovie {
    pub is_movie: u8,
    pub object_id: u32,
    pub quest_id: u32,
    pub movie_id: u32,
    pub unk: u8,
    pub no_skip: u8,
}

/// SM_GATHERABLE_INFO `state` of doors.
pub mod door_state {
    pub const OPEN: u16 = 9;
    pub const CLOSED: u16 = 10;
}

/// `EmotionType` ids the bot cares about.
pub mod creature_state {
    /// Flying (also on a flight transport); not while gliding.
    pub const FLYING: u16 = 1 << 1;
    /// Sitting; with `FLYING` and 1 (active): dead.
    pub const RESTING: u16 = 1 << 2;
}

pub mod emotion {
    /// Sat down / stood up (echo of our CM_EMOTION; STAND also when an effect makes us stand).
    pub const SIT: u8 = 2;
    pub const STAND: u8 = 3;
    /// A door opened or closed (`StaticDoor.setOpen`): the sender is the door's static id.
    pub const OPEN_DOOR: u8 = 31;
    pub const CLOSE_DOOR: u8 = 32;
    /// Quest/teleporter flight along a path (value: flight path id); the client flies it and
    /// answers CM_EMOTION LAND_FLYTELEPORT (7) at the end.
    pub const START_FLYTELEPORT: u8 = 6;
    /// End of a flight transport/windstream (echo of our CM_EMOTION 7).
    pub const LAND_FLYTELEPORT: u8 = 7;
    /// Took off (answer to CM_EMOTION FLY; no answer when the server refuses).
    pub const FLY: u8 = 13;
    /// Landed: CM_EMOTION LAND, or the server ended the flight (flight time used up, left the fly zone).
    pub const LAND: u8 = 14;
    pub const DIE: u8 = 18;
    /// Revived (any way: bind point, skill, item); a revive at a bind point teleports after it.
    pub const RESURRECT: u8 = 19;
    /// Weapon drawn / sheathed, running or standing (echoes of our CM_EMOTION).
    pub const ATTACKMODE_IN_MOVE: u8 = 24;
    pub const NEUTRALMODE_IN_MOVE: u8 = 25;
    pub const ATTACKMODE_IN_STANDING: u8 = 38;
    pub const NEUTRALMODE_IN_STANDING: u8 = 39;
    /// Our movement speed changed (buff, slow, soul sickness): the speed field has the new one.
    pub const CHANGE_SPEED: u8 = 35;
    /// A glide ended, or was refused (`FlyController.switchToGliding`).
    pub const STOP_GLIDE: u8 = 47;
    pub const START_LOOT: u8 = 40;
    pub const END_LOOT: u8 = 41;
}

/// SM_ATTACK counter flag: how the target fended off the first hit (`SM_ATTACK.writeImpl`).
pub mod counter_flag {
    pub const BLOCK: u16 = 32;
    pub const PARRY: u16 = 64;
    pub const DODGE: u16 = 128;
    pub const RESIST: u16 = 256;
}

/// `SM_LOOT_STATUS.Status`.
pub mod loot_status {
    pub const ENABLE: u8 = 0;
    pub const DISABLE: u8 = 1;
    pub const OPEN_DROP_LIST: u8 = 2;
    pub const CLOSE_DROP_LIST: u8 = 3;
}

impl ServerPacket {
    pub fn decode(index: u16, payload: &[u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        Ok(match index {
            sm::KEY => ServerPacket::Key { value: r.u32()? },
            sm::VERSION_CHECK => ServerPacket::VersionCheck(version_check(&mut r)?),
            sm::L2AUTH_LOGIN_CHECK => ServerPacket::L2AuthLoginCheck { result: r.u32()? },
            sm::ACCOUNT_PROPERTIES => ServerPacket::AccountProperties,
            sm::CHARACTER_LIST => {
                let play_ok2 = r.u32()?;
                let count = r.u8()?;
                let mut characters = Vec::with_capacity(count as usize);
                for _ in 0..count {
                    characters.push(character_info(&mut r)?);
                }
                ServerPacket::CharacterList { play_ok2, characters }
            }
            sm::CREATE_CHARACTER => {
                let code = r.u32()?;
                let character = if code == 0 { Some(character_info(&mut r)?) } else { None };
                ServerPacket::CreateCharacter { code, character }
            }
            sm::ENTER_WORLD_CHECK => ServerPacket::EnterWorldCheck { msg: r.u8()? },
            sm::PLAYER_SPAWN => {
                let client_world_id = r.u32()?;
                let world_id = r.u32()?;
                r.skip(4 + 1)?;
                let (x, y, z) = (r.f32()?, r.f32()?, r.f32()?);
                let heading = r.u8()?;
                ServerPacket::PlayerSpawn { client_world_id, world_id, position: Position { x, y, z, heading } }
            }
            sm::PONG => ServerPacket::Pong { echo: r.u16()? & 0x100 != 0 },
            sm::TIME_CHECK => ServerPacket::TimeCheck { server_uptime: r.u32()?, echo: r.u32()? },
            sm::QUIT_RESPONSE => ServerPacket::QuitResponse { result: r.u8()?, value: r.u32()? },
            sm::NPC_INFO => {
                let (x, y, z) = (r.f32()?, r.f32()?, r.f32()?);
                let object_id = r.u32()?;
                let template_id = r.u32()?;
                r.skip(4)?;
                let creature_type = r.u8()?;
                let state = r.u16()?;
                let heading = r.u8()?;
                r.skip(4 + 4 + 2 + 1 + 4)?; // l10n, title, unk
                let creator = r.u32()?;
                r.str_z()?; // master name
                let hp_percent = r.u8()?;
                let max_hp = r.u32()?;
                let level = r.u8()?;
                // no override gear (summons never have any): bound radius, speed, attack speed
                let (mut speed, mut attack_speed) = (0.0, 0);
                if r.u32().ok() == Some(0) && r.skip(8).is_ok() {
                    speed = r.f32().unwrap_or(0.0);
                    attack_speed = r.u16().unwrap_or(0);
                }
                ServerPacket::NpcInfo(NpcInfo {
                    object_id,
                    template_id,
                    creature_type,
                    state,
                    position: Position { x, y, z, heading },
                    hp_percent,
                    max_hp,
                    level,
                    player: false,
                    creator,
                    speed,
                    attack_speed,
                })
            }
            sm::DELETE => ServerPacket::Delete { object_id: r.u32()?, animation: r.u8()? },
            sm::MOVE => {
                let object_id = r.u32()?;
                let (x, y, z) = (r.f32()?, r.f32()?, r.f32()?);
                let heading = r.u8()?;
                let move_type = r.u8()?;
                // POSITION | MANUAL: a target point follows; with ABSOLUTE it is the destination
                // (NPCs: `NpcMoveController.getTargetX2`), else a player's direction vector
                let destination = if move_type & 0xE0 == 0xE0 { Some(Position { x: r.f32()?, y: r.f32()?, z: r.f32()?, heading }) } else { None };
                // (only read to know the platforms: a short packet has none)
                let platform = (move_type & mask::VEHICLE != 0).then(|| platform(&mut r, move_type).ok()).flatten();
                ServerPacket::Move { object_id, position: Position { x, y, z, heading }, move_type, destination, platform }
            }
            sm::STATS_INFO => {
                let object_id = r.u32()?;
                r.skip(4 + 12 * 2)?;
                let level = r.u16()?;
                r.skip(3 * 2 + 3 * 8 + 4)?;
                let (max_hp, hp, max_mp, mp) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
                r.skip(2 + 2 + 4 + 4 + 1 + 1 + 2 + 2 + 2 + 4 + 2 + 2 + 4 + 2 + 2)?;
                let attack_range = r.f32()?;
                let attack_speed = r.u16()?;
                // 11 × u16, f32, 10 × u16, 4 × u32, then the class id (`SM_STATS_INFO.writeImpl`)
                let class_id = r.skip(11 * 2 + 4 + 10 * 2 + 4 * 4).and_then(|_| r.u32()).ok().filter(|c| *c <= 16);
                ServerPacket::StatsInfo(StatsInfo { object_id, level, max_hp, hp, max_mp, mp, attack_range, attack_speed, class_id })
            }
            sm::FLY_TIME => ServerPacket::FlyTime { current: r.u32()?, max: r.u32()? },
            sm::SUMMON_PANEL => {
                let object_id = r.u32()?;
                let level = r.u16()?;
                r.skip(8)?;
                ServerPacket::SummonPanel { object_id, level, hp: r.u32()?, max_hp: r.u32()? }
            }
            sm::SUMMON_UPDATE => {
                let level = r.u8()?;
                r.skip(2 + 8)?; // visible mode, 2 × u32 0
                ServerPacket::SummonUpdate { level, hp: r.u32()?, max_hp: r.u32()? }
            }
            sm::SUMMON_OWNER_REMOVE => ServerPacket::SummonRemoved { object_id: r.u32()? },
            sm::SUMMON_USESKILL => ServerPacket::SummonUseSkill { summon: r.u32()?, skill: r.u16()?, level: r.u8()?, target: r.u32()? },
            sm::SKILL_ACTIVATION => {
                let (skill, stigma) = (r.u16()?, r.u32()?);
                // (a stigma's skill taken away comes as "on")
                ServerPacket::Toggled { skill, on: r.u8()? != 0 && stigma == 0 }
            }
            sm::MANTRA_EFFECT => {
                r.skip(4)?;
                ServerPacket::MantraEffect { effector: r.u32()?, aura: r.u16()? }
            }
            sm::ABNORMAL_STATE => {
                // u64 abnormal mask, 4 bytes the client skips, u8 slot mask, i16 count, entries
                let abnormals = r.u64()?;
                r.skip(4)?;
                let slots = r.u8()?;
                let n = r.i16()?.max(0) as usize;
                let mut effects = Vec::with_capacity(n);
                for _ in 0..n {
                    effects.push(AbnormalEffect { effector: r.u32()?, skill: r.u16()?, level: r.u8()?, slot: r.u8()?, remaining_ms: r.u32()? });
                }
                ServerPacket::AbnormalState { abnormals, slots, effects }
            }
            sm::ABNORMAL_EFFECT => {
                let object_id = r.u32()?;
                let player = r.u8()? == 2; // (1: anything else)
                r.skip(4)?;
                let abnormals = r.u32()?;
                r.skip(4)?;
                let slots = r.u8()?;
                let n = r.i16()?.max(0) as usize;
                let mut effects = Vec::with_capacity(n.min(64));
                for _ in 0..n {
                    let effector = if player { r.u32()? } else { 0 };
                    effects.push(AbnormalEffect { effector, skill: r.u16()?, level: r.u8()?, slot: r.u8()?, remaining_ms: r.u32()? });
                }
                ServerPacket::CreatureState { object_id, abnormals, slots, effects }
            }
            sm::FORCED_MOVE => {
                let (caster, target) = (r.u32()?, r.u32()?);
                r.skip(1)?; // 16
                ServerPacket::ForcedMove { caster, target, position: Position { x: r.f32()?, y: r.f32()?, z: r.f32()?, heading: 0 } }
            }
            sm::SIEGE_LOCATION_INFO => {
                let update = r.u8()? == 1;
                let n = r.u16()?;
                let mut locs = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let id = r.u32()?;
                    let legion_id = r.u32()?;
                    // emblem id, type, 0, colour a r g b
                    r.skip(1 + 1 + 2 + 4)?;
                    let race = r.u8()?;
                    let vulnerable = r.u8()? != 0;
                    let can_teleport = r.u8()? == 1;
                    let next_state = r.u8()?;
                    // 0, 0, timer, server id, 0, occupied count
                    r.skip(2 + 2 + 4 + 4 + 4 + 4)?;
                    locs.push(SiegeLoc { id, legion_id, race, vulnerable, can_teleport, next_state });
                }
                ServerPacket::SiegeLocations { update, locs }
            }
            sm::SIEGE_LOCATION_STATE => ServerPacket::SiegeState { id: r.u32()?, vulnerable: r.u8()? == 1 },
            sm::KISK_UPDATE => ServerPacket::KiskUpdate(KiskUpdate {
                object_id: r.u32()?,
                creator: r.u32()?,
                use_mask: r.u32()?,
                members: r.u32()?,
                max_members: r.u32()?,
                revives: r.i32()?.max(0) as u32,
                max_revives: r.u32()?,
                seconds: r.i32()?.max(0) as u32,
            }),
            // SM_FORTRESS_STATUS.writeImpl: u8 1, seconds, influence (3 x f32), per map u32 + 3 x f32
            sm::FORTRESS_STATUS => {
                r.skip(1)?;
                let seconds = r.i32()?.max(0) as u32;
                r.skip(3 * 4)?;
                let maps = r.u16()?;
                r.skip(maps as usize * 16)?;
                let n = r.u16()?;
                let next_states = (0..n).map(|_| Ok((r.u32()?, r.u8()?))).collect::<Result<Vec<_>>>()?;
                ServerPacket::FortressStatus { seconds, next_states }
            }
            sm::BIND_POINT_INFO => {
                let kind = r.u8()?;
                r.skip(1)?;
                let map_id = r.u32()?;
                let (x, y, z) = (r.f32()?, r.f32()?, r.f32()?);
                ServerPacket::BindPoint { kind, map_id, position: Position { x, y, z, heading: 0 }, kisk: r.u32().unwrap_or(0) }
            }
            sm::QUESTION_WINDOW => {
                let code = r.u32()?;
                let params = (0..3).map(|_| r.str_z()).collect::<Result<Vec<_>>>()?;
                r.skip(4 + 1)?;
                ServerPacket::QuestionWindow { code, params, sender_id: r.u32()? }
            }
            sm::GROUP_INFO => ServerPacket::GroupInfo { group_id: r.u32()?, leader_id: r.u32()?, alliance: false },
            // SM_ALLIANCE_INFO.writeImpl: u16 group size, alliance id, leader id, map, vice captains, …
            sm::ALLIANCE_INFO => {
                r.skip(2)?;
                ServerPacket::GroupInfo { group_id: r.u32()?, leader_id: r.u32()?, alliance: true }
            }
            // (SM_ALLIANCE_MEMBER_INFO: the same fields up to the name; its events have the
            // same ids, with the name on 5, 7 and 13 too)
            sm::GROUP_MEMBER_INFO | sm::ALLIANCE_MEMBER_INFO => {
                let (group_id, object_id) = (r.u32()?, r.u32()?);
                let (max_hp, hp, max_mp, mp) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
                r.skip(4 + 4 + 4)?; // max fp, fp, unk
                let map_id = r.u32()?;
                let copy = r.u32()?;
                let (x, y, z) = (r.f32()?, r.f32()?, r.f32()?);
                let class_id = r.u8()?;
                r.skip(1)?; // gender
                let level = r.u8()?;
                let event = r.u8()?;
                r.skip(1)?;
                let flying = r.u8()? != 0;
                r.skip(1)?; // mentor
                let name = if matches!(event, 5 | 7 | 13) { Some(r.str_z()?) } else { None };
                ServerPacket::GroupMemberInfo(GroupMember {
                    group_id,
                    object_id,
                    max_hp,
                    hp,
                    max_mp,
                    mp,
                    map_id,
                    copy,
                    position: Position { x, y, z, heading: 0 },
                    class_id,
                    level,
                    event,
                    flying,
                    name,
                })
            }
            sm::LEAVE_GROUP_MEMBER => ServerPacket::LeftGroup,
            sm::FIND_GROUP => match r.u8()? {
                0 => {
                    let n = r.u16()?;
                    r.skip(2 + 4)?;
                    let mut list = Vec::with_capacity(n as usize);
                    for _ in 0..n {
                        let id = r.u32()?;
                        r.skip(3)?; // server id, 0, 0
                        let solo = r.u8()? == 16;
                        r.skip(1)?; // group type
                        let (message, name) = (r.str_z()?, r.str_z()?);
                        let (size, min_level, max_level) = (r.u8()?, r.u8()?, r.u8()?);
                        r.skip(4)?;
                        list.push(Recruitment { id, solo, message, name, size, min_level, max_level });
                    }
                    ServerPacket::Recruitments(list)
                }
                4 => {
                    let n = r.u16()?;
                    r.skip(2 + 4)?;
                    let mut list = Vec::with_capacity(n as usize);
                    for _ in 0..n {
                        let player = r.u32()?;
                        r.skip(1)?; // group type
                        let (message, name) = (r.str_z()?, r.str_z()?);
                        let (class_id, level) = (r.u8()?, r.u8()?);
                        r.skip(4)?;
                        list.push(Application { player, message, name, class_id, level });
                    }
                    ServerPacket::Applications(list)
                }
                _ => ServerPacket::Other { index: sm::FIND_GROUP },
            },
            sm::STATUPDATE_HP => ServerPacket::StatUpdateHp { hp: r.u32()?, max_hp: r.u32()? },
            sm::ATTACK_STATUS => {
                ServerPacket::AttackStatus { object_id: r.u32()?, value: r.i32()?, kind: r.u8()?, percent: r.u8()? }
            }
            sm::ATTACK => {
                let attacker = r.u32()?;
                r.skip(1 + 2 + 1 + 1)?;
                let target = r.u32()?;
                let (target_hp_percent, attacker_hp_percent) = (r.u8()?, r.u8()?);
                // the counter flag (a critical-proc id in its place otherwise; 0 when short)
                let counter = r.u16().unwrap_or(0);
                ServerPacket::Attack { attacker, target, target_hp_percent, attacker_hp_percent, counter }
            }
            sm::ATTACK_RESPONSE => ServerPacket::AttackResponse { message: r.u8()?, count: r.u8()? },
            sm::LOOKATOBJECT => ServerPacket::LookAt { object_id: r.u32()?, target: r.u32()?, heading: r.u8()? },
            sm::TARGET_SELECTED => ServerPacket::TargetSelected {
                object_id: r.u32()?,
                level: r.u16()?,
                max_hp: r.u32()?,
                hp: r.u32()?,
            },
            sm::DIE => ServerPacket::Die { revive_by_skill: r.u8()? != 0, revive_by_item: r.u8()? != 0, kisk_seconds: r.u32().unwrap_or(0) },
            sm::EMOTION => {
                let sender = r.u32()?;
                let emotion = r.u8()?;
                let state = r.u16()?;
                let speed = r.f32()?;
                let target = if matches!(emotion, emotion::DIE | emotion::START_LOOT | emotion::END_LOOT | emotion::START_FLYTELEPORT) && r.remaining() >= 4 {
                    Some(r.u32()?)
                } else {
                    None
                };
                ServerPacket::Emotion { sender, emotion, state, speed, target }
            }
            sm::LOOT_STATUS => ServerPacket::LootStatus { object_id: r.u32()?, status: r.u8()? },
            sm::LOOT_ITEMLIST => {
                let corpse = r.u32()?;
                let n = r.u8()?;
                let mut items = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let index = r.u8()?;
                    let item_id = r.u32()?;
                    let count = r.u32()?;
                    r.skip(3)?;
                    let needs_confirmation = r.u8()? != 0;
                    items.push(LootItem { index, item_id, count, needs_confirmation });
                }
                ServerPacket::LootItemList { corpse, items }
            }
            sm::GROUP_LOOT => {
                let group = r.u32()?;
                let index = r.u32()?;
                let count = r.u32()?;
                let item_id = r.u32()?;
                r.skip(3)?;
                ServerPacket::GroupLoot(GroupLoot { group, index, count, item_id, corpse: r.u32()?, mode: r.u8()?, player: r.u32()?, value: r.u32()? })
            }
            sm::INSTANCE_INFO => {
                let update = r.u8()?;
                r.skip(5)?; // u32 cooldown id when only one instance is listed, u8 0
                let n = r.u16()?;
                let mut players = Vec::with_capacity(n.min(8) as usize);
                for _ in 0..n {
                    let object_id = r.u32()?;
                    let count = r.u16()?;
                    let mut entries = Vec::with_capacity(count.min(256) as usize);
                    for _ in 0..count {
                        let cooltime_id = r.u32()?;
                        r.skip(4)?;
                        let seconds_left = r.i32()?;
                        let max = r.u32()?;
                        // the server writes the entries used as an offset from the maximum: -used
                        let used = r.i32()?.unsigned_abs();
                        r.skip(1)?; // 0 hides the instance in the client's list (other race)
                        entries.push(InstanceEntry { cooltime_id, seconds_left, max, used });
                    }
                    players.push(InstanceEntries { object_id, name: r.str_z()?, entries });
                }
                ServerPacket::InstanceInfo { update, players }
            }
            sm::PLAY_MOVIE => ServerPacket::PlayMovie(PlayMovie {
                is_movie: r.u8()?,
                object_id: r.u32()?,
                quest_id: r.u32()?,
                movie_id: r.u32()?,
                unk: r.u8()?,
                no_skip: r.u8()?,
            }),
            sm::STATUPDATE_MP => ServerPacket::StatUpdateMp { mp: r.u32()?, max_mp: r.u32()? },
            sm::STATUPDATE_DP => ServerPacket::StatUpdateDp { dp: r.u16()? },
            sm::STATUPDATE_EXP => ServerPacket::StatUpdateExp { shown: r.u64()?, recoverable: r.u64()?, need: r.u64()? },
            sm::SKILL_LIST => {
                let n = r.u16()?;
                r.skip(1)?;
                let mut skills = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let id = r.u16()?;
                    let level = r.u16()?;
                    r.skip(1 + 1 + 4 + 1)?;
                    skills.push((id, level));
                }
                ServerPacket::SkillList { skills }
            }
            sm::CASTSPELL => {
                let effector = r.u32()?;
                let skill_id = r.u16()?;
                let level = r.u8()?;
                let target = cast_target(&mut r)?;
                ServerPacket::CastSpell { effector, skill_id, level, target, cast_ms: r.u16()? }
            }
            sm::CASTSPELL_RESULT => {
                let effector = r.u32()?;
                let target = cast_target(&mut r)?;
                let skill_id = r.u16()?;
                let level = r.u8()?;
                let cooldown = r.u32()?;
                let hit_time = r.u16()?;
                r.skip(1)?;
                let chain_success = r.u8()? & 32 != 0;
                // (an odd end costs only the places: the cast's result must get through)
                let (mut dash, mut moved) = (None, Vec::new());
                let _ = cast_moves(&mut r, &mut dash, &mut moved);
                ServerPacket::CastSpellResult { effector, target, skill_id, level, cooldown, hit_time, chain_success, dash, moved }
            }
            sm::SKILL_CANCEL => ServerPacket::SkillCancel { effector: r.u32()?, skill_id: r.u16()? },
            sm::RIDE_ROBOT => ServerPacket::RideRobot { object_id: r.u32()?, robot_id: r.u32()? },
            sm::PRICES => ServerPacket::Prices { prices: r.u8()?, modifier: r.u8()?, taxes: r.u8()? },
            sm::SKILL_REMOVE => ServerPacket::SkillRemove { skill_id: r.u16()?, level: r.u8()? },
            sm::FIRST_SHOW_DECOMPOSABLE => {
                let object_id = r.u64()? as u32;
                let n = r.u8()?;
                let mut items = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let index = r.u8()?;
                    let item = r.u32()?;
                    let count = r.u32()?;
                    r.skip(4)?; // random bonus, enchant level, appraisal state, constant 1
                    items.push((index, item, count));
                }
                ServerPacket::ShowDecomposable { object_id, items }
            }
            sm::SECONDARY_SHOW_DECOMPOSABLE => ServerPacket::SelectDecomposableResult { object_id: r.u64()? as u32, granted: r.u8()? == 0 },
            sm::SKILL_COOLDOWN => {
                let n = r.u16()?;
                r.skip(1)?;
                let mut cooldowns = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let id = r.u16()?;
                    let remaining = r.u32()?;
                    r.skip(4)?;
                    cooldowns.push((id, remaining));
                }
                ServerPacket::SkillCooldown { cooldowns }
            }
            sm::MESSAGE => ServerPacket::Message {
                chat_type: r.u8()?,
                race: r.u8()?,
                sender: r.u32()?,
                name: r.str_z()?,
                text: r.str_z()?,
            },
            sm::RESURRECT => {
                let name = r.str_z()?;
                ServerPacket::Resurrect { name, skill_id: r.u16()? }
            }
            sm::SYSTEM_MESSAGE => {
                let chat_type = r.u8()?;
                r.skip(1)?;
                let (sender, msg_id) = (r.u32()?, r.u32()?);
                let n = r.u8().unwrap_or(0);
                let params = (0..n).map_while(|_| r.str_z().ok()).collect();
                ServerPacket::SystemMessage { chat_type, sender, msg_id, params }
            }
            sm::DIALOG_WINDOW => ServerPacket::DialogWindow { object_id: r.u32()?, page: r.u16()?, quest_id: r.u32()? },
            sm::QUEST_LIST => {
                r.skip(2)?;
                let n = r.i16()?.unsigned_abs();
                let mut quests = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let quest_id = r.u32()?;
                    let status = r.u8()?;
                    let vars = r.u32()?;
                    r.skip(1)?; // completion count
                    quests.push(QuestEntry { quest_id, status, vars });
                }
                ServerPacket::QuestList { quests }
            }
            sm::QUEST_COMPLETED_LIST => {
                r.skip(1)?;
                let replace = r.u8()? == 0;
                let n = r.i16()?.unsigned_abs();
                let mut quests = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let id = r.u32()?;
                    let count = r.u8()?;
                    // (1: not repeatable now)
                    quests.push((id, count, r.u8()? == 0));
                }
                ServerPacket::QuestCompletedList { replace, quests }
            }
            sm::QUEST_ACTION => {
                let kind = r.u8()?;
                let quest_id = r.u32()?;
                if kind == 5 {
                    let sharer = r.u32()?;
                    return Ok(ServerPacket::QuestShareOffer { quest_id, sharer, alliance: r.u32()? != 0 });
                }
                let quest = match kind {
                    1 | 2 => {
                        let status = r.u8()?;
                        r.skip(1)?;
                        QuestEntry { quest_id, status, vars: r.u32()? }
                    }
                    _ => QuestEntry { quest_id, status: quest_status::NONE, vars: 0 },
                };
                ServerPacket::QuestAction { kind, quest }
            }
            sm::NEARBY_QUESTS => {
                r.skip(1)?;
                let n = r.i16()?.unsigned_abs();
                let mut quests = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let raw = r.u32()?;
                    quests.push((raw & !(1 << 17), raw & (1 << 17) == 0));
                }
                ServerPacket::NearbyQuests { quests }
            }
            sm::INVENTORY_INFO | sm::INVENTORY_ADD_ITEM => {
                let replace = if index == sm::INVENTORY_INFO {
                    let first = r.u8()? == 1;
                    r.skip(3)?;
                    first
                } else {
                    r.skip(2)?;
                    false
                };
                let n = r.u16()?;
                let mut items = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let object_id = r.u32()?;
                    let item_id = r.u32()?;
                    r.str_z()?;
                    let b = item_blob(&mut r)?;
                    r.skip(2 + 1)?; // slot, cloth flag
                    items.push(InventoryItem { object_id, item_id, count: b.count.unwrap_or(1), equipped: b.equipped.unwrap_or(0), state: b.state });
                }
                ServerPacket::InventoryItems { replace, items }
            }
            sm::INVENTORY_UPDATE_ITEM => {
                let object_id = r.u32()?;
                r.str_z()?;
                let b = item_blob(&mut r)?;
                ServerPacket::InventoryUpdate { object_id, count: b.count, equipped: b.equipped, state: b.state }
            }
            sm::DELETE_ITEM => ServerPacket::DeleteItem { object_id: r.u32()? },
            sm::WAREHOUSE_INFO | sm::WAREHOUSE_ADD_ITEM => {
                if r.u8()? != CHARACTER_WAREHOUSE {
                    return Ok(ServerPacket::Other { index });
                }
                let (replace, expansions) = if index == sm::WAREHOUSE_INFO {
                    let first = r.u8()? == 1;
                    let expansions = r.u8()?;
                    r.skip(2)?;
                    (first, Some(expansions))
                } else {
                    r.skip(2)?; // `ItemAddType`
                    (false, None)
                };
                let n = r.u16()?;
                let mut items = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let object_id = r.u32()?;
                    let item_id = r.u32()?;
                    r.skip(1)?;
                    r.str_z()?;
                    let b = item_blob(&mut r)?;
                    r.skip(2)?; // slot
                    items.push(InventoryItem { object_id, item_id, count: b.count.unwrap_or(1), equipped: 0, state: b.state });
                }
                ServerPacket::WarehouseItems { replace, expansions, items }
            }
            sm::WAREHOUSE_UPDATE_ITEM => {
                let object_id = r.u32()?;
                if r.u8()? != CHARACTER_WAREHOUSE {
                    return Ok(ServerPacket::Other { index });
                }
                r.str_z()?;
                ServerPacket::WarehouseUpdate { object_id, count: item_blob(&mut r)?.count }
            }
            sm::DELETE_WAREHOUSE_ITEM => {
                if r.u8()? != CHARACTER_WAREHOUSE {
                    return Ok(ServerPacket::Other { index });
                }
                ServerPacket::WarehouseDelete { object_id: r.u32()? }
            }
            sm::PLAYER_INFO => {
                let (x, y, z) = (r.f32()?, r.f32()?, r.f32()?);
                let object_id = r.u32()?;
                let mut details = || -> Result<PlayerDetails> {
                    r.skip(4 + 4 + 4 + 1 + 4)?; // template, robot, model, unk, transform type
                    let enemy = r.u8()? == 0;
                    let (race, class_id, _gender, state) = (r.u8()?, r.u8()?, r.u8()?, r.u16()?);
                    r.skip(4 + 4)?;
                    let heading = r.u8()?;
                    let name = r.str_z()?;
                    r.skip(2 + 2 + 2)?; // title, mentor flag, skill being cast
                    r.skip(4 + 6)?; // legion id and emblem
                    r.str_z()?; // legion name
                    let hp_percent = r.u8()?;
                    let _ = heading;
                    let rest = r.rest();
                    let at: Vec<u8> = [x, y, z].into_iter().flat_map(f32::to_le_bytes).collect();
                    let speed = player_info_speed(rest, &at);
                    // (dp H, C and the equipment mask D at least before the tail)
                    let (level, abyss_rank, target) = if rest.len() >= PLAYER_INFO_TAIL + 7 {
                        player_info_tail(&rest[rest.len() - PLAYER_INFO_TAIL..]).unwrap_or_default()
                    } else {
                        Default::default()
                    };
                    Ok(PlayerDetails { enemy, race, class_id, state, name, hp_percent, level, abyss_rank, target, speed })
                };
                let details = details().ok();
                ServerPacket::PlayerInfo { object_id, position: Position { x, y, z, heading: 0 }, details }
            }
            sm::TELEPORT_LOC => {
                let animation = r.u8()?;
                let map_id = r.u32()?;
                r.skip(4)?;
                let (x, y, z) = (r.f32()?, r.f32()?, r.f32()?);
                ServerPacket::TeleportLoc { animation, map_id, position: Position { x, y, z, heading: r.u8()? } }
            }
            sm::TELEPORT_MAP => ServerPacket::TeleportMap { npc: r.u32()?, teleport_id: r.u16()? },
            sm::WINDSTREAM => ServerPacket::Windstream { state: r.u32()?, success: r.u8()? != 0 },
            sm::GATHERABLE_INFO => {
                let (x, y, z) = (r.f32()?, r.f32()?, r.f32()?);
                let object_id = r.u32()?;
                let static_id = r.u32()?;
                let template_id = r.u32()?;
                let state = if r.remaining() >= 2 { r.u16()? } else { 1 };
                ServerPacket::GatherableInfo { object_id, static_id, template_id, state, position: Position { x, y, z, heading: 0 } }
            }
            sm::GATHER_UPDATE => {
                r.skip(2)?;
                ServerPacket::GatherUpdate { action: r.u8()?, item_id: r.u32()? }
            }
            sm::CRAFT_UPDATE => ServerPacket::CraftUpdate { skill: r.u16()?, action: r.u8()?, item_id: r.u32()? },
            sm::RECIPE_LIST => {
                let n = r.u16()?;
                let mut recipes = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    recipes.push(r.u32()?);
                    r.skip(1)?;
                }
                ServerPacket::RecipeList { recipes }
            }
            sm::LEARN_RECIPE => ServerPacket::LearnRecipe { recipe: r.u32()? },
            sm::RECIPE_DELETE => ServerPacket::RecipeDelete { recipe: r.u32()? },
            sm::ITEM_USAGE_ANIMATION => {
                let player = r.u32()?;
                r.skip(4 + 4)?;
                ServerPacket::ItemUsageAnimation { player, item_id: r.u32()?, cast_ms: r.u32()? }
            }
            sm::USE_OBJECT => ServerPacket::UseObject { player: r.u32()?, target: r.u32()?, time_ms: r.u32()?, action: r.u8()? },
            sm::BROKER_SERVICE => ServerPacket::Broker(broker_service(&mut r)?),
            index => ServerPacket::Other { index },
        })
    }
}

/// A listing seen in a broker search.
#[derive(Debug, Clone, PartialEq)]
pub struct Listing {
    /// Listing id: the listed item's object id (CM_BUY_BROKER_ITEM takes it).
    pub id: u32,
    pub item_id: u32,
    /// Price of the whole listing.
    pub total_price: u64,
    pub avg_price: u64,
    pub count: u64,
    pub seller: String,
    pub split: bool,
}

/// One of our listings.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnListing {
    pub id: u32,
    pub item_id: u32,
    pub total_price: u64,
    pub count: u64,
    /// Whole days until it expires (listings last 8).
    pub days_left: u8,
}

/// A sold or expired listing waiting to be settled.
#[derive(Debug, Clone, PartialEq)]
pub struct SettledListing {
    pub item_id: u32,
    /// Kinah it brought; 0 when it expired unsold (the item comes back).
    pub earned: u64,
    pub count: u64,
}

/// SM_BROKER_SERVICE, by its type byte (`SM_BROKER_SERVICE.writeImpl`).
#[derive(Debug, Clone, PartialEq)]
pub enum BrokerPacket {
    /// 0: a page of search results (36 at most, pages of 9).
    Searched { total: u32, page: u16, items: Vec<Listing> },
    /// 1: our listings.
    Registered(Vec<OwnListing>),
    /// 3: answer to CM_REGISTER_BROKER_ITEM; `message` 0 = listed (`BrokerMessages` otherwise).
    RegisterResult { message: u8, listing: Option<OwnListing> },
    /// 4: a listing taken back.
    Cancelled { id: u32 },
    /// 5, the icon: sold or expired listings are waiting, worth `kinah`.
    SettledIcon { kinah: u64 },
    /// 5 otherwise: the settle list (after CM_BROKER_SETTLE_ACCOUNT: what is left).
    Settled { kinah: u64, items: Vec<SettledListing> },
    /// 6: nothing left to settle.
    RemoveSettledIcon,
    /// 7: lowest and highest price of an item on the broker (0 when none is listed).
    SellWindow { object_id: u32, low: u64, high: u64 },
    Unknown(u8),
}

/// `EnchantInfoBlobEntry.SIZE`.
const ENCHANT_INFO_SIZE: usize = 138;

fn broker_service(r: &mut Reader) -> Result<BrokerPacket> {
    // item tail after the creator: u16 0, u8 0, POLISH_INFO (4), WRAP_INFO (1), u8 split
    fn tail(r: &mut Reader) -> Result<bool> {
        r.skip(2 + 1 + 4 + 1)?;
        Ok(r.u8()? != 0)
    }
    fn own(r: &mut Reader) -> Result<OwnListing> {
        let (id, item_id, total_price, count) = (r.u32()?, r.u32()?, r.u64()?, r.u64()?);
        r.skip(8)?;
        let days_left = r.u8()?;
        r.skip(ENCHANT_INFO_SIZE)?;
        r.str_z()?; // creator
        tail(r)?;
        Ok(OwnListing { id, item_id, total_price, count, days_left })
    }
    Ok(match r.u8()? {
        0 => {
            let total = r.u32()?;
            r.skip(1)?;
            let page = r.u16()?;
            let n = r.u16()?;
            let mut items = Vec::with_capacity(n as usize);
            for _ in 0..n {
                let (id, item_id, total_price, avg_price, count) = (r.u32()?, r.u32()?, r.u64()?, r.u64()?, r.u64()?);
                r.skip(ENCHANT_INFO_SIZE)?;
                let seller = r.str_z()?;
                r.str_z()?; // creator
                let split = tail(r)?;
                items.push(Listing { id, item_id, total_price, avg_price, count, seller, split });
            }
            BrokerPacket::Searched { total, page, items }
        }
        1 => {
            r.skip(4)?;
            let n = r.u16()?;
            BrokerPacket::Registered((0..n).map(|_| own(r)).collect::<Result<_>>()?)
        }
        3 => {
            let message = r.u8()?;
            let listing = if message == 0 {
                r.skip(1)?; // position in the list
                Some(own(r)?)
            } else {
                None
            };
            BrokerPacket::RegisterResult { message, listing }
        }
        4 => {
            r.skip(1)?;
            BrokerPacket::Cancelled { id: r.u32()? }
        }
        // the icon (u64 kinah, u32 0, u16 0, u16 1, u8 0) is as long as an empty settle list
        // (u64 kinah, u32 0, u16 page, u8 0, u16 0): its u16 1 tells them apart
        5 if r.remaining() == 17 && r.peek(14) == Some(1) => BrokerPacket::SettledIcon { kinah: r.u64()? },
        5 => {
            let kinah = r.u64()?;
            r.skip(4 + 2 + 1)?; // total count, page, clear flag
            let n = r.u16()?;
            let mut items = Vec::with_capacity(n as usize);
            for _ in 0..n {
                let (item_id, earned, count) = (r.u32()?, r.u64()?, r.u64()?);
                r.skip(8 + 4 + ENCHANT_INFO_SIZE)?;
                r.str_z()?; // creator
                items.push(SettledListing { item_id, earned, count });
            }
            BrokerPacket::Settled { kinah, items }
        }
        6 => BrokerPacket::RemoveSettledIcon,
        7 => {
            r.skip(1)?;
            let object_id = r.u32()?;
            r.skip(4 + 4 + 1)?;
            BrokerPacket::SellWindow { object_id, low: r.u64()?, high: r.u64()? }
        }
        t => BrokerPacket::Unknown(t),
    })
}

/// Bind and identify state of an equipment item (its ENCHANT_INFO blob entry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemState {
    pub soul_bound: bool,
    /// False until identified: the server writes -1 optional sockets for those
    /// (`EnchantInfoBlobEntry.writeInfo`), and refuses to equip them.
    pub identified: bool,
}

/// What an `ItemInfoBlob` tells about an item.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ItemBlob {
    count: Option<u64>,
    equipped: Option<u64>,
    state: Option<ItemState>,
}

/// Reads an `ItemInfoBlob` (u16 size, then `{u8 type, body}` entries; `ItemInfoBlob.getFullBlob`):
/// - the stack size from GENERAL_INFO (type 0: u16 mask, u64 count, …), the last entry; it is
///   the only one for items that can't be equipped (quest items, consumables, materials);
/// - the slot mask from EQUIPPED_SLOT (type 6: u64), which equipment starts with, after a
///   COMPOSITE_ITEM entry (type 14) for two-handed weapons. An equip/unequip update
///   (SM_INVENTORY_UPDATE_ITEM EQUIP_UNEQUIP) carries only that entry;
/// - soul-bound and identified from ENCHANT_INFO (type 11: u8 soul bound, u8 enchant level,
///   u32 skin, i8 optional sockets, …), which follows the slot-type entry.
///
/// Entries are walked by their fixed sizes (`*BlobEntry.getSize`) up to GENERAL_INFO; an unknown
/// type ends the walk with what was read so far.
fn item_blob(r: &mut Reader) -> Result<ItemBlob> {
    let size = r.u16()? as usize;
    let blob = r.bytes(size)?;
    let u64_at = |at: usize| blob.get(at..at + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
    let mut out = ItemBlob::default();
    let mut at = 0;
    while let Some(&kind) = blob.get(at) {
        let body = at + 1;
        let len = match kind {
            0x00 => {
                out.count = u64_at(body + 2);
                break;
            }
            0x06 => {
                out.equipped = u64_at(body);
                8
            }
            0x0B => {
                if let (Some(&bound), Some(&sockets)) = (blob.get(body), blob.get(body + 6)) {
                    out.state = Some(ItemState { soul_bound: bound != 0, identified: sockets != 0xFF });
                }
                138
            }
            0x01 | 0x04 | 0x0D => 16, // weapon, accessory, wing
            0x02 | 0x03 => 20,        // armour, shield
            0x05 => 8,                // arrow
            0x08 | 0x0F | 0x11 => 4,  // stigma shard, conditioning, polish
            0x0A => 7,                // stat bonus
            0x0E => 30,               // composite item
            0x10 => 3,                // premium option
            0x12 => 1,                // wrap
            0x13 => 32,               // plume
            _ => break,
        };
        at = body + len;
    }
    Ok(out)
}

/// Target block of SM_CASTSPELL / SM_CASTSPELL_RESULT: u8 type, then an object id (0/3/4) or a
/// point (1: 3 floats, 2: 11 floats).
/// The rest of SM_CASTSPELL_RESULT after the chain byte (`writeImpl`): where the caster and the targets
/// are now.
fn cast_moves(r: &mut Reader, dash: &mut Option<Position>, moved: &mut Vec<(u32, Position)>) -> Result<()> {
    // 2: from an item, 4: a penalty skill
    if r.u8()? == 2 {
        r.skip(4 + 4 + 1)?;
    } else if matches!(r.u8()?, 1 | 2 | 3 | 4 | 6) {
        let heading = r.u8()?;
        *dash = Some(Position { x: r.f32()?, y: r.f32()?, z: r.f32()?, heading });
    }
    for _ in 0..r.u16()? {
        let id = r.u32()?;
        // result, the target's and the caster's HP percent
        r.skip(3)?;
        let status = r.u8()?;
        let landed = r.u8()?;
        r.skip(2 + 1)?;
        // stumble, knock back, open and close aerial; or a pull or push by the low bits
        if matches!(status, 1 | 2 | 4 | 8) || (status != 16 && matches!(landed & 0x0F, 2 | 6 | 12)) {
            let at = Position { x: r.f32()?, y: r.f32()?, z: r.f32()?, heading: 0 };
            // (zeros when several sub-effects overwrote it)
            if (at.x, at.y) != (0.0, 0.0) {
                moved.push((id, at));
            }
        } else if status == 16 {
            r.skip(1)?;
        }
        for _ in 0..r.u8()? {
            r.skip(1 + 4 + 1)?;
            match r.u8()? {
                0 | 2 => {}
                8 | 10 => r.skip(3 * 4)?,
                _ => r.skip(7 * 4)?,
            }
        }
    }
    Ok(())
}

fn cast_target(r: &mut Reader) -> Result<Option<u32>> {
    Ok(match r.u8()? {
        0 | 3 | 4 => Some(r.u32()?),
        1 => {
            r.skip(12)?;
            None
        }
        2 => {
            r.skip(44)?;
            None
        }
        _ => None,
    })
}

fn version_check(r: &mut Reader) -> Result<VersionCheck> {
    let mut v = VersionCheck { answer: r.u8()?, ..Default::default() };
    if v.answer != 0 {
        return Ok(v);
    }
    v.server_id = r.u8()?;
    r.skip(16 + 4 + 3 + 1 + 4)?; // build dates, start time, 3 bytes, server flag, gen time
    v.skill_packet_delay_ms = r.u16()?;
    r.skip(4)?; // pet, mail, whisper, mail levels
    v.channel_chat_level = r.u8()?;
    r.skip(3 + 2 + 1 + 4 + 1)?; // trial chat levels, matching cool time, reentry time, scene, fatigue
    let standard = r.u32()? as i32; // both written negated
    r.skip(1 + 4 + 1 + 4 + 4 + 2 + 2 + 1 + 1)?;
    let daylight = r.u32()? as i32;
    v.utc_offset_secs = standard.saturating_add(daylight).saturating_neg();
    r.skip(1 + 1 + 4 + 8 + 4 + 11 * 4 + 1 + 4)?;
    let count = r.i16()?;
    for _ in 0..count.max(0) {
        r.skip(1)?;
        let ip = r.array()?;
        let port = r.u16()?;
        v.chat_servers.push((ip, port));
    }
    Ok(v)
}

/// One entry of `AbstractPlayerInfoPacket.writePlayerInfo`.
fn character_info(r: &mut Reader) -> Result<CharacterInfo> {
    let object_id = r.u32()?;
    let name = r.str_fixed(26)?;
    let gender = r.u32()?;
    let race = Race::from_id(r.u32()?);
    let class_id = r.u32()?;
    r.skip(5 * 4 + 52 + 4)?; // appearance colors, sliders, height
    let template_id = r.u32()?;
    let map_id = r.u32()?;
    let (x, y, z) = (r.f32()?, r.f32()?, r.f32()?);
    let heading = r.u32()? as u8;
    let level = r.u16()?;
    r.skip(2 + 4)?; // unk, title
    let legion_id = r.u32()?;
    r.skip(82 + 2 + 4)?; // legion name, legion flag, last online
    r.skip(16 * 13 + 6 * 4 + 68)?; // visible items, unknown
    let deletion_time = r.u32()?;
    r.skip(2 + 2 + 4 * 4 + 8 + 5 * 4 + 4 + 4)?; // display, mails, broker kinah, punish dates
    r.str_z()?; // ban reason
    Ok(CharacterInfo {
        object_id,
        name,
        gender,
        race,
        class_id,
        template_id,
        map_id,
        position: Position { x, y, z, heading },
        level,
        legion_id,
        deletion_time,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Writer;

    /// The daily sell limit's message carries what is left; one without parameters still decodes.
    #[test]
    fn system_message_params() {
        let mut w = Writer::new();
        w.u8(25).u8(0).u32(0).u32(1400938).u8(1).str_z("5300").u8(0);
        let p = ServerPacket::decode(sm::SYSTEM_MESSAGE, &w.into_inner()).unwrap();
        assert!(matches!(&p, ServerPacket::SystemMessage { msg_id: 1400938, params, .. } if *params == ["5300"]), "{p:?}");
        let mut w = Writer::new();
        w.u8(25).u8(0).u32(0).u32(1400133);
        let p = ServerPacket::decode(sm::SYSTEM_MESSAGE, &w.into_inner()).unwrap();
        assert!(matches!(&p, ServerPacket::SystemMessage { msg_id: 1400133, params, .. } if params.is_empty()), "{p:?}");
    }

    #[test]
    fn summon_packets() {
        // SM_NPC_INFO of our spirit (`SM_NPC_INFO(Summon, Player)`): the creator is its master
        let mut w = Writer::new();
        w.f32(1.0).f32(2.0).f32(3.0).u32(0x5000).u32(833287).u32(833287).u8(38).u16(0).u8(10);
        w.u32(0).u32(0).u16(0).u8(0).u32(0).u32(0x77).str_z("Bottj").u8(100).u32(1200).u8(16);
        w.u32(0).f32(0.5).f32(1.7).f32(6.0).u16(1500).u16(1500);
        let p = ServerPacket::decode(sm::NPC_INFO, &w.into_inner()).unwrap();
        let ServerPacket::NpcInfo(n) = p else { panic!("{p:?}") };
        assert_eq!((n.object_id, n.creator, n.level, n.speed, n.attack_speed), (0x5000, 0x77, 16, 6.0, 1500));
        // SM_SUMMON_PANEL: D obj, H level, D 0, D 0, D hp, D max hp, D patk, D pdef, D mdef, H 0, D life time
        let mut w = Writer::new();
        w.u32(0x5000).u16(16).u32(0).u32(0).u32(900).u32(1200).u32(50).u32(60).u32(70).u16(0).u32(0);
        let p = ServerPacket::decode(sm::SUMMON_PANEL, &w.into_inner()).unwrap();
        assert!(matches!(p, ServerPacket::SummonPanel { object_id: 0x5000, level: 16, hp: 900, max_hp: 1200 }), "{p:?}");
        // SM_SUMMON_UPDATE: C level, H visible mode, D 0, D 0, D hp, D max hp, …
        let mut w = Writer::new();
        w.u8(16).u16(0).u32(0).u32(0).u32(400).u32(1200).u32(50);
        let p = ServerPacket::decode(sm::SUMMON_UPDATE, &w.into_inner()).unwrap();
        assert!(matches!(p, ServerPacket::SummonUpdate { level: 16, hp: 400, max_hp: 1200 }), "{p:?}");
        let mut w = Writer::new();
        w.u32(0x5000).u16(18001).u8(2).u32(77);
        let p = ServerPacket::decode(sm::SUMMON_USESKILL, &w.into_inner()).unwrap();
        assert!(matches!(p, ServerPacket::SummonUseSkill { summon: 0x5000, skill: 18001, level: 2, target: 77 }), "{p:?}");
        let mut w = Writer::new();
        w.u32(0x5000);
        assert!(matches!(ServerPacket::decode(sm::SUMMON_OWNER_REMOVE, &w.into_inner()).unwrap(), ServerPacket::SummonRemoved { object_id: 0x5000 }));
    }

    /// Our own speed at login: 7.08 m/s in front of the second position; none behind a store's message.
    #[test]
    fn speed_in_player_info() {
        let at: Vec<u8> = [10.0f32, 20.0, 30.0].into_iter().flat_map(f32::to_le_bytes).collect();
        let packet = |store: &str| {
            let mut w = crate::codec::Writer::new();
            w.zeros(40);
            w.f32(1.0).f32(7.08).u16(1500).u16(1200).u8(0).str_z(store).zeros(12);
            let mut b = w.into_inner();
            b.extend_from_slice(&at);
            b.extend_from_slice(&[0; 40]);
            b
        };
        assert_eq!(player_info_speed(&packet(""), &at), Some(7.08));
        assert_eq!(player_info_speed(&packet("cheap potions"), &at), None);
        assert_eq!(player_info_speed(&at, &at), None);
    }

    #[test]
    fn toggles_and_mantras() {
        // SM_SKILL_ACTIVATION.writeImpl: H skill, D unk, C active
        let toggled = |unk, active| {
            let mut w = Writer::new();
            w.u16(1809).u32(unk).u8(active);
            match ServerPacket::decode(sm::SKILL_ACTIVATION, &w.into_inner()).unwrap() {
                ServerPacket::Toggled { skill: 1809, on } => on,
                p => panic!("{p:?}"),
            }
        };
        assert_eq!([toggled(0, 1), toggled(0, 0), toggled(1, 1)], [true, false, false]);
        // SM_MANTRA_EFFECT.writeImpl: D 0, D effector, H effect
        let mut w = Writer::new();
        w.u32(0).u32(77).u16(8998);
        let p = ServerPacket::decode(sm::MANTRA_EFFECT, &w.into_inner()).unwrap();
        assert!(matches!(p, ServerPacket::MantraEffect { effector: 77, aura: 8998 }), "{p:?}");
    }

    #[test]
    fn abnormal_state() {
        // SM_ABNORMAL_STATE.writeImpl: D abnormals, D 0, D 0, C slot, H n, n × {D effector, H skill, C level, C slot, D ms}
        let mut w = Writer::new();
        w.u32(0x4000).u32(0).u32(0).u8(127).u16(2);
        w.u32(100).u16(1500).u8(3).u8(0).u32(1_800_000);
        w.u32(200).u16(8100).u8(1).u8(1).u32(5_000);
        let p = ServerPacket::decode(sm::ABNORMAL_STATE, &w.into_inner()).unwrap();
        let ServerPacket::AbnormalState { abnormals, slots, effects } = p else { panic!("{p:?}") };
        assert_eq!((abnormals, slots), (0x4000, 127));
        assert_eq!(effects, vec![
            AbnormalEffect { effector: 100, skill: 1500, level: 3, slot: effect_slot::BUFF, remaining_ms: 1_800_000 },
            AbnormalEffect { effector: 200, skill: 8100, level: 1, slot: effect_slot::DEBUFF, remaining_ms: 5_000 },
        ]);
    }

    #[test]
    fn creature_state() {
        // SM_ABNORMAL_EFFECT.writeImpl: D object, C type, D 0, D abnormals, D 0, C slots, H n, n × {H skill, C level, C slot, D ms}
        let mut w = Writer::new();
        w.u32(77).u8(1).u32(0).u32(0x1000).u32(0).u8(127).u16(1);
        w.u16(1500).u8(3).u8(1).u32(2_000);
        let p = ServerPacket::decode(sm::ABNORMAL_EFFECT, &w.into_inner()).unwrap();
        let ServerPacket::CreatureState { object_id: 77, abnormals: 0x1000, slots: 127, effects } = p else { panic!("{p:?}") };
        assert_eq!(effects, vec![AbnormalEffect { effector: 0, skill: 1500, level: 3, slot: effect_slot::DEBUFF, remaining_ms: 2_000 }]);
        // a player (type 2): D effector in front of each; -1 = no end
        let mut w = Writer::new();
        w.u32(78).u8(2).u32(0).u32(0).u32(0).u8(1).u16(2);
        w.u32(100).u16(1756).u8(1).u8(0).u32(1_800_000);
        w.u32(78).u16(1300).u8(5).u8(0).u32(u32::MAX);
        let p = ServerPacket::decode(sm::ABNORMAL_EFFECT, &w.into_inner()).unwrap();
        let ServerPacket::CreatureState { object_id: 78, abnormals: 0, slots: 1, effects } = p else { panic!("{p:?}") };
        assert_eq!(effects.iter().map(|e| (e.effector, e.skill, e.level, e.remaining_ms)).collect::<Vec<_>>(), [(100, 1756, 1, 1_800_000), (78, 1300, 5, u32::MAX)]);
        // its last effect ended
        let mut w = Writer::new();
        w.u32(78).u8(2).u32(0).u32(0).u32(0).u8(127).u16(0);
        let p = ServerPacket::decode(sm::ABNORMAL_EFFECT, &w.into_inner()).unwrap();
        assert!(matches!(&p, ServerPacket::CreatureState { slots: 127, effects, .. } if effects.is_empty()), "{p:?}");
    }

    #[test]
    fn forced_move() {
        // SM_FORCED_MOVE.writeImpl: D caster, D target, C 16, F x, F y, F z
        let mut w = Writer::new();
        w.u32(70).u32(77).u8(16).f32(1.0).f32(2.0).f32(3.0);
        let p = ServerPacket::decode(sm::FORCED_MOVE, &w.into_inner()).unwrap();
        let at = Position { x: 1.0, y: 2.0, z: 3.0, heading: 0 };
        assert!(matches!(p, ServerPacket::ForcedMove { caster: 70, target: 77, position } if position == at), "{p:?}");
    }

    #[test]
    fn prices() {
        let p = ServerPacket::decode(sm::PRICES, &[125, 100, 112]).unwrap();
        assert!(matches!(p, ServerPacket::Prices { prices: 125, modifier: 100, taxes: 112 }));
    }

    #[test]
    fn ride_robot() {
        // SM_RIDE_ROBOT.writeImpl: writeD(objectId), writeD(robotId)
        let mut w = Writer::new();
        w.u32(108235).u32(3);
        let p = ServerPacket::decode(sm::RIDE_ROBOT, &w.into_inner()).unwrap();
        assert!(matches!(p, ServerPacket::RideRobot { object_id: 108235, robot_id: 3 }));
    }

    #[test]
    fn chat_message() {
        let mut w = Writer::new();
        w.u8(0).u8(1).u32(42).str_z("Bob").str_z("lol");
        let p = ServerPacket::decode(sm::MESSAGE, &w.into_inner()).unwrap();
        assert!(matches!(p, ServerPacket::Message { chat_type: 0, race: 1, sender: 42, ref name, ref text } if name == "Bob" && text == "lol"));
        // SHOUT carries the sender position after the text
        let mut w = Writer::new();
        w.u8(3).u8(2).u32(7).str_z("Al").str_z("wts").f32(1.0).f32(2.0).f32(3.0);
        let p = ServerPacket::decode(sm::MESSAGE, &w.into_inner()).unwrap();
        assert!(matches!(p, ServerPacket::Message { chat_type: 3, race: 2, sender: 7, ref text, .. } if text == "wts"));
    }

    #[test]
    fn player_info_of_an_enemy_and_of_a_friend() {
        // SM_PLAYER_INFO.writeImpl: up to the HP percentage, then (`tail`) dp, equipment, looks,
        // move vectors, the flight path when riding one, note, and the fixed tail
        let packet = |enemy: bool, state: u16, legion: Option<&str>, tail: Option<(u16, bool)>| {
            let mut w = Writer::new();
            w.f32(10.0).f32(20.0).f32(30.0).u32(0x1234).u32(0xA1).u32(0).u32(0xA1).u8(0).u32(0);
            w.u8(if enemy { 0 } else { 0x26 }).u8(1).u8(9).u8(1).u16(state).u32(0).u32(0).u8(44);
            w.str_z("Gank").u16(0).u16(0).u16(0);
            match legion {
                Some(name) => w.u32(77).zeros(6).str_z(name),
                None => w.zeros(12),
            };
            w.u8(80);
            match tail {
                None => w.u16(0).u8(0).zeros(40),
                Some((level, flight)) => {
                    w.u16(0).u8(0).u32(0b11).zeros(16).zeros(16); // dp, unk, two items
                    w.zeros(16 + 6 + 1 + 2 + 6 + 24 + 4 + 5 + 1 + 1 + 4 * 4 + 4 + 1); // looks .. port animation
                    w.str_z("store");
                    w.zeros(12 + 12 + 1);
                    if flight {
                        w.u32(73001).u32(40);
                    }
                    w.u8(0).str_z("a note");
                    w.u16(level).u16(0).u16(0).u16(5).u16(0).u32(0x4321).u8(0).u32(0).u8(0).u32(0).u32(1).u32(1).u8(3).u8(0).u8(0).u8(0)
                }
            };
            w.into_inner()
        };
        let p = ServerPacket::decode(sm::PLAYER_INFO, &packet(true, 1, None, None)).unwrap();
        let ServerPacket::PlayerInfo { object_id: 0x1234, position, details: Some(d) } = p else { panic!("{p:?}") };
        assert_eq!((position.x, position.y, position.z), (10.0, 20.0, 30.0));
        // (40 bytes of anything after the HP: no tail that checks out)
        assert_eq!(d, PlayerDetails { enemy: true, race: 1, class_id: 9, state: 1, name: "Gank".into(), hp_percent: 80, level: 0, abyss_rank: 0, target: 0, speed: None });
        assert!(!d.dead());
        // in a legion (its name comes before the HP), not an enemy, dead
        let p = ServerPacket::decode(sm::PLAYER_INFO, &packet(false, 7, Some("Legion"), None)).unwrap();
        let ServerPacket::PlayerInfo { details: Some(d), .. } = p else { panic!("{p:?}") };
        assert!(!d.enemy && d.dead() && d.hp_percent == 80);
        // the whole packet: level, rank and target from the tail, flight path or not
        for (legion, flight) in [(None, false), (Some("Legion"), true)] {
            let p = ServerPacket::decode(sm::PLAYER_INFO, &packet(true, 1, legion, Some((42, flight)))).unwrap();
            let ServerPacket::PlayerInfo { details: Some(d), .. } = p else { panic!("{p:?}") };
            assert_eq!((d.level, d.abyss_rank, d.target), (42, 5, 0x4321), "legion {legion:?} flight {flight}");
        }
        // a level no player has: the tail isn't trusted
        let p = ServerPacket::decode(sm::PLAYER_INFO, &packet(true, 1, None, Some((300, false)))).unwrap();
        let ServerPacket::PlayerInfo { details: Some(d), .. } = p else { panic!("{p:?}") };
        assert_eq!((d.level, d.target), (0, 0));
        // cut short: the position and id still come through
        let p = ServerPacket::decode(sm::PLAYER_INFO, &packet(true, 1, None, None)[..20]).unwrap();
        assert!(matches!(p, ServerPacket::PlayerInfo { object_id: 0x1234, details: None, .. }));
        let npc = |player, creature_type| NpcInfo { object_id: 1, template_id: 0, creature_type, state: 0, position: Position::default(), hp_percent: 100, max_hp: 0, level: 0, player, creator: 0, speed: 0.0, attack_speed: 0 };
        assert!(npc(false, 0).is_attackable() && !npc(false, 0).is_enemy_player());
        assert!(!npc(true, 0).is_attackable() && npc(true, 0).is_enemy_player());
        assert!(!npc(true, 0x26).is_enemy_player());
    }

    #[test]
    fn group_loot_roll() {
        // SM_GROUP_LOOT.writeImpl: group, index, count, item, 3 bytes, corpse, mode, player, value
        let mut w = Writer::new();
        w.u32(77).u32(3).u32(1).u32(100000094).zeros(3).u32(0x4000_0001).u8(2).u32(0).u32(1);
        let p = ServerPacket::decode(sm::GROUP_LOOT, &w.into_inner()).unwrap();
        let ServerPacket::GroupLoot(g) = p else { panic!("{p:?}") };
        assert_eq!(g, GroupLoot { group: 77, index: 3, count: 1, item_id: 100000094, corpse: 0x4000_0001, mode: 2, player: 0, value: 1 });
    }

    #[test]
    fn instance_info_entries() {
        // SM_INSTANCE_INFO.writeImpl: one player, two instances (one with 2 of 5 entries used
        // and 3600 s to the reset, one untouched)
        let mut w = Writer::new();
        w.u8(2).u32(0).u8(0).u16(1);
        w.u32(42).u16(2);
        w.u32(1).u32(0).i32(3600).u32(5).i32(-2).u8(1);
        w.u32(3).u32(0).i32(0).u32(0).i32(0).u8(1);
        w.str_z("Botty");
        let p = ServerPacket::decode(sm::INSTANCE_INFO, &w.into_inner()).unwrap();
        let ServerPacket::InstanceInfo { update: 2, players } = p else { panic!("{p:?}") };
        assert_eq!(players.len(), 1);
        assert_eq!((players[0].object_id, players[0].name.as_str()), (42, "Botty"));
        assert_eq!(
            players[0].entries,
            [InstanceEntry { cooltime_id: 1, seconds_left: 3600, max: 5, used: 2 }, InstanceEntry { cooltime_id: 3, seconds_left: 0, max: 0, used: 0 }]
        );
    }

    #[test]
    fn resurrect_offer() {
        let mut w = Writer::new();
        w.str_z("Healy").u16(1606).u32(0);
        let p = ServerPacket::decode(sm::RESURRECT, &w.into_inner()).unwrap();
        assert!(matches!(p, ServerPacket::Resurrect { ref name, skill_id: 1606 } if name == "Healy"));
    }

    #[test]
    fn decomposable_choices() {
        let mut w = Writer::new();
        w.u64(0x1234).u8(2);
        for (i, item) in [(0u8, 140001304u32), (1, 140001305)] {
            w.u8(i).u32(item).u32(1).u8(0).u8(0).u8(0).u8(1);
        }
        let p = ServerPacket::decode(sm::FIRST_SHOW_DECOMPOSABLE, &w.into_inner()).unwrap();
        assert!(matches!(p, ServerPacket::ShowDecomposable { object_id: 0x1234, ref items } if items == &[(0, 140001304, 1), (1, 140001305, 1)]));
        let mut w = Writer::new();
        w.u64(0x1234).u8(0);
        let p = ServerPacket::decode(sm::SECONDARY_SHOW_DECOMPOSABLE, &w.into_inner()).unwrap();
        assert!(matches!(p, ServerPacket::SelectDecomposableResult { object_id: 0x1234, granted: true }));
    }

    #[test]
    fn equipped_slots_from_blobs() {
        // SM_INVENTORY_INFO: a worn torso (EQUIPPED_SLOT first) and a two-handed weapon (COMPOSITE_ITEM first)
        let mut w = Writer::new();
        w.u8(1).u8(0).u8(0).u8(0).u16(2);
        w.u32(20).u32(110500003).str_z("hauberk");
        let mut b = Writer::new();
        b.u8(6).u64(8).u8(0).u16(0).u64(1);
        let b = b.into_inner();
        w.u16(b.len() as u16).bytes(&b).u16(8).u8(0);
        w.u32(21).u32(101500001).str_z("staff");
        let mut b = Writer::new();
        b.u8(14).zeros(30).u8(6).u64(3).u8(0).u16(0).u64(1);
        let b = b.into_inner();
        w.u16(b.len() as u16).bytes(&b).u16(3).u8(0);
        let ServerPacket::InventoryItems { items, .. } = ServerPacket::decode(sm::INVENTORY_INFO, &w.into_inner()).unwrap() else { panic!() };
        assert_eq!((items[0].equipped, items[1].equipped), (8, 3));
        // SM_INVENTORY_UPDATE_ITEM after an equip: only EQUIPPED_SLOT
        let mut w = Writer::new();
        w.u32(20).str_z("hauberk").u16(9).u8(6).u64(0);
        let ServerPacket::InventoryUpdate { object_id, count, equipped, state } =
            ServerPacket::decode(sm::INVENTORY_UPDATE_ITEM, &w.into_inner()).unwrap()
        else {
            panic!()
        };
        assert_eq!((object_id, count, equipped, state), (20, None, Some(0), None));
    }

    /// A full equipment blob: EQUIPPED_SLOT, armour slots, ENCHANT_INFO, PREMIUM_OPTION, two stat
    /// bonuses, GENERAL_INFO.
    fn armour_blob(soul_bound: bool, sockets: i8) -> Vec<u8> {
        let mut b = Writer::new();
        b.u8(6).u64(0).u8(2).zeros(20);
        b.u8(11).u8(soul_bound as u8).u8(0).u32(110300578).u8(sockets as u8).u8(0).zeros(138 - 8);
        b.u8(0x10).zeros(3).u8(0x0A).zeros(7).u8(0x0A).zeros(7);
        b.u8(0).u16(0).u64(1).str_z("").u8(0).u32(0).u32(0).u32(0).u16(0).u32(0).u16(18);
        b.into_inner()
    }

    fn broker(body: Writer) -> BrokerPacket {
        let ServerPacket::Broker(b) = ServerPacket::decode(sm::BROKER_SERVICE, &body.into_inner()).unwrap() else { panic!() };
        b
    }

    /// `writeRegisteredItemInfo`.
    fn own_listing(w: &mut Writer, id: u32, item_id: u32, total: u64, count: u64, days: u8) {
        w.u32(id).u32(item_id).u64(total).u64(count).u64(count).u8(days).zeros(138).str_z("");
        w.u16(0).u8(0).zeros(4).u8(0).u8(1);
    }

    #[test]
    fn broker_service_packets() {
        // search results (`writeItemInfo`)
        let mut w = Writer::new();
        w.u8(0).u32(1).u8(0).u16(0).u16(1);
        w.u32(500).u32(110100636).u64(3000).u64(2500).u64(1).zeros(138).str_z("Seller").str_z("");
        w.u16(0).u8(0).zeros(4).u8(0).u8(0);
        let want = Listing { id: 500, item_id: 110100636, total_price: 3000, avg_price: 2500, count: 1, seller: "Seller".into(), split: false };
        assert_eq!(broker(w), BrokerPacket::Searched { total: 1, page: 0, items: vec![want] });
        // our listings
        let mut w = Writer::new();
        w.u8(1).u32(0).u16(2);
        own_listing(&mut w, 600, 1, 100, 1, 7);
        own_listing(&mut w, 601, 2, 50, 5, 3);
        let BrokerPacket::Registered(l) = broker(w) else { panic!() };
        assert_eq!((l.len(), l[1].id, l[1].count, l[1].days_left), (2, 601, 5, 3));
        // listed
        let mut w = Writer::new();
        w.u8(3).u8(0).u8(1);
        own_listing(&mut w, 602, 3, 900, 1, 8);
        let BrokerPacket::RegisterResult { message: 0, listing: Some(l) } = broker(w) else { panic!() };
        assert_eq!((l.id, l.total_price), (602, 900));
        // refused (no space): 174 + 2 + 7 filler bytes
        let mut w = Writer::new();
        w.u8(3).u8(1).zeros(174).u16(255).zeros(7);
        assert_eq!(broker(w), BrokerPacket::RegisterResult { message: 1, listing: None });
        let mut w = Writer::new();
        w.u8(4).u8(0).u32(602);
        assert_eq!(broker(w), BrokerPacket::Cancelled { id: 602 });
        // type 5: the icon (17 bytes) and the settle list share the id
        let mut w = Writer::new();
        w.u8(5).u64(1234).u32(0).u16(0).u16(1).u8(0);
        assert_eq!(broker(w), BrokerPacket::SettledIcon { kinah: 1234 });
        let mut w = Writer::new();
        w.u8(5).u64(900).u32(2).u16(0).u8(0).u16(2);
        w.u32(3).u64(900).u64(1).u64(1).u32(0).zeros(138).str_z("");
        w.u32(4).u64(0).u64(2).u64(2).u32(0).zeros(138).str_z("");
        let want = vec![SettledListing { item_id: 3, earned: 900, count: 1 }, SettledListing { item_id: 4, earned: 0, count: 2 }];
        assert_eq!(broker(w), BrokerPacket::Settled { kinah: 900, items: want });
        // an empty settle list has the icon's length (seen live)
        let mut w = Writer::new();
        w.u8(5).u64(0).u32(0).u16(0).u8(0).u16(0);
        assert_eq!(broker(w), BrokerPacket::Settled { kinah: 0, items: vec![] });
        let mut w = Writer::new();
        w.u16(6);
        assert_eq!(broker(w), BrokerPacket::RemoveSettledIcon);
        let mut w = Writer::new();
        w.u8(7).u8(0).u32(77).u32(0).u32(0).u8(3).u64(150).u64(400);
        assert_eq!(broker(w), BrokerPacket::SellWindow { object_id: 77, low: 150, high: 400 });
    }

    /// A player on a lift (`SM_MOVE.writeImpl`): the platform comes last, after a running player's
    /// direction and a glide's bytes.
    #[test]
    fn a_player_on_a_platform() {
        let on = Some(Platform { id: 513, part: 2, at: [1.0, -2.0, 0.5] });
        let read = |kind: u8, before: &dyn Fn(&mut Writer)| {
            let mut w = Writer::new();
            w.u32(9).f32(1.0).f32(2.0).f32(3.0).u8(10).u8(kind);
            before(&mut w);
            w.u32(513).u32(2).f32(1.0).f32(-2.0).f32(0.5);
            let ServerPacket::Move { platform, .. } = ServerPacket::decode(sm::MOVE, &w.into_inner()).unwrap() else { panic!() };
            platform
        };
        assert_eq!(read(mask::VEHICLE, &|_| ()), on);
        assert_eq!(read(mask::VEHICLE | mask::START_DIRECTION, &|w| { w.f32(6.0).f32(0.0).f32(0.0); }), on);
        assert_eq!(read(mask::VEHICLE | mask::START_TO_POINT, &|w| { w.f32(6.0).f32(0.0).f32(0.0); }), on);
        assert_eq!(read(mask::VEHICLE | mask::GLIDE, &|w| { w.u8(0x80).u8(7); }), on);
        assert_eq!(read(mask::STOP, &|_| ()), None);
    }

    /// Where a cast put its caster and its targets, after effects of every shape; a packet that ends
    /// early still brings the result.
    #[test]
    fn places_after_a_cast() {
        let head = |w: &mut Writer| {
            w.u32(9).u8(0).u32(70).u16(3123).u8(1).u32(600).u16(500).u8(0).u8(32);
        };
        let effect = |w: &mut Writer, id: u32, status: u8, landed: u8| {
            w.u32(id).u8(0).u8(90).u8(100).u8(status).u8(landed).u16(0).u8(0);
        };
        let read = |w: Writer| match ServerPacket::decode(sm::CASTSPELL_RESULT, &w.into_inner()).unwrap() {
            ServerPacket::CastSpellResult { skill_id: 3123, cooldown: 600, chain_success: true, dash, moved, .. } => (dash.map(|p| (p.x, p.heading)), moved.iter().map(|(id, p)| (*id, p.x)).collect::<Vec<_>>()),
            p => panic!("{p:?}"),
        };
        // no dash; one hit through a shield, one pulled, one spun, one stumbled
        let mut w = Writer::new();
        head(&mut w);
        w.u8(0).u8(0).u16(4);
        effect(&mut w, 70, 0, 16);
        w.u8(2).u8(0).u32(100).u8(0).u8(0).u8(0).u32(100).u8(0).u8(8).u32(1).u32(2).u32(3);
        effect(&mut w, 71, 0, 16 + 6);
        w.f32(10.0).f32(20.0).f32(30.0).u8(1).u8(0).u32(5).u8(0).u8(1);
        for n in 0..7 {
            w.u32(n);
        }
        effect(&mut w, 72, 16, 16);
        w.u8(40).u8(0);
        effect(&mut w, 73, 1, 16);
        w.f32(11.0).f32(20.0).f32(30.0).u8(0);
        assert_eq!(read(w), (None, vec![(71, 10.0), (73, 11.0)]));
        // a dash of ours, then cut short
        let mut w = Writer::new();
        head(&mut w);
        w.u8(0).u8(3).u8(60).f32(1.0).f32(2.0).f32(3.0).u16(2).u32(70);
        assert_eq!(read(w), (Some((1.0, 60)), vec![]));
        // from an item: no dash byte
        let mut w = Writer::new();
        head(&mut w);
        w.u8(2).u32(1).u32(2).u8(0).u16(0);
        assert_eq!(read(w), (None, vec![]));
    }

    #[test]
    fn npc_move_destination() {
        // NPC_RUN_SLOW (0xE4): absolute target point follows
        let mut w = Writer::new();
        w.u32(9).f32(1.0).f32(2.0).f32(3.0).u8(10).u8(0xE4).f32(4.0).f32(5.0).f32(6.0);
        let ServerPacket::Move { position, destination, .. } = ServerPacket::decode(sm::MOVE, &w.into_inner()).unwrap() else { panic!() };
        assert_eq!((position.x, destination.map(|d| (d.x, d.y, d.z))), (1.0, Some((4.0, 5.0, 6.0))));
        // IMMEDIATE: position only
        let mut w = Writer::new();
        w.u32(9).f32(1.0).f32(2.0).f32(3.0).u8(10).u8(0);
        let ServerPacket::Move { destination, .. } = ServerPacket::decode(sm::MOVE, &w.into_inner()).unwrap() else { panic!() };
        assert_eq!(destination, None);
    }

    #[test]
    fn item_state_from_enchant_info() {
        for (bound, sockets, want) in [
            (false, -1, ItemState { soul_bound: false, identified: false }),
            (false, 0, ItemState { soul_bound: false, identified: true }),
            (true, 2, ItemState { soul_bound: true, identified: true }),
        ] {
            let b = armour_blob(bound, sockets);
            let mut w = Writer::new();
            w.u32(20).str_z("jerkin").u16(b.len() as u16).bytes(&b);
            let ServerPacket::InventoryUpdate { count, equipped, state, .. } = ServerPacket::decode(sm::INVENTORY_UPDATE_ITEM, &w.into_inner()).unwrap()
            else {
                panic!()
            };
            assert_eq!((count, equipped, state), (Some(1), Some(0), Some(want)));
        }
    }

    #[test]
    fn group_packets() {
        // SM_GROUP_MEMBER_INFO, join event: name follows
        let mut w = Writer::new();
        w.u32(77).u32(5001).u32(500).u32(250).u32(300).u32(300).u32(60).u32(60).u32(0).u32(210010000).u32(210010000);
        w.f32(1.0).f32(2.0).f32(3.0).u8(10).u8(0).u8(9).u8(5).u8(1).u8(0).u8(0).str_z("Bota");
        let ServerPacket::GroupMemberInfo(m) = ServerPacket::decode(sm::GROUP_MEMBER_INFO, &w.into_inner()).unwrap() else { panic!() };
        assert_eq!((m.object_id, m.hp, m.max_hp, m.map_id, m.class_id, m.level, m.event), (5001, 250, 500, 210010000, 10, 9, 5));
        assert_eq!((m.position.z, m.name.as_deref()), (3.0, Some("Bota")));
        // SM_ALLIANCE_MEMBER_INFO, enter event: the same, as a group member
        let mut w = Writer::new();
        w.u32(88).u32(5002).u32(500).u32(250).u32(300).u32(300).u32(60).u32(60).u32(0).u32(210010000).u32(210010000);
        w.f32(1.0).f32(2.0).f32(3.0).u8(10).u8(0).u8(9).u8(13).u8(1).u8(1).u8(0).str_z("Botb").u32(0).u32(0).u8(0).u16(0);
        let ServerPacket::GroupMemberInfo(m) = ServerPacket::decode(sm::ALLIANCE_MEMBER_INFO, &w.into_inner()).unwrap() else { panic!() };
        assert_eq!((m.group_id, m.object_id, m.event, m.flying, m.name.as_deref()), (88, 5002, 13, true, Some("Botb")));
        // SM_ALLIANCE_INFO: u16 size, then id and leader
        let mut w = Writer::new();
        w.u16(6).u32(88).u32(5002).u32(210010000);
        assert!(matches!(ServerPacket::decode(sm::ALLIANCE_INFO, &w.into_inner()).unwrap(), ServerPacket::GroupInfo { group_id: 88, leader_id: 5002, alliance: true }));
        // SM_QUESTION_WINDOW group invite
        let mut w = Writer::new();
        w.u32(60000).str_z("Leader").str_z("").str_z("").u32(0).u8(0).u32(0).u32(0);
        let ServerPacket::QuestionWindow { code, params, sender_id } = ServerPacket::decode(sm::QUESTION_WINDOW, &w.into_inner()).unwrap() else {
            panic!()
        };
        assert_eq!((code, params[0].as_str(), sender_id), (60000, "Leader", 0));
        // SM_FIND_GROUP recruitments
        let mut w = Writer::new();
        w.u8(0).u16(1).u16(1).u32(0).u32(5001).u8(1).u8(0).u8(0).u8(16).u8(0).str_z("help").str_z("Bota").u8(1).u8(9).u8(9).u32(0);
        let ServerPacket::Recruitments(r) = ServerPacket::decode(sm::FIND_GROUP, &w.into_inner()).unwrap() else { panic!() };
        assert_eq!(r[0], Recruitment { id: 5001, solo: true, message: "help".into(), name: "Bota".into(), size: 1, min_level: 9, max_level: 9 });
    }

    #[test]
    fn siege_locations_and_state() {
        let mut w = Writer::new();
        w.u8(0).u16(2);
        for (id, race, vulnerable) in [(1131u32, 2u8, 2u8), (1141, 1, 0)] {
            w.u32(id).u32(0).u8(0).u8(0).u16(0).u8(0).u8(0).u8(0).u8(0);
            w.u8(race).u8(vulnerable).u8(0).u8(1).u16(0).u16(0).u32(0).u32(1).u32(0).u32(3);
        }
        let ServerPacket::SiegeLocations { update, locs } = ServerPacket::decode(sm::SIEGE_LOCATION_INFO, &w.into_inner()).unwrap() else { panic!() };
        assert!(!update);
        assert_eq!(locs.len(), 2);
        assert_eq!((locs[0].id, locs[0].race, locs[0].vulnerable, locs[0].next_state), (1131, 2, true, 1));
        assert_eq!((locs[1].id, locs[1].race, locs[1].vulnerable), (1141, 1, false));
        let mut w = Writer::new();
        w.u32(1131).u8(1);
        let p = ServerPacket::decode(sm::SIEGE_LOCATION_STATE, &w.into_inner()).unwrap();
        assert!(matches!(p, ServerPacket::SiegeState { id: 1131, vulnerable: true }), "{p:?}");
    }

    #[test]
    fn kisk_packets() {
        let mut w = Writer::new();
        w.u32(9001).u32(501).u32(4).u32(3).u32(6).u32(17).u32(18).u32(7100);
        let ServerPacket::KiskUpdate(k) = ServerPacket::decode(sm::KISK_UPDATE, &w.into_inner()).unwrap() else { panic!() };
        assert_eq!(k, KiskUpdate { object_id: 9001, creator: 501, use_mask: 4, members: 3, max_members: 6, revives: 17, max_revives: 18, seconds: 7100 });
        let mut w = Writer::new();
        w.u8(0).u8(1).u32(6500).u8(0).u8(0);
        let p = ServerPacket::decode(sm::DIE, &w.into_inner()).unwrap();
        assert!(matches!(p, ServerPacket::Die { revive_by_skill: false, revive_by_item: true, kisk_seconds: 6500 }), "{p:?}");
        let mut w = Writer::new();
        w.u8(4).u8(1).u32(400010000).f32(1.0).f32(2.0).f32(3.0).u32(9001);
        let p = ServerPacket::decode(sm::BIND_POINT_INFO, &w.into_inner()).unwrap();
        assert!(matches!(p, ServerPacket::BindPoint { kind: 4, map_id: 400010000, kisk: 9001, .. }), "{p:?}");
    }

    #[test]
    fn fortress_status() {
        let mut w = Writer::new();
        w.u8(1).u32(3600).f32(0.3).f32(0.3).f32(0.4).u16(2);
        for map in [400010000u32, 210050000] {
            w.u32(map).f32(0.1).f32(0.2).f32(0.7);
        }
        w.u16(2).u32(1131).u8(1).u32(1011).u8(0);
        let ServerPacket::FortressStatus { seconds, next_states } = ServerPacket::decode(sm::FORTRESS_STATUS, &w.into_inner()).unwrap() else { panic!() };
        assert_eq!((seconds, next_states), (3600, vec![(1131, 1), (1011, 0)]));
    }

    #[test]
    fn quest_share_offer() {
        let mut w = Writer::new();
        w.u8(5).u32(2202).u32(108304).u32(0);
        let p = ServerPacket::decode(sm::QUEST_ACTION, &w.into_inner()).unwrap();
        assert!(matches!(p, ServerPacket::QuestShareOffer { quest_id: 2202, sharer: 108304, alliance: false }), "{p:?}");
    }

    #[test]
    fn quest_action_update_vars() {
        let mut w = Writer::new();
        w.u8(2).u32(1001).u8(quest_status::START).u8(0).u32(7 | 3 << 6).u16(0);
        let ServerPacket::QuestAction { kind, quest } = ServerPacket::decode(sm::QUEST_ACTION, &w.into_inner()).unwrap() else {
            panic!()
        };
        assert_eq!((kind, quest.quest_id, quest.status), (2, 1001, quest_status::START));
        assert_eq!((quest.var(0), quest.var(1)), (7, 3));
    }

    #[test]
    fn inventory_counts_from_general_blob() {
        let mut w = Writer::new();
        w.u16(0).u16(2);
        // quest item: blob = GENERAL_INFO only
        w.u32(10).u32(182200001).str_z("item");
        let mut general = Writer::new();
        general.u8(0).u16(0).u64(3).str_z("").u8(0).u32(0).u32(0).u32(0).u16(0).u32(0).u16(18);
        let general = general.into_inner();
        w.u16(general.len() as u16).bytes(&general).u16(0xffff).u8(0);
        // equipment: blob starting with another entry
        w.u32(11).u32(100000001).str_z("sword").u16(3).bytes(&[1, 0, 0]).u16(0).u8(0);
        let ServerPacket::InventoryItems { replace, items } = ServerPacket::decode(sm::INVENTORY_ADD_ITEM, &w.into_inner()).unwrap() else {
            panic!()
        };
        assert!(!replace);
        assert_eq!(items[0], InventoryItem { object_id: 10, item_id: 182200001, count: 3, equipped: 0, state: None });
        assert_eq!(items[1].count, 1);
    }

    /// The bytes of `SM_WAREHOUSE_*.writeImpl` on Beyond Aion.
    #[test]
    fn warehouse_packets() {
        let mut general = Writer::new();
        general.u8(0).u16(0).u64(3).str_z("").u8(0).u32(0).u32(0).u32(0).u16(0).u32(0).u16(18);
        let general = general.into_inner();
        // `writeItemInfo`: D object, D item, C 0, S name, blob, H slot
        let item = |w: &mut Writer, object: u32, item: u32| {
            w.u32(object).u32(item).u8(0).str_z("bundle").u16(general.len() as u16).bytes(&general).u16(0xffff);
        };
        let entry = |object_id, item_id| InventoryItem { object_id, item_id, count: 3, equipped: 0, state: None };
        // SM_WAREHOUSE_INFO: C type, C first, C expansions, C 1, C 0 (H 0 when empty), H n, items
        let mut w = Writer::new();
        w.u8(1).u8(1).u8(2).u8(1).u8(0).u16(2);
        item(&mut w, 10, 188053783);
        item(&mut w, 11, 188053785);
        let ServerPacket::WarehouseItems { replace, expansions, items } = ServerPacket::decode(sm::WAREHOUSE_INFO, &w.into_inner()).unwrap() else { panic!() };
        assert_eq!((replace, expansions), (true, Some(2)));
        assert_eq!(items, vec![entry(10, 188053783), entry(11, 188053785)]);
        // the closing one (all there is for an empty warehouse)
        let mut w = Writer::new();
        w.u8(1).u8(0).u8(0).u16(0).u16(0);
        let p = ServerPacket::decode(sm::WAREHOUSE_INFO, &w.into_inner()).unwrap();
        assert!(matches!(&p, ServerPacket::WarehouseItems { replace: false, expansions: Some(0), items } if items.is_empty()), "{p:?}");
        // the account warehouse isn't ours to use
        let mut w = Writer::new();
        w.u8(2).u8(1).u8(0).u16(0).u16(0);
        assert!(matches!(ServerPacket::decode(sm::WAREHOUSE_INFO, &w.into_inner()).unwrap(), ServerPacket::Other { index: sm::WAREHOUSE_INFO }));
        // SM_WAREHOUSE_ADD_ITEM: C type, H add type, H 1, item
        let mut w = Writer::new();
        w.u8(1).u16(0x13).u16(1);
        item(&mut w, 12, 188053786);
        let p = ServerPacket::decode(sm::WAREHOUSE_ADD_ITEM, &w.into_inner()).unwrap();
        assert!(matches!(&p, ServerPacket::WarehouseItems { replace: false, expansions: None, items } if items[..] == [entry(12, 188053786)]), "{p:?}");
        // SM_WAREHOUSE_UPDATE_ITEM: D object, C type, S name, blob, H update type
        let mut w = Writer::new();
        w.u32(12).u8(1).str_z("bundle").u16(general.len() as u16).bytes(&general).u16(1);
        assert!(matches!(ServerPacket::decode(sm::WAREHOUSE_UPDATE_ITEM, &w.into_inner()).unwrap(), ServerPacket::WarehouseUpdate { object_id: 12, count: Some(3) }));
        // SM_DELETE_WAREHOUSE_ITEM: C type, D object, C delete type
        let mut w = Writer::new();
        w.u8(1).u32(12).u8(0x14);
        assert!(matches!(ServerPacket::decode(sm::DELETE_WAREHOUSE_ITEM, &w.into_inner()).unwrap(), ServerPacket::WarehouseDelete { object_id: 12 }));
    }

    #[test]
    fn craft_and_recipe_packets() {
        // SM_CRAFT_UPDATE: skill, action, item, success, failure, speed, delay, message id, text
        let mut w = Writer::new();
        w.u16(40007).u8(5).u32(152020112).u32(1000).u32(0).u32(0).u32(0).u32(0).u16(0);
        assert!(matches!(ServerPacket::decode(sm::CRAFT_UPDATE, &w.into_inner()).unwrap(), ServerPacket::CraftUpdate { skill: 40007, action: 5, item_id: 152020112 }));
        let mut w = Writer::new();
        w.u16(2).u32(155001262).u8(0).u32(155004001).u8(3);
        assert!(matches!(ServerPacket::decode(sm::RECIPE_LIST, &w.into_inner()).unwrap(), ServerPacket::RecipeList { recipes } if recipes == [155001262, 155004001]));
        let mut w = Writer::new();
        w.u32(155004001).u8(0);
        assert!(matches!(ServerPacket::decode(sm::LEARN_RECIPE, &w.into_inner()).unwrap(), ServerPacket::LearnRecipe { recipe: 155004001 }));
        let mut w = Writer::new();
        w.u32(155004001);
        assert!(matches!(ServerPacket::decode(sm::RECIPE_DELETE, &w.into_inner()).unwrap(), ServerPacket::RecipeDelete { recipe: 155004001 }));
    }

    #[test]
    fn nearby_quests_grey_bit() {
        let mut w = Writer::new();
        w.u8(0).i16(-2).u32(1102).u32(1103 | 1 << 17);
        let ServerPacket::NearbyQuests { quests } = ServerPacket::decode(sm::NEARBY_QUESTS, &w.into_inner()).unwrap() else { panic!() };
        assert_eq!(quests, vec![(1102, true), (1103, false)]);
    }
}
