//! `POST /api/tasks/current/stop`（ARCH §7.1、PRD §6.8）：M0 没有采集任务，实现为优雅关闭触发——
//! Rust 自行停 Pi / sidecar、刷日志、退出；Electron 随后仍按协议 `taskkill` 兜底。

use axum::extract::State;
use axum::{routing::post, Json, Router};
use serde_json::{json, Value};

use super::ok;
use crate::error::AppError;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/tasks/current/stop", post(stop_current))
}

async fn stop_current(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    state.audit.record("app.stop.request", None, None, None, "ok", json!({})).await?;
    tracing::info!("shutdown requested via POST /api/tasks/current/stop");
    state.shutdown.trigger();
    Ok(ok(json!({ "stopping": true })))
}
