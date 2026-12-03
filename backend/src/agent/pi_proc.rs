//! Pi 子进程（ARCH §6.1、ADR-003、§8.6）：以 `node <cli.js>` 启动，env 经 `env_clear()` 后按白名单注入。
//!
//! **`BOSSAGENT_RUNTIME_TOKEN` 永不传给 Pi**：Pi 扩展是进程内 Node 代码，一旦继承运行时令牌即可绕过
//! "Agent 无 approve 能力"（§8.5、§11.1）。Pi 只持有方向作用域 token（`BOSSAGENT_AGENT_TOKEN`，ADR-010）。

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

use crate::agent::locate::{self, PiPackage};
use crate::error::AppError;

/// 允许子进程（Pi / sidecar）从 Rust 进程继承的环境变量（大小写不敏感）；其余一律清除。
pub const ENV_WHITELIST: &[&str] = &["PATH", "SystemRoot", "TEMP", "USERPROFILE", "APPDATA", "LOCALAPPDATA"];

pub const ENV_PORT: &str = "BOSSAGENT_PORT";
pub const ENV_AGENT_TOKEN: &str = "BOSSAGENT_AGENT_TOKEN";
pub const ENV_PROJECT_ID: &str = "BOSSAGENT_PROJECT_ID";
/// 自管 Pi agent 目录（ADR-021）。
pub const ENV_AGENT_DIR: &str = "PI_CODING_AGENT_DIR";

/// 只声明 `mcp__bossagent__*` 工具；内置工具与 `tool_search` 均不声明（§6.2、§6.10）。
pub const TOOLS_ARG: &str = "mcp__bossagent__*";

/// 注入给 Pi 的专属环境变量。
#[derive(Debug, Clone)]
pub struct PiEnv {
    pub port: u16,
    pub agent_token: String,
    pub project_id: i64,
    pub agent_dir: PathBuf,
}

/// §6.1 命令行参数（cwd 由调用方另行传入）。
#[derive(Debug, Clone)]
pub struct PiArgs {
    /// `--session-dir <工作区>/agent/sessions`
    pub session_dir: PathBuf,
    /// 最近会话文件；`None` 时省略，启动后 `new_session`
    pub session: Option<PathBuf>,
    /// `-e <资源目录>/pi-extensions/bossagent.ts`
    pub extension: PathBuf,
    /// 方向默认模型 `provider/modelId`；未配置时省略并进入 `NoModel`
    pub model: Option<String>,
}

pub struct SpawnedPi {
    pub child: Child,
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
    pub stderr: ChildStderr,
}

/// 组装完整环境：白名单继承 + Pi 专属变量。
pub fn whitelisted_env(env: &PiEnv) -> BTreeMap<OsString, OsString> {
    let mut out = BTreeMap::new();
    for (k, v) in std::env::vars_os() {
        let name = k.to_string_lossy();
        if ENV_WHITELIST.iter().any(|w| name.eq_ignore_ascii_case(w)) {
            out.insert(k, v);
        }
    }
    out.insert(ENV_PORT.into(), env.port.to_string().into());
    out.insert(ENV_AGENT_TOKEN.into(), env.agent_token.clone().into());
    out.insert(ENV_PROJECT_ID.into(), env.project_id.to_string().into());
    out.insert(ENV_AGENT_DIR.into(), env.agent_dir.clone().into_os_string());
    out
}

/// `node <cli.js> --mode rpc …`（ADR-003：Windows 下不经过 `pi.cmd` 垫片）。
pub fn build_command(cli: &Path, args: &PiArgs, cwd: &Path, env: &PiEnv) -> Command {
    let mut cmd = Command::new(locate::node_exec_path().unwrap_or_else(|| PathBuf::from("node")));
    cmd.arg(cli)
        .arg("--mode")
        .arg("rpc")
        .arg("--session-dir")
        .arg(&args.session_dir)
        .arg("-e")
        .arg(&args.extension)
        .arg("--tools")
        .arg(TOOLS_ARG)
        .arg("--approve");
    if let Some(session) = &args.session {
        cmd.arg("--session").arg(session);
    }
    if let Some(model) = &args.model {
        cmd.arg("--model").arg(model);
    }
    cmd.current_dir(cwd)
        .env_clear()
        .envs(whitelisted_env(env))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000 /* CREATE_NO_WINDOW */);
    cmd
}

/// 启动 Pi；三个标准流均为管道（stdout 仅协议、stderr 诊断）。
pub fn spawn(pkg: &PiPackage, args: &PiArgs, cwd: &Path, env: &PiEnv) -> Result<SpawnedPi, AppError> {
    let mut child = build_command(&pkg.cli, args, cwd, env)
        .spawn()
        .map_err(|e| AppError::pi_unavailable(format!("启动 Pi 失败（{}）：{e}", pkg.cli.display())))?;
    let stdin = child.stdin.take().ok_or_else(|| AppError::internal("Pi stdin 未创建"))?;
    let stdout = child.stdout.take().ok_or_else(|| AppError::internal("Pi stdout 未创建"))?;
    let stderr = child.stderr.take().ok_or_else(|| AppError::internal("Pi stderr 未创建"))?;
    Ok(SpawnedPi { child, stdin, stdout, stderr })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitelist_drops_everything_else_and_adds_pi_vars() {
        // SAFETY: 单线程测试进程内临时设置；其他单元测试不读取这些变量
        unsafe {
            std::env::set_var("BOSSAGENT_RUNTIME_TOKEN", "secret-must-not-leak");
            std::env::set_var("BOSSAGENT_SOMETHING_ELSE", "x");
        }
        let env = PiEnv {
            port: 43127,
            agent_token: "tok".into(),
            project_id: 7,
            agent_dir: PathBuf::from("/home/agent/pi"),
        };
        let vars = whitelisted_env(&env);
        let get = |k: &str| {
            vars.iter()
                .find(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case(k))
                .map(|(_, v)| v.to_string_lossy().to_string())
        };
        assert_eq!(get(ENV_PORT).as_deref(), Some("43127"));
        assert_eq!(get(ENV_AGENT_TOKEN).as_deref(), Some("tok"));
        assert_eq!(get(ENV_PROJECT_ID).as_deref(), Some("7"));
        assert_eq!(get(ENV_AGENT_DIR).as_deref(), Some("/home/agent/pi"));
        assert_eq!(get("BOSSAGENT_RUNTIME_TOKEN"), None);
        assert_eq!(get("BOSSAGENT_SOMETHING_ELSE"), None);
        assert!(get("PATH").is_some() || get("Path").is_some(), "PATH 必须保留");
        unsafe {
            std::env::remove_var("BOSSAGENT_RUNTIME_TOKEN");
            std::env::remove_var("BOSSAGENT_SOMETHING_ELSE");
        }
    }
}
