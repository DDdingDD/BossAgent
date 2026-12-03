//! 岗位查询 REST（PRD F-02-06 / AC-06-2 的 REST 侧）：缺省排序 · 每个筛选维度 · 排序 + 游标分页（含空键尾段）·
//! 详情清零 `is_new` · 关联 · 400 / 404。MCP `search_jobs` 的对照断言在 `mcp_jobs.rs`。

mod common;

use std::collections::BTreeMap;

use axum::http::{Method, StatusCode};
use bossagent_backend::jobs::config::CollectionConfig;
use bossagent_backend::jobs::normalize::{normalize, NewJob};
use bossagent_backend::scoring::coarse::{FIT_LOW, FIT_PRIORITY, FIT_WORTH};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::jobs::JobRepo;
use bossagent_backend::tasks::sidecar::{Brand, Hr, JobItem, LiveStatus};
use bossagent_backend::util::iso_at;
use bossagent_backend::zhipin::cookies::parse_iso;
use common::mcp::{create_project_via_rest, rest, spawn_server, Server};
use serde_json::{json, Value};

/// 一条岗位的「剧本」：合法 `JobItem` 经 [`normalize`]（方向关键词 Rust）后按需覆写粗评分。
#[derive(Clone, Copy)]
struct Spec {
    id: &'static str,
    title: &'static str,
    company: &'static str,
    city: &'static str,
    salary: &'static str,
    exp: &'static str,
    edu: &'static str,
    skills: &'static [&'static str],
    live: LiveStatus,
    /// 粗评分分数（等级按分数折算）；每条都显式给值，不依赖 [`normalize`] 的打分结果。
    score: f64,
    desc_len: usize,
}

impl Spec {
    const fn new(id: &'static str, title: &'static str, company: &'static str) -> Self {
        Self { id, title, company, city: "上海", salary: "15-25K·14薪", exp: "3-5年", edu: "本科", skills: &["Rust"], live: LiveStatus::Open, score: 0.0, desc_len: 120 }
    }

    fn build(&self) -> NewJob {
        let item = JobItem {
            boss_job_id: self.id.into(),
            encrypt_job_id: format!("e-{}", self.id),
            title: self.title.into(),
            company: self.company.into(),
            city: self.city.into(),
            district: "浦东新区".into(),
            salary: self.salary.into(),
            exp: self.exp.into(),
            edu: self.edu.into(),
            desc: "岗".repeat(self.desc_len),
            url: format!("https://www.zhipin.com/job_detail/e-{}.html", self.id),
            security_id: format!("s-{}", self.id),
            skills: self.skills.iter().map(|s| s.to_string()).collect(),
            welfare: vec!["五险一金".into(), "弹性办公".into()],
            brand: Brand { industry: "互联网".into(), scale: "100-499人".into(), stage: "不需要融资".into() },
            hr: Hr { name: "王女士".into(), title: "HR".into() },
            live_status: self.live,
            raw: json!({ "encryptJobId": self.id }),
        };
        let cfg = CollectionConfig { keywords: vec!["Rust".into()], ..Default::default() };
        let mut job = normalize(&item, &cfg, None).unwrap();
        job.coarse.score = self.score;
        job.coarse.fit_level = if self.score >= 3.8 { FIT_PRIORITY } else if self.score >= 2.8 { FIT_WORTH } else { FIT_LOW };
        job
    }
}

/// 六条岗位：三天入库（`first_seen_at` 各不相同），城市 / 薪资 / 经验 / 学历 / 状态 / 评分各不相同；j3 面议。
const DATASET_SPECS: [Spec; 6] = [
    Spec { skills: &["Rust", "Tokio"], score: 4.6, ..Spec::new("j1", "Rust 开发工程师", "字节跳动") },
    Spec { id: "j2", title: "Go 开发", company: "某金融公司", city: "北京", salary: "30-40K", exp: "5-10年", edu: "硕士", skills: &["Go", "MySQL"], live: LiveStatus::Closed, score: 3.2, ..Spec::new("", "", "") },
    Spec { id: "j3", title: "Rust 实习生", company: "某创业公司", salary: "面议", exp: "在校生", edu: "不限", skills: &["Rust"], live: LiveStatus::Unknown, score: 2.0, ..Spec::new("", "", "") },
    Spec { id: "j4", title: "Java 后端", company: "阿里巴巴", city: "杭州", salary: "20-35K·16薪", skills: &["Java", "Spring"], score: 3.9, ..Spec::new("", "", "") },
    Spec { id: "j5", title: "Rust 高级工程师", company: "某科技公司", salary: "40-60K", exp: "5-10年", edu: "硕士", skills: &["Rust", "Kubernetes"], score: 4.1, ..Spec::new("", "", "") },
    Spec { id: "j6", title: "Python 开发", company: "某数据公司", city: "深圳", salary: "10-20K", exp: "1-3年", edu: "大专", skills: &["Python", "Pandas"], score: 2.5, ..Spec::new("", "", "") },
];
const DAYS: [&str; 6] = ["2026-01-01", "2026-01-01", "2026-01-01", "2026-01-02", "2026-01-02", "2026-01-03"];

/// 与生产同形的时间戳：本地偏移 RFC 3339。
fn ts(day: &str) -> String {
    iso_at(parse_iso(day).unwrap())
}

/// 逐条入库（各自 `first_seen_at`），返回 `boss_job_id → 行 id`。
async fn seed(state: &AppState, project_id: i64) -> BTreeMap<&'static str, i64> {
    for (spec, day) in DATASET_SPECS.iter().zip(DAYS) {
        let (job, now) = (spec.build(), ts(day));
        state.db.with_conn(move |c| JobRepo::upsert_batch(c, project_id, &[job], &now)).await.expect("upsert");
    }
    let ids: Vec<&'static str> = DATASET_SPECS.iter().map(|s| s.id).collect();
    state
        .db
        .with_conn(move |c| {
            ids.iter()
                .map(|id| Ok(((*id).to_owned(), JobRepo::get_by_boss_id(c, project_id, id)?.expect("seeded row").id)))
                .collect::<rusqlite::Result<BTreeMap<String, i64>>>()
        })
        .await
        .expect("ids")
        .into_iter()
        .map(|(k, v)| (DATASET_SPECS.iter().find(|s| s.id == k).unwrap().id, v))
        .collect()
}

async fn setup() -> (Server, i64, BTreeMap<&'static str, i64>) {
    let st = spawn_server().await;
    let project_id = create_project_via_rest(&st.state, "后端").await["id"].as_i64().unwrap();
    let ids = seed(&st.state, project_id).await;
    (st, project_id, ids)
}

async fn get(state: &AppState, uri: &str) -> Value {
    let (status, body) = rest(state, Method::GET, uri, None).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body["data"].clone()
}

/// `boss_job_id` 列表（按返回顺序）。
fn names(data: &Value, ids: &BTreeMap<&'static str, i64>) -> Vec<&'static str> {
    data["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| *ids.iter().find(|(_, id)| **id == c["id"].as_i64().unwrap()).unwrap().0)
        .collect()
}

async fn hits(state: &AppState, uri: &str, ids: &BTreeMap<&'static str, i64>) -> (i64, Vec<&'static str>) {
    let data = get(state, uri).await;
    (data["total"].as_i64().unwrap(), names(&data, ids))
}

#[tokio::test]
async fn default_list_is_latest_first_with_cards_and_total() {
    let (st, project_id, ids) = setup().await;
    let data = get(&st.state, "/api/jobs").await;
    assert_eq!(data["total"], 6);
    // 最新发现优先；同一天按 id 倒序
    assert_eq!(names(&data, &ids), ["j6", "j5", "j4", "j3", "j2", "j1"]);
    assert!(data["next_cursor"].is_null());

    let card = &data["items"][0];
    assert_eq!((card["id"].as_i64(), card["project_id"].as_i64()), (Some(ids["j6"]), Some(project_id)));
    assert_eq!((card["boss_job_id"].as_str(), card["encrypt_job_id"].as_str()), (Some("j6"), Some("e-j6")));
    assert_eq!(card["title"], "Python 开发");
    assert_eq!((card["company"].as_str(), card["city"].as_str(), card["district"].as_str()), (Some("某数据公司"), Some("深圳"), Some("浦东新区")));
    assert_eq!((card["salary_text"].as_str(), card["salary_avg"].as_f64(), card["salary_tier"].as_str()), (Some("10-20K"), Some(15.0), Some("15-30K")));
    assert_eq!((card["experience"].as_str(), card["degree"].as_str()), (Some("1-3年"), Some("大专")));
    assert_eq!(card["skills"], json!(["Python", "Pandas"]));
    assert_eq!(card["brand"]["industry"], "互联网");
    assert_eq!(card["hr"]["name"], "王女士");
    assert_eq!(card["url"], "https://www.zhipin.com/job_detail/e-j6.html");
    assert_eq!(card["security_id"], "s-j6");
    // 粗评分四项随卡片返回（AC-02-4）
    assert_eq!((card["coarse_score"].as_f64(), card["fit_level"].as_str(), card["coarse_confidence"].as_str()), (Some(2.5), Some(FIT_LOW), Some("low")));
    assert!(card["coarse_reasons"]["reasons"].is_array());
    assert_eq!((card["live_status"].as_str(), card["is_new"].as_bool()), (Some("open"), Some(true)));
    assert!(card["first_seen_at"].as_str().unwrap().starts_with("2026-01-03T00:00:00"));
    assert_eq!(card["similarity_key"].as_str().unwrap().len(), 64);
    // 列表项不带 JD 与福利
    assert!(card.get("description").is_none() && card.get("welfare").is_none());
    // 面议岗位的薪资字段为 null
    let j3 = &data["items"][3];
    assert_eq!(j3["boss_job_id"], "j3");
    assert_eq!((j3["salary_avg"].as_f64(), j3["salary_text"].as_str(), j3["live_status"].as_str()), (None, Some("面议"), Some("unknown")));

    // limit 缺省 50 · 上限 200
    let data = get(&st.state, "/api/jobs?limit=1").await;
    assert_eq!((data["items"].as_array().unwrap().len(), data["total"].as_i64()), (1, Some(6)));
    assert!(data["next_cursor"].is_string());
    let data = get(&st.state, "/api/jobs?limit=200").await;
    assert_eq!(data["items"].as_array().unwrap().len(), 6);
    let (status, body) = rest(&st.state, Method::GET, "/api/jobs?limit=201", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn filters_narrow_by_every_dimension() {
    let (st, project_id, ids) = setup().await;
    let s = &st.state;
    // 关键词：标题 / 公司 / 技能（ASCII 不区分大小写）
    assert_eq!(hits(s, "/api/jobs?keyword=Rust", &ids).await, (3, vec!["j5", "j3", "j1"]));
    assert_eq!(hits(s, "/api/jobs?keyword=阿里", &ids).await, (1, vec!["j4"]));
    assert_eq!(hits(s, "/api/jobs?keyword=mysql", &ids).await, (1, vec!["j2"]));
    assert_eq!(hits(s, "/api/jobs?keyword=Tokio", &ids).await, (1, vec!["j1"]));
    assert_eq!(hits(s, "/api/jobs?keyword=%25", &ids).await, (0, vec![])); // 通配符已转义
    // 城市 / 薪资（K，月薪 × 薪数 / 12；面议不参与区间）
    assert_eq!(hits(s, "/api/jobs?city=上海", &ids).await, (3, vec!["j5", "j3", "j1"]));
    assert_eq!(hits(s, "/api/jobs?city=上海北", &ids).await, (0, vec![]));
    assert_eq!(hits(s, "/api/jobs?salary_min=20", &ids).await, (4, vec!["j5", "j4", "j2", "j1"]));
    assert_eq!(hits(s, "/api/jobs?salary_max=16", &ids).await, (1, vec!["j6"]));
    assert_eq!(hits(s, "/api/jobs?salary_min=15&salary_max=30", &ids).await, (2, vec!["j6", "j1"]));
    assert_eq!(hits(s, "/api/jobs?salary_min_k=15&salary_max_k=30", &ids).await, (2, vec!["j6", "j1"]));
    // 经验精确标签 / 学历最低级别（「不限」的岗位总是满足）
    assert_eq!(hits(s, "/api/jobs?experience=3-5%E5%B9%B4", &ids).await, (2, vec!["j4", "j1"]));
    assert_eq!(hits(s, "/api/jobs?experience=5-10%E5%B9%B4", &ids).await, (2, vec!["j5", "j2"]));
    assert_eq!(hits(s, "/api/jobs?degree=%E6%9C%AC%E7%A7%91", &ids).await, (5, vec!["j5", "j4", "j3", "j2", "j1"]));
    assert_eq!(hits(s, "/api/jobs?degree=%E7%A1%95%E5%A3%AB", &ids).await, (3, vec!["j5", "j3", "j2"]));
    assert_eq!(hits(s, "/api/jobs?degree=%E5%8D%9A%E5%A3%AB", &ids).await, (1, vec!["j3"]));
    assert_eq!(hits(s, "/api/jobs?degree=%E5%A4%A7%E4%B8%93", &ids).await, (6, vec!["j6", "j5", "j4", "j3", "j2", "j1"]));
    assert_eq!(hits(s, "/api/jobs?degree=4", &ids).await, (3, vec!["j5", "j3", "j2"]));
    // 评分下限（无评分不参与）/ 在线状态 / 新岗位
    assert_eq!(hits(s, "/api/jobs?score_min=4", &ids).await, (2, vec!["j5", "j1"]));
    assert_eq!(hits(s, "/api/jobs?score_min=3", &ids).await, (4, vec!["j5", "j4", "j2", "j1"]));
    assert_eq!(hits(s, "/api/jobs?live_status=closed", &ids).await, (1, vec!["j2"]));
    assert_eq!(hits(s, "/api/jobs?live_status=unknown", &ids).await, (1, vec!["j3"]));
    assert_eq!(hits(s, "/api/jobs?is_new=1", &ids).await, (6, vec!["j6", "j5", "j4", "j3", "j2", "j1"]));
    // 「昨天新增」：按 first_seen_at 闭区间比较（日期 = 本地零点；日期时间 / 带偏移均可）
    assert_eq!(hits(s, "/api/jobs?first_seen_after=2026-01-02", &ids).await, (3, vec!["j6", "j5", "j4"]));
    assert_eq!(hits(s, "/api/jobs?first_seen_before=2026-01-02", &ids).await, (5, vec!["j5", "j4", "j3", "j2", "j1"]));
    assert_eq!(hits(s, "/api/jobs?first_seen_after=2026-01-02T08:00:00%2B08:00", &ids).await, (1, vec!["j6"]));
    // 2026-01-01T12:00Z = 本地 20:00，排除第一天零点入库的三条；上限同理排除第三天
    assert_eq!(hits(s, "/api/jobs?first_seen_after=2026-01-01T12:00:00Z&first_seen_before=2026-01-02T12:00:00Z", &ids).await, (2, vec!["j5", "j4"]));
    // 组合条件取交集
    assert_eq!(hits(s, "/api/jobs?city=上海&keyword=Rust&salary_min=20", &ids).await, (2, vec!["j5", "j1"]));
    // 候选人：M1 只读 candidates 表，没有记录就是空
    assert_eq!(hits(s, "/api/jobs?candidates_only=1", &ids).await, (0, vec![]));
    let j2 = ids["j2"];
    st.state
        .db
        .with_conn(move |c| {
            c.execute("INSERT INTO candidates (project_id, job_id, status, note, created_at, updated_at) VALUES (?1, ?2, 'contacted', '已沟通', '2026-01-05T00:00:00Z', '2026-01-05T00:00:00Z')", [project_id, j2])
        })
        .await
        .unwrap();
    assert_eq!(hits(s, "/api/jobs?candidates_only=1", &ids).await, (1, vec!["j2"]));
    assert_eq!(hits(s, "/api/jobs?candidates_only=true&degree=3", &ids).await, (1, vec!["j2"]));
    // 方向隔离：另一个方向看不到这些岗位
    let other = create_project_via_rest(&st.state, "前端").await["id"].as_i64().unwrap();
    assert_eq!(hits(s, &format!("/api/jobs?project_id={other}"), &ids).await, (0, vec![]));
    // 不存在的方向 404；非法值 400
    let (status, _) = rest(s, Method::GET, "/api/jobs?project_id=999", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for bad in ["/api/jobs?limit=0", "/api/jobs?salary_min=abc", "/api/jobs?salary_min=5&salary_max=3", "/api/jobs?sort=bogus", "/api/jobs?degree=%E5%B0%8F%E5%AD%A6", "/api/jobs?live_status=open!", "/api/jobs?first_seen_after=yesterday", "/api/jobs?project_id=abc", "/api/jobs?cursor=abc"] {
        let (status, body) = rest(s, Method::GET, bad, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
        assert_eq!(body["code"], "VALIDATION", "{bad}");
    }
}

#[tokio::test]
async fn sort_and_cursor_pagination_walk_every_row_once() {
    let (st, _project_id, ids) = setup().await;
    let s = &st.state;
    // 把 j3 / j6 的评分清掉（旧行或未评分），凑出两个「空键」行验证尾段
    let (j3, j6) = (ids["j3"], ids["j6"]);
    st.state.db.with_conn(move |c| c.execute("UPDATE jobs SET coarse_score = NULL WHERE id IN (?1, ?2)", [j3, j6])).await.unwrap();

    /// 用游标翻完所有页，返回 (每页行, 页数, 最后一页的 next_cursor)。
    async fn walk(s: &AppState, base: &str, ids: &BTreeMap<&'static str, i64>) -> (Vec<Vec<&'static str>>, Vec<Option<String>>) {
        let mut pages = Vec::new();
        let mut cursors = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let uri = match &cursor {
                Some(c) => format!("{base}&cursor={}", urlencode(c)),
                None => base.to_owned(),
            };
            let data = get(s, &uri).await;
            assert_eq!(data["total"], 6, "total 与分页无关：{uri}");
            pages.push(names(&data, ids));
            cursor = data["next_cursor"].as_str().map(str::to_owned);
            cursors.push(cursor.clone());
            if cursor.is_none() || pages.len() > 10 {
                break;
            }
        }
        (pages, cursors)
    }

    // 评分降序：空键（无评分）排最后，尾段按 id 倒序；limit=1 翻 6 页
    let (pages, cursors) = walk(s, "/api/jobs?sort=score&limit=1", &ids).await;
    assert_eq!(pages, vec![vec!["j1"], vec!["j5"], vec!["j4"], vec!["j2"], vec!["j6"], vec!["j3"]]);
    assert_eq!(cursors[3], Some(format!("score|3.2|{}", ids["j2"])));
    assert_eq!(cursors[4], Some(format!("score||{}", ids["j6"])), "空键行游标不带键");
    assert_eq!(cursors[5], None);
    // limit=2：三页
    let (pages, cursors) = walk(s, "/api/jobs?sort=score&limit=2", &ids).await;
    assert_eq!(pages, vec![vec!["j1", "j5"], vec!["j4", "j2"], vec!["j6", "j3"]]);
    assert_eq!(cursors[0], Some(format!("score|4.1|{}", ids["j5"])));
    assert_eq!(cursors[2], None);
    // 薪资降序（j4 的 16 薪折算后高于 j2）：面议（空键）最后；limit=4 翻两页
    let (pages, cursors) = walk(s, "/api/jobs?sort=salary&limit=4", &ids).await;
    assert_eq!(pages, vec![vec!["j5", "j4", "j2", "j1"], vec!["j6", "j3"]]);
    assert_eq!(cursors[0], Some(format!("salary|23.3|{}", ids["j1"])));
    // 最新优先：同一天按 id 倒序
    let (pages, _) = walk(s, "/api/jobs?sort=latest&limit=4", &ids).await;
    assert_eq!(pages, vec![vec!["j6", "j5", "j4", "j3"], vec!["j2", "j1"]]);
    // 游标与排序不匹配 / 畸形游标 → 400
    for bad in ["/api/jobs?sort=latest&cursor=score%7C4.1%7C1", "/api/jobs?cursor=score%7C4.1%7C1", "/api/jobs?cursor=score%7Cx%7C1", "/api/jobs?cursor=score%7C4.1%7C0"] {
        let (status, body) = rest(s, Method::GET, bad, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
}

/// 游标含 `|` 与 `+`，需按查询串转义。
fn urlencode(s: &str) -> String {
    s.replace('%', "%25").replace('|', "%7C").replace('+', "%2B")
}

#[tokio::test]
async fn detail_clears_is_new_and_related_and_404s() {
    let (st, _project_id, ids) = setup().await;
    let s = &st.state;
    let j1 = ids["j1"];

    // 详情：卡片字段 + JD + 福利 + 关联；查看后 is_new 清零
    let detail = get(s, &format!("/api/jobs/{j1}")).await;
    assert_eq!(detail["title"], "Rust 开发工程师");
    assert_eq!(detail["description"].as_str().unwrap().chars().count(), 120);
    assert_eq!(detail["welfare"], json!(["五险一金", "弹性办公"]));
    assert_eq!(detail["related"], json!({ "candidate": null, "resumes": [], "interviews": [], "conversation": null }));
    assert_eq!(detail["is_new"], false);
    assert_eq!((detail["coarse_score"].as_f64(), detail["fit_level"].as_str()), (Some(4.6), Some(FIT_PRIORITY)));
    let fresh = get(s, "/api/jobs?is_new=1").await;
    assert_eq!((fresh["total"].as_i64(), names(&fresh, &ids)), (Some(5), vec!["j6", "j5", "j4", "j3", "j2"]));
    // 再看一次仍是 200 且不变
    assert_eq!(get(s, &format!("/api/jobs/{j1}")).await["is_new"], false);

    // 关联端点不改动 is_new
    let related = get(s, &format!("/api/jobs/{}/related", ids["j4"])).await;
    assert_eq!(related, json!({ "candidate": null, "resumes": [], "interviews": [], "conversation": null }));
    let fresh = get(s, "/api/jobs?is_new=1").await;
    assert!(names(&fresh, &ids).contains(&"j4"));

    // 候选人表有记录时给出摘要
    let j2 = ids["j2"];
    let project_id = st.state.current_project_id().await.unwrap().unwrap();
    st.state
        .db
        .with_conn(move |c| {
            c.execute("INSERT INTO candidates (project_id, job_id, status, note, created_at, updated_at) VALUES (?1, ?2, 'new', '待跟进', '2026-01-05T00:00:00Z', '2026-01-06T00:00:00Z')", [project_id, j2])
        })
        .await
        .unwrap();
    let related = get(s, &format!("/api/jobs/{j2}/related")).await;
    assert_eq!(related["candidate"], json!({ "status": "new", "note": "待跟进", "created_at": "2026-01-05T00:00:00Z", "updated_at": "2026-01-06T00:00:00Z" }));
    assert_eq!(get(s, &format!("/api/jobs/{j2}")).await["related"]["candidate"]["status"], "new");

    // 404：不存在 / 不属于指定方向；400：id 非法
    let other = create_project_via_rest(&st.state, "前端").await["id"].as_i64().unwrap();
    for uri in ["/api/jobs/99999", &format!("/api/jobs/{j1}?project_id={other}"), &format!("/api/jobs/{j1}/related?project_id={other}")] {
        let (status, body) = rest(s, Method::GET, uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {body}");
        assert_eq!(body["code"], "NOT_FOUND");
    }
    for uri in ["/api/jobs/0", "/api/jobs/abc", "/api/jobs/-1/related"] {
        let (status, _) = rest(s, Method::GET, uri, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
    }
    // 指定方向时详情对该方向可见
    let detail = get(s, &format!("/api/jobs/{j1}?project_id={project_id}")).await;
    assert_eq!(detail["id"], j1);
}

#[tokio::test]
async fn no_current_project_is_404() {
    let st = spawn_server().await;
    for uri in ["/api/jobs", "/api/jobs/1"] {
        let (status, body) = rest(&st.state, Method::GET, uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {body}");
    }
}
