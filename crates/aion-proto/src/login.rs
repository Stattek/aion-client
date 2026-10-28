//! Login-server packets (default port 2106).
//!
//! Framing: u16 length (includes itself), then the Blowfish-encrypted body; the first body byte
//! is the opcode. Layouts: `login-server/.../network/aion/{clientpackets,serverpackets}` and
//! `minimal-client.md` section 1.

use crate::codec::{ProtoError, Reader, Result, Writer};
use crate::crypto::rsa::{LoginRsaKey, MODULUS_LEN};

/// Protocol revision in SM_INIT that selects RSA + Blowfish session key.
pub const PROTOCOL_REVISION: u32 = 0xC621;

/// Opcodes of client packets.
pub mod cm {
    pub const LOGIN: u8 = 0x00;
    pub const PLAY: u8 = 0x02;
    pub const SERVER_LIST: u8 = 0x05;
    pub const AUTH_GG: u8 = 0x07;
    pub const UPDATE_SESSION: u8 = 0x08;
}

/// Opcodes of server packets.
pub mod sm {
    pub const INIT: u8 = 0x00;
    pub const LOGIN_FAIL: u8 = 0x01;
    pub const ACCOUNT_KICK: u8 = 0x02;
    pub const LOGIN_OK: u8 = 0x03;
    pub const SERVER_LIST: u8 = 0x04;
    pub const PLAY_FAIL: u8 = 0x06;
    pub const PLAY_OK: u8 = 0x07;
    pub const AUTH_GG: u8 = 0x0b;
    pub const UPDATE_SESSION: u8 = 0x0c;
}

/// Session keys handed from the login server to the game server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionKey {
    pub account_id: u32,
    pub login_ok: u32,
    pub play_ok1: u32,
    pub play_ok2: u32,
}

#[derive(Debug, Clone)]
pub struct SmInit {
    pub session_id: u32,
    pub protocol: u32,
    pub rsa: LoginRsaKey,
    pub blowfish_key: [u8; 16],
    pub login_mode: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    pub id: u8,
    pub ip: [u8; 4],
    pub port: u16,
    pub current_players: u16,
    pub max_players: u16,
    pub online: bool,
    pub type_mask: u32,
}

#[derive(Debug, Clone)]
pub enum LoginServerPacket {
    Init(SmInit),
    LoginFail { reason: u8 },
    AccountKick { reason: u8 },
    LoginOk { account_id: u32, login_ok: u32 },
    ServerList { last_server: u8, servers: Vec<ServerInfo>, char_counts: Vec<u8> },
    PlayFail { reason: u8 },
    PlayOk { play_ok1: u32, play_ok2: u32, server_id: u8 },
    AuthGg,
    UpdateSession { account_id: u32, login_ok: u32 },
    Unknown { opcode: u8, body: Vec<u8> },
}

impl LoginServerPacket {
    /// Parses a decrypted body (opcode first). Trailing padding/checksum bytes are ignored.
    pub fn decode(body: &[u8]) -> Result<Self> {
        let mut r = Reader::new(body);
        let opcode = r.u8()?;
        Ok(match opcode {
            sm::INIT => {
                let session_id = r.u32()?;
                let protocol = r.u32()?;
                let modulus: [u8; MODULUS_LEN] = r.array()?;
                r.skip(16)?;
                let blowfish_key = r.array()?;
                let login_mode = r.u8()?;
                LoginServerPacket::Init(SmInit {
                    session_id,
                    protocol,
                    rsa: LoginRsaKey::from_scrambled(&modulus),
                    blowfish_key,
                    login_mode,
                })
            }
            sm::LOGIN_FAIL => LoginServerPacket::LoginFail { reason: r.u8()? },
            sm::ACCOUNT_KICK => LoginServerPacket::AccountKick { reason: r.u8()? },
            sm::LOGIN_OK => LoginServerPacket::LoginOk { account_id: r.u32()?, login_ok: r.u32()? },
            sm::SERVER_LIST => {
                let count = r.u8()?;
                let last_server = r.u8()?;
                let mut servers = Vec::with_capacity(count as usize);
                for _ in 0..count {
                    let id = r.u8()?;
                    let ip = r.array()?;
                    let port = r.u16()?;
                    r.skip(2 + 1 + 1)?;
                    let current_players = r.u16()?;
                    let max_players = r.u16()?;
                    let online = r.u8()? != 0;
                    let type_mask = r.u32()?;
                    r.skip(1)?;
                    servers.push(ServerInfo { id, ip, port, current_players, max_players, online, type_mask });
                }
                let block = r.u16()? as usize;
                let mut char_counts = Vec::new();
                if block > 0 && r.u8()? == 1 {
                    char_counts = r.bytes(block - 1)?.to_vec();
                }
                LoginServerPacket::ServerList { last_server, servers, char_counts }
            }
            sm::PLAY_FAIL => LoginServerPacket::PlayFail { reason: r.u8()? },
            sm::PLAY_OK => LoginServerPacket::PlayOk { play_ok1: r.u32()?, play_ok2: r.u32()?, server_id: r.u8()? },
            sm::AUTH_GG => LoginServerPacket::AuthGg,
            sm::UPDATE_SESSION => LoginServerPacket::UpdateSession { account_id: r.u32()?, login_ok: r.u32()? },
            opcode => LoginServerPacket::Unknown { opcode, body: r.rest().to_vec() },
        })
    }
}

/// CM_AUTH_GG: u32 sessionId, 16 zero bytes (`Auth_OnProtocolVer_SendGameGuard`).
pub fn cm_auth_gg(session_id: u32) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(cm::AUTH_GG).u32(session_id).zeros(16);
    w.into_inner()
}

/// CM_UPDATE_SESSION (reconnect after a game-server switch).
pub fn cm_update_session(account_id: u32, login_ok: u32, reconnect_key: u32) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(cm::UPDATE_SESSION).u32(account_id).u32(login_ok).u32(reconnect_key);
    w.into_inner()
}

/// Extra fields of CM_LOGIN after the RSA block.
#[derive(Debug, Clone)]
pub struct LoginExtras {
    /// Number from `package.dat` (0 if the file is missing).
    pub package_id: u16,
    pub open_client_windows: u8,
    /// `Hwid_ComputeMd5Hash`: MD5(MAC string + disk serial + salt).
    pub pc_info_md5: [u8; 16],
}

/// CM_LOGIN for a password login (`Send_AQ_LOGIN` 0x1032edf0): RSA(user 14 + password 16 + otp),
/// u32 sessionId, 16 B token (zero), u32 32, u16 packageId, u8 openClientWindows, 16 B pcInfoMd5.
/// Credentials are Cp1252 on the server; non-ASCII characters are replaced with '?'.
pub fn cm_login(rsa: &LoginRsaKey, session_id: u32, user: &str, password: &str, extras: &LoginExtras) -> Result<Vec<u8>> {
    if user.len() > 14 || password.len() > 16 {
        return Err(ProtoError::Invalid("user name must be at most 14 and password at most 16 bytes".into()));
    }
    let mut creds = [0u8; 34];
    for (dst, ch) in creds[..14].iter_mut().zip(user.chars()) {
        *dst = if ch.is_ascii() { ch as u8 } else { b'?' };
    }
    for (dst, ch) in creds[14..30].iter_mut().zip(password.chars()) {
        *dst = if ch.is_ascii() { ch as u8 } else { b'?' };
    }
    creds[30..34].copy_from_slice(&u32::MAX.to_le_bytes()); // otp unused
    let mut w = Writer::new();
    w.u8(cm::LOGIN)
        .bytes(&rsa.encrypt_block(&creds))
        .u32(session_id)
        .zeros(16)
        .u32(32)
        .u16(extras.package_id)
        .u8(extras.open_client_windows)
        .bytes(&extras.pc_info_md5);
    Ok(w.into_inner())
}

/// CM_SERVER_LIST: u32 accountId, u32 loginOk, u8 7.
pub fn cm_server_list(account_id: u32, login_ok: u32) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(cm::SERVER_LIST).u32(account_id).u32(login_ok).u8(7);
    w.into_inner()
}

/// CM_PLAY: u32 accountId, u32 loginOk, u8 serverId.
pub fn cm_play(account_id: u32, login_ok: u32, server_id: u8) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(cm::PLAY).u32(account_id).u32(login_ok).u8(server_id);
    w.into_inner()
}

/// pcInfoMd5 the way the retail client computes it: MD5 over the MAC hex string, the disk
/// serial bytes and the salt at `g_HwidMd5Salt` (0x10c09e08).
pub fn pc_info_md5(mac_hex12: &str, disk_serial: &str) -> [u8; 16] {
    use md5::{Digest, Md5};
    const SALT: &[u8] = b"43@#$asdfsag%$#%gfgfd9038YYI%$()";
    let mut h = Md5::new();
    h.update(mac_hex12.as_bytes());
    h.update(disk_serial.as_bytes());
    h.update(SALT);
    h.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_list_parses_server_layout() {
        let mut w = Writer::new();
        w.u8(sm::SERVER_LIST).u8(1).u8(0);
        w.u8(1).bytes(&[127, 0, 0, 1]).u16(7777).u16(0).u8(0).u8(0).u16(3).u16(1000).u8(1).u32(1).u8(0);
        w.u16(2).u8(1).u8(4);
        match LoginServerPacket::decode(&w.into_inner()).unwrap() {
            LoginServerPacket::ServerList { servers, char_counts, .. } => {
                assert_eq!(servers.len(), 1);
                assert_eq!(servers[0].ip, [127, 0, 0, 1]);
                assert_eq!(servers[0].port, 7777);
                assert!(servers[0].online);
                assert_eq!(char_counts, vec![4]);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn cm_login_has_server_field_count() {
        let rsa = LoginRsaKey::from_scrambled(&[0x55; MODULUS_LEN]);
        let extras = LoginExtras { package_id: 0, open_client_windows: 0, pc_info_md5: [0; 16] };
        let p = cm_login(&rsa, 1, "bot0001", "secret", &extras).unwrap();
        // opcode + one RSA block + FIELDS_AFTER_CREDENTIALS (43)
        assert_eq!(p.len(), 1 + 128 + 43);
    }
}
