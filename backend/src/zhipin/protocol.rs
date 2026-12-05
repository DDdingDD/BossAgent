//! MQTT 3.1.1 报文与 BOSS 聊天 Protobuf 负载的编码 / 解码（ADR-029：由 M1 末的 MQTT spike 提升为生产代码）。
//!
//! 不引入 paho / rumqttc / prost：求职者侧只用到四种上行报文（CONNECT / PUBLISH QoS 1 / PINGRESP / DISCONNECT）与
//! 三种下行报文（CONNACK / PUBACK / PINGREQ）， Protobuf 也只有一个消息。字节与 BossKit（`encode_protocol`）
//! 逐字节一致，由单元测试钉住。本模块不做任何 I/O。

/// CONNACK：连接应答，body = `[session_present, return_code]`。
pub const MQTT_CONNACK: u8 = 2;
/// PUBACK：QoS 1 发布应答，body = packet id（大端两字节）。
pub const MQTT_PUBACK: u8 = 4;
/// PUBLISH：发布（服务端下行推送也是这个类型）。
pub const MQTT_PUBLISH: u8 = 3;
/// PINGREQ：服务端心跳请求，必须回 PINGRESP。
pub const MQTT_PINGREQ: u8 = 12;
/// CONNACK 返回码 0 = 已接受。
pub const CONNACK_ACCEPTED: u8 = 0;
/// CONNECT keepalive（秒），与 BossKit 相同。
pub const KEEPALIVE_SECS: u16 = 30;
/// 聊天主题。
pub const CHAT_TOPIC: &str = "chat";

/// Protobuf varint（低 7 位一组，高位表示后续还有字节）。
pub fn varint(mut value: u64, out: &mut Vec<u8>) {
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

/// 读 varint，返回 `(值, 占用字节数)`；最多 4 字节（MQTT 剩余长度上限），不完整返回 `None`。
pub fn read_varint(bytes: &[u8]) -> Option<(u64, usize)> {
    let mut value = 0u64;
    for (i, byte) in bytes.iter().enumerate().take(4) {
        value |= u64::from(byte & 0x7F) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

/// Protobuf 用的 varint：最多 10 字节。
fn read_proto_varint(bytes: &[u8]) -> Option<(u64, usize)> {
    let mut value = 0u64;
    for (i, byte) in bytes.iter().enumerate().take(10) {
        if i == 9 && byte & 0x7F > 1 {
            return None;
        }
        value |= u64::from(byte & 0x7F) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

fn fixed_header(packet_type: u8, flags: u8, body: &[u8]) -> Vec<u8> {
    let mut packet = vec![(packet_type << 4) | flags];
    varint(body.len() as u64, &mut packet);
    packet.extend_from_slice(body);
    packet
}

/// MQTT 定长字符串：两字节大端长度 + UTF-8 字节。
fn mqtt_string(value: &str, out: &mut Vec<u8>) {
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value.as_bytes());
}

/// MQTT 3.1.1 CONNECT：clean session + 用户名 + 密码，keepalive 30 s（BossKit 同款）。
pub fn connect_packet(client_id: &str, username: &str, password: &str) -> Vec<u8> {
    let mut body = Vec::new();
    let keepalive = KEEPALIVE_SECS.to_be_bytes();
    mqtt_string("MQTT", &mut body);
    body.extend_from_slice(&[0x04, 0xC2, keepalive[0], keepalive[1]]);
    mqtt_string(client_id, &mut body);
    mqtt_string(username, &mut body);
    mqtt_string(password, &mut body);
    fixed_header(1, 0, &body)
}

/// QoS 1 PUBLISH：主题 + packet id + 负载。
pub fn publish_packet(topic: &str, payload: &[u8], packet_id: u16) -> Vec<u8> {
    let mut body = Vec::new();
    mqtt_string(topic, &mut body);
    body.extend_from_slice(&packet_id.to_be_bytes());
    body.extend_from_slice(payload);
    fixed_header(MQTT_PUBLISH, 0x02, &body)
}

/// PINGRESP：回应服务端 PINGREQ。
pub fn pingresp_packet() -> [u8; 2] {
    [0xD0, 0x00]
}

/// DISCONNECT：正常断开。
pub fn disconnect_packet() -> [u8; 2] {
    [0xE0, 0x00]
}

/// 一个完整的 MQTT 包：`kind` = 固定头高 4 位（报文类型），`flags` = 低 4 位，`body` = 剩余部分。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub kind: u8,
    pub flags: u8,
    pub body: Vec<u8>,
}

impl Packet {
    /// CONNACK 返回码 = body 第二字节（第一字节是 session present 标志；body 缺失时按 255 = 未知处理）。
    pub fn connack_rc(&self) -> u8 {
        self.body.get(1).copied().unwrap_or(u8::MAX)
    }

    /// PUBACK 的 packet id（body 不足两字节时为 `None`）。
    pub fn packet_id(&self) -> Option<u16> {
        Some(u16::from_be_bytes(self.body.get(..2)?.try_into().ok()?))
    }

    /// QoS 等级（固定头 bit 2–1）。
    pub fn qos(&self) -> u8 {
        (self.flags >> 1) & 0x03
    }

    /// PUBLISH 的负载：去掉主题与（QoS > 0 时的）packet id。
    pub fn publish_payload(&self) -> Option<&[u8]> {
        let topic_len = usize::from(u16::from_be_bytes(self.body.get(..2)?.try_into().ok()?));
        let mut pos = 2 + topic_len;
        if self.qos() > 0 {
            pos += 2;
        }
        self.body.get(pos..)
    }
}

/// 解析一个完整 MQTT 包（按固定头的剩余长度校验）；不完整或超长返回 `None`。
pub fn decode_packet(bytes: &[u8]) -> Option<Packet> {
    let (len, used) = read_varint(bytes.get(1..)?)?;
    let body = bytes.get(1 + used..)?.get(..len as usize)?;
    Some(Packet { kind: bytes[0] >> 4, flags: bytes[0] & 0x0F, body: body.to_vec() })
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

/// Protobuf `User{uid=1, name=2, source=7}`。
fn encode_user(uid: i64, name: Option<&str>, source: i64) -> Vec<u8> {
    let mut out = varint_field(1, uid as u64);
    if let Some(name) = name {
        out.extend(bytes_field(2, name.as_bytes()));
    }
    out.extend(varint_field(7, source as u64));
    out
}

/// BOSS 聊天 Protobuf 负载（BossKit `encode_protocol`）：`ChatMessage{from=1, to=2, type=3, message_id=4, timestamp=5,
/// body=6, …, message_id=11, …=20}` 包在 `Message{type=1, message=3}` 里；`body` 自身是 `MessageBody{type=1, …=1,
/// text=3}`。`message_id` 由 [`message_id`] 生成。
pub fn encode_chat_message(
    user_id: i64,
    target_uid: i64,
    target_name: &str,
    target_source: i64,
    message: &str,
    timestamp_ms: i64,
    message_id: i64,
) -> Vec<u8> {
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

/// BossKit 的 message_id：`userId + 毫秒时间戳`（会暴露 userId，绝不进日志）。
pub fn message_id(user_id: i64, timestamp_ms: i64) -> i64 {
    user_id + timestamp_ms
}

/// Protobuf 字段值：wire type 0（varint）或 2（长度前缀字节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldValue<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

/// 顺序解析一层 Protobuf 字段：`(field, value)`；遇到不认识的 wire type 或截断返回 `None`。
fn walk_fields(bytes: &[u8]) -> Option<Vec<(u32, FieldValue<'_>)>> {
    let mut fields = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let (tag, used) = read_proto_varint(&bytes[pos..])?;
        pos += used;
        let (field, wire) = ((tag >> 3) as u32, (tag & 0x07) as u8);
        match wire {
            0 => {
                let (value, used) = read_proto_varint(&bytes[pos..])?;
                pos += used;
                fields.push((field, FieldValue::Varint(value)));
            }
            2 => {
                let (len, used) = read_proto_varint(&bytes[pos..])?;
                pos += used;
                let end = pos.checked_add(usize::try_from(len).ok()?)?;
                let value = bytes.get(pos..end)?;
                pos = end;
                fields.push((field, FieldValue::Bytes(value)));
            }
            _ => return None,
        }
    }
    Some(fields)
}

fn first_bytes<'a>(fields: &[(u32, FieldValue<'a>)], field: u32) -> Option<&'a [u8]> {
    fields.iter().find_map(|(n, v)| match (*n, v) { (f, FieldValue::Bytes(b)) if f == field => Some(*b), _ => None })
}

fn first_varint(fields: &[(u32, FieldValue<'_>)], field: u32) -> Option<u64> {
    fields.iter().find_map(|(n, v)| match (*n, v) { (f, FieldValue::Varint(x)) if f == field => Some(*x), _ => None })
}

/// 从 [`encode_chat_message`] 的负载里取回纯文本（`Message.message → ChatMessage.body → MessageBody.text`）。
/// 测试与 mock 用来核对发出的文本；解析不了返回 `None`。
pub fn decode_chat_message_text(payload: &[u8]) -> Option<String> {
    let top = walk_fields(payload)?;
    let chat = walk_fields(first_bytes(&top, 3)?)?;
    let body = walk_fields(first_bytes(&chat, 6)?)?;
    let text = first_bytes(&body, 3)?;
    String::from_utf8(text.to_vec()).ok()
}

/// 服务端下行负载（PUBLISH 到 `chat` 主题）的保守解析。
///
/// 形态未经实跑验证：按 BossKit 的做法只认「顶层业务码字段（2）非 0 且没有聊天消息负载（字段 3）」为明确的业务拒绝；
/// 其它一切（聊天推送、字段缺失、无法解析）都是 [`Downstream::Unknown`]，由调用方按「无法判定」处理，绝不当作拒绝。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Downstream {
    Rejected { code: i64 },
    Unknown,
}

pub fn decode_downstream(payload: &[u8]) -> Downstream {
    let Some(fields) = walk_fields(payload) else { return Downstream::Unknown };
    if first_bytes(&fields, 3).is_some() {
        return Downstream::Unknown;
    }
    match first_varint(&fields, 2) {
        Some(code) if code != 0 && code <= i64::MAX as u64 => Downstream::Rejected { code: code as i64 },
        _ => Downstream::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一个带业务码的下行负载（`Message{type=1, code=<code>}`）。
    fn downstream(code: u64) -> Vec<u8> {
        let mut out = varint_field(1, 1);
        out.extend(varint_field(2, code));
        out
    }

    #[test]
    fn mqtt_packets_match_bosskit_bytes() {
        // CONNECT：MQTT 3.1.1 · 0xC2 · keepalive 30 · client id · username · password
        let connect = hex::encode(connect_packet("ws-0123456789abcdef", "tok|0", "wt2"));
        assert_eq!(connect, "102b00044d51545404c2001e001377732d303132333435363738396162636465660005746f6b7c300003777432");
        assert_eq!(publish_packet("chat", &[0x08, 0x01], 1), vec![0x32, 0x0A, 0x00, 0x04, b'c', b'h', b'a', b't', 0x00, 0x01, 0x08, 0x01]);
        // BossKit `src/zhipin_direct.rs` 的测试向量：encode_chat_message(1, 2, "boss", 3, "Hi", 4, 5)
        let payload = hex::encode(encode_chat_message(1, 2, "boss", 3, "Hi", 4, 5));
        assert_eq!(payload, "08011a270a0408013800120a08021204626f737338031801200528043208080110011a0248695805a00101");
        assert_eq!(pingresp_packet(), [0xD0, 0x00]);
        assert_eq!(disconnect_packet(), [0xE0, 0x00]);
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
        assert_eq!(connack.connack_rc(), CONNACK_ACCEPTED);
        let refused = decode_packet(&[0x20, 0x02, 0x00, 0x05]).expect("CONNACK");
        assert_eq!(refused.connack_rc(), 5);
        let puback = decode_packet(&[0x40, 0x02, 0x00, 0x01]).expect("PUBACK");
        assert_eq!((puback.kind, puback.packet_id()), (MQTT_PUBACK, Some(1)));
        let publish = publish_packet("chat", &[0xAB; 200], 7);
        let packet = decode_packet(&publish).expect("PUBLISH");
        assert_eq!(packet.kind, MQTT_PUBLISH);
        assert_eq!(packet.body.len(), 208);
        assert!(decode_packet(&[0x40, 0x05, 0x00, 0x01]).is_none(), "剩余长度超过实际字节数");
        assert!(decode_packet(&[0x40]).is_none(), "缺少剩余长度");
        assert!(decode_packet(&[]).is_none());
        assert_eq!(Packet { kind: MQTT_PUBACK, flags: 0, body: vec![0] }.packet_id(), None, "body 不足两字节");

        // 下行 PUBLISH：QoS 1 去掉主题与 packet id 后才是负载；QoS 0 没有 packet id
        let downstream = publish_packet("chat", &[0x08, 0x01, 0x10, 0x02], 9);
        let packet = decode_packet(&downstream).unwrap();
        assert_eq!((packet.kind, packet.qos()), (MQTT_PUBLISH, 1));
        assert_eq!(packet.publish_payload(), Some(&[0x08, 0x01, 0x10, 0x02][..]));
        let qos0 = Packet { kind: MQTT_PUBLISH, flags: 0, body: vec![0, 4, b'c', b'h', b'a', b't', 0x08, 0x01] };
        assert_eq!(qos0.publish_payload(), Some(&[0x08, 0x01][..]));
        assert_eq!(Packet { kind: MQTT_PUBLISH, flags: 2, body: vec![0, 9, b'x'] }.publish_payload(), None, "截断的主题");
    }

    #[test]
    fn chat_message_text_round_trips_through_protobuf_fields() {
        let text = "您好，我对这个职位很感兴趣，方便聊聊吗？emoji 🙌";
        let payload = encode_chat_message(42, 7, "encrypt-boss", 1, text, 1_700_000_000_000, 42 + 1_700_000_000_000);
        assert_eq!(decode_chat_message_text(&payload).as_deref(), Some(text));
        // BossKit 向量里的文本
        let bosskit = encode_chat_message(1, 2, "boss", 3, "Hi", 4, 5);
        assert_eq!(decode_chat_message_text(&bosskit).as_deref(), Some("Hi"));
        assert_eq!(decode_chat_message_text(&[0x08, 0x01]), None, "没有消息负载");
        assert_eq!(decode_chat_message_text(&[0xFF]), None, "截断的 varint");
        assert_eq!(decode_chat_message_text(&[0x0E, 0x05, 0x01]), None, "不支持的 wire type 6");
        assert_eq!(message_id(42, 1_000), 1_042);
    }

    #[test]
    fn downstream_is_rejected_only_for_an_explicit_business_code() {
        assert_eq!(decode_downstream(&downstream(7)), Downstream::Rejected { code: 7 });
        assert_eq!(decode_downstream(&downstream(37)), Downstream::Rejected { code: 37 });
        assert_eq!(decode_downstream(&downstream(0)), Downstream::Unknown, "code 0 不是拒绝");
        // 带聊天消息负载的推送（哪怕同时有非 0 码）不是拒绝
        let mut push = varint_field(1, 1);
        push.extend(varint_field(2, 3));
        push.extend(bytes_field(3, &[0x08, 0x01]));
        assert_eq!(decode_downstream(&push), Downstream::Unknown);
        // 聊天推送、垃圾字节、空负载
        assert_eq!(decode_downstream(&encode_chat_message(1, 2, "boss", 3, "Hi", 4, 5)), Downstream::Unknown);
        assert_eq!(decode_downstream(&[0xFF, 0xFF]), Downstream::Unknown);
        assert_eq!(decode_downstream(&[]), Downstream::Unknown);
    }
}
