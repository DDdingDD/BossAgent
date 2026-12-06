//! 方案 / 报告参数的取值小工具：错误统一带 `details.field` 与 `details.reason`，Agent 据此定位该改哪一项。
//! 只做形状与长度检查；与库内事实相关的校验（已问题号、回答原文、档案项、JD 引用）在 [`super::report`] 里。

use serde_json::{Map, Value};

use crate::error::AppError;

static EMPTY: Vec<Value> = Vec::new();

/// 参数错误：`details = {field, reason, …extra}`。
pub(super) fn bad_detail(field: &str, reason: &str, message: impl Into<String>, extra: Value) -> AppError {
    let mut details = Map::new();
    details.insert("field".into(), Value::String(field.to_owned()));
    details.insert("reason".into(), Value::String(reason.to_owned()));
    // `extra` 不覆盖字段与原因
    if let Some(extra) = extra.as_object() {
        for (key, value) in extra {
            details.insert(key.clone(), value.clone());
        }
    }
    AppError::validation(message).with_details(Value::Object(details))
}

pub(super) fn bad(field: &str, reason: &str, message: impl Into<String>) -> AppError {
    bad_detail(field, reason, message, Value::Null)
}

/// 必填的对象（顶层 `plan_json` / `report_json` 或数组的某一元素）：缺失或为 `null` → `missing`，其他类型 → `invalid`。
pub(super) fn object_field<'a>(v: Option<&'a Value>, field: &str) -> Result<&'a Map<String, Value>, AppError> {
    match v {
        None | Some(Value::Null) => Err(bad(field, "missing", format!("{field} 必须是对象"))),
        Some(v) => v.as_object().ok_or_else(|| bad(field, "invalid", format!("{field} 必须是对象"))),
    }
}

/// 必填 / 可选的数组字段：`key` 用于取值，`field` 是报错时的字段路径（嵌套时带前缀，如 `plan_json.dimensions`）；
/// 可选字段缺失或为 `null` 时按空数组处理。
pub(super) fn array_field<'a>(obj: &'a Map<String, Value>, key: &str, field: &str, required: bool) -> Result<&'a Vec<Value>, AppError> {
    match obj.get(key) {
        None | Some(Value::Null) if !required => Ok(&EMPTY),
        Some(Value::Array(list)) => Ok(list),
        None | Some(Value::Null) => Err(bad(field, "missing", format!("{field} 必须是数组"))),
        Some(_) => Err(bad(field, "invalid", format!("{field} 必须是数组"))),
    }
}

/// 非空文本：去首尾空白、换行统一为 `\n`。
pub(super) fn text(v: &Value, field: &str, max_chars: usize) -> Result<String, AppError> {
    let Some(raw) = v.as_str() else {
        // `null` 与缺失同等对待：都是「没给」
        return Err(bad(field, if v.is_null() { "missing" } else { "invalid" }, format!("{field} 必须是非空字符串")));
    };
    let text = crate::evidence::normalize_text(raw);
    if text.is_empty() {
        return Err(bad(field, "empty", format!("{field} 不能为空")));
    }
    if text.chars().count() > max_chars {
        return Err(bad_detail(field, "too_long", format!("{field} 最多 {max_chars} 字"), serde_json::json!({ "max_chars": max_chars })));
    }
    Ok(text)
}

/// 单行文本：在 [`text`] 的基础上拒绝换行（会进 Markdown 表格单元格的字段）。
pub(super) fn single_line(v: &Value, field: &str, max_chars: usize) -> Result<String, AppError> {
    let text = text(v, field, max_chars)?;
    if text.contains('\n') {
        return Err(bad(field, "multiline", format!("{field} 必须是单行文本")));
    }
    Ok(text)
}

/// 整数：数字或数字字符串；带小数的数字须为整数值（`25.0` 可，`25.5` 不可）。
pub(super) fn int_value(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// 必填的整数参数，取值须落在 `[min, max]`；`field` 是报错时的字段路径（嵌套时带前缀）。
pub(super) fn int_field(obj: &Map<String, Value>, key: &str, field: &str, min: i64, max: i64) -> Result<i64, AppError> {
    let raw = obj.get(key).ok_or_else(|| bad(field, "missing", format!("{field} 必须是整数")))?;
    int_value(raw)
        .filter(|n| *n >= min && *n <= max)
        .ok_or_else(|| bad_detail(field, "invalid", format!("{field} 必须是 {min}–{max} 的整数"), serde_json::json!({ "min": min, "max": max })))
}

/// 枚举参数（字符串）；`field` 是报错时的字段路径（嵌套时带前缀）。
pub(super) fn enum_field(obj: &Map<String, Value>, key: &str, field: &str, allowed: &[&str]) -> Result<String, AppError> {
    let list = allowed.join(" / ");
    let raw = obj.get(key).ok_or_else(|| bad(field, "missing", format!("{field} 必须是 {list} 之一")))?;
    raw.as_str()
        .map(str::trim)
        .filter(|s| allowed.contains(s))
        .map(str::to_owned)
        .ok_or_else(|| bad_detail(field, "unknown", format!("{field} 必须是 {list} 之一"), serde_json::json!({ "allowed": allowed })))
}

/// 字符串数组的每一项：条数与字数有上限，空白项报错。
pub(super) fn string_list(list: &[Value], field: &str, max_items: usize, max_chars: usize) -> Result<Vec<String>, AppError> {
    if list.len() > max_items {
        return Err(bad_detail(field, "too_many", format!("{field} 最多 {max_items} 条"), serde_json::json!({ "max_items": max_items })));
    }
    list.iter().enumerate().map(|(i, v)| text(v, &format!("{field}[{i}]"), max_chars)).collect()
}
