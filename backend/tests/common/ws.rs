//! WebSocket 客户端辅助：真实握手请求、带令牌连接、读取 JSON 帧、oneshot 升级请求头。
#![allow(dead_code)]

use std::time::Duration;

use axum::http::{header, HeaderMap, HeaderValue, Request};
use bossagent_backend::test_support::headers;
use futures_util::StreamExt;
use serde_json::Value;
use tokio::net::TcpStream;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};

pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// 真实握手请求：传入 `Request` 时 tungstenite 原样发送，需自行带齐握手头。
pub fn ws_request(port: u16, path: &str, token: Option<&str>) -> Request<()> {
    let builder = Request::builder()
        .uri(format!("ws://127.0.0.1:{port}{path}"))
        .header(header::HOST, format!("127.0.0.1:{port}"))
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_VERSION, "13")
        .header(header::SEC_WEBSOCKET_KEY, "dGhlIHNhbXBsZSBub25jZQ==");
    let builder = match token {
        Some(t) => builder.header("X-BossAgent-Token", t),
        None => builder,
    };
    builder.body(()).unwrap()
}

pub async fn connect(port: u16, path: &str, token: &str) -> anyhow::Result<Ws> {
    let (ws, _) = tokio_tungstenite::connect_async(ws_request(port, path, Some(token))).await?;
    Ok(ws)
}

pub async fn recv_json(ws: &mut Ws) -> Value {
    let deadline = Duration::from_secs(10);
    loop {
        let msg = tokio::time::timeout(deadline, ws.next())
            .await
            .expect("ws frame before deadline")
            .expect("stream open")
            .expect("ws frame ok");
        match msg {
            Message::Text(text) => return serde_json::from_str(text.as_str()).expect("frame is json"),
            Message::Ping(_) | Message::Pong(_) => continue,
            other => panic!("unexpected frame {other:?}"),
        }
    }
}

/// oneshot 用的升级请求头（鉴权与 Origin 校验走真实的中间件）。
pub fn upgrade_headers(host: &str, token: Option<&str>) -> HeaderMap {
    let mut h = headers(token, host);
    h.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    h.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    h.insert("sec-websocket-version", HeaderValue::from_static("13"));
    h.insert("sec-websocket-key", HeaderValue::from_static("dGhlIHNhbXBsZSBub25jZQ=="));
    h
}
