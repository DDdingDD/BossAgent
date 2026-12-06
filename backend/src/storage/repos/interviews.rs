//! `interview_sessions` / `interview_messages` 表（PRD §3.8；ARCH §10.2）。
//! `plan_json` 由 Agent 产出、服务端校验后入库；`report_json` 是规范化后的报告，`report_path` 只存相对 `<HOME>` 的路径。
//! 部分唯一索引 `interview_sessions_active_pi` 保证同一方向的同一 Pi 会话至多一场 `active` 面试，
//! 其冲突由 `interviews` 领域模块映射成 `INTERVIEW_ACTIVE`。
//! 消息行的取值由领域模块保证：`role ∈ interviewer | candidate | system`，`kind ∈ question | answer | followup | hint | skip | summary`。

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

pub const ACTIVE: &str = "active";
pub const COMPLETED: &str = "completed";
pub const ABORTED: &str = "aborted";

#[derive(Debug, Clone, PartialEq)]
pub struct InterviewRow {
    pub id: i64,
    pub project_id: i64,
    pub job_id: i64,
    pub mode: String,
    pub difficulty: Option<String>,
    pub question_target: Option<i32>,
    pub status: String,
    pub plan_json: Value,
    /// 规范化后的报告 JSON；完成前为 `None`。
    pub report_json: Option<Value>,
    /// 相对 `<HOME>`（`/` 分隔）；报告文件写入成功后才有值。
    pub report_path: Option<String>,
    /// 创建（consume）时绑定的 Pi 会话；捕获只认与当前 Pi 进程会话完全匹配的 active 面试。
    pub pi_session_id: String,
    pub started_at: String,
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MessageRow {
    pub id: i64,
    pub session_id: i64,
    pub role: String,
    pub kind: String,
    pub question_no: i32,
    pub content: String,
    pub created_at: String,
}

/// 摘要计数（同一连接内一次取齐）。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct InterviewCounts {
    /// 已问题数：`kind = 'question'` 的不同题号数（AC-08-1 口径）。
    pub asked: i64,
    /// 有回答行的题号数。
    pub answered: i64,
    /// 用户主动请求提示的次数（`role = 'system' AND kind = 'hint'`）。
    pub hint_count: i64,
    /// 跳过次数（`kind = 'skip'`）。
    pub skip_count: i64,
    /// 库内最大的题目题号；首题之前为 0。
    pub last_question_no: i32,
}

const COLS: &str =
    "id, project_id, job_id, mode, difficulty, question_target, status, plan_json, report_json, report_path, pi_session_id, started_at, ended_at";

/// 撞上 `interview_sessions_active_pi` 时 SQLite 的报错文本：它报的是索引里的列，而不是索引名。
const ACTIVE_UNIQUE_MESSAGE: &str = "UNIQUE constraint failed: interview_sessions.project_id, interview_sessions.pi_session_id";

/// 是否为「同一方向的同一 Pi 会话已有 active 面试」的唯一冲突。
pub fn is_active_unique_violation(err: &rusqlite::Error) -> bool {
    err.to_string().contains(ACTIVE_UNIQUE_MESSAGE)
}

pub struct InterviewRepo;

impl InterviewRepo {
    #[allow(clippy::too_many_arguments)]
    pub fn insert(
        conn: &Connection,
        project_id: i64,
        job_id: i64,
        mode: &str,
        difficulty: Option<&str>,
        question_target: Option<i32>,
        plan_json: &str,
        pi_session_id: &str,
        started_at: &str,
    ) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO interview_sessions
             (project_id, job_id, mode, difficulty, question_target, status, plan_json, pi_session_id, started_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6, ?7, ?8)",
            params![project_id, job_id, mode, difficulty, question_target, plan_json, pi_session_id, started_at],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn get(conn: &Connection, project_id: i64, id: i64) -> rusqlite::Result<Option<InterviewRow>> {
        conn.query_row(&format!("SELECT {COLS} FROM interview_sessions WHERE project_id = ?1 AND id = ?2"), params![project_id, id], row_to_interview)
            .optional()
    }

    /// 该方向绑定在某个 Pi 会话上的进行中面试（部分唯一索引保证至多一场）。
    pub fn active_for_session(conn: &Connection, project_id: i64, pi_session_id: &str) -> rusqlite::Result<Option<InterviewRow>> {
        conn.query_row(
            &format!("SELECT {COLS} FROM interview_sessions WHERE project_id = ?1 AND pi_session_id = ?2 AND status = 'active'"),
            params![project_id, pi_session_id],
            row_to_interview,
        )
        .optional()
    }

    /// 该方向全部进行中的面试（正常至多一个 Pi 会话在跑，崩溃遗留可能更多）。
    pub fn active_in_project(conn: &Connection, project_id: i64) -> rusqlite::Result<Vec<InterviewRow>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLS} FROM interview_sessions WHERE project_id = ?1 AND status = 'active' ORDER BY id"
        ))?;
        let rows = stmt.query_map(params![project_id], row_to_interview)?;
        rows.collect()
    }

    /// 该方向的面试，最新开始的在前；可按岗位与状态过滤。`status` 由调用方校验取值。
    pub fn list(
        conn: &Connection,
        project_id: i64,
        job_id: Option<i64>,
        status: Option<&str>,
        limit: usize,
    ) -> rusqlite::Result<Vec<InterviewRow>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLS} FROM interview_sessions
             WHERE project_id = ?1 AND (?2 IS NULL OR job_id = ?2) AND (?3 IS NULL OR status = ?3)
             ORDER BY started_at DESC, id DESC LIMIT ?4"
        ))?;
        let rows = stmt.query_map(params![project_id, job_id, status, limit as i64], row_to_interview)?;
        rows.collect()
    }

    /// 结束一场面试：`active → completed | aborted`，同时写报告与结束时间；只作用于仍是 `active` 的行。
    pub fn set_finished(
        conn: &Connection,
        project_id: i64,
        id: i64,
        status: &str,
        report_json: Option<&str>,
        report_path: Option<&str>,
        ended_at: &str,
    ) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE interview_sessions
             SET status = ?3, report_json = ?4, report_path = ?5, ended_at = ?6
             WHERE project_id = ?1 AND id = ?2 AND status = 'active'",
            params![project_id, id, status, report_json, report_path, ended_at],
        )
    }

    pub fn insert_message(
        conn: &Connection,
        session_id: i64,
        role: &str,
        kind: &str,
        question_no: i32,
        content: &str,
        created_at: &str,
    ) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO interview_messages (session_id, role, kind, question_no, content, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![session_id, role, kind, question_no, content, created_at],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// 某场面试的全部消息，按写入顺序；经 `interview_sessions` 按方向过滤。
    pub fn messages(conn: &Connection, project_id: i64, session_id: i64) -> rusqlite::Result<Vec<MessageRow>> {
        let mut stmt = conn.prepare(
            "SELECT m.id, m.session_id, m.role, m.kind, m.question_no, m.content, m.created_at
             FROM interview_messages m JOIN interview_sessions s ON s.id = m.session_id
             WHERE s.project_id = ?1 AND m.session_id = ?2 ORDER BY m.id",
        )?;
        let rows = stmt.query_map(params![project_id, session_id], row_to_message)?;
        rows.collect()
    }

    /// 删除刚写入的一行（快捷动作发给 Agent 失败时回滚）。
    pub fn delete_message(conn: &Connection, id: i64) -> rusqlite::Result<usize> {
        conn.execute("DELETE FROM interview_messages WHERE id = ?1", params![id])
    }

    pub fn counts(conn: &Connection, session_id: i64) -> rusqlite::Result<InterviewCounts> {
        conn.query_row(
            "SELECT
               COUNT(DISTINCT CASE WHEN kind = 'question' THEN question_no END),
               COUNT(DISTINCT CASE WHEN kind = 'answer' THEN question_no END),
               COUNT(DISTINCT CASE WHEN role = 'system' AND kind = 'hint' THEN id END),
               COUNT(DISTINCT CASE WHEN kind = 'skip' THEN id END),
               COALESCE(MAX(CASE WHEN kind = 'question' THEN question_no END), 0)
             FROM interview_messages WHERE session_id = ?1",
            params![session_id],
            |r| {
                Ok(InterviewCounts {
                    asked: r.get(0)?,
                    answered: r.get(1)?,
                    hint_count: r.get(2)?,
                    skip_count: r.get(3)?,
                    last_question_no: r.get(4)?,
                })
            },
        )
    }

    /// 一批面试的摘要计数，一次分组查询取齐。
    pub fn counts_many(conn: &Connection, ids: &[i64]) -> rusqlite::Result<HashMap<i64, InterviewCounts>> {
        let mut out = HashMap::with_capacity(ids.len());
        if ids.is_empty() {
            return Ok(out);
        }
        // id 是服务端产生的整数：直接拼进 IN 列表（rusqlite 不支持数组绑定）
        let placeholders = ids.iter().map(|id| id.to_string()).collect::<Vec<_>>().join(", ");
        let mut stmt = conn.prepare(&format!(
            "SELECT m.session_id,
               COUNT(DISTINCT CASE WHEN m.kind = 'question' THEN m.question_no END),
               COUNT(DISTINCT CASE WHEN m.kind = 'answer' THEN m.question_no END),
               COUNT(DISTINCT CASE WHEN m.role = 'system' AND m.kind = 'hint' THEN m.id END),
               COUNT(DISTINCT CASE WHEN m.kind = 'skip' THEN m.id END),
               COALESCE(MAX(CASE WHEN m.kind = 'question' THEN m.question_no END), 0)
             FROM interview_messages m WHERE m.session_id IN ({placeholders}) GROUP BY m.session_id"
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                InterviewCounts {
                    asked: r.get(1)?,
                    answered: r.get(2)?,
                    hint_count: r.get(3)?,
                    skip_count: r.get(4)?,
                    last_question_no: r.get(5)?,
                },
            ))
        })?;
        for row in rows {
            let (id, counts) = row?;
            out.insert(id, counts);
        }
        Ok(out)
    }
}

fn row_to_interview(r: &rusqlite::Row<'_>) -> rusqlite::Result<InterviewRow> {
    let plan: String = r.get(7)?;
    let report: Option<String> = r.get(8)?;
    Ok(InterviewRow {
        id: r.get(0)?,
        project_id: r.get(1)?,
        job_id: r.get(2)?,
        mode: r.get(3)?,
        difficulty: r.get(4)?,
        question_target: r.get(5)?,
        status: r.get(6)?,
        plan_json: serde_json::from_str(&plan).unwrap_or_else(|_| Value::Object(Default::default())),
        report_json: report.and_then(|text| serde_json::from_str(&text).ok()),
        report_path: r.get(9)?,
        pi_session_id: r.get(10)?,
        started_at: r.get(11)?,
        ended_at: r.get(12)?,
    })
}

fn row_to_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<MessageRow> {
    Ok(MessageRow {
        id: r.get(0)?,
        session_id: r.get(1)?,
        role: r.get(2)?,
        kind: r.get(3)?,
        question_no: r.get(4)?,
        content: r.get(5)?,
        created_at: r.get(6)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Db;
    use crate::storage::repos::projects::ProjectRepo;

    const T1: &str = "2026-01-01T00:00:00Z";
    const T2: &str = "2026-01-02T00:00:00Z";
    const T3: &str = "2026-01-03T00:00:00Z";

    fn seed_job(conn: &Connection, project_id: i64) -> i64 {
        use crate::storage::repos::jobs::JobRepo;
        use crate::tasks::sidecar::{Brand, Hr, JobItem, LiveStatus};
        let job = crate::jobs::normalize::normalize(
            &JobItem {
                boss_job_id: format!("j-{project_id}"),
                encrypt_job_id: format!("e-{project_id}"),
                title: "Rust 开发".into(),
                company: "某公司".into(),
                city: "上海".into(),
                district: "浦东新区".into(),
                salary: "15-25K".into(),
                exp: "3-5年".into(),
                edu: "本科".into(),
                desc: "岗".repeat(120),
                url: "https://www.zhipin.com/job_detail/x.html".into(),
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
        JobRepo::upsert_batch(conn, project_id, &[job], T1).unwrap();
        JobRepo::get_by_boss_id(conn, project_id, &format!("j-{project_id}")).unwrap().unwrap().id
    }

    #[test]
    fn rows_scope_by_project_session_and_status() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "后端", "projects/p_1", "{}", T1)?;
            ProjectRepo::insert(c, "前端", "projects/p_2", "{}", T1)?;
            let (job, other_job) = (seed_job(c, 1), seed_job(c, 2));

            let id = InterviewRepo::insert(c, 1, job, "technical", Some("auto"), Some(8), r#"{"version":1}"#, "pi-a", T1)?;
            let row = InterviewRepo::get(c, 1, id)?.unwrap();
            assert_eq!(
                (row.id, row.status.as_str(), row.question_target, row.difficulty.as_deref(), row.pi_session_id.as_str()),
                (id, ACTIVE, Some(8), Some("auto"), "pi-a")
            );
            assert_eq!(row.plan_json, serde_json::json!({ "version": 1 }));
            assert_eq!((row.report_json, row.report_path, row.ended_at), (None, None, None));
            // 他方向 → None；按 Pi 会话 / 方向找 active
            assert_eq!(InterviewRepo::get(c, 2, id)?, None);
            assert_eq!(InterviewRepo::get(c, 1, id + 1)?, None);
            assert_eq!(InterviewRepo::active_for_session(c, 1, "pi-a")?.unwrap().id, id);
            assert_eq!(InterviewRepo::active_for_session(c, 1, "pi-b")?, None);
            assert_eq!(InterviewRepo::active_for_session(c, 2, "pi-a")?, None);
            assert_eq!(InterviewRepo::active_in_project(c, 1)?.len(), 1);
            assert_eq!(InterviewRepo::active_in_project(c, 2)?.len(), 0);

            // 部分唯一索引：同一方向同一 Pi 会话的第二场 active 面试写不进去
            let dup = InterviewRepo::insert(c, 1, other_job, "hr", None, Some(6), "{}", "pi-a", T2).unwrap_err();
            assert!(is_active_unique_violation(&dup), "{dup}");
            // 别的 Pi 会话、别的方向不受影响
            InterviewRepo::insert(c, 1, job, "hr", None, Some(6), "{}", "pi-b", T2)?;
            InterviewRepo::insert(c, 1, other_job, "hr", None, None, "{}", "pi-c", T3)?;
            InterviewRepo::insert(c, 2, other_job, "hr", None, None, "{}", "pi-a", T2)?;
            assert_eq!(InterviewRepo::active_in_project(c, 1)?.len(), 3);

            // 列表：最新开始的在前；按岗位 / 状态过滤；条数上限
            let all = InterviewRepo::list(c, 1, None, None, 100)?;
            assert_eq!(all.iter().map(|r| r.id).collect::<Vec<_>>(), vec![id + 2, id + 1, id]);
            assert_eq!(InterviewRepo::list(c, 1, None, None, 2)?.iter().map(|r| r.id).collect::<Vec<_>>(), vec![id + 2, id + 1]);
            assert_eq!(InterviewRepo::list(c, 1, Some(job), None, 100)?.len(), 2);
            assert_eq!(InterviewRepo::list(c, 1, Some(other_job), None, 100)?.len(), 1);
            assert_eq!(InterviewRepo::list(c, 1, None, Some(ACTIVE), 100)?.len(), 3);
            assert_eq!(InterviewRepo::list(c, 1, None, Some(ABORTED), 100)?.len(), 0);
            assert_eq!(InterviewRepo::list(c, 2, None, None, 100)?.len(), 1);

            // 结束后：同一 Pi 会话可以再开一场
            assert_eq!(InterviewRepo::set_finished(c, 1, id, ABORTED, None, None, T3)?, 1);
            assert_eq!(InterviewRepo::set_finished(c, 1, id, COMPLETED, Some("{}"), Some("p/r.md"), T3)?, 0, "只作用于 active 行");
            assert_eq!(InterviewRepo::set_finished(c, 2, id + 1, ABORTED, None, None, T3)?, 0);
            let row = InterviewRepo::get(c, 1, id)?.unwrap();
            assert_eq!((row.status.as_str(), row.ended_at.as_deref()), (ABORTED, Some(T3)));
            assert_eq!(InterviewRepo::active_for_session(c, 1, "pi-a")?, None);
            assert_eq!(InterviewRepo::active_in_project(c, 1)?.len(), 2);
            InterviewRepo::insert(c, 1, job, "technical", None, Some(8), "{}", "pi-a", T3)?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn messages_are_ordered_and_scoped_and_counted() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "后端", "projects/p_1", "{}", T1)?;
            let job = seed_job(c, 1);
            let id = InterviewRepo::insert(c, 1, job, "technical", None, Some(8), "{}", "pi-a", T1)?;
            let counts = InterviewRepo::counts(c, id)?;
            assert_eq!((counts.asked, counts.answered, counts.hint_count, counts.skip_count, counts.last_question_no), (0, 0, 0, 0, 0));

            // 正文不含标记：标记在捕获时已解析成 kind / 题号，仓库层只存正文
            let rows = [
                ("interviewer", "question", 1, "讲讲所有权"),
                ("candidate", "answer", 1, "所有权是…"),
                ("interviewer", "followup", 1, "那借用呢"),
                ("candidate", "answer", 1, "借用不转移所有权"),
                ("system", "hint", 1, "[BossAgent 面试：提示]"),
                ("interviewer", "hint", 1, "想想 move"),
                ("system", "skip", 1, "[BossAgent 面试：跳过]"),
                ("interviewer", "question", 2, "讲讲 Tokio"),
                ("interviewer", "summary", 2, "不错"),
            ];
            let mut ids = Vec::new();
            for (role, kind, q, text) in rows {
                ids.push(InterviewRepo::insert_message(c, id, role, kind, q, text, T1)?);
            }
            let messages = InterviewRepo::messages(c, 1, id)?;
            assert_eq!(messages.iter().map(|m| m.id).collect::<Vec<_>>(), ids);
            assert_eq!((messages[0].session_id, messages[0].role.as_str(), messages[0].kind.as_str(), messages[0].question_no), (id, "interviewer", "question", 1));
            assert_eq!(messages[0].content, "讲讲所有权");
            // 按方向隔离
            assert_eq!(InterviewRepo::messages(c, 2, id)?.len(), 0);
            assert_eq!(InterviewRepo::messages(c, 1, id + 1)?.len(), 0);

            // asked 按不同题号；answered 按有回答的题号；hint 只数用户请求（system）；skip 数行
            let counts = InterviewRepo::counts(c, id)?;
            assert_eq!((counts.asked, counts.answered, counts.hint_count, counts.skip_count, counts.last_question_no), (2, 1, 1, 1, 2));
            let many = InterviewRepo::counts_many(c, &[id, id + 1])?;
            assert_eq!(many.get(&id), Some(&counts));
            assert_eq!(many.get(&(id + 1)), None);
            assert_eq!(InterviewRepo::counts_many(c, &[])?.len(), 0);

            // 删除一行（面试官给出的提示不算用户请求的次数，删掉它不影响 hint_count）
            assert_eq!(InterviewRepo::delete_message(c, ids[5])?, 1);
            assert_eq!(InterviewRepo::delete_message(c, ids[5])?, 0);
            assert_eq!(InterviewRepo::messages(c, 1, id)?.len(), 8);
            assert_eq!(InterviewRepo::counts(c, id)?.hint_count, 1);
            Ok(())
        })
        .unwrap();
    }
}
