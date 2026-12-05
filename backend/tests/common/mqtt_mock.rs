//! 回环 MQTT-over-WebSocket mock broker：生产 [`MqttClient`] 在测试里只连这里，绝不连 `ws.zhipin.com`。
//! 按脚本决定每次建连的 CONNACK 返回码、是否回显子协议、收到 PUBLISH 后的行为，并记录握手头、CONNECT 字段与
//! PUBLISH 负载供断言。`MqttScript` 可在运行中改写（同一连接内的后续报文即生效）。
#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bossagent_backend::zhipin::mqtt::MqttClient;
use bossagent_backend::zhipin::protocol::{CHAT_TOPIC, MQTT_PUBLISH, Packet, decode_chat_message_text, decode_packet, varint};
use bossagent_backend::zhipin::ws::WsEndpoint;
use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::http::{Request, Response};
use tokio_tungstenite::tungstenite::Message;

const MQTT_CONNECT: u8 = 1;
const MQTT_PINGRESP: u8 = 13;
const MQTT_DISCONNECT: u8 = 14;

/// 收到一条 PUBLISH 后的行为（按次序消费，用完后重复最后一项）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishBehavior {
    /// 立即回同 packet id 的 PUBACK。
    Ack,
    /// 延迟后回 PUBACK（客户端等待上限更短时判 `Unknown`）。
    AckAfterDelay(Duration),
    /// 回错误 packet id 的 PUBACK（客户端必须判 `Unknown`）。
    AckWrongId,
    /// 先发 PINGREQ 再回 PUBACK（客户端必须先回 PINGRESP）。
    PingreqThenAck,
    /// 下行 PUBLISH 带明确业务拒绝码（BossKit 形态：字段 1 = 1，字段 2 = code），不回 PUBACK。
    RejectDownstream(i64),
    /// 不回 PUBACK，直接关闭 WebSocket。
    DropThenClose,
    /// 什么都不做（保持连接）。
    Hang,
}

/// mock 的剧本。
#[derive(Debug, Clone)]
pub struct MqttScript {
    /// 第 n 次建连的 CONNACK 返回码（超出取最后一项）；非 0 即拒绝。
    pub connack_rc: Vec<u8>,
    /// 回显的 `Sec-WebSocket-Protocol`；`None` 不回显（客户端不得依赖回显）。
    pub subprotocol_echo: Option<String>,
    /// 收到 CONNECT 后、回 CONNACK 前的延迟。
    pub connack_delay: Duration,
    /// 回 CONNACK 前先发 PINGREQ（客户端必须回 PINGRESP 才能继续）。
    pub pingreq_before_connack: bool,
    /// 收到 PUBLISH 后的行为。
    pub on_publish: Vec<PublishBehavior>,
}

impl Default for MqttScript {
    fn default() -> Self {
        Self {
            connack_rc: vec![0],
            subprotocol_echo: None,
            connack_delay: Duration::ZERO,
            pingreq_before_connack: false,
            on_publish: vec![PublishBehavior::Ack],
        }
    }
}

/// 一次建连的记录：握手请求头 + CONNECT 字段 + mock 回的 CONNACK 返回码。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectionRecord {
    pub subprotocol: Option<String>,
    pub cookie: Option<String>,
    pub origin: Option<String>,
    pub user_agent: Option<String>,
    /// MQTT CONNECT 的 clientId / username / password（password 即 wt2）。
    pub client_id: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub connack_rc: Option<u8>,
    /// 连接关闭前是否收到 DISCONNECT。
    pub disconnected: bool,
}

/// 一条 PUBLISH 的记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishRecord {
    pub topic: String,
    pub packet_id: u16,
    pub qos: u8,
    /// 负载里的聊天文本（Protobuf 解不出为 `None`）。
    pub text: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Records {
    /// 每次建连一项（握手完成即入列，之后原地补全）。
    pub connections: Vec<ConnectionRecord>,
    pub publishes: Vec<PublishRecord>,
    /// 收到的 PINGRESP 数。
    pub pingresps: usize,
}

#[derive(Default)]
struct Shared {
    script: Mutex<MqttScript>,
    records: Mutex<Records>,
}

/// 运行中的 mock broker。
pub struct MqttMock {
    endpoint: WsEndpoint,
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl MqttMock {
    pub async fn start(script: MqttScript) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mqtt mock");
        let endpoint = WsEndpoint::ws("127.0.0.1", listener.local_addr().unwrap().port(), "/chatws");
        let shared = Arc::new(Shared { script: Mutex::new(script), records: Mutex::new(Records::default()) });
        let state = shared.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { break };
                let state = state.clone();
                tokio::spawn(async move { serve(stream, state).await });
            }
        });
        Self { endpoint, shared, task }
    }

    pub fn endpoint(&self) -> WsEndpoint {
        self.endpoint.clone()
    }

    /// 指向本 mock 的生产客户端（单步等待可缩短）。
    pub fn client(&self, wait: Duration) -> MqttClient {
        MqttClient::new(self.endpoint.clone(), wait)
    }

    /// 改写剧本（对之后的报文生效）。
    pub fn set_script(&self, f: impl FnOnce(&mut MqttScript)) {
        f(&mut self.shared.script.lock().unwrap());
    }

    pub fn records(&self) -> Records {
        self.shared.records.lock().unwrap().clone()
    }

    /// 等到记录满足条件（3 s 超时），返回快照。
    pub async fn wait_for(&self, ready: impl Fn(&Records) -> bool) -> Records {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let records = self.records();
            if ready(&records) {
                return records;
            }
            assert!(tokio::time::Instant::now() < deadline, "等待 mock 记录超时：{records:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

impl Drop for MqttMock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn pick<T>(items: &[T], index: usize) -> &T {
    items.get(index).or_else(|| items.last()).expect("剧本至少一项")
}

async fn serve(stream: TcpStream, state: Arc<Shared>) {
    // 握手回调里登记记录并记下它的下标（并发建连时 len-1 不可靠）
    let slot: Arc<Mutex<Option<usize>>> = Arc::default();
    let handshake = {
        let slot = slot.clone();
        let state = state.clone();
        tokio_tungstenite::accept_hdr_async(stream, move |req: &Request<()>, mut resp: Response<()>| {
            let script = state.script.lock().unwrap().clone();
            let mut record = ConnectionRecord::default();
            for name in ["sec-websocket-protocol", "cookie", "origin", "user-agent"] {
                let value = req.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
                match name {
                    "sec-websocket-protocol" => record.subprotocol = value,
                    "cookie" => record.cookie = value,
                    "origin" => record.origin = value,
                    _ => record.user_agent = value,
                }
            }
            let mut records = state.records.lock().unwrap();
            *slot.lock().unwrap() = Some(records.connections.len());
            records.connections.push(record);
            if let Some(echo) = script.subprotocol_echo {
                resp.headers_mut().insert("Sec-WebSocket-Protocol", echo.parse().expect("合法的子协议值"));
            }
            Ok(resp)
        })
        .await
    };
    let Ok(mut ws) = handshake else { return };
    let index = slot.lock().unwrap().expect("握手回调已登记");
    loop {
        let frame = match ws.next().await {
            Some(Ok(Message::Binary(bytes))) => bytes,
            Some(Ok(Message::Close(_))) | None => break,
            Some(Ok(_)) => continue,
            Some(Err(_)) => break,
        };
        let Some(packet) = decode_packet(&frame) else { continue };
        let script = state.script.lock().unwrap().clone();
        match packet.kind {
            MQTT_CONNECT => {
                let (client_id, username, password) = parse_connect(&packet.body);
                let rc = *pick(&script.connack_rc, index);
                {
                    let mut records = state.records.lock().unwrap();
                    let record = &mut records.connections[index];
                    (record.client_id, record.username, record.password, record.connack_rc) = (client_id, username, password, Some(rc));
                }
                if script.pingreq_before_connack && ws.send(Message::Binary(vec![0xC0, 0x00].into())).await.is_err() {
                    break;
                }
                if !script.connack_delay.is_zero() {
                    tokio::time::sleep(script.connack_delay).await;
                }
                if ws.send(Message::Binary(vec![0x20, 0x02, 0x00, rc].into())).await.is_err() {
                    break;
                }
            }
            MQTT_PINGRESP => state.records.lock().unwrap().pingresps += 1,
            MQTT_PUBLISH => {
                let record = parse_publish(&packet);
                // 行为按全局发布次序消费（跨连接也连续）
                let behavior = {
                    let mut records = state.records.lock().unwrap();
                    let behavior = pick(&script.on_publish, records.publishes.len()).clone();
                    records.publishes.push(record.clone());
                    behavior
                };
                match behavior {
                    PublishBehavior::Ack => {
                        if ws.send(Message::Binary(puback(record.packet_id).into())).await.is_err() {
                            break;
                        }
                    }
                    PublishBehavior::AckAfterDelay(delay) => {
                        tokio::time::sleep(delay).await;
                        if ws.send(Message::Binary(puback(record.packet_id).into())).await.is_err() {
                            break;
                        }
                    }
                    PublishBehavior::AckWrongId => {
                        if ws.send(Message::Binary(puback(record.packet_id.wrapping_add(1)).into())).await.is_err() {
                            break;
                        }
                    }
                    PublishBehavior::PingreqThenAck => {
                        let failed = ws.send(Message::Binary(vec![0xC0, 0x00].into())).await.is_err();
                        if failed || ws.send(Message::Binary(puback(record.packet_id).into())).await.is_err() {
                            break;
                        }
                    }
                    PublishBehavior::RejectDownstream(code) => {
                        let mut payload = varint_field(1, 1);
                        payload.extend(varint_field(2, code as u64));
                        if ws.send(Message::Binary(downstream(CHAT_TOPIC, &payload).into())).await.is_err() {
                            break;
                        }
                    }
                    PublishBehavior::DropThenClose => {
                        let _ = ws.close(None).await;
                        break;
                    }
                    PublishBehavior::Hang => {}
                }
            }
            MQTT_DISCONNECT => {
                state.records.lock().unwrap().connections[index].disconnected = true;
                break;
            }
            _ => {}
        }
    }
}

fn puback(packet_id: u16) -> Vec<u8> {
    let [hi, lo] = packet_id.to_be_bytes();
    vec![0x40, 0x02, hi, lo]
}

/// 服务端下行 PUBLISH（QoS 0，无 packet id）。
fn downstream(topic: &str, payload: &[u8]) -> Vec<u8> {
    let mut body = (topic.len() as u16).to_be_bytes().to_vec();
    body.extend_from_slice(topic.as_bytes());
    body.extend_from_slice(payload);
    let mut packet = vec![0x30];
    varint(body.len() as u64, &mut packet);
    packet.extend(body);
    packet
}

fn varint_field(field: u32, value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    varint(u64::from(field) << 3, &mut out);
    varint(value, &mut out);
    out
}

/// MQTT 定长字符串；返回 `(值, 剩余)`。
fn take_string(body: &[u8]) -> Option<(&str, &[u8])> {
    let len = usize::from(u16::from_be_bytes(body.get(..2)?.try_into().ok()?));
    let value = std::str::from_utf8(body.get(2..2 + len)?).ok()?;
    Some((value, &body[2 + len..]))
}

/// CONNECT 的 `clientId` / `username` / `password`（标志位按 BossKit：用户名 + 密码都有）。
fn parse_connect(body: &[u8]) -> (Option<String>, Option<String>, Option<String>) {
    let Some((_, rest)) = take_string(body) else { return (None, None, None) };
    let rest = &rest[4..]; // 协议级别 + 连接标志 + keepalive
    let Some((client_id, rest)) = take_string(rest) else { return (None, None, None) };
    let Some((username, rest)) = take_string(rest) else { return (Some(client_id.to_owned()), None, None) };
    let Some((password, _)) = take_string(rest) else { return (Some(client_id.to_owned()), Some(username.to_owned()), None) };
    (Some(client_id.to_owned()), Some(username.to_owned()), Some(password.to_owned()))
}

fn parse_publish(packet: &Packet) -> PublishRecord {
    let (topic, rest) = take_string(&packet.body).unwrap_or(("", packet.body.as_slice()));
    let (packet_id, rest) = if packet.qos() > 0 {
        let id = u16::from_be_bytes(rest.get(..2).and_then(|b| b.try_into().ok()).unwrap_or([0, 0]));
        (id, &rest[2..])
    } else {
        (0, rest)
    };
    PublishRecord { topic: topic.to_owned(), packet_id, qos: packet.qos(), text: decode_chat_message_text(rest) }
}
