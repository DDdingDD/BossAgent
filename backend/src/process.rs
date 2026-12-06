//! Windows 子进程小工具：无窗口启动、带超时的同步执行、按 pid 查镜像名、`taskkill`（ARCH §4.4、§12.5）。
//!
//! 这些函数都是阻塞的，异步代码须经 `spawn_blocking` 调用。只用于本机工具进程（netstat · PowerShell · tasklist ·
//! taskkill），不传 `BOSSAGENT_RUNTIME_TOKEN` 等任何环境变量白名单之外的内容。

use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// 子进程超时：已 kill 并等待退出。
#[derive(Debug)]
pub struct TimedOut;

/// 无控制台窗口的 `Command`（非 Windows 原样返回）。
pub fn hidden(program: &str) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000 /* CREATE_NO_WINDOW */);
    cmd
}

/// 同步运行到退出（stdout 捕获、stderr / stdin 丢弃）；超过 `timeout` 则 kill 并返回 [`TimedOut`]。
/// stdout 在子进程运行期间持续读取，输出超过管道缓冲也不会死锁。
pub fn run_timeout(cmd: &mut Command, timeout: Duration) -> Result<Output, TimedOut> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|_| TimedOut)?;
    let mut stdout = child.stdout.take().ok_or(TimedOut)?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(40)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(TimedOut);
            }
            Err(_) => return Err(TimedOut),
        }
    }
    let status = child.wait().map_err(|_| TimedOut)?;
    let out = reader.join().unwrap_or_default();
    Ok(Output { status, stdout: out, stderr: Vec::new() })
}

/// 运行到退出并返回去 BOM / 去空白的 stdout 文本；启动失败、超时或无输出均为 `None`。
pub fn run_text(cmd: &mut Command, timeout: Duration) -> Option<String> {
    let out = run_timeout(cmd, timeout).ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.trim_start_matches('\u{feff}').trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// 查询进程镜像名（小写、含扩展名，如 `chrome.exe`）：进程不存在为 `Ok(None)`，查询失败为 `Err`。
/// Windows：`tasklist /FI "PID eq <pid>" /FO CSV /NH` 输出首列。
pub fn query_image_name(pid: u32) -> Result<Option<String>, String> {
    if pid == 0 {
        return Ok(None);
    }
    #[cfg(windows)]
    {
        let out = run_timeout(hidden("tasklist").args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"]), Duration::from_secs(5))
            .map_err(|_| "tasklist 查询失败或超时".to_owned())?;
        if !out.status.success() {
            return Err(format!("tasklist 退出码：{}", out.status));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        Ok(text.lines().find(|l| l.starts_with('"')).and_then(|l| l.split('"').nth(1)).map(str::to_ascii_lowercase))
    }
    #[cfg(not(windows))]
    {
        Ok(None)
    }
}

/// 进程镜像名；不要求区分进程不存在与查询失败的调用方使用这个兼容入口。
pub fn image_name(pid: u32) -> Option<String> {
    query_image_name(pid).ok().flatten()
}

/// `taskkill /pid <pid>[/t /f]`；只有返回码为 0 才算已发出。
pub fn taskkill(pid: u32, tree: bool, force: bool) -> bool {
    #[cfg(windows)]
    {
        let mut cmd = hidden("taskkill");
        cmd.arg("/pid").arg(pid.to_string());
        if tree {
            cmd.arg("/t");
        }
        if force {
            cmd.arg("/f");
        }
        run_timeout(&mut cmd, Duration::from_secs(10)).is_ok_and(|o| o.status.success())
    }
    #[cfg(not(windows))]
    {
        let _ = (pid, tree, force);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn run_timeout_captures_output_and_times_out() {
        // cmd 自身输出量超过管道缓冲（> 64 KB）也要完整读回
        let mut big = hidden("cmd");
        big.args(["/C", "for /L %i in (1,1,3000) do @echo 0123456789012345678901234567890123456789012345678901234567890123456789"]);
        let out = run_timeout(&mut big, Duration::from_secs(20)).unwrap();
        assert!(out.stdout.len() > 200_000, "{}", out.stdout.len());

        let mut slow = hidden("cmd");
        slow.args(["/C", "ping -n 6 127.0.0.1 > NUL"]);
        assert!(run_timeout(&mut slow, Duration::from_millis(300)).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn image_name_of_current_process_and_dead_pid() {
        let mine = image_name(std::process::id()).unwrap();
        assert!(mine.ends_with(".exe"), "{mine}");
        assert!(image_name(0).is_none());
        assert!(image_name(4_000_000).is_none());
        assert!(!taskkill(4_000_000, false, false));
    }
}
