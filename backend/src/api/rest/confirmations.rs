//! 确认票据 REST（ARCH §8.5、§9.2）：`GET /api/confirmations` 与 `POST /api/confirmations/:id/approve|reject`。
//!
//! 位于运行时令牌层之下——只有 UI 能批准 / 拒绝，Agent 没有这条通道。批准 / 拒绝后发
//! `confirmation.resolved` 事件，UI 据此更新卡片，Agent 重放 MCP 工具时才会真正执行。

use axum::body::Bytes;
use axum::extract::{FromRequest, FromRequestParts, Path as AxumPath, Query, Request, State};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::{routing::get, Json, Router};
use serde_json::{json, Value};
use uuid::Uuid;

use super::{ok, query_project_id};
use crate::error::AppError;
use crate::mcp::{announce_resolved, AUDIT_APPROVE, AUDIT_REJECT};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/confirmations", get(list))
        .route("/confirmations/{id}/approve", axum::routing::post(approve))
        .route("/confirmations/{id}/reject", axum::routing::post(reject))
}

async fn list(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = query_project_id(&q)?;
    let items = state.confirm.list_open(project_id).iter().map(|ticket| ticket.to_value()).collect::<Vec<_>>();
    Ok(ok(json!({ "items": items })))
}

/// 路径参数中的票据 UUID；非法值 → 400 VALIDATION。
pub struct TicketId(pub Uuid);

impl<S: Send + Sync> FromRequestParts<S> for TicketId {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match AxumPath::<Uuid>::from_request_parts(parts, state).await {
            Ok(AxumPath(id)) => Ok(Self(id)),
            Err(_) => Err(AppError::validation("票据 id 必须是 UUID").into_response()),
        }
    }
}

/// 可选 JSON 请求体：空体视为 `None`（拒绝接口允许无体调用）；有体但非法 → 400。
pub struct OptionalJson(pub Option<Value>);

impl<S: Send + Sync> FromRequest<S> for OptionalJson {
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = Bytes::from_request(req, state)
            .await
            .map_err(|e| AppError::validation(format!("读取请求体失败：{e}")).into_response())?;
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(Self(None));
        }
        match serde_json::from_slice(&bytes) {
            Ok(v) => Ok(Self(Some(v))),
            Err(e) => Err(AppError::validation(format!("请求体不是合法 JSON：{e}")).into_response()),
        }
    }
}

async fn approve(State(state): State<AppState>, TicketId(id): TicketId) -> Result<Json<Value>, AppError> {
    let ticket = state.confirm.approve(id)?;
    announce_resolved(&state, AUDIT_APPROVE, &ticket, "approved", "ok", json!({})).await;
    Ok(ok(ticket.to_value()))
}

#[derive(serde::Deserialize, Default)]
struct RejectBody {
    #[serde(default)]
    reason: Option<String>,
}

async fn reject(
    State(state): State<AppState>,
    TicketId(id): TicketId,
    OptionalJson(body): OptionalJson,
) -> Result<Json<Value>, AppError> {
    let reason = match body {
        Some(v) if !v.is_null() => serde_json::from_value::<RejectBody>(v)
            .map_err(|e| AppError::validation(format!("请求体不合法：{e}")))?
            .reason,
        _ => None,
    };
    let ticket = state.confirm.reject(id, reason.as_deref())?;
    announce_resolved(&state, AUDIT_REJECT, &ticket, "rejected", "ok", json!({})).await;
    Ok(ok(ticket.to_value()))
}
