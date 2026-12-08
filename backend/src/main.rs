//! BossAgent 后端入口：env → 迁移 → AppState → 监听 127.0.0.1 → 运行到关闭信号并有序退出（ARCH §7.1；收尾见 `shutdown`）。

use std::net::SocketAddr;
use std::path::Path;

use anyhow::Context;
use bossagent_backend::api;
use bossagent_backend::audit::AuditService;
use bossagent_backend::config::{EnvConfig, Paths};
use bossagent_backend::env_detect::detect;
use bossagent_backend::state::{AppState, Shutdown};
use bossagent_backend::storage::repos::settings::{SettingsRepo, KEY_CHROMEDRIVER_PATH, KEY_PI_PACKAGE_DIR};
use bossagent_backend::storage::Db;
use bossagent_backend::tasks::sidecar::SidecarClient;
use tokio::net::TcpListener;
use tokio::task::spawn_blocking;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

fn init_tracing(logs_dir: &Path) -> tracing_appender::non_blocking::WorkerGuard {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,bossagent_backend=debug,axum=info"));
    let file_appender = tracing_appender::rolling::RollingFileAppender::builder()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("app")
        .filename_suffix("log")
        .max_log_files(14)
        .build(logs_dir)
        .expect("create log directory");
    let (writer, guard) = tracing_appender::non_blocking(file_appender);
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_writer(writer).with_ansi(false))
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .init();
    guard
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cfg = EnvConfig::from_env().context("读取环境变量")?;
    let paths = Paths::from_config(&cfg);
    paths
        .ensure_dirs()
        .with_context(|| format!("创建目录失败：{}", paths.home.display()))?;
    let log_guard = init_tracing(&paths.logs);

    let pid_file = bossagent_backend::pid_file::PidFile::acquire(&paths.home).context("单实例检查失败")?;
    if cfg.runtime_token.is_none() {
        tracing::warn!("BOSSAGENT_RUNTIME_TOKEN 未设置：REST 令牌校验已跳过（仅限手工调试）");
    }

    let db = Db::open(&paths.db).context("打开数据库")?;
    let audit = AuditService::new(db.clone(), &paths.logs).context("初始化审计")?;

    let pi_package_dir = db
        .with_conn(|c| SettingsRepo::get(c, KEY_PI_PACKAGE_DIR))
        .await
        .ok()
        .flatten();
    let chromedriver_path = db
        .with_conn(|c| SettingsRepo::get(c, KEY_CHROMEDRIVER_PATH))
        .await
        .ok()
        .flatten();
    let detect_home = paths.home.clone();
    let detect_resources = paths.resource_dir.clone();
    let env_report = spawn_blocking(move || detect(pi_package_dir.as_deref(), chromedriver_path.as_deref(), &detect_home, &detect_resources))
        .await
        .context("环境检测任务失败")?;
    for hint in env_report.hints() {
        tracing::warn!(target: "bossagent_backend::env", "{hint}");
    }

    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], cfg.port)))
        .await
        .context("绑定 127.0.0.1 失败")?;
    let actual_port = listener
        .local_addr()
        .context("读取监听端口")?
        .port();
    let (shutdown, shutdown_rx) = Shutdown::channel();
    // 采集 sidecar 常驻（安装包里是随包 worker.exe，开发态是 python worker.py）；缺失不阻断服务，health 报 sidecar.running=false
    let sidecar = match SidecarClient::start_for(&paths, &env_report.python).await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "python sidecar not started");
            SidecarClient::detached()
        }
    };
    // ChromeDriver 由本应用启停（ARCH §9.7）；路径 / 日志 / pid 文件都在 `<HOME>` 下
    let home = paths.home.clone();
    let mut state = AppState::new(
        cfg,
        paths,
        db,
        audit,
        env_report,
        actual_port,
        shutdown,
        sidecar,
        std::sync::Arc::new(bossagent_backend::browser::driver::DriverManager::new(
            home,
            std::sync::Arc::new(bossagent_backend::browser::driver::SystemOps),
        )),
    );
    tracing::info!(port = actual_port, home = %state.paths.home.display(), "BossAgent backend listening");

    // 启动对账（ARCH §12.5）：上次进程遗留的 queued / running / stopping 判为 failed(TASK_ORPHANED)，不自动续跑
    match bossagent_backend::tasks::service::reconcile_orphans(&state).await {
        Ok(orphans) if !orphans.is_empty() => {
            let ids: Vec<i64> = orphans.iter().map(|t| t.id).collect();
            tracing::warn!(ids = ?ids, "orphan tasks from previous run marked failed")
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "orphan task reconcile failed"),
    }
    // 平台写熔断：从设置读回上次进程留下的打开状态（重启不自动解除，ARCH §8.4）；读不回则保持全部关闭并记日志
    match bossagent_backend::zhipin::breaker::CircuitBreaker::load(&state.db).await {
        Ok(breaker) => state.breaker = std::sync::Arc::new(breaker),
        Err(e) => tracing::error!(error = %e, "breaker state could not be loaded; all scopes start closed"),
    }
    // 平台写尝试对账（ARCH §10.7）：遗留的 reserved → released，attempted → 待核对（不自动续跑）
    match bossagent_backend::messaging::reconcile::startup(&state).await {
        Ok(count) if count > 0 => tracing::warn!(count, "platform write attempts from previous run reconciled"),
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "platform write attempt reconcile failed"),
    }
    // 遗留 Chrome（上次进程被强杀）：按命令行归属（--user-data-dir=<HOME>/projects/…）识别并关闭（§4.4 规则 5）
    let legacy = bossagent_backend::browser::cdp::reconcile_startup(&state).await;
    if !legacy.is_empty() {
        let pids: Vec<u32> = legacy.iter().map(|c| c.pid).collect();
        tracing::warn!(pids = ?pids, "legacy chrome instances from previous run closed");
    }
    // 遗留的 chromedriver（上次进程被强杀）：只结束镜像名核对无误的 pid；随后尽力预启动（失败只记日志，health 标红）
    if let Some(pid) = state.driver.reconcile_startup(&state.audit).await {
        tracing::warn!(pid, "legacy chromedriver from previous run closed");
    }
    let driver_settings = bossagent_backend::browser::driver::settings(&state).await;
    if let Err(e) = state.driver.ensure_started(&driver_settings).await {
        tracing::warn!(error = %e, "chromedriver not started at startup; page channel unavailable until it is");
    }

    // 启动即为当前方向拉起 Pi（无方向 → Idle；失败 → Crashed 状态经 pi.state 广播，不阻断服务）
    bossagent_backend::agent::PiManager::spawn_start(&state);

    let app = api::build_router(state.clone());
    // 过期票据清理（ARCH §8.5：每 60 s，审计）
    let sweep = tokio::spawn(bossagent_backend::mcp::run_expiry_sweep(
        state.clone(),
        shutdown_rx.clone(),
    ));
    // 运行到关闭信号，再按顺序收尾（先停 Pi / sidecar，再等服务器排空：`shutdown` 模块说明）
    let stopped = bossagent_backend::shutdown::run(listener, app, state, &pid_file).await;
    sweep.abort();
    drop(log_guard); // 刷出非阻塞日志缓冲
    stopped
}
