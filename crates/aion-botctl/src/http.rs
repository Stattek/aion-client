//! A small HTTP/1.1 GET for the status API on this machine (one request per connection), and the
//! poller thread that keeps the latest data.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aion_botview::{BotDetail, BotSummary, ProcessView, TimeView};
use anyhow::{anyhow, bail, Context, Result};
use serde::de::DeserializeOwned;

const TIMEOUT: Duration = Duration::from_secs(2);

/// `GET path` from `addr`: the body of a 200 response.
pub fn get(addr: &str, path: &str) -> Result<Vec<u8>> {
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
    c.set_read_timeout(Some(TIMEOUT))?;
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
    let body = get(addr, path)?;
    serde_json::from_slice(&body).with_context(|| format!("{path}: JSON"))
}

/// The latest data from the API.
#[derive(Debug, Default)]
pub struct Snapshot {
    pub bots: Vec<BotSummary>,
    pub process: Option<ProcessView>,
    pub time: Option<TimeView>,
    pub detail: Option<BotDetail>,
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

    #[test]
    fn responses() {
        assert_eq!(parse_response(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n[]").unwrap(), b"[]");
        assert!(parse_response(b"HTTP/1.1 404 Not Found\r\n\r\n").unwrap_err().to_string().contains("404"));
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n[1,\r\n2\r\n2]\r\n0\r\n\r\n";
        assert_eq!(parse_response(chunked).unwrap(), b"[1,2]");
    }
}
