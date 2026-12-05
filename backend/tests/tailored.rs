//! 定制简历 REST（PRD §3.7 F-07-04 / F-07-05；ARCH §9.2、§10.6）：简历经领域服务写入（生成入口是 MCP `save_tailored_resume`，
//! 见 `mcp_resumes.rs`）→ 列表 / 详情 / 文件落在 `<workspace>/tailored/` / 岗位关联 → 界面编辑保存（`PUT`：只改标题 → 新版本 +
//! 文件重写、未改动块沿用冻结证据）→ 参数错误 / 证据不足 / 版本冲突 → 方向隔离与审计。
//! 证据规则的细粒度用例在 `evidence` / `resumes::tailored` 的单元测试里。

mod common;

use axum::http::{Method, StatusCode};
use bossagent_backend::evidence::text_hash;
use bossagent_backend::resumes::suggestions::{self, parse_save_input as parse_draft};
use bossagent_backend::resumes::tailored::{self, parse_save_input};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::jobs::JobRepo;
use bossagent_backend::tasks::sidecar::{Brand, Hr, JobItem, LiveStatus};
use bossagent_backend::util::now_iso;
use common::mcp::{create_project_via_rest, rest, spawn_server, Server};
use serde_json::{json, Value};

const DESC: &str = "负责电商平台后端服务的设计与开发。岗位要求：熟悉 Rust 语言与 Tokio 异步运行时，有分布式系统设计经验，\
                    熟悉 MySQL 与 Redis，具备良好的沟通能力和团队协作精神，有高并发场景经验者优先。";
const QUOTE_RUST: &str = "熟悉 Rust 语言与 Tokio 异步运行时";
const QUOTE_HCPU: &str = "有高并发场景经验者优先";
const S1: &str = "五年 Rust 后端经验，主导电商系统重构";
const SKILL: &str = "熟悉分布式系统设计";
const INTENT: &str = "求职意向：Rust 后端工程师";
/// 四块（标题 / 文本 / 经历 / 技能）的渲染结果。
const RENDERED: &str = "## 张三\n\n求职意向：Rust 后端工程师\n\n- 五年 Rust 后端经验，主导电商系统重构\n\n- 熟悉分布式系统设计\n";
/// 界面改了标题块之后的渲染结果。
const RENAMED_RENDERED: &str = "## 张三（后端）\n\n求职意向：Rust 后端工程师\n\n- 五年 Rust 后端经验，主导电商系统重构\n\n- 熟悉分布式系统设计\n";

struct Fixture {
    st: Server,
    project_id: i64,
    other_id: i64,
    /// 本方向工作区（相对 `<HOME>`）；定制简历落在其 `tailored/` 下。
    workspace_dir: String,
    /// 本方向：有建议的岗位 / 没有建议的岗位。
    job: i64,
    bare_job: i64,
    /// 已确认的档案项（技能块绑定的那一个）。
    dist: i64,
    /// 已审阅的建议（S1 接受、S2 拒绝），版本 1。
    suggestion: i64,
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
    let job = bossagent_backend::jobs::normalize::normalize(&item, &Default::default(), None).unwrap();
    state.db.with_conn(move |c| JobRepo::upsert_batch(c, project_id, &[job], &now_iso())).await.unwrap();
    let boss_id = boss_id.to_owned();
    state.db.with_conn(move |c| JobRepo::get_by_boss_id(c, project_id, &boss_id)).await.unwrap().unwrap().id
}

/// 经 REST 新建一个手动来源的档案项，返回 id。
async fn new_item(state: &AppState, project_id: i64, label: &str) -> i64 {
    let (status, body) =
        rest(state, Method::POST, &format!("/api/profile/items?project_id={project_id}"), Some(&json!({ "kind": "skill", "label": label, "detail": { "note": "测试" }, "source": "manual" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"]["id"].as_i64().unwrap()
}

async fn setup() -> Fixture {
    let st = spawn_server().await;
    let s = &st.state;
    let backend = create_project_via_rest(s, "后端").await;
    let (project_id, workspace_dir) = (backend["id"].as_i64().unwrap(), backend["workspace_dir"].as_str().unwrap().to_owned());
    let other_id = create_project_via_rest(s, "前端").await["id"].as_i64().unwrap();
    let (rust, dist) = (new_item(s, project_id, "Rust").await, new_item(s, project_id, "分布式").await);
    let (status, body) = rest(s, Method::POST, &format!("/api/profile/items/confirm?project_id={project_id}"), Some(&json!({ "ids": [rust, dist] }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let job = seed_job(s, project_id, "j-1", "Rust 开发", "某公司").await;
    let bare_job = seed_job(s, project_id, "j-3", "后端架构师", "另一家公司").await;
    // 草案（S1 safe 绑定 Rust；S2 待确认）→ 经 REST 审阅：接受 S1、拒绝 S2 → reviewed
    let params = json!({
        "job_id": job,
        "jd_requirements": {
            "required": [{ "text": "熟悉 Rust 与 Tokio", "quote": QUOTE_RUST }],
            "preferred": [],
            "nice_to_have": [{ "text": "高并发经验", "quote": QUOTE_HCPU }]
        },
        "items": [
            { "action": "rewrite", "original": "负责后端接口开发", "suggestion": S1, "jd_quote": QUOTE_RUST, "profile_item_ids": [rust], "risk": "safe" },
            { "action": "add", "original": "", "suggestion": "有高并发秒杀系统的实战经验", "jd_quote": QUOTE_HCPU, "risk": "needs_confirmation" }
        ]
    });
    let suggestion = suggestions::save(s, project_id, &parse_draft(&params).unwrap()).await.unwrap().id;
    let (status, body) =
        rest(s, Method::PUT, &format!("/api/suggestions/{suggestion}/decisions"), Some(&json!({ "revision": 1, "decisions": [{ "item_id": 1, "decision": "approved" }, { "item_id": 2, "decision": "rejected" }] }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], "reviewed", "{body}");
    Fixture { st, project_id, other_id, workspace_dir, job, bare_job, dist, suggestion }
}

/// 四块内容：标题 / 文本 / 建议来源的经历（S1）/ 档案绑定的技能。
fn blocks(dist: i64, name: &str, skill: &str, exp: &str) -> Value {
    json!([
        { "block_id": "name", "kind": "heading", "text": name },
        { "block_id": "intent", "kind": "text", "text": INTENT },
        { "block_id": "exp", "kind": "experience", "text": exp, "suggestion_item_id": 1 },
        { "block_id": "skill", "kind": "skill", "text": skill, "profile_item_ids": [dist] }
    ])
}

/// 经领域服务生成一份四块的定制简历（首版），返回 `TailoredView` JSON。
async fn generate(f: &Fixture) -> Value {
    let params = json!({ "job_id": f.job, "suggestion_id": f.suggestion, "suggestion_revision": 1, "content_blocks": blocks(f.dist, "张三", SKILL, S1) });
    let view = tailored::save(&f.st.state, f.project_id, &parse_save_input(&params).unwrap()).await.unwrap();
    serde_json::to_value(&view).unwrap()
}

async fn get(state: &AppState, uri: &str) -> Value {
    let (status, body) = rest(state, Method::GET, uri, None).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body["data"].clone()
}

async fn put(state: &AppState, uri: &str, body: &Value) -> (StatusCode, Value) {
    rest(state, Method::PUT, uri, Some(body)).await
}

/// 某方向审计里的定制简历动作（按写入顺序）及其明细。
async fn audit(state: &AppState, project_id: i64) -> Vec<(String, Value)> {
    state
        .db
        .with_conn(move |c| {
            let mut stmt = c.prepare("SELECT action, detail_json FROM audit_log WHERE project_id = ?1 AND action LIKE 'tailored.%' ORDER BY id")?;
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
async fn tailored_rest_list_detail_edit_and_related() {
    let f = setup().await;
    let s = &f.st.state;

    // 生成前：列表与岗位关联为空
    assert_eq!(get(s, "/api/tailored").await, json!([]));
    assert_eq!(get(s, &format!("/api/jobs/{}/related", f.job)).await["resumes"], json!([]));

    let view = generate(&f).await;
    let id = view["id"].as_i64().unwrap();
    let file_name = format!("{id}-某公司-Rust 开发-resume.md");
    let file_path = format!("{}/tailored/{file_name}", f.workspace_dir);
    let file = f.st.dir.path().join(&file_path);
    let dir = f.st.dir.path().join(&f.workspace_dir).join("tailored");

    // 列表：摘要（不带内容块 / 正文 / 快照）；按岗位过滤；他方向为空；参数错误
    let list = get(s, "/api/tailored").await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let summary = &list[0];
    assert_eq!(
        (
            summary["id"].as_i64(),
            summary["project_id"].as_i64(),
            summary["job_id"].as_i64(),
            summary["job"]["title"].as_str(),
            summary["job"]["company"].as_str(),
            summary["suggestion_id"].as_i64(),
            summary["revision"].as_i64(),
            summary["block_count"].as_u64(),
            summary["file_name"].as_str(),
        ),
        (Some(id), Some(f.project_id), Some(f.job), Some("Rust 开发"), Some("某公司"), Some(f.suggestion), Some(1), Some(4), Some(file_name.as_str()))
    );
    for key in ["blocks", "content_md", "evidence_snapshot", "file_path"] {
        assert!(summary.get(key).is_none(), "摘要不带 {key}：{summary}");
    }
    assert_eq!(get(s, &format!("/api/tailored?job_id={}", f.job)).await, list);
    assert_eq!(get(s, &format!("/api/tailored?job_id={}", f.bare_job)).await, json!([]));
    assert_eq!(get(s, &format!("/api/tailored?project_id={}", f.other_id)).await, json!([]));
    for query in ["job_id=abc", "job_id=0"] {
        let (status, body) = rest(s, Method::GET, &format!("/api/tailored?{query}"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
    }
    let (status, body) = rest(s, Method::GET, "/api/tailored?project_id=999", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // 详情：与领域服务返回一致；块带来源引用 / 档案引用 / 内容哈希；正文 = 文件内容；文件落在 tailored/
    let detail = get(s, &format!("/api/tailored/{id}")).await;
    assert_eq!(detail, view);
    assert_eq!((detail["file_path"].as_str(), detail["content_md"].as_str()), (Some(file_path.as_str()), Some(RENDERED)));
    assert_eq!((detail["revision"].as_i64(), detail["suggestion_id"].as_i64(), detail["suggestion_revision"].as_i64()), (Some(1), Some(f.suggestion), Some(1)));
    let view_blocks = detail["blocks"].as_array().unwrap();
    assert_eq!(view_blocks.iter().map(|b| b["source_ref"].as_str()).collect::<Vec<_>>(), [None, None, Some("S1"), None]);
    assert_eq!((view_blocks[0]["content_hash"].as_str(), view_blocks[2]["content_hash"].as_str()), (Some(text_hash("张三").as_str()), Some(text_hash(S1).as_str())));
    assert_eq!((view_blocks[3]["profile_item_ids"].clone(), view_blocks[3]["profile_refs"].clone(), view_blocks[3]["suggestion_item_id"].clone()), (json!([f.dist]), json!([format!("[P-{}]", f.dist)]), Value::Null));
    assert_eq!(detail["evidence_snapshot"]["version"], 1);
    assert_eq!(detail["evidence_snapshot"]["blocks"].as_array().unwrap().len(), 4);
    assert_eq!(detail["evidence_snapshot"]["blocks"][3], json!({ "block_id": "skill", "profile_ids": [f.dist], "suggestion_item_id": null }));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), RENDERED);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "临时文件不残留");

    // 岗位关联：详情与 related 都带摘要；没有简历的岗位为空
    assert_eq!(get(s, &format!("/api/jobs/{}", f.job)).await["related"]["resumes"], list);
    assert_eq!(get(s, &format!("/api/jobs/{}/related", f.job)).await["resumes"], list);
    assert_eq!(get(s, &format!("/api/jobs/{}/related", f.bare_job)).await["resumes"], json!([]));

    // 界面编辑：只改标题 → 版本 2、同一路径的文件重写、所依据的建议版本不变；未改动的块沿用冻结证据
    let uri = format!("/api/tailored/{id}?project_id={}", f.project_id);
    let frozen = detail["evidence_snapshot"]["profile"].clone();
    let (status, body) = put(s, &uri, &json!({ "revision": 1, "content_blocks": blocks(f.dist, "张三（后端）", SKILL, S1) })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let updated = body["data"].clone();
    assert_eq!(
        (updated["revision"].as_i64(), updated["blocks"][0]["text"].as_str(), updated["blocks"][0]["content_hash"].as_str(), updated["file_path"].as_str(), updated["suggestion_revision"].as_i64()),
        (Some(2), Some("张三（后端）"), Some(text_hash("张三（后端）").as_str()), Some(file_path.as_str()), Some(1))
    );
    assert_eq!(updated["content_md"], RENAMED_RENDERED);
    assert_eq!(updated["evidence_snapshot"]["profile"], frozen);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), updated["content_md"].as_str().unwrap());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    assert_eq!(get(s, &format!("/api/tailored/{id}")).await, updated);
    assert_eq!(get(s, &format!("/api/jobs/{}/related", f.job)).await["resumes"][0]["revision"], 2);

    // 参数格式：缺 / 非法 revision、缺 content_blocks、块缺 block_id / block_id 非法 → 400，不写入
    for (body, field) in [
        (json!({ "content_blocks": blocks(f.dist, "张三", SKILL, S1) }), Some("revision")),
        (json!({ "revision": "x", "content_blocks": [] }), Some("revision")),
        (json!({ "revision": 0, "content_blocks": [] }), Some("revision")),
        (json!({ "revision": 2 }), Some("content_blocks")),
        (json!({ "revision": 2, "content_blocks": "x" }), Some("content_blocks")),
        (json!({ "revision": 2, "content_blocks": [{ "kind": "heading", "text": "标题" }] }), None),
        (json!({ "revision": 2, "content_blocks": [{ "block_id": "坏 id", "kind": "heading", "text": "标题" }] }), Some("content_blocks[0].block_id")),
    ] {
        let (status, out) = put(s, &uri, &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {out}");
        if let Some(field) = field {
            assert_eq!(out["details"]["field"], field, "{body}: {out}");
        } else {
            assert!(out["message"].as_str().unwrap().contains("block_id"), "{out}");
        }
    }
    assert_eq!(get(s, &format!("/api/tailored/{id}")).await, updated, "格式错误不写入");

    // 证据：改动的事实型块去掉绑定 → 422 EVIDENCE_MISSING；改动来源块的文本 → 422 EVIDENCE_STALE；不写入
    let mut unbound = blocks(f.dist, "张三（后端）", "熟悉分布式系统与 Kafka", S1);
    unbound[3].as_object_mut().unwrap().remove("profile_item_ids");
    let (status, out) = put(s, &uri, &json!({ "revision": 2, "content_blocks": unbound })).await;
    assert_eq!((status, out["code"].as_str(), out["details"]["block_id"].as_str(), out["details"]["reason"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("EVIDENCE_MISSING"), Some("skill"), Some("no_binding")));
    let (status, out) = put(s, &uri, &json!({ "revision": 2, "content_blocks": blocks(f.dist, "张三（后端）", SKILL, "六年 Rust 后端经验") })).await;
    assert_eq!((status, out["code"].as_str(), out["details"]["block_id"].as_str(), out["details"]["reason"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("EVIDENCE_STALE"), Some("exp"), Some("text_hash")));
    assert_eq!(get(s, &format!("/api/tailored/{id}")).await, updated, "被拒的保存不写入");

    // 版本不符 → 409
    let (status, out) = put(s, &uri, &json!({ "revision": 1, "content_blocks": blocks(f.dist, "张三", SKILL, S1) })).await;
    assert_eq!((status, out["code"].as_str(), out["details"].clone()), (StatusCode::CONFLICT, Some("REV_CONFLICT"), json!({ "expected_revision": 1, "current_revision": 2 })));

    // 绑定的档案项此后被拒绝：未改动的技能块仍可保存（证据已冻结）；改动它 → 422 EVIDENCE_NOT_CONFIRMED
    let (status, body) = rest(s, Method::POST, &format!("/api/profile/items/reject?project_id={}", f.project_id), Some(&json!({ "ids": [f.dist] }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = put(s, &uri, &json!({ "revision": 2, "content_blocks": blocks(f.dist, "张三（后端）·上海", SKILL, S1) })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["revision"].as_i64(), body["data"]["evidence_snapshot"]["profile"].clone()), (Some(3), frozen));
    let (status, out) = put(s, &uri, &json!({ "revision": 3, "content_blocks": blocks(f.dist, "张三（后端）·上海", "熟悉分布式系统与 Kafka", S1) })).await;
    assert_eq!(
        (status, out["code"].as_str(), out["details"]["block_id"].as_str(), out["details"]["profile_item_ids"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("EVIDENCE_NOT_CONFIRMED"), Some("skill"), json!([f.dist]))
    );

    // 方向隔离：他方向读 / 写均 404；不存在 → 404；路径 id 非法 → 400
    let (status, body) = rest(s, Method::GET, &format!("/api/tailored/{id}?project_id={}", f.other_id), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, _) = put(s, &format!("/api/tailored/{id}?project_id={}", f.other_id), &json!({ "revision": 3, "content_blocks": blocks(f.dist, "张三", SKILL, S1) })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = rest(s, Method::GET, "/api/tailored/99999", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for uri in ["/api/tailored/0", "/api/tailored/abc"] {
        let (status, _) = rest(s, Method::GET, uri, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
    }

    // 审计：生成 → 界面保存 ×2（只记成功写入；明细含岗位 / 版本 / 块数 / 文件名）
    let entries = audit(s, f.project_id).await;
    let actions: Vec<&str> = entries.iter().map(|(a, _)| a.as_str()).collect();
    assert_eq!(actions, ["tailored.save", "tailored.update", "tailored.update"]);
    assert_eq!(entries[0].1, json!({ "job_id": f.job, "suggestion_id": f.suggestion, "suggestion_revision": 1, "revision": 1, "created": true, "blocks": 4, "source_blocks": 1, "file_name": file_name }));
    assert_eq!(entries[1].1, json!({ "job_id": f.job, "revision": 2, "blocks": 4, "file_name": file_name }));
    assert_eq!(entries[2].1["revision"], 3);
    assert!(audit(s, f.other_id).await.is_empty(), "审计按方向记录");
}
