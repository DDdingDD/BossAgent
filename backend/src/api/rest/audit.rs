//! `GET /api/audit`（ARCH §9.2「审计」、F-09-06）：审计日志只读列表，按时间倒序。
//!
//! `?limit=`（1–500，默认 100）· `?project_id=`（缺省全局，不过滤）。`detail` 为解析后的 JSON
//! （写入前已经 [`crate::audit::sanitize`] 脱敏，此处不再改动）。

use axum::extract::{Query, State};
use axum::{routing::get, Json, Router};
use serde_json::{json, Value};

use super::{ok, query_project_id, query_u64};
use crate::error::AppError;
use crate::state::AppState;
use crate::storage::repos::audit::AuditRow;

const DEFAULT_LIMIT: u64 = 100;
const MAX_LIMIT: u64 = 500;

pub fn router() -> Router<AppState> {
    Router::new().route("/audit", get(list))
}

fn view(row: &AuditRow) -> Value {
    let detail = row.detail_json.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok());
    json!({
        "id": row.id,
        "ts": row.ts,
        "project_id": row.project_id,
        "action": row.action,
        "target": row.target,
        "params_hash": row.params_hash,
        "result": row.result,
        "detail": detail,
    })
}

fn parse_limit(q: &Value) -> Result<u64, AppError> {
    match q.get("limit") {
        None | Some(Value::Null) => Ok(DEFAULT_LIMIT),
        Some(v) => query_u64(v)
            .filter(|n| (1..=MAX_LIMIT).contains(n))
            .ok_or_else(|| AppError::validation(format!("limit 必须是 1–{MAX_LIMIT} 的整数"))),
    }
}

async fn list(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = query_project_id(&q)?;
    let limit = parse_limit(&q)?;
    let rows = state.audit.list(project_id, limit as usize).await?;
    Ok(ok(json!({ "items": rows.iter().map(view).collect::<Vec<_>>(), "next_cursor": null })))
}
