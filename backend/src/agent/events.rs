//! Pi 事件路由（ARCH §6.6、附录 A）：把 Pi 原始事件翻译成对 BossAgent 有意义的"效果"。
//!
//! 纯函数式（不做 I/O），由 `manager` 消费效果：状态机迁移、自动命名、会话索引同步、健康工具数。
//! `agent.event` 透传与 `confirmation.created` 的发布不在此处（后者由 MCP 层在签发票据时发布，避免重复卡片）。

use serde_json::Value;

/// 扩展 `pi.appendEntry("bossagent.health", …)` 的自定义条目类型（§5.5）。
pub const HEALTH_ENTRY: &str = "bossagent.health";
/// UI 发出的系统类提示词前缀（确认同意等），不作为会话标题。
pub const SYSTEM_PROMPT_PREFIX: &str = "[BossAgent";
/// 自动标题长度（字符数）。
pub const TITLE_MAX_CHARS: usize = 20;

#[derive(Debug, Default, PartialEq)]
pub struct Effects {
    /// `agent_start`：状态 → Streaming
    pub agent_started: bool,
    /// `agent_settled`：`Some(aborted)`；状态 → Ready
    pub settled: Option<bool>,
    /// 首条用户消息推导出的会话标题（仅在本进程首次、且非系统类消息时给出）
    pub auto_title: Option<String>,
    /// `entry_appended` 且 `customType == bossagent.health`：实际声明的工具数
    pub health_tools: Option<usize>,
    /// `session_info_changed`：`Some(None)` 表示名称被清除
    pub session_name: Option<Option<String>>,
    /// 会话文件内容变化（`entry_appended` / `session_info_changed`）→ 重扫索引
    pub rescan: bool,
    /// `extension_error`：随包扩展抛错
    pub extension_error: Option<String>,
}

#[derive(Debug, Default)]
pub struct PiEventRouter {
    seen_user_message: bool,
}

impl PiEventRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// 会话切换 / 新建后调用：自动命名只针对新会话的首条用户消息。
    pub fn reset_session(&mut self) {
        self.seen_user_message = false;
    }

    pub fn on_event(&mut self, event: &Value) -> Effects {
        let mut fx = Effects::default();
        match event["type"].as_str().unwrap_or_default() {
            "agent_start" => fx.agent_started = true,
            "agent_settled" => fx.settled = Some(event["aborted"] == true),
            "message_end" => {
                if event["message"]["role"] == "user" && !self.seen_user_message {
                    self.seen_user_message = true;
                    let text = message_text(&event["message"]["content"]);
                    if !is_system_prompt(&text) {
                        fx.auto_title = Some(title_from_message(&text));
                    }
                }
            }
            "entry_appended" => {
                fx.rescan = true;
                if event["entry"]["customType"] == HEALTH_ENTRY {
                    fx.health_tools = event["entry"]["data"]["tools"].as_array().map(|t| t.len());
                }
            }
            "session_info_changed" => {
                fx.session_name = Some(event["name"].as_str().map(str::to_owned));
                fx.rescan = true;
            }
            "extension_error" => {
                fx.extension_error = Some(format!(
                    "{}：{}",
                    event["extensionPath"].as_str().unwrap_or("扩展"),
                    event["error"].as_str().unwrap_or("未知错误")
                ));
            }
            _ => {}
        }
        fx
    }
}

/// `tool_execution_end.result.content[].text` → BossAgent 信封（UI 卡片与日志用；字段容错）。
pub fn tool_result_envelope(event: &Value) -> Option<Value> {
    let texts = event["result"]["content"].as_array()?;
    for block in texts {
        if block["type"] != "text" {
            continue;
        }
        if let Some(text) = block["text"].as_str()
            && let Ok(v) = serde_json::from_str::<Value>(text)
        {
            return Some(v);
        }
    }
    None
}

/// 用户消息纯文本（`content` 为字符串或 text 块数组）。
pub fn message_text(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_owned();
    }
    content
        .as_array()
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

/// 斜杠命令与 UI 系统类提示词（确认同意等）不作为标题。
pub fn is_system_prompt(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with('/') || t.starts_with(SYSTEM_PROMPT_PREFIX)
}

/// 前 20 个字符，换行折叠为空格。
pub fn title_from_message(text: &str) -> String {
    let folded: String = text
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = folded.trim();
    let cut: String = trimmed.chars().take(TITLE_MAX_CHARS).collect();
    cut.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lifecycle_effects_follow_arch_sequence() {
        let mut router = PiEventRouter::new();
        assert!(router.on_event(&json!({"type":"agent_start"})).agent_started);
        // agent_end 不视为空闲
        let mid = router.on_event(&json!({"type":"agent_end","messages":[],"willRetry":false}));
        assert_eq!(mid.settled, None);
        let settled = router.on_event(&json!({"type":"agent_settled","aborted":false}));
        assert_eq!(settled.settled, Some(false));
        assert_eq!(router.on_event(&json!({"type":"agent_settled","aborted":true})).settled, Some(true));
    }

    #[test]
    fn first_user_message_titles_session_once_and_skips_system_prompts() {
        let mut router = PiEventRouter::new();
        let consent = json!({"type":"message_end","message":{"role":"user","content":"[BossAgent 确认] 用户已批准 #abc，请重放"}});
        assert_eq!(router.on_event(&consent).auto_title, None);
        // 已见过首条用户消息 → 之后不再命名
        let second = json!({"type":"message_end","message":{"role":"user","content":"第二条"}});
        assert_eq!(router.on_event(&second).auto_title, None);

        router.reset_session();
        let slash = json!({"type":"message_end","message":{"role":"user","content":"/bossagent:health"}});
        assert_eq!(router.on_event(&slash).auto_title, None);

        router.reset_session();
        let long = json!({"type":"message_end","message":{"role":"user","content":[{"type":"text","text":"帮我看看\n  这个岗位怎么样，我觉得还挺好的，你觉得呢"}]}});
        // 20 个字符（含折叠后的空格与标点）
        assert_eq!(router.on_event(&long).auto_title.as_deref(), Some("帮我看看 这个岗位怎么样，我觉得还挺好的"));

        router.reset_session();
        let assistant = json!({"type":"message_end","message":{"role":"assistant","content":[]}});
        assert_eq!(router.on_event(&assistant).auto_title, None);
        assert!(!router.seen_user_message, "助手消息不算首条用户消息");
    }

    #[test]
    fn health_entry_and_session_info() {
        let mut router = PiEventRouter::new();
        let health = json!({"type":"entry_appended","entry":{"type":"custom","customType":"bossagent.health","data":{"tools":["mcp__bossagent__a","mcp__bossagent__b"]}}});
        let fx = router.on_event(&health);
        assert_eq!(fx.health_tools, Some(2));
        assert!(fx.rescan);
        let named = router.on_event(&json!({"type":"session_info_changed","name":"新名字"}));
        assert_eq!(named.session_name, Some(Some("新名字".into())));
        let cleared = router.on_event(&json!({"type":"session_info_changed"}));
        assert_eq!(cleared.session_name, Some(None));
        let err = router.on_event(&json!({"type":"extension_error","extensionPath":"a.ts","error":"boom"}));
        assert_eq!(err.extension_error.as_deref(), Some("a.ts：boom"));
    }

    #[test]
    fn tool_result_envelope_parses_text_blocks() {
        let env = json!({"ok":false,"requiresConfirmation":true,"code":"CONFIRMATION_REQUIRED","confirmationId":"x"});
        let ev = json!({"type":"tool_execution_end","toolCallId":"c","toolName":"mcp__bossagent__create_project","result":{"content":[{"type":"text","text":env.to_string()}],"details":{}},"isError":false});
        assert_eq!(tool_result_envelope(&ev), Some(env));
        assert_eq!(tool_result_envelope(&json!({"type":"tool_execution_end","result":{"content":[{"type":"text","text":"not json"}]}})), None);
        assert_eq!(tool_result_envelope(&json!({"type":"tool_execution_end"})), None);
    }
}
