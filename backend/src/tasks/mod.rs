//! 任务域（ARCH §5.1 `tasks`）：sidecar 进程管理、串行任务队列、全局任务事件总线、任务日志与服务层
//!（视图 / 入队 / 停止 / 孤儿对账 / 任务体共用的事件循环与收尾）；登录执行器在 `login`，采集执行器与入库在 `collection`。
//! 任务持有的全局浏览器锁见 `crate::browser_lock`，Chrome 实例登记见 `crate::browser`。

pub mod collection;
pub mod events;
pub mod logs;
pub mod login;
pub mod queue;
pub mod service;
pub mod sidecar;
