//! 写工具预览的形状契约（M6，PRD F-04-03 / ARCH §8.5）。确认卡片（`web/src/chat/confirmationPreview.ts`）按动作选摘要，
//! 从 `target` 取岗位 / 方向 / 来源简历渲染目标行，从 `params` 取关键字段，其余参数原样折叠——它只认这里列出的键。
//! 所以每次出票前核对一遍：新增写工具、增删预览键都要同步这张表与卡片。
//! [`super::tools::preview_action`] 以 `debug_assert!` 调用 [`check`]：调试构建与测试里违约即 panic，发布构建只记一条不含预览内容的告警。

use std::collections::BTreeSet;

use serde_json::{Map, Value};

/// 走 [`super::tools::preview_action`] 的全部写工具（平台写三个动作另有 `messaging::preview`，`stop_collection` 免确认）。
const ACTIONS: &[&str] = &[
    "create_project",
    "update_project_config",
    "request_login",
    "start_collection",
    "set_candidate_status",
    "save_job_assessments",
    "upsert_profile_items",
    "confirm_profile_items",
    "save_resume_suggestions",
    "save_tailored_resume",
    "create_interview",
    "finish_interview",
];

/// 顶层键：六个固定键必填，逐项列表 `items` 可选。
const PREVIEW_KEYS: Keys = Keys { required: &["action", "title", "target", "params", "impact", "warnings"], optional: &["items"] };

/// 对象的键契约：`required` 必须全部出现，其余键只能来自 `optional`。
struct Keys {
    required: &'static [&'static str],
    optional: &'static [&'static str],
}

/// 一个动作的预览契约：`target` 的键集（全部必填）与 `params` 的键契约。
struct Contract {
    target: &'static [&'static str],
    params: Keys,
}

const CONFIG_PARAMS: Keys = Keys {
    required: &["keywords", "cities", "filters", "limits", "min_salary", "blacklist"],
    optional: &[],
};
const NO_PARAMS: Keys = Keys { required: &[], optional: &[] };
/// 岗位类预览 `target` 的公共键（卡片：`job_id` 可点击，`company · title · salary_text` 一行，另带方向）。
const JOB_TARGET: &[&str] = &["project_id", "name", "job_id", "title", "company", "salary_text"];

fn contract(action: &str) -> Option<Contract> {
    let (target, params) = match action {
        "create_project" => (&["name"][..], Keys { required: &["name"], optional: &["template"] }),
        "update_project_config" => (
            &["project_id", "name"][..],
            Keys {
                required: &[],
                optional: &["keywords", "cities", "filters", "limits", "min_salary", "blacklist"],
            },
        ),
        "request_login" => (&["project_id", "name"][..], NO_PARAMS),
        "start_collection" => (&["project_id", "name"][..], CONFIG_PARAMS),
        "set_candidate_status" => (JOB_TARGET, Keys { required: &["job_id", "status"], optional: &["note"] }),
        "save_job_assessments" => (&["project_id", "name"][..], Keys { required: &["assessments"], optional: &[] }),
        "upsert_profile_items" => (
            &["project_id", "name", "resume_id", "resume_version", "file_name"][..],
            Keys { required: &["resume_id", "items"], optional: &[] },
        ),
        "confirm_profile_items" => (&["project_id", "name"][..], Keys { required: &["ids"], optional: &[] }),
        "save_resume_suggestions" => (JOB_TARGET, Keys { required: &["job_id", "jd_requirements", "items"], optional: &[] }),
        "save_tailored_resume" => (
            &[
                "project_id",
                "name",
                "job_id",
                "title",
                "company",
                "salary_text",
                "suggestion_id",
                "suggestion_revision",
            ][..],
            Keys { required: &["job_id", "suggestion_id", "suggestion_revision", "content_blocks"], optional: &["expected_revision"] },
        ),
        "create_interview" => (
            JOB_TARGET,
            Keys {
                required: &["job_id", "mode", "mode_label", "difficulty", "difficulty_label", "question_target", "based_on_resume", "dimensions"],
                optional: &[],
            },
        ),
        "finish_interview" => (
            &[
                "project_id",
                "name",
                "job_id",
                "title",
                "company",
                "salary_text",
                "interview_id",
            ][..],
            Keys {
                required: &[
                    "interview_id",
                    "total_score",
                    "asked",
                    "answered",
                    "dimensions",
                    "reviewed_questions",
                    "jd_gaps",
                    "improvements",
                    "resume_suggestions",
                ],
                optional: &[],
            },
        ),
        _ => return None,
    };
    Some(Contract { target, params })
}

/// 核对一张预览是否符合 `action` 的契约。`job_id` 是票据的岗位作用域：岗位类预览的 `target.job_id` 必须与它一致。
pub fn check(preview: &Value, action: &str, job_id: Option<i64>) -> Result<(), String> {
    // 名单与契约表是两份东西：名单跟前端卡片核对（`web_card_lists_the_same_actions`），契约表管形状
    if !ACTIONS.contains(&action) {
        return Err(format!("动作 {action} 没有登记预览契约"));
    }
    let Some(contract) = contract(action) else {
        return Err(format!("动作 {action} 在名单里却没有契约表"));
    };
    check_preview(preview, action, &contract, job_id).map_err(|problem| format!("{action} 预览不符合契约：{problem}"))
}

fn check_preview(preview: &Value, action: &str, contract: &Contract, job_id: Option<i64>) -> Result<(), String> {
    let top = preview.as_object().ok_or("预览必须是对象")?;
    check_keys("预览", top, &PREVIEW_KEYS)?;
    if top.get("action").and_then(Value::as_str) != Some(action) {
        return Err(format!("action 应为 {action:?}，实际为 {:?}", top.get("action")));
    }
    let title = top.get("title").and_then(Value::as_str).ok_or("title 必须是字符串")?;
    if title.trim().is_empty() {
        return Err("title 不能为空".to_owned());
    }
    match top.get("impact") {
        Some(Value::String(_)) => {}
        _ => return Err("impact 必须是字符串".to_owned()),
    }
    let Some(warnings) = top.get("warnings").and_then(Value::as_array) else {
        return Err("warnings 必须是数组".to_owned());
    };
    if warnings.iter().any(|w| !w.is_string()) {
        return Err("warnings 只能包含字符串".to_owned());
    }
    if let Some(items) = top.get("items") {
        let Some(items) = items.as_array() else {
            return Err("items 必须是数组".to_owned());
        };
        if items.iter().any(|item| !item.is_object()) {
            return Err("items 只能包含对象".to_owned());
        }
    }

    let target = top.get("target").and_then(Value::as_object).ok_or("target 必须是对象")?;
    let expected: BTreeSet<&str> = contract.target.iter().copied().collect();
    let actual: BTreeSet<&str> = target.keys().map(String::as_str).collect();
    if actual != expected {
        return Err(format!("target 的键应为 {expected:?}，实际为 {actual:?}"));
    }
    for (key, value) in target {
        let ok = match kind(key) {
            Kind::Number => value.is_i64(),
            Kind::Text => value.is_string(),
        };
        if !ok {
            return Err(format!("target.{key} 的类型不符"));
        }
    }
    if contract.target.contains(&"job_id") {
        let target_job = target.get("job_id").and_then(Value::as_i64);
        if target_job != job_id {
            return Err(format!("target.job_id（{target_job:?}）与票据的岗位作用域（{job_id:?}）不一致"));
        }
    }

    let params = top.get("params").and_then(Value::as_object).ok_or("params 必须是对象")?;
    check_keys("params", params, &contract.params)
}

fn check_keys(label: &str, object: &Map<String, Value>, keys: &Keys) -> Result<(), String> {
    let missing: Vec<&str> = keys.required.iter().copied().filter(|key| !object.contains_key(*key)).collect();
    if !missing.is_empty() {
        return Err(format!("{label} 缺少键：{}", missing.join("、")));
    }
    let unexpected: Vec<&str> = object
        .keys()
        .map(String::as_str)
        .filter(|key| !keys.required.contains(key) && !keys.optional.contains(key))
        .collect();
    if !unexpected.is_empty() {
        return Err(format!("{label} 有契约外的键：{}（新增预览键要同步 confirm 卡片与 preview_contract）", unexpected.join("、")));
    }
    Ok(())
}

enum Kind {
    Text,
    Number,
}

/// `target` 值的类型：标识与版本号是整数，其余（名称、岗位卡片、文件名）是字符串。
fn kind(key: &str) -> Kind {
    match key {
        "project_id" | "job_id" | "resume_id" | "resume_version" | "suggestion_id" | "suggestion_revision" | "interview_id" => Kind::Number,
        _ => Kind::Text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 六个固定键的预览外壳；`items` 按需补。
    fn shell(action: &str, target: Value, params: Value) -> Value {
        json!({
            "action": action,
            "title": "标题",
            "target": target,
            "params": params,
            "impact": "影响",
            "warnings": ["一条警告"],
        })
    }

    fn job_target() -> Value {
        json!({ "project_id": 1, "name": "go-backend", "job_id": 10, "title": "Go 后端", "company": "某公司", "salary_text": "20-30K" })
    }

    fn project_target() -> Value {
        json!({ "project_id": 1, "name": "go-backend" })
    }

    /// 每个写工具出票时的形状（键集逐个对应 `mcp::tools` 里的预览构造）。
    fn sample(action: &str) -> Value {
        let mut preview = match action {
            "create_project" => shell(action, json!({ "name": "go-backend" }), json!({ "name": "go-backend", "template": null })),
            "update_project_config" => shell(
                action,
                project_target(),
                json!({ "keywords": ["Go"], "cities": { "上海": 101210100 }, "limits": { "max_jobs": 50 }, "min_salary": 20.0, "blacklist": { "companies": ["某外包"] } }),
            ),
            "request_login" => shell(action, project_target(), json!({})),
            "start_collection" => shell(
                action,
                project_target(),
                json!({
                    "keywords": ["Go"],
                    "cities": { "上海": 101210100 },
                    "filters": { "position": "", "jobType": "", "salary": "", "experience": "", "degree": "", "industry": "", "scale": "", "stage": "" },
                    "limits": { "new_job_target": 40, "max_jobs": 100, "max_scrolls": 30 },
                    "min_salary": null,
                    "blacklist": { "keywords": [], "companies": [] },
                }),
            ),
            "set_candidate_status" => shell(action, job_target(), json!({ "job_id": 10, "status": "shortlisted", "note": "约了周三" })),
            "save_job_assessments" => shell(
                action,
                project_target(),
                json!({ "assessments": [{ "job_id": 10, "verdict": "recommend", "covered": ["[P-1]"], "to_confirm": [], "gaps": [], "risks": [], "reasons": ["技能匹配"] }] }),
            ),
            "upsert_profile_items" => shell(
                action,
                json!({ "project_id": 1, "name": "go-backend", "resume_id": 3, "resume_version": 2, "file_name": "resume.md" }),
                json!({ "resume_id": 3, "items": [{ "kind": "skill", "label": "Go", "detail": {}, "source_quote": "熟悉 Go" }] }),
            ),
            "confirm_profile_items" => shell(action, project_target(), json!({ "ids": [1, 2] })),
            "save_resume_suggestions" => shell(
                action,
                job_target(),
                json!({ "job_id": 10, "jd_requirements": { "required": [], "preferred": [], "nice_to_have": [] }, "items": [] }),
            ),
            "save_tailored_resume" => shell(
                action,
                json!({ "project_id": 1, "name": "go-backend", "job_id": 10, "title": "Go 后端", "company": "某公司", "salary_text": "20-30K", "suggestion_id": 5, "suggestion_revision": 1 }),
                json!({ "job_id": 10, "suggestion_id": 5, "suggestion_revision": 1, "content_blocks": [], "expected_revision": 1 }),
            ),
            "create_interview" => shell(
                action,
                job_target(),
                json!({
                    "job_id": 10,
                    "mode": "technical",
                    "mode_label": "技术面",
                    "difficulty": "auto",
                    "difficulty_label": "自动",
                    "question_target": 8,
                    "based_on_resume": true,
                    "dimensions": [{ "key": "go_basics", "name": "Go 基础", "weight": 30 }],
                }),
            ),
            "finish_interview" => shell(
                action,
                json!({ "project_id": 1, "name": "go-backend", "job_id": 10, "title": "Go 后端", "company": "某公司", "salary_text": "20-30K", "interview_id": 4 }),
                json!({
                    "interview_id": 4,
                    "total_score": 71,
                    "asked": 8,
                    "answered": 7,
                    "dimensions": [{ "key": "go_basics", "name": "Go 基础", "weight": 30, "score": 4, "comment": "扎实" }],
                    "reviewed_questions": [1, 2],
                    "jd_gaps": [{ "jd_quote": "熟悉 Kubernetes", "status": "missing", "status_label": "未覆盖" }],
                    "improvements": 2,
                    "resume_suggestions": 1,
                }),
            ),
            other => panic!("动作 {other} 没有样例"),
        };
        if matches!(action, "save_job_assessments" | "upsert_profile_items" | "confirm_profile_items" | "save_resume_suggestions" | "save_tailored_resume") {
            preview["items"] = json!([{ "job_id": 10, "ref": "[P-1]", "label": "Go" }]);
        }
        preview
    }

    /// 样例对应的票据岗位作用域（岗位类动作都指向样例里的岗位 10）。
    fn job_of(action: &str) -> Option<i64> {
        match action {
            "set_candidate_status" | "save_resume_suggestions" | "save_tailored_resume" | "create_interview" | "finish_interview" => Some(10),
            _ => None,
        }
    }

    #[test]
    fn every_generic_write_action_has_a_sample_that_passes() {
        for action in ACTIONS {
            check(&sample(action), action, job_of(action)).unwrap_or_else(|e| panic!("{e}"));
        }
    }

    #[test]
    fn table_lists_every_generic_write_action() {
        let unique: BTreeSet<&str> = ACTIONS.iter().copied().collect();
        assert_eq!(unique.len(), ACTIONS.len(), "ACTIONS 有重复项");
        for action in ACTIONS {
            assert!(contract(action).is_some(), "{action} 缺少契约");
        }
        assert!(contract("send_message").is_none(), "平台写走 messaging::preview，不登记在这里");
    }

    /// 卡片按动作选摘要，所以前端 `KNOWN_ACTIONS` 也有一份名单：两份必须一致（谁加写工具都要同步）。
    #[test]
    fn web_card_lists_the_same_actions() {
        let source = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("web").join("src").join("chat").join("confirmationPreview.ts"),
        )
        .expect("读取 web/src/chat/confirmationPreview.ts");
        let table = source.split("export const KNOWN_ACTIONS").nth(1).and_then(|rest| rest.split("];").next()).expect("找不到 KNOWN_ACTIONS");
        let web: Vec<&str> = table.lines().filter_map(|line| line.trim().strip_prefix('\'').and_then(|rest| rest.split('\'').next())).collect();
        assert_eq!(web, ACTIONS);
    }

    #[test]
    fn rejects_unknown_actions_and_a_mismatched_action_key() {
        let err = check(&sample("create_project"), "send_greeting", None).unwrap_err();
        assert!(err.contains("没有登记预览契约"), "{err}");
        let mut preview = sample("request_login");
        preview["action"] = json!("start_collection");
        let err = check(&preview, "request_login", None).unwrap_err();
        assert!(err.starts_with("request_login 预览不符合契约：action 应为"), "{err}");
    }

    #[test]
    fn rejects_extra_and_missing_keys_at_every_level() {
        let mut extra_top = sample("request_login");
        extra_top["channel"] = json!("page");
        assert!(check(&extra_top, "request_login", None).unwrap_err().contains("预览 有契约外的键：channel"));

        let mut missing_top = sample("request_login");
        missing_top.as_object_mut().unwrap().remove("impact");
        assert!(check(&missing_top, "request_login", None).unwrap_err().contains("预览 缺少键：impact"));

        let mut extra_target = sample("request_login");
        extra_target["target"]["job_id"] = json!(10);
        let err = check(&extra_target, "request_login", None).unwrap_err();
        assert!(err.contains("target 的键应为"), "{err}");

        let mut extra_param = sample("request_login");
        extra_param["params"]["project_id"] = json!(1);
        assert!(check(&extra_param, "request_login", None).unwrap_err().contains("params 有契约外的键：project_id"));

        // 可选键缺省合法，必填键缺省即违约
        let mut no_template = sample("create_project");
        no_template["params"].as_object_mut().unwrap().remove("template");
        check(&no_template, "create_project", None).unwrap();
        let mut no_name = sample("create_project");
        no_name["params"].as_object_mut().unwrap().remove("name");
        assert!(check(&no_name, "create_project", None).unwrap_err().contains("params 缺少键：name"));

        // 只传一个字段的配置更新合法
        let patch = shell("update_project_config", project_target(), json!({ "keywords": ["Go"] }));
        check(&patch, "update_project_config", None).unwrap();
    }

    #[test]
    fn requires_the_ticket_job_scope_to_match_the_target_job() {
        let err = check(&sample("set_candidate_status"), "set_candidate_status", Some(11)).unwrap_err();
        assert!(err.contains("target.job_id（Some(10)）与票据的岗位作用域（Some(11)）不一致"), "{err}");
        assert!(check(&sample("set_candidate_status"), "set_candidate_status", None).is_err());
        // 非岗位类预览的票据作用域不作要求
        check(&sample("start_collection"), "start_collection", None).unwrap();
    }

    #[test]
    fn rejects_wrong_value_types() {
        type Mutation = fn(&mut Value);
        let cases: [(&str, Mutation); 6] = [
            ("create_project", |p| p["title"] = json!("  ")),
            ("create_project", |p| p["warnings"] = json!([1])),
            ("create_project", |p| p["items"] = json!(["x"])),
            ("create_project", |p| p["target"]["name"] = json!(7)),
            ("set_candidate_status", |p| p["target"]["job_id"] = json!("10")),
            ("upsert_profile_items", |p| p["target"]["resume_version"] = json!("2")),
        ];
        for (action, mutate) in cases {
            let mut preview = sample(action);
            mutate(&mut preview);
            let err = check(&preview, action, job_of(action)).unwrap_err();
            assert!(err.contains("预览不符合契约："), "{action}: {err}");
        }
    }
}
