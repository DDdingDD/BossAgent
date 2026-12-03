//! MCP 工具与两阶段确认闭环（ARCH §8.5、§9.4、PRD §4.5）：rmcp 客户端连真实 `/mcp`。
//!
//! 覆盖：`list_tools` = 3（读 / 写注解、`confirmation_id` 可选）；Pi / 外部 token 的作用域规则；
//! `create_project` 无 id → CONFIRMATION_REQUIRED 预览；pending 重放 → 409 NOT_APPROVED；
//! REST approve 后重放成功且项目存在；参数不符 → 409 MISMATCH；reject / supersede 后重放 → 410；审计齐全。

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::Duration;

use axum::http::{header, HeaderValue, Method, StatusCode};
use bossagent_backend::mcp::{McpScope, ScopeKind};
use bossagent_backend::state::AppState;
use bossagent_backend::test_support::*;
use rmcp::model::{CallToolRequestParams, ContentBlock};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::{service::RunningService, RoleClient, ServiceExt};
use serde_json::{json, Value};

const TOKEN: &str = "t0k";

/// `().serve(transport)` 的结果：请求方法经 `Deref<Target = Peer<RoleClient>>` 提供。
type Client = RunningService<RoleClient, ()>;

struct Server {
    dir: tempfile::TempDir,
    state: AppState,
    port: u16,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// 真实监听回环端口的服务（`StreamableHttpClientTransport` 需要真正的 HTTP 服务）。
async fn spawn_server() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let state = make_state(dir.path(), Some(TOKEN), Some(5173), port);
    let app = app(state.clone());
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Server { dir, state, port, handle }
}

/// 以 Bearer 令牌初始化一个 MCP 客户端；鉴权失败时初始化即返回错误。
async fn connect(port: u16, bearer: &str) -> anyhow::Result<Client> {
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

async fn rest(state: &AppState, method: Method, uri: &str, body: Option<&Value>) -> (StatusCode, Value) {
    let host = format!("127.0.0.1:{}", state.actual_port);
    let h = headers(Some(TOKEN), &host);
    let req = match body {
        Some(b) => json_request(method, uri, h, b),
        None => request(method, uri, h),
    };
    let resp = oneshot(app(state.clone()), req).await;
    let status = resp.status();
    (status, body_json(resp).await)
}

async fn create_project_via_rest(state: &AppState, name: &str) -> Value {
    let (status, body) = rest(state, Method::POST, "/api/projects", Some(&json!({ "name": name }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"].clone()
}

/// 解析工具结果：`(is_error, 信封 JSON, text 内容)`。
fn unpack(result: &rmcp::model::CallToolResult) -> (Option<bool>, Value, Value) {
    let envelope = result.structured_content.clone().expect("structuredContent");
    let text = match &result.content[0] {
        ContentBlock::Text(t) => serde_json::from_str::<Value>(&t.text).expect("content[0].text is JSON"),
        other => panic!("unexpected content block {other:?}"),
    };
    (result.is_error, envelope, text)
}

async fn call(client: &Client, name: &str, args: Value) -> (Option<bool>, Value, Value) {
    let result = client
        .call_tool(CallToolRequestParams::new(name.to_owned()).with_arguments(args.as_object().unwrap().clone()))
        .await
        .unwrap_or_else(|e| panic!("call {name}: {e}"));
    unpack(&result)
}

fn pi_token(state: &AppState, project_id: i64) -> String {
    state.agent_tokens.issue_pi(project_id)
}

#[tokio::test]
async fn tools_catalogue_and_scope_rules() {
    let server = spawn_server().await;
    let st = &server.state;
    create_project_via_rest(st, "后端").await;

    // 未鉴权 / 查询参数令牌 / 运行时令牌都不能进入 /mcp；错 Host → 403
    let host = format!("127.0.0.1:{}", server.port);
    let cases = [
        (headers(None, &host), "/mcp", StatusCode::UNAUTHORIZED),
        (headers(Some(TOKEN), &host), "/mcp", StatusCode::UNAUTHORIZED),
        (headers(Some(TOKEN), "127.0.0.1:1"), "/mcp", StatusCode::FORBIDDEN),
    ];
    for (h, uri, expected) in cases {
        let resp = oneshot(app(st.clone()), request(Method::POST, uri, h)).await;
        assert_eq!(resp.status(), expected);
        let body = body_json(resp).await;
        assert_eq!(body["ok"], json!(false));
    }
    let mut q = headers(None, &host);
    q.insert(header::AUTHORIZATION, HeaderValue::from_str("Bearer nope").unwrap());
    let resp = oneshot(app(st.clone()), request(Method::POST, "/mcp?token=whatever", q)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 错误 Bearer：初始化请求即被 401 拒绝
    let bad = connect(server.port, "deadbeef").await;
    assert!(bad.is_err(), "invalid bearer must fail at initialize");

    // Pi 方向 token
    let pi = pi_token(st, 1);
    let client = connect(server.port, &pi).await.expect("pi client");

    let listed = client.list_tools(None).await.unwrap();
    assert_eq!(listed.tools.len(), 3);
    let by_name = |n: &str| listed.tools.iter().find(|t| t.name == n).unwrap_or_else(|| panic!("tool {n}"));
    assert_eq!(by_name("list_projects").annotations.as_ref().unwrap().read_only_hint, Some(true));
    assert_eq!(by_name("get_project").annotations.as_ref().unwrap().read_only_hint, Some(true));
    let create = by_name("create_project");
    assert_eq!(create.annotations.as_ref().unwrap().destructive_hint, Some(true));
    assert_eq!(create.annotations.as_ref().unwrap().read_only_hint, Some(false));
    assert!(create.description.as_deref().unwrap().contains("confirmation_id"));
    let schema = &create.input_schema;
    let required = schema["required"].as_array().unwrap();
    assert_eq!(required, &vec![json!("name")]);
    assert_eq!(schema["properties"]["confirmation_id"]["type"], json!("string"));
    assert_eq!(schema["properties"]["name"]["type"], json!("string"));

    // 成功信封：structuredContent 与 content[0].text 相同
    let (is_error, env, text) = call(&client, "list_projects", json!({})).await;
    assert_eq!(is_error, Some(false));
    assert_eq!(env, text);
    assert_eq!(env["ok"], json!(true));
    assert_eq!(env["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(env["data"]["current_project_id"], json!(1));
    assert_eq!(env["data"]["items"][0]["name"], json!("后端"));

    let (is_error, env, _) = call(&client, "get_project", json!({})).await;
    assert_eq!(is_error, Some(false));
    assert_eq!(env["data"]["project"]["id"], json!(1));
    assert_eq!(env["data"]["stats"]["jobs"], json!(0));

    // Pi token 传入 project_id → VALIDATION（方向只由 scope 决定）
    let (is_error, env, _) = call(&client, "get_project", json!({ "project_id": 1 })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env["code"], json!("VALIDATION"));
    assert_eq!(env["ok"], json!(false));

    // 外部只读 token：必须显式 project_id，不可写
    st.agent_tokens.insert("ext-secret", McpScope { project_id: None, kind: ScopeKind::External });
    let ext = connect(server.port, "ext-secret").await.expect("external client");
    let (is_error, env, _) = call(&ext, "get_project", json!({ "project_id": 1 })).await;
    assert_eq!(is_error, Some(false));
    assert_eq!(env["data"]["project"]["id"], json!(1));
    let (is_error, env, _) = call(&ext, "get_project", json!({})).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")));
    let (is_error, env, _) = call(&ext, "create_project", json!({ "name": "x" })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("FORBIDDEN")));
    let (is_error, env, _) = call(&ext, "list_projects", json!({})).await;
    assert_eq!((is_error, env["ok"].clone()), (Some(false), json!(true)));

    // 撤销后 token 立即失效（外部 token 不受影响）
    assert_eq!(st.agent_tokens.revoke_project(1), 1);
    assert!(connect(server.port, &pi).await.is_err());
    connect(server.port, "ext-secret").await.expect("external token survives");
}

/// 取下一条指定 kind 的总线事件（跳过后台 Pi 启动产生的 `pi.state`）。
fn next_event(rx: &mut tokio::sync::broadcast::Receiver<bossagent_backend::bus::Envelope>, kind: &str) -> bossagent_backend::bus::Envelope {
    loop {
        let env = rx.try_recv().unwrap_or_else(|_| panic!("bus event {kind}"));
        if env.kind == kind {
            return env;
        }
    }
}

#[tokio::test]
async fn create_project_pending_approve_replay_consumed() {
    let server = spawn_server().await;
    let st = &server.state;
    create_project_via_rest(st, "后端").await;
    let mut events = st.bus.subscribe();
    let client = connect(server.port, &pi_token(st, 1)).await.unwrap();

    // 首次调用：预览契约
    let (is_error, env, text) = call(&client, "create_project", json!({ "name": "  前端 " })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env, text);
    assert_eq!(env["ok"], json!(false));
    assert_eq!(env["requiresConfirmation"], json!(true));
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    uuid::Uuid::parse_str(&id).unwrap();
    assert_eq!(env["preview"]["action"], json!("create_project"));
    assert_eq!(env["preview"]["target"]["name"], json!("前端"));
    assert_eq!(env["preview"]["params"], json!({ "name": "前端", "template": null }));
    assert!(env["preview"]["impact"].as_str().unwrap().contains("AGENTS.md"));
    assert_eq!(env["preview"]["warnings"], json!([]));
    let secs = env["expiresInSeconds"].as_i64().unwrap();
    assert!((590..=600).contains(&secs), "{secs}");
    assert!(env["expiresAt"].as_str().unwrap().contains('T'));
    assert!(env["nextStep"].as_str().unwrap().contains("不得自行批准"));
    assert_eq!(st.confirm.list_open(Some(1)).len(), 1);

    // UI 收到 confirmation.created
    let created = next_event(&mut events, "confirmation.created");
    assert_eq!(created.kind, "confirmation.created");
    assert_eq!(created.project_id, Some(1));
    assert_eq!(created.payload["id"], json!(id));
    assert_eq!(created.payload["preview"]["target"]["name"], json!("前端"));

    // 项目尚未创建
    let (status, list) = rest(st, Method::GET, "/api/projects", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["data"]["items"].as_array().unwrap().len(), 1);

    // pending 重放：Agent 拿到 confirmationId 也不能写
    let (is_error, env, _) = call(&client, "create_project", json!({ "name": "前端", "confirmation_id": id })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env["code"], json!("CONFIRMATION_NOT_APPROVED"));

    // Agent 无法走 REST 批准（无运行时令牌 → 401）
    let host = format!("127.0.0.1:{}", server.port);
    let resp = oneshot(app(st.clone()), request(Method::POST, &format!("/api/confirmations/{id}/approve"), headers(None, &host))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // UI 批准 → resolved 事件
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{id}/approve"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("approved"));
    let resolved = next_event(&mut events, "confirmation.resolved");
    assert_eq!(resolved.kind, "confirmation.resolved");
    assert_eq!(resolved.payload["status"], json!("approved"));
    assert_eq!(resolved.payload["id"], json!(id));

    // 参数与票据不一致 → MISMATCH，票据仍可用的前提是参数完全相同
    let (is_error, env, _) =
        call(&client, "create_project", json!({ "name": "前端开发", "confirmation_id": id })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env["code"], json!("CONFIRMATION_MISMATCH"));

    // 重放成功且项目存在
    let (is_error, env, _) = call(&client, "create_project", json!({ "name": " 前端 ", "confirmation_id": id })).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!(env["ok"], json!(true));
    assert_eq!(env["data"]["id"], json!(2));
    assert_eq!(env["data"]["name"], json!("前端"));
    assert_eq!(env["data"]["workspace_dir"], json!("projects/p_2"));
    assert_eq!(env["data"]["agents_md"], json!("written"));
    assert_eq!(env["data"]["is_current"], json!(false));
    assert!(server.dir.path().join("projects").join("p_2").join("AGENTS.md").is_file());
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["status"], json!("consumed"));

    // 一次性消费：再次重放 → 410
    let (is_error, env, _) = call(&client, "create_project", json!({ "name": "前端", "confirmation_id": id })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env["code"], json!("CONFIRMATION_GONE"));
    assert!(st.confirm.list_open(None).is_empty());

    // 非法 confirmation_id → 410
    let (_, env, _) = call(&client, "create_project", json!({ "name": "x", "confirmation_id": "abc" })).await;
    assert_eq!(env["code"], json!("CONFIRMATION_GONE"));

    let rows = st.audit.list(None, 50).await.unwrap();
    for action in ["confirmation.issue", "confirmation.approve", "confirmation.consume", "project.create"] {
        assert!(rows.iter().any(|r| r.action == action), "missing audit {action}");
    }
    let consumed = rows.iter().find(|r| r.action == "confirmation.consume").unwrap();
    assert_eq!(consumed.target.as_deref(), Some(id.as_str()));
    assert_eq!(consumed.project_id, Some(1));
}

#[tokio::test]
async fn reject_and_supersede_block_execution() {
    let server = spawn_server().await;
    let st = &server.state;
    create_project_via_rest(st, "后端").await;
    let client = connect(server.port, &pi_token(st, 1)).await.unwrap();

    // 两次预览：第二次取代第一次
    let (_, first, _) = call(&client, "create_project", json!({ "name": "数据" })).await;
    let (_, second, _) = call(&client, "create_project", json!({ "name": "数据分析", "template": "通用" })).await;
    let (a, b) = (first["confirmationId"].as_str().unwrap().to_owned(), second["confirmationId"].as_str().unwrap().to_owned());
    assert_ne!(a, b);
    assert_eq!(second["preview"]["warnings"], json!(["template 暂无可用模板，本次将被忽略"]));

    // 旧票据：approve → 410；重放 → 410 且 reason=superseded
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{a}/approve"), None).await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["code"], json!("CONFIRMATION_GONE"));
    let (is_error, env, _) = call(&client, "create_project", json!({ "name": "数据", "confirmation_id": a })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env["code"], json!("CONFIRMATION_GONE"));
    assert_eq!(env["details"]["reason"], json!("superseded"));

    // 用户拒绝（带原因）→ 重放 410 且带原因；项目不存在
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{b}/reject"), Some(&json!({ "reason": "方向太宽" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("rejected"));
    assert_eq!(body["data"]["reject_reason"], json!("方向太宽"));
    let (is_error, env, _) =
        call(&client, "create_project", json!({ "name": "数据分析", "template": "通用", "confirmation_id": b })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env["code"], json!("CONFIRMATION_GONE"));
    assert_eq!(env["details"]["reason"], json!("方向太宽"));

    // approved 之后仍可被用户拒绝
    let (_, third, _) = call(&client, "create_project", json!({ "name": "移动端" })).await;
    let c = third["confirmationId"].as_str().unwrap().to_owned();
    let (status, _) = rest(st, Method::POST, &format!("/api/confirmations/{c}/approve"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{c}/reject"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["reject_reason"], json!("user_rejected"));
    let (is_error, env, _) = call(&client, "create_project", json!({ "name": "移动端", "confirmation_id": c })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));

    // 重名方向在预览阶段即失败，不签发票据
    let (is_error, env, _) = call(&client, "create_project", json!({ "name": "后端" })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("REV_CONFLICT")));
    let (_, env, _) = call(&client, "create_project", json!({ "name": "   " })).await;
    assert_eq!(env["code"], json!("VALIDATION"));
    assert!(st.confirm.list_open(None).is_empty());

    // REST 票据 id 校验
    let (status, body) = rest(st, Method::POST, "/api/confirmations/abc/approve", None).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::BAD_REQUEST, json!("VALIDATION")));
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{}/approve", uuid::Uuid::new_v4()), None).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::GONE, json!("CONFIRMATION_GONE")));

    // 审计：reject 含 superseded 与用户原因
    let rows = st.audit.list(None, 50).await.unwrap();
    let rejects: Vec<&str> = rows.iter().filter(|r| r.action == "confirmation.reject").map(|r| r.detail_json.as_deref().unwrap()).collect();
    assert!(rejects.iter().any(|d| d.contains("superseded") && d.contains(&b)), "{rejects:?}");
    assert!(rejects.iter().any(|d| d.contains("方向太宽")), "{rejects:?}");
    assert!(rows.iter().any(|r| r.action == "confirmation.issue" && r.target.as_deref() == Some(c.as_str())));

    // 始终只有初始方向
    let (_, list) = rest(st, Method::GET, "/api/projects", None).await;
    assert_eq!(list["data"]["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn list_confirmations_filters_project_and_returns_only_open_tickets() {
    let server = spawn_server().await;
    let st = &server.state;
    create_project_via_rest(st, "后端").await;
    create_project_via_rest(st, "前端").await;

    let issue = |action: &str, project_id: i64| {
        let params = json!({ "action": action });
        let preview = json!({ "action": action, "title": action, "target": null, "params": params, "impact": "", "warnings": [] });
        (st.confirm.issue(action, project_id, None, &params, preview, None).ticket, params)
    };
    let (pending, _) = issue("test.pending", 1);
    let (approved, _) = issue("test.approved", 1);
    let (rejected, _) = issue("test.rejected", 1);
    let (consumed, consumed_params) = issue("test.consumed", 1);
    let (other_project, _) = issue("test.other_project", 2);

    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{}/approve", approved.id), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{}/reject", rejected.id), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    st.confirm.approve(consumed.id).unwrap();
    st.confirm
        .consume(consumed.id, &McpScope::pi(1), "test.consumed", 1, None, &consumed_params)
        .unwrap();

    let (status, body) = rest(st, Method::GET, "/api/confirmations?project_id=1", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], json!(true));
    let items = body["data"]["items"].as_array().unwrap();
    let ids = items.iter().map(|item| item["id"].as_str().unwrap().to_owned()).collect::<std::collections::HashSet<_>>();
    assert_eq!(ids, [pending.id.to_string(), approved.id.to_string()].into_iter().collect());
    assert_eq!(items.iter().find(|item| item["id"] == json!(pending.id)).unwrap()["status"], json!("pending"));
    assert_eq!(items.iter().find(|item| item["id"] == json!(approved.id)).unwrap()["status"], json!("approved"));
    for id in [rejected.id, consumed.id, other_project.id] {
        assert!(!ids.contains(&id.to_string()));
    }

    let (_, body) = rest(st, Method::GET, "/api/confirmations", None).await;
    let ids = body["data"]["items"].as_array().unwrap().iter().map(|item| item["id"].as_str().unwrap().to_owned()).collect::<std::collections::HashSet<_>>();
    assert_eq!(ids, [pending.id, approved.id, other_project.id].into_iter().map(|id| id.to_string()).collect());
    let (_, body) = rest(st, Method::GET, "/api/confirmations?project_id=2", None).await;
    assert_eq!(body["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(body["data"]["items"][0]["id"], json!(other_project.id));

    let (status, body) = rest(st, Method::GET, "/api/confirmations?project_id=0", None).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::BAD_REQUEST, json!("VALIDATION")));
    let host = format!("127.0.0.1:{}", server.port);
    let resp = oneshot(app(st.clone()), request(Method::GET, "/api/confirmations", headers(None, &host))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}
