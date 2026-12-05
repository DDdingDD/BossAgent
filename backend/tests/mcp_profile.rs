//! MCP 简历与档案工具（ARCH §7.8、§8.5、§9.4；PRD F-03-03 / F-03-05 / F-06-02）：rmcp 客户端连真实 `/mcp`。
//!
//! 覆盖：`get_resume`（缺省最新版本 / 指定版本 / meta / 无文本层 / 404）；`upsert_profile_items` 两阶段闭环
//! （预览 → 未批准重放 409 → UI 批准 → 参数不符 MISMATCH → 同参重放：逐项定位 `source_ref`、被拒 / 重写 / 跳过；
//! 再次重放 410）；`get_profile` 只出已确认项并带 `ref`；`confirm_profile_items` 两阶段闭环；方向隔离与外部只读 token 的作用域；
//! rmcp 参数校验失败是纯文本结果（无 structuredContent）。简历样本为合成的内存夹具。

mod common;

use axum::http::{Method, StatusCode};
use bossagent_backend::bus::KIND_PROFILE_UPDATED;
use bossagent_backend::mcp::{McpScope, ScopeKind};
use bossagent_backend::storage::repos::audit::AuditRow;
use common::mcp::{
    Client, call, connect, create_project_via_rest, next_event, pi_token, replay_args, rest, spawn_server,
    upload_resume,
};
use common::wait_pi_crashed;
use rmcp::model::{CallToolRequestParams, ContentBlock};
use serde_json::{Value, json};

const RESUME: &str = "# 李四\n\n后端工程师，熟悉 Rust 与 Tokio，掌握 Axum。\n\n## 工作经历\n\n某公司 · 后端工程师（2019-07 至 2024-06）：\
                      负责电商系统的设计与落地。\n\n## 教育经历\n\n某大学 · 硕士 · 计算机科学与技术（2016-09 至 2019-06）\n";
const SECOND: &str = "# 李四\n\n第二版简历：前端工程师，熟悉 TypeScript 与 React，负责过中台系统的设计与落地。\n";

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

/// 服务端定位出的原文区间（`source_ref.start/end` 是简历文本里的字节偏移）。
fn located<'a>(text: &'a str, item: &Value) -> &'a str {
    let (start, end) =
        (item["source_ref"]["start"].as_u64().unwrap() as usize, item["source_ref"]["end"].as_u64().unwrap() as usize);
    &text[start..end]
}

fn detail(row: &AuditRow) -> Value {
    serde_json::from_str(row.detail_json.as_deref().unwrap()).unwrap()
}

#[tokio::test]
async fn get_resume_reads_the_latest_or_a_named_version_in_both_modes() {
    let server = spawn_server().await;
    let st = &server.state;
    let pid = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    wait_pi_crashed(st).await;
    let client = connect(server.port, &pi_token(st, pid)).await.unwrap();

    // 从未上传 → 404
    let (is_error, env, _) = call(&client, "get_resume", json!({})).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("NOT_FOUND")));

    let v1 = upload_resume(st, "李四简历.md", RESUME.as_bytes()).await;
    let v2 = upload_resume(st, "李四简历.md", SECOND.as_bytes()).await;

    // 缺省最新版本：提取文本 + 版本信息
    let (is_error, env, _) = call(&client, "get_resume", json!({})).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!(
        env["data"],
        json!({ "resume": v2.clone(), "text": SECOND, "chars": v2["text_chars"], "truncated": false })
    );

    // 指定版本；meta 只返回版本信息（与 REST 详情同一形态）
    let (_, env, _) = call(&client, "get_resume", json!({ "version": 1 })).await;
    assert_eq!(
        env["data"],
        json!({ "resume": v1.clone(), "text": RESUME, "chars": v1["text_chars"], "truncated": false })
    );
    let (_, env, _) = call(&client, "get_resume", json!({ "version": 1, "content_mode": " Meta " })).await;
    assert_eq!(env["data"], v1);

    // 参数校验：版本号从 1 开始、模式只有两种；不存在的版本 → 404；Pi token 不接受 project_id
    for (args, code) in [
        (json!({ "version": 0 }), "VALIDATION"),
        (json!({ "version": u32::MAX }), "VALIDATION"),
        (json!({ "content_mode": "full" }), "VALIDATION"),
        (json!({ "version": 99 }), "NOT_FOUND"),
        (json!({ "project_id": pid }), "VALIDATION"),
    ] {
        let (is_error, env, _) = call(&client, "get_resume", args.clone()).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!(code)), "{args}");
    }
    for bad in
        [json!({ "version": "1" }), json!({ "version": -1 }), json!({ "version": 1.5 }), json!({ "content_mode": 1 })]
    {
        assert_param_error(&client, "get_resume", Some(bad)).await;
    }

    // 没有文本层的版本：已入库，提示上传文本版
    let v3 = upload_resume(st, "扫描件.txt", b"   ").await;
    assert_eq!(v3["needs_ocr"], json!(true));
    let (_, env, _) = call(&client, "get_resume", json!({ "version": 3 })).await;
    assert_eq!(
        (env["data"]["chars"].as_u64(), env["data"]["text"].as_str().unwrap().trim().is_empty()),
        (Some(0), true)
    );
    assert!(env["data"]["message"].as_str().unwrap().contains("文本版"), "{}", env["data"]);
    assert_eq!(env["data"]["resume"]["version"], json!(3));

    // 外部只读 token：必须显式 project_id；方向不存在 → 404
    st.agent_tokens.insert("ext-secret", McpScope { project_id: None, kind: ScopeKind::External });
    let ext = connect(server.port, "ext-secret").await.unwrap();
    let (is_error, env, _) = call(&ext, "get_resume", json!({ "project_id": pid, "version": 1 })).await;
    assert_eq!((is_error, env["data"]["resume"]["id"].clone()), (Some(false), v1["id"].clone()));
    let (_, env, _) = call(&ext, "get_resume", json!({})).await;
    assert_eq!(env["code"], json!("VALIDATION"));
    let (_, env, _) = call(&ext, "get_resume", json!({ "project_id": 999 })).await;
    assert_eq!(env["code"], json!("NOT_FOUND"));
}

#[tokio::test]
async fn upsert_and_confirm_profile_items_run_the_two_phase_flow() {
    let server = spawn_server().await;
    let st = &server.state;
    let pid = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    wait_pi_crashed(st).await;
    let v1 = upload_resume(st, "李四简历.md", RESUME.as_bytes()).await;
    let resume_id = v1["id"].as_i64().unwrap();
    let client = connect(server.port, &pi_token(st, pid)).await.unwrap();
    let mut events = st.bus.subscribe();
    let rust = json!({ "kind": "skill", "label": "Rust", "detail": { "category": "语言" }, "source_quote": "熟悉 Rust 与 Tokio" });

    // 参数级校验：空批 / 超批 / resume_id ≤ 0 / 他方向的简历 → 400 / 404，不签发票据
    let too_many: Vec<Value> = vec![rust.clone(); 51];
    for (args, code) in [
        (json!({ "items": [] }), "VALIDATION"),
        (json!({ "items": too_many }), "VALIDATION"),
        (json!({ "resume_id": 0, "items": [rust] }), "VALIDATION"),
        (json!({ "resume_id": 999, "items": [rust] }), "NOT_FOUND"),
    ] {
        let (is_error, env, _) = call(&client, "upsert_profile_items", args.clone()).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!(code)), "{args}");
    }
    assert!(st.confirm.list_open(None).is_empty());

    // 整批都定位不到 → 400，并逐项列出原因（不签发票据）
    let (is_error, env, _) = call(
        &client,
        "upsert_profile_items",
        json!({ "items": [{ "kind": "skill", "label": "Go", "source_quote": "简历原文里完全没有这一句话" }] }),
    )
    .await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")));
    assert_eq!(env["details"]["reason"], json!("all_rejected"));
    assert!(env["details"]["rejected"][0]["reason"].as_str().unwrap().contains("找不到"), "{}", env["details"]);
    assert!(st.confirm.list_open(None).is_empty());

    // 预览：通过 2 项；定位失败 / 本批重复 / 联系方式各拒 1 项，不影响其余项
    let (is_error, env, text) = call(
        &client,
        "upsert_profile_items",
        json!({
            "resume_id": resume_id,
            "items": [
                { "kind": "skill", "label": " Rust ", "detail": { "category": "语言" }, "proficiency": "熟悉", "source_quote": "熟悉 Rust 与 Tokio" },
                { "kind": "experience", "label": "某公司 · 后端工程师", "source_quote": "负责电商系统的设计与落地",
                  "detail": { "company": "某公司", "title": "后端工程师", "start": "2019-07", "end": "2024-06", "points": [] } },
                { "kind": "skill", "label": "Go", "detail": {}, "source_quote": "简历原文里完全没有这一句话" },
                { "kind": "skill", "label": "Rust", "detail": {}, "source_quote": "后端工程师，熟悉 Rust 与 Tokio" },
                { "kind": "skill", "label": "Axum", "detail": { "phone": "13800138000" }, "source_quote": "熟悉 Rust 与 Tokio，掌握 Axum" },
            ],
        }),
    )
    .await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env, text);
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    let preview = &env["preview"];
    assert_eq!(preview["action"], json!("upsert_profile_items"));
    assert_eq!(preview["title"], json!("解析简历档案 → 新增 2 项"));
    assert_eq!(
        preview["target"],
        json!({ "project_id": pid, "name": "后端", "resume_id": resume_id, "resume_version": 1, "file_name": "v1-李四简历.md" })
    );
    // 票据参数是规范化后的形态（去首尾空白），不含 confirmation_id
    assert_eq!(preview["params"]["resume_id"], json!(resume_id));
    assert_eq!(preview["params"]["items"][0]["label"], json!("Rust"));
    let impact = preview["impact"].as_str().unwrap();
    assert!(
        impact.contains("2 项待确认档案") && impact.contains("技能 1、经历 1") && impact.contains("档案页审阅"),
        "{impact}"
    );
    let warnings = preview["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 3, "{warnings:?}");
    for (i, needle) in [(0usize, "找不到"), (1, "与本批第 1 项重复"), (2, "联系方式")] {
        let warning = warnings[i].as_str().unwrap();
        assert!(warning.starts_with(&format!("items[{}] 未通过", i + 2)) && warning.contains(needle), "{warning}");
    }
    // UI 收到 confirmation.created；尚未写入
    let created = next_event(&mut events, "confirmation.created");
    assert_eq!((created.project_id, created.payload["id"].clone()), (Some(pid), json!(id)));
    let (status, body) = rest(st, Method::GET, &format!("/api/profile/items?project_id={pid}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["counts"], json!({ "pending": 0, "confirmed": 0, "rejected": 0 }));

    // pending 重放：Agent 拿到 confirmationId 也不能写
    let args = replay_args(&preview["params"], &id);
    let (is_error, env, _) = call(&client, "upsert_profile_items", args.clone()).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_NOT_APPROVED")));

    // UI 批准 → 参数不符 MISMATCH → 同参重放成功
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{id}/approve"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["status"], json!("approved"));
    let mut changed = args.clone();
    changed["items"][0]["label"] = json!("Rust 语言");
    let (is_error, env, _) = call(&client, "upsert_profile_items", changed).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_MISMATCH")));

    let (is_error, env, _) = call(&client, "upsert_profile_items", args.clone()).await;
    assert_eq!(is_error, Some(false), "{env}");
    let data = &env["data"];
    let created: Vec<&Value> = data["created"].as_array().unwrap().iter().collect();
    assert_eq!(created.len(), 2);
    assert_eq!(data["updated"], json!([]));
    assert_eq!(data["skipped"], json!([]));
    let rejected = data["rejected"].as_array().unwrap();
    assert_eq!(rejected.iter().map(|r| r["index"].as_u64().unwrap()).collect::<Vec<_>>(), [2, 3, 4]);
    assert!(rejected[0]["reason"].as_str().unwrap().contains("找不到"));
    assert!(rejected[1]["reason"].as_str().unwrap().contains("重复"));
    assert!(rejected[2]["reason"].as_str().unwrap().contains("联系方式"));
    assert_eq!(data["counts"], json!({ "pending": 2, "confirmed": 0, "rejected": 0 }));
    let (rust_item, job) = (created[0], created[1]);
    assert_eq!(
        (
            rust_item["id"].as_i64(),
            rust_item["ref"].as_str(),
            rust_item["status"].as_str(),
            rust_item["source"].as_str()
        ),
        (Some(1), Some("[P-1]"), Some("pending"), Some("resume"))
    );
    assert_eq!((rust_item["label"].as_str(), rust_item["proficiency"].as_str()), (Some("Rust"), Some("熟悉")));
    assert_eq!(job["detail"]["company"], json!("某公司"));
    // 来源定位由服务端生成：区间正是简历原文里的引文，并带上简历版本
    for (item, quote) in [(rust_item, "熟悉 Rust 与 Tokio"), (job, "负责电商系统的设计与落地")] {
        assert_eq!(located(RESUME, item), quote);
        assert_eq!(item["source_ref"]["resume_id"], json!(resume_id));
        assert_eq!(item["source_ref"]["version"], json!(1));
        assert_eq!(item["resume_version"], json!(1));
        assert_eq!(item["source_quote"], json!(quote));
    }

    // 事件与审计：先 `confirmation.resolved{consumed}`、后一条 `profile.updated{reason:create}`；
    // 审计明细只记 id 与数量，不含档案文本
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["status"], json!("consumed"));
    let event = next_event(&mut events, KIND_PROFILE_UPDATED);
    assert_eq!(event.project_id, Some(pid));
    assert_eq!(event.payload, json!({ "reason": "create", "counts": { "pending": 2, "confirmed": 0, "rejected": 0 } }));
    let rows = st.audit.list(Some(pid), 50).await.unwrap();
    let audit = rows.iter().find(|r| r.action == "profile.item.create").expect("profile.item.create audit");
    assert_eq!(audit.target, None);
    assert_eq!(
        serde_json::from_str::<Value>(audit.detail_json.as_deref().unwrap()).unwrap(),
        json!({
            "ids": [1, 2], "count": 2, "source": "resume", "resume_id": resume_id,
        })
    );
    assert!(!audit.detail_json.as_deref().unwrap().contains("Rust"));
    assert!(rows.iter().any(|r| r.action == "confirmation.consume" && r.target.as_deref() == Some(id.as_str())));

    // 一次性消费：再次重放 → 410
    let (is_error, env, _) = call(&client, "upsert_profile_items", args).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_GONE")));

    // get_profile：只出已确认项 → 现在为空，但 counts 带出待确认数量
    let (is_error, env, _) = call(&client, "get_profile", json!({})).await;
    assert_eq!(is_error, Some(false));
    assert_eq!(
        env["data"],
        json!({ "items": [], "next_cursor": null, "counts": { "pending": 2, "confirmed": 0, "rejected": 0 } })
    );

    // 用户在对话中点名确认 [P-1]：预览逐项列出；含非待确认的 id → 400 且不签发
    let (is_error, env, _) = call(&client, "confirm_profile_items", json!({ "ids": [999, 1] })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")));
    assert_eq!(env["details"]["ids"], json!([999]));
    let (is_error, env, _) = call(&client, "confirm_profile_items", json!({ "ids": [1, 1] })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_REQUIRED")));
    let confirm_id = env["confirmationId"].as_str().unwrap().to_owned();
    let preview = &env["preview"];
    assert_eq!(preview["action"], json!("confirm_profile_items"));
    assert_eq!(preview["title"], json!("确认档案项 × 1"));
    assert_eq!(preview["target"], json!({ "project_id": pid, "name": "后端" }));
    assert_eq!(preview["params"], json!({ "ids": [1] }));
    assert_eq!(preview["items"], json!([{ "ref": "[P-1]", "kind": "skill", "label": "Rust" }]));
    assert!(preview["impact"].as_str().unwrap().contains("技能 1"));
    assert_eq!(next_event(&mut events, "confirmation.created").payload["id"], json!(confirm_id));
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{confirm_id}/approve"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (is_error, env, _) = call(&client, "confirm_profile_items", replay_args(&preview["params"], &confirm_id)).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!(env["data"], json!({ "confirmed": 1, "counts": { "pending": 1, "confirmed": 1, "rejected": 0 } }));
    let event = next_event(&mut events, KIND_PROFILE_UPDATED);
    assert_eq!(
        event.payload,
        json!({ "reason": "confirm", "counts": { "pending": 1, "confirmed": 1, "rejected": 0 } })
    );

    // get_profile：已确认项带 ref；待确认项不可见；类型筛选 / 游标与 REST 同一口径
    let (_, env, _) = call(&client, "get_profile", json!({})).await;
    let items = env["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!((items[0]["ref"].as_str(), items[0]["label"].as_str()), (Some("[P-1]"), Some("Rust")));
    assert_eq!(env["data"]["counts"], json!({ "pending": 1, "confirmed": 1, "rejected": 0 }));
    let (_, env, _) = call(&client, "get_profile", json!({ "kind": "experience" })).await;
    assert_eq!(env["data"]["items"], json!([]));
    for bad in [
        json!({ "kind": "nope" }),
        json!({ "limit": 201 }),
        json!({ "limit": 0 }),
        json!({ "cursor": "experience|1" }),
        json!({ "project_id": pid }),
    ] {
        let (is_error, env, _) = call(&client, "get_profile", bad.clone()).await;
        assert_eq!((is_error, env["code"].clone()), (Some(true), json!("VALIDATION")), "{bad}");
    }
    // 只有一项时没有下一页
    let (_, env, _) = call(&client, "get_profile", json!({ "kind": "skill", "limit": 1 })).await;
    assert_eq!(
        (env["data"]["items"].as_array().unwrap().len(), env["data"]["next_cursor"].clone()),
        (1, Value::Null)
    );

    // 再次抽取：已确认的同键项跳过并计入 skipped；待确认的同键项（[P-2]）被重写，id 与状态不变；新项照常新增
    let items = json!([
        { "kind": "skill", "label": "Rust", "detail": {}, "source_quote": "熟悉 Rust 与 Tokio" },
        { "kind": "experience", "label": "某公司 · 后端工程师", "source_quote": "负责电商系统的设计与落地",
          "detail": { "company": "某公司", "title": "资深后端工程师", "start": "2019-07", "end": "2024-06", "points": [] } },
        { "kind": "skill", "label": "Tokio", "detail": { "category": "框架" }, "proficiency": "熟悉", "source_quote": "Rust 与 Tokio，掌握 Axum" },
    ]);
    let (is_error, env, _) = call(&client, "upsert_profile_items", json!({ "items": items })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_REQUIRED")));
    let preview = &env["preview"];
    assert_eq!(preview["title"], json!("解析简历档案 → 新增 2 项"));
    assert_eq!(preview["params"]["resume_id"], json!(resume_id));
    assert!(preview["impact"].as_str().unwrap().contains("其中 1 项重写"), "{}", preview["impact"]);
    assert_eq!(preview["warnings"].as_array().unwrap().len(), 1);
    assert!(preview["warnings"][0].as_str().unwrap().contains("将跳过（下标 [0]）"), "{}", preview["warnings"]);
    let again = env["confirmationId"].as_str().unwrap().to_owned();
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{again}/approve"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (is_error, env, _) = call(&client, "upsert_profile_items", replay_args(&preview["params"], &again)).await;
    assert_eq!(is_error, Some(false), "{env}");
    let data = &env["data"];
    assert_eq!(data["skipped"], json!([0]));
    assert_eq!(data["rejected"], json!([]));
    assert_eq!(data["updated"].as_array().unwrap().len(), 1);
    assert_eq!(
        (
            data["updated"][0]["id"].as_i64(),
            data["updated"][0]["status"].as_str(),
            data["updated"][0]["detail"]["title"].as_str()
        ),
        (Some(2), Some("pending"), Some("资深后端工程师"))
    );
    assert_eq!(
        (data["created"].as_array().unwrap().len(), data["created"][0]["ref"].as_str(), data["created"][0]["label"].as_str()),
        (1, Some("[P-3]"), Some("Tokio"))
    );
    assert_eq!(located(RESUME, &data["created"][0]), "Rust 与 Tokio，掌握 Axum");
    // 事件先 create 后 update（各一条）；审计同样各一条，明细只记 id 与数量
    let mut reasons = Vec::new();
    for _ in 0..2 {
        reasons.push(next_event(&mut events, KIND_PROFILE_UPDATED).payload["reason"].clone());
    }
    assert_eq!(reasons, [json!("create"), json!("update")]);
    let rows = st.audit.list(Some(pid), 50).await.unwrap();
    assert!(
        rows.iter().any(|r| r.action == "profile.item.update" && r.target.is_none() && detail(r)["ids"] == json!([2]))
    );
    assert!(rows.iter().any(|r| r.action == "profile.item.create" && detail(r)["ids"] == json!([3])));
    assert!(rows.iter().any(|r| r.action == "profile.item.confirm" && detail(r) == json!({ "ids": [1], "count": 1 })));

    // 游标：再确认一项技能后同类型有两页，与 REST 同一口径（`<kind>|<id>`）
    let (status, body) = rest(st, Method::POST, "/api/profile/items/confirm", Some(&json!({ "ids": [3] }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, env, _) = call(&client, "get_profile", json!({ "kind": "skill", "limit": 1 })).await;
    assert_eq!(
        (env["data"]["items"][0]["ref"].as_str(), env["data"]["next_cursor"].clone()),
        (Some("[P-1]"), json!("skill|1"))
    );
    let (_, env, _) = call(&client, "get_profile", json!({ "kind": "skill", "limit": 1, "cursor": "skill|1" })).await;
    assert_eq!(
        (env["data"]["items"][0]["ref"].as_str(), env["data"]["next_cursor"].clone()),
        (Some("[P-3]"), Value::Null)
    );
    assert_eq!(env["data"]["counts"], json!({ "pending": 1, "confirmed": 2, "rejected": 0 }));

    // 方向隔离：另一个方向看不到本方向的简历与档案
    let other = create_project_via_rest(st, "前端").await["id"].as_i64().unwrap();
    let other_client = connect(server.port, &pi_token(st, other)).await.unwrap();
    let (_, env, _) = call(&other_client, "get_resume", json!({})).await;
    assert_eq!(env["code"], json!("NOT_FOUND"));
    let (_, env, _) =
        call(&other_client, "upsert_profile_items", json!({ "resume_id": resume_id, "items": [rust] })).await;
    assert_eq!(env["code"], json!("NOT_FOUND"));
    let (is_error, env, _) = call(&other_client, "get_profile", json!({})).await;
    assert_eq!(
        (is_error, env["data"]["counts"].clone()),
        (Some(false), json!({ "pending": 0, "confirmed": 0, "rejected": 0 }))
    );
    let (_, env, _) = call(&other_client, "confirm_profile_items", json!({ "ids": [1] })).await;
    assert_eq!((env["code"].clone(), env["details"]["ids"].clone()), (json!("VALIDATION"), json!([1])));

    // 外部只读 token：读须显式 project_id，写一律 FORBIDDEN
    st.agent_tokens.insert("ext-secret", McpScope { project_id: None, kind: ScopeKind::External });
    let ext = connect(server.port, "ext-secret").await.unwrap();
    let (is_error, env, _) = call(&ext, "get_profile", json!({ "project_id": pid })).await;
    assert_eq!((is_error, env["data"]["counts"]["confirmed"].clone()), (Some(false), json!(2)));
    let (_, env, _) = call(&ext, "get_profile", json!({})).await;
    assert_eq!(env["code"], json!("VALIDATION"));
    for tool in ["upsert_profile_items", "confirm_profile_items"] {
        let (_, env, _) = call(&ext, tool, json!({ "ids": [1], "items": [] })).await;
        assert_eq!(env["code"], json!("FORBIDDEN"), "{tool}");
    }

    // rmcp 参数校验失败：纯文本结果，无信封
    assert_param_error(&client, "upsert_profile_items", Some(json!({}))).await;
    assert_param_error(
        &client,
        "upsert_profile_items",
        Some(json!({ "items": [{ "kind": "skill", "label": "Go", "source_quote": 12 }] })),
    )
    .await;
    assert_param_error(&client, "confirm_profile_items", Some(json!({ "ids": "1" }))).await;
    assert_param_error(&client, "get_profile", Some(json!({ "limit": "many" }))).await;
}

#[tokio::test]
async fn upsert_confirmation_is_bound_to_the_previewed_resume_version() {
    let server = spawn_server().await;
    let st = &server.state;
    let pid = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    wait_pi_crashed(st).await;
    let v1 = upload_resume(st, "李四简历.md", RESUME.as_bytes()).await;
    let resume_id = v1["id"].as_i64().unwrap();
    let client = connect(server.port, &pi_token(st, pid)).await.unwrap();
    let original = json!({
        "items": [{ "kind": "skill", "label": "Rust", "detail": {}, "source_quote": "熟悉 Rust 与 Tokio" }]
    });

    let (is_error, env, _) = call(&client, "upsert_profile_items", original.clone()).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_REQUIRED")));
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    let preview = env["preview"].clone();
    assert_eq!(preview["target"]["resume_id"], json!(resume_id));
    assert_eq!(preview["params"]["resume_id"], json!(resume_id), "缺省版本在票据中落成具体 id");

    // 批准前上传 v2：原始省略参数会解析到另一个指纹，必须拒绝而不是静默改写预览目标。
    let v2 = upload_resume(st, "李四简历.md", SECOND.as_bytes()).await;
    assert_ne!(v2["id"], v1["id"]);
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{id}/approve"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut original_replay = original;
    original_replay["confirmation_id"] = json!(id);
    let (is_error, env, _) = call(&client, "upsert_profile_items", original_replay).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_MISMATCH")), "{env}");
    let (_, body) = rest(st, Method::GET, "/api/profile/items?status=pending", None).await;
    assert_eq!(body["data"]["items"], json!([]), "版本漂移不得产生业务写入");

    // 卡片返回的 canonical 参数仍明确指向 v1，可按用户实际批准的版本完成写入。
    let (is_error, env, _) = call(&client, "upsert_profile_items", replay_args(&preview["params"], &id)).await;
    assert_eq!(is_error, Some(false), "{env}");
    let created = &env["data"]["created"][0];
    assert_eq!(created["source_ref"]["resume_id"], json!(resume_id));
    assert_eq!(created["source_ref"]["version"], json!(1));
    assert_eq!(located(RESUME, created), "熟悉 Rust 与 Tokio");
}
