//! 会话 REST（PRD F-06 / F-10-01 / F-10-05 / F-10-08；ARCH §9.2）：列表 / 未读 / 详情 / 单岗位会话（默认只读本地，`refresh` 先同步）/
//! 同步。读取与同步的唯一实现见 [`crate::conversations`]；响应里不出现 `boss_remote_id`，内容一律已脱敏。
//! 未读语义：详情、单岗位会话与单岗位同步成功即把会话标记已读（用户在界面上打开了它）；列表与未读接口不标记。

use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use super::{ok, optional_positive_query, scope_project, Id};
use crate::conversations::{self, HISTORY_LIMIT, MAX_MESSAGES, ReadMark};
use crate::error::AppError;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/conversations", get(list))
        .route("/conversations/sync", post(sync_all))
        .route("/conversations/unread", get(unread))
        .route("/conversations/{id}", get(get_one))
        .route("/jobs/{id}/conversation", get(by_job))
        .route("/jobs/{id}/conversation/sync", post(sync_job))
}

/// `?limit=`：详情里返回的最近消息条数（缺省 20，上限 50）。
fn message_limit(q: &Value) -> Result<usize, AppError> {
    Ok(optional_positive_query(q, "limit")?.map_or(HISTORY_LIMIT, |n| (n as usize).min(MAX_MESSAGES)))
}

/// `?refresh=true|false|1|0`：缺省 `false`；其他值 → 400 VALIDATION。
fn query_bool(q: &Value, key: &str) -> Result<bool, AppError> {
    match q.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(v) => match v.as_str().map(str::trim) {
            Some("true" | "1") => Ok(true),
            Some("false" | "0") => Ok(false),
            _ => Err(AppError::validation(format!("{key} 必须是 true / false"))),
        },
    }
}

/// `GET /conversations?project_id=&page=` → `{items, page, total, has_more}`（最近消息在前）。
async fn list(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let page = optional_positive_query(&q, "page")?.unwrap_or(1) as u64;
    Ok(ok(conversations::list(&state, project_id, page).await?))
}

/// `GET /conversations/unread?project_id=` → `[{job_id, unread_count, last_message_at}]`：有未读 HR 消息的岗位，最近消息在前；不标记已读。
async fn unread(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    Ok(ok(conversations::unread(&state, project_id).await?))
}

/// `GET /conversations/:id?project_id=&limit=` → `ConversationDetail`；他方向 / 不存在 → 404。读过即标记已读。
async fn get_one(State(state): State<AppState>, Id(id): Id, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let limit = message_limit(&q)?;
    Ok(ok(conversations::get(&state, project_id, id, limit, ReadMark::MarkRead).await?))
}

/// `GET /jobs/:id/conversation?project_id=&refresh=&limit=` → `ConversationDetail | null`；岗位不属于本方向 → 404。读到会话即标记已读。
async fn by_job(State(state): State<AppState>, Id(job_id): Id, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let refresh = query_bool(&q, "refresh")?;
    let limit = message_limit(&q)?;
    let view = conversations::get_by_job(&state, project_id, job_id, refresh, limit, ReadMark::MarkRead).await?;
    Ok(ok(view))
}

/// `POST /jobs/:id/conversation/sync`：经 HTTPS 拉取该岗位的会话与历史并落库 → `ConversationDetail | null`（平台侧没有会话）。读到即标记已读。
async fn sync_job(State(state): State<AppState>, Id(job_id): Id, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let view = conversations::sync_job(&state, project_id, job_id, ReadMark::MarkRead).await?;
    let _ = state
        .audit
        .record("conversation.sync", Some(&job_id.to_string()), Some(project_id), None, "ok", json!({ "found": view.is_some() }))
        .await;
    Ok(ok(view))
}

/// `POST /conversations/sync?project_id=`：全量同步 → `SyncReport`。
async fn sync_all(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let report = conversations::sync_all(&state, project_id).await?;
    let _ = state
        .audit
        .record("conversation.sync_all", None, Some(project_id), None, "ok", serde_json::to_value(&report).unwrap_or_else(|_| json!({})))
        .await;
    Ok(ok(report))
}
