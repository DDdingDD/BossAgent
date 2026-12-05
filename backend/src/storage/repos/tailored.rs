//! `tailored_resumes` 表（ARCH §10.6；PRD §5.2、F-07-04 / F-07-05）：每个岗位一行定制简历。
//! `content_blocks_json` 是结构化内容块（事实源，[`crate::evidence::ContentBlock`]），`content_md` 是服务端渲染结果，
//! `file_path` 只存相对 `<HOME>` 的路径，`evidence_snapshot_json` 在保存时冻结。文件由 `resumes::tailored` 落盘。
//! 表上没有唯一约束：「按岗位取当前行 + 写入」在同一个 `with_conn` 临界区内完成。

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::evidence::ContentBlock;

#[derive(Debug, Clone, PartialEq)]
pub struct TailoredRow {
    pub id: i64,
    pub project_id: i64,
    pub job_id: i64,
    pub suggestion_id: i64,
    /// 保存正文时绑定的建议版本。
    pub suggestion_revision: i32,
    pub blocks: Vec<ContentBlock>,
    pub content_md: String,
    /// 相对 `<HOME>`（`/` 分隔）；文件写入成功后才有值。
    pub file_path: Option<String>,
    pub evidence_snapshot: Value,
    pub revision: i32,
    pub created_at: String,
    pub updated_at: String,
}

const COLS: &str = "id, project_id, job_id, suggestion_id, suggestion_revision, content_blocks_json, content_md, file_path, evidence_snapshot_json, revision, created_at, updated_at";

pub struct TailoredRepo;

impl TailoredRepo {
    pub fn get(conn: &Connection, project_id: i64, id: i64) -> rusqlite::Result<Option<TailoredRow>> {
        conn.query_row(&format!("SELECT {COLS} FROM tailored_resumes WHERE project_id = ?1 AND id = ?2"), params![project_id, id], row_to_tailored)
            .optional()
    }

    /// 该岗位当前的定制简历（表设计为每岗位一行；若历史数据出现多行，取最新一行）。
    pub fn by_job(conn: &Connection, project_id: i64, job_id: i64) -> rusqlite::Result<Option<TailoredRow>> {
        conn.query_row(
            &format!("SELECT {COLS} FROM tailored_resumes WHERE project_id = ?1 AND job_id = ?2 ORDER BY id DESC LIMIT 1"),
            params![project_id, job_id],
            row_to_tailored,
        )
        .optional()
    }

    /// 该方向全部定制简历，最近更新的在前；`job_id` 为 `Some` 时只取该岗位的。
    pub fn list(conn: &Connection, project_id: i64, job_id: Option<i64>) -> rusqlite::Result<Vec<TailoredRow>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLS} FROM tailored_resumes WHERE project_id = ?1 AND (?2 IS NULL OR job_id = ?2) ORDER BY updated_at DESC, id DESC"
        ))?;
        let rows = stmt.query_map(params![project_id, job_id], row_to_tailored)?;
        rows.collect()
    }

    /// 基于某份建议（任意版本）生成的定制简历数：重新生成建议前的提示用。
    pub fn count_by_suggestion(conn: &Connection, project_id: i64, suggestion_id: i64) -> rusqlite::Result<i64> {
        conn.query_row(
            "SELECT COUNT(*) FROM tailored_resumes WHERE project_id = ?1 AND suggestion_id = ?2",
            params![project_id, suggestion_id],
            |r| r.get(0),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert(
        conn: &Connection,
        project_id: i64,
        job_id: i64,
        suggestion_id: i64,
        suggestion_revision: i32,
        blocks: &str,
        content_md: &str,
        snapshot: &str,
        ts: &str,
    ) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO tailored_resumes
             (project_id, job_id, suggestion_id, suggestion_revision, content_blocks_json, content_md, file_path, evidence_snapshot_json, revision, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, 1, ?8, ?8)",
            params![project_id, job_id, suggestion_id, suggestion_revision, blocks, content_md, snapshot, ts],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// 覆盖保存：替换建议版本、内容块、渲染结果与快照，`revision + 1`；只写回 `expected_revision` 那一版。
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        conn: &Connection,
        project_id: i64,
        id: i64,
        expected_revision: i32,
        suggestion_id: i64,
        suggestion_revision: i32,
        blocks: &str,
        content_md: &str,
        snapshot: &str,
        ts: &str,
    ) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE tailored_resumes
             SET suggestion_id = ?3, suggestion_revision = ?4, content_blocks_json = ?5, content_md = ?6, evidence_snapshot_json = ?7,
                 revision = revision + 1, updated_at = ?8
             WHERE project_id = ?1 AND id = ?2 AND revision = ?9",
            params![project_id, id, suggestion_id, suggestion_revision, blocks, content_md, snapshot, ts, expected_revision],
        )
    }

    pub fn set_file_path(conn: &Connection, project_id: i64, id: i64, file_path: &str) -> rusqlite::Result<usize> {
        conn.execute("UPDATE tailored_resumes SET file_path = ?3 WHERE project_id = ?1 AND id = ?2", params![project_id, id, file_path])
    }

    /// 首次保存时文件写失败 → 回滚刚插入的记录。界面编辑后文件写失败不回滚（记录已是新版本，下次保存重写文件）。
    pub fn delete(conn: &Connection, project_id: i64, id: i64) -> rusqlite::Result<usize> {
        conn.execute("DELETE FROM tailored_resumes WHERE project_id = ?1 AND id = ?2", params![project_id, id])
    }
}

fn row_to_tailored(r: &rusqlite::Row<'_>) -> rusqlite::Result<TailoredRow> {
    let blocks: String = r.get(5)?;
    let snapshot: String = r.get(8)?;
    Ok(TailoredRow {
        id: r.get(0)?,
        project_id: r.get(1)?,
        job_id: r.get(2)?,
        suggestion_id: r.get(3)?,
        suggestion_revision: r.get(4)?,
        blocks: serde_json::from_str(&blocks).unwrap_or_default(),
        content_md: r.get(6)?,
        file_path: r.get(7)?,
        evidence_snapshot: serde_json::from_str(&snapshot).unwrap_or_else(|_| Value::Object(Default::default())),
        revision: r.get(9)?,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Db;
    use crate::storage::repos::projects::ProjectRepo;
    use crate::storage::repos::suggestions::SuggestionRepo;

    const T1: &str = "2026-01-01T00:00:00Z";
    const T2: &str = "2026-01-02T00:00:00Z";
    const BLOCKS: &str = r#"[{"block_id":"name","kind":"basic_info","text":"张三","profile_item_ids":[],"content_hash":"h"}]"#;

    fn seed(conn: &Connection, project_id: i64) -> (i64, i64) {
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
        let job_id = JobRepo::get_by_boss_id(conn, project_id, &format!("j-{project_id}")).unwrap().unwrap().id;
        let suggestion_id = SuggestionRepo::insert(conn, project_id, job_id, "{}", "[]", T1).unwrap();
        (job_id, suggestion_id)
    }

    #[test]
    fn rows_scope_by_project_and_update_bumps_revision() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "后端", "projects/p_1", "{}", T1)?;
            ProjectRepo::insert(c, "前端", "projects/p_2", "{}", T1)?;
            let (job, suggestion) = seed(c, 1);
            let (other_job, _) = seed(c, 2);
            assert_eq!(TailoredRepo::by_job(c, 1, job)?, None);
            assert_eq!(TailoredRepo::count_by_suggestion(c, 1, suggestion)?, 0);

            let id = TailoredRepo::insert(c, 1, job, suggestion, 1, BLOCKS, "# 张三", r#"{"version":1}"#, T1)?;
            let row = TailoredRepo::by_job(c, 1, job)?.unwrap();
            assert_eq!((row.id, row.suggestion_id, row.suggestion_revision, row.revision, row.file_path.as_ref()), (id, suggestion, 1, 1, None));
            assert_eq!((row.blocks.len(), row.blocks[0].block_id.as_str(), row.content_md.as_str()), (1, "name", "# 张三"));
            assert_eq!(row.evidence_snapshot["version"], 1);
            assert_eq!(row.created_at, T1);
            // 他方向 / 不存在 → None；列表按方向与岗位过滤
            assert_eq!(TailoredRepo::get(c, 2, id)?, None);
            assert_eq!(TailoredRepo::list(c, 2, None)?.len(), 0);
            assert_eq!(TailoredRepo::list(c, 1, Some(job))?.len(), 1);
            assert_eq!(TailoredRepo::list(c, 1, Some(other_job))?.len(), 0);
            assert_eq!(TailoredRepo::count_by_suggestion(c, 1, suggestion)?, 1);

            assert_eq!(TailoredRepo::set_file_path(c, 1, id, "projects/p_1/tailored/1-x-resume.md")?, 1);
            // 版本不符 → 0 行；相符 → 版本 +1、建议版本与内容一起替换
            assert_eq!(TailoredRepo::update(c, 1, id, 2, suggestion, 3, BLOCKS, "## 新", "{}", T2)?, 0);
            assert_eq!(TailoredRepo::update(c, 1, id, 1, suggestion, 3, BLOCKS, "## 新", "{}", T2)?, 1);
            let row = TailoredRepo::get(c, 1, id)?.unwrap();
            assert_eq!((row.revision, row.suggestion_revision, row.content_md.as_str(), row.updated_at.as_str()), (2, 3, "## 新", T2));
            assert_eq!(row.file_path.as_deref(), Some("projects/p_1/tailored/1-x-resume.md"));
            assert_eq!(row.evidence_snapshot, serde_json::json!({}));

            assert_eq!(TailoredRepo::delete(c, 2, id)?, 0);
            assert_eq!(TailoredRepo::delete(c, 1, id)?, 1);
            assert_eq!(TailoredRepo::by_job(c, 1, job)?, None);
            Ok(())
        })
        .unwrap();
    }
}
