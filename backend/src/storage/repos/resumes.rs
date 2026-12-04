//! `resumes` 表（ARCH §10.2、§10.5；PRD F-03-05）：每个方向按 `version` 递增保存上传的简历原件与提取文本。
//! 路径列只存相对 `<HOME>` 的路径（`projects/p_<id>/resume/v<version>-<safe_name>.<ext>` 与同名 `.txt`），
//! 文件由 `resumes::service` 落盘；`(project_id, version)` 唯一，版本号在同一连接内取号。

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ResumeRow {
    pub id: i64,
    pub project_id: i64,
    pub version: i32,
    /// `md` / `txt` / `pdf` / `docx`。
    pub format: String,
    /// 原件路径（相对 `<HOME>`，`/` 分隔）。
    pub file_path: String,
    /// 提取文本路径（相对 `<HOME>`）；历史行可为空。
    pub raw_text_path: Option<String>,
    /// 提取文本的非空白字符数。
    pub text_chars: i64,
    pub revision: i32,
    pub created_at: String,
}

const COLS: &str = "id, project_id, version, format, file_path, raw_text_path, text_chars, revision, created_at";

pub struct ResumeRepo;

impl ResumeRepo {
    /// 该方向的下一个版本号：`max(version) + 1`（首个为 1）。
    pub fn next_version(conn: &Connection, project_id: i64) -> rusqlite::Result<i32> {
        conn.query_row(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM resumes WHERE project_id = ?1",
            params![project_id],
            |r| r.get(0),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert(
        conn: &Connection,
        project_id: i64,
        version: i32,
        format: &str,
        file_path: &str,
        raw_text_path: Option<&str>,
        text_chars: usize,
        ts: &str,
    ) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO resumes (project_id, version, format, file_path, raw_text_path, text_chars, revision, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7)",
            params![project_id, version, format, file_path, raw_text_path, text_chars as i64, ts],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// 该方向的全部版本，新版本在前。
    pub fn list(conn: &Connection, project_id: i64) -> rusqlite::Result<Vec<ResumeRow>> {
        let mut stmt =
            conn.prepare(&format!("SELECT {COLS} FROM resumes WHERE project_id = ?1 ORDER BY version DESC"))?;
        let rows = stmt.query_map(params![project_id], row_to_resume)?;
        rows.collect()
    }

    pub fn get(conn: &Connection, project_id: i64, id: i64) -> rusqlite::Result<Option<ResumeRow>> {
        conn.query_row(
            &format!("SELECT {COLS} FROM resumes WHERE project_id = ?1 AND id = ?2"),
            params![project_id, id],
            row_to_resume,
        )
        .optional()
    }

    /// 指定版本号的记录（MCP `get_resume` 的 `version`）。
    pub fn by_version(conn: &Connection, project_id: i64, version: i32) -> rusqlite::Result<Option<ResumeRow>> {
        conn.query_row(
            &format!("SELECT {COLS} FROM resumes WHERE project_id = ?1 AND version = ?2"),
            params![project_id, version],
            row_to_resume,
        )
        .optional()
    }

    /// 该方向的最新版本（没有上传过 → `None`）。
    pub fn latest(conn: &Connection, project_id: i64) -> rusqlite::Result<Option<ResumeRow>> {
        conn.query_row(
            &format!("SELECT {COLS} FROM resumes WHERE project_id = ?1 ORDER BY version DESC LIMIT 1"),
            params![project_id],
            row_to_resume,
        )
        .optional()
    }

    /// 落盘失败时回滚记录用；返回影响行数。
    pub fn delete(conn: &Connection, project_id: i64, id: i64) -> rusqlite::Result<usize> {
        conn.execute("DELETE FROM resumes WHERE project_id = ?1 AND id = ?2", params![project_id, id])
    }
}

fn row_to_resume(r: &rusqlite::Row<'_>) -> rusqlite::Result<ResumeRow> {
    Ok(ResumeRow {
        id: r.get(0)?,
        project_id: r.get(1)?,
        version: r.get(2)?,
        format: r.get(3)?,
        file_path: r.get(4)?,
        raw_text_path: r.get(5)?,
        text_chars: r.get(6)?,
        revision: r.get(7)?,
        created_at: r.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Db;
    use crate::storage::repos::projects::ProjectRepo;

    const T1: &str = "2026-01-01T00:00:00Z";

    #[test]
    fn versions_increment_per_project_and_queries_scope_by_project() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "后端", "projects/p_1", "{}", T1)?;
            ProjectRepo::insert(c, "前端", "projects/p_2", "{}", T1)?;
            assert_eq!(ResumeRepo::next_version(c, 1)?, 1);
            assert_eq!(ResumeRepo::latest(c, 1)?, None);
            assert!(ResumeRepo::list(c, 1)?.is_empty());

            let v1 = ResumeRepo::insert(
                c,
                1,
                1,
                "pdf",
                "projects/p_1/resume/v1-a.pdf",
                Some("projects/p_1/resume/v1-a.txt"),
                2916,
                T1,
            )?;
            let v2 = ResumeRepo::insert(
                c,
                1,
                2,
                "md",
                "projects/p_1/resume/v2-b.md",
                Some("projects/p_1/resume/v2-b.txt"),
                2791,
                T1,
            )?;
            assert_eq!((v1, v2), (1, 2));
            // 版本号按方向递增；方向 2 仍从 1 开始
            assert_eq!(ResumeRepo::next_version(c, 1)?, 3);
            assert_eq!(ResumeRepo::next_version(c, 2)?, 1);

            let list = ResumeRepo::list(c, 1)?;
            assert_eq!(list.iter().map(|r| r.version).collect::<Vec<_>>(), [2, 1]);
            assert_eq!(list[0].file_path, "projects/p_1/resume/v2-b.md");
            assert_eq!(list[0].raw_text_path.as_deref(), Some("projects/p_1/resume/v2-b.txt"));
            assert_eq!((list[0].text_chars, list[0].revision), (2791, 1));

            let got = ResumeRepo::get(c, 1, v1)?.unwrap();
            assert_eq!((got.version, got.format.as_str(), got.text_chars), (1, "pdf", 2916));
            assert_eq!(ResumeRepo::latest(c, 1)?.unwrap().id, v2);
            // 他方向 / 不存在 → None
            assert!(ResumeRepo::get(c, 2, v1)?.is_none());
            assert!(ResumeRepo::get(c, 1, 99)?.is_none());
            assert!(ResumeRepo::latest(c, 2)?.is_none());

            // 同方向同版本 → 唯一约束
            let dup = ResumeRepo::insert(c, 1, 2, "txt", "projects/p_1/resume/v2-c.txt", None, 10, T1);
            assert!(dup.is_err());
            // 删除只影响行数；版本号始终 = 当前最大 + 1（M2 不提供删除版本，这里只覆盖回滚路径）
            assert_eq!(ResumeRepo::delete(c, 1, v2)?, 1);
            assert_eq!(ResumeRepo::delete(c, 1, v2)?, 0);
            assert_eq!(ResumeRepo::latest(c, 1)?.unwrap().id, v1);
            assert_eq!(ResumeRepo::next_version(c, 1)?, 2);
            Ok(())
        })
        .unwrap();
    }
}
