//! Pi RPC 客户端（ARCH §6.5、附录 A）。
//!
//! 一个 stdin 写任务（`mpsc<String>`）+ 一个 stdout 分帧读任务：**只按字节 LF 切分**并剥离前导 CR，
//! 不使用按 Unicode 行分隔符切分的读取器（U+2028 / U+2029 可合法出现在 JSON 字符串中）。
//! `type=="response"` 按 `id` 唤醒等待者（未知 id 忽略），其余记录作为事件广播；解析失败计入 `protocol_errors`。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

/// `get_*` 命令超时（§6.5）。
pub const TIMEOUT_GET: Duration = Duration::from_secs(10);
/// `prompt` 响应超时（事件另计）。
pub const TIMEOUT_PROMPT: Duration = Duration::from_secs(10);
/// `abort` 在 Pi 空闲后才响应。
pub const TIMEOUT_ABORT: Duration = Duration::from_secs(15);
/// 启动后首个 `get_state`（§6.9 "启动超时 20s"）。
pub const TIMEOUT_STARTUP: Duration = Duration::from_secs(20);

const EVENT_CAPACITY: usize = 2048;

#[derive(Debug, Clone, thiserror::Error)]
pub enum RpcError {
    /// Pi 返回 `success:false`。
    #[error("{message}")]
    Remote { command: String, message: String },
    #[error("等待 Pi 响应超时（{0}）")]
    Timeout(String),
    /// 进程已退出 / 管道已关闭。
    #[error("Pi 进程不可用：{0}")]
    Closed(String),
}

impl RpcError {
    pub fn command(&self) -> &str {
        match self {
            RpcError::Remote { command, .. } => command,
            RpcError::Timeout(c) => c,
            RpcError::Closed(_) => "",
        }
    }
}

type Pending = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, RpcError>>>>>;

#[derive(Clone)]
pub struct PiRpcClient {
    stdin: mpsc::Sender<String>,
    events: broadcast::Sender<Value>,
    pending: Pending,
    protocol_errors: Arc<AtomicU64>,
    ids: Arc<AtomicU64>,
    /// `Some(reason)`：读端结束（EOF / 读错误）或写端失败，此后的命令立即失败。
    closed: watch::Receiver<Option<String>>,
    /// 置 `true` 让写任务立刻关闭 stdin（Pi 以 stdin EOF 开始有序退出）。
    shutdown: watch::Sender<bool>,
}

impl PiRpcClient {
    /// 接管 Pi 的 stdout（读）与 stdin（写）；调用方应在发送首个 `prompt` 前完成订阅（本函数返回即可）。
    pub fn start<R, W>(stdout: R, stdin: W) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (stdin_tx, mut stdin_rx) = mpsc::channel::<String>(64);
        let (events_tx, _) = broadcast::channel(EVENT_CAPACITY);
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let (closed_tx, closed_rx) = watch::channel(None);
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let protocol_errors = Arc::new(AtomicU64::new(0));

        // 读端：按字节读直到 LF
        {
            let pending = pending.clone();
            let events_tx = events_tx.clone();
            let protocol_errors = protocol_errors.clone();
            let closed_tx_reader = closed_tx.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout);
                let mut buf: Vec<u8> = Vec::with_capacity(4096);
                let reason = loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf).await {
                        Ok(0) => break "Pi 已关闭 stdout（进程退出）".to_owned(),
                        Ok(_) => {}
                        Err(e) => break format!("读取 Pi stdout 失败：{e}"),
                    }
                    if buf.last() == Some(&b'\n') {
                        buf.pop();
                    }
                    if buf.last() == Some(&b'\r') {
                        buf.pop();
                    }
                    if buf.is_empty() {
                        continue;
                    }
                    let line = match std::str::from_utf8(&buf) {
                        Ok(s) => s,
                        Err(_) => {
                            protocol_errors.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                    };
                    let value: Value = match serde_json::from_str(line) {
                        Ok(v) => v,
                        Err(_) => {
                            protocol_errors.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                    };
                    if value["type"] == "response" {
                        let id = value["id"].as_str().map(str::to_owned);
                        if let Some(id) = id {
                            let waiter = pending.lock().expect("pending map poisoned").remove(&id);
                            if let Some(tx) = waiter {
                                let result = if value["success"] == false {
                                    Err(RpcError::Remote {
                                        command: value["command"].as_str().unwrap_or("").to_owned(),
                                        // Pi 的 error 可能是字符串或 {message}
                                        message: value["error"]
                                            .as_str()
                                            .or_else(|| value["error"]["message"].as_str())
                                            .unwrap_or("未知错误")
                                            .to_owned(),
                                    })
                                } else {
                                    Ok(value.get("data").cloned().unwrap_or(Value::Null))
                                };
                                let _ = tx.send(result);
                            }
                        } else {
                            tracing::warn!(record = %line, "pi response without id");
                        }
                        continue;
                    }
                    let _ = events_tx.send(value);
                };
                fail_all(&pending, &reason);
                let _ = closed_tx_reader.send(Some(reason));
            });
        }

        // 写端：每条命令一次 write + flush；shutdown 或所有 Sender 释放时关闭 stdin
        {
            let closed_tx_writer = closed_tx.clone();
            tokio::spawn(async move {
                let mut stdin = stdin;
                loop {
                    let line = tokio::select! {
                        line = stdin_rx.recv() => match line {
                            Some(l) => l,
                            None => break,
                        },
                        _ = shutdown_rx.changed() => break,
                    };
                    let mut bytes = line.into_bytes();
                    bytes.push(b'\n');
                    if stdin.write_all(&bytes).await.is_err() || stdin.flush().await.is_err() {
                        let _ = closed_tx_writer.send(Some("写入 Pi stdin 失败（进程已退出）".to_owned()));
                        return;
                    }
                }
                // 关闭并释放 stdin → Pi 收到 EOF 开始有序退出
                let _ = stdin.shutdown().await;
                drop(stdin);
            });
        }

        Self {
            stdin: stdin_tx,
            events: events_tx,
            pending,
            protocol_errors,
            ids: Arc::new(AtomicU64::new(1)),
            closed: closed_rx,
            shutdown: shutdown_tx,
        }
    }

    pub fn events(&self) -> broadcast::Receiver<Value> {
        self.events.subscribe()
    }

    pub fn protocol_errors(&self) -> u64 {
        self.protocol_errors.load(Ordering::Relaxed)
    }

    pub fn is_closed(&self) -> bool {
        self.closed.borrow().is_some()
    }

    /// 关闭 stdin（Pi 以 EOF 开始有序退出）；读端继续到 EOF 以便回收事件。
    pub fn close(&self) {
        let _ = self.shutdown.send(true);
    }

    /// 发送命令并等待同 `id` 的响应，返回 `data`。
    pub async fn request(&self, command: &str, params: Value, timeout: Duration) -> Result<Value, RpcError> {
        if let Some(reason) = self.closed.borrow().clone() {
            return Err(RpcError::Closed(reason));
        }
        let id = self.ids.fetch_add(1, Ordering::SeqCst).to_string();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().expect("pending map poisoned").insert(id.clone(), tx);

        let mut record = Map::new();
        record.insert("id".into(), json!(id));
        record.insert("type".into(), json!(command));
        if let Some(obj) = params.as_object() {
            for (k, v) in obj {
                record.insert(k.clone(), v.clone());
            }
        }
        if self.stdin.send(Value::Object(record).to_string()).await.is_err() {
            self.pending.lock().expect("pending map poisoned").remove(&id);
            return Err(RpcError::Closed("Pi 已关闭".to_owned()));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(RpcError::Closed("Pi 已关闭".to_owned())),
            Err(_) => {
                self.pending.lock().expect("pending map poisoned").remove(&id);
                Err(RpcError::Timeout(command.to_owned()))
            }
        }
    }

    pub async fn get_state(&self) -> Result<Value, RpcError> {
        self.request("get_state", json!({}), TIMEOUT_GET).await
    }

    pub async fn get_available_models(&self) -> Result<Vec<Value>, RpcError> {
        let data = self.request("get_available_models", json!({}), TIMEOUT_GET).await?;
        Ok(data["models"].as_array().cloned().unwrap_or_default())
    }

    /// 成功时返回完整 Model 对象。
    pub async fn set_model(&self, provider: &str, model_id: &str) -> Result<Value, RpcError> {
        self.request("set_model", json!({ "provider": provider, "modelId": model_id }), TIMEOUT_GET).await
    }

    /// 返回 `disposition`：`started` / `queued` / `handled`（`handled` 不产生 run，不等待 `agent_settled`）。
    pub async fn prompt(&self, message: &str) -> Result<String, RpcError> {
        let data = self.request("prompt", json!({ "message": message }), TIMEOUT_PROMPT).await?;
        Ok(data["disposition"].as_str().unwrap_or("started").to_owned())
    }

    pub async fn abort(&self) -> Result<(), RpcError> {
        self.request("abort", json!({}), TIMEOUT_ABORT).await.map(|_| ())
    }

    /// 返回 `cancelled`（扩展可取消切换）。
    pub async fn new_session(&self) -> Result<bool, RpcError> {
        let data = self.request("new_session", json!({}), TIMEOUT_GET).await?;
        Ok(data["cancelled"] == true)
    }

    pub async fn switch_session(&self, session_path: &str) -> Result<bool, RpcError> {
        let data = self.request("switch_session", json!({ "sessionPath": session_path }), TIMEOUT_GET).await?;
        Ok(data["cancelled"] == true)
    }

    pub async fn set_session_name(&self, name: &str) -> Result<(), RpcError> {
        self.request("set_session_name", json!({ "name": name }), TIMEOUT_GET).await.map(|_| ())
    }

    pub async fn get_messages(&self) -> Result<Vec<Value>, RpcError> {
        let data = self.request("get_messages", json!({}), TIMEOUT_GET).await?;
        Ok(data["messages"].as_array().cloned().unwrap_or_default())
    }

    pub async fn get_commands(&self) -> Result<Vec<Value>, RpcError> {
        let data = self.request("get_commands", json!({}), TIMEOUT_GET).await?;
        Ok(data["commands"].as_array().cloned().unwrap_or_default())
    }
}

fn fail_all(pending: &Pending, reason: &str) {
    let waiters: Vec<_> = pending.lock().expect("pending map poisoned").drain().collect();
    for (_, tx) in waiters {
        let _ = tx.send(Err(RpcError::Closed(reason.to_owned())));
    }
}
