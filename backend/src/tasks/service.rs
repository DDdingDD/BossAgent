//! 任务服务层（ARCH §8.2、§8.3、§9.2、§12.5）：`tasks` 行 → `TaskView`、入队 / 启动落库、停止请求、启动孤儿对账，
//! 以及任务体共用设施——sidecar 保证存活（[`ensure_sidecar`]）、事件循环（[`dispatch_sidecar`]，`jobs_batch` 交给
//! [`BatchSink`]）、终态收尾（[`finish`]）。登录 / 采集执行器（`login.rs` / `collection.rs`）复用这里的一切，
//! `/ws/tasks`、REST 与 MCP 看到同一份视图。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio::sync::watch;

use crate::browser::instance::BrowserInstance;
use crate::browser_lock::LockGuard;
use crate::error::{AppError, ErrorCode};
use crate::state::AppState;
use crate::storage::repos::projects::Project;
use crate::storage::repos::tasks::{TaskRepo, TaskRow};
use crate::tasks::events::{KIND_TASK_LOG, KIND_TASK_UPDATE};
use crate::tasks::logs::LogLine;
use crate::tasks::queue::{Progress, RunningTask, TaskInfo, TaskKind, TaskSlot, TaskStatus};
use crate::tasks::sidecar::{DoneOutcome, ExportedCookie, LoginState, SidecarClient, SidecarCommand, SidecarEvent, STOP_GRACE, STOP_REPLY_DEADLINE};
use crate::util::now_iso;

/// 审计 action：启动时把孤儿任务判失败。
pub const AUDIT_ORPHANED: &str = "task.orphaned";
/// 审计 action：用户请求停止任务。
pub const AUDIT_STOP_REQUEST: &str = "task.stop.request";

/// `tasks.error_code`：登录超时（Rust 硬上限或 sidecar `LOGIN_TIMEOUT`）。
pub const ERROR_LOGIN_TIMEOUT: &str = "LOGIN_TIMEOUT";
/// `tasks.error_code`：`stop` 后 sidecar 未在期限内回 `done{stopped:true}`。
pub const ERROR_STOP_TIMEOUT: &str = "STOP_TIMEOUT";
/// `tasks.error_code`：sidecar 进程在任务执行中退出 / 管道关闭。
pub const ERROR_SIDECAR_EXITED: &str = "SIDECAR_EXITED";
/// `tasks.error_code`：采集超过硬上限（Rust 兜底）。
pub const ERROR_COLLECTION_TIMEOUT: &str = "TIMEOUT";
/// `tasks.error_code`：sidecar 输出累计无法解析达到 [`PROTOCOL_ERROR_LIMIT`]，任务已停止并重启 sidecar。
pub const ERROR_SIDECAR_PROTOCOL: &str = "SIDECAR_PROTOCOL";
/// sidecar 的广播订阅已溢出：可能丢岗位批次 / Cookie / 终态，任务必须失败并重启 sidecar，不能静默继续。
pub const ERROR_SIDECAR_EVENT_LOST: &str = "SIDECAR_EVENT_LOST";

/// 登录锁租约（秒）：获取时 10 min，任务体每 [`TaskLimits::lease_renew`] 续一次（ARCH §8.3）。
pub const LOGIN_LEASE_SECS: i64 = 600;
/// 采集任务硬上限（ARCH §9.6：collection 6 h；登录为 10 min，见 [`TaskLimits::login_timeout`]）。
pub const COLLECTION_TIMEOUT: Duration = Duration::from_secs(6 * 3600);
/// sidecar stdout 不是合法事件行的累计上限：达到即发 `stop` 并判 `SIDECAR_PROTOCOL`（sidecar 输出不可信）。
pub const PROTOCOL_ERROR_LIMIT: u64 = 100;
/// 进度事件发布节流下限。
const PROGRESS_THROTTLE: Duration = Duration::from_millis(500);

/// 任务体时限：登录硬上限 10 min（sidecar 同样以此报 `LOGIN_TIMEOUT`，Rust 兜底）；采集硬上限 6 h；`stop` 后等
/// sidecar 回 `done{stopped:true}` 的期限，超时判 `STOP_TIMEOUT` 并重启 sidecar；租约续期间隔（兼作 sidecar 输出质量
/// 巡检间隔）。测试可缩短。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskLimits {
    pub login_timeout: Duration,
    pub collection_timeout: Duration,
    pub stop_reply_deadline: Duration,
    pub lease_renew: Duration,
}

impl Default for TaskLimits {
    fn default() -> Self {
        Self { login_timeout: Duration::from_secs(600), collection_timeout: COLLECTION_TIMEOUT, stop_reply_deadline: STOP_REPLY_DEADLINE, lease_renew: Duration::from_secs(60) }
    }
}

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

/// 保证 sidecar 存活：正在运行且管道未关 → 直接返回句柄；否则有序停掉旧句柄后重新拉起并替换
/// `AppState.sidecar`（写锁内双检，避免并发重启）。拉起失败 → 503 `SIDECAR_UNAVAILABLE`，不占用队列与锁。
pub async fn ensure_sidecar(state: &AppState) -> Result<SidecarClient, AppError> {
    {
        let current = state.sidecar.read().await;
        if current.running() && !current.is_closed() {
            return Ok(current.clone());
        }
    }
    let mut current = state.sidecar.write().await;
    if current.running() && !current.is_closed() {
        return Ok(current.clone());
    }
    let _ = current.shutdown().await;
    let python = state.env_report.read().await.python.clone();
    let client = SidecarClient::start_for(&state.paths, &python).await?;
    *current = client.clone();
    Ok(client)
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

/// 登记运行中的任务（入队时序最后一步）：`launch`（队列）→ 行置 `running` → 发 `task.update`。
/// 返回停止信号接收端，随 [`TaskRunCtx::cancel`] 交给任务体。执行器与测试的假任务共用此时序。
pub async fn launch(state: &AppState, slot: &TaskSlot, row: &TaskRow, kind: TaskKind) -> watch::Receiver<bool> {
    let rx = state.tasks.launch(
        slot,
        RunningTask::new(TaskInfo {
            id: row.id,
            kind,
            project_id: row.project_id,
            status: TaskStatus::Running,
            started_at: row.started_at.clone().unwrap_or_default(),
            progress: Progress::default(),
        }),
    );
    let (id, running) = (row.id, TaskStatus::Running.as_str());
    if let Err(e) = state.db.with_conn(move |c| TaskRepo::set_status(c, id, running)).await {
        tracing::warn!(task_id = row.id, error = %e, "set task running failed");
    }
    if let Ok(view) = view_of(state, row.id).await {
        publish_update(state, &view);
    }
    rx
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
    // 只在行仍为活动状态时置为 stopping：任务体可能已在 cancel 与写行之间写完终态，条件更新不会覆盖；
    // 写后重读，响应视图与事件反映真实状态
    let id = info.id;
    state.db.with_conn(move |c| TaskRepo::mark_stopping(c, id)).await?;
    let row = require_task(state, info.id).await?;
    let view = task_view(state, row);
    state
        .audit
        .record(AUDIT_STOP_REQUEST, Some(&info.id.to_string()), Some(info.project_id), None, "ok", json!({ "kind": info.kind.as_str() }))
        .await?;
    publish_update(state, &view);
    Ok(StopOutcome { stopping: true, task: Some(view) })
}

/// 应用退出的任务收尾：先请求活动任务停止，再等待任务体落终态并释放浏览器锁 / 槽位。
/// 返回是否已空闲；超时只记录并交回主流程强杀 sidecar，不能让退出无限等待。
pub async fn stop_for_shutdown(state: &AppState) -> bool {
    if let Err(e) = stop(state, None).await {
        tracing::warn!(error = %e, "request task stop during shutdown failed");
    }
    let wait = state.task_limits.stop_reply_deadline + STOP_GRACE + Duration::from_secs(1);
    match tokio::time::timeout(wait, state.tasks.wait_idle()).await {
        Ok(()) => true,
        Err(_) => {
            tracing::error!(timeout_ms = wait.as_millis(), current = ?state.tasks.current(), "task did not stop before shutdown deadline");
            false
        }
    }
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

// ---------------------------------------------------------------------------
// 任务体共用设施（登录 / 采集执行器）
// ---------------------------------------------------------------------------

/// 任务体上下文：队列槽位、浏览器锁守卫、取消信号与 sidecar 事件累积的状态。字段按 drop 顺序声明——
/// `lock` 先于 `slot` 释放（ARCH §8.3：锁在任务体内，终态时先释放锁再释放槽位）。
pub struct TaskRunCtx {
    pub task_id: i64,
    pub project_id: i64,
    pub kind: TaskKind,
    /// 日志文件绝对路径（`paths.home.join(row.log_path)`）。
    pub log_file: Option<PathBuf>,
    /// CDP 端口与 Chrome profile 目录：`login_state{pending, pid}` 到达时据此登记实例。
    pub cdp_port: u16,
    pub profile_dir: PathBuf,
    /// 停止信号（`stop()` 置 `stopping` 后为 `true`）。
    pub cancel: watch::Receiver<bool>,
    pub progress: Progress,
    /// sidecar `login_state` 事件报告的 Cookie 到期时间（桶内各项均无到期时用于持久化）。
    pub cookie_expires_at: Option<String>,
    /// sidecar `cookies` 事件：值仅内存，任务体在终态前据此刷新 CookieJar（`ExportedCookie` 的 Debug 已遮蔽值）。
    pub cookies: Option<Vec<ExportedCookie>>,
    pub lock: LockGuard,
    pub slot: TaskSlot,
}

/// [`dispatch_sidecar`] 的结论。
#[derive(Debug)]
pub enum Outcome {
    /// sidecar 回 `done`（非停止确认；采集统计在 `stats`）。
    Done(DoneOutcome),
    /// sidecar 回 `error`（已映射为 [`AppError`]，`details.task_code` 为任务错误码）或任务体自身失败。
    Error(AppError),
    /// 用户 stop 后 sidecar 以 `done{stopped:true}` 确认（采集停止时带统计与可能的 partial 文件）。
    Cancelled(DoneOutcome),
    /// sidecar 进程退出 / 管道关闭（`failed(SIDECAR_EXITED)`）。
    SidecarExited,
}

/// 任务终态（[`finish`] 的输入）。
#[derive(Debug)]
pub struct Finish {
    pub status: TaskStatus,
    pub error: Option<AppError>,
    pub stats: Option<Value>,
}

impl Finish {
    pub fn done(stats: Option<Value>) -> Self {
        Self { status: TaskStatus::Done, error: None, stats }
    }

    pub fn stopped(stats: Option<Value>) -> Self {
        Self { status: TaskStatus::Stopped, error: None, stats }
    }

    pub fn failed(error: AppError) -> Self {
        Self { status: TaskStatus::Failed, error: Some(error), stats: None }
    }

    /// 失败但仍带统计（采集：已入库的岗位不因任务失败而回滚）。
    pub fn failed_with(error: AppError, stats: Option<Value>) -> Self {
        Self { status: TaskStatus::Failed, error: Some(error), stats }
    }
}

/// `jobs_batch` 的处理方（采集执行器 `collection::ingest`）：每批到达即入库；返回 `Err` 表示任务以此失败。
/// 登录任务不会收到批次，用 `()` 作为空处理方。
#[allow(async_fn_in_trait)]
pub trait BatchSink {
    async fn on_batch(&mut self, ctx: &mut TaskRunCtx, items: Vec<Value>) -> Result<(), AppError>;
}

impl BatchSink for () {
    async fn on_batch(&mut self, _ctx: &mut TaskRunCtx, _items: Vec<Value>) -> Result<(), AppError> {
        Ok(())
    }
}

/// 失败原因 → `tasks.error_code`：优先 `details.task_code`（任务层显式给出的稳定键），否则 `AppError.code`。
pub fn failure_code(err: &AppError) -> &str {
    err.details.get("task_code").and_then(Value::as_str).unwrap_or_else(|| err.code.as_str())
}

/// 带任务错误码的错误（`details.task_code` 供 [`failure_code`] 读取）。
pub fn with_task_code(mut err: AppError, task_code: &str) -> AppError {
    if !err.details.is_object() {
        err.details = json!({});
    }
    err.details["task_code"] = json!(task_code);
    err
}

/// 登录硬上限到期（Rust 兜底，sidecar 自己也会报 `LOGIN_TIMEOUT`）。
pub fn login_timeout() -> AppError {
    with_task_code(AppError::new(ErrorCode::LoginRequired, crate::tasks::sidecar::LOGIN_TIMEOUT_MESSAGE), ERROR_LOGIN_TIMEOUT)
}

/// 采集硬上限到期（Rust 兜底）。
pub fn collection_timeout() -> AppError {
    with_task_code(AppError::internal("采集超过 6 小时上限，已请求停止"), ERROR_COLLECTION_TIMEOUT)
}

/// sidecar 输出累计 `count` 条无法解析（≥ [`PROTOCOL_ERROR_LIMIT`]）。
pub fn protocol_errors_exceeded(count: u64) -> AppError {
    with_task_code(AppError::internal(format!("sidecar 输出累计 {count} 条无法解析，已请求停止并重启 sidecar")), ERROR_SIDECAR_PROTOCOL)
}

/// sidecar 事件订阅溢出：无法证明岗位批次、Cookie 与终态完整，必须显式失败。
pub fn sidecar_events_lost(count: u64) -> AppError {
    with_task_code(AppError::internal(format!("sidecar 事件订阅溢出，已丢失 {count} 条事件；任务失败并将重启 sidecar，请重试")), ERROR_SIDECAR_EVENT_LOST)
}

/// `stop` 后 sidecar 未在期限内确认。
pub fn stop_timeout() -> AppError {
    with_task_code(AppError::internal("sidecar 未在期限内确认停止，已重启 sidecar"), ERROR_STOP_TIMEOUT)
}

/// sidecar 在任务执行中退出。
pub fn sidecar_exited() -> AppError {
    with_task_code(AppError::sidecar_unavailable("Python sidecar 在任务执行中退出"), ERROR_SIDECAR_EXITED)
}

/// 向 sidecar 下发命令并处理事件直到终态（登录 / 采集共用）：
/// - 先订阅再发送；`request()` 以「`hard_timeout` + 停止确认期限」为超时，`done` / `error{id}` 到达即结束；
/// - `log` → 任务日志；`progress` → 队列进度 + 节流（≥ 500 ms）发 `task.update`；`login_state{pending, pid}` → 登记
///   Chrome 实例 + 续租；`login_state` / `cookies` → 暂存在 `ctx` 供任务体终态前处理；`jobs_batch` → [`BatchSink`]；
/// - 取消：行已在 `stop()` 置 `stopping`，这里发 `stop{id:None}`，等 `done{stopped:true}` ≤ `stop_reply_deadline`，
///   超时 → `Error(STOP_TIMEOUT)`（调用方据此重启 sidecar）；
/// - 硬上限 `hard_timeout` 到达 → 发 `stop`、有界关闭 sidecar（下次任务由 `ensure_sidecar` 重拉）并返回
///   `Error(LOGIN_TIMEOUT | TIMEOUT)`；sidecar 退出 → [`Outcome::SidecarExited`]；
///   输出无法解析累计 ≥ [`PROTOCOL_ERROR_LIMIT`] → 发 `stop` 并 `Error(SIDECAR_PROTOCOL)`（巡检随租约 tick）。
pub async fn dispatch_sidecar<S: BatchSink>(
    state: &AppState,
    sidecar: SidecarClient,
    cmd: SidecarCommand,
    ctx: &mut TaskRunCtx,
    hard_timeout: Duration,
    sink: &mut S,
) -> Outcome {
    let limits = state.task_limits;
    let mut cancel = ctx.cancel.clone();
    let mut events = sidecar.subscribe();
    let request = sidecar.request(cmd, hard_timeout + limits.stop_reply_deadline);
    tokio::pin!(request);
    let mut renew = tokio::time::interval(limits.lease_renew);
    renew.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let hard_deadline = tokio::time::sleep(hard_timeout);
    tokio::pin!(hard_deadline);
    let (mut stopping, mut stop_deadline_at) = (false, None::<Instant>);
    let mut last_publish = Instant::now() - PROGRESS_THROTTLE;

    loop {
        // 按声明顺序轮询：命令先真正写进 stdin 通道，之后取消分支发出的 `stop` 才不会抢先于 `login` / `collect`
        // 到达 sidecar（紧跟着启动就点停止时，反序会让 sidecar 先清掉停止标志再开跑，直到 STOP_TIMEOUT）。
        // 取消分支排在事件分支之前：事件再密集也不会饿死停止请求。
        tokio::select! {
            biased;
            r = &mut request => {
                // `cookies` / `jobs_batch` 先于 `done` 入通道，但本分支可能先被唤醒：把已缓冲的事件处理完再定论
                if let Err(e) = drain_events(state, ctx, &mut events, &mut last_publish, sink).await {
                    return Outcome::Error(e);
                }
                return match r {
                    // 采集停止确认是 done{stats.stopped:true}，登录是 done{data.stopped:true}
                    Ok(done) if stopping && (done.data["stopped"] == json!(true) || done.stats.stopped) => Outcome::Cancelled(done),
                    Ok(done) => Outcome::Done(done),
                    Err(_) if sidecar.is_closed() || !sidecar.running() => Outcome::SidecarExited,
                    Err(e) => Outcome::Error(e),
                };
            }
            _ = cancel.changed() => {
                if !stopping {
                    stopping = true;
                    append_log(state, ctx.task_id, ctx.project_id, ctx.log_file.as_deref(), "info", "已请求停止，等待 sidecar 确认…", None, None);
                    if let Err(e) = sidecar.send(SidecarCommand::Stop { id: None }).await {
                        return Outcome::Error(e);
                    }
                    stop_deadline_at = Some(Instant::now() + limits.stop_reply_deadline);
                }
            }
            ev = events.recv() => match ev {
                Ok(event) => {
                    if let Err(e) = apply_event(state, ctx, event, &mut last_publish, sink).await {
                        return Outcome::Error(e);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => return Outcome::Error(sidecar_events_lost(n)),
                Err(broadcast::error::RecvError::Closed) => return Outcome::SidecarExited,
            },
            _ = renew.tick() => {
                // sidecar 输出不可信：垃圾行不产生事件，只能在这里巡检
                let bad = sidecar.protocol_errors();
                if bad >= PROTOCOL_ERROR_LIMIT {
                    append_log(state, ctx.task_id, ctx.project_id, ctx.log_file.as_deref(), "error", &format!("sidecar 输出累计 {bad} 条无法解析，已请求停止"), None, None);
                    let _ = sidecar.send(SidecarCommand::Stop { id: None }).await;
                    return Outcome::Error(protocol_errors_exceeded(bad));
                }
                if ctx.lock.owner().lease_expires_at.is_some() {
                    ctx.lock.renew(LOGIN_LEASE_SECS);
                }
            }
            _ = &mut hard_deadline, if !stopping => {
                let _ = sidecar.send(SidecarCommand::Stop { id: None }).await;
                // 工作线程可能卡在不可中断的导入 / 浏览器调用，不能确认 stop；硬超时必须有界回收，
                // 否则 sidecar 的 active 名额会永久卡住后续任务。已登记 Chrome 不在此关闭。
                if let Err(e) = sidecar.shutdown().await {
                    tracing::warn!(task_id = ctx.task_id, error = %e, "sidecar shutdown after hard timeout failed");
                }
                return Outcome::Error(if ctx.kind == TaskKind::Collection { collection_timeout() } else { login_timeout() });
            }
            _ = async {
                match stop_deadline_at {
                    Some(at) => {
                        tokio::time::sleep_until(at.into()).await;
                    }
                    None => std::future::pending::<()>().await,
                }
            }, if stopping => {
                return Outcome::Error(stop_timeout());
            }
        }
    }
}

/// `request` 唤醒后处理已广播但尚未读取的事件（`cookies` / `jobs_batch` 先于 `done` 入通道，否则可能漏读）。
async fn drain_events<S: BatchSink>(
    state: &AppState,
    ctx: &mut TaskRunCtx,
    events: &mut broadcast::Receiver<SidecarEvent>,
    last_publish: &mut Instant,
    sink: &mut S,
) -> Result<(), AppError> {
    loop {
        match events.try_recv() {
            Ok(event) => apply_event(state, ctx, event, last_publish, sink).await?,
            Err(broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed) => return Ok(()),
            Err(broadcast::error::TryRecvError::Lagged(n)) => return Err(sidecar_events_lost(n)),
        }
    }
}

/// 处理一条 sidecar 事件（登录 / 采集通用部分）；返回 `Err` 表示任务应以此失败。
async fn apply_event<S: BatchSink>(
    state: &AppState,
    ctx: &mut TaskRunCtx,
    event: SidecarEvent,
    last_publish: &mut Instant,
    sink: &mut S,
) -> Result<(), AppError> {
    let file = ctx.log_file.as_deref();
    match event {
        SidecarEvent::Log { level, message, keyword, city, .. } => {
            append_log(state, ctx.task_id, ctx.project_id, file, log_level(&level), &message, keyword.as_deref(), city.as_deref());
        }
        SidecarEvent::Progress { keyword_index, keyword_total, city_index, city_total, collected, added, scrolls, .. } => {
            let progress = Progress { keyword_index, keyword_total, city_index, city_total, collected, added, scrolls: scrolls.unwrap_or(0), ..ctx.progress };
            if state.tasks.set_progress(ctx.task_id, progress) {
                ctx.progress = progress;
                if last_publish.elapsed() >= PROGRESS_THROTTLE {
                    *last_publish = Instant::now();
                    if let Ok(view) = view_of(state, ctx.task_id).await {
                        publish_update(state, &view);
                    }
                }
            }
        }
        SidecarEvent::LoginState { state: login, pid, cookie_expires_at, .. } => {
            if cookie_expires_at.is_some() {
                ctx.cookie_expires_at = cookie_expires_at;
            }
            match login {
                LoginState::Pending => {
                    let Some(pid) = pid else {
                        append_log(state, ctx.task_id, ctx.project_id, file, "warn", "sidecar 报告 Chrome 已启动但未带 pid，实例不登记", None, None);
                        return Ok(());
                    };
                    let instance = state.browsers.register(BrowserInstance::new(ctx.cdp_port, pid, ctx.project_id, ctx.profile_dir.clone()));
                    if ctx.lock.owner().lease_expires_at.is_some() {
                        ctx.lock.renew(LOGIN_LEASE_SECS);
                    }
                    append_log(state, ctx.task_id, ctx.project_id, file, "info", &format!("Chrome 已启动（pid {}，CDP 端口 {}）", instance.pid, instance.port), None, None);
                }
                LoginState::Ok => {
                    append_log(state, ctx.task_id, ctx.project_id, file, "info", "BOSS 登录态已确认", None, None);
                }
                LoginState::Expired => {
                    append_log(state, ctx.task_id, ctx.project_id, file, "warn", "sidecar 报告登录态已失效", None, None);
                }
                LoginState::Unknown => {
                    append_log(state, ctx.task_id, ctx.project_id, file, "info", "sidecar 报告登录态未知", None, None);
                }
            }
        }
        SidecarEvent::Cookies { items, .. } => {
            // 只记 cookie 名，值绝不进日志（ARCH §11.5）
            let names: Vec<&str> = items.iter().map(|c| c.name.as_str()).collect();
            append_log(state, ctx.task_id, ctx.project_id, file, "info", &format!("已导出 {} 项 Cookie（{}）", items.len(), names.join("、")), None, None);
            ctx.cookies = Some(items);
        }
        // 批次入库由采集执行器负责（登录任务的空处理方直接丢弃）
        SidecarEvent::JobsBatch { items, .. } => sink.on_batch(ctx, items).await?,
        SidecarEvent::Done { id, .. } | SidecarEvent::OcrResult { id, .. } => {
            tracing::debug!(%id, "sidecar done for another command");
        }
        SidecarEvent::Error { id: None, code, message, .. } => {
            append_log(state, ctx.task_id, ctx.project_id, file, "error", &format!("sidecar 报告错误（{code:?}）：{message}"), None, None);
        }
        // 带 id 的 error 由 request() 唤醒
        SidecarEvent::Error { .. } => {}
    }
    Ok(())
}

/// sidecar 日志级别归一（输出不可信）：未知级别按 `info`。
fn log_level(level: &str) -> &str {
    match level.trim().to_ascii_lowercase().as_str() {
        "debug" => "debug",
        "warn" | "warning" => "warn",
        "error" => "error",
        _ => "info",
    }
}

/// 终态收尾（执行器统一出口）：写 `tasks` 行 → 队列状态 → 失败时追加错误日志 → 发 `task.update` →
/// 释放浏览器锁（广播 `browser_lock.released`）→ 释放槽位。返回终态视图。
pub async fn finish(state: &AppState, ctx: TaskRunCtx, finish: Finish) -> Result<TaskView, AppError> {
    let TaskRunCtx { task_id, project_id, log_file, lock, slot, .. } = ctx;
    let result = write_terminal(state, task_id, project_id, log_file.as_deref(), finish).await;
    // 顺序固定：先锁后槽位——反向会让下一个任务先拿到槽位却撞上尚未释放的锁
    drop(lock);
    drop(slot);
    result
}

/// 终态落库与通知（不含锁 / 槽位释放）。
async fn write_terminal(
    state: &AppState,
    task_id: i64,
    project_id: i64,
    log_file: Option<&Path>,
    finish: Finish,
) -> Result<TaskView, AppError> {
    let ts = now_iso();
    let status = finish.status.as_str();
    let (code, message) = match &finish.error {
        Some(err) => {
            let code = failure_code(err);
            append_log(state, task_id, project_id, log_file, "error", &format!("{}（{code}）", err.message), None, None);
            (Some(code.to_owned()), Some(err.message.clone()))
        }
        None => (None, None),
    };
    let stats = finish.stats.as_ref().map(Value::to_string);
    let row = state
        .db
        .with_conn(move |c| {
            TaskRepo::finish(c, task_id, status, code.as_deref(), message.as_deref(), stats.as_deref(), &ts)?;
            TaskRepo::get(c, task_id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)
        })
        .await?;
    state.tasks.set_status(task_id, finish.status);
    let view = task_view(state, row);
    publish_update(state, &view);
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_outcome_serializes_task_or_null() {
        let v = serde_json::to_value(StopOutcome { stopping: false, task: None }).unwrap();
        assert_eq!(v, json!({ "stopping": false, "task": null }));
    }

    #[test]
    fn task_codes_come_from_details_and_limits_default_to_spec() {
        let e = login_timeout();
        assert_eq!((e.code, failure_code(&e)), (ErrorCode::LoginRequired, "LOGIN_TIMEOUT"));
        let e = stop_timeout();
        assert_eq!((e.code, failure_code(&e)), (ErrorCode::Internal, "STOP_TIMEOUT"));
        let e = sidecar_exited();
        assert_eq!((e.code, failure_code(&e)), (ErrorCode::SidecarUnavailable, "SIDECAR_EXITED"));
        // 无 task_code 的错误退回 AppError.code
        assert_eq!(failure_code(&AppError::boss_account_mismatch(1, 2)), "BOSS_ACCOUNT_MISMATCH");
        let limits = TaskLimits::default();
        assert_eq!((limits.login_timeout, limits.stop_reply_deadline, limits.lease_renew), (Duration::from_secs(600), STOP_REPLY_DEADLINE, Duration::from_secs(60)));
        assert_eq!(log_level("WARNING"), "warn");
        assert_eq!(log_level("verbose"), "info");
    }

    #[tokio::test]
    async fn lagged_sidecar_events_fail_instead_of_silently_draining() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::test_support::make_state(dir.path(), None, None, 43127);
        let slot = state.tasks.reserve().unwrap();
        let lock = state
            .browser_lock
            .try_acquire(crate::browser_lock::Owner::new(crate::browser_lock::LockKind::Collection, 1, Some(7), None), &state.task_events)
            .unwrap();
        let (_cancel_tx, cancel) = watch::channel(false);
        let mut ctx = TaskRunCtx {
            task_id: 7,
            project_id: 1,
            kind: TaskKind::Collection,
            log_file: None,
            cdp_port: 9333,
            profile_dir: PathBuf::new(),
            cancel,
            progress: Progress::default(),
            cookie_expires_at: None,
            cookies: None,
            lock,
            slot,
        };
        let (tx, mut events) = broadcast::channel(2);
        for i in 0..4 {
            tx.send(SidecarEvent::Log { seq: i, level: "info".into(), message: format!("event {i}"), keyword: None, city: None }).unwrap();
        }

        let err = drain_events(&state, &mut ctx, &mut events, &mut Instant::now(), &mut ()).await.unwrap_err();
        assert_eq!(failure_code(&err), ERROR_SIDECAR_EVENT_LOST);
        assert!(err.message.contains("丢失 2 条事件"), "{err}");
    }
}
