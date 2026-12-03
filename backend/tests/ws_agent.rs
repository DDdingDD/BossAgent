//! `/ws/agent`（ARCH §9.3、ADR-009；验证项 #1 Rust 侧）：真实监听 + WebSocket 客户端。
//!
//! 覆盖：升级请求同 REST 鉴权（无令牌 401 / 错 Origin 403 / 真实握手带令牌 101）、非法与未知 project_id 的
//! 400 / 404、连接先发 `pi.state` 快照、逐条转发信封并按 `?project_id=` 过滤、心跳、
//! 订阅方落后 → `Lagged` → 带 `resync` 提示的快照。

mod common;

use std::net::SocketAddr;
use std::time::Duration;

use axum::http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode};
use bossagent_backend::agent::PiStatus;
use bossagent_backend::bus::{EventBus, KIND_AGENT_EVENT, KIND_PI_STATE};
use bossagent_backend::state::AppState;
use bossagent_backend::test_support::{app, headers, oneshot, request};
use common::*;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};

const TOKEN: &str = "test-token";

struct Server {
    /// 持有临时目录直到服务结束。
    _dir: tempfile::TempDir,
    state: AppState,
    port: u16,
    handle: tokio::task::JoinHandle<()>,
}

async fn spawn_server(scenario: &str, bus: Option<EventBus>) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut state = mock_state_on(dir.path(), scenario, port).await;
    if let Some(bus) = bus {
        state.bus = bus;
    }
    let srv = app(state.clone());
    let handle = tokio::spawn(async move {
        axum::serve(listener, srv).await.unwrap();
    });
    Server { _dir: dir, state, port, handle }
}

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// 真实握手请求：传入 `Request` 时 tungstenite 原样发送，需自行带齐握手头。
fn ws_request(port: u16, path: &str, token: Option<&str>) -> Request<()> {
    let builder = Request::builder()
        .uri(format!("ws://127.0.0.1:{port}{path}"))
        .header(header::HOST, format!("127.0.0.1:{port}"))
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_VERSION, "13")
        .header(header::SEC_WEBSOCKET_KEY, "dGhlIHNhbXBsZSBub25jZQ==");
    let builder = match token {
        Some(t) => builder.header("X-BossAgent-Token", t),
        None => builder,
    };
    builder.body(()).unwrap()
}

async fn connect(port: u16, path: &str) -> anyhow::Result<Ws> {
    let (ws, _) = tokio_tungstenite::connect_async(ws_request(port, path, Some(TOKEN))).await?;
    Ok(ws)
}

async fn recv_json(ws: &mut Ws) -> Value {
    let deadline = Duration::from_secs(10);
    loop {
        let msg = tokio::time::timeout(deadline, ws.next())
            .await
            .expect("ws frame before deadline")
            .expect("stream open")
            .expect("ws frame ok");
        match msg {
            Message::Text(text) => return serde_json::from_str(text.as_str()).expect("frame is json"),
            Message::Ping(_) | Message::Pong(_) => continue,
            other => panic!("unexpected frame {other:?}"),
        }
    }
}

fn upgrade_headers(host: &str, token: Option<&str>) -> HeaderMap {
    let mut h = headers(token, host);
    h.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    h.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    h.insert("sec-websocket-version", HeaderValue::from_static("13"));
    h.insert("sec-websocket-key", HeaderValue::from_static("dGhlIHNhbXBsZSBub25jZQ=="));
    h
}

#[tokio::test]
async fn upgrade_requires_token_origin_and_valid_project() {
    if !has_node() {
        eprintln!("node not found on PATH; skipping");
        return;
    }
    let server = spawn_server("ready", None).await;
    let st = &server.state;
    let host = format!("127.0.0.1:{}", server.port);
    let p = project(st, "方向A").await;

    // 升级请求与 REST 同层鉴权：无令牌 401、错令牌 401、错 Origin 403
    let resp = oneshot(app(st.clone()), request(Method::GET, "/ws/agent", upgrade_headers(&host, None))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = oneshot(app(st.clone()), request(Method::GET, "/ws/agent", upgrade_headers(&host, Some("bad")))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let mut h = upgrade_headers(&host, Some(TOKEN));
    h.insert(header::ORIGIN, HeaderValue::from_static("http://evil.test"));
    let resp = oneshot(app(st.clone()), request(Method::GET, "/ws/agent", h)).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    // 查询参数中的令牌不被接受
    let resp = oneshot(app(st.clone()), request(Method::GET, &format!("/ws/agent?token={TOKEN}"), upgrade_headers(&host, None))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 鉴权与参数校验均通过后进入升级提取器；oneshot 没有 hyper 的 OnUpgrade 扩展，提取器以 426 结束
    //（101 只能由真实连接证明，见下方 connect）。非法 project_id → 400；不存在的方向 → 404（先于升级判定）
    let resp = oneshot(app(st.clone()), request(Method::GET, "/ws/agent", upgrade_headers(&host, Some(TOKEN)))).await;
    assert_eq!(resp.status(), StatusCode::UPGRADE_REQUIRED, "oneshot 下升级提取器缺少 OnUpgrade");
    let resp = oneshot(app(st.clone()), request(Method::GET, "/ws/agent?project_id=abc", upgrade_headers(&host, Some(TOKEN)))).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let resp = oneshot(app(st.clone()), request(Method::GET, &format!("/ws/agent?project_id={}", p.id + 100), upgrade_headers(&host, Some(TOKEN)))).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    // 真实客户端：无令牌握手失败（HTTP 401）
    let err = tokio_tungstenite::connect_async(ws_request(server.port, "/ws/agent", None)).await.expect_err("without token must fail");
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => assert_eq!(resp.status(), StatusCode::UNAUTHORIZED),
        other => panic!("unexpected error {other:?}"),
    }
    // 未知方向的真实握手 → 404
    let err = tokio_tungstenite::connect_async(ws_request(server.port, &format!("/ws/agent?project_id={}", p.id + 100), Some(TOKEN)))
        .await
        .expect_err("unknown project must fail");
    assert!(matches!(err, tokio_tungstenite::tungstenite::Error::Http(ref r) if r.status() == StatusCode::NOT_FOUND), "{err:?}");
    server.handle.abort();
}

#[tokio::test]
async fn stream_starts_with_snapshot_then_forwards_filtered_events() {
    if !has_node() {
        eprintln!("node not found on PATH; skipping");
        return;
    }
    let server = spawn_server("ready", None).await;
    let st = &server.state;
    let p1 = project(st, "方向B").await;
    let p2 = bossagent_backend::api::rest::projects::create_project(st, "方向C", Value::Object(Default::default())).await.unwrap().0;
    st.pi.start_current(st).await.unwrap();
    wait_status(st, PiStatus::Ready).await;

    let mut ws = connect(server.port, &format!("/ws/agent?project_id={}", p1.id)).await.expect("connect");
    // 1. 首帧：pi.state 快照（seq = 最新全局 seq）
    let first = recv_json(&mut ws).await;
    assert_eq!(first["kind"], json!(KIND_PI_STATE));
    assert_eq!(first["project_id"], json!(p1.id));
    assert_eq!(first["payload"]["status"], json!("ready"));
    assert_eq!(first["payload"]["model"]["id"], json!("mock-sonnet"));
    assert!(first["payload"]["last_seq"].is_null(), "载荷不含 last_seq，信封 seq 即补偿起点");
    let last = first["seq"].as_u64().unwrap();
    assert_eq!(last, st.bus.latest_seq());

    // 2. 他方向事件被过滤；本方向与全局事件按序到达
    st.bus.publish(KIND_AGENT_EVENT, Some(p2.id), json!({ "type": "other" }));
    st.bus.publish(KIND_AGENT_EVENT, Some(p1.id), json!({ "type": "mine" }));
    st.bus.publish(KIND_AGENT_EVENT, None, json!({ "type": "global" }));
    let a = recv_json(&mut ws).await;
    let b = recv_json(&mut ws).await;
    assert_eq!(a["payload"]["type"], json!("mine"), "{a}");
    assert_eq!(b["payload"]["type"], json!("global"), "{b}");
    assert!(a["seq"].as_u64().unwrap() > last && b["seq"].as_u64().unwrap() > a["seq"].as_u64().unwrap());
    assert_eq!(a["kind"], json!(KIND_AGENT_EVENT));
    assert!(a["ts"].as_str().is_some_and(|s| s.contains('T')));

    // 3. Pi 真实事件：prompt → 流式事件透传 → agent_settled
    ws.send(Message::text(r#"{"type":"ping"}"#)).await.unwrap();
    let pong = recv_json(&mut ws).await;
    assert_eq!(pong["kind"], json!("pong"));
    st.pi.prompt(st, "通过 ws 看事件").await.unwrap();
    let mut saw_update = false;
    let mut saw_settled = false;
    let mut saw_streaming = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while !saw_settled {
        assert!(std::time::Instant::now() < deadline, "未收到 agent_settled");
        let env = recv_json(&mut ws).await;
        match env["kind"].as_str().unwrap() {
            KIND_PI_STATE if env["payload"]["status"] == "streaming" => saw_streaming = true,
            KIND_AGENT_EVENT => match env["payload"]["type"].as_str().unwrap() {
                "message_update" => saw_update = true,
                "agent_settled" => saw_settled = true,
                _ => {}
            },
            _ => {}
        }
    }
    assert!(saw_update && saw_streaming);
    // settled 之后状态回到 ready（事件先透传、再应用效果）
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let env = recv_json(&mut ws).await;
        if env["kind"] == json!(KIND_PI_STATE) && env["payload"]["status"] == "ready" {
            assert_eq!(env["payload"]["is_streaming"], json!(false));
            break;
        }
        assert!(std::time::Instant::now() < deadline, "未回到 ready：{env}");
    }

    // 4. 客户端关闭 → 服务端任务结束（无 panic）；不带 project_id 的连接照常拿到快照
    ws.close(None).await.ok();
    let mut plain = connect(server.port, "/ws/agent").await.expect("connect");
    let snap = recv_json(&mut plain).await;
    assert_eq!(snap["kind"], json!(KIND_PI_STATE));
    assert_eq!(snap["payload"]["session"]["name"], json!("通过 ws 看事件"));
    plain.close(None).await.ok();
    tokio::time::sleep(Duration::from_millis(100)).await;
    server.handle.abort();
}

#[tokio::test]
async fn lagged_subscriber_gets_resync_snapshot() {
    if !has_node() {
        eprintln!("node not found on PATH; skipping");
        return;
    }
    // 小容量总线：一次性发布 10 条而订阅方（ws 任务）尚未被轮询 → 必然 Lagged
    let server = spawn_server("ready", Some(EventBus::with_capacity(4))).await;
    let st = &server.state;
    let p = project(st, "方向D").await;
    st.pi.start_current(st).await.unwrap();
    wait_status(st, PiStatus::Ready).await;

    let mut ws = connect(server.port, "/ws/agent").await.expect("connect");
    let first = recv_json(&mut ws).await;
    assert_eq!(first["kind"], json!(KIND_PI_STATE));
    let last = first["seq"].as_u64().unwrap();
    for i in 0..10 {
        st.bus.publish(KIND_AGENT_EVENT, Some(p.id), json!({ "type": "burst", "i": i }));
    }
    // 下一帧：带 lagged / resync 的快照（客户端据此走 GET /api/agent/state?since= 补偿）
    let mut resync = None;
    let mut received = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while resync.is_none() || received.len() < 4 {
        assert!(std::time::Instant::now() < deadline, "frames: {received:?}");
        let env = recv_json(&mut ws).await;
        if env["kind"] == json!(KIND_PI_STATE) {
            assert_eq!(env["payload"]["hint"], json!("resync"), "{env}");
            assert!(env["payload"]["lagged"].as_u64().unwrap() >= 1, "{env}");
            assert!(env["seq"].as_u64().unwrap() >= last + 10, "快照 seq 为最新全局 seq：{env}");
            resync = Some(env);
        } else {
            received.push(env["payload"]["i"].as_u64().unwrap());
        }
    }
    assert_eq!(received, vec![6, 7, 8, 9], "Lagged 后只送达仍保留在通道中的事件");
    ws.close(None).await.ok();
    server.handle.abort();
}
