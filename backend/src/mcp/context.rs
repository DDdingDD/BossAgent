//! MCP 作用域（ADR-010）：`Authorization: Bearer <token>` → `McpScope{project_id, kind}`。
//!
//! Pi 方向 token 由 Rust 在每次启动 Pi 时生成，仅存在于 Pi 子进程 env 与 `.pi/mcp.json`；
//! `/mcp` 中间件用它反查作用域并注入 request extensions，工具内从不信任参数里的 `project_id`。

use std::collections::HashMap;
use std::sync::Mutex;

use serde::Serialize;

use crate::error::{AppError, ErrorCode};
use crate::util::{random_token, sha256_hex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeKind {
    /// Pi 进程持有的方向 token：方向由 scope 决定，可读可写（写需确认）。
    Pi,
    /// 外部只读 token（P1）：无方向 scope，读工具必须显式传 `project_id`，不可写。
    External,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct McpScope {
    /// `External` 为 `None`。
    pub project_id: Option<i64>,
    pub kind: ScopeKind,
}

impl McpScope {
    pub fn pi(project_id: i64) -> Self {
        Self {
            project_id: Some(project_id),
            kind: ScopeKind::Pi,
        }
    }

    /// 读工具解析方向：Pi scope 拒绝显式 `project_id`；External 必须显式给出。
    pub fn resolve_read(self, explicit: Option<i64>) -> Result<i64, AppError> {
        match self.kind {
            ScopeKind::Pi => {
                if explicit.is_some() {
                    return Err(AppError::validation(
                        "Pi 方向令牌不接受 project_id 参数，方向由令牌作用域决定",
                    ));
                }
                self.project_id
                    .ok_or_else(|| AppError::internal("Pi 作用域缺少 project_id"))
            }
            ScopeKind::External => explicit.ok_or_else(|| {
                AppError::validation("外部令牌没有方向作用域，读工具必须显式指定 project_id")
            }),
        }
    }

    /// 写工具解析方向：只有 Pi scope 可写。
    pub fn resolve_write(self) -> Result<i64, AppError> {
        match self.kind {
            ScopeKind::Pi => self
                .project_id
                .ok_or_else(|| AppError::internal("Pi 作用域缺少 project_id")),
            ScopeKind::External => Err(AppError::new(
                ErrorCode::Forbidden,
                "外部令牌为只读，不能调用写工具",
            )),
        }
    }
}

/// 内存态 `token 摘要 → McpScope` 注册表；进程重启即清空（与票据一致，ADR-008）。
#[derive(Default)]
pub struct TokenRegistry {
    scopes: Mutex<HashMap<String, McpScope>>,
}

impl TokenRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 为方向签发新的 Pi token（明文只返回一次，由调用方交给 Pi 子进程）。
    pub fn issue_pi(&self, project_id: i64) -> String {
        let token = random_token();
        self.insert(&token, McpScope::pi(project_id));
        token
    }

    /// 登记外部 token（明文由用户配置，服务端只保留摘要）。
    pub fn insert(&self, token: &str, scope: McpScope) {
        self.scopes
            .lock()
            .expect("token registry poisoned")
            .insert(sha256_hex(token.as_bytes()), scope);
    }

    pub fn resolve(&self, token: &str) -> Option<McpScope> {
        self.scopes
            .lock()
            .expect("token registry poisoned")
            .get(&sha256_hex(token.as_bytes()))
            .copied()
    }

    /// 方向删除 / Pi 重启前撤销其全部 token；返回撤销数量。
    pub fn revoke_project(&self, project_id: i64) -> usize {
        let mut scopes = self.scopes.lock().expect("token registry poisoned");
        let before = scopes.len();
        scopes.retain(|_, s| s.project_id != Some(project_id));
        before - scopes.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_resolves_and_revokes() {
        let reg = TokenRegistry::new();
        let t1 = reg.issue_pi(1);
        let t2 = reg.issue_pi(2);
        assert_eq!(reg.resolve(&t1), Some(McpScope::pi(1)));
        assert_eq!(reg.resolve(&t2), Some(McpScope::pi(2)));
        assert_eq!(reg.resolve("nope"), None);
        assert_eq!(reg.revoke_project(1), 1);
        assert_eq!(reg.resolve(&t1), None);
        assert_eq!(reg.resolve(&t2), Some(McpScope::pi(2)));
    }

    #[test]
    fn scope_resolution_rules() {
        let pi = McpScope::pi(7);
        assert_eq!(pi.resolve_read(None).unwrap(), 7);
        assert!(pi.resolve_read(Some(7)).is_err());
        assert!(pi.resolve_write().is_ok());

        let ext = McpScope {
            project_id: None,
            kind: ScopeKind::External,
        };
        assert!(ext.resolve_read(None).is_err());
        assert_eq!(ext.resolve_read(Some(3)).unwrap(), 3);
        assert_eq!(ext.resolve_write().unwrap_err().code, ErrorCode::Forbidden);
    }
}
