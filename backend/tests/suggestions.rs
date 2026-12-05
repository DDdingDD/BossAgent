//! 建议审阅 REST（PRD §3.7 F-07-02 / F-07-03；ARCH §14.3「建议审阅闭环」的 REST 侧）：草案经领域服务写入（生成入口是
//! MCP `save_resume_suggestions`，见 `mcp_resumes.rs`）→ 列表 / 按岗位读取 / 详情 → 审阅决定（接受 / 拒绝 / 编辑）→
//! 重新绑定 → `status=reviewed` → 重新生成后版本冲突；参数错误、方向隔离与审计。
//! 证据规则的细粒度用例在 `evidence` / `resumes::suggestions` 的单元测试里。

mod common;

use axum::http::{Method, StatusCode};
use bossagent_backend::jobs::normalize::normalize;
use bossagent_backend::resumes::suggestions::{parse_save_input, save};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::jobs::JobRepo;
use bossagent_backend::tasks::sidecar::{Brand, Hr, JobItem, LiveStatus};
use bossagent_backend::util::now_iso;
use common::mcp::{create_project_via_rest, rest, spawn_server, Server};
use serde_json::{json, Value};

const DESC: &str = "负责电商平台后端服务的设计与开发。岗位要求：熟悉 Rust 语言与 Tokio 异步运行时，有分布式系统设计经验，\
                    熟悉 MySQL 与 Redis，具备良好的沟通能力和团队协作精神，能够独立承担模块开发与线上问题排查，有高并发场景经验者优先。";
const QUOTE_RUST: &str = "熟悉 Rust 语言与 Tokio 异步运行时";
const QUOTE_DIST: &str = "有分布式系统设计经验";
const QUOTE_HCPU: &str = "有高并发场景经验者优先";
const QUOTE_COMM: &str = "具备良好的沟通能力和团队协作精神";
const S1: &str = "五年 Rust 后端经验，主导电商系统重构";
const S2: &str = "设计过日订单百万级的分布式交易链路";
const EDITED: &str = "主导过 Kafka 迁移";

struct Fixture {
    st: Server,
    project_id: i64,
    other_id: i64,
    /// 本方向：有草案的岗位 / 没有草案的岗位。
    job: i64,
    bare_job: i64,
    /// 他方向的岗位。
    other_job: i64,
    /// 已确认的档案项 ×2、未确认的档案项 ×1。
    rust: i64,
    dist: i64,
    mq: i64,
}

/// 入库一条岗位（真实 normalize）并返回行 id。
async fn seed_job(state: &AppState, project_id: i64, boss_id: &str, title: &str, company: &str) -> i64 {
    let item = JobItem {
        boss_job_id: boss_id.into(),
        encrypt_job_id: format!("e-{boss_id}"),
        title: title.into(),
        company: company.into(),
        city: "上海".into(),
        district: "浦东新区".into(),
        salary: "15-25K".into(),
        exp: "3-5年".into(),
        edu: "本科".into(),
        desc: DESC.into(),
        url: format!("https://www.zhipin.com/job_detail/e-{boss_id}.html"),
        security_id: format!("s-{boss_id}"),
        skills: vec!["Rust".into()],
        welfare: vec![],
        brand: Brand { industry: "互联网".into(), scale: "100-499人".into(), stage: "不需要融资".into() },
        hr: Hr { name: "王女士".into(), title: "HR".into() },
        live_status: LiveStatus::Open,
        raw: json!({}),
    };
    let job = normalize(&item, &Default::default(), None).unwrap();
    state.db.with_conn(move |c| JobRepo::upsert_batch(c, project_id, &[job], &now_iso())).await.unwrap();
    let boss_id = boss_id.to_owned();
    state.db.with_conn(move |c| JobRepo::get_by_boss_id(c, project_id, &boss_id)).await.unwrap().unwrap().id
}

/// 经 REST 新建一个手动来源的档案项，返回 id。
async fn new_item(state: &AppState, project_id: i64, label: &str) -> i64 {
    let (status, body) = rest(state, Method::POST, &format!("/api/profile/items?project_id={project_id}"), Some(&json!({ "kind": "skill", "label": label, "detail": { "note": "测试" }, "source": "manual" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"]["id"].as_i64().unwrap()
}

async fn setup() -> Fixture {
    let st = spawn_server().await;
    let s = &st.state;
    let project_id = create_project_via_rest(s, "后端").await["id"].as_i64().unwrap();
    let other_id = create_project_via_rest(s, "前端").await["id"].as_i64().unwrap();
    let (rust, dist, mq) = (new_item(s, project_id, "Rust").await, new_item(s, project_id, "分布式").await, new_item(s, project_id, "消息队列").await);
    let (status, body) = rest(s, Method::POST, &format!("/api/profile/items/confirm?project_id={project_id}"), Some(&json!({ "ids": [rust, dist] }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let job = seed_job(s, project_id, "j-1", "Rust 开发", "某公司").await;
    let bare_job = seed_job(s, project_id, "j-3", "后端架构师", "另一家公司").await;
    let other_job = seed_job(s, other_id, "j-2", "前端开发", "某公司").await;
    Fixture { st, project_id, other_id, job, bare_job, other_job, rust, dist, mq }
}

/// 经领域服务写一份四条建议的草案（S1 / S2 各绑定一个已确认档案项，S3 待确认，S4 avoid），返回建议 id。
async fn draft(state: &AppState, project_id: i64, job: i64, rust: i64, dist: i64) -> i64 {
    let params = json!({
        "job_id": job,
        "jd_requirements": {
            "required": [{ "text": "熟悉 Rust 与 Tokio", "quote": QUOTE_RUST }],
            "preferred": [{ "text": "分布式系统经验", "quote": QUOTE_DIST }],
            "nice_to_have": []
        },
        "items": [
            { "action": "rewrite", "original": "负责后端接口开发", "suggestion": S1, "jd_quote": QUOTE_RUST, "profile_item_ids": [rust], "risk": "safe" },
            { "action": "emphasize", "original": "参与过交易系统", "suggestion": S2, "jd_quote": QUOTE_DIST, "profile_item_ids": [dist], "risk": "safe" },
            { "action": "add", "original": "", "suggestion": "有高并发秒杀系统的实战经验", "jd_quote": QUOTE_HCPU, "risk": "needs_confirmation" },
            { "action": "add", "original": "", "suggestion": "可以接受长期出差驻场", "jd_quote": QUOTE_COMM, "risk": "avoid" }
        ]
    });
    let input = parse_save_input(&params).unwrap();
    save(state, project_id, &input).await.unwrap().id
}

/// 一条不带绑定的待确认建议（没有档案项的方向也能保存）。
async fn unbound_draft(state: &AppState, project_id: i64, job: i64) -> i64 {
    let params = json!({ "job_id": job, "items": [{ "action": "add", "suggestion": "熟悉 React 与 TypeScript", "risk": "needs_confirmation" }] });
    save(state, project_id, &parse_save_input(&params).unwrap()).await.unwrap().id
}

async fn get(state: &AppState, uri: &str) -> Value {
    let (status, body) = rest(state, Method::GET, uri, None).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body["data"].clone()
}

async fn put(state: &AppState, method: Method, uri: &str, body: &Value) -> (StatusCode, Value) {
    rest(state, method, uri, Some(body)).await
}

/// 某方向审计里的建议相关动作（按写入顺序）及其明细。
async fn audit(state: &AppState, project_id: i64) -> Vec<(String, Value)> {
    state
        .db
        .with_conn(move |c| {
            let mut stmt = c.prepare("SELECT action, detail_json FROM audit_log WHERE project_id = ?1 AND action LIKE 'suggestion.%' ORDER BY id")?;
            let rows = stmt.query_map([project_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .await
        .unwrap()
        .into_iter()
        .map(|(action, detail)| (action, serde_json::from_str(&detail).unwrap_or(Value::Null)))
        .collect()
}

#[tokio::test]
async fn review_flow_decisions_rebind_and_status() {
    let f = setup().await;
    let s = &f.st.state;
    let id = draft(s, f.project_id, f.job, f.rust, f.dist).await;
    let other = unbound_draft(s, f.other_id, f.other_job).await;

    // 列表：本方向的草案摘要（岗位 + 计数）；他方向为空；不存在的方向 404；非法 project_id 400
    let list = get(s, &format!("/api/suggestions?project_id={}", f.project_id)).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(
        (list[0]["id"].as_i64(), list[0]["job"]["id"].as_i64(), list[0]["job"]["title"].as_str(), list[0]["status"].as_str(), list[0]["revision"].as_i64()),
        (Some(id), Some(f.job), Some("Rust 开发"), Some("draft"), Some(1))
    );
    assert_eq!(list[0]["counts"], json!({ "total": 4, "approved": 0, "rejected": 0, "pending": 4, "safe": 2, "needs_confirmation": 1, "avoid": 1 }));
    assert!(list[0].get("items").is_none() && list[0].get("jd_requirements").is_none(), "摘要不带条目与 JD 拆解：{}", list[0]);
    let other_list = get(s, &format!("/api/suggestions?project_id={}", f.other_id)).await;
    assert_eq!(
        (other_list.as_array().unwrap().len(), other_list[0]["id"].as_i64(), other_list[0]["job_id"].as_i64(), other_list[0]["job"]["title"].as_str(), other_list[0]["status"].as_str()),
        (1, Some(other), Some(f.other_job), Some("前端开发"), Some("draft"))
    );
    let (status, body) = rest(s, Method::GET, "/api/suggestions?project_id=999", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = rest(s, Method::GET, "/api/suggestions?project_id=abc", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // 按岗位读取：有草案 → 详情（缺省当前方向）；没有 → null；他方向岗位 → 404；路径 id 非法 → 400
    assert_eq!(get(s, &format!("/api/jobs/{}/suggestions", f.job)).await["id"], id);
    assert_eq!(get(s, &format!("/api/jobs/{}/suggestions?project_id={}", f.bare_job, f.project_id)).await, Value::Null);
    let (status, body) = rest(s, Method::GET, &format!("/api/jobs/{}/suggestions", f.other_job), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, _) = rest(s, Method::GET, "/api/jobs/0/suggestions", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 详情：JD 拆解 + 条目（稳定编号、绑定引用、可批准）
    let view = get(s, &format!("/api/suggestions/{id}")).await;
    assert_eq!(view["job"], json!({ "id": f.job, "title": "Rust 开发", "company": "某公司", "city": "上海", "salary_text": "15-25K" }));
    assert_eq!(view["jd_requirements"]["required"], json!([{ "text": "熟悉 Rust 与 Tokio", "quote": QUOTE_RUST }]));
    assert_eq!(view["jd_requirements"]["preferred"][0]["quote"], QUOTE_DIST);
    assert_eq!(view["jd_requirements"]["nice_to_have"], json!([]));
    assert_eq!((view["status"].as_str(), view["revision"].as_i64(), view["counts"]["total"].as_u64()), (Some("draft"), Some(1), Some(4)));
    let items = view["items"].as_array().unwrap();
    assert_eq!(
        (items[0]["suggestion_item_id"].as_i64(), items[0]["action"].as_str(), items[0]["original"].as_str(), items[0]["suggestion"].as_str(), items[0]["jd_quote"].as_str()),
        (Some(1), Some("rewrite"), Some("负责后端接口开发"), Some(S1), Some(QUOTE_RUST))
    );
    assert_eq!((items[0]["risk"].as_str(), items[0]["decision"].as_str(), items[0]["approvable"].as_bool()), (Some("safe"), Some("pending"), Some(true)));
    assert_eq!((items[0]["profile_item_ids"].clone(), items[0]["profile_refs"].clone()), (json!([f.rust]), json!([format!("[P-{}]", f.rust)])));
    assert!(items[0]["edited_text"].is_null());
    assert_eq!((items[0]["effective_text"].as_str(), items[2]["risk"].as_str(), items[2]["approvable"].as_bool(), items[2]["profile_refs"].clone()), (Some(S1), Some("needs_confirmation"), Some(false), json!([])));
    assert_eq!((items[3]["risk"].as_str(), items[3]["approvable"].as_bool()), (Some("avoid"), Some(false)));
    assert_eq!(items[3]["suggestion_item_id"], 4);

    // 参数格式：缺 / 非法 revision、decisions 不是数组、条目缺 decision → 400，不写入
    let uri = format!("/api/suggestions/{id}/decisions?project_id={}", f.project_id);
    for (body, field) in [
        (json!({ "decisions": [{ "item_id": 1, "decision": "approved" }] }), Some("revision")),
        (json!({ "revision": "x", "decisions": [] }), Some("revision")),
        (json!({ "revision": 0, "decisions": [] }), Some("revision")),
        (json!({ "revision": 1 }), Some("decisions")),
        (json!({ "revision": 1, "decisions": { "item_id": 1 } }), Some("decisions")),
        (json!({ "revision": 1, "decisions": [{ "item_id": 1 }] }), None),
        (json!({ "revision": 1, "decisions": [{ "item_id": 0, "decision": "approved" }] }), None),
        (json!({ "revision": 1, "decisions": [] }), None),
    ] {
        let (status, out) = put(s, Method::PUT, &uri, &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {out}");
        if let Some(field) = field {
            assert_eq!(out["details"]["field"], field, "{body}: {out}");
        }
    }
    assert_eq!(get(s, &format!("/api/suggestions/{id}")).await["counts"]["approved"], 0, "格式错误不写入");

    // 证据：接受 needs_confirmation → 422；接受 avoid → 400；未知条目 → 422；一批里有一条不合格 → 整批不写
    let (status, out) = put(s, Method::PUT, &uri, &json!({ "revision": 1, "decisions": [{ "item_id": 3, "decision": "approved" }] })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
    assert_eq!((out["code"].as_str(), out["details"]["item_id"].as_i64(), out["details"]["reason"].as_str()), (Some("EVIDENCE_NOT_CONFIRMED"), Some(3), Some("not_safe")));
    let (status, out) = put(s, Method::PUT, &uri, &json!({ "revision": 1, "decisions": [{ "item_id": 4, "decision": "approved" }] })).await;
    assert_eq!((status, out["code"].as_str(), out["details"]["reason"].as_str()), (StatusCode::BAD_REQUEST, Some("VALIDATION"), Some("avoid_not_approvable")));
    let (status, out) = put(s, Method::PUT, &uri, &json!({ "revision": 1, "decisions": [{ "item_id": 1, "decision": "approved" }, { "item_id": 9, "decision": "rejected" }] })).await;
    assert_eq!((status, out["code"].as_str(), out["details"]["reason"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("EVIDENCE_MISSING"), Some("unknown_item")));
    assert_eq!(get(s, &format!("/api/suggestions/{id}")).await["counts"]["approved"], 0, "整批不写");

    // 接受 S1 + 拒绝 S4 → reviewed；版本不变
    let (status, body) = put(s, Method::PUT, &uri, &json!({ "revision": 1, "decisions": [{ "item_id": 1, "decision": "approved" }, { "item_id": 4, "decision": "rejected" }] })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let view = &body["data"];
    assert_eq!((view["status"].as_str(), view["revision"].as_i64()), (Some("reviewed"), Some(1)));
    assert_eq!(view["counts"], json!({ "total": 4, "approved": 1, "rejected": 1, "pending": 2, "safe": 2, "needs_confirmation": 1, "avoid": 1 }));
    assert_eq!((view["items"][0]["decision"].as_str(), view["items"][3]["decision"].as_str()), (Some("approved"), Some("rejected")));
    assert_eq!(get(s, &format!("/api/jobs/{}/suggestions", f.job)).await["status"], "reviewed");

    // 编辑 S2 并同单批准 → 过期（422）；只保存编辑 → pending、生效文本为编辑后的文本、不可批准
    let (status, out) = put(s, Method::PUT, &uri, &json!({ "revision": 1, "decisions": [{ "item_id": 2, "decision": "approved", "edited_text": EDITED }] })).await;
    assert_eq!((status, out["code"].as_str(), out["details"]["reason"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("EVIDENCE_STALE"), Some("text_changed")));
    let (status, body) = put(s, Method::PUT, &uri, &json!({ "revision": 1, "decisions": [{ "item_id": 2, "decision": "pending", "edited_text": format!("  {EDITED}  ") }] })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let item = &body["data"]["items"][1];
    assert_eq!((item["decision"].clone(), item["edited_text"].clone(), item["effective_text"].clone(), item["approvable"].clone()), (json!("pending"), json!(EDITED), json!(EDITED), json!(false)));
    assert_eq!(body["data"]["status"], "reviewed", "已做出的决定仍在");

    // 重新绑定 S2：格式错误 / 未确认的档案项 → 400 / 422；avoid 条目 → 400
    let ruri = format!("/api/suggestions/{id}/items/2/rebind?project_id={}", f.project_id);
    for body in [json!({ "profile_item_ids": [f.rust] }), json!({ "revision": 1, "profile_item_ids": "x" }), json!({ "revision": 1, "profile_item_ids": [0] }), json!({ "revision": 1, "profile_item_ids": [] })] {
        let (status, out) = put(s, Method::POST, &ruri, &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {out}");
    }
    let (status, out) = put(s, Method::POST, &ruri, &json!({ "revision": 1, "profile_item_ids": [f.mq] })).await;
    assert_eq!((status, out["code"].as_str(), out["details"]["profile_item_ids"].clone(), out["details"]["item_id"].as_i64()), (StatusCode::UNPROCESSABLE_ENTITY, Some("EVIDENCE_NOT_CONFIRMED"), json!([f.mq]), Some(2)));
    let (status, out) = put(s, Method::POST, &format!("/api/suggestions/{id}/items/4/rebind?project_id={}", f.project_id), &json!({ "revision": 1, "profile_item_ids": [f.rust] })).await;
    assert_eq!((status, out["details"]["reason"].as_str()), (StatusCode::BAD_REQUEST, Some("avoid_not_approvable")));
    let (status, _) = put(s, Method::POST, &format!("/api/suggestions/{id}/items/9/rebind?project_id={}", f.project_id), &json!({ "revision": 1, "profile_item_ids": [f.rust] })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = rest(s, Method::POST, &format!("/api/suggestions/{id}/items/0/rebind?project_id={}", f.project_id), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "路径 item_id 非法");
    assert_eq!(get(s, &format!("/api/suggestions/{id}")).await["items"][1]["decision"], "pending", "失败的重新绑定不改动决定");

    // 重新绑定成功：保留编辑文本、风险 safe、绑定去重、决定回到 pending → 之后可以接受编辑后的文本
    let (status, body) = put(s, Method::POST, &ruri, &json!({ "revision": 1, "profile_item_ids": [f.dist, f.dist, f.rust] })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let item = &body["data"]["items"][1];
    assert_eq!((item["decision"].clone(), item["risk"].clone(), item["edited_text"].clone(), item["profile_item_ids"].clone(), item["profile_refs"].clone(), item["approvable"].clone()), (json!("pending"), json!("safe"), json!(EDITED), json!([f.rust, f.dist]), json!([format!("[P-{}]", f.rust), format!("[P-{}]", f.dist)]), json!(true)));
    let (status, body) = put(s, Method::PUT, &uri, &json!({ "revision": 1, "decisions": [{ "item_id": 2, "decision": "approved", "edited_text": EDITED }] })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // 重新绑定后 S2 为 safe、可接受；S3 仍是 needs_confirmation
    assert_eq!(
        (body["data"]["items"][1]["decision"].as_str(), body["data"]["items"][1]["risk"].as_str(), body["data"]["counts"]["approved"].as_u64(), body["data"]["counts"]["needs_confirmation"].as_u64()),
        (Some("approved"), Some("safe"), Some(2), Some(1))
    );

    // 版本不符 → 409
    let (status, out) = put(s, Method::PUT, &uri, &json!({ "revision": 2, "decisions": [{ "item_id": 3, "decision": "rejected" }] })).await;
    assert_eq!((status, out["code"].as_str(), out["details"].clone()), (StatusCode::CONFLICT, Some("REV_CONFLICT"), json!({ "expected_revision": 2, "current_revision": 1 })));

    // 方向隔离：他方向的建议读 / 写均 404；以其所属方向读取正常；不存在 → 404；路径 id 非法 → 400
    for uri in [format!("/api/suggestions/{other}"), format!("/api/suggestions/{other}?project_id={}", f.project_id)] {
        let (status, body) = rest(s, Method::GET, &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {body}");
    }
    let (status, _) = put(s, Method::PUT, &format!("/api/suggestions/{other}/decisions?project_id={}", f.project_id), &json!({ "revision": 1, "decisions": [{ "item_id": 1, "decision": "rejected" }] })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = put(s, Method::POST, &format!("/api/suggestions/{other}/items/1/rebind?project_id={}", f.project_id), &json!({ "revision": 1, "profile_item_ids": [f.rust] })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(get(s, &format!("/api/suggestions/{other}?project_id={}", f.other_id)).await["items"].as_array().unwrap().len(), 1);
    let (status, _) = rest(s, Method::GET, "/api/suggestions/99999", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for uri in ["/api/suggestions/0", "/api/suggestions/abc"] {
        let (status, _) = rest(s, Method::GET, uri, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
    }

    // 审计：保存 → 决定 → 决定 → 重新绑定 → 决定（只记成功写入）
    let entries = audit(s, f.project_id).await;
    let actions: Vec<&str> = entries.iter().map(|(a, _)| a.as_str()).collect();
    assert_eq!(actions, ["suggestion.save", "suggestion.decide", "suggestion.decide", "suggestion.rebind", "suggestion.decide"]);
    assert_eq!(entries[1].1, json!({ "decisions": [{ "item_id": 1, "decision": "approved" }, { "item_id": 4, "decision": "rejected" }], "revision": 1, "status": "reviewed" }));
    assert_eq!(entries[3].1, json!({ "item_id": 2, "profile_item_ids": [f.dist, f.dist, f.rust], "revision": 1, "status": "reviewed" }));

    // 重新生成：版本 2、审阅层清空、回到 draft；旧版本号的写入 → 409
    assert_eq!(draft(s, f.project_id, f.job, f.rust, f.dist).await, id);
    let view = get(s, &format!("/api/suggestions/{id}")).await;
    assert_eq!((view["revision"].as_i64(), view["status"].as_str(), view["counts"]["pending"].as_u64(), view["counts"]["approved"].as_u64()), (Some(2), Some("draft"), Some(4), Some(0)));
    assert_eq!(view["items"][1]["edited_text"], Value::Null, "编辑文本随审阅层清空");
    let (status, out) = put(s, Method::PUT, &uri, &json!({ "revision": 1, "decisions": [{ "item_id": 1, "decision": "approved" }] })).await;
    assert_eq!((status, out["details"].clone()), (StatusCode::CONFLICT, json!({ "expected_revision": 1, "current_revision": 2 })));
}

#[tokio::test]
async fn no_current_project_is_404() {
    let st = spawn_server().await;
    for uri in ["/api/suggestions", "/api/jobs/1/suggestions", "/api/suggestions/1", "/api/tailored", "/api/tailored/1"] {
        let (status, body) = rest(&st.state, Method::GET, uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {body}");
    }
    for (method, uri) in [(Method::PUT, "/api/suggestions/1/decisions"), (Method::POST, "/api/suggestions/1/items/1/rebind"), (Method::PUT, "/api/tailored/1")] {
        let (status, body) = rest(&st.state, method, uri, Some(&json!({ "revision": 1, "decisions": [], "profile_item_ids": [], "content_blocks": [] }))).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: 先定方向再解析请求体：{body}");
    }
}
