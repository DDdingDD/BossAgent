//! 采集任务执行器（ARCH §7.6、§8.3、§9.6；PRD F-02-03 / F-02-05，AC-02-2/3/7/8、AC-09-3）。
//!
//! [`start_collection`]：配置非空（400 `VALIDATION`）→ 登录态门禁 `can_collect`（409 `LOGIN_REQUIRED`，AC-09-3）→
//! 保证 sidecar → reserve 槽位 → `try_acquire(Collection)` → CDP 预检 → 插 `queued` 行 → 发事件 → launch → spawn 任务体
//!（ADR-023 时序）。任务体经 [`service::dispatch_sidecar`] 驱动 sidecar `collect`，每个 `jobs_batch` 到达即入库
//!（[`ingest`]）并发 `jobs.updated`；终态前处理 sidecar 指向的 partial 文件（停止时尚未发出的岗位）并复核账号
//!（[`refresh_bucket`]）。
//!
//! [`start_process_partial`]（断点续采，P1）：同一时序与登录态门禁（配置不要求关键词 / 城市），下发 `process_partial`
//! 让 sidecar 读取上次留下的快照——详情完整者直接回传，待补详情逐条打开详情页补全后回传，批次同样即时入库。
//! 全部处理完（`done` 不带 `partial_file`）就删除快照；仍有待补 / 被停止时 sidecar 重写快照并保留，下次可再续。
//!
//! sidecar 输出一律不可信：每条岗位经 `JobItem::parse` + `normalize` 校验，partial 文件须在方向工作区内且有大小上限。
//! 已入库岗位（最近 5000 条）以 `existing_job_ids` 下发，sidecar 对命中项只发列表字段（`desc` 为空），这里用库中 JD
//! 补齐后再评分，粗评分不会因缺 JD 退化；评分带上已确认档案的画像（`profile::summary`），入库即与档案一致。
//! Cookie 值只在 [`refresh_bucket`] 内经过内存，不进日志 / 审计 / 任何响应。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Value};

use crate::bus::KIND_JOBS_UPDATED;
use crate::browser::cdp::{self, Preflight};
use crate::browser_lock::{LockKind, Owner};
use crate::error::{AppError, ErrorCode};
use crate::jobs::config::{self, CollectionConfig};
use crate::jobs::normalize::{normalize, NewJob, RejectReason};
use crate::scoring::coarse::ProfileSummary;
use crate::state::AppState;
use crate::storage::repos::jobs::{JobRepo, EXISTING_CAP};
use crate::storage::repos::projects::Project;
use crate::storage::repos::tasks::TaskRow;
use crate::tasks::login::{self, BindOutcome};
use crate::tasks::queue::{Progress, TaskKind};
use crate::tasks::service::{self, BatchSink, Finish, Outcome, TaskRunCtx, TaskView};
use crate::tasks::sidecar::{DoneOutcome, JobItem, SidecarClient, SidecarCommand};
use crate::util::{fingerprint, normalize_path, now_iso};
use crate::zhipin::cookies::CookieBucket;

/// 审计 action：启动采集任务。
pub const AUDIT_COLLECTION_START: &str = "collection.start";
/// 审计 action：启动断点续采任务（`process_partial`）。
pub const AUDIT_PROCESS_PARTIAL: &str = "collection.process_partial";
/// 断点续采任务在 `TaskView.params.mode` 里的标记（采集任务不带此键；两者 `kind` 都是 `collection`）。
pub const MODE_PROCESS_PARTIAL: &str = "process_partial";
/// 断点快照文件名（sidecar `boss_crawler.PARTIAL_FILE_NAME`，位于方向工作区）。
pub const PARTIAL_FILE_NAME: &str = "crawl_partial.json";
/// partial 文件读取上限（sidecar 输出不可信；单次采集 ≤ 500 条岗位的 JSON 远小于此）。
pub const PARTIAL_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// 解析失败说明进任务日志的截断长度（serde 的错误文本可能带原始值）。
const INVALID_MESSAGE_CHARS: usize = 200;

/// 入库统计（`tasks.stats.ingest`）。`received = accepted + rejected + duplicates`，`accepted = inserted + updated`，
/// `rejected = invalid + incomplete + blacklist + other`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct IngestStats {
    /// sidecar 发来的条目数（含不合法 / 重复）。
    pub received: u32,
    /// 入库条数 = inserted + updated。
    pub accepted: u32,
    /// 未入库条数。
    pub rejected: u32,
    pub inserted: u32,
    pub updated: u32,
    /// 已入库岗位只带列表字段、用库中 JD 补齐后入库的条数。
    pub refreshed: u32,
    pub rejected_invalid: u32,
    pub rejected_incomplete: u32,
    pub rejected_blacklist: u32,
    pub rejected_other: u32,
    /// 同一批内重复出现的 `boss_job_id`（只处理第一条）。
    pub duplicates: u32,
}

impl IngestStats {
    /// 累加另一批的统计。
    pub fn add(&mut self, other: &IngestStats) {
        *self = IngestStats {
            received: self.received + other.received,
            accepted: self.accepted + other.accepted,
            rejected: self.rejected + other.rejected,
            inserted: self.inserted + other.inserted,
            updated: self.updated + other.updated,
            refreshed: self.refreshed + other.refreshed,
            rejected_invalid: self.rejected_invalid + other.rejected_invalid,
            rejected_incomplete: self.rejected_incomplete + other.rejected_incomplete,
            rejected_blacklist: self.rejected_blacklist + other.rejected_blacklist,
            rejected_other: self.rejected_other + other.rejected_other,
            duplicates: self.duplicates + other.duplicates,
        };
    }
}

/// 一条未入库岗位（任务日志逐条 warn）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Rejection {
    pub id: String,
    pub code: &'static str,
    pub message: String,
}

/// 拒绝类别（对应 `rejected_*` 计数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RejectKind {
    Invalid,
    IncompleteDetail,
    Blacklist,
    Other,
}

impl RejectKind {
    fn of(reason: &RejectReason) -> Self {
        match reason {
            RejectReason::IncompleteDetail => Self::IncompleteDetail,
            RejectReason::Blacklist(_) => Self::Blacklist,
            RejectReason::BlankId | RejectReason::Missing(_) | RejectReason::TooLong(_) => Self::Other,
        }
    }

    fn count(self, stats: &mut IngestStats) {
        match self {
            Self::Invalid => stats.rejected_invalid += 1,
            Self::IncompleteDetail => stats.rejected_incomplete += 1,
            Self::Blacklist => stats.rejected_blacklist += 1,
            Self::Other => stats.rejected_other += 1,
        }
    }
}

/// [`prepare`] 的结果：待 upsert 的岗位、本批统计与拒绝明细。
#[derive(Debug, Default)]
pub struct Prepared {
    pub jobs: Vec<NewJob>,
    pub stats: IngestStats,
    pub rejected: Vec<Rejection>,
}

fn reject(prepared: &mut Prepared, id: &str, code: &'static str, kind: RejectKind, message: impl Into<String>) {
    prepared.rejected.push(Rejection { id: id.to_owned(), code, message: message.into() });
    prepared.stats.rejected += 1;
    kind.count(&mut prepared.stats);
}

/// 校验并规范化一批 sidecar 条目（纯函数，单条失败不影响同批其他条目）。
/// `known` = 已入库岗位的 `boss_job_id → JD`：命中 `existing_job_ids` 的条目 sidecar 只发列表字段（`desc` 为空），
/// 这里补上库中 JD 再评分（FAST 路径，ARCH §8.3）。`profile` = 已确认档案的画像：入库即按画像评分（PRD §3.2）。
pub fn prepare(items: &[Value], cfg: &CollectionConfig, known: &HashMap<String, String>, profile: Option<&ProfileSummary>) -> Prepared {
    let mut prepared = Prepared::default();
    let mut seen = HashSet::new();
    for raw in items {
        prepared.stats.received += 1;
        let mut item = match JobItem::parse(raw) {
            Ok(item) => item,
            Err(reason) => {
                let id = raw_id(raw).unwrap_or_default();
                let reason: String = reason.chars().take(INVALID_MESSAGE_CHARS).collect();
                reject(&mut prepared, &id, "INVALID", RejectKind::Invalid, reason);
                continue;
            }
        };
        let id = item.boss_job_id.trim().to_owned();
        if !seen.insert(id.clone()) {
            prepared.stats.duplicates += 1;
            continue;
        }
        let mut filled = false;
        if item.desc.trim().is_empty()
            && let Some(desc) = known.get(&id).filter(|desc| !desc.trim().is_empty())
        {
            item.desc = desc.clone();
            filled = true;
        }
        match normalize(&item, cfg, profile) {
            Ok(job) => {
                prepared.stats.refreshed += u32::from(filled);
                prepared.jobs.push(job);
            }
            Err(reason) => reject(&mut prepared, &id, reason.code(), RejectKind::of(&reason), reason.message()),
        }
    }
    prepared
}

/// 条目里的 `boss_job_id`（修剪；缺失 / 非字符串 / 空白 → `None`），用于日志与查库。
fn raw_id(raw: &Value) -> Option<String> {
    raw["boss_job_id"].as_str().map(str::trim).filter(|id| !id.is_empty()).map(str::to_owned)
}

/// 一批岗位入库（单事务）：空 JD 条目先查库中 JD → [`prepare`] → upsert → 发 `jobs.updated`（有新增 / 更新时）。
/// 数据库失败返回 `Err`（任务以此失败，已入库的前几批保留）；单条不合法只计拒绝。
pub async fn ingest(state: &AppState, project_id: i64, items: &[Value], cfg: &CollectionConfig) -> Result<(IngestStats, Vec<Rejection>), AppError> {
    // 连接在阻塞线程上使用：条目与配置按值搬入（一批 ≤ 20 条）
    let (items, cfg) = (items.to_vec(), cfg.clone());
    let (stats, rejected) = state
        .db
        .with_conn(move |c| {
            let blank: Vec<String> = items
                .iter()
                .filter(|raw| raw["desc"].as_str().is_none_or(|desc| desc.trim().is_empty()))
                .filter_map(raw_id)
                .collect();
            let refs: Vec<&str> = blank.iter().map(String::as_str).collect();
            let mut known = HashMap::new();
            for id in JobRepo::existing_boss_ids(c, project_id, &refs)? {
                if let Some(row) = JobRepo::get_by_boss_id(c, project_id, &id)? {
                    known.insert(id, row.description);
                }
            }
            let profile = crate::profile::summary::confirmed_summary(c, project_id)?;
            let mut prepared = prepare(&items, &cfg, &known, profile.as_ref());
            let upsert = JobRepo::upsert_batch(c, project_id, &prepared.jobs, &now_iso())?;
            prepared.stats.inserted = upsert.inserted;
            prepared.stats.updated = upsert.updated;
            prepared.stats.accepted = upsert.inserted + upsert.updated;
            Ok((prepared.stats, prepared.rejected))
        })
        .await?;
    if stats.accepted > 0 {
        state.bus.publish(KIND_JOBS_UPDATED, Some(project_id), json!({ "reason": "collection", "inserted": stats.inserted, "updated": stats.updated, "rejected": stats.rejected }));
    }
    Ok((stats, rejected))
}

/// 入库结果写任务日志：一行汇总 + 每条拒绝一行 warn。
fn log_ingest(state: &AppState, ctx: &TaskRunCtx, source: &str, stats: &IngestStats, rejected: &[Rejection]) {
    let file = ctx.log_file.as_deref();
    service::append_log(
        state,
        ctx.task_id,
        ctx.project_id,
        file,
        "info",
        &format!("{source}入库 {} 条：新增 {}、更新 {}、拒绝 {}", stats.accepted, stats.inserted, stats.updated, stats.rejected),
        None,
        None,
    );
    for r in rejected {
        let id = if r.id.is_empty() { "?" } else { r.id.as_str() };
        service::append_log(state, ctx.task_id, ctx.project_id, file, "warn", &format!("岗位 {id} 未入库：{}（{}）", r.message, r.code), None, None);
    }
}

/// 采集任务的批次处理方：每批入库 → 任务日志 → 累计进度 → `task.update`。
struct CollectionSink {
    state: AppState,
    cfg: CollectionConfig,
    total: IngestStats,
}

impl BatchSink for CollectionSink {
    async fn on_batch(&mut self, ctx: &mut TaskRunCtx, items: Vec<Value>) -> Result<(), AppError> {
        let (stats, rejected) = ingest(&self.state, ctx.project_id, &items, &self.cfg).await?;
        log_ingest(&self.state, ctx, "批次", &stats, &rejected);
        self.total.add(&stats);
        ctx.progress.inserted = self.total.inserted;
        ctx.progress.updated = self.total.updated;
        ctx.progress.rejected = self.total.rejected;
        self.state.tasks.set_progress(ctx.task_id, ctx.progress);
        if let Ok(view) = service::view_of(&self.state, ctx.task_id).await {
            service::publish_update(&self.state, &view);
        }
        Ok(())
    }
}

/// sidecar 在 `done.partial_file` 指向的断点文件（`<workspace>/crawl_partial.json`，ARCH §9.6）。
#[derive(Debug)]
struct PartialFile {
    jobs: Vec<Value>,
    pending_details: u32,
    /// 相对 HOME 的路径（进 `stats.partial_file`，供 `process_partial` 继续处理）。
    rel_path: String,
}

/// 读取并校验 partial 文件（sidecar 输出不可信）：必须是方向工作区内的文件、不超过 `max_bytes`、
/// 结构为 `{jobs: [...], pending_details: [...]}`。失败原因只进日志，不让任务失败。
fn load_partial(state: &AppState, project_id: i64, file: &str, max_bytes: u64) -> Result<PartialFile, String> {
    let file = file.trim();
    if !Path::new(file).is_absolute() {
        return Err(format!("partial_file 不是绝对路径，已忽略：{file}"));
    }
    let path = normalize_path(Path::new(file));
    if !path.starts_with(normalize_path(&state.paths.project_workspace(project_id))) {
        return Err(format!("partial_file 不在方向工作区内，已忽略：{file}"));
    }
    let meta = std::fs::metadata(&path).map_err(|e| format!("读取 partial_file 失败：{e}"))?;
    if !meta.is_file() {
        return Err(format!("partial_file 不是文件，已忽略：{file}"));
    }
    if meta.len() > max_bytes {
        return Err(format!("partial_file 超过 {} 字节上限，已忽略", max_bytes));
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("读取 partial_file 失败：{e}"))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("partial_file 不是合法 JSON：{e}"))?;
    let jobs = v["jobs"].as_array().cloned().ok_or("partial_file 缺少 jobs 数组，已忽略")?;
    let pending_details = v["pending_details"].as_array().map_or(0, Vec::len) as u32;
    let rel_path = path
        .strip_prefix(normalize_path(&state.paths.home))
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| file.to_owned());
    Ok(PartialFile { jobs, pending_details, rel_path })
}

/// ADR-023 入队时序的后半段（采集与断点续采共用）：reserve 槽位 → `try_acquire(Collection)` → CDP 预检 →
/// 插 `queued` 行 → 发事件 → launch。`params` 以预检结论（`reuse_instance`）补全后入行；早期失败按逆序释放。
/// 返回任务行与任务体上下文（锁守卫与槽位随之交给任务体）。
async fn enqueue_browser_task(state: &AppState, project: &Project, port: u16, params: impl FnOnce(bool) -> Value) -> Result<(TaskRow, TaskRunCtx), AppError> {
    let project_id = project.id;
    // 声明顺序即释放顺序：slot 先声明后释放，guard 后声明先释放
    let slot = state.tasks.reserve()?;
    let mut guard = match state.browser_lock.try_acquire(Owner::new(LockKind::Collection, project_id, None, None), &state.task_events) {
        Ok(guard) => guard,
        Err(e) => return Err(e),
    };
    let preflight = match cdp::preflight(state, port, project_id).await {
        Ok(p) => p,
        Err(e) => return Err(e),
    };
    let row = service::enqueue(state, project, TaskKind::Collection, params(matches!(preflight, Preflight::Ours(_)))).await?;
    guard.set_task_id(row.id);
    let cancel = service::launch(state, &slot, &row, TaskKind::Collection).await;
    let ctx = TaskRunCtx {
        task_id: row.id,
        project_id,
        kind: TaskKind::Collection,
        log_file: row.log_path.as_ref().map(|rel| state.paths.home.join(rel)),
        cdp_port: port,
        profile_dir: login::profile_dir(state, project_id),
        cancel,
        progress: Progress::default(),
        cookie_expires_at: None,
        cookies: None,
        lock: guard,
        slot,
    };
    Ok((row, ctx))
}

/// `POST /api/tasks/collection`：登录态与配置门禁通过后按 ADR-023 时序入队并 spawn 任务体，返回 `running` 视图。
/// 同步错误：400 `VALIDATION`（关键词 / 城市为空）· 409 `LOGIN_REQUIRED` · 503 `SIDECAR_UNAVAILABLE` · 409 `TASK_RUNNING` ·
/// 409 `BROWSER_BUSY` · 409 `CDP_PORT_IN_USE`。登录 / 采集不自动重试（ADR-023）。
pub async fn start_collection(state: &AppState, project_id: i64) -> Result<TaskView, AppError> {
    let project = state.require_project(project_id).await?;
    let cfg = config::parse_lenient_json(&project.config_json);
    config::validate_for_start(&cfg).map_err(AppError::field_errors)?;

    // 登录态门禁（AC-09-3）：Missing / Expired 都不启动，提示先登录；RefreshRecommended 仍可采集
    let snapshot = login::login_snapshot(state, project_id).await;
    if !snapshot.can_collect {
        return Err(AppError::login_required(snapshot.status));
    }

    let port = cdp::cdp_port(state).await;
    let sidecar = service::ensure_sidecar(state).await?;
    let existing = state.db.with_conn(move |c| JobRepo::boss_ids(c, project_id, EXISTING_CAP)).await?;

    let keywords = cfg.keywords.clone();
    let cities: Vec<String> = cfg.cities.keys().cloned().collect();
    let max_jobs = cfg.limits.max_jobs;
    let filters: BTreeMap<&str, &str> = config::FILTER_KEYS.iter().filter_map(|k| cfg.filters.get(k).filter(|v| !v.is_empty()).map(|v| (*k, v))).collect();
    let (row, ctx) = enqueue_browser_task(state, &project, port, |reuse| {
        json!({
            "port": port,
            "reuse_instance": reuse,
            "keywords": keywords,
            "cities": cities,
            "filters": filters,
            "limits": config::sidecar_limits(&cfg.limits),
            "existing_jobs": existing.len(),
        })
    })
    .await?;
    let view = service::task_view(state, row.clone());
    tokio::spawn(run_collection(state.clone(), ctx, sidecar, cfg, existing));

    // 审计尽力而为：任务已在跑，失败只记日志
    let detail = json!({ "keywords": keywords, "cities": cities, "max_jobs": max_jobs });
    if let Err(e) = state.audit.record(AUDIT_COLLECTION_START, Some(&row.id.to_string()), Some(project_id), Some(&fingerprint(&row.params_json)), "ok", detail).await {
        tracing::warn!(task_id = row.id, error = %e, "audit collection.start failed");
    }
    Ok(view)
}

/// `POST /api/tasks/collection/process-partial {file?}`（PRD F-02-05 / AC-02-7）：让 sidecar 继续处理上次快照里未入库的岗位。
/// `file` 缺省为方向工作区的 `crawl_partial.json`，否则须是方向工作区内、相对 HOME 的路径（上次 `stats.partial_file` 原样回传）。
/// 同步错误：404（没有快照）· 400 `VALIDATION`（路径越界 / 结构或大小不合法）· 409 `LOGIN_REQUIRED`（补详情要打开详情页）·
/// 其余同采集。配置不要求关键词 / 城市：入库仍按配置的黑名单与评分口径。
pub async fn start_process_partial(state: &AppState, project_id: i64, file: Option<&str>) -> Result<TaskView, AppError> {
    let project = state.require_project(project_id).await?;
    let cfg = config::parse_lenient_json(&project.config_json);
    let (path, rel_path, pending) = resolve_partial(state, project_id, file)?;
    let snapshot = login::login_snapshot(state, project_id).await;
    if !snapshot.can_collect {
        return Err(AppError::login_required(snapshot.status));
    }

    let port = cdp::cdp_port(state).await;
    let sidecar = service::ensure_sidecar(state).await?;
    let (row, ctx) = enqueue_browser_task(state, &project, port, |reuse| {
        json!({ "mode": MODE_PROCESS_PARTIAL, "file": rel_path, "pending_details": pending, "port": port, "reuse_instance": reuse })
    })
    .await?;
    let view = service::task_view(state, row.clone());
    tokio::spawn(run_process_partial(state.clone(), ctx, sidecar, cfg, path, rel_path.clone(), pending));

    // 审计尽力而为：任务已在跑，失败只记日志
    let detail = json!({ "file": rel_path, "pending_details": pending });
    if let Err(e) = state.audit.record(AUDIT_PROCESS_PARTIAL, Some(&row.id.to_string()), Some(project_id), Some(&fingerprint(&row.params_json)), "ok", detail).await {
        tracing::warn!(task_id = row.id, error = %e, "audit collection.process_partial failed");
    }
    Ok(view)
}

/// 解析 `process-partial` 的 `file`（用户输入不可信）：缺省 = 方向工作区的 [`PARTIAL_FILE_NAME`]；给了则须是相对 HOME 的
/// 路径且落在方向工作区内（防 `..` 越界到其他方向）。不存在 → 404；结构 / 大小不合法 → 400 `VALIDATION`。
/// 返回绝对路径、相对 HOME 的 `/` 分隔路径（进 `params.file`）与待补详情条数。
fn resolve_partial(state: &AppState, project_id: i64, file: Option<&str>) -> Result<(PathBuf, String, u32), AppError> {
    let workspace = normalize_path(&state.paths.project_workspace(project_id));
    let file = file.map(str::trim).filter(|f| !f.is_empty());
    let path = match file {
        Some(rel) => {
            if Path::new(rel).is_absolute() {
                return Err(AppError::validation(format!("file 必须是相对 HOME 的路径（上次任务的 stats.partial_file）：{rel}")));
            }
            let path = normalize_path(&state.paths.home.join(rel));
            if !path.starts_with(&workspace) {
                return Err(AppError::validation(format!("file 必须是方向工作区内的断点快照：{rel}")));
            }
            path
        }
        None => workspace.join(PARTIAL_FILE_NAME),
    };
    if !path.is_file() {
        let name = file.unwrap_or(PARTIAL_FILE_NAME);
        return Err(AppError::not_found(format!("没有可继续处理的断点快照：{name}")));
    }
    let text = path.to_string_lossy().into_owned();
    let partial = load_partial(state, project_id, &text, PARTIAL_MAX_BYTES).map_err(AppError::validation)?;
    Ok((path, partial.rel_path, partial.pending_details))
}

/// 采集任务体：下发 `collect` → 事件循环（批次由 [`CollectionSink`] 入库）→ 终态收尾。6 h 硬上限由 [`service::dispatch_sidecar`] 兜底。
async fn run_collection(state: AppState, ctx: TaskRunCtx, sidecar: SidecarClient, cfg: CollectionConfig, existing: Vec<String>) {
    let (keywords, cities, max_jobs) = (cfg.keywords.len(), cfg.cities.len(), cfg.limits.max_jobs);
    let intro = format!("采集任务开始：{keywords} 个关键词 × {cities} 个城市，本次最多抓取 {max_jobs} 个岗位；CDP 端口 {}；已入库 {} 条岗位只刷新列表字段", ctx.cdp_port, existing.len());
    let cmd = SidecarCommand::Collect {
        id: format!("collect-{}", ctx.task_id),
        chrome_profile: ctx.profile_dir.clone(),
        port: ctx.cdp_port,
        keywords: cfg.keywords.clone(),
        cities: cfg.cities.clone(),
        filters: config::sidecar_filters(&cfg.filters),
        limits: config::sidecar_limits(&cfg.limits),
        existing_job_ids: existing,
    };
    run_job(state, ctx, sidecar, cfg, cmd, intro, None).await;
}

/// 断点续采任务体：下发 `process_partial`（带 profile 与端口，sidecar 复用或附着 Chrome 补详情）→ 事件循环（批次同样
/// 即时入库）→ 终态收尾（全部处理完则删除快照）。
async fn run_process_partial(state: AppState, ctx: TaskRunCtx, sidecar: SidecarClient, cfg: CollectionConfig, file: PathBuf, rel_path: String, pending: u32) {
    let intro = format!("断点续采任务开始：读取 {rel_path}，待补详情 {pending} 条；CDP 端口 {}", ctx.cdp_port);
    let cmd = SidecarCommand::ProcessPartial {
        id: format!("process-partial-{}", ctx.task_id),
        file: file.clone(),
        chrome_profile: Some(ctx.profile_dir.clone()),
        port: Some(ctx.cdp_port),
    };
    run_job(state, ctx, sidecar, cfg, cmd, intro, Some(&file)).await;
}

/// 采集 / 断点续采任务体共用：首行日志 → 下发命令 → 事件循环 → 终态收尾。
/// `partial_input` 为断点续采读取的快照（全部处理完时删除；采集任务为 `None`）。
async fn run_job(state: AppState, mut ctx: TaskRunCtx, sidecar: SidecarClient, cfg: CollectionConfig, cmd: SidecarCommand, intro: String, partial_input: Option<&Path>) {
    let (task_id, project_id) = (ctx.task_id, ctx.project_id);
    service::append_log(&state, task_id, project_id, ctx.log_file.as_deref(), "info", &intro, None, None);
    let mut sink = CollectionSink { state: state.clone(), cfg, total: IngestStats::default() };
    let outcome = service::dispatch_sidecar(&state, sidecar.clone(), cmd, &mut ctx, state.task_limits.collection_timeout, &mut sink).await;
    let finish = match outcome {
        Outcome::Done(done) => conclude(&state, &mut ctx, &sink.cfg, &mut sink.total, done, false, partial_input).await,
        Outcome::Cancelled(done) => conclude(&state, &mut ctx, &sink.cfg, &mut sink.total, done, true, partial_input).await,
        Outcome::Error(e) => {
            let code = service::failure_code(&e);
            // sidecar 未确认停止 / 输出不可信：结束它，下次任务由 ensure_sidecar 重新拉起（已登记 Chrome 保留供接管）
            let restart = matches!(code, service::ERROR_STOP_TIMEOUT | service::ERROR_SIDECAR_PROTOCOL | service::ERROR_SIDECAR_EVENT_LOST);
            if restart && let Err(err) = sidecar.shutdown().await {
                tracing::warn!(task_id, code, error = %err, "sidecar shutdown after task failure failed");
            }
            // 登录态已失效：作废方向登录态（回到 missing），下次启动 409 引导重新登录（AC-09-3）
            if code == "COOKIE_EXPIRED" {
                login::invalidate_login(&state, project_id).await;
            }
            // WorkerError 已把 flush 后仍未发出的岗位与待补详情写入快照；校验后入库并暴露续采入口，任务仍保持 failed。
            let partial = match e.details["detail"]["partial_file"].as_str() {
                Some(file) => absorb_partial(&state, &ctx, &sink.cfg, &mut sink.total, file).await,
                None => None,
            };
            Finish::failed_with(e, failure_stats(&sink.total, partial))
        }
        Outcome::SidecarExited => Finish::failed_with(service::sidecar_exited(), failure_stats(&sink.total, None)),
    };
    if let Err(e) = service::finish(&state, ctx, finish).await {
        tracing::error!(task_id, error = %e, "collection task finish failed");
    }
}

/// 失败终态的 `stats`：保留入库累计；sidecar 给出合法快照时也带上 `partial_file / pending_details` 供续采。
/// 没有条目且没有快照时省略（与登录任务一致）。
fn failure_stats(total: &IngestStats, partial: Option<(String, u32)>) -> Option<Value> {
    if total.received == 0 && partial.is_none() {
        return None;
    }
    let (partial_file, pending_details) = partial.map(|(file, pending)| (Some(file), pending)).unwrap_or((None, 0));
    Some(json!({ "ingest": total, "partial_file": partial_file, "pending_details": pending_details }))
}

/// 校验并入库 sidecar 留下的 partial。路径、大小或结构不合法时只记日志，不掩盖任务原有终态；
/// 即使单批入库失败也保留快照路径，之后仍可通过 `process_partial` 重试。
async fn absorb_partial(state: &AppState, ctx: &TaskRunCtx, cfg: &CollectionConfig, total: &mut IngestStats, file: &str) -> Option<(String, u32)> {
    match load_partial(state, ctx.project_id, file, PARTIAL_MAX_BYTES) {
        Ok(partial) => {
            let pending = partial.pending_details;
            match ingest(state, ctx.project_id, &partial.jobs, cfg).await {
                Ok((stats, rejected)) => {
                    log_ingest(state, ctx, "partial 文件", &stats, &rejected);
                    total.add(&stats);
                }
                Err(e) => {
                    service::append_log(state, ctx.task_id, ctx.project_id, ctx.log_file.as_deref(), "error", &format!("partial 文件入库失败：{}", e.message), None, None);
                }
            }
            Some((partial.rel_path, pending))
        }
        Err(reason) => {
            service::append_log(state, ctx.task_id, ctx.project_id, ctx.log_file.as_deref(), "warn", &reason, None, None);
            None
        }
    }
}

/// `done` 终态：先入库 partial 文件里尚未发出的岗位（停止时），再复核账号并刷新方向 Cookie 桶。
/// `stopped` = Rust 发过 stop 且 sidecar 以 `done{stopped:true}` 确认 → `stopped`（AC-02-3：已入库保留）。
/// 断点续采（`partial_input`）：sidecar 报告已全部处理（`done` 不带 `partial_file`）且未被停止 → 删除快照；
/// 被停止或仍有待补时 sidecar 都会重写快照并带上 `partial_file`，照常入库其中未发出的岗位后保留，下次可再续。
async fn conclude(state: &AppState, ctx: &mut TaskRunCtx, cfg: &CollectionConfig, total: &mut IngestStats, done: DoneOutcome, stopped: bool, partial_input: Option<&Path>) -> Finish {
    let (partial_file, pending_details) = match done.partial_file.as_deref() {
        Some(file) => match absorb_partial(state, ctx, cfg, total, file).await {
            Some((file, pending)) => (Some(file), pending),
            None => (None, 0),
        },
        None => {
            if !stopped && let Some(input) = partial_input {
                remove_partial(state, ctx, input);
            }
            (None, 0)
        }
    };
    if let Err(e) = refresh_bucket(state, ctx).await {
        return Finish::failed_with(e, Some(json!({ "ingest": total })));
    }
    let stats = json!({
        "collected": done.stats.collected,
        "added": done.stats.added,
        "detail_fetched": done.stats.detail_fetched,
        "stopped": stopped || done.stats.stopped,
        "ingest": total,
        "partial_file": partial_file,
        "pending_details": pending_details,
    });
    if stopped || done.stats.stopped { Finish::stopped(Some(stats)) } else { Finish::done(Some(stats)) }
}

/// 快照已全部处理：删除（sidecar 从不删文件，去留由 Rust 决定）。不存在视为已删；其他失败只记 warn，
/// 下次 process_partial 会把其中已入库的岗位按更新再走一遍，不丢数据。
fn remove_partial(state: &AppState, ctx: &TaskRunCtx, path: &Path) {
    let (task_id, project_id, file) = (ctx.task_id, ctx.project_id, ctx.log_file.as_deref());
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match std::fs::remove_file(path) {
        Ok(()) => {
            service::append_log(state, task_id, project_id, file, "info", &format!("断点快照已全部处理，删除 {name}"), None, None);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            service::append_log(state, task_id, project_id, file, "warn", &format!("断点快照删除失败：{e}"), None, None);
        }
    }
}

/// 终态前刷新方向 Cookie 桶（ARCH §9.6：采集成功后 sidecar 以 `cookies` 事件导出）：构造桶 → `getUserInfo` 复核账号 →
/// [`login::bind_account`]（不一致 → `BOSS_ACCOUNT_MISMATCH`，拒绝换绑并作废登录态，AC-02-8）。
/// sidecar 未导出 / 桶不完整 / 网络 / 风控失败都不影响已入库结果：沿用现有桶并记日志；
/// 只有 `COOKIE_EXPIRED`（作废登录态）与账号不一致返回 `Err`。
async fn refresh_bucket(state: &AppState, ctx: &mut TaskRunCtx) -> Result<(), AppError> {
    let (task_id, project_id, file) = (ctx.task_id, ctx.project_id, ctx.log_file.as_deref());
    let Some(items) = ctx.cookies.take() else {
        service::append_log(state, task_id, project_id, file, "warn", "sidecar 未导出 Cookie，沿用内存中的方向桶", None, None);
        return Ok(());
    };
    let mut bucket = match CookieBucket::from_export(ctx.project_id, items, &now_iso()) {
        Ok(bucket) => bucket,
        Err(e) => {
            service::append_log(state, task_id, project_id, file, "warn", &format!("sidecar 导出的 Cookie 不完整（{}），沿用内存中的方向桶", e.message), None, None);
            return Ok(());
        }
    };
    if bucket.expires_at.is_none() {
        bucket.expires_at = ctx.cookie_expires_at.clone();
    }
    let Some(header) = bucket.header() else {
        service::append_log(state, task_id, project_id, file, "warn", "sidecar 导出的 Cookie 为空，沿用内存中的方向桶", None, None);
        return Ok(());
    };
    match state.zhipin.get_user_info(&header).await {
        Ok(user) => {
            let outcome = login::bind_account(state, ctx.project_id, &user, bucket).await?;
            let message = match outcome {
                BindOutcome::Bound => format!("统一账号已绑定（账号 {}）", user.user_id),
                BindOutcome::Verified => format!("采集账号与已绑定账号一致（{}），方向 Cookie 桶已刷新", user.user_id),
            };
            service::append_log(state, task_id, project_id, file, "info", &message, None, None);
            Ok(())
        }
        Err(e) if e.code == ErrorCode::CookieExpired => {
            // 复核用的 Cookie 已失效：登录态作废，下次采集 409 引导重新登录（AC-09-3）
            login::invalidate_login(state, ctx.project_id).await;
            Err(e)
        }
        Err(e) => {
            service::append_log(state, task_id, project_id, file, "warn", &format!("账号复核失败（{}），沿用现有登录态", e.message), None, None);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::config::Blacklist;

    /// 一条合法的 sidecar 条目（`desc` 为 `desc_len` 个字；`0` = 空 JD 的列表字段条目）。
    fn item(id: &str, title: &str, company: &str, desc_len: usize) -> Value {
        json!({
            "boss_job_id": id,
            "encrypt_job_id": format!("e-{id}"),
            "title": title,
            "company": company,
            "city": "上海",
            "district": "浦东新区",
            "salary": "15-25K·14薪",
            "exp": "3-5年",
            "edu": "本科",
            "desc": "岗".repeat(desc_len),
            "url": format!("https://www.zhipin.com/job_detail/e-{id}.html"),
            "security_id": format!("s-{id}"),
            "skills": ["Rust"],
            "welfare": ["五险一金"],
            "brand": { "industry": "互联网", "scale": "100-499人", "stage": "不需要融资" },
            "hr": { "name": "王女士", "title": "HR" },
            "live_status": "open",
            "raw": { "encryptJobId": format!("e-{id}") },
        })
    }

    fn cfg_with_blacklist() -> CollectionConfig {
        CollectionConfig { blacklist: Blacklist { keywords: vec!["外包".into()], companies: vec!["某黑公司".into()] }, ..Default::default() }
    }

    #[test]
    fn prepare_rejects_each_way_and_keeps_the_rest() {
        let cfg = cfg_with_blacklist();
        let items = vec![
            item("ok", "Rust 开发", "某公司", 120),
            // 结构不合法 / id 空白 → INVALID（serde 原文截断）
            json!({ "boss_job_id": "bad" }),
            item("   ", "Rust 开发", "某公司", 120),
            // 缺标题 / 超长 / 黑名单 / JD 不足
            item("no-title", "", "某公司", 120),
            item("too-long", "Rust 开发", &"长".repeat(61), 120),
            item("outsourcing", "Rust 外包", "某公司", 120),
            item("black-company", "Rust 开发", "某黑公司", 120),
            item("short", "Rust 开发", "某公司", 99),
            // 同批重复：只处理第一条
            item("ok", "Rust 开发二", "某公司", 130),
        ];
        let prepared = prepare(&items, &cfg, &HashMap::new(), None);
        assert_eq!(prepared.jobs.len(), 1);
        assert_eq!(prepared.jobs[0].boss_job_id, "ok");
        assert_eq!(prepared.jobs[0].description.chars().count(), 120);
        assert_eq!(
            prepared.stats,
            IngestStats {
                received: 9,
                rejected: 7,
                rejected_invalid: 2,
                rejected_incomplete: 1,
                rejected_blacklist: 2,
                rejected_other: 2,
                duplicates: 1,
                ..Default::default()
            }
        );
        let codes: Vec<(&str, &str)> = prepared.rejected.iter().map(|r| (r.id.as_str(), r.code)).collect();
        assert_eq!(
            codes,
            vec![
                ("bad", "INVALID"),
                ("", "INVALID"),
                ("no-title", "MISSING_FIELD"),
                ("too-long", "TOO_LONG"),
                ("outsourcing", "BLACKLIST"),
                ("black-company", "BLACKLIST"),
                ("short", "INCOMPLETE_DETAIL"),
            ]
        );
        assert!(prepared.rejected[0].message.contains("岗位项字段不合法"), "{}", prepared.rejected[0].message);
        assert!(prepared.rejected[1].message.contains("boss_job_id 不能为空"));
        assert!(prepared.rejected[3].message.contains("company 超过长度上限"));
        let mut total = IngestStats { received: 1, ..Default::default() };
        total.add(&IngestStats { inserted: 2, duplicates: 1, ..Default::default() });
        assert_eq!(total, IngestStats { received: 1, inserted: 2, duplicates: 1, ..Default::default() });
        let v = serde_json::to_value(prepared.stats).unwrap();
        assert_eq!(v["rejected_incomplete"], 1);
        assert_eq!(v["refreshed"], 0);
    }

    #[test]
    fn prepare_fills_list_only_items_with_known_descriptions() {
        let cfg = CollectionConfig { keywords: vec!["Rust".into()], ..Default::default() };
        let known = HashMap::from([("old".to_owned(), "岗".repeat(150)), ("blank".to_owned(), "  ".to_owned())]);
        let items = vec![item("old", "Rust 开发", "某公司", 0), item("blank", "Rust 开发", "某公司", 0), item("unknown", "Rust 开发", "某公司", 0), item("full", "Rust 开发", "某公司", 100)];
        let prepared = prepare(&items, &cfg, &known, None);
        // 库中 JD 补齐 → 正常入库且粗评分拿到 JD；库中 JD 也为空 / 未入库的空 JD 条目仍按详情不足拒绝
        assert_eq!(prepared.jobs.iter().map(|j| j.boss_job_id.as_str()).collect::<Vec<_>>(), vec!["old", "full"]);
        assert_eq!(prepared.jobs[0].description, "岗".repeat(150));
        assert_eq!((prepared.jobs[0].coarse.score, prepared.jobs[0].coarse.confidence), (prepared.jobs[1].coarse.score, prepared.jobs[1].coarse.confidence));
        assert_eq!((prepared.stats.received, prepared.stats.refreshed, prepared.stats.rejected, prepared.stats.rejected_incomplete), (4, 1, 2, 2));
    }

    #[tokio::test]
    async fn load_partial_validates_location_shape_and_size() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::test_support::make_state(dir.path(), None, None, 0);
        let workspace = state.paths.project_workspace(7);
        std::fs::create_dir_all(&workspace).unwrap();
        let write = |rel: &str, body: &str| {
            let path = workspace.join(rel);
            std::fs::write(&path, body).unwrap();
            path
        };
        let load = |path: &Path, max_bytes| load_partial(&state, 7, path.to_str().unwrap(), max_bytes);

        let path = write("crawl_partial.json", r#"{"count": 1, "saved_at": "t", "stopped": true, "jobs": [{"boss_job_id": "a"}], "pending_details": ["e-b", "e-c"]}"#);
        let partial = load(&path, PARTIAL_MAX_BYTES).unwrap();
        assert_eq!((partial.jobs.len(), partial.pending_details, partial.rel_path.as_str()), (1, 2, "projects/p_7/crawl_partial.json"));
        // 没有 pending_details 字段 → 0
        let path = write("no-pending.json", r#"{"jobs": []}"#);
        assert_eq!(load(&path, PARTIAL_MAX_BYTES).unwrap().pending_details, 0);

        // 不在方向工作区内（方向 8 的目录）→ 拒绝；相对路径 → 拒绝
        let other = state.paths.project_workspace(8);
        std::fs::create_dir_all(&other).unwrap();
        let outside = other.join("crawl_partial.json");
        std::fs::write(&outside, "{}").unwrap();
        let reason = load(&outside, PARTIAL_MAX_BYTES).unwrap_err();
        assert!(reason.contains("不在方向工作区内"), "{reason}");
        assert!(load(Path::new("projects/p_7/crawl_partial.json"), PARTIAL_MAX_BYTES).unwrap_err().contains("绝对路径"));

        // 结构：缺 jobs 数组 / 非法 JSON / 不存在 / 是目录 / 超过大小上限
        let bad = write("bad.json", r#"{"pending_details": []}"#);
        assert!(load(&bad, PARTIAL_MAX_BYTES).unwrap_err().contains("jobs"));
        let not_json = write("not-json.json", "{nope");
        assert!(load(&not_json, PARTIAL_MAX_BYTES).unwrap_err().contains("JSON"));
        assert!(load(&workspace.join("missing.json"), PARTIAL_MAX_BYTES).unwrap_err().contains("读取 partial_file 失败"));
        assert!(load(&workspace, PARTIAL_MAX_BYTES).unwrap_err().contains("不是文件"));
        assert!(load(&write("ok.json", r#"{"jobs": []}"#), 8).unwrap_err().contains("上限"));
        assert_eq!((PARTIAL_MAX_BYTES, AUDIT_COLLECTION_START), (64 * 1024 * 1024, "collection.start"));
    }

    #[tokio::test]
    async fn resolve_partial_defaults_validates_and_counts_pending() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::test_support::make_state(dir.path(), None, None, 0);
        let workspace = state.paths.project_workspace(7);
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(state.paths.project_workspace(8)).unwrap();
        let resolve = |file: Option<&str>| resolve_partial(&state, 7, file);

        // 没有快照 → 404（缺省路径与指定路径都如此），消息点名文件
        let e = resolve(None).unwrap_err();
        assert_eq!((e.code, e.message.as_str()), (ErrorCode::NotFound, "没有可继续处理的断点快照：crawl_partial.json"));
        assert_eq!(resolve(Some("projects/p_7/other.json")).unwrap_err().code, ErrorCode::NotFound);

        std::fs::write(workspace.join(PARTIAL_FILE_NAME), r#"{"jobs": [{"boss_job_id": "a"}], "pending_details": ["e-b", "e-c"]}"#).unwrap();
        // 缺省：方向工作区的 crawl_partial.json；返回绝对路径、相对 HOME 的路径与待补条数
        let (path, rel, pending) = resolve(None).unwrap();
        assert_eq!(normalize_path(&path), normalize_path(&workspace.join(PARTIAL_FILE_NAME)));
        assert_eq!((rel.as_str(), pending), ("projects/p_7/crawl_partial.json", 2));
        // 指定路径（上次任务的 stats.partial_file 原样回传）；空白视为缺省
        assert_eq!(resolve(Some("projects/p_7/crawl_partial.json")).unwrap().2, 2);
        assert_eq!(resolve(Some("  ")).unwrap().1, "projects/p_7/crawl_partial.json");

        // 越界：其他方向的文件 / 绝对路径 / 以 .. 逃出工作区 → 400 VALIDATION
        std::fs::write(state.paths.project_workspace(8).join("crawl_partial.json"), r#"{"jobs": []}"#).unwrap();
        let absolute = workspace.join(PARTIAL_FILE_NAME).to_string_lossy().into_owned();
        for bad in ["projects/p_8/crawl_partial.json", "projects/p_7/../p_8/crawl_partial.json", absolute.as_str()] {
            let e = resolve(Some(bad)).unwrap_err();
            assert_eq!(e.code, ErrorCode::Validation, "{bad}");
            assert!(e.message.contains("file 必须"), "{bad}: {}", e.message);
        }

        // 结构 / 大小不合法 → 400（原因来自 load_partial）
        std::fs::write(workspace.join("bad.json"), "{nope").unwrap();
        assert!(resolve(Some("projects/p_7/bad.json")).unwrap_err().message.contains("JSON"));
        assert_eq!((MODE_PROCESS_PARTIAL, AUDIT_PROCESS_PARTIAL), ("process_partial", "collection.process_partial"));
    }
}
