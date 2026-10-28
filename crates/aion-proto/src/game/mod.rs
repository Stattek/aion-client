//! Game-server packets (default port 7777).
//!
//! Body layout (after the u16 length, before encryption):
//! - client: `u16 wire opcode, u8 0x65, u16 !wire opcode, payload`
//! - server: `u16 wire opcode, u8 0x44, u16 !wire opcode, payload`
//!
//! Field layouts come from the server's `readImpl`/`writeImpl`; client values and timing from
//! the retail builders in game.dll (`minimal-client.md`, `address-map.md`).

pub mod cm;
pub mod opcodes;
pub mod sm;
pub mod types;

use crate::codec::{ProtoError, Reader, Result, Writer};
use crate::crypto::game::{decode_server_opcode, encode_client_opcode, encode_server_opcode, CLIENT_STATIC_CODE, SERVER_STATIC_CODE};

/// Starts a client packet body for packet `index`; append the payload to the returned writer.
pub fn client_packet(index: u16) -> Writer {
    let wire = encode_client_opcode(index);
    let mut w = Writer::new();
    w.u16(wire).u8(CLIENT_STATIC_CODE).u16(!wire);
    w
}

/// Splits a decrypted server body into its packet index and payload.
pub fn split_server_packet(body: &[u8]) -> Result<(u16, &[u8])> {
    let mut r = Reader::new(body);
    let wire = r.u16()?;
    let code = r.u8()?;
    let inv = r.u16()?;
    if code != SERVER_STATIC_CODE || inv != !wire {
        return Err(ProtoError::Invalid(format!("bad server packet header {wire:#06x} {code:#04x} {inv:#06x}")));
    }
    Ok((decode_server_opcode(wire), r.rest()))
}

/// Builds a server packet body (for tests and fixtures).
pub fn server_packet(index: u16, payload: &[u8]) -> Vec<u8> {
    let wire = encode_server_opcode(index);
    let mut w = Writer::new();
    w.u16(wire).u8(SERVER_STATIC_CODE).u16(!wire).bytes(payload);
    w.into_inner()
}

/// Index of a client packet body built by [`client_packet`] (for tests and logging).
pub fn client_packet_index(body: &[u8]) -> Option<u16> {
    let wire = u16::from_le_bytes(body.get(..2)?.try_into().ok()?);
    let decoded = (((wire ^ 0xEF).wrapping_sub(0x0C)) ^ 0xEF).wrapping_sub(crate::crypto::game::INTERNAL_VERSION);
    Some(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trip() {
        let body = server_packet(opcodes::sm::KEY, &[1, 2, 3, 4]);
        let (index, payload) = split_server_packet(&body).unwrap();
        assert_eq!(index, opcodes::sm::KEY);
        assert_eq!(payload, &[1, 2, 3, 4]);
        let cm = client_packet(opcodes::cm::MAC_ADDRESS).into_inner();
        assert_eq!(cm, vec![0x80, 0x01, 0x65, 0x7f, 0xfe]);
        assert_eq!(client_packet_index(&cm), Some(opcodes::cm::MAC_ADDRESS));
    }
}
