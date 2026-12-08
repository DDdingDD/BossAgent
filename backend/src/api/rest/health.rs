//! `GET /api/health`（ARCH §12.2）。

use axum::{extract::State, Json};
use serde_json::{json, Value};

use super::ok;
use crate::agent::models;
use crate::browser::cdp;
use crate::error::AppError;
use crate::state::AppState;

pub async fn get_health(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    Ok(ok(health_report(&state).await?))
}

/// 健康快照（`GET /api/health` 与诊断包共用）。
pub async fn health_report(state: &AppState) -> Result<Value, AppError> {
    let db_ok = state
        .db
        .with_conn(|c| c.query_row("SELECT 1", [], |_| Ok(())))
        .await
        .is_ok();
    let env = state.env_report.read().await.clone();
    Ok(json!({
        "db": if db_ok { "ok" } else { "error" },
        "pi": pi_health(state).await,
        "sidecar": state.sidecar.read().await.diagnostics(),
        "chrome": chrome_health(state).await,
        "chromedriver": serde_json::to_value(state.driver.health().await).unwrap_or(Value::Null),
        "breaker": state.breaker.snapshot(),
        "env": env.summary(),
    }))
}

/// Pi 组件：§6.9 状态 + 进程诊断（无进程 → pid / version 为 null）。
async fn pi_health(state: &AppState) -> Value {
    let snap = state.pi.snapshot();
    let mut v = state.pi.diagnostics().await;
    v["status"] = json!(snap.status);
    v["model"] = json!(snap.model.as_ref().and_then(models::model_ref));
    v
}

/// Chrome 组件：CDP 端口上有实例时为 `{port, reachable, browser, pid, project_id, registered}`，
/// 端口空闲为 `null`。探测走 2 s 缓存（`AppState::cdp_probe`）；`project_id` / `registered` 只在登记 pid 与监听者一致时成立。
/// `chromedriver` 段为 `browser::driver::DriverHealth`（`{running, pid, port, version, owned, error?}`）。
async fn chrome_health(state: &AppState) -> Value {
    let port = cdp::cdp_port(state).await;
    let probe = state.cdp_probe.get(&state.http, port).await;
    if !probe.listening {
        return Value::Null;
    }
    let registered = state.browsers.get(port).filter(|inst| Some(inst.pid) == probe.pid);
    json!({
        "port": port,
        "reachable": probe.reachable,
        "browser": probe.browser,
        "pid": probe.pid,
        "project_id": registered.as_ref().map(|inst| inst.project_id),
        "registered": registered.is_some(),
    })
}
