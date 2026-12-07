//! Pi 事件路由（ARCH §6.6、附录 A）：把 Pi 原始事件翻译成对 BossAgent 有意义的"效果"。
//!
//! 纯函数式（不做 I/O），由 `manager` 消费效果：状态机迁移、自动命名、会话索引同步、健康工具数、面试问答文本。
//! `agent.event` 透传与 `confirmation.created` 的发布不在此处（后者由 MCP 层在签发票据时发布，避免重复卡片）。

use serde_json::Value;

use crate::interviews::capture::{self, Captured};

/// 扩展 `pi.appendEntry("bossagent.health", …)` 的自定义条目类型（§5.5）。
pub const HEALTH_ENTRY: &str = "bossagent.health";
/// 扩展 `pi.appendEntry("bossagent.interview_turn", …)`：带标记的面试官回合，先于同一条 assistant `message_end` 到达。
pub const INTERVIEW_TURN_ENTRY: &str = "bossagent.interview_turn";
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
    /// `message_end` 里可能与面试有关的文本（面试官回合 / 发言、候选人回答）；落库在 `manager`。
    pub interview: Option<Captured>,
}

#[derive(Debug, Default)]
pub struct PiEventRouter {
    seen_user_message: bool,
    /// 刚收到、还没被 assistant `message_end` 消费的面试回合条目。
    armed_turn: Option<capture::Turn>,
}

impl PiEventRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// 会话切换 / 新建后调用：自动命名只针对新会话的首条用户消息。
    pub fn reset_session(&mut self) {
        self.seen_user_message = false;
        self.armed_turn = None;
    }

    pub fn on_event(&mut self, event: &Value) -> Effects {
        let mut fx = Effects::default();
        match event["type"].as_str().unwrap_or_default() {
            "agent_start" => fx.agent_started = true,
            "agent_settled" => {
                // 回合结束：没被消费的条目是陈旧的，不能带进下一回合
                self.armed_turn = None;
                fx.settled = Some(event["aborted"] == true);
            }
            "message_end" => {
                let message = &event["message"];
                let text = message_text(&message["content"]);
                match message["role"].as_str().unwrap_or_default() {
                    "user" => {
                        if !self.seen_user_message {
                            self.seen_user_message = true;
                            if !is_system_prompt(&text) {
                                fx.auto_title = Some(title_from_message(&text));
                            }
                        }
                        // 候选人的回答；UI 系统类提示词（确认、快捷动作）与斜杠命令不算
                        if !is_system_prompt(&text) {
                            fx.interview = Some(Captured::Answer(text));
                        }
                    }
                    "assistant" => {
                        if matches!(message["stopReason"].as_str(), Some("aborted" | "error")) {
                            // 中断 / 错误消息只是残文：丢弃已武装条目，不落库，也不泄漏给下一条消息
                            self.armed_turn = None;
                        } else {
                            fx.interview = match self.armed_turn.take() {
                                Some(turn) => Some(Captured::Turn(turn)),
                                None if text.trim().is_empty() => None,
                                None => Some(Captured::Summary(text)),
                            };
                        }
                    }
                    _ => {}
                }
            }
            "entry_appended" => {
                fx.rescan = true;
                let entry = &event["entry"];
                if entry["customType"] == HEALTH_ENTRY {
                    fx.health_tools = entry["data"]["tools"].as_array().map(|t| t.len());
                } else if entry["customType"] == INTERVIEW_TURN_ENTRY
                    && let Some(turn) = capture::parse_turn(&entry["data"])
                {
                    // 形状不合法的条目忽略：这条消息随后按普通助手发言落库
                    self.armed_turn = Some(turn);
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
                .join("\n")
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
    use crate::interviews::capture::{Segment, Turn};
    use serde_json::json;

    #[test]
    fn interview_turn_entry_arms_the_next_assistant_message() {
        let mut router = PiEventRouter::new();
        let entry = |text: &str, segments: Value| {
            json!({"type":"entry_appended","entry":{"type":"custom","customType":"bossagent.interview_turn","data":{"version":1,"text":text,"segments":segments}}})
        };
        let assistant = |text: &str| json!({"type":"message_end","message":{"role":"assistant","content":text}});
        let turn = entry("【第1题】讲讲所有权", json!([{ "kind": "question", "text": "讲讲所有权", "question_no": 1 }]));

        // 带标记的回合：条目先到（本身不产出待落库文本），随后的 assistant message_end 消费它
        let fx = router.on_event(&turn);
        assert!(fx.rescan && fx.interview.is_none());
        let fx = router.on_event(&assistant("【第1题】讲讲所有权"));
        assert_eq!(fx.interview, Some(Captured::Turn(Turn { segments: vec![Segment { kind: "question".into(), text: "讲讲所有权".into(), question_no: Some(1) }] })));
        // 条目只消费一次：之后不带标记的消息是普通发言；空文本（只有工具调用）不记
        assert_eq!(router.on_event(&assistant("不错")).interview, Some(Captured::Summary("不错".into())));
        assert_eq!(router.on_event(&assistant("  ")).interview, None);

        // 形状不合法的条目被忽略 → 这条消息回退成普通发言
        assert!(router.on_event(&entry("原文", json!([{ "kind": "summary", "text": "不在原文里" }]))).interview.is_none());
        assert_eq!(router.on_event(&assistant("【第2题】原文")).interview, Some(Captured::Summary("【第2题】原文".into())));

        // 陈旧的条目不跨回合：agent_settled / 会话切换后清空
        router.on_event(&turn);
        router.on_event(&json!({"type":"agent_settled","aborted":false}));
        assert_eq!(router.on_event(&assistant("下一位")).interview, Some(Captured::Summary("下一位".into())));
        router.on_event(&turn);
        router.reset_session();
        assert_eq!(router.on_event(&assistant("新会话")).interview, Some(Captured::Summary("新会话".into())));
    }

    #[test]
    fn aborted_or_error_assistant_messages_drop_partial_text_and_armed_turn() {
        let mut router = PiEventRouter::new();
        let entry = json!({"type":"entry_appended","entry":{"type":"custom","customType":"bossagent.interview_turn","data":{"version":1,"text":"【第1题】讲讲所有权","segments":[{"kind":"question","text":"讲讲所有权","question_no":1}]}}});
        let partial = |reason: &str| json!({"type":"message_end","message":{"role":"assistant","content":"残文","stopReason":reason}});

        for reason in ["aborted", "error"] {
            assert_eq!(router.on_event(&partial(reason)).interview, None);
            router.on_event(&entry);
            assert_eq!(router.on_event(&partial(reason)).interview, None);
            // 异常消息既不能产出 Summary / Turn，也不能把条目留给下一条正常消息
            assert_eq!(router.on_event(&json!({"type":"message_end","message":{"role":"assistant","content":"下一条"}})).interview, Some(Captured::Summary("下一条".into())));
        }

        // 正常 stop 仍消费条目；其他既有用例覆盖缺失 stopReason
        router.on_event(&entry);
        let stopped = json!({"type":"message_end","message":{"role":"assistant","content":"【第1题】讲讲所有权","stopReason":"stop"}});
        assert!(matches!(router.on_event(&stopped).interview, Some(Captured::Turn(_))));
    }

    #[test]
    fn message_text_joins_multiple_text_blocks_with_newlines() {
        let mut router = PiEventRouter::new();
        let content = json!([{"type":"text","text":"第一段"},{"type":"image","text":"忽略"},{"type":"text","text":"第二段"}]);
        let user = json!({"type":"message_end","message":{"role":"user","content":content.clone()}});
        assert_eq!(router.on_event(&user).interview, Some(Captured::Answer("第一段\n第二段".into())));
        let assistant = json!({"type":"message_end","message":{"role":"assistant","content":content}});
        assert_eq!(router.on_event(&assistant).interview, Some(Captured::Summary("第一段\n第二段".into())));

        assert_eq!(message_text(&json!("字符串")), "字符串");
        assert_eq!(message_text(&json!([{"type":"text","text":"单块"}])), "单块");
    }

    #[test]
    fn user_messages_become_answers_unless_they_are_system_prompts() {
        let mut router = PiEventRouter::new();
        let user = |text: &str| json!({"type":"message_end","message":{"role":"user","content":text}});
        let pinned = "所有权是值语义\n\n[岗位 #7] 某公司";
        assert_eq!(router.on_event(&user(pinned)).interview, Some(Captured::Answer(pinned.into())), "岗位引用行由落库一侧剥离");
        for system in ["[BossAgent 面试：提示] 请就当前这一题给出提示", "/skill:mock-interview 岗位#7", "[BossAgent 确认] 用户已批准"] {
            assert_eq!(router.on_event(&user(system)).interview, None, "{system}");
        }
        // 非用户 / 助手消息（工具结果）与面试无关
        assert_eq!(router.on_event(&json!({"type":"message_end","message":{"role":"toolResult","content":"x"}})).interview, None);
    }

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
