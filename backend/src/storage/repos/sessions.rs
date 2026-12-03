//! `agent_sessions` 表：Rust 扫描 `--session-dir` 派生的只读索引（ADR-005）。

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct AgentSession {
    pub id: i64,
    pub project_id: i64,
    pub pi_session_id: String,
    pub file_path: String,
    pub title: Option<String>,
    pub created_at: String,
    pub last_active_at: String,
}

const COLS: &str = "id, project_id, pi_session_id, file_path, title, created_at, last_active_at";

pub struct AgentSessionRepo;

impl AgentSessionRepo {
    /// 按 `pi_session_id` upsert：文件路径与活动时间总是刷新，标题仅在本地为空时采用扫描值。
    #[allow(clippy::too_many_arguments)]
    pub fn upsert(
        conn: &Connection,
        project_id: i64,
        pi_session_id: &str,
        file_path: &str,
        title: Option<&str>,
        created_at: &str,
        last_active_at: &str,
    ) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO agent_sessions (project_id, pi_session_id, file_path, title, created_at, last_active_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(pi_session_id) DO UPDATE SET
               file_path = excluded.file_path,
               title = COALESCE(agent_sessions.title, excluded.title),
               last_active_at = MAX(agent_sessions.last_active_at, excluded.last_active_at)",
            params![project_id, pi_session_id, file_path, title, created_at, last_active_at],
        )?;
        conn.query_row(
            "SELECT id FROM agent_sessions WHERE pi_session_id = ?1",
            params![pi_session_id],
            |r| r.get(0),
        )
    }

    pub fn list(conn: &Connection, project_id: i64) -> rusqlite::Result<Vec<AgentSession>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLS} FROM agent_sessions WHERE project_id = ?1 ORDER BY last_active_at DESC, id DESC"
        ))?;
        let rows = stmt.query_map(params![project_id], row_to_session)?;
        rows.collect()
    }

    pub fn get(conn: &Connection, project_id: i64, id: i64) -> rusqlite::Result<Option<AgentSession>> {
        conn.query_row(
            &format!("SELECT {COLS} FROM agent_sessions WHERE project_id = ?1 AND id = ?2"),
            params![project_id, id],
            row_to_session,
        )
        .optional()
    }

    pub fn get_by_pi_id(conn: &Connection, pi_session_id: &str) -> rusqlite::Result<Option<AgentSession>> {
        conn.query_row(
            &format!("SELECT {COLS} FROM agent_sessions WHERE pi_session_id = ?1"),
            params![pi_session_id],
            row_to_session,
        )
        .optional()
    }

    pub fn set_title(conn: &Connection, project_id: i64, id: i64, title: &str) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE agent_sessions SET title = ?3 WHERE project_id = ?1 AND id = ?2",
            params![project_id, id, title],
        )
    }

    pub fn delete(conn: &Connection, project_id: i64, id: i64) -> rusqlite::Result<usize> {
        conn.execute(
            "DELETE FROM agent_sessions WHERE project_id = ?1 AND id = ?2",
            params![project_id, id],
        )
    }
}

fn row_to_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<AgentSession> {
    Ok(AgentSession {
        id: r.get(0)?,
        project_id: r.get(1)?,
        pi_session_id: r.get(2)?,
        file_path: r.get(3)?,
        title: r.get(4)?,
        created_at: r.get(5)?,
        last_active_at: r.get(6)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::repos::projects::ProjectRepo;
    use crate::storage::Db;

    #[test]
    fn upsert_keeps_local_title_and_max_activity() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            let pid = ProjectRepo::insert(c, "p", "projects/p_1", "{}", "t")?;
            let id = AgentSessionRepo::upsert(c, pid, "s1", "/a.jsonl", Some("扫描标题"), "t1", "2026-01-01T00:00:00Z")?;
            AgentSessionRepo::set_title(c, pid, id, "本地改名")?;
            AgentSessionRepo::upsert(c, pid, "s1", "/b.jsonl", Some("扫描标题2"), "t1", "2026-01-02T00:00:00Z")?;
            let s = AgentSessionRepo::get(c, pid, id)?.unwrap();
            assert_eq!(s.title.as_deref(), Some("本地改名"));
            assert_eq!(s.file_path, "/b.jsonl");
            assert_eq!(s.last_active_at, "2026-01-02T00:00:00Z");
            // 旧 mtime 不会倒退活动时间
            AgentSessionRepo::upsert(c, pid, "s1", "/b.jsonl", None, "t1", "2025-12-31T00:00:00Z")?;
            assert_eq!(AgentSessionRepo::get_by_pi_id(c, "s1")?.unwrap().last_active_at, "2026-01-02T00:00:00Z");
            assert_eq!(AgentSessionRepo::list(c, pid)?.len(), 1);
            Ok(())
        })
        .unwrap();
    }
}
