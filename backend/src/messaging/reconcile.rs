//! 启动对账（ARCH §10.7、PRD F-10-09）：上次进程遗留的 `reserved` / `attempted` 尝试推进到安全终态——没有 `attempted_at`
//! 的预占一定没有写到平台 → `released`（节流在尝试点才写入，无需退还）；越过尝试点的一律 `needs_manual_review + unverified`
//! （预占保留，等用户补录）。关联的外发消息行同步推进（`not_sent` / `unverified`），每条写审计 `attempt.reconciled`。

use serde_json::{json, Value};

use super::events::{publish_attempt, WriteAttemptView};
use crate::error::AppError;
use crate::messaging::AUDIT_ATTEMPT_RECONCILED;
use crate::state::AppState;
use crate::storage::repos::attempts::{AttemptRepo, NEEDS_REVIEW, RELEASED, RESULT_UNVERIFIED};
use crate::storage::repos::conversations::{ChatMessageRepo, NOT_SENT, UNVERIFIED};
use crate::storage::repos::jobs::JobRepo;
use crate::util::now_iso;

/// 处理的遗留尝试数（不含 `needs_manual_review`：它们本就在等用户）。
pub async fn startup(state: &AppState) -> Result<usize, AppError> {
    let rows = state.db.with_conn(AttemptRepo::list_unfinished).await?;
    let count = rows.len();
    for row in rows {
        let (status, result, error_code, delivery) = match row.attempted_at {
            None => (RELEASED, None, Some("PROCESS_RESTARTED"), Some(NOT_SENT)),
            Some(_) => (NEEDS_REVIEW, Some(RESULT_UNVERIFIED), Some("PROCESS_RESTARTED"), Some(UNVERIFIED)),
        };
        let reason = if row.attempted_at.is_some() { "attempted_unfinished" } else { "reserved_without_attempt" };
        let detail: Value = json!({ "reason": reason, "reconciled_at": now_iso() });
        let (id, confirmation_id, detail_text, ts) = (row.id, row.confirmation_id.clone(), detail.to_string(), now_iso());
        let finished = state
            .db
            .with_conn(move |c| {
                let tx = c.unchecked_transaction()?;
                if !AttemptRepo::finish(&tx, id, status, result, error_code, Some(&detail_text), &ts)? {
                    return Ok(false);
                }
                if let Some(delivery) = delivery
                    && let Some(message) = ChatMessageRepo::by_confirmation(&tx, &confirmation_id)?
                {
                    ChatMessageRepo::update_delivery(&tx, message.id, delivery, None, None)?;
                }
                tx.commit()?;
                Ok(true)
            })
            .await?;
        if !finished {
            continue;
        }
        let Some(fresh) = state.db.with_conn(move |c| AttemptRepo::get_any(c, id)).await? else { continue };
        let (job_id, project_id) = (fresh.job_id, fresh.project_id);
        let job = state.db.with_conn(move |c| JobRepo::get(c, job_id)).await?;
        let view = WriteAttemptView::of(&fresh, job.as_ref().filter(|job| job.project_id == project_id));
        publish_attempt(state, &view);
        tracing::warn!(attempt_id = fresh.id, action = fresh.action.as_str(), reason, "attempt reconciled at startup");
        let _ = state
            .audit
            .record(AUDIT_ATTEMPT_RECONCILED, Some(&format!("attempt:{}", fresh.id)), Some(project_id), None, &fresh.status, detail)
            .await;
    }
    if count > 0 {
        tracing::info!(count, "startup reconcile finished");
    }
    Ok(count)
}
