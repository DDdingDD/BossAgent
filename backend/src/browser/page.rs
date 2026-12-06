//! 页面通道的公共步骤（ARCH §9.7、§11.6）：附加到已登记的 Chrome、页面状态守卫、页面身份探针。
//!
//! - [`attach`]：方向没有已登记的 `BrowserInstance` → `LOGIN_REQUIRED`；拉起 / 沿用 chromedriver 后以 `debuggerAddress` 新建会话；
//! - [`page_guard`]：URL 含 `/web/user` → `COOKIE_EXPIRED`（不熔断）；`/passport/zp/verify` 或正文「安全验证」→ `VERIFY_PAGE`
//!   （调用方按 §11.6 熔断）；
//! - [`read_identity`]：页面内请求 `getUserInfo`，与全局 `boss.account_id` 比对——明确不一致 → `BOSS_ACCOUNT_MISMATCH`
//!   （调用方熔断主 scope）；探针失败 → 本地错误 `PLATFORM_UNAVAILABLE`（不熔断）；
//! - [`Clicked`]：尝试点之后一次页面动作的结论（已发出 / 未发出 / 落在安全验证页），[`greet`](crate::browser::greet) 与
//!   [`message`](crate::browser::message) 共用。
//!
//! 详情里只放页面 URL（截断）与原因键，不放 Cookie、页面正文或消息内容。

use std::time::Duration;

use serde_json::{Value, json};

use crate::browser::driver;
use crate::browser::scripts;
use crate::browser::webdriver::{DriverError, Session, WebDriver};
use crate::error::{AppError, ErrorCode};
use crate::state::AppState;
use crate::storage::repos::settings::{KEY_BOSS_ACCOUNT_ID, SettingsRepo};
use crate::zhipin::cookies::LoginStatus;

/// 身份探针（页面内 fetch）的期限。
const IDENTITY_LIMIT: Duration = Duration::from_secs(8);
/// 写进错误详情的 URL 长度上限。
const URL_MAX_CHARS: usize = 200;

/// 方向没有已登记的 Chrome 实例（应用重启后登录态仍在，但页面通道不可用）。
pub fn no_browser_instance() -> AppError {
    AppError::new(ErrorCode::LoginRequired, "已登录的 Chrome 实例不存在，请先刷新登录态再试")
        .with_details(json!({ "reason": "no_browser_instance", "login_state": LoginStatus::Missing }))
}

/// 附加到 `project_id` 的已登记 Chrome 实例：确保 chromedriver 可用 → 以该实例的 CDP 地址新建会话 → 设超时与窗口。
pub async fn attach(state: &AppState, project_id: i64) -> Result<Session, AppError> {
    let instance = state.browsers.for_project(project_id).into_iter().next().ok_or_else(no_browser_instance)?;
    let settings = driver::settings(state).await;
    let running = state.driver.ensure_started(&settings).await?;
    let client = WebDriver::new(&running.base).map_err(|e| e.to_app_error())?;
    let session = client.new_session(&format!("127.0.0.1:{}", instance.port)).await.map_err(|e| match e {
        // 会话建不起来 = chromedriver 这一层不可用（例如实例的 CDP 端口已连不上）
        DriverError::Unavailable(_) | DriverError::NotDriver(_) => e.to_app_error(),
        _ => AppError::new(
            ErrorCode::ChromedriverUnavailable,
            format!("ChromeDriver 无法附加到已登录的 Chrome（端口 {}）：{e}", instance.port),
        )
        .with_details(json!({ "reason": "attach_failed" })),
    })?;
    session.configure().await;
    Ok(session)
}

/// 页面状态（ARCH §11.6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageState {
    Ok,
    LoggedOut,
    Verify,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageSnapshot {
    pub state: PageState,
    pub url: String,
    pub body_length: usize,
}

/// `detect_page_state` 的结果 → [`PageSnapshot`]。
pub fn classify(value: &Value) -> PageSnapshot {
    let state = if value.get("verifyPage").and_then(Value::as_bool).unwrap_or(false) {
        PageState::Verify
    } else if value.get("loggedIn").and_then(Value::as_bool) == Some(false) {
        PageState::LoggedOut
    } else {
        PageState::Ok
    };
    PageSnapshot {
        state,
        url: value.get("url").and_then(Value::as_str).unwrap_or("").to_owned(),
        body_length: usize::try_from(value.get("bodyLength").and_then(Value::as_u64).unwrap_or(0))
            .unwrap_or(usize::MAX),
    }
}

pub fn short_url(url: &str) -> String {
    url.chars().take(URL_MAX_CHARS).collect()
}

/// 尝试点之后一次页面写入动作的结论（招呼点击与消息发送共用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clicked {
    /// 动作已发出：`fallback` = Actions 被 chromedriver 拒绝后回退了 DOM `click()`；`dialog` = 招呼语弹窗的处理情况。
    Done { fallback: bool, dialog: Dialog },
    /// 动作没有发出（目标没有可点击的坐标 / 写脚本没找到输入框或发送按钮）；`reason` 是脚本给出的固定词汇。
    NotPerformed { reason: String },
    /// 动作之后页面落在安全验证页：按平台拒绝处理（调用方熔断）。
    VerifyPage { url: String },
}

/// 点「立即沟通」之后招呼语弹窗的处理情况。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialog {
    /// 没有弹窗（消息发送恒为此值）。
    None,
    /// 有弹窗但没找到「发送」按钮：没有点击。
    Present,
    /// 点了弹窗里的「发送」（按平台默认招呼语发送）；`false` = 点击没有发出。
    Clicked(bool),
}

impl Dialog {
    pub fn as_str(self) -> &'static str {
        match self {
            Dialog::None => "none",
            Dialog::Present => "present",
            Dialog::Clicked(true) => "clicked",
            Dialog::Clicked(false) => "click_failed",
        }
    }
}

impl Clicked {
    /// 进尝试行 `detail_json` 的诊断（只有标志与固定词汇，不含页面文本）。
    pub fn detail(&self) -> Value {
        match self {
            Clicked::Done { fallback, dialog } => json!({ "fallback_click": fallback, "dialog": dialog.as_str() }),
            Clicked::NotPerformed { reason } => json!({ "click": "not_performed", "reason": reason }),
            Clicked::VerifyPage { .. } => json!({ "click": "verify_page" }),
        }
    }
}

/// 当前页面状态（只读）。
pub async fn page_state(session: &Session) -> Result<PageSnapshot, AppError> {
    let value = session.execute_sync(scripts::DETECT_PAGE_STATE, &[]).await.map_err(|e| e.to_app_error())?;
    Ok(classify(&value))
}

/// 页面守卫：登录页 → `COOKIE_EXPIRED`（不熔断）；安全验证页 → `VERIFY_PAGE`（调用方熔断）。
pub async fn page_guard(session: &Session) -> Result<PageSnapshot, AppError> {
    let snapshot = page_state(session).await?;
    match snapshot.state {
        PageState::Ok => Ok(snapshot),
        PageState::LoggedOut => {
            Err(AppError::cookie_expired()
                .with_details(json!({ "reason": "logged_out", "url": short_url(&snapshot.url) })))
        }
        PageState::Verify => Err(AppError::new(
            ErrorCode::VerifyPage,
            "页面进入安全验证，已停止自动操作，请在浏览器中手动完成验证后重试",
        )
        .with_details(json!({ "reason": "verify_page", "url": short_url(&snapshot.url) }))),
    }
}

/// 页面身份探针的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    /// 页面内 `getUserInfo` 返回的账号 id。
    AccountId(i64),
    /// 页面内请求成功但读不到账号（未登录 / 登录已过期）。
    LoggedOut,
    /// 探针没拿到结果（网络 / 超时 / 会话问题）；字符串为脚本给出的原因（不含响应体）。
    Unavailable(String),
}

/// 在页面内请求 `getUserInfo`（异步脚本，页面自带 Cookie，不经 Rust）。
pub async fn read_identity(session: &Session) -> Identity {
    match session.execute_async(scripts::READ_PAGE_IDENTITY, &[], IDENTITY_LIMIT).await {
        Ok(value) => parse_identity(&value),
        Err(e) => Identity::Unavailable(e.to_string()),
    }
}

/// `read_page_identity` 脚本结果 → [`Identity`]。
pub fn parse_identity(value: &Value) -> Identity {
    match (value.get("ok").and_then(Value::as_bool), value.get("accountId").and_then(Value::as_i64)) {
        (Some(true), Some(id)) => Identity::AccountId(id),
        (Some(true), None) => Identity::LoggedOut,
        _ => Identity::Unavailable(
            value.get("error").and_then(Value::as_str).unwrap_or("unknown").chars().take(120).collect(),
        ),
    }
}

/// 全局 `boss.account_id`（未绑定 / 非法 → `None`，不做比对）。
pub async fn bound_account(state: &AppState) -> Option<i64> {
    state
        .db
        .with_conn(|c| SettingsRepo::get(c, KEY_BOSS_ACCOUNT_ID))
        .await
        .ok()
        .flatten()
        .and_then(|value| value.trim().parse().ok())
}

/// 页面身份与 `boss.account_id` 比对：明确不一致 → `BOSS_ACCOUNT_MISMATCH`（调用方熔断主 scope）；
/// 未登录 → `COOKIE_EXPIRED`；探针失败 → `PLATFORM_UNAVAILABLE`（不熔断）。
pub fn identity_error(identity: &Identity, bound: Option<i64>) -> Result<(), AppError> {
    match identity {
        Identity::AccountId(found) => match bound {
            Some(bound) if bound != *found => Err(AppError::boss_account_mismatch(bound, *found)),
            _ => Ok(()),
        },
        Identity::LoggedOut => Err(AppError::cookie_expired().with_details(json!({ "reason": "identity_logged_out" }))),
        Identity::Unavailable(reason) => Err(AppError::new(
            ErrorCode::PlatformUnavailable,
            format!("无法确认当前登录的 BOSS 账号（{reason}），本次操作未执行"),
        )
        .with_details(json!({ "reason": "identity_probe_failed" }))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_state_classification_follows_url_and_body() {
        let ok = classify(
            &json!({ "url": "https://www.zhipin.com/web/geek/jobs?query=rust", "loggedIn": true, "verifyPage": false, "bodyLength": 1200 }),
        );
        assert_eq!(
            ok,
            PageSnapshot {
                state: PageState::Ok,
                url: "https://www.zhipin.com/web/geek/jobs?query=rust".to_owned(),
                body_length: 1200
            }
        );
        let logged_out = classify(
            &json!({ "url": "https://www.zhipin.com/web/user/?ka=header-login", "loggedIn": false, "verifyPage": false, "bodyLength": 3 }),
        );
        assert_eq!(logged_out.state, PageState::LoggedOut);
        // 安全验证页优先于登录页
        let verify = classify(
            &json!({ "url": "https://www.zhipin.com/passport/zp/verify", "loggedIn": false, "verifyPage": true }),
        );
        assert_eq!(verify.state, PageState::Verify);
        assert_eq!(classify(&json!({})), PageSnapshot { state: PageState::Ok, url: String::new(), body_length: 0 });
        assert_eq!(classify(&json!({ "bodyLength": -1 })).body_length, 0);
        assert_eq!(no_browser_instance().code, ErrorCode::LoginRequired);
        assert_eq!(no_browser_instance().details["reason"], "no_browser_instance");
        // 点击结论的诊断：只有标志与固定词汇
        let done = Clicked::Done { fallback: true, dialog: Dialog::Clicked(true) };
        assert_eq!(done.detail(), json!({ "fallback_click": true, "dialog": "clicked" }));
        assert_eq!(
            Clicked::NotPerformed { reason: "input_not_found".to_owned() }.detail(),
            json!({ "click": "not_performed", "reason": "input_not_found" })
        );
        assert_eq!(
            Clicked::VerifyPage { url: "https://www.zhipin.com/passport/zp/verify".to_owned() }.detail(),
            json!({ "click": "verify_page" })
        );
        assert_eq!(
            (Dialog::None.as_str(), Dialog::Present.as_str(), Dialog::Clicked(false).as_str()),
            ("none", "present", "click_failed")
        );
    }

    #[test]
    fn identity_comparison_only_trips_on_explicit_mismatch() {
        assert!(identity_error(&Identity::AccountId(7), Some(7)).is_ok());
        // 未绑定全局账号：不做比对
        assert!(identity_error(&Identity::AccountId(7), None).is_ok());
        let mismatch = identity_error(&Identity::AccountId(8), Some(7)).unwrap_err();
        assert_eq!(
            (
                mismatch.code,
                mismatch.details["bound_account_id"].as_i64(),
                mismatch.details["login_account_id"].as_i64()
            ),
            (ErrorCode::BossAccountMismatch, Some(7), Some(8))
        );
        assert_eq!(identity_error(&Identity::LoggedOut, Some(7)).unwrap_err().code, ErrorCode::CookieExpired);
        let unavailable = identity_error(&Identity::Unavailable("timeout".to_owned()), Some(7)).unwrap_err();
        assert_eq!(
            (unavailable.code, unavailable.details["reason"].as_str()),
            (ErrorCode::PlatformUnavailable, Some("identity_probe_failed"))
        );
    }

    #[test]
    fn identity_is_parsed_from_script_result() {
        assert_eq!(parse_identity(&json!({ "ok": true, "code": 0, "accountId": 123 })), Identity::AccountId(123));
        // 请求成功但读不到账号 → 未登录
        assert_eq!(parse_identity(&json!({ "ok": true, "code": 37, "accountId": null })), Identity::LoggedOut);
        assert_eq!(
            parse_identity(&json!({ "ok": false, "error": "timeout" })),
            Identity::Unavailable("timeout".to_owned())
        );
        assert_eq!(parse_identity(&json!({ "ok": false })), Identity::Unavailable("unknown".to_owned()));
        // 原因文本截断，不带响应体
        let long = parse_identity(&json!({ "ok": false, "error": "x".repeat(500) }));
        assert_eq!(long, Identity::Unavailable("x".repeat(120)));
    }
}
