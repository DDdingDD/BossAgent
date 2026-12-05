//! WebSocket 事件流（ARCH §9.3、ADR-009、ADR-019）：`GET /ws/agent` 方向 Agent 事件；`GET /ws/tasks` 全局任务事件。
//!
//! 升级请求与 REST 同样经运行时令牌层（Electron `webRequest` 注入 `X-BossAgent-Token`）。连接建立先发一帧
//! 快照（`/ws/agent` 为 `pi.state`，`/ws/tasks` 为 `task.snapshot{current, latest_seq, login_state}`），信封 `seq`
//! = 最新全局 seq；之后逐条转发总线信封；客户端记录 `seq` 作为补偿起点。订阅方落后触发 `Lagged` → 再发一帧
//! 带 `lagged` / `hint=resync` 的快照，由客户端走 `GET /api/agent/state?since=` / `GET /api/tasks/events?since=`
//! 补偿（§9.3），不假装事件完整。

use std::future::Future;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Query, State};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::api::rest::query_project_id;
use crate::bus::{Envelope, KIND_PI_STATE};
use crate::state::AppState;
use crate::tasks::events::{TaskEnvelope, KIND_TASK_SNAPSHOT};
use crate::tasks::login::{self, LoginStateView};
use crate::tasks::service::{self, TaskView};
use crate::util::now_iso;

/// `?project_id=` 绑定方向：只投递该方向的事件（无方向的全局事件照常投递）；缺省不过滤。
/// 作为提取器放在 `WebSocketUpgrade` 之前，使非法值 400 / 方向不存在 404 先于升级判定返回。
pub struct WsProject(pub Option<i64>);

impl FromRequestParts<AppState> for WsProject {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let Query(q) = Query::<Value>::from_request_parts(parts, state).await.map_err(IntoResponse::into_response)?;
        let project_id = query_project_id(&q).map_err(IntoResponse::into_response)?;
        // 方向必须存在：避免以错误的 project_id 绑定后收不到任何事件
        if let Some(id) = project_id {
            state.require_project(id).await.map_err(IntoResponse::into_response)?;
        }
        Ok(Self(project_id))
    }
}

pub async fn agent_ws(State(state): State<AppState>, WsProject(project_id): WsProject, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| agent_stream(socket, state, project_id))
}

/// 全局任务事件流：不绑方向，不随方向切换关闭（AC-02-10）。
pub async fn tasks_ws(State(state): State<AppState>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| tasks_stream(socket, state))
}

fn snapshot_envelope(state: &AppState, extra: Option<(u64, &'static str)>) -> Envelope {
    let snap = state.pi.snapshot();
    let mut payload = snap.payload();
    if let Some((lagged, hint)) = extra {
        payload["lagged"] = json!(lagged);
        payload["hint"] = json!(hint);
    }
    Envelope { seq: state.bus.latest_seq(), project_id: snap.project_id, kind: KIND_PI_STATE.to_owned(), ts: now_iso(), payload }
}

/// `/ws/tasks` 快照帧：`payload = {current, latest_seq, login_state, breaker, active_attempt[, lagged, hint]}`。
/// `login_state` 为当前方向的登录状态视图（未选择方向 / 读取失败 → `null`）；`breaker` 为两个 scope 的熔断快照（重启不自动解除，
/// 新连接必须能看到）；`active_attempt` 为在途平台写（没有为 `null`）。
fn task_snapshot(state: &AppState, current: Option<TaskView>, login_state: Option<LoginStateView>, extra: Option<(u64, &'static str)>) -> TaskEnvelope {
    let seq = state.task_events.latest_seq();
    let mut payload = json!({
        "current": current,
        "latest_seq": seq,
        "login_state": login_state,
        "breaker": state.breaker.snapshot(),
        "active_attempt": state.executor.active(),
    });
    if let Some((lagged, hint)) = extra {
        payload["lagged"] = json!(lagged);
        payload["hint"] = json!(hint);
    }
    TaskEnvelope { seq, task_id: None, project_id: None, kind: KIND_TASK_SNAPSHOT.to_owned(), status: None, ts: now_iso(), payload }
}

/// 当前任务视图；读取失败按「无任务」处理并记日志（快照不应因 DB 瞬时错误断流）。
async fn current_or_none(state: &AppState) -> Option<TaskView> {
    match service::current_view(state).await {
        Ok(current) => current,
        Err(e) => {
            tracing::warn!(error = %e, "task snapshot: current task unavailable");
            None
        }
    }
}

/// 当前方向登录状态；读取失败按 `None` 处理并记日志（同上）。
async fn login_state_or_none(state: &AppState) -> Option<LoginStateView> {
    match login::current_login_state(state).await {
        Ok(login_state) => login_state,
        Err(e) => {
            tracing::warn!(error = %e, "task snapshot: login state unavailable");
            None
        }
    }
}

/// 连接生命周期：先发首帧，然后双向转发直到任一方关闭。`keep` 为 false 的事件丢弃（方向过滤）；
/// 订阅方落后（`Lagged`）时发一帧 `on_lagged(丢弃数)` 生成的重同步快照。
async fn relay<E, F, Fut, K>(socket: WebSocket, rx: &mut broadcast::Receiver<E>, first: E, on_lagged: F, keep: K)
where
    E: Clone + Serialize,
    F: Fn(u64) -> Fut,
    Fut: Future<Output = E>,
    K: Fn(&E) -> bool,
{
    let (mut sender, mut receiver) = socket.split();

    if sender.send(Message::text(json!(first).to_string())).await.is_err() {
        return;
    }
    let reason = loop {
        tokio::select! {
            event = rx.recv() => match event {
                Ok(env) => {
                    if !keep(&env) {
                        continue;
                    }
                    if sender.send(Message::text(json!(env).to_string())).await.is_err() {
                        break "write failed";
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(dropped = n, "ws subscriber lagged");
                    if sender.send(Message::text(json!(on_lagged(n).await).to_string())).await.is_err() {
                        break "write failed";
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break "bus closed",
            },
            frame = receiver.next() => match frame {
                Some(Ok(Message::Text(text))) => {
                    // M0 客户端只发心跳；其余消息忽略
                    if text.as_str().contains("\"ping\"") && sender.send(Message::text(json!({ "kind": "pong", "ts": now_iso() }).to_string())).await.is_err() {
                        break "write failed";
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break "client closed",
                Some(Ok(_)) => {}
            },
        }
    };
    tracing::debug!(reason, "ws closed");
    let _ = sender.send(Message::Close(None)).await;
}

pub async fn agent_stream(socket: WebSocket, state: AppState, project_id: Option<i64>) {
    let mut rx = state.bus.subscribe();
    relay(
        socket,
        &mut rx,
        snapshot_envelope(&state, None),
        |n| {
            let state = state.clone();
            async move { snapshot_envelope(&state, Some((n, "resync"))) }
        },
        // 绑定方向时丢弃其他方向的事件；全局事件（project_id 为空）照常投递
        move |env: &Envelope| project_id.is_none_or(|p| env.project_id.is_none_or(|e| e == p)),
    )
    .await;
}

pub async fn tasks_stream(socket: WebSocket, state: AppState) {
    let mut rx = state.task_events.subscribe();
    let current = current_or_none(&state).await;
    let login_state = login_state_or_none(&state).await;
    relay(
        socket,
        &mut rx,
        task_snapshot(&state, current, login_state, None),
        |n| {
            let state = state.clone();
            async move {
                let login_state = login_state_or_none(&state).await;
                task_snapshot(&state, current_or_none(&state).await, login_state, Some((n, "resync")))
            }
        },
        |_| true,
    )
    .await;
}
