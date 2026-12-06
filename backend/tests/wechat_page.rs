//! 换微信的页面通道（ARCH §7.14、§9.7、§11.6；PRD F-10-04 / AC-10-4 / 6 / 7 / 8 / 11 / 21 / 22 / 24）：打开聊天页 → 身份探针 →
//! 按 id 对齐并打开目标会话 → 读「换微信」按钮与交换卡片数 → T2（`exchange_click`）→ Actions 点击「换微信」（弹出确认弹层时只点
//! 其中标出的「确定」）→ 在同一会话里等交换卡片数超过点击前。会话里已有卡片 → 点前 `already_exchanged`、不点击；按钮不可用 →
//! `ACTION_DISABLED`（会话行记 `failed`）；其余点前页面故障 → `released`（验证页 / 账号不一致只熔断 `page_write`）；点击后卡片没出现 /
//! 等待期间读不到状态 → `unverified`（待核对，可补录）；点击后落在验证页 → `rejected` 并熔断 `page_write`。换微信不占任何额度。
//! WebDriver 只连进程内 mock（不附加任何真实 Chrome），平台只连 BOSS / MQTT mock。

mod common;

use std::time::Instant;

use axum::http::{Method, StatusCode};
use bossagent_backend::browser::message::CHAT_URL;
use bossagent_backend::browser::scripts;
use bossagent_backend::browser_lock::{LockKind, Owner};
use bossagent_backend::bus::KIND_CONVERSATION_UPDATE;
use bossagent_backend::messaging::execute::WARNING_UNVERIFIED;
use bossagent_backend::messaging::WriteAction;
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::attempts::{
    AttemptRow, COMPLETED, NEEDS_REVIEW, RELEASED, RESULT_ALREADY_EXCHANGED, RESULT_NOT_SENT, RESULT_REJECTED, RESULT_UNVERIFIED, RESULT_VERIFIED,
};
use bossagent_backend::storage::repos::conversations::{UNVERIFIED, WECHAT_ALREADY_EXCHANGED, WECHAT_EXCHANGE_VERIFIED, WECHAT_FAILED, WECHAT_NONE};
use bossagent_backend::tasks::events::KIND_ATTEMPT_UPDATE;
use bossagent_backend::zhipin::breaker::Scope;
use bossagent_backend::zhipin::history::{FRIEND_LIST_PATH, HISTORY_PATH};
use bossagent_backend::zhipin::throttle::KEY_LAST_SEND_TS;
use bossagent_backend::zhipin::user::WT_PATH;
use common::mcp::{next_event, rest};
use common::mqtt_mock::MqttScript;
use common::webdriver_mock::{Records, Reply};
use common::writes::{
    approve, attempts, audit, breaker_open, chat_rows, conversation, detail_of, execute, friend, friend_page, friend_pages, greeting_count_key, open_tickets,
    preview, setting, setup_page, ticket_of, wind_back_throttle, ACCOUNT_ID, BOSS_ID, EXCHANGE_WAIT, WT2,
};
use serde_json::{Value, json};

const VERIFY_URL: &str = "https://www.zhipin.com/passport/zp/verify?seed=1";
const LOGIN_URL: &str = "https://www.zhipin.com/web/user/?ka=header-login";
/// `open_chat_page` 给命中的会话列表项打上的标记（Actions 只点这个元素，不在整页按文本找）。
const TARGET_ITEM: &str = "[data-bossagent-target=\"1\"]";
/// `read_exchange_state` 给命中的「换微信」按钮打上的标记。
const EXCHANGE_BUTTON: &str = "[data-bossagent-exchange=\"1\"]";
/// `detect_exchange_confirm` 给确认弹层里「确定」按钮打上的标记。
const EXCHANGE_CONFIRM: &str = "[data-bossagent-exchange-confirm=\"1\"]";

fn hit_page() -> Value {
    friend_page(vec![friend("e-j1", BOSS_ID)], false)
}

/// 好友列表连续 `friend_hits` 次命中 `e-j1`（预览与执行的前置同步各请求一次）；历史用 mock 缺省（空）。
fn scripts(friend_hits: usize) -> Vec<(&'static str, Vec<Value>)> {
    vec![(FRIEND_LIST_PATH, friend_pages(friend_hits, hit_page()))]
}

/// `detect_page_state` 的返回值（健康页 / 登录页 / 安全验证页）。
fn page_state(url: &str) -> Value {
    json!({
        "url": url,
        "loggedIn": !url.contains("/web/user"),
        "verifyPage": url.contains("/passport/zp/verify"),
        "loginForm": url.contains("/web/user"),
        "bodyLength": 150_000,
        "title": "BOSS直聘",
    })
}

/// `read_exchange_state` 的完整返回值；缺省：没有交换卡片、「换微信」可点、标记打在命中元素上。
fn exchange_state(fields: Value) -> Value {
    let mut value = json!({
        "cards": 0, "cardsReadable": true, "selectorCards": 0, "textCards": 0, "cardCandidates": { ".exchange-card": 0 },
        "button_present": true, "button_enabled": true, "button_text": "换微信", "button_selector": ".btn-wechat",
        "button_by_text": false, "buttonCandidates": { ".btn-wechat": 1 },
        "clickSelector": EXCHANGE_BUTTON, "tooltip": false, "messageItems": 20, "scopeSelector": ".chat-conversation",
    });
    for (key, field) in fields.as_object().expect("object fields") {
        value[key] = field.clone();
    }
    value
}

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

/// 预览 → 批准 → 执行一次换微信（只有页面通道），返回 execute 响应。
async fn exchange(st: &AppState, pid: i64, job_id: i64) -> (StatusCode, Value) {
    let (status, body) = preview(st, pid, job_id, WriteAction::ExchangeWechat, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = ticket_of(&body);
    assert_eq!(approve(st, &id).await.0, StatusCode::OK);
    execute(st, pid, job_id, WriteAction::ExchangeWechat, json!({ "confirmation_id": id })).await
}

/// `POST /api/attempts/:id/resolve`。
async fn resolve(st: &AppState, pid: i64, id: i64, result: &str) -> (StatusCode, Value) {
    rest(st, Method::POST, &format!("/api/attempts/{id}/resolve?project_id={pid}"), Some(&json!({ "result": result }))).await
}

/// 方向里唯一的那条尝试行。
async fn the_attempt(st: &AppState, pid: i64) -> AttemptRow {
    let mut rows = attempts(st, pid).await;
    assert_eq!(rows.len(), 1, "恰好一条尝试行");
    rows.remove(0)
}

/// mock 记录里的点击目标（`click_center` / `dom_click` 的第一个参数，按执行顺序）。
fn click_targets(records: &Records) -> Vec<Value> {
    records.scripts.iter().filter(|(name, _)| name == "click_center" || name == "dom_click").map(|(_, args)| args[0].clone()).collect()
}

fn count(records: &Records, name: &str) -> usize {
    records.scripts.iter().filter(|(script, _)| script == name).count()
}

/// 点开目标会话之前的脚本（页面守卫 → 身份探针 → 定位并点开会话 → 复核对话头部）。
const OPEN_CONVERSATION: [&str; 5] = ["detect_page_state", "read_page_identity", "open_chat_page", "click_center", "open_chat_page"];

async fn no_breaker(st: &AppState) -> bool {
    !breaker_open(st, Scope::Send).await && !breaker_open(st, Scope::PageWrite).await
}

async fn wechat_state(st: &AppState, pid: i64, job_id: i64) -> (String, bool) {
    let stored = conversation(st, pid, job_id).await.expect("会话行");
    (stored.wechat_exchange_state.clone(), stored.wechat_exchanged_at.is_some())
}

#[tokio::test]
async fn a_page_exchange_clicks_the_button_confirms_the_popup_and_verifies_through_exchange_cards() {
    let f = setup_page(scripts(2), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let mut task_rx = st.task_events.subscribe();
    let mut agent_rx = st.bus.subscribe();
    // 普通消息文本只诊断、不计权威卡片：即使 textCards=2 也必须继续本次点击；点后才由结构卡片 0 → 1 核验。
    f.driver().override_reply("read_exchange_state", Reply::Value(exchange_state(json!({ "textCards": 2 }))));
    // 点「换微信」之后弹出确认弹层；再读时会话里多了一张交换卡片
    f.driver().override_reply("detect_exchange_confirm#2", Reply::Value(json!({ "present": true, "selector": EXCHANGE_CONFIRM, "candidates": { ".dialog-wrap": 1 } })));
    f.driver().override_reply("read_exchange_state#2", Reply::Value(exchange_state(json!({ "cards": 1, "selectorCards": 1, "cardCandidates": { ".exchange-card": 1 } }))));

    let (status, body) = exchange(&st, pid, job_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    assert_eq!(data["status"], json!("exchange_verified"), "{body}");
    let attempt = &data["attempt"];
    assert_eq!(
        (
            attempt["action"].as_str(),
            attempt["status"].as_str(),
            attempt["result"].as_str(),
            attempt["attempt_point"].as_str(),
            attempt["channel"].as_str(),
            attempt["error_code"].as_str(),
        ),
        (Some("exchange_wechat"), Some("completed"), Some("verified"), Some("exchange_click"), Some("page"), None)
    );
    assert_eq!(data["warnings"], json!([]));
    assert_eq!(data["conversation"]["wechat_exchange_state"], json!(WECHAT_EXCHANGE_VERIFIED));
    assert!(data["conversation"]["wechat_exchanged_at"].as_str().is_some_and(|s| s.contains('T')), "{}", data["conversation"]);

    // 事件：reserved → attempted（尝试点 exchange_click）→ completed，然后 agent 总线会话更新
    let statuses = [
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
    ];
    assert_eq!(statuses.iter().map(|e| e.status.as_deref()).collect::<Vec<_>>(), [Some("reserved"), Some("attempted"), Some("completed")]);
    assert_eq!((statuses[1].payload["attempt_point"].clone(), statuses[2].payload["result"].clone()), (json!("exchange_click"), json!("verified")));
    let update = next_event(&mut agent_rx, KIND_CONVERSATION_UPDATE);
    assert_eq!(
        (
            update.project_id,
            update.payload["job_id"].clone(),
            update.payload["delivery_state"].clone(),
            update.payload["wechat_exchange_state"].clone(),
        ),
        (Some(pid), json!(job_id), json!(null), json!(WECHAT_EXCHANGE_VERIFIED))
    );

    // 库内：尝试行带核验详情（卡片数 0 → 1）与点击诊断（弹层里的「确定」已点），没有文本哈希；会话行记 exchange_verified
    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.attempt_point.as_deref(), row.detail_json.clone()),
        (
            COMPLETED,
            Some(RESULT_VERIFIED),
            Some("exchange_click"),
            json!({ "verify": "exchange_cards", "before": 0, "after": 1, "fallback_click": false, "dialog": "clicked" })
        )
    );
    assert!(row.text_hash.is_none(), "换微信没有文本");
    assert_eq!((row.reservation_json["quota"].clone(), row.reservation_json["previous_last_send_ts"].clone()), (json!("exchange"), json!(null)));
    assert_eq!(wechat_state(&st, pid, job_id).await, (WECHAT_EXCHANGE_VERIFIED.to_owned(), true));
    assert!(chat_rows(&st, pid, job_id).await.is_empty(), "换微信不产生聊天行");
    // 换微信不占任何额度（AC-10-4）
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none(), "不占最小发送间隔");
    assert!(setting(&st, &greeting_count_key()).await.is_none(), "不占每日招呼额度");
    assert!(no_breaker(&st).await);

    // WebDriver：一次会话；打开聊天页；三次 Actions 点击 = 会话列表项 → 「换微信」→ 弹层里的「确定」；会话一直开到核验结束才关
    let records = f.driver().records();
    assert_eq!((records.new_sessions.len(), records.deletes), (1, 1), "核验要在同一个会话里等卡片，结束才关闭");
    assert_eq!(records.navigations, vec![CHAT_URL.to_owned()]);
    assert_eq!(records.actions, 3);
    // click_center 的目标依次是：会话列表项、「换微信」点前确认、「换微信」真实点击、弹层「确定」
    assert_eq!(
        click_targets(&records),
        vec![
            json!({ "selector": TARGET_ITEM }),
            json!({ "selector": EXCHANGE_BUTTON }),
            json!({ "selector": EXCHANGE_BUTTON }),
            json!({ "selector": EXCHANGE_CONFIRM }),
        ]
    );
    assert_eq!(
        f.driver().script_names(),
        [
            "detect_page_state",
            "read_page_identity",
            "open_chat_page",
            "click_center",
            "open_chat_page",
            "read_exchange_state",
            "detect_exchange_confirm",
            "click_center",
            "click_center",
            "detect_exchange_confirm",
            "click_center",
            "detect_page_state",
            "read_exchange_state",
        ]
    );
    assert_eq!((records.scripts[2].1.clone(), records.scripts[4].1.clone()), (item_args(true), item_args(false)));
    assert_eq!(records.scripts[6].1, vec![json!(0u64)], "点前只看一眼有没有遗留弹层，不等待");
    assert_eq!(records.scripts[9].1, vec![json!(5_000u64)], "点击之后最多等 5 s 确认弹层");
    assert_eq!(f.driver().script_names().iter().filter(|name| scripts::is_write_script(name)).count(), 0, "换微信不执行任何写脚本");
    assert!(st.browser_lock.holder().is_none(), "结束后浏览器锁已释放");
    // 平台：预览 + 执行前置同步各请求一次好友列表与历史；点击之后不再访问平台接口；MQTT 从未连接、不取 wt2
    assert_eq!((f.boss.hits_for(FRIEND_LIST_PATH), f.boss.hits_for(HISTORY_PATH), f.boss.hits_for(WT_PATH)), (2, 2, 0));
    assert!(f.mqtt.records().connections.is_empty());

    // 审计（AC-10-8）：动作 / 通道 / 尝试点 / 核验详情，没有正文（本就没有文本）与登录态
    let writes = audit(&st, "platform.write").await;
    assert_eq!(writes.len(), 1);
    assert_eq!((writes[0].result.as_str(), writes[0].target.as_deref()), ("completed", Some(format!("attempt:{}", row.id).as_str())));
    let detail = detail_of(&writes[0]);
    assert_eq!(
        (detail["action"].clone(), detail["channel"].as_str(), detail["attempt_point"].as_str(), detail["detail"].clone()),
        (json!("exchange_wechat"), Some("page"), Some("exchange_click"), row.detail_json.clone())
    );
    assert!(detail.get("text_sha256").is_none(), "换微信没有文本哈希");
    for secret in [WT2, BOSS_ID, "wt2-from-wt", "token-42"] {
        assert!(!writes[0].detail_json.as_deref().unwrap().contains(secret), "审计不应包含 {secret}");
        assert!(!body.to_string().contains(secret), "响应泄露 {secret}");
    }

    // 已交换过：再预览直接返回 already_exchanged，不发票据、不再打开浏览器（AC-10-6）
    let (status, body) = preview(&st, pid, job_id, WriteAction::ExchangeWechat, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["requires_confirmation"].clone(), body["data"]["outcome"]["status"].clone()), (json!(false), json!("already_exchanged")));
    assert!(open_tickets(&st, pid).await.is_empty());
    assert_eq!(attempts(&st, pid).await.len(), 1);
    assert_eq!(f.driver().records().new_sessions.len(), 1, "不再附加");
}

#[tokio::test]
async fn existing_exchange_cards_short_circuit_before_the_attempt_point() {
    let f = setup_page(scripts(2), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let mut task_rx = st.task_events.subscribe();
    let mut agent_rx = st.bus.subscribe();
    // 会话里已有两张交换卡片，按钮已不在（AC-10-24：卡片数 > 0 即已换过，不看按钮）
    f.driver().override_reply("read_exchange_state", Reply::Value(exchange_state(json!({ "cards": 2, "selectorCards": 2, "button_present": false, "button_enabled": false, "clickSelector": null }))));

    let (status, body) = exchange(&st, pid, job_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    assert_eq!(data["status"], json!("already_exchanged"), "{body}");
    let attempt = &data["attempt"];
    assert_eq!(
        (attempt["status"].as_str(), attempt["result"].as_str(), attempt["attempt_point"].as_str(), attempt["error_code"].as_str()),
        (Some("released"), Some("already_exchanged"), None, None)
    );
    assert_eq!(data["warnings"], json!(["该会话里已经有交换微信卡片，未重复点击「换微信」"]));
    assert_eq!(data["conversation"]["wechat_exchange_state"], json!(WECHAT_ALREADY_EXCHANGED));

    let statuses = [
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
    ];
    assert_eq!(statuses.iter().map(|e| e.status.as_deref()).collect::<Vec<_>>(), [Some("reserved"), Some("released")]);
    let update = next_event(&mut agent_rx, KIND_CONVERSATION_UPDATE);
    assert_eq!((update.payload["wechat_exchange_state"].clone(), update.payload["delivery_state"].clone()), (json!(WECHAT_ALREADY_EXCHANGED), json!(null)));

    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.attempt_point.as_deref(), row.error_code.as_deref(), row.detail_json.clone()),
        (RELEASED, Some(RESULT_ALREADY_EXCHANGED), None, None, json!({ "reason": "exchange_cards_present", "cards": 2 }))
    );
    assert_eq!(wechat_state(&st, pid, job_id).await, (WECHAT_ALREADY_EXCHANGED.to_owned(), true));
    assert!(chat_rows(&st, pid, job_id).await.is_empty());
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none());
    assert!(no_breaker(&st).await);
    // WebDriver：打开会话、读一次状态就停——「换微信」一次都不点，也不去探测弹层
    let records = f.driver().records();
    assert_eq!(f.driver().script_names(), ["detect_page_state", "read_page_identity", "open_chat_page", "click_center", "open_chat_page", "read_exchange_state"]);
    assert_eq!((records.actions, records.deletes), (1, 1));
    assert_eq!(click_targets(&records), vec![json!({ "selector": TARGET_ITEM })]);
    assert!(st.browser_lock.holder().is_none());
    // 平台上已交换过（会话行已是终态）：再预览不发票据
    let (status, body) = preview(&st, pid, job_id, WriteAction::ExchangeWechat, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["requires_confirmation"].clone(), body["data"]["outcome"]["status"].clone()), (json!(false), json!("already_exchanged")));
    assert_eq!(f.driver().records().new_sessions.len(), 1);
}

#[tokio::test]
async fn a_disabled_exchange_button_stops_with_action_disabled_and_marks_the_conversation_failed() {
    let f = setup_page(scripts(2), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let mut agent_rx = st.bus.subscribe();
    f.driver().override_reply("read_exchange_state", Reply::Value(exchange_state(json!({ "button_enabled": false }))));

    let (status, body) = exchange(&st, pid, job_id).await;
    assert_eq!((status, body["code"].as_str(), body["details"].clone()), (StatusCode::CONFLICT, Some("ACTION_DISABLED"), json!({ "reason": "exchange_button_disabled" })), "{body}");
    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.attempt_point.as_deref(), row.error_code.as_deref(), row.detail_json["reason"].as_str()),
        (RELEASED, None, None, Some("ACTION_DISABLED"), Some("exchange_button_disabled"))
    );
    // 换微信的终态都落 wechat_exchange_state：平台不可用记 failed，但没有交换时间
    assert_eq!(wechat_state(&st, pid, job_id).await, (WECHAT_FAILED.to_owned(), false));
    let update = next_event(&mut agent_rx, KIND_CONVERSATION_UPDATE);
    assert_eq!(update.payload["wechat_exchange_state"], json!(WECHAT_FAILED));
    let records = f.driver().records();
    assert_eq!((records.actions, records.deletes), (1, 1), "只点了会话列表项");
    assert!(!click_targets(&records).iter().any(|target| target["selector"] == json!(EXCHANGE_BUTTON)));
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none());
    assert!(no_breaker(&st).await, "按钮不可用不是平台拒绝");
}

#[tokio::test]
async fn page_failures_before_the_attempt_point_release_without_clicking_or_tripping() {
    // 每一种点前页面故障：「换微信」一次都不点（AC-10-7 / AC-10-24），尝试行 released、不熔断、不扣额度，会话行状态不变。
    // 末两列：会话列表项的真实点击次数、「换微信」被 click_center 定位的次数（每次真实点击前各有一次定位；定位 ≠ 点击）
    for (name, reply, reason, list_clicks, exchange_locates) in [
        ("read_exchange_state", Reply::Value(exchange_state(json!({ "cards": "many" }))), "exchange_state_unreadable", 1usize, 0usize),
        (
            "read_exchange_state",
            Reply::Value(exchange_state(json!({ "cards": null, "cardsReadable": false, "scopeSelector": null }))),
            "exchange_state_unreadable",
            1,
            0,
        ),
        ("read_exchange_state", Reply::Value(exchange_state(json!({ "button_present": false }))), "exchange_button_missing", 1, 0),
        ("read_exchange_state", Reply::Value(exchange_state(json!({ "clickSelector": null }))), "exchange_button_no_locator", 1, 0),
        // 点击之前页面上已经有未处理的弹层：不知道「确定」会确认什么，不点
        ("detect_exchange_confirm", Reply::Value(json!({ "present": true, "selector": null, "candidates": { ".dialog-wrap": 1 } })), "exchange_popup_unexpected", 1, 0),
        // 点前确认按钮有可点击的坐标（只干扰「换微信」那一次 click_center，不碰会话列表项）：定位到了，但没有坐标 → 不点
        ("click_center#[data-bossagent-exchange", Reply::Value(json!({ "found": false, "x": null, "y": null })), "exchange_button_not_clickable", 1, 1),
        // 有坐标但 visible / inViewport / occluded 任一缺失同样 fail closed，不能凭坐标点击。
        ("click_center#[data-bossagent-exchange", Reply::Value(json!({ "found": true, "x": 400, "y": 300 })), "exchange_button_not_clickable", 1, 1),
        ("open_chat_page", Reply::Value(item_state(json!({ "aligned": false, "how": "", "timeout": true, "itemText": "" }))), "chat_item_not_found", 0, 0),
        ("open_chat_page#2", Reply::Value(item_state(json!({ "selectedJobTitle": "Java 开发工程师" }))), "chat_header_misaligned", 1, 0),
    ] {
        let f = setup_page(scripts(2), MqttScript::default()).await;
        let st = f.state();
        f.driver().override_reply(name, reply);
        let (status, body) = exchange(&st, f.project_id, f.job_id).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_GATEWAY, Some("PLATFORM_UNAVAILABLE")), "{reason}：{body}");
        let row = the_attempt(&st, f.project_id).await;
        assert_eq!(
            (
                row.status.as_str(),
                row.result.as_deref(),
                row.attempt_point.as_deref(),
                row.error_code.as_deref(),
                row.detail_json["reason"].as_str(),
            ),
            (RELEASED, None, None, Some("PLATFORM_UNAVAILABLE"), Some(reason)),
            "{reason}"
        );
        let records = f.driver().records();
        assert_eq!(records.actions, list_clicks, "{reason}：「换微信」一次都不点");
        assert_eq!(
            click_targets(&records).iter().filter(|target| target["selector"] == json!(EXCHANGE_BUTTON)).count(),
            exchange_locates,
            "{reason}：「换微信」至多被定位一次"
        );
        assert_eq!((records.deletes, st.browser_lock.holder().is_none()), (1, true), "{reason}：会话关闭、浏览器锁释放");
        assert_eq!(wechat_state(&st, f.project_id, f.job_id).await, (WECHAT_NONE.to_owned(), false), "{reason}");
        assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none(), "{reason}");
        assert!(no_breaker(&st).await, "{reason}");
    }
}

#[tokio::test]
async fn page_guards_trip_only_the_scopes_the_matrix_names_for_exchange() {
    // 导航后落在登录页：COOKIE_EXPIRED，不熔断（AC-10-7）
    let f = setup_page(scripts(2), MqttScript::default()).await;
    let st = f.state();
    f.driver().override_reply("detect_page_state", Reply::Value(page_state(LOGIN_URL)));
    let (status, body) = exchange(&st, f.project_id, f.job_id).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("COOKIE_EXPIRED")), "{body}");
    assert_eq!(the_attempt(&st, f.project_id).await.detail_json, json!({ "reason": "logged_out", "url": LOGIN_URL }));
    assert_eq!(f.driver().records().actions, 0);
    assert!(no_breaker(&st).await);
    drop(f);

    // 导航后落在安全验证页：VERIFY_PAGE——换微信的主 scope 就是 page_write，只熔断它（§11.6），零点击
    let f = setup_page(scripts(2), MqttScript::default()).await;
    let st = f.state();
    f.driver().override_reply("detect_page_state", Reply::Value(page_state(VERIFY_URL)));
    let (status, body) = exchange(&st, f.project_id, f.job_id).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("VERIFY_PAGE")), "{body}");
    let row = the_attempt(&st, f.project_id).await;
    assert_eq!((row.status.as_str(), row.detail_json.clone()), (RELEASED, json!({ "reason": "verify_page", "url": VERIFY_URL })));
    assert_eq!(f.driver().records().actions, 0);
    assert_eq!((breaker_open(&st, Scope::PageWrite).await, breaker_open(&st, Scope::Send).await), (true, false));
    assert_eq!(setting(&st, "breaker.page_write.reason").await.as_deref(), Some("verify_page"));
    drop(f);

    // 页面身份与全局绑定不一致：BOSS_ACCOUNT_MISMATCH，熔断主 scope page_write；身份探针在点开会话之前 → 零点击（AC-10-22）
    let f = setup_page(scripts(2), MqttScript::default()).await;
    let st = f.state();
    f.driver().override_reply("read_page_identity", Reply::Value(json!({ "ok": true, "code": 0, "accountId": 7 })));
    let (status, body) = exchange(&st, f.project_id, f.job_id).await;
    assert_eq!(
        (status, body["code"].as_str(), body["details"]["bound_account_id"].as_i64(), body["details"]["login_account_id"].as_i64()),
        (StatusCode::CONFLICT, Some("BOSS_ACCOUNT_MISMATCH"), Some(ACCOUNT_ID), Some(7))
    );
    let row = the_attempt(&st, f.project_id).await;
    assert_eq!(row.detail_json, json!({ "bound_account_id": ACCOUNT_ID, "login_account_id": 7, "reason": "account_mismatch" }));
    assert_eq!(f.driver().records().actions, 0, "账号不一致时零点击");
    assert_eq!(f.driver().script_names(), ["detect_page_state", "read_page_identity"]);
    assert_eq!((breaker_open(&st, Scope::PageWrite).await, breaker_open(&st, Scope::Send).await), (true, false));
    assert_eq!(setting(&st, "breaker.page_write.reason").await.as_deref(), Some("page_identity_mismatch"));
    assert_eq!(wechat_state(&st, f.project_id, f.job_id).await, (WECHAT_NONE.to_owned(), false), "身份不一致不改会话行");
}

#[tokio::test]
async fn a_verify_page_after_the_click_is_rejected_and_trips_only_page_write() {
    // ① 点「换微信」之后页面直接落在安全验证页（点击之后的第一次页面状态）
    let f = setup_page(scripts(2), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    f.driver().override_reply("detect_page_state#2", Reply::Value(page_state(VERIFY_URL)));
    let (status, body) = exchange(&st, pid, job_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    assert_eq!(data["status"], json!("rejected"), "{body}");
    assert_eq!(
        (data["attempt"]["status"].as_str(), data["attempt"]["result"].as_str(), data["attempt"]["error_code"].as_str(), data["attempt"]["attempt_point"].as_str()),
        (Some("completed"), Some("rejected"), Some("PLATFORM_REJECTED"), Some("exchange_click"))
    );
    assert!(data["warnings"][0].as_str().is_some_and(|w| w.contains("安全验证页")), "{data}");
    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.detail_json.clone()),
        (COMPLETED, Some(RESULT_REJECTED), json!({ "reason": "verify_page", "url": VERIFY_URL }))
    );
    assert_eq!(wechat_state(&st, pid, job_id).await, (WECHAT_FAILED.to_owned(), false));
    assert_eq!((breaker_open(&st, Scope::PageWrite).await, breaker_open(&st, Scope::Send).await), (true, false));
    assert_eq!(setting(&st, "breaker.page_write.reason").await.as_deref(), Some("verify_page"));
    let records = f.driver().records();
    assert_eq!(records.actions, 2, "会话列表项 → 「换微信」，没有弹层可点");
    assert_eq!(count(&records, "read_exchange_state"), 1, "落在验证页就不再等卡片");
    assert_eq!(records.scripts.last().unwrap().0, "detect_page_state");
    assert_eq!((records.deletes, st.browser_lock.holder().is_none()), (1, true));
    let writes = audit(&st, "platform.write").await;
    assert_eq!((writes.len(), writes[0].result.as_str()), (1, "completed"));
    assert_eq!(detail_of(&writes[0])["detail"].clone(), row.detail_json.clone());
    // 熔断打开：之后的换微信预览 503 BREAKER_OPEN（scope = page_write），不发票据
    let (status, body) = preview(&st, pid, job_id, WriteAction::ExchangeWechat, None).await;
    assert_eq!((status, body["code"].as_str(), body["details"]["scope"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("BREAKER_OPEN"), Some("page_write")));
    assert!(open_tickets(&st, pid).await.is_empty());
    assert_eq!(attempts(&st, pid).await.len(), 1, "没有新的尝试行");
    drop(f);

    // ② 点击与弹层都正常，但等卡片期间页面落在安全验证页：同样按平台拒绝处理
    let f = setup_page(scripts(2), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    f.driver().override_reply("detect_page_state#3", Reply::Value(page_state(VERIFY_URL)));
    let (status, body) = exchange(&st, pid, job_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("rejected"), "{body}");
    let row = the_attempt(&st, pid).await;
    assert_eq!((row.status.as_str(), row.result.as_deref(), row.detail_json.clone()), (COMPLETED, Some(RESULT_REJECTED), json!({ "reason": "verify_page", "url": VERIFY_URL })));
    let records = f.driver().records();
    assert_eq!(records.actions, 2);
    assert_eq!(count(&records, "read_exchange_state"), 2, "等卡片时读过一次");
    let names = f.driver().script_names();
    assert_eq!(names[names.len() - 2..].to_vec(), ["read_exchange_state", "detect_page_state"]);
    assert!(breaker_open(&st, Scope::PageWrite).await && !breaker_open(&st, Scope::Send).await);
}

#[tokio::test]
async fn cards_that_never_appear_stay_unverified_until_the_user_resolves() {
    // 好友列表：两轮换微信的预览 / 执行前置同步 + 补录已交换后的同步 + 末尾那次预览的前置同步
    let f = setup_page(scripts(6), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);

    // 点击已发出，但期限内交换卡片没有出现：unverified → 待核对；已越过尝试点，不再点第二次
    let started = Instant::now();
    let (status, body) = exchange(&st, pid, job_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(started.elapsed() >= EXCHANGE_WAIT, "等满期限才判未核验");
    let data = &body["data"];
    assert_eq!(data["status"], json!("unverified"), "{body}");
    assert_eq!((data["attempt"]["status"].as_str(), data["attempt"]["result"].as_str(), data["attempt"]["error_code"].as_str()), (Some("needs_manual_review"), Some("unverified"), None));
    assert!(data["warnings"].as_array().expect("warnings").contains(&json!(WARNING_UNVERIFIED)), "{data}");
    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.attempt_point.as_deref(), row.detail_json.clone()),
        (NEEDS_REVIEW, Some(RESULT_UNVERIFIED), Some("exchange_click"), json!({ "verify": "exchange_cards_not_increased", "before": 0, "after": 0, "fallback_click": false, "dialog": "none" }))
    );
    assert_eq!(wechat_state(&st, pid, job_id).await, (UNVERIFIED.to_owned(), false), "AC-10-6：未核验时会话行记 unverified");
    assert!(chat_rows(&st, pid, job_id).await.is_empty());
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none());
    assert!(no_breaker(&st).await, "未核验不熔断（AC-10-21）");
    let records = f.driver().records();
    assert_eq!(records.actions, 2, "「换微信」只点了一次，没有自动重试");
    assert!(count(&records, "read_exchange_state") >= 3, "期限内反复读卡片数：{}", count(&records, "read_exchange_state"));
    assert_eq!((records.deletes, st.browser_lock.holder().is_none()), (1, true));

    // 用户在 BOSS App 里确认没有交换：补录未发送 → 尝试行终结，会话行回到 none，不熔断
    let (status, body) = resolve(&st, pid, row.id, "not_sent").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["status"].as_str(), body["data"]["result"].as_str()), (Some(COMPLETED), Some(RESULT_NOT_SENT)));
    assert_eq!(wechat_state(&st, pid, job_id).await, (WECHAT_NONE.to_owned(), false));
    assert!(no_breaker(&st).await);

    // 没有交换过，可以再来一次：仍然核验不到 → 再进待核对
    let (status, body) = exchange(&st, pid, job_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("unverified"), "{body}");
    let mut rows = attempts(&st, pid).await;
    assert_eq!(rows.len(), 2);
    let second = rows.remove(0);
    assert_eq!((second.status.as_str(), second.attempt_point.as_deref()), (NEEDS_REVIEW, Some("exchange_click")));
    // 用户确认已经交换：补录已发送 → 会话行 exchange_verified；之后再预览直接 already_exchanged
    let (status, body) = resolve(&st, pid, second.id, "verified").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["status"].as_str(), body["data"]["result"].as_str()), (Some(COMPLETED), Some(RESULT_VERIFIED)));
    assert_eq!(wechat_state(&st, pid, job_id).await, (WECHAT_EXCHANGE_VERIFIED.to_owned(), true));
    let (status, body) = preview(&st, pid, job_id, WriteAction::ExchangeWechat, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["requires_confirmation"].clone(), body["data"]["outcome"]["status"].clone()), (json!(false), json!("already_exchanged")));
    assert_eq!(attempts(&st, pid).await.len(), 2);
    // 平台：两轮预览 / 执行的前置同步 + 补录已交换后的同步各一次好友列表与历史
    assert_eq!((f.boss.hits_for(FRIEND_LIST_PATH), f.boss.hits_for(HISTORY_PATH), f.boss.hits_for(WT_PATH)), (6, 6, 0));
    assert!(f.mqtt.records().connections.is_empty());
    assert!(no_breaker(&st).await);
}

#[tokio::test]
async fn a_click_that_never_left_is_unverified_without_waiting_for_cards() {
    let f = setup_page(scripts(2), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    // 点前的坐标探测正常，T2 之后那一次真实点击却找不到可点击的坐标
    f.driver().override_reply("click_center#3", Reply::Value(json!({ "found": false, "x": null, "y": null })));

    let (status, body) = exchange(&st, pid, job_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    assert_eq!(data["status"], json!("unverified"), "{body}");
    assert!(data["warnings"].as_array().expect("warnings").contains(&json!(WARNING_UNVERIFIED)));
    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.attempt_point.as_deref(), row.detail_json.clone()),
        (NEEDS_REVIEW, Some(RESULT_UNVERIFIED), Some("exchange_click"), json!({ "click": "not_performed", "reason": "target_not_found" }))
    );
    assert_eq!(wechat_state(&st, pid, job_id).await, (UNVERIFIED.to_owned(), false));
    let records = f.driver().records();
    assert_eq!(records.actions, 1, "只有会话列表项真的点了");
    assert_eq!(count(&records, "read_exchange_state"), 1, "点击没有发出就不等卡片");
    assert_eq!((records.deletes, st.browser_lock.holder().is_none()), (1, true));
    assert!(no_breaker(&st).await);
}

#[tokio::test]
async fn an_unreadable_chat_scope_after_the_click_is_unverified_without_retry() {
    let f = setup_page(scripts(2), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    // T2 后读不到可靠聊天区域：不能把 document 零命中当作 0，也不能再等 / 再点；保守转入待核对。
    f.driver().override_reply(
        "read_exchange_state#2",
        Reply::Value(exchange_state(json!({ "cards": null, "cardsReadable": false, "scopeSelector": null }))),
    );

    let (status, body) = exchange(&st, pid, job_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("unverified"));
    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.attempt_point.as_deref(), row.detail_json.clone()),
        (
            NEEDS_REVIEW,
            Some(RESULT_UNVERIFIED),
            Some("exchange_click"),
            json!({ "verify": "exchange_state_failed", "error": "PLATFORM_UNAVAILABLE", "fallback_click": false, "dialog": "none" })
        )
    );
    assert_eq!(wechat_state(&st, pid, job_id).await, (UNVERIFIED.to_owned(), false));
    let records = f.driver().records();
    assert_eq!((records.actions, records.deletes), (2, 1), "会话项与「换微信」各点一次，之后不重试");
    assert_eq!(count(&records, "read_exchange_state"), 2);
    assert!(no_breaker(&st).await);
}

#[tokio::test]
async fn a_busy_browser_or_a_missing_conversation_never_attaches() {
    // 浏览器被采集任务占用（AC-10-11）：预览通过后执行 → 409 BROWSER_BUSY，尝试行 released，不附加、会话行不变
    let f = setup_page(scripts(2), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let (status, body) = preview(&st, pid, job_id, WriteAction::ExchangeWechat, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = ticket_of(&body);
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
    let collection = st.browser_lock.try_acquire(Owner::new(LockKind::Collection, pid, Some(99), None), &st.task_events).unwrap();
    let (status, body) = execute(&st, pid, job_id, WriteAction::ExchangeWechat, json!({ "confirmation_id": id })).await;
    assert_eq!(
        (status, body["code"].as_str(), body["details"]["holder"]["kind"].as_str()),
        (StatusCode::CONFLICT, Some("BROWSER_BUSY"), Some("collection"))
    );
    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.attempt_point.as_deref(), row.error_code.as_deref(), row.detail_json.clone()),
        (RELEASED, None, None, Some("BROWSER_BUSY"), json!({ "reason": "browser_busy" }))
    );
    assert!(f.driver().records().new_sessions.is_empty(), "没有附加");
    assert_eq!(wechat_state(&st, pid, job_id).await, (WECHAT_NONE.to_owned(), false));
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none());
    assert!(no_breaker(&st).await);
    drop(collection);
    assert!(st.browser_lock.holder().is_none());
    drop(f);

    // 平台上还没有这个岗位的会话：预览即 409 CONVERSATION_NOT_FOUND（提示先发招呼），不发票据、不开浏览器
    let f = setup_page(vec![], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let (status, body) = preview(&st, pid, job_id, WriteAction::ExchangeWechat, None).await;
    assert_eq!(
        (status, body["code"].as_str(), body["details"]["hint"].as_str()),
        (StatusCode::CONFLICT, Some("CONVERSATION_NOT_FOUND"), Some("send_greeting"))
    );
    assert!(open_tickets(&st, pid).await.is_empty());
    assert!(attempts(&st, pid).await.is_empty());
    assert!(f.driver().records().new_sessions.is_empty());
    assert!(conversation(&st, pid, job_id).await.is_none(), "没有会话行就不建");
}

#[tokio::test]
async fn a_lost_webdriver_session_is_rebuilt_once_before_the_click_and_never_after_it() {
    // 第一次会话在读交换状态时失效：关掉、重建一次，第二次走完整流程
    let f = setup_page(scripts(2), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    f.driver().override_reply("read_exchange_state", Reply::Error(404, "invalid session id"));
    f.driver().override_reply("read_exchange_state#3", Reply::Value(exchange_state(json!({ "cards": 1 }))));
    let (status, body) = exchange(&st, pid, job_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("exchange_verified"), "{body}");
    let records = f.driver().records();
    assert_eq!((records.new_sessions.len(), records.deletes), (2, 2), "会话只重建一次；失效的会话被关闭，新会话结束时也关闭");
    assert_eq!(records.navigations, vec![CHAT_URL.to_owned(), CHAT_URL.to_owned()]);
    assert_eq!(records.actions, 3, "重建之后才点：会话列表项 ×2 → 「换微信」");
    // 「换微信」被 click_center 定位两次 = 点前确认一次 + 真实点击一次
    assert_eq!(
        click_targets(&records),
        vec![
            json!({ "selector": TARGET_ITEM }),
            json!({ "selector": TARGET_ITEM }),
            json!({ "selector": EXCHANGE_BUTTON }),
            json!({ "selector": EXCHANGE_BUTTON }),
        ]
    );
    assert_eq!(f.driver().script_names()[..5].to_vec(), OPEN_CONVERSATION);
    assert_eq!(the_attempt(&st, pid).await.status, COMPLETED);
    drop(f);

    // 点「换微信」之后等卡片时会话失效：不重建、不再点，unverified（待核对）
    let f = setup_page(scripts(2), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    f.driver().override_reply("read_exchange_state#2", Reply::Error(404, "invalid session id"));
    let (status, body) = exchange(&st, pid, job_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("unverified"), "{body}");
    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.attempt_point.as_deref(), row.detail_json.clone()),
        (NEEDS_REVIEW, Some(RESULT_UNVERIFIED), Some("exchange_click"), json!({ "verify": "exchange_state_failed", "error": "PLATFORM_UNAVAILABLE", "fallback_click": false, "dialog": "none" }))
    );
    assert_eq!(wechat_state(&st, pid, job_id).await, (UNVERIFIED.to_owned(), false));
    let records = f.driver().records();
    assert_eq!((records.new_sessions.len(), records.deletes, records.actions), (1, 1, 2), "尝试点之后不重建会话、不再点击");
    assert!(no_breaker(&st).await);
}

#[tokio::test]
async fn exchange_without_throttle_keys_never_touches_the_send_interval() {
    // 招呼占过的最小间隔不会拦住换微信，换微信也不改写它（AC-10-4）
    let f = setup_page(scripts(2), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    wind_back_throttle(&st, 5).await;
    let last = setting(&st, KEY_LAST_SEND_TS).await.expect("刚发过消息的时间戳");
    // 点击之后会话里出现交换卡片
    f.driver().override_reply("read_exchange_state#2", Reply::Value(exchange_state(json!({ "cards": 1, "selectorCards": 1 }))));

    let (status, body) = exchange(&st, pid, job_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("exchange_verified"), "5 秒前刚发过消息也能换微信：{body}");
    assert_eq!(setting(&st, KEY_LAST_SEND_TS).await.as_deref(), Some(last.as_str()), "换微信不改写最小间隔的时间戳");
}
