//! 统一错误：`code` + HTTP 状态 + 中文消息 + `details`（ARCH §12.1、附录 C）。
//!
//! REST 渲染为 `{"ok":false,"code","message","details"}`；MCP 渲染为 `isError` 信封（见 `mcp::envelope`）；
//! WS 不直接返回错误，升级前的鉴权失败走 REST 渲染。

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    Validation,
    Unauthorized,
    Forbidden,
    NotFound,
    RevConflict,
    TaskRunning,
    BrowserBusy,
    WriteInProgress,
    CdpPortInUse,
    LoginRequired,
    ActionDisabled,
    ConfirmationMismatch,
    ConfirmationNotApproved,
    ConfirmationRequired,
    ConfirmationGone,
    ConversationNotFound,
    JobClosed,
    InterviewActive,
    BossAccountMismatch,
    CookieNotReady,
    CookieExpired,
    VerifyPage,
    Throttled,
    DailyLimit,
    EvidenceMissing,
    EvidenceNotConfirmed,
    EvidenceCrossProject,
    EvidenceStale,
    ParseFailed,
    PlatformUnavailable,
    PlatformRejected,
    BreakerOpen,
    PiUnavailable,
    SidecarUnavailable,
    ChromedriverUnavailable,
    Internal,
}

impl ErrorCode {
    pub fn http_status(self) -> StatusCode {
        use ErrorCode::*;
        StatusCode::from_u16(match self {
            Validation => 400,
            Unauthorized => 401,
            Forbidden => 403,
            NotFound => 404,
            RevConflict | TaskRunning | BrowserBusy | WriteInProgress | CdpPortInUse | LoginRequired
            | ActionDisabled | ConfirmationMismatch | ConfirmationNotApproved | ConversationNotFound
            | JobClosed | InterviewActive | BossAccountMismatch | CookieNotReady | CookieExpired
            | VerifyPage => 409,
            ConfirmationRequired => 428,
            ConfirmationGone => 410,
            Throttled | DailyLimit => 429,
            EvidenceMissing | EvidenceNotConfirmed | EvidenceCrossProject | EvidenceStale
            | ParseFailed => 422,
            PlatformUnavailable | PlatformRejected => 502,
            BreakerOpen | PiUnavailable | SidecarUnavailable | ChromedriverUnavailable => 503,
            Internal => 500,
        })
        .expect("static status code")
    }

    /// 附录 C 的中文兜底消息；UI 按 `code` 本地化。
    pub fn default_message(self) -> &'static str {
        use ErrorCode::*;
        match self {
            Validation => "参数校验失败",
            Unauthorized => "缺少或错误的令牌",
            Forbidden => "令牌在该作用域内无权限",
            NotFound => "资源不存在",
            RevConflict => "数据已被修改，请刷新后重试",
            TaskRunning => "已有任务在运行",
            BrowserBusy => "浏览器被其他任务占用",
            WriteInProgress => "上一条发送仍在执行，请稍后重试",
            CdpPortInUse => "CDP 端口被占用",
            LoginRequired => "需要先登录",
            ActionDisabled => "页面按钮不可用",
            ConfirmationMismatch => "确认票据与参数不匹配，请重新预览",
            ConfirmationNotApproved => "操作尚未获得批准",
            ConfirmationRequired => "此操作需要用户确认",
            ConfirmationGone => "确认票据已失效，请重新发起",
            ConversationNotFound => "未找到会话",
            JobClosed => "岗位已关闭",
            InterviewActive => "当前会话已有进行中的面试",
            BossAccountMismatch => "账号不一致",
            CookieNotReady => "登录态尚未就绪",
            CookieExpired => "登录态已过期",
            VerifyPage => "需要完成平台验证",
            Throttled => "发送过于频繁",
            DailyLimit => "今日招呼额度已用完",
            EvidenceMissing => "内容缺少档案依据",
            EvidenceNotConfirmed => "绑定的档案项尚未确认",
            EvidenceCrossProject => "绑定的档案项属于其他方向",
            EvidenceStale => "档案项已变更，请重新绑定",
            ParseFailed => "简历解析失败",
            PlatformUnavailable => "平台暂不可用",
            PlatformRejected => "平台拒绝了该操作",
            BreakerOpen => "相关操作已暂停，请在设置中解除",
            PiUnavailable => "Agent 未就绪",
            SidecarUnavailable => "Python sidecar 不可用",
            ChromedriverUnavailable => "ChromeDriver 不可用",
            Internal => "服务内部错误",
        }
    }

    /// 稳定键，例如 `CONFIRMATION_REQUIRED`。
    pub fn as_str(self) -> &'static str {
        use ErrorCode::*;
        match self {
            Validation => "VALIDATION",
            Unauthorized => "UNAUTHORIZED",
            Forbidden => "FORBIDDEN",
            NotFound => "NOT_FOUND",
            RevConflict => "REV_CONFLICT",
            TaskRunning => "TASK_RUNNING",
            BrowserBusy => "BROWSER_BUSY",
            WriteInProgress => "WRITE_IN_PROGRESS",
            CdpPortInUse => "CDP_PORT_IN_USE",
            LoginRequired => "LOGIN_REQUIRED",
            ActionDisabled => "ACTION_DISABLED",
            ConfirmationMismatch => "CONFIRMATION_MISMATCH",
            ConfirmationNotApproved => "CONFIRMATION_NOT_APPROVED",
            ConfirmationRequired => "CONFIRMATION_REQUIRED",
            ConfirmationGone => "CONFIRMATION_GONE",
            ConversationNotFound => "CONVERSATION_NOT_FOUND",
            JobClosed => "JOB_CLOSED",
            InterviewActive => "INTERVIEW_ACTIVE",
            BossAccountMismatch => "BOSS_ACCOUNT_MISMATCH",
            CookieNotReady => "COOKIE_NOT_READY",
            CookieExpired => "COOKIE_EXPIRED",
            VerifyPage => "VERIFY_PAGE",
            Throttled => "THROTTLED",
            DailyLimit => "DAILY_LIMIT",
            EvidenceMissing => "EVIDENCE_MISSING",
            EvidenceNotConfirmed => "EVIDENCE_NOT_CONFIRMED",
            EvidenceCrossProject => "EVIDENCE_CROSS_PROJECT",
            EvidenceStale => "EVIDENCE_STALE",
            ParseFailed => "PARSE_FAILED",
            PlatformUnavailable => "PLATFORM_UNAVAILABLE",
            PlatformRejected => "PLATFORM_REJECTED",
            BreakerOpen => "BREAKER_OPEN",
            PiUnavailable => "PI_UNAVAILABLE",
            SidecarUnavailable => "SIDECAR_UNAVAILABLE",
            ChromedriverUnavailable => "CHROMEDRIVER_UNAVAILABLE",
            Internal => "INTERNAL",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AppError {
    pub code: ErrorCode,
    pub message: String,
    pub details: Value,
}

impl AppError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: json!({}),
        }
    }

    pub fn with_code(code: ErrorCode) -> Self {
        Self::new(code, code.default_message())
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = details;
        self
    }

    pub fn validation(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Validation, message)
    }

    /// 字段级校验失败（采集配置等结构化输入）：`details.errors = [{field,message}]`，消息串起前几条便于直接提示。
    pub fn field_errors(errors: Vec<crate::jobs::config::FieldError>) -> Self {
        let mut parts: Vec<String> = errors.iter().take(3).map(|e| format!("{} {}", e.field, e.message)).collect();
        if errors.len() > 3 {
            parts.push(format!("等 {} 处", errors.len()));
        }
        let detail = serde_json::to_value(&errors).unwrap_or_else(|_| json!([]));
        Self::new(ErrorCode::Validation, format!("参数校验失败：{}", parts.join("；"))).with_details(json!({ "errors": detail }))
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Unauthorized, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Forbidden, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::RevConflict, message)
    }

    /// 409 `TASK_RUNNING`：串行队列已被占用；`details.current` 为占用中的任务（占位但尚未 launch 时为 `null`）。
    pub fn task_running(current: Option<crate::tasks::queue::TaskInfo>) -> Self {
        let message = match &current {
            Some(info) => format!("任务 #{}（{}）正在运行，请等待完成或先停止", info.id, info.kind.label()),
            None => "已有任务正在启动，请稍后再试".to_owned(),
        };
        Self::new(ErrorCode::TaskRunning, message).with_details(json!({ "current": current }))
    }

    /// 409 `BROWSER_BUSY`：全局浏览器锁被占用（ARCH §8.3）；`details.holder` 为持有者（用途 / 任务 / 方向 / 租约）。
    pub fn browser_busy(holder: crate::browser_lock::Owner) -> Self {
        let task = holder.task_id.map(|id| format!("（任务 #{id}）")).unwrap_or_default();
        let message = format!("浏览器正被「{}」{task}占用，请等待其结束后重试", holder.kind.label());
        Self::new(ErrorCode::BrowserBusy, message).with_details(json!({ "holder": holder }))
    }

    /// 409 `CDP_PORT_IN_USE`：CDP 端口被未登记的外部程序占用，不附加到未知实例（ARCH §4.4 规则 4）；
    /// `details = {port, pid}`。
    pub fn cdp_port_in_use(port: u16, pid: Option<u32>) -> Self {
        let who = pid.map(|p| format!("（进程 {p}）")).unwrap_or_default();
        let message = format!("CDP 端口 {port}{who}被其他程序占用，请关闭该程序或在设置中更换 CDP 端口");
        Self::new(ErrorCode::CdpPortInUse, message).with_details(json!({ "port": port, "pid": pid }))
    }

    /// 409 `LOGIN_REQUIRED`：方向登录态缺失 / 已失效，不能发起采集（AC-09-3）；`details.login_state` 为状态键。
    pub fn login_required(status: crate::zhipin::cookies::LoginStatus) -> Self {
        Self::new(ErrorCode::LoginRequired, status.message()).with_details(json!({ "login_state": status }))
    }

    /// 409 `COOKIE_NOT_READY`：sidecar 导出的 Cookie 不足以构造方向桶。
    pub fn cookie_not_ready(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::CookieNotReady, message)
    }

    /// 409 `COOKIE_EXPIRED`：登录态失效（`getUserInfo` 读不到账号、采集探针失败）。
    pub fn cookie_expired() -> Self {
        Self::with_code(ErrorCode::CookieExpired)
    }

    /// 409 `BOSS_ACCOUNT_MISMATCH`：登录 / 复核得到的账号与全局 `boss.account_id` 不一致，拒绝换绑（ADR-016）。
    pub fn boss_account_mismatch(bound: i64, found: i64) -> Self {
        Self::new(
            ErrorCode::BossAccountMismatch,
            format!("当前 BOSS 账号（{found}）与应用已绑定的账号（{bound}）不一致，已拒绝换绑，请切回原账号"),
        )
        .with_details(json!({ "bound_account_id": bound, "login_account_id": found }))
    }

    pub fn confirmation(code: ErrorCode, message: impl Into<String>) -> Self {
        debug_assert!(matches!(
            code,
            ErrorCode::ConfirmationMismatch
                | ErrorCode::ConfirmationNotApproved
                | ErrorCode::ConfirmationRequired
                | ErrorCode::ConfirmationGone
        ));
        Self::new(code, message)
    }

    pub fn pi_unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::PiUnavailable, message)
    }

    pub fn sidecar_unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::SidecarUnavailable, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    pub fn body(&self) -> Value {
        json!({
            "ok": false,
            "code": self.code.as_str(),
            "message": self.message,
            "details": self.details,
        })
    }
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for AppError {}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        (self.code.http_status(), Json(self.body())).into_response()
    }
}

impl From<rusqlite::Error> for AppError {
    fn from(e: rusqlite::Error) -> Self {
        use rusqlite::ffi;
        match &e {
            rusqlite::Error::SqliteFailure(ffi::Error { code: ffi::ErrorCode::ConstraintViolation, .. }, msg) => {
                Self::conflict(format!("数据冲突：{}", msg.as_deref().unwrap_or("唯一约束")))
            }
            _ => {
                tracing::error!(error = %e, "sqlite error");
                Self::internal(format!("数据库错误：{e}"))
            }
        }
    }
}

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        Self::internal(format!("文件系统错误：{e}"))
    }
}

impl From<serde_json::Error> for AppError {
    fn from(e: serde_json::Error) -> Self {
        Self::internal(format!("JSON 处理错误：{e}"))
    }
}

impl From<anyhow::Error> for AppError {
    fn from(e: anyhow::Error) -> Self {
        Self::internal(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_codes_render_stable_names_and_status() {
        assert_eq!(ErrorCode::ConfirmationRequired.as_str(), "CONFIRMATION_REQUIRED");
        assert_eq!(ErrorCode::ConfirmationRequired.http_status(), StatusCode::PRECONDITION_REQUIRED);
        assert_eq!(ErrorCode::ConfirmationGone.http_status(), StatusCode::GONE);
        assert_eq!(ErrorCode::CdpPortInUse.as_str(), "CDP_PORT_IN_USE");
        let body = AppError::with_code(ErrorCode::PiUnavailable).body();
        assert_eq!(body["ok"], false);
        assert_eq!(body["code"], "PI_UNAVAILABLE");
    }

    #[test]
    fn sqlite_unique_violation_becomes_conflict() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t(x TEXT UNIQUE); INSERT INTO t VALUES('a');").unwrap();
        let err: AppError = conn.execute("INSERT INTO t VALUES('a')", []).unwrap_err().into();
        assert_eq!(err.code, ErrorCode::RevConflict);
    }

    #[test]
    fn browser_busy_renders_409_with_holder() {
        let holder = crate::browser_lock::Owner::new(crate::browser_lock::LockKind::Collection, 3, Some(41), None);
        let err = AppError::browser_busy(holder);
        assert_eq!(err.code, ErrorCode::BrowserBusy);
        assert_eq!(err.code.http_status(), StatusCode::CONFLICT);
        let body = err.body();
        assert_eq!(body["code"], "BROWSER_BUSY");
        assert_eq!(body["details"]["holder"], json!({ "kind": "collection", "task_id": 41, "project_id": 3, "acquired_at": body["details"]["holder"]["acquired_at"], "lease_expires_at": null }));
        assert_eq!(err.message, "浏览器正被「采集岗位」（任务 #41）占用，请等待其结束后重试");
    }

    #[test]
    fn cdp_port_in_use_renders_409_with_port_and_pid() {
        let err = AppError::cdp_port_in_use(9333, Some(4242));
        assert_eq!((err.code, err.code.http_status()), (ErrorCode::CdpPortInUse, StatusCode::CONFLICT));
        assert_eq!(err.message, "CDP 端口 9333（进程 4242）被其他程序占用，请关闭该程序或在设置中更换 CDP 端口");
        assert_eq!(err.details, json!({ "port": 9333, "pid": 4242 }));
        assert_eq!(AppError::cdp_port_in_use(9333, None).message, "CDP 端口 9333被其他程序占用，请关闭该程序或在设置中更换 CDP 端口");
    }

    #[test]
    fn login_and_account_errors_render_409_with_details() {
        use crate::zhipin::cookies::LoginStatus;
        let err = AppError::login_required(LoginStatus::Expired);
        assert_eq!((err.code, err.code.http_status()), (ErrorCode::LoginRequired, StatusCode::CONFLICT));
        assert_eq!(err.message, "BOSS 登录态已失效，请重新登录");
        assert_eq!(err.details, json!({ "login_state": "expired" }));
        assert_eq!(AppError::login_required(LoginStatus::Missing).message, "尚未登录 BOSS 直聘");

        let err = AppError::cookie_expired();
        assert_eq!((err.code.as_str(), err.message.as_str()), ("COOKIE_EXPIRED", "登录态已过期"));
        assert_eq!(AppError::cookie_not_ready("缺少 wt2").code.as_str(), "COOKIE_NOT_READY");

        let err = AppError::boss_account_mismatch(1001, 2002);
        assert_eq!(err.code.as_str(), "BOSS_ACCOUNT_MISMATCH");
        assert_eq!(err.message, "当前 BOSS 账号（2002）与应用已绑定的账号（1001）不一致，已拒绝换绑，请切回原账号");
        assert_eq!(err.details, json!({ "bound_account_id": 1001, "login_account_id": 2002 }));
    }
}
