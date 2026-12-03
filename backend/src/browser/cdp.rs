//! CDP 端口探测、冲突处置与遗留 Chrome 清理（ARCH §4.4 规则 4、§7.5、§12.5；ADR-023）。
//!
//! 下发登录 / 采集前先 `GET http://127.0.0.1:<port>/json/version`：
//! - 端口无人监听 → [`Preflight::Free`]；
//! - 已登记且属本方向 → [`Preflight::Ours`]（DrissionPage 按端口接管）；
//! - 已登记但属他方向 → 先关闭该实例（CDP `Browser.close` → `taskkill` 兜底），等端口释放 → [`Preflight::ClosedOther`]；
//! - 未登记的外部程序 → 409 `CDP_PORT_IN_USE`，**不附加到未知实例**；
//! - 未登记但命令行含本应用工作区 `--user-data-dir` 的遗留 Chrome（上次进程被强杀）→ 关闭后视为空闲。
//!
//! 只结束**已登记**或**命令行归属本应用**且镜像名为 `chrome.exe` 的 pid。

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::Value;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::Message;

use crate::browser::instance::BrowserInstance;
use crate::error::AppError;
use crate::process;
use crate::state::AppState;
use crate::storage::repos::settings::{SettingsRepo, KEY_CDP_PORT};
use crate::zhipin::http::{is_transient, with_read_retry};

/// 设置项 `cdp.port` 的默认值（ARCH §10.8）。
pub const DEFAULT_CDP_PORT: u16 = 9333;
/// `/json/version` 响应体上限（有界读）。
const VERSION_MAX_BYTES: usize = 8 * 1024;
/// TCP 连接探测超时：Windows 对无人监听的回环端口要 ~2 s 才报拒绝，故只等 500 ms。
const TCP_CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
/// ① CDP `Browser.close` 后等待端口释放。
const CLOSE_DEADLINE: Duration = Duration::from_secs(2);
/// ② `taskkill /pid`（WM_CLOSE）后等待进程退出。
const WM_CLOSE_DEADLINE: Duration = Duration::from_secs(3);
/// ③ `taskkill /pid /t /f` 后等待进程退出。
const KILL_DEADLINE: Duration = Duration::from_secs(3);
/// closer 成功返回后确认端口释放的上限（预检路径）。
const RELEASE_DEADLINE: Duration = Duration::from_secs(3);
const RELEASE_POLL: Duration = Duration::from_millis(200);

/// `/json/version` 探测结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CdpProbe {
    /// 端口有人监听（试绑定失败且 TCP 可连接）。
    pub listening: bool,
    /// `/json/version` 返回合法 JSON，即 Chrome DevTools 可用。
    pub reachable: bool,
    /// `Browser` 字段，如 `Chrome/130.0.0.0`。
    pub browser: Option<String>,
    /// `webSocketDebuggerUrl`（`Browser.close` 用）。
    pub ws_url: Option<String>,
    /// 监听该端口的进程 pid（netstat；查询失败为 `None`）。
    pub pid: Option<u32>,
    /// 监听但 DevTools 不可达时的原因（非 CDP 服务、超时等）。
    pub error: Option<String>,
}

/// 下发前的端口预检结论（ARCH §4.4 规则 4）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preflight {
    /// 端口空闲，可直接下发。
    Free,
    /// 已登记且属于本方向：DrissionPage 按端口接管，无需重启 Chrome。
    Ours(BrowserInstance),
    /// 他方向的已登记实例已关闭并注销，端口已释放。
    ClosedOther(BrowserInstance),
}

/// 上次进程遗留的 Chrome（命令行归属本应用工作区）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyChrome {
    pub pid: u32,
    /// `--remote-debugging-port=N`。
    pub port: Option<u16>,
    /// 由 `--user-data-dir=<HOME>/projects/p_<id>/…` 解析；无法解析为 `None`。
    pub project_id: Option<i64>,
    pub profile_dir: PathBuf,
}

/// 探测结果缓存（`GET /api/health` 轮询用）：同一端口在 `ttl` 内直接复用上次结果，避免每次轮询都发 HTTP / netstat。
#[derive(Debug)]
pub struct ProbeCache {
    ttl: Duration,
    inner: std::sync::Mutex<Option<(Instant, u16, CdpProbe)>>,
}

impl ProbeCache {
    pub fn new(ttl: Duration) -> Self {
        Self { ttl, inner: std::sync::Mutex::new(None) }
    }

    /// 缓存命中（同端口且未过期）则直接返回，否则 [`probe_cdp`] 并缓存。
    pub async fn get(&self, http: &reqwest::Client, port: u16) -> CdpProbe {
        if let Some((at, cached_port, probe)) = self.inner.lock().expect("probe cache poisoned").as_ref()
            && *cached_port == port
            && at.elapsed() < self.ttl
        {
            return probe.clone();
        }
        let probe = probe_cdp(http, port).await;
        *self.inner.lock().expect("probe cache poisoned") = Some((Instant::now(), port, probe.clone()));
        probe
    }

    /// 使缓存失效（关闭实例 / 设置变更后立即反映）。
    pub fn invalidate(&self) {
        *self.inner.lock().expect("probe cache poisoned") = None;
    }
}

/// 设置项 `cdp.port`（1024–65535；未设置或非法 → 默认 9333）。
pub async fn cdp_port(state: &AppState) -> u16 {
    state
        .db
        .with_conn(|c| SettingsRepo::get(c, KEY_CDP_PORT))
        .await
        .ok()
        .flatten()
        .and_then(|v| v.parse().ok())
        .filter(|p| (1024..=65535).contains(p))
        .unwrap_or(DEFAULT_CDP_PORT)
}

/// 单次探测失败（只有 `Http` 的瞬态错误会重试）。
#[derive(Debug)]
enum ProbeError {
    Http(reqwest::Error),
    TooLarge,
    InvalidJson(serde_json::Error),
}

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(e) => write!(f, "{e}"),
            Self::TooLarge => write!(f, "/json/version 响应超过 {VERSION_MAX_BYTES} 字节"),
            Self::InvalidJson(e) => write!(f, "/json/version 不是合法 JSON：{e}"),
        }
    }
}

/// 探测 CDP 端口：先判断端口是否空闲（试绑定），有人监听再 `GET /json/version`（1 s 超时、8 KB 有界读，
/// 瞬态错误按 ARCH §12.1 重试）。无人监听时不发 HTTP、不重试，预检冷路径零延迟。
pub async fn probe_cdp(http: &reqwest::Client, port: u16) -> CdpProbe {
    let mut probe = CdpProbe { listening: true, reachable: false, browser: None, ws_url: None, pid: None, error: None };
    if port_free(port).await {
        probe.listening = false;
        return probe;
    }
    let url = format!("http://127.0.0.1:{port}/json/version");
    let result = with_read_retry(
        || {
            let (http, url) = (http.clone(), url.clone());
            async move { fetch_version(&http, &url).await }
        },
        |e: &ProbeError| matches!(e, ProbeError::Http(err) if is_transient(err)),
    )
    .await;
    match result {
        Ok(v) => {
            probe.reachable = true;
            probe.browser = v.get("Browser").and_then(Value::as_str).map(str::to_owned);
            probe.ws_url = v.get("webSocketDebuggerUrl").and_then(Value::as_str).map(str::to_owned);
        }
        Err(e) => {
            // 重试期间实例可能已退出：以最终监听状态为准
            if port_free(port).await {
                probe.listening = false;
                return probe;
            }
            probe.error = Some(e.to_string());
        }
    }
    probe.pid = tokio::task::spawn_blocking(move || port_pid(port)).await.ok().flatten();
    probe
}

async fn fetch_version(http: &reqwest::Client, url: &str) -> Result<Value, ProbeError> {
    let mut resp = http.get(url).send().await.map_err(ProbeError::Http)?.error_for_status().map_err(ProbeError::Http)?;
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(ProbeError::Http)? {
        if body.len() + chunk.len() > VERSION_MAX_BYTES {
            return Err(ProbeError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(ProbeError::InvalidJson)
}

/// 端口是否有人监听（TCP 连接；Windows 上对无人监听的端口要 ~2 s 才报拒绝，故限 500 ms）。
async fn listening(port: u16) -> bool {
    matches!(timeout(TCP_CONNECT_TIMEOUT, TcpStream::connect(("127.0.0.1", port))).await, Ok(Ok(_)))
}

/// 端口是否空闲（无人监听）：先试绑定——绑定成功即刻判定空闲（冷路径零延迟，Windows 下连接探测要等 500 ms 超时）；
/// 绑定失败再用 TCP 连接区分「有人监听」与「只剩 TIME_WAIT 连接」。
async fn port_free(port: u16) -> bool {
    if TcpListener::bind(("127.0.0.1", port)).await.is_ok() {
        return true;
    }
    !listening(port).await
}

/// 等待端口释放（无人监听）；超时返回 `false`。
async fn wait_released(port: u16, deadline: Duration) -> bool {
    let started = Instant::now();
    while !port_free(port).await {
        if started.elapsed() >= deadline {
            return false;
        }
        sleep(RELEASE_POLL).await;
    }
    true
}

/// 进程是否仍存在（按镜像名查询）。
async fn alive(pid: u32) -> bool {
    tokio::task::spawn_blocking(move || process::image_name(pid)).await.ok().flatten().is_some()
}

/// 监听 `port` 的进程 pid：`netstat -ano -p TCP` 的 LISTENING 行（阻塞，约 50–200 ms；非 Windows 为 `None`）。
pub fn port_pid(port: u16) -> Option<u32> {
    #[cfg(windows)]
    {
        let text = process::run_text(process::hidden("netstat").args(["-ano", "-p", "TCP"]), Duration::from_secs(5))?;
        listener_pid(&text, port)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// 从 `netstat -ano -p TCP` 输出中找监听 `port` 的 pid（精确匹配端口，`19333` 不算 `9333`）。
pub fn listener_pid(text: &str, port: u16) -> Option<u32> {
    parse_netstat(text).into_iter().find(|(p, _)| *p == port).map(|(_, pid)| pid)
}

/// 解析 `netstat -ano -p TCP` 输出：`(本地端口, pid)`，只取 LISTENING 行。
pub fn parse_netstat(text: &str) -> Vec<(u16, u32)> {
    text.lines()
        .filter_map(|line| {
            let mut cols = line.split_whitespace();
            if cols.next()? != "TCP" {
                return None;
            }
            let local = cols.next()?;
            let _foreign = cols.next()?;
            if cols.next()? != "LISTENING" {
                return None;
            }
            let pid = cols.next()?.parse::<u32>().ok().filter(|p| *p != 0)?;
            let port = local.rsplit_once(':')?.1.parse::<u16>().ok()?;
            Some((port, pid))
        })
        .collect()
}

/// 预检（ARCH §4.4 规则 4）：不可达 → `Free`；已登记本方向 → `Ours`；已登记他方向 → 关闭后 `ClosedOther`；
/// 未登记 → 外部占用 409 `CDP_PORT_IN_USE`（命令行归属本应用的遗留 Chrome 例外：关闭后 `Free`）。
pub async fn preflight(state: &AppState, port: u16, project_id: i64) -> Result<Preflight, AppError> {
    preflight_with(state, port, project_id, |inst| close_instance(&state.http, inst)).await
}

/// [`preflight`] 的可注入版本：`closer` 负责结束实例（测试注入假 closer，不碰真实进程）。
pub async fn preflight_with<C, Fut>(state: &AppState, port: u16, project_id: i64, closer: C) -> Result<Preflight, AppError>
where
    C: Fn(BrowserInstance) -> Fut,
    Fut: Future<Output = Result<(), AppError>>,
{
    let probe = probe_cdp(&state.http, port).await;
    if !probe.listening {
        // 端口已无监听：该端口的登记必然已失效
        state.browsers.unregister(port);
        return Ok(Preflight::Free);
    }
    // 登记只在监听者仍是登记的 pid 时有效（端口被别的进程接管 → 登记失效，不结束未知进程）
    let registered = state.browsers.get(port).filter(|inst| Some(inst.pid) == probe.pid);
    if !probe.reachable {
        // 有监听但不是 DevTools 端点：已登记的实例尝试关闭后继续，未知程序一律 409
        return match registered {
            Some(inst) => close_registered(state, closer, inst, Preflight::Free).await,
            None => {
                state.browsers.unregister(port);
                Err(in_use(port, probe.pid, probe.error))
            }
        };
    }
    match registered {
        Some(inst) if inst.project_id == project_id => Ok(Preflight::Ours(inst)),
        Some(inst) => close_registered(state, closer, inst.clone(), Preflight::ClosedOther(inst)).await,
        None => {
            state.browsers.unregister(port);
            // 未登记：命令行归属本应用工作区的遗留 Chrome → 关闭；其余是外部程序
            let Some(pid) = probe.pid else {
                return Err(in_use(port, None, None));
            };
            let home = state.paths.home.clone();
            let legacy = tokio::task::spawn_blocking(move || command_line(pid).and_then(|c| parse_legacy(pid, &c, &home)))
                .await
                .ok()
                .flatten();
            match legacy {
                Some(legacy) if legacy.port == Some(port) => {
                    close_registered(state, closer, instance_of(&legacy), Preflight::Free).await
                }
                _ => Err(in_use(port, Some(pid), None)),
            }
        }
    }
}

/// 关闭一个已登记（或归属本应用）的实例：closer 失败 → 409（保留登记）；成功后确认端口释放。
async fn close_registered<C, Fut>(
    state: &AppState,
    closer: C,
    inst: BrowserInstance,
    outcome: Preflight,
) -> Result<Preflight, AppError>
where
    C: Fn(BrowserInstance) -> Fut,
    Fut: Future<Output = Result<(), AppError>>,
{
    if let Err(e) = closer(inst.clone()).await {
        return Err(close_failed(inst.port, Some(inst.pid), e.message));
    }
    if !wait_released(inst.port, RELEASE_DEADLINE).await {
        let pid = tokio::task::spawn_blocking(move || port_pid(inst.port)).await.ok().flatten();
        return Err(close_failed(inst.port, pid.or(Some(inst.pid)), "实例关闭后端口仍被占用".to_owned()));
    }
    state.browsers.unregister(inst.port);
    Ok(outcome)
}

/// 409 `CDP_PORT_IN_USE`，附带原因。
fn in_use(port: u16, pid: Option<u32>, reason: Option<String>) -> AppError {
    let mut err = AppError::cdp_port_in_use(port, pid);
    if let Some(reason) = reason {
        err.message = format!("{}：{reason}", err.message);
        err.details["reason"] = Value::String(reason);
    }
    err
}

/// 409 `CDP_PORT_IN_USE`：已登记（或归属本应用）的实例关闭失败 / 关闭后端口仍被占用。
fn close_failed(port: u16, pid: Option<u32>, reason: String) -> AppError {
    let mut err = AppError::cdp_port_in_use(port, pid);
    err.message = format!("Chrome 实例占用的 CDP 端口 {port} 未能释放：{reason}，请手动结束该进程或在设置中更换 CDP 端口");
    err.details["reason"] = Value::String(reason);
    err
}

/// 关闭已登记实例：只对登记 pid，先核对端口监听者与镜像名（`chrome.exe`），
/// ① CDP `Browser.close` ≤2 s → ② `taskkill /pid`（WM_CLOSE）≤3 s → ③ `taskkill /pid /t /f`。
/// 进程已不存在或端口已无监听视为成功。
pub async fn close_instance(http: &reqwest::Client, inst: BrowserInstance) -> Result<(), AppError> {
    close_browser(http, inst.pid, Some(inst.port)).await
}

/// 结束本应用的 Chrome 主进程（见 [`close_instance`]）；`port` 为 `None` 时跳过 CDP 与端口核对，只按 pid 处理。
pub async fn close_browser(http: &reqwest::Client, pid: u32, port: Option<u16>) -> Result<(), AppError> {
    if let Some(port) = port {
        let listener = tokio::task::spawn_blocking(move || port_pid(port)).await.ok().flatten();
        match listener {
            None => return Ok(()),
            Some(other) if other != pid => {
                return Err(AppError::internal(format!("端口 {port} 的监听进程是 {other}，不是登记的 {pid}，拒绝结束")));
            }
            Some(_) => {}
        }
    }
    let image = tokio::task::spawn_blocking(move || process::image_name(pid)).await.ok().flatten();
    match image.as_deref() {
        None => return Ok(()),
        Some(img) if img != "chrome.exe" => {
            return Err(AppError::internal(format!("进程 {pid} 的镜像是 {img}，不是 chrome.exe，拒绝结束")));
        }
        Some(_) => {}
    }

    // ① CDP Browser.close：正常退出，保留 profile 状态
    if let Some(port) = port {
        if let Err(e) = cdp_browser_close(http, port).await {
            tracing::debug!(port, pid, error = %e, "cdp Browser.close unavailable");
        }
        if wait_released(port, CLOSE_DEADLINE).await && !alive(pid).await {
            return Ok(());
        }
    }
    // ② WM_CLOSE
    tokio::task::spawn_blocking(move || process::taskkill(pid, false, false)).await.ok();
    if gone_within(pid, port, WM_CLOSE_DEADLINE).await {
        return Ok(());
    }
    // ③ 强杀整棵进程树
    tokio::task::spawn_blocking(move || process::taskkill(pid, true, true)).await.ok();
    if gone_within(pid, port, KILL_DEADLINE).await {
        return Ok(());
    }
    Err(AppError::internal(format!("Chrome 进程 {pid} 未能结束")))
}

/// 进程消失（有端口时还要求端口释放）即返回 `true`；超时为 `false`。
async fn gone_within(pid: u32, port: Option<u16>, deadline: Duration) -> bool {
    let started = Instant::now();
    loop {
        let released = match port {
            Some(p) => port_free(p).await,
            None => true,
        };
        if released && !alive(pid).await {
            return true;
        }
        if started.elapsed() >= deadline {
            return false;
        }
        sleep(RELEASE_POLL).await;
    }
}

/// 经 CDP 发 `Browser.close`（只连 `ws://127.0.0.1:<port>/…`，不信任探测结果里的其他地址）。
pub async fn cdp_browser_close(http: &reqwest::Client, port: u16) -> Result<(), String> {
    let probe = probe_cdp(http, port).await;
    let Some(ws_url) = probe.ws_url else {
        return Err("探测结果没有 webSocketDebuggerUrl".to_owned());
    };
    if !ws_url.starts_with(&format!("ws://127.0.0.1:{port}/")) {
        return Err(format!("webSocketDebuggerUrl 不是本机端口：{ws_url}"));
    }
    timeout(CLOSE_DEADLINE, async {
        let (mut ws, _) = tokio_tungstenite::connect_async(ws_url.as_str()).await.map_err(|e| e.to_string())?;
        ws.send(Message::Text(r#"{"id":1,"method":"Browser.close"}"#.into())).await.map_err(|e| e.to_string())?;
        while let Some(msg) = ws.next().await {
            if matches!(msg, Ok(Message::Close(_)) | Err(_)) {
                break;
            }
        }
        Ok::<_, String>(())
    })
    .await
    .map_err(|_| "Browser.close 超时".to_owned())?
}

/// 应用退出：关闭全部已登记实例并注销，返回已关闭的实例。
pub async fn shutdown_all(state: &AppState) -> Vec<BrowserInstance> {
    close_instances(state, |_| true, |inst| close_instance(&state.http, inst)).await
}

/// 删除方向前：关闭该方向的已登记实例（Windows 下 Chrome 占着工作区目录无法删除）。
pub async fn shutdown_project(state: &AppState, project_id: i64) -> Vec<BrowserInstance> {
    close_instances(state, move |i| i.project_id == project_id, |inst| close_instance(&state.http, inst)).await
}

/// 关闭满足 `filter` 的已登记实例并注销；关闭失败的保留登记。返回已关闭的实例。
pub async fn close_instances<C, Fut>(state: &AppState, filter: impl Fn(&BrowserInstance) -> bool, closer: C) -> Vec<BrowserInstance>
where
    C: Fn(BrowserInstance) -> Fut,
    Fut: Future<Output = Result<(), AppError>>,
{
    let targets: Vec<BrowserInstance> = state.browsers.all().into_iter().filter(|i| filter(i)).collect();
    let mut closed = Vec::new();
    for inst in targets {
        match closer(inst.clone()).await {
            Ok(()) => {
                state.browsers.unregister(inst.port);
                closed.push(inst);
            }
            Err(e) => tracing::warn!(port = inst.port, pid = inst.pid, error = %e, "chrome instance not closed"),
        }
    }
    if !closed.is_empty() {
        state.cdp_probe.invalidate();
    }
    closed
}

/// 启动对账（ARCH §12.5）：枚举 `chrome.exe` 中命令行归属本应用工作区的主进程并关闭，逐条审计 `chrome.cleanup`。
/// 返回已关闭的遗留实例。
pub async fn reconcile_startup(state: &AppState) -> Vec<LegacyChrome> {
    let home = state.paths.home.clone();
    let list = tokio::task::spawn_blocking(move || legacy_chromes(&home)).await.unwrap_or_default();
    close_legacy(state, list, |inst| close_instance(&state.http, inst)).await
}

/// [`reconcile_startup`] 的可注入版本（测试用假 closer）。
pub async fn close_legacy<C, Fut>(state: &AppState, list: Vec<LegacyChrome>, closer: C) -> Vec<LegacyChrome>
where
    C: Fn(BrowserInstance) -> Fut,
    Fut: Future<Output = Result<(), AppError>>,
{
    let mut closed = Vec::new();
    for legacy in list {
        let result = closer(instance_of(&legacy)).await;
        let (status, error) = match &result {
            Ok(()) => ("ok", None),
            Err(e) => {
                tracing::warn!(pid = legacy.pid, error = %e, "legacy chrome not closed");
                ("error", Some(e.to_string()))
            }
        };
        state
            .audit
            .record(
                "chrome.cleanup",
                None,
                None,
                None,
                status,
                serde_json::json!({
                    "pid": legacy.pid,
                    "port": legacy.port,
                    "project_id": legacy.project_id,
                    "source": "startup",
                    "error": error,
                }),
            )
            .await
            .ok();
        if result.is_ok() {
            closed.push(legacy);
        }
    }
    closed
}

fn instance_of(legacy: &LegacyChrome) -> BrowserInstance {
    BrowserInstance::new(legacy.port.unwrap_or(0), legacy.pid, legacy.project_id.unwrap_or(0), legacy.profile_dir.clone())
}

/// 枚举本应用遗留的 Chrome 主进程（阻塞，PowerShell 约 1 s）：`chrome.exe`、无 `--type=`、
/// `--user-data-dir` 位于 `<HOME>/projects/` 下。
pub fn legacy_chromes(home: &Path) -> Vec<LegacyChrome> {
    chrome_command_lines()
        .into_iter()
        .filter_map(|(pid, cmdline)| parse_legacy(pid, &cmdline, home))
        .collect()
}

/// 命令行是否归属本应用：含 `--user-data-dir=<HOME>/projects/…` 且不是子进程（无 `--type=`）。
pub fn is_ours_command_line(cmdline: &str, home: &Path) -> bool {
    parse_legacy(0, cmdline, home).is_some()
}

/// 解析遗留 Chrome 的调试端口 / 方向 / profile；不属于本应用或为子进程 → `None`。
pub fn parse_legacy(pid: u32, cmdline: &str, home: &Path) -> Option<LegacyChrome> {
    if cmdline.contains("--type=") {
        return None;
    }
    let profile = PathBuf::from(arg_value(cmdline, "--user-data-dir=")?);
    let (profile_norm, projects_norm) = (normalize(&profile), normalize(&home.join("projects")));
    let rest = profile_norm.strip_prefix(&projects_norm)?.strip_prefix('\\')?;
    let project_id = rest.split('\\').next()?.strip_prefix("p_").and_then(|d| d.parse().ok());
    let port = arg_value(cmdline, "--remote-debugging-port=").and_then(|v| v.parse().ok());
    Some(LegacyChrome { pid, port, project_id, profile_dir: profile })
}

/// 命令行中 `name=`（含等号）之后的值：兼容 `--x=v`、`--x="v w"`、`"--x=v w"` 三种写法；
/// 带引号时到闭合引号为止（路径可含空格），否则到空白为止。
fn arg_value<'a>(cmdline: &'a str, name: &str) -> Option<&'a str> {
    let idx = cmdline.find(name)?;
    let rest = &cmdline[idx + name.len()..];
    let value = if cmdline[..idx].ends_with('"') {
        // "--x=v w"：整个参数加引号（list2cmdline 风格）
        &rest[..rest.find('"')?]
    } else if let Some(inner) = rest.strip_prefix('"') {
        // --x="v w"：值加引号
        &inner[..inner.find('"')?]
    } else {
        &rest[..rest.find([' ', '\t']).unwrap_or(rest.len())]
    };
    Some(value.trim_end_matches(['\\', '/']))
}

/// 路径比较用：统一分隔符并小写（Windows 大小写不敏感），去掉尾部分隔符。
fn normalize(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// PowerShell 脚本的公共前缀：stdout 以 UTF-8 输出，避免中文路径按控制台代码页乱码。
fn powershell(script: &str) -> Option<String> {
    #[cfg(windows)]
    {
        process::run_text(
            process::hidden("powershell").args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!("[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; {script}"),
            ]),
            Duration::from_secs(15),
        )
    }
    #[cfg(not(windows))]
    {
        let _ = script;
        None
    }
}

/// 全部 `chrome.exe` 进程的 `(pid, 命令行)`；命令行里的 `|` 不影响按首个 `|` 切分。
fn chrome_command_lines() -> Vec<(u32, String)> {
    powershell(
        "Get-CimInstance Win32_Process -Filter 'Name=''chrome.exe''' | ForEach-Object { '{0}|{1}' -f $_.ProcessId, $_.CommandLine }",
    )
    .map(|t| parse_pid_lines(&t))
    .unwrap_or_default()
}

/// 指定进程的命令行（进程不存在或查询失败为 `None`）。
fn command_line(pid: u32) -> Option<String> {
    powershell(&format!("(Get-CimInstance Win32_Process -Filter 'ProcessId={pid}').CommandLine"))
}

/// 解析 PowerShell 输出的 `pid|命令行` 行。
fn parse_pid_lines(text: &str) -> Vec<(u32, String)> {
    text.lines()
        .filter_map(|l| {
            let (pid, cmd) = l.trim().split_once('|')?;
            Some((pid.trim().parse().ok()?, cmd.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NETSTAT: &str = "\nActive Connections\r\n\r\n  Proto  Local Address          Foreign Address        State           PID\r\n  TCP    0.0.0.0:135            0.0.0.0:0              LISTENING       1704\r\n  TCP    127.0.0.1:9333         0.0.0.0:0              LISTENING       4242\r\n  TCP    127.0.0.1:9333         127.0.0.1:51234        ESTABLISHED     4242\r\n  TCP    [::1]:9333             [::]:0                 LISTENING       4242\r\n  TCP    127.0.0.1:19333        0.0.0.0:0              LISTENING       7\r\n  TCP    127.0.0.1:65001        0.0.0.0:0              LISTENING       0\r\n";

    #[test]
    fn netstat_listener_matches_exact_port_and_skips_non_listening() {
        assert_eq!(parse_netstat(NETSTAT), vec![(135, 1704), (9333, 4242), (9333, 4242), (19333, 7)]);
        assert_eq!(listener_pid(NETSTAT, 9333), Some(4242));
        assert_eq!(listener_pid(NETSTAT, 19333), Some(7));
        assert_eq!(listener_pid(NETSTAT, 65001), None);
        assert_eq!(listener_pid(NETSTAT, 333), None);
        assert!(parse_netstat("").is_empty());
    }

    fn home() -> PathBuf {
        PathBuf::from(r"C:\Users\a\.bossagent")
    }

    #[test]
    fn legacy_command_lines_are_recognised_by_profile_dir() {
        let main = r#""C:\Program Files\Google\Chrome\Application\chrome.exe" --remote-debugging-port=9333 --user-data-dir="C:\Users\a\.bossagent\projects\p_3\.chrome_profile" --window-size=1440,900"#;
        let legacy = parse_legacy(4242, main, &home()).unwrap();
        assert_eq!(legacy.port, Some(9333));
        assert_eq!(legacy.project_id, Some(3));
        assert_eq!(legacy.profile_dir, PathBuf::from(r"C:\Users\a\.bossagent\projects\p_3\.chrome_profile"));
        assert!(is_ours_command_line(main, &home()));

        // Python list2cmdline 风格：整个参数加引号；大小写 / 正斜杠 / 尾分隔符不敏感
        let quoted = r#""C:\Program Files\Google\Chrome\Application\chrome.exe" "--user-data-dir=c:/Users/A/.bossagent/projects/p_12/.chrome_profile/" --remote-debugging-port=9444"#;
        let legacy = parse_legacy(1, quoted, &home()).unwrap();
        assert_eq!((legacy.port, legacy.project_id), (Some(9444), Some(12)));
        assert_eq!(legacy.profile_dir, PathBuf::from(r"c:/Users/A/.bossagent/projects/p_12/.chrome_profile"));

        // 没有调试端口 / 目录不是 p_<id>：仍归属本应用，只是解析不出
        let no_port = r"chrome.exe --user-data-dir=C:\Users\a\.bossagent\projects\legacy_profile";
        let legacy = parse_legacy(1, no_port, &home()).unwrap();
        assert_eq!((legacy.port, legacy.project_id), (None, None));

        // HOME 含空格：值整段加引号，到闭合引号为止
        let spaced_home = PathBuf::from(r"C:\Users\San Zhang\.bossagent");
        let spaced = r#""C:\Program Files\Google\Chrome\Application\chrome.exe" --remote-debugging-port=9333 "--user-data-dir=C:\Users\San Zhang\.bossagent\projects\p_5\.chrome_profile""#;
        let legacy = parse_legacy(9, spaced, &spaced_home).unwrap();
        assert_eq!((legacy.port, legacy.project_id), (Some(9333), Some(5)));
        assert!(parse_legacy(9, spaced, &home()).is_none(), "别的 HOME 下的实例不属于本应用");

        // 子进程、用户自己的 Chrome、没有 profile 参数：都不是遗留实例
        let child = r#""C:\Program Files\Google\Chrome\Application\chrome.exe" --type=renderer "--user-data-dir=C:\Users\a\.bossagent\projects\p_3\.chrome_profile""#;
        assert!(parse_legacy(1, child, &home()).is_none());
        let own = r#""C:\Program Files\Google\Chrome\Application\chrome.exe" --restore-last-session "--user-data-dir=C:\Users\a\AppData\Local\Google\Chrome\User Data""#;
        assert!(parse_legacy(1, own, &home()).is_none());
        assert!(parse_legacy(1, "chrome.exe --type=crashpad-handler", &home()).is_none());
        assert!(!is_ours_command_line(own, &home()));
    }

    #[test]
    fn arg_value_forms_and_pid_lines() {
        assert_eq!(arg_value("--x=\"a b\" --y", "--x="), Some("a b"));
        assert_eq!(arg_value("\"--x=a b\" --y", "--x="), Some("a b"));
        assert_eq!(arg_value("--x=a\\ --y", "--x="), Some("a"));
        assert_eq!(arg_value("--y=1", "--x="), None);
        let parsed = parse_pid_lines("4242|\"C:\\chrome.exe\" --a=b|c\r\n\r\nbad line\r\n77|\r\n");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0], (4242, "\"C:\\chrome.exe\" --a=b|c".to_owned()));
        assert_eq!(parsed[1].0, 77);
    }

    #[tokio::test]
    async fn port_without_listener_is_free_instantly() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let http = crate::zhipin::http::loopback_client(Duration::from_secs(1), Duration::from_millis(500));
        let started = Instant::now();
        let probe = probe_cdp(&http, port).await;
        assert!(!probe.listening && !probe.reachable && probe.pid.is_none(), "{probe:?}");
        assert!(started.elapsed() < Duration::from_millis(400), "{:?}", started.elapsed());
    }
}
