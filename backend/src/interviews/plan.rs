//! 面试方案（`create_interview` 的 `plan_json`）：解析、校验与规范化（PRD §3.8 F-08-02、AC-08-2；ARCH §7.10）。
//! 方案内容归 Agent 所有，服务端只管形状与约束；预览与 consume 各校验一次，规范化后的 JSON 同时是票据指纹的来源。
//! `outline`（逐题主题）只回给 Agent（MCP `get_interview`），不出 REST / 界面。

use serde::Serialize;
use serde_json::{Value, json};

use crate::error::AppError;

use super::input::{array_field, bad, bad_detail, enum_field, int_field, int_value, object_field, single_line, text};

pub const MODES: [&str; 5] = ["comprehensive", "technical", "behavioral", "hr", "project_deep_dive"];
pub const DIFFICULTIES: [&str; 4] = ["auto", "basic", "advanced", "pressure"];
pub const QUESTION_TARGETS: [i32; 3] = [6, 8, 10];

pub const DIMENSIONS_MIN: usize = 5;
pub const DIMENSIONS_MAX: usize = 12;
pub const DIMENSION_KEY_MAX_CHARS: usize = 40;
pub const DIMENSION_NAME_MAX_CHARS: usize = 40;
pub const TOPIC_MAX_CHARS: usize = 200;
/// 维度 key 的形状：小写字母开头，其后是小写字母 / 数字 / 下划线。
const KEY_PATTERN: &str = "^[a-z][a-z0-9_]{0,39}$";

/// 评估维度：`key` 是报告回填评分时引用的标识，各维度的 `weight` 合计 100。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Dimension {
    pub key: String,
    pub name: String,
    pub weight: i32,
}

/// 一题的主题：归属某个维度。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutlineItem {
    pub dimension: String,
    pub topic: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Plan {
    pub dimensions: Vec<Dimension>,
    /// 逐题主题，条数等于 `question_target`。
    pub outline: Vec<OutlineItem>,
    pub based_on_resume: bool,
}

/// `create_interview` 的参数（预览与重放共用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CreateInput {
    pub job_id: i64,
    pub mode: String,
    pub difficulty: String,
    pub question_target: i32,
    pub plan: Plan,
}

impl Plan {
    /// 按目标题量校验方案。
    pub fn from_json(v: Option<&Value>, question_target: i32) -> Result<Plan, AppError> {
        let plan = Self::parse(v)?;
        if plan.outline.len() != question_target as usize {
            return Err(bad_detail(
                "plan_json.outline",
                "count",
                format!("plan_json.outline 必须正好 {question_target} 条（与 question_target 一致），现在是 {}", plan.outline.len()),
                json!({ "expected": question_target, "actual": plan.outline.len() }),
            ));
        }
        Ok(plan)
    }

    /// 读回库里的方案：创建时已按目标题量校验过，这里不再比对题量。
    pub fn from_stored(v: &Value) -> Result<Plan, AppError> {
        Self::parse(Some(v))
    }

    fn parse(v: Option<&Value>) -> Result<Plan, AppError> {
        let obj = object_field(v, "plan_json")?;
        let dimensions = parse_dimensions(array_field(obj, "dimensions", "plan_json.dimensions", true)?)?;
        let outline = parse_outline(array_field(obj, "outline", "plan_json.outline", true)?, &dimensions)?;
        let based_on_resume = match obj.get("based_on_resume") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(bad("plan_json.based_on_resume", "invalid", "plan_json.based_on_resume 必须是布尔值")),
        };
        Ok(Plan { dimensions, outline, based_on_resume })
    }

    /// 入库与票据指纹用的规范化 JSON。
    pub fn to_value(&self) -> Value {
        json!({ "dimensions": self.dimensions, "outline": self.outline, "based_on_resume": self.based_on_resume })
    }
}

fn is_valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn parse_dimensions(list: &[Value]) -> Result<Vec<Dimension>, AppError> {
    if !(DIMENSIONS_MIN..=DIMENSIONS_MAX).contains(&list.len()) {
        return Err(bad_detail(
            "plan_json.dimensions",
            "count",
            format!("评估维度应为 {DIMENSIONS_MIN}–{DIMENSIONS_MAX} 个，现在是 {}", list.len()),
            json!({ "min": DIMENSIONS_MIN, "max": DIMENSIONS_MAX, "actual": list.len() }),
        ));
    }
    let null = Value::Null;
    let mut out: Vec<Dimension> = Vec::with_capacity(list.len());
    for (i, v) in list.iter().enumerate() {
        let field = format!("plan_json.dimensions[{i}]");
        let obj = object_field(Some(v), &field)?;
        let key = single_line(obj.get("key").unwrap_or(&null), &format!("{field}.key"), DIMENSION_KEY_MAX_CHARS)?;
        if !is_valid_key(&key) {
            return Err(bad_detail(&format!("{field}.key"), "pattern", format!("{field}.key 必须匹配 {KEY_PATTERN}"), json!({ "pattern": KEY_PATTERN })));
        }
        if out.iter().any(|d| d.key == key) {
            return Err(bad(&format!("{field}.key"), "duplicate", format!("维度 key 重复：{key}")));
        }
        let name = single_line(obj.get("name").unwrap_or(&null), &format!("{field}.name"), DIMENSION_NAME_MAX_CHARS)?;
        // `int_value` 给 i64；取值已限定在 1–100，收窄为 i32 不丢精度
        let weight = obj.get("weight").and_then(int_value).filter(|w| (1..=100).contains(w)).ok_or_else(|| bad(&format!("{field}.weight"), "invalid", format!("{field}.weight 必须是 1–100 的整数")))?;
        out.push(Dimension { key, name, weight: weight as i32 });
    }
    let sum: i64 = out.iter().map(|d| i64::from(d.weight)).sum();
    if sum != 100 {
        return Err(bad_detail("plan_json.dimensions", "sum", format!("各维度权重合计必须为 100，现在是 {sum}"), json!({ "sum": sum })));
    }
    Ok(out)
}

fn parse_outline(list: &[Value], dimensions: &[Dimension]) -> Result<Vec<OutlineItem>, AppError> {
    let null = Value::Null;
    let mut out = Vec::with_capacity(list.len());
    for (i, v) in list.iter().enumerate() {
        let field = format!("plan_json.outline[{i}]");
        let obj = object_field(Some(v), &field)?;
        let dimension = single_line(obj.get("dimension").unwrap_or(&null), &format!("{field}.dimension"), DIMENSION_KEY_MAX_CHARS)?;
        if !dimensions.iter().any(|d| d.key == dimension) {
            return Err(bad_detail(
                &format!("{field}.dimension"),
                "unknown",
                format!("{field}.dimension（{dimension}）必须是 dimensions 里出现过的 key"),
                json!({ "allowed": dimensions.iter().map(|d| d.key.as_str()).collect::<Vec<_>>() }),
            ));
        }
        let topic = text(obj.get("topic").unwrap_or(&null), &format!("{field}.topic"), TOPIC_MAX_CHARS)?;
        out.push(OutlineItem { dimension, topic });
    }
    Ok(out)
}

/// 从工具参数解析 [`CreateInput`]；岗位是否存在、当前 Pi 会话有没有 active 面试由领域函数把关。
pub fn parse_create_input(params: &Value) -> Result<CreateInput, AppError> {
    let obj = params.as_object().ok_or_else(|| bad("params", "invalid", "参数必须是对象"))?;
    let job_id = int_field(obj, "job_id", "job_id", 1, i64::MAX)?;
    let mode = enum_field(obj, "mode", "mode", &MODES)?;
    let difficulty = enum_field(obj, "difficulty", "difficulty", &DIFFICULTIES)?;
    let question_target = i32::try_from(int_field(obj, "question_target", "question_target", 1, i64::from(i32::MAX))?)
        .ok()
        .filter(|n| QUESTION_TARGETS.contains(n))
        .ok_or_else(|| {
            bad_detail("question_target", "invalid", "question_target 必须是 6 / 8 / 10", json!({ "allowed": QUESTION_TARGETS }))
        })?;
    let plan = Plan::from_json(obj.get("plan_json"), question_target)?;
    Ok(CreateInput { job_id, mode, difficulty, question_target, plan })
}

/// 票据里的规范参数：预览与重放各算一次，指纹相同才允许 consume。
pub fn create_params(input: &CreateInput) -> Value {
    json!({
        "job_id": input.job_id,
        "mode": input.mode,
        "difficulty": input.difficulty,
        "question_target": input.question_target,
        "plan_json": input.plan.to_value(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dims(weights: &[i32]) -> Value {
        let names = ["rust_basics", "concurrency", "storage", "system_design", "soft_skills", "domain", "testing", "security", "performance", "ops", "product", "leadership"];
        json!(weights.iter().enumerate().map(|(i, w)| json!({ "key": names[i], "name": format!("维度{}", i + 1), "weight": w })).collect::<Vec<_>>())
    }

    fn outline(keys: &[&str]) -> Value {
        json!(keys.iter().map(|k| json!({ "dimension": k, "topic": format!("{k} 主题") })).collect::<Vec<_>>())
    }

    fn plan(dimensions: Value, outline: Value) -> Value {
        json!({ "dimensions": dimensions, "outline": outline })
    }

    /// 合法方案：5 个维度合计 100，6 条提纲。
    fn valid() -> Value {
        plan(dims(&[30, 25, 20, 15, 10]), outline(&["rust_basics", "concurrency", "concurrency", "storage", "system_design", "soft_skills"]))
    }

    fn err(v: Value) -> (String, String, Value) {
        let e = Plan::from_json(Some(&v), 6).unwrap_err();
        let details = e.details;
        (details["field"].as_str().unwrap().to_owned(), details["reason"].as_str().unwrap().to_owned(), details.clone())
    }

    #[test]
    fn valid_plan_is_normalized_and_round_trips() {
        let mut v = valid();
        v["dimensions"][0]["name"] = json!("  Rust 基础\r\n");
        v["outline"][0]["topic"] = json!(" 所有权与生命周期 ");
        let plan = Plan::from_json(Some(&v), 6).unwrap();
        assert_eq!(plan.dimensions[0].name, "Rust 基础");
        assert_eq!(plan.dimensions[0].weight, 30);
        assert_eq!(plan.outline[0].topic, "所有权与生命周期");
        assert!(plan.based_on_resume, "based_on_resume 缺省为 true");
        // 规范化 JSON 再解析一次得到同一份方案：票据指纹不随空白与字段顺序变化
        let canonical = plan.to_value();
        assert_eq!(Plan::from_json(Some(&canonical), 6).unwrap(), plan);
        assert_eq!(Plan::from_stored(&canonical).unwrap(), plan);
        assert_eq!(canonical["dimensions"][0], json!({ "key": "rust_basics", "name": "Rust 基础", "weight": 30 }));
        v["based_on_resume"] = json!(false);
        assert!(!Plan::from_json(Some(&v), 6).unwrap().based_on_resume);
        // 权重接受整数值的数字与数字字符串
        v["dimensions"][0]["weight"] = json!("30");
        v["dimensions"][1]["weight"] = json!(25.0);
        assert_eq!(Plan::from_json(Some(&v), 6).unwrap().dimensions[1].weight, 25);
    }

    #[test]
    fn dimension_rules() {
        assert_eq!(err(plan(dims(&[25, 25, 25, 25]), outline(&["rust_basics"; 6]))).1, "count");
        // 13 个维度：超出上限
        let mut too_many = dims(&[10; 12]);
        too_many.as_array_mut().unwrap().push(json!({ "key": "extra_one", "name": "多出来的", "weight": 10 }));
        assert_eq!(err(plan(too_many, outline(&["rust_basics"; 6]))).1, "count");

        // 提纲引用了维度表里没有的 key
        let (field, reason, _) = err(plan(dims(&[30, 25, 20, 15, 10]), outline(&["nope", "concurrency", "concurrency", "storage", "system_design", "soft_skills"])));
        assert_eq!((field.as_str(), reason.as_str()), ("plan_json.outline[0].dimension", "unknown"));

        // key：大写 / 开头数字 / 连字符 / 空格 → 形状不符
        for bad_key in ["Rust_basics", "1rust", "rust-basics", "rust basics"] {
            let mut v = valid();
            v["dimensions"][0]["key"] = json!(bad_key);
            let (field, reason, _) = err(v);
            assert_eq!((field.as_str(), reason.as_str()), ("plan_json.dimensions[0].key", "pattern"), "{bad_key:?}");
        }
        let mut v = valid();
        v["dimensions"][0]["key"] = json!("  ");
        assert_eq!(err(v).1, "empty");
        let mut v = valid();
        let long = format!("a{}", "b".repeat(40));
        v["dimensions"][0]["key"] = json!(long);
        v["outline"][0]["dimension"] = json!(long);
        let (field, reason, _) = err(v);
        assert_eq!((field.as_str(), reason.as_str()), ("plan_json.dimensions[0].key", "too_long"));

        let mut v = valid();
        v["dimensions"][4] = json!({ "key": "rust_basics", "name": "重复", "weight": 10 });
        let (field, reason, _) = err(v);
        assert_eq!((field.as_str(), reason.as_str()), ("plan_json.dimensions[4].key", "duplicate"));

        // name：空 / 多行 / 超长
        for (name, reason) in [(json!("  "), "empty"), (json!("两\n行"), "multiline"), (json!("长".repeat(41)), "too_long")] {
            let mut v = valid();
            v["dimensions"][0]["name"] = name;
            assert_eq!(err(v).1, reason);
        }

        // weight：非整数 / 越界 / 合计不为 100
        for (weight, reason, field) in [
            (json!(0), "invalid", "plan_json.dimensions[0].weight"),
            (json!(101), "invalid", "plan_json.dimensions[0].weight"),
            (json!(12.5), "invalid", "plan_json.dimensions[0].weight"),
            (json!("三十"), "invalid", "plan_json.dimensions[0].weight"),
            (json!(31), "sum", "plan_json.dimensions"),
        ] {
            let mut v = valid();
            v["dimensions"][0]["weight"] = weight;
            let (got_field, got_reason, details) = err(v);
            assert_eq!((got_field.as_str(), got_reason.as_str()), (field, reason));
            if reason == "sum" {
                assert_eq!(details["sum"], 101);
            }
        }
    }

    #[test]
    fn outline_and_shape_rules() {
        // 提纲条数与 question_target 不一致
        let (_, reason, details) = err(plan(dims(&[30, 25, 20, 15, 10]), outline(&["rust_basics"; 5])));
        assert_eq!((reason.as_str(), details["expected"].as_i64(), details["actual"].as_i64()), ("count", Some(6), Some(5)));
        // 提纲主题：空 / 超长（允许换行）
        let mut v = valid();
        v["outline"][2]["topic"] = json!("\n");
        assert_eq!(err(v).1, "empty");
        let mut v = valid();
        v["outline"][2]["topic"] = json!("题".repeat(201));
        assert_eq!(err(v).1, "too_long");
        let mut v = valid();
        v["outline"][2]["topic"] = json!("第一行\n第二行");
        assert_eq!(Plan::from_json(Some(&v), 6).unwrap().outline[2].topic, "第一行\n第二行");

        // 形状：缺失 / 非对象的字段
        for (v, field, reason) in [
            (json!({}), "plan_json.dimensions", "missing"),
            (json!(null), "plan_json", "missing"),
            (json!([]), "plan_json", "invalid"),
            (json!({ "outline": [] }), "plan_json.dimensions", "missing"),
            (json!({ "dimensions": [], "outline": [] }), "plan_json.dimensions", "count"),
            (json!({ "dimensions": "x", "outline": [] }), "plan_json.dimensions", "invalid"),
            (json!({ "dimensions": dims(&[20; 5]) }), "plan_json.outline", "missing"),
            (json!({ "dimensions": dims(&[20; 5]), "outline": {} }), "plan_json.outline", "invalid"),
            (json!({ "dimensions": vec![json!("x"); 5], "outline": [] }), "plan_json.dimensions[0]", "invalid"),
            (json!({ "dimensions": dims(&[20; 5]), "outline": [json!(7)] }), "plan_json.outline[0]", "invalid"),
            (json!({ "dimensions": dims(&[20; 5]), "outline": [json!({ "dimension": "rust_basics", "topic": "t" })], "based_on_resume": "yes" }), "plan_json.based_on_resume", "invalid"),
        ] {
            let (got_field, got_reason, _) = err(v);
            assert_eq!((got_field.as_str(), got_reason.as_str()), (field, reason));
        }
    }

    #[test]
    fn create_input_params_round_trip_and_enum_errors() {
        let e = Plan::from_json(Some(&valid()), 8).unwrap_err();
        assert_eq!(e.details["reason"], "count", "题量 8 时 6 条提纲不合法");
        let input = parse_create_input(&json!({ "job_id": "7", "mode": " technical ", "difficulty": "pressure", "question_target": 6, "plan_json": valid() })).unwrap();
        assert_eq!((input.job_id, input.mode.as_str(), input.difficulty.as_str(), input.question_target), (7, "technical", "pressure", 6));
        // 规范参数 → 再解析得到同一份输入
        let canonical = create_params(&input);
        assert_eq!(parse_create_input(&canonical).unwrap(), input);
        assert_eq!(canonical["plan_json"]["dimensions"].as_array().unwrap().len(), 5);

        for (patch, field, reason) in [
            (json!({}), "job_id", "missing"),
            (json!({ "job_id": 0 }), "job_id", "invalid"),
            (json!({ "job_id": 1.5 }), "job_id", "invalid"),
            (json!({ "job_id": 1 }), "mode", "missing"),
            (json!({ "job_id": 1, "mode": "phone" }), "mode", "unknown"),
            (json!({ "job_id": 1, "mode": "hr" }), "difficulty", "missing"),
            (json!({ "job_id": 1, "mode": "hr", "difficulty": "hard" }), "difficulty", "unknown"),
            (json!({ "job_id": 1, "mode": "hr", "difficulty": "auto" }), "question_target", "missing"),
            (json!({ "job_id": 1, "mode": "hr", "difficulty": "auto", "question_target": 7 }), "question_target", "invalid"),
        ] {
            let e = parse_create_input(&patch).unwrap_err();
            assert_eq!((e.details["field"].as_str().unwrap(), e.details["reason"].as_str().unwrap()), (field, reason));
        }
        assert_eq!(parse_create_input(&json!("x")).unwrap_err().details["field"], "params");
    }
}
