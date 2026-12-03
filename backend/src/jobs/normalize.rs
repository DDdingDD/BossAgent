//! 岗位规范化（BossFlow `crawler/pipeline.py` 移植；ARCH §5.1、§9.6，PRD F-02-06 / F-02-07）。
//!
//! sidecar 的 `jobs_batch.items[]` 是不可信输入（[`JobItem::parse`] 先做 schema / 字节上限校验），这里是入库前的
//! 唯一权威：薪资解析、城市 / 描述清洗、私有字体解码、`similarity_key`、黑名单与完整性校验，产出 [`NewJob`]；
//! 规则粗评分（`scoring::coarse`）在末尾一并算好随行写入。本模块不依赖数据库。

use serde_json::Value;

use super::config::{self, CollectionConfig};
use crate::scoring::coarse::{CoarseInput, CoarseScore, CoarseScorer, ProfileSummary};
use crate::tasks::sidecar::{Brand, Hr, JobItem, LiveStatus};
use crate::util::sha256_hex;

/// 清洗后的 JD 至少多少字才算「详情完整」（PRD F-02-07：仅保存详情完整的岗位）。
pub const MIN_DESCRIPTION_CHARS: usize = 100;

/// `skills` / `welfare` 各自最多保留的条目数与单项字符数。
pub const LIST_LIMITS: (usize, usize) = (50, 40);

/// 日薪折算月薪按每月 22 个工作日。
const WORKDAYS_PER_MONTH: f64 = 22.0;

// ---------------------------------------------------------------------------
// 薪资
// ---------------------------------------------------------------------------

/// 解析后的薪资（单位 K / 月）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SalaryParsed {
    pub min_k: f64,
    pub max_k: f64,
    /// 月均：区间均值 × 月薪数 ÷ 12；日薪按每月 22 个工作日折算。
    pub avg_k: f64,
    /// 年薪月数（`·14薪` → 14；缺省 12）。
    pub months: u32,
    pub kind: SalaryKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SalaryKind {
    /// `15-25K` / `15K-25K` / `15000-25000元/月`
    Monthly,
    /// `200-300元/天`
    Daily,
}

/// 解析 BOSS 薪资文案：`15-25K·14薪` → 月均 23.3K；`200-300元/天` → 5.5K；`15000-25000元/月` → 20K；
/// `面议` / 空 / 无法识别 → `None`。
pub fn parse_salary(text: &str) -> Option<SalaryParsed> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    // `·` 之前是薪资主体，之后是 `14薪` 一类的补充
    let (body, months) = match text.split_once('·') {
        Some((body, bonus)) => (body, parse_months(bonus)),
        None => (text, 12),
    };
    let (lo, hi, unit) = split_range(body)?;
    if unit.starts_with("元/月") {
        return Some(monthly(lo / 1000.0, hi / 1000.0, months));
    }
    if unit.starts_with("元/天") || unit.starts_with("元/日") {
        // 日薪没有「N 薪」的说法，统一按 12 个月
        let (lo, hi) = (lo * WORKDAYS_PER_MONTH / 1000.0, hi * WORKDAYS_PER_MONTH / 1000.0);
        return Some(SalaryParsed { min_k: round1(lo), max_k: round1(hi), avg_k: round1((lo + hi) / 2.0), months: 12, kind: SalaryKind::Daily });
    }
    unit.starts_with(['K', 'k']).then(|| monthly(lo, hi, months))
}

/// `A-B<单位>`：A、B 允许小数；`15K-25K` 这种两段都带 K 的写法只认后一段的单位。
fn split_range(body: &str) -> Option<(f64, f64, &str)> {
    let dash = body.find('-')?;
    let lo: f64 = body[..dash].trim().trim_end_matches(['K', 'k']).trim().parse().ok()?;
    let rest = body[dash + 1..].trim_start();
    let digits = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').count();
    let hi: f64 = rest[..digits].parse().ok()?;
    if hi < lo {
        return None;
    }
    Some((lo, hi, rest[digits..].trim_start()))
}

/// `14薪` → 14；缺失或不在 12–36 之间按 12。
fn parse_months(bonus: &str) -> u32 {
    let digits: String = bonus.trim().chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<u32>().ok().filter(|n| (12..=36).contains(n)).unwrap_or(12)
}

fn monthly(lo: f64, hi: f64, months: u32) -> SalaryParsed {
    SalaryParsed {
        min_k: round1(lo),
        max_k: round1(hi),
        avg_k: round1((lo + hi) / 2.0 * months as f64 / 12.0),
        months,
        kind: SalaryKind::Monthly,
    }
}

/// 保留一位小数（BossFlow `round(x, 1)`）。
fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// 薪资档位（ARCH §10.2）：`<8K` / `8-15K` / `15-30K` / `30-50K` / `50K+`。
pub fn salary_tier(avg_k: f64) -> &'static str {
    if avg_k >= 50.0 {
        "50K+"
    } else if avg_k >= 30.0 {
        "30-50K"
    } else if avg_k >= 15.0 {
        "15-30K"
    } else if avg_k >= 8.0 {
        "8-15K"
    } else {
        "<8K"
    }
}

// ---------------------------------------------------------------------------
// 文本清洗
// ---------------------------------------------------------------------------

/// BOSS 页面混入 JD 的噪音片段（BossFlow `clean_desc`）；长的在前，以免先删掉短的留下残片。
/// `举报` / 小写 `boss` 这类会误伤正文的词不在此列。
const NOISE: [&str; 6] = ["来自BOSS直聘", "微信扫码分享举报", "微信扫码分享", "BOSS直聘", "职位描述", "kanzhun"];

/// BOSS 混淆字体：私有区码位 U+E030–U+E039 还原为数字 0–9（PRD F-02-07）。sidecar 已做一次，Rust 再做一次以保证幂等。
pub fn decode_private_digits(text: &str) -> String {
    text.chars()
        .map(|c| if ('\u{E030}'..='\u{E039}').contains(&c) { char::from(b'0' + (c as u32 - 0xE030) as u8) } else { c })
        .collect()
}

/// 清洗 JD：解码私有字体、去掉噪音片段、统一换行、压掉行内多余空白与连续空行；保留段落换行供 UI 展示。
pub fn clean_description(raw: &str) -> String {
    let mut text = decode_private_digits(raw).replace("\r\n", "\n").replace('\r', "\n");
    for noise in NOISE {
        text = text.replace(noise, "");
    }
    let mut out = String::with_capacity(text.len());
    let mut blanks = 0;
    for line in text.split('\n') {
        let line = collapse_inline(line);
        if line.is_empty() {
            blanks += 1;
            if blanks > 1 {
                continue;
            }
        } else {
            blanks = 0;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line);
    }
    out.trim().to_owned()
}

/// 行内空白（含全角空格、制表）压成一个空格并去首尾。
pub(crate) fn collapse_inline(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut space = false;
    for ch in line.chars() {
        if ch.is_whitespace() {
            space = !out.is_empty();
        } else {
            if space {
                out.push(' ');
                space = false;
            }
            out.push(ch);
        }
    }
    out
}

/// 城市标准化（BossFlow `norm_city`）：`上海·浦东新区` → `上海`，去掉末尾的「市 / 省」。
pub fn norm_city(raw: &str) -> String {
    let city = raw.trim().split('·').next().unwrap_or("").trim();
    city.strip_suffix('市').or_else(|| city.strip_suffix('省')).unwrap_or(city).to_owned()
}

/// 相似岗位分组键（仅分组提示，不合并不同 `boss_job_id`）：公司 + 职位 + 城市规范化后求 SHA-256。
pub fn similarity_key(title: &str, company: &str, city: &str) -> String {
    let key = format!("{}\u{1F}{}\u{1F}{}", fold(company), fold(title), fold(city));
    sha256_hex(key.as_bytes())
}

/// 去首尾与连续空白、不区分大小写，让「Alibaba  /  alibaba」落到同一分组。
fn fold(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// 学历要求 → 级别（粗评分与筛选用）：不限 0 · 初中 / 中专 / 高中 1 · 大专 2 · 本科 3 · 硕士 4 · 博士 5。
pub fn edu_level(label: &str) -> u8 {
    let label = label.trim();
    if label.contains("博士") {
        5
    } else if label.contains("硕士") {
        4
    } else if label.contains("本科") {
        3
    } else if label.contains("大专") || label.contains("专科") {
        2
    } else if ["中专", "中技", "高中", "初中"].iter().any(|k| label.contains(k)) {
        1
    } else {
        0
    }
}

/// 文本字段的字符上限（ARCH 附录 B）：超出视为抽取异常（[`RejectReason::TooLong`]），不截断入库。
fn field_limit(field: &str) -> Option<usize> {
    Some(match field {
        "boss_job_id" | "encrypt_job_id" => 128,
        "title" => 100,
        "company" => 60,
        "city" => 20,
        "district" => 40,
        "salary" => 40,
        "experience" => 20,
        "degree" => 20,
        "url" => 500,
        "security_id" => 64,
        _ => return None,
    })
}

/// 列表字段：修剪、去空、去重（保序）、截到上限。
fn clean_list(items: &[String]) -> Vec<String> {
    let (max_items, max_chars) = LIST_LIMITS;
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let s = collapse_inline(item);
        if s.is_empty() || out.contains(&s) {
            continue;
        }
        out.push(s.chars().take(max_chars).collect());
        if out.len() >= max_items {
            break;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 规范化
// ---------------------------------------------------------------------------

/// 一条待入库岗位（[`JobRepo::upsert_batch`] 的输入）。
#[derive(Debug, Clone, PartialEq)]
pub struct NewJob {
    pub boss_job_id: String,
    pub encrypt_job_id: String,
    pub similarity_key: String,
    pub title: String,
    pub company: String,
    pub city: String,
    pub district: String,
    pub salary_text: String,
    pub salary_avg: Option<f64>,
    pub salary_tier: Option<&'static str>,
    pub experience: String,
    pub degree: String,
    pub skills: Vec<String>,
    pub welfare: Vec<String>,
    pub brand: Brand,
    pub hr: Hr,
    pub description: String,
    pub url: String,
    pub security_id: String,
    pub live_status: LiveStatus,
    /// 规则粗评分 v2（PRD F-02-08）。
    pub coarse: CoarseScore,
    /// sidecar 的原始条目（≤ 64 KB，`JobItem::parse` 已校验）。
    pub raw_json: Value,
}

/// 入库拒绝原因（任务日志与 `stats.rejected_*` 计数用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RejectReason {
    /// `boss_job_id` 或 `encrypt_job_id` 空白（PRD §6.3）。
    BlankId,
    /// 标题或公司为空。
    Missing(&'static str),
    /// 字段超过长度上限（抽取异常）。
    TooLong(&'static str),
    /// 命中方向黑名单，携带命中的词。
    Blacklist(String),
    /// 清洗后 JD 不足 [`MIN_DESCRIPTION_CHARS`] 字（PRD F-02-07）。
    IncompleteDetail,
}

impl RejectReason {
    /// 稳定错误码（`stats` 与日志用）。
    pub fn code(&self) -> &'static str {
        match self {
            Self::BlankId => "BLANK_ID",
            Self::Missing(_) => "MISSING_FIELD",
            Self::TooLong(_) => "TOO_LONG",
            Self::Blacklist(_) => "BLACKLIST",
            Self::IncompleteDetail => "INCOMPLETE_DETAIL",
        }
    }

    /// 面向任务日志的中文说明。
    pub fn message(&self) -> String {
        match self {
            Self::BlankId => "boss_job_id / encrypt_job_id 为空".to_owned(),
            Self::Missing(field) => format!("{field} 为空"),
            Self::TooLong(field) => format!("{field} 超过长度上限"),
            Self::Blacklist(term) => format!("命中黑名单「{term}」"),
            Self::IncompleteDetail => format!("JD 不足 {MIN_DESCRIPTION_CHARS} 字，详情不完整"),
        }
    }
}

/// 把 sidecar 条目规范化为待入库岗位并完成粗评分；任一校验失败即拒绝（同批其他条目不受影响）。
/// `profile` 是已确认档案摘要（M2 接入；M1 传 `None`，只按岗位字段评分）。
pub fn normalize(item: &JobItem, cfg: &CollectionConfig, profile: Option<&ProfileSummary>) -> Result<NewJob, RejectReason> {
    let (boss_job_id, encrypt_job_id) = (item.boss_job_id.trim(), item.encrypt_job_id.trim());
    if boss_job_id.is_empty() || encrypt_job_id.is_empty() {
        return Err(RejectReason::BlankId);
    }
    let title = collapse_inline(&decode_private_digits(&item.title));
    let company = collapse_inline(&decode_private_digits(&item.company));
    let city = norm_city(&item.city);
    let district = collapse_inline(&item.district);
    let salary_text = collapse_inline(&item.salary);
    let experience = collapse_inline(&item.exp);
    let degree = collapse_inline(&item.edu);
    let url = item.url.trim();
    let security_id = item.security_id.trim();
    for (field, text) in [
        ("boss_job_id", boss_job_id),
        ("encrypt_job_id", encrypt_job_id),
        ("title", title.as_str()),
        ("company", company.as_str()),
        ("city", city.as_str()),
        ("district", district.as_str()),
        ("salary", salary_text.as_str()),
        ("experience", experience.as_str()),
        ("degree", degree.as_str()),
        ("url", url),
        ("security_id", security_id),
    ] {
        if field_limit(field).is_some_and(|n| text.chars().count() > n) {
            return Err(RejectReason::TooLong(field));
        }
    }
    if title.is_empty() {
        return Err(RejectReason::Missing("title"));
    }
    if company.is_empty() {
        return Err(RejectReason::Missing("company"));
    }
    if let Some(term) = config::blacklist_hit(cfg, &title, &company) {
        return Err(RejectReason::Blacklist(term.to_owned()));
    }
    let description = clean_description(&item.desc);
    if description.chars().count() < MIN_DESCRIPTION_CHARS {
        return Err(RejectReason::IncompleteDetail);
    }
    let salary = parse_salary(&salary_text);
    let salary_avg = salary.map(|s| s.avg_k);
    let skills = clean_list(&item.skills);
    let coarse = CoarseScorer::new(&cfg.keywords, cfg.min_salary, profile).score(&CoarseInput {
        title: &title,
        description: &description,
        skills: &skills,
        salary_avg_k: salary_avg,
        experience: &experience,
        degree: &degree,
    });
    Ok(NewJob {
        boss_job_id: boss_job_id.to_owned(),
        encrypt_job_id: encrypt_job_id.to_owned(),
        similarity_key: similarity_key(&title, &company, &city),
        title,
        company,
        city,
        district,
        salary_text,
        salary_avg,
        salary_tier: salary.map(|s| salary_tier(s.avg_k)),
        experience,
        degree,
        skills,
        welfare: clean_list(&item.welfare),
        brand: item.brand.clone(),
        hr: item.hr.clone(),
        description,
        url: url.to_owned(),
        security_id: security_id.to_owned(),
        live_status: item.live_status,
        coarse,
        raw_json: item.raw.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scoring::coarse::Gate;
    use serde_json::json;

    fn item(title: &str, company: &str, desc: &str) -> JobItem {
        JobItem {
            boss_job_id: "j-1".into(),
            encrypt_job_id: "e-1".into(),
            title: title.into(),
            company: company.into(),
            city: "上海".into(),
            district: "浦东新区".into(),
            salary: "15-25K·14薪".into(),
            exp: "3-5年".into(),
            edu: "本科".into(),
            desc: desc.into(),
            url: "https://www.zhipin.com/job_detail/e-1.html".into(),
            security_id: "s-1".into(),
            skills: vec![" Rust ".into(), "Rust".into(), "".into(), "Tokio".into()],
            welfare: vec!["五险一金".into()],
            brand: Brand { industry: "互联网".into(), scale: "100-499人".into(), stage: "不需要融资".into() },
            hr: Hr { name: "王女士".into(), title: "HR".into() },
            live_status: LiveStatus::Open,
            raw: json!({ "k": 1 }),
        }
    }

    /// 恰好 `len` 个字的 JD。
    fn desc_of(len: usize) -> String {
        "岗".repeat(len)
    }

    #[test]
    fn salary_forms_and_tiers() {
        let k = parse_salary("15-25K·14薪").unwrap();
        assert_eq!((k.min_k, k.max_k, k.avg_k, k.months, k.kind), (15.0, 25.0, 23.3, 14, SalaryKind::Monthly));
        assert_eq!(parse_salary("15K-25K").unwrap().avg_k, 20.0);
        assert_eq!(parse_salary(" 15000-25000元/月 ").unwrap().avg_k, 20.0);
        assert_eq!(parse_salary("10-15k·13薪").unwrap().avg_k, 13.5);
        assert_eq!(parse_salary("12.5-20K").unwrap().min_k, 12.5);
        let day = parse_salary("200-300元/天").unwrap();
        assert_eq!((day.min_k, day.max_k, day.avg_k, day.months, day.kind), (4.4, 6.6, 5.5, 12, SalaryKind::Daily));
        assert_eq!(parse_salary("300-400元/日").unwrap().kind, SalaryKind::Daily);
        // 面议 / 空 / 无法识别 / 区间倒置 → None；荒谬的月薪数按 12
        assert_eq!(parse_salary("面议"), None);
        assert_eq!(parse_salary("薪资面议"), None);
        assert_eq!(parse_salary(""), None);
        assert_eq!(parse_salary("15-25"), None);
        assert_eq!(parse_salary("abc-defK"), None);
        assert_eq!(parse_salary("25-15K"), None);
        assert_eq!(parse_salary("10-20K·0薪").unwrap().months, 12);
        assert_eq!(parse_salary("10-20K·99薪").unwrap().months, 12);
        assert_eq!((salary_tier(0.0), salary_tier(7.9), salary_tier(8.0)), ("<8K", "<8K", "8-15K"));
        assert_eq!(
            (salary_tier(14.9), salary_tier(15.0), salary_tier(29.9), salary_tier(30.0)),
            ("8-15K", "15-30K", "15-30K", "30-50K")
        );
        assert_eq!((salary_tier(49.9), salary_tier(50.0), salary_tier(120.0)), ("30-50K", "50K+", "50K+"));
    }

    #[test]
    fn text_cleaning_helpers() {
        assert_eq!(norm_city("上海·浦东新区"), "上海");
        assert_eq!(norm_city(" 杭州市 "), "杭州");
        assert_eq!(norm_city("吉林省"), "吉林");
        assert_eq!(norm_city("北京市·朝阳区"), "北京");
        assert_eq!(norm_city(""), "");
        assert_eq!(decode_private_digits("\u{E033}\u{E030}\u{E030}\u{E030}\u{E030}元"), "30000元");
        assert_eq!(decode_private_digits("abc\u{E039}\u{E02F}"), "abc9\u{E02F}");
        // 噪音（长的在前）、CRLF、全角空格；首尾空行去掉
        let cleaned = clean_description("  职位描述：\r\n负责　后端开发　　(服务端)\n\n\n\n来自BOSS直聘 微信扫码分享举报\nkanzhun  ");
        assert_eq!(cleaned, "：\n负责 后端开发 (服务端)");
        // 连续空行压成一个
        assert_eq!(clean_description("a\n\n\n\nb"), "a\n\nb");
        assert_eq!(clean_description("\u{E031}\u{E032}K　\u{E033}K"), "12K 3K");
        assert_eq!(clean_description("\n\n\n"), "");
        // 分组键：大小写 / 空白不敏感，城市不同则不同；不同 boss_job_id 由 upsert 分开存
        assert_eq!(similarity_key("Rust 开发", "Alibaba", "上海"), similarity_key("rust  开发", " alibaba ", "上海"));
        assert_ne!(similarity_key("Rust 开发", "Alibaba", "上海"), similarity_key("Rust 开发", "Alibaba", "杭州"));
        assert_ne!(similarity_key("a|b", "c", "d"), similarity_key("a", "b|c", "d"));
        assert_eq!(similarity_key("a", "b", "c").len(), 64);
        assert_eq!(
            (edu_level("本科"), edu_level("硕士及以上"), edu_level("博士"), edu_level("大专"), edu_level("中专/中技"), edu_level("学历不限"), edu_level("")),
            (3, 4, 5, 2, 1, 0, 0)
        );
        assert_eq!(collapse_inline("  a \t b  "), "a b");
        assert_eq!(clean_list(&[" Rust ".into(), "Rust".into(), "".into(), "x".repeat(60)]), vec!["Rust".to_owned(), "x".repeat(40)]);
    }

    #[test]
    fn normalize_accepts_and_rejects() {
        let cfg = CollectionConfig::default();
        let ok = normalize(&item(" Rust  开发工程师 ", " 某科技 有限公司 ", &desc_of(100)), &cfg, None).unwrap();
        assert_eq!(ok.title, "Rust 开发工程师");
        assert_eq!(ok.company, "某科技 有限公司");
        assert_eq!((ok.city.as_str(), ok.district.as_str()), ("上海", "浦东新区"));
        assert_eq!((ok.salary_text.as_str(), ok.salary_avg, ok.salary_tier), ("15-25K·14薪", Some(23.3), Some("15-30K")));
        assert_eq!((ok.experience.as_str(), ok.degree.as_str()), ("3-5年", "本科"));
        assert_eq!(ok.skills, vec!["Rust", "Tokio"]);
        assert_eq!(ok.similarity_key, similarity_key("Rust 开发工程师", "某科技 有限公司", "上海"));
        assert_eq!(ok.description, desc_of(100));
        assert_eq!(ok.live_status, LiveStatus::Open);
        assert_eq!(ok.raw_json, json!({ "k": 1 }));
        // 粗评分：默认配置无关键词 / 无期望薪资 / 无档案 → 没有可比对的维度 → 1.0 低相关，置信度 low
        assert_eq!((ok.coarse.score, ok.coarse.confidence, ok.coarse.fit_level), (1.0, "low", "低相关"));
        assert_eq!((ok.coarse.coverage, ok.coarse.salary), (None, None));
        assert_eq!(ok.coarse.reason_codes, ["experience_unknown", "education_unknown", "no_profile", "incomplete_job_info"]);

        // 详情不完整：清洗后 99 字
        assert_eq!(normalize(&item("外教", "某机构", &desc_of(99)), &cfg, None), Err(RejectReason::IncompleteDetail));
        assert_eq!(RejectReason::IncompleteDetail.message(), "JD 不足 100 字，详情不完整");
        assert_eq!(RejectReason::IncompleteDetail.code(), "INCOMPLETE_DETAIL");
        assert_eq!(RejectReason::Blacklist("外包".into()).message(), "命中黑名单「外包」");

        // 面议：薪资与档位都是 None
        let mut negotiable = item("Rust", "某公司", &desc_of(120));
        negotiable.salary = "薪资面议".into();
        let ok = normalize(&negotiable, &cfg, None).unwrap();
        assert_eq!((ok.salary_text.as_str(), ok.salary_avg, ok.salary_tier), ("薪资面议", None, None));

        // 其余拒绝原因
        let mut blank_id = item("Rust", "某公司", &desc_of(120));
        blank_id.encrypt_job_id = "  ".into();
        assert_eq!(normalize(&blank_id, &cfg, None), Err(RejectReason::BlankId));
        assert_eq!(normalize(&item("  ", "某公司", &desc_of(120)), &cfg, None), Err(RejectReason::Missing("title")));
        assert_eq!(normalize(&item("Rust", "", &desc_of(120)), &cfg, None), Err(RejectReason::Missing("company")));
        let mut long_title = item("Rust", "某公司", &desc_of(120));
        long_title.title = "长".repeat(101);
        assert_eq!(normalize(&long_title, &cfg, None), Err(RejectReason::TooLong("title")));
        let mut long_url = item("Rust", "某公司", &desc_of(120));
        long_url.url = format!("https://x/{}", "u".repeat(500));
        assert_eq!(normalize(&long_url, &cfg, None), Err(RejectReason::TooLong("url")));
        let mut long_sid = item("Rust", "某公司", &desc_of(120));
        long_sid.security_id = "s".repeat(65);
        assert_eq!(normalize(&long_sid, &cfg, None), Err(RejectReason::TooLong("security_id")));
        assert_eq!(
            ["boss_job_id", "encrypt_job_id", "title", "company", "city", "district", "salary", "experience", "degree", "url", "security_id", "other"]
                .map(field_limit),
            [Some(128), Some(128), Some(100), Some(60), Some(20), Some(40), Some(40), Some(20), Some(20), Some(500), Some(64), None]
        );

        // 黑名单：标题词或公司名命中（不区分大小写）
        let mut cfg = CollectionConfig::default();
        cfg.blacklist.keywords = vec!["外包".into()];
        cfg.blacklist.companies = vec!["某某外包".into()];
        assert_eq!(normalize(&item("Java 外包", "某公司", &desc_of(120)), &cfg, None), Err(RejectReason::Blacklist("外包".into())));
        assert_eq!(normalize(&item("Java", "某某外包公司", &desc_of(120)), &cfg, None), Err(RejectReason::Blacklist("某某外包".into())));
        assert!(normalize(&item("Java", "某公司", &desc_of(120)), &cfg, None).is_ok());

        // 粗评分随方向配置变化：只命中 Rust（覆盖 0.5）+ 薪资不低于期望 → (0.5×2 + 1×1)/3 = 0.67 → 3.7 可以看看（无档案仍 low）
        let cfg = CollectionConfig { keywords: vec!["Rust".into(), "Kubernetes".into()], min_salary: Some(20.0), ..Default::default() };
        let ok = normalize(&item("Rust 开发工程师", "某公司", &desc_of(120)), &cfg, None).unwrap();
        assert_eq!((ok.coarse.score, ok.coarse.fit_level, ok.coarse.confidence), (3.7, "可以看看", "low"));
        assert_eq!((ok.coarse.coverage, ok.coarse.salary), (Some(0.5), Some(Gate::Matched)));
        assert_eq!(ok.coarse.matched_terms, ["Rust"]);
        assert_eq!(ok.coarse.missing_terms, ["Kubernetes"]);
        assert_eq!(ok.coarse.reasons[4], "薪资 23.3K 不低于期望 20K");
        // 面议 + JD 恰好 100 字 → 薪资未知、无 incomplete 标记之外的维度 → 覆盖 alone：(0.5×2)/2 → 3.0
        let mut negotiable = item("Rust", "某公司", &desc_of(100));
        negotiable.salary = "薪资面议".into();
        let ok = normalize(&negotiable, &cfg, None).unwrap();
        assert_eq!((ok.coarse.score, ok.coarse.salary, ok.coarse.fit_level), (3.0, Some(Gate::Unknown), "可以看看"));
        assert!(ok.coarse.reason_codes.contains(&"salary_unknown".to_owned()));
    }
}
