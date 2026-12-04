//! 断点续采（PRD F-02-05 / AC-02-7；ARCH §7.6、§9.6）：`POST /api/tasks/collection/process-partial {file?}` 对假 sidecar 与
//! BOSS mock 验证：`process_partial` 命令形状 · 快照里详情完整者与补全详情的岗位即时入库 · 全部处理完删除快照 ·
//! 被停止 / 仍有待补时保留快照供下次再续 · 启动门禁（快照路径与结构 / 登录态 / 队列 / 浏览器锁）· 失败不动快照。
//! 不触碰真实 Chrome：`cdp.port` 指向 bind 后释放的端口，预检恒为 `Free`；假 pid 4242 永不进入 `close_instance`。
//! sidecar 侧（读取快照 / 回传 / 补详情 / 重写快照）由 `python crawler/worker.py --self-test` 覆盖。

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use bossagent_backend::browser_lock::{LockKind, Owner};
use bossagent_backend::bus::KIND_JOBS_UPDATED;
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::jobs::JobRepo;
use bossagent_backend::storage::repos::settings::{KEY_BOSS_ACCOUNT_ID, KEY_CDP_PORT};
use bossagent_backend::tasks::collection;
use bossagent_backend::tasks::login;
use bossagent_backend::tasks::service::TaskLimits;
use bossagent_backend::tasks::sidecar::{LoginState, SidecarErrorCode};
use bossagent_backend::util::normalize_path;
use bossagent_backend::zhipin::cookies::cookie_expires_key;
use common::boss_mock::{self, BossMock};
use common::fake_sidecar::{self, cookie, Step};
use common::jobs::item_json;
use common::mcp::{next_event, rest, spawn_server, wait_task_finished, Server};
use serde_json::{json, Value};

/// 未来的到期时间（2099 年）。
const FUTURE: &str = "2099-01-01T00:00:00+08:00";

// ---------------------------------------------------------------------------
// 装配
// ---------------------------------------------------------------------------

struct Fixture {
    _server: Server,
    state: AppState,
    project_id: i64,
    port: u16,
    boss: Arc<BossMock>,
    fake: fake_sidecar::Fake,
    /// 方向工作区的断点快照（`<workspace>/crawl_partial.json`）。
    path: PathBuf,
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

/// 装配：方向 + 空闲 CDP 端口 + BOSS mock + 假 sidecar；`partial` 为 `Some` 时先写快照（模拟上次停止 / 失败留下的文件）。
/// 剧本以闭包给出；`ignore_stop = true` 时假 sidecar 无视 `stop`（`STOP_TIMEOUT` 路径）。
async fn setup(boss_replies: Vec<Value>, steps: impl FnOnce(&AppState, i64) -> Vec<Step>, partial: Option<Value>, ignore_stop: bool) -> Fixture {
    let server = spawn_server().await;
    let mut state = server.state.clone();
    // 领域函数直接建方向：不拉起 Pi（本文件与 Pi 无关）；采集配置保持为空——断点续采不要求关键词 / 城市
    let project_id = common::project(&state, "后端").await.id;
    let port = boss_mock::free_port().await;
    boss_mock::set_setting(&state, KEY_CDP_PORT, &port.to_string()).await;
    let (boss, zhipin) = boss_mock::spawn_boss(boss_replies).await;
    state.zhipin = Arc::new(zhipin);
    let path = state.paths.project_workspace(project_id).join(collection::PARTIAL_FILE_NAME);
    if let Some(partial) = partial {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_string(&partial).unwrap()).unwrap();
    }
    let fake = fake_sidecar::spawn_with(steps(&state, project_id), ignore_stop);
    *state.sidecar.write().await = fake.client.clone();
    Fixture { _server: server, state, project_id, port, boss, fake, path }
}

/// 上次停止留下的快照：2 条详情完整（q 的 JD 不足，sidecar 不会再回传）、2 条待补详情及其列表卡片。
fn stopped_snapshot() -> Value {
    json!({
        "count": 2,
        "saved_at": "2026-12-04T00:00:00+08:00",
        "stopped": true,
        "jobs": [item_json("p", "Rust 岗位", "某公司", 120), item_json("q", "Rust 岗位", "某公司", 40)],
        "pending_details": ["e-x", "e-y"],
        "cards": { "e-x": { "encryptJobId": "e-x", "jobName": "Rust 补全" }, "e-y": { "encryptJobId": "e-y" } },
    })
}

/// 已登录（应用重启后的形态）：绑定账号 42 + 未来的持久化到期时间，桶不在内存。
async fn logged_in(state: &AppState, project_id: i64) {
    boss_mock::set_setting(state, KEY_BOSS_ACCOUNT_ID, "42").await;
    boss_mock::set_setting(state, &cookie_expires_key(project_id), FUTURE).await;
}

async fn start(state: &AppState, project_id: i64) -> (StatusCode, Value) {
    rest(state, Method::POST, "/api/tasks/collection/process-partial", Some(&json!({ "project_id": project_id }))).await
}

/// 等假 sidecar 收到指定命令（2 s）。
async fn wait_received(fake: &fake_sidecar::Fake, want: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !fake.received(want) {
        assert!(Instant::now() < deadline, "假 sidecar 未收到 {want}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn job_count(state: &AppState, project_id: i64) -> i64 {
    state.db.with_conn(move |c| JobRepo::count(c, project_id)).await.unwrap()
}

/// 等岗位库行数达到 `want`（5 s）：批次入库后 sidecar 剧本仍在跑时才停止。
async fn wait_job_count(state: &AppState, project_id: i64, want: i64) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while job_count(state, project_id).await != want {
        assert!(Instant::now() < deadline, "岗位库行数未在期限内达到 {want}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn log_text(state: &AppState, done: &Value) -> String {
    std::fs::read_to_string(state.paths.home.join(done["log_path"].as_str().unwrap())).expect("log file")
}

/// `GET /api/login-state` 的 `data.status`。
async fn login_status(state: &AppState, project_id: i64) -> Value {
    let (status, body) = rest(state, Method::GET, &format!("/api/login-state?project_id={project_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"]["status"].clone()
}

fn pending() -> Step {
    Step::LoginState(LoginState::Pending, Some(fake_sidecar::FAKE_PID), None)
}

// ---------------------------------------------------------------------------
// 用例
// ---------------------------------------------------------------------------

#[tokio::test]
async fn complete_jobs_and_fetched_details_are_ingested_then_the_snapshot_is_deleted() {
    let expires = "2027-01-10T00:00:00+08:00";
    let f = setup(
        vec![],
        |_, _| {
            vec![
                pending(),
                Step::LoginState(LoginState::Ok, None, Some(expires)),
                Step::Cookies(vec![cookie("wt2", fake_sidecar::SECRET_WT2, Some(expires)), cookie("__zp_stoken__", fake_sidecar::SECRET_STOKEN, None)]),
                Step::Log("读取断点快照 crawl_partial.json：详情完整 1 条，待补详情 2 条"),
                // 快照里详情完整者先回传；待补详情逐条补全后回传（JD 不足 / id 不合法的照常只计拒绝）
                Step::JobsBatch(vec![item_json("p", "Rust 岗位", "某公司", 120)]),
                Step::JobsBatch(vec![item_json("x", "Rust 补全", "某公司", 130), json!({ "boss_job_id": "bad" }), item_json("y", "Go 补全", "某公司", 50)]),
                // 全部处理完：done 不带 partial_file
                Step::CollectDone(json!({ "collected": 3, "added": 2, "detail_fetched": 2, "stopped": false }), None),
            ]
        },
        Some(stopped_snapshot()),
        false,
    )
    .await;
    let st = &f.state;
    let pid = f.project_id;
    logged_in(st, pid).await;
    let mut bus = st.bus.subscribe();

    // 启动：running 视图；params 记录模式、快照路径（相对 HOME）、待补条数、端口与预检结论；空配置也可启动
    let (status, body) = start(st, pid).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    assert_eq!((data["status"].clone(), data["kind"].clone()), (json!("running"), json!("collection")));
    let id = data["id"].as_i64().unwrap();
    assert_eq!(data["params"], json!({ "mode": "process_partial", "file": format!("projects/p_{pid}/crawl_partial.json"), "pending_details": 2, "port": f.port, "reuse_instance": false }));
    wait_received(&f.fake, "process_partial").await;

    // 命令：id / 快照绝对路径 / profile / 端口；不带 collect 的字段
    let cmd = f.fake.process_partial_command().unwrap();
    assert_eq!(cmd["id"], json!(format!("process-partial-{id}")));
    assert_eq!(normalize_path(Path::new(cmd["file"].as_str().unwrap())), normalize_path(&f.path));
    assert_eq!(cmd["chrome_profile"], json!(login::profile_dir(st, pid).to_string_lossy()));
    assert_eq!(cmd["port"], json!(f.port));
    for absent in ["keywords", "cities", "filters", "limits", "existing_job_ids"] {
        assert!(cmd.get(absent).is_none(), "{absent} 不应出现在 process_partial 命令里：{cmd}");
    }
    assert!(!f.fake.received("collect"));

    let done = wait_task_finished(st, id).await;
    assert_eq!(done["status"], json!("done"));
    assert!(done["error_code"].is_null());

    // jobs.updated：每批一条
    let e1 = next_event(&mut bus, KIND_JOBS_UPDATED);
    assert_eq!((e1.project_id, e1.payload["inserted"].clone()), (Some(pid), json!(1)));
    assert_eq!(next_event(&mut bus, KIND_JOBS_UPDATED).payload, json!({ "reason": "collection", "inserted": 1, "updated": 0, "rejected": 2 }));

    // 终态统计：sidecar 的计数 + 入库累计；快照已全部处理 → 不再有 partial_file / 待补
    let stats = &done["stats"];
    assert_eq!((stats["collected"].clone(), stats["added"].clone(), stats["detail_fetched"].clone(), stats["stopped"].clone()), (json!(3), json!(2), json!(2), json!(false)));
    assert_eq!(
        stats["ingest"],
        json!({ "received": 4, "accepted": 2, "rejected": 2, "inserted": 2, "updated": 0, "refreshed": 0, "rejected_invalid": 1, "rejected_incomplete": 1, "rejected_blacklist": 0, "rejected_other": 0, "duplicates": 0 })
    );
    assert_eq!((stats["partial_file"].is_null(), stats["pending_details"].clone()), (true, json!(0)));
    assert_eq!(job_count(st, pid).await, 2);

    // 全部处理完：快照删除；日志说明
    assert!(!f.path.exists(), "全部处理完的快照应被删除");
    let text = log_text(st, &done);
    let has = |s: &str| text.contains(s);
    assert!(has(&format!("断点续采任务开始：读取 projects/p_{pid}/crawl_partial.json，待补详情 2 条")) && has("Chrome 已启动（pid 4242"), "{text}");
    assert!(has("批次入库 1 条：新增 1、更新 0、拒绝 0") && has("岗位 bad 未入库：") && has("断点快照已全部处理，删除 crawl_partial.json"), "{text}");
    assert!(!has("partial 文件入库"), "没有重写的快照：{text}");

    // 终态刷新桶与账号复核同采集
    let bucket = st.cookies.get(pid).expect("bucket");
    assert_eq!((bucket.account_id, bucket.expires_at.as_deref()), (Some(42), Some(expires)));
    assert_eq!(f.boss.hits(), 1);
    assert!(has("采集账号与已绑定账号一致（42），方向 Cookie 桶已刷新"));
    for secret in fake_sidecar::SECRETS {
        assert!(!text.contains(secret), "cookie 值 {secret} 泄漏到任务日志");
    }
    fake_sidecar::assert_no_secrets_everywhere(st);
    assert!(st.browsers.get(f.port).is_some() && st.tasks.current().is_none() && st.browser_lock.holder().is_none());

    // 审计：collection.process_partial 一条，target 为任务 id
    let rows = audit_rows(st, collection::AUDIT_PROCESS_PARTIAL).await;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].0.as_deref(), rows[0].1.as_str()), (Some(id.to_string().as_str()), "ok"));
    assert_eq!(serde_json::from_str::<Value>(&rows[0].2).unwrap(), json!({ "file": format!("projects/p_{pid}/crawl_partial.json"), "pending_details": 2 }));
}

#[tokio::test]
async fn snapshot_is_kept_when_stopped_or_pending_remain_until_a_later_run_finishes_it() {
    let f = setup(
        vec![],
        |st, pid| {
            // 补到一半被停止：sidecar 停止前重写快照并带上 partial_file
            let path = st.paths.project_workspace(pid).join(collection::PARTIAL_FILE_NAME).to_string_lossy().into_owned();
            vec![pending(), Step::JobsBatch(vec![item_json("x", "Rust 补全", "某公司", 130)]), Step::SleepWithPartial(Duration::from_secs(60), path)]
        },
        Some(stopped_snapshot()),
        false,
    )
    .await;
    let st = &f.state;
    let pid = f.project_id;
    logged_in(st, pid).await;

    let (status, body) = start(st, pid).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first = body["data"]["id"].as_i64().unwrap();
    wait_received(&f.fake, "process_partial").await;
    wait_job_count(st, pid, 1).await;
    // sidecar 把快照重写成剩余内容（已补全但未发出的 y + 仍待补的 e-z）后 Rust 才读它：这里在停止前替换文件模拟重写
    let rewritten = json!({ "count": 1, "saved_at": "2026-12-04T01:00:00+08:00", "stopped": true, "jobs": [item_json("y", "Go 补全", "某公司", 120)], "pending_details": ["e-z"], "cards": { "e-z": { "encryptJobId": "e-z" } } });
    std::fs::write(&f.path, serde_json::to_string(&rewritten).unwrap()).unwrap();
    let (status, body) = rest(st, Method::POST, &format!("/api/tasks/{first}/stop"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // 停止确认：快照里未发出的岗位入库，文件保留并记下剩余待补
    let done = wait_task_finished(st, first).await;
    assert_eq!(done["status"], json!("stopped"));
    assert_eq!(done["stats"]["stopped"], json!(true));
    assert_eq!(done["stats"]["ingest"]["inserted"], json!(2));
    assert_eq!((done["stats"]["partial_file"].clone(), done["stats"]["pending_details"].clone()), (json!(format!("projects/p_{pid}/crawl_partial.json")), json!(1)));
    assert_eq!(job_count(st, pid).await, 2);
    assert!(f.path.is_file(), "被停止的断点续采保留快照");
    assert!(log_text(st, &done).contains("partial 文件入库 1 条：新增 1、更新 0、拒绝 0"));

    // 第二次：带上次的 stats.partial_file 启动；没有待补了（sidecar 回 done 不带 partial_file）→ 快照删除
    let fake2 = fake_sidecar::spawn(vec![pending(), Step::JobsBatch(vec![item_json("z", "Rust 新补全", "某公司", 120)]), Step::CollectDone(json!({ "collected": 1, "added": 1, "detail_fetched": 1, "stopped": false }), None)]);
    *st.sidecar.write().await = fake2.client.clone();
    let rel = format!("projects/p_{pid}/crawl_partial.json");
    let (status, body) = rest(st, Method::POST, "/api/tasks/collection/process-partial", Some(&json!({ "project_id": pid, "file": rel }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let second = body["data"]["id"].as_i64().unwrap();
    assert_eq!((body["data"]["params"]["file"].clone(), body["data"]["params"]["pending_details"].clone()), (json!(rel), json!(1)));
    wait_received(&fake2, "process_partial").await;
    let done = wait_task_finished(st, second).await;
    assert_eq!(done["status"], json!("done"));
    assert_eq!((done["stats"]["partial_file"].is_null(), done["stats"]["ingest"]["inserted"].clone()), (true, json!(1)));
    assert_eq!(job_count(st, pid).await, 3);
    assert!(!f.path.exists(), "第二次全部处理完：快照删除");
    assert!(log_text(st, &done).contains("断点快照已全部处理，删除 crawl_partial.json"));
    assert_eq!(audit_rows(st, collection::AUDIT_PROCESS_PARTIAL).await.len(), 2);

    // 第三次：没有快照 → 404
    let (status, body) = start(st, pid).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], json!("NOT_FOUND"));
}

#[tokio::test]
async fn start_validates_the_snapshot_login_state_and_contended_resources() {
    let f = setup(vec![], |_, _| vec![Step::Sleep(Duration::from_secs(60))], None, false).await;
    let st = &f.state;
    let pid = f.project_id;
    let rel = format!("projects/p_{pid}/crawl_partial.json");

    // 没有快照：404，不占队列与锁
    let (status, body) = start(st, pid).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::NOT_FOUND, json!("NOT_FOUND")));
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());

    // 快照不合法：非 JSON / 缺 jobs → 400 VALIDATION
    std::fs::create_dir_all(f.path.parent().unwrap()).unwrap();
    std::fs::write(&f.path, "{nope").unwrap();
    let (status, body) = start(st, pid).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], json!("VALIDATION"));
    assert!(body["message"].as_str().unwrap().contains("JSON"), "{}", body["message"]);
    std::fs::write(&f.path, r#"{"pending_details": []}"#).unwrap();
    let (status, body) = start(st, pid).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    std::fs::write(&f.path, r#"{"jobs": [], "pending_details": []}"#).unwrap();

    // file 越界 / 类型不对 / 方向不存在
    let (status, body) = rest(st, Method::POST, "/api/tasks/collection/process-partial", Some(&json!({ "project_id": pid, "file": "projects/p_9999/crawl_partial.json" }))).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::BAD_REQUEST, json!("VALIDATION")));
    let (status, body) = rest(st, Method::POST, "/api/tasks/collection/process-partial", Some(&json!({ "project_id": pid, "file": 7 }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _) = rest(st, Method::POST, "/api/tasks/collection/process-partial", Some(&json!({ "project_id": 9999 }))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 未登录：409 LOGIN_REQUIRED{missing}，不下发命令、快照不动
    let (status, body) = start(st, pid).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!((body["code"].clone(), body["details"]["login_state"].clone()), (json!("LOGIN_REQUIRED"), json!("missing")));
    assert!(f.path.is_file() && !f.fake.received("process_partial"));
    assert_eq!(audit_rows(st, collection::AUDIT_PROCESS_PARTIAL).await.len(), 0);

    // 已登录：空配置也能启动（不校验关键词 / 城市）
    logged_in(st, pid).await;
    let (status, body) = start(st, pid).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["data"]["id"].as_i64().unwrap();
    assert_eq!((body["data"]["params"]["mode"].clone(), body["data"]["params"]["file"].clone()), (json!("process_partial"), json!(rel)));
    wait_received(&f.fake, "process_partial").await;
    assert_eq!(normalize_path(Path::new(f.fake.process_partial_command().unwrap()["file"].as_str().unwrap())), normalize_path(&f.path));

    // 进行中：再次断点续采 / 启动登录 → 409 TASK_RUNNING；锁由任务持有（启动采集先被空配置 400 VALIDATION 挡住，不影响运行中的任务）
    for (uri, body) in [("/api/tasks/collection/process-partial", json!({ "project_id": pid })), ("/api/tasks/login", json!({}))] {
        let (status, body) = rest(st, Method::POST, uri, Some(&body)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{uri}");
        assert_eq!((body["code"].clone(), body["details"]["current"]["id"].clone()), (json!("TASK_RUNNING"), json!(id)));
    }
    let (status, body) = rest(st, Method::POST, "/api/tasks/collection", Some(&json!({ "project_id": pid }))).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::BAD_REQUEST, json!("VALIDATION")));
    assert_eq!(st.tasks.current().map(|t| t.id), Some(id), "采集的 400 不影响运行中的断点续采");
    assert_eq!(st.browser_lock.holder().map(|h| h.kind), Some(LockKind::Collection));

    // 停止后槽位与锁释放；假 sidecar 的停止确认不带 partial_file，被停止的任务同样不删快照
    let _ = rest(st, Method::POST, "/api/tasks/current/stop", None).await;
    let done = wait_task_finished(st, id).await;
    assert_eq!(done["status"], json!("stopped"));
    assert!(f.path.is_file(), "被停止的断点续采不删快照");

    // 浏览器锁被他处持有：409 BROWSER_BUSY，槽位不遗留
    let guard = st.browser_lock.try_acquire(Owner::new(LockKind::Login, pid, Some(99), None), &st.task_events).unwrap();
    let (status, body) = start(st, pid).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!((body["code"].clone(), body["details"]["holder"]["kind"].clone()), (json!("BROWSER_BUSY"), json!("login")));
    assert!(st.tasks.current().is_none(), "早期失败释放槽位");
    drop(guard);

    // 只有真正启动的那一次入库与审计
    let (_, list) = rest(st, Method::GET, &format!("/api/tasks?project_id={pid}"), None).await;
    assert_eq!(list["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(audit_rows(st, collection::AUDIT_PROCESS_PARTIAL).await.len(), 1);
}

#[tokio::test]
async fn failures_keep_the_snapshot_for_the_next_run() {
    // 登录态失效：任务失败、快照不动；登录态作废后再启动 409
    let f = setup(vec![], |_, _| vec![pending(), Step::Error(SidecarErrorCode::CookieExpired, "verify_logged_in failed")], Some(stopped_snapshot()), false).await;
    let st = &f.state;
    let pid = f.project_id;
    logged_in(st, pid).await;
    let (status, body) = start(st, pid).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let done = wait_task_finished(st, body["data"]["id"].as_i64().unwrap()).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("COOKIE_EXPIRED")));
    assert!(f.path.is_file() && done["stats"].is_null());
    assert_eq!(login_status(st, pid).await, json!("missing"));
    let (status, body) = start(st, pid).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::CONFLICT, json!("LOGIN_REQUIRED")));

    // stop 后 sidecar 不确认：STOP_TIMEOUT，快照不动，sidecar 被结束 → 下次启动 503
    let mut f2 = setup(vec![], |_, _| vec![Step::Sleep(Duration::from_secs(60))], Some(stopped_snapshot()), true).await;
    f2.state.task_limits = TaskLimits { stop_reply_deadline: Duration::from_millis(300), ..TaskLimits::default() };
    let st2 = &f2.state;
    logged_in(st2, f2.project_id).await;
    let (status, body) = start(st2, f2.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["data"]["id"].as_i64().unwrap();
    wait_received(&f2.fake, "process_partial").await;
    let (status, _) = rest(st2, Method::POST, &format!("/api/tasks/{id}/stop"), None).await;
    assert_eq!(status, StatusCode::OK);
    let done = wait_task_finished(st2, id).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("STOP_TIMEOUT")));
    assert!(f2.path.is_file(), "STOP_TIMEOUT 不删快照");
    assert!(!st2.sidecar.read().await.running());
    let (status, body) = start(st2, f2.project_id).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], json!("SIDECAR_UNAVAILABLE"));
    assert!(st2.tasks.current().is_none() && st2.browser_lock.holder().is_none());
}
