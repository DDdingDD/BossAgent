//! `profile` 工具组（PRD §4.2、F-03-03 / F-03-06；ARCH §7.8、§8.5、§9.4）：`get_profile`（读）、
//! `upsert_profile_items` / `confirm_profile_items`（写，两阶段确认）。
//!
//! `get_profile` 与 REST `GET /api/profile/items` 共用 [`crate::profile::items`]，但只返回已确认项，
//! 每项带 `ref: "[P-<id>]"`（岗位评估引用档案项的唯一写法）。`upsert_profile_items` 只接受简历来源的项：
//! `source_quote` 必须能在简历原文中定位，`source_ref`（版本 + 偏移）由服务端生成；写入的项一律待确认，
//! 须由用户在档案页审阅。`confirm_profile_items` 只在用户于对话中明确点名要确认的项时调用，卡片本身就是那次明示同意。

use std::collections::BTreeMap;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{RoleServer, schemars, tool, tool_router};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::preview_action;
use crate::error::{AppError, ErrorCode};
use crate::mcp::envelope;
use crate::mcp::{AUDIT_CONSUME, announce_resolved};
use crate::profile::items::{self, NewItem, ResumeUpsert, StatusChange};
use crate::resumes::service::{self, ResumeView};
use crate::storage::repos::projects::Project;

pub const ACTION_UPSERT_PROFILE_ITEMS: &str = "upsert_profile_items";
pub const ACTION_CONFIRM_PROFILE_ITEMS: &str = "confirm_profile_items";

/// `upsert_profile_items` 每批上限（PRD：Agent 批量 ≤ 50）。
pub const UPSERT_BATCH_MAX: usize = 50;

/// `get_profile` 参数：键名与 REST 查询串一致，全部可选；只返回已确认项。
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct GetProfileParams {
    /// 仅外部只读 token 可显式指定方向；方向 token 必须留空
    pub project_id: Option<i64>,
    /// 只看某一类型：basic_info / skill / experience / project / education / cert / achievement / summary
    pub kind: Option<String>,
    /// 上一页返回的 next_cursor；换类型筛选后不要带
    pub cursor: Option<String>,
    /// 每页条数（1–200，默认 50）
    pub limit: Option<u64>,
}

/// `upsert_profile_items` 的一项。
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct UpsertItem {
    /// 类型：basic_info / skill / experience / project / education / cert / achievement / summary
    pub kind: String,
    /// 标题（1–200 字），如 "Rust" 或 "某公司 · 后端工程师"；同一简历版本下同类型同标题视为同一项
    pub label: String,
    /// 结构化详情（对象，≤ 8 KB），形状按类型约定；不得包含联系方式
    #[serde(default = "empty_object")]
    pub detail: Value,
    /// 熟练度，仅 skill 类型可填：了解 / 熟悉 / 掌握 / 熟练 / 精通
    #[serde(default)]
    pub proficiency: Option<String>,
    /// 简历原文的连续片段（10–2000 字，逐字照抄、不改写）；服务端据此定位来源，定位不到该项会被拒绝
    pub source_quote: String,
}

fn empty_object() -> Value {
    json!({})
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct UpsertProfileItemsParams {
    /// 要解析的简历版本 id（get_resume 返回的 resume.id）；缺省取最新版本
    #[serde(default)]
    pub resume_id: Option<i64>,
    /// 抽取出的档案项（1–50 条）
    pub items: Vec<UpsertItem>,
    /// 首次调用留空以获取预览；用户在 UI 批准后，携带返回的 confirmationId 以完全相同参数重放
    #[serde(default)]
    pub confirmation_id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ConfirmProfileItemsParams {
    /// 要确认的档案项 id（1–200 个，全部须为待确认状态）
    pub ids: Vec<i64>,
    /// 首次调用留空以获取预览；用户在 UI 批准后，携带返回的 confirmationId 以完全相同参数重放
    #[serde(default)]
    pub confirmation_id: String,
}

/// 参数 → 查询对象：键名与 REST 查询串一致，交给 [`items::parse_filter`] 统一校验；状态固定为已确认。
fn query_of(p: &GetProfileParams) -> Value {
    let mut q = Map::new();
    q.insert("status".into(), json!("confirmed"));
    if let Some(kind) = &p.kind {
        q.insert("kind".into(), json!(kind));
    }
    if let Some(cursor) = &p.cursor {
        q.insert("cursor".into(), json!(cursor));
    }
    if let Some(limit) = p.limit {
        q.insert("limit".into(), json!(limit));
    }
    Value::Object(q)
}

/// 参数 → 票据参数：去首尾空白，空熟练度 / 空 `resume_id` 视为未给；字段级合法性留给逐项校验（部分接受）。
fn upsert_params(p: &UpsertProfileItemsParams) -> Result<Value, AppError> {
    if p.items.is_empty() || p.items.len() > UPSERT_BATCH_MAX {
        return Err(AppError::validation(format!("items 每批 1–{UPSERT_BATCH_MAX} 项")));
    }
    if p.resume_id.is_some_and(|id| id <= 0) {
        return Err(AppError::validation("resume_id 必须是正整数"));
    }
    let items = p
        .items
        .iter()
        .map(|item| {
            let mut v = json!({
                "kind": item.kind.trim(),
                "label": item.label.trim(),
                "detail": item.detail,
                "source_quote": item.source_quote.trim(),
            });
            if let Some(proficiency) = item.proficiency.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                v["proficiency"] = json!(proficiency);
            }
            v
        })
        .collect::<Vec<_>>();
    Ok(json!({ "resume_id": p.resume_id, "items": items }))
}

/// 票据参数 → 待写入的项：来源固定为简历、指向同一简历版本；`source_ref` 由服务端定位生成，不信任自报。
fn items_of(params: &Value, resume_id: i64) -> Result<Vec<NewItem>, AppError> {
    params["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| {
            let mut item = NewItem::from_json(v)?;
            item.source = "resume".into();
            item.source_ref = Value::Null;
            item.resume_id = Some(resume_id);
            Ok(item)
        })
        .collect()
}

/// 票据用的 id 列表：排序去重，与调用方给出的顺序无关。
fn confirm_ids(raw: &[i64]) -> Vec<i64> {
    let mut ids = raw.to_vec();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// 预览文案里的类型名。
fn kind_label(kind: &str) -> &'static str {
    match kind {
        "basic_info" => "基本信息",
        "skill" => "技能",
        "experience" => "经历",
        "project" => "项目",
        "education" => "教育",
        "cert" => "证书",
        "achievement" => "成就",
        _ => "总结",
    }
}

/// 类型分布文案，如「经历 1、技能 2」。
fn kind_distribution<'a>(kinds: impl Iterator<Item = &'a str>) -> String {
    let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    for kind in kinds {
        *counts.entry(kind_label(kind)).or_default() += 1;
    }
    counts.into_iter().map(|(label, n)| format!("{label} {n}")).collect::<Vec<_>>().join("、")
}

#[tool_router(router = profile_router, vis = "pub")]
impl super::BossAgentMcp {
    #[tool(
        name = "get_profile",
        description = "读取当前方向的求职档案，只返回用户已确认的档案项（待确认 / 已拒绝的项不可见）。每项带稳定引用 ref（如 [P-12]）：岗位评估等引用档案时只能使用这里返回的 ref。可按类型筛选、游标分页（每页最多 200 条，默认 50）。",
        annotations(title = "读取已确认档案", read_only_hint = true)
    )]
    async fn get_profile(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<GetProfileParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_read(p.project_id).map_err(|e| envelope::err(&e))?;
        // 与 REST 一致：方向不存在 → 404（外部 token 可指向任意 id）
        self.state.require_project(project_id).await.map_err(|e| envelope::err(&e))?;
        let filter = items::parse_filter(&query_of(&p), items::MCP_LIMITS).map_err(|e| envelope::err(&e))?;
        envelope::ok_view(items::list(&self.state, project_id, &filter).await.map_err(|e| envelope::err(&e))?)
    }

    #[tool(
        name = "upsert_profile_items",
        description = "把从简历中抽取的档案项写入当前方向（每批最多 50 项）。只接受简历来源：每项的 source_quote 必须是简历原文里逐字照抄的连续片段（10–2000 字），服务端据此定位来源，定位不到的项被拒绝并在 rejected 里报告，不影响其余项；同一简历版本下同类型同标题的待确认项会被重写，已确认 / 已拒绝的项不动并计入 skipped。写入的项都是待确认状态，必须由用户在档案页审阅，不能代替用户确认。两阶段确认：首次调用返回 requiresConfirmation 预览；用户在 UI 批准后，携带 confirmation_id 以完全相同参数重放才会写入。不得提交联系方式（手机 / 邮箱 / 微信 / 地址 / 证件号）。",
        annotations(title = "解析简历档案", read_only_hint = false, destructive_hint = false)
    )]
    async fn upsert_profile_items(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<UpsertProfileItemsParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_write().map_err(|e| envelope::err(&e))?;

        // 缺省“最新简历”也要落成具体版本，保证预览与重放的票据目标一致。
        let params = match self.canonical_upsert_params(project_id, &p).await {
            Ok(v) => v,
            Err(e) => return Ok(envelope::err(&e)),
        };

        if p.confirmation_id.trim().is_empty() {
            return Ok(self.preview_upsert(project_id, &params).await);
        }

        let id: Uuid = p.confirmation_id.trim().parse().map_err(|_| {
            envelope::err(&AppError::confirmation(ErrorCode::ConfirmationGone, "confirmation_id 不是合法的票据 id"))
        })?;
        let ticket = self
            .state
            .confirm
            .consume(id, &scope, ACTION_UPSERT_PROFILE_ITEMS, project_id, None, &params)
            .map_err(|e| envelope::err(&e))?;
        announce_resolved(&self.state, AUDIT_CONSUME, &ticket, "consumed", "ok", json!({})).await;

        // 按当前库重新规划：预览之后用户可能已审过同键项（与预览同一口径，只是数量可能不同）
        let (_, _, plan) = self.plan_upsert(project_id, &params).await.map_err(|e| envelope::err(&e))?;
        envelope::ok_view(
            items::apply_resume_upsert(&self.state, project_id, plan).await.map_err(|e| envelope::err(&e))?,
        )
    }

    #[tool(
        name = "confirm_profile_items",
        description = "确认用户在对话中明确点名要确认的档案项（全部须为待确认状态）；只有用户明确说出要确认哪些项时才调用，不得替用户决定。确认后的项进入求职画像并触发岗位重新评分。两阶段确认：首次调用返回 requiresConfirmation 预览（列出每一项）；用户在 UI 批准后，携带 confirmation_id 以完全相同参数重放才会生效。",
        annotations(title = "确认档案项", read_only_hint = false, destructive_hint = false)
    )]
    async fn confirm_profile_items(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<ConfirmProfileItemsParams>,
    ) -> Result<CallToolResult, CallToolResult> {
        let scope = self.scope(&ctx)?;
        let project_id = scope.resolve_write().map_err(|e| envelope::err(&e))?;

        let ids = confirm_ids(&p.ids);
        let params = json!({ "ids": ids });

        if p.confirmation_id.trim().is_empty() {
            return Ok(self.preview_confirm(project_id, &ids, &params).await);
        }

        let id: Uuid = p.confirmation_id.trim().parse().map_err(|_| {
            envelope::err(&AppError::confirmation(ErrorCode::ConfirmationGone, "confirmation_id 不是合法的票据 id"))
        })?;
        let ticket = self
            .state
            .confirm
            .consume(id, &scope, ACTION_CONFIRM_PROFILE_ITEMS, project_id, None, &params)
            .map_err(|e| envelope::err(&e))?;
        announce_resolved(&self.state, AUDIT_CONSUME, &ticket, "consumed", "ok", json!({})).await;

        let out = items::set_status(&self.state, project_id, &ids, StatusChange::Confirm)
            .await
            .map_err(|e| envelope::err(&e))?;
        Ok(envelope::ok(json!({ "confirmed": out.affected, "counts": out.counts })))
    }
}

impl super::BossAgentMcp {
    /// 把缺省的“最新简历”解析为具体 id；预览签发与重放消费必须用同一规范化结果计算指纹。
    async fn canonical_upsert_params(
        &self,
        project_id: i64,
        p: &UpsertProfileItemsParams,
    ) -> Result<Value, AppError> {
        let mut params = upsert_params(p)?;
        if params["resume_id"].is_null() {
            let row = service::latest_row(&self.state, project_id).await?;
            params["resume_id"] = json!(row.id);
        }
        Ok(params)
    }

    /// 按票据钉定的简历版本规划这一批；预览与重放都按当前库判定项的新增 / 重写 / 跳过。
    async fn plan_upsert(
        &self,
        project_id: i64,
        params: &Value,
    ) -> Result<(Project, ResumeView, ResumeUpsert), AppError> {
        let project = self.state.require_project(project_id).await?;
        let resume_id = params["resume_id"]
            .as_i64()
            .ok_or_else(|| AppError::internal("简历票据参数缺少 resume_id"))?;
        let row = service::get_row(&self.state, project_id, resume_id).await?;
        let text = service::read_row_text(&self.state, &project, &row)?;
        let plan = items::plan_resume_items(row.id, row.version, &text.text, items_of(params, row.id)?);
        items::ensure_acceptable(&plan)?;
        Ok((project, ResumeView::new(&row), plan))
    }

    /// 签发 `pending` 票据并返回预览契约：标题为将写入的项数，警告列出被拒与跳过的项。
    async fn preview_upsert(&self, project_id: i64, params: &Value) -> CallToolResult {
        let planned = async {
            let (project, resume, plan) = self.plan_upsert(project_id, params).await?;
            let preview = items::preview_resume_upsert(&self.state, project_id, &plan).await?;
            Ok::<_, AppError>((project, resume, plan, preview))
        }
        .await;
        let (project, resume, plan, preview) = match planned {
            Ok(x) => x,
            Err(e) => return envelope::err(&e),
        };
        let written = plan.accepted.iter().filter(|(index, _)| !preview.skipped.contains(index));
        let mut warnings: Vec<String> =
            plan.rejected.iter().map(|r| format!("items[{}] 未通过，不会写入：{}", r.index, r.reason)).collect();
        if !preview.skipped.is_empty() {
            warnings.push(format!(
                "{} 项与已确认 / 已拒绝的档案项同类型同标题，将跳过（下标 {:?}）",
                preview.skipped.len(),
                preview.skipped
            ));
        }
        let total = preview.create + preview.update;
        let body = json!({
            "action": ACTION_UPSERT_PROFILE_ITEMS,
            "title": format!("解析简历档案 → 新增 {total} 项"),
            "target": {
                "project_id": project_id,
                "name": project.name,
                "resume_id": resume.id,
                "resume_version": resume.version,
                "file_name": resume.file_name,
            },
            "params": params,
            "impact": format!(
                "按简历 v{} 写入 {total} 项待确认档案（{}），其中 {} 项重写已有的待确认项；全部需要你在档案页审阅，确认后才进入求职画像。",
                resume.version,
                kind_distribution(written.map(|(_, item)| item.kind.as_str())),
                preview.update,
            ),
            "warnings": warnings,
        });
        preview_action(&self.state, ACTION_UPSERT_PROFILE_ITEMS, project_id, None, params, body).await
    }

    /// 签发 `pending` 票据并返回预览契约：逐项列出将要确认的档案。
    async fn preview_confirm(&self, project_id: i64, ids: &[i64], params: &Value) -> CallToolResult {
        let planned = async {
            let project = self.state.require_project(project_id).await?;
            let items = items::pending(&self.state, project_id, ids).await?;
            Ok::<_, AppError>((project, items))
        }
        .await;
        let (project, items) = match planned {
            Ok(x) => x,
            Err(e) => return envelope::err(&e),
        };
        let body = json!({
            "action": ACTION_CONFIRM_PROFILE_ITEMS,
            "title": format!("确认档案项 × {}", items.len()),
            "target": { "project_id": project_id, "name": project.name },
            "params": params,
            "impact": format!(
                "{} 项待确认档案变为已确认，立即进入求职画像并重新评分全库岗位；类型：{}",
                items.len(),
                kind_distribution(items.iter().map(|i| i.kind.as_str())),
            ),
            "items": items.iter().map(|i| json!({ "ref": i.r#ref, "kind": i.kind, "label": i.label })).collect::<Vec<_>>(),
            "warnings": [],
        });
        preview_action(&self.state, ACTION_CONFIRM_PROFILE_ITEMS, project_id, None, params, body).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::repos::profile::ProfileFilter;

    fn item(kind: &str, label: &str, quote: &str) -> UpsertItem {
        UpsertItem {
            kind: kind.into(),
            label: label.into(),
            detail: json!({}),
            proficiency: None,
            source_quote: quote.into(),
        }
    }

    #[test]
    fn upsert_params_are_canonical_and_items_are_resume_sourced() {
        // 缺省：最新简历；未给 detail 按空对象；空熟练度 / 空 resume_id 视为未给；首尾空白去掉
        let p = UpsertProfileItemsParams {
            resume_id: None,
            items: vec![UpsertItem {
                proficiency: Some("  ".into()),
                source_quote: " 熟悉 Go 语言 ".into(),
                ..item(" skill ", "Go", "")
            }],
            confirmation_id: String::new(),
        };
        let params = upsert_params(&p).unwrap();
        assert_eq!(
            params,
            json!({ "resume_id": null, "items": [{ "kind": "skill", "label": "Go", "detail": {}, "source_quote": "熟悉 Go 语言" }] })
        );
        let items = items_of(&params, 7).unwrap();
        // 写入的项固定为简历来源、指向同一简历版本，自报的定位一概不带
        assert_eq!(
            (items[0].source.as_str(), items[0].resume_id, items[0].source_ref.clone()),
            ("resume", Some(7), Value::Null)
        );

        let p: UpsertProfileItemsParams = serde_json::from_value(json!({
            "resume_id": 3,
            "confirmation_id": "",
            "items": [
                { "kind": "skill", "label": " Rust ", "detail": { "category": "语言" }, "proficiency": " 熟悉 ", "source_quote": " 熟悉 Rust 与 Tokio " },
                { "kind": "experience", "label": "某公司 · 后端", "source_quote": "负责电商系统的设计与落地工作" },
            ],
        }))
        .unwrap();
        let params = upsert_params(&p).unwrap();
        assert_eq!(
            params,
            json!({
                "resume_id": 3,
                "items": [
                    { "kind": "skill", "label": "Rust", "detail": { "category": "语言" }, "source_quote": "熟悉 Rust 与 Tokio", "proficiency": "熟悉" },
                    { "kind": "experience", "label": "某公司 · 后端", "detail": {}, "source_quote": "负责电商系统的设计与落地工作" },
                ],
            })
        );
        // detail 不是对象在参数解析时即失败；其余字段级问题留给逐项校验（部分接受）
        let p: UpsertProfileItemsParams = serde_json::from_value(
            json!({ "items": [{ "kind": "skill", "label": "Go", "detail": "不是对象", "source_quote": "x" }] }),
        )
        .unwrap();
        assert!(items_of(&upsert_params(&p).unwrap(), 1).is_err());

        // 批大小与 resume_id
        let too_many = UpsertProfileItemsParams {
            items: vec![item("skill", "Go", "x"); UPSERT_BATCH_MAX + 1],
            ..Default::default()
        };
        assert_eq!(upsert_params(&too_many).unwrap_err().message, "items 每批 1–50 项");
        let empty = UpsertProfileItemsParams::default();
        assert_eq!(upsert_params(&empty).unwrap_err().message, "items 每批 1–50 项");
        let bad_id = UpsertProfileItemsParams {
            resume_id: Some(0),
            items: vec![item("skill", "Go", "x")],
            confirmation_id: String::new(),
        };
        assert_eq!(upsert_params(&bad_id).unwrap_err().message, "resume_id 必须是正整数");
        // 类型不符 → 反序列化失败（rmcp 在进工具前就回参数错误）；items 必填
        assert!(serde_json::from_value::<UpsertProfileItemsParams>(json!({ "resume_id": "3", "items": [] })).is_err());
        assert!(serde_json::from_value::<UpsertProfileItemsParams>(json!({})).is_err());
    }

    #[test]
    fn profile_queries_are_confirmed_only_and_confirm_ids_are_normalised() {
        let p: GetProfileParams =
            serde_json::from_value(json!({ "kind": "skill", "limit": 20, "cursor": "skill|9" })).unwrap();
        assert_eq!(query_of(&p), json!({ "status": "confirmed", "kind": "skill", "limit": 20, "cursor": "skill|9" }));
        let p: GetProfileParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!(query_of(&p), json!({ "status": "confirmed" }));
        // 类型 / 游标 / 页长的合法性由 parse_filter 把关（与 REST 同一口径），且状态不会被参数改写
        assert!(
            items::parse_filter(
                &query_of(&GetProfileParams { kind: Some("nope".into()), ..Default::default() }),
                items::MCP_LIMITS
            )
            .is_err()
        );
        assert_eq!(
            items::parse_filter(&query_of(&p), items::MCP_LIMITS).unwrap(),
            ProfileFilter { status: Some("confirmed".into()), kind: None, cursor: None, limit: 50 }
        );

        assert_eq!(confirm_ids(&[9, 3, 9, 1]), [1, 3, 9]);
        // 分布文案按类型名排序，与调用顺序无关
        assert_eq!(kind_distribution(["skill", "experience", "skill"].into_iter()), "技能 2、经历 1");
        assert_eq!(kind_distribution(std::iter::empty()), "");
        // ids 必填；缺 confirmation_id 即预览
        assert!(serde_json::from_value::<ConfirmProfileItemsParams>(json!({})).is_err());
        let p: ConfirmProfileItemsParams = serde_json::from_value(json!({ "ids": [4] })).unwrap();
        assert_eq!((p.ids, p.confirmation_id.as_str()), (vec![4], ""));
    }
}
