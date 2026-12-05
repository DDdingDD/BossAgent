//! 平台写执行链（PRD §3.9 F-10-02…F-10-11；ARCH §10.2、§10.7、§11.6）：REST 与 MCP 共用的唯一实现。
//!
//! - [`preview`]（L1–L5）：只读预检 + 创建 `pending` 票据，不碰平台、不持执行器锁；
//! - [`execute`]（L6–L8）：执行器串行内完成「消费票据 → 终检 → 预占（T1）→ 尝试点（T2）→ 平台 I/O → 权威核验 → 终态（T3）」；
//! - [`reconcile`]：启动时把上次进程遗留的尝试推进到安全终态；
//! - [`resolve`]：用户把「待核对」补录为已发送 / 未发送。
//!
//! 尝试点之后永不重试、不换通道、不释放预占；`rejected` 只来自点击 / PUBLISH 本身的明确平台响应。
//! 本模块的任何错误、事件、审计与 `detail_json` 都不含消息正文、Cookie 与 `boss_remote_id`。

pub mod args;
pub mod events;
pub mod execute;
pub mod preview;
pub mod reconcile;
pub mod resolve;

pub use args::{AttemptPoint, Caller, Channel, WriteAction, WriteArgs};
pub use events::WriteAttemptView;
pub use execute::{OutcomeStatus, PlatformWriteExecutor, WriteLimits, WriteOutcome};
pub use preview::PreviewOutcome;
pub use resolve::ResolveResult;

use serde_json::json;
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

use crate::error::{AppError, ErrorCode};
use crate::state::AppState;
use crate::storage::repos::settings::{KEY_BOSS_ACCOUNT_ID, SettingsRepo};
use crate::tasks::events::KIND_BREAKER_TRIPPED;
use crate::zhipin::breaker::{BreakerState, Scope, TripOutcome};
use crate::zhipin::throttle::{self, Limits, ThrottleDecision};
use crate::zhipin::user::UserInfo;

pub const AUDIT_PLATFORM_WRITE: &str = "platform.write";
pub const AUDIT_ATTEMPT_RECONCILED: &str = "attempt.reconciled";
pub const AUDIT_ATTEMPT_RESOLVE: &str = "attempt.resolve";
pub const AUDIT_BREAKER_RESET: &str = "breaker.reset";

/// 熔断：先持久化再发全局 `breaker.tripped`；已处于打开状态时不重复发事件。
pub async fn trip_breaker(state: &AppState, scope: Scope, reason: &str) -> Result<TripOutcome, AppError> {
    let tripped_at = crate::util::now_iso();
    let outcome = state.breaker.trip(&state.db, scope, reason, &tripped_at).await?;
    if outcome.newly_opened {
        tracing::warn!(scope = scope.as_str(), reason, "platform write breaker tripped");
        state
            .task_events
            .publish(KIND_BREAKER_TRIPPED, None, None, None, json!({ "scope": scope, "reason": reason, "tripped_at": tripped_at }));
    }
    Ok(outcome)
}

/// 按矩阵检查本次平台写涉及的 scope（主 scope 在前）；任一打开 → 503 `BREAKER_OPEN`。
pub fn check_breaker(state: &AppState, action: WriteAction, channel: Channel) -> Result<(), AppError> {
    let snapshot = state.breaker.snapshot();
    for scope in action.check_scopes(channel) {
        let breaker = snapshot.get(scope);
        if breaker.open {
            return Err(breaker_error(scope, breaker));
        }
    }
    Ok(())
}

pub fn breaker_error(scope: Scope, state: &BreakerState) -> AppError {
    let label = scope.label();
    AppError::new(
        ErrorCode::BreakerOpen,
        format!("「{label}」通道已熔断（{}），在设置中确认并解除前不会执行平台写", state.reason.as_deref().unwrap_or("原因未记录")),
    )
    .with_details(json!({ "scope": scope, "reason": state.reason, "tripped_at": state.tripped_at }))
}

/// 岗位已关闭 → 409 `JOB_CLOSED`（预览与执行终检共用）。
pub fn ensure_open(job: &crate::storage::repos::jobs::JobRow) -> Result<(), AppError> {
    if job.live_status == "closed" {
        return Err(AppError::with_code(ErrorCode::JobClosed).with_details(json!({ "job_id": job.id })));
    }
    Ok(())
}

/// 只读节流预检（预览用；执行 T1 在事务内重做）。
pub async fn throttle_precheck(state: &AppState, action: WriteAction) -> Result<(), AppError> {
    let quota = action.quota();
    let decision = state
        .db
        .with_conn(move |c| {
            let limits = Limits::load(c);
            Ok(throttle::check(c, quota, &limits, OffsetDateTime::now_utc(), now_ts()))
        })
        .await?;
    match decision {
        ThrottleDecision::Reserved(_) => Ok(()),
        other => Err(throttle_refusal(other)),
    }
}

/// 节流拒绝 → 429 `THROTTLED {retry_in_s}` / `DAILY_LIMIT {count, limit}`。
pub fn throttle_refusal(decision: ThrottleDecision) -> AppError {
    match decision {
        ThrottleDecision::TooFast { retry_in_s } => {
            AppError::new(ErrorCode::Throttled, format!("发送过于频繁，请在 {retry_in_s} 秒后重试")).with_details(json!({ "retry_in_s": retry_in_s }))
        }
        ThrottleDecision::DailyExhausted { count, limit } => AppError::new(ErrorCode::DailyLimit, format!("今日新招呼已达上限（{count}/{limit}）"))
            .with_details(json!({ "count": count, "limit": limit })),
        ThrottleDecision::Reserved(_) => AppError::internal("预占成功不应视为拒绝"),
    }
}

/// 账号核对（ARCH §11.6）：`getUserInfo` 失败 → 原样返回（本地错误，不熔断）；与全局 `boss.account_id` 明确不一致 →
/// 熔断主 scope + `BOSS_ACCOUNT_MISMATCH`（不发票据 / 不执行）。
pub async fn check_account(state: &AppState, cookie: &str, main_scope: Scope) -> Result<UserInfo, AppError> {
    let user = state.zhipin.get_user_info(cookie).await?;
    let bound: Option<i64> = state
        .db
        .with_conn(|c| SettingsRepo::get(c, KEY_BOSS_ACCOUNT_ID))
        .await?
        .map(|s| s.trim().parse::<i64>())
        .transpose()
        .map_err(|e| AppError::internal(format!("boss.account_id 不是整数：{e}")))?;
    if let Some(bound) = bound.filter(|bound| *bound != user.user_id) {
        trip_breaker(state, main_scope, "account_mismatch").await?;
        return Err(AppError::boss_account_mismatch(bound, user.user_id));
    }
    Ok(user)
}

/// 当前 Unix 秒。
pub fn now_ts() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

/// 解析本地偏移的 RFC 3339 时间（`util::iso_at` 的逆运算）。
pub fn parse_iso(text: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text, &Rfc3339).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breaker_error_and_throttle_refusal_carry_details() {
        let err = breaker_error(
            Scope::Send,
            &BreakerState { open: true, reason: Some("publish_rejected:37".to_owned()), tripped_at: Some("t".to_owned()) },
        );
        assert_eq!(err.code, ErrorCode::BreakerOpen);
        assert_eq!((err.details["scope"].as_str(), err.details["reason"].as_str()), (Some("send"), Some("publish_rejected:37")));
        let err = throttle_refusal(ThrottleDecision::TooFast { retry_in_s: 40 });
        assert_eq!((err.code, err.details["retry_in_s"].as_i64()), (ErrorCode::Throttled, Some(40)));
        let err = throttle_refusal(ThrottleDecision::DailyExhausted { count: 10, limit: 10 });
        assert_eq!((err.code, err.details["limit"].as_i64()), (ErrorCode::DailyLimit, Some(10)));
        assert_eq!(parse_iso("2026-12-06T10:00:00+08:00"), OffsetDateTime::parse("2026-12-06T02:00:00Z", &Rfc3339).ok());
        assert!(parse_iso("not-a-time").is_none());
    }
}
