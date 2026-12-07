//! 模拟面试（PRD §3.8；ARCH §6.6、§7.10、§10.2；ADR-030）：针对某个岗位，由 Agent 扮演面试官做多轮问答，结束后产出报告。
//!
//! - 生命周期：`create_interview`（MCP 两段确认）创建即 `active`，绑定创建时所在的 Pi 会话；`finish_interview`（同样两段确认）
//!   校验报告后置 `completed` 并落盘 Markdown；放弃 / 自动中止置 `aborted`（问答保留、不生成报告）。
//! - 问答由 [`capture`] 从 Pi 事件流自动落库，只认绑定在当前 Pi 会话上的 `active` 面试；对话页的快捷动作（[`action`]）与
//!   「转入简历建议」（[`to_suggestions`]）只向 Agent 发系统提示，不替它写报告或草案。
//! - 方案与报告的内容归 Agent 所有：[`plan`] 与 [`report`] 只管形状、约束与库内事实核对。`outline` 不出 REST / 界面，
//!   `total_score` 只由 Rust 计算。
//! - 同一方向的同一 Pi 会话至多一场 active 面试（部分唯一索引 `interview_sessions_active_pi` 兜底）；改状态的数据库写入
//!   经 `state.interview_lock` 串行。快捷动作（[`action`]）持锁直到提示被 Pi 收下（`pi.prompt` 只等 Pi 接受这条消息，
//!   不等它回答），所以「写系统行 + 发提示」之间不会被并发的完成 / 中止插队。

use std::collections::BTreeSet;

use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json};

use crate::agent::PiSnapshot;
use crate::bus::KIND_INTERVIEW_UPDATE;
use crate::error::{AppError, ErrorCode};
use crate::evidence;
use crate::resumes::suggestions::JobBrief;
use crate::resumes::tailored;
use crate::state::AppState;
use crate::storage::repos::interviews::{
    ABORTED, ACTIVE, COMPLETED, InterviewCounts, InterviewRepo, InterviewRow, MessageRow, is_active_unique_violation,
};
use crate::storage::repos::jobs::{JobRepo, JobRow};
use crate::util::now_iso;

use self::plan::{CreateInput, Dimension, OutlineItem, Plan};
use self::report::{Report, ReportContext, ReportQuestion, ReportTurn, Stage};

pub mod capture;
pub mod plan;
pub mod report;

mod input;

/// `interview_messages.role`：面试官（Agent）/ 候选人（用户）/ 系统（界面发起的提示与跳过）。
pub const ROLE_INTERVIEWER: &str = "interviewer";
pub const ROLE_CANDIDATE: &str = "candidate";
pub const ROLE_SYSTEM: &str = "system";
/// `interview_messages.kind`。
pub const KIND_QUESTION: &str = "question";
pub const KIND_ANSWER: &str = "answer";
pub const KIND_FOLLOWUP: &str = "followup";
pub const KIND_HINT: &str = "hint";
pub const KIND_SKIP: &str = "skip";
pub const KIND_SUMMARY: &str = "summary";

/// 列表最多返回条数。
pub const LIST_MAX: usize = 100;
/// 岗位关联（`related.interviews`）最多条数。
pub const RELATED_MAX: usize = 20;

pub const AUDIT_CREATE: &str = "interview.create";
pub const AUDIT_FINISH: &str = "interview.finish";
pub const AUDIT_ABORT: &str = "interview.abort";
pub const AUDIT_ACTION: &str = "interview.action";
pub const AUDIT_TO_SUGGESTIONS: &str = "interview.to_suggestions";

/// 对话页快捷动作（`POST /api/interviews/:id/action`）：只向 Agent 发一条系统提示，面试保持 `active`，
/// 直到 `finish_interview` 的票据被消费。`hint` / `skip` 另写一行 `role = system` 的消息——那是界面发起的动作，不是候选人打的字。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// 请面试官就当前这一题给提示。
    Hint,
    /// 请面试官不再追问，直接提出下一题。
    Next,
    /// 用户跳过当前这一题。
    Skip,
    /// 请面试官生成报告并调用 `finish_interview`（仍需用户确认）。
    Finish,
}

/// 快捷动作的系统提示：都以 `[BossAgent 面试：…]` 开头，所以不会被记为候选人的回答（`is_system_prompt`）。
pub const PROMPT_HINT: &str = "[BossAgent 面试：提示] 请就当前这一题给出提示：以【提示】开头，点一下思路即可，不要直接给出答案。";
pub const PROMPT_NEXT: &str = "[BossAgent 面试：下一题] 用户请你不要再追问，直接以【第{n}题】提出下一题。";
pub const PROMPT_SKIP: &str = "[BossAgent 面试：跳过] 用户跳过了当前这一题，请不要点评它，直接以【第{n}题】继续。";
pub const PROMPT_FINISH: &str =
    "[BossAgent 面试：结束] 面试到此结束：请按 mock-interview 技能用 get_interview 重读本场问答、生成报告并调用 finish_interview（需要用户确认）。";
/// 「转入简历建议」发给 Agent 的提示词正文；`{id}` 为面试 id，发送时在末尾追加岗位引用行（[`pinned_line`]）。
pub const PROMPT_TO_SUGGESTIONS: &str = "请按 tailor-resume 技能，依据这场面试的报告（get_interview，面试 id {id}）里的简历建议，为该岗位生成简历建议草案：调用 save_resume_suggestions（需要用户确认）。";
/// 快捷动作写入的消息行正文（`role = system`）。
pub const SYSTEM_HINT_TEXT: &str = "[BossAgent 面试：提示]";
pub const SYSTEM_SKIP_TEXT: &str = "[BossAgent 面试：跳过]";

impl Action {
    pub fn parse(kind: &str) -> Option<Self> {
        match kind.trim() {
            "hint" => Some(Self::Hint),
            "next" => Some(Self::Next),
            "skip" => Some(Self::Skip),
            "finish" => Some(Self::Finish),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hint => "hint",
            Self::Next => "next",
            Self::Skip => "skip",
            Self::Finish => "finish",
        }
    }

    /// 面试官还没提出过题目时不可用（结束面试随时可以）。
    pub fn needs_question(self) -> bool {
        !matches!(self, Self::Finish)
    }

    /// 该动作写入的消息行 `(kind, 正文)`；`next` / `finish` 不写行。
    pub fn system_row(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Hint => Some((KIND_HINT, SYSTEM_HINT_TEXT)),
            Self::Skip => Some((KIND_SKIP, SYSTEM_SKIP_TEXT)),
            Self::Next | Self::Finish => None,
        }
    }

    /// 发给 Agent 的提示词；`n` 为下一题的题号（库内最后题号 + 1）。
    pub fn prompt(self, last_question_no: i32) -> String {
        let text = match self {
            Self::Hint => PROMPT_HINT,
            Self::Next => PROMPT_NEXT,
            Self::Skip => PROMPT_SKIP,
            Self::Finish => PROMPT_FINISH,
        };
        text.replacen("{n}", &(last_question_no.saturating_add(1)).to_string(), 1)
    }
}

/// 面试状态（`interview_sessions.status`）：进行中 / 已完成（带报告）/ 已中止（问答保留、无报告）。
pub const STATUS_ACTIVE: &str = ACTIVE;
pub const STATUS_COMPLETED: &str = COMPLETED;
pub const STATUS_ABORTED: &str = ABORTED;
/// 全部状态取值（列表筛选）。
pub const STATUSES: [&str; 3] = [ACTIVE, COMPLETED, ABORTED];

/// 摘要（列表 / 事件载荷 / 岗位关联共用）。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct InterviewSummary {
    pub id: i64,
    pub project_id: i64,
    pub job_id: i64,
    pub job: JobBrief,
    /// [`plan::MODES`] 之一。
    pub mode: String,
    pub difficulty: Option<String>,
    pub question_target: Option<i32>,
    /// `active` / `completed` / `aborted`。
    pub status: String,
    /// 创建时绑定的 Pi 会话 id；捕获与快捷动作只认它。
    pub pi_session_id: String,
    /// 已问题数（`kind = question` 的去重题号数，AC-08-1 口径）。
    pub asked: i64,
    /// 有回答行的题号数。
    pub answered: i64,
    /// 用户主动请求提示的次数（`role = system` 且 `kind = hint`）。
    pub hint_count: i64,
    pub skip_count: i64,
    /// 完成后的总分（20–100），由 Rust 按方案权重计算；未完成 / 已中止为 `null`。
    pub total_score: Option<i64>,
    pub started_at: String,
    pub ended_at: Option<String>,
}

impl InterviewSummary {
    pub fn new(row: &InterviewRow, job: Option<&JobRow>, counts: InterviewCounts) -> Self {
        let job = job.map(JobBrief::from).unwrap_or_else(|| JobBrief {
            id: row.job_id,
            title: "岗位已删除".to_owned(),
            company: String::new(),
            city: String::new(),
            salary_text: String::new(),
        });
        // 总分读时按库内报告与方案重算，不落库
        let total_score = row.report_json.as_ref().and_then(|v| {
            let report = Report::from_json(v).ok()?;
            report::total_score(&report, &Plan::from_stored(&row.plan_json).ok()?)
        });
        Self {
            id: row.id,
            project_id: row.project_id,
            job_id: row.job_id,
            job,
            mode: row.mode.clone(),
            difficulty: row.difficulty.clone(),
            question_target: row.question_target,
            status: row.status.clone(),
            pi_session_id: row.pi_session_id.clone(),
            asked: counts.asked,
            answered: counts.answered,
            hint_count: counts.hint_count,
            skip_count: counts.skip_count,
            total_score,
            started_at: row.started_at.clone(),
            ended_at: row.ended_at.clone(),
        }
    }
}

/// 方案视图：`outline`（逐题主题）只回给 Agent。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PlanView {
    pub dimensions: Vec<Dimension>,
    pub based_on_resume: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outline: Option<Vec<OutlineItem>>,
}

/// 报告视图：规范化报告 + Rust 计算的总分 + 报告文件路径（相对 `<HOME>`）。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ReportView {
    #[serde(flatten)]
    pub report: Report,
    pub total_score: i64,
    pub file_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MessageView {
    pub id: i64,
    /// [`ROLE_INTERVIEWER`] / [`ROLE_CANDIDATE`] / [`ROLE_SYSTEM`]。
    pub role: String,
    /// `question` / `answer` / `followup` / `hint` / `skip` / `summary`。
    pub kind: String,
    pub question_no: i32,
    pub content: String,
    pub created_at: String,
}

impl From<&MessageRow> for MessageView {
    fn from(m: &MessageRow) -> Self {
        Self { id: m.id, role: m.role.clone(), kind: m.kind.clone(), question_no: m.question_no, content: m.content.clone(), created_at: m.created_at.clone() }
    }
}

/// 详情（REST / MCP 共用）。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct InterviewDetail {
    #[serde(flatten)]
    pub summary: InterviewSummary,
    pub plan: PlanView,
    pub report: Option<ReportView>,
    pub messages: Vec<MessageView>,
}

// ---------- 单连接内的读取与校验（领域函数与 MCP 预览共用） ----------

fn internal_json(what: &str, e: AppError) -> AppError {
    AppError::internal(format!("库内{what}与当前形态不符：{}", e.message))
}

/// 方向内的面试记录；没有（他方向 / 不存在）为 `None`。
pub(crate) fn row_in_conn(c: &Connection, project_id: i64, id: i64) -> rusqlite::Result<Option<InterviewRow>> {
    InterviewRepo::get(c, project_id, id)
}

/// 面试所属岗位（方向内）；岗位已删除 → 404。
fn job_of(c: &Connection, row: &InterviewRow) -> Result<JobRow, AppError> {
    JobRepo::get(c, row.job_id)?
        .filter(|j| j.project_id == row.project_id)
        .ok_or_else(|| AppError::not_found("岗位不存在"))
}

pub(crate) fn summary_of(c: &Connection, row: &InterviewRow) -> rusqlite::Result<InterviewSummary> {
    let job = JobRepo::get(c, row.job_id)?.filter(|j| j.project_id == row.project_id);
    Ok(InterviewSummary::new(row, job.as_ref(), InterviewRepo::counts(c, row.id)?))
}

/// 一批行的摘要：岗位与计数各批量取一次。
pub(crate) fn summaries(c: &Connection, project_id: i64, rows: &[InterviewRow]) -> rusqlite::Result<Vec<InterviewSummary>> {
    let job_ids: Vec<i64> = rows.iter().map(|r| r.job_id).collect::<BTreeSet<_>>().into_iter().collect();
    let jobs = JobRepo::list_by_ids(c, project_id, &job_ids)?;
    let counts = InterviewRepo::counts_many(c, &rows.iter().map(|r| r.id).collect::<Vec<_>>())?;
    Ok(rows
        .iter()
        .map(|row| InterviewSummary::new(row, jobs.iter().find(|j| j.id == row.job_id), counts.get(&row.id).copied().unwrap_or_default()))
        .collect())
}

/// 某岗位的面试摘要（`related.interviews`），最新在前。
pub(crate) fn job_summaries(c: &Connection, project_id: i64, job: &JobRow) -> rusqlite::Result<Vec<InterviewSummary>> {
    summaries(c, project_id, &InterviewRepo::list(c, project_id, Some(job.id), None, RELATED_MAX)?)
}

fn detail_of(c: &Connection, row: &InterviewRow, with_outline: bool) -> Result<InterviewDetail, AppError> {
    let summary = summary_of(c, row)?;
    let plan = Plan::from_stored(&row.plan_json).map_err(|e| internal_json("面试方案", e))?;
    let report = match &row.report_json {
        Some(v) if row.status == COMPLETED => {
            let report = Report::from_json(v).map_err(|e| internal_json("面试报告", e))?;
            Some(ReportView { total_score: summary.total_score.unwrap_or_default(), file_path: row.report_path.clone(), report })
        }
        _ => None,
    };
    let messages = InterviewRepo::messages(c, row.project_id, row.id)?;
    Ok(InterviewDetail {
        summary,
        plan: PlanView { dimensions: plan.dimensions, based_on_resume: plan.based_on_resume, outline: with_outline.then_some(plan.outline) },
        report,
        messages: messages.iter().map(MessageView::from).collect(),
    })
}

/// 详情；他方向 / 不存在 → 404。`with_outline` 只对 Agent（MCP `get_interview`）为真。
pub(crate) fn load_detail(c: &Connection, project_id: i64, id: i64, with_outline: bool) -> Result<InterviewDetail, AppError> {
    let row = row_in_conn(c, project_id, id)?.ok_or_else(|| AppError::not_found("面试不存在"))?;
    detail_of(c, &row, with_outline)
}

/// 库内事实：已问题号（升序去重）与全部回答原文。
fn asked_and_answers(messages: &[MessageRow]) -> (Vec<i32>, Vec<String>) {
    let asked = messages.iter().filter(|m| m.kind == KIND_QUESTION).map(|m| m.question_no).collect::<BTreeSet<_>>().into_iter().collect();
    let answers = messages.iter().filter(|m| m.kind == KIND_ANSWER).map(|m| m.content.clone()).collect();
    (asked, answers)
}

/// 按题号分组的题目 / 追问 / 回答（Markdown 报告用），题号升序。
pub(crate) fn report_questions(messages: &[MessageRow]) -> Vec<ReportQuestion<'_>> {
    let is_turn = |m: &&MessageRow| matches!(m.kind.as_str(), KIND_QUESTION | KIND_FOLLOWUP | KIND_ANSWER);
    messages
        .iter()
        .filter(is_turn)
        .map(|m| m.question_no)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|n| ReportQuestion {
            question_no: n,
            turns: messages.iter().filter(|m| m.question_no == n && is_turn(m)).map(|m| ReportTurn { kind: m.kind.as_str(), text: m.content.as_str() }).collect(),
        })
        .collect()
}

/// 完成前的报告校验（预览与 consume 各一次）并顺手渲染 Markdown：面试须 active，报告须通过库内事实核对。
/// 返回 `(岗位, Markdown, 文件名)`。
pub(crate) fn validate_report(c: &Connection, row: &InterviewRow, current_session: Option<&str>, report: &Report, stage: Stage) -> Result<(JobRow, String, String), AppError> {
    if row.status != ACTIVE {
        return Err(action_disabled("面试已不在进行中，无法提交报告"));
    }
    if current_session != Some(row.pi_session_id.as_str()) {
        return Err(action_disabled("面试所在的 Agent 会话不是当前会话，无法提交报告"));
    }
    let job = job_of(c, row)?;
    let plan = Plan::from_stored(&row.plan_json).map_err(|e| internal_json("面试方案", e))?;
    let messages = InterviewRepo::messages(c, row.project_id, row.id)?;
    let (asked, answers) = asked_and_answers(&messages);
    let lookup = evidence::DbLookup { conn: c, project_id: row.project_id };
    report.validate(&ReportContext { jd: &job.description, asked: &asked, answers: &answers, plan: &plan, lookup: &lookup }, stage)?;
    let total_score = report::total_score(report, &plan).ok_or_else(|| AppError::internal("报告维度与面试方案不一致"))?;
    let counts = InterviewRepo::counts(c, row.id)?;
    let markdown = report::render_markdown(&report::ReportSource {
        company: &job.company,
        title: &job.title,
        mode: &row.mode,
        difficulty: row.difficulty.as_deref(),
        question_target: row.question_target,
        asked: counts.asked as usize,
        answered: counts.answered as usize,
        started_at: &row.started_at,
        plan: &plan,
        questions: &report_questions(&messages),
        report,
        total_score,
    });
    let file_name = report::file_name(row.id, &job.company, &job.title);
    Ok((job, markdown, file_name))
}

fn action_disabled(message: &str) -> AppError {
    AppError::new(ErrorCode::ActionDisabled, message)
}

fn interview_active() -> AppError {
    AppError::new(ErrorCode::InterviewActive, "当前 Agent 会话已有进行中的面试，请先结束或放弃它")
}

/// 部分唯一索引 `interview_sessions_active_pi` 兜底：「先查后插」之间的并发创建由它拦下，映射为 `INTERVIEW_ACTIVE`。
fn map_insert_error(err: rusqlite::Error) -> AppError {
    // SQLite 的报错文本只带列名，由仓库层辨认是不是这个索引
    if is_active_unique_violation(&err) {
        interview_active()
    } else {
        err.into()
    }
}

/// 当前 Pi 会话的 id：Pi 必须正运行在 `project_id` 上且已有会话，否则 `None`（调用方报 `PI_UNAVAILABLE`）。
/// 不看 Pi 状态——Agent 正是在流式输出里调用工具的。
pub(crate) fn current_session_id(snapshot: &PiSnapshot, project_id: i64) -> Option<String> {
    if snapshot.project_id != Some(project_id) {
        return None;
    }
    snapshot.session.as_ref().and_then(|s| s.id.clone()).filter(|id| !id.is_empty())
}

fn publish(state: &AppState, summary: &InterviewSummary) {
    state.bus.publish(KIND_INTERVIEW_UPDATE, Some(summary.project_id), json!(summary));
}

async fn audit(state: &AppState, action: &str, project_id: i64, id: i64, detail: Value) -> Result<(), AppError> {
    state.audit.record(action, Some(&id.to_string()), Some(project_id), None, "ok", detail).await?;
    Ok(())
}

// ---------- 领域函数 ----------

/// 摘要列表，最新在前（至多 [`LIST_MAX`] 条）；`status` 由入口层校验取值。
pub async fn list(state: &AppState, project_id: i64, job_id: Option<i64>, status: Option<&str>) -> Result<Vec<InterviewSummary>, AppError> {
    let status = status.map(str::to_owned);
    state.db.with_conn(move |c| summaries(c, project_id, &InterviewRepo::list(c, project_id, job_id, status.as_deref(), LIST_MAX)?)).await
}

/// 详情（不含 `outline`）；他方向 / 不存在 → 404。
pub async fn get(state: &AppState, project_id: i64, id: i64) -> Result<InterviewDetail, AppError> {
    state.db.with_conn(move |c| Ok(load_detail(c, project_id, id, false))).await?
}

/// 详情（含 `outline`，MCP `get_interview`）。
pub async fn get_for_agent(state: &AppState, project_id: i64, id: i64) -> Result<InterviewDetail, AppError> {
    state.db.with_conn(move |c| Ok(load_detail(c, project_id, id, true))).await?
}

/// 创建面试（MCP `create_interview` 的 consume）：岗位须属本方向，当前 Pi 会话不能已有 active 面试。
/// 绑定的 Pi 会话 id 取自当前 Pi 状态——Agent 正是在那个会话里调用工具。
pub async fn create(state: &AppState, project_id: i64, input: &CreateInput) -> Result<InterviewDetail, AppError> {
    let _guard = state.interview_lock.lock().await;
    // 项目切换后、旧 Pi 快照尚未更新时也不能继续给旧方向创建面试。
    if state.current_project_id().await? != Some(project_id) {
        return Err(AppError::pi_unavailable("Agent 已切离当前方向，无法绑定面试"));
    }
    let pi_session_id = current_session_id(&state.pi.snapshot(), project_id)
        .ok_or_else(|| AppError::pi_unavailable("Agent 会话未知，无法绑定面试"))?;
    let ts = now_iso();
    let detail = state
        .db
        .with_conn({
            let (input, pi_session_id) = (input.clone(), pi_session_id.clone());
            move |c| Ok(create_in_conn(c, project_id, &input, &pi_session_id, &ts))
        })
        .await??;
    publish(state, &detail.summary);
    audit(state, AUDIT_CREATE, project_id, detail.summary.id, json!({ "job_id": input.job_id, "mode": input.mode, "difficulty": input.difficulty, "question_target": input.question_target, "dimensions": input.plan.dimensions.len(), "based_on_resume": input.plan.based_on_resume })).await?;
    Ok(detail)
}

fn create_in_conn(c: &Connection, project_id: i64, input: &CreateInput, pi_session_id: &str, ts: &str) -> Result<InterviewDetail, AppError> {
    let job = JobRepo::get(c, input.job_id)?.filter(|j| j.project_id == project_id).ok_or_else(|| AppError::not_found("岗位不存在"))?;
    if InterviewRepo::active_for_session(c, project_id, pi_session_id)?.is_some() {
        return Err(interview_active());
    }
    let plan_json = input.plan.to_value().to_string();
    let id = InterviewRepo::insert(c, project_id, job.id, &input.mode, Some(&input.difficulty), Some(input.question_target), &plan_json, pi_session_id, ts)
        .map_err(map_insert_error)?;
    let row = InterviewRepo::get(c, project_id, id)?.ok_or_else(|| AppError::internal("面试创建后读取失败"))?;
    detail_of(c, &row, false)
}

/// `create_interview` 的预览校验（出票前，与 [`create_in_conn`] 同一规则）：岗位须属本方向，当前 Pi 会话须已知且没有
/// active 面试——避免用户批准一个注定失败的创建。返回岗位与它已有的面试（预览提示用）。
pub(crate) async fn preview_create(state: &AppState, project_id: i64, input: &CreateInput) -> Result<(JobRow, Vec<InterviewSummary>), AppError> {
    let session = current_session_id(&state.pi.snapshot(), project_id)
        .ok_or_else(|| AppError::pi_unavailable("Agent 会话未知，无法绑定面试"))?;
    let job_id = input.job_id;
    state.db.with_conn(move |c| Ok(preview_create_in_conn(c, project_id, job_id, &session))).await?
}

fn preview_create_in_conn(c: &Connection, project_id: i64, job_id: i64, session: &str) -> Result<(JobRow, Vec<InterviewSummary>), AppError> {
    let job = JobRepo::get(c, job_id)?.filter(|j| j.project_id == project_id).ok_or_else(|| AppError::not_found("岗位不存在"))?;
    if InterviewRepo::active_for_session(c, project_id, session)?.is_some() {
        return Err(interview_active());
    }
    let past = job_summaries(c, project_id, &job)?;
    Ok((job, past))
}

/// 面试所属岗位 id（票据的岗位作用域）；他方向 / 不存在 → 404。
pub(crate) async fn job_id_of(state: &AppState, project_id: i64, id: i64) -> Result<i64, AppError> {
    state.db.with_conn(move |c| Ok(row_in_conn(c, project_id, id)?.map(|row| row.job_id).ok_or_else(|| AppError::not_found("面试不存在")))).await?
}

/// 完成面试（MCP `finish_interview` 的 consume）：重校验报告 → 写 Markdown → 置 `completed`（带报告与路径）。
/// 文件写失败时面试仍是 `active`，Agent 可以重试；完成后发事件并审计。
pub async fn finish(state: &AppState, project_id: i64, id: i64, report: &Report) -> Result<InterviewDetail, AppError> {
    let project = state.require_project(project_id).await?;
    let _guard = state.interview_lock.lock().await;
    let current = current_session_id(&state.pi.snapshot(), project_id);
    let ts = now_iso();
    let (job, markdown, name) = state
        .db
        .with_conn({
            let report = report.clone();
            move |c| {
                Ok(row_in_conn(c, project_id, id)?
                    .ok_or_else(|| AppError::not_found("面试不存在"))
                    .and_then(|row| validate_report(c, &row, current.as_deref(), &report, Stage::Consume)))
            }
        })
        .await??;
    // 路径相对 `<HOME>`（与定制简历同一做法），文件名在重校验时已按岗位定下
    let rel = format!("{}/interviews/{name}", project.workspace_dir);
    let dir = state.workspace_for(&project).join("interviews");
    let written = tokio::task::spawn_blocking(move || tailored::write_file(&dir, &name, &markdown)).await;
    match written {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(e),
        Err(e) => return Err(AppError::internal(format!("写报告任务异常终止：{e}"))),
    }
    // 先写文件、再置 completed：库里只有 completed 的面试才带报告与路径
    let (report_json, stored_rel) = (report.to_value().to_string(), rel.clone());
    let updated = state
        .db
        .with_conn(move |c| InterviewRepo::set_finished(c, project_id, id, COMPLETED, Some(&report_json), Some(&stored_rel), &ts))
        .await?;
    if updated == 0 {
        return Err(action_disabled("面试已不在进行中，无法提交报告"));
    }
    let detail = get(state, project_id, id).await?;
    publish(state, &detail.summary);
    audit(
        state,
        AUDIT_FINISH,
        project_id,
        id,
        json!({
            "job_id": job.id,
            "asked": detail.summary.asked,
            "answered": detail.summary.answered,
            "total_score": detail.summary.total_score,
            "file_path": rel,
            "dimensions": report.dimensions.len(),
            "jd_gaps": report.jd_gaps.len(),
        }),
    )
    .await?;
    Ok(detail)
}

/// `finish_interview` 的预览校验（出票前）：面试须 active，报告须通过库内事实核对（与 consume 同一 [`validate_report`]）。
/// 返回预览要展示的事实。
pub(crate) struct FinishPreview {
    pub id: i64,
    pub job: JobRow,
    /// 方案的评估维度（预览按它列出各维度评分）。
    pub dimensions: Vec<Dimension>,
    pub total_score: i64,
    pub asked: i64,
    pub answered: i64,
}

pub(crate) async fn preview_finish(state: &AppState, project_id: i64, id: i64, report: &Report) -> Result<FinishPreview, AppError> {
    let current = current_session_id(&state.pi.snapshot(), project_id);
    state
        .db
        .with_conn({
            let report = report.clone();
            move |c| Ok(preview_finish_in_conn(c, project_id, id, current.as_deref(), &report))
        })
        .await?
}

fn preview_finish_in_conn(c: &Connection, project_id: i64, id: i64, current_session: Option<&str>, report: &Report) -> Result<FinishPreview, AppError> {
    let row = row_in_conn(c, project_id, id)?.ok_or_else(|| AppError::not_found("面试不存在"))?;
    let (job, _markdown, _file_name) = validate_report(c, &row, current_session, report, Stage::Preview)?;
    let plan = Plan::from_stored(&row.plan_json).map_err(|e| internal_json("面试方案", e))?;
    let total_score = report::total_score(report, &plan).ok_or_else(|| AppError::internal("报告维度与面试方案不一致"))?;
    let counts = InterviewRepo::counts(c, row.id)?;
    Ok(FinishPreview { id, job, dimensions: plan.dimensions, total_score, asked: counts.asked, answered: counts.answered })
}

/// 放弃进行中的面试（`active → aborted`，问答保留）；非 active → 409 `ACTION_DISABLED`，他方向 / 不存在 → 404。
pub async fn abort(state: &AppState, project_id: i64, id: i64, reason: &str) -> Result<InterviewSummary, AppError> {
    let _guard = state.interview_lock.lock().await;
    let ts = now_iso();
    let summary = state.db.with_conn(move |c| Ok(abort_in_conn(c, project_id, id, &ts))).await??;
    publish(state, &summary);
    audit(state, AUDIT_ABORT, project_id, id, json!({ "reason": reason, "asked": summary.asked, "answered": summary.answered })).await?;
    Ok(summary)
}

fn abort_in_conn(c: &Connection, project_id: i64, id: i64, ts: &str) -> Result<InterviewSummary, AppError> {
    let row = row_in_conn(c, project_id, id)?.ok_or_else(|| AppError::not_found("面试不存在"))?;
    if row.status != ACTIVE {
        return Err(action_disabled("面试已结束，无法放弃"));
    }
    InterviewRepo::set_finished(c, project_id, id, ABORTED, None, None, ts)?;
    let row = row_in_conn(c, project_id, id)?.ok_or_else(|| AppError::internal("面试中止后读取失败"))?;
    Ok(summary_of(c, &row)?)
}

/// 中止该方向里满足条件的 active 面试（Pi 会话新建 / 切换、方向切换时的自动中止）；逐场发事件并审计。
async fn abort_matching(
    state: &AppState,
    project_id: i64,
    reason: &str,
    pred: impl Fn(&InterviewRow) -> bool + Send + 'static,
) -> Result<Vec<InterviewSummary>, AppError> {
    let _guard = state.interview_lock.lock().await;
    let ts = now_iso();
    let summaries = state.db.with_conn(move |c| Ok(abort_matching_in_conn(c, project_id, &pred, &ts))).await??;
    for summary in &summaries {
        publish(state, summary);
        audit(state, AUDIT_ABORT, project_id, summary.id, json!({ "reason": reason, "asked": summary.asked, "answered": summary.answered })).await?;
    }
    Ok(summaries)
}

fn abort_matching_in_conn(c: &Connection, project_id: i64, pred: &impl Fn(&InterviewRow) -> bool, ts: &str) -> Result<Vec<InterviewSummary>, AppError> {
    let mut out = Vec::new();
    for row in InterviewRepo::active_in_project(c, project_id)? {
        if !pred(&row) || InterviewRepo::set_finished(c, project_id, row.id, ABORTED, None, None, ts)? == 0 {
            continue;
        }
        let row = row_in_conn(c, project_id, row.id)?.ok_or_else(|| AppError::internal("面试中止后读取失败"))?;
        out.push(summary_of(c, &row)?);
    }
    Ok(out)
}

/// 中止绑定在某个 Pi 会话上的 active 面试（新建 / 切换 Pi 会话之前调用）。
pub async fn abort_for_session(state: &AppState, project_id: i64, pi_session_id: &str, reason: &str) -> Result<Vec<InterviewSummary>, AppError> {
    let session = pi_session_id.to_owned();
    abort_matching(state, project_id, reason, move |row| row.pi_session_id == session).await
}

/// 中止该方向全部 active 面试（切换方向之前调用）。
pub async fn abort_active_in_project(state: &AppState, project_id: i64, reason: &str) -> Result<Vec<InterviewSummary>, AppError> {
    abort_matching(state, project_id, reason, |_| true).await
}

// ---------- 对话页快捷动作与转入简历建议 ----------

async fn summary(state: &AppState, project_id: i64, id: i64) -> Result<InterviewSummary, AppError> {
    state
        .db
        .with_conn(move |c| Ok(row_in_conn(c, project_id, id)?.ok_or_else(|| AppError::not_found("面试不存在")).and_then(|row| Ok(summary_of(c, &row)?))))
        .await?
}

/// 岗位引用行 `[岗位 #id] 公司 · 职位 · 城市 · 薪资`（空值跳过），与 `web/src/chat/pinned.ts` 的 `pinnedLine` 同一格式：
/// 技能靠这一行识别岗位。
pub fn pinned_line(job: &JobRow) -> String {
    let label = [job.company.as_str(), job.title.as_str(), job.city.as_str(), job.salary_text.as_str()]
        .iter()
        .filter(|part| !part.trim().is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" · ");
    format!("[岗位 #{}] {label}", job.id)
}

/// 快捷动作：校验 →（提示 / 跳过）写一行系统消息 → 向 Agent 发系统提示；面试保持 `active`。
/// 非 active、绑定的 Pi 会话不是当前会话、或还没有题目 → 409 `ACTION_DISABLED`；他方向 / 不存在 → 404；
/// Agent 正在输出 → 409 `WRITE_IN_PROGRESS`（此时刚写的系统行会被删掉）。
pub async fn action(state: &AppState, project_id: i64, id: i64, action: Action) -> Result<InterviewSummary, AppError> {
    let _guard = state.interview_lock.lock().await;
    let current = current_session_id(&state.pi.snapshot(), project_id);
    let ts = now_iso();
    let (prompt, system_row) = state
        .db
        .with_conn(move |c| Ok(prepare_action(c, project_id, id, action, current.as_deref(), &ts)))
        .await??;
    if let Err(e) = state.pi.prompt(state, &prompt).await {
        // 提示没发出去：这一行不是用户做过的动作
        if let Some(row_id) = system_row
            && let Err(err) = state.db.with_conn(move |c| InterviewRepo::delete_message(c, row_id)).await
        {
            tracing::warn!(error = %err, "interview action rollback failed");
        }
        return Err(e);
    }
    let summary = summary(state, project_id, id).await?;
    publish(state, &summary);
    audit(state, AUDIT_ACTION, project_id, id, json!({ "kind": action.as_str(), "asked": summary.asked, "answered": summary.answered })).await?;
    Ok(summary)
}

/// 快捷动作的校验与写行（单连接内）：返回发给 Agent 的提示与刚写入的系统行 id（没写则为 `None`）。
fn prepare_action(
    c: &Connection,
    project_id: i64,
    id: i64,
    action: Action,
    current_session: Option<&str>,
    ts: &str,
) -> Result<(String, Option<i64>), AppError> {
    let row = row_in_conn(c, project_id, id)?.ok_or_else(|| AppError::not_found("面试不存在"))?;
    if row.status != ACTIVE {
        return Err(action_disabled("面试已结束，无法执行该动作"));
    }
    if current_session != Some(row.pi_session_id.as_str()) {
        return Err(action_disabled("面试所在的 Agent 会话不是当前会话，无法执行该动作"));
    }
    let last = InterviewRepo::counts(c, row.id)?.last_question_no;
    if action.needs_question() && last < 1 {
        return Err(action_disabled("面试官还没有提出题目"));
    }
    let system_row = match action.system_row() {
        Some((kind, text)) => Some(InterviewRepo::insert_message(c, row.id, ROLE_SYSTEM, kind, last, text, ts)?),
        None => None,
    };
    Ok((action.prompt(last), system_row))
}

/// 「转入简历建议」：面试须已完成且报告含简历建议，Agent 须正运行在这个方向上；向它发一条带岗位引用行的提示词，
/// 由它重读报告、经 `save_resume_suggestions`（两段确认）生成草案——服务端不写草案。
pub async fn to_suggestions(state: &AppState, project_id: i64, id: i64) -> Result<(), AppError> {
    let _guard = state.interview_lock.lock().await;
    let current_project = state.current_project_id().await?;
    let current = current_session_id(&state.pi.snapshot(), project_id);
    let (message, job_id, suggestions) = state
        .db
        .with_conn(move |c| Ok(to_suggestions_in_conn(c, project_id, id, current_project, current.as_deref())))
        .await??;
    let disposition = state.pi.prompt(state, &message).await?;
    audit(state, AUDIT_TO_SUGGESTIONS, project_id, id, json!({ "job_id": job_id, "suggestions": suggestions, "disposition": disposition })).await
}

fn to_suggestions_in_conn(
    c: &Connection,
    project_id: i64,
    id: i64,
    current_project: Option<i64>,
    current_session: Option<&str>,
) -> Result<(String, i64, usize), AppError> {
    let row = row_in_conn(c, project_id, id)?.ok_or_else(|| AppError::not_found("面试不存在"))?;
    if current_project != Some(project_id) {
        return Err(AppError::pi_unavailable("Agent 已切离当前方向，无法转入简历建议"));
    }
    let current_session = current_session.ok_or_else(|| AppError::pi_unavailable("Agent 未在当前方向的会话里运行，无法转入简历建议"))?;
    if row.status != COMPLETED {
        return Err(AppError::validation("面试尚未完成，无法转入简历建议"));
    }
    let report = row.report_json.as_ref().ok_or_else(|| AppError::internal("已完成的面试缺少报告"))?;
    let report = Report::from_json(report).map_err(|e| internal_json("面试报告", e))?;
    if report.resume_suggestions.is_empty() {
        return Err(AppError::validation("报告里没有可转入的简历建议"));
    }
    // plain tailor-resume 提示词会被捕获为普通用户消息；当前会话有 active 面试时不能发送。
    if InterviewRepo::active_for_session(c, project_id, current_session)?.is_some() {
        return Err(action_disabled("当前 Agent 会话有进行中的面试，请先结束或放弃，再转入简历建议"));
    }
    let job = job_of(c, &row)?;
    let message = format!("{}\n\n{}", PROMPT_TO_SUGGESTIONS.replacen("{id}", &id.to_string(), 1), pinned_line(&job));
    Ok((message, job.id, report.resume_suggestions.len()))
}

/// 面试模块单测共用：入库一条岗位（走真实的岗位规范化）。
#[cfg(test)]
pub(crate) mod test_support {
    use rusqlite::Connection;

    use crate::storage::repos::jobs::JobRepo;
    use crate::tasks::sidecar::{Brand, Hr, JobItem, LiveStatus};

    pub const T1: &str = "2026-01-01T00:00:00Z";

    pub fn seed_job(c: &Connection, project_id: i64, boss_id: &str) -> i64 {
        let job = crate::jobs::normalize::normalize(
            &JobItem {
                boss_job_id: boss_id.into(),
                encrypt_job_id: format!("e-{boss_id}"),
                title: "Rust 开发".into(),
                company: "某公司".into(),
                city: "上海".into(),
                district: "浦东新区".into(),
                salary: "15-25K".into(),
                exp: "3-5年".into(),
                edu: "本科".into(),
                desc: "岗".repeat(120),
                url: format!("https://www.zhipin.com/job_detail/{boss_id}.html"),
                security_id: "s".into(),
                skills: vec!["Rust".into()],
                welfare: vec![],
                brand: Brand { industry: "互联网".into(), scale: "100-499人".into(), stage: "不需要融资".into() },
                hr: Hr { name: "王女士".into(), title: "HR".into() },
                live_status: LiveStatus::Open,
                raw: serde_json::json!({}),
            },
            &Default::default(),
            None,
        )
        .unwrap();
        JobRepo::upsert_batch(c, project_id, &[job], T1).unwrap();
        JobRepo::get_by_boss_id(c, project_id, boss_id).unwrap().unwrap().id
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{T1, seed_job};
    use super::*;
    use crate::agent::events::SYSTEM_PROMPT_PREFIX;
    use crate::agent::{PiStatus, SessionInfo};
    use crate::storage::Db;
    use crate::storage::repos::projects::ProjectRepo;

    #[test]
    fn quick_actions_parse_prompt_and_write_system_rows() {
        assert_eq!(Action::parse(" hint "), Some(Action::Hint));
        assert_eq!(Action::parse(" finish "), Some(Action::Finish));
        // 取值区分大小写，且只认一个词
        for bad in ["", "end", "hint next", "_HINT", "Finish"] {
            assert_eq!(Action::parse(bad), None, "{bad:?}");
        }
        for action in [Action::Hint, Action::Next, Action::Skip, Action::Finish] {
            // 系统提示不会被记为候选人的回答
            assert!(action.prompt(3).starts_with(SYSTEM_PROMPT_PREFIX), "{}", action.as_str());
            assert_eq!(Action::parse(action.as_str()), Some(action));
        }
        assert!(!Action::Finish.needs_question());
        assert_eq!(Action::Next.prompt(3), "[BossAgent 面试：下一题] 用户请你不要再追问，直接以【第4题】提出下一题。");
        assert_eq!(Action::Skip.prompt(7), "[BossAgent 面试：跳过] 用户跳过了当前这一题，请不要点评它，直接以【第8题】继续。");
        assert_eq!(Action::Hint.prompt(7), PROMPT_HINT, "提示不依赖题号");
        assert_eq!(Action::Hint.system_row(), Some((KIND_HINT, SYSTEM_HINT_TEXT)));
        assert_eq!(Action::Skip.system_row(), Some((KIND_SKIP, SYSTEM_SKIP_TEXT)));
        assert_eq!(Action::Next.system_row(), None);
        assert_eq!(Action::Finish.system_row(), None);
    }

    #[test]
    fn pinned_line_matches_the_chat_composer_format() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "后端", "projects/p_1", "{}", T1)?;
            let job = JobRepo::get(c, seed_job(c, 1, "j-1"))?.unwrap();
            assert_eq!(pinned_line(&job), format!("[岗位 #{}] 某公司 · Rust 开发 · 上海 · 15-25K", job.id));
            let mut blank = job.clone();
            blank.city = String::new();
            blank.salary_text = "  ".into();
            assert_eq!(pinned_line(&blank), format!("[岗位 #{}] 某公司 · Rust 开发", job.id), "空值跳过，不留分隔符");
            let mut spaced = job.clone();
            spaced.title = " Rust 开发 ".into();
            assert_eq!(pinned_line(&spaced), format!("[岗位 #{}] 某公司 ·  Rust 开发  · 上海 · 15-25K", job.id), "各段不裁剪空白");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn active_index_violation_maps_to_interview_active() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "后端", "projects/p_1", "{}", T1)?;
            let job = seed_job(c, 1, "j-1");
            InterviewRepo::insert(c, 1, job, "technical", None, Some(8), "{}", "pi-a", T1)?;
            let dup = map_insert_error(InterviewRepo::insert(c, 1, job, "hr", None, Some(6), "{}", "pi-a", T1).unwrap_err());
            assert_eq!((dup.code, dup.code.http_status().as_u16()), (ErrorCode::InterviewActive, 409));
            // 别的约束冲突（这里是外键）不冒充 INTERVIEW_ACTIVE
            let foreign = map_insert_error(InterviewRepo::insert(c, 1, job + 100, "hr", None, None, "{}", "pi-b", T1).unwrap_err());
            assert_eq!(foreign.code, ErrorCode::RevConflict);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn report_turns_are_grouped_by_question_in_order() {
        let row = |id: i64, kind: &str, question_no: i32, text: &str| MessageRow {
            id,
            session_id: 1,
            role: String::new(),
            kind: kind.to_owned(),
            question_no,
            content: text.to_owned(),
            created_at: T1.to_owned(),
        };
        let rows = [
            row(1, KIND_QUESTION, 2, "【第2题】B"),
            row(2, KIND_SUMMARY, 0, "开场"),
            row(3, KIND_QUESTION, 1, "【第1题】A"),
            row(4, KIND_ANSWER, 1, "答"),
            row(5, KIND_HINT, 1, "提示"),
            row(6, KIND_FOLLOWUP, 1, "追问"),
        ];
        let groups = report_questions(&rows);
        assert_eq!(groups.iter().map(|g| g.question_no).collect::<Vec<_>>(), [1, 2], "题号升序；开场总评与提示不算回合");
        assert_eq!(
            groups[0].turns.iter().map(|t| (t.kind, t.text)).collect::<Vec<_>>(),
            [(KIND_QUESTION, "【第1题】A"), (KIND_ANSWER, "答"), (KIND_FOLLOWUP, "追问")],
            "同一题的回合保持写入顺序"
        );
        assert_eq!(groups[1].turns.iter().map(|t| (t.kind, t.text)).collect::<Vec<_>>(), [(KIND_QUESTION, "【第2题】B")]);
    }

    #[test]
    fn session_id_requires_matching_project_and_non_empty_id() {
        let snap = |project_id: Option<i64>, id: Option<&str>| PiSnapshot {
            project_id,
            status: PiStatus::Ready,
            model: None,
            session: Some(SessionInfo { id: id.map(str::to_owned), file: None, name: None }),
            is_streaming: false,
            health_tools: None,
            error: None,
            stderr_tail: Vec::new(),
            last_seq: 0,
        };
        assert_eq!(current_session_id(&snap(Some(1), Some("s1")), 1).as_deref(), Some("s1"));
        assert_eq!(current_session_id(&snap(Some(2), Some("s1")), 1), None, "Pi 跑在别的方向上");
        assert_eq!(current_session_id(&snap(Some(1), Some("")), 1), None, "会话 id 为空");
        assert_eq!(current_session_id(&snap(Some(1), None), 1), None, "还没有会话");
    }
}
