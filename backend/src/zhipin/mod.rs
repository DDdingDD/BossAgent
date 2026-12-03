//! BOSS 直聘平台适配层（ARCH §5.1 `zhipin`）：城市码表、筛选项元数据、HTTP 读重试；
//! HTTPS 客户端 / `getUserInfo` / `CookieJar` 在后续提交加入。

pub mod cities;
pub mod filters;
pub mod http;
