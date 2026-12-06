//! MCP 信封（ARCH §9.4）：成功 `{"ok":true,"data":…}` 同时写入 `structuredContent` 与 `content[0].text`；
//! 失败 `isError:true` + `{"ok":false,"code","message","details"}`。
//!
//! `CONFIRMATION_REQUIRED` 是失败信封的扩展（预览契约，跨模块稳定）：按 §9.4 规范文本以
//! `isError:true` 返回，避免 Pi 把"需要确认"当作成功结果继续推进。

use rmcp::model::{CallToolResult, ContentBlock};
use serde::Serialize;
use serde_json::{json, Value};

use super::confirm::Ticket;
use crate::error::AppError;

pub const NEXT_STEP: &str = "展示完整预览并等待 UI 批准通知；只有收到通知后，才能以完全相同参数并携带 confirmation_id 重放。不得自行批准。";

/// 把同一 JSON 写进 text 与 structuredContent。
pub fn result(body: Value, is_error: bool) -> CallToolResult {
    let text = body.to_string();
    let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
    result.structured_content = Some(body);
    result.is_error = Some(is_error);
    result
}

pub fn ok(data: Value) -> CallToolResult {
    result(json!({ "ok": true, "data": data }), false)
}

/// 领域视图（`TaskView` / `LoginStateView` 等普通结构体）直接作为 `data`，与 REST 返回同一形态。
/// 序列化失败按 `INTERNAL` 信封返回而不是 panic。
pub fn ok_view<T: Serialize>(view: T) -> Result<CallToolResult, CallToolResult> {
    match serde_json::to_value(view) {
        Ok(data) => Ok(ok(data)),
        Err(e) => Err(err(&AppError::internal(format!("视图序列化失败：{e}")))),
    }
}

pub fn err(e: &AppError) -> CallToolResult {
    result(e.body(), true)
}

/// `CONFIRMATION_REQUIRED` 预览信封。
pub fn confirmation_required(ticket: &Ticket, now: time::OffsetDateTime) -> CallToolResult {
    let body = json!({
        "ok": false,
        "requiresConfirmation": true,
        "code": "CONFIRMATION_REQUIRED",
        "message": "此操作需要用户确认",
        "confirmationId": ticket.id,
        "origin": ticket.origin.as_str(),
        "expiresAt": ticket.expires_at_iso(),
        "expiresInSeconds": ticket.expires_in_seconds(now),
        "preview": ticket.preview,
        "nextStep": NEXT_STEP,
    });
    result(body, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::ContentBlock;

    #[test]
    fn envelopes_carry_text_and_structured_content() {
        let ok = ok(json!({ "a": 1 }));
        assert_eq!(ok.is_error, Some(false));
        assert_eq!(ok.structured_content.as_ref().unwrap()["ok"], true);
        // content[0].text 与 structuredContent 必须是同一 JSON（键序无关：serde_json 默认按键排序）
        match &ok.content[0] {
            ContentBlock::Text(t) => assert_eq!(
                serde_json::from_str::<Value>(&t.text).unwrap(),
                ok.structured_content.clone().unwrap()
            ),
            other => panic!("unexpected content {other:?}"),
        }

        let e = err(&AppError::validation("坏参数"));
        assert_eq!(e.is_error, Some(true));
        let body = e.structured_content.unwrap();
        assert_eq!(body["code"], "VALIDATION");
        assert_eq!(body["message"], "坏参数");
    }
}
