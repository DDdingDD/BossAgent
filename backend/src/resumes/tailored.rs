//! 定制简历（ARCH §10.6；PRD §3.7、F-07-04 / F-07-05；AC-07-1 ~ AC-07-8）：以结构化内容块为事实源，保存前逐块做证据
//! 校验（规则在 [`crate::evidence`]），服务端渲染 Markdown 并落盘到 `<workspace>/tailored/`，同时冻结证据快照。
//!
//! - Agent 生成（MCP `save_tailored_resume`，[`save`]）：所依据的建议必须是本方向、同岗位、声明的版本且已审阅；
//!   该岗位已有简历时必须带相符的 `expected_revision`；全部内容块严格校验。
//! - 界面编辑（REST `PUT /api/tailored/:id`，[`update`]）：与上一版完全相同的块证据已冻结、跳过校验（AC-07-6），
//!   其余块严格校验（AC-07-5）。建议此后被重新生成只影响改动过的建议来源块，未变动的历史块不受影响。
//!
//! 文件：`<workspace>/tailored/<id>-<safe公司>-<safe职位>-resume.md`，先写 `.tmp` 再改名；库里只存相对 `<HOME>` 的路径。

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json};

use crate::error::{AppError, ErrorCode};
use crate::evidence::{self, ContentBlock, DbLookup, SuggestionContext, TailoredTarget};
use crate::state::AppState;
use crate::storage::repos::jobs::{JobRepo, JobRow};
use crate::storage::repos::projects::{Project, ProjectRepo};
use crate::storage::repos::suggestions::{SuggestionRepo, SuggestionRow};
use crate::storage::repos::tailored::{TailoredRepo, TailoredRow};
use crate::util::now_iso;
use crate::workspace::safe_name;

use super::suggestions::{JobBrief, json_text, row_for_evidence_in_conn};

/// 内容块视图（REST / MCP 共用）。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct BlockView {
    pub block_id: String,
    pub kind: String,
    pub text: String,
    pub profile_item_ids: Vec<i64>,
    pub profile_refs: Vec<String>,
    pub suggestion_item_id: Option<i32>,
    /// 建议来源引用 `S<n>`；非建议来源块为 `None`。
    pub source_ref: Option<String>,
    pub content_hash: String,
}

impl From<&ContentBlock> for BlockView {
    fn from(block: &ContentBlock) -> Self {
        Self {
            block_id: block.block_id.clone(),
            kind: block.kind.clone(),
            text: block.text.clone(),
            profile_item_ids: block.profile_item_ids.clone(),
            profile_refs: evidence::profile_refs(&block.profile_item_ids),
            suggestion_item_id: block.suggestion_item_id,
            source_ref: block.suggestion_item_id.map(|id| format!("S{id}")),
            content_hash: block.content_hash.clone(),
        }
    }
}

/// 定制简历详情（REST / MCP 共用）。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TailoredView {
    pub id: i64,
    pub project_id: i64,
    pub job_id: i64,
    pub job: JobBrief,
    pub suggestion_id: i64,
    pub suggestion_revision: i32,
    pub blocks: Vec<BlockView>,
    /// 服务端按内容块渲染的 Markdown（与文件内容一致）。
    pub content_md: String,
    /// 落盘文件名。
    pub file_name: String,
    /// 相对 `<HOME>` 的路径（`/` 分隔）；文件尚未写入时为 `None`。
    pub file_path: Option<String>,
    /// 保存时冻结的证据快照（档案项内容哈希、建议来源与文本哈希）。
    pub evidence_snapshot: Value,
    pub revision: i32,
    pub created_at: String,
    pub updated_at: String,
}

impl TailoredView {
    pub fn new(row: &TailoredRow, job: &JobRow) -> Self {
        Self {
            id: row.id,
            project_id: row.project_id,
            job_id: row.job_id,
            job: JobBrief::from(job),
            suggestion_id: row.suggestion_id,
            suggestion_revision: row.suggestion_revision,
            blocks: row.blocks.iter().map(BlockView::from).collect(),
            content_md: row.content_md.clone(),
            file_name: row.file_path.as_deref().map(base_name).unwrap_or_default(),
            file_path: row.file_path.clone(),
            evidence_snapshot: row.evidence_snapshot.clone(),
            revision: row.revision,
            created_at: row.created_at.clone(),
            updated_at: row.updated_at.clone(),
        }
    }
}

/// 列表项（`GET /api/tailored`、MCP `list_tailored_resumes`、岗位关联）：不含内容块。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TailoredSummary {
    pub id: i64,
    pub project_id: i64,
    pub job_id: i64,
    pub job: JobBrief,
    pub suggestion_id: i64,
    pub revision: i32,
    pub block_count: usize,
    pub file_name: String,
    pub updated_at: String,
}

impl TailoredSummary {
    pub fn new(row: &TailoredRow, job: &JobRow) -> Self {
        Self {
            id: row.id,
            project_id: row.project_id,
            job_id: row.job_id,
            job: JobBrief::from(job),
            suggestion_id: row.suggestion_id,
            revision: row.revision,
            block_count: row.blocks.len(),
            file_name: row.file_path.as_deref().map(base_name).unwrap_or_default(),
            updated_at: row.updated_at.clone(),
        }
    }
}

/// `save_tailored_resume` 的参数（预览与重放共用）。
#[derive(Debug, Clone, PartialEq)]
pub struct SaveInput {
    pub job_id: i64,
    pub suggestion_id: i64,
    /// 所依据的建议版本：必须等于建议当前 `revision`。
    pub suggestion_revision: i32,
    pub blocks: Vec<ContentBlock>,
    /// 该岗位已有定制简历时必填（等于其当前 `revision`）。
    pub expected_revision: Option<i32>,
}

fn param_error(field: &str, message: impl Into<String>) -> AppError {
    AppError::validation(message).with_details(json!({ "field": field, "reason": "invalid" }))
}

/// 取整数参数：数字或数字字符串；缺省 / `null` → `None`。
fn int_param(obj: &serde_json::Map<String, Value>, key: &str) -> Result<Option<i64>, AppError> {
    let invalid = || param_error(key, format!("{key} 必须是正整数"));
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => Ok(Some(n.as_i64().ok_or_else(invalid)?)),
        Some(Value::String(s)) => Ok(Some(s.trim().parse().map_err(|_| invalid())?)),
        Some(_) => Err(invalid()),
    }
}

/// 取正整数参数（`job_id` / `suggestion_id` / `suggestion_revision`）。
fn positive_param(obj: &serde_json::Map<String, Value>, key: &str) -> Result<i64, AppError> {
    int_param(obj, key)?.filter(|n| *n > 0).ok_or_else(|| param_error(key, format!("{key} 必须是正整数")))
}

/// 取可选的正整数参数（`expected_revision`），非正整数一律报错。
fn optional_positive_param(obj: &serde_json::Map<String, Value>, key: &str) -> Result<Option<i32>, AppError> {
    Ok(match int_param(obj, key)? {
        None => None,
        Some(n) => Some(i32::try_from(n).ok().filter(|n| *n > 0).ok_or_else(|| param_error(key, format!("{key} 必须是正整数")))?),
    })
}

/// 从工具参数对象解析 [`SaveInput`]；取值是否合法由 [`check_save`] 把关。
pub fn parse_save_input(params: &Value) -> Result<SaveInput, AppError> {
    let obj = params.as_object().ok_or_else(|| AppError::validation("参数必须是对象"))?;
    let job_id = positive_param(obj, "job_id")?;
    let suggestion_id = positive_param(obj, "suggestion_id")?;
    let suggestion_revision = i32::try_from(positive_param(obj, "suggestion_revision")?)
        .map_err(|_| param_error("suggestion_revision", "suggestion_revision 必须是正整数"))?;
    let expected_revision = optional_positive_param(obj, "expected_revision")?;
    let blocks = parse_content_blocks(obj.get("content_blocks"))?;
    Ok(SaveInput { job_id, suggestion_id, suggestion_revision, blocks, expected_revision })
}

/// 解析 `content_blocks` 参数（MCP 保存与 REST `PUT /tailored/:id` 共用）；格式问题在此报错，证据是否充分由保存时把关。
pub fn parse_content_blocks(v: Option<&Value>) -> Result<Vec<ContentBlock>, AppError> {
    let blocks = v
        .filter(|v| !v.is_null())
        .and_then(Value::as_array)
        .ok_or_else(|| AppError::validation("content_blocks 必须是数组").with_details(json!({ "field": "content_blocks", "reason": "invalid" })))?;
    blocks.iter().map(ContentBlock::from_json).collect()
}

/// 保存预览：全部校验通过后的样子（不写库、不写文件）。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SavePreview {
    pub job_id: i64,
    pub job: JobBrief,
    pub suggestion_id: i64,
    pub suggestion_revision: i32,
    /// 该岗位已有简历（本次为覆盖）时的摘要。
    pub existing: Option<ExistingResume>,
    /// 保存后的版本号。
    pub revision: i32,
    pub blocks: Vec<BlockView>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ExistingResume {
    pub id: i64,
    pub revision: i32,
    pub file_name: String,
}

/// 只校验不写库：非法输入在预览阶段就报错，不出确认票据。
pub async fn preview_save(state: &AppState, project_id: i64, input: &SaveInput) -> Result<SavePreview, AppError> {
    let input = input.clone();
    state.db.with_conn(move |c| Ok(preview_in_conn(c, project_id, &input))).await?
}

fn preview_in_conn(c: &Connection, project_id: i64, input: &SaveInput) -> Result<SavePreview, AppError> {
    let (job, suggestion, existing) = check_save(c, project_id, input)?;
    Ok(SavePreview {
        job_id: job.id,
        job: JobBrief::from(&job),
        suggestion_id: suggestion.id,
        suggestion_revision: suggestion.revision,
        existing: existing
            .as_ref()
            .map(|row| ExistingResume { id: row.id, revision: row.revision, file_name: row.file_path.as_deref().map(base_name).unwrap_or_default() }),
        revision: existing.as_ref().map(|row| row.revision + 1).unwrap_or(1),
        blocks: input.blocks.iter().map(BlockView::from).collect(),
    })
}

/// Agent 生成 / 覆盖保存：校验 → 渲染 → 写库 → 写文件；首次保存文件写失败则删除刚插入的记录。
pub async fn save(state: &AppState, project_id: i64, input: &SaveInput) -> Result<TailoredView, AppError> {
    let _guard = state.tailored_save_lock.lock().await;
    let ts = now_iso();
    let input = input.clone();
    let (row, job, project, created) = state.db.with_conn(move |c| Ok(save_in_conn(c, project_id, &input, &ts))).await??;
    let view = persist_file(state, &row, &job, &project, created).await?;
    state
        .audit
        .record(
            "tailored.save",
            Some(&row.id.to_string()),
            Some(project_id),
            None,
            "ok",
            json!({
                "job_id": row.job_id,
                "suggestion_id": row.suggestion_id,
                "suggestion_revision": row.suggestion_revision,
                "revision": row.revision,
                "created": created,
                "blocks": row.blocks.len(),
                "source_blocks": row.blocks.iter().filter(|b| b.suggestion_item_id.is_some()).count(),
                "file_name": view.file_name,
            }),
        )
        .await?;
    Ok(view)
}

fn save_in_conn(c: &Connection, project_id: i64, input: &SaveInput, ts: &str) -> Result<(TailoredRow, JobRow, Project, bool), AppError> {
    let (job, suggestion, existing) = check_save(c, project_id, input)?;
    let ctx = suggestion_context(&suggestion);
    let lookup = DbLookup { conn: c, project_id };
    let snapshot = json_text(&evidence::build_evidence_snapshot(&input.blocks, &lookup, &ctx, None, ts)?)?;
    let (md, blocks) = (render_markdown(&input.blocks), json_text(&input.blocks)?);
    let project = project_in_conn(c, project_id)?;
    let id = match &existing {
        Some(row) => {
            let changed = TailoredRepo::update(c, project_id, row.id, row.revision, suggestion.id, suggestion.revision, &blocks, &md, &snapshot, ts)?;
            if changed != 1 {
                return Err(stale_conflict());
            }
            row.id
        }
        None => TailoredRepo::insert(c, project_id, job.id, suggestion.id, suggestion.revision, &blocks, &md, &snapshot, ts)?,
    };
    let row = TailoredRepo::get(c, project_id, id)?.ok_or_else(|| AppError::internal("定制简历保存后读取失败"))?;
    Ok((row, job, project, existing.is_none()))
}

/// 保存前的全部校验（预览与写入共用）：岗位属于方向 → 建议属于方向 / 同岗位 / 版本一致 / 已审阅 →
/// `expected_revision` 规则 → 内容块严格校验。返回 (岗位, 建议当前行, 该岗位已有简历)。
fn check_save(c: &Connection, project_id: i64, input: &SaveInput) -> Result<(JobRow, SuggestionRow, Option<TailoredRow>), AppError> {
    let job = JobRepo::get(c, input.job_id)?.filter(|j| j.project_id == project_id).ok_or_else(|| AppError::not_found("岗位不存在"))?;
    let suggestion = row_for_evidence_in_conn(c, project_id, input.suggestion_id)?;
    let ctx = suggestion_context(&suggestion);
    evidence::check_suggestion_target(
        &ctx,
        &TailoredTarget { project_id, job_id: job.id, suggestion_id: suggestion.id, suggestion_revision: input.suggestion_revision },
    )?;
    if !evidence::is_reviewed(ctx.decisions) {
        return Err(AppError::new(
            ErrorCode::EvidenceNotConfirmed,
            "建议尚未审阅：请先在「建议审阅」里接受或拒绝各条建议，再生成定制简历",
        )
        .with_details(json!({ "suggestion_id": suggestion.id, "reason": "not_reviewed" })));
    }
    let existing = TailoredRepo::by_job(c, project_id, job.id)?;
    match (&existing, input.expected_revision) {
        (None, Some(_)) => {
            return Err(AppError::validation("该岗位还没有定制简历，请去掉 expected_revision 后重试")
                .with_details(json!({ "field": "expected_revision", "reason": "not_found" })));
        }
        (Some(row), None) => {
            return Err(AppError::validation("该岗位已有定制简历，请带上它的当前版本号 expected_revision")
                .with_details(json!({ "field": "expected_revision", "reason": "required", "current_revision": row.revision })));
        }
        (Some(row), Some(expected)) if expected != row.revision => return Err(revision_conflict(expected, row.revision)),
        _ => {}
    }
    evidence::validate_content_blocks(&input.blocks, &DbLookup { conn: c, project_id }, &ctx, None)?;
    Ok((job, suggestion, existing))
}

/// 界面编辑保存：`expected_revision` 须等于当前版本；与上一版完全相同的块跳过证据校验，其余块严格校验；
/// 快照里未变动的块沿用上一版条目。写文件失败不回滚（记录已是新版本，下次保存会重写文件）。
pub async fn update(
    state: &AppState,
    project_id: i64,
    id: i64,
    expected_revision: i32,
    blocks: Vec<ContentBlock>,
) -> Result<TailoredView, AppError> {
    let _guard = state.tailored_save_lock.lock().await;
    let ts = now_iso();
    let (row, job, project) =
        state.db.with_conn(move |c| Ok(update_in_conn(c, project_id, id, expected_revision, &blocks, &ts))).await??;
    let view = persist_file(state, &row, &job, &project, false).await?;
    state
        .audit
        .record(
            "tailored.update",
            Some(&row.id.to_string()),
            Some(project_id),
            None,
            "ok",
            json!({ "job_id": row.job_id, "revision": row.revision, "blocks": row.blocks.len(), "file_name": view.file_name }),
        )
        .await?;
    Ok(view)
}

fn update_in_conn(
    c: &Connection,
    project_id: i64,
    id: i64,
    expected_revision: i32,
    blocks: &[ContentBlock],
    ts: &str,
) -> Result<(TailoredRow, JobRow, Project), AppError> {
    let row = TailoredRepo::get(c, project_id, id)?.ok_or_else(|| AppError::not_found("定制简历不存在"))?;
    if row.revision != expected_revision {
        return Err(revision_conflict(expected_revision, row.revision));
    }
    let job = JobRepo::get(c, row.job_id)?.filter(|j| j.project_id == project_id).ok_or_else(|| AppError::internal("定制简历关联的岗位不存在"))?;
    let suggestion =
        SuggestionRepo::get(c, project_id, row.suggestion_id)?.ok_or_else(|| AppError::internal("定制简历关联的建议不存在"))?;
    let ctx = suggestion_context(&suggestion);
    let lookup = DbLookup { conn: c, project_id };
    evidence::validate_content_blocks(blocks, &lookup, &ctx, Some(&row.blocks))?;
    let snapshot = json_text(&evidence::build_evidence_snapshot(blocks, &lookup, &ctx, Some((&row.blocks, &row.evidence_snapshot)), ts)?)?;
    let (md, encoded) = (render_markdown(blocks), json_text(blocks)?);
    let changed = TailoredRepo::update(c, project_id, id, expected_revision, row.suggestion_id, row.suggestion_revision, &encoded, &md, &snapshot, ts)?;
    if changed != 1 {
        return Err(stale_conflict());
    }
    let updated = TailoredRepo::get(c, project_id, id)?.ok_or_else(|| AppError::internal("定制简历保存后读取失败"))?;
    let project = project_in_conn(c, project_id)?;
    Ok((updated, job, project))
}

/// 定制简历详情；他方向 / 不存在 → 404。
pub async fn get(state: &AppState, project_id: i64, id: i64) -> Result<TailoredView, AppError> {
    let (row, job) = state.db.with_conn(move |c| Ok(get_in_conn(c, project_id, id))).await??;
    Ok(TailoredView::new(&row, &job))
}

fn get_in_conn(c: &Connection, project_id: i64, id: i64) -> Result<(TailoredRow, JobRow), AppError> {
    let row = TailoredRepo::get(c, project_id, id)?.ok_or_else(|| AppError::not_found("定制简历不存在"))?;
    let job = JobRepo::get(c, row.job_id)?.ok_or_else(|| AppError::internal("定制简历关联的岗位不存在"))?;
    Ok((row, job))
}

/// 该方向全部定制简历（`job_id` 为 `Some` 时只取该岗位的），最近更新在前。
pub async fn list(state: &AppState, project_id: i64, job_id: Option<i64>) -> Result<Vec<TailoredSummary>, AppError> {
    let pairs = state.db.with_conn(move |c| Ok(list_in_conn(c, project_id, job_id))).await??;
    Ok(pairs.into_iter().map(|(row, job)| TailoredSummary::new(&row, &job)).collect())
}

fn list_in_conn(c: &Connection, project_id: i64, job_id: Option<i64>) -> Result<Vec<(TailoredRow, JobRow)>, AppError> {
    let mut out = Vec::new();
    for row in TailoredRepo::list(c, project_id, job_id)? {
        let job = JobRepo::get(c, row.job_id)?.ok_or_else(|| AppError::internal("定制简历关联的岗位不存在"))?;
        out.push((row, job));
    }
    Ok(out)
}

/// 某岗位的定制简历摘要（岗位详情 `related.resumes`）；在调用方的连接临界区内读取。
pub fn job_summaries(c: &Connection, project_id: i64, job: &JobRow) -> rusqlite::Result<Vec<TailoredSummary>> {
    Ok(TailoredRepo::list(c, project_id, Some(job.id))?.iter().map(|row| TailoredSummary::new(row, job)).collect())
}

fn project_in_conn(c: &Connection, project_id: i64) -> Result<Project, AppError> {
    ProjectRepo::get(c, project_id)?.ok_or_else(|| AppError::not_found("方向不存在"))
}

fn suggestion_context(suggestion: &SuggestionRow) -> SuggestionContext<'_> {
    SuggestionContext {
        suggestion_id: suggestion.id,
        project_id: suggestion.project_id,
        job_id: suggestion.job_id,
        revision: suggestion.revision,
        items: &suggestion.items,
        decisions: suggestion.decisions.as_deref().unwrap_or(&[]),
    }
}

fn revision_conflict(expected: i32, current: i32) -> AppError {
    AppError::conflict(format!("定制简历已是第 {current} 版，请重新载入后再保存"))
        .with_details(json!({ "expected_revision": expected, "current_revision": current }))
}

/// 同一临界区内校验通过却仍写不进（并发写入口径不一致）时的兜底。
fn stale_conflict() -> AppError {
    AppError::conflict("定制简历刚被修改，请重新载入后再保存")
}

// ---------- 文件 ----------

/// 该方向定制简历目录（绝对路径）；由 [`crate::workspace::create_project_dirs`] 创建，这里兜底再建一次。
fn tailored_dir(state: &AppState, project: &Project) -> PathBuf {
    state.workspace_for(project).join("tailored")
}

/// 落盘文件名 `<id>-<safe公司>-<safe职位>-resume.md`（§10.5：净化后的名称各不超过 60 字）。
pub fn file_name(id: i64, company: &str, title: &str) -> String {
    format!("{id}-{}-{}-resume.md", safe_name(company, "company"), safe_name(title, "job"))
}

/// 写文件并回填路径：已有文件沿用原文件名（岗位改名不影响已生成的简历）；新记录写失败则删行回滚。
async fn persist_file(state: &AppState, row: &TailoredRow, job: &JobRow, project: &Project, created: bool) -> Result<TailoredView, AppError> {
    let name = match row.file_path.as_deref().map(base_name) {
        Some(name) if is_plain_name(&name) => name,
        // 库里没有可用文件名（首次保存或旧数据）→ 按当前岗位重新生成
        _ => file_name(row.id, &job.company, &job.title),
    };
    let rel = format!("{}/tailored/{name}", project.workspace_dir);
    let (dir, content) = (tailored_dir(state, project), row.content_md.clone());
    let written = tokio::task::spawn_blocking(move || write_file(&dir, &name, &content)).await;
    let failed = match written {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e),
        Err(e) => Some(AppError::internal(format!("写文件任务异常终止：{e}"))),
    };
    if let Some(e) = failed {
        if created {
            let (project_id, id) = (row.project_id, row.id);
            let _ = state.db.with_conn(move |c| TailoredRepo::delete(c, project_id, id)).await;
        }
        return Err(e);
    }
    let mut row = row.clone();
    if row.file_path.as_deref() != Some(rel.as_str()) {
        let (project_id, id, stored) = (row.project_id, row.id, rel.clone());
        state.db.with_conn(move |c| TailoredRepo::set_file_path(c, project_id, id, &stored)).await?;
        row.file_path = Some(rel);
    }
    Ok(TailoredView::new(&row, job))
}

fn base_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_owned()
}

/// 库里的文件名必须是 `tailored/` 目录下的单个文件名（不含路径分隔符与 `..`），否则不按它写文件。
fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\']) && name != ".." && !name.ends_with(".tmp")
}

/// 先写 `<name>.tmp` 再改名：改名失败时旧文件不受影响，并清掉临时文件（面试报告的 Markdown 也走这里）。
pub(crate) fn write_file(dir: &Path, name: &str, content: &str) -> Result<(), AppError> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{name}.tmp"));
    std::fs::write(&tmp, content)?;
    if let Err(e) = std::fs::rename(&tmp, dir.join(name)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

/// 确定性渲染：`heading` → `## 文本`；`layout` → 原样；`text` / `basic_info` → 段落；其余事实型 → 每个非空行 `- 文本`；
/// 块之间空一行，文件以换行结束。
pub fn render_markdown(blocks: &[ContentBlock]) -> String {
    let parts: Vec<String> = blocks
        .iter()
        .map(|block| match block.kind.as_str() {
            "heading" => format!("## {}", block.text),
            "layout" | "text" | "basic_info" => block.text.clone(),
            _ => block.text.lines().filter(|line| !line.trim().is_empty()).map(|line| format!("- {}", line.trim())).collect::<Vec<_>>().join("\n"),
        })
        .collect();
    let mut out = parts.join("\n\n");
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence::{DecisionInput, SuggestionItemInput};
    use crate::resumes::suggestions::{self, SaveInput as DraftInput};
    use crate::storage::repos::profile::{NewProfileItem, ProfileItemRepo};
    use crate::storage::repos::projects::ProjectRepo;
    use crate::tasks::sidecar::{Brand, Hr, JobItem, LiveStatus};
    use crate::util::normalize_path;

    const T1: &str = "2026-01-01T00:00:00Z";
    const DESC: &str = "岗位描述：\n1. 熟悉 Rust 与 Axum，有分布式系统经验；\n2. 五年后端开发经验。\n3. 参与过百万级日活系统的设计与迭代，能独立负责核心模块的方案设计与落地。\n4. 熟悉常见中间件原理，有性能调优经验，代码风格严谨，善于沟通协作。";
    const S1_TEXT: &str = "五年 Rust 后端经验，主导电商系统重构";

    fn block(block_id: &str, kind: &str, text: &str, ids: &[i64], source: Option<i32>) -> ContentBlock {
        let text = evidence::normalize_text(text);
        ContentBlock { block_id: block_id.into(), kind: kind.into(), content_hash: evidence::text_hash(&text), text, profile_item_ids: ids.to_vec(), suggestion_item_id: source }
    }

    fn blocks(ids: &[i64]) -> Vec<ContentBlock> {
        vec![
            block("name", "heading", "张三", &[], None),
            block("intent", "text", "求职意向：Rust 后端开发", &[], None),
            block("exp", "experience", S1_TEXT, &[], Some(1)),
            block("skill", "skill", "熟悉分布式系统\n有性能调优经验", &[ids[1]], None),
        ]
    }

    /// 界面把读到的视图原样提交回去。
    fn from_views(views: &[BlockView]) -> Vec<ContentBlock> {
        views.iter()
            .map(|b| ContentBlock {
                block_id: b.block_id.clone(),
                kind: b.kind.clone(),
                text: b.text.clone(),
                profile_item_ids: b.profile_item_ids.clone(),
                suggestion_item_id: b.suggestion_item_id,
                content_hash: b.content_hash.clone(),
            })
            .collect()
    }

    fn job_item(boss_job_id: &str, title: &str, company: &str, desc: &str) -> JobItem {
        JobItem {
            boss_job_id: boss_job_id.into(),
            encrypt_job_id: format!("e-{boss_job_id}"),
            title: title.into(),
            company: company.into(),
            city: "上海".into(),
            district: "浦东新区".into(),
            salary: "15-25K".into(),
            exp: "3-5年".into(),
            edu: "本科".into(),
            desc: desc.into(),
            url: format!("https://www.zhipin.com/job_detail/{boss_job_id}.html"),
            security_id: "s".into(),
            skills: vec!["Rust".into()],
            welfare: vec![],
            brand: Brand { industry: "互联网".into(), scale: "100-499人".into(), stage: "不需要融资".into() },
            hr: Hr { name: "王女士".into(), title: "HR".into() },
            live_status: LiveStatus::Open,
            raw: json!({}),
        }
    }

    /// 建议已审阅（S1 接受、S3 拒绝）的夹具：返回 (project, job, 档案项 ids, 建议 view)。
    struct Seeded {
        project: Project,
        job_id: i64,
        ids: Vec<i64>,
        suggestion: suggestions::SuggestionView,
    }

    async fn seeded(state: &AppState) -> Seeded {
        let job = crate::jobs::normalize::normalize(&job_item("j-1", "Rust 开发", "某公司", DESC), &Default::default(), None).unwrap();
        let (project_id, job_id, ids) = state
            .db
            .with_conn(move |c| {
                let project_id = ProjectRepo::create(c, "后端", "{}", T1)?;
                ProjectRepo::create(c, "前端", "{}", T1)?;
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
            .await
            .unwrap();
        let project = state.db.with_conn(move |c| ProjectRepo::get(c, project_id)).await.unwrap().unwrap();
        crate::workspace::create_project_dirs(&state.workspace_for(&project)).unwrap();
        let item = |action: &str, text: &str, risk: &str, ids: &[i64]| SuggestionItemInput {
            action: action.into(),
            original: "熟悉后端开发".into(),
            suggestion: text.into(),
            jd_quote: "五年后端开发经验".into(),
            profile_item_ids: ids.to_vec(),
            risk: risk.into(),
        };
        let draft = DraftInput {
            job_id,
            jd_requirements: Default::default(),
            items: vec![item("rewrite", S1_TEXT, "safe", &[ids[0]]), item("needs_confirmation", "有 Kafka 经验", "needs_confirmation", &[]), item("add", "英语流利", "avoid", &[])],
        };
        let draft = suggestions::save(state, project_id, &draft).await.unwrap();
        let suggestion = suggestions::put_decisions(
            state,
            project_id,
            draft.id,
            1,
            vec![
                DecisionInput { item_id: 1, decision: "approved".into(), edited_text: None },
                DecisionInput { item_id: 3, decision: "rejected".into(), edited_text: None },
            ],
        )
        .await
        .unwrap();
        Seeded { project, job_id, ids, suggestion }
    }

    fn input(job_id: i64, suggestion: &suggestions::SuggestionView, ids: &[i64]) -> SaveInput {
        SaveInput { job_id, suggestion_id: suggestion.id, suggestion_revision: suggestion.revision, blocks: blocks(ids), expected_revision: None }
    }

    fn err_of<T: std::fmt::Debug>(r: Result<T, AppError>) -> AppError {
        r.unwrap_err()
    }

    async fn audit_actions(state: &AppState, project_id: i64) -> Vec<String> {
        state
            .db
            .with_conn_blocking(move |c| {
                let mut stmt = c.prepare("SELECT action FROM audit_log WHERE project_id = ?1 ORDER BY id")?;
                let rows = stmt.query_map([project_id], |r| r.get::<_, String>(0))?;
                rows.collect()
            })
            .unwrap()
    }

    async fn set_status(state: &AppState, project_id: i64, ids: &[i64], to: &str) {
        state.db.with_conn_blocking(move |c| ProfileItemRepo::set_status(c, project_id, ids, &["confirmed"], to, T1)).unwrap();
    }

    async fn other_job(state: &AppState, project_id: i64) -> i64 {
        let job = crate::jobs::normalize::normalize(&job_item("j-2", "后端架构师", "另一家公司", &format!("{DESC}\n5. 有团队管理经验。")), &Default::default(), None).unwrap();
        state
            .db
            .with_conn(move |c| {
                JobRepo::upsert_batch(c, project_id, &[job], T1)?;
                Ok(JobRepo::get_by_boss_id(c, project_id, "j-2")?.unwrap().id)
            })
            .await
            .unwrap()
    }

    #[test]
    fn markdown_rendering_is_deterministic_per_kind() {
        let blocks = blocks(&[7, 8]);
        assert_eq!(
            render_markdown(&blocks),
            "## 张三\n\n求职意向：Rust 后端开发\n\n- 五年 Rust 后端经验，主导电商系统重构\n\n- 熟悉分布式系统\n- 有性能调优经验\n"
        );
        // layout 原样（不做 Markdown 转换，块文本已由解析归一化）；basic_info 为段落；空行不生成列表项；多块之间空一行
        let layout = block("l", "layout", "  |\n  |---|", &[], None);
        assert_eq!(layout.text, "|\n  |---|");
        assert_eq!(render_markdown(std::slice::from_ref(&layout)), "|\n  |---|\n");
        let info = block("i", "basic_info", "张三 · 上海 · 5 年", &[], None);
        assert_eq!(render_markdown(&[info]), "张三 · 上海 · 5 年\n");
        let multi = block("m", "project", "\n第一行\n\n  第二行  \n", &[], None);
        assert_eq!(render_markdown(&[multi]), "- 第一行\n- 第二行\n");
        assert_eq!(render_markdown(&[blocks[0].clone(), blocks[3].clone()]), "## 张三\n\n- 熟悉分布式系统\n- 有性能调优经验\n");
    }

    #[test]
    fn file_names_are_sanitised_and_stable() {
        assert_eq!(file_name(3, "某公司", "Rust 开发"), "3-某公司-Rust 开发-resume.md");
        // Windows 禁止字符与路径分隔符去掉；空值回退；主干各不超过 60 字
        assert_eq!(file_name(12, "字节/跳动:北京", "高级*工程师?"), "12-字节跳动北京-高级工程师-resume.md");
        assert_eq!(file_name(1, "???", "..."), "1-company-job-resume.md");
        assert_eq!(file_name(2, &"司".repeat(80), &"职".repeat(80)), format!("2-{}-{}-resume.md", "司".repeat(60), "职".repeat(60)));
        assert!(is_plain_name("3-x-resume.md"));
        for bad in ["", "../x.md", "a/b.md", "a\\b.md", "..", "x.md.tmp"] {
            assert!(!is_plain_name(bad), "{bad}");
        }
        assert_eq!(base_name("projects/p_1/tailored/3-x-resume.md"), "3-x-resume.md");
    }

    #[tokio::test]
    async fn save_validates_evidence_writes_the_file_and_enforces_expected_revision() {
        let home = tempfile::tempdir().unwrap();
        let state = crate::test_support::make_state(home.path(), None, None, 0);
        let s = seeded(&state).await;
        let (project_id, ids) = (s.project.id, s.ids.as_slice());
        let dir = state.workspace_for(&s.project).join("tailored");
        let valid = input(s.job_id, &s.suggestion, ids);
        let with_blocks = |blocks: Vec<ContentBlock>| SaveInput { blocks, ..valid.clone() };

        // 预览：校验通过、尚未落库落盘
        let preview = preview_save(&state, project_id, &valid).await.unwrap();
        assert_eq!((preview.job_id, preview.suggestion_id, preview.suggestion_revision, preview.revision, preview.existing), (s.job_id, s.suggestion.id, 1, 1, None));
        assert_eq!(preview.blocks.iter().map(|b| b.source_ref.as_deref()).collect::<Vec<_>>(), [None, None, Some("S1"), None]);
        assert_eq!(preview.blocks[3].profile_refs, [format!("[P-{}]", ids[1])]);
        assert!(list(&state, project_id, None).await.unwrap().is_empty());

        // 岗位 / 建议不属于本方向或不存在
        let err = err_of(save(&state, project_id + 1, &valid).await);
        assert_eq!((err.code, err.message.as_str()), (ErrorCode::NotFound, "岗位不存在"));
        assert_eq!(err_of(save(&state, project_id, &SaveInput { suggestion_id: 99, ..valid.clone() }).await).code, ErrorCode::NotFound);
        assert_eq!(err_of(save(&state, project_id + 1, &SaveInput { job_id: s.job_id, ..valid.clone() }).await).code, ErrorCode::NotFound);
        // 建议版本不符 / 跨岗位
        let err = err_of(save(&state, project_id, &SaveInput { suggestion_revision: 2, ..valid.clone() }).await);
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::EvidenceStale, Some("revision")));
        let err = err_of(save(&state, project_id, &SaveInput { job_id: other_job(&state, project_id).await, ..valid.clone() }).await);
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::Validation, Some("job_mismatch")));
        // 内容块：事实型无绑定 / 来源未知 / 来源未批准 / 来源已拒绝 / 来源文本被改 / 坏 block_id / 空块
        let err = err_of(save(&state, project_id, &with_blocks(vec![block("x", "experience", "编的", &[], None)])).await);
        assert_eq!((err.code, err.details["block_id"].as_str(), err.details["reason"].as_str()), (ErrorCode::EvidenceMissing, Some("x"), Some("no_binding")));
        let err = err_of(save(&state, project_id, &with_blocks(vec![block("x", "experience", "未知来源", &[], Some(9))])).await);
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::EvidenceMissing, Some("unknown_item")));
        let err = err_of(save(&state, project_id, &with_blocks(vec![block("x", "experience", "有 Kafka 经验", &[], Some(2))])).await);
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::EvidenceNotConfirmed, Some("not_approved")));
        let err = err_of(save(&state, project_id, &with_blocks(vec![block("x", "experience", "英语流利", &[], Some(3))])).await);
        assert_eq!(err.details["decision"], "rejected");
        let err = err_of(save(&state, project_id, &with_blocks(vec![block("x", "experience", "改过的文本", &[], Some(1))])).await);
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::EvidenceStale, Some("text_hash")));
        let err = err_of(save(&state, project_id, &with_blocks(vec![block("坏 id", "heading", "x", &[], None)])).await);
        assert_eq!((err.code, err.details["field"].as_str()), (ErrorCode::Validation, Some("content_blocks[0].block_id")));
        assert_eq!(err_of(save(&state, project_id, &with_blocks(vec![])).await).code, ErrorCode::Validation);
        // 还没有简历却带 expected_revision → 400
        let err = err_of(save(&state, project_id, &SaveInput { expected_revision: Some(1), ..valid.clone() }).await);
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::Validation, Some("not_found")));
        assert!(list(&state, project_id, None).await.unwrap().is_empty());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "失败路径不落盘");

        // 成功：文件落在 tailored/，库里路径相对 HOME；内容 = 渲染结果
        let view = save(&state, project_id, &valid).await.unwrap();
        assert_eq!((view.id, view.project_id, view.job_id, view.suggestion_id, view.revision), (1, project_id, s.job_id, s.suggestion.id, 1));
        assert_eq!(view.file_name, "1-某公司-Rust 开发-resume.md");
        assert_eq!(view.file_path.as_deref(), Some(format!("{}/tailored/1-某公司-Rust 开发-resume.md", s.project.workspace_dir).as_str()));
        assert_eq!(view.content_md, render_markdown(&valid.blocks));
        let path = home.path().join(view.file_path.as_deref().unwrap());
        assert!(normalize_path(&path).starts_with(normalize_path(&dir)), "{}", path.display());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), view.content_md);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "临时文件不残留");
        assert_eq!(view.blocks[2].source_ref.as_deref(), Some("S1"));
        assert_eq!(view.evidence_snapshot["version"], 1);
        assert_eq!(view.evidence_snapshot["suggestions"][0], json!({
            "suggestion_id": s.suggestion.id, "revision": 1, "suggestion_item_id": 1, "decision": "approved", "risk": "safe",
            "text_sha256": evidence::text_hash(S1_TEXT), "profile_item_ids": [ids[0]],
        }));
        // 档案项只收块自带的绑定；建议来源的绑定记录在建议条目里
        assert_eq!(view.evidence_snapshot["profile"].as_array().unwrap().len(), 1);
        assert_eq!(view.evidence_snapshot["blocks"][2], json!({ "block_id": "exp", "profile_ids": [], "suggestion_item_id": 1 }));
        assert_eq!(get(&state, project_id, view.id).await.unwrap(), view);
        let summaries = list(&state, project_id, None).await.unwrap();
        assert_eq!((summaries.len(), summaries[0].id, summaries[0].block_count, summaries[0].file_name.as_str()), (1, 1, 4, "1-某公司-Rust 开发-resume.md"));
        let related = state
            .db
            .with_conn_blocking(move |c| {
                let job = JobRepo::get(c, s.job_id)?.unwrap();
                job_summaries(c, project_id, &job)
            })
            .unwrap();
        assert_eq!(related, summaries);
        // 他方向：读 404、列表为空
        assert_eq!(err_of(get(&state, project_id + 1, view.id).await).code, ErrorCode::NotFound);
        assert!(list(&state, project_id + 1, None).await.unwrap().is_empty());

        // 已有简历：缺 expected_revision → 400；不符 → 409；相符 → 同一文件被覆盖、版本 +1
        let err = err_of(save(&state, project_id, &valid).await);
        assert_eq!((err.code, err.details["reason"].as_str(), err.details["current_revision"].as_i64()), (ErrorCode::Validation, Some("required"), Some(1)));
        let err = err_of(save(&state, project_id, &SaveInput { expected_revision: Some(5), ..valid.clone() }).await);
        assert_eq!((err.code, err.details["expected_revision"].as_i64(), err.details["current_revision"].as_i64()), (ErrorCode::RevConflict, Some(5), Some(1)));
        let over = SaveInput { expected_revision: Some(1), blocks: vec![blocks(ids)[0].clone()], ..valid.clone() };
        assert_eq!(preview_save(&state, project_id, &over).await.unwrap().existing, Some(ExistingResume { id: 1, revision: 1, file_name: "1-某公司-Rust 开发-resume.md".to_owned() }));
        let again = save(&state, project_id, &over).await.unwrap();
        assert_eq!((again.id, again.revision, again.blocks.len(), again.file_name.as_str()), (1, 2, 1, "1-某公司-Rust 开发-resume.md"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "## 张三\n");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

        let actions = audit_actions(&state, project_id).await;
        let tail: Vec<&str> = actions[actions.len() - 3..].iter().map(String::as_str).collect();
        assert_eq!(tail, ["suggestion.decide", "tailored.save", "tailored.save"]);
    }

    #[tokio::test]
    async fn update_exempts_unchanged_blocks_and_rejects_changed_ones() {
        let home = tempfile::tempdir().unwrap();
        let state = crate::test_support::make_state(home.path(), None, None, 0);
        let s = seeded(&state).await;
        let (project_id, ids) = (s.project.id, s.ids.as_slice());
        let view = save(&state, project_id, &input(s.job_id, &s.suggestion, ids)).await.unwrap();
        let path = home.path().join(view.file_path.as_deref().unwrap());
        let frozen = view.evidence_snapshot["profile"][0].clone();
        let frozen_s1 = view.evidence_snapshot["suggestions"][0].clone();

        // 版本不符 / 他方向 / 不存在
        assert_eq!(err_of(update(&state, project_id, view.id, 2, blocks(ids)).await).code, ErrorCode::RevConflict);
        assert_eq!(err_of(update(&state, project_id + 1, view.id, 1, blocks(ids)).await).code, ErrorCode::NotFound);
        assert_eq!(err_of(update(&state, project_id, 99, 1, blocks(ids)).await).code, ErrorCode::NotFound);

        // S1 绑定的档案项不再确认：未改动的来源块仍可保存（证据已冻结）；只改标题 → 版本 2、文件重写、快照条目沿用
        set_status(&state, project_id, &ids[..1], "pending").await;
        let mut edited = blocks(ids);
        edited[0] = block("name", "heading", "张三（后端）", &[], None);
        let updated = update(&state, project_id, view.id, 1, edited.clone()).await.unwrap();
        assert_eq!((updated.revision, updated.blocks[0].text.as_str(), updated.file_path.as_deref()), (2, "张三（后端）", view.file_path.as_deref()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), render_markdown(&edited));
        assert_eq!(updated.evidence_snapshot["profile"].as_array().unwrap(), std::slice::from_ref(&frozen));
        assert_eq!(updated.evidence_snapshot["suggestions"].as_array().unwrap(), std::slice::from_ref(&frozen_s1));
        assert_eq!(updated.evidence_snapshot["built_at"], updated.updated_at);

        // 改动来源块的文本 → 过期；去掉来源但绑定未确认的档案项 → 拒绝；绑定已确认的档案项 → 通过（来源不再出现在快照里）
        let mut bad = blocks(ids);
        bad[2] = block("exp", "experience", "六年 Rust 后端经验", &[], Some(1));
        let err = err_of(update(&state, project_id, view.id, 2, bad).await);
        assert_eq!((err.code, err.details["reason"].as_str(), err.details["block_id"].as_str()), (ErrorCode::EvidenceStale, Some("text_hash"), Some("exp")));
        let mut bad = blocks(ids);
        bad[2] = block("exp", "experience", S1_TEXT, &[ids[0]], None);
        let err = err_of(update(&state, project_id, view.id, 2, bad).await);
        assert_eq!((err.code, err.details["profile_item_ids"].clone()), (ErrorCode::EvidenceNotConfirmed, json!([ids[0]])));
        let mut converted = blocks(ids);
        converted[2] = block("exp", "experience", S1_TEXT, &[ids[1]], None);
        let converted = update(&state, project_id, view.id, 2, converted).await.unwrap();
        assert_eq!((converted.revision, converted.blocks[2].source_ref.as_deref(), converted.blocks[2].profile_refs.len()), (3, None, 1));
        assert!(converted.evidence_snapshot["suggestions"].as_array().unwrap().is_empty());
        assert_eq!(converted.evidence_snapshot["profile"].as_array().unwrap().len(), 1);

        // 另一个档案项也不再确认：改动绑定它的块 → 拒绝；清空绑定 → 拒绝；只改标题 → 仍可保存（其余块与上一版相同）
        set_status(&state, project_id, &ids[1..], "rejected").await;
        let edited = |heading: &str| -> Vec<ContentBlock> {
            let mut blocks = from_views(&converted.blocks);
            blocks[0] = block("name", "heading", heading, &[], None);
            blocks
        };
        let mut bad = edited("张三");
        bad[3] = block("skill", "skill", "熟悉分布式系统与 Kafka", &[ids[1]], None);
        let err = err_of(update(&state, project_id, view.id, 3, bad).await);
        assert_eq!((err.code, err.details["block_id"].as_str(), err.details["profile_item_ids"].clone()), (ErrorCode::EvidenceNotConfirmed, Some("skill"), json!([ids[1]])));
        let mut bad = edited("张三");
        bad[3] = block("skill", "skill", "熟悉分布式系统", &[], None);
        assert_eq!(err_of(update(&state, project_id, view.id, 3, bad).await).details["reason"], "no_binding");
        let edited = edited("张三");
        let kept = update(&state, project_id, view.id, 3, edited.clone()).await.unwrap();
        assert_eq!(kept.revision, 4);

        // 建议被重新生成（版本 2、审阅层清空）：未变动块不受影响，保存时绑定的建议版本不变
        let draft = DraftInput {
            job_id: s.job_id,
            jd_requirements: Default::default(),
            items: vec![SuggestionItemInput {
                action: "rewrite".into(),
                original: String::new(),
                suggestion: "新建议".into(),
                jd_quote: String::new(),
                profile_item_ids: vec![],
                risk: "needs_confirmation".into(),
            }],
        };
        let regenerated = suggestions::save(&state, project_id, &draft).await.unwrap();
        assert_eq!((regenerated.id, regenerated.revision), (s.suggestion.id, 2));
        assert_eq!(suggestions::preview_save(&state, project_id, &draft).await.unwrap().existing.unwrap().tailored_count, 1);
        let kept = update(&state, project_id, view.id, 4, edited).await.unwrap();
        assert_eq!((kept.revision, kept.suggestion_revision, kept.content_md.as_str()), (5, 1, converted.content_md.as_str()));

        let actions = audit_actions(&state, project_id).await;
        let tail: Vec<&str> = actions[actions.len() - 6..].iter().map(String::as_str).collect();
        assert_eq!(tail, ["tailored.save", "tailored.update", "tailored.update", "tailored.update", "suggestion.save", "tailored.update"]);
    }

    #[tokio::test]
    async fn update_waits_for_the_save_lock_before_committing_or_writing() {
        let home = tempfile::tempdir().unwrap();
        let state = crate::test_support::make_state(home.path(), None, None, 0);
        let s = seeded(&state).await;
        let (project_id, ids) = (s.project.id, s.ids.as_slice());
        let view = save(&state, project_id, &input(s.job_id, &s.suggestion, ids)).await.unwrap();
        let path = home.path().join(view.file_path.as_deref().unwrap());
        let mut edited = from_views(&view.blocks);
        edited[0] = block("name", "heading", "等待锁后写入", &[], None);

        let guard = state.tailored_save_lock.lock().await;
        let worker_state = state.clone();
        let mut worker = tokio::spawn(async move { update(&worker_state, project_id, view.id, 1, edited).await });
        assert!(tokio::time::timeout(std::time::Duration::from_millis(25), &mut worker).await.is_err(), "持锁期间保存必须等待");
        assert_eq!(get(&state, project_id, view.id).await.unwrap().revision, 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), view.content_md);

        drop(guard);
        let updated = worker.await.unwrap().unwrap();
        assert_eq!(updated.revision, 2);
        assert_eq!(std::fs::read_to_string(path).unwrap(), updated.content_md);
    }

    #[tokio::test]
    async fn file_write_failure_rolls_back_a_new_record_only() {
        let home = tempfile::tempdir().unwrap();
        let state = crate::test_support::make_state(home.path(), None, None, 0);
        let s = seeded(&state).await;
        let (project_id, ids) = (s.project.id, s.ids.as_slice());
        let valid = input(s.job_id, &s.suggestion, ids);
        // `tailored/` 被一个普通文件占住 → 目录建不出来 → 首版保存回滚记录
        let dir = state.workspace_for(&s.project).join("tailored");
        std::fs::remove_dir(&dir).unwrap();
        std::fs::write(&dir, "占位").unwrap();
        assert_eq!(err_of(save(&state, project_id, &valid).await).code, ErrorCode::Internal);
        assert!(list(&state, project_id, None).await.unwrap().is_empty(), "首版写文件失败须回滚记录");
        assert_eq!(audit_actions(&state, project_id).await.last().map(String::as_str), Some("suggestion.decide"));

        // 目录恢复 → 成功；覆盖保存时目录再次被占住 → 报错，但记录已是新版本、旧文件原样保留
        std::fs::remove_file(&dir).unwrap();
        let view = save(&state, project_id, &valid).await.unwrap();
        let moved = state.workspace_for(&s.project).join("tailored-moved");
        std::fs::rename(&dir, &moved).unwrap();
        std::fs::write(&dir, "占位").unwrap();
        let over = SaveInput { expected_revision: Some(1), blocks: vec![blocks(ids)[0].clone()], ..valid.clone() };
        assert_eq!(err_of(save(&state, project_id, &over).await).code, ErrorCode::Internal);
        assert_eq!(get(&state, project_id, view.id).await.unwrap().revision, 2);
        assert_eq!(std::fs::read_to_string(moved.join(&view.file_name)).unwrap(), view.content_md);
        assert_eq!(audit_actions(&state, project_id).await.last().map(String::as_str), Some("tailored.save"));
    }

    #[test]
    fn save_input_parsing_accepts_numbers_and_numeric_strings() {
        let parsed = parse_save_input(&json!({
            "job_id": "7", "suggestion_id": 3, "suggestion_revision": "2", "expected_revision": 1,
            "content_blocks": [{ "block_id": "a", "kind": "heading", "text": " 标题 " }],
        }))
        .unwrap();
        assert_eq!((parsed.job_id, parsed.suggestion_id, parsed.suggestion_revision, parsed.expected_revision, parsed.blocks.len()), (7, 3, 2, Some(1), 1));
        assert_eq!((parsed.blocks[0].text.as_str(), parsed.blocks[0].content_hash.as_str()), ("标题", evidence::text_hash("标题").as_str()));
        for (bad, message) in [
            (json!("x"), "参数必须是对象"),
            (json!({ "suggestion_id": 1, "suggestion_revision": 1, "content_blocks": [] }), "job_id 必须是正整数"),
            (json!({ "job_id": 1, "suggestion_id": "a", "suggestion_revision": 1, "content_blocks": [] }), "suggestion_id 必须是正整数"),
            (json!({ "job_id": 1, "suggestion_id": 1, "suggestion_revision": 0, "content_blocks": [] }), "suggestion_revision 必须是正整数"),
            (json!({ "job_id": 1, "suggestion_id": 1, "suggestion_revision": 1, "expected_revision": -1, "content_blocks": [] }), "expected_revision 必须是正整数"),
            (json!({ "job_id": 1, "suggestion_id": 1, "suggestion_revision": 1 }), "content_blocks 必须是数组"),
            (json!({ "job_id": 1, "suggestion_id": 1, "suggestion_revision": 1, "content_blocks": "x" }), "content_blocks 必须是数组"),
        ] {
            let err = parse_save_input(&bad).unwrap_err();
            assert_eq!((err.code, err.message.as_str()), (ErrorCode::Validation, message), "{bad}");
        }
        assert_eq!(parse_save_input(&json!({ "job_id": 1, "suggestion_id": 1, "suggestion_revision": 1, "content_blocks": [{}] })).unwrap_err().message, "content_blocks 的每一块都需要字符串 block_id");
    }
}
