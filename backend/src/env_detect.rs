//! 环境检测：Node ≥ 22.19 · Pi 1.6.x · 采集 sidecar（随包 `worker.exe`，或脚本 `worker.py` + Python ≥ 3.10）·
//! Chrome 桌面版 · ChromeDriver（ARCH §5.1 `env_detect`、§14.1、§9.7）。
//!
//! 检测会同步执行子进程，调用方须经 `spawn_blocking`。

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use serde_json::json;

use crate::agent::locate;
use crate::browser::driver;
use crate::process;
use crate::tasks::sidecar::WorkerTarget;

pub const NODE_MIN: (u32, u32) = (22, 19);
pub const PYTHON_MIN: (u32, u32) = (3, 10);
/// Chrome 缺失时的指引（AC-09-1）。
pub const CHROME_HINT: &str = "未找到 Chrome，请安装 Chrome 桌面版：https://www.google.com/chrome/";
/// 找到 ChromeDriver 但读不到版本时的指引。
pub const CHROMEDRIVER_VERSION_HINT: &str = "ChromeDriver 已找到但读不到版本，请确认它是与 Chrome 大版本一致的 Chrome for Testing 版本";
/// `chromedriver --version` 的执行上限。
const DRIVER_VERSION_TIMEOUT: Duration = Duration::from_secs(10);
/// 既没有随包 `worker.exe` 也没有 `worker.py` 时的指引。
pub const WORKER_HINT: &str = "未找到采集 sidecar（worker.exe / worker.py），请重新安装 BossAgent";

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

/// 采集 sidecar 的形态（M6 阶段 C，ADR-023）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerKind {
    /// 安装包里 PyInstaller one-dir 的 `worker.exe`：不需要本机 Python。
    Exe,
    /// 源码 `worker.py`（开发态）：需要本机 Python。
    Script,
}

impl WorkerKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            WorkerKind::Exe => "exe",
            WorkerKind::Script => "script",
        }
    }
}

/// 采集 sidecar 的定位结果（规则同 [`WorkerTarget::locate`]，与后端实际拉起 sidecar 的位置一致）。
#[derive(Debug, Clone, Serialize)]
pub struct WorkerReport {
    pub found: bool,
    /// `worker.exe` 与 `worker.py` 都没有时为 `None`。
    pub kind: Option<WorkerKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnvReport {
    pub checked_at: String,
    pub node: ToolReport,
    pub pi: ToolReport,
    pub python: ToolReport,
    /// 采集 sidecar：随包（`exe`）时本机 Python 不参与 [`Self::all_ok`]。
    pub worker: WorkerReport,
    pub chrome: ToolReport,
    /// M4：页面通道依赖的 ChromeDriver（设置 `chromedriver.path` → `<HOME>/driver` → PATH；大版本须与 Chrome 一致）。
    pub chromedriver: ToolReport,
    pub all_ok: bool,
}

impl EnvReport {
    /// 组装报告并得出 `all_ok`。
    fn new(node: ToolReport, pi: ToolReport, python: ToolReport, chrome: ToolReport, chromedriver: ToolReport, worker: WorkerReport) -> Self {
        let mut report = Self {
            checked_at: crate::util::now_iso(),
            node,
            pi,
            python,
            worker,
            chrome,
            chromedriver,
            all_ok: false,
        };
        report.all_ok = report.required_tools().iter().all(|r| r.found && r.hint.is_none()) && report.worker.found;
        report
    }

    /// `GET /api/health` 的 `env` 摘要。
    pub fn summary(&self) -> serde_json::Value {
        json!({
            "node": self.node.version,
            "pi": self.pi.version,
            "python": self.python.version,
            "worker": self.worker.kind.map(WorkerKind::as_str),
            "chrome": self.chrome.version,
            "chromedriver": self.chromedriver.version,
        })
    }

    /// 计入 `all_ok` 的检测项。随包 sidecar（`worker.exe`）用不到本机 Python：它的缺失或版本过低不计入。
    fn required_tools(&self) -> Vec<&ToolReport> {
        let mut tools = vec![&self.node, &self.pi, &self.chrome, &self.chromedriver];
        if self.worker.kind != Some(WorkerKind::Exe) {
            tools.push(&self.python);
        }
        tools
    }

    /// 需要处理的指引（启动日志）：计入 `all_ok` 的检测项与采集 sidecar 本身。找不到的检测项一定带指引，所以空 ⇔ `all_ok`。
    pub fn hints(&self) -> Vec<&str> {
        self.required_tools()
            .into_iter()
            .filter_map(|r| r.hint.as_deref())
            .chain(self.worker.hint.as_deref())
            .collect()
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

/// 执行全部检测。`pi_package_dir` 来自设置项 `pi.package_dir`、`chromedriver_path` 来自 `chromedriver.path`（均可为空）；
/// `home` 为 `<HOME>`（ChromeDriver 的自动定位目录），`resource_dir` 为资源目录（定位采集 sidecar）。
pub fn detect(pi_package_dir: Option<&str>, chromedriver_path: Option<&str>, home: &Path, resource_dir: &Path) -> EnvReport {
    let node = detect_node();
    let pi = detect_pi(pi_package_dir);
    let python = detect_python();
    let chrome = detect_chrome();
    let chromedriver = detect_chromedriver(chromedriver_path, home, chrome.version.as_deref());
    let worker = detect_worker(resource_dir);
    EnvReport::new(node, pi, python, chrome, chromedriver, worker)
}

/// 采集 sidecar：定位规则同 [`SidecarClient::start_for`]（先随包 `worker.exe`，再 `worker.py`）。只看文件，不运行。
///
/// [`SidecarClient::start_for`]: crate::tasks::sidecar::SidecarClient::start_for
fn detect_worker(resource_dir: &Path) -> WorkerReport {
    match WorkerTarget::locate(resource_dir) {
        Some(WorkerTarget::Exe(path)) => worker_found(WorkerKind::Exe, &path),
        Some(WorkerTarget::Script(path)) => worker_found(WorkerKind::Script, &path),
        None => WorkerReport {
            found: false,
            kind: None,
            path: None,
            hint: Some(WORKER_HINT.to_owned()),
        },
    }
}

fn worker_found(kind: WorkerKind, path: &Path) -> WorkerReport {
    WorkerReport {
        found: true,
        kind: Some(kind),
        path: Some(path.display().to_string()),
        hint: None,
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

/// 只检测 Python（sidecar 相关测试定位解释器用；其余组件走 [`detect`]）。
pub fn detect_python() -> ToolReport {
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

/// ChromeDriver：定位规则同 [`driver::resolve_path`]（设置 → `<HOME>/driver` → PATH），`--version` 的大版本须与 Chrome 一致。
/// 找不到时直接用定位给出的指引作为 hint。
fn detect_chromedriver(settings_path: Option<&str>, home: &Path, chrome_version: Option<&str>) -> ToolReport {
    let chrome_major = chrome_version.and_then(parse_version_parts).map(|parts| parts.0);
    chromedriver_report(driver::resolve_path(home, settings_path).map(|(path, _)| path), driver_file_version, chrome_major)
}

/// 由定位结果与版本生成报告：找不到 → 定位给出的指引；读不到版本 → [`CHROMEDRIVER_VERSION_HINT`]；
/// 大版本与 Chrome 不一致 → 指引（仍算 found）。
fn chromedriver_report(
    path: Result<PathBuf, String>,
    version: impl FnOnce(&Path) -> Option<String>,
    chrome_major: Option<u32>,
) -> ToolReport {
    match path {
        Ok(path) => {
            let found = ToolReport {
                found: true,
                version: None,
                path: Some(path.display().to_string()),
                hint: None,
            };
            let Some(version) = version(&path) else {
                return with_hint(found, CHROMEDRIVER_VERSION_HINT.to_owned());
            };
            let report = ToolReport { version: Some(version.clone()), ..found };
            match (chrome_major, driver::major_of(&version)) {
                (Some(chrome), Some(driver_major)) if chrome != driver_major => with_hint(
                    report,
                    format!("ChromeDriver {version} 与 Chrome 大版本 {chrome} 不一致，请下载 Chrome {chrome} 对应的 Chrome for Testing ChromeDriver"),
                ),
                _ => report,
            }
        }
        Err(hint) => missing(hint),
    }
}

/// `chromedriver --version` → 版本号（`ChromeDriver 130.0.6723.70 (…) `）。
fn driver_file_version(path: &Path) -> Option<String> {
    let text = process::run_text(process::hidden(&path.display().to_string()).arg("--version"), DRIVER_VERSION_TIMEOUT)?;
    driver::parse_driver_version(&text)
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
        // ChromeDriver 以临时目录为 `<HOME>`：只可能经 PATH 命中，不读用户真实的 `<HOME>/driver`；
        // 资源目录取仓库的 resources/：开发态回退到 ../crawler/worker.py（脚本形态）
        let home = tempfile::tempdir().unwrap();
        let resources = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("resources");
        let report = detect(None, None, home.path(), &resources);
        eprintln!("{}", serde_json::to_string_pretty(&report).unwrap());
        assert!(report.node.found, "测试机需要 node");
        assert_eq!(report.summary()["chrome"], json!(report.chrome.version));
        assert_eq!(report.summary()["chromedriver"], json!(report.chromedriver.version));
        assert_eq!((report.worker.found, report.worker.kind), (true, Some(WorkerKind::Script)));
        assert_eq!(report.summary()["worker"], json!("script"));
        assert!(report.worker.path.as_deref().is_some_and(|p| p.ends_with("worker.py")), "{:?}", report.worker.path);
        assert_eq!(report.all_ok, report.hints().is_empty(), "{:?}", report.hints());
        // 没有 chromedriver（临时 HOME、PATH 上也没有）→ 未找到且指引提到 Chrome for Testing
        if !report.chromedriver.found {
            assert!(report.chromedriver.hint.as_deref().is_some_and(|h| h.contains("Chrome for Testing")), "{:?}", report.chromedriver.hint);
        }
    }

    fn tool(version: &str) -> ToolReport {
        ok(format!("{version}-test"), None)
    }

    #[test]
    fn all_ok_ignores_python_only_when_the_sidecar_is_bundled() {
        let python_missing = missing("未找到 python，请安装 Python ≥ 3.10".to_owned());
        let python_old = with_hint(tool("3.9"), "Python 版本过低，需要 ≥ 3.10".to_owned());
        let bundled = worker_found(WorkerKind::Exe, Path::new(r"C:\app\resources\crawler\worker.exe"));
        let script = worker_found(WorkerKind::Script, Path::new(r"C:\git\BossAgent\crawler\worker.py"));
        // 其余四项都正常，只有 Python 与 sidecar 不同
        let report_of = |python: ToolReport, worker: WorkerReport| EnvReport::new(tool("1"), tool("1"), python, tool("1"), tool("1"), worker);

        // 脚本形态（开发态）：Python 必须正常
        assert!(report_of(tool("3.12"), script.clone()).all_ok);
        assert!(!report_of(python_missing.clone(), script.clone()).all_ok);
        assert!(!report_of(python_old.clone(), script.clone()).all_ok);
        assert_eq!(report_of(python_missing.clone(), script.clone()).hints(), ["未找到 python，请安装 Python ≥ 3.10"]);

        // 随包：用不到本机 Python——缺失或版本过低都不计入，也不进启动日志
        assert!(report_of(tool("3.12"), bundled.clone()).all_ok);
        assert!(report_of(python_missing.clone(), bundled.clone()).all_ok);
        assert!(report_of(python_old.clone(), bundled.clone()).all_ok);
        assert!(report_of(python_missing, bundled.clone()).hints().is_empty());

        // 其余各项照常计入
        let low_node = with_hint(tool("v18"), "Node 版本过低，需要 ≥ 22.19".to_owned());
        let report = EnvReport::new(low_node, tool("1"), python_old, tool("1"), tool("1"), bundled);
        assert!(!report.all_ok);
        assert_eq!(report.hints(), ["Node 版本过低，需要 ≥ 22.19"]);

        // 采集 sidecar 本身找不到：不就绪，指引给出处理办法
        let lost = WorkerReport {
            found: false,
            kind: None,
            path: None,
            hint: Some(WORKER_HINT.to_owned()),
        };
        let report = EnvReport::new(tool("v24"), tool("1.6"), tool("3.12"), tool("130"), tool("130"), lost);
        assert!(!report.all_ok);
        assert_eq!(report.hints(), [WORKER_HINT]);
        assert_eq!(report.summary()["worker"], json!(null));
    }

    #[test]
    fn worker_report_follows_the_sidecar_lookup_order() {
        let dir = tempfile::tempdir().unwrap();
        let resources = dir.path().join("resources");
        std::fs::create_dir_all(&resources).unwrap();
        // 既没有随包 worker.exe 也没有 worker.py：未找到 + 指引，kind 为 null
        let lost = detect_worker(&resources);
        assert_eq!(serde_json::to_value(&lost).unwrap(), json!({ "found": false, "kind": null, "hint": WORKER_HINT }));

        // 开发态：<资源目录>/../crawler/worker.py
        let crawler = dir.path().join("crawler");
        std::fs::create_dir_all(&crawler).unwrap();
        std::fs::write(crawler.join("worker.py"), b"").unwrap();
        let script = detect_worker(&resources);
        assert_eq!((script.found, script.kind, script.hint), (true, Some(WorkerKind::Script), None));
        assert_eq!(script.path.as_deref().map(Path::new), Some(crawler.join("worker.py").as_path()));

        // 安装包：<资源目录>/crawler/worker.exe 优先于脚本
        std::fs::create_dir_all(resources.join("crawler")).unwrap();
        std::fs::write(resources.join("crawler").join("worker.exe"), b"").unwrap();
        let exe = detect_worker(&resources);
        assert_eq!((exe.found, exe.kind, exe.hint), (true, Some(WorkerKind::Exe), None));
        assert_eq!(exe.path.as_deref().map(Path::new), Some(resources.join("crawler").join("worker.exe").as_path()));
        assert_eq!(serde_json::to_value(WorkerKind::Exe).unwrap(), json!("exe"));
        assert_eq!(serde_json::to_value(WorkerKind::Script).unwrap(), json!("script"));
    }

    #[test]
    fn chromedriver_report_missing_unversioned_and_major_mismatch() {
        let missing = chromedriver_report(Err("未找到 chromedriver.exe：请下载…".to_owned()), |_| unreachable!("无路径不读版本"), Some(130));
        assert!(!missing.found && missing.path.is_none());
        assert_eq!(missing.hint.as_deref(), Some("未找到 chromedriver.exe：请下载…"));

        let path = Path::new(r"C:\home\driver\chromedriver.exe");
        // 找到但读不到版本：仍算 found，带指引
        let unknown = chromedriver_report(Ok(path.to_path_buf()), |_| None, Some(130));
        assert!(unknown.found && unknown.version.is_none() && unknown.path.as_deref().is_some());
        assert_eq!(unknown.hint.as_deref(), Some(CHROMEDRIVER_VERSION_HINT));

        // 大版本与 Chrome 不一致 → 指引；一致或 Chrome 版本未知 → 无指引
        let mismatch = chromedriver_report(Ok(path.to_path_buf()), |_| Some("131.0.6778.204".to_owned()), Some(130));
        assert_eq!(mismatch.version.as_deref(), Some("131.0.6778.204"));
        assert!(mismatch.hint.as_deref().is_some_and(|h| h.contains("131.0.6778.204") && h.contains("130")), "{:?}", mismatch.hint);
        let matched = chromedriver_report(Ok(path.to_path_buf()), |_| Some("130.0.6723.70".to_owned()), Some(130));
        assert!(matched.found && matched.hint.is_none());
        let no_chrome = chromedriver_report(Ok(path.to_path_buf()), |_| Some("131.0.6778.204".to_owned()), None);
        assert!(no_chrome.hint.is_none());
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
