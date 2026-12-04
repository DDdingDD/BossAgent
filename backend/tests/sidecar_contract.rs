//! sidecar JSONL 契约（ARCH §9.6、附录 B、§14.1 "sidecar JSONL" 与 "子进程 env" 两项）。
//!
//! `crawler/golden/*.jsonl` 同时由 `python crawler/worker.py --self-test` 回放：两侧以同一组样本约束协议形状。
//! 进程级用例需要本机 Python（缺失时跳过）。

mod common;

use std::path::Path;
use std::time::Duration;

use axum::http::Method;
use axum::http::StatusCode;
use bossagent_backend::agent::pi_proc::ENV_WHITELIST;
use bossagent_backend::api::rest::health;
use bossagent_backend::env_detect::detect;
use bossagent_backend::error::{AppError, ErrorCode};
use bossagent_backend::tasks::sidecar::{
    DoneOutcome, JobItem, LoginState, RunningInfo, SidecarClient, SidecarCommand, SidecarEvent, WorkerTarget,
};
use bossagent_backend::test_support::{app, body_json, headers, oneshot, request};
use bossagent_backend::util::now_iso;
use common::mock_state;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

fn golden(name: &str) -> Vec<Value> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("crawler").join("golden").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("golden line is json"))
        .collect()
}

#[test]
fn golden_events_all_parse() {
    let mut last = 0;
    let mut kinds = std::collections::BTreeSet::new();
    for line in golden("sidecar_events.jsonl") {
        let event: SidecarEvent = serde_json::from_value(line.clone()).unwrap_or_else(|e| panic!("{line}: {e}"));
        let seq = match &event {
            SidecarEvent::Log { seq, .. }
            | SidecarEvent::Progress { seq, .. }
            | SidecarEvent::JobsBatch { seq, .. }
            | SidecarEvent::LoginState { seq, .. }
            | SidecarEvent::Cookies { seq, .. }
            | SidecarEvent::Done { seq, .. }
            | SidecarEvent::Error { seq, .. }
            | SidecarEvent::OcrResult { seq, .. } => *seq,
        };
        assert!(seq > last, "seq 递增");
        last = seq;
        kinds.insert(line["type"].as_str().unwrap().to_owned());
        match &event {
            SidecarEvent::JobsBatch { items, .. } => {
                let item = JobItem::parse(&items[0]).expect("附录 B 示例岗位应通过校验");
                assert_eq!(item.brand.scale, "10000人以上");
                assert_eq!(item.live_status, bossagent_backend::tasks::sidecar::LiveStatus::Open);
            }
            SidecarEvent::Done { id, stats, data, .. } if id == "c1" => {
                assert_eq!(data["pong"], json!(true));
                assert_eq!(stats.collected, 0, "无 stats 时为零值");
            }
            SidecarEvent::Done { id, stats, .. } if id == "c3" => assert_eq!((stats.collected, stats.added, stats.stopped), (56, 41, false)),
            SidecarEvent::LoginState { state, pid, cookie_expires_at, .. } => match state {
                LoginState::Pending => assert_eq!(*pid, Some(4242), "pending 带 Chrome pid，供 Rust 登记实例"),
                LoginState::Ok => assert_eq!(cookie_expires_at.as_deref(), Some("2026-12-09T00:00:00+08:00")),
                _ => {}
            },
            SidecarEvent::Error { code, .. } => assert_eq!(*code, bossagent_backend::tasks::sidecar::SidecarErrorCode::CookieExpired),
            _ => {}
        }
    }
    assert_eq!(kinds.len(), 8, "全部消息类型：{kinds:?}");
}

#[test]
fn golden_commands_round_trip() {
    let lines = golden("sidecar_commands.jsonl");
    assert_eq!(lines.len(), 7);
    for line in &lines {
        let cmd: SidecarCommand = serde_json::from_value(line.clone()).unwrap_or_else(|e| panic!("{line}: {e}"));
        let text = serde_json::to_string(&cmd).unwrap();
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(&back, line, "序列化形状须与附录 B 一致");
        // 与 Python 侧相同：按 `type` 分发，id 原样回显
        assert_eq!(cmd.id().map(str::to_owned), line["id"].as_str().map(str::to_owned));
        if line["id"] == json!("c7") {
            let SidecarCommand::Login { cookies, headless, .. } = &cmd else { panic!("c7 必须是 login") };
            assert!(*headless);
            assert_eq!(cookies.len(), 1);
            assert_eq!((cookies[0].path.as_deref(), cookies[0].secure, cookies[0].http_only), (Some("/"), Some(true), Some(true)));
            assert!(!format!("{cmd:?}").contains("fake-wt2"), "Debug 不得泄漏 Cookie 值");
        }
    }
    // 无 id 的 stop（采集期间随时下发）
    let stop = SidecarCommand::Stop { id: None };
    assert_eq!(serde_json::to_value(&stop).unwrap(), json!({ "type": "stop" }));
    assert!(matches!(serde_json::from_value::<SidecarCommand>(json!({"type":"stop"})), Ok(SidecarCommand::Stop { id: None })));
    // 未知的 dpi 缺省 200；ping 的 env_keys 缺省不输出
    assert_eq!(serde_json::to_value(SidecarCommand::ping(false)).unwrap()["env_keys"], Value::Null);
}

/// `python crawler/worker.py --self-test`：线程模型（stop 不等工作线程、busy 拒绝、跨线程 seq）与 login 长轮询剧本，
/// 只用 `FakeBackend`、不碰浏览器。本机没有 Python 时跳过。
#[test]
fn worker_self_test_passes() {
    let Some(python) = bossagent_backend::env_detect::detect(None).python.path else {
        eprintln!("python not found on PATH; skipping");
        return;
    };
    let worker = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("crawler").join("worker.py");
    let output = bossagent_backend::process::hidden(&python)
        .arg(&worker)
        .arg("--self-test")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .unwrap_or_else(|e| panic!("{python} {}: {e}", worker.display()));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "self-test 退出码 {:?}\nstdout: {stdout}\nstderr: {stderr}", output.status.code());
    assert!(stdout.contains("self-test ok"), "stdout: {stdout}\nstderr: {stderr}");
}

#[test]
fn job_item_rejects_missing_id_and_oversize() {
    let sample = golden("sidecar_events.jsonl")[2]["items"][0].clone();
    let mut no_id = sample.clone();
    no_id.as_object_mut().unwrap().remove("boss_job_id");
    let err = JobItem::parse(&no_id).expect_err("缺 boss_job_id 必须被拒");
    assert!(err.contains("boss_job_id"), "{err}");
    let mut blank_id = sample.clone();
    blank_id["boss_job_id"] = json!("  ");
    assert!(JobItem::parse(&blank_id).is_err());
    let mut no_hr = sample.clone();
    no_hr.as_object_mut().unwrap().remove("hr");
    assert!(JobItem::parse(&no_hr).err().unwrap().contains("hr"));
    let mut big_desc = sample.clone();
    big_desc["desc"] = json!("x".repeat(bossagent_backend::tasks::sidecar::DESC_MAX_BYTES + 1));
    assert!(JobItem::parse(&big_desc).is_err(), "desc 超长被拒");
    let mut big_raw = sample;
    big_raw["raw"] = json!("y".repeat(bossagent_backend::tasks::sidecar::RAW_MAX_BYTES + 1));
    assert!(JobItem::parse(&big_raw).is_err(), "raw 超长被拒");
}

fn pair(capacity: usize) -> (SidecarClient, tokio::io::WriteHalf<tokio::io::SimplexStream>, tokio::io::ReadHalf<tokio::io::SimplexStream>) {
    let (client_read, sidecar_write) = tokio::io::simplex(capacity);
    let (sidecar_read, client_write) = tokio::io::simplex(capacity);
    let running = Some(RunningInfo { pid: Some(4242), started_at: now_iso() });
    (SidecarClient::start(client_read, client_write, running), sidecar_write, sidecar_read)
}

/// 假 sidecar：读到命令后按 id 回 `done`（`stop` 不回）。
async fn fake_sidecar(read: tokio::io::ReadHalf<tokio::io::SimplexStream>, mut write: tokio::io::WriteHalf<tokio::io::SimplexStream>) {
    let mut read = tokio::io::BufReader::new(read);
    let mut line = String::new();
    let mut seq = 0;
    loop {
        line.clear();
        match read.read_line(&mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
        if v["type"] == "stop" {
            continue;
        }
        seq += 1;
        let reply = json!({ "seq": seq, "type": "done", "id": v["id"], "data": { "pong": true, "echo": v["type"] } });
        if write.write_all(format!("{reply}\n").as_bytes()).await.is_err() || write.flush().await.is_err() {
            break;
        }
    }
}

#[tokio::test]
async fn in_memory_framing_counts_bad_lines_and_resolves_by_id() {
    let (client, mut sidecar_write, sidecar_read) = pair(4096);
    assert!(client.running());
    // 先于命令到达的输出：空行忽略、CRLF 剥离、U+2028 保留、非 JSON 行与缺字段事件计入 protocol_errors
    let prelude = "\r\n{\"seq\":1,\"type\":\"log\",\"level\":\"info\",\"message\":\"a\u{2028}b\"}\r\nnot json\n{\"seq\":2,\"type\":\"progress\"}\n";
    sidecar_write.write_all(prelude.as_bytes()).await.unwrap();
    tokio::spawn(fake_sidecar(sidecar_read, sidecar_write));
    let mut events = client.subscribe();

    let outcome: DoneOutcome = client.request(SidecarCommand::ping(false), Duration::from_secs(5)).await.expect("done");
    assert_eq!(outcome.data["pong"], json!(true));
    assert_eq!(outcome.data["echo"], json!("ping"));
    assert_eq!(client.protocol_errors(), 2, "非 JSON 行与缺字段事件各计一次");

    let log = events.try_recv().expect("log event");
    assert!(matches!(log, SidecarEvent::Log { ref message, .. } if message == "a\u{2028}b"));
    let _ = events.try_recv();

    // 只发不等：stop 无 id 不影响后续请求
    client.send(SidecarCommand::Stop { id: None }).await.unwrap();
    let outcome = client.request(SidecarCommand::ping(false), Duration::from_secs(5)).await.unwrap();
    assert_eq!(outcome.data["echo"], json!("ping"));

    // 等待中的请求在管道 EOF 时被唤醒，而不是等满超时
    let (pending_client, mut pending_write, _pending_read) = pair(64);
    let awaitee = tokio::spawn({
        let c = pending_client.clone();
        async move { c.request(SidecarCommand::ping(false), Duration::from_secs(60)).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let started = std::time::Instant::now();
    pending_write.shutdown().await.unwrap();
    let err = awaitee.await.unwrap().expect_err("pending request fails on EOF");
    assert_eq!(err.code, ErrorCode::SidecarUnavailable);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!pending_client.running() && pending_client.is_closed());
    let diag = pending_client.diagnostics();
    assert!(diag["exit"].as_str().is_some_and(|s| s.contains("stdout")), "{diag}");
    // 之后的命令立即失败
    let err = pending_client.request(SidecarCommand::ping(false), Duration::from_secs(60)).await.expect_err("closed");
    assert_eq!(err.code, ErrorCode::SidecarUnavailable);
}

#[tokio::test]
async fn detached_client_fails_fast_and_health_reports_not_running() {
    let client = SidecarClient::detached();
    assert!(!client.running());
    let err = client.ping(false).await.expect_err("no sidecar");
    assert_eq!(err.code, ErrorCode::SidecarUnavailable);
    assert!(client.send(SidecarCommand::Stop { id: None }).await.is_err());
    assert_eq!(client.shutdown().await.unwrap(), ());

    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    let resp = oneshot(app(state.clone()), request(Method::GET, "/api/health", headers(Some("test-token"), "127.0.0.1:43127"))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body["data"]["sidecar"]["running"], json!(false));
    assert!(body["data"]["sidecar"]["pid"].is_null());
    let direct = health::get_health(axum::extract::State(state.clone())).await.unwrap();
    assert_eq!(direct.0["data"]["sidecar"]["running"], json!(false));
}

async fn python_available() -> Option<bossagent_backend::env_detect::ToolReport> {
    let report = tokio::task::spawn_blocking(|| detect(None)).await.unwrap().python;
    (report.found && report.hint.is_none() && report.path.is_some()).then_some(report)
}

#[tokio::test]
async fn spawn_real_worker_ping_env_whitelist_and_stop() {
    let Some(python) = python_available().await else {
        eprintln!("python not found on PATH; skipping");
        return;
    };
    let resource_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("resources");
    let target = WorkerTarget::locate(&resource_dir).expect("repo crawler/worker.py");
    assert!(matches!(target, WorkerTarget::Script(_)));
    let client = SidecarClient::spawn(&target, &python, &resource_dir).await.expect("spawn sidecar");
    assert!(client.running());
    assert!(client.diagnostics()["pid"].as_u64().is_some_and(|p| p > 0));

    // ping：Python 版本与环境检测一致；env 只含白名单 + PYTHON*，绝无 BossAgent 变量
    let mut events = client.subscribe();
    let ping = client.ping(true).await.expect("ping");
    assert!(ping.pong);
    assert_eq!(ping.python, python.version.as_deref().unwrap(), "sidecar 报告的 Python 与环境检测一致");
    assert!(!ping.worker_version.is_empty());
    let upper: Vec<String> = ping.env_keys.iter().map(|k| k.to_uppercase()).collect();
    assert!(upper.iter().any(|k| k == "PATH"), "继承 PATH：{upper:?}");
    assert!(upper.contains(&"PYTHONUTF8".to_owned()));
    assert!(upper.iter().all(|k| !k.starts_with("BOSSAGENT")), "不得含 BossAgent 变量：{upper:?}");
    let allowed = ENV_WHITELIST.iter().map(|w| w.to_uppercase()).chain(["PYTHONUTF8", "PYTHONIOENCODING", "PYTHONUNBUFFERED"].map(str::to_owned));
    let extra: Vec<_> = upper.iter().filter(|k| !allowed.clone().any(|w| w == **k)).cloned().collect();
    assert!(extra.is_empty(), "白名单外的变量：{extra:?}");
    let _ = events.try_recv();

    // login：profile 目录建在普通文件之下 → 确定性 CHROME_LAUNCH_FAILED，且在触碰 Chrome 之前失败
    // （真实模式可能已在主线程预导入 DrissionPage，但这里绝不能启动 Chrome）；错误信封保留原码与任务终态码
    let blocker = tempfile::tempdir().unwrap();
    let blocker_file = blocker.path().join("blocker.txt");
    std::fs::write(&blocker_file, b"").unwrap();
    let bad_profile = blocker_file.join(".chrome_profile");
    let err = client.request(SidecarCommand::Login { id: "c2".into(), chrome_profile: bad_profile, port: 9333, cookies: vec![], headless: false }, Duration::from_secs(5)).await.expect_err("profile under a file");
    assert_eq!(err.code, ErrorCode::Internal);
    assert_eq!(err.details["code"], json!("CHROME_LAUNCH_FAILED"));
    assert_eq!(err.details["task_code"], json!("CHROME_LAUNCH_FAILED"));
    assert!(err.details["detail"]["path"].is_string(), "{}", err.details);
    assert!(err.message.as_str().contains("profile"), "{}", err.message);

    // stop：回 done{stopped:true}，进程继续存活
    client.send(SidecarCommand::Stop { id: Some("c4".into()) }).await.unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let stopped = loop {
        let env = tokio::time::timeout_at(deadline.into(), events.recv()).await.unwrap_or_else(|_| panic!("stop done")).expect("events open");
        if let SidecarEvent::Done { id, data, .. } = &env
            && id == "c4"
        {
            break data["stopped"].clone();
        }
    };
    assert_eq!(stopped, json!(true));
    assert!(client.running(), "stop 不是退出");

    // 有序停止：stdin EOF → 自行退出，无需 kill；之后命令立即 SIDECAR_UNAVAILABLE
    let started = std::time::Instant::now();
    client.shutdown().await.unwrap();
    assert!(started.elapsed() < bossagent_backend::tasks::sidecar::STOP_GRACE, "应靠 EOF 自行退出而非等满宽限");
    assert!(!client.running());
    let err = client.ping(false).await.expect_err("stopped");
    assert_eq!(err.code, ErrorCode::SidecarUnavailable);
    let diag = client.diagnostics();
    assert!(diag["exit"].is_string(), "{diag}");
    assert!(diag["stderr_tail"].as_array().is_some_and(|t| t.iter().any(|l| l.as_str().is_some_and(|s| s.contains("ready")))), "{diag}");
}

#[tokio::test]
async fn health_reports_running_sidecar_once_spawned() {
    let Some(python) = python_available().await else {
        eprintln!("python not found on PATH; skipping");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    assert!(!state.sidecar.read().await.running());
    let paths = bossagent_backend::config::Paths::new(dir.path(), Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("resources"));
    *state.sidecar.write().await = SidecarClient::start_for(&paths, &python).await.expect("start_for");
    assert!(state.sidecar.read().await.running());
    let direct = health::get_health(axum::extract::State(state.clone())).await.unwrap();
    assert_eq!(direct.0["data"]["sidecar"]["running"], json!(true));
    let ping = state.sidecar.read().await.ping(false).await.unwrap();
    assert!(ping.pong);
    state.sidecar.read().await.shutdown().await.unwrap();
    let direct = health::get_health(axum::extract::State(state.clone())).await.unwrap();
    assert_eq!(direct.0["data"]["sidecar"]["running"], json!(false));

    // 缺 Python 报告 → SIDECAR_UNAVAILABLE，不 panic
    let missing = bossagent_backend::env_detect::ToolReport { found: false, version: None, path: None, hint: None };
    let result = SidecarClient::start_for(&paths, &missing).await;
    assert!(matches!(result, Err(AppError { code: ErrorCode::SidecarUnavailable, .. })));
}
