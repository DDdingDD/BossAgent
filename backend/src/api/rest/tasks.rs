//! 任务 REST（ARCH §9.2「任务」）：启动登录 · 启动采集 · 断点续采 · 登录状态 · 当前 / 历史 / 事件补偿 / 日志增量 / 停止。
//!
//! 应用关闭不在任务端点（`POST /api/system/shutdown`，ADR-023）：
//! `POST /tasks/current/stop` 只停止当前任务，空闲时幂等返回，绝不关闭应用。

use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use super::{ok, query_i64, query_project_id, query_u64, Id, JsonBody};
use crate::error::AppError;
use crate::state::AppState;
use crate::storage::repos::projects::Project;
use crate::tasks::collection;
use crate::tasks::login;
use crate::tasks::logs::LogLine;
use crate::tasks::service::{self, StopOutcome, TaskView};
use crate::tasks::sidecar::ExportedCookie;

pub const LIST_DEFAULT: u64 = 20;
pub const LIST_MAX: u64 = 100;
pub const LOGS_DEFAULT: u64 = 200;
pub const LOGS_MAX: u64 = 2000;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/tasks", get(list))
        .route("/tasks/login", post(start_login))
        .route("/tasks/login/in-app", post(start_in_app_login))
        .route("/tasks/login/{id}/cookies", post(submit_in_app_cookies))
        .route("/tasks/collection", post(start_collection))
        .route("/tasks/collection/process-partial", post(start_process_partial))
        .route("/tasks/current", get(current))
        .route("/tasks/current/stop", post(stop_current))
        .route("/tasks/events", get(events))
        .route("/tasks/{id}", get(get_one))
        .route("/tasks/{id}/logs", get(logs))
        .route("/tasks/{id}/stop", post(stop_by_id))
        .route("/login-state", get(login_state))
}

fn query_in_range(v: Option<&Value>, default: u64, max: u64, name: &str) -> Result<u64, AppError> {
    match v {
        None | Some(Value::Null) => Ok(default),
        Some(raw) => query_u64(raw)
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| AppError::validation(format!("{name} 必须是 1–{max} 的整数"))),
    }
}

/// 请求体里可选的 `project_id`（缺省 / null → 当前方向；给了则必须是正整数且方向存在）。
async fn body_project(state: &AppState, body: &Value) -> Result<Project, AppError> {
    let project_id = match body.get("project_id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(query_i64(v).filter(|id| *id > 0).ok_or_else(|| AppError::validation("project_id 必须是正整数"))?),
    };
    match project_id {
        Some(id) => state.require_project(id).await,
        None => state.require_current_project().await,
    }
}

/// `GET /tasks?limit=20&project_id=`：历史任务，id 倒序。
async fn list(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let limit = query_in_range(q.get("limit"), LIST_DEFAULT, LIST_MAX, "limit")? as usize;
    let project_id = query_project_id(&q)?;
    let rows = state.db.with_conn(move |c| crate::storage::repos::tasks::TaskRepo::list(c, project_id, limit)).await?;
    let items: Vec<TaskView> = rows.into_iter().map(|row| service::task_view(&state, row)).collect();
    Ok(ok(json!({ "items": items })))
}

/// `POST /tasks/login` `{}`（可选 `project_id`）：启动登录任务（ADR-023 时序），返回 `running` 视图。
/// 503 `SIDECAR_UNAVAILABLE` · 409 `TASK_RUNNING` · 409 `BROWSER_BUSY` · 409 `CDP_PORT_IN_USE`。
async fn start_login(State(state): State<AppState>, JsonBody(body): JsonBody) -> Result<Json<Value>, AppError> {
    let project = body_project(&state, &body).await?;
    Ok(ok(login::start_login(&state, project.id).await?))
}

/// `POST /tasks/login/in-app` `{}`（可选 `project_id`）：启动应用内扫码任务；Cookie 由 Electron 主进程另行提交。
async fn start_in_app_login(State(state): State<AppState>, JsonBody(body): JsonBody) -> Result<Json<Value>, AppError> {
    let project = body_project(&state, &body).await?;
    Ok(ok(login::start_in_app_login(&state, project.id).await?))
}

/// `POST /tasks/login/:id/cookies` `{project_id,cookies[]}`：只接受该任务对应方向的 BOSS 白名单 Cookie。
/// 候选登录态尚未就绪时返回错误但保持扫码任务运行；响应不包含 Cookie 或账号信息。
async fn submit_in_app_cookies(State(state): State<AppState>, Id(task_id): Id, JsonBody(body): JsonBody) -> Result<Json<Value>, AppError> {
    let project_id = body.get("project_id").and_then(query_i64).filter(|id| *id > 0).ok_or_else(|| AppError::validation("project_id 必须是正整数"))?;
    let items: Vec<ExportedCookie> = serde_json::from_value(body.get("cookies").cloned().unwrap_or_else(|| json!([])))
        .map_err(|_| AppError::validation("cookies 必须是符合协议的 Cookie 数组"))?;
    login::submit_in_app_cookies(&state, task_id, project_id, items).await?;
    Ok(ok(json!({ "accepted": true })))
}

/// `POST /tasks/collection` `{}`（可选 `project_id`）：按已保存的采集配置启动采集任务（ARCH §7.6）。
/// 400 `VALIDATION[{field}]`（关键词 / 城市为空）· 409 `LOGIN_REQUIRED{login_state}` · 其余同登录。
async fn start_collection(State(state): State<AppState>, JsonBody(body): JsonBody) -> Result<Json<Value>, AppError> {
    let project = body_project(&state, &body).await?;
    Ok(ok(collection::start_collection(&state, project.id).await?))
}

/// `POST /tasks/collection/process-partial` `{file?}`（可选 `project_id`）：断点续采（PRD F-02-05）——让 sidecar 继续处理
/// 上次快照里未入库的岗位，`file` 为上次 `stats.partial_file`（缺省方向工作区的 `crawl_partial.json`）。
/// 404（没有快照）· 400 `VALIDATION`（`file` 越界 / 快照不合法）· 409 `LOGIN_REQUIRED` · 其余同采集。
async fn start_process_partial(State(state): State<AppState>, JsonBody(body): JsonBody) -> Result<Json<Value>, AppError> {
    let project = body_project(&state, &body).await?;
    let file = match body.get("file") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err(AppError::validation("file 必须是字符串")),
    };
    Ok(ok(collection::start_process_partial(&state, project.id, file).await?))
}

/// `GET /login-state?project_id=`：方向登录状态（PRD F-09-03）；缺省当前方向，未选择方向 → 404。
async fn login_state(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = query_project_id(&q)?;
    let project = match project_id {
        Some(id) => state.require_project(id).await?,
        None => state.require_current_project().await?,
    };
    Ok(ok(login::login_state_view(&state, project.id).await?))
}

/// `GET /tasks/current`：`{task, latest_seq, login_state}`；`login_state` 为当前方向的登录状态视图，未选择方向为 `null`。
async fn current(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let task = service::current_view(&state).await?;
    let login_state = login::current_login_state(&state).await?;
    Ok(ok(json!({ "task": task, "latest_seq": state.task_events.latest_seq(), "login_state": login_state })))
}

/// `GET /tasks/events?since=<seq>`：全局任务事件补偿；`events_complete=false` 表示更早事件已淘汰，
/// 客户端应以 `current` + 历史接口校准（§9.3）。
async fn events(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let since = match q.get("since") {
        Some(v) => query_u64(v).ok_or_else(|| AppError::validation("since 必须是非负整数"))?,
        None => return Err(AppError::validation("缺少 since")),
    };
    let (events, complete) = state.task_events.replay_after(since);
    Ok(ok(json!({
        "since": since,
        "latest_seq": state.task_events.latest_seq(),
        "events": events,
        "events_complete": complete,
    })))
}

/// `GET /tasks/:id`
async fn get_one(State(state): State<AppState>, Id(id): Id) -> Result<Json<Value>, AppError> {
    Ok(ok(service::view_of(&state, id).await?))
}

/// `GET /tasks/:id/logs?since=<n>&limit=`：`{task_id, lines, next_since, eof}`。
async fn logs(
    State(state): State<AppState>,
    Id(id): Id,
    Query(q): Query<Value>,
) -> Result<Json<Value>, AppError> {
    let since = match q.get("since") {
        None | Some(Value::Null) => 0,
        Some(v) => query_u64(v).ok_or_else(|| AppError::validation("since 必须是非负整数"))?,
    };
    let limit = query_in_range(q.get("limit"), LOGS_DEFAULT, LOGS_MAX, "limit")? as usize;
    let row = service::require_task(&state, id).await?;
    let file = row.log_path.as_ref().map(|rel| state.paths.home.join(rel));
    let (lines, eof) = state.task_logs.tail(id, file.as_deref(), since, limit);
    let next_since = lines.last().map_or(since, |l: &LogLine| l.n);
    Ok(ok(json!({ "task_id": id, "lines": lines, "next_since": next_since, "eof": eof })))
}

/// `POST /tasks/:id/stop`：终态幂等 200；指定 id 不存在 404；运行中的是别的任务 409 `TASK_RUNNING`。
async fn stop_by_id(State(state): State<AppState>, Id(id): Id) -> Result<Json<Value>, AppError> {
    let outcome: StopOutcome = service::stop(&state, Some(id)).await?;
    Ok(ok(outcome))
}

/// `POST /tasks/current/stop`：停止当前任务（PRD F-02-04）——有任务则 `stopping:true`，空闲时 `{stopping:false, task:null}`。
/// 应用退出走 `POST /api/system/shutdown`，本端点永远不触发关闭。
async fn stop_current(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let outcome: StopOutcome = service::stop(&state, None).await?;
    Ok(ok(outcome))
}
