//! 各表 repository：全部是 `&Connection` 上的自由函数集合，便于在 `Db::with_conn` 闭包内组合调用。

pub mod attempts;
pub mod audit;
pub mod candidates;
pub mod conversations;
pub mod interviews;
pub mod jobs;
pub mod profile;
pub mod projects;
pub mod resumes;
pub mod sessions;
pub mod suggestions;
pub mod tailored;
pub mod settings;
pub mod tasks;
