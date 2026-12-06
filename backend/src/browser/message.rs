//! 页面消息（ARCH §7.12、§9.7；PRD F-10-03 / F-10-06）：聊天页导航与页面守卫（[`open`]）→ 调用方身份探针 → 按岗位标识
//! 对齐目标会话并切到该会话 → 等输入框与发送按钮（[`before`]）→ 尝试点之后的写脚本 [`send`]（逐字输入 + 点击「发送」）。
//! [`open`] 与 [`open_conversation`]（只切到目标会话、不等输入框）由页面换微信（`wechat.rs`）共用。
//!
//! 会话列表项只认 id 命中（`boss_job_id` / `encrypt_job_id`）：按「标题 + 公司」文本兜底命中的列表项无法确认收件人，拒绝发送。
//! 输入框与发送按钮的选择器尚未在真实页面验证（✱），全部多候选兜底；写脚本的返回值不含消息正文与页面文本。

use std::time::Duration;

use serde_json::{Value, json};

use super::page::{self, Clicked, Dialog};
use super::scripts::{self, target};
use super::webdriver::Session;
use crate::error::{AppError, ErrorCode};
use crate::storage::repos::jobs::JobRow;

/// 聊天页。
pub const CHAT_URL: &str = "https://www.zhipin.com/web/geek/chat";
/// 页面内等待类脚本的期限。
const CHAT_LIMIT: Duration = Duration::from_secs(8);
/// 写脚本（逐字输入 + 点击发送）的期限：输入最长约 6 s，再留点击与渲染余量。
const SEND_LIMIT: Duration = Duration::from_secs(15);
/// 进详情的 `reason` 上限（脚本只给固定词汇）。
const REASON_MAX_CHARS: usize = 40;

/// 页面消息的准备结果（尝试点之前）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatInput {
    /// `wait_for_chat_input` 找到的发送按钮选择器（`text:发送` 表示按文本找），传给写脚本。
    pub send_selector: Option<String>,
}

/// 尝试点之前（第一步）：聊天页导航 → 页面守卫。身份探针由调用方在这之后做——账号不一致时此时尚未发生任何点击。
pub async fn open(session: &Session) -> Result<(), AppError> {
    session.navigate(CHAT_URL).await.map_err(|e| e.to_app_error())?;
    page::page_guard(session).await?;
    Ok(())
}

/// 尝试点之前（身份探针之后）：按 id 对齐并点击目标会话的列表项 → 等输入框与发送按钮 → 核对对话头部。
pub async fn before(session: &Session, job: &JobRow) -> Result<ChatInput, AppError> {
    open_item(session, job).await?;
    let input = wait_input(session).await?;
    check_header(session, job).await?;
    Ok(input)
}

/// 打开目标岗位的会话（页面消息与页面换微信共用）：按 id 对齐并点击会话列表项 → 核对对话头部。
/// 换微信用不到输入框与发送按钮，所以这里不等它们。
pub async fn open_conversation(session: &Session, job: &JobRow) -> Result<(), AppError> {
    open_item(session, job).await?;
    check_header(session, job).await
}

/// `open_chat_page`（打标记）→ Actions 点击命中的会话列表项。
async fn open_item(session: &Session, job: &JobRow) -> Result<(), AppError> {
    let item = locate(session, job, true).await?;
    let Some(item_selector) = item.get("itemSelector").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) else {
        return Err(unavailable("无法定位该岗位的会话列表项", "chat_item_no_locator"));
    };
    let click = session.click(&target(None, Some(item_selector), None)).await.map_err(|e| e.to_app_error())?;
    if !click.clicked {
        return Err(unavailable("会话列表项无法点击", "chat_item_click_failed"));
    }
    Ok(())
}

/// 等输入框与发送按钮出现。
async fn wait_input(session: &Session) -> Result<ChatInput, AppError> {
    let input = session
        .execute_async(scripts::WAIT_FOR_CHAT_INPUT, &[json!(CHAT_LIMIT.as_millis() as u64)], CHAT_LIMIT)
        .await
        .map_err(|e| e.to_app_error())?;
    let flag = |field: &str| input.get(field).and_then(Value::as_bool).unwrap_or(false);
    if !flag("inputFound") || !flag("sendFound") {
        return Err(unavailable("聊天页没有找到输入框或发送按钮", "chat_input_missing"));
    }
    Ok(ChatInput { send_selector: input.get("sendSelector").and_then(Value::as_str).map(str::to_owned) })
}

/// 切换之后的旁证：对话头部（读得到时）是目标岗位；列表项按 id 命中是主要依据，读不到头部不算失败。
async fn check_header(session: &Session, job: &JobRow) -> Result<(), AppError> {
    let after = locate(session, job, false).await?;
    let header = after.get("selectedJobTitle").and_then(Value::as_str).unwrap_or_default().trim();
    if !header.is_empty() && !header.contains(&job.title) && !job.title.contains(header) {
        return Err(unavailable("当前打开的对话不是目标岗位的会话，已拒绝操作", "chat_header_misaligned"));
    }
    Ok(())
}

/// `open_chat_page`：定位目标岗位的会话列表项；`mark` = 给命中的列表项打标记（供 Actions 精确点击）。
async fn locate(session: &Session, job: &JobRow, mark: bool) -> Result<Value, AppError> {
    let args = [
        json!(job.boss_job_id),
        json!(job.encrypt_job_id.as_deref().unwrap_or("")),
        json!(job.title),
        json!(job.company),
        json!(CHAT_LIMIT.as_millis() as u64),
        json!(mark),
    ];
    let value =
        session.execute_async(scripts::OPEN_CHAT_PAGE, &args, CHAT_LIMIT).await.map_err(|e| e.to_app_error())?;
    item_located(&value)?;
    Ok(value)
}

/// `open_chat_page` 的结果：必须按 id 命中目标岗位的会话列表项。
fn item_located(value: &Value) -> Result<(), AppError> {
    if !value.get("aligned").and_then(Value::as_bool).unwrap_or(false) {
        return Err(unavailable("聊天页的会话列表里没有找到该岗位的会话", "chat_item_not_found"));
    }
    // 只认 id 命中：文本兜底无法确认收件人
    if !matches!(value.get("how").and_then(Value::as_str), Some("bossJobId") | Some("encryptJobId")) {
        return Err(unavailable(
            "会话列表项只能按标题 + 公司模糊命中，无法确认收件人，已拒绝发送",
            "chat_item_not_located_by_id",
        ));
    }
    Ok(())
}

/// 尝试点之后：写脚本逐字输入并点击「发送」，再看页面状态。返回的任何错误都在尝试点之后：调用方只能判 `unverified`。
pub async fn send(session: &Session, text: &str, send_selector: Option<&str>) -> Result<Clicked, AppError> {
    let value = session
        .execute_async(
            scripts::TYPE_AND_SEND_CHAT,
            &[json!(text), json!(send_selector), json!(SEND_LIMIT.as_millis() as u64)],
            SEND_LIMIT,
        )
        .await
        .map_err(|e| e.to_app_error())?;
    if !value.get("sent").and_then(Value::as_bool).unwrap_or(false) {
        let reason =
            value.get("reason").and_then(Value::as_str).unwrap_or("not_sent").chars().take(REASON_MAX_CHARS).collect();
        return Ok(Clicked::NotPerformed { reason });
    }
    let snapshot = page::page_state(session).await?;
    if snapshot.state == page::PageState::Verify {
        return Ok(Clicked::VerifyPage { url: page::short_url(&snapshot.url) });
    }
    Ok(Clicked::Done { fallback: false, dialog: Dialog::None })
}

fn unavailable(message: &str, reason: &str) -> AppError {
    AppError::new(ErrorCode::PlatformUnavailable, message).with_details(json!({ "reason": reason }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_items_must_be_located_by_id() {
        assert!(item_located(&json!({ "aligned": true, "how": "bossJobId" })).is_ok());
        assert!(
            item_located(
                &json!({ "aligned": true, "how": "encryptJobId", "itemSelector": "[data-bossagent-target=\"1\"]" })
            )
            .is_ok()
        );
        let reason = |value: &Value| {
            item_located(value)
                .map_err(|e| (e.code, e.details["reason"].as_str().unwrap_or("").to_owned()))
                .unwrap_err()
        };
        assert_eq!(
            reason(&json!({ "aligned": false })),
            (ErrorCode::PlatformUnavailable, "chat_item_not_found".to_owned())
        );
        assert_eq!(
            reason(&json!({ "aligned": true, "how": "text" })),
            (ErrorCode::PlatformUnavailable, "chat_item_not_located_by_id".to_owned())
        );
        assert_eq!(
            reason(&json!({ "aligned": true })),
            (ErrorCode::PlatformUnavailable, "chat_item_not_located_by_id".to_owned())
        );
    }
}
