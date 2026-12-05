//! 建议审阅 REST（PRD §3.7 F-07-02 / F-07-03；ARCH §9.2）：列表 / 按岗位读取 / 详情 / 写入审阅决定 / 重新绑定。
//! 方向取自 `?project_id=`（缺省当前方向）。草案本身只能由 MCP `save_resume_suggestions` 生成；
//! 领域逻辑见 [`crate::resumes::suggestions`]，证据规则见 [`crate::evidence`]。

use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use super::{body_revision, ok, query_i64, scope_project, Id, ItemPath, JsonBody};
use crate::error::AppError;
use crate::evidence::DecisionInput;
use crate::resumes::suggestions::{self, SuggestionView};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/suggestions", get(list))
        .route("/suggestions/{id}", get(get_one))
        .route("/suggestions/{id}/decisions", axum::routing::put(put_decisions))
        .route("/suggestions/{id}/items/{item_id}/rebind", post(rebind))
        .route("/jobs/{id}/suggestions", get(by_job))
}

fn field_error(field: &str, message: impl Into<String>) -> AppError {
    AppError::validation(message).with_details(json!({ "field": field, "reason": "invalid" }))
}

/// `GET /suggestions?project_id=` → `SuggestionSummary[]`（最近更新在前；审阅页左栏）。
async fn list(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    Ok(ok(suggestions::list(&state, project_id).await?))
}

/// `GET /suggestions/:id?project_id=` → `SuggestionView`；他方向 / 不存在 → 404。
async fn get_one(State(state): State<AppState>, Id(id): Id, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    Ok(ok(suggestions::get(&state, project_id, id).await?))
}

/// `GET /jobs/:id/suggestions?project_id=` → `SuggestionView`；岗位不属于本方向 → 404；还没有草案 → `null`。
async fn by_job(State(state): State<AppState>, Id(job_id): Id, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let view: Option<SuggestionView> = suggestions::by_job(&state, project_id, job_id).await?;
    Ok(ok(view))
}

/// `PUT /suggestions/:id/decisions?project_id=`：`{ revision, decisions: [{ item_id, decision, edited_text? }] }`
/// （整单原子；每条完整描述该条目新的审阅状态）→ 最新 `SuggestionView`；版本不符 → 409，任一条不合格 → 422 / 400。
async fn put_decisions(
    State(state): State<AppState>,
    Id(id): Id,
    Query(q): Query<Value>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let revision = body_revision(&body)?;
    let list = body
        .get("decisions")
        .filter(|v| !v.is_null())
        .and_then(Value::as_array)
        .ok_or_else(|| field_error("decisions", "decisions 必须是数组"))?;
    let inputs = list.iter().map(DecisionInput::from_json).collect::<Result<Vec<_>, _>>()?;
    Ok(ok(suggestions::put_decisions(&state, project_id, id, revision, inputs).await?))
}

/// `POST /suggestions/:id/items/:item_id/rebind?project_id=`：`{ revision, profile_item_ids }`（≥ 1 个同方向已确认的档案项）
/// → 最新 `SuggestionView`；该条风险重评为 `safe`、决定回到 `pending`，需要用户重新明确接受。
async fn rebind(
    State(state): State<AppState>,
    ItemPath(id, item_id): ItemPath,
    Query(q): Query<Value>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let revision = body_revision(&body)?;
    let ids = body
        .get("profile_item_ids")
        .filter(|v| !v.is_null())
        .and_then(Value::as_array)
        .ok_or_else(|| field_error("profile_item_ids", "profile_item_ids 必须是数组"))?;
    let ids = ids
        .iter()
        .map(|v| query_i64(v).filter(|n| *n > 0).ok_or_else(|| field_error("profile_item_ids", "profile_item_ids 必须是正整数数组")))
        .collect::<Result<Vec<i64>, _>>()?;
    Ok(ok(suggestions::rebind(&state, project_id, id, item_id, revision, ids).await?))
}
