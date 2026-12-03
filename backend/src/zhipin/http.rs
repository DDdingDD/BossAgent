//! HTTP 读请求的公共设施（ARCH §12.1 重试策略、ADR-023）：读重试封装、reqwest 客户端构造。
//!
//! BOSS HTTPS 客户端（`ZhipinClient` / `getUserInfo`）在后续提交加入；本提交先提供 CDP `/json/version` 探测所需的
//! [`with_read_retry`] 与本机回环客户端。

use std::future::Future;
use std::time::Duration;

use tokio::time::sleep;

/// 读请求最多重试次数（不含首次）。
pub const MAX_READ_RETRIES: u32 = 3;
/// 每次重试前的退避：500 ms / 1 s / 2 s。
pub const READ_BACKOFF_MS: [u64; 3] = [500, 1000, 2000];
/// 退避之上的随机抖动上限（0–200 ms），避免同频重试。
pub const READ_JITTER_MS: u64 = 200;

/// 读请求重试（仅读：`getUserInfo`、筛选项元数据、CDP `/json/version`）：首次 + 最多 [`MAX_READ_RETRIES`] 次重试，
/// 退避 [`READ_BACKOFF_MS`] + 0–[`READ_JITTER_MS`] 抖动；`retryable` 判定错误是否可重试
/// （连接错误 / 超时 / 5xx / 429；4xx 与风控码不重试，见 [`is_transient`]）。登录 / 采集不经过这里。
pub async fn with_read_retry<T, E, Fut, F>(mut attempt: F, retryable: impl Fn(&E) -> bool) -> Result<T, E>
where
    E: std::fmt::Debug,
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let mut round = 0usize;
    loop {
        match attempt().await {
            Ok(v) => return Ok(v),
            Err(e) if round < MAX_READ_RETRIES as usize && retryable(&e) => {
                let jitter = u64::from(uuid::Uuid::new_v4().as_bytes()[0]) % READ_JITTER_MS;
                tracing::warn!(round, error = ?e, "read request failed, retrying");
                sleep(Duration::from_millis(READ_BACKOFF_MS[round] + jitter)).await;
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    use axum::http::StatusCode;
    use axum::{routing::get, Router};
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
}
