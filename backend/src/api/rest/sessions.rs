//! 会话 REST（ARCH §9.2、ADR-005、ADR-020；F-04-05）：列表来自扫描派生的索引；新建 / 切换经 Pi RPC 并以
//! `get_state` 确认；重命名先改索引、当前会话再同步到 Pi 会话文件；删除不允许作用于当前会话。

use axum::extract::{Query, State};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{ok, query_project_id, Id, JsonBody};
use crate::error::AppError;
use crate::state::AppState;
use crate::storage::repos::sessions::{AgentSession, AgentSessionRepo};
use crate::util::normalize_path;

const TITLE_MAX_CHARS: usize = 80;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/sessions", axum::routing::get(list).post(create))
        .route("/sessions/{id}", axum::routing::patch(rename).delete(delete))
        .route("/sessions/{id}/switch", axum::routing::post(switch))
}

fn view(s: &AgentSession, is_current: bool) -> Value {
    json!({
        "id": s.id,
        "project_id": s.project_id,
        "pi_session_id": s.pi_session_id,
        "title": s.title,
        "created_at": s.created_at,
        "last_active_at": s.last_active_at,
        "is_current": is_current,
    })
}

fn current_session_id(state: &AppState) -> Option<String> {
    state.pi.snapshot().session.and_then(|s| s.id)
}

async fn list(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = match query_project_id(&q)? {
        None => state.require_current_project().await?.id,
        Some(id) => id,
    };
    let rows = state.db.with_conn(move |c| AgentSessionRepo::list(c, project_id)).await?;
    let current = current_session_id(&state);
    Ok(ok(json!({ "items": rows.iter().map(|r| view(r, current.as_deref() == Some(r.pi_session_id.as_str()))).collect::<Vec<_>>() })))
}

async fn create(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let session = state.pi.new_session(&state).await?;
    let rows = {
        let project_id = state.require_current_project().await?.id;
        state.db.with_conn(move |c| AgentSessionRepo::list(c, project_id)).await?
    };
    let row = rows.iter().find(|r| Some(r.pi_session_id.as_str()) == session.id.as_deref());
    Ok(ok(json!({ "session": session, "item": row.map(|r| view(r, true)) })))
}

#[derive(Deserialize)]
struct RenameBody {
    #[serde(default)]
    title: String,
}

async fn rename(
    State(state): State<AppState>,
    Id(id): Id,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, AppError> {
    let body: RenameBody = serde_json::from_value(body).map_err(|e| AppError::validation(format!("请求体不合法：{e}")))?;
    let title = body.title.trim();
    if title.is_empty() {
        return Err(AppError::validation("会话名称不能为空"));
    }
    if title.chars().count() > TITLE_MAX_CHARS {
        return Err(AppError::validation(format!("会话名称不能超过 {TITLE_MAX_CHARS} 个字符")));
    }
    let project = state.require_current_project().await?;
    let row = state
        .db
        .with_conn(move |c| AgentSessionRepo::get(c, project.id, id))
        .await?
        .ok_or_else(|| AppError::not_found("会话不存在或不属于当前方向"))?;
    state
        .db
        .with_conn({
            let title = title.to_owned();
            move |c| AgentSessionRepo::set_title(c, project.id, id, &title)
        })
        .await?;
    // 当前会话：同步到 Pi 会话文件（Pi 未运行时只改索引，下次扫描以本地名称为准）
    let is_current = current_session_id(&state).as_deref() == Some(row.pi_session_id.as_str());
    if is_current && let Err(e) = state.pi.rename_session(&state, title).await {
        tracing::warn!(error = %e, "rename current session in pi failed");
    }
    let _ = state.audit.record("session.rename", Some(&id.to_string()), Some(project.id), None, "ok", json!({ "chars": title.chars().count() })).await;
    let mut row = row;
    row.title = Some(title.to_owned());
    Ok(ok(view(&row, is_current)))
}

async fn delete(State(state): State<AppState>, Id(id): Id) -> Result<Json<Value>, AppError> {
    let project = state.require_current_project().await?;
    let row = state
        .db
        .with_conn(move |c| AgentSessionRepo::get(c, project.id, id))
        .await?
        .ok_or_else(|| AppError::not_found("会话不存在或不属于当前方向"))?;
    if current_session_id(&state).as_deref() == Some(row.pi_session_id.as_str()) {
        return Err(AppError::new(crate::error::ErrorCode::ActionDisabled, "不能删除当前会话，请先新建或切换到其他会话"));
    }
    // 只允许删除本方向会话目录下的文件（索引来自扫描，但路径可能已失效）
    let sessions_dir = normalize_path(&crate::workspace::sessions_dir(&state.workspace_for(&project)));
    let file = normalize_path(std::path::Path::new(&row.file_path));
    if !file.starts_with(&sessions_dir) {
        return Err(AppError::validation("会话文件不在当前方向的会话目录内"));
    }
    match std::fs::remove_file(&file) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(AppError::internal(format!("删除会话文件失败：{e}"))),
    }
    state.db.with_conn(move |c| AgentSessionRepo::delete(c, project.id, id)).await?;
    let _ = state.audit.record("session.delete", Some(&id.to_string()), Some(project.id), None, "ok", json!({ "pi_session_id": row.pi_session_id })).await;
    Ok(ok(json!({})))
}

async fn switch(State(state): State<AppState>, Id(id): Id) -> Result<Json<Value>, AppError> {
    let project = state.require_current_project().await?;
    let row = state
        .db
        .with_conn(move |c| AgentSessionRepo::get(c, project.id, id))
        .await?
        .ok_or_else(|| AppError::not_found("会话不存在或不属于当前方向"))?;
    let session = state.pi.switch_session(&state, &row.file_path).await?;
    Ok(ok(json!({ "session": session, "item": view(&row, true) })))
}
