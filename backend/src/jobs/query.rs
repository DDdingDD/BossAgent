//! 岗位查询（ARCH §9.2「岗位」、PRD F-02-06 / AC-06-1 / AC-06-2）：REST `GET /api/jobs` 与 MCP `search_jobs`
//! 共用 [`JobFilter`]——同一套参数解析、同一条 SQL，保证「对话搜索与界面筛选结果一致」。
//! 单表查询 + 游标分页：游标是不透明的「排序 · 排序键 · id」三元组；排序键为空的行（无评分 / 面议 / 无时间）
//! 在各排序下都排在最后，翻过最后一个有值行时一并带出，游标落到该段后按 `IS NULL AND id < ?` 续翻。

use serde::Serialize;
use serde_json::Value;

use crate::api::rest::query_u64;
use crate::conversations::{self, ConversationSummary};
use crate::error::AppError;
use crate::interviews::{self, InterviewSummary};
use crate::jobs::assessment::AgentAssessment;
use crate::jobs::normalize::edu_level;
use crate::resumes::tailored::{self, TailoredSummary};
use crate::state::AppState;
use crate::storage::repos::jobs::{JobRepo, JobRow};
use crate::util::iso_at;
use crate::zhipin::cookies::parse_iso;

/// 分页 `(上限, 缺省页长)`：REST 供界面，MCP 供对话（PRD：批量 ≤50）。
pub const REST_LIMITS: (u64, u64) = (200, 50);
pub const MCP_LIMITS: (u64, u64) = (50, 20);

pub const KEYWORD_MAX_CHARS: usize = 100;
const CITY_MAX_CHARS: usize = 20;
const EXPERIENCE_MAX_CHARS: usize = 20;
const SALARY_MAX_K: f64 = 10_000.0;
const LIVE_STATUSES: [&str; 3] = ["open", "closed", "unknown"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum JobSort {
    /// 最新发现：`first_seen_at DESC, id DESC`。
    #[default]
    Latest,
    /// 粗评分降序：`coarse_score DESC, id DESC`。
    Score,
    /// 薪资降序：`salary_avg DESC, id DESC`。
    Salary,
}

impl JobSort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Latest => "latest",
            Self::Score => "score",
            Self::Salary => "salary",
        }
    }

    /// 排序键列（`DESC` 时空值自然排到最后）。
    pub(crate) fn key_column(self) -> &'static str {
        match self {
            Self::Latest => "jobs.first_seen_at",
            Self::Score => "jobs.coarse_score",
            Self::Salary => "jobs.salary_avg",
        }
    }
}

/// 游标里的排序键：文本时间或数值。
#[derive(Debug, Clone, PartialEq)]
pub enum CursorKey {
    Text(String),
    Num(f64),
}

/// 上一页最后一行的位置：排序键 + id。`key == None` 表示已进入「排序键为空」的尾段。
#[derive(Debug, Clone, PartialEq)]
pub struct Cursor {
    pub key: Option<CursorKey>,
    pub id: i64,
}

/// 列表筛选条件；[`JobFilter::from_query`] 之后的字段都已校验、可直接拼 SQL。
#[derive(Debug, Clone, PartialEq)]
pub struct JobFilter {
    pub project_id: i64,
    /// 标题 / 公司 / 技能的 `LIKE` 子串。
    pub keyword: Option<String>,
    /// 城市名精确匹配。
    pub city: Option<String>,
    pub salary_min_k: Option<f64>,
    pub salary_max_k: Option<f64>,
    /// BOSS 经验标签精确匹配（如「3-5年」）。
    pub experience: Option<String>,
    /// 最低学历级别（[`edu_level`] 1–5）；学历不限的岗位视为满足任何最低要求。
    pub degree_min: Option<u8>,
    pub score_min: Option<f64>,
    pub only_new: bool,
    /// `first_seen_at` 区间；两端都已归一为本地偏移的 RFC 3339（与 [`crate::util::now_iso`] 同形），可直接按文本比较。
    pub first_seen_after: Option<String>,
    pub first_seen_before: Option<String>,
    /// `open` / `closed` / `unknown`。
    pub live_status: Option<String>,
    pub candidates_only: bool,
    pub sort: JobSort,
    pub limit: usize,
    pub cursor: Option<Cursor>,
}

impl JobFilter {
    /// 从查询参数 / 工具参数解析；`limits = (上限, 缺省页长)`。未知键忽略，非法值 → 400 `VALIDATION`。
    /// 同一参数的 REST / MCP 两种拼法都接受：`salary_min` / `salary_min_k`、`is_new` / `only_new`。
    pub fn from_query(q: &Value, project_id: i64, limits: (u64, u64)) -> Result<Self, AppError> {
        let salary_min_k = number(q, &["salary_min", "salary_min_k"], 0.0, SALARY_MAX_K)?;
        let salary_max_k = number(q, &["salary_max", "salary_max_k"], 0.0, SALARY_MAX_K)?;
        if let (Some(min), Some(max)) = (salary_min_k, salary_max_k)
            && min > max
        {
            return Err(AppError::validation("salary_min 不得大于 salary_max"));
        }
        let sort = parse_sort(q.get("sort"))?;
        Ok(Self {
            project_id,
            keyword: text(q, &["keyword"], KEYWORD_MAX_CHARS)?,
            city: text(q, &["city"], CITY_MAX_CHARS)?,
            salary_min_k,
            salary_max_k,
            experience: text(q, &["experience"], EXPERIENCE_MAX_CHARS)?,
            degree_min: degree_min(q)?,
            score_min: number(q, &["score_min"], 0.0, 5.0)?,
            only_new: flag(param(q, &["is_new", "only_new"])),
            first_seen_after: time_bound(q, "first_seen_after")?,
            first_seen_before: time_bound(q, "first_seen_before")?,
            live_status: match param(q, &["live_status"]) {
                None => None,
                Some(v) => {
                    let s = v.as_str().map(str::trim).filter(|s| LIVE_STATUSES.contains(s)).ok_or_else(|| AppError::validation("live_status 必须是 open / closed / unknown"))?;
                    Some(s.to_owned())
                }
            },
            candidates_only: flag(param(q, &["candidates_only"])),
            sort,
            limit: limit(q.get("limit"), limits)?,
            cursor: parse_cursor(q.get("cursor"), sort)?,
        })
    }
}

/// 第一个出现且非 null 的参数值。
pub(crate) fn param<'a>(q: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().filter_map(|k| q.get(k)).find(|v| !v.is_null())
}

/// 可选文本参数：去首尾空白，空串视为未给；超长 → 400。
fn text(q: &Value, keys: &[&str], max_chars: usize) -> Result<Option<String>, AppError> {
    let Some(v) = param(q, keys) else {
        return Ok(None);
    };
    let s = v.as_str().map(str::trim).ok_or_else(|| AppError::validation(format!("{} 必须是字符串", keys[0])))?;
    if s.is_empty() {
        return Ok(None);
    }
    if s.chars().count() > max_chars {
        return Err(AppError::validation(format!("{} 最多 {max_chars} 字", keys[0])));
    }
    Ok(Some(s.to_owned()))
}

/// 可选数值参数（数字或数字串），须落在 `[lo, hi]`。
fn number(q: &Value, keys: &[&str], lo: f64, hi: f64) -> Result<Option<f64>, AppError> {
    let Some(v) = param(q, keys) else {
        return Ok(None);
    };
    let n = match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|n| n.is_finite() && (lo..=hi).contains(n))
    .ok_or_else(|| AppError::validation(format!("{} 必须是 {lo}–{hi} 的数字", keys[0])))?;
    Ok(Some(n))
}

/// 布尔参数：`1` / `true` 为真，其余为假。
fn flag(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64() == Some(1),
        Some(Value::String(s)) => matches!(s.trim(), "1" | "true"),
        _ => false,
    }
}

/// 页长：缺省 `default`，范围 `1..=max`。
pub(crate) fn limit(v: Option<&Value>, (max, default): (u64, u64)) -> Result<usize, AppError> {
    match v {
        None | Some(Value::Null) => Ok(default as usize),
        Some(raw) => query_u64(raw)
            .filter(|n| (1..=max).contains(n))
            .map(|n| n as usize)
            .ok_or_else(|| AppError::validation(format!("limit 必须是 1–{max} 的整数"))),
    }
}

/// 时间参数 → 本地偏移 RFC 3339（与库内 `first_seen_at` 同形，文本比较即时间比较）；接受日期、日期时间与带偏移三种写法。
fn time_bound(q: &Value, key: &str) -> Result<Option<String>, AppError> {
    let Some(v) = param(q, &[key]) else {
        return Ok(None);
    };
    let parsed = v.as_str().and_then(parse_iso).ok_or_else(|| AppError::validation(format!("{key} 不是合法时间（示例 2026-12-02 或 2026-12-02T09:30:00+08:00）")))?;
    Ok(Some(iso_at(parsed)))
}

/// `degree`：数字 1–5 直接作最低级别；学历名称经 [`edu_level`] 折算，「不限」/ 0 / 空表示不过滤。
fn degree_min(q: &Value) -> Result<Option<u8>, AppError> {
    let Some(v) = param(q, &["degree"]) else {
        return Ok(None);
    };
    let label = match v {
        Value::Number(n) => {
            let level = n.as_u64().filter(|l| *l <= 5).ok_or_else(|| AppError::validation("degree 必须是 0–5 的级别或学历名称"))?;
            return Ok((level != 0).then_some(level as u8));
        }
        Value::String(s) => s.trim().to_owned(),
        _ => return Err(AppError::validation("degree 必须是 0–5 的级别或学历名称")),
    };
    if label.is_empty() || label.contains("不限") {
        return Ok(None);
    }
    let level = if label.chars().all(|c| c.is_ascii_digit()) {
        label.parse::<u8>().ok().filter(|l| *l <= 5)
    } else {
        match edu_level(&label) {
            0 => None,
            level => Some(level),
        }
    }
    .ok_or_else(|| AppError::validation(format!("degree 无法识别：{label}（可用 大专 / 本科 / 硕士 / 博士 或 0–5）")))?;
    Ok((level != 0).then_some(level))
}

fn parse_sort(v: Option<&Value>) -> Result<JobSort, AppError> {
    match v {
        None | Some(Value::Null) => Ok(JobSort::default()),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "latest" => Ok(JobSort::Latest),
            "score" => Ok(JobSort::Score),
            "salary" => Ok(JobSort::Salary),
            _ => Err(AppError::validation("sort 必须是 latest / score / salary")),
        },
        Some(_) => Err(AppError::validation("sort 必须是 latest / score / salary")),
    }
}

/// 游标文本 `<sort>|<key>|<id>`：`sort` 必须与本次请求一致（换排序必须从头翻）；`key` 空串表示尾段。
fn parse_cursor(v: Option<&Value>, sort: JobSort) -> Result<Option<Cursor>, AppError> {
    let Some(v) = v else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    let s = v.as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(invalid_cursor)?;
    let bad = || AppError::validation("cursor 无效，请不带 cursor 重新查询");
    let (cursor_sort, rest) = s.split_once('|').ok_or_else(bad)?;
    if cursor_sort != sort.as_str() {
        return Err(AppError::validation("cursor 与 sort 不匹配，换排序请不带 cursor 重新查询"));
    }
    let (key, id) = rest.split_once('|').ok_or_else(bad)?;
    let id: i64 = id.parse().ok().filter(|id| *id > 0).ok_or_else(bad)?;
    let key = if key.is_empty() {
        None
    } else {
        Some(match sort {
            JobSort::Latest => CursorKey::Text(key.to_owned()),
            JobSort::Score | JobSort::Salary => CursorKey::Num(key.parse().map_err(|_| bad())?),
        })
    };
    Ok(Some(Cursor { key, id }))
}

fn invalid_cursor() -> AppError {
    AppError::validation("cursor 必须是非空字符串")
}

fn encode_cursor(sort: JobSort, row: &JobRow) -> String {
    let key = match sort {
        JobSort::Latest => row.first_seen_at.clone().unwrap_or_default(),
        JobSort::Score => row.coarse_score.map(|s| s.to_string()).unwrap_or_default(),
        JobSort::Salary => row.salary_avg.map(|s| s.to_string()).unwrap_or_default(),
    };
    format!("{}|{key}|{}", sort.as_str(), row.id)
}

/// 最低学历级别 → 岗位 `degree` 标签应命中的片段（仓储拼 `LIKE`；「不限」与空串另行放行，没有门槛的岗位不因最低学历被排除）。
pub(crate) fn degree_fragments(min: u8) -> &'static [&'static str] {
    const FRAGMENTS: [&[&str]; 6] = [
        &[],
        &["初中", "高中", "中专", "中技", "大专", "专科", "本科", "硕士", "博士"],
        &["大专", "专科", "本科", "硕士", "博士"],
        &["本科", "硕士", "博士"],
        &["硕士", "博士"],
        &["博士"],
    ];
    FRAGMENTS[min as usize]
}

/// 列表项（不含 JD）：界面卡片与 MCP 搜索结果共用。
#[derive(Debug, Clone, Serialize)]
pub struct JobCard {
    pub id: i64,
    pub project_id: i64,
    pub boss_job_id: String,
    pub encrypt_job_id: Option<String>,
    pub title: String,
    pub company: String,
    pub city: String,
    pub district: String,
    pub salary_text: String,
    /// 月薪均值（K）；面议为 `null`。
    pub salary_avg: Option<f64>,
    pub salary_tier: Option<String>,
    pub experience: String,
    pub degree: String,
    pub skills: Vec<String>,
    pub brand: Value,
    pub hr: Value,
    pub url: String,
    pub security_id: String,
    pub coarse_score: Option<f64>,
    pub coarse_confidence: Option<String>,
    pub fit_level: Option<String>,
    /// 粗评分解释（理由 / 命中 / 各门槛），随评分列一起落盘。
    pub coarse_reasons: Value,
    pub live_status: String,
    pub is_new: bool,
    pub first_seen_at: Option<String>,
    pub last_seen_at: Option<String>,
    pub similarity_key: Option<String>,
}

impl From<JobRow> for JobCard {
    fn from(r: JobRow) -> Self {
        Self {
            id: r.id,
            project_id: r.project_id,
            boss_job_id: r.boss_job_id,
            encrypt_job_id: r.encrypt_job_id,
            title: r.title,
            company: r.company,
            city: r.city,
            district: r.district,
            salary_text: r.salary_text,
            salary_avg: r.salary_avg,
            salary_tier: r.salary_tier,
            experience: r.experience,
            degree: r.degree,
            skills: r.skills,
            brand: r.brand,
            hr: r.hr,
            url: r.url,
            security_id: r.security_id,
            coarse_score: r.coarse_score,
            coarse_confidence: r.coarse_confidence,
            fit_level: r.fit_level,
            coarse_reasons: r.coarse_reasons,
            live_status: r.live_status,
            is_new: r.is_new,
            first_seen_at: r.first_seen_at,
            last_seen_at: r.last_seen_at,
            similarity_key: r.similarity_key,
        }
    }
}

/// 关联信息（ARCH §9.2「详情 / 关联」）：M3 起填充候选与定制简历摘要；M4 起填充会话摘要（没有会话为 `null`）；
/// M5 起填充该岗位的模拟面试摘要（至多 [`interviews::RELATED_MAX`] 条，最新在前）。
#[derive(Debug, Clone, Serialize)]
pub struct Related {
    /// 本方向 `candidates` 表的记录 `{status, note, created_at, updated_at}`；尚未加入候选为 `null`。
    pub candidate: Option<Value>,
    /// 该岗位的定制简历摘要（PRD F-06-02），最近更新在前。
    pub resumes: Vec<TailoredSummary>,
    pub interviews: Vec<InterviewSummary>,
    /// 该岗位的会话摘要（PRD F-10-01）；从未同步到会话为 `null`。
    pub conversation: Option<ConversationSummary>,
}

impl Related {
    fn new(candidate: Option<Value>, resumes: Vec<TailoredSummary>, interviews: Vec<InterviewSummary>, conversation: Option<ConversationSummary>) -> Self {
        Self { candidate, resumes, interviews, conversation }
    }
}

/// 详情 = 列表项 + JD + 福利 + 关联 + Agent 评估。
#[derive(Debug, Clone, Serialize)]
pub struct JobDetail {
    #[serde(flatten)]
    pub card: JobCard,
    pub description: String,
    pub welfare: Vec<String>,
    pub related: Related,
    /// Agent 匹配分析（PRD F-05-04）；未评估、或库内 JSON 与当前形态不符 → `null`。
    pub agent_assessment: Option<AgentAssessment>,
}

impl JobDetail {
    fn new(mut row: JobRow, related: Related) -> Self {
        // JD、福利与评估只在详情里给：先把这几列搬出来，其余字段原样转成卡片
        let description = std::mem::take(&mut row.description);
        let welfare = std::mem::take(&mut row.welfare);
        let agent_assessment = std::mem::take(&mut row.agent_assessment).and_then(|v| serde_json::from_value(v).ok());
        Self { card: row.into(), description, welfare, related, agent_assessment }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct JobList {
    pub items: Vec<JobCard>,
    pub next_cursor: Option<String>,
    /// 满足筛选条件的总数（与分页无关）。
    pub total: i64,
}

/// 列表查询：仓储多取一行判断是否还有下一页。
pub async fn list(state: &AppState, filter: &JobFilter) -> Result<JobList, AppError> {
    let (rows, total) = state.db.with_conn({ let f = filter.clone(); move |c| JobRepo::list(c, &f) }).await?;
    let more = rows.len() > filter.limit;
    let rows: Vec<JobRow> = rows.into_iter().take(filter.limit).collect();
    let next_cursor = more.then(|| rows.last().map(|r| encode_cursor(filter.sort, r))).flatten();
    Ok(JobList { items: rows.into_iter().map(JobCard::from).collect(), next_cursor, total })
}

/// 详情（PRD F-02-06：查看详情后清零 `is_new`）；不属于该方向的 id 同样 404。
pub async fn get(state: &AppState, id: i64, project_id: i64) -> Result<JobDetail, AppError> {
    let (row, candidate, resumes, interviews, conversation) = state
        .db
        .with_conn(move |c| {
            let Some(mut row) = JobRepo::get(c, id)?.filter(|r| r.project_id == project_id) else {
                return Ok((None, None, Vec::new(), Vec::new(), None));
            };
            let candidate = JobRepo::candidate(c, project_id, row.id)?;
            let resumes = tailored::job_summaries(c, project_id, &row)?;
            let interviews = interviews::job_summaries(c, project_id, &row)?;
            let conversation = conversations::job_summary(c, &row)?;
            if row.is_new {
                JobRepo::clear_is_new(c, row.id)?;
                row.is_new = false;
            }
            Ok((Some(row), candidate, resumes, interviews, conversation))
        })
        .await?;
    let row = row.ok_or_else(|| AppError::not_found("岗位不存在"))?;
    Ok(JobDetail::new(row, Related::new(candidate, resumes, interviews, conversation)))
}

/// 关联信息单独读取：不动 `is_new`（界面打开详情时才清零）。
pub async fn related(state: &AppState, id: i64, project_id: i64) -> Result<Related, AppError> {
    let (row, candidate, resumes, interviews, conversation) = state
        .db
        .with_conn(move |c| {
            let row = JobRepo::get(c, id)?.filter(|r| r.project_id == project_id);
            let candidate = match &row {
                Some(r) => JobRepo::candidate(c, project_id, r.id)?,
                None => None,
            };
            let resumes = match &row {
                Some(r) => tailored::job_summaries(c, project_id, r)?,
                None => Vec::new(),
            };
            let interviews = match &row {
                Some(r) => interviews::job_summaries(c, project_id, r)?,
                None => Vec::new(),
            };
            let conversation = match &row {
                Some(r) => conversations::job_summary(c, r)?,
                None => None,
            };
            Ok((row, candidate, resumes, interviews, conversation))
        })
        .await?;
    row.ok_or_else(|| AppError::not_found("岗位不存在"))?;
    Ok(Related::new(candidate, resumes, interviews, conversation))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(q: Value) -> Result<JobFilter, AppError> {
        JobFilter::from_query(&q, 7, (50, 20))
    }

    #[test]
    fn empty_query_yields_defaults() {
        let f = parse(json!({})).unwrap();
        assert_eq!((f.project_id, f.sort, f.limit, f.cursor), (7, JobSort::Latest, 20, None));
        assert!(f.keyword.is_none() && f.degree_min.is_none() && !f.only_new && !f.candidates_only);
        // null 与空串视同未给
        let f = parse(json!({ "keyword": "", "city": "  ", "degree": null, "cursor": null })).unwrap();
        assert!(f.keyword.is_none() && f.city.is_none() && f.degree_min.is_none() && f.cursor.is_none());
    }

    #[test]
    fn accepts_both_rest_and_mcp_spellings_and_normalises() {
        let f = parse(json!({ "salary_min_k": "15", "salary_max": 30, "only_new": true, "candidates_only": "1",
                              "experience": " 3-5年 ", "degree": "硕士", "score_min": "3.5", "sort": "Score", "limit": 7,
                              "live_status": "closed", "first_seen_after": "2026-12-02" }))
            .unwrap();
        assert_eq!((f.salary_min_k, f.salary_max_k), (Some(15.0), Some(30.0)));
        assert_eq!((f.only_new, f.candidates_only), (true, true));
        assert_eq!(f.experience.as_deref(), Some("3-5年"));
        assert_eq!(f.degree_min, Some(4));
        assert_eq!(f.score_min, Some(3.5));
        assert_eq!((f.sort, f.limit), (JobSort::Score, 7));
        assert_eq!(f.live_status.as_deref(), Some("closed"));
        // 日期 → 本地午夜，与 now_iso 同形（带偏移的 RFC 3339）
        let after = f.first_seen_after.unwrap();
        assert!(after.starts_with("2026-12-02T00:00:00"), "{after}");
        assert!(after.ends_with("+08:00") || after.ends_with('Z'), "{after}");
        // degree：数字 0 / 「不限」/ 空都表示不过滤
        for q in [json!({ "degree": 0 }), json!({ "degree": "不限" }), json!({ "degree": " " }), json!({ "degree": "3" }) ] {
            let f = parse(q.clone()).unwrap();
            if q["degree"] == "3" {
                assert_eq!(f.degree_min, Some(3));
            } else {
                assert!(f.degree_min.is_none(), "{q}");
            }
        }
        assert!(parse(json!({ "is_new": 1 })).unwrap().only_new);
    }

    #[test]
    fn rejects_bad_values_with_validation_errors() {
        for q in [
            json!({ "keyword": "x".repeat(101) }),
            json!({ "city": 1 }),
            json!({ "salary_min": "abc" }),
            json!({ "salary_min": -1 }),
            json!({ "salary_min": 20, "salary_max": 10 }),
            json!({ "degree": "小学" }),
            json!({ "degree": 9 }),
            json!({ "score_min": 6 }),
            json!({ "live_status": "open!" }),
            json!({ "first_seen_before": "yesterday" }),
            json!({ "sort": "newest" }),
            json!({ "limit": 0 }),
            json!({ "limit": 51 }),
            json!({ "cursor": "abc" }),
            json!({ "cursor": "score|3.5|1" }),
            json!({ "cursor": "latest|2026|0" }),
            json!({ "cursor": "latest|2026|x" }),
            json!({ "cursor": "" }),
        ] {
            let err = parse(q.clone()).expect_err(&q.to_string());
            assert_eq!(err.code, crate::error::ErrorCode::Validation, "{q}: {err}");
        }
    }

    #[test]
    fn cursor_round_trips_per_sort_and_spells_null_segment() {
        let row = JobRow {
            id: 12,
            first_seen_at: Some("2026-12-02T09:30:00+08:00".into()),
            coarse_score: Some(4.0),
            salary_avg: None,
            ..empty_row()
        };
        assert_eq!(encode_cursor(JobSort::Latest, &row), "latest|2026-12-02T09:30:00+08:00|12");
        assert_eq!(encode_cursor(JobSort::Score, &row), "score|4|12");
        assert_eq!(encode_cursor(JobSort::Salary, &row), "salary||12");
        for (sort, cursor) in [(JobSort::Latest, "latest|2026-12-02T09:30:00+08:00|12"), (JobSort::Score, "score|4|12"), (JobSort::Salary, "salary||12")] {
            let f = parse(json!({ "sort": sort.as_str(), "cursor": cursor })).unwrap();
            let expected_key = match sort {
                JobSort::Latest => Some(CursorKey::Text("2026-12-02T09:30:00+08:00".into())),
                JobSort::Score => Some(CursorKey::Num(4.0)),
                JobSort::Salary => None,
            };
            assert_eq!(f.cursor, Some(Cursor { key: expected_key, id: 12 }), "{sort:?}");
        }
    }

    fn empty_row() -> JobRow {
        JobRow {
            id: 0,
            project_id: 0,
            boss_job_id: String::new(),
            encrypt_job_id: None,
            similarity_key: None,
            title: String::new(),
            company: String::new(),
            city: String::new(),
            district: String::new(),
            salary_text: String::new(),
            salary_avg: None,
            salary_tier: None,
            experience: String::new(),
            degree: String::new(),
            skills: Vec::new(),
            welfare: Vec::new(),
            brand: Value::Null,
            hr: Value::Null,
            description: String::new(),
            url: String::new(),
            security_id: String::new(),
            coarse_score: None,
            coarse_reasons: Value::Null,
            coarse_confidence: None,
            fit_level: None,
            agent_assessment: None,
            live_status: String::new(),
            is_new: false,
            first_seen_at: None,
            last_seen_at: None,
            crawled_at: None,
            raw_json: Value::Null,
        }
    }
}
