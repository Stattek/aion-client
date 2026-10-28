//! Sans-IO protocol layer for the Aion 4.8 client.
//!
//! Everything here is plain data transformation: packet encoding/decoding and the three
//! connection cryptos. Byte layouts follow the retail client (game.dll, see the aion-client-re
//! skill references) and the Beyond Aion server's `readImpl`/`writeImpl` methods.

pub mod chat;
pub mod codec;
pub mod crypto;
pub mod game;
pub mod login;

pub use codec::{ProtoError, Reader, Result, Writer};
