//! `AppState`（ARCH §5.1 `state`）：所有 handler 共享的句柄集合，全部字段可廉价 Clone。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, RwLock, watch};

use crate::agent::PiManager;
use crate::audit::AuditService;
use crate::browser::BrowserInstances;
use crate::browser_lock::BrowserLock;
use crate::bus::EventBus;
use crate::config::{EnvConfig, Paths};
use crate::env_detect::EnvReport;
use crate::error::AppError;
use crate::mcp::confirm::ConfirmationStore;
use crate::mcp::TokenRegistry;
use crate::storage::repos::projects::{Project, ProjectRepo};
use crate::storage::repos::settings::{SettingsRepo, KEY_CURRENT_PROJECT};
use crate::storage::Db;
use crate::tasks::events::TaskEventBus;
use crate::tasks::logs::TaskLogs;
use crate::tasks::queue::TaskQueue;
use crate::tasks::sidecar::SidecarClient;
use crate::zhipin::cookies::CookieJar;
use crate::zhipin::http::ZhipinClient;

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<EnvConfig>,
    pub paths: Arc<Paths>,
    pub db: Db,
    pub bus: EventBus,
    pub audit: Arc<AuditService>,
    pub env_report: Arc<RwLock<EnvReport>>,
    pub shutdown: Shutdown,
    /// 实际监听端口（`BOSSAGENT_PORT=0` 时由系统分配）。
    pub actual_port: u16,
    /// 确认票据（内存态，ADR-008）。
    pub confirm: Arc<ConfirmationStore>,
    /// Pi 方向 token → McpScope（内存态，ADR-010）。
    pub agent_tokens: Arc<TokenRegistry>,
    /// 同一时刻唯一的 Pi 进程及其状态机（ARCH §6.9）。
    pub pi: PiManager,
    /// Python sidecar 句柄（常驻；未拉起时所有命令返回 `SIDECAR_UNAVAILABLE`）。任务启动前经
    /// [`crate::tasks::service::ensure_sidecar`] 检查，未运行 / 已关闭时重新拉起并整体替换（故用读写锁）。
    pub sidecar: Arc<RwLock<SidecarClient>>,
    /// 任务体时限：登录硬上限 · `stop` 确认期限 · 租约续期间隔（测试可缩短）。
    pub task_limits: crate::tasks::service::TaskLimits,
    /// 串行任务队列：同一时刻最多一个登录 / 采集任务（ARCH §8.2）。
    pub tasks: Arc<TaskQueue>,
    /// 全局任务事件总线（`/ws/tasks`、`GET /api/tasks/events`，ARCH §8.1）。
    pub task_events: Arc<TaskEventBus>,
    /// 任务日志环形缓冲 + 文件（ARCH §8.2）。
    pub task_logs: Arc<TaskLogs>,
    /// 全局浏览器互斥锁：登录 / 采集 / 页面写全部 `try_acquire`，忙即 409（ARCH §8.3、ADR-007）。
    pub browser_lock: Arc<BrowserLock>,
    /// 由本应用启动的 Chrome 实例登记（ARCH §4.4）；只结束已登记的 pid。
    pub browsers: Arc<BrowserInstances>,
    /// 本机回环 HTTP 客户端（CDP `/json/version` 探测）：无代理、无重定向、无 cookie，1 s 超时。
    /// BOSS HTTPS 读请求另用 `zhipin` 的客户端。
    pub http: reqwest::Client,
    /// BOSS wapi 读客户端（`getUserInfo`、筛选项元数据）：固定 UA、不跟随重定向、读重试（ADR-023）。
    pub zhipin: Arc<ZhipinClient>,
    /// 方向级 Cookie 桶：值仅内存，按方向隔离，不跨方向回退（ARCH §11.5）。
    pub cookies: Arc<CookieJar>,
    /// 应用内扫码任务的一次性 Cookie 提交项；值只经内存通道，不入库。
    pub in_app_logins: Arc<crate::tasks::login::InAppLoginRegistry>,
    /// CDP 探测缓存（`GET /api/health` 轮询，2 s）；预检不走缓存。
    pub cdp_probe: Arc<crate::browser::cdp::ProbeCache>,
    /// 档案变更后的岗位重评调度（每方向去抖 500 ms，ADR-013 方案 b）。
    pub rescore: Arc<crate::profile::rescore::RescoreScheduler>,
    /// 定制简历保存互斥：数据库提交、文件写入与路径回填必须按同一 revision 顺序完成。
    pub tailored_save_lock: Arc<Mutex<()>>,
    /// 面试写互斥：创建、完成、放弃与快捷动作的数据库写入串行执行（同一方向至多一场 active 面试）。
    /// 持锁期间只做数据库写入，不跨 `pi.prompt` 持锁（它要等 Pi 路由循环送回响应）。
    pub interview_lock: Arc<Mutex<()>>,
    /// 平台写执行器：所有招呼 / 消息 / 换微信的唯一执行入口（串行；ARCH §10.2、§10.7）。
    pub executor: Arc<crate::messaging::PlatformWriteExecutor>,
    /// 持久化熔断的内存镜像（`send` / `page_write`）；启动时从设置读回，重启不自动解除（ARCH §8.4）。
    pub breaker: Arc<crate::zhipin::breaker::CircuitBreaker>,
    /// 本应用拉起的 ChromeDriver（ARCH §9.7）：页面通道附加到已登记 Chrome 前保证它可用；退出时结束。
    pub driver: Arc<crate::browser::driver::DriverManager>,
}

impl AppState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: EnvConfig,
        paths: Paths,
        db: Db,
        audit: AuditService,
        env_report: EnvReport,
        actual_port: u16,
        shutdown: Shutdown,
        sidecar: SidecarClient,
        driver: Arc<crate::browser::driver::DriverManager>,
    ) -> Self {
        Self {
            cfg: Arc::new(cfg),
            paths: Arc::new(paths),
            db,
            bus: EventBus::new(),
            audit: Arc::new(audit),
            env_report: Arc::new(RwLock::new(env_report)),
            shutdown,
            actual_port,
            confirm: Arc::new(ConfirmationStore::new()),
            agent_tokens: Arc::new(TokenRegistry::new()),
            pi: PiManager::new(),
            sidecar: Arc::new(RwLock::new(sidecar)),
            task_limits: crate::tasks::service::TaskLimits::default(),
            tasks: Arc::new(TaskQueue::new()),
            task_events: Arc::new(TaskEventBus::new()),
            task_logs: Arc::new(TaskLogs::new()),
            browser_lock: BrowserLock::new(),
            browsers: Arc::new(BrowserInstances::new()),
            http: crate::zhipin::http::loopback_client(Duration::from_secs(1), Duration::from_millis(500)),
            zhipin: Arc::new(ZhipinClient::new()),
            cookies: Arc::new(CookieJar::new()),
            in_app_logins: Arc::new(crate::tasks::login::InAppLoginRegistry::new()),
            cdp_probe: Arc::new(crate::browser::cdp::ProbeCache::new(Duration::from_secs(2))),
            rescore: Arc::new(crate::profile::rescore::RescoreScheduler::new()),
            tailored_save_lock: Arc::new(Mutex::new(())),
            interview_lock: Arc::new(Mutex::new(())),
            executor: Arc::new(crate::messaging::PlatformWriteExecutor::production()),
            breaker: Arc::new(crate::zhipin::breaker::CircuitBreaker::new()),
            driver,
        }
    }

    pub fn origin_whitelist(&self) -> Vec<String> {
        self.cfg.allowed_origins(self.actual_port)
    }

    pub fn expected_host(&self) -> String {
        format!("127.0.0.1:{}", self.actual_port)
    }

    pub fn backend_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.actual_port)
    }

    /// `<HOME>/<workspace_dir>`。
    pub fn workspace_for(&self, project: &Project) -> PathBuf {
        self.paths.home.join(&project.workspace_dir)
    }

    pub async fn current_project_id(&self) -> Result<Option<i64>, AppError> {
        self.db.with_conn(SettingsRepo::current_project).await
    }

    pub async fn current_project(&self) -> Result<Option<Project>, AppError> {
        let Some(id) = self.current_project_id().await? else {
            return Ok(None);
        };
        self.db.with_conn(move |c| ProjectRepo::get(c, id)).await
    }

    /// 当前方向不存在（从未创建或被删除）→ 404。
    pub async fn require_current_project(&self) -> Result<Project, AppError> {
        self.current_project()
            .await?
            .ok_or_else(|| AppError::not_found("尚未选择求职方向，请先创建"))
    }

    pub async fn require_project(&self, id: i64) -> Result<Project, AppError> {
        self.db
            .with_conn(move |c| ProjectRepo::get(c, id))
            .await?
            .ok_or_else(|| AppError::not_found(format!("方向 {id} 不存在")))
    }

    pub async fn set_current_project(&self, id: i64) -> Result<(), AppError> {
        let ts = crate::util::now_iso();
        self.db
            .with_conn(move |c| {
                SettingsRepo::set(c, KEY_CURRENT_PROJECT, &id.to_string(), &ts)
            })
            .await
    }
}

/// 优雅关闭信号：`POST /api/system/shutdown` 与 Ctrl+C 共用（ARCH §7.1、ADR-023）。停止任务不经过这里。
#[derive(Clone)]
pub struct Shutdown {
    tx: watch::Sender<bool>,
}

impl Shutdown {
    pub fn channel() -> (Self, watch::Receiver<bool>) {
        let (tx, rx) = watch::channel(false);
        (Self { tx }, rx)
    }

    pub fn trigger(&self) {
        // `send` 在无接收方时是空操作；用 `send_replace` 保证稍后创建的接收方也能看到
        self.tx.send_replace(true);
    }

    /// 订阅关闭信号（已触发时立即就绪）。
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        let mut rx = self.tx.subscribe();
        rx.borrow_and_update();
        rx
    }
}
