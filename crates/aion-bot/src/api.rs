//! The status API (`--api 127.0.0.1:7878`): read-only JSON for `aion-botctl` (types in
//! `aion-botview`). Plain HTTP, meant for this machine; handlers only copy from the board.

use std::sync::Arc;

use aion_botview::{BotDetail, BotSummary, ProcessView, TimeView};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};

use crate::stats::Stats;
use crate::status::StatusBoard;

#[derive(Clone)]
struct Api {
    board: &'static StatusBoard,
    stats: Arc<Stats>,
}

fn router(board: &'static StatusBoard, stats: Arc<Stats>) -> Router {
    Router::new()
        .route("/api/bots", get(bots))
        .route("/api/bots/{index}", get(bot))
        .route("/api/process", get(process))
        .route("/api/time", get(time))
        .with_state(Api { board, stats })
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

/// Binds `addr` and serves until the task is aborted.
pub async fn serve(addr: &str, board: &'static StatusBoard, stats: Arc<Stats>) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await.map_err(|e| anyhow::anyhow!("--api {addr}: {e}"))?;
    tracing::info!(addr = %listener.local_addr()?, "status API listening");
    axum::serve(listener, router(board, stats)).await?;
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
        tokio::spawn(async move { axum::serve(listener, router(board, Arc::new(Stats::default()))).await });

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
    }
}
