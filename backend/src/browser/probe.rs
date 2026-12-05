//! 只读页面探针（仅开发构建注册，ARCH §9.7）：在真实登录态下把页面脚本的只读步骤跑一遍，上报每步结果与候选选择器
//! 命中数，用来把附录 D 里标 ✱ 的候选选择器固化为真实页面的结论。
//!
//! **绝不点击「立即沟通 / 发送 / 换微信」、绝不发送任何内容**：唯一可能的点击是岗位卡片（打开详情面板，`open_detail`
//! 可关），且只在卡片按 `encrypt_job_id` 精确命中时才点。报告不含 Cookie 与消息正文——会话列表项与最后一条消息只上报长度。
//! 浏览器忙 / 岗位不存在 / 附加失败（未登录实例、ChromeDriver 不可用）直接作为错误返回；之后的步骤失败记在报告里。

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::browser::driver::DriverHealth;
use crate::browser::page::{self, Identity, PageState};
use crate::browser::scripts;
use crate::browser::webdriver::{DriverError, Session};
use crate::browser_lock::{LockKind, Owner};
use crate::conversations::require_job;
use crate::error::AppError;
use crate::state::AppState;
use crate::storage::repos::jobs::JobRow;
use crate::util::now_iso;
use crate::zhipin::cities::{CITIES, city_code};

pub const AUDIT_PROBE: &str = "page.probe";
/// 求职者岗位列表页。
const JOBS_URL: &str = "https://www.zhipin.com/web/geek/jobs/";
/// 聊天页。
const CHAT_URL: &str = "https://www.zhipin.com/web/geek/chat";
/// 页面内等待类脚本的期限。
const WAIT_LIMIT: Duration = Duration::from_secs(10);
const CHAT_LIMIT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeFlow {
    Greet,
    Message,
    Exchange,
}

impl ProbeFlow {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Greet => "greet",
            Self::Message => "message",
            Self::Exchange => "exchange",
        }
    }
}

/// 一步的结果；`data` 为该步脚本返回的诊断数据（选择器命中数、对齐标志等）。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ProbeStep {
    pub step: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    pub ms: u64,
}

impl ProbeStep {
    fn failed(name: &str, error: &AppError) -> Self {
        Self {
            step: name.to_owned(),
            ok: false,
            error: Some(format!("{}：{}", error.code.as_str(), error.message)),
            data: None,
            ms: 0,
        }
    }

    /// 主动跳过（前置条件不满足，不是失败）。
    fn skipped(name: &str, reason: &str) -> Self {
        Self {
            step: name.to_owned(),
            ok: true,
            error: None,
            data: Some(json!({ "skipped": true, "reason": reason })),
            ms: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProbeReport {
    pub flow: ProbeFlow,
    pub project_id: i64,
    pub job_id: i64,
    pub job_title: String,
    pub company: String,
    pub city: String,
    pub steps: Vec<ProbeStep>,
    pub ok: bool,
    /// 实际发生的 WebDriver Actions 点击次数（只可能是岗位卡片）。
    pub clicks: usize,
    pub open_detail: bool,
    pub started_at: String,
    pub finished_at: String,
    pub chromedriver: DriverHealth,
}

/// 岗位搜索页 URL：`query` = 岗位标题，`city` = 岗位城市码（识别不出 → 全国）。
pub fn jobs_url(title: &str, code: i64) -> String {
    reqwest::Url::parse_with_params(JOBS_URL, [("query", title.to_owned()), ("city", code.to_string())])
        .map(|url| url.to_string())
        .unwrap_or_else(|_| JOBS_URL.to_owned())
}

/// 搜索页的城市码：调用方指定 → 岗位城市 → 全国。
fn search_city(requested: Option<i64>, job_city: &str) -> i64 {
    requested.or_else(|| city_code(job_city)).unwrap_or(CITIES[0].code)
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn driver_error(e: DriverError) -> AppError {
    e.to_app_error()
}

/// 记录一步：成功时把脚本结果经 `data` 整理后入列，失败时记错误码与消息；返回成功值供后续步骤使用。
fn record<T>(
    steps: &mut Vec<ProbeStep>,
    name: &str,
    started: Instant,
    result: Result<T, AppError>,
    data: impl FnOnce(&T) -> Value,
) -> Option<T> {
    match result {
        Ok(value) => {
            steps.push(ProbeStep {
                step: name.to_owned(),
                ok: true,
                error: None,
                data: Some(data(&value)),
                ms: elapsed_ms(started),
            });
            Some(value)
        }
        Err(e) => {
            steps.push(ProbeStep::failed(name, &e));
            None
        }
    }
}

/// 去掉可能含对话内容的文本字段，只保留长度（报告与日志都不出现消息正文）。
fn lengths_only(value: &Value, fields: &[&str]) -> Value {
    let mut out = value.clone();
    for field in fields {
        let Some(length) = out.get(*field).and_then(Value::as_str).map(|text| text.chars().count()) else {
            continue;
        };
        if let Some(object) = out.as_object_mut() {
            object.remove(*field);
            object.insert(format!("{field}Length"), json!(length));
        }
    }
    out
}

fn truthy(value: &Value, field: &str) -> bool {
    value.get(field).and_then(Value::as_bool).unwrap_or(false)
}

/// 跑一次只读探针。
pub async fn run(
    state: &AppState,
    project_id: i64,
    job_id: i64,
    flow: ProbeFlow,
    open_detail: bool,
    city: Option<i64>,
) -> Result<ProbeReport, AppError> {
    let job = require_job(state, project_id, job_id).await?;
    let guard =
        state.browser_lock.try_acquire(Owner::new(LockKind::PageWrite, project_id, None, None), &state.task_events)?;
    let mut report = ProbeReport {
        flow,
        project_id,
        job_id,
        job_title: job.title.clone(),
        company: job.company.clone(),
        city: job.city.clone(),
        steps: Vec::new(),
        ok: false,
        clicks: 0,
        open_detail,
        started_at: now_iso(),
        finished_at: String::new(),
        chromedriver: state.driver.health().await,
    };
    // 附加失败（未登录实例 / ChromeDriver 不可用）直接作为错误返回，不产生半截报告
    let session = page::attach(state, project_id).await?;
    // 报告里的 chromedriver 取附加后的状态（ensure_started 会刷新版本号）
    report.chromedriver = state.driver.health().await;
    let city = search_city(city, &job.city);
    run_flow(state, &session, &job, flow, open_detail, city, &mut report.steps, &mut report.clicks).await;
    report.ok = report.steps.iter().all(|step| step.ok);
    session.close().await;
    drop(guard);
    report.finished_at = now_iso();
    let failed = report.steps.iter().filter(|step| !step.ok).count();
    state
        .audit
            .record(
                AUDIT_PROBE,
                Some(&job_id.to_string()),
                Some(project_id),
                None,
                if report.ok { "ok" } else { "error" },
                json!({ "flow": flow.as_str(), "open_detail": open_detail, "clicks": report.clicks, "steps": report.steps.len(), "failed_steps": failed }),
            )
            .await
            .ok();
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
async fn run_flow(
    state: &AppState,
    session: &Session,
    job: &JobRow,
    flow: ProbeFlow,
    open_detail: bool,
    city: i64,
    steps: &mut Vec<ProbeStep>,
    clicks: &mut usize,
) {
    // 页面守卫：登录页 / 安全验证页 → 记录并停止（零点击）
    let started = Instant::now();
    let guard = page::page_guard(session).await;
    let guard_ok = record(steps, "page_guard", started, guard, |snapshot| {
        json!({ "state": state_name(snapshot.state), "url": snapshot.url, "bodyLength": snapshot.body_length })
    })
    .is_some();
    if !guard_ok {
        return;
    }
    // 身份探针：只记录，不阻断（明确不一致会在真实发送路径上熔断，探针本身不熔断）
    let started = Instant::now();
    let identity = page::read_identity(session).await;
    let bound = page::bound_account(state).await;
    let data = match &identity {
        Identity::AccountId(found) => {
            json!({ "identity": "account", "matchesBound": bound.map(|bound| bound == *found) })
        }
        Identity::LoggedOut => json!({ "identity": "logged_out" }),
        Identity::Unavailable(reason) => json!({ "identity": "unavailable", "reason": reason }),
    };
    steps.push(ProbeStep {
        step: "identity".to_owned(),
        ok: true,
        error: None,
        data: Some(data),
        ms: elapsed_ms(started),
    });

    match flow {
        ProbeFlow::Greet => greet(session, job, open_detail, city, steps, clicks).await,
        ProbeFlow::Message => {
            if navigate(session, CHAT_URL, "navigate_chat", steps).await
                && locate_conversation(session, job, steps).await
            {
                let started = Instant::now();
                let input = session
                    .execute_async(scripts::WAIT_FOR_CHAT_INPUT, &[json!(CHAT_LIMIT.as_millis() as u64)], CHAT_LIMIT)
                    .await
                    .map_err(driver_error);
                if record(steps, "wait_for_chat_input", started, input, |value| value.clone()).is_some() {
                    let started = Instant::now();
                    let last = session.execute_sync(scripts::READ_LAST_OUTGOING, &[]).await.map_err(driver_error);
                    record(steps, "read_last_outgoing", started, last, |value| lengths_only(value, &["text"]));
                    let started = Instant::now();
                    let exchange = session.execute_sync(scripts::READ_EXCHANGE_STATE, &[]).await.map_err(driver_error);
                    record(steps, "read_exchange_state", started, exchange, |value| value.clone());
                }
            }
        }
        ProbeFlow::Exchange => {
            if navigate(session, CHAT_URL, "navigate_chat", steps).await
                && locate_conversation(session, job, steps).await
            {
                let started = Instant::now();
                let exchange = session.execute_sync(scripts::READ_EXCHANGE_STATE, &[]).await.map_err(driver_error);
                record(steps, "read_exchange_state", started, exchange, |value| value.clone());
                let started = Instant::now();
                let input = session
                    .execute_async(scripts::WAIT_FOR_CHAT_INPUT, &[json!(CHAT_LIMIT.as_millis() as u64)], CHAT_LIMIT)
                    .await
                    .map_err(driver_error);
                record(steps, "wait_for_chat_input", started, input, |value| value.clone());
            }
        }
    }
}

async fn navigate(session: &Session, url: &str, name: &str, steps: &mut Vec<ProbeStep>) -> bool {
    let started = Instant::now();
    let result = session.navigate(url).await.map_err(driver_error);
    record(steps, name, started, result, |_| json!({ "url": url })).is_some()
}

/// 聊天页里定位目标岗位的会话列表项（只读，不点击）；`open_chat_page` 的列表项文本只保留长度。
async fn locate_conversation(session: &Session, job: &JobRow, steps: &mut Vec<ProbeStep>) -> bool {
    let encrypt_job_id = job.encrypt_job_id.as_deref().unwrap_or("");
    let args = [
        json!(job.boss_job_id),
        json!(encrypt_job_id),
        json!(job.title),
        json!(job.company),
        json!(CHAT_LIMIT.as_millis() as u64),
    ];
    let started = Instant::now();
    let item = session.execute_async(scripts::OPEN_CHAT_PAGE, &args, CHAT_LIMIT).await.map_err(driver_error);
    record(steps, "open_chat_page", started, item, |value| lengths_only(value, &["itemText"])).is_some()
}

/// 页面状态名（报告 `page_guard.data.state`）。
fn state_name(state: PageState) -> &'static str {
    match state {
        PageState::Ok => "ok",
        PageState::LoggedOut => "logged_out",
        PageState::Verify => "verify",
    }
}

/// 招呼流程：岗位列表 → 等卡片 → 滚动 / 读卡 →（可选）点卡片开详情 → 等面板并核对岗位 → 读「立即沟通」按钮文案。
async fn greet(
    session: &Session,
    job: &JobRow,
    open_detail: bool,
    city: i64,
    steps: &mut Vec<ProbeStep>,
    clicks: &mut usize,
) {
    let Some(encrypt_job_id) = job.encrypt_job_id.as_deref().filter(|id| !id.is_empty()) else {
        steps.push(ProbeStep::failed(
            "wait_for_card",
            &AppError::validation("岗位缺少 encrypt_job_id，无法在页面上定位"),
        ));
        return;
    };
    if !navigate(session, &jobs_url(&job.title, city), "navigate_jobs", steps).await {
        return;
    }
    let started = Instant::now();
    let card = session
        .execute_async(
            scripts::WAIT_FOR_CARD,
            &[json!(encrypt_job_id), json!(job.title), json!(job.company), json!(WAIT_LIMIT.as_millis() as u64)],
            WAIT_LIMIT,
        )
        .await
        .map_err(driver_error);
    let Some(card) = record(steps, "wait_for_card", started, card, |value| value.clone()) else {
        return;
    };

    let started = Instant::now();
    let scrolled =
        session.execute_sync(scripts::SCROLL_INTO_VIEW, &[json!(encrypt_job_id)]).await.map_err(driver_error);
    record(steps, "scroll_into_view", started, scrolled, |value| value.clone());

    let started = Instant::now();
    let fields = session.execute_sync(scripts::READ_CARD, &[json!(encrypt_job_id)]).await.map_err(driver_error);
    record(steps, "read_card", started, fields, |value| value.clone());

    // 只有卡片按 encrypt_job_id 精确命中（不是标题 + 公司的文本兜底）才允许点开详情面板
    let located = truthy(&card, "found") && !truthy(&card, "byText");
    if !open_detail || !located {
        let reason = if open_detail { "card_not_located_by_id" } else { "disabled" };
        steps.push(ProbeStep::skipped("open_detail", reason));
        return;
    }
    let started = Instant::now();
    let outcome = session.click(&scripts::job_card_target(encrypt_job_id)).await.map_err(driver_error);
    let outcome =
        record(steps, "open_detail", started, outcome, |outcome| serde_json::to_value(outcome).unwrap_or(Value::Null));
    let Some(outcome) = outcome else {
        return;
    };
    if outcome.clicked {
        *clicks += 1;
    }

    let started = Instant::now();
    let panel = session
        .execute_async(
            scripts::WAIT_FOR_DETAIL_PANEL,
            &[
                json!(encrypt_job_id),
                json!(job.boss_job_id),
                json!(job.title),
                json!(job.company),
                json!(WAIT_LIMIT.as_millis() as u64),
            ],
            WAIT_LIMIT,
        )
        .await
        .map_err(driver_error);
    let Some(panel) = record(steps, "wait_for_detail_panel", started, panel, |value| value.clone()) else {
        return;
    };
    // 面板没有对齐目标岗位：不再读按钮，避免把别的岗位的按钮当成目标
    if !truthy(&panel, "aligned") {
        steps.push(ProbeStep::skipped("read_chat_button", "panel_not_aligned"));
        return;
    }
    let started = Instant::now();
    let button = session.execute_sync(scripts::READ_CHAT_BUTTON, &[]).await.map_err(driver_error);
    record(steps, "read_chat_button", started, button, |value| value.clone());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_url_encodes_query_and_city() {
        assert_eq!(
            jobs_url("Rust 开发", 101020100),
            "https://www.zhipin.com/web/geek/jobs/?query=Rust+%E5%BC%80%E5%8F%91&city=101020100"
        );
        assert_eq!(jobs_url("rust", 100010000), "https://www.zhipin.com/web/geek/jobs/?query=rust&city=100010000");
        // 城市码：调用方指定 → 岗位城市 → 全国
        assert_eq!(search_city(Some(101280600), "上海"), 101280600);
        assert_eq!(search_city(None, "上海"), 101020100);
        assert_eq!(search_city(None, "不存在的城市"), 100010000);
        assert_eq!(search_city(None, ""), 100010000);
    }

    #[test]
    fn message_texts_are_reported_as_lengths_only() {
        let value = lengths_only(
            &json!({ "itemText": "张三 · Rust 开发 · 你好，我看了你的简历", "aligned": true, "text": "hi" }),
            &["itemText", "text", "missing"],
        );
        assert_eq!(value, json!({ "itemTextLength": 25, "aligned": true, "textLength": 2 }));
        assert_eq!(lengths_only(&json!({ "text": 7 }), &["text"]), json!({ "text": 7 }));
        assert_eq!(lengths_only(&json!("scalar"), &["text"]), json!("scalar"));
    }

    #[test]
    fn steps_record_data_errors_and_skips() {
        let mut steps = Vec::new();
        assert_eq!(record::<i32>(&mut steps, "ok", Instant::now(), Ok(3), |v| json!(v)), Some(3));
        assert!(
            record::<i32>(&mut steps, "bad", Instant::now(), Err(AppError::cookie_expired()), |_| unreachable!())
                .is_none()
        );
        steps.push(ProbeStep::skipped("open_detail", "disabled"));
        assert_eq!(
            steps[0],
            ProbeStep { step: "ok".to_owned(), ok: true, error: None, data: Some(json!(3)), ms: steps[0].ms }
        );
        assert_eq!(steps[1].error.as_deref(), Some("COOKIE_EXPIRED：登录态已过期"));
        assert_eq!((steps[1].ok, steps[1].data.clone()), (false, None));
        assert_eq!(steps[2].data, Some(json!({ "skipped": true, "reason": "disabled" })));
        let json = serde_json::to_value(&steps).unwrap();
        assert_eq!(json[1], json!({ "step": "bad", "ok": false, "error": "COOKIE_EXPIRED：登录态已过期", "ms": 0 }));
        assert_eq!(state_name(PageState::LoggedOut), "logged_out");
        assert_eq!(ProbeFlow::Exchange.as_str(), "exchange");
        assert_eq!(serde_json::to_value(ProbeFlow::Greet).unwrap(), "greet");
    }
}
