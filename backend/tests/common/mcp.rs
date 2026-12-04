//! MCP 集成测试共用装配：真实监听回环端口的服务、rmcp 客户端、工具调用解析与 REST 辅助。
#![allow(dead_code)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use axum::http::{header, HeaderValue, Method, StatusCode};
use bossagent_backend::bus::Envelope;
use bossagent_backend::state::AppState;
use bossagent_backend::test_support::*;
use rmcp::model::{CallToolRequestParams, ContentBlock};
use rmcp::transport::streamable_http_client::{StreamableHttpClientTransport, StreamableHttpClientTransportConfig};
use rmcp::{service::RunningService, RoleClient, ServiceExt};
use serde_json::{json, Value};

pub const TOKEN: &str = "t0k";

/// `().serve(transport)` 的结果：请求方法经 `Deref<Target = Peer<RoleClient>>` 提供。
pub type Client = RunningService<RoleClient, ()>;

pub struct Server {
    pub dir: tempfile::TempDir,
    pub state: AppState,
    pub port: u16,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// 绑定回环随机端口；实际端口用于装配 state（`actual_port` 必须与监听端口一致，鉴权校验 Host）。
pub async fn bind() -> (tokio::net::TcpListener, u16) {
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

/// 用装配好的 state 启动服务（`StreamableHttpClientTransport` 需要真正的 HTTP 服务）。
pub fn serve(dir: tempfile::TempDir, state: AppState, listener: tokio::net::TcpListener) -> Server {
    let port = state.actual_port;
    let app = app(state.clone());
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Server { dir, state, port, handle }
}

/// 默认装配：运行时令牌 [`TOKEN`]、无 Pi 包（后台拉起必然 `Crashed`）。
pub async fn spawn_server() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let (listener, port) = bind().await;
    let state = make_state(dir.path(), Some(TOKEN), Some(5173), port);
    serve(dir, state, listener)
}

/// 用 mock Pi 包装配并启动服务（剧本 `ready` 等）；令牌为 `test-token`。
pub async fn spawn_mock_server(scenario: &str) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let (listener, port) = bind().await;
    let state = super::mock_state_on(dir.path(), scenario, port).await;
    serve(dir, state, listener)
}

/// 以 Bearer 令牌初始化一个 MCP 客户端；鉴权失败时初始化即返回错误。
pub async fn connect(port: u16, bearer: &str) -> anyhow::Result<Client> {
    let mut headers = HashMap::new();
    headers.insert(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {bearer}")).unwrap());
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(format!("http://127.0.0.1:{port}/mcp")).custom_headers(headers),
    );
    let client = tokio::time::timeout(Duration::from_secs(10), ().serve(transport))
        .await
        .map_err(|_| anyhow::anyhow!("mcp initialize timed out"))?
        .map_err(|e| anyhow::anyhow!("mcp initialize failed: {e:?}"))?;
    Ok(client)
}

/// 运行时令牌 REST 调用（oneshot，不经监听端口）；令牌取自该 state 本身（mock 装配的令牌与默认不同）。
pub async fn rest(state: &AppState, method: Method, uri: &str, body: Option<&Value>) -> (StatusCode, Value) {
    let host = format!("127.0.0.1:{}", state.actual_port);
    let h = headers(state.cfg.runtime_token.as_deref(), &host);
    let req = match body {
        Some(b) => json_request(method, uri, h, b),
        None => request(method, uri, h),
    };
    let resp = oneshot(app(state.clone()), req).await;
    let status = resp.status();
    (status, body_json(resp).await)
}

/// 经 REST 创建方向，断言成功并返回 `data`。
pub async fn create_project_via_rest(state: &AppState, name: &str) -> Value {
    let (status, body) = rest(state, Method::POST, "/api/projects", Some(&json!({ "name": name }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"].clone()
}

/// 经 REST 上传一份简历（最简 multipart，字段 `file`）到当前方向，断言成功并返回 `data`（`ResumeView`）。
pub async fn upload_resume(state: &AppState, file_name: &str, content: &[u8]) -> Value {
    const BOUNDARY: &str = "BossAgentBoundary7f3a";
    let mut body = format!(
        "--{BOUNDARY}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\n\
         content-type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    let mut req = request(
        Method::POST,
        "/api/resumes",
        headers(state.cfg.runtime_token.as_deref(), &format!("127.0.0.1:{}", state.actual_port)),
    );
    req.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_str(&format!("multipart/form-data; boundary={BOUNDARY}")).unwrap());
    *req.body_mut() = axum::body::Body::from(body);
    let resp = oneshot(app(state.clone()), req).await;
    let status = resp.status();
    let body = body_json(resp).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"].clone()
}

/// 等到任务终态且槽位、浏览器锁都已释放（15 s），返回终态 `TaskView` JSON。
pub async fn wait_task_finished(state: &AppState, id: i64) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let (_, body) = rest(state, Method::GET, &format!("/api/tasks/{id}"), None).await;
        let status = body["data"]["status"].as_str().unwrap_or_default();
        let terminal = matches!(status, "done" | "stopped" | "failed");
        if terminal && state.tasks.current().is_none() && state.browser_lock.holder().is_none() {
            return body["data"].clone();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "任务未在期限内结束：{body} / 当前 {:?}",
            state.tasks.current().map(|t| t.status)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 读方向的 `AGENTS.md`（`<HOME>/projects/p_<id>/AGENTS.md`）。
pub fn agents_md(home: &Path, project_id: i64) -> String {
    std::fs::read_to_string(home.join("projects").join(format!("p_{project_id}")).join("AGENTS.md")).expect("read AGENTS.md")
}

/// 解析工具结果：`(is_error, 信封 JSON, text 内容)`。
pub fn unpack(result: &rmcp::model::CallToolResult) -> (Option<bool>, Value, Value) {
    let envelope = result.structured_content.clone().expect("structuredContent");
    let text = match &result.content[0] {
        ContentBlock::Text(t) => serde_json::from_str::<Value>(&t.text).expect("content[0].text is JSON"),
        other => panic!("unexpected content block {other:?}"),
    };
    (result.is_error, envelope, text)
}

/// 调用工具并解析信封：`(is_error, 信封 JSON, text 内容)`。
pub async fn call(client: &Client, name: &str, args: Value) -> (Option<bool>, Value, Value) {
    let result = client
        .call_tool(CallToolRequestParams::new(name.to_owned()).with_arguments(args.as_object().unwrap().clone()))
        .await
        .unwrap_or_else(|e| panic!("call {name}: {e}"));
    unpack(&result)
}

/// 重放参数：预览返回的 `params`（或任何等价表达）加上 `confirmation_id`。
pub fn replay_args(params: &Value, confirmation_id: &str) -> Value {
    let mut args = params.as_object().expect("preview.params is an object").clone();
    args.insert("confirmation_id".into(), json!(confirmation_id));
    Value::Object(args)
}

/// 签发一个方向 token（模拟 Pi 持有的令牌）。
pub fn pi_token(state: &AppState, project_id: i64) -> String {
    state.agent_tokens.issue_pi(project_id)
}

/// 取下一条指定 kind 的总线事件（跳过后台 Pi 启动产生的 `pi.state`）。
pub fn next_event(rx: &mut tokio::sync::broadcast::Receiver<Envelope>, kind: &str) -> Envelope {
    loop {
        let env = rx.try_recv().unwrap_or_else(|_| panic!("bus event {kind}"));
        if env.kind == kind {
            return env;
        }
    }
}
