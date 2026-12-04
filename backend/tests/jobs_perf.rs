//! AC-06-1：岗位库上的筛选 / 排序 / 游标翻页 / 详情读取应在 300 ms 内；这里断言 < 1 s 并打印实测，
//! 避免 CI 机器抖动误报（实测值见输出）。1000 行是 M1 的验收规模；5000 行基准（M1 顺延）另加
//! 「确认档案后全库重评 < 10 s 且全部行置信度为 high」（ARCH §14.2）。

mod common;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use bossagent_backend::jobs::config::CollectionConfig;
use bossagent_backend::jobs::normalize::{normalize, NewJob};
use bossagent_backend::profile::rescore::RescoreOutcome;
use bossagent_backend::scoring::coarse::CONFIDENCE_HIGH;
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

/// 入库评分用的方向配置；重评基准里也写进方向配置，保证两条路径的输入一致。
const KEYWORDS: [&str; 2] = ["Rust", "后端"];
const MIN_SALARY_K: f64 = 20.0;

/// 6 条代表性查询：关键词 / 组合筛选 + 排序 / 满页 / 空结果 / 计数。
const QUERIES: [(&str, &str); 6] = [
    ("关键词 + 评分排序", "/api/jobs?keyword=Rust&sort=score&limit=50"),
    ("城市 + 薪资区间 + 薪资排序", "/api/jobs?city=上海&salary_min=20&sort=salary&limit=50"),
    ("经验 + 学历 + 时间区间 + 满页", "/api/jobs?experience=3-5年&degree=本科&first_seen_after=2026-01-05&limit=200"),
    ("最新排序满页", "/api/jobs?sort=latest&limit=200"),
    ("无结果", "/api/jobs?keyword=不存在的关键词&city=上海"),
    ("仅新岗位计数", "/api/jobs?is_new=1&limit=1"),
];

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
        // 19 字 × 12 = 228 字：超过置信度 high 所需的描述长度（200 字）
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
    let cfg = CollectionConfig {
        keywords: KEYWORDS.iter().map(|k| (*k).to_owned()).collect(),
        min_salary: Some(MIN_SALARY_K),
        ..Default::default()
    };
    normalize(&item, &cfg, None).unwrap()
}

/// 每 100 条一批入库（无画像评分），批次按天分布（28 天一轮）。
async fn seed(state: &AppState, project_id: i64, rows: usize) {
    for batch in 0..rows / 100 {
        let jobs: Vec<NewJob> = (batch * 100..batch * 100 + 100).map(job).collect();
        let now = iso_at(parse_iso(&format!("2026-01-{:02}T00:00:00Z", 1 + batch % 28)).unwrap());
        state.db.with_conn(move |c| JobRepo::upsert_batch(c, project_id, &jobs, &now)).await.expect("upsert");
    }
    let count = state.db.with_conn(move |c| JobRepo::count(c, project_id)).await.unwrap();
    assert_eq!(count, rows as i64);
}

async fn timed(state: &AppState, uri: &str) -> (Duration, Value) {
    let started = Instant::now();
    let (status, body) = rest(state, Method::GET, uri, None).await;
    let elapsed = started.elapsed();
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    (elapsed, body["data"].clone())
}

async fn run_queries(st: &AppState) {
    for (label, uri) in QUERIES {
        let (elapsed, data) = timed(st, uri).await;
        let items = data["items"].as_array().map_or(0, Vec::len);
        eprintln!("{label}：<{uri}> {} ms（{items} 条 / 共 {}）", elapsed.as_millis(), data["total"]);
        assert!(elapsed < Duration::from_secs(1), "{label} 耗时 {elapsed:?}");
    }
}

/// 按评分排序、每页 200 游标翻完全部行，无重复无遗漏；返回（页数，耗时）。
async fn page_through(st: &AppState, rows: usize) -> (usize, Duration) {
    let started = Instant::now();
    let mut seen = HashSet::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let uri = match &cursor {
            Some(c) => format!("/api/jobs?sort=score&limit=200&cursor={}", urlencode(c)),
            None => "/api/jobs?sort=score&limit=200".to_owned(),
        };
        let (_, data) = timed(st, &uri).await;
        for item in data["items"].as_array().unwrap() {
            assert!(seen.insert(item["id"].as_i64().unwrap()), "重复行 {}", item["id"]);
        }
        pages += 1;
        cursor = data["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), rows);
    (pages, started.elapsed())
}

async fn detail_of(st: &AppState, project_id: i64, boss_job_id: &'static str) -> (Duration, Value) {
    let id = st.db.with_conn(move |c| JobRepo::get_by_boss_id(c, project_id, boss_job_id).map(|r| r.unwrap().id)).await.unwrap();
    timed(st, &format!("/api/jobs/{id}")).await
}

#[tokio::test]
async fn thousand_jobs_queries_stay_under_a_second() {
    let st = spawn_server().await;
    let project_id = create_project_via_rest(&st.state, "后端").await["id"].as_i64().unwrap();
    let started = Instant::now();
    seed(&st.state, project_id, 1000).await;
    eprintln!("入库 1000 行：{} ms", started.elapsed().as_millis());

    run_queries(&st.state).await;

    // 游标翻页：5 页 × 200 走完全部 1000 行
    let (pages, elapsed) = page_through(&st.state, 1000).await;
    assert_eq!(pages, 5);
    eprintln!("游标翻完 1000 行（5 页）：{} ms", elapsed.as_millis());

    // 详情（含清零 is_new）
    let (elapsed, detail) = detail_of(&st.state, project_id, "boss-7").await;
    assert!(detail["description"].as_str().unwrap().chars().count() > 200);
    eprintln!("详情：{} ms", elapsed.as_millis());
    assert!(elapsed < Duration::from_secs(1));
}

/// 5000 行基准（M1 顺延）：同样的 6 条筛选各 < 1 s；确认档案后经调度器全库重评 < 10 s，
/// 且全部行 `coarse_confidence = high`（描述 ≥ 200 字 + 经验 / 学历门槛可判）。
#[tokio::test]
async fn five_thousand_jobs_queries_and_full_rescore_stay_fast() {
    let st = spawn_server().await;
    let project_id = create_project_via_rest(&st.state, "后端").await["id"].as_i64().unwrap();
    // 重评读的是方向的采集配置：与入库评分用的一致
    let (status, body) = rest(
        &st.state,
        Method::PUT,
        &format!("/api/projects/{project_id}/config"),
        Some(&json!({ "keywords": KEYWORDS, "min_salary": MIN_SALARY_K })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let started = Instant::now();
    seed(&st.state, project_id, 5000).await;
    eprintln!("入库 5000 行：{} ms", started.elapsed().as_millis());

    run_queries(&st.state).await;

    let (pages, elapsed) = page_through(&st.state, 5000).await;
    assert_eq!(pages, 25);
    eprintln!("游标翻完 5000 行（25 页）：{} ms", elapsed.as_millis());

    let (elapsed, _) = detail_of(&st.state, project_id, "boss-7").await;
    eprintln!("详情：{} ms", elapsed.as_millis());
    assert!(elapsed < Duration::from_secs(1));

    // 确认档案：技能 + 5 年经历 + 硕士 → 描述长度与门槛都满足，置信度 high
    let mut ids = Vec::new();
    for (kind, label, detail) in [
        ("skill", "Rust", json!({ "category": "语言" })),
        ("experience", "某公司 · 后端", json!({ "company": "某公司", "title": "后端工程师", "start": "2019-07", "end": "2024-06", "points": [] })),
        ("education", "某大学 · 硕士", json!({ "school": "某大学", "degree": "硕士", "major": "计算机" })),
    ] {
        let (status, body) = rest(&st.state, Method::POST, "/api/profile/items", Some(&json!({ "kind": kind, "label": label, "detail": detail }))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        ids.push(body["data"]["id"].as_i64().unwrap());
    }
    let (status, body) = rest(&st.state, Method::POST, "/api/profile/items/confirm", Some(&json!({ "ids": ids }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // 确认已登记去抖重评：立即执行（与去抖窗口到期后同一条路径），休眠中的去抖任务醒来后无事可做
    let started = Instant::now();
    let outcome = st.state.rescore.flush(&st.state).await.unwrap();
    let elapsed = started.elapsed();
    eprintln!("全库重评 5000 行（含画像）：{} ms", elapsed.as_millis());
    assert_eq!(outcome, [(project_id, RescoreOutcome { scored: 5000, changed: 5000, with_profile: true })]);
    assert!(elapsed < Duration::from_secs(10), "重评耗时 {elapsed:?}");

    // 全部行置信度 high；评分排序的首页也照常返回
    let (total, not_high) = st
        .state
        .db
        .with_conn(move |c| {
            let (mut total, mut not_high, mut after_id) = (0usize, 0usize, 0i64);
            loop {
                let rows = JobRepo::list_for_rescore(c, project_id, after_id, 500)?;
                let last = rows.last().map(|r| r.id);
                total += rows.len();
                not_high += rows.iter().filter(|r| r.coarse_confidence.as_deref() != Some(CONFIDENCE_HIGH)).count();
                match last {
                    Some(last) if rows.len() == 500 => after_id = last,
                    _ => break,
                }
            }
            Ok((total, not_high))
        })
        .await
        .unwrap();
    assert_eq!((total, not_high), (5000, 0));
    let (elapsed, data) = timed(&st.state, "/api/jobs?sort=score&limit=50").await;
    eprintln!("重评后评分排序首页：{} ms（首条置信度 {}）", elapsed.as_millis(), data["items"][0]["coarse_confidence"]);
    assert_eq!(data["items"][0]["coarse_confidence"], json!("high"));
}

fn urlencode(s: &str) -> String {
    s.replace('%', "%25").replace('|', "%7C").replace('+', "%2B")
}
