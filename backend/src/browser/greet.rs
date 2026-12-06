//! 页面招呼（ARCH §7.11、§9.7；PRD F-10-02）：岗位列表页按 `encrypt_job_id` 定位卡片 → 点开详情面板并核对岗位 →
//! 读「立即沟通」按钮 → 尝试点之后的真实点击（弹出招呼语弹窗时按平台默认文本发送）。
//!
//! [`open`]（导航 + 页面守卫）→ 调用方身份探针 → [`before`] / [`button`] 全在尝试点之前：任一步失败由调用方 `released`
//! （验证页与身份不一致除外，不熔断）。点后的点击与弹层处理见 [`page::click_then_confirm`]。
//! 卡片只在按 `encrypt_job_id` 精确命中时才点，按「标题 + 公司」文本兜底命中的不算（AC-10-10）；「立即沟通」只按
//! `read_chat_button` 打在命中的那个元素上的标记定位，不在整页里按文本模糊找。选择器均未在真实页面验证（✱）。

use std::time::Duration;

use serde_json::{Value, json};

use super::page::{self, Clicked};
use super::scripts::{self, target};
use super::webdriver::Session;
use crate::error::{AppError, ErrorCode};
use crate::storage::repos::jobs::JobRow;
use crate::zhipin::cities::{CITIES, city_code};

/// 求职者岗位列表页。
pub const JOBS_URL: &str = "https://www.zhipin.com/web/geek/jobs/";
/// 页面内等待类脚本的期限（ARCH §9.7：8–15 s）。
const WAIT_LIMIT: Duration = Duration::from_secs(10);
/// 点「立即沟通」后等招呼语弹窗出现的期限。
const DIALOG_LIMIT: Duration = Duration::from_secs(3);

/// 岗位搜索页 URL：`query` = 岗位标题，`city` = 岗位城市码（识别不出 → 全国）。
pub fn jobs_url(title: &str, code: i64) -> String {
    reqwest::Url::parse_with_params(JOBS_URL, [("query", title.to_owned()), ("city", code.to_string())])
        .map(|url| url.to_string())
        .unwrap_or_else(|_| JOBS_URL.to_owned())
}

/// 搜索页的城市码：调用方指定 → 岗位城市 → 全国。
pub fn search_city(requested: Option<i64>, job_city: &str) -> i64 {
    requested.or_else(|| city_code(job_city)).unwrap_or(CITIES[0].code)
}

fn unavailable(message: &str, reason: &str) -> AppError {
    AppError::new(ErrorCode::PlatformUnavailable, message).with_details(json!({ "reason": reason }))
}

/// 「立即沟通」按钮的状态（尝试点之前读取）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatButton {
    /// 可以点击：`target` 是限定在命中元素上的定位参数。
    Ready { target: Value },
    /// 文案精确等于「继续沟通 / 已沟通 / 聊过 / 继续聊」：招呼已发过，不点击（AC-10-9）。
    AlreadyGreeted,
}

/// 尝试点之前（第一步）：列表页导航 → 页面守卫。身份探针由调用方在这之后做——账号不一致时此时尚未发生任何点击。
pub async fn open(session: &Session, job: &JobRow) -> Result<(), AppError> {
    if job.encrypt_job_id.as_deref().filter(|id| !id.is_empty()).is_none() {
        return Err(unavailable("岗位缺少 encrypt_job_id，无法在页面上定位", "no_encrypt_job_id"));
    }
    session.navigate(&jobs_url(&job.title, search_city(None, &job.city))).await.map_err(|e| e.to_app_error())?;
    page::page_guard(session).await?;
    Ok(())
}

/// 尝试点之前（身份探针之后）：按 `encrypt_job_id` 定位并点击卡片 → 等详情面板并对齐目标岗位。
pub async fn before(session: &Session, job: &JobRow) -> Result<(), AppError> {
    let Some(encrypt_job_id) = job.encrypt_job_id.as_deref().filter(|id| !id.is_empty()) else {
        return Err(unavailable("岗位缺少 encrypt_job_id，无法在页面上定位", "no_encrypt_job_id"));
    };
    let timeout = || json!(WAIT_LIMIT.as_millis() as u64);
    let card = session
        .execute_async(
            scripts::WAIT_FOR_CARD,
            &[json!(encrypt_job_id), json!(job.title), json!(job.company), timeout()],
            WAIT_LIMIT,
        )
        .await
        .map_err(|e| e.to_app_error())?;
    let flag = |field: &str| card.get(field).and_then(Value::as_bool).unwrap_or(false);
    if !flag("found") {
        return Err(unavailable("岗位列表里没有找到该岗位（可能已下线或不在当前搜索城市）", "job_card_not_found"));
    }
    // 文本兜底命中无法确认就是目标岗位：不点（AC-10-10）
    if flag("byText") {
        return Err(unavailable(
            "岗位卡片只能按标题 + 公司模糊命中，无法确认是目标岗位，已拒绝操作",
            "job_card_not_located_by_id",
        ));
    }
    session.execute_sync(scripts::SCROLL_INTO_VIEW, &[json!(encrypt_job_id)]).await.map_err(|e| e.to_app_error())?;
    let card_click = session.click(&scripts::job_card_target(encrypt_job_id)).await.map_err(|e| e.to_app_error())?;
    if !card_click.clicked {
        return Err(unavailable("岗位卡片无法点击", "job_card_click_failed"));
    }
    let panel = session
        .execute_async(
            scripts::WAIT_FOR_DETAIL_PANEL,
            &[json!(encrypt_job_id), json!(job.boss_job_id), json!(job.title), json!(job.company), timeout()],
            WAIT_LIMIT,
        )
        .await
        .map_err(|e| e.to_app_error())?;
    if !panel.get("aligned").and_then(Value::as_bool).unwrap_or(false) {
        return Err(unavailable(
            "右侧详情面板未加载完成或不是目标岗位，已拒绝点击「立即沟通」",
            "detail_panel_misaligned",
        ));
    }
    Ok(())
}

/// 尝试点之前：读「立即沟通」按钮的文案 / 可用性，并用共用安全分类确认目标可点（AC-10-9：已沟通过不点击）。
pub async fn button(session: &Session) -> Result<ChatButton, AppError> {
    let value = session.execute_sync(scripts::READ_CHAT_BUTTON, &[]).await.map_err(|e| e.to_app_error())?;
    let button = chat_button(&value)?;
    if let ChatButton::Ready { target } = &button
        // 不可见 / 出视口 / 被遮挡 / 坐标无效或字段缺失：在尝试点之前失败，而不是越过尝试点后判未核验
        && !page::has_click_point(session, target).await?
    {
        return Err(unavailable("「立即沟通」按钮当前不可点击", "chat_button_not_clickable"));
    }
    Ok(button)
}

/// `read_chat_button` 的结果 → [`ChatButton`]。Rust 独立按精确 `text` 分类，不信任脚本的 `alreadyGreeted`；
/// 未知 / 缺失文案一律拒绝，不能因结构选择器命中或一个布尔标记就变成可点 / 已招呼。
pub fn chat_button(value: &Value) -> Result<ChatButton, AppError> {
    if value.get("found").and_then(Value::as_bool) != Some(true) {
        return Err(unavailable("详情面板里没有找到「立即沟通」按钮", "chat_button_missing"));
    }
    let text = value.get("text").and_then(Value::as_str).map(str::trim).unwrap_or("");
    match text {
        "继续沟通" | "已沟通" | "聊过" | "继续聊" => return Ok(ChatButton::AlreadyGreeted),
        "立即沟通" => {}
        _ => {
            return Err(unavailable(
                "详情面板里的按钮文案无法确认，已拒绝点击",
                "chat_button_text_unknown",
            ));
        }
    }
    if value.get("disabled").and_then(Value::as_bool).unwrap_or(false) {
        return Err(AppError::new(
            ErrorCode::ActionDisabled,
            "该岗位的「立即沟通」按钮当前不可用（职位已关闭或限制沟通）",
        )
        .with_details(json!({ "reason": "chat_button_disabled" })));
    }
    match value.get("clickSelector").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
        Some(selector) => Ok(ChatButton::Ready { target: target(None, Some(selector), None) }),
        None => Err(unavailable("无法定位「立即沟通」按钮", "chat_button_no_locator")),
    }
}

/// 尝试点之后：Actions 点击「立即沟通」→ 若弹出招呼语弹窗则点弹窗里的「发送」（平台默认文本）→ 再看页面状态。
/// 这里返回的任何错误都发生在尝试点之后：调用方只能判 `unverified`，不得重试。
pub async fn send(session: &Session, button: &Value) -> Result<Clicked, AppError> {
    page::click_then_confirm(session, button, scripts::DETECT_GREETING_DIALOG, DIALOG_LIMIT, "button_not_clickable").await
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
    fn chat_button_states_follow_text_disabled_and_locator() {
        let ready = json!({ "found": true, "text": "立即沟通", "disabled": false, "alreadyGreeted": false, "clickSelector": "[data-bossagent-chat=\"1\"]" });
        assert_eq!(
            chat_button(&ready).unwrap(),
            ChatButton::Ready { target: json!({ "selector": "[data-bossagent-chat=\"1\"]" }) }
        );
        // 已沟通过优先于其它状态：不点击
        assert_eq!(
            chat_button(&json!({ "found": true, "text": "继续沟通", "alreadyGreeted": true, "disabled": true }))
                .unwrap(),
            ChatButton::AlreadyGreeted
        );
        // Rust 只看精确 text：脚本布尔值既不能伪造已沟通，也不能推翻明确文案。
        assert_eq!(
            chat_button(&json!({ "found": true, "text": "继续沟通", "alreadyGreeted": false, "disabled": false }))
                .unwrap(),
            ChatButton::AlreadyGreeted
        );
        let mut spoofed = ready.clone();
        spoofed["alreadyGreeted"] = json!(true);
        assert_eq!(
            chat_button(&spoofed).unwrap(),
            ChatButton::Ready { target: json!({ "selector": "[data-bossagent-chat=\"1\"]" }) }
        );
        for text in ["已沟通", "聊过", "继续聊"] {
            assert_eq!(
                chat_button(&json!({ "found": true, "text": text, "alreadyGreeted": false })).unwrap(),
                ChatButton::AlreadyGreeted
            );
        }
        let reason = |value: &Value| {
            chat_button(value).map_err(|e| (e.code, e.details["reason"].as_str().unwrap_or("").to_owned())).unwrap_err()
        };
        assert_eq!(
            reason(&json!({ "found": false, "text": "" })),
            (ErrorCode::PlatformUnavailable, "chat_button_missing".to_owned())
        );
        for unknown in [
            json!({ "found": true, "text": "查看职位", "alreadyGreeted": true, "clickSelector": "[data-bossagent-chat=\"1\"]" }),
            json!({ "found": true, "alreadyGreeted": true, "clickSelector": "[data-bossagent-chat=\"1\"]" }),
            json!({ "found": true, "text": "继续沟通中", "alreadyGreeted": true }),
        ] {
            assert_eq!(
                reason(&unknown),
                (ErrorCode::PlatformUnavailable, "chat_button_text_unknown".to_owned())
            );
        }
        assert_eq!(
            reason(&json!({ "found": true, "text": "立即沟通", "disabled": true })),
            (ErrorCode::ActionDisabled, "chat_button_disabled".to_owned())
        );
        assert_eq!(
            reason(&json!({ "found": true, "text": "立即沟通", "clickSelector": null })),
            (ErrorCode::PlatformUnavailable, "chat_button_no_locator".to_owned())
        );
        assert_eq!(
            reason(&json!({ "found": true, "text": "立即沟通", "clickSelector": "  " })),
            (ErrorCode::PlatformUnavailable, "chat_button_no_locator".to_owned())
        );
    }
}
