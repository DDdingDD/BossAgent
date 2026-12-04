//! 岗位域（ARCH §5.1 `jobs`）：方向采集配置；sidecar 条目的规范化（薪资 / 清洗 / `similarity_key` / 入库校验）；
//! 列表筛选 / 游标分页 / 详情（REST 与 MCP 共用，`query`）；候选状态机与候选列表（`candidates`）；Agent 评估（`assessment`）。

pub mod assessment;
pub mod candidates;
pub mod config;
pub mod normalize;
pub mod query;
