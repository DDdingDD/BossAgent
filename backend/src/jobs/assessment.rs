//! Agent 岗位评估（PRD F-05-02 / F-05-04、AC-05-1 / AC-05-2；ARCH §9.4）：Pi 经 MCP `save_job_assessments`
//! （两阶段确认之后）把一批岗位的匹配分析写入 `jobs.agent_assessment_json`，再由 [`crate::jobs::query::JobDetail`]
//! 的 `agent_assessment` 带给 REST 详情与对话。`covered` 只能引用本方向已确认的档案项（`"[P-<id>]"`，即 `get_profile`
//! 返回的 ref），由服务端核对；任一项校验失败只拒该项，不影响同批其余项。评估只是给人看的分析结果：
//! 不参与粗评分、排序与采集（PRD §10-5）。

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agent::models;
use crate::bus::KIND_JOBS_UPDATED;
use crate::error::AppError;
use crate::jobs::query::JobCard;
use crate::state::AppState;
use crate::storage::repos::jobs::JobRepo;
use crate::storage::repos::profile::ProfileItemRepo;
use crate::util::now_iso;

/// 每批上限（PRD：分析 ≤ 20 / 批，一次确认）。
pub const BATCH_MAX: usize = 20;
/// `gaps` / `risks` / `to_confirm` 的条数上限；`reasons` 为 1–2 条。
pub const GAPS_MAX: usize = 3;
pub const RISKS_MAX: usize = 3;
pub const TO_CONFIRM_MAX: usize = 10;
pub const REASONS_MAX: usize = 2;
/// 单条文案上限（字）。
pub const TEXT_MAX_CHARS: usize = 500;
const VERDICTS: [&str; 3] = ["recommend", "review", "skip"];

/// 落库的评估（`agent_assessment_json`），也是 REST / MCP 下发的形态。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentAssessment {
    /// recommend（推荐）/ review（可看）/ skip（不建议）
    pub verdict: String,
    /// 已覆盖的岗位要求所引用的档案项 ref（"[P-12]"），全部来自 `get_profile`
    #[serde(default)]
    pub covered: Vec<String>,
    /// 需要用户确认的问题
    #[serde(default)]
    pub to_confirm: Vec<String>,
    /// 缺口（≤ [`GAPS_MAX`] 条）
    #[serde(default)]
    pub gaps: Vec<String>,
    /// 风险：经验 / 学历 / 薪资（≤ [`RISKS_MAX`] 条）
    #[serde(default)]
    pub risks: Vec<String>,
    /// 理由（1–2 条）
    #[serde(default)]
    pub reasons: Vec<String>,
    /// 产生评估的模型（provider/modelId）；Pi 没有选定模型时为空
    #[serde(default)]
    pub model: Option<String>,
    /// 评估时间
    pub assessed_at: String,
}

/// 结论的中文名称（预览文案用）；未知取值原样返回。
pub fn verdict_label(verdict: &str) -> &str {
    match verdict {
        "recommend" => "推荐",
        "review" => "可看",
        "skip" => "不建议",
        other => other,
    }
}

/// Agent 提交的一条评估（MCP `save_job_assessments` 的 `assessments[]` 元素）。
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct NewAssessment {
    /// 岗位 id（search_jobs / get_job 返回的 id）
    pub job_id: i64,
    /// 结论：recommend（推荐）/ review（可看）/ skip（不建议）
    pub verdict: String,
    /// 已覆盖的岗位要求所引用的档案项 ref（如 "[P-12]"），只能来自 get_profile 返回的 ref
    #[serde(default)]
    pub covered: Vec<String>,
    /// 需要用户确认的问题（最多 10 条）
    #[serde(default)]
    pub to_confirm: Vec<String>,
    /// 缺口（最多 3 条）
    #[serde(default)]
    pub gaps: Vec<String>,
    /// 风险：经验 / 学历 / 薪资（最多 3 条）
    #[serde(default)]
    pub risks: Vec<String>,
    /// 理由（1–2 条）
    pub reasons: Vec<String>,
}

/// 字段级校验通过的评估：文案已去首尾空白并丢弃空条目，`covered` 解析为档案项 id（保持顺序、去重）。
#[derive(Debug, Clone, PartialEq)]
pub struct CheckedAssessment {
    pub job_id: i64,
    pub verdict: String,
    pub covered: Vec<i64>,
    pub to_confirm: Vec<String>,
    pub gaps: Vec<String>,
    pub risks: Vec<String>,
    pub reasons: Vec<String>,
}

/// `[P-<id>]` → 档案项 id；其他写法一律不接受。
pub fn parse_ref(raw: &str) -> Option<i64> {
    let inner = raw.trim().strip_prefix("[P-")?.strip_suffix(']')?;
    if inner.is_empty() || !inner.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    inner.parse().ok().filter(|id| *id > 0)
}

/// 文案列表：去首尾空白、丢弃空条目；条数或字数超限 → 400。
fn texts(field: &str, raw: &[String], max_items: usize) -> Result<Vec<String>, AppError> {
    let mut out = Vec::new();
    for text in raw {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        if text.chars().count() > TEXT_MAX_CHARS {
            return Err(AppError::validation(format!("{field} 每条最多 {TEXT_MAX_CHARS} 字")));
        }
        out.push(text.to_owned());
    }
    if out.len() > max_items {
        return Err(AppError::validation(format!("{field} 最多 {max_items} 条")));
    }
    Ok(out)
}

/// 字段级校验（不查库）：岗位归属与引用是否已确认另由 [`plan`] / [`save`] 核对。
pub fn check(a: &NewAssessment) -> Result<CheckedAssessment, AppError> {
    if a.job_id <= 0 {
        return Err(AppError::validation("job_id 必须是正整数"));
    }
    let verdict = a.verdict.trim().to_ascii_lowercase();
    if !VERDICTS.contains(&verdict.as_str()) {
        return Err(AppError::validation(format!("verdict 必须是 {} 之一", VERDICTS.join(" / "))));
    }
    let mut covered = Vec::new();
    let mut seen = HashSet::new();
    for r in &a.covered {
        let Some(id) = parse_ref(r) else {
            return Err(AppError::validation("covered 只接受 [P-<id>] 形式的档案项引用（来自 get_profile 的 ref）"));
        };
        if seen.insert(id) {
            covered.push(id);
        }
    }
    let reasons = texts("reasons", &a.reasons, REASONS_MAX)?;
    if reasons.is_empty() {
        return Err(AppError::validation("reasons 至少 1 条"));
    }
    Ok(CheckedAssessment {
        job_id: a.job_id,
        verdict,
        covered,
        to_confirm: texts("to_confirm", &a.to_confirm, TO_CONFIRM_MAX)?,
        gaps: texts("gaps", &a.gaps, GAPS_MAX)?,
        risks: texts("risks", &a.risks, RISKS_MAX)?,
        reasons,
    })
}

impl CheckedAssessment {
    /// 落库 / 下发形态；`covered` 还原为 `[P-<id>]`。
    pub fn assessment(&self, model: Option<&str>, assessed_at: &str) -> AgentAssessment {
        AgentAssessment {
            verdict: self.verdict.clone(),
            covered: self.covered.iter().map(|id| format!("[P-{id}]")).collect(),
            to_confirm: self.to_confirm.clone(),
            gaps: self.gaps.clone(),
            risks: self.risks.clone(),
            reasons: self.reasons.clone(),
            model: model.map(str::to_owned),
            assessed_at: assessed_at.to_owned(),
        }
    }
}

/// 通过全部校验的一项：岗位卡片 + 规范化后的评估；`index` 是 `assessments` 里的下标。
#[derive(Debug, Clone)]
pub struct Planned {
    pub index: usize,
    pub job: JobCard,
    pub assessment: CheckedAssessment,
}

/// 被拒的一项。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AssessmentRejection {
    /// `assessments` 里的下标
    pub index: usize,
    pub reason: String,
}

/// 一批评估的校验结果（预览与写入共用）。
#[derive(Debug, Default)]
pub struct AssessmentPlan {
    pub accepted: Vec<Planned>,
    pub rejected: Vec<AssessmentRejection>,
}

impl AssessmentPlan {
    /// 一项都没通过 → 400（`details.reason = all_rejected`，逐项列出原因）。
    fn ensure_some_accepted(&self) -> Result<(), AppError> {
        if self.accepted.is_empty() {
            return Err(AppError::validation("整批评估都未通过，没有可写入的项")
                .with_details(json!({ "reason": "all_rejected", "rejected": self.rejected })));
        }
        Ok(())
    }
}

/// 字段级校验的一项：通过（下标 + 规范化结果）或被拒。
type CheckedItem = Result<(usize, CheckedAssessment), AssessmentRejection>;

/// 批大小 + 逐项字段级校验：失败的项先记下（下标 + 原因），交给库内核对一并汇总。
fn check_batch(batch: &[NewAssessment]) -> Result<Vec<CheckedItem>, AppError> {
    if batch.is_empty() || batch.len() > BATCH_MAX {
        return Err(AppError::validation(format!("assessments 每批 1–{BATCH_MAX} 条")));
    }
    Ok(batch
        .iter()
        .enumerate()
        .map(|(index, a)| match check(a) {
            Ok(checked) => Ok((index, checked)),
            Err(e) => Err(AssessmentRejection { index, reason: e.message }),
        })
        .collect())
}

/// 连接内核对：岗位须属于本方向；`covered` 须全部是已确认档案；同一岗位在本批只保留第一条。
fn check_in_conn(
    conn: &rusqlite::Connection,
    project_id: i64,
    checked: Vec<CheckedItem>,
) -> rusqlite::Result<AssessmentPlan> {
    let mut plan = AssessmentPlan::default();
    let mut pending: Vec<(usize, CheckedAssessment)> = Vec::new();
    for item in checked {
        match item {
            Ok(pair) => pending.push(pair),
            Err(rejection) => plan.rejected.push(rejection),
        }
    }
    let job_ids: Vec<i64> = pending.iter().map(|(_, a)| a.job_id).collect();
    let jobs: HashMap<i64, _> =
        JobRepo::list_by_ids(conn, project_id, &job_ids)?.into_iter().map(|j| (j.id, j)).collect();
    let covered_ids: Vec<i64> =
        pending.iter().flat_map(|(_, a)| a.covered.iter().copied()).collect::<HashSet<_>>().into_iter().collect();
    let confirmed: HashSet<i64> = ProfileItemRepo::get_many(conn, project_id, &covered_ids)?
        .into_iter()
        .filter(|i| i.status == "confirmed")
        .map(|i| i.id)
        .collect();
    let mut seen: HashSet<i64> = HashSet::new();
    for (index, a) in pending {
        let rejection = |reason: String| AssessmentRejection { index, reason };
        if !seen.insert(a.job_id) {
            plan.rejected.push(rejection("与本批前面一项的岗位重复".into()));
            continue;
        }
        let Some(job) = jobs.get(&a.job_id) else {
            plan.rejected.push(rejection("岗位不存在或不属于当前方向".into()));
            continue;
        };
        let missing: Vec<String> =
            a.covered.iter().filter(|id| !confirmed.contains(id)).map(|id| format!("[P-{id}]")).collect();
        if !missing.is_empty() {
            plan.rejected
                .push(rejection(format!("{} 不是已确认的档案项，只能引用 get_profile 返回的项", missing.join("、"))));
            continue;
        }
        plan.accepted.push(Planned { index, job: JobCard::from(job.clone()), assessment: a });
    }
    plan.rejected.sort_by_key(|r| r.index);
    Ok(plan)
}

/// 预览用：按当前库校验整批（岗位归属、引用已确认），不写入；一项都没通过 → 400。
pub async fn plan(state: &AppState, project_id: i64, batch: &[NewAssessment]) -> Result<AssessmentPlan, AppError> {
    let checked = check_batch(batch)?;
    let plan = state.db.with_conn(move |c| check_in_conn(c, project_id, checked)).await?;
    plan.ensure_some_accepted()?;
    Ok(plan)
}

/// 一批写入的结果。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SavedAssessments {
    /// 写入成功的岗位 id（按提交顺序）
    pub saved: Vec<i64>,
    /// 被拒的项（不影响其余项）
    pub rejected: Vec<AssessmentRejection>,
}

/// 写入一批评估：校验口径与 [`plan`] 相同（按当前库），通过的项在同一事务里落库；审计 `agent.assessment.save`
/// 并发布 `jobs.updated{reason:"assessment"}`。
pub async fn save(state: &AppState, project_id: i64, batch: &[NewAssessment]) -> Result<SavedAssessments, AppError> {
    let checked = check_batch(batch)?;
    let model = state.pi.snapshot().model.as_ref().and_then(models::model_ref);
    let ts = now_iso();
    let (plan, written) = state
        .db
        .with_conn({
            let (model, ts) = (model.clone(), ts.clone());
            move |c| {
                let plan = check_in_conn(c, project_id, checked)?;
                let rows: Vec<(i64, Value)> = plan
                    .accepted
                    .iter()
                    .map(|p| (p.assessment.job_id, json!(p.assessment.assessment(model.as_deref(), &ts))))
                    .collect();
                Ok((plan, JobRepo::update_assessments(c, project_id, &rows)?))
            }
        })
        .await?;
    plan.ensure_some_accepted()?;
    let saved: Vec<i64> = plan.accepted.iter().map(|p| p.assessment.job_id).collect();
    debug_assert_eq!(written, saved.len(), "每个通过校验的岗位恰好写一行");
    state
        .audit
        .record(
            "agent.assessment.save",
            None,
            Some(project_id),
            None,
            "ok",
            json!({
                "job_ids": saved,
                "count": written,
                "rejected": plan.rejected.iter().map(|r| r.index).collect::<Vec<_>>(),
                "model": model,
            }),
        )
        .await?;
    state.bus.publish(
        KIND_JOBS_UPDATED,
        Some(project_id),
        json!({ "reason": "assessment", "inserted": 0, "updated": written, "rejected": 0 }),
    );
    Ok(SavedAssessments { saved, rejected: plan.rejected })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(job_id: i64, verdict: &str, covered: &[&str], reasons: &[&str]) -> NewAssessment {
        NewAssessment {
            job_id,
            verdict: verdict.into(),
            covered: covered.iter().map(|s| s.to_string()).collect(),
            to_confirm: Vec::new(),
            gaps: Vec::new(),
            risks: Vec::new(),
            reasons: reasons.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn refs_are_strict_and_fields_are_normalised() {
        for (raw, expected) in [
            ("[P-12]", Some(12)),
            (" [P-1] ", Some(1)),
            ("[P-0]", None),
            ("[P-]", None),
            ("P-12", None),
            ("[p-12]", None),
            ("[P-1-2]", None),
            ("[P-99999999999999999999]", None),
        ] {
            assert_eq!(parse_ref(raw), expected, "{raw}");
        }

        let mut a = raw(7, " Recommend ", &["[P-2]", "[P-2]", " [P-9] "], &["  技能匹配 ", ""]);
        a.gaps = vec!["  ".into(), " 缺少 Kubernetes 经验 ".into()];
        a.risks = vec!["薪资低于预期".into()];
        a.to_confirm = vec!["是否接受出差？".into()];
        let checked = check(&a).unwrap();
        assert_eq!(
            checked,
            CheckedAssessment {
                job_id: 7,
                verdict: "recommend".into(),
                covered: vec![2, 9],
                to_confirm: vec!["是否接受出差？".into()],
                gaps: vec!["缺少 Kubernetes 经验".into()],
                risks: vec!["薪资低于预期".into()],
                reasons: vec!["技能匹配".into()],
            }
        );
        // 落库形态：ref 还原、模型可空、时间透传；再解析回来一致
        let stored =
            serde_json::to_value(checked.assessment(Some("anthropic/claude-sonnet-5"), "2026-12-05T10:00:00+08:00"))
                .unwrap();
        assert_eq!(
            stored,
            json!({
                "verdict": "recommend", "covered": ["[P-2]", "[P-9]"], "to_confirm": ["是否接受出差？"],
                "gaps": ["缺少 Kubernetes 经验"], "risks": ["薪资低于预期"], "reasons": ["技能匹配"],
                "model": "anthropic/claude-sonnet-5", "assessed_at": "2026-12-05T10:00:00+08:00",
            })
        );
        assert_eq!(
            serde_json::from_value::<AgentAssessment>(stored.clone()).unwrap(),
            checked.assessment(Some("anthropic/claude-sonnet-5"), "2026-12-05T10:00:00+08:00")
        );
        assert!(checked.assessment(None, "t").model.is_none());

        // 空列表都合法：只有 reasons 至少 1 条
        check(&raw(1, "skip", &[], &["x"])).unwrap();
        for (a, message) in [
            (raw(0, "recommend", &[], &["x"]), "job_id 必须是正整数"),
            (raw(1, "strong", &[], &["x"]), "verdict 必须是 recommend / review / skip 之一"),
            (raw(1, "review", &["P-1"], &["x"]), "covered 只接受 [P-<id>] 形式的档案项引用（来自 get_profile 的 ref）"),
            (raw(1, "review", &[], &["  "]), "reasons 至少 1 条"),
            (raw(1, "review", &[], &["一", "二", "三"]), "reasons 最多 2 条"),
        ] {
            assert_eq!(check(&a).unwrap_err().message, message);
        }
        let mut a = raw(1, "skip", &[], &["x"]);
        a.gaps = vec!["a".into(), "b".into(), "c".into(), "d".into()];
        assert_eq!(check(&a).unwrap_err().message, "gaps 最多 3 条");
        a.gaps = vec!["长".repeat(TEXT_MAX_CHARS + 1)];
        assert_eq!(check(&a).unwrap_err().message, "gaps 每条最多 500 字");
        a.gaps = Vec::new();
        a.risks = vec!["r".into(), "r".into(), "r".into(), "r".into()];
        assert_eq!(check(&a).unwrap_err().message, "risks 最多 3 条");
        a.risks = Vec::new();
        a.to_confirm = vec!["q".into(); TO_CONFIRM_MAX + 1];
        assert_eq!(check(&a).unwrap_err().message, "to_confirm 最多 10 条");
    }

    #[test]
    fn stored_assessments_parse_leniently() {
        let full: AgentAssessment = serde_json::from_value(json!({ "verdict": "review", "assessed_at": "t" })).unwrap();
        assert_eq!(
            (full.covered, full.reasons, full.model.clone()),
            (Vec::<String>::new(), Vec::<String>::new(), None)
        );
        // 缺结论 / 时间、结论类型不符、列表不是数组 → 按没有评估处理
        for bad in [
            json!({ "verdict": "review" }),
            json!({ "assessed_at": "t" }),
            json!({ "verdict": 1, "assessed_at": "t" }),
            json!({ "verdict": "review", "assessed_at": "t", "covered": "[P-1]" }),
            json!("x"),
        ] {
            assert!(serde_json::from_value::<AgentAssessment>(bad.clone()).is_err(), "{bad}");
        }
        assert_eq!(
            (verdict_label("recommend"), verdict_label("review"), verdict_label("skip"), verdict_label("other")),
            ("推荐", "可看", "不建议", "other")
        );
    }
}
