//! 模拟面试（PRD §3.8；ARCH §6.6、§7.10、§10.2；ADR-030）。
//! S1：只读 REST（列表 / 详情）、放弃、岗位关联、创建 / 完成（领域函数；MCP 入口见 `mcp_interviews` 用例）、审计与事件。
//! S2：Pi 事件流捕获（mock Pi 回放脚本回复）、离开会话 / 方向时的自动中止、对话页快捷动作、转入简历建议、事件重放。
//! S3：MCP 两段确认闭环（真实 `/mcp` + mock Pi）——`create_interview` / `finish_interview` 的预览、批准、重放与一次性消费，
//! `get_interview` / `list_interviews` 的 Agent 视图，以及预览阶段的报告核对。
//! S6：剩余验收用例——档案证据对照库里的真实档案项、放弃面试后已获批的报告票据不再生效。

mod common;

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use bossagent_backend::agent::PiStatus;
use bossagent_backend::bus::{Envelope, KIND_INTERVIEW_UPDATE, KIND_PI_STATE};
use bossagent_backend::error::ErrorCode;
use bossagent_backend::interviews::plan::{CreateInput, parse_create_input};
use bossagent_backend::interviews::report::Report;
use bossagent_backend::interviews::{self, STATUS_ABORTED, STATUS_ACTIVE, STATUS_COMPLETED};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::interviews::{InterviewRepo, ABORTED, COMPLETED};
use bossagent_backend::storage::repos::jobs::JobRepo;
use bossagent_backend::tasks::sidecar::{Brand, Hr, JobItem, LiveStatus};
use bossagent_backend::util::now_iso;
use common::mcp::{Client, call, create_project_via_rest, next_event, pi_token, rest, spawn_server, Server};
use common::ws::{connect, recv_json};
use common::*;
use serde_json::{json, Value};
use tokio::sync::broadcast;

/// JD 原文（须满 100 字才能通过 normalize）；[`QUOTE_JD`] 与报告里的缺口引用都逐字取自这里。
const DESC: &str = "负责电商平台后端服务的设计与开发。岗位要求：熟悉 Rust 语言与 Tokio 异步运行时，有分布式系统设计经验，\
                    熟悉 MySQL 与 Redis，具备良好的沟通能力和团队协作精神。\
                    工作内容包括需求评审、接口设计、代码评审与线上问题排查，需要参与线上值班轮换，并带领初级同事完成迭代交付。";
const QUOTE_JD: &str = "熟悉 Rust 语言与 Tokio 异步运行时";
const ANSWER_1: &str = "所有权是值语义：move 之后原变量不可再使用，借用不转移所有权。";
const T1: &str = "2026-01-01T00:00:00Z";
const T2: &str = "2026-01-02T00:00:00Z";
const T3: &str = "2026-01-03T00:00:00Z";
/// `plan_json` 的五个维度权重；`report_json` 给它们的评分 4 / 4 / 3 / 5 / 4 → 395 × 20 / 100 = **79** 分。
const WEIGHTS: [i64; 5] = [30, 25, 20, 15, 10];
const SCORES: [i64; 5] = [4, 4, 3, 5, 4];

/// 与 `interviews::report::total_score` 同一算法：`round(Σ weight × score × 20 / 100)`。
const fn total(weights: &[i64], scores: &[i64]) -> i64 {
    let (mut sum, mut i) = (0, 0);
    while i < weights.len() {
        sum += weights[i] * scores[i];
        i += 1;
    }
    (sum * 20 + 50) / 100
}

const TOTAL: i64 = total(&WEIGHTS, &SCORES);

fn skip_without_node() -> bool {
    if has_node() {
        return false;
    }
    eprintln!("node not found on PATH; skipping");
    true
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

/// 合法方案：五个维度合计 100，`target` 条提纲。
fn plan_json(target: usize) -> Value {
    let keys = ["rust_basics", "concurrency", "storage", "system_design", "soft_skills"];
    let names = ["Rust 基础", "并发", "存储", "系统设计", "沟通"];
    json!({
        "dimensions": keys.iter().zip(names).zip(WEIGHTS).map(|((k, n), w)| json!({ "key": k, "name": n, "weight": w })).collect::<Vec<_>>(),
        "outline": (0..target).map(|i| json!({ "dimension": keys[i % keys.len()], "topic": format!("主题{}", i + 1) })).collect::<Vec<_>>(),
        "based_on_resume": true
    })
}

/// 合法报告：`asked` 里每题都有点评；证据逐字引用 [`ANSWER_1`]，JD 引用逐字来自 [`DESC`]。
fn report_json(asked: &[i32]) -> Value {
    json!({
        "dimensions": (["rust_basics", "concurrency", "storage", "system_design", "soft_skills"]
            .iter()
            .zip(&SCORES)
            .map(|(k, s)| json!({ "key": k, "score": s, "comment": format!("{k} 评语") }))
            .collect::<Vec<_>>()),
        "questions": asked
            .iter()
            .map(|n| json!({
                "question_no": n,
                "highlights": [format!("第 {n} 题讲得清楚")],
                "weaknesses": [{ "point": "没有提到边界情况", "evidence": [{ "source": "answer", "quote": "借用不转移所有权" }] }],
                "reference_points": ["补充 drop 顺序"]
            }))
            .collect::<Vec<_>>(),
        "jd_gaps": [
            { "jd_quote": QUOTE_JD, "status": "covered", "reason": "第 1 题覆盖" },
            { "jd_quote": "有分布式系统设计经验", "status": "gap", "reason": "没有涉及" }
        ],
        "improvements": ["用 STAR 结构组织项目回答"],
        "resume_suggestions": ["补充 Tokio 项目经历"]
    })
}

async fn get(state: &AppState, uri: &str) -> Value {
    let (status, body) = rest(state, Method::GET, uri, None).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body["data"].clone()
}

fn ids(list: &Value) -> Vec<i64> {
    list.as_array().unwrap().iter().map(|s| s["id"].as_i64().unwrap()).collect()
}

/// 某方向审计里的面试动作（按写入顺序）及其明细。
async fn audit(state: &AppState, project_id: i64) -> Vec<(String, Value)> {
    state
        .db
        .with_conn(move |c| {
            let mut stmt = c.prepare("SELECT action, detail_json FROM audit_log WHERE project_id = ?1 AND action LIKE 'interview.%' ORDER BY id")?;
            let rows = stmt.query_map([project_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .await
        .unwrap()
        .into_iter()
        .map(|(action, detail)| (action, serde_json::from_str(&detail).unwrap_or(Value::Null)))
        .collect()
}

async fn add_messages(state: &AppState, id: i64, rows: &[(&str, &str, i32, &str)]) {
    let rows: Vec<(String, String, i32, String)> =
        rows.iter().map(|(role, kind, q, text)| (role.to_string(), kind.to_string(), *q, text.to_string())).collect();
    state
        .db
        .with_conn(move |c| {
            for (role, kind, question_no, text) in rows {
                InterviewRepo::insert_message(c, id, &role, &kind, question_no, &text, T1)?;
            }
            Ok(())
        })
        .await
        .unwrap();
}

/// 直接入库的一组问答。正文不含 `【…】` 标记：捕获时标记已解析成 `kind`（S2 `capture`），库里只留正文。
const TURNS: [(&str, &str, i32, &str); 6] = [
    ("interviewer", "question", 1, "讲讲所有权"),
    ("candidate", "answer", 1, ANSWER_1),
    ("interviewer", "followup", 1, "那借用呢"),
    ("candidate", "answer", 1, "借用不转移所有权"),
    ("interviewer", "question", 2, "讲讲 Tokio"),
    ("candidate", "answer", 2, "Tokio 是异步运行时"),
];

// ---------- S1：直接入库的面试 → 只读接口、放弃、岗位关联 ----------

struct Seeded {
    st: Server,
    project_id: i64,
    other_id: i64,
    workspace_dir: String,
    /// `job`：已完成 + 进行中；`job2`：已中止；`bare_job`：没有面试。
    job: i64,
    job2: i64,
    bare_job: i64,
    done: i64,
    live: i64,
    aborted: i64,
}

async fn seeded() -> Seeded {
    let st = spawn_server().await;
    let s = &st.state;
    let backend = create_project_via_rest(s, "后端").await;
    let (project_id, workspace_dir) = (backend["id"].as_i64().unwrap(), backend["workspace_dir"].as_str().unwrap().to_owned());
    let other_id = create_project_via_rest(s, "前端").await["id"].as_i64().unwrap();
    let job = seed_job(s, project_id, "j-1", "Rust 开发", "某公司").await;
    let job2 = seed_job(s, project_id, "j-2", "后端架构师", "另一家公司").await;
    let bare_job = seed_job(s, project_id, "j-3", "Rust 实习生", "某创业公司").await;
    let (plan, report, ws) = (plan_json(8).to_string(), report_json(&[1, 2]).to_string(), workspace_dir.clone());
    let (done, live, aborted) = s
        .db
        .with_conn(move |c| {
            let done = InterviewRepo::insert(c, project_id, job, "technical", Some("basic"), Some(8), &plan, "pi-done", T1)?;
            for (role, kind, q, text) in TURNS {
                InterviewRepo::insert_message(c, done, role, kind, q, text, T1)?;
            }
            InterviewRepo::set_finished(
                c,
                project_id,
                done,
                COMPLETED,
                Some(&report),
                Some(&format!("{ws}/interviews/{done}-某公司-Rust 开发-report.md")),
                T2,
            )?;
            let live = InterviewRepo::insert(c, project_id, job, "behavioral", Some("auto"), Some(8), &plan, "pi-live", T3)?;
            for (role, kind, q, text) in [
                ("interviewer", "question", 1, "介绍一次冲突"),
                ("candidate", "answer", 1, "有一次关于方案分歧"),
                ("system", "hint", 1, "[BossAgent 面试：提示]"),
                ("system", "skip", 1, "[BossAgent 面试：跳过]"),
            ] {
                InterviewRepo::insert_message(c, live, role, kind, q, text, T3)?;
            }
            let aborted = InterviewRepo::insert(c, project_id, job2, "hr", None, Some(6), &plan, "pi-old", T2)?;
            InterviewRepo::insert_message(c, aborted, "interviewer", "question", 1, "自我介绍", T2)?;
            InterviewRepo::set_finished(c, project_id, aborted, ABORTED, None, None, T3)?;
            Ok((done, live, aborted))
        })
        .await
        .unwrap();
    Seeded { st, project_id, other_id, workspace_dir, job, job2, bare_job, done, live, aborted }
}

#[tokio::test]
async fn rest_lists_details_aborts_and_relates_interviews() {
    let f = seeded().await;
    let s = &f.st.state;
    wait_pi_crashed(s).await;

    // 参数错误：状态取值、job_id；他方向 id 不存在
    for query in ["status=bogus", "status=", "job_id=abc", "job_id=0"] {
        let (status, body) = rest(s, Method::GET, &format!("/api/interviews?{query}"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
        assert_eq!(body["code"], "VALIDATION", "{query}: {body}");
    }
    let (status, body) = rest(s, Method::GET, "/api/interviews?project_id=999", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // 列表：最新开始在前；摘要带计数、岗位与总分（未完成为 null），不带方案 / 报告 / 消息
    let list = get(s, "/api/interviews").await;
    assert_eq!(ids(&list), [f.live, f.aborted, f.done]);
    let (live, aborted, done) = (&list[0], &list[1], &list[2]);
    assert_eq!(
        (
            live["project_id"].as_i64(),
            live["job_id"].as_i64(),
            live["job"]["id"].as_i64(),
            live["job"]["title"].as_str(),
            live["job"]["company"].as_str(),
            live["job"]["city"].as_str(),
            live["job"]["salary_text"].as_str(),
            live["mode"].as_str(),
            live["difficulty"].as_str(),
            live["question_target"].as_i64(),
            live["status"].as_str(),
            live["started_at"].as_str(),
        ),
        (Some(f.project_id), Some(f.job), Some(f.job), Some("Rust 开发"), Some("某公司"), Some("上海"), Some("15-25K"), Some("behavioral"), Some("auto"), Some(8), Some(STATUS_ACTIVE), Some(T3)),
    );
    assert_eq!(
        (live["asked"].as_i64(), live["answered"].as_i64(), live["hint_count"].as_i64(), live["skip_count"].as_i64(), live["total_score"].as_i64(), live["ended_at"].as_i64()),
        (Some(1), Some(1), Some(1), Some(1), None, None),
    );
    assert_eq!((done["status"].as_str(), done["total_score"].as_i64(), done["asked"].as_i64(), done["answered"].as_i64(), done["hint_count"].as_i64(), done["ended_at"].as_str()), (Some(STATUS_COMPLETED), Some(TOTAL), Some(2), Some(2), Some(0), Some(T2)));
    assert_eq!((aborted["status"].as_str(), aborted["total_score"].as_i64(), aborted["asked"].as_i64(), aborted["answered"].as_i64(), aborted["ended_at"].as_str()), (Some(STATUS_ABORTED), None, Some(1), Some(0), Some(T3)));
    assert_eq!((live["pi_session_id"].as_str(), done["pi_session_id"].as_str()), (Some("pi-live"), Some("pi-done")), "界面据 pi_session_id 判断面试是否绑定当前会话");
    for key in ["plan", "report", "messages", "outline"] {
        assert!(live.get(key).is_none() && done.get(key).is_none(), "摘要不带 {key}");
    }

    // 过滤：状态 / 岗位；他方向为空
    assert_eq!(ids(&get(s, "/api/interviews?status=active").await), [f.live]);
    assert_eq!(ids(&get(s, "/api/interviews?status=completed").await), [f.done]);
    assert_eq!(ids(&get(s, "/api/interviews?status=%20aborted%20").await), [f.aborted], "取值两端空白被忽略");
    assert_eq!(ids(&get(s, &format!("/api/interviews?job_id={}", f.job)).await), [f.live, f.done]);
    assert_eq!(ids(&get(s, &format!("/api/interviews?job_id={}&status=completed", f.job)).await), [f.done]);
    assert_eq!(get(s, &format!("/api/interviews?job_id={}", f.bare_job)).await, json!([]));
    assert_eq!(get(s, &format!("/api/interviews?project_id={}", f.other_id)).await, json!([]));

    // 详情：与领域函数一致；方案只给维度与开关；报告带总分与路径；消息按写入顺序
    let detail = get(s, &format!("/api/interviews/{}", f.done)).await;
    assert_eq!(detail, serde_json::to_value(interviews::get(s, f.project_id, f.done).await.unwrap()).unwrap());
    for (key, value) in [("id", json!(f.done)), ("status", json!(STATUS_COMPLETED)), ("asked", json!(2)), ("total_score", json!(TOTAL))] {
        assert_eq!(detail[key], value, "{key}: {detail}");
    }
    assert_eq!(detail["plan"]["dimensions"].as_array().unwrap().len(), 5);
    assert_eq!(detail["plan"]["dimensions"][0], json!({ "key": "rust_basics", "name": "Rust 基础", "weight": 30 }));
    assert_eq!(detail["plan"]["based_on_resume"], true);
    assert!(detail["plan"].get("outline").is_none(), "REST 详情不返回 outline：{}", detail["plan"]);
    assert_eq!(detail["report"]["total_score"], TOTAL);
    assert_eq!(detail["report"]["file_path"], format!("{}/interviews/{}-某公司-Rust 开发-report.md", f.workspace_dir, f.done));
    assert_eq!(detail["report"]["dimensions"].as_array().unwrap().len(), 5);
    assert_eq!(detail["report"]["questions"].as_array().unwrap().len(), 2);
    assert_eq!(detail["report"]["jd_gaps"].as_array().unwrap().len(), 2);
    let messages = detail["messages"].as_array().unwrap();
    assert_eq!(messages.len(), TURNS.len());
    assert_eq!(messages[0]["role"], "interviewer");
    assert_eq!(messages[0]["kind"], "question");
    assert_eq!((messages[0]["question_no"].as_i64(), messages[0]["content"].as_str()), (Some(1), Some("讲讲所有权")));
    assert_eq!((messages[1]["role"].as_str(), messages[1]["kind"].as_str()), (Some("candidate"), Some("answer")));
    assert!(messages[0]["id"].as_i64().unwrap() > 0 && messages[0]["created_at"].is_string());

    // 进行中 / 已中止：报告为 null；Agent 视图只比 REST 详情多一个 outline
    let live_detail = get(s, &format!("/api/interviews/{}", f.live)).await;
    assert!(live_detail["report"].is_null(), "{live_detail}");
    assert_eq!(live_detail["messages"].as_array().unwrap().len(), 4);
    assert!(get(s, &format!("/api/interviews/{}", f.aborted)).await["report"].is_null());
    let mut agent = serde_json::to_value(interviews::get_for_agent(s, f.project_id, f.done).await.unwrap()).unwrap();
    assert_eq!(agent["plan"]["outline"].as_array().unwrap().len(), 8);
    agent["plan"].as_object_mut().unwrap().remove("outline");
    assert_eq!(agent, detail, "除 outline 外与 REST 详情一致");

    // 他方向 / 不存在 → 404；id 非法 → 400
    for uri in [format!("/api/interviews/{}?project_id={}", f.done, f.other_id), "/api/interviews/9999".to_owned()] {
        let (status, body) = rest(s, Method::GET, &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {body}");
    }
    let (status, body) = rest(s, Method::GET, "/api/interviews/0", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // 岗位关联：详情与 related 都带该岗位的摘要（最新在前）；没有面试的岗位为空；他方向岗位 404
    let related = json!([live.clone(), done.clone()]);
    assert_eq!(get(s, &format!("/api/jobs/{}", f.job)).await["related"]["interviews"], related);
    assert_eq!(get(s, &format!("/api/jobs/{}/related", f.job)).await["interviews"], related);
    assert_eq!(get(s, &format!("/api/jobs/{}/related", f.job2)).await["interviews"], json!([aborted.clone()]));
    assert_eq!(get(s, &format!("/api/jobs/{}/related", f.bare_job)).await["interviews"], json!([]));

    // 没有 Pi 会话：创建面试 → PI_UNAVAILABLE（MCP 入口同样经此领域函数）
    let input = parse_create_input(&json!({ "job_id": f.job, "mode": "technical", "difficulty": "auto", "question_target": 8, "plan_json": plan_json(8) })).unwrap();
    let err = interviews::create(s, f.project_id, &input).await.err().unwrap();
    assert_eq!(err.code, ErrorCode::PiUnavailable);

    // 放弃：非 active → 409 ACTION_DISABLED；他方向 / 不存在 → 404
    for uri in [format!("/api/interviews/{}/abort", f.done), format!("/api/interviews/{}/abort", f.aborted)] {
        let (status, body) = rest(s, Method::POST, &uri, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{uri}: {body}");
        assert_eq!(body["code"], "ACTION_DISABLED", "{body}");
    }
    for uri in [format!("/api/interviews/{}/abort?project_id={}", f.live, f.other_id), "/api/interviews/9999/abort".to_owned()] {
        let (status, body) = rest(s, Method::POST, &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {body}");
    }

    // 放弃进行中的面试 → aborted、带 ended_at、计数保留；事件载荷即摘要；审计带原因
    let mut rx = s.bus.subscribe();
    let (status, body) = rest(s, Method::POST, &format!("/api/interviews/{}/abort", f.live), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let summary = body["data"].clone();
    assert_eq!((summary["status"].as_str(), summary["asked"].as_i64(), summary["hint_count"].as_i64(), summary["skip_count"].as_i64()), (Some(STATUS_ABORTED), Some(1), Some(1), Some(1)));
    assert!(summary["ended_at"].is_string());
    let env = next_event(&mut rx, KIND_INTERVIEW_UPDATE);
    assert_eq!((env.project_id, env.payload), (Some(f.project_id), summary.clone()));
    let after = get(s, &format!("/api/interviews/{}", f.live)).await;
    assert_eq!((after["status"].as_str(), after["messages"].as_array().unwrap().len()), (Some(STATUS_ABORTED), 4));
    assert!(after["report"].is_null(), "放弃不生成报告");
    assert_eq!(ids(&get(s, "/api/interviews?status=active").await), Vec::<i64>::new());

    let (status, body) = rest(s, Method::POST, &format!("/api/interviews/{}/abort", f.live), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let entries = audit(s, f.project_id).await;
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!((entries[0].0.as_str(), entries[0].1.clone()), ("interview.abort", json!({ "reason": "user", "asked": 1, "answered": 1 })));
}

// ---------- S1：创建 / 完成（领域函数，mock Pi 提供当前会话） ----------

#[tokio::test]
async fn create_binds_session_and_finish_validates_report_then_writes_markdown() {
    if skip_without_node() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let s = mock_state(home.path(), "ready").await;
    let p = project(&s, "后端").await;
    let other = project(&s, "前端").await;
    let (project_id, workspace_dir) = (p.id, p.workspace_dir.clone());
    let job = seed_job(&s, project_id, "j-1", "Rust 开发", "某公司").await;
    let input = || parse_create_input(&json!({ "job_id": job, "mode": "technical", "difficulty": "auto", "question_target": 8, "plan_json": plan_json(8) })).unwrap();

    s.pi.start_current(&s).await.unwrap();
    let session_id = wait_status(&s, PiStatus::Ready).await.session.unwrap().id.unwrap();

    // 岗位不属本方向 → 404；Pi 没跑在这个方向上 → PI_UNAVAILABLE
    let mut stray = input();
    stray.job_id = job + 1000;
    assert_eq!(interviews::create(&s, project_id, &stray).await.err().unwrap().code, ErrorCode::NotFound);
    assert_eq!(interviews::create(&s, other.id, &input()).await.err().unwrap().code, ErrorCode::PiUnavailable);

    // 创建：active、绑定当前 Pi 会话、计数为零；REST 视图不带 outline，Agent 视图带
    let mut rx = s.bus.subscribe();
    let created = interviews::create(&s, project_id, &input()).await.unwrap();
    let id = created.summary.id;
    assert_eq!(created.summary.status, STATUS_ACTIVE);
    assert_eq!(created.summary.pi_session_id, session_id);
    assert_eq!((created.summary.asked, created.summary.answered, created.summary.total_score, created.summary.question_target), (0, 0, None, Some(8)));
    assert_eq!((created.summary.mode.as_str(), created.summary.difficulty.as_deref()), ("technical", Some("auto")));
    assert_eq!(created.summary.job.title, "Rust 开发");
    assert_eq!(created.plan.dimensions.len(), 5);
    assert!(created.plan.outline.is_none() && created.report.is_none() && created.messages.is_empty());
    let env = next_event(&mut rx, KIND_INTERVIEW_UPDATE);
    assert_eq!((env.project_id, env.payload), (Some(project_id), serde_json::to_value(&created.summary).unwrap()));
    let agent = interviews::get_for_agent(&s, project_id, id).await.unwrap();
    assert_eq!(agent.plan.outline.unwrap().len(), 8);
    assert_eq!(agent.summary, created.summary);

    // 同一 Pi 会话重复创建 → INTERVIEW_ACTIVE
    let err = interviews::create(&s, project_id, &input()).await.err().unwrap();
    assert_eq!((err.code, err.code.http_status().as_u16()), (ErrorCode::InterviewActive, 409));

    // 一题没问就提交带题目的报告 → 已问集合不一致
    let report = Report::from_json(&report_json(&[1, 2])).unwrap();
    let err = interviews::finish(&s, project_id, id, &report).await.err().unwrap();
    assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::RevConflict, Some("asked_changed")));

    add_messages(&s, id, &TURNS).await;

    // 证据引用不在回答原文里 → EVIDENCE_MISSING；JD 引用不在 JD 里 → VALIDATION
    let mut bad = report_json(&[1, 2]);
    bad["questions"][1]["weaknesses"][0]["evidence"][0]["quote"] = json!("这句回答里没有");
    let err = interviews::finish(&s, project_id, id, &Report::from_json(&bad).unwrap()).await.err().unwrap();
    assert_eq!(err.code, ErrorCode::EvidenceMissing);
    assert_eq!(err.details["field"], "report_json.questions[1].weaknesses[0].evidence[0].quote");
    let mut bad = report_json(&[1, 2]);
    bad["jd_gaps"][0]["jd_quote"] = json!("熟悉 Kubernetes");
    let err = interviews::finish(&s, project_id, id, &Report::from_json(&bad).unwrap()).await.err().unwrap();
    assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::Validation, Some("not_in_jd")));
    let after = interviews::get(&s, project_id, id).await.unwrap();
    assert_eq!((after.summary.status.as_str(), after.report.is_none()), (STATUS_ACTIVE, true));

    // 有效报告 → completed：Rust 算总分、Markdown 落在 interviews/、路径相对 <HOME>、问答保留
    let finished = interviews::finish(&s, project_id, id, &report).await.unwrap();
    assert_eq!(finished.summary.status, STATUS_COMPLETED);
    assert_eq!((finished.summary.asked, finished.summary.answered, finished.summary.total_score), (2, 2, Some(TOTAL)));
    assert!(finished.summary.ended_at.is_some());
    let file_path = format!("{workspace_dir}/interviews/{id}-某公司-Rust 开发-report.md");
    let view = finished.report.as_ref().unwrap();
    assert_eq!((view.file_path.as_deref(), view.total_score), (Some(file_path.as_str()), TOTAL));
    assert_eq!(finished.messages.len(), TURNS.len());
    let md = std::fs::read_to_string(home.path().join(&file_path)).unwrap();
    for needle in [
        "# 模拟面试报告 · 某公司 · Rust 开发",
        "- 模式：技术面（自适应）",
        "- 目标题量：8 题",
        "- 实际题数：2 题（已回答 2 题）",
        &format!("- 总分：{TOTAL} / 100"),
        "## 维度评分",
        "| Rust 基础 | 30 | 4 | rust_basics 评语 |",
        "### 第 1 题　讲讲所有权",
        "**追问**：那借用呢",
        &format!("> {ANSWER_1}"),
        "- 不足：\n  - 没有提到边界情况（证据：回答原文「借用不转移所有权」）",
        "### 第 2 题　讲讲 Tokio",
        "## JD 对照",
        "| 熟悉 Rust 语言与 Tokio 异步运行时 | 已覆盖 | 第 1 题覆盖 |",
        "| 有分布式系统设计经验 | 有缺口 | 没有涉及 |",
        "## 改进建议\n\n- 用 STAR 结构组织项目回答",
        "## 简历建议\n\n- 补充 Tokio 项目经历",
    ] {
        assert!(md.contains(needle), "缺少 {needle:?}：\n{md}");
    }
    assert_eq!(std::fs::read_dir(home.path().join(&workspace_dir).join("interviews")).unwrap().count(), 1, "临时文件不残留");

    // 事件与审计
    let env = next_event(&mut rx, KIND_INTERVIEW_UPDATE);
    assert_eq!(env.payload, serde_json::to_value(&finished.summary).unwrap());
    let entries = audit(&s, project_id).await;
    assert_eq!(entries.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["interview.create", "interview.finish"]);
    assert_eq!(entries[0].1, json!({ "job_id": job, "mode": "technical", "difficulty": "auto", "question_target": 8, "dimensions": 5, "based_on_resume": true }));
    assert_eq!(entries[1].1, json!({ "job_id": job, "asked": 2, "answered": 2, "total_score": TOTAL, "file_path": file_path, "dimensions": 5, "jd_gaps": 2 }));

    // 已完成的面试不能再交报告
    let err = interviews::finish(&s, project_id, id, &report).await.err().unwrap();
    assert_eq!(err.code, ErrorCode::ActionDisabled);

    // 同一会话可以再开一场；报告写不进磁盘时面试仍是 active、不残留临时文件，恢复后可重试
    let again = interviews::create(&s, project_id, &input()).await.unwrap();
    let dir = home.path().join(&workspace_dir).join("interviews");
    let empty = Report::from_json(&report_json(&[])).unwrap();
    // 报告的目标路径被一个同名目录占住 → 临时文件改名失败
    let blocked = dir.join(format!("{}-某公司-Rust 开发-report.md", again.summary.id));
    std::fs::create_dir(&blocked).unwrap();
    assert!(interviews::finish(&s, project_id, again.summary.id, &empty).await.is_err());
    let after = interviews::get(&s, project_id, again.summary.id).await.unwrap();
    assert_eq!((after.summary.status.as_str(), after.report.is_none()), (STATUS_ACTIVE, true));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "只剩上一份报告与占位目录，没有 .tmp 残留");
    std::fs::remove_dir(&blocked).unwrap();
    let finished = interviews::finish(&s, project_id, again.summary.id, &empty).await.unwrap();
    assert_eq!((finished.summary.status.as_str(), finished.summary.total_score), (STATUS_COMPLETED, Some(TOTAL)));
    assert!(finished.messages.is_empty());
    assert!(std::fs::read_to_string(home.path().join(finished.report.unwrap().file_path.unwrap())).unwrap().contains("（本场没有记录到题目）"));

    // 自动中止：按 Pi 会话、按方向；非 active 的不受影响；审计带原因
    let third = interviews::create(&s, project_id, &input()).await.unwrap();
    assert!(interviews::abort_for_session(&s, project_id, "no-such-session", "test").await.unwrap().is_empty());
    assert!(interviews::abort_active_in_project(&s, other.id, "project_switch").await.unwrap().is_empty());
    let aborted = interviews::abort_for_session(&s, project_id, &session_id, "session_switch").await.unwrap();
    // 返回的是中止后的摘要（status / ended_at 已更新），按会话只命中 third
    assert_eq!(aborted.iter().map(|s| s.id).collect::<Vec<_>>(), [third.summary.id]);
    assert_eq!((aborted[0].status.as_str(), aborted[0].ended_at.is_some()), (STATUS_ABORTED, true));
    assert_eq!(interviews::get(&s, project_id, third.summary.id).await.unwrap().summary.status, STATUS_ABORTED);
    assert!(interviews::abort_active_in_project(&s, project_id, "project_switch").await.unwrap().is_empty(), "已中止的不会再被中止");
    let entries = audit(&s, project_id).await;
    assert_eq!(entries.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["interview.create", "interview.finish", "interview.create", "interview.finish", "interview.create", "interview.abort"], "失败路径不写审计");
    let reasons: Vec<Value> = entries.iter().map(|e| e.1.get("reason").cloned().unwrap_or(Value::Null)).collect();
    assert_eq!(reasons, [Value::Null, Value::Null, Value::Null, Value::Null, Value::Null, json!("session_switch")]);
}

// ---------- S2：mock Pi 的事件流 → 捕获、自动中止、快捷动作、转入简历建议 ----------

/// 一个跑着 mock Pi 的装配：当前方向已 Ready 并有会话，`other_id` 是备选方向。
struct Live {
    /// 持有临时目录直到测试结束。
    _home: tempfile::TempDir,
    s: AppState,
    project_id: i64,
    other_id: i64,
    job: i64,
    /// 装配时 Pi 所在的会话 id。
    session_id: String,
}

async fn live() -> Live {
    live_with_scenario("ready").await
}

async fn live_with_scenario(scenario: &str) -> Live {
    let home = tempfile::tempdir().unwrap();
    let s = mock_state(home.path(), scenario).await;
    // 解析器要在 Pi 启动前就位：mock 启动时从扩展目录导入它
    copy_interview_extension(&s);
    let p = project(&s, "后端").await;
    let other = project(&s, "前端").await;
    let job = seed_job(&s, p.id, "j-1", "Rust 开发", "某公司").await;
    // Pi 首次启动也会用 new_session 建会话；装配阶段先放行，Ready 后重新武装门闩。
    if scenario == "ready-session-change-gate" {
        release_mock_gate(&s);
    }
    s.pi.start_current(&s).await.unwrap();
    let session_id = wait_status(&s, PiStatus::Ready).await.session.unwrap().id.unwrap();
    if scenario == "ready-session-change-gate" {
        for name in ["mock-session-change-release", "mock-session-change-entered"] {
            std::fs::remove_file(s.paths.agent_pi.join(name)).unwrap();
        }
    }
    Live { _home: home, s, project_id: p.id, other_id: other.id, job, session_id }
}

fn release_mock_gate(s: &AppState) {
    std::fs::write(s.paths.agent_pi.join("mock-session-change-release"), b"release").unwrap();
}

/// 等 mock Pi 确实停在 new_session / switch_session 改状态之前；超时也先放行，避免遗留挂死进程。
async fn wait_mock_gate(s: &AppState) {
    let entered = s.paths.agent_pi.join("mock-session-change-entered");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !entered.exists() {
        if Instant::now() >= deadline {
            release_mock_gate(s);
            panic!("mock Pi 没有进入会话切换门闩");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 创建参数：技术面 · 自适应 · 8 题。
fn create_input(job: i64) -> CreateInput {
    parse_create_input(&json!({ "job_id": job, "mode": "technical", "difficulty": "auto", "question_target": 8, "plan_json": plan_json(8) })).unwrap()
}

/// 详情里消息行的 `role/kind/题号/正文`（按写入顺序）。
fn rows(detail: &Value) -> Vec<String> {
    detail["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| format!("{}/{}/{}/{}", m["role"].as_str().unwrap(), m["kind"].as_str().unwrap(), m["question_no"], m["content"].as_str().unwrap()))
        .collect()
}

fn messages_len(detail: &Value) -> usize {
    detail["messages"].as_array().map_or(0, Vec::len)
}

/// 一次对话回合：`reply` 是 mock 面试官的回复（带面试标记时由解析器拆段），`text` 是用户发给 Agent 的话。
async fn turn(s: &AppState, reply: &str, text: &str) {
    set_replies(s, &[reply]);
    prompt_and_settle(s, text).await;
}

/// 一次成功的快捷动作，并等面试官对这条提示的回复结束（动作本身只等 Pi 收下提示）。
/// 调用前先写好脚本回复 [`set_replies`]。
async fn action_and_settle(s: &AppState, project_id: i64, id: i64, kind: &str) -> (StatusCode, Value) {
    let collector = tokio::spawn({
        let s = s.clone();
        async move { collect_until_settled(&s).await }
    });
    let result = interview_action(s, project_id, id, kind).await;
    collector.await.expect("collector");
    result
}

/// Agent 当前会话里最后一条用户消息的文本。
async fn last_user_text(s: &AppState) -> String {
    let messages = get(s, "/api/agent/messages").await["messages"].as_array().unwrap().clone();
    let last = messages.iter().rev().find(|m| m["role"] == "user").expect("会话里有用户消息");
    last["content"][0]["text"].as_str().unwrap().to_owned()
}

/// 取走总线上已有的全部 `interview.update` 载荷（按发布顺序）。
fn interview_updates(rx: &mut broadcast::Receiver<Envelope>) -> Vec<Value> {
    let mut out = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(env) if env.kind == KIND_INTERVIEW_UPDATE => out.push(env.payload),
            Ok(_) => {}
            Err(broadcast::error::TryRecvError::Empty) => break,
            Err(e) => panic!("事件总线：{e}"),
        }
    }
    out
}

/// 等 Pi 进入流式输出。
async fn wait_streaming(s: &AppState) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !s.pi.snapshot().is_streaming {
        assert!(Instant::now() < deadline, "Pi 没有进入流式输出");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `resume_suggestions` 表里该方向的行数（「转入简历建议」不得由服务端写草案）。
async fn suggestion_rows(s: &AppState, project_id: i64) -> i64 {
    s.db
        .with_conn(move |c| c.query_row("SELECT COUNT(*) FROM resume_suggestions WHERE project_id = ?1", [project_id], |r| r.get(0)))
        .await
        .unwrap()
}

/// 依次读 WebSocket 帧，返回第一帧满足 `pred` 的信封（10 s）。
async fn recv_until(ws: &mut common::ws::Ws, pred: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let env = tokio::time::timeout(remaining, recv_json(ws)).await.expect("等待 WebSocket 帧");
        if pred(&env) {
            return env;
        }
    }
}

#[tokio::test]
async fn turns_are_recorded_only_for_the_active_interview_of_the_current_session() {
    if skip_without_node() {
        return;
    }
    let f = live().await;
    let s = &f.s;
    // 同方向里绑定在别的 Pi 会话上的面试、别的方向里绑定在同一个 Pi 会话 id 上的面试：都不该被写入
    let stray = seed_active_interview(s, f.project_id, f.job, "pi-elsewhere").await;
    let other_job = seed_job(s, f.other_id, "j-2", "前端开发", "另一家公司").await;
    let theirs = seed_active_interview(s, f.other_id, other_job, &f.session_id).await;
    let mut rx = s.bus.subscribe();
    let id = interviews::create(s, f.project_id, &create_input(f.job)).await.unwrap().summary.id;

    // 开场白不带标记 → 题号 0 的总评；首题之前用户说的话不算回答
    turn(s, "我们开始吧，先做个自我介绍。", "开始吧").await;
    turn(s, "【第1题】讲讲所有权", "准备好了").await;
    // 末尾的岗位引用行不计入回答；点评与追问挂在当前题上
    turn(s, "【点评】不错【追问】那借用呢", &format!("{ANSWER_1}\n\n[岗位 #{}] 某公司 · Rust 开发 · 上海 · 15-25K", f.job)).await;
    turn(s, "【追问】那 drop 呢", "借用不转移所有权").await;
    turn(s, "【点评】很好【第2题】讲讲 Tokio", "drop 在作用域结束时调用").await;
    turn(s, "【第3题】讲讲 Redis【追问】持久化怎么做", "Tokio 是异步运行时").await;
    // 标记里的题号写回 1：库内题号只前进不后退
    turn(s, "【第1题】讲讲系统设计", "RDB 和 AOF").await;
    // 空白回复、系统类消息都不记
    turn(s, "   ", "[BossAgent 测试：空白回复]").await;

    let d = wait_interview(s, f.project_id, id, |d| d["asked"] == 4 && messages_len(d) == 15).await;
    let mut actual = rows(&d);
    assert_eq!(actual[2], format!("candidate/answer/1/{ANSWER_1}"), "回答去掉引用行后入库");
    actual[2] = "candidate/answer/1/…".to_owned();
    assert_eq!(
        actual,
        [
            "interviewer/summary/0/我们开始吧，先做个自我介绍。",
            "interviewer/question/1/讲讲所有权",
            "candidate/answer/1/…",
            "interviewer/summary/1/不错",
            "interviewer/followup/1/那借用呢",
            "candidate/answer/1/借用不转移所有权",
            "interviewer/followup/1/那 drop 呢",
            "candidate/answer/1/drop 在作用域结束时调用",
            "interviewer/summary/1/很好",
            "interviewer/question/2/讲讲 Tokio",
            "candidate/answer/2/Tokio 是异步运行时",
            "interviewer/question/3/讲讲 Redis",
            "interviewer/followup/3/持久化怎么做",
            "candidate/answer/3/RDB 和 AOF",
            "interviewer/question/4/讲讲系统设计",
        ]
    );
    assert_eq!((d["answered"].as_i64(), d["hint_count"].as_i64(), d["skip_count"].as_i64()), (Some(3), Some(0), Some(0)));

    // 每次写入发一条 interview.update，载荷是写后的摘要
    let updates = interview_updates(&mut rx);
    let counts: Vec<(i64, i64)> = updates.iter().map(|u| (u["asked"].as_i64().unwrap(), u["answered"].as_i64().unwrap())).collect();
    assert_eq!(counts, [(0, 0), (0, 0), (1, 0), (1, 1), (1, 1), (1, 1), (1, 1), (1, 1), (2, 1), (2, 2), (3, 2), (3, 3), (4, 3)]);
    assert!(updates.iter().all(|u| u["id"] == id && u["status"] == STATUS_ACTIVE));
    assert_eq!((updates[12]["answered"].as_i64(), updates[12]["question_target"].as_i64()), (Some(3), Some(8)));

    // 其他面试一行都没写
    assert_eq!(messages_len(&get(s, &format!("/api/interviews/{stray}")).await), 0);
    assert_eq!(messages_len(&get(s, &format!("/api/interviews/{theirs}?project_id={}", f.other_id)).await), 0);

    // 面试完成后不再捕获
    interviews::finish(s, f.project_id, id, &Report::from_json(&report_json(&[1, 2, 3, 4])).unwrap()).await.unwrap();
    turn(s, "【点评】面试已经结束", "[BossAgent 测试：结束之后]").await;
    let after = get(s, &format!("/api/interviews/{id}")).await;
    assert_eq!((after["status"].as_str(), messages_len(&after)), (Some(STATUS_COMPLETED), 15));
}

#[tokio::test]
async fn leaving_a_session_aborts_its_interview_and_stops_capture() {
    if skip_without_node() {
        return;
    }
    let f = live().await;
    let s = &f.s;
    let first = interviews::create(s, f.project_id, &create_input(f.job)).await.unwrap().summary;
    turn(s, "【第1题】讲讲所有权", "开始吧").await;
    wait_interview(s, f.project_id, first.id, |d| d["asked"] == 1).await;

    // 新建会话：绑定在旧会话上的面试被中止（session_new），之后旧会话上的对话不再写入
    let mut rx = s.bus.subscribe();
    let (status, body) = rest(s, Method::POST, "/api/sessions", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let env = next_event(&mut rx, KIND_INTERVIEW_UPDATE);
    assert_eq!((env.project_id, env.payload["id"].as_i64(), env.payload["status"].as_str()), (Some(f.project_id), Some(first.id), Some(STATUS_ABORTED)));
    let session_b = s.pi.snapshot().session.unwrap().id.unwrap();
    assert_ne!(session_b, f.session_id);
    turn(s, "【第2题】讲讲 Tokio", "新的会话").await;
    let stale = get(s, &format!("/api/interviews/{}", first.id)).await;
    assert_eq!((stale["status"].as_str(), stale["asked"].as_i64(), messages_len(&stale)), (Some(STATUS_ABORTED), Some(1), 1));
    let entries = audit(s, f.project_id).await;
    assert_eq!(entries.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["interview.create", "interview.abort"]);
    assert_eq!(entries[1].1, json!({ "reason": "session_new", "asked": 1, "answered": 0 }));

    // 新会话上再开一场：照常捕获（创建与每次写入各发一条事件）
    let second = interviews::create(s, f.project_id, &create_input(f.job)).await.unwrap().summary;
    assert_eq!(second.pi_session_id, session_b);
    turn(s, "【第1题】讲讲所有权", "再来").await;
    wait_interview(s, f.project_id, second.id, |d| d["asked"] == 1).await;
    let updates = interview_updates(&mut rx);
    assert_eq!(updates.iter().map(|u| (u["id"].as_i64().unwrap(), u["asked"].as_i64().unwrap())).collect::<Vec<_>>(), [(second.id, 0), (second.id, 1)]);

    // 切回旧会话：绑定在新会话上的面试被中止（session_switch）；两个会话上都不再有 active 面试
    let items = get(s, "/api/sessions").await["items"].as_array().unwrap().clone();
    let row_a = items.iter().find(|item| item["pi_session_id"] == f.session_id).expect("旧会话仍在列表里").clone();
    let (status, body) = rest(s, Method::POST, &format!("/api/sessions/{}/switch", row_a["id"].as_i64().unwrap()), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let env = next_event(&mut rx, KIND_INTERVIEW_UPDATE);
    assert_eq!((env.payload["id"].as_i64(), env.payload["status"].as_str()), (Some(second.id), Some(STATUS_ABORTED)));
    assert_eq!(s.pi.snapshot().session.unwrap().id.unwrap(), f.session_id);
    assert_eq!(get(s, "/api/interviews?status=active").await, json!([]));
    turn(s, "【点评】面试已经不在进行", "回到旧会话").await;
    assert_eq!(messages_len(&get(s, &format!("/api/interviews/{}", first.id)).await), 1);
    assert_eq!(messages_len(&get(s, &format!("/api/interviews/{}", second.id)).await), 1);
    let entries = audit(s, f.project_id).await;
    assert_eq!(entries.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["interview.create", "interview.abort", "interview.create", "interview.abort"]);
    assert_eq!(entries[3].1, json!({ "reason": "session_switch", "asked": 1, "answered": 0 }));

    // 切到当前会话本身：什么都不发生
    let (status, body) = rest(s, Method::POST, &format!("/api/sessions/{}/switch", row_a["id"].as_i64().unwrap()), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(interview_updates(&mut rx).is_empty());
}

#[tokio::test]
async fn create_during_new_session_rpc_is_reconciled_before_the_switch_returns() {
    if skip_without_node() {
        return;
    }
    let f = live_with_scenario("ready-session-change-gate").await;
    let s = &f.s;

    // RPC 已受理但还没改 Pi 会话：此时创建仍绑定旧会话，切换完成前必须由第二次复核中止。
    let switching = tokio::spawn({
        let s = s.clone();
        async move { rest(&s, Method::POST, "/api/sessions", None).await }
    });
    wait_mock_gate(s).await;
    let created = interviews::create(s, f.project_id, &create_input(f.job)).await;
    release_mock_gate(s);
    let created = created.expect("RPC 窗口内旧会话仍是当前会话").summary;
    assert_eq!(created.pi_session_id, f.session_id);

    let (status, body) = switching.await.expect("new session task");
    assert_eq!(status, StatusCode::OK, "{body}");
    let new_session = s.pi.snapshot().session.unwrap().id.unwrap();
    assert_ne!(new_session, f.session_id);
    let stale = get(s, &format!("/api/interviews/{}", created.id)).await;
    assert_eq!((stale["status"].as_str(), stale["pi_session_id"].as_str()), (Some(STATUS_ABORTED), Some(f.session_id.as_str())));
    let aborts: Vec<_> = audit(s, f.project_id).await.into_iter().filter(|(action, _)| action == "interview.abort").collect();
    assert_eq!(aborts.len(), 1, "{aborts:?}");
    assert_eq!(aborts[0].1["reason"], "session_new");

    // 切换后的正常创建绑定新会话；旧会话没有遗留 active 行。
    let current = interviews::create(s, f.project_id, &create_input(f.job)).await.unwrap().summary;
    assert_eq!(current.pi_session_id, new_session);
    assert_eq!(ids(&get(s, "/api/interviews?status=active").await), [current.id]);
}

#[tokio::test]
async fn create_during_switch_session_rpc_is_reconciled_and_same_session_switch_is_a_noop() {
    if skip_without_node() {
        return;
    }
    let f = live_with_scenario("ready-session-change-gate").await;
    let s = &f.s;
    // 先建立第二个会话并切回第一个；预置 release 让准备步骤不被门闩挡住。
    release_mock_gate(s);
    let (status, body) = rest(s, Method::POST, "/api/sessions", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let session_b = s.pi.snapshot().session.unwrap().id.unwrap();
    let items = get(s, "/api/sessions").await["items"].as_array().unwrap().clone();
    let row_of = |session: &str| items.iter().find(|item| item["pi_session_id"] == session).expect("会话在列表里").clone();
    let (row_a, row_b) = (row_of(&f.session_id), row_of(&session_b));
    let (status, body) = rest(s, Method::POST, &format!("/api/sessions/{}/switch", row_a["id"].as_i64().unwrap()), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    for name in ["mock-session-change-release", "mock-session-change-entered"] {
        std::fs::remove_file(s.paths.agent_pi.join(name)).unwrap();
    }
    let switching = tokio::spawn({
        let s = s.clone();
        let uri = format!("/api/sessions/{}/switch", row_b["id"].as_i64().unwrap());
        async move { rest(&s, Method::POST, &uri, None).await }
    });
    wait_mock_gate(s).await;
    let created = interviews::create(s, f.project_id, &create_input(f.job)).await;
    release_mock_gate(s);
    let created = created.expect("RPC 窗口内旧会话仍是当前会话").summary;
    assert_eq!(created.pi_session_id, f.session_id);

    let (status, body) = switching.await.expect("switch session task");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(s.pi.snapshot().session.unwrap().id.unwrap(), session_b);
    assert_eq!(get(s, &format!("/api/interviews/{}", created.id)).await["status"], STATUS_ABORTED);
    let aborts: Vec<_> = audit(s, f.project_id).await.into_iter().filter(|(action, _)| action == "interview.abort").collect();
    assert_eq!(aborts.len(), 1, "{aborts:?}");
    assert_eq!(aborts[0].1["reason"], "session_switch");

    // 切到当前会话本身既不触发第二次复核，也不误伤当前 active 面试。
    let current = interviews::create(s, f.project_id, &create_input(f.job)).await.unwrap().summary;
    let (status, body) = rest(s, Method::POST, &format!("/api/sessions/{}/switch", row_b["id"].as_i64().unwrap()), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(get(s, &format!("/api/interviews/{}", current.id)).await["status"], STATUS_ACTIVE);
    assert_eq!(audit(s, f.project_id).await.into_iter().filter(|(action, _)| action == "interview.abort").count(), 1);
}

#[tokio::test]
async fn create_rejects_the_old_project_even_when_the_pi_snapshot_is_stale() {
    if skip_without_node() {
        return;
    }
    let f = live().await;
    let s = &f.s;
    // 模拟项目设置已更新、后台 Pi 尚未切走的窗口；不能用旧 Pi 快照给旧方向创建面试。
    s.set_current_project(f.other_id).await.unwrap();
    assert_eq!(s.pi.snapshot().project_id, Some(f.project_id));
    let err = interviews::create(s, f.project_id, &create_input(f.job)).await.err().unwrap();
    assert_eq!(err.code, ErrorCode::PiUnavailable);
    assert!(get(s, &format!("/api/interviews?project_id={}", f.project_id)).await.as_array().unwrap().is_empty());
    s.set_current_project(f.project_id).await.unwrap();
}

#[tokio::test]
async fn deleting_a_stale_session_aborts_its_leftover_interview() {
    if skip_without_node() {
        return;
    }
    let f = live().await;
    let s = &f.s;

    // 第二个会话：建出来就切回第一个，它上面不留 active 面试
    let (status, body) = rest(s, Method::POST, "/api/sessions", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stale_session = s.pi.snapshot().session.unwrap().id.unwrap();
    let items = get(s, "/api/sessions").await["items"].as_array().unwrap().clone();
    let row_of = |pi_session_id: &str| items.iter().find(|item| item["pi_session_id"] == pi_session_id).expect("会话在列表里").clone();
    let (row_a, row_b) = (row_of(&f.session_id), row_of(&stale_session));
    let (status, body) = rest(s, Method::POST, &format!("/api/sessions/{}/switch", row_a["id"].as_i64().unwrap()), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(s.pi.snapshot().session.unwrap().id.unwrap(), f.session_id);

    // 当前会话上的面试
    let current = interviews::create(s, f.project_id, &create_input(f.job)).await.unwrap().summary;

    // 崩溃遗留：已不是当前会话的那个会话上还挂着一场 active 面试
    let leftover = seed_active_interview(s, f.project_id, f.job, &stale_session).await;

    // 当前会话不可删除，它上面的面试不受影响
    let (status, body) = rest(s, Method::DELETE, &format!("/api/sessions/{}", row_a["id"].as_i64().unwrap()), None).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("ACTION_DISABLED")));
    assert_eq!(get(s, &format!("/api/interviews/{}", current.id)).await["status"], STATUS_ACTIVE);

    // 删除另一个会话：它上面的面试随之中止（session_delete），当前会话上的面试照常
    let mut rx = s.bus.subscribe();
    let (status, body) = rest(s, Method::DELETE, &format!("/api/sessions/{}", row_b["id"].as_i64().unwrap()), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let env = next_event(&mut rx, KIND_INTERVIEW_UPDATE);
    assert_eq!((env.payload["id"].as_i64(), env.payload["status"].as_str()), (Some(leftover), Some(STATUS_ABORTED)));
    assert_eq!(get(s, &format!("/api/interviews/{leftover}")).await["status"], STATUS_ABORTED);
    assert_eq!(get(s, &format!("/api/interviews/{}", current.id)).await["status"], STATUS_ACTIVE);
    let entries = audit(s, f.project_id).await;
    assert_eq!(entries.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["interview.create", "interview.abort"]);
    assert_eq!(entries[1].1, json!({ "reason": "session_delete", "asked": 0, "answered": 0 }));

    // 捕获只认当前会话：当前会话上的对话不会写进那场已中止的
    turn(s, "【第1题】讲讲所有权", "开始吧").await;
    wait_interview(s, f.project_id, current.id, |d| d["asked"] == 1).await;
    assert_eq!(messages_len(&get(s, &format!("/api/interviews/{leftover}")).await), 0);
}

#[tokio::test]
async fn switching_project_aborts_active_interviews_and_never_writes_across_projects() {
    if skip_without_node() {
        return;
    }
    let f = live().await;
    let s = &f.s;
    let mine = interviews::create(s, f.project_id, &create_input(f.job)).await.unwrap().summary;
    // 崩溃遗留：别的方向里绑定在同一个 Pi 会话 id 上的面试
    let other_job = seed_job(s, f.other_id, "j-2", "前端开发", "另一家公司").await;
    let theirs = seed_active_interview(s, f.other_id, other_job, &f.session_id).await;
    turn(s, "【第1题】讲讲所有权", "开始吧").await;
    wait_interview(s, f.project_id, mine.id, |d| d["asked"] == 1).await;

    // 切换方向 → 离开的方向里 active 面试全部中止（project_switch）；别的方向的不受影响
    let mut rx = s.bus.subscribe();
    let (status, body) = rest(s, Method::POST, &format!("/api/projects/{}/switch", f.other_id), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let env = next_event(&mut rx, KIND_INTERVIEW_UPDATE);
    assert_eq!((env.project_id, env.payload["id"].as_i64(), env.payload["status"].as_str()), (Some(f.project_id), Some(mine.id), Some(STATUS_ABORTED)));

    // 新方向里对话：既不写回原方向，也不写进绑定着别的 Pi 会话的那场
    wait_ready_for(s, f.other_id).await;
    turn(s, "【第1题】讲讲组件设计", "开始吧").await;
    let old = get(s, &format!("/api/interviews/{}?project_id={}", mine.id, f.project_id)).await;
    assert_eq!((old["status"].as_str(), messages_len(&old)), (Some(STATUS_ABORTED), 1));
    let untouched = get(s, &format!("/api/interviews/{theirs}?project_id={}", f.other_id)).await;
    assert_eq!((untouched["status"].as_str(), untouched["pi_session_id"].as_str(), messages_len(&untouched)), (Some(STATUS_ACTIVE), Some(f.session_id.as_str()), 0));
    let entries = audit(s, f.project_id).await;
    assert_eq!(entries.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["interview.create", "interview.abort"]);
    assert_eq!(entries[1].1, json!({ "reason": "project_switch", "asked": 1, "answered": 0 }));
}

#[tokio::test]
async fn pi_crash_keeps_the_interview_active_and_capture_resumes_after_restart() {
    if skip_without_node() {
        return;
    }
    let f = live().await;
    let s = &f.s;
    let mine = interviews::create(s, f.project_id, &create_input(f.job)).await.unwrap().summary;
    turn(s, "【第1题】讲讲所有权", "开始吧").await;
    wait_interview(s, f.project_id, mine.id, |d| d["asked"] == 1).await;

    // Agent 进程崩溃：面试保持 active，不写中止审计
    set_replies(s, &["   "]);
    s.pi.prompt(s, "[BossAgent 测试：boom]").await.unwrap();
    wait_pi_crashed(s).await;
    let d = get(s, &format!("/api/interviews/{}", mine.id)).await;
    assert_eq!((d["status"].as_str(), messages_len(&d)), (Some(STATUS_ACTIVE), 1));
    assert_eq!(audit(s, f.project_id).await.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["interview.create"]);

    // 重启后回到同一个会话：题号接着往下编
    s.pi.start_current(s).await.unwrap();
    assert_eq!(wait_status(s, PiStatus::Ready).await.session.unwrap().id.unwrap(), f.session_id);
    turn(s, "【第1题】讲讲 Tokio", ANSWER_1).await;
    let d = wait_interview(s, f.project_id, mine.id, |d| d["asked"] == 2 && messages_len(d) == 3).await;
    assert_eq!(rows(&d), vec!["interviewer/question/1/讲讲所有权".to_owned(), format!("candidate/answer/1/{ANSWER_1}"), "interviewer/question/2/讲讲 Tokio".to_owned()]);
}

#[tokio::test]
async fn quick_actions_prompt_the_interviewer_and_record_system_rows() {
    if skip_without_node() {
        return;
    }
    let f = live().await;
    let s = &f.s;
    let id = interviews::create(s, f.project_id, &create_input(f.job)).await.unwrap().summary.id;

    // kind 不合法 → 400；他方向 / 不存在 → 404
    for kind in ["bogus", "", "Hint"] {
        let (status, body) = interview_action(s, f.project_id, id, kind).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_REQUEST, Some("VALIDATION")), "{kind}");
    }
    let (status, body) = rest(s, Method::POST, &format!("/api/interviews/{id}/action"), Some(&json!({}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(interview_action(s, f.project_id, id + 1000, "hint").await.0, StatusCode::NOT_FOUND);
    assert_eq!(interview_action(s, f.other_id, id, "hint").await.0, StatusCode::NOT_FOUND);

    // 绑定在别的 Pi 会话上 → 409；还没有题目时提示 / 下一题 / 跳过 → 409
    let elsewhere = seed_active_interview(s, f.project_id, f.job, "pi-elsewhere").await;
    for kind in ["hint", "next", "skip", "finish"] {
        let (status, body) = interview_action(s, f.project_id, elsewhere, kind).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("ACTION_DISABLED")), "{kind}");
    }
    for kind in ["hint", "next", "skip"] {
        let (status, body) = interview_action(s, f.project_id, id, kind).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("ACTION_DISABLED")), "{kind}");
    }
    assert_eq!(messages_len(&get(s, &format!("/api/interviews/{id}")).await), 0);

    // 结束：没有前置条件，只发提示词、不写行；面试保持 active（完成要走 finish_interview 的确认）
    let mut rx = s.bus.subscribe();
    set_replies(s, &["   "]);
    let (status, body) = action_and_settle(s, f.project_id, id, "finish").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["status"].as_str(), body["data"]["asked"].as_i64()), (Some(STATUS_ACTIVE), Some(0)));
    let env = next_event(&mut rx, KIND_INTERVIEW_UPDATE);
    assert_eq!(env.payload, body["data"]);
    assert_eq!(last_user_text(s).await, interviews::PROMPT_FINISH);

    // 第 1 题
    turn(s, "【第1题】讲讲所有权", "开始吧").await;
    wait_interview(s, f.project_id, id, |d| d["asked"] == 1).await;

    // 提示：写一行系统消息（hint_count +1）；面试官随后的【提示】是 interviewer 行，不重复计数
    set_replies(s, &["【提示】想想 move 语义"]);
    let (status, body) = action_and_settle(s, f.project_id, id, "hint").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["hint_count"].as_i64(), Some(1));
    assert_eq!(last_user_text(s).await, interviews::PROMPT_HINT);
    let d = get(s, &format!("/api/interviews/{id}")).await;
    assert_eq!(rows(&d)[1..], ["system/hint/1/[BossAgent 面试：提示]", "interviewer/hint/1/想想 move 语义"]);

    // 下一题：不写行，面试官直接提出下一题
    set_replies(s, &["【第2题】讲讲 Tokio"]);
    let (status, body) = action_and_settle(s, f.project_id, id, "next").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(last_user_text(s).await, interviews::PROMPT_NEXT.replacen("{n}", "2", 1));
    let d = get(s, &format!("/api/interviews/{id}")).await;
    assert_eq!((d["asked"].as_i64(), messages_len(&d)), (Some(2), 4), "下一题不写系统消息");

    turn(s, "【点评】不错", "Tokio 是异步运行时").await;

    // 跳过：写一行系统消息（skip_count +1），不点评当前题，直接下一题
    set_replies(s, &["【第3题】讲讲 Redis"]);
    let (status, body) = action_and_settle(s, f.project_id, id, "skip").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["skip_count"].as_i64(), body["data"]["asked"].as_i64()), (Some(1), Some(2)));
    assert_eq!(last_user_text(s).await, interviews::PROMPT_SKIP.replacen("{n}", "3", 1));
    let d = get(s, &format!("/api/interviews/{id}")).await;
    assert_eq!(
        rows(&d),
        [
            "interviewer/question/1/讲讲所有权",
            "system/hint/1/[BossAgent 面试：提示]",
            "interviewer/hint/1/想想 move 语义",
            "interviewer/question/2/讲讲 Tokio",
            "candidate/answer/2/Tokio 是异步运行时",
            "interviewer/summary/2/不错",
            "system/skip/2/[BossAgent 面试：跳过]",
            "interviewer/question/3/讲讲 Redis",
        ]
    );
    assert_eq!((d["asked"].as_i64(), d["answered"].as_i64(), d["hint_count"].as_i64(), d["skip_count"].as_i64()), (Some(3), Some(1), Some(1), Some(1)));

    // 结束：只发提示词
    set_replies(s, &["【点评】今天先到这里"]);
    let (status, body) = action_and_settle(s, f.project_id, id, "finish").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["status"].as_str(), body["data"]["asked"].as_i64()), (Some(STATUS_ACTIVE), Some(3)));
    assert_eq!(last_user_text(s).await, interviews::PROMPT_FINISH);

    // Agent 正在输出 → 409 WRITE_IN_PROGRESS，刚写的系统行被撤回
    let collector = tokio::spawn({
        let s = s.clone();
        async move { collect_until_settled(&s).await }
    });
    set_replies(s, &["【点评】慢速回复"]);
    s.pi.prompt(s, "[BossAgent 测试：slow]").await.unwrap();
    wait_streaming(s).await;
    let (status, body) = interview_action(s, f.project_id, id, "hint").await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("WRITE_IN_PROGRESS")));
    assert_eq!(get(s, &format!("/api/interviews/{id}")).await["hint_count"], 1);
    collector.await.expect("collector");

    // 审计只记成功的动作
    let entries: Vec<Value> = audit(s, f.project_id).await.into_iter().filter(|(action, _)| action == "interview.action").map(|(_, detail)| detail).collect();
    assert_eq!(
        entries,
        [
            json!({ "kind": "finish", "asked": 0, "answered": 0 }),
            json!({ "kind": "hint", "asked": 1, "answered": 0 }),
            json!({ "kind": "next", "asked": 1, "answered": 0 }),
            json!({ "kind": "skip", "asked": 2, "answered": 1 }),
            json!({ "kind": "finish", "asked": 3, "answered": 1 }),
        ]
    );
}

#[tokio::test]
async fn to_suggestions_dispatches_a_pinned_prompt_and_writes_no_draft() {
    if skip_without_node() {
        return;
    }
    let f = live().await;
    let s = &f.s;
    let uri = |id: i64| format!("/api/interviews/{id}/to-suggestions");

    // 进行中 → 400；他方向 / 不存在 → 404
    let active = interviews::create(s, f.project_id, &create_input(f.job)).await.unwrap().summary;
    let (status, body) = rest(s, Method::POST, &uri(active.id), None).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_REQUEST, Some("VALIDATION")));
    for target in [format!("{}?project_id={}", uri(active.id), f.other_id), uri(active.id + 1000)] {
        let (status, body) = rest(s, Method::POST, &target, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{target}: {body}");
    }

    // 已完成但报告没有简历建议 → 400
    interviews::abort(s, f.project_id, active.id, "user").await.unwrap();
    let bare = interviews::create(s, f.project_id, &create_input(f.job)).await.unwrap().summary;
    let mut report = report_json(&[]);
    report["resume_suggestions"] = json!([]);
    interviews::finish(s, f.project_id, bare.id, &Report::from_json(&report).unwrap()).await.unwrap();
    let (status, body) = rest(s, Method::POST, &uri(bare.id), None).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_REQUEST, Some("VALIDATION")));

    // 已完成且报告有简历建议 → 发一条带岗位引用行的提示词；草案仍只能由 Agent 经 MCP 生成
    let done = interviews::create(s, f.project_id, &create_input(f.job)).await.unwrap().summary;
    add_messages(s, done.id, &TURNS).await;
    interviews::finish(s, f.project_id, done.id, &Report::from_json(&report_json(&[1, 2])).unwrap()).await.unwrap();

    // 别的 session 有 active 不挡；当前 session 有 active B 时，A 的 plain 提示词绝不能发出去污染 B 的回答
    seed_active_interview(s, f.project_id, f.job, "pi-elsewhere").await;
    let current = seed_active_interview(s, f.project_id, f.job, &f.session_id).await;
    add_messages(s, current, &[("interviewer", "question", 1, "讲讲所有权")]).await;
    let before_prompts = get(s, "/api/agent/messages").await["messages"].as_array().unwrap().len();
    let (status, body) = rest(s, Method::POST, &uri(done.id), None).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("ACTION_DISABLED")), "{body}");
    assert_eq!(get(s, "/api/agent/messages").await["messages"].as_array().unwrap().len(), before_prompts, "拒绝时不发送提示词");
    assert_eq!(rows(&get(s, &format!("/api/interviews/{current}")).await), ["interviewer/question/1/讲讲所有权"]);
    assert!(!audit(s, f.project_id).await.iter().any(|(action, _)| action == "interview.to_suggestions"), "拒绝不写成功审计");
    interviews::abort(s, f.project_id, current, "user").await.unwrap();

    // 已完成且报告有简历建议 → 发一条带岗位引用行的提示词；草案仍只能由 Agent 经 MCP 生成
    let (status, body) = rest(s, Method::POST, &uri(done.id), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"], json!({ "disposition": "dispatched" }));
    let expected = format!(
        "{}\n\n[岗位 #{}] 某公司 · Rust 开发 · 上海 · 15-25K",
        interviews::PROMPT_TO_SUGGESTIONS.replacen("{id}", &done.id.to_string(), 1),
        f.job
    );
    assert_eq!(last_user_text(s).await, expected);
    assert_eq!(suggestion_rows(s, f.project_id).await, 0);
    let entries = audit(s, f.project_id).await;
    assert_eq!(entries.last().unwrap(), &("interview.to_suggestions".to_owned(), json!({ "job_id": f.job, "suggestions": 1, "disposition": "started" })));

    // Agent 已不在面试所在方向的会话上 → 503
    let (status, body) = rest(s, Method::POST, &format!("/api/projects/{}/switch", f.other_id), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    wait_ready_for(s, f.other_id).await;
    let (status, body) = rest(s, Method::POST, &format!("{}?project_id={}", uri(done.id), f.project_id), None).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("PI_UNAVAILABLE")));
}

#[tokio::test]
async fn interview_update_reaches_the_agent_stream_and_replays_after_reconnect() {
    if skip_without_node() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let (listener, port) = common::mcp::bind().await;
    let s = mock_state_on(home.path(), "ready", port).await;
    copy_interview_extension(&s);
    let p = project(&s, "后端").await;
    let job = seed_job(&s, p.id, "j-1", "Rust 开发", "某公司").await;
    let srv = common::mcp::serve(home, s, listener);
    let s = &srv.state;
    s.pi.start_current(s).await.unwrap();
    wait_status(s, PiStatus::Ready).await;

    // 连接先给快照，之后逐条转发本方向的 interview.update
    let path = format!("/ws/agent?project_id={}", p.id);
    let mut ws = connect(port, &path, "test-token").await.unwrap();
    let first = recv_json(&mut ws).await;
    assert_eq!(first["kind"], json!(KIND_PI_STATE));
    let since = first["seq"].as_u64().unwrap();
    let id = interviews::create(s, p.id, &create_input(job)).await.unwrap().summary.id;
    let is_update = |env: &Value| env["kind"] == json!(KIND_INTERVIEW_UPDATE) && env["project_id"] == json!(p.id);
    let created = recv_until(&mut ws, &is_update).await;
    assert_eq!((created["payload"]["id"].as_i64(), created["payload"]["asked"].as_i64()), (Some(id), Some(0)));
    turn(s, "【第1题】讲讲所有权", "开始吧").await;
    let asked = recv_until(&mut ws, |env| is_update(env) && env["payload"]["asked"] == 1).await;
    assert!(asked["seq"].as_u64().unwrap() > created["seq"].as_u64().unwrap());

    // 重连：新连接的快照 seq 已是最新，之前的事件由 GET /api/agent/state?since= 补偿
    let mut again = connect(port, &path, "test-token").await.unwrap();
    let snapshot = recv_json(&mut again).await;
    assert_eq!((snapshot["kind"].as_str(), snapshot["seq"].as_u64()), (Some(KIND_PI_STATE), Some(s.bus.latest_seq())));
    let state = get(s, &format!("/api/agent/state?since={since}&project_id={}", p.id)).await;
    let updates: Vec<&Value> = state["events"].as_array().unwrap().iter().filter(|env| is_update(env)).collect();
    assert_eq!(updates.iter().map(|env| env["payload"]["asked"].as_i64().unwrap()).collect::<Vec<_>>(), [0, 1]);
    assert_eq!(state["events_complete"], true);
}

// ---------- S3：MCP 两段确认闭环（真实 /mcp + mock Pi） ----------

/// 一个带真实 `/mcp` 监听的 mock Pi 装配：`client` 持本方向的 Pi token，`other_client` 持备选方向的
/// （token 明文一并保留：Pi 重启后要验证它们已被撤销）。
struct Mcp {
    srv: Server,
    project_id: i64,
    other_id: i64,
    workspace_dir: String,
    job: i64,
    /// 装配时 Pi 所在的会话 id。
    session_id: String,
    token: String,
    other_token: String,
    client: Client,
    other_client: Client,
}

async fn mcp() -> Mcp {
    let home = tempfile::tempdir().unwrap();
    let (listener, port) = common::mcp::bind().await;
    let s = mock_state_on(home.path(), "ready", port).await;
    // 解析器要在 Pi 启动前就位（同 live）
    copy_interview_extension(&s);
    let p = project(&s, "后端").await;
    let other = project(&s, "前端").await;
    let job = seed_job(&s, p.id, "j-1", "Rust 开发", "某公司").await;
    let srv = common::mcp::serve(home, s, listener);
    let s = &srv.state;
    s.pi.start_current(s).await.unwrap();
    let session_id = wait_status(s, PiStatus::Ready).await.session.unwrap().id.unwrap();
    let (token, other_token) = (pi_token(s, p.id), pi_token(s, other.id));
    let client = common::mcp::connect(port, &token).await.unwrap();
    let other_client = common::mcp::connect(port, &other_token).await.unwrap();
    Mcp {
        srv,
        project_id: p.id,
        other_id: other.id,
        workspace_dir: p.workspace_dir,
        job,
        session_id,
        token,
        other_token,
        client,
        other_client,
    }
}

/// 持该 token 直接请求 `/mcp`：断言在鉴权层就被挡下（401 `UNAUTHORIZED`，未进入任何工具）。
async fn expect_unauthorized(port: u16, token: &str) {
    bossagent_backend::zhipin::http::ensure_crypto_provider();
    let res = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/mcp"))
        .bearer_auth(token)
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    let body: Value = res.json().await.unwrap();
    assert_eq!((status, body["code"].clone(), body["ok"].clone()), (401, json!("UNAUTHORIZED"), json!(false)), "撤销的 token 仍被接受：{body}");
}

/// `create_interview` 的调用参数（技术面 · 自适应 · 8 题，与 [`create_input`] 同一方案）；重放时带 `confirmation`。
fn create_args(job: i64, confirmation: Option<&str>) -> Value {
    let mut args = json!({ "job_id": job, "mode": "technical", "difficulty": "auto", "question_target": 8, "plan_json": plan_json(8) });
    if let Some(id) = confirmation {
        args["confirmation_id"] = json!(id);
    }
    args
}

/// `finish_interview` 的调用参数：`asked` 里每题一份点评；重放时带 `confirmation`。
fn finish_args(id: i64, asked: &[i32], confirmation: Option<&str>) -> Value {
    let mut args = json!({ "interview_id": id, "report_json": report_json(asked) });
    if let Some(ticket) = confirmation {
        args["confirmation_id"] = json!(ticket);
    }
    args
}

fn ticket_of(env: &Value) -> String {
    env["confirmationId"].as_str().expect("confirmationId").to_owned()
}

/// 调用工具并断言失败信封（`isError` + `code`；text 与 structuredContent 同一 JSON），返回信封。
async fn expect_code(client: &Client, name: &str, args: Value, code: &str) -> Value {
    let (is_error, env, text) = call(client, name, args.clone()).await;
    assert_eq!((is_error, env["code"].clone(), env["ok"].clone()), (Some(true), json!(code), json!(false)), "{name} {args}：{env}");
    assert_eq!(env, text, "text 与 structuredContent 是同一 JSON");
    env
}

/// UI 批准票据。
async fn approve(s: &AppState, ticket: &str) {
    let (status, body) = rest(s, Method::POST, &format!("/api/confirmations/{ticket}/approve"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// 走完整的创建闭环（预览 → UI 批准 → 原参数重放），返回面试 id。
async fn create_confirmed(client: &Client, s: &AppState, job: i64) -> i64 {
    let env = expect_code(client, "create_interview", create_args(job, None), "CONFIRMATION_REQUIRED").await;
    let ticket = ticket_of(&env);
    approve(s, &ticket).await;
    let (is_error, env, _) = call(client, "create_interview", create_args(job, Some(&ticket))).await;
    assert_eq!(is_error, Some(false), "{env}");
    env["data"]["id"].as_i64().unwrap()
}

/// 走完整的提交闭环，返回落库后的 `data`（与 REST 详情同形）。
async fn finish_confirmed(client: &Client, s: &AppState, id: i64, asked: &[i32]) -> Value {
    let env = expect_code(client, "finish_interview", finish_args(id, asked, None), "CONFIRMATION_REQUIRED").await;
    let ticket = ticket_of(&env);
    approve(s, &ticket).await;
    let (is_error, env, _) = call(client, "finish_interview", finish_args(id, asked, Some(&ticket))).await;
    assert_eq!(is_error, Some(false), "{env}");
    env["data"].clone()
}

/// 工作区 `interviews/` 下的条目数（报告落盘前应为 0）。
fn interview_files(f: &Mcp) -> usize {
    std::fs::read_dir(f.srv.dir.path().join(&f.workspace_dir).join("interviews")).map(|d| d.count()).unwrap_or(0)
}

/// 该方向审计里的动作名（按写入顺序）。
async fn audit_actions(s: &AppState, project_id: i64) -> Vec<String> {
    s.audit.list(Some(project_id), 50).await.unwrap().into_iter().map(|r| r.action).collect()
}

/// 里程碑退出标准（PRD §8）：经 MCP 两段确认创建 8 题技术面，问答由 Pi 事件流捕获（含一次提示、一次追问），
/// 再经两段确认提交报告——`asked == 8`，Markdown 含 8 段点评。
#[tokio::test]
async fn eight_question_technical_interview_yields_report() {
    if skip_without_node() {
        return;
    }
    let f = mcp().await;
    let (s, c) = (&f.srv.state, &f.client);
    let (pid, job) = (f.project_id, f.job);

    // 预览：签发 pending 票据，什么都不写；params 是不含逐题主题的方案摘要
    let env = expect_code(c, "create_interview", create_args(job, None), "CONFIRMATION_REQUIRED").await;
    assert_eq!((env["requiresConfirmation"].clone(), env["origin"].clone()), (json!(true), json!("agent")));
    assert!(env["expiresInSeconds"].as_i64().is_some_and(|n| n > 0) && env["nextStep"].as_str().is_some_and(|s| !s.is_empty()), "{env}");
    let preview = &env["preview"];
    assert_eq!(preview["action"], json!("create_interview"));
    assert_eq!(preview["title"], json!("开始技术面（8 题）"));
    assert_eq!(preview["target"], json!({ "project_id": pid, "name": "后端", "job_id": job, "title": "Rust 开发", "company": "某公司", "salary_text": "15-25K" }));
    let plan = plan_json(8);
    assert_eq!(
        preview["params"],
        json!({
            "job_id": job,
            "mode": "technical",
            "mode_label": "技术面",
            "difficulty": "auto",
            "difficulty_label": "自适应",
            "question_target": 8,
            "based_on_resume": true,
            "dimensions": plan["dimensions"],
        })
    );
    assert_eq!(
        preview["impact"],
        json!("岗位「某公司 · Rust 开发」开始技术面（自适应），计划 8 题，基于简历追问；5 个评估维度。面试绑定当前 Agent 会话，之后的问答自动记录，结束后由 Agent 生成报告（需再次确认）。")
    );
    assert_eq!(preview["warnings"], json!([]));
    let ticket = ticket_of(&env);
    let open = s.confirm.list_open(Some(pid));
    assert_eq!((open.len(), open[0].id.to_string(), open[0].job_id), (1, ticket.clone(), Some(job)));
    assert_eq!(get(s, "/api/interviews").await, json!([]), "预览不创建面试");

    // 未批准重放 → 409；参数变了 → 409 MISMATCH（预览里的 params 只是展示，重放必须用原参数）
    expect_code(c, "create_interview", create_args(job, Some(&ticket)), "CONFIRMATION_NOT_APPROVED").await;
    let mut changed = create_args(job, Some(&ticket));
    changed["plan_json"]["outline"][0]["topic"] = json!("换一个主题");
    let env = expect_code(c, "create_interview", changed, "CONFIRMATION_MISMATCH").await;
    assert_eq!(env["details"]["reason"], json!("params_changed"));

    // UI 批准 → 同参重放 → 创建：active、绑定当前会话，与 REST 详情同形，并发 interview.update
    approve(s, &ticket).await;
    let mut rx = s.bus.subscribe();
    let (is_error, env, _) = call(c, "create_interview", create_args(job, Some(&ticket))).await;
    assert_eq!(is_error, Some(false), "{env}");
    let id = env["data"]["id"].as_i64().unwrap();
    assert_eq!(
        (env["data"]["status"].clone(), env["data"]["pi_session_id"].clone(), env["data"]["asked"].as_i64(), env["data"]["answered"].as_i64(), env["data"]["question_target"].as_i64()),
        (json!(STATUS_ACTIVE), json!(f.session_id), Some(0), Some(0), Some(8))
    );
    assert_eq!(env["data"]["plan"]["dimensions"].as_array().unwrap().len(), 5);
    assert!(env["data"]["plan"].get("outline").is_none(), "创建结果不出 outline（Agent 用 get_interview 读）");
    assert!(env["data"]["report"].is_null());
    assert_eq!(env["data"], get(s, &format!("/api/interviews/{id}")).await, "与 REST 详情同形");
    let created = next_event(&mut rx, KIND_INTERVIEW_UPDATE);
    assert_eq!((created.project_id, created.payload["id"].clone(), created.payload["status"].clone()), (Some(pid), json!(id), json!(STATUS_ACTIVE)));
    drop(rx);

    // 一次性消费；同一会话再发起 → INTERVIEW_ACTIVE，不出票
    expect_code(c, "create_interview", create_args(job, Some(&ticket)), "CONFIRMATION_GONE").await;
    let env = expect_code(c, "create_interview", create_args(job, None), "INTERVIEW_ACTIVE").await;
    assert_eq!(env["message"], json!("当前 Agent 会话已有进行中的面试，请先结束或放弃它"));
    assert!(s.confirm.list_open(Some(pid)).is_empty());

    // 8 题：第 1 题用一次「提示」，第 2 题带一次追问；逐条落库
    turn(s, "我们开始吧，总共 8 题。", "开始吧").await;
    turn(s, "【第1题】讲讲所有权", "准备好了").await;
    turn(s, "【点评】不错", ANSWER_1).await;
    set_replies(s, &["【提示】想想 move 语义"]);
    let (status, body) = action_and_settle(s, pid, id, "hint").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    turn(s, "【第2题】讲讲 Tokio", "move 之后原变量不可用").await;
    turn(s, "【点评】可以【追问】工作窃取呢", "Tokio 是异步运行时").await;
    turn(s, "【第3题】讲讲 Redis", "从其他线程偷任务").await;
    turn(s, "【第4题】讲讲系统设计", "RDB 和 AOF").await;
    turn(s, "【第5题】讲讲 MySQL 索引", "限流用令牌桶").await;
    turn(s, "【第6题】讲讲分布式一致性", "B+ 树与最左前缀").await;
    turn(s, "【第7题】讲讲项目难点", "Raft 多数派").await;
    turn(s, "【第8题】讲讲团队协作", "订单幂等").await;
    turn(s, "【点评】今天到这里", "每周复盘").await;
    let d = wait_interview(s, pid, id, |d| d["answered"] == 8 && messages_len(d) == 25).await;
    assert_eq!((d["asked"].as_i64(), d["hint_count"].as_i64(), d["skip_count"].as_i64()), (Some(8), Some(1), Some(0)));
    let expected: Vec<String> = [
        "interviewer/summary/0/我们开始吧，总共 8 题。",
        "interviewer/question/1/讲讲所有权",
        "candidate/answer/1/{ANSWER_1}",
        "interviewer/summary/1/不错",
        "system/hint/1/[BossAgent 面试：提示]",
        "interviewer/hint/1/想想 move 语义",
        "candidate/answer/1/move 之后原变量不可用",
        "interviewer/question/2/讲讲 Tokio",
        "candidate/answer/2/Tokio 是异步运行时",
        "interviewer/summary/2/可以",
        "interviewer/followup/2/工作窃取呢",
        "candidate/answer/2/从其他线程偷任务",
        "interviewer/question/3/讲讲 Redis",
        "candidate/answer/3/RDB 和 AOF",
        "interviewer/question/4/讲讲系统设计",
        "candidate/answer/4/限流用令牌桶",
        "interviewer/question/5/讲讲 MySQL 索引",
        "candidate/answer/5/B+ 树与最左前缀",
        "interviewer/question/6/讲讲分布式一致性",
        "candidate/answer/6/Raft 多数派",
        "interviewer/question/7/讲讲项目难点",
        "candidate/answer/7/订单幂等",
        "interviewer/question/8/讲讲团队协作",
        "candidate/answer/8/每周复盘",
        "interviewer/summary/8/今天到这里",
    ]
    .iter()
    .map(|s| s.replace("{ANSWER_1}", ANSWER_1))
    .collect();
    assert_eq!(rows(&d), expected);

    // Agent 视图：带逐题主题与全部消息；列表与 REST 同形
    let (is_error, env, _) = call(c, "get_interview", json!({ "interview_id": id })).await;
    assert_eq!(is_error, Some(false), "{env}");
    let mut agent = env["data"].clone();
    assert_eq!(agent["plan"]["outline"].as_array().unwrap().len(), 8, "Agent 视图带逐题主题");
    agent["plan"].as_object_mut().unwrap().remove("outline");
    assert_eq!(agent, d, "除 outline 外与 REST 详情一致");
    let (is_error, env, _) = call(c, "list_interviews", json!({ "job_id": job, "status": "active" })).await;
    assert_eq!((is_error, env["data"]["items"].clone()), (Some(false), get(s, &format!("/api/interviews?job_id={job}&status=active")).await));

    // 报告预览：先过库内事实核对再出票；总分由服务端算（Agent 传的 total_score 不生效）；预览不结束面试、不写文件
    let mut args = finish_args(id, &[1, 2, 3, 4, 5, 6, 7, 8], None);
    args["report_json"]["total_score"] = json!(100);
    let env = expect_code(c, "finish_interview", args, "CONFIRMATION_REQUIRED").await;
    let preview = &env["preview"];
    assert_eq!(preview["action"], json!("finish_interview"));
    assert_eq!(preview["title"], json!(format!("提交面试报告 · 总分 {TOTAL} / 100")));
    assert_eq!(
        preview["target"],
        json!({ "project_id": pid, "name": "后端", "job_id": job, "title": "Rust 开发", "company": "某公司", "salary_text": "15-25K", "interview_id": id })
    );
    assert_eq!(
        preview["params"],
        json!({
            "interview_id": id,
            "total_score": TOTAL,
            "asked": 8,
            "answered": 8,
            "dimensions": [
                { "key": "rust_basics", "name": "Rust 基础", "weight": 30, "score": 4, "comment": "rust_basics 评语" },
                { "key": "concurrency", "name": "并发", "weight": 25, "score": 4, "comment": "concurrency 评语" },
                { "key": "storage", "name": "存储", "weight": 20, "score": 3, "comment": "storage 评语" },
                { "key": "system_design", "name": "系统设计", "weight": 15, "score": 5, "comment": "system_design 评语" },
                { "key": "soft_skills", "name": "沟通", "weight": 10, "score": 4, "comment": "soft_skills 评语" }
            ],
            "reviewed_questions": [1, 2, 3, 4, 5, 6, 7, 8],
            "jd_gaps": [
                { "jd_quote": QUOTE_JD, "status": "covered", "status_label": "已覆盖" },
                { "jd_quote": "有分布式系统设计经验", "status": "gap", "status_label": "有缺口" }
            ],
            "improvements": 1,
            "resume_suggestions": 1
        })
    );
    assert!(preview["params"].get("questions").is_none(), "预览不展示逐题全文");
    assert_eq!(
        preview["impact"],
        json!("结束岗位「某公司 · Rust 开发」的面试：已问 8 题（回答 8 题），逐题点评 8 条，JD 对照 2 条，改进建议 1 条，简历建议 1 条。报告（Markdown）写入工作区 interviews/ 目录。")
    );
    assert_eq!(
        preview["warnings"],
        json!(["报告含 1 条简历建议，结束后可在面试页「转入简历建议」", "提交后这场面试不再记录问答；如需再面一次请新建一场"])
    );
    let ticket = ticket_of(&env);
    assert_eq!(get(s, &format!("/api/interviews/{id}")).await["status"], STATUS_ACTIVE);
    assert_eq!(interview_files(&f), 0);

    // 未批准重放 → 409；批准后不带 total_score 重放（它不是票据参数）→ completed：Rust 算的总分、Markdown 含 8 段点评
    expect_code(c, "finish_interview", finish_args(id, &[1, 2, 3, 4, 5, 6, 7, 8], Some(&ticket)), "CONFIRMATION_NOT_APPROVED").await;
    approve(s, &ticket).await;
    let mut rx = s.bus.subscribe();
    let (is_error, env, _) = call(c, "finish_interview", finish_args(id, &[1, 2, 3, 4, 5, 6, 7, 8], Some(&ticket))).await;
    assert_eq!(is_error, Some(false), "{env}");
    let data = &env["data"];
    assert_eq!(
        (data["status"].clone(), data["total_score"].clone(), data["asked"].as_i64(), data["answered"].as_i64(), data["ended_at"].is_string()),
        (json!(STATUS_COMPLETED), json!(TOTAL), Some(8), Some(8), true)
    );
    let file_path = format!("{}/interviews/{id}-某公司-Rust 开发-report.md", f.workspace_dir);
    assert_eq!(data["report"]["file_path"], json!(file_path));
    let md = std::fs::read_to_string(f.srv.dir.path().join(&file_path)).unwrap();
    assert_eq!(md.lines().filter(|line| line.starts_with("### 第 ")).count(), 8, "{md}");
    for needle in ["- 实际题数：8 题（已回答 8 题）", "### 第 8 题　讲讲团队协作", "## 简历建议\n\n- 补充 Tokio 项目经历"] {
        assert!(md.contains(needle), "缺少 {needle:?}：\n{md}");
    }
    assert_eq!(data.clone(), get(s, &format!("/api/interviews/{id}")).await, "与 REST 详情同形");
    assert_eq!(interview_files(&f), 1);
    let finished = next_event(&mut rx, KIND_INTERVIEW_UPDATE);
    assert_eq!((finished.project_id, finished.payload["id"].as_i64(), finished.payload["status"].as_str(), finished.payload["total_score"].as_i64()), (Some(pid), Some(id), Some(STATUS_COMPLETED), Some(TOTAL)));

    // 一次性消费；已完成的面试不能再交 → ACTION_DISABLED，不出票
    expect_code(c, "finish_interview", finish_args(id, &[1, 2, 3, 4, 5, 6, 7, 8], Some(&ticket)), "CONFIRMATION_GONE").await;
    expect_code(c, "finish_interview", finish_args(id, &[1, 2, 3, 4, 5, 6, 7, 8], None), "ACTION_DISABLED").await;
    assert!(s.confirm.list_open(Some(pid)).is_empty());

    // 完成后同一会话可以再开一场：预览提示已有 1 场已完成的面试；不基于简历追问另有提示；同键新票据取代旧票据
    let env = expect_code(c, "create_interview", create_args(job, None), "CONFIRMATION_REQUIRED").await;
    assert_eq!(env["preview"]["warnings"], json!(["该岗位已有 1 场已完成的面试；新的一场单独记录，不影响旧报告"]));
    let superseded = ticket_of(&env);
    let mut args = create_args(job, None);
    args["plan_json"]["based_on_resume"] = json!(false);
    let env = expect_code(c, "create_interview", args, "CONFIRMATION_REQUIRED").await;
    assert_eq!(
        env["preview"]["warnings"],
        json!(["该岗位已有 1 场已完成的面试；新的一场单独记录，不影响旧报告", "本场不基于简历追问（based_on_resume = false）"])
    );
    assert_eq!(env["preview"]["params"]["based_on_resume"], json!(false));
    assert!(env["preview"]["impact"].as_str().unwrap().contains("计划 8 题；5 个评估维度"), "{}", env["preview"]["impact"]);
    let open = s.confirm.list_open(Some(pid));
    assert_eq!((open.len(), open[0].id.to_string()), (1, ticket_of(&env)));
    let env = expect_code(c, "create_interview", create_args(job, Some(&superseded)), "CONFIRMATION_GONE").await;
    assert_eq!(env["details"]["reason"], json!("superseded"));

    // 列表：全部（最新在前，带总分）；按状态过滤为空
    let (is_error, env, _) = call(c, "list_interviews", json!({})).await;
    assert_eq!((is_error, env["data"]["items"].as_array().unwrap().len(), env["data"]["items"][0]["total_score"].clone()), (Some(false), 1, json!(TOTAL)));
    let (is_error, env, _) = call(c, "list_interviews", json!({ "status": "active" })).await;
    assert_eq!((is_error, env["data"].clone()), (Some(false), json!({ "items": [] })));

    // 审计：创建 / 完成 / 快捷动作，以及票据的签发、批准、拒绝（取代）与消费
    let actions = audit_actions(s, pid).await;
    for action in ["interview.create", "interview.finish", "interview.action", "confirmation.issue", "confirmation.approve", "confirmation.reject", "confirmation.consume"] {
        assert!(actions.contains(&action.to_owned()), "缺少审计 {action}：{actions:?}");
    }
    assert_eq!(actions.iter().filter(|a| *a == "confirmation.consume").count(), 2, "创建一次、完成一次");
    assert_eq!(actions.iter().filter(|a| *a == "confirmation.issue").count(), 4, "预览即签发：创建 1 + 完成 1 + 完成后的两次创建预览");
}

/// AC-08-4：没有用户批准，`finish_interview` 不结束面试；用户拒绝后重放 410，原因随错误返回；新报告获批后才完成。
#[tokio::test]
async fn finish_without_approval_keeps_active_until_a_new_ticket_is_approved() {
    if skip_without_node() {
        return;
    }
    let f = mcp().await;
    let (s, c) = (&f.srv.state, &f.client);
    let id = create_confirmed(c, s, f.job).await;
    turn(s, "【第1题】讲讲所有权", "开始吧").await;
    turn(s, "【点评】不错", ANSWER_1).await;
    wait_interview(s, f.project_id, id, |d| d["answered"] == 1).await;

    // 预览不结束面试、不写文件；未批准的重放被拒，票据仍在等待
    let env = expect_code(c, "finish_interview", finish_args(id, &[1], None), "CONFIRMATION_REQUIRED").await;
    let ticket = ticket_of(&env);
    assert_eq!(env["preview"]["title"], json!(format!("提交面试报告 · 总分 {TOTAL} / 100")));
    assert_eq!(
        env["preview"]["warnings"],
        json!(["报告含 1 条简历建议，结束后可在面试页「转入简历建议」", "提交后这场面试不再记录问答；如需再面一次请新建一场"])
    );
    expect_code(c, "finish_interview", finish_args(id, &[1], Some(&ticket)), "CONFIRMATION_NOT_APPROVED").await;
    assert_eq!(s.confirm.list_open(Some(f.project_id)).len(), 1);

    // 用户拒绝 → 重放 410，原因随错误返回；面试仍在进行
    let (status, body) = rest(s, Method::POST, &format!("/api/confirmations/{ticket}/reject"), Some(&json!({ "reason": "还有题没问完" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let env = expect_code(c, "finish_interview", finish_args(id, &[1], Some(&ticket)), "CONFIRMATION_GONE").await;
    assert_eq!(env["details"]["reason"], json!("还有题没问完"));
    let d = get(s, &format!("/api/interviews/{id}")).await;
    assert_eq!((d["status"].as_str(), d["report"].is_null(), interview_files(&f)), (Some(STATUS_ACTIVE), true, 0));
    assert!(s.confirm.list_open(Some(f.project_id)).is_empty());
    let actions = audit_actions(s, f.project_id).await;
    assert_eq!(actions.iter().filter(|a| *a == "interview.finish").count(), 0, "拒绝不出完成审计");

    // 面试照常继续：面试官提出第 2 题、候选人作答；新报告、新票据获批后才结束
    turn(s, "【第2题】讲讲 Tokio", "谢谢").await;
    turn(s, "【点评】可以", "Tokio 是异步运行时").await;
    wait_interview(s, f.project_id, id, |d| d["answered"] == 2).await;
    let data = finish_confirmed(c, s, id, &[1, 2]).await;
    assert_eq!((data["status"].clone(), data["total_score"].as_i64(), data["asked"].as_i64()), (json!(STATUS_COMPLETED), Some(TOTAL), Some(2)));
}

/// AC-08-4：报告不合规时预览直接报错、不出票，面试保持 active、不写文件；预览与 consume 用同一套库内事实核对。
#[tokio::test]
async fn finish_preview_rejects_reports_that_break_the_rules_and_issues_no_ticket() {
    if skip_without_node() {
        return;
    }
    let f = mcp().await;
    let (s, c) = (&f.srv.state, &f.client);
    let id = create_confirmed(c, s, f.job).await;
    turn(s, "【第1题】讲讲所有权", "开始吧").await;
    turn(s, "【第2题】讲讲 Tokio", ANSWER_1).await;
    wait_interview(s, f.project_id, id, |d| d["asked"] == 2 && d["answered"] == 1).await;
    let located = |env: &Value| (env["details"]["field"].clone(), env["details"]["reason"].clone());

    // 形状错误：not_applicable 必须给原因
    let mut args = finish_args(id, &[1, 2], None);
    args["report_json"]["jd_gaps"][1]["status"] = json!("not_applicable");
    args["report_json"]["jd_gaps"][1].as_object_mut().unwrap().remove("reason");
    let env = expect_code(c, "finish_interview", args, "VALIDATION").await;
    assert_eq!(located(&env), (json!("report_json.jd_gaps[1].reason"), json!("missing")));

    // 维度与方案不一致
    let mut args = finish_args(id, &[1, 2], None);
    args["report_json"]["dimensions"].as_array_mut().unwrap().pop();
    let env = expect_code(c, "finish_interview", args, "VALIDATION").await;
    assert_eq!((located(&env), env["details"]["missing"].clone()), ((json!("report_json.dimensions"), json!("mismatch")), json!(["soft_skills"])));

    // 逐题点评与已问集合不一致：少一题、多一题都拒绝
    for asked in [vec![1], vec![1, 2, 3]] {
        let env = expect_code(c, "finish_interview", finish_args(id, &asked, None), "VALIDATION").await;
        assert_eq!(located(&env), (json!("report_json.questions"), json!("mismatch")), "{asked:?}");
    }
    let env = expect_code(c, "finish_interview", finish_args(id, &[1, 2, 3], None), "VALIDATION").await;
    assert_eq!((env["details"]["missing"].clone(), env["details"]["unexpected"].clone()), (json!([]), json!([3])));

    // JD 引用不在岗位 JD 里
    let mut args = finish_args(id, &[1, 2], None);
    args["report_json"]["jd_gaps"][0]["jd_quote"] = json!("熟悉 Kubernetes");
    let env = expect_code(c, "finish_interview", args, "VALIDATION").await;
    assert_eq!(located(&env), (json!("report_json.jd_gaps[0].jd_quote"), json!("not_in_jd")));

    // 证据：回答原文里没有这句；引用的档案项不在本方向（与已删除 / 未确认同样处理）
    let mut args = finish_args(id, &[1, 2], None);
    args["report_json"]["questions"][0]["weaknesses"][0]["evidence"][0]["quote"] = json!("这句回答里没有");
    let env = expect_code(c, "finish_interview", args, "EVIDENCE_MISSING").await;
    assert_eq!((located(&env), env["details"]["question_no"].clone()), ((json!("report_json.questions[0].weaknesses[0].evidence[0].quote"), json!("quote_not_in_answer")), json!(1)));
    let mut args = finish_args(id, &[1, 2], None);
    args["report_json"]["questions"][1]["weaknesses"][0]["evidence"] = json!([{ "source": "profile", "ref": "[P-999]" }]);
    let env = expect_code(c, "finish_interview", args, "EVIDENCE_CROSS_PROJECT").await;
    assert_eq!((env["details"]["reason"].clone(), env["details"]["profile_item_ids"].clone(), env["details"]["question_no"].clone()), (json!("other_project"), json!([999]), json!(2)));
    assert!(s.confirm.list_open(Some(f.project_id)).is_empty(), "非法报告不出票");

    // 预览到重放之间又问了一题：consume 时按 REV_CONFLICT 拒绝（票据一次性消费）
    let env = expect_code(c, "finish_interview", finish_args(id, &[1, 2], None), "CONFIRMATION_REQUIRED").await;
    let ticket = ticket_of(&env);
    approve(s, &ticket).await;
    turn(s, "【第3题】讲讲 Redis", "RDB 和 AOF").await;
    wait_interview(s, f.project_id, id, |d| d["asked"] == 3).await;
    let env = expect_code(c, "finish_interview", finish_args(id, &[1, 2], Some(&ticket)), "REV_CONFLICT").await;
    assert_eq!(env["details"]["reason"], json!("asked_changed"));
    assert!(s.confirm.list_open(Some(f.project_id)).is_empty(), "consume 失败也算一次性消费");

    // 全程不结束、不写文件；按新的已问集合重新出报告后照常完成
    let d = get(s, &format!("/api/interviews/{id}")).await;
    assert_eq!((d["status"].as_str(), d["report"].is_null(), interview_files(&f)), (Some(STATUS_ACTIVE), true, 0));
    let data = finish_confirmed(c, s, id, &[1, 2, 3]).await;
    assert_eq!((data["status"].clone(), data["asked"].as_i64()), (json!(STATUS_COMPLETED), Some(3)));
}

/// AC-08-7：同一方向的同一 Pi 会话至多一场进行中的面试——预览与 consume 各查一次，拒绝时不出票 / 不落库。
#[tokio::test]
async fn duplicate_active_interview_rejected_before_and_at_consume() {
    if skip_without_node() {
        return;
    }
    let f = mcp().await;
    let (s, c) = (&f.srv.state, &f.client);

    // 直接入库一场绑定在当前会话上的 active 面试：预览即拒绝、不出票；领域函数同样拒绝
    let seeded = seed_active_interview(s, f.project_id, f.job, &f.session_id).await;
    expect_code(c, "create_interview", create_args(f.job, None), "INTERVIEW_ACTIVE").await;
    assert!(s.confirm.list_open(Some(f.project_id)).is_empty());
    assert_eq!(interviews::create(s, f.project_id, &create_input(f.job)).await.err().unwrap().code, ErrorCode::InterviewActive);

    // 放弃它之后可以新建；绑定在别的 Pi 会话上的 active 面试不挡当前会话
    let (status, body) = rest(s, Method::POST, &format!("/api/interviews/{seeded}/abort"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let elsewhere = seed_active_interview(s, f.project_id, f.job, "pi-elsewhere").await;
    let env = expect_code(c, "create_interview", create_args(f.job, None), "CONFIRMATION_REQUIRED").await;
    let ticket = ticket_of(&env);
    approve(s, &ticket).await;

    // 批准之后、重放之前，当前会话上又出现一场 active 面试：consume 先消费票据，落库时再被拒绝
    let intruder = seed_active_interview(s, f.project_id, f.job, &f.session_id).await;
    expect_code(c, "create_interview", create_args(f.job, Some(&ticket)), "INTERVIEW_ACTIVE").await;
    assert!(s.confirm.list_open(Some(f.project_id)).is_empty(), "票据已一次性消费");
    assert_eq!(get(s, "/api/interviews").await.as_array().unwrap().len(), 3, "没有落新的面试");
    assert_eq!(messages_len(&get(s, &format!("/api/interviews/{intruder}")).await), 0);
    let actions = audit_actions(s, f.project_id).await;
    assert_eq!(actions.iter().filter(|a| *a == "confirmation.consume").count(), 1);
    assert!(!actions.iter().any(|a| a == "interview.create"), "落库失败不写创建审计");

    // 他方向的 token：Pi 不在该方向 → 503（会话检查先于岗位查找），不出票；跨方向岗位的 404 见 binds 测试
    expect_code(&f.other_client, "create_interview", create_args(f.job, None), "PI_UNAVAILABLE").await;
    assert!(s.confirm.list_open(Some(f.other_id)).is_empty());
    assert_eq!(get(s, &format!("/api/interviews/{elsewhere}")).await["status"], STATUS_ACTIVE, "绑定在别的会话上的那场不受影响");
}

/// 面试绑定的是 consume 时的当前 Pi 会话（不是预览时的）；Pi 不在该方向 → 503，岗位 / 面试不属 token 方向 → 404。
#[tokio::test]
async fn create_interview_binds_the_session_current_at_consume() {
    if skip_without_node() {
        return;
    }
    let f = mcp().await;
    let (s, c) = (&f.srv.state, &f.client);
    let env = expect_code(c, "create_interview", create_args(f.job, None), "CONFIRMATION_REQUIRED").await;
    let ticket = ticket_of(&env);

    // 预览之后新建 Pi 会话：重放时绑定新会话，捕获也跟着新会话走
    let (status, body) = rest(s, Method::POST, "/api/sessions", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let session_b = s.pi.snapshot().session.unwrap().id.unwrap();
    assert_ne!(session_b, f.session_id);
    approve(s, &ticket).await;
    let (is_error, env, _) = call(c, "create_interview", create_args(f.job, Some(&ticket))).await;
    assert_eq!(is_error, Some(false), "{env}");
    let id = env["data"]["id"].as_i64().unwrap();
    assert_eq!(env["data"]["pi_session_id"], json!(session_b));
    turn(s, "【第1题】讲讲所有权", "开始吧").await;
    wait_interview(s, f.project_id, id, |d| d["asked"] == 1).await;

    // 切到备选方向：这场面试按规则自动中止；Pi 换方向即重启，两个方向先前的 token 随之撤销（ADR-010）
    let (status, body) = rest(s, Method::POST, &format!("/api/projects/{}/switch", f.other_id), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    wait_ready_for(s, f.other_id).await;
    assert_eq!(get(s, &format!("/api/interviews/{id}?project_id={}", f.project_id)).await["status"], STATUS_ABORTED);
    expect_unauthorized(f.srv.port, &f.token).await;
    expect_unauthorized(f.srv.port, &f.other_token).await;

    // Pi 现在在备选方向：它的新 token 看不到本方向的岗位与面试（404）；给本方向再签一个 token 也已没有会话可绑定（503）
    let other = common::mcp::connect(f.srv.port, &pi_token(s, f.other_id)).await.unwrap();
    expect_code(&other, "create_interview", create_args(f.job, None), "NOT_FOUND").await;
    expect_code(&other, "get_interview", json!({ "interview_id": id }), "NOT_FOUND").await;
    expect_code(&other, "finish_interview", finish_args(id, &[1], None), "NOT_FOUND").await;
    assert_eq!(get(s, &format!("/api/interviews?project_id={}", f.other_id)).await, json!([]));
    let stale = common::mcp::connect(f.srv.port, &pi_token(s, f.project_id)).await.unwrap();
    expect_code(&stale, "create_interview", create_args(f.job, None), "PI_UNAVAILABLE").await;
}

/// 完成面试只认它绑定的当前 Pi 会话：预览就拒绝异会话；预览后绑定变化，consume 仍须重新拒绝。
#[tokio::test]
async fn finish_requires_the_bound_pi_session_at_preview_and_consume() {
    if skip_without_node() {
        return;
    }
    let f = mcp().await;
    let (s, c) = (&f.srv.state, &f.client);
    let elsewhere = seed_active_interview(s, f.project_id, f.job, "pi-elsewhere").await;
    expect_code(c, "finish_interview", finish_args(elsewhere, &[], None), "ACTION_DISABLED").await;
    assert!(s.confirm.list_open(Some(f.project_id)).is_empty(), "异会话预览不出票");

    let id = create_confirmed(c, s, f.job).await;
    let env = expect_code(c, "finish_interview", finish_args(id, &[], None), "CONFIRMATION_REQUIRED").await;
    let ticket = ticket_of(&env);
    approve(s, &ticket).await;
    // 模拟竞态/崩溃遗留造成的陈旧绑定：绕过正常会触发自动中止的 session switch。
    s.db.with_conn(move |c| c.execute("UPDATE interview_sessions SET pi_session_id = 'pi-previous' WHERE id = ?1", [id])).await.unwrap();
    expect_code(c, "finish_interview", finish_args(id, &[], Some(&ticket)), "ACTION_DISABLED").await;
    assert!(s.confirm.list_open(Some(f.project_id)).is_empty(), "票据仍一次性消费");

    let detail = get(s, &format!("/api/interviews/{id}")).await;
    assert_eq!((detail["status"].as_str(), detail["report"].is_null()), (Some(STATUS_ACTIVE), true));
    assert_eq!(interview_files(&f), 0, "异会话 consume 不写报告文件");
    assert!(!audit_actions(s, f.project_id).await.iter().any(|action| action == "interview.finish"));
}

// ---------- S6：剩余验收用例 ----------

/// 经 REST 新建一个手动来源的档案项（与 UI 同一入口，初始为待确认），返回 id。
async fn new_profile_item(s: &AppState, project_id: i64, label: &str) -> i64 {
    let (status, body) =
        rest(s, Method::POST, &format!("/api/profile/items?project_id={project_id}"), Some(&json!({ "kind": "skill", "label": label, "detail": { "note": "测试" }, "source": "manual" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"]["id"].as_i64().unwrap()
}

/// 报告里的档案证据对照库里的真实档案项（ARCH §7.10）：引用同方向尚未确认的档案项 → 422 `EVIDENCE_NOT_CONFIRMED`，
/// 定位到引用它的那一题、不出票；改为已确认的档案项后通过，`ref` 规范化为 `[P-n]` 并留在详情与 Markdown 里；
/// `to_confirm` 证据不要求引用。顺带核对 MCP `get_job` 的 `related.interviews` 与 REST 是同一份数据。
#[tokio::test]
async fn profile_evidence_is_checked_against_the_confirmed_items_of_the_project() {
    if skip_without_node() {
        return;
    }
    let f = mcp().await;
    let (s, c) = (&f.srv.state, &f.client);
    let id = create_confirmed(c, s, f.job).await;
    turn(s, "【第1题】讲讲所有权", "开始吧").await;
    turn(s, "【点评】可以", ANSWER_1).await;
    wait_interview(s, f.project_id, id, |d| d["answered"] == 1).await;

    // 档案项：一条留在待确认，一条已确认
    let (pending, confirmed) = (new_profile_item(s, f.project_id, "消息队列").await, new_profile_item(s, f.project_id, "Rust").await);
    let (status, body) = rest(s, Method::POST, &format!("/api/profile/items/confirm?project_id={}", f.project_id), Some(&json!({ "ids": [confirmed] }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // 引用未确认的档案项：预览即 422，带题号与档案项 id，不出票
    let mut args = finish_args(id, &[1], None);
    args["report_json"]["questions"][0]["weaknesses"][0]["evidence"] = json!([{ "source": "profile", "ref": format!("[P-{pending}]") }]);
    let env = expect_code(c, "finish_interview", args, "EVIDENCE_NOT_CONFIRMED").await;
    assert_eq!(
        (env["details"]["reason"].clone(), env["details"]["question_no"].clone(), env["details"]["profile_item_ids"].clone()),
        (json!("not_confirmed"), json!(1), json!([pending]))
    );
    assert!(s.confirm.list_open(Some(f.project_id)).is_empty());

    // 改为已确认的档案项（数字写法亦可）并加一条待确认证据：出票 → 批准 → 完成；证据按规范化后的形态回给 Agent 与 REST
    let report_args = |ticket: Option<&str>| {
        let mut args = finish_args(id, &[1], ticket);
        args["report_json"]["questions"][0]["weaknesses"][0]["evidence"] =
            json!([{ "source": "answer", "quote": "借用不转移所有权" }, { "source": "profile", "ref": confirmed }, { "source": "to_confirm" }]);
        args
    };
    let ticket = ticket_of(&expect_code(c, "finish_interview", report_args(None), "CONFIRMATION_REQUIRED").await);
    approve(s, &ticket).await;
    let (is_error, env, _) = call(c, "finish_interview", report_args(Some(&ticket))).await;
    assert_eq!(is_error, Some(false), "{env}");
    let evidence = json!([{ "source": "answer", "quote": "借用不转移所有权" }, { "source": "profile", "ref": format!("[P-{confirmed}]") }, { "source": "to_confirm" }]);
    assert_eq!((env["data"]["status"].clone(), env["data"]["report"]["questions"][0]["weaknesses"][0]["evidence"].clone()), (json!(STATUS_COMPLETED), evidence.clone()));
    assert_eq!(env["data"].clone(), get(s, &format!("/api/interviews/{id}")).await, "与 REST 详情同形");
    let md = std::fs::read_to_string(f.srv.dir.path().join(env["data"]["report"]["file_path"].as_str().unwrap())).unwrap();
    assert!(md.contains(&format!("（证据：回答原文「借用不转移所有权」；档案 [P-{confirmed}]；待确认）")), "{md}");

    // MCP get_job 与 REST 给同一份岗位关联摘要
    let (is_error, env, _) = call(c, "get_job", json!({ "job_id": f.job })).await;
    assert_eq!(is_error, Some(false), "{env}");
    let related = get(s, &format!("/api/jobs/{}/related", f.job)).await["interviews"].clone();
    assert_eq!((related.as_array().map(Vec::len), related[0]["id"].clone()), (Some(1), json!(id)));
    assert_eq!(env["data"]["related"]["interviews"], related);
}

/// AC-08-4：报告已获批但用户在 Agent 重放之前放弃了面试——重放不再写报告，票据一次性消费，面试保持 aborted、没有文件，
/// 也不出完成审计。
#[tokio::test]
async fn aborting_the_interview_invalidates_an_approved_report_ticket() {
    if skip_without_node() {
        return;
    }
    let f = mcp().await;
    let (s, c) = (&f.srv.state, &f.client);
    let id = create_confirmed(c, s, f.job).await;
    turn(s, "【第1题】讲讲所有权", "开始吧").await;
    turn(s, "【点评】可以", ANSWER_1).await;
    wait_interview(s, f.project_id, id, |d| d["answered"] == 1).await;
    let env = expect_code(c, "finish_interview", finish_args(id, &[1], None), "CONFIRMATION_REQUIRED").await;
    let ticket = ticket_of(&env);
    approve(s, &ticket).await;

    // 用户在批准之后、Agent 重放之前放弃面试（对话页横幅 / 面试页）
    let (status, body) = rest(s, Method::POST, &format!("/api/interviews/{id}/abort"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    expect_code(c, "finish_interview", finish_args(id, &[1], Some(&ticket)), "ACTION_DISABLED").await;
    assert!(s.confirm.list_open(Some(f.project_id)).is_empty(), "票据已一次性消费");
    let d = get(s, &format!("/api/interviews/{id}")).await;
    assert_eq!((d["status"].as_str(), d["report"].is_null(), interview_files(&f)), (Some(STATUS_ABORTED), true, 0));
    // 一回合里用户消息先于面试官回复到达：回答记在第 1 题，点评随后
    assert_eq!(
        rows(&d),
        ["interviewer/question/1/讲讲所有权".to_owned(), format!("candidate/answer/1/{ANSWER_1}"), "interviewer/summary/1/可以".to_owned()],
        "放弃后问答保留"
    );
    let actions = audit_actions(s, f.project_id).await;
    assert!(actions.contains(&"confirmation.consume".to_owned()) && !actions.iter().any(|a| a == "interview.finish"), "{actions:?}");
}
