//! 方向采集配置（PRD F-02-02、ARCH §10.2 `projects.config_json`）：关键词、城市、筛选条件、数量上限、最低薪资、黑名单。
//!
//! 只有 [`KNOWN_KEYS`] 这 6 个顶层键参与校验，其余顶层键原样保留。写入语义为 PATCH：请求体里没出现的键沿用
//! 已保存值，首次写入时其余键补默认值；嵌套对象（`filters` / `limits` / `blacklist`）同样按键合并，值为 `null`
//! 表示恢复默认。空配置合法（新建方向即为此状态），启动采集时才要求关键词与城市非空（[`validate_for_start`]）。

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::zhipin::cities;
use crate::zhipin::filters;

/// 已知顶层键；`to_value` 只输出这 6 个键，其余键由 [`merge_patch`] 原样透传。
pub const KNOWN_KEYS: [&str; 6] = ["keywords", "cities", "filters", "limits", "min_salary", "blacklist"];

pub const MAX_KEYWORDS: usize = 10;
/// 关键词字符数范围（BossFlow `_normalize_keyword`）。
pub const KEYWORD_CHARS: (usize, usize) = (2, 24);
pub const MAX_CITIES: usize = 10;
pub const NEW_JOB_TARGET_RANGE: (u32, u32) = (1, 200);
pub const MAX_JOBS_RANGE: (u32, u32) = (1, 500);
pub const MAX_SCROLLS_RANGE: (u32, u32) = (1, 100);
/// 最低薪资上限（K/月）。
pub const MAX_MIN_SALARY_K: f64 = 200.0;
pub const MAX_BLACKLIST_ITEMS: usize = 50;
pub const BLACKLIST_KEYWORD_CHARS: (usize, usize) = (1, 24);
pub const BLACKLIST_COMPANY_CHARS: (usize, usize) = (1, 60);

/// 筛选字段键（camelCase，即搜索页 URL 参数名），顺序同 ARCH §10.2。
pub const FILTER_KEYS: [&str; 8] = ["position", "jobType", "salary", "experience", "degree", "industry", "scale", "stage"];

/// 字段级校验错误：`field` 为点路径（如 `keywords[2]`、`cities.上海`、`limits.max_jobs`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldError {
    pub field: String,
    pub message: String,
}

/// 解析时「键缺失」的占位值。
static NULL: Value = Value::Null;

impl FieldError {
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct CollectionConfig {
    /// 搜索关键词，已规范化去重。
    pub keywords: Vec<String>,
    /// 城市名 → BOSS 城市码（只含码表内城市）。
    pub cities: BTreeMap<String, i64>,
    pub filters: Filters,
    pub limits: Limits,
    /// 最低月薪（K）；`None` 不限。
    pub min_salary: Option<f64>,
    pub blacklist: Blacklist,
}

/// 筛选条件：每项为空串（不限）或 BOSS 筛选项代码（纯数字串）。
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Filters {
    pub position: String,
    pub job_type: String,
    pub salary: String,
    pub experience: String,
    pub degree: String,
    pub industry: String,
    pub scale: String,
    pub stage: String,
}

impl Filters {
    /// 按 [`FILTER_KEYS`] 中的键读取选项代码。
    pub fn get(&self, key: &str) -> Option<&str> {
        match key {
            "position" => Some(&self.position),
            "jobType" => Some(&self.job_type),
            "salary" => Some(&self.salary),
            "experience" => Some(&self.experience),
            "degree" => Some(&self.degree),
            "industry" => Some(&self.industry),
            "scale" => Some(&self.scale),
            "stage" => Some(&self.stage),
            _ => None,
        }
    }

    pub fn is_empty(&self) -> bool {
        FILTER_KEYS.iter().all(|k| self.get(k).is_some_and(|v| v.is_empty()))
    }
}

/// 数量上限（PRD F-02-02）：每次新增目标数、最大岗位数、最大滚动次数。
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(default)]
pub struct Limits {
    pub new_job_target: u32,
    pub max_jobs: u32,
    pub max_scrolls: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            new_job_target: 40,
            max_jobs: 100,
            max_scrolls: 30,
        }
    }
}

/// 黑名单：关键词匹配岗位名，公司名匹配公司。
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct Blacklist {
    pub keywords: Vec<String>,
    pub companies: Vec<String>,
}

/// [`merge_patch`] 的结果：校验后的配置与应写回 `config_json` 的规范化 JSON（含透传的未知键）。
#[derive(Debug, Clone, PartialEq)]
pub struct Merged {
    pub config: CollectionConfig,
    pub json: Value,
}

/// 规范化为 sidecar / 存储共用的 JSON 形态。
pub fn to_value(cfg: &CollectionConfig) -> Value {
    json!({
        "keywords": cfg.keywords,
        "cities": cfg.cities,
        "filters": sidecar_filters(&cfg.filters),
        "limits": sidecar_limits(&cfg.limits),
        "min_salary": cfg.min_salary,
        "blacklist": {
            "keywords": cfg.blacklist.keywords,
            "companies": cfg.blacklist.companies,
        },
    })
}

/// `collect` 命令的 `filters{}`（camelCase 键，值为代码串）。
pub fn sidecar_filters(f: &Filters) -> Value {
    json!({
        "position": f.position,
        "jobType": f.job_type,
        "salary": f.salary,
        "experience": f.experience,
        "degree": f.degree,
        "industry": f.industry,
        "scale": f.scale,
        "stage": f.stage,
    })
}

/// `collect` 命令的 `limits{}`。
pub fn sidecar_limits(l: &Limits) -> Value {
    json!({
        "new_job_target": l.new_job_target,
        "max_jobs": l.max_jobs,
        "max_scrolls": l.max_scrolls,
    })
}

/// 结构校验（不含「非空」要求）：等价于把配置序列化后再解析一遍。
pub fn validate(cfg: &CollectionConfig) -> Result<(), Vec<FieldError>> {
    from_value(&to_value(cfg)).map(|_| ())
}

/// 启动采集前的校验：结构合法且关键词、城市均非空。
pub fn validate_for_start(cfg: &CollectionConfig) -> Result<(), Vec<FieldError>> {
    let mut errors = validate(cfg).err().unwrap_or_default();
    if cfg.keywords.is_empty() {
        errors.push(FieldError::new("keywords", "启动采集前至少配置 1 个关键词"));
    }
    if cfg.cities.is_empty() {
        errors.push(FieldError::new("cities", "启动采集前至少选择 1 个城市"));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// 从任意 JSON 解析配置；类型或取值不合法的项逐条报错。
pub fn from_value(v: &Value) -> Result<CollectionConfig, Vec<FieldError>> {
    let mut p = Parse::default();
    if !v.is_object() && !v.is_null() {
        p.err("config", "采集配置必须是 JSON 对象");
        return Err(p.errors);
    }
    let empty = Map::new();
    let m = v.as_object().unwrap_or(&empty);
    let get = |key: &str| m.get(key).unwrap_or(&NULL);
    let cfg = CollectionConfig {
        keywords: p.string_list(get("keywords"), "keywords", MAX_KEYWORDS, KEYWORD_CHARS),
        cities: p.cities(get("cities")),
        filters: p.filters(get("filters")),
        limits: p.limits(get("limits")),
        min_salary: p.min_salary(get("min_salary")),
        blacklist: p.blacklist(get("blacklist")),
    };
    if p.errors.is_empty() {
        Ok(cfg)
    } else {
        Err(p.errors)
    }
}

/// 读取已存储的配置：不合法时退回默认值（入库前已经校验，这里只防御手工改库）。
pub fn parse_lenient(v: &Value) -> CollectionConfig {
    from_value(v).unwrap_or_default()
}

/// 同 [`parse_lenient`]，输入为 `projects.config_json` 原文；非法 JSON 视为空配置。
pub fn parse_lenient_json(json: &str) -> CollectionConfig {
    serde_json::from_str(json).map(|v| parse_lenient(&v)).unwrap_or_default()
}

/// PATCH 合并：默认值 ← 已保存配置 ← 请求体（对象按键递归合并，数组与标量整体替换），校验后返回。
pub fn merge_patch(existing: &Value, patch: &Value) -> Result<Merged, Vec<FieldError>> {
    if !patch.is_object() {
        return Err(vec![FieldError::new("config", "采集配置必须是 JSON 对象")]);
    }
    if !existing.is_object() && !existing.is_null() {
        return Err(vec![FieldError::new("config", "已保存的采集配置不是 JSON 对象")]);
    }
    let mut merged = to_value(&CollectionConfig::default());
    deep_merge(&mut merged, existing);
    deep_merge(&mut merged, patch);
    let config = from_value(&merged)?;
    let mut json = to_value(&config);
    if let (Some(dst), Some(src)) = (json.as_object_mut(), merged.as_object()) {
        for (k, v) in src {
            if !KNOWN_KEYS.contains(&k.as_str()) {
                dst.insert(k.clone(), v.clone());
            }
        }
    }
    Ok(Merged { config, json })
}

fn deep_merge(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(k) {
                    Some(slot) if slot.is_object() && v.is_object() => deep_merge(slot, v),
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (base, overlay) => *base = overlay.clone(),
    }
}

/// 关键词规范化（BossFlow `_normalize_keyword`）：全角空格 / 括号转半角，连续空白压成一个空格。
pub fn normalize_keyword(raw: &str) -> String {
    raw.replace('　', " ")
        .replace('（', "(")
        .replace('）', ")")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// 黑名单命中：不区分大小写的子串匹配；返回命中的词。
pub fn blacklist_hit<'a>(cfg: &'a CollectionConfig, title: &str, company: &str) -> Option<&'a str> {
    let title = title.to_lowercase();
    let company = company.to_lowercase();
    cfg.blacklist
        .keywords
        .iter()
        .find(|k| title.contains(&k.to_lowercase()))
        .or_else(|| cfg.blacklist.companies.iter().find(|c| company.contains(&c.to_lowercase())))
        .map(String::as_str)
}

/// `AGENTS.md` 的「采集方向」段（含标题），让 Agent 知道当前方向的采集口径与尚缺的配置。
pub fn agents_md_section(cfg: &CollectionConfig) -> String {
    let mut lines = vec!["## 采集方向".to_owned(), String::new()];
    if cfg.keywords.is_empty() && cfg.cities.is_empty() {
        lines.push(
            "尚未配置采集关键词与城市。用户要求采集岗位时，先用 `update_project_config` 写入关键词与城市（需用户确认），\
             再调用 `start_collection`。"
                .to_owned(),
        );
        return lines.join("\n");
    }
    lines.push(format!("- 关键词：{}", cfg.keywords.join("、")));
    lines.push(format!("- 城市：{}", cfg.cities.keys().cloned().collect::<Vec<_>>().join("、")));
    let active: Vec<String> = FILTER_KEYS
        .iter()
        .filter_map(|key| {
            let code = cfg.filters.get(key)?;
            if code.is_empty() {
                return None;
            }
            let label = filters::builtin_option_label(key, code).map_or_else(|| format!("代码 {code}"), str::to_owned);
            let field = filters::BUILTIN_FIELDS.iter().find(|f| f.key == *key).map_or(*key, |f| f.label);
            Some(format!("{field} {label}"))
        })
        .collect();
    if active.is_empty() {
        lines.push("- 筛选条件：不限".to_owned());
    } else {
        lines.push(format!("- 筛选条件：{}", active.join("；")));
    }
    lines.push(format!(
        "- 数量上限：每次新增目标 {} 条、最多 {} 个岗位、最多 {} 屏",
        cfg.limits.new_job_target, cfg.limits.max_jobs, cfg.limits.max_scrolls
    ));
    match cfg.min_salary {
        Some(k) => lines.push(format!("- 最低薪资：{k}K/月")),
        None => lines.push("- 最低薪资：不限".to_owned()),
    }
    let bl = &cfg.blacklist;
    if bl.keywords.is_empty() && bl.companies.is_empty() {
        lines.push("- 黑名单：无".to_owned());
    } else {
        let mut parts = Vec::new();
        if !bl.keywords.is_empty() {
            parts.push(format!("关键词 {}", bl.keywords.join("、")));
        }
        if !bl.companies.is_empty() {
            parts.push(format!("公司 {}", bl.companies.join("、")));
        }
        lines.push(format!("- 黑名单：{}", parts.join("；")));
    }
    let mut missing = Vec::new();
    if cfg.keywords.is_empty() {
        missing.push("关键词");
    }
    if cfg.cities.is_empty() {
        missing.push("城市");
    }
    if !missing.is_empty() {
        lines.push(format!(
            "- 注意：尚未配置{}，启动采集前需用 `update_project_config` 补齐（需用户确认）",
            missing.join("、")
        ));
    }
    lines.join("\n")
}

/// 逐字段解析器：类型 / 取值错误累积到 `errors`，其余字段继续解析，便于一次返回全部问题。
#[derive(Default)]
struct Parse {
    errors: Vec<FieldError>,
}

impl Parse {
    fn err(&mut self, field: impl Into<String>, message: impl Into<String>) {
        self.errors.push(FieldError::new(field, message));
    }

    fn string_list(&mut self, v: &Value, field: &str, max_items: usize, (lo, hi): (usize, usize)) -> Vec<String> {
        if v.is_null() {
            return Vec::new();
        }
        let Some(items) = v.as_array() else {
            self.err(field, "必须是字符串数组");
            return Vec::new();
        };
        let mut out: Vec<String> = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let at = format!("{field}[{i}]");
            let Some(s) = item.as_str() else {
                self.err(at, "必须是字符串");
                continue;
            };
            let s = normalize_keyword(s);
            if s.is_empty() {
                self.err(at, "不能为空");
                continue;
            }
            if s.chars().any(char::is_control) {
                self.err(at, "不能包含控制字符");
                continue;
            }
            let n = s.chars().count();
            if !(lo..=hi).contains(&n) {
                self.err(at, format!("长度需在 {lo}–{hi} 个字符之间"));
                continue;
            }
            if !out.contains(&s) {
                out.push(s);
            }
        }
        if out.len() > max_items {
            self.err(field, format!("最多 {max_items} 项"));
        }
        out
    }

    /// 城市：`{名: 码}` 对象或 `[{name, code}]` 数组；名须在码表内且码与表一致，结果统一为对象形态。
    fn cities(&mut self, v: &Value) -> BTreeMap<String, i64> {
        let mut out = BTreeMap::new();
        let mut check = |p: &mut Self, at: String, name: &str, code: &Value| {
            let name = name.trim();
            match cities::city_code(name) {
                None => p.err(at, "不在城市码表内"),
                Some(expected) => {
                    let given = code
                        .as_i64()
                        .or_else(|| code.as_str().and_then(|s| s.trim().parse::<i64>().ok()));
                    match given {
                        Some(c) if c == expected => {
                            out.insert(name.to_owned(), expected);
                        }
                        Some(c) => p.err(at, format!("城市码应为 {expected}（收到 {c}）")),
                        None => p.err(at, "城市码必须是整数"),
                    }
                }
            }
        };
        match v {
            Value::Null => {}
            Value::Object(m) => {
                for (name, code) in m {
                    check(self, format!("cities.{name}"), name, code);
                }
            }
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
                    check(self, format!("cities[{i}]"), name, item.get("code").unwrap_or(&Value::Null));
                }
            }
            _ => self.err("cities", "必须是 {城市名: 城市码} 对象"),
        }
        if out.len() > MAX_CITIES {
            self.err("cities", format!("最多 {MAX_CITIES} 个城市"));
        }
        out
    }

    /// 筛选项代码：空串（不限）或纯数字串；数字也接受并转为字符串。
    fn code(&mut self, v: &Value, field: &str) -> String {
        match v {
            Value::Null => String::new(),
            Value::String(s) => {
                let s = s.trim();
                if s.is_empty() || s.chars().all(|c| c.is_ascii_digit()) {
                    s.to_owned()
                } else {
                    self.err(field, "必须是筛选项代码（纯数字）或空串");
                    String::new()
                }
            }
            Value::Number(n) => match n.as_u64() {
                Some(u) => u.to_string(),
                None => {
                    self.err(field, "必须是筛选项代码（纯数字）或空串");
                    String::new()
                }
            },
            _ => {
                self.err(field, "必须是筛选项代码（纯数字）或空串");
                String::new()
            }
        }
    }

    fn filters(&mut self, v: &Value) -> Filters {
        let mut f = Filters::default();
        if v.is_null() {
            return f;
        }
        let Some(m) = v.as_object() else {
            self.err("filters", "必须是对象");
            return f;
        };
        macro_rules! take {
            ($field:ident, $key:literal) => {
                if let Some(x) = m.get($key) {
                    f.$field = self.code(x, concat!("filters.", $key));
                }
            };
        }
        take!(position, "position");
        take!(job_type, "jobType");
        take!(salary, "salary");
        take!(experience, "experience");
        take!(degree, "degree");
        take!(industry, "industry");
        take!(scale, "scale");
        take!(stage, "stage");
        f
    }

    fn limits(&mut self, v: &Value) -> Limits {
        let mut l = Limits::default();
        if v.is_null() {
            return l;
        }
        let Some(m) = v.as_object() else {
            self.err("limits", "必须是对象");
            return l;
        };
        if let Some(x) = m.get("new_job_target") {
            l.new_job_target = self.u32_in(x, "limits.new_job_target", NEW_JOB_TARGET_RANGE).unwrap_or(l.new_job_target);
        }
        if let Some(x) = m.get("max_jobs") {
            l.max_jobs = self.u32_in(x, "limits.max_jobs", MAX_JOBS_RANGE).unwrap_or(l.max_jobs);
        }
        if let Some(x) = m.get("max_scrolls") {
            l.max_scrolls = self.u32_in(x, "limits.max_scrolls", MAX_SCROLLS_RANGE).unwrap_or(l.max_scrolls);
        }
        l
    }

    /// 正整数（数字或数字串）；`null` 表示沿用默认值。
    fn u32_in(&mut self, v: &Value, field: &str, (lo, hi): (u32, u32)) -> Option<u32> {
        if v.is_null() {
            return None;
        }
        let parsed = match v {
            Value::Number(n) => n.as_u64().and_then(|u| u32::try_from(u).ok()),
            Value::String(s) => s.trim().parse::<u32>().ok(),
            _ => None,
        };
        match parsed {
            Some(x) if (lo..=hi).contains(&x) => Some(x),
            Some(x) => {
                self.err(field, format!("需在 {lo}–{hi} 之间（收到 {x}）"));
                None
            }
            None => {
                self.err(field, "必须是正整数");
                None
            }
        }
    }

    /// 最低薪资（K）：`null` / `0` 表示不限。
    fn min_salary(&mut self, v: &Value) -> Option<f64> {
        if v.is_null() {
            return None;
        }
        let parsed = match v {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        };
        match parsed {
            None => {
                self.err("min_salary", "必须是数字（单位 K/月）");
                None
            }
            Some(0.0) => None,
            Some(x) if x.is_finite() && (0.0..=MAX_MIN_SALARY_K).contains(&x) => Some(x),
            Some(x) => {
                self.err("min_salary", format!("需在 0–{MAX_MIN_SALARY_K} 之间（单位 K/月，收到 {x}）"));
                None
            }
        }
    }

    fn blacklist(&mut self, v: &Value) -> Blacklist {
        let mut b = Blacklist::default();
        if v.is_null() {
            return b;
        }
        let Some(m) = v.as_object() else {
            self.err("blacklist", "必须是对象");
            return b;
        };
        b.keywords = self.string_list(
            m.get("keywords").unwrap_or(&NULL),
            "blacklist.keywords",
            MAX_BLACKLIST_ITEMS,
            BLACKLIST_KEYWORD_CHARS,
        );
        b.companies = self.string_list(
            m.get("companies").unwrap_or(&NULL),
            "blacklist.companies",
            MAX_BLACKLIST_ITEMS,
            BLACKLIST_COMPANY_CHARS,
        );
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        json!({
            "keywords": ["Rust", "后端开发"],
            "cities": { "上海": 101020100, "杭州": "101210100" },
            "filters": { "salary": "405", "experience": 104 },
            "limits": { "new_job_target": 20 },
            "min_salary": 15,
            "blacklist": { "keywords": ["外包"], "companies": ["某公司"] }
        })
    }

    fn err_fields(v: &Value) -> Vec<String> {
        from_value(v).err().unwrap_or_default().into_iter().map(|e| e.field).collect()
    }

    #[test]
    fn defaults_are_empty_but_limits_filled() {
        let cfg = CollectionConfig::default();
        assert!(cfg.keywords.is_empty() && cfg.cities.is_empty());
        assert_eq!(cfg.limits, Limits { new_job_target: 40, max_jobs: 100, max_scrolls: 30 });
        assert_eq!(cfg.min_salary, None);
        assert!(validate(&cfg).is_ok());
        let e = validate_for_start(&cfg).unwrap_err();
        assert_eq!(e.iter().map(|e| e.field.as_str()).collect::<Vec<_>>(), ["keywords", "cities"]);
    }

    #[test]
    fn full_sample_parses_and_normalizes() {
        let cfg = from_value(&sample()).unwrap();
        assert_eq!(cfg.keywords, ["Rust", "后端开发"]);
        assert_eq!(cfg.cities.get("上海"), Some(&101020100));
        assert_eq!(cfg.cities.get("杭州"), Some(&101210100));
        // 数字代码转为字符串；缺省筛选为空
        assert_eq!(cfg.filters.salary, "405");
        assert_eq!(cfg.filters.experience, "104");
        assert_eq!(cfg.filters.degree, "");
        // 缺省上限补默认值
        assert_eq!(cfg.limits, Limits { new_job_target: 20, max_jobs: 100, max_scrolls: 30 });
        assert_eq!(cfg.min_salary, Some(15.0));
        assert_eq!(cfg.blacklist.companies, ["某公司"]);
        assert_eq!(to_value(&cfg)["filters"]["jobType"], "");
        assert_eq!(to_value(&cfg)["limits"]["max_scrolls"], 30);
        assert_eq!(validate_for_start(&cfg), Ok(()));
    }

    #[test]
    fn non_object_is_rejected() {
        assert_eq!(err_fields(&json!([])), ["config"]);
        assert_eq!(err_fields(&json!("x")), ["config"]);
        assert!(from_value(&Value::Null).unwrap().keywords.is_empty());
        assert_eq!(parse_lenient(&json!(7)), CollectionConfig::default());
    }

    #[test]
    fn keywords_are_normalized_deduped_and_bounded() {
        let cfg = from_value(&json!({ "keywords": [" Rust　开发 ", "Rust 开发", "（后端）"] })).unwrap();
        assert_eq!(cfg.keywords, ["Rust 开发", "(后端)"]);
        let errs = from_value(&json!({
            "keywords": [" Rust　开发 ", "Rust 开发", "（后端）", "a", "这个关键词实在是太长了超过二十四个字符肯定不行的话说", "", 42]
        }))
        .err()
        .unwrap();
        let fields: Vec<String> = errs.iter().map(|e| e.field.clone()).collect();
        assert_eq!(fields, ["keywords[3]", "keywords[4]", "keywords[5]", "keywords[6]"]);
        // 恰好 24 字合法
        let exact = "一二三四五六七八九十一二三四五六七八九十零一二三";
        assert_eq!(exact.chars().count(), 24);
        assert!(from_value(&json!({ "keywords": [exact] })).is_ok());
        // 超过 10 个
        let many: Vec<String> = (0..11).map(|i| format!("关键词{i}")).collect();
        let e = from_value(&json!({ "keywords": many })).unwrap_err();
        assert_eq!(e[0].field, "keywords");
    }

    #[test]
    fn cities_accept_object_or_array_and_reject_unknown() {
        let arr = from_value(&json!({ "cities": [{ "name": "上海", "code": 101020100 }, { "name": "杭州", "code": "101210100" }] })).unwrap();
        assert_eq!(arr.cities.len(), 2);
        // 对象键按 serde_json 的字节序遍历：全国 < 杭州 < 苏州市
        let e = from_value(&json!({ "cities": { "上海": 101020100, "苏州市": 101190400, "杭州": 1, "全国": "x" } })).unwrap_err();
        assert_eq!(
            e.iter().map(|e| (e.field.as_str(), e.message.as_str())).collect::<Vec<_>>(),
            [
                ("cities.全国", "城市码必须是整数"),
                ("cities.杭州", "城市码应为 101210100（收到 1）"),
                ("cities.苏州市", "不在城市码表内"),
            ]
        );
        assert_eq!(from_value(&json!({ "cities": { "全国": 100010000 } })).unwrap().cities.get("全国"), Some(&100010000));
        assert_eq!(err_fields(&json!({ "cities": "上海" })), ["cities"]);
        let many: Vec<Value> = cities::CITIES.iter().take(11).map(|c| json!({ "name": c.name, "code": c.code })).collect();
        let e = from_value(&json!({ "cities": many })).unwrap_err();
        assert_eq!(e[0].field, "cities");
    }

    #[test]
    fn filters_must_be_digit_codes() {
        let cfg = from_value(&json!({ "filters": { "salary": " 405 ", "jobType": 1901, "scale": "", "nope": "1" } })).unwrap();
        assert_eq!(cfg.filters.salary, "405");
        assert_eq!(cfg.filters.job_type, "1901");
        assert!(!cfg.filters.is_empty());
        assert_eq!(err_fields(&json!({ "filters": { "salary": "4a5", "degree": 1.5, "stage": true } })), ["filters.salary", "filters.degree", "filters.stage"]);
        assert_eq!(err_fields(&json!({ "filters": [] })), ["filters"]);
        assert_eq!(from_value(&json!({ "filters": null })).unwrap().filters, Filters::default());
    }

    #[test]
    fn limits_are_range_checked() {
        assert!(from_value(&json!({ "limits": { "new_job_target": 1, "max_jobs": 500, "max_scrolls": "100" } })).is_ok());
        let e = from_value(&json!({ "limits": { "new_job_target": 0, "max_jobs": 501, "max_scrolls": 1.5 } })).unwrap_err();
        assert_eq!(
            e.iter().map(|e| (e.field.as_str(), e.message.as_str())).collect::<Vec<_>>(),
            [("limits.new_job_target", "需在 1–200 之间（收到 0）"), ("limits.max_jobs", "需在 1–500 之间（收到 501）"), ("limits.max_scrolls", "必须是正整数")]
        );
        assert_eq!(err_fields(&json!({ "limits": 30 })), ["limits"]);
    }

    #[test]
    fn min_salary_zero_means_unlimited() {
        assert_eq!(from_value(&json!({ "min_salary": 0 })).unwrap().min_salary, None);
        assert_eq!(from_value(&json!({ "min_salary": "12.5" })).unwrap().min_salary, Some(12.5));
        let e = from_value(&json!({ "min_salary": -1 })).unwrap_err();
        assert_eq!(e[0].field, "min_salary");
        assert_eq!(err_fields(&json!({ "min_salary": "高" })), ["min_salary"]);
    }

    #[test]
    fn blacklist_lists_are_bounded() {
        let many: Vec<String> = (0..51).map(|i| format!("词{i}")).collect();
        assert_eq!(err_fields(&json!({ "blacklist": { "keywords": many, "companies": "x" } })), ["blacklist.keywords", "blacklist.companies"]);
        assert_eq!(err_fields(&json!({ "blacklist": [] })), ["blacklist"]);
    }

    #[test]
    fn merge_patch_applies_patch_semantics_and_keeps_unknown_keys() {
        let existing = json!({ "keywords": ["Rust"], "cities": { "上海": 101020100 }, "filters": { "salary": "405" }, "custom": { "a": 1 }, "note": "x" });
        let patch = json!({ "keywords": ["Go"], "filters": { "experience": "104" }, "extra": true });
        let merged = merge_patch(&existing, &patch).unwrap();
        // 数组整体替换；嵌套对象按键合并；未触及的键沿用；默认值补齐
        assert_eq!(merged.config.keywords, ["Go"]);
        assert_eq!(merged.config.filters.salary, "405");
        assert_eq!(merged.config.filters.experience, "104");
        assert_eq!(merged.config.cities.get("上海"), Some(&101020100));
        assert_eq!(merged.config.limits.new_job_target, 40);
        // 未知顶层键来自已保存配置与请求体，原样保留
        assert_eq!(merged.json["custom"], json!({ "a": 1 }));
        assert_eq!(merged.json["note"], "x");
        assert_eq!(merged.json["extra"], true);
        // 已知键规范化：对象形态 + 全部键
        assert_eq!(merged.json["filters"]["position"], "");
        assert_eq!(merged.json["blacklist"], json!({ "keywords": [], "companies": [] }));
    }

    #[test]
    fn merge_patch_from_empty_project_config_and_null_reset() {
        let first = merge_patch(&json!({}), &json!({ "keywords": ["Rust"], "min_salary": 20 })).unwrap();
        assert_eq!(first.config.keywords, ["Rust"]);
        assert_eq!(first.config.min_salary, Some(20.0));
        assert!(merge_patch(&Value::Null, &json!({})).is_ok());
        // null 恢复默认 / 清空
        let reset = merge_patch(&first.json, &json!({ "keywords": null, "filters": null, "min_salary": null })).unwrap();
        assert!(reset.config.keywords.is_empty());
        assert_eq!(reset.config.filters, Filters::default());
        assert_eq!(reset.config.min_salary, None);
        // 非法补丁
        assert!(merge_patch(&json!({}), &json!([])).is_err());
        assert!(merge_patch(&json!("bad"), &json!({})).is_err());
        let e = merge_patch(&json!({}), &json!({ "limits": { "max_jobs": 0 } })).unwrap_err();
        assert_eq!(e[0].field, "limits.max_jobs");
    }

    #[test]
    fn blacklist_hit_is_case_insensitive_substring() {
        let cfg = from_value(&json!({ "blacklist": { "keywords": ["外包", "Java"], "companies": ["某某科技"] } })).unwrap();
        assert_eq!(blacklist_hit(&cfg, "资深java开发", "A 公司"), Some("Java"));
        assert_eq!(blacklist_hit(&cfg, "后端工程师", "某某科技有限公司"), Some("某某科技"));
        assert_eq!(blacklist_hit(&cfg, "后端工程师", "A 公司"), None);
    }

    #[test]
    fn agents_md_section_lists_direction_or_hints_to_configure() {
        let empty = agents_md_section(&CollectionConfig::default());
        assert!(empty.starts_with("## 采集方向\n"));
        assert!(empty.contains("update_project_config"));

        let text = agents_md_section(&from_value(&sample()).unwrap());
        assert!(text.contains("- 关键词：Rust、后端开发"));
        assert!(text.contains("- 城市：上海、杭州"));
        assert!(text.contains("薪资待遇 10-20K；工作经验 1-3年"));
        assert!(text.contains("每次新增目标 20 条、最多 100 个岗位、最多 30 屏"));
        assert!(text.contains("- 最低薪资：15K/月"));
        assert!(text.contains("黑名单：关键词 外包；公司 某公司"));

        let partial = agents_md_section(&from_value(&json!({ "keywords": ["Rust"], "filters": { "salary": "999" } })).unwrap());
        assert!(partial.contains("薪资待遇 代码 999"));
        assert!(partial.contains("- 筛选条件：薪资待遇 代码 999"));
        assert!(partial.contains("尚未配置城市"));
    }

    #[test]
    fn normalize_keyword_edge_cases() {
        assert_eq!(normalize_keyword("  AI　Agent（开发）  "), "AI Agent(开发)");
        assert_eq!(normalize_keyword("\t后端\n开发 "), "后端 开发");
        assert_eq!(normalize_keyword("   "), "");
    }
}
