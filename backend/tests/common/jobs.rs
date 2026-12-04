//! 岗位库测试数据集（`jobs_query.rs` 的 REST 侧与 `mcp_jobs.rs` 的 MCP 侧共用同一份数据）：
//! 六条合法 `JobItem` 经真实 [`normalize`] 入库、粗评分按剧本覆写；`pct` 为查询串转义小工具。
#![allow(dead_code)]

use std::collections::BTreeMap;

use bossagent_backend::jobs::config::CollectionConfig;
use bossagent_backend::jobs::normalize::{normalize, NewJob};
use bossagent_backend::scoring::coarse::{FIT_LOW, FIT_PRIORITY, FIT_WORTH};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::jobs::JobRepo;
use bossagent_backend::tasks::sidecar::{Brand, Hr, JobItem, LiveStatus};
use bossagent_backend::util::iso_at;
use bossagent_backend::zhipin::cookies::parse_iso;
use serde_json::{json, Value};

/// 一条岗位的「剧本」：合法 `JobItem` 经 [`normalize`]（方向关键词 Rust）后按需覆写粗评分。
#[derive(Clone, Copy)]
pub struct Spec {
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
    pub const fn new(id: &'static str, title: &'static str, company: &'static str) -> Self {
        Self { id, title, company, city: "上海", salary: "15-25K·14薪", exp: "3-5年", edu: "本科", skills: &["Rust"], live: LiveStatus::Open, score: 0.0, desc_len: 120 }
    }

    pub fn build(&self) -> NewJob {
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
/// 评分降序 j1 > j5 > j4 > j2 > j6 > j3；最新优先 j6 > j5 > j4 > j3 > j2 > j1。
pub const DATASET_SPECS: [Spec; 6] = [
    Spec { skills: &["Rust", "Tokio"], score: 4.6, ..Spec::new("j1", "Rust 开发工程师", "字节跳动") },
    Spec { id: "j2", title: "Go 开发", company: "某金融公司", city: "北京", salary: "30-40K", exp: "5-10年", edu: "硕士", skills: &["Go", "MySQL"], live: LiveStatus::Closed, score: 3.2, ..Spec::new("", "", "") },
    Spec { id: "j3", title: "Rust 实习生", company: "某创业公司", salary: "面议", exp: "在校生", edu: "不限", skills: &["Rust"], live: LiveStatus::Unknown, score: 2.0, ..Spec::new("", "", "") },
    Spec { id: "j4", title: "Java 后端", company: "阿里巴巴", city: "杭州", salary: "20-35K·16薪", skills: &["Java", "Spring"], score: 3.9, ..Spec::new("", "", "") },
    Spec { id: "j5", title: "Rust 高级工程师", company: "某科技公司", salary: "40-60K", exp: "5-10年", edu: "硕士", skills: &["Rust", "Kubernetes"], score: 4.1, ..Spec::new("", "", "") },
    Spec { id: "j6", title: "Python 开发", company: "某数据公司", city: "深圳", salary: "10-20K", exp: "1-3年", edu: "大专", skills: &["Python", "Pandas"], score: 2.5, ..Spec::new("", "", "") },
];
pub const DAYS: [&str; 6] = ["2026-01-01", "2026-01-01", "2026-01-01", "2026-01-02", "2026-01-02", "2026-01-03"];

/// 与生产同形的时间戳：本地偏移 RFC 3339。
pub fn ts(day: &str) -> String {
    iso_at(parse_iso(day).unwrap())
}

/// 逐条入库（各自 `first_seen_at`），返回 `boss_job_id → 行 id`。
pub async fn seed(state: &AppState, project_id: i64) -> BTreeMap<&'static str, i64> {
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

/// `boss_job_id` 列表（按返回顺序）。
pub fn names(data: &Value, ids: &BTreeMap<&'static str, i64>) -> Vec<&'static str> {
    data["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| *ids.iter().find(|(_, id)| **id == c["id"].as_i64().unwrap()).unwrap().0)
        .collect()
}

/// 查询串转义：保留 `A-Z a-z 0-9 - _ . ~`，其余字节按 UTF-8 百分号编码（中文、`|`、`+`、`:` 等）。
pub fn pct(s: &str) -> String {
    s.bytes().fold(String::with_capacity(s.len()), |mut out, b| {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
        out
    })
}

/// sidecar `jobs_batch.items` 的 wire 格式岗位条目（与 `worker.py` 一致：两个 id 都取 `encryptJobId`）；
/// `desc` 为 `desc_len` 个字，`0` = 已入库岗位只带列表字段（FAST 路径）的条目。
pub fn item_json(id: &str, title: &str, company: &str, desc_len: usize) -> Value {
    json!({
        "boss_job_id": id,
        "encrypt_job_id": id,
        "title": title,
        "company": company,
        "city": "上海",
        "district": "浦东新区",
        "salary": "15-25K·14薪",
        "exp": "3-5年",
        "edu": "本科",
        "desc": "岗".repeat(desc_len),
        "url": format!("https://www.zhipin.com/job_detail/{id}.html"),
        "security_id": format!("s-{id}"),
        "skills": ["Rust"],
        "welfare": ["五险一金"],
        "brand": { "industry": "互联网", "scale": "100-499人", "stage": "不需要融资" },
        "hr": { "name": "王女士", "title": "HR" },
        "live_status": "open",
        "raw": { "encryptJobId": id },
    })
}
