//! 平台写的动作 / 通道 / 尝试点与规范化参数（ARCH §11.6 矩阵、§9.4 预览契约）。REST 与 MCP 共用同一份规范化：
//! 进入确认票据指纹的参数恒为 [`WriteArgs::canonical`]（`{job_id, channel[, text]}`），重放时必须逐字一致。

use serde_json::{json, Value};
use uuid::Uuid;

use crate::error::AppError;
use crate::mcp::confirm::Ticket;
use crate::mcp::context::McpScope;
use crate::zhipin::breaker::Scope;
use crate::zhipin::mask::validate_outgoing;
use crate::zhipin::mqtt::DEFAULT_GREETING_TEXT;
use crate::zhipin::throttle::Quota;

/// 三种平台写（与确认票据的 `action` 同名）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteAction {
    SendGreeting,
    SendMessage,
    ExchangeWechat,
}

impl WriteAction {
    pub fn all() -> [WriteAction; 3] {
        [WriteAction::SendGreeting, WriteAction::SendMessage, WriteAction::ExchangeWechat]
    }

    pub fn as_str(self) -> &'static str {
        match self {
            WriteAction::SendGreeting => "send_greeting",
            WriteAction::SendMessage => "send_message",
            WriteAction::ExchangeWechat => "exchange_wechat",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::all().into_iter().find(|a| a.as_str() == value)
    }

    /// UI 文案。
    pub fn label(self) -> &'static str {
        match self {
            WriteAction::SendGreeting => "发送默认招呼",
            WriteAction::SendMessage => "发送消息",
            WriteAction::ExchangeWechat => "交换微信",
        }
    }

    /// 哪种额度被预占（ARCH §8.4）。
    pub fn quota(self) -> Quota {
        match self {
            WriteAction::SendGreeting => Quota::Greeting,
            WriteAction::SendMessage => Quota::Message,
            WriteAction::ExchangeWechat => Quota::Exchange,
        }
    }

    /// 主 scope（拒绝 / 身份错误时熔断它）。
    pub fn main_scope(self) -> Scope {
        match self {
            WriteAction::SendGreeting | WriteAction::SendMessage => Scope::Send,
            WriteAction::ExchangeWechat => Scope::PageWrite,
        }
    }

    /// PRD 缺省通道：招呼走页面、消息走 MQTT、换微信只有页面。
    pub fn default_channel(self) -> Channel {
        match self {
            WriteAction::SendGreeting => Channel::Page,
            WriteAction::SendMessage => Channel::Mqtt,
            WriteAction::ExchangeWechat => Channel::Page,
        }
    }

    /// 招呼与消息两条通道都可走；换微信只有页面通道。
    pub fn supports_channel(self, channel: Channel) -> bool {
        matches!(self, WriteAction::SendGreeting | WriteAction::SendMessage) || channel == Channel::Page
    }

    /// 越过尝试点的时刻（ARCH §11.6）：页面通道是真实点击，MQTT 是 PUBLISH。
    pub fn attempt_point(self, channel: Channel) -> AttemptPoint {
        match (self, channel) {
            (WriteAction::SendGreeting, Channel::Page) => AttemptPoint::GreetingClick,
            (WriteAction::SendGreeting, Channel::Mqtt) => AttemptPoint::GreetingPublish,
            (WriteAction::SendMessage, Channel::Page) => AttemptPoint::MessageSendClick,
            (WriteAction::SendMessage, Channel::Mqtt) => AttemptPoint::MessagePublish,
            (WriteAction::ExchangeWechat, _) => AttemptPoint::ExchangeClick,
        }
    }

    /// 预览与执行要检查的熔断 scope，主 scope 在前。
    pub fn check_scopes(self, channel: Channel) -> Vec<Scope> {
        match (self.main_scope(), channel) {
            (Scope::Send, Channel::Page) => vec![Scope::Send, Scope::PageWrite],
            (scope, _) => vec![scope],
        }
    }
}

/// 两条正式通道（ADR-029）：页面操作与 MQTT。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Page,
    Mqtt,
}

impl Channel {
    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Page => "page",
            Channel::Mqtt => "mqtt",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "page" => Some(Channel::Page),
            "mqtt" => Some(Channel::Mqtt),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Channel::Page => "页面操作",
            Channel::Mqtt => "MQTT",
        }
    }
}

/// 尝试点：之前失败一律 `released`，之后永不重试 / 不换通道。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptPoint {
    GreetingClick,
    GreetingPublish,
    MessageSendClick,
    MessagePublish,
    ExchangeClick,
}

impl AttemptPoint {
    pub fn as_str(self) -> &'static str {
        match self {
            AttemptPoint::GreetingClick => "greeting_click",
            AttemptPoint::GreetingPublish => "greeting_publish",
            AttemptPoint::MessageSendClick => "message_send_click",
            AttemptPoint::MessagePublish => "message_publish",
            AttemptPoint::ExchangeClick => "exchange_click",
        }
    }
}

/// 谁在驱动这次平台写：决定票据如何消费（MCP 校验令牌方向；UI 经运行时令牌层）与聊天行的 `source`。
#[derive(Debug, Clone)]
pub enum Caller {
    Mcp(McpScope),
    Ui { project_id: i64 },
}

impl Caller {
    /// 票据所属方向：MCP 走写权限解析（外部只读令牌 → 403），UI 为当前方向。
    pub fn resolve_project(&self) -> Result<i64, AppError> {
        match self {
            Caller::Mcp(scope) => scope.resolve_write(),
            Caller::Ui { project_id } => Ok(*project_id),
        }
    }

    /// 消费票据（一次性）：MCP 校验令牌方向 / 动作 / 指纹 / 状态；UI 经运行时令牌层，只校验票据方向与其余各项（ADR-015）。
    pub fn consume(&self, state: &crate::state::AppState, id: Uuid, project_id: i64, args: &WriteArgs) -> Result<Ticket, AppError> {
        let (action, params) = (args.action.as_str(), args.canonical());
        match self {
            Caller::Mcp(scope) => state.confirm.consume(id, scope, action, project_id, Some(args.job_id), &params),
            Caller::Ui { .. } => state.confirm.consume_ui(id, action, project_id, Some(args.job_id), &params),
        }
    }

    /// 聊天行 `source`：Agent 起草为 `agent_draft`，用户在界面发起为 `user`。
    pub fn message_source(&self) -> &'static str {
        match self {
            Caller::Mcp(_) => crate::storage::repos::conversations::SOURCE_AGENT_DRAFT,
            Caller::Ui { .. } => crate::storage::repos::conversations::SOURCE_USER,
        }
    }

    /// 审计里的发起方。
    pub(crate) fn via(&self) -> &'static str {
        match self {
            Caller::Mcp(_) => "mcp",
            Caller::Ui { .. } => "ui",
        }
    }
}

/// 一次平台写的规范化参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteArgs {
    pub action: WriteAction,
    pub job_id: i64,
    pub channel: Channel,
    /// 仅 `send_message`：已通过 [`validate_outgoing`] 的文本（去首尾空白）。
    pub text: Option<String>,
}

impl WriteArgs {
    /// 解析入口参数：`channel` 缺省取动作缺省；`text` 只对 `send_message` 合法且必须通过外发校验。
    pub fn parse(action: WriteAction, job_id: i64, channel: Option<&str>, text: Option<&str>) -> Result<Self, AppError> {
        if job_id <= 0 {
            return Err(AppError::validation("job_id 必须是正整数"));
        }
        let channel = match channel.map(str::trim).filter(|c| !c.is_empty()) {
            Some(raw) => Channel::parse(raw).ok_or_else(|| AppError::validation("channel 必须是 page 或 mqtt"))?,
            None => action.default_channel(),
        };
        if !action.supports_channel(channel) {
            return Err(AppError::validation(format!("{} 不支持 {} 通道", action.as_str(), channel.as_str())));
        }
        let text = match (action, text.map(str::trim).filter(|t| !t.is_empty())) {
            (WriteAction::SendMessage, Some(raw)) => Some(validate_outgoing(raw).map_err(|e| AppError::validation(e.to_string()))?),
            (WriteAction::SendMessage, None) => return Err(AppError::validation("send_message 需要消息文本 text")),
            (_, Some(_)) => return Err(AppError::validation(format!("{} 不接受自定义文本", action.as_str()))),
            (_, None) => None,
        };
        Ok(Self { action, job_id, channel, text })
    }

    /// 实际发往平台的文本：招呼为服务端固定话术，消息为用户文本，换微信没有。
    pub fn effective_text(&self) -> Option<&str> {
        match self.action {
            WriteAction::SendGreeting => Some(DEFAULT_GREETING_TEXT),
            WriteAction::SendMessage => self.text.as_deref(),
            WriteAction::ExchangeWechat => None,
        }
    }

    /// 进入票据指纹的参数（必须与预览时完全一致）。
    pub fn canonical(&self) -> Value {
        let mut params = json!({ "job_id": self.job_id, "channel": self.channel.as_str() });
        if let Some(text) = self.effective_text() {
            params["text"] = json!(text);
        }
        params
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_normalize_channel_text_and_canonical_params() {
        let greeting = WriteArgs::parse(WriteAction::SendGreeting, 7, None, None).unwrap();
        assert_eq!((greeting.channel, greeting.effective_text()), (Channel::Page, Some(DEFAULT_GREETING_TEXT)));
        assert_eq!(greeting.canonical(), json!({ "job_id": 7, "channel": "page", "text": DEFAULT_GREETING_TEXT }));
        let message = WriteArgs::parse(WriteAction::SendMessage, 7, Some(" mqtt "), Some("  您好，请问团队规模？  ")).unwrap();
        assert_eq!((message.channel, message.text.as_deref()), (Channel::Mqtt, Some("您好，请问团队规模？")));
        assert_eq!(message.canonical(), json!({ "job_id": 7, "channel": "mqtt", "text": "您好，请问团队规模？" }));
        assert_eq!(WriteAction::ExchangeWechat.default_channel(), Channel::Page);
        // 招呼 / 消息两条通道都可用；换微信只有页面
        for action in [WriteAction::SendGreeting, WriteAction::SendMessage] {
            let text = (action == WriteAction::SendMessage).then_some("您好");
            assert_eq!(WriteArgs::parse(action, 7, Some("page"), text).unwrap().channel, Channel::Page);
            assert_eq!(WriteArgs::parse(action, 7, Some("mqtt"), text).unwrap().channel, Channel::Mqtt);
        }
        assert_eq!(WriteArgs::parse(WriteAction::ExchangeWechat, 7, Some("page"), None).unwrap().channel, Channel::Page);

        for (action, channel, text, code) in [
            (WriteAction::ExchangeWechat, Some("mqtt"), None, "exchange_wechat 不支持 mqtt 通道"),
            (WriteAction::SendGreeting, Some("email"), None, "channel 必须是 page 或 mqtt"),
            (WriteAction::SendGreeting, None, Some("自定义"), "send_greeting 不接受自定义文本"),
            (WriteAction::SendMessage, None, None, "send_message 需要消息文本 text"),
            (WriteAction::SendMessage, None, Some("加我微信 abc_12345"), "消息不能包含微信号样式"),
            (WriteAction::SendMessage, None, Some("   "), "send_message 需要消息文本 text"),
        ] {
            let err = WriteArgs::parse(action, 1, channel, text).unwrap_err();
            assert_eq!((err.code, err.message.as_str()), (crate::error::ErrorCode::Validation, code));
        }
        assert_eq!(WriteArgs::parse(WriteAction::SendGreeting, 0, None, None).unwrap_err().message, "job_id 必须是正整数");
    }

    #[test]
    fn scopes_and_attempt_points_follow_the_matrix() {
        assert_eq!(WriteAction::SendGreeting.check_scopes(Channel::Page), [Scope::Send, Scope::PageWrite]);
        assert_eq!(WriteAction::SendGreeting.check_scopes(Channel::Mqtt), [Scope::Send]);
        assert_eq!(WriteAction::SendMessage.check_scopes(Channel::Page), [Scope::Send, Scope::PageWrite]);
        assert_eq!(WriteAction::ExchangeWechat.check_scopes(Channel::Page), [Scope::PageWrite]);
        assert_eq!(WriteAction::SendGreeting.attempt_point(Channel::Page), AttemptPoint::GreetingClick);
        assert_eq!(WriteAction::SendGreeting.attempt_point(Channel::Mqtt), AttemptPoint::GreetingPublish);
        assert_eq!(WriteAction::SendMessage.attempt_point(Channel::Page), AttemptPoint::MessageSendClick);
        assert_eq!(WriteAction::SendMessage.attempt_point(Channel::Mqtt), AttemptPoint::MessagePublish);
        assert_eq!(WriteAction::ExchangeWechat.attempt_point(Channel::Page), AttemptPoint::ExchangeClick);
        for action in WriteAction::all() {
            assert_eq!(WriteAction::parse(action.as_str()), Some(action));
        }
        assert_eq!(WriteAction::parse("send_cat"), None);
    }
}
