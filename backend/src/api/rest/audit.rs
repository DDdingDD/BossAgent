//! `GET /api/audit`（ARCH §9.2「审计」、F-09-06）：审计日志只读列表，按时间倒序，支持筛选与键集翻页（M6 审计查看器）。
//!
//! `?limit=`（1–500，默认 100）· `?project_id=`（缺省全局，不过滤）· `?action=`（动作名前缀，≤ 64 字节）·
//! `?result=`（精确匹配，≤ 32 字节）· `?cursor=`（上一页最后一条的 id：只取比它更早的记录）。
//! 响应 `{ items, next_cursor }`：还有更早的记录时 `next_cursor` 为本页最后一条的 id，否则为 `null`。
//! `detail` 为解析后的 JSON（写入前已经 [`crate::audit::sanitize`] 脱敏，此处不再改动）。

use axum::extract::{Query, State};
use axum::{routing::get, Json, Router};
use serde_json::{json, Value};

use super::{ok, query_i64, query_project_id, query_u64};
use crate::error::AppError;
use crate::state::AppState;
use crate::storage::repos::audit::{AuditQuery, AuditRow};

const DEFAULT_LIMIT: u64 = 100;
const MAX_LIMIT: u64 = 500;
const MAX_ACTION_CHARS: usize = 64;
const MAX_RESULT_CHARS: usize = 32;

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

/// 可选字符串筛选：去首尾空白；空白即不过滤；超长 → 400。
fn parse_text<'a>(q: &'a Value, key: &str, max_chars: usize) -> Result<Option<&'a str>, AppError> {
    match q.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if trimmed.chars().count() > max_chars {
                return Err(AppError::validation(format!("{key} 不能超过 {max_chars} 个字符")));
            }
            Ok(Some(trimmed))
        }
        Some(_) => Err(AppError::validation(format!("{key} 必须是字符串"))),
    }
}

fn parse_cursor(q: &Value) -> Result<Option<i64>, AppError> {
    match q.get("cursor") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => query_i64(v)
            .filter(|id| *id >= 1)
            .map(Some)
            .ok_or_else(|| AppError::validation("cursor 必须是正整数")),
    }
}

async fn list(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = query_project_id(&q)?;
    let limit = parse_limit(&q)?;
    let action_prefix = parse_text(&q, "action", MAX_ACTION_CHARS)?.map(str::to_owned);
    let result = parse_text(&q, "result", MAX_RESULT_CHARS)?.map(str::to_owned);
    let before_id = parse_cursor(&q)?;
    let query = AuditQuery {
        project_id,
        action_prefix,
        result,
        before_id,
    };
    // 多取一条判断是否还有更早的记录
    let mut rows = state.audit.list_page(query, limit as usize + 1).await?;
    let next_cursor = if rows.len() > limit as usize {
        rows.truncate(limit as usize);
        rows.last().map(|row| row.id)
    } else {
        None
    };
    Ok(ok(json!({ "items": rows.iter().map(view).collect::<Vec<_>>(), "next_cursor": next_cursor })))
}
