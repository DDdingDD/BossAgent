//! `profile_items` 表（ARCH §10.2、§10.7；PRD F-03-03 / F-03-06）：档案项按方向隔离，`pending → confirmed | rejected`，
//! 只有 confirmed 项进入求职画像（`profile::summary`）与匹配评估。简历外键 `ON DELETE SET NULL`：删简历版本只断开
//! 来源关联，档案项保留。哪些状态能迁到哪些状态由 `profile::items` 判定，这里只做存取。

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;

/// 档案项类型（PRD §10 `profile_items.kind`）；`cert` 含证书与奖项。
pub const PROFILE_KINDS: [&str; 8] =
    ["basic_info", "skill", "experience", "project", "education", "cert", "achievement", "summary"];
/// 技能熟练度（PRD §5.2），由低到高。
pub const PROFICIENCIES: [&str; 5] = ["了解", "熟悉", "掌握", "熟练", "精通"];
pub const ITEM_STATUSES: [&str; 3] = ["pending", "confirmed", "rejected"];
/// 批量确认 / 拒绝 / 删除一次最多涉及的 id 数（也低于 SQLite 的绑定参数上限）。
pub const IDS_MAX: usize = 200;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ProfileItemRow {
    pub id: i64,
    pub project_id: i64,
    pub resume_id: Option<i64>,
    /// 来源简历的版本号（`resumes.version`；简历被删后为 `None`）。
    pub resume_version: Option<i32>,
    pub kind: String,
    pub label: String,
    pub detail: Value,
    pub proficiency: Option<String>,
    pub source: String,
    pub source_quote: Option<String>,
    pub source_ref: Value,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

/// 待插入的档案项；状态固定为 `pending`（表默认值）。
#[derive(Debug, Clone, PartialEq)]
pub struct NewProfileItem {
    pub project_id: i64,
    pub resume_id: Option<i64>,
    pub kind: String,
    pub label: String,
    pub detail: Value,
    pub proficiency: Option<String>,
    pub source: String,
    pub source_quote: Option<String>,
    pub source_ref: Value,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ProfileCounts {
    pub pending: i64,
    pub confirmed: i64,
    pub rejected: i64,
}

/// 列表筛选：状态 / 类型，`id` 升序（录入顺序）；游标 = 上一页最后一项的 id。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileFilter {
    pub status: Option<String>,
    pub kind: Option<String>,
    pub cursor: Option<i64>,
    pub limit: usize,
}

const COLS: &str = "p.id, p.project_id, p.resume_id, r.version, p.kind, p.label, p.detail_json, p.proficiency, p.source, \
     p.source_quote, p.source_ref_json, p.status, p.created_at, p.updated_at";
const FROM: &str = "FROM profile_items p LEFT JOIN resumes r ON r.id = p.resume_id";

pub struct ProfileItemRepo;

impl ProfileItemRepo {
    pub fn insert(conn: &Connection, item: &NewProfileItem, ts: &str) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO profile_items (project_id, resume_id, kind, label, detail_json, proficiency, source, source_quote, \
             source_ref_json, status, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending', ?10, ?10)",
            params![
                item.project_id,
                item.resume_id,
                item.kind,
                item.label,
                json_text(&item.detail),
                item.proficiency,
                item.source,
                item.source_quote,
                json_text(&item.source_ref),
                ts
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn get(conn: &Connection, project_id: i64, id: i64) -> rusqlite::Result<Option<ProfileItemRow>> {
        conn.query_row(
            &format!("SELECT {COLS} {FROM} WHERE p.project_id = ?1 AND p.id = ?2"),
            params![project_id, id],
            row_to_item,
        )
        .optional()
    }

    /// 一批 id 对应的项（`id` 升序）；不属于该方向的 id 直接缺席。
    pub fn get_many(conn: &Connection, project_id: i64, ids: &[i64]) -> rusqlite::Result<Vec<ProfileItemRow>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = vec!["?"; ids.len()].join(", ");
        let sql = format!("SELECT {COLS} {FROM} WHERE p.project_id = ? AND p.id IN ({placeholders}) ORDER BY p.id");
        let mut stmt = conn.prepare(&sql)?;
        let mut values: Vec<&dyn rusqlite::ToSql> = vec![&project_id];
        values.extend(ids.iter().map(|id| id as &dyn rusqlite::ToSql));
        let rows = stmt.query_map(values.as_slice(), row_to_item)?;
        rows.collect()
    }

    /// 一页（[`ProfileFilter`]）；多取一行供调用方判断是否还有下一页。
    pub fn list(conn: &Connection, project_id: i64, filter: &ProfileFilter) -> rusqlite::Result<Vec<ProfileItemRow>> {
        let mut sql = format!("SELECT {COLS} {FROM} WHERE p.project_id = ?1");
        let mut binds: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(project_id)];
        macro_rules! bind {
            ($v:expr) => {{
                binds.push(Box::new($v));
                format!("?{}", binds.len())
            }};
        }
        if let Some(status) = &filter.status {
            let p = bind!(status.clone());
            sql.push_str(&format!(" AND p.status = {p}"));
        }
        if let Some(kind) = &filter.kind {
            let p = bind!(kind.clone());
            sql.push_str(&format!(" AND p.kind = {p}"));
        }
        if let Some(after) = filter.cursor {
            let p = bind!(after);
            sql.push_str(&format!(" AND p.id > {p}"));
        }
        let p = bind!((filter.limit + 1) as i64);
        sql.push_str(&format!(" ORDER BY p.id LIMIT {p}"));
        let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(|b| &**b).collect();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(refs.as_slice(), row_to_item)?;
        rows.collect()
    }

    /// 该方向三种状态各自的项数（`profile.updated` 与列表接口的 `counts`）。
    pub fn counts(conn: &Connection, project_id: i64) -> rusqlite::Result<ProfileCounts> {
        let mut out = ProfileCounts::default();
        let mut stmt =
            conn.prepare("SELECT status, COUNT(*) FROM profile_items WHERE project_id = ?1 GROUP BY status")?;
        let rows = stmt.query_map(params![project_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (status, n) = row?;
            match status.as_str() {
                "pending" => out.pending = n,
                "confirmed" => out.confirmed = n,
                "rejected" => out.rejected = n,
                _ => {}
            }
        }
        Ok(out)
    }

    /// 改内容（标签 / 详情 / 熟练度）；`status = Some` 时同时改状态（编辑已确认 / 已拒绝项 → 回到 pending，D10）。
    #[allow(clippy::too_many_arguments)]
    pub fn update_content(
        conn: &Connection,
        project_id: i64,
        id: i64,
        label: &str,
        detail: &Value,
        proficiency: Option<&str>,
        status: Option<&str>,
        ts: &str,
    ) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE profile_items SET label = ?2, detail_json = ?3, proficiency = ?4, status = COALESCE(?5, status), updated_at = ?6 \
             WHERE project_id = ?1 AND id = ?7",
            params![project_id, label, json_text(detail), proficiency, status, ts, id],
        )
    }

    /// 同一简历版本 + 类型 + 标题的项（`id` 升序）：`upsert_profile_items` 据此决定更新既有的 pending 项还是跳过。
    pub fn by_source_key(
        conn: &Connection,
        project_id: i64,
        resume_id: i64,
        kind: &str,
        label: &str,
    ) -> rusqlite::Result<Vec<ProfileItemRow>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLS} {FROM} WHERE p.project_id = ?1 AND p.resume_id = ?2 AND p.kind = ?3 AND p.label = ?4 ORDER BY p.id"
        ))?;
        let rows = stmt.query_map(params![project_id, resume_id, kind, label], row_to_item)?;
        rows.collect()
    }

    /// 解析工具重写一个 pending 项（同一简历版本再次抽取）：只动内容与来源定位，不动状态 / 类型 / 简历版本；
    /// 条件更新，只影响仍为 pending 的行。
    pub fn update_extracted(
        conn: &Connection,
        project_id: i64,
        id: i64,
        item: &NewProfileItem,
        ts: &str,
    ) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE profile_items SET label = ?3, detail_json = ?4, proficiency = ?5, source_quote = ?6, source_ref_json = ?7, \
             updated_at = ?8 WHERE project_id = ?1 AND id = ?2 AND status = 'pending'",
            params![
                project_id,
                id,
                item.label,
                json_text(&item.detail),
                item.proficiency,
                item.source_quote,
                json_text(&item.source_ref),
                ts
            ],
        )
    }

    /// 把处于 `from` 中任一状态的项改为 `to`（条件更新：状态已被别处改动的行不计）；返回影响行数。
    pub fn set_status(
        conn: &Connection,
        project_id: i64,
        ids: &[i64],
        from: &[&str],
        to: &str,
        ts: &str,
    ) -> rusqlite::Result<usize> {
        if ids.is_empty() || from.is_empty() {
            return Ok(0);
        }
        let mut binds: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(to), Box::new(ts), Box::new(project_id)];
        macro_rules! bind {
            ($v:expr) => {{
                binds.push(Box::new($v));
                format!("?{}", binds.len())
            }};
        }
        let from_sql = from.iter().map(|f| bind!(f.to_string())).collect::<Vec<_>>().join(", ");
        let ids_sql = ids.iter().map(|id| bind!(*id)).collect::<Vec<_>>().join(", ");
        let sql = format!(
            "UPDATE profile_items SET status = ?1, updated_at = ?2 WHERE project_id = ?3 AND status IN ({from_sql}) AND id IN ({ids_sql})"
        );
        let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(|b| &**b).collect();
        conn.execute(&sql, refs.as_slice())
    }

    pub fn delete(conn: &Connection, project_id: i64, ids: &[i64]) -> rusqlite::Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let placeholders = vec!["?"; ids.len()].join(", ");
        let mut values: Vec<&dyn rusqlite::ToSql> = vec![&project_id];
        values.extend(ids.iter().map(|id| id as &dyn rusqlite::ToSql));
        conn.execute(
            &format!("DELETE FROM profile_items WHERE project_id = ? AND id IN ({placeholders})"),
            values.as_slice(),
        )
    }

    /// 该方向全部 confirmed 项（`id` 升序）：`get_profile` 与求职画像的来源。
    pub fn confirmed(conn: &Connection, project_id: i64) -> rusqlite::Result<Vec<ProfileItemRow>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLS} {FROM} WHERE p.project_id = ?1 AND p.status = 'confirmed' ORDER BY p.id"
        ))?;
        let rows = stmt.query_map(params![project_id], row_to_item)?;
        rows.collect()
    }

    /// 合并（D10）：同一事务内插入新项并删除源项；返回 `(新项 id, 删除行数)`。
    pub fn merge(
        conn: &Connection,
        project_id: i64,
        ids: &[i64],
        merged: &NewProfileItem,
        ts: &str,
    ) -> rusqlite::Result<(i64, usize)> {
        let tx = conn.unchecked_transaction()?;
        let new_id = Self::insert(&tx, merged, ts)?;
        let deleted = Self::delete(&tx, project_id, ids)?;
        tx.commit()?;
        Ok((new_id, deleted))
    }

    /// 拆分（D10）：同一事务内插入各部分并删除原项；返回 `(新项 id 列表, 删除行数)`。
    pub fn split(
        conn: &Connection,
        project_id: i64,
        id: i64,
        parts: &[NewProfileItem],
        ts: &str,
    ) -> rusqlite::Result<(Vec<i64>, usize)> {
        let tx = conn.unchecked_transaction()?;
        let mut ids = Vec::with_capacity(parts.len());
        for part in parts {
            ids.push(Self::insert(&tx, part, ts)?);
        }
        let deleted = Self::delete(&tx, project_id, &[id])?;
        tx.commit()?;
        Ok((ids, deleted))
    }
}

fn json_text(v: &Value) -> String {
    v.to_string()
}

fn row_to_item(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProfileItemRow> {
    let detail_json: String = r.get(6)?;
    let source_ref_json: String = r.get(10)?;
    Ok(ProfileItemRow {
        id: r.get(0)?,
        project_id: r.get(1)?,
        resume_id: r.get(2)?,
        resume_version: r.get(3)?,
        kind: r.get(4)?,
        label: r.get(5)?,
        // JSON 列只由本进程写入；解析失败按空对象处理而不是让整行读取失败
        detail: serde_json::from_str(&detail_json).unwrap_or_else(|_| Value::Object(Default::default())),
        proficiency: r.get(7)?,
        source: r.get(8)?,
        source_quote: r.get(9)?,
        source_ref: serde_json::from_str(&source_ref_json).unwrap_or_else(|_| Value::Object(Default::default())),
        status: r.get(11)?,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Db;
    use crate::storage::repos::projects::ProjectRepo;
    use crate::storage::repos::resumes::ResumeRepo;
    use serde_json::json;

    const T1: &str = "2026-01-01T00:00:00Z";
    const T2: &str = "2026-01-02T00:00:00Z";

    /// 一条 pending 档案项；`resume_id` 留空（来源为简历的项在用到时再指向上传记录）。
    fn item(kind: &str, label: &str, source: &str, quote: Option<&str>) -> NewProfileItem {
        NewProfileItem {
            project_id: 1,
            resume_id: None,
            kind: kind.into(),
            label: label.into(),
            detail: json!({ "k": label }),
            proficiency: None,
            source: source.into(),
            source_quote: quote.map(str::to_owned),
            source_ref: json!({ "start": 0, "end": 10 }),
        }
    }

    fn filter(status: Option<&str>, kind: Option<&str>, cursor: Option<i64>, limit: usize) -> ProfileFilter {
        ProfileFilter { status: status.map(str::to_owned), kind: kind.map(str::to_owned), cursor, limit }
    }

    #[test]
    fn insert_get_list_counts_and_status_transitions() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "后端", "projects/p_1", "{}", T1)?;
            ProjectRepo::insert(c, "前端", "projects/p_2", "{}", T1)?;
            ResumeRepo::insert(c, 1, 1, "pdf", "projects/p_1/resume/v1-a.pdf", None, 100, T1)?;
            ResumeRepo::insert(c, 1, 2, "pdf", "projects/p_1/resume/v2-a.pdf", None, 100, T1)?;

            let from_v1 = NewProfileItem { resume_id: Some(1), ..item("skill", "Rust", "resume", Some("熟悉 Rust")) };
            let from_v2 = NewProfileItem { resume_id: Some(2), ..item("experience", "某公司", "resume", Some("在某公司任职")) };
            let a = ProfileItemRepo::insert(c, &from_v1, T1)?;
            let b = ProfileItemRepo::insert(c, &from_v2, T1)?;
            let d = ProfileItemRepo::insert(c, &item("skill", "Go", "manual", None), T1)?;
            assert_eq!((a, b, d), (1, 2, 3));
            assert_eq!(ProfileItemRepo::counts(c, 1)?, ProfileCounts { pending: 3, confirmed: 0, rejected: 0 });
            assert_eq!(ProfileItemRepo::counts(c, 2)?, ProfileCounts::default());

            let got = ProfileItemRepo::get(c, 1, a)?.unwrap();
            assert_eq!((got.kind.as_str(), got.label.as_str(), got.status.as_str()), ("skill", "Rust", "pending"));
            assert_eq!((got.resume_id, got.resume_version), (Some(1), Some(1)));
            // 版本号来自 LEFT JOIN resumes：各自指向自己的来源版本
            assert_eq!(ProfileItemRepo::get(c, 1, b)?.unwrap().resume_version, Some(2));
            assert_eq!(got.detail, json!({ "k": "Rust" }));
            assert_eq!(got.source_quote.as_deref(), Some("熟悉 Rust"));
            assert_eq!(got.created_at, T1);
            assert_eq!(got.updated_at, T1);
            let manual = ProfileItemRepo::get(c, 1, d)?.unwrap();
            assert_eq!((manual.resume_id, manual.resume_version, manual.source.as_str()), (None, None, "manual"));
            // 他方向 / 不存在 → None
            assert!(ProfileItemRepo::get(c, 2, a)?.is_none());
            assert!(ProfileItemRepo::get(c, 1, 99)?.is_none());

            // 列表：id 升序；按状态 / 类型筛选；游标；多取一行
            let all = ProfileItemRepo::list(c, 1, &filter(None, None, None, 10))?;
            assert_eq!(all.iter().map(|i| i.id).collect::<Vec<_>>(), [1, 2, 3]);
            let page1 = ProfileItemRepo::list(c, 1, &filter(None, None, None, 2))?;
            assert_eq!(page1.iter().map(|i| i.id).collect::<Vec<_>>(), [1, 2, 3]);
            let page2 = ProfileItemRepo::list(c, 1, &filter(None, None, Some(page1[1].id), 2))?;
            assert_eq!(page2.iter().map(|i| i.id).collect::<Vec<_>>(), [3]);
            let skills = ProfileItemRepo::list(c, 1, &filter(None, Some("skill"), None, 10))?;
            assert_eq!(skills.iter().map(|i| i.id).collect::<Vec<_>>(), [1, 3]);
            assert!(ProfileItemRepo::list(c, 2, &filter(None, None, None, 10))?.is_empty());

            // 状态：pending → confirmed；confirmed → rejected；条件更新只动匹配状态的行
            assert_eq!(ProfileItemRepo::set_status(c, 1, &[a, b], &["pending"], "confirmed", T2)?, 2);
            assert_eq!(ProfileItemRepo::get(c, 1, a)?.unwrap().updated_at, T2);
            assert_eq!(ProfileItemRepo::set_status(c, 1, &[a, d], &["pending"], "confirmed", T2)?, 1);
            assert_eq!(ProfileItemRepo::counts(c, 1)?, ProfileCounts { pending: 0, confirmed: 3, rejected: 0 });
            assert_eq!(ProfileItemRepo::set_status(c, 1, &[a], &["pending", "confirmed"], "rejected", T2)?, 1);
            // 终态 rejected 不能直接确认
            assert_eq!(ProfileItemRepo::set_status(c, 1, &[a], &["pending"], "confirmed", T2)?, 0);
            assert_eq!(ProfileItemRepo::counts(c, 1)?, ProfileCounts { pending: 0, confirmed: 2, rejected: 1 });
            let confirmed = ProfileItemRepo::confirmed(c, 1)?;
            assert_eq!(confirmed.iter().map(|i| i.id).collect::<Vec<_>>(), [2, 3]);
            assert!(ProfileItemRepo::confirmed(c, 2)?.is_empty());
            assert_eq!(ProfileItemRepo::set_status(c, 1, &[], &["pending"], "confirmed", T2)?, 0);

            // get_many：缺席的 id 不补位、保持 id 序
            let many = ProfileItemRepo::get_many(c, 1, &[d, 999, b])?;
            assert_eq!(many.iter().map(|i| i.id).collect::<Vec<_>>(), [2, 3]);
            assert!(ProfileItemRepo::get_many(c, 2, &[a])?.is_empty());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn update_content_can_return_item_to_pending() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "后端", "projects/p_1", "{}", T1)?;
            let id = ProfileItemRepo::insert(c, &item("skill", "Rust", "resume", Some("q")), T1)?;
            ProfileItemRepo::set_status(c, 1, &[id], &["pending"], "confirmed", T2)?;

            // 只改内容：状态不变
            assert_eq!(
                ProfileItemRepo::update_content(c, 1, id, "Rust / Axum", &json!({ "k": 2 }), Some("熟练"), None, T2)?,
                1
            );
            let got = ProfileItemRepo::get(c, 1, id)?.unwrap();
            assert_eq!(
                (got.label.as_str(), got.detail.clone(), got.proficiency.as_deref(), got.status.as_str()),
                ("Rust / Axum", json!({ "k": 2 }), Some("熟练"), "confirmed")
            );

            // 编辑已确认项 → 回到 pending
            assert_eq!(ProfileItemRepo::update_content(c, 1, id, "Rust", &json!({}), None, Some("pending"), T2)?, 1);
            let got = ProfileItemRepo::get(c, 1, id)?.unwrap();
            assert_eq!((got.label.as_str(), got.proficiency, got.status.as_str()), ("Rust", None, "pending"));
            // 他方向 → 0
            assert_eq!(ProfileItemRepo::update_content(c, 2, id, "x", &json!({}), None, None, T2)?, 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn merge_and_split_replace_rows_atomically() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "后端", "projects/p_1", "{}", T1)?;
            let a = ProfileItemRepo::insert(c, &item("skill", "Rust", "resume", Some("q1")), T1)?;
            let b = ProfileItemRepo::insert(c, &item("skill", "Rust（重复）", "resume", Some("q2")), T1)?;
            let other = ProfileItemRepo::insert(c, &item("skill", "Go", "manual", None), T1)?;

            let mut merged = item("skill", "Rust", "resume", Some("q1"));
            merged.source_ref = json!({ "start": 0, "end": 10, "merged_from": [a, b] });
            let (new_id, deleted) = ProfileItemRepo::merge(c, 1, &[a, b], &merged, T2)?;
            assert_eq!((deleted, new_id), (2, other + 1));
            assert!(ProfileItemRepo::get(c, 1, a)?.is_none());
            assert!(ProfileItemRepo::get(c, 1, b)?.is_none());
            let got = ProfileItemRepo::get(c, 1, new_id)?.unwrap();
            assert_eq!((got.status.as_str(), got.source_ref["merged_from"].clone()), ("pending", json!([a, b])));
            assert_eq!(ProfileItemRepo::counts(c, 1)?.pending, 2);

            let mut parts = Vec::new();
            for label in ["Rust 基础", "Rust 异步"] {
                let mut part = item("skill", label, "resume", Some("q1"));
                part.source_ref = json!({ "start": 0, "end": 10, "split_from": new_id });
                parts.push(part);
            }
            let (ids, deleted) = ProfileItemRepo::split(c, 1, new_id, &parts, T2)?;
            assert_eq!((deleted, ids.len()), (1, 2));
            assert!(ProfileItemRepo::get(c, 1, new_id)?.is_none());
            let split = ProfileItemRepo::get_many(c, 1, &ids)?;
            assert_eq!(split.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["Rust 基础", "Rust 异步"]);
            assert_eq!(split[1].source_ref["split_from"], new_id);

            // 删除：只删本方向；已删的再删为 0
            assert_eq!(ProfileItemRepo::delete(c, 2, &ids)?, 0);
            assert_eq!(ProfileItemRepo::delete(c, 1, &ids)?, 2);
            assert_eq!(ProfileItemRepo::delete(c, 1, &[])?, 0);
            assert_eq!(ProfileItemRepo::counts(c, 1)?.pending, 1);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn source_key_lookup_and_extracted_rewrite_keep_status() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "后端", "projects/p_1", "{}", T1)?;
            ResumeRepo::insert(c, 1, 1, "pdf", "projects/p_1/resume/v1-a.pdf", None, 100, T1)?;
            ResumeRepo::insert(c, 1, 2, "pdf", "projects/p_1/resume/v2-a.pdf", None, 100, T1)?;
            let from_v1 = |label: &str| NewProfileItem { resume_id: Some(1), ..item("skill", label, "resume", Some("q")) };
            let rust_v1 = ProfileItemRepo::insert(c, &from_v1("Rust"), T1)?;
            let go_v1 = ProfileItemRepo::insert(c, &from_v1("Go"), T1)?;
            let rust_v2 = ProfileItemRepo::insert(c, &NewProfileItem { resume_id: Some(2), ..from_v1("Rust") }, T1)?;

            // 键 = 简历版本 + 类型 + 标题：其他版本、其他类型、手动项都不算
            let keys = ProfileItemRepo::by_source_key(c, 1, 1, "skill", "Rust")?;
            assert_eq!(keys.iter().map(|r| r.id).collect::<Vec<_>>(), [rust_v1]);
            assert!(ProfileItemRepo::by_source_key(c, 1, 1, "skill", "rust")?.is_empty());
            assert!(ProfileItemRepo::by_source_key(c, 2, 1, "skill", "Rust")?.is_empty());
            assert_eq!(ProfileItemRepo::by_source_key(c, 1, 2, "skill", "Rust")?[0].id, rust_v2);

            // 重写只动内容与来源定位：id / 状态 / 简历版本不变
            let mut rewritten = from_v1("Rust");
            rewritten.detail = json!({ "category": "语言", "years": 5 });
            rewritten.proficiency = Some("掌握".into());
            rewritten.source_quote = Some("五年 Rust 经验".into());
            rewritten.source_ref = json!({ "resume_id": 1, "version": 1, "start": 3, "end": 9 });
            assert_eq!(ProfileItemRepo::update_extracted(c, 1, rust_v1, &rewritten, T2)?, 1);
            let got = ProfileItemRepo::get(c, 1, rust_v1)?.unwrap();
            assert_eq!(
                (got.status.as_str(), got.resume_id, got.updated_at.as_str(), got.source_quote.as_deref()),
                ("pending", Some(1), T2, Some("五年 Rust 经验"))
            );
            assert_eq!((got.detail.clone(), got.proficiency.as_deref(), got.source_ref["start"].as_u64()), (rewritten.detail, Some("掌握"), Some(3)));
            // 已确认的项不被重写
            ProfileItemRepo::set_status(c, 1, &[go_v1], &["pending"], "confirmed", T2)?;
            assert_eq!(ProfileItemRepo::update_extracted(c, 1, go_v1, &item("skill", "Go", "resume", Some("q")), T2)?, 0);
            assert_eq!(ProfileItemRepo::get(c, 1, go_v1)?.unwrap().status, "confirmed");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn resume_source_requires_quote_and_deleted_resume_only_unlinks() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "后端", "projects/p_1", "{}", T1)?;
            let resume = ResumeRepo::insert(c, 1, 1, "pdf", "projects/p_1/resume/v1-a.pdf", None, 100, T1)?;
            let from_resume = NewProfileItem { resume_id: Some(resume), ..item("skill", "Rust", "resume", Some("q")) };
            let id = ProfileItemRepo::insert(c, &from_resume, T1)?;
            assert_eq!(ProfileItemRepo::get(c, 1, id)?.unwrap().resume_version, Some(1));
            // 表级 CHECK：resume 来源没有 source_quote → 拒绝；resume_id 指向不存在的简历 → 外键拒绝
            assert!(ProfileItemRepo::insert(c, &item("skill", "Go", "resume", None), T1).is_err());
            let dangling = NewProfileItem { resume_id: Some(99), ..item("skill", "Go", "resume", Some("q")) };
            assert!(ProfileItemRepo::insert(c, &dangling, T1).is_err());

            // 删除简历版本：档案项保留，来源关联断开
            ResumeRepo::delete(c, 1, resume)?;
            let got = ProfileItemRepo::get(c, 1, id)?.unwrap();
            assert_eq!((got.resume_id, got.resume_version), (None, None));
            assert_eq!(got.source.as_str(), "resume");
            Ok(())
        })
        .unwrap();
    }
}
