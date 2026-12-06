//! `projects` 工具组（PRD §4.2）：`list_projects` / `get_project`（读）、`create_project`（写，两阶段确认）。
//!
//! 方向永远来自 `/mcp` 中间件注入的 `McpScope`：Pi token 不接受 `project_id` 参数，外部只读 token
//! 必须显式给出且不可调用写工具。`create_project` 首次调用只签发 `pending` 票据并返回预览契约，
//! 重放时 `consume` 已批准票据后才真正创建（复用 REST 的领域函数）。
//! `ServerHandler` 实现留在本文件（`tool_router = self.tool_router`），其他工具组的路由在 `new()` 里合并。

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, Implementation, ServerCapabilities, ServerConfig};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler, schemars, tool, tool_handler, tool_router};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use super::{preview_action, scope_of};
use crate::api::rest::projects::{self as rest, ProjectView};
use crate::error::{AppError, ErrorCode};
use crate::mcp::context::McpScope;
use crate::mcp::envelope;
use crate::mcp::{announce_resolved, AUDIT_CONSUME};
use crate::state::AppState;

pub const ACTION_CREATE_PROJECT: &str = "create_project";

/// MCP 服务端实例：每个会话由工厂新建，共享 `AppState`。
#[derive(Clone)]
pub struct BossAgentMcp {
    pub(super) state: AppState,
    tool_router: ToolRouter<Self>,
}

impl BossAgentMcp {
    pub fn new(state: AppState) -> Self {
        Self {
            state,
            tool_router: Self::projects_router()
                + Self::collection_router()
                + Self::jobs_router()
                + Self::resumes_router()
                + Self::profile_router()
                + Self::candidates_router()
                + Self::messaging_router()
                + Self::interviews_router(),
        }
    }

    /// 请求的作用域；未经 `mcp_auth` 的请求直接拒绝。
    pub(super) fn scope(&self, ctx: &RequestContext<RoleServer>) -> Result<McpScope, CallToolResult> {
        scope_of(ctx).ok_or_else(|| envelope::err(&AppError::unauthorized("缺少方向令牌作用域")))
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetProjectParams {
    /// 仅外部只读 token 可显式指定方向；Pi 方向 token 必须留空
    #[serde(default)]
    pub project_id: Option<i64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CreateProjectParams {
    /// 方向名称，1–60 个字符，不可与已有方向重名
    pub name: String,
    /// 可选模板名；当前没有可用模板，传入会被忽略
    #[serde(default)]
    pub template: Option<String>,
    /// 首次调用留空以获取预览；用户在 UI 批准后，携带返回的 confirmationId 以完全相同参数重放
    #[serde(default)]
    pub confirmation_id: String,
}

#[tool_router(router = projects_router, vis = "pub")]
impl BossAgentMcp {
    #[tool(
        name = "list_projects",
        description = "列出所有求职方向（含当前方向标记与工作区路径）",
        annotations(title = "方向列表", read_only_hint = true)
    )]
    async fn list_projects(&self, ctx: RequestContext<RoleServer>) -> Result<CallToolResult, CallToolResult> {
        self.scope(&ctx)?;
        let items = rest::load_views(&self.state).await.map_err(|e| envelope::err(&e))?;
        let current = self
            .state
            .current_project_id()
            .await
            .map_err(|e| envelope::err(&e))?;
        Ok(envelope::ok(json!({ "items": items, "current_project_id": current })))
    }

    #[tool(
        name = "get_project",
        description = "读取方向配置与统计（岗位 / 候选 / 简历 / 面试 / 会话数、最近采集时间）",
        annotations(title = "方向详情", read_only_hint = true)
    )]
    async fn get_project(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<GetProjectParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let id = scope.resolve_read(p.project_id).map_err(|e| envelope::err(&e))?;
        let data = rest::overview_data(&self.state, id).await.map_err(|e| envelope::err(&e))?;
        Ok(envelope::ok(data))
    }

    #[tool(
        name = "create_project",
        description = "创建求职方向。两阶段确认：首次调用返回 requiresConfirmation 预览；用户在 UI 批准后，携带 confirmation_id 以完全相同参数重放才会真正创建。创建后不会自动切换到该方向。",
        annotations(title = "创建方向", read_only_hint = false, destructive_hint = true)
    )]
    async fn create_project(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<CreateProjectParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_write().map_err(|e| envelope::err(&e))?;

        // 名称格式校验在前（指纹依赖规范化后的名称）；重名校验在预览阶段执行，
        // 重放阶段则先消费票据再由领域函数校验——已失效的票据应得到 410 而不是重名冲突
        let name = rest::validate_name(&p.name).map_err(|e| envelope::err(&e))?;
        let template = p.template.as_deref().map(str::trim).filter(|t| !t.is_empty());
        let params = json!({ "name": name, "template": template });

        if p.confirmation_id.trim().is_empty() {
            // 预览前先查重名，避免用户批准一个注定失败的操作
            rest::ensure_name_available(&self.state, &name, None)
                .await
                .map_err(|e| envelope::err(&e))?;
            return Ok(self.preview_create(project_id, &name, template, &params).await);
        }

        let id: Uuid = p.confirmation_id.trim().parse().map_err(|_| {
            envelope::err(&AppError::confirmation(ErrorCode::ConfirmationGone, "confirmation_id 不是合法的票据 id"))
        })?;
        let ticket = self
            .state
            .confirm
            .consume(id, &scope, ACTION_CREATE_PROJECT, project_id, None, &params)
            .map_err(|e| envelope::err(&e))?;
        announce_resolved(&self.state, AUDIT_CONSUME, &ticket, "consumed", "ok", json!({})).await;

        let (project, agents_md) = rest::create_project(&self.state, &name, json!({}))
            .await
            .map_err(|e| envelope::err(&e))?;
        let current = self.state.current_project_id().await.map_err(|e| envelope::err(&e))?;
        let view = ProjectView::new(&project, &self.state.paths.home, current);
        Ok(envelope::ok(rest::view_with_agents_md(view, agents_md)))
    }
}

impl BossAgentMcp {
    /// 签发 `pending` 票据、审计并发 `confirmation.created`，返回预览契约。
    async fn preview_create(
        &self,
        project_id: i64,
        name: &str,
        template: Option<&str>,
        params: &Value,
    ) -> CallToolResult {
        let mut warnings = Vec::new();
        if template.is_some() {
            warnings.push("template 暂无可用模板，本次将被忽略".to_owned());
        }
        let projects_dir = self.state.paths.projects_dir.display().to_string();
        let preview = json!({
            "action": ACTION_CREATE_PROJECT,
            "title": "创建求职方向",
            "target": { "name": name },
            "params": params,
            "impact": format!(
                "将在 {projects_dir} 下创建方向工作区目录并渲染 AGENTS.md 与 .pi/mcp.json；首个方向会自动成为当前方向，其余不会自动切换。"
            ),
            "warnings": warnings,
        });
        preview_action(&self.state, ACTION_CREATE_PROJECT, project_id, None, params, preview).await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for BossAgentMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("bossagent", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "BossAgent 求职助手工具集。读工具可直接调用；写工具采用两阶段确认：首次调用返回 requiresConfirmation 预览，\
                 待用户在界面批准后，以完全相同参数并携带 confirmation_id 重放。不得自行批准，也不得把用户的自然语言同意当作批准。",
            )
    }
}
