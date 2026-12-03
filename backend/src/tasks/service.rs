//! 任务服务层（ARCH §8.2、§9.2、§12.5）：`tasks` 行 → `TaskView`、入队落库、停止请求、启动孤儿对账。
//! 登录 / 采集执行器（后续提交）复用这里的 `enqueue` 与事件发布，`/ws/tasks`、REST 与 MCP 看到同一份视图。

use std::path::Path;

use serde::Serialize;
use serde_json::{json, Value};

use crate::error::AppError;
use crate::state::AppState;
use crate::storage::repos::projects::Project;
use crate::storage::repos::tasks::{TaskRepo, TaskRow};
use crate::tasks::events::{KIND_TASK_LOG, KIND_TASK_UPDATE};
use crate::tasks::logs::LogLine;
use crate::tasks::queue::{Progress, TaskKind, TaskStatus};
use crate::util::now_iso;

/// 审计 action：启动时把孤儿任务判失败。
pub const AUDIT_ORPHANED: &str = "task.orphaned";
/// 审计 action：用户请求停止任务。
pub const AUDIT_STOP_REQUEST: &str = "task.stop.request";

/// 任务视图（REST `data`、`task.update` 事件 payload、`/ws/tasks` 快照 `current` 共用）。
#[derive(Debug, Clone, Serialize)]
pub struct TaskView {
    pub id: i64,
    pub project_id: i64,
    pub project_name: String,
    pub kind: String,
    pub status: String,
    pub params: Value,
    /// 运行中任务取队列的实时进度；历史任务为全 0。
    pub progress: Progress,
    pub stats: Option<Value>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    /// 日志文件路径，相对 `<HOME>`。
    pub log_path: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

/// `POST /api/tasks/:id/stop` / `current/stop` 的响应。
#[derive(Debug, Serialize)]
pub struct StopOutcome {
    pub stopping: bool,
    pub task: Option<TaskView>,
}

/// 行 → 视图：当前运行中的任务以队列里的状态 / 进度为准（比 `tasks` 行更实时）。
pub fn task_view(state: &AppState, row: TaskRow) -> TaskView {
    let live = state.tasks.current().filter(|info| info.id == row.id);
    let live = live.as_ref();
    TaskView {
        id: row.id,
        project_id: row.project_id,
        project_name: row.project_name.unwrap_or_default(),
        kind: row.kind,
        status: live.map_or_else(|| row.status.clone(), |info| info.status.as_str().to_owned()),
        params: row.params_json,
        progress: live.map_or(Progress::default(), |info| info.progress),
        stats: row.stats_json,
        error_code: row.error_code,
        error_message: row.error_message,
        log_path: row.log_path,
        started_at: row.started_at,
        finished_at: row.finished_at,
    }
}

/// 发布 `task.update`（payload 为完整 `TaskView`），返回事件 seq。
pub fn publish_update(state: &AppState, view: &TaskView) -> u64 {
    state
        .task_events
        .publish(KIND_TASK_UPDATE, Some(view.id), Some(view.project_id), Some(&view.status), json!(view))
}

/// 读一行；不存在 → 404。
pub async fn require_task(state: &AppState, id: i64) -> Result<TaskRow, AppError> {
    state
        .db
        .with_conn(move |c| TaskRepo::get(c, id))
        .await?
        .ok_or_else(|| AppError::not_found(format!("任务 {id} 不存在")))
}

/// 读一行并转为视图。
pub async fn view_of(state: &AppState, id: i64) -> Result<TaskView, AppError> {
    let row = require_task(state, id).await?;
    Ok(task_view(state, row))
}

/// 当前运行中的任务（含实时进度）；没有 → `None`。
pub async fn current_view(state: &AppState) -> Result<Option<TaskView>, AppError> {
    let Some(info) = state.tasks.current() else { return Ok(None) };
    view_of(state, info.id).await.map(Some)
}

/// 插入 `queued` 行并发布 `task.update`（入队时序中「插入 tasks 行 → 发事件」一步，ADR-023）。
/// 日志文件放在方向工作区 `logs/tasks/<task_id>.log`，路径以相对 `<HOME>` 的形式存入行中。
pub async fn enqueue(state: &AppState, project: &Project, kind: TaskKind, params: Value) -> Result<TaskRow, AppError> {
    let (ts, kind_str, params, workspace_dir, project_id) =
        (now_iso(), kind.as_str(), params.to_string(), project.workspace_dir.clone(), project.id);
    let row = state
        .db
        .with_conn(move |c| {
            let id = TaskRepo::insert(c, project_id, kind_str, &params, None, Some(&ts))?;
            TaskRepo::set_log_path(c, id, &format!("{workspace_dir}/logs/tasks/{id}.log"))?;
            TaskRepo::get(c, id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)
        })
        .await?;
    publish_update(state, &task_view(state, row.clone()));
    Ok(row)
}

/// 追加一行任务日志（环形缓冲 + 文件）并发布 `task.log`；执行器对 sidecar `log` 事件与自身阶段行统一走这里。
/// `file` 为该任务日志文件的绝对路径（`paths.home.join(row.log_path)`）。
#[allow(clippy::too_many_arguments)]
pub fn append_log(
    state: &AppState,
    task_id: i64,
    project_id: i64,
    file: Option<&Path>,
    level: &str,
    message: &str,
    keyword: Option<&str>,
    city: Option<&str>,
) -> LogLine {
    let line = state.task_logs.append(task_id, file, level, message, keyword, city);
    // 信封 `status` 必带：取队列里的实时状态
    let status = state.tasks.current().filter(|info| info.id == task_id).map(|info| info.status.as_str());
    state
        .task_events
        .publish(KIND_TASK_LOG, Some(task_id), Some(project_id), status, json!(line));
    line
}

/// 请求停止：队列标记 `stopping` 并通知任务体，行状态同步、发事件、审计。
/// 没有运行中的任务：指定 id → 按历史行幂等响应（不存在 → 404）；未指定 → `task: null`。
/// 指定 id 与运行中的任务不同 → 409 `TASK_RUNNING{current}`。
pub async fn stop(state: &AppState, id: Option<i64>) -> Result<StopOutcome, AppError> {
    let Some(info) = state.tasks.cancel(id)? else {
        let task = match id {
            Some(id) => Some(view_of(state, id).await?),
            None => None,
        };
        return Ok(StopOutcome { stopping: false, task });
    };
    let row = require_task(state, info.id).await?;
    // 行仍为活动状态时置为 stopping；终态行（任务体已收尾、槽位尚未释放）不再改写
    if TaskStatus::parse(&row.status).is_none_or(|s| !s.is_terminal()) {
        state
            .db
            .with_conn(move |c| TaskRepo::set_status(c, info.id, TaskStatus::Stopping.as_str()))
            .await?;
    }
    let view = task_view(state, row);
    state
        .audit
        .record(AUDIT_STOP_REQUEST, Some(&info.id.to_string()), Some(info.project_id), None, "ok", json!({ "kind": info.kind.as_str() }))
        .await?;
    publish_update(state, &view);
    Ok(StopOutcome { stopping: true, task: Some(view) })
}

/// 启动对账（ARCH §12.5）：上次进程遗留的 `queued / running / stopping` 全部判为 `failed(TASK_ORPHANED)`，
/// 逐条审计并通过 `/ws/tasks` 通知；不自动续跑。
pub async fn reconcile_orphans(state: &AppState) -> Result<Vec<TaskView>, AppError> {
    let ts = now_iso();
    let rows = state.db.with_conn(move |c| TaskRepo::fail_orphans(c, &ts)).await?;
    for row in &rows {
        state
            .audit
            .record(
                AUDIT_ORPHANED,
                Some(&row.id.to_string()),
                Some(row.project_id),
                None,
                "ok",
                json!({ "kind": row.kind, "started_at": row.started_at, "error_code": row.error_code }),
            )
            .await?;
    }
    let views: Vec<TaskView> = rows.into_iter().map(|row| task_view(state, row)).collect();
    for view in &views {
        publish_update(state, view);
    }
    Ok(views)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_outcome_serializes_task_or_null() {
        let v = serde_json::to_value(StopOutcome { stopping: false, task: None }).unwrap();
        assert_eq!(v, json!({ "stopping": false, "task": null }));
    }
}
