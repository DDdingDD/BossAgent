//! 消息的 MQTT 通道：CONNECT → CONNACK → T2（`attempted`）→ PUBLISH QoS1 → PUBACK → 以平台历史精确核验；
//! PUBACK 超时 / 无法识别 / 断连一律 `unverified`（待核对，不熔断、不退还预占），下行明确拒绝码才判 `rejected` 并熔断；
//! 尝试点之前的失败一律 `released`（PRD AC-10-5 / 13 / 19；ARCH §10.2、§10.7、§11.6）。只连进程内 mock broker。

mod common;

use std::time::Duration;

use axum::http::{Method, StatusCode};
use bossagent_backend::bus::KIND_CONVERSATION_UPDATE;
use bossagent_backend::conversations::{self, ReadMark};
use bossagent_backend::messaging::execute::WARNING_UNVERIFIED;
use bossagent_backend::messaging::WriteAction;
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::attempts::{COMPLETED, NEEDS_REVIEW, RELEASED, RESULT_REJECTED, RESULT_UNVERIFIED, RESULT_VERIFIED};
use bossagent_backend::storage::repos::conversations::{ALREADY_SENT, ConversationRepo, MESSAGE_VERIFIED, OUTGOING, REJECTED, UNVERIFIED};
use bossagent_backend::tasks::events::{KIND_ATTEMPT_UPDATE, KIND_BREAKER_TRIPPED};
use bossagent_backend::util::{iso_at, sha256_hex};
use bossagent_backend::zhipin::breaker::Scope;
use bossagent_backend::zhipin::history::{FRIEND_LIST_PATH, HISTORY_PATH};
use bossagent_backend::zhipin::mask::mask_text;
use bossagent_backend::zhipin::protocol::CHAT_TOPIC;
use bossagent_backend::zhipin::throttle::KEY_LAST_SEND_TS;
use bossagent_backend::zhipin::user::{USER_INFO_PATH, WT_PATH};
use common::mcp::{next_event, rest};
use common::mqtt_mock::{MqttScript, PublishBehavior};
use common::writes::{
    approve, attempts, audit, breaker_open, chat_rows, conversation, detail_of, execute, friend, friend_page, friend_pages, greeting_count_key, history, item,
    preview, run, setting, setup, setup_with, ticket_of, wind_back_throttle, ACCOUNT_ID, BOSS_ID, HR_UID, T0, WT2,
};
use serde_json::{json, Value};
use time::OffsetDateTime;

const TEXT: &str = "您好，请问这个岗位的团队目前有几位 Rust 工程师？";

/// 消息链路的 wapi 剧本：`friend_pages_n` 次好友列表都命中 `e-j1`，历史按 `history_hits` 依次返回。
fn scripts(friend_pages_n: usize, history_hits: Vec<Value>) -> Vec<(&'static str, Vec<Value>)> {
    let page = friend_page(vec![friend("e-j1", BOSS_ID)], false);
    vec![(FRIEND_LIST_PATH, friend_pages(friend_pages_n, page)), (HISTORY_PATH, history_hits)]
}

/// 命中外发消息的历史条目。
fn echo(text: &str) -> Value {
    history(vec![item(ACCOUNT_ID, HR_UID, json!({ "text": text, "time": T0 }))])
}

#[tokio::test]
async fn a_message_publishes_over_mqtt_and_is_verified_through_history() {
    let f = setup(scripts(4, vec![history(vec![]), history(vec![]), echo(TEXT), echo(TEXT)]), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let mut task_rx = st.task_events.subscribe();
    let mut agent_rx = st.bus.subscribe();

    let body = run(&st, pid, job_id, WriteAction::SendMessage, json!({ "text": TEXT })).await;
    let data = &body["data"];
    assert_eq!(data["status"], json!("message_verified"), "{body}");
    let attempt = &data["attempt"];
    assert_eq!(
        (attempt["status"].as_str(), attempt["result"].as_str(), attempt["attempt_point"].as_str(), attempt["channel"].as_str(), attempt["error_code"].as_str()),
        (Some("completed"), Some("verified"), Some("message_publish"), Some("mqtt"), None)
    );
    assert_eq!(data["warnings"], json!([]));
    let view = &data["conversation"];
    assert_eq!(view["job_id"], json!(job_id));
    assert_eq!((view["last_direction"].clone(), view["greeting_sent_at"].clone(), view["wechat_exchange_state"].clone()), (json!("outgoing"), json!(null), json!("none")));
    let messages = view["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 1);
    assert_eq!(
        (messages[0]["direction"].as_str(), messages[0]["source"].as_str(), messages[0]["delivery_state"].as_str(), messages[0]["content"].as_str()),
        (Some("outgoing"), Some("user"), Some("message_verified"), Some(mask_text(TEXT).as_str()))
    );

    // 事件：任务总线 reserved → attempted → completed，然后 agent 总线会话更新
    let statuses = [
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
    ];
    assert_eq!(statuses.iter().map(|e| e.status.as_deref()).collect::<Vec<_>>(), [Some("reserved"), Some("attempted"), Some("completed")]);
    assert!(statuses.iter().all(|e| e.project_id == Some(pid) && e.task_id.is_none() && e.payload["id"] == attempt["id"]));
    assert_eq!(statuses[1].payload["attempt_point"], json!("message_publish"));
    let update = next_event(&mut agent_rx, KIND_CONVERSATION_UPDATE);
    assert_eq!((update.project_id, update.payload["job_id"].clone()), (Some(pid), json!(job_id)));
    assert_eq!((update.payload["delivery_state"].clone(), update.payload["last_direction"].clone()), (json!("message_verified"), json!("outgoing")));

    // 库内：尝试行只存哈希与核验详情；会话与外发行已落库（内容脱敏）
    let rows = attempts(&st, pid).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!((row.status.as_str(), row.result.as_deref(), row.attempt_point.as_deref(), row.error_code.as_deref(), row.account_id.as_deref()), (COMPLETED, Some(RESULT_VERIFIED), Some("message_publish"), None, Some("42")));
    assert_eq!(row.detail_json, json!({ "verify": "history", "attempt": 1 }));
    assert_eq!((row.text_hash.as_deref(), row.reservation_json["quota"].clone()), (Some(sha256_hex(TEXT.as_bytes()).as_str()), json!("message")));
    let stored = conversation(&st, pid, job_id).await.expect("conversation");
    assert_eq!((stored.boss_remote_id.as_deref(), stored.hr_name.as_deref(), stored.hr_title.as_deref(), stored.last_direction.as_deref()), (Some(BOSS_ID), Some("王女士"), Some("HR"), Some(OUTGOING)));
    let chats = chat_rows(&st, pid, job_id).await;
    assert_eq!(chats.len(), 1);
    assert_eq!((chats[0].direction.as_str(), chats[0].source.as_str(), chats[0].delivery_state.as_str()), (OUTGOING, "user", MESSAGE_VERIFIED));
    assert_eq!(
        (chats[0].content.as_str(), chats[0].confirmation_id.as_deref(), chats[0].text_sha256.as_deref()),
        (mask_text(TEXT).as_str(), Some(row.confirmation_id.as_str()), Some(sha256_hex(TEXT.as_bytes()).as_str()))
    );
    // 外发行的时间是平台条目的时间（不是本地落库时刻）：之后同步读到同一条平台消息时按时间去重
    assert_eq!(chats[0].sent_at.as_deref(), Some(iso_at(OffsetDateTime::from_unix_timestamp(T0).unwrap()).as_str()));
    assert_ne!(chats[0].sent_at.as_deref(), row.finished_at.as_deref());
    let (status, body) = rest(&st, Method::POST, &format!("/api/jobs/{job_id}/conversation/sync?project_id={pid}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["messages"].as_array().expect("messages").len(), 1, "同一条平台消息不再插副本：{body}");
    // 节流：消息只占间隔，不计入每日招呼
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_some());
    assert!(setting(&st, &greeting_count_key()).await.is_none());

    // MQTT：一次连接（口令取 get/wt，带方向 Cookie，结束后主动断开）+ 一条 QoS1 PUBLISH
    let records = f.mqtt.records();
    assert_eq!(records.connections.len(), 1);
    let connection = &records.connections[0];
    assert_eq!((connection.password.as_deref(), connection.username.as_deref(), connection.disconnected), (Some("wt2-from-wt"), Some("token-42|0"), true));
    assert!(connection.cookie.as_deref().is_some_and(|c| c.contains(&format!("wt2={WT2}"))));
    assert_eq!(records.publishes.len(), 1);
    assert_eq!((records.publishes[0].topic.as_str(), records.publishes[0].qos, records.publishes[0].text.as_deref()), (CHAT_TOPIC, 1, Some(TEXT)));

    // 请求计数（按当前实现记录）：预览 = 好友列表 + 历史 + getUserInfo；执行 = getUserInfo + 前置同步（好友列表 + 历史）+ wt2 + 好友列表 + 核验；
    // 随后的 REST 同步 = 好友列表 + 历史
    assert_eq!((f.boss.hits_for(FRIEND_LIST_PATH), f.boss.hits_for(HISTORY_PATH), f.boss.hits_for(WT_PATH), f.boss.hits_for(USER_INFO_PATH)), (4, 4, 1, 2));

    // 审计：attempt id / 通道 / text_sha256 / 核验详情，不含正文与登录态；响应里同样没有
    let writes = audit(&st, "platform.write").await;
    assert_eq!(writes.len(), 1);
    let target = format!("attempt:{}", row.id);
    assert_eq!((writes[0].result.as_str(), writes[0].target.as_deref(), writes[0].project_id), ("completed", Some(target.as_str()), Some(pid)));
    let detail = detail_of(&writes[0]);
    assert_eq!(
        (detail["text_sha256"].clone(), detail["attempt_id"].as_i64(), detail["channel"].as_str(), detail["detail"].clone()),
        (json!(sha256_hex(TEXT.as_bytes())), Some(row.id), Some("mqtt"), json!({ "verify": "history", "attempt": 1 }))
    );
    // 审计不含正文；审计与响应都不含登录态与 HR 平台标识（响应里的消息内容是脱敏后的，这里恰好与原文相同）
    assert!(!writes[0].detail_json.as_deref().unwrap().contains(TEXT), "审计不含正文");
    for secret in [WT2, BOSS_ID, "token-42", "wt2-from-wt"] {
        assert!(!writes[0].detail_json.as_deref().unwrap().contains(secret), "审计泄露 {secret}");
        assert!(!body.to_string().contains(secret), "响应泄露 {secret}");
    }
}

#[tokio::test]
async fn a_verified_message_marks_the_conversation_read() {
    // 历史依次是：后台同步（一条用户还没看过的 HR 消息）、预览与前置同步的空历史、两次核验命中
    let scripts = vec![
        (FRIEND_LIST_PATH, friend_pages(4, friend_page(vec![friend("e-j1", BOSS_ID)], false))),
        (
            HISTORY_PATH,
            vec![history(vec![item(HR_UID, ACCOUNT_ID, json!({ "text": "在吗，方便聊聊吗", "time": T0 }))]), history(vec![]), history(vec![]), echo(TEXT), echo(TEXT)],
        ),
    ];
    let f = setup(scripts, MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    conversations::sync_job(&st, pid, job_id, ReadMark::KeepUnread).await.unwrap().expect("conversation");
    // 用户很久没打开过这个会话（水位早于这条 HR 消息）→ 未读 1；MCP / 执行器路径的同步本身不标记
    let conversation_id = conversation(&st, pid, job_id).await.expect("row").id;
    let hr_message_at = iso_at(OffsetDateTime::from_unix_timestamp(T0).unwrap());
    let watermark = iso_at(OffsetDateTime::from_unix_timestamp(T0 - 3_600).unwrap());
    st.db
        .with_conn(move |c| {
            c.execute("UPDATE conversations SET last_read_at = ?2 WHERE id = ?1", rusqlite::params![conversation_id, watermark])?;
            ConversationRepo::recompute_unread(c, conversation_id)?;
            Ok(())
        })
        .await
        .unwrap();
    let (_, body) = rest(&st, Method::GET, &format!("/api/conversations/unread?project_id={pid}"), None).await;
    assert_eq!(body["data"], json!([{ "job_id": job_id, "unread_count": 1, "last_message_at": hr_message_at }]));

    // 发送成功：用户刚在会话里发了消息 → 标记已读；结果里的会话未读数已是 0，水位前移到发送时刻
    let body = run(&st, pid, job_id, WriteAction::SendMessage, json!({ "text": TEXT })).await;
    assert_eq!(body["data"]["status"], json!("message_verified"), "{body}");
    assert_eq!(body["data"]["conversation"]["unread_count"], json!(0));
    let stored = conversation(&st, pid, job_id).await.expect("row");
    assert_eq!(stored.unread_count, 0);
    assert!(stored.last_read_at.as_deref().is_some_and(|at| at > hr_message_at.as_str()), "水位不低于最新消息：{:?}", stored.last_read_at);
    let (_, body) = rest(&st, Method::GET, &format!("/api/conversations/unread?project_id={pid}"), None).await;
    assert_eq!(body["data"], json!([]));
}

#[tokio::test]
async fn a_puback_after_the_wait_window_is_unverified_and_keeps_the_reservation() {
    // PUBACK 300 ms 后才到，而客户端只等 100 ms：无法判定是否送达
    let script = MqttScript { on_publish: vec![PublishBehavior::AckAfterDelay(Duration::from_millis(300))], ..MqttScript::default() };
    let f = setup_with(scripts(3, vec![history(vec![]), history(vec![])]), script, Duration::from_secs(5), Duration::from_millis(100)).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);

    let body = run(&st, pid, job_id, WriteAction::SendMessage, json!({ "text": TEXT })).await;
    let data = &body["data"];
    assert_eq!(data["status"], json!("unverified"), "{body}");
    let attempt = &data["attempt"];
    assert_eq!((attempt["status"].as_str(), attempt["result"].as_str(), attempt["error_code"].as_str()), (Some("needs_manual_review"), Some("unverified"), None));
    let warnings = data["warnings"].as_array().expect("warnings");
    assert!(warnings.contains(&json!(WARNING_UNVERIFIED)) && warnings.iter().any(|w| w.as_str().is_some_and(|w| w.contains("待核对"))), "{warnings:?}");
    let rows = attempts(&st, pid).await;
    assert_eq!((rows[0].status.as_str(), rows[0].result.as_deref(), rows[0].detail_json.clone()), (NEEDS_REVIEW, Some(RESULT_UNVERIFIED), json!({ "verify": "publish_unknown", "reason": "no_puback" })));
    let chats = chat_rows(&st, pid, job_id).await;
    assert_eq!((chats.len(), chats[0].delivery_state.as_str(), chats[0].sent_at.as_deref()), (1, UNVERIFIED, None), "外发行停在 unverified");
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_some(), "尝试点之后预占不退还");
    assert!(!breaker_open(&st, Scope::Send).await, "未核验不熔断");
    assert_eq!(f.mqtt.records().publishes.len(), 1);
    // 进入待核对列表
    let (status, body) = rest(&st, Method::GET, &format!("/api/attempts?project_id={pid}&status=needs_manual_review"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["items"].as_array().expect("items").len(), 1);
    assert_eq!(body["data"]["items"][0]["id"], json!(rows[0].id));
}

#[tokio::test]
async fn a_downstream_rejection_code_completes_as_rejected_and_trips_the_send_breaker() {
    let script = MqttScript { on_publish: vec![PublishBehavior::RejectDownstream(37)], ..MqttScript::default() };
    let f = setup(scripts(3, vec![history(vec![]), history(vec![])]), script).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let mut task_rx = st.task_events.subscribe();

    let body = run(&st, pid, job_id, WriteAction::SendMessage, json!({ "text": TEXT })).await;
    let data = &body["data"];
    assert_eq!(data["status"], json!("rejected"), "{body}");
    let attempt = &data["attempt"];
    assert_eq!(
        (attempt["status"].as_str(), attempt["result"].as_str(), attempt["error_code"].as_str()),
        (Some("completed"), Some("rejected"), Some("PLATFORM_REJECTED"))
    );
    assert!(data["warnings"].as_array().expect("warnings").iter().any(|w| w.as_str().is_some_and(|w| w.contains("平台明确拒绝"))), "{data}");
    let rows = attempts(&st, pid).await;
    assert_eq!((rows[0].status.as_str(), rows[0].result.as_deref(), rows[0].error_code.as_deref(), rows[0].detail_json.clone()), (COMPLETED, Some(RESULT_REJECTED), Some("PLATFORM_REJECTED"), json!({ "code": 37 })));
    assert_eq!(chat_rows(&st, pid, job_id).await[0].delivery_state.as_str(), REJECTED);
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_some());
    let (_, health) = rest(&st, Method::GET, "/api/health", None).await;
    let send = &health["data"]["breaker"]["send"];
    assert_eq!((send["open"].clone(), send["reason"].clone()), (json!(true), json!("publish_rejected:37")));
    assert!(send["tripped_at"].is_string());
    assert_eq!(health["data"]["breaker"]["page_write"]["open"], json!(false), "只熔断主 scope");
    let tripped = common::next_task_event(&mut task_rx, KIND_BREAKER_TRIPPED).await;
    assert_eq!((tripped.payload["scope"].clone(), tripped.payload["reason"].clone()), (json!("send"), json!("publish_rejected:37")));
    // 熔断打开后：下一次发送在预览就被拦下
    wind_back_throttle(&st, 120).await;
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendMessage, Some(json!({ "text": "再试一次" }))).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("BREAKER_OPEN")));
}

#[tokio::test]
async fn an_unmatched_puback_or_a_dropped_connection_is_unverified_never_rejected() {
    let script = MqttScript { on_publish: vec![PublishBehavior::AckWrongId, PublishBehavior::DropThenClose], ..MqttScript::default() };
    let f = setup(scripts(6, vec![history(vec![]), history(vec![]), history(vec![]), history(vec![])]), script).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);

    for text in ["第一条：请问团队规模？", "第二条：请问面试流程？"] {
        let body = run(&st, pid, job_id, WriteAction::SendMessage, json!({ "text": text })).await;
        assert_eq!(body["data"]["status"], json!("unverified"), "{body}");
        assert_eq!(body["data"]["attempt"]["error_code"], json!(null), "无法判定送达不是平台拒绝");
        wind_back_throttle(&st, 120).await;
    }
    let rows = attempts(&st, pid).await;
    assert_eq!(rows.len(), 2);
    for row in &rows {
        assert_eq!((row.status.as_str(), row.result.as_deref(), row.error_code.as_deref(), row.detail_json["verify"].as_str()), (NEEDS_REVIEW, Some(RESULT_UNVERIFIED), None, Some("publish_unknown")));
    }
    assert_eq!(f.mqtt.records().publishes.len(), 2);
    assert!(!breaker_open(&st, Scope::Send).await && !breaker_open(&st, Scope::PageWrite).await);
}

#[tokio::test]
async fn a_pingreq_before_the_puback_is_answered_and_a_missing_history_entry_is_unverified() {
    let script = MqttScript { on_publish: vec![PublishBehavior::PingreqThenAck], ..MqttScript::default() };
    // 历史里始终找不到这条外发消息：核验 3 次（预览 + 前置同步各 1 次，共 5 次）
    let f = setup(scripts(3, vec![history(vec![]); 5]), script).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);

    let body = run(&st, pid, job_id, WriteAction::SendMessage, json!({ "text": TEXT })).await;
    assert_eq!(body["data"]["status"], json!("unverified"), "{body}");
    let rows = attempts(&st, pid).await;
    assert_eq!((rows[0].status.as_str(), rows[0].detail_json.clone()), (NEEDS_REVIEW, json!({ "verify": "history_not_found", "attempts": 3 })));
    assert_eq!((f.mqtt.records().pingresps, f.boss.hits_for(HISTORY_PATH)), (1, 5));
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_some());
    assert!(!breaker_open(&st, Scope::Send).await);
}

#[tokio::test]
async fn a_truncated_friend_list_without_the_target_releases_instead_of_reporting_no_conversation() {
    let hit = friend_page(vec![friend("e-j1", BOSS_ID)], false);
    let unrelated = friend_page(vec![friend("e-other", "B-secret-other")], true);
    let mut pages = vec![hit];
    // 执行前同步保留本地会话；MQTT 通道自己再读五页。两次“未找到”都只是未知。
    pages.extend(vec![unrelated; 10]);
    let f = setup(vec![(FRIEND_LIST_PATH, pages), (HISTORY_PATH, vec![history(vec![])])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendMessage, Some(json!({ "text": TEXT }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = ticket_of(&body);
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
    let (status, body) = execute(&st, pid, job_id, WriteAction::SendMessage, json!({ "confirmation_id": id, "text": TEXT })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_GATEWAY, Some("PLATFORM_UNAVAILABLE")), "{body}");
    assert_eq!(body["details"], json!({ "reason": "friend_list_truncated", "pages": 5 }));
    let rows = attempts(&st, pid).await;
    assert_eq!(
        (rows[0].status.as_str(), rows[0].error_code.as_deref(), rows[0].detail_json.clone()),
        (RELEASED, Some("PLATFORM_UNAVAILABLE"), json!({ "reason": "friend_list_truncated" }))
    );
    assert!(conversation(&st, pid, job_id).await.is_some(), "前置同步保留已有的本地会话");
    assert!(chat_rows(&st, pid, job_id).await.is_empty(), "没有越过 T2，不创建外发行");
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none());
    assert!(f.mqtt.records().connections.is_empty() && f.mqtt.records().publishes.is_empty());
}

#[tokio::test]
async fn failures_before_the_attempt_point_release_without_touching_the_throttle() {
    // ① 预览时平台还有会话，执行时好友列表里已经找不到
    let f = setup(vec![(FRIEND_LIST_PATH, vec![friend_page(vec![friend("e-j1", BOSS_ID)], false)])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendMessage, Some(json!({ "text": TEXT }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = ticket_of(&body);
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
    let (status, body) = execute(&st, pid, job_id, WriteAction::SendMessage, json!({ "confirmation_id": id, "text": TEXT })).await;
    assert_eq!((status, body["code"].as_str(), body["details"].clone()), (StatusCode::CONFLICT, Some("CONVERSATION_NOT_FOUND"), json!({ "job_id": job_id, "hint": "send_greeting" })), "{body}");
    let rows = attempts(&st, pid).await;
    assert_eq!((rows[0].status.as_str(), rows[0].error_code.as_deref(), rows[0].attempt_point.as_deref(), rows[0].detail_json.clone()), (RELEASED, Some("CONVERSATION_NOT_FOUND"), None, json!({ "reason": "no_platform_conversation" })));
    assert!(chat_rows(&st, pid, job_id).await.is_empty(), "没有越过 T2");
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none(), "点前失败退还预占");
    assert!(f.mqtt.records().connections.is_empty());
    drop(f);

    // ② CONNACK 被拒：不发布，不熔断
    let f = setup(scripts(3, vec![history(vec![]), history(vec![]), echo(TEXT)]), MqttScript { connack_rc: vec![5], ..MqttScript::default() }).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendMessage, Some(json!({ "text": TEXT }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = ticket_of(&body);
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
    let (status, body) = execute(&st, pid, job_id, WriteAction::SendMessage, json!({ "confirmation_id": id, "text": TEXT })).await;
    assert_eq!((status, body["code"].as_str(), body["details"].clone()), (StatusCode::BAD_GATEWAY, Some("PLATFORM_UNAVAILABLE"), json!({ "reason": "mqtt_connect_failed" })), "{body}");
    let rows = attempts(&st, pid).await;
    assert_eq!((rows[0].status.as_str(), rows[0].error_code.as_deref(), rows[0].detail_json.clone()), (RELEASED, Some("PLATFORM_UNAVAILABLE"), json!({ "reason": "mqtt_connect_failed" })));
    let records = f.mqtt.records();
    assert!(!records.connections.is_empty() && records.connections.iter().all(|c| c.connack_rc == Some(5)));
    assert!(records.publishes.is_empty());
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none());
    assert!(!breaker_open(&st, Scope::Send).await);
    drop(f);

    // ③ 账号口令缺失（getUserInfo 不返回 token）：COOKIE_NOT_READY，连 wt2 都不取
    let f = setup(scripts(3, vec![history(vec![]), history(vec![]), echo(TEXT)]), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    for _ in 0..2 {
        f.boss.push(USER_INFO_PATH, json!({ "code": 0, "zpData": { "userId": ACCOUNT_ID, "token": "" } }));
    }
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendMessage, Some(json!({ "text": TEXT }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = ticket_of(&body);
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
    let (status, body) = execute(&st, pid, job_id, WriteAction::SendMessage, json!({ "confirmation_id": id, "text": TEXT })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("COOKIE_NOT_READY")), "{body}");
    let rows = attempts(&st, pid).await;
    assert_eq!((rows[0].status.as_str(), rows[0].error_code.as_deref(), rows[0].detail_json.clone()), (RELEASED, Some("COOKIE_NOT_READY"), json!({ "reason": "token_missing" })));
    assert_eq!(f.boss.hits_for(WT_PATH), 0);
    assert!(f.mqtt.records().connections.is_empty());
    drop(f);

    // ④ get/wt 被平台拒绝：口令退回方向桶里的 wt2，发送照常
    let f = setup(
        vec![(WT_PATH, vec![json!({ "code": 37 })]), (FRIEND_LIST_PATH, friend_pages(3, friend_page(vec![friend("e-j1", BOSS_ID)], false))), (HISTORY_PATH, vec![history(vec![]), history(vec![]), echo(TEXT)])],
        MqttScript::default(),
    )
    .await;
    let st = f.state();
    let body = run(&st, f.project_id, f.job_id, WriteAction::SendMessage, json!({ "text": TEXT })).await;
    assert_eq!(body["data"]["status"], json!("message_verified"), "{body}");
    assert_eq!((f.boss.hits_for(WT_PATH), f.mqtt.records().connections[0].password.as_deref()), (1, Some(WT2)));
}

#[tokio::test]
async fn the_same_text_within_five_minutes_is_already_sent_without_a_new_attempt() {
    let f = setup(scripts(4, vec![history(vec![]), history(vec![]), echo(TEXT), history(vec![])]), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    assert_eq!(run(&st, pid, job_id, WriteAction::SendMessage, json!({ "text": TEXT })).await["data"]["status"], json!("message_verified"));

    // 间隔已过，但 5 分钟内发过同文：不发票据，原外发行标为 already_sent
    wind_back_throttle(&st, 100).await;
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendMessage, Some(json!({ "text": TEXT }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["requires_confirmation"], json!(false));
    let outcome = &body["data"]["outcome"];
    assert_eq!((outcome["status"].as_str(), outcome["attempt"].as_str()), (Some("already_sent"), None), "{outcome}");
    assert!(outcome["warnings"].as_array().expect("warnings").iter().any(|w| w == &json!("5 分钟内已向该岗位发送过相同内容，未重复发送")));
    let chats = chat_rows(&st, pid, job_id).await;
    assert_eq!((chats.len(), chats[0].delivery_state.as_str(), chats[0].sent_at.is_some()), (1, ALREADY_SENT, true), "认领原外发行而不是再插一行");
    assert_eq!(attempts(&st, pid).await.len(), 1, "不开新的尝试");
    assert_eq!(f.mqtt.records().publishes.len(), 1);

    // 不同文本照常发票据
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendMessage, Some(json!({ "text": "换个问题再问一次" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    ticket_of(&body);
}

/// 平台历史里「此刻」的外发条目：真实平台上发送时刻与越过尝试点只差一次网络往返。
fn echo_now(text: &str) -> Value {
    history(vec![item(ACCOUNT_ID, HR_UID, json!({ "text": text, "time": OffsetDateTime::now_utc().unix_timestamp() }))])
}

/// REST 同步一次，返回同步后的消息行数。
async fn sync(st: &AppState, pid: i64, job_id: i64) -> usize {
    let (status, body) = rest(st, Method::POST, &format!("/api/jobs/{job_id}/conversation/sync?project_id={pid}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"]["messages"].as_array().expect("messages").len()
}

fn iso(ts: i64) -> String {
    iso_at(OffsetDateTime::from_unix_timestamp(ts).unwrap())
}

#[tokio::test]
async fn a_resolved_message_row_is_completed_by_the_sync_instead_of_duplicated() {
    // 核验的 3 次拉取里平台历史都还没有这条消息 → unverified，外发行只有哈希（内容与时间都空）
    let f = setup(scripts(12, vec![history(vec![]); 5]), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let body = run(&st, pid, job_id, WriteAction::SendMessage, json!({ "text": TEXT })).await;
    assert_eq!(body["data"]["status"], json!("unverified"), "{body}");
    let first = attempts(&st, pid).await.remove(0).id;
    let chats = chat_rows(&st, pid, job_id).await;
    assert_eq!((chats.len(), chats[0].delivery_state.as_str(), chats[0].content.as_str(), chats[0].sent_at.is_none()), (1, UNVERIFIED, "", true), "外发行只有哈希");

    // ① 用户在 App 里确认已送达：补录后的同步读到平台上的这条消息 → 认领同一行（补内容、采用平台时间）
    let echo = echo_now(TEXT);
    let first_time = echo["zpData"]["messages"][0]["time"].as_i64().unwrap();
    f.boss.push(HISTORY_PATH, echo);
    let (status, body) = rest(&st, Method::POST, &format!("/api/attempts/{first}/resolve?project_id={pid}"), Some(&json!({ "result": "verified" }))).await;
    assert_eq!((status, body["data"]["status"].as_str(), body["data"]["result"].as_str()), (StatusCode::OK, Some(COMPLETED), Some(RESULT_VERIFIED)), "{body}");
    let chats = chat_rows(&st, pid, job_id).await;
    assert_eq!((chats.len(), chats[0].delivery_state.as_str(), chats[0].content.as_str()), (1, MESSAGE_VERIFIED, mask_text(TEXT).as_str()), "认领而不是再插一条平台行");
    assert_eq!(chats[0].sent_at.as_deref(), Some(iso(first_time).as_str()), "采用平台时间");

    // ② 另一条消息同样没有核验到；用户还没补录时平台上出现了它 → 同步照常认领（尝试仍留在待核对列表里）
    let second_text = "请问这个岗位可以远程吗？";
    wind_back_throttle(&st, 120).await;
    let body = run(&st, pid, job_id, WriteAction::SendMessage, json!({ "text": second_text })).await;
    assert_eq!(body["data"]["status"], json!("unverified"), "{body}");
    let second = attempts(&st, pid).await.remove(0).id;
    let echo = echo_now(second_text);
    let second_time = echo["zpData"]["messages"][0]["time"].as_i64().unwrap();
    f.boss.push(HISTORY_PATH, echo.clone());
    assert_eq!(sync(&st, pid, job_id).await, 2, "两条消息各一行");
    let second_hash = sha256_hex(second_text.as_bytes());
    let row = chat_rows(&st, pid, job_id).await.into_iter().find(|row| row.text_sha256.as_deref() == Some(second_hash.as_str())).expect("第二条外发行");
    assert_eq!((row.delivery_state.as_str(), row.content.as_str(), row.sent_at.as_deref()), (MESSAGE_VERIFIED, mask_text(second_text).as_str(), Some(iso(second_time).as_str())));
    assert_eq!(attempts(&st, pid).await[0].status.as_str(), NEEDS_REVIEW, "同步认领不代替用户补录");

    // 同一条平台消息再次同步：按时间去重；补录「已送达」时已被认领的行保留平台时间，之后也不变
    f.boss.push(HISTORY_PATH, echo.clone());
    assert_eq!(sync(&st, pid, job_id).await, 2, "同一条平台消息不重复入库");
    let (status, body) = rest(&st, Method::POST, &format!("/api/attempts/{second}/resolve?project_id={pid}"), Some(&json!({ "result": "verified" }))).await;
    assert_eq!((status, body["data"]["status"].as_str()), (StatusCode::OK, Some(COMPLETED)), "{body}");
    f.boss.push(HISTORY_PATH, echo);
    assert_eq!(sync(&st, pid, job_id).await, 2);
    assert_eq!(
        chat_rows(&st, pid, job_id).await.iter().map(|row| (row.content.as_str(), row.delivery_state.as_str(), row.sent_at.as_deref().map(str::to_owned))).collect::<Vec<_>>(),
        [(mask_text(TEXT).as_str(), MESSAGE_VERIFIED, Some(iso(first_time))), (mask_text(second_text).as_str(), MESSAGE_VERIFIED, Some(iso(second_time)))]
    );
    assert_eq!(f.mqtt.records().publishes.len(), 2);
}
