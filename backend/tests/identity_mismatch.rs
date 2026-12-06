//! 账号一致性（PRD F-10-05、F-09-07、AC-10-15 / 22；ARCH §11.6）：平台写只对「当前方向绑定的账号」执行——
//! ① 页面身份探针与绑定不一致：三种页面动作都在第一次点击之前 `released` + `BOSS_ACCOUNT_MISMATCH`，只熔断该动作的主 scope；
//!    探针没有拿到结果：本地错误，不熔断（招呼 / 换微信的细节另见 greeting_page.rs / wechat_page.rs）；
//! ② 熔断是全局的：一个方向里熔断之后，所有方向的预览在核对账号、占用浏览器之前就被拦下（PRD：熔断期间禁止所有发送）；
//! ③ 登录态按方向隔离：方向没有自己的 Cookie 桶时三个动作都是 `COOKIE_NOT_READY`，不借用别的方向的登录态；
//! ④ 执行时账号核对没有完成（getUserInfo 重试后仍失败）：票据已消费、没有尝试行、零平台 I/O、不熔断。
//! 全部页面交互只打进程内 WebDriver mock，平台只打 BOSS / MQTT mock。

mod common;

use axum::http::StatusCode;
use bossagent_backend::messaging::WriteAction;
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::attempts::RELEASED;
use bossagent_backend::storage::repos::conversations::WECHAT_NONE;
use bossagent_backend::util::now_iso;
use bossagent_backend::zhipin::breaker::Scope;
use bossagent_backend::zhipin::cookies::CookieBucket;
use bossagent_backend::zhipin::history::{FRIEND_LIST_PATH, HISTORY_PATH};
use bossagent_backend::zhipin::throttle::KEY_LAST_SEND_TS;
use bossagent_backend::zhipin::user::{USER_INFO_PATH, WT_PATH};
use common::fake_sidecar;
use common::mqtt_mock::MqttScript;
use common::webdriver_mock::Reply;
use common::writes::{
    approve, attempts, breaker_open, conversation, execute, friend, friend_page, friend_pages, history, open_tickets, preview, second_project,
    set_hr, setting, setup_page, ticket_of, Fixture, ACCOUNT_ID, BOSS_ID, HR_UID, WT2,
};
use serde_json::{json, Value};

const TEXT: &str = "您好，请问这个岗位的团队目前有几位 Rust 工程师？";
/// 另一个账号：既不是绑定账号，也不是页面身份探针的缺省回报。
const OTHER_ACCOUNT: i64 = 7;

/// 三个动作的预览参数（页面通道；换微信没有参数）。
fn page_args(action: WriteAction) -> Option<Value> {
    match action {
        WriteAction::SendGreeting => Some(json!({ "channel": "page" })),
        WriteAction::SendMessage => Some(json!({ "channel": "page", "text": TEXT })),
        WriteAction::ExchangeWechat => None,
    }
}

/// execute 的请求体：票据 id + 预览时的参数。
fn execute_args(action: WriteAction, id: &str) -> Value {
    match action {
        WriteAction::SendGreeting => json!({ "confirmation_id": id, "channel": "page" }),
        WriteAction::SendMessage => json!({ "confirmation_id": id, "channel": "page", "text": TEXT }),
        WriteAction::ExchangeWechat => json!({ "confirmation_id": id }),
    }
}

const ACTIONS: [WriteAction; 3] = [WriteAction::SendGreeting, WriteAction::SendMessage, WriteAction::ExchangeWechat];

/// 预览（页面通道）→ 批准 → 执行，返回 execute 响应。
async fn drive(st: &AppState, pid: i64, job_id: i64, action: WriteAction) -> (StatusCode, Value) {
    let (status, body) = preview(st, pid, job_id, action, page_args(action)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = ticket_of(&body);
    assert_eq!(approve(st, &id).await.0, StatusCode::OK);
    execute(st, pid, job_id, action, execute_args(action, &id)).await
}

/// 页面上共用的前置：点前只做了页面守卫与身份探针，没有任何点击、输入或 MQTT 连接。
async fn assert_nothing_left_the_page(f: &Fixture) {
    let records = f.driver().records();
    assert_eq!(f.driver().script_names(), ["detect_page_state", "read_page_identity"], "身份探针在第一次点击之前");
    assert_eq!((records.actions, records.new_sessions.len()), (0, 1), "只附加了一个 WebDriver 会话，没有点击");
    assert!(f.mqtt.records().publishes.is_empty());
    assert!(setting(&f.state(), KEY_LAST_SEND_TS).await.is_none(), "尝试点之前不扣额度");
}

#[tokio::test]
async fn a_page_identity_mismatch_stops_every_page_action_before_the_first_click_and_trips_only_its_main_scope() {
    for action in ACTIONS {
        let f = setup_page(vec![(FRIEND_LIST_PATH, friend_pages(10, friend_page(vec![friend("e-j1", BOSS_ID)], false)))], MqttScript::default()).await;
        let st = f.state();
        let (pid, job_id) = (f.project_id, f.job_id);
        f.driver().set_identity_account(OTHER_ACCOUNT);
        let (main, other) = (action.main_scope(), if action.main_scope() == Scope::Send { Scope::PageWrite } else { Scope::Send });

        let (status, body) = drive(&st, pid, job_id, action).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"].as_str(), Some("BOSS_ACCOUNT_MISMATCH"));
        assert_eq!((body["details"]["bound_account_id"].as_i64(), body["details"]["login_account_id"].as_i64()), (Some(ACCOUNT_ID), Some(OTHER_ACCOUNT)));

        let mut rows = attempts(&st, pid).await;
        assert_eq!(rows.len(), 1, "恰好一条尝试行");
        let row = rows.remove(0);
        assert_eq!((row.status.as_str(), row.result.as_deref(), row.error_code.as_deref(), row.attempt_point.as_deref()), (RELEASED, None, Some("BOSS_ACCOUNT_MISMATCH"), None));
        assert_eq!(row.detail_json, json!({ "bound_account_id": ACCOUNT_ID, "login_account_id": OTHER_ACCOUNT, "reason": "account_mismatch" }));
        assert_nothing_left_the_page(&f).await;
        assert_eq!((breaker_open(&st, main).await, breaker_open(&st, other).await), (true, false), "{action:?}：只熔断主 scope");
        assert_eq!(setting(&st, &format!("breaker.{}.reason", main.as_str())).await.as_deref(), Some("page_identity_mismatch"));
        if action == WriteAction::ExchangeWechat {
            assert_eq!(conversation(&st, pid, job_id).await.expect("会话行").wechat_exchange_state, WECHAT_NONE, "身份不一致不改会话行");
        }
    }
}

#[tokio::test]
async fn a_page_identity_probe_without_an_answer_is_a_local_error_for_every_page_action() {
    for action in ACTIONS {
        let f = setup_page(vec![(FRIEND_LIST_PATH, friend_pages(10, friend_page(vec![friend("e-j1", BOSS_ID)], false)))], MqttScript::default()).await;
        let st = f.state();
        let (pid, job_id) = (f.project_id, f.job_id);
        f.driver().override_reply("read_page_identity", Reply::Value(json!({ "ok": false, "error": "timeout" })));

        let (status, body) = drive(&st, pid, job_id, action).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_GATEWAY, Some("PLATFORM_UNAVAILABLE")), "{body}");
        let mut rows = attempts(&st, pid).await;
        assert_eq!(rows.len(), 1, "恰好一条尝试行");
        let row = rows.remove(0);
        assert_eq!((row.status.as_str(), row.result.as_deref(), row.error_code.as_deref()), (RELEASED, None, Some("PLATFORM_UNAVAILABLE")));
        assert_eq!(row.detail_json, json!({ "reason": "identity_probe_failed" }));
        assert_nothing_left_the_page(&f).await;
        assert!(!breaker_open(&st, Scope::Send).await && !breaker_open(&st, Scope::PageWrite).await, "{action:?}：探针失败不熔断");
    }
}

#[tokio::test]
async fn an_open_breaker_refuses_previews_in_every_project_before_any_account_or_page_check() {
    let f = setup_page(vec![(FRIEND_LIST_PATH, friend_pages(10, friend_page(vec![friend("e-j1", BOSS_ID)], false)))], MqttScript::default()).await;
    let st = f.state();
    let pid_a = f.project_id;
    // 第二个方向：自己的登录态（同一账号），没有已登记的浏览器实例
    let (pid_b, ids_b) = second_project(&st).await;
    let mut bucket = CookieBucket::from_export(pid_b, vec![fake_sidecar::cookie("wt2", WT2, None)], "now").unwrap();
    bucket.account_id = Some(ACCOUNT_ID);
    st.cookies.put(bucket);

    // ① 方向 A 里一次真实的页面身份不一致 → send 熔断
    f.driver().set_identity_account(OTHER_ACCOUNT);
    let (status, body) = drive(&st, pid_a, f.job_id, WriteAction::SendGreeting).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("BOSS_ACCOUNT_MISMATCH")), "{body}");
    assert!(breaker_open(&st, Scope::Send).await);
    let hits = f.boss.hits();
    for (pid, job_id) in [(pid_a, f.job_id), (pid_b, ids_b["j1"])] {
        let (status, body) = preview(&st, pid, job_id, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
        assert_eq!((status, body["code"].as_str(), body["details"]["scope"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("BREAKER_OPEN"), Some("send")), "方向 {pid}：{body}");
    }
    assert_eq!(f.boss.hits(), hits, "熔断在核对账号之前");
    assert!(open_tickets(&st, pid_a).await.is_empty() && open_tickets(&st, pid_b).await.is_empty(), "不发票据");

    // ② 换微信的主 scope 是 page_write：A 里熔断之后，B 的换微信预览也在占用浏览器之前被拦
    let (status, body) = drive(&st, pid_a, f.job_id, WriteAction::ExchangeWechat).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("BOSS_ACCOUNT_MISMATCH")), "{body}");
    assert!(breaker_open(&st, Scope::PageWrite).await);
    // 这一次真实执行的预览与终检各核对了一次账号；之后的预览不该再有任何请求
    let hits = f.boss.hits();
    let sessions = f.driver().records().new_sessions.len();
    let (status, body) = preview(&st, pid_b, ids_b["j1"], WriteAction::ExchangeWechat, None).await;
    assert_eq!((status, body["code"].as_str(), body["details"]["scope"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("BREAKER_OPEN"), Some("page_write")), "{body}");
    assert_eq!(f.driver().records().new_sessions.len(), sessions, "B 没有附加任何 WebDriver 会话");
    assert_eq!(f.boss.hits(), hits);

    // ③ 解除之后 B 的预览照常通过：拦住它的是熔断，而不是 B 自己的登录态
    st.breaker.reset(&st.db, Scope::Send, &now_iso()).await.unwrap();
    st.breaker.reset(&st.db, Scope::PageWrite, &now_iso()).await.unwrap();
    set_hr(&st, ids_b["j1"], Some(BOSS_ID), Some(HR_UID)).await;
    let (status, body) = preview(&st, pid_b, ids_b["j1"], WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    ticket_of(&body);
    assert_eq!(open_tickets(&st, pid_b).await.len(), 1);
    assert_eq!(f.boss.hits(), hits + 1, "只有这一次预览核对了账号");
}

#[tokio::test]
async fn a_project_without_its_own_login_state_never_borrows_another_projects_cookies() {
    let f = setup_page(vec![], MqttScript::default()).await;
    let st = f.state();
    let pid_a = f.project_id;
    let (pid_b, ids_b) = second_project(&st).await;
    let job_b = ids_b["j1"];
    assert!(st.cookies.get(pid_b).is_none());

    for action in ACTIONS {
        let (status, body) = preview(&st, pid_b, job_b, action, page_args(action)).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("COOKIE_NOT_READY")), "{action:?}：{body}");
    }
    // 三个预览都没有触网、没有连 MQTT、没有碰浏览器、没有发票据
    assert_eq!((f.boss.hits(), f.boss.hits_for(FRIEND_LIST_PATH), f.boss.hits_for(WT_PATH)), (0, 0, 0));
    assert!(f.mqtt.records().connections.is_empty());
    assert!(f.driver().records().scripts.is_empty());
    assert!(open_tickets(&st, pid_b).await.is_empty());

    // 方向 A 自己的登录态原样可用，没有被 B 的预览消耗
    let (status, body) = preview(&st, pid_a, f.job_id, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    ticket_of(&body);
}

#[tokio::test]
async fn an_unfinished_account_check_at_execute_consumes_the_ticket_without_touching_the_platform() {
    for action in ACTIONS {
        let f = setup_page(
            vec![(FRIEND_LIST_PATH, friend_pages(10, friend_page(vec![friend("e-j1", BOSS_ID)], false))), (HISTORY_PATH, vec![history(vec![]); 3])],
            MqttScript::default(),
        )
        .await;
        let st = f.state();
        let (pid, job_id) = (f.project_id, f.job_id);
        let (status, body) = preview(&st, pid, job_id, action, page_args(action)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let id = ticket_of(&body);
        assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
        // 票据批准之后登录态在平台上失效：getUserInfo 重试 4 次仍失败
        let before = (f.boss.hits(), f.boss.hits_for(FRIEND_LIST_PATH), f.driver().records().new_sessions.len(), f.mqtt.records().connections.len());
        for _ in 0..4 {
            f.boss.push(USER_INFO_PATH, json!({ "__status": 500 }));
        }

        let (status, body) = execute(&st, pid, job_id, action, execute_args(action, &id)).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_GATEWAY, Some("PLATFORM_UNAVAILABLE")), "{action:?}：{body}");
        assert_eq!(f.boss.hits(), before.0 + 4, "重试 4 次后放弃");
        assert!(attempts(&st, pid).await.is_empty(), "账号没有核对完成就不开尝试行");
        assert!(open_tickets(&st, pid).await.is_empty(), "票据已消费");
        assert_eq!(execute(&st, pid, job_id, action, execute_args(action, &id)).await.0, StatusCode::GONE, "同一票据不能再来一次");
        assert_eq!((f.boss.hits_for(FRIEND_LIST_PATH), f.driver().records().new_sessions.len(), f.mqtt.records().connections.len()), (before.1, before.2, before.3), "零平台 I/O");
        assert!(f.driver().records().actions == 0 && setting(&st, KEY_LAST_SEND_TS).await.is_none());
        assert!(!breaker_open(&st, Scope::Send).await && !breaker_open(&st, Scope::PageWrite).await, "请求失败不熔断");
        assert!(st.browser_lock.holder().is_none() && st.executor.active().is_none());
    }
}
