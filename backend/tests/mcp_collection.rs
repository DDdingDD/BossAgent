//! `update_project_config` 两阶段写闭环（PRD F-02-02 / ARCH §8.5、§9.4）：Agent 友好参数（城市名 / 中文标签 → 代码）、
//! 预览契约与缺项警告；pending / 参数不符 / 拒绝 / 被取代 均不落库；用户批准后重放才生效并同步 AGENTS.md；审计齐全。
//! 等价表达（城市名 vs `{城市名: 城市码}`）指纹相同；Pi 运行中更新 → 配置落库但 AGENTS.md 推迟到下次启动。
//!
//! `request_login` / `get_login_state`（PRD F-02-01 / F-09-03）：预览说明端口与时限且从不拉起任务；用户批准后重放才经
//! `tasks::login::start_login` 启动登录任务（假 sidecar + BOSS mock，`cdp.port` 指向空闲端口，不碰真实 Chrome）；
//! `get_login_state` 与 REST `GET /api/login-state` 同一视图；队列被占时重放 → `TASK_RUNNING` 且票据作废。
//!
//! `start_collection` / `get_task_status` / `stop_collection`（PRD F-02-03 / F-02-04）：票据参数 = 已保存配置的规范化形态，
//! 批准前配置被改 → 重放 `CONFIRMATION_MISMATCH`；配置不足 / 未登录直接报错不签发票据；批准后重放经
//! `tasks::collection::start_collection` 启动，状态工具随附最近日志，停止免确认且只停本方向的采集任务。

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use bossagent_backend::agent::PiStatus;
use bossagent_backend::mcp::{McpScope, ScopeKind};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::jobs::JobRepo;
use bossagent_backend::storage::repos::settings::{KEY_BOSS_ACCOUNT_ID, KEY_CDP_PORT};
use bossagent_backend::tasks::queue::{TaskKind, TaskStatus};
use bossagent_backend::tasks::sidecar::LoginState;
use bossagent_backend::test_support::make_state;
use bossagent_backend::util::now_iso;
use bossagent_backend::zhipin::cookies::{CookieBucket, cookie_expires_key};
use serde_json::{json, Value};

use common::mcp::{
    agents_md, bind, call, connect, create_project_via_rest, next_event, pi_token, replay_args, rest, serve, spawn_mock_server,
    spawn_server, wait_task_finished, TOKEN,
};
use common::fake_sidecar::Step;
use common::{boss_mock, fake_sidecar, has_node, launch_fake_task, finish_fake_task, project, wait_pi_crashed, wait_status};
use common::jobs::item_json;

const TOOL: &str = "update_project_config";
const LOGIN_TOOL: &str = "request_login";
const STATE_TOOL: &str = "get_login_state";
const START_TOOL: &str = "start_collection";
const STATUS_TOOL: &str = "get_task_status";
const STOP_TOOL: &str = "stop_collection";

/// 票据校验失败信封里的字段路径列表。
fn fields(env: &Value) -> Vec<String> {
    env["details"]["errors"]
        .as_array()
        .unwrap_or_else(|| panic!("details.errors 缺失：{env}"))
        .iter()
        .map(|e| e["field"].as_str().unwrap().to_owned())
        .collect()
}

fn normalized_config() -> Value {
    json!({
        "keywords": ["Rust 开发"],
        "cities": { "上海": 101020100, "杭州": 101210100 },
        "filters": {
            "position": "", "jobType": "1901", "salary": "406", "experience": "105",
            "degree": "", "industry": "", "scale": "", "stage": ""
        },
        "limits": { "new_job_target": 40, "max_jobs": 60, "max_scrolls": 30 },
        "min_salary": 20.0,
        "blacklist": { "keywords": [], "companies": ["某外包"] }
    })
}

/// Agent 的「人类表达」参数：城市名、中文标签、未去掉的空白。
fn human_args() -> Value {
    json!({
        "keywords": [" Rust　开发 ", "Rust 开发"],
        "cities": [" 上海 ", "杭州"],
        "filters": { "salary": "20-50K", "jobType": "全职", "experience": "3-5年", "degree": "" },
        "limits": { "max_jobs": 60 },
        "min_salary": 20,
        "blacklist": { "companies": ["某外包"] }
    })
}

/// 解析后的票据参数：城市码、筛选代码、规范化关键词；只含传入的字段。
fn resolved_params() -> Value {
    json!({
        "blacklist": { "companies": ["某外包"] },
        "cities": { "上海": 101020100, "杭州": 101210100 },
        "filters": { "degree": "", "experience": "105", "jobType": "1901", "salary": "406" },
        "keywords": ["Rust 开发"],
        "limits": { "max_jobs": 60 },
        "min_salary": 20.0
    })
}

#[tokio::test]
async fn preview_resolves_params_then_replay_applies_config() {
    let server = spawn_server().await;
    let st = &server.state;
    create_project_via_rest(st, "后端").await;
    wait_pi_crashed(st).await;
    let mut events = st.bus.subscribe();
    let client = connect(server.port, &pi_token(st, 1)).await.unwrap();

    // 首次调用：预览契约，参数已解析为 REST 存储形态（城市名 → 码、标签 → 代码、关键词规范化）
    let (is_error, env, text) = call(&client, TOOL, human_args()).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env, text);
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    assert_eq!(env["requiresConfirmation"], json!(true));
    assert!(env["nextStep"].as_str().unwrap().contains("完全相同参数"));
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    uuid::Uuid::parse_str(&id).unwrap();
    let preview = &env["preview"];
    assert_eq!(preview["action"], json!(TOOL));
    assert_eq!(preview["title"], json!("更新方向采集配置"));
    assert_eq!(preview["target"], json!({ "project_id": 1, "name": "后端" }));
    assert_eq!(preview["params"], resolved_params());
    let impact = preview["impact"].as_str().unwrap();
    for part in [
        "「后端」",
        "重新渲染 AGENTS.md",
        "不会自动启动采集",
        "关键词：Rust 开发",
        "城市：上海、杭州",
        "求职类型 全职；薪资待遇 20-50K；工作经验 3-5年",
        "最多 60 个岗位",
        "最低薪资：20K/月",
        "黑名单：公司 某外包",
    ] {
        assert!(impact.contains(part), "impact 缺少「{part}」：{impact}");
    }
    assert_eq!(preview["warnings"], json!([]));

    // UI 收到 confirmation.created；配置尚未落库
    let created = next_event(&mut events, "confirmation.created");
    assert_eq!(created.project_id, Some(1));
    assert_eq!(created.payload["id"], json!(id));
    assert_eq!(created.payload["preview"]["action"], json!(TOOL));
    let (_, before) = rest(st, Method::GET, "/api/projects/1", None).await;
    assert_eq!(before["data"]["config"]["keywords"], json!([]));

    // pending 重放（解析后的参数原样回传也匹配指纹）→ 409 NOT_APPROVED
    let (is_error, env, _) = call(&client, TOOL, replay_args(&preview["params"], &id)).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_NOT_APPROVED")));

    // UI 批准
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{id}/approve"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["status"], json!("approved"));

    // 参数不一致 → MISMATCH
    let mut changed = replay_args(&resolved_params(), &id);
    changed["keywords"] = json!(["Rust 开发", "Go"]);
    let (is_error, env, _) = call(&client, TOOL, changed).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_MISMATCH")));

    // 以原始「人类表达」重放：与解析后的参数等价 → 成功；返回规范化配置与 AGENTS.md 结果
    let mut same = human_args();
    same["confirmation_id"] = json!(id);
    let (is_error, env, _) = call(&client, TOOL, same).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!(env["ok"], json!(true));
    let data = &env["data"];
    assert_eq!(data["id"], json!(1));
    assert_eq!(data["config"], normalized_config());
    assert_eq!(data["agents_md"], json!("written"));
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["status"], json!("consumed"));
    let md = agents_md(server.dir.path(), 1);
    assert!(md.contains("- 关键词：Rust 开发\n- 城市：上海、杭州"), "{md}");
    assert!(md.contains("- 筛选条件：求职类型 全职；薪资待遇 20-50K；工作经验 3-5年"), "{md}");
    assert!(md.contains("- 最低薪资：20K/月"), "{md}");

    // 一次性消费：再次重放 → 410；REST 读到的与 MCP 返回一致
    let (is_error, env, _) = call(&client, TOOL, replay_args(&resolved_params(), &id)).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));
    assert!(st.confirm.list_open(None).is_empty());
    let (_, after) = rest(st, Method::GET, "/api/projects/1", None).await;
    assert_eq!(after["data"]["config"], normalized_config());

    // 审计：签发 / 批准 / 消费 / 配置更新
    let rows = st.audit.list(None, 50).await.unwrap();
    for action in ["confirmation.issue", "confirmation.approve", "confirmation.consume", "project.config.update"] {
        assert!(rows.iter().any(|r| r.action == action), "missing audit {action}");
    }
    let consumed = rows.iter().find(|r| r.action == "confirmation.consume").unwrap();
    assert_eq!(consumed.target.as_deref(), Some(id.as_str()));
    assert_eq!(consumed.project_id, Some(1));
    assert!(consumed.detail_json.as_deref().unwrap().contains("update_project_config"));
    let update = rows.iter().find(|r| r.action == "project.config.update").unwrap();
    let detail = update.detail_json.as_deref().unwrap();
    assert!(detail.contains("\"keys\":[\"blacklist\",\"cities\",\"filters\",\"keywords\",\"limits\",\"min_salary\"]"), "{detail}");
    assert!(detail.contains("\"agents_md\":\"written\""), "{detail}");
}

#[tokio::test]
async fn preview_warns_when_keywords_or_cities_stay_empty_and_patches_only_given_keys() {
    let server = spawn_server().await;
    let st = &server.state;
    create_project_via_rest(st, "后端").await;
    wait_pi_crashed(st).await;
    let client = connect(server.port, &pi_token(st, 1)).await.unwrap();

    // 只改最低薪资：关键词与城市仍为空 → 两条警告；参数只含传入的字段
    let (_, env, _) = call(&client, TOOL, json!({ "min_salary": 15 })).await;
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    assert_eq!(env["preview"]["params"], json!({ "min_salary": 15.0 }));
    let warnings = env["preview"]["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].as_str().unwrap().contains("关键词"));
    assert!(warnings[1].as_str().unwrap().contains("城市"));
    assert!(env["preview"]["impact"].as_str().unwrap().ends_with("尚未配置关键词与城市"));
    let salary_id = env["confirmationId"].as_str().unwrap().to_owned();

    // 第二次预览（关键词）取代第一次
    let (_, env, _) = call(&client, TOOL, json!({ "keywords": ["Rust", "Go"] })).await;
    let warnings = env["preview"]["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].as_str().unwrap().contains("城市"));
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{salary_id}/approve"), None).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::GONE, json!("CONFIRMATION_GONE")));

    // `min_salary: 0` 表示不限；`cities: []` 清空；`job_type` 别名同样可解析
    let (_, env, _) = call(&client, TOOL, json!({ "min_salary": 0, "cities": [], "filters": { "job_type": "兼职" } })).await;
    assert_eq!(
        env["preview"]["params"],
        json!({ "cities": {}, "filters": { "jobType": "1903" }, "min_salary": 0.0 })
    );
    // 城市码对象形态原样进入参数，由配置校验核对
    let (_, env, _) = call(&client, TOOL, json!({ "cities": { "上海": 101020100 } })).await;
    assert_eq!(env["preview"]["params"], json!({ "cities": { "上海": 101020100 } }));
    let (_, env, _) = call(&client, TOOL, json!({ "cities": { "上海": 1 } })).await;
    assert_eq!((env["code"].clone(), fields(&env)), (json!("VALIDATION"), vec!["cities.上海".to_owned()]));
}

#[tokio::test]
async fn invalid_params_fail_validation_without_ticket() {
    let server = spawn_server().await;
    let st = &server.state;
    create_project_via_rest(st, "后端").await;
    wait_pi_crashed(st).await;
    let client = connect(server.port, &pi_token(st, 1)).await.unwrap();

    let cases = [
        (json!({ "cities": ["上海", "火星"] }), vec!["cities[1]"]),
        (json!({ "filters": { "salary": "很高", "position": "后端" } }), vec!["filters.position", "filters.salary"]),
        (json!({ "keywords": ["R"] }), vec!["keywords[0]"]),
        (json!({ "keywords": ["Rust"], "limits": { "max_jobs": 0 } }), vec!["limits.max_jobs"]),
        (json!({ "blacklist": { "keywords": [""] } }), vec!["blacklist.keywords[0]"]),
        (json!({}), vec![]),
    ];
    for (args, expected) in cases {
        let (is_error, env, _) = call(&client, TOOL, args.clone()).await;
        assert_eq!(is_error, Some(true), "{args} → {env}");
        assert_eq!(env["code"], json!("VALIDATION"), "{args} → {env}");
        assert_eq!(env["requiresConfirmation"], json!(null));
        if expected.is_empty() {
            assert!(env["message"].as_str().unwrap().contains("至少提供一个"), "{env}");
        } else {
            assert_eq!(fields(&env), expected, "{args} → {env}");
        }
    }
    // 非法 / 未知的 confirmation_id → 410，而不是签发新票据
    for bad in [json!("abc"), json!(uuid::Uuid::new_v4())] {
        let (is_error, env, _) = call(&client, TOOL, json!({ "keywords": ["Rust"], "confirmation_id": bad })).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));
    }
    assert!(st.confirm.list_open(None).is_empty());
    let rows = st.audit.list(None, 50).await.unwrap();
    assert!(!rows.iter().any(|r| r.action == "confirmation.issue" && r.detail_json.as_deref().unwrap().contains(TOOL)));
    assert!(!rows.iter().any(|r| r.action == "project.config.update"));
}

#[tokio::test]
async fn reject_and_supersede_block_update() {
    let server = spawn_server().await;
    let st = &server.state;
    create_project_via_rest(st, "后端").await;
    wait_pi_crashed(st).await;
    let client = connect(server.port, &pi_token(st, 1)).await.unwrap();

    // 两次预览：第二次取代第一次（同一 action + 方向）
    let (_, first, _) = call(&client, TOOL, json!({ "keywords": ["Rust"] })).await;
    let (_, second, _) = call(&client, TOOL, json!({ "keywords": ["Go"] })).await;
    let (a, b) = (first["confirmationId"].as_str().unwrap().to_owned(), second["confirmationId"].as_str().unwrap().to_owned());
    assert_ne!(a, b);

    // 旧票据：approve → 410；重放 → 410 且 reason=superseded
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{a}/approve"), None).await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    let (is_error, env, _) = call(&client, TOOL, json!({ "keywords": ["Rust"], "confirmation_id": a })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));
    assert_eq!(env["details"]["reason"], json!("superseded"));

    // 用户拒绝（带原因）→ 重放 410 且带原因；配置未变
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{b}/reject"), Some(&json!({ "reason": "关键词太少" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (is_error, env, _) = call(&client, TOOL, json!({ "keywords": ["Go"], "confirmation_id": b })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));
    assert_eq!(env["details"]["reason"], json!("关键词太少"));
    let (_, after) = rest(st, Method::GET, "/api/projects/1", None).await;
    assert_eq!(after["data"]["config"]["keywords"], json!([]));
    let rows = st.audit.list(None, 50).await.unwrap();
    let rejects: Vec<(&str, &str)> = rows
        .iter()
        .filter(|r| r.action == "confirmation.reject")
        .map(|r| (r.target.as_deref().unwrap_or(""), r.detail_json.as_deref().unwrap_or("")))
        .collect();
    assert!(
        rejects.iter().any(|(target, detail)| *target == a && detail.contains("superseded") && detail.contains(&b)),
        "被取代的审计应指向新票据：{rejects:?}"
    );
    assert!(rejects.iter().any(|(target, detail)| *target == b && detail.contains("关键词太少")), "{rejects:?}");
}

#[tokio::test]
async fn update_is_deferred_while_pi_runs() {
    if !has_node() {
        eprintln!("node not found on PATH; skipping");
        return;
    }
    let server = spawn_mock_server("ready").await;
    let st = &server.state;
    let p = project(st, "方向A").await;
    let before = agents_md(server.dir.path(), p.id);
    assert!(before.contains("尚未配置采集关键词与城市"));
    st.pi.start_current(st).await.unwrap();
    wait_status(st, PiStatus::Ready).await;
    let client = connect(server.port, &pi_token(st, p.id)).await.unwrap();

    // 预览提示 Pi 运行中
    let (_, env, _) = call(&client, TOOL, json!({ "keywords": ["Rust"], "cities": ["上海"] })).await;
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    assert!(env["preview"]["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("Pi 正在该方向运行")));
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{id}/approve"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // 重放：配置落库，AGENTS.md 推迟到下次启动
    let (is_error, env, _) = call(&client, TOOL, json!({ "keywords": ["Rust"], "cities": ["上海"], "confirmation_id": id })).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!(env["data"]["agents_md"], json!("deferred"));
    assert_eq!(env["data"]["config"]["keywords"], json!(["Rust"]));
    assert_eq!(agents_md(server.dir.path(), p.id), before);

    // 停止后重启：启动前补渲染
    st.pi.stop(st).await.unwrap();
    st.pi.start_current(st).await.unwrap();
    wait_status(st, PiStatus::Ready).await;
    let after = agents_md(server.dir.path(), p.id);
    assert!(after.contains("- 关键词：Rust\n- 城市：上海"), "{after}");
    st.pi.stop(st).await.unwrap();
}

// ---------------------------------------------------------------------------
// request_login / get_login_state
// ---------------------------------------------------------------------------

/// 预览契约：没有业务参数，impact 说明端口与 10 分钟时限；未登录、未绑定、无任务 → 无警告。
#[tokio::test]
async fn request_login_preview_reject_and_supersede_never_launch() {
    let server = spawn_server().await;
    let st = &server.state;
    let p = project(st, "后端").await;
    let mut events = st.bus.subscribe();
    let client = connect(server.port, &pi_token(st, p.id)).await.unwrap();

    let (is_error, env, text) = call(&client, LOGIN_TOOL, json!({})).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env, text);
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    assert_eq!(env["requiresConfirmation"], json!(true));
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    uuid::Uuid::parse_str(&id).unwrap();
    let preview = &env["preview"];
    assert_eq!(preview["action"], json!(LOGIN_TOOL));
    assert_eq!(preview["title"], json!("登录 BOSS 直聘"));
    assert_eq!(preview["target"], json!({ "project_id": p.id, "name": "后端" }));
    assert_eq!(preview["params"], json!({}));
    let impact = preview["impact"].as_str().unwrap();
    // 默认 CDP 端口 9333；时限与轮询口径与 PRD 一致；明确不绕过安全验证
    for part in ["Chrome", "CDP 端口 9333", "10 分钟", "每 3 秒", "绑定统一账号", "不会绕过"] {
        assert!(impact.contains(part), "impact 缺少「{part}」：{impact}");
    }
    assert_eq!(preview["warnings"], json!([]));
    let created = next_event(&mut events, "confirmation.created");
    assert_eq!(created.project_id, Some(p.id));
    assert_eq!(created.payload["preview"]["action"], json!(LOGIN_TOOL));

    // pending 重放 → NOT_APPROVED；非法 id → GONE；都不签发新票据、不启动任务
    let (is_error, env, _) = call(&client, LOGIN_TOOL, json!({ "confirmation_id": id })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_NOT_APPROVED")));
    let (is_error, env, _) = call(&client, LOGIN_TOOL, json!({ "confirmation_id": "abc" })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));

    // 第二次预览取代第一次；批准旧票据 → 410
    let (_, env, _) = call(&client, LOGIN_TOOL, json!({})).await;
    let second = env["confirmationId"].as_str().unwrap().to_owned();
    assert_ne!(second, id);
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{id}/approve"), None).await;
    assert_eq!(status, StatusCode::GONE, "{body}");

    // 用户拒绝（带原因）→ 重放 410 且带原因
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{second}/reject"), Some(&json!({ "reason": "我自己在浏览器登录" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (is_error, env, _) = call(&client, LOGIN_TOOL, json!({ "confirmation_id": second })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));
    assert_eq!(env["details"]["reason"], json!("我自己在浏览器登录"));

    // 始终没有任务行、队列空闲；审计：两次签发 + 拒绝，没有 consume
    let (_, body) = rest(st, Method::GET, "/api/tasks", None).await;
    assert_eq!(body["data"]["items"], json!([]));
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());
    let rows = st.audit.list(None, 50).await.unwrap();
    let issued = rows
        .iter()
        .filter(|r| r.action == "confirmation.issue" && r.detail_json.as_deref().is_some_and(|d| d.contains(LOGIN_TOOL)))
        .count();
    assert_eq!(issued, 2);
    assert!(!rows.iter().any(|r| r.action == "confirmation.consume"), "{rows:?}");
    assert!(
        rows.iter().any(|r| r.action == "confirmation.reject" && r.detail_json.as_deref().is_some_and(|d| d.contains("我自己在浏览器登录"))),
        "{rows:?}"
    );
}

/// 登录闭环装配：假 sidecar + BOSS mock（缺省 userId 42）+ 空闲 CDP 端口；服务与测试共用同一份 state。
/// `Fake` 必须活到测试结束（drop 会终止脚本任务）。
struct LoginFixture {
    server: common::mcp::Server,
    project_id: i64,
    cdp_port: u16,
    boss: Arc<boss_mock::BossMock>,
    _fake: fake_sidecar::Fake,
}

async fn login_server(steps: Vec<fake_sidecar::Step>) -> LoginFixture {
    let dir = tempfile::tempdir().unwrap();
    let (listener, port) = bind().await;
    let mut state = make_state(dir.path(), Some(TOKEN), Some(5173), port);
    let cdp_port = boss_mock::free_port().await;
    boss_mock::set_setting(&state, KEY_CDP_PORT, &cdp_port.to_string()).await;
    let (boss, zhipin) = boss_mock::spawn_boss(vec![]).await;
    state.zhipin = Arc::new(zhipin);
    let fake = fake_sidecar::spawn(steps);
    *state.sidecar.write().await = fake.client.clone();
    // 领域函数建方向：不拉起 Pi（登录与 Pi 无关）
    let project_id = project(&state, "后端").await.id;
    let server = serve(dir, state, listener);
    LoginFixture { server, project_id, cdp_port, boss, _fake: fake }
}

/// 用户批准后重放 → 登录任务真正启动并完成绑定；`get_login_state` 前后与 REST 视图一致；完成后预览给出「已登录 / 已绑定」提示。
#[tokio::test]
async fn request_login_approved_replay_runs_login_task_and_get_login_state_reflects_it() {
    let expires = "2027-01-10T00:00:00+08:00";
    let f = login_server(fake_sidecar::login_ok_steps(Some(expires))).await;
    let st = &f.server.state;
    let client = connect(f.server.port, &pi_token(st, f.project_id)).await.unwrap();
    let rest_state_uri = format!("/api/login-state?project_id={}", f.project_id);

    // 登录前：missing、无 Chrome 实例；MCP 与 REST 同一视图
    let (is_error, env, _) = call(&client, STATE_TOOL, json!({})).await;
    assert_eq!(is_error, Some(false), "{env}");
    let (_, rest_body) = rest(st, Method::GET, &rest_state_uri, None).await;
    assert_eq!(env["data"], rest_body["data"]);
    assert_eq!(env["data"]["status"], json!("missing"));
    assert_eq!(env["data"]["browser"], json!(null));
    assert_eq!(env["data"]["can_collect"], json!(false));

    // 预览 → 批准 → 重放：返回 running 任务视图（与 REST 启动走同一领域函数），impact 带实际端口
    let (_, env, _) = call(&client, LOGIN_TOOL, json!({})).await;
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    assert_eq!(env["preview"]["warnings"], json!([]));
    assert!(env["preview"]["impact"].as_str().unwrap().contains(&format!("CDP 端口 {}", f.cdp_port)));
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{id}/approve"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (is_error, env, _) = call(&client, LOGIN_TOOL, json!({ "confirmation_id": id })).await;
    assert_eq!(is_error, Some(false), "{env}");
    let view = &env["data"];
    assert_eq!(view["kind"], json!("login"));
    assert_eq!(view["project_id"], json!(f.project_id));
    assert_eq!(view["status"], json!("running"));
    assert_eq!(view["params"], json!({ "port": f.cdp_port, "reuse_instance": false }));
    let task_id = view["id"].as_i64().unwrap();
    // 一次性消费：同一票据再次重放 → 410（不会启动第二个任务）
    let (is_error, env, _) = call(&client, LOGIN_TOOL, json!({ "confirmation_id": id })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));

    // 完成：done + 绑定 userId 42（getUserInfo 恰好一次）；登录态 available，实例为假 sidecar 报告的 pid
    let done = wait_task_finished(st, task_id).await;
    assert_eq!(done["status"], json!("done"));
    assert_eq!(done["stats"]["account_id"], json!(42));
    assert_eq!(done["stats"]["cookie_expires_at"], json!(expires));
    assert_eq!(f.boss.hits(), 1);
    let (is_error, env, _) = call(&client, STATE_TOOL, json!({})).await;
    assert_eq!(is_error, Some(false), "{env}");
    let state = &env["data"];
    assert_eq!(state["status"], json!("available"));
    assert_eq!(state["account_id"], json!(42));
    assert_eq!(state["account_bound"], json!(true));
    assert_eq!(state["cookie_expires_at"], json!(expires));
    assert_eq!((state["cookie_in_memory"].clone(), state["can_collect"].clone()), (json!(true), json!(true)));
    assert_eq!(state["browser"]["pid"], json!(fake_sidecar::FAKE_PID));
    assert_eq!(state["browser"]["port"], json!(f.cdp_port));
    let (_, rest_body) = rest(st, Method::GET, &rest_state_uri, None).await;
    assert_eq!(env["data"], rest_body["data"]);

    // 审计：签发 / 批准 / 消费 / 账号绑定；cookie 值不进审计与日志文件
    let rows = st.audit.list(None, 50).await.unwrap();
    for action in ["confirmation.issue", "confirmation.approve", "confirmation.consume", "account.bind"] {
        assert!(rows.iter().any(|r| r.action == action), "missing audit {action}");
    }
    fake_sidecar::assert_no_secrets_everywhere(st);

    // 已登录 + 已绑定：再次预览给出两条提示（仍签发票据，由用户决定）
    let (_, env, _) = call(&client, LOGIN_TOOL, json!({})).await;
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    let warnings = env["preview"]["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].as_str().unwrap().contains("已处于登录态"));
    assert!(warnings[1].as_str().unwrap().contains("账号 42"));
}

/// 队列被占（已有任务在跑）：预览提示；批准后重放 → `TASK_RUNNING`（与 REST 同一错误），票据作废，不新增任务行。
#[tokio::test]
async fn request_login_replay_with_busy_queue_is_task_running_and_consumes_ticket() {
    let f = login_server(vec![]).await;
    let st = &f.server.state;
    let client = connect(f.server.port, &pi_token(st, f.project_id)).await.unwrap();
    let (slot, _rx, running) = launch_fake_task(st, f.project_id, TaskKind::Login).await;

    let (_, env, _) = call(&client, LOGIN_TOOL, json!({})).await;
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    let warnings = env["preview"]["warnings"].as_array().unwrap();
    assert!(warnings.iter().any(|w| w.as_str().unwrap().contains("任务正在运行")), "{warnings:?}");
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{id}/approve"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (is_error, env, _) = call(&client, LOGIN_TOOL, json!({ "confirmation_id": id })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("TASK_RUNNING")));
    assert_eq!(env["details"]["current"]["id"], json!(running.id));
    assert_eq!(env["requiresConfirmation"], json!(null));
    // 票据已消费：不能等任务结束后再用；没有新任务行，也没有调用 BOSS
    assert!(st.confirm.list_open(None).is_empty());
    let (_, body) = rest(st, Method::GET, &format!("/api/tasks?project_id={}", f.project_id), None).await;
    assert_eq!(body["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(body["data"]["items"][0]["id"], json!(running.id));
    assert_eq!(f.boss.hits(), 0);
    finish_fake_task(st, slot, running.id, TaskStatus::Done, None).await;
}

// ---------------------------------------------------------------------------
// start_collection / get_task_status / stop_collection
// ---------------------------------------------------------------------------

/// 已保存配置的规范化形态 = 票据参数 = 预览 `params`：Rust 开发 / 后端 × 上海 / 杭州，上限 60。
fn saved_config() -> Value {
    json!({
        "keywords": ["Rust 开发", "后端"],
        "cities": { "上海": 101020100, "杭州": 101210100 },
        "filters": {
            "position": "", "jobType": "", "salary": "", "experience": "",
            "degree": "", "industry": "", "scale": "", "stage": ""
        },
        "limits": { "new_job_target": 40, "max_jobs": 60, "max_scrolls": 30 },
        "min_salary": null,
        "blacklist": { "keywords": [], "companies": [] }
    })
}

/// 经 REST 写入采集配置（Rust 开发 / 后端 × 上海 / 杭州，上限 60）。
async fn configure(state: &AppState, project_id: i64) {
    let (status, body) = rest(
        state,
        Method::PUT,
        &format!("/api/projects/{project_id}/config"),
        Some(&json!({ "keywords": ["Rust 开发", "后端"], "cities": { "上海": 101020100, "杭州": 101210100 }, "limits": { "max_jobs": 60 } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// 持久化登录态：已绑定账号 42，Cookie 到期 `expires_at`（无内存桶——应用重启后的形态，采集时由 sidecar 补桶）。
async fn log_in(state: &AppState, project_id: i64, expires_at: &str) {
    boss_mock::set_setting(state, KEY_BOSS_ACCOUNT_ID, "42").await;
    boss_mock::set_setting(state, &cookie_expires_key(project_id), expires_at).await;
}

/// 应用运行期间内存桶到期（wt2 到期时间已过）。
fn put_expired_bucket(state: &AppState, project_id: i64) {
    let items = vec![fake_sidecar::cookie("wt2", "expired-wt2", Some("2020-01-01T00:00:00+08:00"))];
    state.cookies.put(CookieBucket::from_export(project_id, items, &now_iso()).expect("bucket with wt2"));
}

/// 等到方向岗位数达到 `want`（5 s）。
async fn wait_job_count(state: &AppState, project_id: i64, want: i64) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let n = state.db.with_conn(move |c| JobRepo::count(c, project_id)).await.unwrap();
        if n >= want {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "岗位数未在期限内达到 {want}（当前 {n}）");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 轮询 `get_task_status` 直到任务日志里出现含 `needle` 的行（5 s），返回最近 200 行的消息列表。
async fn wait_log_lines(client: &common::mcp::Client, task_id: i64, needle: &str) -> Vec<String> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (is_error, env, _) = call(client, STATUS_TOOL, json!({ "task_id": task_id, "lines": 200 })).await;
        assert_eq!(is_error, Some(false), "{env}");
        let text: Vec<String> = env["data"]["lines"].as_array().unwrap().iter().map(|l| l["message"].as_str().unwrap().to_owned()).collect();
        if text.iter().any(|m| m.contains(needle)) {
            return text;
        }
        assert!(std::time::Instant::now() < deadline, "任务日志未出现「{needle}」：{text:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 预览契约：参数 = 已保存配置的规范化形态，impact 给出采集口径；pending / 非法 id / 被取代 / 被拒绝 均不启动任务。
#[tokio::test]
async fn start_collection_preview_reject_and_supersede_never_launch() {
    let server = spawn_server().await;
    let st = &server.state;
    let project_id = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    wait_pi_crashed(st).await;
    configure(st, project_id).await;
    log_in(st, project_id, "2099-01-01T00:00:00+08:00").await;
    let mut events = st.bus.subscribe();
    let client = connect(server.port, &pi_token(st, project_id)).await.unwrap();

    let (is_error, env, text) = call(&client, START_TOOL, json!({})).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env, text);
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    uuid::Uuid::parse_str(&id).unwrap();
    let preview = &env["preview"];
    assert_eq!(preview["action"], json!(START_TOOL));
    assert_eq!(preview["title"], json!("启动岗位采集"));
    assert_eq!(preview["target"], json!({ "project_id": project_id, "name": "后端" }));
    assert_eq!(preview["params"], saved_config());
    let impact = preview["impact"].as_str().unwrap();
    // 默认 CDP 端口 9333；口径与 AGENTS.md 采集方向段一致；说明复用 / 新开 Chrome、可随时停止、不绕过安全验证
    for part in [
        "「后端」",
        "2 个关键词 × 2 个城市",
        "关键词：Rust 开发、后端",
        "城市：上海、杭州",
        "最多 60 个岗位",
        "CDP 端口 9333",
        "1440×900",
        "逐批入库",
        "stop_collection",
        "不会绕过",
    ] {
        assert!(impact.contains(part), "impact 缺少「{part}」：{impact}");
    }
    assert_eq!(preview["warnings"], json!([]));
    let created = next_event(&mut events, "confirmation.created");
    assert_eq!(created.project_id, Some(project_id));
    assert_eq!(created.payload["preview"]["action"], json!(START_TOOL));

    // pending 重放 → NOT_APPROVED；非法 id → GONE；都不签发新票据、不启动任务
    let (is_error, env, _) = call(&client, START_TOOL, json!({ "confirmation_id": id })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_NOT_APPROVED")));
    let (is_error, env, _) = call(&client, START_TOOL, json!({ "confirmation_id": "abc" })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));

    // 第二次预览取代第一次；批准旧票据 → 410
    let (_, env, _) = call(&client, START_TOOL, json!({})).await;
    let second = env["confirmationId"].as_str().unwrap().to_owned();
    assert_ne!(second, id);
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{id}/approve"), None).await;
    assert_eq!(status, StatusCode::GONE, "{body}");

    // 用户拒绝（带原因）→ 重放 410 且带原因
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{second}/reject"), Some(&json!({ "reason": "今天不采" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (is_error, env, _) = call(&client, START_TOOL, json!({ "confirmation_id": second })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));
    assert_eq!(env["details"]["reason"], json!("今天不采"));

    // 始终没有任务行、队列与浏览器锁空闲；审计：两次签发 + 拒绝，没有 consume / 采集启动
    let (_, body) = rest(st, Method::GET, &format!("/api/tasks?project_id={project_id}"), None).await;
    assert_eq!(body["data"]["items"], json!([]));
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());
    let rows = st.audit.list(None, 50).await.unwrap();
    let issued = rows
        .iter()
        .filter(|r| r.action == "confirmation.issue" && r.detail_json.as_deref().is_some_and(|d| d.contains(START_TOOL)))
        .count();
    assert_eq!(issued, 2);
    assert!(!rows.iter().any(|r| r.action == "confirmation.consume"), "{rows:?}");
    assert!(!rows.iter().any(|r| r.action == "collection.start"), "{rows:?}");
}

/// 配置不足以启动、未登录 / 已过期 → 与重放同一个错误，不签发注定失败的票据；即将到期 → 可采集但提示；
/// 预览后配置被改 → 重放 `CONFIRMATION_MISMATCH`（不会按用户没见过的口径启动），重新预览反映新配置。
#[tokio::test]
async fn start_collection_preview_requires_config_and_login_and_ticket_follows_the_config() {
    let server = spawn_server().await;
    let st = &server.state;
    let project_id = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    wait_pi_crashed(st).await;
    let client = connect(server.port, &pi_token(st, project_id)).await.unwrap();

    // 未配置：字段级错误，不签发票据
    let (is_error, env, _) = call(&client, START_TOOL, json!({})).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")));
    assert_eq!(fields(&env), vec!["keywords".to_owned(), "cities".to_owned()]);

    // 已配置但未登录：LOGIN_REQUIRED（details.login_state = missing），不签发票据
    configure(st, project_id).await;
    let (is_error, env, _) = call(&client, START_TOOL, json!({})).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("LOGIN_REQUIRED")), "{env}");
    assert_eq!(env["details"]["login_state"], json!("missing"));
    assert_eq!(env["requiresConfirmation"], json!(null));
    // 持久化的到期时间已过（重启后 profile 会话已死）→ 同样 missing；内存桶在但已到期 → expired
    log_in(st, project_id, "2020-01-01T00:00:00+08:00").await;
    let (is_error, env, _) = call(&client, START_TOOL, json!({})).await;
    assert_eq!((is_error, env["code"].clone(), env["details"]["login_state"].clone()), (Some(true), json!("LOGIN_REQUIRED"), json!("missing")), "{env}");
    put_expired_bucket(st, project_id);
    let (is_error, env, _) = call(&client, START_TOOL, json!({})).await;
    assert_eq!((is_error, env["code"].clone(), env["details"]["login_state"].clone()), (Some(true), json!("LOGIN_REQUIRED"), json!("expired")), "{env}");
    assert!(st.confirm.list_open(None).is_empty());
    let rows = st.audit.list(None, 50).await.unwrap();
    assert!(!rows.iter().any(|r| r.action == "confirmation.issue" && r.detail_json.as_deref().is_some_and(|d| d.contains(START_TOOL))));

    // 即将到期（2 天内）：仍可采集，预览提示建议刷新（桶不在、只看持久化到期时间）
    st.cookies.remove(project_id);
    let soon = bossagent_backend::util::iso_at(time::OffsetDateTime::now_utc() + time::Duration::days(2));
    log_in(st, project_id, &soon).await;
    let (_, env, _) = call(&client, START_TOOL, json!({})).await;
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    let warnings = env["preview"]["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].as_str().unwrap().contains("即将到期"), "{warnings:?}");
    assert!(warnings[0].as_str().unwrap().contains(&soon), "{warnings:?}");

    // 预览 → 批准 → 配置被改（上限 60 → 30）→ 重放：指纹不符；重新预览的新票据反映当前配置
    log_in(st, project_id, "2099-01-01T00:00:00+08:00").await;
    let (_, env, _) = call(&client, START_TOOL, json!({})).await;
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    assert_eq!(env["preview"]["params"]["limits"]["max_jobs"], json!(60));
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{id}/approve"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = rest(st, Method::PUT, &format!("/api/projects/{project_id}/config"), Some(&json!({ "limits": { "max_jobs": 30 } }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (is_error, env, _) = call(&client, START_TOOL, json!({ "confirmation_id": id })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_MISMATCH")), "{env}");
    let (_, env, _) = call(&client, START_TOOL, json!({})).await;
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    assert_eq!(env["preview"]["params"]["limits"]["max_jobs"], json!(30));
    assert_ne!(env["confirmationId"], json!(id));
    let (_, body) = rest(st, Method::GET, &format!("/api/tasks?project_id={project_id}"), None).await;
    assert_eq!(body["data"]["items"], json!([]));
}

/// 采集闭环装配：已配置（Rust 开发 / 后端 × 上海 / 杭州，上限 60）且已登录的方向 + 假 sidecar + BOSS mock + 空闲 CDP 端口。
/// `Fake` 必须活到测试结束（drop 会终止脚本任务）。
struct CollectionFixture {
    server: common::mcp::Server,
    project_id: i64,
    cdp_port: u16,
    boss: Arc<boss_mock::BossMock>,
    fake: fake_sidecar::Fake,
}

async fn collection_server(steps: Vec<fake_sidecar::Step>) -> CollectionFixture {
    let dir = tempfile::tempdir().unwrap();
    let (listener, port) = bind().await;
    let mut state = make_state(dir.path(), Some(TOKEN), Some(5173), port);
    let cdp_port = boss_mock::free_port().await;
    boss_mock::set_setting(&state, KEY_CDP_PORT, &cdp_port.to_string()).await;
    let (boss, zhipin) = boss_mock::spawn_boss(vec![]).await;
    state.zhipin = Arc::new(zhipin);
    let fake = fake_sidecar::spawn(steps);
    *state.sidecar.write().await = fake.client.clone();
    // 领域函数建方向：不拉起 Pi（采集与 Pi 无关）
    let project_id = project(&state, "后端").await.id;
    configure(&state, project_id).await;
    log_in(&state, project_id, "2099-01-01T00:00:00+08:00").await;
    let server = serve(dir, state, listener);
    CollectionFixture { server, project_id, cdp_port, boss, fake }
}

/// 采集剧本：Chrome 就绪 → 登录态确认 → Cookie → 进度 → 一批岗位 → 「批次已处理」→ 长等待（等 stop）。
fn collect_steps() -> Vec<fake_sidecar::Step> {
    const EXPIRES: Option<&'static str> = Some("2099-01-01T00:00:00+08:00");
    vec![
        Step::Log("chrome attached"),
        Step::LoginState(LoginState::Pending, Some(fake_sidecar::FAKE_PID), None),
        Step::LoginState(LoginState::Ok, None, EXPIRES),
        Step::Cookies(vec![
            fake_sidecar::cookie("wt2", fake_sidecar::SECRET_WT2, EXPIRES),
            fake_sidecar::cookie("__zp_stoken__", fake_sidecar::SECRET_STOKEN, None),
            fake_sidecar::cookie("bst", fake_sidecar::SECRET_BST, None),
        ]),
        Step::Progress(fake_sidecar::progress(0, 0, 2, 2, 3)),
        Step::JobsBatch(vec![item_json("mcp-a", "Rust 开发工程师", "某科技公司", 200), item_json("mcp-b", "后端工程师", "另一家公司", 220)]),
        Step::Log("batch handled"),
        Step::Sleep(Duration::from_secs(60)),
    ]
}

/// 用户批准后重放 → 采集任务真正启动并入库；`get_task_status` 跟随进度与日志；`stop_collection` 免确认停止且已入库保留；
/// 运行中再次启动 → `TASK_RUNNING` 且票据作废；结束后仍可按 id 查看历史任务；审计齐全、cookie 值不落盘。
#[tokio::test]
async fn start_collection_approved_replay_runs_task_then_status_and_stop_follow_it() {
    let f = collection_server(collect_steps()).await;
    let st = &f.server.state;
    let mut events = st.bus.subscribe();
    let client = connect(f.server.port, &pi_token(st, f.project_id)).await.unwrap();

    // 预览 → 批准 → 重放：返回 running 任务视图（与 REST 启动走同一领域函数），impact 带实际端口
    let (_, env, _) = call(&client, START_TOOL, json!({})).await;
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    assert_eq!(env["preview"]["warnings"], json!([]));
    assert!(env["preview"]["impact"].as_str().unwrap().contains(&format!("CDP 端口 {}", f.cdp_port)));
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{id}/approve"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (is_error, env, _) = call(&client, START_TOOL, json!({ "confirmation_id": id })).await;
    assert_eq!(is_error, Some(false), "{env}");
    let view = &env["data"];
    assert_eq!(view["kind"], json!("collection"));
    assert_eq!(view["status"], json!("running"));
    assert_eq!(view["project_id"], json!(f.project_id));
    assert_eq!(
        view["params"],
        json!({
            "port": f.cdp_port,
            "reuse_instance": false,
            "keywords": ["Rust 开发", "后端"],
            "cities": ["上海", "杭州"],
            "filters": {},
            "limits": { "new_job_target": 40, "max_jobs": 60, "max_scrolls": 30 },
            "existing_jobs": 0,
        })
    );
    let task_id = view["id"].as_i64().unwrap();
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["status"], json!("approved"));
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["status"], json!("consumed"));
    // 一次性消费：同一票据再次重放 → 410（不会启动第二个任务）
    let (is_error, env, _) = call(&client, START_TOOL, json!({ "confirmation_id": id })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));

    // 批次已入库（剧本在批次后留一行日志作为同步点）
    wait_job_count(st, f.project_id, 2).await;
    let text = wait_log_lines(&client, task_id, "batch handled").await;
    assert!(text.iter().any(|m| m.contains("采集任务开始")), "{text:?}");
    assert!(text.iter().any(|m| m.contains("chrome attached")), "{text:?}");
    assert!(text.iter().any(|m| m.contains("Chrome 已启动")), "{text:?}");
    assert!(text.iter().any(|m| m.contains("批次入库 2 条：新增 2、更新 0、拒绝 0")), "{text:?}");
    assert!(text.iter().any(|m| m.contains("Cookie（wt2、__zp_stoken__、bst）")), "{text:?}");

    // 运行中：状态 + 进度 + 最近日志（与 REST 视图一致）；lines 控制行数；指定 task_id 与缺省一致
    let (is_error, env, _) = call(&client, STATUS_TOOL, json!({})).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!(env["data"]["task"]["id"], json!(task_id));
    assert_eq!(env["data"]["task"]["status"], json!("running"));
    assert_eq!(env["data"]["task"]["progress"]["collected"], json!(2));
    let lines = env["data"]["lines"].as_array().unwrap();
    assert_eq!(lines.len(), text.len(), "默认最多 20 行，不足则全给");
    assert_eq!(lines[0]["n"], json!(1));
    assert_eq!(lines.last().unwrap()["message"], json!("batch handled"));
    let (_, rest_body) = rest(st, Method::GET, &format!("/api/tasks/{task_id}"), None).await;
    assert_eq!(env["data"]["task"], rest_body["data"]);
    let (is_error, env, _) = call(&client, STATUS_TOOL, json!({ "task_id": task_id, "lines": 1 })).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!(env["data"]["task"]["id"], json!(task_id));
    let lines = env["data"]["lines"].as_array().unwrap();
    assert_eq!((lines.len(), lines[0]["message"].as_str().unwrap()), (1, "batch handled"));
    let (is_error, env, _) = call(&client, STATUS_TOOL, json!({ "lines": 200 })).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!(env["data"]["lines"].as_array().unwrap().len(), text.len());

    // 运行中再次预览：提示任务在跑；批准后重放 → TASK_RUNNING（与 REST 同一错误）且票据作废，不新增任务行
    let (_, env, _) = call(&client, START_TOOL, json!({})).await;
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    let warnings = env["preview"]["warnings"].as_array().unwrap();
    assert!(warnings.iter().any(|w| w.as_str().unwrap().contains("任务正在运行")), "{warnings:?}");
    let again = env["confirmationId"].as_str().unwrap().to_owned();
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{again}/approve"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (is_error, env, _) = call(&client, START_TOOL, json!({ "confirmation_id": again })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("TASK_RUNNING")), "{env}");
    assert_eq!(env["details"]["current"]["id"], json!(task_id));
    assert!(st.confirm.list_open(None).is_empty());
    let (_, body) = rest(st, Method::GET, &format!("/api/tasks?project_id={}", f.project_id), None).await;
    assert_eq!(body["data"]["items"].as_array().unwrap().len(), 1);
    let collect_commands = f.fake.commands.lock().unwrap().iter().filter(|c| c["type"] == json!("collect")).count();
    assert_eq!(collect_commands, 1);

    // 停止：免确认 → stopping；任务 → stopped，已入库保留；sidecar 收到不带 id 的 stop；账号复核恰好一次
    let (is_error, env, _) = call(&client, STOP_TOOL, json!({})).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!(env["data"]["stopped"], json!(true));
    assert_eq!(env["data"]["task"]["status"], json!("stopping"));
    assert_eq!(env["data"]["task"]["id"], json!(task_id));
    assert!(env["data"]["message"].as_str().unwrap().contains("已入库"), "{env}");
    let done = wait_task_finished(st, task_id).await;
    assert_eq!(done["status"], json!("stopped"));
    assert_eq!(done["stats"]["stopped"], json!(true));
    assert_eq!(done["stats"]["ingest"]["inserted"], json!(2));
    let stops = f.fake.stop_commands();
    assert_eq!(stops.len(), 1, "{stops:?}");
    assert!(stops[0]["id"].is_null(), "{stops:?}");
    assert_eq!(f.boss.hits(), 1);

    // 没有任务在跑：stop 幂等；缺省状态为空；历史任务仍可按 id 查看（日志尾部含停止确认）
    let (is_error, env, _) = call(&client, STOP_TOOL, json!({})).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!(env["data"], json!({ "stopped": false, "task": null, "message": "当前没有正在运行的采集任务" }));
    let (_, env, _) = call(&client, STATUS_TOOL, json!({})).await;
    assert_eq!(env["data"], json!({ "task": null, "lines": [] }));
    let (_, env, _) = call(&client, STATUS_TOOL, json!({ "task_id": task_id, "lines": 200 })).await;
    assert_eq!(env["data"]["task"]["status"], json!("stopped"));
    let text: Vec<&str> = env["data"]["lines"].as_array().unwrap().iter().map(|l| l["message"].as_str().unwrap()).collect();
    assert!(text.iter().any(|m| m.contains("已请求停止")), "{text:?}");

    // 结束后可再次预览：impact 提示库中已有岗位（已入库的只刷新列表字段）
    let (_, env, _) = call(&client, START_TOOL, json!({})).await;
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    assert!(env["preview"]["impact"].as_str().unwrap().contains("库中已有 2 条岗位"), "{}", env["preview"]["impact"]);

    // 审计：签发 / 批准 / 消费 / 采集启动 / 停止请求；cookie 值不进审计与日志文件
    let rows = st.audit.list(None, 50).await.unwrap();
    for action in ["confirmation.issue", "confirmation.approve", "confirmation.consume", "collection.start", "task.stop.request"] {
        assert!(rows.iter().any(|r| r.action == action), "missing audit {action}");
    }
    let start = rows.iter().find(|r| r.action == "collection.start").unwrap();
    assert_eq!(start.target.as_deref(), Some(task_id.to_string().as_str()));
    fake_sidecar::assert_no_secrets_everywhere(st);
}

/// 方向隔离与任务类型：别的方向的任务看不到也停不了；外部只读 token 指向该方向则可见；登录任务可见但
/// `stop_collection` 不管它；`lines` 越界与 Pi token 指定 project_id → VALIDATION。
#[tokio::test]
async fn task_status_and_stop_are_scoped_to_the_project_and_to_collection_tasks() {
    let server = spawn_server().await;
    let st = &server.state;
    let a_id = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    let b_id = create_project_via_rest(st, "前端").await["id"].as_i64().unwrap();
    let pi_a = connect(server.port, &pi_token(st, a_id)).await.unwrap();
    let pi_b = connect(server.port, &pi_token(st, b_id)).await.unwrap();
    st.agent_tokens.insert("ext-secret", McpScope { project_id: None, kind: ScopeKind::External });
    let ext = connect(server.port, "ext-secret").await.expect("external client");
    let idle = json!({ "stopped": false, "task": null, "message": "当前没有正在运行的采集任务" });

    // B 方向的采集任务在跑：A 方向看不到（缺省与指定 id 都不泄漏）、也停不了；任务照常运行
    let (slot_b, _rx_b, running_b) = launch_fake_task(st, b_id, TaskKind::Collection).await;
    let (_, env, _) = call(&pi_a, STATUS_TOOL, json!({})).await;
    assert_eq!(env["data"], json!({ "task": null, "lines": [] }));
    let (is_error, env, _) = call(&pi_a, STATUS_TOOL, json!({ "task_id": running_b.id })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")));
    let (is_error, env, _) = call(&pi_a, STOP_TOOL, json!({})).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), idle.clone()));
    assert_eq!(st.tasks.current().map(|t| t.id), Some(running_b.id));
    assert_eq!(st.tasks.current().map(|t| t.status), Some(TaskStatus::Running));

    // 外部只读 token 显式指向 B：任务视图可见；未指定方向 / 方向不存在 → VALIDATION / 404；写工具关闭
    let (is_error, env, _) = call(&ext, STATUS_TOOL, json!({ "project_id": b_id })).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!(env["data"]["task"]["id"], json!(running_b.id));
    assert_eq!(env["data"]["task"]["status"], json!("running"));
    assert_eq!(env["data"]["lines"], json!([]));
    let (is_error, env, _) = call(&ext, STOP_TOOL, json!({})).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("FORBIDDEN")));

    // B 方向自己：缺省即当前任务；stop_collection 停它（审计 kind = collection），再停一次仍报 stopping（幂等）
    let (_, env, _) = call(&pi_b, STATUS_TOOL, json!({})).await;
    assert_eq!(env["data"]["task"]["id"], json!(running_b.id));
    let (is_error, env, _) = call(&pi_b, STOP_TOOL, json!({})).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!((env["data"]["stopped"].clone(), env["data"]["task"]["status"].clone()), (json!(true), json!("stopping")));
    let rows = st.audit.list(None, 50).await.unwrap();
    let stop = rows.iter().find(|r| r.action == "task.stop.request").unwrap();
    assert_eq!(stop.target.as_deref(), Some(running_b.id.to_string().as_str()));
    assert!(stop.detail_json.as_deref().unwrap().contains("collection"), "{}", stop.detail_json.as_deref().unwrap());
    let (_, env, _) = call(&pi_b, STOP_TOOL, json!({})).await;
    assert_eq!((env["data"]["stopped"].clone(), env["data"]["task"]["status"].clone()), (json!(true), json!("stopping")));
    finish_fake_task(st, slot_b, running_b.id, TaskStatus::Stopped, None).await;
    // 终态后：缺省为空（没有运行中的任务）
    let (is_error, env, _) = call(&pi_b, STOP_TOOL, json!({})).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), idle.clone()));
    let (_, env, _) = call(&pi_b, STATUS_TOOL, json!({})).await;
    assert_eq!(env["data"], json!({ "task": null, "lines": [] }));
    let (_, env, _) = call(&pi_b, STATUS_TOOL, json!({ "task_id": running_b.id })).await;
    assert_eq!(env["data"]["task"]["status"], json!("stopped"));

    // 登录任务在跑（A 方向）：get_task_status 看得到，但 stop_collection 不管它（误停登录会让用户重来）
    let (slot_a, _rx_a, login) = launch_fake_task(st, a_id, TaskKind::Login).await;
    let (_, env, _) = call(&pi_a, STATUS_TOOL, json!({})).await;
    assert_eq!((env["data"]["task"]["id"].clone(), env["data"]["task"]["kind"].clone()), (json!(login.id), json!("login")));
    let (is_error, env, _) = call(&pi_a, STOP_TOOL, json!({})).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), idle));
    assert!(st.tasks.is_active(login.id));
    assert_eq!(st.tasks.current().map(|t| t.status), Some(TaskStatus::Running));
    finish_fake_task(st, slot_a, login.id, TaskStatus::Done, None).await;

    // 参数校验：lines 越界 → VALIDATION；Pi token 不能指定 project_id；不存在的任务 → 404
    for bad in [0, 201] {
        let (is_error, env, _) = call(&pi_a, STATUS_TOOL, json!({ "lines": bad })).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")), "lines {bad}");
    }
    let (is_error, env, _) = call(&pi_a, STATUS_TOOL, json!({ "project_id": a_id })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")));
    let (is_error, env, _) = call(&pi_a, STATUS_TOOL, json!({ "task_id": 9999 })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")));
}
