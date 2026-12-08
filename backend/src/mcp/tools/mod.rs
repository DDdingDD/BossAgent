//! MCP 工具目录（PRD §4.2）。按领域分组，各组一个 `#[tool_router]`，在 `BossAgentMcp::new` 里合成一个
//! `ToolRouter`：`projects`（方向）、`collection`（采集配置 / 登录 / 采集任务与状态）、`jobs`（岗位库）、
//! `resumes`（简历）、`profile`（求职档案）、`candidates`（候选与 Agent 评估）、`messaging`（HR 沟通与平台写）、
//! `interviews`（模拟面试）。
//! 读工具 `readOnlyHint`；写工具两阶段确认（`stop_collection` 除外：停止不破坏数据，PRD F-02-04 免确认）。
//! 平台写（`send_*` / `exchange_wechat`）不走这里的 [`preview_action`]，而经 [`crate::messaging`]：预检更严、票据带文本哈希，
//! 消费与审计都在执行器内完成。

pub mod candidates;
pub mod collection;
pub mod interviews;
pub mod jobs;
pub mod messaging;
pub mod profile;
pub mod projects;
pub mod resumes;

pub use projects::BossAgentMcp;

use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::RoleServer;
use serde_json::Value;

use super::context::McpScope;
use super::{announce_created, envelope};
use crate::state::AppState;

/// 从请求上下文读取 `/mcp` 中间件注入的作用域（rmcp 把 HTTP `Parts` 带进 extensions）；
/// 缺失即请求未经 `mcp_auth`，视为未授权。
pub fn scope_of(ctx: &RequestContext<RoleServer>) -> Option<McpScope> {
    ctx.extensions
        .get::<http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<McpScope>().cloned())
}

/// 写工具的预览阶段（ARCH §8.5）：签发 `pending` 票据、审计并广播 `confirmation.created`，
/// 返回 `CONFIRMATION_REQUIRED` 信封。`params` 必须与重放时 `consume` 用的参数完全一致（指纹）。
pub async fn preview_action(
    state: &AppState,
    action: &str,
    project_id: i64,
    job_id: Option<i64>,
    params: &Value,
    preview: Value,
) -> CallToolResult {
    // 确认卡片只认契约里登记的键：违约在测试与调试构建里立即暴露，发布构建只告警（问题描述里只有键名）
    if let Err(problem) = super::preview_contract::check(&preview, action, job_id) {
        debug_assert!(false, "{problem}");
        tracing::warn!("confirmation preview violated its contract: {problem}");
    }
    let issued = state.confirm.issue(action, project_id, job_id, params, preview, None);
    announce_created(state, &issued).await;
    envelope::confirmation_required(&issued.ticket, time::OffsetDateTime::now_utc())
}
