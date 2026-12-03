//! WebSocket 事件流（ARCH §9.3、ADR-009）：`GET /ws/agent` 方向 Agent 事件。
//!
//! 升级请求与 REST 同样经运行时令牌层（Electron `webRequest` 注入 `X-BossAgent-Token`）。连接建立先发一帧
//! `pi.state` 快照（信封 `seq` = 最新全局 seq），之后逐条转发总线信封；客户端记录 `seq` 作为补偿起点。
//! 订阅方落后触发 `Lagged` → 再发一帧带 `lagged` / `hint=resync` 的快照，由客户端走
//! `GET /api/agent/state?since=<seq>` 补偿（§9.3），不假装事件完整。

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Query, State};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::api::rest::query_project_id;
use crate::bus::{Envelope, KIND_PI_STATE};
use crate::state::AppState;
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

fn snapshot_envelope(state: &AppState, extra: Option<(u64, &'static str)>) -> Envelope {
    let snap = state.pi.snapshot();
    let mut payload = snap.payload();
    if let Some((lagged, hint)) = extra {
        payload["lagged"] = json!(lagged);
        payload["hint"] = json!(hint);
    }
    Envelope { seq: state.bus.latest_seq(), project_id: snap.project_id, kind: KIND_PI_STATE.to_owned(), ts: now_iso(), payload }
}

/// 连接生命周期：先发快照，然后双向转发直到任一方关闭。
pub async fn agent_stream(socket: WebSocket, state: AppState, project_id: Option<i64>) {
    let mut rx = state.bus.subscribe();
    let (mut sender, mut receiver) = socket.split();

    if sender.send(Message::text(json!(snapshot_envelope(&state, None)).to_string())).await.is_err() {
        return;
    }
    let reason = loop {
        tokio::select! {
            event = rx.recv() => match event {
                Ok(env) => {
                    // 绑定方向时丢弃其他方向的事件；全局事件（project_id 为空）照常投递
                    if project_id.is_some() && env.project_id.is_some() && env.project_id != project_id {
                        continue;
                    }
                    if sender.send(Message::text(json!(env).to_string())).await.is_err() {
                        break "write failed";
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(dropped = n, "ws agent subscriber lagged");
                    if sender.send(Message::text(json!(snapshot_envelope(&state, Some((n, "resync")))).to_string())).await.is_err() {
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
    tracing::debug!(reason, "ws agent closed");
    let _ = sender.send(Message::Close(None)).await;
}
