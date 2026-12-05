//! MCP 建议草案与定制简历工具（PRD §3.7 F-07-01 / F-07-04、§4.2；ARCH §7.8、§8.5、§9.4、§10.6、§14.3「建议审阅闭环」）：
//! rmcp 客户端连真实 `/mcp`。
//!
//! 覆盖：`save_resume_suggestions` 两阶段闭环（规范化参数即票据参数 → 预览逐条列出 → 未批准重放 409 → UI 批准 → 参数不符
//! MISMATCH → 同参重放落库且与 REST 详情一致 → 再次重放 410；非法输入在预览阶段即 4xx、不签发票据；同岗位票据取代；重新生成的警告）；
//! 界面经 REST 审阅后 `get_resume_suggestions` 反映最新决定（按 id / 按岗位）；`save_tailored_resume` 两阶段闭环（逐块预览；证据不足 /
//! 未审阅 / 版本不符在预览阶段拒绝；缺 `expected_revision` 不覆盖；覆盖与无建议来源的警告；成功落盘到 `tailored/`）；
//! `list_tailored_resumes` / `get_tailored_resume` 与 REST 同形；方向隔离与外部只读 token 的作用域；审计；
//! rmcp 参数校验失败是纯文本结果（无 structuredContent）。证据规则的细粒度用例在 `evidence` / `resumes::*` 的单元测试里。

mod common;

use axum::http::{Method, StatusCode};
use bossagent_backend::mcp::{McpScope, ScopeKind};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::jobs::JobRepo;
use bossagent_backend::tasks::sidecar::{Brand, Hr, JobItem, LiveStatus};
use bossagent_backend::util::now_iso;
use common::mcp::{
    Client, Server, call, connect, create_project_via_rest, next_event, pi_token, replay_args, rest, spawn_server,
};
use common::wait_pi_crashed;
use rmcp::model::{CallToolRequestParams, ContentBlock};
use serde_json::{Value, json};

const DESC: &str = "负责电商平台后端服务的设计与开发。岗位要求：熟悉 Rust 语言与 Tokio 异步运行时，有分布式系统设计经验，\
                    熟悉 MySQL 与 Redis，具备良好的沟通能力和团队协作精神，能够独立承担模块开发与线上问题排查，有高并发场景经验者优先。";
const QUOTE_RUST: &str = "熟悉 Rust 语言与 Tokio 异步运行时";
const QUOTE_DIST: &str = "有分布式系统设计经验";
const QUOTE_HCPU: &str = "有高并发场景经验者优先";
const QUOTE_COMM: &str = "具备良好的沟通能力和团队协作精神";
const S1: &str = "五年 Rust 后端经验，主导电商系统重构";
const S2: &str = "设计过日订单百万级的分布式交易链路";
const SKILL: &str = "熟悉分布式系统设计";
const INTENT: &str = "求职意向：Rust 后端工程师";

struct Fixture {
    st: Server,
    project_id: i64,
    other_id: i64,
    /// 本方向工作区（相对 `<HOME>`）；定制简历落在其 `tailored/` 下。
    workspace_dir: String,
    /// 本方向：主岗位 / 没有建议的岗位；他方向的岗位。
    job: i64,
    bare_job: i64,
    other_job: i64,
    /// 已确认的档案项 ×2、未确认的档案项 ×1。
    rust: i64,
    dist: i64,
    mq: i64,
    /// 本方向与他方向的 Pi token 客户端。
    client: Client,
    other_client: Client,
}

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
    wait_pi_crashed(s).await;
    let (rust, dist, mq) = (new_item(s, project_id, "Rust").await, new_item(s, project_id, "分布式").await, new_item(s, project_id, "消息队列").await);
    let (status, body) = rest(s, Method::POST, &format!("/api/profile/items/confirm?project_id={project_id}"), Some(&json!({ "ids": [rust, dist] }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let job = seed_job(s, project_id, "j-1", "Rust 开发", "某公司").await;
    let bare_job = seed_job(s, project_id, "j-3", "后端架构师", "另一家公司").await;
    let other_job = seed_job(s, other_id, "j-2", "前端开发", "某公司").await;
    let client = connect(st.port, &pi_token(s, project_id)).await.unwrap();
    let other_client = connect(st.port, &pi_token(s, other_id)).await.unwrap();
    Fixture { st, project_id, other_id, workspace_dir, job, bare_job, other_job, rust, dist, mq, client, other_client }
}

/// 四条建议的草案参数（S1 / S2 各绑定已确认档案项，S3 待确认，S4 avoid）；S1 故意带空白与大写枚举，检验规范化。
fn draft_args(job: i64, rust: i64, dist: i64) -> Value {
    json!({
        "job_id": job,
        "jd_requirements": {
            "required": [{ "text": "熟悉 Rust 与 Tokio", "quote": QUOTE_RUST }],
            "preferred": [{ "text": "分布式系统经验", "quote": QUOTE_DIST }],
            "nice_to_have": []
        },
        "items": [
            { "action": " Rewrite ", "original": "负责后端接口开发", "suggestion": format!(" {S1} "), "jd_quote": QUOTE_RUST, "profile_item_ids": [dist, rust], "risk": " SAFE " },
            { "action": "emphasize", "original": "参与过交易系统", "suggestion": S2, "jd_quote": QUOTE_DIST, "profile_item_ids": [dist], "risk": "safe" },
            { "action": "add", "suggestion": "有高并发秒杀系统的实战经验", "jd_quote": QUOTE_HCPU, "risk": "needs_confirmation" },
            { "action": "add", "suggestion": "可以接受长期出差驻场", "jd_quote": QUOTE_COMM, "risk": "avoid" }
        ]
    })
}

/// 四块内容：标题 / 文本 / 建议来源的经历（S1）/ 档案绑定的技能；`kind` 故意大写，检验规范化。
fn blocks(dist: i64, exp: &str, skill: &str) -> Value {
    json!([
        { "block_id": "name", "kind": "heading", "text": "张三" },
        { "block_id": "intro", "kind": "text", "text": INTENT },
        { "block_id": "exp", "kind": "experience", "text": exp, "suggestion_item_id": 1 },
        { "block_id": "skill", "kind": "Skill", "text": skill, "profile_item_ids": [dist] }
    ])
}

fn tailored_args(job: i64, suggestion: i64, revision: i32, blocks: Value) -> Value {
    json!({ "job_id": job, "suggestion_id": suggestion, "suggestion_revision": revision, "content_blocks": blocks })
}

async fn approve(st: &AppState, id: &str) {
    let (status, body) = rest(st, Method::POST, &format!("/api/confirmations/{id}/approve"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// 调用并断言返回给定错误码的信封，返回信封供进一步断言 `details`。
async fn expect_code(client: &Client, name: &str, args: Value, code: &str) -> Value {
    let (is_error, env, _) = call(client, name, args.clone()).await;
    assert_eq!(is_error, Some(true), "{name} {args}: {env}");
    assert_eq!(env["code"], json!(code), "{name} {args}: {env}");
    env
}

/// 走完整的两阶段流程（预览 → UI 批准 → 同参重放），返回落库后的 `data`。
async fn confirmed(client: &Client, st: &AppState, name: &str, args: Value) -> Value {
    let (_, env, _) = call(client, name, args).await;
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"), "{env}");
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    approve(st, &id).await;
    let (is_error, env, _) = call(client, name, replay_args(&env["preview"]["params"], &id)).await;
    assert_eq!(is_error, Some(false), "{env}");
    env["data"].clone()
}

async fn get(state: &AppState, uri: &str) -> Value {
    let (status, body) = rest(state, Method::GET, uri, None).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body["data"].clone()
}

#[tokio::test]
async fn save_resume_suggestions_two_phase_flow_and_reads_reflect_rest_review() {
    let f = setup().await;
    let st = &f.st.state;
    let (pid, job, bare_job, other_job) = (f.project_id, f.job, f.bare_job, f.other_job);
    let (rust, dist, mq) = (f.rust, f.dist, f.mq);
    let c = &f.client;
    let mut events = st.bus.subscribe();

    // rmcp 参数校验失败：纯文本结果（缺必填、类型不符、嵌套结构不符）
    let base = json!({ "job_id": job, "items": [{ "action": "add", "suggestion": "x", "risk": "needs_confirmation" }] });
    for bad in [
        json!({}),
        json!({ "job_id": "1", "items": [] }),
        json!({ "job_id": 1, "items": "x" }),
        json!({ "job_id": 1, "items": [{ "action": "rewrite", "suggestion": "x" }] }),
        json!({ "job_id": 1, "items": [{ "action": "rewrite", "suggestion": "x", "risk": "safe", "profile_item_ids": ["1"] }] }),
        json!({ "job_id": 1, "items": [], "jd_requirements": "x" }),
        json!({ "job_id": 1, "items": [], "jd_requirements": { "required": [{ "quote": "q" }] } }),
        json!({ "job_id": 1, "items": [], "jd_requirements": { "required": [{ "text": "q", "quote": 1 }] } }),
    ] {
        assert_param_error(c, "save_resume_suggestions", Some(bad)).await;
    }

    // 工具级参数错误：非正的 id（服务端解析）
    let env = expect_code(c, "save_resume_suggestions", json!({ "job_id": 0, "items": [] }), "VALIDATION").await;
    assert_eq!(env["message"], json!("job_id 必须是正整数"));
    let mut bad = base.clone();
    bad["items"][0]["risk"] = json!("safe");
    bad["items"][0]["profile_item_ids"] = json!([0]);
    let env = expect_code(c, "save_resume_suggestions", bad, "VALIDATION").await;
    assert_eq!((env["message"].clone(), env["details"].clone()), (json!("profile_item_ids 必须是正整数"), json!({ "field": "profile_item_ids", "reason": "invalid" })));

    // 预览阶段的拒绝：非法输入不出票
    let mut bad = draft_args(job, rust, dist);
    bad["items"][1]["jd_quote"] = json!("JD 里没有这句话");
    let env = expect_code(c, "save_resume_suggestions", bad, "VALIDATION").await;
    assert_eq!((env["details"]["field"].clone(), env["details"]["reason"].clone()), (json!("items[1].jd_quote"), json!("not_in_jd")));
    let mut bad = draft_args(job, rust, dist);
    bad["items"][0]["profile_item_ids"] = json!([mq]);
    expect_code(c, "save_resume_suggestions", bad, "EVIDENCE_NOT_CONFIRMED").await;
    let mut bad = draft_args(job, rust, dist);
    bad["items"][0]["profile_item_ids"] = json!([]);
    expect_code(c, "save_resume_suggestions", bad, "EVIDENCE_MISSING").await;
    let mut bad = draft_args(job, rust, dist);
    bad["items"][2]["action"] = json!("needs_confirmation");
    bad["items"][2]["risk"] = json!("safe");
    let env = expect_code(c, "save_resume_suggestions", bad, "VALIDATION").await;
    assert_eq!((env["details"]["field"].clone(), env["details"]["reason"].clone()), (json!("items[2].risk"), json!("safe_without_evidence")));
    let env = expect_code(c, "save_resume_suggestions", draft_args(other_job, rust, dist), "NOT_FOUND").await;
    assert_eq!(env["message"], json!("岗位不存在"));
    expect_code(c, "save_resume_suggestions", draft_args(999, rust, dist), "NOT_FOUND").await;
    let mut empty = base.clone();
    empty["items"] = json!([]);
    let env = expect_code(c, "save_resume_suggestions", empty, "VALIDATION").await;
    assert_eq!((env["details"]["field"].clone(), env["details"]["reason"].clone()), (json!("items"), json!("empty")));
    assert!(st.confirm.list_open(Some(pid)).is_empty());

    // 预览契约：规范化参数即票据参数，逐条列出建议
    let args = draft_args(job, rust, dist);
    let (_, first, _) = call(c, "save_resume_suggestions", args.clone()).await;
    let first_id = first["confirmationId"].as_str().unwrap().to_owned();
    let (is_error, env, text) = call(c, "save_resume_suggestions", args.clone()).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env, text);
    assert_eq!(env["ok"], json!(false));
    assert_eq!(env["requiresConfirmation"], json!(true));
    assert_eq!(env["code"], json!("CONFIRMATION_REQUIRED"));
    assert!(env["nextStep"].as_str().unwrap().contains("不得自行批准"));
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    uuid::Uuid::parse_str(&id).unwrap();
    let preview = &env["preview"];
    assert_eq!(preview["action"], json!("save_resume_suggestions"));
    assert_eq!(preview["title"], json!("保存建议草案 × 4"));
    assert_eq!(preview["target"], json!({ "project_id": pid, "name": "后端", "job_id": job, "title": "Rust 开发", "company": "某公司", "salary_text": "15-25K" }));
    let params = &preview["params"];
    assert_eq!(
        params,
        &json!({
            "job_id": job,
            "jd_requirements": {
                "required": [{ "text": "熟悉 Rust 与 Tokio", "quote": QUOTE_RUST }],
                "preferred": [{ "text": "分布式系统经验", "quote": QUOTE_DIST }],
                "nice_to_have": []
            },
            "items": [
                { "action": "rewrite", "original": "负责后端接口开发", "suggestion": S1, "jd_quote": QUOTE_RUST, "profile_item_ids": [rust, dist], "risk": "safe" },
                { "action": "emphasize", "original": "参与过交易系统", "suggestion": S2, "jd_quote": QUOTE_DIST, "profile_item_ids": [dist], "risk": "safe" },
                { "action": "add", "original": "", "suggestion": "有高并发秒杀系统的实战经验", "jd_quote": QUOTE_HCPU, "profile_item_ids": [], "risk": "needs_confirmation" },
                { "action": "add", "original": "", "suggestion": "可以接受长期出差驻场", "jd_quote": QUOTE_COMM, "profile_item_ids": [], "risk": "avoid" }
            ]
        })
    );
    assert_eq!(
        preview["impact"],
        json!(format!(
            "岗位「Rust 开发 · 某公司」保存建议草案：4 条（安全 2 / 待确认 1 / 应避免 1），JD 拆解：硬性 1 / 优先 1 / 加分 0。这一步只保存草案，不生成或改动任何简历文件。"
        ))
    );
    assert_eq!(preview["warnings"], json!([]));
    let items = preview["items"].as_array().unwrap();
    assert_eq!(
        items[0],
        json!({
            "ref": "S1",
            "action": "rewrite",
            "action_label": "改写",
            "risk": "safe",
            "risk_label": "安全",
            "suggestion": S1,
            "jd_quote": QUOTE_RUST,
            "profile_refs": [format!("[P-{rust}]"), format!("[P-{dist}]")]
        })
    );
    assert_eq!((items[1]["action_label"].clone(), items[1]["risk_label"].clone(), items[1]["profile_refs"].clone()), (json!("强调"), json!("安全"), json!([format!("[P-{dist}]")])));
    assert_eq!((items[2]["ref"].clone(), items[2]["action_label"].clone(), items[2]["risk_label"].clone(), items[2]["profile_refs"].clone()), (json!("S3"), json!("补充"), json!("待确认"), json!([])));
    assert_eq!((items[3]["ref"].clone(), items[3]["risk"].clone(), items[3]["risk_label"].clone()), (json!("S4"), json!("avoid"), json!("应避免")));
    assert_eq!(st.confirm.list_open(Some(pid)).len(), 1, "同岗位的第二个预览取代第一个");
    assert_eq!(next_event(&mut events, "confirmation.created").payload["id"], json!(first_id));
    let created = next_event(&mut events, "confirmation.created");
    assert_eq!((created.project_id, created.payload["id"].clone()), (Some(pid), json!(id)));
    assert_eq!(created.payload["preview"]["title"], json!("保存建议草案 × 4"));

    // 尚未写入
    let (is_error, env, _) = call(c, "get_resume_suggestions", json!({ "job_id": job })).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), Value::Null));
    assert_eq!(get(st, &format!("/api/suggestions?project_id={pid}")).await, json!([]));

    // 旧票据已被取代 → 410；pending 重放 → 409
    let env = expect_code(c, "save_resume_suggestions", replay_args(params, &first_id), "CONFIRMATION_GONE").await;
    assert_eq!(env["details"]["reason"], json!("superseded"));
    expect_code(c, "save_resume_suggestions", replay_args(params, &id), "CONFIRMATION_NOT_APPROVED").await;

    // UI 批准 → resolved 事件；参数不符 → MISMATCH；同参重放 → 落库
    // （先取走被取代票据的 resolved 事件）
    let superseded = next_event(&mut events, "confirmation.resolved");
    assert_eq!((superseded.payload["id"].clone(), superseded.payload["status"].clone()), (json!(first_id), json!("rejected")));
    approve(st, &id).await;
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["status"], json!("approved"));
    let mut changed = replay_args(params, &id);
    changed["items"][0]["suggestion"] = json!("改过的建议");
    expect_code(c, "save_resume_suggestions", changed, "CONFIRMATION_MISMATCH").await;
    let (is_error, env, _) = call(c, "save_resume_suggestions", replay_args(params, &id)).await;
    assert_eq!(is_error, Some(false), "{env}");
    let suggestion_id = env["data"]["id"].as_i64().unwrap();
    assert_eq!((env["data"]["revision"].clone(), env["data"]["status"].clone(), env["data"]["job"]["id"].clone()), (json!(1), json!("draft"), json!(job)));
    assert_eq!(env["data"]["items"][0]["profile_refs"], json!([format!("[P-{rust}]"), format!("[P-{dist}]")]));
    assert_eq!(env["data"]["counts"], json!({ "total": 4, "approved": 0, "rejected": 0, "pending": 4, "safe": 2, "needs_confirmation": 1, "avoid": 1 }));
    let rest_view = get(st, &format!("/api/suggestions/{suggestion_id}?project_id={pid}")).await;
    assert_eq!(env["data"], rest_view, "与 REST 详情同形");
    assert_eq!(next_event(&mut events, "confirmation.resolved").payload["status"], json!("consumed"));

    // 一次性消费：再次重放 → 410；非法 confirmation_id → 410（都不签发票据）
    expect_code(c, "save_resume_suggestions", replay_args(params, &id), "CONFIRMATION_GONE").await;
    let mut bogus = base.clone();
    bogus["confirmation_id"] = json!("abc");
    expect_code(c, "save_resume_suggestions", bogus, "CONFIRMATION_GONE").await;
    assert!(st.confirm.list_open(Some(pid)).is_empty());

    // 读工具：按 id / 按岗位与 REST 一致；二选一；他方向 / 不存在 → 404；没有草案 → null
    let (is_error, env, _) = call(c, "get_resume_suggestions", json!({ "suggestion_id": suggestion_id })).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), rest_view));
    let (is_error, env, _) = call(c, "get_resume_suggestions", json!({ "job_id": job })).await;
    assert_eq!((is_error, env["data"]["id"].clone()), (Some(false), json!(suggestion_id)));
    expect_code(c, "get_resume_suggestions", json!({ "suggestion_id": suggestion_id, "job_id": job }), "VALIDATION").await;
    expect_code(c, "get_resume_suggestions", json!({}), "VALIDATION").await;
    let env = expect_code(c, "get_resume_suggestions", json!({ "suggestion_id": 0 }), "VALIDATION").await;
    assert_eq!(env["details"]["field"], json!("suggestion_id"));
    expect_code(c, "get_resume_suggestions", json!({ "job_id": 0 }), "VALIDATION").await;
    let env = expect_code(c, "get_resume_suggestions", json!({ "suggestion_id": 999 }), "NOT_FOUND").await;
    assert_eq!(env["message"], json!("建议不存在"));
    expect_code(c, "get_resume_suggestions", json!({ "job_id": other_job }), "NOT_FOUND").await;
    let (is_error, env, _) = call(c, "get_resume_suggestions", json!({ "job_id": bare_job })).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), Value::Null));
    expect_code(c, "get_resume_suggestions", json!({ "project_id": pid, "job_id": job }), "VALIDATION").await;

    // 界面审阅（REST）后，Agent 重读拿到最新决定（ARCH §14.3「建议审阅闭环」）
    let (status, body) = rest(
        st,
        Method::PUT,
        &format!("/api/suggestions/{suggestion_id}/decisions?project_id={pid}"),
        Some(&json!({ "revision": 1, "decisions": [{ "item_id": 1, "decision": "approved" }, { "item_id": 4, "decision": "rejected" }] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (is_error, env, _) = call(c, "get_resume_suggestions", json!({ "suggestion_id": suggestion_id })).await;
    assert_eq!(is_error, Some(false));
    assert_eq!((env["data"]["status"].clone(), env["data"]["counts"]["approved"].clone(), env["data"]["counts"]["rejected"].clone()), (json!("reviewed"), json!(1), json!(1)));
    assert_eq!((env["data"]["items"][0]["decision"].clone(), env["data"]["items"][1]["decision"].clone(), env["data"]["items"][3]["decision"].clone()), (json!("approved"), json!("pending"), json!("rejected")));
    assert_eq!((env["data"]["items"][0]["approvable"].clone(), env["data"]["items"][0]["effective_text"].clone()), (json!(true), json!(S1)));

    // 重新生成：预览提示将丢弃审阅决定 → 批准 → 第 2 版、决定清空、回到 draft
    let (is_error, env, _) = call(c, "save_resume_suggestions", args).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_REQUIRED")));
    assert_eq!(env["preview"]["title"], json!("重新生成建议草案 × 4"));
    assert!(env["preview"]["impact"].as_str().unwrap().starts_with("岗位「Rust 开发 · 某公司」重新生成建议草案：4 条"));
    assert_eq!(
        env["preview"]["warnings"],
        json!(["岗位已有第 1 版建议，保存后变为第 2 版（条目编号重新分配）", "将丢弃 2 条已做的审阅决定，需要用户重新审阅"])
    );
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    approve(st, &id).await;
    let (is_error, env, _) = call(c, "save_resume_suggestions", replay_args(&env["preview"]["params"], &id)).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!((env["data"]["id"].as_i64(), env["data"]["revision"].clone(), env["data"]["status"].clone(), env["data"]["counts"]["approved"].clone()), (Some(suggestion_id), json!(2), json!("draft"), json!(0)));

    // 审计：草案落库与票据消费
    let rows = st.audit.list(Some(pid), 50).await.unwrap();
    for action in ["suggestion.save", "confirmation.issue", "confirmation.approve", "confirmation.consume"] {
        assert!(rows.iter().any(|r| r.action == action), "missing audit {action}");
    }
    assert_eq!(rows.iter().filter(|r| r.action == "suggestion.save").count(), 2);
    assert_eq!(rows.iter().filter(|r| r.action == "confirmation.consume").count(), 2);
    assert_eq!(get(st, &format!("/api/suggestions?project_id={pid}")).await.as_array().unwrap().len(), 1, "每个岗位一份");

    // 方向隔离：他方向 token 读不到、写不进本方向的岗位
    let o = &f.other_client;
    expect_code(o, "get_resume_suggestions", json!({ "suggestion_id": suggestion_id }), "NOT_FOUND").await;
    expect_code(o, "get_resume_suggestions", json!({ "job_id": job }), "NOT_FOUND").await;
    let (is_error, env, _) = call(o, "get_resume_suggestions", json!({ "job_id": other_job })).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), Value::Null));
    let env = expect_code(o, "save_resume_suggestions", draft_args(job, rust, dist), "NOT_FOUND").await;
    assert_eq!(env["message"], json!("岗位不存在"));
    assert_eq!(get(st, &format!("/api/suggestions?project_id={}", f.other_id)).await, json!([]));

    // 外部只读 token：读须显式 project_id；写 → FORBIDDEN
    st.agent_tokens.insert("ext-secret", McpScope { project_id: None, kind: ScopeKind::External });
    let ext = connect(f.st.port, "ext-secret").await.expect("external client");
    expect_code(&ext, "get_resume_suggestions", json!({ "job_id": job }), "VALIDATION").await;
    let (is_error, env, _) = call(&ext, "get_resume_suggestions", json!({ "project_id": pid, "job_id": job })).await;
    assert_eq!((is_error, env["data"]["id"].clone()), (Some(false), json!(suggestion_id)));
    let (is_error, env, _) = call(&ext, "get_resume_suggestions", json!({ "project_id": pid, "suggestion_id": suggestion_id })).await;
    assert_eq!((is_error, env["data"]["revision"].clone()), (Some(false), json!(2)));
    expect_code(&ext, "get_resume_suggestions", json!({ "project_id": 999, "job_id": job }), "NOT_FOUND").await;
    expect_code(&ext, "save_resume_suggestions", draft_args(job, rust, dist), "FORBIDDEN").await;
    assert!(st.confirm.list_open(Some(pid)).is_empty());
}

#[tokio::test]
async fn save_tailored_resume_two_phase_flow_and_reads_round_trip() {
    let f = setup().await;
    let st = &f.st.state;
    let (pid, job, bare_job, other_job) = (f.project_id, f.job, f.bare_job, f.other_job);
    let (rust, dist, mq) = (f.rust, f.dist, f.mq);
    let c = &f.client;

    // 建议草案经 MCP 落库 → 界面审阅（接受 S1、拒绝 S4；S2 未决定、S3 待确认）；bare_job 的草案不审阅
    let draft = confirmed(c, st, "save_resume_suggestions", draft_args(job, rust, dist)).await;
    let suggestion = draft["id"].as_i64().unwrap();
    let (status, body) = rest(
        st,
        Method::PUT,
        &format!("/api/suggestions/{suggestion}/decisions?project_id={pid}"),
        Some(&json!({ "revision": 1, "decisions": [{ "item_id": 1, "decision": "approved" }, { "item_id": 4, "decision": "rejected" }] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], json!("reviewed"));
    let bare = confirmed(c, st, "save_resume_suggestions", json!({ "job_id": bare_job, "items": [{ "action": "add", "suggestion": "熟悉 Kubernetes 与云原生部署", "risk": "needs_confirmation" }] })).await;
    let bare_suggestion = bare["id"].as_i64().unwrap();
    let mut events = st.bus.subscribe();

    // rmcp 参数校验失败：纯文本结果
    let valid = tailored_args(job, suggestion, 1, blocks(dist, S1, SKILL));
    for bad in [
        json!({}),
        json!({ "job_id": "1", "suggestion_id": 1, "suggestion_revision": 1, "content_blocks": [] }),
        json!({ "job_id": 1, "suggestion_id": 1, "suggestion_revision": 1, "content_blocks": "x" }),
        json!({ "job_id": 1, "suggestion_id": 1, "suggestion_revision": 1, "content_blocks": [{ "block_id": "a", "kind": "text" }] }),
        json!({ "job_id": 1, "suggestion_id": 1, "suggestion_revision": 1, "content_blocks": [{ "block_id": "a", "kind": "text", "text": "x", "profile_item_ids": ["1"] }] }),
        json!({ "job_id": 1, "suggestion_id": 1, "suggestion_revision": 1, "content_blocks": [{ "block_id": "a", "kind": "text", "text": "x", "suggestion_item_id": "1" }] }),
        json!({ "job_id": 1, "suggestion_id": 1, "suggestion_revision": 1, "content_blocks": [], "expected_revision": "1" }),
    ] {
        assert_param_error(c, "save_tailored_resume", Some(bad)).await;
    }

    // 工具级参数错误：非正的 id / 版本号（服务端解析）
    for (key, message) in [("job_id", "job_id 必须是正整数"), ("suggestion_id", "suggestion_id 必须是正整数"), ("suggestion_revision", "suggestion_revision 必须是正整数"), ("expected_revision", "expected_revision 必须是正整数")] {
        let mut bad = valid.clone();
        bad[key] = json!(0);
        let env = expect_code(c, "save_tailored_resume", bad, "VALIDATION").await;
        assert_eq!((env["message"].clone(), env["details"]["field"].clone()), (json!(message), json!(key)));
    }
    let mut bad = valid.clone();
    bad["content_blocks"][3]["profile_item_ids"] = json!([-1]);
    expect_code(c, "save_tailored_resume", bad, "VALIDATION").await;

    // 预览阶段的拒绝：岗位 / 建议 / 版本 / 审阅 / expected_revision / 证据，均不出票
    let env = expect_code(c, "save_tailored_resume", tailored_args(other_job, suggestion, 1, blocks(dist, S1, SKILL)), "NOT_FOUND").await;
    assert_eq!(env["message"], json!("岗位不存在"));
    expect_code(c, "save_tailored_resume", tailored_args(999, suggestion, 1, blocks(dist, S1, SKILL)), "NOT_FOUND").await;
    let env = expect_code(c, "save_tailored_resume", tailored_args(job, 999, 1, blocks(dist, S1, SKILL)), "NOT_FOUND").await;
    assert_eq!(env["message"], json!("建议不存在"));
    let mut bare_blocks = blocks(dist, S1, SKILL);
    bare_blocks.as_array_mut().unwrap().truncate(2);
    let env = expect_code(c, "save_tailored_resume", tailored_args(job, bare_suggestion, 1, bare_blocks.clone()), "VALIDATION").await;
    assert_eq!(env["details"]["reason"], json!("job_mismatch"));
    let env = expect_code(c, "save_tailored_resume", tailored_args(bare_job, bare_suggestion, 1, bare_blocks), "EVIDENCE_NOT_CONFIRMED").await;
    assert_eq!((env["details"]["suggestion_id"].clone(), env["details"]["reason"].clone()), (json!(bare_suggestion), json!("not_reviewed")));
    let env = expect_code(c, "save_tailored_resume", tailored_args(job, suggestion, 2, blocks(dist, S1, SKILL)), "EVIDENCE_STALE").await;
    assert_eq!((env["details"]["reason"].clone(), env["details"]["current_revision"].clone()), (json!("revision"), json!(1)));
    let mut with_expected = valid.clone();
    with_expected["expected_revision"] = json!(1);
    let env = expect_code(c, "save_tailored_resume", with_expected, "VALIDATION").await;
    assert_eq!((env["details"]["field"].clone(), env["details"]["reason"].clone()), (json!("expected_revision"), json!("not_found")));
    // 建议来源块：未接受（pending / rejected / needs_confirmation）→ 422；未知条目 → 422；文本改动 → 422 stale
    for (item_id, block) in [(2, "exp"), (3, "exp"), (4, "exp"), (9, "exp")] {
        let mut bad = blocks(dist, S1, SKILL);
        bad[2]["suggestion_item_id"] = json!(item_id);
        let expected_code = if item_id == 9 { "EVIDENCE_MISSING" } else { "EVIDENCE_NOT_CONFIRMED" };
        let env = expect_code(c, "save_tailored_resume", tailored_args(job, suggestion, 1, bad), expected_code).await;
        assert_eq!((env["details"]["block_id"].clone(), env["details"]["suggestion_item_id"].clone()), (json!(block), json!(item_id)));
    }
    let env = expect_code(c, "save_tailored_resume", tailored_args(job, suggestion, 1, blocks(dist, "改过的经历文本", SKILL)), "EVIDENCE_STALE").await;
    assert_eq!((env["details"]["block_id"].clone(), env["details"]["reason"].clone()), (json!("exp"), json!("text_hash")));
    // 事实型块无绑定 / 绑定未确认 / 块 id 重复 / 内容块为空
    let mut bad = blocks(dist, S1, SKILL);
    bad[2]["suggestion_item_id"] = json!(null);
    let env = expect_code(c, "save_tailored_resume", tailored_args(job, suggestion, 1, bad), "EVIDENCE_MISSING").await;
    assert_eq!((env["details"]["block_id"].clone(), env["details"]["reason"].clone()), (json!("exp"), json!("no_binding")));
    let mut bad = blocks(dist, S1, SKILL);
    bad[3]["profile_item_ids"] = json!([mq]);
    expect_code(c, "save_tailored_resume", tailored_args(job, suggestion, 1, bad), "EVIDENCE_NOT_CONFIRMED").await;
    let mut bad = blocks(dist, S1, SKILL);
    bad[3]["block_id"] = json!("exp");
    let env = expect_code(c, "save_tailored_resume", tailored_args(job, suggestion, 1, bad), "VALIDATION").await;
    assert_eq!((env["details"]["field"].clone(), env["details"]["reason"].clone()), (json!("content_blocks[3].block_id"), json!("duplicate")));
    let env = expect_code(c, "save_tailored_resume", tailored_args(job, suggestion, 1, json!([])), "VALIDATION").await;
    assert_eq!((env["details"]["field"].clone(), env["details"]["reason"].clone()), (json!("content_blocks"), json!("empty")));
    assert!(st.confirm.list_open(Some(pid)).is_empty());

    // 预览契约：规范化参数即票据参数（无 expected_revision），逐块列出来源与绑定
    let (is_error, env, text) = call(c, "save_tailored_resume", valid.clone()).await;
    assert_eq!(is_error, Some(true));
    assert_eq!(env, text);
    assert_eq!((env["ok"].clone(), env["requiresConfirmation"].clone(), env["code"].clone()), (json!(false), json!(true), json!("CONFIRMATION_REQUIRED")));
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    uuid::Uuid::parse_str(&id).unwrap();
    let preview = &env["preview"];
    assert_eq!(preview["action"], json!("save_tailored_resume"));
    assert_eq!(preview["title"], json!("生成定制简历"));
    assert_eq!(
        preview["target"],
        json!({ "project_id": pid, "name": "后端", "job_id": job, "title": "Rust 开发", "company": "某公司", "salary_text": "15-25K", "suggestion_id": suggestion, "suggestion_revision": 1 })
    );
    let params = &preview["params"];
    assert_eq!(
        params,
        &json!({
            "job_id": job,
            "suggestion_id": suggestion,
            "suggestion_revision": 1,
            "content_blocks": [
                { "block_id": "name", "kind": "heading", "text": "张三", "profile_item_ids": [] },
                { "block_id": "intro", "kind": "text", "text": INTENT, "profile_item_ids": [] },
                { "block_id": "exp", "kind": "experience", "text": S1, "profile_item_ids": [], "suggestion_item_id": 1 },
                { "block_id": "skill", "kind": "skill", "text": SKILL, "profile_item_ids": [dist] }
            ]
        })
    );
    assert!(params.get("expected_revision").is_none());
    assert_eq!(
        preview["impact"],
        json!(format!(
            "为岗位「Rust 开发 · 某公司」生成定制简历：4 个内容块（1 个来自已接受的建议），依据建议 #{suggestion} 第 1 版；按内容块渲染 Markdown 并写入工作区 tailored/ 目录。"
        ))
    );
    assert_eq!(preview["warnings"], json!([]));
    assert_eq!(
        preview["items"],
        json!([
            { "block_id": "name", "kind": "heading", "source_ref": null, "profile_refs": [], "text": "张三" },
            { "block_id": "intro", "kind": "text", "source_ref": null, "profile_refs": [], "text": INTENT },
            { "block_id": "exp", "kind": "experience", "source_ref": "S1", "profile_refs": [], "text": S1 },
            { "block_id": "skill", "kind": "skill", "source_ref": null, "profile_refs": [format!("[P-{dist}]")], "text": SKILL }
        ])
    );
    assert_eq!(st.confirm.list_open(Some(pid)).len(), 1);
    let created = next_event(&mut events, "confirmation.created");
    assert_eq!((created.project_id, created.payload["id"].clone()), (Some(pid), json!(id)));

    // 尚未生成
    let (is_error, env, _) = call(c, "list_tailored_resumes", json!({})).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), json!([])));
    expect_code(c, "save_tailored_resume", replay_args(params, &id), "CONFIRMATION_NOT_APPROVED").await;

    // UI 批准 → 参数不符 MISMATCH → 同参重放 → 落库并写文件，与 REST 详情同形
    approve(st, &id).await;
    let mut changed = replay_args(params, &id);
    changed["content_blocks"][0]["text"] = json!("李四");
    expect_code(c, "save_tailored_resume", changed, "CONFIRMATION_MISMATCH").await;
    let (is_error, env, _) = call(c, "save_tailored_resume", replay_args(params, &id)).await;
    assert_eq!(is_error, Some(false), "{env}");
    let resume_id = env["data"]["id"].as_i64().unwrap();
    let file_name = format!("{resume_id}-某公司-Rust 开发-resume.md");
    let file_path = format!("{}/tailored/{file_name}", f.workspace_dir);
    assert_eq!((env["data"]["revision"].clone(), env["data"]["file_name"].clone(), env["data"]["file_path"].clone()), (json!(1), json!(file_name), json!(file_path)));
    assert_eq!(env["data"]["content_md"], json!(format!("## 张三\n\n{INTENT}\n\n- {S1}\n\n- {SKILL}\n")));
    assert_eq!(env["data"]["blocks"][2]["source_ref"], json!("S1"));
    let file = f.st.dir.path().join(&file_path);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("## 张三\n\n{INTENT}\n\n- {S1}\n\n- {SKILL}\n"));
    let rest_view = get(st, &format!("/api/tailored/{resume_id}?project_id={pid}")).await;
    assert_eq!(env["data"], rest_view, "与 REST 详情同形");
    let resolved = next_event(&mut events, "confirmation.resolved");
    assert_eq!((resolved.payload["status"].clone(), resolved.payload["id"].clone()), (json!("approved"), json!(id)));
    let resolved = next_event(&mut events, "confirmation.resolved");
    assert_eq!((resolved.payload["status"].clone(), resolved.payload["id"].clone()), (json!("consumed"), json!(id)));

    // 一次性消费：再次重放 → 410；非法 confirmation_id → 410
    expect_code(c, "save_tailored_resume", replay_args(params, &id), "CONFIRMATION_GONE").await;
    let mut bogus = valid.clone();
    bogus["confirmation_id"] = json!("abc");
    expect_code(c, "save_tailored_resume", bogus, "CONFIRMATION_GONE").await;

    // 读工具：列表（全部 / 按岗位 / 他岗位为空）与详情和 REST 同形
    let rest_list = get(st, &format!("/api/tailored?project_id={pid}")).await;
    let (is_error, env, _) = call(c, "list_tailored_resumes", json!({})).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), rest_list.clone()));
    assert_eq!(rest_list.as_array().unwrap().len(), 1);
    assert_eq!((rest_list[0]["id"].clone(), rest_list[0]["block_count"].clone(), rest_list[0]["file_name"].clone()), (json!(resume_id), json!(4), json!(file_name)));
    let (is_error, env, _) = call(c, "list_tailored_resumes", json!({ "job_id": job })).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), rest_list.clone()));
    let (is_error, env, _) = call(c, "list_tailored_resumes", json!({ "job_id": bare_job })).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), json!([])));
    let (is_error, env, _) = call(c, "get_tailored_resume", json!({ "resume_id": resume_id })).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), rest_view.clone()));
    expect_code(c, "get_tailored_resume", json!({ "resume_id": 999 }), "NOT_FOUND").await;
    expect_code(c, "get_tailored_resume", json!({ "resume_id": 0 }), "VALIDATION").await;
    expect_code(c, "get_tailored_resume", json!({ "resume_id": resume_id, "project_id": pid }), "VALIDATION").await;
    expect_code(c, "list_tailored_resumes", json!({ "job_id": 0 }), "VALIDATION").await;

    // 覆盖：缺 expected_revision → 400（不签票）；版本不符 → 409；正确版本 → 预览带覆盖警告，取代上一张待审票据
    let env = expect_code(c, "save_tailored_resume", valid.clone(), "VALIDATION").await;
    assert_eq!(env["details"], json!({ "field": "expected_revision", "reason": "required", "current_revision": 1 }));
    let mut conflict = valid.clone();
    conflict["expected_revision"] = json!(5);
    let env = expect_code(c, "save_tailored_resume", conflict, "REV_CONFLICT").await;
    assert_eq!((env["details"]["expected_revision"].clone(), env["details"]["current_revision"].clone()), (json!(5), json!(1)));
    // 没有建议来源块的简历也能保存，但预览提示 Agent 核对流程
    let mut unbound = valid.clone();
    unbound["expected_revision"] = json!(1);
    unbound["content_blocks"][2] = json!({ "block_id": "exp", "kind": "experience", "text": S1, "profile_item_ids": [rust] });
    let (is_error, unbound_env, _) = call(c, "save_tailored_resume", unbound).await;
    assert_eq!((is_error, unbound_env["code"].clone()), (Some(true), json!("CONFIRMATION_REQUIRED")));
    assert_eq!(unbound_env["preview"]["warnings"].as_array().unwrap().len(), 2);
    assert!(unbound_env["preview"]["warnings"][1].as_str().unwrap().contains("没有内容块引用已接受的建议"));
    let superseded = unbound_env["confirmationId"].as_str().unwrap().to_owned();
    let mut overwrite = valid.clone();
    overwrite["expected_revision"] = json!(1);
    overwrite["content_blocks"][0]["text"] = json!(" 张三（后端） ");
    let (is_error, env, _) = call(c, "save_tailored_resume", overwrite).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_REQUIRED")));
    assert_eq!(env["preview"]["title"], json!("覆盖定制简历"));
    assert_eq!(env["preview"]["params"]["content_blocks"][0]["text"], json!("张三（后端）"));
    assert_eq!(env["preview"]["params"]["expected_revision"], json!(1));
    assert_eq!(env["preview"]["warnings"], json!([format!("将覆盖已有定制简历「{file_name}」（当前第 1 版），保存后为第 2 版；用户在编辑器里的修改会被替换")]));
    assert!(env["preview"]["impact"].as_str().unwrap().contains("覆盖定制简历：4 个内容块（1 个来自已接受的建议）"));
    assert!(env["preview"]["impact"].as_str().unwrap().ends_with("，旧文件被替换。"));
    assert_eq!(st.confirm.list_open(Some(pid)).len(), 1, "同岗位票据取代");
    let gone = expect_code(c, "save_tailored_resume", replay_args(&unbound_env["preview"]["params"], &superseded), "CONFIRMATION_GONE").await;
    assert_eq!(gone["details"]["reason"], json!("superseded"));
    let id = env["confirmationId"].as_str().unwrap().to_owned();
    let params = env["preview"]["params"].clone();
    approve(st, &id).await;
    let (is_error, env, _) = call(c, "save_tailored_resume", replay_args(&params, &id)).await;
    assert_eq!(is_error, Some(false), "{env}");
    assert_eq!((env["data"]["id"].as_i64(), env["data"]["revision"].clone()), (Some(resume_id), json!(2)));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("## 张三（后端）\n\n{INTENT}\n\n- {S1}\n\n- {SKILL}\n"));
    assert_eq!(get(st, &format!("/api/tailored/{resume_id}?project_id={pid}")).await["revision"], 2);

    // 审计：生成 + 覆盖各一次，票据消费两次
    let rows = st.audit.list(Some(pid), 50).await.unwrap();
    assert_eq!(rows.iter().filter(|r| r.action == "tailored.save").count(), 2);
    assert_eq!(rows.iter().filter(|r| r.action == "suggestion.save").count(), 2);
    assert_eq!(rows.iter().filter(|r| r.action == "confirmation.consume").count(), 4);

    // 方向隔离：他方向 token 看不到本方向的简历，也不能为本方向的岗位生成
    let o = &f.other_client;
    let (is_error, env, _) = call(o, "list_tailored_resumes", json!({})).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), json!([])));
    expect_code(o, "get_tailored_resume", json!({ "resume_id": resume_id }), "NOT_FOUND").await;
    expect_code(o, "save_tailored_resume", valid.clone(), "NOT_FOUND").await;
    let (is_error, env, _) = call(o, "list_tailored_resumes", json!({ "job_id": other_job })).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), json!([])));

    // 外部只读 token：读须显式 project_id；写 → FORBIDDEN
    st.agent_tokens.insert("ext-secret", McpScope { project_id: None, kind: ScopeKind::External });
    let ext = connect(f.st.port, "ext-secret").await.expect("external client");
    expect_code(&ext, "list_tailored_resumes", json!({}), "VALIDATION").await;
    let (is_error, env, _) = call(&ext, "list_tailored_resumes", json!({ "project_id": pid })).await;
    assert_eq!((is_error, env["data"][0]["id"].clone()), (Some(false), json!(resume_id)));
    expect_code(&ext, "get_tailored_resume", json!({ "resume_id": resume_id }), "VALIDATION").await;
    let (is_error, env, _) = call(&ext, "get_tailored_resume", json!({ "project_id": pid, "resume_id": resume_id })).await;
    assert_eq!((is_error, env["data"]["revision"].clone()), (Some(false), json!(2)));
    expect_code(&ext, "save_tailored_resume", valid.clone(), "FORBIDDEN").await;
    assert!(st.confirm.list_open(Some(pid)).is_empty());
}
