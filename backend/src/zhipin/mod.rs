//! BOSS 直聘平台适配层（ARCH §5.1 `zhipin`）：城市码表、筛选项元数据、HTTPS 客户端与读重试、
//! `getUserInfo`、方向级 Cookie 桶（值仅内存）；M4 起加上会话读取与发送后核验（`history`：好友列表 + 聊天历史）、
//! 会话脱敏与外发校验（`mask`）、发送节流（`throttle`）、持久化熔断（`breaker`），以及 MQTT 发送通道：
//! 手写 WebSocket 客户端（`ws`）、MQTT / Protobuf 编解码（`protocol`）、握手与 QoS 1 发布（`mqtt`，ADR-029）。

pub mod breaker;
pub mod cities;
pub mod cookies;
pub mod filters;
pub mod history;
pub mod http;
pub mod mask;
pub mod mqtt;
pub mod protocol;
pub mod throttle;
pub mod user;
pub mod ws;
