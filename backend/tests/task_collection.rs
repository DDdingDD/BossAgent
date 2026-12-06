//! 采集任务执行器（ARCH §7.6、§8.3、§9.6、§11.5；ADR-023 入队时序）对假 sidecar 与 BOSS mock 验证：
//! 批次即时入库并发 `jobs.updated` · 终态刷新 Cookie 桶与账号复核 · 中途 stop → `stopped` 已入库保留 ·
//! partial 文件入库 / 越界忽略 · 二次采集只带列表字段并用库中 JD 补齐 · `COOKIE_EXPIRED` / `VERIFY_PAGE` /
//! `STOP_TIMEOUT` / `SIDECAR_PROTOCOL` / `TIMEOUT` · 启动门禁（配置 / 登录态 / 队列 / 浏览器锁）· 入库评分带已确认画像。
//! 不触碰真实 Chrome：`cdp.port` 指向 bind 后释放的端口，预检恒为 `Free`；假 pid 4242 永不进入 `close_instance`。
//! BOSS mock 与端口 / 设置小工具见 `common::boss_mock`；假 sidecar 与「cookie 值不落盘」断言见 `common::fake_sidecar`。

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use bossagent_backend::browser_lock::{LockKind, Owner};
use bossagent_backend::bus::KIND_JOBS_UPDATED;
use bossagent_backend::profile::items::{self, NewItem, StatusChange};
use bossagent_backend::scoring::coarse::FIT_PRIORITY;
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::jobs::{JobRepo, JobRow};
use bossagent_backend::storage::repos::settings::{KEY_BOSS_ACCOUNT_ID, KEY_CDP_PORT};
use bossagent_backend::tasks::collection;
use bossagent_backend::tasks::login::{self, AUDIT_ACCOUNT_MISMATCH};
use bossagent_backend::tasks::service::TaskLimits;
use bossagent_backend::tasks::sidecar::{LoginState, SidecarErrorCode};
use bossagent_backend::util::now_iso;
use bossagent_backend::zhipin::cookies::{cookie_expires_key, CookieBucket};
use common::boss_mock::{self, BossMock};
use common::fake_sidecar::{self, cookie, progress, Step};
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
    setup_with(boss_replies, |_, _| steps, false).await
}

/// 剧本以闭包给出（可在拿到 `AppState` / 方向 id 后再构造，例如 partial 文件要写进方向工作区）；
/// `ignore_stop = true` 时假 sidecar 无视 `stop`（`STOP_TIMEOUT` 路径）。
async fn setup_with(boss_replies: Vec<Value>, steps: impl FnOnce(&AppState, i64) -> Vec<Step>, ignore_stop: bool) -> Fixture {
    let server = spawn_server().await;
    let mut state = server.state.clone();
    // 领域函数直接建方向：不拉起 Pi（本文件与 Pi 无关）
    let project_id = common::project(&state, "后端").await.id;
    let port = boss_mock::free_port().await;
    boss_mock::set_setting(&state, KEY_CDP_PORT, &port.to_string()).await;
    let (boss, zhipin) = boss_mock::spawn_boss(boss_replies).await;
    state.zhipin = Arc::new(zhipin);
    let fake = fake_sidecar::spawn_with(steps(&state, project_id), ignore_stop);
    *state.sidecar.write().await = fake.client.clone();
    Fixture { _server: server, state, project_id, port, boss, fake }
}

/// 方向采集配置：1 个关键词 × 1 个城市，上限 60（其余取默认）。
async fn configure(state: &AppState, project_id: i64) {
    let patch = json!({ "keywords": ["Rust"], "cities": { "上海": 101020100 }, "limits": { "max_jobs": 60 } });
    let (status, body) = rest(state, Method::PUT, &format!("/api/projects/{project_id}/config"), Some(&patch)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// 已登录（应用重启后的形态）：绑定账号 42 + 未来的持久化到期时间，桶不在内存。
async fn logged_in(state: &AppState, project_id: i64, expires_at: &str) {
    boss_mock::set_setting(state, KEY_BOSS_ACCOUNT_ID, "42").await;
    boss_mock::set_setting(state, &cookie_expires_key(project_id), expires_at).await;
}

async fn start(state: &AppState, project_id: i64) -> (StatusCode, Value) {
    rest(state, Method::POST, "/api/tasks/collection", Some(&json!({ "project_id": project_id }))).await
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

async fn job(state: &AppState, project_id: i64, boss_job_id: &str) -> JobRow {
    let boss_job_id = boss_job_id.to_owned();
    state.db.with_conn(move |c| JobRepo::get_by_boss_id(c, project_id, &boss_job_id)).await.unwrap().expect("row")
}

fn log_text(state: &AppState, done: &Value) -> String {
    std::fs::read_to_string(state.paths.home.join(done["log_path"].as_str().unwrap())).expect("log file")
}

/// `GET /api/login-state` 的 `data`。
async fn login_view(state: &AppState, project_id: i64) -> Value {
    let (status, body) = rest(state, Method::GET, &format!("/api/login-state?project_id={project_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"].clone()
}

fn pending() -> Step {
    Step::LoginState(LoginState::Pending, Some(fake_sidecar::FAKE_PID), None)
}

// ---------------------------------------------------------------------------
// 用例
// ---------------------------------------------------------------------------

#[tokio::test]
async fn batches_are_ingested_immediately_publish_jobs_updated_and_refresh_the_bucket() {
    let expires = "2027-01-10T00:00:00+08:00";
    let f = setup(
        vec![],
        vec![
            pending(),
            Step::LoginState(LoginState::Ok, None, Some(expires)),
            Step::Cookies(vec![cookie("wt2", fake_sidecar::SECRET_WT2, Some(expires)), cookie("__zp_stoken__", fake_sidecar::SECRET_STOKEN, None), cookie("__guid", "STAT-VALUE", None)]),
            Step::Log("组合开始：Rust / 上海"),
            Step::Progress(progress(0, 0, 3, 3, 1)),
            // 不合法条目只计拒绝，不影响同批其他条目
            Step::JobsBatch(vec![item_json("a", "Rust 开发", "某公司", 120), item_json("b", "Go 开发", "某公司", 120), json!({ "boss_job_id": "bad" }), item_json("c", "Java 开发", "某公司", 120)]),
            Step::Progress(progress(0, 0, 5, 5, 2)),
            // a 再次出现 → 更新；d 的 JD 不足 100 字 → 不入库
            Step::JobsBatch(vec![item_json("a", "资深 Rust 开发", "某公司", 150), item_json("d", "Rust 开发", "某公司", 50), item_json("e", "Java 开发", "某公司", 120)]),
            Step::CollectDone(json!({ "collected": 5, "added": 5, "detail_fetched": 5, "stopped": false }), None),
        ],
    )
    .await;
    let st = &f.state;
    configure(st, f.project_id).await;
    logged_in(st, f.project_id, FUTURE).await;
    let mut bus = st.bus.subscribe();

    // 启动：running 视图；params 记录端口、预检结论、配置与已入库条数
    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    assert_eq!((data["status"].clone(), data["kind"].clone()), (json!("running"), json!("collection")));
    assert_eq!(
        data["params"],
        json!({ "port": f.port, "reuse_instance": false, "keywords": ["Rust"], "cities": ["上海"], "filters": {}, "limits": { "new_job_target": 40, "max_jobs": 60, "max_scrolls": 30 }, "existing_jobs": 0 })
    );
    let id = data["id"].as_i64().unwrap();
    wait_received(&f.fake, "collect").await;

    // collect 命令：与 worker.py 协议一致；库为空时不带 existing_job_ids
    let cmd = f.fake.collect_command().unwrap();
    assert_eq!(cmd["id"], json!(format!("collect-{id}")));
    assert_eq!(cmd["port"], json!(f.port));
    assert_eq!(cmd["chrome_profile"], json!(login::profile_dir(st, f.project_id).to_string_lossy()));
    assert_eq!(cmd["keywords"], json!(["Rust"]));
    assert_eq!(cmd["cities"], json!({ "上海": 101020100 }));
    assert_eq!(cmd["filters"], json!({ "position": "", "jobType": "", "salary": "", "experience": "", "degree": "", "industry": "", "scale": "", "stage": "" }));
    assert_eq!(cmd["limits"], json!({ "new_job_target": 40, "max_jobs": 60, "max_scrolls": 30 }));
    assert!(cmd.get("existing_job_ids").is_none(), "库为空时不带 existing_job_ids：{cmd}");

    let done = wait_task_finished(st, id).await;
    assert_eq!(done["status"], json!("done"));
    assert!(done["error_code"].is_null() && done["error_message"].is_null());

    // jobs.updated：每批一条（方向级），计数为本批
    let e1 = next_event(&mut bus, KIND_JOBS_UPDATED);
    assert_eq!((e1.project_id, e1.payload.clone()), (Some(f.project_id), json!({ "reason": "collection", "inserted": 3, "updated": 0, "rejected": 1 })));
    let e2 = next_event(&mut bus, KIND_JOBS_UPDATED);
    assert_eq!(e2.payload, json!({ "reason": "collection", "inserted": 1, "updated": 1, "rejected": 1 }));

    // 终态统计：sidecar 的采集计数 + Rust 的入库累计
    let stats = &done["stats"];
    assert_eq!((stats["collected"].clone(), stats["added"].clone(), stats["detail_fetched"].clone(), stats["stopped"].clone()), (json!(5), json!(5), json!(5), json!(false)));
    assert_eq!(
        stats["ingest"],
        json!({ "received": 7, "accepted": 5, "rejected": 2, "inserted": 4, "updated": 1, "refreshed": 0, "rejected_invalid": 1, "rejected_incomplete": 1, "rejected_blacklist": 0, "rejected_other": 0, "duplicates": 0 })
    );
    assert_eq!((stats["partial_file"].is_null(), stats["pending_details"].clone()), (true, json!(0)));

    // 岗位库：4 行；a 取更新的标题与更长的 JD；粗评分为关键词命中后的结果
    assert_eq!(job_count(st, f.project_id).await, 4);
    let a = job(st, f.project_id, "a").await;
    assert_eq!((a.title.as_str(), a.description.chars().count()), ("资深 Rust 开发", 150));
    assert!(a.coarse_score.is_some_and(|s| s > 1.0), "Rust 岗位对 Rust 关键词应有命中加分：{:?}", a.coarse_score);
    let (status, body) = rest(st, Method::GET, &format!("/api/jobs?project_id={}", f.project_id), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["total"], json!(4));

    // 终态刷新桶：到期取 cookies 的最大值；账号复核 getUserInfo 一次且与绑定一致
    let bucket = st.cookies.get(f.project_id).expect("bucket");
    assert_eq!((bucket.account_id, bucket.expires_at.as_deref()), (Some(42), Some(expires)));
    assert_eq!(boss_mock::get_setting(st, &cookie_expires_key(f.project_id)).await.as_deref(), Some(expires));
    assert_eq!(f.boss.hits(), 1);

    // Chrome 实例按 pending pid 登记；锁与槽位释放
    let inst = st.browsers.get(f.port).expect("registered instance");
    assert_eq!((inst.pid, inst.project_id), (fake_sidecar::FAKE_PID, f.project_id));
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());

    // 日志：开始行 + 入库汇总 + 逐条拒绝 + cookie 名；不含 cookie 值
    let text = log_text(st, &done);
    let has = |s: &str| text.contains(s);
    assert!(has("采集任务开始：1 个关键词 × 1 个城市，本次最多抓取 60 个岗位") && has("Chrome 已启动（pid 4242") && has("已导出 3 项 Cookie（wt2、__zp_stoken__、__guid）"), "{text}");
    assert!(has("批次入库 3 条：新增 3、更新 0、拒绝 1") && has("岗位 bad 未入库：") && has("（INVALID）"), "{text}");
    assert!(has("批次入库 2 条：新增 1、更新 1、拒绝 1") && has("岗位 d 未入库：") && has("（INCOMPLETE_DETAIL）"), "{text}");
    assert!(has("采集账号与已绑定账号一致（42），方向 Cookie 桶已刷新"), "{text}");
    for secret in fake_sidecar::SECRETS {
        assert!(!text.contains(secret), "cookie 值 {secret} 泄漏到任务日志");
    }
    fake_sidecar::assert_no_secrets_everywhere(st);

    // 审计：collection.start 一条，target 为任务 id
    let rows = audit_rows(st, collection::AUDIT_COLLECTION_START).await;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].0.as_deref(), rows[0].1.as_str()), (Some(id.to_string().as_str()), "ok"));
    assert_eq!(serde_json::from_str::<Value>(&rows[0].2).unwrap(), json!({ "keywords": ["Rust"], "cities": ["上海"], "max_jobs": 60 }));
}

#[tokio::test]
async fn stop_keeps_ingested_rows_and_the_next_run_refreshes_existing_jobs_from_the_db() {
    let f = setup(vec![], vec![pending(), Step::JobsBatch(vec![item_json("a", "Rust 开发", "某公司", 120), item_json("b", "Go 开发", "某公司", 120), item_json("c", "Java 开发", "某公司", 120)]), Step::Sleep(Duration::from_secs(60))]).await;
    let st = &f.state;
    configure(st, f.project_id).await;
    logged_in(st, f.project_id, FUTURE).await;

    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first = body["data"]["id"].as_i64().unwrap();
    wait_received(&f.fake, "collect").await;
    wait_job_count(st, f.project_id, 3).await;
    let (status, body) = rest(st, Method::POST, "/api/tasks/current/stop", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["stopping"].clone(), body["data"]["task"]["id"].clone()), (json!(true), json!(first)));

    // 停止确认：stats.stopped=true → stopped，已入库的岗位保留
    let done = wait_task_finished(st, first).await;
    assert_eq!(done["status"], json!("stopped"));
    assert!(done["error_code"].is_null());
    assert_eq!(done["stats"]["stopped"], json!(true));
    assert_eq!(done["stats"]["ingest"]["inserted"], json!(3));
    assert_eq!((done["stats"]["partial_file"].is_null(), done["stats"]["pending_details"].clone()), (true, json!(0)));
    assert_eq!(job_count(st, f.project_id).await, 3, "停止不回滚已入库岗位");
    assert!(f.fake.stop_commands()[0]["id"].is_null(), "对整个 sidecar 置停止标志");
    // sidecar 未导出 Cookie（没有 cookies 事件）：沿用内存桶并记 warn；登录态不受影响
    assert!(st.cookies.get(f.project_id).is_none());
    assert!(log_text(st, &done).contains("sidecar 未导出 Cookie，沿用内存中的方向桶"));
    let before = job(st, f.project_id, "a").await;

    // 第二次采集：已入库 3 条只带列表字段（FAST 路径）→ 用库中 JD 补齐后更新；新岗位 1 条照常入库
    let fake2 = fake_sidecar::spawn(vec![
        pending(),
        Step::JobsBatch(vec![item_json("a", "资深 Rust 开发", "某公司", 0), item_json("b", "Go 开发", "某公司", 0), item_json("c", "Java 开发", "某公司", 0), item_json("n", "Rust 新岗位", "某公司", 130)]),
        // 只导出统计类 cookie（缺 wt2）：桶不完整，沿用内存桶
        Step::Cookies(vec![cookie("__guid", "STAT-VALUE", None)]),
        Step::CollectDone(json!({ "collected": 4, "added": 1, "detail_fetched": 1, "stopped": false }), None),
    ]);
    *st.sidecar.write().await = fake2.client.clone();
    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let second = body["data"]["id"].as_i64().unwrap();
    assert_eq!(body["data"]["params"]["existing_jobs"], json!(3));
    wait_received(&fake2, "collect").await;
    assert_eq!(fake2.collect_command().unwrap()["existing_job_ids"], json!(["c", "b", "a"]), "最近可见的在前");

    let done = wait_task_finished(st, second).await;
    assert_eq!(done["status"], json!("done"));
    assert_eq!(
        done["stats"]["ingest"],
        json!({ "received": 4, "accepted": 4, "rejected": 0, "inserted": 1, "updated": 3, "refreshed": 3, "rejected_invalid": 0, "rejected_incomplete": 0, "rejected_blacklist": 0, "rejected_other": 0, "duplicates": 0 })
    );
    assert_eq!(job_count(st, f.project_id).await, 4);
    let after = job(st, f.project_id, "a").await;
    assert_eq!(after.title, "资深 Rust 开发");
    assert_eq!(after.description, before.description, "空 JD 不覆盖库中 JD");
    assert_eq!(after.coarse_score, before.coarse_score, "补齐 JD 后评分不退化");
    assert_eq!((after.first_seen_at, after.is_new), (before.first_seen_at, before.is_new));
    // 桶不完整：沿用（内存里没有 → 仍没有），登录态仍可用
    assert!(st.cookies.get(f.project_id).is_none());
    assert!(log_text(st, &done).contains("sidecar 导出的 Cookie 不完整（导出的 Cookie 中缺少 wt2），沿用内存中的方向桶"));
    assert_eq!(login_view(st, f.project_id).await["status"], json!("available"));
    fake_sidecar::assert_no_secrets_everywhere(st);
}

#[tokio::test]
async fn partial_file_of_a_stopped_run_is_ingested_and_reported_for_process_partial() {
    let f = setup_with(
        vec![],
        |st, pid| {
            let workspace = st.paths.project_workspace(pid);
            std::fs::create_dir_all(&workspace).unwrap();
            let partial = json!({
                "count": 2,
                "saved_at": "2026-12-04T00:00:00+08:00",
                "stopped": true,
                "jobs": [item_json("p", "Rust 岗位", "某公司", 120), item_json("q", "Rust 岗位", "某公司", 40)],
                "pending_details": ["e-x", "e-y"],
            });
            let path = workspace.join("crawl_partial.json");
            std::fs::write(&path, serde_json::to_string(&partial).unwrap()).unwrap();
            vec![pending(), Step::JobsBatch(vec![item_json("a", "Rust 开发", "某公司", 120)]), Step::SleepWithPartial(Duration::from_secs(60), path.to_string_lossy().into_owned())]
        },
        false,
    )
    .await;
    let st = &f.state;
    configure(st, f.project_id).await;
    logged_in(st, f.project_id, FUTURE).await;

    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["data"]["id"].as_i64().unwrap();
    wait_received(&f.fake, "collect").await;
    wait_job_count(st, f.project_id, 1).await;
    let _ = rest(st, Method::POST, "/api/tasks/current/stop", None).await;

    // sidecar 停止前落盘的断点文件：合法条目入库，不合法条目只计拒绝；文件保留给 process_partial
    let done = wait_task_finished(st, id).await;
    assert_eq!(done["status"], json!("stopped"));
    assert_eq!(done["stats"]["stopped"], json!(true));
    assert_eq!(
        done["stats"]["ingest"],
        json!({ "received": 3, "accepted": 2, "rejected": 1, "inserted": 2, "updated": 0, "refreshed": 0, "rejected_invalid": 0, "rejected_incomplete": 1, "rejected_blacklist": 0, "rejected_other": 0, "duplicates": 0 })
    );
    assert_eq!(done["stats"]["partial_file"], json!(format!("projects/p_{}/crawl_partial.json", f.project_id)));
    assert_eq!(done["stats"]["pending_details"], json!(2));
    assert_eq!(job_count(st, f.project_id).await, 2);
    assert!(st.paths.project_workspace(f.project_id).join("crawl_partial.json").is_file(), "Rust 不删断点文件");
    let text = log_text(st, &done);
    assert!(text.contains("partial 文件入库 1 条：新增 1、更新 0、拒绝 1") && text.contains("岗位 q 未入库："), "{text}");
}

#[tokio::test]
async fn partial_file_outside_the_workspace_is_ignored_with_a_warning() {
    let outside = tempfile::tempdir().unwrap();
    let file = outside.path().join("crawl_partial.json");
    std::fs::write(&file, serde_json::to_string(&json!({ "jobs": [item_json("z", "Rust 岗位", "某公司", 120)], "pending_details": ["e-z"] })).unwrap()).unwrap();
    let f = setup_with(
        vec![],
        move |_, _| vec![pending(), Step::JobsBatch(vec![item_json("a", "Rust 开发", "某公司", 120)]), Step::SleepWithPartial(Duration::from_secs(60), file.to_string_lossy().into_owned())],
        false,
    )
    .await;
    let st = &f.state;
    configure(st, f.project_id).await;
    logged_in(st, f.project_id, FUTURE).await;

    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["data"]["id"].as_i64().unwrap();
    wait_received(&f.fake, "collect").await;
    wait_job_count(st, f.project_id, 1).await;
    let _ = rest(st, Method::POST, "/api/tasks/current/stop", None).await;

    // sidecar 报的路径不在方向工作区内：不读、不入库，只记 warn
    let done = wait_task_finished(st, id).await;
    assert_eq!(done["status"], json!("stopped"));
    assert_eq!((done["stats"]["partial_file"].is_null(), done["stats"]["pending_details"].clone()), (true, json!(0)));
    assert_eq!(done["stats"]["ingest"]["inserted"], json!(1));
    assert_eq!(job_count(st, f.project_id).await, 1);
    assert!(log_text(st, &done).contains("partial_file 不在方向工作区内，已忽略"));
}

#[tokio::test]
async fn cookie_expired_fails_the_task_invalidates_login_state_and_blocks_the_next_start() {
    let f = setup(vec![], vec![pending(), Step::JobsBatch(vec![item_json("a", "Rust 开发", "某公司", 120)]), Step::Error(SidecarErrorCode::CookieExpired, "verify_logged_in failed")]).await;
    let st = &f.state;
    configure(st, f.project_id).await;
    logged_in(st, f.project_id, FUTURE).await;
    st.cookies.put(CookieBucket::from_export(f.project_id, vec![cookie("wt2", fake_sidecar::SECRET_WT2, Some(FUTURE))], &now_iso()).unwrap());

    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["data"]["id"].as_i64().unwrap();
    let done = wait_task_finished(st, id).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("COOKIE_EXPIRED")));
    assert_eq!(done["stats"]["ingest"]["inserted"], json!(1), "失败前已入库的岗位保留");
    assert_eq!(job_count(st, f.project_id).await, 1);

    // 登录态作废：桶与持久化到期时间都清掉 → missing（绑定账号不动）；sidecar 本身没问题，不结束
    assert!(st.cookies.get(f.project_id).is_none());
    assert!(boss_mock::get_setting(st, &cookie_expires_key(f.project_id)).await.is_none());
    let view = login_view(st, f.project_id).await;
    assert_eq!((view["status"].clone(), view["account_id"].clone(), view["can_collect"].clone()), (json!("missing"), json!(42), json!(false)));
    assert!(st.sidecar.read().await.running());

    // 再启动：409 LOGIN_REQUIRED，不下发命令、不入库
    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("LOGIN_REQUIRED"));
    assert_eq!(body["details"]["login_state"], json!("missing"));
    assert_eq!(f.fake.commands.lock().unwrap().iter().filter(|c| c["type"] == "collect").count(), 1);
    assert_eq!(audit_rows(st, collection::AUDIT_COLLECTION_START).await.len(), 1);
    assert!(st.browser_lock.holder().is_none() && st.tasks.current().is_none());
}

#[tokio::test]
async fn verify_page_fails_the_task_but_keeps_rows_browser_and_login_state() {
    let f = setup(vec![], vec![pending(), Step::JobsBatch(vec![item_json("a", "Rust 开发", "某公司", 120), item_json("b", "Go 开发", "某公司", 120)]), Step::Error(SidecarErrorCode::VerifyPage, "security-check page detected")]).await;
    let st = &f.state;
    configure(st, f.project_id).await;
    logged_in(st, f.project_id, FUTURE).await;

    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["data"]["id"].as_i64().unwrap();
    let done = wait_task_finished(st, id).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("VERIFY_PAGE")));
    assert!(done["error_message"].as_str().unwrap().contains("security-check page detected"), "{}", done["error_message"]);
    assert_eq!(done["stats"]["ingest"]["inserted"], json!(2));
    assert_eq!(job_count(st, f.project_id).await, 2);
    // 不绕过验证：浏览器保持打开等用户处理，登录态与 sidecar 都不受影响；锁与槽位释放
    assert!(st.browsers.get(f.port).is_some(), "实例保留");
    assert_eq!(login_view(st, f.project_id).await["status"], json!("available"));
    assert!(st.sidecar.read().await.running());
    assert!(st.browser_lock.holder().is_none() && st.tasks.current().is_none());
}

#[tokio::test]
async fn worker_error_ingests_its_partial_and_exposes_resume_stats_without_hiding_failure() {
    let f = setup_with(
        vec![],
        |st, pid| {
            let path = st.paths.project_workspace(pid).join(collection::PARTIAL_FILE_NAME);
            let snapshot = json!({
                "count": 1,
                "saved_at": "2026-12-04T02:00:00+08:00",
                "jobs": [item_json("b", "Go 补全", "某公司", 120)],
                "pending_details": ["e-x", "e-y"],
                "cards": { "e-x": { "encryptJobId": "e-x" }, "e-y": { "encryptJobId": "e-y" } }
            });
            std::fs::write(&path, serde_json::to_string(&snapshot).unwrap()).unwrap();
            vec![
                pending(),
                Step::JobsBatch(vec![item_json("a", "Rust 开发", "某公司", 120)]),
                Step::ErrorWithDetail(
                    SidecarErrorCode::VerifyPage,
                    "security-check page detected",
                    json!({ "partial_file": path.to_string_lossy(), "url": "https://www.zhipin.com/job_detail/e-x.html" }),
                ),
            ]
        },
        false,
    )
    .await;
    let st = &f.state;
    configure(st, f.project_id).await;
    logged_in(st, f.project_id, FUTURE).await;

    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let done = wait_task_finished(st, body["data"]["id"].as_i64().unwrap()).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("VERIFY_PAGE")));
    assert_eq!(done["stats"]["partial_file"], json!(format!("projects/p_{}/crawl_partial.json", f.project_id)));
    assert_eq!(done["stats"]["pending_details"], json!(2));
    assert_eq!((done["stats"]["ingest"]["received"].clone(), done["stats"]["ingest"]["inserted"].clone()), (json!(2), json!(2)));
    assert_eq!(job_count(st, f.project_id).await, 2, "已发批次与错误快照中的完整岗位都保留");
    assert!(st.paths.project_workspace(f.project_id).join(collection::PARTIAL_FILE_NAME).is_file(), "失败快照保留供续采");
    assert!(log_text(st, &done).contains("partial 文件入库 1 条：新增 1、更新 0、拒绝 0"));
    assert!(st.sidecar.read().await.running() && st.browser_lock.holder().is_none() && st.tasks.current().is_none());
}

#[tokio::test]
async fn protocol_errors_over_the_limit_fail_the_task_and_restart_the_sidecar() {
    let mut f = setup(vec![], vec![pending(), Step::Garbage(120), Step::Sleep(Duration::from_secs(60))]).await;
    f.state.task_limits = TaskLimits { lease_renew: Duration::from_millis(40), ..TaskLimits::default() };
    let st = &f.state;
    configure(st, f.project_id).await;
    logged_in(st, f.project_id, FUTURE).await;

    let started = Instant::now();
    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["data"]["id"].as_i64().unwrap();
    let done = wait_task_finished(st, id).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("SIDECAR_PROTOCOL")));
    assert!(done["error_message"].as_str().unwrap().contains("120 条"), "{}", done["error_message"]);
    assert!(done["stats"].is_null(), "没有条目到达时不带入库统计");
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    assert_eq!(job_count(st, f.project_id).await, 0);
    // 输出不可信的 sidecar 已被结束；下次启动由 ensure_sidecar 重新拉起（测试 HOME 下没有 worker.py）→ 503，不占队列与锁
    assert!(!st.sidecar.read().await.running());
    assert!(st.browser_lock.holder().is_none() && st.tasks.current().is_none());
    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], json!("SIDECAR_UNAVAILABLE"));
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());
    let (_, list) = rest(st, Method::GET, &format!("/api/tasks?project_id={}", f.project_id), None).await;
    assert_eq!(list["data"]["items"].as_array().unwrap().len(), 1, "503 的那次不入库");
}

#[tokio::test]
async fn stop_without_reply_is_stop_timeout_for_collection_too() {
    let mut f = setup_with(vec![], |_, _| vec![pending(), Step::JobsBatch(vec![item_json("a", "Rust 开发", "某公司", 120)]), Step::Sleep(Duration::from_secs(60))], true).await;
    f.state.task_limits = TaskLimits { stop_reply_deadline: Duration::from_millis(300), ..TaskLimits::default() };
    let st = &f.state;
    configure(st, f.project_id).await;
    logged_in(st, f.project_id, FUTURE).await;

    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["data"]["id"].as_i64().unwrap();
    wait_received(&f.fake, "collect").await;
    wait_job_count(st, f.project_id, 1).await;
    let (status, _) = rest(st, Method::POST, &format!("/api/tasks/{id}/stop"), None).await;
    assert_eq!(status, StatusCode::OK);

    let done = wait_task_finished(st, id).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("STOP_TIMEOUT")));
    assert_eq!(done["stats"]["ingest"]["inserted"], json!(1), "已入库的岗位保留");
    assert_eq!(job_count(st, f.project_id).await, 1);
    assert!(!st.sidecar.read().await.running());
    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], json!("SIDECAR_UNAVAILABLE"));
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());
}

#[tokio::test]
async fn collection_hard_timeout_is_timeout_and_restarts_sidecar() {
    let mut f = setup(vec![], vec![Step::Sleep(Duration::from_secs(60))]).await;
    f.state.task_limits = TaskLimits { collection_timeout: Duration::from_millis(300), ..TaskLimits::default() };
    let st = &f.state;
    configure(st, f.project_id).await;
    logged_in(st, f.project_id, FUTURE).await;

    let started = Instant::now();
    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let done = wait_task_finished(st, body["data"]["id"].as_i64().unwrap()).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("TIMEOUT")));
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    wait_received(&f.fake, "stop").await;
    assert!(st.browser_lock.holder().is_none() && st.tasks.current().is_none(), "超时后锁释放");
    assert!(!st.sidecar.read().await.running(), "硬超时回收无法确认停止的 sidecar");
    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], json!("SIDECAR_UNAVAILABLE"));
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());
}

#[tokio::test]
async fn start_validates_config_login_state_and_contended_resources() {
    let f = setup(vec![], vec![Step::Sleep(Duration::from_secs(60))]).await;
    let st = &f.state;
    let pid = f.project_id;

    // 空配置：400 VALIDATION，字段级错误指向 keywords / cities
    let (status, body) = start(st, pid).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], json!("VALIDATION"));
    let fields: Vec<&str> = body["details"]["errors"].as_array().unwrap().iter().map(|e| e["field"].as_str().unwrap()).collect();
    assert_eq!(fields, vec!["keywords", "cities"]);

    // 未登录（无绑定账号、无到期记录）：409 LOGIN_REQUIRED{missing}
    configure(st, pid).await;
    let (status, body) = start(st, pid).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!((body["code"].clone(), body["details"]["login_state"].clone()), (json!("LOGIN_REQUIRED"), json!("missing")));

    // 已绑定账号但持久化到期时间已过 → 仍 missing；内存桶已过期 → expired
    logged_in(st, pid, FUTURE).await;
    let past = "2000-01-01T00:00:00+08:00";
    boss_mock::set_setting(st, &cookie_expires_key(pid), past).await;
    let (status, body) = start(st, pid).await;
    assert_eq!((status, body["details"]["login_state"].clone()), (StatusCode::CONFLICT, json!("missing")));
    st.cookies.put(CookieBucket::from_export(pid, vec![cookie("wt2", "expired", Some(past))], &now_iso()).unwrap());
    let (status, body) = start(st, pid).await;
    assert_eq!((status, body["details"]["login_state"].clone()), (StatusCode::CONFLICT, json!("expired")));
    st.cookies.remove(pid);

    // 即将到期（≤ 3 天）：refresh_recommended 仍可采集
    let soon = bossagent_backend::util::iso_at(time::OffsetDateTime::now_utc() + time::Duration::days(2));
    boss_mock::set_setting(st, &cookie_expires_key(pid), &soon).await;
    let (status, body) = start(st, pid).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["data"]["id"].as_i64().unwrap();
    assert_eq!(body["data"]["params"]["reuse_instance"], json!(false));
    wait_received(&f.fake, "collect").await;

    // 采集进行中：再次启动 409 TASK_RUNNING{current}；登录同样先过串行队列（ADR-023：reserve 在加锁之前）→ 409 TASK_RUNNING
    let (status, body) = start(st, pid).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("TASK_RUNNING"));
    assert_eq!(body["details"]["current"]["id"], json!(id));
    let (status, body) = rest(st, Method::POST, "/api/tasks/login", Some(&json!({}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!((body["code"].clone(), body["details"]["current"]["kind"].clone()), (json!("TASK_RUNNING"), json!("collection")));
    assert_eq!(st.browser_lock.holder().map(|h| h.kind), Some(LockKind::Collection), "锁由采集任务持有");

    // 停止后槽位与锁释放
    let _ = rest(st, Method::POST, "/api/tasks/current/stop", None).await;
    let done = wait_task_finished(st, id).await;
    assert_eq!(done["status"], json!("stopped"));

    // 浏览器锁被他处持有：409 BROWSER_BUSY，槽位不遗留
    let guard = st.browser_lock.try_acquire(Owner::new(LockKind::Login, pid, Some(99), None), &st.task_events).unwrap();
    let (status, body) = start(st, pid).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!((body["code"].clone(), body["details"]["holder"]["kind"].clone()), (json!("BROWSER_BUSY"), json!("login")));
    assert!(st.tasks.current().is_none(), "早期失败释放槽位");
    drop(guard);

    // 页面写持着浏览器（M4，AC-10-11）：采集与登录任务同样立即 409，不排队、不通知 sidecar、槽位不遗留
    let guard = st.browser_lock.try_acquire(Owner::new(LockKind::PageWrite, pid, None, None), &st.task_events).unwrap();
    let (status, body) = start(st, pid).await;
    assert_eq!((status, body["code"].clone(), body["details"]["holder"]["kind"].clone()), (StatusCode::CONFLICT, json!("BROWSER_BUSY"), json!("page_write")), "{body}");
    let (status, body) = rest(st, Method::POST, "/api/tasks/login", Some(&json!({}))).await;
    assert_eq!((status, body["code"].clone(), body["details"]["holder"]["kind"].clone()), (StatusCode::CONFLICT, json!("BROWSER_BUSY"), json!("page_write")), "{body}");
    assert!(st.tasks.current().is_none(), "早期失败释放槽位");
    drop(guard);

    // 方向不存在 404；project_id 非法 400
    let (status, _) = rest(st, Method::POST, "/api/tasks/collection", Some(&json!({ "project_id": 9999 }))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = rest(st, Method::POST, "/api/tasks/collection", Some(&json!({ "project_id": 0 }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 只有真正启动的那一次入库
    let (_, list) = rest(st, Method::GET, &format!("/api/tasks?project_id={pid}"), None).await;
    assert_eq!(list["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(audit_rows(st, collection::AUDIT_COLLECTION_START).await.len(), 1);
}

#[tokio::test]
async fn account_mismatch_at_the_end_of_collection_fails_but_keeps_rows() {
    let f = setup(
        vec![],
        vec![
            pending(),
            Step::JobsBatch(vec![item_json("a", "Rust 开发", "某公司", 120), item_json("b", "Go 开发", "某公司", 120)]),
            Step::Cookies(vec![cookie("wt2", fake_sidecar::SECRET_WT2, Some(FUTURE)), cookie("bst", fake_sidecar::SECRET_BST, None)]),
            Step::CollectDone(json!({ "collected": 2, "added": 2, "detail_fetched": 2, "stopped": false }), None),
        ],
    )
    .await;
    let st = &f.state;
    configure(st, f.project_id).await;
    // 绑定的是账号 7，而当前 Chrome profile 登录的是 42（BOSS mock 缺省应答）
    boss_mock::set_setting(st, KEY_BOSS_ACCOUNT_ID, "7").await;
    boss_mock::set_setting(st, &cookie_expires_key(f.project_id), FUTURE).await;

    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["data"]["id"].as_i64().unwrap();
    let done = wait_task_finished(st, id).await;
    assert_eq!((done["status"].clone(), done["error_code"].clone()), (json!("failed"), json!("BOSS_ACCOUNT_MISMATCH")));
    assert_eq!(done["stats"]["ingest"]["inserted"], json!(2), "已入库的岗位保留");
    assert_eq!(job_count(st, f.project_id).await, 2);
    // 拒绝换绑：桶与到期记录作废 → missing；绑定账号仍是 7
    assert!(st.cookies.get(f.project_id).is_none());
    assert!(boss_mock::get_setting(st, &cookie_expires_key(f.project_id)).await.is_none());
    assert_eq!(boss_mock::get_setting(st, KEY_BOSS_ACCOUNT_ID).await.as_deref(), Some("7"));
    let view = login_view(st, f.project_id).await;
    assert_eq!((view["status"].clone(), view["account_id"].clone()), (json!("missing"), json!(7)));
    let rows = audit_rows(st, AUDIT_ACCOUNT_MISMATCH).await;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].0.as_deref(), rows[0].1.as_str()), (Some(f.project_id.to_string().as_str()), "rejected"));
    assert_eq!(serde_json::from_str::<Value>(&rows[0].2).unwrap(), json!({ "bound_account_id": 7, "login_account_id": 42 }));
    assert!(st.browser_lock.holder().is_none() && st.tasks.current().is_none());
    fake_sidecar::assert_no_secrets_everywhere(st);
}

#[tokio::test]
async fn user_info_failure_other_than_expiry_keeps_the_run_successful_and_the_bucket() {
    // getUserInfo 风控码 37：不重试（ADR-023），只记 warn
    let f = setup(
        vec![json!({ "code": 37, "message": "verify" })],
        vec![
            pending(),
            Step::Cookies(vec![cookie("wt2", fake_sidecar::SECRET_WT2, Some(FUTURE)), cookie("bst", fake_sidecar::SECRET_BST, None)]),
            Step::CollectDone(json!({ "collected": 0, "added": 0, "detail_fetched": 0, "stopped": false }), None),
        ],
    )
    .await;
    let st = &f.state;
    configure(st, f.project_id).await;
    logged_in(st, f.project_id, FUTURE).await;
    st.cookies.put(CookieBucket::from_export(f.project_id, vec![cookie("wt2", "OLD-VALUE", Some(FUTURE))], &now_iso()).unwrap());

    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let done = wait_task_finished(st, body["data"]["id"].as_i64().unwrap()).await;
    assert_eq!(done["status"], json!("done"));
    assert!(done["error_code"].is_null());
    assert_eq!(done["stats"]["ingest"]["received"], json!(0));
    assert_eq!(f.boss.hits(), 1);
    // 沿用现有桶与登录态
    assert_eq!(st.cookies.get(f.project_id).unwrap().value("wt2"), Some("OLD-VALUE"));
    assert_eq!(login_view(st, f.project_id).await["status"], json!("available"));
    assert!(log_text(st, &done).contains("账号复核失败（"), "应有账号复核失败的 warn");
    fake_sidecar::assert_no_secrets_everywhere(st);
}

#[tokio::test]
async fn confirmed_profile_is_used_for_scoring_at_ingest() {
    let f = setup(
        vec![],
        vec![
            pending(),
            // JD 250 字：满足高置信度的描述长度门槛
            Step::JobsBatch(vec![item_json("a", "Rust 开发", "某公司", 250)]),
            Step::CollectDone(json!({ "collected": 1, "added": 1, "detail_fetched": 1, "stopped": false }), None),
        ],
    )
    .await;
    let st = &f.state;
    // 已确认档案：Rust 技能 · 本科 · 6 年年限 → 入库评分即带画像（PRD §3.2）
    for body in [
        json!({ "kind": "skill", "label": "Rust", "detail": {} }),
        json!({ "kind": "education", "label": "本科", "detail": { "degree": "本科" } }),
        json!({ "kind": "basic_info", "label": "年限", "detail": { "years": 6 } }),
    ] {
        let item = items::create(st, f.project_id, NewItem::from_json(&body).unwrap()).await.unwrap();
        items::set_status(st, f.project_id, &[item.id], StatusChange::Confirm).await.unwrap();
    }
    configure(st, f.project_id).await;
    logged_in(st, f.project_id, FUTURE).await;

    let (status, body) = start(st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let done = wait_task_finished(st, body["data"]["id"].as_i64().unwrap()).await;
    assert_eq!((done["status"].clone(), done["stats"]["ingest"]["inserted"].clone()), (json!("done"), json!(1)));

    let a = job(st, f.project_id, "a").await;
    assert_eq!((a.coarse_confidence.as_deref(), a.fit_level.as_deref()), (Some("high"), Some(FIT_PRIORITY)), "{a:?}");
    assert_eq!((a.coarse_reasons["experience"].as_str(), a.coarse_reasons["education"].as_str()), (Some("matched"), Some("matched")));
    let codes = a.coarse_reasons["reason_codes"].as_array().unwrap();
    assert!(codes.contains(&json!("profile_keyword_match")) && !codes.contains(&json!("no_profile")), "{a:?}");
}
