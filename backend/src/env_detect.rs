//! 环境检测：Node ≥ 22.19 · Pi 1.6.x · Python ≥ 3.10（ARCH §5.1 `env_detect`、§14.1）。
//!
//! 检测会同步执行子进程，调用方须经 `spawn_blocking`。Chrome / ChromeDriver 在 M1 / M4 加入。

use serde::Serialize;
use serde_json::json;

use crate::agent::locate;

pub const NODE_MIN: (u32, u32) = (22, 19);
pub const PYTHON_MIN: (u32, u32) = (3, 10);

#[derive(Debug, Clone, Serialize)]
pub struct ToolReport {
    pub found: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// 未找到或版本不符时的中文指引。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnvReport {
    pub checked_at: String,
    pub node: ToolReport,
    pub pi: ToolReport,
    pub python: ToolReport,
    pub all_ok: bool,
}

impl EnvReport {
    /// `GET /api/health` 的 `env` 摘要。
    pub fn summary(&self) -> serde_json::Value {
        json!({
            "node": self.node.version,
            "pi": self.pi.version,
            "python": self.python.version,
        })
    }
}

fn missing(hint: impl Into<String>) -> ToolReport {
    ToolReport {
        found: false,
        version: None,
        path: None,
        hint: Some(hint.into()),
    }
}

fn ok(version: String, path: Option<String>) -> ToolReport {
    ToolReport {
        found: true,
        version: Some(version),
        path,
        hint: None,
    }
}

fn with_hint(mut report: ToolReport, hint: String) -> ToolReport {
    report.hint = Some(hint);
    report
}

/// 执行全部检测。`pi_package_dir` 来自设置项 `pi.package_dir`（可为空）。
pub fn detect(pi_package_dir: Option<&str>) -> EnvReport {
    let node = detect_node();
    let pi = detect_pi(pi_package_dir);
    let python = detect_python();
    let all_ok = [&node, &pi, &python].iter().all(|r| r.found && r.hint.is_none());
    EnvReport {
        checked_at: crate::util::now_iso(),
        node,
        pi,
        python,
        all_ok,
    }
}

fn detect_node() -> ToolReport {
    match locate::node_version() {
        Some(v) => {
            let report = ok(format!("v{v}"), locate::node_exec_path().map(|p| p.display().to_string()));
            if semver_ge(&v, NODE_MIN.0, NODE_MIN.1) {
                report
            } else {
                with_hint(report, format!("Node 版本过低，需要 ≥ {}.{}", NODE_MIN.0, NODE_MIN.1))
            }
        }
        None => missing(format!(
            "未找到 node，请安装 Node.js ≥ {}.{}（Pi 的运行时）",
            NODE_MIN.0, NODE_MIN.1
        )),
    }
}

fn detect_pi(override_dir: Option<&str>) -> ToolReport {
    match locate::locate(override_dir) {
        Ok(pkg) => {
            let report = ok(pkg.version.clone(), Some(pkg.dir.display().to_string()));
            if locate::version_supported(&pkg.version) {
                report
            } else {
                with_hint(
                    report,
                    format!(
                        "Pi 版本 {} 不在支持范围 {}x 内，请升级：npm install -g {}@^1.6",
                        pkg.version,
                        locate::SUPPORTED_VERSION_PREFIX,
                        locate::PI_PACKAGE
                    ),
                )
            }
        }
        Err(e) => missing(format!("{e}；请安装：npm install -g {}", locate::PI_PACKAGE)),
    }
}

fn detect_python() -> ToolReport {
    // `python --version` 在不同版本 / 平台上可能输出到 stdout 或 stderr；商店别名退出码非零，已被过滤。
    let found = ["python", "python3"].iter().find_map(|cmd| {
        let output = std::process::Command::new(cmd).arg("--version").output().ok().filter(|o| o.status.success())?;
        let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let text = if text.is_empty() { String::from_utf8_lossy(&output.stderr).trim().to_owned() } else { text };
        let version = text.split_whitespace().nth(1).map(|v| v.trim_start_matches('v').to_owned())?;
        // 绝对路径供 sidecar spawn 使用（避开 PATH 上的商店别名）
        let exe = std::process::Command::new(cmd)
            .args(["-c", "import sys;print(sys.executable)"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|s| !s.is_empty());
        Some((version, exe))
    });
    let Some((version, exe)) = found else {
        return missing(format!("未找到 python，请安装 Python ≥ {}.{}", PYTHON_MIN.0, PYTHON_MIN.1));
    };
    let report = ok(version.clone(), exe);
    if semver_ge(&version, PYTHON_MIN.0, PYTHON_MIN.1) {
        report
    } else {
        with_hint(report, format!("Python 版本过低，需要 ≥ {}.{}", PYTHON_MIN.0, PYTHON_MIN.1))
    }
}

/// `major.minor.patch`（允许前导 `v`）是否 ≥ `(major, minor)`；解析失败视为不满足。
pub fn semver_ge(version: &str, major: u32, minor: u32) -> bool {
    parse_semver(version)
        .map(|(ma, mi, _)| (ma, mi) >= (major, minor))
        .unwrap_or(false)
}

fn parse_semver(version: &str) -> Option<(u32, u32, u32)> {
    let core = version.trim().trim_start_matches('v').split('-').next()?;
    let mut parts = core.split('.');
    let ma = parts.next()?.parse().ok()?;
    let mi = parts.next()?.parse().ok()?;
    let pa = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    Some((ma, mi, pa))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_compare() {
        assert!(semver_ge("22.19.0", 22, 19));
        assert!(semver_ge("v24.12.0", 22, 19));
        assert!(!semver_ge("22.18.9", 22, 19));
        assert!(semver_ge("3.14.3", 3, 10));
        assert!(!semver_ge("3.9", 3, 10));
        assert!(!semver_ge("garbage", 0, 0));
    }

    #[test]
    fn detect_runs_on_this_machine() {
        let report = detect(None);
        eprintln!("{}", serde_json::to_string_pretty(&report).unwrap());
        assert!(report.node.found, "测试机需要 node");
    }
}
