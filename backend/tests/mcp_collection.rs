//! `update_project_config` 两阶段写闭环（PRD F-02-02 / ARCH §8.5、§9.4）：Agent 友好参数（城市名 / 中文标签 → 代码）、
//! 预览契约与缺项警告；pending / 参数不符 / 拒绝 / 被取代 均不落库；用户批准后重放才生效并同步 AGENTS.md；审计齐全。
//! 等价表达（城市名 vs `{城市名: 城市码}`）指纹相同；Pi 运行中更新 → 配置落库但 AGENTS.md 推迟到下次启动。
//!
//! `request_login` / `get_login_state`（PRD F-02-01 / F-09-03）：预览说明端口与时限且从不拉起任务；用户批准后重放才经
//! `tasks::login::start_login` 启动登录任务（假 sidecar + BOSS mock，`cdp.port` 指向空闲端口，不碰真实 Chrome）；
//! `get_login_state` 与 REST `GET /api/login-state` 同一视图；队列被占时重放 → `TASK_RUNNING` 且票据作废。

mod common;

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use bossagent_backend::agent::PiStatus;
use bossagent_backend::storage::repos::settings::KEY_CDP_PORT;
use bossagent_backend::tasks::queue::{TaskKind, TaskStatus};
use bossagent_backend::test_support::make_state;
use serde_json::{json, Value};

use common::mcp::{
    agents_md, bind, call, connect, create_project_via_rest, next_event, pi_token, replay_args, rest, serve, spawn_mock_server,
    spawn_server, wait_task_finished, TOKEN,
};
use common::{boss_mock, fake_sidecar, has_node, launch_fake_task, finish_fake_task, project, wait_pi_crashed, wait_status};

const TOOL: &str = "update_project_config";
const LOGIN_TOOL: &str = "request_login";
const STATE_TOOL: &str = "get_login_state";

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
