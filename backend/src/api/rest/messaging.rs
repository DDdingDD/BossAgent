//! 平台写 REST（PRD F-10-02…F-10-04、F-10-11；ARCH §9.2）：UI 发起招呼 / 消息 / 换微信的两步——
//! `POST /api/jobs/:id/{greeting,message,wechat}/preview`（起 `pending` 票据）→ `POST /api/confirmations/:id/approve` →
//! `POST /api/jobs/:id/{greeting,message,wechat}/execute`（ADR-015：UI 起票的票据批准后由 UI 直接执行，经 `consume_ui`）。
//! 预览与执行的唯一实现在 [`crate::messaging`]；execute 的 body 重传同一规范化参数以保证指纹一致。

use axum::extract::{Query, State};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

use super::confirmations::OptionalJson;
use super::{ok, scope_project, Id, JsonBody};
use crate::error::AppError;
use crate::mcp::confirm::TicketOrigin;
use crate::messaging::execute::execute as run_write;
use crate::messaging::preview::preview as start_write;
use crate::messaging::{Caller, PreviewOutcome, WriteAction, WriteArgs};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/jobs/{id}/greeting/preview", post(preview_greeting))
        .route("/jobs/{id}/greeting/execute", post(execute_greeting))
        .route("/jobs/{id}/message/preview", post(preview_message))
        .route("/jobs/{id}/message/execute", post(execute_message))
        .route("/jobs/{id}/wechat/preview", post(preview_wechat))
        .route("/jobs/{id}/wechat/execute", post(execute_wechat))
}

async fn preview_greeting(State(state): State<AppState>, Id(job_id): Id, Query(q): Query<Value>, OptionalJson(body): OptionalJson) -> Result<Json<Value>, AppError> {
    preview(state, job_id, q, body, WriteAction::SendGreeting).await
}

async fn preview_message(State(state): State<AppState>, Id(job_id): Id, Query(q): Query<Value>, OptionalJson(body): OptionalJson) -> Result<Json<Value>, AppError> {
    preview(state, job_id, q, body, WriteAction::SendMessage).await
}

async fn preview_wechat(State(state): State<AppState>, Id(job_id): Id, Query(q): Query<Value>, OptionalJson(body): OptionalJson) -> Result<Json<Value>, AppError> {
    preview(state, job_id, q, body, WriteAction::ExchangeWechat).await
}

async fn execute_greeting(State(state): State<AppState>, Id(job_id): Id, Query(q): Query<Value>, body: JsonBody) -> Result<Json<Value>, AppError> {
    execute(state, job_id, q, body, WriteAction::SendGreeting).await
}

async fn execute_message(State(state): State<AppState>, Id(job_id): Id, Query(q): Query<Value>, body: JsonBody) -> Result<Json<Value>, AppError> {
    execute(state, job_id, q, body, WriteAction::SendMessage).await
}

async fn execute_wechat(State(state): State<AppState>, Id(job_id): Id, Query(q): Query<Value>, body: JsonBody) -> Result<Json<Value>, AppError> {
    execute(state, job_id, q, body, WriteAction::ExchangeWechat).await
}

/// body 里的 `channel` / `text`：缺省或 `null` 为未给；给了则必须是字符串（其它类型 → 400）。
fn body_option(body: &Value, key: &str) -> Result<Option<String>, AppError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(AppError::validation(format!("{key} 必须是字符串"))),
    }
}

/// `POST /api/jobs/:id/{action}/preview?project_id=` body `{channel?, text?}` →
/// `{requires_confirmation: true, confirmation_id, origin: "ui", expires_at, preview}` 或 `{requires_confirmation: false, outcome}`。
async fn preview(state: AppState, job_id: i64, q: Value, body: Option<Value>, action: WriteAction) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let body = body.unwrap_or(Value::Null);
    let args = WriteArgs::parse(action, job_id, body_option(&body, "channel")?.as_deref(), body_option(&body, "text")?.as_deref())?;
    match start_write(&state, project_id, &args, TicketOrigin::Ui).await? {
        PreviewOutcome::Ticket(issued) => {
            let ticket = issued.ticket;
            Ok(ok(json!({
                "requires_confirmation": true,
                "confirmation_id": ticket.id,
                "origin": ticket.origin.as_str(),
                "expires_at": ticket.expires_at_iso(),
                "preview": ticket.preview,
            })))
        }
        PreviewOutcome::Done(outcome) => Ok(ok(json!({ "requires_confirmation": false, "outcome": outcome }))),
    }
}

/// `POST /api/jobs/:id/{action}/execute?project_id=` body `{confirmation_id, channel?, text?}` → `WriteOutcome`。
async fn execute(state: AppState, job_id: i64, q: Value, JsonBody(body): JsonBody, action: WriteAction) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let confirmation_id = match body.get("confirmation_id").and_then(Value::as_str).map(str::trim) {
        Some(raw) => uuid::Uuid::parse_str(raw).map_err(|_| AppError::validation("confirmation_id 必须是 UUID"))?,
        None => return Err(AppError::validation("缺少 confirmation_id，请先预览并批准")),
    };
    let args = WriteArgs::parse(action, job_id, body_option(&body, "channel")?.as_deref(), body_option(&body, "text")?.as_deref())?;
    let outcome = run_write(&state, Caller::Ui { project_id }, args, confirmation_id).await?;
    Ok(ok(outcome))
}
