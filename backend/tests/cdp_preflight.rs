//! CDP 端口预检与 Chrome 关闭策略（ARCH §4.4 规则 4、§12.5；ADR-023）：axum 假扮 Chrome DevTools 端点占住端口，
//! closer 一律注入假实现（本机可能运行着用户自己的 Chrome，测试绝不结束真实进程）。
//! 覆盖：空闲端口零延迟 → `Free`；未登记外部占用 → 409 `CDP_PORT_IN_USE{port,pid}`；已登记他方向 → 关闭并等端口释放 →
//! `ClosedOther`；已登记本方向 → `Ours` 不关闭；登记 pid 与监听者不符 → 视为外部占用；关闭失败 / 端口未释放 → 409 且保留登记；
//! 真实 closer 对非 `chrome.exe` 进程 / 端口不符的 pid 拒绝结束；`Browser.close` 只连本机端口；遗留 Chrome 按命令行识别后关闭并审计；
//! `GET /api/health` 的 `chrome` 组件（2 s 探测缓存、登记信息）。

mod common;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::routing::get;
use axum::{Json, Router};
use bossagent_backend::browser::cdp::{self, CdpProbe, LegacyChrome, Preflight};
use bossagent_backend::browser::BrowserInstance;
use bossagent_backend::error::{AppError, ErrorCode};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::settings::{SettingsRepo, KEY_CDP_PORT};
use bossagent_backend::test_support::make_state;
use common::project_without_model;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::task::AbortHandle;

const PROFILE: &str = "C:/x/.chrome_profile";

/// 装配隔离的 AppState（不启动服务、不拉起 Pi）；临时目录随返回值存活。
fn state() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let state = make_state(dir.path(), Some("test-token"), Some(5173), 43127);
    (dir, state)
}

/// 绑定再释放一个回环端口（预检应判定为空闲）。
async fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

/// 两个互不相同的回环端口：连续两次 [`free_port`] 可能拿到同一个（刚回收的端口会被立刻再分配），
/// 而登记按端口索引，同端口的两条登记会互相覆盖。
async fn two_free_ports() -> (u16, u16) {
    let first = free_port().await;
    let mut second = free_port().await;
    while second == first {
        second = free_port().await;
    }
    (first, second)
}

/// 假扮 Chrome DevTools 端点的服务：`/json/version` 回 `version(port)`（`hits` 计数），
/// `/devtools/browser/{id}` 收到 `Browser.close` 后关闭连接（`hang_ws` 为真时不应答，模拟无响应）。
struct FakeChrome {
    port: u16,
    hits: Arc<AtomicU32>,
    handle: tokio::task::JoinHandle<()>,
}

impl FakeChrome {
    /// 结束假实例：服务任务被 abort → 监听套接字关闭 → 端口释放。
    fn stop(self) {
        self.handle.abort();
    }
}

fn version_json(port: u16, ws_path: &str) -> Value {
    json!({ "Browser": "Chrome/130.0.0.0", "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}{ws_path}") })
}

async fn fake_chrome(version: impl FnOnce(u16) -> Value, hang_ws: bool) -> FakeChrome {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicU32::new(0));
    let counter = hits.clone();
    let version = version(port);
    let app = Router::new()
        .route(
            "/json/version",
            get(move || {
                let counter = counter.clone();
                let version = version.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Json(version)
                }
            }),
        )
        .route(
            "/devtools/browser/{id}",
            get(move |ws: WebSocketUpgrade| async move { ws.on_upgrade(move |socket| devtools(socket, hang_ws)) }),
        );
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    FakeChrome { port, hits, handle }
}

async fn devtools(mut socket: WebSocket, hang: bool) {
    while let Some(Ok(WsMessage::Text(text))) = socket.recv().await {
        let Ok(v) = serde_json::from_str::<Value>(text.as_str()) else {
            continue;
        };
        if v["method"] == "Browser.close" && !hang {
            let _ = socket.send(WsMessage::Close(None)).await;
            break;
        }
    }
}

/// 被 closer 调用的实例记录。
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<BrowserInstance>>>);

impl Recorder {
    fn push(&self, inst: BrowserInstance) {
        self.0.lock().unwrap().push(inst);
    }

    fn pids(&self) -> Vec<u32> {
        self.0.lock().unwrap().iter().map(|i| i.pid).collect()
    }

    fn is_empty(&self) -> bool {
        self.0.lock().unwrap().is_empty()
    }
}

/// 假 closer：只记录，不结束任何进程。
fn ok_closer(rec: Recorder) -> impl Fn(BrowserInstance) -> std::future::Ready<Result<(), AppError>> {
    move |inst| {
        rec.push(inst);
        std::future::ready(Ok(()))
    }
}

/// 假 closer：记录后返回错误（模拟关不掉）。
fn failing_closer(rec: Recorder, reason: &'static str) -> impl Fn(BrowserInstance) -> std::future::Ready<Result<(), AppError>> {
    move |inst| {
        rec.push(inst);
        std::future::ready(Err(AppError::internal(reason)))
    }
}

/// 假 closer：记录后结束假实例（abort 服务任务 → 端口释放）。
fn abort_closer(rec: Recorder, abort: AbortHandle) -> impl Fn(BrowserInstance) -> std::future::Ready<Result<(), AppError>> {
    move |inst| {
        rec.push(inst);
        abort.abort();
        std::future::ready(Ok(()))
    }
}

async fn audit_rows(state: &AppState, action: &str) -> Vec<(String, String, String)> {
    let action = action.to_owned();
    state
        .db
        .with_conn(move |c| {
            let mut stmt = c.prepare("SELECT action, result, detail_json FROM audit_log WHERE action = ?1 ORDER BY id")?;
            let rows = stmt.query_map([action], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn free_port_is_reported_instantly_and_stale_registration_is_dropped() {
    let (_dir, st) = state();
    let a = project_without_model(&st, "后端").await.id;
    let port = free_port().await;
    st.browsers.register(BrowserInstance::new(port, 4242, a, PROFILE));

    let started = Instant::now();
    let r = cdp::preflight(&st, port, a).await;
    assert_eq!(r.unwrap(), Preflight::Free, "无人监听 → 空闲");
    assert!(started.elapsed() < Duration::from_millis(400), "空闲端口不应等待重试退避：{:?}", started.elapsed());
    assert_eq!(st.browsers.get(port), None, "端口已无监听，登记随之失效");
    let probe = cdp::probe_cdp(&st.http, port).await;
    assert_eq!(probe, CdpProbe { listening: false, reachable: false, browser: None, ws_url: None, pid: None, error: None });

    // cdp.port：默认 9333；设置可改；非法值回落默认
    assert_eq!(cdp::cdp_port(&st).await, cdp::DEFAULT_CDP_PORT);
    for (raw, expected) in [("9444", 9444u16), ("abc", 9333), ("80", 9333), ("70000", 9333)] {
        let (value, ts) = (raw.to_owned(), bossagent_backend::util::now_iso());
        st.db.with_conn(move |c| SettingsRepo::set(c, KEY_CDP_PORT, &value, &ts)).await.unwrap();
        assert_eq!(cdp::cdp_port(&st).await, expected, "{raw}");
    }
}

#[tokio::test]
async fn reachable_probe_reports_browser_ws_url_and_listener_pid() {
    let (_dir, st) = state();
    let chrome = fake_chrome(|port| version_json(port, "/devtools/browser/abc"), false).await;
    let probe = cdp::probe_cdp(&st.http, chrome.port).await;
    assert!(probe.listening && probe.reachable, "{probe:?}");
    assert_eq!(probe.browser.as_deref(), Some("Chrome/130.0.0.0"));
    let expected_ws = format!("ws://127.0.0.1:{}/devtools/browser/abc", chrome.port);
    assert_eq!(probe.ws_url.as_deref(), Some(expected_ws.as_str()));
    assert_eq!(probe.error, None);
    #[cfg(windows)]
    assert_eq!(probe.pid, Some(std::process::id()), "监听者就是本测试进程");
    assert_eq!(chrome.hits.load(Ordering::SeqCst), 1, "成功一次不重试");
    chrome.stop();
}

#[tokio::test]
async fn unregistered_occupant_is_cdp_port_in_use_and_never_closed() {
    let (_dir, st) = state();
    let a = project_without_model(&st, "后端").await.id;
    let chrome = fake_chrome(|port| version_json(port, "/devtools/browser/abc"), false).await;
    let rec = Recorder::default();
    let err = cdp::preflight_with(&st, chrome.port, a, ok_closer(rec.clone())).await.unwrap_err();
    // 监听者是本测试进程：命令行不含本应用工作区的 --user-data-dir → 外部程序
    assert_eq!(err.code, ErrorCode::CdpPortInUse);
    assert_eq!(err.details["port"], json!(chrome.port));
    #[cfg(windows)]
    assert_eq!(err.details["pid"], json!(std::process::id()));
    assert!(err.message.contains("被其他程序占用"), "{}", err.message);
    assert!(rec.is_empty(), "外部占用不得结束任何进程");
    assert_eq!(chrome.hits.load(Ordering::SeqCst), 1);
    assert!(cdp::probe_cdp(&st.http, chrome.port).await.reachable, "假实例仍在运行");
    chrome.stop();
}

#[tokio::test]
async fn other_project_instance_is_closed_then_port_released() {
    let (_dir, st) = state();
    let a = project_without_model(&st, "后端").await.id;
    let b = project_without_model(&st, "前端").await.id;
    let chrome = fake_chrome(|port| version_json(port, "/devtools/browser/abc"), false).await;
    // 登记的 pid 就是监听者（测试进程），归属方向 b
    let inst = st.browsers.register(BrowserInstance::new(chrome.port, std::process::id(), b, PROFILE));
    let rec = Recorder::default();
    let closer = abort_closer(rec.clone(), chrome.handle.abort_handle());
    let r = cdp::preflight_with(&st, chrome.port, a, closer).await.unwrap();
    assert_eq!(r, Preflight::ClosedOther(inst), "关闭他方向实例后继续");
    assert_eq!(rec.pids(), vec![std::process::id()], "只结束登记的 pid");
    assert_eq!(st.browsers.get(chrome.port), None, "关闭后注销登记");
}

#[tokio::test]
async fn same_project_instance_is_ours_without_closing() {
    let (_dir, st) = state();
    let a = project_without_model(&st, "后端").await.id;
    let chrome = fake_chrome(|port| version_json(port, "/devtools/browser/abc"), false).await;
    let inst = st.browsers.register(BrowserInstance::new(chrome.port, std::process::id(), a, PROFILE));
    let rec = Recorder::default();
    let r = cdp::preflight_with(&st, chrome.port, a, ok_closer(rec.clone())).await.unwrap();
    assert_eq!(r, Preflight::Ours(inst.clone()));
    assert!(rec.is_empty(), "本方向实例不关闭");
    assert_eq!(st.browsers.get(chrome.port), Some(inst), "登记保留");
    chrome.stop();
}

#[tokio::test]
async fn registered_pid_mismatch_is_treated_as_external_occupant() {
    let (_dir, st) = state();
    let a = project_without_model(&st, "后端").await.id;
    let chrome = fake_chrome(|port| version_json(port, "/devtools/browser/abc"), false).await;
    // 登记的 pid 不是当前监听者（端口被别的进程接管）：登记失效，不得按登记 pid 结束任何进程
    st.browsers.register(BrowserInstance::new(chrome.port, 4242, a, PROFILE));
    let rec = Recorder::default();
    let err = cdp::preflight_with(&st, chrome.port, a, ok_closer(rec.clone())).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::CdpPortInUse);
    assert_eq!(st.browsers.get(chrome.port), None, "失效登记被清除");
    #[cfg(windows)]
    assert_eq!(err.details["pid"], json!(std::process::id()), "报告的是实际监听者");
    assert!(rec.is_empty());
    chrome.stop();
}

#[tokio::test]
async fn non_devtools_listener_is_cdp_port_in_use() {
    let (_dir, st) = state();
    let a = project_without_model(&st, "后端").await.id;
    // 纯文本 200：有监听、能响应，但不是 DevTools 端点
    let app = Router::new().route("/json/version", get(|| async { "hello" }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let rec = Recorder::default();
    let err = cdp::preflight_with(&st, port, a, ok_closer(rec.clone())).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::CdpPortInUse);
    assert_eq!(err.details["port"], json!(port));
    assert!(err.details["reason"].as_str().is_some_and(|r| r.contains("不是合法 JSON")), "{}", err.details);
    assert!(rec.is_empty());
    handle.abort();
}

#[tokio::test]
async fn closer_failures_keep_registration_and_report_409() {
    let (_dir, st) = state();
    let a = project_without_model(&st, "后端").await.id;
    let b = project_without_model(&st, "前端").await.id;

    // ① closer 返回错误：登记保留，409 带原因（reason 不带内部错误码前缀）
    let chrome = fake_chrome(|port| version_json(port, "/devtools/browser/abc"), false).await;
    let inst = st.browsers.register(BrowserInstance::new(chrome.port, std::process::id(), b, PROFILE));
    let err = cdp::preflight_with(&st, chrome.port, a, failing_closer(Recorder::default(), "关不掉")).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::CdpPortInUse);
    assert_eq!(err.details["reason"], json!("关不掉"));
    assert_eq!(err.details["pid"], json!(std::process::id()));
    assert!(err.message.contains("未能释放：关不掉"), "{}", err.message);
    assert_eq!(st.browsers.get(chrome.port), Some(inst), "关闭失败保留登记");
    chrome.stop();

    // ② closer 成功但端口仍被占用：等 3 s 释放超时 → 409，登记保留
    let chrome = fake_chrome(|port| version_json(port, "/devtools/browser/abc"), false).await;
    let inst = st.browsers.register(BrowserInstance::new(chrome.port, std::process::id(), b, PROFILE));
    let err = cdp::preflight_with(&st, chrome.port, a, ok_closer(Recorder::default())).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::CdpPortInUse);
    assert_eq!(err.details["reason"], json!("实例关闭后端口仍被占用"));
    assert!(err.message.contains("请手动结束"), "{}", err.message);
    assert_eq!(st.browsers.get(chrome.port), Some(inst), "端口未释放保留登记");
    chrome.stop();
}

/// 真实 closer 的安全栏：只结束 `chrome.exe`，且端口监听者必须就是登记的 pid。
#[cfg(windows)]
#[tokio::test]
async fn real_closer_refuses_non_chrome_and_mismatched_pid() {
    let (_dir, st) = state();
    let chrome = fake_chrome(|port| version_json(port, "/devtools/browser/abc"), false).await;
    // 监听者是测试进程（镜像名不是 chrome.exe）：即便登记也不结束
    let err = cdp::close_browser(&st.http, std::process::id(), Some(chrome.port)).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Internal);
    assert!(err.message.contains("不是 chrome.exe"), "{}", err.message);
    // 登记的 pid 与监听者不符：拒绝
    let err = cdp::close_browser(&st.http, 4_000_000, Some(chrome.port)).await.unwrap_err();
    assert!(err.message.contains("不是登记的"), "{}", err.message);
    // 进程已不存在：视为已关闭
    cdp::close_browser(&st.http, 4_000_000, None).await.unwrap();
    chrome.stop();
}

#[tokio::test]
async fn browser_close_over_websocket_only_trusts_loopback_port() {
    let (_dir, st) = state();
    // ① 正常：假 DevTools 端点收到 Browser.close 后关闭连接
    let ok = fake_chrome(|port| version_json(port, "/devtools/browser/abc"), false).await;
    cdp::cdp_browser_close(&st.http, ok.port).await.unwrap();
    ok.stop();
    // ② webSocketDebuggerUrl 指向别处：不连接
    let bad = fake_chrome(
        |_| json!({ "Browser": "Chrome/130.0.0.0", "webSocketDebuggerUrl": "ws://evil.example:9333/devtools/browser/x" }),
        false,
    )
    .await;
    let err = cdp::cdp_browser_close(&st.http, bad.port).await.unwrap_err();
    assert!(err.contains("不是本机端口"), "{err}");
    bad.stop();
    // ③ 端点不应答：2 s 超时
    let hang = fake_chrome(|port| version_json(port, "/devtools/browser/abc"), true).await;
    let started = Instant::now();
    let err = cdp::cdp_browser_close(&st.http, hang.port).await.unwrap_err();
    assert_eq!(err, "Browser.close 超时");
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_secs(2) && elapsed < Duration::from_secs(4), "{elapsed:?}");
    hang.stop();
    // ④ 没有 webSocketDebuggerUrl / 无监听：直接报错，不连任何地址
    let none = fake_chrome(|_| json!({ "Browser": "Chrome/130.0.0.0" }), false).await;
    assert!(cdp::cdp_browser_close(&st.http, none.port).await.unwrap_err().contains("没有 webSocketDebuggerUrl"));
    none.stop();
    assert!(cdp::cdp_browser_close(&st.http, free_port().await).await.unwrap_err().contains("没有 webSocketDebuggerUrl"));
}

#[tokio::test]
async fn shutdown_closes_registered_instances_via_injected_closer() {
    let (_dir, st) = state();
    let a = project_without_model(&st, "后端").await.id;
    let b = project_without_model(&st, "前端").await.id;
    let (p1, p2) = two_free_ports().await;
    let ia = st.browsers.register(BrowserInstance::new(p1, 4242, a, PROFILE));
    let ib = st.browsers.register(BrowserInstance::new(p2, 4243, b, PROFILE));

    // 只关方向 a 的实例（删方向前）；closer 失败的保留登记且不进返回列表
    let rec = Recorder::default();
    let closed = cdp::close_instances(&st, |i| i.project_id == a, failing_closer(rec.clone(), "关不掉")).await;
    assert!(closed.is_empty(), "{closed:?}");
    assert_eq!(rec.pids(), vec![4242]);
    assert_eq!(st.browsers.for_project(a), vec![ia.clone()]);

    let rec = Recorder::default();
    let closed = cdp::close_instances(&st, |i| i.project_id == a, ok_closer(rec.clone())).await;
    assert_eq!(closed, vec![ia.clone()]);
    assert_eq!(rec.pids(), vec![4242]);
    assert!(st.browsers.for_project(a).is_empty());
    assert_eq!(st.browsers.all(), vec![ib.clone()], "方向 b 的实例不受影响");
}

#[tokio::test]
async fn real_shutdown_paths_on_free_ports_unregister_without_killing() {
    let (_dir, st) = state();
    let a = project_without_model(&st, "后端").await.id;
    let (p1, p2) = two_free_ports().await;
    // 端口无监听：真实 closer 视为已关闭（不会碰 pid 4242 / 4243）
    let ia = st.browsers.register(BrowserInstance::new(p1, 4242, a, PROFILE));
    let ib = st.browsers.register(BrowserInstance::new(p2, 4243, a + 1, PROFILE));
    assert_eq!(cdp::shutdown_project(&st, a + 1).await, vec![ib.clone()]);
    assert_eq!(st.browsers.all(), vec![ia.clone()], "只注销该方向的实例");
    assert_eq!(cdp::shutdown_all(&st).await, vec![ia]);
    assert!(st.browsers.is_empty());
}

#[tokio::test]
async fn legacy_chromes_are_closed_by_closer_and_audited() {
    let (_dir, st) = state();
    let a = project_without_model(&st, "后端").await.id;
    let profile = |id: i64| st.paths.home.join("projects").join(format!("p_{id}")).join(".chrome_profile");
    let list = vec![
        LegacyChrome { pid: 4242, port: Some(9333), project_id: Some(a), profile_dir: profile(a) },
        LegacyChrome { pid: 4243, port: None, project_id: None, profile_dir: profile(999) },
        LegacyChrome { pid: 4244, port: Some(9333), project_id: Some(a), profile_dir: profile(a) },
    ];
    let rec = Recorder::default();
    let closer_rec = rec.clone();
    let closed = cdp::close_legacy(&st, list, move |inst| {
        let rec = closer_rec.clone();
        async move {
            rec.push(inst.clone());
            if inst.pid == 4244 { Err(AppError::internal("关不掉")) } else { Ok(()) }
        }
    })
    .await;
    assert_eq!(closed.iter().map(|l| l.pid).collect::<Vec<_>>(), vec![4242, 4243], "关闭失败的遗留实例不进结果");
    assert_eq!(rec.pids(), vec![4242, 4243, 4244]);
    // 逐条审计 chrome.cleanup：pid / 端口 / 方向 / 来源 / 错误
    let rows = audit_rows(&st, "chrome.cleanup").await;
    assert_eq!(rows.iter().map(|r| r.1.as_str()).collect::<Vec<_>>(), vec!["ok", "ok", "error"]);
    let detail: Vec<Value> = rows.iter().map(|r| serde_json::from_str(&r.2).unwrap()).collect();
    assert_eq!(detail[0], json!({ "pid": 4242, "port": 9333, "project_id": a, "source": "startup", "error": null }));
    assert_eq!(detail[1], json!({ "pid": 4243, "port": null, "project_id": null, "source": "startup", "error": null }));
    assert_eq!(detail[2]["error"], json!("INTERNAL: 关不掉"), "审计保留内部错误码");

    // 实际枚举（PowerShell 读 chrome.exe 命令行）：不归属本应用工作区的 Chrome 一律不列入，也不写审计
    let home = st.paths.home.clone();
    let found = tokio::task::spawn_blocking(move || cdp::legacy_chromes(&home)).await.unwrap();
    assert!(found.is_empty(), "临时 HOME 下没有本应用的 Chrome：{found:?}");
    assert!(cdp::reconcile_startup(&st).await.is_empty());
    assert_eq!(audit_rows(&st, "chrome.cleanup").await.len(), 3, "无遗留实例时不写审计");
}

#[tokio::test]
async fn health_reports_chrome_on_cdp_port_with_short_cache() {
    use axum::http::Method;
    let (_dir, st) = state();
    let a = project_without_model(&st, "后端").await.id;
    let chrome = fake_chrome(|port| version_json(port, "/devtools/browser/abc"), false).await;
    let (port, ts) = (chrome.port.to_string(), bossagent_backend::util::now_iso());
    st.db.with_conn(move |c| SettingsRepo::set(c, KEY_CDP_PORT, &port, &ts)).await.unwrap();

    // 未登记的外部实例：reachable / pid 有值，registered=false
    let (status, body) = common::mcp::rest(&st, Method::GET, "/api/health", None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let ch = &body["data"]["chrome"];
    assert_eq!(ch["port"], json!(chrome.port));
    assert_eq!(ch["reachable"], json!(true));
    assert_eq!(ch["browser"], json!("Chrome/130.0.0.0"));
    assert_eq!(ch["registered"], json!(false));
    assert!(ch["project_id"].is_null());
    #[cfg(windows)]
    assert_eq!(ch["pid"], json!(std::process::id()));
    assert_eq!(body["data"]["env"]["chrome"], json!("130.0.0.0-test"));

    // 2 s 缓存：轮询不再打探测请求
    let hits = chrome.hits.load(Ordering::SeqCst);
    let (_, again) = common::mcp::rest(&st, Method::GET, "/api/health", None).await;
    assert_eq!(again["data"]["chrome"]["port"], json!(chrome.port));
    assert_eq!(chrome.hits.load(Ordering::SeqCst), hits, "缓存命中不应重新探测");

    // 登记本方向实例（pid = 监听者）：registered / project_id 出现
    st.browsers.register(BrowserInstance::new(chrome.port, std::process::id(), a, PROFILE));
    let (_, body) = common::mcp::rest(&st, Method::GET, "/api/health", None).await;
    let ch = &body["data"]["chrome"];
    assert_eq!(ch["registered"], json!(true), "登记信息不依赖探测缓存");
    assert_eq!(ch["project_id"], json!(a));

    // 失效后重新探测；实例退出 → null
    st.cdp_probe.invalidate();
    let chrome_port = chrome.port;
    chrome.stop();
    wait_free(chrome_port).await;
    let (_, body) = common::mcp::rest(&st, Method::GET, "/api/health", None).await;
    assert!(body["data"]["chrome"].is_null(), "{}", body["data"]["chrome"]);
}

/// 等端口真正释放（abort 服务任务在下一次调度点生效）。
async fn wait_free(port: u16) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while TcpListener::bind(("127.0.0.1", port)).await.is_err() {
        assert!(Instant::now() < deadline, "port {port} not released");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// 测试结束（含 panic）时结束子进程。
#[cfg(windows)]
struct KillOnDrop(Arc<Mutex<Option<std::process::Child>>>);

#[cfg(windows)]
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(c) = self.0.lock().unwrap().as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Windows：用 Python 起一个带本应用工作区 `--user-data-dir` 与 `--remote-debugging-port` 的假 Chrome
/// （`tests/mock/fake_chrome.py`），验证预检按命令行识别归属 → 关闭 → 端口释放 → `Free`。
/// closer 由测试注入并只结束这个子进程；本机没有 Python 时跳过。
#[cfg(windows)]
#[tokio::test]
async fn legacy_chrome_with_our_profile_dir_is_closed_and_port_freed() {
    let Some(python) = bossagent_backend::env_detect::detect_python().path else {
        eprintln!("python not found; skipping");
        return;
    };
    let (_dir, st) = state();
    let a = project_without_model(&st, "后端").await.id;
    let port = free_port().await;
    let profile = st.paths.home.join("projects").join(format!("p_{a}")).join(".chrome_profile");
    std::fs::create_dir_all(&profile).unwrap();
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("mock").join("fake_chrome.py");
    let mut cmd = bossagent_backend::process::hidden(&python);
    cmd.arg(&script)
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg(format!("--remote-debugging-port={port}"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let child = Arc::new(Mutex::new(Some(cmd.spawn().expect("spawn fake chrome"))));
    let _guard = KillOnDrop(child.clone());
    // 等子进程开始监听
    let deadline = Instant::now() + Duration::from_secs(20);
    while tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err() {
        assert!(Instant::now() < deadline, "fake chrome did not start listening");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let child_pid = cdp::port_pid(port);
    assert_eq!(child_pid, child.lock().unwrap().as_ref().map(std::process::Child::id), "netstat 找到的是子进程");

    let rec = Recorder::default();
    let (pool, closer_rec) = (child.clone(), rec.clone());
    let r = cdp::preflight_with(&st, port, a, move |inst| {
        let (pool, rec) = (pool.clone(), closer_rec.clone());
        async move {
            rec.push(inst);
            let mut guard = pool.lock().unwrap();
            if let Some(c) = guard.as_mut() {
                let _ = c.kill();
                let _ = c.wait();
            }
            *guard = None;
            Ok(())
        }
    })
    .await
    .unwrap();
    assert_eq!(r, Preflight::Free, "遗留 Chrome 关闭后端口释放");
    assert_eq!(rec.pids(), child_pid.iter().copied().collect::<Vec<_>>(), "关闭的是子进程，不是测试进程");
    assert!(st.browsers.all().is_empty(), "遗留实例不登记");
    assert_eq!(cdp::port_pid(port), None, "端口已释放");
}
