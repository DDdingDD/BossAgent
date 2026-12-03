//! MCP 工具目录（PRD §4.2）。M0 仅 `projects` 组；读工具 `readOnlyHint`，写工具两阶段确认。

pub mod projects;

pub use projects::BossAgentMcp;

use rmcp::service::RequestContext;
use rmcp::RoleServer;

use super::context::McpScope;

/// 从请求上下文读取 `/mcp` 中间件注入的作用域（rmcp 把 HTTP `Parts` 带进 extensions）；
/// 缺失即请求未经 `mcp_auth`，视为未授权。
pub fn scope_of(ctx: &RequestContext<RoleServer>) -> Option<McpScope> {
    ctx.extensions
        .get::<http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<McpScope>().cloned())
}
