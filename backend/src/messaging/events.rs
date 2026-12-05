//! 平台写的事件与审计（ARCH §9.3、§9.6）：`attempt.update` 走全局任务总线（跨方向可见），`conversation.update` 走方向 Agent 总线；
//! 审计 `platform.write` 只记目标 / 通道 / attempt id / `text_sha256` / 核验结果，绝不含正文、Cookie 与 `boss_remote_id`。

use serde::Serialize;
use serde_json::{json, Value};

use super::args::WriteArgs;
use crate::bus::KIND_CONVERSATION_UPDATE;
use crate::state::AppState;
use crate::storage::repos::attempts::AttemptRow;
use crate::storage::repos::conversations::ConversationRow;
use crate::storage::repos::jobs::JobRow;
use crate::tasks::events::KIND_ATTEMPT_UPDATE;

/// 一次平台写尝试的视图（`attempt.update` 的 payload、`GET /api/attempts` 的条目、`task.snapshot.active_attempt` 的形态）。
/// 不含 `account_id`、`text_hash`、`detail_json`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WriteAttemptView {
    /// 在途占位（T1 之前）为 `None`。
    pub id: Option<i64>,
    pub project_id: i64,
    pub job_id: i64,
    pub job_title: String,
    pub company: String,
    pub action: String,
    pub channel: String,
    pub status: String,
    pub result: Option<String>,
    pub attempt_point: Option<String>,
    pub error_code: Option<String>,
    pub reserved_at: Option<String>,
    pub attempted_at: Option<String>,
    pub finished_at: Option<String>,
}

impl WriteAttemptView {
    pub fn of(row: &AttemptRow, job: Option<&JobRow>) -> Self {
        Self {
            id: Some(row.id),
            project_id: row.project_id,
            job_id: row.job_id,
            job_title: job.map(|j| j.title.clone()).unwrap_or_else(|| "（岗位已删除）".to_owned()),
            company: job.map(|j| j.company.clone()).unwrap_or_default(),
            action: row.action.clone(),
            channel: row.channel.clone(),
            status: row.status.clone(),
            result: row.result.clone(),
            attempt_point: row.attempt_point.clone(),
            error_code: row.error_code.clone(),
            reserved_at: Some(row.reserved_at.clone()),
            attempted_at: row.attempted_at.clone(),
            finished_at: row.finished_at.clone(),
        }
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// T1 之前的在途占位：只有方向 / 岗位 / 动作 / 通道，`id` 为 `None`。
    pub fn placeholder(job: &JobRow, args: &WriteArgs, at: &str) -> Value {
        json!({
            "id": null,
            "project_id": job.project_id,
            "job_id": job.id,
            "job_title": job.title,
            "company": job.company,
            "action": args.action.as_str(),
            "channel": args.channel.as_str(),
            "status": "reserved",
            "result": null,
            "attempt_point": null,
            "error_code": null,
            "reserved_at": at,
            "attempted_at": null,
            "finished_at": null,
        })
    }
}

/// 全局 `attempt.update`：`status` 信封字段即尝试状态。
pub fn publish_attempt(state: &AppState, view: &WriteAttemptView) {
    state.task_events.publish(KIND_ATTEMPT_UPDATE, None, Some(view.project_id), Some(&view.status), view.to_value());
}

/// 方向级 `conversation.update`：`delivery_state` 为本次落库的外发消息行状态（没有则为 `null`）。
pub fn publish_conversation(state: &AppState, conversation_id: i64, job_id: i64, row: &ConversationRow, delivery_state: Option<&str>) {
    state.bus.publish(
        KIND_CONVERSATION_UPDATE,
        Some(row.project_id),
        json!({
            "conversation_id": conversation_id,
            "job_id": job_id,
            "last_message_at": row.last_message_at,
            "last_direction": row.last_direction,
            "delivery_state": delivery_state,
            "wechat_exchange_state": row.wechat_exchange_state,
        }),
    );
}

/// 审计 `platform.write`：每次尝试进入终态（含 `released`）各一条。
pub async fn audit_platform_write(state: &AppState, row: &AttemptRow, job: Option<&JobRow>) {
    let mut detail = json!({
        "action": row.action,
        "channel": row.channel,
        "job_id": row.job_id,
        "company": job.map(|j| j.company.clone()),
        "title": job.map(|j| j.title.clone()),
        "attempt_id": row.id,
        "status": row.status,
        "result": row.result,
        "attempt_point": row.attempt_point,
        "detail": row.detail_json,
    });
    if let Some(hash) = &row.text_hash {
        detail["text_sha256"] = json!(hash);
    }
    let _ = state
        .audit
        .record(super::AUDIT_PLATFORM_WRITE, Some(&format!("attempt:{}", row.id)), Some(row.project_id), None, &row.status, detail)
        .await;
}
