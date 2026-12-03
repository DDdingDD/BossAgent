//! 假 sidecar：没有真实进程，用两条 `tokio::io::simplex` 接上 [`SidecarClient::start`]，按脚本回放 `login` 命令的事件。
//!
//! - `ping` → `done{pong}`；`login` → 另起任务跑脚本（seq 跨任务单调递增）；
//! - `stop{id}` → 立即回 `done{id, stopped:true}`；`stop{}` → 置停止标志，脚本在下一个可中断点回 `done{login-id, stopped:true}`
//!   （`ignore_stop` 时无视，用于 `STOP_TIMEOUT` 路径）；
//! - [`Step::Exit`] → 关闭 stdout（等价于 sidecar 进程退出）。
//!
//! Chrome pid 固定 [`FAKE_PID`]：永不是真实进程，Rust 不会对它调用 close。收到的命令记录在 [`Fake::commands`]。
#![allow(dead_code)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, SimplexStream, WriteHalf};
use tokio::sync::watch;

use bossagent_backend::tasks::sidecar::{ExportedCookie, LoginState, RunningInfo, SidecarClient, SidecarErrorCode};
use bossagent_backend::util::now_iso;

/// 假 sidecar 报告的 Chrome pid（测试断言用；永不是真实进程）。
pub const FAKE_PID: u32 = 4242;

/// 登录成功剧本里导出的 cookie 值（断言「值不进日志 / 审计」时搜索这些字符串）。
pub const SECRET_WT2: &str = "SECRET-WT2-VALUE";
pub const SECRET_STOKEN: &str = "SECRET-STOKEN-VALUE";
pub const SECRET_BST: &str = "SECRET-BST-VALUE";

#[derive(Debug, Clone)]
pub enum Step {
    Log(&'static str),
    LoginState(LoginState, Option<u32>, Option<&'static str>),
    Cookies(Vec<ExportedCookie>),
    Done(Value),
    Error(SidecarErrorCode, &'static str),
    /// 可被 `stop` 打断的等待。
    Sleep(Duration),
    /// 关闭 stdout（模拟 sidecar 进程退出）。
    Exit,
}

pub struct Fake {
    pub client: SidecarClient,
    /// 收到的命令（JSON），按序。
    pub commands: Arc<Mutex<Vec<Value>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Fake {
    /// 是否收到过 `type == want` 的命令。
    pub fn received(&self, want: &str) -> bool {
        self.commands.lock().unwrap().iter().any(|c| c["type"] == json!(want))
    }

    /// 收到的 `login` 命令（至多一条）。
    pub fn login_command(&self) -> Option<Value> {
        self.commands.lock().unwrap().iter().find(|c| c["type"] == "login").cloned()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        // 测试结束后不再需要脚本任务
        self.handle.abort();
    }
}

type Write = Arc<tokio::sync::Mutex<WriteHalf<SimplexStream>>>;

/// 按剧本起一个假 sidecar（`stop` 可打断脚本）。
pub fn spawn(steps: Vec<Step>) -> Fake {
    spawn_with(steps, false)
}

/// 同 [`spawn`]，`ignore_stop = true` 时对 `stop{}` 置之不理（`STOP_TIMEOUT` 路径）。
pub fn spawn_with(steps: Vec<Step>, ignore_stop: bool) -> Fake {
    let (client_read, sidecar_write) = tokio::io::simplex(64 * 1024);
    let (sidecar_read, client_write) = tokio::io::simplex(64 * 1024);
    let client = SidecarClient::start(client_read, client_write, Some(RunningInfo { pid: Some(FAKE_PID), started_at: now_iso() }));
    let commands = Arc::new(Mutex::new(Vec::new()));
    let handle = tokio::spawn(serve(sidecar_read, sidecar_write, steps, ignore_stop, commands.clone()));
    Fake { client, commands, handle }
}

/// 构造一条导出 cookie。
pub fn cookie(name: &str, value: &str, expires_at: Option<&'static str>) -> ExportedCookie {
    ExportedCookie { name: name.to_owned(), value: value.to_owned(), domain: ".zhipin.com".to_owned(), expires_at: expires_at.map(str::to_owned) }
}

/// 登录成功剧本：Chrome 就绪（带 pid）→ 日志 → `login_state{ok}` → `cookies` → `done`。
pub fn login_ok_steps(expires_at: Option<&'static str>) -> Vec<Step> {
    vec![
        Step::Log("chrome attached"),
        Step::LoginState(LoginState::Pending, Some(FAKE_PID), None),
        Step::LoginState(LoginState::Ok, None, expires_at),
        Step::Cookies(vec![
            cookie("wt2", SECRET_WT2, expires_at),
            cookie("__zp_stoken__", SECRET_STOKEN, None),
            cookie("bst", SECRET_BST, None),
            cookie("__guid", "STAT-VALUE", None),
        ]),
        Step::Done(json!({})),
    ]
}

async fn emit(write: &Write, seq: &AtomicU64, mut event: Value) -> bool {
    event["seq"] = json!(seq.fetch_add(1, Ordering::SeqCst) + 1);
    let mut w = write.lock().await;
    w.write_all(format!("{event}\n").as_bytes()).await.is_ok() && w.flush().await.is_ok()
}

async fn serve(read: ReadHalf<SimplexStream>, write: WriteHalf<SimplexStream>, steps: Vec<Step>, ignore_stop: bool, commands: Arc<Mutex<Vec<Value>>>) {
    let write: Write = Arc::new(tokio::sync::Mutex::new(write));
    let seq = Arc::new(AtomicU64::new(0));
    let (stop_tx, stop_rx) = watch::channel(false);
    let mut read = BufReader::new(read);
    let mut line = String::new();
    loop {
        line.clear();
        match read.read_line(&mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Ok(cmd) = serde_json::from_str::<Value>(line.trim()) else { continue };
        commands.lock().unwrap().push(cmd.clone());
        let id = cmd["id"].as_str().map(str::to_owned);
        match cmd["type"].as_str().unwrap_or_default() {
            "ping" => {
                emit(&write, &seq, json!({ "type": "done", "id": id, "data": { "pong": true, "python": "fake", "worker": "fake" } })).await;
            }
            "login" => {
                let Some(id) = id else { continue };
                tokio::spawn(script(write.clone(), seq.clone(), id, steps.clone(), stop_rx.clone(), ignore_stop));
            }
            "stop" => match id {
                Some(id) => {
                    emit(&write, &seq, json!({ "type": "done", "id": id, "data": { "stopped": true } })).await;
                }
                None => {
                    stop_tx.send_replace(true);
                }
            },
            _ => {}
        }
    }
    let _ = write.lock().await.shutdown().await;
}

async fn script(write: Write, seq: Arc<AtomicU64>, id: String, steps: Vec<Step>, mut stop_rx: watch::Receiver<bool>, ignore_stop: bool) {
    let stopped = |rx: &watch::Receiver<bool>| !ignore_stop && *rx.borrow();
    let mut terminal = false;
    for step in steps {
        if stopped(&stop_rx) {
            break;
        }
        match step {
            Step::Sleep(d) => {
                // 可被 stop 打断；ignore_stop 时无视停止，直到睡满（STOP_TIMEOUT 路径）
                if ignore_stop {
                    tokio::time::sleep(d).await;
                } else {
                    tokio::select! {
                        _ = tokio::time::sleep(d) => {}
                        _ = stop_rx.changed() => {}
                    }
                }
            }
            Step::Log(message) => {
                emit(&write, &seq, json!({ "type": "log", "level": "info", "message": message, "keyword": null, "city": null })).await;
            }
            Step::LoginState(state, pid, expires) => {
                emit(&write, &seq, json!({ "type": "login_state", "state": state, "pid": pid, "cookie_expires_at": expires })).await;
            }
            Step::Cookies(items) => {
                emit(&write, &seq, json!({ "type": "cookies", "items": items })).await;
            }
            Step::Done(data) => {
                emit(&write, &seq, done_event(&id, &data)).await;
                terminal = true;
                break;
            }
            Step::Error(code, message) => {
                emit(&write, &seq, json!({ "type": "error", "id": id, "code": code, "message": message, "detail": {} })).await;
                terminal = true;
                break;
            }
            Step::Exit => {
                let _ = write.lock().await.shutdown().await;
                return;
            }
        }
    }
    if !terminal {
        let data = if stopped(&stop_rx) { json!({ "stopped": true }) } else { json!({}) };
        emit(&write, &seq, done_event(&id, &data)).await;
    }
}

fn done_event(id: &str, data: &Value) -> Value {
    json!({ "type": "done", "id": id, "stats": { "collected": 0, "added": 0, "detail_fetched": 0, "stopped": data["stopped"] == json!(true) }, "data": data })
}

/// 剧本里出现过的全部 cookie 值（断言「值不进日志 / 审计」时搜索）。
pub const SECRETS: [&str; 4] = [SECRET_WT2, SECRET_STOKEN, SECRET_BST, "STAT-VALUE"];

/// 审计 JSONL 文件 + 全部任务日志文件的文本合集（断言「cookie 值不落盘」用）。
pub fn persisted_texts(state: &bossagent_backend::state::AppState) -> String {
    let mut all = std::fs::read_to_string(state.paths.home.join("logs").join("agent-audit.log")).unwrap_or_default();
    let projects = state.paths.home.join("projects");
    if let Ok(entries) = std::fs::read_dir(&projects) {
        for entry in entries.flatten() {
            let logs = entry.path().join("logs").join("tasks");
            if let Ok(files) = std::fs::read_dir(&logs) {
                for file in files.flatten() {
                    all.push_str(&std::fs::read_to_string(file.path()).unwrap_or_default());
                }
            }
        }
    }
    all
}

/// 审计 JSONL 文件 + 全部任务日志文件都不含剧本 cookie 值（DB 只存到期时间与账号，桶本身驻内存）。
pub fn assert_no_secrets_everywhere(state: &bossagent_backend::state::AppState) {
    let text = persisted_texts(state);
    for secret in SECRETS {
        assert!(!text.contains(secret), "cookie 值 {secret} 泄漏到审计 / 任务日志文件");
    }
}
