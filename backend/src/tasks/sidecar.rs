//! Python sidecar 进程管理与 JSONL 客户端（ARCH §5.1 `tasks::sidecar`、§5.6、§9.6、附录 B）。
//!
//! M0 只用到 `ping`（验证进程拉起与协议），但命令 / 事件类型按附录 B 完整定义，`tests/sidecar_contract.rs`
//! 与 `crawler/worker.py --self-test` 共用 `crawler/golden/*.jsonl` 校验两侧契约。
//!
//! 子进程 env 经 `env_clear()` 后按白名单注入（§8.6）：`BOSSAGENT_RUNTIME_TOKEN` 永不传入。
//! stdout 仅协议（每行一个 JSON），解析失败计入 `protocol_errors`；stderr 进环形尾部。
//! `done` / `error` 按 `id` 唤醒等待者，其余事件广播给任务层（M1）。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::agent::pi_proc::ENV_WHITELIST;
use crate::config::Paths;
use crate::env_detect::ToolReport;
use crate::error::{AppError, ErrorCode};
use crate::util::{now_iso, sha256_hex};

/// `ping` 响应超时（sidecar 已就绪时应毫秒级返回）。
pub const TIMEOUT_PING: Duration = Duration::from_secs(10);
/// `stop` 后等待 sidecar 自行退出的宽限，超时则 kill。
pub const STOP_GRACE: Duration = Duration::from_secs(3);
/// 任务体发出 `stop` 后等待 sidecar 回 `done{stopped:true}` 的期限（ARCH §8.2、ADR-024），超时判 `STOP_TIMEOUT` 并重启 sidecar。
pub const STOP_REPLY_DEADLINE: Duration = Duration::from_secs(15);
/// sidecar 报 `LOGIN_TIMEOUT` 时的用户提示。
pub const LOGIN_TIMEOUT_MESSAGE: &str = "BOSS 登录超时：10 分钟内未完成登录，请重新发起";
/// stderr 环形尾部行数。
const STDERR_TAIL: usize = 200;
const EVENT_CAPACITY: usize = 256;

// ---------------------------------------------------------------------------
// 协议类型
// ---------------------------------------------------------------------------

/// Rust → Python 命令（附录 B）。`id` 由 Rust 生成，sidecar 原样回显在 `done` / `error` 中。
/// 同时可反序列化：契约测试据此保证序列化形状与 golden 文件逐字一致。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SidecarCommand {
    Ping {
        id: String,
        /// ARCH §14.1 子进程 env 验证：回显继承到的 env **键名**（不含值）。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        env_keys: bool,
    },
    Login {
        id: String,
        chrome_profile: PathBuf,
        port: u16,
        /// 应用内扫码后由 Electron 主进程提交、仅用于后台播种的 Cookie；旧外部登录省略。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        cookies: Vec<ExportedCookie>,
        /// 仅应用内登录播种使用无窗口实例；附着已有实例时由 sidecar 忽略。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        headless: bool,
    },
    Collect {
        id: String,
        chrome_profile: PathBuf,
        port: u16,
        keywords: Vec<String>,
        cities: BTreeMap<String, i64>,
        filters: Value,
        limits: Value,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        existing_job_ids: Vec<String>,
    },
    /// `id` 可省：采集期间随时下发，不等响应。
    Stop {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// 断点续采：读取 `file` 指向的快照，回传详情完整者并补全待补详情（PRD F-02-05）。
    /// `chrome_profile` / `port` 供 sidecar 复用或附着 Chrome（补详情要开详情页）；省略时只能复用已附着的实例。
    ProcessPartial {
        id: String,
        file: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chrome_profile: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        port: Option<u16>,
    },
    Ocr {
        id: String,
        file: PathBuf,
        #[serde(default = "default_dpi")]
        dpi: u32,
    },
}

fn default_dpi() -> u32 {
    200
}

impl SidecarCommand {
    pub fn id(&self) -> Option<&str> {
        match self {
            SidecarCommand::Ping { id, .. }
            | SidecarCommand::Login { id, .. }
            | SidecarCommand::Collect { id, .. }
            | SidecarCommand::ProcessPartial { id, .. }
            | SidecarCommand::Ocr { id, .. } => Some(id),
            SidecarCommand::Stop { id } => id.as_deref(),
        }
    }

    /// 新的 `ping` 命令（UUID 作为 id）。
    pub fn ping(env_keys: bool) -> Self {
        SidecarCommand::Ping { id: uuid::Uuid::new_v4().to_string(), env_keys }
    }
}

/// Python → Rust 事件（附录 B）。`jobs_batch.items` 原样保留为 JSON，由 [`JobItem::parse`] 逐项校验。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SidecarEvent {
    Log {
        seq: u64,
        level: String,
        message: String,
        #[serde(default)]
        keyword: Option<String>,
        #[serde(default)]
        city: Option<String>,
    },
    Progress {
        seq: u64,
        keyword: String,
        keyword_index: u32,
        keyword_total: u32,
        city: String,
        city_index: u32,
        city_total: u32,
        collected: u32,
        added: u32,
        #[serde(default)]
        scrolls: Option<u32>,
    },
    JobsBatch {
        seq: u64,
        items: Vec<Value>,
    },
    LoginState {
        seq: u64,
        state: LoginState,
        /// Chrome 进程 pid（`pending` 时由 sidecar 给出，Rust 据此登记实例；旧 golden 无此字段）。
        #[serde(default)]
        pid: Option<u32>,
        #[serde(default)]
        cookie_expires_at: Option<String>,
    },
    Cookies {
        seq: u64,
        items: Vec<ExportedCookie>,
    },
    /// 命令完成：`stats` 为采集统计，`data` 为命令专属结果（`ping` / `stop`）。
    Done {
        seq: u64,
        id: String,
        #[serde(default)]
        stats: CollectStats,
        #[serde(default)]
        data: Value,
        #[serde(default)]
        partial_file: Option<String>,
    },
    Error {
        seq: u64,
        /// 命令行无法解析时 sidecar 回 `null`。
        id: Option<String>,
        code: SidecarErrorCode,
        message: String,
        #[serde(default)]
        detail: Value,
    },
    OcrResult {
        seq: u64,
        id: String,
        text: String,
        #[serde(default)]
        pages: Option<u32>,
    },
}

/// 登录态事件：`pending` = Chrome 已附着 / 启动、等待用户登录（带 `pid`）；`ok` / `expired` 为探针结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginState {
    Pending,
    Ok,
    Expired,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStatus {
    Open,
    Closed,
    Unknown,
}

impl LiveStatus {
    /// `jobs.live_status` 列的取值（与 serde `snake_case` 一致）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::Unknown => "unknown",
        }
    }
}

/// `error.code` 枚举（§9.6）；未知值不视为协议错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SidecarErrorCode {
    CookieExpired,
    VerifyPage,
    LoginTimeout,
    ChromeLaunchFailed,
    ParseError,
    Network,
    Timeout,
    Internal,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct CollectStats {
    pub collected: u32,
    pub added: u32,
    pub detail_fetched: u32,
    pub stopped: bool,
}

/// sidecar `cookies` 事件的单项。`value` 是登录凭据：`Debug` 以 `***` 代替，避免随事件日志泄出（ARCH §11.5）。
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ExportedCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secure: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_only: Option<bool>,
}

impl std::fmt::Debug for ExportedCookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportedCookie")
            .field("name", &self.name)
            .field("value", &"***")
            .field("domain", &self.domain)
            .field("expires_at", &self.expires_at)
            .field("path", &self.path)
            .field("secure", &self.secure)
            .field("http_only", &self.http_only)
            .finish()
    }
}

/// `done` 事件的响应部分。
#[derive(Debug, Clone, Deserialize)]
pub struct DoneOutcome {
    #[serde(default)]
    pub stats: CollectStats,
    #[serde(default)]
    pub data: Value,
    pub partial_file: Option<String>,
}

/// `ping` 的 `done.data`。
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct PingResult {
    pub pong: bool,
    pub python: String,
    pub worker_version: String,
    #[serde(default)]
    pub env_keys: Vec<String>,
}

/// sidecar 返回的 `error` 事件。M1 任务层按 `code` 映射到各 REST 错误码（`COOKIE_EXPIRED` 等）。
#[derive(Debug, Clone, Deserialize)]
pub struct SidecarError {
    pub code: SidecarErrorCode,
    pub message: String,
    #[serde(default)]
    pub detail: Value,
}

/// `desc` 上限（附录 B：≤ 200 KB）。
pub const DESC_MAX_BYTES: usize = 200 * 1024;
/// `raw` 上限（附录 B：≤ 64 KB，可裁剪）。
pub const RAW_MAX_BYTES: usize = 64 * 1024;

/// `jobs_batch.items[]`（附录 B 字段约束）。sidecar 输出不可信：逐项 [`JobItem::parse`]，
/// 缺失必填或超长即拒绝该条，不影响同批其他条目。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct JobItem {
    pub boss_job_id: String,
    pub encrypt_job_id: String,
    pub title: String,
    pub company: String,
    pub city: String,
    pub district: String,
    pub salary: String,
    pub exp: String,
    pub edu: String,
    pub desc: String,
    pub url: String,
    pub security_id: String,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub welfare: Vec<String>,
    pub brand: Brand,
    pub hr: Hr,
    pub live_status: LiveStatus,
    #[serde(default)]
    pub raw: Value,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Brand {
    pub industry: String,
    pub scale: String,
    pub stage: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Hr {
    pub name: String,
    pub title: String,
}

impl JobItem {
    /// 校验并解析单条岗位；错误文案说明被拒原因（用于任务日志）。
    pub fn parse(v: &Value) -> Result<JobItem, String> {
        let item: JobItem = serde_json::from_value(v.clone()).map_err(|e| format!("岗位项字段不合法：{e}"))?;
        if item.boss_job_id.trim().is_empty() {
            return Err("boss_job_id 不能为空".into());
        }
        if item.encrypt_job_id.trim().is_empty() {
            return Err("encrypt_job_id 不能为空".into());
        }
        if item.desc.len() > DESC_MAX_BYTES {
            return Err(format!("desc 超过 {DESC_MAX_BYTES} 字节"));
        }
        if serde_json::to_vec(&item.raw).map_or(0, |b| b.len()) > RAW_MAX_BYTES {
            return Err(format!("raw 超过 {RAW_MAX_BYTES} 字节"));
        }
        Ok(item)
    }
}

// ---------------------------------------------------------------------------
// 进程与环境
// ---------------------------------------------------------------------------

/// sidecar 程序位置：安装包里的随包 `<资源目录>/crawler/worker.exe`（PyInstaller one-dir，不需要本机 Python，ADR-023）或
/// `worker.py`；开发态直接运行仓库内 `crawler/worker.py`（本机 Python；`<资源目录>/../crawler`）。定位顺序固定：先 exe，后脚本。
#[derive(Debug, Clone, PartialEq)]
pub enum WorkerTarget {
    Exe(PathBuf),
    Script(PathBuf),
}

impl WorkerTarget {
    pub fn locate(resource_dir: &Path) -> Option<Self> {
        let exe = resource_dir.join("crawler").join("worker.exe");
        if exe.is_file() {
            return Some(WorkerTarget::Exe(exe));
        }
        [
            Some(resource_dir.join("crawler").join("worker.py")),
            resource_dir.parent().map(|p| p.join("crawler").join("worker.py")),
        ]
        .into_iter()
        .flatten()
        .find(|p| p.is_file())
        .map(WorkerTarget::Script)
    }
}

/// sidecar 专属环境：白名单继承 + 强制 UTF-8 / 行缓冲（Windows 管道默认本地代码页）。
pub fn sidecar_env() -> BTreeMap<OsString, OsString> {
    let mut out = BTreeMap::new();
    for (k, v) in std::env::vars_os() {
        if ENV_WHITELIST.iter().any(|w| k.to_string_lossy().eq_ignore_ascii_case(w)) {
            out.insert(k, v);
        }
    }
    out.insert("PYTHONUTF8".into(), "1".into());
    out.insert("PYTHONIOENCODING".into(), "utf-8".into());
    out.insert("PYTHONUNBUFFERED".into(), "1".into());
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct RunningInfo {
    pub pid: Option<u32>,
    pub started_at: String,
}

// ---------------------------------------------------------------------------
// 客户端
// ---------------------------------------------------------------------------

type Pending = Arc<Mutex<HashMap<String, oneshot::Sender<Result<DoneOutcome, AppError>>>>>;

#[derive(Default)]
struct Shared {
    running: Option<RunningInfo>,
    /// 退出原因（进程退出码 / 被终止 / 管道关闭）。
    exit: Option<String>,
    stderr_tail: VecDeque<String>,
}

/// 标记 sidecar 不可用：唤醒全部等待方（先于清空 `running`，避免等待方卡在超时）。
fn mark_closed(shared: &Mutex<Shared>, pending: &Pending, reason: &str) {
    let waiters: Vec<_> = pending.lock().expect("sidecar pending map poisoned").drain().map(|(_, tx)| tx).collect();
    for tx in waiters {
        let _ = tx.send(Err(AppError::sidecar_unavailable(reason)));
    }
    let mut s = shared.lock().expect("sidecar shared poisoned");
    s.running = None;
    if s.exit.is_none() {
        s.exit = Some(reason.to_owned());
    }
}

#[derive(Clone)]
pub struct SidecarClient {
    stdin: mpsc::Sender<String>,
    events: broadcast::Sender<SidecarEvent>,
    pending: Pending,
    shared: Arc<Mutex<Shared>>,
    protocol_errors: Arc<AtomicU64>,
    /// `Some(reason)`：读端 EOF / 写端失败 / 进程退出，此后的命令立即失败。
    closed: watch::Receiver<Option<String>>,
    /// 置 `true` 让写任务关闭 stdin（sidecar 以 stdin EOF 退出）。
    shutdown: watch::Sender<bool>,
    /// 子进程句柄；退出监听与 `shutdown()` 轮流借用（`wait()` cancel-safe）。
    child: Arc<tokio::sync::Mutex<Option<tokio::process::Child>>>,
}

impl SidecarClient {
    /// 未拉起进程的占位句柄（测试装配 / sidecar 缺失）：所有命令立即返回 `SIDECAR_UNAVAILABLE`。
    pub fn detached() -> Self {
        Self::start(tokio::io::empty(), tokio::io::sink(), None)
    }

    /// 接管 sidecar 的 stdout（读）与 stdin（写）。`running` 为 `None` 表示没有存活进程。
    pub fn start<R, W>(read: R, write: W, running: Option<RunningInfo>) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (stdin_tx, mut stdin_rx) = mpsc::channel::<String>(64);
        let (events_tx, _) = broadcast::channel(EVENT_CAPACITY);
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let shared = Arc::new(Mutex::new(Shared { running, exit: None, stderr_tail: VecDeque::new() }));
        let protocol_errors = Arc::new(AtomicU64::new(0));
        let (closed_tx, closed_rx) = watch::channel(None);
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        // 读端：按字节读到 LF（JSON 字符串可含 U+2028 / U+2029，不能用按 Unicode 行分隔的读取器）
        {
            let (pending, shared, protocol_errors, events_tx, closed_tx_reader) =
                (pending.clone(), shared.clone(), protocol_errors.clone(), events_tx.clone(), closed_tx.clone());
            tokio::spawn(async move {
                let mut reader = BufReader::new(read);
                let mut buf: Vec<u8> = Vec::with_capacity(4096);
                let reason = loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf).await {
                        Ok(0) => break "sidecar 已关闭 stdout（进程退出）".to_owned(),
                        Ok(_) => {}
                        Err(e) => break format!("读取 sidecar stdout 失败：{e}"),
                    }
                    if buf.last() == Some(&b'\n') {
                        buf.pop();
                    }
                    if buf.last() == Some(&b'\r') {
                        buf.pop();
                    }
                    if buf.is_empty() {
                        continue;
                    }
                    let line = match std::str::from_utf8(&buf) {
                        Ok(s) => s,
                        Err(_) => {
                            protocol_errors.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                    };
                    let event: SidecarEvent = match serde_json::from_str(line) {
                        Ok(v) => v,
                        Err(e) => {
                            protocol_errors.fetch_add(1, Ordering::Relaxed);
                            log_protocol_error(&e, line);
                            continue;
                        }
                    };
                    let resolution = match &event {
                        SidecarEvent::Done { id, stats, data, partial_file, .. } => Some((
                            id.clone(),
                            Ok(DoneOutcome { stats: *stats, data: data.clone(), partial_file: partial_file.clone() }),
                        )),
                        SidecarEvent::Error { id: Some(id), code, message, detail, .. } => {
                            tracing::warn!(code = ?code, message, "sidecar error");
                            Some((id.clone(), Err(sidecar_error(*code, message, detail))))
                        }
                        SidecarEvent::Error { code, message, .. } => {
                            tracing::warn!(code = ?code, message, "sidecar error without id");
                            None
                        }
                        SidecarEvent::Log { level, message, .. } => {
                            tracing::debug!(target: "bossagent_backend::sidecar", level, message, "sidecar log");
                            None
                        }
                        _ => None,
                    };
                    if let Some((id, result)) = resolution {
                        let waiter = pending.lock().expect("sidecar pending map poisoned").remove(&id);
                        if let Some(tx) = waiter {
                            let _ = tx.send(result);
                        }
                    }
                    let _ = events_tx.send(event);
                };
                mark_closed(&shared, &pending, &reason);
                let _ = closed_tx_reader.send_replace(Some(reason));
            });
        }

        // 写端：每条命令一次 write + flush；shutdown 或所有 Sender 释放时关闭 stdin
        {
            let (pending, shared, closed_tx_writer) = (pending.clone(), shared.clone(), closed_tx.clone());
            tokio::spawn(async move {
                let mut write = write;
                loop {
                    let line = tokio::select! {
                        // 已入队的 stop 必须先写完再响应 shutdown；否则硬超时紧随其后的关闭会随机丢弃它。
                        biased;
                        line = stdin_rx.recv() => match line {
                            Some(l) => l,
                            None => break,
                        },
                        _ = shutdown_rx.changed() => break,
                    };
                    let mut bytes = line.into_bytes();
                    bytes.push(b'\n');
                    if write.write_all(&bytes).await.is_err() || write.flush().await.is_err() {
                        let reason = "写入 sidecar stdin 失败（进程已退出）".to_owned();
                        mark_closed(&shared, &pending, &reason);
                        let _ = closed_tx_writer.send_replace(Some(reason));
                        return;
                    }
                }
                // 关闭 stdin → sidecar 读到 EOF 后自行退出
                let _ = write.shutdown().await;
                drop(write);
            });
        }

        Self {
            stdin: stdin_tx,
            events: events_tx,
            pending,
            shared,
            protocol_errors,
            closed: closed_rx,
            shutdown: shutdown_tx,
            child: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    /// 拉起 sidecar：`python worker.py`（或 PyInstaller 可执行文件），env 白名单，三个标准流均为管道。
    pub async fn spawn(target: &WorkerTarget, python: &ToolReport, cwd: &Path) -> Result<Self, AppError> {
        let mut cmd = match target {
            WorkerTarget::Exe(exe) => tokio::process::Command::new(exe),
            WorkerTarget::Script(script) => {
                let python = python
                    .path
                    .as_deref()
                    .filter(|_| python.found)
                    .ok_or_else(|| AppError::sidecar_unavailable("未找到可用的 Python（需要 ≥ 3.10），请在环境页查看指引"))?;
                let mut c = tokio::process::Command::new(python);
                c.arg(script);
                c
            }
        };
        if cwd.is_dir() {
            cmd.current_dir(cwd);
        }
        cmd.env_clear()
            .envs(sidecar_env())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000 /* CREATE_NO_WINDOW */);
        let mut child = cmd.spawn().map_err(|e| AppError::sidecar_unavailable(format!("启动 sidecar 失败：{e}")))?;
        let stdin = child.stdin.take().ok_or_else(|| AppError::internal("sidecar stdin 未创建"))?;
        let stdout = child.stdout.take().ok_or_else(|| AppError::internal("sidecar stdout 未创建"))?;
        let stderr = child.stderr.take().ok_or_else(|| AppError::internal("sidecar stderr 未创建"))?;
        let running = RunningInfo { pid: child.id(), started_at: now_iso() };
        let client = Self::start(stdout, stdin, Some(running));
        *client.child.lock().await = Some(child);

        // stderr 诊断：环形尾部 + 应用日志（不含协议）
        {
            let shared = client.shared.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: "bossagent_backend::sidecar", "{line}");
                    let mut s = shared.lock().expect("sidecar shared poisoned");
                    s.stderr_tail.push_back(line);
                    while s.stderr_tail.len() > STDERR_TAIL {
                        s.stderr_tail.pop_front();
                    }
                }
            });
        }
        // 退出监听：短轮询 `wait()`（cancel-safe），让 `shutdown()` 能在两次轮询之间拿到句柄
        {
            let (child, shared, pending) = (Arc::clone(&client.child), Arc::clone(&client.shared), Arc::clone(&client.pending));
            tokio::spawn(async move {
                let status = loop {
                    let mut guard = child.lock().await;
                    let Some(c) = guard.as_mut() else { break None };
                    if let Ok(status) = tokio::time::timeout(Duration::from_millis(200), c.wait()).await {
                        break status.ok();
                    }
                };
                if let Some(status) = status {
                    *child.lock().await = None;
                    mark_closed(&shared, &pending, &format!("sidecar 进程退出：{status}"));
                }
            });
        }
        Ok(client)
    }

    /// 按资源目录定位 worker 并拉起：随包 `worker.exe` 直接运行，`worker.py` 用环境检测到的 Python；
    /// Python / worker 缺失 → `SIDECAR_UNAVAILABLE`（不阻断服务）。
    pub async fn start_for(paths: &Paths, python: &ToolReport) -> Result<Self, AppError> {
        let target = WorkerTarget::locate(&paths.resource_dir).ok_or_else(|| {
            AppError::sidecar_unavailable(format!("未找到采集 sidecar（crawler/worker.exe 或 worker.py；资源目录 {}）", paths.resource_dir.display()))
        })?;
        Self::spawn(&target, python, &paths.home).await
    }

    pub fn running(&self) -> bool {
        self.shared.lock().expect("sidecar shared poisoned").running.is_some()
    }

    pub fn is_closed(&self) -> bool {
        self.closed.borrow().is_some()
    }

    pub fn protocol_errors(&self) -> u64 {
        self.protocol_errors.load(Ordering::Relaxed)
    }

    /// 事件流（`log` / `progress` / …）；M1 任务层订阅。
    pub fn subscribe(&self) -> broadcast::Receiver<SidecarEvent> {
        self.events.subscribe()
    }

    /// 诊断信息（`GET /api/health` 与 `diagnostics`）：不含命令载荷。
    pub fn diagnostics(&self) -> Value {
        let s = self.shared.lock().expect("sidecar shared poisoned");
        json!({
            "running": s.running.is_some(),
            "pid": s.running.as_ref().and_then(|r| r.pid),
            "started_at": s.running.as_ref().map(|r| r.started_at.clone()),
            "exit": s.exit,
            "protocol_errors": self.protocol_errors.load(Ordering::Relaxed),
            "stderr_tail": s.stderr_tail.iter().collect::<Vec<_>>(),
        })
    }

    /// 发送命令并等待同 `id` 的 `done` / `error`。
    pub async fn request(&self, cmd: SidecarCommand, timeout: Duration) -> Result<DoneOutcome, AppError> {
        if let Some(reason) = self.closed.borrow().clone() {
            return Err(AppError::sidecar_unavailable(reason));
        }
        if !self.running() {
            return Err(AppError::sidecar_unavailable("Python sidecar 未运行"));
        }
        let id = cmd.id().ok_or_else(|| AppError::internal("该命令没有 id，不能等待响应"))?.to_owned();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().expect("sidecar pending map poisoned").insert(id.clone(), tx);
        let line = serde_json::to_string(&cmd).map_err(|e| AppError::internal(format!("序列化 sidecar 命令失败：{e}")))?;
        if self.stdin.send(line).await.is_err() {
            self.pending.lock().expect("sidecar pending map poisoned").remove(&id);
            return Err(AppError::sidecar_unavailable("sidecar 命令通道已关闭"));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(AppError::sidecar_unavailable("sidecar 等待通道被丢弃")),
            Err(_) => {
                self.pending.lock().expect("sidecar pending map poisoned").remove(&id);
                Err(AppError::sidecar_unavailable(format!("sidecar 在 {} 秒内未响应", timeout.as_secs())))
            }
        }
    }

    /// 只发不等（`stop` 等）。没有存活进程时立即失败。
    pub async fn send(&self, cmd: SidecarCommand) -> Result<(), AppError> {
        if let Some(reason) = self.closed.borrow().clone() {
            return Err(AppError::sidecar_unavailable(reason));
        }
        if !self.running() {
            return Err(AppError::sidecar_unavailable("Python sidecar 未运行"));
        }
        let line = serde_json::to_string(&cmd).map_err(|e| AppError::internal(format!("序列化 sidecar 命令失败：{e}")))?;
        self.stdin.send(line).await.map_err(|_| AppError::sidecar_unavailable("sidecar 命令通道已关闭"))
    }

    /// 存活探针：返回 sidecar 报告的 Python 版本与 worker 版本。
    pub async fn ping(&self, env_keys: bool) -> Result<PingResult, AppError> {
        let outcome = self.request(SidecarCommand::ping(env_keys), TIMEOUT_PING).await?;
        serde_json::from_value(outcome.data).map_err(|e| AppError::internal(format!("ping 回包不合法：{e}")))
    }

    /// 有序停止：关闭 stdin → sidecar 读到 EOF 退出（≤ [`STOP_GRACE`]）→ kill。
    pub async fn shutdown(&self) -> Result<(), AppError> {
        let mut child = self.child.lock().await.take();
        let _ = self.shutdown.send_replace(true);
        if let Some(c) = child.as_mut()
            && tokio::time::timeout(STOP_GRACE, c.wait()).await.is_err()
        {
            tracing::warn!("sidecar did not exit after stdin close; killing");
            c.kill().await.map_err(|e| AppError::internal(format!("结束 sidecar 失败：{e}")))?;
        }
        // 进程已结束；读端 EOF 也会标记，这里立即唤醒仍在等待的请求
        mark_closed(&self.shared, &self.pending, "sidecar 已停止");
        Ok(())
    }
}

/// 协议错误只留定位信息：原始行可能携带 Cookie，绝不能进入应用日志或诊断包。
fn log_protocol_error(error: &serde_json::Error, line: &str) {
    tracing::warn!(error = %error, line_length = line.len(), line_sha256 = sha256_hex(line.as_bytes()), "sidecar 输出无法解析");
}

/// sidecar `error` → [`AppError`]（任务层映射，ARCH §9.2 / §9.6）：`COOKIE_EXPIRED` / `VERIFY_PAGE` / `LOGIN_TIMEOUT`
/// 用各自的 409 码，其余按 `INTERNAL`（500）。`details.code` 保留 sidecar 原码，`details.task_code` 是任务终态
/// `tasks.error_code`（见 [`task_error_code`]），`details.detail` 原样透传（sidecar 输出不可信，调用方按需取用）。
fn sidecar_error(code: SidecarErrorCode, message: &str, detail: &Value) -> AppError {
    let message = message.trim();
    let mut err = match code {
        SidecarErrorCode::CookieExpired => AppError::cookie_expired(),
        SidecarErrorCode::VerifyPage => AppError::with_code(ErrorCode::VerifyPage),
        SidecarErrorCode::LoginTimeout => AppError::new(ErrorCode::LoginRequired, LOGIN_TIMEOUT_MESSAGE),
        _ => AppError::internal(if message.is_empty() {
            format!("sidecar 返回错误（{code:?}）")
        } else {
            format!("sidecar 返回错误：{message}")
        }),
    };
    if !matches!(code, SidecarErrorCode::Internal | SidecarErrorCode::Unknown) && !message.is_empty() && !err.message.contains(message) {
        err.message = format!("{}（{message}）", err.message);
    }
    err.details = json!({ "code": code, "task_code": task_error_code(code), "detail": detail });
    err
}

/// sidecar 错误码 → 任务终态 `tasks.error_code`（ARCH §9.2 列表）；未知码按 `INTERNAL`。
pub fn task_error_code(code: SidecarErrorCode) -> &'static str {
    match code {
        SidecarErrorCode::CookieExpired => "COOKIE_EXPIRED",
        SidecarErrorCode::VerifyPage => "VERIFY_PAGE",
        SidecarErrorCode::LoginTimeout => "LOGIN_TIMEOUT",
        SidecarErrorCode::ChromeLaunchFailed => "CHROME_LAUNCH_FAILED",
        SidecarErrorCode::ParseError => "PARSE_ERROR",
        SidecarErrorCode::Network => "NETWORK",
        SidecarErrorCode::Timeout => "TIMEOUT",
        SidecarErrorCode::Internal | SidecarErrorCode::Unknown => "INTERNAL",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Default)]
    struct LogBuffer(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for LogBuffer {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuffer {
        type Writer = Self;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    #[test]
    fn malformed_cookie_event_is_not_written_to_logs() {
        let line = r#"{"type":"cookies","items":[{"name":"wt2","value":"SYNTHETIC-COOKIE-SECRET"}]}"#;
        let error = serde_json::from_str::<SidecarEvent>(line).unwrap_err();
        let buffer = LogBuffer::default();
        let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(buffer.clone()).finish();
        tracing::subscriber::with_default(subscriber, || log_protocol_error(&error, line));

        let logs = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
        assert!(!logs.contains("SYNTHETIC-COOKIE-SECRET"), "{logs}");
        assert!(!logs.contains("wt2"), "{logs}");
        assert!(logs.contains("line_length="), "{logs}");
        assert!(logs.contains(&sha256_hex(line.as_bytes())), "{logs}");
    }

    #[test]
    fn sidecar_errors_map_to_api_codes_and_task_codes() {
        let e = sidecar_error(SidecarErrorCode::CookieExpired, "探针失败", &json!({ "step": "probe" }));
        assert_eq!(e.code, ErrorCode::CookieExpired);
        assert_eq!((e.details["code"].as_str(), e.details["task_code"].as_str()), (Some("COOKIE_EXPIRED"), Some("COOKIE_EXPIRED")));
        assert_eq!(e.details["detail"], json!({ "step": "probe" }));
        assert!(e.message.ends_with("（探针失败）"), "{}", e.message);

        let e = sidecar_error(SidecarErrorCode::VerifyPage, "", &Value::Null);
        assert_eq!((e.code, e.code.http_status()), (ErrorCode::VerifyPage, axum::http::StatusCode::CONFLICT));
        assert_eq!(e.details["task_code"], "VERIFY_PAGE");
        let e = sidecar_error(SidecarErrorCode::LoginTimeout, "", &Value::Null);
        assert_eq!((e.code, e.message.as_str()), (ErrorCode::LoginRequired, LOGIN_TIMEOUT_MESSAGE));
        assert_eq!(e.details["task_code"], "LOGIN_TIMEOUT");

        for (code, task) in [
            (SidecarErrorCode::ChromeLaunchFailed, "CHROME_LAUNCH_FAILED"),
            (SidecarErrorCode::ParseError, "PARSE_ERROR"),
            (SidecarErrorCode::Network, "NETWORK"),
            (SidecarErrorCode::Timeout, "TIMEOUT"),
            (SidecarErrorCode::Internal, "INTERNAL"),
            (SidecarErrorCode::Unknown, "INTERNAL"),
        ] {
            let e = sidecar_error(code, "boom", &Value::Null);
            assert_eq!(e.code, ErrorCode::Internal, "{code:?}");
            assert_eq!(e.details["task_code"], task, "{code:?}");
            assert!(e.message.contains("boom"), "{code:?}");
        }
        let e = sidecar_error(SidecarErrorCode::Internal, "   ", &Value::Null);
        assert!(e.message.contains("Internal"), "{}", e.message);
    }

    #[test]
    fn login_state_parses_pending_with_pid_and_defaults() {
        let ev: SidecarEvent = serde_json::from_value(json!({"seq":1,"type":"login_state","state":"pending","pid":4242})).unwrap();
        assert!(matches!(ev, SidecarEvent::LoginState { state: LoginState::Pending, pid: Some(4242), cookie_expires_at: None, .. }));
        // golden 形状：无 pid 仍可解析
        let ev: SidecarEvent = serde_json::from_value(json!({"seq":4,"type":"login_state","state":"ok","cookie_expires_at":"2026-12-09T00:00:00+08:00"})).unwrap();
        assert!(matches!(ev, SidecarEvent::LoginState { state: LoginState::Ok, pid: None, cookie_expires_at: Some(_), .. }));
        assert_eq!(serde_json::to_value(LoginState::Pending).unwrap(), json!("pending"));
        assert_eq!(STOP_REPLY_DEADLINE, Duration::from_secs(15));
    }

    #[test]
    fn env_whitelist_has_no_runtime_token() {
        let env = sidecar_env();
        assert!(env.values().any(|v| v == "1"));
        let names: Vec<String> = env.keys().map(|k| k.to_string_lossy().to_uppercase()).collect();
        assert!(names.iter().any(|k| k == "PATH"), "继承 PATH");
        assert!(!names.iter().any(|k| k.starts_with("BOSSAGENT")), "不得含 BossAgent 变量：{names:?}");
    }

    #[test]
    fn worker_locates_repo_crawler_in_dev_layout() {
        let paths = Paths::new(std::env::temp_dir(), Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("resources"));
        assert!(matches!(WorkerTarget::locate(&paths.resource_dir), Some(WorkerTarget::Script(_))));
        assert!(WorkerTarget::locate(Path::new("/definitely/missing")).is_none());
    }

    #[test]
    fn job_item_rejects_blank_encrypt_job_id() {
        let mut value = json!({
            "boss_job_id": "boss-1",
            "encrypt_job_id": "encrypted-1",
            "title": "Rust 工程师",
            "company": "示例公司",
            "city": "上海",
            "district": "浦东",
            "salary": "20-30K",
            "exp": "3-5年",
            "edu": "本科",
            "desc": "岗位描述",
            "url": "https://example.com/job/1",
            "security_id": "security-1",
            "brand": { "industry": "互联网", "scale": "100-499人", "stage": "B轮" },
            "hr": { "name": "招聘者", "title": "HR" },
            "live_status": "open"
        });
        assert!(JobItem::parse(&value).is_ok(), "合法岗位项保持不变");

        for blank in ["", "   ", "\t\r\n"] {
            value["encrypt_job_id"] = json!(blank);
            assert_eq!(JobItem::parse(&value).unwrap_err(), "encrypt_job_id 不能为空");
        }
    }

    #[test]
    fn error_codes_are_screaming_snake() {
        for (text, code) in [
            ("COOKIE_EXPIRED", SidecarErrorCode::CookieExpired),
            ("CHROME_LAUNCH_FAILED", SidecarErrorCode::ChromeLaunchFailed),
            ("PARSE_ERROR", SidecarErrorCode::ParseError),
            ("SOMETHING_NEW", SidecarErrorCode::Unknown),
        ] {
            assert_eq!(serde_json::from_value::<SidecarErrorCode>(json!(text)).unwrap(), code);
        }
        assert_eq!(serde_json::to_value(SidecarErrorCode::LoginTimeout).unwrap(), json!("LOGIN_TIMEOUT"));
    }
}
