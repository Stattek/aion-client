//! Login-server session: SM_INIT → CM_AUTH_GG → CM_LOGIN → CM_SERVER_LIST → CM_PLAY → SM_PLAY_OK.

use std::time::Duration;

use aion_proto::crypto::login::decrypt_init;
use aion_proto::crypto::LoginCrypt;
use aion_proto::login::{self as lp, LoginExtras, LoginServerPacket, ServerInfo, SessionKey, PROTOCOL_REVISION};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tracing::debug;

use crate::error::{ClientError, Result};
use crate::frame::{read_frame, write_frame};
use crate::identity::Identity;

const STEP_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone)]
pub struct LoginResult {
    pub key: SessionKey,
    pub server: ServerInfo,
    pub servers: Vec<ServerInfo>,
}

struct LoginConn<S> {
    stream: S,
    crypt: Option<LoginCrypt>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> LoginConn<S> {
    async fn recv(&mut self, what: &'static str) -> Result<LoginServerPacket> {
        let mut body = timeout(STEP_TIMEOUT, read_frame(&mut self.stream)).await.map_err(|_| ClientError::Timeout(what))??;
        match &self.crypt {
            Some(crypt) => crypt.decrypt(&mut body)?,
            None => decrypt_init(&mut body)?,
        }
        let packet = LoginServerPacket::decode(&body)?;
        debug!(?packet, "login recv");
        Ok(packet)
    }

    async fn send(&mut self, body: Vec<u8>) -> Result<()> {
        let crypt = self.crypt.as_ref().expect("session key set after SM_INIT");
        write_frame(&mut self.stream, &crypt.encrypt(&body)).await
    }
}

fn fail(packet: LoginServerPacket, step: &str) -> ClientError {
    match packet {
        LoginServerPacket::LoginFail { reason } => ClientError::LoginFailed(format!("SM_LOGIN_FAIL reason {reason} at {step}")),
        LoginServerPacket::PlayFail { reason } => ClientError::LoginFailed(format!("SM_PLAY_FAIL reason {reason}")),
        LoginServerPacket::AccountKick { reason } => ClientError::LoginFailed(format!("SM_ACCOUNT_KICK reason {reason}")),
        other => ClientError::Unexpected(format!("{other:?} at {step}")),
    }
}

/// Logs in and requests play on `server_id` (or the first online server when `None`).
pub async fn login(addr: &str, id: &Identity, server_id: Option<u8>) -> Result<LoginResult> {
    let stream = timeout(STEP_TIMEOUT, TcpStream::connect(addr)).await.map_err(|_| ClientError::Timeout("login connect"))??;
    stream.set_nodelay(true)?;
    let mut conn = LoginConn { stream, crypt: None };

    let init = match conn.recv("SM_INIT").await? {
        LoginServerPacket::Init(init) => init,
        other => return Err(fail(other, "SM_INIT")),
    };
    if init.protocol != PROTOCOL_REVISION {
        return Err(ClientError::Unexpected(format!("login protocol {:#x}", init.protocol)));
    }
    conn.crypt = Some(LoginCrypt::new(&init.blowfish_key));

    conn.send(lp::cm_auth_gg(init.session_id)).await?;
    match conn.recv("SM_AUTH_GG").await? {
        LoginServerPacket::AuthGg => {}
        other => return Err(fail(other, "SM_AUTH_GG")),
    }

    let extras = LoginExtras {
        package_id: 0,
        open_client_windows: 0,
        pc_info_md5: lp::pc_info_md5(&id.mac_hex12(), &id.hdd_serial),
    };
    conn.send(lp::cm_login(&init.rsa, init.session_id, &id.account, &id.password, &extras)?).await?;
    let (account_id, login_ok) = match conn.recv("SM_LOGIN_OK").await? {
        LoginServerPacket::LoginOk { account_id, login_ok } => (account_id, login_ok),
        other => return Err(fail(other, "SM_LOGIN_OK")),
    };

    conn.send(lp::cm_server_list(account_id, login_ok)).await?;
    let (servers, last_server) = match conn.recv("SM_SERVER_LIST").await? {
        LoginServerPacket::ServerList { servers, last_server, .. } => (servers, last_server),
        other => return Err(fail(other, "SM_SERVER_LIST")),
    };
    let server = match server_id {
        Some(sid) => servers.iter().find(|s| s.id == sid),
        None => servers.iter().find(|s| s.online && s.id == last_server).or_else(|| servers.iter().find(|s| s.online)),
    }
    .cloned()
    .ok_or_else(|| ClientError::LoginFailed(format!("no usable game server in {servers:?}")))?;

    conn.send(lp::cm_play(account_id, login_ok, server.id)).await?;
    let (play_ok1, play_ok2) = match conn.recv("SM_PLAY_OK").await? {
        LoginServerPacket::PlayOk { play_ok1, play_ok2, .. } => (play_ok1, play_ok2),
        other => return Err(fail(other, "SM_PLAY_OK")),
    };
    Ok(LoginResult { key: SessionKey { account_id, login_ok, play_ok1, play_ok2 }, server, servers })
}
