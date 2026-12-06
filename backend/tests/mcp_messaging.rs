//! 平台写与会话读取工具（MCP；PRD AC-10-1 / 5 / 19 / 25；ARCH §8.5、§9.4、§10.2、§11.6）：
//! `get_conversation` / `list_conversations` 缺省只读本地、`refresh` 才经平台同步落库；`send_greeting` / `send_message` /
//! `exchange_wechat` 两阶段确认——首次调用只做只读预检并签发 `pending` 票据（零平台 I/O），pending 重放 409，用户批准后同参
//! 重放才执行；通道与消息全文进入指纹；目标已达成直接返回结果不出票；外部只读 token 不可写。
//! 只打进程内 BOSS / MQTT mock，不碰任何 Chrome。

mod common;

use axum::http::StatusCode;
use bossagent_backend::mcp::{McpScope, ScopeKind};
use bossagent_backend::storage::repos::attempts::{COMPLETED, RELEASED, RESULT_VERIFIED};
use bossagent_backend::storage::repos::conversations::{ALREADY_SENT, MESSAGE_VERIFIED, OUTGOING, SOURCE_AGENT_DRAFT};
use bossagent_backend::zhipin::history::{FRIEND_LIST_PATH, HISTORY_PATH};
use bossagent_backend::zhipin::mqtt::DEFAULT_GREETING_TEXT;
use bossagent_backend::zhipin::protocol::CHAT_TOPIC;
use bossagent_backend::zhipin::user::{USER_INFO_PATH, WT_PATH};
use common::mcp::{call, connect, next_event, replay_args, pi_token};
use common::mqtt_mock::MqttScript;
use common::writes::{
    approve, attempts, audit, chat_rows, close_job, detail_of, friend, friend_page, friend_pages, history, item, open_tickets, setting, setup, wind_back_throttle,
    ACCOUNT_ID, BOSS_ID, HR_UID, T0, WT2,
};
use rmcp::model::CallToolRequestParams;
use serde_json::{json, Value};

fn hit_page() -> Value {
    friend_page(vec![friend("e-j1", BOSS_ID)], false)
}

/// 消息链路的 wapi 剧本：`n` 次好友列表都命中 `e-j1`，历史前两次为空、第三次出现刚发出的消息。
fn message_scripts(n: usize, text: &str) -> Vec<(&'static str, Vec<Value>)> {
    let echo = history(vec![item(ACCOUNT_ID, HR_UID, json!({ "text": text, "time": T0 }))]);
    vec![(FRIEND_LIST_PATH, friend_pages(n, hit_page())), (HISTORY_PATH, vec![history(vec![]), history(vec![]), echo])]
}

#[tokio::test]
async fn an_mqtt_greeting_previews_approves_replays_and_reads_back() {
    // 好友列表：执行前的检查里还没有，发布后的核验里出现
    let f = setup(vec![(FRIEND_LIST_PATH, vec![friend_page(vec![], false), hit_page()])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id, j5) = (f.project_id, f.job_id, f.ids["j5"]);
    let mut agent_rx = st.bus.subscribe();
    let client = connect(f.server.port, &pi_token(&st, pid)).await.expect("pi client");
    let ext = {
        st.agent_tokens.insert("ext-secret", McpScope { project_id: None, kind: ScopeKind::External });
        connect(f.server.port, "ext-secret").await.expect("external client")
    };

    // 读：本地没有会话 → null，且不触网
    let (is_error, env, text) = call(&client, "get_conversation", json!({ "job_id": job_id })).await;
    assert_eq!((is_error, env.clone()), (Some(false), json!({ "ok": true, "data": null })));
    assert_eq!(env, text, "text 与 structuredContent 是同一 JSON");
    assert_eq!(f.boss.hits(), 0);

    // 预览：只读预检（账号核对）→ pending 票据 + confirmation.created；不连 MQTT、不建尝试行、不占额度
    let (is_error, env, text) = call(&client, "send_greeting", json!({ "job_id": job_id, "channel": "mqtt" })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env, text);
    assert_eq!((env["ok"].clone(), env["requiresConfirmation"].clone(), env["code"].clone(), env["origin"].clone()), (json!(false), json!(true), json!("CONFIRMATION_REQUIRED"), json!("agent")));
    let id = env["confirmationId"].as_str().expect("confirmationId").to_owned();
    uuid::Uuid::parse_str(&id).expect("confirmation id 是 uuid");
    assert!(env["expiresInSeconds"].as_i64().is_some_and(|s| s > 0));
    let view = &env["preview"];
    assert_eq!(
        (view["action"].clone(), view["channel"].clone(), view["title"].clone(), view["target"]["job_id"].clone()),
        (json!("send_greeting"), json!("mqtt"), json!("发送默认招呼：字节跳动 · Rust 开发工程师"), json!(job_id))
    );
    assert_eq!(view["params"], json!({ "job_id": job_id, "channel": "mqtt", "text": DEFAULT_GREETING_TEXT }));
    assert_eq!(view["warnings"], json!(["招呼内容为服务端固定话术，不可自定义"]));
    assert!(env["nextStep"].as_str().is_some_and(|s| s.contains("不得自行批准")));
    let created = next_event(&mut agent_rx, "confirmation.created");
    assert_eq!((created.project_id, created.payload["id"].clone(), created.payload["origin"].clone(), created.payload["preview"]["channel"].clone()), (Some(pid), json!(id), json!("agent"), json!("mqtt")));
    assert_eq!((f.boss.hits_for(USER_INFO_PATH), f.boss.hits_for(FRIEND_LIST_PATH), f.boss.hits_for(WT_PATH)), (1, 0, 0));
    assert!(f.mqtt.records().connections.is_empty(), "预览从不连接 MQTT");
    assert!(attempts(&st, pid).await.is_empty());
    assert!(setting(&st, "throttle.last_send_ts").await.is_none());
    for secret in [WT2, BOSS_ID, "token-42", "wt2-from-wt"] {
        assert!(!env.to_string().contains(secret), "预览信封泄露 {secret}");
    }

    // pending 重放：Agent 拿到 confirmationId 也不能写
    let (is_error, env, _) = call(&client, "send_greeting", json!({ "job_id": job_id, "channel": "mqtt", "confirmation_id": id })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_NOT_APPROVED")));
    assert!(f.mqtt.records().connections.is_empty());

    // 外部只读 token：可按显式方向读，不可写（零 I/O）
    let (is_error, env, _) = call(&ext, "get_conversation", json!({ "project_id": pid, "job_id": job_id })).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), json!(null)));
    let (is_error, env, _) = call(&ext, "list_conversations", json!({ "project_id": pid, "job_ids": [job_id] })).await;
    assert_eq!((is_error, env["data"]["items"][0]["job_id"].clone(), env["data"]["items"][0]["conversation"].clone()), (Some(false), json!(job_id), json!(null)));
    let before = f.boss.hits();
    for (name, args) in [("send_greeting", json!({ "project_id": pid, "job_id": job_id })), ("send_message", json!({ "job_id": job_id, "text": "您好" }))] {
        let (is_error, env, _) = call(&ext, name, args).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!("FORBIDDEN")), "{name}");
    }
    assert_eq!(f.boss.hits(), before);
    let open = open_tickets(&st, pid).await;
    assert_eq!((open.len(), open[0]["origin"].as_str()), (1, Some("agent")));

    // UI 批准 → 通道不符的重放 409 MISMATCH（票据不作废、零平台 I/O）→ 同参重放才执行
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
    let (is_error, env, _) = call(&client, "send_greeting", json!({ "job_id": job_id, "channel": "page", "confirmation_id": id })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_MISMATCH")));
    assert_eq!(open_tickets(&st, pid).await[0]["status"], json!("approved"));
    assert!(f.mqtt.records().connections.is_empty(), "指纹校验在平台 I/O 之前");

    let (is_error, env, text) = call(&client, "send_greeting", replay_args(&view["params"], &id)).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!(env, text);
    let data = &env["data"];
    assert_eq!(data["status"], json!("greeting_verified"));
    assert_eq!(data["warnings"], json!([]));
    let attempt = &data["attempt"];
    assert_eq!(
        (attempt["status"].clone(), attempt["result"].clone(), attempt["attempt_point"].clone(), attempt["channel"].clone(), attempt["job_id"].clone(), attempt["project_id"].clone()),
        (json!("completed"), json!("verified"), json!("greeting_publish"), json!("mqtt"), json!(job_id), json!(pid))
    );
    let conversation = &data["conversation"];
    assert_eq!((conversation["job_id"].clone(), conversation["messages"].clone(), conversation["wechat_exchange_state"].clone()), (json!(job_id), json!([]), json!("none")));
    assert!(conversation["greeting_sent_at"].is_string());
    assert_eq!(next_event(&mut agent_rx, "confirmation.resolved").payload["status"], json!("approved"));
    let consumed = next_event(&mut agent_rx, "confirmation.resolved");
    assert_eq!((consumed.payload["id"].clone(), consumed.payload["status"].clone()), (json!(id), json!("consumed")));

    // 库内与 MQTT：一条固定话术的 QoS1 PUBLISH；尝试行 completed；审计含票据三态与平台写（无正文）
    let records = f.mqtt.records();
    assert_eq!(records.publishes.len(), 1);
    assert_eq!((records.publishes[0].topic.as_str(), records.publishes[0].qos, records.publishes[0].text.as_deref()), (CHAT_TOPIC, 1, Some(DEFAULT_GREETING_TEXT)));
    let rows = attempts(&st, pid).await;
    assert_eq!((rows.len(), rows[0].status.as_str(), rows[0].result.as_deref(), rows[0].channel.as_str(), rows[0].confirmation_id.as_str()), (1, COMPLETED, Some(RESULT_VERIFIED), "mqtt", id.as_str()));
    for action in ["confirmation.issue", "confirmation.approve", "confirmation.consume", "platform.write"] {
        assert_eq!(audit(&st, action).await.len(), 1, "审计 {action}");
    }
    assert!(!audit(&st, "platform.write").await[0].detail_json.as_deref().unwrap().contains(DEFAULT_GREETING_TEXT), "审计不含正文");
    for secret in [WT2, BOSS_ID, "token-42", "wt2-from-wt"] {
        assert!(!env.to_string().contains(secret), "结果信封泄露 {secret}");
    }

    // 票据一次性：再次重放 410；非法 id 410
    let (is_error, env, _) = call(&client, "send_greeting", replay_args(&view["params"], &id)).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));
    let (is_error, env, _) = call(&client, "send_greeting", json!({ "job_id": job_id, "channel": "mqtt", "confirmation_id": "abc" })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));

    // 读回：本地会话已落库（greeting_sent_at），仍不触网
    let before = f.boss.hits();
    let (is_error, env, _) = call(&client, "get_conversation", json!({ "job_id": job_id })).await;
    assert_eq!(is_error, Some(false));
    let data = &env["data"];
    assert_eq!(
        (data["job_id"].clone(), data["hr_name"].clone(), data["messages"].clone(), data["wechat_exchange_state"].clone(), data["greeting_sent_at"].is_string()),
        (json!(job_id), json!("王女士"), json!([]), json!("none"), true)
    );
    assert!(!env.to_string().contains(BOSS_ID), "boss_remote_id 不进视图");
    assert_eq!(f.boss.hits(), before);

    // 间隔节流：紧接着再预览 → 429；间隔已过 → 已建立会话，直接返回 already_greeted（不出票、不触网）
    let (is_error, env, _) = call(&client, "send_greeting", json!({ "job_id": job_id, "channel": "mqtt" })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("THROTTLED")));
    assert!(env["details"]["retry_in_s"].is_i64());
    wind_back_throttle(&st, 120).await;
    let (is_error, env, _) = call(&client, "send_greeting", json!({ "job_id": job_id, "channel": "mqtt" })).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!((env["data"]["status"].clone(), env["data"]["attempt"].clone(), env["data"]["warnings"].clone()), (json!("already_greeted"), json!(null), json!([])));
    assert!(open_tickets(&st, pid).await.is_empty());
    assert_eq!(attempts(&st, pid).await.len(), 1);
    assert_eq!(f.boss.hits(), before, "已招呼判定只看本地");
    assert_eq!(f.mqtt.records().publishes.len(), 1);

    // 列表：显式岗位按给定顺序（重复去重）；缺省看最近 3 个已缓存岗位（最新发现在前）
    let (is_error, env, _) = call(&client, "list_conversations", json!({ "job_ids": [job_id, j5, job_id] })).await;
    assert_eq!(is_error, Some(false));
    let items = env["data"]["items"].as_array().expect("items");
    assert_eq!(items.iter().map(|i| i["job_id"].as_i64().unwrap()).collect::<Vec<_>>(), [job_id, j5]);
    assert!(items[0]["conversation"]["greeting_sent_at"].is_string());
    assert_eq!(items[1]["conversation"], json!(null));
    let (is_error, env, _) = call(&client, "list_conversations", json!({})).await;
    assert_eq!(is_error, Some(false));
    let items = env["data"]["items"].as_array().expect("items");
    assert_eq!(items.iter().map(|i| i["job_id"].as_i64().unwrap()).collect::<Vec<_>>(), [f.ids["j6"], j5, f.ids["j4"]]);
    assert!(items.iter().all(|i| i["conversation"].is_null()));
    assert_eq!(f.boss.hits(), before, "缺省只读本地");

    // refresh：经平台拉取（好友列表 + 历史）并落库，审计 conversation.sync（via = mcp）
    f.boss.push(FRIEND_LIST_PATH, hit_page());
    let (is_error, env, _) = call(&client, "get_conversation", json!({ "job_id": job_id, "refresh": true })).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert!(env["data"]["greeting_sent_at"].is_string());
    let syncs = audit(&st, "conversation.sync").await;
    assert_eq!((syncs.len(), syncs[0].project_id, syncs[0].target.clone(), detail_of(&syncs[0])), (1, Some(pid), Some(job_id.to_string()), json!({ "found": true, "via": "mcp" })));
    let (is_error, env, _) = call(&client, "list_conversations", json!({ "job_ids": [job_id, j5], "refresh": true })).await;
    let items = env["data"]["items"].as_array().expect("items");
    assert_eq!((is_error, items.len(), items.iter().filter(|i| !i["conversation"].is_null()).count()), (Some(false), 2, 1));
    // 审计最新在前：`syncs[0]` 是刚才的列表刷新，`syncs[1]` 是单岗位刷新
    let syncs = audit(&st, "conversation.sync").await;
    assert_eq!((syncs.len(), syncs[0].target.clone(), detail_of(&syncs[0])), (2, None, json!({ "jobs": 2, "found": 1, "via": "mcp" })));
    // 方向没有登录态 → COOKIE_NOT_READY；只读路径不受影响
    st.cookies.remove(pid);
    let (is_error, env, _) = call(&client, "get_conversation", json!({ "job_id": job_id, "refresh": true })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("COOKIE_NOT_READY")));
    let (is_error, env, _) = call(&client, "get_conversation", json!({ "job_id": job_id })).await;
    assert_eq!((is_error, env["data"]["greeting_sent_at"].is_string()), (Some(false), true));
}

#[tokio::test]
async fn a_message_binds_its_text_into_the_ticket_and_replays_exactly() {
    const TEXT: &str = "您好，请问这个岗位的团队目前有几位 Rust 工程师？";
    // 好友列表：无会话岗位的前置同步 1 次 + 消息链路 3 次；历史：预览 / 执行前置为空，核验时出现刚发出的消息
    let f = setup(message_scripts(4, TEXT), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id, j5, j6) = (f.project_id, f.job_id, f.ids["j5"], f.ids["j6"]);
    let client = connect(f.server.port, &pi_token(&st, pid)).await.expect("pi client");

    // 参数校验在预检之前完成：非法输入不出票、不触网（`send_greeting` 没有 text 参数：schema 之外的键被 rmcp 忽略，招呼话术不可自定义）
    for (name, args, message) in [
        ("send_greeting", json!({ "job_id": 0 }), "job_id 必须是正整数"),
        ("send_greeting", json!({ "job_id": job_id, "channel": "email" }), "channel 必须是 page 或 mqtt"),
        ("send_message", json!({ "job_id": job_id, "text": "   " }), "send_message 需要消息文本 text"),
        ("send_message", json!({ "job_id": job_id, "text": "加我微信 abc_12345" }), "消息不能包含微信号样式"),
    ] {
        let (is_error, env, _) = call(&client, name, args).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")), "{name}");
        assert!(env["message"].as_str().is_some_and(|m| m.contains(message)), "{env}");
    }
    // 缺 text：rmcp 参数校验失败（is_error 文本结果，没有 structuredContent）
    let missing = client
        .call_tool(CallToolRequestParams::new("send_message".to_owned()).with_arguments(json!({ "job_id": job_id }).as_object().unwrap().clone()))
        .await
        .expect("call_tool");
    assert_eq!(missing.is_error, Some(true));
    assert!(missing.structured_content.is_none());
    assert_eq!(f.boss.hits(), 0);
    assert!(open_tickets(&st, pid).await.is_empty());

    // 岗位不存在 → 404；已关闭 → 409 JOB_CLOSED；平台上没有会话 → 409 CONVERSATION_NOT_FOUND（提示先发招呼）
    let (is_error, env, _) = call(&client, "send_greeting", json!({ "job_id": 999 })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")));
    close_job(&st, j5).await;
    let (is_error, env, _) = call(&client, "exchange_wechat", json!({ "job_id": j5 })).await;
    assert_eq!((is_error, env["code"].clone(), env["details"].clone()), (Some(true), json!("JOB_CLOSED"), json!({ "job_id": j5 })));
    let (is_error, env, _) = call(&client, "send_message", json!({ "job_id": j6, "text": "您好" })).await;
    assert_eq!((is_error, env["code"].clone(), env["details"].clone()), (Some(true), json!("CONVERSATION_NOT_FOUND"), json!({ "job_id": j6, "hint": "send_greeting" })));
    assert_eq!(f.boss.hits_for(USER_INFO_PATH), 0, "这些失败都发生在账号核对之前");
    assert!(open_tickets(&st, pid).await.is_empty());

    // 预览：票据参数带全文与通道；不改文本批准后，改过的重放 409 MISMATCH（零平台 I/O）
    let (is_error, env, _) = call(&client, "send_message", json!({ "job_id": job_id, "text": TEXT })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_REQUIRED")));
    let id = env["confirmationId"].as_str().expect("confirmationId").to_owned();
    let view = &env["preview"];
    assert_eq!((view["action"].clone(), view["channel"].clone()), (json!("send_message"), json!("mqtt")));
    assert_eq!(view["params"], json!({ "job_id": job_id, "channel": "mqtt", "text": TEXT }));
    assert_eq!(view["warnings"], json!(["消息一经发送无法撤回"]));
    assert!(view["impact"].as_str().is_some_and(|s| s.contains(TEXT)));
    assert!(f.mqtt.records().connections.is_empty());
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
    let mut edited = replay_args(&view["params"], &id);
    edited["text"] = json!("改过的文本");
    let (is_error, env, _) = call(&client, "send_message", edited).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_MISMATCH")));
    assert_eq!(open_tickets(&st, pid).await[0]["status"], json!("approved"));
    assert!(f.mqtt.records().connections.is_empty());

    // 同参重放 → MQTT 发布 → 历史核验；外发行来源为 Agent 草稿
    let (is_error, env, _) = call(&client, "send_message", replay_args(&view["params"], &id)).await;
    assert_eq!(is_error, Some(false), "{env}");
    let data = &env["data"];
    assert_eq!(data["status"], json!("message_verified"));
    assert_eq!((data["attempt"]["status"].clone(), data["attempt"]["attempt_point"].clone(), data["attempt"]["channel"].clone()), (json!("completed"), json!("message_publish"), json!("mqtt")));
    let messages = data["conversation"]["messages"].as_array().expect("messages");
    assert_eq!(
        (messages.len(), messages[0]["direction"].clone(), messages[0]["source"].clone(), messages[0]["delivery_state"].clone()),
        (1, json!(OUTGOING), json!(SOURCE_AGENT_DRAFT), json!(MESSAGE_VERIFIED))
    );
    let records = f.mqtt.records();
    assert_eq!((records.publishes.len(), records.publishes[0].text.as_deref()), (1, Some(TEXT)));
    let chats = chat_rows(&st, pid, job_id).await;
    assert_eq!((chats.len(), chats[0].source.as_str(), chats[0].delivery_state.as_str(), chats[0].confirmation_id.as_deref()), (1, SOURCE_AGENT_DRAFT, MESSAGE_VERIFIED, Some(id.as_str())));
    assert_eq!(audit(&st, "platform.write").await.len(), 1);

    // 间隔已过后同文再发 → already_sent（不出票、不再发布）
    wind_back_throttle(&st, 120).await;
    let (is_error, env, _) = call(&client, "send_message", json!({ "job_id": job_id, "text": TEXT })).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!((env["data"]["status"].clone(), env["data"]["attempt"].clone()), (json!("already_sent"), json!(null)));
    assert!(env["data"]["warnings"].as_array().expect("warnings").iter().any(|w| w.as_str().is_some_and(|w| w.contains("未重复发送"))));
    assert_eq!(chat_rows(&st, pid, job_id).await[0].delivery_state.as_str(), ALREADY_SENT);
    assert_eq!(f.mqtt.records().publishes.len(), 1);
    assert!(open_tickets(&st, pid).await.is_empty());
    assert_eq!(attempts(&st, pid).await.len(), 1);

    // 换微信只有页面通道：预览参数含 channel = page；按预览参数原样重放（多出的 channel 被 schema 忽略）→ 本装配没有已登记的 Chrome 实例 → 409，尝试点前 released
    let (is_error, env, _) = call(&client, "exchange_wechat", json!({ "job_id": job_id })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_REQUIRED")));
    let view = &env["preview"];
    assert_eq!((view["action"].clone(), view["channel"].clone(), view["params"].clone()), (json!("exchange_wechat"), json!("page"), json!({ "job_id": job_id, "channel": "page" })));
    assert_eq!(view["warnings"], json!(["「换微信」会向对方发起微信交换请求，需在浏览器中可见操作"]));
    let id = env["confirmationId"].as_str().expect("confirmationId").to_owned();
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
    let (is_error, env, _) = call(&client, "exchange_wechat", replay_args(&view["params"], &id)).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("LOGIN_REQUIRED")));
    let rows = attempts(&st, pid).await;
    let exchange = rows.iter().find(|r| r.action == "exchange_wechat").expect("exchange attempt");
    assert_eq!((exchange.status.as_str(), exchange.channel.as_str(), exchange.error_code.as_deref(), exchange.attempt_point.as_deref()), (RELEASED, "page", Some("LOGIN_REQUIRED"), None));
    assert!(open_tickets(&st, pid).await.is_empty());
    assert_eq!(f.mqtt.records().publishes.len(), 1, "换微信不碰 MQTT");

    // 读取参数：job_ids 空 / 超过 5 个 / 非正整数 → 400；岗位不属于当前方向 → 404；limit 0 → 400、超限 → 截到上限
    let ids = f.ids.clone();
    for bad in [json!([]), json!([ids["j1"], ids["j2"], ids["j3"], ids["j4"], ids["j5"], ids["j6"]]), json!([0]), json!([-1])] {
        let (is_error, env, _) = call(&client, "list_conversations", json!({ "job_ids": bad })).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")), "{bad}");
    }
    let (is_error, env, _) = call(&client, "list_conversations", json!({ "job_ids": [999] })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")));
    let (is_error, env, _) = call(&client, "get_conversation", json!({ "job_id": 999 })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")));
    let (is_error, env, _) = call(&client, "get_conversation", json!({ "job_id": job_id, "limit": 0 })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")));
    let (is_error, env, _) = call(&client, "get_conversation", json!({ "job_id": job_id, "limit": 999 })).await;
    assert_eq!(is_error, Some(false));
    assert_eq!(env["data"]["messages"].as_array().expect("messages").len(), 1);
}
