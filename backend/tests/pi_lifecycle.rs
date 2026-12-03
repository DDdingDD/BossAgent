//! `PiManager` 生命周期（ARCH §6.9、§7.1、§7.3、§7.4、§8.6；验证项 #1 #8 #10）：用 Node mock 走真实子进程。
//!
//! 覆盖：就绪门控（Ready / NoModel，不自动选模型）、流式 → agent_settled → Ready、abort、崩溃（stderr 尾部）、
//! 跨方向切换（新 cwd、旧 token 失效）、有序停止、模型持久化与恢复、子进程 env 白名单（绝无运行时令牌）。

mod common;

use std::time::{Duration, Instant};

use bossagent_backend::agent::{models, PiStatus};
use bossagent_backend::error::ErrorCode;
use bossagent_backend::storage::repos::settings::{project_model_key, SettingsRepo};
use common::*;
use serde_json::json;

fn skip_without_node() -> bool {
    if has_node() {
        return false;
    }
    eprintln!("node not found on PATH; skipping");
    true
}

fn model_ref(snap: &bossagent_backend::agent::PiSnapshot) -> Option<String> {
    snap.model.as_ref().and_then(models::model_ref)
}

fn mock_gate(state: &bossagent_backend::state::AppState, kind: &str, suffix: &str) -> std::path::PathBuf {
    state.paths.agent_pi.join(format!("mock-{kind}-{suffix}"))
}

async fn wait_mock_gate(state: &bossagent_backend::state::AppState, kind: &str) {
    let entered = mock_gate(state, kind, "entered");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !entered.exists() {
        if Instant::now() >= deadline {
            // 即使等待失败也不要把一个永久卡在门闩上的 Node 进程留给测试进程清理。
            let _ = std::fs::write(mock_gate(state, kind, "release"), "timeout cleanup");
            panic!("等待 mock {kind} 门闩超时");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn release_mock_gate(state: &bossagent_backend::state::AppState, kind: &str) {
    std::fs::write(mock_gate(state, kind, "release"), "release").expect("release mock gate");
}

async fn queued_operation_must_wait<T>(state: &bossagent_backend::state::AppState, kind: &str, task: &tokio::task::JoinHandle<T>, operation: &str) {
    // 让第二个任务充分运行到公共 lifecycle 锁；无论断言结果如何都先释放进程门闩。
    tokio::time::sleep(Duration::from_millis(100)).await;
    let finished_early = task.is_finished();
    release_mock_gate(state, kind);
    assert!(!finished_early, "{operation} 在前一个生命周期操作被门闩阻塞时提前完成");
}

/// (action, target, params_hash, detail_json)
async fn audit_rows(state: &bossagent_backend::state::AppState, action: &str) -> Vec<(String, Option<String>, Option<String>, String)> {
    let action = action.to_owned();
    state
        .db
        .with_conn(move |c| {
            let mut stmt = c.prepare("SELECT action, target, params_hash, detail_json FROM audit_log WHERE action = ?1 ORDER BY id")?;
            let rows = stmt.query_map([action], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?))
            })?;
            rows.collect()
        })
        .await
        .expect("audit rows")
}

/// 等待总线上的 `agent_settled`，同时记录是否见过流式状态与 message_update。
#[tokio::test]
async fn ready_streams_settles_and_passes_events_through() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    let p = project(&state, "方向A").await;

    // 无当前方向时启动 → Idle
    let empty = mock_state(tempfile::tempdir().unwrap().path(), "ready").await;
    empty.pi.start_current(&empty).await.unwrap();
    assert_eq!(empty.pi.snapshot().status, PiStatus::Idle);

    state.pi.start_current(&state).await.expect("start");
    let snap = wait_status(&state, PiStatus::Ready).await;
    assert_eq!(snap.project_id, Some(p.id));
    assert_eq!(model_ref(&snap).as_deref(), Some("mock/mock-sonnet"));
    assert!(snap.session.as_ref().and_then(|s| s.file.as_ref()).is_some(), "启动时无会话文件 → new_session");

    // 子进程环境：白名单 + Pi 专属变量；绝无运行时令牌（验证项 #8）
    let st = state.pi.raw_state().await.unwrap();
    let keys: Vec<&str> = st["env_keys"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert!(!keys.contains(&"BOSSAGENT_RUNTIME_TOKEN"), "{keys:?}");
    assert_eq!(st["runtime_token_present"], false);
    for k in ["PI_CODING_AGENT_DIR", "BOSSAGENT_AGENT_TOKEN", "BOSSAGENT_PROJECT_ID", "BOSSAGENT_PORT"] {
        assert!(keys.contains(&k), "缺少 {k}：{keys:?}");
    }
    assert!(keys.iter().any(|k| k.eq_ignore_ascii_case("PATH")), "PATH 必须继承（node 需要）：{keys:?}");
    assert_eq!(st["project_id"], json!(p.id.to_string()));
    assert_eq!(key_path(std::path::Path::new(st["cwd"].as_str().unwrap())), key_path(&state.workspace_for(&p)));
    let scope = state.agent_tokens.resolve(st["agent_token"].as_str().unwrap()).expect("方向 token 已登记");
    assert_eq!(scope.project_id, Some(p.id));

    // §6.1 命令行
    let argv: Vec<&str> = st["argv"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert!(argv.windows(2).any(|w| w[0] == "--tools" && w[1] == "mcp__bossagent__*"), "{argv:?}");
    assert!(argv.contains(&"--approve"));
    assert!(argv.windows(2).any(|w| w[0] == "-e" && w[1].ends_with("bossagent.ts")));
    assert!(argv.windows(2).any(|w| w[0] == "--session-dir" && (w[1].ends_with("agent\\sessions") || w[1].ends_with("agent/sessions"))), "{argv:?}");

    // 启动前已渲染 .pi/mcp.json：引用环境变量而非明文 token
    let ws = state.workspace_for(&p);
    let mcp_json = std::fs::read_to_string(ws.join(".pi").join("mcp.json")).expect("mcp.json rendered");
    assert!(mcp_json.contains("${BOSSAGENT_AGENT_TOKEN}"));
    assert!(!mcp_json.contains("test-token"), "运行时令牌不得写入 mcp.json");
    assert!(mcp_json.contains(&state.actual_port.to_string()));

    // prompt → started；Streaming → agent_settled → Ready；agent.event 透传（验证项 #1）
    let (streaming_seen, update_seen, settled) = {
        let handle = tokio::spawn({
            let (state, pi) = (state.clone(), state.pi.clone());
            async move { pi.prompt(&state, "你好，帮我看看这个岗位").await }
        });
        let collected = collect_until_settled(&state).await;
        assert_eq!(handle.await.unwrap().unwrap(), "started");
        collected
    };
    assert!(streaming_seen, "应观察到 streaming 状态");
    assert!(update_seen, "message_update 应透传");
    assert_eq!(settled["aborted"], false);
    let snap = wait_status(&state, PiStatus::Ready).await;
    assert!(!snap.is_streaming);
    assert_eq!(snap.session.as_ref().unwrap().name.as_deref(), Some("你好，帮我看看这个岗位"), "首条用户消息自动命名");

    // 审计：prompt 只记哈希与长度，不含明文
    let rows = audit_rows(&state, "pi.prompt").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].2.as_deref(), Some(bossagent_backend::util::sha256_hex("你好，帮我看看这个岗位".as_bytes()).as_str()));
    assert!(!rows[0].3.contains("帮我看看"), "审计不得包含消息明文：{}", rows[0].3);

    state.pi.stop(&state).await.unwrap();
    assert_eq!(state.pi.snapshot().status, PiStatus::Idle);
}

#[tokio::test]
async fn no_model_blocks_prompt_until_configured() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "nomodel").await;
    let p = project_without_model(&state, "方向B").await;
    state.pi.start_current(&state).await.unwrap();
    let snap = wait_status(&state, PiStatus::NoModel).await;
    assert!(snap.model.is_none(), "不自动替用户选模型（ADR-021）");
    assert!(snap.session.is_some(), "进程存活且有会话");

    // 门控：prompt → VALIDATION + 指引；选模型但清单为空 → VALIDATION（验证项 #10）
    let err = state.pi.prompt(&state, "hi").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Validation);
    assert_eq!(err.details["no_model"], true);
    let err = state.pi.set_model(&state, "mock", "mock-sonnet").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Validation);
    assert!(state.pi.get_available_models().await.unwrap().is_empty());

    // 设置页写入 models.json（Key 只落该文件）→ 重启后有可用模型，但仍须显式选择才 Ready
    configure_models(&state);
    let raw = models::read_raw(&state.paths).unwrap();
    assert_eq!(raw["providers"]["anthropic"]["apiKey"], "sk-test-1234");
    set_scenario(&state, "ready");
    state.pi.restart(&state).await.unwrap();
    let snap = wait_status(&state, PiStatus::NoModel).await;
    assert_eq!(snap.project_id, Some(p.id));
    assert!(!state.pi.get_available_models().await.unwrap().is_empty());
    state.pi.set_model(&state, "mock", "mock-sonnet").await.unwrap();
    wait_status(&state, PiStatus::Ready).await;
    assert_eq!(state.pi.prompt(&state, "配置好了").await.unwrap(), "started");
    wait_status(&state, PiStatus::Ready).await;

    // Key 不进 DB / 审计
    let settings = state.db.with_conn(SettingsRepo::all).await.unwrap();
    assert!(!format!("{settings:?}").contains("sk-test-1234"));
    let audit = audit_text(&state).await;
    assert!(!audit.contains("sk-test-1234"), "API Key 不得进入审计");
}

async fn audit_text(state: &bossagent_backend::state::AppState) -> String {
    state
        .db
        .with_conn(|c| {
            let mut stmt = c.prepare("SELECT action, target, params_hash, detail_json FROM audit_log")?;
            let rows = stmt.query_map([], |r| Ok(format!("{}|{:?}|{:?}|{}", r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .await
        .unwrap()
        .join("\n")
}

#[tokio::test]
async fn set_model_persists_per_project_and_is_restored_on_restart() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    let p = project(&state, "方向C").await;
    state.pi.start_current(&state).await.unwrap();
    wait_status(&state, PiStatus::Ready).await;

    let m = state.pi.set_model(&state, "mock", "mock-opus").await.unwrap();
    assert_eq!(m["id"], "mock-opus");
    let key = project_model_key(p.id);
    let saved = state.db.with_conn(move |c| SettingsRepo::get(c, &key)).await.unwrap();
    assert_eq!(saved.as_deref(), Some("mock/mock-opus"));
    assert_eq!(model_ref(&state.pi.snapshot()).as_deref(), Some("mock/mock-opus"));

    // 不存在的模型 → VALIDATION，不覆盖已保存的模型
    let err = state.pi.set_model(&state, "mock", "nope").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Validation);
    assert_eq!(model_ref(&state.pi.snapshot()).as_deref(), Some("mock/mock-opus"));

    // 重启 → `--model mock/mock-opus`
    state.pi.restart(&state).await.unwrap();
    let snap = wait_status(&state, PiStatus::Ready).await;
    assert_eq!(model_ref(&snap).as_deref(), Some("mock/mock-opus"));
    let st = state.pi.raw_state().await.unwrap();
    let argv: Vec<&str> = st["argv"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert!(argv.windows(2).any(|w| w[0] == "--model" && w[1] == "mock/mock-opus"), "{argv:?}");
    let rows = audit_rows(&state, "pi.model.set").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1.as_deref(), Some("mock/mock-opus"));
}

#[tokio::test]
async fn abort_stops_streaming_with_aborted_flag() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    project(&state, "方向D").await;
    state.pi.start_current(&state).await.unwrap();
    wait_status(&state, PiStatus::Ready).await;

    // 流式中再次 prompt → WRITE_IN_PROGRESS（409）
    let collector = tokio::spawn({
        let state = state.clone();
        async move { collect_until_settled(&state).await }
    });
    assert_eq!(state.pi.prompt(&state, "slow one").await.unwrap(), "started");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !state.pi.snapshot().is_streaming {
        assert!(Instant::now() < deadline, "未进入 streaming");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let err = state.pi.prompt(&state, "again").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::WriteInProgress);
    assert_eq!(err.code.http_status(), axum::http::StatusCode::CONFLICT);

    state.pi.abort(&state).await.unwrap();
    let (streaming_seen, _, settled) = collector.await.unwrap();
    assert!(streaming_seen);
    assert_eq!(settled["aborted"], true);
    let snap = wait_status(&state, PiStatus::Ready).await;
    assert!(!snap.is_streaming);
    // 用户消息在中止前已 message_end → 仍作为标题
    assert_eq!(snap.session.as_ref().unwrap().name.as_deref(), Some("slow one"));
}

#[tokio::test]
async fn crash_marks_crashed_with_stderr_tail_and_recovery() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    let p = project(&state, "方向E").await;
    state.pi.start_current(&state).await.unwrap();
    wait_status(&state, PiStatus::Ready).await;
    let token = state.pi.raw_state().await.unwrap()["agent_token"].as_str().unwrap().to_owned();

    // 运行中崩溃
    state.pi.prompt(&state, "boom").await.unwrap();
    let snap = wait_status_for(&state, PiStatus::Crashed, Duration::from_secs(10)).await;
    assert!(snap.error.as_deref().unwrap().contains("退出码 7"), "{:?}", snap.error);
    assert!(snap.stderr_tail.iter().any(|l| l.contains("crash on demand")), "{:?}", snap.stderr_tail);
    assert!(!snap.is_streaming);
    // 之后所有命令 → PI_UNAVAILABLE；旧 token 已撤销
    assert_eq!(state.pi.prompt(&state, "hi").await.unwrap_err().code, ErrorCode::PiUnavailable);
    assert!(matches!(state.pi.get_available_models().await, Err(e) if e.code == ErrorCode::PiUnavailable));
    assert!(state.agent_tokens.resolve(&token).is_none(), "崩溃后方向 token 失效");
    let rows = audit_rows(&state, "pi.crashed").await;
    assert!(!rows.is_empty());
    // restart → Spawning → Ready
    state.pi.restart(&state).await.unwrap();
    let snap = wait_status(&state, PiStatus::Ready).await;
    assert_eq!(snap.project_id, Some(p.id));
    assert!(snap.error.is_none());

    // 启动即退出（剧本 exit）→ Crashed，带 stderr 尾部
    let dir2 = tempfile::tempdir().unwrap();
    let state2 = mock_state(dir2.path(), "exit").await;
    project(&state2, "方向F").await;
    let _ = state2.pi.start_current(&state2).await;
    let snap = wait_status_for(&state2, PiStatus::Crashed, Duration::from_secs(10)).await;
    assert!(snap.error.as_deref().unwrap().contains("退出码 3"), "{:?}", snap.error);
    assert!(snap.stderr_tail.iter().any(|l| l.contains("scenario=exit")), "{:?}", snap.stderr_tail);

    // 不受支持的版本 → 不启动进程
    let dir3 = tempfile::tempdir().unwrap();
    let state3 = mock_state(dir3.path(), "ready").await;
    project(&state3, "方向G").await;
    let pkg = dir3.path().join("old-pi");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(pkg.join("package.json"), r#"{"version":"1.5.9","bin":{"pi":"x.js"}}"#).unwrap();
    let (pkg, ts) = (pkg.to_string_lossy().to_string(), bossagent_backend::util::now_iso());
    state3.db.with_conn(move |c| SettingsRepo::set(c, bossagent_backend::storage::repos::settings::KEY_PI_PACKAGE_DIR, &pkg, &ts)).await.unwrap();
    let err = state3.pi.start_current(&state3).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PiUnavailable);
    assert!(err.message.contains("1.6"), "{}", err.message);
    assert_eq!(state3.pi.snapshot().status, PiStatus::Crashed);
}

#[tokio::test]
async fn switch_project_restarts_in_new_workspace_and_revokes_old_token() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    let p1 = project(&state, "方向H").await;
    let p2 = project(&state, "方向I").await;
    state.pi.start_current(&state).await.unwrap();
    wait_status(&state, PiStatus::Ready).await;
    let old_token = state.pi.raw_state().await.unwrap()["agent_token"].as_str().unwrap().to_owned();

    // 切换：Switching → Ready；cwd / 会话目录均为新方向
    state.set_current_project(p2.id).await.unwrap();
    let t0 = Instant::now();
    state.pi.switch_to(&state, &p2).await.unwrap();
    let snap = wait_status(&state, PiStatus::Ready).await;
    assert_eq!(snap.project_id, Some(p2.id));
    assert!(t0.elapsed() < Duration::from_secs(25));
    let st = state.pi.raw_state().await.unwrap();
    assert_eq!(key_path(std::path::Path::new(st["cwd"].as_str().unwrap())), key_path(&state.workspace_for(&p2)));
    assert!(key_path(std::path::Path::new(st["sessionFile"].as_str().unwrap())).starts_with(&key_path(&state.workspace_for(&p2).join("agent").join("sessions"))));
    assert_eq!(st["project_id"], json!(p2.id.to_string()));
    // 旧 token 失效、新 token 属于新方向；旧进程已退出（有序停止）
    assert!(state.agent_tokens.resolve(&old_token).is_none());
    let new_token = st["agent_token"].as_str().unwrap();
    assert_ne!(new_token, old_token);
    assert_eq!(state.agent_tokens.resolve(new_token).unwrap().project_id, Some(p2.id));
    assert!(has_audit(&state, "pi.stopped").await);

    // 切回第一个方向：恢复其会话与模型设置
    state.set_current_project(p1.id).await.unwrap();
    state.pi.switch_to(&state, &p1).await.unwrap();
    let snap = wait_status(&state, PiStatus::Ready).await;
    assert_eq!(snap.project_id, Some(p1.id));
}

async fn has_audit(state: &bossagent_backend::state::AppState, action: &str) -> bool {
    !audit_rows(state, action).await.is_empty()
}

#[tokio::test]
async fn stop_is_graceful_and_idempotent() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    project(&state, "方向J").await;
    state.pi.start_current(&state).await.unwrap();
    wait_status(&state, PiStatus::Ready).await;
    let token = state.pi.raw_state().await.unwrap()["agent_token"].as_str().unwrap().to_owned();

    let t0 = Instant::now();
    state.pi.stop(&state).await.unwrap();
    assert!(t0.elapsed() < Duration::from_secs(6), "关 stdin → 退出应远小于 5 s：{:?}", t0.elapsed());
    let snap = state.pi.snapshot();
    assert_eq!(snap.status, PiStatus::Idle);
    assert!(snap.project_id.is_none() && snap.model.is_none() && snap.session.is_none());
    assert!(matches!(state.pi.raw_state().await, Err(e) if e.code == ErrorCode::PiUnavailable));
    assert!(state.agent_tokens.resolve(&token).is_none());
    // 幂等
    state.pi.stop(&state).await.unwrap();
    assert_eq!(state.pi.snapshot().status, PiStatus::Idle);
    // 再次启动 → Ready
    state.pi.start_current(&state).await.unwrap();
    wait_status(&state, PiStatus::Ready).await;
}

#[tokio::test]
async fn concurrent_start_start_is_single_flight() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready-start-gate").await;
    let p = project(&state, "并发 start/start").await;
    let first = tokio::spawn({
        let state = state.clone();
        async move { state.pi.start_current(&state).await }
    });
    wait_mock_gate(&state, "start").await;
    let second = tokio::spawn({
        let state = state.clone();
        async move { state.pi.start_current(&state).await }
    });
    queued_operation_must_wait(&state, "start", &second, "第二个 start").await;

    let (first, second) = tokio::join!(first, second);
    first.expect("first start join").expect("first start");
    second.expect("second start join").expect("second start");
    let snap = wait_ready_for(&state, p.id).await;
    assert_eq!(model_ref(&snap).as_deref(), Some("mock/mock-sonnet"));
    assert_eq!(audit_rows(&state, "pi.started").await.len(), 1, "start/start 只能拉起一代进程");
    state.pi.stop(&state).await.unwrap();
}

#[tokio::test]
async fn concurrent_start_restart_serializes_and_latest_restart_wins() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready-start-gate").await;
    let p = project(&state, "并发 start/restart").await;
    let first = tokio::spawn({
        let state = state.clone();
        async move { state.pi.start_current(&state).await }
    });
    wait_mock_gate(&state, "start").await;
    let first_pid = state.pi.diagnostics().await["pid"].as_u64().expect("gated first pid");
    let second = tokio::spawn({
        let state = state.clone();
        async move { state.pi.restart(&state).await }
    });
    queued_operation_must_wait(&state, "start", &second, "restart").await;

    let (first, second) = tokio::join!(first, second);
    first.expect("start join").expect("gated start must complete");
    second.expect("restart join").expect("queued restart");
    wait_ready_for(&state, p.id).await;
    assert_eq!(audit_rows(&state, "pi.started").await.len(), 2);
    assert_ne!(state.pi.diagnostics().await["pid"].as_u64(), Some(first_pid), "最终进程来自 restart");
    let token = state.pi.raw_state().await.unwrap()["agent_token"].as_str().unwrap().to_owned();
    assert_eq!(state.agent_tokens.resolve(&token).unwrap().project_id, Some(p.id));
    state.pi.stop(&state).await.unwrap();
}

#[tokio::test]
async fn concurrent_restart_switch_serializes_and_switch_wins_without_token_pollution() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    let p1 = project(&state, "并发 restart").await;
    let p2 = project(&state, "并发 switch").await;
    state.pi.start_current(&state).await.unwrap();
    wait_ready_for(&state, p1.id).await;
    let original_token = state.pi.raw_state().await.unwrap()["agent_token"].as_str().unwrap().to_owned();

    set_scenario(&state, "ready-start-gate");
    let restart = tokio::spawn({
        let state = state.clone();
        async move { state.pi.restart(&state).await }
    });
    wait_mock_gate(&state, "start").await;
    state.set_current_project(p2.id).await.unwrap();
    let switch = tokio::spawn({
        let state = state.clone();
        let p2 = p2.clone();
        async move { state.pi.switch_to(&state, &p2).await }
    });
    queued_operation_must_wait(&state, "start", &switch, "switch").await;

    let (restart, switch) = tokio::join!(restart, switch);
    restart.expect("restart join").expect("gated restart must complete");
    switch.expect("switch join").expect("queued switch");
    let snap = wait_ready_for(&state, p2.id).await;
    assert_eq!(snap.project_id, Some(p2.id));
    assert_eq!(audit_rows(&state, "pi.started").await.len(), 3, "初始 + restart + switch 各一代");
    assert!(state.agent_tokens.resolve(&original_token).is_none(), "旧 generation token 必须失效");
    let current = state.pi.raw_state().await.unwrap();
    let token = current["agent_token"].as_str().unwrap();
    assert_eq!(state.agent_tokens.resolve(token).unwrap().project_id, Some(p2.id));
    assert_eq!(key_path(std::path::Path::new(current["cwd"].as_str().unwrap())), key_path(&state.workspace_for(&p2)));
    state.pi.stop(&state).await.unwrap();
}

#[tokio::test]
async fn concurrent_stop_restart_serializes_and_restart_wins() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready-stop-gate").await;
    let p = project(&state, "并发 stop/restart").await;
    state.pi.start_current(&state).await.unwrap();
    wait_ready_for(&state, p.id).await;
    let old_token = state.pi.raw_state().await.unwrap()["agent_token"].as_str().unwrap().to_owned();

    let stop = tokio::spawn({
        let state = state.clone();
        async move { state.pi.stop(&state).await }
    });
    wait_mock_gate(&state, "stop").await;
    let restart = tokio::spawn({
        let state = state.clone();
        async move { state.pi.restart(&state).await }
    });
    queued_operation_must_wait(&state, "stop", &restart, "restart").await;

    let (stop, restart) = tokio::join!(stop, restart);
    stop.expect("stop join").expect("gated stop must complete");
    restart.expect("restart join").expect("queued restart");
    let snap = wait_ready_for(&state, p.id).await;
    assert_eq!(snap.status, PiStatus::Ready, "后排 restart 的结果不能被先到的 stop 覆盖");
    assert_eq!(audit_rows(&state, "pi.started").await.len(), 2);
    assert!(state.agent_tokens.resolve(&old_token).is_none());
    let token = state.pi.raw_state().await.unwrap()["agent_token"].as_str().unwrap().to_owned();
    assert_ne!(token, old_token);
    assert_eq!(state.agent_tokens.resolve(&token).unwrap().project_id, Some(p.id));
    state.pi.stop(&state).await.unwrap();
}

#[tokio::test]
async fn rest_create_switch_delete_drive_pi() {
    if skip_without_node() {
        return;
    }
    use axum::http::Method;
    use bossagent_backend::test_support::{app, body_json, headers, json_request, oneshot, request};

    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    let h = headers(Some("test-token"), "127.0.0.1:43127");

    // 首个方向 → 自动成为当前 → 后台拉起 Pi（§7.3）。创建后不能竞态补写设置：
    // 即使 mock 自动选了首个模型，未保存用户选择时也必须先进入 NoModel。
    let resp = oneshot(app(state.clone()), json_request(Method::POST, "/api/projects", h.clone(), &json!({ "name": "A" }))).await;
    assert_eq!(resp.status(), 200);
    let created = body_json(resp).await;
    let a = created["data"]["id"].as_i64().unwrap();
    let snap = wait_status(&state, PiStatus::NoModel).await;
    assert_eq!(snap.project_id, Some(a));
    assert!(snap.model.is_none());
    assert!(!state.pi.get_available_models().await.unwrap().is_empty());
    let resp = oneshot(
        app(state.clone()),
        json_request(Method::PUT, "/api/agent/model", h.clone(), &json!({ "provider": "mock", "model_id": "mock-sonnet" })),
    )
    .await;
    assert_eq!(resp.status(), 200, "{}", body_json(resp).await);
    let snap = wait_status(&state, PiStatus::Ready).await;
    assert_eq!(snap.project_id, Some(a));

    // 第二个方向：不是当前方向，不重启 Pi；尚无该方向的进程，可安全预写其模型选择。
    let resp = oneshot(app(state.clone()), json_request(Method::POST, "/api/projects", h.clone(), &json!({ "name": "B" }))).await;
    let b = body_json(resp).await["data"]["id"].as_i64().unwrap();
    set_project_model(&state, b, "mock/mock-sonnet").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(state.pi.snapshot().project_id, Some(a));

    // 同方向重复切换 → 不重启
    let resp = oneshot(app(state.clone()), request(Method::POST, &format!("/api/projects/{a}/switch"), h.clone())).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(state.pi.snapshot().status, PiStatus::Ready);

    // 切换到 B → 后台 Switching → Ready（新 cwd）
    let resp = oneshot(app(state.clone()), request(Method::POST, &format!("/api/projects/{b}/switch"), h.clone())).await;
    assert_eq!(resp.status(), 200);
    let snap = wait_ready_for(&state, b).await;
    assert_eq!(snap.project_id, Some(b));
    let st = state.pi.raw_state().await.unwrap();
    assert_eq!(key_path(std::path::Path::new(st["cwd"].as_str().unwrap())), key_path(&state.paths.project_workspace(b)));

    // 删除当前方向：先停 Pi 再删目录（Windows 下 cwd 被占用无法删除）
    let resp = oneshot(app(state.clone()), request(Method::DELETE, &format!("/api/projects/{b}"), h.clone())).await;
    assert_eq!(resp.status(), 200, "{}", body_json(resp).await);
    assert_eq!(state.pi.snapshot().status, PiStatus::Idle);
    assert!(!state.paths.project_workspace(b).exists(), "目录应已删除");
    assert!(state.require_project(a).await.is_ok(), "非当前方向不受影响");
    assert!(has_audit(&state, "pi.stopped").await);
}
