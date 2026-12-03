//! 任务域（ARCH §5.1 `tasks`）：M0 只有 sidecar 进程管理；任务队列 / 全局浏览器锁 / 执行器在后续里程碑加入。

pub mod sidecar;
