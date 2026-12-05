//! 档案项服务（ARCH §7.8、§10.7；PRD F-03-03 / F-03-04 / F-03-06）：REST 与 MCP 共用的增改查、状态流转、合并与拆分，
//! 以及简历解析项的批量写入（MCP `upsert_profile_items`：逐项校验 + 原文定位 + 同键更新 / 跳过）。
//! 状态机 `pending → confirmed | rejected`，`rejected` 可恢复为 pending；编辑已确认 / 已拒绝项的内容 → 回到 pending（D10）。
//! 所有写操作都经 [`mutate_hook`]：审计 `profile.item.<via>` + 发布 `profile.updated{reason, counts}`。
//! 服务端不信任调用方自报的来源：手动项的录入人与时间由服务端填写，简历项的 `source_ref` 由服务端在原文中定位，联系方式一律拒收。

use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json};

use crate::bus::KIND_PROFILE_UPDATED;
use crate::error::AppError;
use crate::resumes::parser::locate_quote;
use crate::state::AppState;
use crate::storage::repos::profile::{
    IDS_MAX, ITEM_STATUSES, NewProfileItem, PROFICIENCIES, PROFILE_KINDS, ProfileCounts, ProfileFilter,
    ProfileItemRepo, ProfileItemRow,
};
use crate::storage::repos::resumes::ResumeRepo;
use crate::util::now_iso;

/// 分页 `(上限, 缺省页长)`：REST 供界面，MCP `get_profile` 供对话（D6：缺省 50、上限 200）。
pub const REST_LIMITS: (u64, u64) = (200, 50);
pub const MCP_LIMITS: (u64, u64) = (200, 50);
pub const LABEL_MAX_CHARS: usize = 200;
pub const DETAIL_MAX_BYTES: usize = 8 * 1024;
/// 简历原文引用的长度范围（字符）：太短无法稳定定位，太长等于整段照搬。
pub const QUOTE_CHARS: (usize, usize) = (10, 2000);
/// 拆分一次产生的部分数范围。
pub const SPLIT_PARTS: (usize, usize) = (2, 10);
/// 来源：简历解析（MCP `upsert_profile_items`）/ 用户手动录入 / 对话中用户确认。
pub const SOURCES: [&str; 3] = ["resume", "manual", "conversation"];

pub const PENDING: &str = "pending";
pub const CONFIRMED: &str = "confirmed";
pub const REJECTED: &str = "rejected";

/// 联系方式键（去符号、小写）：档案只描述能力与经历，不保存手机 / 邮箱 / 微信 / 地址 / 证件号（PRD §5.2）。
const CONTACT_KEYS: [&str; 14] = [
    "phone",
    "mobile",
    "tel",
    "telephone",
    "email",
    "mail",
    "wechat",
    "weixin",
    "qq",
    "address",
    "idcard",
    "idnumber",
    "contact",
    "emergency",
];
const CONTACT_MESSAGE: &str = "档案不保存联系方式（手机 / 邮箱 / 微信 / 地址 / 证件号），请去掉后再提交";

/// 档案项视图（REST / MCP 共用）。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ProfileItemView {
    pub id: i64,
    /// 稳定引用 `[P-<id>]`：对话与岗位评估用它指代档案项。
    pub r#ref: String,
    pub project_id: i64,
    pub resume_id: Option<i64>,
    pub resume_version: Option<i32>,
    pub kind: String,
    pub label: String,
    pub detail: Value,
    pub proficiency: Option<String>,
    pub source: String,
    pub source_quote: Option<String>,
    pub source_ref: Value,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

impl From<ProfileItemRow> for ProfileItemView {
    fn from(row: ProfileItemRow) -> Self {
        Self {
            r#ref: format!("[P-{}]", row.id),
            id: row.id,
            project_id: row.project_id,
            resume_id: row.resume_id,
            resume_version: row.resume_version,
            kind: row.kind,
            label: row.label,
            detail: row.detail,
            proficiency: row.proficiency,
            source: row.source,
            source_quote: row.source_quote,
            source_ref: row.source_ref,
            status: row.status,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

/// 新建档案项的入参（状态固定为 pending）。
#[derive(Debug, Clone, PartialEq)]
pub struct NewItem {
    /// [`PROFILE_KINDS`] 之一。
    pub kind: String,
    pub label: String,
    /// 结构化详情，形状由技能按类型约定；服务端只要求是对象、不超过 [`DETAIL_MAX_BYTES`]、不含联系方式。
    pub detail: Value,
    /// 仅 `skill` 可设，取值 [`PROFICIENCIES`]。
    pub proficiency: Option<String>,
    /// [`SOURCES`] 之一。
    pub source: String,
    /// 简历来源必填：简历原文的连续片段（10–2000 字）。
    pub source_quote: Option<String>,
    /// 来源定位：简历项 `{resume_id, version, start, end}` 由录入方在原文中定位后生成；对话项 `{pi_session_id, message_id}`；
    /// 手动项忽略（服务端填 `{by:"user", at}`）。
    pub source_ref: Value,
    /// 简历来源必填，且必须属于本方向。
    pub resume_id: Option<i64>,
}

impl NewItem {
    /// 从 JSON 解析（REST 请求体 / MCP `upsert_profile_items` 的一项）：`source` 缺省 `manual`；
    /// `source_quote` / `source_ref` / `resume_id` 可省略。字段取值是否合法由 [`validate_new`] 把关。
    pub fn from_json(v: &Value) -> Result<Self, AppError> {
        let obj = v.as_object().ok_or_else(|| AppError::validation("档案项必须是对象"))?;
        let text = |key: &str| match obj.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(AppError::validation(format!("{key} 必须是字符串"))),
        };
        let detail = match obj.get("detail") {
            Some(d @ Value::Object(_)) => d.clone(),
            None | Some(Value::Null) => Value::Null,
            Some(_) => return Err(AppError::validation("detail 必须是对象")),
        };
        let source_ref = match obj.get("source_ref") {
            Some(r @ Value::Object(_)) => r.clone(),
            None | Some(Value::Null) => Value::Null,
            Some(_) => return Err(AppError::validation("source_ref 必须是对象")),
        };
        let resume_id = match obj.get("resume_id") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let parsed = match v {
                    Value::Number(n) => n.as_i64(),
                    Value::String(s) => s.trim().parse().ok(),
                    _ => None,
                };
                Some(parsed.filter(|id| *id > 0).ok_or_else(|| AppError::validation("resume_id 必须是正整数"))?)
            }
        };
        Ok(Self {
            kind: text("kind")?.unwrap_or_default(),
            label: text("label")?.unwrap_or_default(),
            detail,
            proficiency: text("proficiency")?,
            source: text("source")?.unwrap_or_else(|| "manual".to_owned()),
            source_quote: text("source_quote")?,
            source_ref,
            resume_id,
        })
    }
}

/// 新建 / 合并 / 拆分共用的校验：类型、标题、详情、熟练度、来源规则、联系方式。不访问数据库。
pub fn validate_new(item: &NewItem) -> Result<(), AppError> {
    let kind = item.kind.trim();
    if !PROFILE_KINDS.contains(&kind) {
        return Err(AppError::validation(format!("kind 必须是 {} 之一", PROFILE_KINDS.join(" / "))));
    }
    let label = item.label.trim();
    if label.is_empty() {
        return Err(AppError::validation("label 不能为空"));
    }
    if label.chars().count() > LABEL_MAX_CHARS {
        return Err(AppError::validation(format!("label 最多 {LABEL_MAX_CHARS} 字")));
    }
    if label.chars().any(char::is_control) {
        return Err(AppError::validation("label 不能包含控制字符"));
    }
    if !item.detail.is_object() {
        return Err(AppError::validation("detail 必须是对象"));
    }
    if item.detail.to_string().len() > DETAIL_MAX_BYTES {
        return Err(AppError::validation(format!("detail 不能超过 {DETAIL_MAX_BYTES} 字节")));
    }
    if let Some(p) = item.proficiency.as_deref().map(str::trim) {
        if kind != "skill" {
            return Err(AppError::validation("只有 skill 类型可以设置 proficiency"));
        }
        if !PROFICIENCIES.contains(&p) {
            return Err(AppError::validation(format!("proficiency 必须是 {} 之一", PROFICIENCIES.join(" / "))));
        }
    }
    let source = item.source.trim();
    if !SOURCES.contains(&source) {
        return Err(AppError::validation(format!("source 必须是 {} 之一", SOURCES.join(" / "))));
    }
    match source {
        "resume" => {
            if item.resume_id.is_none() {
                return Err(AppError::validation("简历来源的档案项必须指定 resume_id"));
            }
            let quote_chars = item.source_quote.as_deref().map(str::trim).unwrap_or_default().chars().count();
            if !(QUOTE_CHARS.0..=QUOTE_CHARS.1).contains(&quote_chars) {
                return Err(AppError::validation(format!(
                    "source_quote 必须是简历原文中 {}–{} 字的连续片段",
                    QUOTE_CHARS.0, QUOTE_CHARS.1
                )));
            }
        }
        "conversation" => {
            let has = |k: &str| item.source_ref.get(k).and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
            if !has("pi_session_id") || !has("message_id") {
                return Err(AppError::validation(
                    "对话来源的档案项必须在 source_ref 中提供 pi_session_id 与 message_id",
                ));
            }
        }
        _ => {}
    }
    for (field, text) in [("label", Some(label)), ("source_quote", item.source_quote.as_deref())] {
        if let Some(kind) = text.and_then(text_contact) {
            return Err(contact_error(field, kind));
        }
    }
    if let Some(kind) = value_contact(&item.detail) {
        return Err(contact_error("detail", &kind));
    }
    Ok(())
}

fn contact_error(field: &str, kind: &str) -> AppError {
    AppError::validation(CONTACT_MESSAGE)
        .with_details(json!({ "field": field, "reason": "contact_info", "kind": kind }))
}

/// 文本里的联系方式：中国大陆手机号（`1[3-9]` 开头的 11 位连续数字）或邮箱。
fn text_contact(text: &str) -> Option<&'static str> {
    let chars: Vec<char> = text.chars().collect();
    let mobile =
        chars.windows(11).any(|w| w[0] == '1' && ('3'..='9').contains(&w[1]) && w.iter().all(|c| c.is_ascii_digit()));
    mobile.then_some("phone").or_else(|| text.split_whitespace().any(is_email).then_some("email"))
}

fn is_email(token: &str) -> bool {
    let Some((local, domain)) = token.split_once('@') else {
        return false;
    };
    let domain = domain.trim_end_matches(|c: char| !c.is_alphanumeric());
    !local.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.')
}

/// 递归检查 JSON 的键名与字符串值；命中返回 `phone` / `email` 或命中的键名。
fn value_contact(v: &Value) -> Option<String> {
    match v {
        Value::Object(map) => map.iter().find_map(|(k, v)| {
            let key: String = k.chars().filter(|c| !matches!(c, '-' | '_' | ' ')).collect::<String>().to_lowercase();
            CONTACT_KEYS.contains(&key.as_str()).then(|| key.clone()).or_else(|| value_contact(v))
        }),
        Value::Array(items) => items.iter().find_map(value_contact),
        Value::String(s) => text_contact(s).map(str::to_owned),
        _ => None,
    }
}

/// 校验并归一化：各字段去首尾空白；手动项的 `source_ref` 由服务端填 `{by:"user", at}`，不信任调用方自报。
pub(crate) fn prepared(mut item: NewItem, ts: &str) -> Result<NewItem, AppError> {
    validate_new(&item)?;
    item.kind = item.kind.trim().to_owned();
    item.label = item.label.trim().to_owned();
    item.source = item.source.trim().to_owned();
    if let Some(p) = &item.proficiency {
        item.proficiency = Some(p.trim().to_owned());
    }
    if let Some(q) = &item.source_quote {
        item.source_quote = Some(q.trim().to_owned());
    }
    if item.source == "manual" {
        item.source_ref = json!({ "by": "user", "at": ts });
    }
    Ok(item)
}

fn to_new(project_id: i64, item: &NewItem) -> NewProfileItem {
    NewProfileItem {
        project_id,
        resume_id: item.resume_id,
        kind: item.kind.clone(),
        label: item.label.clone(),
        detail: item.detail.clone(),
        proficiency: item.proficiency.clone(),
        source: item.source.clone(),
        source_quote: item.source_quote.clone(),
        source_ref: item.source_ref.clone(),
    }
}

/// 在 `source_ref` 里记一笔来源关系（`merged_from` / `split_from`）；不是对象时先换成空对象。
fn record_origin(source_ref: &mut Value, key: &str, ids: Value) {
    if !source_ref.is_object() {
        *source_ref = json!({});
    }
    source_ref.as_object_mut().expect("上一行已保证是对象").insert(key.to_owned(), ids);
}

/// 写操作的入口；也是审计动作与 `profile.updated` 的 `reason`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    Create,
    Update,
    Confirm,
    Reject,
    Merge,
    Split,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Update => "update",
            Self::Confirm => "confirm",
            Self::Reject => "reject",
            Self::Merge => "merge",
            Self::Split => "split",
        }
    }

    fn action(self) -> String {
        format!("profile.item.{}", self.as_str())
    }
}

/// 写操作收尾：审计一条 `profile.item.<via>`，发布 `profile.updated{reason, counts}` 让档案页刷新，
/// 再安排一次去抖的岗位重评（ADR-013 方案 b：任何变更都可能改变已确认画像，进而改变全库粗评分）。
async fn mutate_hook(
    state: &AppState,
    project_id: i64,
    via: Via,
    target: Option<i64>,
    detail: Value,
    counts: ProfileCounts,
) -> Result<(), AppError> {
    state
        .audit
        .record(&via.action(), target.map(|id| id.to_string()).as_deref(), Some(project_id), None, "ok", detail)
        .await?;
    state.bus.publish(KIND_PROFILE_UPDATED, Some(project_id), json!({ "reason": via, "counts": counts }));
    state.rescore.schedule(state, project_id);
    Ok(())
}

/// 新建一个 pending 档案项。
pub async fn create(state: &AppState, project_id: i64, item: NewItem) -> Result<ProfileItemView, AppError> {
    let ts = now_iso();
    let item = prepared(item, &ts)?;
    let out = state
        .db
        .with_conn(move |c| -> rusqlite::Result<Result<(ProfileItemRow, ProfileCounts), AppError>> {
            // 简历来源：版本必须属于本方向（他方向与不存在同样视为不存在）
            if let Some(resume_id) = item.resume_id
                && ResumeRepo::get(c, project_id, resume_id)?.is_none()
            {
                return Ok(Err(AppError::not_found("简历不存在")));
            }
            let id = ProfileItemRepo::insert(c, &to_new(project_id, &item), &ts)?;
            let row = ProfileItemRepo::get(c, project_id, id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            Ok(Ok((row, ProfileItemRepo::counts(c, project_id)?)))
        })
        .await?;
    let (row, counts) = out?;
    let detail = json!({ "id": row.id, "kind": row.kind, "source": row.source });
    mutate_hook(state, project_id, Via::Create, Some(row.id), detail, counts).await?;
    Ok(row.into())
}

pub async fn get(state: &AppState, project_id: i64, id: i64) -> Result<ProfileItemView, AppError> {
    let row = state
        .db
        .with_conn(move |c| ProfileItemRepo::get(c, project_id, id))
        .await?
        .ok_or_else(|| AppError::not_found("档案项不存在"))?;
    Ok(row.into())
}

/// 一页列表 + 三种状态的计数。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ProfilePage {
    pub items: Vec<ProfileItemView>,
    pub next_cursor: Option<String>,
    pub counts: ProfileCounts,
}

pub async fn list(state: &AppState, project_id: i64, filter: &ProfileFilter) -> Result<ProfilePage, AppError> {
    let queried = filter.clone();
    let (rows, counts) = state
        .db
        .with_conn(move |c| {
            Ok((ProfileItemRepo::list(c, project_id, &queried)?, ProfileItemRepo::counts(c, project_id)?))
        })
        .await?;
    Ok(page(rows, counts, filter))
}

/// 仓储多取的一行只用来判断是否还有下一页；游标 = `<kind>|<最后一条 id>`（未按类型筛选时 kind 记作 `-`）。
pub fn page(rows: Vec<ProfileItemRow>, counts: ProfileCounts, filter: &ProfileFilter) -> ProfilePage {
    let mut rows = rows;
    let has_more = rows.len() > filter.limit;
    rows.truncate(filter.limit);
    let next_cursor =
        has_more.then(|| rows.last().map(|r| format!("{}|{}", filter.kind.as_deref().unwrap_or("-"), r.id))).flatten();
    ProfilePage { items: rows.into_iter().map(Into::into).collect(), next_cursor, counts }
}

/// 编辑入参：缺省的字段保持不变；`proficiency: null` 表示清除。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProfilePatch {
    pub label: Option<String>,
    pub detail: Option<Value>,
    pub proficiency: Option<Option<String>>,
    /// 只接受 `pending`：把已拒绝的项恢复为待确认（已确认项不能直接退回，编辑内容即可）。
    pub status: Option<String>,
}

impl ProfilePatch {
    pub fn from_json(v: &Value) -> Result<Self, AppError> {
        let obj = v.as_object().ok_or_else(|| AppError::validation("请求体必须是对象"))?;
        if !obj.keys().any(|k| matches!(k.as_str(), "label" | "detail" | "proficiency" | "status")) {
            return Err(AppError::validation("至少提供 label / detail / proficiency / status 之一"));
        }
        let label = match obj.get("label") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return Err(AppError::validation("label 必须是字符串")),
        };
        let detail = match obj.get("detail") {
            None | Some(Value::Null) => None,
            Some(d @ Value::Object(_)) => Some(d.clone()),
            Some(_) => return Err(AppError::validation("detail 必须是对象")),
        };
        let proficiency = match obj.get("proficiency") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(s)) => Some(Some(s.clone())),
            Some(_) => return Err(AppError::validation("proficiency 必须是字符串或 null")),
        };
        let status = match obj.get("status") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s == PENDING => Some(PENDING.to_owned()),
            Some(_) => return Err(AppError::validation("status 只接受 pending（恢复已拒绝的项）")),
        };
        Ok(Self { label, detail, proficiency, status })
    }

    fn is_empty(&self) -> bool {
        self.label.is_none() && self.detail.is_none() && self.proficiency.is_none() && self.status.is_none()
    }
}

/// 编辑一项：合并后的内容按新建规则重新校验；内容有改动的非 pending 项回到 pending（D10）。
pub async fn patch(
    state: &AppState,
    project_id: i64,
    id: i64,
    patch: ProfilePatch,
) -> Result<ProfileItemView, AppError> {
    if patch.is_empty() {
        return Err(AppError::validation("至少提供 label / detail / proficiency / status 之一"));
    }
    let ts = now_iso();
    let out = state
        .db
        .with_conn(move |c| -> rusqlite::Result<Result<(ProfileItemRow, ProfileCounts, Value), AppError>> {
            let Some(row) = ProfileItemRepo::get(c, project_id, id)? else {
                return Ok(Err(AppError::not_found("档案项不存在")));
            };
            if patch.status.is_some() && row.status != REJECTED {
                return Ok(Err(AppError::validation("只有已拒绝的档案项可以恢复为待确认")
                    .with_details(json!({ "field": "status", "reason": "not_rejected", "current": row.status }))));
            }
            let mut changed = Vec::new();
            if patch.label.is_some() {
                changed.push("label");
            }
            if patch.detail.is_some() {
                changed.push("detail");
            }
            if patch.proficiency.is_some() {
                changed.push("proficiency");
            }
            let merged = NewItem {
                kind: row.kind.clone(),
                label: patch.label.clone().unwrap_or_else(|| row.label.clone()),
                detail: patch.detail.clone().unwrap_or_else(|| row.detail.clone()),
                proficiency: patch.proficiency.clone().unwrap_or_else(|| row.proficiency.clone()),
                source: row.source.clone(),
                source_quote: row.source_quote.clone(),
                // `prepared` 对 manual 来源会重写 source_ref；编辑不动来源，这里只借用它的校验与归一化
                source_ref: row.source_ref.clone(),
                resume_id: row.resume_id,
            };
            let merged = match prepared(merged, &ts) {
                Ok(merged) => merged,
                Err(e) => return Ok(Err(e)),
            };
            // 只可能落到 pending：恢复（已拒绝 → pending）或内容改动（非 pending → pending）
            ProfileItemRepo::update_content(
                c,
                project_id,
                id,
                &merged.label,
                &merged.detail,
                merged.proficiency.as_deref(),
                Some(PENDING),
                &ts,
            )?;
            let fresh = ProfileItemRepo::get(c, project_id, id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            let audit = json!({ "id": id, "kind": fresh.kind, "changed": changed, "from_status": row.status });
            Ok(Ok((fresh, ProfileItemRepo::counts(c, project_id)?, audit)))
        })
        .await?;
    let (row, counts, audit) = out?;
    mutate_hook(state, project_id, Via::Update, Some(row.id), audit, counts).await?;
    Ok(row.into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusChange {
    /// `pending → confirmed`。
    Confirm,
    /// `pending | confirmed → rejected`。
    Reject,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct StatusOutcome {
    pub affected: usize,
    pub counts: ProfileCounts,
}

/// 批量确认 / 拒绝：id 须全部属于本方向且处于允许的状态，否则整批不动并列出违规 id。
pub async fn set_status(
    state: &AppState,
    project_id: i64,
    ids: &[i64],
    change: StatusChange,
) -> Result<StatusOutcome, AppError> {
    let ids = normalize_ids(ids)?;
    let (allowed, to, message) = match change {
        StatusChange::Confirm => (&[PENDING][..], CONFIRMED, "只有待确认的档案项可以确认"),
        StatusChange::Reject => (&[PENDING, CONFIRMED][..], REJECTED, "已拒绝的档案项不能再次拒绝"),
    };
    let ts = now_iso();
    let queried = ids.clone();
    let out = state
        .db
        .with_conn(move |c| -> rusqlite::Result<Result<(usize, ProfileCounts), AppError>> {
            let rows = ProfileItemRepo::get_many(c, project_id, &queried)?;
            if let Some(e) = check_rows(&rows, &queried, allowed, message) {
                return Ok(Err(e));
            }
            let affected = ProfileItemRepo::set_status(c, project_id, &queried, allowed, to, &ts)?;
            Ok(Ok((affected, ProfileItemRepo::counts(c, project_id)?)))
        })
        .await?;
    let (affected, counts) = out?;
    let via = match change {
        StatusChange::Confirm => Via::Confirm,
        StatusChange::Reject => Via::Reject,
    };
    mutate_hook(state, project_id, via, None, json!({ "ids": ids, "count": affected }), counts).await?;
    Ok(StatusOutcome { affected, counts })
}

/// id 去重、升序并校验：正整数、1..=[`IDS_MAX`] 个。
fn normalize_ids(ids: &[i64]) -> Result<Vec<i64>, AppError> {
    let mut out: Vec<i64> = Vec::with_capacity(ids.len());
    for &id in ids {
        if id <= 0 {
            return Err(AppError::validation("ids 必须是正整数"));
        }
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out.sort_unstable();
    if out.is_empty() {
        return Err(AppError::validation("ids 不能为空"));
    }
    if out.len() > IDS_MAX {
        return Err(AppError::validation(format!("一次最多操作 {IDS_MAX} 个档案项")));
    }
    Ok(out)
}

/// 批量操作的前置校验：id 全部属于本方向、状态都在 `allowed` 内；失败时 `details.ids` 列出违规项。
fn check_rows(rows: &[ProfileItemRow], ids: &[i64], allowed: &[&str], message: &str) -> Option<AppError> {
    let unknown: Vec<i64> = ids.iter().filter(|id| !rows.iter().any(|r| r.id == **id)).copied().collect();
    if !unknown.is_empty() {
        return Some(
            AppError::validation("以下档案项不存在")
                .with_details(json!({ "field": "ids", "reason": "not_found", "ids": unknown })),
        );
    }
    let offending: Vec<i64> = rows.iter().filter(|r| !allowed.contains(&r.status.as_str())).map(|r| r.id).collect();
    (!offending.is_empty()).then(|| {
        AppError::validation(message)
            .with_details(json!({ "field": "ids", "reason": "illegal_status", "ids": offending }))
    })
}

/// 合并（D10）：同类型、均 pending 的若干项 → 一个新的 pending 项，继承 id 最小一项的来源 / 原文引用 / 简历版本，
/// `source_ref.merged_from` 记录来源 id；源项在同一事务内删除。
pub async fn merge(
    state: &AppState,
    project_id: i64,
    ids: &[i64],
    label: &str,
    detail: Value,
    proficiency: Option<&str>,
) -> Result<ProfileItemView, AppError> {
    let ids = normalize_ids(ids)?;
    if ids.len() < 2 {
        return Err(AppError::validation("合并至少需要 2 个档案项"));
    }
    let ts = now_iso();
    let (label, proficiency) = (label.to_owned(), proficiency.map(str::to_owned));
    let queried = ids.clone();
    let out = state
        .db
        .with_conn(move |c| -> rusqlite::Result<Result<(ProfileItemRow, ProfileCounts), AppError>> {
            // get_many 按 id 升序：首项即 id 最小的一项
            let rows = ProfileItemRepo::get_many(c, project_id, &queried)?;
            if let Some(e) = check_rows(&rows, &queried, &[PENDING], "只有待确认的档案项可以合并") {
                return Ok(Err(e));
            }
            let first = &rows[0];
            if rows.iter().any(|r| r.kind != first.kind) {
                return Ok(Err(AppError::validation("只能合并同一类型的档案项")
                    .with_details(json!({ "field": "ids", "reason": "kind_mismatch" }))));
            }
            let item = match prepared(
                NewItem {
                    kind: first.kind.clone(),
                    label,
                    detail,
                    proficiency,
                    source: first.source.clone(),
                    source_quote: first.source_quote.clone(),
                    source_ref: first.source_ref.clone(),
                    resume_id: first.resume_id,
                },
                &ts,
            ) {
                Ok(item) => item,
                Err(e) => return Ok(Err(e)),
            };
            let mut new = to_new(project_id, &item);
            record_origin(&mut new.source_ref, "merged_from", json!(&queried));
            let (new_id, _) = ProfileItemRepo::merge(c, project_id, &queried, &new, &ts)?;
            let row = ProfileItemRepo::get(c, project_id, new_id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            Ok(Ok((row, ProfileItemRepo::counts(c, project_id)?)))
        })
        .await?;
    let (row, counts) = out?;
    mutate_hook(state, project_id, Via::Merge, Some(row.id), json!({ "kind": row.kind, "merged_from": ids }), counts)
        .await?;
    Ok(row.into())
}

/// 拆分后的一个部分。
#[derive(Debug, Clone, PartialEq)]
pub struct SplitPart {
    pub label: String,
    pub detail: Value,
    pub proficiency: Option<String>,
}

impl SplitPart {
    pub fn from_json(v: &[Value]) -> Result<Vec<Self>, AppError> {
        if !(SPLIT_PARTS.0..=SPLIT_PARTS.1).contains(&v.len()) {
            return Err(AppError::validation(format!("拆分后的部分数应为 {}–{} 个", SPLIT_PARTS.0, SPLIT_PARTS.1)));
        }
        v.iter()
            .map(|p| {
                let obj = p.as_object().ok_or_else(|| AppError::validation("items 的每一项必须是对象"))?;
                let label = obj
                    .get("label")
                    .and_then(Value::as_str)
                    .ok_or_else(|| AppError::validation("items 的每一项都需要 label"))?
                    .to_owned();
                let detail = obj.get("detail").cloned().unwrap_or_else(|| json!({}));
                let proficiency = obj.get("proficiency").and_then(Value::as_str).map(str::to_owned);
                Ok(Self { label, detail, proficiency })
            })
            .collect()
    }
}

/// 拆分（D10）：一个 pending 项 → 2–10 个同类型 pending 项，各自继承来源与原文引用，`source_ref.split_from` 记录原项 id；
/// 原项在同一事务内删除。
pub async fn split(
    state: &AppState,
    project_id: i64,
    id: i64,
    parts: Vec<SplitPart>,
) -> Result<Vec<ProfileItemView>, AppError> {
    if !(SPLIT_PARTS.0..=SPLIT_PARTS.1).contains(&parts.len()) {
        return Err(AppError::validation(format!("拆分后的部分数应为 {}–{} 个", SPLIT_PARTS.0, SPLIT_PARTS.1)));
    }
    let ts = now_iso();
    let out = state
        .db
        .with_conn(move |c| -> rusqlite::Result<Result<(Vec<ProfileItemRow>, ProfileCounts), AppError>> {
            let Some(original) = ProfileItemRepo::get(c, project_id, id)? else {
                return Ok(Err(AppError::not_found("档案项不存在")));
            };
            if original.status != PENDING {
                return Ok(Err(AppError::validation("只有待确认的档案项可以拆分")
                    .with_details(json!({ "field": "status", "reason": "not_pending", "current": original.status }))));
            }
            let mut news = Vec::with_capacity(parts.len());
            for part in parts {
                let item = match prepared(
                    NewItem {
                        kind: original.kind.clone(),
                        label: part.label,
                        detail: part.detail,
                        proficiency: part.proficiency,
                        source: original.source.clone(),
                        source_quote: original.source_quote.clone(),
                        source_ref: original.source_ref.clone(),
                        resume_id: original.resume_id,
                    },
                    &ts,
                ) {
                    Ok(item) => item,
                    Err(e) => return Ok(Err(e)),
                };
                let mut new = to_new(project_id, &item);
                record_origin(&mut new.source_ref, "split_from", json!(id));
                news.push(new);
            }
            let (new_ids, _) = ProfileItemRepo::split(c, project_id, id, &news, &ts)?;
            Ok(Ok((ProfileItemRepo::get_many(c, project_id, &new_ids)?, ProfileItemRepo::counts(c, project_id)?)))
        })
        .await?;
    let (rows, counts) = out?;
    let new_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    mutate_hook(
        state,
        project_id,
        Via::Split,
        Some(id),
        json!({ "id": id, "kind": rows[0].kind, "split_into": new_ids }),
        counts,
    )
    .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

/// `upsert_profile_items` 里被拒的一项。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct UpsertRejection {
    /// `items` 里的下标。
    pub index: usize,
    pub reason: String,
}

const QUOTE_NOT_FOUND: &str = "source_quote 在简历原文中找不到，请逐字照抄简历中的连续片段";

/// 简历解析项的一批写入计划（D9 部分接受）：逐项校验并在简历原文中定位 `source_quote`，不访问数据库。
/// 通过的项带上它在 `items` 里的下标，`source_ref` 由服务端填 `{resume_id, version, start, end}`；
/// 被拒的项（校验失败 / 定位失败 / 与本批前面的项同键）只记下标与原因，不影响其余项。
#[derive(Debug, Default)]
pub struct ResumeUpsert {
    pub accepted: Vec<(usize, NewItem)>,
    pub rejected: Vec<UpsertRejection>,
}

pub fn plan_resume_items(resume_id: i64, version: i32, text: &str, items: Vec<NewItem>) -> ResumeUpsert {
    let mut plan = ResumeUpsert::default();
    let mut seen: Vec<(String, String)> = Vec::new();
    for (index, item) in items.into_iter().enumerate() {
        // 先归一化（去首尾空白）再校验与定位；自报的 source_ref 一律作废
        let located = prepared(item, "").and_then(|item| {
            let (start, end) = locate_quote(text, item.source_quote.as_deref().unwrap_or_default())
                .ok_or_else(|| AppError::validation(QUOTE_NOT_FOUND))?;
            Ok((item, start, end))
        });
        match located {
            Ok((mut item, start, end)) => {
                let key = (item.kind.clone(), item.label.clone());
                match seen.iter().position(|k| *k == key) {
                    Some(first) => plan.rejected.push(UpsertRejection {
                        index,
                        reason: format!("与本批第 {} 项重复（同类型同标题）", first + 1),
                    }),
                    None => {
                        seen.push(key);
                        item.source_ref =
                            json!({ "resume_id": resume_id, "version": version, "start": start, "end": end });
                        plan.accepted.push((index, item));
                    }
                }
            }
            Err(e) => plan.rejected.push(UpsertRejection { index, reason: e.message }),
        }
    }
    plan
}

/// 通过校验的项将如何落库（键 = 简历版本 + 类型 + 标题）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Disposition {
    /// 没有同键项 → 新建 pending 项。
    Create,
    /// 已有同键的 pending 项 → 原地重写（保留 id 与状态）。
    Update(i64),
    /// 只有同键的已确认 / 已拒绝项 → 跳过，不动用户已经审过的项。
    Skip,
}

fn classify_in_conn(
    conn: &Connection,
    project_id: i64,
    keys: &[(i64, String, String)],
) -> rusqlite::Result<Vec<Disposition>> {
    keys.iter()
        .map(|(resume_id, kind, label)| {
            let existing = ProfileItemRepo::by_source_key(conn, project_id, *resume_id, kind, label)?;
            Ok(match existing.iter().find(|r| r.status == PENDING) {
                Some(row) => Disposition::Update(row.id),
                None if !existing.is_empty() => Disposition::Skip,
                None => Disposition::Create,
            })
        })
        .collect()
}

async fn classify(
    state: &AppState,
    project_id: i64,
    accepted: &[(usize, NewItem)],
) -> Result<Vec<Disposition>, AppError> {
    let keys: Vec<(i64, String, String)> = accepted
        .iter()
        .map(|(_, item)| (item.resume_id.unwrap_or_default(), item.kind.clone(), item.label.clone()))
        .collect();
    let dispositions = state.db.with_conn(move |c| classify_in_conn(c, project_id, &keys)).await?;
    Ok(dispositions)
}

fn all_rejected(rejected: &[UpsertRejection]) -> AppError {
    AppError::validation("没有可写入的档案项")
        .with_details(json!({ "field": "items", "reason": "all_rejected", "rejected": rejected }))
}

/// `upsert_profile_items` 预览阶段的判定（按当前库、不写入）。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct UpsertPreview {
    /// 将新建的项数。
    pub create: usize,
    /// 将重写的既有 pending 项数。
    pub update: usize,
    /// 因同键的已确认 / 已拒绝项而将跳过的下标。
    pub skipped: Vec<usize>,
}

/// 一批全部被拒时的错误（预览与重放同一口径）。
pub fn ensure_acceptable(plan: &ResumeUpsert) -> Result<(), AppError> {
    if plan.accepted.is_empty() {
        return Err(all_rejected(&plan.rejected));
    }
    Ok(())
}

pub async fn preview_resume_upsert(
    state: &AppState,
    project_id: i64,
    plan: &ResumeUpsert,
) -> Result<UpsertPreview, AppError> {
    let dispositions = classify(state, project_id, &plan.accepted).await?;
    Ok(UpsertPreview {
        create: dispositions.iter().filter(|d| **d == Disposition::Create).count(),
        update: dispositions.iter().filter(|d| matches!(d, Disposition::Update(_))).count(),
        skipped: plan
            .accepted
            .iter()
            .zip(&dispositions)
            .filter(|(_, d)| **d == Disposition::Skip)
            .map(|((i, _), _)| *i)
            .collect(),
    })
}

/// `upsert_profile_items` 的结果。
#[derive(Debug, Serialize, PartialEq)]
pub struct UpsertOutcome {
    pub created: Vec<ProfileItemView>,
    pub updated: Vec<ProfileItemView>,
    /// 跳过的下标。
    pub skipped: Vec<usize>,
    pub rejected: Vec<UpsertRejection>,
    pub counts: ProfileCounts,
}

/// 一批写入的事务内结果。
#[derive(Debug, Default)]
struct UpsertRows {
    created: Vec<ProfileItemRow>,
    updated: Vec<ProfileItemRow>,
    skipped: Vec<usize>,
    counts: ProfileCounts,
}

/// 写入一批简历解析项（单事务）：分类与写入在同一临界区内完成，批内不会与用户在档案页的操作交错；
/// 新建与重写各审计一条、各发一次 `profile.updated`。
pub async fn apply_resume_upsert(
    state: &AppState,
    project_id: i64,
    plan: ResumeUpsert,
) -> Result<UpsertOutcome, AppError> {
    ensure_acceptable(&plan)?;
    let ts = now_iso();
    let ResumeUpsert { accepted, rejected } = plan;
    let out = state
        .db
        .with_conn(move |c| -> rusqlite::Result<Result<UpsertRows, AppError>> {
            let tx = c.unchecked_transaction()?;
            let keys: Vec<(i64, String, String)> = accepted
                .iter()
                .map(|(_, item)| (item.resume_id.unwrap_or_default(), item.kind.clone(), item.label.clone()))
                .collect();
            let dispositions = classify_in_conn(&tx, project_id, &keys)?;
            let mut rows = UpsertRows::default();
            for ((index, item), disposition) in accepted.iter().zip(&dispositions) {
                let new = to_new(project_id, item);
                match disposition {
                    Disposition::Create => {
                        let id = ProfileItemRepo::insert(&tx, &new, &ts)?;
                        rows.created.push(
                            ProfileItemRepo::get(&tx, project_id, id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?,
                        );
                    }
                    Disposition::Update(id) => {
                        if ProfileItemRepo::update_extracted(&tx, project_id, *id, &new, &ts)? != 1 {
                            return Ok(Err(AppError::internal("档案项在写入事务中状态异常")));
                        }
                        rows.updated.push(
                            ProfileItemRepo::get(&tx, project_id, *id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?,
                        );
                    }
                    Disposition::Skip => rows.skipped.push(*index),
                }
            }
            rows.counts = ProfileItemRepo::counts(&tx, project_id)?;
            tx.commit()?;
            Ok(Ok(rows))
        })
        .await?;
    let UpsertRows { created, updated, skipped, counts } = out?;
    let resume_id = created.iter().chain(&updated).find_map(|r| r.resume_id).unwrap_or_default();
    for (rows, via) in [(&created, Via::Create), (&updated, Via::Update)] {
        if !rows.is_empty() {
            let detail = json!({
                "ids": rows.iter().map(|r| r.id).collect::<Vec<_>>(),
                "count": rows.len(),
                "source": "resume",
                "resume_id": resume_id,
            });
            mutate_hook(state, project_id, via, None, detail, counts).await?;
        }
    }
    Ok(UpsertOutcome {
        created: created.into_iter().map(Into::into).collect(),
        updated: updated.into_iter().map(Into::into).collect(),
        skipped,
        rejected,
        counts,
    })
}

/// 批量确认前的只读校验（MCP `confirm_profile_items` 的预览）：id 须全部属于本方向且为 pending；返回这些项。
pub async fn pending(state: &AppState, project_id: i64, ids: &[i64]) -> Result<Vec<ProfileItemView>, AppError> {
    let ids = normalize_ids(ids)?;
    let out = state
        .db
        .with_conn(move |c| -> rusqlite::Result<Result<Vec<ProfileItemRow>, AppError>> {
            let rows = ProfileItemRepo::get_many(c, project_id, &ids)?;
            if let Some(e) = check_rows(&rows, &ids, &[PENDING], "只有待确认的档案项可以确认") {
                return Ok(Err(e));
            }
            Ok(Ok(rows))
        })
        .await?;
    Ok(out?.into_iter().map(Into::into).collect())
}

/// 第一个出现且非 null 的参数值。
fn param<'a>(q: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().filter_map(|k| q.get(k)).find(|v| !v.is_null())
}

/// 枚举参数：空串视为未给；不在 `allowed` 内 → 400。
fn enum_param(q: &Value, key: &str, allowed: &[&str]) -> Result<Option<String>, AppError> {
    let Some(v) = param(q, &[key]) else {
        return Ok(None);
    };
    let s = v.as_str().map(str::trim).ok_or_else(|| AppError::validation(format!("{key} 必须是字符串")))?;
    if s.is_empty() {
        return Ok(None);
    }
    if !allowed.contains(&s) {
        return Err(AppError::validation(format!("{key} 必须是 {} 之一", allowed.join(" / "))));
    }
    Ok(Some(s.to_owned()))
}

/// 页长：缺省 `default`，范围 `1..=max`。
fn limit(v: Option<&Value>, (max, default): (u64, u64)) -> Result<usize, AppError> {
    match v {
        None | Some(Value::Null) => Ok(default as usize),
        Some(raw) => crate::api::rest::query_u64(raw)
            .filter(|n| (1..=max).contains(n))
            .map(|n| n as usize)
            .ok_or_else(|| AppError::validation(format!("limit 必须是 1–{max} 的整数"))),
    }
}

/// 列表参数 → [`ProfileFilter`]；`limits = (上限, 缺省页长)`。
pub fn parse_filter(q: &Value, limits: (u64, u64)) -> Result<ProfileFilter, AppError> {
    let kind = enum_param(q, "kind", &PROFILE_KINDS)?;
    Ok(ProfileFilter {
        status: enum_param(q, "status", &ITEM_STATUSES)?,
        cursor: parse_cursor(param(q, &["cursor"]), kind.as_deref())?,
        kind,
        limit: limit(q.get("limit"), limits)?,
    })
}

/// 游标 `<kind>|<id>`：`kind` 记录翻页时的类型筛选（`-` 表示未筛选），必须与本次请求一致（换筛选请从头翻）。
pub fn parse_cursor(v: Option<&Value>, kind: Option<&str>) -> Result<Option<i64>, AppError> {
    let Some(v) = v else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    let s = v
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::validation("cursor 必须是非空字符串"))?;
    let bad = || AppError::validation("cursor 无效，请不带 cursor 重新查询");
    let (cursor_kind, id) = s.split_once('|').ok_or_else(bad)?;
    if cursor_kind != kind.unwrap_or("-") {
        return Err(AppError::validation("cursor 与 kind 筛选不匹配，更换筛选请不带 cursor 重新查询"));
    }
    let id: i64 = id.parse().ok().filter(|id| *id > 0).ok_or_else(bad)?;
    Ok(Some(id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;
    use crate::storage::repos::projects::ProjectRepo;

    fn manual(kind: &str, label: &str, detail: Value) -> NewItem {
        NewItem {
            kind: kind.into(),
            label: label.into(),
            detail,
            proficiency: None,
            source: "manual".into(),
            source_quote: None,
            source_ref: json!({ "by": "attacker" }),
            resume_id: None,
        }
    }

    fn skill(label: &str) -> NewItem {
        NewItem { proficiency: Some("熟悉".into()), ..manual("skill", label, json!({ "category": "语言" })) }
    }

    #[test]
    fn new_items_are_parsed_from_json_with_manual_default() {
        // 省略的字段取缺省值：manual 来源、无熟练度 / 原文引用 / 定位 / 简历版本
        let bare = |detail: Value| NewItem {
            proficiency: None,
            source: "manual".into(),
            source_quote: None,
            source_ref: Value::Null,
            resume_id: None,
            ..manual("skill", "Rust", detail)
        };
        let item =
            NewItem::from_json(&json!({ "kind": "skill", "label": "Rust", "detail": { "category": "语言" } })).unwrap();
        assert_eq!(item, bare(json!({ "category": "语言" })));
        // 全字段：字符串形式的 resume_id 也接受；null 视为未给
        let item = NewItem::from_json(&json!({
            "kind": "skill", "label": "Rust", "detail": {}, "proficiency": "掌握", "source": "resume",
            "source_quote": "熟悉 Rust 与 Tokio", "source_ref": { "start": 0 }, "resume_id": "3"
        }))
        .unwrap();
        assert_eq!((item.source.as_str(), item.resume_id), ("resume", Some(3)));
        assert_eq!(item.source_ref, json!({ "start": 0 }));
        assert_eq!(
            NewItem::from_json(&json!({ "kind": "skill", "label": "Rust", "detail": {}, "proficiency": null }))
                .unwrap(),
            bare(json!({}))
        );
        for (bad, message) in [
            (json!("x"), "档案项必须是对象"),
            (json!({ "kind": 1 }), "kind 必须是字符串"),
            (json!({ "detail": [] }), "detail 必须是对象"),
            (json!({ "source_ref": "x" }), "source_ref 必须是对象"),
            (json!({ "resume_id": 0 }), "resume_id 必须是正整数"),
            (json!({ "resume_id": "abc" }), "resume_id 必须是正整数"),
        ] {
            let err = NewItem::from_json(&bad).unwrap_err();
            assert_eq!((err.code, err.message.as_str()), (ErrorCode::Validation, message), "{bad}");
        }
        // 缺 detail 交给 validate_new 拒绝
        assert_eq!(
            validate_new(&NewItem::from_json(&json!({ "kind": "skill", "label": "Rust" })).unwrap())
                .unwrap_err()
                .message,
            "detail 必须是对象"
        );
    }

    #[test]
    fn new_items_are_validated_by_kind_label_detail_and_source() {
        assert!(validate_new(&skill(" Rust ")).is_ok());
        assert!(
            validate_new(&manual("experience", "某公司 · 后端", json!({ "company": "某公司", "points": ["a", "b"] })))
                .is_ok()
        );
        // 对话来源必须带会话与消息 id
        let conversation = NewItem {
            source: "conversation".into(),
            source_ref: json!({ "pi_session_id": "s1", "message_id": "m1" }),
            ..skill("Rust")
        };
        assert!(validate_new(&conversation).is_ok());
        assert_eq!(
            validate_new(&NewItem { source: "conversation".into(), ..skill("Rust") }).unwrap_err().message,
            "对话来源的档案项必须在 source_ref 中提供 pi_session_id 与 message_id"
        );

        let message = |item: NewItem| validate_new(&item).unwrap_err().message;
        assert!(message(NewItem { kind: "hobby".into(), ..skill("x") }).starts_with("kind 必须是"));
        assert_eq!(message(skill("  ")), "label 不能为空");
        assert_eq!(message(skill(&"长".repeat(LABEL_MAX_CHARS + 1))), format!("label 最多 {LABEL_MAX_CHARS} 字"));
        assert_eq!(message(skill("a\nb")), "label 不能包含控制字符");
        assert_eq!(message(NewItem { detail: json!("text"), ..skill("x") }), "detail 必须是对象");
        assert!(
            message(NewItem { detail: json!({ "k": "v".repeat(DETAIL_MAX_BYTES) }), ..skill("x") }).contains("8192")
        );
        // 熟练度可省略：没有熟练度的 skill 仍是合法项
        assert!(validate_new(&NewItem { proficiency: None, ..skill("x") }).is_ok());
        let education = manual("education", "本科", json!({}));
        assert_eq!(
            message(NewItem { proficiency: Some("熟悉".into()), ..education }),
            "只有 skill 类型可以设置 proficiency"
        );
        assert_eq!(
            message(NewItem { proficiency: Some("专家".into()), ..skill("x") }),
            "proficiency 必须是 了解 / 熟悉 / 掌握 / 熟练 / 精通 之一"
        );
        assert_eq!(
            message(NewItem { source: "guess".into(), ..skill("x") }),
            "source 必须是 resume / manual / conversation 之一"
        );

        // 简历来源：必须指向简历版本，原文引用 10–2000 字
        let quote = "熟悉 Rust 与 Axum，五年后端开发经验";
        let resume =
            NewItem { source: "resume".into(), resume_id: Some(1), source_quote: Some(quote.into()), ..skill("Rust") };
        assert!(validate_new(&resume).is_ok());
        assert_eq!(message(NewItem { resume_id: None, ..resume.clone() }), "简历来源的档案项必须指定 resume_id");
        assert_eq!(
            message(NewItem { source_quote: Some("太短".into()), ..resume.clone() }),
            "source_quote 必须是简历原文中 10–2000 字的连续片段"
        );
        assert!(message(NewItem { source_quote: None, ..resume }).contains("source_quote"));
    }

    #[test]
    fn contact_information_is_rejected_everywhere() {
        let message = |item: NewItem| validate_new(&item).unwrap_err();
        let err = message(skill("联系 13800138000"));
        assert_eq!(
            (err.code, err.details["field"].as_str(), err.details["kind"].as_str()),
            (ErrorCode::Validation, Some("label"), Some("phone"))
        );
        assert_eq!(message(skill("邮箱 someone@example.com")).details["kind"], "email");
        assert_eq!(message(manual("basic_info", "张三", json!({ "wechat": "abc" }))).details["kind"], "wechat");
        assert_eq!(
            message(manual("experience", "某公司", json!({ "points": [{ "id_number": "x" }] }))).details["kind"],
            "idnumber"
        );
        // 普通 11 位以上的数字串（时间戳）、`@` 出现在技能名里、嵌套对象都不误报
        assert!(
            validate_new(&manual(
                "project",
                "迁移",
                json!({ "points": ["20240101120000 条记录"], "stack": ["C#", "Vue@2" ] })
            ))
            .is_ok()
        );
    }

    #[test]
    fn prepared_normalises_and_ignores_self_reported_manual_source() {
        let item = prepared(
            NewItem { proficiency: Some(" 熟悉 ".into()), ..manual(" skill ", " Rust ", json!({})) },
            "2026-01-01T00:00:00Z",
        )
        .unwrap();
        assert_eq!(
            (item.kind.as_str(), item.label.as_str(), item.proficiency.as_deref()),
            ("skill", "Rust", Some("熟悉"))
        );
        assert_eq!(item.source_ref, json!({ "by": "user", "at": "2026-01-01T00:00:00Z" }));
        // 对话来源的定位原样保留
        let item = prepared(
            NewItem {
                source: "conversation".into(),
                source_ref: json!({ "pi_session_id": "s1", "message_id": "m1" }),
                ..skill("Rust")
            },
            "2026-01-01T00:00:00Z",
        )
        .unwrap();
        assert_eq!(item.source_ref["message_id"], "m1");
    }

    #[test]
    fn patch_bodies_and_list_filters_are_parsed() {
        assert_eq!(
            ProfilePatch::from_json(&json!({ "label": "x", "proficiency": null })).unwrap(),
            ProfilePatch { label: Some("x".into()), detail: None, proficiency: Some(None), status: None }
        );
        assert_eq!(ProfilePatch::from_json(&json!({ "status": "pending" })).unwrap().status.as_deref(), Some(PENDING));
        for bad in [
            json!({}),
            json!({ "other": 1 }),
            json!({ "status": "confirmed" }),
            json!({ "label": 1 }),
            json!({ "detail": [] }),
            json!({ "proficiency": 3 }),
        ] {
            assert_eq!(ProfilePatch::from_json(&bad).unwrap_err().code, ErrorCode::Validation, "{bad}");
        }
        assert_eq!(ProfilePatch::from_json(&json!("x")).unwrap_err().code, ErrorCode::Validation);

        let filter = parse_filter(&json!({ "status": "pending", "kind": "skill", "limit": 7 }), REST_LIMITS).unwrap();
        assert_eq!(
            filter,
            ProfileFilter { status: Some("pending".into()), kind: Some("skill".into()), cursor: None, limit: 7 }
        );
        assert_eq!(
            parse_filter(&json!({}), REST_LIMITS).unwrap(),
            ProfileFilter { status: None, kind: None, cursor: None, limit: 50 }
        );
        for bad in [
            json!({ "status": "done" }),
            json!({ "kind": "hobby" }),
            json!({ "limit": 0 }),
            json!({ "limit": 201 }),
            json!({ "limit": "x" }),
            json!({ "cursor": "" }),
        ] {
            assert_eq!(parse_filter(&bad, REST_LIMITS).unwrap_err().code, ErrorCode::Validation, "{bad}");
        }
        // 游标与 kind 筛选绑定；kind 一致时解出最后一条的 id
        assert_eq!(
            parse_filter(&json!({ "cursor": "skill|7" }), REST_LIMITS).unwrap_err().message,
            "cursor 与 kind 筛选不匹配，更换筛选请不带 cursor 重新查询"
        );
        assert_eq!(
            parse_filter(&json!({ "kind": "skill", "cursor": "skill|7" }), REST_LIMITS).unwrap().cursor,
            Some(7)
        );
        assert_eq!(parse_filter(&json!({ "cursor": "-|7" }), REST_LIMITS).unwrap().cursor, Some(7));
        for bad in ["skill", "skill|x", "skill|0", "skill|-1", "skill|"] {
            assert_eq!(
                parse_cursor(Some(&json!(bad)), Some("skill")).unwrap_err().message,
                "cursor 无效，请不带 cursor 重新查询",
                "{bad}"
            );
        }
        assert_eq!(parse_cursor(Some(&json!("|")), None).unwrap_err().code, ErrorCode::Validation);
    }

    #[test]
    fn resume_items_are_planned_with_server_side_located_references() {
        let text = "张三\n\n熟悉 Rust 与\nTokio，五年后端开发经验。负责过电商系统的设计与落地。";
        let resume_item = |label: &str, quote: &str| NewItem {
            source: "resume".into(),
            resume_id: Some(7),
            source_quote: Some(quote.into()),
            source_ref: json!({ "by": "agent" }),
            ..skill(label)
        };
        let items = vec![
            resume_item("Rust", "熟悉 Rust 与 Tokio"),         // 跨行也能定位
            resume_item("Rust", "负责过电商系统的设计与落地"), // 与本批第 1 项同键
            resume_item("Tokio", "简历里完全没有这一句话"),    // 定位失败
            NewItem {
                proficiency: Some("专家".into()), ..resume_item("Axum", "五年后端开发经验。负责过")
            }, // 校验失败
        ];
        let plan = plan_resume_items(7, 2, text, items);
        assert_eq!(plan.accepted.len(), 1);
        let (index, item) = &plan.accepted[0];
        assert_eq!(*index, 0);
        // 自报的 source_ref 被服务端定位结果替换；区间指向原文里的引文本身
        let (start, end) =
            (item.source_ref["start"].as_u64().unwrap() as usize, item.source_ref["end"].as_u64().unwrap() as usize);
        assert_eq!((start, &text[start..end]), (8, "熟悉 Rust 与\nTokio"));
        assert_eq!(item.source_ref, json!({ "resume_id": 7, "version": 2, "start": start, "end": end }));
        assert_eq!(
            plan.rejected,
            [
                UpsertRejection { index: 1, reason: "与本批第 1 项重复（同类型同标题）".into() },
                UpsertRejection { index: 2, reason: QUOTE_NOT_FOUND.into() },
                UpsertRejection {
                    index: 3, reason: "proficiency 必须是 了解 / 熟悉 / 掌握 / 熟练 / 精通 之一".into()
                },
            ]
        );
        ensure_acceptable(&plan).unwrap();

        // 全部被拒 → 错误列出各项原因
        let none = plan_resume_items(
            7,
            2,
            text,
            vec![
                resume_item("Go", "简历里完全没有这一句话"),
                NewItem { source_quote: None, ..resume_item("Git", "x") },
            ],
        );
        let err = ensure_acceptable(&none).unwrap_err();
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::Validation, Some("all_rejected")));
        assert_eq!(err.details["rejected"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn resume_upsert_creates_rewrites_and_skips_by_source_key() {
        let home = tempfile::tempdir().unwrap();
        let state = crate::test_support::make_state(home.path(), None, None, 0);
        // 简历 v1（id = 1）：简历项的 resume_id 有外键
        let project_id = state
            .db
            .with_conn_blocking(|c| {
                let id = ProjectRepo::create(c, "后端", "{}", "2026-01-01T00:00:00Z")?;
                ResumeRepo::insert(
                    c,
                    id,
                    1,
                    "md",
                    "ws/resume/v1-resume.md",
                    Some("ws/resume/v1-resume.txt"),
                    20,
                    "2026-01-01T00:00:00Z",
                )?;
                Ok(id)
            })
            .unwrap();
        let resume_item = |label: &str, quote: &str| NewItem {
            source: "resume".into(),
            resume_id: Some(1),
            source_quote: Some(quote.into()),
            source_ref: Value::Null,
            ..skill(label)
        };
        let (text, quote, missing) =
            ("熟悉 Rust 与 Tokio，五年后端开发经验", "熟悉 Rust 与 Tokio", "简历里完全没有这一句话");
        let mut events = state.bus.subscribe();

        // 首次写入：两项新建；第三项定位失败、第四项与第一项同键 → 被拒，不影响其余项
        let items = vec![
            resume_item("Rust", quote),
            resume_item("Tokio", quote),
            resume_item("Go", missing),
            resume_item("Rust", quote),
        ];
        let plan = plan_resume_items(1, 1, text, items);
        assert_eq!(
            preview_resume_upsert(&state, project_id, &plan).await.unwrap(),
            UpsertPreview { create: 2, update: 0, skipped: vec![] }
        );
        let out = apply_resume_upsert(&state, project_id, plan).await.unwrap();
        assert_eq!((out.created.len(), out.updated.len(), out.skipped.len(), out.counts.pending), (2, 0, 0, 2));
        assert_eq!(out.created.iter().map(|i| i.r#ref.as_str()).collect::<Vec<_>>(), ["[P-1]", "[P-2]"]);
        assert_eq!(out.created[0].source_ref["end"].as_u64().unwrap() as usize, quote.len());
        assert_eq!(out.rejected.iter().map(|r| r.index).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(get(&state, project_id, 1).await.unwrap().status, PENDING);

        // 同一键再次抽取：pending 项被重写（id 不变、内容更新），事件与审计各一条
        let detail = json!({ "category": "语言", "note": "重写" });
        let again =
            NewItem { detail: detail.clone(), proficiency: Some("掌握".into()), ..resume_item("Rust", quote) };
        let plan = plan_resume_items(1, 1, text, vec![again]);
        assert_eq!(
            preview_resume_upsert(&state, project_id, &plan).await.unwrap(),
            UpsertPreview { create: 0, update: 1, skipped: vec![] }
        );
        let out = apply_resume_upsert(&state, project_id, plan).await.unwrap();
        assert_eq!((out.created.len(), out.updated.len(), out.updated[0].id), (0, 1, 1));
        let rewritten = get(&state, project_id, 1).await.unwrap();
        assert_eq!(
            (rewritten.status.as_str(), rewritten.detail.clone(), rewritten.proficiency.as_deref()),
            (PENDING, detail, Some("掌握"))
        );
        let reasons: Vec<Value> =
            std::iter::from_fn(|| events.try_recv().ok()).map(|e| e.payload["reason"].clone()).collect();
        assert_eq!(reasons, ["create", "update"]);
        let actions: Vec<String> = state
            .db
            .with_conn_blocking(|c| {
                let mut stmt = c.prepare("SELECT action FROM audit_log WHERE project_id = ?1 ORDER BY id")?;
                let rows = stmt.query_map([project_id], |r| r.get::<_, String>(0))?;
                rows.collect()
            })
            .unwrap();
        assert_eq!(actions, ["profile.item.create", "profile.item.update"]);

        // 用户确认后再抽取同键项：跳过，不动已确认项
        set_status(&state, project_id, &[1], StatusChange::Confirm).await.unwrap();
        let plan = plan_resume_items(1, 1, text, vec![resume_item("Rust", quote)]);
        assert_eq!(
            preview_resume_upsert(&state, project_id, &plan).await.unwrap(),
            UpsertPreview { create: 0, update: 0, skipped: vec![0] }
        );
        let out = apply_resume_upsert(&state, project_id, plan).await.unwrap();
        assert_eq!((out.created.len(), out.updated.len(), out.skipped.clone()), (0, 0, vec![0]));
        assert_eq!(get(&state, project_id, 1).await.unwrap().proficiency.as_deref(), Some("掌握"));
        let all = ProfileFilter { status: None, kind: None, cursor: None, limit: 10 };
        assert_eq!(list(&state, project_id, &all).await.unwrap().counts.confirmed, 1);

        // 全部被拒 → 400，不写入
        let err =
            apply_resume_upsert(&state, project_id, plan_resume_items(1, 1, text, vec![resume_item("Go", missing)]))
                .await
                .unwrap_err();
        assert_eq!(err.details["reason"], "all_rejected");
    }

    #[test]
    fn page_drops_the_extra_row_and_encodes_the_cursor() {
        let counts = ProfileCounts { pending: 3, confirmed: 0, rejected: 0 };
        let row = |id| ProfileItemRow {
            id,
            project_id: 1,
            resume_id: None,
            resume_version: None,
            kind: "skill".into(),
            label: format!("s{id}"),
            detail: json!({}),
            proficiency: None,
            source: "manual".into(),
            source_quote: None,
            source_ref: json!({}),
            status: "pending".into(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let filter = ProfileFilter { status: None, kind: None, cursor: None, limit: 2 };
        let page = super::page(vec![row(1), row(2), row(3)], counts, &filter);
        assert_eq!((page.items.len(), page.next_cursor.as_deref(), page.counts.pending), (2, Some("-|2"), 3));
        let page = super::page(vec![row(1)], counts, &ProfileFilter { kind: Some("skill".into()), ..filter });
        assert_eq!((page.items.len(), page.next_cursor.as_deref()), (1, None));
        assert_eq!(page.items[0].r#ref, "[P-1]");
    }

    #[tokio::test]
    async fn items_flow_from_creation_to_merge_and_split() {
        let home = tempfile::tempdir().unwrap();
        let state = crate::test_support::make_state(home.path(), None, None, 0);
        let (project_id, other_id) = state
            .db
            .with_conn_blocking(|c| {
                Ok((
                    ProjectRepo::create(c, "后端", "{}", "2026-01-01T00:00:00Z")?,
                    ProjectRepo::create(c, "前端", "{}", "2026-01-01T00:00:00Z")?,
                ))
            })
            .unwrap();
        let mut events = state.bus.subscribe();
        let all = || ProfileFilter { status: None, kind: None, cursor: None, limit: 50 };

        // 手动新增：pending，服务端填写录入人与时间；简历来源指向不存在的版本 → 404 且不发布事件
        let rust = create(&state, project_id, skill(" Rust ")).await.unwrap();
        assert_eq!(
            (rust.id, rust.r#ref.as_str(), rust.status.as_str(), rust.source.as_str()),
            (1, "[P-1]", "pending", "manual")
        );
        assert_eq!(rust.source_ref, json!({ "by": "user", "at": rust.created_at }));
        let tokio_ = create(&state, project_id, skill("Tokio")).await.unwrap();
        let degree = create(
            &state,
            project_id,
            manual("education", "本科 · 计算机科学", json!({ "school": "某大学", "degree": "本科" })),
        )
        .await
        .unwrap();
        let sql = create(&state, project_id, skill("SQL")).await.unwrap();
        assert_eq!((tokio_.id, degree.id, sql.id), (2, 3, 4));
        let orphan = NewItem {
            source: "resume".into(),
            resume_id: Some(999),
            source_quote: Some("熟悉 Rust 与 Axum，五年后端开发经验".into()),
            ..skill("Rust")
        };
        assert_eq!(create(&state, project_id, orphan).await.unwrap_err().code, ErrorCode::NotFound);

        // 列表：按方向隔离，筛选与游标
        let page = list(&state, project_id, &ProfileFilter { limit: 2, ..all() }).await.unwrap();
        assert_eq!((page.items.len(), page.next_cursor.as_deref(), page.counts.pending), (2, Some("-|2"), 4));
        let skills = parse_filter(&json!({ "kind": "skill", "cursor": "skill|1" }), REST_LIMITS).unwrap();
        let page = list(&state, project_id, &skills).await.unwrap();
        assert_eq!(page.items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["Tokio", "SQL"]);
        create(&state, other_id, skill("Vue")).await.unwrap();
        let page = list(&state, other_id, &all()).await.unwrap();
        assert_eq!((page.items.len(), page.items[0].id, page.counts.pending), (1, 5, 1));
        assert_eq!(get(&state, other_id, 1).await.unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(
            set_status(&state, other_id, &[1], StatusChange::Confirm).await.unwrap_err().details["ids"],
            json!([1])
        );

        // 确认：不存在的 id 与非 pending 的 id 都会让整批失败并列出
        let err = set_status(&state, project_id, &[1, 999], StatusChange::Confirm).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::Validation);
        assert_eq!((err.details["reason"].as_str(), err.details["ids"].clone()), (Some("not_found"), json!([999])));
        let out = set_status(&state, project_id, &[2, 1, 1], StatusChange::Confirm).await.unwrap();
        assert_eq!((out.affected, out.counts.confirmed, out.counts.pending), (2, 2, 2));
        let err = set_status(&state, project_id, &[1], StatusChange::Confirm).await.unwrap_err();
        assert_eq!(err.details["reason"], "illegal_status");
        assert_eq!(err.details["ids"], json!([1]));
        assert_eq!(
            set_status(&state, project_id, &[], StatusChange::Confirm).await.unwrap_err().message,
            "ids 不能为空"
        );

        // 编辑已确认项 → 回到 pending；合并后的内容按新建规则校验；只有已拒绝项可直接恢复
        let patched =
            patch(&state, project_id, 1, ProfilePatch::from_json(&json!({ "label": "Rust / Axum" })).unwrap())
                .await
                .unwrap();
        assert_eq!((patched.label.as_str(), patched.status.as_str()), ("Rust / Axum", "pending"));
        let bad = ProfilePatch::from_json(&json!({ "label": "Rust", "detail": { "phone": "13800138000" } })).unwrap();
        assert_eq!(patch(&state, project_id, 1, bad).await.unwrap_err().details["reason"], "contact_info");
        let restore = ProfilePatch::from_json(&json!({ "status": "pending" })).unwrap();
        assert_eq!(patch(&state, project_id, 1, restore.clone()).await.unwrap_err().details["reason"], "not_rejected");
        assert_eq!(patch(&state, project_id, 999, restore.clone()).await.unwrap_err().code, ErrorCode::NotFound);

        // 拒绝：confirmed 可拒绝；再次拒绝 → 400；恢复 → pending
        let out = set_status(&state, project_id, &[3], StatusChange::Reject).await.unwrap();
        assert_eq!((out.affected, out.counts.rejected), (1, 1));
        assert_eq!(
            set_status(&state, project_id, &[3], StatusChange::Reject).await.unwrap_err().details["ids"],
            json!([3])
        );
        assert_eq!(patch(&state, project_id, 3, restore).await.unwrap().status, PENDING);

        // 合并：异类 / 非 pending（已确认）→ 400；成功后新项 pending、记录 merged_from、源项删除
        assert_eq!(
            merge(&state, project_id, &[1, 3], "x", json!({}), None).await.unwrap_err().details["reason"],
            "kind_mismatch"
        );
        assert_eq!(
            merge(&state, project_id, &[1, 2], "x", json!({}), None).await.unwrap_err().details["ids"],
            json!([2])
        );
        assert_eq!(
            merge(&state, project_id, &[1], "x", json!({}), None).await.unwrap_err().message,
            "合并至少需要 2 个档案项"
        );
        let merged =
            merge(&state, project_id, &[4, 1], "Rust 生态", json!({ "category": "语言" }), Some("掌握")).await.unwrap();
        assert_eq!(
            (merged.id, merged.status.as_str(), merged.proficiency.as_deref(), merged.r#ref.as_str()),
            (6, "pending", Some("掌握"), "[P-6]")
        );
        assert_eq!(merged.source_ref["merged_from"], json!([1, 4]));
        assert_eq!(get(&state, project_id, 1).await.unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(
            list(&state, project_id, &all()).await.unwrap().items.iter().map(|i| i.id).collect::<Vec<_>>(),
            [2, 3, 6]
        );

        // 拆分：2–10 个部分，各自继承类型并记录 split_from；原项删除
        assert!(split(&state, project_id, 6, vec![]).await.is_err());
        let two = || vec![SplitPart { label: "a".into(), detail: json!({}), proficiency: None }; 2];
        assert_eq!(split(&state, project_id, 2, two()).await.unwrap_err().details["reason"], "not_pending");
        assert_eq!(split(&state, other_id, 6, two()).await.unwrap_err().code, ErrorCode::NotFound);
        let parts = SplitPart::from_json(&[
            json!({ "label": "Rust", "proficiency": "熟悉" }),
            json!({ "label": "SQL", "detail": { "category": "数据库" } }),
        ])
        .unwrap();
        let rows = split(&state, project_id, 6, parts).await.unwrap();
        assert_eq!(rows.iter().map(|r| r.source_ref["split_from"].clone()).collect::<Vec<_>>(), [json!(6), json!(6)]);
        assert_eq!(
            (rows[0].id, rows[0].proficiency.as_deref(), rows[1].detail["category"].as_str()),
            (7, Some("熟悉"), Some("数据库"))
        );
        assert_eq!(get(&state, project_id, 6).await.unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(
            list(&state, project_id, &all()).await.unwrap().counts,
            ProfileCounts { pending: 3, confirmed: 1, rejected: 0 }
        );

        // 每次成功的写操作：本方向一条 profile.updated + 一条审计
        let reasons: Vec<Value> = std::iter::from_fn(|| events.try_recv().ok())
            .filter(|e| e.project_id == Some(project_id))
            .map(|e| {
                assert_eq!(e.kind, KIND_PROFILE_UPDATED);
                e.payload["reason"].clone()
            })
            .collect();
        assert_eq!(
            reasons,
            ["create", "create", "create", "create", "confirm", "update", "reject", "update", "merge", "split"]
        );
        let actions: Vec<(String, String)> = state
            .db
            .with_conn_blocking(|c| {
                let mut stmt = c.prepare("SELECT action, target FROM audit_log WHERE project_id = ?1 ORDER BY id")?;
                let rows = stmt.query_map([project_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default()))
                })?;
                rows.collect()
            })
            .unwrap();
        let expected = [
            ("profile.item.create", "1"),
            ("profile.item.create", "2"),
            ("profile.item.create", "3"),
            ("profile.item.create", "4"),
            ("profile.item.confirm", ""),
            ("profile.item.update", "1"),
            ("profile.item.reject", ""),
            ("profile.item.update", "3"),
            ("profile.item.merge", "6"),
            ("profile.item.split", "6"),
        ];
        let expected: Vec<(String, String)> =
            expected.iter().map(|(a, t)| ((*a).to_owned(), (*t).to_owned())).collect();
        assert_eq!(actions, expected);
    }
}
