//! 手写 WebSocket 客户端（ADR-029）：在任意 `AsyncRead + AsyncWrite` 流上完成 RFC 6455 握手并收发帧。
//!
//! 不用 `tokio-tungstenite::connect_async`：它要求服务端回显请求里的 `Sec-WebSocket-Protocol`，否则以
//! `NoSubProtocol` 失败；而 BOSS 求职者侧 `wss://ws.zhipin.com/chatws` 是否回显未经实跑验证，MQTT 握手又必须带
//! 子协议 / 用户名变体逐个尝试（见 [`super::mqtt`]）。`wss` 走 `tokio-rustls`（ring）+ webpki 根证书、ALPN `http/1.1`。
//!
//! 本模块对载荷内容一无所知；错误文本只包含阶段与原因类别，**绝不包含请求头的值**（Cookie / token / wt2）。

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use base64::Engine as _;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::rustls::{ClientConfig, RootCertStore, pki_types::ServerName};

use crate::zhipin::http::ensure_crypto_provider;

/// 单帧负载上限（CONNACK / PUBACK 只有几字节，下行推送也只有几百字节）。
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
/// 握手响应头上限。
pub const MAX_HANDSHAKE_BYTES: usize = 16 * 1024;
/// 建连 / 握手 / 单次帧读写的默认等待。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

const OPCODE_CONTINUATION: u8 = 0x0;
const OPCODE_TEXT: u8 = 0x1;
const OPCODE_BINARY: u8 = 0x2;
const OPCODE_CLOSE: u8 = 0x8;
const OPCODE_PING: u8 = 0x9;
const OPCODE_PONG: u8 = 0xA;

#[derive(Debug, thiserror::Error)]
pub enum WsError {
    #[error("WebSocket 连接失败：{0}")]
    Io(String),
    #[error("WebSocket {0}超时")]
    Timeout(&'static str),
    #[error("WebSocket 握手响应头不是合法 HTTP")]
    BadResponse,
    #[error("WebSocket 握手响应头超过上限")]
    ResponseTooLarge,
    #[error("WebSocket 协议错误：{0}")]
    Protocol(String),
    #[error("TLS 连接失败：{0}")]
    Tls(String),
    #[error("连接 {host}:{port} 失败（{kind}）")]
    Connect { host: String, port: u16, kind: std::io::ErrorKind },
    /// 握手响应不是 101：状态码交给调用方决定（如风控 403 → 本地错误，不熔断）。
    #[error("WebSocket 握手未返回 101（HTTP {0}）")]
    Status(Handshake),
}

/// 一条完整的 WebSocket 消息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsFrame {
    Text(String),
    Binary(Vec<u8>),
    Closed,
}

/// 101 响应里可以安全记录的部分：状态码、响应头名（小写、排序、去重，不保留值）与回显的子协议。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handshake {
    pub status: u16,
    pub header_names: Vec<String>,
    pub subprotocol: Option<String>,
}

impl std::fmt::Display for Handshake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} · {}", self.status, self.describe())
    }
}

impl Handshake {
    /// 可以进日志的握手摘要：回显的子协议只有字面量 `mqtt` 才原样输出（求职者侧的子协议值就是 wt2）。
    pub fn describe(&self) -> String {
        let echo = match self.subprotocol.as_deref() {
            None => "无".to_owned(),
            Some("mqtt") => "mqtt".to_owned(),
            Some(other) => mask_secret(other),
        };
        format!("响应头 {:?} · 回显子协议 {echo}", self.header_names)
    }
}

/// 秘密值的掩码：首字符 + `***` + 字符数（诊断输出专用）。
pub fn mask_secret(value: &str) -> String {
    match value.chars().next() {
        None => "（空）".to_owned(),
        Some(first) => format!("{first}***（{} 字符）", value.chars().count()),
    }
}

/// RFC 6455 的子协议 token 字符集。
pub fn is_subprotocol_token(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

pub fn parse_response_head(head: &[u8]) -> Result<Handshake, WsError> {
    let text = std::str::from_utf8(head).map_err(|_| WsError::BadResponse)?;
    let mut lines = text.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or(WsError::BadResponse)?;
    let mut names = std::collections::BTreeSet::new();
    let mut subprotocol = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let name = name.trim().to_ascii_lowercase();
        if name == "sec-websocket-protocol" {
            subprotocol = Some(value.trim().to_owned());
        }
        names.insert(name);
    }
    Ok(Handshake { status, header_names: names.into_iter().collect(), subprotocol })
}

/// WebSocket 端点：`wss://`（生产：TLS）或 `ws://`（测试：明文回环）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsEndpoint {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl WsEndpoint {
    pub fn wss(host: impl Into<String>, port: u16, path: impl Into<String>) -> Self {
        Self { secure: true, host: host.into(), port, path: path.into() }
    }

    pub fn ws(host: impl Into<String>, port: u16, path: impl Into<String>) -> Self {
        Self { secure: false, host: host.into(), port, path: path.into() }
    }

    /// HTTP `Host` 请求头：默认端口省略。
    pub fn host_header(&self) -> String {
        match (self.secure, self.port) {
            (true, 443) | (false, 80) => self.host.clone(),
            _ => format!("{}:{}", self.host, self.port),
        }
    }

    /// 建立传输流：TCP（+ TLS）。
    pub async fn connect(&self, wait: Duration) -> Result<Stream, WsError> {
        let tcp = connect_tcp(&self.host, self.port, wait).await?;
        if self.secure { Ok(Stream::Tls(Box::new(connect_tls(&self.host, tcp, wait, webpki_roots()).await?))) } else { Ok(Stream::Plain(tcp)) }
    }
}

/// 明文或 TLS 流（TLS 状态较大，装箱以免整个枚举超过 1 KB）。
pub enum Stream {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl AsyncRead for Stream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        match &mut *self {
            Stream::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Stream::Tls(s) => Pin::new(&mut **s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        match &mut *self {
            Stream::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Stream::Tls(s) => Pin::new(&mut **s).poll_write(cx, buf),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match &mut *self {
            Stream::Plain(s) => Pin::new(s).poll_flush(cx),
            Stream::Tls(s) => Pin::new(&mut **s).poll_flush(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match &mut *self {
            Stream::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Stream::Tls(s) => Pin::new(&mut **s).poll_shutdown(cx),
        }
    }
}

async fn connect_tcp(host: &str, port: u16, wait: Duration) -> Result<TcpStream, WsError> {
    match timeout(wait, TcpStream::connect((host, port))).await {
        Ok(Ok(tcp)) => Ok(tcp),
        Ok(Err(e)) => Err(WsError::Connect { host: host.to_owned(), port, kind: e.kind() }),
        Err(_) => Err(WsError::Timeout("连接")),
    }
}

fn webpki_roots() -> RootCertStore {
    RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() }
}

/// 在已建立的 TCP 流上完成 TLS：ring + 给定根证书（生产为 webpki），ALPN `http/1.1`（浏览器同款）。
async fn connect_tls(server_name: &str, tcp: TcpStream, wait: Duration, roots: RootCertStore) -> Result<tokio_rustls::client::TlsStream<TcpStream>, WsError> {
    ensure_crypto_provider();
    let mut config = ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let name = ServerName::try_from(server_name.to_owned()).map_err(|_| WsError::Tls("服务器名不合法".to_owned()))?;
    let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
    match timeout(wait, connector.connect(name, tcp)).await {
        Ok(Ok(tls)) => Ok(tls),
        Ok(Err(e)) => Err(WsError::Tls(e.to_string())),
        Err(_) => Err(WsError::Timeout("TLS 握手")),
    }
}

/// 手写 WebSocket 客户端：握手 → 帧读写（服务端 PING 自动回 PONG；分片消息拼接；客户端帧一律掩码）。
pub struct WsClient<T> {
    reader: BufReader<ReadHalf<T>>,
    writer: WriteHalf<T>,
    /// 进行中的分片消息：(首帧 opcode, 已拼接数据)。
    fragments: Option<(u8, Vec<u8>)>,
}

impl<T: AsyncRead + AsyncWrite + Unpin> WsClient<T> {
    /// 在已建立的流上完成握手；非 101 响应 → [`WsError::Status`]（带状态码与响应头名）。请求头的值不得含换行。
    pub async fn open(stream: T, host: &str, path: &str, headers: &[(&'static str, String)], wait: Duration) -> Result<(Self, Handshake), WsError> {
        let (rx, tx) = tokio::io::split(stream);
        let mut ws = Self { reader: BufReader::with_capacity(16 * 1024, rx), writer: tx, fragments: None };
        let key = base64::engine::general_purpose::STANDARD.encode(uuid::Uuid::new_v4().as_bytes());
        let mut request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\n");
        for (name, value) in headers {
            if value.contains(['\r', '\n']) {
                return Err(WsError::Protocol(format!("请求头 {name} 的值含换行，拒绝发送")));
            }
            request.push_str(name);
            request.push_str(": ");
            request.push_str(value);
            request.push_str("\r\n");
        }
        request.push_str("\r\n");
        match timeout(wait, async {
            ws.writer.write_all(request.as_bytes()).await?;
            ws.writer.flush().await
        })
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(WsError::Io(format!("握手请求发送失败（{}）", e.kind()))),
            Err(_) => return Err(WsError::Timeout("握手请求发送")),
        }
        let head = match timeout(wait, ws.read_response_head()).await {
            Ok(Ok(head)) => head,
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err(WsError::Timeout("等待握手响应")),
        };
        let handshake = parse_response_head(&head)?;
        if handshake.status != 101 {
            return Err(WsError::Status(handshake));
        }
        Ok((ws, handshake))
    }

    async fn read_response_head(&mut self) -> Result<Vec<u8>, WsError> {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            self.reader.read_exact(&mut byte).await.map_err(|e| WsError::Io(format!("读取握手响应失败（{}）", e.kind())))?;
            head.push(byte[0]);
            if head.ends_with(b"\r\n\r\n") {
                return Ok(head);
            }
            if head.len() > MAX_HANDSHAKE_BYTES {
                return Err(WsError::ResponseTooLarge);
            }
        }
    }

    /// 下一条完整消息；服务端 PING 自动回 PONG，分片消息拼接后返回。
    pub async fn recv(&mut self) -> Result<WsFrame, WsError> {
        loop {
            let (fin, opcode, payload) = self.read_frame().await?;
            match opcode {
                OPCODE_CLOSE => return Ok(WsFrame::Closed),
                OPCODE_PING => self.write_frame(OPCODE_PONG, &payload).await?,
                OPCODE_PONG => {}
                OPCODE_CONTINUATION => {
                    let (_, data) = self.fragments.as_mut().ok_or_else(|| WsError::Protocol("收到没有起点的续帧".to_owned()))?;
                    data.extend(payload);
                    if fin {
                        return Ok(self.finish());
                    }
                }
                OPCODE_TEXT | OPCODE_BINARY => {
                    if self.fragments.is_some() {
                        return Err(WsError::Protocol("上一条分片消息未结束就收到新消息".to_owned()));
                    }
                    self.fragments = Some((opcode, payload));
                    if fin {
                        return Ok(self.finish());
                    }
                }
                other => return Err(WsError::Protocol(format!("未知帧类型 {other}"))),
            }
        }
    }

    fn finish(&mut self) -> WsFrame {
        let (opcode, data) = self.fragments.take().expect("message started");
        match opcode {
            OPCODE_TEXT => WsFrame::Text(String::from_utf8_lossy(&data).into_owned()),
            _ => WsFrame::Binary(data),
        }
    }

    /// 读一帧：`(FIN, opcode, 负载)`。服务端帧不得带掩码；负载上限 [`MAX_FRAME_BYTES`]。
    async fn read_frame(&mut self) -> Result<(bool, u8, Vec<u8>), WsError> {
        let mut head = [0u8; 2];
        self.reader.read_exact(&mut head).await.map_err(|e| WsError::Io(format!("读取帧头失败（{}）", e.kind())))?;
        if head[1] & 0x80 != 0 {
            return Err(WsError::Protocol("服务端帧不应带掩码".to_owned()));
        }
        let len = match head[1] & 0x7F {
            126 => {
                let mut bytes = [0u8; 2];
                self.reader.read_exact(&mut bytes).await.map_err(|e| WsError::Io(format!("读取帧长失败（{}）", e.kind())))?;
                u64::from(u16::from_be_bytes(bytes))
            }
            127 => {
                let mut bytes = [0u8; 8];
                self.reader.read_exact(&mut bytes).await.map_err(|e| WsError::Io(format!("读取帧长失败（{}）", e.kind())))?;
                u64::from_be_bytes(bytes)
            }
            n => u64::from(n),
        };
        if len > MAX_FRAME_BYTES as u64 {
            return Err(WsError::Protocol(format!("帧负载 {len} 字节超过上限")));
        }
        let mut payload = vec![0u8; len as usize];
        self.reader.read_exact(&mut payload).await.map_err(|e| WsError::Io(format!("读取帧负载失败（{}）", e.kind())))?;
        Ok((head[0] & 0x80 != 0, head[0] & 0x0F, payload))
    }

    /// 客户端帧一律掩码；掩码密钥取自随机 UUID。
    async fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), WsError> {
        let mut frame = vec![0x80 | opcode];
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | len as u8);
        } else if len <= usize::from(u16::MAX) {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        let mask = *uuid::Uuid::new_v4().as_bytes().first_chunk::<4>().expect("uuid 有 16 字节");
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, byte)| byte ^ mask[i % 4]));
        self.writer.write_all(&frame).await.map_err(|e| WsError::Io(format!("发送失败（{}）", e.kind())))?;
        self.writer.flush().await.map_err(|e| WsError::Io(format!("发送失败（{}）", e.kind())))
    }

    pub async fn send_binary(&mut self, payload: &[u8]) -> Result<(), WsError> {
        self.write_frame(OPCODE_BINARY, payload).await
    }

    /// 发 Close 帧后关闭写端，不等对端回应。
    pub async fn close(&mut self) {
        let _ = self.write_frame(OPCODE_CLOSE, &[]).await;
        let _ = self.writer.shutdown().await;
    }
}

/// 不外露任何流状态（连接可能承载 Cookie / token）。
impl<T> std::fmt::Debug for WsClient<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsClient").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::http::{Request, Response};
    use tokio_tungstenite::tungstenite::Message;

    use super::*;

    fn headers(subprotocol: &str) -> [(&'static str, String); 4] {
        [
            ("Cookie", "wt2=abc; bst=def".to_owned()),
            ("Origin", "https://www.zhipin.com".to_owned()),
            ("User-Agent", crate::zhipin::http::USER_AGENT.to_owned()),
            ("Sec-WebSocket-Protocol", subprotocol.to_owned()),
        ]
    }

    /// 跳过控制帧，取下一条二进制消息。
    async fn next_binary<S>(ws: &mut tokio_tungstenite::WebSocketStream<S>) -> Vec<u8>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        loop {
            match ws.next().await.expect("stream open").expect("message") {
                Message::Binary(bytes) => return bytes.to_vec(),
                Message::Ping(_) | Message::Pong(_) | Message::Text(_) => {}
                other => panic!("期望二进制消息，得到 {other:?}"),
            }
        }
    }

    /// 读到 Close 为止，中途只允许 PONG（客户端对服务端 PING 的回应可能晚于它的下一条数据到达）；返回是否见过 PONG。
    async fn expect_close<S>(ws: &mut tokio_tungstenite::WebSocketStream<S>) -> bool
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut seen_pong = false;
        loop {
            match ws.next().await.expect("stream open").expect("message") {
                Message::Close(_) => return seen_pong,
                Message::Pong(payload) => {
                    assert_eq!(payload.as_ref(), b"*".as_slice(), "客户端必须对服务端 PING 回 PONG");
                    seen_pong = true;
                }
                other => panic!("期望 Close，得到 {other:?}"),
            }
        }
    }

    async fn plain_connect(port: u16) -> TcpStream {
        TcpStream::connect(("127.0.0.1", port)).await.unwrap()
    }

    #[test]
    fn response_head_parsing_and_masking() {
        let handshake = parse_response_head(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nSec-WebSocket-Protocol: mqtt\r\nX: 1\r\nx: 2\r\n\r\n").unwrap();
        assert_eq!((handshake.status, handshake.subprotocol.as_deref()), (101, Some("mqtt")));
        assert_eq!(handshake.header_names, ["sec-websocket-protocol", "upgrade", "x"]);
        assert_eq!(handshake.describe(), "响应头 [\"sec-websocket-protocol\", \"upgrade\", \"x\"] · 回显子协议 mqtt");
        let refused = parse_response_head(b"HTTP/1.1 403 Forbidden\r\nContent-Type: text/html\r\n\r\n").unwrap();
        assert_eq!(refused.to_string(), "403 · 响应头 [\"content-type\"] · 回显子协议 无");
        let echoed_wt2 = parse_response_head(b"HTTP/1.1 101 x\r\nSec-WebSocket-Protocol: secret-wt2\r\n\r\n").unwrap();
        assert!(!echoed_wt2.describe().contains("secret"), "回显的子协议值只能打掩码");
        assert!(parse_response_head(b"garbage\r\n\r\n").is_err());
        assert!(parse_response_head(&[0xFF, 0xFE]).is_err(), "非 UTF-8");
        assert!(!is_subprotocol_token(""));
        assert!(is_subprotocol_token("mqtt"));
        assert!(is_subprotocol_token("abc!#$%&'*+-.^_`|~123"));
        assert!(!is_subprotocol_token("a b"));
        assert_eq!(mask_secret("abcdef"), "a***（6 字符）");
        assert_eq!(mask_secret(""), "（空）");
        assert_eq!(WsEndpoint::wss("ws.zhipin.com", 443, "/chatws").host_header(), "ws.zhipin.com");
        assert_eq!(WsEndpoint::ws("127.0.0.1", 9515, "/x").host_header(), "127.0.0.1:9515");
    }

    #[tokio::test]
    async fn client_interoperates_with_tungstenite_server() {
        // ① 服务端回显子协议：请求头 → 分片 CONNACK → WebSocket PING 自动回 PONG → 大负载 PUBLISH → PUBACK → Close
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_hdr_async(stream, |req: &Request<()>, mut resp: Response<()>| {
                assert_eq!(req.headers()["cookie"], "wt2=abc; bst=def");
                assert_eq!(req.headers()["sec-websocket-protocol"], "mqtt");
                assert_eq!(req.headers()["user-agent"], crate::zhipin::http::USER_AGENT);
                assert_eq!(req.headers()["origin"], "https://www.zhipin.com");
                resp.headers_mut().insert("Sec-WebSocket-Protocol", "mqtt".parse().unwrap());
                Ok(resp)
            })
            .await
            .unwrap();
            // 绕过 tungstenite 直接写流：二进制首帧（FIN=0）+ 续帧（FIN=1），拼起来是 CONNACK
            ws.get_mut().write_all(&[0x02, 0x02, 0x20, 0x02, 0x80, 0x02, 0x00, 0x00]).await.unwrap();
            ws.send(Message::Ping(b"*".to_vec().into())).await.unwrap();
            let payload = vec![0x5A; 70_000];
            assert_eq!(next_binary(&mut ws).await, payload);
            ws.send(Message::Binary(vec![0x40, 0x02, 0x00, 0x01].into())).await.unwrap();
            assert!(expect_close(&mut ws).await, "客户端必须对服务端 PING 回 PONG");
        });

        let (mut ws, handshake) = WsClient::open(plain_connect(addr.port()).await, &addr.to_string(), "/chatws", &headers("mqtt"), DEFAULT_TIMEOUT).await.unwrap();
        assert_eq!(handshake.status, 101);
        assert_eq!(handshake.subprotocol.as_deref(), Some("mqtt"));
        assert!(handshake.header_names.iter().any(|n| n == "sec-websocket-accept"), "{:?}", handshake.header_names);
        assert!(matches!(ws.recv().await.unwrap(), WsFrame::Binary(b) if b == [0x20, 0x02, 0x00, 0x00]), "分片 CONNACK 拼接");
        ws.send_binary(&[0x5A; 70_000]).await.unwrap();
        let puback = ws.recv().await.unwrap();
        assert!(matches!(puback, WsFrame::Binary(ref b) if b.as_slice() == [0x40, 0x02, 0x00, 0x01]), "{puback:?}");
        ws.close().await;
        server.await.unwrap();

        // ② 服务端不回显子协议：照样拿到 101（tungstenite 客户端此时会以 NoSubProtocol 失败）
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            ws.send(Message::Text("hi".into())).await.unwrap();
            assert!(!expect_close(&mut ws).await);
        });
        let (mut ws, handshake) = WsClient::open(plain_connect(addr.port()).await, &addr.to_string(), "/chatws", &[], DEFAULT_TIMEOUT).await.unwrap();
        assert_eq!((handshake.status, handshake.subprotocol.as_deref()), (101, None));
        assert!(matches!(ws.recv().await.unwrap(), WsFrame::Text(text) if text == "hi"));
        ws.close().await;
        server.await.unwrap();

        // ③ 非 101：状态码与响应头名原样交给调用方
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut buf).await.unwrap();
                assert!(n > 0, "请求尚未读完连接就关闭");
                request.extend_from_slice(&buf[..n]);
            }
            stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Type: text/html\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        });
        let err = WsClient::open(plain_connect(addr.port()).await, &addr.to_string(), "/chatws", &[], DEFAULT_TIMEOUT).await.unwrap_err();
        match &err {
            WsError::Status(handshake) => {
                assert_eq!(handshake.status, 403);
                assert!(handshake.header_names.iter().any(|n| n == "content-type"), "{:?}", handshake.header_names);
            }
            other => panic!("期望 Status，得到 {other:?}"),
        }
        assert_eq!(err.to_string(), "WebSocket 握手未返回 101（HTTP 403 · 响应头 [\"connection\", \"content-length\", \"content-type\"] · 回显子协议 无）");
        server.await.unwrap();

        // ④ 请求头的值含换行：建连后拒绝发送（对端收不到任何字节）；连不上：Connect；握手响应迟迟不来：Timeout
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 64];
            let n = tokio::time::timeout(Duration::from_millis(300), stream.read(&mut buf)).await.unwrap().unwrap_or(0);
            assert_eq!(n, 0, "含换行的请求头不得被发出：对端在关闭前收不到请求");
        });
        let err = WsClient::open(plain_connect(addr.port()).await, "h", "/x", &[("Cookie", "a\r\nX: y".to_owned())], DEFAULT_TIMEOUT).await.unwrap_err();
        assert!(matches!(err, WsError::Protocol(ref m) if m.contains("换行")), "{err:?}");
        server.await.unwrap();
        // 连不上（回环端口 1 无监听）：立即被拒 → Connect 带上主机、端口与错误类别；本机若丢弃 SYN → 在等待上限内报 Timeout
        match WsEndpoint::ws("127.0.0.1", 1, "/x").connect(Duration::from_millis(500)).await {
            Err(WsError::Connect { host, port, kind }) => assert!(host == "127.0.0.1" && port == 1 && kind != std::io::ErrorKind::TimedOut, "{kind:?}"),
            Err(WsError::Timeout("连接")) => {}
            Err(other) => panic!("期望 Connect 或连接超时，得到 {other}"),
            Ok(_) => panic!("期望连接失败"),
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
        });
        let err = WsClient::open(plain_connect(addr.port()).await, &addr.to_string(), "/x", &[], Duration::from_millis(100)).await.unwrap_err();
        assert!(matches!(err, WsError::Timeout("等待握手响应")), "{err:?}");
        server.await.unwrap();
    }

    /// 自签证书的回环 TLS 服务端：验证 `wss` 路径（ring + 自定义根证书 + ALPN）能完成握手并双向收发。
    #[tokio::test]
    async fn tls_handshake_against_self_signed_loopback() {
        use tokio_rustls::rustls::ServerConfig;
        ensure_crypto_provider();
        let rcgen::CertifiedKey { cert, key_pair } = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let cert_der = cert.der().clone();
        let mut roots = RootCertStore::empty();
        roots.add(cert_der.clone()).unwrap();
        let mut server_config = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], rustls::pki_types::PrivateKeyDer::try_from(key_pair.serialize_der()).unwrap())
            .unwrap();
        server_config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(server_config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_acceptor = acceptor.clone();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut tls = server_acceptor.accept(tcp).await.unwrap();
            let mut buf = [0u8; 5];
            tls.read_exact(&mut buf).await.unwrap();
            tls.write_all(b"pong!").await.unwrap();
            tls.shutdown().await.unwrap();
        });

        let tcp = connect_tcp("127.0.0.1", addr.port(), DEFAULT_TIMEOUT).await.unwrap();
        let mut tls = connect_tls("localhost", tcp, DEFAULT_TIMEOUT, roots).await.unwrap();
        tls.write_all(b"ping!").await.unwrap();
        let mut buf = [0u8; 5];
        tls.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"pong!");
        server.await.unwrap();

        // 证书不在信任链 / 服务器名不匹配：握手失败而不是放行
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let _ = acceptor.accept(tcp).await;
        });
        let tcp = connect_tcp("127.0.0.1", addr.port(), DEFAULT_TIMEOUT).await.unwrap();
        let err = connect_tls("localhost", tcp, DEFAULT_TIMEOUT, webpki_roots()).await.unwrap_err();
        assert!(matches!(err, WsError::Tls(_)), "{err:?}");
        server.await.unwrap();
    }
}
