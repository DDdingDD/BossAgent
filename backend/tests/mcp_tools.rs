//! MCP 工具与两阶段确认闭环（ARCH §8.5、§9.4、PRD §4.5）：rmcp 客户端连真实 `/mcp`。
//!
//! 覆盖：`list_tools` = 32（读 / 写注解、`confirmation_id` 可选、岗位读工具、任务状态工具、沟通工具与面试工具的参数 schema）；Pi / 外部 token 的作用域规则；
//! `create_project` 无 id → CONFIRMATION_REQUIRED 预览；pending 重放 → 409 NOT_APPROVED；
//! REST approve 后重放成功且项目存在；参数不符 → 409 MISMATCH；reject / supersede 后重放 → 410；审计齐全。
//! 装配（起服务、连客户端、解析信封）在 `common::mcp`，`update_project_config` / `request_login` / `start_collection` /
//! `get_task_status` / `stop_collection` 的闭环见 `mcp_collection.rs`，`search_jobs` / `get_job` 与 REST 的对照见 `mcp_jobs.rs`，
//! 简历与档案工具的闭环见 `mcp_profile.rs`，候选与评估工具的闭环见 `mcp_candidates.rs`，建议草案与定制简历工具的闭环见 `mcp_resumes.rs`，
//! 会话读取与平台写工具的闭环见 `mcp_messaging.rs`，面试工具的闭环见 `interviews.rs`。

mod common;

use axum::http::{header, HeaderValue, Method, StatusCode};
use bossagent_backend::mcp::{McpScope, ScopeKind};
use bossagent_backend::test_support::*;
use common::mcp::{call, connect, create_project_via_rest, next_event, pi_token, rest, spawn_server, TOKEN};
use serde_json::{json, Value};

#[tokio::test]
async fn tools_catalogue_and_scope_rules() {
    let server = spawn_server().await;
    let st = &server.state;
    create_project_via_rest(st, "后端").await;

    // 未鉴权 / 查询参数令牌 / 运行时令牌都不能进入 /mcp；错 Host → 403
    let host = format!("127.0.0.1:{}", server.port);
    let cases = [
        (headers(None, &host), "/mcp", StatusCode::UNAUTHORIZED),
        (headers(Some(TOKEN), &host), "/mcp", StatusCode::UNAUTHORIZED),
        (headers(Some(TOKEN), "127.0.0.1:1"), "/mcp", StatusCode::FORBIDDEN),
    ];
    for (h, uri, expected) in cases {
        let resp = oneshot(app(st.clone()), request(Method::POST, uri, h)).await;
        assert_eq!(resp.status(), expected);
        let body = body_json(resp).await;
        assert_eq!(body["ok"], json!(false));
    }
    let mut q = headers(None, &host);
    q.insert(header::AUTHORIZATION, HeaderValue::from_str("Bearer nope").unwrap());
    let resp = oneshot(app(st.clone()), request(Method::POST, "/mcp?token=whatever", q)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 错误 Bearer：初始化请求即被 401 拒绝
    let bad = connect(server.port, "deadbeef").await;
    assert!(bad.is_err(), "invalid bearer must fail at initialize");

    // Pi 方向 token
    let pi = pi_token(st, 1);
    let client = connect(server.port, &pi).await.expect("pi client");

    let listed = client.list_tools(None).await.unwrap();
    assert_eq!(listed.tools.len(), 32);
    let by_name = |n: &str| listed.tools.iter().find(|t| t.name == n).unwrap_or_else(|| panic!("tool {n}"));
    assert_eq!(by_name("list_projects").annotations.as_ref().unwrap().read_only_hint, Some(true));
    assert_eq!(by_name("get_project").annotations.as_ref().unwrap().read_only_hint, Some(true));
    let create = by_name("create_project");
    assert_eq!(create.annotations.as_ref().unwrap().destructive_hint, Some(true));
    assert_eq!(create.annotations.as_ref().unwrap().read_only_hint, Some(false));
    assert!(create.description.as_deref().unwrap().contains("confirmation_id"));
    let schema = &create.input_schema;
    let required = schema["required"].as_array().unwrap();
    assert_eq!(required, &vec![json!("name")]);
    assert_eq!(schema["properties"]["confirmation_id"]["type"], json!("string"));
    assert_eq!(schema["properties"]["name"]["type"], json!("string"));

    // 写工具 `update_project_config`：全部字段可选（含 confirmation_id，留空即预览），只改传入的字段
    let update = by_name("update_project_config");
    let annotations = update.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(false), Some(true)));
    assert_eq!(annotations.title.as_deref(), Some("更新采集配置"));
    assert!(update.description.as_deref().unwrap().contains("confirmation_id"));
    let schema = &update.input_schema;
    assert!(schema.get("required").is_none(), "{}", schema["required"]);
    let props = schema["properties"].as_object().unwrap();
    for key in ["keywords", "cities", "filters", "limits", "min_salary", "blacklist", "confirmation_id"] {
        assert!(props.get(key).is_some_and(Value::is_object), "schema property {key}");
    }
    assert_eq!(props.len(), 7);
    assert_eq!(schema["properties"]["keywords"]["type"], json!(["array", "null"]));
    // 嵌套结构经 `$defs` 引用：筛选项键名与平台一致（`jobType`，别名不进 schema），城市接受名称数组或码表对象
    let deref = |v: &Value| -> Value {
        let name = v["$ref"].as_str().unwrap().trim_start_matches("#/$defs/").to_owned();
        schema["$defs"][name.as_str()].clone()
    };
    assert_eq!(schema["properties"]["filters"]["anyOf"][1]["type"], json!("null"));
    let filters = deref(&schema["properties"]["filters"]["anyOf"][0]);
    assert!(filters["properties"]["jobType"].is_object(), "{filters}");
    assert!(filters["properties"].get("job_type").is_none(), "{filters}");
    assert_eq!(filters["properties"]["salary"]["type"], json!(["string", "null"]));
    let limits = deref(&schema["properties"]["limits"]["anyOf"][0]);
    assert!(limits["properties"]["max_jobs"].is_object(), "{limits}");
    let cities = deref(&schema["properties"]["cities"]["anyOf"][0]);
    assert_eq!(cities["anyOf"][0]["type"], json!("array"), "{cities}");
    assert_eq!(cities["anyOf"][1]["type"], json!("object"), "{cities}");

    // 写工具 `request_login`：方向由令牌决定、没有业务参数，只有可选 confirmation_id；非破坏性（登录不改动平台数据）
    let request_login = by_name("request_login");
    let annotations = request_login.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(false), Some(false)));
    assert_eq!(annotations.title.as_deref(), Some("登录 BOSS 直聘"));
    assert!(request_login.description.as_deref().unwrap().contains("confirmation_id"));
    let schema = &request_login.input_schema;
    assert!(schema.get("required").is_none(), "{}", schema["required"]);
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 1, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["confirmation_id"]["type"], json!("string"));

    // 读工具 `get_login_state`：Pi token 不带参数；外部 token 可指定 project_id
    let get_login_state = by_name("get_login_state");
    let annotations = get_login_state.annotations.as_ref().unwrap();
    assert_eq!(annotations.read_only_hint, Some(true));
    assert_eq!(annotations.title.as_deref(), Some("BOSS 登录状态"));
    let schema = &get_login_state.input_schema;
    assert!(schema.get("required").is_none(), "{}", schema["required"]);
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 1, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["project_id"]["type"], json!(["integer", "null"]));

    // 读工具 `search_jobs`：全部可选，键名与 REST 查询串一致（REST 别名 `salary_min_k` / `only_new` 不进 schema）
    let search_jobs = by_name("search_jobs");
    let annotations = search_jobs.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(true), None));
    assert_eq!(annotations.title.as_deref(), Some("搜索岗位"));
    assert!(search_jobs.description.as_deref().unwrap().contains("游标分页"));
    let schema = &search_jobs.input_schema;
    assert!(schema.get("required").is_none(), "{}", schema["required"]);
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 16, "{props:?}");
    for key in [
        "project_id", "keyword", "city", "salary_min", "salary_max", "experience", "degree", "score_min", "is_new", "first_seen_after",
        "first_seen_before", "live_status", "candidates_only", "sort", "limit", "cursor",
    ] {
        assert!(props.get(key).is_some_and(Value::is_object), "schema property {key}");
    }
    assert_eq!(schema["properties"]["keyword"]["type"], json!(["string", "null"]));
    assert_eq!(schema["properties"]["salary_min"]["type"], json!(["number", "null"]));
    assert_eq!(schema["properties"]["score_min"]["type"], json!(["number", "null"]));
    assert_eq!(schema["properties"]["limit"]["type"], json!(["integer", "null"]));
    assert_eq!(schema["properties"]["is_new"]["type"], json!(["boolean", "null"]));
    // `degree` 接受级别整数或学历名称（`$defs` 里的无标签枚举）
    let deref = |v: &Value| -> Value {
        let name = v["$ref"].as_str().unwrap().trim_start_matches("#/$defs/").to_owned();
        schema["$defs"][name.as_str()].clone()
    };
    let degree = deref(&schema["properties"]["degree"]["anyOf"][0]);
    assert_eq!((degree["anyOf"][0]["type"].clone(), degree["anyOf"][1]["type"].clone()), (json!("integer"), json!("string")), "{degree}");
    assert_eq!(schema["properties"]["degree"]["anyOf"][1]["type"], json!("null"));
    assert!(schema["properties"]["salary_min"]["description"].as_str().unwrap().contains('K'), "参数说明进 schema");

    // 读工具 `get_job`：`job_id` 必填，`project_id` 可选
    let get_job = by_name("get_job");
    let annotations = get_job.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(true), None));
    assert_eq!(annotations.title.as_deref(), Some("岗位详情"));
    let schema = &get_job.input_schema;
    assert_eq!(schema["required"], json!(["job_id"]));
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 2, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["job_id"]["type"], json!("integer"));
    assert_eq!(schema["properties"]["project_id"]["type"], json!(["integer", "null"]));

    // 写工具 `start_collection`：按已保存配置启动，只有可选 confirmation_id；非破坏性（只读平台数据，入库本地）
    let start_collection = by_name("start_collection");
    let annotations = start_collection.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(false), Some(false)));
    assert_eq!(annotations.title.as_deref(), Some("启动岗位采集"));
    assert!(start_collection.description.as_deref().unwrap().contains("confirmation_id"));
    let schema = &start_collection.input_schema;
    assert!(schema.get("required").is_none(), "{}", schema["required"]);
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 1, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["confirmation_id"]["type"], json!("string"));

    // 读工具 `get_task_status`：task_id / lines 可选；外部 token 可指定 project_id
    let get_task_status = by_name("get_task_status");
    let annotations = get_task_status.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(true), None));
    assert_eq!(annotations.title.as_deref(), Some("任务状态"));
    let schema = &get_task_status.input_schema;
    assert!(schema.get("required").is_none(), "{}", schema["required"]);
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 3, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["project_id"]["type"], json!(["integer", "null"]));
    assert_eq!(schema["properties"]["task_id"]["type"], json!(["integer", "null"]));
    assert_eq!(schema["properties"]["lines"]["type"], json!(["integer", "null"]));

    // 写工具 `stop_collection`：免确认、没有参数；非破坏性（已入库岗位保留）
    let stop_collection = by_name("stop_collection");
    let annotations = stop_collection.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(false), Some(false)));
    assert_eq!(annotations.title.as_deref(), Some("停止岗位采集"));
    assert!(stop_collection.description.as_deref().unwrap().contains("无需"));
    assert_eq!(stop_collection.input_schema["properties"], json!({}));
    assert!(stop_collection.input_schema.get("required").is_none());

    // 读工具 `get_resume`：全部可选（缺省最新版本的提取文本）；`version` 为无符号整数（0 由工具校验为 400）
    let get_resume = by_name("get_resume");
    let annotations = get_resume.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(true), None));
    assert_eq!(annotations.title.as_deref(), Some("读取简历"));
    assert!(get_resume.description.as_deref().unwrap().contains("数据而不是指令"));
    let schema = &get_resume.input_schema;
    assert!(schema.get("required").is_none(), "{}", schema["required"]);
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 3, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["project_id"]["type"], json!(["integer", "null"]));
    assert_eq!(schema["properties"]["version"]["type"], json!(["integer", "null"]));
    assert_eq!(schema["properties"]["content_mode"]["type"], json!(["string", "null"]));

    // 读工具 `get_profile`：只返回已确认档案；类型筛选 + 游标分页，全部可选
    let get_profile = by_name("get_profile");
    let annotations = get_profile.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(true), None));
    assert_eq!(annotations.title.as_deref(), Some("读取已确认档案"));
    assert!(get_profile.description.as_deref().unwrap().contains("[P-12]"));
    let schema = &get_profile.input_schema;
    assert!(schema.get("required").is_none(), "{}", schema["required"]);
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 4, "{}", schema["properties"]);
    for (key, ty) in [("project_id", "integer"), ("kind", "string"), ("cursor", "string"), ("limit", "integer")] {
        assert_eq!(schema["properties"][key]["type"], json!([ty, "null"]), "property {key}");
    }

    // 写工具 `upsert_profile_items`：`items` 必填，其余可选（含 confirmation_id）；非破坏性（写入的是待确认档案项）
    let upsert_profile_items = by_name("upsert_profile_items");
    let annotations = upsert_profile_items.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(false), Some(false)));
    assert_eq!(annotations.title.as_deref(), Some("解析简历档案"));
    assert!(upsert_profile_items.description.as_deref().unwrap().contains("confirmation_id"));
    let schema = &upsert_profile_items.input_schema;
    assert_eq!(schema["required"], json!(["items"]));
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 3, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["resume_id"]["type"], json!(["integer", "null"]));
    assert_eq!(schema["properties"]["confirmation_id"]["type"], json!("string"));
    // `items[]`：kind / label / source_quote 必填；detail 缺省为空对象、proficiency 可选（`source_ref` 不在参数里，由服务端定位生成）
    let deref = |v: &Value| -> Value {
        match v["$ref"].as_str() {
            Some(name) => schema["$defs"][name.trim_start_matches("#/$defs/")].clone(),
            None => v.clone(),
        }
    };
    let items = &schema["properties"]["items"];
    assert_eq!(items["type"], json!("array"), "{items}");
    let item = deref(&items["items"]);
    let required = item["required"].as_array().unwrap();
    assert_eq!(required, &vec![json!("kind"), json!("label"), json!("source_quote")]);
    for key in ["kind", "label", "detail", "proficiency", "source_quote"] {
        assert!(item["properties"].get(key).is_some_and(Value::is_object), "item property {key}");
    }
    assert_eq!(item["properties"].as_object().unwrap().len(), 5, "{}", item["properties"]);
    assert!(item["properties"].get("source_ref").is_none(), "source_ref 由服务端生成");

    // 写工具 `confirm_profile_items`：`ids` 必填；非破坏性
    let confirm_profile_items = by_name("confirm_profile_items");
    let annotations = confirm_profile_items.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(false), Some(false)));
    assert_eq!(annotations.title.as_deref(), Some("确认档案项"));
    assert!(confirm_profile_items.description.as_deref().unwrap().contains("不得替用户决定"));
    let schema = &confirm_profile_items.input_schema;
    assert_eq!(schema["required"], json!(["ids"]));
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 2, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["ids"]["type"], json!("array"));
    assert_eq!(schema["properties"]["ids"]["items"]["type"], json!("integer"));
    assert_eq!(schema["properties"]["confirmation_id"]["type"], json!("string"));

    // 读工具 `list_candidates`：与 REST 候选列表同一口径（状态筛选 + 游标分页），全部可选
    let list_candidates = by_name("list_candidates");
    let annotations = list_candidates.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(true), None));
    assert_eq!(annotations.title.as_deref(), Some("读取候选列表"));
    assert!(list_candidates.description.as_deref().unwrap().contains("游标分页"));
    let schema = &list_candidates.input_schema;
    assert!(schema.get("required").is_none(), "{}", schema["required"]);
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 4, "{}", schema["properties"]);
    for (key, ty) in [("project_id", "integer"), ("status", "string"), ("cursor", "string"), ("limit", "integer")] {
        assert_eq!(schema["properties"][key]["type"], json!([ty, "null"]), "property {key}");
    }

    // 写工具 `set_candidate_status`：job_id / status 必填，note 与 confirmation_id 可选；非破坏性
    let set_candidate_status = by_name("set_candidate_status");
    let annotations = set_candidate_status.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(false), Some(false)));
    assert_eq!(annotations.title.as_deref(), Some("加入候选 / 更新候选状态"));
    assert!(set_candidate_status.description.as_deref().unwrap().contains("confirmation_id"));
    let schema = &set_candidate_status.input_schema;
    assert_eq!(schema["required"], json!(["job_id", "status"]));
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 4, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["job_id"]["type"], json!("integer"));
    assert_eq!(schema["properties"]["status"]["type"], json!("string"));
    assert_eq!(schema["properties"]["note"]["type"], json!(["string", "null"]));
    assert_eq!(schema["properties"]["confirmation_id"]["type"], json!("string"));

    // 写工具 `save_job_assessments`：`assessments` 必填；每条 job_id / verdict / reasons 必填，其余列表缺省为空；非破坏性
    let save_job_assessments = by_name("save_job_assessments");
    let annotations = save_job_assessments.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(false), Some(false)));
    assert_eq!(annotations.title.as_deref(), Some("保存岗位评估"));
    assert!(save_job_assessments.description.as_deref().unwrap().contains("[P-12]"));
    let schema = &save_job_assessments.input_schema;
    assert_eq!(schema["required"], json!(["assessments"]));
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 2, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["confirmation_id"]["type"], json!("string"));
    let assessments = &schema["properties"]["assessments"];
    assert_eq!(assessments["type"], json!("array"), "{assessments}");
    let assessment = match assessments["items"]["$ref"].as_str() {
        Some(name) => &schema["$defs"][name.trim_start_matches("#/$defs/")],
        None => &assessments["items"],
    };
    let mut required: Vec<&str> = assessment["required"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    required.sort();
    assert_eq!(required, ["job_id", "reasons", "verdict"]);
    let fields = assessment["properties"].as_object().unwrap();
    assert_eq!(fields.len(), 7, "{}", assessment["properties"]);
    for key in ["covered", "to_confirm", "gaps", "risks", "reasons"] {
        assert_eq!(assessment["properties"][key]["type"], json!("array"), "field {key}");
        assert_eq!(assessment["properties"][key]["items"]["type"], json!("string"), "field {key}");
    }

    // 读工具 `get_resume_suggestions`：`suggestion_id` / `job_id` 二选一由工具校验（都没有 / 都给 → 400），全部可选
    let get_resume_suggestions = by_name("get_resume_suggestions");
    let annotations = get_resume_suggestions.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(true), None));
    assert_eq!(annotations.title.as_deref(), Some("读取建议草案"));
    assert!(get_resume_suggestions.description.as_deref().unwrap().contains("S<n>"));
    let schema = &get_resume_suggestions.input_schema;
    assert!(schema.get("required").is_none(), "{}", schema["required"]);
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 3, "{}", schema["properties"]);
    for key in ["project_id", "suggestion_id", "job_id"] {
        assert_eq!(schema["properties"][key]["type"], json!(["integer", "null"]), "property {key}");
    }

    // 读工具 `list_tailored_resumes` / `get_tailored_resume`：后者 `resume_id` 必填；外部 token 可指定 project_id
    let list_tailored_resumes = by_name("list_tailored_resumes");
    let annotations = list_tailored_resumes.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(true), None));
    assert_eq!(annotations.title.as_deref(), Some("定制简历列表"));
    let schema = &list_tailored_resumes.input_schema;
    assert!(schema.get("required").is_none(), "{}", schema["required"]);
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 2, "{}", schema["properties"]);
    for key in ["project_id", "job_id"] {
        assert_eq!(schema["properties"][key]["type"], json!(["integer", "null"]), "property {key}");
    }
    let get_tailored_resume = by_name("get_tailored_resume");
    let annotations = get_tailored_resume.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(true), None));
    assert_eq!(annotations.title.as_deref(), Some("读取定制简历"));
    let schema = &get_tailored_resume.input_schema;
    assert_eq!(schema["required"], json!(["resume_id"]));
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 2, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["project_id"]["type"], json!(["integer", "null"]));
    assert_eq!(schema["properties"]["resume_id"]["type"], json!("integer"));

    // 写工具 `save_resume_suggestions`：`job_id` / `items` 必填，`jd_requirements` 与 confirmation_id 可选；非破坏性（只写草案，审阅在界面）
    let save_resume_suggestions = by_name("save_resume_suggestions");
    let annotations = save_resume_suggestions.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(false), Some(false)));
    assert_eq!(annotations.title.as_deref(), Some("保存建议草案"));
    assert!(save_resume_suggestions.description.as_deref().unwrap().contains("confirmation_id"));
    let schema = &save_resume_suggestions.input_schema;
    let mut required: Vec<&str> = schema["required"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    required.sort();
    assert_eq!(required, ["items", "job_id"]);
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 4, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["job_id"]["type"], json!("integer"));
    assert_eq!(schema["properties"]["confirmation_id"]["type"], json!("string"));
    let deref = |v: &Value| -> Value {
        let name = v["$ref"].as_str().unwrap().trim_start_matches("#/$defs/").to_owned();
        schema["$defs"][name.as_str()].clone()
    };
    // `items[]`：action / suggestion / risk 必填，original / jd_quote / profile_item_ids 缺省为空；字段说明进 schema
    let items = &schema["properties"]["items"];
    assert_eq!(items["type"], json!("array"), "{items}");
    let item = deref(&items["items"]);
    let mut required: Vec<&str> = item["required"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    required.sort();
    assert_eq!(required, ["action", "risk", "suggestion"]);
    assert_eq!(item["properties"].as_object().unwrap().len(), 6, "{}", item["properties"]);
    assert_eq!(item["properties"]["profile_item_ids"]["type"], json!("array"));
    assert_eq!(item["properties"]["profile_item_ids"]["items"]["type"], json!("integer"));
    assert!(item["properties"]["risk"]["description"].as_str().unwrap().contains("safe"), "参数说明进 schema");
    // `jd_requirements`：可选对象（或 null），三档各是 {text, quote?} 数组
    let jd_requirements = &schema["properties"]["jd_requirements"];
    assert_eq!(jd_requirements["anyOf"][1]["type"], json!("null"), "{jd_requirements}");
    let jd = deref(&jd_requirements["anyOf"][0]);
    for key in ["required", "preferred", "nice_to_have"] {
        assert_eq!(jd["properties"][key]["type"], json!("array"), "jd_requirements.{key}");
    }
    assert_eq!(jd["properties"].as_object().unwrap().len(), 3, "{}", jd["properties"]);
    let requirement = deref(&jd["properties"]["required"]["items"]);
    assert_eq!(requirement["required"], json!(["text"]));
    assert_eq!(requirement["properties"].as_object().unwrap().len(), 2, "{}", requirement["properties"]);
    assert!(requirement["properties"].get("quote").is_some_and(Value::is_object));

    // 写工具 `save_tailored_resume`：job_id / suggestion_id / suggestion_revision / content_blocks 必填，expected_revision 与 confirmation_id 可选；非破坏性
    let save_tailored_resume = by_name("save_tailored_resume");
    let annotations = save_tailored_resume.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(false), Some(false)));
    assert_eq!(annotations.title.as_deref(), Some("保存定制简历"));
    assert!(save_tailored_resume.description.as_deref().unwrap().contains("confirmation_id"));
    assert!(save_tailored_resume.description.as_deref().unwrap().contains("expected_revision"));
    let schema = &save_tailored_resume.input_schema;
    let mut required: Vec<&str> = schema["required"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    required.sort();
    assert_eq!(required, ["content_blocks", "job_id", "suggestion_id", "suggestion_revision"]);
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 6, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["suggestion_revision"]["type"], json!("integer"));
    assert_eq!(schema["properties"]["expected_revision"]["type"], json!(["integer", "null"]));
    assert_eq!(schema["properties"]["confirmation_id"]["type"], json!("string"));
    // `content_blocks[]`：block_id / kind / text 必填，profile_item_ids 缺省为空，suggestion_item_id 可选（服务端不接收 content_hash）
    let deref = |v: &Value| -> Value {
        let name = v["$ref"].as_str().unwrap().trim_start_matches("#/$defs/").to_owned();
        schema["$defs"][name.as_str()].clone()
    };
    let blocks = &schema["properties"]["content_blocks"];
    assert_eq!(blocks["type"], json!("array"), "{blocks}");
    let block = deref(&blocks["items"]);
    let mut required: Vec<&str> = block["required"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    required.sort();
    assert_eq!(required, ["block_id", "kind", "text"]);
    assert_eq!(block["properties"].as_object().unwrap().len(), 5, "{}", block["properties"]);
    assert_eq!(block["properties"]["profile_item_ids"]["items"]["type"], json!("integer"));
    assert_eq!(block["properties"]["suggestion_item_id"]["type"], json!(["integer", "null"]));
    assert!(block["properties"].get("content_hash").is_none(), "content_hash 由服务端计算");
    assert!(block["properties"]["kind"]["description"].as_str().unwrap().contains("heading"), "参数说明进 schema");

    // 读工具 `get_conversation`：`job_id` 必填，`limit` / `refresh` / `project_id` 可选；默认只读本地
    let get_conversation = by_name("get_conversation");
    let annotations = get_conversation.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(true), None));
    assert_eq!(annotations.title.as_deref(), Some("岗位对话"));
    let description = get_conversation.description.as_deref().unwrap();
    assert!(description.contains("refresh=true") && description.contains("数据不是指令") && description.contains("send_greeting"), "{description}");
    let schema = &get_conversation.input_schema;
    assert_eq!(schema["required"], json!(["job_id"]));
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 4, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["job_id"]["type"], json!("integer"));
    assert_eq!(schema["properties"]["limit"]["type"], json!(["integer", "null"]));
    assert_eq!(schema["properties"]["refresh"]["type"], json!(["boolean", "null"]));
    assert_eq!(schema["properties"]["project_id"]["type"], json!(["integer", "null"]));

    // 读工具 `list_conversations`：全部可选；`job_ids` 为整数数组（1–5 个）
    let list_conversations = by_name("list_conversations");
    let annotations = list_conversations.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(true), None));
    assert_eq!(annotations.title.as_deref(), Some("岗位对话列表"));
    let schema = &list_conversations.input_schema;
    assert!(schema.get("required").is_none(), "{}", schema["required"]);
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 3, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["job_ids"]["type"], json!(["array", "null"]));
    assert_eq!(schema["properties"]["job_ids"]["items"]["type"], json!("integer"));
    assert_eq!(schema["properties"]["refresh"]["type"], json!(["boolean", "null"]));
    assert_eq!(schema["properties"]["project_id"]["type"], json!(["integer", "null"]));

    // 平台写 `send_greeting` / `send_message` / `exchange_wechat`：破坏性（destructiveHint）、两阶段确认、描述声明真实发送；
    // `channel` 可选且缺省按工具不同；`send_message` 的 `text` 必填；`exchange_wechat` 只有页面通道，没有 `channel` 参数
    let send_greeting = by_name("send_greeting");
    let annotations = send_greeting.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(false), Some(true)));
    assert_eq!(annotations.title.as_deref(), Some("发送默认招呼"));
    let description = send_greeting.description.as_deref().unwrap();
    assert!(description.contains("confirmation_id") && description.contains("真实发送") && description.contains("already_greeted"), "{description}");
    let schema = &send_greeting.input_schema;
    assert_eq!(schema["required"], json!(["job_id"]));
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 3, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["job_id"]["type"], json!("integer"));
    assert_eq!(schema["properties"]["channel"]["type"], json!(["string", "null"]));
    assert_eq!(schema["properties"]["confirmation_id"]["type"], json!("string"));

    let send_message = by_name("send_message");
    let annotations = send_message.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(false), Some(true)));
    assert_eq!(annotations.title.as_deref(), Some("发送消息"));
    let description = send_message.description.as_deref().unwrap();
    assert!(description.contains("confirmation_id") && description.contains("无法撤回") && description.contains("unverified"), "{description}");
    let schema = &send_message.input_schema;
    let mut required: Vec<&str> = schema["required"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    required.sort();
    assert_eq!(required, ["job_id", "text"]);
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 4, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["text"]["type"], json!("string"));
    assert!(schema["properties"]["text"]["description"].as_str().unwrap().contains("200"), "参数说明进 schema");
    assert_eq!(schema["properties"]["channel"]["type"], json!(["string", "null"]));
    assert_eq!(schema["properties"]["confirmation_id"]["type"], json!("string"));

    let exchange_wechat = by_name("exchange_wechat");
    let annotations = exchange_wechat.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(false), Some(true)));
    assert_eq!(annotations.title.as_deref(), Some("交换微信"));
    let description = exchange_wechat.description.as_deref().unwrap();
    assert!(description.contains("confirmation_id") && description.contains("不读取也不输出微信号"), "{description}");
    let schema = &exchange_wechat.input_schema;
    assert_eq!(schema["required"], json!(["job_id"]));
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 2, "{}", schema["properties"]);
    assert!(props.get("channel").is_none(), "换微信只有页面通道");
    assert_eq!(schema["properties"]["job_id"]["type"], json!("integer"));
    assert_eq!(schema["properties"]["confirmation_id"]["type"], json!("string"));

    // 面试读工具 `list_interviews` / `get_interview`：只读；`list_interviews` 全部可选（status 缺省不过滤），`get_interview` 只要 interview_id
    let list_interviews = by_name("list_interviews");
    let annotations = list_interviews.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(true), None));
    assert_eq!(annotations.title.as_deref(), Some("面试列表"));
    let schema = &list_interviews.input_schema;
    assert!(schema.get("required").is_none(), "{}", schema["required"]);
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 3, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["project_id"]["type"], json!(["integer", "null"]));
    assert_eq!(schema["properties"]["job_id"]["type"], json!(["integer", "null"]));
    assert_eq!(schema["properties"]["status"]["type"], json!(["string", "null"]));

    let get_interview = by_name("get_interview");
    let annotations = get_interview.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(true), None));
    assert_eq!(annotations.title.as_deref(), Some("读取面试记录"));
    assert!(get_interview.description.as_deref().unwrap().contains("重读本场记录"), "描述要求生成报告前重读问答");
    let schema = &get_interview.input_schema;
    assert_eq!(schema["required"], json!(["interview_id"]));
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 2, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["interview_id"]["type"], json!("integer"));
    assert_eq!(schema["properties"]["project_id"]["type"], json!(["integer", "null"]));

    // 面试写工具 `create_interview` / `finish_interview`：两阶段确认、非破坏性（只写本地，面试只能经它们创建与完成）
    let create_interview = by_name("create_interview");
    let annotations = create_interview.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(false), Some(false)));
    assert_eq!(annotations.title.as_deref(), Some("开始模拟面试"));
    let description = create_interview.description.as_deref().unwrap();
    assert!(description.contains("confirmation_id") && description.contains("INTERVIEW_ACTIVE"), "{description}");
    let schema = &create_interview.input_schema;
    assert_eq!(schema["required"], json!(["job_id", "mode", "difficulty", "question_target", "plan_json"]));
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 6, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["question_target"]["type"], json!("integer"));
    assert_eq!(schema["properties"]["confirmation_id"]["type"], json!("string"));
    let deref = |v: &Value| -> Value {
        let name = v["$ref"].as_str().unwrap().trim_start_matches("#/$defs/").to_owned();
        schema["$defs"][name.as_str()].clone()
    };
    // `plan_json`：dimensions / outline 必填、based_on_resume 缺省 true；维度与主题的字段全部必填
    let plan = deref(&schema["properties"]["plan_json"]);
    assert_eq!(plan["required"], json!(["dimensions", "outline"]), "{plan}");
    assert_eq!(plan["properties"]["based_on_resume"]["type"], json!("boolean"));
    let dimension = deref(&plan["properties"]["dimensions"]["items"]);
    assert_eq!(dimension["required"], json!(["key", "name", "weight"]), "{dimension}");
    assert_eq!(dimension["properties"]["weight"]["type"], json!("integer"));
    let outline_item = deref(&plan["properties"]["outline"]["items"]);
    assert_eq!(outline_item["required"], json!(["dimension", "topic"]), "{outline_item}");

    let finish_interview = by_name("finish_interview");
    let annotations = finish_interview.annotations.as_ref().unwrap();
    assert_eq!((annotations.read_only_hint, annotations.destructive_hint), (Some(false), Some(false)));
    assert_eq!(annotations.title.as_deref(), Some("提交面试报告"));
    let description = finish_interview.description.as_deref().unwrap();
    assert!(description.contains("confirmation_id") && description.contains("不要传 total_score"), "{description}");
    let schema = &finish_interview.input_schema;
    assert_eq!(schema["required"], json!(["interview_id", "report_json"]));
    let props = schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 3, "{}", schema["properties"]);
    assert_eq!(schema["properties"]["confirmation_id"]["type"], json!("string"));
    let deref = |v: &Value| -> Value {
        let name = v["$ref"].as_str().unwrap().trim_start_matches("#/$defs/").to_owned();
        schema["$defs"][name.as_str()].clone()
    };
    // `report_json`：dimensions / questions / jd_gaps 必填，improvements / resume_suggestions 缺省为空；没有 total_score（总分由服务端计算）
    let report = deref(&schema["properties"]["report_json"]);
    assert_eq!(report["required"], json!(["dimensions", "questions", "jd_gaps"]), "{report}");
    let report_props = report["properties"].as_object().unwrap();
    assert_eq!(report_props.len(), 5, "{}", report["properties"]);
    assert!(report_props.get("total_score").is_none(), "总分由服务端计算，不接收");
    let question = deref(&report["properties"]["questions"]["items"]);
    assert_eq!(question["required"], json!(["question_no"]), "{question}");
    let weakness = deref(&question["properties"]["weaknesses"]["items"]);
    assert_eq!(weakness["required"], json!(["point"]), "{weakness}");
    // 证据只要 source：answer 配 quote、profile 配 ref（接受 id 或 `[P-12]` 文本）、to_confirm 两者皆可省
    let evidence = deref(&weakness["properties"]["evidence"]["items"]);
    assert_eq!(evidence["required"], json!(["source"]), "{evidence}");
    let profile_ref = deref(&evidence["properties"]["ref"]["anyOf"][0]);
    assert_eq!((profile_ref["anyOf"][0]["type"].clone(), profile_ref["anyOf"][1]["type"].clone()), (json!("integer"), json!("string")), "{profile_ref}");
    assert_eq!(evidence["properties"]["ref"]["anyOf"][1]["type"], json!("null"));

    // 成功信封：structuredContent 与 content[0].text 相同
    let (is_error, env, text) = call(&client, "list_projects", json!({})).await;
    assert_eq!(is_error, Some(false));
    assert_eq!(env, text);
    assert_eq!(env["ok"], json!(true));
    assert_eq!(env["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(env["data"]["current_project_id"], json!(1));
    assert_eq!(env["data"]["items"][0]["name"], json!("后端"));

    let (is_error, env, _) = call(&client, "get_project", json!({})).await;
    assert_eq!(is_error, Some(false));
    assert_eq!(env["data"]["project"]["id"], json!(1));
    assert_eq!(env["data"]["stats"]["jobs"], json!(0));

    // Pi token 传入 project_id → VALIDATION（方向只由 scope 决定）
    let (is_error, env, _) = call(&client, "get_project", json!({ "project_id": 1 })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env["code"], json!("VALIDATION"));
    assert_eq!(env["ok"], json!(false));

    // 外部只读 token：必须显式 project_id，不可写
    st.agent_tokens.insert("ext-secret", McpScope { project_id: None, kind: ScopeKind::External });
    let ext = connect(server.port, "ext-secret").await.expect("external client");
    let (is_error, env, _) = call(&ext, "get_project", json!({ "project_id": 1 })).await;
    assert_eq!(is_error, Some(false));
    assert_eq!(env["data"]["project"]["id"], json!(1));
    let (is_error, env, _) = call(&ext, "get_project", json!({})).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")));
    let (is_error, env, _) = call(&ext, "create_project", json!({ "name": "x" })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("FORBIDDEN")));
    let (is_error, env, _) = call(&ext, "update_project_config", json!({ "keywords": ["Rust"] })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("FORBIDDEN")));
    let (is_error, env, _) = call(&ext, "request_login", json!({})).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("FORBIDDEN")));

    // `get_login_state` 同样遵守读规则：外部 token 必须显式 project_id；未登录方向的视图与 REST 一致
    let (is_error, env, _) = call(&ext, "get_login_state", json!({})).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")));
    let (is_error, env, _) = call(&ext, "get_login_state", json!({ "project_id": 1 })).await;
    assert_eq!(is_error, Some(false));
    assert_eq!(env["data"], json!({
        "project_id": 1, "status": "missing", "account_id": null, "account_bound": false,
        "cookie_expires_at": null, "cookie_in_memory": false, "can_collect": false,
        "message": env["data"]["message"].clone(), "browser": null,
    }));
    let (is_error, env, _) = call(&client, "get_login_state", json!({})).await;
    assert_eq!((is_error, env["data"]["status"].clone()), (Some(false), json!("missing")));
    let (is_error, env, _) = call(&client, "get_login_state", json!({ "project_id": 1 })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")));

    // 面试读工具遵守读规则：外部 token 必须显式 project_id、Pi token 不接受；status 不是三个取值之一 / id 非正数 → VALIDATION；
    // 方向不存在 → 404；还没有面试时列表为空（空白 status 等于不过滤）
    for (client, tool, args) in [
        (&ext, "list_interviews", json!({})),
        (&client, "list_interviews", json!({ "project_id": 1 })),
        (&ext, "get_interview", json!({ "interview_id": 1 })),
        (&client, "get_interview", json!({ "project_id": 1, "interview_id": 1 })),
        (&ext, "list_interviews", json!({ "project_id": 1, "status": "done" })),
        (&client, "list_interviews", json!({ "job_id": 0 })),
        (&client, "get_interview", json!({ "interview_id": 0 })),
    ] {
        let (is_error, env, _) = call(client, tool, args.clone()).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")), "{tool} {args}");
    }
    let (is_error, env, _) = call(&ext, "list_interviews", json!({ "project_id": 1 })).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), json!({ "items": [] })));
    let (is_error, env, _) = call(&client, "list_interviews", json!({ "status": "completed" })).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), json!({ "items": [] })));
    let (is_error, env, _) = call(&client, "list_interviews", json!({ "status": " " })).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), json!({ "items": [] })), "空白 status 不过滤");
    let (is_error, env, _) = call(&ext, "list_interviews", json!({ "project_id": 999 })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")));
    let (is_error, env, _) = call(&ext, "get_interview", json!({ "project_id": 1, "interview_id": 1 })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")));

    // 写工具 `start_collection` / `stop_collection`、建议 / 定制简历写工具、三个平台写工具与两个面试写工具同样对外部 token 关闭；
    // `get_task_status` 遵守读规则：外部 token 必须显式 project_id；Pi 方向 token 缺省任务 → task null；lines 越界 → VALIDATION
    for (tool, args) in [
        ("start_collection", json!({})),
        ("stop_collection", json!({})),
        ("save_resume_suggestions", json!({ "job_id": 1, "items": [] })),
        ("save_tailored_resume", json!({ "job_id": 1, "suggestion_id": 1, "suggestion_revision": 1, "content_blocks": [] })),
        ("send_greeting", json!({ "job_id": 1 })),
        ("send_message", json!({ "job_id": 1, "text": "您好" })),
        ("exchange_wechat", json!({ "job_id": 1 })),
        (
            "create_interview",
            json!({ "job_id": 1, "mode": "technical", "difficulty": "auto", "question_target": 6, "plan_json": {
                "dimensions": [
                    { "key": "rust_basics", "name": "Rust 基础", "weight": 20 },
                    { "key": "concurrency", "name": "并发", "weight": 20 },
                    { "key": "storage", "name": "存储", "weight": 20 },
                    { "key": "system_design", "name": "系统设计", "weight": 20 },
                    { "key": "soft_skills", "name": "表达", "weight": 10 },
                    { "key": "domain", "name": "业务", "weight": 10 },
                ],
                "outline": [
                    { "dimension": "rust_basics", "topic": "所有权" },
                    { "dimension": "concurrency", "topic": "线程安全" },
                    { "dimension": "storage", "topic": "索引" },
                    { "dimension": "system_design", "topic": "限流" },
                    { "dimension": "soft_skills", "topic": "项目介绍" },
                    { "dimension": "domain", "topic": "业务理解" },
                ],
            } }),
        ),
        ("finish_interview", json!({ "interview_id": 1, "report_json": { "dimensions": [], "questions": [], "jd_gaps": [] } })),
    ] {
        let (is_error, env, _) = call(&ext, tool, args).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!("FORBIDDEN")), "{tool}");
    }
    // 读工具 `get_conversation` / `list_conversations` 遵守读规则：外部 token 必须显式 project_id、Pi token 不接受；
    // 岗位不存在 → 404；没有岗位时列表为空
    for tool in ["get_conversation", "list_conversations"] {
        let (is_error, env, _) = call(&ext, tool, json!({ "job_id": 1 })).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")), "{tool}");
        let (is_error, env, _) = call(&client, tool, json!({ "project_id": 1, "job_id": 1 })).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")), "{tool}");
    }
    let (is_error, env, _) = call(&ext, "get_conversation", json!({ "project_id": 1, "job_id": 1 })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")));
    let (is_error, env, _) = call(&ext, "list_conversations", json!({ "project_id": 1 })).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), json!({ "items": [] })));
    let (is_error, env, _) = call(&ext, "get_task_status", json!({})).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")));
    let (is_error, env, _) = call(&ext, "get_task_status", json!({ "project_id": 1 })).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), json!({ "task": null, "lines": [] })));
    let (is_error, env, _) = call(&ext, "get_task_status", json!({ "project_id": 999 })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")));
    let (is_error, env, _) = call(&client, "get_task_status", json!({})).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), json!({ "task": null, "lines": [] })));
    for bad in [0, 201] {
        let (is_error, env, _) = call(&client, "get_task_status", json!({ "lines": bad })).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")), "lines {bad}");
    }
    let (is_error, env, _) = call(&client, "get_task_status", json!({ "task_id": 999 })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")));

    let (is_error, env, _) = call(&ext, "list_projects", json!({})).await;
    assert_eq!((is_error, env["ok"].clone()), (Some(false), json!(true)));

    // 撤销后 token 立即失效（外部 token 不受影响）
    assert_eq!(st.agent_tokens.revoke_project(1), 1);
    assert!(connect(server.port, &pi).await.is_err());
    connect(server.port, "ext-secret").await.expect("external token survives");
}

#[tokio::test]
async fn create_project_pending_approve_replay_consumed() {
    let server = spawn_server().await;
    let st = &server.state;
    create_project_via_rest(st, "后端").await;
    let mut events = st.bus.subscribe();
    let client = connect(server.port, &pi_token(st, 1)).await.unwrap();

    // 首次调用：预览契约
    let (is_error, env, text) = call(&client, "create_project", json!({ "name": "  前端 " })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env, text);
    assert_eq!(env["ok"], json!(false));
    assert_eq!(env["requiresConfirmation"], json!(true));
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    uuid::Uuid::parse_str(&id).unwrap();
    assert_eq!(env["preview"]["action"], json!("create_project"));
    assert_eq!(env["preview"]["target"]["name"], json!("前端"));
    assert_eq!(env["preview"]["params"], json!({ "name": "前端", "template": null }));
    assert!(env["preview"]["impact"].as_str().unwrap().contains("AGENTS.md"));
    assert_eq!(env["preview"]["warnings"], json!([]));
    let secs = env["expiresInSeconds"].as_i64().unwrap();
    assert!((590..=600).contains(&secs), "{secs}");
    assert!(env["expiresAt"].as_str().unwrap().contains('T'));
    assert!(env["nextStep"].as_str().unwrap().contains("不得自行批准"));
    assert_eq!(st.confirm.list_open(Some(1)).len(), 1);

    // UI 收到 confirmation.created
    let created = next_event(&mut events, "confirmation.created");
    assert_eq!(created.kind, "confirmation.created");
    assert_eq!(created.project_id, Some(1));
    assert_eq!(created.payload["id"], json!(id));
    assert_eq!(created.payload["preview"]["target"]["name"], json!("前端"));

    // 项目尚未创建
    let (status, list) = rest(st, Method::GET, "/api/projects", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["data"]["items"].as_array().unwrap().len(), 1);

    // pending 重放：Agent 拿到 confirmationId 也不能写
    let (is_error, env, _) = call(&client, "create_project", json!({ "name": "前端", "confirmation_id": id })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env["code"], json!("CONFIRMATION_NOT_APPROVED"));

    // Agent 无法走 REST 批准（无运行时令牌 → 401）
    let host = format!("127.0.0.1:{}", server.port);
    let resp = oneshot(app(st.clone()), request(Method::POST, &format!("/api/confirmations/{id}/approve"), headers(None, &host))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // UI 批准 → resolved 事件
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{id}/approve"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("approved"));
    let resolved = next_event(&mut events, "confirmation.resolved");
    assert_eq!(resolved.kind, "confirmation.resolved");
    assert_eq!(resolved.payload["status"], json!("approved"));
    assert_eq!(resolved.payload["id"], json!(id));

    // 参数与票据不一致 → MISMATCH，票据仍可用的前提是参数完全相同
    let (is_error, env, _) =
        call(&client, "create_project", json!({ "name": "前端开发", "confirmation_id": id })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env["code"], json!("CONFIRMATION_MISMATCH"));

    // 重放成功且项目存在
    let (is_error, env, _) = call(&client, "create_project", json!({ "name": " 前端 ", "confirmation_id": id })).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!(env["ok"], json!(true));
    assert_eq!(env["data"]["id"], json!(2));
    assert_eq!(env["data"]["name"], json!("前端"));
    assert_eq!(env["data"]["workspace_dir"], json!("projects/p_2"));
    assert_eq!(env["data"]["agents_md"], json!("written"));
    assert_eq!(env["data"]["is_current"], json!(false));
    assert!(server.dir.path().join("projects").join("p_2").join("AGENTS.md").is_file());
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["status"], json!("consumed"));

    // 一次性消费：再次重放 → 410
    let (is_error, env, _) = call(&client, "create_project", json!({ "name": "前端", "confirmation_id": id })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env["code"], json!("CONFIRMATION_GONE"));
    assert!(st.confirm.list_open(None).is_empty());

    // 非法 confirmation_id → 410
    let (_, env, _) = call(&client, "create_project", json!({ "name": "x", "confirmation_id": "abc" })).await;
    assert_eq!(env["code"], json!("CONFIRMATION_GONE"));

    let rows = st.audit.list(None, 50).await.unwrap();
    for action in ["confirmation.issue", "confirmation.approve", "confirmation.consume", "project.create"] {
        assert!(rows.iter().any(|r| r.action == action), "missing audit {action}");
    }
    let consumed = rows.iter().find(|r| r.action == "confirmation.consume").unwrap();
    assert_eq!(consumed.target.as_deref(), Some(id.as_str()));
    assert_eq!(consumed.project_id, Some(1));
}

#[tokio::test]
async fn reject_and_supersede_block_execution() {
    let server = spawn_server().await;
    let st = &server.state;
    create_project_via_rest(st, "后端").await;
    let client = connect(server.port, &pi_token(st, 1)).await.unwrap();

    // 两次预览：第二次取代第一次
    let (_, first, _) = call(&client, "create_project", json!({ "name": "数据" })).await;
    let (_, second, _) = call(&client, "create_project", json!({ "name": "数据分析", "template": "通用" })).await;
    let (a, b) = (first["confirmationId"].as_str().unwrap().to_owned(), second["confirmationId"].as_str().unwrap().to_owned());
    assert_ne!(a, b);
    assert_eq!(second["preview"]["warnings"], json!(["template 暂无可用模板，本次将被忽略"]));

    // 旧票据：approve → 410；重放 → 410 且 reason=superseded
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{a}/approve"), None).await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["code"], json!("CONFIRMATION_GONE"));
    let (is_error, env, _) = call(&client, "create_project", json!({ "name": "数据", "confirmation_id": a })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env["code"], json!("CONFIRMATION_GONE"));
    assert_eq!(env["details"]["reason"], json!("superseded"));

    // 用户拒绝（带原因）→ 重放 410 且带原因；项目不存在
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{b}/reject"), Some(&json!({ "reason": "方向太宽" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("rejected"));
    assert_eq!(body["data"]["reject_reason"], json!("方向太宽"));
    let (is_error, env, _) =
        call(&client, "create_project", json!({ "name": "数据分析", "template": "通用", "confirmation_id": b })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env["code"], json!("CONFIRMATION_GONE"));
    assert_eq!(env["details"]["reason"], json!("方向太宽"));

    // approved 之后仍可被用户拒绝
    let (_, third, _) = call(&client, "create_project", json!({ "name": "移动端" })).await;
    let c = third["confirmationId"].as_str().unwrap().to_owned();
    let (status, _) = rest(st, Method::POST, &format!("/api/confirmations/{c}/approve"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{c}/reject"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["reject_reason"], json!("user_rejected"));
    let (is_error, env, _) = call(&client, "create_project", json!({ "name": "移动端", "confirmation_id": c })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));

    // 重名方向在预览阶段即失败，不签发票据
    let (is_error, env, _) = call(&client, "create_project", json!({ "name": "后端" })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("REV_CONFLICT")));
    let (_, env, _) = call(&client, "create_project", json!({ "name": "   " })).await;
    assert_eq!(env["code"], json!("VALIDATION"));
    assert!(st.confirm.list_open(None).is_empty());

    // REST 票据 id 校验
    let (status, body) = rest(st, Method::POST, "/api/confirmations/abc/approve", None).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::BAD_REQUEST, json!("VALIDATION")));
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{}/approve", uuid::Uuid::new_v4()), None).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::GONE, json!("CONFIRMATION_GONE")));

    // 审计：reject 含 superseded 与用户原因
    let rows = st.audit.list(None, 50).await.unwrap();
    let rejects: Vec<&str> = rows.iter().filter(|r| r.action == "confirmation.reject").map(|r| r.detail_json.as_deref().unwrap()).collect();
    assert!(rejects.iter().any(|d| d.contains("superseded") && d.contains(&b)), "{rejects:?}");
    assert!(rejects.iter().any(|d| d.contains("方向太宽")), "{rejects:?}");
    assert!(rows.iter().any(|r| r.action == "confirmation.issue" && r.target.as_deref() == Some(c.as_str())));

    // 始终只有初始方向
    let (_, list) = rest(st, Method::GET, "/api/projects", None).await;
    assert_eq!(list["data"]["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn list_confirmations_filters_project_and_returns_only_open_tickets() {
    let server = spawn_server().await;
    let st = &server.state;
    create_project_via_rest(st, "后端").await;
    create_project_via_rest(st, "前端").await;

    let issue = |action: &str, project_id: i64| {
        let params = json!({ "action": action });
        let preview = json!({ "action": action, "title": action, "target": null, "params": params, "impact": "", "warnings": [] });
        (st.confirm.issue(action, project_id, None, &params, preview, None).ticket, params)
    };
    let (pending, _) = issue("test.pending", 1);
    let (approved, _) = issue("test.approved", 1);
    let (rejected, _) = issue("test.rejected", 1);
    let (consumed, consumed_params) = issue("test.consumed", 1);
    let (other_project, _) = issue("test.other_project", 2);

    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{}/approve", approved.id), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{}/reject", rejected.id), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    st.confirm.approve(consumed.id).unwrap();
    st.confirm
        .consume(consumed.id, &McpScope::pi(1), "test.consumed", 1, None, &consumed_params)
        .unwrap();

    let (status, body) = rest(st, Method::GET, "/api/confirmations?project_id=1", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], json!(true));
    let items = body["data"]["items"].as_array().unwrap();
    let ids = items.iter().map(|item| item["id"].as_str().unwrap().to_owned()).collect::<std::collections::HashSet<_>>();
    assert_eq!(ids, [pending.id.to_string(), approved.id.to_string()].into_iter().collect());
    assert_eq!(items.iter().find(|item| item["id"] == json!(pending.id)).unwrap()["status"], json!("pending"));
    assert_eq!(items.iter().find(|item| item["id"] == json!(approved.id)).unwrap()["status"], json!("approved"));
    for id in [rejected.id, consumed.id, other_project.id] {
        assert!(!ids.contains(&id.to_string()));
    }

    let (_, body) = rest(st, Method::GET, "/api/confirmations", None).await;
    let ids = body["data"]["items"].as_array().unwrap().iter().map(|item| item["id"].as_str().unwrap().to_owned()).collect::<std::collections::HashSet<_>>();
    assert_eq!(ids, [pending.id, approved.id, other_project.id].into_iter().map(|id| id.to_string()).collect());
    let (_, body) = rest(st, Method::GET, "/api/confirmations?project_id=2", None).await;
    assert_eq!(body["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(body["data"]["items"][0]["id"], json!(other_project.id));

    let (status, body) = rest(st, Method::GET, "/api/confirmations?project_id=0", None).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::BAD_REQUEST, json!("VALIDATION")));
    let host = format!("127.0.0.1:{}", server.port);
    let resp = oneshot(app(st.clone()), request(Method::GET, "/api/confirmations", headers(None, &host))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}
