//! Agent / 会话 / 停止 REST 与 health（ARCH §9.2、§9.3、§12.2；验证项 #10）：用 mock Pi 走真实进程。
//!
//! 覆盖：状态快照 + `since` 补偿、NoModel 门控（400 + 指引）、模型清单 / 选择、provider 配置（脱敏、写 models.json、
//! 重启生效）、消息 / 斜杠命令、abort / restart、prompt 固定岗位的方向校验（F-04-08）、
//! 会话列表 / 新建 / 重命名 / 删除 / 切换。应用关闭端点见 `tests/shutdown.rs`。

mod common;

use std::time::Duration;

use axum::http::{Method, StatusCode};
use bossagent_backend::agent::{models, PiStatus};
use bossagent_backend::jobs::normalize::normalize;
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::jobs::JobRepo;
use bossagent_backend::tasks::sidecar::{Brand, Hr, JobItem, LiveStatus};
use bossagent_backend::test_support::{app, body_json, headers, json_request, oneshot, request};
use bossagent_backend::util::now_iso;
use common::*;
use serde_json::{json, Value};

fn skip_without_node() -> bool {
    if has_node() {
        return false;
    }
    eprintln!("node not found on PATH; skipping");
    true
}

const TOKEN: &str = "test-token";
const HOST: &str = "127.0.0.1:43127";

async fn get(state: &bossagent_backend::state::AppState, path: &str) -> (StatusCode, Value) {
    let resp = oneshot(app(state.clone()), request(Method::GET, path, headers(Some(TOKEN), HOST))).await;
    let status = resp.status();
    (status, body_json(resp).await)
}

async fn call(state: &bossagent_backend::state::AppState, method: Method, path: &str, body: Option<&Value>) -> (StatusCode, Value) {
    let h = headers(Some(TOKEN), HOST);
    let resp = match body {
        Some(b) => oneshot(app(state.clone()), json_request(method, path, h, b)).await,
        None => oneshot(app(state.clone()), request(method, path, h)).await,
    };
    let status = resp.status();
    (status, body_json(resp).await)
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

/// `pi.started` 审计条数：每次成功重启 +1（用于等待"这一轮"重启完成，而不是误读重启前的 Ready）。
async fn started_count(state: &bossagent_backend::state::AppState) -> i64 {
    state
        .db
        .with_conn(|c| c.query_row("SELECT COUNT(*) FROM audit_log WHERE action = 'pi.started'", [], |r| r.get(0)))
        .await
        .unwrap()
}

async fn wait_started(state: &bossagent_backend::state::AppState, before: i64) {
    let deadline = std::time::Instant::now() + Duration::from_secs(25);
    while started_count(state).await <= before {
        assert!(std::time::Instant::now() < deadline, "等待 Pi 重启超时，状态 {:?}", state.pi.snapshot().status);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // 审计在状态发布之后写入；NoModel 也是本轮启动成功的终态。
    let snap = state.pi.snapshot();
    assert!(matches!(snap.status, PiStatus::Ready | PiStatus::NoModel), "启动后状态应为 Ready/NoModel：{:?}，error={:?}", snap.status, snap.error);
}

/// 入库一条最简合法岗位（真实 normalize），返回行 id。
async fn seed_job(state: &AppState, project_id: i64, boss_id: &str, title: &str) -> i64 {
    let item = JobItem {
        boss_job_id: boss_id.into(),
        encrypt_job_id: format!("e-{boss_id}"),
        title: title.into(),
        company: "某公司".into(),
        city: "上海".into(),
        district: "浦东新区".into(),
        salary: "15-25K".into(),
        exp: "3-5年".into(),
        edu: "本科".into(),
        desc: "岗".repeat(120),
        url: format!("https://www.zhipin.com/job_detail/e-{boss_id}.html"),
        security_id: format!("s-{boss_id}"),
        skills: vec!["Rust".into()],
        welfare: vec![],
        brand: Brand { industry: "互联网".into(), scale: "100-499人".into(), stage: "不需要融资".into() },
        hr: Hr { name: "王女士".into(), title: "HR".into() },
        live_status: LiveStatus::Open,
        raw: json!({}),
    };
    let job = normalize(&item, &Default::default(), None).unwrap();
    state.db.with_conn(move |c| JobRepo::upsert_batch(c, project_id, &[job], &now_iso())).await.unwrap();
    let boss_id = boss_id.to_owned();
    state.db.with_conn(move |c| JobRepo::get_by_boss_id(c, project_id, &boss_id)).await.unwrap().unwrap().id
}

async fn message_count(state: &AppState) -> usize {
    let (_, body) = get(state, "/api/agent/messages").await;
    body["data"]["messages"].as_array().map(|m| m.len()).unwrap_or(0)
}

#[tokio::test]
async fn state_snapshot_replays_events_after_since() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    let p = project(&state, "方向A").await;
    state.pi.start_current(&state).await.unwrap();
    wait_status(&state, PiStatus::Ready).await;

    let (status, body) = get(&state, "/api/agent/state").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    assert_eq!(data["status"], json!("ready"));
    assert_eq!(data["project_id"], json!(p.id));
    assert_eq!(data["model"]["id"], json!("mock-sonnet"));
    assert!(data["session"]["id"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(data["is_streaming"], json!(false));
    let seq = data["last_seq"].as_u64().unwrap();
    assert!(seq > 0);
    assert_eq!(data["events_complete"], json!(true));

    // 总线事件：本方向 2 条、他方向 1 条、全局 1 条 → since 之后只重放本方向 + 全局
    let other = project(&state, "方向B").await;
    state.bus.publish("agent.event", Some(p.id), json!({ "type": "a" }));
    state.bus.publish("agent.event", Some(other.id), json!({ "type": "b" }));
    state.bus.publish("agent.event", None, json!({ "type": "g" }));
    state.bus.publish("agent.event", Some(p.id), json!({ "type": "c" }));
    let (_, body) = get(&state, &format!("/api/agent/state?since={seq}")).await;
    let kinds: Vec<&str> = body["data"]["events"].as_array().unwrap().iter().map(|e| e["payload"]["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, vec!["a", "g", "c"], "按方向过滤且保持顺序：{}", body["data"]["events"]);
    assert!(body["data"]["events"].as_array().unwrap().iter().all(|e| e["seq"].as_u64().unwrap() > seq));
    // 显式 project_id 过滤
    let (_, body) = get(&state, &format!("/api/agent/state?since={seq}&project_id={}", other.id)).await;
    assert_eq!(body["data"]["events"].as_array().unwrap().len(), 2, "他方向 + 全局");
    // 非法 since / project_id → 400
    let (status, body) = get(&state, "/api/agent/state?since=abc").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], json!("VALIDATION"));
    let (status, _) = get(&state, "/api/agent/state?project_id=0").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // health 的 pi 组件反映真实状态
    let (status, body) = get(&state, "/api/health").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["pi"]["status"], json!("ready"));
    assert_eq!(body["data"]["pi"]["version"], json!("1.6.0"));
    assert!(body["data"]["pi"]["pid"].as_u64().is_some_and(|pid| pid > 0), "{}", body["data"]["pi"]);
    assert_eq!(body["data"]["pi"]["model"], json!("mock/mock-sonnet"));
    assert_eq!(body["data"]["pi"]["protocol_errors"], json!(0));

    state.pi.stop(&state).await.unwrap();
    let (_, body) = get(&state, "/api/agent/health").await;
    assert_eq!(body["code"], json!("NOT_FOUND"), "未定义的接口不回落");
}

#[tokio::test]
async fn no_model_gate_models_and_provider_configuration() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "nomodel").await;
    let p = project_without_model(&state, "方向C").await;
    state.pi.start_current(&state).await.unwrap();
    wait_status(&state, PiStatus::NoModel).await;

    // 门控：prompt → 400 VALIDATION + no_model 指引；选模型 → 400（清单为空）
    let (status, body) = call(&state, Method::POST, "/api/agent/prompt", Some(&json!({ "message": "hi" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], json!("VALIDATION"));
    assert_eq!(body["details"]["no_model"], json!(true));
    assert!(body["message"].as_str().unwrap().contains("设置页"), "{}", body["message"]);
    let (status, _) = call(&state, Method::POST, "/api/agent/prompt", Some(&json!({ "message": "   " }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = call(&state, Method::PUT, "/api/agent/model", Some(&json!({ "provider": "mock", "model_id": "mock-sonnet" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["details"]["no_models"], json!(true));
    // 清单为空但 Pi 存活 → 200 + 空数组（设置页据此提示配置 provider）
    let (status, body) = get(&state, "/api/agent/models").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["models"], json!([]));
    assert!(body["data"]["current"].is_null());

    // provider 列表：空 + 内置 id；PUT 写 models.json（Key 只落该文件）→ 响应脱敏
    let (status, body) = get(&state, "/api/agent/providers").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["providers"], json!([]));
    assert!(body["data"]["builtin"].as_array().unwrap().iter().any(|v| v == "anthropic"));
    assert_eq!(body["data"]["pi_status"], json!("no_model"));

    // 先切剧本为 ready：保存 provider 后有可用模型，但用户尚未选择时仍为 NoModel。
    set_scenario(&state, "ready");
    let n0 = started_count(&state).await;
    let (status, body) =
        call(&state, Method::PUT, "/api/agent/providers/anthropic", Some(&json!({ "api_key": "sk-test-1234", "models": [{ "id": "claude-x", "name": "Claude X" }] }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let anthropic = &body["data"];
    assert_eq!(anthropic["id"], json!("anthropic"));
    assert_eq!(anthropic["builtin"], json!(true));
    assert_eq!(anthropic["api_key_set"], json!(true));
    assert_eq!(anthropic["api_key_masked"], json!("••••1234"));
    assert_eq!(anthropic["models"][0]["name"], json!("Claude X"));
    assert!(!body.to_string().contains("sk-test-1234"), "响应不得包含 Key：{body}");
    let raw = models::read_raw(&state.paths).unwrap();
    assert_eq!(raw["providers"]["anthropic"]["apiKey"], "sk-test-1234");
    assert_eq!(raw["providers"]["anthropic"]["models"][0]["id"], "claude-x");
    wait_started(&state, n0).await;
    let snap = state.pi.snapshot();
    assert_eq!(snap.project_id, Some(p.id), "重启后仍是当前方向");
    assert_eq!(snap.status, PiStatus::NoModel);
    assert!(snap.model.is_none(), "Pi 自动返回的首个模型不代表用户选择");
    let (status, body) = get(&state, "/api/agent/models").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["models"].as_array().unwrap().len(), 2);
    assert!(body["data"]["current"].is_null());

    // 通过真实模型选择 API 显式选择后才进入 Ready；后续重启恢复该选择。
    let (status, body) = call(&state, Method::PUT, "/api/agent/model", Some(&json!({ "provider": "mock", "model_id": "mock-sonnet" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    wait_status(&state, PiStatus::Ready).await;

    // 只改 Key 不带 models → 沿用已保存的模型列表
    let n1 = started_count(&state).await;
    let (status, body) = call(&state, Method::PUT, "/api/agent/providers/anthropic", Some(&json!({ "api_key": "sk-new-9999" }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["models"].as_array().unwrap().len(), 1, "未提交 models 时保留原列表");
    assert_eq!(body["data"]["api_key_masked"], json!("••••9999"));
    wait_started(&state, n1).await;
    // 自定义 provider 缺 baseUrl → 400；非法 id → 400
    let (status, _) = call(&state, Method::PUT, "/api/agent/providers/my-proxy", Some(&json!({ "api_key": "k", "api": "openai-completions" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&state, Method::PUT, "/api/agent/providers/has%20space", Some(&json!({ "api_key": "k" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let n2 = started_count(&state).await;
    let (status, body) = call(&state, Method::PUT, "/api/agent/providers/my-proxy", Some(&json!({ "api_key": "$MY_KEY", "api": "openai-completions", "base_url": "https://proxy.example.com/v1", "models": [{ "id": "m1" }] }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["api_key_masked"], json!("$MY_KEY"), "env 引用不是密钥");
    wait_started(&state, n2).await;

    // 重启完成后：清单 / 选择模型 / prompt / messages / commands / abort / restart
    let (status, body) = get(&state, "/api/agent/models").await;
    assert_eq!(status, StatusCode::OK);
    let list = body["data"]["models"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["provider"], json!("mock"));
    assert!(list[0].get("apiKey").is_none() && !body.to_string().contains("sk-"), "清单不含 Key：{body}");
    assert_eq!(body["data"]["current"], json!("mock/mock-sonnet"));
    let (status, body) = call(&state, Method::PUT, "/api/agent/model", Some(&json!({ "provider": "mock", "model_id": "mock-opus" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["id"], json!("mock-opus"));
    let (_, body) = get(&state, "/api/agent/state").await;
    assert_eq!(body["data"]["model"]["id"], json!("mock-opus"));
    let (status, _) = call(&state, Method::PUT, "/api/agent/model", Some(&json!({ "provider": "mock", "model_id": "nope" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // prompt 后以 agent_settled 为准（刚接受时状态仍是 Ready，不能用它判断本轮已结束）
    let collector = tokio::spawn({
        let state = state.clone();
        async move { collect_until_settled(&state).await }
    });
    let (status, body) = call(&state, Method::POST, "/api/agent/prompt", Some(&json!({ "message": "hello" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["disposition"], json!("started"));
    collector.await.expect("collector");
    let (_, body) = get(&state, "/api/agent/messages").await;
    assert_eq!(body["data"]["messages"].as_array().unwrap().len(), 2);
    let (_, body) = get(&state, "/api/agent/commands").await;
    assert_eq!(body["data"]["commands"][0]["name"], json!("bossagent:health"));
    let (status, _) = call(&state, Method::POST, "/api/agent/abort", None).await;
    assert_eq!(status, StatusCode::OK);
    let n3 = started_count(&state).await;
    let (status, body) = call(&state, Method::POST, "/api/agent/restart", None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    wait_started(&state, n3).await;
    let (_, body) = get(&state, "/api/agent/diagnostics").await;
    assert!(body["data"]["raw_state"]["isStreaming"].is_boolean(), "{body}");
    assert!(body["data"]["stderr_tail"].is_array());

    // Key 不进 DB / 审计
    let settings = state.db.with_conn(bossagent_backend::storage::repos::settings::SettingsRepo::all).await.unwrap();
    assert!(!format!("{settings:?}").contains("sk-"));
    let audit = audit_text(&state).await;
    assert!(!audit.contains("sk-test-1234") && !audit.contains("sk-new-9999"), "API Key 不得进入审计：{audit}");
    assert!(audit.contains("pi.provider.upsert|Some(\"anthropic\")|"), "upsert 审计以 provider id 为 target：{audit}");

    // 删除 provider → 不存在 → 404
    let (status, _) = call(&state, Method::DELETE, "/api/agent/providers/nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let n4 = started_count(&state).await;
    let (status, _) = call(&state, Method::DELETE, "/api/agent/providers/my-proxy", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(models::read_raw(&state.paths).unwrap()["providers"].get("my-proxy").is_none());
    wait_started(&state, n4).await;
}

#[tokio::test]
async fn pinned_job_must_belong_to_agent_project() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    let a = project(&state, "方向A").await;
    let b = project(&state, "方向B").await;
    state.pi.start_current(&state).await.unwrap();
    wait_status(&state, PiStatus::Ready).await;
    let (job_a, job_b) = (seed_job(&state, a.id, "j-1", "Rust 开发").await, seed_job(&state, b.id, "j-2", "前端开发").await);
    assert_eq!(state.pi.snapshot().project_id, Some(a.id));

    // 他方向的岗位 / 不存在的岗位 → 同样 404（不区分），且不下发；非整数 → 400
    for pinned in [job_b, 99999, 0] {
        let (status, body) = call(&state, Method::POST, "/api/agent/prompt", Some(&json!({ "message": "hello", "pinned_job_id": pinned }))).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "pinned_job_id={pinned}: {body}");
        assert_eq!(body["code"], json!("NOT_FOUND"));
    }
    for body in [json!({ "message": "hello", "pinned_job_id": "abc" }), json!({ "message": "hello", "pinned_job_id": 1.5 })] {
        let (status, out) = call(&state, Method::POST, "/api/agent/prompt", Some(&body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {out}");
    }
    assert_eq!(message_count(&state).await, 0, "被拒的 prompt 不下发");

    // 本方向的岗位 → 正常下发并完成一轮
    let collector = tokio::spawn({
        let state = state.clone();
        async move { collect_until_settled(&state).await }
    });
    let (status, body) = call(&state, Method::POST, "/api/agent/prompt", Some(&json!({ "message": "hello", "pinned_job_id": job_a }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["disposition"], json!("started"));
    collector.await.expect("collector");
    assert_eq!(message_count(&state).await, 2);
}

#[tokio::test]
async fn sessions_rest_list_create_rename_delete_switch() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    project(&state, "方向D").await;
    state.pi.start_current(&state).await.unwrap();
    wait_status(&state, PiStatus::Ready).await;

    let (status, body) = get(&state, "/api/sessions").await;
    assert_eq!(status, StatusCode::OK);
    let items = body["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["is_current"], json!(true));
    assert!(items[0]["title"].is_null());
    let first_id = items[0]["id"].as_i64().unwrap();
    let first_file = state.pi.snapshot().session.unwrap().file.unwrap();

    // 新建 → 2 条，新的为当前
    let (status, body) = call(&state, Method::POST, "/api/sessions", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["item"]["is_current"], json!(true));
    let (_, body) = get(&state, "/api/sessions").await;
    let items = body["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items.iter().filter(|i| i["is_current"] == json!(true)).count(), 1);
    assert_eq!(items[0]["is_current"], json!(true), "最近活动的排最前");
    let second_id = items[0]["id"].as_i64().unwrap();
    assert_ne!(second_id, first_id);

    // 重命名当前会话 → 索引 + Pi 会话文件同步
    let (status, body) = call(&state, Method::PATCH, &format!("/api/sessions/{second_id}"), Some(&json!({ "title": "  第二轮 " }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["title"], json!("第二轮"));
    assert_eq!(state.pi.snapshot().session.unwrap().name.as_deref(), Some("第二轮"));
    // 重命名非当前会话：只改索引
    let (status, body) = call(&state, Method::PATCH, &format!("/api/sessions/{first_id}"), Some(&json!({ "title": "第一轮" }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["title"], json!("第一轮"));
    assert_eq!(body["data"]["is_current"], json!(false), "重命名非当前会话不得把它标成当前");
    assert_eq!(state.pi.snapshot().session.unwrap().name.as_deref(), Some("第二轮"), "当前会话名不受影响");
    // 空名 / 过长 / 不存在 → 400 / 400 / 404
    let (status, _) = call(&state, Method::PATCH, &format!("/api/sessions/{first_id}"), Some(&json!({ "title": "  " }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&state, Method::PATCH, &format!("/api/sessions/{first_id}"), Some(&json!({ "title": "x".repeat(81) }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&state, Method::PATCH, "/api/sessions/9999", Some(&json!({ "title": "x" }))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 删除当前会话 → 409；删除非当前 → 文件与索引均移除
    let (status, body) = call(&state, Method::DELETE, &format!("/api/sessions/{second_id}"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("ACTION_DISABLED"));
    assert!(std::path::Path::new(&first_file).exists());
    let (status, _) = call(&state, Method::DELETE, &format!("/api/sessions/{first_id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!std::path::Path::new(&first_file).exists(), "会话文件应已删除");
    let (_, body) = get(&state, "/api/sessions").await;
    assert_eq!(body["data"]["items"].as_array().unwrap().len(), 1);
    let (status, _) = call(&state, Method::DELETE, &format!("/api/sessions/{first_id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 切换：新建一个再切回当前（当前 → 自己）成功；不存在 → 404
    let (status, body) = call(&state, Method::POST, &format!("/api/sessions/{second_id}/switch"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["session"]["name"], json!("第二轮"));
    let (status, _) = call(&state, Method::POST, "/api/sessions/9999/switch", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // 未登录令牌 → 401（Agent 拿不到 REST）
    let resp = oneshot(app(state.clone()), request(Method::GET, "/api/sessions", headers(None, HOST))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}
