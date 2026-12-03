//! 会话索引与切换（ADR-005、ADR-020、ARCH §6.7、§7.5；验证项 #2 #6）：
//! `new_session` 无事件 → 以 `get_state` 确认；索引由扫描派生；重启恢复最近会话；跨方向切换被拒绝。

mod common;

use std::time::Duration;

use bossagent_backend::agent::{models, PiStatus, SessionInfo};
use bossagent_backend::error::ErrorCode;
use bossagent_backend::storage::repos::sessions::{AgentSession, AgentSessionRepo};
use bossagent_backend::storage::repos::settings::{project_model_key, SettingsRepo};
use bossagent_backend::util::now_iso;
use common::*;
use serde_json::json;

fn skip_without_node() -> bool {
    if has_node() {
        return false;
    }
    eprintln!("node not found on PATH; skipping");
    true
}

async fn rows(state: &bossagent_backend::state::AppState, project_id: i64) -> Vec<AgentSession> {
    state
        .db
        .with_conn(move |c| AgentSessionRepo::list(c, project_id))
        .await
        .expect("list sessions")
}

fn find<'a>(rows: &'a [AgentSession], file: &str) -> Option<&'a AgentSession> {
    // 索引中的路径来自 read_dir（Rust 侧分隔符），Pi 返回的是其自身拼接的路径 → 规范化后比较
    let want = key_path(std::path::Path::new(file));
    rows.iter().find(|r| key_path(std::path::Path::new(&r.file_path)) == want)
}

/// 在 `ws` 下伪造一个属于该工作区的会话文件（Pi 目录布局）。
fn write_foreign_session(ws: &std::path::Path, id: &str, name: Option<&str>) -> String {
    let dir = ws.join("agent").join("sessions").join("--elsewhere--");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("20260101_{id}.jsonl"));
    let mut text = format!(
        "{{\"type\":\"session\",\"version\":3,\"id\":\"{id}\",\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"cwd\":{}}}\n",
        json!(ws.to_string_lossy())
    );
    if let Some(n) = name {
        text += &format!("{{\"type\":\"session_info\",\"id\":\"{id}-n\",\"parentId\":null,\"timestamp\":\"{}\",\"name\":\"{n}\"}}\n", now_iso());
    }
    std::fs::write(&file, text).unwrap();
    file.to_string_lossy().to_string()
}

#[tokio::test]
async fn new_session_is_confirmed_by_get_state_and_index_follows() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    let p = project(&state, "方向A").await;
    let ws = state.workspace_for(&p);

    // 启动：无会话文件 → new_session → 索引 1 行、无标题
    state.pi.start_current(&state).await.unwrap();
    let snap = wait_status(&state, PiStatus::Ready).await;
    let first = snap.session.clone().expect("session");
    assert!(first.file.as_deref().is_some_and(|f| key_path(std::path::Path::new(f)).starts_with(&key_path(&ws.join("agent").join("sessions")))));
    let st = state.pi.raw_state().await.unwrap();
    assert_eq!(st["sessionFile"], json!(first.file.clone().unwrap()), "get_state 为准（ADR-020）");
    assert_eq!(st["sessionId"], json!(first.id.clone().unwrap()));
    let listed = rows(&state, p.id).await;
    assert_eq!(listed.len(), 1);
    assert!(listed[0].title.is_none());

    // 首条消息 → 自动命名（前 20 字）→ 索引标题跟随 session_info
    prompt_and_settle(&state, "第一句话，看看这个岗位").await;
    let snap = state.pi.snapshot();
    assert_eq!(snap.session.as_ref().unwrap().name.as_deref(), Some("第一句话，看看这个岗位"));
    let listed = rows(&state, p.id).await;
    assert_eq!(find(&listed, first.file.as_deref().unwrap()).unwrap().title.as_deref(), Some("第一句话，看看这个岗位"));

    // new_session：响应不带事件 → get_state 确认新文件；索引 2 行
    let second: SessionInfo = state.pi.new_session(&state).await.unwrap();
    assert_ne!(second.file, first.file);
    assert_ne!(second.id, first.id);
    let st = state.pi.raw_state().await.unwrap();
    assert_eq!(st["sessionFile"], json!(second.file.clone().unwrap()));
    let snap = state.pi.snapshot();
    assert_eq!(snap.session.as_ref().unwrap().file, second.file);
    assert!(snap.session.as_ref().unwrap().name.is_none());
    let listed = rows(&state, p.id).await;
    assert_eq!(listed.len(), 2);
    assert!(find(&listed, second.file.as_deref().unwrap()).unwrap().title.is_none());
    assert!(find(&listed, second.file.as_deref().unwrap()).unwrap().id == listed[0].id, "最近活动的会话排最前：{:?}", listed.iter().map(|r| &r.file_path).collect::<Vec<_>>());

    // 新会话的首条消息再次触发自动命名
    prompt_and_settle(&state, "第二个会话").await;
    assert_eq!(state.pi.snapshot().session.as_ref().unwrap().name.as_deref(), Some("第二个会话"));

    // 重启：恢复最近会话（ADR-005），名称来自文件内 session_info
    // （`--session` 路径来自 Rust read_dir，与 mock 自行拼接的路径分隔符可能混用 → 规范化比较）
    state.pi.restart(&state).await.unwrap();
    let snap = wait_status(&state, PiStatus::Ready).await;
    let restored = snap.session.as_ref().expect("session").file.clone().unwrap();
    assert_eq!(key_path(std::path::Path::new(&restored)), key_path(std::path::Path::new(second.file.as_deref().unwrap())));
    assert_eq!(snap.session.as_ref().unwrap().name.as_deref(), Some("第二个会话"));
    let st = state.pi.raw_state().await.unwrap();
    let argv: Vec<String> = st["argv"].as_array().unwrap().iter().filter_map(|v| v.as_str().map(str::to_owned)).collect();
    assert!(argv.iter().any(|a| key_path(std::path::Path::new(a)) == key_path(std::path::Path::new(second.file.as_deref().unwrap()))), "--session 指向最近会话：{argv:?}");

    // 切回旧会话：名称来自该文件的 session_info
    let back = state.pi.switch_session(&state, first.file.as_deref().unwrap()).await.unwrap();
    assert_eq!(back.file, first.file);
    assert_eq!(back.name.as_deref(), Some("第一句话，看看这个岗位"));
    assert_eq!(state.pi.snapshot().session.as_ref().unwrap().file, first.file);
    let st = state.pi.raw_state().await.unwrap();
    assert_eq!(st["sessionFile"], json!(first.file.clone().unwrap()));

    // 审计
    for action in ["pi.session.new", "pi.session.switch"] {
        state
            .db
            .with_conn(move |c| {
                let n: i64 = c.query_row("SELECT COUNT(*) FROM audit_log WHERE action = ?1", [action], |r| r.get(0))?;
                Ok(n)
            })
            .await
            .map(|n| assert!(n >= 1, "缺少审计 {action}"))
            .unwrap();
    }

    // 跨方向切换 → FORBIDDEN；不存在 → NOT_FOUND；非会话文件 → NOT_FOUND
    let p2 = project(&state, "方向B").await;
    let ws2 = state.workspace_for(&p2);
    let foreign = write_foreign_session(&ws2, "f1", Some("别的方向"));
    let err = state.pi.switch_session(&state, &foreign).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden);
    assert_eq!(state.pi.snapshot().session.as_ref().unwrap().file, first.file, "状态不变");
    let err = state.pi.switch_session(&state, &ws.join("nope.jsonl").to_string_lossy()).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
    let junk = ws.join("agent").join("sessions").join("junk.jsonl");
    std::fs::write(&junk, "not a session\n").unwrap();
    let err = state.pi.switch_session(&state, &junk.to_string_lossy()).await.err().unwrap();
    assert_eq!(err.code, ErrorCode::NotFound);
    // 索引不受垃圾文件影响
    let listed = rows(&state, p.id).await;
    assert_eq!(listed.len(), 2);

    // 切换到第二个方向后：其索引只含自己的会话
    state.set_current_project(p2.id).await.unwrap();
    state.pi.switch_to(&state, &p2).await.unwrap();
    wait_status(&state, PiStatus::Ready).await;
    let listed = rows(&state, p2.id).await;
    assert_eq!(listed.iter().map(|r| r.file_path.as_str()).collect::<Vec<_>>(), vec![foreign.as_str()]);
    assert_eq!(listed[0].title.as_deref(), Some("别的方向"));
    assert!(models::list_providers(&state.paths).unwrap().is_empty());
}

#[tokio::test]
async fn automatic_pi_model_stays_no_model_across_new_and_switch_session() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    let p = project_without_model(&state, "未选模型").await;
    state.pi.start_current(&state).await.unwrap();

    // mock 的 get_state 会自动返回首个模型，且 available 非空；这不构成用户选择。
    let snap = wait_status(&state, PiStatus::NoModel).await;
    assert!(snap.model.is_none());
    assert_eq!(state.pi.raw_state().await.unwrap()["model"]["id"], json!("mock-sonnet"));
    assert_eq!(state.pi.get_available_models().await.unwrap().len(), 2);
    let first_file = snap.session.as_ref().unwrap().file.clone().unwrap();

    let second = state.pi.new_session(&state).await.unwrap();
    assert_ne!(second.file.as_deref(), Some(first_file.as_str()));
    let snap = state.pi.snapshot();
    assert_eq!(snap.status, PiStatus::NoModel);
    assert!(snap.model.is_none());

    let restored = state.pi.switch_session(&state, &first_file).await.unwrap();
    assert_eq!(restored.file.as_deref(), Some(first_file.as_str()));
    let snap = state.pi.snapshot();
    assert_eq!(snap.status, PiStatus::NoModel);
    assert!(snap.model.is_none());
    let key = project_model_key(p.id);
    assert_eq!(state.db.with_conn(move |c| SettingsRepo::get(c, &key)).await.unwrap(), None, "会话变化不得伪造持久化选择");

    state.pi.stop(&state).await.unwrap();
}

#[tokio::test]
async fn messages_and_commands_pass_through() {
    if skip_without_node() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = mock_state(dir.path(), "ready").await;
    project(&state, "方向C").await;
    state.pi.start_current(&state).await.unwrap();
    wait_status(&state, PiStatus::Ready).await;

    let commands = state.pi.get_commands().await.unwrap();
    assert_eq!(commands[0]["name"], "bossagent:health");
    let messages = state.pi.get_messages().await.unwrap();
    assert!(messages.is_empty());

    // 普通剧本下斜杠命令也走 run（handled 剧本见 lifecycle）
    let (disposition, _) = prompt_and_settle(&state, "/bossagent:health").await;
    assert_eq!(disposition, "started");
    let messages = state.pi.get_messages().await.unwrap();
    assert_eq!(messages.len(), 2, "用户 + 助手");

    // 健康条目 → health_tools = 3（mock 按 --tools 声明）
    prompt_and_settle(&state, "health check").await;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while state.pi.snapshot().health_tools.is_none() {
        assert!(std::time::Instant::now() < deadline, "未收到 bossagent.health 条目");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(state.pi.snapshot().health_tools, Some(3));
    wait_status(&state, PiStatus::Ready).await;
}
