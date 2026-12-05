//! 求职者侧 MQTT 发送通道（PRD §6.5、ARCH §7.11 / §7.12、ADR-029）：`wss://ws.zhipin.com/chatws` 上的 MQTT 3.1.1，
//! 只负责「握手 → CONNECT → CONNACK」与「QoS 1 PUBLISH → PUBACK」。不做核验（核验在 `zhipin::history`，PUBACK ≠ 送达），
//! 不做预占 / 尝试点 / 熔断（在 `messaging`）。
//!
//! 握手形态（子协议 + MQTT 用户名）未经实跑验证：按 BossKit 线上形态从高到低逐个尝试，首个拿到 CONNACK 0 的形态在
//! 进程内缓存，之后的建连先试它。建连凭据全是秘密：[`MqttCredentials`] 不实现 `Debug` / `Serialize`，错误文本不含其值；
//! [`PublishOutcome::Unknown`] 表示「无法判定」，调用方必须按未核验处理，绝不当成平台拒绝。

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use std::sync::PoisonError;

use tokio::time::timeout;

use super::http::USER_AGENT;
use super::protocol::{
    CHAT_TOPIC, CONNACK_ACCEPTED, MQTT_CONNACK, MQTT_PINGREQ, MQTT_PUBACK, MQTT_PUBLISH, Downstream, Packet, connect_packet, decode_downstream,
    decode_packet, disconnect_packet, encode_chat_message, message_id, pingresp_packet, publish_packet,
};
use super::ws::{Handshake, WsClient, WsEndpoint, WsError, WsFrame};

/// MQTT over WebSocket 的服务端。
pub const WS_HOST: &str = "ws.zhipin.com";
pub const WS_PORT: u16 = 443;
pub const WS_PATH: &str = "/chatws";
/// 浏览器形态的 `Origin`。
pub const WS_ORIGIN: &str = "https://www.zhipin.com";
/// 建连 / 等 CONNACK / 等 PUBACK 的单步等待。
pub const NET_TIMEOUT: Duration = Duration::from_secs(10);
/// MQTT 招呼的文本：平台没有页面弹窗可依赖，由服务端固定（预览里原样展示，进入票据指纹；ADR-029）。
pub const DEFAULT_GREETING_TEXT: &str = "您好，我对这个职位很感兴趣，方便的话可以聊聊吗？";

/// 一轮握手尝试：子协议 + MQTT 用户名（密码恒为 wt2）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    pub label: &'static str,
    pub subprotocol: String,
    pub username: String,
}

/// 按线上可行性从高到低排列；拿到第一个 CONNACK 0 即停。wt2 不是合法子协议 token 时跳过把它写进子协议的形态。
pub fn variants(token: &str, wt2: &str) -> Vec<Variant> {
    let mut list = Vec::new();
    if super::ws::is_subprotocol_token(wt2) {
        list.push(Variant {
            label: "① 子协议「mqtt, <wt2>」+ 用户名 <token>|0（BossKit 求职者侧线上形态）",
            subprotocol: format!("mqtt, {wt2}"),
            username: format!("{token}|0"),
        });
        list.push(Variant { label: "② 子协议 <wt2> + 用户名 <token>|0", subprotocol: wt2.to_owned(), username: format!("{token}|0") });
    }
    list.push(Variant { label: "③ 子协议 mqtt + 用户名 <token>|0", subprotocol: "mqtt".to_owned(), username: format!("{token}|0") });
    list.push(Variant { label: "④ 子协议 mqtt + 用户名 <token>（BossKit 招聘者侧形态）", subprotocol: "mqtt".to_owned(), username: token.to_owned() });
    list
}

/// 建连凭据：方向 Cookie 头 + 权威 `getUserInfo` 的 userId / token + MQTT 密码（`get/wt` 的 wt2，退回 Cookie wt2）。
#[derive(Clone)]
pub struct MqttCredentials {
    pub cookie_header: String,
    pub user_id: i64,
    pub token: String,
    pub wt2: String,
}

impl MqttCredentials {
    fn validate(&self) -> Result<(), MqttError> {
        if self.cookie_header.trim().is_empty() {
            return Err(MqttError::Credentials("缺少 Cookie"));
        }
        if self.user_id <= 0 {
            return Err(MqttError::Credentials("缺少账号 userId"));
        }
        if self.token.trim().is_empty() {
            return Err(MqttError::Credentials("缺少账号 token"));
        }
        if self.wt2.trim().is_empty() {
            return Err(MqttError::Credentials("缺少 wt2"));
        }
        Ok(())
    }
}

/// 发送目标：平台好友列表里的一个会话（`uid` = HR 的 encryptBossId 对应的 userId，`friend_source` 来自平台）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MqttTarget<'a> {
    pub uid: i64,
    /// `encryptBossId`，进入 Protobuf 的 `to.name`。
    pub encrypt_boss_id: &'a str,
    pub friend_source: i64,
}

/// 一次 PUBLISH 的结果：只有 PUBACK（packet id 一致）才算平台已受理；明确业务码才是拒绝；其它一律无法判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishOutcome {
    Acked,
    Rejected { code: i64 },
    Unknown,
}

#[derive(Debug, thiserror::Error)]
pub enum MqttError {
    #[error("MQTT 建连失败：{0}")]
    Dial(#[from] WsError),
    #[error("MQTT WebSocket 握手未返回 101（HTTP {status}）")]
    HandshakeStatus { status: u16 },
    #[error("MQTT CONNACK 拒绝（rc {rc}）")]
    ConnackRefused { rc: u8 },
    #[error("MQTT {0}超时")]
    Timeout(&'static str),
    #[error("MQTT 传输中断：{0}")]
    Transport(String),
    #[error("所有握手形态都未拿到 CONNACK 0（尝试 {attempts} 次）")]
    AllVariantsFailed { attempts: usize },
    #[error("MQTT 凭据不完整：{0}")]
    Credentials(&'static str),
    #[error("MQTT 握手形态 {0} 不存在")]
    VariantIndex(usize),
}

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// [`MqttClient::connect_variant`] 的失败：原因 + 已完成的 WebSocket 握手摘要（101 之后才失败时才有，供 spike 记录回显）。
#[derive(Debug)]
pub struct VariantFailure {
    pub error: MqttError,
    pub handshake: Option<Handshake>,
}

impl VariantFailure {
    fn before_handshake(error: MqttError) -> Self {
        Self { error, handshake: None }
    }

    fn after_handshake(error: MqttError, handshake: Handshake) -> Self {
        Self { error, handshake: Some(handshake) }
    }
}

impl std::fmt::Display for VariantFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.handshake {
            Some(handshake) => write!(f, "{} · {}", self.error, handshake.describe()),
            None => write!(f, "{}", self.error),
        }
    }
}

/// MQTT 传输（生产 [`MqttClient`]；测试注入回环 mock）。`messaging` 只依赖这个 trait。
pub trait MqttTransport: Send + Sync {
    /// 握手 + CONNECT，返回已连接（CONNACK 0）的会话。
    fn connect<'a>(&'a self, creds: &'a MqttCredentials) -> BoxFut<'a, Result<Box<dyn MqttSession>, MqttError>>;
}

/// 已连接的 MQTT 会话：发一条文本，然后断开。
pub trait MqttSession: Send {
    /// QoS 1 PUBLISH 到 `chat` 并等待 PUBACK；[`PublishOutcome::Unknown`] 时调用方按未核验处理，绝不重发。
    fn publish_text<'a>(&'a mut self, target: &'a MqttTarget<'a>, text: &'a str) -> BoxFut<'a, PublishOutcome>;
    /// DISCONNECT + Close（尽力而为）。
    fn disconnect<'a>(&'a mut self) -> BoxFut<'a, ()>;
}

/// 生产 / 测试共用的 MQTT 客户端：端点可注入；首个可用的握手形态在进程内缓存。
#[derive(Clone)]
pub struct MqttClient {
    endpoint: WsEndpoint,
    wait: Duration,
    /// 首个拿到 CONNACK 0 的形态下标（`variants()` 顺序）。
    preferred: Arc<Mutex<Option<usize>>>,
}

impl MqttClient {
    /// 生产：`wss://ws.zhipin.com/chatws`。
    pub fn production() -> Self {
        Self::new(WsEndpoint::wss(WS_HOST, WS_PORT, WS_PATH), NET_TIMEOUT)
    }

    /// 指定端点（测试指向回环 mock）与单步等待。
    pub fn new(endpoint: WsEndpoint, wait: Duration) -> Self {
        Self { endpoint, wait, preferred: Arc::new(Mutex::new(None)) }
    }

    pub fn endpoint(&self) -> &WsEndpoint {
        &self.endpoint
    }

    /// 当前缓存的握手形态下标。
    pub fn preferred(&self) -> Option<usize> {
        *self.preferred.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 尝试顺序：缓存的形态优先，其余保持原有先后。
    fn ordered(&self, count: usize) -> Vec<usize> {
        let mut order: Vec<usize> = (0..count).collect();
        if let Some(first) = self.preferred()
            && first < count
        {
            order.retain(|i| *i != first);
            order.insert(0, first);
        }
        order
    }

    async fn connect_inner(&self, creds: &MqttCredentials) -> Result<WsSession, MqttError> {
        creds.validate()?;
        let list = variants(&creds.token, &creds.wt2);
        let order = self.ordered(list.len());
        let mut attempts = 0usize;
        for idx in order {
            attempts += 1;
            let started = Instant::now();
            match self.try_variant(creds, &list[idx]).await {
                Ok((session, _)) => {
                    tracing::info!(variant = idx, elapsed_ms = started.elapsed().as_millis() as u64, "mqtt: connected");
                    *self.preferred.lock().unwrap_or_else(PoisonError::into_inner) = Some(idx);
                    return Ok(session);
                }
                Err(e) => tracing::info!(variant = idx, elapsed_ms = started.elapsed().as_millis() as u64, error = %e, "mqtt: handshake variant failed"),
            }
        }
        Err(MqttError::AllVariantsFailed { attempts })
    }

    /// 只试 `variants()` 的第 `index` 个形态并返回握手摘要（spike 逐个报告用；生产与测试走 [`MqttTransport::connect`]）。
    /// 失败时带上已完成的握手摘要：101 之后才失败（CONNACK 被拒 / 超时）的形态也能记录回显情况。
    pub async fn connect_variant(&self, creds: &MqttCredentials, index: usize) -> Result<(WsSession, Handshake), VariantFailure> {
        creds.validate().map_err(VariantFailure::before_handshake)?;
        let list = variants(&creds.token, &creds.wt2);
        let Some(variant) = list.get(index) else { return Err(VariantFailure::before_handshake(MqttError::VariantIndex(index))) };
        self.try_variant(creds, variant).await
    }

    /// 单个握手形态：传输建连 → WebSocket 握手 → CONNECT / CONNACK。任何一步失败都带上不含秘密的原因返回。
    async fn try_variant(&self, creds: &MqttCredentials, variant: &Variant) -> Result<(WsSession, Handshake), VariantFailure> {
        let stream = self.endpoint.connect(self.wait).await.map_err(|e| VariantFailure::before_handshake(MqttError::Dial(e)))?;
        let headers = [
            ("Cookie", creds.cookie_header.clone()),
            ("Origin", WS_ORIGIN.to_owned()),
            ("User-Agent", USER_AGENT.to_owned()),
            ("Sec-WebSocket-Protocol", variant.subprotocol.clone()),
        ];
        let (mut ws, handshake) = match WsClient::open(stream, &self.endpoint.host_header(), &self.endpoint.path, &headers, self.wait).await {
            Ok(opened) => opened,
            Err(WsError::Status(Handshake { status, .. })) => return Err(VariantFailure::before_handshake(MqttError::HandshakeStatus { status })),
            Err(e) => return Err(VariantFailure::before_handshake(MqttError::Dial(e))),
        };
        tracing::debug!(handshake = %handshake.describe(), "mqtt: websocket open");
        let client_id = format!("ws-{:016x}", now_ms());
        let connack = match connect_mqtt(&mut ws, &client_id, &variant.username, &creds.wt2, self.wait).await {
            Ok(packet) => packet,
            Err(e) => {
                ws.close().await;
                return Err(VariantFailure::after_handshake(e, handshake));
            }
        };
        if connack.connack_rc() != CONNACK_ACCEPTED {
            disconnect_ws(&mut ws).await;
            return Err(VariantFailure::after_handshake(MqttError::ConnackRefused { rc: connack.connack_rc() }, handshake));
        }
        Ok((WsSession { ws, user_id: creds.user_id, packet_id: 0, wait: self.wait }, handshake))
    }
}

impl MqttTransport for MqttClient {
    fn connect<'a>(&'a self, creds: &'a MqttCredentials) -> BoxFut<'a, Result<Box<dyn MqttSession>, MqttError>> {
        Box::pin(async move { Ok(Box::new(self.connect_inner(creds).await?) as Box<dyn MqttSession>) })
    }
}

/// 生产客户端（`AppState.mqtt`）。
pub fn production_transport() -> Arc<dyn MqttTransport> {
    Arc::new(MqttClient::production())
}

/// 已连接的会话。
pub struct WsSession {
    ws: WsClient<super::ws::Stream>,
    user_id: i64,
    packet_id: u16,
    /// 等 PUBACK 的上限（生产 [`NET_TIMEOUT`]）。
    wait: Duration,
}

/// 只暴露包序号（流与 userId 不进诊断输出）。
impl std::fmt::Debug for WsSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsSession").field("packet_id", &self.packet_id).finish_non_exhaustive()
    }
}

impl MqttSession for WsSession {
    fn publish_text<'a>(&'a mut self, target: &'a MqttTarget<'a>, text: &'a str) -> BoxFut<'a, PublishOutcome> {
        Box::pin(async move {
            let timestamp_ms = now_ms();
            let message_id = message_id(self.user_id, timestamp_ms);
            let payload = encode_chat_message(self.user_id, target.uid, target.encrypt_boss_id, target.friend_source, text, timestamp_ms, message_id);
            self.packet_id = if self.packet_id == u16::MAX { 1 } else { self.packet_id + 1 };
            let packet_id = self.packet_id;
            // message_id 含 userId，负载里也有 userId：只记字节数
            tracing::info!(bytes = payload.len(), packet_id, "mqtt: PUBLISH chat");
            if self.ws.send_binary(&publish_packet(CHAT_TOPIC, &payload, packet_id)).await.is_err() {
                return PublishOutcome::Unknown;
            }
            let outcome = match await_puback(&mut self.ws, packet_id, self.wait).await {
                Ok(outcome) => outcome,
                Err(e) => {
                    tracing::warn!(packet_id, error = %e, "mqtt: publish outcome unknown");
                    PublishOutcome::Unknown
                }
            };
            match outcome {
                PublishOutcome::Acked => tracing::info!(packet_id, "mqtt: PUBACK"),
                PublishOutcome::Rejected { code } => tracing::warn!(packet_id, code, "mqtt: publish rejected by platform"),
                PublishOutcome::Unknown => tracing::warn!(packet_id, "mqtt: no PUBACK, delivery unknown"),
            }
            outcome
        })
    }

    fn disconnect<'a>(&'a mut self) -> BoxFut<'a, ()> {
        Box::pin(async move { disconnect_ws(&mut self.ws).await })
    }
}

/// 等 PUBACK：期间 PINGREQ 自动回 PINGRESP；下行 PUBLISH 若是明确的业务拒绝码则返回 `Rejected`，其它下行只跳过；
/// 超时 / 断连 / 文本帧 / 无法解析一律 `Unknown`。
async fn await_puback(ws: &mut WsClient<super::ws::Stream>, packet_id: u16, wait: Duration) -> Result<PublishOutcome, MqttError> {
    let deadline = Instant::now() + wait;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let frame = match timeout(remaining, ws.recv()).await {
            Ok(Ok(frame)) => frame,
            Ok(Err(e)) => return Err(MqttError::Transport(e.to_string())),
            Err(_) => return Ok(PublishOutcome::Unknown),
        };
        let WsFrame::Binary(bytes) = frame else { return Ok(PublishOutcome::Unknown) };
        let Some(packet) = decode_packet(&bytes) else { return Ok(PublishOutcome::Unknown) };
        match packet.kind {
            MQTT_PINGREQ => {
                if ws.send_binary(&pingresp_packet()).await.is_err() {
                    return Ok(PublishOutcome::Unknown);
                }
            }
            MQTT_PUBACK => return Ok(if packet.packet_id() == Some(packet_id) { PublishOutcome::Acked } else { PublishOutcome::Unknown }),
            MQTT_PUBLISH => {
                if let Some(Downstream::Rejected { code }) = packet.publish_payload().map(decode_downstream) {
                    return Ok(PublishOutcome::Rejected { code });
                }
            }
            other => tracing::debug!(kind = other, "mqtt: ignored downstream packet while waiting PUBACK"),
        }
    }
}

/// 发 CONNECT 并等 CONNACK（期间 PINGREQ 自动回 PINGRESP）。
async fn connect_mqtt(ws: &mut WsClient<super::ws::Stream>, client_id: &str, username: &str, password: &str, wait: Duration) -> Result<Packet, MqttError> {
    ws.send_binary(&connect_packet(client_id, username, password)).await?;
    let deadline = Instant::now() + wait;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let frame = match timeout(remaining, ws.recv()).await {
            Ok(Ok(frame)) => frame,
            Ok(Err(e)) => return Err(MqttError::Transport(e.to_string())),
            Err(_) => return Err(MqttError::Timeout("等待 CONNACK")),
        };
        let WsFrame::Binary(bytes) = frame else { return Err(MqttError::Transport("等待 CONNACK 时连接已关闭或收到文本帧".to_owned())) };
        let Some(packet) = decode_packet(&bytes) else { return Err(MqttError::Transport("收到无法解析的 MQTT 包".to_owned())) };
        match packet.kind {
            MQTT_PINGREQ => ws.send_binary(&pingresp_packet()).await?,
            MQTT_CONNACK => return Ok(packet),
            other => tracing::debug!(kind = other, "mqtt: ignored packet while waiting CONNACK"),
        }
    }
}

/// DISCONNECT 后关闭连接。
async fn disconnect_ws(ws: &mut WsClient<super::ws::Stream>) {
    let _ = ws.send_binary(&disconnect_packet()).await;
    let _ = ws.close().await;
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variants_follow_online_shape_and_skip_invalid_tokens() {
        let list = variants("tok", "abc123");
        assert_eq!(list.iter().map(|v| v.subprotocol.as_str()).collect::<Vec<_>>(), ["mqtt, abc123", "abc123", "mqtt", "mqtt"]);
        assert_eq!(list.iter().map(|v| v.username.as_str()).collect::<Vec<_>>(), ["tok|0", "tok|0", "tok|0", "tok"]);
        // wt2 不是合法 token：跳过把 wt2 写进子协议的 ① ②
        let list = variants("tok", "a b");
        assert_eq!(list.iter().map(|v| v.subprotocol.as_str()).collect::<Vec<_>>(), ["mqtt", "mqtt"]);
    }

    #[test]
    fn preferred_variant_is_tried_first_and_the_rest_keep_order() {
        let client = MqttClient::new(WsEndpoint::ws("127.0.0.1", 1, "/chatws"), NET_TIMEOUT);
        assert_eq!(client.ordered(4), [0, 1, 2, 3]);
        *client.preferred.lock().unwrap() = Some(2);
        assert_eq!(client.ordered(4), [2, 0, 1, 3]);
        assert_eq!(client.ordered(2), [0, 1], "缓存下标超出当前形态数时忽略");
        assert_eq!(client.preferred(), Some(2));
        // 克隆共享缓存
        let clone = client.clone();
        *clone.preferred.lock().unwrap() = None;
        assert_eq!(client.preferred(), None);
    }

    #[tokio::test]
    async fn credentials_are_validated_before_dialing() {
        let client = MqttClient::new(WsEndpoint::ws("127.0.0.1", 1, "/chatws"), NET_TIMEOUT);
        let base = MqttCredentials { cookie_header: "wt2=x".to_owned(), user_id: 1, token: "t".to_owned(), wt2: "w".to_owned() };
        for (creds, expected) in [
            (MqttCredentials { cookie_header: "  ".to_owned(), ..base.clone() }, "缺少 Cookie"),
            (MqttCredentials { user_id: 0, ..base.clone() }, "缺少账号 userId"),
            (MqttCredentials { token: String::new(), ..base.clone() }, "缺少账号 token"),
            (MqttCredentials { wt2: " ".to_owned(), ..base.clone() }, "缺少 wt2"),
        ] {
            let err = client.connect_inner(&creds).await.unwrap_err();
            assert!(matches!(&err, MqttError::Credentials(m) if *m == expected), "{err:?}");
        }
    }

    #[tokio::test]
    async fn unreachable_endpoint_fails_every_variant_without_hanging() {
        // 端口 1（回环无监听）：四种形态都连接失败 → AllVariantsFailed，且错误文本不含凭据
        let client = MqttClient::new(WsEndpoint::ws("127.0.0.1", 1, "/chatws"), Duration::from_millis(300));
        let creds = MqttCredentials { cookie_header: "wt2=secret-wt2".to_owned(), user_id: 1, token: "secret-token".to_owned(), wt2: "secret-wt2".to_owned() };
        let err = client.connect_inner(&creds).await.unwrap_err();
        assert!(matches!(&err, MqttError::AllVariantsFailed { attempts: 4 }), "{err:?}");
        assert!(!err.to_string().contains("secret"));
    }

    #[test]
    fn greeting_text_is_single_line_and_within_limit() {
        let text = super::super::mask::validate_outgoing(DEFAULT_GREETING_TEXT).expect("default greeting passes outgoing rules");
        assert_eq!(text, DEFAULT_GREETING_TEXT);
    }
}
