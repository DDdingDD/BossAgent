//! 平台写预览与 UI 执行入口（REST）：未批准不产生任何平台 I/O、页面通道没有已登记的 Chrome 实例时在尝试点之前 `released`、
//! 各类拒绝不发票据、浏览器锁忙时页面预览不发可执行票据、重放参数必须与预览逐字一致、票据一次性
//! （PRD AC-10-1 / 11 / 12 / 17 / 18 / 22；ARCH §10.2、§11.6）。全程只打进程内 BOSS / MQTT mock，不碰任何 Chrome。

mod common;

use axum::http::{Method, StatusCode};
use bossagent_backend::browser_lock::{LockKind, Owner};
use bossagent_backend::messaging::{trip_breaker, WriteAction};
use bossagent_backend::storage::repos::attempts::RELEASED;
use bossagent_backend::util::{now_iso, sha256_hex};
use bossagent_backend::zhipin::breaker::Scope;
use bossagent_backend::zhipin::history::FRIEND_LIST_PATH;
use bossagent_backend::zhipin::mqtt::DEFAULT_GREETING_TEXT;
use bossagent_backend::zhipin::user::{USER_INFO_PATH, WT_PATH};
use bossagent_backend::tasks::events::{KIND_ATTEMPT_UPDATE, KIND_BREAKER_RESET, KIND_BREAKER_TRIPPED};
use common::boss_mock;
use common::mcp::rest;
use common::mqtt_mock::MqttScript;
use common::writes::{
    approve, attempts, audit, breaker_open, close_job, detail_of, execute, friend, friend_page, greeting_count_key, open_tickets, preview, setting, setup,
    ticket_of, wind_back_throttle, BOSS_ID, WT2,
};
use serde_json::json;

fn ok_code(status: StatusCode, code: &str) -> (StatusCode, Option<&str>) {
    (status, Some(code))
}

#[tokio::test]
async fn a_page_greeting_waits_for_approval_and_releases_before_the_attempt_point() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let mut task_rx = st.task_events.subscribe();

    // 预览：只读预检（仅 getUserInfo 核对账号）→ pending 票据；没有尝试行、不占额度、不占浏览器锁
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendGreeting, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    assert_eq!(data["origin"], json!("ui"));
    let id = ticket_of(&body);
    let view = &data["preview"];
    assert_eq!(view["action"], json!("send_greeting"));
    assert_eq!(view["channel"], json!("page"));
    assert_eq!(view["title"], json!("发送默认招呼：字节跳动 · Rust 开发工程师"));
    assert_eq!(view["target"], json!({ "job_id": job_id, "company": "字节跳动", "title": "Rust 开发工程师", "boss_job_id": "j1", "aligned": true }));
    assert_eq!(view["params"], json!({ "job_id": job_id, "channel": "page", "text": DEFAULT_GREETING_TEXT }));
    let impact = view["impact"].as_str().unwrap();
    assert!(impact.contains("真实发送到 BOSS") && impact.contains("页面操作通道") && impact.contains(DEFAULT_GREETING_TEXT), "{impact}");
    assert_eq!(view["warnings"], json!(["招呼内容为服务端固定话术，不可自定义"]));
    assert!(data["expires_at"].as_str().is_some_and(|s| s.contains('T')), "{}", data["expires_at"]);
    let tickets = open_tickets(&st, pid).await;
    assert_eq!(tickets.len(), 1);
    assert_eq!((tickets[0]["id"].as_str(), tickets[0]["status"].as_str(), tickets[0]["origin"].as_str()), (Some(id.as_str()), Some("pending"), Some("ui")));
    assert_eq!((f.boss.hits_for(USER_INFO_PATH), f.boss.hits_for(FRIEND_LIST_PATH), f.boss.hits_for(WT_PATH)), (1, 0, 0));
    assert!(f.mqtt.records().connections.is_empty(), "预览从不连接 MQTT");
    assert!(attempts(&st, pid).await.is_empty());
    assert!(setting(&st, "throttle.last_send_ts").await.is_none());
    assert!(st.browser_lock.holder().is_none(), "页面预览只探测浏览器锁，拿到即放");

    // 未批准直接执行：409，票据仍 pending，没有任何 I/O
    let (status, body) = execute(&st, pid, job_id, WriteAction::SendGreeting, json!({ "confirmation_id": id })).await;
    assert_eq!((status, body["code"].as_str()), ok_code(StatusCode::CONFLICT, "CONFIRMATION_NOT_APPROVED"));
    assert_eq!(open_tickets(&st, pid).await[0]["status"], json!("pending"));
    assert_eq!(f.boss.hits_for(USER_INFO_PATH), 1);
    assert!(attempts(&st, pid).await.is_empty());

    // 批准后执行：页面通道没有已登记的 Chrome 实例（本装配不登记）→ 附加之前 released，不扣额度、不熔断、没有任何 WebDriver 请求
    let (status, body) = approve(&st, &id).await;
    assert_eq!((status, body["data"]["status"].as_str()), ok_code(StatusCode::OK, "approved"));
    let (status, body) = execute(&st, pid, job_id, WriteAction::SendGreeting, json!({ "confirmation_id": id })).await;
    assert_eq!(
        (status, body["code"].as_str(), body["details"]["reason"].as_str()),
        (StatusCode::CONFLICT, Some("LOGIN_REQUIRED"), Some("no_browser_instance"))
    );
    // 任务总线：reserved → released
    let first = common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await;
    let second = common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await;
    assert_eq!((first.status.as_deref(), second.status.as_deref()), (Some("reserved"), Some("released")));
    assert_eq!((first.project_id, second.project_id, first.task_id), (Some(pid), Some(pid), None));
    assert_eq!(second.payload["id"], first.payload["id"]);
    assert_eq!(
        (second.payload["action"].clone(), second.payload["job_title"].clone(), second.payload["company"].clone(), second.payload["error_code"].clone()),
        (json!("send_greeting"), json!("Rust 开发工程师"), json!("字节跳动"), json!("LOGIN_REQUIRED"))
    );
    let rows = attempts(&st, pid).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.error_code.as_deref(), row.attempt_point.as_deref(), row.channel.as_str(), row.account_id.as_deref()),
        (RELEASED, None, Some("LOGIN_REQUIRED"), None, "page", Some("42"))
    );
    assert_eq!(row.detail_json, json!({ "reason": "no_browser_instance", "login_state": "missing" }));
    assert_eq!(row.text_hash.as_deref(), Some(sha256_hex(DEFAULT_GREETING_TEXT.as_bytes()).as_str()));
    assert_eq!(first.payload["id"], json!(row.id));
    assert!(setting(&st, "throttle.last_send_ts").await.is_none(), "尝试点之前不扣额度");
    assert!(!breaker_open(&st, Scope::Send).await && !breaker_open(&st, Scope::PageWrite).await, "点前失败不熔断");
    assert!(open_tickets(&st, pid).await.is_empty(), "票据已消费");
    // 审计：平台写一行（attempt id / 结果 / text_sha256，无正文）+ 票据消费一行
    let writes = audit(&st, "platform.write").await;
    assert_eq!(writes.len(), 1);
    assert_eq!((writes[0].result.as_str(), writes[0].target.as_deref(), writes[0].project_id), ("released", Some("attempt:1"), Some(pid)));
    assert_eq!(
        detail_of(&writes[0]),
        json!({
            "action": "send_greeting", "channel": "page", "job_id": job_id, "company": "字节跳动", "title": "Rust 开发工程师",
            "attempt_id": 1, "status": "released", "result": null, "attempt_point": null,
            "detail": { "reason": "no_browser_instance", "login_state": "missing" }, "text_sha256": sha256_hex(DEFAULT_GREETING_TEXT.as_bytes()),
        })
    );
    assert_eq!(audit(&st, "confirmation.consume").await.len(), 1);

    // 票据一次性：同一票据再次执行 → 410
    let (status, body) = execute(&st, pid, job_id, WriteAction::SendGreeting, json!({ "confirmation_id": id })).await;
    assert_eq!((status, body["code"].as_str()), ok_code(StatusCode::GONE, "CONFIRMATION_GONE"));
    assert_eq!(audit(&st, "platform.write").await.len(), 1);

    // 换微信（仅页面通道）：预览先做平台前置同步补建会话（好友列表在这里命中一次），随后同样在尝试点之前 released，且不占任何额度
    f.boss.push(FRIEND_LIST_PATH, friend_page(vec![friend("e-j1", BOSS_ID)], false));
    let (status, body) = preview(&st, pid, job_id, WriteAction::ExchangeWechat, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = ticket_of(&body);
    assert_eq!(body["data"]["preview"]["warnings"], json!(["「换微信」会向对方发起微信交换请求，需在浏览器中可见操作"]));
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
    let (status, body) = execute(&st, pid, job_id, WriteAction::ExchangeWechat, json!({ "confirmation_id": id })).await;
    assert_eq!((status, body["code"].as_str()), ok_code(StatusCode::CONFLICT, "LOGIN_REQUIRED"));
    let rows = attempts(&st, pid).await;
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].action.as_str(), rows[0].status.as_str(), rows[0].text_hash.as_deref()), ("exchange_wechat", RELEASED, None));
    assert!(setting(&st, "throttle.last_send_ts").await.is_none());
    assert!(f.mqtt.records().connections.is_empty());
}

#[tokio::test]
async fn refusals_issue_no_ticket_and_leave_no_side_effects() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id, j5) = (f.project_id, f.job_id, f.ids["j5"]);

    // L1：岗位已关闭 / 不属于当前方向
    close_job(&st, j5).await;
    let (status, body) = preview(&st, pid, j5, WriteAction::SendGreeting, None).await;
    assert_eq!((status, body["code"].as_str(), body["details"].clone()), (StatusCode::CONFLICT, Some("JOB_CLOSED"), json!({ "job_id": j5 })));
    let (status, body) = preview(&st, pid + 1, job_id, WriteAction::SendGreeting, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // 参数校验
    for (action, args, needle) in [
        (WriteAction::SendGreeting, json!({ "channel": "email" }), "channel 必须是 page 或 mqtt"),
        (WriteAction::SendGreeting, json!({ "text": "自定义" }), "不接受自定义文本"),
        (WriteAction::ExchangeWechat, json!({ "text": "自定义" }), "不接受自定义文本"),
        (WriteAction::SendMessage, json!({ "text": "加我微信 abc_12345" }), "微信号"),
        (WriteAction::SendMessage, json!({}), "需要消息文本"),
        (WriteAction::SendMessage, json!({ "text": 42 }), "text 必须是字符串"),
        (WriteAction::ExchangeWechat, json!({ "channel": "mqtt" }), "不支持 mqtt 通道"),
    ] {
        let (status, body) = preview(&st, pid, job_id, action, Some(args)).await;
        assert_eq!((status, body["code"].as_str()), ok_code(StatusCode::BAD_REQUEST, "VALIDATION"), "{body}");
        assert!(body["message"].as_str().unwrap().contains(needle), "{body}");
    }
    assert_eq!(f.boss.hits(), 0, "以上预检都不触网");

    // 节流只读预检：间隔（60 s 内已有发送）与每日上限；换通道不绕过
    wind_back_throttle(&st, 10).await;
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendGreeting, None).await;
    assert_eq!((status, body["code"].as_str()), ok_code(StatusCode::TOO_MANY_REQUESTS, "THROTTLED"));
    let retry_in_s = body["details"]["retry_in_s"].as_i64().unwrap();
    assert!((45..=60).contains(&retry_in_s), "{body}");
    wind_back_throttle(&st, 120).await;
    let today = greeting_count_key();
    boss_mock::set_setting(&st, &today, "10").await;
    for channel in [None, Some(json!({ "channel": "mqtt" }))] {
        let (status, body) = preview(&st, pid, job_id, WriteAction::SendGreeting, channel.clone()).await;
        assert_eq!((status, body["code"].as_str(), body["details"].clone()), (StatusCode::TOO_MANY_REQUESTS, Some("DAILY_LIMIT"), json!({ "count": 10, "limit": 10 })), "{body}");
    }
    boss_mock::set_setting(&st, &today, "0").await;
    assert_eq!(f.boss.hits(), 0, "节流预检不触网");

    // 预览通过但用户拒绝 → 票据 rejected，没有尝试行
    f.boss.push(FRIEND_LIST_PATH, friend_page(vec![friend("e-j1", BOSS_ID)], false));
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendMessage, Some(json!({ "text": "您好" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rejected = ticket_of(&body);
    let (status, body) = rest(&st, Method::POST, &format!("/api/confirmations/{rejected}/reject"), None).await;
    assert_eq!((status, body["data"]["status"].as_str()), ok_code(StatusCode::OK, "rejected"));
    assert!(open_tickets(&st, pid).await.is_empty());
    assert!(attempts(&st, pid).await.is_empty());

    // 熔断（send）：招呼 / 消息无论通道都 503，不发票据；换微信的主 scope 是 page_write，不受影响
    let mut task_rx = st.task_events.subscribe();
    assert!(trip_breaker(&st, Scope::Send, "test_trip").await.unwrap().newly_opened);
    let tripped = common::next_task_event(&mut task_rx, KIND_BREAKER_TRIPPED).await;
    assert_eq!((tripped.project_id, tripped.status), (None, None));
    assert_eq!((tripped.payload["scope"].clone(), tripped.payload["reason"].clone()), (json!("send"), json!("test_trip")));
    assert!(tripped.payload["tripped_at"].is_string());
    assert!(!trip_breaker(&st, Scope::Send, "test_trip").await.unwrap().newly_opened, "已打开的 scope 不重复告警");
    for (action, args) in [
        (WriteAction::SendGreeting, json!({ "channel": "mqtt" })),
        (WriteAction::SendGreeting, json!({ "channel": "page" })),
        (WriteAction::SendMessage, json!({ "text": "您好" })),
    ] {
        let (status, body) = preview(&st, pid, job_id, action, Some(args)).await;
        assert_eq!((status, body["code"].as_str(), body["details"]["scope"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("BREAKER_OPEN"), Some("send")), "{body}");
    }
    let (status, body) = preview(&st, pid, job_id, WriteAction::ExchangeWechat, None).await;
    assert_eq!(status, StatusCode::OK, "换微信只看 page_write：{body}");
    let (status, body) = rest(&st, Method::POST, &format!("/api/confirmations/{}/reject", ticket_of(&body)), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = rest(&st, Method::POST, "/api/settings/breaker/reset", Some(&json!({ "scope": "send" }))).await;
    assert_eq!((status, body["data"]["was_open"].clone()), (StatusCode::OK, json!(true)), "{body}");
    assert!(!breaker_open(&st, Scope::Send).await);
    assert_eq!(common::next_task_event(&mut task_rx, KIND_BREAKER_RESET).await.payload, json!({ "scope": "send", "was_open": true }));

    // 熔断（page_write）：页面招呼被拦，MQTT 招呼照常发票据
    assert!(trip_breaker(&st, Scope::PageWrite, "test_trip").await.unwrap().newly_opened);
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendGreeting, None).await;
    assert_eq!((status, body["details"]["scope"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("page_write")));
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    ticket_of(&body);
    assert_eq!(open_tickets(&st, pid).await.len(), 1);
    st.breaker.reset(&st.db, Scope::PageWrite, &now_iso()).await.unwrap();

    // 账号明确不一致 → 409 + 熔断主 scope，不发票据
    f.boss.push(USER_INFO_PATH, json!({ "code": 0, "zpData": { "userId": 7, "name": "别人", "token": "t" } }));
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    assert_eq!(
        (status, body["code"].as_str(), body["details"].clone()),
        (StatusCode::CONFLICT, Some("BOSS_ACCOUNT_MISMATCH"), json!({ "bound_account_id": 42, "login_account_id": 7 }))
    );
    assert!(breaker_open(&st, Scope::Send).await);
    assert_eq!(open_tickets(&st, pid).await.len(), 1, "不发票据");
    st.breaker.reset(&st.db, Scope::Send, &now_iso()).await.unwrap();

    // getUserInfo 请求失败（瞬时错误重试 4 次后仍 5xx）→ 502，不熔断、不发票据
    let before = f.boss.hits_for(USER_INFO_PATH);
    for _ in 0..4 {
        f.boss.push(USER_INFO_PATH, json!({ "__status": 500 }));
    }
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    assert_eq!((status, body["code"].as_str()), ok_code(StatusCode::BAD_GATEWAY, "PLATFORM_UNAVAILABLE"));
    assert_eq!(f.boss.hits_for(USER_INFO_PATH), before + 4);
    assert!(!breaker_open(&st, Scope::Send).await, "请求失败不熔断");
    assert_eq!(open_tickets(&st, pid).await.len(), 1);

    // 方向没有登录态 → 409 COOKIE_NOT_READY
    st.cookies.remove(pid);
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    assert_eq!((status, body["code"].as_str()), ok_code(StatusCode::CONFLICT, "COOKIE_NOT_READY"));
    assert_eq!(f.boss.hits_for(WT_PATH), 0, "预览不取 wt2");
    assert!(f.mqtt.records().connections.is_empty());
    assert!(attempts(&st, pid).await.is_empty());
    assert!(setting(&st, "throttle.last_send_ts").await.is_some(), "预检不改写节流键");
}

#[tokio::test]
async fn a_busy_browser_refuses_page_previews_and_execute_replays_the_exact_params() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let pid = f.project_id;

    // 采集占着浏览器锁：页面招呼预览 409 且不发票据；MQTT 招呼预览不看浏览器锁
    let collection = st.browser_lock.try_acquire(Owner::new(LockKind::Collection, pid, Some(99), None), &st.task_events).unwrap();
    let (status, body) = preview(&st, pid, f.job_id, WriteAction::SendGreeting, None).await;
    assert_eq!((status, body["code"].as_str(), body["details"]["holder"]["kind"].as_str()), (StatusCode::CONFLICT, Some("BROWSER_BUSY"), Some("collection")));
    assert!(open_tickets(&st, pid).await.is_empty(), "浏览器忙时不创建可执行票据");
    let (status, body) = preview(&st, pid, f.job_id, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = ticket_of(&body);
    assert!(st.browser_lock.try_acquire(Owner::new(LockKind::PageWrite, pid, None, None), &st.task_events).is_err(), "预览没有偷偷占住锁");
    drop(collection);
    assert!(st.browser_lock.holder().is_none());
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);

    // 重放参数必须与预览逐字一致：不符 → 409，票据不作废；缺票据 / 非法参数 → 400；别人的票据 → 410
    let before = f.boss.hits_for(USER_INFO_PATH);
    for (args, status, code, needle) in [
        (json!({ "confirmation_id": id, "channel": "page" }), StatusCode::CONFLICT, "CONFIRMATION_MISMATCH", "不匹配"),
        (json!({ "confirmation_id": id }), StatusCode::CONFLICT, "CONFIRMATION_MISMATCH", "不匹配"),
        (json!({ "channel": "mqtt" }), StatusCode::BAD_REQUEST, "VALIDATION", "缺少 confirmation_id"),
        (json!({ "confirmation_id": "not-a-uuid", "channel": "mqtt" }), StatusCode::BAD_REQUEST, "VALIDATION", "必须是 UUID"),
        (json!({ "confirmation_id": id, "channel": "sms" }), StatusCode::BAD_REQUEST, "VALIDATION", "channel 必须是"),
        (json!({ "confirmation_id": uuid::Uuid::new_v4(), "channel": "mqtt" }), StatusCode::GONE, "CONFIRMATION_GONE", "不存在"),
    ] {
        let (got, body) = execute(&st, pid, f.job_id, WriteAction::SendGreeting, args).await;
        assert_eq!((got, body["code"].as_str()), (status, Some(code)), "{body}");
        assert!(body["message"].as_str().unwrap().contains(needle), "{body}");
    }
    let tickets = open_tickets(&st, pid).await;
    assert_eq!((tickets.len(), tickets[0]["status"].as_str()), (1, Some("approved")), "参数不符不作废票据");
    assert!(attempts(&st, pid).await.is_empty(), "票据消费之前没有任何写入");
    assert!(f.mqtt.records().connections.is_empty());
    assert_eq!(f.boss.hits_for(USER_INFO_PATH), before, "指纹校验在账号核对之前");

    // 消息缺省走 MQTT：票据参数带全文
    f.boss.push(FRIEND_LIST_PATH, friend_page(vec![friend("e-j1", BOSS_ID)], false));
    let text = "您好，请问团队目前有几位 Rust 工程师？";
    let (status, body) = preview(&st, pid, f.job_id, WriteAction::SendMessage, Some(json!({ "text": text }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let view = &body["data"]["preview"];
    assert_eq!((view["channel"].as_str(), view["params"]["text"].as_str(), view["title"].as_str()), (Some("mqtt"), Some(text), Some("发送消息：字节跳动 · Rust 开发工程师")));
    assert_eq!(view["warnings"], json!(["消息一经发送无法撤回"]));
    assert!(view["impact"].as_str().unwrap().contains("MQTT通道"));
    // 响应与票据里没有任何登录态或平台标识
    let serialized = body.to_string();
    for secret in [WT2, BOSS_ID, "token-42"] {
        assert!(!serialized.contains(secret), "响应泄露 {secret}");
    }
    assert_eq!(open_tickets(&st, pid).await.len(), 2);
}

#[tokio::test]
async fn a_message_without_a_platform_conversation_asks_for_a_greeting_first() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let pid = f.project_id;

    // 平台好友列表里没有、本地也没有会话 → 409 并提示先发招呼；不发票据、不核对账号
    let (status, body) = preview(&st, pid, f.job_id, WriteAction::SendMessage, Some(json!({ "text": "您好" }))).await;
    assert_eq!((status, body["code"].as_str()), ok_code(StatusCode::CONFLICT, "CONVERSATION_NOT_FOUND"));
    assert_eq!(body["details"], json!({ "job_id": f.job_id, "hint": "send_greeting" }));
    assert!(body["message"].as_str().unwrap().contains("先发送默认招呼"), "{body}");
    assert!(open_tickets(&st, pid).await.is_empty());
    assert_eq!((f.boss.hits_for(USER_INFO_PATH), f.boss.hits_for(FRIEND_LIST_PATH)), (0, 1));

    // 岗位缺少平台 encrypt_job_id：无法按平台定位会话
    let j5 = f.ids["j5"];
    st.db
        .with_conn(move |c| {
            c.execute("UPDATE jobs SET encrypt_job_id = '' WHERE id = ?1", rusqlite::params![j5])?;
            Ok(())
        })
        .await
        .unwrap();
    let (status, body) = preview(&st, pid, j5, WriteAction::SendMessage, Some(json!({ "text": "您好" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["message"].as_str().unwrap().contains("encrypt_job_id"), "{body}");
}

