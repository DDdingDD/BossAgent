//! `/ws/tasks`（ARCH §9.3、AC-02-10）：真实监听 + WebSocket 客户端。
//!
//! 覆盖：升级请求同 REST 鉴权、首帧 `task.snapshot`、`task.update` / `task.log` 按序转发（信封必带
//! task_id / project_id / status）、心跳、第二条连接的快照携带当前任务、`GET /api/tasks/events?since=` 补偿、
//! 订阅方落后 → `Lagged` → 带 `resync` 提示的快照。

mod common;

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use bossagent_backend::tasks::events::{TaskEventBus, KIND_TASK_LOG, KIND_TASK_SNAPSHOT, KIND_TASK_UPDATE};
use bossagent_backend::tasks::queue::TaskKind;
use bossagent_backend::tasks::service;
use bossagent_backend::test_support::{app, make_state, oneshot, request};
use common::mcp::{bind, create_project_via_rest, rest, serve, spawn_server, TOKEN};
use common::ws::{connect, recv_json, upgrade_headers, ws_request};
use common::*;
use futures_util::SinkExt;
use serde_json::json;
use std::sync::Arc;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn upgrade_requires_runtime_token() {
    let server = spawn_server().await;
    let st = &server.state;
    let host = format!("127.0.0.1:{}", server.port);
    // 与 REST 同层鉴权：无令牌 / 错令牌 401；令牌齐全后进入升级提取器（oneshot 无 OnUpgrade → 426）
    let resp = oneshot(app(st.clone()), request(Method::GET, "/ws/tasks", upgrade_headers(&host, None))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = oneshot(app(st.clone()), request(Method::GET, "/ws/tasks", upgrade_headers(&host, Some("bad")))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = oneshot(app(st.clone()), request(Method::GET, "/ws/tasks", upgrade_headers(&host, Some(TOKEN)))).await;
    assert_eq!(resp.status(), StatusCode::UPGRADE_REQUIRED, "oneshot 下升级提取器缺少 OnUpgrade");
    // 真实客户端：无令牌握手失败（HTTP 401）
    let err = tokio_tungstenite::connect_async(ws_request(server.port, "/ws/tasks", None)).await.expect_err("without token must fail");
    assert!(matches!(err, tokio_tungstenite::tungstenite::Error::Http(ref r) if r.status() == StatusCode::UNAUTHORIZED), "{err:?}");
}

#[tokio::test]
async fn stream_starts_with_snapshot_then_forwards_updates_and_logs() {
    let server = spawn_server().await;
    let st = &server.state;
    let pid = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();

    // 1. 首帧：task.snapshot——空闲时 current 为 null，seq = 最新全局 seq，信封 task 字段为 null
    let mut ws = connect(server.port, "/ws/tasks", TOKEN).await.expect("connect");
    let first = recv_json(&mut ws).await;
    assert_eq!(first["kind"], json!(KIND_TASK_SNAPSHOT));
    assert!(first["task_id"].is_null() && first["project_id"].is_null() && first["status"].is_null(), "{first}");
    let latest = st.task_events.latest_seq();
    assert_eq!(first["seq"], json!(latest));
    assert_eq!(first["payload"]["latest_seq"], json!(latest));
    assert!(first["payload"]["current"].is_null());
    // 快照带当前方向的登录状态视图（从未登录 → missing）
    assert_eq!(first["payload"]["login_state"]["status"], json!("missing"));
    assert_eq!(first["payload"]["login_state"]["project_id"], json!(pid));
    // 快照带两个 scope 的熔断状态与「正在执行」的平台写（空闲时为 null）
    assert_eq!((first["payload"]["breaker"]["send"]["open"].clone(), first["payload"]["breaker"]["page_write"]["open"].clone()), (json!(false), json!(false)));
    assert!(first["payload"]["active_attempt"].is_null());

    // 2. 入队（queued）→ 启动（running）→ 日志：按序到达，信封带 task_id / project_id / status
    let (_slot, _cancel, row) = launch_fake_task(st, pid, TaskKind::Login).await;
    let queued = recv_json(&mut ws).await;
    assert_eq!(queued["kind"], json!(KIND_TASK_UPDATE));
    assert_eq!(queued["task_id"], json!(row.id));
    assert_eq!(queued["project_id"], json!(pid));
    assert_eq!(queued["status"], json!("queued"));
    assert_eq!(queued["payload"]["id"], json!(row.id));
    assert_eq!(queued["payload"]["project_name"], json!("后端"));
    assert!(queued["ts"].as_str().is_some_and(|s| s.contains('T')));
    let running = recv_json(&mut ws).await;
    assert_eq!(running["kind"], json!(KIND_TASK_UPDATE));
    assert_eq!(running["status"], json!("running"));
    assert!(running["seq"].as_u64().unwrap() > queued["seq"].as_u64().unwrap());
    let file = st.paths.home.join(row.log_path.as_deref().unwrap());
    let line = service::append_log(st, row.id, pid, Some(&file), "info", "打开登录页", None, None);
    let log = recv_json(&mut ws).await;
    assert_eq!(log["kind"], json!(KIND_TASK_LOG));
    assert_eq!(log["task_id"], json!(row.id));
    assert_eq!(log["project_id"], json!(pid));
    assert_eq!(log["status"], json!("running"), "日志信封的 status 取队列实时状态");
    assert_eq!(log["payload"]["n"], json!(line.n));
    assert_eq!(log["payload"]["message"], json!("打开登录页"));

    // 3. 心跳
    ws.send(Message::text(r#"{"type":"ping"}"#)).await.unwrap();
    let pong = recv_json(&mut ws).await;
    assert_eq!(pong["kind"], json!("pong"));

    // 4. 补偿：GET /api/tasks/events?since=<首帧 seq> 得到之后全部 3 条且完整
    let (status, body) = rest(st, Method::GET, &format!("/api/tasks/events?since={latest}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let events = body["data"]["events"].as_array().unwrap();
    assert_eq!(events.iter().map(|e| e["kind"].as_str().unwrap()).collect::<Vec<_>>(), vec![KIND_TASK_UPDATE, KIND_TASK_UPDATE, KIND_TASK_LOG]);
    assert_eq!(body["data"]["events_complete"], json!(true));

    // 5. 第二条连接：快照携带当前任务（实时状态），与 GET /api/tasks/current 一致
    let mut second = connect(server.port, "/ws/tasks", TOKEN).await.expect("connect");
    let snap = recv_json(&mut second).await;
    assert_eq!(snap["kind"], json!(KIND_TASK_SNAPSHOT));
    assert_eq!(snap["payload"]["current"]["id"], json!(row.id));
    assert_eq!(snap["payload"]["current"]["status"], json!("running"));
    assert_eq!(snap["payload"]["current"]["project_name"], json!("后端"));
    let (_, body) = rest(st, Method::GET, "/api/tasks/current", None).await;
    assert_eq!(snap["payload"]["current"], body["data"]["task"], "快照与 REST 当前任务同源");

    // 6. 两条连接都收到后续事件；关闭后服务端任务正常结束
    let line = service::append_log(st, row.id, pid, Some(&file), "warn", "等待扫码", None, None);
    for sock in [&mut ws, &mut second] {
        let env = recv_json(sock).await;
        assert_eq!((env["kind"].clone(), env["payload"]["n"].clone()), (json!(KIND_TASK_LOG), json!(line.n)));
    }
    ws.close(None).await.ok();
    second.close(None).await.ok();
    tokio::time::sleep(Duration::from_millis(100)).await;
}

#[tokio::test]
async fn lagged_subscriber_gets_resync_snapshot() {
    // 小容量总线：一次性发布 10 条而订阅方（ws 任务）尚未被轮询 → 必然 Lagged
    let dir = tempfile::tempdir().unwrap();
    let (listener, port) = bind().await;
    let mut state = make_state(dir.path(), Some(TOKEN), Some(5173), port);
    state.task_events = Arc::new(TaskEventBus::with_capacity(4));
    let server = serve(dir, state, listener);
    let st = &server.state;

    let mut ws = connect(port, "/ws/tasks", TOKEN).await.expect("connect");
    let first = recv_json(&mut ws).await;
    assert_eq!(first["kind"], json!(KIND_TASK_SNAPSHOT));
    let last = first["seq"].as_u64().unwrap();
    for i in 0..10 {
        st.task_events.publish(KIND_TASK_UPDATE, None, None, None, json!({ "type": "burst", "i": i }));
    }
    // 下一帧：带 lagged / resync 的快照（客户端据此走 GET /api/tasks/events?since= 补偿）；之后只送达仍保留在通道中的事件
    let mut resync = None;
    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while resync.is_none() || received.len() < 4 {
        assert!(Instant::now() < deadline, "frames: {received:?}");
        let env = recv_json(&mut ws).await;
        if env["kind"] == json!(KIND_TASK_SNAPSHOT) {
            assert_eq!(env["payload"]["hint"], json!("resync"), "{env}");
            assert!(env["payload"]["lagged"].as_u64().unwrap() >= 1, "{env}");
            assert!(env["seq"].as_u64().unwrap() >= last + 10, "快照 seq 为最新全局 seq：{env}");
            assert!(env["payload"]["current"].is_null());
            assert_eq!(env["payload"]["latest_seq"], env["seq"]);
            resync = Some(env);
        } else {
            received.push(env["payload"]["i"].as_u64().unwrap());
        }
    }
    assert_eq!(received, vec![6, 7, 8, 9], "Lagged 后只送达仍保留在通道中的事件");
    // 快照 seq 之后没有再丢事件：补偿接口从快照 seq 起为空
    let since = resync.unwrap()["seq"].as_u64().unwrap();
    let (status, body) = rest(st, Method::GET, &format!("/api/tasks/events?since={since}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["events"], json!([]));
    ws.close(None).await.ok();
}
