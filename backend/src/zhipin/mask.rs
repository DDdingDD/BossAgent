//! 会话脱敏与外发文本校验（ARCH §11.5、PRD F-10-03 / F-10-07）。
//!
//! 入库、WS、Agent 读取前一律经 [`mask_message`] / [`mask_text`]：≥7 位数字（允许单个空格 / 短横线分隔）、邮箱、URL / 裸域名、
//! Markdown 链接、微信号样式 → `[redacted]`；交换卡片按类型整体替换为 `[交换微信卡片]`，不依赖正则识别微信号。
//! 外发文本经 [`validate_outgoing`]：1–200 字、单行、无控制字符，并本地拒绝 URL / 裸域名 / Markdown 链接（移植 BossKit
//! `normalize_message`）与邮箱 / 手机号样例 / 微信号样式（BossAgent 新增规则）。
//!
//! 不引入正则 crate：按字节扫描（所有特殊字符都是 ASCII，UTF-8 多字节字符内不会出现 ASCII 字节，切点始终落在字符边界）。

use serde_json::Value;

pub const REDACTED: &str = "[redacted]";
pub const EXCHANGE_CARD_PLACEHOLDER: &str = "[交换微信卡片]";
pub const NON_TEXT_PLACEHOLDER: &str = "[非文本消息]";
pub const MAX_MESSAGE_CHARS: usize = 200;

/// 可以出现在 URL 路径 / 查询里的 ASCII 字符。
const URL_CHARS: &[u8] = b"-._~:/?#[]@!$&'()*+,;=%";
/// 邮箱本地部分允许的额外 ASCII 字符。
const LOCAL_CHARS: &[u8] = b"._%+-";
/// 微信号 ID 除字母数字外允许的字符。
const ID_CHARS: &[u8] = b"-_";
const SCHEMES: &[&str] = &["http://", "https://", "ftp://"];
/// 微信号样式的关键字（ASCII 关键字不区分大小写且要求词首）。
const WECHAT_KEYWORDS: &[&str] = &["微信", "weixin", "v信", "薇信", "威信", "wx", "vx"];
/// 关键字与微信号之间允许的间隔字符数上限（「微信号：」「/」等）。
const WECHAT_GAP_CHARS: usize = 6;
/// 微信号：字母开头，6–20 位字母数字 / `_` / `-`。
const WECHAT_ID_MIN: usize = 6;
const WECHAT_ID_MAX: usize = 20;

/// 常见顶级域（裸域名识别用，已排序供二分查找；刻意不含 `js` / `ts` / `dev` 之外的技术缩写，避免把 Node.js 之类的词
/// 当成域名）。
const TLDS: &[&str] = &[
    "aero", "ai", "app", "asia", "at", "au", "be", "biz", "br", "ca", "cat", "cc", "cf", "cl", "club", "cn", "co", "com", "coop", "cz",
    "de", "dev", "dk", "edu", "es", "eu", "fi", "fm", "fr", "ga", "gg", "gov", "gq", "hk", "hu", "id", "ie", "il", "in", "info", "int",
    "io", "ir", "it", "jobs", "jp", "kr", "link", "me", "ml", "mobi", "mx", "my", "name", "net", "nl", "no", "nz", "online", "org",
    "ph", "pl", "pro", "pt",
    "pw", "ro", "ru", "sa", "se", "sg", "shop", "site", "so", "tel", "th", "tk", "to", "top", "travel", "tv", "tw", "uk", "us", "vip",
    "vn", "work", "xyz", "za",
];

/// ✱ 交换卡片的显式标记（顶层或 `body` 下，未经真实历史验证；首次真实同步后固化）。
const EXCHANGE_MARKERS: &[&str] =
    &["exchangeCard", "isExchangeCard", "wechatExchange", "wechatExchangeCard", "exchangeWechat", "wechatCard"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SensitiveKind {
    Phone,
    Email,
    Url,
    Domain,
    Link,
    Wechat,
}

impl SensitiveKind {
    pub fn label(self) -> &'static str {
        match self {
            SensitiveKind::Phone => "手机号样式的数字",
            SensitiveKind::Email => "邮箱",
            SensitiveKind::Url => "URL",
            SensitiveKind::Domain => "域名",
            SensitiveKind::Link => "链接",
            SensitiveKind::Wechat => "微信号样式",
        }
    }
}

/// 文本中的一段敏感内容：`start..end` 为字节偏移（字符边界）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sensitive {
    pub start: usize,
    pub end: usize,
    pub kind: SensitiveKind,
}

/// 外发文本的本地拒绝原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OutgoingError {
    #[error("消息不能为空")]
    Empty,
    #[error("消息不能超过 {MAX_MESSAGE_CHARS} 字")]
    TooLong,
    #[error("消息必须是单行文本，不能含换行")]
    Multiline,
    #[error("消息不能含控制字符")]
    Control,
    #[error("消息不能包含{}", .0.label())]
    Sensitive(SensitiveKind),
}

/// 外发文本校验：通过则返回去除首尾空白后的文本。
pub fn validate_outgoing(raw: &str) -> Result<String, OutgoingError> {
    let text = raw.trim();
    let count = text.chars().count();
    if count == 0 {
        return Err(OutgoingError::Empty);
    }
    if count > MAX_MESSAGE_CHARS {
        return Err(OutgoingError::TooLong);
    }
    if text.contains(['\n', '\r']) {
        return Err(OutgoingError::Multiline);
    }
    if text.chars().any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}' || (c.is_whitespace() && c != ' ')) {
        return Err(OutgoingError::Control);
    }
    match find_sensitive(text) {
        Some(found) => Err(OutgoingError::Sensitive(found.kind)),
        None => Ok(text.to_owned()),
    }
}

/// 文本里的第一处敏感内容。
pub fn find_sensitive(text: &str) -> Option<Sensitive> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let found = if bytes[i].is_ascii() { ascii_detector_at(text, bytes, i) } else { wechat_at(text, i) };
        if found.is_some() {
            return found;
        }
        i += text[i..].chars().next().map_or(1, char::len_utf8);
    }
    None
}

/// 把所有敏感片段替换为 [`REDACTED`]（微信号样式只替换 ID 本身，保留「微信」之类的上下文）。
pub fn mask_text(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let found = if bytes[i].is_ascii() { ascii_detector_at(text, bytes, i) } else { wechat_at(text, i) };
        match found {
            Some(found) => {
                out.push_str(&text[pos..found.start]);
                out.push_str(REDACTED);
                pos = found.end;
                i = found.end;
            }
            None => i += text[i..].chars().next().map_or(1, char::len_utf8),
        }
    }
    out.push_str(&text[pos..]);
    out
}

/// ASCII 位置上的检测：按字符类别分派，避免每个位置跑全部规则。
fn ascii_detector_at(text: &str, bytes: &[u8], i: usize) -> Option<Sensitive> {
    match bytes[i] {
        b'[' => markdown_link_at(bytes, i),
        b'+' if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) => phone_at(bytes, i),
        b'0'..=b'9' => phone_at(bytes, i).or_else(|| email_at(bytes, i)).or_else(|| domain_at(bytes, i)),
        b'a'..=b'z' | b'A'..=b'Z' if is_word_start(bytes, i) => {
            scheme_at(bytes, i).or_else(|| email_at(bytes, i)).or_else(|| domain_at(bytes, i)).or_else(|| wechat_at(text, i))
        }
        b'.' | b'_' | b'%' | b'-' => email_at(bytes, i),
        _ => None,
    }
}

/// 词首：前一个字节不是 ASCII 字母数字 / `-` / `.` / `_`。
fn is_word_start(bytes: &[u8], i: usize) -> bool {
    i == 0 || !matches!(bytes[i - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_')
}

fn starts_ignore_case(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// URL 结束位置：ASCII 字母数字与 URL 字符；去掉结尾标点（含半角右括号）。
fn url_end(bytes: &[u8], start: usize) -> usize {
    let mut end = start;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || URL_CHARS.contains(&bytes[end])) {
        end += 1;
    }
    while end > start && matches!(bytes[end - 1], b'.' | b',' | b')' | b';' | b':' | b'!' | b'?' | b'\'' | b'"') {
        end -= 1;
    }
    end
}

/// `http://` / `https://` / `ftp://` / `www.`（后须至少一个字符）。
fn scheme_at(bytes: &[u8], i: usize) -> Option<Sensitive> {
    for scheme in SCHEMES {
        if starts_ignore_case(&bytes[i..], scheme.as_bytes()) {
            let end = url_end(bytes, i);
            return (end > i + scheme.len()).then_some(Sensitive { start: i, end, kind: SensitiveKind::Url });
        }
    }
    const WWW: &[u8] = b"www.";
    if starts_ignore_case(&bytes[i..], WWW) {
        let end = url_end(bytes, i);
        return (end > i + WWW.len()).then_some(Sensitive { start: i, end, kind: SensitiveKind::Url });
    }
    None
}

/// `[文字](地址)`：整个跨度都替换。
fn markdown_link_at(bytes: &[u8], i: usize) -> Option<Sensitive> {
    let mut j = i + 1;
    while j + 1 < bytes.len() {
        if bytes[j] == b']' && bytes[j + 1] == b'(' {
            let close = bytes[j + 2..].iter().position(|&b| b == b')')? + j + 2;
            let start = if i > 0 && bytes[i - 1] == b'!' { i - 1 } else { i };
            return Some(Sensitive { start, end: close + 1, kind: SensitiveKind::Link });
        }
        if matches!(bytes[j], b'[' | b')') {
            return None;
        }
        j += 1;
    }
    None
}

/// 邮箱：`本地部分@域名.顶级域`。
fn email_at(bytes: &[u8], i: usize) -> Option<Sensitive> {
    if i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || LOCAL_CHARS.contains(&bytes[i - 1])) {
        return None;
    }
    let mut j = i;
    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || LOCAL_CHARS.contains(&bytes[j])) {
        j += 1;
    }
    if j == i || bytes.get(j) != Some(&b'@') {
        return None;
    }
    let domain_end = domain_end(bytes, j + 1)?;
    Some(Sensitive { start: i, end: domain_end, kind: SensitiveKind::Email })
}

/// 裸域名：`标签(.标签)*.顶级域`，可带端口 / 路径；必须从词首开始。
fn domain_at(bytes: &[u8], i: usize) -> Option<Sensitive> {
    if !is_word_start(bytes, i) {
        return None;
    }
    let end = domain_end(bytes, i)?;
    // 后面若紧跟端口 / 路径 / 查询，一并当成 URL 跨度
    let end = if matches!(bytes.get(end), Some(b'/') | Some(b':') | Some(b'?') | Some(b'#')) { url_end(bytes, i) } else { end };
    Some(Sensitive { start: i, end, kind: SensitiveKind::Domain })
}

/// 从 `start` 解析域名，返回结束位置；顶级域须在允许列表里。
fn domain_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut last_label;
    let mut j = start;
    loop {
        let label_start = j;
        while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-') {
            j += 1;
        }
        if j == label_start || bytes[label_start] == b'-' || bytes[j - 1] == b'-' {
            return None;
        }
        last_label = &bytes[label_start..j];
        match bytes.get(j) {
            Some(b'.') => j += 1,
            _ => break,
        }
    }
    if !last_label.iter().all(u8::is_ascii_alphabetic) {
        return None;
    }
    let tld = String::from_utf8_lossy(last_label).to_ascii_lowercase();
    TLDS.binary_search(&tld.as_str()).ok()?;
    Some(j)
}

/// 手机号样式的数字：≥7 位数字，允许单个空格 / 短横线分隔；可带前导 `+`。
fn phone_at(bytes: &[u8], i: usize) -> Option<Sensitive> {
    let mut j = if bytes[i] == b'+' { i + 1 } else { i };
    let mut digits = 0usize;
    let mut end = j;
    while j < bytes.len() {
        if bytes[j].is_ascii_digit() {
            digits += 1;
            end = j + 1;
            j += 1;
        } else if matches!(bytes[j], b' ' | b'-') && bytes.get(j + 1).is_some_and(u8::is_ascii_digit) && digits > 0 {
            j += 1;
        } else {
            break;
        }
    }
    (digits >= 7).then_some(Sensitive { start: i, end, kind: SensitiveKind::Phone })
}

/// 微信号样式：关键字 + ≤6 个非 ASCII 字母数字的间隔 + 字母开头的 6–20 位 ID；只替换 ID 本身。
fn wechat_at(text: &str, i: usize) -> Option<Sensitive> {
    let bytes = text.as_bytes();
    for keyword in WECHAT_KEYWORDS {
        let kw = keyword.as_bytes();
        let matched = if kw.is_ascii() {
            if !is_word_start(bytes, i) {
                continue;
            }
            starts_ignore_case(&bytes[i..], kw)
        } else {
            bytes[i..].starts_with(kw)
        };
        if !matched {
            continue;
        }
        let after = i + kw.len();
        let mut gap = 0usize;
        let mut id_start = None;
        for (offset, ch) in text[after..].char_indices() {
            if ch.is_ascii_alphanumeric() {
                id_start = Some(after + offset);
                break;
            }
            gap += 1;
            if gap > WECHAT_GAP_CHARS {
                break;
            }
        }
        let Some(id_start) = id_start else { continue };
        if !bytes[id_start].is_ascii_alphabetic() {
            continue;
        }
        let mut end = id_start + 1;
        while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || ID_CHARS.contains(&bytes[end])) {
            end += 1;
        }
        let len = end - id_start;
        if (WECHAT_ID_MIN..=WECHAT_ID_MAX).contains(&len) {
            return Some(Sensitive { start: id_start, end, kind: SensitiveKind::Wechat });
        }
    }
    None
}

/// 历史消息条目里的纯文本（BOSS 两种形态：顶层 `text` 或 `body.text`）。
pub fn message_text(item: &Value) -> Option<&str> {
    item["text"].as_str().or_else(|| item["body"]["text"].as_str()).filter(|t| !t.is_empty())
}

/// 是否交换卡片：只认显式标记（✱ 未经真实历史验证），不靠正则猜微信号。
pub fn is_exchange_card(item: &Value) -> bool {
    [Some(item), item.get("body")].into_iter().flatten().any(|container| {
        EXCHANGE_MARKERS.iter().any(|marker| {
            container.get(*marker).is_some_and(|v| match v {
                Value::Null => false,
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_i64() != Some(0),
                Value::String(s) => !s.is_empty(),
                _ => true,
            })
        })
    })
}

/// 一条历史消息入库 / 外发前的内容：交换卡片 → 占位符；无文本的非卡片消息 → `[非文本消息]`；文本 → 脱敏。
pub fn mask_message(item: &Value) -> Option<String> {
    if !item.is_object() {
        return None;
    }
    if is_exchange_card(item) {
        return Some(EXCHANGE_CARD_PLACEHOLDER.to_owned());
    }
    Some(match message_text(item) {
        Some(text) => mask_text(text),
        None => NON_TEXT_PLACEHOLDER.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn mask_text_redacts_contacts_urls_and_long_digit_runs() {
        // ARCH §14.2 `zhipin::mask` 用例
        assert_eq!(mask_text("手机 13800138000 请联系"), "手机 [redacted] 请联系");
        assert_eq!(mask_text("电话 138 0013 8000，或者 021-12345678"), "电话 [redacted]，或者 [redacted]");
        assert_eq!(mask_text("邮箱 zhangsan@example.com"), "邮箱 [redacted]");
        assert_eq!(mask_text("看 https://example.com/path?a=1&b=2 这个"), "看 [redacted] 这个");
        assert_eq!(mask_text("见 www.example.com/x 页面"), "见 [redacted] 页面");
        assert_eq!(mask_text("github.com/someone/ repo"), "[redacted] repo");
        assert_eq!(mask_text("详情 [点这里](https://x.io/a)"), "详情 [redacted]");
        assert_eq!(mask_text("编号 2023120112345 请查收"), "编号 [redacted] 请查收");
        assert_eq!(mask_text("微信：abc_123 请加"), "微信：[redacted] 请加");
        assert_eq!(mask_text("vx abc12345"), "vx [redacted]");
        assert_eq!(mask_text("可以加我微信哦"), "可以加我微信哦", "关键字后面没有 ID 样式就不动");
        assert_eq!(mask_text("手机 13800138000，微信 abc_123，邮箱 a@b.com"), "手机 [redacted]，微信 [redacted]，邮箱 [redacted]", "多处同时脱敏");
        // 不误伤：版本号、短数字、常见技术词、中文标点后的普通句子
        assert_eq!(mask_text("Node.js / Vue3 / React 18.2.0，3 年经验"), "Node.js / Vue3 / React 18.2.0，3 年经验");
        assert_eq!(mask_text("期望 25k，坐标上海"), "期望 25k，坐标上海");
        assert_eq!(mask_text(""), "");
    }

    #[test]
    fn validate_outgoing_rejects_links_contacts_and_multiline() {
        // ARCH §14.2:2549 用例 + AC-10-2
        assert_eq!(validate_outgoing("  您好，这个岗位支持远程吗？  ").unwrap(), "您好，这个岗位支持远程吗？");
        for (text, expected) in [
            ("看 https://example.com", SensitiveKind::Url),
            ("见 www.example.com", SensitiveKind::Url),
            ("[点这里](https://x.io)", SensitiveKind::Link),
            ("github.com/someone", SensitiveKind::Domain),
            ("zhangsan@example.com", SensitiveKind::Email),
            ("我电话 13800138000", SensitiveKind::Phone),
            ("微信 abc_123", SensitiveKind::Wechat),
            ("VX: abc12345", SensitiveKind::Wechat),
        ] {
            assert_eq!(validate_outgoing(text), Err(OutgoingError::Sensitive(expected)), "{text}");
        }
        assert_eq!(validate_outgoing("   "), Err(OutgoingError::Empty));
        assert_eq!(validate_outgoing("第一行\n第二行"), Err(OutgoingError::Multiline));
        assert_eq!(validate_outgoing("带\t制表"), Err(OutgoingError::Control));
        assert_eq!(validate_outgoing("带\u{2028}分隔"), Err(OutgoingError::Control));
        assert_eq!(validate_outgoing(&"字".repeat(MAX_MESSAGE_CHARS + 1)), Err(OutgoingError::TooLong));
        assert_eq!(validate_outgoing(&"字".repeat(MAX_MESSAGE_CHARS)).unwrap().chars().count(), MAX_MESSAGE_CHARS);
        assert_eq!(OutgoingError::Sensitive(SensitiveKind::Url).to_string(), "消息不能包含URL");
    }

    #[test]
    fn messages_are_masked_by_type_before_storage() {
        assert_eq!(mask_message(&json!({"text": "我的微信 abc_123"})).as_deref(), Some("我的微信 [redacted]"));
        assert_eq!(mask_message(&json!({"body": {"text": "电话 13800138000"}})).as_deref(), Some("电话 [redacted]"));
        assert_eq!(mask_message(&json!({"type": 5, "exchangeCard": {"wechat": "secret-id"}})).as_deref(), Some("[交换微信卡片]"));
        assert_eq!(mask_message(&json!({"body": {"wechatExchange": true}, "text": "微信号 secret-id"})).as_deref(), Some("[交换微信卡片]"));
        assert_eq!(mask_message(&json!({"type": 2, "body": {"image": "x.jpg"}})).as_deref(), Some("[非文本消息]"));
        assert_eq!(mask_message(&json!("not an object")), None);
        assert!(!is_exchange_card(&json!({"exchangeCard": null, "text": "hi"})), "标记为 null 不算卡片");
    }

    #[test]
    fn detectors_report_the_first_match_with_byte_spans() {
        assert!(TLDS.windows(2).all(|w| w[0] < w[1]), "顶级域列表必须有序（二分查找）");
        let text = "联系 13800138000 或 https://x.io";
        let found = find_sensitive(text).unwrap();
        assert_eq!((found.kind, &text[found.start..found.end]), (SensitiveKind::Phone, "13800138000"));
        let found = find_sensitive("详情 [点这里](https://x.io/a)").unwrap();
        assert_eq!(text_of("详情 [点这里](https://x.io/a)", found), "[点这里](https://x.io/a)");
        assert_eq!(find_sensitive("Node.js"), None);
        assert_eq!(find_sensitive("vx abc12345").map(|f| f.kind), Some(SensitiveKind::Wechat));
    }

    fn text_of(text: &str, found: Sensitive) -> &str {
        &text[found.start..found.end]
    }
}
