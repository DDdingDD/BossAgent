//! 筛选项元数据（移植自 BossFlow `search_filter_service.py` 的 `FALLBACK_FIELDS`）：
//! 6 个固定字段的内置选项，供 `GET /api/jobs/filters/meta` 在线拉取失败时兜底，
//! 也用于把采集配置里的筛选项代码翻译成中文标签（`AGENTS.md` 采集方向段）。
//!
//! 在线刷新与 12 h 缓存在后续提交加入；职位类型（`position`）与公司行业（`industry`）
//! 只有在线接口能给出，内置表只含「不限」。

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
}
