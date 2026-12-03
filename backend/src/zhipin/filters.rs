//! 筛选项元数据（移植自 BossFlow `search_filter_service.py`）：8 个字段的内置选项 [`BUILTIN_FIELDS`]，
//! 以及 `GET /api/jobs/filters/meta` 的在线刷新 + 12 h 缓存（[`filter_meta`]）——在线失败时以内置表兜底，接口永远 200。
//! 内置表也用于把采集配置里的筛选项代码翻译成中文标签（`AGENTS.md` 采集方向段）。
//! 职位类型（`position`）与公司行业（`industry`）只有在线接口能给出，内置表只含「不限」。

use serde::Serialize;
use serde_json::{json, Value};
use time::OffsetDateTime;

use crate::state::AppState;
use crate::storage::repos::settings::SettingsRepo;
use crate::util::now_iso;
use crate::zhipin::cities::city_options;
use crate::zhipin::cookies::parse_iso;
use crate::zhipin::http::ZhipinClient;

/// 一个筛选项：`value` 为空串表示「不限」。
pub struct OptionMeta {
    pub value: &'static str,
    pub label: &'static str,
}

/// 一个筛选字段：键名即搜索页 URL 参数名。
pub struct FieldMeta {
    pub key: &'static str,
    pub label: &'static str,
    pub options: &'static [OptionMeta],
}

const ANY: OptionMeta = OptionMeta { value: "", label: "不限" };

macro_rules! options {
    ($($value:expr => $label:expr),* $(,)?) => {
        &[ANY $(, OptionMeta { value: $value, label: $label })*]
    };
}

/// 内置字段表；顺序即界面展示顺序。
pub const BUILTIN_FIELDS: &[FieldMeta] = &[
    FieldMeta {
        key: "position",
        label: "职位类型",
        options: options!(),
    },
    FieldMeta {
        key: "jobType",
        label: "求职类型",
        options: options!(
            "1901" => "全职",
            "1903" => "兼职",
        ),
    },
    FieldMeta {
        key: "salary",
        label: "薪资待遇",
        options: options!(
            "402" => "3K以下",
            "403" => "3-5K",
            "404" => "5-10K",
            "405" => "10-20K",
            "406" => "20-50K",
            "407" => "50K以上",
        ),
    },
    FieldMeta {
        key: "experience",
        label: "工作经验",
        options: options!(
            "108" => "在校生",
            "102" => "应届生",
            "101" => "经验不限",
            "103" => "1年以内",
            "104" => "1-3年",
            "105" => "3-5年",
            "106" => "5-10年",
            "107" => "10年以上",
        ),
    },
    FieldMeta {
        key: "degree",
        label: "学历要求",
        options: options!(
            "209" => "初中及以下",
            "208" => "中专/中技",
            "206" => "高中",
            "202" => "大专",
            "203" => "本科",
            "204" => "硕士",
            "205" => "博士",
        ),
    },
    FieldMeta {
        key: "industry",
        label: "公司行业",
        options: options!(),
    },
    FieldMeta {
        key: "scale",
        label: "公司规模",
        options: options!(
            "301" => "0-20人",
            "302" => "20-99人",
            "303" => "100-499人",
            "304" => "500-999人",
            "305" => "1000-9999人",
            "306" => "10000人以上",
        ),
    },
    FieldMeta {
        key: "stage",
        label: "融资阶段",
        options: options!(
            "801" => "未融资",
            "802" => "天使轮",
            "803" => "A轮",
            "804" => "B轮",
            "805" => "C轮",
            "806" => "D轮及以上",
            "807" => "已上市",
            "808" => "不需要融资",
        ),
    },
];

/// 内置元数据的 JSON 形态（与在线接口归一化后的结构一致）：
/// `{key: {label, options: [{value, label}]}}`。
pub fn builtin_fields() -> serde_json::Value {
    serde_json::Map::from_iter(
        BUILTIN_FIELDS
            .iter()
            .map(|f| {
                (
                    f.key.to_owned(),
                    serde_json::json!({
                        "label": f.label,
                        "options": f.options.iter().map(|o| serde_json::json!({ "value": o.value, "label": o.label })).collect::<Vec<_>>(),
                    }),
                )
            })
            .collect::<Vec<_>>(),
    )
    .into()
}

/// 字段的内置选项标签；空值 → 「不限」，未知字段或代码 → `None`。
pub fn builtin_option_label(field: &str, value: &str) -> Option<&'static str> {
    let field = BUILTIN_FIELDS.iter().find(|f| f.key == field)?;
    field.options.iter().find(|o| o.value == value).map(|o| o.label)
}

/// 字段全部内置选项的标签（供「可用选项」提示）；未知字段 → `None`。
pub fn builtin_option_labels(field: &str) -> Option<Vec<&'static str>> {
    BUILTIN_FIELDS.iter().find(|f| f.key == field).map(|f| f.options.iter().map(|o| o.label).collect())
}

/// 反查选项代码：空串 → `""`（不限）；纯数字串视为代码原样返回（在线接口的值不限于内置表）；
/// 否则按内置标签找代码；找不到 → `None`。
pub fn builtin_option_value(field: &str, label_or_code: &str) -> Option<String> {
    let s = label_or_code.trim();
    if s.is_empty() {
        return Some(String::new());
    }
    if s.chars().all(|c| c.is_ascii_digit()) {
        return Some(s.to_owned());
    }
    BUILTIN_FIELDS
        .iter()
        .find(|f| f.key == field)?
        .options
        .iter()
        .find(|o| o.label == s)
        .map(|o| o.value.to_owned())
}

/// 在线接口（公共 JSON，不需要登录态；BossFlow `search_filter_service.py`）。路径相对 [`crate::zhipin::http::BASE_URL`]。
pub const URL_CONDITIONS: &str = "/wapi/zpgeek/pc/all/filter/conditions.json";
pub const URL_POSITION: &str = "/wapi/zpCommon/data/position.json";
pub const URL_INDUSTRY: &str = "/wapi/zpCommon/data/industry.json";
pub const FILTER_REFERER: &str = "https://www.zhipin.com/web/geek/job";
/// 职位 / 行业树在数百 KB 量级；超过上限按失败处理（走兜底）。
pub const FILTER_MAX_BYTES: usize = 2 * 1024 * 1024;
/// 缓存有效期（与 BossFlow 一致）；两个设置键在 `api/rest/settings.rs` 列为服务端维护，不可经 PUT 改写。
pub const FILTER_TTL_SECS: i64 = 12 * 3600;
pub const KEY_FILTERS_META_JSON: &str = "filters.meta.cache_json";
pub const KEY_FILTERS_META_AT: &str = "filters.meta.fetched_at";
/// 单接口的树深度 / 选项总数 / 标签长度上限：响应来自外部，畸形数据不能撑爆界面与缓存。
const TREE_MAX_DEPTH: usize = 8;
const TREE_MAX_OPTIONS: usize = 2000;
const LABEL_MAX_CHARS: usize = 60;

/// `conditions.json` 的 `zpData` 键 → 筛选字段。
const CONDITION_FIELDS: [(&str, &str); 6] = [
    ("jobType", "jobTypeList"),
    ("salary", "salaryList"),
    ("experience", "experienceList"),
    ("degree", "degreeList"),
    ("scale", "scaleList"),
    ("stage", "stageList"),
];

pub const SOURCE_BOSS: &str = "boss";
pub const SOURCE_PARTIAL: &str = "partial";
pub const SOURCE_FALLBACK: &str = "fallback";

/// 在线响应归一化（入参为各接口的 `zpData`）：以内置表打底，在线成功的字段覆盖其 `options`（`label` 不变）；
/// 返回 `(fields, 成功的来源)`，来源 ∈ `conditions` / `position` / `industry`。
pub fn normalize(conditions: Option<&Value>, position: Option<&Value>, industry: Option<&Value>) -> (Value, Vec<&'static str>) {
    let mut fields = builtin_fields();
    let mut sources = Vec::new();
    let obj = fields.as_object_mut().expect("builtin fields is an object");
    if let Some(lists) = conditions.and_then(Value::as_object) {
        for (field, list_key) in CONDITION_FIELDS {
            if let Some(options) = condition_options(lists.get(list_key))
                && !options.is_empty()
                && let Some(f) = obj.get_mut(field)
            {
                f["options"] = Value::Array(options);
            }
        }
        sources.push("conditions");
    }
    for (field, data, source) in [("position", position, "position"), ("industry", industry, "industry")] {
        if let Some(data) = data
            && let Some(f) = obj.get_mut(field)
        {
            f["options"] = Value::Array(tree_options(data));
            sources.push(source);
        }
    }
    (fields, sources)
}

/// 来源数 → `boss`（三个都成功）/ `partial` / `fallback`。
fn source_of(sources: &[&'static str]) -> &'static str {
    match sources.len() {
        0 => SOURCE_FALLBACK,
        3 => SOURCE_BOSS,
        _ => SOURCE_PARTIAL,
    }
}

/// `code` 字段 → 文本（接口里数字与字符串混用）；`0` 视同缺失（BossFlow 的 `code or ""`）。
fn code_text(v: Option<&Value>) -> Option<String> {
    match v {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
    .filter(|s| !s.is_empty() && s != "0")
}

/// 条件列表 `[{code, name}]` → `[{value, label}]`：code `0` / 缺失 → 不限（`value: ""`）；`name` 为空的项跳过；
/// 非数字代码跳过（后面要拼进搜索 URL，只接受 BOSS 的数字代码）。
fn condition_options(items: Option<&Value>) -> Option<Vec<Value>> {
    let list = items?.as_array()?;
    Some(
        list.iter()
            .filter_map(|item| {
                let obj = item.as_object()?;
                let label = obj.get("name")?.as_str()?.trim();
                if label.is_empty() {
                    return None;
                }
                let value = code_text(obj.get("code"));
                match value.as_deref() {
                    None => Some(json!({ "value": "", "label": truncate(label, LABEL_MAX_CHARS) })),
                    Some(code) if code.len() <= 12 && code.bytes().all(|b| b.is_ascii_digit()) => Some(json!({ "value": code, "label": truncate(label, LABEL_MAX_CHARS) })),
                    _ => None,
                }
            })
            .collect(),
    )
}

/// 职位 / 行业树 → `[{value, label: "一级 / 二级 / …", group}]`，首项恒为「不限」；只收叶子节点（中间层不可直接选）。
fn tree_options(nodes: &Value) -> Vec<Value> {
    let mut out = vec![json!({ "value": "", "label": "不限" })];
    visit(nodes, &[], "", 0, &mut out);
    out
}

fn visit<'a>(nodes: &'a Value, path: &[&'a str], group: &str, depth: usize, out: &mut Vec<Value>) {
    if depth >= TREE_MAX_DEPTH || out.len() >= TREE_MAX_OPTIONS {
        return;
    }
    let Some(list) = nodes.as_array() else {
        return;
    };
    for item in list {
        if out.len() >= TREE_MAX_OPTIONS {
            break;
        }
        let Some(obj) = item.as_object() else {
            continue;
        };
        let name = obj.get("name").and_then(Value::as_str).map(str::trim).unwrap_or_default();
        let code = code_text(obj.get("code")).unwrap_or_default();
        // 空数组视同没有子节点（BossFlow 的 `if children:`）
        let children = obj.get("subLevelModelList").filter(|c| c.as_array().is_some_and(|a| !a.is_empty()));
        let mut next_path: Vec<&'a str> = path.to_vec();
        if !name.is_empty() {
            next_path.push(name);
        }
        let group = if group.is_empty() { name } else { group };
        let code_ok = !code.is_empty() && code.len() <= 12 && code.bytes().all(|b| b.is_ascii_digit());
        if children.is_none() && code_ok && !name.is_empty() {
            out.push(json!({ "value": code, "label": truncate(&next_path.join(" / "), LABEL_MAX_CHARS), "group": group }));
        }
        if let Some(children) = children {
            visit(children, &next_path, group, depth + 1, out);
        }
    }
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        s.chars().take(max_chars).collect()
    }
}

/// `GET /api/jobs/filters/meta` 的数据体（`cities` 来自内置码表，与在线结果无关）。
#[derive(Debug, Clone, Serialize)]
pub struct FilterMeta {
    /// `{key: {label, options: [{value, label, group?}]}}`，键序同 [`BUILTIN_FIELDS`]。
    pub fields: Value,
    pub cities: Vec<Value>,
    /// `boss`（三个接口都成功）/ `partial` / `fallback`（内置表）。
    pub source: &'static str,
    /// 当前 `fields` 的拉取时间；从未成功拉取过为 `null`。
    pub fetched_at: Option<String>,
    /// 本次直接取自缓存（未访问网络）。
    pub cached: bool,
    /// 缓存已过期但因刷新失败而继续使用。
    pub stale: bool,
}

/// 读缓存：`(fields, source, fetched_at)`；缓存不存在、损坏或读库失败都按「没有缓存」处理（只记日志）。
async fn read_cache(state: &AppState) -> Option<(Value, &'static str, String)> {
    let (json_key, at_key) = (KEY_FILTERS_META_JSON.to_owned(), KEY_FILTERS_META_AT.to_owned());
    let (cached, at) = state
        .db
        .with_conn(move |c| Ok((SettingsRepo::get(c, &json_key)?, SettingsRepo::get(c, &at_key)?)))
        .await
        .map_err(|e| tracing::warn!(error = %e, "filter meta cache read failed"))
        .ok()?;
    let cached: Value = serde_json::from_str(cached.as_deref()?).ok()?;
    let source = match cached.get("source").and_then(Value::as_str) {
        Some(SOURCE_BOSS) => SOURCE_BOSS,
        Some(SOURCE_PARTIAL) => SOURCE_PARTIAL,
        _ => return None,
    };
    let fields = cached.get("fields").cloned().filter(|f| f.is_object())?;
    Some((fields, source, at.unwrap_or_default()))
}

/// 写缓存；失败只记日志（下一次会再拉）。
async fn write_cache(state: &AppState, fields: &Value, source: &'static str, at: &str) {
    let body = json!({ "fields": fields, "source": source }).to_string();
    let (at, now) = (at.to_owned(), now_iso());
    let result = state
        .db
        .with_conn(move |c| {
            SettingsRepo::set(c, KEY_FILTERS_META_JSON, &body, &now)?;
            SettingsRepo::set(c, KEY_FILTERS_META_AT, &at, &now)
        })
        .await;
    if let Err(e) = result {
        tracing::warn!(error = %e, "filter meta cache write failed");
    }
}

fn cache_is_fresh(at: &str) -> bool {
    parse_iso(at).is_some_and(|t| (OffsetDateTime::now_utc() - t).whole_seconds() < FILTER_TTL_SECS)
}

/// 三个接口并发拉取（公共接口，不带 Cookie；读请求带重试，ADR-023），逐个归一化。
async fn fetch(client: &ZhipinClient) -> (Value, Vec<&'static str>) {
    let (conditions, position, industry) = tokio::join!(
        client.get_json_with_retry(URL_CONDITIONS, &[], None, FILTER_REFERER, FILTER_MAX_BYTES),
        client.get_json_with_retry(URL_POSITION, &[], None, FILTER_REFERER, FILTER_MAX_BYTES),
        client.get_json_with_retry(URL_INDUSTRY, &[], None, FILTER_REFERER, FILTER_MAX_BYTES),
    );
    normalize(zp_data(&conditions, "conditions"), zp_data(&position, "position"), zp_data(&industry, "industry"))
}

/// 成功的响应取 `zpData`；失败只记日志（不带 URL 与响应体）并按「该接口不可用」处理。
fn zp_data<'a>(result: &'a Result<Value, crate::error::AppError>, source: &'static str) -> Option<&'a Value> {
    match result {
        Ok(body) => body.get("zpData"),
        Err(e) => {
            tracing::warn!(error = %e, source, "filter metadata fetch failed");
            None
        }
    }
}

/// 筛选项元数据（`GET /api/jobs/filters/meta`）：缓存未过期且未强制刷新 → 直接返回缓存；否则在线拉取——
/// 成功 / 部分成功写缓存并返回；全部失败时有缓存就返回过期缓存（`stale: true`），没有缓存就返回内置表。
/// 本函数不返回错误：接口任何异常都退化为兜底，调用方恒 200。
pub async fn filter_meta(state: &AppState, force_refresh: bool) -> FilterMeta {
    let cached = read_cache(state).await;
    if !force_refresh
        && let Some((fields, source, at)) = &cached
        && cache_is_fresh(at)
    {
        return FilterMeta { fields: fields.clone(), cities: city_options(), source, fetched_at: (!at.is_empty()).then(|| at.clone()), cached: true, stale: false };
    }

    let (fields, sources) = fetch(&state.zhipin).await;
    let source = source_of(&sources);
    if source == SOURCE_FALLBACK {
        // 全部失败：过期缓存也比内置表更接近真实筛选项；没有缓存才退回内置表（且不把兜底写进缓存）
        return match cached {
            Some((fields, source, at)) => FilterMeta { fields, cities: city_options(), source, fetched_at: (!at.is_empty()).then_some(at), cached: true, stale: true },
            None => FilterMeta { fields, cities: city_options(), source, fetched_at: None, cached: false, stale: false },
        };
    }
    let at = now_iso();
    write_cache(state, &fields, source, &at).await;
    FilterMeta { fields, cities: city_options(), source, fetched_at: Some(at), cached: false, stale: false }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_fields_cover_eight_fields_with_unlimited_first() {
        let v = builtin_fields();
        for key in ["position", "jobType", "salary", "experience", "degree", "industry", "scale", "stage"] {
            let options = v[key]["options"].as_array().expect("options array");
            assert_eq!(options[0]["value"], "");
            assert_eq!(options[0]["label"], "不限");
        }
        assert_eq!(v["salary"]["options"].as_array().unwrap().len(), 7);
        assert_eq!(v.as_object().unwrap().len(), 8);
    }

    #[test]
    fn labels_resolve_for_known_codes_only() {
        assert_eq!(builtin_option_label("salary", "405"), Some("10-20K"));
        assert_eq!(builtin_option_label("experience", "104"), Some("1-3年"));
        assert_eq!(builtin_option_label("degree", ""), Some("不限"));
        assert_eq!(builtin_option_label("salary", "999"), None);
        assert_eq!(builtin_option_label("nope", "405"), None);
    }

    #[test]
    fn values_resolve_from_codes_labels_or_empty() {
        assert_eq!(builtin_option_value("salary", "20-50K").as_deref(), Some("406"));
        assert_eq!(builtin_option_value("degree", " 本科 ").as_deref(), Some("203"));
        assert_eq!(builtin_option_value("salary", "406").as_deref(), Some("406"));
        assert_eq!(builtin_option_value("salary", "").as_deref(), Some(""));
        assert_eq!(builtin_option_value("salary", "999").as_deref(), Some("999"));
        assert_eq!(builtin_option_value("salary", "天文数字"), None);
        assert_eq!(builtin_option_value("position", "后端"), None);
        assert_eq!(builtin_option_labels("jobType"), Some(vec!["不限", "全职", "兼职"]));
        assert_eq!(builtin_option_labels("nope"), None);
    }

    fn conditions() -> Value {
        json!({
            "jobTypeList": [{ "code": 1901, "name": "全职" }, { "code": "1903", "name": " 兼职 " }, { "code": "0", "name": "不限" }],
            "salaryList": [{ "code": 0, "name": "不限" }, { "code": 402, "name": "3K以下" }],
            "degreeList": [{ "code": "abc", "name": "乱码代码" }, { "code": 203, "name": "" }, { "code": 205, "name": "博士" }],
            "experienceList": "not a list",
            "scaleList": [],
        })
    }

    #[test]
    fn normalize_overrides_builtin_options_and_reports_sources() {
        let (fields, sources) = normalize(Some(&conditions()), None, None);
        assert_eq!(sources, vec!["conditions"]);
        // 在线列表整体覆盖内置选项（顺序同接口）；code 0 → 不限；非数字代码与空名字跳过
        assert_eq!(fields["jobType"]["options"], json!([{ "value": "1901", "label": "全职" }, { "value": "1903", "label": "兼职" }, { "value": "", "label": "不限" }]));
        assert_eq!(fields["salary"]["options"], json!([{ "value": "", "label": "不限" }, { "value": "402", "label": "3K以下" }]));
        assert_eq!(fields["degree"]["options"], json!([{ "value": "205", "label": "博士" }]));
        assert_eq!(fields["salary"]["label"], "薪资待遇");
        // 形状不对 / 空列表的字段保持内置
        assert_eq!(fields["experience"]["options"].as_array().unwrap().len(), 9);
        assert_eq!(fields["scale"]["options"].as_array().unwrap().len(), 7);
        assert_eq!(fields.as_object().unwrap().len(), 8);

        // 非对象的 zpData 不算成功
        let (fields, sources) = normalize(Some(&json!("x")), None, None);
        assert!(sources.is_empty());
        assert_eq!(fields, builtin_fields());
    }

    #[test]
    fn tree_options_keep_leaves_with_path_labels_and_groups() {
        let tree = json!([
            { "code": 100000, "name": "技术", "subLevelModelList": [
                { "code": 100101, "name": "后端开发", "subLevelModelList": [{ "code": 100102, "name": " Java " }, { "code": 0, "name": "零代码" }, { "name": "无代码" }, { "code": 100103 }] },
                { "code": 100200, "name": "测试", "subLevelModelList": [] },
            ]},
            { "code": 0, "name": "不限" },
            { "code": 200000, "name": "产品" },
            "code-only", 17,
        ]);
        let (fields, sources) = normalize(None, Some(&tree), Some(&json!([])));
        assert_eq!(sources, vec!["position", "industry"]);
        // 中间层「技术」「后端开发」不作为选项；空 children 视为叶子；code 0 / 缺 code / 缺 name 的跳过
        assert_eq!(
            fields["position"]["options"],
            json!([
                { "value": "", "label": "不限" },
                { "value": "100102", "label": "技术 / 后端开发 / Java", "group": "技术" },
                { "value": "100200", "label": "技术 / 测试", "group": "技术" },
                { "value": "200000", "label": "产品", "group": "产品" },
            ])
        );
        // 空树只剩「不限」，但接口成功仍计入来源
        assert_eq!(fields["industry"]["options"], json!([{ "value": "", "label": "不限" }]));
    }

    #[test]
    fn tree_options_cap_depth_count_and_label_length() {
        // 一条深链：超过深度上限后停止下探
        fn chain(depth: usize) -> Value {
            if depth == 0 {
                return json!({ "code": 1, "name": "叶子" });
            }
            json!({ "code": depth + 1, "name": "层", "subLevelModelList": [chain(depth - 1)] })
        }
        let deep = chain(20);
        let (deep_fields, _) = normalize(None, Some(&deep), None);
        assert_eq!(deep_fields["position"]["options"].as_array().unwrap().len(), 1, "超深树的叶子不应被收集");

        // 宽树：选项总数封顶
        let wide: Vec<Value> = (0..(TREE_MAX_OPTIONS + 50)).map(|i| json!({ "code": i + 1, "name": format!("节点{i}") })).collect();
        let (wide_fields, _) = normalize(None, Some(&Value::Array(wide)), None);
        assert_eq!(wide_fields["position"]["options"].as_array().unwrap().len(), TREE_MAX_OPTIONS);

        // 超长标签截断
        let long = json!([{ "code": 9, "name": "长".repeat(LABEL_MAX_CHARS + 10) }]);
        let (long_fields, _) = normalize(None, Some(&long), None);
        assert_eq!(long_fields["position"]["options"][1]["label"].as_str().unwrap().chars().count(), LABEL_MAX_CHARS);
    }

    #[test]
    fn source_of_maps_count_to_level() {
        assert_eq!(source_of(&[]), SOURCE_FALLBACK);
        assert_eq!(source_of(&["conditions"]), SOURCE_PARTIAL);
        assert_eq!(source_of(&["conditions", "industry"]), SOURCE_PARTIAL);
        assert_eq!(source_of(&["conditions", "position", "industry"]), SOURCE_BOSS);
    }
}
