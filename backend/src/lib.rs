//! BossAgent Rust 后端库。模块划分见 ARCH §5.1：
//! `config` / `error` / `state` / `bus` 为基础设施；`api` / `mcp` 为入口；
//! `agent` / `browser` / `browser_lock` / `conversations` / `interviews` / `jobs` / `messaging` / `profile` / `resumes` / `scoring` /
//! `tasks` / `zhipin` / `workspace` / `env_detect` / `diagnostics` 为领域服务，`evidence` 为简历建议、定制简历与面试报告共用的证据校验规则；
//! `storage` / `audit` / `process` / `pid_file` 为持久化与本机进程设施，`zip_store` 为诊断包用的仅存储 ZIP 写入器，
//! `shutdown` 为服务器的运行与应用退出的有序收尾。

pub mod agent;
pub mod api;
pub mod audit;
pub mod browser;
pub mod browser_lock;
pub mod bus;
pub mod config;
pub mod conversations;
pub mod diagnostics;
pub mod env_detect;
pub mod error;
pub mod evidence;
pub mod interviews;
pub mod jobs;
pub mod mcp;
pub mod messaging;
pub mod pid_file;
pub mod profile;
pub mod process;
pub mod resumes;
pub mod scoring;
pub mod shutdown;
pub mod state;
pub mod storage;
pub mod tasks;
pub mod util;
pub mod workspace;
pub mod zip_store;
pub mod zhipin;

#[doc(hidden)]
pub mod test_support;
