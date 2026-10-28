//! Login-server crypto.
//!
//! Server reference: `login-server/.../network/ncrypt/{CryptEngine,BlowfishCipher}.java`.
//! Client reference: `AuthConn_ResetAndSetStaticKey` (0x1032bcb0), `AuthConn_DecryptAndInit` (0x1032bed0),
//! `Auth_SendPacket` (0x1032eb10).
//!
//! Blowfish blocks are read and written as two little-endian u32 words; the key schedule is the
//! standard (big-endian) one, which is exactly `blowfish::BlowfishLE`.

use blowfish::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use blowfish::BlowfishLE;

use crate::codec::{ProtoError, Result};

/// Static key the first server packet (SM_INIT) is encrypted with.
pub const STATIC_KEY: [u8; 16] = [
    0x6b, 0x60, 0xcb, 0x5b, 0x82, 0xce, 0x90, 0xb1, 0xcc, 0x2b, 0x6c, 0x55, 0x6c, 0x6c, 0x6c, 0x6c,
];

fn cipher(key: &[u8]) -> BlowfishLE {
    BlowfishLE::new_from_slice(key).expect("blowfish key length 4..=56")
}

fn word(buf: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(buf[at..at + 4].try_into().unwrap())
}

fn put_word(buf: &mut [u8], at: usize, v: u32) {
    buf[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn decrypt_blocks(bf: &BlowfishLE, body: &mut [u8]) -> Result<()> {
    if body.len() % 8 != 0 {
        return Err(ProtoError::Invalid(format!("login packet body length {} is not a multiple of 8", body.len())));
    }
    for block in body.chunks_exact_mut(8) {
        bf.decrypt_block(block.into());
    }
    Ok(())
}

/// Decrypts SM_INIT in place: static-key Blowfish, then undo the server's XOR pass
/// (`CryptEngine.encXORPass`). `body` is everything after the u16 length.
pub fn decrypt_init(body: &mut [u8]) -> Result<()> {
    decrypt_blocks(&cipher(&STATIC_KEY), body)?;
    if body.len() < 16 {
        return Err(ProtoError::Invalid("SM_INIT too short".into()));
    }
    let stop = body.len() - 8;
    let mut key = word(body, stop);
    let mut pos = stop;
    while pos > 4 {
        pos -= 4;
        let plain = word(body, pos) ^ key;
        put_word(body, pos, plain);
        key = key.wrapping_sub(plain);
    }
    Ok(())
}

/// Session crypto after SM_INIT, keyed with the 16-byte Blowfish key from SM_INIT.
pub struct LoginCrypt {
    bf: BlowfishLE,
}

impl LoginCrypt {
    pub fn new(session_key: &[u8]) -> Self {
        Self { bf: cipher(session_key) }
    }

    /// Decrypts a server packet body in place and verifies the XOR checksum.
    pub fn decrypt(&self, body: &mut [u8]) -> Result<()> {
        decrypt_blocks(&self.bf, body)?;
        let checksum = body.chunks_exact(4).fold(0u32, |acc, w| acc ^ u32::from_le_bytes(w.try_into().unwrap()));
        if body.len() <= 4 || checksum != 0 {
            return Err(ProtoError::Checksum);
        }
        Ok(())
    }

    /// Encrypts a client packet body (opcode first) the way `Auth_SendPacket` does: pad with
    /// zeros to a multiple of 8, append the XOR of all words and one unused word, then Blowfish.
    /// The server strips the last 8 bytes after checking the checksum.
    pub fn encrypt(&self, body: &[u8]) -> Vec<u8> {
        let padded = body.len().div_ceil(8) * 8;
        let mut out = vec![0u8; padded + 8];
        out[..body.len()].copy_from_slice(body);
        let checksum = out[..padded].chunks_exact(4).fold(0u32, |acc, w| acc ^ u32::from_le_bytes(w.try_into().unwrap()));
        put_word(&mut out, padded, checksum);
        for block in out.chunks_exact_mut(8) {
            self.bf.encrypt_block(block.into());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Port of the server's first-packet path (`CryptEngine.encrypt` with `updatedKey == false`).
    fn server_encrypt_init(data: &[u8], xor_key: u32) -> Vec<u8> {
        let mut len = data.len() + 8;
        len += 8 - len % 8;
        let mut buf = vec![0u8; len];
        buf[..data.len()].copy_from_slice(data);
        let stop = len - 8;
        let mut pos = 4;
        let mut ecx = xor_key;
        while pos < stop {
            let mut edx = word(&buf, pos);
            ecx = ecx.wrapping_add(edx);
            edx ^= ecx;
            put_word(&mut buf, pos, edx);
            pos += 4;
        }
        put_word(&mut buf, pos, ecx);
        let bf = cipher(&STATIC_KEY);
        for block in buf.chunks_exact_mut(8) {
            bf.encrypt_block(block.into());
        }
        buf
    }

    /// Port of the server's later packets (`CryptEngine.encrypt` with `updatedKey == true`).
    fn server_encrypt(key: &[u8], data: &[u8]) -> Vec<u8> {
        let mut len = data.len() + 4;
        len += 8 - len % 8;
        let mut buf = vec![0u8; len];
        buf[..data.len()].copy_from_slice(data);
        let checksum = buf[..len - 4].chunks_exact(4).fold(0, |a, w| a ^ u32::from_le_bytes(w.try_into().unwrap()));
        put_word(&mut buf, len - 4, checksum);
        let bf = cipher(key);
        for block in buf.chunks_exact_mut(8) {
            bf.encrypt_block(block.into());
        }
        buf
    }

    #[test]
    fn init_packet_round_trip() {
        let data: Vec<u8> = (0..170u32).map(|i| (i * 7 + 3) as u8).collect();
        let mut enc = server_encrypt_init(&data, 0x1234_5678);
        decrypt_init(&mut enc).unwrap();
        assert_eq!(&enc[..data.len()], &data[..]);
    }

    #[test]
    fn session_packets_round_trip() {
        let key = [9u8; 16];
        let crypt = LoginCrypt::new(&key);
        let data = [3u8, 1, 2, 3, 4, 5, 6, 7, 8, 9];
        let mut enc = server_encrypt(&key, &data);
        crypt.decrypt(&mut enc).unwrap();
        assert_eq!(&enc[..data.len()], &data);

        // client direction: what the server's verifyChecksum accepts
        let mut out = crypt.encrypt(&data);
        decrypt_blocks(&cipher(&key), &mut out).unwrap();
        let n = out.len();
        let checksum = out[..n - 4].chunks_exact(4).fold(0, |a, w| a ^ u32::from_le_bytes(w.try_into().unwrap()));
        assert_eq!(checksum, 0);
        assert_eq!(&out[..data.len()], &data);
    }

    /// Blowfish reference vector (Schneier, key 0^8, plaintext 0^8 -> 4EF997456198DD78), with
    /// both 32-bit halves byte-swapped because the LE variant reads words little-endian.
    #[test]
    fn blowfish_le_matches_reference_vector() {
        let bf = cipher(&[0u8; 8]);
        let mut block = [0u8; 8];
        bf.encrypt_block((&mut block).into());
        assert_eq!(block, [0x45, 0x97, 0xf9, 0x4e, 0x78, 0xdd, 0x98, 0x61]);
    }
}
