//! 招呼的 MQTT 通道：岗位还不是好友时以岗位卡片上的 HR 标识定位收件人，发布固定话术后以好友列表核验；
//! 已是好友 → 点前 `already_greeted`；核验失败一律 `unverified` 且不熔断；招呼与消息共用间隔、只有招呼受每日上限约束
//! （PRD AC-10-4 / 5 / 13 / 19；ARCH §8.4、§10.7、§11.6）。只连进程内 mock broker。

mod common;

use axum::http::StatusCode;
use bossagent_backend::bus::KIND_CONVERSATION_UPDATE;
use bossagent_backend::messaging::execute::WARNING_UNVERIFIED;
use bossagent_backend::messaging::WriteAction;
use bossagent_backend::storage::repos::attempts::{COMPLETED, NEEDS_REVIEW, RELEASED, RESULT_ALREADY_GREETED, RESULT_UNVERIFIED, RESULT_VERIFIED};
use bossagent_backend::tasks::events::KIND_ATTEMPT_UPDATE;
use bossagent_backend::util::sha256_hex;
use bossagent_backend::zhipin::breaker::Scope;
use bossagent_backend::zhipin::history::FRIEND_LIST_PATH;
use bossagent_backend::zhipin::mqtt::DEFAULT_GREETING_TEXT;
use bossagent_backend::zhipin::protocol::CHAT_TOPIC;
use bossagent_backend::zhipin::throttle::KEY_LAST_SEND_TS;
use bossagent_backend::zhipin::user::{USER_INFO_PATH, WT_PATH};
use common::boss_mock;
use common::mcp::next_event;
use common::mqtt_mock::MqttScript;
use common::writes::{
    approve, attempts, audit, breaker_open, chat_rows, conversation, detail_of, execute, friend, friend_page, greeting_count_key, open_tickets, preview, run, set_hr,
    setting, setup, ticket_of, wind_back_throttle, BOSS_ID,
};
use serde_json::{json, Value};

fn hit_page() -> Value {
    friend_page(vec![friend("e-j1", BOSS_ID)], false)
}

#[tokio::test]
async fn an_mqtt_greeting_publishes_the_fixed_text_and_verifies_through_the_friend_list() {
    // 好友列表：执行前的检查里还没有，发布后的核验里出现
    let f = setup(vec![(FRIEND_LIST_PATH, vec![friend_page(vec![], false), hit_page()])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let mut task_rx = st.task_events.subscribe();
    let mut agent_rx = st.bus.subscribe();

    let body = run(&st, pid, job_id, WriteAction::SendGreeting, json!({ "channel": "mqtt" })).await;
    let data = &body["data"];
    assert_eq!(data["status"], json!("greeting_verified"), "{body}");
    let attempt = &data["attempt"];
    assert_eq!(
        (attempt["status"].as_str(), attempt["result"].as_str(), attempt["attempt_point"].as_str(), attempt["channel"].as_str(), attempt["error_code"].as_str()),
        (Some("completed"), Some("verified"), Some("greeting_publish"), Some("mqtt"), None)
    );
    assert_eq!(data["warnings"], json!([]));
    let view = &data["conversation"];
    assert!(view["greeting_sent_at"].is_string());
    assert_eq!((view["last_direction"].clone(), view["messages"].clone(), view["wechat_exchange_state"].clone()), (json!(null), json!([]), json!("none")));

    // 事件：reserved → attempted → completed，然后会话更新
    let statuses = [
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
    ];
    assert_eq!(statuses.iter().map(|e| e.status.as_deref()).collect::<Vec<_>>(), [Some("reserved"), Some("attempted"), Some("completed")]);
    assert_eq!(statuses[1].payload["attempt_point"], json!("greeting_publish"));
    let update = next_event(&mut agent_rx, KIND_CONVERSATION_UPDATE);
    assert_eq!((update.payload["job_id"].clone(), update.payload["delivery_state"].clone(), update.payload["wechat_exchange_state"].clone()), (json!(job_id), json!(null), json!("none")));

    // 库内：尝试行与会话行
    let rows = attempts(&st, pid).await;
    assert_eq!((rows[0].status.as_str(), rows[0].result.as_deref(), rows[0].detail_json.clone()), (COMPLETED, Some(RESULT_VERIFIED), json!({ "verify": "friend_list" })));
    assert_eq!((rows[0].text_hash.as_deref(), rows[0].reservation_json["quota"].clone()), (Some(sha256_hex(DEFAULT_GREETING_TEXT.as_bytes()).as_str()), json!("greeting")));
    let stored = conversation(&st, pid, job_id).await.expect("conversation");
    assert_eq!(
        (stored.boss_remote_id.as_deref(), stored.hr_name.as_deref(), stored.hr_title.as_deref(), stored.last_direction.as_deref(), stored.greeting_sent_at.is_some()),
        (Some(BOSS_ID), Some("王女士"), Some("HR"), None, true)
    );
    assert!(chat_rows(&st, pid, job_id).await.is_empty(), "招呼不产生聊天行");
    // 节流：间隔 + 当日计数
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_some());
    assert_eq!(setting(&st, &greeting_count_key()).await.as_deref(), Some("1"));

    // MQTT：一条固定话术的 QoS1 PUBLISH；口令取 get/wt
    let records = f.mqtt.records();
    assert_eq!(records.publishes.len(), 1);
    assert_eq!((records.publishes[0].topic.as_str(), records.publishes[0].qos, records.publishes[0].text.as_deref()), (CHAT_TOPIC, 1, Some(DEFAULT_GREETING_TEXT)));
    assert_eq!((records.connections.len(), records.connections[0].password.as_deref(), records.connections[0].disconnected), (1, Some("wt2-from-wt"), true));
    // 请求计数（按当前实现记录）：预览 getUserInfo；执行 getUserInfo + wt2 + 好友列表（点前检查）+ 好友列表（核验第 1 次即命中）
    assert_eq!((f.boss.hits_for(FRIEND_LIST_PATH), f.boss.hits_for(USER_INFO_PATH), f.boss.hits_for(WT_PATH)), (2, 2, 1));
    // 审计：无正文
    let writes = audit(&st, "platform.write").await;
    assert_eq!(detail_of(&writes[0])["detail"], json!({ "verify": "friend_list" }));
    assert!(!writes[0].detail_json.as_deref().unwrap().contains(DEFAULT_GREETING_TEXT));

    // 间隔节流：紧接着对另一岗位发招呼 → 429
    assert_eq!(preview(&st, pid, f.ids["j5"], WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await.0, StatusCode::TOO_MANY_REQUESTS);
    // 间隔已过：同一岗位已是好友 → already_greeted，不发票据
    wind_back_throttle(&st, 120).await;
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["requires_confirmation"], json!(false));
    assert_eq!(body["data"]["outcome"]["status"], json!("already_greeted"));
    assert_eq!(attempts(&st, pid).await.len(), 1);
}

#[tokio::test]
async fn an_existing_friend_is_already_greeted_before_the_attempt_point() {
    let f = setup(vec![(FRIEND_LIST_PATH, vec![hit_page()])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);

    let body = run(&st, pid, job_id, WriteAction::SendGreeting, json!({ "channel": "mqtt" })).await;
    let data = &body["data"];
    assert_eq!(data["status"], json!("already_greeted"), "{body}");
    let attempt = &data["attempt"];
    assert_eq!((attempt["status"].as_str(), attempt["result"].as_str(), attempt["error_code"].as_str(), attempt["attempt_point"].as_str()), (Some("released"), Some("already_greeted"), None, None));
    assert!(data["warnings"].as_array().expect("warnings").iter().any(|w| w == &json!("该岗位已建立会话（招呼已发送过），未重复发送")));
    let rows = attempts(&st, pid).await;
    assert_eq!((rows[0].status.as_str(), rows[0].result.as_deref(), rows[0].detail_json.clone()), (RELEASED, Some(RESULT_ALREADY_GREETED), json!({ "reason": "already_in_friend_list" })));
    // 会话以平台好友为准落库并标记已招呼；没有平台写入，所以不扣额度
    let stored = conversation(&st, pid, job_id).await.expect("conversation");
    assert_eq!((stored.boss_remote_id.as_deref(), stored.hr_name.as_deref(), stored.greeting_sent_at.is_some()), (Some(BOSS_ID), Some("王女士"), true));
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none());
    assert!(f.mqtt.records().connections.is_empty(), "没有连接 MQTT");
    assert_eq!((f.boss.hits_for(FRIEND_LIST_PATH), f.boss.hits_for(WT_PATH)), (1, 1));
}

#[tokio::test]
async fn a_job_without_an_hr_platform_id_cannot_be_greeted_over_mqtt() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    set_hr(&st, job_id, None, None).await;

    let (status, body) = preview(&st, pid, job_id, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    let id = ticket_of(&body);
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
    let (status, body) = execute(&st, pid, job_id, WriteAction::SendGreeting, json!({ "confirmation_id": id, "channel": "mqtt" })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_GATEWAY, Some("PLATFORM_UNAVAILABLE")), "{body}");
    assert!(body["message"].as_str().unwrap().contains("请改用页面通道"), "{body}");
    let rows = attempts(&st, pid).await;
    assert_eq!((rows[0].status.as_str(), rows[0].error_code.as_deref(), rows[0].detail_json.clone()), (RELEASED, Some("PLATFORM_UNAVAILABLE"), json!({ "reason": "mqtt_target_missing" })));
    assert!(conversation(&st, pid, job_id).await.is_none());
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none());
    assert!(f.mqtt.records().connections.is_empty());
    assert_eq!(f.boss.hits_for(FRIEND_LIST_PATH), 1, "仍然先看了好友列表");
}

#[tokio::test]
async fn a_truncated_friend_list_is_unknown_but_a_friend_found_in_it_still_counts() {
    // 五页读完仍有更多，且目标不在已读部分：未知，不得当成“从未招呼”而 PUBLISH。
    let unrelated = friend_page(vec![friend("e-other", "B-secret-other")], true);
    let f = setup(vec![(FRIEND_LIST_PATH, vec![unrelated; 5])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = ticket_of(&body);
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
    let (status, body) = execute(&st, pid, job_id, WriteAction::SendGreeting, json!({ "confirmation_id": id, "channel": "mqtt" })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_GATEWAY, Some("PLATFORM_UNAVAILABLE")), "{body}");
    assert_eq!(body["details"], json!({ "reason": "friend_list_truncated", "pages": 5 }));
    let rows = attempts(&st, pid).await;
    assert_eq!(
        (rows[0].status.as_str(), rows[0].error_code.as_deref(), rows[0].detail_json.clone()),
        (RELEASED, Some("PLATFORM_UNAVAILABLE"), json!({ "reason": "friend_list_truncated" }))
    );
    assert!(f.mqtt.records().connections.is_empty() && f.mqtt.records().publishes.is_empty(), "截断未命中：零 MQTT 写入");
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none());
    assert!(setting(&st, &greeting_count_key()).await.is_none());
    drop(f);

    // 发布前确认不是好友；发布后的核验列表虽仍被截断，但目标已在已读部分，可以确定招呼成功。
    let mut pages = vec![friend_page(vec![], false)];
    pages.extend(vec![friend_page(vec![friend("e-other", "B-secret-other")], true); 4]);
    pages.push(friend_page(vec![friend("e-j1", BOSS_ID)], true));
    let f = setup(vec![(FRIEND_LIST_PATH, pages)], MqttScript::default()).await;
    let st = f.state();
    let body = run(&st, f.project_id, f.job_id, WriteAction::SendGreeting, json!({ "channel": "mqtt" })).await;
    assert_eq!(body["data"]["status"], json!("greeting_verified"), "{body}");
    assert_eq!(f.mqtt.records().publishes.len(), 1);
}

#[tokio::test]
async fn friend_list_verification_failures_are_unverified_and_never_trip_the_breaker() {
    // ① 核验时好友列表被平台拒绝
    let f = setup(vec![(FRIEND_LIST_PATH, vec![friend_page(vec![], false), json!({ "code": 37 })])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let body = run(&st, pid, job_id, WriteAction::SendGreeting, json!({ "channel": "mqtt" })).await;
    assert_eq!(body["data"]["status"], json!("unverified"), "{body}");
    assert!(body["data"]["warnings"].as_array().expect("warnings").contains(&json!(WARNING_UNVERIFIED)));
    let rows = attempts(&st, pid).await;
    assert_eq!(
        (rows[0].status.as_str(), rows[0].result.as_deref(), rows[0].error_code.as_deref(), rows[0].detail_json["verify"].as_str(), rows[0].detail_json["error"].is_string()),
        (NEEDS_REVIEW, Some(RESULT_UNVERIFIED), None, Some("friend_list_failed"), true)
    );
    // 已越过尝试点：额度保留，会话不标记为已招呼，不熔断
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_some());
    assert_eq!(setting(&st, &greeting_count_key()).await.as_deref(), Some("1"));
    assert!(conversation(&st, pid, job_id).await.is_none());
    assert!(!breaker_open(&st, Scope::Send).await);
    assert_eq!(f.mqtt.records().publishes.len(), 1);
    drop(f);

    // ② 核验 3 次好友列表里都没有出现该岗位
    let f = setup(vec![(FRIEND_LIST_PATH, vec![friend_page(vec![], false)])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let body = run(&st, pid, job_id, WriteAction::SendGreeting, json!({ "channel": "mqtt" })).await;
    assert_eq!(body["data"]["status"], json!("unverified"), "{body}");
    let rows = attempts(&st, pid).await;
    assert_eq!((rows[0].detail_json.clone(), f.boss.hits_for(FRIEND_LIST_PATH)), (json!({ "verify": "friend_list_not_found", "attempts": 3 }), 4));
    assert!(!breaker_open(&st, Scope::Send).await);
}

#[tokio::test]
async fn greetings_share_the_daily_limit_while_messages_and_exchange_only_use_the_interval() {
    let f = setup(vec![(FRIEND_LIST_PATH, vec![friend_page(vec![], false), hit_page()])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id, j5) = (f.project_id, f.job_id, f.ids["j5"]);
    set_hr(&st, j5, Some("B-secret-boss-9"), Some(2002)).await;
    let text = "您好，请问这个岗位的团队目前有几位 Rust 工程师？";

    // 发出一次招呼：间隔与当日计数都被占用
    assert_eq!(run(&st, pid, job_id, WriteAction::SendGreeting, json!({ "channel": "mqtt" })).await["data"]["status"], json!("greeting_verified"));
    for (job, action, args) in [(j5, WriteAction::SendGreeting, json!({ "channel": "mqtt" })), (job_id, WriteAction::SendMessage, json!({ "text": text }))] {
        let (status, body) = preview(&st, pid, job, action, Some(args)).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("THROTTLED")), "招呼与消息共用间隔：{body}");
    }
    // 间隔已过但当日招呼已满：只有招呼被拦
    wind_back_throttle(&st, 120).await;
    let today = greeting_count_key();
    boss_mock::set_setting(&st, &today, "10").await;
    let (status, body) = preview(&st, pid, j5, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    assert_eq!((status, body["code"].as_str(), body["details"].clone()), (StatusCode::TOO_MANY_REQUESTS, Some("DAILY_LIMIT"), json!({ "count": 10, "limit": 10 })));
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendMessage, Some(json!({ "text": text }))).await;
    assert_eq!(status, StatusCode::OK, "消息不受每日上限约束：{body}");
    // 换微信不占任何额度：预览通过（平台上已有会话），执行因没有已登记的 Chrome 实例在尝试点之前 released，节流键原样
    let (status, body) = preview(&st, pid, job_id, WriteAction::ExchangeWechat, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = ticket_of(&body);
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
    let (last_send, count) = (setting(&st, KEY_LAST_SEND_TS).await, setting(&st, &today).await);
    let (status, body) = execute(&st, pid, job_id, WriteAction::ExchangeWechat, json!({ "confirmation_id": id })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("LOGIN_REQUIRED")));
    assert_eq!((setting(&st, KEY_LAST_SEND_TS).await, setting(&st, &today).await), (last_send, count));
    assert_eq!(open_tickets(&st, pid).await.len(), 1, "消息票据仍在等待批准");
    assert_eq!(f.mqtt.records().publishes.len(), 1, "换微信与预览都不碰 MQTT");
}
