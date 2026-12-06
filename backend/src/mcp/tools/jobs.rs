//! `jobs` 工具组（PRD §4.2、F-06-03、ARCH §9.4）：`search_jobs` / `get_job`（读）。
//!
//! 与 REST `GET /api/jobs`、`GET /api/jobs/:id` 共用 [`crate::jobs::query`]：同一套参数解析与同一条 SQL，
//! 对话里搜到的与界面筛出的逐条一致（AC-06-2）。页长上限 50（PRD：批量 ≤50，默认 20）；
//! `get_job` 与 REST 详情一样在查看后清零 `is_new`。方向由令牌作用域决定，外部只读 token 须显式 `project_id`。

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{RoleServer, schemars, tool, tool_router};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::jobs::query::{self, JobFilter, MCP_LIMITS};
use crate::mcp::envelope;

/// `search_jobs` 参数：键名与 REST 查询串一致，全部可选；范围与格式校验统一由 [`JobFilter::from_query`] 完成。
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct SearchJobsParams {
    /// 仅外部只读 token 可显式指定方向；方向 token 必须留空
    pub project_id: Option<i64>,
    /// 关键词：匹配标题 / 公司 / 技能（子串，最多 100 字）
    pub keyword: Option<String>,
    /// 城市名精确匹配，如 "上海"
    pub city: Option<String>,
    /// 最低月薪（K，按年薪月数折算，如 15-25K·14薪 ≈ 23.3）；面议岗位不参与薪资区间
    pub salary_min: Option<f64>,
    /// 最高月薪（K，折算同上）
    pub salary_max: Option<f64>,
    /// 经验要求标签精确匹配：在校生 / 应届生 / 经验不限 / 1年以内 / 1-3年 / 3-5年 / 5-10年 / 10年以上
    pub experience: Option<String>,
    /// 最低学历：级别 1–5（2 大专 · 3 本科 · 4 硕士 · 5 博士）或学历名称；学历不限的岗位总是满足
    pub degree: Option<DegreeParam>,
    /// 粗评分下限（1–5）
    pub score_min: Option<f64>,
    /// 只看尚未查看过的新岗位
    pub is_new: Option<bool>,
    /// 发现时间下限：本地日期或日期时间，如 "2026-12-02" 或 "2026-12-02T09:30:00+08:00"
    pub first_seen_after: Option<String>,
    /// 发现时间上限（含当天），格式同上
    pub first_seen_before: Option<String>,
    /// 岗位在线状态：open / closed / unknown
    pub live_status: Option<String>,
    /// 只看已进入候选人流程的岗位
    pub candidates_only: Option<bool>,
    /// 排序：latest（最新发现，默认）/ score（粗评分）/ salary（薪资）
    pub sort: Option<String>,
    /// 每页条数（1–50，默认 20）
    pub limit: Option<u64>,
    /// 上一页返回的 next_cursor；换排序后不要带
    pub cursor: Option<String>,
}

/// `degree` 的两种写法：级别（1–5）或学历名称。
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum DegreeParam {
    /// 最低学历级别：1 初中 / 高中 / 中专 · 2 大专 · 3 本科 · 4 硕士 · 5 博士
    Level(u8),
    /// 学历名称：大专 / 本科 / 硕士 / 博士
    Label(String),
}

/// `get_job` 参数。
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetJobParams {
    /// 仅外部只读 token 可显式指定方向；方向 token 必须留空
    #[serde(default)]
    pub project_id: Option<i64>,
    /// 岗位 id（search_jobs 返回的 items[].id）
    pub job_id: i64,
}

/// 参数 → 查询对象：只含给出的键，键名与 REST 查询串一致，交给 [`JobFilter::from_query`] 统一校验。
fn query_of(p: &SearchJobsParams) -> Value {
    let mut q = Map::new();
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(v) = value {
            q.insert(key.to_owned(), v);
        }
    };
    put("keyword", p.keyword.clone().map(Value::String));
    put("city", p.city.clone().map(Value::String));
    put("salary_min", p.salary_min.map(|n| json!(n)));
    put("salary_max", p.salary_max.map(|n| json!(n)));
    put("experience", p.experience.clone().map(Value::String));
    put(
        "degree",
        p.degree.as_ref().map(|d| match d {
            DegreeParam::Level(n) => json!(n),
            DegreeParam::Label(s) => json!(s),
        }),
    );
    put("score_min", p.score_min.map(|n| json!(n)));
    put("is_new", p.is_new.map(Value::Bool));
    put("first_seen_after", p.first_seen_after.clone().map(Value::String));
    put("first_seen_before", p.first_seen_before.clone().map(Value::String));
    put("live_status", p.live_status.clone().map(Value::String));
    put("candidates_only", p.candidates_only.map(Value::Bool));
    put("sort", p.sort.clone().map(Value::String));
    put("limit", p.limit.map(|n| json!(n)));
    put("cursor", p.cursor.clone().map(Value::String));
    Value::Object(q)
}

#[tool_router(router = jobs_router, vis = "pub")]
impl super::BossAgentMcp {
    #[tool(
        name = "search_jobs",
        description = "按条件搜索当前方向岗位库里的岗位：关键词（标题 / 公司 / 技能）、城市、月薪区间（K）、经验、最低学历、粗评分下限、仅新岗位、发现时间区间、在线状态、仅候选人；按最新发现 / 粗评分 / 薪资排序，游标分页（每页最多 50 条，默认 20）。每条带粗评分、匹配级别与理由；需要 JD 全文再调用 get_job。结果与界面岗位列表逐条一致。",
        annotations(title = "搜索岗位", read_only_hint = true)
    )]
    async fn search_jobs(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<SearchJobsParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_read(p.project_id).map_err(|e| envelope::err(&e))?;
        // 与 REST 一致：方向不存在 → 404（外部 token 可指向任意 id）
        self.state.require_project(project_id).await.map_err(|e| envelope::err(&e))?;
        let filter = JobFilter::from_query(&query_of(&p), project_id, MCP_LIMITS).map_err(|e| envelope::err(&e))?;
        envelope::ok_view(query::list(&self.state, &filter).await.map_err(|e| envelope::err(&e))?)
    }

    #[tool(
        name = "get_job",
        description = "读取单个岗位的完整记录：卡片字段、JD 全文、福利、粗评分与理由 / 置信度、Agent 评估（agent_assessment，未评估为 null），以及关联记录：候选、定制简历、模拟面试摘要（related.interviews，最新在前，至多 20 条；问答与报告用 get_interview）、HR 会话摘要（related.conversation，没有会话为 null；完整对话用 get_conversation）。查看后该岗位不再标记为新岗位。",
        annotations(title = "岗位详情", read_only_hint = true)
    )]
    async fn get_job(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<GetJobParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_read(p.project_id).map_err(|e| envelope::err(&e))?;
        self.state.require_project(project_id).await.map_err(|e| envelope::err(&e))?;
        envelope::ok_view(query::get(&self.state, p.job_id, project_id).await.map_err(|e| envelope::err(&e))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_map_to_rest_query_keys_and_skip_absent() {
        // 全部可选：空对象合法，查询对象也为空（缺省排序 / 页长由 from_query 决定）
        let p: SearchJobsParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!(query_of(&p), json!({}));

        // 键名与 REST 一致；数值保持数字、布尔保持布尔、degree 两种写法都原样传递
        let p: SearchJobsParams = serde_json::from_value(json!({
            "project_id": 3, "keyword": "Rust", "salary_min": 20, "degree": "本科", "is_new": true,
            "sort": "score", "limit": 50, "cursor": "score|4.1|9",
        }))
        .unwrap();
        // project_id 由作用域解析，不进筛选参数
        assert_eq!(
            query_of(&p),
            json!({ "keyword": "Rust", "salary_min": 20.0, "degree": "本科", "is_new": true, "sort": "score", "limit": 50, "cursor": "score|4.1|9" })
        );
        let p: SearchJobsParams = serde_json::from_value(json!({ "degree": 4, "candidates_only": false, "first_seen_after": "2026-01-02" })).unwrap();
        assert_eq!(query_of(&p), json!({ "degree": 4, "candidates_only": false, "first_seen_after": "2026-01-02" }));

        // 类型不符 → 反序列化失败（rmcp 在进工具前就回参数错误）
        assert!(serde_json::from_value::<SearchJobsParams>(json!({ "limit": "many" })).is_err());
        assert!(serde_json::from_value::<SearchJobsParams>(json!({ "degree": true })).is_err());
        // job_id 必填；project_id 可省
        assert!(serde_json::from_value::<GetJobParams>(json!({})).is_err());
        assert!(serde_json::from_value::<GetJobParams>(json!({ "job_id": 7 })).is_ok());
    }
}
