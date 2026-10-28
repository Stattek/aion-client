//! Client packet builders. Each returns an unencrypted body (header + payload).

use super::client_packet;
use super::opcodes::cm;
use super::types::{Gender, Position, Race, StartClass};

/// CM_VERSION_CHECK: u16 207, u16 42 (NPC script interface), u32 ANSI code page, u32 OS major,
/// u32 OS minor, u8 lite flag. Retail on Windows 10 without a manifest reports 6.2.
pub fn version_check() -> Vec<u8> {
    let mut w = client_packet(cm::VERSION_CHECK);
    w.u16(207).u16(42).u32(1252).u32(6).u32(2).u8(1);
    w.into_inner()
}

/// CM_TIME_CHECK: u32 tick count in ms.
pub fn time_check(tick_ms: u32) -> Vec<u8> {
    let mut w = client_packet(cm::TIME_CHECK);
    w.u32(tick_ms);
    w.into_inner()
}

/// CM_L2AUTH_LOGIN_CHECK (`Login_SendL2AuthLoginCheck`): playOk2, playOk1, accountId, loginOk, u64 passport key.
pub fn l2auth_login_check(key: &crate::login::SessionKey) -> Vec<u8> {
    let mut w = client_packet(cm::L2AUTH_LOGIN_CHECK);
    w.u32(key.play_ok2).u32(key.play_ok1).u32(key.account_id).u32(key.login_ok).u64(0);
    w.into_inner()
}

/// CM_MAC_ADDRESS (`Send_CM_MAC_ADDRESS` 0x10333650): u8 flag, u16 hop count, u32 hops, wstr MAC
/// (`XX-XX-XX-XX-XX-XX`), wstr disk serial, u32 first local IP. Authenticates the session.
pub fn mac_address(hops: &[[u8; 4]], mac: &str, hdd_serial: &str, local_ip: [u8; 4]) -> Vec<u8> {
    let mut w = client_packet(cm::MAC_ADDRESS);
    w.u8(0).u16(hops.len() as u16);
    for hop in hops {
        w.bytes(hop);
    }
    w.str_z(mac).str_z(hdd_serial).bytes(&local_ip);
    w.into_inner()
}

/// CM_CHARACTER_LIST: u32 playOk2.
pub fn character_list(play_ok2: u32) -> Vec<u8> {
    let mut w = client_packet(cm::CHARACTER_LIST);
    w.u32(play_ok2);
    w.into_inner()
}

/// CM_CREATE_CHARACTER: u32 account id, wstr account name, name as a 26-char fixed string,
/// u32 gender, u32 race, u32 class, 76-byte appearance, u8 type (0 = create, 1 = open window).
pub fn create_character(
    account_id: u32,
    account_name: &str,
    name: &str,
    gender: Gender,
    race: Race,
    class: StartClass,
) -> Vec<u8> {
    let mut w = client_packet(cm::CREATE_CHARACTER);
    w.u32(account_id).str_z(account_name).str_fixed(name, 26);
    w.u32(gender as u32).u32(race as u32).u32(class as u32);
    // appearance (AbstractCharacterEditPacket.readAppearance): voice, skin, hair, eye, lip
    w.u32(0).u32(0x00c0_a0e0).u32(0x0020_2020).u32(0x0060_4020).u32(0x00a0_6060);
    // 50 slider bytes; index 6 is the constant 6 the client always sends
    let mut sliders = [0u8; 50];
    sliders[6] = 6;
    w.bytes(&sliders);
    w.u16(0).f32(1.0); // padding, height scale
    w.u8(0);
    w.into_inner()
}

/// CM_ENTER_WORLD: u32 character object id.
pub fn enter_world(object_id: u32) -> Vec<u8> {
    let mut w = client_packet(cm::ENTER_WORLD);
    w.u32(object_id);
    w.into_inner()
}

/// CM_LEVEL_READY: empty; sent once the map has loaded (`Level_OnLoadedSendReady`).
pub fn level_ready() -> Vec<u8> {
    client_packet(cm::LEVEL_READY).into_inner()
}

/// CM_PING: u16 (retail sends a global that starts at 0). Every 180 s.
pub fn ping(arg: u16) -> Vec<u8> {
    let mut w = client_packet(cm::PING);
    w.u16(arg);
    w.into_inner()
}

/// CM_PLAYER_LISTENER: empty. Every 300 s in the world.
pub fn player_listener() -> Vec<u8> {
    client_packet(cm::PLAYER_LISTENER).into_inner()
}

/// CM_MAY_QUIT: empty. Starts the server's 10 s quit countdown.
pub fn may_quit() -> Vec<u8> {
    client_packet(cm::MAY_QUIT).into_inner()
}

/// CM_QUIT: u8 stayConnected (1 = back to character selection).
pub fn quit(stay_connected: bool) -> Vec<u8> {
    let mut w = client_packet(cm::QUIT);
    w.u8(stay_connected as u8);
    w.into_inner()
}

/// CM_DISCONNECT: u8 (retail sends 0).
pub fn disconnect() -> Vec<u8> {
    let mut w = client_packet(cm::DISCONNECT);
    w.u8(0);
    w.into_inner()
}

/// Movement types (server `MovementMask`).
pub mod move_type {
    pub const STOP: u8 = 0x00;
    pub const POSITION: u8 = 0x40;
    pub const MOUSE: u8 = 0x20;
    pub const START_MOUSE: u8 = 0xE0;
    pub const START_KEYBOARD: u8 = 0xC0;
}

/// CM_MOVE: f x, f y, f z, u8 heading, u8 type, then for 0xC0/0xE0 (ABSOLUTE bit 0x20 set) the
/// target xyz, else (keyboard) the direction vector.
pub fn move_to(pos: &Position, move_type: u8, target: Option<&Position>) -> Vec<u8> {
    let mut w = client_packet(cm::MOVE);
    w.f32(pos.x).f32(pos.y).f32(pos.z).u8(pos.heading).u8(move_type);
    if move_type & 0xC0 == 0xC0 {
        let t = target.copied().unwrap_or(*pos);
        w.f32(t.x).f32(t.y).f32(t.z);
    }
    w.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Reader;

    #[test]
    fn create_character_payload_size() {
        let body = create_character(1, "bot0000", "Botty", Gender::Male, Race::Elyos, StartClass::Warrior);
        // header 5 + id 4 + "bot0000\0" 16 + name 52 + 12 + appearance 76 + type 1
        assert_eq!(body.len(), 5 + 4 + 16 + 52 + 12 + 76 + 1);
    }

    #[test]
    fn mac_address_layout() {
        let body = mac_address(&[[10, 0, 0, 1]], "02-B0-00-00-00-01", "SER", [10, 0, 2, 15]);
        let mut r = Reader::new(&body[5..]);
        assert_eq!(r.u8().unwrap(), 0);
        assert_eq!(r.u16().unwrap(), 1);
        assert_eq!(r.bytes(4).unwrap(), &[10, 0, 0, 1]);
        assert_eq!(r.str_z().unwrap(), "02-B0-00-00-00-01");
        assert_eq!(r.str_z().unwrap(), "SER");
        assert_eq!(r.bytes(4).unwrap(), &[10, 0, 2, 15]);
        assert_eq!(r.remaining(), 0);
    }
}
