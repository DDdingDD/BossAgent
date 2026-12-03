//! 采集配置 REST（PRD F-02-02 / ARCH §6.4、§9.2）：PATCH 合并语义、字段级 400、未知键透传、`null` 重置、
//! `AGENTS.md`「采集方向」段同步渲染（Pi 运行中 → `deferred`，下次启动前补渲染）。

mod common;

use axum::http::{Method, StatusCode};
use bossagent_backend::agent::PiStatus;
use bossagent_backend::state::AppState;
use bossagent_backend::test_support::*;
use common::*;
use serde_json::{json, Value};

const TOKEN: &str = "t0k";

fn state() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let st = make_state(dir.path(), Some(TOKEN), Some(5173), 43128);
    (dir, st)
}

/// 令牌与 Host 头取自该 state 本身（mock Pi 装配的令牌 / 端口与默认不同）。
fn h(st: &AppState) -> axum::http::HeaderMap {
    headers(st.cfg.runtime_token.as_deref(), &format!("127.0.0.1:{}", st.actual_port))
}

/// 首个方向经 REST 创建后会后台拉起 Pi；测试用假包必然启动失败 → 等到 `Crashed` 再操作工作区文件，
/// 否则 `Spawning` 期间的配置写入会被推迟（§6.4）。
async fn wait_pi_crashed(st: &AppState) {
    wait_status_for(st, PiStatus::Crashed, std::time::Duration::from_secs(10)).await;
}

async fn put_config(st: &AppState, id: i64, patch: &Value) -> (StatusCode, Value) {
    let resp = oneshot(app(st.clone()), json_request(Method::PUT, &format!("/api/projects/{id}/config"), h(st), patch)).await;
    let status = resp.status();
    (status, body_json(resp).await)
}

async fn get_config(st: &AppState, id: i64) -> Value {
    let resp = oneshot(app(st.clone()), request(Method::GET, &format!("/api/projects/{id}"), h(st))).await;
    body_json(resp).await["data"]["config"].clone()
}

/// 创建方向（可带 `config`），断言成功并返回 `data`。
async fn create_ok(st: &AppState, body: &Value) -> Value {
    let resp = oneshot(app(st.clone()), json_request(Method::POST, "/api/projects", h(st), body)).await;
    let status = resp.status();
    let body = body_json(resp).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"].clone()
}

fn agents_md(dir: &tempfile::TempDir, id: i64) -> String {
    std::fs::read_to_string(dir.path().join("projects").join(format!("p_{id}")).join("AGENTS.md")).unwrap()
}

/// 发送 PUT 的快捷方式（`$st` 传 `AppState` 本体），失败时打印响应体。
macro_rules! put_ok {
    ($st:expr, $id:expr, $patch:expr) => {{
        let (status, body) = put_config(&$st, $id, &$patch).await;
        assert_eq!(status, StatusCode::OK, "{}", body);
        body["data"].clone()
    }};
}

#[tokio::test]
async fn put_merges_patches_normalizes_and_renders_agents_md() {
    let (dir, st) = state();
    let id = create_ok(&st, &json!({ "name": "后端" })).await["id"].as_i64().unwrap();
    wait_pi_crashed(&st).await;
    // 空配置：AGENTS.md 提示先配置
    assert!(agents_md(&dir, id).contains("尚未配置采集关键词与城市"));

    // 部分 PATCH：关键词规范化 + 去重、城市接受 `{name: code}`、未出现的键取默认值
    let data = put_ok!(st, id, json!({
        "keywords": ["  Rust　开发 ", "Rust 开发", "（后端）"],
        "cities": { "上海": 101020100 },
        "filters": { "salary": "406", "degree": "203" },
        "limits": { "max_jobs": 50 },
        "min_salary": 15
    }));
    let cfg = &data["config"];
    assert_eq!(cfg["keywords"], json!(["Rust 开发", "(后端)"]));
    assert_eq!(cfg["cities"], json!({ "上海": 101020100 }));
    assert_eq!(cfg["filters"]["salary"], json!("406"));
    assert_eq!(cfg["filters"]["degree"], json!("203"));
    assert_eq!(cfg["filters"]["experience"], json!(""));
    assert_eq!(cfg["filters"]["jobType"], json!(""));
    assert_eq!(cfg["limits"], json!({ "new_job_target": 40, "max_jobs": 50, "max_scrolls": 30 }));
    assert_eq!(cfg["min_salary"], json!(15.0));
    assert_eq!(cfg["blacklist"], json!({ "keywords": [], "companies": [] }));
    assert_eq!(data["agents_md"], json!("written"));

    let text = agents_md(&dir, id);
    assert!(text.contains("## 采集方向\n\n- 关键词：Rust 开发、(后端)\n- 城市：上海"), "{text}");
    assert!(text.contains("- 筛选条件：薪资待遇 20-50K；学历要求 本科"), "{text}");
    assert!(text.contains("- 数量上限：每次新增目标 40 条、最多 50 个岗位、最多 30 屏"), "{text}");
    assert!(text.contains("- 最低薪资：15K/月"), "{text}");
    assert!(text.contains("\n\n## 角色"), "采集方向段与角色段之间应空一行");

    // 相同内容再提交 → unchanged
    let data = put_ok!(st, id, json!({ "min_salary": 15 }));
    assert_eq!(data["agents_md"], json!("unchanged"));

    // 只改一个键：其余沿用
    let data = put_ok!(st, id, json!({ "min_salary": 20, "blacklist": { "companies": ["某外包"] } }));
    assert_eq!(data["config"]["keywords"], json!(["Rust 开发", "(后端)"]));
    assert_eq!(data["config"]["min_salary"], json!(20.0));
    assert_eq!(data["config"]["blacklist"]["companies"], json!(["某外包"]));
    assert_eq!(data["agents_md"], json!("written"));
    let text = agents_md(&dir, id);
    assert!(text.contains("- 最低薪资：20K/月") && text.contains("黑名单：公司 某外包"), "{text}");

    // 城市也接受 `[{name, code}]` 形态；数组整体替换
    let data = put_ok!(st, id, json!({ "cities": [{ "name": "杭州", "code": 101210100 }] }));
    assert_eq!(data["config"]["cities"], json!({ "杭州": 101210100 }));

    // 审计带 keys 与 agents_md
    let rows = st.audit.list(None, 20).await.unwrap();
    let row = rows.iter().rfind(|r| r.action == "project.config.update").expect("audit project.config.update");
    assert!(row.detail_json.as_deref().unwrap().contains("\"agents_md\":\"written\""), "{:?}", row.detail_json);
}

#[tokio::test]
async fn put_rejects_invalid_fields_and_keeps_saved_config() {
    let (dir, st) = state();
    let id = create_ok(&st, &json!({ "name": "后端" })).await["id"].as_i64().unwrap();
    wait_pi_crashed(&st).await;
    let _ = put_ok!(st, id, json!({ "keywords": ["Rust"] }));

    // 非对象
    let (status, body) = put_config(&st, id, &json!([])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], json!("VALIDATION"));
    assert_eq!(body["details"]["errors"][0]["field"], json!("config"));

    // 多字段错误一次报齐，带字段路径（数字型筛选代码合法，不报错）
    let (status, body) = put_config(
        &st,
        id,
        &json!({
            "keywords": ["x"],
            "cities": { "火星": 1, "上海": 123 },
            "filters": { "salary": "abc", "experience": true },
            "limits": { "max_jobs": 0, "max_scrolls": 101 },
            "min_salary": -1,
            "blacklist": { "keywords": [""] }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], json!("VALIDATION"));
    let fields: Vec<&str> = body["details"]["errors"].as_array().unwrap().iter().map(|e| e["field"].as_str().unwrap()).collect();
    for expected in ["keywords[0]", "cities.火星", "cities.上海", "filters.salary", "filters.experience", "limits.max_jobs", "limits.max_scrolls", "min_salary", "blacklist.keywords[0]"] {
        assert!(fields.contains(&expected), "缺少 {expected}：{fields:?}");
    }
    let message = body["message"].as_str().unwrap();
    assert!(message.contains("keywords[0]") && message.contains("等 9 处"), "消息应串起前几条：{message}");

    // 整体失败：已保存配置不变
    let cfg = get_config(&st, id).await;
    assert_eq!(cfg["keywords"], json!(["Rust"]));
    assert_eq!(cfg["limits"]["max_jobs"], json!(100));
    assert!(agents_md(&dir, id).contains("- 关键词：Rust\n- 城市："));

    // 关键词超过上限
    let many: Vec<String> = (0..11).map(|i| format!("关键词{i}")).collect();
    let (status, body) = put_config(&st, id, &json!({ "keywords": many })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["details"]["errors"][0]["field"], json!("keywords"));

    // 不存在的方向 → 404
    let (status, _) = put_config(&st, 99, &json!({ "keywords": ["Rust"] })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn put_preserves_unknown_keys_and_null_resets_known_keys() {
    let (_dir, st) = state();
    let id = create_ok(&st, &json!({ "name": "后端" })).await["id"].as_i64().unwrap();

    let data = put_ok!(st, id, json!({ "keywords": ["Rust"], "cities": [{ "name": "上海", "code": 101020100 }], "future_key": { "a": 1 } }));
    assert_eq!(data["config"]["future_key"], json!({ "a": 1 }));

    // 后续 PATCH 不带未知键：保留
    let data = put_ok!(st, id, json!({ "limits": { "max_jobs": 60 } }));
    assert_eq!(data["config"]["future_key"], json!({ "a": 1 }));
    assert_eq!(data["config"]["keywords"], json!(["Rust"]));
    assert_eq!(data["config"]["limits"]["max_jobs"], json!(60));

    // null → 已知键回到默认值
    let data = put_ok!(st, id, json!({ "keywords": null, "limits": null, "min_salary": null }));
    assert_eq!(data["config"]["keywords"], json!([]));
    assert_eq!(data["config"]["limits"], json!({ "new_job_target": 40, "max_jobs": 100, "max_scrolls": 30 }));
    assert_eq!(data["config"]["min_salary"], Value::Null);
    // 未知键原样透传（含 null）
    assert_eq!(data["config"]["future_key"], json!({ "a": 1 }));
    let data = put_ok!(st, id, json!({ "future_key": null }));
    assert_eq!(data["config"]["future_key"], Value::Null);

    // 城市仍在（未被 null 波及）；GET 读回一致
    let cfg = get_config(&st, id).await;
    assert_eq!(cfg["cities"], json!({ "上海": 101020100 }));
}

#[tokio::test]
async fn create_with_config_validates_and_renders_section() {
    let (dir, st) = state();

    // 带配置创建：规范化 + 渲染采集方向段
    let data = create_ok(
        &st,
        &json!({ "name": "后端", "config": { "keywords": [" Rust ", "后端开发"], "cities": { "上海": 101020100 }, "min_salary": 20 } }),
    )
    .await;
    assert_eq!(data["config"]["keywords"], json!(["Rust", "后端开发"]));
    assert_eq!(data["agents_md"], json!("written"));
    let id = data["id"].as_i64().unwrap();
    let text = agents_md(&dir, id);
    assert!(text.contains("- 关键词：Rust、后端开发\n- 城市：上海"), "{text}");
    assert!(text.contains("- 最低薪资：20K/月"), "{text}");

    // config: null → 空配置
    let data = create_ok(&st, &json!({ "name": "空配置", "config": null })).await;
    assert_eq!(data["config"]["keywords"], json!([]));

    // 非法配置 → 400 带字段路径，且不创建
    let resp = oneshot(app(st.clone()), json_request(Method::POST, "/api/projects", h(&st), &json!({ "name": "坏的", "config": { "keywords": ["x"] } }))).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(resp).await["details"]["errors"][0]["field"], json!("keywords[0]"));
    let resp = oneshot(app(st.clone()), request(Method::GET, "/api/projects", h(&st))).await;
    assert_eq!(body_json(resp).await["data"]["items"].as_array().unwrap().len(), 2);
}

/// Pi 运行中不改工作区文件（§6.4）：PUT config / rename 返回 `deferred`，重启 Pi 前补渲染。
#[tokio::test]
async fn config_and_rename_are_deferred_while_pi_runs() {
    if !has_node() {
        eprintln!("node not found on PATH; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let st = mock_state(dir.path(), "ready").await;
    let p = project(&st, "方向A").await;
    let before = agents_md(&dir, p.id);
    assert!(before.contains("尚未配置采集关键词与城市"));

    st.pi.start_current(&st).await.unwrap();
    wait_status(&st, PiStatus::Ready).await;

    // 配置已落库，但文件未动
    let data = put_ok!(st, p.id, json!({ "keywords": ["Rust"], "cities": { "上海": 101020100 } }));
    assert_eq!(data["agents_md"], json!("deferred"));
    assert_eq!(agents_md(&dir, p.id), before);
    assert_eq!(get_config(&st, p.id).await["keywords"], json!(["Rust"]));

    // 改名同样推迟
    let resp = oneshot(app(st.clone()), json_request(Method::PATCH, &format!("/api/projects/{}", p.id), h(&st), &json!({ "name": "方向B" }))).await;
    let status = resp.status();
    let body = body_json(resp).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["agents_md"], json!("deferred"));
    assert_eq!(agents_md(&dir, p.id), before);
    assert!(!before.contains("方向B"));

    // 他方向的 Pi 未运行 → 正常写入
    let other = project(&st, "方向C").await;
    let data = put_ok!(st, other.id, json!({ "keywords": ["Go"] }));
    assert_eq!(data["agents_md"], json!("written"));

    // 停止后重启：启动前补渲染
    st.pi.stop(&st).await.unwrap();
    st.pi.start_current(&st).await.unwrap();
    wait_status(&st, PiStatus::Ready).await;
    let after = agents_md(&dir, p.id);
    assert!(after.contains("**方向B**"), "{after}");
    assert!(after.contains("- 关键词：Rust\n- 城市：上海"), "{after}");
    st.pi.stop(&st).await.unwrap();
}
