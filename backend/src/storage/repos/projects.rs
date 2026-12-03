//! `projects` 表（ARCH §10.2）。

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub workspace_dir: String,
    pub config_json: String,
    pub created_at: String,
    pub updated_at: String,
}

const COLS: &str = "id, name, workspace_dir, config_json, created_at, updated_at";

#[derive(Debug, Clone, Serialize)]
pub struct OverviewStats {
    pub jobs: i64,
    pub candidates: i64,
    pub resumes: i64,
    pub interviews: i64,
    pub agent_sessions: i64,
    pub last_crawled_at: Option<String>,
}

pub struct ProjectRepo;

impl ProjectRepo {
    pub fn insert(
        conn: &Connection,
        name: &str,
        workspace_dir: &str,
        config_json: &str,
        ts: &str,
    ) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO projects (name, workspace_dir, config_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?4)",
            params![name, workspace_dir, config_json, ts],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// 创建方向并以 `projects/p_<id>` 作为工作区目录：同一连接内取号并显式插入 id，保证目录与 id 一致。
    pub fn create(
        conn: &Connection,
        name: &str,
        config_json: &str,
        ts: &str,
    ) -> rusqlite::Result<i64> {
        let next: i64 = conn.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM projects", [], |r| r.get(0))?;
        conn.execute(
            "INSERT INTO projects (id, name, workspace_dir, config_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![next, name, format!("projects/p_{next}"), config_json, ts],
        )?;
        Ok(next)
    }

    pub fn get(conn: &Connection, id: i64) -> rusqlite::Result<Option<Project>> {
        conn.query_row(
            &format!("SELECT {COLS} FROM projects WHERE id = ?1"),
            params![id],
            row_to_project,
        )
        .optional()
    }

    pub fn get_by_name(conn: &Connection, name: &str) -> rusqlite::Result<Option<Project>> {
        conn.query_row(
            &format!("SELECT {COLS} FROM projects WHERE name = ?1"),
            params![name],
            row_to_project,
        )
        .optional()
    }

    pub fn list(conn: &Connection) -> rusqlite::Result<Vec<Project>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLS} FROM projects ORDER BY id"
        ))?;
        let rows = stmt.query_map([], row_to_project)?;
        rows.collect()
    }

    pub fn rename(conn: &Connection, id: i64, name: &str, ts: &str) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE projects SET name = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, name, ts],
        )
    }

    pub fn set_config(conn: &Connection, id: i64, config_json: &str, ts: &str) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE projects SET config_json = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, config_json, ts],
        )
    }

    pub fn delete(conn: &Connection, id: i64) -> rusqlite::Result<usize> {
        conn.execute("DELETE FROM projects WHERE id = ?1", params![id])
    }

    /// 概览统计（F-01-04）：岗位数、候选数、简历数、面试数、Agent 会话数、最近采集时间。
    pub fn overview_stats(conn: &Connection, id: i64) -> rusqlite::Result<OverviewStats> {
        let count = |table: &str| -> rusqlite::Result<i64> {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table} WHERE project_id = ?1"), params![id], |r| r.get(0))
        };
        Ok(OverviewStats {
            jobs: count("jobs")?,
            candidates: count("candidates")?,
            resumes: count("resumes")?,
            interviews: count("interview_sessions")?,
            agent_sessions: count("agent_sessions")?,
            last_crawled_at: conn.query_row(
                "SELECT MAX(crawled_at) FROM jobs WHERE project_id = ?1",
                params![id],
                |r| r.get(0),
            )?,
        })
    }

    pub fn count(conn: &Connection) -> rusqlite::Result<i64> {
        conn.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))
    }
}

fn row_to_project(r: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: r.get(0)?,
        name: r.get(1)?,
        workspace_dir: r.get(2)?,
        config_json: r.get(3)?,
        created_at: r.get(4)?,
        updated_at: r.get(5)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Db;

    #[test]
    fn project_roundtrip() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            let id = ProjectRepo::insert(c, "后端", "projects/p_1", "{}", "2026-01-01T00:00:00Z")?;
            assert_eq!(id, 1);
            assert!(ProjectRepo::get_by_name(c, "后端")?.is_some());
            assert!(ProjectRepo::get_by_name(c, "x")?.is_none());
            assert_eq!(ProjectRepo::rename(c, id, "前端", "2026-01-02T00:00:00Z")?, 1);
            let p = ProjectRepo::get(c, id)?.unwrap();
            assert_eq!(p.name, "前端");
            assert_eq!(p.workspace_dir, "projects/p_1");
            assert_eq!(ProjectRepo::count(c)?, 1);
            assert_eq!(ProjectRepo::delete(c, id)?, 1);
            assert_eq!(ProjectRepo::count(c)?, 0);
            Ok(())
        })
        .unwrap();
    }
}
