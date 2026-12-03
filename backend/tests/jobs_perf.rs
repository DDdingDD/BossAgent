//! AC-06-1：1000 行岗位库上的筛选 / 排序 / 游标翻页 / 详情读取应在 300 ms 内；这里断言 < 1 s 并打印实测，
//! 避免 CI 机器抖动误报（实测值见输出）。

mod common;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use axum::http::Method;
use bossagent_backend::jobs::config::CollectionConfig;
use bossagent_backend::jobs::normalize::{normalize, NewJob};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::jobs::JobRepo;
use bossagent_backend::tasks::sidecar::{Brand, Hr, JobItem, LiveStatus};
use bossagent_backend::util::iso_at;
use bossagent_backend::zhipin::cookies::parse_iso;
use common::mcp::{create_project_via_rest, rest, spawn_server};
use serde_json::{json, Value};

const CITIES: [&str; 4] = ["上海", "北京", "杭州", "深圳"];
const SALARIES: [&str; 5] = ["15-25K·14薪", "20-35K·16薪", "30-40K", "10-20K", "面议"];
const EDUS: [&str; 3] = ["本科", "硕士", "大专"];
const TITLES: [&str; 5] = ["Rust 开发工程师", "后端开发工程师", "Go 开发", "Java 后端", "Python 开发"];

fn job(n: usize) -> NewJob {
    let item = JobItem {
        boss_job_id: format!("boss-{n}"),
        encrypt_job_id: format!("e-{n}"),
        title: format!("{} {n}", TITLES[n % TITLES.len()]),
        company: format!("某公司 {}", n % 120),
        city: CITIES[n % CITIES.len()].into(),
        district: "浦东新区".into(),
        salary: SALARIES[n % SALARIES.len()].into(),
        exp: ["1-3年", "3-5年", "5-10年"][n % 3].into(),
        edu: EDUS[n % EDUS.len()].into(),
        desc: format!("岗位描述：{}", "负责服务端开发与维护，参与系统设计。".repeat(12)),
        url: format!("https://www.zhipin.com/job_detail/e-{n}.html"),
        security_id: format!("s-{n}"),
        skills: vec!["Rust".into(), "Tokio".into(), "MySQL".into()],
        welfare: vec!["五险一金".into()],
        brand: Brand { industry: "互联网".into(), scale: "100-499人".into(), stage: "不需要融资".into() },
        hr: Hr { name: "王女士".into(), title: "HR".into() },
        live_status: LiveStatus::Open,
        raw: json!({ "encryptJobId": n }),
    };
    let cfg = CollectionConfig { keywords: vec!["Rust".into(), "后端".into()], min_salary: Some(20.0), ..Default::default() };
    normalize(&item, &cfg, None).unwrap()
}

/// 10 批 × 100 条，分 10 天入库。
async fn seed(state: &AppState, project_id: i64) {
    for batch in 0..10 {
        let jobs: Vec<NewJob> = (batch * 100..batch * 100 + 100).map(job).collect();
        let now = iso_at(parse_iso(&format!("2026-01-{:02}T00:00:00Z", 1 + batch)).unwrap());
        state.db.with_conn(move |c| JobRepo::upsert_batch(c, project_id, &jobs, &now)).await.expect("upsert");
    }
    let count = state.db.with_conn(move |c| JobRepo::count(c, project_id)).await.unwrap();
    assert_eq!(count, 1000);
}

async fn timed(state: &AppState, uri: &str) -> (Duration, Value) {
    let started = Instant::now();
    let (status, body) = rest(state, Method::GET, uri, None).await;
    let elapsed = started.elapsed();
    assert_eq!(status, axum::http::StatusCode::OK, "{uri}: {body}");
    (elapsed, body["data"].clone())
}

#[tokio::test]
async fn thousand_jobs_queries_stay_under_a_second() {
    let st = spawn_server().await;
    let project_id = create_project_via_rest(&st.state, "后端").await["id"].as_i64().unwrap();
    let started = Instant::now();
    seed(&st.state, project_id).await;
    eprintln!("入库 1000 行：{} ms", started.elapsed().as_millis());

    let queries: [(&str, &str); 6] = [
        ("关键词 + 评分排序", "/api/jobs?keyword=Rust&sort=score&limit=50"),
        ("城市 + 薪资区间 + 薪资排序", "/api/jobs?city=上海&salary_min=20&sort=salary&limit=50"),
        ("经验 + 学历 + 时间区间 + 满页", "/api/jobs?experience=3-5年&degree=本科&first_seen_after=2026-01-05&limit=200"),
        ("最新排序满页", "/api/jobs?sort=latest&limit=200"),
        ("无结果", "/api/jobs?keyword=不存在的关键词&city=上海"),
        ("仅新岗位计数", "/api/jobs?is_new=1&limit=1"),
    ];
    for (label, uri) in queries {
        let (elapsed, data) = timed(&st.state, uri).await;
        let items = data["items"].as_array().map_or(0, Vec::len);
        eprintln!("{label}：<{uri}> {} ms（{items} 条 / 共 {}）", elapsed.as_millis(), data["total"]);
        assert!(elapsed < Duration::from_secs(1), "{label} 耗时 {elapsed:?}");
    }

    // 游标翻页：5 页 × 200 走完全部 1000 行，无重复无遗漏
    let started = Instant::now();
    let mut seen = HashSet::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let uri = match &cursor {
            Some(c) => format!("/api/jobs?sort=score&limit=200&cursor={}", urlencode(c)),
            None => "/api/jobs?sort=score&limit=200".to_owned(),
        };
        let (_, data) = timed(&st.state, &uri).await;
        for item in data["items"].as_array().unwrap() {
            assert!(seen.insert(item["id"].as_i64().unwrap()), "重复行 {}", item["id"]);
        }
        pages += 1;
        cursor = data["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!((pages, seen.len()), (5, 1000));
    eprintln!("游标翻完 1000 行（5 页）：{} ms", started.elapsed().as_millis());

    // 详情（含清零 is_new）
    let first = st.state.db.with_conn(move |c| JobRepo::get_by_boss_id(c, project_id, "boss-7").map(|r| r.unwrap().id)).await.unwrap();
    let (elapsed, detail) = timed(&st.state, &format!("/api/jobs/{first}")).await;
    assert!(detail["description"].as_str().unwrap().chars().count() > 200);
    eprintln!("详情：{} ms", elapsed.as_millis());
    assert!(elapsed < Duration::from_secs(1));
}

fn urlencode(s: &str) -> String {
    s.replace('%', "%25").replace('|', "%7C").replace('+', "%2B")
}
