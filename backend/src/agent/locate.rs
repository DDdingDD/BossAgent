//! 定位全局安装的 Pi 包（ADR-003、ARCH §12.3）。
//!
//! 顺序：设置项 `pi.package_dir`（用户覆盖）→ `%APPDATA%\npm\node_modules\@earendil-works\pi-coding-agent`
//! → 兜底 `cmd /c npm root -g`（Windows 下 `npm` 是 `.cmd` 垫片，不能直接 `Command::new("npm")`）。

use std::path::{Path, PathBuf};

use serde::Serialize;

pub const PI_PACKAGE: &str = "@earendil-works/pi-coding-agent";
/// 支持的 Pi 版本范围 `1.6.x`（与根 `package.json` 的 `bossagent.pi.versionRange` 一致）。
pub const SUPPORTED_VERSION_PREFIX: &str = "1.6.";

#[derive(Debug, Clone, Serialize)]
pub struct PiPackage {
    pub dir: PathBuf,
    pub version: String,
    /// `bin.pi` 解析后的绝对路径（通常 `dist/bundle/cli.js`）。
    pub cli: PathBuf,
    pub node_min: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum LocateError {
    #[error("未找到 Pi 包 {0}（已查找：{1}）")]
    NotFound(String, String),
    #[error("Pi 包目录无效：{0}")]
    Invalid(String),
}

pub fn version_supported(version: &str) -> bool {
    version.trim_start_matches('v').starts_with(SUPPORTED_VERSION_PREFIX)
}

pub fn locate(override_dir: Option<&str>) -> Result<PiPackage, LocateError> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = override_dir.filter(|d| !d.trim().is_empty()) {
        candidates.push(PathBuf::from(dir.trim()));
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        candidates.push(
            PathBuf::from(appdata)
                .join("npm")
                .join("node_modules")
                .join(PI_PACKAGE),
        );
    }
    let mut searched: Vec<String> = candidates.iter().map(|p| p.display().to_string()).collect();
    if let Some(root) = npm_root_global() {
        searched.push(root.display().to_string());
        candidates.push(root.join(PI_PACKAGE));
    }
    for dir in candidates {
        if dir.join("package.json").is_file() {
            return read_package(&dir);
        }
    }
    Err(LocateError::NotFound(
        PI_PACKAGE.to_owned(),
        searched.join("；"),
    ))
}

fn read_package(dir: &Path) -> Result<PiPackage, LocateError> {
    let raw = std::fs::read_to_string(dir.join("package.json"))
        .map_err(|e| LocateError::Invalid(format!("读取 package.json 失败：{e}")))?;
    let pkg: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| LocateError::Invalid(format!("package.json 不是合法 JSON：{e}")))?;
    let version = pkg["version"]
        .as_str()
        .ok_or_else(|| LocateError::Invalid("缺少 version".into()))?
        .to_owned();
    let cli_rel = pkg["bin"]["pi"]
        .as_str()
        .ok_or_else(|| LocateError::Invalid("缺少 bin.pi".into()))?;
    Ok(PiPackage {
        dir: dir.to_owned(),
        version,
        cli: dir.join(cli_rel),
        node_min: pkg["engines"]["node"].as_str().map(str::to_owned),
    })
}

/// `npm root -g` 的输出；失败返回 `None`。
pub fn npm_root_global() -> Option<PathBuf> {
    #[cfg(windows)]
    let output = std::process::Command::new("cmd").args(["/c", "npm", "root", "-g"]).output();
    #[cfg(not(windows))]
    let output = std::process::Command::new("npm").args(["root", "-g"]).output();
    output
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
}

/// `node --version` → `24.12.0`（去掉前导 `v`）。
pub fn node_version() -> Option<String> {
    let output = std::process::Command::new("node").arg("--version").output().ok()?;
    output.status.success().then(|| {
        String::from_utf8_lossy(&output.stdout).trim().trim_start_matches('v').to_owned()
    })
}

/// `node -p process.execPath` → node 可执行文件路径。
pub fn node_exec_path() -> Option<PathBuf> {
    let output = std::process::Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_range_check() {
        assert!(version_supported("1.6.0"));
        assert!(!version_supported("1.5.2"));
        assert!(!version_supported("1.7.0"));
    }

    #[test]
    fn locate_default_installation() {
        // 本机已安装 Pi 1.6.x 时才成立；CI 无 Pi 时跳过。
        if std::env::var_os("APPDATA").is_none() {
            return;
        }
        let pkg = match locate(None) {
            Ok(p) => p,
            Err(_) => return,
        };
        assert!(pkg.cli.is_file(), "cli.js 不存在：{}", pkg.cli.display());
        assert!(version_supported(&pkg.version), "版本 {} 不在 1.6.x", pkg.version);
    }
}
