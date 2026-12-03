//! 任务 REST（ARCH §9.2「任务」）：当前 / 历史 / 事件补偿 / 日志增量 / 停止。
//!
//! 启动登录 / 采集任务的端点随执行器加入。`POST /tasks/current/stop` 目前仍触发应用优雅关闭（M0 口径），
//! 拆分为 `POST /api/system/shutdown` 在下一提交完成（ADR-023，D1）。

use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

use super::{ok, query_project_id, query_u64, Id};
use crate::error::AppError;
use crate::state::AppState;
use crate::tasks::logs::LogLine;
use crate::tasks::service::{self, StopOutcome, TaskView};

pub const LIST_DEFAULT: u64 = 20;
pub const LIST_MAX: u64 = 100;
pub const LOGS_DEFAULT: u64 = 200;
pub const LOGS_MAX: u64 = 2000;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/tasks", get(list))
        .route("/tasks/current", get(current))
        .route("/tasks/current/stop", axum::routing::post(stop_current))
        .route("/tasks/events", get(events))
        .route("/tasks/{id}", get(get_one))
        .route("/tasks/{id}/logs", get(logs))
        .route("/tasks/{id}/stop", axum::routing::post(stop_by_id))
}

fn query_in_range(v: Option<&Value>, default: u64, max: u64, name: &str) -> Result<u64, AppError> {
    match v {
        None | Some(Value::Null) => Ok(default),
        Some(raw) => query_u64(raw)
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| AppError::validation(format!("{name} 必须是 1–{max} 的整数"))),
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

/// `GET /tasks/current`：`{task, latest_seq, login_state}`。`login_state` 随统一账号（后续提交）填充。
async fn current(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let task = service::current_view(&state).await?;
    Ok(ok(json!({ "task": task, "latest_seq": state.task_events.latest_seq(), "login_state": null })))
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

/// `POST /tasks/current/stop`：M0 口径——优雅关闭整个应用（停 Pi / sidecar、刷日志、退出）；
/// Electron 随后仍按协议 `taskkill` 兜底。改为「只停当前任务」见下一提交（D1）。
async fn stop_current(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    state.audit.record("app.stop.request", None, None, None, "ok", json!({})).await?;
    tracing::info!("shutdown requested via POST /api/tasks/current/stop");
    state.shutdown.trigger();
    Ok(ok(json!({ "stopping": true })))
}
