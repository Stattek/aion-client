//! The status API (`--api 127.0.0.1:7878`): read-only JSON for `aion-botctl` (types in
//! `aion-botview`). Plain HTTP, meant for this machine; handlers only copy from the board.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use aion_botview::{BotDetail, BotSummary, DeathsView, ProcessView, TerrainView, TimeView};
use aion_nav::NavRegistry;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};

use crate::stats::Stats;
use crate::status::StatusBoard;

#[derive(Clone)]
struct Api {
    board: &'static StatusBoard,
    stats: Arc<Stats>,
    nav: Option<Arc<NavRegistry>>,
    /// The maps drawn so far, as JSON (`None`: no navmesh). Held while one is drawn: one at a time.
    terrain: Arc<Mutex<HashMap<u32, Option<Bytes>>>>,
}

/// The most cells a terrain picture has either way: 6 m each on most maps.
const TERRAIN_CELLS: u32 = 512;

fn router(board: &'static StatusBoard, stats: Arc<Stats>, nav: Option<Arc<NavRegistry>>) -> Router {
    Router::new()
        .route("/api/bots", get(bots))
        .route("/api/bots/{index}", get(bot))
        .route("/api/process", get(process))
        .route("/api/time", get(time))
        .route("/api/deaths/{from}", get(deaths))
        .route("/api/terrain/{map}", get(terrain))
        .with_state(Api { board, stats, nav, terrain: Arc::default() })
}

async fn bots(State(api): State<Api>) -> Json<Vec<BotSummary>> {
    Json(api.board.summaries())
}

async fn bot(State(api): State<Api>, Path(index): Path<u32>) -> Result<Json<BotDetail>, StatusCode> {
    api.board.detail(index).map(Json).ok_or(StatusCode::NOT_FOUND)
}

async fn process(State(api): State<Api>) -> Json<ProcessView> {
    Json(ProcessView {
        uptime_s: api.board.started.elapsed().as_secs(),
        rss_mb: crate::rss_mb(),
        bots: api.board.len() as u32,
        in_world: api.stats.in_world.load(std::sync::atomic::Ordering::Relaxed),
        counters: api.stats.counters().into_iter().map(|(n, v)| (n.to_string(), v)).collect(),
    })
}

async fn time(State(api): State<Api>) -> Json<TimeView> {
    Json(api.board.times())
}

async fn deaths(State(api): State<Api>, Path(from): Path<usize>) -> Json<DeathsView> {
    Json(api.board.deaths(from))
}

/// Drawn on first use, away from the bots' threads, and kept.
async fn terrain(State(api): State<Api>, Path(map): Path<u32>) -> Result<impl IntoResponse, StatusCode> {
    let drawn = tokio::task::spawn_blocking(move || {
        let mut known = api.terrain.lock().unwrap_or_else(|e| e.into_inner());
        let draw = || serde_json::to_vec(&terrain_view(map, &api.nav.as_ref()?.terrain(map, TERRAIN_CELLS)?)).ok().map(Bytes::from);
        known.entry(map).or_insert_with(draw).clone()
    });
    let body = drawn.await.ok().flatten().ok_or(StatusCode::NOT_FOUND)?;
    Ok(([(header::CONTENT_TYPE, "application/json")], body))
}

fn terrain_view(map_id: u32, t: &aion_nav::Terrain) -> TerrainView {
    let heights = t.heights.iter().map(|h| if *h == 0 { ' ' } else { (b'a' + h - 1).min(TerrainView::TOP) as char }).collect();
    TerrainView { map_id, origin: t.origin, cell: t.cell, rows: t.rows, cols: t.cols, heights }
}

/// The API's threads besides its own: the one that draws a map, and one to spare.
pub const BLOCKING_THREADS: usize = 2;

/// Serves on a thread of its own for as long as the process runs: `make watch` gets its answers however busy the
/// bots keep theirs (2026-12-31: none for a minute).
pub fn spawn(addr: String, board: &'static StatusBoard, stats: Arc<Stats>, nav: Option<Arc<NavRegistry>>) -> std::io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().max_blocking_threads(BLOCKING_THREADS).enable_all().build()?;
    std::thread::Builder::new().name("status-api".into()).spawn(move || {
        if let Err(e) = runtime.block_on(serve(&addr, board, stats, nav)) {
            tracing::error!("status API stopped: {e}");
        }
    })?;
    Ok(())
}

/// Binds `addr` and serves.
async fn serve(addr: &str, board: &'static StatusBoard, stats: Arc<Stats>, nav: Option<Arc<NavRegistry>>) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await.map_err(|e| anyhow::anyhow!("--api {addr}: {e}"))?;
    tracing::info!(addr = %listener.local_addr()?, "status API listening");
    axum::serve(listener, router(board, stats, nav)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aion_botview::{Activity, Motion};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn get(addr: std::net::SocketAddr, path: &str) -> (u16, String) {
        let mut c = tokio::net::TcpStream::connect(addr).await.unwrap();
        c.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        let mut out = String::new();
        c.read_to_string(&mut out).await.unwrap();
        let status = out[9..12].parse().unwrap();
        let body = out.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
        (status, body)
    }

    #[tokio::test]
    async fn serves_the_board() {
        let board: &'static StatusBoard = Box::leak(Box::default());
        board.connecting(400, "bot0400");
        let mut d = BotDetail::default();
        d.summary.name = "Botpk".into();
        d.summary.activity = Activity::Quest;
        d.summary.motion = Motion::Walking;
        board.publish(400, d);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router(board, Arc::new(Stats::default()), None)).await });

        let (status, body) = get(addr, "/api/bots").await;
        assert_eq!(status, 200);
        let bots: Vec<BotSummary> = serde_json::from_str(&body).unwrap();
        assert_eq!((bots.len(), bots[0].name.as_str(), bots[0].account.as_str()), (1, "Botpk", "bot0400"));
        let (status, body) = get(addr, "/api/bots/400").await;
        assert_eq!(status, 200);
        let d: BotDetail = serde_json::from_str(&body).unwrap();
        assert_eq!(d.summary.activity, Activity::Quest);
        assert_eq!(get(addr, "/api/bots/401").await.0, 404);
        let (_, body) = get(addr, "/api/process").await;
        let p: ProcessView = serde_json::from_str(&body).unwrap();
        assert_eq!(p.bots, 1);
        assert!(p.counters.iter().any(|(n, _)| n == "kills"));
        let (_, body) = get(addr, "/api/time").await;
        let t: TimeView = serde_json::from_str(&body).unwrap();
        assert_eq!(t.bots[0].index, 400);
        board.note_death(aion_botview::DeathView { index: 400, ..Default::default() });
        let (_, body) = get(addr, "/api/deaths/0").await;
        let d: DeathsView = serde_json::from_str(&body).unwrap();
        assert_eq!(d.deaths.len(), 1);
        assert_eq!(get(addr, "/api/terrain/210020000").await.0, 404, "no navmeshes here");
    }

    /// The bots' threads all taken, as on 2026-12-31: the API answers all the same.
    #[test]
    fn answers_while_the_bots_are_busy() {
        use std::io::{Read, Write};
        use std::time::{Duration, Instant};
        let board: &'static StatusBoard = Box::leak(Box::default());
        // (a port that was free just now)
        let addr = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let bots = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        bots.block_on(async { spawn(addr.to_string(), board, Arc::new(Stats::default()), None) }).unwrap();
        let busy: Vec<_> = (0..4).map(|_| bots.spawn(async { std::thread::sleep(Duration::from_secs(2)) })).collect();
        let asked = Instant::now();
        let mut c = loop {
            match std::net::TcpStream::connect(addr) {
                Ok(c) => break c,
                Err(e) => assert!(asked.elapsed() < Duration::from_secs(1), "{e}"),
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        c.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        c.write_all(b"GET /api/bots HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
        let mut out = String::new();
        c.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        assert!(busy.iter().any(|b| !b.is_finished()), "the bots were done before");
    }

    /// A map with a navmesh, though no bot has been there; asked twice.
    #[tokio::test]
    async fn serves_the_land() {
        use aion_nav::{BuildParams, NavFile, TileGrid, TileMesh};
        let dir = std::env::temp_dir().join(format!("aion-bot-api-{}", std::process::id()));
        let tile = TileMesh { vertices: vec![[0.0, 0.0, 5.0], [10.0, 0.0, 5.0], [10.0, 10.0, 5.0]], polygons: vec![vec![0, 1, 2]], ..Default::default() };
        let grid = TileGrid { origin: [0.0, 0.0], tile_size: 10.0, tiles_x: 1, tiles_y: 1 };
        NavFile::new(7, BuildParams::default(), grid, &[((0, 0), tile)]).write(&dir).unwrap();
        let board: &'static StatusBoard = Box::leak(Box::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let nav = Some(Arc::new(NavRegistry::new(dir.clone())));
        tokio::spawn(async move { axum::serve(listener, router(board, Arc::new(Stats::default()), nav)).await });
        for _ in 0..2 {
            let (status, body) = get(addr, "/api/terrain/7").await;
            let t: TerrainView = serde_json::from_str(&body).unwrap();
            assert_eq!((status, t.rows, t.cols, t.heights.len()), (200, 10, 10, 100));
            assert!(t.heights.contains('a') && t.heights.contains(' '), "half of it: {}", t.heights);
        }
        assert_eq!(get(addr, "/api/terrain/8").await.0, 404);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn heights_as_letters() {
        let t = aion_nav::Terrain { origin: [1.0, 2.0], cell: 6.0, rows: 1, cols: 3, heights: vec![0, 1, aion_nav::raster::LEVELS] };
        assert_eq!(terrain_view(7, &t).heights, " at");
    }
}
