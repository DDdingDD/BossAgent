//! 回环 WebDriver mock：替代真实 chromedriver + Chrome 页面。生产 [`WebDriver`] 客户端在测试里只连这里，
//! 绝不连真实 chromedriver，更不附加真实 Chrome。按脚本首行标记 `/*bossagent:<name>*/` 路由 `execute/sync|async`，
//! 每个脚本有一个「健康页面」的默认返回值，测试可注入一次性覆盖（指定返回值 / 延迟 / 挂起 / chromedriver 错误）：
//! 键是脚本名 / `new_session` / `actions`，或带限定的 `name#<参数子串>`（第一个参数含该子串，只干扰某一个点击目标）、
//! `name#<序号>`（只干扰第 N 次调用，如「点击之后页面变成验证页」）。记录新建会话的能力、导航 URL、执行过的脚本与参数、
//! Actions 点击次数与 DELETE 次数供断言。
#![allow(dead_code)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use bossagent_backend::browser::driver::{DriverCommand, DriverManager, DriverOps};
use bossagent_backend::browser::scripts;
use bossagent_backend::browser::webdriver::{DriverError, DriverStatus, WebDriver};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::settings::{KEY_CHROMEDRIVER_PORT, SettingsRepo};

/// 注入到某一步的行为（一次性，按脚本名或 `new_session` / `actions` 消费）。
#[derive(Debug, Clone)]
pub enum Reply {
    /// 回指定的 `value`。
    Value(Value),
    /// 延迟后仍回默认值。
    Delay(Duration),
    /// 永不应答（客户端 HTTP 超时）。
    Hang,
    /// 回 chromedriver 错误响应（状态码 + `error` 码，如 `invalid session id`）。
    Error(u16, &'static str),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Records {
    /// `POST /session` 的请求体（`alwaysMatch` 能力）。
    pub new_sessions: Vec<Value>,
    /// `POST /session/{id}/url` 打开过的 URL。
    pub navigations: Vec<String>,
    /// 按执行顺序记录 `(脚本名, 参数)`。
    pub scripts: Vec<(String, Vec<Value>)>,
    /// `POST /session/{id}/actions` 次数（每次 = 一次真实点击动作）。
    pub actions: usize,
    /// `DELETE /session/{id}` 次数。
    pub deletes: usize,
    /// 新会话设置的超时请求体。
    pub timeouts: Vec<Value>,
}

#[derive(Default)]
struct Shared {
    records: Mutex<Records>,
    overrides: Mutex<Vec<(String, Reply)>>,
    /// 当前页面 URL（初始为聊天页；由导航更新，`detect_page_state` 据此判断登录页 / 安全验证页）。
    page_url: Mutex<String>,
    /// 页面身份探针回报的账号（`read_page_identity` 默认值）。
    identity_account: Mutex<i64>,
    /// 每个脚本 / 端点被调用的次数（供 `name#<序号>` 覆盖）。
    calls: Mutex<HashMap<String, usize>>,
}

impl Shared {
    fn new() -> Self {
        Self {
            page_url: Mutex::new("https://www.zhipin.com/web/geek/chat".to_owned()),
            identity_account: Mutex::new(1001),
            ..Default::default()
        }
    }

    /// `name` 的第几次调用（从 1 起）。
    fn next_call(&self, name: &str) -> usize {
        let mut calls = self.calls.lock().unwrap();
        let call = calls.entry(name.to_owned()).or_default();
        *call += 1;
        *call
    }
}

/// 运行中的 mock。
pub struct WebDriverMock {
    base: String,
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl WebDriverMock {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind webdriver mock");
        let base = format!("http://{}", listener.local_addr().unwrap());
        let shared = Arc::new(Shared::new());
        let app = Router::new()
            .route("/status", axum::routing::get(status))
            .route("/session", axum::routing::post(new_session))
            .route("/session/{id}", axum::routing::delete(delete_session))
            .route("/session/{id}/url", axum::routing::get(current_url).post(navigate))
            .route("/session/{id}/timeouts", axum::routing::post(timeouts))
            .route("/session/{id}/window/rect", axum::routing::post(ok_value))
            .route("/session/{id}/actions", axum::routing::post(actions).delete(ok_value))
            .route("/session/{id}/execute/sync", axum::routing::post(execute_sync))
            .route("/session/{id}/execute/async", axum::routing::post(execute_async))
            .with_state(shared.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { base, shared, task }
    }

    /// `http://127.0.0.1:<port>`。
    pub fn base(&self) -> String {
        self.base.clone()
    }

    /// 指向本 mock 的客户端。
    pub fn driver(&self) -> WebDriver {
        WebDriver::new(&self.base).expect("mock base")
    }

    /// 把本 mock 登记为「端口上已有的外部 chromedriver」的管理器。操作集是 [`NoSpawn`]：`/status` 真实探测本 mock，
    /// 但 mock 停掉后 `ensure_started` 只会失败，绝不会去 PATH 上找并拉起真实 chromedriver。
    pub fn manager(&self) -> DriverManager {
        DriverManager::new(PathBuf::new(), Arc::new(NoSpawn)).with_external(&self.base)
    }

    /// 在 `serve()` 前安装管理器，并把设置端口对齐到本 mock 的随机回环端口；这样 `ensure_started` 只会复用本 mock。
    pub fn install(&self, state: &mut AppState) -> u16 {
        let port = self.base.rsplit(':').next().and_then(|value| value.parse::<u16>().ok()).expect("mock port");
        let value = port.to_string();
        state
            .db
            .with_conn_blocking(move |c| {
                SettingsRepo::set(c, KEY_CHROMEDRIVER_PORT, &value, &bossagent_backend::util::now_iso())
            })
            .expect("seed webdriver mock port");
        state.driver = self.manager().into();
        port
    }

    /// 为 `name`（脚本名 / `new_session` / `actions`，可带 `#<参数子串>` / `#<序号>` 限定）排入一次性覆盖。
    pub fn override_reply(&self, name: &str, reply: Reply) {
        self.shared.overrides.lock().unwrap().push((name.to_owned(), reply));
    }

    /// 让 `detect_page_state` 报告别的 URL（模拟重定向到安全验证页 / 登录页；下一次导航会把它覆盖）。
    pub fn report_page_url(&self, url: &str) {
        *self.shared.page_url.lock().unwrap() = url.to_owned();
    }

    /// 页面身份探针回报的账号（缺省 1001）；与全局 `boss.account_id` 不一致即 `BOSS_ACCOUNT_MISMATCH`。
    pub fn set_identity_account(&self, account_id: i64) {
        *self.shared.identity_account.lock().unwrap() = account_id;
    }

    pub fn records(&self) -> Records {
        self.shared.records.lock().unwrap().clone()
    }

    /// 按执行顺序的脚本名。
    pub fn script_names(&self) -> Vec<String> {
        self.records().scripts.into_iter().map(|(name, _)| name).collect()
    }

    /// 等到记录满足条件（3 s 超时），返回快照。
    pub async fn wait_for(&self, ready: impl Fn(&Records) -> bool) -> Records {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let records = self.records();
            if ready(&records) {
                return records;
            }
            assert!(tokio::time::Instant::now() < deadline, "等待 mock 记录超时：{records:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

impl Drop for WebDriverMock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// 绝不拉起进程的 ChromeDriver 操作集（同 `test_support::NoDriver` 的语义，供集成测试使用）。
struct NoSpawn;

impl DriverOps for NoSpawn {
    fn spawn(&self, _command: DriverCommand) -> BoxFuture<'_, Result<u32, String>> {
        Box::pin(async { Err("WebDriver mock 不拉起 chromedriver".to_owned()) })
    }

    fn kill(&self, _pid: u32) -> BoxFuture<'_, bool> {
        Box::pin(async { false })
    }

    fn image_name(&self, _pid: u32) -> BoxFuture<'_, Result<Option<String>, String>> {
        Box::pin(async { Ok(None) })
    }

    /// 真实探测给定的地址（管理器登记的是本 mock 的 base；mock 停掉后即连接拒绝）。
    fn status(&self, base: &str) -> BoxFuture<'_, Result<DriverStatus, DriverError>> {
        let base = base.to_owned();
        Box::pin(async move { WebDriver::new(&base)?.status().await })
    }
}

/// 取出下一个适用于本次 `(name, args)` 的覆盖（按排入顺序消费）。
fn take_override(shared: &Shared, name: &str, args: &[Value], call: usize) -> Option<Reply> {
    let mut overrides = shared.overrides.lock().unwrap();
    let first = args.first().map(Value::to_string).unwrap_or_default();
    let index = overrides
        .iter()
        .position(|(key, _)| match key.split_once('#') {
            Some((script, selector)) => {
                script == name
                    && match selector.parse::<usize>() {
                        Ok(number) => number == call,
                        Err(_) => first.contains(selector),
                    }
            }
            None => key == name,
        })?;
    Some(overrides.remove(index).1)
}

fn error_body(error: &str) -> Value {
    json!({ "value": { "error": error, "message": format!("mock: {error}") } })
}

/// 「健康页面」的默认返回值（真实页面结构的简化版；选择器候选计数固定）。
fn default_value(shared: &Shared, name: &str, args: &[Value]) -> Value {
    match name {
        "detect_page_state" => {
            let url = shared.page_url.lock().unwrap().clone();
            json!({
                "url": url,
                "loggedIn": !url.contains("/web/user"),
                "verifyPage": url.contains("/passport/zp/verify"),
                "loginForm": false,
                "bodyLength": 150_000,
                "title": "BOSS直聘",
            })
        }
        "read_page_identity" => json!({ "ok": true, "code": 0, "accountId": *shared.identity_account.lock().unwrap() }),
        "wait_for_card" => json!({
            "found": true, "byText": false, "timeout": false,
            "href": "https://www.zhipin.com/job_detail/e-1.html", "count": 1, "cardCount": 15,
            "cardText": "某公司 · Rust 开发 · 上海 · 20-30K", "candidates": { "a[href*='e-1']": 1, ".job-card-wrapper": 15 },
        }),
        "scroll_into_view" => json!({ "ok": true, "found": true }),
        "read_card" => json!({
            "found": true, "href": "https://www.zhipin.com/job_detail/e-1.html", "title": "Rust 开发", "company": "某公司",
            "salary": "20-30K", "area": "上海", "tagCount": 3,
        }),
        "click_center" => json!({
            "found": true, "how": "encryptJobId", "x": 400, "y": 300, "w": 300, "h": 120,
            "visible": true, "occluded": false, "inViewport": true, "text": "Rust 开发",
        }),
        "dom_click" => json!({ "clicked": true }),
        "wait_for_detail_panel" => json!({
            "ready": true, "timeout": false, "aligned": true, "present": true, "hrefMatch": true, "idMatch": true,
            "titleMatch": true, "companyMatch": true, "title": "Rust 开发", "company": "某公司", "jdLength": 1200,
            "href": "https://www.zhipin.com/job_detail/e-1.html", "chatButton": true, "candidates": { ".job-detail-container": 1 },
        }),
        "read_chat_button" => json!({
            "found": true, "selector": ".btn-startchat", "clickSelector": "[data-bossagent-chat=\"1\"]", "text": "立即沟通", "ka": "chat",
            "disabled": false, "visible": true, "alreadyGreeted": false, "candidates": { ".btn-startchat": 1, ".op-btn-chat": 0 },
        }),
        "detect_greeting_dialog" => json!({
            "present": false, "selector": null, "candidates": { ".dialog-wrap": 0, ".dialog-container": 0, "[role=\"dialog\"]": 0 },
        }),
        "type_and_send_chat" => json!({ "sent": true }),
        "detect_exchange_confirm" => json!({
            "present": false, "selector": null, "candidates": { ".exchange-tooltip": 0, ".dialog-wrap": 0, "[role=\"dialog\"]": 0 },
        }),
        "open_chat_page" => {
            // 会话列表项按 boss_job_id 命中；mark = true 时脚本给命中项打标记并返回定位选择器
            let mark = args.get(5).and_then(Value::as_bool).unwrap_or(false);
            json!({
                "aligned": true, "how": "bossJobId", "listSelector": ".user-list li", "itemCount": 12,
                "itemText": "某公司 · Rust 开发 · 您好，我对这个职位很感兴趣",
                "itemSelector": if mark { Some(json!("[data-bossagent-target=\"1\"]")) } else { None },
                "selectedTitle": "李女士", "selectedJobTitle": "Rust 开发工程师",
                "inputCandidates": { ".chat-input": 1 }, "candidates": { ".user-list li": 12 }, "timeout": false,
            })
        }
        "wait_for_chat_input" => json!({
            "timeout": false, "inputFound": true, "sendFound": true, "inputSelector": ".chat-input", "sendSelector": ".btn-send",
            "candidates": { ".chat-input": 1, ".btn-send": 1 },
        }),
        "read_exchange_state" => json!({
            "cards": 0, "selectorCards": 0, "textCards": 0, "cardCandidates": { ".exchange-card": 0 },
            "button_present": true, "button_enabled": true, "button_text": "换微信", "button_selector": ".btn-wechat",
            "button_by_text": false, "buttonCandidates": { ".btn-wechat": 1 },
            "clickSelector": "[data-bossagent-exchange=\"1\"]", "tooltip": false, "messageItems": 20, "scopeSelector": ".chat-conversation",
        }),
        "read_last_outgoing" => json!({
            "found": true, "text": "您好，我对这个职位很感兴趣，方便聊聊吗", "marker": "", "count": 1,
            "candidates": { ".message-item.self": 1 },
        }),
        "decode_salary" => json!({ "text": "20-30K" }),
        _ => json!({ "ok": true }),
    }
}

async fn status() -> (StatusCode, Json<Value>) {
    (
        StatusCode::OK,
        Json(
            json!({ "value": { "ready": true, "message": "Server is running", "build": { "version": "130.0.6723.70" } } }),
        ),
    )
}

async fn ok_value() -> (StatusCode, Json<Value>) {
    (StatusCode::OK, Json(json!({ "value": null })))
}

async fn new_session(State(shared): State<Arc<Shared>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    shared.records.lock().unwrap().new_sessions.push(body);
    let call = shared.next_call("new_session");
    match take_override(&shared, "new_session", &[], call) {
        Some(Reply::Error(code, error)) => {
            (StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), Json(error_body(error)))
        }
        _ => (StatusCode::OK, Json(json!({ "value": { "sessionId": "s-1" } }))),
    }
}

async fn delete_session(State(shared): State<Arc<Shared>>, Path(id): Path<String>) -> (StatusCode, Json<Value>) {
    if id == "s-1" {
        shared.records.lock().unwrap().deletes += 1;
        ok_value().await
    } else {
        (StatusCode::NOT_FOUND, Json(error_body("invalid session id")))
    }
}

async fn navigate(State(shared): State<Arc<Shared>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    let url = body["url"].as_str().unwrap_or("").to_owned();
    shared.records.lock().unwrap().navigations.push(url.clone());
    *shared.page_url.lock().unwrap() = url;
    ok_value().await
}

async fn current_url(State(shared): State<Arc<Shared>>) -> (StatusCode, Json<Value>) {
    (StatusCode::OK, Json(json!({ "value": *shared.page_url.lock().unwrap() })))
}

async fn timeouts(State(shared): State<Arc<Shared>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    shared.records.lock().unwrap().timeouts.push(body);
    ok_value().await
}

async fn actions(State(shared): State<Arc<Shared>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    // 每次请求 = 一次真实点击动作（被 chromedriver 拒绝而回退 DOM click 的那一次也计入）
    shared.records.lock().unwrap().actions += 1;
    let _ = body;
    let call = shared.next_call("actions");
    match take_override(&shared, "actions", &[], call) {
        Some(Reply::Error(code, error)) => {
            (StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), Json(error_body(error)))
        }
        _ => ok_value().await,
    }
}

async fn execute_sync(State(shared): State<Arc<Shared>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    execute(&shared, body).await
}

async fn execute_async(State(shared): State<Arc<Shared>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    execute(&shared, body).await
}

async fn execute(shared: &Arc<Shared>, body: Value) -> (StatusCode, Json<Value>) {
    let name = body["script"].as_str().and_then(scripts::marker_of).unwrap_or("unknown").to_owned();
    let args = body["args"].as_array().cloned().unwrap_or_default();
    shared.records.lock().unwrap().scripts.push((name.clone(), args.clone()));
    let call = shared.next_call(&name);
    match take_override(shared, &name, &args, call) {
        Some(Reply::Value(value)) => (StatusCode::OK, Json(json!({ "value": value }))),
        Some(Reply::Error(code, error)) => {
            (StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), Json(error_body(error)))
        }
        Some(Reply::Delay(delay)) => {
            tokio::time::sleep(delay).await;
            (StatusCode::OK, Json(json!({ "value": default_value(shared, &name, &args) })))
        }
        Some(Reply::Hang) => std::future::pending::<(StatusCode, Json<Value>)>().await,
        None => (StatusCode::OK, Json(json!({ "value": default_value(shared, &name, &args) }))),
    }
}
