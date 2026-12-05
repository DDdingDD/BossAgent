//! 平台写执行（ARCH §10.2 步骤 L6–L8、§10.7、§11.6）：REST 与 MCP 共用的唯一实现 [`execute`]，在 [`PlatformWriteExecutor`]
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
use crate::browser_lock::{LockKind, Owner};
use crate::conversations::{self, cookie_header, require_job, ConversationDetail, HISTORY_LIMIT};
use crate::error::{AppError, ErrorCode};
use crate::mcp::confirm::Ticket;
use crate::mcp::{announce_resolved, AUDIT_CONSUME};
use crate::state::AppState;
use crate::storage::repos::attempts::{
    AttemptRepo, AttemptRow, NewAttempt, COMPLETED, NEEDS_REVIEW, RELEASED, RESULT_ALREADY_GREETED, RESULT_ALREADY_EXCHANGED,
    RESULT_ALREADY_SENT, RESULT_REJECTED, RESULT_UNVERIFIED, RESULT_VERIFIED,
};
use crate::storage::repos::conversations::{
    ChatMessageRepo, ConversationRepo, ConversationRow, MESSAGE_VERIFIED, OUTGOING, REJECTED, UNVERIFIED,
};
use crate::storage::repos::jobs::JobRow;
use crate::util::{iso_at, now_iso, sha256_hex};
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
}

impl Default for WriteLimits {
    fn default() -> Self {
        Self { executor_wait: EXECUTOR_WAIT, verify: VerifyPlan::default() }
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
    // 点前同步与目标达成检查（不开尝试行）
    let conversation_id = match args.action {
        WriteAction::SendMessage => Some(ensure_conversation(state, project_id, job.id).await?.id),
        _ => state.db.with_conn(move |c| ConversationRepo::by_job(c, project_id, job.id)).await?.map(|row| row.id),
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

/// 页面通道（S3 占位：ChromeDriver 尚未接入）。浏览器锁忙 → `released + BROWSER_BUSY`；否则 `released + CHROMEDRIVER_UNAVAILABLE`。
async fn page_channel(state: &AppState, run: &Run<'_>) -> Result<WriteOutcome, AppError> {
    let guard = match state.browser_lock.try_acquire(Owner::new(LockKind::PageWrite, run.ctx.project_id, None, None), &state.task_events) {
        Ok(guard) => guard,
        Err(e) => return release(state, run, e, json!({ "reason": "browser_busy" })).await,
    };
    let err = AppError::new(ErrorCode::ChromedriverUnavailable, "页面通道暂不可用：ChromeDriver 尚未接入");
    let result = release(state, run, err, json!({ "reason": "chromedriver_not_available" })).await;
    drop(guard);
    result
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
    match commit_attempt(state, run).await {
        Ok(true) => {}
        Ok(false) => {
            session.disconnect().await;
            return Err(AppError::internal("尝试已不在 reserved 状态（可能已被启动对账终结），未发送"));
        }
        Err(e) => {
            session.disconnect().await;
            return release(state, run, e, json!({ "reason": "commit_failed" })).await;
        }
    }
    let row = reload(state, run).await?;
    let view = WriteAttemptView::of(&row, Some(job));
    publish_attempt(state, &view);
    state.executor.set_active(Some(view.to_value()));
    let text = args.effective_text().unwrap_or_default();
    let outcome = session.publish_text(&target, text).await;
    session.disconnect().await;
    match outcome {
        PublishOutcome::Rejected { code } => rejected(state, run, code).await,
        PublishOutcome::Unknown => unverified(state, run, json!({ "verify": "publish_unknown", "reason": "no_puback" })).await,
        PublishOutcome::Acked => match args.action {
            WriteAction::SendGreeting => verify_greeting(state, run, cookie).await,
            WriteAction::SendMessage => verify_message(state, run, cookie, target.uid, &target_id, text).await,
            WriteAction::ExchangeWechat => Err(AppError::internal("exchange_wechat 不支持 MQTT 通道")),
        },
    }
}

/// 平台明确拒绝（点击 / PUBLISH 本身的业务码）：`completed + rejected`，熔断主 scope。
async fn rejected(state: &AppState, run: &Run<'_>, code: i64) -> Result<WriteOutcome, AppError> {
    let detail = json!({ "code": code });
    let settled = settle(
        state,
        run,
        Settle {
            status: COMPLETED,
            result: Some(RESULT_REJECTED),
            error_code: Some(ErrorCode::PlatformRejected.as_str()),
            detail: detail.clone(),
            message: Some((REJECTED, None)),
            mark: Mark::None,
        },
    )
    .await?;
    if let Err(e) = trip_breaker(state, run.args.action.main_scope(), &format!("publish_rejected:{code}")).await {
        tracing::error!(error = %e, "platform write rejected but breaker trip failed");
    }
    complete(
        state,
        run,
        settled,
        OutcomeStatus::Rejected,
        vec![format!("平台明确拒绝了这次发送（业务码 {code}），发送通道已暂停，请在设置中确认并解除")],
    )
    .await
}

/// 点后无法判定：`needs_manual_review + unverified`，不熔断、不重发。
async fn unverified(state: &AppState, run: &Run<'_>, detail: Value) -> Result<WriteOutcome, AppError> {
    let message = (run.args.action == WriteAction::SendMessage).then_some((UNVERIFIED, None));
    let settled = settle(
        state,
        run,
        Settle { status: NEEDS_REVIEW, result: Some(RESULT_UNVERIFIED), error_code: None, detail, message, mark: Mark::None },
    )
    .await?;
    complete(state, run, settled, OutcomeStatus::Unverified, vec![WARNING_UNVERIFIED.to_owned(), WARNING_REVIEW.to_owned()]).await
}

/// 招呼核验：好友列表里出现该岗位的会话即已送达。
async fn verify_greeting(state: &AppState, run: &Run<'_>, cookie: &str) -> Result<WriteOutcome, AppError> {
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
                            detail: json!({ "verify": "friend_list" }),
                            message: None,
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
                    unverified(state, run, detail).await
                }
            }
        }
        None => unverified(state, run, json!({ "verify": "no_encrypt_job_id" })).await,
    }
}

/// 消息核验：平台历史里出现「本人 → 目标、文本完全相同」的外发条目。
async fn verify_message(
    state: &AppState,
    run: &Run<'_>,
    cookie: &str,
    target_uid: i64,
    target_id: &str,
    text: &str,
) -> Result<WriteOutcome, AppError> {
    let verified = match state
        .zhipin
        .verify_outgoing_with(cookie, target_id, run.ctx.user.user_id, target_uid, text, state.executor.limits().verify)
        .await
    {
        VerifyOutcome::Verified { attempt } => attempt,
        VerifyOutcome::NotFound { attempts } => return unverified(state, run, json!({ "verify": "history_not_found", "attempts": attempts })).await,
        VerifyOutcome::Failed { attempts, error } => return unverified(state, run, json!({ "verify": "history_failed", "attempts": attempts, "error": error })).await,
    };
    let content = mask_text(text);
    let settled = settle(
        state,
        run,
        Settle {
            status: COMPLETED,
            result: Some(RESULT_VERIFIED),
            error_code: None,
            detail: json!({ "verify": "history", "attempt": verified }),
            message: Some((MESSAGE_VERIFIED, Some(&content))),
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
    /// 外发消息行：(送达状态, 脱敏内容)。`sent_at` 取本事务时间（仅 [`Mark::Message`]）。
    message: Option<(&'static str, Option<&'a str>)>,
    mark: Mark<'a>,
}

enum Mark<'a> {
    None,
    /// 会话行以平台好友为准 upsert（有 `friend` 时）或沿用 / 补建本地行，并写 `greeting_sent_at`。
    Greeting { friend: Option<&'a Friend> },
    /// 最近一条消息为本人外发。
    Message,
}

struct Settled {
    row: AttemptRow,
    conversation: Option<ConversationRow>,
    delivery_state: Option<&'static str>,
}

/// T3 事务：终结尝试行、推进外发消息行与会话行，然后发事件与审计。
async fn settle(state: &AppState, run: &Run<'_>, settle: Settle<'_>) -> Result<Settled, AppError> {
    let Settle { status, result, error_code, detail, message, mark } = settle;
    let (project_id, job_id, attempt_id, conversation_id) = (run.ctx.project_id, run.ctx.job.id, run.row.id, run.ctx.conversation_id);
    let confirmation_id = run.row.confirmation_id.clone();
    // 事务闭包须为 `'static`：引用型字段先转成拥有所有权的值
    let error_code = error_code.map(str::to_owned);
    let (delivery_state, content) = match message {
        Some((state, content)) => (Some(state), content.map(str::to_owned)),
        None => (None, None),
    };
    let (is_greeting, is_message) = (matches!(mark, Mark::Greeting { .. }), matches!(mark, Mark::Message));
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
            let sent_at = is_message.then_some(at.as_str());
            if let Some(state) = delivery_state
                && let Some(row) = ChatMessageRepo::by_confirmation(&tx, &confirmation_id)?
            {
                ChatMessageRepo::update_delivery(&tx, row.id, state, content.as_deref(), sent_at)?;
            }
            let conversation = if is_greeting {
                let id = match &friend {
                    Some(friend) => {
                        let hr_name = friend.hr_name.as_deref().map(mask_text);
                        let hr_title = friend.hr_title.as_deref().map(mask_text);
                        ConversationRepo::upsert_from_platform(&tx, project_id, job_id, &friend.encrypt_boss_id, hr_name.as_deref(), hr_title.as_deref(), &at)?
                    }
                    None => match conversation_id {
                        Some(id) => id,
                        None => ConversationRepo::ensure_local(&tx, project_id, job_id)?,
                    },
                };
                ConversationRepo::set_greeting_sent(&tx, id, &at)?;
                ConversationRepo::get(&tx, project_id, id)?
            } else if is_message {
                let Some(id) = conversation_id else { return Err(rusqlite::Error::InvalidQuery) };
                ConversationRepo::set_last_message(&tx, id, OUTGOING, &at)?;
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
    let conversation = conversations::get_by_job(state, run.ctx.project_id, run.ctx.job.id, false, HISTORY_LIMIT).await?;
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
    tracing::warn!(attempt_id = run.row.id, code = err.code.as_str(), "platform write released before attempt point");
    let code = err.code.as_str();
    match settle(state, run, Settle { status: RELEASED, result: None, error_code: Some(code), detail, message: None, mark: Mark::None }).await {
        Ok(settled) => announce(state, run, &settled).await,
        Err(e) => tracing::error!(attempt_id = run.row.id, error = %e, "releasing attempt failed"),
    }
    Err(err)
}

/// T2 事务：`reserved → attempted`、写入节流、消息的外发 `pending` 行——全部在 PUBLISH 之前持久化。
async fn commit_attempt(state: &AppState, run: &Run<'_>) -> Result<bool, AppError> {
    let Run { ctx, args, row, reservation, text_hash, .. } = run;
    let (attempt_id, conversation_id) = (row.id, ctx.conversation_id);
    let (point, source) = (args.action.attempt_point(Channel::Mqtt).as_str(), ctx.caller.message_source());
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
                return Ok(false);
            }
            throttle::commit_attempt(&tx, &reservation, attempted_ts, &at)?;
            if is_message
                && let Some(id) = conversation_id
            {
                ChatMessageRepo::insert_outgoing(&tx, id, source, &confirmation_id, text_hash.as_deref().unwrap_or_default())?;
            }
            tx.commit()?;
            Ok(true)
        })
        .await
}

async fn reload(state: &AppState, run: &Run<'_>) -> Result<AttemptRow, AppError> {
    let (project_id, id) = (run.ctx.project_id, run.row.id);
    state
        .db
        .with_conn(move |c| AttemptRepo::get(c, project_id, id))
        .await?
        .ok_or_else(|| AppError::internal("尝试行在越过尝试点后读不到"))
}

/// 点前即判定目标已达成时的结果（没有尝试行）。
pub(super) async fn done(
    state: &AppState,
    project_id: i64,
    job_id: i64,
    status: OutcomeStatus,
    warnings: Vec<String>,
) -> Result<WriteOutcome, AppError> {
    let conversation = conversations::get_by_job(state, project_id, job_id, false, HISTORY_LIMIT).await?;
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
