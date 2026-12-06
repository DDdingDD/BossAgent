//! 回环 CDP mock：假扮 Chrome 的 DevTools 端点（`GET /json/version` + 浏览器级 WebSocket `/devtools/browser/{id}`），
//! 供只发浏览器级 CDP 命令的路径（「在浏览器中查看」）做集成测试。真实监听回环随机端口（端口被占，CDP 预检判「有监听」），
//! 按剧本回答 `Target.getTargets` / `Target.createTarget` / `Target.activateTarget`，并记录连接、调用与参数供断言；
//! 可注入 CDP 错误、永不应答、指向别处的 `webSocketDebuggerUrl`。绝不连接用户真实的 Chrome，也不碰固定的 CDP 端口（9515 / 9333）。
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// 一个页面标签（`Target.getTargets` 的 `targetInfos` 条目）。标题故意写成一句醒目的话：它不得出现在任何返回值里。
pub fn page_target(id: &str, url: &str) -> Value {
    json!({ "targetId": id, "type": "page", "title": "页面标题不应外传", "url": url, "attached": false })
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Records {
    /// 建立的 WebSocket 连接数（每次「在浏览器中查看」一条）。
    pub connections: usize,
    /// 按到达顺序的方法名。
    pub calls: Vec<String>,
    /// `Target.createTarget` 请求里要打开的 URL。
    pub created: Vec<String>,
    /// `Target.activateTarget` 的 `targetId`。
    pub activated: Vec<String>,
}

#[derive(Default)]
struct Shared {
    port: u16,
    records: Mutex<Records>,
    targets: Mutex<Vec<Value>>,
    /// 设定后，下一次 `Target.activateTarget` 回这个 CDP 错误（一次性）。
    fail_activate: Mutex<Option<String>>,
    /// 设定后，该方法永不应答（客户端单步超时）。
    hang: Mutex<Option<String>>,
    /// `/json/version` 的 `webSocketDebuggerUrl` 覆盖（缺省指向本 mock）。
    ws_url: Mutex<Option<String>>,
    /// 设定后，每条连接建立时先推一条没有 `id` 的 CDP 事件（客户端必须跳过）。
    event_on_connect: Mutex<bool>,
}

/// 运行中的 mock。
pub struct CdpMock {
    port: u16,
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl CdpMock {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind cdp mock");
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::new(Shared { port, ..Default::default() });
        let app = Router::new()
            .route("/json/version", axum::routing::get(version))
            .route("/devtools/browser/{id}", axum::routing::get(devtools))
            .with_state(shared.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { port, shared, task }
    }

    /// 本 mock 的回环端口（登记为「已登录 Chrome 实例」的 CDP 端口）。
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 设定 `Target.getTargets` 返回的标签列表（缺省为空 → 调用方新开聊天页）。
    pub fn set_targets(&self, targets: Vec<Value>) {
        *self.shared.targets.lock().unwrap() = targets;
    }

    /// 让下一次 `Target.activateTarget` 回 CDP 错误（一次性）。
    pub fn fail_next_activate(&self, message: &str) {
        *self.shared.fail_activate.lock().unwrap() = Some(message.to_owned());
    }

    /// 让某个方法永不应答。
    pub fn hang(&self, method: &str) {
        *self.shared.hang.lock().unwrap() = Some(method.to_owned());
    }

    /// 让 `/json/version` 把调试端点报成别的地址。
    pub fn set_ws_url(&self, url: &str) {
        *self.shared.ws_url.lock().unwrap() = Some(url.to_owned());
    }

    /// 每条连接建立时先推一条 CDP 事件。
    pub fn event_on_connect(&self) {
        *self.shared.event_on_connect.lock().unwrap() = true;
    }

    pub fn records(&self) -> Records {
        self.shared.records.lock().unwrap().clone()
    }
}

impl Drop for CdpMock {
    /// 结束 mock：服务任务被 abort → 监听套接字关闭 → 端口释放。
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn version(State(shared): State<Arc<Shared>>) -> Json<Value> {
    let ws_url =
        shared.ws_url.lock().unwrap().clone().unwrap_or_else(|| format!("ws://127.0.0.1:{}/devtools/browser/mock-1", shared.port));
    Json(json!({ "Browser": "Chrome/158.0.8127.88", "Protocol-Version": "1.3", "webSocketDebuggerUrl": ws_url }))
}

async fn devtools(ws: WebSocketUpgrade, State(shared): State<Arc<Shared>>) -> axum::response::Response {
    ws.on_upgrade(move |socket| serve(socket, shared))
}

/// 浏览器级 CDP 连接：一问一答，`{"id", "result"}` 或 `{"id", "error"}`。
async fn serve(mut socket: WebSocket, shared: Arc<Shared>) {
    shared.records.lock().unwrap().connections += 1;
    if *shared.event_on_connect.lock().unwrap() {
        let event = json!({ "method": "Target.targetCreated", "params": { "targetInfo": page_target("event", "https://www.zhipin.com/") } });
        if socket.send(Message::Text(event.to_string().into())).await.is_err() {
            return;
        }
    }
    while let Some(Ok(Message::Text(text))) = socket.recv().await {
        let Ok(call) = serde_json::from_str::<Value>(text.as_str()) else { continue };
        let (Some(id), Some(method)) = (call["id"].as_u64(), call["method"].as_str().map(str::to_owned)) else { continue };
        shared.records.lock().unwrap().calls.push(method.clone());
        // 注入的「永不应答」：只记录，不回复
        if shared.hang.lock().unwrap().as_deref() == Some(method.as_str()) {
            continue;
        }
        let reply = match method.as_str() {
            "Target.getTargets" => json!({ "id": id, "result": { "targetInfos": *shared.targets.lock().unwrap() } }),
            "Target.createTarget" => {
                shared.records.lock().unwrap().created.push(call["params"]["url"].as_str().unwrap_or_default().to_owned());
                json!({ "id": id, "result": { "targetId": "created-1" } })
            }
            "Target.activateTarget" => {
                shared.records.lock().unwrap().activated.push(call["params"]["targetId"].as_str().unwrap_or_default().to_owned());
                match shared.fail_activate.lock().unwrap().take() {
                    Some(message) => json!({ "id": id, "error": { "code": -32000, "message": message } }),
                    None => json!({ "id": id, "result": {} }),
                }
            }
            other => json!({ "id": id, "error": { "code": -32601, "message": format!("mock 不认识 {other}") } }),
        };
        if socket.send(Message::Text(reply.to_string().into())).await.is_err() {
            break;
        }
    }
}
