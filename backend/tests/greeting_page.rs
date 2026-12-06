//! 招呼的页面通道（ARCH §7.11、§9.7、§11.6；PRD F-10-02 / AC-10-6 / 7 / 9 / 10 / 20 / 24）：按 `encrypt_job_id` 定位卡片并点开详情 →
//! 身份探针 → 读「立即沟通」→ T2（`greeting_click`）→ Actions 真实点击（弹出招呼语弹窗则按平台默认文本发送）→ 好友列表核验；
//! 按钮已是「继续沟通」→ 点前 `already_greeted`；点前页面故障一律 `released`（验证页 / 账号不一致熔断，其余不熔断）；点后点击
//! 没发出 / 会话失效 / 核验失败一律 `unverified`；点击后落在验证页 → `rejected` 并熔断两个 scope；会话失效只在尝试点之前重建一次。
//! WebDriver 只连进程内 mock（不附加任何真实 Chrome），平台只连 BOSS / MQTT mock。

mod common;

use axum::http::StatusCode;
use bossagent_backend::browser::greet::jobs_url;
use bossagent_backend::browser::instance::BrowserInstance;
use bossagent_backend::browser::scripts;
use bossagent_backend::browser_lock::{LockKind, Owner};
use bossagent_backend::bus::KIND_CONVERSATION_UPDATE;
use bossagent_backend::messaging::execute::WARNING_UNVERIFIED;
use bossagent_backend::messaging::WriteAction;
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::attempts::{
    AttemptRow, COMPLETED, NEEDS_REVIEW, RELEASED, RESULT_ALREADY_GREETED, RESULT_REJECTED, RESULT_UNVERIFIED, RESULT_VERIFIED,
};
use bossagent_backend::tasks::events::{KIND_ATTEMPT_UPDATE, KIND_BREAKER_TRIPPED};
use bossagent_backend::util::sha256_hex;
use bossagent_backend::zhipin::breaker::Scope;
use bossagent_backend::zhipin::history::FRIEND_LIST_PATH;
use bossagent_backend::zhipin::mqtt::DEFAULT_GREETING_TEXT;
use bossagent_backend::zhipin::throttle::KEY_LAST_SEND_TS;
use bossagent_backend::zhipin::user::WT_PATH;
use common::mcp::next_event;
use common::mqtt_mock::MqttScript;
use common::webdriver_mock::{Records, Reply};
use common::writes::{
    approve, attempts, audit, breaker_open, chat_rows, clear_encrypt_job_id, conversation, detail_of, execute, friend, friend_page, greeting_count_key, preview,
    setting, setup, setup_page, ticket_of, wind_back_throttle, BOSS_ID,
};
use serde_json::{Value, json};

/// `read_chat_button` 给命中的「立即沟通」元素打的标记（Actions 只点这个元素，不在整页按文本找）。
const CHAT_BUTTON: &str = "[data-bossagent-chat=\"1\"]";
const VERIFY_URL: &str = "https://www.zhipin.com/passport/zp/verify?seed=1";
const LOGIN_URL: &str = "https://www.zhipin.com/web/user/?ka=header-login";
/// 点「立即沟通」后弹窗里精确「发送」元素的专用标记（不是弹层与按钮类名拼出的泛化选择器）。
const DIALOG_SEND: &str = "[data-bossagent-greeting-send=\"1\"]";

/// 种子岗位 `j1` 的列表页 URL（标题 + 上海）。
fn jobs_page() -> String {
    jobs_url("Rust 开发工程师", 101020100)
}

fn hit_page() -> Value {
    friend_page(vec![friend("e-j1", BOSS_ID)], false)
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

/// 预览 → 批准 → 执行一次页面招呼（`channel = page`），返回 execute 响应。
async fn greet(st: &AppState, pid: i64, job_id: i64) -> (StatusCode, Value) {
    let (status, body) = preview(st, pid, job_id, WriteAction::SendGreeting, Some(json!({ "channel": "page" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = ticket_of(&body);
    assert_eq!(approve(st, &id).await.0, StatusCode::OK);
    execute(st, pid, job_id, WriteAction::SendGreeting, json!({ "confirmation_id": id, "channel": "page" })).await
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

async fn no_breaker(st: &AppState) -> bool {
    !breaker_open(st, Scope::Send).await && !breaker_open(st, Scope::PageWrite).await
}

#[tokio::test]
async fn a_page_greeting_clicks_the_chat_button_and_verifies_through_the_friend_list() {
    // 好友列表：只在点击之后的核验里请求一次，命中
    let f = setup_page(vec![(FRIEND_LIST_PATH, vec![hit_page()])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let mut task_rx = st.task_events.subscribe();
    let mut agent_rx = st.bus.subscribe();

    let (status, body) = greet(&st, pid, job_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    assert_eq!(data["status"], json!("greeting_verified"), "{body}");
    let attempt = &data["attempt"];
    assert_eq!(
        (attempt["status"].as_str(), attempt["result"].as_str(), attempt["attempt_point"].as_str(), attempt["channel"].as_str(), attempt["error_code"].as_str()),
        (Some("completed"), Some("verified"), Some("greeting_click"), Some("page"), None)
    );
    assert_eq!(data["warnings"], json!([]));
    assert!(data["conversation"]["greeting_sent_at"].is_string());

    // 事件：reserved → attempted（尝试点 greeting_click）→ completed，然后 agent 总线会话更新
    let statuses = [
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
        common::next_task_event(&mut task_rx, KIND_ATTEMPT_UPDATE).await,
    ];
    assert_eq!(statuses.iter().map(|e| e.status.as_deref()).collect::<Vec<_>>(), [Some("reserved"), Some("attempted"), Some("completed")]);
    assert_eq!(statuses[1].payload["attempt_point"], json!("greeting_click"));
    let update = next_event(&mut agent_rx, KIND_CONVERSATION_UPDATE);
    assert_eq!(
        (update.project_id, update.payload["job_id"].clone(), update.payload["delivery_state"].clone(), update.payload["wechat_exchange_state"].clone()),
        (Some(pid), json!(job_id), json!(null), json!("none"))
    );

    // 库内：尝试行带点击诊断（没有回退、没有弹窗）与固定话术的哈希；会话以平台好友为准落库并标记已招呼
    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.attempt_point.as_deref(), row.detail_json.clone()),
        (COMPLETED, Some(RESULT_VERIFIED), Some("greeting_click"), json!({ "verify": "friend_list", "fallback_click": false, "dialog": "none" }))
    );
    assert_eq!(row.text_hash.as_deref(), Some(sha256_hex(DEFAULT_GREETING_TEXT.as_bytes()).as_str()));
    let stored = conversation(&st, pid, job_id).await.expect("conversation");
    assert_eq!((stored.boss_remote_id.as_deref(), stored.hr_name.as_deref(), stored.greeting_sent_at.is_some()), (Some(BOSS_ID), Some("王女士"), true));
    assert!(chat_rows(&st, pid, job_id).await.is_empty(), "招呼不产生聊天行");
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_some());
    assert_eq!(setting(&st, &greeting_count_key()).await.as_deref(), Some("1"));

    // WebDriver：以已登记实例的 CDP 地址新建一次会话；导航到列表页；两次 Actions 点击 = 岗位卡片 → 「立即沟通」
    // （点前先确认按钮有可点击的坐标，T2 之后才真实点击）；弹窗探测后看页面状态；会话关闭
    let records = f.driver().records();
    let instance = st.browsers.for_project(pid)[0].clone();
    assert_eq!(
        records.new_sessions,
        vec![json!({ "capabilities": { "alwaysMatch": { "goog:chromeOptions": { "debuggerAddress": format!("127.0.0.1:{}", instance.port) } } } })]
    );
    assert_eq!((records.actions, records.deletes), (2, 1));
    assert_eq!(records.navigations, vec![jobs_page()]);
    assert_eq!(
        f.driver().script_names(),
        [
            "detect_page_state",
            "read_page_identity",
            "wait_for_card",
            "scroll_into_view",
            "click_center",
            "wait_for_detail_panel",
            "read_chat_button",
            "click_center",
            "click_center",
            "detect_greeting_dialog",
            "detect_page_state",
        ]
    );
    assert_eq!(click_targets(&records), vec![scripts::job_card_target("e-j1"), json!({ "selector": CHAT_BUTTON }), json!({ "selector": CHAT_BUTTON })]);
    assert_eq!(records.scripts[9].1, vec![json!(3_000u64)]);
    assert!(records.scripts.iter().all(|(name, _)| !scripts::is_write_script(name)), "招呼不执行写脚本");
    assert!(st.browser_lock.holder().is_none(), "结束后浏览器锁已释放");
    // 平台：只有核验请求了一次好友列表；MQTT 从未连接
    assert_eq!((f.boss.hits_for(FRIEND_LIST_PATH), f.boss.hits_for(WT_PATH)), (1, 0));
    assert!(f.mqtt.records().connections.is_empty());

    // 审计：通道 / 尝试点 / text_sha256 / 核验详情，无正文与登录态
    let writes = audit(&st, "platform.write").await;
    assert_eq!(writes.len(), 1);
    assert_eq!((writes[0].result.as_str(), writes[0].target.as_deref()), ("completed", Some(format!("attempt:{}", row.id).as_str())));
    let detail = detail_of(&writes[0]);
    assert_eq!(
        (detail["channel"].as_str(), detail["attempt_point"].as_str(), detail["detail"].clone()),
        (Some("page"), Some("greeting_click"), json!({ "verify": "friend_list", "fallback_click": false, "dialog": "none" }))
    );
    for secret in [DEFAULT_GREETING_TEXT, BOSS_ID, "wt2-from-wt"] {
        assert!(!writes[0].detail_json.as_deref().unwrap().contains(secret), "审计不应包含 {secret}");
    }
}

#[tokio::test]
async fn a_chat_button_that_already_reads_continue_chat_is_already_greeted_without_clicking_it() {
    // 页面上已是「继续沟通」；平台好友列表里有该岗位的会话
    let f = setup_page(vec![(FRIEND_LIST_PATH, vec![hit_page()])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);

    f.driver().override_reply(
        "read_chat_button",
        Reply::Value(json!({ "found": true, "text": "继续沟通", "alreadyGreeted": true, "disabled": true, "clickSelector": null })),
    );
    let (status, body) = greet(&st, pid, job_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    assert_eq!(data["status"], json!("already_greeted"), "{body}");
    let attempt = &data["attempt"];
    assert_eq!(
        (attempt["status"].as_str(), attempt["result"].as_str(), attempt["error_code"].as_str(), attempt["attempt_point"].as_str()),
        (Some("released"), Some("already_greeted"), None, None)
    );
    assert!(data["warnings"].as_array().expect("warnings").iter().any(|w| w == &json!("该岗位已建立会话（页面上已是「继续沟通 / 已沟通」），未重复发送")));
    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.detail_json.clone()),
        (RELEASED, Some(RESULT_ALREADY_GREETED), json!({ "reason": "chat_button_already_greeted" }))
    );
    // 会话以平台好友为准落库并标记已招呼；没有平台写入，所以不扣额度
    let stored = conversation(&st, pid, job_id).await.expect("conversation");
    assert_eq!((stored.boss_remote_id.as_deref(), stored.hr_name.as_deref(), stored.greeting_sent_at.is_some()), (Some(BOSS_ID), Some("王女士"), true));
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none());
    // 只点了岗位卡片；没有第二次 Actions 点击、没有弹窗探测、没有写脚本
    let records = f.driver().records();
    assert_eq!((records.actions, records.deletes), (1, 1));
    assert_eq!(click_targets(&records), vec![scripts::job_card_target("e-j1")]);
    assert!(!f.driver().script_names().contains(&"detect_greeting_dialog".to_owned()));
    assert_eq!(f.boss.hits_for(FRIEND_LIST_PATH), 1);
    assert!(f.mqtt.records().connections.is_empty());
    assert!(st.browser_lock.holder().is_none());
}

#[tokio::test]
async fn a_verify_page_after_the_click_is_rejected_and_trips_both_scopes() {
    let f = setup_page(vec![], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let mut task_rx = st.task_events.subscribe();
    // 第一次 detect_page_state（守卫）健康；点击之后页面落在安全验证页
    f.driver().override_reply("detect_page_state#2", Reply::Value(page_state(VERIFY_URL)));

    let (status, body) = greet(&st, pid, job_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    assert_eq!(data["status"], json!("rejected"), "{body}");
    let attempt = &data["attempt"];
    assert_eq!(
        (attempt["status"].as_str(), attempt["result"].as_str(), attempt["error_code"].as_str(), attempt["attempt_point"].as_str()),
        (Some("completed"), Some("rejected"), Some("PLATFORM_REJECTED"), Some("greeting_click"))
    );
    assert!(
        data["warnings"].as_array().expect("warnings").contains(&json!("平台明确拒绝了这次发送（点击后进入安全验证页），发送通道已暂停，请在设置中确认并解除")),
        "{body}"
    );
    let row = the_attempt(&st, pid).await;
    assert_eq!((row.status.as_str(), row.result.as_deref(), row.detail_json.clone()), (COMPLETED, Some(RESULT_REJECTED), json!({ "reason": "verify_page", "url": VERIFY_URL })));
    // §11.6：验证页熔断 page_write + send；已越过尝试点，额度保留；会话不标记为已招呼
    assert_eq!(
        (setting(&st, "breaker.page_write.reason").await.as_deref(), setting(&st, "breaker.send.reason").await.as_deref()),
        (Some("verify_page"), Some("verify_page"))
    );
    let tripped = [
        common::next_task_event(&mut task_rx, KIND_BREAKER_TRIPPED).await,
        common::next_task_event(&mut task_rx, KIND_BREAKER_TRIPPED).await,
    ];
    assert_eq!(tripped.iter().map(|e| e.payload["scope"].clone()).collect::<Vec<_>>(), [json!("page_write"), json!("send")]);
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_some());
    assert!(conversation(&st, pid, job_id).await.is_none());
    // 点击确实发生了（卡片 + 按钮）；之后不再核验
    let records = f.driver().records();
    assert_eq!(records.actions, 2);
    assert_eq!(f.boss.hits_for(FRIEND_LIST_PATH), 0);
    assert!(f.mqtt.records().connections.is_empty());

    // 熔断打开：之后的招呼预览 503 BREAKER_OPEN，不发票据
    wind_back_throttle(&st, 120).await;
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendGreeting, Some(json!({ "channel": "page" }))).await;
    assert_eq!((status, body["code"].as_str(), body["details"]["scope"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("BREAKER_OPEN"), Some("send")));
    assert_eq!(the_attempt(&st, pid).await.id, row.id, "没有新的尝试行");
}

#[tokio::test]
async fn page_failures_before_the_attempt_point_release_without_clicking_or_tripping() {
    // 岗位卡片：没找到 / 只按「标题 + 公司」文本兜底命中 → 不点任何东西（AC-10-10）
    for (card, reason, message) in [
        (json!({ "found": false, "byText": false, "timeout": true }), "job_card_not_found", "没有找到该岗位"),
        (json!({ "found": true, "byText": true, "timeout": false }), "job_card_not_located_by_id", "无法确认是目标岗位"),
    ] {
        let f = setup_page(vec![], MqttScript::default()).await;
        let st = f.state();
        f.driver().override_reply("wait_for_card", Reply::Value(card));
        let (status, body) = greet(&st, f.project_id, f.job_id).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_GATEWAY, Some("PLATFORM_UNAVAILABLE")), "{body}");
        assert!(body["message"].as_str().unwrap().contains(message), "{body}");
        let row = the_attempt(&st, f.project_id).await;
        assert_eq!(
            (row.status.as_str(), row.result.as_deref(), row.error_code.as_deref(), row.detail_json["reason"].as_str()),
            (RELEASED, None, Some("PLATFORM_UNAVAILABLE"), Some(reason))
        );
        let records = f.driver().records();
        assert_eq!((records.actions, records.deletes), (0, 1));
        assert!(!f.driver().script_names().contains(&"click_center".to_owned()), "不点卡片");
        assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none(), "尝试点之前不扣额度");
        assert!(no_breaker(&st).await);
        assert_eq!(f.boss.hits_for(FRIEND_LIST_PATH), 0, "点前失败不核验");
    }

    // 详情面板没有对齐目标岗位：卡片点过了，但不再读按钮
    let f = setup_page(vec![], MqttScript::default()).await;
    let st = f.state();
    f.driver().override_reply(
        "wait_for_detail_panel",
        Reply::Value(json!({ "ready": true, "timeout": false, "aligned": false, "present": true, "hrefMatch": false, "idMatch": false, "titleMatch": false, "companyMatch": false })),
    );
    let (status, body) = greet(&st, f.project_id, f.job_id).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_GATEWAY, Some("PLATFORM_UNAVAILABLE")), "{body}");
    assert_eq!(the_attempt(&st, f.project_id).await.detail_json, json!({ "reason": "detail_panel_misaligned" }));
    let records = f.driver().records();
    assert_eq!(records.actions, 1);
    assert!(!f.driver().script_names().contains(&"read_chat_button".to_owned()));
    assert!(no_breaker(&st).await);

    // 「立即沟通」：没有按钮 / 不可用 / 无法定位 → 点前 released；按钮从未被点击
    for (button, status, code, reason) in [
        (json!({ "found": false, "text": "" }), StatusCode::BAD_GATEWAY, "PLATFORM_UNAVAILABLE", "chat_button_missing"),
        (
            json!({ "found": true, "text": "查看职位", "alreadyGreeted": true, "disabled": false, "clickSelector": CHAT_BUTTON }),
            StatusCode::BAD_GATEWAY,
            "PLATFORM_UNAVAILABLE",
            "chat_button_text_unknown",
        ),
        (json!({ "found": true, "text": "立即沟通", "disabled": true, "alreadyGreeted": false }), StatusCode::CONFLICT, "ACTION_DISABLED", "chat_button_disabled"),
        (json!({ "found": true, "text": "立即沟通", "disabled": false, "alreadyGreeted": false, "clickSelector": null }), StatusCode::BAD_GATEWAY, "PLATFORM_UNAVAILABLE", "chat_button_no_locator"),
    ] {
        let f = setup_page(vec![], MqttScript::default()).await;
        let st = f.state();
        f.driver().override_reply("read_chat_button", Reply::Value(button));
        let (got, body) = greet(&st, f.project_id, f.job_id).await;
        assert_eq!((got, body["code"].as_str()), (status, Some(code)), "{body}");
        let row = the_attempt(&st, f.project_id).await;
        assert_eq!((row.status.as_str(), row.error_code.as_deref(), row.detail_json["reason"].as_str()), (RELEASED, Some(code), Some(reason)));
        let records = f.driver().records();
        assert_eq!(records.actions, 1, "只点了岗位卡片");
        assert!(click_targets(&records).iter().all(|target| target["selector"].is_null()));
        assert!(no_breaker(&st).await);
    }

    // 导航后落在登录页：COOKIE_EXPIRED，不熔断（ARCH §11.6）
    let f = setup_page(vec![], MqttScript::default()).await;
    let st = f.state();
    f.driver().override_reply("detect_page_state", Reply::Value(page_state(LOGIN_URL)));
    let (status, body) = greet(&st, f.project_id, f.job_id).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("COOKIE_EXPIRED")), "{body}");
    assert_eq!(the_attempt(&st, f.project_id).await.detail_json, json!({ "reason": "logged_out", "url": LOGIN_URL }));
    assert_eq!(f.driver().records().actions, 0);
    assert!(no_breaker(&st).await);

    // 导航后落在安全验证页：VERIFY_PAGE，熔断 page_write + send，零点击
    let f = setup_page(vec![], MqttScript::default()).await;
    let st = f.state();
    f.driver().override_reply("detect_page_state", Reply::Value(page_state(VERIFY_URL)));
    let (status, body) = greet(&st, f.project_id, f.job_id).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("VERIFY_PAGE")), "{body}");
    let row = the_attempt(&st, f.project_id).await;
    assert_eq!((row.status.as_str(), row.detail_json.clone()), (RELEASED, json!({ "reason": "verify_page", "url": VERIFY_URL })));
    assert_eq!(f.driver().records().actions, 0);
    assert_eq!(
        (setting(&st, "breaker.page_write.reason").await.as_deref(), setting(&st, "breaker.send.reason").await.as_deref()),
        (Some("verify_page"), Some("verify_page"))
    );

    // 页面身份与全局绑定不一致：BOSS_ACCOUNT_MISMATCH，熔断主 scope；身份探针在卡片点击之前 → 零点击
    let f = setup_page(vec![], MqttScript::default()).await;
    let st = f.state();
    f.driver().override_reply("read_page_identity", Reply::Value(json!({ "ok": true, "code": 0, "accountId": 7 })));
    let (status, body) = greet(&st, f.project_id, f.job_id).await;
    assert_eq!(
        (status, body["code"].as_str(), body["details"]["bound_account_id"].as_i64(), body["details"]["login_account_id"].as_i64()),
        (StatusCode::CONFLICT, Some("BOSS_ACCOUNT_MISMATCH"), Some(42), Some(7))
    );
    let row = the_attempt(&st, f.project_id).await;
    assert_eq!(row.detail_json, json!({ "bound_account_id": 42, "login_account_id": 7, "reason": "account_mismatch" }));
    assert_eq!(f.driver().records().actions, 0, "账号不一致时零点击");
    assert_eq!(f.driver().script_names(), ["detect_page_state", "read_page_identity"]);
    assert!(breaker_open(&st, Scope::Send).await && !breaker_open(&st, Scope::PageWrite).await);
    assert_eq!(setting(&st, "breaker.send.reason").await.as_deref(), Some("page_identity_mismatch"));

    // 身份探针没拿到结果：本地错误，不熔断
    let f = setup_page(vec![], MqttScript::default()).await;
    let st = f.state();
    f.driver().override_reply("read_page_identity", Reply::Value(json!({ "ok": false, "error": "timeout" })));
    let (status, body) = greet(&st, f.project_id, f.job_id).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_GATEWAY, Some("PLATFORM_UNAVAILABLE")), "{body}");
    assert_eq!(the_attempt(&st, f.project_id).await.detail_json, json!({ "reason": "identity_probe_failed" }));
    assert_eq!(f.driver().records().actions, 0);
    assert!(no_breaker(&st).await);
}

#[tokio::test]
async fn unavailable_chromedriver_and_a_busy_browser_release_before_any_page_io() {
    // 没有可用的 ChromeDriver（测试默认的操作集绝不拉起进程）：附加失败 → 503，released
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let cdp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let cdp_port = cdp.local_addr().unwrap().port();
    drop(cdp);
    st.browsers.register(BrowserInstance::new(cdp_port, 4242, pid, st.cfg.home.join("ws").join(".chrome_profile")));
    let (status, body) = greet(&st, pid, job_id).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("CHROMEDRIVER_UNAVAILABLE")), "{body}");
    let row = the_attempt(&st, pid).await;
    assert_eq!((row.status.as_str(), row.error_code.as_deref(), row.detail_json.clone()), (RELEASED, Some("CHROMEDRIVER_UNAVAILABLE"), json!({ "reason": "attach_failed" })));
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none());
    assert!(no_breaker(&st).await);
    assert!(st.browser_lock.holder().is_none(), "附加失败后浏览器锁已释放");
    drop(f);

    // 浏览器被采集任务占用：预览通过后执行 → 409 BROWSER_BUSY，尝试行 released，不附加
    let f = setup_page(vec![], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendGreeting, Some(json!({ "channel": "page" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = ticket_of(&body);
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
    let collection = st.browser_lock.try_acquire(Owner::new(LockKind::Collection, pid, Some(99), None), &st.task_events).unwrap();
    let (status, body) = execute(&st, pid, job_id, WriteAction::SendGreeting, json!({ "confirmation_id": id, "channel": "page" })).await;
    assert_eq!(
        (status, body["code"].as_str(), body["details"]["holder"]["kind"].as_str()),
        (StatusCode::CONFLICT, Some("BROWSER_BUSY"), Some("collection"))
    );
    let row = the_attempt(&st, pid).await;
    assert_eq!((row.status.as_str(), row.error_code.as_deref(), row.detail_json.clone()), (RELEASED, Some("BROWSER_BUSY"), json!({ "reason": "browser_busy" })));
    assert!(f.driver().records().new_sessions.is_empty(), "没有附加");
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none());
    assert!(no_breaker(&st).await);
    drop(collection);
    assert!(st.browser_lock.holder().is_none());
}

#[tokio::test]
async fn a_lost_webdriver_session_is_rebuilt_once_before_the_attempt_point_only() {
    // 第一次会话在定位卡片时失效：关掉、重建一次，第二次走完整流程
    let f = setup_page(vec![(FRIEND_LIST_PATH, vec![hit_page()])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    f.driver().override_reply("wait_for_card", Reply::Error(404, "invalid session id"));
    let (status, body) = greet(&st, pid, job_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("greeting_verified"), "{body}");
    let records = f.driver().records();
    assert_eq!(records.new_sessions.len(), 2, "会话只重建一次");
    assert_eq!(records.deletes, 2, "失效的会话被关闭，新会话结束时也关闭");
    assert_eq!(records.navigations, vec![jobs_page(), jobs_page()]);
    assert_eq!(records.actions, 2, "重建之后才点击");
    assert!(click_targets(&records).iter().all(|target| target["selector"].is_null() || target["selector"] == CHAT_BUTTON));
    assert_eq!(the_attempt(&st, pid).await.status, COMPLETED);
    drop(f);

    // 重建后的会话再次失效：不再重建，released
    let f = setup_page(vec![], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    f.driver().override_reply("wait_for_card", Reply::Error(404, "invalid session id"));
    f.driver().override_reply("wait_for_card", Reply::Error(404, "invalid session id"));
    let (status, body) = greet(&st, pid, job_id).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_GATEWAY, Some("PLATFORM_UNAVAILABLE")), "{body}");
    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.error_code.as_deref(), row.detail_json.clone()),
        (RELEASED, Some("PLATFORM_UNAVAILABLE"), json!({ "reason": "invalid_session_id" }))
    );
    assert_eq!(f.driver().records().new_sessions.len(), 2, "至多重建一次");
    assert_eq!(f.driver().records().actions, 0);
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none());
    drop(f);

    // 尝试点之后会话失效：不重建、不重试，unverified（待核对），额度保留
    let f = setup_page(vec![], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    f.driver().override_reply("detect_greeting_dialog", Reply::Error(404, "invalid session id"));
    let (status, body) = greet(&st, pid, job_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("unverified"), "{body}");
    assert!(body["data"]["warnings"].as_array().expect("warnings").contains(&json!(WARNING_UNVERIFIED)));
    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.detail_json.clone()),
        (NEEDS_REVIEW, Some(RESULT_UNVERIFIED), json!({ "click": "failed", "error": "PLATFORM_UNAVAILABLE" }))
    );
    assert_eq!(f.driver().records().new_sessions.len(), 1, "尝试点之后不重建会话");
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_some(), "已越过尝试点，额度保留");
    assert!(no_breaker(&st).await);
}

#[tokio::test]
async fn click_outcomes_after_the_attempt_point_are_audited_or_left_for_manual_review() {
    // Actions 被 chromedriver 拒绝 → 回退 DOM click()：核验通过，尝试行审计 fallback_click=true
    let f = setup_page(vec![(FRIEND_LIST_PATH, vec![hit_page()])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    // 第 2 次 Actions = 「立即沟通」（第 1 次是岗位卡片）
    f.driver().override_reply("actions#2", Reply::Error(500, "unknown error"));
    let (status, body) = greet(&st, pid, job_id).await;
    assert_eq!((status, body["data"]["status"].clone()), (StatusCode::OK, json!("greeting_verified")), "{body}");
    let row = the_attempt(&st, pid).await;
    assert_eq!(row.detail_json, json!({ "verify": "friend_list", "fallback_click": true, "dialog": "none" }));
    let records = f.driver().records();
    assert_eq!(records.actions, 2, "被拒绝的那次 Actions 也计入");
    // 回退的 DOM click() 仍限定在同一个元素上
    assert_eq!(
        click_targets(&records),
        vec![scripts::job_card_target("e-j1"), json!({ "selector": CHAT_BUTTON }), json!({ "selector": CHAT_BUTTON }), json!({ "selector": CHAT_BUTTON })]
    );
    assert_eq!(f.driver().script_names().iter().filter(|name| *name == "dom_click").count(), 1);
    assert_eq!(detail_of(&audit(&st, "platform.write").await[0])["detail"]["fallback_click"], json!(true));
    drop(f);

    // 弹出招呼语弹窗：再点一次弹窗里的「发送」（平台默认文本）
    let f = setup_page(vec![(FRIEND_LIST_PATH, vec![hit_page()])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    f.driver().override_reply("detect_greeting_dialog", Reply::Value(json!({ "present": true, "selector": DIALOG_SEND, "candidates": { ".dialog-wrap": 1 } })));
    let (status, body) = greet(&st, pid, job_id).await;
    assert_eq!((status, body["data"]["status"].clone()), (StatusCode::OK, json!("greeting_verified")), "{body}");
    let row = the_attempt(&st, pid).await;
    assert_eq!(row.detail_json, json!({ "verify": "friend_list", "fallback_click": false, "dialog": "clicked" }));
    let records = f.driver().records();
    assert_eq!(records.actions, 3, "卡片 → 立即沟通 → 弹窗发送");
    // click_center / dom_click 的目标依次是：卡片、点前确认、真实点击、弹窗「发送」
    assert_eq!(click_targets(&records)[3], json!({ "selector": DIALOG_SEND }));
    drop(f);

    // 有弹窗但没找到「发送」按钮：没有点弹窗，照常核验
    let f = setup_page(vec![(FRIEND_LIST_PATH, vec![hit_page()])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    f.driver().override_reply("detect_greeting_dialog", Reply::Value(json!({ "present": true, "selector": null, "candidates": { ".dialog-wrap": 1 } })));
    let (status, body) = greet(&st, pid, job_id).await;
    assert_eq!((status, body["data"]["status"].clone()), (StatusCode::OK, json!("greeting_verified")), "{body}");
    assert_eq!(the_attempt(&st, pid).await.detail_json["dialog"], json!("present"));
    assert_eq!(f.driver().records().actions, 2);
    drop(f);

    // 越过尝试点后按钮已没有可点击的坐标：点击没有发出 → unverified，不重试、不熔断
    let f = setup_page(vec![], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    // 第 3 次 click_center = T2 之后的那次（卡片 / 点前确认 / 真实点击）
    f.driver().override_reply("click_center#3", Reply::Value(json!({ "found": false, "how": null, "x": null, "y": null })));
    let (status, body) = greet(&st, pid, job_id).await;
    assert_eq!((status, body["data"]["status"].clone()), (StatusCode::OK, json!("unverified")), "{body}");
    let row = the_attempt(&st, pid).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.attempt_point.as_deref(), row.detail_json.clone()),
        (NEEDS_REVIEW, Some(RESULT_UNVERIFIED), Some("greeting_click"), json!({ "click": "not_performed", "reason": "target_not_found" }))
    );
    assert_eq!(f.driver().records().actions, 1, "只点了岗位卡片");
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_some());
    assert!(no_breaker(&st).await);
    drop(f);

    // 点击已发出但好友列表核验没通过：unverified，核验详情带上点击诊断
    let f = setup_page(vec![(FRIEND_LIST_PATH, vec![friend_page(vec![], false)])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let (status, body) = greet(&st, pid, job_id).await;
    assert_eq!((status, body["data"]["status"].clone()), (StatusCode::OK, json!("unverified")), "{body}");
    assert_eq!(
        the_attempt(&st, pid).await.detail_json,
        json!({ "verify": "friend_list_not_found", "attempts": 3, "fallback_click": false, "dialog": "none" })
    );
    assert_eq!(f.boss.hits_for(FRIEND_LIST_PATH), 3);
    assert!(no_breaker(&st).await);
    drop(f);

    let f = setup_page(vec![(FRIEND_LIST_PATH, vec![json!({ "code": 37 })])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let (status, body) = greet(&st, pid, job_id).await;
    assert_eq!((status, body["data"]["status"].clone()), (StatusCode::OK, json!("unverified")), "{body}");
    let row = the_attempt(&st, pid).await;
    assert_eq!((row.detail_json["verify"].as_str(), row.detail_json["fallback_click"].clone(), row.detail_json["dialog"].clone()), (Some("friend_list_failed"), json!(false), json!("none")));
    assert!(row.detail_json["error"].is_string());
    assert!(no_breaker(&st).await);
}

#[tokio::test]
async fn a_greeting_without_an_encrypt_job_id_never_navigates() {
    let f = setup_page(vec![], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    clear_encrypt_job_id(&st, job_id).await;
    let (status, body) = greet(&st, pid, job_id).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_GATEWAY, Some("PLATFORM_UNAVAILABLE")), "{body}");
    assert_eq!(the_attempt(&st, pid).await.detail_json, json!({ "reason": "no_encrypt_job_id" }));
    let records = f.driver().records();
    assert_eq!((records.actions, records.deletes, records.navigations.len()), (0, 1, 0));
}
