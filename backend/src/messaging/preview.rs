//! 平台写预览（L1–L5，ARCH §10.2、§9.4 预览契约）：只读预检 + 发 `pending` 票据。预检不通过 → 对应错误，不发票据；
//! 目标已经达成（已招呼 / 同文已发送 / 已换微信）→ 直接返回 [`WriteOutcome`]，不发票据。
//! 预览不持执行器锁、不等待浏览器锁（页面通道只探测锁是否空闲，拿到即放）。

use serde_json::{json, Value};

use super::args::{Channel, WriteAction, WriteArgs};
use super::execute::{done, ensure_conversation, OutcomeStatus, WriteOutcome};
use super::{check_account, check_breaker, ensure_open, now_ts, parse_iso, throttle_precheck};
use crate::browser_lock::{LockKind, Owner};
use crate::conversations::{cookie_header, require_job};
use crate::error::AppError;
use crate::mcp::announce_created;
use crate::mcp::confirm::{Issued, TicketOrigin};
use crate::state::AppState;
use crate::storage::repos::attempts::AttemptRepo;
use crate::storage::repos::conversations::{
    ChatMessageRepo, ConversationRepo, ALREADY_SENT, NOT_SENT, REJECTED, WECHAT_EXCHANGED_STATES,
};
use crate::storage::repos::jobs::JobRow;
use crate::util::sha256_hex;

/// `already_sent` 窗口（秒）：同一会话、同一 `text_sha256` 在此窗口内视为已发送。
pub const ALREADY_SENT_WINDOW_S: i64 = 300;

pub enum PreviewOutcome {
    /// 需要用户批准：`pending` 票据（预览契约在 `ticket.preview`）。
    Ticket(Box<Issued>),
    /// 无需执行：目标已达成，直接给出结果。
    Done(Box<WriteOutcome>),
}

pub async fn preview(state: &AppState, project_id: i64, args: &WriteArgs, origin: TicketOrigin) -> Result<PreviewOutcome, AppError> {
    // L1 / L3 / L4：岗位与状态、节流（只读）、熔断
    let job = require_job(state, project_id, args.job_id).await?;
    ensure_open(&job)?;
    throttle_precheck(state, args.action).await?;
    check_breaker(state, args.action, args.channel)?;
    // L5：消息与换微信先做平台前置同步（两边都没有会话 → CONVERSATION_NOT_FOUND，提示先发招呼）；目标已达成则直接返回
    let conversation_id = match args.action {
        WriteAction::SendMessage | WriteAction::ExchangeWechat => Some(ensure_conversation(state, project_id, job.id).await?.id),
        _ => state.db.with_conn(move |c| Ok(ConversationRepo::by_job(c, project_id, job.id)?.map(|row| row.id))).await?,
    };
    if let Some(outcome) = already_outcome(state, project_id, &job, args, conversation_id).await? {
        return Ok(PreviewOutcome::Done(Box::new(outcome)));
    }
    // L6：方向登录态 + 账号核对（明确不一致 → 熔断主 scope，不发票据）
    let (_bucket, cookie) = cookie_header(state, project_id)?;
    check_account(state, &cookie, args.action.main_scope()).await?;
    // 页面通道：浏览器锁必须空闲——拿到立即释放，只探测不占用；忙 → 409，不创建可执行票据
    if args.channel == Channel::Page {
        state
            .browser_lock
            .try_acquire(Owner::new(LockKind::PageWritePreview, project_id, None, None), &state.task_events)?;
    }
    let issued = state.confirm.issue_with_origin(
        args.action.as_str(),
        project_id,
        Some(job.id),
        &args.canonical(),
        preview_view(&job, args),
        args.effective_text(),
        origin,
    );
    announce_created(state, &issued).await;
    Ok(PreviewOutcome::Ticket(Box::new(issued)))
}

/// 目标已达成的情况（预览与执行共用）：已招呼过 / 已换微信 → 直接返回；`already_sent` 窗口内有同文外发行 → 把该行标为
/// `already_sent` 并返回。窗口：同一会话、同一 `text_sha256`、时间 ≥ 现在 − [`ALREADY_SENT_WINDOW_S`]（平台写留下的行按本地
/// 尝试的预占时间，平台同步来的行按消息时间）；`not_sent` / `rejected` 的行不算；时间无法判定的行按窗口内处理（宁可拦住重复发送）。
pub(super) async fn already_outcome(
    state: &AppState,
    project_id: i64,
    job: &JobRow,
    args: &WriteArgs,
    conversation_id: Option<i64>,
) -> Result<Option<WriteOutcome>, AppError> {
    let Some(conversation_id) = conversation_id else { return Ok(None) };
    let reached = match args.action {
        WriteAction::SendGreeting => {
            state
                .db
                .with_conn(move |c| Ok(ConversationRepo::get(c, project_id, conversation_id)?.is_some_and(|row| row.greeting_sent_at.is_some())))
                .await?
        }
        WriteAction::ExchangeWechat => {
            state
                .db
                .with_conn(move |c| {
                    Ok(ConversationRepo::get(c, project_id, conversation_id)?
                        .is_some_and(|row| WECHAT_EXCHANGED_STATES.contains(&row.wechat_exchange_state.as_str())))
                })
                .await?
        }
        WriteAction::SendMessage => return match mark_already_sent(state, conversation_id, args).await? {
            true => done(state, project_id, job.id, OutcomeStatus::AlreadySent, vec!["5 分钟内已向该岗位发送过相同内容，未重复发送".to_owned()]).await.map(Some),
            false => Ok(None),
        },
    };
    if !reached {
        return Ok(None);
    }
    let status = if args.action == WriteAction::SendGreeting { OutcomeStatus::AlreadyGreeted } else { OutcomeStatus::AlreadyExchanged };
    done(state, project_id, job.id, status, vec![]).await.map(Some)
}

/// `already_sent` 窗口判定；命中时把该行标为 `already_sent`。
async fn mark_already_sent(state: &AppState, conversation_id: i64, args: &WriteArgs) -> Result<bool, AppError> {
    let Some(text) = args.text.as_deref() else { return Ok(false) };
    let hash = sha256_hex(text.as_bytes());
    let cutoff = now_ts() - ALREADY_SENT_WINDOW_S;
    state
        .db
        .with_conn(move |c| {
            let rows = ChatMessageRepo::outgoing_by_hash(c, conversation_id, &hash)?;
            let mut hit = None;
            for row in rows {
                if matches!(row.delivery_state.as_str(), NOT_SENT | REJECTED) {
                    continue;
                }
                // 平台写留下的行以本地尝试的预占时间为准（窗口是按本机时钟算的，外发行上的平台时间不受本机时钟偏差影响）；
                // 平台同步来的行（没有尝试）用平台时间
                let at = match row.confirmation_id.as_deref().and_then(|id| AttemptRepo::by_confirmation(c, id).ok().flatten()) {
                    Some(attempt) => parse_iso(&attempt.reserved_at),
                    None => row.sent_at.as_deref().and_then(parse_iso),
                };
                if at.is_none_or(|t| t.unix_timestamp() >= cutoff) {
                    hit = Some(row);
                    break;
                }
            }
            if let Some(row) = &hit {
                ChatMessageRepo::update_delivery(c, row.id, ALREADY_SENT, None, None)?;
            }
            Ok(hit.is_some())
        })
        .await
}

/// §9.4 预览契约：`{action, title, target, params, impact, warnings}` + `channel`；`params` 即进入票据指纹的规范化参数。
fn preview_view(job: &JobRow, args: &WriteArgs) -> Value {
    let aligned = job.encrypt_job_id.as_deref().is_some_and(|id| !id.is_empty());
    let mut warnings = Vec::new();
    match args.action {
        WriteAction::SendGreeting => warnings.push("招呼内容为服务端固定话术，不可自定义".to_owned()),
        WriteAction::SendMessage => warnings.push("消息一经发送无法撤回".to_owned()),
        WriteAction::ExchangeWechat => warnings.push("「换微信」会向对方发起微信交换请求，需在浏览器中可见操作".to_owned()),
    }
    if !aligned {
        warnings.push("岗位缺少平台 encrypt_job_id：发送后无法按好友列表核验，将进入「待核对」".to_owned());
    }
    if job.live_status == "unknown" {
        warnings.push("岗位投递状态未知，可能已关闭".to_owned());
    }
    let text = match args.action {
        WriteAction::SendGreeting => format!("招呼文本：{}", args.effective_text().unwrap_or_default()),
        WriteAction::SendMessage => format!("消息文本：{}", args.text.as_deref().unwrap_or_default()),
        WriteAction::ExchangeWechat => "无文本".to_owned(),
    };
    json!({
        "action": args.action.as_str(),
        "title": format!("{}：{} · {}", args.action.label(), job.company, job.title),
        "target": { "job_id": job.id, "company": job.company, "title": job.title, "boss_job_id": job.boss_job_id, "aligned": aligned },
        "params": args.canonical(),
        "channel": args.channel.as_str(),
        "impact": match args.action {
            // 换微信没有平台接口核验：以页面上的交换卡片为准
            WriteAction::ExchangeWechat => format!(
                "这将真实操作 BOSS 直聘：经{}通道向「{} · {}」交换微信（点击「换微信」，弹出确认时点「确定」）。以页面上出现的交换卡片核验，系统不会自动重试。",
                args.channel.label(),
                job.company,
                job.title
            ),
            _ => format!(
                "这将真实发送到 BOSS 直聘：经{}通道向「{} · {}」{}（{}）。发送后以平台历史核验为准，系统不会自动重发。",
                args.channel.label(),
                job.company,
                job.title,
                args.action.label(),
                text
            ),
        },
        "warnings": warnings,
    })
}
