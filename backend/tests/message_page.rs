//! 消息的页面通道（ARCH §7.12、§9.7、§11.6；PRD F-10-03 / AC-10-9 / 10 / 13 / 20 / 24）：打开聊天页 → 身份探针 → 在会话列表里
//! 按 `boss_job_id` / `encrypt_job_id` 定位目标会话并点开 → 等输入框 → T2（`message_send_click`）→ 页面内逐字输入并点击「发送」
//! → 好友列表定位收件人 + 平台历史精确核验；浏览器被采集任务占用 → 409 `BROWSER_BUSY` + 点前 `released`（不附加）；
//! 会话列表项只按文本兜底命中 / 对话头部不是目标岗位 / 输入框缺失 → 点前 `released`；
//! 写脚本没发出 / 核验失败 → `unverified`（待核对，不重试、不熔断）；点击后落在验证页 → `rejected` 并熔断两个 scope。
//! WebDriver 只连进程内 mock（不附加任何真实 Chrome），平台只连 BOSS / MQTT mock。

mod common;

use axum::http::StatusCode;
use bossagent_backend::browser::message::CHAT_URL;
use bossagent_backend::browser::scripts;
use bossagent_backend::browser_lock::{LockKind, Owner};
use bossagent_backend::messaging::execute::WARNING_UNVERIFIED;
use bossagent_backend::messaging::WriteAction;
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::attempts::{
    AttemptRow, COMPLETED, NEEDS_REVIEW, RELEASED, RESULT_REJECTED, RESULT_UNVERIFIED, RESULT_VERIFIED,
};
use bossagent_backend::storage::repos::conversations::{MESSAGE_VERIFIED, OUTGOING, REJECTED, UNVERIFIED};
use bossagent_backend::tasks::events::KIND_ATTEMPT_UPDATE;
use bossagent_backend::util::sha256_hex;
use bossagent_backend::zhipin::breaker::Scope;
use bossagent_backend::zhipin::history::{FRIEND_LIST_PATH, HISTORY_PATH};
use bossagent_backend::zhipin::mask::mask_text;
use bossagent_backend::zhipin::throttle::KEY_LAST_SEND_TS;
use bossagent_backend::zhipin::user::WT_PATH;
use common::mqtt_mock::MqttScript;
use common::webdriver_mock::Reply;
use common::writes::{
    approve, attempts, audit, breaker_open, chat_rows, detail_of, execute, friend, friend_page, friend_pages, history, item, preview, run, setting, setup_page,
    ticket_of, wind_back_throttle, ACCOUNT_ID, BOSS_ID, HR_UID, T0, WT2,
};
use serde_json::{Value, json};

const TEXT: &str = "您好，请问这个岗位的团队目前有几位 Rust 工程师？";
const VERIFY_URL: &str = "https://www.zhipin.com/passport/zp/verify?seed=1";
/// `open_chat_page` 给命中的会话列表项打上的标记（Actions 只点这个元素，不在整页按文本找）。
const TARGET_ITEM: &str = "[data-bossagent-target=\"1\"]";

/// `open_chat_page` 的参数（岗位标识 + 等待上限 + 是否给命中项打标记）。
fn item_args(mark: bool) -> Vec<Value> {
    vec![json!("j1"), json!("e-j1"), json!("Rust 开发工程师"), json!("字节跳动"), json!(8_000u64), json!(mark)]
}

/// `open_chat_page` 的完整返回值；缺省按 `boss_job_id` 命中。
fn item_state(fields: Value) -> Value {
    let mut value = json!({
        "aligned": true, "how": "bossJobId", "listSelector": ".user-list li", "itemCount": 12,
        "itemText": "某公司 · Rust 开发 · 您好，我对这个职位很感兴趣", "itemSelector": null,
        "selectedTitle": "李女士", "selectedJobTitle": "Rust 开发工程师", "inputCandidates": {}, "candidates": {}, "timeout": false,
    });
    for (key, field) in fields.as_object().expect("object fields") {
        value[key] = field.clone();
    }
    value
}

fn echo(text: &str) -> Value {
    history(vec![item(ACCOUNT_ID, HR_UID, json!({ "text": text, "time": T0 }))])
}

/// 好友列表连续 `friend_hits` 次命中 `e-j1`；历史按 `history_hits` 依次返回。
fn scripts(friend_hits: usize, history_hits: Vec<Value>) -> Vec<(&'static str, Vec<Value>)> {
    let page = friend_page(vec![friend("e-j1", BOSS_ID)], false);
    vec![(FRIEND_LIST_PATH, friend_pages(friend_hits, page)), (HISTORY_PATH, history_hits)]
}

/// preview → approve → execute 一条页面消息（`channel = page`），返回 execute 响应。
async fn send(st: &AppState, pid: i64, job_id: i64) -> Value {
    run(st, pid, job_id, WriteAction::SendMessage, json!({ "text": TEXT, "channel": "page" })).await
}

/// 方向里唯一的那条尝试行。
async fn the_attempt(st: &AppState, pid: i64) -> AttemptRow {
    let mut rows = attempts(st, pid).await;
    assert_eq!(rows.len(), 1, "恰好一条尝试行");
    rows.remove(0)
}

async fn no_breaker(st: &AppState) -> bool {
    !breaker_open(st, Scope::Send).await && !breaker_open(st, Scope::PageWrite).await
}

#[tokio::test]
async fn a_page_message_types_into_the_chat_input_and_is_verified_through_history() {
    // 好友列表：预览 / 执行前置同步 / 点击后核验各一次；历史前两次为空，点击之后出现这条外发消息
    let f = setup_page(scripts(3, vec![history(vec![]), history(vec![]), echo(TEXT)]), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let mut task_rx = st.task_events.subscribe();

    let body = send(&st, pid, job_id).await;
    let data = &body["data"];
    assert_eq!(data["status"], json!("message_verified"), "{body}");
    let attempt = &data["attempt"];
    assert_eq!(
        (attempt["status"].as_str(), attempt["result"].as_str(), attempt["attempt_point"].as_str(), attempt["channel"].as_str(), attempt["error_code"].as_str()),
        (Some("completed"), Some("verified"), Some("message_send_click"), Some("page"), None)
    );
    assert_eq!(data["warnings"], json!([]));
    let messages = data["conversation"]["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 1);
    assert_eq!(
        (messages[0]["direction"].as_str(), messages[0]["source"].as_str(), messages[0]["delivery_state"].as_str(), messages[0]["content"].as_str()),
        (Some("outgoing"), Some("user"), Some("message_verified"), Some(mask_text(TEXT).as_str()))
    );

    // 事件：reserved → attempted（尝试点 message_send_click）→ completed
    let statuses = [
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
    ];
    assert_eq!(statuses.iter().map(|e| e.status.as_deref()).collect::<Vec<_>>(), [Some("reserved"), Some("attempted"), Some("completed")]);
    assert_eq!(statuses[1].payload["attempt_point"], json!("message_send_click"));

    // 库内：尝试行带点击诊断（页面写脚本没有回退与弹窗）与正文哈希；外发行已核验（内容脱敏）
    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.attempt_point.as_deref(), row.detail_json.clone()),
        (COMPLETED, Some(RESULT_VERIFIED), Some("message_send_click"), json!({ "verify": "history", "attempt": 1, "fallback_click": false, "dialog": "none" }))
    );
    assert_eq!(row.text_hash.as_deref(), Some(sha256_hex(TEXT.as_bytes()).as_str()));
    let chats = chat_rows(&st, pid, job_id).await;
    assert_eq!((chats.len(), chats[0].direction.as_str(), chats[0].delivery_state.as_str(), chats[0].content.as_str()), (1, OUTGOING, MESSAGE_VERIFIED, mask_text(TEXT).as_str()));
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_some(), "消息只占间隔");

    // WebDriver：一次会话、打开聊天页；定位（打标记）→ Actions 点击会话列表项 → 等输入框 → 复核对话头部 → 写脚本 → 看页面状态
    let records = f.driver().records();
    assert_eq!((records.new_sessions.len(), records.deletes), (1, 1));
    assert_eq!(records.navigations, vec![CHAT_URL.to_owned()]);
    assert_eq!(records.actions, 1, "只有会话列表项用 Actions 点击；输入与发送由页面内写脚本完成");
    assert_eq!(
        f.driver().script_names(),
        ["detect_page_state", "read_page_identity", "open_chat_page", "click_center", "wait_for_chat_input", "open_chat_page", "type_and_send_chat", "detect_page_state"]
    );
    assert_eq!(records.scripts[2].1, item_args(true));
    assert_eq!(records.scripts[3].1, vec![json!({ "selector": TARGET_ITEM })]);
    assert_eq!(records.scripts[4].1, vec![json!(8_000u64)]);
    assert_eq!(records.scripts[5].1, item_args(false));
    // 写脚本只执行一次：正文作为脚本参数经回环 HTTP 传入（不进 chromedriver 命令行与日志），发送按钮取自 wait_for_chat_input
    assert_eq!(records.scripts[6].1, vec![json!(TEXT), json!(".btn-send"), json!(15_000u64)]);
    assert_eq!(f.driver().script_names().iter().filter(|name| scripts::is_write_script(name)).count(), 1);
    assert!(st.browser_lock.holder().is_none(), "结束后浏览器锁已释放");
    // 平台：预览 + 前置同步 + 核验各请求一次好友列表；MQTT 从未连接、不取 wt2
    assert_eq!((f.boss.hits_for(FRIEND_LIST_PATH), f.boss.hits_for(HISTORY_PATH), f.boss.hits_for(WT_PATH)), (3, 3, 0));
    assert!(f.mqtt.records().connections.is_empty());

    // 审计：attempt id / 通道 / 尝试点 / text_sha256 / 核验详情，不含正文与登录态
    let writes = audit(&st, "platform.write").await;
    assert_eq!(writes.len(), 1);
    assert_eq!((writes[0].result.as_str(), writes[0].target.as_deref()), ("completed", Some(format!("attempt:{}", row.id).as_str())));
    let detail = detail_of(&writes[0]);
    assert_eq!(
        (detail["channel"].as_str(), detail["attempt_point"].as_str(), detail["text_sha256"].clone(), detail["detail"].clone()),
        (Some("page"), Some("message_send_click"), json!(sha256_hex(TEXT.as_bytes())), json!({ "verify": "history", "attempt": 1, "fallback_click": false, "dialog": "none" }))
    );
    for secret in [TEXT, WT2, BOSS_ID, "wt2-from-wt", "token-42"] {
        assert!(!writes[0].detail_json.as_deref().unwrap().contains(secret), "审计不应包含 {secret}");
    }
    for secret in [WT2, BOSS_ID, "wt2-from-wt", "token-42"] {
        assert!(!body.to_string().contains(secret), "响应泄露 {secret}");
    }
}

#[tokio::test]
async fn page_failures_before_the_attempt_point_release_without_typing_or_tripping() {
    // 会话列表项只按「职位 + 公司」文本兜底命中 / 根本没找到：不点任何东西（AC-10-10）
    for (item, reason, message) in [
        (item_state(json!({ "how": "text" })), "chat_item_not_located_by_id", "无法确认收件人"),
        (item_state(json!({ "aligned": false, "how": "", "timeout": true, "itemText": "" })), "chat_item_not_found", "没有找到该岗位的会话"),
    ] {
        let f = setup_page(scripts(2, vec![history(vec![]), history(vec![])]), MqttScript::default()).await;
        let st = f.state();
        f.driver().override_reply("open_chat_page", Reply::Value(item));
        let (status, body) = execute_after_preview(&st, f.project_id, f.job_id).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_GATEWAY, Some("PLATFORM_UNAVAILABLE")), "{body}");
        assert!(body["message"].as_str().unwrap().contains(message), "{body}");
        let row = the_attempt(&st, f.project_id).await;
        assert_eq!(
            (row.status.as_str(), row.result.as_deref(), row.attempt_point.as_deref(), row.error_code.as_deref(), row.detail_json["reason"].as_str()),
            (RELEASED, None, None, Some("PLATFORM_UNAVAILABLE"), Some(reason))
        );
        let records = f.driver().records();
        assert_eq!(records.actions, 0);
        assert!(!f.driver().script_names().contains(&"type_and_send_chat".to_owned()), "没有输入任何内容");
        assert!(chat_rows(&st, f.project_id, f.job_id).await.is_empty(), "没有越过 T2");
        assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none(), "尝试点之前不扣额度");
        assert!(no_breaker(&st).await);
    }

    // 点开之后对话头部不是目标岗位：卡片点过了，但不输入
    let f = setup_page(scripts(2, vec![history(vec![]), history(vec![])]), MqttScript::default()).await;
    let st = f.state();
    f.driver().override_reply("open_chat_page#2", Reply::Value(item_state(json!({ "selectedJobTitle": "Java 开发工程师" }))));
    let (status, body) = execute_after_preview(&st, f.project_id, f.job_id).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_GATEWAY, Some("PLATFORM_UNAVAILABLE")), "{body}");
    let row = the_attempt(&st, f.project_id).await;
    assert_eq!((row.status.as_str(), row.detail_json["reason"].as_str()), (RELEASED, Some("chat_header_misaligned")));
    let records = f.driver().records();
    assert_eq!(records.actions, 1);
    assert!(!f.driver().script_names().contains(&"type_and_send_chat".to_owned()));
    assert!(no_breaker(&st).await);

    // 切换之后没有等到输入框或发送按钮
    let f = setup_page(scripts(2, vec![history(vec![]), history(vec![])]), MqttScript::default()).await;
    let st = f.state();
    f.driver().override_reply("wait_for_chat_input", Reply::Value(json!({ "timeout": true, "inputFound": false, "sendFound": false, "inputSelector": null, "sendSelector": null, "candidates": {} })));
    let (status, body) = execute_after_preview(&st, f.project_id, f.job_id).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_GATEWAY, Some("PLATFORM_UNAVAILABLE")), "{body}");
    assert_eq!(the_attempt(&st, f.project_id).await.detail_json, json!({ "reason": "chat_input_missing" }));
    assert_eq!(f.driver().records().actions, 1);
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none());
    assert!(no_breaker(&st).await);

    // 浏览器被采集任务占用（AC-10-11）：预览通过后执行 → 409 BROWSER_BUSY，票据已消费、尝试行 released，不附加、不输入
    let f = setup_page(scripts(2, vec![history(vec![]), history(vec![])]), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendMessage, Some(json!({ "text": TEXT, "channel": "page" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = ticket_of(&body);
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
    let collection = st.browser_lock.try_acquire(Owner::new(LockKind::Collection, pid, Some(99), None), &st.task_events).unwrap();
    let args = json!({ "confirmation_id": id, "text": TEXT, "channel": "page" });
    let (status, body) = execute(&st, pid, job_id, WriteAction::SendMessage, args.clone()).await;
    assert_eq!((status, body["code"].as_str(), body["details"]["holder"]["kind"].as_str()), (StatusCode::CONFLICT, Some("BROWSER_BUSY"), Some("collection")), "{body}");
    let row = the_attempt(&st, pid).await;
    assert_eq!((row.status.as_str(), row.error_code.as_deref(), row.attempt_point.as_deref(), row.detail_json.clone()), (RELEASED, Some("BROWSER_BUSY"), None, json!({ "reason": "browser_busy" })));
    assert_eq!(execute(&st, pid, job_id, WriteAction::SendMessage, args).await.0, StatusCode::GONE, "票据已消费，不得重放");
    assert!(f.driver().records().scripts.is_empty(), "没有附加、没有碰页面");
    assert!(chat_rows(&st, pid, job_id).await.is_empty(), "没有越过 T2");
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none(), "点前失败退还预占");
    assert!(no_breaker(&st).await);
    drop(collection);
    assert!(st.browser_lock.holder().is_none());
}

/// 预览（页面通道）→ 批准 → 执行，返回 execute 响应（供断言非 200 的情形）。
async fn execute_after_preview(st: &AppState, pid: i64, job_id: i64) -> (StatusCode, Value) {
    let (status, body) = preview(st, pid, job_id, WriteAction::SendMessage, Some(json!({ "text": TEXT, "channel": "page" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = ticket_of(&body);
    assert_eq!(approve(st, &id).await.0, StatusCode::OK);
    execute(st, pid, job_id, WriteAction::SendMessage, json!({ "confirmation_id": id, "text": TEXT, "channel": "page" })).await
}

#[tokio::test]
async fn a_write_script_that_did_not_send_is_unverified_and_keeps_the_reservation() {
    let f = setup_page(scripts(3, vec![history(vec![]), history(vec![])]), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    f.driver().override_reply("type_and_send_chat", Reply::Value(json!({ "sent": false, "reason": "send_not_found" })));
    let body = send(&st, pid, job_id).await;
    let data = &body["data"];
    assert_eq!(data["status"], json!("unverified"), "{body}");
    assert_eq!((data["attempt"]["status"].as_str(), data["attempt"]["error_code"].as_str()), (Some("needs_manual_review"), None));
    assert!(data["warnings"].as_array().expect("warnings").contains(&json!(WARNING_UNVERIFIED)), "{data}");
    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.attempt_point.as_deref(), row.detail_json.clone()),
        (NEEDS_REVIEW, Some(RESULT_UNVERIFIED), Some("message_send_click"), json!({ "click": "not_performed", "reason": "send_not_found" }))
    );
    // 已越过尝试点：预占保留、外发行停在 unverified、不熔断，也不再用平台核验
    let chats = chat_rows(&st, pid, job_id).await;
    assert_eq!((chats.len(), chats[0].delivery_state.as_str(), chats[0].sent_at.is_none()), (1, UNVERIFIED, true));
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_some());
    assert!(no_breaker(&st).await);
    assert_eq!((f.boss.hits_for(FRIEND_LIST_PATH), f.boss.hits_for(HISTORY_PATH)), (2, 2));
    assert_eq!(f.driver().records().deletes, 1, "会话仍然关闭");
}

#[tokio::test]
async fn a_recipient_that_cannot_be_confirmed_after_the_click_is_unverified() {
    // ① 点击之后好友列表被平台拒绝
    let f = setup_page(scripts(2, vec![history(vec![]), history(vec![])]), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    f.boss.push(FRIEND_LIST_PATH, json!({ "code": 37 }));
    let body = send(&st, pid, job_id).await;
    assert_eq!(body["data"]["status"], json!("unverified"), "{body}");
    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.detail_json["verify"].as_str(), row.detail_json["fallback_click"].clone(), row.detail_json["dialog"].clone()),
        (NEEDS_REVIEW, Some("friend_list_failed"), json!(false), json!("none"))
    );
    assert!(row.detail_json["error"].is_string());
    assert_eq!(chat_rows(&st, pid, job_id).await[0].delivery_state.as_str(), UNVERIFIED);
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_some());
    assert!(no_breaker(&st).await);
    assert_eq!(f.boss.hits_for(HISTORY_PATH), 2, "收件人没确认就不查历史");
    drop(f);

    // ② 点击之后好友列表里已经找不到该岗位
    let f = setup_page(scripts(2, vec![history(vec![]), history(vec![])]), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let body = send(&st, pid, job_id).await;
    assert_eq!(body["data"]["status"], json!("unverified"), "{body}");
    let row = the_attempt(&st, pid).await;
    assert_eq!(row.detail_json, json!({ "verify": "friend_list_not_found", "fallback_click": false, "dialog": "none" }));
    assert_eq!(chat_rows(&st, pid, job_id).await[0].delivery_state.as_str(), UNVERIFIED);
    assert!(no_breaker(&st).await);
}

#[tokio::test]
async fn a_verify_page_after_sending_is_rejected_and_trips_both_scopes() {
    let f = setup_page(scripts(2, vec![history(vec![]), history(vec![])]), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    // 第一次 detect_page_state（守卫）健康；写脚本执行之后页面落在安全验证页
    f.driver().override_reply("detect_page_state#2", Reply::Value(json!({ "url": VERIFY_URL, "loggedIn": false, "verifyPage": true, "loginForm": false, "bodyLength": 2_000, "title": "安全验证" })));
    let body = send(&st, pid, job_id).await;
    let data = &body["data"];
    assert_eq!(data["status"], json!("rejected"), "{body}");
    let attempt = &data["attempt"];
    assert_eq!(
        (attempt["status"].as_str(), attempt["result"].as_str(), attempt["error_code"].as_str(), attempt["attempt_point"].as_str()),
        (Some("completed"), Some("rejected"), Some("PLATFORM_REJECTED"), Some("message_send_click"))
    );
    let row = the_attempt(&st, pid).await;
    assert_eq!((row.status.as_str(), row.result.as_deref(), row.detail_json.clone()), (COMPLETED, Some(RESULT_REJECTED), json!({ "reason": "verify_page", "url": VERIFY_URL })));
    assert_eq!(chat_rows(&st, pid, job_id).await[0].delivery_state.as_str(), REJECTED);
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_some());
    assert_eq!(
        (setting(&st, "breaker.page_write.reason").await.as_deref(), setting(&st, "breaker.send.reason").await.as_deref()),
        (Some("verify_page"), Some("verify_page"))
    );
    // 写脚本执行过一次；之后不再核验
    assert_eq!(f.driver().script_names().iter().filter(|name| scripts::is_write_script(name)).count(), 1);
    assert_eq!(f.boss.hits_for(FRIEND_LIST_PATH), 2);

    // 熔断打开：之后的消息预览 503 BREAKER_OPEN，不发票据
    wind_back_throttle(&st, 120).await;
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendMessage, Some(json!({ "text": TEXT, "channel": "page" }))).await;
    assert_eq!((status, body["code"].as_str(), body["details"]["scope"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("BREAKER_OPEN"), Some("send")));
    assert_eq!(attempts(&st, pid).await.len(), 1, "没有新的尝试行");
}
