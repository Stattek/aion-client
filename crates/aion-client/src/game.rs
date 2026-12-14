//! Game-server connection: framing, crypto and the timers retail runs on its own.
//!
//! Two background tasks per connection:
//! - reader: frames → decrypt → `Incoming`; the first packet (SM_KEY) is plain and also keys
//!   the send cipher through the control channel (so the key is installed before any reply).
//! - writer: owns the send cipher and runs CM_PING (180 s), CM_PLAYER_LISTENER (300 s, in world),
//!   the in-world CM_TIME_CHECK schedule and the 300 s server-silence watchdog
//!   (`Net_KeepAliveUpdate` 0x1004dcd0, `CXGame_Update` 0x1006d48a).

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aion_proto::crypto::GameCrypt;
use aion_proto::game::opcodes::{sm, sm_name};
use aion_proto::game::sm::ServerPacket;
use aion_proto::game::{cm, split_server_packet};
use tokio::io::AsyncWriteExt;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::{interval_at, sleep, timeout, MissedTickBehavior};
use tracing::{debug, trace, warn};

use crate::error::{ClientError, Result};
use crate::frame::read_frame;

pub const PING_INTERVAL: Duration = Duration::from_secs(180);
pub const LISTENER_INTERVAL: Duration = Duration::from_secs(300);
pub const SILENCE_TIMEOUT: Duration = Duration::from_millis(300_010);

/// A decrypted server packet.
#[derive(Debug, Clone)]
pub struct Incoming {
    pub index: u16,
    pub payload: Vec<u8>,
}

impl Incoming {
    pub fn decode(&self) -> Result<ServerPacket> {
        Ok(ServerPacket::decode(self.index, &self.payload)?)
    }

    pub fn name(&self) -> &'static str {
        sm_name(self.index).unwrap_or("SM_?")
    }
}

#[derive(Debug)]
enum Control {
    SetKey(u32),
    Send(Vec<u8>),
    EnteredWorld,
    Close,
}

/// Millisecond tick counter shared by a session (stands in for GetTickCount).
#[derive(Debug, Clone)]
pub struct Ticks {
    start: Instant,
    offset: u32,
}

impl Ticks {
    pub fn new() -> Self {
        Self { start: Instant::now(), offset: rand::random::<u32>() % 50_000_000 + 1_000_000 }
    }

    pub fn now(&self) -> u32 {
        self.offset.wrapping_add(self.start.elapsed().as_millis() as u32)
    }
}

impl Default for Ticks {
    fn default() -> Self {
        Self::new()
    }
}

pub struct GameConn {
    ctrl: mpsc::UnboundedSender<Control>,
    inc: mpsc::Receiver<Incoming>,
    pub ticks: Ticks,
    last_recv_ms: Arc<AtomicU64>,
}

impl GameConn {
    pub async fn connect(addr: SocketAddr) -> Result<Self> {
        let stream = timeout(Duration::from_secs(20), TcpStream::connect(addr))
            .await
            .map_err(|_| ClientError::Timeout("game server connect"))??;
        stream.set_nodelay(true)?;
        let (rd, wr) = stream.into_split();
        let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel();
        let (inc_tx, inc_rx) = mpsc::channel(1024);
        let ticks = Ticks::new();
        let last_recv_ms = Arc::new(AtomicU64::new(0));
        tokio::spawn(reader_task(rd, ctrl_tx.clone(), inc_tx, last_recv_ms.clone()));
        tokio::spawn(writer_task(wr, ctrl_rx, ticks.clone()));
        Ok(Self { ctrl: ctrl_tx, inc: inc_rx, ticks, last_recv_ms })
    }

    pub fn send(&self, body: Vec<u8>) -> Result<()> {
        self.ctrl.send(Control::Send(body)).map_err(|_| ClientError::Closed)
    }

    /// Starts the in-world timers (listener, time-check schedule).
    pub fn entered_world(&self) {
        let _ = self.ctrl.send(Control::EnteredWorld);
    }

    pub fn close(&self) {
        let _ = self.ctrl.send(Control::Close);
    }

    pub async fn recv(&mut self) -> Result<Incoming> {
        self.inc.recv().await.ok_or(ClientError::Closed)
    }

    pub fn try_recv(&mut self) -> Option<Incoming> {
        self.inc.try_recv().ok()
    }

    /// Waits for a packet `f` accepts, handing every other packet to `other`.
    pub async fn expect<T>(
        &mut self,
        what: &'static str,
        wait: Duration,
        mut f: impl FnMut(&Incoming, &ServerPacket) -> Option<T>,
        mut other: impl FnMut(&Incoming),
    ) -> Result<T> {
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let inc = timeout(left, self.recv()).await.map_err(|_| ClientError::Timeout(what))??;
            // a packet we can't read isn't the one we wait for: the play loop only logs those, and
            // one (an empty SM_QUEST_ACTION) failed the whole login step (TODO 34.21)
            let packet = match inc.decode() {
                Ok(packet) => packet,
                Err(e) => {
                    tracing::debug!(what, "undecodable packet while waiting: {e}");
                    other(&inc);
                    continue;
                }
            };
            if let Some(t) = f(&inc, &packet) {
                return Ok(t);
            }
            other(&inc);
        }
    }

    /// Milliseconds since the last packet from the server (0 before the first one).
    pub fn ms_since_last_packet(&self) -> u64 {
        let last = self.last_recv_ms.load(Ordering::Relaxed);
        if last == 0 {
            0
        } else {
            now_ms().saturating_sub(last)
        }
    }
}

impl Drop for GameConn {
    fn drop(&mut self) {
        let _ = self.ctrl.send(Control::Close);
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

async fn reader_task(
    mut rd: OwnedReadHalf,
    ctrl: mpsc::UnboundedSender<Control>,
    inc: mpsc::Sender<Incoming>,
    last_recv_ms: Arc<AtomicU64>,
) {
    let mut crypt: Option<GameCrypt> = None;
    loop {
        let mut body = match read_frame(&mut rd).await {
            Ok(b) => b,
            Err(e) => {
                debug!("game reader stopped: {e}");
                let _ = ctrl.send(Control::Close);
                return;
            }
        };
        last_recv_ms.store(now_ms(), Ordering::Relaxed);
        if let Some(c) = crypt.as_mut() {
            c.decrypt(&mut body);
        }
        let (index, payload) = match split_server_packet(&body) {
            Ok(v) => v,
            Err(e) => {
                warn!("dropping undecodable game packet: {e}");
                continue;
            }
        };
        if crypt.is_none() {
            if index != sm::KEY || payload.len() < 4 {
                warn!(index, "first game packet is not SM_KEY");
                let _ = ctrl.send(Control::Close);
                return;
            }
            let value = u32::from_le_bytes(payload[..4].try_into().unwrap());
            crypt = Some(GameCrypt::from_sm_key(value));
            let _ = ctrl.send(Control::SetKey(value));
        }
        trace!(index, name = sm_name(index).unwrap_or("?"), len = payload.len(), "game recv");
        if inc.send(Incoming { index, payload: payload.to_vec() }).await.is_err() {
            let _ = ctrl.send(Control::Close);
            return;
        }
    }
}

async fn writer_task(mut wr: OwnedWriteHalf, mut ctrl: mpsc::UnboundedReceiver<Control>, ticks: Ticks) {
    let mut crypt: Option<GameCrypt> = None;
    let start = tokio::time::Instant::now();
    let mut ping = interval_at(start + PING_INTERVAL, PING_INTERVAL);
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut listener = interval_at(start + LISTENER_INTERVAL, LISTENER_INTERVAL);
    listener.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut in_world = false;
    // in-world CM_TIME_CHECK schedule: 6 sends >= 1 s apart, then 4 sends >= 15 s apart
    let mut time_checks_left = 0u32;
    let time_check = sleep(Duration::from_secs(3600 * 24 * 365));
    tokio::pin!(time_check);

    loop {
        let body = tokio::select! {
            c = ctrl.recv() => match c {
                Some(Control::SetKey(v)) => { crypt = Some(GameCrypt::from_sm_key(v)); continue; }
                Some(Control::Send(b)) => b,
                Some(Control::EnteredWorld) => {
                    if !in_world {
                        in_world = true;
                        listener.reset();
                        time_checks_left = 10;
                        time_check.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(1000));
                    }
                    continue;
                }
                Some(Control::Close) | None => break,
            },
            _ = ping.tick() => cm::ping(0),
            _ = listener.tick(), if in_world => cm::player_listener(),
            _ = &mut time_check, if time_checks_left > 0 => {
                time_checks_left -= 1;
                let gap = if time_checks_left > 4 { 1_000 } else { 15_000 };
                time_check.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(gap));
                cm::time_check(ticks.now())
            }
        };
        let Some(c) = crypt.as_mut() else {
            warn!("dropping client packet sent before SM_KEY");
            continue;
        };
        if let Err(e) = write_encrypted(&mut wr, c, body).await {
            debug!("game writer stopped: {e}");
            break;
        }
    }
    let _ = wr.shutdown().await;
}

async fn write_encrypted(wr: &mut OwnedWriteHalf, crypt: &mut GameCrypt, mut body: Vec<u8>) -> std::io::Result<()> {
    trace!(index = aion_proto::game::client_packet_index(&body), len = body.len(), "game send");
    crypt.encrypt(&mut body);
    let mut out = Vec::with_capacity(body.len() + 2);
    out.extend_from_slice(&((body.len() + 2) as u16).to_le_bytes());
    out.extend_from_slice(&body);
    wr.write_all(&out).await
}
