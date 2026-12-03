//! REST 鉴权与基础端点（ARCH §14.1 验证项 #7）：令牌 / Origin / Host / 查询参数令牌 / health 形状 / 静态托管。

use axum::http::{Method, StatusCode};
use bossagent_backend::config::EnvConfig;
use bossagent_backend::test_support::*;
use serde_json::json;

const TOKEN: &str = "t0k";
const PORT: u16 = 43127;
const HOST: &str = "127.0.0.1:43127";

fn state() -> (tempfile::TempDir, bossagent_backend::state::AppState) {
    let dir = tempfile::tempdir().unwrap();
    let st = make_state(dir.path(), Some(TOKEN), Some(5173), PORT);
    (dir, st)
}

#[tokio::test]
async fn rejects_missing_wrong_and_query_string_token() {
    let (_d, st) = state();
    let app = app(st);

    let resp = oneshot(app.clone(), request(Method::GET, "/api/health", headers(None, HOST))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let body = body_json(resp).await;
    assert_eq!(body["code"], "UNAUTHORIZED");

    let resp = oneshot(app.clone(), request(Method::GET, "/api/health", headers(Some("bad"), HOST))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 令牌出现在查询参数中一律忽略，不被接受
    let resp = oneshot(
        app.clone(),
        request(Method::GET, &format!("/api/health?token={TOKEN}"), headers(None, HOST)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 正确令牌 + 正确 Host → 200
    let resp = oneshot(app, request(Method::GET, "/api/health", headers(Some(TOKEN), HOST))).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn enforces_host_and_origin_whitelist() {
    let (_d, st) = state();
    let app = app(st);

    // 错 Host（DNS rebinding 场景）
    let resp = oneshot(app.clone(), request(Method::GET, "/api/health", headers(Some(TOKEN), "evil.test:43127"))).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 非白名单 Origin
    let mut h = headers(Some(TOKEN), HOST);
    h.insert("origin", "http://evil.test".parse().unwrap());
    let resp = oneshot(app.clone(), request(Method::GET, "/api/health", h)).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // dev 模式：Vite 源放行
    let mut h = headers(Some(TOKEN), HOST);
    h.insert("origin", "http://localhost:5173".parse().unwrap());
    let resp = oneshot(app.clone(), request(Method::GET, "/api/health", h)).await;
    assert_eq!(resp.status(), StatusCode::OK);

    // 打包版同源放行
    let mut h = headers(Some(TOKEN), HOST);
    h.insert("origin", format!("http://127.0.0.1:{PORT}").parse().unwrap());
    let resp = oneshot(app, request(Method::GET, "/api/health", h)).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn health_has_expected_shape() {
    let (_d, st) = state();
    // CDP 端口指向一个刚释放的端口：health 的 chrome 组件必须为 null（不依赖本机 9333 是否被占）
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cdp_port = listener.local_addr().unwrap().port();
    drop(listener);
    let (port, ts) = (cdp_port.to_string(), bossagent_backend::util::now_iso());
    st.db
        .with_conn(move |c| bossagent_backend::storage::repos::settings::SettingsRepo::set(c, bossagent_backend::storage::repos::settings::KEY_CDP_PORT, &port, &ts))
        .await
        .unwrap();
    let resp = oneshot(app(st), request(Method::GET, "/api/health", headers(Some(TOKEN), HOST))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body["ok"], json!(true));
    let data = &body["data"];
    assert_eq!(data["db"], json!("ok"));
    assert_eq!(data["pi"]["status"], json!("idle"), "无方向时 Pi 为 idle：{data}");
    assert!(data["pi"]["pid"].is_null());
    assert_eq!(data["sidecar"]["running"], json!(false));
    assert!(data["chrome"].is_null(), "CDP 端口空闲：{data}");
    assert_eq!(data["env"]["pi"], json!("1.6.0-test"));
    assert_eq!(data["env"]["chrome"], json!("130.0.0.0-test"));
}

#[tokio::test]
async fn unknown_api_route_is_json_404_and_index_served_for_spa() {
    let dir = tempfile::tempdir().unwrap();
    let web = dir.path().join("web");
    std::fs::create_dir_all(&web).unwrap();
    std::fs::write(web.join("index.html"), "<html>bossagent</html>").unwrap();
    let st = make_state_with_config(
        EnvConfig {
            home: dir.path().join("home"),
            port: PORT,
            runtime_token: Some(TOKEN.into()),
            resource_dir: dir.path().join("res"),
            web_dir: Some(web),
            dev: None,
        },
        PORT,
    );
    let app = app(st);

    let resp = oneshot(app.clone(), request(Method::GET, "/api/nope", headers(Some(TOKEN), HOST))).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let body = body_json(resp).await;
    assert_eq!(body["code"], "NOT_FOUND");

    let resp = oneshot(app.clone(), request(Method::GET, "/", headers(Some(TOKEN), HOST))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    assert_eq!(bytes, "<html>bossagent</html>".as_bytes());

    // 无令牌的页面请求同样被拒绝
    let resp = oneshot(app, request(Method::GET, "/", headers(None, HOST))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn env_endpoints_return_report() {
    let (_d, st) = state();
    let app = app(st);
    let resp = oneshot(app.clone(), request(Method::GET, "/api/env", headers(Some(TOKEN), HOST))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body["data"]["node"]["version"], json!("v24.0.0-test"));
}
