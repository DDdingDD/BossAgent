//! 任务域（ARCH §5.1 `tasks`）：sidecar 进程管理、串行任务队列、全局任务事件总线、任务日志与服务层
//!（视图 / 入队 / 停止 / 孤儿对账）；登录 / 采集执行器与全局浏览器锁在后续提交加入。

pub mod events;
pub mod logs;
pub mod queue;
pub mod service;
pub mod sidecar;
