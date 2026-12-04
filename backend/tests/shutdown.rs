//! 应用关闭与「停止当前任务」分离（ARCH §7.1、PRD F-02-04 / AC-02-10、ADR-023）：
//! `POST /api/system/shutdown` 触发优雅关闭信号并审计；`POST /api/tasks/current/stop` 只停任务，
//! 空闲时幂等，绝不关闭应用。

mod common;

use std::time::Duration;

use axum::http::{Method, StatusCode};
use bossagent_backend::state::AppState;
use bossagent_backend::tasks::queue::{TaskKind, TaskStatus};
use bossagent_backend::test_support::{app, headers, oneshot, request};
use common::mcp::{create_project_via_rest, rest, spawn_server};
use common::{finish_fake_task, launch_fake_task};
use serde_json::json;

async fn app_stop_requests(state: &AppState) -> i64 {
    state
        .db
        .with_conn(|c| c.query_row("SELECT COUNT(*) FROM audit_log WHERE action = 'app.stop.request'", [], |r| r.get(0)))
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
