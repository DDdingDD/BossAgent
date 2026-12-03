//! 任务 REST 与启动对账（ARCH §9.2、§12.5）：当前 / 历史 / 日志增量 / 事件补偿 / 停止幂等与 409、
//! 上次进程遗留任务判失败并审计、通知。
//!
//! 任务经 `launch_fake_task` 走真实的入队时序占住串行槽位，不依赖 sidecar 与浏览器。

mod common;

use axum::http::{Method, StatusCode};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::tasks::{TaskRepo, ERROR_ORPHANED};
use bossagent_backend::tasks::events::{KIND_TASK_LOG, KIND_TASK_UPDATE};
use bossagent_backend::tasks::queue::{TaskKind, TaskStatus};
use bossagent_backend::tasks::service;
use bossagent_backend::util::now_iso;
use common::mcp::{create_project_via_rest, rest, spawn_server};
use common::{finish_fake_task, launch_fake_task, next_task_event};
use serde_json::{json, Value};

/// (target, detail_json)——按 action 过滤，id 正序。
async fn audit_rows(state: &AppState, action: &str) -> Vec<(Option<String>, String)> {
    let action = action.to_owned();
    state
        .db
        .with_conn(move |c| {
            let mut stmt = c.prepare("SELECT target, detail_json FROM audit_log WHERE action = ?1 ORDER BY id")?;
            let rows = stmt.query_map([action], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn reconcile_orphans_fails_leftover_tasks_and_notifies() {
    let server = spawn_server().await;
    let st = &server.state;
    let p1 = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    let p2 = create_project_via_rest(st, "前端").await["id"].as_i64().unwrap();

    // 上次进程遗留：queued / running / stopping 各一条，另有一条已完成
    let ts = now_iso();
    let ids = st
        .db
        .with_conn(move |c| {
            let mut ids = Vec::new();
            for (pid, status) in [(p1, "queued"), (p2, "running"), (p1, "stopping"), (p2, "done")] {
                let id = TaskRepo::insert(c, pid, "collection", "{}", None, Some(&ts))?;
                TaskRepo::set_status(c, id, status)?;
                ids.push(id);
            }
            Ok(ids)
        })
        .await
        .unwrap();
    let mut rx = st.task_events.subscribe();

    let views = service::reconcile_orphans(st).await.unwrap();
    assert_eq!(views.iter().map(|v| v.id).collect::<Vec<_>>(), ids[..3], "只处理活动行，按 id 顺序");
    for v in &views {
        assert_eq!(v.status, "failed");
        assert_eq!(v.error_code.as_deref(), Some(ERROR_ORPHANED));
        assert!(v.error_message.as_deref().is_some_and(|m| m.contains("重启")), "{v:?}");
        assert!(v.finished_at.is_some());
    }
    assert_eq!((views[0].project_name.as_str(), views[1].project_name.as_str()), ("后端", "前端"));
    // 通知：每条一个 task.update，status / payload 与视图一致
    for id in &ids[..3] {
        let env = next_task_event(&mut rx, KIND_TASK_UPDATE).await;
        assert_eq!(env.task_id, Some(*id));
        assert_eq!(env.status.as_deref(), Some("failed"));
        assert_eq!(env.payload["error_code"], json!(ERROR_ORPHANED));
    }
    // 审计：逐条记录，detail 带 kind 与 error_code
    let rows = audit_rows(st, service::AUDIT_ORPHANED).await;
    assert_eq!(rows.iter().map(|r| r.0.clone().unwrap()).collect::<Vec<_>>(), ids[..3].iter().map(|i| i.to_string()).collect::<Vec<_>>());
    for row in &rows {
        let detail: Value = serde_json::from_str(&row.1).unwrap();
        assert_eq!(detail["kind"], json!("collection"));
        assert_eq!(detail["error_code"], json!(ERROR_ORPHANED));
    }
    // 已完成行不动；二次对账无事可做
    let done = service::require_task(st, ids[3]).await.unwrap();
    assert_eq!((done.status.as_str(), done.error_code.as_deref()), ("done", None));
    assert!(service::reconcile_orphans(st).await.unwrap().is_empty());
    assert_eq!(audit_rows(st, service::AUDIT_ORPHANED).await.len(), 3);
    // 历史接口：id 倒序，失败行带 error_code
    let (status, body) = rest(st, Method::GET, "/api/tasks", None).await;
    assert_eq!(status, StatusCode::OK);
    let items = body["data"]["items"].as_array().unwrap();
    assert_eq!(items.iter().map(|i| i["id"].as_i64().unwrap()).collect::<Vec<_>>(), vec![ids[3], ids[2], ids[1], ids[0]]);
    assert_eq!(items[1]["status"], json!("failed"));
    assert_eq!(items[3]["error_code"], json!(ERROR_ORPHANED));
}

#[tokio::test]
async fn rest_exposes_current_history_logs_and_events() {
    let server = spawn_server().await;
    let st = &server.state;
    let pid = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();

    // 空闲：task = null；历史为空
    let (status, body) = rest(st, Method::GET, "/api/tasks/current", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["data"]["task"].is_null());
    assert!(body["data"]["latest_seq"].is_u64());
    // 当前方向的登录状态视图：从未登录 → missing；无已登记 Chrome → browser null
    assert_eq!(body["data"]["login_state"]["status"], json!("missing"));
    assert_eq!(body["data"]["login_state"]["project_id"], json!(pid));
    assert!(body["data"]["login_state"]["browser"].is_null());
    let (status, body) = rest(st, Method::GET, "/api/tasks", None).await;
    assert_eq!((status, body["data"]["items"].clone()), (StatusCode::OK, json!([])));
    let since = st.task_events.latest_seq();

    let (_slot, _cancel, row) = launch_fake_task(st, pid, TaskKind::Login).await;

    // 当前：实时状态 running、方向名、相对 HOME 的日志路径
    let (status, body) = rest(st, Method::GET, "/api/tasks/current", None).await;
    assert_eq!(status, StatusCode::OK);
    let task = &body["data"]["task"];
    assert_eq!(task["id"], json!(row.id));
    assert_eq!(task["kind"], json!("login"));
    assert_eq!(task["status"], json!("running"));
    assert_eq!(task["project_id"], json!(pid));
    assert_eq!(task["project_name"], json!("后端"));
    assert_eq!(task["log_path"], json!(format!("projects/p_{pid}/logs/tasks/{}.log", row.id)));
    assert_eq!(task["params"], json!({}));
    assert_eq!(task["progress"]["keyword_total"], json!(0));
    assert!(task["finished_at"].is_null());
    assert_eq!(body["data"]["latest_seq"], json!(st.task_events.latest_seq()));

    // 历史：limit 边界 400；project_id 过滤；id 倒序
    for query in ["limit=0", "limit=101", "limit=abc"] {
        let (status, body) = rest(st, Method::GET, &format!("/api/tasks?{query}"), None).await;
        assert_eq!((status, body["code"].clone()), (StatusCode::BAD_REQUEST, json!("VALIDATION")), "{query}");
    }
    let (status, body) = rest(st, Method::GET, &format!("/api/tasks?project_id={pid}&limit=5"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(body["data"]["items"][0]["id"], json!(row.id));
    let (status, body) = rest(st, Method::GET, "/api/tasks?project_id=abc", None).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::BAD_REQUEST, json!("VALIDATION")));
    let (status, body) = rest(st, Method::GET, &format!("/api/tasks/{}", row.id), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["status"], json!("running"));
    let (status, body) = rest(st, Method::GET, "/api/tasks/9999", None).await;
    assert_eq!((status, body["code"].clone()), (StatusCode::NOT_FOUND, json!("NOT_FOUND")));

    // 日志：追加两行 → 全量 / 增量 / 限流 / 非法 since；文件同步落盘
    let file = st.paths.home.join(row.log_path.as_deref().unwrap());
    service::append_log(st, row.id, pid, Some(&file), "info", "打开登录页", None, None);
    service::append_log(st, row.id, pid, Some(&file), "warn", "等待扫码", Some("Rust"), Some("上海"));
    let (status, body) = rest(st, Method::GET, &format!("/api/tasks/{}/logs", row.id), None).await;
    assert_eq!(status, StatusCode::OK);
    let data = &body["data"];
    assert_eq!(data["task_id"], json!(row.id));
    let lines = data["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["n"], json!(1));
    assert_eq!(lines[0]["level"], json!("info"));
    assert_eq!(lines[0]["message"], json!("打开登录页"));
    assert_eq!(lines[1]["n"], json!(2));
    assert_eq!(lines[1]["keyword"], json!("Rust"));
    assert_eq!(lines[1]["city"], json!("上海"));
    assert_eq!(data["next_since"], json!(2));
    assert_eq!(data["eof"], json!(true));
    let (status, body) = rest(st, Method::GET, &format!("/api/tasks/{}/logs?since=1", row.id), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["lines"].as_array().unwrap().len(), 1);
    assert_eq!(body["data"]["lines"][0]["n"], json!(2));
    assert_eq!(body["data"]["eof"], json!(true));
    let (status, body) = rest(st, Method::GET, &format!("/api/tasks/{}/logs?limit=1", row.id), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["lines"].as_array().unwrap().len(), 1);
    assert_eq!(body["data"]["next_since"], json!(1));
    assert_eq!(body["data"]["eof"], json!(false));
    for query in ["since=abc", "limit=0"] {
        let (status, _) = rest(st, Method::GET, &format!("/api/tasks/{}/logs?{query}", row.id), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
    }
    let (status, _) = rest(st, Method::GET, "/api/tasks/9999/logs", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(text.lines().count(), 2, "文件保存全部日志行：{text}");
    assert!(text.contains("等待扫码"));

    // 事件补偿：入队 queued → running → 两条 log，按序、完整
    let (status, body) = rest(st, Method::GET, &format!("/api/tasks/events?since={since}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let events = body["data"]["events"].as_array().unwrap();
    let kinds: Vec<&str> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, vec![KIND_TASK_UPDATE, KIND_TASK_UPDATE, KIND_TASK_LOG, KIND_TASK_LOG]);
    assert_eq!(events[0]["payload"]["status"], json!("queued"));
    assert_eq!(events[1]["payload"]["status"], json!("running"));
    assert_eq!(events[2]["payload"]["n"], json!(1));
    assert_eq!(events[3]["payload"]["n"], json!(2));
    // 信封 status 必带：与任务当时的实时状态一致
    let statuses: Vec<&str> = events.iter().map(|e| e["status"].as_str().unwrap()).collect();
    assert_eq!(statuses, vec!["queued", "running", "running", "running"]);
    for env in events {
        assert_eq!(env["task_id"], json!(row.id));
        assert_eq!(env["project_id"], json!(pid));
        assert!(env["ts"].as_str().is_some_and(|s| s.contains('T')));
    }
    assert_eq!(body["data"]["since"], json!(since));
    assert_eq!(body["data"]["latest_seq"], json!(st.task_events.latest_seq()));
    assert_eq!(body["data"]["events_complete"], json!(true));
    for query in ["", "?since=", "?since=abc", "?since=-1"] {
        let (status, _) = rest(st, Method::GET, &format!("/api/tasks/events{query}"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "since 缺失或非法：{query:?}");
    }
}

#[tokio::test]
async fn stop_marks_stopping_then_is_idempotent_after_finish() {
    let server = spawn_server().await;
    let st = &server.state;
    let pid = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();

    // 一条已完成的历史任务 + 一条运行中的任务
    let (slot0, _cancel0, done0) = launch_fake_task(st, pid, TaskKind::Collection).await;
    finish_fake_task(st, slot0, done0.id, TaskStatus::Done, None).await;
    let mut rx = st.task_events.subscribe();
    let (slot, cancel, row) = launch_fake_task(st, pid, TaskKind::Login).await;
    let _ = next_task_event(&mut rx, KIND_TASK_UPDATE).await;
    let _ = next_task_event(&mut rx, KIND_TASK_UPDATE).await;

    // 指定别的 id：与运行中的任务不同 → 409 TASK_RUNNING，details.current 指向运行中的任务
    let (status, body) = rest(st, Method::POST, &format!("/api/tasks/{}/stop", done0.id), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], json!("TASK_RUNNING"));
    assert_eq!(body["details"]["current"]["id"], json!(row.id));
    assert!(!*cancel.borrow(), "409 不得取消运行中的任务");
    assert_eq!(service::view_of(st, row.id).await.unwrap().status, "running");

    // 停止运行中的任务：取消信号、行状态、事件、审计
    let (status, body) = rest(st, Method::POST, &format!("/api/tasks/{}/stop", row.id), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["stopping"], json!(true));
    assert_eq!(body["data"]["task"]["status"], json!("stopping"));
    assert!(*cancel.borrow());
    assert_eq!(service::require_task(st, row.id).await.unwrap().status, "stopping");
    let env = next_task_event(&mut rx, KIND_TASK_UPDATE).await;
    assert_eq!((env.task_id, env.status.as_deref()), (Some(row.id), Some("stopping")));
    let rows = audit_rows(st, service::AUDIT_STOP_REQUEST).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0.as_deref(), Some(row.id.to_string().as_str()));
    assert!(rows[0].1.contains("\"kind\":\"login\""), "{}", rows[0].1);
    // 重复请求：同样 200，任务保持 stopping
    let (status, body) = rest(st, Method::POST, &format!("/api/tasks/{}/stop", row.id), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["stopping"], json!(true));
    assert_eq!(body["data"]["task"]["status"], json!("stopping"));
    assert_eq!(audit_rows(st, service::AUDIT_STOP_REQUEST).await.len(), 2);

    // 任务体收尾为 stopped 后：再停止 → stopping:false，终态幂等
    finish_fake_task(st, slot, row.id, TaskStatus::Stopped, None).await;
    let (status, body) = rest(st, Method::POST, &format!("/api/tasks/{}/stop", row.id), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["stopping"], json!(false));
    assert_eq!(body["data"]["task"]["status"], json!("stopped"));
    // 空闲时停已完成的那条 → 幂等 200；不存在的 id → 404；槽位已释放
    let (status, body) = rest(st, Method::POST, &format!("/api/tasks/{}/stop", done0.id), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["stopping"], json!(false));
    assert_eq!(body["data"]["task"]["status"], json!("done"));
    let (status, _) = rest(st, Method::POST, "/api/tasks/9999/stop", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let probe = st.tasks.reserve();
    assert!(probe.is_ok(), "任务结束后串行槽位必须释放");
}
