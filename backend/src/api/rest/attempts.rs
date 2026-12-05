//! 平台写尝试 REST（PRD F-10-09；ARCH §9.2、§10.7）：`GET /api/attempts` 列表与 `POST /api/attempts/:id/resolve` 人工核对。
//! 两个接口都是方向级（`?project_id=` 缺省取当前方向）；补录的唯一实现见 [`crate::messaging::resolve`]。

use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use super::{ok, scope_project, Id, JsonBody};
use crate::error::AppError;
use crate::messaging::{self, ResolveResult, WriteAttemptView};
use crate::state::AppState;
use crate::storage::repos::attempts::AttemptRepo;
use crate::storage::repos::jobs::JobRepo;

/// 列表最多返回的条数（新 → 旧）。
const LIST_LIMIT: usize = 50;
/// `?status=` 可取的值；缺省返回全部状态。
const STATUSES: &[&str] = &["reserved", "attempted", "released", "completed", "needs_manual_review"];

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/attempts", get(list))
        .route("/attempts/{id}/resolve", post(resolve))
}

/// `GET /attempts?project_id=&status=` → `{items: [WriteAttemptView]}`（新 → 旧，最多 50 条）。`status` 缺省不限；非法值 → 400。
async fn list(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let status = match q.get("status") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .and_then(|s| STATUSES.iter().find(|allowed| **allowed == s.trim()))
                .copied()
                .ok_or_else(|| AppError::validation(format!("status 必须是 {} 之一", STATUSES.join(" / "))))?,
        ),
    };
    let items = state
        .db
        .with_conn(move |c| {
            let rows = AttemptRepo::list(c, Some(project_id), status, LIST_LIMIT)?;
            let mut items = Vec::with_capacity(rows.len());
            for row in &rows {
                let job = JobRepo::get(c, row.job_id).ok().flatten().filter(|job| job.project_id == project_id);
                items.push(WriteAttemptView::of(row, job.as_ref()));
            }
            Ok(items)
        })
        .await?;
    Ok(ok(json!({ "items": items })))
}

/// `POST /attempts/:id/resolve?project_id=` body `{result: "verified" | "not_sent"}` → `WriteAttemptView`。
/// 只有 `needs_manual_review` 的尝试可补录（其它状态 → 400）。
async fn resolve(State(state): State<AppState>, Id(id): Id, Query(q): Query<Value>, JsonBody(body): JsonBody) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let result = body
        .get("result")
        .and_then(Value::as_str)
        .and_then(ResolveResult::parse)
        .ok_or_else(|| AppError::validation("result 必须是 verified 或 not_sent"))?;
    let view = messaging::resolve::resolve(&state, project_id, id, result).await?;
    Ok(ok(view))
}
