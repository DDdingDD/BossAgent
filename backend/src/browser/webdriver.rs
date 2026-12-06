//! 最小 W3C WebDriver 客户端（ARCH §9.7；ADR-022）：reqwest 直连本机 chromedriver，不引第三方 crate。
//!
//! - 只连回环地址（`127.0.0.1` / `localhost` / `::1`）；新会话的 `goog:chromeOptions` **只带** `debuggerAddress`，
//!   即附加到已登记的 Chrome 实例，绝不用它启动新的 Chrome；
//! - 新会话设置一次超时与窗口尺寸（1440×900），不做 UA / 设备仿真；
//! - 点击前先严格分类目标的存在 / 可见 / 视口 / 遮挡与坐标，缺字段即拒绝；不安全目标不发 Actions、不做 DOM 点击；
//! - 安全目标点击走 W3C Actions（pointerMove → pointerDown → pointerUp），按下抬起之间与两次点击之间带人化间隔；
//!   仅 Actions 被 chromedriver 明确拒绝时回退 DOM `click()`（调用方审计 `fallback_click=true`）；
//! - [`Session`] `Drop` 时发 `DELETE /session/{id}`；
//! - 错误只保留 chromedriver 的 `error` 码与截断后的 `message`，不记录响应体、页面内容或 Cookie。

use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::browser::scripts;
use crate::error::{AppError, ErrorCode};
use crate::zhipin::http::loopback_client;

/// 单个响应体上限（脚本结果是选择器计数等小对象）。
const RESPONSE_MAX_BYTES: usize = 1024 * 1024;
/// 写进错误 / 日志的 chromedriver `message` 上限。
const MESSAGE_MAX_CHARS: usize = 300;
/// 普通 WebDriver 请求（脚本 / 动作 / 会话管理）的 HTTP 超时。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_millis(2_000);
const STATUS_TIMEOUT: Duration = Duration::from_secs(3);
/// 新建会话（附加到已运行的 Chrome）的 HTTP 超时。
const NEW_SESSION_TIMEOUT: Duration = Duration::from_secs(30);
/// 页面加载上限（同时作为 `pageLoad` 超时与导航请求的 HTTP 超时）。
const PAGE_LOAD_TIMEOUT: Duration = Duration::from_secs(60);
/// 新会话的脚本超时兜底（各脚本自带更短的期限，HTTP 超时 = 期限 + 余量）。
const SCRIPT_BACKSTOP: Duration = Duration::from_secs(60);
const SCRIPT_MARGIN: Duration = Duration::from_secs(5);
/// 新会话窗口尺寸（ARCH §9.7：设一次）。
const WINDOW_WIDTH: i64 = 1440;
const WINDOW_HEIGHT: i64 = 900;
/// pointerMove 的移动时长（毫秒）。
const MOVE_MS: (u64, u64) = (80, 150);
/// 按下到抬起的停顿（毫秒）。
const PRESS_MS: (u64, u64) = (50, 120);
/// 两次点击之间的间隔（毫秒）。
const CLICK_GAP_MS: (u64, u64) = (300, 900);

/// `GET /status` 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverStatus {
    pub ready: bool,
    /// `value.build.version`，如 `130.0.6723.70`。
    pub version: Option<String>,
}

/// 解析 `GET /status` 的响应。
pub fn parse_status(body: &Value) -> DriverStatus {
    let value = body.get("value").unwrap_or(body);
    DriverStatus {
        ready: value.get("ready").and_then(Value::as_bool).unwrap_or(false),
        version: value.pointer("/build/version").and_then(Value::as_str).map(str::to_owned),
    }
}

/// WebDriver 调用错误；`message` 一律截断，且不含响应体、页面内容或 Cookie。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverError {
    /// 连不上 chromedriver（未启动 / 端口不对）。
    Unavailable(String),
    /// 端口有监听，但不是 chromedriver。
    NotDriver(String),
    /// chromedriver 明确返回的错误响应。
    Failure { status: u16, error: String, message: String },
    /// 请求或脚本超时。
    Timeout(String),
    /// 会话已失效：调用方只可在尝试点之前重建会话（`to_app_error` 带 `details.reason = invalid_session_id`）。
    InvalidSessionId,
}

impl fmt::Display for DriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DriverError::Unavailable(message) => write!(f, "ChromeDriver 不可用：{message}"),
            DriverError::NotDriver(message) => write!(f, "端口上的监听方不是 ChromeDriver：{message}"),
            DriverError::Failure { status, error, message } => {
                write!(f, "ChromeDriver 返回 {status}（{error}）{message}")
            }
            DriverError::Timeout(message) => write!(f, "ChromeDriver 超时：{message}"),
            DriverError::InvalidSessionId => write!(f, "ChromeDriver 会话已失效"),
        }
    }
}

impl std::error::Error for DriverError {}

impl DriverError {
    /// 是否为 chromedriver 明确回报的 `invalid session id`。
    pub fn is_invalid_session(&self) -> bool {
        matches!(self, DriverError::InvalidSessionId)
    }

    /// 调用方直接对外返回时的错误码：连不上 / 不是 ChromeDriver → `CHROMEDRIVER_UNAVAILABLE`，其余 → `PLATFORM_UNAVAILABLE`
    /// （会话失效带 `details.reason = invalid_session_id`，页面流程据此在尝试点之前重建会话）。
    pub fn to_app_error(&self) -> AppError {
        match self {
            DriverError::Unavailable(message) | DriverError::NotDriver(message) => {
                AppError::new(ErrorCode::ChromedriverUnavailable, message.clone())
            }
            DriverError::InvalidSessionId => AppError::new(ErrorCode::PlatformUnavailable, self.to_string())
                .with_details(json!({ "reason": "invalid_session_id" })),
            _ => AppError::new(ErrorCode::PlatformUnavailable, self.to_string()),
        }
    }
}

/// chromedriver 的错误响应 → [`DriverError`]；`invalid session id` 单独归类，供调用方在尝试点前重建会话。
fn classify(status: u16, body: &Value) -> DriverError {
    let value = body.get("value").unwrap_or(body);
    let error = value.get("error").and_then(Value::as_str).unwrap_or("");
    let message = short(value.get("message").and_then(Value::as_str).unwrap_or(""));
    match error {
        "invalid session id" => DriverError::InvalidSessionId,
        "timeout" | "script timeout" => DriverError::Timeout(message),
        _ => DriverError::Failure { status, error: error.to_owned(), message },
    }
}

fn short(text: &str) -> String {
    let mut out: String = text.chars().take(MESSAGE_MAX_CHARS).collect();
    if out.len() < text.len() {
        out.push('…');
    }
    out
}

/// `[lo, hi)` 内的抖动值：以随机 UUID 的低 3 字节为源，不引入 rand。
fn jitter(range: (u64, u64)) -> u64 {
    if range.1 <= range.0 {
        return range.0;
    }
    let bytes = uuid::Uuid::new_v4().into_bytes();
    let n = u64::from(bytes[0]) | u64::from(bytes[1]) << 8 | u64::from(bytes[2]) << 16;
    range.0 + n % (range.1 - range.0)
}

/// 指向本机 chromedriver 的客户端。
#[derive(Clone)]
pub struct WebDriver {
    http: reqwest::Client,
    base: String,
}

impl WebDriver {
    /// `base` 形如 `http://127.0.0.1:9515`：必须是 http + 回环主机，且不带路径 / 查询串。
    pub fn new(base: &str) -> Result<Self, DriverError> {
        let url = reqwest::Url::parse(base)
            .map_err(|_| DriverError::Unavailable("ChromeDriver 地址不是合法 URL".to_owned()))?;
        let loopback = url.host_str().is_some_and(|host| {
            host.eq_ignore_ascii_case("localhost")
                || host.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
        });
        if url.scheme() != "http" || !loopback || url.path() != "/" || url.query().is_some() {
            return Err(DriverError::Unavailable(
                "ChromeDriver 地址必须是本机回环的 http://127.0.0.1:<端口>".to_owned(),
            ));
        }
        Ok(Self {
            http: loopback_client(REQUEST_TIMEOUT, CONNECT_TIMEOUT),
            base: base.trim_end_matches('/').to_owned(),
        })
    }

    /// `GET /status`；连不上 → [`DriverError::Unavailable`]，有监听但不是 chromedriver → [`DriverError::NotDriver`]。
    pub async fn status(&self) -> Result<DriverStatus, DriverError> {
        let body = self.request(reqwest::Method::GET, "/status", None, STATUS_TIMEOUT).await?;
        Ok(parse_status(&body))
    }

    /// 附加到 `debugger_address`（已登记实例的 CDP 地址）上的新会话；请求体里只有这一个能力项。
    pub async fn new_session(&self, debugger_address: &str) -> Result<Session, DriverError> {
        let body = json!({
            "capabilities": { "alwaysMatch": { "goog:chromeOptions": { "debuggerAddress": debugger_address } } }
        });
        let resp = self.request(reqwest::Method::POST, "/session", Some(body), NEW_SESSION_TIMEOUT).await?;
        let id = resp
            .pointer("/value/sessionId")
            .or_else(|| resp.get("sessionId"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && !id.contains('/'))
            .ok_or_else(|| DriverError::NotDriver("新建会话的响应没有 sessionId".to_owned()))?;
        Ok(Session {
            driver: self.clone(),
            id: id.to_owned(),
            last_click: Mutex::new(None),
            closed: AtomicBool::new(false),
        })
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, DriverError> {
        let mut req = self.http.request(method, format!("{}{path}", self.base)).timeout(timeout);
        if let Some(body) = body {
            req = req.json(&body);
        }
        let mut resp = req.send().await.map_err(|e| {
            // 连接阶段失败（拒绝 / 连接超时，Windows 上连一个空端口可能要等到超时）都算连不上；
            // 连上之后的超时才是 Timeout
            if e.is_connect() {
                DriverError::Unavailable("连不上 ChromeDriver".to_owned())
            } else if e.is_timeout() {
                DriverError::Timeout(format!("请求 {path} 超时"))
            } else {
                DriverError::Unavailable(format!("请求 {path} 失败：{}", short(&e.to_string())))
            }
        })?;
        let status = resp.status();
        let mut bytes = Vec::new();
        while let Some(chunk) =
            resp.chunk().await.map_err(|_| DriverError::Unavailable(format!("读取 {path} 的响应失败")))?
        {
            if bytes.len() + chunk.len() > RESPONSE_MAX_BYTES {
                return Err(DriverError::Unavailable(format!("{path} 的响应超过大小上限")));
            }
            bytes.extend_from_slice(&chunk);
        }
        let value: Value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).map_err(|e| {
                DriverError::NotDriver(format!("{path} 的响应不是 WebDriver JSON：{}", short(&e.to_string())))
            })?
        };
        if !status.is_success() {
            return Err(classify(status.as_u16(), &value));
        }
        Ok(value)
    }

    /// 请求并取出 `value` 字段。
    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, DriverError> {
        let resp = self.request(method, path, body, timeout).await?;
        Ok(resp.get("value").cloned().unwrap_or(Value::Null))
    }
}

/// `click_center` 的共用安全分类。只有所有必需字段齐全且明确安全时才允许点击。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClickPoint {
    how: Option<String>,
    x: Option<i64>,
    y: Option<i64>,
    reason: Option<&'static str>,
}

impl ClickPoint {
    pub(crate) fn is_safe(&self) -> bool {
        self.reason.is_none()
    }
}

/// 把脚本结果分类为安全坐标或固定失败原因；必需字段缺失 / 类型不对一律不可读，不按安全处理。
pub(crate) fn classify_click_center(center: &Value) -> ClickPoint {
    let x = center.get("x").and_then(Value::as_i64);
    let y = center.get("y").and_then(Value::as_i64);
    let flag = |field: &str| center.get(field).and_then(Value::as_bool);
    let reason = match flag("found") {
        Some(false) => Some("target_not_found"),
        None => Some("target_state_unreadable"),
        Some(true) => match flag("visible") {
            Some(false) => Some("target_not_visible"),
            None => Some("target_state_unreadable"),
            Some(true) => match flag("inViewport") {
                Some(false) => Some("target_outside_viewport"),
                None => Some("target_state_unreadable"),
                Some(true) => match flag("occluded") {
                    Some(true) => Some("target_occluded"),
                    None => Some("target_state_unreadable"),
                    Some(false) if x.is_none_or(|x| x < 0) || y.is_none_or(|y| y < 0) => {
                        Some("invalid_coordinates")
                    }
                    Some(false) => None,
                },
            },
        },
    };
    ClickPoint {
        how: center.get("how").and_then(Value::as_str).map(str::to_owned),
        x,
        y,
        reason,
    }
}

/// 一次点击的结果；`fallback = true` 表示安全目标上的 Actions 明确失败后回退了 DOM `click()`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClickOutcome {
    pub clicked: bool,
    pub fallback: bool,
    /// 目标不安全 / 状态不可读时的固定原因；安全目标上没有此字段。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// `click_center` 报告的定位方式（`encryptJobId` / `selector` / `text`）。
    pub how: Option<String>,
    pub x: Option<i64>,
    pub y: Option<i64>,
}

/// 附加在已登记 Chrome 实例上的 WebDriver 会话；`Drop` 时发 `DELETE /session/{id}`。
pub struct Session {
    driver: WebDriver,
    id: String,
    last_click: Mutex<Option<Instant>>,
    closed: AtomicBool,
}

impl Session {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// 新会话初始化：脚本 / 页面加载超时与窗口尺寸；失败只记日志，不阻断流程。
    pub async fn configure(&self) {
        if let Err(e) = self.set_timeouts(PAGE_LOAD_TIMEOUT, SCRIPT_BACKSTOP).await {
            tracing::warn!(error = %e, "webdriver set timeouts failed");
        }
        if let Err(e) = self
            .driver
            .call(
                reqwest::Method::POST,
                &format!("/session/{}/window/rect", self.id),
                Some(json!({ "width": WINDOW_WIDTH, "height": WINDOW_HEIGHT })),
                REQUEST_TIMEOUT,
            )
            .await
        {
            tracing::warn!(error = %e, "webdriver set window rect failed");
        }
    }

    pub async fn set_timeouts(&self, page_load: Duration, script: Duration) -> Result<(), DriverError> {
        self.driver
            .call(
                reqwest::Method::POST,
                &format!("/session/{}/timeouts", self.id),
                Some(json!({
                    "pageLoad": page_load.as_millis() as u64,
                    "script": script.as_millis() as u64,
                    "implicit": 0,
                })),
                REQUEST_TIMEOUT,
            )
            .await
            .map(|_| ())
    }

    /// 打开 URL；超时按页面加载上限（页面内等待由各脚本自己的期限控制）。
    pub async fn navigate(&self, url: &str) -> Result<(), DriverError> {
        self.driver
            .call(
                reqwest::Method::POST,
                &format!("/session/{}/url", self.id),
                Some(json!({ "url": url })),
                PAGE_LOAD_TIMEOUT + SCRIPT_MARGIN,
            )
            .await
            .map(|_| ())
    }

    pub async fn current_url(&self) -> Result<String, DriverError> {
        let value =
            self.driver.call(reqwest::Method::GET, &format!("/session/{}/url", self.id), None, REQUEST_TIMEOUT).await?;
        Ok(value.as_str().unwrap_or("").to_owned())
    }

    /// `execute/sync`：脚本以 `arguments` 为参数立即返回结果。
    pub async fn execute_sync(&self, script: &str, args: &[Value]) -> Result<Value, DriverError> {
        self.driver
            .call(
                reqwest::Method::POST,
                &format!("/session/{}/execute/sync", self.id),
                Some(json!({ "script": script, "args": args })),
                SCRIPT_BACKSTOP + SCRIPT_MARGIN,
            )
            .await
    }

    /// `execute/async`：脚本最后一个参数是回调；HTTP 超时 = `limit` + 余量，脚本自身应更早用回调返回兜底结果。
    pub async fn execute_async(&self, script: &str, args: &[Value], limit: Duration) -> Result<Value, DriverError> {
        self.driver
            .call(
                reqwest::Method::POST,
                &format!("/session/{}/execute/async", self.id),
                Some(json!({ "script": script, "args": args })),
                limit + SCRIPT_MARGIN,
            )
            .await
    }

    /// W3C Actions 点击视口坐标：pointerMove（80–150 ms）→ pointerDown → 停顿 50–120 ms → pointerUp；
    /// 与上一次点击至少间隔 300–900 ms。
    pub async fn click_at(&self, x: i64, y: i64) -> Result<(), DriverError> {
        let wait = {
            let mut last = self.last_click.lock().unwrap_or_else(|e| e.into_inner());
            let wait = (*last).map(|at| Duration::from_millis(jitter(CLICK_GAP_MS)).saturating_sub(at.elapsed()));
            *last = Some(Instant::now());
            wait
        };
        if let Some(wait) = wait.filter(|wait| !wait.is_zero()) {
            tokio::time::sleep(wait).await;
        }
        let actions = json!([{
            "type": "pointer",
            "id": "mouse",
            "parameters": { "pointerType": "mouse" },
            "actions": [
                { "type": "pointerMove", "origin": "viewport", "x": x, "y": y, "duration": jitter(MOVE_MS) },
                { "type": "pointerDown", "button": 0 },
                { "type": "pause", "duration": jitter(PRESS_MS) },
                { "type": "pointerUp", "button": 0 },
            ],
        }]);
        let path = format!("/session/{}/actions", self.id);
        self.driver.call(reqwest::Method::POST, &path, Some(json!({ "actions": actions })), REQUEST_TIMEOUT).await?;
        // W3C：perform 之后释放动作，避免按键状态残留到下一次点击。
        let _ = self.driver.request(reqwest::Method::DELETE, &path, None, REQUEST_TIMEOUT).await;
        Ok(())
    }

    /// 先按共用分类检查目标与中心坐标，再做 Actions 点击；任何不安全 / 缺字段结果都不发 Actions，也不回退 DOM。
    /// 仅安全目标上的 Actions 被 chromedriver 明确拒绝时，才回退 DOM `click()`（`fallback = true`）。
    pub async fn click(&self, target: &Value) -> Result<ClickOutcome, DriverError> {
        let center = self.execute_sync(scripts::CLICK_CENTER, std::slice::from_ref(target)).await?;
        let point = classify_click_center(&center);
        let safe = point.is_safe();
        let outcome = ClickOutcome {
            clicked: false,
            fallback: false,
            reason: point.reason.map(str::to_owned),
            how: point.how,
            x: point.x,
            y: point.y,
        };
        if !safe {
            return Ok(outcome);
        }
        let (Some(x), Some(y)) = (outcome.x, outcome.y) else {
            unreachable!("安全分类保证坐标存在");
        };
        match self.click_at(x, y).await {
            Ok(()) => Ok(ClickOutcome { clicked: true, ..outcome }),
            // 只有 chromedriver 明确拒绝才回退；连不上 / 超时 / 会话失效原样上抛
            Err(DriverError::Failure { error, message, .. }) => {
                tracing::warn!(error = %error, message = %message, "webdriver actions click failed; falling back to dom click");
                let clicked = self.execute_sync(scripts::DOM_CLICK, std::slice::from_ref(target)).await?;
                Ok(ClickOutcome {
                    clicked: clicked.get("clicked").and_then(Value::as_bool).unwrap_or(false),
                    fallback: true,
                    ..outcome
                })
            }
            Err(e) => Err(e),
        }
    }

    /// 主动结束会话（成功返回 true）；之后的 `Drop` 不再发请求。
    pub async fn close(&self) -> bool {
        self.closed.store(true, Ordering::SeqCst);
        self.driver
            .request(reqwest::Method::DELETE, &format!("/session/{}", self.id), None, REQUEST_TIMEOUT)
            .await
            .is_ok()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.closed.swap(true, Ordering::SeqCst) || tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let driver = self.driver.clone();
        let path = format!("/session/{}", self.id);
        tokio::spawn(async move {
            if let Err(e) = driver.request(reqwest::Method::DELETE, &path, None, REQUEST_TIMEOUT).await {
                tracing::debug!(error = %e, "webdriver session delete on drop failed");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::routing::{delete, post};
    use axum::{Json, Router, routing::get};
    use tokio::net::TcpListener;

    use super::*;

    /// 脚本化响应：回指定状态码与响应体，或永不应答（让客户端超时）。
    enum ScriptedReply {
        Status(StatusCode, Value),
        Hang,
    }

    /// 记录型 mock：保存请求体与动作序列，按脚本标记回脚本化响应（没有脚本的回 `{"ok": true}`）。
    #[derive(Default)]
    struct Mock {
        new_session_bodies: Mutex<Vec<Value>>,
        requests: Mutex<Vec<(String, Value)>>,
        deletes: AtomicUsize,
        /// 按脚本标记名（或 `actions`）消费的脚本化响应。
        replies: Mutex<Vec<(String, ScriptedReply)>>,
    }

    fn script(mock: &Arc<Mock>, name: &str, reply: ScriptedReply) {
        mock.replies.lock().unwrap().push((name.to_owned(), reply));
    }

    async fn serve(mock: Arc<Mock>) -> WebDriver {
        let app = Router::new()
            .route(
                "/status",
                get(|| async { Json(json!({ "value": { "ready": true, "build": { "version": "130.0.6723.70" } } })) }),
            )
            .route(
                "/session",
                post(move |State(mock): State<Arc<Mock>>, Json(body): Json<Value>| {
                    let mock = mock.clone();
                    async move {
                        mock.new_session_bodies.lock().unwrap().push(body);
                        (StatusCode::OK, Json(json!({ "value": { "sessionId": "s-1" } })))
                    }
                }),
            )
            .route("/session/{id}", delete(delete_session))
            .route("/session/{id}/url", get(current_url).post(ok))
            .route("/session/{id}/timeouts", post(ok))
            .route("/session/{id}/window/rect", post(ok))
            .route("/session/{id}/actions", post(actions).delete(ok))
            .route("/session/{id}/execute/sync", post(execute_sync))
            .route("/session/{id}/execute/async", post(execute_async))
            .with_state(mock);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        WebDriver::new(&base).unwrap()
    }

    async fn session(mock: Arc<Mock>) -> Session {
        serve(mock).await.new_session("127.0.0.1:9222").await.unwrap()
    }

    async fn ok() -> (StatusCode, Json<Value>) {
        (StatusCode::OK, Json(json!({ "value": null })))
    }

    async fn current_url() -> (StatusCode, Json<Value>) {
        (StatusCode::OK, Json(json!({ "value": "https://www.zhipin.com/web/geek/jobs?query=rust" })))
    }

    async fn delete_session(State(mock): State<Arc<Mock>>) -> (StatusCode, Json<Value>) {
        mock.deletes.fetch_add(1, Ordering::SeqCst);
        ok().await
    }

    async fn actions(State(mock): State<Arc<Mock>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
        mock.requests.lock().unwrap().push(("actions".to_owned(), body));
        reply_named(&mock, Some("actions")).await
    }

    async fn execute_sync(State(mock): State<Arc<Mock>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
        let name = body["script"].as_str().and_then(scripts::marker_of).map(str::to_owned);
        mock.requests.lock().unwrap().push(("sync".to_owned(), body));
        reply_named(&mock, name.as_deref()).await
    }

    async fn execute_async(State(mock): State<Arc<Mock>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
        let name = body["script"].as_str().and_then(scripts::marker_of).map(str::to_owned);
        mock.requests.lock().unwrap().push(("async".to_owned(), body));
        reply_named(&mock, name.as_deref()).await
    }

    /// 没有脚本化响应时回 `{"ok": true}`。
    async fn reply_named(mock: &Arc<Mock>, name: Option<&str>) -> (StatusCode, Json<Value>) {
        let scripted = name.and_then(|name| {
            let mut replies = mock.replies.lock().unwrap();
            let index = replies.iter().position(|(n, _)| n == name)?;
            Some(replies.remove(index).1)
        });
        match scripted {
            Some(ScriptedReply::Status(status, body)) => (status, Json(body)),
            Some(ScriptedReply::Hang) => std::future::pending::<(StatusCode, Json<Value>)>().await,
            None => (StatusCode::OK, Json(json!({ "value": { "ok": true } }))),
        }
    }

    #[test]
    fn base_must_be_loopback_http_without_path() {
        for base in ["http://127.0.0.1:9515", "http://localhost:9515/", "http://[::1]:9515"] {
            assert!(WebDriver::new(base).is_ok(), "{base}");
        }
        for base in [
            "http://example.com:9515",
            "https://127.0.0.1:9515",
            "http://127.0.0.1:9515/x",
            "http://127.0.0.1:9515?a=1",
            "http://192.168.1.2:9515",
            "not a url",
        ] {
            assert!(matches!(WebDriver::new(base), Err(DriverError::Unavailable(_))), "{base}");
        }
    }

    #[test]
    fn status_and_errors_are_parsed_without_extra_detail() {
        let status = parse_status(
            &json!({ "value": { "ready": true, "message": "ok", "build": { "version": "130.0.6723.70" } } }),
        );
        assert_eq!(status, DriverStatus { ready: true, version: Some("130.0.6723.70".to_owned()) });
        assert_eq!(parse_status(&json!({ "value": { "ready": false } })), DriverStatus { ready: false, version: None });

        let long = "x".repeat(1000);
        assert_eq!(
            classify(500, &json!({ "value": { "error": "unknown error", "message": long, "stacktrace": "secret" } })),
            DriverError::Failure {
                status: 500,
                error: "unknown error".to_owned(),
                message: format!("{}…", "x".repeat(MESSAGE_MAX_CHARS))
            }
        );
        assert_eq!(
            classify(404, &json!({ "value": { "error": "invalid session id", "message": "no such session" } })),
            DriverError::InvalidSessionId
        );
        assert_eq!(
            classify(500, &json!({ "value": { "error": "script timeout", "message": "timed out" } })),
            DriverError::Timeout("timed out".to_owned())
        );
        assert!(DriverError::InvalidSessionId.is_invalid_session());
        assert_eq!(DriverError::NotDriver("x".to_owned()).to_app_error().code, ErrorCode::ChromedriverUnavailable);
        let invalid = DriverError::InvalidSessionId.to_app_error();
        assert_eq!(
            (invalid.code, invalid.details["reason"].as_str()),
            (ErrorCode::PlatformUnavailable, Some("invalid_session_id"))
        );
        assert_eq!(DriverError::Timeout("x".to_owned()).to_app_error().details, json!({}));
    }

    #[tokio::test]
    async fn new_session_sends_only_debugger_address_and_explicit_close_skips_drop_delete() {
        let mock = Arc::new(Mock::default());
        let driver = serve(mock.clone()).await;
        assert_eq!(
            driver.status().await.unwrap(),
            DriverStatus { ready: true, version: Some("130.0.6723.70".to_owned()) }
        );

        let session = driver.new_session("127.0.0.1:9222").await.unwrap();
        assert_eq!(session.id(), "s-1");
        {
            let bodies = mock.new_session_bodies.lock().unwrap();
            assert_eq!(bodies.len(), 1);
            assert_eq!(
                bodies[0],
                json!({ "capabilities": { "alwaysMatch": { "goog:chromeOptions": { "debuggerAddress": "127.0.0.1:9222" } } } })
            );
        }
        session.configure().await;
        assert!(session.current_url().await.unwrap().starts_with("https://www.zhipin.com/"));
        assert!(session.close().await);
        assert_eq!(mock.deletes.load(Ordering::SeqCst), 1);
        drop(session);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(mock.deletes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn dropping_a_session_deletes_it() {
        let mock = Arc::new(Mock::default());
        drop(session(mock.clone()).await);
        let deadline = Instant::now() + Duration::from_secs(3);
        while mock.deletes.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "Drop 后应发 DELETE /session");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn non_webdriver_listener_and_unreachable_port_are_distinguished() {
        let app = Router::new().route("/status", get(|| async { "hello" }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        assert!(matches!(WebDriver::new(&base).unwrap().status().await, Err(DriverError::NotDriver(_))));

        let refused = WebDriver::new("http://127.0.0.1:1").unwrap();
        assert!(matches!(refused.status().await, Err(DriverError::Unavailable(_))));
        assert!(refused.new_session("127.0.0.1:9222").await.is_err());
    }

    #[tokio::test]
    async fn execute_async_timeout_and_invalid_session_are_classified() {
        let mock = Arc::new(Mock::default());
        script(&mock, "read_page_identity", ScriptedReply::Hang);
        script(
            &mock,
            "detect_page_state",
            ScriptedReply::Status(
                StatusCode::NOT_FOUND,
                json!({ "value": { "error": "invalid session id", "message": "no such session" } }),
            ),
        );
        let session = session(mock.clone()).await;
        let err = session
            .execute_async(scripts::READ_PAGE_IDENTITY, &[json!(5), json!("x")], Duration::from_millis(300))
            .await
            .unwrap_err();
        assert!(matches!(err, DriverError::Timeout(_)), "{err:?}");
        let err = session.execute_sync(scripts::DETECT_PAGE_STATE, &[]).await.unwrap_err();
        assert!(err.is_invalid_session());

        // 请求体 = 脚本原文（含首行标记）+ 参数
        let requests = mock.requests.lock().unwrap();
        assert!(requests[0].1["script"].as_str().unwrap().starts_with("/*bossagent:read_page_identity*/"));
        assert_eq!(requests[0].1["args"], json!([5, "x"]));
    }

    #[test]
    fn click_center_classification_requires_a_complete_safe_snapshot() {
        let safe = classify_click_center(&json!({
            "found": true, "visible": true, "inViewport": true, "occluded": false,
            "x": 0, "y": 0, "how": "selector"
        }));
        assert!(safe.is_safe());
        assert_eq!((safe.x, safe.y, safe.reason), (Some(0), Some(0), None));

        for (value, reason) in [
            (json!({}), "target_state_unreadable"),
            (json!({ "found": null }), "target_state_unreadable"),
            (json!({ "found": false }), "target_not_found"),
            (json!({ "found": true }), "target_state_unreadable"),
            (json!({ "found": true, "visible": false }), "target_not_visible"),
            (json!({ "found": true, "visible": true, "inViewport": false }), "target_outside_viewport"),
            (json!({ "found": true, "visible": true, "inViewport": true, "occluded": true }), "target_occluded"),
            (
                json!({ "found": true, "visible": true, "inViewport": true, "occluded": false, "x": -1, "y": 2 }),
                "invalid_coordinates",
            ),
            (
                json!({ "found": true, "visible": true, "inViewport": true, "occluded": false, "x": 1 }),
                "invalid_coordinates",
            ),
        ] {
            let point = classify_click_center(&value);
            assert!(!point.is_safe(), "{value}");
            assert_eq!(point.reason, Some(reason), "{value}");
        }
    }

    #[tokio::test]
    async fn unsafe_click_centers_emit_zero_actions_and_zero_dom_clicks() {
        let mock = Arc::new(Mock::default());
        let cases = [
            (json!({ "found": false }), "target_not_found"),
            (
                json!({ "found": true, "visible": false, "inViewport": true, "occluded": false, "x": 1, "y": 2 }),
                "target_not_visible",
            ),
            (
                json!({ "found": true, "visible": true, "inViewport": false, "occluded": false, "x": 1, "y": 2 }),
                "target_outside_viewport",
            ),
            (
                json!({ "found": true, "visible": true, "inViewport": true, "occluded": true, "x": 1, "y": 2 }),
                "target_occluded",
            ),
            (json!({ "found": true, "visible": true, "inViewport": true, "x": 1, "y": 2 }), "target_state_unreadable"),
            (
                json!({ "found": true, "visible": true, "inViewport": true, "occluded": false, "x": 1, "y": null }),
                "invalid_coordinates",
            ),
        ];
        for (value, _) in &cases {
            script(&mock, "click_center", ScriptedReply::Status(StatusCode::OK, json!({ "value": value })));
        }
        let session = session(mock.clone()).await;
        for (value, reason) in &cases {
            let outcome = session.click(&json!({ "selector": "[data-bossagent-chat=\"1\"]" })).await.unwrap();
            assert!(!outcome.clicked && !outcome.fallback, "{value}");
            assert_eq!(outcome.reason.as_deref(), Some(*reason), "{value}");
        }
        drop(session);

        let requests = mock.requests.lock().unwrap();
        assert!(!requests.iter().any(|(kind, _)| kind == "actions"));
        assert!(!requests.iter().any(|(kind, body)| {
            kind == "sync" && body["script"].as_str().is_some_and(|s| s.starts_with("/*bossagent:dom_click*/"))
        }));
    }

    #[tokio::test]
    async fn click_uses_actions_then_dom_fallback_only_on_driver_failure() {
        let mock = Arc::new(Mock::default());
        for _ in 0..2 {
            script(
                &mock,
                "click_center",
                ScriptedReply::Status(
                    StatusCode::OK,
                    json!({ "value": { "found": true, "visible": true, "inViewport": true, "occluded": false, "x": 120, "y": 300, "how": "encryptJobId" } }),
                ),
            );
        }
        script(
            &mock,
            "click_center",
            ScriptedReply::Status(
                StatusCode::OK,
                json!({ "value": { "found": true, "visible": true, "inViewport": true, "occluded": false, "x": null, "y": 300, "how": "selector" } }),
            ),
        );
        script(
            &mock,
            "actions",
            ScriptedReply::Status(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({ "value": { "error": "unknown error", "message": "actions failed" } }),
            ),
        );
        script(&mock, "dom_click", ScriptedReply::Status(StatusCode::OK, json!({ "value": { "clicked": true } })));
        let session = session(mock.clone()).await;
        let started = Instant::now();
        let target = scripts::job_card_target("e-1");

        // Actions 被 chromedriver 拒绝 → 回退 DOM click
        let outcome = session.click(&target).await.unwrap();
        assert_eq!(
            outcome,
            ClickOutcome {
                clicked: true,
                fallback: true,
                reason: None,
                how: Some("encryptJobId".to_owned()),
                x: Some(120),
                y: Some(300)
            }
        );

        // 第二次：Actions 成功，且与上一次点击间隔 ≥ 300 ms
        let outcome = session.click(&target).await.unwrap();
        assert_eq!(
            outcome,
            ClickOutcome {
                clicked: true,
                fallback: false,
                reason: None,
                how: Some("encryptJobId".to_owned()),
                x: Some(120),
                y: Some(300)
            }
        );
        assert!(started.elapsed() >= Duration::from_millis(300));

        // 安全字段齐全但坐标缺失 → 不点、不回退，原因随结果传播
        let outcome = session.click(&target).await.unwrap();
        assert_eq!(
            outcome,
            ClickOutcome {
                clicked: false,
                fallback: false,
                reason: Some("invalid_coordinates".to_owned()),
                how: Some("selector".to_owned()),
                x: None,
                y: Some(300)
            }
        );
        drop(session);

        let requests = mock.requests.lock().unwrap();
        let actions: Vec<&Value> = requests.iter().filter(|(k, _)| k == "actions").map(|(_, v)| v).collect();
        assert_eq!(actions.len(), 2);
        let steps = actions[0]["actions"][0]["actions"].as_array().unwrap();
        assert_eq!(
            steps.iter().map(|s| s["type"].as_str().unwrap()).collect::<Vec<_>>(),
            ["pointerMove", "pointerDown", "pause", "pointerUp"]
        );
        let move_ms = steps[0]["duration"].as_u64().unwrap();
        let press_ms = steps[2]["duration"].as_u64().unwrap();
        assert!((80..150).contains(&move_ms) && (50..120).contains(&press_ms), "{move_ms} / {press_ms}");
        assert_eq!((steps[0]["x"].as_i64(), steps[0]["y"].as_i64()), (Some(120), Some(300)));
        // 回退的 DOM click 只发生一次，且定位参数与 Actions 相同
        assert_eq!(requests.iter().filter(|(k, _)| k == "sync").count(), 4);
        let dom_clicks: Vec<&Value> = requests
            .iter()
            .filter(|(k, v)| {
                k == "sync" && v["script"].as_str().is_some_and(|s| s.starts_with("/*bossagent:dom_click*/"))
            })
            .map(|(_, v)| v)
            .collect();
        assert_eq!(dom_clicks.len(), 1);
        assert_eq!(dom_clicks[0]["args"], json!([target]));
    }
}
