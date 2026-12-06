//! 故障注入矩阵（PRD AC-10-13 / 7 / 15；ARCH §10.2 步骤 6–10、§10.7、§11.6）：在五个尝试点（招呼点击 / 招呼 PUBLISH /
//! 消息点击 / 消息 PUBLISH / 换微信点击）前后逐类注入故障，对每一条断言同一组不变量——
//! 点前失败：尝试行 `released`、节流键原样（预占没有写入，之前的发送时刻不被改写）、零平台写、不换通道、票据已消费；
//! 点后失败：尝试行带尝试点与 `attempted_at`，该动作适用的预占保留（招呼 / 消息保留最小间隔，招呼另保留当日计数，
//! 换微信什么都不占）、恰好一次平台写、不重试、不换通道，除平台明确拒绝外不熔断；
//! 进程在任一尝试点后崩溃 → 启动对账转待人工核对，预占保留、零平台请求，补录「未发送」逐条关闭。
//! 每类故障的细节（脚本顺序、弹层、回退点击、错误文案）在对应通道的用例里；这里只看跨通道的一致性。
//! WebDriver 只连进程内 mock，平台只连 BOSS / MQTT mock，不碰任何 Chrome。

mod common;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::{Method, StatusCode};
use bossagent_backend::messaging::execute::WARNING_UNVERIFIED;
use bossagent_backend::messaging::{reconcile, Channel, WriteAction, AUDIT_ATTEMPT_RESOLVE, AUDIT_PLATFORM_WRITE};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::attempts::{
    AttemptRow, COMPLETED, NEEDS_REVIEW, RELEASED, RESULT_NOT_SENT, RESULT_REJECTED, RESULT_UNVERIFIED,
};
use bossagent_backend::storage::repos::conversations::{NOT_SENT, REJECTED, UNVERIFIED, WECHAT_FAILED, WECHAT_NONE};
use bossagent_backend::tasks::events::{KIND_BREAKER_TRIPPED, TaskEnvelope};
use bossagent_backend::zhipin::breaker::Scope;
use bossagent_backend::zhipin::history::{FRIEND_LIST_PATH, HISTORY_PATH};
use bossagent_backend::zhipin::throttle::KEY_LAST_SEND_TS;
use bossagent_backend::zhipin::user::WT_PATH;
use common::boss_mock;
use common::mcp::rest;
use common::mqtt_mock::{MqttScript, PublishBehavior};
use common::webdriver_mock::{Records, Reply};
use common::writes::{
    approve, attempt_any, attempts, audit, breaker_open, chat_rows, conversation, execute, friend, friend_page, friend_pages, greeting_count_key,
    history, item, preview, seed_attempt, setting, setup_page, ticket_of, wind_back_throttle, Fixture, Seed, SeedSpec, ACCOUNT_ID, BOSS_ID,
    HR_UID, T0,
};
use serde_json::{json, Value};
use tokio::sync::broadcast;

const TEXT: &str = "您好，请问这个岗位的团队目前有几位 Rust 工程师？";
const VERIFY_URL: &str = "https://www.zhipin.com/passport/zp/verify?seed=1";
const NO_BREAKERS: &[Scope] = &[];
const BOTH_SCOPES: &[Scope] = &[Scope::PageWrite, Scope::Send];
const SEND_ONLY: &[Scope] = &[Scope::Send];
const PAGE_WRITE_ONLY: &[Scope] = &[Scope::PageWrite];

// ---------------------------------------------------------------------------
// 用例表
// ---------------------------------------------------------------------------

/// 一次故障注入：装配、注入与预期。
struct Case {
    name: &'static str,
    action: WriteAction,
    channel: Channel,
    /// 越过尝试点之后才失败（决定对尝试行与预占的断言）。
    crossed: bool,
    scripts: Vec<(&'static str, Vec<Value>)>,
    mqtt: MqttScript,
    inject: Option<fn(&Fixture)>,
    /// execute 的 HTTP 状态与错误码（点前失败即原错误；点后一律 200）。
    status: StatusCode,
    error: Option<&'static str>,
    /// 点后的结论（`data.status`）。
    outcome: Option<&'static str>,
    /// 这次失败要熔断的 scope。
    breakers: &'static [Scope],
    /// 尝试行详情里必须相等的键。
    detail: Value,
    /// WebDriver Actions 点击次数（点前定位时的点击 + 尝试点之后那一次）与写脚本执行次数。
    actions: usize,
    write_scripts: usize,
    /// 换微信：会话行的 `wechat_exchange_state`。
    wechat: Option<&'static str>,
}

/// 点前失败的用例缺省：错误待定、零平台写。
fn before(name: &'static str, action: WriteAction, channel: Channel) -> Case {
    Case {
        name,
        action,
        channel,
        crossed: false,
        scripts: default_scripts(action, channel),
        mqtt: MqttScript::default(),
        inject: None,
        status: StatusCode::OK,
        error: None,
        outcome: None,
        breakers: NO_BREAKERS,
        detail: json!({}),
        actions: 0,
        write_scripts: 0,
        wechat: (action == WriteAction::ExchangeWechat).then_some(WECHAT_NONE),
    }
}

/// 点后失败的用例缺省：待核对、不熔断。
fn after(name: &'static str, action: WriteAction, channel: Channel) -> Case {
    Case {
        crossed: true,
        outcome: Some("unverified"),
        error: None,
        // 页面通道：点前定位的那一次点击 + 尝试点之后的那一次（消息的写脚本不是 Actions 点击）；MQTT 不碰浏览器
        actions: if channel == Channel::Mqtt { 0 } else { usize::from(action != WriteAction::SendMessage) + 1 },
        write_scripts: usize::from(action == WriteAction::SendMessage && channel == Channel::Page),
        // 换微信的终态落在会话行：点后无法判定 → unverified
        wechat: if action == WriteAction::ExchangeWechat { Some(UNVERIFIED) } else { None },
        ..before(name, action, channel)
    }
}

/// 平台拒绝的用例：`completed + rejected` 并熔断；换微信的会话行记 `failed`。
fn rejected(mut case: Case, breakers: &'static [Scope]) -> Case {
    case.outcome = Some("rejected");
    case.error = Some("PLATFORM_REJECTED");
    case.breakers = breakers;
    if case.action == WriteAction::ExchangeWechat {
        case.wechat = Some(WECHAT_FAILED);
    }
    case
}

/// 按动作给出「一路健康」的 wapi 剧本：好友列表恒命中（招呼的 MQTT 点前检查除外——那一页必须没有会话）。
fn default_scripts(action: WriteAction, channel: Channel) -> Vec<(&'static str, Vec<Value>)> {
    match (action, channel) {
        (WriteAction::SendGreeting, Channel::Mqtt) => vec![(FRIEND_LIST_PATH, vec![friend_page(vec![], false)])],
        (WriteAction::SendMessage, _) => {
            vec![(FRIEND_LIST_PATH, friend_pages(10, hit_page())), (HISTORY_PATH, vec![history(vec![]), history(vec![]), echo(TEXT)])]
        }
        _ => vec![(FRIEND_LIST_PATH, friend_pages(10, hit_page()))],
    }
}

fn hit_page() -> Value {
    friend_page(vec![friend("e-j1", BOSS_ID)], false)
}

fn echo(text: &str) -> Value {
    history(vec![item(ACCOUNT_ID, HR_UID, json!({ "text": text, "time": T0 }))])
}

/// `detect_page_state` 的返回值（健康页 / 安全验证页）。
fn page_state(url: &str) -> Value {
    json!({ "url": url, "loggedIn": true, "verifyPage": url.contains("/passport/zp/verify"), "loginForm": false, "bodyLength": 150_000, "title": "BOSS直聘" })
}

fn exchange_state(fields: Value) -> Value {
    let mut value = json!({
        "cards": 0, "cardsReadable": true, "button_present": true, "button_enabled": true, "button_text": "换微信", "button_selector": ".btn-wechat",
        "clickSelector": "[data-bossagent-exchange=\"1\"]", "scopeSelector": ".chat-conversation",
    });
    for (key, field) in fields.as_object().expect("object fields") {
        value[key] = field.clone();
    }
    value
}

// 注入：都是 WebDriver mock 的一次性覆盖或实例登记的增删，绝不触碰真实浏览器
fn verify_page_from_the_start(f: &Fixture) {
    f.driver().override_reply("detect_page_state", Reply::Value(page_state(VERIFY_URL)));
}

fn verify_page_after_the_click(f: &Fixture) {
    // `detect_page_state` 第 1 次是点前的页面守卫，第 2 次在点击 / 发送之后
    f.driver().override_reply("detect_page_state#2", Reply::Value(page_state(VERIFY_URL)));
}

fn another_account_in_the_browser(f: &Fixture) {
    f.driver().set_identity_account(7);
}

fn chat_button_disabled(f: &Fixture) {
    f.driver().override_reply("read_chat_button", Reply::Value(json!({ "found": true, "text": "立即沟通", "disabled": true, "clickSelector": null })));
}

fn exchange_button_disabled(f: &Fixture) {
    f.driver().override_reply("read_exchange_state", Reply::Value(exchange_state(json!({ "button_enabled": false }))));
}

/// 点前定位用掉了 `click_center` 的第 1（岗位卡片 / 会话列表项）与第 2 次（确认按钮有坐标）；第 3 次才是尝试点之后的那次点击，
/// 这一次没有坐标 → 点击不发出。
fn click_target_without_coordinates(f: &Fixture) {
    f.driver().override_reply(
        "click_center#3",
        Reply::Value(json!({ "found": true, "visible": true, "inViewport": true, "occluded": false, "x": null, "y": null })),
    );
}

fn write_script_cannot_send(f: &Fixture) {
    f.driver().override_reply("type_and_send_chat", Reply::Value(json!({ "sent": false, "reason": "send_button_missing" })));
}

fn chromedriver_cannot_attach(f: &Fixture) {
    f.driver().override_reply("new_session", Reply::Error(500, "session not created"));
}

fn no_registered_browser(f: &Fixture) {
    f.state().browsers.remove_project(f.project_id);
}

// ---------------------------------------------------------------------------
// 断言小工具
// ---------------------------------------------------------------------------

/// 预览 → 批准 → 执行，返回 execute 响应；execute 重传与预览相同的参数。
async fn drive(st: &AppState, pid: i64, job_id: i64, action: WriteAction, channel: Channel) -> (StatusCode, Value) {
    let body = match action {
        WriteAction::SendGreeting => Some(json!({ "channel": channel.as_str() })),
        WriteAction::SendMessage => Some(json!({ "channel": channel.as_str(), "text": TEXT })),
        WriteAction::ExchangeWechat => None,
    };
    let (status, previewed) = preview(st, pid, job_id, action, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{previewed}");
    let id = ticket_of(&previewed);
    assert_eq!(approve(st, &id).await.0, StatusCode::OK);
    let replay = replay_body(&id, body);
    let executed = execute(st, pid, job_id, action, replay.clone()).await;
    // 票据一次性：同一参数再执行一次 → 410，且不会多出尝试行
    assert_eq!(execute(st, pid, job_id, action, replay).await.0, StatusCode::GONE, "票据重放");
    executed
}

/// execute 的请求体：票据 id + 预览时的规范化参数。
fn replay_body(id: &str, body: Option<Value>) -> Value {
    let mut replay = json!({ "confirmation_id": id });
    if let Some(body) = &body {
        for key in ["channel", "text"] {
            if let Some(value) = body.get(key) {
                replay[key] = value.clone();
            }
        }
    }
    replay
}

async fn the_attempt(st: &AppState, pid: i64) -> AttemptRow {
    let mut rows = attempts(st, pid).await;
    assert_eq!(rows.len(), 1, "恰好一条尝试行");
    rows.remove(0)
}

fn write_scripts(records: &Records) -> usize {
    records.scripts.iter().filter(|(name, _)| bossagent_backend::browser::scripts::is_write_script(name)).count()
}

/// 目前收到的 `breaker.tripped` 的 scope（熔断在 execute 返回前就已写入总线）。
async fn tripped_scopes(rx: &mut broadcast::Receiver<TaskEnvelope>) -> Vec<String> {
    tokio::time::sleep(Duration::from_millis(30)).await;
    let mut scopes = Vec::new();
    while let Ok(env) = rx.try_recv() {
        if env.kind == KIND_BREAKER_TRIPPED {
            scopes.push(env.payload["scope"].as_str().unwrap_or_default().to_owned());
        }
    }
    scopes.sort();
    scopes
}

async fn assert_breakers(st: &AppState, case: &Case, rx: &mut broadcast::Receiver<TaskEnvelope>) {
    let open = |scope: Scope| case.breakers.contains(&scope);
    assert_eq!((breaker_open(st, Scope::Send).await, breaker_open(st, Scope::PageWrite).await), (open(Scope::Send), open(Scope::PageWrite)), "{}", case.name);
    let mut expected: Vec<String> = case.breakers.iter().map(|scope| scope.as_str().to_owned()).collect();
    expected.sort();
    assert_eq!(tripped_scopes(rx).await, expected, "{}：每个 scope 只发一次 breaker.tripped", case.name);
}

async fn assert_detail(case: &Case, detail: &Value) {
    for (key, value) in case.detail.as_object().expect("object details") {
        assert_eq!(detail[key], *value, "{}：detail_json.{key}", case.name);
    }
}

async fn review_count(st: &AppState, pid: i64) -> usize {
    let (status, body) = rest(st, Method::GET, &format!("/api/attempts?project_id={pid}&status=needs_manual_review"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"]["items"].as_array().expect("items").len()
}

/// 之后再来一条招呼：该动作保住的预占仍然拦得住（429，而不是把额度退回去）。
async fn assert_next_greeting_throttled(st: &AppState, pid: i64, job_id: i64, name: &str) {
    let (status, body) = preview(st, pid, job_id, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("THROTTLED")), "{name}：{body}");
}

// ---------------------------------------------------------------------------
// 用例
// ---------------------------------------------------------------------------

#[tokio::test]
async fn failures_before_the_attempt_point_release_the_reservation_and_never_write_to_the_platform() {
    let cases = [
        Case {
            inject: Some(verify_page_from_the_start),
            status: StatusCode::CONFLICT,
            error: Some("VERIFY_PAGE"),
            breakers: BOTH_SCOPES,
            detail: json!({ "reason": "verify_page" }),
            ..before("招呼（页面）：点前落在验证页", WriteAction::SendGreeting, Channel::Page)
        },
        Case {
            inject: Some(another_account_in_the_browser),
            status: StatusCode::CONFLICT,
            error: Some("BOSS_ACCOUNT_MISMATCH"),
            breakers: SEND_ONLY,
            detail: json!({ "bound_account_id": 42, "login_account_id": 7, "reason": "account_mismatch" }),
            ..before("招呼（页面）：浏览器里是另一个账号", WriteAction::SendGreeting, Channel::Page)
        },
        Case {
            inject: Some(chat_button_disabled),
            status: StatusCode::CONFLICT,
            error: Some("ACTION_DISABLED"),
            detail: json!({ "reason": "chat_button_disabled" }),
            actions: 1,
            ..before("招呼（页面）：「立即沟通」不可用", WriteAction::SendGreeting, Channel::Page)
        },
        Case {
            mqtt: MqttScript { connack_rc: vec![5], ..MqttScript::default() },
            status: StatusCode::BAD_GATEWAY,
            error: Some("PLATFORM_UNAVAILABLE"),
            detail: json!({ "reason": "mqtt_connect_failed" }),
            ..before("招呼（MQTT）：CONNACK 被拒", WriteAction::SendGreeting, Channel::Mqtt)
        },
        Case {
            inject: Some(verify_page_from_the_start),
            status: StatusCode::CONFLICT,
            error: Some("VERIFY_PAGE"),
            breakers: BOTH_SCOPES,
            detail: json!({ "reason": "verify_page" }),
            ..before("消息（页面）：点前落在验证页", WriteAction::SendMessage, Channel::Page)
        },
        Case {
            inject: Some(chromedriver_cannot_attach),
            status: StatusCode::SERVICE_UNAVAILABLE,
            error: Some("CHROMEDRIVER_UNAVAILABLE"),
            detail: json!({ "reason": "attach_failed" }),
            ..before("消息（页面）：ChromeDriver 附加不上已登录的 Chrome", WriteAction::SendMessage, Channel::Page)
        },
        Case {
            mqtt: MqttScript { connack_rc: vec![5], ..MqttScript::default() },
            status: StatusCode::BAD_GATEWAY,
            error: Some("PLATFORM_UNAVAILABLE"),
            detail: json!({ "reason": "mqtt_connect_failed" }),
            ..before("消息（MQTT）：CONNACK 被拒", WriteAction::SendMessage, Channel::Mqtt)
        },
        Case {
            inject: Some(exchange_button_disabled),
            status: StatusCode::CONFLICT,
            error: Some("ACTION_DISABLED"),
            detail: json!({ "reason": "exchange_button_disabled" }),
            actions: 1,
            wechat: Some(WECHAT_FAILED),
            ..before("换微信：「换微信」按钮不可用", WriteAction::ExchangeWechat, Channel::Page)
        },
        Case {
            inject: Some(verify_page_from_the_start),
            status: StatusCode::CONFLICT,
            error: Some("VERIFY_PAGE"),
            breakers: PAGE_WRITE_ONLY,
            detail: json!({ "reason": "verify_page" }),
            ..before("换微信：点前落在验证页", WriteAction::ExchangeWechat, Channel::Page)
        },
        Case {
            inject: Some(no_registered_browser),
            status: StatusCode::CONFLICT,
            error: Some("LOGIN_REQUIRED"),
            detail: json!({ "reason": "no_browser_instance" }),
            ..before("换微信：没有已登记的已登录 Chrome", WriteAction::ExchangeWechat, Channel::Page)
        },
    ];

    for case in &cases {
        let f = setup_page(case.scripts.clone(), case.mqtt.clone()).await;
        let st = f.state();
        let (pid, job_id) = (f.project_id, f.job_id);
        if let Some(inject) = case.inject {
            inject(&f);
        }
        // 之前的发送：间隔已过（120 s 前）、当日已招呼 3 次——点前失败不得改写这两项
        wind_back_throttle(&st, 120).await;
        boss_mock::set_setting(&st, &greeting_count_key(), "3").await;
        let before_keys = (setting(&st, KEY_LAST_SEND_TS).await, setting(&st, &greeting_count_key()).await);
        let mut task_rx = st.task_events.subscribe();
        let user_info = f.boss.hits();

        let (status, body) = drive(&st, pid, job_id, case.action, case.channel).await;
        assert_eq!(status, case.status, "{}：{body}", case.name);
        assert_eq!(body["code"].as_str(), case.error, "{}：{body}", case.name);
        assert_eq!(body["data"], json!(null), "{}：点前失败不返回结论", case.name);

        // 尝试行：released、没有尝试点、错误码即拒绝原因
        let row = the_attempt(&st, pid).await;
        assert_eq!((row.status.as_str(), row.result.as_deref(), row.error_code.as_deref()), (RELEASED, None, case.error), "{}", case.name);
        assert!(!case.crossed && row.attempt_point.is_none() && row.attempted_at.is_none(), "{}：没有越过尝试点", case.name);
        assert_detail(case, &row.detail_json).await;

        // 预占没有写入：之前的发送时刻与当日计数原样
        assert_eq!((setting(&st, KEY_LAST_SEND_TS).await, setting(&st, &greeting_count_key()).await), before_keys, "{}", case.name);

        // 零平台写：点前定位之后没有再点，没有写脚本，MQTT 没有 PUBLISH；也没有换到另一条通道
        let records = f.driver().records();
        assert_eq!((records.actions, write_scripts(&records)), (case.actions, 0), "{}：Actions 点击 / 写脚本", case.name);
        assert!(f.mqtt.records().publishes.is_empty(), "{}", case.name);
        if case.channel == Channel::Mqtt {
            assert!(records.new_sessions.is_empty(), "{}：MQTT 失败不去动浏览器", case.name);
        } else {
            assert!(f.mqtt.records().connections.is_empty(), "{}：页面失败不去连 MQTT", case.name);
            assert_eq!(f.boss.hits_for(WT_PATH), 0, "{}", case.name);
        }
        if let Some(wechat) = case.wechat {
            assert_eq!(conversation(&st, pid, job_id).await.expect("会话行").wechat_exchange_state, wechat, "{}", case.name);
        }
        // 账号只在预览与执行的终检各核对一次
        assert_eq!(f.boss.hits() - user_info, 2, "{}", case.name);

        // 熔断恰好是列出的 scope；没有第二条尝试行；浏览器锁与执行器都已释放
        assert_breakers(&st, case, &mut task_rx).await;
        assert_eq!(attempts(&st, pid).await.len(), 1, "{}", case.name);
        assert_eq!(audit(&st, AUDIT_PLATFORM_WRITE).await.len(), 1, "{}", case.name);
        assert!(st.browser_lock.holder().is_none() && st.executor.active().is_none(), "{}", case.name);
    }
}

#[tokio::test]
async fn failures_after_the_attempt_point_keep_the_reservation_and_never_retry_or_switch_channel() {
    let cases = [
        rejected(
            Case { inject: Some(verify_page_after_the_click), detail: json!({ "reason": "verify_page" }), ..after("招呼（页面）：点击后落在验证页", WriteAction::SendGreeting, Channel::Page) },
            BOTH_SCOPES,
        ),
        Case {
            inject: Some(click_target_without_coordinates),
            detail: json!({ "click": "not_performed", "reason": "invalid_coordinates" }),
            actions: 1,
            ..after("招呼（页面）：点击没有发出", WriteAction::SendGreeting, Channel::Page)
        },
        Case {
            scripts: vec![(FRIEND_LIST_PATH, vec![json!({ "code": 37 })])],
            detail: json!({ "verify": "friend_list_failed" }),
            ..after("招呼（页面）：核验时好友列表被拒", WriteAction::SendGreeting, Channel::Page)
        },
        Case {
            mqtt: MqttScript { on_publish: vec![PublishBehavior::Hang], ..MqttScript::default() },
            detail: json!({ "verify": "publish_unknown", "reason": "no_puback" }),
            ..after("招呼（MQTT）：PUBACK 迟迟不来", WriteAction::SendGreeting, Channel::Mqtt)
        },
        rejected(
            Case {
                mqtt: MqttScript { on_publish: vec![PublishBehavior::RejectDownstream(37)], ..MqttScript::default() },
                detail: json!({ "code": 37 }),
                ..after("招呼（MQTT）：下行明确拒绝码 37", WriteAction::SendGreeting, Channel::Mqtt)
            },
            SEND_ONLY,
        ),
        Case {
            detail: json!({ "verify": "friend_list_not_found", "attempts": 3 }),
            ..after("招呼（MQTT）：好友列表里始终没有出现", WriteAction::SendGreeting, Channel::Mqtt)
        },
        Case {
            inject: Some(write_script_cannot_send),
            detail: json!({ "click": "not_performed", "reason": "send_button_missing" }),
            ..after("消息（页面）：写脚本没有点出「发送」", WriteAction::SendMessage, Channel::Page)
        },
        Case {
            scripts: vec![(FRIEND_LIST_PATH, friend_pages(10, hit_page()))],
            detail: json!({ "verify": "history_not_found", "attempts": 3 }),
            ..after("消息（页面）：平台历史里核验不到", WriteAction::SendMessage, Channel::Page)
        },
        rejected(
            Case { inject: Some(verify_page_after_the_click), detail: json!({ "reason": "verify_page" }), ..after("消息（页面）：发送后落在验证页", WriteAction::SendMessage, Channel::Page) },
            BOTH_SCOPES,
        ),
        Case {
            mqtt: MqttScript { on_publish: vec![PublishBehavior::Hang], ..MqttScript::default() },
            detail: json!({ "verify": "publish_unknown", "reason": "no_puback" }),
            ..after("消息（MQTT）：PUBACK 迟迟不来", WriteAction::SendMessage, Channel::Mqtt)
        },
        rejected(
            Case {
                mqtt: MqttScript { on_publish: vec![PublishBehavior::RejectDownstream(37)], ..MqttScript::default() },
                detail: json!({ "code": 37 }),
                ..after("消息（MQTT）：下行明确拒绝码 37", WriteAction::SendMessage, Channel::Mqtt)
            },
            SEND_ONLY,
        ),
        Case {
            detail: json!({ "verify": "exchange_cards_not_increased", "before": 0, "after": 0 }),
            ..after("换微信：交换卡片没有出现", WriteAction::ExchangeWechat, Channel::Page)
        },
        Case {
            inject: Some(click_target_without_coordinates),
            detail: json!({ "click": "not_performed", "reason": "invalid_coordinates" }),
            actions: 1,
            ..after("换微信：点击没有发出", WriteAction::ExchangeWechat, Channel::Page)
        },
        rejected(
            Case { inject: Some(verify_page_after_the_click), detail: json!({ "reason": "verify_page" }), ..after("换微信：点击后落在验证页", WriteAction::ExchangeWechat, Channel::Page) },
            PAGE_WRITE_ONLY,
        ),
    ];

    for case in &cases {
        let f = setup_page(case.scripts.clone(), case.mqtt.clone()).await;
        let st = f.state();
        let (pid, job_id, j5) = (f.project_id, f.job_id, f.ids["j5"]);
        if let Some(inject) = case.inject {
            inject(&f);
        }
        // 当日已招呼 3 次：招呼在尝试点再占一个，消息与换微信不动它
        boss_mock::set_setting(&st, &greeting_count_key(), "3").await;
        let mut task_rx = st.task_events.subscribe();

        let (status, body) = drive(&st, pid, job_id, case.action, case.channel).await;
        assert_eq!(status, StatusCode::OK, "{}：{body}", case.name);
        assert_eq!(body["data"]["status"], json!(case.outcome), "{}：{body}", case.name);
        let review = case.outcome == Some("unverified");
        assert_eq!(body["data"]["warnings"].as_array().is_some_and(|w| w.contains(&json!(WARNING_UNVERIFIED))), review, "{}", case.name);

        // 尝试行：越过尝试点的记录完整；点后无法判定 → 待核对，平台明确拒绝 → completed + rejected
        let row = the_attempt(&st, pid).await;
        let point = case.action.attempt_point(case.channel).as_str();
        assert_eq!(
            (row.status.as_str(), row.result.as_deref(), row.error_code.as_deref(), row.attempt_point.as_deref(), row.attempted_at.is_some()),
            (
                if review { NEEDS_REVIEW } else { COMPLETED },
                Some(if review { RESULT_UNVERIFIED } else { RESULT_REJECTED }),
                case.error,
                Some(point),
                case.crossed
            ),
            "{}",
            case.name
        );
        assert_eq!(body["data"]["attempt"]["id"], json!(row.id), "{}", case.name);
        assert_detail(case, &row.detail_json).await;

        // 该动作适用的预占保留：招呼 / 消息保住最小间隔，招呼另占一个当日计数，换微信什么都不占
        let (last_send, count) = (setting(&st, KEY_LAST_SEND_TS).await, setting(&st, &greeting_count_key()).await);
        match case.action {
            WriteAction::SendGreeting => assert_eq!((last_send.is_some(), count.as_deref()), (true, Some("4")), "{}", case.name),
            WriteAction::SendMessage => assert_eq!((last_send.is_some(), count.as_deref()), (true, Some("3")), "{}", case.name),
            WriteAction::ExchangeWechat => assert_eq!((last_send, count.as_deref()), (None, Some("3")), "{}", case.name),
        }
        if case.action != WriteAction::ExchangeWechat {
            assert_next_greeting_throttled(&st, pid, j5, case.name).await;
        }
        if let Some(wechat) = case.wechat {
            assert_eq!(conversation(&st, pid, job_id).await.expect("会话行").wechat_exchange_state, wechat, "{}", case.name);
        }

        // 恰好一次平台写，不重试；也没有换到另一条通道
        let records = f.driver().records();
        assert_eq!((records.actions, write_scripts(&records)), (case.actions, case.write_scripts), "{}：Actions 点击 / 写脚本", case.name);
        assert_eq!(f.mqtt.records().publishes.len(), usize::from(case.channel == Channel::Mqtt), "{}：PUBLISH 次数", case.name);
        if case.channel == Channel::Mqtt {
            assert!(records.new_sessions.is_empty(), "{}：MQTT 失败不去动浏览器", case.name);
        } else {
            assert!(f.mqtt.records().connections.is_empty(), "{}：页面失败不去连 MQTT", case.name);
        }
        if case.action == WriteAction::SendMessage {
            let chats = chat_rows(&st, pid, job_id).await;
            assert_eq!((chats.len(), chats[0].delivery_state.as_str()), (1, if review { UNVERIFIED } else { REJECTED }), "{}：外发行随结论推进", case.name);
        }

        // 待核对进列表；熔断恰好是列出的 scope；自始至终只有这一条尝试、这一条审计
        assert_eq!(review_count(&st, pid).await, usize::from(review), "{}", case.name);
        assert_breakers(&st, case, &mut task_rx).await;
        assert_eq!(attempts(&st, pid).await.len(), 1, "{}", case.name);
        let writes = audit(&st, AUDIT_PLATFORM_WRITE).await;
        assert_eq!((writes.len(), writes[0].result.as_str()), (1, row.status.as_str()), "{}", case.name);
        assert!(st.browser_lock.holder().is_none() && st.executor.active().is_none(), "{}", case.name);
    }
}

#[tokio::test]
async fn a_crash_right_after_any_attempt_point_ends_in_manual_review_with_the_reservation_kept() {
    let f = setup_page(vec![(FRIEND_LIST_PATH, friend_pages(10, hit_page()))], MqttScript::default()).await;
    let st = f.state();
    let (pid, ids) = (f.project_id, &f.ids);
    let attempted_ts = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs() as i64 - 30;

    // 进程在五个尝试点之后、终态之前崩溃：各留一条 `attempted`（两条消息带外发 pending 行，换微信有会话行）
    let points = [
        (WriteAction::SendGreeting, Channel::Page, ids["j1"], false),
        (WriteAction::SendGreeting, Channel::Mqtt, ids["j2"], false),
        (WriteAction::SendMessage, Channel::Page, ids["j3"], true),
        (WriteAction::SendMessage, Channel::Mqtt, ids["j4"], true),
        (WriteAction::ExchangeWechat, Channel::Page, ids["j5"], true),
    ];
    let mut seeded = Vec::new();
    for (action, channel, job_id, has_conversation) in points {
        let spec = SeedSpec {
            project_id: pid,
            job_id,
            action,
            seed: Seed::Attempted { throttle_ts: Some(attempted_ts) },
            conversation: has_conversation,
            pending_message: action == WriteAction::SendMessage,
        };
        let id = seed_attempt(&st, spec).await;
        // 装配只落 MQTT 的尝试点名；页面通道的三个尝试点按真实写法补上
        let point = action.attempt_point(channel).as_str();
        st.db
            .with_conn(move |c| {
                c.execute("UPDATE platform_write_attempts SET attempt_point = ?1 WHERE id = ?2", rusqlite::params![point, id])?;
                Ok(())
            })
            .await
            .expect("set attempt point");
        seeded.push((id, point, action, job_id));
    }
    let keys_before = (setting(&st, KEY_LAST_SEND_TS).await, setting(&st, &greeting_count_key()).await);
    // 装配的预占不累加（每条都按「此前 0 次」落键），这里只要求两把键确实已被越过尝试点的招呼占住
    assert_eq!((keys_before.0.is_some(), keys_before.1.as_deref()), (true, Some("1")), "越过尝试点的招呼占住间隔与当日计数");

    // 启动对账：全部转待人工核对 + unverified，尝试点与预占原样，不发任何平台请求
    assert_eq!(reconcile::startup(&st).await.unwrap(), 5);
    for (id, point, action, job_id) in &seeded {
        let row = attempt_any(&st, *id).await;
        assert_eq!(
            (row.status.as_str(), row.result.as_deref(), row.error_code.as_deref(), row.attempt_point.as_deref(), row.detail_json["reason"].as_str()),
            (NEEDS_REVIEW, Some(RESULT_UNVERIFIED), Some("PROCESS_RESTARTED"), Some(*point), Some("attempted_unfinished"))
        );
        assert!(row.finished_at.is_some() && row.attempted_at.is_some(), "对账写入终态时间");
        if *action == WriteAction::SendMessage {
            assert_eq!(chat_rows(&st, pid, *job_id).await[0].delivery_state, UNVERIFIED, "崩溃前写下的外发行推进为 unverified");
        }
    }
    assert_eq!((setting(&st, KEY_LAST_SEND_TS).await, setting(&st, &greeting_count_key()).await), keys_before, "对账不改写节流键");
    assert_eq!(review_count(&st, pid).await, 5);
    assert_eq!((f.boss.hits(), f.mqtt.records().connections.len(), f.driver().records().new_sessions.len()), (0, 0, 0));
    // 崩溃前越过的那条招呼仍然拦得住新的招呼
    assert_next_greeting_throttled(&st, pid, ids["j6"], "对账之后").await;

    // 用户逐条核对为「未发送」：五条都关闭为 completed + not_sent，外发行随之推进；换微信可以重新发起
    for (id, _, action, job_id) in &seeded {
        let (status, body) = rest(&st, Method::POST, &format!("/api/attempts/{id}/resolve?project_id={pid}"), Some(&json!({ "result": "not_sent" }))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"]["result"], json!("not_sent"));
        let row = attempt_any(&st, *id).await;
        assert_eq!((row.status.as_str(), row.result.as_deref(), row.detail_json["resolved"].as_str()), (COMPLETED, Some(RESULT_NOT_SENT), Some("not_sent")));
        if *action == WriteAction::SendMessage {
            assert_eq!(chat_rows(&st, pid, *job_id).await[0].delivery_state, NOT_SENT);
        }
    }
    assert_eq!(conversation(&st, pid, ids["j5"]).await.expect("会话行").wechat_exchange_state, WECHAT_NONE);
    let (status, body) = preview(&st, pid, ids["j5"], WriteAction::ExchangeWechat, None).await;
    assert_eq!(status, StatusCode::OK, "补录「未发送」之后可以重新发起换微信：{body}");
    assert_eq!(review_count(&st, pid).await, 0);
    assert_eq!(audit(&st, AUDIT_ATTEMPT_RESOLVE).await.len(), 5);
    assert!(!breaker_open(&st, Scope::Send).await && !breaker_open(&st, Scope::PageWrite).await);
}
