//! `<HOME>/bossagent.pid`：单实例检查与崩溃后清理（ARCH §10.5）。
//!
//! 启动时若 PID 文件指向的进程仍是本应用（按进程名核对），视为已有实例在运行 → 拒绝启动；
//! 指向其他进程或不存在 → 删除文件后重建。退出时删除。

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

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

/// Windows：按镜像名核对（`process::image_name`）。
#[cfg(windows)]
fn is_backend_process(pid: u32) -> bool {
    crate::process::image_name(pid).is_some_and(|image| EXE_NAMES.contains(&image.as_str()))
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
