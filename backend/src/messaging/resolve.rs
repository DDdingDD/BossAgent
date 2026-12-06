//! 人工核对（ARCH §10.7「待核对」、PRD F-10-09）：用户把 `needs_manual_review` 的尝试补录为「已发送」或「未发送」。
//! 只有待核对的尝试可以补录（其它状态 → 400）；`not_sent` 精确退还本条预占；两种结果都不熔断。
//! 用户确认已送达时按动作推进会话行（换微信无法离线核验，信任用户），随后尽力同步平台历史认领消息行。

use serde::Serialize;
use serde_json::{json, Value};

use super::events::{publish_attempt, WriteAttemptView};
use super::{parse_iso, AUDIT_ATTEMPT_RESOLVE};
use crate::conversations;
use crate::error::AppError;
use crate::state::AppState;
use crate::storage::repos::attempts::{AttemptRepo, COMPLETED, NEEDS_REVIEW, RESULT_NOT_SENT, RESULT_VERIFIED};
use crate::storage::repos::conversations::{
    ChatMessageRepo, ConversationRepo, MESSAGE_VERIFIED, NOT_SENT, OUTGOING, WECHAT_EXCHANGE_VERIFIED, WECHAT_NONE,
};
use crate::storage::repos::jobs::JobRepo;
use crate::util::now_iso;
use crate::zhipin::throttle::{self, Reservation};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolveResult {
    /// 用户在 BOSS App 中确认已送达。
    Verified,
    /// 用户确认没有发出。
    NotSent,
}

impl ResolveResult {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "verified" => Some(Self::Verified),
            "not_sent" => Some(Self::NotSent),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verified => RESULT_VERIFIED,
            Self::NotSent => RESULT_NOT_SENT,
        }
    }
}

pub async fn resolve(state: &AppState, project_id: i64, attempt_id: i64, result: ResolveResult) -> Result<WriteAttemptView, AppError> {
    let row = state
        .db
        .with_conn(move |c| AttemptRepo::get(c, project_id, attempt_id))
        .await?
        .ok_or_else(|| AppError::not_found("尝试记录不存在"))?;
    if row.status != NEEDS_REVIEW {
        return Err(AppError::validation(format!("只有待核对的尝试可以补录（当前状态：{}）", row.status)));
    }
    let reservation: Option<Reservation> = serde_json::from_value(row.reservation_json.clone()).ok();
    let attempted_at = row.attempted_at.clone();
    let attempted_ts = attempted_at.as_deref().and_then(parse_iso).map(|t| t.unix_timestamp());
    // 保留点后写入的核验原因，追加补录结果
    let ts = now_iso();
    let mut detail = if row.detail_json.is_object() { row.detail_json.clone() } else { json!({}) };
    detail["resolved"] = json!(result.as_str());
    detail["resolved_at"] = json!(ts);
    let (id, job_id, action, confirmation_id) = (row.id, row.job_id, row.action.clone(), row.confirmation_id.clone());
    let (is_greeting, is_message) = (action == "send_greeting", action == "send_message");
    let detail_text = detail.to_string();
    let updated = state
        .db
        .with_conn(move |c| {
            let tx = c.unchecked_transaction()?;
            if !AttemptRepo::finish(&tx, id, COMPLETED, Some(result.as_str()), None, Some(&detail_text), &ts)? {
                return Ok(false);
            }
            let conversation_id = match ChatMessageRepo::by_confirmation(&tx, &confirmation_id)? {
                Some(message) => {
                    // 已送达：内容仍未知（只有哈希）时按尝试时刻记为已核验，随后的同步会认领并补齐内容与平台时间；
                    // 待核对期间同步已经认领过（已有时间）则原样保留
                    let (delivery, sent_at) = match result {
                        ResolveResult::Verified => (MESSAGE_VERIFIED, if message.sent_at.is_some() { None } else { attempted_at.as_deref() }),
                        ResolveResult::NotSent => (NOT_SENT, None),
                    };
                    ChatMessageRepo::update_delivery(&tx, message.id, delivery, None, sent_at)?;
                    Some(message.conversation_id)
                }
                None => None,
            };
            // 消息行以外的动作：会话行按岗位找
            let conversation_id =
                match conversation_id { Some(id) => Some(id), None => ConversationRepo::by_job(&tx, project_id, job_id)?.map(|row| row.id) };
            match result {
                ResolveResult::Verified => {
                    let at = attempted_at.as_deref().unwrap_or(ts.as_str());
                    if let Some(id) = conversation_id {
                        if is_greeting {
                            ConversationRepo::set_greeting_sent(&tx, id, at)?;
                        } else if is_message {
                            ConversationRepo::set_last_message(&tx, id, OUTGOING, at)?;
                        } else {
                            ConversationRepo::set_wechat_state(&tx, id, WECHAT_EXCHANGE_VERIFIED, at)?;
                        }
                    }
                }
                ResolveResult::NotSent => {
                    if let (Some(reservation), Some(attempted_ts)) = (&reservation, attempted_ts) {
                        throttle::release_reserved(&tx, reservation, attempted_ts, &ts)?;
                    }
                    // 换微信：用户确认没有交换 → 会话行回到 none（待核验期间记的是 unverified）
                    if !is_greeting && !is_message
                        && let Some(id) = conversation_id
                    {
                        ConversationRepo::set_wechat_state(&tx, id, WECHAT_NONE, &ts)?;
                    }
                }
            }
            tx.commit()?;
            Ok(true)
        })
        .await?;
    if !updated {
        return Err(AppError::conflict("尝试状态已变化，请刷新后重试"));
    }
    if result == ResolveResult::Verified
        && let Err(e) = conversations::sync_job(state, project_id, job_id).await
    {
        tracing::warn!(error = %e, job_id, "sync after resolve failed");
    }
    let fresh = state
        .db
        .with_conn(move |c| AttemptRepo::get(c, project_id, id))
        .await?
        .ok_or_else(|| AppError::internal("补录后的尝试读不到"))?;
    let job = state.db.with_conn(move |c| JobRepo::get(c, job_id)).await?;
    let view = WriteAttemptView::of(&fresh, job.as_ref().filter(|job| job.project_id == project_id));
    publish_attempt(state, &view);
    let audit_detail: Value = json!({ "action": fresh.action, "job_id": fresh.job_id, "result": fresh.result, "attempt_point": fresh.attempt_point });
    let _ = state
        .audit
        .record(AUDIT_ATTEMPT_RESOLVE, Some(&format!("attempt:{}", fresh.id)), Some(project_id), None, result.as_str(), audit_detail)
        .await;
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_result_parses_two_values_only() {
        assert_eq!(ResolveResult::parse("verified"), Some(ResolveResult::Verified));
        assert_eq!(ResolveResult::parse(" not_sent "), Some(ResolveResult::NotSent));
        assert_eq!(ResolveResult::parse("ok"), None);
        assert_eq!(serde_json::to_value(ResolveResult::NotSent).unwrap(), serde_json::json!("not_sent"));
        assert_eq!(ResolveResult::Verified.as_str(), RESULT_VERIFIED);
    }
}
