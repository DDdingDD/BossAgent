//! 登录任务执行器（ARCH §7.5、§8.3、§11.5；ADR-016 统一账号、ADR-023 入队时序）与登录状态视图。
//!
//! [`start_login`]：保证 sidecar → reserve 槽位 → `try_acquire(Login, 10 min 租约)` → CDP 预检 → 插 `queued` 行 →
//! 发事件 → launch → spawn 任务体；任一早期失败按逆序释放（锁 → 槽位）。任务体经 [`service::dispatch_sidecar`]
//! 驱动 sidecar `login`，成功后以 `getUserInfo` 读取稳定账号 ID，绑定 / 复核 `boss.account_id`，再更新方向 Cookie 桶。
//! Cookie 值只在 [`bind_account`] 内经过内存，不进日志 / 审计 / 任何响应。
//! 登录态门禁（[`login_snapshot`]）与作废（[`invalidate_login`]）供采集执行器复用。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::json;
use time::OffsetDateTime;
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::browser::cdp::{self, Preflight};
use crate::browser_lock::{LockKind, Owner};
use crate::error::AppError;
use crate::state::AppState;
use crate::storage::repos::settings::{SettingsRepo, KEY_BOSS_ACCOUNT_ID};
use crate::tasks::queue::{Progress, TaskKind};
use crate::tasks::service::{self, Finish, Outcome, TaskRunCtx, TaskView};
use crate::tasks::sidecar::{ExportedCookie, SidecarClient, SidecarCommand};
use crate::util::now_iso;
use crate::zhipin::cookies::{
    cookie_expires_key, derive_status, is_boss_cookie_domain, is_safe_cookie_value, parse_iso, CookieBucket, LoginSnapshot,
    LoginStatus, COOKIE_NAMES, MAX_SUBMITTED_COOKIES,
};
use crate::zhipin::user::UserInfo;

/// 审计 action：首次登录绑定统一账号。
pub const AUDIT_ACCOUNT_BIND: &str = "account.bind";
/// 审计 action：登录账号与已绑定账号不一致，拒绝换绑。
pub const AUDIT_ACCOUNT_MISMATCH: &str = "account.mismatch";
/// 方向的 Chrome profile 目录名（`<HOME>/projects/p_<id>/.chrome_profile`）。
pub const PROFILE_DIR_NAME: &str = ".chrome_profile";

/// 方向的 Chrome profile 目录。
pub fn profile_dir(state: &AppState, project_id: i64) -> PathBuf {
    state.paths.project_workspace(project_id).join(PROFILE_DIR_NAME)
}

/// 等待 Electron 主进程提交 Cookie 的应用内登录任务。值只经一次性内存通道，不进任务参数或持久化。
#[derive(Default)]
pub struct InAppLoginRegistry {
    pending: Mutex<HashMap<i64, PendingInAppLogin>>,
}

struct PendingInAppLogin {
    project_id: i64,
    sender: oneshot::Sender<Vec<ExportedCookie>>,
}

/// 任务体持有的登记守卫：正常、取消、超时或 panic 退出都会移除待提交项。
pub struct InAppLoginRegistration {
    registry: Arc<InAppLoginRegistry>,
    task_id: i64,
}

impl Drop for InAppLoginRegistration {
    fn drop(&mut self) {
        self.registry.pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&self.task_id);
    }
}

impl InAppLoginRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn register(self: &Arc<Self>, task_id: i64, project_id: i64) -> (oneshot::Receiver<Vec<ExportedCookie>>, InAppLoginRegistration) {
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().unwrap_or_else(|p| p.into_inner()).insert(task_id, PendingInAppLogin { project_id, sender });
        (receiver, InAppLoginRegistration { registry: self.clone(), task_id })
    }

    fn ensure_pending(&self, task_id: i64, project_id: i64) -> Result<(), AppError> {
        let pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        match pending.get(&task_id) {
            Some(item) if item.project_id == project_id => Ok(()),
            _ => Err(AppError::cookie_not_ready("应用内登录任务已结束或方向不匹配，请重新发起登录")),
        }
    }

    fn submit(&self, task_id: i64, project_id: i64, items: Vec<ExportedCookie>) -> Result<(), AppError> {
        let sender = {
            let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
            match pending.get(&task_id) {
                Some(item) if item.project_id == project_id => pending.remove(&task_id).map(|item| item.sender),
                _ => None,
            }
        }
        .ok_or_else(|| AppError::cookie_not_ready("应用内登录任务已接受 Cookie 或已经结束，请勿重复提交"))?;
        sender
            .send(items)
            .map_err(|_| AppError::cookie_not_ready("应用内登录任务已结束，请重新发起登录"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoginMode {
    Chrome,
    InApp,
}

/// `POST /api/tasks/login`：外部 Chrome 备用入口，按 ADR-023 时序入队并返回 `running` 视图。
pub async fn start_login(state: &AppState, project_id: i64) -> Result<TaskView, AppError> {
    start_with_mode(state, project_id, LoginMode::Chrome).await
}

/// `POST /api/tasks/login/in-app`：任务与浏览器锁先占位，等待 Electron 主进程提交扫码 Cookie。
pub async fn start_in_app_login(state: &AppState, project_id: i64) -> Result<TaskView, AppError> {
    start_with_mode(state, project_id, LoginMode::InApp).await
}

/// 同步错误：503 `SIDECAR_UNAVAILABLE`（拉起 sidecar 失败，不占队列与锁）· 409 `TASK_RUNNING` · 409 `BROWSER_BUSY` ·
/// 409 `CDP_PORT_IN_USE`。预检结论 `Ours` 时附带已有实例，否则由 sidecar 启动新 Chrome 并在 `login_state{pending}` 登记 pid。
async fn start_with_mode(state: &AppState, project_id: i64, mode: LoginMode) -> Result<TaskView, AppError> {
    let project = state.require_project(project_id).await?;
    let port = cdp::cdp_port(state).await;
    let sidecar = service::ensure_sidecar(state).await?;

    // 声明顺序即释放顺序：slot 先声明后释放，guard / ctx 后声明先释放
    let slot = state.tasks.reserve()?;
    let mut guard = match state.browser_lock.try_acquire(Owner::new(LockKind::Login, project_id, None, Some(service::LOGIN_LEASE_SECS)), &state.task_events) {
        Ok(guard) => guard,
        Err(e) => return Err(e),
    };
    let preflight = match cdp::preflight(state, port, project_id).await {
        Ok(p) => p,
        Err(e) => return Err(e),
    };
    let reuse = matches!(preflight, Preflight::Ours(_));
    let params = match mode {
        LoginMode::Chrome => json!({ "port": port, "reuse_instance": reuse }),
        LoginMode::InApp => json!({ "port": port, "reuse_instance": reuse, "mode": "in_app" }),
    };
    let row = service::enqueue(state, &project, TaskKind::Login, params).await?;
    guard.set_task_id(row.id);
    let cancel = service::launch(state, &slot, &row, TaskKind::Login).await;
    let view = service::task_view(state, row.clone());
    let ctx = TaskRunCtx {
        task_id: row.id,
        project_id,
        kind: TaskKind::Login,
        log_file: row.log_path.as_ref().map(|rel| state.paths.home.join(rel)),
        cdp_port: port,
        profile_dir: profile_dir(state, project_id),
        cancel,
        progress: Progress::default(),
        cookie_expires_at: None,
        cookies: None,
        lock: guard,
        slot,
    };
    match mode {
        LoginMode::Chrome => tokio::spawn(run_login(state.clone(), ctx, sidecar, reuse)),
        LoginMode::InApp => {
            let (receiver, registration) = state.in_app_logins.register(row.id, project_id);
            tokio::spawn(run_in_app_login(state.clone(), ctx, sidecar, reuse, receiver, registration))
        }
    };
    Ok(view)
}

/// Electron 主进程提交候选 Cookie：先验证格式与账号可读，再一次性交给等待中的任务体。
pub async fn submit_in_app_cookies(state: &AppState, task_id: i64, project_id: i64, items: Vec<ExportedCookie>) -> Result<(), AppError> {
    state.in_app_logins.ensure_pending(task_id, project_id)?;
    if items.len() > MAX_SUBMITTED_COOKIES {
        return Err(AppError::validation(format!("Cookie 最多提交 {MAX_SUBMITTED_COOKIES} 项")));
    }
    for item in &items {
        if !COOKIE_NAMES.contains(&item.name.as_str()) {
            return Err(AppError::validation("Cookie 名称不在 BOSS 登录白名单内"));
        }
        if !is_boss_cookie_domain(&item.domain) {
            return Err(AppError::validation("Cookie 域名必须属于 zhipin.com"));
        }
        if !is_safe_cookie_value(&item.value) {
            return Err(AppError::validation("Cookie 值为空、超长或含控制字符"));
        }
        if item.path.as_deref().is_some_and(|p| !p.starts_with('/') || p.len() > 1024 || p.chars().any(char::is_control)) {
            return Err(AppError::validation("Cookie path 不合法"));
        }
        if item.expires_at.as_deref().is_some_and(|v| parse_iso(v).is_none()) {
            return Err(AppError::validation("Cookie expires_at 必须是 ISO 8601 时间"));
        }
    }
    let bucket = CookieBucket::from_export(project_id, items.clone(), &now_iso())?;
    let header = bucket.header().ok_or_else(|| AppError::cookie_not_ready("方向桶为空"))?;
    // 这里只确认扫码已产生可用登录态；最终账号绑定仍以 sidecar 播种后再导出的 Cookie 为准。
    state.zhipin.get_user_info(&header).await?;
    state.in_app_logins.submit(task_id, project_id, items)
}

/// 外部 Chrome 任务体：登录页仍由用户操作，终态处理与应用内路径共用。
async fn run_login(state: AppState, ctx: TaskRunCtx, sidecar: SidecarClient, reuse: bool) {
    let (task_id, project_id) = (ctx.task_id, ctx.project_id);
    let hint = if reuse { "附着到已打开的 Chrome，请确认登录状态" } else { "请在弹出的 Chrome 中完成 BOSS 登录（扫码 / 手机号），10 分钟内未完成将超时" };
    service::append_log(&state, task_id, project_id, ctx.log_file.as_deref(), "info", &format!("登录任务开始：CDP 端口 {}；{hint}", ctx.cdp_port), None, None);
    let cmd = SidecarCommand::Login {
        id: format!("login-{task_id}"),
        chrome_profile: ctx.profile_dir.clone(),
        port: ctx.cdp_port,
        cookies: vec![],
        headless: false,
    };
    let timeout = state.task_limits.login_timeout;
    let deadline = Instant::now() + timeout;
    drive_login(state, ctx, sidecar, cmd, deadline, false).await;
}

/// 应用内扫码任务体：等待阶段没有 sidecar 浏览器命令，取消与超时可直接终态。
async fn run_in_app_login(
    state: AppState,
    mut ctx: TaskRunCtx,
    sidecar: SidecarClient,
    reuse: bool,
    mut receiver: oneshot::Receiver<Vec<ExportedCookie>>,
    _registration: InAppLoginRegistration,
) {
    let (task_id, project_id) = (ctx.task_id, ctx.project_id);
    service::append_log(
        &state,
        task_id,
        project_id,
        ctx.log_file.as_deref(),
        "info",
        "请在 BossAgent 扫码窗口中完成 BOSS 登录，10 分钟内未完成将超时",
        None,
        None,
    );
    let deadline = Instant::now() + state.task_limits.login_timeout;
    let hard_deadline = tokio::time::sleep_until(deadline);
    tokio::pin!(hard_deadline);
    let mut renew = tokio::time::interval(state.task_limits.lease_renew);
    renew.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    enum Wait {
        Cookies(Vec<ExportedCookie>),
        Cancelled,
        Timeout,
        Closed,
    }
    let waited = loop {
        tokio::select! {
            biased;
            _ = ctx.cancel.changed() => break Wait::Cancelled,
            result = &mut receiver => break match result {
                Ok(items) => Wait::Cookies(items),
                Err(_) => Wait::Closed,
            },
            _ = renew.tick() => ctx.lock.renew(service::LOGIN_LEASE_SECS),
            _ = &mut hard_deadline => break Wait::Timeout,
        }
    };
    let items = match waited {
        Wait::Cookies(items) => items,
        Wait::Cancelled => {
            if let Err(e) = service::finish(&state, ctx, Finish::stopped(None)).await {
                tracing::error!(task_id, error = %e, "in-app login task finish failed");
            }
            return;
        }
        Wait::Timeout => {
            if let Err(e) = service::finish(&state, ctx, Finish::failed(service::login_timeout())).await {
                tracing::error!(task_id, error = %e, "in-app login task finish failed");
            }
            return;
        }
        Wait::Closed => {
            let error = AppError::cookie_not_ready("应用内扫码窗口已关闭，未收到登录 Cookie");
            if let Err(e) = service::finish(&state, ctx, Finish::failed(error)).await {
                tracing::error!(task_id, error = %e, "in-app login task finish failed");
            }
            return;
        }
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        if let Err(e) = service::finish(&state, ctx, Finish::failed(service::login_timeout())).await {
            tracing::error!(task_id, error = %e, "in-app login task finish failed");
        }
        return;
    }
    service::append_log(&state, task_id, project_id, ctx.log_file.as_deref(), "info", "扫码登录已确认，正在后台保存并验证登录态", None, None);
    let cmd = SidecarCommand::Login {
        id: format!("login-{task_id}"),
        chrome_profile: ctx.profile_dir.clone(),
        port: ctx.cdp_port,
        cookies: items,
        headless: true,
    };
    drive_login(state, ctx, sidecar, cmd, deadline, !reuse).await;
}

/// 下发 `login` → 事件循环 → 终态前按 `cookies` 事件绑定账号 → 收尾。
/// 等待、sidecar 与最终账号网络复核共用绝对截止；本地提交完整结束，临时实例清理不覆盖业务终态。
async fn drive_login(state: AppState, mut ctx: TaskRunCtx, sidecar: SidecarClient, cmd: SidecarCommand, deadline: Instant, close_temporary: bool) {
    let (task_id, project_id) = (ctx.task_id, ctx.project_id);
    let timeout = deadline.saturating_duration_since(Instant::now());
    let outcome = service::dispatch_sidecar(&state, sidecar.clone(), cmd, &mut ctx, timeout, &mut ()).await;
    let finish = match outcome {
        Outcome::Done(_) => bind_with_deadline(&state, &mut ctx, deadline).await,
        Outcome::Cancelled(_) => Finish::stopped(None),
        Outcome::Error(e) => {
            let code = service::failure_code(&e);
            // sidecar 未确认停止 / 输出不可信：结束它，下次任务由 ensure_sidecar 重新拉起（已登记 Chrome 保留供接管）
            let restart = matches!(code, service::ERROR_STOP_TIMEOUT | service::ERROR_SIDECAR_PROTOCOL | service::ERROR_SIDECAR_EVENT_LOST);
            if restart && let Err(err) = sidecar.shutdown().await {
                tracing::warn!(task_id, code, error = %err, "sidecar shutdown after task failure failed");
            }
            if code == "COOKIE_EXPIRED" {
                invalidate_login(&state, project_id).await;
            }
            Finish::failed(e)
        }
        Outcome::SidecarExited => Finish::failed(service::sidecar_exited()),
    };
    if close_temporary {
        close_temporary_after_deadline_check(&state, &ctx, deadline).await;
    }
    if let Err(e) = service::finish(&state, ctx, finish).await {
        tracing::error!(task_id, error = %e, "login task finish failed");
    }
}

/// 最终账号网络复核与扫码等待、sidecar 共用截止并响应停止；一旦取得账号并开始本地提交，
/// 不再用取消 / 超时打断 `bind_account`，避免只写一半却报告 stopped / timeout。
async fn bind_with_deadline(state: &AppState, ctx: &mut TaskRunCtx, deadline: Instant) -> Finish {
    let (task_id, project_id) = (ctx.task_id, ctx.project_id);
    let prepared = (|| {
        let items = ctx.cookies.take().ok_or_else(|| AppError::cookie_not_ready("sidecar 未导出登录 Cookie（缺少 cookies 事件）"))?;
        let mut bucket = CookieBucket::from_export(project_id, items, &now_iso())?;
        if bucket.expires_at.is_none() {
            bucket.expires_at = ctx.cookie_expires_at.clone();
        }
        let header = bucket.header().ok_or_else(|| AppError::cookie_not_ready("方向桶为空"))?;
        Ok::<_, AppError>((bucket, header))
    })();
    let (bucket, header) = match prepared {
        Ok(value) => value,
        Err(e) => return Finish::failed(e),
    };
    let names: Vec<String> = bucket.names().into_iter().map(str::to_owned).collect();
    let expires_at = bucket.expires_at.clone();
    let mut cancel = ctx.cancel.clone();
    let user = {
        let request = state.zhipin.get_user_info(&header);
        tokio::pin!(request);
        let hard_deadline = tokio::time::sleep_until(deadline);
        tokio::pin!(hard_deadline);
        tokio::select! {
            biased;
            _ = cancel.changed() => return Finish::stopped(None),
            _ = &mut hard_deadline => return Finish::failed(service::login_timeout()),
            result = &mut request => result,
        }
    };
    let user = match user {
        Ok(user) => user,
        Err(e) => return Finish::failed(e),
    };
    // 本地账号 / 审计 / 到期时间与 CookieJar 是一个不可中途放弃的提交阶段。
    let bound = match bind_account(state, project_id, &user, bucket).await {
        Ok(bound) => bound,
        Err(e) => return Finish::failed(e),
    };
    let message = match bound {
        BindOutcome::Bound => format!("统一账号已绑定（账号 {}）", user.user_id),
        BindOutcome::Verified => "登录账号与已绑定账号一致".to_owned(),
    };
    service::append_log(state, task_id, project_id, ctx.log_file.as_deref(), "info", &message, None, None);
    // stats 只含 cookie 名与到期时间，不含值
    Finish::done(Some(json!({ "account_id": user.user_id, "cookie_names": names, "cookie_expires_at": expires_at })))
}

/// 只清理已登记的临时实例。到点后不再启动新关闭操作；已启动的关闭必须完成才能放锁，
/// 否则后台 taskkill 可能与下一任务复用同一实例竞争。清理失败只告警，不覆盖业务终态。
async fn close_temporary_after_deadline_check(state: &AppState, ctx: &TaskRunCtx, deadline: Instant) {
    let (task_id, project_id, port) = (ctx.task_id, ctx.project_id, ctx.cdp_port);
    if Instant::now() >= deadline {
        if state.browsers.get(port).is_some() {
            service::append_log(state, task_id, project_id, ctx.log_file.as_deref(), "warn", "已达到任务截止，未再启动临时后台 Chrome 清理；保留登记供后续清理", None, None);
        }
        return;
    }
    let closed = cdp::close_instances(state, |inst| inst.port == port && inst.project_id == project_id, |inst| cdp::close_instance(&state.http, inst)).await;
    if !closed.is_empty() {
        service::append_log(state, task_id, project_id, ctx.log_file.as_deref(), "info", "临时后台 Chrome 已关闭", None, None);
    } else if state.browsers.get(port).is_some() {
        service::append_log(state, task_id, project_id, ctx.log_file.as_deref(), "warn", "临时后台 Chrome 未能关闭，已保留登记供后续清理", None, None);
    }
}

/// 绑定结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindOutcome {
    /// 首次登录：`boss.account_id` 已写入并审计 `account.bind`。
    Bound,
    /// 已绑定且与本次登录账号一致：只刷新桶。
    Verified,
}

/// 统一账号绑定 / 复核（ADR-016）：`boss.account_id` 未设置 → 写入并审计 `account.bind`；一致 → 仅刷新桶；
/// 不一致 → 审计 `account.mismatch`（rejected）、丢弃该方向桶与持久化到期时间、409 `BOSS_ACCOUNT_MISMATCH`，拒绝换绑。
/// 成功后：桶（带账号）进 CookieJar，到期时间持久化到 `login.cookie_expires_at.<pid>`（未知则删除该键）。
pub async fn bind_account(state: &AppState, project_id: i64, user: &UserInfo, mut bucket: CookieBucket) -> Result<BindOutcome, AppError> {
    // 读取失败或持久化值损坏都不能当成“尚未绑定”，否则会覆盖统一账号并静默换绑。
    let stored = state.db.with_conn(|c| SettingsRepo::get(c, KEY_BOSS_ACCOUNT_ID)).await?;
    let bound = stored
        .map(|v| {
            v.parse::<i64>()
                .map_err(|_| AppError::internal("统一账号绑定设置已损坏，已拒绝重新绑定，请检查本地数据"))
        })
        .transpose()?;
    let outcome = match bound {
        Some(id) if id == user.user_id => BindOutcome::Verified,
        Some(id) => {
            state
                .audit
                .record(
                    AUDIT_ACCOUNT_MISMATCH,
                    Some(&project_id.to_string()),
                    Some(project_id),
                    None,
                    "rejected",
                    json!({ "bound_account_id": id, "login_account_id": user.user_id }),
                )
                .await?;
            // 该方向的 Chrome profile 已换成别的账号：旧桶与到期记录一并作废，引导用原账号重新登录
            invalidate_login(state, project_id).await;
            return Err(AppError::boss_account_mismatch(id, user.user_id));
        }
        None => {
            let (ts, account) = (now_iso(), user.user_id.to_string());
            state.db.with_conn(move |c| SettingsRepo::set(c, KEY_BOSS_ACCOUNT_ID, &account, &ts)).await?;
            state
                .audit
                .record(AUDIT_ACCOUNT_BIND, Some(&project_id.to_string()), Some(project_id), None, "ok", json!({ "account_id": user.user_id }))
                .await?;
            BindOutcome::Bound
        }
    };
    bucket.account_id = Some(user.user_id);
    let (key, expires, ts) = (cookie_expires_key(project_id), bucket.expires_at.clone(), now_iso());
    state
        .db
        .with_conn(move |c| match expires {
            Some(v) => SettingsRepo::set(c, &key, &v, &ts).map(|_| ()),
            None => SettingsRepo::delete(c, &key).map(|_| ()),
        })
        .await?;
    state.cookies.put(bucket);
    Ok(outcome)
}

/// 本方向已登记的 Chrome 实例（`login_state.browser`）。
#[derive(Debug, Clone, Serialize)]
pub struct BrowserView {
    pub port: u16,
    pub pid: u32,
    pub project_id: i64,
    /// CDP 端口有监听且 pid 与登记一致（2 s 探测缓存）。
    pub running: bool,
}

/// 登录状态（`GET /api/login-state`、`tasks/current.login_state`、`/ws/tasks` 快照，PRD F-09-03）。
/// 不含任何 Cookie 值：只有状态、到期时间与账号 ID。
#[derive(Debug, Clone, Serialize)]
pub struct LoginStateView {
    pub project_id: i64,
    pub status: LoginStatus,
    /// 全局绑定的统一账号（`boss.account_id`）。
    pub account_id: Option<i64>,
    pub account_bound: bool,
    pub cookie_expires_at: Option<String>,
    pub cookie_in_memory: bool,
    pub can_collect: bool,
    /// 面向用户的说明（UI 兜底文案）。
    pub message: &'static str,
    /// 本方向已登记的 Chrome 实例；没有 → `null`。
    pub browser: Option<BrowserView>,
}

/// 方向的登录快照：内存桶 + 持久化到期时间 → [`derive_status`]（采集启动门禁与状态视图共用）。
/// 桶只在内存且按方向隔离，没有跨方向回退（AC-02-8）。
pub async fn login_snapshot(state: &AppState, project_id: i64) -> LoginSnapshot {
    let key = cookie_expires_key(project_id);
    let persisted = state.db.with_conn(move |c| SettingsRepo::get(c, &key)).await.ok().flatten();
    let bucket = state.cookies.get(project_id);
    derive_status(bucket.as_ref(), persisted.as_deref(), OffsetDateTime::now_utc())
}

/// 作废方向的登录态（Cookie 失效 / 账号不一致）：丢弃内存桶并删除持久化到期时间 → 状态回到 `missing`，须重新登录。
pub async fn invalidate_login(state: &AppState, project_id: i64) {
    state.cookies.remove(project_id);
    let key = cookie_expires_key(project_id);
    if let Err(e) = state.db.with_conn(move |c| SettingsRepo::delete(c, &key)).await {
        tracing::warn!(project_id, error = %e, "delete persisted cookie expiry failed");
    }
}

/// 推导方向的登录状态视图；方向不存在 → 404。
pub async fn login_state_view(state: &AppState, project_id: i64) -> Result<LoginStateView, AppError> {
    state.require_project(project_id).await?;
    let bound = state.db.with_conn(|c| SettingsRepo::get(c, KEY_BOSS_ACCOUNT_ID)).await.ok().flatten().and_then(|v| v.parse::<i64>().ok());
    let snapshot = login_snapshot(state, project_id).await;
    let browser = match state.browsers.for_project(project_id).into_iter().next() {
        Some(inst) => {
            let probe = state.cdp_probe.get(&state.http, inst.port).await;
            Some(BrowserView { port: inst.port, pid: inst.pid, project_id: inst.project_id, running: probe.listening && probe.pid == Some(inst.pid) })
        }
        None => None,
    };
    Ok(LoginStateView {
        project_id,
        status: snapshot.status,
        account_id: bound,
        account_bound: bound.is_some(),
        cookie_expires_at: snapshot.expires_at,
        cookie_in_memory: snapshot.cookie_in_memory,
        can_collect: snapshot.can_collect,
        message: snapshot.status.message(),
        browser,
    })
}

/// 当前方向的登录状态视图；未选择方向 → `None`（`tasks/current` 与 `/ws/tasks` 快照用）。
pub async fn current_login_state(state: &AppState) -> Result<Option<LoginStateView>, AppError> {
    match state.current_project_id().await? {
        Some(id) => login_state_view(state, id).await.map(Some),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_state_view_serializes_without_secrets() {
        let view = LoginStateView {
            project_id: 3,
            status: LoginStatus::Available,
            account_id: Some(42),
            account_bound: true,
            cookie_expires_at: Some("2027-01-10T00:00:00+08:00".to_owned()),
            cookie_in_memory: true,
            can_collect: true,
            message: LoginStatus::Available.message(),
            browser: Some(BrowserView { port: 9333, pid: 4242, project_id: 3, running: true }),
        };
        let v = serde_json::to_value(&view).unwrap();
        assert_eq!(
            v,
            json!({
                "project_id": 3, "status": "available", "account_id": 42, "account_bound": true,
                "cookie_expires_at": "2027-01-10T00:00:00+08:00", "cookie_in_memory": true, "can_collect": true,
                "message": "BOSS 登录态可用",
                "browser": { "port": 9333, "pid": 4242, "project_id": 3, "running": true },
            })
        );
        assert_eq!(service::LOGIN_LEASE_SECS, 600);
        assert_eq!(PROFILE_DIR_NAME, ".chrome_profile");
    }
}
