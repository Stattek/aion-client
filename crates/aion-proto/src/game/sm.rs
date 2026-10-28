//! Server packet decoders. Packets the bot doesn't need stay `Other` (bodies are length-framed,
//! so skipping them is always safe).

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
    Other { index: u16 },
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
            index => ServerPacket::Other { index },
        })
    }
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
