//! HTTP 服务器的运行与应用的有序退出（ARCH §7.1、ADR-023）。
//!
//! 服务器一直运行到关闭信号（`POST /api/system/shutdown` 或 Ctrl+C），随后按顺序收尾：停活动任务 → 停 Pi → 停 sidecar →
//! 关闭本应用的 Chrome 与 ChromeDriver → 释放 PID 文件 → 等 HTTP 服务器排空 → 记录 `app.stop` 审计。
//!
//! HTTP 服务器必须排在 Pi 之后。Pi 连上 `/mcp` 后一直持有一条不结束的 SSE 流（Streamable HTTP 的 standalone stream），
//! 对 `axum::serve` 的优雅关闭来说它是在途请求：Pi 不停，服务器就排不空；而服务器不返回，退出流程又走不到停 Pi。
//! 先等服务器再停 Pi 会互相等待，后端从不自行退出，只能靠 Electron 超时后的 `taskkill` 结束。
//! 排空另设上限（[`HTTP_DRAIN_TIMEOUT`]）：到点仍有客户端连着也照常退出。

use std::future::Future;
use std::time::Duration;

use anyhow::{Context, Result};
use axum::Router;
use tokio::net::TcpListener;

use crate::pid_file::PidFile;
use crate::state::AppState;

/// Pi / sidecar 停完之后，等 HTTP 服务器排空在途请求的上限。
pub const HTTP_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// 运行服务器直到关闭信号，然后执行有序收尾（见模块说明）。服务器在关闭信号之前就结束（监听出错、任务异常）时，
/// 也先执行同一套收尾，再带原原因返回。
pub async fn run(listener: TcpListener, app: Router, state: AppState, pid_file: &PidFile) -> Result<()> {
    // 服务器在独立任务里运行：收到信号后它开始排空在途连接，与此同时本函数停 Pi / sidecar
    let signal_state = state.clone();
    let server = async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => tracing::info!("ctrl-c received"),
                    _ = wait_for_signal(&signal_state) => tracing::info!("stop requested by API"),
                }
            })
            .await
            .context("HTTP server error")
    };
    supervise(server, state, pid_file).await
}

async fn supervise<F>(server: F, state: AppState, pid_file: &PidFile) -> Result<()>
where
    F: Future<Output = Result<()>> + Send + 'static,
{
    let mut server = tokio::spawn(server);
    let mut server_done = false;
    let early_result = tokio::select! {
        result = &mut server => {
            server_done = true;
            Some(match result {
                Ok(result) => result,
                Err(error) => Err(anyhow::Error::new(error).context("HTTP server 任务异常")),
            })
        }
        _ = wait_for_signal(&state) => None,
    };
    finish(state, pid_file, async move {
        if !server_done {
            let _ = server.await;
        }
    })
    .await;
    early_result.unwrap_or(Ok(()))
}

/// 等到关闭信号；调用前已经触发时立即返回。
async fn wait_for_signal(state: &AppState) {
    let mut rx = state.shutdown.subscribe();
    if !*rx.borrow() {
        let _ = rx.changed().await;
    }
}

/// 关闭信号到来后的有序收尾。`drain` 是已在独立任务里运行的服务器关闭 future：它与上面的停止步骤并发推进，
/// 这里只负责在 Pi 停掉之后等它结束。
async fn finish<F>(state: AppState, pid_file: &PidFile, drain: F)
where
    F: Future<Output = ()>,
{
    // Ctrl+C 路径上由这里触发（API 路径上已经触发）：票据清理、MCP 会话、WebSocket 处理器都订阅它
    state.shutdown.trigger();
    // 先让活动任务保存已入库岗位 / partial 并落终态，再停 Pi、sidecar 与 Chrome；超时后仍按既有策略强杀。
    crate::tasks::service::stop_for_shutdown(&state).await;
    // 关停前仍处在去抖窗口内的档案变更：立即补做岗位重评（尽力而为，失败只记日志）
    if let Err(e) = state.rescore.flush(&state).await {
        tracing::warn!(error = %e, "rescore flush failed during shutdown");
    }
    // 有序停止 Pi（关 stdin → 等 ≤ 5 s → kill）：它在 `/mcp` 上的流随进程退出断开，服务器这才排空得了
    if let Err(e) = state.pi.stop(&state).await {
        tracing::warn!(error = %e, "pi stop failed during shutdown");
    }
    // 写锁：退出期间不再允许 ensure_sidecar 重新拉起
    if let Err(e) = state.sidecar.write().await.shutdown().await {
        tracing::warn!(error = %e, "sidecar stop failed during shutdown");
    }
    // 关闭本应用启动的 Chrome（只结束已登记的 pid，ARCH §4.4）
    let closed = crate::browser::cdp::shutdown_all(&state).await;
    if !closed.is_empty() {
        tracing::info!(pids = ?closed.iter().map(|c| c.pid).collect::<Vec<_>>(), "chrome instances closed");
    }
    // 结束本应用拉起的 chromedriver（沿用的外部实例不动，ARCH §9.7）
    if let Some(pid) = state.driver.shutdown().await {
        tracing::info!(pid, "chromedriver stopped");
    }
    pid_file.release();
    // Pi 已停：它在 `/mcp` 上的流随连接断开，服务器这时才排空得了；到点仍有客户端连着也照常退出
    if tokio::time::timeout(HTTP_DRAIN_TIMEOUT, drain).await.is_err() {
        tracing::warn!(timeout_ms = HTTP_DRAIN_TIMEOUT.as_millis(), "http server did not drain before the deadline; exiting anyway");
    }
    if let Err(e) = state.audit.record("app.stop", None, None, None, "ok", serde_json::json!({})).await {
        tracing::warn!(error = %e, "audit stop record failed");
    }
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;

    use super::*;
    use crate::test_support::make_state;

    async fn app_stop_count(state: &AppState) -> i64 {
        state.db.with_conn_blocking(|conn| conn.query_row("SELECT COUNT(*) FROM audit_log WHERE action = 'app.stop'", [], |row| row.get(0))).unwrap()
    }

    #[tokio::test]
    async fn server_error_still_runs_cleanup_and_returns_the_original_error() {
        let dir = tempfile::tempdir().unwrap();
        let state = make_state(dir.path(), Some("test-token"), Some(5173), 43131);
        let pid_file = PidFile::acquire(dir.path()).unwrap();
        let error = supervise(async { Err(anyhow!("synthetic server failure").context("HTTP server error")) }, state.clone(), &pid_file)
            .await
            .unwrap_err();

        assert_eq!(format!("{error:#}"), "HTTP server error: synthetic server failure");
        assert!(!dir.path().join("bossagent.pid").exists());
        assert!(*state.shutdown.subscribe().borrow());
        assert_eq!(app_stop_count(&state).await, 1);
    }

    #[tokio::test]
    async fn server_task_panic_still_runs_cleanup_and_returns_join_error() {
        let dir = tempfile::tempdir().unwrap();
        let state = make_state(dir.path(), Some("test-token"), Some(5173), 43132);
        let pid_file = PidFile::acquire(dir.path()).unwrap();
        let error = supervise(async { panic!("synthetic server panic") }, state.clone(), &pid_file).await.unwrap_err();

        assert_eq!(error.to_string(), "HTTP server 任务异常");
        assert!(format!("{error:#}").contains("synthetic server panic"), "{error:#}");
        assert!(!dir.path().join("bossagent.pid").exists());
        assert!(*state.shutdown.subscribe().borrow());
        assert_eq!(app_stop_count(&state).await, 1);
    }
}
