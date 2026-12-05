//! 持久化熔断（PRD F-10-10 / AC-10-12；ARCH §8.4、§11.6）：触发先落库再发全局 `breaker.tripped`；health、设置页、
//! `task.snapshot` 读到同一份状态；重启（只从库里读回）不会自动解除；`PUT /api/settings` 改不了熔断键，只有
//! `POST /api/settings/breaker/reset` 能解除，且每次解除都审计并发 `breaker.reset`。已打开的 scope 再次触发不重复发事件。

mod common;

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use bossagent_backend::messaging::trip_breaker;
use bossagent_backend::tasks::events::{TaskEnvelope, KIND_BREAKER_RESET, KIND_BREAKER_TRIPPED, KIND_TASK_SNAPSHOT};
use bossagent_backend::zhipin::breaker::{CircuitBreaker, Scope};
use common::mcp::{rest, TOKEN};
use common::mqtt_mock::MqttScript;
use common::ws::{connect, recv_json};
use common::writes::{audit, breaker_open, detail_of, setting, setup};
use serde_json::json;
use tokio::sync::broadcast;

/// 在 `window` 内是否等到指定 kind 的事件（跳过其他 kind）。
async fn sees_event(rx: &mut broadcast::Receiver<TaskEnvelope>, kind: &str, window: Duration) -> bool {
    let deadline = Instant::now() + window;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(env)) if env.kind == kind => return true,
            Ok(Ok(_) | Err(broadcast::error::RecvError::Lagged(_))) => continue,
            _ => return false,
        }
    }
    false
}

#[tokio::test]
async fn a_tripped_breaker_survives_a_restart_and_only_the_reset_endpoint_clears_it() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let mut rx = st.task_events.subscribe();

    // 触发：先落库，再发全局事件（不属于任何方向 / 任务）
    let outcome = trip_breaker(&st, Scope::Send, "publish_rejected:37").await.unwrap();
    assert!(outcome.newly_opened);
    let event = common::next_task_event(&mut rx, KIND_BREAKER_TRIPPED).await;
    assert_eq!((event.project_id, event.task_id, event.status.as_deref()), (None, None, None));
    assert_eq!(
        (event.payload["scope"].clone(), event.payload["reason"].clone(), event.payload["tripped_at"].is_string()),
        (json!("send"), json!("publish_rejected:37"), true)
    );

    // health 与设置页读到的是同一份状态；另一个 scope 不受影响
    let (status, health) = rest(&st, Method::GET, "/api/health", None).await;
    assert_eq!(status, StatusCode::OK);
    let send = &health["data"]["breaker"]["send"];
    assert_eq!((send["open"].as_bool(), send["reason"].as_str(), send["tripped_at"].is_string()), (Some(true), Some("publish_rejected:37"), true));
    assert_eq!(health["data"]["breaker"]["page_write"]["open"], json!(false));
    let (status, settings) = rest(&st, Method::GET, "/api/settings", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (settings["data"]["breaker.send.open"].clone(), settings["data"]["breaker.send.reason"].as_str()),
        (json!(true), Some("publish_rejected:37"))
    );

    // 熔断键不能经 PUT /api/settings 改掉
    let (status, body) = rest(&st, Method::PUT, "/api/settings", Some(&json!({ "breaker.send.open": false }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["message"].as_str().unwrap().contains("不可通过此接口修改"), "{body}");
    assert!(breaker_open(&st, Scope::Send).await);

    // 「重启」：只从库里读回，仍然打开
    let reloaded = CircuitBreaker::load(&st.db).await.unwrap();
    assert!(reloaded.is_open(Scope::Send) && !reloaded.is_open(Scope::PageWrite));
    assert_eq!(reloaded.snapshot().send.reason.as_deref(), Some("publish_rejected:37"));

    // 新连接的 task.snapshot 带着两个 scope 的熔断状态与「正在执行」（空闲为 null）
    let mut ws = connect(f.server.port, "/ws/tasks", TOKEN).await.expect("connect");
    let first = recv_json(&mut ws).await;
    assert_eq!(first["kind"], json!(KIND_TASK_SNAPSHOT));
    assert_eq!(
        (first["payload"]["breaker"]["send"]["open"].clone(), first["payload"]["breaker"]["send"]["reason"].clone(), first["payload"]["breaker"]["page_write"]["open"].clone()),
        (json!(true), json!("publish_rejected:37"), json!(false))
    );
    assert!(first["payload"]["active_attempt"].is_null());

    // 解除：scope 非法 → 400；本就未熔断的 scope 也可以解除（was_open = false），同样审计 + 发事件
    let (status, body) = rest(&st, Method::POST, "/api/settings/breaker/reset", Some(&json!({ "scope": "nope" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["message"].as_str().unwrap().contains("scope 必须是"), "{body}");
    let (status, body) = rest(&st, Method::POST, "/api/settings/breaker/reset", Some(&json!({ "scope": "page_write" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["data"]["scope"].clone(), body["data"]["was_open"].clone(), body["data"]["breaker"]["page_write"]["open"].clone(), body["data"]["breaker"]["send"]["open"].clone()),
        (json!("page_write"), json!(false), json!(false), json!(true))
    );
    assert_eq!(common::next_task_event(&mut rx, KIND_BREAKER_RESET).await.payload, json!({ "scope": "page_write", "was_open": false }));

    let (status, body) = rest(&st, Method::POST, "/api/settings/breaker/reset", Some(&json!({ "scope": "send" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["scope"].clone(), body["data"]["was_open"].clone(), body["data"]["breaker"]["send"].clone()), (json!("send"), json!(true), json!({ "open": false, "reason": null, "tripped_at": null })));
    assert_eq!(common::next_task_event(&mut rx, KIND_BREAKER_RESET).await.payload, json!({ "scope": "send", "was_open": true }));
    // 库里：open = false，原因与时间已删除；内存镜像与「重启」后都关闭
    assert_eq!(setting(&st, "breaker.send.open").await.as_deref(), Some("false"));
    assert_eq!((setting(&st, "breaker.send.reason").await, setting(&st, "breaker.send.tripped_at").await), (None, None));
    assert!(!breaker_open(&st, Scope::Send).await);
    assert!(!CircuitBreaker::load(&st.db).await.unwrap().is_open(Scope::Send));

    // 审计：两次解除都有记录（目标 = scope，不属于任何方向）
    let rows = audit(&st, "breaker.reset").await;
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[0].target.as_deref(), rows[0].project_id, rows[0].result.as_str(), detail_of(&rows[0])),
        (Some("send"), None, "ok", json!({ "scope": "send", "was_open": true }))
    );
    assert_eq!(
        (rows[1].target.as_deref(), detail_of(&rows[1])),
        (Some("page_write"), json!({ "scope": "page_write", "was_open": false }))
    );

    // 幂等：已打开的 scope 再次触发保留首次原因与时间，也不重复发事件
    let first_trip = trip_breaker(&st, Scope::PageWrite, "verify_page").await.unwrap();
    assert!(first_trip.newly_opened);
    assert_eq!(common::next_task_event(&mut rx, KIND_BREAKER_TRIPPED).await.payload["scope"], json!("page_write"));
    let again = trip_breaker(&st, Scope::PageWrite, "another_reason").await.unwrap();
    assert!(!again.newly_opened);
    assert_eq!(again.state, first_trip.state);
    assert!(!sees_event(&mut rx, KIND_BREAKER_TRIPPED, Duration::from_millis(300)).await, "已打开的 scope 不重复发事件");
    assert_eq!(setting(&st, "breaker.page_write.reason").await.as_deref(), Some("verify_page"));
}
