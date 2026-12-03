//! 环境变量与路径（ARCH §12.3、§5.1 `config`）。
//!
//! Electron 传入：`BOSSAGENT_HOME` · `BOSSAGENT_PORT`（0 = 自动）· `BOSSAGENT_RUNTIME_TOKEN` ·
//! `BOSSAGENT_RESOURCE_DIR` · `BOSSAGENT_WEB_DIR`（打包版）；dev 下另有 `BOSSAGENT_DEV=1` +
//! `BOSSAGENT_VITE_PORT`。Rust 自身 env 中的令牌不继承给任何子进程（由 `agent::pi_proc` 的白名单保证）。

use std::path::{Path, PathBuf};

use crate::error::AppError;

#[derive(Debug, Clone)]
pub struct EnvConfig {
    pub home: PathBuf,
    pub port: u16,
    pub runtime_token: Option<String>,
    pub resource_dir: PathBuf,
    pub web_dir: Option<PathBuf>,
    /// Vite 端口；仅 `BOSSAGENT_DEV=1` 时为 `Some`，用于 Origin 白名单追加。
    pub dev: Option<u16>,
}

impl EnvConfig {
    pub fn from_env() -> Result<Self, AppError> {
        let home = match std::env::var_os("BOSSAGENT_HOME") {
            Some(v) if !v.is_empty() => PathBuf::from(v),
            _ => default_home()?,
        };
        let port = match std::env::var("BOSSAGENT_PORT") {
            Ok(s) if !s.trim().is_empty() => s
                .trim()
                .parse::<u16>()
                .map_err(|_| AppError::validation(format!("BOSSAGENT_PORT 不是合法端口：{s}")))?,
            _ => 0,
        };
        let runtime_token = std::env::var("BOSSAGENT_RUNTIME_TOKEN")
            .ok()
            .filter(|s| !s.is_empty());
        let resource_dir = std::env::var_os("BOSSAGENT_RESOURCE_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(default_resource_dir);
        let web_dir = std::env::var_os("BOSSAGENT_WEB_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let dev = match std::env::var("BOSSAGENT_DEV").as_deref() {
            Ok("1") => Some(
                std::env::var("BOSSAGENT_VITE_PORT")
                    .ok()
                    .and_then(|s| s.trim().parse::<u16>().ok())
                    .unwrap_or(5173),
            ),
            _ => None,
        };
        Ok(Self {
            home,
            port,
            runtime_token,
            resource_dir,
            web_dir,
            dev,
        })
    }

    pub fn is_dev(&self) -> bool {
        self.dev.is_some()
    }

    /// REST / WS 允许的 `Origin` 白名单：打包版只有后端自身同源；dev 追加 Vite 源（ARCH §11.2）。
    pub fn allowed_origins(&self, actual_port: u16) -> Vec<String> {
        let mut origins = vec![format!("http://127.0.0.1:{actual_port}")];
        if let Some(p) = self.dev {
            origins.push(format!("http://localhost:{p}"));
            origins.push(format!("http://127.0.0.1:{p}"));
        }
        origins
    }
}

fn default_home() -> Result<PathBuf, AppError> {
    let base = dirs::document_dir()
        .or_else(dirs::home_dir)
        .ok_or_else(|| AppError::internal("无法确定用户文档目录，请设置 BOSSAGENT_HOME"))?;
    Ok(base.join("BossAgent"))
}

fn default_resource_dir() -> PathBuf {
    // 开发态回退到仓库内 resources/；打包版由 Electron 传入 BOSSAGENT_RESOURCE_DIR。
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|p| p.join("resources"))
        .unwrap_or_else(|| PathBuf::from("resources"))
}

/// 由 `home` 派生的全部固定路径（ARCH §5.1 `Paths`）。
#[derive(Debug, Clone)]
pub struct Paths {
    pub home: PathBuf,
    pub db: PathBuf,
    pub projects_dir: PathBuf,
    pub logs: PathBuf,
    /// `<HOME>/agent/pi`，作为 `PI_CODING_AGENT_DIR` 交给 Pi（ADR-021）。
    pub agent_pi: PathBuf,
    pub resource_dir: PathBuf,
}

impl Paths {
    pub fn new(home: impl Into<PathBuf>, resource_dir: impl Into<PathBuf>) -> Self {
        let home = home.into();
        Self {
            db: home.join("bossagent.db"),
            projects_dir: home.join("projects"),
            logs: home.join("logs"),
            agent_pi: home.join("agent").join("pi"),
            home,
            resource_dir: resource_dir.into(),
        }
    }

    pub fn from_config(cfg: &EnvConfig) -> Self {
        Self::new(cfg.home.clone(), cfg.resource_dir.clone())
    }

    /// `projects/p_<id>`，不随重命名变化。
    pub fn project_workspace(&self, id: i64) -> PathBuf {
        self.projects_dir.join(format!("p_{id}"))
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        for dir in [&self.home, &self.projects_dir, &self.logs, &self.agent_pi] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    pub fn audit_log(&self) -> PathBuf {
        self.logs.join("agent-audit.log")
    }

    pub fn app_log_dir(&self) -> &Path {
        &self.logs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_derived_from_home() {
        let p = Paths::new("/tmp/home", "/tmp/res");
        assert_eq!(p.db, PathBuf::from("/tmp/home/bossagent.db"));
        assert_eq!(p.project_workspace(7), PathBuf::from("/tmp/home/projects/p_7"));
        assert_eq!(p.agent_pi, PathBuf::from("/tmp/home/agent/pi"));
        assert_eq!(p.audit_log(), PathBuf::from("/tmp/home/logs/agent-audit.log"));
    }
}
