//! 浏览器域（ARCH §4.4、§5.1 `browser`）：Chrome 实例登记与 CDP 端口预检 / 遗留实例清理。
//! 全局互斥锁是独立模块 [`crate::browser_lock`]。

pub mod cdp;
pub mod instance;

pub use instance::{BrowserInstance, BrowserInstances};
