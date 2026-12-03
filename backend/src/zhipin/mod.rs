//! BOSS 直聘平台适配层（ARCH §5.1 `zhipin`）：城市码表、筛选项元数据、HTTPS 客户端与读重试、
//! `getUserInfo`、方向级 Cookie 桶（值仅内存）。

pub mod cities;
pub mod cookies;
pub mod filters;
pub mod http;
pub mod user;
