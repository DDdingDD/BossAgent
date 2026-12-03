//! 任务域（ARCH §5.1 `tasks`）：sidecar 进程管理、串行任务队列、全局任务事件总线与任务日志；
//! 执行器（登录 / 采集）与全局浏览器锁在后续提交加入。

pub mod events;
pub mod logs;
pub mod queue;
pub mod sidecar;
