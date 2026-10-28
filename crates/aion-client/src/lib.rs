//! Headless Aion 4.8 client: login server, game server and (later) chat server sessions.
//!
//! The behavior mirrors the retail client as documented in the aion-client-re skill
//! (`minimal-client.md`): packet order, timers and the values retail puts in each field.

pub mod error;
pub mod frame;
pub mod game;
pub mod identity;
pub mod login;
pub mod session;

pub use error::{ClientError, Result};
pub use identity::Identity;
pub use login::{login, LoginResult};
pub use session::{Session, Stage};
