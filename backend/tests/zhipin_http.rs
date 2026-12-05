//! BOSS HTTPS 客户端契约（ARCH §12.1、ADR-023）对 mock 服务验证：固定请求头 · 非 0 码 / 风控码不重试 ·
//! 5xx / 429 / 超时读重试 · 不跟随重定向 · 响应体 1 MB 截断；以及方向 Cookie 桶的隔离与「值不进 Debug」。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use time::macros::datetime;
use tokio::net::TcpListener;

use bossagent_backend::error::ErrorCode;
use bossagent_backend::tasks::sidecar::ExportedCookie;
use bossagent_backend::zhipin::cookies::{cookie_expires_key, derive_status, CookieBucket, CookieJar, LoginStatus};
use bossagent_backend::zhipin::http::{RetryPolicy, ZhipinClient, DEFAULT_MAX_BYTES, USER_AGENT};
use bossagent_backend::zhipin::user::{UserInfo, USER_INFO_PATH, USER_INFO_REFERER};

/// 零退避重试策略：只验证次数，不等待。
const NO_BACKOFF: RetryPolicy = RetryPolicy { max_retries: 3, backoff_ms: [0, 0, 0], jitter_ms: 0 };

/// mock 服务每次请求的脚本化应答。
#[derive(Clone)]
enum Reply {
    Json(StatusCode, Value),
    Html(StatusCode, &'static str),
    Redirect(&'static str),
    Slow(Value, u64),
    /// 定长 `x` 字符串（带 Content-Length）。
    Body(usize),
    /// 分块流式发送（无 Content-Length），总字节 = size。
    Chunked(usize),
}

impl Default for Reply {
    fn default() -> Self {
        Reply::Json(StatusCode::OK, json!({ "code": 0, "zpData": { "userId": 42, "name": "张三" } }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Recorded {
    user_agent: String,
    referer: String,
    accept: String,
    cookie: Option<String>,
    query: Option<String>,
}

#[derive(Default)]
struct Mock {
    hits: Mutex<Vec<Recorded>>,
    other_hits: Mutex<u32>,
    replies: Mutex<VecDeque<Reply>>,
}

impl Mock {
    fn record(&self, req: &Request<Body>) {
        let h = req.headers();
        let text = |name: &str| h.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
        self.hits.lock().unwrap().push(Recorded {
            user_agent: text("user-agent"),
            referer: text("referer"),
            accept: text("accept"),
            cookie: h.get(header::COOKIE).and_then(|v| v.to_str().ok()).map(str::to_owned),
            query: req.uri().query().map(str::to_owned),
        });
    }

    fn hits(&self) -> Vec<Recorded> {
        self.hits.lock().unwrap().clone()
    }

    fn next_reply(&self) -> Reply {
        self.replies.lock().unwrap().pop_front().unwrap_or_default()
    }

    fn other_hits(&self) -> u32 {
        *self.other_hits.lock().unwrap()
    }
}

async fn user_info(State(mock): State<Arc<Mock>>, req: Request<Body>) -> Response {
    mock.record(&req);
    match mock.next_reply() {
        Reply::Json(status, value) => (status, Json(value)).into_response(),
        Reply::Html(status, html) => (status, [(header::CONTENT_TYPE, "text/html")], html).into_response(),
        Reply::Redirect(location) => Response::builder()
            .status(StatusCode::FOUND)
            .header(header::LOCATION, location)
            .header(header::CONTENT_TYPE, "text/html")
            .body(Body::from("<a href=/other>redirect</a>"))
            .unwrap(),
        Reply::Slow(value, ms) => {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            (StatusCode::OK, Json(value)).into_response()
        }
        Reply::Body(size) => ([(header::CONTENT_TYPE, "application/json")], vec![b'x'; size]).into_response(),
        Reply::Chunked(size) => {
            const CHUNK: usize = 16 * 1024;
            let chunks = (0..size.div_ceil(CHUNK)).map(|_| Ok::<_, std::convert::Infallible>(vec![b'x'; CHUNK]));
            let mut resp = Body::from_stream(tokio_stream::iter(chunks)).into_response();
            resp.headers_mut().insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
            resp
        }
    }
}

async fn other(State(mock): State<Arc<Mock>>) -> Json<Value> {
    *mock.other_hits.lock().unwrap() += 1;
    Json(json!({ "code": 0, "zpData": { "userId": 1 } }))
}

/// 起一个按脚本应答的 BOSS mock，返回（mock 句柄，客户端）。客户端总超时 `timeout`，重试零退避。
async fn spawn_mock(replies: Vec<Reply>, timeout: Duration) -> (Arc<Mock>, ZhipinClient) {
    let mock = Arc::new(Mock { replies: Mutex::new(replies.into()), ..Default::default() });
    let app = Router::new()
        .route(USER_INFO_PATH, get(user_info))
        .route("/other", get(other))
        .with_state(mock.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let builder = reqwest::Client::builder().timeout(timeout).connect_timeout(Duration::from_secs(1));
    (mock, ZhipinClient::from_builder(builder, base).with_retry_policy(NO_BACKOFF))
}

#[tokio::test]
async fn get_user_info_sends_fixed_boss_headers_and_parses_account() {
    let (mock, client) = spawn_mock(vec![], Duration::from_secs(5)).await;
    let info = client.get_user_info("wt2=abc; bst=def").await.unwrap();
    assert_eq!(info, UserInfo { user_id: 42, name: Some("张三".to_owned()), token: None });
    let hits = mock.hits();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].user_agent, USER_AGENT);
    assert_eq!(hits[0].referer, USER_INFO_REFERER);
    assert_eq!(hits[0].accept, "application/json, text/plain, */*");
    assert_eq!(hits[0].cookie.as_deref(), Some("wt2=abc; bst=def"));
    assert_eq!(hits[0].query, None);

    // 无 Cookie 时不发 Cookie 头
    client.get_json(USER_INFO_PATH, &[], None, USER_INFO_REFERER, DEFAULT_MAX_BYTES).await.unwrap();
    assert_eq!(mock.hits()[1].cookie, None);
    assert_eq!(ZhipinClient::new().base_url(), "https://www.zhipin.com");
    assert_eq!(ZhipinClient::new().retry_policy(), bossagent_backend::zhipin::http::READ_RETRY);
}

#[tokio::test]
async fn nonzero_and_risk_control_codes_are_rejected_without_retry() {
    // 普通非 0 码
    let (mock, client) =
        spawn_mock(vec![Reply::Json(StatusCode::OK, json!({ "code": 5, "message": "login required" }))], Duration::from_secs(5)).await;
    let err = client.get_user_info("wt2=abc").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PlatformRejected);
    assert_eq!(err.details, json!({ "code": 5 }));
    assert_eq!(mock.hits().len(), 1, "非 0 码不重试");

    // 风控码 9 / 36 / 37：不重试，带 risk_control 标记
    for risk in [9, 36, 37] {
        let (mock, client) = spawn_mock(vec![Reply::Json(StatusCode::OK, json!({ "code": risk }))], Duration::from_secs(5)).await;
        let err = client.get_user_info("wt2=abc").await.unwrap_err();
        assert_eq!(err.code, ErrorCode::PlatformRejected, "code {risk}");
        assert_eq!(err.details, json!({ "code": risk, "risk_control": true }));
        assert_eq!(mock.hits().len(), 1, "风控码 {risk} 不重试");
    }

    // code 0 但读不到账号 → COOKIE_EXPIRED，同样不重试
    let (mock, client) =
        spawn_mock(vec![Reply::Json(StatusCode::OK, json!({ "code": 0, "zpData": { "userId": 0 } }))], Duration::from_secs(5)).await;
    assert_eq!(client.get_user_info("wt2=abc").await.unwrap_err().code, ErrorCode::CookieExpired);
    assert_eq!(mock.hits().len(), 1);
}

#[tokio::test]
async fn server_errors_and_throttling_are_retried_then_succeed() {
    let (mock, client) = spawn_mock(
        vec![
            Reply::Json(StatusCode::INTERNAL_SERVER_ERROR, json!({ "code": 500 })),
            Reply::Json(StatusCode::BAD_GATEWAY, Value::Null),
            Reply::Json(StatusCode::TOO_MANY_REQUESTS, json!({ "code": 429 })),
            Reply::default(),
        ],
        Duration::from_secs(5),
    )
    .await;
    let info = client.get_user_info("wt2=abc").await.unwrap();
    assert_eq!(info.user_id, 42);
    assert_eq!(mock.hits().len(), 4, "首次 + 3 次重试");
    assert!(mock.hits().iter().all(|h| h.cookie.as_deref() == Some("wt2=abc")), "重试沿用同一请求头");
}

#[tokio::test]
async fn retry_budget_is_bounded_and_client_errors_are_not_retried() {
    // 一直 5xx：首次 + 3 次重试 = 4 次后放弃
    let (mock, client) = spawn_mock(vec![Reply::Json(StatusCode::SERVICE_UNAVAILABLE, Value::Null); 10], Duration::from_secs(5)).await;
    let err = client.get_user_info("wt2=abc").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PlatformUnavailable);
    assert_eq!(err.details, json!({ "kind": "status", "status": 503, "transient": true }));
    assert_eq!(mock.hits().len(), 4);

    // 4xx 不重试（登录态失效时常表现为 401 / 403）
    for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN, StatusCode::NOT_FOUND] {
        let (mock, client) = spawn_mock(vec![Reply::Json(status, Value::Null); 10], Duration::from_secs(5)).await;
        let err = client.get_user_info("wt2=abc").await.unwrap_err();
        assert_eq!(err.details, json!({ "kind": "status", "status": status.as_u16(), "transient": false }), "{status}");
        assert_eq!(mock.hits().len(), 1, "{status} 不重试");
    }
}

#[tokio::test]
async fn timeouts_are_transient_and_retried() {
    let (mock, client) = spawn_mock(vec![Reply::Slow(json!({ "code": 0 }), 400); 10], Duration::from_millis(100)).await;
    let started = Instant::now();
    let err = client.get_user_info("wt2=abc").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PlatformUnavailable);
    assert_eq!(err.details, json!({ "kind": "timeout", "transient": true }));
    assert_eq!(mock.hits().len(), 4, "超时重试到上限");
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());

    // 超时后恢复 → 成功
    let (mock, client) = spawn_mock(vec![Reply::Slow(Value::Null, 400), Reply::default()], Duration::from_millis(100)).await;
    assert_eq!(client.get_user_info("wt2=abc").await.unwrap().user_id, 42);
    assert_eq!(mock.hits().len(), 2);
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let (mock, client) = spawn_mock(vec![Reply::Redirect("/other")], Duration::from_secs(5)).await;
    let err = client.get_user_info("wt2=abc").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PlatformUnavailable);
    assert_eq!(err.details, json!({ "kind": "status", "status": 302, "transient": false }));
    assert_eq!(mock.hits().len(), 1);
    assert_eq!(mock.other_hits(), 0, "不跟随重定向");
}

#[tokio::test]
async fn oversized_body_is_cut_off_at_limit() {
    // 超过 1 MB：Content-Length 已超限，读 body 前即拒绝
    let (mock, client) = spawn_mock(vec![Reply::Body(DEFAULT_MAX_BYTES + 1024)], Duration::from_secs(5)).await;
    let err = client.get_user_info("wt2=abc").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PlatformUnavailable);
    assert_eq!(err.details, json!({ "kind": "too_large", "max_bytes": DEFAULT_MAX_BYTES, "transient": false }));
    assert!(err.message.contains("上限"), "{}", err.message);
    assert_eq!(mock.hits().len(), 1, "超大响应不重试");

    // 恰好到上限：通过尺寸检查（内容不是 JSON → 另一种失败）
    let (mock, client) = spawn_mock(vec![Reply::Body(DEFAULT_MAX_BYTES)], Duration::from_secs(5)).await;
    let err = client.get_user_info("wt2=abc").await.unwrap_err();
    assert_eq!(err.details, json!({}), "恰好上限不判超大：{err}");
    assert!(err.message.contains("JSON"), "{}", err.message);
    assert_eq!(mock.hits().len(), 1);

    // 无 Content-Length 的分块流：逐块累加，超过上限即停止读取
    let (mock, client) = spawn_mock(vec![Reply::Chunked(DEFAULT_MAX_BYTES + 16 * 1024)], Duration::from_secs(5)).await;
    let err = client.get_user_info("wt2=abc").await.unwrap_err();
    assert_eq!(err.details["kind"], "too_large", "{err}");
    assert_eq!(mock.hits().len(), 1);

    // 自定义更小的上限同样生效；查询串按原样附加
    let (mock, client) = spawn_mock(vec![Reply::Body(64 * 1024)], Duration::from_secs(5)).await;
    let err = client.get_json(USER_INFO_PATH, &[("a", "1".to_owned()), ("q", "后端".to_owned())], None, USER_INFO_REFERER, 1024).await.unwrap_err();
    assert_eq!(err.details["kind"], "too_large");
    assert_eq!(mock.hits()[0].query.as_deref(), Some("a=1&q=%E5%90%8E%E7%AB%AF"));
}

#[tokio::test]
async fn invalid_json_and_missing_code_are_rejected() {
    let (mock, client) = spawn_mock(vec![Reply::Html(StatusCode::OK, "<html>login-page-secret</html>")], Duration::from_secs(5)).await;
    let err = client.get_user_info("wt2=abc").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PlatformUnavailable);
    assert!(!format!("{err:?}").contains("login-page-secret"), "响应片段不进错误：{err:?}");
    assert_eq!(mock.hits().len(), 1);

    let (mock, client) = spawn_mock(vec![Reply::Json(StatusCode::OK, json!({ "zpData": { "userId": 1 } }))], Duration::from_secs(5)).await;
    let err = client.get_user_info("wt2=abc").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::PlatformUnavailable);
    assert!(err.message.contains("code"), "{}", err.message);
    assert_eq!(mock.hits().len(), 1);
}

#[test]
fn cookie_buckets_are_project_scoped_and_never_show_values_in_debug() {
    let export = |name: &str, value: &str, expires_at: &str| ExportedCookie {
        name: name.to_owned(),
        value: value.to_owned(),
        domain: ".zhipin.com".to_owned(),
        expires_at: Some(expires_at.to_owned()),
        path: None,
        secure: None,
        http_only: None,
    };
    let jar = CookieJar::new();
    for (project, token) in [(1, "SECRET-ONE"), (2, "SECRET-TWO")] {
        let bucket = CookieBucket::from_export(
            project,
            vec![export("wt2", token, "2027-01-10T00:00:00+08:00"), export("__zp_stoken__", "stoken-secret", "2026-12-11T00:00:00+08:00")],
            "2026-12-10T12:00:00+08:00",
        )
        .unwrap();
        assert_eq!(bucket.expires_at.as_deref(), Some("2027-01-10T00:00:00+08:00"), "到期取各项最大值");
        jar.put(bucket);
    }
    // Debug（jar / bucket / sidecar 导出项）只含名字与元数据，不含任何值
    let text = format!("{jar:?} {:?} {:?} {:?}", jar.get(1).unwrap(), jar.get(2).unwrap(), export("wt2", "SECRET-X", "t"));
    assert!(text.contains("wt2") && text.contains("project_ids: [1, 2]"), "{text}");
    for secret in ["SECRET", "stoken-secret"] {
        assert!(!text.contains(secret), "{secret} 泄漏到 Debug：{text}");
    }
    assert_eq!(jar.cookie_header(1).as_deref(), Some("wt2=SECRET-ONE; __zp_stoken__=stoken-secret"));
    assert_eq!(jar.cookie_header(2).as_deref(), Some("wt2=SECRET-TWO; __zp_stoken__=stoken-secret"));
    assert_eq!(jar.cookie_header(3), None, "不跨方向回退");

    // 重启后（桶不在）：只凭持久化到期时间推导
    let persisted = "2027-01-10T00:00:00+08:00";
    let snapshot = derive_status(None, Some(persisted), datetime!(2026-12-10 12:00:00 +08:00));
    assert_eq!((snapshot.status, snapshot.cookie_in_memory, snapshot.can_collect), (LoginStatus::Available, false, true));
    let snapshot = derive_status(jar.get(1).as_ref(), Some(persisted), datetime!(2027-01-11 0:00:00 +08:00));
    assert_eq!((snapshot.status, snapshot.cookie_in_memory), (LoginStatus::Expired, true));
    assert_eq!(cookie_expires_key(1), "login.cookie_expires_at.1");
}
