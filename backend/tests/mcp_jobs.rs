//! MCP 岗位读工具（PRD F-06-03 / AC-06-2）：`search_jobs` / `get_job` 与 REST `GET /api/jobs`、`GET /api/jobs/:id`
//! 共用同一查询层，这里用同一份数据集逐条对照两边返回（`common::jobs`）。参数键名与 REST 查询串一致、
//! 范围错误 → `VALIDATION`、页长上限 50；作用域规则（Pi token 不带 `project_id`、外部 token 必须带）与方向隔离
//! 同样适用于岗位；`get_job` 查看后清零 `is_new`。

mod common;

use std::collections::BTreeMap;

use axum::http::{Method, StatusCode};
use bossagent_backend::mcp::{McpScope, ScopeKind};
use bossagent_backend::scoring::coarse::FIT_PRIORITY;
use bossagent_backend::state::AppState;
use common::jobs::{names, pct, seed};
use common::mcp::{call, connect, create_project_via_rest, pi_token, rest, spawn_server, Client, Server};
use rmcp::model::{CallToolRequestParams, ContentBlock};
use serde_json::{json, Value};

type Ids = BTreeMap<&'static str, i64>;
/// 期望的 `(total, boss_job_id 列表)`。
type Want = (i64, Vec<&'static str>);

/// 起服务、建方向、入库六条岗位，再用 Pi 方向 token 连一个 MCP 客户端。
async fn setup() -> (Server, i64, Ids, Client) {
    let st = spawn_server().await;
    let project_id = create_project_via_rest(&st.state, "后端").await["id"].as_i64().unwrap();
    let ids = seed(&st.state, project_id).await;
    let client = connect(st.port, &pi_token(&st.state, project_id)).await.expect("pi client");
    (st, project_id, ids, client)
}

/// 调 `search_jobs`，断言成功信封且 `structuredContent` 与 `content[0].text` 一致，再与 REST `GET /api/jobs{query}`
/// 的 `data` 全等（items / next_cursor / total）；返回 `data`。
async fn assert_same(client: &Client, state: &AppState, args: Value, query: &str) -> Value {
    let (is_error, env, text) = call(client, "search_jobs", args.clone()).await;
    assert_eq!(is_error, Some(false), "{args}: {env}");
    assert_eq!(env, text, "{args}");
    assert_eq!(env["ok"], json!(true));
    let (status, body) = rest(state, Method::GET, &format!("/api/jobs{query}"), None).await;
    assert_eq!(status, StatusCode::OK, "{query}: {body}");
    assert_eq!(env["data"], body["data"], "{args} vs {query}");
    env["data"].clone()
}

async fn expect(client: &Client, state: &AppState, ids: &Ids, args: Value, query: &str, want: Want) {
    let data = assert_same(client, state, args, query).await;
    assert_eq!((data["total"].as_i64().unwrap(), names(&data, ids)), want);
}

/// 用游标翻完所有页，每页都与 REST 逐条对照（含 next_cursor），`total` 不随翻页变化；返回每页的 `boss_job_id`。
async fn walk(client: &Client, state: &AppState, ids: &Ids, base: Value, base_query: &str, total: i64) -> Vec<Vec<&'static str>> {
    let mut pages = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let (args, query) = match &cursor {
            Some(c) => {
                let mut args = base.clone();
                args["cursor"] = json!(c);
                (args, format!("{base_query}&cursor={}", pct(c)))
            }
            None => (base.clone(), base_query.to_owned()),
        };
        let data = assert_same(client, state, args, &query).await;
        assert_eq!(data["total"], total);
        pages.push(names(&data, ids));
        cursor = data["next_cursor"].as_str().map(str::to_owned);
        assert!(cursor.is_none() || pages.len() < 10, "翻页未终止：{cursor:?}");
        if cursor.is_none() {
            return pages;
        }
    }
}

#[tokio::test]
async fn search_jobs_matches_rest_for_every_filter_and_sort() {
    let (st, _project_id, ids, client) = setup().await;
    // 缺省：最新优先，卡片字段与 REST 完全一致（不含 JD / 福利）
    let data = assert_same(&client, &st.state, json!({}), "").await;
    assert_eq!(names(&data, &ids), ["j6", "j5", "j4", "j3", "j2", "j1"]);
    assert_eq!(data["items"][0]["title"], "Python 开发");
    assert_eq!(data["items"][0]["coarse_score"], json!(2.5));
    assert!(data["items"][0].get("description").is_none() && data["items"][0].get("welfare").is_none());
    assert!(data["next_cursor"].is_null());

    // 每个筛选维度 + 排序：MCP 参数对象 vs REST 查询串（中文与符号由 pct 转义），结果与预期一致
    let cases: Vec<(Value, String, Want)> = vec![
        (json!({ "limit": 1 }), "?limit=1".to_owned(), (6, vec!["j6"])),
        (json!({ "keyword": "Rust", "sort": "score" }), "?keyword=Rust&sort=score".to_owned(), (3, vec!["j1", "j5", "j3"])),
        (json!({ "keyword": "阿里" }), format!("?keyword={}", pct("阿里")), (1, vec!["j4"])),
        (json!({ "city": "上海", "salary_min": 20, "salary_max": 60 }), format!("?city={}&salary_min=20&salary_max=60", pct("上海")), (2, vec!["j5", "j1"])),
        (json!({ "experience": "3-5年", "degree": "本科" }), format!("?experience={}&degree={}", pct("3-5年"), pct("本科")), (2, vec!["j4", "j1"])),
        (json!({ "degree": 4, "sort": "salary" }), "?degree=4&sort=salary".to_owned(), (3, vec!["j5", "j2", "j3"])),
        (json!({ "live_status": "closed", "score_min": 3 }), "?live_status=closed&score_min=3".to_owned(), (1, vec!["j2"])),
        (json!({ "first_seen_after": "2026-01-02", "first_seen_before": "2026-01-02" }), "?first_seen_after=2026-01-02&first_seen_before=2026-01-02".to_owned(), (2, vec!["j5", "j4"])),
        (json!({ "is_new": true }), "?is_new=1".to_owned(), (6, vec!["j6", "j5", "j4", "j3", "j2", "j1"])),
        (json!({ "candidates_only": true }), "?candidates_only=1".to_owned(), (0, vec![])),
        (json!({ "sort": "salary" }), "?sort=salary".to_owned(), (6, vec!["j5", "j4", "j2", "j1", "j6", "j3"])),
        (json!({ "sort": "latest", "limit": 50 }), "?sort=latest&limit=50".to_owned(), (6, vec!["j6", "j5", "j4", "j3", "j2", "j1"])),
    ];
    for (args, query, want) in &cases {
        expect(&client, &st.state, &ids, args.clone(), query, want.clone()).await;
    }
    // limit=1 有下一页游标，且与 REST 的游标相同
    let data = assert_same(&client, &st.state, json!({ "limit": 1 }), "?limit=1").await;
    assert!(data["next_cursor"].as_str().unwrap().starts_with("latest|"));

    // 候选人：只有进入候选人流程的岗位
    let (j2, project_id) = (ids["j2"], _project_id);
    st.state
        .db
        .with_conn(move |c| {
            c.execute("INSERT INTO candidates (project_id, job_id, status, note, created_at, updated_at) VALUES (?1, ?2, 'contacted', '已沟通', '2026-01-05T00:00:00Z', '2026-01-05T00:00:00Z')", [project_id, j2])
        })
        .await
        .unwrap();
    expect(&client, &st.state, &ids, json!({ "candidates_only": true }), "?candidates_only=1", (1, vec!["j2"])).await;
    expect(&client, &st.state, &ids, json!({ "candidates_only": true, "degree": 3 }), "?candidates_only=1&degree=3", (1, vec!["j2"])).await;
}

#[tokio::test]
async fn cursor_pages_match_rest_and_limit_is_capped_at_fifty() {
    let (st, _project_id, ids, client) = setup().await;
    // 评分降序 limit=2：三页；游标由 MCP 返回后原样回传（REST 侧经 pct 转义），两边每页的 next_cursor 相同
    let pages = walk(&client, &st.state, &ids, json!({ "sort": "score", "limit": 2 }), "?sort=score&limit=2", 6).await;
    assert_eq!(pages, vec![vec!["j1", "j5"], vec!["j4", "j2"], vec!["j6", "j3"]]);
    // 薪资降序（面议最后）
    let pages = walk(&client, &st.state, &ids, json!({ "sort": "salary", "limit": 4 }), "?sort=salary&limit=4", 6).await;
    assert_eq!(pages, vec![vec!["j5", "j4", "j2", "j1"], vec!["j6", "j3"]]);
    // 最新优先：游标是带偏移的时间戳（含 `+` 与 `:`）
    let pages = walk(&client, &st.state, &ids, json!({ "sort": "latest", "limit": 4 }), "?sort=latest&limit=4", 6).await;
    assert_eq!(pages, vec![vec!["j6", "j5", "j4", "j3"], vec!["j2", "j1"]]);
    // 过滤 + 游标：total 是筛选后的总数，翻页不变
    let pages = walk(&client, &st.state, &ids, json!({ "sort": "score", "limit": 2, "keyword": "Rust" }), "?sort=score&limit=2&keyword=Rust", 3).await;
    assert_eq!(pages, vec![vec!["j1", "j5"], vec!["j3"]]);

    // 页长上限 50（REST 允许 200）：51 / 0 → VALIDATION
    let data = assert_same(&client, &st.state, json!({ "limit": 50 }), "?limit=50").await;
    assert_eq!(data["items"].as_array().unwrap().len(), 6);
    for bad in [json!({ "limit": 51 }), json!({ "limit": 0 })] {
        let (is_error, env, _) = call(&client, "search_jobs", bad.clone()).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")), "{bad}");
    }
    let (status, _) = rest(&st.state, Method::GET, "/api/jobs?limit=51", None).await;
    assert_eq!(status, StatusCode::OK, "REST 侧 51 合法：上限差异只在页长");

    // 非法参数 → is_error + VALIDATION 信封（与 REST 400 同一套校验）
    let bad = [
        json!({ "sort": "bogus" }),
        json!({ "salary_min": 50, "salary_max": 3 }),
        json!({ "salary_min": -1 }),
        json!({ "score_min": 6 }),
        json!({ "cursor": "abc" }),
        json!({ "cursor": "score|4.1|1" }),
        json!({ "cursor": "" }),
        json!({ "first_seen_after": "yesterday" }),
        json!({ "degree": "小学" }),
        json!({ "live_status": "open!" }),
        json!({ "keyword": "x".repeat(101) }),
    ];
    for args in bad {
        let (is_error, env, text) = call(&client, "search_jobs", args.clone()).await;
        assert_eq!((is_error, env["code"].clone(), env["ok"].clone()), (Some(true), json!("VALIDATION"), json!(false)), "{args}");
        assert_eq!(env, text, "{args}");
        assert!(env["message"].as_str().is_some_and(|m| !m.is_empty()), "{env}");
    }
}

#[tokio::test]
async fn read_tools_follow_scope_rules_and_project_isolation() {
    let (st, project_id, ids, client) = setup().await;
    // Pi 方向 token 传 project_id → VALIDATION（方向只由 scope 决定）
    for (name, args) in [("search_jobs", json!({ "project_id": project_id })), ("get_job", json!({ "job_id": ids["j1"], "project_id": project_id }))] {
        let (is_error, env, _) = call(&client, name, args.clone()).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")), "{name} {args}");
    }

    // 外部只读 token：必须显式 project_id；指定正确方向时与 Pi token 看到的完全相同
    st.state.agent_tokens.insert("ext-secret", McpScope { project_id: None, kind: ScopeKind::External });
    let ext = connect(st.port, "ext-secret").await.expect("external client");
    let (_, env, _) = call(&ext, "search_jobs", json!({})).await;
    assert_eq!(env["code"], json!("VALIDATION"));
    let (_, env, _) = call(&ext, "get_job", json!({ "job_id": ids["j3"] })).await;
    assert_eq!(env["code"], json!("VALIDATION"));
    let (is_error, ext_env, _) = call(&ext, "search_jobs", json!({ "project_id": project_id, "sort": "score" })).await;
    assert_eq!(is_error, Some(false));
    let (is_error, pi_env, _) = call(&client, "search_jobs", json!({ "sort": "score" })).await;
    assert_eq!(is_error, Some(false));
    assert_eq!(ext_env["data"], pi_env["data"]);
    // 外部 token 读详情与 REST 一致（j3 面议 / 学历不限）
    let (is_error, env, _) = call(&ext, "get_job", json!({ "project_id": project_id, "job_id": ids["j3"] })).await;
    assert_eq!(is_error, Some(false), "{env}");
    let (_, body) = rest(&st.state, Method::GET, &format!("/api/jobs/{}", ids["j3"]), None).await;
    let mut expected = body["data"].clone();
    expected["is_new"] = json!(false);
    assert_eq!(env["data"], expected);

    // 第二个方向：自己的 token 只看到空岗位库；跨方向读详情 → NOT_FOUND；外部 token 指向不存在方向 → NOT_FOUND
    let other = create_project_via_rest(&st.state, "前端").await["id"].as_i64().unwrap();
    let other_client = connect(st.port, &pi_token(&st.state, other)).await.expect("other pi client");
    let (is_error, env, _) = call(&other_client, "search_jobs", json!({})).await;
    assert_eq!((is_error, env["data"]["total"].clone(), env["data"]["next_cursor"].clone()), (Some(false), json!(0), Value::Null));
    let (is_error, env, _) = call(&other_client, "get_job", json!({ "job_id": ids["j1"] })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")));
    let (is_error, env, _) = call(&ext, "search_jobs", json!({ "project_id": other })).await;
    assert_eq!((is_error, env["data"]["total"].clone()), (Some(false), json!(0)));
    let (is_error, env, _) = call(&ext, "search_jobs", json!({ "project_id": 999 })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")));
    let (is_error, env, _) = call(&ext, "get_job", json!({ "project_id": 999, "job_id": ids["j1"] })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")));
    // 原方向的岗位仍在
    let (_, env, _) = call(&client, "search_jobs", json!({})).await;
    assert_eq!(env["data"]["total"], json!(6));
}

#[tokio::test]
async fn get_job_matches_rest_detail_and_clears_is_new() {
    let (st, project_id, ids, client) = setup().await;
    let (j1, j2) = (ids["j1"], ids["j2"]);

    // 查看前六条都是新岗位；REST 先看（返回即 is_new=false）→ MCP 再看：两边详情全等
    let (_, fresh) = rest(&st.state, Method::GET, "/api/jobs?is_new=1", None).await;
    assert_eq!(fresh["data"]["total"], json!(6));
    let (status, body) = rest(&st.state, Method::GET, &format!("/api/jobs/{j1}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["is_new"], json!(false), "REST 查看即清零");
    let (is_error, env, text) = call(&client, "get_job", json!({ "job_id": j1 })).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!(env, text);
    assert_eq!(env["data"], body["data"]);
    assert_eq!(env["data"]["title"], "Rust 开发工程师");
    assert_eq!(env["data"]["description"].as_str().unwrap().chars().count(), 120);
    assert_eq!(env["data"]["welfare"], json!(["五险一金", "弹性办公"]));
    assert_eq!(env["data"]["fit_level"], FIT_PRIORITY);
    assert_eq!(env["data"]["related"], json!({ "candidate": null, "resumes": [], "interviews": [], "conversation": null }));

    // MCP 先看 j2：返回即 is_new=false，之后 REST 看到同一内容
    let (is_error, env, _) = call(&client, "get_job", json!({ "job_id": j2 })).await;
    assert_eq!((is_error, env["data"]["is_new"].clone()), (Some(false), json!(false)));
    let (_, body) = rest(&st.state, Method::GET, &format!("/api/jobs/{j2}"), None).await;
    assert_eq!(env["data"], body["data"]);
    // 候选人记录随详情返回
    st.state
        .db
        .with_conn(move |c| {
            c.execute("INSERT INTO candidates (project_id, job_id, status, note, created_at, updated_at) VALUES (?1, ?2, 'new', '待跟进', '2026-01-05T00:00:00Z', '2026-01-05T00:00:00Z')", [project_id, j2])
        })
        .await
        .unwrap();
    let (_, env, _) = call(&client, "get_job", json!({ "job_id": j2 })).await;
    assert_eq!(env["data"]["related"]["candidate"], json!({ "status": "new", "note": "待跟进", "created_at": "2026-01-05T00:00:00Z", "updated_at": "2026-01-05T00:00:00Z" }));

    // 看过的不再出现在「新岗位」搜索里
    let (is_error, env, _) = call(&client, "search_jobs", json!({ "is_new": true })).await;
    assert_eq!(is_error, Some(false));
    assert_eq!((env["data"]["total"].as_i64().unwrap(), names(&env["data"], &ids)), (4, vec!["j6", "j5", "j4", "j3"]));

    // 不存在 → NOT_FOUND；缺 job_id / 类型不符由 rmcp 在进工具前判为参数错误（is_error、无信封）
    let (is_error, env, _) = call(&client, "get_job", json!({ "job_id": 99999 })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")));
    for params in [CallToolRequestParams::new("get_job".to_owned()), CallToolRequestParams::new("get_job".to_owned()).with_arguments(json!({ "job_id": "abc" }).as_object().unwrap().clone())] {
        let result = client.call_tool(params).await.expect("call_tool ok");
        assert_eq!(result.is_error, Some(true));
        assert!(result.structured_content.is_none());
        assert!(matches!(&result.content[0], ContentBlock::Text(t) if t.text.starts_with("failed to deserialize parameters")), "{:?}", result.content);
    }
}
