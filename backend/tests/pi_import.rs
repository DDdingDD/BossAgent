//! 「从我的 Pi 配置导入」（ADR-031）的 REST 集成测试：预览只读且只回打码值；导入只写自管 `models.json`、
//! 不写 `auth.json`、不改源目录，审计不含密钥与路径，确有写入才重启 Pi。
//!
//! 源目录始终是临时目录（`source_dir`），本文件绝不读取真实的 `~/.pi/agent`。

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::http::{Method, StatusCode};
use bossagent_backend::agent::{models, PiStatus};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::settings::SettingsRepo;
use bossagent_backend::test_support::{app, body_json, headers, json_request, oneshot, request};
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
/// 测试专用环境变量名（模板 `$NAME` 用后端进程环境解析）；进程内其它测试不认识它。
const ENV_KEY: &str = "BOSSAGENT_TEST_PI_IMPORT_KEY";
const ENV_VALUE: &str = "gsk-from-process-4242";

async fn call(state: &AppState, method: Method, path: &str, body: Option<&Value>) -> (StatusCode, Value) {
    let h = headers(Some(TOKEN), HOST);
    let resp = match body {
        Some(b) => oneshot(app(state.clone()), json_request(method, path, h, b)).await,
        None => oneshot(app(state.clone()), request(method, path, h)).await,
    };
    let status = resp.status();
    (status, body_json(resp).await)
}

async fn get(state: &AppState, path: &str) -> (StatusCode, Value) {
    call(state, Method::GET, path, None).await
}

async fn audit_text(state: &AppState) -> String {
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

/// `pi.started` 审计条数：每次成功重启 +1。
async fn started_count(state: &AppState) -> i64 {
    state.db.with_conn(|c| c.query_row("SELECT COUNT(*) FROM audit_log WHERE action = 'pi.started'", [], |r| r.get(0))).await.unwrap()
}

async fn wait_started(state: &AppState, before: i64) {
    let deadline = std::time::Instant::now() + Duration::from_secs(25);
    while started_count(state).await <= before {
        assert!(std::time::Instant::now() < deadline, "等待 Pi 重启超时，状态 {:?}", state.pi.snapshot().status);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let snap = state.pi.snapshot();
    assert!(matches!(snap.status, PiStatus::Ready | PiStatus::NoModel), "启动后状态应为 Ready/NoModel：{:?}，error={:?}", snap.status, snap.error);
}

/// 响应与审计里都不得出现的明文。
const SECRETS: [&str; 4] = ["sk-ant-source", "sk-openai-auth", ENV_VALUE, "sk-old-1"];

/// 临时源目录 `<tmp>/user-pi`：字面量 Key、auth.json Key、`$VAR` 模板（已设置 / 未设置）、OAuth、无 Key 的本地服务、非法 id。
fn source_dir(dir: &Path) -> PathBuf {
    let src = dir.join("user-pi");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("models.json"),
        r#"{"$schema":"https://pi.dev/schemas/models.schema.json","providers":{
            "anthropic":{"apiKey":"sk-ant-source-wxyz","models":[{"id":"claude-source","name":"Claude Source","contextWindow":123456}]},
            "openai":{"baseUrl":"https://api.openai.com/v1","models":[{"id":"gpt-source"}]},
            "groq":{"apiKey":"${BOSSAGENT_TEST_PI_IMPORT_KEY}"},
            "xai":{"apiKey":"$BOSSAGENT_TEST_PI_IMPORT_UNSET"},
            "ollama":{"baseUrl":"http://127.0.0.1:11434/v1","api":"openai-completions","models":[{"id":"llama"}]},
            "has space":{"apiKey":"k"}
        }}"#,
    )
    .unwrap();
    std::fs::write(
        src.join("auth.json"),
        r#"{"openai":{"type":"api_key","key":"sk-openai-auth-9999"},"google":{"type":"oauth","access":"a","refresh":"r","expires":1}}"#,
    )
    .unwrap();
    src
}

fn find<'a>(view: &'a Value, id: &str) -> &'a Value {
    view["candidates"].as_array().unwrap().iter().find(|c| c["id"] == json!(id)).unwrap_or_else(|| panic!("{id} missing: {view}"))
}

#[tokio::test]
async fn preview_is_read_only_and_returns_masked_keys_only() {
    if skip_without_node() {
        return;
    }
    // SAFETY: 测试专用变量名，本进程内只有本文件读写它。
    unsafe { std::env::set_var(ENV_KEY, ENV_VALUE) };
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    let _p = project(&state, "方向A").await;
    state.pi.start_current(&state).await.unwrap();
    wait_status(&state, PiStatus::Ready).await;
    let src = source_dir(dir.path());
    let source_models_before = std::fs::read(src.join("models.json")).unwrap();
    let started_before = started_count(&state).await;

    let (status, body) = call(&state, Method::POST, "/api/agent/config-import/preview", Some(&json!({ "source_dir": src }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let view = &body["data"];
    assert_eq!(view["source_kind"], json!("custom"));
    assert_eq!(view["source_dir"], json!(src.display().to_string()));
    let ids: Vec<&str> = view["candidates"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["anthropic", "google", "groq", "has space", "ollama", "openai", "xai"]);

    let anthropic = find(view, "anthropic");
    assert_eq!((anthropic["credential"].as_str(), anthropic["importable"].as_bool(), anthropic["exists_here"].as_bool()), (Some("literal"), Some(true), Some(false)));
    assert_eq!(anthropic["api_key_masked"], json!("••••wxyz"));
    assert_eq!(anthropic["models"][0]["contextWindow"], json!(123456), "模型级字段原样带回");
    let openai = find(view, "openai");
    assert_eq!(openai["credential"], json!("literal"), "auth.json 的 Key 优先");
    assert_eq!(openai["api_key_masked"], json!("••••9999"));
    let groq = find(view, "groq");
    assert_eq!(groq["credential"], json!("env"), "模板用当前进程环境解析");
    assert_eq!(groq["importable"], json!(true));
    assert_eq!(groq["api_key_masked"], json!("••••4242"));
    let xai = find(view, "xai");
    assert_eq!(xai["importable"], json!(false));
    assert_eq!(xai["refusal"], json!("env_not_set"));
    assert_eq!(xai["missing_env"], json!(["BOSSAGENT_TEST_PI_IMPORT_UNSET"]));
    assert!(xai["api_key_masked"].is_null());
    assert_eq!(anthropic["missing_env"], json!([]), "其余候选的 missing_env 恒为数组");
    let google = find(view, "google");
    assert_eq!(google["credential"], json!("oauth"));
    assert_eq!(google["importable"], json!(false));
    assert_eq!(google["refusal"], json!("oauth_login"));
    let ollama = find(view, "ollama");
    assert_eq!(ollama["credential"], json!("none"));
    assert_eq!(ollama["importable"], json!(true), "自定义本地服务无 Key 也可导入");
    assert_eq!(ollama["builtin"], json!(false));
    assert_eq!(ollama["base_url"], json!("http://127.0.0.1:11434/v1"));
    assert_eq!(find(view, "has space")["refusal"], json!("invalid_id"));

    // 只读：源目录不变、自管目录没有新增文件、不审计、不重启；响应里没有明文 Key
    assert_eq!(std::fs::read(src.join("models.json")).unwrap(), source_models_before);
    assert!(!state.paths.agent_pi.join("auth.json").exists());
    assert!(!state.paths.agent_pi.join("models.json").exists(), "预览不写自管 models.json");
    let audit = audit_text(&state).await;
    assert!(!audit.contains("pi.config.import"), "预览不审计：{audit}");
    assert_eq!(started_count(&state).await, started_before);
    let text = body.to_string();
    for secret in SECRETS {
        assert!(!text.contains(secret), "{secret} 不得出现在响应里：{text}");
    }
}

#[tokio::test]
async fn apply_writes_only_managed_models_json_restarts_pi_and_audits_without_keys() {
    if skip_without_node() {
        return;
    }
    // SAFETY: 测试专用变量名，本进程内只有本文件读写它。
    unsafe { std::env::set_var(ENV_KEY, ENV_VALUE) };
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    let _p = project(&state, "方向A").await;
    state.pi.start_current(&state).await.unwrap();
    wait_status(&state, PiStatus::Ready).await;
    let src = source_dir(dir.path());
    let (models_before, auth_before) = (std::fs::read(src.join("models.json")).unwrap(), std::fs::read(src.join("auth.json")).unwrap());

    // 先用表单保存一个 anthropic（已存在 → 不覆盖时计为 skipped）
    let n0 = started_count(&state).await;
    let (status, body) = call(&state, Method::PUT, "/api/agent/providers/anthropic", Some(&json!({ "api_key": "sk-old-1", "models": [{ "id": "claude-old" }] }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    wait_started(&state, n0).await;

    // 导入：anthropic 不覆盖 → skipped；openai / groq / ollama → imported
    let n1 = started_count(&state).await;
    let (status, body) = call(
        &state,
        Method::POST,
        "/api/agent/config-import/apply",
        Some(&json!({ "source_dir": src, "picks": [
            { "id": "anthropic", "overwrite": false },
            { "id": "openai" },
            { "id": "groq", "overwrite": true },
            { "id": "ollama", "overwrite": false }
        ] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"], json!({ "imported": ["openai", "groq", "ollama"], "overwritten": [], "skipped": ["anthropic"] }));
    wait_started(&state, n1).await;

    let raw = models::read_raw(&state.paths).unwrap();
    let providers = &raw["providers"];
    assert_eq!(providers["anthropic"]["apiKey"], "sk-old-1", "不覆盖");
    assert_eq!(providers["anthropic"]["models"][0]["id"], "claude-old");
    assert_eq!(providers["openai"]["apiKey"], "sk-openai-auth-9999", "auth.json 的 Key 写进节点");
    assert_eq!(providers["openai"]["baseUrl"], "https://api.openai.com/v1");
    assert_eq!(providers["openai"]["models"][0]["id"], "gpt-source");
    assert_eq!(providers["groq"]["apiKey"], ENV_VALUE, "$NAME 模板解析成字面量");
    assert_eq!(providers["ollama"]["api"], "openai-completions");
    assert!(providers.get("google").is_none(), "OAuth 不可导入");
    assert!(providers.get("xai").is_none() && providers.get("has space").is_none());
    assert!(!state.paths.agent_pi.join("auth.json").exists(), "从不写自管 auth.json");
    assert_eq!(std::fs::read(src.join("models.json")).unwrap(), models_before, "源 models.json 只读");
    assert_eq!(std::fs::read(src.join("auth.json")).unwrap(), auth_before, "源 auth.json 只读");

    // 审计：provider id、来源类型、计数；不含密钥与源目录路径
    let audit = audit_text(&state).await;
    let line = audit.lines().find(|l| l.starts_with("pi.config.import|")).unwrap_or_else(|| panic!("缺少 pi.config.import 审计：{audit}"));
    assert!(line.contains(r#""source_kind":"custom""#) && line.contains(r#""imported":3"#) && line.contains(r#""skipped":1"#) && line.contains(r#""overwritten":0"#), "{line}");
    assert!(line.contains("openai") && line.contains("groq") && line.contains("ollama") && line.contains("anthropic"), "{line}");
    for secret in SECRETS {
        assert!(!audit.contains(secret), "{secret} 不得进入审计：{audit}");
    }
    assert!(!audit.contains(&src.display().to_string()), "源目录路径不进审计：{audit}");
    let settings = state.db.with_conn(SettingsRepo::all).await.unwrap();
    let settings_text = format!("{settings:?}");
    for secret in SECRETS {
        assert!(!settings_text.contains(secret), "Key 不得进入设置表");
    }

    // 设置页 provider 列表能看到导入结果（打码）
    let (status, body) = get(&state, "/api/agent/providers").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let list = body["data"]["providers"].as_array().unwrap();
    let openai = list.iter().find(|p| p["id"] == json!("openai")).unwrap();
    assert_eq!(openai["api_key_set"], json!(true));
    assert_eq!(openai["api_key_masked"], json!("••••9999"));
    assert_eq!(list.iter().find(|p| p["id"] == json!("ollama")).unwrap()["api_key_set"], json!(false));
    assert!(!body.to_string().contains("sk-"), "响应不含 Key：{body}");

    // 覆盖已有 provider：节点原样替换（含模型级字段）
    let n2 = started_count(&state).await;
    let (status, body) = call(&state, Method::POST, "/api/agent/config-import/apply", Some(&json!({ "source_dir": src, "picks": [{ "id": "anthropic", "overwrite": true }] }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"], json!({ "imported": [], "overwritten": ["anthropic"], "skipped": [] }));
    wait_started(&state, n2).await;
    let raw = models::read_raw(&state.paths).unwrap();
    assert_eq!(raw["providers"]["anthropic"]["apiKey"], "sk-ant-source-wxyz");
    assert_eq!(raw["providers"]["anthropic"]["models"][0]["contextWindow"], json!(123456));
    assert_eq!(raw["providers"]["openai"]["apiKey"], "sk-openai-auth-9999", "其它 provider 不受影响");

    // 全部 skipped：不写文件、不重启
    let before = std::fs::read(state.paths.agent_pi.join("models.json")).unwrap();
    let (status, body) = call(&state, Method::POST, "/api/agent/config-import/apply", Some(&json!({ "source_dir": src, "picks": [{ "id": "openai", "overwrite": false }] }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"], json!({ "imported": [], "overwritten": [], "skipped": ["openai"] }));
    assert_eq!(std::fs::read(state.paths.agent_pi.join("models.json")).unwrap(), before);
    assert_eq!(started_count(&state).await, n2 + 1, "没有写入就不重启");
}

#[tokio::test]
async fn invalid_sources_and_picks_are_rejected_without_writing() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    let _p = project(&state, "方向A").await;
    state.pi.start_current(&state).await.unwrap();
    wait_status(&state, PiStatus::Ready).await;
    let src = source_dir(dir.path());
    let empty = dir.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let started_before = started_count(&state).await;

    // 无效源目录 → 400
    for (source, needle) in [
        (dir.path().join("missing"), "不存在"),
        (state.paths.agent_pi.clone(), "自管"),
        (empty, "不是 Pi 的配置目录"),
    ] {
        let (status, body) = call(&state, Method::POST, "/api/agent/config-import/preview", Some(&json!({ "source_dir": source }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["code"], json!("VALIDATION"));
        assert!(body["message"].as_str().unwrap().contains(needle), "{body}");
    }

    // 非法 picks → 400；全部校验通过才写，所以合法项也不会落盘
    for (body, needle) in [
        (json!({ "source_dir": src, "picks": [] }), "选择"),
        (json!({ "source_dir": src, "picks": [{ "id": "nope" }] }), "nope"),
        (json!({ "source_dir": src, "picks": [{ "id": "google" }] }), "oauth_login"),
        (json!({ "source_dir": src, "picks": [{ "id": "has space" }] }), "invalid_id"),
        (json!({ "source_dir": src, "picks": [{ "id": "xai" }] }), "env_not_set"),
        (json!({ "source_dir": src, "picks": [{ "id": "openai" }, { "id": "openai" }] }), "重复"),
        (json!({ "source_dir": src, "picks": [{ "id": "openai" }, { "id": "google" }] }), "google"),
    ] {
        let (status, out) = call(&state, Method::POST, "/api/agent/config-import/apply", Some(&body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {out}");
        assert_eq!(out["code"], json!("VALIDATION"));
        assert!(out["message"].as_str().unwrap().contains(needle), "{body}: {out}");
    }
    // 非法 JSON 体 → 400
    let (status, _) = call(&state, Method::POST, "/api/agent/config-import/preview", Some(&json!("text"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    assert!(!state.paths.agent_pi.join("models.json").exists(), "失败路径不写文件");
    assert!(!state.paths.agent_pi.join("auth.json").exists());
    assert!(!audit_text(&state).await.contains("pi.config.import"), "失败不审计");
    assert_eq!(started_count(&state).await, started_before, "失败不重启");
}
