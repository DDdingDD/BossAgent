//! 页面换微信（ARCH §7.14、§9.7；PRD F-10-04、AC-10-6 / AC-10-24）：聊天页导航与页面守卫（[`open`]）→ 调用方身份探针 →
//! 按 id 对齐并打开目标会话 → 读「换微信」按钮与交换卡片数（[`before`]）→ 尝试点之后的真实点击（[`send`]）→
//! 等交换卡片数增加（[`wait_cards`]）。
//!
//! 会话里已有交换卡片（卡片数 > 0）即已换过，不依赖按钮是否还在，也不再点击；「换微信」只按 `read_exchange_state` 打在命中
//! 元素上的标记定位，不在整页里按文本模糊找；点击之前页面上若已有未处理的弹层则不点。第一次真实点击之后不再点「换微信」、
//! 不重建会话、不改换通道。选择器均未在真实页面验证（✱）。

use std::time::Duration;

use serde_json::{Value, json};

use super::message;
use super::page::{self, Clicked};
use super::scripts::{self, target};
use super::webdriver::Session;
use crate::error::{AppError, ErrorCode};
use crate::storage::repos::jobs::JobRow;

/// 点「换微信」后等确认弹层出现的期限。
const POPUP_LIMIT: Duration = Duration::from_secs(5);
/// 点后等交换卡片出现的期限（PRD：每步等待 ≤ 15 s）；执行器的 `exchange_wait` 缺省取它，测试可缩短。
pub const CARD_LIMIT: Duration = Duration::from_secs(15);
/// 等交换卡片时的轮询间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// 尝试点之前读到的会话状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exchange {
    /// 会话里已有交换微信卡片：已换过，不点击。
    AlreadyExchanged { cards: u64 },
    /// 「换微信」可以点击：`target` 是打在命中元素上的定位参数，`cards` 是点击前的卡片数。
    Ready { target: Value, cards: u64 },
}

/// 点后等待交换卡片的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardWait {
    /// 卡片数超过点击前：交换已发生。
    Increased(u64),
    /// 期限内卡片数没有增加（`cards` 是最后一次读到的数量）。
    NotIncreased(u64),
    /// 等待期间页面落在安全验证页：按平台拒绝处理（调用方熔断 `page_write`）。
    VerifyPage { url: String },
}

/// 尝试点之前（第一步）：聊天页导航 → 页面守卫（与页面消息同一条路径）。身份探针由调用方在这之后做。
pub async fn open(session: &Session) -> Result<(), AppError> {
    message::open(session).await
}

/// 尝试点之前（身份探针之后）：打开目标会话 → 读按钮与卡片数；可以点击时确认页面上没有遗留的弹层、按钮通过共用安全分类。
pub async fn before(session: &Session, job: &JobRow) -> Result<Exchange, AppError> {
    message::open_conversation(session, job).await?;
    let state = session.execute_sync(scripts::READ_EXCHANGE_STATE, &[]).await.map_err(|e| e.to_app_error())?;
    match exchange_state(&state)? {
        Exchange::Ready { target, cards } => {
            // 点「换微信」后的确认弹层只能由本次点击引出：页面上已经有弹层时不知道「确定」会确认什么，不点
            let popup = page::read_popup(session, scripts::DETECT_EXCHANGE_CONFIRM, Duration::ZERO).await?;
            if page::popup_present(&popup) {
                return Err(unavailable(
                    "页面上有尚未处理的弹层，已停止，请先在浏览器中处理后重试",
                    "exchange_popup_unexpected",
                ));
            }
            if !page::has_click_point(session, &target).await? {
                return Err(unavailable("「换微信」按钮当前不可点击", "exchange_button_not_clickable"));
            }
            Ok(Exchange::Ready { target, cards })
        }
        already => Ok(already),
    }
}

/// `read_exchange_state` 的结果 → [`Exchange`]：卡片数 > 0 → 已换过；没有按钮 / 按钮不可用 / 没有定位 → 错误。
pub fn exchange_state(value: &Value) -> Result<Exchange, AppError> {
    let cards =
        cards_of(value).ok_or_else(|| unavailable("读不到会话里的交换卡片数量", "exchange_state_unreadable"))?;
    if cards > 0 {
        return Ok(Exchange::AlreadyExchanged { cards });
    }
    let flag = |field: &str| value.get(field).and_then(Value::as_bool).unwrap_or(false);
    if !flag("button_present") {
        return Err(unavailable("当前会话里没有找到「换微信」按钮", "exchange_button_missing"));
    }
    if !flag("button_enabled") {
        return Err(AppError::new(ErrorCode::ActionDisabled, "当前会话的「换微信」按钮当前不可用，已停止")
            .with_details(json!({ "reason": "exchange_button_disabled" })));
    }
    match value.get("clickSelector").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
        Some(selector) => Ok(Exchange::Ready { target: target(None, Some(selector), None), cards }),
        None => Err(unavailable("无法定位「换微信」按钮", "exchange_button_no_locator")),
    }
}

/// 尝试点之后：Actions 点击「换微信」→ 出现确认弹层时点弹层里的「确定」→ 再看页面状态。
/// 这里返回的任何错误都发生在尝试点之后：调用方只能判 `unverified`，不得再次点击。
pub async fn send(session: &Session, target: &Value) -> Result<Clicked, AppError> {
    page::click_then_confirm(
        session,
        target,
        scripts::DETECT_EXCHANGE_CONFIRM,
        POPUP_LIMIT,
        "exchange_button_not_clickable",
    )
    .await
}

/// 点后核验：轮询 `read_exchange_state` 直到卡片数超过 `before`（≤ `limit`，生产为 [`CARD_LIMIT`]）；期间落在安全验证页 →
/// [`CardWait::VerifyPage`]。任一轮聊天作用域 / 卡片数不可读都立即 `Err`，绝不按 0 继续等待；
/// 其它 `Err` 只可能是 WebDriver / 页面读取失败（调用方一律判 `unverified`，不重试）。
pub async fn wait_cards(session: &Session, before: u64, limit: Duration) -> Result<CardWait, AppError> {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let state = session.execute_sync(scripts::READ_EXCHANGE_STATE, &[]).await.map_err(|e| e.to_app_error())?;
        let cards =
            cards_of(&state).ok_or_else(|| unavailable("读不到会话里的交换卡片数量", "exchange_state_unreadable"))?;
        if cards > before {
            return Ok(CardWait::Increased(cards));
        }
        // 卡片迟迟不出现：看一眼是不是落在了安全验证页（按平台拒绝处理，而不是笼统的未核验）
        let snapshot = page::page_state(session).await?;
        if snapshot.state == page::PageState::Verify {
            return Ok(CardWait::VerifyPage { url: page::short_url(&snapshot.url) });
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(CardWait::NotIncreased(cards));
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// 权威卡片数：必须来自已识别的聊天作用域（不是 `document`），且 `cards` 为非负整数。
/// `cardsReadable` 出现但不是 `true`、作用域缺失或数值不可读时都返回 `None`，调用方保守失败而不是当成 0。
/// 为兼容既有调用 / mock，`cardsReadable` 完全缺失时仍可由非 `document` 的 `scopeSelector` 与整数 `cards` 证明可读。
fn cards_of(value: &Value) -> Option<u64> {
    if value.get("cardsReadable").is_some_and(|readable| readable.as_bool() != Some(true)) {
        return None;
    }
    let scope = value.get("scopeSelector").and_then(Value::as_str).map(str::trim)?;
    if scope.is_empty() || scope == "document" {
        return None;
    }
    value.get("cards").and_then(Value::as_u64)
}

fn unavailable(message: &str, reason: &str) -> AppError {
    AppError::new(ErrorCode::PlatformUnavailable, message).with_details(json!({ "reason": reason }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const READY: &str = r#"{"cards":0,"cardsReadable":true,"scopeSelector":".chat-conversation","button_present":true,"button_enabled":true,"button_selector":"text:换微信","button_by_text":true,"clickSelector":"[data-bossagent-exchange=\"1\"]"}"#;

    fn reason(value: &Value) -> (ErrorCode, String) {
        exchange_state(value).map_err(|e| (e.code, e.details["reason"].as_str().unwrap_or("").to_owned())).unwrap_err()
    }

    fn scoped(fields: Value) -> Value {
        let mut value = json!({ "cardsReadable": true, "scopeSelector": ".chat-conversation" });
        for (key, field) in fields.as_object().expect("object fields") {
            value[key] = field.clone();
        }
        value
    }

    #[test]
    fn exchange_cards_outrank_the_button_and_the_button_needs_a_marked_locator() {
        // 卡片数 > 0 即已换过：不看按钮在不在、可不可用
        let exchanged: Value = serde_json::from_str(
            &READY
                .replace(r#""cards":0"#, r#""cards":2"#)
                .replace(r#""button_present":true"#, r#""button_present":false"#)
                .replace(r#""button_enabled":true"#, r#""button_enabled":false"#),
        )
        .unwrap();
        assert_eq!(exchange_state(&exchanged).unwrap(), Exchange::AlreadyExchanged { cards: 2 });
        let ready: Value = serde_json::from_str(READY).unwrap();
        assert_eq!(
            exchange_state(&ready).unwrap(),
            Exchange::Ready { target: json!({ "selector": "[data-bossagent-exchange=\"1\"]" }), cards: 0 }
        );
        // 普通消息文本只是诊断：textCards > 0 不得变成已交换。
        let mut text_only = ready.clone();
        text_only["textCards"] = json!(2);
        assert_eq!(
            exchange_state(&text_only).unwrap(),
            Exchange::Ready { target: json!({ "selector": "[data-bossagent-exchange=\"1\"]" }), cards: 0 }
        );
        // 没有按钮 / 不可用 / 没有定位：都在尝试点之前失败
        assert_eq!(
            reason(&scoped(json!({ "cards": 0, "button_present": false }))),
            (ErrorCode::PlatformUnavailable, "exchange_button_missing".to_owned())
        );
        let disabled = scoped(json!({ "cards": 0, "button_present": true, "button_enabled": false, "clickSelector": "[data-bossagent-exchange=\"1\"]" }));
        assert_eq!(reason(&disabled), (ErrorCode::ActionDisabled, "exchange_button_disabled".to_owned()));
        assert_eq!(
            reason(&scoped(json!({ "cards": 0, "button_present": true, "button_enabled": true }))),
            (ErrorCode::PlatformUnavailable, "exchange_button_no_locator".to_owned())
        );
        assert_eq!(
            reason(&scoped(json!({ "cards": 0, "button_present": true, "button_enabled": true, "clickSelector": "  " }))),
            (ErrorCode::PlatformUnavailable, "exchange_button_no_locator".to_owned())
        );
    }

    #[test]
    fn an_unreadable_card_count_or_chat_scope_is_an_error_not_zero() {
        assert_eq!(cards_of(&scoped(json!({ "cards": 3 }))), Some(3));
        assert_eq!(cards_of(&json!({ "cards": 3, "scopeSelector": ".chat-conversation" })), Some(3));
        assert_eq!(cards_of(&scoped(json!({ "cards": 0, "textCards": 9 }))), Some(0));
        assert_eq!(cards_of(&scoped(json!({ "cards": -1 }))), None);
        assert_eq!(cards_of(&scoped(json!({ "cards": "3" }))), None);
        assert_eq!(cards_of(&json!({ "cards": 3 })), None);
        assert_eq!(cards_of(&json!({ "cards": 0, "scopeSelector": "document" })), None);
        assert_eq!(cards_of(&json!({ "cards": 0, "cardsReadable": false, "scopeSelector": null })), None);
        assert_eq!(cards_of(&scoped(json!({ "cards": 0, "cardsReadable": null }))), None);
        assert_eq!(cards_of(&json!({})), None);
        for value in [
            json!({}),
            json!({ "cards": null }),
            json!({ "cards": 0, "cardsReadable": false, "scopeSelector": null }),
            json!({ "cards": 0, "scopeSelector": "document" }),
            scoped(json!({ "cards": "many", "button_present": true })),
        ] {
            assert_eq!(reason(&value), (ErrorCode::PlatformUnavailable, "exchange_state_unreadable".to_owned()));
        }
    }
}
