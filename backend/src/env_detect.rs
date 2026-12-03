//! 环境检测：Node ≥ 22.19 · Pi 1.6.x · Python ≥ 3.10 · Chrome 桌面版（ARCH §5.1 `env_detect`、§14.1）。
//!
//! 检测会同步执行子进程，调用方须经 `spawn_blocking`。ChromeDriver 在 M4 加入。

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::json;

use crate::agent::locate;
use crate::process;

pub const NODE_MIN: (u32, u32) = (22, 19);
pub const PYTHON_MIN: (u32, u32) = (3, 10);
/// Chrome 缺失时的指引（AC-09-1）。
pub const CHROME_HINT: &str = "未找到 Chrome，请安装 Chrome 桌面版：https://www.google.com/chrome/";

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
    pub chrome: ToolReport,
    pub all_ok: bool,
}

impl EnvReport {
    /// `GET /api/health` 的 `env` 摘要。
    pub fn summary(&self) -> serde_json::Value {
        json!({
            "node": self.node.version,
            "pi": self.pi.version,
            "python": self.python.version,
            "chrome": self.chrome.version,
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
    let chrome = detect_chrome();
    let all_ok = [&node, &pi, &python, &chrome].iter().all(|r| r.found && r.hint.is_none());
    EnvReport {
        checked_at: crate::util::now_iso(),
        node,
        pi,
        python,
        chrome,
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

/// Chrome 桌面版：定位 `chrome.exe`（注册表 `App Paths` → 常见安装目录），版本取 `Application\<版本>\chrome.dll` 目录名，
/// 取不到再用 PowerShell 读文件版本信息。
fn detect_chrome() -> ToolReport {
    chrome_report(chrome_executable().as_deref(), |path| chrome_version(path).or_else(|| chrome_file_version(path)))
}

/// 由定位结果与版本生成报告：找不到 → [`CHROME_HINT`]；找到但读不到版本 → `found` 且无 `version`。
fn chrome_report(path: Option<&Path>, version: impl FnOnce(&Path) -> Option<String>) -> ToolReport {
    match path {
        Some(path) => ToolReport {
            found: true,
            version: version(path),
            path: Some(path.display().to_string()),
            hint: None,
        },
        None => missing(CHROME_HINT),
    }
}

/// `chrome.exe` 路径：注册表 `App Paths\chrome.exe`（HKLM / HKCU）→ `%LOCALAPPDATA%` → Program Files / Program Files (x86)。
fn chrome_executable() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        for root in ["HKLM", "HKCU"] {
            let key = format!(r"{root}\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\chrome.exe");
            if let Some(text) = process::run_text(
                process::hidden("reg").args(["query", &key, "/ve"]),
                std::time::Duration::from_secs(5),
            ) {
                candidates.extend(reg_default_value(&text).map(PathBuf::from));
            }
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local).join(r"Google\Chrome\Application\chrome.exe"));
    }
    for program_files in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(dir) = std::env::var_os(program_files) {
            candidates.push(PathBuf::from(dir).join(r"Google\Chrome\Application\chrome.exe"));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// `reg query <key> /ve` 输出中的默认值：`    (Default)    REG_SZ    C:\...\chrome.exe`。
fn reg_default_value(text: &str) -> Option<String> {
    text.lines()
        .find(|l| l.contains("REG_SZ"))
        .and_then(|l| l.split("REG_SZ").nth(1))
        .map(|v| v.trim().trim_matches('"').to_owned())
        .filter(|v| !v.is_empty())
}

/// 版本目录名中取最高版本：`Application\<major.minor.build.patch>\chrome.dll` 必须存在。
fn chrome_version(exe: &Path) -> Option<String> {
    let mut best: Option<((u32, u32, u32, u32), String)> = None;
    for entry in std::fs::read_dir(exe.parent()?).ok()?.flatten() {
        let path = entry.path();
        if !path.is_dir() || !path.join("chrome.dll").is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(parts) = parse_version_parts(&name) else {
            continue;
        };
        if best.as_ref().is_none_or(|(k, _)| parts > *k) {
            best = Some((parts, name));
        }
    }
    best.map(|(_, name)| name)
}

fn parse_version_parts(version: &str) -> Option<(u32, u32, u32, u32)> {
    let mut it = version.split('.');
    let a = it.next()?.parse().ok()?;
    let b = it.next()?.parse().ok()?;
    let c = it.next()?.parse().ok()?;
    let d = it.next()?.parse().ok()?;
    if it.next().is_some() {
        return None;
    }
    Some((a, b, c, d))
}

/// 文件版本信息（PowerShell `(Get-Item).VersionInfo.ProductVersion`，约 1 s；非 Windows 为 `None`）。
fn chrome_file_version(exe: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        let script = format!("(Get-Item -LiteralPath '{}').VersionInfo.ProductVersion", exe.display().to_string().replace('\'', "''"));
        let text = process::run_text(
            process::hidden("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &script]),
            std::time::Duration::from_secs(15),
        )?;
        let version = text.lines().next()?.trim();
        (!version.is_empty()).then(|| version.to_owned())
    }
    #[cfg(not(windows))]
    {
        None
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
        assert_eq!(report.summary()["chrome"], json!(report.chrome.version));
    }

    #[test]
    fn chrome_report_missing_and_found() {
        let missing = chrome_report(None, |_| unreachable!("无路径不读版本"));
        assert!(!missing.found && missing.version.is_none() && missing.path.is_none());
        assert_eq!(missing.hint.as_deref(), Some(CHROME_HINT));

        let found = chrome_report(Some(Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe")), |_| Some("130.0.6723.69".to_owned()));
        assert!(found.found && found.hint.is_none());
        assert_eq!(found.version.as_deref(), Some("130.0.6723.69"));
        assert_eq!(found.path.as_deref(), Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"));

        // 找到但读不到版本：仍算 found（版本未知不阻断）
        let unknown = chrome_report(Some(Path::new(r"C:\chrome.exe")), |_| None);
        assert!(unknown.found && unknown.version.is_none() && unknown.hint.is_none());
    }

    #[test]
    fn reg_query_default_value_is_parsed() {
        let text = "\nHKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\chrome.exe\r\n    (Default)    REG_SZ    C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe\r\n    Path    REG_SZ    C:\\Program Files\\Google\\Chrome\\Application\r\n\r\n";
        assert_eq!(reg_default_value(text).as_deref(), Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"));
        assert_eq!(reg_default_value("    (Default)    REG_SZ    \"D:\\Apps\\chrome.exe\"\r\n").as_deref(), Some(r"D:\Apps\chrome.exe"));
        assert_eq!(reg_default_value("ERROR: The system was unable to find the specified registry key or value."), None);
        assert_eq!(reg_default_value(""), None);
    }

    #[test]
    fn chrome_version_picks_highest_version_dir_with_chrome_dll() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Application");
        std::fs::create_dir_all(app.join("130.0.6723.69")).unwrap();
        std::fs::write(app.join("130.0.6723.69").join("chrome.dll"), b"").unwrap();
        // 更高版本目录但 chrome.dll 缺失（升级中途 / 残留）：不算
        std::fs::create_dir_all(app.join("131.0.1.2")).unwrap();
        std::fs::create_dir_all(app.join("Setup")).unwrap();
        std::fs::write(app.join("chrome.exe"), b"").unwrap();
        assert_eq!(chrome_version(&app.join("chrome.exe")).as_deref(), Some("130.0.6723.69"));

        std::fs::write(app.join("131.0.1.2").join("chrome.dll"), b"").unwrap();
        assert_eq!(chrome_version(&app.join("chrome.exe")).as_deref(), Some("131.0.1.2"));
        assert!(chrome_version(&dir.path().join("nowhere").join("chrome.exe")).is_none());
        assert!(parse_version_parts("130.0.6723").is_none() && parse_version_parts("130.0.6723.69.1").is_none());
        assert_eq!(parse_version_parts("130.0.6723.69"), Some((130, 0, 6723, 69)));
    }
}
