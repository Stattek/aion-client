//! A small HTTP/1.1 GET for the status API on this machine (one request per connection), and the
//! poller thread that keeps the latest data.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aion_botview::{BotDetail, BotSummary, DeathsView, ProcessView, TerrainView, TimeView};
use anyhow::{anyhow, bail, Context, Result};
use serde::de::DeserializeOwned;

use crate::world::{Fallen, Terrain};

const TIMEOUT: Duration = Duration::from_secs(2);
/// A map's land may have to be drawn first, after the ones asked for before it.
const TERRAIN_TIMEOUT: Duration = Duration::from_secs(30);
const NOT_FOUND: &str = "HTTP 404";

/// `GET path` from `addr`: the body of a 200 response.
pub fn get(addr: &str, path: &str, timeout: Duration) -> Result<Vec<u8>> {
    // every address the name gives, in turn: `localhost` is `::1` first, the API on 127.0.0.1
    // (TODO 34.36)
    let mut last = None;
    let mut conn = None;
    for sock in addr.to_socket_addrs()? {
        match TcpStream::connect_timeout(&sock, TIMEOUT) {
            Ok(c) => {
                conn = Some(c);
                break;
            }
            Err(e) => last = Some(e),
        }
    }
    let mut c = match (conn, last) {
        (Some(c), _) => c,
        (None, Some(e)) => return Err(e.into()),
        (None, None) => bail!("{addr}: no address"),
    };
    c.set_read_timeout(Some(timeout))?;
    c.set_write_timeout(Some(TIMEOUT))?;
    write!(c, "GET {path} HTTP/1.1\r\nHost: {addr}\r\nAccept: application/json\r\nConnection: close\r\n\r\n")?;
    let mut raw = Vec::new();
    c.read_to_end(&mut raw)?;
    parse_response(&raw)
}

fn parse_response(raw: &[u8]) -> Result<Vec<u8>> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| anyhow!("no HTTP header"))?;
    let head = std::str::from_utf8(&raw[..split]).context("HTTP header")?;
    let body = &raw[split + 4..];
    let status: u16 = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or_else(|| anyhow!("bad status line"))?;
    if status != 200 {
        bail!("HTTP {status}");
    }
    let chunked = head.lines().any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    if !chunked {
        return Ok(body.to_vec());
    }
    let mut out = Vec::new();
    let mut rest = body;
    loop {
        let eol = rest.windows(2).position(|w| w == b"\r\n").ok_or_else(|| anyhow!("bad chunk"))?;
        let size = usize::from_str_radix(std::str::from_utf8(&rest[..eol])?.split(';').next().unwrap_or("").trim(), 16)?;
        rest = &rest[eol + 2..];
        if size == 0 {
            return Ok(out);
        }
        if rest.len() < size {
            bail!("short chunk");
        }
        out.extend_from_slice(&rest[..size]);
        rest = rest.get(size + 2..).unwrap_or(&[]);
    }
}

fn get_json<T: DeserializeOwned>(addr: &str, path: &str) -> Result<T> {
    get_json_within(addr, path, TIMEOUT)
}

fn get_json_within<T: DeserializeOwned>(addr: &str, path: &str, timeout: Duration) -> Result<T> {
    let body = get(addr, path, timeout)?;
    serde_json::from_slice(&body).with_context(|| format!("{path}: JSON"))
}

/// The latest data from the API.
#[derive(Debug, Default)]
pub struct Snapshot {
    pub bots: Vec<BotSummary>,
    pub process: Option<ProcessView>,
    pub time: Option<TimeView>,
    pub detail: Option<BotDetail>,
    /// The run's deaths (`None`: an aion-bot that doesn't tell them).
    pub deaths: Option<Vec<Fallen>>,
    /// The land of the maps looked at (`None`: aion-bot has no picture of it).
    pub terrain: HashMap<u32, Option<Terrain>>,
    /// The last poll's error (the data above is from before it).
    pub error: Option<String>,
    pub fetched_at: Option<Instant>,
}

/// What the screen wants polled.
#[derive(Debug, Default)]
pub struct Wants {
    /// The bot whose detail to fetch (`u32::MAX`: none).
    pub selected: AtomicU32,
    pub time: AtomicBool,
    /// The map whose land to fetch, once (0: none).
    pub map: AtomicU32,
}

/// Adds what came after the deaths known. False when it is another run: ask again from the start.
fn add_deaths(s: &mut Snapshot, last_uptime: &mut f64, v: DeathsView, now: Instant) -> bool {
    let new_run = v.uptime_s < *last_uptime;
    *last_uptime = v.uptime_s;
    if new_run {
        s.deaths = Some(Vec::new());
        // (perhaps with navmeshes this time)
        s.terrain.retain(|_, t| t.is_some());
        return false;
    }
    s.deaths.get_or_insert_default().extend(v.deaths.into_iter().map(|d| Fallen::new(d.clone(), v.uptime_s - d.at_s, now)));
    true
}

/// Polls every `every` on its own thread until the process ends. A message on the returned channel
/// has what `wants` now asks for fetched at once.
pub fn spawn_poller(addr: String, every: Duration, wants: Arc<Wants>, snap: Arc<Mutex<Snapshot>>) -> Sender<()> {
    let (wake, woken) = channel();
    std::thread::spawn(move || {
        let set = |f: &dyn Fn(&mut Snapshot)| f(&mut snap.lock().unwrap_or_else(|e| e.into_inner()));
        let detail = || match wants.selected.load(Relaxed) {
            u32::MAX => None,
            selected => get_json::<BotDetail>(&addr, &format!("/api/bots/{selected}")).ok(),
        };
        let asked = Arc::new(Mutex::new(HashSet::new()));
        // on a thread of its own: the first look at a map takes a moment
        let terrain = || {
            let map = wants.map.load(Relaxed);
            let known = snap.lock().unwrap_or_else(|e| e.into_inner()).terrain.contains_key(&map);
            if map == 0 || known || !asked.lock().unwrap_or_else(|e| e.into_inner()).insert(map) {
                return;
            }
            let (addr, snap, asked) = (addr.clone(), snap.clone(), asked.clone());
            std::thread::spawn(move || {
                let got = match get_json_within::<TerrainView>(&addr, &format!("/api/terrain/{map}"), TERRAIN_TIMEOUT) {
                    Ok(t) => Some(Terrain::new(t)),
                    Err(e) if e.to_string() == NOT_FOUND => Some(None),
                    // (asked again at the next poll)
                    Err(_) => None,
                };
                if let Some(t) = got {
                    snap.lock().unwrap_or_else(|e| e.into_inner()).terrain.insert(map, t);
                }
                asked.lock().unwrap_or_else(|e| e.into_inner()).remove(&map);
            });
        };
        let mut last_uptime = 0.0;
        loop {
            let next = Instant::now() + every;
            // each part kept as it comes: one endpoint failing doesn't freeze the bot list (TODO 34.36)
            let result = (|| -> Result<()> {
                let bots: Vec<BotSummary> = get_json(&addr, "/api/bots")?;
                let detail = detail();
                set(&|s| {
                    s.bots.clone_from(&bots);
                    s.detail.clone_from(&detail);
                    s.fetched_at = Some(Instant::now());
                });
                loop {
                    let known = snap.lock().unwrap_or_else(|e| e.into_inner()).deaths.as_ref().map_or(0, Vec::len);
                    match get_json::<DeathsView>(&addr, &format!("/api/deaths/{known}")) {
                        Ok(v) => {
                            if add_deaths(&mut snap.lock().unwrap_or_else(|e| e.into_inner()), &mut last_uptime, v, Instant::now()) {
                                break;
                            }
                        }
                        Err(e) => {
                            if e.to_string() == NOT_FOUND {
                                set(&|s| s.deaths = None);
                            }
                            break;
                        }
                    }
                }
                terrain();
                let process: ProcessView = get_json(&addr, "/api/process")?;
                set(&|s| s.process = Some(process.clone()));
                if wants.time.load(Relaxed) {
                    let time = get_json::<TimeView>(&addr, "/api/time")?;
                    set(&|s| s.time = Some(time.clone()));
                }
                set(&|s| s.error = None);
                Ok(())
            })();
            if let Err(e) = result {
                set(&|s| s.error = Some(format!("{addr}: {e}")));
            }
            loop {
                match woken.recv_timeout(next.saturating_duration_since(Instant::now())) {
                    Ok(()) => {
                        // (several key presses: only where they ended)
                        while woken.try_recv().is_ok() {}
                        terrain();
                        if let Some(d) = detail() {
                            set(&|s| s.detail = Some(d.clone()));
                        }
                        if wants.time.load(Relaxed) {
                            if let Ok(t) = get_json::<TimeView>(&addr, "/api/time") {
                                set(&|s| s.time = Some(t.clone()));
                            }
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        }
    });
    wake
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deaths add up over polls; a new run starts over; only what just happened is fresh.
    #[test]
    fn deaths_add_up() {
        let (mut s, mut last, now) = (Snapshot::default(), 0.0, Instant::now());
        let d = |at_s| aion_botview::DeathView { at_s, ..Default::default() };
        assert!(add_deaths(&mut s, &mut last, DeathsView { uptime_s: 100.0, deaths: vec![d(10.0), d(99.5)] }, now));
        assert!(add_deaths(&mut s, &mut last, DeathsView { uptime_s: 101.0, deaths: vec![d(100.2)] }, now));
        let fresh: Vec<bool> = s.deaths.as_ref().unwrap().iter().map(|f| f.fresh.is_some()).collect();
        assert_eq!(fresh, [false, true, true]);
        s.terrain.insert(1, None);
        assert!(!add_deaths(&mut s, &mut last, DeathsView { uptime_s: 3.0, deaths: vec![] }, now));
        assert!(s.deaths.as_ref().unwrap().is_empty() && s.terrain.is_empty());
        assert!(add_deaths(&mut s, &mut last, DeathsView { uptime_s: 3.1, deaths: vec![d(2.0)] }, now));
    }

    #[test]
    fn responses() {
        assert_eq!(parse_response(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n[]").unwrap(), b"[]");
        assert!(parse_response(b"HTTP/1.1 404 Not Found\r\n\r\n").unwrap_err().to_string().contains("404"));
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n[1,\r\n2\r\n2]\r\n0\r\n\r\n";
        assert_eq!(parse_response(chunked).unwrap(), b"[1,2]");
    }
}
