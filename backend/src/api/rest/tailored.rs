//! 定制简历 REST（PRD §3.7 F-07-04 / F-07-05；ARCH §9.2、§10.6）：列表 / 详情 / 界面编辑保存。
//! 方向取自 `?project_id=`（缺省当前方向）。生成与覆盖（Agent）只走 MCP `save_tailored_resume`；`PUT` 是界面编辑入口：
//! 与上一版完全相同的块沿用冻结的证据，改动的块必须重新满足证据规则。领域逻辑见 [`crate::resumes::tailored`]。

use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::Value;

use super::{body_revision, ok, optional_positive_query, scope_project, Id, JsonBody};
use crate::error::AppError;
use crate::resumes::tailored;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/tailored", get(list)).route("/tailored/{id}", get(get_one).put(update))
}

/// `GET /tailored?job_id=&project_id=` → `TailoredSummary[]`（最近更新在前；`job_id` 只取该岗位的）。
async fn list(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let job_id = optional_positive_query(&q, "job_id")?;
    Ok(ok(tailored::list(&state, project_id, job_id).await?))
}

/// `GET /tailored/:id?project_id=` → `TailoredView`；他方向 / 不存在 → 404。
async fn get_one(State(state): State<AppState>, Id(id): Id, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    Ok(ok(tailored::get(&state, project_id, id).await?))
}

/// `PUT /tailored/:id?project_id=`：`{ revision, content_blocks: [{ block_id, kind, text, profile_item_ids?, suggestion_item_id? }] }`
/// → 最新 `TailoredView`（`revision + 1`，文件重写）；版本不符 → 409，改动的块证据不足 → 422。
async fn update(
    State(state): State<AppState>,
    Id(id): Id,
    Query(q): Query<Value>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let revision = body_revision(&body)?;
    let blocks = tailored::parse_content_blocks(body.get("content_blocks"))?;
    Ok(ok(tailored::update(&state, project_id, id, revision, blocks).await?))
}
