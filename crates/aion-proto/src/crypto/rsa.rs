//! Login RSA: the server sends a scrambled 1024-bit modulus in SM_INIT; CM_LOGIN carries the
//! credentials as one raw (unpadded) RSA block with e = 65537.
//!
//! Client: `Rsa_UnscrambleModulus` (0x1032f8e0), `Rsa_EncryptBlock` (0x1032f9a0).
//! Server: `EncryptedRSAKeyPair.encryptModulus`, `CM_LOGIN.decryptLoginData` ("RSA/ECB/nopadding").

use num_bigint::BigUint;

pub const MODULUS_LEN: usize = 128;

#[derive(Debug, Clone)]
pub struct LoginRsaKey {
    modulus: BigUint,
}

impl LoginRsaKey {
    /// Undoes the server's scrambling (the inverse of `encryptModulus`, steps in reverse order).
    pub fn from_scrambled(scrambled: &[u8; MODULUS_LEN]) -> Self {
        let mut n = *scrambled;
        for i in 0..0x40 {
            n[0x40 + i] ^= n[i];
        }
        for i in 0..4 {
            n[0x0d + i] ^= n[0x34 + i];
        }
        for i in 0..0x40 {
            n[i] ^= n[0x40 + i];
        }
        for i in 0..4 {
            n.swap(i, 0x4d + i);
        }
        Self { modulus: BigUint::from_bytes_be(&n) }
    }

    /// Raw RSA of `data` (at most 50 bytes in the retail client) taken as a big-endian number,
    /// so it ends up right-aligned in the 128-byte block the server decrypts.
    pub fn encrypt_block(&self, data: &[u8]) -> [u8; MODULUS_LEN] {
        let m = BigUint::from_bytes_be(data);
        let c = m.modpow(&BigUint::from(65537u32), &self.modulus).to_bytes_be();
        let mut out = [0u8; MODULUS_LEN];
        out[MODULUS_LEN - c.len()..].copy_from_slice(&c);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scramble(modulus: &[u8; MODULUS_LEN]) -> [u8; MODULUS_LEN] {
        let mut m = *modulus;
        for i in 0..4 {
            m.swap(i, 0x4d + i);
        }
        for i in 0..0x40 {
            m[i] ^= m[0x40 + i];
        }
        for i in 0..4 {
            m[0x0d + i] ^= m[0x34 + i];
        }
        for i in 0..0x40 {
            m[0x40 + i] ^= m[i];
        }
        m
    }

    #[test]
    fn unscramble_inverts_server_scramble() {
        let modulus: [u8; MODULUS_LEN] = std::array::from_fn(|i| (i as u8).wrapping_mul(31).wrapping_add(0x80));
        let key = LoginRsaKey::from_scrambled(&scramble(&modulus));
        assert_eq!(key.modulus.to_bytes_be(), modulus.to_vec());
    }

    #[test]
    fn raw_rsa_round_trip_with_small_key() {
        // p = 61, q = 53: n = 3233, lcm(60, 52) = 780, 65537 = 17 (mod 780), d = 17^-1 = 413.
        let key = LoginRsaKey { modulus: BigUint::from(3233u32) };
        let block = key.encrypt_block(&[0x41]);
        let c = BigUint::from_bytes_be(&block);
        let m = c.modpow(&BigUint::from(413u32), &BigUint::from(3233u32));
        assert_eq!(m, BigUint::from(0x41u32));
    }
}
