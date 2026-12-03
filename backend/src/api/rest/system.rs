//! 系统级 REST（ARCH §7.1、ADR-023）：应用优雅关闭。
//!
//! 关闭独立于「停止当前任务」（`POST /api/tasks/current/stop` 只停任务、绝不关应用）：Electron 退出时调用本端点，
//! Rust 收到后停 Pi / sidecar、记录审计、刷日志、释放 PID 文件并自行退出；Electron 等不到退出再 `taskkill` 兜底。

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

use super::ok;
use crate::error::AppError;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/system/shutdown", post(shutdown))
}

/// `POST /system/shutdown`：审计 `app.stop.request` → 触发优雅关闭 → `{stopping: true}`。
async fn shutdown(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    state.audit.record("app.stop.request", None, None, None, "ok", json!({})).await?;
    tracing::info!("shutdown requested via POST /api/system/shutdown");
    state.shutdown.trigger();
    Ok(ok(json!({ "stopping": true })))
}
