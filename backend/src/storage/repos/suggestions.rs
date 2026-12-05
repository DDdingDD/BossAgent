//! `resume_suggestions` 表（ARCH §10.6；PRD §5.2、F-07-02 / F-07-03）：每个岗位一行建议草案。
//! `items_json` 由 Agent 写入、同一 `revision` 内不再改动；`decisions_json` 是界面写入的审阅层（[`evidence::Decision`]），
//! 生效值 = 审阅层 ?? Agent 原值。重新生成 → `revision + 1`、审阅层清空、`status = draft`。
//! 表上没有唯一约束：「按岗位取当前行 + 写入」在同一个 `with_conn` 临界区内完成。
//!
//! [`evidence::Decision`]: crate::evidence::Decision

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;

use crate::evidence::{Decision, SuggestionItem};

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SuggestionRow {
    pub id: i64,
    pub project_id: i64,
    pub job_id: i64,
    pub jd_requirements: Value,
    pub revision: i32,
    pub items: Vec<SuggestionItem>,
    /// `None`：这一版还没有任何审阅记录（重新生成后回到这个状态）。
    pub decisions: Option<Vec<Decision>>,
    /// `draft` / `reviewed`，与 [`crate::evidence::is_reviewed`] 一致，由写入方计算。
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

const COLS: &str = "id, project_id, job_id, jd_requirements_json, revision, items_json, decisions_json, status, created_at, updated_at";

pub struct SuggestionRepo;

impl SuggestionRepo {
    /// 该岗位当前的建议（表设计为每岗位一行；若历史数据出现多行，取最新一行）。
    pub fn by_job(conn: &Connection, project_id: i64, job_id: i64) -> rusqlite::Result<Option<SuggestionRow>> {
        conn.query_row(
            &format!("SELECT {COLS} FROM resume_suggestions WHERE project_id = ?1 AND job_id = ?2 ORDER BY revision DESC, id DESC LIMIT 1"),
            params![project_id, job_id],
            row_to_suggestion,
        )
        .optional()
    }

    pub fn get(conn: &Connection, project_id: i64, id: i64) -> rusqlite::Result<Option<SuggestionRow>> {
        conn.query_row(&format!("SELECT {COLS} FROM resume_suggestions WHERE project_id = ?1 AND id = ?2"), params![project_id, id], row_to_suggestion)
            .optional()
    }

    /// 不带方向的的存在性检查：方向内查不到时用来区分「其他方向」与「不存在」。
    pub fn exists(conn: &Connection, id: i64) -> rusqlite::Result<bool> {
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM resume_suggestions WHERE id = ?1", params![id], |r| r.get(0))?;
        Ok(n > 0)
    }

    /// 该方向全部建议，最近更新的在前。
    pub fn list(conn: &Connection, project_id: i64) -> rusqlite::Result<Vec<SuggestionRow>> {
        let mut stmt = conn.prepare(&format!("SELECT {COLS} FROM resume_suggestions WHERE project_id = ?1 ORDER BY updated_at DESC, id DESC"))?;
        let rows = stmt.query_map(params![project_id], row_to_suggestion)?;
        rows.collect()
    }

    pub fn insert(conn: &Connection, project_id: i64, job_id: i64, jd_requirements: &str, items: &str, ts: &str) -> rusqlite::Result<i64> {
        conn.execute(
            "INSERT INTO resume_suggestions (project_id, job_id, jd_requirements_json, revision, items_json, decisions_json, status, created_at, updated_at)
             VALUES (?1, ?2, ?3, 1, ?4, NULL, 'draft', ?5, ?5)",
            params![project_id, job_id, jd_requirements, items, ts],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// 重新生成：版本 +1、替换条目与 JD 拆解、清空审阅层、回到 `draft`。
    pub fn regenerate(
        conn: &Connection,
        project_id: i64,
        id: i64,
        jd_requirements: &str,
        items: &str,
        ts: &str,
    ) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE resume_suggestions
             SET jd_requirements_json = ?3, revision = revision + 1, items_json = ?4, decisions_json = NULL, status = 'draft', updated_at = ?5
             WHERE project_id = ?1 AND id = ?2",
            params![project_id, id, jd_requirements, items, ts],
        )
    }

    /// 只写审阅层与状态；`decisions` 为 `None` 时等同清空。
    pub fn apply_review(
        conn: &Connection,
        project_id: i64,
        id: i64,
        expected_revision: i32,
        decisions: Option<&str>,
        status: &str,
        ts: &str,
    ) -> rusqlite::Result<usize> {
        conn.execute(
            "UPDATE resume_suggestions SET decisions_json = ?3, status = ?4, updated_at = ?5
             WHERE project_id = ?1 AND id = ?2 AND revision = ?6",
            params![project_id, id, decisions, status, ts, expected_revision],
        )
    }
}

fn row_to_suggestion(r: &rusqlite::Row<'_>) -> rusqlite::Result<SuggestionRow> {
    let jd: String = r.get(3)?;
    let items: String = r.get(5)?;
    let decisions: Option<String> = r.get(6)?;
    Ok(SuggestionRow {
        id: r.get(0)?,
        project_id: r.get(1)?,
        job_id: r.get(2)?,
        jd_requirements: serde_json::from_str(&jd).unwrap_or_else(|_| Value::Object(Default::default())),
        revision: r.get(4)?,
        items: serde_json::from_str(&items).unwrap_or_default(),
        decisions: decisions.and_then(|s| serde_json::from_str(&s).ok()),
        status: r.get(7)?,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Db;
    use crate::storage::repos::projects::ProjectRepo;

    const T1: &str = "2026-01-01T00:00:00Z";
    const T2: &str = "2026-01-02T00:00:00Z";

    fn item(n: i32, text: &str) -> SuggestionItem {
        SuggestionItem {
            suggestion_item_id: n,
            action: "rewrite".into(),
            original: String::new(),
            suggestion: text.into(),
            jd_quote: String::new(),
            profile_item_ids: vec![7],
            risk: "safe".into(),
        }
    }

    /// `resume_suggestions.job_id` 有外键：先入库一条岗位。
    fn seed(conn: &Connection, project_id: i64) -> i64 {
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
        JobRepo::get_by_boss_id(conn, project_id, &format!("j-{project_id}")).unwrap().unwrap().id
    }

    #[test]
    fn rows_scope_by_project_and_regenerate_resets_the_review_layer() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "后端", "projects/p_1", "{}", T1)?;
            ProjectRepo::insert(c, "前端", "projects/p_2", "{}", T1)?;
            let job = seed(c, 1);
            assert_eq!(SuggestionRepo::by_job(c, 1, job)?, None);
            assert!(!SuggestionRepo::exists(c, 1)?);

            let items = serde_json::to_string(&[item(1, "甲"), item(2, "乙")]).unwrap();
            let id = SuggestionRepo::insert(c, 1, job, r#"{"required":[]}"#, &items, T1)?;
            let row = SuggestionRepo::by_job(c, 1, job)?.unwrap();
            assert_eq!((row.id, row.revision, row.status.as_str(), row.decisions.as_ref()), (id, 1, "draft", None));
            assert_eq!(row.items.len(), 2);
            assert_eq!(row.jd_requirements, serde_json::json!({ "required": [] }));
            assert_eq!(row.created_at, T1);
            // 他方向 / 不存在 → None；不带方向的存在性检查
            assert_eq!(SuggestionRepo::get(c, 2, id)?, None);
            assert!(SuggestionRepo::exists(c, id)?);
            assert!(!SuggestionRepo::exists(c, id + 1)?);

            // 审阅层：写入后能读回；只写回同一版本，版本不符 → 0 行
            let decisions = r#"[{"item_id":1,"decision":"approved"}]"#;
            assert_eq!(SuggestionRepo::apply_review(c, 1, id, 1, Some(decisions), "reviewed", T2)?, 1);
            assert_eq!(SuggestionRepo::apply_review(c, 1, id, 2, None, "draft", T2)?, 0);
            let row = SuggestionRepo::get(c, 1, id)?.unwrap();
            assert_eq!((row.decisions.as_ref().map(|d| d.len()), row.status.as_str(), row.updated_at.as_str()), (Some(1), "reviewed", T2));
            // 落库 JSON 形状与 evidence::Decision 一致（可选字段省略）
            let raw: String = c.query_row("SELECT decisions_json FROM resume_suggestions WHERE id = ?1", params![id], |r| r.get(0))?;
            assert_eq!(raw, r#"[{"item_id":1,"decision":"approved"}]"#);

            // 重新生成：版本 +1、条目替换、审阅层清空、回到 draft
            let items = serde_json::to_string(&[item(1, "新")]).unwrap();
            assert_eq!(SuggestionRepo::regenerate(c, 1, id, r#"{"required":[{"text":"x","quote":"x"}]}"#, &items, T2)?, 1);
            let row = SuggestionRepo::by_job(c, 1, job)?.unwrap();
            assert_eq!((row.id, row.revision, row.status.as_str(), row.decisions.as_ref()), (id, 2, "draft", None));
            assert_eq!((row.items.len(), row.items[0].suggestion.as_str()), (1, "新"));
            assert_eq!(row.jd_requirements["required"][0]["text"], "x");
            // 列表按更新时间倒序
            let other = seed(c, 1);
            let _ = SuggestionRepo::insert(c, 1, other, "{}", &items, T1)?;
            let list = SuggestionRepo::list(c, 1)?;
            assert_eq!(list.iter().map(|r| r.id).collect::<Vec<_>>(), [id, id + 1]);
            assert!(SuggestionRepo::list(c, 2)?.is_empty());
            Ok(())
        })
        .unwrap();
    }
}
