//! 候选 REST（ARCH §9.2 / §10.7；PRD F-05-03）：加入 → 沿状态机推进到终态 → 移出 → 再次加入；非法迁移 / 未知状态 /
//! 终态新建 / 请求体不合法 → 400；备注保持 / 清空 / 超长；详情与关联带出 `candidate`；列表排序 / total / 筛选 / 游标；
//! 方向隔离；总线 `jobs.updated{reason:"candidate"}`；审计 `candidate.set / remove`。

mod common;

use axum::http::{Method, StatusCode};
use bossagent_backend::bus::{Envelope, KIND_JOBS_UPDATED};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::audit::{AuditRepo, AuditRow};
use common::jobs::{names, pct, seed};
use common::mcp::{Server, create_project_via_rest, rest, spawn_server};
use common::wait_pi_crashed;
use serde_json::{Value, json};

/// `PUT /api/jobs/:id/candidate`，当前方向。
async fn set(state: &AppState, job_id: i64, status: &str, note: Option<&str>) -> (StatusCode, Value) {
    let mut body = json!({ "status": status });
    if let Some(note) = note {
        body["note"] = json!(note);
    }
    rest(state, Method::PUT, &format!("/api/jobs/{job_id}/candidate"), Some(&body)).await
}

/// 列表筛选不会顺带查看详情，可安全观察 `is_new`。
async fn is_new(state: &AppState, job_id: i64) -> bool {
    let (status, body) = rest(state, Method::GET, "/api/jobs?is_new=1&limit=200", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"]["items"].as_array().unwrap().iter().any(|job| job["id"] == json!(job_id))
}

/// 候选列表里的岗位（`boss_job_id`）。
fn listed(body: &Value, ids: &std::collections::BTreeMap<&'static str, i64>) -> Vec<&'static str> {
    names(&body["data"], ids)
}

fn detail(row: &AuditRow) -> Value {
    serde_json::from_str(row.detail_json.as_deref().unwrap()).expect("audit detail is JSON")
}

#[tokio::test]
async fn candidates_move_along_the_state_machine() {
    let server: Server = spawn_server().await;
    let st = &server.state;
    let pid = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    let other = create_project_via_rest(st, "前端").await["id"].as_i64().unwrap();
    wait_pi_crashed(st).await;
    let ids = seed(st, pid).await;
    let foreign = seed(st, other).await;
    let (j1, j2, j3, j4, j5, j6) = (ids["j1"], ids["j2"], ids["j3"], ids["j4"], ids["j5"], ids["j6"]);
    let mut rx = st.bus.subscribe();

    // 还没有候选：列表为空，关联里的 candidate 为 null
    let (status, body) = rest(st, Method::GET, "/api/candidates", None).await;
    assert_eq!(
        (status, body["data"].clone()),
        (StatusCode::OK, json!({ "items": [], "next_cursor": null, "total": 0 }))
    );
    let (status, body) = rest(st, Method::GET, &format!("/api/jobs/{j1}/related"), None).await;
    assert_eq!((status, body["data"]["candidate"].clone()), (StatusCode::OK, Value::Null));

    // 加入 → 逐步推进到终态；创建时间不变
    let (status, body) = set(st, j1, "new", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let card = &body["data"];
    assert_eq!(
        (card["id"].as_i64(), card["title"].as_str(), card["company"].as_str(), card["boss_job_id"].as_str()),
        (Some(j1), Some("Rust 开发工程师"), Some("字节跳动"), Some("j1"))
    );
    assert_eq!((card["status"].as_str(), card["note"].clone()), (Some("new"), Value::Null));
    assert_eq!(card["created_at"], card["updated_at"]);
    assert!(!is_new(st, j1).await, "加入候选后不再是未处理的新岗位");
    let created_at = card["created_at"].as_str().unwrap().to_owned();
    for status in ["triaging", "shortlisted", "applied", "interviewing", "closed"] {
        let (code, body) = set(st, j1, status, None).await;
        assert_eq!((code, body["data"]["status"].as_str()), (StatusCode::OK, Some(status)), "{body}");
        assert_eq!(body["data"]["created_at"].as_str(), Some(created_at.as_str()), "{body}");
    }
    // 详情 / 关联带出候选
    let (status, body) = rest(st, Method::GET, &format!("/api/jobs/{j1}/related"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["data"]["candidate"]["status"].as_str(), body["data"]["candidate"]["note"].clone()),
        (Some("closed"), Value::Null)
    );
    let (status, body) = rest(st, Method::GET, &format!("/api/jobs/{j1}"), None).await;
    assert_eq!(
        (status, body["data"]["related"]["candidate"]["status"].clone()),
        (StatusCode::OK, json!("closed")),
        "{body}"
    );

    // 非法迁移：终态不可再变，details 列出可选值；未知状态
    let (status, body) = set(st, j1, "triaging", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["message"], json!("候选状态不能从 closed 直接变为 triaging"));
    assert_eq!(body["code"], json!("VALIDATION"));
    assert_eq!(
        body["details"],
        json!({ "field": "status", "reason": "illegal_transition", "from": "closed", "to": "triaging", "reachable": [] })
    );
    let (status, body) = set(st, j1, "hired", None).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_REQUEST, Some("VALIDATION")));
    assert!(body["message"].as_str().unwrap().contains("status 必须是"), "{body}");

    // 新建不能用终态：不入库
    let (status, body) = set(st, j2, "skipped", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["message"], json!("新加入的候选不能直接是 skipped"));
    assert_eq!(body["details"]["from"], Value::Null);
    assert_eq!(body["details"]["reachable"], json!(["new", "triaging", "shortlisted", "applied", "interviewing"]));
    let (status, body) = rest(st, Method::GET, &format!("/api/jobs/{j2}/related"), None).await;
    assert_eq!((status, body["data"]["candidate"].clone()), (StatusCode::OK, Value::Null), "{body}");
    assert!(is_new(st, j2).await, "校验失败不得清除新增标记");

    // 清零失败时，同一事务里的候选状态与备注也必须回滚
    st.db
        .with_conn_blocking(|c| {
            c.execute_batch(&format!(
                "CREATE TRIGGER test_fail_clear_is_new BEFORE UPDATE OF is_new ON jobs \
                 WHEN OLD.id = {j4} AND NEW.is_new = 0 BEGIN SELECT RAISE(FAIL, 'test clear failure'); END;"
            ))
        })
        .unwrap();
    let (status, body) = set(st, j4, "new", Some("不应落库")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    st.db.with_conn_blocking(|c| c.execute_batch("DROP TRIGGER test_fail_clear_is_new")).unwrap();
    let (_, body) = rest(st, Method::GET, &format!("/api/jobs/{j4}/related"), None).await;
    assert_eq!(body["data"]["candidate"], Value::Null);
    assert!(is_new(st, j4).await);

    // 不可跳级：状态保持不变
    let (status, body) = set(st, j3, "new", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = set(st, j3, "interviewing", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["message"], json!("候选状态不能从 new 直接变为 interviewing"));
    assert_eq!(body["details"]["reachable"], json!(["triaging"]));
    let (status, body) = rest(st, Method::GET, &format!("/api/jobs/{j3}/related"), None).await;
    assert_eq!((status, body["data"]["candidate"]["status"].clone()), (StatusCode::OK, json!("new")), "{body}");

    // 备注：首尾空白去掉；省略 = 保持；空白 = 清空；超长 / 控制字符 → 400 且不改记录
    let (status, body) = set(st, j3, "triaging", Some("  已投递，等反馈 ")).await;
    assert_eq!((status, body["data"]["note"].clone()), (StatusCode::OK, json!("已投递，等反馈")), "{body}");
    let (status, body) = set(st, j3, "triaging", None).await;
    assert_eq!((status, body["data"]["note"].clone()), (StatusCode::OK, json!("已投递，等反馈")), "{body}");
    let (status, body) = set(st, j3, "triaging", Some("   ")).await;
    assert_eq!(
        (status, body["data"]["note"].clone(), body["data"]["status"].as_str()),
        (StatusCode::OK, Value::Null, Some("triaging")),
        "{body}"
    );
    for bad in ["长".repeat(501), "a\nb".to_owned()] {
        let (status, body) = set(st, j3, "triaging", Some(&bad)).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_REQUEST, Some("VALIDATION")), "{body}");
        assert!(body["message"].as_str().unwrap().contains("note"), "{body}");
    }
    // 请求体不合法
    let (status, body) = rest(st, Method::PUT, &format!("/api/jobs/{j1}/candidate"), Some(&json!({}))).await;
    assert_eq!(
        (status, body["message"].as_str().unwrap().contains("请求体不合法")),
        (StatusCode::BAD_REQUEST, true),
        "{body}"
    );
    let (status, body) =
        rest(st, Method::PUT, &format!("/api/jobs/{j1}/candidate"), Some(&json!({ "status": 7 }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // 新建也可以直接是非终态的任一状态
    let (status, body) = set(st, j5, "shortlisted", None).await;
    assert_eq!((status, body["data"]["status"].as_str()), (StatusCode::OK, Some("shortlisted")), "{body}");
    let (status, body) = set(st, j6, "new", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // 列表：最近更新在前；total 与分页无关；游标翻页
    let (status, body) = rest(st, Method::GET, "/api/candidates", None).await;
    assert_eq!(
        (status, listed(&body, &ids), body["data"]["total"].as_i64(), body["data"]["next_cursor"].clone()),
        (StatusCode::OK, vec!["j6", "j5", "j3", "j1"], Some(4), Value::Null),
        "{body}"
    );
    assert_eq!(body["data"]["items"][0]["title"], json!("Python 开发"));
    let (status, page1) = rest(st, Method::GET, "/api/candidates?limit=2", None).await;
    assert_eq!(
        (status, listed(&page1, &ids), page1["data"]["total"].as_i64()),
        (StatusCode::OK, vec!["j6", "j5"], Some(4)),
        "{page1}"
    );
    let cursor = page1["data"]["next_cursor"].as_str().expect("next_cursor").to_owned();
    assert_eq!(cursor, format!("{}|{}", page1["data"]["items"][1]["updated_at"].as_str().unwrap(), j5));
    let (status, page2) =
        rest(st, Method::GET, &format!("/api/candidates?limit=2&cursor={}", pct(&cursor)), None).await;
    assert_eq!(
        (status, listed(&page2, &ids), page2["data"]["total"].as_i64(), page2["data"]["next_cursor"].clone()),
        (StatusCode::OK, vec!["j3", "j1"], Some(4), Value::Null),
        "{page2}"
    );
    // 状态筛选；空串 = 不过滤
    let (status, body) = rest(st, Method::GET, "/api/candidates?status=new", None).await;
    assert_eq!(
        (status, listed(&body, &ids), body["data"]["total"].as_i64()),
        (StatusCode::OK, vec!["j6"], Some(1)),
        "{body}"
    );
    let (status, body) = rest(st, Method::GET, "/api/candidates?status=triaging", None).await;
    assert_eq!(
        (status, listed(&body, &ids), body["data"]["total"].as_i64()),
        (StatusCode::OK, vec!["j3"], Some(1)),
        "{body}"
    );
    let (status, body) = rest(st, Method::GET, "/api/candidates?status=closed&limit=1", None).await;
    assert_eq!(
        (status, listed(&body, &ids), body["data"]["total"].as_i64()),
        (StatusCode::OK, vec!["j1"], Some(1)),
        "{body}"
    );
    let (status, body) = rest(st, Method::GET, "/api/candidates?status=", None).await;
    assert_eq!((status, body["data"]["total"].as_i64()), (StatusCode::OK, Some(4)), "{body}");
    for q in ["status=hired", "status=7", "limit=0", "limit=201", "cursor=x", "cursor=%7C3"] {
        let (status, body) = rest(st, Method::GET, &format!("/api/candidates?{q}"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{q} → {body}");
    }
    // 岗位库「仅候选」筛选与候选列表一致
    let (status, body) = rest(st, Method::GET, "/api/jobs?candidates_only=1&sort=latest", None).await;
    assert_eq!((status, body["data"]["total"].as_i64()), (StatusCode::OK, Some(4)), "{body}");

    // 404：岗位不存在 / 不是候选 / 非法 id；他方向的岗位在当前方向不可见
    let (status, body) = set(st, 999, "new", None).await;
    assert_eq!((status, body["message"].as_str()), (StatusCode::NOT_FOUND, Some("岗位不存在")));
    let (status, body) = rest(st, Method::DELETE, &format!("/api/jobs/{j2}/candidate"), None).await;
    assert_eq!((status, body["message"].as_str()), (StatusCode::NOT_FOUND, Some("该岗位不是候选")));
    let (status, _) = rest(st, Method::DELETE, "/api/jobs/999/candidate", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = rest(st, Method::PUT, "/api/jobs/abc/candidate", Some(&json!({ "status": "new" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = set(st, foreign["j1"], "new", None).await;
    assert_eq!((status, body["message"].as_str()), (StatusCode::NOT_FOUND, Some("岗位不存在")), "{body}");

    // 移出候选 → 关联为 null、列表消失；再移出 → 404；可以重新加入
    let (status, body) = rest(st, Method::DELETE, &format!("/api/jobs/{j3}/candidate"), None).await;
    assert_eq!((status, body["data"].clone()), (StatusCode::OK, json!({ "removed": true })), "{body}");
    let (status, body) = rest(st, Method::GET, &format!("/api/jobs/{j3}/related"), None).await;
    assert_eq!((status, body["data"]["candidate"].clone()), (StatusCode::OK, Value::Null), "{body}");
    let (status, body) = rest(st, Method::GET, "/api/candidates?status=triaging", None).await;
    assert_eq!((status, body["data"]["total"].as_i64()), (StatusCode::OK, Some(0)), "{body}");
    let (status, _) = rest(st, Method::DELETE, &format!("/api/jobs/{j3}/candidate"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = set(st, j3, "new", None).await;
    assert_eq!((status, body["data"]["status"].as_str()), (StatusCode::OK, Some("new")), "{body}");
    let (_, body) = rest(st, Method::GET, "/api/candidates", None).await;
    assert_eq!(listed(&body, &ids), vec!["j3", "j6", "j5", "j1"], "{body}");

    // 方向隔离：显式 project_id 在他方向加入；两边列表互不可见
    let (status, body) = rest(
        st,
        Method::PUT,
        &format!("/api/jobs/{}/candidate?project_id={other}", foreign["j2"]),
        Some(&json!({ "status": "triaging", "note": "他方向" })),
    )
    .await;
    assert_eq!(
        (status, body["data"]["status"].as_str(), body["data"]["project_id"].as_i64()),
        (StatusCode::OK, Some("triaging"), Some(other)),
        "{body}"
    );
    let (status, body) = rest(st, Method::GET, &format!("/api/candidates?project_id={other}"), None).await;
    assert_eq!(
        (status, listed(&body, &foreign), body["data"]["total"].as_i64()),
        (StatusCode::OK, vec!["j2"], Some(1)),
        "{body}"
    );
    let (status, body) = rest(st, Method::DELETE, &format!("/api/jobs/{j1}/candidate?project_id={other}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = rest(st, Method::GET, "/api/candidates", None).await;
    assert_eq!((status, body["data"]["total"].as_i64()), (StatusCode::OK, Some(4)), "{body}");

    // 总线：每次成功写入一条 jobs.updated{reason:"candidate"}，归属对应方向；失败的操作不发事件
    let mut events: Vec<Envelope> = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(env) if env.kind == KIND_JOBS_UPDATED => events.push(env),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert_eq!(events.len(), 15, "本方向 14 次 + 他方向 1 次");
    for (i, env) in events.iter().enumerate() {
        assert_eq!(
            env.payload,
            json!({ "reason": "candidate", "inserted": 0, "updated": 1, "rejected": 0 }),
            "{env:?}"
        );
        assert_eq!(env.project_id, Some(if i < 14 { pid } else { other }), "{env:?}");
    }

    // 审计：candidate.set / remove，详情记录迁移与备注是否变化（新的在前）
    let rows = st.db.with_conn_blocking(|c| AuditRepo::list(c, Some(pid), 100)).unwrap();
    let rows: Vec<_> = rows.into_iter().filter(|r| r.action.starts_with("candidate.")).collect();
    assert!(rows.iter().all(|r| r.result == "ok"), "失败的操作不审计");
    assert_eq!(
        (rows[0].action.as_str(), rows[0].target.clone(), detail(&rows[0])),
        (
            "candidate.set",
            Some(j3.to_string()),
            json!({ "job_id": j3, "from": null, "to": "new", "created": true, "note_changed": false })
        )
    );
    assert_eq!((rows[1].action.as_str(), detail(&rows[1])), ("candidate.remove", json!({ "job_id": j3 })));
    let sets: Vec<&AuditRow> = rows.iter().filter(|r| r.action == "candidate.set").collect();
    let targets: Vec<String> = sets.iter().map(|r| r.target.clone().unwrap()).collect();
    let expected: Vec<String> = ["j3", "j6", "j5", "j3", "j3", "j3", "j3", "j1", "j1", "j1", "j1", "j1", "j1"]
        .iter()
        .map(|k| ids[*k].to_string())
        .collect();
    assert_eq!(targets, expected);
    // j3 的几次写入（新的在前）：清空备注 / 省略备注 / 写备注 / 改状态
    let note = |r: &AuditRow| (detail(r)["note_changed"].clone(), detail(r)["from"].clone(), detail(r)["to"].clone());
    assert_eq!(note(sets[3]), (json!(true), json!("triaging"), json!("triaging")));
    assert_eq!(note(sets[4]), (json!(false), json!("triaging"), json!("triaging")));
    assert_eq!(note(sets[5]), (json!(true), json!("new"), json!("triaging")));
    assert_eq!(note(sets[6]), (json!(false), Value::Null, json!("new")));
    assert_eq!(note(sets[sets.len() - 1]), (json!(false), Value::Null, json!("new")));
    assert_eq!(note(sets[7]), (json!(false), json!("interviewing"), json!("closed")));
    let other_rows = st.db.with_conn_blocking(|c| AuditRepo::list(c, Some(other), 100)).unwrap();
    let other_actions: Vec<&str> =
        other_rows.iter().map(|r| r.action.as_str()).filter(|a| a.starts_with("candidate.")).collect();
    assert_eq!(other_actions, ["candidate.set"]);
}
