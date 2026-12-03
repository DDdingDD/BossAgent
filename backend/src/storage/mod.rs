//! 持久化层：连接 / 迁移与各表 repository（ARCH §5.1 `storage`）。

pub mod db;
pub mod repos;

pub use db::Db;
