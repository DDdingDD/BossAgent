//! 建议草案（ARCH §10.6；PRD §3.7、F-07-01 ~ F-07-03）：Agent 拆解 JD 后保存草案——每个岗位一行，重新生成即新版本并清空
//! 审阅层；用户在界面按稳定的 `suggestion_item_id` 写入审阅决定、编辑文本、重新绑定证据。证据规则全部在
//! [`crate::evidence`]，这里只负责取数、版本校验、JD 引用核对、落库与审计。保存只走 MCP（两阶段确认），
//! 预览与重放共用 [`parse_save_input`] 与 [`validate_save`]，非法输入不出票。
//!
//! JD 引用（拆解里的 `quote` 与条目的 `jd_quote`）非空时必须逐字出现在岗位 JD 里（空白差异不计），
//! 避免 Agent 把 JD 里没有的要求当成硬性要求（PRD F-07-01）。

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{AppError, ErrorCode};
use crate::evidence::{
    self, APPROVED, DbLookup, Decision, DecisionInput, REJECTED, SuggestionItem, SuggestionItemInput, effective_bindings,
    effective_risk, effective_text, profile_refs,
};
use crate::profile::items::PENDING;
use crate::state::AppState;
use crate::storage::repos::jobs::{JobRepo, JobRow};
use crate::storage::repos::suggestions::{SuggestionRepo, SuggestionRow};
use crate::storage::repos::tailored::TailoredRepo;
use crate::util::now_iso;

/// 每档 JD 要求最多条数。
pub const JD_REQUIREMENTS_MAX: usize = 20;
pub const JD_TEXT_MAX_CHARS: usize = 500;

pub const DRAFT: &str = "draft";
pub const REVIEWED: &str = "reviewed";

/// 一条 JD 要求：`text` 是 Agent 的概括，`quote` 是 JD 原文（可为空；非空时服务端核对逐字出现）。
/// 字段说明同时进入工具参数 schema，面向 Agent。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct JdRequirement {
    /// 要求的概括（≤ 500 字，非空）
    pub text: String,
    /// JD 原文（≤ 500 字，逐字照抄）；可为空，非空时必须逐字出现在岗位 JD 里
    #[serde(default)]
    pub quote: String,
}

/// JD 拆解（硬性 / 优先 / 加分）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct JdRequirements {
    /// 硬性要求（≤ 20 条）
    #[serde(default)]
    pub required: Vec<JdRequirement>,
    /// 优先条件（≤ 20 条）
    #[serde(default)]
    pub preferred: Vec<JdRequirement>,
    /// 加分项（≤ 20 条）
    #[serde(default)]
    pub nice_to_have: Vec<JdRequirement>,
}

impl JdRequirements {
    /// 从工具参数解析：缺省 / `null` 为空拆解；每档是 `{text, quote?}` 数组。
    pub fn from_json(v: Option<&Value>) -> Result<Self, AppError> {
        let Some(v) = v.filter(|v| !v.is_null()) else {
            return Ok(Self::default());
        };
        let bad = |field: &str, reason: &str, message: String| AppError::validation(message).with_details(json!({ "field": field, "reason": reason }));
        let obj = v.as_object().ok_or_else(|| bad("jd_requirements", "invalid", "jd_requirements 必须是对象".to_owned()))?;
        let bucket = |name: &str| -> Result<Vec<JdRequirement>, AppError> {
            let Some(raw) = obj.get(name).filter(|v| !v.is_null()) else {
                return Ok(Vec::new());
            };
            let list = raw.as_array().ok_or_else(|| bad(&format!("jd_requirements.{name}"), "invalid", format!("jd_requirements.{name} 必须是数组")))?;
            if list.len() > JD_REQUIREMENTS_MAX {
                return Err(bad(&format!("jd_requirements.{name}"), "too_many", format!("jd_requirements.{name} 最多 {JD_REQUIREMENTS_MAX} 条")));
            }
            list.iter()
                .enumerate()
                .map(|(i, v)| {
                    let field = format!("jd_requirements.{name}[{i}]");
                    let entry = v.as_object().ok_or_else(|| bad(&field, "invalid", format!("{field} 必须是对象")))?;
                    let text = entry
                        .get("text")
                        .and_then(Value::as_str)
                        .map(evidence::normalize_text)
                        .filter(|t| !t.is_empty())
                        .ok_or_else(|| bad(&field, "empty", format!("{field} 需要非空的 text")))?;
                    if text.chars().count() > JD_TEXT_MAX_CHARS {
                        return Err(bad(&field, "too_long", format!("{field}.text 最多 {JD_TEXT_MAX_CHARS} 字")));
                    }
                    let quote = match entry.get("quote") {
                        None | Some(Value::Null) => String::new(),
                        Some(Value::String(s)) => evidence::normalize_text(s),
                        Some(_) => return Err(bad(&field, "invalid", format!("{field}.quote 必须是字符串"))),
                    };
                    if quote.chars().count() > evidence::JD_QUOTE_MAX_CHARS {
                        return Err(bad(&field, "too_long", format!("{field}.quote 最多 {} 字", evidence::JD_QUOTE_MAX_CHARS)));
                    }
                    Ok(JdRequirement { text, quote })
                })
                .collect()
        };
        Ok(Self { required: bucket("required")?, preferred: bucket("preferred")?, nice_to_have: bucket("nice_to_have")? })
    }
}

/// `save_resume_suggestions` 的参数（预览与重放共用）。
#[derive(Debug, Clone, PartialEq)]
pub struct SaveInput {
    pub job_id: i64,
    pub jd_requirements: JdRequirements,
    pub items: Vec<SuggestionItemInput>,
}

/// 从工具参数对象解析 `SaveInput`；取值是否合法由 [`validate_save`] 把关。
pub fn parse_save_input(params: &Value) -> Result<SaveInput, AppError> {
    let obj = params.as_object().ok_or_else(|| AppError::validation("参数必须是对象"))?;
    let job_id = match obj.get("job_id") {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|id| *id > 0)
    .ok_or_else(|| AppError::validation("job_id 必须是正整数").with_details(json!({ "field": "job_id", "reason": "invalid" })))?;
    let jd_requirements = JdRequirements::from_json(obj.get("jd_requirements"))?;
    let items = obj
        .get("items")
        .filter(|v| !v.is_null())
        .and_then(Value::as_array)
        .ok_or_else(|| AppError::validation("items 必须是数组").with_details(json!({ "field": "items", "reason": "invalid" })))?;
    let items = items.iter().map(SuggestionItemInput::from_json).collect::<Result<Vec<_>, _>>()?;
    Ok(SaveInput { job_id, jd_requirements, items })
}

/// 压缩空白后比较：JD 的换行 / 连续空格不影响「逐字引用」的判断（面试报告的证据引用同样用它）。
pub(crate) fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// JD 逐字引用核对（建议条目与面试报告共用）：空串放行，否则压缩空白后必须出现在 JD 里。
pub(crate) fn check_quote(jd: &str, quote: &str, field: String) -> Result<(), AppError> {
    if quote.is_empty() || collapse_ws(jd).contains(&collapse_ws(quote)) {
        return Ok(());
    }
    Err(AppError::validation(format!("{field} 必须逐字来自岗位 JD")).with_details(json!({ "field": field, "reason": "not_in_jd" })))
}

/// 岗位须属于本方向；条目通过证据校验；JD 引用（拆解与条目）非空时须逐字出现在岗位 JD 里。
fn validate_save(conn: &Connection, project_id: i64, input: &SaveInput) -> Result<(JobRow, Vec<SuggestionItem>), AppError> {
    let job = JobRepo::get(conn, input.job_id)?.filter(|j| j.project_id == project_id).ok_or_else(|| AppError::not_found("岗位不存在"))?;
    for (name, bucket) in [("required", &input.jd_requirements.required), ("preferred", &input.jd_requirements.preferred), ("nice_to_have", &input.jd_requirements.nice_to_have)] {
        for (i, req) in bucket.iter().enumerate() {
            check_quote(&job.description, &req.quote, format!("jd_requirements.{name}[{i}].quote"))?;
        }
    }
    let items = evidence::validate_suggestion_items(&input.items, &DbLookup { conn, project_id })?;
    for (i, item) in items.iter().enumerate() {
        check_quote(&job.description, &item.jd_quote, format!("items[{i}].jd_quote"))?;
    }
    Ok((job, items))
}

/// 建议所针对岗位的简要信息（列表 / 详情 / 预览共用）。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct JobBrief {
    pub id: i64,
    pub title: String,
    pub company: String,
    pub city: String,
    pub salary_text: String,
}

impl From<&JobRow> for JobBrief {
    fn from(job: &JobRow) -> Self {
        Self { id: job.id, title: job.title.clone(), company: job.company.clone(), city: job.city.clone(), salary_text: job.salary_text.clone() }
    }
}

/// 一条建议的视图：Agent 原文 + 审阅层 + 生效值。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ItemView {
    pub suggestion_item_id: i32,
    /// 界面显示的稳定引用 `S<n>`。
    pub r#ref: String,
    pub action: String,
    pub original: String,
    pub suggestion: String,
    pub jd_quote: String,
    /// 生效绑定的档案项 id 与引用（`[P-n]`）。
    pub profile_item_ids: Vec<i64>,
    pub profile_refs: Vec<String>,
    /// 生效风险：重新绑定后的评估 ?? Agent 给出的风险。
    pub risk: String,
    /// `pending` / `approved` / `rejected`。
    pub decision: String,
    pub edited_text: Option<String>,
    /// `edited_text ?? suggestion`：进入定制简历时必须逐字等于它的文本。
    pub effective_text: String,
    /// 评估有效（文本未在评估后改动）、风险为 `safe` 且有绑定；绑定是否仍已确认在保存时复核。
    pub approvable: bool,
}

impl ItemView {
    pub fn new(item: &SuggestionItem, decision: Option<&Decision>) -> Self {
        let bindings = effective_bindings(item, decision);
        Self {
            suggestion_item_id: item.suggestion_item_id,
            r#ref: format!("S{}", item.suggestion_item_id),
            action: item.action.clone(),
            original: item.original.clone(),
            suggestion: item.suggestion.clone(),
            jd_quote: item.jd_quote.clone(),
            profile_item_ids: bindings.to_vec(),
            profile_refs: profile_refs(bindings),
            risk: effective_risk(item, decision).to_owned(),
            decision: decision.map(|d| d.decision.clone()).unwrap_or_else(|| PENDING.to_owned()),
            edited_text: decision.and_then(|d| d.edited_text.clone()),
            effective_text: effective_text(item, decision).to_owned(),
            approvable: evidence::evaluation_valid(item, decision).is_ok() && !bindings.is_empty(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct Counts {
    pub total: usize,
    pub approved: usize,
    pub rejected: usize,
    pub pending: usize,
    pub safe: usize,
    pub needs_confirmation: usize,
    pub avoid: usize,
}

impl Counts {
    pub fn of(items: &[ItemView]) -> Self {
        let mut counts = Self { total: items.len(), ..Self::default() };
        for item in items {
            match item.decision.as_str() {
                APPROVED => counts.approved += 1,
                REJECTED => counts.rejected += 1,
                _ => counts.pending += 1,
            }
            match item.risk.as_str() {
                evidence::SAFE => counts.safe += 1,
                evidence::NEEDS_CONFIRMATION => counts.needs_confirmation += 1,
                _ => counts.avoid += 1,
            }
        }
        counts
    }
}

/// 建议详情（REST / MCP 共用）。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SuggestionView {
    pub id: i64,
    pub project_id: i64,
    pub job_id: i64,
    pub job: JobBrief,
    pub jd_requirements: JdRequirements,
    pub revision: i32,
    /// `draft` / `reviewed`：审阅层里有任一 `approved` / `rejected` 即 `reviewed`。
    pub status: String,
    pub items: Vec<ItemView>,
    pub counts: Counts,
    pub created_at: String,
    pub updated_at: String,
}

impl SuggestionView {
    pub fn new(row: &SuggestionRow, job: JobBrief) -> Self {
        let decisions = row.decisions.as_deref().unwrap_or(&[]);
        let items: Vec<ItemView> = row.items.iter().map(|item| ItemView::new(item, decisions.iter().find(|d| d.item_id == item.suggestion_item_id))).collect();
        Self {
            id: row.id,
            project_id: row.project_id,
            job_id: row.job_id,
            job,
            jd_requirements: serde_json::from_value(row.jd_requirements.clone()).unwrap_or_default(),
            revision: row.revision,
            status: status_of(decisions).to_owned(),
            counts: Counts::of(&items),
            items,
            created_at: row.created_at.clone(),
            updated_at: row.updated_at.clone(),
        }
    }
}

fn status_of(decisions: &[Decision]) -> &'static str {
    if evidence::is_reviewed(decisions) {
        REVIEWED
    } else {
        DRAFT
    }
}

/// 列表项（`GET /api/suggestions`、岗位关联）：不含条目正文。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SuggestionSummary {
    pub id: i64,
    pub project_id: i64,
    pub job_id: i64,
    pub job: JobBrief,
    pub revision: i32,
    pub status: String,
    pub counts: Counts,
    pub updated_at: String,
}

impl SuggestionSummary {
    pub fn new(view: &SuggestionView) -> Self {
        Self {
            id: view.id,
            project_id: view.project_id,
            job_id: view.job_id,
            job: view.job.clone(),
            revision: view.revision,
            status: view.status.clone(),
            counts: view.counts,
            updated_at: view.updated_at.clone(),
        }
    }
}

/// 保存预览：条目按保存后的样子（已分配编号、`pending`）展示。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SavePreview {
    pub job_id: i64,
    pub job: JobBrief,
    /// 已有草案（本次保存为重新生成）时的摘要。
    pub existing: Option<ExistingDraft>,
    /// 保存后的版本号。
    pub revision: i32,
    pub items: Vec<ItemView>,
    pub counts: Counts,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ExistingDraft {
    pub suggestion_id: i64,
    pub revision: i32,
    /// 将被丢弃的已做决定数（`approved` / `rejected`）。
    pub decided_items: usize,
    /// 基于这份建议（任意版本）已生成的定制简历数：重新生成后它们所依据的版本即过期。
    pub tailored_count: i64,
}

/// 只校验不写库：非法输入在预览阶段就报错，不出确认票据。条目编号与保存时一致（按提交顺序 1..n）。
pub async fn preview_save(state: &AppState, project_id: i64, input: &SaveInput) -> Result<SavePreview, AppError> {
    let input = input.clone();
    state.db.with_conn(move |c| Ok(preview_in_conn(c, project_id, &input))).await?
}

fn preview_in_conn(c: &Connection, project_id: i64, input: &SaveInput) -> Result<SavePreview, AppError> {
    let (job, items) = validate_save(c, project_id, input)?;
    let existing = match SuggestionRepo::by_job(c, project_id, job.id)? {
        Some(row) => {
            let decided_items = row.decisions.as_deref().unwrap_or(&[]).iter().filter(|d| d.decision != PENDING).count();
            let tailored_count = TailoredRepo::count_by_suggestion(c, project_id, row.id)?;
            Some(ExistingDraft { suggestion_id: row.id, revision: row.revision, decided_items, tailored_count })
        }
        None => None,
    };
    let revision = existing.as_ref().map(|e| e.revision + 1).unwrap_or(1);
    let items: Vec<ItemView> = items.iter().map(|item| ItemView::new(item, None)).collect();
    Ok(SavePreview { job_id: job.id, job: JobBrief::from(&job), existing, revision, counts: Counts::of(&items), items })
}

/// 保存草案：无行 → 插入 `revision = 1`；已有 → `revision + 1`、替换条目、清空审阅层。每次保存一条审计。
pub async fn save(state: &AppState, project_id: i64, input: &SaveInput) -> Result<SuggestionView, AppError> {
    let ts = now_iso();
    let input = input.clone();
    let (row, job, regenerated, discarded) = state
        .db
        .with_conn(move |c| Ok(save_in_conn(c, project_id, &input, &ts)))
        .await??;
    state
        .audit
        .record(
            "suggestion.save",
            Some(&row.id.to_string()),
            Some(project_id),
            None,
            "ok",
            json!({
                "job_id": row.job_id,
                "revision": row.revision,
                "regenerated": regenerated,
                "items": row.items.len(),
                "discarded_decisions": discarded,
                "actions": row.items.iter().map(|i| i.action.as_str()).collect::<Vec<_>>(),
                "risks": row.items.iter().map(|i| i.risk.as_str()).collect::<Vec<_>>(),
            }),
        )
        .await?;
    Ok(SuggestionView::new(&row, JobBrief::from(&job)))
}

/// 校验 + 写入，在同一连接临界区内完成：返回 (最新行, 岗位, 是否重新生成, 被丢弃的决定数)。
fn save_in_conn(c: &Connection, project_id: i64, input: &SaveInput, ts: &str) -> Result<(SuggestionRow, JobRow, bool, usize), AppError> {
    let (job, items) = validate_save(c, project_id, input)?;
    let jd_requirements = json_text(&input.jd_requirements)?;
    let items_json = json_text(&items)?;
    let existing = SuggestionRepo::by_job(c, project_id, job.id)?;
    let discarded = existing.as_ref().and_then(|r| r.decisions.as_ref()).map(|d| d.iter().filter(|d| d.decision != PENDING).count()).unwrap_or(0);
    match &existing {
        Some(row) => {
            SuggestionRepo::regenerate(c, project_id, row.id, &jd_requirements, &items_json, ts)?;
        }
        None => {
            SuggestionRepo::insert(c, project_id, job.id, &jd_requirements, &items_json, ts)?;
        }
    }
    let row = SuggestionRepo::by_job(c, project_id, job.id)?.ok_or_else(|| AppError::internal("建议保存后读取失败"))?;
    Ok((row, job, existing.is_some(), discarded))
}

pub(super) fn json_text<T: Serialize + ?Sized>(value: &T) -> Result<String, AppError> {
    serde_json::to_string(value).map_err(AppError::from)
}

/// 建议详情；他方向 / 不存在 → 404。
pub async fn get(state: &AppState, project_id: i64, id: i64) -> Result<SuggestionView, AppError> {
    let row = get_row(state, project_id, id).await?;
    let job = job_of(state, row.job_id).await?;
    Ok(SuggestionView::new(&row, JobBrief::from(&job)))
}

/// 建议记录；他方向 / 不存在 → 404。
pub async fn get_row(state: &AppState, project_id: i64, id: i64) -> Result<SuggestionRow, AppError> {
    state
        .db
        .with_conn(move |c| SuggestionRepo::get(c, project_id, id))
        .await?
        .ok_or_else(|| AppError::not_found("建议不存在"))
}

/// 建议记录（证据链路用）：方向内没有时区分「其他方向」（`EVIDENCE_CROSS_PROJECT`）与「不存在」。
pub async fn row_for_evidence(state: &AppState, project_id: i64, id: i64) -> Result<SuggestionRow, AppError> {
    state.db.with_conn(move |c| Ok(row_for_evidence_in_conn(c, project_id, id))).await?
}

/// [`row_for_evidence`] 的连接内版本，供其他校验在同一临界区内复用。
pub(super) fn row_for_evidence_in_conn(c: &Connection, project_id: i64, id: i64) -> Result<SuggestionRow, AppError> {
    match SuggestionRepo::get(c, project_id, id)? {
        Some(row) => Ok(row),
        None if SuggestionRepo::exists(c, id)? => Err(AppError::with_code(ErrorCode::EvidenceCrossProject)
            .with_details(json!({ "suggestion_id": id, "reason": "other_project" }))),
        None => Err(AppError::not_found("建议不存在")),
    }
}

async fn job_of(state: &AppState, job_id: i64) -> Result<JobRow, AppError> {
    state.db.with_conn(move |c| JobRepo::get(c, job_id)).await?.ok_or_else(|| AppError::internal("建议关联的岗位不存在"))
}

/// 某岗位的建议；岗位须属于本方向（否则 404），没有草案 → `None`。
pub async fn by_job(state: &AppState, project_id: i64, job_id: i64) -> Result<Option<SuggestionView>, AppError> {
    let row = state
        .db
        .with_conn(move |c| -> rusqlite::Result<Result<Option<SuggestionRow>, AppError>> {
            if JobRepo::get(c, job_id)?.filter(|j| j.project_id == project_id).is_none() {
                return Ok(Err(AppError::not_found("岗位不存在")));
            }
            Ok(Ok(SuggestionRepo::by_job(c, project_id, job_id)?))
        })
        .await??;
    match row {
        Some(row) => Ok(Some(SuggestionView::new(&row, JobBrief::from(&job_of(state, row.job_id).await?)))),
        None => Ok(None),
    }
}

/// 该方向全部建议（最近更新在前）。
pub async fn list(state: &AppState, project_id: i64) -> Result<Vec<SuggestionSummary>, AppError> {
    let pairs = state
        .db
        .with_conn(move |c| -> rusqlite::Result<Vec<(SuggestionRow, Option<JobRow>)>> {
            let mut out = Vec::new();
            for row in SuggestionRepo::list(c, project_id)? {
                let job = JobRepo::get(c, row.job_id)?;
                out.push((row, job));
            }
            Ok(out)
        })
        .await?;
    Ok(pairs
        .into_iter()
        .filter_map(|(row, job)| job.map(|job| SuggestionSummary::new(&SuggestionView::new(&row, JobBrief::from(&job)))))
        .collect())
}

/// 版本不符 → 409 `REV_CONFLICT`。
fn revision_conflict(expected: i32, current: i32) -> AppError {
    AppError::conflict(format!("建议已是第 {current} 版，请重新载入后再保存"))
        .with_details(json!({ "expected_revision": expected, "current_revision": current }))
}

/// 写入一批审阅决定（整单原子）：每条完整描述所涉条目的新状态，未涉及的条目保持不变；
/// `approved` 的条目逐项复核（评估有效、绑定仍已确认），任一条不合格整批拒绝。
pub async fn put_decisions(
    state: &AppState,
    project_id: i64,
    id: i64,
    expected_revision: i32,
    inputs: Vec<DecisionInput>,
) -> Result<SuggestionView, AppError> {
    let decided: Vec<Value> = inputs.iter().map(|d| json!({ "item_id": d.item_id, "decision": d.decision })).collect();
    write_review(state, project_id, id, expected_revision, "suggestion.decide", move |c, current, items| {
        let decisions = evidence::review_decisions(items, current, &inputs, &DbLookup { conn: c, project_id })?;
        Ok((decisions, json!({ "decisions": decided })))
    })
    .await
}

/// 重新绑定一条建议的证据：风险重评为 `safe`、决定回到 `pending`（保留编辑文本），要求用户重新明确接受。
pub async fn rebind(
    state: &AppState,
    project_id: i64,
    id: i64,
    item_id: i32,
    expected_revision: i32,
    profile_item_ids: Vec<i64>,
) -> Result<SuggestionView, AppError> {
    write_review(state, project_id, id, expected_revision, "suggestion.rebind", move |c, current, items| {
        let item = items.iter().find(|i| i.suggestion_item_id == item_id).ok_or_else(|| {
            AppError::with_code(ErrorCode::EvidenceMissing).with_details(json!({ "item_id": item_id, "reason": "unknown_item" }))
        })?;
        let previous = current.iter().find(|d| d.item_id == item_id);
        let mut decisions: Vec<Decision> = current.iter().filter(|d| d.item_id != item_id).cloned().collect();
        decisions.push(evidence::rebind(item, previous, profile_item_ids.clone(), &DbLookup { conn: c, project_id })?);
        decisions.sort_by_key(|d| d.item_id);
        Ok((decisions, json!({ "item_id": item_id, "profile_item_ids": profile_item_ids })))
    })
    .await
}

/// 审阅层写入的公共部分：取行 → 版本校验 → `op` 算出新的审阅层与审计明细 → 落库 → 审计。
async fn write_review<F>(
    state: &AppState,
    project_id: i64,
    id: i64,
    expected_revision: i32,
    action: &str,
    op: F,
) -> Result<SuggestionView, AppError>
where
    F: for<'a> FnOnce(&'a Connection, &'a [Decision], &'a [SuggestionItem]) -> Result<(Vec<Decision>, Value), AppError> + Send + 'static,
{
    let ts = now_iso();
    let (row, detail) = state
        .db
        .with_conn(move |c| Ok(write_in_conn(c, project_id, id, expected_revision, &ts, op)))
        .await??;
    let job = job_of(state, row.job_id).await?;
    let view = SuggestionView::new(&row, JobBrief::from(&job));
    state.audit.record(action, Some(&id.to_string()), Some(project_id), None, "ok", detail).await?;
    Ok(view)
}

/// 取行 → 版本校验 → `op` 算出新的审阅层与审计明细 → 落库 → 读回；明细补上 `revision` 与 `status`。
fn write_in_conn<F>(
    c: &Connection,
    project_id: i64,
    id: i64,
    expected_revision: i32,
    ts: &str,
    op: F,
) -> Result<(SuggestionRow, Value), AppError>
where
    F: for<'a> FnOnce(&'a Connection, &'a [Decision], &'a [SuggestionItem]) -> Result<(Vec<Decision>, Value), AppError>,
{
    let row = SuggestionRepo::get(c, project_id, id)?.ok_or_else(|| AppError::not_found("建议不存在"))?;
    if row.revision != expected_revision {
        return Err(revision_conflict(expected_revision, row.revision));
    }
    let current = row.decisions.clone().unwrap_or_default();
    let (decisions, mut detail) = op(c, &current, &row.items)?;
    let status = status_of(&decisions);
    let encoded = json_text(&decisions)?;
    if SuggestionRepo::apply_review(c, project_id, id, expected_revision, Some(&encoded), status, ts)? != 1 {
        return Err(revision_conflict(expected_revision, row.revision));
    }
    let row = SuggestionRepo::get(c, project_id, id)?.ok_or_else(|| AppError::internal("审阅层写入后读取失败"))?;
    if let Some(obj) = detail.as_object_mut() {
        obj.insert("revision".into(), json!(row.revision));
        obj.insert("status".into(), json!(status));
    }
    Ok((row, detail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::repos::profile::{NewProfileItem, ProfileItemRepo};
    use crate::storage::repos::projects::ProjectRepo;
    use crate::tasks::sidecar::{Brand, Hr, JobItem, LiveStatus};

    const T1: &str = "2026-01-01T00:00:00Z";
    /// 过 `normalize` 的 100 字下限，同时含测试里逐字引用的片段。
    const DESC: &str = "岗位描述：\n1. 熟悉 Rust 与 Axum，有分布式系统经验；\n2. 五年后端开发经验。\n3. 参与过百万级日活系统的设计与迭代，能独立负责核心模块的方案设计与落地。\n4. 熟悉常见中间件原理，有性能调优经验，代码风格严谨，善于沟通协作。";

    fn input(items: Vec<SuggestionItemInput>) -> SaveInput {
        SaveInput {
            job_id: 0,
            jd_requirements: JdRequirements {
                required: vec![JdRequirement { text: "Rust".into(), quote: "熟悉 Rust 与 Axum".into() }],
                ..Default::default()
            },
            items,
        }
    }

    fn item(action: &str, suggestion: &str, risk: &str, ids: &[i64], jd_quote: &str) -> SuggestionItemInput {
        SuggestionItemInput {
            action: action.into(),
            original: "熟悉后端开发".into(),
            suggestion: suggestion.into(),
            jd_quote: jd_quote.into(),
            profile_item_ids: ids.to_vec(),
            risk: risk.into(),
        }
    }

    fn decide(item_id: i32, decision: &str, edited_text: Option<&str>) -> DecisionInput {
        DecisionInput { item_id, decision: decision.into(), edited_text: edited_text.map(str::to_owned) }
    }

    /// 两个方向；方向 1 有一条 JD 已知的岗位与两个已确认的档案项（返回 project / job / 档案项 id）。
    async fn seeded(state: &AppState) -> (i64, i64, Vec<i64>) {
        state
            .db
            .with_conn_blocking(move |c| {
                let project_id = ProjectRepo::create(c, "后端", "{}", T1)?;
                ProjectRepo::create(c, "前端", "{}", T1)?;
                let job = crate::jobs::normalize::normalize(
                    &JobItem {
                        boss_job_id: "j-1".into(),
                        encrypt_job_id: "e-1".into(),
                        title: "Rust 开发".into(),
                        company: "某公司".into(),
                        city: "上海".into(),
                        district: "浦东新区".into(),
                        salary: "15-25K".into(),
                        exp: "3-5年".into(),
                        edu: "本科".into(),
                        desc: DESC.into(),
                        url: "https://www.zhipin.com/job_detail/e-1.html".into(),
                        security_id: "s-1".into(),
                        skills: vec!["Rust".into()],
                        welfare: vec![],
                        brand: Brand { industry: "互联网".into(), scale: "100-499人".into(), stage: "不需要融资".into() },
                        hr: Hr { name: "王女士".into(), title: "HR".into() },
                        live_status: LiveStatus::Open,
                        raw: json!({}),
                    },
                    &Default::default(),
                    None,
                )
                .unwrap();
                JobRepo::upsert_batch(c, project_id, &[job], T1)?;
                let job_id = JobRepo::get_by_boss_id(c, project_id, "j-1")?.unwrap().id;
                let mut ids = Vec::new();
                for label in ["Rust", "分布式"] {
                    let id = ProfileItemRepo::insert(
                        c,
                        &NewProfileItem {
                            project_id,
                            resume_id: None,
                            kind: "skill".into(),
                            label: label.into(),
                            detail: json!({ "years": 5 }),
                            proficiency: None,
                            source: "manual".into(),
                            source_quote: None,
                            source_ref: json!({}),
                        },
                        T1,
                    )?;
                    ids.push(id);
                }
                ProfileItemRepo::set_status(c, project_id, &ids, &["pending"], "confirmed", T1)?;
                Ok((project_id, job_id, ids))
            })
            .unwrap()
    }

    fn draft(job_id: i64, ids: &[i64]) -> SaveInput {
        input(vec![
            item("rewrite", "五年 Rust 后端经验，主导电商系统重构", "safe", &[ids[0]], "五年后端开发经验"),
            item("needs_confirmation", "有 Kafka 经验", "needs_confirmation", &[], ""),
            item("add", "英语流利", "avoid", &[], ""),
        ])
        .with_job(job_id)
    }

    impl SaveInput {
        fn with_job(mut self, job_id: i64) -> Self {
            self.job_id = job_id;
            self
        }
    }

    async fn audit_actions(state: &AppState, project_id: i64) -> Vec<(String, Option<String>)> {
        state
            .db
            .with_conn_blocking(move |c| {
                let mut stmt = c.prepare("SELECT action, target FROM audit_log WHERE project_id = ?1 ORDER BY id")?;
                let rows = stmt.query_map([project_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?;
                rows.collect()
            })
            .unwrap()
    }

    /// 把已确认的档案项改回 `pending` / `rejected`。
    async fn unconfirm(state: &AppState, project_id: i64, ids: &[i64], to: &str) {
        state.db.with_conn_blocking(move |c| ProfileItemRepo::set_status(c, project_id, ids, &["confirmed"], to, T1)).unwrap();
    }

    #[tokio::test]
    async fn save_assigns_stable_ids_and_regeneration_resets_the_review_layer() {
        let home = tempfile::tempdir().unwrap();
        let state = crate::test_support::make_state(home.path(), None, None, 0);
        let (project_id, job_id, ids) = seeded(&state).await;

        // 预览：校验通过、尚未落库；条目编号按提交顺序分配
        let preview = preview_save(&state, project_id, &draft(job_id, &ids)).await.unwrap();
        assert_eq!((preview.job_id, preview.revision, preview.existing), (job_id, 1, None));
        assert_eq!(preview.items.iter().map(|i| i.r#ref.as_str()).collect::<Vec<_>>(), ["S1", "S2", "S3"]);
        assert_eq!((preview.counts.total, preview.counts.safe, preview.counts.needs_confirmation, preview.counts.avoid), (3, 1, 1, 1));
        assert_eq!(preview.job.title, "Rust 开发");
        assert_eq!(by_job(&state, project_id, job_id).await.unwrap(), None);

        let view = save(&state, project_id, &draft(job_id, &ids)).await.unwrap();
        assert_eq!((view.id, view.project_id, view.job_id, view.revision, view.status.as_str()), (1, project_id, job_id, 1, "draft"));
        assert_eq!(view.jd_requirements.required[0].text, "Rust");
        assert_eq!(view.items[0].profile_refs, [format!("[P-{}]", ids[0])]);
        assert_eq!((view.items[0].decision.as_str(), view.items[0].approvable, view.items[1].approvable, view.items[2].approvable), ("pending", true, false, false));
        assert_eq!(view.items[2].risk, "avoid");
        assert_eq!(get(&state, project_id, view.id).await.unwrap(), view);
        assert_eq!(by_job(&state, project_id, job_id).await.unwrap().map(|v| v.id), Some(view.id));
        // 他方向：读 404，证据链路报跨方向；不存在 404
        assert_eq!(get(&state, project_id + 1, view.id).await.unwrap_err().code, ErrorCode::NotFound);
        let err = row_for_evidence(&state, project_id + 1, view.id).await.unwrap_err();
        assert_eq!((err.code, err.details["suggestion_id"].as_i64()), (ErrorCode::EvidenceCrossProject, Some(view.id)));
        assert_eq!(row_for_evidence(&state, project_id, 99).await.unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(by_job(&state, project_id + 1, job_id).await.unwrap_err().code, ErrorCode::NotFound);

        // 审阅后重新生成：revision + 1、审阅层清空、回到 draft；预览提示将丢弃的决定数
        put_decisions(&state, project_id, view.id, 1, vec![decide(1, "approved", None), decide(3, "rejected", None)]).await.unwrap();
        let preview = preview_save(&state, project_id, &draft(job_id, &ids)).await.unwrap();
        assert_eq!(preview.existing, Some(ExistingDraft { suggestion_id: view.id, revision: 1, decided_items: 2, tailored_count: 0 }));
        let again = save(&state, project_id, &draft(job_id, &ids)).await.unwrap();
        assert_eq!((again.id, again.revision, again.status.as_str(), again.counts.approved, again.counts.rejected), (view.id, 2, "draft", 0, 0));
        assert_eq!(list(&state, project_id).await.unwrap()[0].revision, 2);

        let actions = audit_actions(&state, project_id).await;
        assert_eq!(actions.iter().map(|a| a.0.as_str()).collect::<Vec<_>>(), ["suggestion.save", "suggestion.decide", "suggestion.save"]);
        assert_eq!(actions[2].1.as_deref(), Some("1"));
    }

    #[tokio::test]
    async fn save_rejects_other_project_jobs_unknown_quotes_and_bad_evidence() {
        let home = tempfile::tempdir().unwrap();
        let state = crate::test_support::make_state(home.path(), None, None, 0);
        let (project_id, job_id, ids) = seeded(&state).await;

        // 岗位属于其他方向 → 404，与「不存在」不可区分
        let err = save(&state, project_id + 1, &draft(job_id, &ids)).await.unwrap_err();
        assert_eq!((err.code, err.message.as_str()), (ErrorCode::NotFound, "岗位不存在"));
        // JD 引用不是逐字来自 JD → 400
        let mut bad_quote = draft(job_id, &ids);
        bad_quote.jd_requirements.preferred = vec![JdRequirement { text: "Kafka".into(), quote: "熟悉 Kafka".into() }];
        let err = preview_save(&state, project_id, &bad_quote).await.unwrap_err();
        assert_eq!((err.code, err.details["field"].as_str(), err.details["reason"].as_str()), (ErrorCode::Validation, Some("jd_requirements.preferred[0].quote"), Some("not_in_jd")));
        let err = save(&state, project_id, &draft(job_id, &ids).with_items(vec![item("add", "x", "avoid", &[], "会英语")])).await.unwrap_err();
        assert_eq!((err.code, err.details["field"].as_str()), (ErrorCode::Validation, Some("items[0].jd_quote")));
        // 换行 / 空白差异不算改动
        preview_save(&state, project_id, &draft(job_id, &ids).with_items(vec![item("add", "x", "avoid", &[], "有分布式系统经验；\n2. 五年")])).await.unwrap();
        // 证据校验失败（绑定未确认）→ 422，不落库
        unconfirm(&state, project_id, &ids, "pending").await;
        let err = save(&state, project_id, &draft(job_id, &ids)).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::EvidenceNotConfirmed);
        assert_eq!(by_job(&state, project_id, job_id).await.unwrap(), None);
        assert!(audit_actions(&state, project_id).await.is_empty());

        // jd_requirements 形状
        fn field_of(e: &AppError) -> &str {
            e.details["field"].as_str().unwrap_or_default()
        }
        fn reason_of(e: &AppError) -> &str {
            e.details["reason"].as_str().unwrap_or_default()
        }
        let parse = |v: Value| JdRequirements::from_json(Some(&v)).map(|r| (r.required.len(), r.preferred.len(), r.nice_to_have.len()));
        assert_eq!(parse(json!(null)).unwrap(), (0, 0, 0));
        assert_eq!(parse(json!({ "nice_to_have": [{ "text": " 英语 " }] })).unwrap(), (0, 0, 1));
        let err = parse(json!("x")).unwrap_err();
        assert_eq!((err.message.as_str(), field_of(&err)), ("jd_requirements 必须是对象", "jd_requirements"));
        let err = parse(json!({ "required": "x" })).unwrap_err();
        assert_eq!((err.message.as_str(), field_of(&err), reason_of(&err)), ("jd_requirements.required 必须是数组", "jd_requirements.required", "invalid"));
        let err = parse(json!({ "required": [{}] })).unwrap_err();
        assert_eq!((err.message.as_str(), reason_of(&err)), ("jd_requirements.required[0] 需要非空的 text", "empty"));
        let err = parse(json!({ "required": [{ "text": "x", "quote": 1 }] })).unwrap_err();
        assert_eq!(err.message, "jd_requirements.required[0].quote 必须是字符串");
        let err = parse(json!({ "required": [{ "text": "x", "quote": "长".repeat(501) }] })).unwrap_err();
        assert_eq!((err.message.as_str(), reason_of(&err)), ("jd_requirements.required[0].quote 最多 500 字", "too_long"));
        let err = parse(json!({ "required": [{ "text": "长".repeat(JD_TEXT_MAX_CHARS + 1) }] })).unwrap_err();
        assert_eq!(reason_of(&err), "too_long");
        let err = parse(json!({ "required": vec![json!({ "text": "x" }); JD_REQUIREMENTS_MAX + 1] })).unwrap_err();
        assert_eq!((err.message.as_str(), reason_of(&err)), ("jd_requirements.required 最多 20 条", "too_many"));

        // parse_save_input
        let parsed = parse_save_input(&json!({ "job_id": "7", "items": [{ "action": "rewrite", "suggestion": "x", "risk": "needs_confirmation" }] })).unwrap();
        assert_eq!((parsed.job_id, parsed.items.len(), parsed.jd_requirements), (7, 1, JdRequirements::default()));
        for (bad, message) in [
            (json!({ "items": [] }), "job_id 必须是正整数"),
            (json!({ "job_id": 0, "items": [] }), "job_id 必须是正整数"),
            (json!({ "job_id": 1 }), "items 必须是数组"),
            (json!({ "job_id": 1, "items": {} }), "items 必须是数组"),
            (json!("x"), "参数必须是对象"),
        ] {
            assert_eq!(parse_save_input(&bad).unwrap_err().message, message, "{bad}");
        }
    }

    impl SaveInput {
        fn with_items(mut self, items: Vec<SuggestionItemInput>) -> Self {
            self.items = items;
            self
        }
    }

    #[tokio::test]
    async fn decisions_are_atomic_and_rechecked() {
        let home = tempfile::tempdir().unwrap();
        let state = crate::test_support::make_state(home.path(), None, None, 0);
        let (project_id, job_id, ids) = seeded(&state).await;
        let view = save(&state, project_id, &draft(job_id, &ids)).await.unwrap();
        let id = view.id;

        // 未知条目 / 版本不符
        let err = put_decisions(&state, project_id, id, 1, vec![decide(9, "approved", None)]).await.unwrap_err();
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::EvidenceMissing, Some("unknown_item")));
        let err = put_decisions(&state, project_id, id, 2, vec![decide(1, "approved", None)]).await.unwrap_err();
        assert_eq!((err.code, err.details["expected_revision"].as_i64(), err.details["current_revision"].as_i64()), (ErrorCode::RevConflict, Some(2), Some(1)));
        assert_eq!(put_decisions(&state, project_id, 99, 1, vec![decide(1, "approved", None)]).await.unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(put_decisions(&state, project_id + 1, id, 1, vec![decide(1, "approved", None)]).await.unwrap_err().code, ErrorCode::NotFound);

        // avoid 不可批准；needs_confirmation 无证据不可批准
        let err = put_decisions(&state, project_id, id, 1, vec![decide(3, "approved", None)]).await.unwrap_err();
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::Validation, Some("avoid_not_approvable")));
        let err = put_decisions(&state, project_id, id, 1, vec![decide(2, "approved", None)]).await.unwrap_err();
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::EvidenceNotConfirmed, Some("not_safe")));
        assert_eq!(get(&state, project_id, id).await.unwrap().status, "draft");

        // 一批里有一条不合格 → 整批不写
        let err = put_decisions(&state, project_id, id, 1, vec![decide(1, "approved", None), decide(3, "approved", None)]).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::Validation);
        let fresh = get(&state, project_id, id).await.unwrap();
        assert_eq!((fresh.counts.approved, fresh.counts.pending), (0, 3));

        // 接受 + 拒绝 → reviewed；拒绝的条目不计入可批准
        let view = put_decisions(&state, project_id, id, 1, vec![decide(1, "approved", None), decide(3, "rejected", None)]).await.unwrap();
        assert_eq!((view.status.as_str(), view.counts.approved, view.counts.rejected, view.counts.pending), ("reviewed", 1, 1, 1));
        assert_eq!(view.items[0].decision, "approved");

        // 编辑已接受的条目：同单批准 → 过期；只保存编辑 → pending、生效文本为编辑后的文本、不可批准
        let err = put_decisions(&state, project_id, id, 1, vec![decide(1, "approved", Some("主导中台重构"))]).await.unwrap_err();
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::EvidenceStale, Some("text_changed")));
        let view = put_decisions(&state, project_id, id, 1, vec![decide(1, "pending", Some(" 主导中台重构 "))]).await.unwrap();
        assert_eq!((view.items[0].decision.as_str(), view.items[0].edited_text.as_deref(), view.items[0].effective_text.as_str(), view.items[0].approvable), ("pending", Some("主导中台重构"), "主导中台重构", false));
        assert_eq!(view.status, "reviewed");
        // 改回原文又可接受
        let view = put_decisions(&state, project_id, id, 1, vec![decide(1, "approved", None)]).await.unwrap();
        assert_eq!((view.items[0].edited_text.as_deref(), view.items[0].approvable), (None, true));

        // 绑定事后被取消确认 → 接受失败（重新保存同样的决定也会被复核）
        unconfirm(&state, project_id, &ids, "rejected").await;
        let err = put_decisions(&state, project_id, id, 1, vec![decide(1, "approved", None)]).await.unwrap_err();
        assert_eq!((err.code, err.details["profile_item_ids"].clone()), (ErrorCode::EvidenceNotConfirmed, json!([ids[0]])));
        // 不涉及该条的写入不受影响
        put_decisions(&state, project_id, id, 1, vec![decide(2, "rejected", None)]).await.unwrap();
        let view = get(&state, project_id, id).await.unwrap();
        assert_eq!((view.counts.rejected, view.items[0].approvable), (2, true));

        let actions: Vec<String> = audit_actions(&state, project_id).await.into_iter().map(|a| a.0).collect();
        assert_eq!(actions, ["suggestion.save", "suggestion.decide", "suggestion.decide", "suggestion.decide", "suggestion.decide"]);
    }

    #[tokio::test]
    async fn rebind_reevaluates_and_resets_the_decision() {
        let home = tempfile::tempdir().unwrap();
        let state = crate::test_support::make_state(home.path(), None, None, 0);
        let (project_id, job_id, ids) = seeded(&state).await;
        let view = save(&state, project_id, &draft(job_id, &ids)).await.unwrap();
        let id = view.id;

        // 不存在的条目 / avoid / 空绑定 / 未确认的绑定 / 版本不符
        let err = rebind(&state, project_id, id, 9, 1, vec![ids[0]]).await.unwrap_err();
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::EvidenceMissing, Some("unknown_item")));
        let err = rebind(&state, project_id, id, 3, 1, vec![ids[0]]).await.unwrap_err();
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::Validation, Some("avoid_not_approvable")));
        let err = rebind(&state, project_id, id, 2, 1, vec![]).await.unwrap_err();
        assert_eq!(err.details["reason"], "no_binding");
        let err = rebind(&state, project_id, id, 2, 1, vec![ids[0] + 100]).await.unwrap_err();
        assert_eq!((err.code, err.details["profile_item_ids"].clone()), (ErrorCode::EvidenceCrossProject, json!([ids[0] + 100])));
        let err = rebind(&state, project_id, id, 2, 9, vec![ids[0]]).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::RevConflict);

        // 先编辑并拒绝，再重新绑定：保留编辑文本、风险 safe、决定回到 pending；之后可以接受
        put_decisions(&state, project_id, id, 1, vec![decide(2, "rejected", Some("有 Kafka 实战经验"))]).await.unwrap();
        let view = rebind(&state, project_id, id, 2, 1, vec![ids[1], ids[1]]).await.unwrap();
        let item = &view.items[1];
        assert_eq!((item.decision.as_str(), item.risk.as_str(), item.edited_text.as_deref(), item.profile_item_ids.clone(), item.approvable), ("pending", "safe", Some("有 Kafka 实战经验"), vec![ids[1]], true));
        assert_eq!((view.status.as_str(), view.counts.pending), ("draft", 3));
        let view = put_decisions(&state, project_id, id, 1, vec![decide(2, "approved", Some("有 Kafka 实战经验"))]).await.unwrap();
        assert_eq!(view.items[1].decision, "approved");
        // 把编辑文本改掉 → 批准失败
        let err = put_decisions(&state, project_id, id, 1, vec![decide(2, "approved", Some("改了"))]).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::EvidenceStale);

        let actions: Vec<String> = audit_actions(&state, project_id).await.into_iter().map(|a| a.0).collect();
        assert_eq!(actions, ["suggestion.save", "suggestion.decide", "suggestion.rebind", "suggestion.decide"]);
    }
}
