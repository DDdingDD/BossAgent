//! 登录任务执行器（ARCH §7.5、§8.3、§11.5；ADR-016 统一账号、ADR-023 入队时序）对假 sidecar 与 BOSS mock 验证：
//! 成功绑定 / 已绑定一致 / 不一致拒绝换绑 / 超时与停止 / sidecar 退出 / 入队早期失败按逆序释放 / `GET /api/login-state`。
//! 不触碰真实 Chrome：`cdp.port` 指向 bind 后释放的端口，预检恒为 `Free`；假 pid 4242 永不进入 `close_instance`。
//! BOSS mock 与端口 / 设置小工具见 `common::boss_mock`；假 sidecar 与「cookie 值不落盘」断言见 `common::fake_sidecar`。

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use axum::Router;
use bossagent_backend::browser_lock::{LockKind, Owner};
use bossagent_backend::error::ErrorCode;
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::settings::{KEY_BOSS_ACCOUNT_ID, KEY_CDP_PORT};
use bossagent_backend::tasks::login;
use bossagent_backend::tasks::service::{self, TaskLimits};
use bossagent_backend::tasks::sidecar::{LoginState, SidecarErrorCode};
use bossagent_backend::zhipin::cookies::{cookie_expires_key, CookieBucket};
use common::boss_mock::{self, BossMock};
use common::fake_sidecar::{self, Step};
use common::mcp::{rest, spawn_server, wait_task_finished, Server};
use serde_json::{json, Value};
use tokio::net::TcpListener;

// ---------------------------------------------------------------------------
// 装配
// ---------------------------------------------------------------------------

/// 占住端口的"外部程序"：能连上但不是 DevTools 端点（`/json/version` 404）。
async fn not_cdp() -> StatusCode {
    StatusCode::NOT_FOUND
}

struct Fixture {
    _server: Server,
    state: AppState,
    project_id: i64,
    port: u16,
    boss: Arc<BossMock>,
    fake: fake_sidecar::Fake,
}

/// (target, result, detail_json)——按 action 过滤，id 正序。
async fn audit_rows(state: &AppState, action: &str) -> Vec<(Option<String>, String, String)> {
    let action = action.to_owned();
    state
        .db
        .with_conn(move |c| {
            let mut stmt = c.prepare("SELECT target, result, detail_json FROM audit_log WHERE action = ?1 ORDER BY id")?;
            let rows = stmt.query_map([action], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .await
        .unwrap()
}

async fn setup(boss_replies: Vec<Value>, steps: Vec<Step>) -> Fixture {
    setup_with(boss_replies, steps, false).await
}

async fn setup_with(boss_replies: Vec<Value>, steps: Vec<Step>, ignore_stop: bool) -> Fixture {
    let server = spawn_server().await;
    let mut state = server.state.clone();
    // 领域函数直接建方向：不拉起 Pi（本文件与 Pi 无关）
    let project_id = common::project(&state, "后端").await.id;
    let port = boss_mock::free_port().await;
    boss_mock::set_setting(&state, KEY_CDP_PORT, &port.to_string()).await;
    let (boss, zhipin) = boss_mock::spawn_boss(boss_replies).await;
    state.zhipin = Arc::new(zhipin);
    let fake = fake_sidecar::spawn_with(steps, ignore_stop);
    *state.sidecar.write().await = fake.client.clone();
    Fixture { _server: server, state, project_id, port, boss, fake }
}

/// 等假 sidecar 收到指定命令（2 s）。
async fn wait_received(fake: &fake_sidecar::Fake, want: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !fake.received(want) {
        assert!(Instant::now() < deadline, "假 sidecar 未收到 {want}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_boss_hits(boss: &BossMock, want: u32) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while boss.hits() < want {
        assert!(Instant::now() < deadline, "BOSS mock 未达到 {want} 次调用");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn start_login(state: &AppState) -> (StatusCode, Value) {
    rest(state, Method::POST, "/api/tasks/login", Some(&json!({}))).await
}

async fn start_in_app(state: &AppState) -> (StatusCode, Value) {
    rest(state, Method::POST, "/api/tasks/login/in-app", Some(&json!({}))).await
}

fn submitted_cookie(name: &str, value: &str, domain: &str) -> Value {
    json!({
        "name": name,
        "value": value,
        "domain": domain,
        "expires_at": "2027-01-10T00:00:00+08:00",
        "path": "/",
        "secure": true,
        "http_only": true,
    })
}

fn submitted_cookies() -> Vec<Value> {
    vec![
        submitted_cookie("wt2", fake_sidecar::SECRET_WT2, ".zhipin.com"),
        submitted_cookie("__zp_stoken__", fake_sidecar::SECRET_STOKEN, ".zhipin.com"),
        submitted_cookie("bst", fake_sidecar::SECRET_BST, ".zhipin.com"),
    ]
}

async fn submit_cookies(state: &AppState, task_id: i64, project_id: i64, cookies: Value) -> (StatusCode, Value) {
    rest(state, Method::POST, &format!("/api/tasks/login/{task_id}/cookies"), Some(&json!({ "project_id": project_id, "cookies": cookies }))).await
}

// ---------------------------------------------------------------------------
// 用例
// ---------------------------------------------------------------------------

#[tokio::test]
async fn in_app_login_validates_submission_seeds_headless_and_cleans_up() {
    let f = setup(vec![], fake_sidecar::login_ok_steps(Some("2027-01-10T00:00:00+08:00"))).await;
    let st = &f.state;
    let (status, body) = start_in_app(st).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("running"));
    assert_eq!(body["data"]["params"], json!({ "port": f.port, "reuse_instance": false, "mode": "in_app" }));
    let id = body["data"]["id"].as_i64().unwrap();
    assert!(!f.fake.received("login"), "等待扫码时不能启动 Chrome");

    let other = common::project(st, "其他方向").await;
    let (status, body) = submit_cookies(st, id, other.id, json!(submitted_cookies())).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::CONFLICT, json!("COOKIE_NOT_READY")), "禁止跨方向提交");
    let (status, body) = submit_cookies(st, id, f.project_id, json!([submitted_cookie("wt2", "BAD-DOMAIN", "evilzhipin.com")])).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::BAD_REQUEST, json!("VALIDATION")));
    let (status, body) = submit_cookies(st, id, f.project_id, json!([submitted_cookie("bst", "ONLY-BST", ".zhipin.com")])).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::CONFLICT, json!("COOKIE_NOT_READY")));
    assert_eq!(f.boss.hits(), 0, "格式与任务校验失败不应访问 BOSS");

    let (status, body) = submit_cookies(st, id, f.project_id, json!(submitted_cookies())).await;
    assert_eq!((status, body["data"]["accepted"].clone()), (StatusCode::OK, json!(true)), "{body}");
    assert!(!body.to_string().contains("SECRET"));
    wait_received(&f.fake, "login").await;
    let command = f.fake.login_command().unwrap();
    assert_eq!(command["headless"], json!(true));
    assert_eq!(command["cookies"].as_array().unwrap().len(), 3);
    assert_eq!(command["cookies"][0]["path"], json!("/"));
    assert_eq!(command["cookies"][0]["secure"], json!(true));
    assert_eq!(command["cookies"][0]["http_only"], json!(true));

    // 一次性通道：重复提交不会再次访问 BOSS，也不会启动第二个浏览器命令。
    let (status, body) = submit_cookies(st, id, f.project_id, json!(submitted_cookies())).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::CONFLICT, json!("COOKIE_NOT_READY")));
    let done = wait_task_finished(st, id).await;
    assert_eq!(done["status"], json!("done"));
    assert_eq!(done["stats"]["account_id"], json!(42));
    assert!(!done.to_string().contains("SECRET"));
    assert_eq!(f.boss.hits(), 2, "提交时验证一次，sidecar 再导出后绑定前复核一次");
    assert!(st.browsers.get(f.port).is_none(), "临时后台实例必须注销");
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());
    fake_sidecar::assert_no_secrets_everywhere(st);
}

#[tokio::test]
async fn in_app_login_expired_candidate_keeps_waiting_and_can_retry() {
    let f = setup(vec![json!({ "code": 0, "zpData": { "userId": 0 } })], fake_sidecar::login_ok_steps(None)).await;
    let st = &f.state;
    let (_, body) = start_in_app(st).await;
    let id = body["data"]["id"].as_i64().unwrap();
    let (status, body) = submit_cookies(st, id, f.project_id, json!(submitted_cookies())).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::CONFLICT, json!("COOKIE_EXPIRED")));
    assert_eq!(f.boss.hits(), 1);
    assert!(!f.fake.received("login"));
    let (_, current) = rest(st, Method::GET, &format!("/api/tasks/{id}"), None).await;
    assert_eq!(current["data"]["status"], json!("running"), "候选失效不结束扫码任务");

    let (status, _) = submit_cookies(st, id, f.project_id, json!(submitted_cookies())).await;
    assert_eq!(status, StatusCode::OK);
    let done = wait_task_finished(st, id).await;
    assert_eq!(done["status"], json!("done"));
    assert_eq!(f.boss.hits(), 3, "失效候选一次、重试验证一次、最终绑定复核一次");
}

#[tokio::test]
async fn in_app_login_stop_renew_lease_without_touching_sidecar() {
    let mut f = setup(vec![], vec![Step::Sleep(Duration::from_secs(60))]).await;
    f.state.task_limits = TaskLimits { lease_renew: Duration::from_millis(40), ..TaskLimits::default() };
    let st = f.state.clone();
    let (_, body) = start_in_app(&st).await;
    let id = body["data"]["id"].as_i64().unwrap();
    let lease_before = st.browser_lock.holder().unwrap().lease_expires_at.unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_ne!(st.browser_lock.holder().unwrap().lease_expires_at.unwrap(), lease_before);

    let (status, _) = rest(&st, Method::POST, &format!("/api/tasks/{id}/stop"), None).await;
    assert_eq!(status, StatusCode::OK);
    let done = wait_task_finished(&st, id).await;
    assert_eq!(done["status"], json!("stopped"));
    assert!(f.fake.commands.lock().unwrap().is_empty(), "未播种前停止不应发送 login 或 stop 到 sidecar");
    let (status, _) = submit_cookies(&st, id, f.project_id, json!(submitted_cookies())).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn in_app_login_timeout_releases_resources_without_restarting_sidecar() {
    let mut f = setup(vec![], vec![Step::Sleep(Duration::from_secs(60))]).await;
    f.state.task_limits = TaskLimits { login_timeout: Duration::from_millis(250), ..TaskLimits::default() };
    let st = f.state.clone();
    let (_, body) = start_in_app(&st).await;
    let id = body["data"]["id"].as_i64().unwrap();
    let done = wait_task_finished(&st, id).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("LOGIN_TIMEOUT")));
    assert!(st.sidecar.read().await.running(), "等待扫码超时不应关闭健康 sidecar");
    assert!(f.fake.commands.lock().unwrap().is_empty());
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());

    // 超时后的新任务可立即占位并正常停止。
    let (_, body) = start_in_app(&st).await;
    let second = body["data"]["id"].as_i64().unwrap();
    let _ = rest(&st, Method::POST, &format!("/api/tasks/{second}/stop"), None).await;
    assert_eq!(wait_task_finished(&st, second).await["status"], json!("stopped"));
}

#[tokio::test]
async fn in_app_login_final_binding_shares_deadline() {
    let mut f = setup(
        vec![
            json!({ "code": 0, "zpData": { "userId": 42 } }),
            json!({ "__delay_ms": 2_000, "code": 0, "zpData": { "userId": 42 } }),
        ],
        fake_sidecar::login_ok_steps(None),
    )
    .await;
    f.state.task_limits = TaskLimits { login_timeout: Duration::from_millis(300), ..TaskLimits::default() };
    let st = f.state.clone();
    let (_, body) = start_in_app(&st).await;
    let id = body["data"]["id"].as_i64().unwrap();
    let (status, body) = submit_cookies(&st, id, f.project_id, json!(submitted_cookies())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let done = wait_task_finished(&st, id).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("LOGIN_TIMEOUT")));
    assert_eq!(f.boss.hits(), 2, "必须卡在最终复核而非候选 Cookie 验证");
    assert!(boss_mock::get_setting(&st, KEY_BOSS_ACCOUNT_ID).await.is_none(), "超时取消复核后不得绑定账号");
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());
}

#[tokio::test]
async fn in_app_login_stop_interrupts_final_binding() {
    let f = setup(
        vec![
            json!({ "code": 0, "zpData": { "userId": 42 } }),
            json!({ "__delay_ms": 2_000, "code": 0, "zpData": { "userId": 42 } }),
        ],
        fake_sidecar::login_ok_steps(None),
    )
    .await;
    let st = f.state.clone();
    let (_, body) = start_in_app(&st).await;
    let id = body["data"]["id"].as_i64().unwrap();
    let (status, _) = submit_cookies(&st, id, f.project_id, json!(submitted_cookies())).await;
    assert_eq!(status, StatusCode::OK);
    wait_boss_hits(&f.boss, 2).await;
    let (status, _) = rest(&st, Method::POST, &format!("/api/tasks/{id}/stop"), None).await;
    assert_eq!(status, StatusCode::OK);
    let done = wait_task_finished(&st, id).await;
    assert_eq!(done["status"], json!("stopped"));
    assert!(boss_mock::get_setting(&st, KEY_BOSS_ACCOUNT_ID).await.is_none());
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());
}

#[tokio::test]
async fn in_app_login_cancel_after_network_does_not_interrupt_local_binding() {
    let f = setup(vec![], fake_sidecar::login_ok_steps(None)).await;
    let st = f.state.clone();
    let (_, body) = start_in_app(&st).await;
    let id = body["data"]["id"].as_i64().unwrap();

    // 持住 SQLite 连接，让最终网络复核之后的本地绑定停在提交阶段。
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let db = st.db.clone();
    let held = tokio::spawn(async move {
        db.with_conn(move |_| {
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
            Ok(())
        })
        .await
        .unwrap();
    });
    entered_rx.await.unwrap();
    let (status, _) = submit_cookies(&st, id, f.project_id, json!(submitted_cookies())).await;
    assert_eq!(status, StatusCode::OK);
    wait_boss_hits(&f.boss, 2).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    st.tasks.cancel(Some(id)).unwrap().expect("取消当前登录任务");
    release_tx.send(()).unwrap();
    held.await.unwrap();

    let done = wait_task_finished(&st, id).await;
    assert_eq!(done["status"], json!("done"), "本地提交已开始时取消不得制造半提交");
    assert_eq!(boss_mock::get_setting(&st, KEY_BOSS_ACCOUNT_ID).await.as_deref(), Some("42"));
    assert_eq!(st.cookies.get(f.project_id).unwrap().account_id, Some(42));
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());
}

#[tokio::test]
async fn login_success_binds_account_persists_expiry_and_never_logs_values() {
    let expires = "2027-01-10T00:00:00+08:00";
    let f = setup(vec![], fake_sidecar::login_ok_steps(Some(expires))).await;
    let st = &f.state;

    // 启动：running 视图，params 带端口与预检结论；`running` 且锁持有者为登录任务
    let (status, body) = start_login(st).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("running"));
    assert_eq!(body["data"]["kind"], json!("login"));
    assert_eq!(body["data"]["params"], json!({ "port": f.port, "reuse_instance": false }));
    let id = body["data"]["id"].as_i64().unwrap();
    wait_received(&f.fake, "login").await;
    let login_cmd = f.fake.login_command().unwrap();
    assert_eq!(login_cmd["id"], json!(format!("login-{id}")));
    assert_eq!(login_cmd["port"], json!(f.port));
    assert_eq!(login_cmd["chrome_profile"], json!(login::profile_dir(st, f.project_id).to_string_lossy()));

    let done = wait_task_finished(st, id).await;
    assert_eq!(done["status"], json!("done"));
    assert!(done["error_code"].is_null());
    assert_eq!((done["stats"]["account_id"].clone(), done["stats"]["cookie_expires_at"].clone()), (json!(42), json!(expires)));
    assert_eq!(done["stats"]["cookie_names"], json!(["wt2", "__zp_stoken__", "bst"]));
    assert_eq!(done["progress"]["collected"], json!(0), "登录任务无采集进度");

    // 账号绑定 + 到期时间持久化 + 桶（带账号、到期取各项最大值、统计类 cookie 被丢弃）
    assert_eq!(boss_mock::get_setting(st, KEY_BOSS_ACCOUNT_ID).await.as_deref(), Some("42"));
    assert_eq!(boss_mock::get_setting(st, &cookie_expires_key(f.project_id)).await.as_deref(), Some(expires));
    let bucket = st.cookies.get(f.project_id).expect("bucket");
    assert_eq!((bucket.account_id, bucket.expires_at.as_deref()), (Some(42), Some(expires)));
    assert_eq!(bucket.header().as_deref(), Some("wt2=SECRET-WT2-VALUE; __zp_stoken__=SECRET-STOKEN-VALUE; bst=SECRET-BST-VALUE"));
    // getUserInfo 只调一次，请求头里的 Cookie 就是桶
    assert_eq!(f.boss.hits(), 1);

    // Chrome 实例按 pending pid 登记（profile 为方向工作区下的 .chrome_profile）；锁与槽位已释放
    let inst = st.browsers.get(f.port).expect("registered instance");
    assert_eq!((inst.pid, inst.project_id), (fake_sidecar::FAKE_PID, f.project_id));
    assert_eq!(inst.profile_dir, login::profile_dir(st, f.project_id));
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());

    // 日志（文件 + REST）：含 cookie 名与阶段行，不含 cookie 值
    let log_path = st.paths.home.join(done["log_path"].as_str().unwrap());
    let text = std::fs::read_to_string(&log_path).expect("log file");
    assert!(text.contains("wt2") && text.contains("__zp_stoken__") && text.contains("Chrome 已启动") && text.contains("统一账号已绑定"), "{text}");
    for secret in fake_sidecar::SECRETS {
        assert!(!text.contains(secret), "cookie 值 {secret} 泄漏到任务日志");
    }
    let (status, logs) = rest(st, Method::GET, &format!("/api/tasks/{id}/logs"), None).await;
    assert_eq!(status, StatusCode::OK);
    let lines = logs["data"]["lines"].as_array().unwrap();
    assert!(lines.iter().any(|l| l["message"].as_str().unwrap().contains("统一账号已绑定")), "{lines:?}");
    assert!(lines.iter().all(|l| !l["message"].as_str().unwrap().contains("SECRET")));

    // 审计：account.bind 一条（detail 只有账号 ID）；无 mismatch；审计与日志文件不含值
    let rows = audit_rows(st, login::AUDIT_ACCOUNT_BIND).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0.as_deref(), Some(f.project_id.to_string().as_str()));
    assert_eq!(rows[0].1, "ok");
    assert_eq!(serde_json::from_str::<Value>(&rows[0].2).unwrap(), json!({ "account_id": 42 }));
    assert!(audit_rows(st, login::AUDIT_ACCOUNT_MISMATCH).await.is_empty());
    fake_sidecar::assert_no_secrets_everywhere(st);

    // 登录状态视图（REST）：available，账号已绑定，内存有桶；browser 为登记实例（假端口无人监听 → running=false）
    let (status, body) = rest(st, Method::GET, "/api/login-state", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ls = &body["data"];
    assert_eq!(
        (ls["project_id"].clone(), ls["status"].clone(), ls["account_id"].clone(), ls["account_bound"].clone()),
        (json!(f.project_id), json!("available"), json!(42), json!(true))
    );
    assert_eq!((ls["cookie_expires_at"].clone(), ls["cookie_in_memory"].clone(), ls["can_collect"].clone()), (json!(expires), json!(true), json!(true)));
    assert_eq!(ls["message"], json!("BOSS 登录态可用"));
    assert_eq!(ls["browser"], json!({ "port": f.port, "pid": fake_sidecar::FAKE_PID, "project_id": f.project_id, "running": false }));
    assert!(!body.to_string().contains("SECRET"));
    // 当前任务快照也带登录状态
    let (_, body) = rest(st, Method::GET, "/api/tasks/current", None).await;
    assert_eq!((body["data"]["task"].is_null(), body["data"]["login_state"]["status"].clone()), (true, json!("available")));
}

#[tokio::test]
async fn login_with_matching_account_verifies_without_rebinding() {
    let f = setup(vec![], fake_sidecar::login_ok_steps(Some("2027-03-01T00:00:00+08:00"))).await;
    let st = &f.state;
    boss_mock::set_setting(st, KEY_BOSS_ACCOUNT_ID, "42").await;

    let (status, body) = rest(st, Method::POST, "/api/tasks/login", Some(&json!({ "project_id": f.project_id }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let done = wait_task_finished(st, body["data"]["id"].as_i64().unwrap()).await;
    assert_eq!(done["status"], json!("done"));
    assert_eq!(done["stats"]["account_id"], json!(42));
    // 不重复绑定、不记审计；桶带账号
    assert_eq!(boss_mock::get_setting(st, KEY_BOSS_ACCOUNT_ID).await.as_deref(), Some("42"));
    assert!(audit_rows(st, login::AUDIT_ACCOUNT_BIND).await.is_empty());
    assert!(audit_rows(st, login::AUDIT_ACCOUNT_MISMATCH).await.is_empty());
    assert_eq!(st.cookies.get(f.project_id).unwrap().account_id, Some(42));
    let (_, body) = rest(st, Method::GET, "/api/login-state", None).await;
    assert_eq!(body["data"]["status"], json!("available"));
}

#[tokio::test]
async fn corrupt_account_setting_never_falls_back_to_rebinding() {
    let f = setup(vec![], fake_sidecar::login_ok_steps(None)).await;
    let st = &f.state;
    boss_mock::set_setting(st, KEY_BOSS_ACCOUNT_ID, "not-an-account").await;

    let (_, body) = start_login(st).await;
    let done = wait_task_finished(st, body["data"]["id"].as_i64().unwrap()).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("INTERNAL")));
    assert!(done["error_message"].as_str().unwrap().contains("绑定设置已损坏"), "{done}");
    assert_eq!(boss_mock::get_setting(st, KEY_BOSS_ACCOUNT_ID).await.as_deref(), Some("not-an-account"));
    assert!(st.cookies.get(f.project_id).is_none());
    assert!(audit_rows(st, login::AUDIT_ACCOUNT_BIND).await.is_empty());
}

#[tokio::test]
async fn account_read_error_never_falls_back_to_rebinding() {
    let f = setup(vec![], fake_sidecar::login_ok_steps(None)).await;
    let st = &f.state;
    // SQLite 允许 TEXT 列保存 blob；非法 UTF-8 会让 SettingsRepo::get 的 String 解码失败，而后续写入本来仍可成功。
    st.db
        .with_conn(|c| {
            c.execute(
                "INSERT INTO settings(key, value, updated_at) VALUES (?1, x'FF', 'now')
                 ON CONFLICT(key) DO UPDATE SET value=x'FF', updated_at='now'",
                [KEY_BOSS_ACCOUNT_ID],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let (_, body) = start_login(st).await;
    let done = wait_task_finished(st, body["data"]["id"].as_i64().unwrap()).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("INTERNAL")));
    let raw = st
        .db
        .with_conn(|c| c.query_row("SELECT hex(value) FROM settings WHERE key=?1", [KEY_BOSS_ACCOUNT_ID], |r| r.get::<_, String>(0)))
        .await
        .unwrap();
    assert_eq!(raw, "FF", "读取失败不得覆盖原设置");
    assert!(st.cookies.get(f.project_id).is_none());
    assert!(audit_rows(st, login::AUDIT_ACCOUNT_BIND).await.is_empty());
}

#[tokio::test]
async fn login_with_other_account_is_rejected_and_drops_bucket() {
    let f = setup(vec![], fake_sidecar::login_ok_steps(Some("2027-03-01T00:00:00+08:00"))).await;
    let st = &f.state;
    boss_mock::set_setting(st, KEY_BOSS_ACCOUNT_ID, "7").await;
    boss_mock::set_setting(st, &cookie_expires_key(f.project_id), "2027-06-01T00:00:00+08:00").await;
    // 预置原账号的桶：不一致时必须丢弃
    st.cookies.put(CookieBucket::from_export(f.project_id, vec![fake_sidecar::cookie("wt2", "OLD-ACCOUNT-TOKEN", None)], "now").unwrap());

    let (status, body) = start_login(st).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let done = wait_task_finished(st, body["data"]["id"].as_i64().unwrap()).await;
    assert_eq!(done["status"], json!("failed"));
    assert_eq!(done["error_code"], json!("BOSS_ACCOUNT_MISMATCH"));
    let message = done["error_message"].as_str().unwrap();
    assert!(message.contains('7') && message.contains("42") && message.contains("拒绝换绑"), "{message}");
    // 不换绑；旧到期记录作废；桶丢弃；锁与槽位释放
    assert_eq!(boss_mock::get_setting(st, KEY_BOSS_ACCOUNT_ID).await.as_deref(), Some("7"));
    assert!(boss_mock::get_setting(st, &cookie_expires_key(f.project_id)).await.is_none());
    assert!(st.cookies.get(f.project_id).is_none());
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());
    // 审计：account.mismatch rejected，detail 为两个账号 ID
    let rows = audit_rows(st, login::AUDIT_ACCOUNT_MISMATCH).await;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].0.as_deref(), rows[0].1.as_str()), (Some(f.project_id.to_string().as_str()), "rejected"));
    assert_eq!(serde_json::from_str::<Value>(&rows[0].2).unwrap(), json!({ "bound_account_id": 7, "login_account_id": 42 }));
    assert!(audit_rows(st, login::AUDIT_ACCOUNT_BIND).await.is_empty());
    fake_sidecar::assert_no_secrets_everywhere(st);
    // 登录态：missing（引导用原账号重新登录），账号仍绑定 7
    let (_, body) = rest(st, Method::GET, "/api/login-state", None).await;
    assert_eq!((body["data"]["status"].clone(), body["data"]["account_id"].clone(), body["data"]["account_bound"].clone()), (json!("missing"), json!(7), json!(true)));
}

#[tokio::test]
async fn sidecar_errors_fail_the_task_with_their_codes() {
    // LOGIN_TIMEOUT（sidecar 自己报）
    let f = setup(vec![], vec![Step::Error(SidecarErrorCode::LoginTimeout, "等待登录确认超时")]).await;
    let (status, body) = start_login(&f.state).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let done = wait_task_finished(&f.state, body["data"]["id"].as_i64().unwrap()).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("LOGIN_TIMEOUT")));
    assert!(done["error_message"].as_str().unwrap().contains("登录超时"), "{done}");
    assert!(f.state.sidecar.read().await.running(), "sidecar 自报超时是健康终态，不重启进程");
    assert!(f.state.cookies.get(f.project_id).is_none() && boss_mock::get_setting(&f.state, KEY_BOSS_ACCOUNT_ID).await.is_none());

    // COOKIE_EXPIRED：预置桶必须被丢弃
    let f = setup(vec![], vec![Step::Error(SidecarErrorCode::CookieExpired, "probe failed")]).await;
    f.state.cookies.put(CookieBucket::from_export(f.project_id, vec![fake_sidecar::cookie("wt2", "STALE", None)], "now").unwrap());
    let (_, body) = start_login(&f.state).await;
    let done = wait_task_finished(&f.state, body["data"]["id"].as_i64().unwrap()).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("COOKIE_EXPIRED")));
    assert!(f.state.cookies.get(f.project_id).is_none(), "失效后桶丢弃");

    // 其余码 → INTERNAL 类失败，但 error_code 保留 sidecar 原码
    for (code, task_code) in [
        (SidecarErrorCode::ChromeLaunchFailed, "CHROME_LAUNCH_FAILED"),
        (SidecarErrorCode::VerifyPage, "VERIFY_PAGE"),
        (SidecarErrorCode::Network, "NETWORK"),
    ] {
        let f = setup(vec![], vec![Step::Error(code, "boom")]).await;
        let (_, body) = start_login(&f.state).await;
        let done = wait_task_finished(&f.state, body["data"]["id"].as_i64().unwrap()).await;
        assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!(task_code)), "{code:?}");
        assert!(done["error_message"].as_str().unwrap().contains("boom"), "{done}");
        assert!(f.state.browser_lock.holder().is_none() && f.state.tasks.current().is_none());
    }
}

#[tokio::test]
async fn missing_cookies_or_expired_user_info_fail_the_task() {
    // sidecar 回 done 但没有 cookies 事件 → COOKIE_NOT_READY，不绑定账号
    let f = setup(vec![], vec![Step::LoginState(LoginState::Ok, None, None), Step::Done(json!({}))]).await;
    let (_, body) = start_login(&f.state).await;
    let done = wait_task_finished(&f.state, body["data"]["id"].as_i64().unwrap()).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("COOKIE_NOT_READY")));
    assert_eq!(f.boss.hits(), 0, "没有桶就不调 getUserInfo");
    assert!(boss_mock::get_setting(&f.state, KEY_BOSS_ACCOUNT_ID).await.is_none() && f.state.cookies.get(f.project_id).is_none());

    // getUserInfo 读不到账号（userId 0）→ COOKIE_EXPIRED，不绑定账号
    let f = setup(vec![json!({ "code": 0, "zpData": { "userId": 0 } })], fake_sidecar::login_ok_steps(None)).await;
    let (_, body) = start_login(&f.state).await;
    let done = wait_task_finished(&f.state, body["data"]["id"].as_i64().unwrap()).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("COOKIE_EXPIRED")));
    assert_eq!(f.boss.hits(), 1);
    assert!(boss_mock::get_setting(&f.state, KEY_BOSS_ACCOUNT_ID).await.is_none() && f.state.cookies.get(f.project_id).is_none());

    // 到期时间只来自 login_state 事件（cookies 各项无到期）时也能持久化
    let f = setup(vec![], vec![
        Step::LoginState(LoginState::Ok, None, Some("2027-05-05T00:00:00+08:00")),
        Step::Cookies(vec![fake_sidecar::cookie("wt2", fake_sidecar::SECRET_WT2, None)]),
        Step::Done(json!({})),
    ]).await;
    let (_, body) = start_login(&f.state).await;
    let done = wait_task_finished(&f.state, body["data"]["id"].as_i64().unwrap()).await;
    assert_eq!(done["status"], json!("done"));
    assert_eq!(boss_mock::get_setting(&f.state, &cookie_expires_key(f.project_id)).await.as_deref(), Some("2027-05-05T00:00:00+08:00"));
}

#[tokio::test]
async fn hard_timeout_fails_login_timeout_and_restarts_sidecar() {
    let mut f = setup(vec![], vec![Step::Sleep(Duration::from_secs(60))]).await;
    f.state.task_limits = TaskLimits { login_timeout: Duration::from_millis(300), ..TaskLimits::default() };
    let st = f.state.clone();
    let started = Instant::now();
    let (status, body) = start_login(&st).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let done = wait_task_finished(&st, body["data"]["id"].as_i64().unwrap()).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("LOGIN_TIMEOUT")));
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    wait_received(&f.fake, "stop").await;
    assert!(f.state.browser_lock.holder().is_none() && f.state.tasks.current().is_none(), "超时后锁释放");
    // Rust 硬超时不等待可能卡死的工作线程：有界关闭 sidecar，下次任务再惰性重拉
    assert!(!st.sidecar.read().await.running());
    let (status, body) = start_login(&st).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], json!("SIDECAR_UNAVAILABLE"));
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());
    let (_, list) = rest(&st, Method::GET, "/api/tasks", None).await;
    assert_eq!(list["data"]["items"].as_array().unwrap().len(), 1, "重拉失败的尝试不入库");
}

#[tokio::test]
async fn stop_during_login_marks_stopped_and_renews_lease_while_running() {
    let mut f = setup(vec![], vec![Step::Sleep(Duration::from_secs(60))]).await;
    f.state.task_limits = TaskLimits { lease_renew: Duration::from_millis(40), ..TaskLimits::default() };
    let st = f.state.clone();
    let (status, body) = start_login(&st).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["data"]["id"].as_i64().unwrap();
    wait_received(&f.fake, "login").await;

    // 租约随任务续期：持有者为登录任务，到期时间被改写
    let holder = st.browser_lock.holder().expect("login holds the lock");
    assert_eq!((holder.kind, holder.task_id, holder.project_id), (LockKind::Login, Some(id), f.project_id));
    let lease_before = holder.lease_expires_at.expect("lease");
    tokio::time::sleep(Duration::from_millis(250)).await;
    let lease_after = st.browser_lock.holder().unwrap().lease_expires_at.unwrap();
    assert_ne!(lease_before, lease_after, "租约应被续期");

    // 停止 → sidecar 收到 stop{id:None} → done{stopped:true} → stopped；审计 task.stop.request
    let (status, body) = rest(&st, Method::POST, "/api/tasks/current/stop", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // 假 sidecar 回 done 极快：响应视图可能已是 stopped（终态先于响应组装落库）；都合法，且终态不得被 stopping 覆盖
    assert_eq!(body["data"]["stopping"], json!(true));
    assert!(matches!(body["data"]["task"]["status"].as_str(), Some("stopping" | "stopped")), "{body}");
    let done = wait_task_finished(&st, id).await;
    assert_eq!(done["status"], json!("stopped"));
    assert!(done["error_code"].is_null());
    assert_eq!(audit_rows(&st, service::AUDIT_STOP_REQUEST).await.len(), 1);
    let stops = f.fake.commands.lock().unwrap().iter().filter(|c| c["type"] == "stop").cloned().collect::<Vec<_>>();
    assert_eq!(stops.len(), 1);
    assert!(stops[0]["id"].is_null(), "stop 不带 id：由活动任务自己回 done");
    assert!(boss_mock::get_setting(&st, KEY_BOSS_ACCOUNT_ID).await.is_none(), "未完成登录不绑定");
}

#[tokio::test]
async fn stop_without_reply_is_stop_timeout_and_restarts_sidecar() {
    let mut f = setup_with(vec![], vec![Step::Sleep(Duration::from_secs(60))], true).await;
    f.state.task_limits = TaskLimits { stop_reply_deadline: Duration::from_millis(300), ..TaskLimits::default() };
    let st = f.state.clone();
    let (_, body) = start_login(&st).await;
    let id = body["data"]["id"].as_i64().unwrap();
    wait_received(&f.fake, "login").await;
    let (status, _) = rest(&st, Method::POST, &format!("/api/tasks/{id}/stop"), None).await;
    assert_eq!(status, StatusCode::OK);

    let done = wait_task_finished(&st, id).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("STOP_TIMEOUT")));
    // sidecar 已被结束；下一次登录尝试重新拉起失败（测试 HOME 下没有 worker.py）→ 503，且不占队列 / 锁
    assert!(!st.sidecar.read().await.running());
    let (status, body) = start_login(&st).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], json!("SIDECAR_UNAVAILABLE"));
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());
    let (_, list) = rest(&st, Method::GET, "/api/tasks", None).await;
    assert_eq!(list["data"]["items"].as_array().unwrap().len(), 1, "503 的那次不入库");
}

#[tokio::test]
async fn sidecar_exit_fails_the_task() {
    let f = setup(vec![], vec![Step::Log("starting chrome"), Step::Exit]).await;
    let st = f.state.clone();
    let (_, body) = start_login(&st).await;
    let done = wait_task_finished(&st, body["data"]["id"].as_i64().unwrap()).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("SIDECAR_EXITED")));
    assert!(st.browser_lock.holder().is_none() && st.tasks.current().is_none());
}

#[tokio::test]
async fn busy_queue_busy_browser_and_cdp_port_in_use_are_409_and_release_resources() {
    let f = setup(vec![], vec![Step::Sleep(Duration::from_secs(60))]).await;
    let st = f.state.clone();

    // 队列被占：第二个登录 409 TASK_RUNNING{current}
    let (_, first) = start_login(&st).await;
    let first_id = first["data"]["id"].as_i64().unwrap();
    wait_received(&f.fake, "login").await;
    let (status, body) = start_login(&st).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("TASK_RUNNING"));
    assert_eq!(body["details"]["current"]["id"], json!(first_id));
    let _ = rest(&st, Method::POST, "/api/tasks/current/stop", None).await;
    wait_task_finished(&st, first_id).await;

    // 浏览器锁被占（他处持有）：409 BROWSER_BUSY，槽位不遗留
    let guard = st.browser_lock.try_acquire(Owner::new(LockKind::Collection, f.project_id, Some(99), None), &st.task_events).unwrap();
    let (status, body) = start_login(&st).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("BROWSER_BUSY"));
    assert_eq!(body["details"]["holder"]["kind"], json!("collection"));
    assert!(st.tasks.current().is_none(), "早期失败释放槽位");
    drop(guard);

    // CDP 端口被未登记的外部程序占用：409 CDP_PORT_IN_USE，槽位与锁都不遗留
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let busy_port = listener.local_addr().unwrap().port();
    let app = Router::new().fallback(not_cdp);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    boss_mock::set_setting(&st, KEY_CDP_PORT, &busy_port.to_string()).await;
    let (status, body) = start_login(&st).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("CDP_PORT_IN_USE"));
    assert_eq!(body["details"]["port"], json!(busy_port));
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());
    let (_, list) = rest(&st, Method::GET, "/api/tasks", None).await;
    assert_eq!(list["data"]["items"].as_array().unwrap().len(), 1, "409 的尝试不入库");

    // 换回空闲端口后可正常启动并停止；启动后立刻停止：`login` 必须先于 `stop` 写到 sidecar
    // （反序时 sidecar 会用新剧本清掉停止标志，任务一直挂到 STOP_TIMEOUT）
    boss_mock::set_setting(&st, KEY_CDP_PORT, &f.port.to_string()).await;
    let (status, body) = start_login(&st).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["data"]["id"].as_i64().unwrap();
    let _ = rest(&st, Method::POST, "/api/tasks/current/stop", None).await;
    assert_eq!(wait_task_finished(&st, id).await["status"], json!("stopped"));
    let kinds: Vec<String> = f.fake.commands.lock().unwrap().iter().map(|c| c["type"].as_str().unwrap_or_default().to_owned()).collect();
    assert_eq!(&kinds[kinds.len() - 2..], ["login", "stop"], "{kinds:?}");
}

#[tokio::test]
async fn sidecar_restart_failure_is_503_before_touching_queue_or_lock() {
    // 全新装配：sidecar 为 detached 占位句柄；测试 HOME 下没有 worker.py，重新拉起必然失败
    let server = spawn_server().await;
    let st = server.state.clone();
    let project_id = common::project(&st, "前端").await.id;
    boss_mock::set_setting(&st, KEY_CDP_PORT, &boss_mock::free_port().await.to_string()).await;
    let err = service::ensure_sidecar(&st).await.err().expect("没有 worker.py 时重新拉起必然失败");
    assert_eq!(err.code, ErrorCode::SidecarUnavailable);
    let (status, body) = rest(&st, Method::POST, "/api/tasks/login", Some(&json!({}))).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], json!("SIDECAR_UNAVAILABLE"));
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());
    let (_, list) = rest(&st, Method::GET, &format!("/api/tasks?project_id={project_id}"), None).await;
    assert_eq!(list["data"]["items"], json!([]));
}

#[tokio::test]
async fn login_state_uses_persisted_expiry_after_restart_and_validates_project() {
    let server = spawn_server().await;
    let st = server.state.clone();
    let pid = common::project(&st, "后端").await.id;

    // 重启后（桶不在内存）：持久化到期在未来 → available 但 cookie_in_memory=false
    boss_mock::set_setting(&st, KEY_BOSS_ACCOUNT_ID, "42").await;
    boss_mock::set_setting(&st, &cookie_expires_key(pid), "2099-01-01T00:00:00+08:00").await;
    let (status, body) = rest(&st, Method::GET, "/api/login-state", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ls = &body["data"];
    assert_eq!(
        (ls["status"].clone(), ls["cookie_in_memory"].clone(), ls["can_collect"].clone(), ls["account_bound"].clone()),
        (json!("available"), json!(false), json!(true), json!(true))
    );
    assert_eq!(ls["cookie_expires_at"], json!("2099-01-01T00:00:00+08:00"));
    assert!(ls["browser"].is_null(), "重启后没有登记实例");

    // 指定方向；过期 → missing；未知方向 404；非法 project_id 400
    let (status, body) = rest(&st, Method::GET, &format!("/api/login-state?project_id={pid}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["project_id"], json!(pid));
    boss_mock::set_setting(&st, &cookie_expires_key(pid), "2000-01-01T00:00:00+08:00").await;
    let (_, body) = rest(&st, Method::GET, "/api/login-state", None).await;
    assert_eq!((body["data"]["status"].clone(), body["data"]["can_collect"].clone()), (json!("missing"), json!(false)));
    let (status, _) = rest(&st, Method::GET, "/api/login-state?project_id=999", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = rest(&st, Method::GET, "/api/login-state?project_id=abc", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = rest(&st, Method::POST, "/api/tasks/login", Some(&json!({ "project_id": 999 }))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "请求体指定未知方向");
    let (status, _) = rest(&st, Method::POST, "/api/tasks/login", Some(&json!({ "project_id": 0 }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 没有当前方向：current 的 login_state 为 null，login-state 404
    let fresh = spawn_server().await;
    let (_, body) = rest(&fresh.state, Method::GET, "/api/tasks/current", None).await;
    assert!(body["data"]["login_state"].is_null());
    let (status, _) = rest(&fresh.state, Method::GET, "/api/login-state", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
