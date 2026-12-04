//! 求职画像摘要与岗位重评分（ARCH §7.8、§9.2、§9.3；ADR-013 方案 b；PRD §3.2、F-03-07）：
//! 摘要只含已确认项 · 确认 / 拒绝后全库重评（分数 / 置信度 / 门槛 / 理由码）· `jobs.updated{reason:rescore}` 与
//! `/ws/agent` 上的 `profile.updated{reason:rescore}` · 去抖窗口内多次变更合并 · 输入未变则跳过 · 审计 `profile.rescore`。

mod common;

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use bossagent_backend::bus::{Envelope, KIND_JOBS_UPDATED, KIND_PROFILE_UPDATED};
use bossagent_backend::profile::rescore::{AUDIT_RESCORE, RescoreOutcome};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::audit::AuditRepo;
use common::jobs;
use common::mcp::{Server, TOKEN, create_project_via_rest, rest, spawn_server};
use common::wait_pi_crashed;
use common::ws::{connect, recv_json};
use serde_json::{Value, json};
use tokio::sync::broadcast;

async fn summary(st: &AppState, project_id: i64) -> Value {
    let (status, body) = rest(st, Method::GET, &format!("/api/profile/summary?project_id={project_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"].clone()
}

/// `GET /api/jobs/:id` 的 `data`。
async fn detail(st: &AppState, id: i64) -> Value {
    let (status, body) = rest(st, Method::GET, &format!("/api/jobs/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"].clone()
}

fn codes(detail: &Value) -> Vec<&str> {
    detail["coarse_reasons"]["reason_codes"]
        .as_array()
        .expect("reason_codes")
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect()
}

/// 方向的 `profile.rescore` 审计明细（旧的在前）。
async fn rescore_audits(st: &AppState, project_id: i64) -> Vec<Value> {
    let rows = st.db.with_conn_blocking(move |c| AuditRepo::list(c, Some(project_id), 100)).unwrap();
    rows.into_iter()
        .filter(|r| r.action == AUDIT_RESCORE)
        .map(|r| serde_json::from_str(r.detail_json.as_deref().unwrap()).unwrap())
        .rev()
        .collect()
}

/// 取走总线上目前缓冲的全部事件（不等待）。
fn drain(rx: &mut broadcast::Receiver<Envelope>) -> Vec<Envelope> {
    let mut out = Vec::new();
    while let Ok(env) = rx.try_recv() {
        out.push(env);
    }
    out
}

/// 等到下一条 `kind` 且 `want` 为真的事件载荷（5 s）；其余事件丢弃。
async fn wait_for(rx: &mut broadcast::Receiver<Envelope>, kind: &'static str, want: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let env = tokio::time::timeout(remaining, rx.recv())
            .await
            .unwrap_or_else(|_| panic!("等待 {kind} 超时"))
            .expect("bus open");
        if env.kind == kind && want(&env.payload) {
            return env.payload;
        }
    }
}

fn is_rescore(payload: &Value) -> bool {
    payload["reason"] == json!("rescore")
}

#[tokio::test]
async fn confirmed_profile_rescores_all_jobs_after_debounce() {
    let server: Server = spawn_server().await;
    let st = &server.state;
    let pid = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    wait_pi_crashed(st).await;
    let (status, body) = rest(
        st,
        Method::PUT,
        &format!("/api/projects/{pid}/config"),
        Some(&json!({ "keywords": ["Rust"], "cities": { "上海": 101020100 } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids = jobs::seed(st, pid).await;

    // 基线：夹具的评分是覆写的假值，先按「无画像」归一（与入库评分一致）
    let baseline = bossagent_backend::profile::rescore::run_now(st, pid).await.unwrap();
    assert_eq!(baseline, RescoreOutcome { scored: 6, changed: 6, with_profile: false });
    assert_eq!(rescore_audits(st, pid).await, [json!({ "scored": 6, "changed": 6, "with_profile": false })]);

    // 没有已确认项 → 摘要为 null；岗位按无档案评分：置信度 low、理由码含 no_profile、门槛不比对
    assert_eq!(summary(st, pid).await, Value::Null);
    let j1 = detail(st, ids["j1"]).await;
    assert_eq!((j1["coarse_confidence"].as_str(), j1["fit_level"].as_str()), (Some("low"), Some("优先查看")));
    assert_eq!(
        (j1["coarse_reasons"]["experience"].as_str(), j1["coarse_reasons"]["education"].as_str()),
        (Some("unknown"), Some("unknown"))
    );
    assert!(codes(&j1).contains(&"no_profile"), "{j1}");

    // pending 项不进入画像：摘要仍为 null，重评无变化、不审计、不发事件
    let create = |kind: &str, label: &str, detail: Value| {
        let st = st.clone();
        let (kind, label) = (kind.to_owned(), label.to_owned());
        async move {
            let (status, out) = rest(
                &st,
                Method::POST,
                "/api/profile/items",
                Some(&json!({ "kind": kind, "label": label, "detail": detail })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{out}");
            out["data"]["id"].as_i64().unwrap()
        }
    };
    let rust = create("skill", "Rust", json!({ "category": "语言" })).await;
    let tokio_skill = create("skill", "Tokio", json!({})).await;
    let master =
        create("education", "某大学 · 硕士", json!({ "school": "某大学", "degree": "硕士", "major": "计算机" })).await;
    let job = create(
        "experience",
        "某公司 · 后端",
        json!({ "company": "某公司", "title": "后端工程师", "start": "2019-07", "end": "2024-06", "points": [] }),
    )
    .await;
    let cert = create("cert", "CET-6", json!({})).await;
    let mut bus = st.bus.subscribe();
    assert_eq!(
        st.rescore.flush(st).await.unwrap(),
        [(pid, RescoreOutcome { scored: 6, changed: 0, with_profile: false })]
    );
    assert_eq!(summary(st, pid).await, Value::Null);
    assert_eq!(rescore_audits(st, pid).await.len(), 1);
    assert!(drain(&mut bus).iter().all(|e| e.kind != KIND_JOBS_UPDATED && e.payload["reason"] != json!("rescore")));

    // 连续确认 4 项：去抖窗口内合并为一次全库重评（6 条全部变化：置信度 low → medium）
    let set_status = |action: &'static str, ids: &[i64]| {
        let st = st.clone();
        let ids = ids.to_vec();
        async move {
            let (status, out) =
                rest(&st, Method::POST, &format!("/api/profile/items/{action}"), Some(&json!({ "ids": ids }))).await;
            assert_eq!(status, StatusCode::OK, "{out}");
            out["data"].clone()
        }
    };
    for id in [rust, tokio_skill, master, job] {
        set_status("confirm", &[id]).await;
    }
    assert_eq!(
        st.rescore.flush(st).await.unwrap(),
        [(pid, RescoreOutcome { scored: 6, changed: 6, with_profile: true })]
    );

    // 摘要：技能两项、年限 5.0（60 个月）、最高学历硕士
    assert_eq!(
        summary(st, pid).await,
        json!({
            "counts": { "pending": 1, "confirmed": 4, "rejected": 0 },
            "skills": ["Rust", "Tokio"],
            "years": 5.0,
            "education": { "level": 4, "label": "硕士" },
            "source_item_ids": [rust, tokio_skill, master, job]
        })
    );

    // 事件：4 条确认的 profile.updated + 重评的 profile.updated / jobs.updated 各一条
    let events = drain(&mut bus);
    let jobs_events: Vec<&Envelope> = events.iter().filter(|e| e.kind == KIND_JOBS_UPDATED).collect();
    assert_eq!(jobs_events.len(), 1, "{events:?}");
    assert_eq!(
        (jobs_events[0].project_id, jobs_events[0].payload.clone()),
        (Some(pid), json!({ "reason": "rescore", "inserted": 0, "updated": 6, "rejected": 0 }))
    );
    let rescored: Vec<&Envelope> =
        events.iter().filter(|e| e.kind == KIND_PROFILE_UPDATED && is_rescore(&e.payload)).collect();
    assert_eq!(rescored.len(), 1, "{events:?}");
    assert_eq!(
        (rescored[0].project_id, rescored[0].payload.clone()),
        (Some(pid), json!({ "reason": "rescore", "counts": { "pending": 1, "confirmed": 4, "rejected": 0 } }))
    );

    // 岗位：技能覆盖 + 年限 / 学历门槛全部进入评分，置信度 medium
    for (name, score, fit) in [
        ("j1", 5.0, "优先查看"),
        ("j2", 3.0, "可以看看"),
        ("j3", 5.0, "优先查看"),
        ("j4", 3.0, "可以看看"),
        ("j5", 4.0, "优先查看"),
        ("j6", 3.0, "可以看看"),
    ] {
        let d = detail(st, ids[name]).await;
        assert_eq!(
            (
                d["coarse_score"].as_f64(),
                d["coarse_confidence"].as_str(),
                d["fit_level"].as_str(),
                d["coarse_reasons"]["experience"].as_str(),
                d["coarse_reasons"]["education"].as_str()
            ),
            (Some(score), Some("medium"), Some(fit), Some("matched"), Some("matched")),
            "{name}: {d}"
        );
        let codes = codes(&d);
        assert!(!codes.contains(&"no_profile") && !codes.contains(&"incomplete_job_info"), "{name}: {codes:?}");
    }
    let j1 = detail(st, ids["j1"]).await;
    assert_eq!(
        (j1["coarse_reasons"]["required_years"].as_f64(), j1["coarse_reasons"]["required_education"].as_i64()),
        (Some(3.0), Some(3))
    );
    assert!(codes(&j1).contains(&"profile_keyword_match") && codes(&j1).contains(&"target_keyword_hit"), "{j1}");
    let j2 = detail(st, ids["j2"]).await;
    assert_eq!(j2["coarse_reasons"]["matched_terms"], json!([]));
    assert_eq!(j2["coarse_reasons"]["missing_terms"], json!(["Go", "MySQL"]));

    // 去抖任务在窗口结束后醒来：无事可做（没有第二次重评）
    tokio::time::sleep(Duration::from_millis(650)).await;
    assert_eq!(rescore_audits(st, pid).await.len(), 2);
    assert_eq!(rescore_audits(st, pid).await[1], json!({ "scored": 6, "changed": 6, "with_profile": true }));
    assert!(drain(&mut bus).iter().all(|e| !is_rescore(&e.payload)));

    // 真实去抖路径：拒绝「硕士」后不手动 flush，等去抖窗口过去 → 学历不再比对：4 条岗位的分数 / 等级变化，
    // j1 分数不变但门槛 / 理由码跟上 → 共 5 条写回；j3 学历「不限」与档案无关，不写回
    let mut ws = connect(server.port, &format!("/ws/agent?project_id={pid}"), TOKEN).await.expect("connect");
    assert_eq!(recv_json(&mut ws).await["kind"], json!("pi.state"));
    drain(&mut bus);
    set_status("reject", &[master]).await;
    // 重评先发 profile.updated（档案页刷新摘要），再发 jobs.updated（岗位页刷新列表）
    let counts = wait_for(&mut bus, KIND_PROFILE_UPDATED, is_rescore).await;
    assert_eq!(counts, json!({ "reason": "rescore", "counts": { "pending": 1, "confirmed": 3, "rejected": 1 } }));
    let updated = wait_for(&mut bus, KIND_JOBS_UPDATED, is_rescore).await;
    assert_eq!(updated, json!({ "reason": "rescore", "inserted": 0, "updated": 5, "rejected": 0 }));
    // 同样到达 `/ws/agent`：先拒绝、后重评
    let mut reasons = Vec::new();
    loop {
        let frame = recv_json(&mut ws).await;
        assert!(
            frame["kind"] == json!("profile.updated") || frame["kind"] == json!("jobs.updated"),
            "unexpected frame {frame}"
        );
        if frame["kind"] == json!("profile.updated") {
            reasons.push(frame["payload"]["reason"].as_str().unwrap().to_owned());
        }
        if frame["kind"] == json!("jobs.updated") && frame["payload"]["reason"] == json!("rescore") {
            assert_eq!(frame["payload"]["updated"], json!(5));
            break;
        }
    }
    assert_eq!(reasons, ["reject", "rescore"]);

    assert_eq!(summary(st, pid).await["education"], Value::Null);
    for (name, score, fit) in
        [("j2", 2.3, "低相关"), ("j4", 2.3, "低相关"), ("j5", 3.7, "可以看看"), ("j6", 2.3, "低相关")]
    {
        let d = detail(st, ids[name]).await;
        assert_eq!(
            (d["coarse_score"].as_f64(), d["fit_level"].as_str(), d["coarse_reasons"]["education"].as_str()),
            (Some(score), Some(fit), Some("unknown")),
            "{name}: {d}"
        );
        assert!(codes(&d).contains(&"education_unknown"), "{name}: {d}");
    }
    // j1：分数 / 等级不变，学历门槛从匹配变为未知
    let j1 = detail(st, ids["j1"]).await;
    assert_eq!(
        (
            j1["coarse_score"].as_f64(),
            j1["fit_level"].as_str(),
            j1["coarse_confidence"].as_str(),
            j1["coarse_reasons"]["education"].as_str()
        ),
        (Some(5.0), Some("优先查看"), Some("medium"), Some("unknown"))
    );
    assert!(codes(&j1).contains(&"education_unknown"), "{j1}");
    // j3：学历「不限」不依赖档案 → 评分四列都没变
    let j3 = detail(st, ids["j3"]).await;
    assert_eq!(
        (
            j3["coarse_score"].as_f64(),
            j3["fit_level"].as_str(),
            j3["coarse_reasons"]["education"].as_str(),
            j3["coarse_reasons"]["required_education"].as_i64()
        ),
        (Some(5.0), Some("优先查看"), Some("matched"), Some(0))
    );
    assert!(!codes(&j3).contains(&"education_unknown"), "{j3}");
    assert_eq!(
        rescore_audits(st, pid).await,
        [
            json!({ "scored": 6, "changed": 6, "with_profile": false }),
            json!({ "scored": 6, "changed": 6, "with_profile": true }),
            json!({ "scored": 6, "changed": 5, "with_profile": true })
        ]
    );

    // 输入未变的变更（确认一个不贡献画像的证书项）：重评跳过，不审计、不发事件
    drain(&mut bus);
    set_status("confirm", &[cert]).await;
    assert_eq!(
        st.rescore.flush(st).await.unwrap(),
        [(pid, RescoreOutcome { scored: 0, changed: 0, with_profile: true })]
    );
    assert_eq!(rescore_audits(st, pid).await.len(), 3);
    assert!(drain(&mut bus).iter().all(|e| !is_rescore(&e.payload)));
    assert_eq!(summary(st, pid).await["counts"], json!({ "pending": 0, "confirmed": 4, "rejected": 1 }));

    // 方向隔离与不存在的方向
    let other = common::project(st, "前端").await;
    assert_eq!(summary(st, other.id).await, Value::Null);
    let (status, _) = rest(st, Method::GET, "/api/profile/summary?project_id=999", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
