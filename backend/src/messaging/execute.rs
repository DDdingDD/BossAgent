//! 平台写执行（ARCH §10.2 步骤 L6–L8、§7.14、§10.7、§11.6）：REST 与 MCP 共用的唯一实现 [`execute`]，在 [`PlatformWriteExecutor`]
//! 的串行锁内完成「消费票据 → 终检 → 点前同步 → T1 预占 → 通道准备 → T2 尝试点 → 平台 I/O → 权威核验 → T3 终态」。
//!
//! 尝试点之后永不重试、不换通道、不释放预占；`rejected` 只来自 PUBLISH / 点击本身的明确平台响应（→ 熔断主 scope）；
//! 其它点后无法判定的情况一律 `needs_manual_review + unverified`（不熔断）。本文件不记正文、Cookie 与 `boss_remote_id`。

use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};
use time::OffsetDateTime;
use tokio::sync::{Mutex, OwnedMutexGuard};
use uuid::Uuid;

use super::args::{Caller, Channel, WriteAction, WriteArgs};
use super::events::{audit_platform_write, publish_attempt, publish_conversation, WriteAttemptView};
use super::preview::already_outcome;
use super::{check_account, check_breaker, ensure_open, throttle_refusal, trip_breaker};
use crate::browser::page::{Clicked, Dialog};
use crate::browser::webdriver::Session;
use crate::browser::wechat::{self, CardWait};
use crate::browser::{greet, message, page};
use crate::browser_lock::{LockKind, Owner};
use crate::conversations::{self, cookie_header, require_job, ConversationDetail, HISTORY_LIMIT, ReadMark};
use crate::error::{AppError, ErrorCode};
use crate::mcp::confirm::Ticket;
use crate::mcp::{announce_resolved, AUDIT_CONSUME};
use crate::state::AppState;
use crate::storage::repos::attempts::{
    AttemptRepo, AttemptRow, NewAttempt, COMPLETED, NEEDS_REVIEW, RELEASED, RESULT_ALREADY_GREETED, RESULT_ALREADY_EXCHANGED,
    RESULT_ALREADY_SENT, RESULT_REJECTED, RESULT_UNVERIFIED, RESULT_VERIFIED,
};
use crate::storage::repos::conversations::{
    ChatMessageRepo, ConversationRepo, ConversationRow, MESSAGE_VERIFIED, OUTGOING, REJECTED, UNVERIFIED, WECHAT_ALREADY_EXCHANGED,
    WECHAT_EXCHANGE_VERIFIED, WECHAT_FAILED,
};
use crate::storage::repos::jobs::JobRow;
use crate::util::{iso_at, now_iso, sha256_hex};
use crate::zhipin::breaker::Scope;
use crate::zhipin::cookies::CookieBucket;
use crate::zhipin::history::{positive_int, Friend, VerifyOutcome, VerifyPlan};
use crate::zhipin::mask::mask_text;
use crate::zhipin::mqtt::{MqttCredentials, MqttError, MqttTarget, MqttTransport, PublishOutcome};
use crate::zhipin::throttle::{self, Limits, Reservation, ThrottleDecision};
use crate::zhipin::user::UserInfo;

/// 等待另一次平台写结束的上限；须小于 Pi 调用 MCP 工具的超时（120 s），超时后票据保持已批准可重试。
pub const EXECUTOR_WAIT: Duration = Duration::from_secs(110);
pub const WARNING_UNVERIFIED: &str = "未能独立核验送达：请在 BOSS App 中确认，系统不会自动重发";
pub const WARNING_REVIEW: &str = "可在「设置 → 待核对」中补录为已发送 / 未发送";

/// 一次平台写的结论（REST 与 MCP 返回同一结构）。具体语义看 [`WriteOutcome::attempt`] 的 `status` / `result`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeStatus {
    /// 点前判定：该岗位已建立会话（招呼已发送过），未重复发送。
    AlreadyGreeted,
    /// 点前判定：已换过微信。
    AlreadyExchanged,
    /// 点前判定：5 分钟内向同一会话发送过相同内容。
    AlreadySent,
    GreetingVerified,
    MessageVerified,
    ExchangeVerified,
    /// 点后无法核验 → 待核对。
    Unverified,
    /// 点后平台明确拒绝（已熔断）。
    Rejected,
}

impl OutcomeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            OutcomeStatus::AlreadyGreeted => RESULT_ALREADY_GREETED,
            OutcomeStatus::AlreadyExchanged => RESULT_ALREADY_EXCHANGED,
            OutcomeStatus::AlreadySent => RESULT_ALREADY_SENT,
            OutcomeStatus::GreetingVerified | OutcomeStatus::MessageVerified | OutcomeStatus::ExchangeVerified => RESULT_VERIFIED,
            OutcomeStatus::Unverified => RESULT_UNVERIFIED,
            OutcomeStatus::Rejected => RESULT_REJECTED,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct WriteOutcome {
    pub status: OutcomeStatus,
    /// 点前即判定目标已达成（没有尝试行）时为 `None`。
    pub attempt: Option<WriteAttemptView>,
    pub conversation: Option<ConversationDetail>,
    pub warnings: Vec<String>,
}

/// 执行时限（测试可缩短）。
#[derive(Debug, Clone, Copy)]
pub struct WriteLimits {
    /// 等待执行器锁的上限。
    pub executor_wait: Duration,
    /// 发送后核验节奏。
    pub verify: VerifyPlan,
    /// 点「换微信」后等交换卡片出现的上限（生产 [`wechat::CARD_LIMIT`]，测试可缩短）。
    pub exchange_wait: Duration,
}

impl Default for WriteLimits {
    fn default() -> Self {
        Self { executor_wait: EXECUTOR_WAIT, verify: VerifyPlan::default(), exchange_wait: wechat::CARD_LIMIT }
    }
}

/// 全局唯一的平台写执行器：串行化所有平台写，并暴露「正在执行」的快照（`task.snapshot.active_attempt`）。
pub struct PlatformWriteExecutor {
    lock: Arc<Mutex<()>>,
    mqtt: Arc<dyn MqttTransport>,
    limits: WriteLimits,
    /// 在途尝试的 [`WriteAttemptView`]（T1 之前为占位），没有在途写为 `None`。
    active: RwLock<Option<Value>>,
}

impl PlatformWriteExecutor {
    pub fn new(mqtt: Arc<dyn MqttTransport>) -> Self {
        Self { lock: Arc::default(), mqtt, limits: WriteLimits::default(), active: RwLock::new(None) }
    }

    /// 生产：`wss://ws.zhipin.com/chatws`。
    pub fn production() -> Self {
        Self::new(crate::zhipin::mqtt::production_transport())
    }

    pub fn with_limits(mut self, limits: WriteLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn limits(&self) -> &WriteLimits {
        &self.limits
    }

    pub fn mqtt(&self) -> &Arc<dyn MqttTransport> {
        &self.mqtt
    }

    /// 等待上一次平台写结束；超时 → 409 `WRITE_IN_PROGRESS`（票据保持已批准，可稍后重试）。
    async fn acquire(&self) -> Result<OwnedMutexGuard<()>, AppError> {
        tokio::time::timeout(self.limits.executor_wait, Arc::clone(&self.lock).lock_owned())
            .await
            .map_err(|_| AppError::new(ErrorCode::WriteInProgress, "另一次平台写正在执行，请稍后重试（票据仍保持已批准）"))
    }

    fn set_active(&self, view: Option<Value>) {
        *self.active.write().unwrap_or_else(PoisonError::into_inner) = view;
    }

    /// `task.snapshot.active_attempt`。
    pub fn active(&self) -> Option<Value> {
        self.active.read().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// 执行一次已批准的平台写（L6–L8）。`caller` 决定票据如何消费；任何错误都不重试。
pub async fn execute(state: &AppState, caller: Caller, args: WriteArgs, confirmation_id: Uuid) -> Result<WriteOutcome, AppError> {
    let project_id = caller.resolve_project()?;
    let _guard = state.executor.acquire().await?;
    let result = run_locked(state, &caller, project_id, &args, confirmation_id).await;
    state.executor.set_active(None);
    result
}

/// T1 之前已确定的上下文。
struct Context<'a> {
    project_id: i64,
    job: JobRow,
    caller: &'a Caller,
    user: UserInfo,
    bucket: CookieBucket,
    cookie: String,
    conversation_id: Option<i64>,
}

/// 已预占（T1）的一次尝试。
struct Run<'a> {
    ctx: Context<'a>,
    args: &'a WriteArgs,
    row: AttemptRow,
    reservation: Reservation,
    text_hash: Option<String>,
}

async fn run_locked(
    state: &AppState,
    caller: &Caller,
    project_id: i64,
    args: &WriteArgs,
    confirmation_id: Uuid,
) -> Result<WriteOutcome, AppError> {
    // L6：一次性消费票据（方向 / 动作 / 指纹 / 状态）
    let ticket = caller.consume(state, confirmation_id, project_id, args)?;
    announce_resolved(state, AUDIT_CONSUME, &ticket, "consumed", "ok", json!({ "channel": args.channel.as_str(), "via": caller.via() })).await;
    // L7 终检：岗位 / 状态 / 熔断 / 登录态 / 账号（明确不一致 → 熔断主 scope）
    let job = require_job(state, project_id, args.job_id).await?;
    ensure_open(&job)?;
    check_breaker(state, args.action, args.channel)?;
    let (bucket, cookie) = cookie_header(state, project_id)?;
    let user = check_account(state, &cookie, args.action.main_scope()).await?;
    state.executor.set_active(Some(WriteAttemptView::placeholder(&job, args, &now_iso())));
    // 点前同步与目标达成检查（不开尝试行）：消息与换微信都要求平台上已有会话（换微信只能在已有会话里点）
    let conversation_id = match args.action {
        WriteAction::SendMessage | WriteAction::ExchangeWechat => Some(ensure_conversation(state, project_id, job.id).await?.id),
        WriteAction::SendGreeting => {
            state.db.with_conn(move |c| ConversationRepo::by_job(c, project_id, job.id)).await?.map(|row| row.id)
        }
    };
    let ctx = Context { project_id, job, caller, user, bucket, cookie, conversation_id };
    if let Some(outcome) = already_outcome(state, project_id, &ctx.job, args, conversation_id).await? {
        return Ok(outcome);
    }
    let run = reserve(state, ctx, args, &ticket).await?;
    let view = WriteAttemptView::of(&run.row, Some(&run.ctx.job));
    publish_attempt(state, &view);
    state.executor.set_active(Some(view.to_value()));
    match args.channel {
        Channel::Page => page_channel(state, &run).await,
        Channel::Mqtt => mqtt_channel(state, &run).await,
    }
}

enum T1 {
    Reserved(i64, Reservation),
    Refused(ThrottleDecision),
}

/// T1 事务：节流预占 + `reserved` 行。预占被拒 → 429，票据已 consumed（作废），没有尝试行。
async fn reserve<'a>(state: &AppState, ctx: Context<'a>, args: &'a WriteArgs, ticket: &Ticket) -> Result<Run<'a>, AppError> {
    let text_hash = args.effective_text().map(|text| sha256_hex(text.as_bytes()));
    let (project_id, job_id, user_id, quota) = (ctx.project_id, ctx.job.id, ctx.user.user_id, args.action.quota());
    let (action, channel) = (args.action.as_str(), args.channel.as_str());
    let confirmation_id = ticket.id.to_string();
    let hashed = text_hash.clone();
    let reserved = state
        .db
        .with_conn(move |c| {
            let tx = c.unchecked_transaction()?;
            let limits = Limits::load(&tx);
            let now = OffsetDateTime::now_utc();
            match throttle::check(&tx, quota, &limits, now, now.unix_timestamp()) {
                ThrottleDecision::Reserved(reservation) => {
                    let at = iso_at(now);
                    let id = AttemptRepo::insert_reserved(
                        &tx,
                        &NewAttempt {
                            project_id,
                            job_id,
                            confirmation_id,
                            action: action.to_owned(),
                            channel: channel.to_owned(),
                            account_id: Some(user_id.to_string()),
                            quota_date: Some(reservation.quota_date.clone()),
                            reservation_json: serde_json::to_string(&reservation).expect("Reservation 只含基础类型，序列化不会失败"),
                            text_hash: hashed,
                            reserved_at: at.clone(),
                            created_at: at,
                        },
                    )?;
                    tx.commit()?;
                    Ok(T1::Reserved(id, reservation))
                }
                other => Ok(T1::Refused(other)),
            }
        })
        .await?;
    let (id, reservation) = match reserved {
        T1::Reserved(id, reservation) => (id, reservation),
        T1::Refused(refused) => return Err(throttle_refusal(refused)),
    };
    let row = state
        .db
        .with_conn(move |c| AttemptRepo::get(c, project_id, id))
        .await?
        .ok_or_else(|| AppError::internal("预占行写入后读不到"))?;
    Ok(Run { ctx, args, row, reservation, text_hash })
}

/// 页面通道（ARCH §7.11 / §7.12 / §7.14、§9.7、§11.6）：浏览器锁（忙 → `released + BROWSER_BUSY`）→ 附加已登记的 Chrome →
/// 页面步骤与身份探针 → T2 → 真实点击 → 权威核验。会话失效（`invalid session id`）只在尝试点之前重建一次。
async fn page_channel(state: &AppState, run: &Run<'_>) -> Result<WriteOutcome, AppError> {
    let guard = match state.browser_lock.try_acquire(Owner::new(LockKind::PageWrite, run.ctx.project_id, None, None), &state.task_events) {
        Ok(guard) => guard,
        Err(e) => return release(state, run, e, json!({ "reason": "browser_busy" })).await,
    };
    let result = page_locked(state, run).await;
    drop(guard);
    result
}

/// 持浏览器锁期间的页面流程。
async fn page_locked(state: &AppState, run: &Run<'_>) -> Result<WriteOutcome, AppError> {
    let mut session = match page::attach(state, run.ctx.project_id).await {
        Ok(session) => session,
        Err(e) => {
            let detail = error_detail(&e, "attach_failed");
            return release(state, run, e, detail).await;
        }
    };
    let mut prepared = prepare_page(state, &session, run).await;
    if let Err(e) = &prepared
        && e.details["reason"].as_str() == Some("invalid_session_id")
    {
        // 会话失联：只在这里（尝试点之前）关掉并重建一次，不另起 Chrome
        tracing::warn!(attempt_id = run.row.id, "webdriver session lost before the attempt point; rebuilding once");
        session.close().await;
        session = match page::attach(state, run.ctx.project_id).await {
            Ok(session) => session,
            Err(e) => {
                let detail = error_detail(&e, "attach_failed");
                return release(state, run, e, detail).await;
            }
        };
        prepared = prepare_page(state, &session, run).await;
    }
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(e) => {
            session.close().await;
            return page_failure(state, run, e).await;
        }
    };
    // 页面已判定目标达成：没有平台写入，不越过尝试点
    let settled_early = match &prepared {
        Prepared::AlreadyGreeted => Some(already_greeted_on_page(state, run).await),
        Prepared::AlreadyExchanged { cards } => Some(already_exchanged_on_page(state, run, *cards).await),
        Prepared::Greeting { .. } | Prepared::Message { .. } | Prepared::Exchange { .. } => None,
    };
    if let Some(result) = settled_early {
        session.close().await;
        return result;
    }
    // T2：越过尝试点（持久化 `attempted` 之后才真实点击）
    let row = match commit_attempt(state, run).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            session.close().await;
            return Err(AppError::internal("尝试已不在 reserved 状态（可能已被启动对账终结），未点击"));
        }
        Err(e) => {
            session.close().await;
            return release(state, run, e, json!({ "reason": "commit_failed" })).await;
        }
    };
    let view = WriteAttemptView::of(&row, Some(&run.ctx.job));
    publish_attempt(state, &view);
    state.executor.set_active(Some(view.to_value()));
    // 尝试点之后的动作。换微信要在这个会话里等交换卡片出现，所以会话保持到动作结束才关（§7.14）
    let sent = match &prepared {
        Prepared::Greeting { target } => Sent::Clicked(greet::send(&session, target).await),
        Prepared::Message { send_selector } => {
            Sent::Clicked(message::send(&session, run.args.effective_text().unwrap_or_default(), send_selector.as_deref()).await)
        }
        Prepared::Exchange { target, cards } => {
            Sent::Exchanged(exchange_after_click(&session, target, *cards, state.executor.limits().exchange_wait).await)
        }
        Prepared::AlreadyGreeted | Prepared::AlreadyExchanged { .. } => {
            return Err(AppError::internal("页面已判定目标已达成，不应越过尝试点"))
        }
    };
    session.close().await;
    match sent {
        Sent::Clicked(Ok(Clicked::VerifyPage { url })) | Sent::Exchanged(Ok(Exchanged::VerifyPage { url })) => {
            verify_page_rejected(state, run, url).await
        }
        Sent::Clicked(Ok(Clicked::Done { fallback, dialog })) => verify_page_write(state, run, fallback, dialog).await,
        Sent::Clicked(Ok(Clicked::NotPerformed { reason })) | Sent::Exchanged(Ok(Exchanged::NotPerformed { reason })) => {
            unverified(state, run, json!({ "click": "not_performed", "reason": reason })).await
        }
        Sent::Clicked(Err(e)) | Sent::Exchanged(Err(e)) => {
            unverified(state, run, json!({ "click": "failed", "error": e.code.as_str() })).await
        }
        Sent::Exchanged(Ok(Exchanged::Waited { before, extra, wait })) => match wait {
            Ok(CardWait::VerifyPage { url }) => verify_page_rejected(state, run, url).await,
            Ok(CardWait::Increased(after)) => exchange_verified(state, run, before, after, &extra).await,
            Ok(CardWait::NotIncreased(after)) => {
                unverified(
                    state,
                    run,
                    with_extra(json!({ "verify": "exchange_cards_not_increased", "before": before, "after": after }), &extra),
                )
                .await
            }
            // 点击已经发出，等卡片期间页面 / WebDriver 读不到状态：只能判未核验
            Err(code) => unverified(state, run, with_extra(json!({ "verify": "exchange_state_failed", "error": code.as_str() }), &extra)).await,
        },
    }
}

/// 尝试点之后的动作结果（会话关闭之前）。
enum Sent {
    /// 招呼点击 / 消息发送：随后经平台接口权威核验。
    Clicked(Result<Clicked, AppError>),
    /// 换微信：点击并等完交换卡片。
    Exchanged(Result<Exchanged, AppError>),
}

/// 换微信点击之后的结论（会话关闭之前）。
enum Exchanged {
    VerifyPage { url: String },
    NotPerformed { reason: String },
    /// 点击已发出并等完了卡片：`wait` 是等待结果（`Err` = 等待期间读不到页面状态），`extra` 是点击诊断（回退 / 弹层）。
    Waited { before: u64, extra: Value, wait: Result<CardWait, ErrorCode> },
}

/// 尝试点之后（会话保持打开）：Actions 点「换微信」（弹出确认弹层时只点其中标出的「确定」）→ 等交换卡片数超过点击前
/// （≤ `wait`）。点击发出之后的任何失败（含等待期间读不到状态）都折进 [`Exchanged::Waited`]，由调用方判 `unverified`；
/// 这里只可能因 [`wechat::send`] 自身的错误返回 `Err`。
async fn exchange_after_click(session: &Session, target: &Value, before: u64, wait: Duration) -> Result<Exchanged, AppError> {
    match wechat::send(session, target).await? {
        Clicked::VerifyPage { url } => Ok(Exchanged::VerifyPage { url }),
        Clicked::NotPerformed { reason } => Ok(Exchanged::NotPerformed { reason }),
        Clicked::Done { fallback, dialog } => {
            let extra = Clicked::Done { fallback, dialog }.detail();
            let wait = wechat::wait_cards(session, before, wait).await.map_err(|e| e.code);
            Ok(Exchanged::Waited { before, extra, wait })
        }
    }
}

/// 点击之后落在安全验证页（招呼 / 消息 / 换微信）：按平台拒绝处理，熔断 `page_write`（另加主 scope）。
async fn verify_page_rejected(state: &AppState, run: &Run<'_>, url: String) -> Result<WriteOutcome, AppError> {
    rejected(state, run, json!({ "reason": "verify_page", "url": url }), "verify_page", "点击后进入安全验证页", &[Scope::PageWrite]).await
}

/// 尝试点之前页面准备完毕的形态。
enum Prepared {
    /// 页面已判定招呼发过（按钮是「继续沟通 / 已沟通」）。
    AlreadyGreeted,
    /// 「立即沟通」可以点击：`target` 是限定在命中元素上的定位参数。
    Greeting { target: Value },
    /// 输入框与发送按钮就绪：`send_selector` 传给写脚本。
    Message { send_selector: Option<String> },
    /// 会话里已有交换卡片：已换过。
    AlreadyExchanged { cards: u64 },
    /// 「换微信」可以点击：`target` 是打在命中元素上的定位参数，`cards` 是点击前的交换卡片数。
    Exchange { target: Value, cards: u64 },
}

/// 尝试点之前的页面步骤（ARCH §10.2 步骤 6 的顺序）：导航 → 页面守卫 → 身份探针（不一致时零点击）→ 定位与点击 →
/// 按钮 / 输入框状态 / 交换卡片数。错误里 `details.reason = invalid_session_id` 的由调用方重建会话后再来一次。
async fn prepare_page(state: &AppState, session: &Session, run: &Run<'_>) -> Result<Prepared, AppError> {
    match run.args.action {
        WriteAction::SendGreeting => {
            greet::open(session, &run.ctx.job).await?;
            check_page_identity(state, session).await?;
            greet::before(session, &run.ctx.job).await?;
            Ok(match greet::button(session).await? {
                greet::ChatButton::Ready { target } => Prepared::Greeting { target },
                greet::ChatButton::AlreadyGreeted => Prepared::AlreadyGreeted,
            })
        }
        WriteAction::SendMessage => {
            message::open(session).await?;
            check_page_identity(state, session).await?;
            let input = message::before(session, &run.ctx.job).await?;
            Ok(Prepared::Message { send_selector: input.send_selector })
        }
        WriteAction::ExchangeWechat => {
            wechat::open(session).await?;
            check_page_identity(state, session).await?;
            Ok(match wechat::before(session, &run.ctx.job).await? {
                wechat::Exchange::AlreadyExchanged { cards } => Prepared::AlreadyExchanged { cards },
                wechat::Exchange::Ready { target, cards } => Prepared::Exchange { target, cards },
            })
        }
    }
}

/// 页面身份探针（ARCH §11.6）：明确不一致 → `BOSS_ACCOUNT_MISMATCH`（调用方熔断主 scope）；未登录 → `COOKIE_EXPIRED`；
/// 探针失败 → 本地错误 `PLATFORM_UNAVAILABLE`，都不越过尝试点。
async fn check_page_identity(state: &AppState, session: &Session) -> Result<(), AppError> {
    page::identity_error(&page::read_identity(session).await, page::bound_account(state).await)
}

/// 页面按钮已是「继续沟通 / 已沟通」（AC-10-9 / AC-10-20）：没有平台写入，尝试行 `released + already_greeted`；
/// 平台好友列表里配对到会话时以它为准落库（含 HR 信息），否则沿用 / 补建本地行。
async fn already_greeted_on_page(state: &AppState, run: &Run<'_>) -> Result<WriteOutcome, AppError> {
    let friend = platform_friend(state, &run.ctx.cookie, &run.ctx.job).await.ok().flatten();
    let settled = settle(
        state,
        run,
        Settle {
            status: RELEASED,
            result: Some(RESULT_ALREADY_GREETED),
            error_code: None,
            detail: json!({ "reason": "chat_button_already_greeted" }),
            message: None,
            message_sent_at: None,
            mark: Mark::Greeting { friend: friend.as_ref() },
        },
    )
    .await?;
    complete(state, run, settled, OutcomeStatus::AlreadyGreeted, vec!["该岗位已建立会话（页面上已是「继续沟通 / 已沟通」），未重复发送".to_owned()]).await
}

/// 会话里已有交换卡片（AC-10-24）：没有点击，尝试行 `released + already_exchanged`，会话行记 `already_exchanged`。
async fn already_exchanged_on_page(state: &AppState, run: &Run<'_>, cards: u64) -> Result<WriteOutcome, AppError> {
    let settled = settle(
        state,
        run,
        Settle {
            status: RELEASED,
            result: Some(RESULT_ALREADY_EXCHANGED),
            error_code: None,
            detail: json!({ "reason": "exchange_cards_present", "cards": cards }),
            message: None,
            message_sent_at: None,
            mark: Mark::Exchange { state: WECHAT_ALREADY_EXCHANGED },
        },
    )
    .await?;
    complete(state, run, settled, OutcomeStatus::AlreadyExchanged, vec!["该会话里已经有交换微信卡片，未重复点击「换微信」".to_owned()]).await
}

/// 换微信核验通过：交换卡片数超过点击前（页面上的权威结果），会话行记 `exchange_verified`。
async fn exchange_verified(state: &AppState, run: &Run<'_>, before: u64, after: u64, extra: &Value) -> Result<WriteOutcome, AppError> {
    let settled = settle(
        state,
        run,
        Settle {
            status: COMPLETED,
            result: Some(RESULT_VERIFIED),
            error_code: None,
            detail: with_extra(json!({ "verify": "exchange_cards", "before": before, "after": after }), extra),
            message: None,
            message_sent_at: None,
            mark: Mark::Exchange { state: WECHAT_EXCHANGE_VERIFIED },
        },
    )
    .await?;
    complete(state, run, settled, OutcomeStatus::ExchangeVerified, vec![]).await
}

/// 点击已发出之后：招呼以好友列表核验；消息先在好友列表里定位收件人，再以平台历史精确核验。点击诊断并入尝试行详情。
async fn verify_page_write(state: &AppState, run: &Run<'_>, fallback: bool, dialog: Dialog) -> Result<WriteOutcome, AppError> {
    let extra = Clicked::Done { fallback, dialog }.detail();
    match run.args.action {
        WriteAction::SendGreeting => verify_greeting(state, run, &run.ctx.cookie, &extra).await,
        WriteAction::SendMessage => {
            let friend = match platform_friend(state, &run.ctx.cookie, &run.ctx.job).await {
                Ok(friend) => friend,
                Err(e) => return unverified(state, run, with_extra(json!({ "verify": "friend_list_failed", "error": e.to_string() }), &extra)).await,
            };
            let Some(friend) = friend else {
                return unverified(state, run, with_extra(json!({ "verify": "friend_list_not_found" }), &extra)).await;
            };
            let text = run.args.effective_text().unwrap_or_default();
            verify_message(state, run, &run.ctx.cookie, friend.uid, &friend.encrypt_boss_id, text, &extra).await
        }
        WriteAction::ExchangeWechat => Err(AppError::internal("换微信以页面卡片数核验，不走平台接口核验")),
    }
}

/// 平台好友列表里该岗位的会话（按 `encrypt_job_id`）；岗位没有 `encrypt_job_id` → `None`，拉取失败 → 原错误。
async fn platform_friend(state: &AppState, cookie: &str, job: &JobRow) -> Result<Option<Friend>, AppError> {
    let Some(encrypt_job_id) = job.encrypt_job_id.as_deref().filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    Ok(state.zhipin.fetch_friend_list(cookie).await?.find(encrypt_job_id).cloned())
}

/// 把页面点击的诊断（回退 / 弹窗）并入核验详情（核验详情自己的键优先）。
fn with_extra(mut detail: Value, extra: &Value) -> Value {
    if let (Some(detail), Some(extra)) = (detail.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            detail.entry(key).or_insert_with(|| value.clone());
        }
    }
    detail
}

/// 尝试点之前的页面失败：验证页 → 熔断 `page_write`（招呼 / 消息另加 `send`）；明确身份不一致 → 熔断主 scope；
/// 其余（登录页 / 没有已登记实例 / ChromeDriver 不可用 / 节点未找到 / 按钮不可用）不熔断。一律 `released`；
/// 「换微信」按钮不可用时会话行另记 `failed`（ARCH §14.2：换微信的终态都落 `wechat_exchange_state`）。
async fn page_failure(state: &AppState, run: &Run<'_>, err: AppError) -> Result<WriteOutcome, AppError> {
    let (scopes, reason) = match err.code {
        ErrorCode::VerifyPage => (page_verify_scopes(run.args.action), "verify_page"),
        ErrorCode::BossAccountMismatch => (vec![run.args.action.main_scope()], "page_identity_mismatch"),
        _ => (Vec::new(), ""),
    };
    for scope in scopes {
        if let Err(e) = trip_breaker(state, scope, reason).await {
            tracing::error!(error = %e, "page write failed before the attempt point but breaker trip failed");
        }
    }
    let detail = error_detail(&err, "page_step_failed");
    let mark = match (run.args.action, err.code) {
        (WriteAction::ExchangeWechat, ErrorCode::ActionDisabled) => Mark::Exchange { state: WECHAT_FAILED },
        _ => Mark::None,
    };
    release_with(state, run, err, detail, mark).await
}

/// 页面落在验证页时要熔断的 scope（§11.6：招呼 / 消息 `page_write + send`，换微信只有 `page_write`）。
fn page_verify_scopes(action: WriteAction) -> Vec<Scope> {
    match action.main_scope() {
        Scope::Send => vec![Scope::PageWrite, Scope::Send],
        scope => vec![scope],
    }
}

/// 错误的 `details` → 尝试行的 `detail_json`：没有原因键时按错误码补一个（其余用 `fallback`）。
fn error_detail(err: &AppError, fallback: &str) -> Value {
    let mut detail = err.details.clone();
    if let Some(map) = detail.as_object_mut()
        && !map.contains_key("reason")
    {
        let reason = match err.code {
            ErrorCode::BossAccountMismatch => "account_mismatch",
            ErrorCode::LoginRequired => "login_required",
            _ => fallback,
        };
        map.insert("reason".to_owned(), json!(reason));
    }
    detail
}

/// MQTT 通道（ADR-029）：口令 → 好友列表（定位收件人 / 点前已建立会话判定）→ CONNECT / CONNACK → T2 → PUBLISH → PUBACK → 核验。
async fn mqtt_channel(state: &AppState, run: &Run<'_>) -> Result<WriteOutcome, AppError> {
    let Run { ctx, args, .. } = run;
    let (job, user, bucket, cookie) = (&ctx.job, &ctx.user, &ctx.bucket, &ctx.cookie);
    let not_ready = |message: &str| AppError::cookie_not_ready(message);
    let Some(token) = user.token.as_deref().map(str::trim).filter(|t| !t.is_empty()) else {
        let err = not_ready("方向登录态缺少账号 token，无法建立 MQTT 通道，请刷新登录态或改用页面通道");
        return release(state, run, err, json!({ "reason": "token_missing" })).await;
    };
    // 口令 wt2：`get/wt`，失败或没有则退回 Cookie 里的 wt2
    let wt2 = match state.zhipin.fetch_wt2(cookie).await {
        Ok(Some(wt2)) => Some(wt2),
        Ok(None) => bucket.value("wt2").map(str::to_owned),
        Err(e) => {
            tracing::warn!(error = %e, "get/wt 失败，退回 Cookie wt2");
            bucket.value("wt2").map(str::to_owned)
        }
    };
    let Some(wt2) = wt2.filter(|w| !w.trim().is_empty()) else {
        let err = not_ready("方向登录态缺少 wt2，无法建立 MQTT 通道，请刷新登录态或改用页面通道");
        return release(state, run, err, json!({ "reason": "wt2_missing" })).await;
    };
    let friends = match state.zhipin.fetch_friend_list(cookie).await {
        Ok(list) => list,
        Err(e) => return release(state, run, e, json!({ "reason": "friend_list_failed" })).await,
    };
    let encrypt_job_id = job.encrypt_job_id.as_deref().filter(|id| !id.is_empty());
    let friend = encrypt_job_id.and_then(|id| friends.find(id));
    // 截断列表里的“未找到”只是未知，不能当成平台不存在；否则旧会话可能收到重复招呼。
    if friend.is_none() && friends.truncated {
        let err = AppError::new(
            ErrorCode::PlatformUnavailable,
            "平台好友列表超过 5 页且未找到该岗位，无法可靠判断会话状态；请稍后在 BOSS 中核对后重试",
        )
        .with_details(json!({ "reason": "friend_list_truncated", "pages": friends.pages }));
        return release(state, run, err, json!({ "reason": "friend_list_truncated" })).await;
    }
    // ✱ 招呼的对象还不是好友：收件人只能取自岗位卡片
    let greeting_target = mqtt_target_from_job(job);
    let (target_id, target) = match args.action {
        WriteAction::SendGreeting => {
            if let Some(friend) = friend {
                let settled = settle(
                    state,
                    run,
                    Settle {
                        status: RELEASED,
                        result: Some(RESULT_ALREADY_GREETED),
                        error_code: None,
                        detail: json!({ "reason": "already_in_friend_list" }),
                        message: None,
                        message_sent_at: None,
                        mark: Mark::Greeting { friend: Some(friend) },
                    },
                )
                .await?;
                return complete(state, run, settled, OutcomeStatus::AlreadyGreeted, vec!["该岗位已建立会话（招呼已发送过），未重复发送".to_owned()]).await;
            }
            match greeting_target.as_ref() {
                Some((encrypt_boss_id, uid)) => {
                    (encrypt_boss_id.clone(), MqttTarget { uid: *uid, encrypt_boss_id, friend_source: 1 })
                }
                None => {
                    let err = AppError::new(
                        ErrorCode::PlatformUnavailable,
                        "岗位缺少 HR 平台标识，MQTT 无法定位收件人；请改用页面通道（channel=page）",
                    );
                    return release(state, run, err, json!({ "reason": "mqtt_target_missing" })).await;
                }
            }
        }
        WriteAction::SendMessage => {
            let Some(friend) = friend else {
                let err = AppError::new(
                    ErrorCode::ConversationNotFound,
                    "平台好友列表里没有该岗位的会话，无法投递消息；请先发送默认招呼",
                )
                .with_details(json!({ "job_id": job.id, "hint": "send_greeting" }));
                return release(state, run, err, json!({ "reason": "no_platform_conversation" })).await;
            };
            (friend.encrypt_boss_id.clone(), MqttTarget { uid: friend.uid, encrypt_boss_id: friend.encrypt_boss_id.as_str(), friend_source: friend.friend_source })
        }
        WriteAction::ExchangeWechat => return Err(AppError::internal("exchange_wechat 不支持 MQTT 通道")),
    };
    let creds = MqttCredentials { cookie_header: cookie.clone(), user_id: user.user_id, token: token.to_owned(), wt2 };
    let mut session = match state.executor.mqtt().connect(&creds).await {
        Ok(session) => session,
        Err(e) => return release(state, run, mqtt_connect_error(&e), json!({ "reason": "mqtt_connect_failed" })).await,
    };
    // T2：越过尝试点（持久化 `attempted` 之后才 PUBLISH）
    let row = match commit_attempt(state, run).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            session.disconnect().await;
            return Err(AppError::internal("尝试已不在 reserved 状态（可能已被启动对账终结），未发送"));
        }
        Err(e) => {
            session.disconnect().await;
            return release(state, run, e, json!({ "reason": "commit_failed" })).await;
        }
    };
    let view = WriteAttemptView::of(&row, Some(job));
    publish_attempt(state, &view);
    state.executor.set_active(Some(view.to_value()));
    let text = args.effective_text().unwrap_or_default();
    let outcome = session.publish_text(&target, text).await;
    session.disconnect().await;
    match outcome {
        PublishOutcome::Rejected { code } => {
            rejected(state, run, json!({ "code": code }), &format!("publish_rejected:{code}"), &format!("业务码 {code}"), &[]).await
        }
        PublishOutcome::Unknown => unverified(state, run, json!({ "verify": "publish_unknown", "reason": "no_puback" })).await,
        PublishOutcome::Acked => match args.action {
            WriteAction::SendGreeting => verify_greeting(state, run, cookie, &json!({})).await,
            WriteAction::SendMessage => verify_message(state, run, cookie, target.uid, &target_id, text, &json!({})).await,
            WriteAction::ExchangeWechat => Err(AppError::internal("exchange_wechat 不支持 MQTT 通道")),
        },
    }
}

/// 平台明确拒绝（只来自点击 / PUBLISH 本身的业务响应，或点击后落在安全验证页）：`completed + rejected`，
/// 熔断主 scope 与 `also`（§11.6：验证页另加 `page_write`）。`detail` 进尝试行，`label` 进返回给用户的提示。
async fn rejected(
    state: &AppState,
    run: &Run<'_>,
    detail: Value,
    reason: &str,
    label: &str,
    also: &[Scope],
) -> Result<WriteOutcome, AppError> {
    let settled = settle(
        state,
        run,
        Settle {
            status: COMPLETED,
            result: Some(RESULT_REJECTED),
            error_code: Some(ErrorCode::PlatformRejected.as_str()),
            detail: detail.clone(),
            message: Some((REJECTED, None)),
            message_sent_at: None,
            // 换微信没有平台接口可查：会话行记 failed（平台拒绝归 failed）
            mark: match run.args.action {
                WriteAction::ExchangeWechat => Mark::Exchange { state: WECHAT_FAILED },
                _ => Mark::None,
            },
        },
    )
    .await?;
    let main = run.args.action.main_scope();
    let mut scopes: Vec<Scope> = also.to_vec();
    if !scopes.contains(&main) {
        scopes.push(main);
    }
    for scope in scopes {
        if let Err(e) = trip_breaker(state, scope, reason).await {
            tracing::error!(error = %e, "platform write rejected but breaker trip failed");
        }
    }
    complete(
        state,
        run,
        settled,
        OutcomeStatus::Rejected,
        vec![format!("平台明确拒绝了这次发送（{label}），发送通道已暂停，请在设置中确认并解除")],
    )
    .await
}

/// 点后无法判定：`needs_manual_review + unverified`，不熔断、不重发。
async fn unverified(state: &AppState, run: &Run<'_>, detail: Value) -> Result<WriteOutcome, AppError> {
    let message = (run.args.action == WriteAction::SendMessage).then_some((UNVERIFIED, None));
    let mark = match run.args.action {
        WriteAction::ExchangeWechat => Mark::Exchange { state: UNVERIFIED },
        _ => Mark::None,
    };
    let settled = settle(state, run, Settle { status: NEEDS_REVIEW, result: Some(RESULT_UNVERIFIED), error_code: None, detail, message, message_sent_at: None, mark }).await?;
    complete(state, run, settled, OutcomeStatus::Unverified, vec![WARNING_UNVERIFIED.to_owned(), WARNING_REVIEW.to_owned()]).await
}

/// 招呼核验：好友列表里出现该岗位的会话即已送达。`extra` 是页面点击的诊断（MQTT 传空对象），并入尝试行详情。
async fn verify_greeting(state: &AppState, run: &Run<'_>, cookie: &str, extra: &Value) -> Result<WriteOutcome, AppError> {
    match run.ctx.job.encrypt_job_id.as_deref().filter(|id| !id.is_empty()) {
        Some(encrypt_job_id) => {
            let plan = state.executor.limits().verify;
            let mut found = None;
            let mut failure = None;
            for attempt in 1..=plan.attempts {
                if attempt > 1 {
                    tokio::time::sleep(plan.interval).await;
                }
                match state.zhipin.fetch_friend_list(cookie).await {
                    Ok(list) => {
                        if let Some(friend) = list.find(encrypt_job_id) {
                            found = Some(friend.clone());
                            break;
                        }
                    }
                    Err(e) => {
                        failure = Some(e.to_string());
                        break;
                    }
                }
            }
            match found {
                Some(friend) => {
                    let settled = settle(
                        state,
                        run,
                        Settle {
                            status: COMPLETED,
                            result: Some(RESULT_VERIFIED),
                            error_code: None,
                            detail: with_extra(json!({ "verify": "friend_list" }), extra),
                            message: None,
                            message_sent_at: None,
                            mark: Mark::Greeting { friend: Some(&friend) },
                        },
                    )
                    .await?;
                    complete(state, run, settled, OutcomeStatus::GreetingVerified, vec![]).await
                }
                None => {
                    let mut detail = json!({ "verify": "friend_list_not_found", "attempts": plan.attempts });
                    if let Some(error) = failure {
                        detail = json!({ "verify": "friend_list_failed", "error": error });
                    }
                    unverified(state, run, with_extra(detail, extra)).await
                }
            }
        }
        None => unverified(state, run, with_extra(json!({ "verify": "no_encrypt_job_id" }), extra)).await,
    }
}

/// 消息核验：平台历史里出现「本人 → 目标、文本完全相同」的外发条目。`extra` 同 [`verify_greeting`]。
async fn verify_message(
    state: &AppState,
    run: &Run<'_>,
    cookie: &str,
    target_uid: i64,
    target_id: &str,
    text: &str,
    extra: &Value,
) -> Result<WriteOutcome, AppError> {
    let (verified, sent_at) = match state
        .zhipin
        .verify_outgoing_with(cookie, target_id, run.ctx.user.user_id, target_uid, text, state.executor.limits().verify)
        .await
    {
        VerifyOutcome::Verified { attempt, sent_at } => (attempt, sent_at),
        VerifyOutcome::NotFound { attempts } => {
            return unverified(state, run, with_extra(json!({ "verify": "history_not_found", "attempts": attempts }), extra)).await
        }
        VerifyOutcome::Failed { attempts, error } => {
            return unverified(state, run, with_extra(json!({ "verify": "history_failed", "attempts": attempts, "error": error }), extra)).await
        }
    };
    let content = mask_text(text);
    let settled = settle(
        state,
        run,
        Settle {
            status: COMPLETED,
            result: Some(RESULT_VERIFIED),
            error_code: None,
            detail: with_extra(json!({ "verify": "history", "attempt": verified }), extra),
            message: Some((MESSAGE_VERIFIED, Some(&content))),
            // 平台条目的时间：之后的历史同步按它去重，不会再插一条平台副本
            message_sent_at: sent_at,
            mark: Mark::Message,
        },
    )
    .await?;
    complete(state, run, settled, OutcomeStatus::MessageVerified, vec![]).await
}

/// T3 的内容。
struct Settle<'a> {
    status: &'static str,
    result: Option<&'static str>,
    error_code: Option<&'a str>,
    detail: Value,
    /// 外发消息行：(送达状态, 脱敏内容)（仅 [`Mark::Message`]）。
    message: Option<(&'static str, Option<&'a str>)>,
    /// 外发消息行与「最近一条消息」的时间：核验命中平台条目时取平台时间（之后的历史同步按它去重），没有则取本事务时间。
    message_sent_at: Option<String>,
    mark: Mark<'a>,
}

enum Mark<'a> {
    None,
    /// 会话行以平台好友为准 upsert（有 `friend` 时）或沿用 / 补建本地行，并写 `greeting_sent_at`。
    Greeting { friend: Option<&'a Friend> },
    /// 最近一条消息为本人外发。
    Message,
    /// 会话行的 `wechat_exchange_state` 置为 `state`（须有会话行：换微信只在已有会话里发生）。
    Exchange { state: &'static str },
}

struct Settled {
    row: AttemptRow,
    conversation: Option<ConversationRow>,
    delivery_state: Option<&'static str>,
}

/// T3 事务：终结尝试行、推进外发消息行与会话行，然后发事件与审计。
async fn settle(state: &AppState, run: &Run<'_>, settle: Settle<'_>) -> Result<Settled, AppError> {
    let Settle { status, result, error_code, detail, message, message_sent_at, mark } = settle;
    let (project_id, job_id, attempt_id, conversation_id) = (run.ctx.project_id, run.ctx.job.id, run.row.id, run.ctx.conversation_id);
    let confirmation_id = run.row.confirmation_id.clone();
    // 事务闭包须为 `'static`：引用型字段先转成拥有所有权的值
    let error_code = error_code.map(str::to_owned);
    let (delivery_state, content) = match message {
        Some((state, content)) => (Some(state), content.map(str::to_owned)),
        None => (None, None),
    };
    let (is_greeting, is_message) = (matches!(mark, Mark::Greeting { .. }), matches!(mark, Mark::Message));
    let wechat_state = match mark {
        Mark::Exchange { state } => Some(state),
        _ => None,
    };
    let friend = match &mark {
        Mark::Greeting { friend } => friend.cloned(),
        _ => None,
    };
    let detail_text = detail.to_string();
    let at = now_iso();
    let (row, conversation) = state
        .db
        .with_conn(move |c| {
            let tx = c.unchecked_transaction()?;
            AttemptRepo::finish(&tx, attempt_id, status, result, error_code.as_deref(), Some(&detail_text), &at)?;
            let sent_at = message_sent_at.or_else(|| is_message.then(|| at.clone()));
            if let Some(state) = delivery_state
                && let Some(row) = ChatMessageRepo::by_confirmation(&tx, &confirmation_id)?
            {
                ChatMessageRepo::update_delivery(&tx, row.id, state, content.as_deref(), sent_at.as_deref())?;
            }
            // 发招呼 / 发消息成功（含平台判定「已发过」）都是用户在会话里操作：会话标记已读；换微信不动未读数
            let conversation = if is_greeting {
                let id = match &friend {
                    Some(friend) => {
                        let hr_name = friend.hr_name.as_deref().map(mask_text);
                        let hr_title = friend.hr_title.as_deref().map(mask_text);
                        ConversationRepo::upsert_from_platform(&tx, project_id, job_id, &friend.encrypt_boss_id, hr_name.as_deref(), hr_title.as_deref(), &at)?
                    }
                    None => match conversation_id {
                        Some(id) => id,
                        None => ConversationRepo::ensure_local(&tx, project_id, job_id, &at)?,
                    },
                };
                ConversationRepo::set_greeting_sent(&tx, id, &at)?;
                ConversationRepo::mark_read(&tx, id, &at)?;
                ConversationRepo::get(&tx, project_id, id)?
            } else if is_message {
                let Some(id) = conversation_id else { return Err(rusqlite::Error::InvalidQuery) };
                ConversationRepo::set_last_message(&tx, id, OUTGOING, sent_at.as_deref().unwrap_or(&at))?;
                ConversationRepo::mark_read(&tx, id, &at)?;
                ConversationRepo::get(&tx, project_id, id)?
            } else if let Some(wechat_state) = wechat_state {
                let Some(id) = conversation_id else { return Err(rusqlite::Error::InvalidQuery) };
                ConversationRepo::set_wechat_state(&tx, id, wechat_state, &at)?;
                ConversationRepo::get(&tx, project_id, id)?
            } else {
                match conversation_id {
                    Some(id) => ConversationRepo::get(&tx, project_id, id)?,
                    None => None,
                }
            };
            let row = AttemptRepo::get(&tx, project_id, attempt_id)?.ok_or_else(|| rusqlite::Error::QueryReturnedNoRows)?;
            tx.commit()?;
            Ok((row, conversation))
        })
        .await?;
    Ok(Settled { row, conversation, delivery_state })
}

/// 终态之后：事件 + 审计 + 组装结果（会话详情重新读取本地库）。
async fn complete(
    state: &AppState,
    run: &Run<'_>,
    settled: Settled,
    status: OutcomeStatus,
    warnings: Vec<String>,
) -> Result<WriteOutcome, AppError> {
    announce(state, run, &settled).await;
    // 执行器自己重读会话不标记已读（已读只在上面的事务里按动作写）
    let conversation = conversations::get_by_job(state, run.ctx.project_id, run.ctx.job.id, false, HISTORY_LIMIT, ReadMark::KeepUnread).await?;
    Ok(WriteOutcome { status, attempt: Some(WriteAttemptView::of(&settled.row, Some(&run.ctx.job))), conversation, warnings })
}

/// 尝试进入终态（含 `released`）：`attempt.update`（task bus）、`conversation.update`（agent bus）、审计 `platform.write`。
async fn announce(state: &AppState, run: &Run<'_>, settled: &Settled) {
    let view = WriteAttemptView::of(&settled.row, Some(&run.ctx.job));
    publish_attempt(state, &view);
    state.executor.set_active(Some(view.to_value()));
    if let Some(conversation) = &settled.conversation {
        publish_conversation(state, conversation.id, run.ctx.job.id, conversation, settled.delivery_state);
    }
    audit_platform_write(state, &settled.row, Some(&run.ctx.job)).await;
}

/// 尝试点之前失败：`released` + 错误码，把原错误返回给调用方（不重试、不换通道）。
async fn release(state: &AppState, run: &Run<'_>, err: AppError, detail: Value) -> Result<WriteOutcome, AppError> {
    release_with(state, run, err, detail, Mark::None).await
}

/// [`release`]：另按 `mark` 推进会话行（换微信按钮不可用 → `wechat_exchange_state = failed`）。
async fn release_with(state: &AppState, run: &Run<'_>, err: AppError, detail: Value, mark: Mark<'_>) -> Result<WriteOutcome, AppError> {
    tracing::warn!(attempt_id = run.row.id, code = err.code.as_str(), "platform write released before attempt point");
    let code = err.code.as_str();
    match settle(state, run, Settle { status: RELEASED, result: None, error_code: Some(code), detail, message: None, message_sent_at: None, mark }).await {
        Ok(settled) => announce(state, run, &settled).await,
        Err(e) => tracing::error!(attempt_id = run.row.id, error = %e, "releasing attempt failed"),
    }
    Err(err)
}

/// T2 事务：`reserved → attempted`、写入节流、消息的外发 `pending` 行——全部在 PUBLISH 之前持久化。
async fn commit_attempt(state: &AppState, run: &Run<'_>) -> Result<Option<AttemptRow>, AppError> {
    let Run { ctx, args, row, reservation, text_hash, .. } = run;
    let (attempt_id, conversation_id) = (row.id, ctx.conversation_id);
    let project_id = ctx.project_id;
    let (point, source) = (args.action.attempt_point(args.channel).as_str(), ctx.caller.message_source());
    let is_message = args.action == WriteAction::SendMessage;
    let (reservation, text_hash, confirmation_id) = (reservation.clone(), text_hash.clone(), row.confirmation_id.clone());
    // `attempted_at` 与节流里的 `last_send_ts` 取同一时刻：补录「未发送」时按 `attempted_at` 精确退还
    let now = OffsetDateTime::now_utc();
    let (attempted_ts, at) = (now.unix_timestamp(), iso_at(now));
    state
        .db
        .with_conn(move |c| {
            let tx = c.unchecked_transaction()?;
            if !AttemptRepo::mark_attempted(&tx, attempt_id, point, &at)? {
                return Ok(None);
            }
            throttle::commit_attempt(&tx, &reservation, attempted_ts, &at)?;
            if is_message
                && let Some(id) = conversation_id
            {
                ChatMessageRepo::insert_outgoing(&tx, id, source, &confirmation_id, text_hash.as_deref().unwrap_or_default())?;
            }
            // 同一事务取回越过尝试点后的权威行；平台写入前不再有额外数据库读点。
            let row = AttemptRepo::get(&tx, project_id, attempt_id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            tx.commit()?;
            Ok(Some(row))
        })
        .await
}

/// 点前即判定目标已达成时的结果（没有尝试行）。
pub(super) async fn done(
    state: &AppState,
    project_id: i64,
    job_id: i64,
    status: OutcomeStatus,
    warnings: Vec<String>,
) -> Result<WriteOutcome, AppError> {
    let conversation = conversations::get_by_job(state, project_id, job_id, false, HISTORY_LIMIT, ReadMark::KeepUnread).await?;
    Ok(WriteOutcome { status, attempt: None, conversation, warnings })
}

/// 消息的点前同步（ARCH §10.2 会话行的第四个来源）：平台有、本地无 → 补建并拉历史；两边都没有 → `CONVERSATION_NOT_FOUND`。
pub(super) async fn ensure_conversation(state: &AppState, project_id: i64, job_id: i64) -> Result<ConversationRow, AppError> {
    conversations::ensure_local_from_platform(state, project_id, job_id).await.map_err(|e| {
        if e.code == ErrorCode::ConversationNotFound {
            AppError::new(ErrorCode::ConversationNotFound, "平台侧还没有该岗位的会话，请先发送默认招呼")
                .with_details(json!({ "job_id": job_id, "hint": "send_greeting" }))
        } else {
            e
        }
    })
}

/// ✱ MQTT 招呼的收件人：岗位 `hr` / `raw_json` 里的 `encryptBossId` 与 HR uid（BossKit 形态，未经真实响应验证）。
fn mqtt_target_from_job(job: &JobRow) -> Option<(String, i64)> {
    mqtt_target(&job.hr, &job.raw_json)
}

fn mqtt_target(hr: &Value, raw: &Value) -> Option<(String, i64)> {
    let sources = [hr, raw, &raw["boss"], &raw["bossInfo"], &raw["hr"]];
    let encrypt_boss_id = sources
        .iter()
        .find_map(|source| ["encryptBossId", "encrypt_boss_id"].iter().find_map(|key| source[*key].as_str()))
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())?;
    let uid = sources
        .iter()
        .find_map(|source| ["bossId", "bossUid", "uid", "userId"].iter().find_map(|key| positive_int(&source[*key])))?;
    Some((encrypt_boss_id, uid))
}

fn mqtt_connect_error(e: &MqttError) -> AppError {
    AppError::new(
        ErrorCode::PlatformUnavailable,
        format!("MQTT 建连失败（{e}），未发送任何内容；请确认登录态后重试或改用页面通道"),
    )
    .with_details(json!({ "reason": "mqtt_connect_failed" }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn mqtt_target_comes_from_hr_or_raw_card_with_fallbacks() {
        let raw = json!({ "encryptJobId": "J1", "bossInfo": { "encryptBossId": " B1 ", "bossId": "7" } });
        assert_eq!(mqtt_target(&json!({ "name": "王女士" }), &raw), Some(("B1".to_owned(), 7)));
        assert_eq!(mqtt_target(&json!({ "encryptBossId": "B2", "uid": 9 }), &json!({})), Some(("B2".to_owned(), 9)));
        assert_eq!(mqtt_target(&json!({}), &json!({ "boss": { "encrypt_boss_id": "B3", "userId": 0 } })), None, "uid 必须为正");
        assert_eq!(mqtt_target(&json!({ "bossId": 5 }), &json!({})), None, "缺 encryptBossId");
    }

    #[test]
    fn outcome_status_serializes_snake_case_and_maps_to_attempt_results() {
        // `status` 比尝试行的 `result` 更细（哪一种动作核验通过），序列化为 snake_case
        assert_eq!(serde_json::to_value(OutcomeStatus::GreetingVerified).unwrap(), json!("greeting_verified"));
        assert_eq!(serde_json::to_value(OutcomeStatus::AlreadyExchanged).unwrap(), json!("already_exchanged"));
        assert_eq!(serde_json::to_value(OutcomeStatus::ExchangeVerified).unwrap(), json!("exchange_verified"));
        for (status, result) in [
            (OutcomeStatus::AlreadyGreeted, RESULT_ALREADY_GREETED),
            (OutcomeStatus::AlreadyExchanged, RESULT_ALREADY_EXCHANGED),
            (OutcomeStatus::AlreadySent, RESULT_ALREADY_SENT),
            (OutcomeStatus::GreetingVerified, RESULT_VERIFIED),
            (OutcomeStatus::MessageVerified, RESULT_VERIFIED),
            (OutcomeStatus::ExchangeVerified, RESULT_VERIFIED),
            (OutcomeStatus::Unverified, RESULT_UNVERIFIED),
            (OutcomeStatus::Rejected, RESULT_REJECTED),
        ] {
            assert_eq!(status.as_str(), result);
        }
    }
}
