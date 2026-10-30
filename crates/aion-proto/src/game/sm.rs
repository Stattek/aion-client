//! Server packet decoders. Packets the bot doesn't need stay `Other` (bodies are length-framed,
//! so skipping them is always safe). Decoders read only the leading fields they need.

use super::opcodes::sm;
use super::types::{CharacterInfo, Position, Race};
use crate::codec::{Reader, Result};

#[derive(Debug, Clone, Default)]
pub struct VersionCheck {
    pub answer: u8,
    pub server_id: u8,
    /// Minimum ms between CM_CASTSPELL packets (`DAT_10e9d2ec` in the client).
    pub skill_packet_delay_ms: u16,
    pub channel_chat_level: u8,
    pub chat_servers: Vec<([u8; 4], u16)>,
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
}

impl NpcInfo {
    pub fn is_attackable(&self) -> bool {
        matches!(self.creature_type, 0 | 8)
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
}

/// `QuestStatus` values.
pub mod quest_status {
    pub const NONE: u8 = 0;
    pub const START: u8 = 3;
    pub const REWARD: u8 = 4;
    pub const COMPLETE: u8 = 5;
    pub const LOCKED: u8 = 6;
}

/// An inventory entry: object id, item template id and stack size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InventoryItem {
    pub object_id: u32,
    pub item_id: u32,
    pub count: u64,
    /// Equipment slot mask when equipped (EQUIPPED_SLOT blob entry), 0 otherwise.
    pub equipped: u64,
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
    Move { object_id: u32, position: Position, move_type: u8 },
    StatsInfo(StatsInfo),
    StatUpdateHp { hp: u32, max_hp: u32 },
    AttackStatus { object_id: u32, value: i32, kind: u8, percent: u8 },
    Attack { attacker: u32, target: u32, target_hp_percent: u8, attacker_hp_percent: u8 },
    AttackResponse { message: u8, count: u8 },
    TargetSelected { object_id: u32, level: u16, max_hp: u32, hp: u32 },
    /// Own death: revive options.
    Die { revive_by_skill: bool, revive_by_item: bool },
    /// `target`: the target object for DIE/START_LOOT/END_LOOT, the flight path id for START_FLYTELEPORT.
    /// `speed`: the sender's movement speed after the emotion (the fly speed after FLY).
    Emotion { sender: u32, emotion: u8, speed: f32, target: Option<u32> },
    /// SM_QUESTION_WINDOW: a yes/no question (`code` 60000: group invite, `params[0]` the inviter).
    QuestionWindow { code: u32, params: Vec<String>, sender_id: u32 },
    /// SM_GROUP_INFO: we are in a group (created, joined, leader or rules changed).
    GroupInfo { group_id: u32, leader_id: u32 },
    GroupMemberInfo(GroupMember),
    /// SM_LEAVE_GROUP_MEMBER: we left the group (or it was disbanded).
    LeftGroup,
    Recruitments(Vec<Recruitment>),
    Applications(Vec<Application>),
    /// SM_BIND_POINT_INFO: where we revive (`kind` 0 obelisk, 4 kisk).
    BindPoint { kind: u8, map_id: u32, position: Position },
    /// SM_FLY_TIME: own flight time (FP) in seconds of flight.
    FlyTime { current: u32, max: u32 },
    LootStatus { object_id: u32, status: u8 },
    LootItemList { corpse: u32, items: Vec<LootItem> },
    /// Cutscene start. The server ignores CM_MOVE until the client answers CM_PLAY_MOVIE_END.
    PlayMovie(PlayMovie),
    StatUpdateMp { mp: u32, max_mp: u32 },
    /// Learned skills `(id, level)`; `append` is false for the full list sent on entering the world.
    SkillList { skills: Vec<(u16, u16)> },
    /// A cast with a cast time started (sent to everyone around the caster).
    CastSpell { effector: u32, skill_id: u16, level: u8, target: Option<u32>, cast_ms: u16 },
    /// A skill went off. `cooldown` is in 100 ms units; `chain_success` enables chain follow-ups.
    CastSpellResult { effector: u32, target: Option<u32>, skill_id: u16, level: u8, cooldown: u32, hit_time: u16, chain_success: bool },
    SkillCancel { effector: u32, skill_id: u16 },
    /// `(skill id, remaining seconds)`.
    SkillCooldown { cooldowns: Vec<(u16, u32)> },
    /// System message by id (`SM_SYSTEM_MESSAGE` static factories in the server name them).
    SystemMessage { chat_type: u8, sender: u32, msg_id: u32 },
    /// NPC dialog page to show (0 closes the window, 10 is the NPC's quest/function list).
    DialogWindow { object_id: u32, page: u16, quest_id: u32 },
    /// All quests in progress (sent on entering the world).
    QuestList { quests: Vec<QuestEntry> },
    /// Completed quests `(id, completion count)`; `replace` = the list is complete, else additions.
    QuestCompletedList { replace: bool, quests: Vec<(u32, u8)> },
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
    InventoryUpdate { object_id: u32, count: Option<u64>, equipped: Option<u64> },
    DeleteItem { object_id: u32 },
    /// Use bar of an object (quest objects, chests): `action` 1 = started (runs `time_ms`), 2 = ended or cancelled.
    UseObject { player: u32, target: u32, time_ms: u32, action: u8 },
    /// A player in sight, or ourselves after a move on the same map (revive at a bind point here,
    /// same-map teleports: `TeleportService.spawnOnSameMap`, which sends no SM_PLAYER_SPAWN).
    PlayerInfo { object_id: u32, position: Position },
    /// Teleport with an animation; answered with CM_TELEPORT_ANIMATION_DONE when it has played.
    TeleportLoc { animation: u8, map_id: u32, position: Position },
    /// A teleporter's destination map opened (`teleport_id`: the teleporter template).
    TeleportMap { npc: u32, teleport_id: u16 },
    /// Answer to CM_WINDSTREAM.
    Windstream { state: u32, success: bool },
    /// Gatherable (ore, plant) or static object in sight.
    GatherableInfo { object_id: u32, template_id: u32, position: Position },
    /// Gathering progress: action 0 start, 1-3 progress, 5 cancelled, 6 success, 7 failure, 8 taken by someone else.
    GatherUpdate { action: u8, item_id: u32 },
    /// An item use cast (`cast_ms` 0 = done).
    ItemUsageAnimation { player: u32, item_id: u32, cast_ms: u32 },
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

/// `EmotionType` ids the bot cares about.
pub mod emotion {
    /// Quest/teleporter flight along a path (value: flight path id); the client flies it and
    /// answers CM_EMOTION LAND_FLYTELEPORT (7) at the end.
    pub const START_FLYTELEPORT: u8 = 6;
    /// Took off (answer to CM_EMOTION FLY; no answer when the server refuses).
    pub const FLY: u8 = 13;
    /// Landed: CM_EMOTION LAND, or the server ended the flight (flight time used up, left the fly zone).
    pub const LAND: u8 = 14;
    pub const DIE: u8 = 18;
    pub const START_LOOT: u8 = 40;
    pub const END_LOOT: u8 = 41;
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
                r.skip(4 + 4 + 2 + 1 + 4 + 4)?; // l10n, title, unk, creator
                r.str_z()?; // master name
                let hp_percent = r.u8()?;
                let max_hp = r.u32()?;
                let level = r.u8()?;
                ServerPacket::NpcInfo(NpcInfo {
                    object_id,
                    template_id,
                    creature_type,
                    state,
                    position: Position { x, y, z, heading },
                    hp_percent,
                    max_hp,
                    level,
                })
            }
            sm::DELETE => ServerPacket::Delete { object_id: r.u32()?, animation: r.u8()? },
            sm::MOVE => {
                let object_id = r.u32()?;
                let (x, y, z) = (r.f32()?, r.f32()?, r.f32()?);
                let heading = r.u8()?;
                let move_type = r.u8()?;
                ServerPacket::Move { object_id, position: Position { x, y, z, heading }, move_type }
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
            sm::BIND_POINT_INFO => {
                let kind = r.u8()?;
                r.skip(1)?;
                let map_id = r.u32()?;
                let (x, y, z) = (r.f32()?, r.f32()?, r.f32()?);
                ServerPacket::BindPoint { kind, map_id, position: Position { x, y, z, heading: 0 } }
            }
            sm::QUESTION_WINDOW => {
                let code = r.u32()?;
                let params = (0..3).map(|_| r.str_z()).collect::<Result<Vec<_>>>()?;
                r.skip(4 + 1)?;
                ServerPacket::QuestionWindow { code, params, sender_id: r.u32()? }
            }
            sm::GROUP_INFO => ServerPacket::GroupInfo { group_id: r.u32()?, leader_id: r.u32()? },
            sm::GROUP_MEMBER_INFO => {
                let (group_id, object_id) = (r.u32()?, r.u32()?);
                let (max_hp, hp, max_mp, mp) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
                r.skip(4 + 4 + 4)?; // max fp, fp, unk
                let map_id = r.u32()?;
                r.skip(4)?; // map + instance - 1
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
                ServerPacket::Attack { attacker, target, target_hp_percent: r.u8()?, attacker_hp_percent: r.u8()? }
            }
            sm::ATTACK_RESPONSE => ServerPacket::AttackResponse { message: r.u8()?, count: r.u8()? },
            sm::TARGET_SELECTED => ServerPacket::TargetSelected {
                object_id: r.u32()?,
                level: r.u16()?,
                max_hp: r.u32()?,
                hp: r.u32()?,
            },
            sm::DIE => ServerPacket::Die { revive_by_skill: r.u8()? != 0, revive_by_item: r.u8()? != 0 },
            sm::EMOTION => {
                let sender = r.u32()?;
                let emotion = r.u8()?;
                r.skip(2)?;
                let speed = r.f32()?;
                let target = if matches!(emotion, emotion::DIE | emotion::START_LOOT | emotion::END_LOOT | emotion::START_FLYTELEPORT) && r.remaining() >= 4 {
                    Some(r.u32()?)
                } else {
                    None
                };
                ServerPacket::Emotion { sender, emotion, speed, target }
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
            sm::PLAY_MOVIE => ServerPacket::PlayMovie(PlayMovie {
                is_movie: r.u8()?,
                object_id: r.u32()?,
                quest_id: r.u32()?,
                movie_id: r.u32()?,
                unk: r.u8()?,
                no_skip: r.u8()?,
            }),
            sm::STATUPDATE_MP => ServerPacket::StatUpdateMp { mp: r.u32()?, max_mp: r.u32()? },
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
                ServerPacket::CastSpellResult { effector, target, skill_id, level, cooldown, hit_time, chain_success }
            }
            sm::SKILL_CANCEL => ServerPacket::SkillCancel { effector: r.u32()?, skill_id: r.u16()? },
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
            sm::SYSTEM_MESSAGE => {
                let chat_type = r.u8()?;
                r.skip(1)?;
                ServerPacket::SystemMessage { chat_type, sender: r.u32()?, msg_id: r.u32()? }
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
                    r.skip(1)?;
                    quests.push((id, count));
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
                    let (count, equipped) = item_blob(&mut r)?;
                    r.skip(2 + 1)?; // slot, cloth flag
                    items.push(InventoryItem { object_id, item_id, count: count.unwrap_or(1), equipped: equipped.unwrap_or(0) });
                }
                ServerPacket::InventoryItems { replace, items }
            }
            sm::INVENTORY_UPDATE_ITEM => {
                let object_id = r.u32()?;
                r.str_z()?;
                let (count, equipped) = item_blob(&mut r)?;
                ServerPacket::InventoryUpdate { object_id, count, equipped }
            }
            sm::DELETE_ITEM => ServerPacket::DeleteItem { object_id: r.u32()? },
            sm::PLAYER_INFO => {
                let (x, y, z) = (r.f32()?, r.f32()?, r.f32()?);
                ServerPacket::PlayerInfo { object_id: r.u32()?, position: Position { x, y, z, heading: 0 } }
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
                r.skip(4)?;
                ServerPacket::GatherableInfo { object_id, template_id: r.u32()?, position: Position { x, y, z, heading: 0 } }
            }
            sm::GATHER_UPDATE => {
                r.skip(2)?;
                ServerPacket::GatherUpdate { action: r.u8()?, item_id: r.u32()? }
            }
            sm::ITEM_USAGE_ANIMATION => {
                let player = r.u32()?;
                r.skip(4 + 4)?;
                ServerPacket::ItemUsageAnimation { player, item_id: r.u32()?, cast_ms: r.u32()? }
            }
            sm::USE_OBJECT => ServerPacket::UseObject { player: r.u32()?, target: r.u32()?, time_ms: r.u32()?, action: r.u8()? },
            index => ServerPacket::Other { index },
        })
    }
}

/// Reads an `ItemInfoBlob` (u16 size, then `{u8 type, body}` entries; `ItemInfoBlob.getFullBlob`)
/// and returns `(stack size, equipped slot mask)`:
/// - the stack size when the blob starts with GENERAL_INFO (type 0: u16 mask, u64 count, …), as
///   it does for every item that can't be equipped (quest items, consumables, materials);
/// - the slot mask when it starts with EQUIPPED_SLOT (type 6: u64), as equipment does, after a
///   COMPOSITE_ITEM entry (type 14: 30 bytes) for two-handed weapons. An equip/unequip update
///   (SM_INVENTORY_UPDATE_ITEM EQUIP_UNEQUIP) carries only that entry.
fn item_blob(r: &mut Reader) -> Result<(Option<u64>, Option<u64>)> {
    const GENERAL_INFO: u8 = 0x00;
    const EQUIPPED_SLOT: u8 = 0x06;
    const COMPOSITE_ITEM: u8 = 0x0E;
    let size = r.u16()? as usize;
    let blob = r.bytes(size)?;
    let u64_at = |at: usize| blob.get(at..at + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
    match blob.first() {
        Some(&GENERAL_INFO) => Ok((u64_at(3), None)),
        Some(&EQUIPPED_SLOT) => Ok((None, u64_at(1))),
        Some(&COMPOSITE_ITEM) if blob.get(31) == Some(&EQUIPPED_SLOT) => Ok((None, u64_at(32))),
        _ => Ok((None, None)),
    }
}

/// Target block of SM_CASTSPELL / SM_CASTSPELL_RESULT: u8 type, then an object id (0/3/4) or a
/// point (1: 3 floats, 2: 11 floats).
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
    r.skip(3 + 2 + 1 + 4 + 1 + 4 + 1 + 4 + 1 + 4 + 4 + 2 + 2 + 1 + 1 + 4 + 1 + 1 + 4 + 8 + 4 + 11 * 4 + 1 + 4)?;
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
        let ServerPacket::InventoryUpdate { object_id, count, equipped } = ServerPacket::decode(sm::INVENTORY_UPDATE_ITEM, &w.into_inner()).unwrap() else {
            panic!()
        };
        assert_eq!((object_id, count, equipped), (20, None, Some(0)));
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
        assert_eq!(items[0], InventoryItem { object_id: 10, item_id: 182200001, count: 3, equipped: 0 });
        assert_eq!(items[1].count, 1);
    }

    #[test]
    fn nearby_quests_grey_bit() {
        let mut w = Writer::new();
        w.u8(0).i16(-2).u32(1102).u32(1103 | 1 << 17);
        let ServerPacket::NearbyQuests { quests } = ServerPacket::decode(sm::NEARBY_QUESTS, &w.into_inner()).unwrap() else { panic!() };
        assert_eq!(quests, vec![(1102, true), (1103, false)]);
    }
}
