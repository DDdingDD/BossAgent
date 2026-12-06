//! 附录 D 的页面脚本（ARCH §9.7）：`scripts/*.js` 经 `include_str!` 嵌入，首行拼接 `/*bossagent:<name>*/` 标记。
//!
//! 标记供 mock（`tests/common/webdriver_mock.rs`）路由与日志识别；JS 文件本身不含标记，可用 `node --check` 校验语法。
//! 注释里标 ✱ 的脚本，其选择器尚未在真实页面验证：全部多候选兜底并上报 `candidates` 命中数，待只读探针结论固化。
//! 脚本在 WebDriver 的函数包装里执行，`arguments` 即调用方传入的 `args`；异步脚本以最后一个参数为回调。

use serde_json::{Value, json};

pub const MARKER_PREFIX: &str = "/*bossagent:";
pub const MARKER_SUFFIX: &str = "*/";

macro_rules! script {
    ($const:ident, $name:literal, $file:literal) => {
        pub const $const: &str = concat!("/*bossagent:", $name, "*/\n", include_str!($file));
    };
}

// 只读：当前 URL / 是否登录页 / 是否安全验证页 / 正文长度。
script!(DETECT_PAGE_STATE, "detect_page_state", "scripts/detect_page_state.js");
// 只读：页面内请求 `getUserInfo` 取当前账号 id（异步：同步 execute 等不到 fetch）。
script!(READ_PAGE_IDENTITY, "read_page_identity", "scripts/read_page_identity.js");
// 只读：等待岗位卡片出现（MutationObserver + 超时兜底查询）。
script!(WAIT_FOR_CARD, "wait_for_card", "scripts/wait_for_card.js");
// 只读：岗位卡片滚到视口中间。
script!(SCROLL_INTO_VIEW, "scroll_into_view", "scripts/scroll_into_view.js");
// 只读：岗位卡片字段。
script!(READ_CARD, "read_card", "scripts/read_card.js");
// 只读：目标元素的中心坐标（供 Actions 点击）。
script!(CLICK_CENTER, "click_center", "scripts/click_center.js");
// 回退：对目标直接调 DOM `click()`。
script!(DOM_CLICK, "dom_click", "scripts/dom_click.js");
// ✱ 只读：点卡片后等待详情面板并核对岗位。
script!(WAIT_FOR_DETAIL_PANEL, "wait_for_detail_panel", "scripts/wait_for_detail_panel.js");
// ✱ 只读：详情面板的「立即沟通」按钮文案 / 可用性。
script!(READ_CHAT_BUTTON, "read_chat_button", "scripts/read_chat_button.js");
// ✱ 只读：聊天页里定位目标岗位的会话列表项（不点击）。
script!(OPEN_CHAT_PAGE, "open_chat_page", "scripts/open_chat_page.js");
// ✱ 只读：等待输入框与发送按钮出现。
script!(WAIT_FOR_CHAT_INPUT, "wait_for_chat_input", "scripts/wait_for_chat_input.js");
// ✱ 只读：「换微信」按钮与交换微信卡片数量。
script!(READ_EXCHANGE_STATE, "read_exchange_state", "scripts/read_exchange_state.js");
// ✱ 只读：当前会话最后一条本人发出的消息。
script!(READ_LAST_OUTGOING, "read_last_outgoing", "scripts/read_last_outgoing.js");
// ✱ 只读：点「立即沟通」后是否弹出招呼语弹窗，并给出弹窗内「发送」按钮的定位选择器。
script!(DETECT_GREETING_DIALOG, "detect_greeting_dialog", "scripts/detect_greeting_dialog.js");
// ✱ 写：页面消息通道——把文本逐字写入输入框并点击「发送」（只在尝试点 message_send_click 之后执行）。
script!(TYPE_AND_SEND_CHAT, "type_and_send_chat", "scripts/type_and_send_chat.js");
// ✱ 只读：点「换微信」后是否出现确认弹层，并给出弹层内「确定」按钮的定位选择器。
script!(DETECT_EXCHANGE_CONFIRM, "detect_exchange_confirm", "scripts/detect_exchange_confirm.js");
// 只读：薪资私有区数字解码。
script!(DECODE_SALARY, "decode_salary", "scripts/decode_salary.js");

/// 全部脚本 `(名字, 常量)`；名字即首行标记。
pub const ALL: &[(&str, &str)] = &[
    ("detect_page_state", DETECT_PAGE_STATE),
    ("read_page_identity", READ_PAGE_IDENTITY),
    ("wait_for_card", WAIT_FOR_CARD),
    ("scroll_into_view", SCROLL_INTO_VIEW),
    ("read_card", READ_CARD),
    ("click_center", CLICK_CENTER),
    ("dom_click", DOM_CLICK),
    ("wait_for_detail_panel", WAIT_FOR_DETAIL_PANEL),
    ("read_chat_button", READ_CHAT_BUTTON),
    ("open_chat_page", OPEN_CHAT_PAGE),
    ("wait_for_chat_input", WAIT_FOR_CHAT_INPUT),
    ("read_exchange_state", READ_EXCHANGE_STATE),
    ("read_last_outgoing", READ_LAST_OUTGOING),
    ("detect_greeting_dialog", DETECT_GREETING_DIALOG),
    ("type_and_send_chat", TYPE_AND_SEND_CHAT),
    ("detect_exchange_confirm", DETECT_EXCHANGE_CONFIRM),
    ("decode_salary", DECODE_SALARY),
];

/// 会真实写入平台的脚本（输入并发送消息）；只读探针断言从不执行它们，页面流程只在越过尝试点之后执行它们。
/// 「换微信」与它弹层里的「确定」不是脚本，而是 WebDriver Actions 对 `click_center` / `read_exchange_state` /
/// `detect_exchange_confirm` 所给标记的点击，同样只在尝试点之后由 `messaging::execute` 发出。
pub const WRITE_SCRIPTS: &[&str] = &["type_and_send_chat"];

/// 脚本首行标记里的名字；没有标记为 `None`。
pub fn marker_of(script: &str) -> Option<&str> {
    let rest = script.strip_prefix(MARKER_PREFIX)?;
    let end = rest.find(MARKER_SUFFIX)?;
    Some(&rest[..end])
}

/// 按标记名取脚本常量。
pub fn by_name(name: &str) -> Option<&'static str> {
    ALL.iter().find(|(n, _)| *n == name).map(|(_, s)| *s)
}

pub fn is_write_script(name: &str) -> bool {
    WRITE_SCRIPTS.contains(&name)
}

/// 点击目标的定位参数（`click_center` / `dom_click` 的 `target`）：按 `encryptJobId` → `selector` → `text` 顺序定位；空白值不传。
pub fn target(encrypt_job_id: Option<&str>, selector: Option<&str>, text: Option<&str>) -> Value {
    fn present(value: Option<&str>) -> Option<&str> {
        value.filter(|s| !s.trim().is_empty())
    }
    let mut v = json!({});
    if let Some(id) = present(encrypt_job_id) {
        v["encryptJobId"] = json!(id);
    }
    if let Some(selector) = present(selector) {
        v["selector"] = json!(selector);
    }
    if let Some(text) = present(text) {
        v["text"] = json!(text);
    }
    v
}

/// 岗位卡片链接（按 `encrypt_job_id`）的定位参数。
pub fn job_card_target(encrypt_job_id: &str) -> Value {
    target(Some(encrypt_job_id), None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_script_starts_with_its_marker_and_names_are_unique() {
        let mut names = Vec::new();
        for (name, script) in ALL {
            assert_eq!(marker_of(script), Some(*name), "{name} 的首行标记不符");
            assert!(script.contains('\n'), "{name} 不应只有标记");
            names.push(*name);
        }
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), ALL.len());
        assert_eq!(by_name("wait_for_card"), Some(WAIT_FOR_CARD));
        assert_eq!(by_name("nope"), None);
        assert_eq!(marker_of("var x = 1;"), None);
        assert_eq!(marker_of("/*bossagent:x*/ y"), Some("x"));
        assert!(is_write_script("type_and_send_chat") && !is_write_script("click_center"));
    }

    #[test]
    fn target_arguments_keep_only_present_locators() {
        assert_eq!(target(Some("e-1"), None, None), json!({ "encryptJobId": "e-1" }));
        assert_eq!(target(None, Some(".btn"), Some("立即沟通")), json!({ "selector": ".btn", "text": "立即沟通" }));
        assert_eq!(target(None, Some("  "), None), json!({}));
        assert_eq!(job_card_target("e-9"), json!({ "encryptJobId": "e-9" }));
    }
}
