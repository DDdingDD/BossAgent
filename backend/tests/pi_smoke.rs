//! 真实 Pi 冒烟（ARCH §14.1 验证项 #3 #4 #11）。`#[ignore]`：本机全局安装 Pi 1.6.x 时用 `cargo test --ignored pi_smoke` 运行。
//!
//! 覆盖：随包扩展 `resources/pi-extensions/bossagent.ts` 被真实 Pi 以 `-e` 加载（`get_commands` 含 `bossagent:health`，
//! 无 `extension_error`；相对导入的 `interview-turn.mjs` 一并加载）；`resources_discover` 贡献的 `resources/skills` 被真实 Pi 识别
//! （`skill:job-search` / `skill:mock-interview` / `skill:resume-match` / `skill:tailor-resume` / `skill:hr-communication` 命令）；
//! `/bossagent:health` → `disposition:"handled"`，`entry_appended` 的 `bossagent.health`
//! 条目里声明的工具恰为 32 个 `mcp__bossagent__*`，无内置工具与 `tool_search`；`--approve` 是一次性信任决定，前后
//! `trust.json` 无变化；
//! 条目里的 `agentDir` 指向自管目录 `<HOME>/agent/pi`，而非 `~/.pi/agent`（ADR-021）。
//! 技能正文是否内联进系统提示（`before_agent_start`）需要模型回合，留给 S9 的真实模型 e2e 人工验收。

mod common;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bossagent_backend::agent::events::HEALTH_ENTRY;
use bossagent_backend::agent::{locate, PiStatus};
use bossagent_backend::api::rest::projects::create_project;
use bossagent_backend::bus::{Envelope, KIND_AGENT_EVENT};
use bossagent_backend::config::EnvConfig;
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::settings::{SettingsRepo, KEY_PI_PACKAGE_DIR};
use bossagent_backend::test_support::{app, make_state_with_config};
use common::{configure_models, key_path};
use serde_json::{json, Value};
use tokio::sync::broadcast;

const TOKEN: &str = "smoke-token";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// 全局安装的 Pi 1.6.x；缺失时跳过（冒烟只在开发机显式运行）。
fn real_pi() -> Option<locate::PiPackage> {
    let pkg = locate::locate(None).ok()?;
    locate::version_supported(&pkg.version).then_some(pkg)
}

struct Server {
    dir: tempfile::TempDir,
    state: AppState,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// 真实监听的服务（Pi 启动后要连上 `/mcp`）；资源目录指向仓库 `resources/`，清空 `pi.package_dir` 以命中全局 Pi。
async fn spawn_server() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let cfg = EnvConfig {
        home: dir.path().to_path_buf(),
        port,
        runtime_token: Some(TOKEN.into()),
        resource_dir: repo_root().join("resources"),
        web_dir: None,
        dev: None,
    };
    let state = make_state_with_config(cfg, port);
    state.db.with_conn(|c| SettingsRepo::delete(c, KEY_PI_PACKAGE_DIR)).await.expect("clear pi.package_dir");
    let app = app(state.clone());
    let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server { dir, state, handle }
}

/// 下一条 `agent.event` 的原始 Pi 事件。
async fn next_agent_event(rx: &mut broadcast::Receiver<Envelope>) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let env = tokio::time::timeout(remaining, rx.recv())
            .await
            .unwrap_or_else(|_| panic!("等待 agent.event 超时"))
            .expect("bus open");
        if env.kind == KIND_AGENT_EVENT {
            return env.payload;
        }
    }
}

/// 等待 `bossagent.health` 条目事件并返回其 `data`；期间出现 `extension_error` 立即失败。
async fn wait_health(rx: &mut broadcast::Receiver<Envelope>) -> Value {
    loop {
        let ev = next_agent_event(rx).await;
        assert_ne!(ev["type"], "extension_error", "扩展错误：{ev}");
        if ev["type"] == "entry_appended" && ev["entry"]["customType"] == HEALTH_ENTRY {
            return ev["entry"]["data"].clone();
        }
    }
}

fn tool_names(data: &Value) -> Vec<String> {
    let mut names: Vec<String> = data["tools"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_owned)).collect()).unwrap_or_default();
    names.sort();
    names
}

#[tokio::test]
#[ignore = "需要本机全局安装 Pi 1.6.x：cargo test --ignored pi_smoke"]
async fn real_pi_loads_extension_and_health_reports_only_mcp_tools() {
    let Some(pkg) = real_pi() else {
        eprintln!("pi 1.6.x not found on this machine; skipping");
        return;
    };
    let server = spawn_server().await;
    let state = &server.state;
    // 内置 provider + 测试 Key（ADR-021：只落自管目录的 models.json）→ Pi 列出模型。
    // 仍需通过真实 set_model 显式选择，测试不得把 Pi 自动选择当作用户选择。
    configure_models(state);
    assert!(server.dir.path().join("agent").join("pi").join("models.json").is_file(), "models.json 应在 <HOME>/agent/pi 下");
    let trust_file = state.paths.agent_pi.join("trust.json");
    let trust_before = std::fs::read(&trust_file).ok();
    let project = create_project(state, "冒烟", json!({})).await.expect("create project").0;
    state.pi.start_current(state).await.expect("start pi");
    let snap = common::wait_status(state, PiStatus::NoModel).await;
    assert_eq!(snap.project_id, Some(project.id));
    assert!(snap.model.is_none());
    let available = state.pi.get_available_models().await.expect("available models");
    let selected = available.first().expect("provider configured above must expose a model");
    let provider = selected["provider"].as_str().expect("model provider");
    let model_id = selected["id"].as_str().expect("model id");
    state.pi.set_model(state, provider, model_id).await.expect("explicitly select model");
    let snap = common::wait_status(state, PiStatus::Ready).await;
    assert_eq!(snap.model.as_ref().and_then(|m| m["id"].as_str()), Some(model_id));

    // 扩展已被加载：命令可见且来源为扩展；加载阶段没有 extension_error
    let mut events = state.bus.subscribe();
    let commands = state.pi.get_commands().await.expect("get_commands");
    let health_cmd = commands.iter().find(|c| c["name"] == "bossagent:health").expect("扩展命令 bossagent:health 已注册");
    assert_eq!(health_cmd["source"], json!("extension"));
    assert!(health_cmd["sourceInfo"]["path"].as_str().is_some_and(|p| p.ends_with("bossagent.ts")), "{health_cmd}");

    // `resources_discover` → skillPaths：真实 Pi 读到了随包技能（front-matter 合法才会出现在命令表；清单同 `skills.rs`）
    for skill in ["job-search", "mock-interview", "resume-match", "tailor-resume", "hr-communication"] {
        let skill_cmd = commands.iter().find(|c| c["name"] == format!("skill:{skill}")).unwrap_or_else(|| panic!("随包技能 {skill} 被 Pi 识别"));
        assert_eq!(skill_cmd["source"], json!("skill"));
        let skill_path = skill_cmd["sourceInfo"]["path"].as_str().expect("skill path");
        assert!(skill_path.replace('\\', "/").ends_with(&format!("resources/skills/{skill}/SKILL.md")), "{skill_path}");
    }

    // MCP 服务器在 Pi 内后台连接：工具未就绪前 health 条目可能偏少，轮询直到齐全（上限 15 s）
    let mut expected: Vec<String> = [
        "list_projects",
        "get_project",
        "create_project",
        "update_project_config",
        "request_login",
        "start_collection",
        "stop_collection",
        "get_login_state",
        "get_task_status",
        "search_jobs",
        "get_job",
        "get_resume",
        "get_profile",
        "upsert_profile_items",
        "confirm_profile_items",
        "list_candidates",
        "set_candidate_status",
        "save_job_assessments",
        "get_resume_suggestions",
        "list_tailored_resumes",
        "get_tailored_resume",
        "save_resume_suggestions",
        "save_tailored_resume",
        "get_conversation",
        "list_conversations",
        "send_greeting",
        "send_message",
        "exchange_wechat",
        "list_interviews",
        "get_interview",
        "create_interview",
        "finish_interview",
    ]
    .iter()
    .map(|t| format!("mcp__bossagent__{t}"))
    .collect();
    expected.sort();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut attempts = 0;
    let data = loop {
        attempts += 1;
        let disposition = state.pi.prompt(state, "/bossagent:health").await.expect("prompt");
        assert_eq!(disposition, "handled", "扩展命令由 Pi 判定为 handled，不启动模型回合");
        let data = wait_health(&mut events).await;
        if tool_names(&data) == expected {
            break data;
        }
        assert!(Instant::now() < deadline, "MCP 工具未在期限内就绪：{data}；stderr：{:?}", state.pi.stderr_tail());
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    eprintln!("health tools ready after {attempts} attempt(s): {}", data["tools"]);

    // 验证项 #4：恰好 32 个 mcp__bossagent__*，无内置工具、无 tool_search
    assert!(tool_names(&data).iter().all(|t| t.starts_with("mcp__bossagent__")), "{data}");
    assert_eq!(state.pi.snapshot().health_tools, Some(32));
    assert_eq!(data["piVersion"], json!(pkg.version));
    assert_eq!(data["model"], snap.model.as_ref().map(|m| m["id"].clone()).unwrap_or(Value::Null), "条目记录当前模型 id");
    // 验证项 #11：Pi 使用的是自管目录，不是 ~/.pi/agent
    let agent_dir = Path::new(data["agentDir"].as_str().expect("agentDir"));
    assert_eq!(key_path(agent_dir), key_path(&state.paths.agent_pi), "{}", agent_dir.display());

    // 验证项 #3：--approve 为一次性决定，不写 trust.json
    assert_eq!(std::fs::read(&trust_file).ok(), trust_before, "trust.json 不应被改写");
    assert!(!trust_file.exists(), "一次性信任决定不应持久化：{}", trust_file.display());

    // 会话文件路径位于本方向工作区（ADR-005）。Pi 只在出现首条用户 / 助手消息时才创建会话文件，
    // 自定义条目（health）不触发落盘：`get_state.sessionFile` 是规划路径，此时文件尚不存在。
    let file = snap.session.as_ref().and_then(|s| s.file.as_ref()).expect("session file");
    let sessions_dir = state.workspace_for(&project).join("agent").join("sessions");
    assert!(key_path(Path::new(file)).starts_with(&key_path(&sessions_dir)), "{file}");
    assert!(!Path::new(file).exists(), "仅有自定义条目时 Pi 不应已落盘会话文件：{file}");

    // 没有 agent_start / agent_settled：handled 命令不改变状态
    assert_eq!(state.pi.snapshot().status, PiStatus::Ready);

    state.pi.stop(state).await.expect("stop pi");
    assert_eq!(state.pi.snapshot().status, PiStatus::Idle);
}
