//! 规则粗评分 v2（BossFlow `backend/services/evaluation_service.py` 移植；PRD F-02-08 / AC-02-4，ADR-013）。
//!
//! 不依赖 LLM：技能覆盖（权重 2.0）+ 薪资 / 经验 / 学历门槛（各 1.0），未知的维度不参与归一化，
//! `score = clamp(1, 5, 1 + 4 · 加权均值)`，同时给出理由 / 理由码 / 置信度 / 等级。
//!
//! 技能来源是已确认档案（[`ProfileSummary`]，M2 接入）。没有档案时只按岗位字段打分：覆盖项 = 方向关键词在
//! 标题 / JD / 技能中的命中，经验与学历无法比对，置信度固定为 `low`（PRD §3.2「上传简历后评分更准确」）。

use serde::Serialize;
use serde_json::{json, Value};

use crate::jobs::normalize::edu_level;

/// `jobs.coarse_reasons_json` 的结构版本。
pub const COARSE_SCORE_VERSION: u8 = 2;
/// 技能覆盖的权重。
pub const WEIGHT_COVERAGE: f64 = 2.0;
/// 薪资 / 经验 / 学历门槛各自的权重。
pub const WEIGHT_GATE: f64 = 1.0;
/// 参与覆盖统计的词条上限（BossFlow 28）。
pub const MAX_TERMS: usize = 28;
/// 理由最多条数。
pub const MAX_REASONS: usize = 5;
/// 理由码最多条数。
pub const MAX_REASON_CODES: usize = 8;
/// 判定「接近」时经验差距上限（年）。
pub const DEFAULT_EXPERIENCE_GAP_YEARS: f64 = 1.0;
/// 判定学历「接近」时允许的级别差。
const EDUCATION_GAP_LEVELS: i16 = 1;
/// JD 至少这个长度才够「中等」置信度；低于它视为岗位信息不完整。
const MEDIUM_DESCRIPTION_CHARS: usize = 80;
/// JD 至少这个长度（且 ≥ 2 个维度已知）才是「高」置信度。
const HIGH_DESCRIPTION_CHARS: usize = 200;

pub const CONFIDENCE_LOW: &str = "low";
pub const CONFIDENCE_MEDIUM: &str = "medium";
pub const CONFIDENCE_HIGH: &str = "high";

pub const FIT_PRIORITY: &str = "优先查看";
pub const FIT_WORTH: &str = "可以看看";
pub const FIT_LOW: &str = "低相关";
pub const FIT_BLOCKED: &str = "存在明显门槛";

/// 已确认档案的摘要（M2 由 `profile` 模块生成；M1 恒为 `None`）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProfileSummary {
    /// 已确认的技能词（任意大小写）。
    pub skills: Vec<String>,
    /// 工作年限（年）。
    pub years: Option<f64>,
    /// 最高学历级别（同 [`edu_level`]：大专 2 · 本科 3 · 硕士 4 · 博士 5）。
    pub education: Option<u8>,
}

/// 门槛比对结论；`Unknown` 表示信息不足，不参与计分。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Gate {
    Matched,
    Near,
    Risk,
    Unknown,
}

impl Gate {
    /// 计分信号：匹配 1.0 · 接近 0.6 · 门槛 0 · 未知不计权。
    fn signal(self) -> Option<f64> {
        match self {
            Self::Matched => Some(1.0),
            Self::Near => Some(0.6),
            Self::Risk => Some(0.0),
            Self::Unknown => None,
        }
    }
}

/// 一次评分的输入；既可来自 sidecar 条目（经规范化），也可来自已入库的行（重评）。
#[derive(Debug, Clone, Copy)]
pub struct CoarseInput<'a> {
    pub title: &'a str,
    pub description: &'a str,
    pub skills: &'a [String],
    /// 月薪均值（K）；面议为 `None`。
    pub salary_avg_k: Option<f64>,
    /// BOSS 经验标签（`3-5年` / `经验不限`）。
    pub experience: &'a str,
    /// BOSS 学历标签（`本科` / `不限`）。
    pub degree: &'a str,
}

/// 方向级评分参数。
#[derive(Debug, Clone, Copy)]
pub struct CoarseScorer<'a> {
    /// 方向关键词（`CollectionConfig.keywords`）。
    pub target_keywords: &'a [String],
    /// 最低月薪期望（K）；`None` 不比薪资。
    pub min_salary_k: Option<f64>,
    pub profile: Option<&'a ProfileSummary>,
    /// 经验差距不超过该年数视为「接近」。
    pub experience_gap_years: f64,
}

impl<'a> CoarseScorer<'a> {
    pub fn new(target_keywords: &'a [String], min_salary_k: Option<f64>, profile: Option<&'a ProfileSummary>) -> Self {
        Self { target_keywords, min_salary_k, profile, experience_gap_years: DEFAULT_EXPERIENCE_GAP_YEARS }
    }

    pub fn score(&self, input: &CoarseInput<'_>) -> CoarseScore {
        let profile_text = self.profile.map(|p| fold(&p.skills.join("\n")));
        let job_text = fold(&format!("{}\n{}\n{}", input.title, input.description, input.skills.join("\n")));

        // 1. 技能覆盖：无档案 → 方向关键词在岗位文本中的命中；有档案 →（关键词 + 岗位技能）里档案也提到的比例
        let mut terms: Vec<String> = Vec::new();
        let mut matched: Vec<String> = Vec::new();
        let mut missing: Vec<String> = Vec::new();
        let mut candidates: Vec<&str> = self.target_keywords.iter().map(String::as_str).collect();
        if profile_text.is_some() {
            candidates.extend(input.skills.iter().map(String::as_str));
        }
        for term in candidates {
            let term = term.trim();
            let key = fold(term);
            if key.is_empty() || terms.iter().any(|t| fold(t) == key) || terms.len() >= MAX_TERMS {
                continue;
            }
            // 有档案时只统计岗位确实提到的词（BossFlow `_extract_terms`）
            if profile_text.is_some() && !job_text.contains(&key) {
                continue;
            }
            let hit = match &profile_text {
                None => job_text.contains(&key),
                Some(profile) => profile.contains(&key),
            };
            terms.push(term.to_owned());
            if hit {
                matched.push(term.to_owned());
            } else {
                missing.push(term.to_owned());
            }
        }
        let coverage = (!terms.is_empty()).then(|| round2(matched.len() as f64 / terms.len() as f64));

        // 2. 薪资 / 经验 / 学历门槛
        let salary = match (self.min_salary_k, input.salary_avg_k) {
            (None, _) => None,
            (Some(_), None) => Some(Gate::Unknown),
            (Some(min), Some(avg)) => Some(if avg >= min { Gate::Matched } else { Gate::Risk }),
        };
        let required_years = required_years(input.experience).map(|(lo, _)| lo as f64);
        let years = self.profile.and_then(|p| p.years);
        let experience = gate_years(required_years, years, self.experience_gap_years);
        let required_education = required_education_level(input.degree);
        let education = gate_education(required_education, self.profile.and_then(|p| p.education));

        // 3. 加权归一化：未知维度不进分母
        let gates = [salary, Some(experience), Some(education)];
        let mut weighted = 0.0;
        let mut weights = 0.0;
        if let Some(c) = coverage {
            weighted += c * WEIGHT_COVERAGE;
            weights += WEIGHT_COVERAGE;
        }
        for gate in gates.into_iter().flatten() {
            if let Some(v) = gate.signal() {
                weighted += v * WEIGHT_GATE;
                weights += WEIGHT_GATE;
            }
        }
        let normalised = if weights > 0.0 { weighted / weights } else { 0.0 };
        let score = round1((1.0 + 4.0 * normalised).clamp(1.0, 5.0));
        let known_gates = gates.into_iter().flatten().filter(|g| g.signal().is_some()).count();

        // 4. 等级与置信度
        let fit_level = if experience == Gate::Risk || education == Gate::Risk {
            FIT_BLOCKED
        } else if normalised >= 0.7 {
            FIT_PRIORITY
        } else if normalised >= 0.45 {
            FIT_WORTH
        } else {
            FIT_LOW
        };
        let desc_chars = input.description.chars().count();
        let confidence = match self.profile {
            None => CONFIDENCE_LOW,
            Some(_) if desc_chars >= HIGH_DESCRIPTION_CHARS && known_gates >= 2 => CONFIDENCE_HIGH,
            Some(_) if desc_chars >= MEDIUM_DESCRIPTION_CHARS || known_gates >= 1 => CONFIDENCE_MEDIUM,
            Some(_) => CONFIDENCE_LOW,
        };

        // 5. 理由
        let mut reasons: Vec<String> = Vec::new();
        let mut codes: Vec<String> = Vec::new();
        match self.profile {
            None => {
                if !matched.is_empty() {
                    note(&mut reasons, &mut codes, format!("命中方向关键词 {}", join(&matched, 3)), "target_keyword_hit");
                }
                if !missing.is_empty() {
                    note(&mut reasons, &mut codes, format!("未提及 {}", join(&missing, 2)), "keyword_missing");
                }
            }
            Some(_) => {
                let title_text = fold(input.title);
                let title_hits: Vec<String> = self
                    .target_keywords
                    .iter()
                    .filter(|k| {
                        let key = fold(k);
                        !key.is_empty() && title_text.contains(&key)
                    })
                    .cloned()
                    .collect();
                if !title_hits.is_empty() {
                    note(&mut reasons, &mut codes, format!("命中 {}", join(&title_hits, 3)), "target_keyword_hit");
                }
                if !matched.is_empty() {
                    note(&mut reasons, &mut codes, format!("档案命中 {}", join(&matched, 3)), "profile_keyword_match");
                }
                if !missing.is_empty() {
                    note(&mut reasons, &mut codes, format!("档案缺少 {}", join(&missing, 2)), "profile_keyword_missing");
                }
            }
        }
        match experience {
            Gate::Risk => {
                let gap = (required_years.unwrap_or(0.0) - years.unwrap_or(0.0)).max(1.0);
                note(&mut reasons, &mut codes, format!("经验要求高于档案约 {} 年", round1(gap)), "experience_risk");
            }
            Gate::Near => note(&mut reasons, &mut codes, "经验要求略高于档案经历".to_owned(), "experience_near"),
            Gate::Unknown => note(&mut reasons, &mut codes, "经验要求或档案经历信息不足".to_owned(), "experience_unknown"),
            Gate::Matched => {}
        }
        match education {
            Gate::Risk => note(&mut reasons, &mut codes, "学历要求高于档案".to_owned(), "education_risk"),
            Gate::Near => note(&mut reasons, &mut codes, "学历要求略高于档案".to_owned(), "education_near"),
            Gate::Unknown => note(&mut reasons, &mut codes, "学历要求不足".to_owned(), "education_unknown"),
            Gate::Matched => {}
        }
        match (self.min_salary_k, input.salary_avg_k) {
            (Some(min), Some(avg)) if avg < min => note(&mut reasons, &mut codes, "薪资低于期望".to_owned(), "salary_risk"),
            (Some(min), Some(avg)) => note(
                &mut reasons,
                &mut codes,
                format!("薪资 {}K 不低于期望 {}K", fmt_k(avg), fmt_k(min)),
                "salary_matched",
            ),
            (Some(_), None) => note(&mut reasons, &mut codes, "薪资面议，无法比对".to_owned(), "salary_unknown"),
            (None, _) => {}
        }
        if self.profile.is_none() {
            note(&mut reasons, &mut codes, "尚无档案，仅按岗位字段评分".to_owned(), "no_profile");
        }
        if known_gates == 0 || desc_chars < MEDIUM_DESCRIPTION_CHARS {
            note(&mut reasons, &mut codes, "岗位信息不完整，判断可信度有限".to_owned(), "incomplete_job_info");
        }
        reasons.truncate(MAX_REASONS);
        codes.truncate(MAX_REASON_CODES);

        CoarseScore {
            version: COARSE_SCORE_VERSION,
            score,
            confidence,
            fit_level,
            reasons,
            reason_codes: codes,
            matched_terms: matched,
            missing_terms: missing,
            coverage,
            salary,
            experience,
            required_years,
            education,
            required_education,
        }
    }
}

/// 评分结果；[`CoarseScore::explain_json`] 是 `jobs.coarse_reasons_json` 的内容。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CoarseScore {
    pub version: u8,
    /// 1–5，一位小数。
    pub score: f64,
    /// `low` / `medium` / `high`。
    pub confidence: &'static str,
    /// [`FIT_PRIORITY`] / [`FIT_WORTH`] / [`FIT_LOW`] / [`FIT_BLOCKED`]。
    pub fit_level: &'static str,
    pub reasons: Vec<String>,
    pub reason_codes: Vec<String>,
    pub matched_terms: Vec<String>,
    pub missing_terms: Vec<String>,
    /// 技能覆盖率 0–1；没有可比对的词条时 `None`。
    pub coverage: Option<f64>,
    /// `None` = 未设期望薪资，未比对；`Some(Unknown)` = 岗位薪资面议。
    pub salary: Option<Gate>,
    pub experience: Gate,
    /// 岗位要求的最低年数（标签可识别时）。
    pub required_years: Option<f64>,
    pub education: Gate,
    /// 岗位要求的学历级别（标签可识别时）。
    pub required_education: Option<u8>,
}

impl CoarseScore {
    /// 写入 `coarse_reasons_json` 的解释信息：除分数 / 置信度 / 等级（各有独立列）外的全部字段。
    pub fn explain_json(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_else(|_| json!({}));
        if let Some(obj) = v.as_object_mut() {
            for key in ["score", "confidence", "fit_level"] {
                obj.remove(key);
            }
        }
        v
    }
}

/// 解析 BOSS 经验标签，返回（最低年限，最高年限）。
/// `经验不限` / `无经验` / `应届` / `在校` → `(0, None)`；`3-5年` / `1～3年` → `(lo, Some(hi))`；
/// `3年以上` / `至少3年` / `3年+` → `(3, None)`；`3年以内` → `(0, Some(3))`；无法识别 → `None`。
pub fn required_years(text: &str) -> Option<(u32, Option<u32>)> {
    fn leading_digits(s: &str) -> Option<(u32, &str)> {
        let n = s.chars().take_while(|c| c.is_ascii_digit()).count();
        if n == 0 {
            return None;
        }
        Some((s[..n].parse().ok()?, &s[n..]))
    }

    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if ["经验不限", "不限经验", "不限", "无经验", "应届", "在校"].iter().any(|k| text.contains(k)) {
        return Some((0, None));
    }
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let (lo, rest) = leading_digits(&text[start..])?;
    if let Some(after) = rest.strip_prefix('年') {
        // 「N年以内」是上限，其余「N年 / N年以上 / N年+」都是下限
        return Some(if after.starts_with("以内") || after.starts_with("以下") { (0, Some(lo)) } else { (lo, None) });
    }
    let separator = rest.chars().next()?;
    if !"-~－–～至到".contains(separator) {
        return None;
    }
    let (hi, after) = leading_digits(&rest[separator.len_utf8()..])?;
    after.starts_with('年').then_some((lo, Some(hi)))
}

/// 岗位学历要求：`None` = 未填或无法识别；`Some(0)` = 不限；否则为 [`edu_level`]。
fn required_education_level(degree: &str) -> Option<u8> {
    let degree = degree.trim();
    if degree.is_empty() {
        return None;
    }
    if degree.contains("不限") {
        return Some(0);
    }
    match edu_level(degree) {
        0 => None,
        level => Some(level),
    }
}

fn gate_years(required: Option<f64>, years: Option<f64>, near_gap: f64) -> Gate {
    match (required, years) {
        (Some(0.0), _) => Gate::Matched,
        (Some(req), Some(have)) => {
            let gap = req - have;
            if gap <= 0.0 {
                Gate::Matched
            } else if gap <= near_gap {
                Gate::Near
            } else {
                Gate::Risk
            }
        }
        _ => Gate::Unknown,
    }
}

fn gate_education(required: Option<u8>, have: Option<u8>) -> Gate {
    match (required, have) {
        (Some(0), _) => Gate::Matched,
        (Some(req), Some(have)) => {
            let gap = req as i16 - have as i16;
            if gap <= 0 {
                Gate::Matched
            } else if gap <= EDUCATION_GAP_LEVELS {
                Gate::Near
            } else {
                Gate::Risk
            }
        }
        _ => Gate::Unknown,
    }
}

fn note(reasons: &mut Vec<String>, codes: &mut Vec<String>, reason: String, code: &str) {
    reasons.push(reason);
    codes.push(code.to_owned());
}

/// 比对用的文本归一化：全角空格 → 半角，空白折叠为单个空格，小写。
fn fold(text: &str) -> String {
    text.replace('　', " ").split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn join(terms: &[String], max: usize) -> String {
    terms.iter().take(max).cloned().collect::<Vec<_>>().join("、")
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// 整数 K 不带小数点：`15` / `23.3`。
fn fmt_k(k: f64) -> String {
    if k.fract() == 0.0 { (k.round() as i64).to_string() } else { k.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kw(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn profile(skills: &[&str], years: f64, education: u8) -> ProfileSummary {
        ProfileSummary { skills: kw(skills), years: Some(years), education: Some(education) }
    }

    fn desc(sentence: &str, filler: usize) -> String {
        format!("{sentence}{}", "岗".repeat(filler))
    }

    #[test]
    fn required_years_parses_boss_labels() {
        assert_eq!(required_years("经验不限"), Some((0, None)));
        assert_eq!(required_years("不限经验"), Some((0, None)));
        assert_eq!(required_years("在校/应届"), Some((0, None)));
        assert_eq!(required_years("1-3年"), Some((1, Some(3))));
        assert_eq!(required_years("3-5年"), Some((3, Some(5))));
        assert_eq!(required_years("1～3年"), Some((1, Some(3))));
        assert_eq!(required_years("2至5年"), Some((2, Some(5))));
        assert_eq!(required_years("10年以上"), Some((10, None)));
        assert_eq!(required_years("至少 3 年"), Some((3, None)));
        assert_eq!(required_years("3年+"), Some((3, None)));
        assert_eq!(required_years("3年以内"), Some((0, Some(3))));
        for text in ["", "  ", "面议", "abc", "3-"] {
            assert_eq!(required_years(text), None, "{text:?}");
        }
    }

    #[test]
    fn without_profile_scores_on_job_fields_only() {
        let keywords = kw(&["Rust", "后端", "Axum"]);
        let skills = kw(&["Tokio"]);
        let scorer = CoarseScorer::new(&keywords, Some(15.0), None);
        let s = scorer.score(&CoarseInput {
            title: "Rust 开发工程师",
            description: &desc("负责后端服务开发，使用 Rust 与 Axum 构建高并发服务。", 200),
            skills: &skills,
            salary_avg_k: Some(23.3),
            experience: "3-5年",
            degree: "本科",
        });
        // 覆盖 1.0 × 2 + 薪资 1.0 × 1，经验 / 学历无档案 → 不计权 → 5.0
        assert_eq!(s.score, 5.0);
        assert_eq!((s.coverage, s.salary, s.experience, s.education), (Some(1.0), Some(Gate::Matched), Gate::Unknown, Gate::Unknown));
        assert_eq!((s.required_years, s.required_education), (Some(3.0), Some(3)));
        assert_eq!((s.confidence, s.fit_level), (CONFIDENCE_LOW, FIT_PRIORITY));
        assert_eq!(s.matched_terms, ["Rust", "后端", "Axum"]);
        assert!(s.missing_terms.is_empty());
        assert_eq!(
            s.reasons,
            [
                "命中方向关键词 Rust、后端、Axum",
                "经验要求或档案经历信息不足",
                "学历要求不足",
                "薪资 23.3K 不低于期望 15K",
                "尚无档案，仅按岗位字段评分",
            ]
        );
        assert_eq!(s.reason_codes, ["target_keyword_hit", "experience_unknown", "education_unknown", "salary_matched", "no_profile"]);

        let explained = s.explain_json();
        for key in ["score", "confidence", "fit_level"] {
            assert!(explained.get(key).is_none(), "{key}");
        }
        assert_eq!(explained["version"], 2);
        assert_eq!(explained["coverage"], 1.0);
        assert_eq!(explained["salary"], "matched");
        assert_eq!(explained["experience"], "unknown");
        assert_eq!(explained["required_education"], 3);
        assert_eq!(explained["reasons"][0], "命中方向关键词 Rust、后端、Axum");
    }

    #[test]
    fn partial_coverage_and_salary_risk_score_low() {
        let keywords = kw(&["Rust", "Go", "前端"]);
        let scorer = CoarseScorer::new(&keywords, Some(15.0), None);
        let s = scorer.score(&CoarseInput {
            title: "Rust 开发",
            description: &desc("负责服务端开发。", 100),
            skills: &[],
            salary_avg_k: Some(8.0),
            experience: "1-3年",
            degree: "本科",
        });
        // (1/3 × 2 + 0 × 1) / 3 = 0.22 → 1 + 0.89 = 1.9
        assert_eq!(s.score, 1.9);
        assert_eq!((s.coverage, s.salary), (Some(0.33), Some(Gate::Risk)));
        assert_eq!((s.confidence, s.fit_level), (CONFIDENCE_LOW, FIT_LOW));
        assert_eq!(s.matched_terms, ["Rust"]);
        assert_eq!(s.missing_terms, ["Go", "前端"]);
        assert_eq!(
            s.reasons,
            ["命中方向关键词 Rust", "未提及 Go、前端", "经验要求或档案经历信息不足", "学历要求不足", "薪资低于期望"]
        );
        // 理由截到 5 条，理由码仍保留 no_profile
        assert_eq!(s.reason_codes.len(), 6);
        assert!(s.reason_codes.contains(&"no_profile".to_owned()));
        assert!(s.reason_codes.contains(&"salary_risk".to_owned()));
    }

    #[test]
    fn unknown_dimensions_drop_out_of_the_denominator() {
        // 只剩覆盖维度：命中即满分
        let keywords = kw(&["Rust"]);
        let scorer = CoarseScorer::new(&keywords, None, None);
        let s = scorer.score(&CoarseInput {
            title: "Rust 开发",
            description: "x",
            skills: &[],
            salary_avg_k: None,
            experience: "经验不限",
            degree: "",
        });
        assert_eq!((s.salary, s.experience, s.education), (None, Gate::Matched, Gate::Unknown));
        assert_eq!(s.score, 5.0);
        assert_eq!(s.confidence, CONFIDENCE_LOW);
        assert!(s.reason_codes.contains(&"incomplete_job_info".to_owned()));

        // 什么都没有：1.0 低相关
        let empty = kw(&[]);
        let scorer = CoarseScorer::new(&empty, None, None);
        let s = scorer.score(&CoarseInput {
            title: "开发",
            description: "",
            skills: &[],
            salary_avg_k: None,
            experience: "",
            degree: "",
        });
        assert_eq!(s.coverage, None);
        assert_eq!(s.score, 1.0);
        assert_eq!(s.fit_level, FIT_LOW);
        assert_eq!(
            s.reason_codes,
            ["experience_unknown", "education_unknown", "no_profile", "incomplete_job_info"]
        );

        // 设了期望但岗位面议 → 薪资维度未知，不参与
        let scorer = CoarseScorer::new(&keywords, Some(15.0), None);
        let s = scorer.score(&CoarseInput {
            title: "Rust 开发",
            description: "x",
            skills: &[],
            salary_avg_k: None,
            experience: "",
            degree: "",
        });
        assert_eq!(s.salary, Some(Gate::Unknown));
        assert!(s.reasons.contains(&"薪资面议，无法比对".to_owned()));
        assert_eq!(s.score, 5.0);
    }

    #[test]
    fn profile_gates_drive_confidence_and_barriers() {
        let keywords = kw(&["Rust", "后端"]);
        let skills = kw(&["Rust", "SQL"]);
        let summary = profile(&["Rust", "Tokio", "Axum"], 2.0, 3);
        let scorer = CoarseScorer::new(&keywords, Some(15.0), Some(&summary));
        let text = desc("负责后端服务开发，使用 Rust 与 Tokio。", 200);
        let base = CoarseInput {
            title: "Rust 开发工程师",
            description: &text,
            skills: &skills,
            salary_avg_k: Some(20.0),
            experience: "3-5年",
            degree: "本科",
        };
        let s = scorer.score(&base);
        // 词条 = 关键词 + 岗位技能里岗位提到的：Rust / 后端 / SQL；档案只命中 Rust → 覆盖 1/3
        // (1/3 × 2 + 1 + 0.6 + 1) / 5 = 0.65 → 1 + 2.61 = 3.6
        assert_eq!(s.matched_terms, ["Rust"]);
        assert_eq!(s.missing_terms, ["后端", "SQL"]);
        assert_eq!(s.coverage, Some(0.33));
        assert_eq!((s.salary, s.experience, s.education), (Some(Gate::Matched), Gate::Near, Gate::Matched));
        assert_eq!(s.score, 3.6);
        assert_eq!((s.confidence, s.fit_level), (CONFIDENCE_HIGH, FIT_WORTH));
        assert_eq!(
            s.reasons,
            ["命中 Rust", "档案命中 Rust", "档案缺少 后端、SQL", "经验要求略高于档案经历", "薪资 20K 不低于期望 15K"]
        );
        assert_eq!(
            s.reason_codes,
            ["target_keyword_hit", "profile_keyword_match", "profile_keyword_missing", "experience_near", "salary_matched"]
        );

        // 经验差 3 年 → 门槛
        let s = scorer.score(&CoarseInput { experience: "5-10年", ..base });
        assert_eq!(s.experience, Gate::Risk);
        assert_eq!(s.fit_level, FIT_BLOCKED);
        assert_eq!(s.score, 3.1);
        assert!(s.reasons.contains(&"经验要求高于档案约 3 年".to_owned()));

        // 学历差 1 级 → 接近；差 2 级 → 门槛；不限 → 匹配
        let s = scorer.score(&CoarseInput { degree: "硕士", ..base });
        assert_eq!((s.education, s.fit_level), (Gate::Near, FIT_WORTH));
        assert_eq!(s.score, 3.3);
        assert!(s.reason_codes.contains(&"education_near".to_owned()));
        let s = scorer.score(&CoarseInput { degree: "博士", ..base });
        assert_eq!((s.education, s.fit_level), (Gate::Risk, FIT_BLOCKED));
        assert!(s.reasons.contains(&"学历要求高于档案".to_owned()));
        let s = scorer.score(&CoarseInput { degree: "不限", ..base });
        assert_eq!((s.required_education, s.education), (Some(0), Gate::Matched));
        let s = scorer.score(&CoarseInput { degree: "", ..base });
        assert_eq!((s.required_education, s.education), (None, Gate::Unknown));

        // 档案年限 ≥ 要求 → 匹配；JD 短 → 置信度降为 medium
        let senior = profile(&["Rust"], 6.0, 3);
        let scorer = CoarseScorer::new(&keywords, Some(15.0), Some(&senior));
        let s = scorer.score(&CoarseInput { experience: "3-5年", ..base });
        assert_eq!(s.experience, Gate::Matched);
        let short = desc("负责后端服务开发。", 90);
        let s = scorer.score(&CoarseInput { description: &short, ..base });
        assert_eq!(s.confidence, CONFIDENCE_MEDIUM);
    }

    #[test]
    fn required_education_level_distinguishes_unlimited_from_unknown() {
        assert_eq!(required_education_level(""), None);
        assert_eq!(required_education_level("  "), None);
        assert_eq!(required_education_level("不限"), Some(0));
        assert_eq!(required_education_level("学历不限"), Some(0));
        assert_eq!(required_education_level("本科"), Some(3));
        assert_eq!(required_education_level("初中"), Some(1));
        assert_eq!(required_education_level("博士"), Some(5));
        assert_eq!(required_education_level("神秘"), None);
    }

    #[test]
    fn terms_cap_dedupe_and_case_folding() {
        let mut keywords = kw(&["KW3", "kw3", "  "]);
        keywords.extend((0..40).map(|i| format!("kw{i}")));
        let text = keywords.join(" ");
        let scorer = CoarseScorer::new(&keywords, None, None);
        let s = scorer.score(&CoarseInput {
            title: "开发",
            description: &text,
            skills: &[],
            salary_avg_k: None,
            experience: "",
            degree: "",
        });
        // 大小写 / 空白归一后去重，词条封顶 28
        assert_eq!(s.matched_terms.len(), MAX_TERMS);
        assert_eq!(s.matched_terms[0], "KW3");
        assert_eq!(s.matched_terms.iter().filter(|t| t.to_lowercase() == "kw3").count(), 1);
        assert!(!s.matched_terms.iter().any(|t| t.trim().is_empty()));
        assert_eq!(s.reasons[0], "命中方向关键词 KW3、kw0、kw1");
    }
}
