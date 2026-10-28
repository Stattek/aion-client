//! Game-server XOR stream cipher and opcode encoding.
//!
//! Server: `game-server/.../network/{EncryptionKeyPair,Crypt}.java`.
//! Client: `GameSocket_SendPacket` (0x10330590), `GameCrypt_Decrypt` (0x103306f0),
//! `GameCrypt_SetKeyFromSM_KEY` (0x10159300).

/// Static 64-byte table mixed into every byte.
pub const STATIC_TABLE: &[u8; 64] = b"nKO/WctQ0AVLbpzfBkS6NevDYT8ourG5CRlmdjyJ72aswx4EPq1UgZhFMXH?3iI9";

/// `SM_VERSION_CHECK.INTERNAL_VERSION` / the u16 the client puts first in CM_VERSION_CHECK.
pub const INTERNAL_VERSION: u16 = 207;
/// Static byte after the opcode in client packets.
pub const CLIENT_STATIC_CODE: u8 = 0x65;
/// Static byte after the opcode in server packets.
pub const SERVER_STATIC_CODE: u8 = 0x44;

/// Wire opcode of client packet `index` (inverse of `Crypt.decodeClientPacketOpcode`).
pub fn encode_client_opcode(index: u16) -> u16 {
    ((((index + INTERNAL_VERSION) ^ 0xEF) + 0x0C) ^ 0xEF) & 0xFFFF
}

/// Packet index of a server wire opcode (inverse of `Crypt.encodeServerPacketOpcode`).
pub fn decode_server_opcode(wire: u16) -> u16 {
    (wire ^ 0xDF).wrapping_sub(INTERNAL_VERSION)
}

pub fn encode_server_opcode(index: u16) -> u16 {
    (index + INTERNAL_VERSION) ^ 0xDF
}

/// Recovers the base key from the value in SM_KEY (`Crypt.enableKey` returns `(key ^ 0xCD92E4DF) + 0x3FF2CCCF`).
pub fn key_from_sm_key(value: u32) -> u32 {
    value.wrapping_sub(0x3FF2_CCCF) ^ 0xCD92_E4DF
}

#[derive(Debug, Clone)]
struct StreamKey(u64);

impl StreamKey {
    fn byte(&self, i: usize) -> u8 {
        (self.0 >> ((i & 7) * 8)) as u8
    }
}

/// Send and receive halves of the game connection cipher (same base key, separate counters).
#[derive(Debug, Clone)]
pub struct GameCrypt {
    send: StreamKey,
    recv: StreamKey,
}

impl GameCrypt {
    pub fn new(base_key: u32) -> Self {
        let k = base_key as u64 | 0x8754_6CA1u64 << 32;
        Self { send: StreamKey(k), recv: StreamKey(k) }
    }

    pub fn from_sm_key(value: u32) -> Self {
        Self::new(key_from_sm_key(value))
    }

    /// Encrypts a client packet body (everything after the u16 length) in place.
    pub fn encrypt(&mut self, body: &mut [u8]) {
        encrypt_with(&mut self.send, body);
    }

    /// Decrypts a server packet body (everything after the u16 length) in place.
    pub fn decrypt(&mut self, body: &mut [u8]) {
        decrypt_with(&mut self.recv, body);
    }
}

fn encrypt_with(key: &mut StreamKey, body: &mut [u8]) {
    if body.is_empty() {
        return;
    }
    body[0] ^= key.byte(0);
    for i in 1..body.len() {
        body[i] ^= STATIC_TABLE[i & 63] ^ key.byte(i) ^ body[i - 1];
    }
    key.0 = key.0.wrapping_add(body.len() as u64);
}

fn decrypt_with(key: &mut StreamKey, body: &mut [u8]) {
    if body.is_empty() {
        return;
    }
    let mut prev = body[0];
    body[0] ^= key.byte(0);
    for i in 1..body.len() {
        let cur = body[i];
        body[i] ^= STATIC_TABLE[i & 63] ^ key.byte(i) ^ prev;
        prev = cur;
    }
    key.0 = key.0.wrapping_add(body.len() as u64);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opcode_encoding_matches_known_values() {
        // CM_MAC_ADDRESS index 189 = wire 0x180, CM_CHAT_AUTH 174 = 0x171, CM_DISCONNECT 2 = 0xa5
        assert_eq!(encode_client_opcode(189), 0x180);
        assert_eq!(encode_client_opcode(174), 0x171);
        assert_eq!(encode_client_opcode(2), 0xa5);
        for i in 0..0x131 {
            assert_eq!(decode_server_opcode(encode_server_opcode(i)), i);
        }
    }

    #[test]
    fn sm_key_round_trip() {
        let key = 0x0bad_f00du32;
        assert_eq!(key_from_sm_key((key ^ 0xCD92_E4DF).wrapping_add(0x3FF2_CCCF)), key);
    }

    #[test]
    fn stream_round_trip_and_key_advance() {
        let mut client = GameCrypt::new(0x1234_5678);
        let mut server = GameCrypt::new(0x1234_5678);
        for n in [5usize, 17, 200] {
            let plain: Vec<u8> = (0..n).map(|i| (i * 13) as u8).collect();
            let mut buf = plain.clone();
            client.encrypt(&mut buf);
            assert_ne!(buf, plain);
            // the server decrypts client packets with its CLIENT key, which mirrors our send key
            decrypt_with(&mut server.send, &mut buf);
            assert_eq!(buf, plain);
        }
    }
}
