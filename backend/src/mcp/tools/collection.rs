//! `collection` 工具组（PRD §4.2、F-02-01..04、F-09-03、ARCH §9.4）：
//! `update_project_config` / `request_login` / `start_collection`（写，两阶段确认）、`stop_collection`（写，无需确认）、
//! `get_login_state` / `get_task_status`（读）。
//!
//! 配置更新复用 REST 的领域函数 `rest::update_project_config`（PATCH 合并 + 字段级校验 + 同步 AGENTS.md）。
//! 面向 Agent 的参数比 REST 更友好：城市可直接给城市名、筛选项可直接给中文标签，工具内解析成代码，
//! 解析结果既是票据参数（指纹）也是领域函数的输入。登录 / 采集 / 停止同样只复用 `tasks` 的领域函数，
//! 与 REST `POST /api/tasks/login` / `POST /api/tasks/collection` / `POST /api/tasks/current/stop` 同一套行为。

use std::collections::BTreeMap;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{RoleServer, schemars, tool, tool_router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use uuid::Uuid;

use super::preview_action;
use crate::api::rest::projects::{self as rest, ProjectView};
use crate::browser::cdp;
use crate::error::{AppError, ErrorCode};
use crate::jobs::config::{self, CollectionConfig, FieldError};
use crate::mcp::envelope;
use crate::mcp::{announce_resolved, AUDIT_CONSUME};
use crate::state::AppState;
use crate::storage::repos::jobs::JobRepo;
use crate::storage::repos::projects::Project;
use crate::tasks::collection;
use crate::tasks::login;
use crate::tasks::queue::TaskKind;
use crate::tasks::service;
use crate::zhipin::cookies::LoginStatus;
use crate::zhipin::{cities, filters};

pub const ACTION_UPDATE_PROJECT_CONFIG: &str = "update_project_config";
pub const ACTION_REQUEST_LOGIN: &str = "request_login";
pub const ACTION_START_COLLECTION: &str = "start_collection";

/// `get_task_status` 随附日志行数：默认 20，上限 200（PRD：Agent 批量 ≤50；轮询只需看尾部）。
pub const STATUS_LINES_DEFAULT: u64 = 20;
pub const STATUS_LINES_MAX: u64 = 200;

/// `update_project_config` 参数：只传需要修改的字段，其余沿用已保存值。
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct UpdateProjectConfigParams {
    /// 采集关键词（1–10 个，每个 2–24 字）；传空数组清空
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keywords: Option<Vec<String>>,
    /// 城市：城市名数组（自动查码表，如 ["上海","杭州"]）或 `{城市名: 城市码}` 对象；传空清空
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cities: Option<CitiesPatch>,
    /// 平台筛选项：每个字段可给代码或中文标签，"" 表示不限
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filters: Option<FilterPatch>,
    /// 采集数量上限
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<LimitPatch>,
    /// 最低薪资（K/月，如 20）；0 表示不限
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_salary: Option<f64>,
    /// 黑名单
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blacklist: Option<BlacklistPatch>,
    /// 首次调用留空以获取预览；用户在 UI 批准后，携带返回的 confirmationId 以完全相同参数重放
    pub confirmation_id: String,
}

/// 城市的两种输入形态：城市名数组（查码表）或 `{城市名: 城市码}`。
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum CitiesPatch {
    /// 城市名列表，如 ["上海", "杭州"]（须在城市码表内）
    Names(Vec<String>),
    /// `{城市名: 城市码}`，城市码须与码表一致
    Codes(BTreeMap<String, i64>),
}

/// 筛选项 PATCH：只传需要修改的字段；值为代码（纯数字）或内置中文标签，"" 表示不限。
/// 字段键名与平台搜索页参数一致（`jobType` 为驼峰，也接受 `job_type`）。
#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct FilterPatch {
    /// 职位类型代码（内置表只有「不限」）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<String>,
    /// 求职类型：全职 / 兼职
    #[serde(rename = "jobType", alias = "job_type", skip_serializing_if = "Option::is_none")]
    pub job_type: Option<String>,
    /// 薪资待遇：3K以下 / 3-5K / 5-10K / 10-20K / 20-50K / 50K以上
    #[serde(skip_serializing_if = "Option::is_none")]
    pub salary: Option<String>,
    /// 工作经验：在校生 / 应届生 / 经验不限 / 1年以内 / 1-3年 / 3-5年 / 5-10年 / 10年以上
    #[serde(skip_serializing_if = "Option::is_none")]
    pub experience: Option<String>,
    /// 学历要求：初中及以下 / 中专/中技 / 高中 / 大专 / 本科 / 硕士 / 博士
    #[serde(skip_serializing_if = "Option::is_none")]
    pub degree: Option<String>,
    /// 公司行业代码（内置表只有「不限」）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub industry: Option<String>,
    /// 公司规模：0-20人 / 20-99人 / 100-499人 / 500-999人 / 1000-9999人 / 10000人以上
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<String>,
    /// 融资阶段：未融资 / 天使轮 / A轮 / B轮 / C轮 / D轮及以上 / 已上市 / 不需要融资
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
}

/// 数量上限 PATCH（键名与 REST 配置一致）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct LimitPatch {
    /// 每次新增目标条数（1–200，默认 40）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_job_target: Option<u32>,
    /// 最多采集岗位数（1–500，默认 100）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_jobs: Option<u32>,
    /// 最多滚动屏数（1–100，默认 30）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_scrolls: Option<u32>,
}

/// 黑名单 PATCH。
#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct BlacklistPatch {
    /// 标题黑名单关键词（≤50 项，每项 1–24 字）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keywords: Option<Vec<String>>,
    /// 公司黑名单（≤50 项，每项 1–60 字）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub companies: Option<Vec<String>>,
}

/// `request_login` 参数：方向由令牌作用域决定（写工具不接受 project_id），没有业务参数。
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct RequestLoginParams {
    /// 首次调用留空以获取预览；用户在 UI 批准后，携带返回的 confirmationId 重放才会启动登录任务
    pub confirmation_id: String,
}

/// `start_collection` 参数：按方向已保存的采集配置启动（没有业务参数），方向由令牌作用域决定。
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct StartCollectionParams {
    /// 首次调用留空以获取预览；用户在 UI 批准后，携带返回的 confirmation_id 重放才会启动采集任务
    pub confirmation_id: String,
}

/// `get_task_status` 参数。
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct GetTaskStatusParams {
    /// 仅外部只读 token 可显式指定方向；方向 token 必须留空
    pub project_id: Option<i64>,
    /// 任务 id；缺省为当前运行中的任务（须属于当前方向）
    pub task_id: Option<i64>,
    /// 随附的最近日志行数（1–200，默认 20）
    pub lines: Option<u64>,
}

/// `get_login_state` 参数。
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct GetLoginStateParams {
    /// 仅外部只读 token 可显式指定方向；方向 token 必须留空
    pub project_id: Option<i64>,
}

#[tool_router(router = collection_router, vis = "pub")]
impl super::BossAgentMcp {
    #[tool(
        name = "update_project_config",
        description = "更新当前方向的采集配置（关键词 / 城市 / 筛选 / 数量上限 / 最低薪资 / 黑名单），只修改传入的字段，其余沿用已保存值。城市可直接给城市名，筛选项可给中文标签。两阶段确认：首次调用返回 requiresConfirmation 预览；用户在 UI 批准后，携带 confirmation_id 以完全相同参数重放才会生效。更新后会重新渲染 AGENTS.md 的采集方向段；不会自动启动采集。",
        annotations(title = "更新采集配置", read_only_hint = false, destructive_hint = true)
    )]
    async fn update_project_config(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<UpdateProjectConfigParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_write().map_err(|e| envelope::err(&e))?;

        // 参数解析（城市名 / 标签 → 代码）在预览与重放中一致，解析结果即票据参数
        let params = match patch_params(&p) {
            Ok(v) => v,
            Err(e) => return Ok(envelope::err(&e)),
        };

        if p.confirmation_id.trim().is_empty() {
            return Ok(self.preview_update_config(project_id, &params).await);
        }

        let id: Uuid = p.confirmation_id.trim().parse().map_err(|_| {
            envelope::err(&AppError::confirmation(ErrorCode::ConfirmationGone, "confirmation_id 不是合法的票据 id"))
        })?;
        let ticket = self
            .state
            .confirm
            .consume(id, &scope, ACTION_UPDATE_PROJECT_CONFIG, project_id, None, &params)
            .map_err(|e| envelope::err(&e))?;
        announce_resolved(&self.state, AUDIT_CONSUME, &ticket, "consumed", "ok", json!({})).await;

        let (project, agents_md) = rest::update_project_config(&self.state, project_id, &params)
            .await
            .map_err(|e| envelope::err(&e))?;
        let current = self.state.current_project_id().await.map_err(|e| envelope::err(&e))?;
        let view = ProjectView::new(&project, &self.state.paths.home, current);
        Ok(envelope::ok(rest::view_with_agents_md(view, agents_md)))
    }

    #[tool(
        name = "request_login",
        description = "发起 BOSS 直聘登录：弹出 Chrome（或复用本方向已打开的实例）打开登录页，用户需在 10 分钟内完成扫码或手机号登录；后台每 3 秒确认一次登录态，超时则任务失败。登录成功后读取账号并绑定统一账号（已绑定其他账号时拒绝，不换绑）。两阶段确认：首次调用返回 requiresConfirmation 预览；用户在 UI 批准后，携带 confirmation_id 重放才会启动登录任务并返回任务视图。",
        annotations(title = "登录 BOSS 直聘", read_only_hint = false, destructive_hint = false)
    )]
    async fn request_login(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<RequestLoginParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_write().map_err(|e| envelope::err(&e))?;
        // 没有业务参数：票据参数固定为空对象，重放只认 confirmation_id
        let params = json!({});

        if p.confirmation_id.trim().is_empty() {
            return Ok(self.preview_request_login(project_id, &params).await);
        }

        let id: Uuid = p.confirmation_id.trim().parse().map_err(|_| {
            envelope::err(&AppError::confirmation(ErrorCode::ConfirmationGone, "confirmation_id 不是合法的票据 id"))
        })?;
        let ticket = self
            .state
            .confirm
            .consume(id, &scope, ACTION_REQUEST_LOGIN, project_id, None, &params)
            .map_err(|e| envelope::err(&e))?;
        announce_resolved(&self.state, AUDIT_CONSUME, &ticket, "consumed", "ok", json!({})).await;

        let view = login::start_login(&self.state, project_id).await.map_err(|e| envelope::err(&e))?;
        envelope::ok_view(view)
    }

    #[tool(
        name = "get_login_state",
        description = "读取当前方向的 BOSS 直聘登录状态：available / refresh_recommended / expired / missing，以及 Cookie 到期时间、是否仅在内存、统一账号是否已绑定、本方向的 Chrome 实例。missing 或 expired 时先 request_login（需要用户确认）。",
        annotations(title = "BOSS 登录状态", read_only_hint = true)
    )]
    async fn get_login_state(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<GetLoginStateParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_read(p.project_id).map_err(|e| envelope::err(&e))?;
        let view = login::login_state_view(&self.state, project_id).await.map_err(|e| envelope::err(&e))?;
        envelope::ok_view(view)
    }

    #[tool(
        name = "start_collection",
        description = "按当前方向已保存的采集配置（关键词 × 城市、筛选、数量上限）启动岗位采集任务：打开或复用本方向的 Chrome 逐条读取 JD，岗位逐批入库；需已登录 BOSS 直聘（未登录 / 已失效先 request_login）。两阶段确认：首次调用返回 requiresConfirmation 预览；用户在 UI 批准后，携带 confirmation_id 重放才会启动任务并返回任务视图；预览后配置被改过则重放被拒，需重新预览。启动后用 get_task_status 轮询进度，可随时 stop_collection。",
        annotations(title = "启动岗位采集", read_only_hint = false, destructive_hint = false)
    )]
    async fn start_collection(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<StartCollectionParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_write().map_err(|e| envelope::err(&e))?;
        let project = match self.state.require_project(project_id).await {
            Ok(p) => p,
            Err(e) => return Ok(envelope::err(&e)),
        };
        // 票据参数 = 已保存配置的规范化形态，预览与重放各算一次：批准前配置被改过 → 指纹不符，不会按用户没见过的口径启动
        let cfg = config::parse_lenient_json(&project.config_json);
        let params = config::to_value(&cfg);

        if p.confirmation_id.trim().is_empty() {
            return Ok(self.preview_start_collection(&project, &cfg, &params).await);
        }

        let id: Uuid = p.confirmation_id.trim().parse().map_err(|_| {
            envelope::err(&AppError::confirmation(ErrorCode::ConfirmationGone, "confirmation_id 不是合法的票据 id"))
        })?;
        let ticket = self
            .state
            .confirm
            .consume(id, &scope, ACTION_START_COLLECTION, project_id, None, &params)
            .map_err(|e| envelope::err(&e))?;
        announce_resolved(&self.state, AUDIT_CONSUME, &ticket, "consumed", "ok", json!({})).await;

        let view = collection::start_collection(&self.state, project_id).await.map_err(|e| envelope::err(&e))?;
        envelope::ok_view(view)
    }

    #[tool(
        name = "get_task_status",
        description = "读取任务状态：当前运行中的任务（或指定的历史任务）的视图——状态、进度、入库统计、错误码，以及最近若干行任务日志（lines 1–200，默认 20）。没有运行中的任务且未指定 task_id 时 task 为 null。任务须属于当前方向。",
        annotations(title = "任务状态", read_only_hint = true)
    )]
    async fn get_task_status(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<GetTaskStatusParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_read(p.project_id).map_err(|e| envelope::err(&e))?;
        // 与 REST 一致：方向不存在 → 404（外部 token 可指向任意 id）
        self.state.require_project(project_id).await.map_err(|e| envelope::err(&e))?;
        let lines = match p.lines {
            None => STATUS_LINES_DEFAULT as usize,
            Some(n) if (1..=STATUS_LINES_MAX).contains(&n) => n as usize,
            Some(_) => return Ok(envelope::err(&AppError::validation(format!("lines 必须是 1–{STATUS_LINES_MAX} 的整数")))),
        };
        let data = task_status(&self.state, project_id, p.task_id, lines).await.map_err(|e| envelope::err(&e))?;
        Ok(envelope::ok(data))
    }

    #[tool(
        name = "stop_collection",
        description = "停止当前方向正在运行的采集任务（无需用户确认）：已入库的岗位保留，sidecar 落盘的断点文件可供续采。返回是否已发出停止请求、任务视图与说明；没有本方向的采集任务在运行时 stopped 为 false。",
        annotations(title = "停止岗位采集", read_only_hint = false, destructive_hint = false)
    )]
    async fn stop_collection(&self, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_write().map_err(|e| envelope::err(&e))?;
        // 只停本方向的采集任务：别的方向的进程或登录任务不归这个工具管（误停登录会让用户重来）
        let current = self
            .state
            .tasks
            .current()
            .filter(|info| info.kind == TaskKind::Collection && info.project_id == project_id);
        let (stopped, task, message) = match current {
            Some(info) => match service::stop(&self.state, Some(info.id)).await {
                Ok(outcome) => {
                    let message = if outcome.stopping { "已请求停止采集，已入库的岗位会保留" } else { "采集任务已结束，无需停止" };
                    (outcome.stopping, outcome.task, message)
                }
                Err(e) => return Ok(envelope::err(&e)),
            },
            None => (false, None, "当前没有正在运行的采集任务"),
        };
        Ok(envelope::ok(json!({ "stopped": stopped, "task": task, "message": message })))
    }
}

/// `get_task_status` 的数据 `{task, lines}`：指定 `task_id` → 该任务（须属于本方向，否则 404，不泄漏存在性）；
/// 缺省 → 当前运行中的任务，且只认本方向的（别的方向在跑不返回，不泄漏配置与日志）。
async fn task_status(state: &AppState, project_id: i64, task_id: Option<i64>, lines: usize) -> Result<Value, AppError> {
    let view = match task_id {
        Some(id) => {
            let view = service::view_of(state, id).await?;
            if view.project_id != project_id {
                return Err(AppError::not_found(format!("任务 {id} 不存在")));
            }
            Some(view)
        }
        None => service::current_view(state).await?.filter(|v| v.project_id == project_id),
    };
    let Some(view) = view else { return Ok(json!({ "task": null, "lines": [] })) };
    let file = view.log_path.as_ref().map(|rel| state.paths.home.join(rel));
    let lines = state.task_logs.tail_last(view.id, file.as_deref(), lines);
    Ok(json!({ "task": view, "lines": lines }))
}

impl super::BossAgentMcp {
    /// 预览阶段：先合并校验（避免用户批准一个注定失败的更新），再签发票据。
    async fn preview_update_config(&self, project_id: i64, params: &Value) -> CallToolResult {
        let project = match self.state.require_project(project_id).await {
            Ok(p) => p,
            Err(e) => return envelope::err(&e),
        };
        let merged = match config::merge_patch(&rest::config_of(&project), params) {
            Ok(m) => m,
            Err(errors) => return envelope::err(&AppError::field_errors(errors)),
        };
        let mut warnings = Vec::new();
        if merged.config.keywords.is_empty() {
            warnings.push("更新后仍没有采集关键词，启动采集前需补齐".to_owned());
        }
        if merged.config.cities.is_empty() {
            warnings.push("更新后仍没有城市，启动采集前需补齐".to_owned());
        }
        if self.state.pi.is_running_for(project_id) {
            warnings.push("Pi 正在该方向运行，AGENTS.md 将在下次启动 Pi 时更新".to_owned());
        }
        // 复用 AGENTS.md 采集方向段的要点，让用户在卡片上一眼看到更新后的口径
        let section = config::agents_md_section(&merged.config);
        let bullets: Vec<&str> = section.lines().filter_map(|l| l.strip_prefix("- ")).collect();
        let after = if bullets.is_empty() { "尚未配置关键词与城市".to_owned() } else { bullets.join("；") };
        let preview = json!({
            "action": ACTION_UPDATE_PROJECT_CONFIG,
            "title": "更新方向采集配置",
            "target": { "project_id": project_id, "name": project.name },
            "params": params,
            "impact": format!(
                "将更新「{}」的采集配置（只改传入的字段）并重新渲染 AGENTS.md 的采集方向段；不会自动启动采集。更新后：{}",
                project.name, after
            ),
            "warnings": warnings,
        });
        preview_action(&self.state, ACTION_UPDATE_PROJECT_CONFIG, project_id, None, params, preview).await
    }

    /// 预览阶段：说明将弹出 Chrome 与 10 分钟时限；已登录 / 已绑定账号 / 有任务在跑只作提示，
    /// 不在预览里硬拒（批准时状态可能已变，重放由 `start_login` 兜底校验）。
    async fn preview_request_login(&self, project_id: i64, params: &Value) -> CallToolResult {
        let project = match self.state.require_project(project_id).await {
            Ok(p) => p,
            Err(e) => return envelope::err(&e),
        };
        let port = cdp::cdp_port(&self.state).await;
        let mut warnings = Vec::new();
        if let Ok(state) = login::login_state_view(&self.state, project_id).await {
            if state.status == LoginStatus::Available {
                warnings.push("当前方向已处于登录态，通常无需重新登录".to_owned());
            }
            if let Some(account_id) = state.account_id {
                warnings.push(format!("统一账号已绑定（账号 {account_id}）；登录其他账号将被拒绝，不会换绑"));
            }
        }
        if let Some(current) = self.state.tasks.current() {
            warnings.push(format!("「{}」任务正在运行，批准后登录任务可能因占用而无法启动", current.kind.label()));
        }
        let preview = json!({
            "action": ACTION_REQUEST_LOGIN,
            "title": "登录 BOSS 直聘",
            "target": { "project_id": project_id, "name": project.name },
            "params": params,
            "impact": format!(
                "将弹出 Chrome（CDP 端口 {port}，窗口 1440×900）并打开 BOSS 直聘登录页，请在 10 分钟内完成扫码或手机号登录；后台每 3 秒确认一次登录态，期间采集等其他浏览器任务会被拒绝。登录成功后读取账号并绑定统一账号；遇到安全验证页会暂停并提示，不会绕过。"
            ),
            "warnings": warnings,
        });
        preview_action(&self.state, ACTION_REQUEST_LOGIN, project_id, None, params, preview).await
    }

    /// 预览阶段：配置不足以启动、登录态缺失或失效直接报错（不签发注定失败的票据——批准不能让它们变好，
    /// 只能引导先 `update_project_config` / `request_login`）；即将到期、有任务在跑只作提示，重放由
    /// `start_collection` 兜底校验。口径复用 AGENTS.md 采集方向段的要点，让用户在卡片上一眼看到将采什么。
    async fn preview_start_collection(&self, project: &Project, cfg: &CollectionConfig, params: &Value) -> CallToolResult {
        if let Err(errors) = config::validate_for_start(cfg) {
            return envelope::err(&AppError::field_errors(errors));
        }
        // 登录态门禁与重放同一口径（AC-09-3）
        let snapshot = login::login_snapshot(&self.state, project.id).await;
        if !snapshot.can_collect {
            return envelope::err(&AppError::login_required(snapshot.status));
        }
        let port = cdp::cdp_port(&self.state).await;
        let project_id = project.id;
        let existing = self.state.db.with_conn(move |c| JobRepo::count(c, project_id)).await.unwrap_or(0);
        let mut warnings = Vec::new();
        if snapshot.status == LoginStatus::RefreshRecommended {
            let when = snapshot.expires_at.as_deref().map(|e| format!("（{e} 前后）")).unwrap_or_default();
            warnings.push(format!("BOSS 登录态即将到期{when}，本次采集仍可进行，建议之后 request_login 刷新"));
        }
        if let Some(current) = self.state.tasks.current() {
            warnings.push(format!("「{}」任务正在运行，批准后采集任务可能因占用而无法启动", current.kind.label()));
        }
        let section = config::agents_md_section(cfg);
        let bullets: Vec<&str> = section.lines().filter_map(|l| l.strip_prefix("- ")).collect();
        let scope = if bullets.is_empty() { String::new() } else { format!("{}。", bullets.join("；")) };
        let existing_note = if existing > 0 { format!("库中已有 {existing} 条岗位，已入库的只刷新列表字段；") } else { String::new() };
        let (keywords, cities) = (cfg.keywords.len(), cfg.cities.len());
        let preview = json!({
            "action": ACTION_START_COLLECTION,
            "title": "启动岗位采集",
            "target": { "project_id": project.id, "name": project.name },
            "params": params,
            "impact": format!(
                "将按「{}」已保存的采集配置启动岗位采集：{keywords} 个关键词 × {cities} 个城市。{scope}Chrome（CDP 端口 {port}，1440×900）复用本方向已打开的实例或新开一个，{existing_note}岗位逐批入库，可随时用 stop_collection 停止；登录态失效会判失败，遇到安全验证页会暂停并提示，不会绕过。",
                project.name
            ),
            "warnings": warnings,
        });
        preview_action(&self.state, ACTION_START_COLLECTION, project.id, None, params, preview).await
    }
}

/// 把工具参数解析为票据与领域函数共用的 PATCH 对象（键按字典序，指纹稳定）：
/// 城市名 → `{城市名: 城市码}`，筛选标签 → 代码，关键词 / 黑名单按存储形态规范化去重；至少包含一个字段。
fn patch_params(p: &UpdateProjectConfigParams) -> Result<Value, AppError> {
    let mut out = Map::new();
    if let Some(keywords) = &p.keywords {
        out.insert("keywords".into(), json!(normalize_list(keywords)));
    }
    if let Some(cities) = &p.cities {
        out.insert("cities".into(), json!(resolve_cities(cities)?));
    }
    if let Some(filters) = &p.filters {
        out.insert("filters".into(), resolve_filters(filters)?);
    }
    if let Some(limits) = &p.limits {
        out.insert("limits".into(), json!(limits));
    }
    if let Some(min_salary) = p.min_salary {
        out.insert("min_salary".into(), json!(min_salary));
    }
    if let Some(blacklist) = &p.blacklist {
        let mut b = Map::new();
        if let Some(keywords) = &blacklist.keywords {
            b.insert("keywords".into(), json!(normalize_list(keywords)));
        }
        if let Some(companies) = &blacklist.companies {
            b.insert("companies".into(), json!(normalize_list(companies)));
        }
        out.insert("blacklist".into(), Value::Object(b));
    }
    if out.is_empty() {
        return Err(AppError::validation(
            "至少提供一个要更新的字段：keywords / cities / filters / limits / min_salary / blacklist",
        ));
    }
    Ok(Value::Object(out))
}

/// 与配置解析同一套规范化（全角转半角、压空白）并按首次出现去重，让等价表达命中同一指纹；
/// 空串 / 超长等非法项原样保留，交给 `merge_patch` 报字段级错误。
fn normalize_list(items: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let s = config::normalize_keyword(item);
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// 城市名 → 码表代码；`{城市名: 城市码}` 形态原样交给配置校验核对。
fn resolve_cities(cities: &CitiesPatch) -> Result<BTreeMap<String, i64>, AppError> {
    match cities {
        CitiesPatch::Codes(map) => Ok(map.clone()),
        CitiesPatch::Names(names) => {
            let (mut out, mut errors) = (BTreeMap::new(), Vec::new());
            for (i, raw) in names.iter().enumerate() {
                let name = raw.trim();
                match cities::city_code(name) {
                    Some(code) => {
                        out.insert(name.to_owned(), code);
                    }
                    None => errors.push(FieldError::new(format!("cities[{i}]"), format!("城市「{name}」不在城市码表内"))),
                }
            }
            if errors.is_empty() {
                Ok(out)
            } else {
                Err(AppError::field_errors(errors))
            }
        }
    }
}

/// 筛选项："" → 不限；纯数字 → 代码原样；中文标签 → 内置代码；无法识别 → 字段级错误并列出可用标签。
fn resolve_filters(f: &FilterPatch) -> Result<Value, AppError> {
    let fields: [(&str, Option<&str>); 8] = [
        ("position", f.position.as_deref()),
        ("jobType", f.job_type.as_deref()),
        ("salary", f.salary.as_deref()),
        ("experience", f.experience.as_deref()),
        ("degree", f.degree.as_deref()),
        ("industry", f.industry.as_deref()),
        ("scale", f.scale.as_deref()),
        ("stage", f.stage.as_deref()),
    ];
    let (mut out, mut errors) = (Map::new(), Vec::new());
    for (key, value) in fields {
        let Some(raw) = value.map(str::trim) else { continue };
        if raw.is_empty() {
            out.insert(key.to_owned(), json!(""));
            continue;
        }
        match filters::builtin_option_value(key, raw) {
            Some(code) => {
                out.insert(key.to_owned(), json!(code));
            }
            None => {
                let labels = filters::builtin_option_labels(key).unwrap_or_default().join(" / ");
                let message = if labels.is_empty() {
                    format!("「{raw}」无法识别；该字段只接受代码（纯数字）")
                } else {
                    format!("「{raw}」无法识别，可用：{labels}")
                };
                errors.push(FieldError::new(format!("filters.{key}"), message));
            }
        }
    }
    if errors.is_empty() {
        Ok(Value::Object(out))
    } else {
        Err(AppError::field_errors(errors))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(v: Value) -> UpdateProjectConfigParams {
        serde_json::from_value(v).expect("params")
    }

    #[test]
    fn patch_resolves_city_names_and_filter_labels() {
        let p = params(json!({
            "keywords": [" Rust　开发 ", "Rust 开发", "Go"],
            "cities": [" 上海 ", "杭州"],
            "filters": { "salary": "20-50K", "job_type": "全职", "degree": "本科", "experience": "" },
            "limits": { "max_jobs": 60 },
            "min_salary": 20,
            "blacklist": { "companies": [" 某外包 ", "某外包"] },
            "confirmation_id": ""
        }));
        let out = patch_params(&p).unwrap();
        // 关键词 / 黑名单按存储形态规范化并去重，等价表达命中同一指纹
        assert_eq!(
            out,
            json!({
                "blacklist": { "companies": ["某外包"] },
                "cities": { "上海": 101020100, "杭州": 101210100 },
                "filters": { "degree": "203", "experience": "", "jobType": "1901", "salary": "406" },
                "keywords": ["Rust 开发", "Go"],
                "limits": { "max_jobs": 60 },
                "min_salary": 20.0
            })
        );
        // `{城市名: 城市码}` 形态原样透传
        let p = params(json!({ "cities": { "上海": 101020100 } }));
        assert_eq!(patch_params(&p).unwrap(), json!({ "cities": { "上海": 101020100 } }));
        // 非法关键词原样保留，交给预览 / 重放阶段的配置校验报字段级错误
        let p = params(json!({ "keywords": [" Rust ", " "] }));
        assert_eq!(patch_params(&p).unwrap(), json!({ "keywords": ["Rust", ""] }));
    }

    #[test]
    fn patch_reports_field_errors_and_rejects_empty() {
        let fields = |err: &AppError| -> Vec<String> {
            err.details["errors"].as_array().unwrap().iter().map(|e| e["field"].as_str().unwrap().to_owned()).collect()
        };
        let err = patch_params(&params(json!({ "cities": ["上海", "火星"] }))).unwrap_err();
        assert_eq!(err.code, ErrorCode::Validation);
        assert_eq!(fields(&err), ["cities[1]"]);
        assert!(err.message.contains("火星"));

        let err = patch_params(&params(json!({ "filters": { "salary": "很高", "position": "后端", "degree": "博士" } }))).unwrap_err();
        assert_eq!(fields(&err), ["filters.position", "filters.salary"]);
        let messages = err.details["errors"].as_array().unwrap();
        assert!(messages[0]["message"].as_str().unwrap().contains("可用：不限"), "内置表只有「不限」的字段应提示可用标签");
        assert!(messages[1]["message"].as_str().unwrap().contains("3K以下 / 3-5K"));

        let err = patch_params(&params(json!({}))).unwrap_err();
        assert_eq!(err.code, ErrorCode::Validation);
        assert!(err.message.contains("至少提供一个"));
    }
}
