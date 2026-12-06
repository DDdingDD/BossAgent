//! 面试报告（`finish_interview` 的 `report_json`）：解析、校验、总分与 Markdown（PRD §3.8 F-08-05、AC-08-3；ARCH §7.10）。
//! 报告内容归 Agent 所有；服务端在预览与 consume 两处拿库内事实核对——维度对齐方案、题号对齐已问集合、
//! `answer` 证据逐字来自本场回答、`profile` 证据是同方向已确认的档案项、JD 引用逐字来自岗位 JD。
//! 总分只由 Rust 计算（[`total_score`]），Agent 给的 `total_score` 一律忽略。

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::{Value, json};

use crate::error::{AppError, ErrorCode};
use crate::evidence::{self, EvidenceLookup, profile_ref, validate_bindings};
use crate::resumes::suggestions::{check_quote, collapse_ws};
use crate::workspace::safe_name;

use super::input::{array_field, bad, bad_detail, enum_field, int_field, object_field, single_line, string_list, text};
use super::plan::{DIMENSION_KEY_MAX_CHARS, Plan};
use super::{KIND_ANSWER, KIND_FOLLOWUP, KIND_QUESTION};

/// 证据来源：`answer` 回答原文（必须带 `quote`）/ `profile` 已确认档案项（必须带 `ref`）/ `to_confirm` 待确认。
pub const EVIDENCE_SOURCES: [&str; 3] = ["answer", "profile", "to_confirm"];
/// JD 对照结论；`not_applicable` 必须给出 `reason`（AC-08-3）。
pub const JD_GAP_STATUSES: [&str; 3] = ["covered", "gap", "not_applicable"];
pub const SCORE_MIN: i64 = 1;
pub const SCORE_MAX: i64 = 5;
/// 逐题点评最多条数（题量上限 10，追问不单独计题；留出余量）。
pub const QUESTIONS_MAX: usize = 30;
pub const JD_GAPS_MAX: usize = 30;
/// 字符串列表（亮点 / 参考要点 / 改进建议 / 简历建议）与每题不足的条数上限。
pub const LIST_MAX: usize = 20;
pub const POINTS_MAX: usize = 10;
/// 一条不足最多挂的证据数。
pub const EVIDENCE_MAX: usize = 5;
pub const POINT_MAX_CHARS: usize = 300;
/// 评语、亮点、参考要点、说明、改进建议、简历建议等条目的字数上限。
pub const TEXT_MAX_CHARS: usize = 500;
pub const REF_MAX_CHARS: usize = 40;

const SOURCE_ANSWER: &str = "answer";
const SOURCE_PROFILE: &str = "profile";

/// 校验时机：出票前的预览与批准后的重放。两者只在「逐题点评与已问集合不一致」时错误码不同——
/// 预览时是报告写错了（400），重放时是预览之后又问了题（409，Agent 须重读后再出票）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Preview,
    Consume,
}

/// 校验报告时用到的库内事实。
#[derive(Clone, Copy)]
pub struct ReportContext<'a> {
    /// 岗位 JD 原文。
    pub jd: &'a str,
    /// 已问题号（`kind = question` 的行，去重）。
    pub asked: &'a [i32],
    /// 本场全部回答原文（`kind = answer` 的行）。
    pub answers: &'a [String],
    pub plan: &'a Plan,
    pub lookup: &'a dyn EvidenceLookup,
}

/// 一个评估维度的评分：`key` 对应方案里的维度，`score` 1–5。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DimensionScore {
    pub key: String,
    pub score: i32,
    pub comment: String,
}

/// 一条不足的证据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Evidence {
    /// [`EVIDENCE_SOURCES`] 之一。
    pub source: String,
    /// `answer` 证据逐字引用的回答原文（空白差异不计）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    /// `profile` 证据的档案项引用，规范化为 `[P-<id>]`。
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<String>,
}

impl Evidence {
    /// `profile` 证据引用的档案项 id；其他来源或没有引用时为 `None`。
    pub fn profile_id(&self) -> Option<i64> {
        if self.source != SOURCE_PROFILE {
            return None;
        }
        self.r#ref.as_deref().and_then(ref_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Weakness {
    pub point: String,
    pub evidence: Vec<Evidence>,
}

/// 一题的点评；`question_no` 必须是本场问过的题号。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QuestionReview {
    pub question_no: i32,
    pub highlights: Vec<String>,
    pub weaknesses: Vec<Weakness>,
    pub reference_points: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JdGap {
    /// JD 原文（逐字照抄，服务端核对）。
    pub jd_quote: String,
    /// [`JD_GAP_STATUSES`] 之一。
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// 面试报告（`interview_sessions.report_json` 的规范化形态）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    /// 与方案的评估维度一一对应。
    pub dimensions: Vec<DimensionScore>,
    /// 与库内已问题号一一对应。
    pub questions: Vec<QuestionReview>,
    pub jd_gaps: Vec<JdGap>,
    pub improvements: Vec<String>,
    pub resume_suggestions: Vec<String>,
}

impl Report {
    /// 解析并规范化：只管形状与上限；与库内事实有关的核对在 [`Report::validate`]。
    pub fn from_json(v: &Value) -> Result<Report, AppError> {
        let obj = object_field(Some(v), "report_json")?;
        Ok(Self {
            dimensions: parse_dimensions(array_field(obj, "dimensions", "report_json.dimensions", true)?)?,
            questions: parse_questions(array_field(obj, "questions", "report_json.questions", true)?)?,
            jd_gaps: parse_jd_gaps(array_field(obj, "jd_gaps", "report_json.jd_gaps", true)?)?,
            improvements: string_list(array_field(obj, "improvements", "report_json.improvements", true)?, "report_json.improvements", LIST_MAX, TEXT_MAX_CHARS)?,
            resume_suggestions: string_list(array_field(obj, "resume_suggestions", "report_json.resume_suggestions", true)?, "report_json.resume_suggestions", LIST_MAX, TEXT_MAX_CHARS)?,
        })
    }

    /// 入库用的规范化 JSON（也是票据指纹的来源）。
    pub fn to_value(&self) -> Value {
        json!({
            "dimensions": self.dimensions,
            "questions": self.questions,
            "jd_gaps": self.jd_gaps,
            "improvements": self.improvements,
            "resume_suggestions": self.resume_suggestions,
        })
    }

    /// 对照库内事实校验；预览与 consume 各调用一次。
    pub fn validate(&self, ctx: &ReportContext<'_>, stage: Stage) -> Result<(), AppError> {
        // 维度 key 集合必须等于方案的（两边各自无重复）
        let plan_keys: BTreeSet<&str> = ctx.plan.dimensions.iter().map(|d| d.key.as_str()).collect();
        let report_keys: BTreeSet<&str> = self.dimensions.iter().map(|d| d.key.as_str()).collect();
        if plan_keys != report_keys {
            let missing: Vec<&str> = plan_keys.difference(&report_keys).copied().collect();
            let unknown: Vec<&str> = report_keys.difference(&plan_keys).copied().collect();
            return Err(bad_detail(
                "report_json.dimensions",
                "mismatch",
                format!("报告的评估维度必须与面试方案一致：缺少 {missing:?}，多出 {unknown:?}"),
                json!({ "missing": missing, "unknown": unknown }),
            ));
        }

        // 逐题点评的题号集合必须等于已问集合
        let asked: BTreeSet<i32> = ctx.asked.iter().copied().collect();
        let reviewed: BTreeSet<i32> = self.questions.iter().map(|q| q.question_no).collect();
        if asked != reviewed {
            let missing: Vec<i32> = asked.difference(&reviewed).copied().collect();
            let unexpected: Vec<i32> = reviewed.difference(&asked).copied().collect();
            let message = format!("报告的逐题点评必须覆盖已问的每一题：缺少 {missing:?}，多出 {unexpected:?}");
            let mut details = json!({ "field": "report_json.questions", "missing": missing, "unexpected": unexpected });
            let err = match stage {
                Stage::Preview => {
                    details["reason"] = json!("mismatch");
                    AppError::validation(message)
                }
                Stage::Consume => {
                    details["reason"] = json!("asked_changed");
                    AppError::conflict(format!("{message}；预览之后题量有变化，请用 get_interview 重读后再生成报告"))
                }
            };
            return Err(err.with_details(details));
        }

        // 证据：answer 引用必须出现在本场回答里；profile 引用统一交给 evidence 校验（同方向且已确认）
        let mut profile_refs: Vec<(i32, i64)> = Vec::new();
        for (i, q) in self.questions.iter().enumerate() {
            for (j, w) in q.weaknesses.iter().enumerate() {
                for (k, e) in w.evidence.iter().enumerate() {
                    let field = format!("report_json.questions[{i}].weaknesses[{j}].evidence[{k}]");
                    match e.source.as_str() {
                        SOURCE_ANSWER => {
                            let quote = collapse_ws(e.quote.as_deref().unwrap_or_default());
                            if !ctx.answers.iter().any(|a| collapse_ws(a).contains(&quote)) {
                                return Err(AppError::new(
                                    ErrorCode::EvidenceMissing,
                                    format!("第 {} 题的不足所引用的回答原文没有出现在本场回答里", q.question_no),
                                )
                                .with_details(json!({ "field": format!("{field}.quote"), "reason": "quote_not_in_answer", "question_no": q.question_no })));
                            }
                        }
                        SOURCE_PROFILE => profile_refs.push((q.question_no, e.profile_id().unwrap_or_default())),
                        _ => {}
                    }
                }
            }
        }
        let ids: Vec<i64> = profile_refs.iter().map(|(_, id)| *id).filter(|id| *id > 0).collect::<BTreeSet<_>>().into_iter().collect();
        if !ids.is_empty() {
            validate_bindings(&ids, ctx.lookup).map_err(|err| {
                let invalid: BTreeSet<i64> =
                    err.details["profile_item_ids"].as_array().into_iter().flatten().filter_map(Value::as_i64).collect();
                let question_no = profile_refs
                    .iter()
                    .find(|(_, id)| invalid.contains(id))
                    .or_else(|| profile_refs.first())
                    .map(|(q, _)| *q)
                    .unwrap_or_default();
                located(err, "question_no", json!(question_no))
            })?;
        }

        // JD 对照的引用必须逐字来自岗位 JD
        for (i, gap) in self.jd_gaps.iter().enumerate() {
            check_quote(ctx.jd, &gap.jd_quote, format!("report_json.jd_gaps[{i}].jd_quote"))?;
        }
        Ok(())
    }
}

/// 档案项引用：接受 `12` / `P-12` / `[P-12]`（[`profile_ref`] 的写法）。
fn ref_id(r: &str) -> Option<i64> {
    let t = r.trim();
    let t = t.strip_prefix('[').unwrap_or(t);
    let t = t.strip_prefix("P-").unwrap_or(t);
    let t = t.strip_suffix(']').unwrap_or(t);
    t.trim().parse().ok().filter(|id| *id > 0)
}

/// 把错误的定位补进 `details`（`question_no` 等）。
fn located(mut err: AppError, key: &str, value: Value) -> AppError {
    if let Some(obj) = err.details.as_object_mut() {
        obj.insert(key.to_owned(), value);
    }
    err
}

fn parse_dimensions(list: &[Value]) -> Result<Vec<DimensionScore>, AppError> {
    let mut out: Vec<DimensionScore> = Vec::with_capacity(list.len());
    for (i, v) in list.iter().enumerate() {
        let field = format!("report_json.dimensions[{i}]");
        let obj = object_field(Some(v), &field)?;
        let key = single_line(obj.get("key").unwrap_or(&Value::Null), &format!("{field}.key"), DIMENSION_KEY_MAX_CHARS)?;
        if out.iter().any(|d| d.key == key) {
            return Err(bad(&format!("{field}.key"), "duplicate", format!("维度 key 重复：{key}")));
        }
        let score = i32::try_from(int_field(obj, "score", &format!("{field}.score"), SCORE_MIN, SCORE_MAX)?).expect("score 已限制在 1–5");
        let comment = text(obj.get("comment").unwrap_or(&Value::Null), &format!("{field}.comment"), TEXT_MAX_CHARS)?;
        out.push(DimensionScore { key, score, comment });
    }
    Ok(out)
}

fn parse_questions(list: &[Value]) -> Result<Vec<QuestionReview>, AppError> {
    let field = "report_json.questions";
    if list.len() > QUESTIONS_MAX {
        return Err(bad_detail(field, "too_many", format!("{field} 最多 {QUESTIONS_MAX} 条"), json!({ "max_items": QUESTIONS_MAX })));
    }
    let mut out: Vec<QuestionReview> = Vec::with_capacity(list.len());
    for (i, v) in list.iter().enumerate() {
        let f = format!("{field}[{i}]");
        let obj = object_field(Some(v), &f)?;
        let question_no = i32::try_from(int_field(obj, "question_no", &format!("{f}.question_no"), 1, i64::from(i32::MAX))?).expect("question_no 已限制在 i32 内");
        if out.iter().any(|q| q.question_no == question_no) {
            return Err(bad(&format!("{f}.question_no"), "duplicate", format!("题号重复：{question_no}")));
        }
        let highlights = string_list(array_field(obj, "highlights", &format!("{f}.highlights"), false)?, &format!("{f}.highlights"), LIST_MAX, TEXT_MAX_CHARS)?;
        let weaknesses = parse_weaknesses(array_field(obj, "weaknesses", &format!("{f}.weaknesses"), false)?, &format!("{f}.weaknesses"))?;
        let reference_points = string_list(array_field(obj, "reference_points", &format!("{f}.reference_points"), false)?, &format!("{f}.reference_points"), LIST_MAX, TEXT_MAX_CHARS)?;
        out.push(QuestionReview { question_no, highlights, weaknesses, reference_points });
    }
    Ok(out)
}

fn parse_weaknesses(list: &[Value], field: &str) -> Result<Vec<Weakness>, AppError> {
    if list.len() > POINTS_MAX {
        return Err(bad_detail(field, "too_many", format!("{field} 最多 {POINTS_MAX} 条"), json!({ "max_items": POINTS_MAX })));
    }
    list.iter()
        .enumerate()
        .map(|(j, v)| {
            let f = format!("{field}[{j}]");
            let obj = object_field(Some(v), &f)?;
            let point = text(obj.get("point").unwrap_or(&Value::Null), &format!("{f}.point"), POINT_MAX_CHARS)?;
            let evidence = parse_evidence(array_field(obj, "evidence", &format!("{f}.evidence"), false)?, &format!("{f}.evidence"))?;
            Ok(Weakness { point, evidence })
        })
        .collect()
}

fn parse_evidence(list: &[Value], field: &str) -> Result<Vec<Evidence>, AppError> {
    if list.len() > EVIDENCE_MAX {
        return Err(bad_detail(field, "too_many", format!("{field} 最多 {EVIDENCE_MAX} 条"), json!({ "max_items": EVIDENCE_MAX })));
    }
    list.iter()
        .enumerate()
        .map(|(k, v)| {
            let f = format!("{field}[{k}]");
            let obj = object_field(Some(v), &f)?;
            let source = enum_field(obj, "source", &format!("{f}.source"), &EVIDENCE_SOURCES)?;
            let quote = match obj.get("quote") {
                None | Some(Value::Null) => None,
                Some(v) => Some(text(v, &format!("{f}.quote"), evidence::JD_QUOTE_MAX_CHARS)?),
            };
            let r#ref = match obj.get("ref") {
                None | Some(Value::Null) => None,
                Some(Value::Number(n)) => Some(n.as_i64().filter(|id| *id > 0).map(profile_ref).ok_or_else(|| bad(&format!("{f}.ref"), "invalid", format!("{f}.ref 必须是档案项 id 或其引用，如 [P-12]")))?),
                Some(v) => Some(text(v, &format!("{f}.ref"), REF_MAX_CHARS)?),
            };
            let mut out = Evidence { source, quote, r#ref };
            if out.source == SOURCE_PROFILE {
                // 规范化为稳定引用 `[P-<id>]`
                let id = out.profile_id().ok_or_else(|| {
                    bad(
                        &format!("{f}.ref"),
                        if out.r#ref.is_none() { "missing" } else { "invalid" },
                        format!("{f}.ref 不能省略：source 为 profile 的证据必须指向一个已确认的档案项，如 [P-12]"),
                    )
                })?;
                out.r#ref = Some(profile_ref(id));
            }
            if out.source == SOURCE_ANSWER && out.quote.is_none() {
                return Err(bad(
                    &format!("{f}.quote"),
                    "missing",
                    format!("{f}.quote 不能省略：source 为 answer 的证据必须逐字引用回答原文"),
                ));
            }
            Ok(out)
        })
        .collect()
}

fn parse_jd_gaps(list: &[Value]) -> Result<Vec<JdGap>, AppError> {
    let field = "report_json.jd_gaps";
    if list.len() > JD_GAPS_MAX {
        return Err(bad_detail(field, "too_many", format!("{field} 最多 {JD_GAPS_MAX} 条"), json!({ "max_items": JD_GAPS_MAX })));
    }
    let null = Value::Null;
    list.iter()
        .enumerate()
        .map(|(i, v)| {
            let f = format!("{field}[{i}]");
            let obj = object_field(Some(v), &f)?;
            let jd_quote = text(obj.get("jd_quote").unwrap_or(&null), &format!("{f}.jd_quote"), evidence::JD_QUOTE_MAX_CHARS)?;
            let status = enum_field(obj, "status", &format!("{f}.status"), &JD_GAP_STATUSES)?;
            let reason = match obj.get("reason") {
                None | Some(Value::Null) => None,
                Some(v) => Some(text(v, &format!("{f}.reason"), TEXT_MAX_CHARS)?),
            };
            if status == "not_applicable" && reason.is_none() {
                return Err(bad(&format!("{f}.reason"), "missing", format!("{f}.reason 不能省略：status 为 not_applicable 时必须说明原因")));
            }
            Ok(JdGap { jd_quote, status, reason })
        })
        .collect()
}

/// 总分 `round(Σ weight_i × score_i / 100 × 20)`（权重合计 100、评分 1–5，故范围 20–100）。
/// 报告维度与方案对不上时为 `None`。
pub fn total_score(report: &Report, plan: &Plan) -> Option<i64> {
    if report.dimensions.len() != plan.dimensions.len() {
        return None;
    }
    let mut sum = 0i64;
    for d in &report.dimensions {
        sum += i64::from(plan.dimensions.iter().find(|p| p.key == d.key)?.weight) * i64::from(d.score);
    }
    Some((sum * 20 + 50) / 100)
}

/// 报告文件名 `<id>-<safe公司>-<safe职位>-report.md`（与定制简历同一命名规则）。
pub fn file_name(id: i64, company: &str, title: &str) -> String {
    format!("{id}-{}-{}-report.md", safe_name(company, "company"), safe_name(title, "job"))
}

/// 渲染 Markdown 所需的库内事实：题干、追问与回答取自消息行，点评取自报告。
pub struct ReportSource<'a> {
    pub company: &'a str,
    pub title: &'a str,
    pub mode: &'a str,
    pub difficulty: Option<&'a str>,
    pub question_target: Option<i32>,
    /// 已问 / 已答题数（摘要口径）。
    pub asked: usize,
    pub answered: usize,
    /// 面试开始时间（`started_at`）。
    pub started_at: &'a str,
    pub plan: &'a Plan,
    /// 按题号升序；只含有题目 / 追问 / 回答的题号（题号 0 为开场）。
    pub questions: &'a [ReportQuestion<'a>],
    pub report: &'a Report,
    pub total_score: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportQuestion<'a> {
    pub question_no: i32,
    /// 该题的题目 / 追问 / 回答，按落库顺序。
    pub turns: Vec<ReportTurn<'a>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportTurn<'a> {
    /// [`KIND_QUESTION`] / [`KIND_FOLLOWUP`] / [`KIND_ANSWER`]。
    pub kind: &'a str,
    pub text: &'a str,
}

pub fn mode_label(mode: &str) -> &'static str {
    match mode {
        "comprehensive" => "综合面",
        "technical" => "技术面",
        "behavioral" => "行为面",
        "hr" => "HR 面",
        "project_deep_dive" => "项目深挖",
        _ => "面试",
    }
}

pub fn difficulty_label(difficulty: &str) -> &'static str {
    match difficulty {
        "basic" => "基础",
        "advanced" => "进阶",
        "pressure" => "压力面",
        _ => "自适应",
    }
}

pub fn status_label(status: &str) -> &'static str {
    match status {
        "covered" => "已覆盖",
        "gap" => "有缺口",
        _ => "不适用",
    }
}

/// 行内文本：空白压缩成单个空格（标题、表格单元格、列表项里不能有换行，`|` 会破坏表格）。
fn cell(text: &str) -> String {
    collapse_ws(text).replace('|', "\\|")
}

fn joined(list: &[String]) -> String {
    if list.is_empty() {
        "（无）".to_owned()
    } else {
        list.iter().map(|s| cell(s)).collect::<Vec<_>>().join("；")
    }
}

fn bullet_list(list: &[String]) -> String {
    if list.is_empty() {
        return "（无）\n\n".to_owned();
    }
    let mut out = String::new();
    for item in list {
        out.push_str(&format!("- {}\n", cell(item)));
    }
    out.push('\n');
    out
}

fn evidence_note(evidence: &[Evidence]) -> String {
    if evidence.is_empty() {
        return String::new();
    }
    let labels: Vec<String> = evidence
        .iter()
        .map(|e| match e.source.as_str() {
            SOURCE_ANSWER => format!("回答原文「{}」", e.quote.as_deref().map(cell).unwrap_or_default()),
            SOURCE_PROFILE => format!("档案 {}", e.r#ref.as_deref().unwrap_or_default()),
            _ => "待确认".to_owned(),
        })
        .collect();
    format!("（证据：{}）", labels.join("；"))
}

/// Markdown 报告：标题与概览、维度表、逐题点评（题干 / 回答 / 亮点 / 不足 / 参考要点）、JD 对照、改进建议、简历建议。
pub fn render_markdown(src: &ReportSource<'_>) -> String {
    let mut md = String::new();
    md.push_str(&format!("# 模拟面试报告 · {} · {}\n\n", src.company, src.title));
    let difficulty = src.difficulty.map(|d| format!("（{}）", difficulty_label(d))).unwrap_or_default();
    md.push_str(&format!("- 岗位：{} · {}\n", src.company, src.title));
    md.push_str(&format!("- 模式：{}{difficulty}\n", mode_label(src.mode)));
    md.push_str(&format!("- 目标题量：{} 题\n", src.question_target.map_or("—".to_owned(), |n| n.to_string())));
    md.push_str(&format!("- 实际题数：{} 题（已回答 {} 题）\n", src.asked, src.answered));
    md.push_str(&format!("- 总分：{} / 100\n", src.total_score));
    md.push_str(&format!("- 日期：{}\n\n", src.started_at.get(..10).unwrap_or(src.started_at)));

    md.push_str("## 维度评分\n\n| 维度 | 权重 | 评分（1–5） | 评语 |\n| --- | ---: | ---: | --- |\n");
    for d in &src.plan.dimensions {
        match src.report.dimensions.iter().find(|s| s.key == d.key) {
            Some(s) => md.push_str(&format!("| {} | {} | {} | {} |\n", cell(&d.name), d.weight, s.score, cell(&s.comment))),
            None => md.push_str(&format!("| {} | {} | — | — |\n", cell(&d.name), d.weight)),
        }
    }

    md.push_str("\n## 逐题点评\n\n");
    if src.questions.is_empty() {
        md.push_str("（本场没有记录到题目）\n\n");
    }
    for q in src.questions {
        let title = if q.question_no == 0 { "开场".to_owned() } else { format!("第 {} 题", q.question_no) };
        // 标题用该题的题干（没有 question 行时用第一条记录）
        let heading = q.turns.iter().position(|t| t.kind == KIND_QUESTION).or_else(|| (!q.turns.is_empty()).then_some(0));
        match heading.map(|i| &q.turns[i]) {
            Some(t) => md.push_str(&format!("### {title}　{}\n\n", cell(t.text))),
            None => md.push_str(&format!("### {title}\n\n")),
        }
        for (i, t) in q.turns.iter().enumerate() {
            if Some(i) == heading {
                continue;
            }
            match t.kind {
                KIND_FOLLOWUP => md.push_str(&format!("**追问**：{}\n\n", t.text)),
                KIND_ANSWER => {
                    for line in t.text.lines() {
                        md.push_str(&format!("> {line}\n"));
                    }
                    md.push('\n');
                }
                // 同一题号的又一条题目（标记里重复了题号）
                _ => md.push_str(&format!("**题目**：{}\n\n", t.text)),
            }
        }
        if let Some(review) = src.report.questions.iter().find(|r| r.question_no == q.question_no) {
            md.push_str("**点评**\n\n");
            md.push_str(&format!("- 亮点：{}\n", joined(&review.highlights)));
            if review.weaknesses.is_empty() {
                md.push_str("- 不足：（无）\n");
            } else {
                md.push_str("- 不足：\n");
                for w in &review.weaknesses {
                    md.push_str(&format!("  - {}{}\n", cell(&w.point), evidence_note(&w.evidence)));
                }
            }
            md.push_str(&format!("- 参考要点：{}\n\n", joined(&review.reference_points)));
        }
    }

    md.push_str("## JD 对照\n\n");
    if src.report.jd_gaps.is_empty() {
        md.push_str("（无）\n\n");
    } else {
        md.push_str("| JD 原文 | 状态 | 说明 |\n| --- | --- | --- |\n");
        for gap in &src.report.jd_gaps {
            let reason = gap.reason.as_deref().map(cell).unwrap_or_else(|| "—".to_owned());
            md.push_str(&format!("| {} | {} | {} |\n", cell(&gap.jd_quote), status_label(&gap.status), reason));
        }
        md.push('\n');
    }

    md.push_str("## 改进建议\n\n");
    md.push_str(&bullet_list(&src.report.improvements));
    md.push_str("## 简历建议\n\n");
    md.push_str(&bullet_list(&src.report.resume_suggestions));
    md
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence::EvidenceItem;

    /// 内存查询：`items` 之外的一律缺席（等同其他方向 / 已删除）。
    struct MapLookup(Vec<EvidenceItem>);

    impl EvidenceLookup for MapLookup {
        fn profile_items(&self, ids: &[i64]) -> Result<Vec<EvidenceItem>, AppError> {
            Ok(self.0.iter().filter(|i| ids.contains(&i.id)).cloned().collect())
        }
    }

    fn item(id: i64, status: &str) -> EvidenceItem {
        EvidenceItem { id, project_id: 1, status: status.into(), kind: "skill".into(), label: format!("项 {id}"), detail: json!({ "k": id }) }
    }

    fn lookup(rows: Vec<EvidenceItem>) -> MapLookup {
        MapLookup(rows)
    }

    fn plan() -> Plan {
        let keys = ["rust_basics", "concurrency", "storage", "system_design", "soft_skills"];
        Plan::from_json(
            Some(&json!({
                "dimensions": [
                    {"key": keys[0], "name": "Rust 基础", "weight": 30},
                    {"key": keys[1], "name": "并发", "weight": 25},
                    {"key": keys[2], "name": "存储", "weight": 20},
                    {"key": keys[3], "name": "系统设计", "weight": 15},
                    {"key": keys[4], "name": "表达", "weight": 10},
                ],
                "outline": keys.iter().chain(keys.iter().take(1)).map(|k| json!({"dimension": k, "topic": format!("{k} 主题")})).collect::<Vec<_>>(),
            })),
            6,
        )
        .unwrap()
    }

    /// 合法报告：5 个维度、第 1–2 题、2 条 JD 对照。
    fn valid() -> Value {
        json!({
            "dimensions": [
                {"key": "rust_basics", "score": 4, "comment": " 扎实\r\n"},
                {"key": "concurrency", "score": 3, "comment": "一般"},
                {"key": "storage", "score": 5, "comment": "很好"},
                {"key": "system_design", "score": 2, "comment": "欠缺"},
                {"key": "soft_skills", "score": 4, "comment": "清晰"},
            ],
            "questions": [
                {"question_no": 1, "highlights": ["讲清了所有权"], "weaknesses": [
                    {"point": "没提到生命周期", "evidence": [{"source": "answer", "quote": "我用 Rust 五年了"}]}
                ], "reference_points": ["结合项目讲"]},
                {"question_no": 2, "highlights": [], "weaknesses": [
                    {"point": "对 Tokio 调度理解有误", "evidence": [
                        {"source": "answer", "quote": "tokio 是抢占式的"},
                        {"source": "profile", "ref": "[P-7]"},
                        {"source": "to_confirm"}
                    ]}
                ], "reference_points": ["work-stealing"]},
            ],
            "jd_gaps": [
                {"jd_quote": "熟悉 Tokio", "status": "gap", "reason": "回答未涉及"},
                {"jd_quote": "熟悉 SQL", "status": "not_applicable", "reason": "岗位不要求"},
            ],
            "improvements": ["补 Tokio"],
            "resume_suggestions": ["加一段异步项目经历"],
        })
    }

    const JD: &str = "岗位要求：\n熟悉 Rust，熟悉  Tokio。\n熟悉 SQL 优先。";

    fn answers() -> Vec<String> {
        vec!["我用 Rust\n五年了".to_owned(), "tokio 是抢占式的，懂了吧".to_owned()]
    }

    fn ctx<'a>(jd: &'a str, asked: &'a [i32], answers: &'a [String], plan: &'a Plan, lookup: &'a dyn EvidenceLookup) -> ReportContext<'a> {
        ReportContext { jd, asked, answers, plan, lookup }
    }

    fn err(v: &Value) -> (String, String) {
        let e = Report::from_json(v).unwrap_err();
        (e.details["field"].as_str().unwrap().to_owned(), e.details["reason"].as_str().unwrap().to_owned())
    }

    #[test]
    fn report_parses_normalises_and_round_trips() {
        let report = Report::from_json(&valid()).unwrap();
        assert_eq!(report.dimensions[0].comment, "扎实");
        assert_eq!(report.questions[1].weaknesses[0].evidence[1].r#ref.as_deref(), Some("[P-7]"));
        assert_eq!(report.questions[1].weaknesses[0].evidence[1].profile_id(), Some(7));
        assert_eq!(report.questions[1].weaknesses[0].evidence[2].profile_id(), None, "非 profile 证据没有档案项 id");
        // 规范化 JSON 再解析一次得到同一份报告：票据指纹不随空白与引用写法变化
        let canonical = report.to_value();
        assert_eq!(canonical["questions"][1]["weaknesses"][0]["evidence"][1], json!({ "source": "profile", "ref": "[P-7]" }));
        assert_eq!(Report::from_json(&canonical).unwrap(), report);
        assert_eq!(report.questions[0].highlights, ["讲清了所有权"]);

        // Agent 自报的总分一律忽略；引用接受数字与几种写法；省略的子数组按空处理
        let mut v = valid();
        v["total_score"] = json!(1);
        for form in ["[P-7]", "P-7", " 7 ", "[7]"] {
            v["questions"][1]["weaknesses"][0]["evidence"][1]["ref"] = json!(form);
            assert_eq!(Report::from_json(&v).unwrap().questions[1].weaknesses[0].evidence[1].r#ref.as_deref(), Some("[P-7]"), "{form}");
        }
        v["questions"][1]["weaknesses"][0]["evidence"][1]["ref"] = json!(9);
        assert_eq!(Report::from_json(&v).unwrap().questions[1].weaknesses[0].evidence[1].profile_id(), Some(9));
        v["questions"][1]["weaknesses"] = json!([]);
        v["questions"][1]["highlights"] = Value::Null;
        v["questions"][1].as_object_mut().unwrap().remove("reference_points");
        let report = Report::from_json(&v).unwrap();
        assert!(report.questions[1].weaknesses.is_empty() && report.questions[1].highlights.is_empty() && report.questions[1].reference_points.is_empty());
        assert!(report.to_value().get("total_score").is_none());
        // covered / gap 可不带 reason
        let mut v = valid();
        v["jd_gaps"][0].as_object_mut().unwrap().remove("reason");
        assert_eq!(Report::from_json(&v).unwrap().jd_gaps[0].reason, None);
        // 空的逐题点评 / JD 对照 / 建议都是合法形状
        let empty = Report::from_json(&json!({
            "dimensions": valid()["dimensions"], "questions": [], "jd_gaps": [], "improvements": [], "resume_suggestions": []
        }))
        .unwrap();
        assert!(empty.questions.is_empty() && empty.resume_suggestions.is_empty());
    }

    #[test]
    fn shape_rules() {
        for (v, field, reason) in [
            (json!(null), "report_json", "missing"),
            (json!([]), "report_json", "invalid"),
            (json!({}), "report_json.dimensions", "missing"),
            (json!({ "dimensions": "x" }), "report_json.dimensions", "invalid"),
        ] {
            assert_eq!(err(&v), (field.to_owned(), reason.to_owned()), "{v}");
        }
        let cases: Vec<(Value, String, String)> = {
            let mut cases = Vec::new();
            // 数组元素在 path 里用下标字符串（如 "0"）
            let mut add = |path: &[&str], patch: Value, field: &str, reason: &str| {
                let mut v = valid();
                let (last, parents) = path.split_last().expect("非空路径");
                let mut cur = &mut v;
                for p in parents {
                    cur = match cur {
                        Value::Array(list) => &mut list[p.parse::<usize>().expect("数组下标")],
                        other => &mut other[*p],
                    };
                }
                match cur {
                    Value::Array(list) => list[last.parse::<usize>().expect("数组下标")] = patch,
                    other => other[last] = patch,
                }
                cases.push((v, field.to_owned(), reason.to_owned()));
            };
            add(&["dimensions", "0", "score"], json!(0), "report_json.dimensions[0].score", "invalid");
            add(&["dimensions", "0", "score"], json!(6), "report_json.dimensions[0].score", "invalid");
            add(&["dimensions", "0", "score"], json!(4.5), "report_json.dimensions[0].score", "invalid");
            add(&["dimensions", "1", "key"], json!("rust_basics"), "report_json.dimensions[1].key", "duplicate");
            add(&["dimensions", "0", "key"], json!("两\n行"), "report_json.dimensions[0].key", "multiline");
            add(&["dimensions", "0", "comment"], json!(" "), "report_json.dimensions[0].comment", "empty");
            add(&["dimensions", "0", "comment"], json!(7), "report_json.dimensions[0].comment", "invalid");
            add(&["dimensions", "0", "comment"], json!("长".repeat(TEXT_MAX_CHARS + 1)), "report_json.dimensions[0].comment", "too_long");
            add(&["questions", "0", "question_no"], json!(0), "report_json.questions[0].question_no", "invalid");
            add(&["questions", "1", "question_no"], json!(1), "report_json.questions[1].question_no", "duplicate");
            add(&["questions", "0", "question_no"], Value::Null, "report_json.questions[0].question_no", "invalid");
            add(&["questions", "0", "highlights"], json!("x"), "report_json.questions[0].highlights", "invalid");
            add(&["questions", "0", "highlights"], json!([" "]), "report_json.questions[0].highlights[0]", "empty");
            add(&["questions", "0", "highlights"], json!([7]), "report_json.questions[0].highlights[0]", "invalid");
            add(&["questions", "0", "highlights"], json!(vec!["亮点"; LIST_MAX + 1]), "report_json.questions[0].highlights", "too_many");
            add(&["questions", "0", "weaknesses"], json!("x"), "report_json.questions[0].weaknesses", "invalid");
            add(&["questions", "0", "weaknesses"], json!(vec![json!({"point": "不足"}); POINTS_MAX + 1]), "report_json.questions[0].weaknesses", "too_many");
            add(&["questions", "0", "weaknesses", "0", "point"], json!(""), "report_json.questions[0].weaknesses[0].point", "empty");
            add(&["questions", "0", "weaknesses", "0", "point"], json!("长".repeat(POINT_MAX_CHARS + 1)), "report_json.questions[0].weaknesses[0].point", "too_long");
            add(&["questions", "0", "weaknesses", "0", "evidence"], json!("x"), "report_json.questions[0].weaknesses[0].evidence", "invalid");
            add(&["questions", "0", "weaknesses", "0", "evidence"], json!([json!("x")]), "report_json.questions[0].weaknesses[0].evidence[0]", "invalid");
            add(&["questions", "0", "weaknesses", "0", "evidence"], json!([{"source": "video"}]), "report_json.questions[0].weaknesses[0].evidence[0].source", "unknown");
            add(&["questions", "0", "weaknesses", "0", "evidence"], json!([{"source": "answer"}]), "report_json.questions[0].weaknesses[0].evidence[0].quote", "missing");
            add(&["questions", "0", "weaknesses", "0", "evidence"], json!([{"source": "answer", "quote": 7}]), "report_json.questions[0].weaknesses[0].evidence[0].quote", "invalid");
            add(&["questions", "0", "weaknesses", "0", "evidence"], json!([{"source": "profile"}]), "report_json.questions[0].weaknesses[0].evidence[0].ref", "missing");
            add(&["questions", "0", "weaknesses", "0", "evidence"], json!([{"source": "profile", "ref": "abc"}]), "report_json.questions[0].weaknesses[0].evidence[0].ref", "invalid");
            add(&["questions", "0", "weaknesses", "0", "evidence"], json!([{"source": "profile", "ref": -3}]), "report_json.questions[0].weaknesses[0].evidence[0].ref", "invalid");
            add(&["questions", "0", "weaknesses", "0", "evidence"], json!([{"source": "profile", "ref": {"a": 1}}]), "report_json.questions[0].weaknesses[0].evidence[0].ref", "invalid");
            add(
                &["questions", "0", "weaknesses", "0", "evidence"],
                json!(vec![json!({"source": "to_confirm"}); EVIDENCE_MAX + 1]),
                "report_json.questions[0].weaknesses[0].evidence",
                "too_many",
            );
            add(&["jd_gaps"], json!("x"), "report_json.jd_gaps", "invalid");
            add(&["jd_gaps"], json!([json!(1)]), "report_json.jd_gaps[0]", "invalid");
            add(&["jd_gaps", "0", "jd_quote"], json!(" "), "report_json.jd_gaps[0].jd_quote", "empty");
            add(&["jd_gaps", "0", "jd_quote"], json!("长".repeat(evidence::JD_QUOTE_MAX_CHARS + 1)), "report_json.jd_gaps[0].jd_quote", "too_long");
            add(&["jd_gaps", "0", "status"], json!("maybe"), "report_json.jd_gaps[0].status", "unknown");
            add(&["jd_gaps", "0", "reason"], json!(3), "report_json.jd_gaps[0].reason", "invalid");
            add(&["improvements"], json!("x"), "report_json.improvements", "invalid");
            add(&["improvements"], json!([1]), "report_json.improvements[0]", "invalid");
            add(&["improvements"], json!(vec!["建议"; LIST_MAX + 1]), "report_json.improvements", "too_many");
            add(&["resume_suggestions"], json!({}), "report_json.resume_suggestions", "invalid");
            add(&["resume_suggestions"], json!(null), "report_json.resume_suggestions", "missing");
            cases
        };
        for (v, field, reason) in &cases {
            assert_eq!(err(v), (field.clone(), reason.clone()), "{v}");
        }
        let mut v = valid();
        v["questions"] = json!(vec![json!({"question_no": 1}); QUESTIONS_MAX + 1]);
        assert_eq!(err(&v).1, "too_many");
        let mut v = valid();
        v["jd_gaps"] = json!(vec![json!({"jd_quote": "熟悉 Rust", "status": "covered"}); JD_GAPS_MAX + 1]);
        assert_eq!(err(&v).1, "too_many");
        // not_applicable 必须给 reason
        let mut v = valid();
        v["jd_gaps"][1].as_object_mut().unwrap().remove("reason");
        assert_eq!(err(&v), ("report_json.jd_gaps[1].reason".to_owned(), "missing".to_owned()));
    }

    #[test]
    fn validate_checks_dimensions_questions_evidence_and_jd() {
        let plan = plan();
        let answers = answers();
        let asked = [1, 2];
        let confirmed = lookup(vec![item(7, "confirmed")]);
        let report = Report::from_json(&valid()).unwrap();
        report.validate(&ctx(JD, &asked, &answers, &plan, &confirmed), Stage::Preview).unwrap();
        report.validate(&ctx(JD, &asked, &answers, &plan, &confirmed), Stage::Consume).unwrap();

        // 维度集合与方案不一致
        let mut v = valid();
        v["dimensions"].as_array_mut().unwrap().pop();
        let e = Report::from_json(&v).unwrap().validate(&ctx(JD, &asked, &answers, &plan, &confirmed), Stage::Preview).unwrap_err();
        assert_eq!((e.code, e.details["field"].as_str(), e.details["reason"].as_str()), (ErrorCode::Validation, Some("report_json.dimensions"), Some("mismatch")));
        assert_eq!((e.details["missing"].clone(), e.details["unknown"].clone()), (json!(["soft_skills"]), json!([])));
        let mut v = valid();
        v["dimensions"][4]["key"] = json!("extra");
        let e = Report::from_json(&v).unwrap().validate(&ctx(JD, &asked, &answers, &plan, &confirmed), Stage::Preview).unwrap_err();
        assert_eq!((e.details["missing"].clone(), e.details["unknown"].clone()), (json!(["soft_skills"]), json!(["extra"])));

        // 逐题点评与已问集合不一致：预览 400，consume 409
        let e = report.validate(&ctx(JD, &[1, 2, 3], &answers, &plan, &confirmed), Stage::Preview).unwrap_err();
        assert_eq!((e.code, e.details["reason"].as_str(), e.details["field"].as_str()), (ErrorCode::Validation, Some("mismatch"), Some("report_json.questions")));
        assert_eq!((e.details["missing"].clone(), e.details["unexpected"].clone()), (json!([3]), json!([])));
        let e = report.validate(&ctx(JD, &[1, 2, 3], &answers, &plan, &confirmed), Stage::Consume).unwrap_err();
        assert_eq!((e.code, e.code.http_status().as_u16(), e.details["reason"].as_str()), (ErrorCode::RevConflict, 409, Some("asked_changed")));
        // 多出没问过的题号：两个阶段同样区分
        let e = report.validate(&ctx(JD, &[1], &answers, &plan, &confirmed), Stage::Preview).unwrap_err();
        assert_eq!((e.details["unexpected"].clone(), e.details["reason"].as_str()), (json!([2]), Some("mismatch")));
        assert_eq!(report.validate(&ctx(JD, &[1], &answers, &plan, &confirmed), Stage::Consume).unwrap_err().code, ErrorCode::RevConflict);

        // answer 证据：空白差异不计；没有出现在任何回答里 → 422，带题号
        let mut v = valid();
        v["questions"][0]["weaknesses"][0]["evidence"][0]["quote"] = json!("Rust   五年");
        let padded = Report::from_json(&v).unwrap();
        padded.validate(&ctx(JD, &asked, &answers, &plan, &confirmed), Stage::Preview).unwrap();
        v["questions"][0]["weaknesses"][0]["evidence"][0]["quote"] = json!("我会 Java");
        let e = Report::from_json(&v).unwrap().validate(&ctx(JD, &asked, &answers, &plan, &confirmed), Stage::Preview).unwrap_err();
        assert_eq!((e.code, e.code.http_status().as_u16(), e.details["question_no"].as_i64(), e.details["reason"].as_str()), (ErrorCode::EvidenceMissing, 422, Some(1), Some("quote_not_in_answer")));
        assert_eq!(e.details["field"], "report_json.questions[0].weaknesses[0].evidence[0].quote");

        // profile 证据：未确认 / 跨方向 → 422，定位到引用它的那一题
        let e = report.validate(&ctx(JD, &asked, &answers, &plan, &lookup(vec![item(7, "pending")])), Stage::Preview).unwrap_err();
        assert_eq!((e.code, e.details["reason"].as_str(), e.details["question_no"].as_i64(), e.details["profile_item_ids"].clone()), (ErrorCode::EvidenceNotConfirmed, Some("not_confirmed"), Some(2), json!([7])));
        let e = report.validate(&ctx(JD, &asked, &answers, &plan, &lookup(vec![])), Stage::Preview).unwrap_err();
        assert_eq!((e.code, e.details["reason"].as_str(), e.details["question_no"].as_i64()), (ErrorCode::EvidenceCrossProject, Some("other_project"), Some(2)));
        assert_eq!(report.validate(&ctx(JD, &[], &[], &plan, &confirmed), Stage::Preview).unwrap_err().details["reason"], "mismatch", "已问集合为空而报告有题");

        // JD 引用：必须逐字出现在 JD 里（空白差异不计）
        let mut v = valid();
        v["jd_gaps"][0]["jd_quote"] = json!("熟悉  Tokio");
        Report::from_json(&v).unwrap().validate(&ctx(JD, &asked, &answers, &plan, &confirmed), Stage::Preview).unwrap();
        v["jd_gaps"][0]["jd_quote"] = json!("熟悉 Kubernetes");
        let e = Report::from_json(&v).unwrap().validate(&ctx(JD, &asked, &answers, &plan, &confirmed), Stage::Preview).unwrap_err();
        assert_eq!((e.code, e.details["field"].as_str(), e.details["reason"].as_str()), (ErrorCode::Validation, Some("report_json.jd_gaps[0].jd_quote"), Some("not_in_jd")));
    }

    #[test]
    fn total_score_is_computed_from_plan_weights() {
        let plan = plan();
        let report = Report::from_json(&valid()).unwrap();
        // 30×4 + 25×3 + 20×5 + 15×2 + 10×4 = 365 → 73
        assert_eq!(total_score(&report, &plan), Some(73));
        let with = |scores: &[i64]| {
            let mut v = valid();
            for (i, s) in scores.iter().enumerate() {
                v["dimensions"][i]["score"] = json!(s);
            }
            Report::from_json(&v).unwrap()
        };
        assert_eq!(total_score(&with(&[1, 1, 1, 1, 1]), &plan), Some(20));
        assert_eq!(total_score(&with(&[5, 5, 5, 5, 5]), &plan), Some(100));
        // 四舍五入：433 → 86.6 → 87；432 → 86.4 → 86
        let keys = ["a", "b", "c", "d", "e"];
        let odd = Plan::from_json(
            Some(&json!({
                "dimensions": [
                    {"key": "a", "name": "A", "weight": 33}, {"key": "b", "name": "B", "weight": 17}, {"key": "c", "name": "C", "weight": 20},
                    {"key": "d", "name": "D", "weight": 15}, {"key": "e", "name": "E", "weight": 15},
                ],
                "outline": (0..6).map(|i| json!({"dimension": keys[i % keys.len()], "topic": "t"})).collect::<Vec<_>>(),
            })),
            6,
        )
        .unwrap();
        let mut v = valid();
        for (i, key) in keys.iter().enumerate() {
            v["dimensions"][i]["key"] = json!(key);
        }
        for (scores, expected) in [([5, 4, 4, 4, 4], 87), ([4, 4, 5, 3, 3], 78), ([3, 4, 5, 4, 3], 74)] {
            for (i, s) in scores.iter().enumerate() {
                v["dimensions"][i]["score"] = json!(s);
            }
            assert_eq!(total_score(&Report::from_json(&v).unwrap(), &odd), Some(expected), "{scores:?}");
        }
        // 维度对不上 → 不给总分
        let mut v = valid();
        v["dimensions"].as_array_mut().unwrap().pop();
        assert_eq!(total_score(&Report::from_json(&v).unwrap(), &plan), None);
    }

    #[test]
    fn file_name_sanitises_company_and_title() {
        assert_eq!(file_name(12, "字节/跳动", "Rust 后端"), "12-字节跳动-Rust 后端-report.md");
        assert_eq!(file_name(3, "  ", "Rust: 后端?"), "3-company-Rust 后端-report.md");
        assert_eq!(file_name(3, "公司", "职位"), format!("3-公司-职位-report.md"));
    }

    #[test]
    fn markdown_renders_overview_scores_reviews_and_gaps() {
        let plan = plan();
        let report = Report::from_json(&valid()).unwrap();
        let questions = vec![
            ReportQuestion {
                question_no: 1,
                turns: vec![
                    ReportTurn { kind: KIND_QUESTION, text: "请介绍一下你自己" },
                    ReportTurn { kind: KIND_ANSWER, text: "我用 Rust\n五年了" },
                    ReportTurn { kind: KIND_FOLLOWUP, text: "那生命周期呢？" },
                    ReportTurn { kind: KIND_ANSWER, text: "借用检查器" },
                ],
            },
            ReportQuestion { question_no: 2, turns: vec![ReportTurn { kind: KIND_QUESTION, text: "说说 Tokio 调度" }, ReportTurn { kind: KIND_ANSWER, text: "抢占式" }] },
        ];
        let md = render_markdown(&ReportSource {
            company: "示例科技",
            title: "Rust 后端",
            mode: "technical",
            difficulty: Some("pressure"),
            question_target: Some(6),
            asked: 2,
            answered: 2,
            started_at: "2026-12-06T08:00:00Z",
            plan: &plan,
            questions: &questions,
            report: &report,
            total_score: 73,
        });
        assert!(md.starts_with("# 模拟面试报告 · 示例科技 · Rust 后端\n\n"));
        assert!(md.contains("- 岗位：示例科技 · Rust 后端\n- 模式：技术面（压力面）\n- 目标题量：6 题\n- 实际题数：2 题（已回答 2 题）\n- 总分：73 / 100\n- 日期：2026-12-06\n"));
        assert!(md.contains("| 维度 | 权重 | 评分（1–5） | 评语 |\n| --- | ---: | ---: | --- |\n| Rust 基础 | 30 | 4 | 扎实 |\n"));
        assert!(md.contains("| 表达 | 10 | 4 | 清晰 |\n"));
        assert!(md.contains("### 第 1 题　请介绍一下你自己\n\n> 我用 Rust\n> 五年了\n\n**追问**：那生命周期呢？\n\n> 借用检查器\n\n**点评**\n\n- 亮点：讲清了所有权\n- 不足：\n  - 没提到生命周期（证据：回答原文「我用 Rust 五年了」）\n- 参考要点：结合项目讲\n"));
        assert!(md.contains("- 亮点：（无）\n- 不足：\n  - 对 Tokio 调度理解有误（证据：回答原文「tokio 是抢占式的」；档案 [P-7]；待确认）\n- 参考要点：work-stealing\n"));
        assert!(md.contains("## JD 对照\n\n| JD 原文 | 状态 | 说明 |\n| --- | --- | --- |\n| 熟悉 Tokio | 有缺口 | 回答未涉及 |\n| 熟悉 SQL | 不适用 | 岗位不要求 |\n"));
        assert!(md.ends_with("## 改进建议\n\n- 补 Tokio\n\n## 简历建议\n\n- 加一段异步项目经历\n\n"));
        assert_eq!(mode_label("hr"), "HR 面");
        assert_eq!(difficulty_label("auto"), "自适应");

        // 空报告：各段给出占位；题号 0 为开场；表格单元格里的 `|` 被转义
        let empty = Report::from_json(&json!({
            "dimensions": valid()["dimensions"], "questions": [], "jd_gaps": [], "improvements": [], "resume_suggestions": []
        }))
        .unwrap();
        let mut plan_bars = Plan::from_stored(&plan.to_value()).unwrap();
        plan_bars.dimensions[0].name = "a|b".into();
        let opening = vec![ReportQuestion { question_no: 0, turns: vec![ReportTurn { kind: KIND_FOLLOWUP, text: "先聊聊你自己" }] }];
        let md = render_markdown(&ReportSource {
            company: "示例科技",
            title: "Rust 后端",
            mode: "comprehensive",
            difficulty: None,
            question_target: Some(6),
            asked: 0,
            answered: 0,
            started_at: "2026-12-06",
            plan: &plan_bars,
            questions: &opening,
            report: &empty,
            total_score: total_score(&empty, &plan_bars).unwrap(),
        });
        assert!(md.contains("| a\\|b | 30 | 4 | 扎实 |\n"));
        assert!(md.contains("### 开场　先聊聊你自己\n\n"));
        assert!(!md.contains("（本场没有记录到题目）"), "有开场记录时不显示空占位");
        assert!(md.contains("## JD 对照\n\n（无）\n\n## 改进建议\n\n（无）\n\n## 简历建议\n\n（无）\n\n"));
        assert!(md.contains("- 模式：综合面\n"));
        assert!(md.contains("- 日期：2026-12-06\n"));
    }
}
