//! `tasks` 表（ARCH §10.2、§8.2、ADR-019）：一行一个登录 / 采集任务，状态只在 Rust 侧推进；
//! `status` 取值见 [`crate::tasks::queue::TaskStatus`]，[`ACTIVE_STATUSES`] 是进程重启后不可能仍存活的状态。
//! 读取时 LEFT JOIN `projects` 带上方向名称，供 `TaskView` 直接渲染。

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, Serialize)]
pub struct TaskRow {
    pub id: i64,
    pub project_id: i64,
    /// 方向名称（LEFT JOIN；方向已删除时为 `None`——外键级联下正常不会出现）。
    pub project_name: Option<String>,
    pub kind: String,
    pub status: String,
    pub params_json: Value,
    pub stats_json: Option<Value>,
    /// 日志文件路径，相对 `<HOME>`（`projects/p_<id>/logs/tasks/<task_id>.log`）。
    pub log_path: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

/// 活动状态：启动对账时全部判为孤儿（ARCH §12.5）。
pub const ACTIVE_STATUSES: [&str; 3] = ["queued", "running", "stopping"];

/// 孤儿任务的 `error_code`。
pub const ERROR_ORPHANED: &str = "TASK_ORPHANED";

const COLS: &str = "t.id, t.project_id, p.name, t.kind, t.status, t.params_json, t.stats_json, t.log_path, t.error_code, t.error_message, t.started_at, t.finished_at";
const FROM: &str = "FROM tasks t LEFT JOIN projects p ON p.id = t.project_id";
const ACTIVE_FILTER: &str = "t.status IN ('queued', 'running', 'stopping')";

pub struct TaskRepo;

impl TaskRepo {
    /// 插入一条 `queued` 任务并返回 id。
    pub fn insert(
        conn: &Connection,
        project_id: i64,
        kind: &str,
        params_json: &str,
        log_path: Option<&str>,
        started_at: Option<&str>,
    ) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO tasks (project_id, kind, status, params_json, log_path, started_at)
             VALUES (?1, ?2, 'queued', ?3, ?4, ?5)",
            params![project_id, kind, params_json, log_path, started_at],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// 日志文件路径依赖任务 id，插入后再回写。
    pub fn set_log_path(conn: &Connection, id: i64, log_path: &str) -> rusqlite::Result<usize> {
        conn.execute("UPDATE tasks SET log_path = ?2 WHERE id = ?1", params![id, log_path])
    }

    pub fn get(conn: &Connection, id: i64) -> rusqlite::Result<Option<TaskRow>> {
        conn.query_row(&format!("SELECT {COLS} {FROM} WHERE t.id = ?1"), params![id], row_to_task)
            .optional()
    }

    /// 全部活动任务，按 id 升序（串行队列下最多一条）。
    pub fn active(conn: &Connection) -> rusqlite::Result<Vec<TaskRow>> {
        let mut stmt = conn.prepare(&format!("SELECT {COLS} {FROM} WHERE {ACTIVE_FILTER} ORDER BY t.id"))?;
        let rows = stmt.query_map([], row_to_task)?;
        rows.collect()
    }

    /// 历史任务，id 倒序；`project_id` 为 `None` 时不过滤。
    pub fn list(conn: &Connection, project_id: Option<i64>, limit: usize) -> rusqlite::Result<Vec<TaskRow>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLS} {FROM} WHERE (?1 IS NULL OR t.project_id = ?1) ORDER BY t.id DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![project_id, limit as i64], row_to_task)?;
        rows.collect()
    }

    pub fn set_status(conn: &Connection, id: i64, status: &str) -> rusqlite::Result<usize> {
        conn.execute("UPDATE tasks SET status = ?2 WHERE id = ?1", params![id, status])
    }

    /// 置为 `stopping`，但只在行仍为活动状态时（停止请求与任务体写终态并发时不得覆盖终态）；返回影响行数。
    pub fn mark_stopping(conn: &Connection, id: i64) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE tasks SET status = 'stopping' WHERE id = ?1 AND status IN ('queued', 'running', 'stopping')",
            params![id],
        )
    }

    /// 写入终态（`done` / `stopped` / `failed`）：统计、错误与结束时间一并落库。
    #[allow(clippy::too_many_arguments)]
    pub fn finish(
        conn: &Connection,
        id: i64,
        status: &str,
        error_code: Option<&str>,
        error_message: Option<&str>,
        stats_json: Option<&str>,
        finished_at: &str,
    ) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE tasks
             SET status = ?2, error_code = ?3, error_message = ?4, stats_json = ?5, finished_at = ?6
             WHERE id = ?1",
            params![id, status, error_code, error_message, stats_json, finished_at],
        )
    }

    /// 启动对账：把所有活动任务判为 `failed(TASK_ORPHANED)`，返回改写后的行供发事件与审计。
    pub fn fail_orphans(conn: &Connection, ts: &str) -> rusqlite::Result<Vec<TaskRow>> {
        let mut rows = Self::active(conn)?;
        for row in &mut rows {
            Self::finish(
                conn,
                row.id,
                "failed",
                Some(ERROR_ORPHANED),
                Some("应用重启，任务被中断"),
                None,
                ts,
            )?;
            row.status = "failed".to_owned();
            row.error_code = Some(ERROR_ORPHANED.to_owned());
            row.error_message = Some("应用重启，任务被中断".to_owned());
            row.finished_at = Some(ts.to_owned());
        }
        Ok(rows)
    }
}

fn row_to_task(r: &rusqlite::Row<'_>) -> rusqlite::Result<TaskRow> {
    let params_json: String = r.get(5)?;
    let stats_json: Option<String> = r.get(6)?;
    Ok(TaskRow {
        id: r.get(0)?,
        project_id: r.get(1)?,
        project_name: r.get(2)?,
        kind: r.get(3)?,
        status: r.get(4)?,
        // JSON 列只由本进程写入；解析失败按空处理而不是让整行读取失败
        params_json: serde_json::from_str(&params_json).unwrap_or(Value::Null),
        stats_json: stats_json.and_then(|s| serde_json::from_str(&s).ok()),
        log_path: r.get(7)?,
        error_code: r.get(8)?,
        error_message: r.get(9)?,
        started_at: r.get(10)?,
        finished_at: r.get(11)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Db;
    use crate::storage::repos::projects::ProjectRepo;

    /// `tasks.project_id` 有外键：先建两个方向。
    fn seed_projects(c: &Connection) -> rusqlite::Result<()> {
        ProjectRepo::insert(c, "后端", "projects/p_1", "{}", "2026-01-01T00:00:00Z")?;
        ProjectRepo::insert(c, "前端", "projects/p_2", "{}", "2026-01-01T00:00:00Z")?;
        Ok(())
    }

    #[test]
    fn task_roundtrip_and_listing() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            seed_projects(c)?;
            let first = TaskRepo::insert(c, 1, "login", "{}", None, Some("2026-01-01T00:00:00Z"))?;
            let second = TaskRepo::insert(c, 1, "collection", r#"{"k":1}"#, None, None)?;
            let third = TaskRepo::insert(c, 2, "collection", "{}", None, None)?;
            assert_eq!((first, second, third), (1, 2, 3));
            assert_eq!(TaskRepo::set_log_path(c, second, "projects/p_1/logs/tasks/2.log")?, 1);

            let row = TaskRepo::get(c, second)?.unwrap();
            assert_eq!((row.kind.as_str(), row.status.as_str()), ("collection", "queued"));
            assert_eq!(row.project_name.as_deref(), Some("后端"));
            assert_eq!(row.params_json, serde_json::json!({"k": 1}));
            assert_eq!(row.log_path.as_deref(), Some("projects/p_1/logs/tasks/2.log"));
            assert_eq!(row.started_at.as_deref(), None);
            assert!(TaskRepo::get(c, 99)?.is_none());

            // 倒序 + 方向过滤 + 方向名称
            let ids = |project: Option<i64>| -> Vec<i64> {
                TaskRepo::list(c, project, 10).unwrap().iter().map(|r| r.id).collect()
            };
            assert_eq!(ids(None), vec![3, 2, 1]);
            assert_eq!(ids(Some(1)), vec![2, 1]);
            assert_eq!(ids(Some(9)), Vec::<i64>::new());
            assert_eq!(TaskRepo::list(c, None, 2)?.iter().map(|r| r.id).collect::<Vec<_>>(), vec![3, 2]);
            assert_eq!(TaskRepo::list(c, Some(2), 10)?[0].project_name.as_deref(), Some("前端"));

            // 状态推进与终态
            assert_eq!(TaskRepo::set_status(c, first, "running")?, 1);
            assert_eq!(TaskRepo::active(c)?.iter().map(|r| r.id).collect::<Vec<_>>(), vec![1, 2, 3]);
            TaskRepo::finish(c, second, "done", None, None, Some(r#"{"collected":5}"#), "2026-01-01T00:01:00Z")?;
            let row = TaskRepo::get(c, second)?.unwrap();
            assert_eq!((row.status.as_str(), row.finished_at.as_deref()), ("done", Some("2026-01-01T00:01:00Z")));
            assert_eq!(row.stats_json, Some(serde_json::json!({"collected": 5})));
            assert_eq!(TaskRepo::active(c)?.iter().map(|r| r.id).collect::<Vec<_>>(), vec![1, 3]);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn fail_orphans_marks_active_rows_only() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            seed_projects(c)?;
            let a = TaskRepo::insert(c, 1, "collection", "{}", None, Some("2026-01-01T00:00:00Z"))?;
            let b = TaskRepo::insert(c, 2, "login", "{}", None, None)?;
            let done = TaskRepo::insert(c, 2, "login", "{}", None, None)?;
            TaskRepo::set_status(c, a, "running")?;
            TaskRepo::set_status(c, b, "stopping")?;
            TaskRepo::finish(c, done, "failed", Some("NETWORK"), Some("boom"), None, "2026-01-01T00:00:05Z")?;

            let orphans = TaskRepo::fail_orphans(c, "2026-01-02T00:00:00Z")?;
            assert_eq!(orphans.iter().map(|r| r.id).collect::<Vec<_>>(), vec![a, b]);
            assert_eq!(orphans[0].error_code.as_deref(), Some("TASK_ORPHANED"));
            assert_eq!(orphans[0].status, "failed");
            assert_eq!(orphans[0].project_name.as_deref(), Some("后端"));
            assert_eq!(orphans[1].project_id, 2);
            assert!(TaskRepo::active(c)?.is_empty());
            for id in [a, b] {
                let row = TaskRepo::get(c, id)?.unwrap();
                assert_eq!((row.status.as_str(), row.error_code.as_deref()), ("failed", Some("TASK_ORPHANED")));
                assert_eq!(row.finished_at.as_deref(), Some("2026-01-02T00:00:00Z"));
                assert_eq!(row.started_at.as_deref(), if id == a { Some("2026-01-01T00:00:00Z") } else { None });
            }
            // 已终态的行不受影响；再次对账无事可做
            let row = TaskRepo::get(c, done)?.unwrap();
            assert_eq!((row.status.as_str(), row.error_code.as_deref()), ("failed", Some("NETWORK")));
            assert!(TaskRepo::fail_orphans(c, "2026-01-03T00:00:00Z")?.is_empty());
            Ok(())
        })
        .unwrap();
    }
}
