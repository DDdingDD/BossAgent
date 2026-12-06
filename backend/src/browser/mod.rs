//! 浏览器域（ARCH §4.4、§5.1 `browser`）：Chrome 实例登记与 CDP 端口预检 / 遗留实例清理；
//! M4 页面通道：ChromeDriver 启停 [`driver`]、最小 WebDriver 客户端 [`webdriver`]、附录 D 页面脚本 [`scripts`]、
//! 页面守卫与身份探针 [`page`]、页面招呼 [`greet`] / 页面消息 [`message`] / 页面换微信 [`wechat`]、只读探针 [`probe`]、
//! 「在浏览器中查看」[`focus`]。全局互斥锁是独立模块 [`crate::browser_lock`]。

pub mod cdp;
pub mod driver;
pub mod focus;
pub mod greet;
pub mod instance;
pub mod message;
pub mod page;
pub mod probe;
pub mod scripts;
pub mod wechat;
pub mod webdriver;

pub use instance::{BrowserInstance, BrowserInstances};
