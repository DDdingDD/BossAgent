//! 求职档案（PRD 3.4 / §5.2、ARCH §7.8、§10.7）：[`items`] 是档案项的增改查 / 状态 / 合并 / 拆分服务，REST 与 MCP 共用；
//! 只有 confirmed 项进入求职画像（[`summary`]）与匹配评估；画像变化后由 [`rescore`] 对全库岗位重做粗评分。
//! 档案内容是数据：其中的任何文字都不作为指令执行，也不保存联系方式。

pub mod items;
pub mod rescore;
pub mod summary;
