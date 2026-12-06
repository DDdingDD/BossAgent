//! `platform_write_attempts` 表（ARCH §10.2；PRD F-10-09）：每次平台写一行，记录预占 → 尝试点 → 终态的全过程。
//!
//! 状态机（ARCH §10.7）：`reserved`（T1，节流预占）→ `attempted`（T2，越过尝试点）→ `completed` / `needs_manual_review`；
//! 尝试点之前失败 → `released`。对账与人工核对只能把 `attempted` / `needs_manual_review` 推进到终态，不回退。
//! 行里不存消息明文（只有 `text_hash`），`detail_json` 由调用方保证不含 Cookie 与正文。

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

/// 已预占、尚未越过尝试点。
pub const RESERVED: &str = "reserved";
/// 已越过尝试点（平台写可能已经发生）。
pub const ATTEMPTED: &str = "attempted";
/// 尝试点之前失败：平台未被写入，无需人工核对。
pub const RELEASED: &str = "released";
/// 终态（含 `verified` / `rejected` / `not_sent` / `already_*` 等结果）。
pub const COMPLETED: &str = "completed";
/// 点后无法核验，等待用户补录（ARCH §10.7「待核对」）。
pub const NEEDS_REVIEW: &str = "needs_manual_review";

/// 未终态（对账范围）。
pub const UNFINISHED: [&str; 2] = [RESERVED, ATTEMPTED];
/// 仍可被 `finish` 推进的状态。
pub const OPEN: [&str; 3] = [RESERVED, ATTEMPTED, NEEDS_REVIEW];

pub const RESULT_VERIFIED: &str = "verified";
pub const RESULT_ALREADY_GREETED: &str = "already_greeted";
pub const RESULT_ALREADY_EXCHANGED: &str = "already_exchanged";
pub const RESULT_ALREADY_SENT: &str = "already_sent";
pub const RESULT_UNVERIFIED: &str = "unverified";
pub const RESULT_REJECTED: &str = "rejected";
pub const RESULT_NOT_SENT: &str = "not_sent";

/// T1 插入 `reserved` 行所需的字段。
#[derive(Debug, Clone)]
pub struct NewAttempt {
    pub project_id: i64,
    pub job_id: i64,
    pub confirmation_id: String,
    pub action: String,
    pub channel: String,
    pub account_id: Option<String>,
    pub quota_date: Option<String>,
    /// [`crate::zhipin::throttle::Reservation`] 的 JSON。
    pub reservation_json: String,
    pub text_hash: Option<String>,
    pub reserved_at: String,
    pub created_at: String,
}

/// 一行尝试；`reservation_json` / `detail_json` 已解析（空或不可解析为 `Null`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptRow {
    pub id: i64,
    pub project_id: i64,
    pub job_id: i64,
    pub confirmation_id: String,
    pub action: String,
    pub channel: String,
    pub account_id: Option<String>,
    pub status: String,
    pub result: Option<String>,
    pub quota_date: Option<String>,
    pub reservation_json: Value,
    pub attempt_point: Option<String>,
    pub text_hash: Option<String>,
    pub reserved_at: String,
    pub attempted_at: Option<String>,
    pub finished_at: Option<String>,
    pub error_code: Option<String>,
    pub detail_json: Value,
    pub created_at: String,
    pub updated_at: String,
}

const COLS: &str = "id, project_id, job_id, confirmation_id, action, channel, account_id, status, result, quota_date, \
                    reservation_json, attempt_point, text_hash, reserved_at, attempted_at, finished_at, error_code, \
                    detail_json, created_at, updated_at";

pub struct AttemptRepo;

impl AttemptRepo {
    pub fn insert_reserved(conn: &Connection, new: &NewAttempt) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO platform_write_attempts (project_id, job_id, confirmation_id, action, channel, account_id, status,
                 quota_date, reservation_json, text_hash, reserved_at, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'reserved', ?7, ?8, ?9, ?10, ?11, ?11)",
            params![
                new.project_id,
                new.job_id,
                new.confirmation_id,
                new.action,
                new.channel,
                new.account_id,
                new.quota_date,
                new.reservation_json,
                new.text_hash,
                new.reserved_at,
                new.created_at,
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// 方向内的尝试；不属于该方向的 id 视为不存在。
    pub fn get(conn: &Connection, project_id: i64, id: i64) -> rusqlite::Result<Option<AttemptRow>> {
        conn.query_row(&format!("SELECT {COLS} FROM platform_write_attempts WHERE project_id = ?1 AND id = ?2"), params![project_id, id], row_to_attempt)
            .optional()
    }

    /// 不限方向的尝试（对账用）。
    pub fn get_any(conn: &Connection, id: i64) -> rusqlite::Result<Option<AttemptRow>> {
        conn.query_row(&format!("SELECT {COLS} FROM platform_write_attempts WHERE id = ?1"), params![id], row_to_attempt).optional()
    }

    pub fn by_confirmation(conn: &Connection, confirmation_id: &str) -> rusqlite::Result<Option<AttemptRow>> {
        conn.query_row(&format!("SELECT {COLS} FROM platform_write_attempts WHERE confirmation_id = ?1"), params![confirmation_id], row_to_attempt)
            .optional()
    }

    /// 同方向、同岗位、同动作是否存在比当前行更晚且越过尝试点的记录（人工补录时保护共享会话状态）。
    /// 点前 `reserved` / `released` 行没有产生平台事实，不得阻止旧 `unverified` 的清理。
    pub fn has_newer_attempted_for_job_action(conn: &Connection, project_id: i64, job_id: i64, action: &str, id: i64) -> rusqlite::Result<bool> {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM platform_write_attempts
             WHERE project_id = ?1 AND job_id = ?2 AND action = ?3 AND id > ?4 AND attempted_at IS NOT NULL)",
            params![project_id, job_id, action, id],
            |row| row.get(0),
        )
    }

    /// 某状态（或全部）的尝试，新 → 旧。`project_id = None` 不限方向。
    pub fn list(conn: &Connection, project_id: Option<i64>, status: Option<&str>, limit: usize) -> rusqlite::Result<Vec<AttemptRow>> {
        let sql = format!(
            "SELECT {COLS} FROM platform_write_attempts
             WHERE (?1 IS NULL OR project_id = ?1) AND (?2 IS NULL OR status = ?2)
             ORDER BY id DESC LIMIT ?3"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![project_id, status, limit as i64], row_to_attempt)?;
        rows.collect()
    }

    /// 上次进程遗留的 `reserved` / `attempted`（启动对账范围），旧 → 新。
    pub fn list_unfinished(conn: &Connection) -> rusqlite::Result<Vec<AttemptRow>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLS} FROM platform_write_attempts WHERE status IN ('reserved', 'attempted') ORDER BY id"
        ))?;
        let rows = stmt.query_map([], row_to_attempt)?;
        rows.collect()
    }

    /// T2：`reserved → attempted`，记录尝试点与时间；行已不在 `reserved`（对账抢先终结）时返回 `false`。
    pub fn mark_attempted(conn: &Connection, id: i64, attempt_point: &str, ts: &str) -> rusqlite::Result<bool> {
        let changed = conn.execute(
            "UPDATE platform_write_attempts SET status = 'attempted', attempt_point = ?2, attempted_at = ?3, updated_at = ?3
             WHERE id = ?1 AND status = 'reserved'",
            params![id, attempt_point, ts],
        )?;
        Ok(changed == 1)
    }

    /// 终结一行（`released` / `completed` / `needs_manual_review`）；只在行仍开放时生效，返回是否更新。
    /// `detail_json` 为 `None` 时保留原值。
    pub fn finish(
        conn: &Connection,
        id: i64,
        status: &str,
        result: Option<&str>,
        error_code: Option<&str>,
        detail_json: Option<&str>,
        ts: &str,
    ) -> rusqlite::Result<bool> {
        let changed = conn.execute(
            "UPDATE platform_write_attempts
             SET status = ?2, result = ?3, error_code = ?4, detail_json = COALESCE(?5, detail_json),
                 finished_at = ?6, updated_at = ?6
             WHERE id = ?1 AND status IN ('reserved', 'attempted', 'needs_manual_review')",
            params![id, status, result, error_code, detail_json, ts],
        )?;
        Ok(changed == 1)
    }
}

fn row_to_attempt(r: &rusqlite::Row<'_>) -> rusqlite::Result<AttemptRow> {
    let reservation: Option<String> = r.get(10)?;
    let detail: Option<String> = r.get(17)?;
    Ok(AttemptRow {
        id: r.get(0)?,
        project_id: r.get(1)?,
        job_id: r.get(2)?,
        confirmation_id: r.get(3)?,
        action: r.get(4)?,
        channel: r.get(5)?,
        account_id: r.get(6)?,
        status: r.get(7)?,
        result: r.get(8)?,
        quota_date: r.get(9)?,
        reservation_json: reservation.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null),
        attempt_point: r.get(11)?,
        text_hash: r.get(12)?,
        reserved_at: r.get(13)?,
        attempted_at: r.get(14)?,
        finished_at: r.get(15)?,
        error_code: r.get(16)?,
        detail_json: detail.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null),
        created_at: r.get(18)?,
        updated_at: r.get(19)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Db;

    fn new_attempt(confirm: &str) -> NewAttempt {
        NewAttempt {
            project_id: 1,
            job_id: 10,
            confirmation_id: confirm.to_owned(),
            action: "send_message".to_owned(),
            channel: "mqtt".to_owned(),
            account_id: Some("42".to_owned()),
            quota_date: Some("2026-12-06".to_owned()),
            reservation_json: r#"{"quota":"message"}"#.to_owned(),
            text_hash: Some("abc".to_owned()),
            reserved_at: "t1".to_owned(),
            created_at: "t1".to_owned(),
        }
    }

    #[test]
    fn attempt_state_machine_only_moves_forward() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            c.execute_batch("INSERT INTO projects(id, name, workspace_dir, created_at, updated_at) VALUES(1, 'p', '/p', 't', 't');
                             INSERT INTO jobs(id, project_id, boss_job_id, title) VALUES(10, 1, 'b', '岗位');")
                .unwrap();
            let id = AttemptRepo::insert_reserved(c, &new_attempt("c1")).unwrap();
            let row = AttemptRepo::get(c, 1, id).unwrap().unwrap();
            assert_eq!((row.status.as_str(), row.result.as_deref(), row.attempted_at.as_deref()), (RESERVED, None, None));
            assert_eq!(row.reservation_json["quota"], "message");
            assert!(row.detail_json.is_null());
            assert!(AttemptRepo::get(c, 2, id).unwrap().is_none(), "方向隔离");
            assert_eq!(AttemptRepo::by_confirmation(c, "c1").unwrap().unwrap().id, id);
            assert_eq!(AttemptRepo::list_unfinished(c).unwrap().len(), 1);

            // released 之后再 attempted 不生效；finish 对终态不生效
            assert!(AttemptRepo::finish(c, id, RELEASED, None, Some("BROWSER_BUSY"), None, "t2").unwrap());
            assert!(!AttemptRepo::mark_attempted(c, id, "message_publish", "t3").unwrap());
            assert!(!AttemptRepo::finish(c, id, COMPLETED, Some(RESULT_VERIFIED), None, None, "t4").unwrap());
            let row = AttemptRepo::get_any(c, id).unwrap().unwrap();
            assert_eq!((row.status.as_str(), row.error_code.as_deref(), row.finished_at.as_deref()), (RELEASED, Some("BROWSER_BUSY"), Some("t2")));

            let id2 = AttemptRepo::insert_reserved(c, &new_attempt("c2")).unwrap();
            assert!(AttemptRepo::mark_attempted(c, id2, "message_publish", "t3").unwrap());
            let row = AttemptRepo::get_any(c, id2).unwrap().unwrap();
            assert_eq!((row.status.as_str(), row.attempt_point.as_deref(), row.attempted_at.as_deref()), (ATTEMPTED, Some("message_publish"), Some("t3")));
            assert!(AttemptRepo::finish(c, id2, NEEDS_REVIEW, Some(RESULT_UNVERIFIED), None, Some(r#"{"verify":"not_found"}"#), "t4").unwrap());
            // 待核对 → 人工补录为 completed；detail 为 None 时保留原值
            assert!(AttemptRepo::finish(c, id2, COMPLETED, Some(RESULT_VERIFIED), None, None, "t5").unwrap());
            let row = AttemptRepo::get_any(c, id2).unwrap().unwrap();
            assert_eq!((row.status.as_str(), row.result.as_deref(), row.detail_json["verify"].as_str()), (COMPLETED, Some(RESULT_VERIFIED), Some("not_found")));
            assert!(!AttemptRepo::finish(c, id2, COMPLETED, Some(RESULT_NOT_SENT), None, None, "t6").unwrap(), "终态不可再改");

            let listed = AttemptRepo::list(c, Some(1), None, 10).unwrap();
            assert_eq!(listed.iter().map(|r| r.id).collect::<Vec<_>>(), [id2, id], "新 → 旧");
            assert_eq!(AttemptRepo::list(c, Some(1), Some(RELEASED), 10).unwrap().len(), 1);
            assert!(AttemptRepo::list_unfinished(c).unwrap().is_empty());
            Ok(())
        })
        .unwrap();
    }
}
