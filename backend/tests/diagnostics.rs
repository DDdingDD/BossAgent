//! 诊断包 REST（M6，PRD F-09-05；ARCH §12.2）：`GET /api/diagnostics` 的响应头、白名单、逐行打码与审计；
//! `GET /api/workspace/paths` 的字段。组包规则的单元测试在 `diagnostics` / `zip_store`。

mod common;

use std::io::{Cursor, Read};
use std::path::Path;

use axum::body::to_bytes;
use axum::http::{Method, StatusCode, header};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::settings::{KEY_BOSS_ACCOUNT_ID, SettingsRepo};
use bossagent_backend::test_support::{app, headers, oneshot, request};
use common::mcp::{TOKEN, create_project_via_rest, rest};
use serde_json::{Value, json};

const PORT: u16 = 43130;
const HOST: &str = "127.0.0.1:43130";

/// GET 并返回原始字节（诊断包不是 JSON）。
async fn get_bytes(st: &AppState, path: &str) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let resp = oneshot(app(st.clone()), request(Method::GET, path, headers(Some(TOKEN), HOST))).await;
    let status = resp.status();
    let map = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap().to_vec();
    (status, map, bytes)
}

/// 回读 ZIP：按包内顺序返回 (名称, 内容文本)。
fn read_entries(bytes: &[u8]) -> Vec<(String, String)> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    (0..archive.len())
        .map(|index| {
            let mut file = archive.by_index(index).unwrap();
            assert_eq!(file.compression(), zip::CompressionMethod::Stored);
            let mut content = String::new();
            file.read_to_string(&mut content).unwrap();
            (file.name().to_owned(), content)
        })
        .collect()
}

fn entry<'a>(entries: &'a [(String, String)], name: &str) -> &'a str {
    &entries.iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("{name} missing: {:?}", entries.iter().map(|(n, _)| n).collect::<Vec<_>>())).1
}

async fn export(st: &AppState) -> Vec<u8> {
    let (status, headers_map, bytes) = get_bytes(st, "/api/diagnostics").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers_map.get(header::CONTENT_TYPE).unwrap(), "application/zip");
    let disposition = headers_map.get(header::CONTENT_DISPOSITION).unwrap().to_str().unwrap();
    assert!(disposition.starts_with("attachment; filename=\"bossagent-diagnostics-"), "{disposition}");
    assert!(disposition.ends_with(".zip\""), "{disposition}");
    assert_eq!(headers_map.get(header::CACHE_CONTROL).unwrap(), "no-store");
    // 文件名时间戳：YYYYMMDD-HHMMSS
    let stamp = disposition.trim_start_matches("attachment; filename=\"bossagent-diagnostics-").trim_end_matches(".zip\"");
    assert_eq!(stamp.len(), 15, "{disposition}");
    assert!(stamp.as_bytes().iter().all(|b| b.is_ascii_digit() || *b == b'-'), "{disposition}");
    bytes
}

#[tokio::test]
async fn export_whitelists_scrubs_and_audits() {
    let dir = tempfile::tempdir().unwrap();
    let st = make_state(dir.path());
    let home = dir.path();
    create_project_via_rest(&st, "后端").await;
    let write = |rel: &str, content: &str| {
        let path = home.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    };
    write(
        "logs/app.2026-12-07.log",
        concat!(
            "{\"apiKey\":\"sk-123\"}\n",
            "Bearer abc\n",
            "Authorization: Basic dXNlckBleGFtcGxlOnB3\n",
            "{\"type\":\"cookies\",\"items\":[{\"name\":\"wt2\",\"value\":\"SYNTHETIC-COOKIE-SECRET\"}]}\n",
            "{\n\"password\":\n\"SYNTHETIC-SPLIT-SECRET\"\n}\n",
            "plain line\n",
        ),
    );
    write("logs/agent-audit.log", "{\"action\":\"pi.prompt\",\"detail\":{\"token\":\"t0k\"}}\n");
    write("logs/chromedriver.log", "chromedriver started\n");
    write("projects/p_1/logs/tasks/1.log", "task token=secret-1\n");
    write("logs/other.log", "NOT-IN-BUNDLE-1\n");
    write("projects/p_1/logs/other.log", "NOT-IN-BUNDLE-2\n");
    // 白名单之外
    write("agent/pi/models.json", "SECRET-MODELS");
    write("agent/pi/auth.json", "SECRET-AUTH");
    write("projects/p_1/resume/sample.pdf", "RESUME-CONTENT");
    write("projects/p_1/tailored/1.md", "TAILORED-CONTENT");
    // 服务端维护的两把键直接入库（PUT 拒绝它们）
    let ts = bossagent_backend::util::now_iso();
    st.db
        .with_conn_blocking(|c| {
            SettingsRepo::set(c, "mcp.external_token_hash", "SECRET-HASH", &ts)?;
            SettingsRepo::set(c, KEY_BOSS_ACCOUNT_ID, "SECRET-ACCOUNT", &ts)
        })
        .unwrap();

    let bytes = export(&st).await;
    let list = read_entries(&bytes);
    let names: Vec<&str> = list.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, [
        "manifest.json",
        "health.json",
        "env.json",
        "settings.json",
        "projects.json",
        "audit-tail.jsonl",
        "logs/app.2026-12-07.log",
        "logs/agent-audit.log",
        "logs/chromedriver.log",
        "projects/p_1/logs/tasks/1.log",
    ]);

    // 逐行打码；白名单外与敏感值一个都不出现
    let everything = list.iter().map(|(_, c)| c.as_str()).collect::<Vec<_>>().join("\n");
    for secret in [
        "sk-123", "Bearer abc", "dXNlckBleGFtcGxl", "secret-1", "t0k", "SECRET-", "SYNTHETIC-COOKIE-SECRET", "SYNTHETIC-SPLIT-SECRET", "RESUME-CONTENT", "TAILORED-CONTENT", "NOT-IN-BUNDLE",
        "mcp.external_token_hash", "boss.account_id",
    ] {
        assert!(!everything.contains(secret), "bundle must not contain {secret:?}");
    }
    let app_log = entry(&list, "logs/app.2026-12-07.log");
    assert!(app_log.contains("{\"apiKey\":\"***\"}\nBearer ***\nAuthorization: ***\n"), "{app_log}");
    assert!(app_log.contains(r#""value":"***""#), "{app_log}");
    assert!(app_log.contains("\"***\"\n"), "{app_log}");
    assert!(app_log.ends_with("plain line\n"), "{app_log}");
    assert!(entry(&list, "logs/agent-audit.log").contains("\"token\":\"***\""));
    assert!(entry(&list, "projects/p_1/logs/tasks/1.log").contains("token=***"));
    assert_eq!(entry(&list, "logs/chromedriver.log"), "chromedriver started\n");

    // 快照可解析：设置剔除令牌哈希与账号绑定、保留默认值；健康 / 环境带真实字段；审计尾部不含本次导出
    let settings: Value = serde_json::from_str(entry(&list, "settings.json")).unwrap();
    assert_eq!(settings["ui.theme"], json!("system"));
    assert!(settings.get("mcp.external_token_hash").is_none());
    assert!(settings.get("boss.account_id").is_none());
    let health: Value = serde_json::from_str(entry(&list, "health.json")).unwrap();
    assert_eq!(health["db"], json!("ok"));
    assert_eq!(health["env"]["pi"], json!("1.6.0-test"));
    let env: Value = serde_json::from_str(entry(&list, "env.json")).unwrap();
    assert_eq!(env["all_ok"], json!(true));
    let projects: Value = serde_json::from_str(entry(&list, "projects.json")).unwrap();
    assert_eq!(projects[0]["name"], json!("后端"));
    assert_eq!(projects[0]["workspace_dir"], json!("projects/p_1"));
    let audit_tail = entry(&list, "audit-tail.jsonl");
    assert!(audit_tail.contains("\"action\":\"project.create\""));
    assert!(!audit_tail.contains("diagnostics.export"));
    let manifest: Value = serde_json::from_str(entry(&list, "manifest.json")).unwrap();
    assert_eq!(manifest["version"], json!(env!("CARGO_PKG_VERSION")));
    let listed: Vec<&str> = manifest["files"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap()).collect();
    assert_eq!(listed, &names[1..]);
    assert_eq!(manifest["omitted_task_logs"], json!(0));

    // 审计：detail 只有文件名与字节数；不含路径与敏感值
    let (_, body) = rest(&st, Method::GET, "/api/audit?action=diagnostics.", None).await;
    let items = body["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["action"], json!("diagnostics.export"));
    assert_eq!(items[0]["result"], json!("ok"));
    assert_eq!(items[0]["detail"]["bytes"], json!(bytes.len()));
    let files: Vec<&str> = items[0]["detail"]["files"].as_array().unwrap().iter().map(|f| f.as_str().unwrap()).collect();
    assert_eq!(files, &names[1..]);
    let detail_text = items[0]["detail"].to_string();
    assert!(!detail_text.contains(home.to_string_lossy().as_ref()));
    assert!(!detail_text.contains("SECRET-"));

    // 再导出一次：新的审计尾部带上一次的导出记录，包字节随之变化，但仍然不含敏感值
    let again = export(&st).await;
    let list = read_entries(&again);
    assert!(entry(&list, "audit-tail.jsonl").contains("\"action\":\"diagnostics.export\""));
    assert!(!String::from_utf8_lossy(&again).contains("SECRET-"));
}

#[tokio::test]
async fn export_without_projects_or_logs_still_produces_a_bundle() {
    let dir = tempfile::tempdir().unwrap();
    let st = make_state(dir.path());
    let bytes = export(&st).await;
    let list = read_entries(&bytes);
    let names: Vec<&str> = list.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["manifest.json", "health.json", "env.json", "settings.json", "projects.json", "audit-tail.jsonl"]);
    assert_eq!(entry(&list, "projects.json"), "[]");
    assert_eq!(entry(&list, "audit-tail.jsonl"), "");
}

#[tokio::test]
async fn workspace_paths_report_every_data_directory() {
    let dir = tempfile::tempdir().unwrap();
    let st = make_state(dir.path());
    let (status, body) = rest(&st, Method::GET, "/api/workspace/paths", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    let home = dir.path();
    assert_eq!(data["home"], json!(home.to_string_lossy()));
    assert_eq!(data["db"], json!(home.join("bossagent.db").to_string_lossy()));
    assert_eq!(data["projects"], json!(home.join("projects").to_string_lossy()));
    assert_eq!(data["logs"], json!(home.join("logs").to_string_lossy()));
    assert_eq!(data["agent_pi"], json!(home.join("agent").join("pi").to_string_lossy()));
    assert_eq!(data["resource_dir"], json!(home.join("resources").to_string_lossy()));
    assert_eq!(data.as_object().unwrap().len(), 6);
    // 只读、不审计
    let (_, body) = rest(&st, Method::GET, "/api/audit", None).await;
    assert!(body["data"]["items"].as_array().unwrap().iter().all(|a| a["action"] != json!("workspace.paths")));
}

fn make_state(dir: &Path) -> AppState {
    bossagent_backend::test_support::make_state(dir, Some(TOKEN), Some(5173), PORT)
}
