//! 模拟面试 REST（PRD §3.8；ARCH §9.2）：列表 / 详情 / 放弃 / 对话页快捷动作 / 转入简历建议。
//! 方向取自 `?project_id=`（缺省当前方向）。创建与完成只走 MCP 两段确认（`create_interview` / `finish_interview`），
//! 这里没有对应端点；领域逻辑见 [`crate::interviews`]。

use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use super::{Id, JsonBody, ok, optional_positive_query, scope_project};
use crate::error::AppError;
use crate::interviews::{self, Action};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/interviews", get(list))
        .route("/interviews/{id}", get(get_one))
        .route("/interviews/{id}/abort", post(abort))
        .route("/interviews/{id}/action", post(action))
        .route("/interviews/{id}/to-suggestions", post(to_suggestions))
}

/// `?status=`：缺省不过滤；给了则必须是 `active` / `completed` / `aborted`（否则 400 VALIDATION）。
pub fn status_query(q: &Value) -> Result<Option<&str>, AppError> {
    const STATUSES: [&str; 3] = interviews::STATUSES;
    let bad = || AppError::validation("status 必须是 active / completed / aborted 之一");
    match q.get("status") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => match s.trim() {
            s if STATUSES.contains(&s) => Ok(Some(s)),
            _ => Err(bad()),
        },
        Some(_) => Err(bad()),
    }
}

/// `GET /interviews?job_id=&status=&project_id=` → `InterviewSummary[]`（最新开始在前，至多 100 条）。
async fn list(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let job_id = optional_positive_query(&q, "job_id")?;
    let status = status_query(&q)?;
    Ok(ok(interviews::list(&state, project_id, job_id, status).await?))
}

/// `GET /interviews/:id?project_id=` → `InterviewDetail`（不含 `outline`）；他方向 / 不存在 → 404。
async fn get_one(State(state): State<AppState>, Id(id): Id, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    Ok(ok(interviews::get(&state, project_id, id).await?))
}

/// `POST /interviews/:id/abort?project_id=`：放弃进行中的面试（`active → aborted`，问答保留、不生成报告）→ 最新 `InterviewSummary`；
/// 非 active → 409 `ACTION_DISABLED`。
async fn abort(State(state): State<AppState>, Id(id): Id, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    Ok(ok(interviews::abort(&state, project_id, id, "user").await?))
}

/// `POST /interviews/:id/action?project_id=` `{kind}`：对话页快捷动作 `hint | next | skip | finish`——只向 Agent 发一条
/// 系统提示，面试保持 `active` → 最新 `InterviewSummary`；`kind` 不合法 → 400 `VALIDATION`。
async fn action(State(state): State<AppState>, Id(id): Id, Query(q): Query<Value>, JsonBody(body): JsonBody) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let kind = Action::parse(body["kind"].as_str().unwrap_or_default())
        .ok_or_else(|| AppError::validation("kind 必须是 hint / next / skip / finish 之一"))?;
    Ok(ok(interviews::action(&state, project_id, id, kind).await?))
}

/// `POST /interviews/:id/to-suggestions?project_id=`：把已完成面试报告里的简历建议转成一条 Agent 提示词
/// （草案仍由 Agent 经 `save_resume_suggestions` 生成）→ `{ disposition: "dispatched" }`。
async fn to_suggestions(State(state): State<AppState>, Id(id): Id, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    interviews::to_suggestions(&state, project_id, id).await?;
    Ok(ok(json!({ "disposition": "dispatched" })))
}
