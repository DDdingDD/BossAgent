//! 方向与设置 REST + 工作区文件（ARCH §9.2、§10.5、附录 F）：
//! 创建 / 重名 409 / 切换 / 重命名重渲染 AGENTS.md / 删除路径校验 / 设置键校验 / 非法 JSON 信封。

use axum::http::{Method, StatusCode};
use bossagent_backend::browser_lock::{LockKind, Owner};
use bossagent_backend::state::AppState;
use bossagent_backend::test_support::*;
use serde_json::{json, Value};

const TOKEN: &str = "t0k";
const PORT: u16 = 43128;
const HOST: &str = "127.0.0.1:43128";

fn state() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let st = make_state(dir.path(), Some(TOKEN), Some(5173), PORT);
    (dir, st)
}

fn h() -> axum::http::HeaderMap {
    headers(Some(TOKEN), HOST)
}

async fn create(st: &AppState, name: &str) -> (StatusCode, Value) {
    let resp = oneshot(app(st.clone()), json_request(Method::POST, "/api/projects", h(), &json!({ "name": name }))).await;
    let status = resp.status();
    (status, body_json(resp).await)
}

#[tokio::test]
async fn create_first_project_sets_current_and_renders_workspace_files() {
    let (dir, st) = state();
    let (status, body) = create(&st, "  后端开发  ").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], json!(true));
    let data = &body["data"];
    assert_eq!(data["id"], json!(1));
    assert_eq!(data["name"], json!("后端开发"));
    assert_eq!(data["workspace_dir"], json!("projects/p_1"));
    assert_eq!(data["is_current"], json!(true));
    assert_eq!(data["agents_md"], json!("written"));
    assert!(data["workspace_path"].as_str().unwrap().ends_with("projects\\p_1") || data["workspace_path"].as_str().unwrap().ends_with("projects/p_1"));

    // 目录结构（§10.5）
    let ws = dir.path().join("projects").join("p_1");
    for sub in [".pi", "agent/sessions", "resume", "tailored", "interviews", "logs/tasks"] {
        assert!(ws.join(sub).is_dir(), "missing {sub}");
    }
    // .pi/mcp.json：字面端口 + ${BOSSAGENT_AGENT_TOKEN}
    let mcp: Value = serde_json::from_str(&std::fs::read_to_string(ws.join(".pi").join("mcp.json")).unwrap()).unwrap();
    assert_eq!(mcp["mcpServers"]["bossagent"]["url"], json!(format!("http://127.0.0.1:{PORT}/mcp")));
    assert_eq!(mcp["mcpServers"]["bossagent"]["headers"]["Authorization"], json!("Bearer ${BOSSAGENT_AGENT_TOKEN}"));
    // AGENTS.md：首行标记 + 方向名
    let agents_md = std::fs::read_to_string(ws.join("AGENTS.md")).unwrap();
    assert!(agents_md.starts_with("<!-- bossagent:generated v1 sha256:"));
    assert!(agents_md.contains("后端开发"));

    // 当前方向
    let resp = oneshot(app(st.clone()), request(Method::GET, "/api/projects/current", h())).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await["data"]["id"], json!(1));

    // 概览（F-01-04）
    let resp = oneshot(app(st.clone()), request(Method::GET, "/api/projects/1/overview", h())).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let ov = body_json(resp).await;
    assert_eq!(ov["data"]["project"]["id"], json!(1));
    assert_eq!(ov["data"]["stats"]["jobs"], json!(0));
    assert_eq!(ov["data"]["stats"]["last_crawled_at"], Value::Null);

    // 审计
    let rows = st.audit.list(None, 10).await.unwrap();
    assert!(rows.iter().any(|r| r.action == "project.create" && r.project_id == Some(1)));
}

#[tokio::test]
async fn create_rejects_duplicates_and_bad_names() {
    let (_dir, st) = state();
    let (status, _) = create(&st, "后端").await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = create(&st, "后端").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], json!("REV_CONFLICT"));

    for bad in ["", "   ", "a\u{0007}b"] {
        let (status, body) = create(&st, bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?}");
        assert_eq!(body["code"], json!("VALIDATION"));
    }
    let (status, body) = create(&st, &"长".repeat(61)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], json!("VALIDATION"));

    // 请求体缺 name / 非对象 config
    let resp = oneshot(app(st.clone()), json_request(Method::POST, "/api/projects", h(), &json!({}))).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let resp = oneshot(
        app(st.clone()),
        json_request(Method::POST, "/api/projects", h(), &json!({ "name": "x", "config": [] })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // 非法 JSON → 仍是信封
    let mut req = request(Method::POST, "/api/projects", h());
    *req.body_mut() = axum::body::Body::from("{not json");
    req.headers_mut().insert("content-type", "application/json".parse().unwrap());
    let resp = oneshot(app(st.clone()), req).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = body_json(resp).await;
    assert_eq!(body["ok"], json!(false));
    assert_eq!(body["code"], json!("VALIDATION"));

    // 列表仍只有一个方向；失败不落库
    let resp = oneshot(app(st), request(Method::GET, "/api/projects", h())).await;
    let list = body_json(resp).await;
    assert_eq!(list["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(list["data"]["next_cursor"], Value::Null);
}

#[tokio::test]
async fn switch_rename_and_delete() {
    let (dir, st) = state();
    create(&st, "后端").await;
    let (_, body) = create(&st, "前端").await;
    assert_eq!(body["data"]["id"], json!(2));
    assert_eq!(body["data"]["is_current"], json!(false));

    // 列表标记当前方向
    let resp = oneshot(app(st.clone()), request(Method::GET, "/api/projects", h())).await;
    let list = body_json(resp).await;
    let items = list["data"]["items"].as_array().unwrap();
    assert_eq!(items[0]["is_current"], json!(true));
    assert_eq!(items[1]["is_current"], json!(false));

    // 切换到 2
    let resp = oneshot(app(st.clone()), request(Method::POST, "/api/projects/2/switch", h())).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await["data"]["is_current"], json!(true));
    let resp = oneshot(app(st.clone()), request(Method::GET, "/api/projects/current", h())).await;
    assert_eq!(body_json(resp).await["data"]["id"], json!(2));

    // 切换到不存在的方向 → 404；非法 id → 400
    let resp = oneshot(app(st.clone()), request(Method::POST, "/api/projects/99/switch", h())).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let resp = oneshot(app(st.clone()), request(Method::POST, "/api/projects/abc/switch", h())).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(resp).await["code"], json!("VALIDATION"));

    // 重命名：AGENTS.md 未被用户改动 → 重写
    let resp = oneshot(app(st.clone()), json_request(Method::PATCH, "/api/projects/2", h(), &json!({ "name": "全栈" }))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body["data"]["name"], json!("全栈"));
    assert_eq!(body["data"]["agents_md"], json!("written"));
    let agents_md = std::fs::read_to_string(dir.path().join("projects").join("p_2").join("AGENTS.md")).unwrap();
    assert!(agents_md.contains("全栈") && !agents_md.contains("前端"));

    // 重命名为已存在名称 → 409；重命名为自己 → ok
    let resp = oneshot(app(st.clone()), json_request(Method::PATCH, "/api/projects/2", h(), &json!({ "name": "后端" }))).await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    let resp = oneshot(app(st.clone()), json_request(Method::PATCH, "/api/projects/2", h(), &json!({ "name": "全栈" }))).await;
    assert_eq!(resp.status(), StatusCode::OK);

    // 配置
    let resp = oneshot(app(st.clone()), json_request(Method::PUT, "/api/projects/2/config", h(), &json!({ "keywords": ["rust"] }))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await["data"]["config"]["keywords"], json!(["rust"]));
    let resp = oneshot(app(st.clone()), json_request(Method::PUT, "/api/projects/2/config", h(), &json!("[]"))).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // 删除当前方向：目录移除、current 清空、其余方向保留
    let resp = oneshot(app(st.clone()), request(Method::DELETE, "/api/projects/2", h())).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body["data"]["was_current"], json!(true));
    assert!(!dir.path().join("projects").join("p_2").exists());
    assert!(dir.path().join("projects").join("p_1").exists());
    let resp = oneshot(app(st.clone()), request(Method::GET, "/api/projects/current", h())).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let resp = oneshot(app(st.clone()), request(Method::GET, "/api/projects", h())).await;
    assert_eq!(body_json(resp).await["data"]["items"].as_array().unwrap().len(), 1);

    // 再删一次 → 404
    let resp = oneshot(app(st.clone()), request(Method::DELETE, "/api/projects/2", h())).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let rows = st.audit.list(None, 50).await.unwrap();
    for action in ["project.switch", "project.rename", "project.config.update", "project.delete"] {
        assert!(rows.iter().any(|r| r.action == action), "missing audit {action}");
    }
}

#[tokio::test]
async fn delete_rejects_active_task_and_browser_work_without_removing_project() {
    let (dir, st) = state();
    create(&st, "后端").await;

    let slot = st.tasks.reserve().unwrap();
    let resp = oneshot(app(st.clone()), request(Method::DELETE, "/api/projects/1", h())).await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert_eq!(body_json(resp).await["code"], json!("TASK_RUNNING"));
    assert!(dir.path().join("projects/p_1").is_dir());
    assert!(st.db.with_conn(|c| c.query_row("SELECT COUNT(*) FROM projects WHERE id=1", [], |r| r.get::<_, i64>(0))).await.unwrap() == 1);
    drop(slot);

    let browser = st.browser_lock.try_acquire(Owner::new(LockKind::PageWrite, 1, None, None), &st.task_events).unwrap();
    let resp = oneshot(app(st.clone()), request(Method::DELETE, "/api/projects/1", h())).await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert_eq!(body_json(resp).await["code"], json!("BROWSER_BUSY"));
    assert!(dir.path().join("projects/p_1").is_dir());
    drop(browser);

    let resp = oneshot(app(st.clone()), request(Method::DELETE, "/api/projects/1", h())).await;
    assert_eq!(resp.status(), StatusCode::OK, "{}", body_json(resp).await);
    assert!(!dir.path().join("projects/p_1").exists());
    assert!(st.tasks.current().is_none() && st.browser_lock.holder().is_none());
}

#[tokio::test]
async fn ancestors_with_agents_md_block_creation() {
    let (dir, st) = state();
    std::fs::write(dir.path().join("AGENTS.md"), "user file").unwrap();
    let (status, body) = create(&st, "后端").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], json!("VALIDATION"));
    assert!(!dir.path().join("projects").join("p_1").exists());
}

#[tokio::test]
async fn settings_get_put_and_validation() {
    let (dir, st) = state();

    // 默认值
    let resp = oneshot(app(st.clone()), request(Method::GET, "/api/settings", h())).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body["data"]["ui.locale"], json!("zh-CN"));
    assert_eq!(body["data"]["ui.theme"], json!("system"));

    // 合法写入
    let resp = oneshot(
        app(st.clone()),
        json_request(
            Method::PUT,
            "/api/settings",
            h(),
            &json!({ "ui.theme": "dark", "throttle.min_interval_s": 120, "pi.package_dir": "" }),
        ),
    )
    .await;
    let status = resp.status();
    let body = body_json(resp).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["ui.theme"], json!("dark"));
    assert_eq!(body["data"]["throttle.min_interval_s"], json!(120));

    // 「沟通与浏览器」输入框的其余四个键（M6 设置页）：int 键以数字回读，路径键去首尾空白后保存、留空即清除
    let driver = dir.path().join("chromedriver.exe");
    std::fs::write(&driver, b"MZ").unwrap();
    let driver_path = driver.to_string_lossy().replace('\\', "/");
    let resp = oneshot(
        app(st.clone()),
        json_request(
            Method::PUT,
            "/api/settings",
            h(),
            &json!({ "throttle.daily_greetings": 5, "cdp.port": 9222, "chromedriver.port": 9516, "chromedriver.path": format!(" {driver_path} ") }),
        ),
    )
    .await;
    let status = resp.status();
    let body = body_json(resp).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for (key, value) in [
        ("throttle.daily_greetings", json!(5)),
        ("cdp.port", json!(9222)),
        ("chromedriver.port", json!(9516)),
        ("chromedriver.path", json!(driver_path)),
    ] {
        assert_eq!(body["data"][key], value, "{key}");
    }
    let resp = oneshot(app(st.clone()), json_request(Method::PUT, "/api/settings", h(), &json!({ "chromedriver.path": "" }))).await;
    let body = body_json(resp).await;
    assert_eq!(body["data"]["chromedriver.path"], json!(""));

    // 越界 / 类型错误 / 未知键 / 服务端维护键
    let bad = [
        (json!({ "ui.theme": "neon" }), "VALIDATION"),
        (json!({ "throttle.min_interval_s": 10 }), "VALIDATION"),
        (json!({ "throttle.daily_greetings": 51 }), "VALIDATION"),
        (json!({ "cdp.port": "9333" }), "VALIDATION"),
        (json!({ "chromedriver.port": 80 }), "VALIDATION"),
        (json!({ "chromedriver.path": "Z:/nope/chromedriver.exe" }), "VALIDATION"),
        (json!({ "pi.package_dir": "Z:/nope" }), "VALIDATION"),
        (json!({ "nope.key": 1 }), "VALIDATION"),
        (json!({ "current_project": 1 }), "VALIDATION"),
        (json!({ "boss.account_id": "x" }), "VALIDATION"),
        (json!({ "breaker.send.open": false }), "VALIDATION"),
        (json!({ "throttle.last_send_ts": "2026-01-01T00:00:00Z" }), "VALIDATION"),
        (json!({ "project.1.model": "anthropic/x" }), "VALIDATION"),
        (json!([]), "VALIDATION"),
        (json!({}), "VALIDATION"),
    ];
    for (payload, code) in bad {
        let resp = oneshot(app(st.clone()), json_request(Method::PUT, "/api/settings", h(), &payload)).await;
        let status = resp.status();
        let body = body_json(resp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{payload} → {body}");
        assert_eq!(body["code"], json!(code));
    }

    // 整体校验：一条失败则全部不写入
    let resp = oneshot(
        app(st.clone()),
        json_request(Method::PUT, "/api/settings", h(), &json!({ "ui.locale": "en", "cdp.port": 99999 })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let resp = oneshot(app(st.clone()), request(Method::GET, "/api/settings", h())).await;
    let body = body_json(resp).await;
    assert_eq!(body["data"]["ui.locale"], json!("zh-CN"));
    assert_eq!(body["data"]["ui.theme"], json!("dark"));

    // 审计记录
    let rows = st.audit.list(None, 10).await.unwrap();
    assert!(rows.iter().any(|r| r.action == "settings.update" && r.detail_json.as_deref().unwrap().contains("ui.theme")));
}
