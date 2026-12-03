//! `audit_log` 表（ARCH §10.2、§11.5：不含令牌 / Cookie / 消息明文）。

use rusqlite::{params, Connection};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct AuditRow {
    pub id: i64,
    pub ts: String,
    pub project_id: Option<i64>,
    pub action: String,
    pub target: Option<String>,
    pub params_hash: Option<String>,
    pub result: String,
    pub detail_json: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewAudit {
    pub ts: String,
    pub project_id: Option<i64>,
    pub action: String,
    pub target: Option<String>,
    pub params_hash: Option<String>,
    pub result: String,
    pub detail_json: Option<String>,
}

pub struct AuditRepo;

const COLS: &str = "id, ts, project_id, action, target, params_hash, result, detail_json";

impl AuditRepo {
    pub fn insert(conn: &Connection, row: &NewAudit) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO audit_log (ts, project_id, action, target, params_hash, result, detail_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                row.ts,
                row.project_id,
                row.action,
                row.target,
                row.params_hash,
                row.result,
                row.detail_json
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// 按时间倒序；`project_id = None` 表示全局。
    pub fn list(
        conn: &Connection,
        project_id: Option<i64>,
        limit: usize,
    ) -> rusqlite::Result<Vec<AuditRow>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLS} FROM audit_log
             WHERE (?1 IS NULL OR project_id = ?1)
             ORDER BY id DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![project_id, limit as i64], row_to_audit)?;
        rows.collect()
    }
}

fn row_to_audit(r: &rusqlite::Row<'_>) -> rusqlite::Result<AuditRow> {
    Ok(AuditRow {
        id: r.get(0)?,
        ts: r.get(1)?,
        project_id: r.get(2)?,
        action: r.get(3)?,
        target: r.get(4)?,
        params_hash: r.get(5)?,
        result: r.get(6)?,
        detail_json: r.get(7)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::repos::projects::ProjectRepo;
    use crate::storage::Db;

    #[test]
    fn list_filters_by_project_or_global() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "p1", "projects/p_1", "{}", "t")?;
            ProjectRepo::insert(c, "p2", "projects/p_2", "{}", "t")?;
            for (pid, action) in [(Some(1), "a"), (Some(2), "b"), (None, "c")] {
                AuditRepo::insert(
                    c,
                    &NewAudit {
                        ts: "t".into(),
                        project_id: pid,
                        action: action.into(),
                        target: None,
                        params_hash: None,
                        result: "ok".into(),
                        detail_json: None,
                    },
                )?;
            }
            assert_eq!(AuditRepo::list(c, Some(1), 10)?[0].action, "a");
            assert_eq!(AuditRepo::list(c, None, 10)?.len(), 3);
            assert_eq!(AuditRepo::list(c, None, 2)?[0].action, "c");
            Ok(())
        })
        .unwrap();
    }
}
