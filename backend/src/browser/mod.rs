//! 浏览器域（ARCH §4.4、§5.1 `browser`）：由本应用启动的 Chrome 实例登记；CDP 端口探测、冲突处置与
//! 遗留实例清理在后续提交加入 `cdp`。全局互斥锁是独立模块 [`crate::browser_lock`]。

pub mod instance;

pub use instance::{BrowserInstance, BrowserInstances};
