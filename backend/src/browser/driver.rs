//! ChromeDriver 进程管理（ARCH §9.7；ADR-022）：应用拥有 chromedriver.exe 的启停。
//!
//! - 路径：设置 `chromedriver.path` → `<HOME>/driver/chromedriver.exe` → PATH（`where chromedriver`）；
//! - 启动：`chromedriver.exe --port=<chromedriver.port|9515> --allowed-ips=127.0.0.1`，stdout / stderr 追加到
//!   `<HOME>/logs/chromedriver.log`，子进程环境只保留白名单（绝不传运行令牌）；`GET /status` 就绪 ≤ 10 s；
//! - 启动对账：上次进程遗留的 `<HOME>/chromedriver.pid` → 核对镜像名后结束（只结束 chromedriver.exe）；
//! - 退出：结束本进程拉起的 chromedriver（`taskkill /t /f`）；端口上已有可用的外部 chromedriver 则直接沿用、不接管；
//! - 进程操作经 [`DriverOps`] 抽象：测试用假实现，绝不拉起真实进程。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::json;

use super::webdriver::{DriverError, DriverStatus, WebDriver};
use crate::agent::pi_proc::ENV_WHITELIST;
use crate::audit::AuditService;
use crate::error::{AppError, ErrorCode};
use crate::process;
use crate::state::AppState;
use crate::storage::repos::settings::{KEY_CHROMEDRIVER_PATH, KEY_CHROMEDRIVER_PORT, SettingsRepo};

/// `chromedriver.port` 未设置或非法时的端口。
pub const DEFAULT_DRIVER_PORT: u16 = 9515;
/// 进程镜像名（小写，与 [`process::image_name`] 的口径一致）。
pub const DRIVER_IMAGE: &str = "chromedriver.exe";
/// `<HOME>` 下存放 chromedriver 的目录。
pub const DRIVER_DIR: &str = "driver";
/// `<HOME>/chromedriver.pid`：本进程拉起的 chromedriver 的 pid。
pub const PID_FILE: &str = "chromedriver.pid";
/// chromedriver 的 stdout / stderr 日志（相对 `<HOME>`）。
pub const LOG_FILE: &str = "logs/chromedriver.log";
pub const AUDIT_CLEANUP: &str = "chromedriver.cleanup";
/// `GET /status` 就绪等待上限。
const READY_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const KILL_WAIT: Duration = Duration::from_secs(3);

/// chromedriver 路径的来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverSource {
    Settings,
    Home,
    PathEnv,
}

/// 定位 chromedriver：设置 `chromedriver.path`（文件不存在即报错）→ `<HOME>/driver/chromedriver.exe` → PATH。
pub fn resolve_path(home: &Path, settings_path: Option<&str>) -> Result<(PathBuf, DriverSource), String> {
    resolve_path_with(home, settings_path, find_on_path)
}

/// [`resolve_path`] 的可注入版本（测试不查 PATH）。
fn resolve_path_with(
    home: &Path,
    settings_path: Option<&str>,
    on_path: impl FnOnce() -> Option<PathBuf>,
) -> Result<(PathBuf, DriverSource), String> {
    if let Some(setting) = settings_path.map(str::trim).filter(|s| !s.is_empty()) {
        let path = PathBuf::from(setting);
        return if path.is_file() {
            Ok((path, DriverSource::Settings))
        } else {
            Err(format!("设置项 chromedriver.path 指向的文件不存在：{setting}"))
        };
    }
    let bundled = home.join(DRIVER_DIR).join(DRIVER_IMAGE);
    if bundled.is_file() {
        return Ok((bundled, DriverSource::Home));
    }
    if let Some(path) = on_path() {
        return Ok((path, DriverSource::PathEnv));
    }
    Err(format!(
        "未找到 {DRIVER_IMAGE}：请下载与 Chrome 大版本一致的 Chrome for Testing 版本，放到 {} 或加入 PATH",
        home.join(DRIVER_DIR).display()
    ))
}

/// PATH 上的 chromedriver（`where chromedriver`，取第一个存在的文件）。
fn find_on_path() -> Option<PathBuf> {
    let text = process::run_text(process::hidden("where").arg("chromedriver"), Duration::from_secs(5))?;
    text.lines().map(str::trim).find(|line| !line.is_empty() && Path::new(line).is_file()).map(PathBuf::from)
}

/// `chromedriver --version` 的输出（`ChromeDriver 130.0.6723.70 (abc) (64-bit)`）里取版本号。
pub fn parse_driver_version(output: &str) -> Option<String> {
    let token = output.split("ChromeDriver").nth(1)?.split_whitespace().next()?;
    let version = token.trim_matches(',');
    four_parts(version).then(|| version.to_owned())
}

/// 版本号的大版本（`130.0.6723.70` → `130`）。
pub fn major_of(version: &str) -> Option<u32> {
    version.trim().trim_start_matches('v').split('.').next()?.parse().ok()
}

fn four_parts(version: &str) -> bool {
    let mut parts = version.split('.');
    (0..4).all(|_| parts.next().is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())))
        && parts.next().is_none()
}

/// 一次 chromedriver 启动。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverCommand {
    pub path: PathBuf,
    pub args: Vec<String>,
    pub log: PathBuf,
}

impl DriverCommand {
    /// `--port=<port> --allowed-ips=127.0.0.1`；stdout / stderr 追加到 `log`。
    pub fn new(path: &Path, port: u16, log: PathBuf) -> Self {
        Self { path: path.to_owned(), args: vec![format!("--port={port}"), "--allowed-ips=127.0.0.1".to_owned()], log }
    }
}

/// chromedriver 进程操作抽象：生产实现 [`SystemOps`]，测试用假实现，绝不拉起真实进程。
pub trait DriverOps: Send + Sync {
    /// 启动 chromedriver，返回 pid。
    fn spawn(&self, command: DriverCommand) -> BoxFuture<'_, Result<u32, String>>;

    /// 结束进程树；`true` 表示结束命令执行成功。
    fn kill(&self, pid: u32) -> BoxFuture<'_, bool>;

    /// pid 对应的镜像名（小写、带扩展名）；进程不存在为 `Ok(None)`，查询失败必须返回 `Err`，不得混淆。
    fn image_name(&self, pid: u32) -> BoxFuture<'_, Result<Option<String>, String>>;

    /// 探测 `base` 上的 chromedriver。
    fn status(&self, base: &str) -> BoxFuture<'_, Result<DriverStatus, DriverError>>;
}

/// 生产实现：真实进程 + WebDriver `/status`。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemOps;

impl DriverOps for SystemOps {
    fn spawn(&self, command: DriverCommand) -> BoxFuture<'_, Result<u32, String>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let log = &command.log;
                if let Some(parent) = log.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| format!("创建日志目录失败：{e}"))?;
                }
                let file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(log)
                    .map_err(|e| format!("打开 chromedriver 日志失败：{e}"))?;
                let mut cmd = process::hidden(&command.path.display().to_string());
                cmd.args(&command.args)
                    .stdin(Stdio::null())
                    .stdout(file.try_clone().map_err(|e| e.to_string())?)
                    .stderr(file)
                    // 子进程环境只保留白名单：运行令牌等绝不外传
                    .env_clear();
                for key in ENV_WHITELIST {
                    if let Some(value) = std::env::var_os(key) {
                        cmd.env(key, value);
                    }
                }
                let child = cmd.spawn().map_err(|e| format!("启动 {} 失败：{e}", command.path.display()))?;
                Ok(child.id())
            })
            .await
            .map_err(|e| e.to_string())?
        })
    }

    fn kill(&self, pid: u32) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || process::taskkill(pid, true, true)).await.unwrap_or(false)
        })
    }

    fn image_name(&self, pid: u32) -> BoxFuture<'_, Result<Option<String>, String>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || process::query_image_name(pid)).await.map_err(|e| format!("进程查询任务失败：{e}"))?
        })
    }

    fn status(&self, base: &str) -> BoxFuture<'_, Result<DriverStatus, DriverError>> {
        let base = base.to_owned();
        Box::pin(async move { WebDriver::new(&base)?.status().await })
    }
}

/// 设置项 `chromedriver.port` / `chromedriver.path` 的有效值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverSettings {
    pub port: u16,
    pub path: Option<String>,
}

/// 读取设置：端口不在 1024–65535 → 默认 [`DEFAULT_DRIVER_PORT`]；路径去空白，空串即自动检测。
pub async fn settings(state: &AppState) -> DriverSettings {
    let port = state
        .db
        .with_conn(|c| SettingsRepo::get(c, KEY_CHROMEDRIVER_PORT))
        .await
        .ok()
        .flatten()
        .and_then(|value| value.trim().parse::<u16>().ok())
        .filter(|port| (1024..=65535).contains(port))
        .unwrap_or(DEFAULT_DRIVER_PORT);
    let path = state
        .db
        .with_conn(|c| SettingsRepo::get(c, KEY_CHROMEDRIVER_PATH))
        .await
        .ok()
        .flatten()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    DriverSettings { port, path }
}

/// 已可用的 chromedriver。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    /// 本进程拉起的 pid；沿用端口上已有的外部 chromedriver 时为 `None`。
    pub pid: Option<u32>,
    pub port: u16,
    pub base: String,
    pub version: Option<String>,
    /// 是否由本进程拉起（决定退出时是否结束它）。
    pub owned: bool,
}

/// `GET /api/health` 的 `chromedriver` 段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DriverHealth {
    pub running: bool,
    pub pid: Option<u32>,
    pub port: Option<u16>,
    pub version: Option<String>,
    pub owned: bool,
    /// 最近一次启动失败的原因。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StartLimits {
    pub ready_timeout: Duration,
    pub poll: Duration,
}

impl Default for StartLimits {
    fn default() -> Self {
        Self { ready_timeout: READY_TIMEOUT, poll: POLL_INTERVAL }
    }
}

#[derive(Default)]
struct Inner {
    running: Option<Running>,
    error: Option<String>,
}

/// chromedriver 进程管理器（单实例，随 [`AppState`] 共享）。
pub struct DriverManager {
    inner: tokio::sync::Mutex<Inner>,
    ops: Arc<dyn DriverOps>,
    home: PathBuf,
    limits: StartLimits,
}

impl DriverManager {
    pub fn new(home: PathBuf, ops: Arc<dyn DriverOps>) -> Self {
        Self { inner: tokio::sync::Mutex::new(Inner::default()), ops, home, limits: StartLimits::default() }
    }

    pub fn with_limits(mut self, limits: StartLimits) -> Self {
        self.limits = limits;
        self
    }

    /// 端口上已有可用的 chromedriver（测试注入 mock，或用户自行启动）：直接登记为可用，不接管其生命周期。
    pub fn external(base: &str) -> Self {
        Self::new(PathBuf::new(), Arc::new(SystemOps)).with_external(base)
    }

    pub fn with_external(self, base: &str) -> Self {
        debug_assert!(WebDriver::new(base).is_ok(), "外部 chromedriver 地址必须是回环 http 地址");
        let port =
            base.trim_end_matches('/').rsplit(':').next().and_then(|p| p.parse().ok()).unwrap_or(DEFAULT_DRIVER_PORT);
        self.with_running(Running {
            pid: None,
            port,
            base: base.trim_end_matches('/').to_owned(),
            version: None,
            owned: false,
        })
    }

    pub fn with_running(self, running: Running) -> Self {
        Self { inner: tokio::sync::Mutex::new(Inner { running: Some(running), error: None }), ..self }
    }

    /// 端口对应的 WebDriver 地址。
    pub fn base(port: u16) -> String {
        format!("http://127.0.0.1:{port}")
    }

    /// 保证 `settings.port` 上有可用的 chromedriver 并返回它。串行（同一时刻只会有一次启动）。
    pub async fn ensure_started(&self, settings: &DriverSettings) -> Result<Running, AppError> {
        let mut inner = self.inner.lock().await;
        self.ensure_started_inner(&mut inner, settings).await
    }

    async fn ensure_started_inner(&self, inner: &mut Inner, settings: &DriverSettings) -> Result<Running, AppError> {
        let unavailable = |inner: &mut Inner, message: String| {
            inner.error = Some(message.clone());
            AppError::new(ErrorCode::ChromedriverUnavailable, message)
        };
        // 已登记：端口变化时先处理旧实例；同端口沿用原有探活。
        if let Some(running) = inner.running.clone() {
            if running.port != settings.port {
                if running.owned {
                    if let Some(pid) = running.pid {
                        match self.alive(pid).await {
                            Ok(false) => {}
                            Err(error) => {
                                return Err(unavailable(
                                    inner,
                                    format!("无法切换到端口 {}：查询旧 ChromeDriver 进程 {pid} 失败：{error}", settings.port),
                                ));
                            }
                            Ok(true) => {
                                if !self.ops.kill(pid).await {
                                    return Err(unavailable(
                                        inner,
                                        format!("无法切换到端口 {}：结束旧 ChromeDriver 进程 {pid} 失败", settings.port),
                                    ));
                                }
                                let deadline = tokio::time::Instant::now() + KILL_WAIT;
                                loop {
                                    match self.alive(pid).await {
                                        Ok(false) => break,
                                        Ok(true) if tokio::time::Instant::now() < deadline => tokio::time::sleep(self.limits.poll).await,
                                        Ok(true) => {
                                            return Err(unavailable(
                                                inner,
                                                format!("无法切换到端口 {}：旧 ChromeDriver 进程 {pid} 仍在运行", settings.port),
                                            ));
                                        }
                                        Err(error) => {
                                            return Err(unavailable(
                                                inner,
                                                format!("无法切换到端口 {}：无法确认旧 ChromeDriver 进程 {pid} 已退出：{error}", settings.port),
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let _ = std::fs::remove_file(self.home.join(PID_FILE));
                }
                // 外部实例只解除登记，绝不结束其进程。
                inner.running = None;
            } else {
                // 本进程拉起的看进程是否还在；外部的重新探测 /status
                let probed = match running.pid {
                    Some(pid) => match self.alive(pid).await {
                        Ok(true) => Some(running.clone()),
                        Ok(false) => None,
                        Err(error) => {
                            return Err(unavailable(inner, format!("查询 ChromeDriver 进程 {pid} 失败：{error}")));
                        }
                    },
                    // 外部 chromedriver：重新探测 /status（顺带刷新版本号）
                    None => match self.ops.status(&running.base).await {
                        Ok(status) if status.ready => {
                            let refreshed = Running { version: status.version, ..running.clone() };
                            inner.running = Some(refreshed.clone());
                            Some(refreshed)
                        }
                        _ => None,
                    },
                };
                if let Some(running) = probed {
                    return Ok(running);
                }
                if running.owned {
                    let _ = std::fs::remove_file(self.home.join(PID_FILE));
                }
                inner.running = None;
            }
        }

        let port = settings.port;
        let base = Self::base(port);
        WebDriver::new(&base).map_err(|e| e.to_app_error())?;
        match self.ops.status(&base).await {
            // 端口上已有可用的 chromedriver（用户自行启动）：沿用，退出时不结束它
            Ok(status) if status.ready => {
                let running = Running { pid: None, port, base, version: status.version, owned: false };
                inner.running = Some(running.clone());
                inner.error = None;
                return Ok(running);
            }
            // 有监听但不是可用的 chromedriver：不去抢端口
            Ok(_) => {
                return Err(unavailable(
                    inner,
                    format!("端口 {port} 已被其他程序占用，且不是 ChromeDriver；请在设置中更换 chromedriver.port"),
                ));
            }
            Err(DriverError::NotDriver(message)) => {
                return Err(unavailable(
                    inner,
                    format!("端口 {port} 已被其他程序占用，且不是 ChromeDriver：{message}"),
                ));
            }
            // 连不上 / 超时：按未启动处理，下面拉起
            Err(DriverError::Unavailable(_) | DriverError::Timeout(_)) => {}
            Err(e) => tracing::warn!(error = %e, "chromedriver status probe failed before start; spawning anyway"),
        }

        let home = self.home.clone();
        let (path, _source) = {
            let settings_path = settings.path.clone();
            tokio::task::spawn_blocking(move || resolve_path(&home, settings_path.as_deref()))
                .await
                .map_err(|e| AppError::internal(format!("ChromeDriver 路径检测任务失败：{e}")))?
                .map_err(|message| unavailable(&mut *inner, message))?
        };
        let log = self.home.join(LOG_FILE);
        let pid = self
            .ops
            .spawn(DriverCommand::new(&path, port, log.clone()))
            .await
            .map_err(|message| unavailable(inner, message))?;
        let deadline = tokio::time::Instant::now() + self.limits.ready_timeout;
        loop {
            if let Ok(status) = self.ops.status(&base).await
                && status.ready
            {
                let _ = std::fs::write(self.home.join(PID_FILE), pid.to_string());
                let running = Running { pid: Some(pid), port, base, version: status.version, owned: true };
                inner.running = Some(running.clone());
                inner.error = None;
                tracing::info!(pid, port, version = ?running.version, "chromedriver started");
                return Ok(running);
            }
            match self.alive(pid).await {
                Ok(true) => {}
                Ok(false) => return Err(unavailable(inner, format!("ChromeDriver 启动后即退出，详见 {}", log.display()))),
                Err(error) => {
                    if !self.ops.kill(pid).await {
                        tracing::warn!(pid, "chromedriver process query failed and cleanup taskkill failed");
                    }
                    return Err(unavailable(inner, format!("查询新启动的 ChromeDriver 进程 {pid} 失败：{error}")));
                }
            }
            if tokio::time::Instant::now() >= deadline {
                if !self.ops.kill(pid).await {
                    tracing::warn!(pid, "chromedriver not ready and taskkill failed");
                }
                return Err(unavailable(
                    inner,
                    format!(
                        "ChromeDriver 启动后 {} s 内未就绪，详见 {}",
                        self.limits.ready_timeout.as_secs(),
                        log.display()
                    ),
                ));
            }
            tokio::time::sleep(self.limits.poll).await;
        }
    }

    async fn alive(&self, pid: u32) -> Result<bool, String> {
        Ok(self.ops.image_name(pid).await?.is_some_and(|image| image.eq_ignore_ascii_case(DRIVER_IMAGE)))
    }

    /// 启动对账：上次进程遗留的 pid 文件 → 核对镜像名是 chromedriver.exe 才结束（ARCH §12.5）；pid 文件总是移除。
    /// 返回被结束的 pid。
    pub async fn reconcile_startup(&self, audit: &AuditService) -> Option<u32> {
        let path = self.home.join(PID_FILE);
        let text = std::fs::read_to_string(&path).ok()?;
        let _ = std::fs::remove_file(&path);
        let pid = text.trim().parse::<u32>().ok()?;
        let result = self.kill_stale(pid).await;
        let (status, killed, error) = match &result {
            Ok(killed) => ("ok", *killed, None),
            Err(message) => ("error", false, Some(message.clone())),
        };
        audit
            .record(
                AUDIT_CLEANUP,
                None,
                None,
                None,
                status,
                json!({ "pid": pid, "source": "startup", "killed": killed, "error": error }),
            )
            .await
            .ok();
        result.ok().filter(|killed| *killed).map(|_| pid)
    }

    /// 结束遗留的 chromedriver：进程已不在 → `Ok(false)`；是别的程序 → `Err`（不动它）。
    async fn kill_stale(&self, pid: u32) -> Result<bool, String> {
        let Some(image) = self.ops.image_name(pid).await? else {
            return Ok(false);
        };
        if !image.eq_ignore_ascii_case(DRIVER_IMAGE) {
            return Err(format!("pid {pid} 现在是 {image}，不是 {DRIVER_IMAGE}，未结束"));
        }
        Ok(self.ops.kill(pid).await)
    }

    /// 退出：结束本进程拉起的 chromedriver（外部沿用的不动）并移除 pid 文件。返回被结束的 pid。
    pub async fn shutdown(&self) -> Option<u32> {
        let mut inner = self.inner.lock().await;
        let running = inner.running.take()?;
        if !running.owned {
            return None;
        }
        let _ = std::fs::remove_file(self.home.join(PID_FILE));
        let pid = running.pid?;
        if !self.ops.kill(pid).await {
            tracing::warn!(pid, "chromedriver taskkill failed");
            return None;
        }
        let deadline = tokio::time::Instant::now() + KILL_WAIT;
        while matches!(self.alive(pid).await, Ok(true)) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(self.limits.poll).await;
        }
        tracing::info!(pid, "chromedriver stopped");
        Some(pid)
    }

    pub async fn health(&self) -> DriverHealth {
        let inner = self.inner.lock().await;
        match &inner.running {
            Some(running) => DriverHealth {
                running: true,
                pid: running.pid,
                port: Some(running.port),
                version: running.version.clone(),
                owned: running.owned,
                error: None,
            },
            None => DriverHealth {
                running: false,
                pid: None,
                port: None,
                version: None,
                owned: false,
                error: inner.error.clone(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;

    /// 假 chromedriver 的剧本与记录；绝不拉起真实进程。
    struct FakeState {
        commands: Vec<DriverCommand>,
        killed: Vec<u32>,
        /// `true`：结束命令失败，且假进程保持存活。
        kill_fails: bool,
        /// `true`：镜像名查询失败；进程仍保留在 `images` 中。
        image_query_fails: bool,
        /// 仍「存活」的 pid → 镜像名（kill 后移除）。
        images: HashMap<u32, String>,
        next_pid: u32,
        statuses: usize,
        /// `Some(n)`：第 n 次探测起回 ready（且端口上有「进程」时）；`None`：拉起后永不就绪。
        ready_after: Option<usize>,
        /// 端口上已有外部 chromedriver（不依赖 spawn）。
        external_ready: bool,
        /// 非空：端口已被非 chromedriver 的程序占用。
        occupied: Option<String>,
    }

    impl Default for FakeState {
        fn default() -> Self {
            Self {
                commands: Vec::new(),
                killed: Vec::new(),
                kill_fails: false,
                image_query_fails: false,
                images: HashMap::new(),
                next_pid: 0,
                statuses: 0,
                ready_after: Some(0),
                external_ready: false,
                occupied: None,
            }
        }
    }

    #[derive(Default)]
    struct FakeOps(Mutex<FakeState>);

    impl DriverOps for FakeOps {
        fn spawn(&self, command: DriverCommand) -> BoxFuture<'_, Result<u32, String>> {
            Box::pin(async move {
                let mut state = self.0.lock().unwrap();
                state.commands.push(command);
                let pid = 4242 + state.next_pid;
                state.next_pid += 1;
                state.images.insert(pid, DRIVER_IMAGE.to_owned());
                Ok(pid)
            })
        }

        fn kill(&self, pid: u32) -> BoxFuture<'_, bool> {
            Box::pin(async move {
                let mut state = self.0.lock().unwrap();
                state.killed.push(pid);
                if state.kill_fails {
                    return false;
                }
                state.images.remove(&pid).is_some()
            })
        }

        fn image_name(&self, pid: u32) -> BoxFuture<'_, Result<Option<String>, String>> {
            Box::pin(async move {
                let state = self.0.lock().unwrap();
                if state.image_query_fails {
                    return Err("模拟 tasklist 查询失败".to_owned());
                }
                Ok(state.images.get(&pid).cloned())
            })
        }

        fn status(&self, _base: &str) -> BoxFuture<'_, Result<DriverStatus, DriverError>> {
            Box::pin(async move {
                let mut state = self.0.lock().unwrap();
                if let Some(message) = &state.occupied {
                    return Err(DriverError::NotDriver(message.clone()));
                }
                // 端口上没有 chromedriver 在监听（只认假 chromedriver，别的「进程」如 chrome.exe 不算）：
                // 如同真实场景，连接拒绝（而不是回 ready=false 被当成端口被占）
                let listening = state.external_ready || state.images.values().any(|image| image == DRIVER_IMAGE);
                if !listening {
                    return Err(DriverError::Unavailable("connection refused".to_owned()));
                }
                state.statuses += 1;
                let ready = state.external_ready || state.ready_after.is_some_and(|n| state.statuses > n);
                Ok(DriverStatus { ready, version: Some("130.0.6723.70".to_owned()) })
            })
        }
    }

    fn fast() -> StartLimits {
        StartLimits { ready_timeout: Duration::from_millis(400), poll: Duration::from_millis(20) }
    }

    /// 带 chromedriver 文件的临时 `<HOME>` + 默认设置。
    fn home_with_driver() -> (tempfile::TempDir, DriverSettings) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(DRIVER_DIR)).unwrap();
        std::fs::write(dir.path().join(DRIVER_DIR).join(DRIVER_IMAGE), b"").unwrap();
        (dir, DriverSettings { port: 9515, path: None })
    }

    fn fake(ops: &Arc<FakeOps>) -> std::sync::MutexGuard<'_, FakeState> {
        ops.0.lock().unwrap()
    }

    #[test]
    fn resolve_path_prefers_settings_then_home_then_path() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("custom.exe");
        std::fs::write(&settings_path, b"").unwrap();

        // 设置项优先；空白视同未设置
        let (path, source) =
            resolve_path_with(dir.path(), Some(settings_path.to_string_lossy().as_ref()), || None).unwrap();
        assert_eq!((path, source), (settings_path.clone(), DriverSource::Settings));

        // 其次 <HOME>/driver/chromedriver.exe
        std::fs::create_dir_all(dir.path().join(DRIVER_DIR)).unwrap();
        std::fs::write(dir.path().join(DRIVER_DIR).join(DRIVER_IMAGE), b"").unwrap();
        let (path, source) = resolve_path_with(dir.path(), Some("  "), || None).unwrap();
        assert_eq!((path.clone(), source), (dir.path().join(DRIVER_DIR).join(DRIVER_IMAGE), DriverSource::Home));

        // 最后 PATH
        std::fs::remove_file(path).unwrap();
        let on_path = || Some(PathBuf::from(r"C:\tools\chromedriver.exe"));
        let (path, source) = resolve_path_with(dir.path(), None, on_path).unwrap();
        assert_eq!((path, source), (PathBuf::from(r"C:\tools\chromedriver.exe"), DriverSource::PathEnv));

        // 都没有 → 指引；设置项指向不存在的文件 → 报错而不是悄悄回退
        let error = resolve_path_with(dir.path(), None, || None).unwrap_err();
        assert!(error.contains("Chrome for Testing"), "{error}");
        let error = resolve_path_with(dir.path(), Some(r"C:\nowhere\chromedriver.exe"), || None).unwrap_err();
        assert!(error.contains("chromedriver.path"), "{error}");
    }

    #[test]
    fn driver_version_and_major_are_parsed() {
        assert_eq!(
            parse_driver_version("ChromeDriver 130.0.6723.70 (abc123) (64-bit)\r\n").as_deref(),
            Some("130.0.6723.70")
        );
        assert_eq!(parse_driver_version("W3C\nChromeDriver 131.0.6778.204\n").as_deref(), Some("131.0.6778.204"));
        assert!(parse_driver_version("ChromeDriver 130.0.6723 (abc)").is_none());
        assert!(parse_driver_version("ChromeDriver 130.0.6723.69.1").is_none());
        assert!(parse_driver_version("nothing here").is_none());
        assert_eq!(major_of("130.0.6723.70"), Some(130));
        assert_eq!(major_of("v131.0"), Some(131));
        assert_eq!(major_of("x"), None);
    }

    #[tokio::test]
    async fn ensure_started_spawns_waits_for_ready_and_writes_pid_file() {
        let (dir, settings) = home_with_driver();
        let ops = Arc::new(FakeOps::default());
        fake(&ops).ready_after = Some(2);
        let manager = DriverManager::new(dir.path().to_path_buf(), ops.clone()).with_limits(fast());

        let running = manager.ensure_started(&settings).await.unwrap();
        let expected = Running {
            pid: Some(4242),
            port: 9515,
            base: "http://127.0.0.1:9515".to_owned(),
            version: Some("130.0.6723.70".to_owned()),
            owned: true,
        };
        assert_eq!(running, expected);
        assert_eq!(std::fs::read_to_string(dir.path().join(PID_FILE)).unwrap(), "4242");
        {
            let state = fake(&ops);
            assert_eq!(state.commands.len(), 1);
            assert_eq!(state.commands[0].args, ["--port=9515", "--allowed-ips=127.0.0.1"]);
            assert_eq!(state.commands[0].path, dir.path().join(DRIVER_DIR).join(DRIVER_IMAGE));
            assert_eq!(state.commands[0].log, dir.path().join(LOG_FILE));
            assert!(state.statuses >= 3, "应等到第 3 次探测就绪：{}", state.statuses);
        }
        assert_eq!(
            manager.health().await,
            DriverHealth {
                running: true,
                pid: Some(4242),
                port: Some(9515),
                version: Some("130.0.6723.70".to_owned()),
                owned: true,
                error: None
            }
        );

        // 再次调用：进程还在 → 复用，不重复启动
        assert_eq!(manager.ensure_started(&settings).await.unwrap(), expected);
        assert_eq!(fake(&ops).commands.len(), 1);

        // 进程没了（被用户结束）→ 重新拉起
        fake(&ops).images.clear();
        let restarted = manager.ensure_started(&settings).await.unwrap();
        assert_eq!(restarted.pid, Some(4243));
        assert_eq!(std::fs::read_to_string(dir.path().join(PID_FILE)).unwrap(), "4243");
        assert_eq!(fake(&ops).commands.len(), 2);
    }

    #[tokio::test]
    async fn ensure_started_port_change_restarts_owned_driver() {
        let (dir, mut settings) = home_with_driver();
        let ops = Arc::new(FakeOps::default());
        let manager = DriverManager::new(dir.path().to_path_buf(), ops.clone()).with_limits(fast());
        let original = manager.ensure_started(&settings).await.unwrap();

        settings.port = 9517;
        let switched = manager.ensure_started(&settings).await.unwrap();
        assert_eq!(switched.pid, Some(4243));
        assert_eq!((switched.port, switched.base.as_str(), switched.owned), (9517, "http://127.0.0.1:9517", true));
        assert_eq!(std::fs::read_to_string(dir.path().join(PID_FILE)).unwrap(), "4243");
        let state = fake(&ops);
        assert_eq!(state.killed, [original.pid.unwrap()]);
        assert_eq!(state.commands.len(), 2);
        assert_eq!(state.commands[1].args, ["--port=9517", "--allowed-ips=127.0.0.1"]);
        assert!(!state.images.contains_key(&original.pid.unwrap()));
        assert!(state.images.contains_key(&switched.pid.unwrap()));
    }

    #[tokio::test]
    async fn ensure_started_port_change_never_kills_external_driver() {
        let (dir, mut settings) = home_with_driver();
        let ops = Arc::new(FakeOps::default());
        fake(&ops).external_ready = true;
        let manager = DriverManager::new(dir.path().to_path_buf(), ops.clone()).with_limits(fast());
        let original = manager.ensure_started(&settings).await.unwrap();
        assert!(!original.owned);

        settings.port = 9517;
        let switched = manager.ensure_started(&settings).await.unwrap();
        assert_eq!((switched.pid, switched.port, switched.owned), (None, 9517, false));
        let state = fake(&ops);
        assert!(state.killed.is_empty());
        assert!(state.commands.is_empty());
        assert!(!dir.path().join(PID_FILE).exists());
    }

    #[tokio::test]
    async fn ensure_started_port_change_preserves_owned_driver_when_kill_fails() {
        let (dir, mut settings) = home_with_driver();
        let ops = Arc::new(FakeOps::default());
        let manager = DriverManager::new(dir.path().to_path_buf(), ops.clone()).with_limits(fast());
        let original = manager.ensure_started(&settings).await.unwrap();
        fake(&ops).kill_fails = true;

        settings.port = 9517;
        let err = manager.ensure_started(&settings).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::ChromedriverUnavailable);
        assert!(err.message.contains("结束旧 ChromeDriver"), "{}", err.message);
        assert!(manager.health().await.running);
        assert_eq!(manager.health().await.port, Some(original.port));
        assert_eq!(manager.health().await.pid, original.pid);
        assert_eq!(std::fs::read_to_string(dir.path().join(PID_FILE)).unwrap(), "4242");
        let state = fake(&ops);
        assert_eq!(state.killed, [original.pid.unwrap()]);
        assert_eq!(state.commands.len(), 1, "旧实例未结束时不得启动新实例");
        assert!(state.images.contains_key(&original.pid.unwrap()));
    }

    #[tokio::test]
    async fn ensure_started_port_change_preserves_owned_driver_when_process_query_fails() {
        let (dir, mut settings) = home_with_driver();
        let ops = Arc::new(FakeOps::default());
        let manager = DriverManager::new(dir.path().to_path_buf(), ops.clone()).with_limits(fast());
        let original = manager.ensure_started(&settings).await.unwrap();
        fake(&ops).image_query_fails = true;

        settings.port = 9517;
        let err = manager.ensure_started(&settings).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::ChromedriverUnavailable);
        assert!(err.message.contains("查询旧 ChromeDriver 进程"), "{}", err.message);
        assert_eq!(manager.health().await.pid, original.pid);
        assert_eq!(manager.health().await.port, Some(original.port));
        assert_eq!(std::fs::read_to_string(dir.path().join(PID_FILE)).unwrap(), "4242");
        let state = fake(&ops);
        assert!(state.killed.is_empty(), "查询状态未知时不得盲目结束或丢弃进程");
        assert_eq!(state.commands.len(), 1, "查询失败时不得启动新实例");
        assert!(state.images.contains_key(&original.pid.unwrap()));
    }

    #[tokio::test]
    async fn ensure_started_same_port_reuses_live_owned_driver() {
        let (dir, settings) = home_with_driver();
        let ops = Arc::new(FakeOps::default());
        let manager = DriverManager::new(dir.path().to_path_buf(), ops.clone()).with_limits(fast());
        let original = manager.ensure_started(&settings).await.unwrap();

        let reused = manager.ensure_started(&settings).await.unwrap();
        assert_eq!(reused, original);
        assert_eq!(std::fs::read_to_string(dir.path().join(PID_FILE)).unwrap(), "4242");
        let state = fake(&ops);
        assert!(state.killed.is_empty());
        assert_eq!(state.commands.len(), 1);
    }

    #[tokio::test]
    async fn ensure_started_kills_driver_that_never_becomes_ready() {
        let (dir, settings) = home_with_driver();
        let ops = Arc::new(FakeOps::default());
        fake(&ops).ready_after = None;
        let manager = DriverManager::new(dir.path().to_path_buf(), ops.clone()).with_limits(fast());

        let err = manager.ensure_started(&settings).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::ChromedriverUnavailable);
        assert!(err.message.contains("未就绪"), "{}", err.message);
        assert_eq!(fake(&ops).killed, [4242]);
        assert!(!dir.path().join(PID_FILE).exists());
        let health = manager.health().await;
        assert!(!health.running && health.error.as_deref().is_some_and(|e| e.contains("未就绪")));

        // 没有 chromedriver 可执行文件：同样不可用，且不启动任何进程
        let ops2 = Arc::new(FakeOps::default());
        let missing =
            DriverManager::new(tempfile::tempdir().unwrap().path().to_path_buf(), ops2.clone()).with_limits(fast());
        let err = missing
            .ensure_started(&DriverSettings { port: 9515, path: Some(r"C:\nowhere\chromedriver.exe".to_owned()) })
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ChromedriverUnavailable);
        assert!(err.message.contains("chromedriver.path"), "{}", err.message);
        assert!(fake(&ops2).commands.is_empty());
    }

    #[tokio::test]
    async fn ensure_started_adopts_external_driver_and_refuses_foreign_listener() {
        let (dir, settings) = home_with_driver();
        let ops = Arc::new(FakeOps::default());
        // 端口上已有就绪的外部 chromedriver：沿用，不启动、退出不结束
        fake(&ops).external_ready = true;
        let manager = DriverManager::new(dir.path().to_path_buf(), ops.clone()).with_limits(fast());
        let running = manager.ensure_started(&settings).await.unwrap();
        assert_eq!((running.pid, running.owned, running.version.as_deref()), (None, false, Some("130.0.6723.70")));
        assert!(fake(&ops).commands.is_empty());
        assert!(!dir.path().join(PID_FILE).exists());
        assert!(manager.shutdown().await.is_none());
        assert!(!manager.health().await.running);

        // 端口被别的程序占着：报错，不去抢
        let ops2 = Arc::new(FakeOps::default());
        fake(&ops2).occupied = Some("响应不是 WebDriver JSON".to_owned());
        let manager =
            DriverManager::new(tempfile::tempdir().unwrap().path().to_path_buf(), ops2.clone()).with_limits(fast());
        let err = manager.ensure_started(&settings).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::ChromedriverUnavailable);
        assert!(err.message.contains("不是 ChromeDriver"), "{}", err.message);
        assert!(fake(&ops2).commands.is_empty());
        assert_eq!(manager.health().await.error.as_deref(), Some(err.message.as_str()));

        // 测试注入：直接登记外部地址
        let external = DriverManager::external("http://127.0.0.1:9517/");
        assert_eq!(
            external.health().await,
            DriverHealth { running: true, pid: None, port: Some(9517), version: None, owned: false, error: None }
        );
    }

    #[tokio::test]
    async fn reconcile_and_shutdown_kill_only_owned_chromedriver() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let db = crate::storage::Db::open(&home.join("bossagent.db")).unwrap();
        let audit = AuditService::new(db, &home.join("logs")).unwrap();
        std::fs::create_dir_all(home.join(DRIVER_DIR)).unwrap();
        std::fs::write(home.join(DRIVER_DIR).join(DRIVER_IMAGE), b"").unwrap();
        let ops = Arc::new(FakeOps::default());
        let manager = DriverManager::new(home.clone(), ops.clone()).with_limits(fast());

        // 没有 pid 文件：什么都不做
        assert_eq!(manager.reconcile_startup(&audit).await, None);

        // 遗留的 chromedriver pid → 结束；pid 文件总是移除
        std::fs::write(home.join(PID_FILE), "777").unwrap();
        fake(&ops).images.insert(777, DRIVER_IMAGE.to_owned());
        assert_eq!(manager.reconcile_startup(&audit).await, Some(777));
        assert_eq!(fake(&ops).killed, [777]);
        assert!(!home.join(PID_FILE).exists());

        // pid 现在是别的程序（比如用户的 Chrome）→ 不结束
        std::fs::write(home.join(PID_FILE), "888").unwrap();
        fake(&ops).images.insert(888, "chrome.exe".to_owned());
        assert_eq!(manager.reconcile_startup(&audit).await, None);
        assert!(!fake(&ops).killed.contains(&888));
        assert!(!home.join(PID_FILE).exists());

        // 进程早已不在 / pid 文件损坏 → 不结束
        std::fs::write(home.join(PID_FILE), "999").unwrap();
        assert_eq!(manager.reconcile_startup(&audit).await, None);
        std::fs::write(home.join(PID_FILE), "not a pid").unwrap();
        assert_eq!(manager.reconcile_startup(&audit).await, None);
        assert_eq!(fake(&ops).killed, [777]);
        assert!(!home.join(PID_FILE).exists());

        // 退出：结束本进程拉起的，移除 pid 文件
        let running = manager.ensure_started(&DriverSettings { port: 9515, path: None }).await.unwrap();
        let pid = running.pid.unwrap();
        assert!(home.join(PID_FILE).exists());
        assert_eq!(manager.shutdown().await, Some(pid));
        assert!(!home.join(PID_FILE).exists());
        assert!(!manager.health().await.running);
        assert!(manager.shutdown().await.is_none());
    }

    #[test]
    fn driver_command_args_and_health_serialization() {
        let command = DriverCommand::new(
            Path::new(r"C:\home\driver\chromedriver.exe"),
            9517,
            PathBuf::from("logs/chromedriver.log"),
        );
        assert_eq!(command.args, ["--port=9517", "--allowed-ips=127.0.0.1"]);
        let idle = serde_json::to_value(DriverHealth {
            running: false,
            pid: None,
            port: None,
            version: None,
            owned: false,
            error: None,
        })
        .unwrap();
        assert_eq!(idle, json!({ "running": false, "pid": null, "port": null, "version": null, "owned": false }));
        let failed = serde_json::to_value(DriverHealth {
            running: false,
            pid: None,
            port: None,
            version: None,
            owned: false,
            error: Some("x".to_owned()),
        })
        .unwrap();
        assert_eq!(failed["error"], "x");
    }
}
