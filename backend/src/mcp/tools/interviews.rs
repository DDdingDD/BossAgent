//! `interviews` 工具组（PRD §3.8、§4.2 F-08-02 / F-08-05；ARCH §6.6、§7.10、§8.5、§9.4；ADR-030）：
//! 读 `list_interviews` / `get_interview`；写（两阶段确认）`create_interview` / `finish_interview`。
//!
//! 与 REST 共用 [`crate::interviews`]。面试只能在这里创建与完成（REST 没有创建 / 完成端点）：预览阶段完成全部校验
//! （方案 / 报告的形状与库内事实），非法输入不出票；批准后同参重放时领域函数按当前库再校验一遍。
//! 创建时把面试绑定到当前 Pi 会话（Agent 正在那个会话里调用工具）；`outline` 只经 `get_interview` 回给 Agent，
//! 票据预览里的 `params` 是精简的展示形态，指纹仍取规范化后的完整参数。

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{RoleServer, schemars, tool, tool_router};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::preview_action;
use super::resumes::excerpt;
use crate::error::{AppError, ErrorCode};
use crate::interviews::plan::{self, CreateInput, Dimension};
use crate::interviews::report::{self, Report};
use crate::interviews::{self, FinishPreview};
use crate::mcp::envelope;
use crate::mcp::{AUDIT_CONSUME, announce_resolved};

pub const ACTION_CREATE_INTERVIEW: &str = "create_interview";
pub const ACTION_FINISH_INTERVIEW: &str = "finish_interview";

/// `list_interviews` 参数。
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ListInterviewsParams {
    /// 仅外部只读 token 可显式指定方向；方向 token 必须留空
    pub project_id: Option<i64>,
    /// 只看某一岗位的面试；缺省列出方向内全部
    pub job_id: Option<i64>,
    /// 只看某一状态：active 进行中 / completed 已完成（带报告）/ aborted 已中止；缺省不过滤
    pub status: Option<String>,
}

/// `get_interview` 参数。
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetInterviewParams {
    /// 仅外部只读 token 可显式指定方向；方向 token 必须留空
    #[serde(default)]
    pub project_id: Option<i64>,
    /// 面试 id（create_interview 返回或 list_interviews 列出的 id）
    pub interview_id: i64,
}

/// `plan_json.dimensions[]`：一个评估维度。
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DimensionParam {
    /// 维度标识：小写字母开头，其后为小写字母 / 数字 / 下划线，不超过 40 字符（如 rust_basics）；报告回填评分时用它引用
    pub key: String,
    /// 维度名称（不超过 40 字，如「Rust 基础」）
    pub name: String,
    /// 权重 1–100；全部维度合计必须等于 100
    pub weight: i32,
}

/// `plan_json.outline[]`：一题的主题。
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct OutlineItemParam {
    /// 归属维度的 key
    pub dimension: String,
    /// 这一题的主题（不超过 200 字）
    pub topic: String,
}

/// `create_interview` 的方案。
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct PlanParam {
    /// 评估维度 5–12 个，key 唯一，权重合计 100
    pub dimensions: Vec<DimensionParam>,
    /// 逐题主题，条数必须等于 question_target
    pub outline: Vec<OutlineItemParam>,
    /// 是否基于简历追问（缺省 true）
    #[serde(default = "default_true")]
    pub based_on_resume: bool,
}

fn default_true() -> bool {
    true
}

/// `create_interview` 参数。
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CreateInterviewParams {
    /// 岗位 id（get_job / search_jobs 返回的 id），必须属于当前方向
    pub job_id: i64,
    /// 面试模式：comprehensive 综合面 / technical 技术面 / behavioral 行为面 / hr HR 面 / project_deep_dive 项目深挖
    pub mode: String,
    /// 难度：auto 由你结合 JD 与档案判断 / basic 基础 / advanced 进阶 / pressure 压力面
    pub difficulty: String,
    /// 计划题数：6 / 8 / 10
    pub question_target: i32,
    /// 面试方案：dimensions 评估维度（5–12 个，权重合计 100）+ outline 逐题主题（条数 = question_target）+ based_on_resume
    pub plan_json: PlanParam,
    /// 两阶段确认：首次调用留空（返回预览）；用户在 UI 批准后填入返回的 confirmation_id 以完全相同参数重放
    #[serde(default)]
    pub confirmation_id: String,
}

/// `report_json.dimensions[]`：一个维度的评分。
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DimensionScoreParam {
    /// 方案里的维度 key
    pub key: String,
    /// 评分 1–5（整数）
    pub score: i32,
    /// 评语（不超过 500 字）
    pub comment: String,
}

/// 档案项引用：`12` / `"P-12"` / `"[P-12]"` 皆可（get_profile 返回的 ref）。
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ProfileRefParam {
    Id(i64),
    Text(String),
}

/// 不足的一条证据。
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct EvidenceParam {
    /// answer 回答原文（必须带 quote）/ profile 已确认档案项（必须带 ref）/ to_confirm 待确认
    pub source: String,
    /// source=answer 时必填：逐字引用的回答原文（空白差异不计；服务端核对本场回答里确有这句）
    #[serde(default)]
    pub quote: Option<String>,
    /// source=profile 时必填：同方向已确认的档案项引用，如 [P-12]
    #[serde(default, rename = "ref")]
    pub r#ref: Option<ProfileRefParam>,
}

/// 一条不足。
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct WeaknessParam {
    /// 不足之处（不超过 300 字）
    pub point: String,
    /// 证据（可空，最多 5 条）
    #[serde(default)]
    pub evidence: Vec<EvidenceParam>,
}

/// `report_json.questions[]`：一题的点评。
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct QuestionReviewParam {
    /// 本场问过的题号（get_interview 的 messages 里 kind=question 的 question_no）；全部已问题目都要有一份点评
    pub question_no: i32,
    /// 亮点（不超过 20 条）
    #[serde(default)]
    pub highlights: Vec<String>,
    /// 不足（不超过 10 条）
    #[serde(default)]
    pub weaknesses: Vec<WeaknessParam>,
    /// 参考要点（不超过 20 条）
    #[serde(default)]
    pub reference_points: Vec<String>,
}

/// `report_json.jd_gaps[]`：一条 JD 对照。
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct JdGapParam {
    /// JD 原文（逐字照抄，服务端核对）
    pub jd_quote: String,
    /// covered 已覆盖 / gap 有缺口 / not_applicable 不适用（必须给 reason）
    pub status: String,
    /// 说明；status=not_applicable 时必填
    #[serde(default)]
    pub reason: Option<String>,
}

/// `finish_interview` 的报告。
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ReportParam {
    /// 与方案的评估维度一一对应
    pub dimensions: Vec<DimensionScoreParam>,
    /// 与本场已问的每一题一一对应
    pub questions: Vec<QuestionReviewParam>,
    /// JD 对照（逐条核对引用）
    pub jd_gaps: Vec<JdGapParam>,
    /// 改进建议（不超过 20 条）
    #[serde(default)]
    pub improvements: Vec<String>,
    /// 简历建议（不超过 20 条；完成后可在面试页转入简历建议）
    #[serde(default)]
    pub resume_suggestions: Vec<String>,
}

/// `finish_interview` 参数。
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct FinishInterviewParams {
    /// 面试 id（create_interview 返回或 list_interviews / get_interview 列出的 id）
    pub interview_id: i64,
    /// 面试报告：dimensions 维度评分 + questions 逐题点评 + jd_gaps JD 对照 + improvements 改进建议 + resume_suggestions 简历建议
    pub report_json: ReportParam,
    /// 两阶段确认：首次调用留空（返回预览）；用户在 UI 批准后填入返回的 confirmation_id 以完全相同参数重放
    #[serde(default)]
    pub confirmation_id: String,
}

/// `status` 参数：空白视为不过滤；其他取值 → 400。
fn status_param(raw: Option<&str>) -> Result<Option<&'static str>, AppError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => interviews::STATUSES.iter().copied().find(|x| *x == s).map(Some).ok_or_else(|| AppError::validation("status 必须是 active / completed / aborted 之一")),
    }
}

fn invalid_id(field: &str) -> AppError {
    AppError::validation(format!("{field} 必须是正整数")).with_details(json!({ "field": field, "reason": "invalid" }))
}

/// `create_interview` 的规范化参数与解析结果：预览、票据指纹与重放共用；形状与约束全部由 [`plan::parse_create_input`] 把关，
/// 报错带 `details.field`。
fn create_input(p: &CreateInterviewParams) -> Result<(CreateInput, Value), AppError> {
    let plan_json = json!({
        "dimensions": p.plan_json.dimensions.iter().map(|d| json!({ "key": d.key, "name": d.name, "weight": d.weight })).collect::<Vec<_>>(),
        "outline": p.plan_json.outline.iter().map(|o| json!({ "dimension": o.dimension, "topic": o.topic })).collect::<Vec<_>>(),
        "based_on_resume": p.plan_json.based_on_resume,
    });
    let input = plan::parse_create_input(&json!({
        "job_id": p.job_id,
        "mode": p.mode,
        "difficulty": p.difficulty,
        "question_target": p.question_target,
        "plan_json": plan_json,
    }))?;
    let params = plan::create_params(&input);
    Ok((input, params))
}

/// `finish_interview` 的规范化参数与解析结果：形状与上限由 [`Report::from_json`] 把关，与库内事实有关的核对在预览 / consume。
fn finish_input(p: &FinishInterviewParams) -> Result<(Report, Value), AppError> {
    let r = &p.report_json;
    let evidence = |list: &[EvidenceParam]| -> Vec<Value> {
        list.iter()
            .map(|e| {
                let mut v = json!({ "source": e.source });
                if let Some(quote) = &e.quote {
                    v["quote"] = json!(quote);
                }
                match &e.r#ref {
                    Some(ProfileRefParam::Id(id)) => v["ref"] = json!(id),
                    Some(ProfileRefParam::Text(text)) => v["ref"] = json!(text),
                    None => {}
                }
                v
            })
            .collect()
    };
    let report_json = json!({
        "dimensions": r.dimensions.iter().map(|d| json!({ "key": d.key, "score": d.score, "comment": d.comment })).collect::<Vec<_>>(),
        "questions": r
            .questions
            .iter()
            .map(|q| {
                json!({
                    "question_no": q.question_no,
                    "highlights": q.highlights,
                    "weaknesses": q.weaknesses.iter().map(|w| json!({ "point": w.point, "evidence": evidence(&w.evidence) })).collect::<Vec<_>>(),
                    "reference_points": q.reference_points,
                })
            })
            .collect::<Vec<_>>(),
        "jd_gaps": r
            .jd_gaps
            .iter()
            .map(|g| {
                let mut v = json!({ "jd_quote": g.jd_quote, "status": g.status });
                if let Some(reason) = &g.reason {
                    v["reason"] = json!(reason);
                }
                v
            })
            .collect::<Vec<_>>(),
        "improvements": r.improvements,
        "resume_suggestions": r.resume_suggestions,
    });
    let report = Report::from_json(&report_json)?;
    let params = json!({ "interview_id": p.interview_id, "report_json": report.to_value() });
    Ok((report, params))
}

/// 预览里的方案摘要：模式 / 难度 / 题量 / 是否基于简历 / 维度与权重，不含 `outline`。
fn plan_display(input: &CreateInput) -> Value {
    json!({
        "job_id": input.job_id,
        "mode": input.mode,
        "mode_label": report::mode_label(&input.mode),
        "difficulty": input.difficulty,
        "difficulty_label": report::difficulty_label(&input.difficulty),
        "question_target": input.question_target,
        "based_on_resume": input.plan.based_on_resume,
        "dimensions": input.plan.dimensions.iter().map(|d| json!({ "key": d.key, "name": d.name, "weight": d.weight })).collect::<Vec<_>>(),
    })
}

/// 预览里的报告摘要：总分、各维度评分与评语摘要、已点评题号、JD 对照结论与各类条数，不含逐题全文。
fn report_display(p: &FinishPreview, report: &Report) -> Value {
    report_display_parts(p.id, &p.dimensions, p.total_score, p.asked, p.answered, report)
}

fn report_display_parts(id: i64, dimensions: &[Dimension], total_score: i64, asked: i64, answered: i64, report: &Report) -> Value {
    let dims: Vec<Value> = dimensions
        .iter()
        .map(|d| {
            let score = report.dimensions.iter().find(|s| s.key == d.key);
            json!({
                "key": d.key,
                "name": d.name,
                "weight": d.weight,
                "score": score.map(|s| s.score),
                "comment": score.map(|s| excerpt(&s.comment, 80)),
            })
        })
        .collect();
    let mut reviewed: Vec<i32> = report.questions.iter().map(|q| q.question_no).collect();
    reviewed.sort_unstable();
    json!({
        "interview_id": id,
        "total_score": total_score,
        "asked": asked,
        "answered": answered,
        "dimensions": dims,
        "reviewed_questions": reviewed,
        "jd_gaps": report.jd_gaps.iter().map(|g| json!({ "jd_quote": excerpt(&g.jd_quote, 60), "status": g.status, "status_label": report::status_label(&g.status) })).collect::<Vec<_>>(),
        "improvements": report.improvements.len(),
        "resume_suggestions": report.resume_suggestions.len(),
    })
}

#[tool_router(router = interviews_router, vis = "pub")]
impl super::BossAgentMcp {
    #[tool(
        name = "list_interviews",
        description = "列出当前方向的模拟面试（最新开始在前，至多 100 条；可按 job_id 只看某一岗位、按 status 只看某一状态）：每条带岗位卡片、模式、难度、目标题量、状态（active 进行中 / completed 已完成 / aborted 已中止）、已问 / 已答题数、总分（完成后才有）与开始时间。详情用 get_interview 读取。",
        annotations(title = "面试列表", read_only_hint = true)
    )]
    async fn list_interviews(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<ListInterviewsParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_read(p.project_id).map_err(|e| envelope::err(&e))?;
        let status = status_param(p.status.as_deref()).map_err(|e| envelope::err(&e))?;
        if p.job_id.is_some_and(|id| id <= 0) {
            return Ok(envelope::err(&invalid_id("job_id")));
        }
        // 与 REST 一致：方向不存在 → 404（外部 token 可指向任意 id）
        self.state.require_project(project_id).await.map_err(|e| envelope::err(&e))?;
        let items = interviews::list(&self.state, project_id, p.job_id, status).await.map_err(|e| envelope::err(&e))?;
        envelope::ok_view(json!({ "items": items }))
    }

    #[tool(
        name = "get_interview",
        description = "读取一场模拟面试的完整记录：方案（评估维度、逐题主题 outline、是否基于简历）、状态与进度、报告（完成后才有：维度评分、逐题点评、JD 对照、建议与总分）以及全部问答消息（role 面试官 / 候选人 / 系统，kind question / answer / followup / hint / skip / summary，question_no 题号，题号 0 为开场）。面试过程中上下文被压缩后、生成报告前、以及被要求基于简历追问时，都必须用它重读本场记录，不要凭对话记忆作答；引用回答原文作证据时逐字照抄 messages 里 kind=answer 的 content。他方向 / 不存在的 id → 404。",
        annotations(title = "读取面试记录", read_only_hint = true)
    )]
    async fn get_interview(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<GetInterviewParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_read(p.project_id).map_err(|e| envelope::err(&e))?;
        if p.interview_id <= 0 {
            return Ok(envelope::err(&invalid_id("interview_id")));
        }
        self.state.require_project(project_id).await.map_err(|e| envelope::err(&e))?;
        envelope::ok_view(interviews::get_for_agent(&self.state, project_id, p.interview_id).await.map_err(|e| envelope::err(&e))?)
    }

    #[tool(
        name = "create_interview",
        description = "为岗位创建一场模拟面试（创建即开始，绑定当前 Agent 会话，之后的问答自动记录）。先读 JD（get_job）与已确认档案（get_profile），再给出方案 plan_json：dimensions 评估维度 5–12 个（key 小写标识、name 名称、weight 权重 1–100 且合计 100）、outline 逐题主题（条数 = question_target，每条 { dimension 归属维度 key, topic }）、based_on_resume 是否基于简历追问（缺省 true）。mode：comprehensive 综合面 / technical 技术面 / behavioral 行为面 / hr HR 面 / project_deep_dive 项目深挖；difficulty：auto / basic / advanced / pressure；question_target：6 / 8 / 10。同一会话已有进行中的面试时拒绝（INTERVIEW_ACTIVE）。两阶段确认：首次调用返回 requiresConfirmation 预览；用户在 UI 批准后，携带 confirmation_id 以完全相同参数重放才真正创建。创建成功后由你按 mock-interview 技能逐题提问。",
        annotations(title = "开始模拟面试", read_only_hint = false, destructive_hint = false)
    )]
    async fn create_interview(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<CreateInterviewParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_write().map_err(|e| envelope::err(&e))?;

        // 规范化在预览与重放中一致，规范化结果即票据参数；岗位与当前会话是否可建由领域函数在预览与落库时各查一遍
        let (input, params) = match create_input(&p) {
            Ok(x) => x,
            Err(e) => return Ok(envelope::err(&e)),
        };

        if p.confirmation_id.trim().is_empty() {
            return Ok(self.preview_interview_create(project_id, &input, &params).await);
        }

        let id: Uuid = p.confirmation_id.trim().parse().map_err(|_| {
            envelope::err(&AppError::confirmation(ErrorCode::ConfirmationGone, "confirmation_id 不是合法的票据 id"))
        })?;
        let ticket = self
            .state
            .confirm
            .consume(id, &scope, ACTION_CREATE_INTERVIEW, project_id, Some(input.job_id), &params)
            .map_err(|e| envelope::err(&e))?;
        announce_resolved(&self.state, AUDIT_CONSUME, &ticket, "consumed", "ok", json!({})).await;

        envelope::ok_view(interviews::create(&self.state, project_id, &input).await.map_err(|e| envelope::err(&e))?)
    }

    #[tool(
        name = "finish_interview",
        description = "提交面试报告并结束面试（只在用户同意结束后调用）。report_json：dimensions 与方案维度一一对应（key、score 1–5、comment 评语）；questions 与本场已问的每一题一一对应（question_no、highlights 亮点、weaknesses 不足（point + evidence[]：source=answer 须带逐字引用的回答原文 quote，source=profile 须带已确认档案项引用 ref 如 [P-12]，source=to_confirm 待确认）、reference_points 参考要点）；jd_gaps（jd_quote 逐字来自岗位 JD、status covered / gap / not_applicable，not_applicable 必须给 reason）；improvements 改进建议；resume_suggestions 简历建议。总分由服务端按方案权重计算，不要传 total_score。提交前先用 get_interview 重读问答，保证点评覆盖每一道已问的题。两阶段确认：首次调用返回 requiresConfirmation 预览；用户在 UI 批准后，携带 confirmation_id 以完全相同参数重放才写入报告（Markdown 写入工作区 interviews/ 目录）。提交后面试结束、问答不再记录：请停下并告诉用户去面试页查看报告。",
        annotations(title = "提交面试报告", read_only_hint = false, destructive_hint = false)
    )]
    async fn finish_interview(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<FinishInterviewParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_write().map_err(|e| envelope::err(&e))?;
        if p.interview_id <= 0 {
            return Ok(envelope::err(&invalid_id("interview_id")));
        }

        let (report, params) = match finish_input(&p) {
            Ok(x) => x,
            Err(e) => return Ok(envelope::err(&e)),
        };

        if p.confirmation_id.trim().is_empty() {
            return Ok(self.preview_interview_finish(project_id, p.interview_id, &report, &params).await);
        }

        let id: Uuid = p.confirmation_id.trim().parse().map_err(|_| {
            envelope::err(&AppError::confirmation(ErrorCode::ConfirmationGone, "confirmation_id 不是合法的票据 id"))
        })?;
        // 票据的岗位作用域取面试所属岗位（与预览出票时一致）
        let job_id = interviews::job_id_of(&self.state, project_id, p.interview_id).await.map_err(|e| envelope::err(&e))?;
        let ticket = self
            .state
            .confirm
            .consume(id, &scope, ACTION_FINISH_INTERVIEW, project_id, Some(job_id), &params)
            .map_err(|e| envelope::err(&e))?;
        announce_resolved(&self.state, AUDIT_CONSUME, &ticket, "consumed", "ok", json!({})).await;

        envelope::ok_view(interviews::finish(&self.state, project_id, p.interview_id, &report).await.map_err(|e| envelope::err(&e))?)
    }
}

impl super::BossAgentMcp {
    /// 签发 `pending` 票据并返回预览契约：岗位、模式、难度、题量与评估维度（不含逐题主题）。
    /// 岗位是否属本方向、当前会话能否新建在预览阶段完成，非法输入不出票。
    async fn preview_interview_create(&self, project_id: i64, input: &CreateInput, params: &Value) -> CallToolResult {
        let planned = async {
            let project = self.state.require_project(project_id).await?;
            let (job, past) = interviews::preview_create(&self.state, project_id, input).await?;
            Ok::<_, AppError>((project, job, past))
        }
        .await;
        let (project, job, past) = match planned {
            Ok(x) => x,
            Err(e) => return envelope::err(&e),
        };
        let mut warnings = Vec::new();
        let finished = past.iter().filter(|s| s.status == interviews::STATUS_COMPLETED).count();
        if finished > 0 {
            warnings.push(format!("该岗位已有 {finished} 场已完成的面试；新的一场单独记录，不影响旧报告"));
        }
        if !input.plan.based_on_resume {
            warnings.push("本场不基于简历追问（based_on_resume = false）".to_owned());
        }
        let body = json!({
            "action": ACTION_CREATE_INTERVIEW,
            "title": format!("开始{}（{} 题）", report::mode_label(&input.mode), input.question_target),
            "target": {
                "project_id": project_id,
                "name": project.name,
                "job_id": job.id,
                "title": job.title,
                "company": job.company,
                "salary_text": job.salary_text,
            },
            "params": plan_display(input),
            "impact": format!(
                "岗位「{} · {}」开始{}（{}），计划 {} 题{}；{} 个评估维度。面试绑定当前 Agent 会话，之后的问答自动记录，结束后由 Agent 生成报告（需再次确认）。",
                job.company,
                job.title,
                report::mode_label(&input.mode),
                report::difficulty_label(&input.difficulty),
                input.question_target,
                if input.plan.based_on_resume { "，基于简历追问" } else { "" },
                input.plan.dimensions.len(),
            ),
            "warnings": warnings,
        });
        preview_action(&self.state, ACTION_CREATE_INTERVIEW, project_id, Some(job.id), params, body).await
    }

    /// 签发 `pending` 票据并返回预览契约：总分、各维度评分、已点评题号、JD 对照与各类条数。
    /// 报告须先通过预览阶段的库内事实核对（与 consume 同一校验），非法输入不出票。
    async fn preview_interview_finish(&self, project_id: i64, interview_id: i64, report: &Report, params: &Value) -> CallToolResult {
        let planned = async {
            let project = self.state.require_project(project_id).await?;
            let preview = interviews::preview_finish(&self.state, project_id, interview_id, report).await?;
            Ok::<_, AppError>((project, preview))
        }
        .await;
        let (project, preview) = match planned {
            Ok(x) => x,
            Err(e) => return envelope::err(&e),
        };
        let job = &preview.job;
        let mut warnings = Vec::new();
        let unanswered = preview.asked - preview.answered;
        if unanswered > 0 {
            warnings.push(format!("{unanswered} 题没有回答，报告里这些题只能按未作答点评"));
        }
        if !report.resume_suggestions.is_empty() {
            warnings.push(format!("报告含 {} 条简历建议，结束后可在面试页「转入简历建议」", report.resume_suggestions.len()));
        }
        warnings.push("提交后这场面试不再记录问答；如需再面一次请新建一场".to_owned());
        let body = json!({
            "action": ACTION_FINISH_INTERVIEW,
            "title": format!("提交面试报告 · 总分 {} / 100", preview.total_score),
            "target": {
                "project_id": project_id,
                "name": project.name,
                "job_id": job.id,
                "title": job.title,
                "company": job.company,
                "salary_text": job.salary_text,
                "interview_id": preview.id,
            },
            "params": report_display(&preview, report),
            "impact": format!(
                "结束岗位「{} · {}」的面试：已问 {} 题（回答 {} 题），逐题点评 {} 条，JD 对照 {} 条，改进建议 {} 条，简历建议 {} 条。报告（Markdown）写入工作区 interviews/ 目录。",
                job.company,
                job.title,
                preview.asked,
                preview.answered,
                report.questions.len(),
                report.jd_gaps.len(),
                report.improvements.len(),
                report.resume_suggestions.len(),
            ),
            "warnings": warnings,
        });
        preview_action(&self.state, ACTION_FINISH_INTERVIEW, project_id, Some(job.id), params, body).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(dimensions: Value, outline: Value, based_on_resume: Option<bool>) -> Value {
        let mut v = json!({ "dimensions": dimensions, "outline": outline });
        if let Some(b) = based_on_resume {
            v["based_on_resume"] = json!(b);
        }
        v
    }

    fn dimensions(weights: &[i32]) -> Value {
        let names = ["rust_basics", "concurrency", "storage", "system_design", "soft_skills", "domain", "testing", "security", "performance", "ops", "product", "leadership"];
        json!(weights.iter().enumerate().map(|(i, w)| json!({ "key": names[i], "name": format!("维度{}", i + 1), "weight": w })).collect::<Vec<_>>())
    }

    fn outline(keys: &[&str]) -> Value {
        json!(keys.iter().map(|k| json!({ "dimension": k, "topic": format!("{k} 主题") })).collect::<Vec<_>>())
    }

    /// 合法方案：6 个维度合计 100，8 条提纲。
    fn create_raw() -> Value {
        json!({
            "job_id": 7,
            "mode": " technical ",
            "difficulty": "auto",
            "question_target": 8,
            "plan_json": plan(dimensions(&[20, 20, 15, 15, 20, 10]), outline(&["rust_basics", "concurrency", "storage", "system_design", "soft_skills", "domain", "rust_basics", "concurrency"]), None),
        })
    }

    #[test]
    fn create_params_are_canonical_and_idempotent() {
        let p: CreateInterviewParams = serde_json::from_value(create_raw()).unwrap();
        assert!(p.confirmation_id.is_empty());
        assert!(p.plan_json.based_on_resume, "based_on_resume 缺省为 true");
        let (input, params) = create_input(&p).unwrap();
        assert_eq!(input.mode, "technical", "枚举参数去空白");
        assert_eq!(params["plan_json"]["based_on_resume"], json!(true));
        assert_eq!(params["plan_json"]["outline"].as_array().unwrap().len(), 8);
        assert_eq!(params["plan_json"]["dimensions"][2]["weight"], json!(15));
        assert_eq!(params["job_id"], 7);
        // 规范化幂等：规范化结果再解析、再规范化不变
        let again: CreateInterviewParams = serde_json::from_value(params.clone()).unwrap();
        assert_eq!(create_input(&again).unwrap().1, params);

        // 显式 false 进入票据参数
        let mut raw = create_raw();
        raw["plan_json"]["based_on_resume"] = json!(false);
        let p: CreateInterviewParams = serde_json::from_value(raw).unwrap();
        assert_eq!(create_input(&p).unwrap().1["plan_json"]["based_on_resume"], json!(false));

        // 约束由方案解析报 400，带 details.field
        let mut raw = create_raw();
        raw["plan_json"]["outline"] = outline(&["rust_basics"]);
        let p: CreateInterviewParams = serde_json::from_value(raw).unwrap();
        let err = create_input(&p).unwrap_err();
        assert_eq!(err.code, ErrorCode::Validation);
        assert_eq!(err.details["field"], "plan_json.outline");

        let mut raw = create_raw();
        raw["mode"] = json!("phone");
        let p: CreateInterviewParams = serde_json::from_value(raw).unwrap();
        let err = create_input(&p).unwrap_err();
        assert_eq!((err.code, err.details["field"].as_str().unwrap()), (ErrorCode::Validation, "mode"));

        let mut raw = create_raw();
        raw["question_target"] = json!(9);
        let p: CreateInterviewParams = serde_json::from_value(raw).unwrap();
        assert_eq!(create_input(&p).unwrap_err().details["field"], "question_target");

        // 类型不符 → 反序列化失败（rmcp 在进工具前就回参数错误）
        for (pointer, bad) in [
            ("/job_id", json!("7")),
            ("/question_target", json!("8")),
            ("/plan_json/dimensions/0/weight", json!("20")),
            ("/plan_json", json!("x")),
        ] {
            let mut raw = create_raw();
            *raw.pointer_mut(pointer).unwrap() = bad;
            assert!(serde_json::from_value::<CreateInterviewParams>(raw).is_err(), "{pointer}");
        }
        let mut raw = create_raw();
        raw["plan_json"]["dimensions"][0]["key"] = json!(1);
        assert!(serde_json::from_value::<CreateInterviewParams>(raw.clone()).is_err());
        raw["plan_json"]["dimensions"][0]["key"] = json!("rust_basics");
        raw["plan_json"]["outline"] = json!({});
        assert!(serde_json::from_value::<CreateInterviewParams>(raw).is_err());
    }

    #[test]
    fn finish_params_are_canonical_and_idempotent() {
        let raw = json!({
            "interview_id": 3,
            "report_json": {
                "dimensions": [{ "key": "rust_basics", "score": 4, "comment": " 基础\r\n扎实 " }],
                "questions": [{
                    "question_no": 1,
                    "highlights": [" 讲清了所有权 "],
                    "weaknesses": [
                        { "point": "生命周期讲得含糊", "evidence": [
                            { "source": "answer", "quote": " 大概就是\r\n编译器帮忙检查 " },
                            { "source": "profile", "ref": 12 },
                            { "source": "profile", "ref": "P-3" },
                            { "source": "to_confirm" },
                        ]},
                        { "point": "没有举例", "evidence": [{ "source": "profile", "ref": "[P-5]" }] },
                    ],
                    "reference_points": [" borrow checker "],
                }],
                "jd_gaps": [{ "jd_quote": " 熟悉 Tokio ", "status": "gap" }, { "jd_quote": "K8s", "status": "not_applicable", "reason": " 岗位不要求 " }],
                "improvements": [" 多写 "],
                "resume_suggestions": [" 补一句项目规模 "],
            },
        });
        let p: FinishInterviewParams = serde_json::from_value(raw.clone()).unwrap();
        assert!(p.confirmation_id.is_empty());
        let (report, params) = finish_input(&p).unwrap();
        assert_eq!(params["interview_id"], 3);
        let r = &params["report_json"];
        assert_eq!(r["dimensions"][0]["comment"], "基础\n扎实", "文本规范化");
        assert_eq!(r["questions"][0]["weaknesses"][0]["evidence"][0]["quote"], "大概就是\n编译器帮忙检查");
        assert_eq!(r["questions"][0]["weaknesses"][0]["evidence"][1]["ref"], "[P-12]", "档案项引用规范化");
        assert_eq!(r["questions"][0]["weaknesses"][0]["evidence"][2]["ref"], "[P-3]");
        assert_eq!(r["questions"][0]["weaknesses"][0]["evidence"][3], json!({ "source": "to_confirm" }), "没给的引用不进参数");
        assert_eq!(r["questions"][0]["weaknesses"][1]["evidence"][0]["ref"], "[P-5]");
        assert_eq!(r["jd_gaps"][0]["jd_quote"], "熟悉 Tokio");
        assert!(r["jd_gaps"][0].get("reason").is_none());
        assert_eq!(r["jd_gaps"][1]["reason"], "岗位不要求");
        assert_eq!(r["improvements"], json!(["多写"]));
        assert_eq!(report.to_value(), r.clone(), "票据参数即入库的规范化报告");
        // 规范化幂等
        let again: FinishInterviewParams = serde_json::from_value(params.clone()).unwrap();
        assert_eq!(finish_input(&again).unwrap().1, params);

        // 缺省的列表为空数组
        let p: FinishInterviewParams = serde_json::from_value(json!({
            "interview_id": 3,
            "report_json": { "dimensions": [], "questions": [], "jd_gaps": [] }
        }))
        .unwrap();
        let (_, params) = finish_input(&p).unwrap();
        assert_eq!(params["report_json"]["improvements"], json!([]));
        assert_eq!(params["report_json"]["resume_suggestions"], json!([]));

        // 形状错误由报告解析报 400，带 details.field
        let mut bad = raw.clone();
        bad["report_json"]["questions"][0]["question_no"] = json!(0);
        let p: FinishInterviewParams = serde_json::from_value(bad).unwrap();
        let err = finish_input(&p).unwrap_err();
        assert_eq!(err.code, ErrorCode::Validation);
        assert_eq!(err.details["field"], "report_json.questions[0].question_no");

        let mut bad = raw.clone();
        bad["report_json"]["questions"][0]["weaknesses"][0]["evidence"][0]["quote"] = json!("");
        let p: FinishInterviewParams = serde_json::from_value(bad).unwrap();
        let err = finish_input(&p).unwrap_err();
        assert_eq!(err.details["field"], "report_json.questions[0].weaknesses[0].evidence[0].quote");

        // 类型不符 → 反序列化失败（rmcp 在进工具前就回参数错误）
        for (pointer, bad) in [
            ("/interview_id", json!("3")),
            ("/report_json/dimensions/0/score", json!("4")),
            ("/report_json/questions/0/highlights", json!("x")),
            ("/report_json/questions/0/weaknesses/0/evidence/0/source", json!(1)),
        ] {
            let mut raw = raw.clone();
            *raw.pointer_mut(pointer).unwrap() = bad;
            assert!(serde_json::from_value::<FinishInterviewParams>(raw).is_err(), "{pointer}");
        }
        // `answer` 证据原本没有 `ref`：布尔不是档案项引用
        let mut bad = raw.clone();
        bad["report_json"]["questions"][0]["weaknesses"][0]["evidence"][0]["ref"] = json!(true);
        assert!(serde_json::from_value::<FinishInterviewParams>(bad).is_err());
        let mut missing = raw.clone();
        missing["report_json"].as_object_mut().unwrap().remove("jd_gaps");
        assert!(serde_json::from_value::<FinishInterviewParams>(missing).is_err());
    }

    #[test]
    fn read_params_and_helpers() {
        let p: ListInterviewsParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!((p.project_id, p.job_id, p.status.as_deref()), (None, None, None));
        let p: GetInterviewParams = serde_json::from_value(json!({ "interview_id": 5 })).unwrap();
        assert_eq!((p.project_id, p.interview_id), (None, 5));
        assert!(serde_json::from_value::<GetInterviewParams>(json!({})).is_err());
        assert!(serde_json::from_value::<GetInterviewParams>(json!({ "interview_id": "5" })).is_err());

        assert_eq!((status_param(None).unwrap(), status_param(Some("")).unwrap(), status_param(Some(" completed ")).unwrap()), (None, None, Some("completed")));
        let err = status_param(Some("done")).unwrap_err();
        assert_eq!((err.code, err.message.as_str()), (ErrorCode::Validation, "status 必须是 active / completed / aborted 之一"));
        let err = invalid_id("interview_id");
        assert_eq!((err.code, err.message.as_str()), (ErrorCode::Validation, "interview_id 必须是正整数"));
        assert_eq!(err.details, json!({ "field": "interview_id", "reason": "invalid" }));
    }

    #[test]
    fn display_shapes_hide_outline_and_review_text() {
        let p: CreateInterviewParams = serde_json::from_value(create_raw()).unwrap();
        let (input, _) = create_input(&p).unwrap();
        let shown = plan_display(&input);
        assert_eq!(shown["mode_label"], "技术面");
        assert_eq!(shown["difficulty_label"], "自适应");
        assert_eq!(shown["dimensions"].as_array().unwrap().len(), 6);
        assert!(shown.get("outline").is_none(), "逐题主题不出预览");

        let p: FinishInterviewParams = serde_json::from_value(json!({
            "interview_id": 3,
            "report_json": {
                "dimensions": [{ "key": "rust_basics", "score": 4, "comment": "基础扎实" }],
                "questions": [{ "question_no": 2, "highlights": [], "weaknesses": [], "reference_points": [] }, { "question_no": 1 }],
                "jd_gaps": [{ "jd_quote": "熟悉 Tokio", "status": "gap" }],
            }
        }))
        .unwrap();
        let (report, _) = finish_input(&p).unwrap();
        let shown = report_display_parts(3, &input.plan.dimensions, 82, 2, 1, &report);
        assert_eq!(shown["reviewed_questions"], json!([1, 2]), "题号升序");
        assert_eq!(shown["dimensions"][0]["score"], 4);
        assert_eq!(shown["dimensions"][0]["comment"], "基础扎实");
        assert_eq!(shown["dimensions"][1]["score"], Value::Null, "报告没给的维度评分为 null（预览校验会拒绝，这里只看形态）");
        assert_eq!(shown["jd_gaps"][0]["status_label"], "有缺口");
        assert_eq!(
            (shown["asked"].clone(), shown["answered"].clone(), shown["total_score"].clone()),
            (json!(2), json!(1), json!(82))
        );
        assert!(shown.get("questions").is_none(), "逐题全文不出预览");
    }
}
