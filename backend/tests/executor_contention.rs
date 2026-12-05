//! 执行器串行（PRD F-10-04 / AC-10-23；ARCH §11.6 L6）：平台写全局一次只跑一条。第一次写卡在平台 I/O 时，第二次写只等待
//! 一个上限，超时 → 409 `WRITE_IN_PROGRESS`——票据保持已批准、不消费、不碰平台、不开尝试行；第一次结束后同一张票据可以直接重试。
//! `task.snapshot.active_attempt` 让界面看到正在执行的那条。只连进程内 mock broker。

mod common;

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use bossagent_backend::messaging::WriteAction;
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::attempts::{COMPLETED, RESULT_VERIFIED};
use bossagent_backend::tasks::events::KIND_TASK_SNAPSHOT;
use bossagent_backend::zhipin::history::FRIEND_LIST_PATH;
use bossagent_backend::zhipin::user::{USER_INFO_PATH, WT_PATH};
use common::boss_mock::BossMock;
use common::mcp::TOKEN;
use common::mqtt_mock::MqttScript;
use common::ws::{connect, recv_json};
use common::writes::{
    approve, attempts, execute, friend, friend_page, open_tickets, preview, set_hr, setup_with, ticket_of, wind_back_throttle, BOSS_ID, MQTT_WAIT,
};
use serde_json::{json, Value};

/// 等到执行器里有在途的平台写，返回其快照。
async fn wait_active(state: &AppState) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(active) = state.executor.active() {
            return active;
        }
        assert!(Instant::now() < deadline, "第一次平台写没有进入执行器");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// 等到 mock 收到 `want` 次该路径的请求。
async fn wait_hits(boss: &BossMock, path: &str, want: u32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while boss.hits_for(path) < want {
        assert!(Instant::now() < deadline, "等待 {path} 第 {want} 次请求超时");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_second_write_waits_briefly_then_refuses_without_consuming_its_ticket() {
    // get/wt 每次慢 1 s：把平台写按在执行器里；好友列表按「A 点前 / A 核验 / B 点前 / B 核验」依次应答
    let f = setup_with(
        vec![
            (WT_PATH, vec![json!({ "code": 0, "zpData": { "wt2": "wt2-from-wt" }, "__delay_ms": 1000 })]),
            (
                FRIEND_LIST_PATH,
                vec![friend_page(vec![], false), friend_page(vec![friend("e-j1", BOSS_ID)], false), friend_page(vec![], false), friend_page(vec![friend("e-j5", "B-secret-boss-9")], false)],
            ),
        ],
        MqttScript::default(),
        Duration::from_millis(200),
        MQTT_WAIT,
    )
    .await;
    let st = f.state();
    let (pid, a_job, b_job) = (f.project_id, f.job_id, f.ids["j5"]);
    set_hr(&st, b_job, Some("B-secret-boss-9"), Some(2002)).await;

    // 两张票据都在第一次执行之前批准：B 的等待只能发生在执行器上
    let (status, body) = preview(&st, pid, b_job, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let b_ticket = ticket_of(&body);
    assert_eq!(approve(&st, &b_ticket).await.0, StatusCode::OK);
    let (status, body) = preview(&st, pid, a_job, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let a_ticket = ticket_of(&body);
    assert_eq!(approve(&st, &a_ticket).await.0, StatusCode::OK);

    // A 在后台执行，直到卡在 get/wt；此时「正在执行」是 A
    let b_body = json!({ "confirmation_id": b_ticket, "channel": "mqtt" });
    let st_a = st.clone();
    let a = tokio::spawn(async move { execute(&st_a, pid, a_job, WriteAction::SendGreeting, json!({ "confirmation_id": a_ticket, "channel": "mqtt" })).await });
    let active = wait_active(&st).await;
    wait_hits(&f.boss, WT_PATH, 1).await;
    assert_eq!((active["job_id"].as_i64(), active["action"].as_str(), active["project_id"].as_i64()), (Some(a_job), Some("send_greeting"), Some(pid)));
    assert!(matches!(active["status"].as_str(), Some("reserved" | "attempted")), "{active}");
    assert!(active["job_title"].as_str().is_some_and(|t| !t.is_empty()) && active["company"].as_str().is_some_and(|t| !t.is_empty()), "{active}");

    // B：只等 200 ms → 409 WRITE_IN_PROGRESS；票据不消费、没有 B 的尝试行、平台零请求
    let (status, body) = execute(&st, pid, b_job, WriteAction::SendGreeting, b_body.clone()).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("WRITE_IN_PROGRESS")), "{body}");
    assert!(st.executor.active().is_some(), "A 仍在执行");
    let tickets = open_tickets(&st, pid).await;
    assert_eq!((tickets.len(), tickets[0]["id"].as_str(), tickets[0]["status"].as_str()), (1, Some(b_ticket.as_str()), Some("approved")), "票据保持已批准");
    assert!(attempts(&st, pid).await.iter().all(|row| row.job_id == a_job), "被拒绝的执行不开尝试行");
    assert_eq!((f.boss.hits_for(USER_INFO_PATH), f.boss.hits_for(WT_PATH)), (3, 1), "两张预览 + A 的账号核对；B 没有走到任何平台请求");

    // 界面：新连接的快照能看到正在执行的是 A
    let mut ws = connect(f.server.port, "/ws/tasks", TOKEN).await.expect("connect");
    let first = recv_json(&mut ws).await;
    assert_eq!(first["kind"], json!(KIND_TASK_SNAPSHOT));
    assert_eq!(
        (first["payload"]["active_attempt"]["job_id"].as_i64(), first["payload"]["active_attempt"]["action"].as_str()),
        (Some(a_job), Some("send_greeting"))
    );
    assert_eq!(first["payload"]["breaker"]["send"]["open"], json!(false));

    // A 完成，执行器清空
    let (status, body) = a.await.expect("task A");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("greeting_verified"), "{body}");
    assert!(st.executor.active().is_none());

    // B 用同一张已批准的票据重试：A 已占用发送间隔，拨回后正常发送并核验
    wind_back_throttle(&st, 100).await;
    let (status, body) = execute(&st, pid, b_job, WriteAction::SendGreeting, b_body).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("greeting_verified"), "{body}");
    assert!(open_tickets(&st, pid).await.is_empty(), "两张票据都已消费");

    // 两条尝试都走到已核验；平台请求各两次（A / B 的点前检查与核验）
    let rows = attempts(&st, pid).await;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.status == COMPLETED && row.result.as_deref() == Some(RESULT_VERIFIED)), "{rows:?}");
    assert_eq!((f.boss.hits_for(FRIEND_LIST_PATH), f.boss.hits_for(WT_PATH), f.boss.hits_for(USER_INFO_PATH)), (4, 2, 4));
    let records = f.mqtt.records();
    assert_eq!((records.connections.len(), records.publishes.len()), (2, 2));
}