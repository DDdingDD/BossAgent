//! 证据校验（ARCH §10.6；PRD §3.7、AC-07-1 / 07-5 / 07-6 / 07-7 / 07-8；ADR-018、ADR-027、ADR-028）：
//! 简历建议与定制简历内容块的单一校验入口，MCP 与 REST 共用。这里只有纯规则加一个档案项查询抽象
//! （[`EvidenceLookup`]），不依赖 `AppState`，也不读写建议 / 定制简历表。
//!
//! - 建议条目（[`validate_suggestion_items`]）：`risk=safe` 必须至少绑定一个同方向已确认的档案项，否则
//!   `EVIDENCE_MISSING`；任何绑定跨方向 → `EVIDENCE_CROSS_PROJECT`、未确认 → `EVIDENCE_NOT_CONFIRMED`。
//!   `suggestion_item_id` 由服务端按提交顺序分配，在一个建议版本内稳定（AC-07-7）。
//! - 审阅决定（[`review_decisions`] / [`rebind`]）：一条建议能否 `approved` 取决于它当前的评估
//!   （风险 + 绑定 + 评估时的文本哈希）。编辑文本使评估失效（`EVIDENCE_STALE`），须重新绑定（AC-07-5）；
//!   `avoid` 永不可批准。
//! - 内容块（[`validate_content_blocks`]）：事实型块必须绑定同方向已确认的档案项；建议来源块必须是本建议
//!   当前版本里已批准、`safe` 且文本哈希等于批准文本的条目（AC-07-8）；与上一版完全相同的块跳过校验
//!   （证据已冻结，AC-07-6）。
//! - 证据快照（[`build_evidence_snapshot`]）：冻结档案项 `{id, status, content_hash}` 与建议
//!   `{suggestion_id, revision, suggestion_item_id, decision, risk, text_sha256}`，之后的档案 / 建议变更不影响历史简历。

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{AppError, ErrorCode};
use crate::profile::items::{CONFIRMED, PENDING};
use crate::storage::repos::profile::{ProfileItemRepo, ProfileItemRow};
use crate::util::sha256_hex;

/// 建议类型（PRD F-07-02）：改写 / 强调 / 补充 / 待确认。
pub const ACTIONS: [&str; 4] = ["rewrite", "emphasize", "add", "needs_confirmation"];
/// 风险级别：`safe` 可进入正文（必须有证据），`needs_confirmation` 须用户确认，`avoid` 不得写入正文。
pub const RISKS: [&str; 3] = ["safe", "needs_confirmation", "avoid"];
/// 审阅决定：待定 / 接受 / 拒绝。
pub const DECISIONS: [&str; 3] = ["pending", "approved", "rejected"];

pub const ACTION_NEEDS_CONFIRMATION: &str = "needs_confirmation";
pub const SAFE: &str = "safe";
pub const NEEDS_CONFIRMATION: &str = "needs_confirmation";
pub const AVOID: &str = "avoid";
pub const APPROVED: &str = "approved";
pub const REJECTED: &str = "rejected";

/// 事实型内容块：必须绑定已确认的档案项（AC-07-1）。
pub const FACTUAL_KINDS: [&str; 7] =
    ["experience", "project", "achievement", "skill", "education", "cert", "basic_info"];
/// 非事实型内容块：标题 / 段落 / 排版，不要求证据（AC-07-5）。
pub const NON_FACTUAL_KINDS: [&str; 3] = ["heading", "text", "layout"];
/// 全部内容块类型。
pub const BLOCK_KINDS: [&str; 10] =
    ["experience", "project", "achievement", "skill", "education", "cert", "basic_info", "heading", "text", "layout"];

/// 一份建议草案最多条数。
pub const ITEMS_MAX: usize = 50;
pub const ORIGINAL_MAX_CHARS: usize = 1000;
pub const SUGGESTION_MAX_CHARS: usize = 2000;
pub const JD_QUOTE_MAX_CHARS: usize = 500;
pub const EDITED_TEXT_MAX_CHARS: usize = 2000;
/// 一条建议 / 一个内容块最多绑定的档案项数（也低于 SQLite 的绑定参数上限）。
pub const BINDINGS_MAX: usize = 20;
/// 一份定制简历最多内容块数。
pub const BLOCKS_MAX: usize = 200;
pub const BLOCK_ID_MAX_CHARS: usize = 40;
pub const BLOCK_TEXT_MAX_CHARS: usize = 4000;
/// 证据快照结构版本；形状变更时递增。
pub const SNAPSHOT_VERSION: i64 = 1;

/// 校验时用到的档案项：`profile_items` 行的子集，`status` 为 `pending` / `confirmed` / `rejected`。
#[derive(Debug, Clone, PartialEq)]
pub struct EvidenceItem {
    pub id: i64,
    pub project_id: i64,
    pub status: String,
    pub kind: String,
    pub label: String,
    pub detail: Value,
}

impl From<ProfileItemRow> for EvidenceItem {
    fn from(row: ProfileItemRow) -> Self {
        Self {
            id: row.id,
            project_id: row.project_id,
            status: row.status,
            kind: row.kind,
            label: row.label,
            detail: row.detail,
        }
    }
}

/// 档案项查询抽象：按一批 id 取**当前方向内**的项。其他方向与已删除的 id 同样缺席，
/// 因此两者统一报 `EVIDENCE_CROSS_PROJECT`。
pub trait EvidenceLookup {
    fn profile_items(&self, ids: &[i64]) -> Result<Vec<EvidenceItem>, AppError>;
}

/// 生产实现：单连接上的方向内查询。
pub struct DbLookup<'a> {
    pub conn: &'a Connection,
    pub project_id: i64,
}

impl EvidenceLookup for DbLookup<'_> {
    fn profile_items(&self, ids: &[i64]) -> Result<Vec<EvidenceItem>, AppError> {
        Ok(ProfileItemRepo::get_many(self.conn, self.project_id, ids)?.into_iter().map(Into::into).collect())
    }
}

/// 建议条目入参（MCP `save_resume_suggestions` 的一项）；取值是否合法由 [`validate_suggestion_items`] 把关。
/// 字段说明同时进入工具参数 schema，面向 Agent。
#[derive(Debug, Clone, PartialEq, Deserialize, schemars::JsonSchema)]
pub struct SuggestionItemInput {
    /// 类型：rewrite（改写）/ emphasize（强调）/ add（补充）/ needs_confirmation（待确认）
    pub action: String,
    /// 简历原文片段（≤ 1000 字）；add / needs_confirmation 可省略
    #[serde(default)]
    pub original: String,
    /// 建议文本（≤ 2000 字，非空）
    pub suggestion: String,
    /// 对应的 JD 原文（≤ 500 字，逐字照抄）；非空时必须逐字出现在岗位 JD 里
    #[serde(default)]
    pub jd_quote: String,
    /// 绑定的已确认档案项 id（get_profile 返回的 ref 里的数字，≤ 20 个）；risk=safe 时至少 1 个
    #[serde(default)]
    pub profile_item_ids: Vec<i64>,
    /// 风险：safe（有已确认档案支撑）/ needs_confirmation（需用户确认）/ avoid（用户无法满足，不得进正文）
    pub risk: String,
}

/// 已校验的建议条目（`resume_suggestions.items_json` 的一项，按 `suggestion_item_id` 升序）。
/// Agent 写入后在同一版本内不再改动；用户的审阅状态是另一层（[`Decision`]）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SuggestionItem {
    /// 服务端分配：提交顺序 1..n（界面显示 `S<n>`），重新生成草案即换新编号。
    pub suggestion_item_id: i32,
    pub action: String,
    pub original: String,
    pub suggestion: String,
    pub jd_quote: String,
    /// Agent 绑定的档案项；`risk=safe` 时至少一个。
    pub profile_item_ids: Vec<i64>,
    pub risk: String,
}

/// 审阅层（`resume_suggestions.decisions_json` 的一项，界面写入）：决定、编辑后的文本，以及重新绑定后的评估。
/// `risk` / `profile_item_ids` / `evaluated_text_hash` 三者同时出现，覆盖 Agent 给出的风险与绑定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub item_id: i32,
    /// [`DECISIONS`] 之一。
    pub decision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_item_ids: Option<Vec<i64>>,
    /// 评估时的生效文本哈希；生效文本不再等于它，说明编辑过、评估已失效。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluated_text_hash: Option<String>,
}

/// 审阅决定入参（REST `PUT /api/suggestions/:id/decisions` 的一项）：完整描述该条目新的审阅状态。
#[derive(Debug, Clone, PartialEq)]
pub struct DecisionInput {
    pub item_id: i32,
    pub decision: String,
    /// 省略或 `null` 表示没有编辑（回到 Agent 原文）。
    pub edited_text: Option<String>,
}

/// 定制简历内容块（`tailored_resumes.content_blocks_json` 的一项）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContentBlock {
    pub block_id: String,
    /// [`BLOCK_KINDS`] 之一。
    pub kind: String,
    pub text: String,
    #[serde(default)]
    pub profile_item_ids: Vec<i64>,
    /// 建议来源：本简历所依据建议版本里的 `suggestion_item_id`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion_item_id: Option<i32>,
    /// `sha256(text)`，始终由服务端计算。
    #[serde(default)]
    pub content_hash: String,
}

/// 校验内容块时的建议上下文：本简历所依据的建议（当前库里的版本）与它的审阅层。
#[derive(Debug, Clone, Copy)]
pub struct SuggestionContext<'a> {
    pub suggestion_id: i64,
    pub project_id: i64,
    pub job_id: i64,
    pub revision: i32,
    pub items: &'a [SuggestionItem],
    pub decisions: &'a [Decision],
}

impl<'a> SuggestionContext<'a> {
    pub fn item(&self, item_id: i32) -> Option<&'a SuggestionItem> {
        self.items.iter().find(|i| i.suggestion_item_id == item_id)
    }

    pub fn decision(&self, item_id: i32) -> Option<&'a Decision> {
        self.decisions.iter().find(|d| d.item_id == item_id)
    }
}

/// 定制简历写入时调用方声明的目标：所依据的建议必须是这个方向 / 岗位的这个版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TailoredTarget {
    pub project_id: i64,
    pub job_id: i64,
    pub suggestion_id: i64,
    pub suggestion_revision: i32,
}

pub fn is_factual(kind: &str) -> bool {
    FACTUAL_KINDS.contains(&kind)
}

/// 稳定引用 `[P-<id>]`。
pub fn profile_ref(id: i64) -> String {
    format!("[P-{id}]")
}

pub fn profile_refs(ids: &[i64]) -> Vec<String> {
    ids.iter().map(|id| profile_ref(*id)).collect()
}

fn refs_text(ids: &[i64]) -> String {
    profile_refs(ids).join(" ")
}

pub fn text_hash(text: &str) -> String {
    sha256_hex(text.as_bytes())
}

/// 档案项内容哈希：标签 + 结构化详情（serde_json 键有序，输出确定）。
pub fn profile_content_hash(item: &EvidenceItem) -> String {
    sha256_hex(format!("{}\n{}", item.label, item.detail).as_bytes())
}

fn evidence(code: ErrorCode, message: impl Into<String>, details: Value) -> AppError {
    AppError::new(code, message).with_details(details)
}

/// 把错误的定位补进 `details`（`item_id` 或 `block_id`），界面据此高亮对应的建议 / 内容块。
fn located(mut err: AppError, key: &str, value: Value) -> AppError {
    if let Some(obj) = err.details.as_object_mut() {
        obj.insert(key.to_owned(), value);
    }
    err
}

/// 去首尾空白、换行统一为 `\n`：文本哈希不随调用方的换行风格变化。
pub fn normalize_text(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n").trim().to_owned()
}

/// 绑定 id：正整数、去重、升序，至多 [`BINDINGS_MAX`] 个。
fn normalize_bindings(ids: &[i64]) -> Result<Vec<i64>, AppError> {
    let mut out: Vec<i64> = Vec::with_capacity(ids.len());
    for &id in ids {
        if id <= 0 {
            return Err(AppError::validation("profile_item_ids 必须是正整数"));
        }
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out.sort_unstable();
    if out.len() > BINDINGS_MAX {
        return Err(AppError::validation(format!("一条建议 / 一个内容块最多绑定 {BINDINGS_MAX} 个档案项")));
    }
    Ok(out)
}

/// 一批绑定对照查到的档案项：缺席 → `EVIDENCE_CROSS_PROJECT`，未确认 → `EVIDENCE_NOT_CONFIRMED`。
fn binding_error(ids: &[i64], rows: &[EvidenceItem]) -> Option<AppError> {
    let missing: Vec<i64> = ids.iter().filter(|id| !rows.iter().any(|r| r.id == **id)).copied().collect();
    if !missing.is_empty() {
        return Some(evidence(
            ErrorCode::EvidenceCrossProject,
            format!("绑定的档案项不属于当前方向：{}", refs_text(&missing)),
            json!({ "profile_item_ids": missing, "reason": "other_project" }),
        ));
    }
    // `rows` 是整份简历所有绑定的并集：只看这一块（这一条建议）自己引用的档案项
    let unconfirmed: Vec<i64> = ids.iter().filter(|id| rows.iter().any(|r| r.id == **id && r.status != CONFIRMED)).copied().collect();
    if !unconfirmed.is_empty() {
        return Some(evidence(
            ErrorCode::EvidenceNotConfirmed,
            format!("绑定的档案项尚未确认：{}，请先在档案页确认", refs_text(&unconfirmed)),
            json!({ "profile_item_ids": unconfirmed, "reason": "not_confirmed" }),
        ));
    }
    None
}

/// 一批绑定必须全部属于当前方向且已确认；返回查到的档案项。
pub fn validate_bindings(ids: &[i64], lookup: &dyn EvidenceLookup) -> Result<Vec<EvidenceItem>, AppError> {
    let rows = lookup.profile_items(ids)?;
    match binding_error(ids, &rows) {
        Some(err) => Err(err),
        None => Ok(rows),
    }
}

impl SuggestionItemInput {
    /// 从 JSON 解析一项：`original` / `jd_quote` / `profile_item_ids` 可省略；取值是否合法由校验函数把关。
    pub fn from_json(v: &Value) -> Result<Self, AppError> {
        let obj = v.as_object().ok_or_else(|| AppError::validation("items 的每一项必须是对象"))?;
        let text = |key: &str| match obj.get(key) {
            None | Some(Value::Null) => Ok(String::new()),
            Some(Value::String(s)) => Ok(s.clone()),
            Some(_) => Err(AppError::validation(format!("items 的每一项里 {key} 必须是字符串"))),
        };
        let profile_item_ids = match obj.get("profile_item_ids") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(a)) => a
                .iter()
                .map(|v| {
                    let n = match v {
                        Value::Number(n) => n.as_i64(),
                        Value::String(s) => s.trim().parse().ok(),
                        _ => None,
                    };
                    n.filter(|id| *id > 0)
                        .ok_or_else(|| AppError::validation("profile_item_ids 必须是正整数数组"))
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err(AppError::validation("profile_item_ids 必须是正整数数组")),
        };
        Ok(Self {
            action: text("action")?,
            original: text("original")?,
            suggestion: text("suggestion")?,
            jd_quote: text("jd_quote")?,
            profile_item_ids,
            risk: text("risk")?,
        })
    }
}

/// 校验一份建议草案并分配稳定的 `suggestion_item_id`（提交顺序 1..n）；全有或全无，任一条不合格整份拒绝。
/// 返回的条目已归一化（枚举小写、文本去首尾空白）。
pub fn validate_suggestion_items(
    items: &[SuggestionItemInput],
    lookup: &dyn EvidenceLookup,
) -> Result<Vec<SuggestionItem>, AppError> {
    if items.is_empty() {
        return Err(AppError::validation("items 不能为空").with_details(json!({ "field": "items", "reason": "empty" })));
    }
    if items.len() > ITEMS_MAX {
        return Err(AppError::validation(format!("一份建议草案最多 {ITEMS_MAX} 条")));
    }
    let mut out = Vec::with_capacity(items.len());
    let mut bound: BTreeSet<i64> = BTreeSet::new();
    for (index, input) in items.iter().enumerate() {
        let field = |name: &str| format!("items[{index}].{name}");
        let bad = |name: &str, reason: &str, message: String| {
            AppError::validation(message).with_details(json!({ "field": field(name), "reason": reason, "index": index }))
        };
        let action = input.action.trim().to_ascii_lowercase();
        if !ACTIONS.contains(&action.as_str()) {
            return Err(bad("action", "unknown_action", format!("{} 必须是 {} 之一", field("action"), ACTIONS.join(" / "))));
        }
        let risk = input.risk.trim().to_ascii_lowercase();
        if !RISKS.contains(&risk.as_str()) {
            return Err(bad("risk", "unknown_risk", format!("{} 必须是 {} 之一", field("risk"), RISKS.join(" / "))));
        }
        if action == ACTION_NEEDS_CONFIRMATION && risk == SAFE {
            return Err(bad("risk", "safe_without_evidence", "类型为 needs_confirmation 的建议不能标记为 safe".to_owned()));
        }
        let original = normalize_text(&input.original);
        if original.chars().count() > ORIGINAL_MAX_CHARS {
            return Err(bad("original", "too_long", format!("{} 最多 {ORIGINAL_MAX_CHARS} 字", field("original"))));
        }
        let suggestion = normalize_text(&input.suggestion);
        if suggestion.is_empty() {
            return Err(bad("suggestion", "empty", format!("{} 不能为空", field("suggestion"))));
        }
        if suggestion.chars().count() > SUGGESTION_MAX_CHARS {
            return Err(bad("suggestion", "too_long", format!("{} 最多 {SUGGESTION_MAX_CHARS} 字", field("suggestion"))));
        }
        let jd_quote = normalize_text(&input.jd_quote);
        if jd_quote.chars().count() > JD_QUOTE_MAX_CHARS {
            return Err(bad("jd_quote", "too_long", format!("{} 最多 {JD_QUOTE_MAX_CHARS} 字", field("jd_quote"))));
        }
        let profile_item_ids = normalize_bindings(&input.profile_item_ids).map_err(|e| located(e, "index", json!(index)))?;
        bound.extend(profile_item_ids.iter().copied());
        out.push(SuggestionItem {
            suggestion_item_id: index as i32 + 1,
            action,
            original,
            suggestion,
            jd_quote,
            profile_item_ids,
            risk,
        });
    }
    // 任何绑定都必须同方向且已确认，与风险级别无关
    let ids: Vec<i64> = bound.into_iter().collect();
    validate_bindings(&ids, lookup).map_err(|e| {
        let invalid: BTreeSet<i64> = e.details["profile_item_ids"].as_array().into_iter().flatten().filter_map(Value::as_i64).collect();
        let first = out
            .iter()
            .find(|item| item.profile_item_ids.iter().any(|id| invalid.contains(id)))
            .or_else(|| out.iter().find(|item| !item.profile_item_ids.is_empty()))
            .map(|item| item.suggestion_item_id)
            .unwrap_or(1);
        located(e, "item_id", json!(first))
    })?;
    for item in &out {
        if item.risk == SAFE && item.profile_item_ids.is_empty() {
            return Err(evidence(
                ErrorCode::EvidenceMissing,
                format!("S{} 标记为 safe，但没有绑定任何已确认的档案项", item.suggestion_item_id),
                json!({ "item_id": item.suggestion_item_id, "reason": "no_binding" }),
            ));
        }
    }
    Ok(out)
}

/// 生效文本：用户编辑后的文本，否则 Agent 原文。
pub fn effective_text<'a>(item: &'a SuggestionItem, decision: Option<&'a Decision>) -> &'a str {
    decision
        .and_then(|d| d.edited_text.as_deref())
        .filter(|t| !t.trim().is_empty())
        .unwrap_or(&item.suggestion)
}

/// 生效风险：重新绑定后的评估，否则 Agent 给出的风险。
pub fn effective_risk<'a>(item: &'a SuggestionItem, decision: Option<&'a Decision>) -> &'a str {
    decision.and_then(|d| d.risk.as_deref()).unwrap_or(&item.risk)
}

/// 生效绑定：重新绑定后的档案项，否则 Agent 的绑定。
pub fn effective_bindings<'a>(item: &'a SuggestionItem, decision: Option<&'a Decision>) -> &'a [i64] {
    decision.and_then(|d| d.profile_item_ids.as_deref()).unwrap_or(&item.profile_item_ids)
}

/// 当前评估对应的文本哈希：Agent 保存时是 `suggestion` 的哈希，重新绑定后是绑定当时生效文本的哈希。
pub fn evaluated_text_hash(item: &SuggestionItem, decision: Option<&Decision>) -> String {
    decision.and_then(|d| d.evaluated_text_hash.as_deref()).map(str::to_owned).unwrap_or_else(|| text_hash(&item.suggestion))
}

/// 评估是否仍然有效：风险为 `safe` 且生效文本没有变。
pub fn evaluation_valid(item: &SuggestionItem, decision: Option<&Decision>) -> Result<(), AppError> {
    let item_id = item.suggestion_item_id;
    match effective_risk(item, decision) {
        AVOID => Err(AppError::validation("标记为 avoid 的建议不能接受，它不会进入定制简历")
            .with_details(json!({ "item_id": item_id, "reason": "avoid_not_approvable" }))),
        SAFE => {
            if text_hash(effective_text(item, decision)) != evaluated_text_hash(item, decision) {
                return Err(evidence(
                    ErrorCode::EvidenceStale,
                    format!("S{item_id} 的文本在评估后被修改，请重新绑定证据后再接受"),
                    json!({ "item_id": item_id, "reason": "text_changed" }),
                ));
            }
            Ok(())
        }
        risk => Err(evidence(
            ErrorCode::EvidenceNotConfirmed,
            format!("S{item_id} 尚无档案依据（{risk}），确认经历或重新绑定后才能接受"),
            json!({ "item_id": item_id, "reason": "not_safe", "risk": risk }),
        )),
    }
}

/// 一条建议当前能否 `approved`：评估有效、至少一个绑定、绑定仍全部已确认。`rows` 是这些绑定的查询结果。
fn check_approvable(item: &SuggestionItem, decision: &Decision, rows: &[EvidenceItem]) -> Result<(), AppError> {
    evaluation_valid(item, Some(decision))?;
    let bindings = effective_bindings(item, Some(decision));
    if bindings.is_empty() {
        return Err(evidence(
            ErrorCode::EvidenceMissing,
            format!("S{} 没有绑定任何已确认的档案项", item.suggestion_item_id),
            json!({ "item_id": item.suggestion_item_id, "reason": "no_binding" }),
        ));
    }
    match binding_error(bindings, rows) {
        Some(err) => Err(located(err, "item_id", json!(item.suggestion_item_id))),
        None => Ok(()),
    }
}

impl DecisionInput {
    pub fn from_json(v: &Value) -> Result<Self, AppError> {
        let obj = v.as_object().ok_or_else(|| AppError::validation("decisions 的每一项必须是对象"))?;
        let item_id = match obj.get("item_id") {
            Some(Value::Number(n)) => n.as_i64(),
            Some(Value::String(s)) => s.trim().parse().ok(),
            _ => None,
        }
        .filter(|id| *id > 0 && *id <= i32::MAX as i64)
        .ok_or_else(|| AppError::validation("decisions 的每一项都需要正整数 item_id"))?;
        let decision = obj
            .get("decision")
            .and_then(Value::as_str)
            .ok_or_else(|| AppError::validation("decisions 的每一项都需要 decision"))?
            .to_owned();
        let edited_text = match obj.get("edited_text") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return Err(AppError::validation("edited_text 必须是字符串")),
        };
        Ok(Self { item_id: item_id as i32, decision, edited_text })
    }
}

/// 应用一批审阅决定并返回新的审阅层（按 `item_id` 升序）：入参完整描述所涉条目的新状态，未涉及的条目保持不变。
/// `approved` 的条目逐项复核（评估有效、绑定仍已确认）；任一条不合格整批拒绝，不产生部分写入。
pub fn review_decisions(
    items: &[SuggestionItem],
    current: &[Decision],
    incoming: &[DecisionInput],
    lookup: &dyn EvidenceLookup,
) -> Result<Vec<Decision>, AppError> {
    if incoming.is_empty() {
        return Err(AppError::validation("decisions 不能为空").with_details(json!({ "field": "decisions", "reason": "empty" })));
    }
    let mut merged: BTreeMap<i32, Decision> = current.iter().map(|d| (d.item_id, d.clone())).collect();
    let mut seen: BTreeSet<i32> = BTreeSet::new();
    let mut approving: BTreeSet<i64> = BTreeSet::new();
    for input in incoming {
        let item = items
            .iter()
            .find(|i| i.suggestion_item_id == input.item_id)
            .ok_or_else(|| {
                evidence(
                    ErrorCode::EvidenceMissing,
                    format!("建议 S{} 不存在（编号在每个版本内重新分配）", input.item_id),
                    json!({ "item_id": input.item_id, "reason": "unknown_item" }),
                )
            })?;
        if !seen.insert(input.item_id) {
            return Err(AppError::validation(format!("decisions 里 item_id {} 重复", input.item_id))
                .with_details(json!({ "field": "decisions", "reason": "duplicate_item", "item_id": input.item_id })));
        }
        let decision = input.decision.trim().to_ascii_lowercase();
        if !DECISIONS.contains(&decision.as_str()) {
            return Err(AppError::validation(format!("decisions 的 decision 必须是 {} 之一", DECISIONS.join(" / ")))
                .with_details(json!({ "field": "decisions", "reason": "unknown_decision", "item_id": input.item_id })));
        }
        let edited_text = input.edited_text.as_deref().map(normalize_text).filter(|t| !t.is_empty());
        if let Some(text) = &edited_text
            && text.chars().count() > EDITED_TEXT_MAX_CHARS
        {
            return Err(AppError::validation(format!("edited_text 最多 {EDITED_TEXT_MAX_CHARS} 字"))
                .with_details(json!({ "field": "edited_text", "reason": "too_long", "item_id": input.item_id })));
        }
        let previous = merged.get(&input.item_id);
        if decision == APPROVED {
            approving.extend(effective_bindings(item, previous).iter().copied());
        }
        merged.insert(
            input.item_id,
            Decision {
                item_id: input.item_id,
                decision,
                edited_text,
                risk: previous.and_then(|d| d.risk.clone()),
                profile_item_ids: previous.and_then(|d| d.profile_item_ids.clone()),
                evaluated_text_hash: previous.and_then(|d| d.evaluated_text_hash.clone()),
            },
        );
    }
    let ids: Vec<i64> = approving.into_iter().collect();
    let rows = lookup.profile_items(&ids)?;
    for entry in merged.values().filter(|d| incoming.iter().any(|i| i.item_id == d.item_id) && d.decision == APPROVED) {
        let item = items.iter().find(|i| i.suggestion_item_id == entry.item_id).expect("上面已校验存在");
        check_approvable(item, entry, &rows)?;
    }
    Ok(merged.into_values().collect())
}

/// 重新绑定一条建议：换上新的已确认档案项，风险重评为 `safe`，评估哈希更新为当前生效文本；决定回到 `pending`，
/// 要求用户重新明确接受。Agent 标记 `avoid` 的建议不能借重新绑定变成可接受。
pub fn rebind(
    item: &SuggestionItem,
    current: Option<&Decision>,
    profile_item_ids: Vec<i64>,
    lookup: &dyn EvidenceLookup,
) -> Result<Decision, AppError> {
    let item_id = item.suggestion_item_id;
    if item.risk == AVOID {
        return Err(AppError::validation("标记为 avoid 的建议不能通过重新绑定变为可接受")
            .with_details(json!({ "item_id": item_id, "reason": "avoid_not_approvable" })));
    }
    let ids = normalize_bindings(&profile_item_ids).map_err(|e| located(e, "item_id", json!(item_id)))?;
    if ids.is_empty() {
        return Err(AppError::validation("重新绑定至少需要一个已确认的档案项")
            .with_details(json!({ "item_id": item_id, "reason": "no_binding" })));
    }
    validate_bindings(&ids, lookup).map_err(|e| located(e, "item_id", json!(item_id)))?;
    Ok(Decision {
        item_id,
        decision: PENDING.to_owned(),
        edited_text: current.and_then(|d| d.edited_text.clone()),
        risk: Some(SAFE.to_owned()),
        profile_item_ids: Some(ids),
        evaluated_text_hash: Some(text_hash(effective_text(item, current))),
    })
}

/// 审阅层里是否有已做出的决定（`approved` / `rejected`）：有 → 建议为 `reviewed`。
pub fn is_reviewed(decisions: &[Decision]) -> bool {
    decisions.iter().any(|d| d.decision == APPROVED || d.decision == REJECTED)
}

impl ContentBlock {
    /// 从 JSON 解析一块：`profile_item_ids` / `suggestion_item_id` 可省略；`content_hash` 一律由服务端按 `text` 重算。
    pub fn from_json(v: &Value) -> Result<Self, AppError> {
        let obj = v.as_object().ok_or_else(|| AppError::validation("content_blocks 的每一块必须是对象"))?;
        let text = |key: &str| -> Result<String, AppError> {
            obj.get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| AppError::validation(format!("content_blocks 的每一块都需要字符串 {key}")))
        };
        let mut profile_item_ids = match obj.get("profile_item_ids") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(a)) => a
                .iter()
                .map(|v| {
                    let n = match v {
                        Value::Number(n) => n.as_i64(),
                        Value::String(s) => s.trim().parse().ok(),
                        _ => None,
                    };
                    n.filter(|id| *id > 0)
                        .ok_or_else(|| AppError::validation("profile_item_ids 必须是正整数数组"))
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err(AppError::validation("profile_item_ids 必须是正整数数组")),
        };
        profile_item_ids.sort_unstable();
        profile_item_ids.dedup();
        let suggestion_item_id = match obj.get("suggestion_item_id") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let n = match v {
                    Value::Number(n) => n.as_i64(),
                    Value::String(s) => s.trim().parse().ok(),
                    _ => None,
                };
                Some(n.filter(|id| *id > 0 && *id <= i32::MAX as i64).ok_or_else(|| AppError::validation("suggestion_item_id 必须是正整数"))? as i32)
            }
        };
        let block_id = text("block_id")?.trim().to_owned();
        let kind = text("kind")?;
        let text = normalize_text(&text("text")?);
        Ok(Self { content_hash: text_hash(&text), block_id, kind, text, profile_item_ids, suggestion_item_id })
    }
}

fn valid_block_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= BLOCK_ID_MAX_CHARS && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// 两个内容块是否完全相同（类型、文本、绑定、建议来源；绑定不计顺序）。
pub fn same_block(a: &ContentBlock, b: &ContentBlock) -> bool {
    a.block_id == b.block_id
        && a.kind == b.kind
        && a.text == b.text
        && a.suggestion_item_id == b.suggestion_item_id
        && a.profile_item_ids.iter().copied().collect::<BTreeSet<_>>() == b.profile_item_ids.iter().copied().collect::<BTreeSet<_>>()
}

fn unchanged(block: &ContentBlock, prev: Option<&[ContentBlock]>) -> bool {
    prev.is_some_and(|p| p.iter().any(|old| same_block(old, block)))
}

/// 建议必须是定制简历声明的方向 / 岗位 / 版本（AC-07-8）。
pub fn check_suggestion_target(suggestion: &SuggestionContext<'_>, target: &TailoredTarget) -> Result<(), AppError> {
    if suggestion.suggestion_id != target.suggestion_id {
        return Err(AppError::internal("建议上下文与目标不一致"));
    }
    if suggestion.project_id != target.project_id {
        return Err(evidence(
            ErrorCode::EvidenceCrossProject,
            "所依据的建议属于其他方向",
            json!({ "suggestion_id": suggestion.suggestion_id, "reason": "other_project" }),
        ));
    }
    if suggestion.job_id != target.job_id {
        return Err(AppError::validation("所依据的建议属于其他岗位，请为该岗位重新生成建议")
            .with_details(json!({ "field": "suggestion_id", "reason": "job_mismatch", "suggestion_id": suggestion.suggestion_id })));
    }
    if suggestion.revision != target.suggestion_revision {
        return Err(evidence(
            ErrorCode::EvidenceStale,
            format!("建议已更新到第 {} 版，请重新读取后再生成", suggestion.revision),
            json!({
                "suggestion_id": suggestion.suggestion_id,
                "reason": "revision",
                "expected_revision": target.suggestion_revision,
                "current_revision": suggestion.revision,
            }),
        ));
    }
    Ok(())
}

/// 建议来源块的内容：必须是已批准、评估为 `safe` 且文本未变的条目；它自己的绑定（如有）也必须仍然有效。
fn check_suggestion_block(
    block: &ContentBlock,
    item: &SuggestionItem,
    decision: Option<&Decision>,
    rows: &[EvidenceItem],
) -> Result<(), AppError> {
    let id = item.suggestion_item_id;
    let with_block = |err: AppError| located(err, "block_id", json!(block.block_id));
    if decision.map(|d| d.decision.as_str()) != Some(APPROVED) {
        return Err(with_block(evidence(
            ErrorCode::EvidenceNotConfirmed,
            format!("S{id} 尚未在「建议审阅」中被接受，不能进入定制简历"),
            json!({ "suggestion_item_id": id, "reason": "not_approved", "decision": decision.map(|d| d.decision.clone()).unwrap_or_else(|| PENDING.to_owned()) }),
        )));
    }
    evaluation_valid(item, decision).map_err(with_block)?;
    // 块文本必须逐字等于批准时的生效文本（edited_text ?? suggestion）
    if block.text != effective_text(item, decision) {
        return Err(with_block(located(
            evidence(
                ErrorCode::EvidenceStale,
                format!("内容块的文本与 S{id} 批准时的文本不一致，请改回原文或改为绑定档案项的块"),
                json!({ "reason": "text_hash", "expected_sha256": evaluated_text_hash(item, decision), "actual_sha256": text_hash(&block.text) }),
            ),
            "suggestion_item_id",
            json!(id),
        )));
    }
    let bindings = effective_bindings(item, decision);
    match binding_error(bindings, rows) {
        Some(err) => Err(with_block(located(err, "suggestion_item_id", json!(id)))),
        None => Ok(()),
    }
}

/// 校验一份定制简历的内容块；`prev` 为上一版（界面编辑时传入）：与上一版完全相同的块证据已冻结、跳过校验（AC-07-6），
/// 其余块严格校验——事实型块须绑定同方向已确认的档案项，建议来源块须是已批准、`safe` 且文本未变的条目（AC-07-8）。
/// Agent 生成（`prev = None`）时全部严格校验。
pub fn validate_content_blocks(
    blocks: &[ContentBlock],
    lookup: &dyn EvidenceLookup,
    suggestion: &SuggestionContext<'_>,
    prev: Option<&[ContentBlock]>,
) -> Result<(), AppError> {
    if blocks.is_empty() {
        return Err(AppError::validation("content_blocks 不能为空").with_details(json!({ "field": "content_blocks", "reason": "empty" })));
    }
    if blocks.len() > BLOCKS_MAX {
        return Err(AppError::validation(format!("一份定制简历最多 {BLOCKS_MAX} 个内容块")));
    }
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut ids: BTreeSet<i64> = BTreeSet::new();
    for (index, block) in blocks.iter().enumerate() {
        let field = format!("content_blocks[{index}]");
        let bad = |name: &str, reason: &str, message: String| {
            AppError::validation(message).with_details(json!({ "field": format!("{field}.{name}"), "reason": reason, "block_id": block.block_id }))
        };
        if !valid_block_id(&block.block_id) {
            return Err(bad("block_id", "invalid", format!("{field}.block_id 只能由字母、数字、_、- 组成，且不超过 {BLOCK_ID_MAX_CHARS} 个字符")));
        }
        if !seen.insert(block.block_id.as_str()) {
            return Err(bad("block_id", "duplicate", format!("{field}.block_id 重复：{}", block.block_id)));
        }
        if !BLOCK_KINDS.contains(&block.kind.as_str()) {
            return Err(bad("kind", "unknown_kind", format!("{field}.kind 必须是 {} 之一", BLOCK_KINDS.join(" / "))));
        }
        let chars = block.text.chars().count();
        if chars == 0 {
            return Err(bad("text", "empty", format!("{field}.text 不能为空")));
        }
        if chars > BLOCK_TEXT_MAX_CHARS {
            return Err(bad("text", "too_long", format!("{field}.text 最多 {BLOCK_TEXT_MAX_CHARS} 字")));
        }
        if block.text.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\t')) {
            return Err(bad("text", "control_chars", format!("{field}.text 不能包含控制字符")));
        }
        if block.profile_item_ids.len() > BINDINGS_MAX {
            return Err(bad("profile_item_ids", "too_many", format!("一个内容块最多绑定 {BINDINGS_MAX} 个档案项")));
        }
        if unchanged(block, prev) {
            continue;
        }
        ids.extend(block.profile_item_ids.iter().copied());
        if let Some(id) = block.suggestion_item_id
            && let (Some(item), decision) = (suggestion.item(id), suggestion.decision(id))
        {
            ids.extend(effective_bindings(item, decision).iter().copied());
        }
    }
    let rows = lookup.profile_items(&ids.into_iter().collect::<Vec<_>>())?;
    for block in blocks.iter().filter(|b| !unchanged(b, prev)) {
        match block.suggestion_item_id {
            Some(id) => {
                let Some(item) = suggestion.item(id) else {
                    return Err(located(
                        evidence(
                            ErrorCode::EvidenceMissing,
                            format!("建议来源 S{id} 不存在于当前版本的建议中"),
                            json!({ "suggestion_item_id": id, "reason": "unknown_item" }),
                        ),
                        "block_id",
                        json!(block.block_id),
                    ));
                };
                check_suggestion_block(block, item, suggestion.decision(id), &rows)?;
                // 块自带的档案项绑定（如有）同样必须有效
                if !block.profile_item_ids.is_empty()
                    && let Some(err) = binding_error(&block.profile_item_ids, &rows)
                {
                    return Err(located(located(err, "block_id", json!(block.block_id)), "suggestion_item_id", json!(id)));
                }
            }
            None if is_factual(&block.kind) => {
                if block.profile_item_ids.is_empty() {
                    return Err(evidence(
                        ErrorCode::EvidenceMissing,
                        format!("事实型内容块「{}」没有绑定任何已确认的档案项", block.block_id),
                        json!({ "block_id": block.block_id, "reason": "no_binding" }),
                    ));
                }
                if let Some(err) = binding_error(&block.profile_item_ids, &rows) {
                    return Err(located(err, "block_id", json!(block.block_id)));
                }
            }
            None => {}
        }
    }
    Ok(())
}

fn frozen_entries(snapshot: &Value, list: &str, key: &str) -> BTreeMap<String, Value> {
    snapshot
        .get(list)
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|v| (v[key].to_string(), v.clone())).collect())
        .unwrap_or_default()
}

/// 生成证据快照。未变动（与 `prev` 完全相同）的块沿用上一版快照里的条目——即使对应档案项此后已不再确认，
/// 历史简历的证据链也不变（AC-07-6）；其余块的条目按当前库重建。调用前须已通过 [`validate_content_blocks`]。
pub fn build_evidence_snapshot(
    blocks: &[ContentBlock],
    lookup: &dyn EvidenceLookup,
    suggestion: &SuggestionContext<'_>,
    prev: Option<(&[ContentBlock], &Value)>,
    built_at: &str,
) -> Result<Value, AppError> {
    let (prev_blocks, prev_snapshot) = match prev {
        Some((b, s)) => (Some(b), Some(s)),
        None => (None, None),
    };
    let frozen_profile = prev_snapshot.map(|s| frozen_entries(s, "profile", "id")).unwrap_or_default();
    let frozen_suggestions = prev_snapshot.map(|s| frozen_entries(s, "suggestions", "suggestion_item_id")).unwrap_or_default();
    let frozen_blocks = prev_snapshot
        .and_then(|s| s.get("blocks"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| Some((v["block_id"].as_str()?.to_owned(), v.clone()))).collect::<BTreeMap<_, _>>())
        .unwrap_or_default();

    let fresh: Vec<&ContentBlock> = blocks.iter().filter(|b| !unchanged(b, prev_blocks)).collect();
    let mut ids: BTreeSet<i64> = BTreeSet::new();
    for block in &fresh {
        ids.extend(block.profile_item_ids.iter().copied());
        if let Some(id) = block.suggestion_item_id
            && let (Some(item), decision) = (suggestion.item(id), suggestion.decision(id))
        {
            ids.extend(effective_bindings(item, decision).iter().copied());
        }
    }
    let rows = lookup.profile_items(&ids.into_iter().collect::<Vec<_>>())?;
    let mut profile: BTreeMap<i64, Value> = BTreeMap::new();
    let mut suggestions: BTreeMap<i32, Value> = BTreeMap::new();
    let mut index: Vec<Value> = Vec::with_capacity(blocks.len());

    let profile_entry = |id: i64| -> Result<Value, AppError> {
        Ok(match rows.iter().find(|r| r.id == id) {
            Some(row) => json!({
                "id": row.id,
                "ref": profile_ref(row.id),
                "kind": row.kind,
                "label": row.label,
                "status": CONFIRMED,
                "content_hash": profile_content_hash(row),
            }),
            None => frozen_profile.get(&id.to_string()).cloned().ok_or_else(|| AppError::internal("证据快照缺少档案项条目"))?,
        })
    };
    let suggestion_entry = |id: i32| -> Result<Value, AppError> {
        Ok(match (suggestion.item(id), suggestion.decision(id)) {
            (Some(item), Some(decision)) => json!({
                "suggestion_id": suggestion.suggestion_id,
                "revision": suggestion.revision,
                "suggestion_item_id": id,
                "decision": decision.decision,
                "risk": effective_risk(item, Some(decision)),
                "text_sha256": evaluated_text_hash(item, Some(decision)),
                "profile_item_ids": effective_bindings(item, Some(decision)),
            }),
            _ => frozen_suggestions.get(&id.to_string()).cloned().ok_or_else(|| AppError::internal("证据快照缺少建议条目"))?,
        })
    };

    for block in blocks {
        let keep = unchanged(block, prev_blocks);
        let (own, source) = match (keep, frozen_blocks.get(&block.block_id)) {
            (true, Some(old)) => (
                old["profile_ids"].as_array().map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default(),
                old["suggestion_item_id"].as_i64().map(|id| id as i32),
            ),
            _ => (block.profile_item_ids.clone(), block.suggestion_item_id),
        };
        // 未变动块沿用上一版快照的条目；上一版快照里没有（首版或旧数据）才按当前库重建
        for id in &own {
            let entry = if !keep && rows.iter().any(|r| r.id == *id) {
                profile_entry(*id)?
            } else {
                frozen_profile.get(&id.to_string()).cloned().map(Ok).unwrap_or_else(|| profile_entry(*id))?
            };
            profile.insert(*id, entry);
        }
        if let Some(id) = source {
            let entry = if !keep && suggestion.item(id).is_some() {
                suggestion_entry(id)?
            } else {
                frozen_suggestions.get(&id.to_string()).cloned().map(Ok).unwrap_or_else(|| suggestion_entry(id))?
            };
            suggestions.insert(id, entry);
        }
        index.push(json!({ "block_id": block.block_id, "profile_ids": own, "suggestion_item_id": source }));
    }
    Ok(json!({
        "version": SNAPSHOT_VERSION,
        "built_at": built_at,
        "profile": profile.into_values().collect::<Vec<_>>(),
        "suggestions": suggestions.into_values().collect::<Vec<_>>(),
        "blocks": index,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::repos::profile::ProfileItemRow;

    /// 内存查询：`items` 之外的一律缺席（等同其他方向 / 已删除）。
    struct MapLookup(Vec<EvidenceItem>);

    impl EvidenceLookup for MapLookup {
        fn profile_items(&self, ids: &[i64]) -> Result<Vec<EvidenceItem>, AppError> {
            Ok(self.0.iter().filter(|i| ids.contains(&i.id)).cloned().collect())
        }
    }

    fn item(id: i64, status: &str) -> EvidenceItem {
        EvidenceItem {
            id,
            project_id: 1,
            status: status.into(),
            kind: "skill".into(),
            label: format!("项 {id}"),
            detail: json!({ "k": id }),
        }
    }

    fn confirmed(ids: &[i64]) -> MapLookup {
        MapLookup(ids.iter().map(|&id| item(id, "confirmed")).collect())
    }

    fn input(action: &str, suggestion: &str, risk: &str, ids: &[i64]) -> SuggestionItemInput {
        SuggestionItemInput {
            action: action.into(),
            original: String::new(),
            suggestion: suggestion.into(),
            jd_quote: "熟悉分布式系统".into(),
            profile_item_ids: ids.to_vec(),
            risk: risk.into(),
        }
    }

    fn saved(lookup: &dyn EvidenceLookup) -> Vec<SuggestionItem> {
        validate_suggestion_items(
            &[
                input("rewrite", "主导电商系统重构", "safe", &[7]),
                input("needs_confirmation", "有 Kafka 经验", "needs_confirmation", &[]),
                input("add", "英语流利", "avoid", &[]),
            ],
            lookup,
        )
        .unwrap()
    }

    /// 与 [`ContentBlock::from_json`] 一致：文本归一化后再哈希。
    fn block(id: &str, kind: &str, text: &str, ids: &[i64], source: Option<i32>) -> ContentBlock {
        let text = normalize_text(text);
        ContentBlock { block_id: id.into(), kind: kind.into(), content_hash: text_hash(&text), text, profile_item_ids: ids.to_vec(), suggestion_item_id: source }
    }

    fn context<'a>(items: &'a [SuggestionItem], decisions: &'a [Decision]) -> SuggestionContext<'a> {
        SuggestionContext { suggestion_id: 3, project_id: 1, job_id: 12, revision: 2, items, decisions }
    }

    fn approved(item: &SuggestionItem) -> Decision {
        Decision { item_id: item.suggestion_item_id, decision: APPROVED.into(), edited_text: None, risk: None, profile_item_ids: None, evaluated_text_hash: None }
    }

    fn code(err: &AppError) -> ErrorCode {
        err.code
    }

    #[test]
    fn case_01_safe_item_without_binding_is_rejected() {
        let err = validate_suggestion_items(&[input("rewrite", "主导重构", "safe", &[])], &confirmed(&[])).unwrap_err();
        assert_eq!((code(&err), err.details["item_id"].as_i64(), err.details["reason"].as_str()), (ErrorCode::EvidenceMissing, Some(1), Some("no_binding")));

        // 形状与上限：未知类型 / 风险、空文本、needs_confirmation 不能标 safe、超长、超条数
        let lookup = confirmed(&[]);
        let message = |items: Vec<SuggestionItemInput>| validate_suggestion_items(&items, &lookup).unwrap_err().message;
        assert_eq!(message(vec![input("delete", "x", "safe", &[7])]), "items[0].action 必须是 rewrite / emphasize / add / needs_confirmation 之一");
        assert_eq!(message(vec![input("rewrite", "x", "fine", &[7])]), "items[0].risk 必须是 safe / needs_confirmation / avoid 之一");
        assert_eq!(message(vec![input("rewrite", "  ", "safe", &[7])]), "items[0].suggestion 不能为空");
        assert_eq!(message(vec![input("needs_confirmation", "x", "safe", &[7])]), "类型为 needs_confirmation 的建议不能标记为 safe");
        assert_eq!(message(vec![input("rewrite", &"长".repeat(SUGGESTION_MAX_CHARS + 1), "safe", &[7])]), "items[0].suggestion 最多 2000 字");
        assert_eq!(message(vec![input("add", "x", "safe", &[0])]), "profile_item_ids 必须是正整数");
        assert_eq!(message(vec![input("add", "x", "safe", &[])]), "S1 标记为 safe，但没有绑定任何已确认的档案项");
        assert_eq!(validate_suggestion_items(&[], &lookup).unwrap_err().details["reason"], "empty");
        assert_eq!(validate_suggestion_items(&vec![input("add", "x", "avoid", &[]); ITEMS_MAX + 1], &lookup).unwrap_err().message, "一份建议草案最多 50 条");
    }

    #[test]
    fn case_02_binding_to_pending_item_is_rejected() {
        let pending = MapLookup(vec![item(7, "pending"), item(9, "confirmed")]);
        // 与风险级别无关：绑定未确认项的建议整份拒绝
        let err = validate_suggestion_items(&[input("rewrite", "主导重构", "safe", &[7])], &pending).unwrap_err();
        assert_eq!((code(&err), err.details["profile_item_ids"].clone(), err.details["reason"].as_str()), (ErrorCode::EvidenceNotConfirmed, json!([7]), Some("not_confirmed")));
        assert_eq!(code(&validate_suggestion_items(&[input("add", "补充", "needs_confirmation", &[7])], &pending).unwrap_err()), ErrorCode::EvidenceNotConfirmed);
        assert_eq!(validate_suggestion_items(&[input("rewrite", "主导重构", "safe", &[9])], &pending).unwrap()[0].profile_item_ids, [9]);

        let err = validate_suggestion_items(&[input("rewrite", "有效绑定", "safe", &[9]), input("rewrite", "无效绑定", "safe", &[7])], &pending).unwrap_err();
        assert_eq!((err.details["item_id"].as_i64(), err.details["profile_item_ids"].clone()), (Some(2), json!([7])));
    }

    #[test]
    fn case_03_binding_across_projects_is_rejected() {
        // 其他方向的 id 在方向内查询里缺席，与已删除同样报跨方向
        let err = validate_suggestion_items(&[input("rewrite", "主导重构", "safe", &[7, 8])], &confirmed(&[8])).unwrap_err();
        assert_eq!((code(&err), err.details["profile_item_ids"].clone(), err.details["reason"].as_str()), (ErrorCode::EvidenceCrossProject, json!([7]), Some("other_project")));
        let err = validate_suggestion_items(&[input("rewrite", "有效绑定", "safe", &[8]), input("rewrite", "跨方向绑定", "safe", &[7])], &confirmed(&[8])).unwrap_err();
        assert_eq!((err.details["item_id"].as_i64(), err.details["profile_item_ids"].clone()), (Some(2), json!([7])));
    }

    #[test]
    fn case_07_unconfirmed_items_may_be_saved_and_ids_follow_order() {
        let items = saved(&confirmed(&[7]));
        assert_eq!(items.iter().map(|i| i.suggestion_item_id).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(items.iter().map(|i| (i.action.as_str(), i.risk.as_str())).collect::<Vec<_>>(), [
            ("rewrite", "safe"),
            ("needs_confirmation", "needs_confirmation"),
            ("add", "avoid"),
        ]);
        assert!(items[1].profile_item_ids.is_empty());
        // 归一化：枚举大小写与首尾空白、绑定去重排序
        let messy = SuggestionItemInput {
            action: " Rewrite ".into(),
            suggestion: "  主导重构\n".into(),
            profile_item_ids: vec![9, 7, 9],
            risk: "SAFE".into(),
            ..input("", "", "", &[])
        };
        let items = validate_suggestion_items(&[messy], &confirmed(&[7, 9])).unwrap();
        assert_eq!((items[0].action.as_str(), items[0].risk.as_str(), items[0].suggestion.as_str()), ("rewrite", "safe", "主导重构"));
        assert_eq!(items[0].profile_item_ids, [7, 9]);
    }

    #[test]
    fn case_06_avoid_items_can_never_be_approved() {
        let items = saved(&confirmed(&[7]));
        let err = review_decisions(&items, &[], &[DecisionInput { item_id: 3, decision: "approved".into(), edited_text: None }], &confirmed(&[7])).unwrap_err();
        assert_eq!((code(&err), err.details["reason"].as_str()), (ErrorCode::Validation, Some("avoid_not_approvable")));
        // 拒绝 / 待定不受限
        let out = review_decisions(&items, &[], &[DecisionInput { item_id: 3, decision: "rejected".into(), edited_text: None }], &confirmed(&[])).unwrap();
        assert_eq!((out.len(), out[0].decision.as_str(), is_reviewed(&out)), (1, "rejected", true));
        assert_eq!(rebind(&items[2], None, vec![7], &confirmed(&[7])).unwrap_err().details["reason"], "avoid_not_approvable");
    }

    #[test]
    fn review_decisions_validate_edit_merge_and_recheck_bindings() {
        let items = saved(&confirmed(&[7]));
        let lookup = confirmed(&[7]);
        // 未知条目 / 重复 / 未知决定 / 空入参
        let err = review_decisions(&items, &[], &[DecisionInput { item_id: 9, decision: "approved".into(), edited_text: None }], &lookup).unwrap_err();
        assert_eq!((code(&err), err.details["reason"].as_str()), (ErrorCode::EvidenceMissing, Some("unknown_item")));
        let dupe = || DecisionInput { item_id: 1, decision: "approved".into(), edited_text: None };
        assert_eq!(review_decisions(&items, &[], &[dupe(), dupe()], &lookup).unwrap_err().details["reason"], "duplicate_item");
        assert_eq!(review_decisions(&items, &[], &[DecisionInput { item_id: 1, decision: "maybe".into(), edited_text: None }], &lookup).unwrap_err().details["reason"], "unknown_decision");
        assert_eq!(review_decisions(&items, &[], &[], &lookup).unwrap_err().details["reason"], "empty");
        let long = DecisionInput { item_id: 1, decision: "pending".into(), edited_text: Some("长".repeat(EDITED_TEXT_MAX_CHARS + 1)) };
        assert_eq!(review_decisions(&items, &[], &[long], &lookup).unwrap_err().details["reason"], "too_long");

        // 接受：有证据且未编辑 → 通过；无证据的条目 → 未确认
        let out = review_decisions(&items, &[], &[dupe()], &lookup).unwrap();
        assert_eq!((out.len(), out[0].item_id, out[0].decision.as_str()), (1, 1, "approved"));
        let err = review_decisions(&items, &out, &[DecisionInput { item_id: 2, decision: "approved".into(), edited_text: None }], &lookup).unwrap_err();
        assert_eq!((code(&err), err.details["reason"].as_str()), (ErrorCode::EvidenceNotConfirmed, Some("not_safe")));

        // 编辑已接受的条目：评估失效，同一批里接受 → 拒绝；只存编辑 → pending；改回原文后又可接受
        let edit = |decision: &str| DecisionInput { item_id: 1, decision: decision.into(), edited_text: Some(" 主导中台重构 ".into()) };
        let err = review_decisions(&items, &out, &[edit("approved")], &lookup).unwrap_err();
        assert_eq!((code(&err), err.details["reason"].as_str()), (ErrorCode::EvidenceStale, Some("text_changed")));
        let edited = review_decisions(&items, &out, &[edit("pending")], &lookup).unwrap();
        assert_eq!((edited[0].decision.as_str(), edited[0].edited_text.as_deref()), ("pending", Some("主导中台重构")));
        assert_eq!(code(&review_decisions(&items, &edited, &[edit("approved")], &lookup).unwrap_err()), ErrorCode::EvidenceStale);
        let revert = review_decisions(&items, &edited, &[DecisionInput { item_id: 1, decision: "approved".into(), edited_text: None }], &lookup).unwrap();
        assert_eq!(revert[0].decision.as_str(), "approved");

        // 绑定事后被拒绝 → 接受失败
        let rejected_binding = MapLookup(vec![item(7, "rejected")]);
        let err = review_decisions(&items, &[], &[dupe()], &rejected_binding).unwrap_err();
        assert_eq!((code(&err), err.details["profile_item_ids"].clone(), err.details["reason"].as_str()), (ErrorCode::EvidenceNotConfirmed, json!([7]), Some("not_confirmed")));
        assert_eq!(code(&review_decisions(&items, &[], &[dupe()], &confirmed(&[])).unwrap_err()), ErrorCode::EvidenceCrossProject);

        // 合并：未涉及的条目保留；pending 不算已审阅
        let pending = DecisionInput { item_id: 3, decision: "pending".into(), edited_text: None };
        let merged = review_decisions(&items, &out, std::slice::from_ref(&pending), &lookup).unwrap();
        assert_eq!(merged.iter().map(|d| (d.item_id, d.decision.as_str())).collect::<Vec<_>>(), [(1, "approved"), (3, "pending")]);
        assert!(!is_reviewed(&review_decisions(&items, &[], &[pending], &lookup).unwrap()));
    }

    #[test]
    fn rebind_reevaluates_and_resets_the_decision() {
        let items = saved(&confirmed(&[7]));
        let approved = approved(&items[0]);
        // 空绑定 / 未确认绑定
        assert_eq!(rebind(&items[1], None, vec![], &confirmed(&[7])).unwrap_err().details["reason"], "no_binding");
        assert_eq!(rebind(&items[1], None, vec![7], &MapLookup(vec![item(7, "pending")])).unwrap_err().details["profile_item_ids"], json!([7]));
        // 成功：风险 safe、决定回到 pending、保留编辑文本、评估哈希 = 当前生效文本
        let edited = Decision { edited_text: Some("改写后的文本".into()), ..approved };
        let out = rebind(&items[1], Some(&edited), vec![9, 9], &confirmed(&[9])).unwrap();
        assert_eq!((out.decision.as_str(), out.risk.as_deref(), out.profile_item_ids.as_deref(), out.edited_text.as_deref()), ("pending", Some("safe"), Some(&[9][..]), Some("改写后的文本")));
        assert_eq!(out.evaluated_text_hash.as_deref(), Some(text_hash("改写后的文本").as_str()));
        assert_eq!(effective_risk(&items[1], Some(&out)), "safe");
        // 评估针对的是编辑后的文本：带着同一段编辑文本接受才有效，清掉编辑（回到原文）即过期
        let revert = review_decisions(&items, std::slice::from_ref(&out), &[DecisionInput { item_id: 2, decision: "approved".into(), edited_text: None }], &confirmed(&[9])).unwrap_err();
        assert_eq!((code(&revert), revert.details["reason"].as_str()), (ErrorCode::EvidenceStale, Some("text_changed")));
        let decisions = review_decisions(&items, &[out], &[DecisionInput { item_id: 2, decision: "approved".into(), edited_text: Some("改写后的文本".into()) }], &confirmed(&[9])).unwrap();
        assert_eq!(decisions[0].decision.as_str(), "approved");
        // 接受之后再改文本又不行
        let changed = review_decisions(&items, &decisions, &[DecisionInput { item_id: 2, decision: "approved".into(), edited_text: Some("再改".into()) }], &confirmed(&[9])).unwrap_err();
        assert_eq!(code(&changed), ErrorCode::EvidenceStale);
    }

    #[test]
    fn case_05_non_factual_blocks_need_no_evidence_but_factual_do() {
        let items = saved(&confirmed(&[7]));
        let ctx = context(&items, &[]);
        let layout = vec![block("name", "heading", "张三", &[], None), block("intro", "text", "五年后端经验", &[], None), block("rule", "layout", "---", &[], None)];
        validate_content_blocks(&layout, &confirmed(&[]), &ctx, None).unwrap();
        let err = validate_content_blocks(&[block("exp", "experience", "在某公司任职", &[], None)], &confirmed(&[]), &ctx, None).unwrap_err();
        assert_eq!((code(&err), err.details["block_id"].as_str(), err.details["reason"].as_str()), (ErrorCode::EvidenceMissing, Some("exp"), Some("no_binding")));
        // 绑定未确认 / 跨方向
        let err = validate_content_blocks(&[block("exp", "experience", "在某公司任职", &[7], None)], &MapLookup(vec![item(7, "pending")]), &ctx, None).unwrap_err();
        assert_eq!((code(&err), err.details["reason"].as_str()), (ErrorCode::EvidenceNotConfirmed, Some("not_confirmed")));
        assert_eq!(code(&validate_content_blocks(&[block("exp", "experience", "在某公司任职", &[8], None)], &confirmed(&[]), &ctx, None).unwrap_err()), ErrorCode::EvidenceCrossProject);
        validate_content_blocks(&[block("exp", "experience", "在某公司任职", &[7], None)], &confirmed(&[7]), &ctx, None).unwrap();
        // 未确认的档案项只归咎于引用它的那一块：绑定已确认项的块不被别的块牵连，错误里也只列出该块自己的绑定
        let mixed = vec![block("a", "skill", "熟悉 Rust", &[7], None), block("b", "skill", "熟悉 Kafka", &[9], None)];
        let lookup = MapLookup(vec![item(7, "confirmed"), item(9, "pending")]);
        let err = validate_content_blocks(&mixed, &lookup, &ctx, None).unwrap_err();
        assert_eq!((code(&err), err.details["block_id"].as_str(), err.details["profile_item_ids"].clone()), (ErrorCode::EvidenceNotConfirmed, Some("b"), json!([9])));

        // 形状：空列表、重复 / 非法 block_id、未知类型、空文本、控制字符
        let lookup = confirmed(&[7]);
        let message = |blocks: Vec<ContentBlock>| validate_content_blocks(&blocks, &lookup, &ctx, None).unwrap_err().message;
        assert_eq!(message(vec![]), "content_blocks 不能为空");
        assert_eq!(message(vec![block("a", "heading", "x", &[], None), block("a", "text", "y", &[], None)]), "content_blocks[1].block_id 重复：a");
        assert_eq!(message(vec![block("坏 id", "heading", "x", &[], None)]), "content_blocks[0].block_id 只能由字母、数字、_、- 组成，且不超过 40 个字符");
        assert_eq!(message(vec![block("a", "hobby", "x", &[], None)]), "content_blocks[0].kind 必须是 experience / project / achievement / skill / education / cert / basic_info / heading / text / layout 之一");
        assert_eq!(message(vec![block("a", "heading", "  ", &[], None)]), "content_blocks[0].text 不能为空");
        assert_eq!(message(vec![block("a", "heading", "a\u{0}b", &[], None)]), "content_blocks[0].text 不能包含控制字符");
        assert_eq!(message(vec![block("a", "heading", &"长".repeat(BLOCK_TEXT_MAX_CHARS + 1), &[], None)]), "content_blocks[0].text 最多 4000 字");
    }

    #[test]
    fn case_08_approved_safe_suggestion_block_is_accepted_with_its_hash() {
        let items = saved(&confirmed(&[7]));
        let decisions = review_decisions(&items, &[], &[DecisionInput { item_id: 1, decision: "approved".into(), edited_text: None }], &confirmed(&[7])).unwrap();
        let ctx = context(&items, &decisions);
        let target = TailoredTarget { project_id: 1, job_id: 12, suggestion_id: 3, suggestion_revision: 2 };
        check_suggestion_target(&ctx, &target).unwrap();
        let blocks = vec![block("s1", "experience", &items[0].suggestion, &[], Some(1)), block("skill", "skill", "熟悉 Rust", &[7], None)];
        validate_content_blocks(&blocks, &confirmed(&[7]), &ctx, None).unwrap();
        // 快照冻结的是批准时的文本哈希
        let snapshot = build_evidence_snapshot(&blocks, &confirmed(&[7]), &ctx, None, "2026-12-05T00:00:00Z").unwrap();
        assert_eq!(snapshot["version"], 1);
        assert_eq!(snapshot["profile"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["profile"][0], json!({
            "id": 7, "ref": "[P-7]", "kind": "skill", "label": "项 7", "status": "confirmed",
            "content_hash": profile_content_hash(&item(7, "confirmed")),
        }));
        let entry = &snapshot["suggestions"][0];
        assert_eq!(entry["suggestion_item_id"], 1);
        assert_eq!(entry["text_sha256"], text_hash(&items[0].suggestion));
        assert_eq!(entry["decision"], "approved");
        assert_eq!(snapshot["blocks"], json!([
            { "block_id": "s1", "profile_ids": [], "suggestion_item_id": 1 },
            { "block_id": "skill", "profile_ids": [7], "suggestion_item_id": null },
        ]));

        // 接受的是编辑后的文本：块文本须逐字等于 edited_text，原文反而不再匹配
        let edited = review_decisions(&items, &decisions, &[DecisionInput { item_id: 1, decision: "pending".into(), edited_text: Some("用户改写".into()) }], &confirmed(&[7])).unwrap();
        let rebound = vec![rebind(&items[0], Some(&edited[0]), vec![7], &confirmed(&[7])).unwrap()];
        let decisions = review_decisions(&items, &rebound, &[DecisionInput { item_id: 1, decision: "approved".into(), edited_text: Some("用户改写".into()) }], &confirmed(&[7])).unwrap();
        let ctx = context(&items, &decisions);
        let edited_blocks = vec![block("s1", "experience", "用户改写", &[], Some(1)), block("skill", "skill", "熟悉 Rust", &[7], None)];
        validate_content_blocks(&edited_blocks, &confirmed(&[7]), &ctx, None).unwrap();
        let err = validate_content_blocks(&blocks, &confirmed(&[7]), &ctx, None).unwrap_err();
        assert_eq!((code(&err), err.details["reason"].as_str()), (ErrorCode::EvidenceStale, Some("text_hash")));
        assert_eq!((err.details["expected_sha256"].as_str(), err.details["actual_sha256"].as_str()), (Some(text_hash("用户改写")).as_deref(), Some(text_hash(&items[0].suggestion)).as_deref()));
        let snapshot = build_evidence_snapshot(&edited_blocks, &confirmed(&[7]), &ctx, None, "2026-12-05T00:00:00Z").unwrap();
        assert_eq!(snapshot["suggestions"][0]["text_sha256"], text_hash("用户改写"));
        assert_eq!((snapshot["suggestions"][0]["risk"].as_str(), snapshot["suggestions"][0]["profile_item_ids"].clone()), (Some("safe"), json!([7])));
    }

    #[test]
    fn case_09_suggestion_sources_must_be_approved_and_safe() {
        let items = saved(&confirmed(&[7]));
        let ctx = context(&items, &[]);
        // 以第 n 条建议为来源的块
        let one = |n: i32| vec![block("s1", "experience", &items[n as usize - 1].suggestion, &[], Some(n))];
        // 未决定 / 待定 / 已拒绝 → 未确认
        let err = validate_content_blocks(&one(1), &confirmed(&[7]), &ctx, None).unwrap_err();
        assert_eq!((code(&err), err.details["reason"].as_str(), err.details["decision"].as_str(), err.details["block_id"].as_str()), (ErrorCode::EvidenceNotConfirmed, Some("not_approved"), Some("pending"), Some("s1")));
        let rejected = vec![Decision { item_id: 1, decision: "rejected".into(), ..approved(&items[0]) }];
        assert_eq!(validate_content_blocks(&one(1), &confirmed(&[7]), &context(&items, &rejected), None).unwrap_err().details["decision"], "rejected");
        // 无证据的条目即使被写成 approved 也不行
        let forced = vec![approved(&items[1])];
        let err = validate_content_blocks(&one(2), &confirmed(&[7]), &context(&items, &forced), None).unwrap_err();
        assert_eq!((code(&err), err.details["reason"].as_str(), err.details["risk"].as_str()), (ErrorCode::EvidenceNotConfirmed, Some("not_safe"), Some("needs_confirmation")));
        // avoid 同理
        let err = validate_content_blocks(&one(3), &confirmed(&[7]), &context(&items, &[approved(&items[2])]), None).unwrap_err();
        assert_eq!((code(&err), err.details["reason"].as_str()), (ErrorCode::Validation, Some("avoid_not_approvable")));
        // 未知条目
        let err = validate_content_blocks(&[block("s1", "experience", "x", &[], Some(9))], &confirmed(&[7]), &ctx, None).unwrap_err();
        assert_eq!((code(&err), err.details["suggestion_item_id"].as_i64(), err.details["reason"].as_str()), (ErrorCode::EvidenceMissing, Some(9), Some("unknown_item")));
        assert_eq!(err.details["block_id"], "s1");
        // 绑定事后不再确认
        let ok = vec![approved(&items[0])];
        let err = validate_content_blocks(&one(1), &MapLookup(vec![item(7, "rejected")]), &context(&items, &ok), None).unwrap_err();
        assert_eq!((code(&err), err.details["reason"].as_str(), err.details["profile_item_ids"].clone()), (ErrorCode::EvidenceNotConfirmed, Some("not_confirmed"), json!([7])));
        // 被删除 / 其他方向同样如此
        assert_eq!(code(&validate_content_blocks(&one(1), &confirmed(&[]), &context(&items, &ok), None).unwrap_err()), ErrorCode::EvidenceCrossProject);
    }

    #[test]
    fn case_10_suggestion_must_match_project_job_and_revision() {
        let items = saved(&confirmed(&[7]));
        let ctx = context(&items, &[]);
        let target = TailoredTarget { project_id: 1, job_id: 12, suggestion_id: 3, suggestion_revision: 2 };
        let err = check_suggestion_target(&SuggestionContext { project_id: 2, ..ctx }, &target).unwrap_err();
        assert_eq!((code(&err), err.details["reason"].as_str()), (ErrorCode::EvidenceCrossProject, Some("other_project")));
        let err = check_suggestion_target(&SuggestionContext { job_id: 13, ..ctx }, &target).unwrap_err();
        assert_eq!((code(&err), err.details["reason"].as_str(), err.details["field"].as_str()), (ErrorCode::Validation, Some("job_mismatch"), Some("suggestion_id")));
        let err = check_suggestion_target(&SuggestionContext { revision: 3, ..ctx }, &target).unwrap_err();
        assert_eq!((code(&err), err.details["expected_revision"].as_i64(), err.details["current_revision"].as_i64()), (ErrorCode::EvidenceStale, Some(2), Some(3)));
        assert_eq!(check_suggestion_target(&SuggestionContext { suggestion_id: 4, ..ctx }, &target).unwrap_err().code, ErrorCode::Internal);
    }

    #[test]
    fn case_11_edited_suggestion_text_is_stale() {
        let items = saved(&confirmed(&[7]));
        let decisions = vec![approved(&items[0])];
        let ctx = context(&items, &decisions);
        let err = validate_content_blocks(&[block("s1", "experience", "被改过的文本", &[], Some(1))], &confirmed(&[7]), &ctx, None).unwrap_err();
        assert_eq!((code(&err), err.details["reason"].as_str(), err.details["block_id"].as_str(), err.details["suggestion_item_id"].as_i64()), (ErrorCode::EvidenceStale, Some("text_hash"), Some("s1"), Some(1)));
        assert_eq!((err.details["expected_sha256"].as_str(), err.details["actual_sha256"].as_str()), (Some(text_hash(&items[0].suggestion)).as_deref(), Some(text_hash("被改过的文本")).as_deref()));
        // 标点差异同样算改动；首尾空白在解析时归一化，不算
        let punctuated = format!("{}。", items[0].suggestion);
        assert_eq!(code(&validate_content_blocks(&[block("s1", "experience", &punctuated, &[], Some(1))], &confirmed(&[7]), &ctx, None).unwrap_err()), ErrorCode::EvidenceStale);
        let padded = format!("{} ", items[0].suggestion);
        validate_content_blocks(&[block("s1", "experience", &padded, &[], Some(1))], &confirmed(&[7]), &ctx, None).unwrap();
    }

    #[test]
    fn case_04_edited_blocks_must_be_rebound_and_unchanged_ones_are_frozen() {
        let items = saved(&confirmed(&[7]));
        let decisions = vec![approved(&items[0])];
        let ctx = context(&items, &decisions);
        let prev = vec![
            block("title", "heading", "张三", &[], None),
            block("exp", "experience", "在某公司任职三年", &[7], None),
            block("s1", "experience", &items[0].suggestion, &[], Some(1)),
        ];
        // 只改标题：其余块与上一版相同 → 即使档案项已不再确认也通过
        let edited = vec![block("title", "heading", "张三 · 后端", &[], None), prev[1].clone(), prev[2].clone()];
        validate_content_blocks(&edited, &MapLookup(vec![item(7, "pending")]), &ctx, Some(&prev)).unwrap();
        // Agent 生成（没有上一版）时同一份内容严格校验 → 拒绝
        assert_eq!(code(&validate_content_blocks(&edited, &MapLookup(vec![item(7, "pending")]), &ctx, None).unwrap_err()), ErrorCode::EvidenceNotConfirmed);
        // 改动事实型块却没有绑定 → 缺证据；带上有效绑定 → 通过
        let changed = vec![prev[0].clone(), block("exp", "experience", "在某公司任职五年", &[], None), prev[2].clone()];
        let err = validate_content_blocks(&changed, &confirmed(&[7]), &ctx, Some(&prev)).unwrap_err();
        assert_eq!((code(&err), err.details["block_id"].as_str(), err.details["reason"].as_str()), (ErrorCode::EvidenceMissing, Some("exp"), Some("no_binding")));
        let rebound = vec![prev[0].clone(), block("exp", "experience", "在某公司任职五年", &[7], None), prev[2].clone()];
        validate_content_blocks(&rebound, &confirmed(&[7]), &ctx, Some(&prev)).unwrap();
        // 改动建议来源块的文本 → 过期；改动非事实型块不需要证据
        let stale = vec![prev[0].clone(), prev[1].clone(), block("s1", "experience", "改写", &[], Some(1))];
        assert_eq!(code(&validate_content_blocks(&stale, &confirmed(&[7]), &ctx, Some(&prev)).unwrap_err()), ErrorCode::EvidenceStale);
        // 新增事实型块同样需要证据
        let added = vec![prev[0].clone(), prev[1].clone(), prev[2].clone(), block("new", "skill", "熟悉 Kafka", &[], None)];
        assert_eq!(code(&validate_content_blocks(&added, &confirmed(&[7]), &ctx, Some(&prev)).unwrap_err()), ErrorCode::EvidenceMissing);
        // 重排不影响：相同块换位置仍视为未变动
        let reordered = vec![prev[2].clone(), prev[0].clone(), prev[1].clone()];
        validate_content_blocks(&reordered, &MapLookup(vec![item(7, "pending")]), &ctx, Some(&prev)).unwrap();
    }

    #[test]
    fn case_12_snapshot_freezes_evidence_for_unchanged_blocks() {
        let items = saved(&confirmed(&[7]));
        let decisions = vec![approved(&items[0])];
        let ctx = context(&items, &decisions);
        let blocks = vec![block("title", "heading", "张三", &[], None), block("exp", "experience", "在某公司任职", &[7], None), block("s1", "experience", &items[0].suggestion, &[], Some(1))];
        let first = build_evidence_snapshot(&blocks, &confirmed(&[7]), &ctx, None, "2026-12-05T00:00:00Z").unwrap();

        // 之后：档案项 7 被拒绝、建议被重新生成（新版本、条目 1 文本变了）并重新批准
        let mut regenerated = items.clone();
        regenerated[0].suggestion = "全新版本的建议文本".into();
        let ctx2 = SuggestionContext { revision: 3, items: &regenerated, ..ctx };
        // 用户只改了标题：未变动块的证据沿用首版快照
        let edited = vec![block("title", "heading", "张三 · 后端", &[], None), blocks[1].clone(), blocks[2].clone()];
        let second = build_evidence_snapshot(&edited, &MapLookup(vec![item(7, "rejected")]), &ctx2, Some((&blocks, &first)), "2026-12-06T00:00:00Z").unwrap();
        assert_eq!(second["built_at"], "2026-12-06T00:00:00Z");
        assert_eq!(second["profile"], first["profile"]);
        assert_eq!(second["suggestions"], first["suggestions"]);
        assert_eq!(second["blocks"], first["blocks"]);
        // 历史简历自己读到的快照不受影响（库里的 JSON 原样）
        assert_ne!(first["suggestions"][0]["revision"], ctx2.revision);

        // 改动的块按当前库重建：新绑定的档案项进入快照，绑定的状态以保存当时为准
        let fresh = vec![blocks[0].clone(), block("exp", "experience", "在某公司任职五年", &[9], None), blocks[2].clone()];
        let third = build_evidence_snapshot(&fresh, &confirmed(&[9]), &ctx2, Some((&blocks, &first)), "2026-12-07T00:00:00Z").unwrap();
        assert_eq!(third["profile"].as_array().unwrap().iter().map(|p| p["id"].as_i64().unwrap()).collect::<Vec<_>>(), [9]);
        assert_eq!(third["suggestions"], first["suggestions"]);
        assert_eq!(third["blocks"][1]["profile_ids"], json!([9]));
    }

    #[test]
    fn content_block_bindings_are_deduplicated_before_validation() {
        let parsed = ContentBlock::from_json(&json!({
            "block_id": "exp", "kind": "experience", "text": "五年经验", "profile_item_ids": vec![7; BINDINGS_MAX + 1],
        }))
        .unwrap();
        assert_eq!(parsed.profile_item_ids, [7]);
        let items = saved(&confirmed(&[7]));
        validate_content_blocks(std::slice::from_ref(&parsed), &confirmed(&[7]), &context(&items, &[]), None).unwrap();
        assert!(same_block(&block("exp", "experience", "五年经验", &[7, 7], None), &parsed));

        let too_many = ContentBlock::from_json(&json!({
            "block_id": "exp", "kind": "experience", "text": "五年经验",
            "profile_item_ids": (1..=(BINDINGS_MAX as i64 + 1)).collect::<Vec<_>>(),
        }))
        .unwrap();
        let err = validate_content_blocks(&[too_many], &confirmed(&[]), &context(&items, &[]), None).unwrap_err();
        assert_eq!((code(&err), err.details["reason"].as_str()), (ErrorCode::Validation, Some("too_many")));
    }

    #[test]
    fn json_parsing_normalises_and_hashes_on_the_server() {
        let parsed = SuggestionItemInput::from_json(&json!({ "action": "rewrite", "suggestion": "x", "risk": "safe", "profile_item_ids": ["7", 8], "jd_quote": null })).unwrap();
        assert_eq!((parsed.profile_item_ids.clone(), parsed.original.as_str(), parsed.jd_quote.as_str()), (vec![7, 8], "", ""));
        for (bad, message) in [
            (json!("x"), "items 的每一项必须是对象"),
            (json!({ "action": 1, "suggestion": "x", "risk": "safe" }), "items 的每一项里 action 必须是字符串"),
            (json!({ "action": "add", "suggestion": "x", "risk": "safe", "profile_item_ids": "7" }), "profile_item_ids 必须是正整数数组"),
            (json!({ "action": "add", "suggestion": "x", "risk": "safe", "profile_item_ids": [0] }), "profile_item_ids 必须是正整数数组"),
        ] {
            assert_eq!(SuggestionItemInput::from_json(&bad).unwrap_err().message, message, "{bad}");
        }

        let d = DecisionInput::from_json(&json!({ "item_id": "2", "decision": "approved" })).unwrap();
        assert_eq!((d.item_id, d.edited_text.is_none()), (2, true));
        assert_eq!(DecisionInput::from_json(&json!({ "item_id": 0, "decision": "approved" })).unwrap_err().message, "decisions 的每一项都需要正整数 item_id");
        assert_eq!(DecisionInput::from_json(&json!({ "item_id": 1 })).unwrap_err().message, "decisions 的每一项都需要 decision");
        assert_eq!(DecisionInput::from_json(&json!({ "item_id": 1, "decision": "approved", "edited_text": 3 })).unwrap_err().message, "edited_text 必须是字符串");

        let b = ContentBlock::from_json(&json!({ "block_id": " exp-1 ", "kind": "experience", "text": " 第一行\r\n第二行 ", "profile_item_ids": [9, 7, 9], "suggestion_item_id": 2, "content_hash": "客户端自报" })).unwrap();
        assert_eq!((b.block_id.as_str(), b.text.as_str(), b.profile_item_ids.clone(), b.suggestion_item_id), ("exp-1", "第一行\n第二行", vec![7, 9], Some(2)));
        assert_eq!(b.content_hash, text_hash("第一行\n第二行"));
        assert_eq!(ContentBlock::from_json(&json!({ "block_id": "a", "kind": "text", "text": "x" })).unwrap().content_hash, text_hash("x"));
        for (bad, message) in [
            (json!("x"), "content_blocks 的每一块必须是对象"),
            (json!({ "block_id": "a", "text": "x" }), "content_blocks 的每一块都需要字符串 kind"),
            (json!({ "block_id": "a", "kind": "text" }), "content_blocks 的每一块都需要字符串 text"),
            (json!({ "block_id": "a", "kind": "text", "text": "x", "suggestion_item_id": "abc" }), "suggestion_item_id 必须是正整数"),
        ] {
            assert_eq!(ContentBlock::from_json(&bad).unwrap_err().message, message, "{bad}");
        }

        // 库里读回的条目 / 决定 tolerate 缺省字段；档案项哈希与来源转换
        let stored: Vec<SuggestionItem> = serde_json::from_value(json!([{ "suggestion_item_id": 1, "action": "add", "original": "", "suggestion": "x", "jd_quote": "", "profile_item_ids": [], "risk": "safe" }])).unwrap();
        assert_eq!(stored[0].suggestion_item_id, 1);
        let decisions: Vec<Decision> = serde_json::from_value(json!([{ "item_id": 1, "decision": "pending" }])).unwrap();
        assert_eq!(decisions[0].edited_text, None);
        assert_eq!(profile_content_hash(&item(7, "confirmed")), sha256_hex("项 7\n{\"k\":7}".as_bytes()));
        let row = ProfileItemRow {
            id: 7,
            project_id: 1,
            resume_id: None,
            resume_version: None,
            kind: "skill".into(),
            label: "Rust".into(),
            detail: json!({ "b": 1, "a": 2 }),
            proficiency: None,
            source: "manual".into(),
            source_quote: None,
            source_ref: json!({}),
            status: "confirmed".into(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let converted: EvidenceItem = row.into();
        assert_eq!((converted.id, converted.status.as_str(), converted.detail), (7, "confirmed", json!({ "b": 1, "a": 2 })));
        assert_eq!(profile_ref(7), "[P-7]");
        assert_eq!(profile_refs(&[7, 11]), ["[P-7]", "[P-11]"]);
        assert!((FACTUAL_KINDS.iter().all(|k| is_factual(k)) && NON_FACTUAL_KINDS.iter().all(|k| !is_factual(k))));
        assert_eq!(BLOCK_KINDS.len(), 10);
    }
}
