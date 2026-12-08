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

    /// 筛选 + 键集翻页（M6 审计查看器，ARCH §9.2）：按 `id` 倒序取 `id < before_id` 的 `limit` 条；
    /// `action_prefix` 按字面前缀匹配（`%` / `_` / `\` 转义），`result` 精确匹配。
    pub fn list_page(conn: &Connection, query: &AuditQuery, limit: usize) -> rusqlite::Result<Vec<AuditRow>> {
        let pattern = query.action_prefix.as_ref().map(|prefix| format!("{}%", escape_like(prefix)));
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLS} FROM audit_log
             WHERE (?1 IS NULL OR project_id = ?1)
               AND (?2 IS NULL OR action LIKE ?2 ESCAPE '\\')
               AND (?3 IS NULL OR result = ?3)
               AND (?4 IS NULL OR id < ?4)
             ORDER BY id DESC LIMIT ?5"
        ))?;
        let rows = stmt.query_map(params![query.project_id, pattern, query.result, query.before_id, limit as i64], row_to_audit)?;
        rows.collect()
    }
}

/// 审计列表筛选（全部可选）；`before_id` 为上一页最后一条的 id。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditQuery {
    pub project_id: Option<i64>,
    pub action_prefix: Option<String>,
    pub result: Option<String>,
    pub before_id: Option<i64>,
}

/// `LIKE` 模式转义：`\`、`%`、`_` 按字面匹配（与 `ESCAPE '\'` 配套）。
fn escape_like(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '\\' || ch == '%' || ch == '_' {
            out.push('\\');
        }
        out.push(ch);
    }
    out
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

    #[test]
    fn list_page_filters_escapes_and_pages_by_keyset() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            // audit_log.project_id 外键指向 projects
            ProjectRepo::insert(c, "p1", "projects/p_1", "{}", "t")?;
            ProjectRepo::insert(c, "p2", "projects/p_2", "{}", "t")?;
            let insert = |project_id: Option<i64>, action: &str, result: &str| {
                AuditRepo::insert(
                    c,
                    &NewAudit {
                        ts: "t".into(),
                        project_id,
                        action: action.into(),
                        target: None,
                        params_hash: None,
                        result: result.into(),
                        detail_json: None,
                    },
                )
            };
            insert(Some(1), "interview.create", "ok")?;
            insert(Some(1), "interview.finish", "ok")?;
            insert(Some(2), "interview.abort", "error")?;
            insert(None, "pi.prompt", "ok")?;
            insert(None, "100%_done", "ok")?;
            let ids = |rows: Vec<AuditRow>| rows.into_iter().map(|r| r.action).collect::<Vec<_>>();

            // 动作前缀（字面前缀，跨方向）· 结果筛选
            assert_eq!(ids(AuditRepo::list_page(c, &AuditQuery { action_prefix: Some("interview".into()), ..Default::default() }, 10)?), ["interview.abort", "interview.finish", "interview.create"]);
            assert_eq!(ids(AuditRepo::list_page(c, &AuditQuery { action_prefix: Some("interview.".into()), result: Some("error".into()), ..Default::default() }, 10)?), ["interview.abort"]);
            // 方向 + 前缀
            assert_eq!(ids(AuditRepo::list_page(c, &AuditQuery { project_id: Some(1), action_prefix: Some("interview".into()), ..Default::default() }, 10)?), ["interview.finish", "interview.create"]);
            // `%` / `_` 不当通配符：`0%` 不匹配 `100%_done`，`100%_` 匹配
            assert!(AuditRepo::list_page(c, &AuditQuery { action_prefix: Some("0%".into()), ..Default::default() }, 10)?.is_empty());
            assert_eq!(ids(AuditRepo::list_page(c, &AuditQuery { action_prefix: Some("100%_".into()), ..Default::default() }, 10)?), ["100%_done"]);
            // 键集翻页：每页 2 条，按 id 倒序走完
            let mut cursor = None;
            let mut walked = Vec::new();
            loop {
                let page = AuditRepo::list_page(c, &AuditQuery { before_id: cursor, ..Default::default() }, 2)?;
                if page.is_empty() {
                    break;
                }
                cursor = page.last().map(|r| r.id);
                walked.extend(page.into_iter().map(|r| r.action));
            }
            assert_eq!(walked, ["100%_done", "pi.prompt", "interview.abort", "interview.finish", "interview.create"]);
            // 空串前缀匹配全部
            assert_eq!(AuditRepo::list_page(c, &AuditQuery { action_prefix: Some(String::new()), ..Default::default() }, 10)?.len(), 5);
            Ok(())
        })
        .unwrap();
    }
}
