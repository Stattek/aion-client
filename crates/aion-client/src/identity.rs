//! Per-bot account and "hardware" identity.
//!
//! The game server counts clients per IP + MAC (`multi_client.max_clients_per_computer`, default 2)
//! and rejects MACs that don't match `^([0-9A-F]{2}-){5}[0-9A-F]{2}$`, so every bot gets its own MAC.

#[derive(Debug, Clone)]
pub struct Identity {
    pub account: String,
    pub password: String,
    /// 6-byte adapter address; formatted as `XX-XX-XX-XX-XX-XX` in CM_MAC_ADDRESS.
    pub mac: [u8; 6],
    /// Disk serial sent in CM_MAC_ADDRESS and hashed into CM_LOGIN's pcInfoMd5.
    pub hdd_serial: String,
    /// IPv4 the client reports as its first local address (network byte order as on the wire).
    pub local_ip: [u8; 4],
}

impl Identity {
    /// Deterministic identity for bot number `index`: locally administered MAC `02-B0-…`.
    pub fn for_bot(prefix: &str, index: u32, password: &str) -> Self {
        let b = index.to_be_bytes();
        Self {
            account: format!("{prefix}{index:04}"),
            password: password.to_string(),
            mac: [0x02, 0xB0, b[0], b[1], b[2], b[3]],
            hdd_serial: format!("AIONBOT{index:08}"),
            local_ip: [10, 0, 2, 15],
        }
    }

    pub fn mac_dashed(&self) -> String {
        self.mac.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join("-")
    }

    pub fn mac_hex12(&self) -> String {
        self.mac.iter().map(|b| format!("{b:02X}")).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_formats_match_server_regex_shape() {
        let id = Identity::for_bot("bot", 258, "pw");
        assert_eq!(id.account, "bot0258");
        assert_eq!(id.mac_dashed(), "02-B0-00-00-01-02");
        assert_eq!(id.mac_hex12(), "02B000000102");
    }
}
