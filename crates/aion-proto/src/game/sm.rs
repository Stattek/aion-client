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
}

#[derive(Debug, Clone)]
pub struct LootItem {
    pub index: u8,
    pub item_id: u32,
    pub count: u32,
    pub needs_confirmation: bool,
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
    Emotion { sender: u32, emotion: u8, target: Option<u32> },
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
                ServerPacket::StatsInfo(StatsInfo { object_id, level, max_hp, hp, max_mp, mp, attack_range, attack_speed })
            }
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
                r.skip(2 + 4)?;
                let target = if matches!(emotion, emotion::DIE | emotion::START_LOOT | emotion::END_LOOT) && r.remaining() >= 4 {
                    Some(r.u32()?)
                } else {
                    None
                };
                ServerPacket::Emotion { sender, emotion, target }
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
            index => ServerPacket::Other { index },
        })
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
