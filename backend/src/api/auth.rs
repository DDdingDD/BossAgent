//! 鉴权（ARCH §9.1、§9.4、§11.2、ADR-009、ADR-010）。
//!
//! - `require_runtime_token`：覆盖全部 REST 与 `/ws/*` 升级请求——`X-BossAgent-Token` 常量时间比较 +
//!   `Origin` 白名单 + `Host` 校验。
//! - `mcp_auth`：`/mcp` 专用——解析 `Authorization: Bearer <方向 token>` → `McpScope` 注入 request
//!   extensions；`Host` / `Origin` 规则同上（Origin 缺失不拒，Node 客户端通常不发）。
//!
//! 查询参数中的令牌一律忽略——令牌只允许出现在请求头。

use axum::extract::{Request, State};
use axum::http::HeaderMap;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use subtle::ConstantTimeEq;

use crate::error::AppError;
use crate::state::AppState;

pub const TOKEN_HEADER: &str = "x-bossagent-token";

/// `Host` 必须精确为 `127.0.0.1:<port>`（防 DNS rebinding）；`Origin` 存在时必须在白名单，非浏览器请求放行。
pub fn check_host_and_origin(state: &AppState, headers: &HeaderMap) -> Result<(), AppError> {
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let expected_host = state.expected_host();
    if host != expected_host {
        return Err(AppError::forbidden(format!("Host 必须为 {expected_host}")));
    }

    if let Some(origin) = headers.get(axum::http::header::ORIGIN) {
        let origin = origin.to_str().map_err(|_| AppError::forbidden("Origin 头非法"))?;
        if !state.origin_whitelist().iter().any(|o| o == origin) {
            return Err(AppError::forbidden(format!("Origin 不在白名单：{origin}")));
        }
    }
    Ok(())
}

pub fn check_request(state: &AppState, headers: &HeaderMap) -> Result<(), AppError> {
    check_host_and_origin(state, headers)?;

    // 运行时令牌：Electron 总是传入；手工调试未设置时不校验（仅绑定回环）。
    if let Some(token) = &state.cfg.runtime_token {
        let presented = headers
            .get(TOKEN_HEADER)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !constant_time_eq(presented.as_bytes(), token.as_bytes()) {
            return Err(AppError::unauthorized("缺少或错误的 X-BossAgent-Token"));
        }
    }
    Ok(())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.ct_eq(b).into()
}

pub async fn require_runtime_token(State(state): State<AppState>, req: Request, next: Next) -> Response {
    // 诊断日志（ARCH §14.1 验证项 #1）：REST 与 `ws://` 升级请求是否带令牌头——只记"有无"，绝不记令牌值
    let headers = req.headers();
    let is_ws = headers
        .get(axum::http::header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|u| u.eq_ignore_ascii_case("websocket"));
    tracing::debug!(
        method = %req.method(),
        path = %req.uri().path(),
        ws = is_ws,
        token_header = headers.contains_key(TOKEN_HEADER),
        origin = headers.get(axum::http::header::ORIGIN).and_then(|v| v.to_str().ok()).unwrap_or("-"),
        "runtime request"
    );
    match check_request(&state, headers) {
        Ok(()) => next.run(req).await,
        Err(e) => {
            tracing::debug!(code = e.code.as_str(), "runtime request rejected");
            e.into_response()
        }
    }
}

/// `Authorization: Bearer <token>` → 方向作用域；失败 → 401 JSON 信封（不是 MCP 协议错误）。
pub async fn mcp_auth(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    if let Err(e) = check_host_and_origin(&state, req.headers()) {
        return e.into_response();
    }
    let scope = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .and_then(|t| state.agent_tokens.resolve(t));
    match scope {
        Some(scope) => {
            req.extensions_mut().insert(scope);
            next.run(req).await
        }
        None => AppError::unauthorized("缺少或错误的方向令牌（Authorization: Bearer）").into_response(),
    }
}
