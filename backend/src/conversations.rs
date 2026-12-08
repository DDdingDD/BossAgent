//! 会话读取与同步的唯一入口（PRD F-06 / F-10-01 / F-10-05 / F-10-08；ARCH §10.2）：列表 / 详情默认只读本地库；同步经方向 Cookie 桶
//! 读平台好友列表（按 `encrypt_job_id` 定位 HR）与聊天历史后落库。内容一律先脱敏（[`crate::zhipin::mask`]）再入库与外发，
//! `boss_remote_id` 不进任何视图；平台写执行器留下的 outgoing 行由同步按 `text_sha256` 认领（[`claim_rank`]，ARCH §10.2）。
//! 会话行的四个来源（发送招呼、`refresh` 读取、REST 同步、平台写前置同步）都走这里的 [`sync_job_row`]。
//! 未读数（[`ReadMark`]）：只有 REST 读取详情把会话标记已读；MCP 读取、平台写执行器与人工核对后的重读都不标记。

use std::collections::HashMap;

use rusqlite::Connection;
use serde::Serialize;
use serde_json::{json, Value};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::error::{AppError, ErrorCode};
use crate::jobs::query::JobFilter;
use crate::resumes::suggestions::JobBrief;
use crate::state::AppState;
use crate::storage::repos::conversations::{
    ChatMessageRepo, ChatMessageRow, ConversationRepo, ConversationRow, INCOMING, MESSAGE_VERIFIED, NOT_SENT, OUTGOING, PENDING, REJECTED,
    UNVERIFIED, UnreadConversation,
};
use crate::storage::repos::jobs::{JobRepo, JobRow};
use crate::storage::repos::settings::{KEY_BOSS_ACCOUNT_ID, SettingsRepo};
use crate::util::{now_iso, sha256_hex};
use crate::zhipin::cookies::CookieBucket;
use crate::zhipin::history::{Friend, message_is_outgoing, message_time_iso, message_time_ms};
use crate::zhipin::mask::{mask_message, mask_text, message_text};

/// 详情里返回的最近消息条数缺省值（ARCH §9.2：≤ 20 条）。
pub const HISTORY_LIMIT: usize = 20;
/// `limit` 上限。
pub const MAX_MESSAGES: usize = 50;
/// 会话列表每页条数。
pub const LIST_PAGE_SIZE: usize = 50;
/// 全量同步时最多拉取多少个会话的历史（其余只建 / 刷新会话行）。
pub const SYNC_ALL_HISTORY_MAX: usize = 20;

/// 读取详情时是否把会话标记已读（PRD F-06 未读语义）。只有 REST 读取（界面打开会话）用 [`ReadMark::MarkRead`]；
/// MCP 读取、平台写执行器与人工核对后的重读用 [`ReadMark::KeepUnread`]——Agent 读过不等于用户看过。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadMark {
    MarkRead,
    KeepUnread,
}

/// 会话行视图：不含 `boss_remote_id`。
#[derive(Debug, Clone, Serialize)]
pub struct ConversationView {
    pub id: i64,
    pub project_id: i64,
    pub job_id: i64,
    pub job: JobBrief,
    pub hr_name: Option<String>,
    pub hr_title: Option<String>,
    pub greeting_sent_at: Option<String>,
    pub last_direction: Option<String>,
    pub last_message_at: Option<String>,
    pub last_synced_at: Option<String>,
    pub unread_count: i64,
    pub wechat_exchange_state: String,
    pub wechat_exchanged_at: Option<String>,
}

/// 列表项 / 岗位详情 `related.conversation`：会话行 + 最新一条消息预览。
#[derive(Debug, Clone, Serialize)]
pub struct ConversationSummary {
    #[serde(flatten)]
    pub conversation: ConversationView,
    /// 最新一条有内容的消息（脱敏后）；没有消息为 `null`。
    pub last_message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatMessageView {
    pub id: i64,
    pub direction: String,
    pub source: String,
    /// 已脱敏。
    pub content: String,
    pub delivery_state: String,
    pub sent_at: Option<String>,
}

impl From<ChatMessageRow> for ChatMessageView {
    fn from(row: ChatMessageRow) -> Self {
        Self {
            id: row.id,
            direction: row.direction,
            source: row.source,
            content: row.content,
            delivery_state: row.delivery_state,
            sent_at: row.sent_at,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ConversationDetail {
    #[serde(flatten)]
    pub conversation: ConversationView,
    /// 最近若干条，旧 → 新。
    pub messages: Vec<ChatMessageView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConversationPage {
    pub items: Vec<ConversationSummary>,
    pub page: u64,
    pub total: i64,
    pub has_more: bool,
}

/// 全量同步结果。
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct SyncReport {
    /// 平台好友列表里能配对到本地岗位、因而新建或刷新了会话行的数量。
    pub synced: usize,
    /// 其中新建的会话行。
    pub created: usize,
    /// 成功拉取并落库聊天历史的会话数。
    pub histories: usize,
    /// 历史拉取失败的会话数（好友列表本身失败则整体报错，不会走到这里）。
    pub failed: usize,
    /// 好友列表超过 5 页，或会话数超过全量同步的历史上限：请对这些岗位单独同步。
    pub truncated: bool,
}

/// 会话列表（最近消息在前）。
pub async fn list(state: &AppState, project_id: i64, page: u64) -> Result<ConversationPage, AppError> {
    let page = page.max(1);
    let offset = i64::try_from((page - 1).saturating_mul(LIST_PAGE_SIZE as u64)).unwrap_or(i64::MAX);
    let (total, rows) = state
        .db
        .with_conn(move |c| {
            let total = ConversationRepo::count(c, project_id)?;
            let rows = ConversationRepo::list(c, project_id, LIST_PAGE_SIZE + 1, offset.max(0) as usize)?;
            Ok((total, rows))
        })
        .await?;
    let has_more = rows.len() > LIST_PAGE_SIZE;
    let rows: Vec<ConversationRow> = rows.into_iter().take(LIST_PAGE_SIZE).collect();
    // 岗位随会话级联删除，行缺失只可能是竞态：跳过
    let items = state
        .db
        .with_conn(move |c| {
            rows.into_iter()
                .map(|row| match JobRepo::get(c, row.job_id)?.filter(|job| job.project_id == row.project_id) {
                    Some(job) => Ok(Some(summary(c, row, JobBrief::from(&job))?)),
                    None => Ok(None),
                })
                .collect::<rusqlite::Result<Vec<Option<ConversationSummary>>>>()
                .map(|items| items.into_iter().flatten().collect())
        })
        .await?;
    Ok(ConversationPage { items, page, total, has_more })
}

/// 有未读消息的岗位（`GET /conversations/unread`，PRD F-06）：最近消息在前，只含 `unread_count > 0` 的会话，不携带会话内容。
pub async fn unread(state: &AppState, project_id: i64) -> Result<Vec<UnreadConversation>, AppError> {
    state.db.with_conn(move |c| ConversationRepo::unread(c, project_id)).await
}

/// 详情（含最近 `limit` 条消息）；不属于该方向的 id → 404。`read` 决定是否标记已读（[`ReadMark`]）。
pub async fn get(state: &AppState, project_id: i64, id: i64, limit: usize, read: ReadMark) -> Result<ConversationDetail, AppError> {
    let row = state
        .db
        .with_conn(move |c| ConversationRepo::get(c, project_id, id))
        .await?
        .ok_or_else(|| AppError::not_found("会话不存在"))?;
    detail(state, row, limit, read).await
}

/// 单岗位会话：默认只读本地（没有会话为 `None`，不发网络）；`refresh` 先同步平台再返回。`read` 决定是否标记已读（[`ReadMark`]）。
pub async fn get_by_job(
    state: &AppState,
    project_id: i64,
    job_id: i64,
    refresh: bool,
    limit: usize,
    read: ReadMark,
) -> Result<Option<ConversationDetail>, AppError> {
    if refresh {
        return sync_job_with(state, project_id, job_id, limit, read).await;
    }
    let row = state.db.with_conn(move |c| ConversationRepo::by_job(c, project_id, job_id)).await?;
    match row {
        Some(row) => Ok(Some(detail(state, row, limit, read).await?)),
        None => Ok(None),
    }
}

/// MCP `list_conversations` 不带岗位时检查的最近岗位数。
pub const RECENT_JOBS: usize = 3;
/// MCP `list_conversations` 一次最多检查的岗位数。
pub const MAX_LIST_JOBS: usize = 5;

/// MCP `list_conversations` 的一项：岗位 id + 该岗位的会话（没有会话为 `None`）。
#[derive(Debug, Clone, Serialize)]
pub struct JobConversation {
    pub job_id: i64,
    pub conversation: Option<ConversationDetail>,
}

/// 按岗位批量读取会话（MCP `list_conversations`）：显式给出时 1–[`MAX_LIST_JOBS`] 个岗位（去重、保持给定顺序）；
/// 缺省取最近 [`RECENT_JOBS`] 个已缓存岗位（最新发现在前，与 `search_jobs` 缺省排序一致）。
/// `refresh` 语义同 [`get_by_job`]：为 true 时逐个同步平台并落库，任一失败即整体报错（此前已同步的已落库）。
/// 岗位不属于该方向 → 404。`read` 决定是否标记已读（[`ReadMark`]）。
pub async fn list_by_jobs(
    state: &AppState,
    project_id: i64,
    job_ids: Option<&[i64]>,
    refresh: bool,
    limit: usize,
    read: ReadMark,
) -> Result<Vec<JobConversation>, AppError> {
    let ids: Vec<i64> = match job_ids {
        Some(ids) => {
            if ids.is_empty() || ids.len() > MAX_LIST_JOBS {
                return Err(AppError::validation(format!("job_ids 须为 1–{MAX_LIST_JOBS} 个岗位")));
            }
            let mut unique: Vec<i64> = Vec::with_capacity(ids.len());
            for id in ids {
                if *id <= 0 {
                    return Err(AppError::validation("job_id 必须是正整数"));
                }
                if !unique.contains(id) {
                    unique.push(*id);
                }
            }
            unique
        }
        None => recent_job_ids(state, project_id).await?,
    };
    let mut items = Vec::with_capacity(ids.len());
    for job_id in ids {
        // 无论是否 refresh 都先确认岗位属于该方向：错误 id 得到 404 而不是「没有会话」
        require_job(state, project_id, job_id).await?;
        let conversation = get_by_job(state, project_id, job_id, refresh, limit, read).await?;
        items.push(JobConversation { job_id, conversation });
    }
    Ok(items)
}

/// 最近 [`RECENT_JOBS`] 个已缓存岗位 id（最新发现在前，与 `search_jobs` 缺省排序一致）。
async fn recent_job_ids(state: &AppState, project_id: i64) -> Result<Vec<i64>, AppError> {
    let filter = JobFilter::from_query(&json!({ "limit": RECENT_JOBS }), project_id, (MAX_LIST_JOBS as u64, RECENT_JOBS as u64))?;
    let (rows, _) = state.db.with_conn(move |c| JobRepo::list(c, &filter)).await?;
    // `JobRepo::list` 多取一行供调用方判断 has_more，这里不需要
    Ok(rows.into_iter().take(RECENT_JOBS).map(|job| job.id).collect())
}

/// 经 HTTPS 拉取该岗位的会话与历史并落库；平台侧没有会话（或岗位无 `encrypt_job_id`）时为 `None`。
/// `read` 决定返回详情前是否标记已读（[`ReadMark`]）：REST 同步按钮用 `MarkRead`，人工核对后的同步用 `KeepUnread`。
pub async fn sync_job(state: &AppState, project_id: i64, job_id: i64, read: ReadMark) -> Result<Option<ConversationDetail>, AppError> {
    sync_job_with(state, project_id, job_id, HISTORY_LIMIT, read).await
}

async fn sync_job_with(
    state: &AppState,
    project_id: i64,
    job_id: i64,
    limit: usize,
    read: ReadMark,
) -> Result<Option<ConversationDetail>, AppError> {
    match sync_job_row(state, project_id, job_id).await? {
        Some(row) => Ok(Some(detail(state, row, limit, read).await?)),
        None => Ok(None),
    }
}

/// 平台写前置同步（ARCH §10.2 会话行的第四个来源）：平台有、本地无 → 补建并拉历史；两边都没有 → `CONVERSATION_NOT_FOUND`。
pub async fn ensure_local_from_platform(state: &AppState, project_id: i64, job_id: i64) -> Result<ConversationRow, AppError> {
    sync_job_row(state, project_id, job_id)
        .await?
        .ok_or_else(|| AppError::with_code(ErrorCode::ConversationNotFound))
}

/// 同步一个岗位的会话行与历史：好友列表 → 按 `encrypt_job_id` 定位 → upsert 会话行 → 拉历史。
/// 平台好友列表里没有该岗位 → 不建行；本地已有则返回本地行，否则 `None`。会话内容一律脱敏后入库。
async fn sync_job_row(state: &AppState, project_id: i64, job_id: i64) -> Result<Option<ConversationRow>, AppError> {
    let job = require_job(state, project_id, job_id).await?;
    let encrypt_job_id = job
        .encrypt_job_id
        .clone()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| AppError::validation("该岗位缺少平台 encrypt_job_id，无法同步会话（请重新采集该岗位）"))?;
    let (bucket, cookie) = cookie_header(state, project_id)?;
    let friends = state.zhipin.fetch_friend_list(&cookie).await?;
    let Some(friend) = friends.find(&encrypt_job_id) else {
        let local = local_row(state, project_id, job_id).await?;
        // 好友列表被截断时「没找到」不可信：本地也没有就明确报错，而不是让平台写前置同步误判「从未沟通」
        if local.is_none() && friends.truncated {
            return Err(AppError::new(ErrorCode::ConversationNotFound, "好友列表超过 5 页且未找到该岗位的会话，请在 BOSS 中清理会话后重试"));
        }
        return Ok(local);
    };
    let hr_name = friend.hr_name.as_deref().map(mask_text);
    let hr_title = friend.hr_title.as_deref().map(mask_text);
    let ts = now_iso();
    let boss_remote_id = friend.encrypt_boss_id.clone();
    let id = state
        .db
        .with_conn(move |c| {
            ConversationRepo::upsert_from_platform(c, project_id, job_id, &boss_remote_id, hr_name.as_deref(), hr_title.as_deref(), &ts)
        })
        .await?;
    pull_history(state, &cookie, &bucket, id, friend).await?;
    local_row(state, project_id, job_id).await
}

/// 全量同步：好友列表 → 与本地岗位配对 → 逐个 upsert；前 [`SYNC_ALL_HISTORY_MAX`] 个会话拉历史。
pub async fn sync_all(state: &AppState, project_id: i64) -> Result<SyncReport, AppError> {
    let (bucket, cookie) = cookie_header(state, project_id)?;
    let friends = state.zhipin.fetch_friend_list(&cookie).await?;
    let ids: Vec<String> = friends.friends.iter().map(|f| f.encrypt_job_id.clone()).collect();
    let jobs: HashMap<String, JobRow> = state
        .db
        .with_conn(move |c| JobRepo::list_by_encrypt_job_ids(c, project_id, &ids))
        .await?
        .into_iter()
        .flat_map(|job| job.encrypt_job_id.clone().map(|key| (key, job)))
        .collect();
    let mut report = SyncReport { truncated: friends.truncated, ..SyncReport::default() };
    for friend in &friends.friends {
        let Some(job) = jobs.get(&friend.encrypt_job_id) else { continue };
        let (job_id, ts, boss_remote_id) = (job.id, now_iso(), friend.encrypt_boss_id.clone());
        let (hr_name, hr_title) = (friend.hr_name.as_deref().map(mask_text), friend.hr_title.as_deref().map(mask_text));
        let (existed, conversation_id) = state
            .db
            .with_conn(move |c| {
                let existed = ConversationRepo::by_job(c, project_id, job_id)?.is_some();
                let id =
                    ConversationRepo::upsert_from_platform(c, project_id, job_id, &boss_remote_id, hr_name.as_deref(), hr_title.as_deref(), &ts)?;
                Ok((existed, id))
            })
            .await?;
        report.synced += 1;
        if !existed {
            report.created += 1;
        }
        if report.histories + report.failed < SYNC_ALL_HISTORY_MAX {
            // 单个会话的历史失败不中断全量同步（计入 failed）；好友列表已成功，会话行都已建好
            match pull_history(state, &cookie, &bucket, conversation_id, friend).await {
                Ok(_) => report.histories += 1,
                Err(e) => {
                    tracing::warn!(error = %e, job_id, "conversation history sync failed");
                    report.failed += 1;
                }
            }
        }
    }
    if report.synced > SYNC_ALL_HISTORY_MAX {
        report.truncated = true;
    }
    Ok(report)
}

/// 岗位详情 `related.conversation`：该岗位的会话摘要（没有会话为 `None`）。在 `with_conn` 闭包内调用。
pub fn job_summary(c: &Connection, job: &JobRow) -> rusqlite::Result<Option<ConversationSummary>> {
    match ConversationRepo::by_job(c, job.project_id, job.id)? {
        Some(row) => Ok(Some(summary(c, row, JobBrief::from(job))?)),
        None => Ok(None),
    }
}

/// 拉取并落库一段聊天历史（平台 `historyMsg`）。返回新插入的条数。
async fn pull_history(
    state: &AppState,
    cookie: &str,
    bucket: &CookieBucket,
    conversation_id: i64,
    friend: &Friend,
) -> Result<usize, AppError> {
    let my_uid = my_user_id(state, bucket, cookie).await?;
    let items = state.zhipin.fetch_history(cookie, &friend.encrypt_boss_id).await?;
    store_history(state, conversation_id, my_uid, &items).await
}

/// 本人的平台用户 id（判定消息方向）：桶上绑定的账号 → 设置里的账号 → `getUserInfo`。
async fn my_user_id(state: &AppState, bucket: &CookieBucket, cookie: &str) -> Result<i64, AppError> {
    if let Some(id) = bucket.account_id {
        return Ok(id);
    }
    let bound = state.db.with_conn(|c| SettingsRepo::get(c, KEY_BOSS_ACCOUNT_ID)).await?;
    if let Some(id) = bound.and_then(|s| s.trim().parse::<i64>().ok()) {
        return Ok(id);
    }
    Ok(state.zhipin.get_user_info(cookie).await?.user_id)
}

/// 一条历史消息落库前的形态（已脱敏、已判方向）。
struct HistoryItem {
    outgoing: bool,
    content: String,
    sent_at: Option<String>,
    /// 平台时间（Unix 秒）：按时间吻合认领本地外发行的依据。
    ts: Option<i64>,
    /// 外发行原文的哈希：认领本地外发行的依据。
    text_sha256: Option<String>,
}

impl HistoryItem {
    /// 非对象、或判不出方向（缺 from / to 或都不是本人）的条目跳过。
    fn parse(item: &Value, my_uid: i64) -> Option<Self> {
        let content = mask_message(item)?;
        let outgoing = message_is_outgoing(item, my_uid)?;
        let sent_at = message_time_iso(item);
        let ts = message_time_ms(item).map(|ms| ms / 1_000);
        let text_sha256 = outgoing.then(|| message_text(item).map(|text| sha256_hex(text.as_bytes()))).flatten();
        Some(Self { outgoing, content, sent_at, ts, text_sha256 })
    }
}

/// 本地外发行与平台历史条目的时间差在此之内视为同一条消息：本地记的是越过尝试点 / 核验时刻，平台记的是服务器时刻，
/// 正常只差一次网络往返与本机时钟误差。同一收件人 5 分钟内的相同文本会被判 `already_sent` 不再发送（AC-10-19），
/// 所以按 2 分钟认领时至多只有一行能和时间吻合。
const CLAIM_TOLERANCE_S: i64 = 120;
/// 不靠时间吻合的认领档位：排在所有时间吻合的行之后。
const CLAIM_UNTIMED_RANK: i64 = CLAIM_TOLERANCE_S + 1;
/// 人工补录「已送达」后内容仍空白的行的档位（时间对不上也认：本机时钟偏差不该让它永远补不齐）：排在最后。
const CLAIM_BLANK_RANK: i64 = CLAIM_UNTIMED_RANK + 1;

/// 这条平台外发条目能否认领本地行 `row`（同会话、同 `text_sha256`），以及优先级（越小越先）。
/// 已人工判定没发出去的结局（`not_sent` / `rejected`）永不认领；`already_sent` 是本地防重标记，
/// 平台历史出现后仍按同哈希与时间认领原行并升级为已核验；时间与平台条目吻合的行按时间差排；
/// 本地没有时间的行、平台条目没有时间时尚未确认送达的行（`pending` / `unverified`）排在其后，内容仍空白的行最后。
/// 已核验、有内容且时间对不上的行是另一条内容相同的消息：另插一条平台行，不改写它。
fn claim_rank(row: &ChatMessageRow, item_ts: Option<i64>) -> Option<i64> {
    if matches!(row.delivery_state.as_str(), NOT_SENT | REJECTED) {
        return None;
    }
    let row_ts = row.sent_at.as_deref().and_then(|at| OffsetDateTime::parse(at, &Rfc3339).ok()).map(|t| t.unix_timestamp());
    match (row_ts, item_ts) {
        (Some(row_ts), Some(item_ts)) => {
            let delta = (row_ts - item_ts).abs();
            if delta <= CLAIM_TOLERANCE_S {
                Some(delta)
            } else if row.content.is_empty() {
                Some(CLAIM_BLANK_RANK)
            } else {
                None
            }
        }
        _ if row_ts.is_none() || row.content.is_empty() || matches!(row.delivery_state.as_str(), PENDING | UNVERIFIED) => Some(CLAIM_UNTIMED_RANK),
        _ => None,
    }
}

/// 历史落库（单一事务）：按时间升序 → 去重（同方向 / 同内容 / 同时间）→ 外发行按 `text_sha256` 认领本地行（时间吻合的优先，
/// 其次尚未确认送达或没有时间的行，最后是内容仍空白的行；补内容与平台时间）或插入平台行 → 更新最近消息 → 重算未读数。已核验的外发行带
/// 平台时间（[`crate::messaging::execute`]），所以同一条消息再次同步时直接按时间去重。`greeting_sent_at` 不在这里写（只由发送招呼写）。
pub async fn store_history(state: &AppState, conversation_id: i64, my_uid: i64, items: &[Value]) -> Result<usize, AppError> {
    let mut parsed: Vec<HistoryItem> = items.iter().filter_map(|item| HistoryItem::parse(item, my_uid)).collect();
    // 时间未知的保持平台顺序排在最后；同一 ISO 偏移下文本序即时间序
    parsed.sort_by(|a, b| match (&a.sent_at, &b.sent_at) {
        (Some(x), Some(y)) => x.cmp(y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    state
        .db
        .with_conn(move |c| {
            let tx = c.unchecked_transaction()?;
            let mut inserted = 0;
            let mut latest: Option<(bool, &str)> = None;
            for item in &parsed {
                let direction = if item.outgoing { OUTGOING } else { INCOMING };
                if !ChatMessageRepo::exists(&tx, conversation_id, direction, &item.content, item.sent_at.as_deref())? {
                    let claimable = match &item.text_sha256 {
                        Some(hash) => ChatMessageRepo::outgoing_by_hash(&tx, conversation_id, hash)?
                            .into_iter()
                            .filter_map(|row| claim_rank(&row, item.ts).map(|rank| (rank, row)))
                            .min_by_key(|(rank, _)| *rank)
                            .map(|(_, row)| row),
                        None => None,
                    };
                    match claimable {
                        Some(row) => {
                            ChatMessageRepo::update_delivery(&tx, row.id, MESSAGE_VERIFIED, Some(&item.content), item.sent_at.as_deref())?;
                        }
                        None => {
                            ChatMessageRepo::insert_platform(&tx, conversation_id, direction, &item.content, item.sent_at.as_deref())?;
                            inserted += 1;
                        }
                    }
                }
                if let Some(at) = item.sent_at.as_deref() {
                    latest = Some((item.outgoing, at));
                }
            }
            if let Some((outgoing, at)) = latest {
                ConversationRepo::set_last_message(&tx, conversation_id, if outgoing { OUTGOING } else { INCOMING }, at)?;
            }
            ConversationRepo::recompute_unread(&tx, conversation_id)?;
            tx.commit()?;
            Ok(inserted)
        })
        .await
}

/// 岗位存在且属于该方向（`JobRepo::get` 不按方向过滤，这里显式比对）；否则 404。平台写预览 / 执行同样用它。
pub(crate) async fn require_job(state: &AppState, project_id: i64, job_id: i64) -> Result<JobRow, AppError> {
    state
        .db
        .with_conn(move |c| JobRepo::get(c, job_id))
        .await?
        .filter(|job| job.project_id == project_id)
        .ok_or_else(|| AppError::not_found("岗位不存在"))
}

async fn local_row(state: &AppState, project_id: i64, job_id: i64) -> Result<Option<ConversationRow>, AppError> {
    state.db.with_conn(move |c| ConversationRepo::by_job(c, project_id, job_id)).await
}

/// 方向 Cookie 桶与请求头：桶不在 → `COOKIE_NOT_READY`（不借用其他方向，ARCH §11.5）。平台写预览 / 执行同样用它。
pub(crate) fn cookie_header(state: &AppState, project_id: i64) -> Result<(CookieBucket, String), AppError> {
    let not_ready = || AppError::cookie_not_ready("方向登录态未就绪，请先刷新登录态");
    let bucket = state.cookies.get(project_id).ok_or_else(not_ready)?;
    let header = bucket.header().ok_or_else(not_ready)?;
    Ok((bucket, header))
}

/// 组装详情。`read` 为 [`ReadMark::MarkRead`] 时在同一次数据库访问里先标记已读并重读会话行：响应里的 `unread_count` 已是 0，
/// 不会在界面清掉徽标之后又带着旧值回来。
async fn detail(state: &AppState, row: ConversationRow, limit: usize, read: ReadMark) -> Result<ConversationDetail, AppError> {
    let (conversation_id, project_id, job_id) = (row.id, row.project_id, row.job_id);
    let mark_read = read == ReadMark::MarkRead;
    let (job, row, messages) = state
        .db
        .with_conn(move |c| {
            let job = JobRepo::get(c, job_id)?.filter(|job| job.project_id == project_id);
            let row = if mark_read && job.is_some() {
                ConversationRepo::mark_read(c, conversation_id, &now_iso())?;
                ConversationRepo::get(c, project_id, conversation_id)?.unwrap_or(row)
            } else {
                row
            };
            let messages = ChatMessageRepo::latest(c, conversation_id, limit)?;
            Ok((job, row, messages))
        })
        .await?;
    let job = job.ok_or_else(|| AppError::not_found("岗位不存在"))?;
    Ok(ConversationDetail { conversation: view(row, JobBrief::from(&job)), messages: messages.into_iter().map(ChatMessageView::from).collect() })
}

fn view(row: ConversationRow, job: JobBrief) -> ConversationView {
    ConversationView {
        id: row.id,
        project_id: row.project_id,
        job_id: row.job_id,
        job,
        hr_name: row.hr_name,
        hr_title: row.hr_title,
        greeting_sent_at: row.greeting_sent_at,
        last_direction: row.last_direction,
        last_message_at: row.last_message_at,
        last_synced_at: row.last_synced_at,
        unread_count: row.unread_count,
        wechat_exchange_state: row.wechat_exchange_state,
        wechat_exchanged_at: row.wechat_exchanged_at,
    }
}

fn summary(c: &Connection, row: ConversationRow, job: JobBrief) -> rusqlite::Result<ConversationSummary> {
    let last_message = ChatMessageRepo::latest_content(c, row.id)?;
    Ok(ConversationSummary { conversation: view(row, job), last_message })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::storage::repos::conversations::ALREADY_SENT;
    use crate::util::iso_at;

    #[test]
    fn history_item_is_masked_direction_aware_and_hashed_only_for_outgoing() {
        let incoming = HistoryItem::parse(&json!({ "from": { "uid": 7 }, "to": { "uid": 42 }, "text": "手机 13800138000", "time": 1_700_000_000 }), 42).unwrap();
        assert_eq!((incoming.outgoing, incoming.content.as_str()), (false, "手机 [redacted]"));
        // 秒级时间换算后按本地偏移输出（与 `util::iso_at` 一致）
        let expected = iso_at(OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap());
        assert_eq!(incoming.sent_at.as_deref(), Some(expected.as_str()));
        assert!(incoming.text_sha256.is_none());
        let outgoing = HistoryItem::parse(&json!({ "from": { "uid": 42 }, "to": { "uid": 7 }, "text": "您好" }), 42).unwrap();
        assert_eq!((outgoing.outgoing, outgoing.content.as_str(), outgoing.sent_at.as_deref()), (true, "您好", None));
        assert_eq!(outgoing.text_sha256.as_deref(), Some(sha256_hex("您好".as_bytes()).as_str()));
        // 交换卡片 → 占位符；非文本 → 占位符；判不出方向 / 非对象 → 跳过
        let card = HistoryItem::parse(&json!({ "from": { "uid": 7 }, "to": { "uid": 42 }, "text": "微信号 abc_12345", "isExchangeCard": true }), 42).unwrap();
        assert_eq!(card.content, crate::zhipin::mask::EXCHANGE_CARD_PLACEHOLDER);
        let image = HistoryItem::parse(&json!({ "from": { "uid": 7 }, "to": { "uid": 42 }, "type": 2 }), 42).unwrap();
        assert_eq!(image.content, crate::zhipin::mask::NON_TEXT_PLACEHOLDER);
        assert!(HistoryItem::parse(&json!({ "from": { "uid": 7 }, "to": { "uid": 8 }, "text": "x" }), 42).is_none());
        assert!(HistoryItem::parse(&json!({ "text": "x" }), 42).is_none());
        assert!(HistoryItem::parse(&json!("x"), 42).is_none());
    }

    fn row(state: &str, sent_at: Option<&str>) -> ChatMessageRow {
        let sent_at = sent_at.map(|s| OffsetDateTime::parse(s, &Rfc3339).unwrap()).map(iso_at);
        ChatMessageRow {
            id: 1,
            conversation_id: 1,
            direction: OUTGOING.to_owned(),
            source: "platform".to_owned(),
            content: "您好".to_owned(),
            delivery_state: state.to_owned(),
            confirmation_id: None,
            text_sha256: None,
            sent_at,
        }
    }

    /// 平台条目的时间（Unix 秒）。
    const ITEM_TS: i64 = 1_700_020_000;

    #[test]
    fn claim_rank_prefers_a_matching_time_then_unconfirmed_or_untimed_rows_and_never_final_negatives() {
        let at = |ts: i64| OffsetDateTime::from_unix_timestamp(ts).unwrap();
        let iso = |ts: i64| iso_at(at(ts));
        // 时间吻合：按时间差排；已核验与 already_sent 防重行都可以被认领（补内容 / 采用平台时间）
        assert_eq!(claim_rank(&row(MESSAGE_VERIFIED, Some(&iso(ITEM_TS))), Some(ITEM_TS)), Some(0));
        assert_eq!(claim_rank(&row(MESSAGE_VERIFIED, Some(&iso(ITEM_TS + 90))), Some(ITEM_TS)), Some(90));
        assert_eq!(claim_rank(&row(MESSAGE_VERIFIED, Some(&iso(ITEM_TS - 90))), Some(ITEM_TS)), Some(90));
        assert_eq!(claim_rank(&row(ALREADY_SENT, Some(&iso(ITEM_TS + 90))), Some(ITEM_TS)), Some(90));
        assert_eq!(claim_rank(&row(ALREADY_SENT, Some(&iso(ITEM_TS))), None), None);
        // 时间对不上的已核验行是另一条内容相同的消息
        assert_eq!(claim_rank(&row(MESSAGE_VERIFIED, Some(&iso(ITEM_TS + CLAIM_TOLERANCE_S + 1))), Some(ITEM_TS)), None);
        assert_eq!(claim_rank(&row(MESSAGE_VERIFIED, Some(&iso(ITEM_TS - 3_600))), Some(ITEM_TS)), None);
        // 人工补录后内容仍空白的行：时间对不上也认，但排在本地没有时间的行之后
        let mut blank = row(MESSAGE_VERIFIED, Some(&iso(ITEM_TS - 3_600)));
        blank.content = String::new();
        assert_eq!(claim_rank(&blank, Some(ITEM_TS)), Some(CLAIM_BLANK_RANK));
        blank.content = "您好".to_owned();
        assert_eq!(claim_rank(&blank, Some(ITEM_TS)), None);
        // 本地没有时间的行（越过尝试点后尚未确认送达的 pending / unverified 行）：排在其后
        assert_eq!(claim_rank(&row(PENDING, None), Some(ITEM_TS)), Some(CLAIM_UNTIMED_RANK));
        assert_eq!(claim_rank(&row(UNVERIFIED, None), None), Some(CLAIM_UNTIMED_RANK));
        // 平台条目没有时间：只认没有时间的行与尚未确认送达的行
        assert_eq!(claim_rank(&row(PENDING, None), None), Some(CLAIM_UNTIMED_RANK));
        assert_eq!(claim_rank(&row(UNVERIFIED, Some(&iso(ITEM_TS))), None), Some(CLAIM_UNTIMED_RANK));
        assert_eq!(claim_rank(&row(MESSAGE_VERIFIED, Some(&iso(ITEM_TS))), None), None);
        // 已人工判定没发出去的结局永不认领；already_sent 只是防重标记，平台历史可认领它
        for state in [NOT_SENT, REJECTED] {
            assert_eq!(claim_rank(&row(state, None), Some(ITEM_TS)), None, "{state}");
            assert_eq!(claim_rank(&row(state, Some(&iso(ITEM_TS))), None), None, "{state}");
        }
        assert_eq!(claim_rank(&row(ALREADY_SENT, None), Some(ITEM_TS)), Some(CLAIM_UNTIMED_RANK));
    }
}
