//! 集成测试共用装配：Pi 进程相关（mock Pi 包、剧本、脚本回复、状态等待）；MCP 相关见 [`mcp`]；WebSocket 客户端见 [`ws`]；
//! 假 sidecar（`tokio::io::simplex` 脚本化回放）见 [`fake_sidecar`]；BOSS wapi mock 与设置键小工具见 [`boss_mock`]；
//! 回环 MQTT-over-WebSocket mock broker 见 [`mqtt_mock`]；回环 WebDriver mock（按脚本标记路由）见 [`webdriver_mock`]；
//! 回环 CDP mock（假扮 Chrome DevTools 端点）见 [`cdp_mock`]；岗位库测试数据集见 [`jobs`]；
//! 平台写装配（preview → approve → execute 小工具）见 [`writes`]；
//! 假任务（占住串行槽位但不跑执行器）见 [`launch_fake_task`]；模拟面试的脚本回复、直接入库与快捷动作小工具也在本文件。
#![allow(dead_code)]

pub mod boss_mock;
pub mod cdp_mock;
pub mod fake_sidecar;
pub mod jobs;
pub mod mcp;
pub mod mqtt_mock;
pub mod webdriver_mock;
pub mod writes;
pub mod ws;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use bossagent_backend::agent::{models, PiStatus};
use bossagent_backend::api::rest::projects::create_project;
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::interviews::InterviewRepo;
use bossagent_backend::storage::repos::projects::Project;
use bossagent_backend::storage::repos::settings::{project_model_key, SettingsRepo, KEY_PI_PACKAGE_DIR};
use bossagent_backend::storage::repos::tasks::{TaskRepo, TaskRow};
use bossagent_backend::tasks::events::TaskEnvelope;
use bossagent_backend::tasks::queue::{TaskKind, TaskSlot, TaskStatus};
use bossagent_backend::tasks::service;
use bossagent_backend::test_support::make_state;
use serde_json::{json, Value};
use tokio::sync::{broadcast, watch};

/// 本机没有 Node 时跳过（进程级测试依赖 `node`）。
pub fn require_node() {
    if bossagent_backend::agent::locate::node_version().is_none() {
        eprintln!("node not found on PATH; skipping");
        // 以"成功"方式结束：测试函数直接 return 由调用方处理
    }
}

pub fn has_node() -> bool {
    bossagent_backend::agent::locate::node_version().is_some()
}

/// 在 `home` 下放置一个指向 mock 脚本的假 Pi 包（版本 1.6.0），返回包目录。
pub fn mock_package(home: &Path) -> PathBuf {
    let pkg = home.join("pi-mock-pkg");
    std::fs::create_dir_all(&pkg).expect("create mock pkg dir");
    std::fs::write(
        pkg.join("package.json"),
        r#"{"name":"@earendil-works/pi-coding-agent","version":"1.6.0","bin":{"pi":"pi-mock.mjs"}}"#,
    )
    .expect("write mock package.json");
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("mock").join("pi-mock.mjs");
    std::fs::copy(src, pkg.join("pi-mock.mjs")).expect("copy mock script");
    pkg
}

/// 写入 mock 剧本（Pi 启动时读取；改剧本后需重启进程）。
pub fn set_scenario(state: &AppState, scenario: &str) {
    let dir = &state.paths.agent_pi;
    std::fs::create_dir_all(dir).expect("create agent pi dir");
    std::fs::write(dir.join("mock-scenario"), scenario).expect("write scenario");
}

/// 把随包扩展旁边的面试回合解析器复制到测试 Home 的扩展目录：mock Pi 从 `-e` 所在目录导入它，
/// 用来把带标记的脚本回复拆成 `bossagent.interview_turn` 条目。
pub fn copy_interview_extension(state: &AppState) {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("resources").join("pi-extensions").join("interview-turn.mjs");
    let dir = state.paths.resource_dir.join("pi-extensions");
    std::fs::create_dir_all(&dir).expect("create pi-extensions dir");
    std::fs::copy(src, dir.join("interview-turn.mjs")).expect("copy interview-turn.mjs");
}

/// 写入 mock Pi 的脚本回复队列：之后每次 prompt 取走第一条作为助手回复（取走即从文件里删掉）；
/// 队列空了沿用 mock 的固定回复。
pub fn set_replies(state: &AppState, replies: &[&str]) {
    let dir = &state.paths.agent_pi;
    std::fs::create_dir_all(dir).expect("create agent pi dir");
    std::fs::write(dir.join("mock-replies.json"), serde_json::to_string(replies).expect("serialize replies")).expect("write mock replies");
}

/// 不经 MCP，直接入库一场绑定在 `pi_session_id` 上的进行中面试（技术面 · 自适应 · 6 题），返回面试 id。
pub async fn seed_active_interview(state: &AppState, project_id: i64, job_id: i64, pi_session_id: &str) -> i64 {
    let keys = ["rust_basics", "concurrency", "storage", "system_design", "soft_skills"];
    let dimensions: Vec<Value> = keys.iter().map(|k| json!({ "key": k, "name": k, "weight": 20 })).collect();
    let plan = json!({ "dimensions": dimensions, "outline": [], "based_on_resume": true }).to_string();
    let ts = bossagent_backend::util::now_iso();
    let (pi_session_id, ts) = (pi_session_id.to_owned(), ts);
    state
        .db
        .with_conn(move |c| InterviewRepo::insert(c, project_id, job_id, "technical", Some("auto"), Some(6), &plan, &pi_session_id, &ts))
        .await
        .expect("seed active interview")
}

/// 轮询 `GET /api/interviews/:id?project_id=` 直到 `pred` 对详情成立（10 s），返回该详情。
pub async fn wait_interview(state: &AppState, project_id: i64, id: i64, pred: impl Fn(&Value) -> bool + Send) -> Value {
    let uri = format!("/api/interviews/{id}?project_id={project_id}");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (status, body) = mcp::rest(state, Method::GET, &uri, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let detail = body["data"].clone();
        if pred(&detail) {
            return detail;
        }
        assert!(Instant::now() < deadline, "面试 {id} 未在期限内满足条件：{detail}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 对话页快捷动作 `POST /api/interviews/:id/action` `{kind}` → `(状态码, 响应体)`。
pub async fn interview_action(state: &AppState, project_id: i64, id: i64, kind: &str) -> (StatusCode, Value) {
    let uri = format!("/api/interviews/{id}/action?project_id={project_id}");
    mcp::rest(state, Method::POST, &uri, Some(&json!({ "kind": kind }))).await
}

/// 装配隔离的 AppState（端口固定 43127，oneshot 测试用），并把 `pi.package_dir` 指向 mock 包。
pub async fn mock_state(home: &Path, scenario: &str) -> AppState {
    mock_state_on(home, scenario, 43127).await
}

/// 同 `mock_state`，但指定后端端口（真实监听的测试需要与实际端口一致）。
pub async fn mock_state_on(home: &Path, scenario: &str, port: u16) -> AppState {
    let state = make_state(home, Some("test-token"), Some(5173), port);
    let pkg = mock_package(home);
    set_scenario(&state, scenario);
    let (pkg, ts) = (pkg.to_string_lossy().to_string(), bossagent_backend::util::now_iso());
    state
        .db
        .with_conn(move |c| SettingsRepo::set(c, KEY_PI_PACKAGE_DIR, &pkg, &ts))
        .await
        .expect("set pi.package_dir");
    state
}

/// 创建一个未显式选择模型的方向（首个方向自动成为当前）。
/// 领域函数本身不会拉起 Pi；调用方可覆盖“Pi 自动返回首个模型，但用户尚未选择”的路径。
pub async fn project_without_model(state: &AppState, name: &str) -> Project {
    create_project(state, name, Value::Object(Default::default()))
        .await
        .expect("create project")
        .0
}

/// 在启动对应方向的 Pi 之前写入用户模型选择。
pub async fn set_project_model(state: &AppState, project_id: i64, model: &str) {
    let key = project_model_key(project_id);
    let value = model.to_owned();
    let ts = bossagent_backend::util::now_iso();
    state
        .db
        .with_conn(move |c| SettingsRepo::set(c, &key, &value, &ts))
        .await
        .expect("set project model");
}

/// 创建一个普通测试方向，并在显式启动/切换前保存 mock 模型选择。
pub async fn project(state: &AppState, name: &str) -> Project {
    let project = project_without_model(state, name).await;
    set_project_model(state, project.id, "mock/mock-sonnet").await;
    project
}

/// 轮询直到状态为 `want`（默认 25 s：启动超时 20 s + 余量）。
pub async fn wait_status(state: &AppState, want: PiStatus) -> bossagent_backend::agent::PiSnapshot {
    wait_status_for(state, want, Duration::from_secs(25)).await
}

pub async fn wait_status_for(state: &AppState, want: PiStatus, timeout: Duration) -> bossagent_backend::agent::PiSnapshot {
    let deadline = Instant::now() + timeout;
    loop {
        let snap = state.pi.snapshot();
        if snap.status == want {
            return snap;
        }
        assert!(Instant::now() < deadline, "等待 {want:?} 超时，当前 {:?}，error={:?}", snap.status, snap.error);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 首个方向经 REST 创建后会后台拉起 Pi（§7.3）；没有 mock 包时必然启动失败 → 等到 `Crashed` 再操作工作区文件，
/// 否则 `Spawning` 期间的配置写入会被推迟（§6.4「Pi 运行中不改」）。
pub async fn wait_pi_crashed(state: &AppState) {
    wait_status_for(state, PiStatus::Crashed, Duration::from_secs(10)).await;
}

/// 等待总线出现指定 kind 的事件并返回其载荷。
pub async fn wait_event(state: &AppState, kind: &'static str, timeout: Duration) -> Value {
    let mut rx = state.bus.subscribe();
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let env = tokio::time::timeout(remaining, rx.recv())
            .await
            .unwrap_or_else(|_| panic!("等待事件 {kind} 超时"))
            .expect("bus open");
        if env.kind == kind {
            return env.payload;
        }
    }
}

/// 写入一个内置 provider 的 Key（ADR-021：只落 models.json）。
pub fn configure_models(state: &AppState) {
    models::upsert_provider(
        &state.paths,
        &models::ProviderInput {
            id: "anthropic".into(),
            api_key: Some("sk-test-1234".into()),
            ..Default::default()
        },
    )
    .expect("write models.json");
}

/// 路径比较用：规范化（存在则 canonicalize）后小写，兼容 Windows 分隔符与大小写。
pub fn key_path(p: &Path) -> String {
    bossagent_backend::util::normalize_path(p).to_string_lossy().to_lowercase()
}

/// 等待指定方向进入 Ready（后台切换时，旧的 Ready 快照可能先被看到）。
pub async fn wait_ready_for(state: &AppState, project_id: i64) -> bossagent_backend::agent::PiSnapshot {
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        let snap = state.pi.snapshot();
        if snap.status == PiStatus::Ready && snap.project_id == Some(project_id) {
            return snap;
        }
        assert!(Instant::now() < deadline, "等待方向 {project_id} Ready 超时，当前 {:?} / {:?}", snap.status, snap.project_id);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 等待总线上的 `agent_settled`，同时记录是否见过流式状态与 message_update（prompt 前调用以订阅在先）。
pub async fn collect_until_settled(state: &AppState) -> (bool, bool, Value) {
    use bossagent_backend::bus::{KIND_AGENT_EVENT, KIND_PI_STATE};
    let mut rx = state.bus.subscribe();
    let deadline = Instant::now() + Duration::from_secs(15);
    let (mut saw_streaming, mut saw_update) = (false, false);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let env = tokio::time::timeout(remaining, rx.recv())
            .await
            .ok()
            .and_then(|r| r.ok())
            .expect("bus event before deadline");
        match env.kind.as_str() {
            KIND_PI_STATE if env.payload["status"] == "streaming" => saw_streaming = true,
            KIND_AGENT_EVENT => match env.payload["type"].as_str() {
                Some("message_update") => saw_update = true,
                Some("agent_settled") => return (saw_streaming, saw_update, env.payload),
                _ => {}
            },
            _ => {}
        }
    }
}

/// 发送消息并等待本轮结束（agent_settled），返回 disposition 与 settled 载荷。
pub async fn prompt_and_settle(state: &AppState, message: &str) -> (String, Value) {
    let collector = tokio::spawn({
        let state = state.clone();
        async move { collect_until_settled(&state).await }
    });
    let disposition = state.pi.prompt(state, message).await.expect("prompt");
    let (_, _, settled) = collector.await.expect("collector");
    (disposition, settled)
}

/// 起一个「假」任务：走与执行器相同的时序（reserve 槽位 → 插 `queued` 行 → 发 `task.update` → launch →
/// 行置 `running` → 再发 `task.update`），但不跑任何执行器——只占住串行槽位，供 REST / WS / 停止路径测试。
/// 返回槽位（drop 即释放）、取消接收端与刷新后的任务行。
pub async fn launch_fake_task(state: &AppState, project_id: i64, kind: TaskKind) -> (TaskSlot, watch::Receiver<bool>, TaskRow) {
    let slot = state.tasks.reserve().expect("reserve slot");
    let project = state.require_project(project_id).await.expect("project");
    let queued = service::enqueue(state, &project, kind, json!({})).await.expect("enqueue");
    let rx = service::launch(state, &slot, &queued, kind).await;
    let row = service::require_task(state, queued.id).await.expect("reload task");
    (slot, rx, row)
}

/// 结束假任务：行写终态 → 队列状态同步 → 发 `task.update` → 释放槽位（执行器收尾的同款顺序）。
pub async fn finish_fake_task(state: &AppState, slot: TaskSlot, task_id: i64, status: TaskStatus, error_code: Option<&str>) {
    let ts = bossagent_backend::util::now_iso();
    let (id, status_str, error_code) = (task_id, status.as_str(), error_code.map(str::to_owned));
    state
        .db
        .with_conn(move |c| TaskRepo::finish(c, id, status_str, error_code.as_deref(), None, None, &ts))
        .await
        .expect("finish task");
    state.tasks.set_status(task_id, status);
    let view = service::view_of(state, task_id).await.expect("view");
    service::publish_update(state, &view);
    drop(slot);
}

/// 等待任务总线上下一帧 `kind` 事件（跳过其他 kind；10 s 超时）。
pub async fn next_task_event(rx: &mut broadcast::Receiver<TaskEnvelope>, kind: &str) -> TaskEnvelope {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let env = tokio::time::timeout(remaining, rx.recv())
            .await
            .unwrap_or_else(|_| panic!("等待任务事件 {kind} 超时"))
            .expect("task bus open");
        if env.kind == kind {
            return env;
        }
    }
}
