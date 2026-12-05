//! MCP 候选与评估工具（ARCH §7.8、§8.5、§9.4；PRD F-05-02 / F-05-03 / F-05-04）：rmcp 客户端连真实 `/mcp`。
//!
//! 覆盖：`list_candidates` 与 REST 候选列表同序同形（筛选 / 游标 / total）；`set_candidate_status` 两阶段闭环
//! （预览 → 未批准重放 409 → UI 批准 → 参数不符 MISMATCH → 同参重放 → 再次重放 410；非法迁移在预览阶段即 400、
//! 不签发票据；同岗位票据取代、不同岗位互不影响；终态与无变化警告）；`save_job_assessments` 两阶段闭环
//! （逐项部分接受、引用须为已确认档案、整批被拒 400）与 `get_job` 带出 `agent_assessment`；方向隔离与外部只读
//! token 的作用域；rmcp 参数校验失败是纯文本结果（无 structuredContent）。

mod common;

use axum::http::{Method, StatusCode};
use bossagent_backend::bus::KIND_JOBS_UPDATED;
use bossagent_backend::mcp::{McpScope, ScopeKind};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::audit::AuditRow;
use common::jobs::{names, seed};
use common::mcp::{
    Client, call, connect, create_project_via_rest, next_event, pi_token, replay_args, rest, spawn_server,
};
use common::wait_pi_crashed;
use rmcp::model::{CallToolRequestParams, ContentBlock};
use serde_json::{Value, json};

/// rmcp 参数校验失败：`is_error` 文本结果，没有 structuredContent。
async fn assert_param_error(client: &Client, name: &str, args: Option<Value>) {
    let mut params = CallToolRequestParams::new(name.to_owned());
    if let Some(args) = &args {
        params = params.with_arguments(args.as_object().unwrap().clone());
    }
    let result = client.call_tool(params).await.expect("call_tool ok");
    assert_eq!(result.is_error, Some(true));
    assert!(result.structured_content.is_none());
    assert!(
        matches!(&result.content[0], ContentBlock::Text(t) if t.text.starts_with("failed to deserialize parameters")),
        "{args:?}"
    );
}

/// `PUT /api/jobs/:id/candidate`，指定方向。
async fn set(state: &AppState, project_id: i64, job_id: i64, status: &str, note: Option<&str>) -> (StatusCode, Value) {
    let mut body = json!({ "status": status });
    if let Some(note) = note {
        body["note"] = json!(note);
    }
    rest(state, Method::PUT, &format!("/api/jobs/{job_id}/candidate?project_id={project_id}"), Some(&body)).await
}

async fn is_new(state: &AppState, project_id: i64, job_id: i64) -> bool {
    let (status, body) =
        rest(state, Method::GET, &format!("/api/jobs?project_id={project_id}&is_new=1&limit=200"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"]["items"].as_array().unwrap().iter().any(|job| job["id"] == json!(job_id))
}

/// 一条合法评估参数。
fn ok(job_id: i64, verdict: &str, covered: &[&str]) -> Value {
    json!({ "job_id": job_id, "verdict": verdict, "covered": covered, "reasons": ["技能匹配"] })
}

fn detail(row: &AuditRow) -> Value {
    serde_json::from_str(row.detail_json.as_deref().unwrap()).expect("audit detail is JSON")
}

async fn approve(st: &AppState, id: &str) {
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{id}/approve"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn list_candidates_reads_the_same_list_as_rest() {
    let server = spawn_server().await;
    let st = &server.state;
    let pid = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    let other = create_project_via_rest(st, "前端").await["id"].as_i64().unwrap();
    wait_pi_crashed(st).await;
    let ids = seed(st, pid).await;
    let (j1, j2, j3) = (ids["j1"], ids["j2"], ids["j3"]);
    let client = connect(server.port, &pi_token(st, pid)).await.unwrap();

    // 还没有候选
    let (is_error, env, _) = call(&client, "list_candidates", json!({})).await;
    assert_eq!(
        (is_error, env["data"].clone()),
        (Some(false), json!({ "items": [], "next_cursor": null, "total": 0 })),
        "{env}"
    );

    // 界面侧加入三个候选：对话里的列表与 REST 同序同形
    for (job, status, note) in [(j1, "new", None), (j2, "triaging", Some("已投递")), (j3, "shortlisted", None)] {
        let (code, body) = set(st, pid, job, status, note).await;
        assert_eq!(code, StatusCode::OK, "{body}");
    }
    let (status, page) = rest(st, Method::GET, &format!("/api/candidates?project_id={pid}"), None).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let (is_error, env, _) = call(&client, "list_candidates", json!({})).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!(names(&env["data"], &ids), ["j3", "j2", "j1"]);
    assert_eq!(env["data"], page["data"]);
    assert_eq!(env["data"]["items"][1]["note"], json!("已投递"));
    assert_eq!(env["data"]["items"][2]["note"], Value::Null);

    // 状态筛选 / 游标翻页 / total 与分页无关
    let (_, env, _) = call(&client, "list_candidates", json!({ "status": "triaging" })).await;
    assert_eq!((names(&env["data"], &ids), env["data"]["total"].as_i64()), (vec!["j2"], Some(1)), "{env}");
    let (_, env, _) = call(&client, "list_candidates", json!({ "limit": 2 })).await;
    assert_eq!(names(&env["data"], &ids), ["j3", "j2"], "{env}");
    let cursor = env["data"]["next_cursor"].as_str().expect("next_cursor").to_owned();
    assert_eq!(cursor, format!("{}|{}", env["data"]["items"][1]["updated_at"].as_str().unwrap(), j2));
    let (_, env, _) = call(&client, "list_candidates", json!({ "limit": 2, "cursor": cursor })).await;
    assert_eq!(
        (names(&env["data"], &ids), env["data"]["next_cursor"].clone(), env["data"]["total"].as_i64()),
        (vec!["j1"], Value::Null, Some(3)),
        "{env}"
    );

    // 参数校验与 REST 同一口径；Pi token 不接受 project_id
    for (args, code) in [
        (json!({ "status": "hired" }), "VALIDATION"),
        (json!({ "limit": 0 }), "VALIDATION"),
        (json!({ "limit": 51 }), "VALIDATION"),
        (json!({ "cursor": "x" }), "VALIDATION"),
        (json!({ "project_id": pid }), "VALIDATION"),
    ] {
        let (is_error, env, _) = call(&client, "list_candidates", args.clone()).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!(code)), "{args}");
    }
    for bad in [json!({ "limit": "many" }), json!({ "status": 7 })] {
        assert_param_error(&client, "list_candidates", Some(bad)).await;
    }

    // 外部只读 token：必须显式 project_id；只能读
    st.agent_tokens.insert("ext-secret", McpScope { project_id: None, kind: ScopeKind::External });
    let ext = connect(server.port, "ext-secret").await.unwrap();
    let (is_error, env, _) = call(&ext, "list_candidates", json!({})).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")));
    let (is_error, env, _) = call(&ext, "list_candidates", json!({ "project_id": pid, "status": "shortlisted" })).await;
    assert_eq!((is_error, names(&env["data"], &ids)), (Some(false), vec!["j3"]), "{env}");
    let (is_error, env, _) = call(&ext, "list_candidates", json!({ "project_id": other })).await;
    assert_eq!(
        (is_error, env["data"].clone()),
        (Some(false), json!({ "items": [], "next_cursor": null, "total": 0 })),
        "{env}"
    );
    let (is_error, env, _) = call(&ext, "list_candidates", json!({ "project_id": 999 })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")));
    for (name, args) in [
        ("set_candidate_status", json!({ "job_id": j1, "status": "new" })),
        ("save_job_assessments", json!({ "assessments": [ok(j1, "skip", &[])] })),
    ] {
        let (is_error, env, _) = call(&ext, name, args).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!("FORBIDDEN")), "{name}");
    }
}

#[tokio::test]
async fn set_candidate_status_runs_the_two_phase_flow() {
    let server = spawn_server().await;
    let st = &server.state;
    let pid = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    let other = create_project_via_rest(st, "前端").await["id"].as_i64().unwrap();
    wait_pi_crashed(st).await;
    let ids = seed(st, pid).await;
    let foreign = seed(st, other).await;
    let (j1, j2, j3) = (ids["j1"], ids["j2"], ids["j3"]);
    let client = connect(server.port, &pi_token(st, pid)).await.unwrap();
    let mut events = st.bus.subscribe();

    // 参数级校验 → 400，不签发票据
    for (args, message) in [
        (json!({ "job_id": 0, "status": "new" }), "job_id 必须是正整数"),
        (json!({ "job_id": -1, "status": "new" }), "job_id 必须是正整数"),
        (json!({ "job_id": j1, "status": "  " }), "status 不能为空"),
        (
            json!({ "job_id": j1, "status": "hired" }),
            "status 必须是 new / triaging / shortlisted / applied / interviewing / closed / skipped 之一",
        ),
        (json!({ "job_id": j1, "status": "new", "note": "长".repeat(501) }), "note 最多 500 字"),
    ] {
        let (is_error, env, _) = call(&client, "set_candidate_status", args.clone()).await;
        assert_eq!(
            (is_error, env["code"].clone(), env["message"].clone()),
            (Some(true), json!("VALIDATION"), json!(message)),
            "{args}"
        );
    }
    // 他方向的岗位 / 不存在的岗位 → 404；新建不能用终态 → 400（新建可直接是任一非终态）
    for job in [foreign["j1"], 999] {
        let (is_error, env, _) = call(&client, "set_candidate_status", json!({ "job_id": job, "status": "new" })).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")), "job {job}");
    }
    for (args, message) in [
        (json!({ "job_id": j1, "status": "closed" }), "新加入的候选不能直接是 closed"),
        (json!({ "job_id": j1, "status": "skipped" }), "新加入的候选不能直接是 skipped"),
    ] {
        let (is_error, env, _) = call(&client, "set_candidate_status", args).await;
        assert_eq!(
            (is_error, env["code"].clone(), env["message"].clone(), env["details"]["reason"].clone()),
            (Some(true), json!("VALIDATION"), json!(message), json!("illegal_transition")),
            "{env}"
        );
    }
    assert!(st.confirm.list_open(Some(pid)).is_empty());
    for bad in [
        json!({}),
        json!({ "status": "new" }),
        json!({ "job_id": "1", "status": "new" }),
        json!({ "job_id": j1, "status": 1 }),
    ] {
        assert_param_error(&client, "set_candidate_status", Some(bad)).await;
    }

    // 预览：加入候选（票据参数是规范化后的形态，不含 confirmation_id）
    let (is_error, env, text) =
        call(&client, "set_candidate_status", json!({ "job_id": j1, "status": " triaging " })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env, text);
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    let stale = env["confirmationId"].as_str().unwrap().to_owned();
    let preview = &env["preview"];
    assert_eq!(preview["action"], json!("set_candidate_status"));
    assert_eq!(preview["title"], json!("加入候选"));
    assert_eq!(
        preview["target"],
        json!({ "project_id": pid, "name": "后端", "job_id": j1, "title": "Rust 开发工程师", "company": "字节跳动", "salary_text": "15-25K·14薪" })
    );
    assert_eq!(preview["params"], json!({ "job_id": j1, "status": "triaging" }));
    assert_eq!(preview["impact"], json!("岗位「Rust 开发工程师 · 字节跳动」加入候选，状态「待处理」。"));
    assert_eq!(preview["warnings"], json!([]));
    let created = next_event(&mut events, "confirmation.created");
    assert_eq!((created.project_id, created.payload["id"].clone()), (Some(pid), json!(stale)));
    let (_, body) = rest(st, Method::GET, &format!("/api/jobs/{j1}/related?project_id={pid}"), None).await;
    assert_eq!(body["data"]["candidate"], Value::Null, "预览不写入");
    assert!(is_new(st, pid, j1).await, "预览不得清除新增标记");

    // pending 重放：Agent 拿到 confirmationId 也不能写
    let (is_error, env, _) = call(&client, "set_candidate_status", replay_args(&preview["params"], &stale)).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_NOT_APPROVED")));

    // 同一岗位再次预览（带备注）→ 新票据取代旧票据；另一岗位的票据互不影响
    let (is_error, env, _) =
        call(&client, "set_candidate_status", json!({ "job_id": j1, "status": "triaging", "note": "  先看着 " })).await;
    assert_eq!(is_error, Some(true));
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    let preview = &env["preview"];
    assert_eq!(preview["params"], json!({ "job_id": j1, "status": "triaging", "note": "先看着" }));
    assert_eq!(
        preview["impact"],
        json!("岗位「Rust 开发工程师 · 字节跳动」加入候选，状态「待处理」。备注改为「先看着」。")
    );
    let args = replay_args(&preview["params"], &id);
    let (_, env, _) = call(&client, "set_candidate_status", json!({ "job_id": j2, "status": "new" })).await;
    let other_ticket = env["confirmationId"].as_str().unwrap().to_owned();
    assert_eq!(next_event(&mut events, "confirmation.created").payload["id"], json!(id));
    let superseded = next_event(&mut events, "confirmation.resolved").payload;
    assert_eq!((superseded["id"].clone(), superseded["status"].clone()), (json!(stale), json!("rejected")));
    assert_eq!(next_event(&mut events, "confirmation.created").payload["id"], json!(other_ticket));
    assert_eq!(st.confirm.list_open(Some(pid)).len(), 2);
    // 被取代的旧票据：即使带它自己的参数重放 → 410
    let (is_error, env, _) =
        call(&client, "set_candidate_status", json!({ "job_id": j1, "status": "triaging", "confirmation_id": stale }))
            .await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));

    // UI 批准 → 参数不符 MISMATCH → 同参重放成功：先 resolved{consumed}、后 jobs.updated{reason:candidate}
    approve(st, &id).await;
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["status"], json!("approved"));
    let mut changed = args.clone();
    changed["note"] = json!("改过的备注");
    let (is_error, env, _) = call(&client, "set_candidate_status", changed).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_MISMATCH")));
    let (is_error, env, _) = call(&client, "set_candidate_status", args.clone()).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!(
        (env["data"]["id"].as_i64(), env["data"]["status"].as_str(), env["data"]["note"].as_str()),
        (Some(j1), Some("triaging"), Some("先看着"))
    );
    assert_eq!(env["data"]["created_at"], env["data"]["updated_at"]);
    assert!(!is_new(st, pid, j1).await, "候选 MCP 重放后清除新增标记");
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["status"], json!("consumed"));
    let event = next_event(&mut events, KIND_JOBS_UPDATED);
    assert_eq!(event.payload, json!({ "reason": "candidate", "inserted": 0, "updated": 1, "rejected": 0 }));
    // 一次性消费：再次重放 → 410
    let (is_error, env, _) = call(&client, "set_candidate_status", args).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));
    let (status, body) = rest(st, Method::GET, &format!("/api/jobs/{j1}/related?project_id={pid}"), None).await;
    assert_eq!((status, body["data"]["candidate"]["status"].clone()), (StatusCode::OK, json!("triaging")), "{body}");
    let rows = st.audit.list(Some(pid), 50).await.unwrap();
    let audit = rows.iter().find(|r| r.action == "candidate.set").expect("candidate.set audit");
    assert_eq!((audit.target.clone(), audit.result.as_str()), (Some(j1.to_string()), "ok"));
    assert_eq!(rows.iter().filter(|r| r.action == "candidate.set").count(), 1, "只有一次真正的写入");
    assert_eq!(
        detail(audit),
        json!({ "job_id": j1, "from": null, "to": "triaging", "created": true, "note_changed": true })
    );
    assert!(rows.iter().any(|r| r.action == "confirmation.consume" && r.target.as_deref() == Some(id.as_str())));

    // 更新候选：状态不变只改备注（清空）→ 影响只写备注；什么都不变 → 警告
    let (is_error, env, _) =
        call(&client, "set_candidate_status", json!({ "job_id": j1, "status": "triaging", "note": "  " })).await;
    assert_eq!(is_error, Some(true));
    let preview = &env["preview"];
    assert_eq!(preview["title"], json!("更新候选状态"));
    assert_eq!(preview["params"], json!({ "job_id": j1, "status": "triaging", "note": "" }));
    assert_eq!(preview["impact"], json!("岗位「Rust 开发工程师 · 字节跳动」的候选状态保持「待处理」。备注清空。"));
    assert_eq!(preview["warnings"], json!([]));
    let cleared = env["confirmationId"].as_str().unwrap().to_owned();
    let (is_error, env, _) = call(&client, "set_candidate_status", json!({ "job_id": j1, "status": "triaging" })).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env["preview"]["impact"], json!("岗位「Rust 开发工程师 · 字节跳动」的候选状态保持「待处理」。"));
    assert_eq!(env["preview"]["warnings"], json!(["状态与备注都不会变化"]));
    next_event(&mut events, "confirmation.created");
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["id"], json!(cleared));
    // 非法迁移在预览阶段就被拒绝：不签发票据（上一张票据仍在）
    let (is_error, env, _) = call(&client, "set_candidate_status", json!({ "job_id": j1, "status": "applied" })).await;
    assert_eq!(
        (is_error, env["code"].clone(), env["details"]["reason"].clone()),
        (Some(true), json!("VALIDATION"), json!("illegal_transition"))
    );
    assert_eq!(st.confirm.list_open(Some(pid)).len(), 2);

    // 推进到终态：预览带终态警告；批准重放后不能再改
    for status in ["new", "triaging", "shortlisted"] {
        let (code, body) = set(st, pid, j3, status, None).await;
        assert_eq!(code, StatusCode::OK, "{body}");
    }
    let (is_error, env, _) = call(&client, "set_candidate_status", json!({ "job_id": j3, "status": "closed" })).await;
    assert_eq!(is_error, Some(true));
    let preview = &env["preview"];
    assert_eq!(preview["title"], json!("更新候选状态"));
    assert_eq!(preview["impact"], json!("岗位「Rust 实习生 · 某创业公司」的候选状态由「已入围」改为「已结束」。"));
    assert_eq!(preview["warnings"], json!(["「已结束」是终态，之后不能再改为其他状态"]));
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    approve(st, &id).await;
    let (is_error, env, _) = call(&client, "set_candidate_status", replay_args(&preview["params"], &id)).await;
    assert_eq!((is_error, env["data"]["status"].as_str()), (Some(false), Some("closed")), "{env}");
    assert_eq!(next_event(&mut events, "confirmation.created").payload["id"], json!(id));
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["status"], json!("approved"));
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["status"], json!("consumed"));
    assert_eq!(
        next_event(&mut events, KIND_JOBS_UPDATED).payload,
        json!({ "reason": "candidate", "inserted": 0, "updated": 1, "rejected": 0 })
    );
    let (is_error, env, _) = call(&client, "set_candidate_status", json!({ "job_id": j3, "status": "triaging" })).await;
    assert_eq!(
        (is_error, env["code"].clone(), env["message"].clone()),
        (Some(true), json!("VALIDATION"), json!("候选状态不能从 closed 直接变为 triaging"))
    );
}

#[tokio::test]
async fn save_job_assessments_runs_the_two_phase_flow_and_get_job_shows_it() {
    let server = spawn_server().await;
    let st = &server.state;
    let pid = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    let other = create_project_via_rest(st, "前端").await["id"].as_i64().unwrap();
    wait_pi_crashed(st).await;
    let ids = seed(st, pid).await;
    let foreign = seed(st, other).await;
    let (j1, j2, j3) = (ids["j1"], ids["j2"], ids["j3"]);
    let client = connect(server.port, &pi_token(st, pid)).await.unwrap();

    // 档案：[P-1] 已确认、[P-2] 待确认
    for label in ["Rust", "Tokio"] {
        let (status, body) = rest(
            st,
            Method::POST,
            &format!("/api/profile/items?project_id={pid}"),
            Some(&json!({ "kind": "skill", "label": label, "detail": {}, "source": "manual" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (status, body) =
        rest(st, Method::POST, &format!("/api/profile/items/confirm?project_id={pid}"), Some(&json!({ "ids": [1] })))
            .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"], json!({ "confirmed": 1, "counts": { "pending": 1, "confirmed": 1, "rejected": 0 } }));
    // 确认档案会调度全库重评（500 ms 去抖）：先落定，免得它的 jobs.updated 混进后面的事件断言
    st.rescore.flush(st).await.unwrap();
    let mut events = st.bus.subscribe();

    // 参数级校验 → 400，不签发票据
    for (args, message) in [
        (json!({ "assessments": [] }), "assessments 每批 1–20 条"),
        (json!({ "assessments": vec![ok(1, "skip", &[]); 21] }), "assessments 每批 1–20 条"),
    ] {
        let (is_error, env, _) = call(&client, "save_job_assessments", args.clone()).await;
        assert_eq!(
            (is_error, env["code"].clone(), env["message"].clone()),
            (Some(true), json!("VALIDATION"), json!(message)),
            "{args}"
        );
    }
    // 一项都不过（他方向岗位 / 不存在的岗位 / 字段级错误）→ 400 并逐项列出原因，不签发票据
    let (is_error, env, _) = call(
        &client,
        "save_job_assessments",
        json!({ "assessments": [ok(foreign["j1"], "recommend", &[]), ok(999, "skip", &[]), { "job_id": j1, "verdict": "maybe", "reasons": ["x"] }, { "job_id": j1, "verdict": "skip", "reasons": [] }] }),
    )
    .await;
    assert_eq!(
        (is_error, env["code"].clone(), env["details"]["reason"].clone()),
        (Some(true), json!("VALIDATION"), json!("all_rejected"))
    );
    assert_eq!(
        env["details"]["rejected"],
        json!([
            { "index": 0, "reason": "岗位不存在或不属于当前方向" },
            { "index": 1, "reason": "岗位不存在或不属于当前方向" },
            { "index": 2, "reason": "verdict 必须是 recommend / review / skip 之一" },
            { "index": 3, "reason": "reasons 至少 1 条" },
        ])
    );
    assert!(st.confirm.list_open(Some(pid)).is_empty());
    for bad in [
        json!({}),
        json!({ "assessments": [{ "job_id": 1, "verdict": "skip" }] }),
        json!({ "assessments": "x" }),
        json!({ "assessments": [{ "job_id": 1, "verdict": "skip", "reasons": ["x"], "gaps": "x" }] }),
        json!({ "assessments": [ok(1, "skip", &[]), { "job_id": "2", "verdict": "skip", "reasons": ["x"] }] }),
    ] {
        assert_param_error(&client, "save_job_assessments", Some(bad)).await;
    }

    // 预览：通过 2 项；引用未确认档案 / 岗位不存在各拒 1 项，不影响其余项；票据参数是规范化后的形态
    let (_, before, _) = call(&client, "search_jobs", json!({ "keyword": "Rust 开发工程师" })).await;
    let score_before = before["data"]["items"][0]["coarse_score"].clone();
    let (is_error, env, text) = call(
        &client,
        "save_job_assessments",
        json!({ "assessments": [
            { "job_id": j1, "verdict": " Recommend ", "covered": [" [P-1] "], "gaps": [" 缺少 Kubernetes 经验 "], "risks": [], "reasons": [" 技能匹配 ", "薪资符合预期"] },
            { "job_id": j2, "verdict": "review", "covered": ["[P-2]"], "to_confirm": ["是否接受出差？"], "reasons": ["方向相符"] },
            { "job_id": 999, "verdict": "skip", "reasons": ["岗位不存在"] },
            { "job_id": j3, "verdict": "skip", "gaps": ["经验不足"], "reasons": ["年限不够"] },
        ] }),
    )
    .await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env, text);
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    let preview = &env["preview"];
    assert_eq!(preview["action"], json!("save_job_assessments"));
    assert_eq!(preview["title"], json!("保存岗位评估 × 2"));
    assert_eq!(preview["target"], json!({ "project_id": pid, "name": "后端" }));
    assert_eq!(
        preview["params"]["assessments"][0],
        json!({
            "job_id": j1, "verdict": "recommend", "covered": ["[P-1]"], "to_confirm": [], "gaps": ["缺少 Kubernetes 经验"],
            "risks": [], "reasons": ["技能匹配", "薪资符合预期"],
        })
    );
    assert_eq!(
        preview["impact"],
        json!("把 2 条岗位评估写入岗位库（推荐 1、不建议 1），在岗位详情里可见；评估只作参考，不改变粗评分与排序。")
    );
    assert_eq!(
        preview["items"],
        json!([
            { "job_id": j1, "title": "Rust 开发工程师", "company": "字节跳动", "verdict": "推荐", "covered": ["[P-1]"] },
            { "job_id": j3, "title": "Rust 实习生", "company": "某创业公司", "verdict": "不建议", "covered": [] },
        ])
    );
    let warnings = preview["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(
        warnings[0]
            .as_str()
            .unwrap()
            .starts_with("assessments[1] 未通过，不会写入：[P-2] 不是已确认的档案项，只能引用 get_profile 返回的项"),
        "{warnings:?}"
    );
    assert_eq!(warnings[1], json!("assessments[2] 未通过，不会写入：岗位不存在或不属于当前方向"));
    assert_eq!(next_event(&mut events, "confirmation.created").payload["id"], json!(id));
    assert!(is_new(st, pid, j3).await, "评估预览不得清除新增标记");
    let (is_error, env, _) = call(&client, "get_job", json!({ "job_id": j1 })).await;
    assert_eq!((is_error, env["data"]["agent_assessment"].clone()), (Some(false), Value::Null), "预览不写入");

    // pending 重放：Agent 拿到 confirmationId 也不能写
    let args = replay_args(&preview["params"], &id);
    let (is_error, env, _) = call(&client, "save_job_assessments", args.clone()).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_NOT_APPROVED")));

    // UI 批准 → 参数不符 MISMATCH → 同参重放成功：只写通过的两项，被拒项按下标报告
    approve(st, &id).await;
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["status"], json!("approved"));
    let mut changed = args.clone();
    changed["assessments"][0]["gaps"] = json!([]);
    let (is_error, env, _) = call(&client, "save_job_assessments", changed).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_MISMATCH")));
    let (is_error, env, _) = call(&client, "save_job_assessments", args.clone()).await;
    assert_eq!(is_error, Some(false), "{env}");
    let pending_reason = "[P-2] 不是已确认的档案项，只能引用 get_profile 返回的项";
    assert_eq!(
        env["data"],
        json!({ "saved": [j1, j3], "rejected": [{ "index": 1, "reason": pending_reason }, { "index": 2, "reason": "岗位不存在或不属于当前方向" }] })
    );
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["status"], json!("consumed"));
    let event = next_event(&mut events, KIND_JOBS_UPDATED);
    assert_eq!(event.payload, json!({ "reason": "assessment", "inserted": 0, "updated": 2, "rejected": 0 }));
    assert!(!is_new(st, pid, j3).await, "已保存评估的岗位完成处理");
    assert!(is_new(st, pid, j2).await, "未通过校验的岗位仍是新增");

    // get_job 与 REST 详情带出评估；被拒的岗位没有
    let (is_error, env, _) = call(&client, "get_job", json!({ "job_id": j1 })).await;
    assert_eq!(is_error, Some(false), "{env}");
    let assessment = &env["data"]["agent_assessment"];
    assert_eq!(
        assessment,
        &json!({
            "verdict": "recommend", "covered": ["[P-1]"], "to_confirm": [], "gaps": ["缺少 Kubernetes 经验"], "risks": [],
            "reasons": ["技能匹配", "薪资符合预期"], "model": null, "assessed_at": assessment["assessed_at"],
        })
    );
    assert!(assessment["assessed_at"].as_str().is_some_and(|s| !s.is_empty()), "{assessment}");
    let (status, body) = rest(st, Method::GET, &format!("/api/jobs/{j1}?project_id={pid}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["agent_assessment"], *assessment);
    assert_eq!(body["data"]["id"], json!(j1));
    let (_, env, _) = call(&client, "get_job", json!({ "job_id": j2 })).await;
    assert_eq!(env["data"]["agent_assessment"], Value::Null, "{env}");
    // 评估不改变粗评分：列表里 j1 的分数与评估前一致
    let (_, env, _) = call(&client, "search_jobs", json!({ "keyword": "Rust 开发工程师" })).await;
    assert_eq!(env["data"]["items"][0]["id"], json!(j1));
    assert_eq!(env["data"]["items"][0]["coarse_score"], score_before);
    assert_eq!(body["data"]["coarse_score"], score_before);

    // 一次性消费：再次重放 → 410
    let (is_error, env, _) = call(&client, "save_job_assessments", args).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));
    // 审计：只记岗位 id / 数量 / 被拒下标 / 模型，不含评估文案
    let rows = st.audit.list(Some(pid), 50).await.unwrap();
    let audit = rows.iter().find(|r| r.action == "agent.assessment.save").expect("agent.assessment.save audit");
    assert_eq!((audit.target.clone(), audit.result.as_str()), (None, "ok"));
    assert_eq!(detail(audit), json!({ "job_ids": [j1, j3], "count": 2, "rejected": [1, 2], "model": null }));
    assert!(!audit.detail_json.as_deref().unwrap().contains("技能匹配"));
    assert!(rows.iter().any(|r| r.action == "confirmation.consume" && r.target.as_deref() == Some(id.as_str())));

    // 覆盖的档案项回到待确认：引用不再有效 → 整批被拒
    let (status, body) = rest(
        st,
        Method::PATCH,
        &format!("/api/profile/items/1?project_id={pid}"),
        Some(&json!({ "label": "Rust 语言" })),
    )
    .await;
    assert_eq!((status, body["data"]["status"].clone()), (StatusCode::OK, json!("pending")), "{body}");
    st.rescore.flush(st).await.unwrap();
    let (is_error, env, _) =
        call(&client, "save_job_assessments", json!({ "assessments": [ok(j1, "recommend", &["[P-1]"])] })).await;
    assert_eq!(
        (is_error, env["code"].clone(), env["details"]["reason"].clone()),
        (Some(true), json!("VALIDATION"), json!("all_rejected"))
    );
    assert_eq!(
        env["details"]["rejected"][0]["reason"],
        json!("[P-1] 不是已确认的档案项，只能引用 get_profile 返回的项")
    );
}
