//! MQTT 发送通道对回环 mock broker 的契约（ARCH §7.11 / §7.12、ADR-029）：握手 → CONNECT / CONNACK → QoS 1 PUBLISH → PUBACK。
//! 只验证传输层：`Acked` 仅来自 packet id 一致的 PUBACK；明确业务码才是 `Rejected`；其余（延迟 / 错 id / 断连 / 挂起）一律
//! `Unknown`，绝不误判。握手形态逐个回退并在进程内缓存；所有错误文本不含 Cookie / token / wt2。

mod common;

use std::time::Duration;

use bossagent_backend::zhipin::http::USER_AGENT;
use bossagent_backend::zhipin::mqtt::{DEFAULT_GREETING_TEXT, MqttClient, MqttCredentials, MqttError, MqttSession, MqttTarget, MqttTransport, PublishOutcome, WS_ORIGIN};
use bossagent_backend::zhipin::protocol::CONNACK_ACCEPTED;
use bossagent_backend::zhipin::ws::WsEndpoint;
use common::mqtt_mock::{MqttMock, MqttScript, PublishBehavior};

/// 缺省剧本下的单步等待：PUBACK 相关用例把它缩到 300 ms，不必等生产的 10 s。
const FAST_WAIT: Duration = Duration::from_millis(300);

fn creds() -> MqttCredentials {
    MqttCredentials { cookie_header: "wt2=wt2-secret; bst=token-secret".to_owned(), user_id: 42, token: "token-secret".to_owned(), wt2: "wt2-secret".to_owned() }
}

fn target() -> MqttTarget<'static> {
    MqttTarget { uid: 1001, encrypt_boss_id: "enc-boss-1", friend_source: 1 }
}

async fn connect(mock: &MqttMock, wait: Duration) -> Box<dyn MqttSession> {
    mock.client(wait).connect(&creds()).await.expect("mqtt connect")
}

#[tokio::test]
async fn publish_is_acked_only_by_a_matching_puback_and_disconnects_cleanly() {
    let mock = MqttMock::start(MqttScript::default()).await;
    let mut session = connect(&mock, FAST_WAIT).await;
    assert_eq!(session.publish_text(&target(), DEFAULT_GREETING_TEXT).await, PublishOutcome::Acked);
    session.disconnect().await;

    let records = mock.wait_for(|r| r.connections[0].disconnected).await;
    let connection = &records.connections[0];
    // 握手：BossKit 求职者侧线上形态 ①，子协议里的 wt2 与 Cookie 都原样带上（只在测试记录里可见）
    assert_eq!(connection.subprotocol.as_deref(), Some("mqtt, wt2-secret"));
    assert_eq!(connection.cookie.as_deref(), Some("wt2=wt2-secret; bst=token-secret"));
    assert_eq!(connection.origin.as_deref(), Some(WS_ORIGIN));
    assert_eq!(connection.user_agent.as_deref(), Some(USER_AGENT));
    // CONNECT：clientId 形如 ws-<hex>，用户名 <token>|0，密码 wt2，CONNACK 0
    assert!(connection.client_id.as_deref().is_some_and(|id| id.starts_with("ws-") && id.len() > 8), "{connection:?}");
    assert_eq!((connection.username.as_deref(), connection.password.as_deref()), (Some("token-secret|0"), Some("wt2-secret")));
    assert_eq!(connection.connack_rc, Some(CONNACK_ACCEPTED));
    // PUBLISH：主题 chat、QoS 1、负载是 Protobuf 聊天消息，文本原样
    assert_eq!(records.publishes.len(), 1);
    assert_eq!((records.publishes[0].topic.as_str(), records.publishes[0].qos), ("chat", 1));
    assert_eq!(records.publishes[0].text.as_deref(), Some(DEFAULT_GREETING_TEXT));
}

#[tokio::test]
async fn connack_refusal_falls_through_to_the_next_variant_and_caches_the_working_one() {
    let mock = MqttMock::start(MqttScript { connack_rc: vec![5, 0], ..MqttScript::default() }).await;
    let client = mock.client(FAST_WAIT);
    let _ = client.connect(&creds()).await.expect("second variant accepted");
    assert_eq!(client.preferred(), Some(1), "① 被拒（rc 5），② 拿到 CONNACK 0");
    let records = mock.records();
    assert_eq!(records.connections.iter().map(|c| c.subprotocol.as_deref()).collect::<Vec<_>>(), [Some("mqtt, wt2-secret"), Some("wt2-secret")]);
    assert_eq!(records.connections.iter().map(|c| c.connack_rc).collect::<Vec<_>>(), [Some(5), Some(0)]);

    // 再次建连：先试缓存的 ②，一次成功；克隆共享缓存
    let _ = client.clone().connect(&creds()).await.expect("cached variant first");
    let records = mock.records();
    assert_eq!(records.connections.len(), 3);
    assert_eq!(records.connections[2].subprotocol.as_deref(), Some("wt2-secret"));
    assert_eq!(records.connections[2].connack_rc, Some(0));
}

#[tokio::test]
async fn server_pingreq_is_answered_before_connack_and_while_waiting_puback() {
    let mock = MqttMock::start(MqttScript { pingreq_before_connack: true, on_publish: vec![PublishBehavior::PingreqThenAck], ..MqttScript::default() }).await;
    let mut session = connect(&mock, FAST_WAIT).await;
    assert_eq!(session.publish_text(&target(), "您好").await, PublishOutcome::Acked);
    session.disconnect().await;
    let records = mock.wait_for(|r| r.connections[0].disconnected).await;
    assert_eq!(records.pingresps, 2, "建连时与等 PUBACK 时各回一次 PINGRESP");
}

#[tokio::test]
async fn explicit_business_code_in_downstream_publish_is_the_only_rejected_outcome() {
    let mock = MqttMock::start(MqttScript { on_publish: vec![PublishBehavior::RejectDownstream(7)], ..MqttScript::default() }).await;
    let mut session = connect(&mock, FAST_WAIT).await;
    assert_eq!(session.publish_text(&target(), "您好").await, PublishOutcome::Rejected { code: 7 });
    session.disconnect().await;
    assert_eq!(mock.records().publishes.len(), 1);
}

#[tokio::test]
async fn missing_delayed_or_mismatched_puback_is_unknown_never_rejected() {
    let mock = MqttMock::start(MqttScript {
        on_publish: vec![
            PublishBehavior::AckAfterDelay(Duration::from_millis(900)),
            PublishBehavior::AckWrongId,
            PublishBehavior::Hang,
            PublishBehavior::DropThenClose,
        ],
        ..MqttScript::default()
    })
    .await;
    for expected_connections in 1..=4 {
        let mut session = connect(&mock, FAST_WAIT).await;
        assert_eq!(session.publish_text(&target(), "您好").await, PublishOutcome::Unknown, "第 {expected_connections} 次发布");
        session.disconnect().await;
        // 挂起的那条连接：客户端断开后 mock 才结束；等记录追上再继续
        let connections = mock.wait_for(move |r| r.publishes.len() == expected_connections).await.connections.len();
        assert_eq!(connections, expected_connections);
    }
    // 延迟的 PUBACK 在客户端放弃后到达：客户端已不再等待，不得改写任何结果（这里只断言记录数）
    assert_eq!(mock.records().publishes.len(), 4);
}

#[tokio::test]
async fn every_variant_failing_reports_attempt_count_without_secrets() {
    // rc 4 = 用户名或密码错误：四种形态全部被拒
    let refused = MqttMock::start(MqttScript { connack_rc: vec![4], ..MqttScript::default() }).await;
    let client = refused.client(FAST_WAIT);
    let err = client.connect(&creds()).await.err().expect("all variants refused");
    assert!(matches!(&err, MqttError::AllVariantsFailed { attempts: 4 }), "{err}");
    assert_eq!(refused.records().connections.len(), 4);
    assert!(!err.to_string().contains("secret"), "错误文本不得含凭据：{err}");
    assert_eq!(client.preferred(), None);

    // CONNACK 迟迟不来：每个形态等到上限即放弃，同样不挂起
    let slow = MqttMock::start(MqttScript { connack_delay: Duration::from_millis(900), ..MqttScript::default() }).await;
    let client = slow.client(Duration::from_millis(200));
    let err = client.connect(&creds()).await.err().expect("connack never arrives in time");
    assert!(matches!(&err, MqttError::AllVariantsFailed { attempts: 4 }), "{err}");
    assert!(!err.to_string().contains("secret"));
}

#[tokio::test]
async fn connect_variant_reports_the_handshake_even_when_connack_is_refused() {
    // spike 逐个形态报告用：① 101（回显子协议）后 CONNACK rc 4 → 失败里仍带握手摘要；② 不回显、rc 0 → 成功并返回摘要
    let mock = MqttMock::start(MqttScript { connack_rc: vec![4, 0], subprotocol_echo: Some("mqtt, wt2-secret".to_owned()), ..MqttScript::default() }).await;
    let client = mock.client(FAST_WAIT);
    let Err(failure) = client.connect_variant(&creds(), 0).await else { panic!("rc 4 must be refused") };
    assert!(matches!(failure.error, MqttError::ConnackRefused { rc: 4 }), "{failure}");
    let text = failure.to_string();
    assert!(text.contains("（rc 4） · 响应头") && text.contains("回显子协议 m***"), "失败文本带握手摘要（子协议只打掩码）：{text}");
    assert!(!text.contains("wt2-secret"), "{text}");
    let handshake = failure.handshake.expect("101 already completed");
    assert_eq!((handshake.status, handshake.subprotocol.as_deref()), (101, Some("mqtt, wt2-secret")));
    assert_eq!(client.preferred(), None, "逐个报告不写缓存");

    let (mut session, handshake) = client.connect_variant(&creds(), 1).await.expect("rc 0 accepted");
    assert_eq!(handshake.subprotocol.as_deref(), Some("mqtt, wt2-secret"));
    session.disconnect().await;
    let records = mock.wait_for(|r| r.connections.len() == 2 && r.connections.iter().all(|c| c.disconnected)).await;
    assert_eq!(records.connections.iter().map(|c| c.connack_rc).collect::<Vec<_>>(), [Some(4), Some(0)]);
    assert!(records.connections.iter().all(|c| c.disconnected), "被拒的连接也先发 DISCONNECT 再关闭");
}

#[tokio::test]
async fn endpoint_defaults_to_the_production_wss_server() {
    let client = MqttClient::production();
    assert_eq!(client.endpoint(), &WsEndpoint::wss("ws.zhipin.com", 443, "/chatws"));
    assert_eq!(client.endpoint().host_header(), "ws.zhipin.com");
    assert!(client.endpoint().secure);
}
