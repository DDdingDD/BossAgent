//! 候选 REST（ARCH §9.2；PRD F-05-03）：加入 / 更新候选状态与备注、移出候选、候选列表。
//! 方向取自 `?project_id=`（缺省当前方向）；状态机、审计与 `jobs.updated` 见 [`crate::jobs::candidates`]。

use axum::extract::{Query, State};
use axum::routing::{get, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Id, JsonBody, ok, scope_project};
use crate::error::AppError;
use crate::jobs::candidates;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/candidates", get(list)).route("/jobs/{id}/candidate", put(set).delete(remove))
}

#[derive(Deserialize)]
struct CandidateBody {
    status: String,
    /// 缺省 / `null` 保持不变；空白清空。
    #[serde(default)]
    note: Option<String>,
}

/// `GET /candidates?status=&cursor=&limit=&project_id=` → `{ items: CandidateCard[], next_cursor, total }`。
async fn list(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let filter = candidates::parse_filter(&q, candidates::REST_LIMITS)?;
    Ok(ok(candidates::list(&state, project_id, &filter).await?))
}

/// `PUT /jobs/:id/candidate?project_id=`：`{ status, note? }` → `CandidateCard`；非法迁移 → 400 `VALIDATION`。
async fn set(
    State(state): State<AppState>,
    Id(job_id): Id,
    Query(q): Query<Value>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let body: CandidateBody =
        serde_json::from_value(body).map_err(|e| AppError::validation(format!("请求体不合法：{e}")))?;
    Ok(ok(candidates::put(&state, job_id, project_id, &body.status, body.note.as_deref()).await?))
}

/// `DELETE /jobs/:id/candidate?project_id=` → `{ removed: true }`；不是候选 → 404。
async fn remove(
    State(state): State<AppState>,
    Id(job_id): Id,
    Query(q): Query<Value>,
) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    candidates::remove(&state, job_id, project_id).await?;
    Ok(ok(json!({ "removed": true })))
}
