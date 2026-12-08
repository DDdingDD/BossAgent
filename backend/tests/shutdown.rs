//! 应用关闭与「停止当前任务」分离（ARCH §7.1、PRD F-02-04 / AC-02-10、ADR-023）：
//! `POST /api/system/shutdown` 触发优雅关闭信号并审计；`POST /api/tasks/current/stop` 只停任务，
//! 空闲时幂等，绝不关闭应用。退出流程本身（`shutdown::run`）另有两项：先停 Pi 再等 HTTP 服务器排空，排空有上限。

mod common;

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use bossagent_backend::agent::PiStatus;
use bossagent_backend::pid_file::PidFile;
use bossagent_backend::shutdown::HTTP_DRAIN_TIMEOUT;
use bossagent_backend::state::AppState;
use bossagent_backend::tasks::queue::{TaskKind, TaskStatus};
use bossagent_backend::test_support::{app, headers, make_state, oneshot, request};
use common::mcp::{bind, create_project_via_rest, rest, spawn_server, TOKEN};
use common::{finish_fake_task, has_node, launch_fake_task, mock_state_on, project, wait_status};
use serde_json::json;

async fn app_stop_requests(state: &AppState) -> i64 {
    audit_count(state, "app.stop.request").await
}

async fn audit_count(state: &AppState, action: &str) -> i64 {
    let action = action.to_owned();
    state
        .db
        .with_conn(move |c| c.query_row("SELECT COUNT(*) FROM audit_log WHERE action = ?1", [action], |r| r.get(0)))
        .await
        .unwrap()
}

#[tokio::test]
async fn shutdown_endpoint_signals_graceful_stop() {
    let server = spawn_server().await;
    let st = &server.state;
    let mut shutdown = st.shutdown.subscribe();
    let host = format!("127.0.0.1:{}", st.actual_port);

    // 与 REST 同层鉴权：无令牌 401，且不触发关闭
    let resp = oneshot(app(st.clone()), request(Method::POST, "/api/system/shutdown", headers(None, &host))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(!shutdown.has_changed().unwrap(), "鉴权失败不得触发关闭");

    let (status, body) = rest(st, Method::POST, "/api/system/shutdown", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"], json!({ "stopping": true }));
    tokio::time::timeout(Duration::from_secs(2), shutdown.changed())
        .await
        .expect("shutdown signalled")
        .expect("channel open");
    assert!(*shutdown.borrow());
    assert_eq!(app_stop_requests(st).await, 1);
    // 稍后订阅者也能看到已触发（Electron 兜底期间的诊断）
    assert!(*st.shutdown.subscribe().borrow());
}

#[tokio::test]
async fn stopping_current_task_never_shuts_down_the_app() {
    let server = spawn_server().await;
    let st = &server.state;
    let pid = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    let shutdown = st.shutdown.subscribe();

    // 空闲：幂等 200，task 为 null，不关应用
    let (status, body) = rest(st, Method::POST, "/api/tasks/current/stop", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"], json!({ "stopping": false, "task": null }));

    // 运行中：停止当前任务 → 取消信号、行与队列置 stopping；应用不关
    let (slot, cancel, row) = launch_fake_task(st, pid, TaskKind::Login).await;
    let (status, body) = rest(st, Method::POST, "/api/tasks/current/stop", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["stopping"], json!(true));
    assert_eq!(body["data"]["task"]["id"], json!(row.id));
    assert_eq!(body["data"]["task"]["status"], json!("stopping"));
    assert!(*cancel.borrow());
    assert_eq!(st.tasks.current().map(|t| t.status), Some(TaskStatus::Stopping));

    // 任务体收尾后：当前无任务 → 再次停止幂等；全程未触发关闭、无 app.stop.request 审计
    finish_fake_task(st, slot, row.id, TaskStatus::Stopped, None).await;
    let (status, body) = rest(st, Method::POST, "/api/tasks/current/stop", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"], json!({ "stopping": false, "task": null }));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!shutdown.has_changed().unwrap(), "停止任务不得触发应用关闭");
    assert_eq!(app_stop_requests(st).await, 0);
}

#[tokio::test]
async fn shutdown_task_cleanup_stops_and_waits_for_terminal_state() {
    let server = spawn_server().await;
    let st = &server.state;
    let pid = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    let (slot, cancel, row) = launch_fake_task(st, pid, TaskKind::Collection).await;

    let cleanup = tokio::spawn({ let st = st.clone(); async move { bossagent_backend::tasks::service::stop_for_shutdown(&st).await } });
    tokio::task::yield_now().await;
    assert!(*cancel.borrow(), "退出必须先通知任务停止");
    assert!(!cleanup.is_finished(), "任务未收尾时退出流程必须等待");
    finish_fake_task(st, slot, row.id, TaskStatus::Stopped, None).await;
    assert!(tokio::time::timeout(Duration::from_secs(2), cleanup).await.unwrap().unwrap());
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());
}

#[tokio::test(start_paused = true)]
async fn shutdown_task_cleanup_has_a_bounded_timeout() {
    let mut server = spawn_server().await;
    let st = &mut server.state;
    let pid = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    let (slot, _cancel, _row) = launch_fake_task(st, pid, TaskKind::Login).await;
    st.task_limits.stop_reply_deadline = Duration::ZERO;

    assert!(!bossagent_backend::tasks::service::stop_for_shutdown(st).await);
    assert!(st.tasks.current().is_some(), "超时测试中的假任务仍占槽，由测试末尾释放");
    drop(slot);
}

/// 一条永不结束的 SSE 响应：客户端拿到响应头后不读完，服务器眼里它就是一条排不空的在途请求
/// （Pi 在 `/mcp` 上的 standalone SSE 流对服务器来说正是这样）。
fn never_ending_stream() -> axum::Router {
    use axum::response::sse::Event;

    axum::Router::new().route(
        "/never-ending",
        axum::routing::get(|| async {
            axum::response::Sse::new(futures_util::stream::repeat_with(|| Ok::<_, std::convert::Infallible>(Event::default().data("ping"))))
        }),
    )
}

/// 以真实监听运行退出流程（路由附加一条永不结束的 SSE），返回退出任务与它使用的 PID 文件路径。
fn spawn_exit(st: AppState, listener: tokio::net::TcpListener) -> (tokio::task::JoinHandle<anyhow::Result<()>>, std::path::PathBuf) {
    let pid_path = st.paths.home.join("bossagent.pid");
    let app = app(st.clone()).merge(never_ending_stream());
    let exit = tokio::spawn(async move {
        let pid_file = PidFile::acquire(&st.paths.home).expect("pid file");
        bossagent_backend::shutdown::run(listener, app, st, &pid_file).await
    });
    (exit, pid_path)
}

/// 持有一条 `/never-ending` 响应（已收到响应头，不读完）。
async fn hold_stream(st: &AppState) -> reqwest::Response {
    let host = format!("127.0.0.1:{}", st.actual_port);
    let response = reqwest::Client::new()
        .get(format!("http://{host}/never-ending"))
        .header("X-BossAgent-Token", st.cfg.runtime_token.as_deref().unwrap_or(""))
        .send()
        .await
        .expect("connect");
    assert_eq!(response.status(), StatusCode::OK);
    response
}

/// 回归：退出必须先停 Pi，再等 HTTP 服务器排空。Pi 连上 `/mcp` 后持有一条不结束的 SSE 流，服务器要等它结束才排空；
/// 这里用一条「Pi 停下来才断开」的客户端连接代替它——先等排空再停 Pi 的顺序会让退出流程永远卡住
/// （打包版实测：后端从不自行退出，只能靠 Electron 超时后的 `taskkill`）。
#[tokio::test]
async fn exit_stops_pi_before_waiting_for_the_http_server_to_drain() {
    if !has_node() {
        eprintln!("node not found on PATH; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (listener, port) = bind().await;
    let st = mock_state_on(dir.path(), "ready", port).await;
    let _ = project(&st, "退出").await;
    st.pi.start_current(&st).await.expect("start pi");
    wait_status(&st, PiStatus::Ready).await;
    let (exit, pid_path) = spawn_exit(st.clone(), listener);
    let held = hold_stream(&st).await; // 相当于 Pi 的 /mcp 流
    let probe = st.clone();
    let release = tokio::spawn(async move {
        while probe.pi.snapshot().status != PiStatus::Idle {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(held); // Pi 已停 → 它的连接随之断开
    });

    st.shutdown.trigger();

    tokio::time::timeout(Duration::from_secs(15), exit)
        .await
        .expect("退出流程没有自行结束：服务器在等 Pi 的连接，Pi 在等退出流程来停")
        .expect("exit task panicked")
        .expect("shutdown::run failed");
    release.await.expect("release task panicked");
    assert_eq!(st.pi.snapshot().status, PiStatus::Idle);
    assert_eq!(audit_count(&st, "pi.stopped").await, 1, "退出必须停掉运行中的 Pi");
    assert_eq!(audit_count(&st, "app.stop").await, 1);
    assert!(!pid_path.exists(), "退出后释放 PID 文件");
}

/// 排空有上限：还有客户端连着没结束的请求时，退出流程等满上限就照常结束，不陪着一个不读完的客户端一直等。
#[tokio::test]
async fn exit_does_not_wait_forever_for_an_open_request() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, port) = bind().await;
    let st = make_state(dir.path(), Some(TOKEN), Some(5173), port);
    let (exit, pid_path) = spawn_exit(st.clone(), listener);
    let held = hold_stream(&st).await; // 全程不断开

    let started = Instant::now();
    st.shutdown.trigger();
    tokio::time::timeout(HTTP_DRAIN_TIMEOUT + Duration::from_secs(10), exit)
        .await
        .expect("退出流程陪着没结束的请求一直等了下去")
        .expect("exit task panicked")
        .expect("shutdown::run failed");
    assert!(
        started.elapsed() >= Duration::from_millis(1500),
        "应当等满排空上限再放弃，实际 {:?}",
        started.elapsed()
    );
    assert_eq!(audit_count(&st, "app.stop").await, 1);
    assert!(!pid_path.exists(), "退出后释放 PID 文件");
    drop(held);
}
