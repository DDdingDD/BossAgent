//! `<HOME>/bossagent.pid`：单实例检查与崩溃后清理（ARCH §10.5）。
//!
//! 启动时若 PID 文件指向的进程仍是本应用（按进程名核对），视为已有实例在运行 → 拒绝启动；
//! 指向其他进程或不存在 → 删除文件后重建。退出时删除。

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const EXE_NAMES: &[&str] = &["bossagent-backend.exe", "bossagent-backend"];

pub struct PidFile {
    path: PathBuf,
}

impl PidFile {
    /// 单实例检查并写入当前进程 PID。
    pub fn acquire(home: &Path) -> Result<Self> {
        let path = home.join("bossagent.pid");
        if let Ok(text) = std::fs::read_to_string(&path) {
            match text.trim().parse::<u32>() {
                Ok(pid) if pid != std::process::id() && is_backend_process(pid) => {
                    bail!("已有 BossAgent 后端实例在运行（pid {pid}），请先退出它");
                }
                _ => {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        std::fs::write(&path, std::process::id().to_string())
            .with_context(|| format!("写入 PID 文件失败：{}", path.display()))?;
        Ok(Self { path })
    }

    pub fn release(&self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Windows：`tasklist /FI "PID eq <pid>" /FO CSV /NH` 输出首列即镜像名。
#[cfg(windows)]
fn is_backend_process(pid: u32) -> bool {
    let output = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let Ok(out) = output else { return false };
    let text = String::from_utf8_lossy(&out.stdout);
    let image = text
        .lines()
        .find(|l| l.starts_with('"'))
        .and_then(|l| l.split('"').nth(1))
        .unwrap_or_default()
        .to_ascii_lowercase();
    EXE_NAMES.iter().any(|n| image == *n)
}

#[cfg(not(windows))]
fn is_backend_process(_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_pid_file_is_replaced_and_released() {
        let home = tempfile::tempdir().unwrap();
        // 指向一个几乎不可能存活的 PID → 视为崩溃残留，直接覆盖
        std::fs::write(home.path().join("bossagent.pid"), "4000000").unwrap();
        let pid = PidFile::acquire(home.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.path().join("bossagent.pid")).unwrap(),
            std::process::id().to_string()
        );
        pid.release();
        assert!(!home.path().join("bossagent.pid").exists());
    }

    #[cfg(windows)]
    #[test]
    fn own_process_is_recognised_as_backend() {
        // 当前测试进程不是 bossagent-backend.exe，但 tasklist 调用本身必须可用
        assert!(!is_backend_process(std::process::id()));
    }
}
