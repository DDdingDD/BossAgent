//! `candidates` 表（ARCH §10.2、§10.7；PRD F-05-03）：岗位进入求职流程后的状态与备注，`(project_id, job_id)` 唯一。
//! 状态能否迁移由 `jobs::candidates` 判定，这里只做存取；列表按 `updated_at DESC, job_id DESC`，游标 = `(updated_at, job_id)`。

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

/// 候选状态（ARCH §10.7）：`new → triaging`；`triaging → shortlisted | skipped`；`shortlisted → applied | closed`；
/// `applied → interviewing`；`interviewing → closed`；`closed` / `skipped` 为终态。
pub const CANDIDATE_STATUSES: [&str; 7] =
    ["new", "triaging", "shortlisted", "applied", "interviewing", "closed", "skipped"];

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CandidateRow {
    pub id: i64,
    pub project_id: i64,
    pub job_id: i64,
    /// [`CANDIDATE_STATUSES`] 之一。
    pub status: String,
    pub note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// 列表筛选：状态；游标 = 上一页最后一项的 `(updated_at, job_id)`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateFilter {
    pub status: Option<String>,
    pub cursor: Option<(String, i64)>,
    pub limit: usize,
}

const COLS: &str = "id, project_id, job_id, status, note, created_at, updated_at";

pub struct CandidateRepo;

impl CandidateRepo {
    pub fn get(conn: &Connection, project_id: i64, job_id: i64) -> rusqlite::Result<Option<CandidateRow>> {
        conn.query_row(
            &format!("SELECT {COLS} FROM candidates WHERE project_id = ?1 AND job_id = ?2"),
            params![project_id, job_id],
            row_to_candidate,
        )
        .optional()
    }

    /// 新建候选记录，或更新已有记录的状态（备注与 `created_at` 保留）；返回 `(是否新建, 最新行)`。
    pub fn upsert_status(
        conn: &Connection,
        project_id: i64,
        job_id: i64,
        status: &str,
        ts: &str,
    ) -> rusqlite::Result<(bool, CandidateRow)> {
        let created = conn.execute(
            "INSERT OR IGNORE INTO candidates (project_id, job_id, status, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
            params![project_id, job_id, status, ts],
        )? > 0;
        if !created {
            conn.execute(
                "UPDATE candidates SET status = ?3, updated_at = ?4 WHERE project_id = ?1 AND job_id = ?2",
                params![project_id, job_id, status, ts],
            )?;
        }
        let row = Self::get(conn, project_id, job_id)?.expect("刚写入的候选记录必然存在");
        Ok((created, row))
    }

    /// 改备注（`None` 清空）；返回影响行数，0 表示该岗位不是本方向候选。
    pub fn set_note(
        conn: &Connection,
        project_id: i64,
        job_id: i64,
        note: Option<&str>,
        ts: &str,
    ) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE candidates SET note = ?3, updated_at = ?4 WHERE project_id = ?1 AND job_id = ?2",
            params![project_id, job_id, note, ts],
        )
    }

    /// 移出候选；返回影响行数，0 表示该岗位不是本方向候选。
    pub fn delete(conn: &Connection, project_id: i64, job_id: i64) -> rusqlite::Result<usize> {
        conn.execute("DELETE FROM candidates WHERE project_id = ?1 AND job_id = ?2", params![project_id, job_id])
    }

    /// 列表查询：`(rows, total)`，最多返回 `limit + 1` 行，多出的一行供调用方判断是否还有下一页；
    /// `total` 只按筛选条件计数、不含游标。
    pub fn list(conn: &Connection, project_id: i64, filter: &CandidateFilter) -> rusqlite::Result<(Vec<CandidateRow>, i64)> {
        let mut where_sql = String::from("project_id = ?1");
        let mut binds: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(project_id)];
        macro_rules! bind {
            ($v:expr) => {{
                binds.push(Box::new($v));
                format!("?{}", binds.len())
            }};
        }
        if let Some(status) = &filter.status {
            let p = bind!(status.clone());
            where_sql.push_str(&format!(" AND status = {p}"));
        }
        // 先按筛选条件计数，再拼游标条件（游标不影响 total）
        let filter_refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(|b| &**b).collect();
        let total: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM candidates WHERE {where_sql}"), filter_refs.as_slice(), |r| r.get(0))?;
        if let Some((at, job_id)) = &filter.cursor {
            let (a, b, c) = (bind!(at.clone()), bind!(at.clone()), bind!(*job_id));
            where_sql.push_str(&format!(" AND (updated_at < {a} OR (updated_at = {b} AND job_id < {c}))"));
        }
        let limit = bind!((filter.limit + 1) as i64);
        let sql = format!("SELECT {COLS} FROM candidates WHERE {where_sql} ORDER BY updated_at DESC, job_id DESC LIMIT {limit}");
        let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(|b| &**b).collect();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(refs.as_slice(), row_to_candidate)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((rows, total))
    }
}

fn row_to_candidate(r: &rusqlite::Row<'_>) -> rusqlite::Result<CandidateRow> {
    Ok(CandidateRow {
        id: r.get(0)?,
        project_id: r.get(1)?,
        job_id: r.get(2)?,
        status: r.get(3)?,
        note: r.get(4)?,
        created_at: r.get(5)?,
        updated_at: r.get(6)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::config::CollectionConfig;
    use crate::jobs::normalize::normalize;
    use crate::storage::Db;
    use crate::storage::repos::jobs::JobRepo;
    use crate::storage::repos::projects::ProjectRepo;
    use crate::tasks::sidecar::{Brand, Hr, JobItem, LiveStatus};
    use serde_json::json;

    const T1: &str = "2026-01-01T00:00:00Z";
    const T2: &str = "2026-01-02T00:00:00Z";
    const T3: &str = "2026-01-03T00:00:00Z";

    /// `candidates.job_id` / `projects` 都有外键：建两个方向，再在 `project_id` 下入库几条岗位，返回其 id。
    fn seed_jobs(c: &Connection, project_id: i64, ids: &[&str]) -> rusqlite::Result<Vec<i64>> {
        let jobs: Vec<_> = ids
            .iter()
            .map(|id| {
                normalize(
                    &JobItem {
                        boss_job_id: (*id).into(),
                        encrypt_job_id: format!("e-{id}"),
                        title: "Rust 开发".into(),
                        company: "某公司".into(),
                        city: "上海".into(),
                        district: "浦东新区".into(),
                        salary: "15-25K".into(),
                        exp: "3-5年".into(),
                        edu: "本科".into(),
                        desc: "岗".repeat(120),
                        url: format!("https://www.zhipin.com/job_detail/e-{id}.html"),
                        security_id: format!("s-{id}"),
                        skills: vec!["Rust".into()],
                        welfare: vec![],
                        brand: Brand {
                            industry: "互联网".into(),
                            scale: "100-499人".into(),
                            stage: "不需要融资".into(),
                        },
                        hr: Hr { name: "王女士".into(), title: "HR".into() },
                        live_status: LiveStatus::Open,
                        raw: json!({ "id": id }),
                    },
                    &CollectionConfig::default(),
                    None,
                )
                .unwrap()
            })
            .collect();
        JobRepo::upsert_batch(c, project_id, &jobs, T1)?;
        ids.iter().map(|id| Ok(JobRepo::get_by_boss_id(c, project_id, id)?.unwrap().id)).collect()
    }

    fn filter(status: Option<&str>, cursor: Option<(String, i64)>, limit: usize) -> CandidateFilter {
        CandidateFilter { status: status.map(str::to_owned), cursor, limit }
    }

    #[test]
    fn upsert_sets_status_keeping_note_and_created_at() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "后端", "projects/p_1", "{}", T1)?;
            ProjectRepo::insert(c, "前端", "projects/p_2", "{}", T1)?;
            let ids = seed_jobs(c, 1, &["a", "b"])?;
            let (a, b) = (ids[0], ids[1]);
            assert!(CandidateRepo::get(c, 1, a)?.is_none());

            // 新建
            let (created, row) = CandidateRepo::upsert_status(c, 1, a, "new", T1)?;
            assert!(created);
            assert_eq!(
                (row.id, row.project_id, row.job_id, row.status.as_str(), row.note.as_deref()),
                (1, 1, a, "new", None)
            );
            assert_eq!((row.created_at.as_str(), row.updated_at.as_str()), (T1, T1));
            // 再次写入：不是新建，只刷新状态与 updated_at
            let (created, row) = CandidateRepo::upsert_status(c, 1, a, "triaging", T2)?;
            assert!(!created);
            assert_eq!(
                (row.id, row.status.as_str(), row.created_at.as_str(), row.updated_at.as_str()),
                (1, "triaging", T1, T2)
            );

            // 备注：改状态不动备注；None 清空
            assert_eq!(CandidateRepo::set_note(c, 1, a, Some("已投"), T3)?, 1);
            assert_eq!(CandidateRepo::get(c, 1, a)?.unwrap().note.as_deref(), Some("已投"));
            CandidateRepo::upsert_status(c, 1, a, "shortlisted", T3)?;
            let got = CandidateRepo::get(c, 1, a)?.unwrap();
            assert_eq!((got.status.as_str(), got.note.as_deref()), ("shortlisted", Some("已投")));
            assert_eq!(CandidateRepo::set_note(c, 1, a, None, T3)?, 1);
            assert!(CandidateRepo::get(c, 1, a)?.unwrap().note.is_none());
            // 他方向 / 不存在的岗位 → 0
            assert_eq!(CandidateRepo::set_note(c, 2, a, Some("x"), T3)?, 0);
            assert_eq!(CandidateRepo::set_note(c, 1, 999, Some("x"), T3)?, 0);
            assert!(CandidateRepo::get(c, 2, a)?.is_none());
            let other = CandidateRepo::upsert_status(c, 2, b, "new", T3)?;
            assert!(other.0);

            // 删除：只影响本方向
            assert_eq!(CandidateRepo::delete(c, 2, a)?, 0);
            assert_eq!(CandidateRepo::delete(c, 1, a)?, 1);
            assert_eq!(CandidateRepo::delete(c, 1, a)?, 0);
            assert!(CandidateRepo::get(c, 1, a)?.is_none());
            assert!(CandidateRepo::get(c, 2, b)?.is_some());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn list_orders_by_recent_update_with_cursor_and_total() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "后端", "projects/p_1", "{}", T1)?;
            ProjectRepo::insert(c, "前端", "projects/p_2", "{}", T1)?;
            let ids = seed_jobs(c, 1, &["a", "b", "c", "d"])?;
            let [ja, jb, jc, jd] = [ids[0], ids[1], ids[2], ids[3]];
            let job_ids = |rows: &[CandidateRow]| rows.iter().map(|r| r.job_id).collect::<Vec<_>>();
            assert_eq!(CandidateRepo::list(c, 1, &filter(None, None, 10))?, (Vec::new(), 0));

            // a、d 同一时刻：job_id 降序；c 最近更新排最前
            CandidateRepo::upsert_status(c, 1, ja, "new", T1)?;
            CandidateRepo::upsert_status(c, 1, jd, "skipped", T1)?;
            CandidateRepo::upsert_status(c, 1, jb, "new", T2)?;
            CandidateRepo::upsert_status(c, 1, jc, "triaging", T3)?;
            let (rows, total) = CandidateRepo::list(c, 1, &filter(None, None, 10))?;
            assert_eq!((job_ids(&rows), total), (vec![jc, jb, jd, ja], 4));

            // 多取一行；游标从 b 之后继续
            let (page1, total) = CandidateRepo::list(c, 1, &filter(None, None, 2))?;
            assert_eq!((job_ids(&page1), total), (vec![jc, jb, jd], 4));
            let (page2, total) = CandidateRepo::list(c, 1, &filter(None, Some((T2.to_owned(), jb)), 2))?;
            assert_eq!((job_ids(&page2), total), (vec![jd, ja], 4));

            // 状态筛选；total 随筛选变化
            let (rows, total) = CandidateRepo::list(c, 1, &filter(Some("new"), None, 10))?;
            assert_eq!((job_ids(&rows), total), (vec![jb, ja], 2));
            let (rows, total) = CandidateRepo::list(c, 1, &filter(Some("closed"), None, 10))?;
            assert_eq!((rows.len(), total), (0, 0));
            // 方向隔离
            let (rows, total) = CandidateRepo::list(c, 2, &filter(None, None, 10))?;
            assert_eq!((rows.len(), total), (0, 0));
            Ok(())
        })
        .unwrap();
    }
}
