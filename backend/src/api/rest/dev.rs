//! 仅开发构建注册的 REST（ARCH §9.7）：只读页面探针 `POST /api/dev/page-probe`。
//!
//! 探针在真实登录态下跑一遍页面脚本的只读步骤并回传诊断 JSON（不含 Cookie 与消息正文）；绝不点击
//! 「立即沟通 / 发送 / 换微信」。路由只在 `BOSSAGENT_DEV=1` 时合并进目录（见 [`crate::api::build_router`]）。

use axum::extract::{Query, State};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::Value;

use super::{JsonBody, ok, scope_project};
use crate::browser::probe::{self, ProbeFlow};
use crate::error::AppError;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/dev/page-probe", post(page_probe))
}

/// `POST /api/dev/page-probe?project_id=` body `{job_id, flow, open_detail?, city_code?}` → [`probe::ProbeReport`]。
/// `flow` = `greet` / `message` / `exchange`；`open_detail` 缺省为 `true`（允许点岗位卡片打开详情面板）。
async fn page_probe(
    State(state): State<AppState>,
    Query(q): Query<Value>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    // JSON 体内的 id 只接受数字（查询串里的 `project_id` 兼容数字串，这里不需要）
    let job_id = body
        .get("job_id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .ok_or_else(|| AppError::validation("job_id 必须是正整数"))?;
    let flow = match body.get("flow").and_then(Value::as_str).map(str::trim) {
        Some("greet") => ProbeFlow::Greet,
        Some("message") => ProbeFlow::Message,
        Some("exchange") => ProbeFlow::Exchange,
        _ => return Err(AppError::validation("flow 必须是 greet / message / exchange")),
    };
    let open_detail = match body.get("open_detail") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(AppError::validation("open_detail 必须是布尔值")),
    };
    let city = match body.get("city_code") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().filter(|c| *c > 0).ok_or_else(|| AppError::validation("city_code 必须是正整数"))?),
    };
    let report = probe::run(&state, project_id, job_id, flow, open_detail, city).await?;
    Ok(ok(report))
}
