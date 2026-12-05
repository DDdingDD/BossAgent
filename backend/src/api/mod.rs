//! HTTP 入口：REST 目录（`rest`）、鉴权中间件（`auth`）、WebSocket（`ws`）、`/mcp`、静态托管。
//!
//! 两套鉴权彼此独立：`/api/*`、`/ws/*` 走运行时令牌层；`/mcp` 走方向 token（Bearer）层，
//! 挂载在运行时令牌层之外（Pi 进程不持有运行时令牌）。打包版前端由 Rust 同源托管。

use axum::{middleware, Router};
use tower_http::services::{ServeDir, ServeFile};

use crate::mcp;
use crate::state::AppState;

pub mod auth;
pub mod rest;
pub mod ws;

/// 组装完整 Router：`/api/*` + `/ws/*` + 打包版静态文件（运行时令牌层）与 `/mcp`（Bearer 方向 token 层）。
pub fn build_router(state: AppState) -> Router {
    // 只读页面探针只在开发构建（`BOSSAGENT_DEV=1`）注册（ARCH §9.7）
    let mut api = rest::router();
    if state.cfg.is_dev() {
        api = api.merge(rest::dev::router());
    }
    // 运行时令牌层只覆盖其下已有的路由与 fallback（layer 作用于此前添加的路由）。
    let mut protected = Router::new()
        .nest("/api", api)
        .route("/ws/agent", axum::routing::get(ws::agent_ws))
        .route("/ws/tasks", axum::routing::get(ws::tasks_ws));

    // 打包版：Rust 同源托管 web/dist（决策见计划；回写 ARCH §9.1 / ADR-009）。`/api/*`、`/mcp` 不回落。
    if let Some(web_dir) = &state.cfg.web_dir {
        let index = web_dir.join("index.html");
        protected = protected.fallback_service(ServeDir::new(web_dir).not_found_service(ServeFile::new(index)));
    }
    let protected = protected.layer(middleware::from_fn_with_state(
        state.clone(),
        auth::require_runtime_token,
    ));

    // `/mcp` 必须在令牌层之外：Pi 进程只持有方向 token，不持有运行时令牌。
    Router::new()
        .merge(protected)
        .merge(mcp::router(state.clone()))
        .with_state(state)
}
