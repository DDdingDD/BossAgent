//! MCP 服务（ARCH §9.4、ADR-010）：`/mcp` 挂载、工具目录、确认票据与作用域。
//!
//! `/mcp` 不走运行时令牌层：`api::auth::mcp_auth` 解析 `Authorization: Bearer` →
//! [`context::McpScope`] 注入 request extensions；rmcp 把 HTTP `Parts` 带进
//! `RequestContext.extensions`，工具内由此读取方向，从不信任参数。

pub mod confirm;
pub mod context;
pub mod envelope;
pub mod preview_contract;
pub mod tools;

use std::sync::Arc;

use axum::{middleware, Router};
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::bus::{KIND_CONFIRMATION_CREATED, KIND_CONFIRMATION_RESOLVED};
use crate::state::AppState;
use confirm::Ticket;

pub use context::{McpScope, ScopeKind, TokenRegistry};
pub use tools::BossAgentMcp;

/// 构建带 Bearer 鉴权层的 `/mcp` 子路由（在运行时令牌层之外挂载，由调用方统一 `with_state`）。
pub fn router(state: AppState) -> Router<AppState> {
    let port = state.actual_port;
    let factory_state = state.clone();
    let svc = StreamableHttpService::new(
        move || Ok(BossAgentMcp::new(factory_state.clone())),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default().with_allowed_hosts([format!("127.0.0.1:{port}")]),
    );
    Router::new().nest_service(
        "/mcp",
        tower::ServiceBuilder::new()
            .layer(middleware::from_fn_with_state(state, crate::api::auth::mcp_auth))
            .service(svc),
    )
}

/// 审计动作名（ARCH §8.5）：issue / approve / reject / consume / expired；`superseded` 以 reject 的原因记录。
pub const AUDIT_ISSUE: &str = "confirmation.issue";
pub const AUDIT_APPROVE: &str = "confirmation.approve";
pub const AUDIT_REJECT: &str = "confirmation.reject";
pub const AUDIT_CONSUME: &str = "confirmation.consume";
pub const AUDIT_EXPIRE: &str = "confirmation.expire";

/// 票据创建：审计 + `confirmation.created` 事件（UI 据此渲染确认卡片）；被取代的旧票据另发 `resolved`。
pub async fn announce_created(state: &AppState, issued: &confirm::Issued) {
    let t = &issued.ticket;
    let _ = state
        .audit
        .record(
            AUDIT_ISSUE,
            Some(&t.id.to_string()),
            Some(t.project_id),
            Some(&t.fingerprint),
            "ok",
            json!({ "action": t.action, "job_id": t.job_id, "expires_at": t.expires_at_iso() }),
        )
        .await;
    state
        .bus
        .publish(KIND_CONFIRMATION_CREATED, Some(t.project_id), t.to_value());
    for old in &issued.superseded {
        announce_resolved(state, AUDIT_REJECT, old, "rejected", "ok", json!({ "superseded_by": t.id })).await;
    }
}

/// 票据状态变化：审计 + `confirmation.resolved{id, action, status, result?, reason?}`。
/// `status` 由调用方给出（过期票据内部状态仍是 pending / approved，但对外为 `expired`）。
pub async fn announce_resolved(
    state: &AppState,
    action: &str,
    t: &Ticket,
    status: &str,
    result: &str,
    detail: Value,
) {
    let _ = state
        .audit
        .record(
            action,
            Some(&t.id.to_string()),
            Some(t.project_id),
            Some(&t.fingerprint),
            result,
            json!({
                "action": t.action,
                "job_id": t.job_id,
                "status": status,
                "reason": t.reject_reason,
                "detail": detail,
            }),
        )
        .await;
    state.bus.publish(
        KIND_CONFIRMATION_RESOLVED,
        Some(t.project_id),
        json!({
            "id": t.id,
            "action": t.action,
            "status": status,
            "result": result,
            "reason": t.reject_reason,
            "detail": detail,
        }),
    );
}

/// 每 60 s 清理过期票据并审计（ARCH §8.5）；随 `shutdown` 退出。
pub async fn run_expiry_sweep(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    let mut interval = tokio::time::interval(confirm::CLEANUP_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = interval.tick() => {}
            _ = shutdown_rx.changed() => return,
        }
        for t in state.confirm.expire_due() {
            tracing::info!(ticket = %t.id, action = %t.action, "confirmation ticket expired");
            announce_resolved(&state, AUDIT_EXPIRE, &t, "expired", "expired", json!({})).await;
        }
    }
}
