//! 求职画像摘要（PRD §3.2、F-03-07；ARCH §7.8、§10.7）：只由 **confirmed** 档案项生成——粗评分的 [`ProfileSummary`]
//! （技能 / 年限 / 学历）与界面摘要卡（REST `GET /api/profile/summary`）共用同一来源，pending / rejected 项不参与。
//! 年限是启发式：`basic_info.detail.years` 优先，否则按各段经历的起止月数求和（重叠时段不合并，ARCH §13）。

use rusqlite::Connection;
use serde::Serialize;
use serde_json::Value;
use time::OffsetDateTime;

use crate::jobs::normalize::edu_level;
use crate::scoring::coarse::ProfileSummary;
use crate::storage::repos::profile::{ProfileCounts, ProfileItemRepo, ProfileItemRow};

/// 最高学历：级别（同 [`edu_level`]）与展示名。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Education {
    pub level: u8,
    pub label: &'static str,
}

/// 画像摘要视图（REST / MCP 共用）。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SummaryView {
    /// 三种状态的项数（与列表接口的 `counts` 同形）。
    pub counts: ProfileCounts,
    /// 已确认的技能标签（录入顺序，忽略大小写去重）。
    pub skills: Vec<String>,
    /// 工作年限（年，一位小数）；推导不出 → `null`。
    pub years: Option<f64>,
    /// 最高学历；没有可识别的学历项 → `null`。
    pub education: Option<Education>,
    /// 参与摘要的档案项 id（升序）：技能 / 年限 / 学历的来源。
    pub source_item_ids: Vec<i64>,
}

impl SummaryView {
    /// 粗评分用的画像；技能、年限、学历三者全空 → `None`（按无档案评分）。
    pub fn summary(&self) -> Option<ProfileSummary> {
        let summary = ProfileSummary {
            skills: self.skills.clone(),
            years: self.years,
            education: self.education.map(|e| e.level),
        };
        (summary != ProfileSummary::default()).then_some(summary)
    }
}

/// 学历级别 → 展示名（`edu_level` 的反查；1 级不区分初中 / 高中 / 中专）。
fn education_label(level: u8) -> &'static str {
    match level {
        1 => "高中 / 中专",
        2 => "大专",
        3 => "本科",
        4 => "硕士",
        5 => "博士",
        _ => "",
    }
}

/// 由已确认项推导摘要（纯函数）：技能取 `skill` 标签；学历取 `education.detail.degree`（缺省用标签）的最高级别；
/// 年限取 `basic_info.detail.years`，否则各段 `experience` 的起止月数之和。
pub fn from_rows(counts: ProfileCounts, rows: &[ProfileItemRow]) -> SummaryView {
    let mut view =
        SummaryView { counts, skills: Vec::new(), years: None, education: None, source_item_ids: Vec::new() };
    let mut seen: Vec<String> = Vec::new();
    let mut declared_years: Option<f64> = None;
    let mut months: u32 = 0;
    let mut education: Option<u8> = None;
    for row in rows {
        let label = row.label.trim();
        let mut contributes = || {
            if !view.source_item_ids.contains(&row.id) {
                view.source_item_ids.push(row.id);
            }
        };
        match row.kind.as_str() {
            "skill" if !label.is_empty() => {
                let key = label.to_lowercase();
                if !seen.contains(&key) {
                    seen.push(key);
                    view.skills.push(label.to_owned());
                    contributes();
                }
            }
            "education" => {
                let degree = str_field(&row.detail, "degree").unwrap_or(label);
                let level = edu_level(degree);
                if level > 0 {
                    education = education.max(Some(level));
                    contributes();
                }
            }
            "experience" => {
                if let Some(span) = span_months(row.detail.get("start"), row.detail.get("end")) {
                    months = months.saturating_add(span);
                    contributes();
                }
            }
            "basic_info" => {
                if let Some(years) = number(row.detail.get("years")).filter(|y| *y > 0.0) {
                    let years = round1(years);
                    if declared_years.is_none_or(|d| years > d) {
                        declared_years = Some(years);
                    }
                    contributes();
                }
            }
            _ => {}
        }
    }
    view.years = declared_years.or_else(|| (months > 0).then(|| round1(months as f64 / 12.0)));
    view.education = education.map(|level| Education { level, label: education_label(level) });
    view
}

/// 对象里的非空字符串字段。
fn str_field<'a>(detail: &'a Value, key: &str) -> Option<&'a str> {
    detail.get(key)?.as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// 数值字段：数字或数字串。
fn number(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// `start`（含）到 `end`（含）的月数；`end` 缺省 / 「至今」按当前月。任一端无法识别、或结束早于起始（倒置）→ `None`。
pub(crate) fn span_months(start: Option<&Value>, end: Option<&Value>) -> Option<u32> {
    let from = month_index(start)?;
    let to = match month_index(end) {
        Some(to) => to,
        None if end.is_none_or(ongoing) => month_index_now(),
        None => return None,
    };
    (to >= from).then_some((to - from + 1) as u32)
}

/// 「至今」类写法（当前仍在职）。
fn ongoing(v: &Value) -> bool {
    let text = v.as_str().map(str::trim).unwrap_or_default();
    text.is_empty()
        || ["至今", "现在", "目前", "当前", "now", "present", "current"].iter().any(|k| text.eq_ignore_ascii_case(k))
}

/// `YYYY-MM` / `YYYY-MM-DD` / `YYYY/MM` → 年 × 12 + 月；年份须在 1970–2100。
fn month_index(v: Option<&Value>) -> Option<i64> {
    let text = v?.as_str()?.trim();
    let mut parts = text.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty());
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    ((1970..=2100).contains(&year) && (1..=12).contains(&month)).then_some(year * 12 + month)
}

fn month_index_now() -> i64 {
    let now = OffsetDateTime::now_utc();
    i64::from(now.year()) * 12 + i64::from(u8::from(now.month()))
}

/// 精确到一位小数。
fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// 已确认档案的评分画像；没有已确认项或三项全空 → `None`。
pub fn confirmed_summary(conn: &Connection, project_id: i64) -> rusqlite::Result<Option<ProfileSummary>> {
    let rows = ProfileItemRepo::confirmed(conn, project_id)?;
    Ok(from_rows(ProfileCounts::default(), &rows).summary())
}

/// 画像摘要视图；没有已确认项 → `None`。
pub fn summary_view(conn: &Connection, project_id: i64) -> rusqlite::Result<Option<SummaryView>> {
    let counts = ProfileItemRepo::counts(conn, project_id)?;
    if counts.confirmed == 0 {
        return Ok(None);
    }
    let rows = ProfileItemRepo::confirmed(conn, project_id)?;
    Ok(Some(from_rows(counts, &rows)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Db;
    use crate::storage::repos::profile::NewProfileItem;
    use crate::storage::repos::projects::ProjectRepo;
    use serde_json::json;

    const T: &str = "2026-01-01T00:00:00Z";

    fn now_index() -> i64 {
        let now = OffsetDateTime::now_utc();
        i64::from(now.year()) * 12 + i64::from(u8::from(now.month()))
    }

    /// 插入若干档案项并返回 id；`confirmed` 的项随后置为 confirmed。
    fn seed(db: &Db, items: &[(&str, &str, Value)], confirmed: &[usize]) -> Vec<i64> {
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "后端", "projects/p_1", "{}", T)?;
            let mut ids = Vec::new();
            for (kind, label, detail) in items {
                ids.push(ProfileItemRepo::insert(
                    c,
                    &NewProfileItem {
                        project_id: 1,
                        resume_id: None,
                        kind: (*kind).to_owned(),
                        label: (*label).to_owned(),
                        detail: detail.clone(),
                        proficiency: None,
                        source: "manual".to_owned(),
                        source_quote: None,
                        source_ref: json!({}),
                    },
                    T,
                )?);
            }
            let confirmed: Vec<i64> = confirmed.iter().map(|i| ids[*i]).collect();
            ProfileItemRepo::set_status(c, 1, &confirmed, &["pending"], "confirmed", T)?;
            Ok(ids)
        })
        .unwrap()
    }

    fn set_status(db: &Db, ids: &[i64], from: &[&str], to: &str) {
        db.with_conn_blocking(move |c| ProfileItemRepo::set_status(c, 1, ids, from, to, T)).unwrap();
    }

    fn view_of(db: &Db) -> Option<SummaryView> {
        db.with_conn_blocking(|c| summary_view(c, 1)).unwrap()
    }

    #[test]
    fn summary_derives_skills_years_and_education_from_confirmed_items_only() {
        let db = Db::open_in_memory().unwrap();
        let items = [
            ("skill", "Rust", json!({})),
            ("skill", "rust", json!({})),
            ("skill", "Tokio", json!({})),
            ("education", "本科 · 计算机科学", json!({ "school": "某大学", "degree": "本科" })),
            ("education", "硕士", json!({ "degree": "硕士" })),
            ("experience", "某公司 · 后端", json!({ "start": "2019-07", "end": "2024-06" })),
            ("experience", "另一家公司", json!({ "start": "2024/07", "end": "至今" })),
            ("cert", "CET-6", json!({})),
            ("basic_info", "张三", json!({ "years": "8" })),
            ("summary", "评价", json!({})),
        ];
        // 只有前 7 项已确认：技能去重、学历取最高、年限 = 60 个月（2019-07..2024-06）+「至今」一段；basic_info 未确认不参与
        seed(&db, &items, &[0, 1, 2, 3, 4, 5, 6]);
        let view = view_of(&db).expect("有已确认项");
        assert_eq!(view.counts, ProfileCounts { pending: 3, confirmed: 7, rejected: 0 });
        assert_eq!(view.skills, ["Rust", "Tokio"]);
        assert_eq!(view.education, Some(Education { level: 4, label: "硕士" }));
        let months = 60 + (now_index() - (2024 * 12 + 7) + 1);
        assert_eq!(view.years, Some(round1(months as f64 / 12.0)));
        assert_eq!(view.source_item_ids, [1, 3, 4, 5, 6, 7]);
        assert_eq!(view.summary().unwrap().education, Some(4));

        // basic_info.years 优先于经历求和（basic_info 是第 9 项，id = 9）
        set_status(&db, &[9], &["pending"], "confirmed");
        let view = view_of(&db).unwrap();
        assert_eq!((view.years, view.source_item_ids.last()), (Some(8.0), Some(&9)));
        assert_eq!(view.counts.confirmed, 8);

        // 全部拒绝 → None；只剩不贡献摘要的项（证书，id = 8）→ 视图存在但画像为 None
        let all: Vec<i64> = (1..=9).collect();
        set_status(&db, &all, &["pending", "confirmed"], "rejected");
        assert!(view_of(&db).is_none());
        set_status(&db, &[8, 9], &["rejected"], "pending");
        assert!(view_of(&db).is_none());
        set_status(&db, &[8], &["pending"], "confirmed");
        let view = view_of(&db).unwrap();
        assert_eq!((view.counts.confirmed, view.source_item_ids.len()), (1, 0));
        assert!(view.summary().is_none());
        assert!(db.with_conn_blocking(|c| confirmed_summary(c, 1)).unwrap().is_none());
        assert!(db.with_conn_blocking(|c| confirmed_summary(c, 2)).unwrap().is_none());
        assert!(db.with_conn_blocking(|c| summary_view(c, 2)).unwrap().is_none());
    }

    #[test]
    fn years_fall_back_to_experience_months() {
        let db = Db::open_in_memory().unwrap();
        let items = [
            ("experience", "a", json!({ "start": "2022-03", "end": "2024-02" })), // 24 个月
            ("experience", "b", json!({ "start": "2024-03-01", "end": "2024-05-15" })), // 3 个月（带日也按月）
            ("experience", "倒置", json!({ "start": "2024-05", "end": "2024-01" })), // 倒置，跳过
            ("experience", "缺起始", json!({ "end": "2024-01" })),                // 跳过
            ("experience", "无法识别", json!({ "start": "前年", "end": "去年" })), // 跳过
        ];
        seed(&db, &items, &[0, 1, 2, 3, 4]);
        let view = view_of(&db).unwrap();
        assert_eq!(view.years, Some(2.3));
        assert_eq!(view.source_item_ids, [1, 2]);
        assert!(view.skills.is_empty() && view.education.is_none());
        assert_eq!(view.summary().unwrap().years, Some(2.3));
    }

    #[test]
    fn span_months_handles_ongoing_and_bad_input() {
        let index = |y: i64, m: i64| y * 12 + m;
        assert_eq!(span_months(Some(&json!("2024-01")), Some(&json!("2024-12"))), Some(12));
        // 结束早于起始（倒置）→ 不算一段经历
        assert_eq!(span_months(Some(&json!("2024-01")), Some(&json!("2023-12"))), None);
        let ongoing = (now_index() - index(2024, 1) + 1) as u32;
        // 至今 / 空 / null / 缺省 → 当前月
        for end in [json!("至今"), json!(" "), json!(null), json!("Present")] {
            assert_eq!(span_months(Some(&json!("2024-01")), Some(&end)), Some(ongoing), "{end}");
        }
        assert_eq!(span_months(Some(&json!("2024-01")), None), Some(ongoing));
        // 无法识别的结束时间不是「至今」；起始无法识别 → None
        assert_eq!(span_months(Some(&json!("2024-01")), Some(&json!("明年"))), None);
        assert_eq!(span_months(Some(&json!("去年")), Some(&json!("2024-01"))), None);
        assert_eq!(span_months(None, None), None);
        for bad in ["2101-01", "1969-12", "2024-13", "2024-00", "abc", "2024"] {
            assert_eq!(month_index(Some(&json!(bad))), None, "{bad}");
            assert_eq!(month_index(Some(&json!(2024))), None);
        }
        assert_eq!(month_index(Some(&json!("2024-06-15"))), Some(index(2024, 6)));
        assert_eq!(month_index(Some(&json!(" 2024/6 "))), Some(index(2024, 6)));
    }
}
