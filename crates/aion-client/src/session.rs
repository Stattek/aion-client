//! Full client session: login server → game server → character selection → world.
//!
//! Packet order follows `minimal-client.md` section 2, including the corrected
//! L2AUTH → MAC_ADDRESS → SM_L2AUTH_LOGIN_CHECK order the server depends on.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use aion_proto::game::cm;
use aion_proto::game::sm::{ServerPacket, VersionCheck};
use aion_proto::game::types::{CharacterInfo, Gender, Position, Race, StartClass};
use aion_proto::login::SessionKey;
use tracing::{debug, info};

use crate::error::{ClientError, Result};
use crate::game::{GameConn, Incoming};
use crate::identity::Identity;
use crate::login::{login, LoginResult};

const STEP: Duration = Duration::from_secs(30);

/// Where the session currently is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    CharacterSelection,
    InWorld,
}

pub struct Session {
    pub identity: Identity,
    pub key: SessionKey,
    pub login: LoginResult,
    pub version: VersionCheck,
    pub characters: Vec<CharacterInfo>,
    pub conn: GameConn,
    pub stage: Stage,
    /// Packets that arrived while a flow step was waiting for something else; drained first by
    /// [`Session::next_packet`].
    pub backlog: Vec<Incoming>,
}

impl Session {
    /// Logs in and connects to the game server up to the character list.
    pub async fn connect(login_addr: &str, identity: Identity, server_id: Option<u8>) -> Result<Self> {
        let login = login(login_addr, &identity, server_id).await?;
        let key = login.key;
        let addr = SocketAddr::new(Ipv4Addr::from(login.server.ip).into(), login.server.port);
        info!(account = %identity.account, %addr, "logged in, connecting to game server");
        let mut conn = GameConn::connect(addr).await?;
        let mut backlog = Vec::new();

        conn.expect("SM_KEY", STEP, |_, p| matches!(p, ServerPacket::Key { .. }).then_some(()), |i| backlog.push(i.clone()))
            .await?;
        conn.send(cm::version_check())?;
        conn.send(cm::time_check(conn.ticks.now()))?;
        let version = conn
            .expect(
                "SM_VERSION_CHECK",
                STEP,
                |_, p| match p {
                    ServerPacket::VersionCheck(v) => Some(v.clone()),
                    _ => None,
                },
                |i| backlog.push(i.clone()),
            )
            .await?;
        if version.answer != 0 {
            return Err(ClientError::LoginFailed(format!("SM_VERSION_CHECK answer {}", version.answer)));
        }

        conn.send(cm::l2auth_login_check(&key))?;
        // retail sends CM_MAC_ADDRESS from its frame loop once the traceroute found a hop; the
        // server only authenticates the session when it arrives
        let gateway = [identity.local_ip[0], identity.local_ip[1], identity.local_ip[2], 2];
        conn.send(cm::mac_address(&[gateway], &identity.mac_dashed(), &identity.hdd_serial, identity.local_ip))?;
        let result = conn
            .expect(
                "SM_L2AUTH_LOGIN_CHECK",
                STEP,
                |_, p| match p {
                    ServerPacket::L2AuthLoginCheck { result } => Some(*result),
                    _ => None,
                },
                |i| backlog.push(i.clone()),
            )
            .await?;
        if result != 0 {
            return Err(ClientError::LoginFailed(format!("SM_L2AUTH_LOGIN_CHECK result {result}")));
        }

        let mut session = Self {
            identity,
            key,
            login,
            version,
            characters: Vec::new(),
            conn,
            stage: Stage::CharacterSelection,
            backlog,
        };
        session.refresh_characters().await?;
        Ok(session)
    }

    pub async fn refresh_characters(&mut self) -> Result<()> {
        self.conn.send(cm::character_list(self.key.play_ok2))?;
        let backlog = &mut self.backlog;
        self.characters = self
            .conn
            .expect(
                "SM_CHARACTER_LIST",
                STEP,
                |_, p| match p {
                    ServerPacket::CharacterList { characters, .. } => Some(characters.clone()),
                    _ => None,
                },
                |i| backlog.push(i.clone()),
            )
            .await?;
        debug!(count = self.characters.len(), "character list");
        Ok(())
    }

    pub async fn create_character(&mut self, name: &str, gender: Gender, race: Race, class: StartClass) -> Result<CharacterInfo> {
        self.conn.send(cm::create_character(self.key.account_id, &self.identity.account, name, gender, race, class))?;
        let backlog = &mut self.backlog;
        let (code, character) = self
            .conn
            .expect(
                "SM_CREATE_CHARACTER",
                STEP,
                |_, p| match p {
                    ServerPacket::CreateCharacter { code, character } => Some((*code, character.clone())),
                    _ => None,
                },
                |i| backlog.push(i.clone()),
            )
            .await?;
        match character {
            Some(c) if code == 0 => {
                self.characters.push(c.clone());
                Ok(c)
            }
            _ => Err(ClientError::LoginFailed(format!("SM_CREATE_CHARACTER code {code}"))),
        }
    }

    /// CM_ENTER_WORLD → SM_PLAYER_SPAWN → (map load) → CM_LEVEL_READY. Returns the spawn.
    pub async fn enter_world(&mut self, object_id: u32, map_load: Duration) -> Result<(u32, Position)> {
        self.conn.send(cm::enter_world(object_id))?;
        let backlog = &mut self.backlog;
        let spawn = self
            .conn
            .expect(
                "SM_PLAYER_SPAWN",
                STEP,
                |_, p| match p {
                    ServerPacket::PlayerSpawn { world_id, position, .. } => Some(Ok((*world_id, *position))),
                    // refused (TODO 34.22): fail now, not with a timeout 30 s later
                    ServerPacket::EnterWorldCheck { msg } if *msg != 0 => Some(Err(*msg)),
                    _ => None,
                },
                |i| backlog.push(i.clone()),
            )
            .await?
            .map_err(|msg| ClientError::LoginFailed(format!("entering the world refused (SM_ENTER_WORLD_CHECK {msg})")))?;
        tokio::time::sleep(map_load).await;
        self.conn.send(cm::level_ready())?;
        self.conn.entered_world();
        self.stage = Stage::InWorld;
        info!(account = %self.identity.account, world = spawn.0, position = ?spawn.1, "entered world");
        Ok(spawn)
    }

    /// Next server packet (backlog first).
    pub async fn next_packet(&mut self) -> Result<Incoming> {
        if !self.backlog.is_empty() {
            return Ok(self.backlog.remove(0));
        }
        self.conn.recv().await
    }

    pub fn send(&self, body: Vec<u8>) -> Result<()> {
        // (to check our speed against the server's: RUST_LOG=…,aion_client::session=trace)
        if tracing::enabled!(tracing::Level::TRACE) && aion_proto::game::client_packet_index(&body) == Some(aion_proto::game::opcodes::cm::MOVE) && body.len() >= 19 {
            let at = |i: usize| f32::from_le_bytes([body[i], body[i + 1], body[i + 2], body[i + 3]]);
            tracing::trace!(x = at(5), y = at(9), z = at(13), kind = body[18], "move sent");
        }
        self.conn.send(body)
    }

    /// Retail logout: CM_MAY_QUIT, wait out the 10 s countdown, CM_QUIT.
    pub async fn quit(&mut self, stay_connected: bool) -> Result<()> {
        self.conn.send(cm::may_quit())?;
        tokio::time::sleep(Duration::from_secs(11)).await;
        self.conn.send(cm::quit(stay_connected))?;
        if stay_connected {
            self.stage = Stage::CharacterSelection;
        } else {
            tokio::time::sleep(Duration::from_millis(500)).await;
            self.conn.close();
        }
        Ok(())
    }
}
