//! 岗位 REST（ARCH §9.2「岗位」）：列表筛选（游标分页）/ 详情（清零 `is_new`）/ 关联 / 筛选项元数据。
//! 列表与 MCP `search_jobs` 共用 [`JobFilter`] 与 [`query::list`]（AC-06-2：两边结果逐条一致）。

use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::Value;

use super::{ok, scope_project, Id};
use crate::error::AppError;
use crate::jobs::query::{self, JobFilter, REST_LIMITS};
use crate::state::AppState;
use crate::zhipin::filters;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/jobs", get(list))
        .route("/jobs/filters/meta", get(filters_meta))
        .route("/jobs/{id}", get(get_one))
        .route("/jobs/{id}/related", get(related))
}

/// `GET /jobs?keyword=&city=&salary_min=&salary_max=&experience=&degree=&score_min=&is_new=1&live_status=&candidates_only=1
/// &first_seen_after=&first_seen_before=&sort=&limit=&cursor=&project_id=` → `{items: JobCard[], next_cursor, total}`。
async fn list(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let filter = JobFilter::from_query(&q, project_id, REST_LIMITS)?;
    Ok(ok(query::list(&state, &filter).await?))
}

/// `GET /jobs/filters/meta?refresh=1`：筛选项元数据；在线失败退回内置表，永远 200。
async fn filters_meta(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let force_refresh = matches!(q.get("refresh").and_then(Value::as_str), Some("1" | "true"));
    Ok(ok(filters::filter_meta(&state, force_refresh).await))
}

/// `GET /jobs/:id?project_id=`：`JobDetail`（卡片 + JD + 福利 + 关联），查看后清零 `is_new`。
async fn get_one(State(state): State<AppState>, Id(id): Id, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    Ok(ok(query::get(&state, id, project_id).await?))
}

/// `GET /jobs/:id/related?project_id=`：关联信息；不改动 `is_new`。
async fn related(State(state): State<AppState>, Id(id): Id, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    Ok(ok(query::related(&state, id, project_id).await?))
}
