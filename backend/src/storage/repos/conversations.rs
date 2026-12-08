//! `conversations` 与 `chat_messages` 表（ARCH §10.2；PRD F-06 / F-10-01 / F-10-09）：每个岗位一行会话，消息**脱敏后**入库。
//! 会话行的四个来源（发送招呼、`refresh` 读取、REST 同步、平台写前置同步）都经 [`ConversationRepo::upsert_from_platform`]；
//! 平台写执行器创建的 outgoing `pending` 行由历史同步按 `text_sha256` 认领，而不是重复插入（[`crate::conversations`]）。
//!
//! 未读数：`unread_count` 恒等于对方消息中 `sent_at` 晚于已读水位 `last_read_at` 的条数（[`ConversationRepo::recompute_unread`]，
//! 历史同步落库后重算）。行首次创建时水位取创建时刻，此前已有的消息都算已读；水位只由 [`ConversationRepo::mark_read`] 前移
//! （REST 读过会话 / 本人发送成功），为 NULL 的行未读数按 0 处理。

use std::fmt;

use rusqlite::{Connection, OptionalExtension, params};

use crate::zhipin::ws::mask_secret;

pub const INCOMING: &str = "incoming";
pub const OUTGOING: &str = "outgoing";
pub const SOURCE_PLATFORM: &str = "platform";
pub const SOURCE_AGENT_DRAFT: &str = "agent_draft";
pub const SOURCE_USER: &str = "user";
/// outgoing 平台写的初始状态（与 attempt `attempted` 同一事务创建）。
pub const PENDING: &str = "pending";
pub const MESSAGE_VERIFIED: &str = "message_verified";
pub const ALREADY_SENT: &str = "already_sent";
pub const REJECTED: &str = "rejected";
pub const UNVERIFIED: &str = "unverified";
/// 仅由人工核对 resolve 写入。
pub const NOT_SENT: &str = "not_sent";
/// 全部消息送达状态（入参校验用）。
pub const DELIVERY_STATES: [&str; 6] = [PENDING, MESSAGE_VERIFIED, ALREADY_SENT, REJECTED, UNVERIFIED, NOT_SENT];

pub const WECHAT_NONE: &str = "none";
/// 点击后页面上的交换卡片数增加。
pub const WECHAT_EXCHANGE_VERIFIED: &str = "exchange_verified";
/// 页面上已有交换卡片（点击之前读到，或人工核对确认）。
pub const WECHAT_ALREADY_EXCHANGED: &str = "already_exchanged";
/// 平台拒绝（验证页 / 点击被拒）或「换微信」按钮不可用。
pub const WECHAT_FAILED: &str = "failed";
/// none / exchange_verified / already_exchanged / unverified / failed（rejected 归 failed）。
pub const WECHAT_STATES: [&str; 5] = [WECHAT_NONE, WECHAT_EXCHANGE_VERIFIED, WECHAT_ALREADY_EXCHANGED, UNVERIFIED, WECHAT_FAILED];
/// 已确认交换成功的状态：只有它们记交换时间。
pub const WECHAT_EXCHANGED_STATES: [&str; 2] = [WECHAT_EXCHANGE_VERIFIED, WECHAT_ALREADY_EXCHANGED];

/// `conversations` 一行。`boss_remote_id` 不展示、不入日志（`Debug` 打掩码）。
#[derive(Clone, PartialEq, Eq)]
pub struct ConversationRow {
    pub id: i64,
    pub project_id: i64,
    pub job_id: i64,
    pub boss_remote_id: Option<String>,
    pub hr_name: Option<String>,
    pub hr_title: Option<String>,
    pub greeting_sent_at: Option<String>,
    pub last_direction: Option<String>,
    pub last_message_at: Option<String>,
    pub last_synced_at: Option<String>,
    pub unread_count: i64,
    pub wechat_exchange_state: String,
    pub wechat_exchanged_at: Option<String>,
    /// 已读水位（ISO-8601）：对方消息中时间晚于它的条数即 `unread_count`；`None` → 未读数按 0 处理。
    pub last_read_at: Option<String>,
}

impl fmt::Debug for ConversationRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConversationRow")
            .field("id", &self.id)
            .field("project_id", &self.project_id)
            .field("job_id", &self.job_id)
            .field("boss_remote_id", &self.boss_remote_id.as_deref().map(mask_secret))
            .field("hr_name", &self.hr_name)
            .field("hr_title", &self.hr_title)
            .field("greeting_sent_at", &self.greeting_sent_at)
            .field("last_direction", &self.last_direction)
            .field("last_message_at", &self.last_message_at)
            .field("last_synced_at", &self.last_synced_at)
            .field("unread_count", &self.unread_count)
            .field("wechat_exchange_state", &self.wechat_exchange_state)
            .field("wechat_exchanged_at", &self.wechat_exchanged_at)
            .field("last_read_at", &self.last_read_at)
            .finish()
    }
}

const COLS: &str = "id, project_id, job_id, boss_remote_id, hr_name, hr_title, greeting_sent_at, last_direction, last_message_at, \
                    last_synced_at, unread_count, wechat_exchange_state, wechat_exchanged_at, last_read_at";

pub struct ConversationRepo;

impl ConversationRepo {
    pub fn get(conn: &Connection, project_id: i64, id: i64) -> rusqlite::Result<Option<ConversationRow>> {
        conn.query_row(&format!("SELECT {COLS} FROM conversations WHERE project_id = ?1 AND id = ?2"), params![project_id, id], row_to_conversation)
            .optional()
    }

    pub fn by_job(conn: &Connection, project_id: i64, job_id: i64) -> rusqlite::Result<Option<ConversationRow>> {
        conn.query_row(
            &format!("SELECT {COLS} FROM conversations WHERE project_id = ?1 AND job_id = ?2"),
            params![project_id, job_id],
            row_to_conversation,
        )
        .optional()
    }

    /// 最近消息在前；没有消息的会话按同步时间、再按 id 倒序垫底。
    pub fn list(conn: &Connection, project_id: i64, limit: usize, offset: usize) -> rusqlite::Result<Vec<ConversationRow>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLS} FROM conversations WHERE project_id = ?1
             ORDER BY COALESCE(last_message_at, '') DESC, COALESCE(last_synced_at, '') DESC, id DESC LIMIT ?2 OFFSET ?3"
        ))?;
        let rows = stmt.query_map(params![project_id, limit as i64, offset as i64], row_to_conversation)?;
        rows.collect()
    }

    pub fn count(conn: &Connection, project_id: i64) -> rusqlite::Result<i64> {
        conn.query_row("SELECT COUNT(*) FROM conversations WHERE project_id = ?1", params![project_id], |r| r.get(0))
    }

    /// 以平台好友列表为准 upsert（唯一索引 `(project_id, job_id)`）：`boss_remote_id` 与本次读到的 HR 姓名 / 职位覆盖为最新
    /// （平台没给则保留旧值），`last_synced_at` 更新；本地状态列（招呼时间 / 最近消息 / 换微信）不动。返回行 id。
    /// 新建行的已读水位取 `ts`（此前已有的消息都算已读）；已有行的水位只在还是 NULL 时补成 `ts`，否则不动。
    pub fn upsert_from_platform(
        conn: &Connection,
        project_id: i64,
        job_id: i64,
        boss_remote_id: &str,
        hr_name: Option<&str>,
        hr_title: Option<&str>,
        ts: &str,
    ) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO conversations (project_id, job_id, boss_remote_id, hr_name, hr_title, last_synced_at, last_read_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
             ON CONFLICT(project_id, job_id) DO UPDATE SET
                boss_remote_id = excluded.boss_remote_id,
                hr_name = COALESCE(excluded.hr_name, conversations.hr_name),
                hr_title = COALESCE(excluded.hr_title, conversations.hr_title),
                last_synced_at = excluded.last_synced_at,
                last_read_at = COALESCE(conversations.last_read_at, excluded.last_read_at)",
            params![project_id, job_id, boss_remote_id, hr_name, hr_title, ts],
        )?;
        conn.query_row("SELECT id FROM conversations WHERE project_id = ?1 AND job_id = ?2", params![project_id, job_id], |r| r.get(0))
    }

    /// 本地补建会话行（发招呼成功但拿不到平台 `boss_remote_id` 时）：已存在则返回现有 id，不动任何列；新建行的已读水位取 `ts`。
    pub fn ensure_local(conn: &Connection, project_id: i64, job_id: i64, ts: &str) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO conversations (project_id, job_id, last_read_at) VALUES (?1, ?2, ?3) ON CONFLICT(project_id, job_id) DO NOTHING",
            params![project_id, job_id, ts],
        )?;
        conn.query_row("SELECT id FROM conversations WHERE project_id = ?1 AND job_id = ?2", params![project_id, job_id], |r| r.get(0))
    }

    /// 招呼已发出（verified / `already_greeted`）：只在还没有时间时写入，返回影响行数。
    pub fn set_greeting_sent(conn: &Connection, id: i64, ts: &str) -> rusqlite::Result<usize> {
        conn.execute("UPDATE conversations SET greeting_sent_at = COALESCE(greeting_sent_at, ?2) WHERE id = ?1", params![id, ts])
    }

    /// 最近一条消息：只在新时间不早于已有时间（或为空）时更新。
    pub fn set_last_message(conn: &Connection, id: i64, direction: &str, at: &str) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE conversations SET last_direction = ?2, last_message_at = ?3 WHERE id = ?1 AND COALESCE(last_message_at, '') <= ?3",
            params![id, direction, at],
        )
    }

    /// 换微信状态（须为 [`WECHAT_STATES`] 之一）；`at` 为交换时间，只有 [`WECHAT_EXCHANGED_STATES`] 才写入——
    /// `unverified` / `failed` 只表示这一次没确认成功，不代表交换发生过。
    pub fn set_wechat_state(conn: &Connection, id: i64, state: &str, at: &str) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE conversations SET wechat_exchange_state = ?2,
             wechat_exchanged_at = CASE WHEN ?2 IN ('exchange_verified', 'already_exchanged') THEN ?3 ELSE NULL END
             WHERE id = ?1",
            params![id, state, at],
        )
    }

    /// 重算未读数：对方（incoming）消息中时间晚于已读水位的条数；水位为 NULL 或消息时间未知的条目不计。
    /// 历史落库（[`crate::conversations::store_history`]）与 [`Self::mark_read`] 之后调用。
    pub fn recompute_unread(conn: &Connection, id: i64) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE conversations SET unread_count =
                (SELECT COUNT(*) FROM chat_messages m
                  WHERE m.conversation_id = conversations.id AND m.direction = ?2 AND m.sent_at IS NOT NULL
                    AND conversations.last_read_at IS NOT NULL AND m.sent_at > conversations.last_read_at)
             WHERE id = ?1",
            params![id, INCOMING],
        )
    }

    /// 标记已读（用户在界面上读过会话，或本人发送成功）：水位前移到 `ts`——但不早于库里的最近一条消息（读过即全部看过，
    /// 平台时钟略快时刚同步进来的消息才不会读不掉）与已有水位——然后重算未读数。
    pub fn mark_read(conn: &Connection, id: i64, ts: &str) -> rusqlite::Result<()> {
        conn.execute(
            "UPDATE conversations
             SET last_read_at = MAX(COALESCE(last_read_at, ''), COALESCE(last_message_at, ''), ?2)
             WHERE id = ?1",
            params![id, ts],
        )?;
        Self::recompute_unread(conn, id)?;
        Ok(())
    }

    /// 有未读消息的会话（`GET /conversations/unread`）：最近消息在前，只含 `unread_count > 0` 的行。
    pub fn unread(conn: &Connection, project_id: i64) -> rusqlite::Result<Vec<UnreadConversation>> {
        let mut stmt = conn.prepare(
            "SELECT job_id, unread_count, last_message_at FROM conversations
             WHERE project_id = ?1 AND unread_count > 0
             ORDER BY COALESCE(last_message_at, '') DESC, id DESC",
        )?;
        let rows = stmt.query_map(params![project_id], |r| {
            Ok(UnreadConversation { job_id: r.get(0)?, unread_count: r.get(1)?, last_message_at: r.get(2)? })
        })?;
        rows.collect()
    }
}

/// 有未读消息的会话（岗位 id + 条数）：不携带会话内容。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct UnreadConversation {
    pub job_id: i64,
    pub unread_count: i64,
    pub last_message_at: Option<String>,
}

fn row_to_conversation(r: &rusqlite::Row<'_>) -> rusqlite::Result<ConversationRow> {
    Ok(ConversationRow {
        id: r.get(0)?,
        project_id: r.get(1)?,
        job_id: r.get(2)?,
        boss_remote_id: r.get(3)?,
        hr_name: r.get(4)?,
        hr_title: r.get(5)?,
        greeting_sent_at: r.get(6)?,
        last_direction: r.get(7)?,
        last_message_at: r.get(8)?,
        last_synced_at: r.get(9)?,
        unread_count: r.get(10)?,
        wechat_exchange_state: r.get(11)?,
        wechat_exchanged_at: r.get(12)?,
        last_read_at: r.get(13)?,
    })
}

/// `chat_messages` 一行；`content` 已脱敏。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessageRow {
    pub id: i64,
    pub conversation_id: i64,
    pub direction: String,
    pub source: String,
    pub content: String,
    pub delivery_state: String,
    pub confirmation_id: Option<String>,
    pub text_sha256: Option<String>,
    pub sent_at: Option<String>,
}

/// 时间排序键：`sent_at` 为空（本地 pending 行）视为最新。
const NEWEST_FIRST: &str = "ORDER BY (sent_at IS NULL) DESC, sent_at DESC, id DESC";
const OLDEST_FIRST: &str = "ORDER BY (sent_at IS NULL), sent_at, id";

const MESSAGE_COLS: &str = "id, conversation_id, direction, source, content, delivery_state, confirmation_id, text_sha256, sent_at";

pub struct ChatMessageRepo;

impl ChatMessageRepo {
    /// 某会话全部消息，旧 → 新。
    pub fn list(conn: &Connection, conversation_id: i64) -> rusqlite::Result<Vec<ChatMessageRow>> {
        let mut stmt = conn.prepare(&format!("SELECT {MESSAGE_COLS} FROM chat_messages WHERE conversation_id = ?1 {OLDEST_FIRST}"))?;
        let rows = stmt.query_map(params![conversation_id], row_to_message)?;
        rows.collect()
    }

    /// 最近 `limit` 条，旧 → 新（界面按时间顺序展示）。
    pub fn latest(conn: &Connection, conversation_id: i64, limit: usize) -> rusqlite::Result<Vec<ChatMessageRow>> {
        let mut stmt =
            conn.prepare(&format!("SELECT {MESSAGE_COLS} FROM (SELECT * FROM chat_messages WHERE conversation_id = ?1 {NEWEST_FIRST} LIMIT ?2) {OLDEST_FIRST}"))?;
        let rows = stmt.query_map(params![conversation_id, limit as i64], row_to_message)?;
        rows.collect()
    }

    /// 最新一条有内容的消息（会话列表预览）。
    pub fn latest_content(conn: &Connection, conversation_id: i64) -> rusqlite::Result<Option<String>> {
        conn.query_row(
            &format!("SELECT content FROM chat_messages WHERE conversation_id = ?1 AND content <> '' {NEWEST_FIRST} LIMIT 1"),
            params![conversation_id],
            |r| r.get(0),
        )
        .optional()
    }

    /// 同方向、同内容、同时间（空时间相等即算）的行是否已存在：历史同步的去重依据。
    pub fn exists(conn: &Connection, conversation_id: i64, direction: &str, content: &str, sent_at: Option<&str>) -> rusqlite::Result<bool> {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_messages WHERE conversation_id = ?1 AND direction = ?2 AND content = ?3 AND sent_at IS ?4)",
            params![conversation_id, direction, content, sent_at],
            |r| r.get(0),
        )
    }

    /// 平台历史同步插入的一条（内容已脱敏；时间未知为 `None`）。
    pub fn insert_platform(conn: &Connection, conversation_id: i64, direction: &str, content: &str, sent_at: Option<&str>) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO chat_messages (conversation_id, direction, source, content, delivery_state, sent_at)
             VALUES (?1, ?2, 'platform', ?3, 'message_verified', ?4)",
            params![conversation_id, direction, content, sent_at],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// 平台写执行器创建的外发行（与 attempt `attempted` 同一事务）：`pending`，`sent_at` 为空。
    pub fn insert_outgoing(
        conn: &Connection,
        conversation_id: i64,
        source: &str,
        confirmation_id: &str,
        text_sha256: &str,
    ) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO chat_messages (conversation_id, direction, source, content, delivery_state, confirmation_id, text_sha256)
             VALUES (?1, 'outgoing', ?2, '', 'pending', ?3, ?4)",
            params![conversation_id, source, confirmation_id, text_sha256],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// 同一会话里指定哈希的外发行（历史同步 / 人工核对按 `text_sha256` 认领），旧 → 新。
    pub fn outgoing_by_hash(conn: &Connection, conversation_id: i64, text_sha256: &str) -> rusqlite::Result<Vec<ChatMessageRow>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {MESSAGE_COLS} FROM chat_messages
             WHERE conversation_id = ?1 AND direction = 'outgoing' AND text_sha256 = ?2 {OLDEST_FIRST}"
        ))?;
        let rows = stmt.query_map(params![conversation_id, text_sha256], row_to_message)?;
        rows.collect()
    }

    /// 某张票据关联的外发行。
    pub fn by_confirmation(conn: &Connection, confirmation_id: &str) -> rusqlite::Result<Option<ChatMessageRow>> {
        conn.query_row(&format!("SELECT {MESSAGE_COLS} FROM chat_messages WHERE confirmation_id = ?1"), params![confirmation_id], row_to_message)
            .optional()
    }

    /// 改写送达状态（`state` 须为 [`DELIVERY_STATES`] 之一）与内容 / 时间（认领历史条目时补齐）。
    pub fn update_delivery(
        conn: &Connection,
        id: i64,
        delivery_state: &str,
        content: Option<&str>,
        sent_at: Option<&str>,
    ) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE chat_messages
             SET delivery_state = ?2, content = COALESCE(?3, content), sent_at = COALESCE(?4, sent_at)
             WHERE id = ?1",
            params![id, delivery_state, content, sent_at],
        )
    }
}

fn row_to_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<ChatMessageRow> {
    Ok(ChatMessageRow {
        id: r.get(0)?,
        conversation_id: r.get(1)?,
        direction: r.get(2)?,
        source: r.get(3)?,
        content: r.get(4)?,
        delivery_state: r.get(5)?,
        confirmation_id: r.get(6)?,
        text_sha256: r.get(7)?,
        sent_at: r.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Db;

    fn seed(conn: &Connection) -> (i64, i64) {
        conn.execute_batch(
            "INSERT INTO projects(id, name, workspace_dir, created_at, updated_at) VALUES(1, 'p', '/p', 't', 't');
             INSERT INTO jobs(id, project_id, boss_job_id, title) VALUES(10, 1, 'b10', '岗位 10'), (11, 1, 'b11', '岗位 11');",
        )
        .unwrap();
        let a = ConversationRepo::upsert_from_platform(conn, 1, 10, "boss-a", Some("王女士"), Some("HR"), "2026-12-06T10:00:00+08:00").unwrap();
        let b = ConversationRepo::upsert_from_platform(conn, 1, 11, "boss-b", None, None, "2026-12-06T10:01:00+08:00").unwrap();
        assert_ne!(a, b);
        (a, b)
    }

    #[test]
    fn platform_upsert_refreshes_platform_columns_and_keeps_local_state() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            let (id, other) = seed(c);
            ConversationRepo::set_greeting_sent(c, id, "2026-12-06T10:05:00+08:00")?;
            ConversationRepo::set_last_message(c, id, INCOMING, "2026-12-06T10:06:00+08:00")?;
            // 第二次同步：平台没给 HR 职位 → 保留旧值；招呼时间 / 最近消息不动；同步时间更新
            let again = ConversationRepo::upsert_from_platform(c, 1, 10, "boss-a", Some("李先生"), None, "2026-12-06T11:00:00+08:00")?;
            let row = ConversationRepo::by_job(c, 1, 10)?.unwrap();
            assert_eq!(again, id);
            assert_eq!((row.hr_name.as_deref(), row.hr_title.as_deref()), (Some("李先生"), Some("HR")));
            assert_eq!(row.greeting_sent_at.as_deref(), Some("2026-12-06T10:05:00+08:00"));
            assert_eq!(row.last_direction.as_deref(), Some(INCOMING));
            assert_eq!(row.last_synced_at.as_deref(), Some("2026-12-06T11:00:00+08:00"));
            // 更早的消息不覆盖最近消息；换微信状态与时间一起写，回 none 时清空时间
            assert_eq!(ConversationRepo::set_last_message(c, id, OUTGOING, "2026-12-06T09:00:00+08:00")?, 0);
            ConversationRepo::set_wechat_state(c, id, "exchange_verified", "2026-12-06T12:00:00+08:00")?;
            let row = ConversationRepo::get(c, 1, id)?.unwrap();
            assert_eq!((row.wechat_exchange_state.as_str(), row.wechat_exchanged_at.as_deref()), ("exchange_verified", Some("2026-12-06T12:00:00+08:00")));
            assert_eq!(row.last_direction.as_deref(), Some(INCOMING));
            ConversationRepo::set_wechat_state(c, id, WECHAT_ALREADY_EXCHANGED, "2026-12-06T12:30:00+08:00")?;
            let row = ConversationRepo::get(c, 1, id)?.unwrap();
            assert_eq!((row.wechat_exchange_state.as_str(), row.wechat_exchanged_at.as_deref()), (WECHAT_ALREADY_EXCHANGED, Some("2026-12-06T12:30:00+08:00")));
            // 未核验 / 失败 / 回到 none：都不算交换发生，时间清空
            for state in [UNVERIFIED, WECHAT_FAILED, WECHAT_NONE] {
                ConversationRepo::set_wechat_state(c, id, state, "2026-12-06T13:00:00+08:00")?;
                let row = ConversationRepo::get(c, 1, id)?.unwrap();
                assert_eq!((row.wechat_exchange_state.as_str(), row.wechat_exchanged_at.as_deref()), (state, None));
            }
            for state in [WECHAT_EXCHANGE_VERIFIED, WECHAT_ALREADY_EXCHANGED] {
                ConversationRepo::set_wechat_state(c, id, state, "2026-12-06T13:30:00+08:00")?;
                let row = ConversationRepo::get(c, 1, id)?.unwrap();
                assert_eq!((row.wechat_exchange_state.as_str(), row.wechat_exchanged_at.as_deref()), (state, Some("2026-12-06T13:30:00+08:00")));
            }
            // 列表：有消息的在前；他方向的 id 读不到
            let listed = ConversationRepo::list(c, 1, 50, 0)?;
            assert_eq!(listed.iter().map(|r| r.id).collect::<Vec<_>>(), [id, other]);
            assert_eq!(ConversationRepo::count(c, 1)?, 2);
            assert!(ConversationRepo::get(c, 2, id)?.is_none());
            // 本地补建：已存在返回同一 id 且不动任何列；新建的行没有 boss_remote_id / 招呼时间
            c.execute("INSERT INTO jobs(id, project_id, boss_job_id, title) VALUES(12, 1, 'b12', '岗位 12')", [])?;
            assert_eq!(ConversationRepo::ensure_local(c, 1, 10, "2026-12-06T14:00:00+08:00")?, id);
            let fresh = ConversationRepo::ensure_local(c, 1, 12, "2026-12-06T14:00:00+08:00")?;
            let row = ConversationRepo::get(c, 1, fresh)?.unwrap();
            assert_eq!((&row.boss_remote_id, &row.greeting_sent_at), (&None, &None));
            assert_eq!(row.wechat_exchange_state, WECHAT_NONE);
            // 已读水位：平台 upsert 新建的行取创建时刻；已有行（含水位为 NULL 的存量行）只在为空时补，否则不动；
            // 本地补建的行取 `ts`
            assert_eq!(ConversationRepo::get(c, 1, id)?.unwrap().last_read_at.as_deref(), Some("2026-12-06T10:00:00+08:00"));
            assert_eq!(row.last_read_at.as_deref(), Some("2026-12-06T14:00:00+08:00"));
            c.execute("UPDATE conversations SET last_read_at = NULL WHERE id = ?1", [id])?;
            ConversationRepo::upsert_from_platform(c, 1, 10, "boss-a", None, None, "2026-12-06T15:00:00+08:00")?;
            assert_eq!(ConversationRepo::get(c, 1, id)?.unwrap().last_read_at.as_deref(), Some("2026-12-06T15:00:00+08:00"));
            ConversationRepo::ensure_local(c, 1, 10, "2026-12-06T16:00:00+08:00")?;
            assert_eq!(ConversationRepo::get(c, 1, id)?.unwrap().last_read_at.as_deref(), Some("2026-12-06T15:00:00+08:00"), "已存在的行水位不动");
            // Debug 输出只给脱敏后的平台标识
            let text = format!("{:?}", ConversationRepo::get(c, 1, id)?.unwrap());
            assert!(text.contains("boss_remote_id: Some(\"b***（6 字符）\")"), "Debug 不暴露 boss_remote_id：{text}");
            assert!(!text.contains("boss-a"), "Debug 不暴露 boss_remote_id：{text}");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn messages_are_ordered_by_sent_at_and_outgoing_rows_are_claimed_by_hash() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            let (id, other) = seed(c);
            let pending = ChatMessageRepo::insert_outgoing(c, id, SOURCE_AGENT_DRAFT, "conf-1", "hash-1")?;
            let incoming = ChatMessageRepo::insert_platform(c, id, INCOMING, "您好，电话 [redacted]", Some("2026-12-06T10:00:00+08:00"))?;
            let verified = ChatMessageRepo::insert_outgoing(c, id, SOURCE_USER, "conf-2", "hash-2")?;
            ChatMessageRepo::update_delivery(c, verified, MESSAGE_VERIFIED, Some("谢谢"), Some("2026-12-06T10:02:00+08:00"))?;
            // 旧 → 新：有时间的按时间，pending（无时间）在最后
            let all = ChatMessageRepo::list(c, id)?;
            assert_eq!(all.iter().map(|m| m.id).collect::<Vec<_>>(), [incoming, verified, pending]);
            assert_eq!(all[0].content, "您好，电话 [redacted]");
            assert_eq!((all[1].delivery_state.as_str(), all[1].content.as_str(), all[1].source.as_str()), (MESSAGE_VERIFIED, "谢谢", SOURCE_USER));
            assert_eq!((all[2].delivery_state.as_str(), all[2].sent_at.as_deref()), (PENDING, None));
            // 最近 N 条仍按旧 → 新返回；pending 行视为最新；没有内容的 pending 行不作预览
            assert_eq!(ChatMessageRepo::latest(c, id, 2)?.iter().map(|m| m.id).collect::<Vec<_>>(), [verified, pending]);
            assert_eq!(ChatMessageRepo::latest_content(c, id)?.as_deref(), Some("谢谢"));
            assert_eq!(ChatMessageRepo::latest_content(c, other)?, None, "没有消息的会话没有预览");
            assert_eq!(ChatMessageRepo::outgoing_by_hash(c, id, "hash-1")?[0].id, pending);
            assert_eq!(ChatMessageRepo::by_confirmation(c, "conf-2")?.unwrap().id, verified);
            assert!(ChatMessageRepo::by_confirmation(c, "nope")?.is_none());
            // 去重依据：方向 + 内容 + 时间（都为空也算相等）
            assert!(ChatMessageRepo::exists(c, id, INCOMING, "您好，电话 [redacted]", Some("2026-12-06T10:00:00+08:00"))?);
            assert!(!ChatMessageRepo::exists(c, id, OUTGOING, "您好，电话 [redacted]", Some("2026-12-06T10:00:00+08:00"))?);
            assert!(!ChatMessageRepo::exists(c, id, INCOMING, "您好，电话 [redacted]", None)?);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn unread_counts_only_incoming_messages_after_the_read_watermark() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            let (id, other) = seed(c);
            // 水位为 NULL 的行按 0 处理：有对方消息也不算未读，也不进未读列表
            c.execute("UPDATE conversations SET last_read_at = NULL WHERE id IN (?1, ?2)", params![id, other])?;
            ChatMessageRepo::insert_platform(c, id, INCOMING, "新消息", Some("2026-12-06T10:10:00+08:00"))?;
            ConversationRepo::recompute_unread(c, id)?;
            assert_eq!(ConversationRepo::get(c, 1, id)?.unwrap().unread_count, 0);
            assert!(ConversationRepo::unread(c, 1)?.is_empty());
            // 标记已读：水位前移（这里早于刚插入的消息，所以它仍未读）
            ConversationRepo::mark_read(c, id, "2026-12-06T10:05:00+08:00")?;
            let row = ConversationRepo::get(c, 1, id)?.unwrap();
            assert_eq!((row.last_read_at.as_deref(), row.unread_count), (Some("2026-12-06T10:05:00+08:00"), 1));
            assert_eq!(ConversationRepo::unread(c, 1)?, vec![UnreadConversation { job_id: 10, unread_count: 1, last_message_at: None }]);
            assert!(ConversationRepo::unread(c, 2)?.is_empty(), "按方向");
            // 水位之前的对方消息、外发消息、时间未知的消息都不计；只有水位之后的对方消息计入
            ChatMessageRepo::insert_platform(c, id, INCOMING, "更早的消息", Some("2026-12-06T10:03:00+08:00"))?;
            ChatMessageRepo::insert_platform(c, id, OUTGOING, "我发的", Some("2026-12-06T10:12:00+08:00"))?;
            ChatMessageRepo::insert_platform(c, id, INCOMING, "不知道时间的", None)?;
            ConversationRepo::recompute_unread(c, id)?;
            assert_eq!(ConversationRepo::get(c, 1, id)?.unwrap().unread_count, 1);
            ChatMessageRepo::insert_platform(c, id, INCOMING, "又一条", Some("2026-12-06T10:20:00+08:00"))?;
            ConversationRepo::set_last_message(c, id, INCOMING, "2026-12-06T10:20:00+08:00")?;
            ConversationRepo::recompute_unread(c, id)?;
            assert_eq!(ConversationRepo::get(c, 1, id)?.unwrap().unread_count, 2);
            // 读过即全部看过：水位不低于库里的最近一条消息（本机时钟略慢也不会留下读不掉的消息），且只前移
            ConversationRepo::mark_read(c, id, "2026-12-06T10:06:00+08:00")?;
            let row = ConversationRepo::get(c, 1, id)?.unwrap();
            assert_eq!((row.last_read_at.as_deref(), row.unread_count), (Some("2026-12-06T10:20:00+08:00"), 0));
            assert!(ConversationRepo::unread(c, 1)?.is_empty());
            ConversationRepo::mark_read(c, id, "2026-12-06T10:00:00+08:00")?;
            assert_eq!(ConversationRepo::get(c, 1, id)?.unwrap().last_read_at.as_deref(), Some("2026-12-06T10:20:00+08:00"));
            Ok(())
        })
        .unwrap();
    }
}
