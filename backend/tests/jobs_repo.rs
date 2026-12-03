//! `jobs` 表 upsert 在真实磁盘库（WAL、迁移含 V2 `encrypt_job_id`）上的往返（PRD F-02-06 / AC-02-4）：
//! 经 `Db::with_conn` 异步路径入库后，`encrypt_job_id`、JSON 列与粗评分四列可读回，方向概览统计随之变化，
//! 重新打开数据库仍在，删方向级联清空。

mod common;

use bossagent_backend::jobs::config::CollectionConfig;
use bossagent_backend::jobs::normalize::{normalize, NewJob};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::jobs::{JobRepo, UpsertStats};
use bossagent_backend::storage::repos::projects::ProjectRepo;
use bossagent_backend::storage::Db;
use bossagent_backend::tasks::sidecar::{Brand, Hr, JobItem, LiveStatus};
use bossagent_backend::test_support::*;
use common::*;
use serde_json::json;

const TOKEN: &str = "t0k";
const T1: &str = "2026-01-01T00:00:00Z";
const T2: &str = "2026-01-02T00:00:00Z";

fn state() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let st = make_state(dir.path(), Some(TOKEN), Some(5173), 43128);
    (dir, st)
}

/// 一条合法的 sidecar 条目（`desc` 恰好 `desc_len` 个字）经 [`normalize`] 得到 [`NewJob`]。
/// 方向配置：关键词 Rust / Tokio（岗位都命中）+ 期望 ≥ 20K（23.3K 满足）→ 粗评分 (1×2 + 1×1)/3 = 1 → 5.0 优先查看。
fn new_job(id: &str, desc_len: usize) -> NewJob {
    let cfg = CollectionConfig { keywords: vec!["Rust".into(), "Tokio".into()], min_salary: Some(20.0), ..Default::default() };
    let item = JobItem {
        boss_job_id: id.into(),
        encrypt_job_id: format!("e-{id}"),
        title: "Rust 开发工程师".into(),
        company: "某科技公司".into(),
        city: "上海".into(),
        district: "浦东新区".into(),
        salary: "15-25K·14薪".into(),
        exp: "3-5年".into(),
        edu: "本科".into(),
        desc: "岗".repeat(desc_len),
        url: format!("https://www.zhipin.com/job_detail/e-{id}.html"),
        security_id: format!("s-{id}"),
        skills: vec!["Rust".into(), "Tokio".into()],
        welfare: vec!["五险一金".into(), "弹性办公".into()],
        brand: Brand { industry: "互联网".into(), scale: "100-499人".into(), stage: "不需要融资".into() },
        hr: Hr { name: "王女士".into(), title: "HR".into() },
        live_status: LiveStatus::Open,
        raw: json!({ "encryptJobId": id, "lid": "x" }),
    };
    normalize(&item, &cfg, None).unwrap()
}

#[tokio::test]
async fn upsert_through_state_db_round_trips_and_feeds_overview() {
    let (_dir, st) = state();
    let project_id = project(&st, "后端").await.id;

    let stats = st
        .db
        .with_conn(move |c| JobRepo::upsert_batch(c, project_id, &[new_job("a", 120), new_job("b", 120)], T1))
        .await
        .expect("upsert");
    assert_eq!(stats, UpsertStats { inserted: 2, updated: 0 });

    let (row, overview) = st
        .db
        .with_conn(move |c| Ok((JobRepo::get_by_boss_id(c, project_id, "a")?, ProjectRepo::overview_stats(c, project_id)?)))
        .await
        .expect("read back");
    assert_eq!((overview.jobs, overview.last_crawled_at.as_deref()), (2, Some(T1)));
    let row = row.expect("row a");
    assert_eq!((row.project_id, row.boss_job_id.as_str(), row.encrypt_job_id.as_deref()), (project_id, "a", Some("e-a")));
    assert_eq!((row.salary_avg, row.salary_tier.as_deref()), (Some(23.3), Some("15-30K")));
    assert_eq!(row.skills, vec!["Rust".to_owned(), "Tokio".to_owned()]);
    assert_eq!(row.welfare, vec!["五险一金".to_owned(), "弹性办公".to_owned()]);
    assert_eq!(row.brand, json!({ "industry": "互联网", "scale": "100-499人", "stage": "不需要融资" }));
    assert_eq!(row.hr, json!({ "name": "王女士", "title": "HR" }));
    assert_eq!(row.raw_json, json!({ "encryptJobId": "a", "lid": "x" }));
    assert_eq!((row.live_status.as_str(), row.is_new, row.first_seen_at.as_deref()), ("open", true, Some(T1)));
    // 粗评分四列随行落盘（AC-02-4：分数 / 理由 / 置信度 / 等级）
    assert_eq!((row.coarse_score, row.coarse_confidence.as_deref(), row.fit_level.as_deref()), (Some(5.0), Some("low"), Some("优先查看")));
    assert_eq!(row.coarse_reasons["reasons"][0], "命中方向关键词 Rust、Tokio");
    assert_eq!(row.coarse_reasons["matched_terms"], json!(["Rust", "Tokio"]));

    // 再次采集：同一 boss_job_id 更新而不新增，first_seen_at 不变
    let stats = st
        .db
        .with_conn(move |c| JobRepo::upsert_batch(c, project_id, &[new_job("a", 150)], T2))
        .await
        .expect("upsert again");
    assert_eq!(stats, UpsertStats { inserted: 0, updated: 1 });
    let (row, count, overview) = st
        .db
        .with_conn(move |c| {
            Ok((
                JobRepo::get_by_boss_id(c, project_id, "a")?.unwrap(),
                JobRepo::count(c, project_id)?,
                ProjectRepo::overview_stats(c, project_id)?,
            ))
        })
        .await
        .expect("read back");
    assert_eq!((count, overview.jobs), (2, 2));
    assert_eq!(overview.last_crawled_at.as_deref(), Some(T2));
    assert_eq!((row.description.chars().count(), row.first_seen_at.as_deref(), row.last_seen_at.as_deref()), (150, Some(T1), Some(T2)));

    // 重新打开同一磁盘库（WAL 已落盘）仍能读到
    let reopened = Db::open(&st.paths.db).expect("reopen");
    let row = reopened
        .with_conn_blocking(|c| JobRepo::get_by_boss_id(c, project_id, "a"))
        .expect("read reopened")
        .expect("row a");
    assert_eq!((row.encrypt_job_id.as_deref(), row.title.as_str()), (Some("e-a"), "Rust 开发工程师"));
    assert_eq!((row.coarse_score, row.fit_level.as_deref()), (Some(5.0), Some("优先查看")));

    // 删方向级联清空岗位
    st.db
        .with_conn(move |c| ProjectRepo::delete(c, project_id))
        .await
        .expect("delete project");
    let remaining = st
        .db
        .with_conn(move |c| {
            let mut stmt = c.prepare("SELECT COUNT(*) FROM jobs")?;
            stmt.query_row([], |r| r.get::<_, i64>(0))
        })
        .await
        .expect("count");
    assert_eq!(remaining, 0);
}
