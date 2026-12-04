//! MQTT 可行性 spike（ADR-011、ARCH §16、M1 计划 D4）。`#[ignore]`：需要真实 BOSS 登录态，手动运行——见
//! `docs/spikes/MQTT-SPIKE.md`。
//!
//! 要回答的三个问题：
//!   A. 只带 `wt2` / `__zp_stoken__` / `bst` 三个 Cookie 的 HTTPS 读（生产请求头 vs 浏览器请求头）能否读到
//!      `getUserInfo` / `get/wt` / 会话列表，还是被风控（code 37 / 跳转安全验证页）；
//!   B. 求职者侧 `wss://ws.zhipin.com/chatws` 的 MQTT CONNECT 能否拿到 CONNACK 0，哪种子协议 / 用户名形态可行，
//!      服务端是否回显 `Sec-WebSocket-Protocol`（决定 M4 能否直接用 `tokio-tungstenite::connect_async`）；
//!   C. 发一条真实消息后 PUBACK 与 `historyMsg` 能否核验（仅在显式设置 `BOSSAGENT_SPIKE_SEND` 时才发）。
//!
//! WebSocket 客户端手写在 `tokio-rustls` 之上而不是用 tungstenite：tungstenite 要求服务端回显子协议，否则以
//! `NoSubProtocol` 失败——那样 spike 看不到 CONNACK，也回答不了「服务端回不回显」。MQTT 包编码与 BossKit
//! （`src/zhipin_http.rs` / `scripts/zhipin_transport.py`）逐字节一致，由下方单元测试钉住；协议编码 / 解析 /
//! 握手 / 帧读写都有不联网的单元测试，常规 `cargo test` 照常运行。
//!
//! 安全：Cookie 文件必须放在仓库之外，读取后立即删除；报告只打印长度 / 掩码 / 字段名 / 响应码，绝不打印
//! Cookie、token、wt2 的值（回显的子协议若不是字面量 `mqtt` 也只打掩码）。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use bossagent_backend::zhipin::cookies::COOKIE_NAMES;
use bossagent_backend::zhipin::http::{
    check_api_code, ensure_crypto_provider, BASE_URL, CONNECT_TIMEOUT, DEFAULT_MAX_BYTES, REQUEST_TIMEOUT, USER_AGENT,
};
use bossagent_backend::zhipin::user::{USER_INFO_PATH, USER_INFO_REFERER};
use futures_util::{SinkExt, StreamExt};
use reqwest::header;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{sleep, timeout};
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::tungstenite::http::{Request, Response};
use tokio_tungstenite::tungstenite::Message;

/// 真实登录态的 Cookie 文件（JSON 对象）：`wt2` / `__zp_stoken__` / `bst` 必填，其它键原样拼进 Cookie 头。
const COOKIE_FILE_ENV: &str = "BOSSAGENT_SPIKE_COOKIE_FILE";
/// 设置后才会发消息（1..=200 字符）。
const SEND_ENV: &str = "BOSSAGENT_SPIKE_SEND";
/// 目标会话：`encryptJobId`，或会话列表序号（从 1 起）。
const TARGET_ENV: &str = "BOSSAGENT_SPIKE_TO";
const TARGET_INDEX_ENV: &str = "BOSSAGENT_SPIKE_TO_INDEX";

const WS_HOST: &str = "ws.zhipin.com";
const WS_PATH: &str = "/chatws";
const WS_ORIGIN: &str = "https://www.zhipin.com";
/// BossKit 求职者侧脚本里的 Referer（浏览器请求头形态）。
const BROWSER_REFERER: &str = "https://www.zhipin.com/web/geek/jobs?query=AI%20Agent";
const NET_TIMEOUT: Duration = Duration::from_secs(10);
const WT_PATH: &str = "/wapi/zppassport/get/wt";
const FRIEND_LIST_PATH: &str = "/wapi/zprelation/friend/getGeekFriendList.json";
const HISTORY_PATH: &str = "/wapi/zpchat/geek/historyMsg";
const MAX_MESSAGE_CHARS: usize = 200;
const MAX_FRAME_BYTES: usize = 1024 * 1024;
const MAX_HANDSHAKE_BYTES: usize = 16 * 1024;

const OPCODE_CONTINUATION: u8 = 0x0;
const OPCODE_TEXT: u8 = 0x1;
const OPCODE_BINARY: u8 = 0x2;
const OPCODE_CLOSE: u8 = 0x8;
const OPCODE_PING: u8 = 0x9;
const OPCODE_PONG: u8 = 0xA;
const MQTT_CONNACK: u8 = 2;
const MQTT_PUBACK: u8 = 4;
const MQTT_PINGREQ: u8 = 12;

/// `wss://ws.zhipin.com` 的 TLS 流。
type Tls = TlsStream<TcpStream>;

fn report(line: impl Display) {
    eprintln!("{line}");
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// 仓库根目录（`backend/` 的上一级）。
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

// ---------------------------------------------------------------- MQTT 编码 / 解码

fn varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            return;
        }
    }
}

fn fixed_header(packet_type: u8, flags: u8, body: &[u8]) -> Vec<u8> {
    let mut packet = vec![(packet_type << 4) | flags];
    varint(body.len() as u64, &mut packet);
    packet.extend_from_slice(body);
    packet
}

fn mqtt_string(value: &str, out: &mut Vec<u8>) {
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value.as_bytes());
}

/// MQTT 3.1.1 CONNECT：clean session + 用户名 + 密码，keepalive 30 s（BossKit 同款）。
fn connect_packet(client_id: &str, username: &str, password: &str) -> Vec<u8> {
    let mut body = Vec::new();
    mqtt_string("MQTT", &mut body);
    body.extend_from_slice(&[0x04, 0xC2, 0x00, 0x1E]);
    mqtt_string(client_id, &mut body);
    mqtt_string(username, &mut body);
    mqtt_string(password, &mut body);
    fixed_header(1, 0, &body)
}

/// QoS 1 PUBLISH。
fn publish_packet(topic: &str, payload: &[u8], packet_id: u16) -> Vec<u8> {
    let mut body = Vec::new();
    mqtt_string(topic, &mut body);
    body.extend_from_slice(&packet_id.to_be_bytes());
    body.extend_from_slice(payload);
    fixed_header(3, 0x02, &body)
}

fn varint_field(field: u32, value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    varint(u64::from(field) << 3, &mut out);
    varint(value, &mut out);
    out
}

fn bytes_field(field: u32, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    varint((u64::from(field) << 3) | 2, &mut out);
    varint(value.len() as u64, &mut out);
    out.extend_from_slice(value);
    out
}

fn encode_user(uid: i64, name: Option<&str>, source: i64) -> Vec<u8> {
    let mut out = varint_field(1, uid as u64);
    if let Some(name) = name {
        out.extend(bytes_field(2, name.as_bytes()));
    }
    out.extend(varint_field(7, source as u64));
    out
}

/// BOSS 聊天 Protobuf 负载（BossKit `encode_protocol`）：`ChatMessage{from, to, body}` 包在 `Message{type=1, chat_message}` 里。
fn encode_protocol(user_id: i64, target_uid: i64, target_name: &str, target_source: i64, message: &str, timestamp_ms: i64, message_id: i64) -> Vec<u8> {
    let mut body = varint_field(1, 1);
    body.extend(varint_field(2, 1));
    body.extend(bytes_field(3, message.as_bytes()));

    let mut chat_message = Vec::new();
    chat_message.extend(bytes_field(1, &encode_user(user_id, None, 0)));
    chat_message.extend(bytes_field(2, &encode_user(target_uid, Some(target_name), target_source)));
    chat_message.extend(varint_field(3, 1));
    chat_message.extend(varint_field(4, message_id as u64));
    chat_message.extend(varint_field(5, timestamp_ms as u64));
    chat_message.extend(bytes_field(6, &body));
    chat_message.extend(varint_field(11, message_id as u64));
    chat_message.extend(varint_field(20, 1));

    let mut payload = varint_field(1, 1);
    payload.extend(bytes_field(3, &chat_message));
    payload
}

struct Packet {
    kind: u8,
    body: Vec<u8>,
}

fn read_varint(bytes: &[u8]) -> Option<(u64, usize)> {
    let mut value = 0u64;
    for (i, byte) in bytes.iter().enumerate().take(4) {
        value |= u64::from(byte & 0x7F) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

/// 解析一个完整 MQTT 包（按固定头的剩余长度校验）；不完整或超长返回 `None`。
fn decode_packet(bytes: &[u8]) -> Option<Packet> {
    let (len, used) = read_varint(bytes.get(1..)?)?;
    let body = bytes.get(1 + used..)?.get(..len as usize)?;
    Some(Packet { kind: bytes[0] >> 4, body: body.to_vec() })
}

// ---------------------------------------------------------------- 手写 WebSocket 客户端

enum WsFrame {
    Text(String),
    Binary(Vec<u8>),
    Closed,
}

/// 101 响应里可以安全记录的部分：状态码、响应头名（小写、排序、去重，不保留值）与回显的子协议。
struct Handshake {
    status: u16,
    header_names: Vec<String>,
    subprotocol: Option<String>,
}

struct WsClient<T> {
    reader: BufReader<ReadHalf<T>>,
    writer: WriteHalf<T>,
    /// 进行中的分片消息：(首帧 opcode, 已拼接数据)。
    fragments: Option<(u8, Vec<u8>)>,
}

impl<T: AsyncRead + AsyncWrite + Unpin> WsClient<T> {
    /// 在已建立的流上完成 WebSocket 握手；非 101 响应也照常返回（调用方按 `status` 决定去留）。
    async fn open(stream: T, host: &str, path: &str, headers: &[(&'static str, String)]) -> Result<(Self, Handshake), String> {
        let (rx, tx) = tokio::io::split(stream);
        let mut ws = WsClient { reader: BufReader::with_capacity(16 * 1024, rx), writer: tx, fragments: None };
        let key = base64::engine::general_purpose::STANDARD.encode(uuid::Uuid::new_v4().as_bytes());
        let mut request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\n");
        for (name, value) in headers {
            if value.contains(['\r', '\n']) {
                return Err(format!("请求头 {name} 的值含换行，拒绝发送"));
            }
            request.push_str(name);
            request.push_str(": ");
            request.push_str(value);
            request.push_str("\r\n");
        }
        request.push_str("\r\n");
        let sent = timeout(NET_TIMEOUT, async {
            ws.writer.write_all(request.as_bytes()).await?;
            ws.writer.flush().await
        })
        .await;
        match sent {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(format!("WebSocket 握手请求发送失败：{e}")),
            Err(_) => return Err("WebSocket 握手请求发送超时".to_owned()),
        }
        let head = match timeout(NET_TIMEOUT, ws.read_response_head()).await {
            Ok(Ok(head)) => head,
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err("等待 WebSocket 握手响应超时".to_owned()),
        };
        let handshake = parse_response_head(&head)?;
        Ok((ws, handshake))
    }

    async fn read_response_head(&mut self) -> Result<Vec<u8>, String> {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            self.reader.read_exact(&mut byte).await.map_err(|e| format!("读取握手响应失败：{e}"))?;
            head.push(byte[0]);
            if head.ends_with(b"\r\n\r\n") {
                return Ok(head);
            }
            if head.len() > MAX_HANDSHAKE_BYTES {
                return Err(format!("握手响应头超过 {MAX_HANDSHAKE_BYTES} 字节"));
            }
        }
    }

    /// 下一条完整消息；服务端 PING 自动回 PONG，分片消息拼接后返回。
    async fn recv(&mut self) -> Result<WsFrame, String> {
        loop {
            let (fin, opcode, payload) = self.read_frame().await?;
            match opcode {
                OPCODE_CLOSE => return Ok(WsFrame::Closed),
                OPCODE_PING => self.write_frame(OPCODE_PONG, &payload).await?,
                OPCODE_PONG => {}
                OPCODE_CONTINUATION => {
                    let (_, data) = self.fragments.as_mut().ok_or("收到没有起点的续帧")?;
                    data.extend(payload);
                    if fin {
                        return Ok(self.finish());
                    }
                }
                OPCODE_TEXT | OPCODE_BINARY => {
                    if self.fragments.is_some() {
                        return Err("上一条分片消息未结束就收到新消息".to_owned());
                    }
                    self.fragments = Some((opcode, payload));
                    if fin {
                        return Ok(self.finish());
                    }
                }
                other => return Err(format!("未知帧类型 {other}")),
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

    /// 读一帧：`(FIN, opcode, 负载)`。服务端帧不得带掩码；负载上限 1 MiB。
    async fn read_frame(&mut self) -> Result<(bool, u8, Vec<u8>), String> {
        let mut head = [0u8; 2];
        self.reader.read_exact(&mut head).await.map_err(|e| format!("读取帧头失败：{e}"))?;
        if head[1] & 0x80 != 0 {
            return Err("服务端帧不应带掩码".to_owned());
        }
        let len = match head[1] & 0x7F {
            126 => {
                let mut bytes = [0u8; 2];
                self.reader.read_exact(&mut bytes).await.map_err(|e| format!("读取帧长失败：{e}"))?;
                u64::from(u16::from_be_bytes(bytes))
            }
            127 => {
                let mut bytes = [0u8; 8];
                self.reader.read_exact(&mut bytes).await.map_err(|e| format!("读取帧长失败：{e}"))?;
                u64::from_be_bytes(bytes)
            }
            n => u64::from(n),
        };
        if len > MAX_FRAME_BYTES as u64 {
            return Err(format!("帧负载 {len} 字节超过上限 {MAX_FRAME_BYTES}"));
        }
        let mut payload = vec![0u8; len as usize];
        self.reader.read_exact(&mut payload).await.map_err(|e| format!("读取帧负载失败：{e}"))?;
        Ok((head[0] & 0x80 != 0, head[0] & 0x0F, payload))
    }

    /// 客户端帧一律掩码；掩码密钥取自随机 UUID。
    async fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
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
        self.writer.write_all(&frame).await.map_err(|e| format!("发送失败：{e}"))?;
        self.writer.flush().await.map_err(|e| format!("发送失败：{e}"))
    }

    async fn send_binary(&mut self, payload: &[u8]) -> Result<(), String> {
        self.write_frame(OPCODE_BINARY, payload).await
    }

    /// 发 CONNECT 并等 CONNACK（期间服务端 PINGREQ 自动回 PINGRESP）。
    async fn send_connect(&mut self, client_id: &str, username: &str, password: &str) -> Result<Packet, String> {
        self.send_binary(&connect_packet(client_id, username, password)).await?;
        self.expect_packet(MQTT_CONNACK, "CONNACK").await
    }

    /// 等指定类型的 MQTT 包；其它类型只报告不失败。
    async fn expect_packet(&mut self, kind: u8, what: &str) -> Result<Packet, String> {
        let deadline = Instant::now() + NET_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let frame = match timeout(remaining, self.recv()).await {
                Ok(Ok(frame)) => frame,
                Ok(Err(e)) => return Err(format!("等待 {what} 时连接出错：{e}")),
                Err(_) => return Err(format!("等待 {what} 超时（{} s）", NET_TIMEOUT.as_secs())),
            };
            let WsFrame::Binary(bytes) = frame else { return Err(format!("等待 {what} 时连接已关闭或收到文本帧")) };
            let Some(packet) = decode_packet(&bytes) else { return Err(format!("等待 {what} 时收到无法解析的 MQTT 包（{} 字节）", bytes.len())) };
            if packet.kind == MQTT_PINGREQ {
                self.send_binary(&[0xD0, 0x00]).await?;
                continue;
            }
            if packet.kind == kind {
                return Ok(packet);
            }
            report(format!("SPIKE[B] 收到类型 {} 的 MQTT 包（{} 字节），继续等 {what}", packet.kind, packet.body.len()));
        }
    }

    /// 发 Close 帧后关闭写端，不等对端回应。
    async fn close(mut self) {
        let _ = self.write_frame(OPCODE_CLOSE, &[]).await;
        let _ = self.writer.shutdown().await;
    }
}

fn parse_response_head(head: &[u8]) -> Result<Handshake, String> {
    let text = std::str::from_utf8(head).map_err(|_| "握手响应头不是 UTF-8".to_owned())?;
    let mut lines = text.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| "无法解析握手响应的状态行".to_owned())?;
    let mut names = BTreeSet::new();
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

/// 可以写进报告的握手摘要；回显的子协议只有字面量 `mqtt` 才原样打印（求职者侧的子协议值就是 wt2）。
fn describe_handshake(handshake: &Handshake) -> String {
    let echo = match handshake.subprotocol.as_deref() {
        None => "无".to_owned(),
        Some("mqtt") => "mqtt".to_owned(),
        Some(other) => mask(other),
    };
    format!("HTTP {} · 响应头 {:?} · 回显子协议 {echo}", handshake.status, handshake.header_names)
}

fn mask(value: &str) -> String {
    match value.chars().next() {
        None => "（空）".to_owned(),
        Some(first) => format!("{first}***（{} 字符）", value.chars().count()),
    }
}

/// 一轮握手尝试：子协议 + MQTT 用户名（密码恒为 wt2）。
struct Variant {
    label: &'static str,
    subprotocol: String,
    username: String,
}

/// 按线上可行性从高到低排列；拿到第一个 CONNACK 0 即停。
fn variants(token: &str, wt2: &str) -> Vec<Variant> {
    let mut list = vec![Variant {
        label: "① 子协议「mqtt, <wt2>」+ 用户名 <token>|0（BossKit Python 求职者侧线上形态：paho 自带 mqtt + 自定义 wt2 头）",
        subprotocol: format!("mqtt, {wt2}"),
        username: format!("{token}|0"),
    }];
    if is_subprotocol_token(wt2) {
        list.push(Variant { label: "② 子协议 <wt2> + 用户名 <token>|0", subprotocol: wt2.to_owned(), username: format!("{token}|0") });
    }
    list.push(Variant { label: "③ 子协议 mqtt + 用户名 <token>|0", subprotocol: "mqtt".to_owned(), username: format!("{token}|0") });
    list.push(Variant { label: "④ 子协议 mqtt + 用户名 <token>（BossKit Rust 招聘者侧形态）", subprotocol: "mqtt".to_owned(), username: token.to_owned() });
    list
}

/// RFC 6455 的子协议 token 字符集。
fn is_subprotocol_token(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// 直连 `wss://ws.zhipin.com/chatws`：webpki 根证书 + ring，ALPN `http/1.1`（浏览器同款）。
async fn tls_connect() -> Result<Tls, String> {
    ensure_crypto_provider();
    let roots = tokio_rustls::rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let mut config = tokio_rustls::rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let name = tokio_rustls::rustls::pki_types::ServerName::try_from(WS_HOST.to_owned()).expect("WS_HOST 是合法 DNS 名");
    let tcp = match timeout(NET_TIMEOUT, TcpStream::connect((WS_HOST, 443))).await {
        Ok(Ok(tcp)) => tcp,
        Ok(Err(e)) => return Err(format!("TCP 连接失败：{e}")),
        Err(_) => return Err("TCP 连接超时".to_owned()),
    };
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    match timeout(NET_TIMEOUT, connector.connect(name, tcp)).await {
        Ok(Ok(tls)) => Ok(tls),
        Ok(Err(e)) => Err(format!("TLS 握手失败：{e}")),
        Err(_) => Err("TLS 握手超时".to_owned()),
    }
}

/// 浏览器形态的握手请求头：Cookie、Origin、UA 与子协议。
async fn open_socket<T>(stream: T, subprotocol: &str, cookie: &str) -> Result<(WsClient<T>, Handshake), String>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    let headers = [
        ("Cookie", cookie.to_owned()),
        ("Origin", WS_ORIGIN.to_owned()),
        ("User-Agent", USER_AGENT.to_owned()),
        ("Sec-WebSocket-Protocol", subprotocol.to_owned()),
    ];
    match timeout(NET_TIMEOUT, WsClient::open(stream, WS_HOST, WS_PATH, &headers)).await {
        Ok(result) => result,
        Err(_) => Err("WebSocket 握手超时".to_owned()),
    }
}

async fn dial(subprotocol: &str, cookie: &str) -> Result<(WsClient<Tls>, Handshake), String> {
    open_socket(tls_connect().await?, subprotocol, cookie).await
}

/// MQTT DISCONNECT 后关闭连接。
async fn disconnect(mut ws: WsClient<Tls>) {
    let _ = ws.send_binary(&[0xE0, 0x00]).await;
    ws.close().await;
}

// ---------------------------------------------------------------- 单元测试：协议与手写客户端（不联网）

#[test]
fn mqtt_packets_match_bosskit_bytes() {
    // CONNECT：MQTT 3.1.1 · 0xC2 · keepalive 30 · client id · username · password
    let connect = hex::encode(connect_packet("ws-0123456789abcdef", "tok|0", "wt2"));
    assert_eq!(connect, "102b00044d51545404c2001e001377732d303132333435363738396162636465660005746f6b7c300003777432");
    assert_eq!(publish_packet("chat", &[0x08, 0x01], 1), vec![0x32, 0x0A, 0x00, 0x04, b'c', b'h', b'a', b't', 0x00, 0x01, 0x08, 0x01]);
    // BossKit `src/zhipin_direct.rs` 的测试向量：encode_protocol(1, 2, "boss", 3, "Hi", 4, 5)
    let payload = hex::encode(encode_protocol(1, 2, "boss", 3, "Hi", 4, 5));
    assert_eq!(payload, "08011a270a0408013800120a08021204626f737338031801200528043208080110011a0248695805a00101");
}

#[test]
fn mqtt_decoding_and_varints() {
    let mut out = Vec::new();
    varint(127, &mut out);
    varint(128, &mut out);
    varint(16384, &mut out);
    assert_eq!(out, [0x7F, 0x80, 0x01, 0x80, 0x80, 0x01]);
    let connack = decode_packet(&[0x20, 0x02, 0x00, 0x00]).expect("CONNACK");
    assert_eq!(connack.kind, MQTT_CONNACK);
    assert_eq!(connack.body, [0u8, 0]);
    assert_eq!(decode_packet(&[0x40, 0x02, 0x00, 0x01]).expect("PUBACK").kind, MQTT_PUBACK);
    let publish = publish_packet("chat", &[0xAB; 200], 7);
    let packet = decode_packet(&publish).expect("PUBLISH");
    assert_eq!(packet.body.len(), 208);
    assert!(decode_packet(&[0x40, 0x05, 0x00, 0x01]).is_none(), "剩余长度超过实际字节数");
    assert!(decode_packet(&[0x40]).is_none(), "缺少剩余长度");
    assert_eq!(query_escape("a b/c=d~e"), "a%20b%2Fc%3Dd~e");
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

#[tokio::test]
async fn websocket_client_interoperates_with_tungstenite_server() {
    // ① 服务端回显子协议：请求头 → CONNECT → 分片 CONNACK → PING/PONG 与 PINGREQ/PINGRESP → PUBLISH/PUBACK → DISCONNECT → Close
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_hdr_async(stream, |req: &Request<()>, mut resp: Response<()>| {
            assert_eq!(req.headers()["cookie"], "wt2=abc; bst=def");
            assert_eq!(req.headers()["sec-websocket-protocol"], "mqtt");
            assert_eq!(req.headers()["user-agent"], USER_AGENT);
            assert_eq!(req.headers()["origin"], WS_ORIGIN);
            resp.headers_mut().insert("Sec-WebSocket-Protocol", "mqtt".parse().unwrap());
            Ok(resp)
        })
        .await
        .unwrap();
        assert_eq!(next_binary(&mut ws).await, connect_packet("ws-0123456789abcdef", "tok|0", "wt2"));
        // 绕过 tungstenite 直接写流：二进制首帧（FIN=0）+ 续帧（FIN=1），拼起来是 CONNACK
        ws.get_mut().write_all(&[0x02, 0x02, 0x20, 0x02, 0x80, 0x02, 0x00, 0x00]).await.unwrap();
        ws.send(Message::Ping(b"*".to_vec().into())).await.unwrap();
        ws.send(Message::Binary(vec![0xC0, 0x00].into())).await.unwrap();
        // 客户端先发 PUBLISH，再在等 PUBACK 时处理 Ping（回 Pong，被 next_binary 跳过）与 PINGREQ（回 PINGRESP）
        assert_eq!(next_binary(&mut ws).await, publish_packet("chat", "您好".repeat(80).as_bytes(), 1));
        assert_eq!(next_binary(&mut ws).await, [0xD0, 0x00]);
        ws.send(Message::Binary(vec![0x40, 0x02, 0x00, 0x01].into())).await.unwrap();
        assert_eq!(next_binary(&mut ws).await, [0xE0, 0x00]);
        assert!(matches!(ws.next().await.unwrap().unwrap(), Message::Close(_)));
    });

    let stream = TcpStream::connect(addr).await.unwrap();
    let (mut ws, handshake) = open_socket(stream, "mqtt", "wt2=abc; bst=def").await.unwrap();
    assert_eq!(handshake.status, 101);
    assert_eq!(handshake.subprotocol.as_deref(), Some("mqtt"));
    assert!(handshake.header_names.iter().any(|n| n == "sec-websocket-accept"), "{:?}", handshake.header_names);
    let connack = ws.send_connect("ws-0123456789abcdef", "tok|0", "wt2").await.unwrap();
    assert_eq!(connack.body, [0, 0]);
    ws.send_binary(&publish_packet("chat", "您好".repeat(80).as_bytes(), 1)).await.unwrap();
    let puback = ws.expect_packet(MQTT_PUBACK, "PUBACK").await.unwrap();
    assert_eq!(puback.body, [0, 1]);
    ws.send_binary(&[0xE0, 0x00]).await.unwrap();
    ws.close().await;
    server.await.unwrap();

    // ② 服务端不回显子协议：手写客户端照样拿到 101（tungstenite 客户端此时会以 NoSubProtocol 失败）
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        ws.send(Message::Text("hi".into())).await.unwrap();
        assert!(matches!(ws.next().await.unwrap().unwrap(), Message::Close(_)));
    });
    let stream = TcpStream::connect(addr).await.unwrap();
    let (mut ws, handshake) = WsClient::open(stream, "127.0.0.1", "/chatws", &[]).await.unwrap();
    assert_eq!(handshake.status, 101);
    assert_eq!(handshake.subprotocol, None);
    assert!(matches!(ws.recv().await.unwrap(), WsFrame::Text(text) if text == "hi"));
    ws.close().await;
    server.await.unwrap();

    // ③ 非 101：原样返回状态码与响应头名，交给调用方决定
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
    let stream = TcpStream::connect(addr).await.unwrap();
    let (_, handshake) = WsClient::open(stream, "127.0.0.1", "/chatws", &[]).await.unwrap();
    assert_eq!(handshake.status, 403);
    assert!(handshake.header_names.iter().any(|n| n == "content-type"), "{:?}", handshake.header_names);
    server.await.unwrap();
}

#[test]
fn variants_follow_online_shape_first_and_mask_secrets() {
    let list = variants("tok", "abc123");
    assert_eq!(list.iter().map(|v| v.subprotocol.as_str()).collect::<Vec<_>>(), ["mqtt, abc123", "abc123", "mqtt", "mqtt"]);
    assert_eq!(list[3].username, "tok");
    assert_eq!(variants("tok", "a b").len(), 3, "wt2 不是合法 token 时跳过变体 ②");
    assert!(!is_subprotocol_token(""));
    assert_eq!(mask("abcdef"), "a***（6 字符）");
    assert_eq!(mask(""), "（空）");
    let handshake = parse_response_head(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nSec-WebSocket-Protocol: mqtt\r\nX: 1\r\nx: 2\r\n\r\n").unwrap();
    assert_eq!((handshake.status, handshake.subprotocol.as_deref()), (101, Some("mqtt")));
    assert_eq!(handshake.header_names, ["sec-websocket-protocol", "upgrade", "x"]);
    assert_eq!(describe_handshake(&parse_response_head(b"HTTP/1.1 403 Forbidden\r\n\r\n").unwrap()), "HTTP 403 · 响应头 [] · 回显子协议 无");
    let echoed_wt2 = parse_response_head(b"HTTP/1.1 101 x\r\nSec-WebSocket-Protocol: secret-wt2\r\n\r\n").unwrap();
    assert!(!describe_handshake(&echoed_wt2).contains("secret"), "回显的子协议值只能打掩码");
}

// ---------------------------------------------------------------- HTTPS 读（A 阶段与 C 阶段的历史核验）

#[derive(Clone, Copy, PartialEq, Eq)]
enum HeaderStyle {
    /// 生产 `ZhipinClient` 的请求头：UA + Referer + Accept + Cookie。
    Production,
    /// BossKit 求职者侧脚本模仿浏览器 XHR 的请求头。
    Browser,
}

impl HeaderStyle {
    fn tag(self) -> &'static str {
        match self {
            Self::Production => "A·生产请求头",
            Self::Browser => "A·浏览器请求头",
        }
    }
}

/// 与生产相同的 reqwest 配置（不跟随重定向、10 s / 5 s 超时、无 cookie store）。
fn https_client() -> reqwest::Client {
    ensure_crypto_provider();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .expect("reqwest client")
}

struct HttpReply {
    status: u16,
    /// Location 指向安全验证页（风控）。
    security_check: bool,
    body: Value,
}

/// 有界读取的 HTTPS GET；错误文本固定，不带 URL 与响应片段。
async fn https_get(client: &reqwest::Client, style: HeaderStyle, path_and_query: &str, cookie: &str) -> Result<HttpReply, String> {
    let mut request = client
        .get(format!("{BASE_URL}{path_and_query}"))
        .header(header::USER_AGENT, USER_AGENT)
        .header(header::ACCEPT, "application/json, text/plain, */*")
        .header(header::COOKIE, cookie);
    request = match style {
        HeaderStyle::Production => request.header(header::REFERER, USER_INFO_REFERER),
        HeaderStyle::Browser => request
            .header(header::REFERER, BROWSER_REFERER)
            .header(header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9")
            .header(header::ORIGIN, WS_ORIGIN)
            .header("x-requested-with", "XMLHttpRequest")
            .header("sec-fetch-dest", "empty")
            .header("sec-fetch-mode", "cors")
            .header("sec-fetch-site", "same-origin"),
    };
    let mut response = request.send().await.map_err(|e| {
        let kind = if e.is_timeout() { "timeout" } else if e.is_connect() { "connect" } else { "transport" };
        format!("请求失败（{kind}）")
    })?;
    let status = response.status().as_u16();
    let security_check = response
        .headers()
        .get(header::LOCATION)
        .and_then(|location| location.to_str().ok())
        .is_some_and(|location| location.contains("security-check"));
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "读取响应失败".to_owned())? {
        if bytes.len() + chunk.len() > DEFAULT_MAX_BYTES {
            return Err(format!("响应体超过 {DEFAULT_MAX_BYTES} 字节上限"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok(HttpReply { status, security_check, body })
}

/// 一次 HTTPS 读的结论：`ok` = `check_api_code` 通过；`data` 是整个响应体（含 `zpData`，绝不整体打印）。
struct Step {
    ok: bool,
    data: Value,
}

async fn read_step(client: &reqwest::Client, style: HeaderStyle, label: &str, path_and_query: &str, cookie: &str) -> Step {
    let tag = style.tag();
    let reply = match https_get(client, style, path_and_query, cookie).await {
        Ok(reply) => reply,
        Err(e) => {
            report(format!("SPIKE[{tag}] {label} → {e}"));
            return Step { ok: false, data: Value::Null };
        }
    };
    let keys: Vec<String> = reply.body["zpData"].as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
    let code = match reply.body["code"].as_i64() {
        Some(code) => code.to_string(),
        None => "缺失".to_owned(),
    };
    let redirect = if reply.security_check { "（跳转安全验证页）" } else { "" };
    report(format!("SPIKE[{tag}] {label} → HTTP {}{redirect} · code {code} · zpData 字段 {keys:?}", reply.status));
    match check_api_code(reply.body) {
        Ok(body) => Step { ok: true, data: body },
        Err(err) => {
            report(format!("SPIKE[{tag}] {label} 判定：{err}"));
            Step { ok: false, data: Value::Null }
        }
    }
}

// ---------------------------------------------------------------- 响应解析

/// 会话列表里的一项（只保留 spike 用得到的字段）。
struct Friend {
    uid: i64,
    encrypt_boss_id: String,
    friend_source: i64,
    encrypt_job_id: String,
    brand: Option<String>,
    job_name: Option<String>,
}

struct Account {
    user_id: i64,
    token: String,
}

/// 正整数：JSON 数字或数字串（BOSS 两种形态都有）。
fn positive_int(value: &Value) -> Option<i64> {
    let n = match value {
        Value::Number(n) => n.as_i64()?,
        Value::String(s) => s.parse().ok()?,
        _ => return None,
    };
    (n > 0).then_some(n)
}

fn non_empty(value: &Value) -> Option<String> {
    value.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

/// BossKit `friend_job_id`：`encryptJobId` 直挂或在 `jobInfo` / `jobBaseInfo` 下。
fn friend_job_id(item: &Value) -> Option<&str> {
    ["/encryptJobId", "/jobInfo/encryptJobId", "/jobBaseInfo/encryptJobId"]
        .iter()
        .find_map(|path| item.pointer(path))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
}

fn friend_from(item: &Value) -> Option<Friend> {
    Some(Friend {
        uid: positive_int(&item["uid"])?,
        encrypt_boss_id: non_empty(&item["encryptBossId"])?,
        friend_source: positive_int(&item["friendSource"]).unwrap_or(0),
        encrypt_job_id: friend_job_id(item)?.to_owned(),
        brand: non_empty(&item["brandName"]),
        job_name: non_empty(&item["jobName"]),
    })
}

fn parse_friends(body: &Value) -> Vec<Friend> {
    body["zpData"]["result"].as_array().map(|items| items.iter().filter_map(friend_from).collect()).unwrap_or_default()
}

fn message_text(item: &Value) -> Option<&str> {
    item["text"].as_str().or_else(|| item["body"]["text"].as_str()).filter(|t| !t.is_empty())
}

/// BossKit `has_exact_outgoing_text`：from = 本人、to = 目标、文本完全相同。
fn has_exact_outgoing_text(messages: &[Value], user_id: i64, target_uid: i64, text: &str) -> bool {
    messages.iter().any(|m| {
        positive_int(&m["from"]["uid"]) == Some(user_id) && positive_int(&m["to"]["uid"]) == Some(target_uid) && message_text(m) == Some(text)
    })
}

/// 百分号编码（RFC 3986 非保留字符除外），用于查询串。
fn query_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// 一种请求头下的三个 HTTPS 读。
struct Round {
    style: HeaderStyle,
    account: Option<Account>,
    /// MQTT 密码：优先 `get/wt` 的 `zpData.wt2`，退回 Cookie 里的 wt2。
    wt2: String,
    wt2_from_get_wt: bool,
    friends: Vec<Friend>,
    all_ok: bool,
}

async fn read_round(http: &reqwest::Client, style: HeaderStyle, cookie: &str, cookie_wt2: &str) -> Round {
    let tag = style.tag();
    let user = read_step(http, style, "getUserInfo", USER_INFO_PATH, cookie).await;
    let wt = read_step(http, style, "get/wt", WT_PATH, cookie).await;
    let friend_list = format!("{FRIEND_LIST_PATH}?page=1");
    let friends_step = read_step(http, style, "getGeekFriendList", &friend_list, cookie).await;

    let account = if user.ok {
        let zp = &user.data["zpData"];
        match (positive_int(&zp["userId"]), non_empty(&zp["token"])) {
            (Some(user_id), Some(token)) => Some(Account { user_id, token }),
            _ => {
                report(format!("SPIKE[{tag}] getUserInfo 通过但 zpData 缺少 userId / token"));
                None
            }
        }
    } else {
        None
    };
    let (wt2, wt2_from_get_wt) = match non_empty(&wt.data["zpData"]["wt2"]) {
        Some(wt2) => (wt2, true),
        None => {
            report(format!("SPIKE[{tag}] get/wt 没有给出 zpData.wt2，MQTT 密码退回 Cookie 里的 wt2"));
            (cookie_wt2.to_owned(), false)
        }
    };
    let friends = if friends_step.ok { parse_friends(&friends_step.data) } else { Vec::new() };
    if friends_step.ok {
        let keys: Vec<String> = friends_step.data["zpData"]["result"][0].as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
        report(format!("SPIKE[{tag}] 会话列表 {} 项；首项字段 {keys:?}", friends.len()));
        for (i, friend) in friends.iter().enumerate() {
            report(format!(
                "SPIKE[{tag}] {}. {} · {} · encryptJobId {} · uid {} 位数字 · friendSource {}",
                i + 1,
                friend.brand.as_deref().unwrap_or("（无公司名）"),
                friend.job_name.as_deref().unwrap_or("（无职位名）"),
                mask(&friend.encrypt_job_id),
                friend.uid.to_string().len(),
                friend.friend_source
            ));
        }
    }
    Round { style, account, wt2, wt2_from_get_wt, friends, all_ok: user.ok && wt.ok && friends_step.ok }
}

// ---------------------------------------------------------------- 输入（Cookie 文件与环境变量）

enum Target {
    JobId(String),
    Index(usize),
}

struct Inputs {
    cookie: String,
    wt2: String,
    send: Option<String>,
    target: Option<Target>,
}

/// 规范化路径并拒绝仓库内的位置（此步不读文件）。
fn ensure_outside_repo(path: &Path) -> Result<PathBuf, String> {
    let repo = repo_root().canonicalize().map_err(|e| format!("无法解析仓库目录：{e}"))?;
    let canonical = path.canonicalize().map_err(|e| format!("无法定位 Cookie 文件：{e}"))?;
    if canonical.starts_with(&repo) {
        return Err("Cookie 文件必须在仓库之外（例如 %TEMP% 下）".to_owned());
    }
    Ok(canonical)
}

/// 读 Cookie 文件并立即删除（内容不合法也删）；返回 JSON 对象里的字符串项。
fn read_cookie_file(path: &Path) -> Result<BTreeMap<String, String>, String> {
    let canonical = ensure_outside_repo(path)?;
    let raw = std::fs::read_to_string(&canonical).map_err(|e| format!("无法读取 Cookie 文件：{e}"))?;
    std::fs::remove_file(&canonical).map_err(|_| format!("请手动删除 Cookie 文件：{}", canonical.display()))?;
    let Value::Object(map) = serde_json::from_str::<Value>(&raw).map_err(|e| format!("Cookie 文件不是合法 JSON（已删除）：{e}"))? else {
        return Err("Cookie 文件必须是 JSON 对象（已删除）".to_owned());
    };
    Ok(map.into_iter().map(|(k, v)| (k, v.as_str().unwrap_or_default().to_owned())).collect())
}

/// 三个必需 Cookie 在前，其余非空项按序追加；任何一项含分号即拒绝。
fn cookie_header(items: &BTreeMap<String, String>) -> Result<String, String> {
    let mut parts = Vec::new();
    for name in COOKIE_NAMES {
        let value = items.get(name).map(String::as_str).filter(|v| !v.is_empty()).ok_or_else(|| format!("Cookie 文件缺少 {name}"))?;
        if value.contains(';') {
            return Err(format!("{name} 的值含分号，拒绝拼接 Cookie 头"));
        }
        parts.push(format!("{name}={value}"));
    }
    for (name, value) in items {
        if COOKIE_NAMES.contains(&name.as_str()) || value.is_empty() {
            continue;
        }
        if name.contains(';') || value.contains(';') {
            return Err("扩展 Cookie 项含分号，拒绝拼接 Cookie 头".to_owned());
        }
        parts.push(format!("{name}={value}"));
    }
    let header = parts.join("; ");
    if header.chars().any(char::is_control) {
        return Err("Cookie 含控制字符".to_owned());
    }
    Ok(header)
}

fn validate_message(raw: &str) -> Result<String, String> {
    let text = raw.trim();
    let count = text.chars().count();
    if count == 0 || count > MAX_MESSAGE_CHARS {
        return Err(format!("{SEND_ENV} 必须是 1..={MAX_MESSAGE_CHARS} 个字符"));
    }
    if text.chars().any(char::is_control) {
        return Err(format!("{SEND_ENV} 不能含控制字符"));
    }
    Ok(text.to_owned())
}

/// 读取环境变量；未设置 Cookie 文件 → `None`（spike 直接跳过）。
fn load_inputs() -> Result<Option<Inputs>, String> {
    let path = std::env::var(COOKIE_FILE_ENV).unwrap_or_default();
    if path.trim().is_empty() {
        return Ok(None);
    }
    let items = read_cookie_file(Path::new(path.trim()))?;
    let cookie = cookie_header(&items)?;
    let wt2 = items.get("wt2").cloned().unwrap_or_default();
    let send = match std::env::var(SEND_ENV) {
        Ok(raw) => Some(validate_message(&raw)?),
        Err(_) => None,
    };
    let by_id = std::env::var(TARGET_ENV).ok().map(|id| id.trim().to_owned()).filter(|id| !id.is_empty());
    let by_index = match std::env::var(TARGET_INDEX_ENV) {
        Ok(raw) if !raw.trim().is_empty() => Some(raw.trim().parse::<usize>().map_err(|_| format!("{TARGET_INDEX_ENV} 必须是从 1 开始的正整数"))?),
        _ => None,
    };
    let target = match (by_id, by_index) {
        (Some(id), _) => Some(Target::JobId(id)),
        (None, Some(n)) if n >= 1 => Some(Target::Index(n)),
        (None, Some(_)) => return Err(format!("{TARGET_INDEX_ENV} 必须是从 1 开始的正整数")),
        (None, None) => None,
    };
    if send.is_some() && target.is_none() {
        return Err(format!("要发消息必须用 {TARGET_ENV}（encryptJobId）或 {TARGET_INDEX_ENV} 指定目标会话"));
    }
    Ok(Some(Inputs { cookie, wt2, send, target }))
}

// ---------------------------------------------------------------- C 阶段：发送与核验

#[derive(Debug, PartialEq, Eq)]
enum SendResult {
    NotRequested,
    Verified { puback: bool },
    Failed(String),
}

async fn read_history(http: &reqwest::Client, style: HeaderStyle, cookie: &str, path_and_query: &str) -> Result<Vec<Value>, String> {
    let reply = https_get(http, style, path_and_query, cookie).await?;
    let body = check_api_code(reply.body).map_err(|e| format!("HTTP {} · {e}", reply.status))?;
    Ok(body["zpData"]["messages"].as_array().cloned().unwrap_or_default())
}

/// BossKit `send`：先查历史（已有同样文本就不发）→ PUBLISH → 等 PUBACK → 拉历史核验，最多 3 次。
async fn phase_send(
    http: &reqwest::Client,
    style: HeaderStyle,
    cookie: &str,
    account: &Account,
    friend: &Friend,
    text: &str,
    ws: &mut WsClient<Tls>,
) -> SendResult {
    let history = format!("{HISTORY_PATH}?bossId={}&c=20&page=1", query_escape(&friend.encrypt_boss_id));
    let messages = match read_history(http, style, cookie, &history).await {
        Ok(messages) => messages,
        Err(e) => return SendResult::Failed(format!("发送前读历史失败：{e}")),
    };
    if has_exact_outgoing_text(&messages, account.user_id, friend.uid, text) {
        report("SPIKE[C] 历史里已有完全相同的外发文本，不重复发送");
        return SendResult::Failed("历史里已有相同文本，未发送（换一条消息再跑）".to_owned());
    }
    let timestamp_ms = now_ms();
    let message_id = account.user_id + timestamp_ms;
    let payload = encode_protocol(account.user_id, friend.uid, &friend.encrypt_boss_id, friend.friend_source, text, timestamp_ms, message_id);
    let packet_id: u16 = 1;
    // message_id = userId + 毫秒时间戳，会暴露 userId，不打印
    report(format!("SPIKE[C] PUBLISH chat：负载 {} 字节 · packet id {packet_id}", payload.len()));
    let started = Instant::now();
    if let Err(e) = ws.send_binary(&publish_packet("chat", &payload, packet_id)).await {
        return SendResult::Failed(format!("PUBLISH 发送失败：{e}"));
    }
    let puback = match ws.expect_packet(MQTT_PUBACK, "PUBACK").await {
        Ok(packet) if packet.body == packet_id.to_be_bytes() => {
            report(format!("SPIKE[C] 收到 PUBACK（packet id {packet_id}，{} ms）", started.elapsed().as_millis()));
            true
        }
        Ok(packet) => {
            report(format!("SPIKE[C] 收到 PUBACK 但 packet id 是 {:?}；继续用历史核验", packet.body));
            false
        }
        Err(e) => {
            report(format!("SPIKE[C] {e}；继续用历史核验"));
            false
        }
    };
    for attempt in 1..=3 {
        if attempt > 1 {
            sleep(Duration::from_millis(500)).await;
        }
        match read_history(http, style, cookie, &history).await {
            Ok(messages) if has_exact_outgoing_text(&messages, account.user_id, friend.uid, text) => {
                report(format!("SPIKE[C] 第 {attempt} 次拉取历史：核验到精确外发文本"));
                return SendResult::Verified { puback };
            }
            Ok(messages) => report(format!("SPIKE[C] 第 {attempt} 次拉取历史：{} 条消息，没有精确外发文本", messages.len())),
            Err(e) => report(format!("SPIKE[C] 第 {attempt} 次拉取历史失败：{e}")),
        }
    }
    SendResult::Failed("3 次拉取历史都没有核验到外发文本".to_owned())
}

// ---------------------------------------------------------------- spike 本体

#[tokio::test]
#[ignore = "需要真实 BOSS 登录态与仓库外的 Cookie 文件：见 docs/spikes/MQTT-SPIKE.md"]
async fn geek_side_mqtt_viability() {
    let started = Instant::now();
    let Some(inputs) = load_inputs().expect("读取 Cookie 文件") else {
        eprintln!("未设置 {COOKIE_FILE_ENV}：跳过（运行方法见 docs/spikes/MQTT-SPIKE.md）");
        return;
    };
    let sending = inputs.send.is_some();
    report(format!(
        "SPIKE Cookie 头 {} 项 · {} 字符；wt2 {}；发送消息：{}",
        inputs.cookie.split("; ").count(),
        inputs.cookie.len(),
        mask(&inputs.wt2),
        if sending { "是" } else { "否（只验证 A / B）" }
    ));

    // A：生产请求头先读一轮，没全部读通再换浏览器请求头
    let http = https_client();
    let mut round = read_round(&http, HeaderStyle::Production, &inputs.cookie, &inputs.wt2).await;
    if !round.all_ok {
        report("SPIKE[A] 生产请求头没有全部读通，换浏览器请求头再读一轮");
        round = read_round(&http, HeaderStyle::Browser, &inputs.cookie, &inputs.wt2).await;
    }
    assert!(round.all_ok, "A 阶段：两种请求头都没能读通 getUserInfo / get/wt / 会话列表（见上方 SPIKE[A] 行；code 37 = 风控挑战，不求解）");
    let Some(account) = round.account else {
        panic!("A 阶段：getUserInfo 通过但 zpData 缺少 userId / token，无法继续");
    };
    report(format!(
        "SPIKE[A] 以「{}」完成读取；userId {} 位数字；token {}；MQTT 密码{}来自 get/wt",
        round.style.tag(),
        account.user_id.to_string().len(),
        mask(&account.token),
        if round.wt2_from_get_wt { "" } else { "不" }
    ));

    // B：逐个变体握手 + CONNECT，第一个 CONNACK 0 即停
    let list = variants(&account.token, &round.wt2);
    let mut session: Option<WsClient<Tls>> = None;
    let mut connected: Option<&Variant> = None;
    for variant in &list {
        report(format!("SPIKE[B] 变体：{}", variant.label));
        let (mut ws, handshake) = match dial(&variant.subprotocol, &inputs.cookie).await {
            Ok(dialed) => dialed,
            Err(e) => {
                report(format!("SPIKE[B] 建连失败：{e}"));
                continue;
            }
        };
        report(format!("SPIKE[B] {}", describe_handshake(&handshake)));
        if handshake.status != 101 {
            drop(ws);
            continue;
        }
        let connect_started = Instant::now();
        let client_id = format!("ws-{:016x}", now_ms());
        match ws.send_connect(&client_id, &variant.username, &round.wt2).await {
            Ok(connack) => {
                let rc = connack.body.first().copied().unwrap_or(255);
                report(format!("SPIKE[B] CONNACK rc {rc}（{} ms）", connect_started.elapsed().as_millis()));
                if rc == 0 {
                    connected = Some(variant);
                    session = Some(ws);
                    break;
                }
                disconnect(ws).await;
            }
            Err(e) => {
                report(format!("SPIKE[B] {e}"));
                disconnect(ws).await;
            }
        }
    }
    if let Some(variant) = connected {
        report(format!("SPIKE[B] 连通形态：{}", variant.label));
    }

    // 目标会话
    let target: Option<&Friend> = match inputs.target.as_ref() {
        Some(Target::JobId(id)) => {
            let found: Vec<&Friend> = round.friends.iter().filter(|f| &f.encrypt_job_id == id).collect();
            match found.as_slice() {
                [one] => Some(one),
                [] => {
                    report("SPIKE[C] 会话列表里没有这个 encryptJobId");
                    None
                }
                many => {
                    report(format!("SPIKE[C] encryptJobId 匹配到 {} 个会话，不发送", many.len()));
                    None
                }
            }
        }
        Some(Target::Index(n)) => {
            let friend = round.friends.get(n - 1);
            if friend.is_none() {
                report(format!("SPIKE[C] 会话列表只有 {} 项，没有第 {n} 项", round.friends.len()));
            }
            friend
        }
        None => None,
    };

    // C：只有显式设置 BOSSAGENT_SPIKE_SEND 且有目标会话时才发
    let send = if let Some(text) = inputs.send.as_deref() {
        match (target, session.as_mut()) {
            (Some(friend), Some(ws)) => phase_send(&http, round.style, &inputs.cookie, &account, friend, text, ws).await,
            (None, _) => SendResult::Failed("没有可用的目标会话，未发送".to_owned()),
            (_, None) => SendResult::Failed("MQTT 未连通，未发送".to_owned()),
        }
    } else {
        SendResult::NotRequested
    };
    if let Some(ws) = session {
        disconnect(ws).await;
    }

    let verdict = match (&send, connected.is_some()) {
        (SendResult::Verified { .. }, true) => "go：MQTT 连通且消息经历史核验 → M4 消息默认通道保持 mqtt".to_owned(),
        (_, true) if !sending => "连通可行（未发送）：定 go / no-go 前需再带 BOSSAGENT_SPIKE_SEND 跑一次".to_owned(),
        (SendResult::Failed(reason), true) => format!("部分：MQTT 连通但发送未核验（{reason}）"),
        _ => "no-go：所有形态都未拿到 CONNACK 0 → M4 消息默认通道改为 page".to_owned(),
    };
    report(format!("SPIKE[结论] {verdict}（总耗时 {} ms）", started.elapsed().as_millis()));
    assert!(connected.is_some(), "B 阶段：没有拿到 CONNACK 0（见上方 SPIKE[B] 行）");
    if let Some(text) = &inputs.send {
        assert!(matches!(send, SendResult::Verified { .. }), "C 阶段：消息「{text}」没有核验到：{send:?}");
    }
}

// ---------------------------------------------------------------- 单元测试：解析与输入校验（不联网）

#[test]
fn history_and_friend_list_parsing() {
    let messages = vec![
        json!({"from": {"uid": "100"}, "to": {"uid": 200}, "body": {"text": "您好"}}),
        json!({"from": {"uid": 999}, "to": {"uid": 200}, "text": "您好"}),
    ];
    assert!(has_exact_outgoing_text(&messages, 100, 200, "您好"));
    assert!(!has_exact_outgoing_text(&messages, 999, 200, "您好呀"), "文本必须完全相同");
    assert!(!has_exact_outgoing_text(&messages, 100, 201, "您好"), "收件人必须相同");
    let friends = parse_friends(&json!({"zpData": {"result": [
        {"uid": 7, "encryptBossId": "B1", "friendSource": 1, "brandName": "甲公司", "jobName": "后端", "jobInfo": {"encryptJobId": "J1"}},
        {"uid": "8", "encryptBossId": "B2", "encryptJobId": "J2"},
        {"uid": 0, "encryptBossId": "B3", "encryptJobId": "J3"},
        {"encryptBossId": "B4", "encryptJobId": "J4"}
    ]}}));
    assert_eq!(friends.len(), 2, "uid 为 0 或缺失的项丢弃");
    assert_eq!((friends[0].uid, friends[0].encrypt_job_id.as_str(), friends[0].brand.as_deref()), (7, "J1", Some("甲公司")));
    assert_eq!((friends[1].uid, friends[1].encrypt_job_id.as_str(), friends[1].friend_source), (8, "J2", 0));
    assert!(parse_friends(&json!({"code": 0})).is_empty());
    assert_eq!(positive_int(&json!(12)), Some(12));
    assert_eq!(positive_int(&json!("0")), None);
    assert_eq!(positive_int(&json!("x")), None);
}

#[test]
fn cookie_header_and_message_validation() {
    let required = || [("wt2".to_owned(), "a".to_owned()), ("__zp_stoken__".to_owned(), "b-c=d".to_owned()), ("bst".to_owned(), "c".to_owned())];
    let mut items: BTreeMap<String, String> = required().into_iter().collect();
    items.insert("other".to_owned(), String::new());
    assert_eq!(cookie_header(&items), Ok("wt2=a; __zp_stoken__=b-c=d; bst=c".to_owned()));
    items.insert("wt2".to_owned(), "a;b".to_owned());
    assert!(cookie_header(&items).unwrap_err().contains("分号"));
    let mut items: BTreeMap<String, String> = required().into_iter().collect();
    items.remove("bst");
    assert!(cookie_header(&items).unwrap_err().contains("bst"));
    assert_eq!(validate_message("  您好，我对这个职位很感兴趣 "), Ok("您好，我对这个职位很感兴趣".to_owned()));
    assert!(validate_message("   ").is_err());
    assert!(validate_message(&"字".repeat(MAX_MESSAGE_CHARS + 1)).is_err());
    assert_eq!(validate_message(&"字".repeat(MAX_MESSAGE_CHARS)).unwrap().chars().count(), MAX_MESSAGE_CHARS);
}

#[test]
fn cookie_file_must_live_outside_repo_and_is_deleted_after_read() {
    // 只做路径校验、不碰文件：仓库内的路径在读取之前就被拒绝
    let inside = ensure_outside_repo(&repo_root()).unwrap_err();
    assert!(inside.contains("仓库之外"), "{inside}");
    // 仓库外：读取后立即删除，内容不合法也删
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("cookies.json");
    std::fs::write(&file, r#"{"wt2":"a","__zp_stoken__":"b","bst":"c","n":1}"#).unwrap();
    let items = read_cookie_file(&file).unwrap();
    assert_eq!(items.get("wt2").map(String::as_str), Some("a"));
    assert_eq!(items.get("n").map(String::as_str), Some(""), "非字符串项按空串处理");
    assert!(!file.exists(), "读取后必须立即删除");
    std::fs::write(&file, "[]").unwrap();
    assert!(read_cookie_file(&file).unwrap_err().contains("JSON 对象"));
    assert!(!file.exists(), "内容不合法也已删除");
}
