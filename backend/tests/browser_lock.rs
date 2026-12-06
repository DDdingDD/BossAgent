//! 全局浏览器锁与 Chrome 实例登记（ARCH §4.4、§8.3、ADR-007 / ADR-023）：登录持锁时采集 / 页面写一律
//! 409 `BROWSER_BUSY{holder}`，不等待；守卫释放经 `/ws/tasks` 广播 `browser_lock.released`，
//! 并可用 `GET /api/tasks/events?since=` 补偿。登录 / 采集端点随执行器加入，这里直接驱动 `AppState` 上的锁。

mod common;

use axum::http::{Method, StatusCode};
use bossagent_backend::browser::BrowserInstance;
use bossagent_backend::browser_lock::{LockKind, Owner};
use bossagent_backend::error::ErrorCode;
use bossagent_backend::tasks::events::KIND_BROWSER_LOCK;
use common::mcp::{create_project_via_rest, rest, spawn_server, TOKEN};
use common::ws::{connect, recv_json};
use serde_json::json;

#[tokio::test]
async fn login_lock_blocks_collection_until_released_and_notifies_task_stream() {
    let server = spawn_server().await;
    let st = &server.state;
    let pid = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    let mut ws = connect(server.port, "/ws/tasks", TOKEN).await.expect("ws connect");
    assert_eq!(recv_json(&mut ws).await["kind"], "task.snapshot");

    // 登录持锁（10 min 租约）：采集 / 页面写 / 页面写预览 / 切到浏览器窗口一律 409 BROWSER_BUSY，持有者信息完整
    let mut guard = st.browser_lock.try_acquire(Owner::new(LockKind::Login, pid, Some(41), Some(600)), &st.task_events).unwrap();
    for kind in [LockKind::Collection, LockKind::PageWrite, LockKind::PageWritePreview, LockKind::Focus] {
        let err = st.browser_lock.try_acquire(Owner::new(kind, pid, None, None), &st.task_events).unwrap_err();
        assert_eq!(err.code, ErrorCode::BrowserBusy);
        assert_eq!(err.details["holder"]["kind"], json!("login"));
        assert_eq!(err.details["holder"]["task_id"], json!(41));
        assert_eq!(err.details["holder"]["project_id"], json!(pid));
        assert!(err.details["holder"]["lease_expires_at"].is_string());
    }
    assert_eq!(st.browser_lock.holder().map(|h| (h.kind, h.task_id)), Some((LockKind::Login, Some(41))));
    assert!(st.task_events.replay_after(0).0.iter().all(|e| e.kind != KIND_BROWSER_LOCK), "获取不发释放事件");

    // 任务体续租：持有者与守卫看到的到期时间一致
    guard.renew(600);
    let holder = st.browser_lock.holder().unwrap();
    assert_eq!(holder.lease_expires_at, guard.owner().lease_expires_at);
    assert!(holder.lease_expires_at.is_some());

    // 释放 → 实时流收到 browser_lock.released；补偿接口同样可取
    let since = st.task_events.latest_seq();
    drop(guard);
    assert!(st.browser_lock.holder().is_none());
    let frame = recv_json(&mut ws).await;
    assert_eq!(frame["kind"], KIND_BROWSER_LOCK);
    assert_eq!((frame["task_id"].as_i64(), frame["project_id"].as_i64()), (Some(41), Some(pid)));
    assert_eq!(frame["status"], json!(null));
    assert_eq!(frame["payload"], json!({ "kind": "login", "task_id": 41, "project_id": pid }));
    let (status, body) = rest(st, Method::GET, &format!("/api/tasks/events?since={since}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let events = body["data"]["events"].as_array().unwrap();
    assert_eq!(events.len(), 1, "{body}");
    assert_eq!(events[0]["kind"], KIND_BROWSER_LOCK);
    assert_eq!(body["data"]["events_complete"], json!(true));

    // 释放后采集可获取（无租约）；任务终结后锁再次空闲
    let collection = st.browser_lock.try_acquire(Owner::new(LockKind::Collection, pid, Some(42), None), &st.task_events).unwrap();
    assert!(st.browser_lock.holder().unwrap().lease_expires_at.is_none());
    drop(collection);
    assert!(st.browser_lock.holder().is_none());
}

#[tokio::test]
async fn instances_register_per_port_and_remove_per_project() {
    let server = spawn_server().await;
    let st = &server.state;
    assert!(st.browsers.is_empty());
    let a = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    let b = create_project_via_rest(st, "前端").await["id"].as_i64().unwrap();
    st.browsers.register(BrowserInstance::new(9333, 4242, a, st.paths.home.join("projects/p_a/.chrome_profile")));
    st.browsers.register(BrowserInstance::new(9444, 4243, b, st.paths.home.join("projects/p_b/.chrome_profile")));
    assert_eq!(st.browsers.get(9333).unwrap().pid, 4242);
    assert_eq!(st.browsers.for_project(b).iter().map(|i| i.port).collect::<Vec<_>>(), vec![9444]);
    // 同端口重复登记 → 覆盖；删除方向只移除该方向的实例
    st.browsers.register(BrowserInstance::new(9333, 5000, b, "projects/p_b/.chrome_profile"));
    assert_eq!(st.browsers.get(9333).unwrap().pid, 5000);
    assert!(st.browsers.for_project(a).is_empty());
    assert_eq!(st.browsers.remove_project(b).len(), 2);
    assert!(st.browsers.is_empty());
}
