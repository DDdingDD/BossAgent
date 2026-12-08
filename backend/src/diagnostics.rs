//! 诊断包（M6，PRD F-09-05；ARCH §12.2、§11.5）：白名单收集状态快照与日志，逐行打码后打成仅存储的 ZIP。
//!
//! 只打包 [`build`] 里列出的文件：绝不打包 `agent/pi/models.json`、`auth.json`、数据库、简历 / 定制简历 / 面试文件与
//! Pi 会话文件。快照与日志逐行经 [`scrub_line`]：JSON 走 `audit::sanitize`，文本再打码 `Bearer` 取值与敏感键名后的
//! `=` / `:` 取值。运行时令牌 / Cookie / API Key / 消息明文本就不该出现在日志里，打码是第二道保险。

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{json, Value};
use time::OffsetDateTime;

use crate::audit::SENSITIVE;
use crate::error::AppError;
use crate::zip_store::ZipWriter;

/// 设置快照里剔除的键：外部 MCP 令牌哈希与账号绑定。
const EXCLUDED_SETTINGS: &[&str] = &["mcp.external_token_hash", "boss.account_id"];
/// 单个应用日志 / 审计日志 / ChromeDriver 日志收录的尾部上限。
const MAX_LOG_BYTES: u64 = 1024 * 1024;
/// 单个任务日志收录的尾部上限。
const MAX_TASK_LOG_BYTES: u64 = 256 * 1024;
/// 收录的任务日志个数上限（按修改时间取最新，其余只在 manifest 里计数）。
const MAX_TASK_LOGS: usize = 50;
const TRUNCATED_MARK: &str = "[... earlier content truncated ...]";

/// 组包输入：由调用方（REST）取齐的快照；`build` 自身只读 `home` 下的日志文件。
pub struct Inputs {
    pub app_version: String,
    pub created_at: String,
    /// 全部条目的修改时间。
    pub modified: OffsetDateTime,
    pub health: Value,
    pub env: Value,
    /// 全部设置；[`EXCLUDED_SETTINGS`] 在这里剔除，调用方无需预先处理。
    pub settings: Value,
    pub projects: Vec<ProjectInput>,
    /// 审计尾部（旧 → 新），每行一个 JSON 对象。
    pub audit_tail: Vec<Value>,
}

pub struct ProjectInput {
    pub id: i64,
    pub name: String,
    pub workspace_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    /// 包内路径（相对 `BOSSAGENT_HOME`，`/` 分隔）。
    pub name: String,
    pub bytes: usize,
    /// 只收录了尾部（超过上限）。
    pub truncated: bool,
}

pub struct Bundle {
    pub bytes: Vec<u8>,
    /// `manifest.json` 之外的条目。
    pub files: Vec<FileEntry>,
    /// 超出个数上限而未收录的任务日志数。
    pub omitted_task_logs: usize,
}

/// 生成诊断包字节。
pub fn build(home: &Path, inputs: &Inputs) -> Result<Bundle, AppError> {
    let projects: Vec<Value> = inputs
        .projects
        .iter()
        .map(|p| json!({ "id": p.id, "name": p.name, "workspace_dir": p.workspace_dir }))
        .collect();
    let mut settings = inputs.settings.clone();
    if let Some(map) = settings.as_object_mut() {
        for key in EXCLUDED_SETTINGS {
            map.remove(*key);
        }
    }
    let mut audit = String::new();
    for row in &inputs.audit_tail {
        audit.push_str(&sanitize_sensitive(row).to_string());
        audit.push('\n');
    }

    // 每个快照都再过一遍 sanitize：即使调用方日后往里加了带敏感键名的字段也不会漏出去
    let mut files: Vec<(String, Vec<u8>)> = vec![
        ("health.json".into(), pretty(&sanitize_sensitive(&inputs.health))?),
        ("env.json".into(), pretty(&sanitize_sensitive(&inputs.env))?),
        ("settings.json".into(), pretty(&sanitize_sensitive(&settings))?),
        ("projects.json".into(), pretty(&sanitize_sensitive(&json!(projects)))?),
        ("audit-tail.jsonl".into(), audit.into_bytes()),
    ];
    let mut entries: Vec<FileEntry> = files.iter().map(|(name, data)| FileEntry { name: name.clone(), bytes: data.len(), truncated: false }).collect();

    // 应用日志 `logs/app.*.log`（文件名即日期）→ 审计日志 → ChromeDriver 日志
    let mut app_logs = list_matching(&home.join("logs"), |name| name.starts_with("app.") && name.ends_with(".log"));
    app_logs.sort();
    for path in app_logs {
        push_log(home, path, MAX_LOG_BYTES, &mut files, &mut entries)?;
    }
    for name in ["agent-audit.log", "chromedriver.log"] {
        let path = home.join("logs").join(name);
        if path.is_file() {
            push_log(home, path, MAX_LOG_BYTES, &mut files, &mut entries)?;
        }
    }
    // 任务日志：各方向工作区 `logs/tasks/*.log`，按修改时间取最新
    let mut task_logs = Vec::new();
    for project in &inputs.projects {
        task_logs.extend(list_matching(&home.join(&project.workspace_dir).join("logs").join("tasks"), |name| name.ends_with(".log")));
    }
    task_logs.sort_by_key(|path| modified_time(path));
    let omitted_task_logs = task_logs.len().saturating_sub(MAX_TASK_LOGS);
    for path in task_logs.into_iter().skip(omitted_task_logs) {
        push_log(home, path, MAX_TASK_LOG_BYTES, &mut files, &mut entries)?;
    }

    let manifest = json!({
        "app": "bossagent",
        "version": inputs.app_version,
        "created_at": inputs.created_at,
        "files": entries.iter().map(|e| json!({ "name": e.name, "bytes": e.bytes, "truncated": e.truncated })).collect::<Vec<_>>(),
        "omitted_task_logs": omitted_task_logs,
        "note": "Whitelisted files only; every log line is scrubbed. Never included: API keys, auth.json, cookies, the database, resume / tailored-resume / interview files, Pi sessions.",
    });
    let mut writer = ZipWriter::new(inputs.modified);
    writer.add("manifest.json", &pretty(&manifest)?)?;
    for (name, data) in &files {
        writer.add(name, data)?;
    }
    Ok(Bundle { bytes: writer.finish(), files: entries, omitted_task_logs })
}

fn pretty(value: &Value) -> Result<Vec<u8>, AppError> {
    serde_json::to_vec_pretty(value).map_err(|e| AppError::internal(format!("序列化诊断快照失败：{e}")))
}

/// 目录下文件名满足 `pred` 的普通文件（目录不存在 → 空）；不递归。
fn list_matching(dir: &Path, pred: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let Ok(read) = fs::read_dir(dir) else { return Vec::new() };
    read.flatten()
        .filter(|entry| entry.file_type().map(|t| t.is_file()).unwrap_or(false))
        .map(|entry| entry.path())
        .filter(|path| path.file_name().and_then(|n| n.to_str()).is_some_and(&pred))
        .collect()
}

fn modified_time(path: &Path) -> SystemTime {
    fs::metadata(path).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH)
}

/// 读取并打码一个日志文件，加入包内；包内路径相对 `home`（`/` 分隔）。
fn push_log(home: &Path, path: PathBuf, max_bytes: u64, files: &mut Vec<(String, Vec<u8>)>, entries: &mut Vec<FileEntry>) -> Result<(), AppError> {
    let name = path
        .strip_prefix(home)
        .map_err(|_| AppError::internal("日志不在 BOSSAGENT_HOME 内"))?
        .to_string_lossy()
        .replace('\\', "/");
    let log = read_log(&path, max_bytes)?;
    entries.push(FileEntry { name: name.clone(), bytes: log.data.len(), truncated: log.truncated });
    files.push((name, log.data));
    Ok(())
}

struct LogText {
    data: Vec<u8>,
    truncated: bool,
}

/// 读取文件尾部（最多 `max_bytes`，截断时丢弃不完整的首行），逐行打码。
fn read_log(path: &Path, max_bytes: u64) -> Result<LogText, AppError> {
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(max_bytes);
    file.seek(SeekFrom::Start(start))?;
    let mut raw = Vec::with_capacity(usize::try_from(len - start).unwrap_or(0));
    file.read_to_end(&mut raw)?;
    let truncated = start > 0;
    if truncated {
        match raw.iter().position(|&b| b == b'\n') {
            Some(pos) => {
                raw.drain(..=pos);
            }
            None => raw.clear(),
        }
    }
    let mut out = String::new();
    if truncated {
        out.push_str(TRUNCATED_MARK);
        out.push('\n');
    }
    let mut scrubber = LogScrubber::default();
    for line in String::from_utf8_lossy(&raw).lines() {
        out.push_str(&scrubber.scrub_line(line));
        out.push('\n');
    }
    Ok(LogText { data: out.into_bytes(), truncated })
}

fn normalized_key(text: &str) -> String {
    text.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase()
}

fn is_sensitive(text: &str) -> bool {
    let key = normalized_key(text);
    SENSITIVE.iter().any(|s| key.contains(s))
}

/// 比审计的按键名打码多一层事件上下文：`type=cookies` 的秘密通常位于通用 `items[].value`。
fn sanitize_sensitive(value: &Value) -> Value {
    sanitize_nested(value, false)
}

fn sanitize_nested(value: &Value, sensitive_context: bool) -> Value {
    match value {
        Value::Object(map) => {
            let sensitive_context = sensitive_context || map.get("type").and_then(Value::as_str).is_some_and(is_sensitive);
            Value::Object(
                map.iter()
                    .map(|(key, value)| {
                        let generic_secret = sensitive_context && normalized_key(key) == "value";
                        if (is_sensitive(key) || generic_secret) && !(value.is_boolean() || value.is_null()) {
                            (key.clone(), Value::String("***".into()))
                        } else {
                            (key.clone(), sanitize_nested(value, sensitive_context))
                        }
                    })
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(|item| sanitize_nested(item, sensitive_context)).collect()),
        other => other.clone(),
    }
}

/// 日志行打码：能解析为 JSON 对象 / 数组的行按敏感键与敏感事件上下文脱敏，再对文本打码
/// `Bearer <取值>` 与敏感键名（API Key / token / Cookie / password / secret / authorization）后的 `=` / `:` 取值。
pub fn scrub_line(line: &str) -> String {
    let masked = match serde_json::from_str::<Value>(line.trim()) {
        Ok(v @ (Value::Object(_) | Value::Array(_))) => sanitize_sensitive(&v).to_string(),
        _ => line.to_owned(),
    };
    mask_text(&masked)
}

/// 文件级打码状态：处理 pretty JSON 中敏感键和值分居两行的情况。
#[derive(Default)]
struct LogScrubber {
    split_value: Option<bool>,
}

impl LogScrubber {
    fn scrub_line(&mut self, line: &str) -> String {
        if let Some(to_eol) = self.split_value.take() {
            if line.trim().is_empty() {
                self.split_value = Some(to_eol);
                return line.to_owned();
            }
            return mask_standalone_value(line, to_eol);
        }
        let masked = scrub_line(line);
        self.split_value = split_sensitive_key(&masked).map(|key| {
            let key = normalized_key(key);
            key.contains("cookie") || key.contains("authorization")
        });
        masked
    }
}

/// 敏感键后只有 `=` / `:`，其值在下一行。返回键名供调用方决定无引号值是否遮蔽到行尾。
fn split_sensitive_key(line: &str) -> Option<&str> {
    let before_separator = line.trim_end().strip_suffix([':', '='])?.trim_end();
    let before_key = before_separator.strip_suffix(['"', '\'']).unwrap_or(before_separator);
    let bytes = before_key.as_bytes();
    let mut start = bytes.len();
    while start > 0 && is_word_byte(bytes[start - 1]) {
        start -= 1;
    }
    let key = &before_key[start..];
    (!key.is_empty() && is_sensitive(key)).then_some(key)
}

/// 单独一行的敏感值只保留缩进、引号和尾部分隔符；对象 / 数组等复杂值整体遮蔽。
fn mask_standalone_value(line: &str, to_eol: bool) -> String {
    let bytes = line.as_bytes();
    let value = skip_ws(bytes, 0);
    let quote = bytes.get(value).copied().filter(|b| *b == b'"' || *b == b'\'');
    let body = if quote.is_some() { value + 1 } else { value };
    let end = value_end(bytes, body, quote, to_eol && quote.is_none());
    if end == body || is_json_literal(bytes, body, end) {
        return line.to_owned();
    }
    format!("{}***{}", &line[..body], &line[end..])
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.'
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}

/// `i` 处是否为认证方案名 `Bearer`（大小写不敏感，后须跟空白）。
fn is_bearer_scheme(bytes: &[u8], i: usize) -> bool {
    bytes.get(i..i + 6).is_some_and(|head| head.eq_ignore_ascii_case(b"Bearer")) && bytes.get(i + 6).is_some_and(u8::is_ascii_whitespace)
}

/// 未加引号的取值是否为 JSON 字面量 `true` / `false` / `null`（不含信息，不打码，JSON 结构得以保留）。
fn is_json_literal(bytes: &[u8], start: usize, end: usize) -> bool {
    matches!(&bytes[start..end], b"true" | b"false" | b"null")
}

/// 取值结束位置：到行尾（`to_eol`）、与 `quote` 相同的闭引号，或首个分隔符。
fn value_end(bytes: &[u8], mut i: usize, quote: Option<u8>, to_eol: bool) -> usize {
    if to_eol {
        return bytes.len();
    }
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                if quote.is_none() {
                    return i;
                }
                if Some(bytes[i]) == quote {
                    return i;
                }
                i += 1;
            }
            b' ' | b'\t' | b',' | b'}' | b']' | b';' | b')' | b'&' | b'>' if quote.is_none() => return i,
            _ => i += 1,
        }
    }
    i
}

fn mask_text(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        // `Bearer <取值>`（保留方案名后的空白）
        if is_bearer_scheme(bytes, i) {
            let value = skip_ws(bytes, i + 6);
            out.push_str(&text[i..value]);
            let end = value_end(bytes, value, None, false);
            if end > value {
                out.push_str("***");
            }
            i = end;
            continue;
        }
        if !is_word_byte(bytes[i]) {
            let ch = text[i..].chars().next().unwrap_or('\u{fffd}');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        // 标识符：含敏感片段且后面（可隔空白与闭引号）紧跟 `=` / `:` 时打码其取值
        let start = i;
        while i < bytes.len() && is_word_byte(bytes[i]) {
            i += 1;
        }
        let word = &text[start..i];
        let key: String = word.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
        if SENSITIVE.iter().any(|s| key.contains(s)) {
            let mut after = skip_ws(bytes, i);
            if matches!(bytes.get(after), Some(b'"') | Some(b'\'')) {
                after = skip_ws(bytes, after + 1);
            }
            if matches!(bytes.get(after), Some(b'=') | Some(b':')) {
                let value = skip_ws(bytes, after + 1);
                let quote = bytes.get(value).copied().filter(|b| *b == b'"' || *b == b'\'');
                // Cookie / authorization 头的取值没有可靠分隔符，到行尾；带引号的取值以闭引号为界
                let to_eol = quote.is_none() && (key.contains("cookie") || key.contains("authorization"));
                // `Authorization: Bearer xxx · …`：取值以方案名开头时只交给上面的 Bearer 规则打码令牌，保留行内其余内容
                if is_bearer_scheme(bytes, value) {
                    out.push_str(&text[start..after + 1]);
                    i = after + 1;
                    continue;
                }
                let body = if quote.is_some() { value + 1 } else { value };
                let end = value_end(bytes, body, quote, to_eol);
                out.push_str(&text[start..body]);
                if end > body && !is_json_literal(bytes, body, end) {
                    out.push_str("***");
                } else {
                    out.push_str(&text[body..end]);
                }
                if quote.is_some() && bytes.get(end).copied() == quote {
                    out.push(quote.map(char::from).unwrap_or('"'));
                    i = end + 1;
                } else {
                    i = end;
                }
                continue;
            }
        }
        out.push_str(word);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn modified() -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_765_100_000).unwrap()
    }

    fn inputs() -> Inputs {
        Inputs {
            app_version: "0.1.0".into(),
            created_at: "2026-12-07T10:00:00+08:00".into(),
            modified: modified(),
            health: json!({ "db": "ok", "apiKey": "sk-should-not-appear" }),
            env: json!({ "node": "v24" }),
            settings: json!({ "ui.theme": "system", "mcp.external_token_hash": "SECRET-HASH", "boss.account_id": "SECRET-ACCOUNT", "throttle.min_interval_s": 60 }),
            projects: vec![ProjectInput { id: 1, name: "后端".into(), workspace_dir: "projects/p_1".into() }],
            audit_tail: vec![json!({ "action": "pi.prompt", "result": "ok", "detail": { "token": "SECRET-T" } })],
        }
    }

    #[test]
    fn scrub_line_masks_json_keys_bearer_and_keyed_values() {
        assert_eq!(scrub_line(r#"{"apiKey":"sk-123","msg":"started","api_key_set":true}"#), r#"{"apiKey":"***","api_key_set":true,"msg":"started"}"#);
        assert_eq!(scrub_line(r#"  [1, {"cookie": "a=b"}]"#), r#"[1,{"cookie":"***"}]"#);
        // Bearer（大小写不敏感）
        assert_eq!(scrub_line("Authorization=Bearer abc.def -> 200"), "Authorization=Bearer *** -> 200");
        assert_eq!(scrub_line("bearer xyz"), "bearer ***");
        // 键 = 取值 / 键: 取值 / 文本行里内嵌的 JSON / 单引号取值
        assert_eq!(scrub_line("spawn env BOSSAGENT_RUNTIME_TOKEN=t0k BOSSAGENT_AGENT_TOKEN=a1b2 other=1"), "spawn env BOSSAGENT_RUNTIME_TOKEN=*** BOSSAGENT_AGENT_TOKEN=*** other=1");
        assert_eq!(scrub_line("x-bossagent-token: 1234abcd, next=ok"), "x-bossagent-token: ***, next=ok");
        assert_eq!(scrub_line(r#"body={"apiKey":"sk-123","n":1}"#), r#"body={"apiKey":"***","n":1}"#);
        assert_eq!(scrub_line("password = 'p@ss w0rd' user=u"), "password = '***' user=u");
        assert_eq!(scrub_line("body={'apiKey':'sk-single','n':1}"), "body={'apiKey':'***','n':1}");
        // cookies 事件的秘密在通用 items[].value；普通 value 不受影响
        let cookies = scrub_line(r#"{"type":"cookies","items":[{"name":"wt2","value":"COOKIE-SECRET"}],"value":"outer"}"#);
        assert!(!cookies.contains("COOKIE-SECRET"), "{cookies}");
        assert!(cookies.contains(r#""value":"***""#), "{cookies}");
        assert_eq!(scrub_line(r#"{"type":"progress","value":"ordinary"}"#), r#"{"type":"progress","value":"ordinary"}"#);
        // Cookie / authorization 头：取值到行尾
        assert_eq!(scrub_line("Cookie: wp_pt=abc; tfstk=xyz"), "Cookie: ***");
        assert_eq!(scrub_line("Set-Cookie: a=1; Path=/; HttpOnly"), "Set-Cookie: ***");
        assert_eq!(scrub_line("Authorization: Basic dXNlcjpwYXNz next=1"), "Authorization: ***");
        // 不是敏感键的取值不动；敏感词后无 = / : 不动；`Bearer:` 不是方案名
        assert_eq!(scrub_line("task_id=12 port=9333 token registered for project 1"), "task_id=12 port=9333 token registered for project 1");
        assert_eq!(scrub_line("Bearer: not-a-scheme"), "Bearer: not-a-scheme");
        assert_eq!(scrub_line("tokensemaphore=abc"), "tokensemaphore=***");
        assert_eq!(scrub_line("plain line without secrets"), "plain line without secrets");
        assert_eq!(scrub_line(""), "");
        assert_eq!(scrub_line("authorization bearer"), "authorization bearer");
    }

    #[test]
    fn scrub_log_masks_sensitive_values_on_the_following_line() {
        let input = concat!(
            "{\n",
            "  \"apiKey\":\n",
            "  \"SPLIT-DOUBLE-SECRET\",\n",
            "  'password':\n",
            "  'SPLIT-SINGLE-SECRET',\n",
            "  \"value\": \"ordinary\"\n",
            "}\n",
            "plain line\n",
        );
        let mut scrubber = LogScrubber::default();
        let output = input.lines().map(|line| scrubber.scrub_line(line)).collect::<Vec<_>>().join("\n");
        assert!(!output.contains("SPLIT-DOUBLE-SECRET"), "{output}");
        assert!(!output.contains("SPLIT-SINGLE-SECRET"), "{output}");
        assert!(output.contains("\"***\","), "{output}");
        assert!(output.contains("'***',"), "{output}");
        assert!(output.contains("\"value\": \"ordinary\""), "{output}");
        assert!(output.ends_with("plain line"), "{output}");
    }

    #[test]
    fn build_whitelists_files_scrubs_logs_and_excludes_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let write = |rel: &str, content: &str| {
            let path = home.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        };
        write("logs/app.2026-12-06.log", "day1 line\n");
        write(
            "logs/app.2026-12-07.log",
            concat!(
                "{\"apiKey\":\"sk-123\"}\n",
                "Bearer abc\n",
                "{\"type\":\"cookies\",\"items\":[{\"name\":\"wt2\",\"value\":\"SYNTHETIC-COOKIE-SECRET\"}]}\n",
                "{\n\"password\":\n\"SYNTHETIC-SPLIT-SECRET\",\n\"value\":\"ordinary\"\n}\n",
                "body={'apiKey':'SYNTHETIC-SINGLE-SECRET'}\n",
                "plain\n",
            ),
        );
        write("logs/app.2026-12-07.log.1", "NOT-COLLECTED-1\n");
        write("logs/agent-audit.log", "{\"action\":\"pi.prompt\",\"detail\":{\"token\":\"t\"}}\n");
        write("logs/chromedriver.log", "chromedriver started\n");
        write("logs/other.log", "NOT-COLLECTED-2\n");
        write("projects/p_1/logs/tasks/1.log", "task token=secret1\n");
        write("projects/p_1/logs/tasks/2.log", "task 2\n");
        write("projects/p_1/logs/other.log", "NOT-COLLECTED-3\n");
        write("projects/p_9/logs/tasks/3.log", "NOT-COLLECTED-4\n");
        // 白名单之外：绝不进包
        write("agent/pi/models.json", "SECRET-MODELS-CONTENT");
        write("agent/pi/auth.json", "SECRET-AUTH-CONTENT");
        write("projects/p_1/resume/sample.pdf", "RESUME-CONTENT");
        write("projects/p_1/tailored/1.md", "TAILORED-CONTENT");
        write("projects/p_1/interviews/1.md", "INTERVIEW-CONTENT");
        write("agent/pi/sessions/p_1/s.jsonl", "SESSION-CONTENT");

        let bundle = build(home, &inputs()).unwrap();
        let names: Vec<&str> = bundle.files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, [
            "health.json", "env.json", "settings.json", "projects.json", "audit-tail.jsonl",
            "logs/app.2026-12-06.log", "logs/app.2026-12-07.log", "logs/agent-audit.log", "logs/chromedriver.log",
            "projects/p_1/logs/tasks/1.log", "projects/p_1/logs/tasks/2.log",
        ]);
        assert_eq!(bundle.omitted_task_logs, 0);
        assert!(bundle.files.iter().all(|f| !f.truncated));

        let text = String::from_utf8_lossy(&bundle.bytes).into_owned();
        for secret in [
            "sk-123", "Bearer abc", "secret1", "sk-should-not-appear", "SECRET-HASH", "SECRET-ACCOUNT", "SECRET-T", "SECRET-MODELS-CONTENT",
            "SYNTHETIC-COOKIE-SECRET", "SYNTHETIC-SPLIT-SECRET", "SYNTHETIC-SINGLE-SECRET",
            "SECRET-AUTH-CONTENT", "RESUME-CONTENT", "TAILORED-CONTENT", "INTERVIEW-CONTENT", "SESSION-CONTENT", "NOT-COLLECTED",
            "mcp.external_token_hash", "boss.account_id",
        ] {
            assert!(!text.contains(secret), "bundle must not contain {secret:?}");
        }
        // 日志与快照被打码（store 格式：内容原样可见）
        assert!(text.contains("task token=***"));
        assert!(text.contains("Bearer ***"));
        assert!(text.contains("{\"apiKey\":\"***\"}"));
        assert!(text.contains(r#""value":"ordinary""#));
        assert!(text.contains("'apiKey':'***'"));
        assert!(text.contains("\"apiKey\": \"***\""));
        assert!(text.contains("\"token\":\"***\""));
        // 设置快照剔除令牌哈希与账号绑定，其余保留；manifest 带版本与计数
        assert!(text.contains("\"ui.theme\": \"system\""));
        assert!(text.contains("\"throttle.min_interval_s\": 60"));
        assert!(text.contains("\"omitted_task_logs\": 0"));
        assert!(text.contains("\"version\": \"0.1.0\""));
        assert!(text.contains("2026-12-07T10:00:00+08:00"));
    }

    #[test]
    fn build_truncates_long_logs_and_caps_task_log_count() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        fs::create_dir_all(home.join("logs")).unwrap();
        fs::write(home.join("logs/chromedriver.log"), format!("first\n{}\n{}", "x".repeat(300), "a".repeat(MAX_LOG_BYTES as usize))).unwrap();
        let tasks = home.join("projects/p_1/logs/tasks");
        fs::create_dir_all(&tasks).unwrap();
        for id in 1..=55 {
            let path = tasks.join(format!("{id}.log"));
            fs::write(&path, format!("task {id}\n")).unwrap();
            // 修改时间严格递增，保证「最新」可判定
            let stamp = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + id * 10);
            fs::File::options().write(true).open(&path).unwrap().set_times(fs::FileTimes::new().set_modified(stamp)).unwrap();
        }

        let bundle = build(home, &inputs()).unwrap();
        assert_eq!(bundle.omitted_task_logs, 5);
        let names: Vec<&str> = bundle.files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names.iter().filter(|n| n.contains("/tasks/")).count(), MAX_TASK_LOGS);
        assert!(!names.contains(&"projects/p_1/logs/tasks/1.log"));
        assert!(names.contains(&"projects/p_1/logs/tasks/6.log"));
        assert!(names.contains(&"projects/p_1/logs/tasks/55.log"));
        let driver = bundle.files.iter().find(|f| f.name == "logs/chromedriver.log").unwrap();
        assert!(driver.truncated);
        // 上限作用于读入的原始字节；打码后只多出截断标记一行
        assert!(driver.bytes <= MAX_LOG_BYTES as usize + TRUNCATED_MARK.len() + 1);
        let text = String::from_utf8_lossy(&bundle.bytes).into_owned();
        assert!(text.contains(TRUNCATED_MARK));
        assert!(!text.contains("first\n"));
        assert!(text.contains("task 55"));
    }
}
