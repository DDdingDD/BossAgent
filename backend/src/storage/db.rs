//! SQLite 连接与迁移（ARCH §10.4、§10.5）。
//!
//! 单连接 + 短临界区的 `std::sync::Mutex`，所有访问经 `spawn_blocking`，不在锁内 await。
//! PRAGMA：WAL · foreign_keys · busy_timeout 5000 · synchronous NORMAL。
//! 迁移由 refinery 嵌入 `backend/migrations/`（`V{version}__{name}.sql`）。

use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use tokio::task::spawn_blocking;

use crate::error::AppError;

mod embedded {
    refinery::embed_migrations!("migrations");
}

#[derive(Clone)]
pub struct Db {
    inner: Arc<Mutex<Connection>>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, AppError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self, AppError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self, AppError> {
        conn.busy_timeout(std::time::Duration::from_millis(5000))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        embedded::migrations::runner()
            .run(&mut conn)
            .map_err(|e| AppError::internal(format!("数据库迁移失败：{e}")))?;
        Ok(Self {
            inner: Arc::new(Mutex::new(conn)),
        })
    }

    /// 异步执行一次数据库访问：闭包在阻塞线程池中持锁运行，临界区应保持短小。
    pub async fn with_conn<R, F>(&self, f: F) -> Result<R, AppError>
    where
        R: Send + 'static,
        F: FnOnce(&Connection) -> rusqlite::Result<R> + Send + 'static,
    {
        let inner = self.inner.clone();
        spawn_blocking(move || {
            let guard = inner
                .lock()
                .map_err(|_| AppError::internal("数据库连接锁已中毒"))?;
            f(&guard).map_err(AppError::from)
        })
        .await
        .map_err(|e| AppError::internal(format!("数据库任务异常终止：{e}")))?
    }

    /// 同步版本：仅用于启动装配与测试。
    pub fn with_conn_blocking<R>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<R>,
    ) -> Result<R, AppError> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| AppError::internal("数据库连接锁已中毒"))?;
        f(&guard).map_err(AppError::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_create_all_sixteen_tables() {
        let db = Db::open_in_memory().unwrap();
        let tables: Vec<String> = db
            .with_conn_blocking(|c| {
                let mut stmt = c.prepare(
                    "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE 'refinery%' ORDER BY name",
                )?;
                let rows = stmt.query_map([], |r| r.get(0))?;
                rows.collect()
            })
            .unwrap();
        assert_eq!(
            tables,
            vec![
                "agent_sessions", "audit_log", "candidates", "chat_messages", "conversations",
                "interview_messages", "interview_sessions", "jobs", "platform_write_attempts",
                "profile_items", "projects", "resume_suggestions", "resumes", "settings",
                "tailored_resumes", "tasks",
            ]
        );
        let job_columns: Vec<String> = db
            .with_conn_blocking(|c| {
                let mut stmt = c.prepare("PRAGMA table_info(jobs)")?;
                let rows = stmt.query_map([], |r| r.get(1))?;
                rows.collect()
            })
            .unwrap();
        assert!(job_columns.iter().any(|name| name == "encrypt_job_id"), "V2 应给 jobs 增加 encrypt_job_id");
        let interview_columns: Vec<String> = db
            .with_conn_blocking(|c| {
                let mut stmt = c.prepare("PRAGMA table_info(interview_sessions)")?;
                let rows = stmt.query_map([], |r| r.get(1))?;
                rows.collect()
            })
            .unwrap();
        assert!(interview_columns.iter().any(|name| name == "report_path"), "V3 应给 interview_sessions 增加 report_path");
        let conversation_columns: Vec<String> = db
            .with_conn_blocking(|c| {
                let mut stmt = c.prepare("PRAGMA table_info(conversations)")?;
                let rows = stmt.query_map([], |r| r.get(1))?;
                rows.collect()
            })
            .unwrap();
        assert!(conversation_columns.iter().any(|name| name == "last_read_at"), "V4 应给 conversations 增加 last_read_at");
        let fk: i64 = db
            .with_conn_blocking(|c| c.query_row("PRAGMA foreign_keys", [], |r| r.get(0)))
            .unwrap();
        assert_eq!(fk, 1);
    }

    #[test]
    fn migrations_upgrade_legacy_v1_with_job_data() {
        let mut conn = Connection::open_in_memory().unwrap();
        embedded::migrations::runner().run(&mut conn).unwrap();
        // 退回 V1 形态：撤掉 V2 / V3 / V4 加的列并清掉这三条迁移记录，再留 V1 时期已有的面试与会话行
        conn.execute_batch(
            "ALTER TABLE jobs DROP COLUMN encrypt_job_id;
             ALTER TABLE interview_sessions DROP COLUMN report_path;
             ALTER TABLE conversations DROP COLUMN last_read_at;
             DELETE FROM refinery_schema_history WHERE version >= 2;
             INSERT INTO projects(id, name, workspace_dir, created_at, updated_at)
             VALUES(1, 'legacy', '/legacy', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
             INSERT INTO jobs(project_id, boss_job_id, title) VALUES(1, 'boss-1', '旧岗位'), (1, 'boss-2', '旧岗位 2');
             INSERT INTO interview_sessions(project_id, job_id, mode, status, pi_session_id, started_at)
             VALUES(1, 1, 'technical', 'completed', 'pi-legacy', '2026-01-02T00:00:00Z');
             INSERT INTO conversations(project_id, job_id, last_synced_at, last_message_at)
             VALUES(1, 1, '2026-01-03T00:00:00Z', '2026-01-02T00:00:00Z');
             INSERT INTO conversations(project_id, job_id) VALUES(1, 2);",
        )
        .unwrap();

        let db = Db::init(conn).unwrap();
        let (boss_job_id, encrypt_job_id): (String, Option<String>) = db
            .with_conn_blocking(|c| {
                c.query_row("SELECT boss_job_id, encrypt_job_id FROM jobs WHERE id = 1", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
            })
            .unwrap();
        assert_eq!(boss_job_id, "boss-1");
        assert_eq!(encrypt_job_id, None);
        let (status, report_path): (String, Option<String>) = db
            .with_conn_blocking(|c| {
                c.query_row("SELECT status, report_path FROM interview_sessions WHERE id = 1", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
            })
            .unwrap();
        assert_eq!((status.as_str(), report_path), ("completed", None), "V1 时期的面试行保留，新列为 NULL");
        // V4 回填：存量会话行以最近同步时间为已读水位（未读数从 0 起）；从未同步过的行保持 NULL
        let watermarks: Vec<(i64, Option<String>, i64)> = db
            .with_conn_blocking(|c| {
                let mut stmt = c.prepare("SELECT job_id, last_read_at, unread_count FROM conversations ORDER BY job_id")?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                rows.collect()
            })
            .unwrap();
        assert_eq!(watermarks, vec![(1, Some("2026-01-03T00:00:00Z".to_owned()), 0), (2, None, 0)]);
        let version: i64 = db
            .with_conn_blocking(|c| c.query_row("SELECT MAX(version) FROM refinery_schema_history", [], |r| r.get(0)))
            .unwrap();
        assert_eq!(version, 4);
    }

    #[tokio::test]
    async fn async_access_runs_migrations_on_file_db() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("nested").join("bossagent.db")).unwrap();
        let n: i64 = db
            .with_conn(|c| c.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(n, 0);
    }
}
