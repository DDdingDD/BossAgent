//! HTTP 读请求的公共设施（ARCH §12.1 重试策略、ADR-023）：读重试封装、reqwest 客户端构造、
//! BOSS HTTPS 客户端 [`ZhipinClient`]（wapi JSON 读请求：固定 UA · 不跟随重定向 · 有界读 · `code` 必填）。

use std::future::Future;
use std::time::Duration;

use axum::http::header;
use serde_json::{json, Value};
use tokio::time::sleep;

use crate::error::{AppError, ErrorCode};

/// 读请求最多重试次数（不含首次）。
pub const MAX_READ_RETRIES: u32 = 3;
/// 每次重试前的退避：500 ms / 1 s / 2 s。
pub const READ_BACKOFF_MS: [u64; 3] = [500, 1000, 2000];
/// 退避之上的随机抖动上限（0–200 ms），避免同频重试。
pub const READ_JITTER_MS: u64 = 200;

/// 读请求重试参数（ADR-023）：生产固定为 [`READ_RETRY`]；测试可注入零退避的策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_retries: u32,
    /// 第 n 次重试前的退避（超出数组长度时沿用最后一档）。
    pub backoff_ms: [u64; 3],
    /// 退避之上的随机抖动上限。
    pub jitter_ms: u64,
}

/// 生产重试策略：首次 + 最多 3 次，退避 500 ms / 1 s / 2 s + 0–200 ms 抖动。
pub const READ_RETRY: RetryPolicy = RetryPolicy { max_retries: MAX_READ_RETRIES, backoff_ms: READ_BACKOFF_MS, jitter_ms: READ_JITTER_MS };

/// 读请求重试（仅读：`getUserInfo`、筛选项元数据、CDP `/json/version`）：策略固定为 [`READ_RETRY`]；
/// `retryable` 判定错误是否可重试（连接错误 / 超时 / 5xx / 429；4xx 与风控码不重试，见 [`is_transient`]）。
/// 登录 / 采集不经过这里。
pub async fn with_read_retry<T, E, Fut, F>(attempt: F, retryable: impl Fn(&E) -> bool) -> Result<T, E>
where
    E: std::fmt::Debug,
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    with_read_retry_policy(READ_RETRY, attempt, retryable).await
}

/// 可指定策略的读请求重试：首次 + 最多 `policy.max_retries` 次重试，退避 `policy.backoff_ms[round]` + 抖动。
pub async fn with_read_retry_policy<T, E, Fut, F>(policy: RetryPolicy, mut attempt: F, retryable: impl Fn(&E) -> bool) -> Result<T, E>
where
    E: std::fmt::Debug,
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let mut round = 0usize;
    loop {
        match attempt().await {
            Ok(v) => return Ok(v),
            Err(e) if round < policy.max_retries as usize && retryable(&e) => {
                let jitter = if policy.jitter_ms == 0 { 0 } else { u64::from(uuid::Uuid::new_v4().as_bytes()[0]) % policy.jitter_ms };
                let backoff = policy.backoff_ms[round.min(policy.backoff_ms.len() - 1)];
                tracing::warn!(round, error = ?e, "read request failed, retrying");
                sleep(Duration::from_millis(backoff + jitter)).await;
                round += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// reqwest 错误是否属于可重试的瞬态错误：连接错误 / 超时 / 5xx / 429；其余 4xx 不重试。
pub fn is_transient(err: &reqwest::Error) -> bool {
    err.is_connect()
        || err.is_timeout()
        || err.status().is_some_and(|s| s.is_server_error() || s.as_u16() == reqwest::StatusCode::TOO_MANY_REQUESTS.as_u16())
}

/// 安装 rustls 的 ring `CryptoProvider`（进程级、幂等）。reqwest 0.13 不再内置默认 provider，
/// 任何 reqwest 客户端构造前都必须调用一次。
pub fn ensure_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// 本机回环 HTTP 客户端：无代理（忽略 `HTTP_PROXY` 等）、无重定向、无 cookie store（未启用 cookies 特性）、无默认头。
/// 单次请求总超时与连接超时由调用方按用途指定（CDP 探测 1 s / 500 ms）。
pub fn loopback_client(timeout: Duration, connect_timeout: Duration) -> reqwest::Client {
    ensure_crypto_provider();
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .connect_timeout(connect_timeout)
        .build()
        .expect("loopback http client")
}

/// BOSS 站点根（wapi 路径相对于此）。
pub const BASE_URL: &str = "https://www.zhipin.com";
/// 固定 UA：与 sidecar 启动的 Chrome 大版本一致，不做随机化（ADR-012）。
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";
/// 单次 BOSS 读请求总超时 / 连接超时。
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// 响应体默认上限 1 MB（`getUserInfo` 实际只有数百字节）；超出即判为异常响应。
pub const DEFAULT_MAX_BYTES: usize = 1024 * 1024;
/// BOSS 风控 / 安全验证 API code：不重试，交由调用方按风控处理。
pub const RISK_CONTROL_CODES: [i64; 3] = [9, 36, 37];

/// BOSS HTTPS 客户端：只发 wapi JSON 读请求（ARCH §5.1 `zhipin::http`、§12.1）。不跟随重定向、无 cookie store
/// （Cookie 由调用方按方向从 [`crate::zhipin::cookies::CookieJar`] 取出后逐请求附带）、固定 UA；响应体有界读取；
/// `code` 必填，风控码 / 非 0 码直接报错（不重试，ADR-023）。
#[derive(Clone)]
pub struct ZhipinClient {
    client: reqwest::Client,
    base_url: String,
    retry: RetryPolicy,
}

impl Default for ZhipinClient {
    fn default() -> Self {
        Self::new()
    }
}

impl ZhipinClient {
    /// 生产客户端：`https://www.zhipin.com`，10 s 总超时 / 5 s 连接超时。
    pub fn new() -> Self {
        Self::with_base_url(BASE_URL)
    }

    /// 指定站点根（测试指向本机 mock 服务），超时同生产。
    pub fn with_base_url(base_url: impl Into<String>) -> Self {
        Self::from_builder(reqwest::Client::builder().timeout(REQUEST_TIMEOUT).connect_timeout(CONNECT_TIMEOUT), base_url)
    }

    /// 用调用方的 builder（测试用短超时）构造；「不跟随重定向」在此统一保证，不依赖调用方。
    pub fn from_builder(builder: reqwest::ClientBuilder, base_url: impl Into<String>) -> Self {
        ensure_crypto_provider();
        let client = builder.redirect(reqwest::redirect::Policy::none()).build().expect("zhipin http client");
        Self { client, base_url: base_url.into().trim_end_matches('/').to_owned(), retry: READ_RETRY }
    }

    /// 替换读重试策略（生产保持 [`READ_RETRY`]；测试注入零退避）。
    pub fn with_retry_policy(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn retry_policy(&self) -> RetryPolicy {
        self.retry
    }

    /// 单次 wapi GET（不重试）：头 = 固定 [`USER_AGENT`] · `referer` · `Accept: application/json` · 可选 `cookie`；
    /// 非 2xx → [`ErrorCode::PlatformUnavailable`]（5xx / 429 标记 `transient`）；响应体 ≤ `max_bytes`；
    /// 非 JSON / 缺 `code` → [`ErrorCode::PlatformUnavailable`]；风控码与非 0 码 → [`ErrorCode::PlatformRejected`]。
    pub async fn get_json(
        &self,
        path: &str,
        query: &[(&str, String)],
        cookie: Option<&str>,
        referer: &str,
        max_bytes: usize,
    ) -> Result<Value, AppError> {
        let mut req = self
            .client
            .get(format!("{}{path}", self.base_url))
            .header(header::USER_AGENT, USER_AGENT)
            .header(header::REFERER, referer)
            .header(header::ACCEPT, "application/json, text/plain, */*");
        if let Some(cookie) = cookie {
            req = req.header(header::COOKIE, cookie);
        }
        let mut resp = req.query(query).send().await.map_err(transport_error)?;
        let status = resp.status();
        if !status.is_success() {
            // 3xx 也落在这里：客户端不跟随重定向（登录页跳转不能当成功）
            let transient = status.is_server_error() || status.as_u16() == reqwest::StatusCode::TOO_MANY_REQUESTS.as_u16();
            return Err(AppError::new(ErrorCode::PlatformUnavailable, format!("BOSS 返回 HTTP {}", status.as_u16())).with_details(json!({
                "kind": "status", "status": status.as_u16(), "transient": transient,
            })));
        }
        if let Some(len) = resp.content_length()
            && len > max_bytes as u64
        {
            return Err(response_too_large(max_bytes));
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(transport_error)? {
            if body.len() + chunk.len() > max_bytes {
                return Err(response_too_large(max_bytes));
            }
            body.extend_from_slice(&chunk);
        }
        let value: Value = serde_json::from_slice(&body)
            .map_err(|_| AppError::new(ErrorCode::PlatformUnavailable, "BOSS 返回的内容不是合法 JSON"))?;
        check_api_code(value)
    }

    /// 带读重试的 wapi GET（ADR-023 / D2）：仅对连接错误 / 超时 / 5xx / 429 重试，策略见 [`READ_RETRY`]；
    /// 4xx、风控码、非 0 码、超大 / 非法响应体都不重试。
    pub async fn get_json_with_retry(
        &self,
        path: &str,
        query: &[(&str, String)],
        cookie: Option<&str>,
        referer: &str,
        max_bytes: usize,
    ) -> Result<Value, AppError> {
        with_read_retry_policy(
            self.retry,
            || self.get_json(path, query, cookie, referer, max_bytes),
            is_transient_error,
        )
        .await
    }
}

/// [`ZhipinClient::get_json`] 的错误是否属于可重试的瞬态错误（连接 / 超时 / 5xx / 429）。
pub fn is_transient_error(err: &AppError) -> bool {
    err.details.get("transient") == Some(&Value::Bool(true))
}

/// reqwest 层错误 → `PlatformUnavailable`：连接错误 / 超时可重试，其余（请求构造、解码）不可重试。
fn transport_error(err: reqwest::Error) -> AppError {
    let (kind, transient) = if err.is_timeout() {
        ("timeout", true)
    } else if err.is_connect() {
        ("connect", true)
    } else {
        ("transport", false)
    };
    // 不带 URL 与响应片段：查询串可能含用户输入，响应体可能含个人信息
    AppError::new(ErrorCode::PlatformUnavailable, format!("BOSS 请求失败（{kind}）"))
        .with_details(json!({ "kind": kind, "transient": transient }))
}

fn response_too_large(max_bytes: usize) -> AppError {
    AppError::new(ErrorCode::PlatformUnavailable, format!("BOSS 响应体超过 {max_bytes} 字节上限，已放弃读取"))
        .with_details(json!({ "kind": "too_large", "max_bytes": max_bytes, "transient": false }))
}

/// wapi 响应码校验：`code` 必填；风控码 9 / 36 / 37 与非 0 码 → `PlatformRejected`（`details.code`）。
pub fn check_api_code(body: Value) -> Result<Value, AppError> {
    let Some(code) = body.get("code").and_then(Value::as_i64) else {
        return Err(AppError::new(ErrorCode::PlatformUnavailable, "BOSS 响应缺少 code 字段"));
    };
    if RISK_CONTROL_CODES.contains(&code) {
        return Err(AppError::new(ErrorCode::PlatformRejected, format!("BOSS 风控拦截（code {code}），请求未重试，请稍后在浏览器中完成验证"))
            .with_details(json!({ "code": code, "risk_control": true })));
    }
    if code != 0 {
        return Err(AppError::new(ErrorCode::PlatformRejected, format!("BOSS 接口返回错误码 {code}")).with_details(json!({ "code": code })));
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    use axum::http::StatusCode;
    use axum::{routing::get, Router};
    use serde_json::json;
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn retries_only_retryable_errors_with_growing_backoff() {
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        let started = tokio::time::Instant::now();
        // 前两次瞬态失败，第三次成功：共 3 次调用，退避 500 + 1000 ms（+ 抖动）
        let r = with_read_retry(
            || {
                let c = c.clone();
                async move {
                    let n = c.fetch_add(1, Ordering::SeqCst);
                    if n < 2 { Err(format!("boom {n}")) } else { Ok(7) }
                }
            },
            |_: &String| true,
        )
        .await
        .unwrap();
        assert_eq!(r, 7);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(1500) && elapsed < Duration::from_millis(2000), "{elapsed:?}");

        // 不可重试的错误：只调用一次
        let calls = AtomicU32::new(0);
        let err = with_read_retry(
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Err::<(), String>("fatal".to_owned()) }
            },
            |e: &String| e != "fatal",
        )
        .await
        .unwrap_err();
        assert_eq!(err, "fatal");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // 一直瞬态失败：首次 + 3 次重试 = 4 次
        let calls = AtomicU32::new(0);
        assert!(with_read_retry(
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Err::<(), String>("x".to_owned()) }
            },
            |_: &String| true,
        )
        .await
        .is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    /// 起一个总是回 `status`（或 sleep `delay`）的本机服务，返回端口。
    async fn serve(status: StatusCode, delay: Option<Duration>) -> u16 {
        let app = Router::new().route(
            "/",
            get(move || async move {
                if let Some(d) = delay {
                    tokio::time::sleep(d).await;
                }
                status
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        port
    }

    #[tokio::test]
    async fn transient_classification_with_real_responses() {
        let client = loopback_client(Duration::from_secs(2), Duration::from_millis(500));
        // 无监听端口 → 连接错误（不走代理）
        let refused = client.get("http://127.0.0.1:1/").send().await.unwrap_err();
        assert!(refused.is_connect() && is_transient(&refused), "{refused}");
        // 5xx / 429 可重试，其余 4xx 不重试
        for (status, transient) in [
            (StatusCode::INTERNAL_SERVER_ERROR, true),
            (StatusCode::BAD_GATEWAY, true),
            (StatusCode::TOO_MANY_REQUESTS, true),
            (StatusCode::BAD_REQUEST, false),
            (StatusCode::UNAUTHORIZED, false),
            (StatusCode::NOT_FOUND, false),
        ] {
            let port = serve(status, None).await;
            let err = client.get(format!("http://127.0.0.1:{port}/")).send().await.unwrap().error_for_status().unwrap_err();
            assert_eq!(err.status(), Some(status));
            assert_eq!(is_transient(&err), transient, "{status}");
        }
        // 超时：服务端延迟超过客户端超时
        let port = serve(StatusCode::OK, Some(Duration::from_millis(400))).await;
        let slow = loopback_client(Duration::from_millis(100), Duration::from_millis(100));
        let err = slow.get(format!("http://127.0.0.1:{port}/")).send().await.unwrap_err();
        assert!(err.is_timeout() && is_transient(&err), "{err}");
    }

    #[tokio::test]
    async fn custom_policy_retries_without_sleeping() {
        let policy = RetryPolicy { max_retries: 2, backoff_ms: [0, 0, 0], jitter_ms: 0 };
        let calls = AtomicU32::new(0);
        let err = with_read_retry_policy(
            policy,
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Err::<(), _>(AppError::internal("x")) }
            },
            |_: &AppError| true,
        )
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 3, "首次 + 2 次重试");
        assert!(err.is_err());
        assert_eq!(READ_RETRY.backoff_ms, [500, 1000, 2000]);
    }

    #[test]
    fn api_code_check_separates_risk_codes_from_other_failures() {
        assert_eq!(check_api_code(json!({ "code": 0, "zpData": { "userId": 1 } })).unwrap()["zpData"]["userId"], 1);
        for code in RISK_CONTROL_CODES {
            let err = check_api_code(json!({ "code": code })).unwrap_err();
            assert_eq!(err.code, ErrorCode::PlatformRejected);
            assert_eq!(err.details, json!({ "code": code, "risk_control": true }));
            assert!(!is_transient_error(&err));
        }
        let err = check_api_code(json!({ "code": 5 })).unwrap_err();
        assert_eq!((err.code, err.details["code"].as_i64()), (ErrorCode::PlatformRejected, Some(5)));
        assert!(!is_transient_error(&err));
        for body in [json!({}), json!({ "code": "0" }), json!({ "code": null }), json!([])] {
            assert_eq!(check_api_code(body).unwrap_err().code, ErrorCode::PlatformUnavailable);
        }
        assert!(is_transient_error(&AppError::internal("x").with_details(json!({ "transient": true }))));
    }
}
