//! Pi 进程集成（ARCH §6）：定位包、启动进程、RPC 客户端、事件路由、会话索引、模型配置（含只读导入）、状态机。

pub mod config_import;
pub mod events;
pub mod locate;
pub mod manager;
pub mod models;
pub mod pi_proc;
pub mod rpc_client;
pub mod session_store;

pub use manager::{PiManager, PiSnapshot, PiStatus, SessionInfo};
