//! `GET /api/health`（ARCH §12.2）。

use axum::{extract::State, Json};
use serde_json::{json, Value};

use super::ok;
use crate::agent::models;
use crate::error::AppError;
use crate::state::AppState;

pub async fn get_health(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let db_ok = state
        .db
        .with_conn(|c| c.query_row("SELECT 1", [], |_| Ok(())))
        .await
        .is_ok();
    let env = state.env_report.read().await.clone();
    Ok(ok(json!({
        "db": if db_ok { "ok" } else { "error" },
        "pi": pi_health(&state).await,
        "sidecar": state.sidecar.diagnostics(),
        "chrome": null,
        "chromedriver": null,
        "breaker": null,
        "env": env.summary(),
    })))
}

/// Pi 组件：§6.9 状态 + 进程诊断（无进程 → pid / version 为 null）。
async fn pi_health(state: &AppState) -> Value {
    let snap = state.pi.snapshot();
    let mut v = state.pi.diagnostics().await;
    v["status"] = json!(snap.status);
    v["model"] = json!(snap.model.as_ref().and_then(models::model_ref));
    v
}
