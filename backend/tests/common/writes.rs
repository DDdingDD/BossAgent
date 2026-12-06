//! 平台写测试装配：方向 + 岗位 + 已绑定账号的 Cookie 桶 + 脚本化 BOSS mock + 回环 MQTT mock，以及
//! preview → approve → execute 的 REST 小工具与库内断言读取。MQTT 只连 [`common::mqtt_mock`]、WebDriver 只连
//! [`common::webdriver_mock`]（[`setup_page`] 另登记一个假的「已登录 Chrome」实例），绝不连真实平台，也不碰任何 Chrome。
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use bossagent_backend::browser::instance::BrowserInstance;
use bossagent_backend::messaging::{Channel, PlatformWriteExecutor, WriteAction, WriteLimits};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::attempts::{AttemptRepo, AttemptRow, NewAttempt, NEEDS_REVIEW, RELEASED, RESULT_UNVERIFIED};
use bossagent_backend::storage::repos::audit::{AuditRepo, AuditRow};
use bossagent_backend::storage::repos::conversations::{ChatMessageRepo, ChatMessageRow, ConversationRepo, ConversationRow, UNVERIFIED};
use bossagent_backend::storage::repos::projects::ProjectRepo;
use bossagent_backend::storage::repos::settings::{KEY_BOSS_ACCOUNT_ID, SettingsRepo};
use bossagent_backend::zhipin::breaker::Scope;
use bossagent_backend::zhipin::cookies::CookieBucket;
use bossagent_backend::zhipin::history::VerifyPlan;
use bossagent_backend::zhipin::throttle::{self, Reservation};
use super::boss_mock::{self, BossMock, spawn_boss_with};
use super::fake_sidecar;
use super::jobs;
use super::mcp::{bind, create_project_via_rest, rest, serve, Server, TOKEN};
use super::mqtt_mock::{MqttMock, MqttScript};
use super::webdriver_mock::WebDriverMock;
use serde_json::{json, Value};

/// `encryptBossId`：只在平台响应与库内出现，不得进入任何 REST 响应、事件与审计。
pub const BOSS_ID: &str = "B-secret-boss-7";
/// HR 的平台 uid（好友列表 `uid`）。
pub const HR_UID: i64 = 1001;
/// 已绑定的 BOSS 账号（`boss_mock` 缺省 `getUserInfo` 返回的 userId）。
pub const ACCOUNT_ID: i64 = 42;
pub const WT2: &str = "wt2-secret-value";
/// 历史条目基准时间：2023-11-15T12:00:00Z。
pub const T0: i64 = 1_700_049_600;
/// MQTT 单步等待（握手 / PUBACK）。
pub const MQTT_WAIT: Duration = Duration::from_millis(500);
/// 已登记 Chrome 实例的假 pid（mock chromedriver 不会去连它的 CDP 端口）。
pub const CDP_PID: u32 = 4242;
/// 测试装配里点「换微信」后等交换卡片出现的期限（生产 15 s）。
pub const EXCHANGE_WAIT: Duration = Duration::from_millis(1200);

pub struct Fixture {
    pub server: Server,
    pub project_id: i64,
    /// `j1`（`encrypt_job_id = e-j1`，岗位卡片带 HR 平台标识）。
    pub job_id: i64,
    pub ids: BTreeMap<&'static str, i64>,
    pub boss: Arc<BossMock>,
    pub mqtt: Arc<MqttMock>,
    /// 页面通道装配（[`setup_page`]）时才有：进程内 WebDriver mock。
    pub driver: Option<WebDriverMock>,
}

impl Fixture {
    pub fn state(&self) -> AppState {
        self.server.state.clone()
    }

    /// 页面通道装配的 WebDriver mock。
    pub fn driver(&self) -> &WebDriverMock {
        self.driver.as_ref().expect("setup_page 装配")
    }
}

/// 装配（执行器等待上限 5 s，MQTT 单步等待 500 ms）。
pub async fn setup(scripts: Vec<(&str, Vec<Value>)>, mqtt_script: MqttScript) -> Fixture {
    setup_with(scripts, mqtt_script, Duration::from_secs(5), MQTT_WAIT).await
}

/// 同 [`setup`]，另加页面通道所需的「已登录 Chrome」实例登记 + 指向进程内 WebDriver mock 的 ChromeDriver 管理器
/// （页面身份探针回报已绑定的账号 [`ACCOUNT_ID`]）。没有登记实例的装配（[`setup`]）页面通道恒 `LOGIN_REQUIRED`。
pub async fn setup_page(scripts: Vec<(&str, Vec<Value>)>, mqtt_script: MqttScript) -> Fixture {
    setup_inner(scripts, mqtt_script, Duration::from_secs(5), MQTT_WAIT, true).await
}

/// 方向 + 六条岗位（`j1` 带 HR 平台标识）+ 账号 42 绑定 + Cookie 桶（含 wt2）+ BOSS / MQTT mock；执行器指向 mock broker。
pub async fn setup_with(scripts: Vec<(&str, Vec<Value>)>, mqtt_script: MqttScript, executor_wait: Duration, mqtt_wait: Duration) -> Fixture {
    setup_inner(scripts, mqtt_script, executor_wait, mqtt_wait, false).await
}

async fn setup_inner(scripts: Vec<(&str, Vec<Value>)>, mqtt_script: MqttScript, executor_wait: Duration, mqtt_wait: Duration, page: bool) -> Fixture {
    // mock 客户端与执行器必须在 serve 之前装进 state：真实监听的 `/ws/tasks` 快照读的是服务任务里那份克隆，
    // 事后再换 `executor` / `zhipin` / `driver` 只对 oneshot 的 `rest()` 可见
    let dir = tempfile::tempdir().expect("temp home");
    let profile = dir.path().join("ws").join(".chrome_profile");
    let (listener, port) = bind().await;
    let mut state = bossagent_backend::test_support::make_state(dir.path(), Some(TOKEN), Some(5173), port);
    let (boss, zhipin) = spawn_boss_with(scripts).await;
    state.zhipin = Arc::new(zhipin);
    let mqtt = Arc::new(MqttMock::start(mqtt_script).await);
    state.executor = executor_for(&mqtt, executor_wait, mqtt_wait);
    let driver = if page {
        let driver = WebDriverMock::start().await;
        state.driver = driver.manager().into();
        Some(driver)
    } else {
        None
    };
    let server = serve(dir, state, listener);
    let st = &server.state;
    let project_id = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    let ids = jobs::seed(st, project_id).await;
    let job_id = ids["j1"];
    set_hr(st, job_id, Some(BOSS_ID), Some(HR_UID)).await;
    boss_mock::set_setting(st, KEY_BOSS_ACCOUNT_ID, &ACCOUNT_ID.to_string()).await;
    // 已绑定账号 42 的方向桶：含 wt2，`get/wt` 失败时仍有口令
    let mut bucket = CookieBucket::from_export(project_id, vec![fake_sidecar::cookie("wt2", WT2, None)], "now").unwrap();
    bucket.account_id = Some(ACCOUNT_ID);
    st.cookies.put(bucket);
    if let Some(driver) = &driver {
        driver.set_identity_account(ACCOUNT_ID);
        let cdp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let cdp_port = cdp.local_addr().unwrap().port();
        drop(cdp);
        st.browsers.register(BrowserInstance::new(cdp_port, CDP_PID, project_id, profile));
    }
    Fixture { server, project_id, job_id, ids, boss, mqtt, driver }
}

/// 指向 mock broker 的执行器（核验 3 次、不等待）。
pub fn executor_for(mqtt: &MqttMock, executor_wait: Duration, mqtt_wait: Duration) -> Arc<PlatformWriteExecutor> {
    Arc::new(
        PlatformWriteExecutor::new(Arc::new(mqtt.client(mqtt_wait)))
            .with_limits(WriteLimits {
                executor_wait,
                verify: VerifyPlan { attempts: 3, interval: Duration::ZERO },
                exchange_wait: EXCHANGE_WAIT,
            }),
    )
}

/// 直接插入第二个方向（不经 REST，避免再拉起 Pi）并种六条岗位：`(方向 id, 岗位 id 表)`。
pub async fn second_project(state: &AppState) -> (i64, BTreeMap<&'static str, i64>) {
    let ts = bossagent_backend::util::now_iso();
    let id = state.db.with_conn(move |c| ProjectRepo::create(c, "另一个方向", "{}", &ts)).await.expect("second project");
    let ids = jobs::seed(state, id).await;
    (id, ids)
}

/// 覆写岗位卡片的 HR 平台标识（`raw_json.bossInfo`，BossKit 形态）：MQTT 招呼据此定位收件人。
pub async fn set_hr(state: &AppState, job_id: i64, boss_encrypt: Option<&str>, boss_uid: Option<i64>) {
    let hr = json!({ "name": "王女士", "title": "HR" });
    let boss_encrypt = boss_encrypt.map(str::to_owned);
    state
        .db
        .with_conn(move |c| {
            let encrypt_job_id: String = c.query_row("SELECT encrypt_job_id FROM jobs WHERE id = ?1", rusqlite::params![job_id], |r| r.get(0))?;
            let mut raw = json!({ "encryptJobId": encrypt_job_id });
            if let (Some(boss), Some(uid)) = (boss_encrypt, boss_uid) {
                raw["bossInfo"] = json!({ "encryptBossId": boss, "bossId": uid });
            }
            c.execute("UPDATE jobs SET hr_json = ?2, raw_json = ?3 WHERE id = ?1", rusqlite::params![job_id, hr.to_string(), raw.to_string()])?;
            Ok(())
        })
        .await
        .expect("set hr");
}

/// 清空岗位的 `encrypt_job_id`（页面通道无法在列表里按 id 定位该岗位的卡片）。
pub async fn clear_encrypt_job_id(state: &AppState, job_id: i64) {
    state
        .db
        .with_conn(move |c| {
            c.execute("UPDATE jobs SET encrypt_job_id = NULL WHERE id = ?1", rusqlite::params![job_id])?;
            Ok(())
        })
        .await
        .expect("clear encrypt_job_id");
}

/// 把岗位置为已关闭。
pub async fn close_job(state: &AppState, job_id: i64) {
    state
        .db
        .with_conn(move |c| {
            c.execute("UPDATE jobs SET live_status = 'closed' WHERE id = ?1", rusqlite::params![job_id])?;
            Ok(())
        })
        .await
        .expect("close job");
}

/// 绕过执行链直接落一条尝试行（启动对账与「待核对」REST 用例摆状态用）。
#[derive(Debug, Clone, Copy)]
pub enum Seed {
    /// 停在 T1 之后：`reserved`。
    Reserved,
    /// 越过 T2：`attempted`；`throttle_ts` 给出时同时按该时刻写入节流键（等价于 T2 事务）。
    Attempted { throttle_ts: Option<i64> },
    /// 越过 T2 后核验没走完（等价于 T3 判 `unverified`）：`needs_manual_review`，预占保留，外发行 `unverified`。
    Review { throttle_ts: Option<i64> },
    /// 已终结。
    Finished { status: &'static str, result: Option<&'static str>, error_code: Option<&'static str> },
}

pub struct SeedSpec {
    pub project_id: i64,
    pub job_id: i64,
    pub action: WriteAction,
    pub seed: Seed,
    /// 建本地会话行。
    pub conversation: bool,
    /// 插入外发 `pending` 消息行（消息越过 T2 时的形态；需 `conversation`）。
    pub pending_message: bool,
}

/// 按 [`SeedSpec`] 落一条尝试行，返回其 id。
pub async fn seed_attempt(state: &AppState, spec: SeedSpec) -> i64 {
    let SeedSpec { project_id, job_id, action, seed, conversation, pending_message } = spec;
    let confirmation_id = uuid::Uuid::new_v4().to_string();
    let now = time::OffsetDateTime::now_utc();
    let (confirmation, action_name, point, at) = (confirmation_id.clone(), action.as_str(), action.attempt_point(Channel::Mqtt).as_str(), bossagent_backend::util::now_iso());
    let (text_hash, user) = ("seed-hash".to_owned(), "user".to_owned());
    state
        .db
        .with_conn(move |c| {
            let tx = c.unchecked_transaction()?;
            let reservation = Reservation {
                quota: action.quota(),
                quota_date: throttle::quota_date(now),
                reserved_at_ts: now.unix_timestamp(),
                min_interval_s: throttle::DEFAULT_MIN_INTERVAL_S,
                previous_last_send_ts: None,
                previous_count: None,
            };
            let id = AttemptRepo::insert_reserved(
                &tx,
                &NewAttempt {
                    project_id,
                    job_id,
                    confirmation_id: confirmation.clone(),
                    action: action_name.to_owned(),
                    channel: "mqtt".to_owned(),
                    account_id: Some(ACCOUNT_ID.to_string()),
                    quota_date: Some(reservation.quota_date.clone()),
                    reservation_json: serde_json::to_string(&reservation).expect("reservation json"),
                    text_hash: Some(text_hash),
                    reserved_at: at.clone(),
                    created_at: at.clone(),
                },
            )?;
            let conversation_id = if conversation { Some(ConversationRepo::ensure_local(&tx, project_id, job_id)?) } else { None };
            match seed {
                Seed::Reserved => {}
                Seed::Attempted { throttle_ts } | Seed::Review { throttle_ts } => {
                    // 节流键与 `attempted_at` 取同一时刻，补录「未发送」时才能精确退还
                    let attempted_at = match throttle_ts {
                        Some(ts) => time::OffsetDateTime::from_unix_timestamp(ts).unwrap().format(&time::format_description::well_known::Rfc3339).unwrap(),
                        None => at.clone(),
                    };
                    AttemptRepo::mark_attempted(&tx, id, point, &attempted_at)?;
                    if let Some(ts) = throttle_ts {
                        throttle::commit_attempt(&tx, &reservation, ts, &at)?;
                    }
                    if matches!(seed, Seed::Review { .. }) {
                        AttemptRepo::finish(&tx, id, NEEDS_REVIEW, Some(RESULT_UNVERIFIED), None, None, &at)?;
                    }
                }
                Seed::Finished { status, result, error_code } => {
                    if status != RELEASED {
                        AttemptRepo::mark_attempted(&tx, id, point, &at)?;
                    }
                    AttemptRepo::finish(&tx, id, status, result, error_code, None, &at)?;
                }
            }
            if pending_message && let Some(conversation_id) = conversation_id {
                let message = ChatMessageRepo::insert_outgoing(&tx, conversation_id, &user, &confirmation, "seed-hash")?;
                if matches!(seed, Seed::Review { .. }) {
                    ChatMessageRepo::update_delivery(&tx, message, UNVERIFIED, None, None)?;
                }
            }
            tx.commit()?;
            Ok(id)
        })
        .await
        .expect("seed attempt")
}

pub fn friend(job: &str, boss: &str) -> Value {
    json!({
        "uid": HR_UID,
        "encryptBossId": boss,
        "friendSource": 1,
        "encryptJobId": job,
        "brandName": "字节跳动",
        "jobName": "Rust 开发工程师",
        "bossName": "王女士",
        "bossPosition": "HR",
    })
}

pub fn friend_page(items: Vec<Value>, has_more: bool) -> Value {
    json!({ "code": 0, "zpData": { "result": items, "hasMore": has_more } })
}

pub fn history(items: Vec<Value>) -> Value {
    json!({ "code": 0, "zpData": { "messages": items } })
}

/// 历史条目：`from` / `to` 两端 uid 加其余字段。
pub fn item(from: i64, to: i64, fields: Value) -> Value {
    let mut item = json!({ "from": { "uid": from }, "to": { "uid": to } });
    for (key, value) in fields.as_object().expect("object fields") {
        item[key] = value.clone();
    }
    item
}

/// 连续 `n` 次好友列表都返回同一页（消息链路里预览 / 执行前置同步 + 通道准备各请求一次）。
pub fn friend_pages(n: usize, page: Value) -> Vec<Value> {
    vec![page; n]
}

pub fn action_path(action: WriteAction) -> &'static str {
    match action {
        WriteAction::SendGreeting => "greeting",
        WriteAction::SendMessage => "message",
        WriteAction::ExchangeWechat => "wechat",
    }
}

/// `POST /api/jobs/:id/{action}/preview?project_id=` body `{channel?, text?}`。
pub async fn preview(state: &AppState, project_id: i64, job_id: i64, action: WriteAction, body: Option<Value>) -> (StatusCode, Value) {
    rest(state, Method::POST, &format!("/api/jobs/{job_id}/{}/preview?project_id={project_id}", action_path(action)), body.as_ref()).await
}

/// `POST /api/confirmations/:id/approve`。
pub async fn approve(state: &AppState, confirmation_id: &str) -> (StatusCode, Value) {
    rest(state, Method::POST, &format!("/api/confirmations/{confirmation_id}/approve"), None).await
}

/// `POST /api/jobs/:id/{action}/execute?project_id=` body `{confirmation_id, channel?, text?}`。
pub async fn execute(state: &AppState, project_id: i64, job_id: i64, action: WriteAction, body: Value) -> (StatusCode, Value) {
    rest(state, Method::POST, &format!("/api/jobs/{job_id}/{}/execute?project_id={project_id}", action_path(action)), Some(&body)).await
}

/// 从预览响应里取出票据 id（断言 `requires_confirmation = true`）。
pub fn ticket_of(preview: &Value) -> String {
    assert_eq!(preview["data"]["requires_confirmation"], json!(true), "{preview}");
    preview["data"]["confirmation_id"].as_str().expect("confirmation_id").to_owned()
}

/// preview → approve → execute，返回 execute 响应；execute 的 body 重传与预览相同的参数。
pub async fn run(state: &AppState, project_id: i64, job_id: i64, action: WriteAction, body: Value) -> Value {
    let (status, previewed) = preview(state, project_id, job_id, action, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{previewed}");
    let id = ticket_of(&previewed);
    let (status, approved) = approve(state, &id).await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    let mut execute_body = json!({ "confirmation_id": id });
    for key in ["channel", "text"] {
        if let Some(value) = body.get(key) {
            execute_body[key] = value.clone();
        }
    }
    let (status, executed) = execute(state, project_id, job_id, action, execute_body).await;
    assert_eq!(status, StatusCode::OK, "{executed}");
    executed
}

pub async fn attempts(state: &AppState, project_id: i64) -> Vec<AttemptRow> {
    state.db.with_conn(move |c| AttemptRepo::list(c, Some(project_id), None, 50)).await.expect("attempts")
}

/// 不限方向取一条尝试行（须存在）。
pub async fn attempt_any(state: &AppState, id: i64) -> AttemptRow {
    state.db.with_conn(move |c| AttemptRepo::get_any(c, id)).await.expect("attempt").expect("attempt row")
}

pub async fn audit(state: &AppState, action: &str) -> Vec<AuditRow> {
    let rows = state.db.with_conn(|c| AuditRepo::list(c, None, 200)).await.expect("audit");
    rows.into_iter().filter(|row| row.action == action).collect()
}

/// 审计行的 `detail_json`（已解析）。
pub fn detail_of(row: &AuditRow) -> Value {
    serde_json::from_str(row.detail_json.as_deref().unwrap_or("null")).expect("audit detail json")
}

pub async fn conversation(state: &AppState, project_id: i64, job_id: i64) -> Option<ConversationRow> {
    state.db.with_conn(move |c| ConversationRepo::by_job(c, project_id, job_id)).await.expect("conversation")
}

pub async fn chat_rows(state: &AppState, project_id: i64, job_id: i64) -> Vec<ChatMessageRow> {
    let conversation = conversation(state, project_id, job_id).await;
    let id = conversation.map(|row| row.id);
    state.db.with_conn(move |c| match id { Some(id) => ChatMessageRepo::list(c, id), None => Ok(Vec::new()) }).await.expect("chat rows")
}

pub async fn setting(state: &AppState, key: &str) -> Option<String> {
    boss_mock::get_setting(state, key).await
}

/// health 里的熔断镜像（与 `task.snapshot` 同一份 `snapshot()`）。
pub async fn breaker_open(state: &AppState, scope: Scope) -> bool {
    let (_, body) = rest(state, Method::GET, "/api/health", None).await;
    body["data"]["breaker"][scope.as_str()]["open"].as_bool().expect("breaker.open")
}

/// 把 `last_send_ts` 拨回 `ago` 秒前，使下一次发送不被间隔节流拦住。
pub async fn wind_back_throttle(state: &AppState, ago: i64) {
    let ts = bossagent_backend::util::now_iso();
    let value = (time::OffsetDateTime::now_utc().unix_timestamp() - ago).to_string();
    state.db.with_conn(move |c| SettingsRepo::set(c, "throttle.last_send_ts", &value, &ts)).await.expect("wind back");
}

/// 当日招呼计数的设置键。
pub fn greeting_count_key() -> String {
    throttle::greeting_count_key(&throttle::quota_date(time::OffsetDateTime::now_utc()))
}

/// 方向里当前的开放票据（`GET /api/confirmations`）。
pub async fn open_tickets(state: &AppState, project_id: i64) -> Vec<Value> {
    let (_, body) = rest(state, Method::GET, &format!("/api/confirmations?project_id={project_id}"), None).await;
    body["data"]["items"].as_array().expect("items").clone()
}
