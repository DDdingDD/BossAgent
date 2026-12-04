//! `candidates` 工具组（PRD §4.2、F-05-02 / F-05-03 / F-05-04；ARCH §7.8、§8.5、§9.4）：
//! `list_candidates`（读）、`set_candidate_status` / `save_job_assessments`（写，两阶段确认）。
//!
//! `list_candidates` 与 REST `GET /api/candidates` 共用 [`crate::jobs::candidates`]，对话里的候选与界面一致。
//! `set_candidate_status` 一次只动一个岗位：预览即「加入候选 / 更新候选状态」卡片，用户批准后同参重放才生效（AC-05-3）；
//! 预览阶段就核对岗位归属与状态迁移，非法迁移直接 400、不签发票据；票据按岗位区分，不同岗位的卡片互不取代。
//! `save_job_assessments` 一批 ≤ 20 条一次确认：预览逐条核对（岗位归属、`covered` 只认已确认档案），未通过的项列入警告，
//! 重放时按当前库再核对一遍。方向由令牌作用域决定，外部只读 token 须显式 `project_id` 且不能写。

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{RoleServer, schemars, tool, tool_router};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::preview_action;
use crate::error::{AppError, ErrorCode};
use crate::jobs::assessment::{self, NewAssessment, verdict_label};
use crate::jobs::candidates::{self, MCP_LIMITS, status_label};
use crate::mcp::envelope;
use crate::mcp::{AUDIT_CONSUME, announce_resolved};

pub const ACTION_SET_CANDIDATE_STATUS: &str = "set_candidate_status";
pub const ACTION_SAVE_ASSESSMENTS: &str = "save_job_assessments";

/// `list_candidates` 参数：键名与 REST 查询串一致，全部可选。
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ListCandidatesParams {
    /// 仅外部只读 token 可显式指定方向；方向 token 必须留空
    pub project_id: Option<i64>,
    /// 只看某一状态：new / triaging / shortlisted / applied / interviewing / closed / skipped
    pub status: Option<String>,
    /// 上一页返回的 next_cursor；换状态筛选后不要带
    pub cursor: Option<String>,
    /// 每页条数（1–50，默认 20）
    pub limit: Option<u64>,
}

/// `set_candidate_status` 参数。
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SetCandidateStatusParams {
    /// 岗位 id（search_jobs / get_job 返回的 id）；一次只操作一个岗位
    pub job_id: i64,
    /// 目标状态：new / triaging / shortlisted / applied / interviewing / closed / skipped，只能沿状态机前进
    pub status: String,
    /// 备注（最多 500 字）：省略保持不变，空白表示清空
    #[serde(default)]
    pub note: Option<String>,
    /// 首次调用留空以获取预览；用户在 UI 批准后，携带返回的 confirmationId 以完全相同参数重放
    #[serde(default)]
    pub confirmation_id: String,
}

/// `save_job_assessments` 参数。
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SaveAssessmentsParams {
    /// 这一批岗位评估（1–20 条），每条对应一个岗位
    pub assessments: Vec<NewAssessment>,
    /// 首次调用留空以获取预览；用户在 UI 批准后，携带返回的 confirmationId 以完全相同参数重放
    #[serde(default)]
    pub confirmation_id: String,
}

/// 参数 → 查询对象：只含给出的键，键名与 REST 查询串一致，交给 [`candidates::parse_filter`] 统一校验。
fn query_of(p: &ListCandidatesParams) -> Value {
    let mut q = Map::new();
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(v) = value {
            q.insert(key.to_owned(), v);
        }
    };
    put("status", p.status.clone().map(Value::String));
    put("cursor", p.cursor.clone().map(Value::String));
    put("limit", p.limit.map(|n| json!(n)));
    Value::Object(q)
}

/// 规范化后的 `set_candidate_status` 参数（票据参数即其 JSON 形态）：未给备注时不带 `note` 键（保持不变），
/// 给了就按规范化后的文本（空白 = 清空）；状态合法性留给 [`candidates::transition`]。
#[derive(Debug)]
struct CandidateArgs {
    job_id: i64,
    status: String,
    /// `None` 保持不变；`Some("")` 清空。
    note: Option<String>,
}

impl CandidateArgs {
    fn parse(p: &SetCandidateStatusParams) -> Result<Self, AppError> {
        if p.job_id <= 0 {
            return Err(AppError::validation("job_id 必须是正整数"));
        }
        let status = p.status.trim();
        if status.is_empty() {
            return Err(AppError::validation("status 不能为空"));
        }
        let note = candidates::parse_note(p.note.as_deref())?.map(|next| next.unwrap_or_default());
        Ok(Self { job_id: p.job_id, status: status.to_owned(), note })
    }

    fn to_value(&self) -> Value {
        let mut params = json!({ "job_id": self.job_id, "status": self.status });
        if let Some(note) = &self.note {
            params["note"] = json!(note);
        }
        params
    }
}

/// 列表里每条文案去首尾空白（不动条数与空条目：逐项是否合格交给服务端部分接受）。
fn trimmed(list: &[String]) -> Vec<String> {
    list.iter().map(|s| s.trim().to_owned()).collect()
}

/// `save_job_assessments` 参数 → 票据参数：批大小先校验；每项只做规范化（去首尾空白、结论小写），规范化结果即票据参数。
fn assessment_params(p: &SaveAssessmentsParams) -> Result<Value, AppError> {
    if p.assessments.is_empty() || p.assessments.len() > assessment::BATCH_MAX {
        return Err(AppError::validation(format!("assessments 每批 1–{} 条", assessment::BATCH_MAX)));
    }
    let items = p
        .assessments
        .iter()
        .map(|a| {
            json!({
                "job_id": a.job_id,
                "verdict": a.verdict.trim().to_ascii_lowercase(),
                "covered": trimmed(&a.covered),
                "to_confirm": trimmed(&a.to_confirm),
                "gaps": trimmed(&a.gaps),
                "risks": trimmed(&a.risks),
                "reasons": trimmed(&a.reasons),
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({ "assessments": items }))
}

/// 预览文案里的结论分布，按 推荐 / 可看 / 不建议 的固定顺序，如「推荐 2、可看 1」。
fn verdict_distribution<'a>(verdicts: impl Iterator<Item = &'a str>) -> String {
    let verdicts: Vec<&str> = verdicts.collect();
    ["recommend", "review", "skip"]
        .iter()
        .filter_map(|verdict| {
            let n = verdicts.iter().filter(|v| **v == *verdict).count();
            (n > 0).then(|| format!("{} {n}", verdict_label(verdict)))
        })
        .collect::<Vec<_>>()
        .join("、")
}

#[tool_router(router = candidates_router, vis = "pub")]
impl super::BossAgentMcp {
    #[tool(
        name = "list_candidates",
        description = "列出当前方向已加入求职流程的候选岗位，最近更新的在前，可按状态筛选（new / triaging / shortlisted / applied / interviewing / closed / skipped），游标分页（每页最多 50 条，默认 20）。每条带岗位卡片、候选状态与备注；与界面候选列表一致。",
        annotations(title = "读取候选列表", read_only_hint = true)
    )]
    async fn list_candidates(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<ListCandidatesParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_read(p.project_id).map_err(|e| envelope::err(&e))?;
        // 与 REST 一致：方向不存在 → 404（外部 token 可指向任意 id）
        self.state.require_project(project_id).await.map_err(|e| envelope::err(&e))?;
        let filter = candidates::parse_filter(&query_of(&p), MCP_LIMITS).map_err(|e| envelope::err(&e))?;
        envelope::ok_view(candidates::list(&self.state, project_id, &filter).await.map_err(|e| envelope::err(&e))?)
    }

    #[tool(
        name = "set_candidate_status",
        description = "把一个岗位加入候选，或更新它的候选状态与备注。status 只能沿状态机前进：new → triaging → shortlisted → applied → interviewing → closed，triaging 也可直接 skipped；closed / skipped 是终态。用户点名「加入候选」或某个状态变化时才调用，一次一个岗位。两阶段确认：首次调用返回 requiresConfirmation 预览（写出将由什么状态变为什么状态、备注怎么改）；用户在 UI 批准后，携带 confirmation_id 以完全相同参数重放才会生效。",
        annotations(title = "加入候选 / 更新候选状态", read_only_hint = false, destructive_hint = false)
    )]
    async fn set_candidate_status(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<SetCandidateStatusParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_write().map_err(|e| envelope::err(&e))?;

        // 参数规范化在预览与重放中一致，规范化结果即票据参数
        let args = match CandidateArgs::parse(&p) {
            Ok(args) => args,
            Err(e) => return Ok(envelope::err(&e)),
        };
        let params = args.to_value();

        if p.confirmation_id.trim().is_empty() {
            return Ok(self.preview_candidate(project_id, &args, &params).await);
        }

        let id: Uuid = p.confirmation_id.trim().parse().map_err(|_| {
            envelope::err(&AppError::confirmation(ErrorCode::ConfirmationGone, "confirmation_id 不是合法的票据 id"))
        })?;
        let ticket = self
            .state
            .confirm
            .consume(id, &scope, ACTION_SET_CANDIDATE_STATUS, project_id, Some(args.job_id), &params)
            .map_err(|e| envelope::err(&e))?;
        announce_resolved(&self.state, AUDIT_CONSUME, &ticket, "consumed", "ok", json!({})).await;

        envelope::ok_view(
            candidates::put(&self.state, args.job_id, project_id, &args.status, args.note.as_deref())
                .await
                .map_err(|e| envelope::err(&e))?,
        )
    }

    #[tool(
        name = "save_job_assessments",
        description = "保存一批岗位匹配分析（每批最多 20 条，每条对应一个岗位）：结论 verdict（recommend 推荐 / review 可看 / skip 不建议）、已覆盖要求引用的档案 covered（只能用 get_profile 返回的 ref，如 [P-12]）、待确认 to_confirm、缺口 gaps（最多 3 条）、风险 risks（经验 / 学历 / 薪资，最多 3 条）、理由 reasons（1–2 条）。岗位必须属于当前方向，covered 必须是已确认档案，否则该条被拒并在 rejected 里报告，不影响其余条。同一岗位一次会话不要重复保存。两阶段确认：首次调用返回 requiresConfirmation 预览（逐条列出）；用户在 UI 批准后，携带 confirmation_id 以完全相同参数重放才会写入。",
        annotations(title = "保存岗位评估", read_only_hint = false, destructive_hint = false)
    )]
    async fn save_job_assessments(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<SaveAssessmentsParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_write().map_err(|e| envelope::err(&e))?;

        // 批大小与逐项规范化在预览与重放中一致，规范化结果即票据参数；逐项是否合格由服务端按当前库判定（部分接受）
        let params = match assessment_params(&p) {
            Ok(v) => v,
            Err(e) => return Ok(envelope::err(&e)),
        };

        if p.confirmation_id.trim().is_empty() {
            return Ok(self.preview_assessments(project_id, &params, &p.assessments).await);
        }

        let id: Uuid = p.confirmation_id.trim().parse().map_err(|_| {
            envelope::err(&AppError::confirmation(ErrorCode::ConfirmationGone, "confirmation_id 不是合法的票据 id"))
        })?;
        let ticket = self
            .state
            .confirm
            .consume(id, &scope, ACTION_SAVE_ASSESSMENTS, project_id, None, &params)
            .map_err(|e| envelope::err(&e))?;
        announce_resolved(&self.state, AUDIT_CONSUME, &ticket, "consumed", "ok", json!({})).await;

        envelope::ok_view(
            assessment::save(&self.state, project_id, &p.assessments).await.map_err(|e| envelope::err(&e))?,
        )
    }
}

impl super::BossAgentMcp {
    /// 签发 `pending` 票据并返回预览契约：标题区分加入 / 更新，影响写出状态与备注的变化，终态与无变化作为警告。
    async fn preview_candidate(&self, project_id: i64, args: &CandidateArgs, params: &Value) -> CallToolResult {
        let planned = async {
            let project = self.state.require_project(project_id).await?;
            let planned =
                candidates::plan_put(&self.state, args.job_id, project_id, &args.status, args.note.as_deref()).await?;
            Ok::<_, AppError>((project, planned))
        }
        .await;
        let (project, planned) = match planned {
            Ok(x) => x,
            Err(e) => return envelope::err(&e),
        };
        let job = &planned.job;
        let target = status_label(&planned.target);
        let mut impact = match &planned.current {
            None => format!("岗位「{} · {}」加入候选，状态「{target}」。", job.title, job.company),
            Some(current) if planned.status_changes() => {
                format!(
                    "岗位「{} · {}」的候选状态由「{}」改为「{target}」。",
                    job.title,
                    job.company,
                    status_label(current)
                )
            }
            Some(_) => format!("岗位「{} · {}」的候选状态保持「{target}」。", job.title, job.company),
        };
        if planned.note_changes() {
            match &planned.note {
                Some(Some(next)) => impact.push_str(&format!("备注改为「{next}」。")),
                _ => impact.push_str("备注清空。"),
            }
        }
        let mut warnings = Vec::new();
        if candidates::is_terminal(&planned.target) {
            warnings.push(format!("「{target}」是终态，之后不能再改为其他状态"));
        }
        if !planned.status_changes() && !planned.note_changes() {
            warnings.push("状态与备注都不会变化".to_owned());
        }
        let body = json!({
            "action": ACTION_SET_CANDIDATE_STATUS,
            "title": if planned.current.is_none() { "加入候选".to_owned() } else { "更新候选状态".to_owned() },
            "target": {
                "project_id": project_id,
                "name": project.name,
                "job_id": job.id,
                "title": job.title,
                "company": job.company,
                "salary_text": job.salary_text,
            },
            "params": params,
            "impact": impact,
            "warnings": warnings,
        });
        preview_action(&self.state, ACTION_SET_CANDIDATE_STATUS, project_id, Some(args.job_id), params, body).await
    }

    /// 签发 `pending` 票据并返回预览契约：逐条列出将通过的评估，未通过的项作为警告；一项都不过 → 400、不签发。
    async fn preview_assessments(&self, project_id: i64, params: &Value, batch: &[NewAssessment]) -> CallToolResult {
        let planned = async {
            let project = self.state.require_project(project_id).await?;
            let plan = assessment::plan(&self.state, project_id, batch).await?;
            Ok::<_, AppError>((project, plan))
        }
        .await;
        let (project, plan) = match planned {
            Ok(x) => x,
            Err(e) => return envelope::err(&e),
        };
        let body = json!({
            "action": ACTION_SAVE_ASSESSMENTS,
            "title": format!("保存岗位评估 × {}", plan.accepted.len()),
            "target": { "project_id": project_id, "name": project.name },
            "params": params,
            "impact": format!(
                "把 {} 条岗位评估写入岗位库（{}），在岗位详情里可见；评估只作参考，不改变粗评分与排序。",
                plan.accepted.len(),
                verdict_distribution(plan.accepted.iter().map(|p| p.assessment.verdict.as_str())),
            ),
            "items": plan
                .accepted
                .iter()
                .map(|p| {
                    json!({
                        "job_id": p.job.id,
                        "title": p.job.title,
                        "company": p.job.company,
                        "verdict": verdict_label(&p.assessment.verdict),
                        "covered": p.assessment.covered.iter().map(|id| format!("[P-{id}]")).collect::<Vec<_>>(),
                    })
                })
                .collect::<Vec<_>>(),
            "warnings": plan
                .rejected
                .iter()
                .map(|r| format!("assessments[{}] 未通过，不会写入：{}", r.index, r.reason))
                .collect::<Vec<_>>(),
        });
        preview_action(&self.state, ACTION_SAVE_ASSESSMENTS, project_id, None, params, body).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::candidates::parse_filter;

    /// 一条评估参数的 JSON 形态（带首尾空白，用来验证规范化）。
    fn raw_json(job_id: i64, verdict: &str) -> Value {
        json!({
            "job_id": job_id,
            "verdict": verdict,
            "covered": [" [P-1] "],
            "to_confirm": [" 是否接受出差？ "],
            "gaps": [],
            "risks": [],
            "reasons": [" 技能匹配 "],
        })
    }

    #[test]
    fn list_queries_map_to_rest_keys() {
        let p: ListCandidatesParams =
            serde_json::from_value(json!({ "status": "applied", "limit": 5, "cursor": "2026|3" })).unwrap();
        assert_eq!(query_of(&p), json!({ "status": "applied", "limit": 5, "cursor": "2026|3" }));
        let p: ListCandidatesParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!(query_of(&p), json!({}));
        assert_eq!(parse_filter(&query_of(&p), MCP_LIMITS).unwrap().limit, 20);
        // 类型不符 → 反序列化失败（rmcp 在进工具前就回参数错误）
        assert!(serde_json::from_value::<ListCandidatesParams>(json!({ "limit": "many" })).is_err());
        assert!(serde_json::from_value::<ListCandidatesParams>(json!({ "status": 7 })).is_err());
    }

    #[test]
    fn candidate_args_are_canonical_and_the_ticket_carries_the_job() {
        let p: SetCandidateStatusParams =
            serde_json::from_value(json!({ "job_id": 5, "status": " shortlisted ", "note": "  已投递 " })).unwrap();
        let args = CandidateArgs::parse(&p).unwrap();
        assert_eq!((args.job_id, args.status.as_str(), args.note.as_deref()), (5, "shortlisted", Some("已投递")));
        assert_eq!(args.to_value(), json!({ "job_id": 5, "status": "shortlisted", "note": "已投递" }));
        // 省略备注 = 保持不变（票据参数不带 note）；空白 = 清空；null 视同省略
        let p: SetCandidateStatusParams = serde_json::from_value(json!({ "job_id": 5, "status": "new" })).unwrap();
        assert_eq!(CandidateArgs::parse(&p).unwrap().to_value(), json!({ "job_id": 5, "status": "new" }));
        let p: SetCandidateStatusParams =
            serde_json::from_value(json!({ "job_id": 5, "status": "new", "note": "   ", "confirmation_id": "" }))
                .unwrap();
        assert_eq!(CandidateArgs::parse(&p).unwrap().to_value(), json!({ "job_id": 5, "status": "new", "note": "" }));
        let p: SetCandidateStatusParams =
            serde_json::from_value(json!({ "job_id": 5, "status": "new", "note": null })).unwrap();
        assert_eq!(CandidateArgs::parse(&p).unwrap().note, None);

        for (args, message) in [
            (json!({ "job_id": 0, "status": "new" }), "job_id 必须是正整数"),
            (json!({ "job_id": 5, "status": "  " }), "status 不能为空"),
            (json!({ "job_id": 5, "status": "new", "note": "a\nb" }), "note 不能包含控制字符"),
            (json!({ "job_id": 5, "status": "new", "note": "长".repeat(501) }), "note 最多 500 字"),
        ] {
            let p: SetCandidateStatusParams = serde_json::from_value(args.clone()).unwrap();
            assert_eq!(CandidateArgs::parse(&p).unwrap_err().message, message, "{args}");
        }
        // job_id / status 必填；类型不符 → 反序列化失败
        assert!(serde_json::from_value::<SetCandidateStatusParams>(json!({ "status": "new" })).is_err());
        assert!(serde_json::from_value::<SetCandidateStatusParams>(json!({ "job_id": "5", "status": "new" })).is_err());
        assert!(serde_json::from_value::<SetCandidateStatusParams>(json!({ "job_id": 5, "status": 1 })).is_err());
    }

    #[test]
    fn assessment_params_are_trimmed_and_batch_size_is_checked() {
        let p: SaveAssessmentsParams =
            serde_json::from_value(json!({ "assessments": [raw_json(1, " Recommend "), raw_json(2, "skip")] }))
                .unwrap();
        let params = assessment_params(&p).unwrap();
        let canonical = |job_id: i64, verdict: &str| {
            json!({
                "job_id": job_id, "verdict": verdict, "covered": ["[P-1]"], "to_confirm": ["是否接受出差？"],
                "gaps": [], "risks": [], "reasons": ["技能匹配"],
            })
        };
        assert_eq!(params, json!({ "assessments": [canonical(1, "recommend"), canonical(2, "skip")] }));
        // 规范化是幂等的：重放时模型多带的空白不影响指纹
        let again: SaveAssessmentsParams =
            serde_json::from_value(json!({ "assessments": params["assessments"], "confirmation_id": "x" })).unwrap();
        assert_eq!(assessment_params(&again).unwrap(), params);

        for (batch, message) in [
            (json!([]), "assessments 每批 1–20 条"),
            (json!((1..=21).map(|i| raw_json(i, "skip")).collect::<Vec<_>>()), "assessments 每批 1–20 条"),
        ] {
            let p: SaveAssessmentsParams = serde_json::from_value(json!({ "assessments": batch })).unwrap();
            assert_eq!(assessment_params(&p).unwrap_err().message, message);
        }
        // assessments 必填；reasons 必填（每条至少 1 条由服务端校验）；类型不符 → 反序列化失败
        assert!(serde_json::from_value::<SaveAssessmentsParams>(json!({})).is_err());
        assert!(
            serde_json::from_value::<SaveAssessmentsParams>(
                json!({ "assessments": [{ "job_id": 1, "verdict": "skip" }] })
            )
            .is_err()
        );
        assert!(serde_json::from_value::<SaveAssessmentsParams>(json!({ "assessments": "x" })).is_err());
        assert!(
            serde_json::from_value::<SaveAssessmentsParams>(
                json!({ "assessments": [raw_json(1, "skip"), { "job_id": "2", "verdict": "skip", "reasons": ["x"] }] })
            )
            .is_err()
        );

        // 结论分布按固定顺序，只列出现的
        assert_eq!(
            verdict_distribution(["skip", "recommend", "review", "recommend"].into_iter()),
            "推荐 2、可看 1、不建议 1"
        );
        assert_eq!(verdict_distribution(std::iter::empty()), "");
    }
}
