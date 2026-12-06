//! `PiManager`（ARCH §6.9、§7.1、§7.3、§7.4、§8.1、§8.6）：同一时刻只有一个 Pi 进程。
//!
//! 进程相关任务：stdout 分帧读 + stdin 写（`rpc_client`）、stderr 环形缓冲、exit watcher（`monitor`）、
//! 事件路由（`router_task`）。状态经 `watch` 广播并发布 `pi.state`；崩溃 / 启动失败 → `Crashed` 并带 stderr 尾部。
//! **不自动替用户选择模型**：只有持久化的方向默认模型可进入 `Ready`；Pi 自动选择的模型不算用户选择（ADR-021）。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;
use tokio::sync::{broadcast, watch, Mutex};

use crate::agent::events::{Effects, PiEventRouter};
use crate::agent::locate;
use crate::agent::models;
use crate::agent::pi_proc::{self, PiArgs, PiEnv};
use crate::agent::rpc_client::{PiRpcClient, RpcError, TIMEOUT_STARTUP};
use crate::agent::session_store;
use crate::bus;
use crate::error::{AppError, ErrorCode};
use crate::interviews;
use crate::jobs::config;
use crate::state::AppState;
use crate::storage::repos::projects::Project;
use crate::storage::repos::settings::{project_model_key, SettingsRepo, KEY_PI_PACKAGE_DIR};
use crate::util::sha256_hex;
use crate::workspace;

/// stderr 环形缓冲行数（§6.5）。
pub const STDERR_TAIL_LINES: usize = 200;
/// `pi.state` 中携带的 stderr 尾部行数（§7.4：UI 提示重启）。
const STDERR_TAIL_SHOW: usize = 20;
/// 关闭 stdin 后等待 Pi 退出的上限，超时 kill（§6.5、PRD §6.4）。
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PiStatus {
    Idle,
    Spawning,
    Ready,
    NoModel,
    Streaming,
    Switching,
    Crashed,
    Stopping,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SessionInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// `/ws/agent` 的 `pi.state` 载荷与 `GET /api/agent/state` 的共同快照。
#[derive(Debug, Clone, Serialize)]
pub struct PiSnapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<i64>,
    pub status: PiStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionInfo>,
    pub is_streaming: bool,
    /// `/bossagent:health` 条目报告的实际声明工具数（§6.3）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health_tools: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stderr_tail: Vec<String>,
    /// 发布本快照的 `pi.state` 事件 seq（客户端补偿用）。
    pub last_seq: u64,
}

impl PiSnapshot {
    /// `pi.state` 事件载荷（去掉仅用于补偿的 `last_seq`，信封自带 `seq`）。
    pub fn payload(&self) -> Value {
        let mut v = serde_json::to_value(self).expect("serialize snapshot");
        if let Some(obj) = v.as_object_mut() {
            obj.remove("last_seq");
        }
        v
    }
}

#[derive(Clone)]
struct Running {
    project_id: i64,
    generation: u64,
    /// Windows 上 `Child::id()` 为 `Option`
    pid: Option<u32>,
    version: String,
    client: PiRpcClient,
    /// 发送 `true`（或释放）即请求有序退出；monitor 据此区分正常停止与崩溃。
    stop: watch::Sender<bool>,
    /// monitor 在进程退出后置 `Some(退出码)`。
    exited: watch::Receiver<Option<Option<i32>>>,
}

struct Inner {
    snapshot: watch::Sender<PiSnapshot>,
    /// start / restart / switch / stop 的 single-flight 锁；普通 RPC 与 monitor 不获取，避免长锁和退出等待死锁。
    lifecycle: Mutex<()>,
    running: Mutex<Option<Running>>,
    generation: AtomicU64,
    /// 会话代数：new_session / switch_session 后递增，事件路由据此重置"首条用户消息"判定。
    session_epoch: Arc<AtomicU64>,
    /// stderr 环形缓冲（同步锁：只在持有期间 memcpy，不在锁内 await）。
    stderr_tail: Arc<StdMutex<VecDeque<String>>>,
    /// 当前进程的 stderr 是否已读到 EOF（崩溃时先排空再截取尾部）。
    stderr_eof: watch::Sender<bool>,
}

#[derive(Clone)]
pub struct PiManager {
    inner: Arc<Inner>,
}

impl Default for PiManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PiManager {
    pub fn new() -> Self {
        let initial = PiSnapshot {
            project_id: None,
            status: PiStatus::Idle,
            model: None,
            session: None,
            is_streaming: false,
            health_tools: None,
            error: None,
            stderr_tail: Vec::new(),
            last_seq: 0,
        };
        Self {
            inner: Arc::new(Inner {
                snapshot: watch::Sender::new(initial),
                lifecycle: Mutex::new(()),
                running: Mutex::new(None),
                generation: AtomicU64::new(0),
                session_epoch: Arc::new(AtomicU64::new(0)),
                stderr_tail: Arc::new(StdMutex::new(VecDeque::with_capacity(STDERR_TAIL_LINES))),
                stderr_eof: watch::Sender::new(true),
            }),
        }
    }

    pub fn snapshot(&self) -> PiSnapshot {
        self.inner.snapshot.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<PiSnapshot> {
        self.inner.snapshot.subscribe()
    }

    pub fn stderr_tail(&self) -> Vec<String> {
        self.inner.stderr_tail.lock().expect("stderr tail poisoned").iter().cloned().collect()
    }

    fn is_current(&self, generation: u64) -> bool {
        self.inner.generation.load(Ordering::SeqCst) == generation
    }

    /// 该方向是否正被 Pi 运行（ARCH §6.4「Pi 运行中不改」）：工作区文件在此期间不得改写。
    /// `Idle` / `Crashed` 时进程已不在（或即将被替换），视为未运行；`Stopping` 期间进程仍可能存活，视为运行中。
    pub fn is_running_for(&self, project_id: i64) -> bool {
        let snap = self.snapshot();
        snap.project_id == Some(project_id) && !matches!(snap.status, PiStatus::Idle | PiStatus::Crashed)
    }

    /// 更新快照：先发布 `pi.state`（载荷不带 `last_seq`），再把带 seq 的快照写入 watch。
    async fn update<F: FnOnce(&mut PiSnapshot)>(&self, state: &AppState, f: F) -> PiSnapshot {
        let mut snap = self.snapshot();
        f(&mut snap);
        let seq = state.bus.publish(bus::KIND_PI_STATE, snap.project_id, snap.payload());
        snap.last_seq = seq;
        // send_replace：无订阅者时也必须落盘快照（GET /api/agent/state 直接读它）
        self.inner.snapshot.send_replace(snap.clone());
        snap
    }

    /// 启动：有当前方向 → 为其启动 Pi；无方向 → `Idle`（首次引导模式，§7.1）。已在运行则不重复启动。
    pub async fn start_current(&self, state: &AppState) -> Result<(), AppError> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        self.start_current_locked(state).await
    }

    async fn start_current_locked(&self, state: &AppState) -> Result<(), AppError> {
        if self.inner.running.lock().await.is_some() {
            return Ok(());
        }
        match state.current_project().await? {
            Some(project) => self.spawn_for(state, &project, PiStatus::Spawning).await,
            None => {
                self.update(state, |s| {
                    s.status = PiStatus::Idle;
                    s.project_id = None;
                    s.model = None;
                    s.session = None;
                    s.error = None;
                })
                .await;
                Ok(())
            }
        }
    }

    /// 重启当前方向的 Pi（Crashed → Spawning，§6.9 / §7.4）：先置 `Stopping`（停进程最长 5 s，期间不可对话），再拉起。
    pub async fn restart(&self, state: &AppState) -> Result<(), AppError> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        self.update(state, |s| {
            if !matches!(s.status, PiStatus::Idle | PiStatus::Stopping) {
                s.status = PiStatus::Stopping;
            }
        })
        .await;
        self.stop_running(state).await;
        self.start_current_locked(state).await
    }

    /// REST handler 不等待进程就绪：后台启动 / 重启 / 切换，结果经 `pi.state` 广播（§7.3、§7.4）。
    pub fn spawn_start(state: &AppState) {
        let (pi, state) = (state.pi.clone(), state.clone());
        tokio::spawn(async move {
            if let Err(e) = pi.start_current(&state).await {
                tracing::warn!(error = %e, "pi start failed");
            }
        });
    }

    /// 后台重启。先同步置 `Stopping`：handler 返回后、后台任务起跑前快照不能仍是旧状态，
    /// 否则客户端会把"即将重启"误判为稳定态（如表单保存后立即读模型列表会撞上 503）。
    pub async fn spawn_restart(state: &AppState) {
        if state.pi.snapshot().status != PiStatus::Idle {
            state.pi.update(state, |s| s.status = PiStatus::Stopping).await;
        }
        let (pi, state) = (state.pi.clone(), state.clone());
        tokio::spawn(async move {
            if let Err(e) = pi.restart(&state).await {
                tracing::warn!(error = %e, "pi restart failed");
            }
        });
    }

    pub fn spawn_switch(state: &AppState, project: Project) {
        let (pi, state) = (state.pi.clone(), state.clone());
        tokio::spawn(async move {
            if let Err(e) = pi.switch_to(&state, &project).await {
                tracing::warn!(error = %e, "pi switch failed");
            }
        });
    }

    /// 跨方向切换：`Switching` → 停旧进程（abort 由 Pi 在 stdin EOF 时自行结束）→ 新 cwd 启动（§7.3）。
    pub async fn switch_to(&self, state: &AppState, project: &Project) -> Result<(), AppError> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        self.update(state, |s| {
            s.status = PiStatus::Switching;
            s.project_id = Some(project.id);
            s.model = None;
            s.session = None;
            s.error = None;
            s.health_tools = None;
        })
        .await;
        self.stop_running(state).await;
        self.spawn_for(state, project, PiStatus::Switching).await
    }

    /// 停止 Pi 并回到 `Idle`（删除当前方向 / 应用退出）。
    pub async fn stop(&self, state: &AppState) -> Result<(), AppError> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        self.update(state, |s| s.status = PiStatus::Stopping).await;
        self.stop_running(state).await;
        self.update(state, |s| {
            s.status = PiStatus::Idle;
            s.project_id = None;
            s.model = None;
            s.session = None;
            s.health_tools = None;
            s.is_streaming = false;
        })
        .await;
        Ok(())
    }

    /// 取走当前进程、关闭 stdin、等待退出（≤ 5 s 后 kill）；旧方向 token 立即失效（ADR-010）。
    async fn stop_running(&self, state: &AppState) {
        let running = self.inner.running.lock().await.take();
        let Some(running) = running else {
            return;
        };
        state.agent_tokens.revoke_project(running.project_id);
        running.client.close();
        let _ = running.stop.send_replace(true);
        let mut exited = running.exited.clone();
        let _ = tokio::time::timeout(SHUTDOWN_GRACE + Duration::from_secs(1), exited.changed()).await;
        if let Err(e) = state.audit.record("pi.stopped", None, Some(running.project_id), None, "ok", json!({ "generation": running.generation })).await {
            tracing::debug!(error = %e, "audit pi.stopped failed");
        }
        drop(running);
    }

    async fn crash_tail(&self, with_tail: bool) -> Vec<String> {
        if with_tail {
            let mut eof = self.inner.stderr_eof.subscribe();
            if !*eof.borrow() {
                let _ = tokio::time::timeout(Duration::from_millis(500), eof.changed()).await;
            }
            self.tail_for_display()
        } else {
            self.snapshot().stderr_tail
        }
    }

    /// 发布崩溃快照。monitor 在 running 槽位锁内调用，确保旧 generation 不会覆盖新状态。
    async fn publish_crashed(&self, state: &AppState, project_id: Option<i64>, message: String, tail: Vec<String>) {
        tracing::warn!(error = %message, "pi crashed");
        self.update(state, |s| {
            s.status = PiStatus::Crashed;
            s.project_id = project_id;
            s.is_streaming = false;
            s.error = Some(message.clone());
            s.stderr_tail = tail.clone();
        })
        .await;
    }

    async fn audit_crashed(state: &AppState, project_id: Option<i64>, message: String) {
        let _ = state
            .audit
            .record("pi.crashed", None, project_id, None, "error", json!({ "error": message }))
            .await;
    }

    /// 启动失败 / 崩溃：`Crashed` + stderr 尾部 + 审计。先等 stderr 排空（≤ 500 ms）再截取尾部。
    async fn set_crashed(&self, state: &AppState, project_id: Option<i64>, message: String, with_tail: bool) {
        let tail = self.crash_tail(with_tail).await;
        self.publish_crashed(state, project_id, message.clone(), tail).await;
        Self::audit_crashed(state, project_id, message).await;
    }

    fn tail_for_display(&self) -> Vec<String> {
        let tail = self.inner.stderr_tail.lock().expect("stderr tail poisoned");
        tail.iter().skip(tail.len().saturating_sub(STDERR_TAIL_SHOW)).cloned().collect()
    }

    async fn spawn_for(&self, state: &AppState, project: &Project, initial: PiStatus) -> Result<(), AppError> {
        let ws = state.workspace_for(project);
        self.update(state, |s| {
            s.status = initial;
            s.project_id = Some(project.id);
            s.is_streaming = false;
            s.error = None;
        })
        .await;
        if let Err(e) = self.spawn_inner(state, project, &ws).await {
            // 进程已退出：由 monitor 标记 Crashed（退出码 + stderr 尾部），等它完成（≤ 2 s）；
            // 进程仍存活但无响应：有序停止后以启动错误标记 Crashed
            let exited = self.inner.running.lock().await.as_ref().map(|r| r.exited.clone());
            if let Some(mut exited) = exited {
                let _ = tokio::time::timeout(Duration::from_secs(2), exited.changed()).await;
            }
            if self.snapshot().status != PiStatus::Crashed {
                self.stop_running(state).await;
                self.set_crashed(state, Some(project.id), e.message.clone(), true).await;
            }
            return Err(e);
        }
        Ok(())
    }

    async fn spawn_inner(&self, state: &AppState, project: &Project, ws: &std::path::Path) -> Result<(), AppError> {
        let unavailable = |m: String| AppError::pi_unavailable(m);

        // 1. 定位 Pi（ADR-003）；版本不在 1.6.x 拒绝启动（§6.1）
        let pkg_dir = state.db.with_conn(|c| SettingsRepo::get(c, KEY_PI_PACKAGE_DIR)).await?;
        let pkg = tokio::task::spawn_blocking(move || locate::locate(pkg_dir.as_deref()))
            .await
            .map_err(|e| AppError::internal(format!("Pi 定位任务失败：{e}")))?
            .map_err(|e| unavailable(e.to_string()))?;
        if !locate::version_supported(&pkg.version) {
            return Err(unavailable(format!("Pi 版本 {} 不在支持范围 1.6.x，请升级 Pi", pkg.version)));
        }

        // 2. 恢复最近会话（ADR-005）：只允许 header cwd == 本方向工作区的文件
        let sessions_dir = workspace::sessions_dir(ws);
        let ws_for_scan = ws.to_path_buf();
        let sessions_dir_for_scan = sessions_dir.clone();
        let latest = tokio::task::spawn_blocking(move || session_store::scan(&sessions_dir_for_scan, &ws_for_scan))
            .await
            .map_err(|e| AppError::internal(format!("会话扫描任务失败：{e}")))?
            .into_iter()
            .next()
            .map(|s| s.file_path);

        // 3. 启动前重渲染 .pi/mcp.json（Pi 运行中绝不改写；§6.4）
        workspace::ensure_mcp_json(ws, state.actual_port)?;
        // 同理补渲染 AGENTS.md「采集方向」段：配置在 Pi 运行期间被修改时 REST 只记 `deferred`，
        // 这里补写让新进程读到最新配置；失败不阻断启动（Pi 不依赖该文件）
        let cfg = config::parse_lenient_json(&project.config_json);
        let (ws_render, name) = (ws.to_path_buf(), project.name.clone());
        let rendered = tokio::task::spawn_blocking(move || {
            workspace::render_agents_md(&ws_render, &name, Some(&config::agents_md_section(&cfg)))
        })
        .await
        .unwrap_or_else(|e| Err(AppError::internal(format!("AGENTS.md 渲染任务失败：{e}"))));
        if let Err(e) = rendered {
            tracing::warn!(error = %e, "AGENTS.md re-render skipped");
        }

        // 4. 方向默认模型（`--model provider/modelId`；§12.3）
        let model_key = project_model_key(project.id);
        let saved_model = state.db.with_conn(move |c| SettingsRepo::get(c, &model_key)).await?;

        // 5. 签发本方向 token（旧 token 立即失效）并以白名单 env 启动
        state.agent_tokens.revoke_project(project.id);
        let env = PiEnv {
            port: state.actual_port,
            agent_token: state.agent_tokens.issue_pi(project.id),
            project_id: project.id,
            agent_dir: state.paths.agent_pi.clone(),
        };
        let args = PiArgs {
            session_dir: sessions_dir,
            session: latest,
            extension: state.paths.resource_dir.join("pi-extensions").join("bossagent.ts"),
            model: saved_model.clone(),
        };
        let spawned = pi_proc::spawn(&pkg, &args, ws, &env)?;
        let client = PiRpcClient::start(spawned.stdout, spawned.stdin);
        let _ = self.inner.stderr_eof.send_replace(false);
        tokio::spawn(tail_stderr(spawned.stderr, self.inner.stderr_tail.clone(), self.inner.stderr_eof.clone()));

        let generation = self.inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let (stop_tx, stop_rx) = watch::channel(false);
        let (exited_tx, exited_rx) = watch::channel(None);
        let pid = spawned.child.id();
        tokio::spawn(monitor(spawned.child, stop_rx, exited_tx, self.clone(), state.clone(), project.id, generation));
        *self.inner.running.lock().await = Some(Running {
            project_id: project.id,
            generation,
            pid,
            version: pkg.version.clone(),
            client: client.clone(),
            stop: stop_tx,
            exited: exited_rx,
        });

        // 6. 就绪判定：get_state（启动超时 20 s）；无会话文件 → new_session（ADR-020：以 get_state 确认）
        let mut st = client
            .request("get_state", json!({}), TIMEOUT_STARTUP)
            .await
            .map_err(|e| unavailable(format!("Pi 启动后无响应：{e}")))?;
        if st["sessionFile"].as_str().unwrap_or_default().is_empty() {
            let cancelled = client.new_session().await.map_err(|e| unavailable(e.to_string()))?;
            if cancelled {
                tracing::warn!("new_session cancelled by extension at startup");
            }
            st = client.get_state().await.map_err(|e| unavailable(e.to_string()))?;
        }
        let session = session_info_from(&st);
        self.inner.session_epoch.fetch_add(1, Ordering::SeqCst);

        // 7. 模型就绪门控（ADR-021）：只有用户显式选择并持久化的模型可进入 Ready。
        // Pi 在未传 --model 时会自动选首个模型，但该行为不代表用户选择，不能采用 st["model"] 兜底。
        let available = client.get_available_models().await.map_err(|e| unavailable(e.to_string()))?;
        let mut model = None;
        if !available.is_empty()
            && let Some(saved) = saved_model.as_deref()
            && let Some((provider, id)) = models::split_model_ref(saved)
        {
            let current = st["model"].is_object().then(|| st["model"].clone());
            if current.as_ref().and_then(models::model_ref).as_deref() == Some(saved) {
                model = current;
            } else {
                match client.set_model(provider, id).await {
                    Ok(m) => model = Some(m),
                    Err(e) => tracing::warn!(error = %e, model = saved, "restore project model failed"),
                }
            }
        }
        let ready = model.is_some();
        self.update(state, |s| {
            s.status = if ready { PiStatus::Ready } else { PiStatus::NoModel };
            s.model = model.clone();
            s.session = Some(session.clone());
            s.is_streaming = false;
            s.health_tools = None;
            s.stderr_tail.clear();
        })
        .await;
        if let Err(e) = session_store::sync(state, project.id, ws).await {
            tracing::warn!(error = %e, "session index sync failed");
        }
        let _ = state
            .audit
            .record(
                "pi.started",
                None,
                Some(project.id),
                None,
                "ok",
                json!({
                    "pid": pid,
                    "pi_version": pkg.version,
                    "model": model.as_ref().and_then(models::model_ref),
                    "status": if ready { "ready" } else { "no_model" },
                    "session": session,
                }),
            )
            .await;
        tracing::info!(pid = ?pid, version = %pkg.version, ready, "pi started");

        tokio::spawn(router_task(self.clone(), state.clone(), project.id, generation, client));
        Ok(())
    }

    /// 当前运行中的进程句柄；进程已退出 / 未启动 / 崩溃 → `PI_UNAVAILABLE`（附最近状态的原因）。
    async fn running(&self) -> Result<Running, AppError> {
        let guard = self.inner.running.lock().await;
        match guard.as_ref() {
            Some(r) if !r.client.is_closed() && self.snapshot().status != PiStatus::Crashed => Ok(r.clone()),
            _ => {
                let snap = self.snapshot();
                let reason = snap.error.clone().unwrap_or_else(|| match snap.status {
                    PiStatus::Crashed | PiStatus::Idle => "Agent 未启动".to_owned(),
                    PiStatus::Spawning | PiStatus::Switching | PiStatus::Stopping => "Agent 正在切换，请稍候".to_owned(),
                    _ => "Agent 进程已退出".to_owned(),
                });
                Err(AppError::pi_unavailable(reason))
            }
        }
    }

    /// 发送用户消息；门控：`NoModel` → 400 VALIDATION，`Streaming` → 409 WRITE_IN_PROGRESS，其余非 Ready → 503。
    pub async fn prompt(&self, state: &AppState, message: &str) -> Result<String, AppError> {
        let text = message.trim();
        if text.is_empty() {
            return Err(AppError::validation("消息不能为空"));
        }
        let running = self.running().await?;
        match self.snapshot().status {
            PiStatus::NoModel => {
                return Err(AppError::validation("尚未配置模型，请先在设置页「模型」填写 provider 与 API Key 并选择模型")
                    .with_details(json!({ "no_model": true })))
            }
            PiStatus::Streaming => return Err(AppError::new(ErrorCode::WriteInProgress, "上一条消息仍在生成，请先停止或稍后再试")),
            PiStatus::Ready => {}
            _ => return Err(AppError::pi_unavailable("Agent 未就绪")),
        }
        let disposition = running.client.prompt(text).await.map_err(|e| self.rpc_error(e))?;
        let _ = state
            .audit
            .record("pi.prompt", None, Some(running.project_id), Some(&sha256_hex(text.as_bytes())), "ok", json!({ "chars": text.chars().count(), "disposition": disposition }))
            .await;
        Ok(disposition)
    }

    pub async fn abort(&self, state: &AppState) -> Result<(), AppError> {
        let running = self.running().await?;
        running.client.abort().await.map_err(|e| self.rpc_error(e))?;
        let _ = state.audit.record("pi.abort", None, Some(running.project_id), None, "ok", json!({})).await;
        Ok(())
    }

    pub async fn get_available_models(&self) -> Result<Vec<Value>, AppError> {
        self.running().await?.client.get_available_models().await.map_err(|e| self.rpc_error(e))
    }

    /// 诊断用：透传 Pi `get_state` 原样数据（`isCompacting` / `messageCount` / `thinkingLevel` …）。
    pub async fn raw_state(&self) -> Result<Value, AppError> {
        self.running().await?.client.get_state().await.map_err(|e| self.rpc_error(e))
    }

    /// 诊断信息（设置页 / health）：pid、Pi 版本、协议错误数；无进程 → 均为 null / 0。
    pub async fn diagnostics(&self) -> Value {
        let slot = self.inner.running.lock().await;
        match slot.as_ref() {
            Some(r) => json!({ "pid": r.pid, "version": r.version, "protocol_errors": r.client.protocol_errors() }),
            None => json!({ "pid": null, "version": null, "protocol_errors": 0 }),
        }
    }

    /// 重命名当前会话：`set_session_name` 写入会话文件（并广播 `session_info_changed`）。
    pub async fn rename_session(&self, state: &AppState, name: &str) -> Result<(), AppError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::validation("会话名称不能为空"));
        }
        let running = self.running().await?;
        running.client.set_session_name(name).await.map_err(|e| self.rpc_error(e))?;
        self.update(state, |s| {
            if let Some(session) = &mut s.session {
                session.name = Some(name.to_owned());
            }
        })
        .await;
        Ok(())
    }

    pub async fn get_messages(&self) -> Result<Vec<Value>, AppError> {
        self.running().await?.client.get_messages().await.map_err(|e| self.rpc_error(e))
    }

    pub async fn get_commands(&self) -> Result<Vec<Value>, AppError> {
        self.running().await?.client.get_commands().await.map_err(|e| self.rpc_error(e))
    }

    /// 选定模型 → `set_model` → 持久化为方向默认（`project.<id>.model`）；`NoModel` 且清单为空 → 400。
    pub async fn set_model(&self, state: &AppState, provider: &str, model_id: &str) -> Result<Value, AppError> {
        let running = self.running().await?;
        if provider.trim().is_empty() || model_id.trim().is_empty() {
            return Err(AppError::validation("provider 与 modelId 不能为空"));
        }
        let available = running.client.get_available_models().await.map_err(|e| self.rpc_error(e))?;
        if available.is_empty() {
            return Err(AppError::validation("没有可用模型：请先在设置页「模型」配置 provider 与 API Key，保存后等待 Pi 重启")
                .with_details(json!({ "no_models": true })));
        }
        let model = running
            .client
            .set_model(provider.trim(), model_id.trim())
            .await
            .map_err(|e| match e {
                RpcError::Remote { message, .. } => AppError::validation(message),
                other => self.rpc_error(other),
            })?;
        let r#ref = models::model_ref(&model).unwrap_or_else(|| format!("{provider}/{model_id}"));
        let key = project_model_key(running.project_id);
        let value = r#ref.clone();
        let ts = crate::util::now_iso();
        state.db.with_conn(move |c| SettingsRepo::set(c, &key, &value, &ts)).await?;
        self.update(state, |s| {
            s.model = Some(model.clone());
            if s.status == PiStatus::NoModel {
                s.status = PiStatus::Ready;
            }
        })
        .await;
        let _ = state.audit.record("pi.model.set", Some(&r#ref), Some(running.project_id), None, "ok", json!({})).await;
        Ok(model)
    }

    async fn settle_before_session_change(&self, running: &Running) -> Result<(), AppError> {
        if self.snapshot().is_streaming {
            let _ = running.client.abort().await;
        }
        Ok(())
    }

    /// 新建会话：响应 `{cancelled:false}` 不产生事件 → 以 `get_state` 确认（ADR-020）→ 重扫索引。
    pub async fn new_session(&self, state: &AppState) -> Result<SessionInfo, AppError> {
        let running = self.running().await?;
        self.settle_before_session_change(&running).await?;
        let cancelled = running.client.new_session().await.map_err(|e| self.rpc_error(e))?;
        if cancelled {
            return Err(AppError::new(ErrorCode::ActionDisabled, "新建会话被扩展取消"));
        }
        let session = self.confirm_session(&running, state).await?;
        let _ = state.audit.record("pi.session.new", None, Some(running.project_id), None, "ok", json!({ "session": session })).await;
        Ok(session)
    }

    /// 同方向切换会话：目标文件 header `cwd` 必须等于本方向工作区（ADR-005）。
    pub async fn switch_session(&self, state: &AppState, session_path: &str) -> Result<SessionInfo, AppError> {
        let running = self.running().await?;
        let project = state.require_project(running.project_id).await?;
        let path = std::path::PathBuf::from(session_path);
        session_store::ensure_session_belongs(&path, &state.workspace_for(&project))?;
        self.settle_before_session_change(&running).await?;
        let cancelled = running.client.switch_session(session_path).await.map_err(|e| self.rpc_error(e))?;
        if cancelled {
            return Err(AppError::new(ErrorCode::ActionDisabled, "切换会话被扩展取消"));
        }
        let session = self.confirm_session(&running, state).await?;
        let _ = state.audit.record("pi.session.switch", Some(session_path), Some(running.project_id), None, "ok", json!({ "session": session })).await;
        Ok(session)
    }

    async fn confirm_session(&self, running: &Running, state: &AppState) -> Result<SessionInfo, AppError> {
        let st = running.client.get_state().await.map_err(|e| self.rpc_error(e))?;
        let session = session_info_from(&st);
        self.inner.session_epoch.fetch_add(1, Ordering::SeqCst);
        let is_streaming = st["isStreaming"] == true;
        let model_key = project_model_key(running.project_id);
        let saved_model = state.db.with_conn(move |c| SettingsRepo::get(c, &model_key)).await?;
        let mut model = None;
        if let Some(saved) = saved_model.as_deref()
            && let Some((provider, id)) = models::split_model_ref(saved)
        {
            let current = st["model"].is_object().then(|| st["model"].clone());
            if current.as_ref().and_then(models::model_ref).as_deref() == Some(saved) {
                model = current;
            } else {
                match running.client.set_model(provider, id).await {
                    Ok(m) => model = Some(m),
                    Err(e) => tracing::warn!(error = %e, model = saved, "restore project model after session change failed"),
                }
            }
        }
        self.update(state, |s| {
            s.session = Some(session.clone());
            // Pi 可能在会话变化时自动选模型；这里仍只认本方向持久化的显式选择。
            s.model = model.clone();
            s.status = if is_streaming { PiStatus::Streaming } else if s.model.is_some() { PiStatus::Ready } else { PiStatus::NoModel };
            s.is_streaming = is_streaming;
        })
        .await;
        let ws = state.workspace_for(&state.require_project(running.project_id).await?);
        if let Err(e) = session_store::sync(state, running.project_id, &ws).await {
            tracing::warn!(error = %e, "session index sync failed");
        }
        Ok(session)
    }

    /// RPC 错误 → 统一 `PI_UNAVAILABLE`（Pi 自身的拒绝保留原消息）。
    fn rpc_error(&self, e: RpcError) -> AppError {
        match e {
            RpcError::Remote { message, .. } => AppError::pi_unavailable(message),
            RpcError::Timeout(command) => AppError::pi_unavailable(format!("Pi 响应 {command} 超时")),
            RpcError::Closed(reason) => AppError::pi_unavailable(reason),
        }
    }

    /// 事件路由任务消费的效果（`router_task` 调用）。
    async fn apply_effects(&self, state: AppState, project_id: i64, generation: u64, client: PiRpcClient, fx: Effects) {
        if !self.is_current(generation) {
            return;
        }
        if fx.agent_started {
            self.update(&state, |s| {
                s.status = PiStatus::Streaming;
                s.is_streaming = true;
            })
            .await;
        }
        if let Some(aborted) = fx.settled {
            self.update(&state, |s| {
                s.is_streaming = false;
                s.status = if s.model.is_some() { PiStatus::Ready } else { PiStatus::NoModel };
                if aborted {
                    s.error = None;
                }
            })
            .await;
        }
        if fx.health_tools.is_some() {
            let n = fx.health_tools;
            self.update(&state, |s| s.health_tools = n).await;
        }
        if let Some(name) = fx.session_name {
            self.update(&state, |s| {
                if let Some(session) = s.session.as_mut() {
                    session.name = name.clone();
                }
            })
            .await;
        }
        if let Some(err) = fx.extension_error {
            tracing::warn!(error = %err, "pi extension error");
            let _ = state.audit.record("pi.extension_error", None, Some(project_id), None, "error", json!({ "error": err })).await;
        }
        // 面试问答捕获（ARCH §6.6）：路由器只产出文本，落库在这里——与下面的会话索引同步同一处豁免。
        // 路由任务逐条 await 本函数，所以问答按事件顺序入库。
        if let Some(captured) = fx.interview
            && let Some(session_id) = interviews::current_session_id(&self.snapshot(), project_id)
        {
            interviews::capture::record(&state, project_id, &session_id, &captured).await;
        }
        if let Some(title) = fx.auto_title {
            let unnamed = self.snapshot().session.as_ref().and_then(|s| s.name.as_ref()).is_none();
            if unnamed {
                if let Err(e) = client.set_session_name(&title).await {
                    tracing::warn!(error = %e, "auto session name failed");
                } else {
                    self.update(&state, |s| {
                        if let Some(session) = s.session.as_mut() {
                            session.name = Some(title.clone());
                        }
                    })
                    .await;
                }
            }
        }
        if fx.rescan
            && let Ok(project) = state.require_project(project_id).await
        {
            let ws = state.workspace_for(&project);
            if let Err(e) = session_store::sync(&state, project_id, &ws).await {
                tracing::warn!(error = %e, "session index sync failed");
            }
        }
    }
}

fn session_info_from(state: &Value) -> SessionInfo {
    SessionInfo {
        id: state["sessionId"].as_str().map(str::to_owned),
        file: state["sessionFile"].as_str().map(str::to_owned),
        name: state["sessionName"].as_str().map(str::to_owned),
    }
}

/// exit watcher：等待进程退出；收到 stop 请求则等待 ≤ 5 s 后 kill；非请求的退出 → `Crashed`（§7.4）。
async fn monitor(
    mut child: Child,
    mut stop_rx: watch::Receiver<bool>,
    exited_tx: watch::Sender<Option<Option<i32>>>,
    pi: PiManager,
    state: AppState,
    project_id: i64,
    generation: u64,
) {
    let status = tokio::select! {
        status = child.wait() => status.ok(),
        _ = stop_rx.changed() => {
            match tokio::time::timeout(SHUTDOWN_GRACE, child.wait()).await {
                Ok(status) => status.ok(),
                Err(_) => {
                    tracing::warn!("pi did not exit within grace period; killing");
                    let _ = child.kill().await;
                    child.wait().await.ok()
                }
            }
        }
    };
    let requested = *stop_rx.borrow();
    let code = status.and_then(|s| s.code());
    if requested {
        let _ = exited_tx.send_replace(Some(code));
        return;
    }
    let tail = pi.crash_tail(true).await;
    let reason = match code {
        Some(c) => format!("Pi 进程意外退出（退出码 {c}）"),
        None => "Pi 进程意外终止".to_owned(),
    };
    // 意外退出：只有当前 generation 才能接管槽位、撤 token 并广播 Crashed。
    // 状态发布完成前一直持有槽位锁，保证旧 monitor 不会覆盖新进程的 Ready；
    // 完成后才发 exited，使启动失败的兜底看到的是 monitor 的结论。
    let current = {
        let mut slot = pi.inner.running.lock().await;
        let current = pi.inner.generation.load(Ordering::SeqCst) == generation
            && slot.as_ref().is_some_and(|r| r.generation == generation);
        if current {
            *slot = None;
            state.agent_tokens.revoke_project(project_id);
            pi.publish_crashed(&state, Some(project_id), reason.clone(), tail).await;
        }
        current
    };
    if current {
        PiManager::audit_crashed(&state, Some(project_id), reason).await;
    }
    let _ = exited_tx.send_replace(Some(code));
}

/// stderr 环形缓冲（尾部 200 行），供崩溃提示与设置页诊断；读到 EOF 后置 `stderr_eof = true`。
async fn tail_stderr<R: tokio::io::AsyncRead + Unpin>(
    stderr: R,
    tail: Arc<StdMutex<VecDeque<String>>>,
    eof: watch::Sender<bool>,
) {
    let mut reader = BufReader::new(stderr);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let line = String::from_utf8_lossy(&buf).trim_end().to_owned();
        if line.is_empty() {
            continue;
        }
        let mut tail = tail.lock().expect("stderr tail poisoned");
        if tail.len() == STDERR_TAIL_LINES {
            tail.pop_front();
        }
        tail.push_back(line);
    }
    let _ = eof.send_replace(true);
}

/// 订阅 Pi 事件：透传 `agent.event`，再把路由效果应用到状态机 / 会话索引（§6.6）。
async fn router_task(pi: PiManager, state: AppState, project_id: i64, generation: u64, client: PiRpcClient) {
    let mut rx = client.events();
    let mut router = PiEventRouter::new();
    let mut epoch = pi.inner.session_epoch.load(Ordering::SeqCst);
    loop {
        let event = match rx.recv().await {
            Ok(v) => v,
            Err(broadcast::error::RecvError::Lagged(n)) => {
                tracing::warn!(n, "agent event receiver lagged");
                continue;
            }
            Err(broadcast::error::RecvError::Closed) => break,
        };
        if !pi.is_current(generation) {
            break;
        }
        let now_epoch = pi.inner.session_epoch.load(Ordering::SeqCst);
        if now_epoch != epoch {
            epoch = now_epoch;
            router.reset_session();
        }
        state.bus.publish(bus::KIND_AGENT_EVENT, Some(project_id), event.clone());
        let fx = router.on_event(&event);
        pi.apply_effects(state.clone(), project_id, generation, client.clone(), fx).await;
    }
}
