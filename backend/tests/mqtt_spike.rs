//! MQTT 可行性 spike（ADR-011、ARCH §16、M1 计划 D4）。`#[ignore]`：需要真实 BOSS 登录态，手动运行——见
//! `docs/spikes/MQTT-SPIKE.md`。
//!
//! 要回答的三个问题：
//!   A. 只带 `wt2` / `__zp_stoken__` / `bst` 三个 Cookie 的 HTTPS 读（生产请求头 vs 浏览器请求头）能否读到
//!      `getUserInfo` / `get/wt` / 会话列表，还是被风控（code 37 / 跳转安全验证页）；
//!   B. 求职者侧 `wss://ws.zhipin.com/chatws` 的 MQTT CONNECT 能否拿到 CONNACK 0，哪种子协议 / 用户名形态可行，
//!      服务端是否回显 `Sec-WebSocket-Protocol`；
//!   C. 发一条真实消息后 PUBACK 与 `historyMsg` 能否核验（仅在显式设置 `BOSSAGENT_SPIKE_SEND` 时才发）。
//!
//! 传输层已提升为生产代码（ADR-029）：握手 / 帧读写用 `zhipin::ws`，MQTT 与 Protobuf 编解码用 `zhipin::protocol`，
//! 握手形态与 CONNECT / CONNACK / PUBLISH / PUBACK 用 `zhipin::mqtt`——它们的单元测试（含与 BossKit 逐字节一致的
//! 向量、与 tungstenite 服务端的互通）都在生产模块里，这里不再重复。spike 本身只保留 HTTPS 读、逐个形态的报告、
//! 发送后的历史核验，以及不联网的解析 / 输入校验测试。
//!
//! 安全：Cookie 文件必须放在仓库之外，读取后立即删除；报告只打印长度 / 掩码 / 字段名 / 响应码，绝不打印
//! Cookie、token、wt2 的值（回显的子协议若不是字面量 `mqtt` 也只打掩码）。

use std::collections::BTreeMap;
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::time::Instant;

use bossagent_backend::zhipin::cookies::COOKIE_NAMES;
use bossagent_backend::zhipin::http::{
    check_api_code, ensure_crypto_provider, BASE_URL, CONNECT_TIMEOUT, DEFAULT_MAX_BYTES, REQUEST_TIMEOUT, USER_AGENT,
};
use bossagent_backend::zhipin::mask::{MAX_MESSAGE_CHARS, validate_outgoing};
use bossagent_backend::zhipin::mqtt::{MqttClient, MqttCredentials, MqttError, MqttSession, MqttTarget, PublishOutcome, WS_ORIGIN, variants};
use bossagent_backend::zhipin::user::{USER_INFO_PATH, USER_INFO_REFERER};
use bossagent_backend::zhipin::ws::mask_secret;
use reqwest::header;
use serde_json::{json, Value};
use tokio::time::sleep;

/// 真实登录态的 Cookie 文件（JSON 对象）：`wt2` / `__zp_stoken__` / `bst` 必填，其它键原样拼进 Cookie 头。
const COOKIE_FILE_ENV: &str = "BOSSAGENT_SPIKE_COOKIE_FILE";
/// 设置后才会发消息（1..=200 字符）。
const SEND_ENV: &str = "BOSSAGENT_SPIKE_SEND";
/// 目标会话：`encryptJobId`，或会话列表序号（从 1 起）。
const TARGET_ENV: &str = "BOSSAGENT_SPIKE_TO";
const TARGET_INDEX_ENV: &str = "BOSSAGENT_SPIKE_TO_INDEX";

/// BossKit 求职者侧脚本里的 Referer（浏览器请求头形态）。
const BROWSER_REFERER: &str = "https://www.zhipin.com/web/geek/jobs?query=AI%20Agent";
const WT_PATH: &str = "/wapi/zppassport/get/wt";
const FRIEND_LIST_PATH: &str = "/wapi/zprelation/friend/getGeekFriendList.json";
const HISTORY_PATH: &str = "/wapi/zpchat/geek/historyMsg";

fn report(line: impl Display) {
    eprintln!("{line}");
}

/// 仓库根目录（`backend/` 的上一级）。
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

// ---------------------------------------------------------------- HTTPS 读（A 阶段与 C 阶段的历史核验）

#[derive(Clone, Copy, PartialEq, Eq)]
enum HeaderStyle {
    /// 生产 `ZhipinClient` 的请求头：UA + Referer + Accept + Cookie。
    Production,
    /// BossKit 求职者侧脚本模仿浏览器 XHR 的请求头。
    Browser,
}

impl HeaderStyle {
    fn tag(self) -> &'static str {
        match self {
            Self::Production => "A·生产请求头",
            Self::Browser => "A·浏览器请求头",
        }
    }
}

/// 与生产相同的 reqwest 配置（不跟随重定向、10 s / 5 s 超时、无 cookie store）。
fn https_client() -> reqwest::Client {
    ensure_crypto_provider();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .expect("reqwest client")
}

struct HttpReply {
    status: u16,
    /// Location 指向安全验证页（风控）。
    security_check: bool,
    body: Value,
}

/// 有界读取的 HTTPS GET；错误文本固定，不带 URL 与响应片段。
async fn https_get(client: &reqwest::Client, style: HeaderStyle, path_and_query: &str, cookie: &str) -> Result<HttpReply, String> {
    let mut request = client
        .get(format!("{BASE_URL}{path_and_query}"))
        .header(header::USER_AGENT, USER_AGENT)
        .header(header::ACCEPT, "application/json, text/plain, */*")
        .header(header::COOKIE, cookie);
    request = match style {
        HeaderStyle::Production => request.header(header::REFERER, USER_INFO_REFERER),
        HeaderStyle::Browser => request
            .header(header::REFERER, BROWSER_REFERER)
            .header(header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9")
            .header(header::ORIGIN, WS_ORIGIN)
            .header("x-requested-with", "XMLHttpRequest")
            .header("sec-fetch-dest", "empty")
            .header("sec-fetch-mode", "cors")
            .header("sec-fetch-site", "same-origin"),
    };
    let mut response = request.send().await.map_err(|e| {
        let kind = if e.is_timeout() { "timeout" } else if e.is_connect() { "connect" } else { "transport" };
        format!("请求失败（{kind}）")
    })?;
    let status = response.status().as_u16();
    let security_check = response
        .headers()
        .get(header::LOCATION)
        .and_then(|location| location.to_str().ok())
        .is_some_and(|location| location.contains("security-check"));
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "读取响应失败".to_owned())? {
        if bytes.len() + chunk.len() > DEFAULT_MAX_BYTES {
            return Err(format!("响应体超过 {DEFAULT_MAX_BYTES} 字节上限"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok(HttpReply { status, security_check, body })
}

/// 一次 HTTPS 读的结论：`ok` = `check_api_code` 通过；`data` 是整个响应体（含 `zpData`，绝不整体打印）。
struct Step {
    ok: bool,
    data: Value,
}

async fn read_step(client: &reqwest::Client, style: HeaderStyle, label: &str, path_and_query: &str, cookie: &str) -> Step {
    let tag = style.tag();
    let reply = match https_get(client, style, path_and_query, cookie).await {
        Ok(reply) => reply,
        Err(e) => {
            report(format!("SPIKE[{tag}] {label} → {e}"));
            return Step { ok: false, data: Value::Null };
        }
    };
    let keys: Vec<String> = reply.body["zpData"].as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
    let code = match reply.body["code"].as_i64() {
        Some(code) => code.to_string(),
        None => "缺失".to_owned(),
    };
    let redirect = if reply.security_check { "（跳转安全验证页）" } else { "" };
    report(format!("SPIKE[{tag}] {label} → HTTP {}{redirect} · code {code} · zpData 字段 {keys:?}", reply.status));
    match check_api_code(reply.body) {
        Ok(body) => Step { ok: true, data: body },
        Err(err) => {
            report(format!("SPIKE[{tag}] {label} 判定：{err}"));
            Step { ok: false, data: Value::Null }
        }
    }
}

// ---------------------------------------------------------------- 响应解析

/// 会话列表里的一项（只保留 spike 用得到的字段）。
struct Friend {
    uid: i64,
    encrypt_boss_id: String,
    friend_source: i64,
    encrypt_job_id: String,
    brand: Option<String>,
    job_name: Option<String>,
}

struct Account {
    user_id: i64,
    token: String,
}

/// 正整数：JSON 数字或数字串（BOSS 两种形态都有）。
fn positive_int(value: &Value) -> Option<i64> {
    let n = match value {
        Value::Number(n) => n.as_i64()?,
        Value::String(s) => s.parse().ok()?,
        _ => return None,
    };
    (n > 0).then_some(n)
}

fn non_empty(value: &Value) -> Option<String> {
    value.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

/// BossKit `friend_job_id`：`encryptJobId` 直挂或在 `jobInfo` / `jobBaseInfo` 下。
fn friend_job_id(item: &Value) -> Option<&str> {
    ["/encryptJobId", "/jobInfo/encryptJobId", "/jobBaseInfo/encryptJobId"]
        .iter()
        .find_map(|path| item.pointer(path))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
}

fn friend_from(item: &Value) -> Option<Friend> {
    Some(Friend {
        uid: positive_int(&item["uid"])?,
        encrypt_boss_id: non_empty(&item["encryptBossId"])?,
        friend_source: positive_int(&item["friendSource"]).unwrap_or(0),
        encrypt_job_id: friend_job_id(item)?.to_owned(),
        brand: non_empty(&item["brandName"]),
        job_name: non_empty(&item["jobName"]),
    })
}

fn parse_friends(body: &Value) -> Vec<Friend> {
    body["zpData"]["result"].as_array().map(|items| items.iter().filter_map(friend_from).collect()).unwrap_or_default()
}

fn message_text(item: &Value) -> Option<&str> {
    item["text"].as_str().or_else(|| item["body"]["text"].as_str()).filter(|t| !t.is_empty())
}

/// BossKit `has_exact_outgoing_text`：from = 本人、to = 目标、文本完全相同。
fn has_exact_outgoing_text(messages: &[Value], user_id: i64, target_uid: i64, text: &str) -> bool {
    messages.iter().any(|m| {
        positive_int(&m["from"]["uid"]) == Some(user_id) && positive_int(&m["to"]["uid"]) == Some(target_uid) && message_text(m) == Some(text)
    })
}

/// 百分号编码（RFC 3986 非保留字符除外），用于查询串。
fn query_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// 一种请求头下的三个 HTTPS 读。
struct Round {
    style: HeaderStyle,
    account: Option<Account>,
    /// MQTT 密码：优先 `get/wt` 的 `zpData.wt2`，退回 Cookie 里的 wt2。
    wt2: String,
    wt2_from_get_wt: bool,
    friends: Vec<Friend>,
    all_ok: bool,
}

async fn read_round(http: &reqwest::Client, style: HeaderStyle, cookie: &str, cookie_wt2: &str) -> Round {
    let tag = style.tag();
    let user = read_step(http, style, "getUserInfo", USER_INFO_PATH, cookie).await;
    let wt = read_step(http, style, "get/wt", WT_PATH, cookie).await;
    let friend_list = format!("{FRIEND_LIST_PATH}?page=1");
    let friends_step = read_step(http, style, "getGeekFriendList", &friend_list, cookie).await;

    let account = if user.ok {
        let zp = &user.data["zpData"];
        match (positive_int(&zp["userId"]), non_empty(&zp["token"])) {
            (Some(user_id), Some(token)) => Some(Account { user_id, token }),
            _ => {
                report(format!("SPIKE[{tag}] getUserInfo 通过但 zpData 缺少 userId / token"));
                None
            }
        }
    } else {
        None
    };
    let (wt2, wt2_from_get_wt) = match non_empty(&wt.data["zpData"]["wt2"]) {
        Some(wt2) => (wt2, true),
        None => {
            report(format!("SPIKE[{tag}] get/wt 没有给出 zpData.wt2，MQTT 密码退回 Cookie 里的 wt2"));
            (cookie_wt2.to_owned(), false)
        }
    };
    let friends = if friends_step.ok { parse_friends(&friends_step.data) } else { Vec::new() };
    if friends_step.ok {
        let keys: Vec<String> = friends_step.data["zpData"]["result"][0].as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
        report(format!("SPIKE[{tag}] 会话列表 {} 项；首项字段 {keys:?}", friends.len()));
        for (i, friend) in friends.iter().enumerate() {
            report(format!(
                "SPIKE[{tag}] {}. {} · {} · encryptJobId {} · uid {} 位数字 · friendSource {}",
                i + 1,
                friend.brand.as_deref().unwrap_or("（无公司名）"),
                friend.job_name.as_deref().unwrap_or("（无职位名）"),
                mask_secret(&friend.encrypt_job_id),
                friend.uid.to_string().len(),
                friend.friend_source
            ));
        }
    }
    Round { style, account, wt2, wt2_from_get_wt, friends, all_ok: user.ok && wt.ok && friends_step.ok }
}

// ---------------------------------------------------------------- 输入（Cookie 文件与环境变量）

enum Target {
    JobId(String),
    Index(usize),
}

struct Inputs {
    cookie: String,
    wt2: String,
    send: Option<String>,
    target: Option<Target>,
}

/// 规范化路径并拒绝仓库内的位置（此步不读文件）。
fn ensure_outside_repo(path: &Path) -> Result<PathBuf, String> {
    let repo = repo_root().canonicalize().map_err(|e| format!("无法解析仓库目录：{e}"))?;
    let canonical = path.canonicalize().map_err(|e| format!("无法定位 Cookie 文件：{e}"))?;
    if canonical.starts_with(&repo) {
        return Err("Cookie 文件必须在仓库之外（例如 %TEMP% 下）".to_owned());
    }
    Ok(canonical)
}

/// 读 Cookie 文件并立即删除（内容不合法也删）；返回 JSON 对象里的字符串项。
fn read_cookie_file(path: &Path) -> Result<BTreeMap<String, String>, String> {
    let canonical = ensure_outside_repo(path)?;
    let raw = std::fs::read_to_string(&canonical).map_err(|e| format!("无法读取 Cookie 文件：{e}"))?;
    std::fs::remove_file(&canonical).map_err(|_| format!("请手动删除 Cookie 文件：{}", canonical.display()))?;
    let Value::Object(map) = serde_json::from_str::<Value>(&raw).map_err(|e| format!("Cookie 文件不是合法 JSON（已删除）：{e}"))? else {
        return Err("Cookie 文件必须是 JSON 对象（已删除）".to_owned());
    };
    Ok(map.into_iter().map(|(k, v)| (k, v.as_str().unwrap_or_default().to_owned())).collect())
}

/// 三个必需 Cookie 在前，其余非空项按序追加；任何一项含分号即拒绝。
fn cookie_header(items: &BTreeMap<String, String>) -> Result<String, String> {
    let mut parts = Vec::new();
    for name in COOKIE_NAMES {
        let value = items.get(name).map(String::as_str).filter(|v| !v.is_empty()).ok_or_else(|| format!("Cookie 文件缺少 {name}"))?;
        if value.contains(';') {
            return Err(format!("{name} 的值含分号，拒绝拼接 Cookie 头"));
        }
        parts.push(format!("{name}={value}"));
    }
    for (name, value) in items {
        if COOKIE_NAMES.contains(&name.as_str()) || value.is_empty() {
            continue;
        }
        if name.contains(';') || value.contains(';') {
            return Err("扩展 Cookie 项含分号，拒绝拼接 Cookie 头".to_owned());
        }
        parts.push(format!("{name}={value}"));
    }
    let header = parts.join("; ");
    if header.chars().any(char::is_control) {
        return Err("Cookie 含控制字符".to_owned());
    }
    Ok(header)
}

/// 与生产外发校验同一套规则（长度、单行、无联系方式 / 链接）。
fn validate_message(raw: &str) -> Result<String, String> {
    validate_outgoing(raw).map_err(|e| format!("{SEND_ENV} 不满足外发规则：{e}"))
}

/// 读取环境变量；未设置 Cookie 文件 → `None`（spike 直接跳过）。
fn load_inputs() -> Result<Option<Inputs>, String> {
    let path = std::env::var(COOKIE_FILE_ENV).unwrap_or_default();
    if path.trim().is_empty() {
        return Ok(None);
    }
    let items = read_cookie_file(Path::new(path.trim()))?;
    let cookie = cookie_header(&items)?;
    let wt2 = items.get("wt2").cloned().unwrap_or_default();
    let send = match std::env::var(SEND_ENV) {
        Ok(raw) => Some(validate_message(&raw)?),
        Err(_) => None,
    };
    let by_id = std::env::var(TARGET_ENV).ok().map(|id| id.trim().to_owned()).filter(|id| !id.is_empty());
    let by_index = match std::env::var(TARGET_INDEX_ENV) {
        Ok(raw) if !raw.trim().is_empty() => Some(raw.trim().parse::<usize>().map_err(|_| format!("{TARGET_INDEX_ENV} 必须是从 1 开始的正整数"))?),
        _ => None,
    };
    let target = match (by_id, by_index) {
        (Some(id), _) => Some(Target::JobId(id)),
        (None, Some(n)) if n >= 1 => Some(Target::Index(n)),
        (None, Some(_)) => return Err(format!("{TARGET_INDEX_ENV} 必须是从 1 开始的正整数")),
        (None, None) => None,
    };
    if send.is_some() && target.is_none() {
        return Err(format!("要发消息必须用 {TARGET_ENV}（encryptJobId）或 {TARGET_INDEX_ENV} 指定目标会话"));
    }
    Ok(Some(Inputs { cookie, wt2, send, target }))
}

// ---------------------------------------------------------------- C 阶段：发送与核验

#[derive(Debug, PartialEq, Eq)]
enum SendResult {
    NotRequested,
    Verified { outcome: PublishOutcome },
    Failed(String),
}

async fn read_history(http: &reqwest::Client, style: HeaderStyle, cookie: &str, path_and_query: &str) -> Result<Vec<Value>, String> {
    let reply = https_get(http, style, path_and_query, cookie).await?;
    let body = check_api_code(reply.body).map_err(|e| format!("HTTP {} · {e}", reply.status))?;
    Ok(body["zpData"]["messages"].as_array().cloned().unwrap_or_default())
}

/// BossKit `send`：先查历史（已有同样文本就不发）→ 生产 `publish_text`（PUBLISH → PUBACK）→ 拉历史核验，最多 3 次。
async fn phase_send(
    http: &reqwest::Client,
    style: HeaderStyle,
    cookie: &str,
    account: &Account,
    friend: &Friend,
    text: &str,
    session: &mut dyn MqttSession,
) -> SendResult {
    let history = format!("{HISTORY_PATH}?bossId={}&c=20&page=1", query_escape(&friend.encrypt_boss_id));
    let messages = match read_history(http, style, cookie, &history).await {
        Ok(messages) => messages,
        Err(e) => return SendResult::Failed(format!("发送前读历史失败：{e}")),
    };
    if has_exact_outgoing_text(&messages, account.user_id, friend.uid, text) {
        report("SPIKE[C] 历史里已有完全相同的外发文本，不重复发送");
        return SendResult::Failed("历史里已有相同文本，未发送（换一条消息再跑）".to_owned());
    }
    let started = Instant::now();
    let target = MqttTarget { uid: friend.uid, encrypt_boss_id: &friend.encrypt_boss_id, friend_source: friend.friend_source };
    let outcome = session.publish_text(&target, text).await;
    let verdict = match outcome {
        PublishOutcome::Acked => "收到 packet id 一致的 PUBACK",
        PublishOutcome::Rejected { code } => return SendResult::Failed(format!("平台明确拒绝（业务码 {code}）")),
        PublishOutcome::Unknown => "没有拿到可判定的 PUBACK；继续用历史核验",
    };
    report(format!("SPIKE[C] PUBLISH chat → {verdict}（{} ms）", started.elapsed().as_millis()));
    for attempt in 1..=3 {
        if attempt > 1 {
            sleep(std::time::Duration::from_millis(500)).await;
        }
        match read_history(http, style, cookie, &history).await {
            Ok(messages) if has_exact_outgoing_text(&messages, account.user_id, friend.uid, text) => {
                report(format!("SPIKE[C] 第 {attempt} 次拉取历史：核验到精确外发文本"));
                return SendResult::Verified { outcome };
            }
            Ok(messages) => report(format!("SPIKE[C] 第 {attempt} 次拉取历史：{} 条消息，没有精确外发文本", messages.len())),
            Err(e) => report(format!("SPIKE[C] 第 {attempt} 次拉取历史失败：{e}")),
        }
    }
    SendResult::Failed("3 次拉取历史都没有核验到外发文本".to_owned())
}

// ---------------------------------------------------------------- spike 本体

#[tokio::test]
#[ignore = "需要真实 BOSS 登录态与仓库外的 Cookie 文件：见 docs/spikes/MQTT-SPIKE.md"]
async fn geek_side_mqtt_viability() {
    let started = Instant::now();
    let Some(inputs) = load_inputs().expect("读取 Cookie 文件") else {
        eprintln!("未设置 {COOKIE_FILE_ENV}：跳过（运行方法见 docs/spikes/MQTT-SPIKE.md）");
        return;
    };
    let sending = inputs.send.is_some();
    report(format!(
        "SPIKE Cookie 头 {} 项 · {} 字符；wt2 {}；发送消息：{}",
        inputs.cookie.split("; ").count(),
        inputs.cookie.len(),
        mask_secret(&inputs.wt2),
        if sending { "是" } else { "否（只验证 A / B）" }
    ));

    // A：生产请求头先读一轮，没全部读通再换浏览器请求头
    let http = https_client();
    let mut round = read_round(&http, HeaderStyle::Production, &inputs.cookie, &inputs.wt2).await;
    if !round.all_ok {
        report("SPIKE[A] 生产请求头没有全部读通，换浏览器请求头再读一轮");
        round = read_round(&http, HeaderStyle::Browser, &inputs.cookie, &inputs.wt2).await;
    }
    assert!(round.all_ok, "A 阶段：两种请求头都没能读通 getUserInfo / get/wt / 会话列表（见上方 SPIKE[A] 行；code 37 = 风控挑战，不求解）");
    let Some(account) = round.account else {
        panic!("A 阶段：getUserInfo 通过但 zpData 缺少 userId / token，无法继续");
    };
    report(format!(
        "SPIKE[A] 以「{}」完成读取；userId {} 位数字；token {}；MQTT 密码{}来自 get/wt",
        round.style.tag(),
        account.user_id.to_string().len(),
        mask_secret(&account.token),
        if round.wt2_from_get_wt { "" } else { "不" }
    ));

    // B：逐个形态握手 + CONNECT（生产客户端的同一实现），第一个 CONNACK 0 即停
    let list = variants(&account.token, &round.wt2);
    let creds = MqttCredentials { cookie_header: inputs.cookie.clone(), user_id: account.user_id, token: account.token.clone(), wt2: round.wt2.clone() };
    let client = MqttClient::production();
    let mut session: Option<Box<dyn MqttSession>> = None;
    let mut connected: Option<usize> = None;
    for (index, variant) in list.iter().enumerate() {
        match client.connect_variant(&creds, index).await {
            Ok((ws, handshake)) => {
                report(format!("SPIKE[B] 形态 {index}：{} → HTTP 101 · {}", variant.label, handshake.describe()));
                connected = Some(index);
                session = Some(Box::new(ws));
                break;
            }
            Err(failure) => report(format!("SPIKE[B] 形态 {index}：{} → {failure}", variant.label)),
        }
    }
    if let Some(index) = connected {
        report(format!("SPIKE[B] 连通形态 {index}：{}", list[index].label));
    }

    // 目标会话
    let target: Option<&Friend> = match inputs.target.as_ref() {
        Some(Target::JobId(id)) => {
            let found: Vec<&Friend> = round.friends.iter().filter(|f| &f.encrypt_job_id == id).collect();
            match found.as_slice() {
                [one] => Some(one),
                [] => {
                    report("SPIKE[C] 会话列表里没有这个 encryptJobId");
                    None
                }
                many => {
                    report(format!("SPIKE[C] encryptJobId 匹配到 {} 个会话，不发送", many.len()));
                    None
                }
            }
        }
        Some(Target::Index(n)) => {
            let friend = round.friends.get(n - 1);
            if friend.is_none() {
                report(format!("SPIKE[C] 会话列表只有 {} 项，没有第 {n} 项", round.friends.len()));
            }
            friend
        }
        None => None,
    };

    // C：只有显式设置 BOSSAGENT_SPIKE_SEND 且有目标会话时才发
    let send = if let Some(text) = inputs.send.as_deref() {
        match (target, session.as_deref_mut()) {
            (Some(friend), Some(session)) => phase_send(&http, round.style, &inputs.cookie, &account, friend, text, session).await,
            (None, _) => SendResult::Failed("没有可用的目标会话，未发送".to_owned()),
            (_, None) => SendResult::Failed("MQTT 未连通，未发送".to_owned()),
        }
    } else {
        SendResult::NotRequested
    };
    if let Some(mut session) = session {
        session.disconnect().await;
    }

    let verdict = match (&send, connected.is_some()) {
        (SendResult::Verified { .. }, true) => "go：MQTT 连通且消息经历史核验 → M4 消息默认通道保持 mqtt".to_owned(),
        (_, true) if !sending => "连通可行（未发送）：定 go / no-go 前需再带 BOSSAGENT_SPIKE_SEND 跑一次".to_owned(),
        (SendResult::Failed(reason), true) => format!("部分：MQTT 连通但发送未核验（{reason}）"),
        _ => "no-go：所有形态都未拿到 CONNACK 0 → M4 消息默认通道改为 page".to_owned(),
    };
    report(format!("SPIKE[结论] {verdict}（总耗时 {} ms）", started.elapsed().as_millis()));
    assert!(connected.is_some(), "B 阶段：没有拿到 CONNACK 0（见上方 SPIKE[B] 行）");
    if let Some(text) = &inputs.send {
        assert!(matches!(send, SendResult::Verified { .. }), "C 阶段：消息「{text}」没有核验到：{send:?}");
    }
}

// ---------------------------------------------------------------- 单元测试：解析与输入校验（不联网）

#[test]
fn history_and_friend_list_parsing() {
    let messages = vec![
        json!({"from": {"uid": "100"}, "to": {"uid": 200}, "body": {"text": "您好"}}),
        json!({"from": {"uid": 999}, "to": {"uid": 200}, "text": "您好"}),
    ];
    assert!(has_exact_outgoing_text(&messages, 100, 200, "您好"));
    assert!(!has_exact_outgoing_text(&messages, 999, 200, "您好呀"), "文本必须完全相同");
    assert!(!has_exact_outgoing_text(&messages, 100, 201, "您好"), "收件人必须相同");
    let friends = parse_friends(&json!({"zpData": {"result": [
        {"uid": 7, "encryptBossId": "B1", "friendSource": 1, "brandName": "甲公司", "jobName": "后端", "jobInfo": {"encryptJobId": "J1"}},
        {"uid": "8", "encryptBossId": "B2", "encryptJobId": "J2"},
        {"uid": 0, "encryptBossId": "B3", "encryptJobId": "J3"},
        {"encryptBossId": "B4", "encryptJobId": "J4"}
    ]}}));
    assert_eq!(friends.len(), 2, "uid 为 0 或缺失的项丢弃");
    assert_eq!((friends[0].uid, friends[0].encrypt_job_id.as_str(), friends[0].brand.as_deref()), (7, "J1", Some("甲公司")));
    assert_eq!((friends[1].uid, friends[1].encrypt_job_id.as_str(), friends[1].friend_source), (8, "J2", 0));
    assert!(parse_friends(&json!({"code": 0})).is_empty());
    assert_eq!(positive_int(&json!(12)), Some(12));
    assert_eq!(positive_int(&json!("0")), None);
    assert_eq!(positive_int(&json!("x")), None);
    assert_eq!(query_escape("a b/c=d~e"), "a%20b%2Fc%3Dd~e");
}

#[test]
fn cookie_header_and_message_validation() {
    let required = || [("wt2".to_owned(), "a".to_owned()), ("__zp_stoken__".to_owned(), "b-c=d".to_owned()), ("bst".to_owned(), "c".to_owned())];
    let mut items: BTreeMap<String, String> = required().into_iter().collect();
    items.insert("other".to_owned(), String::new());
    assert_eq!(cookie_header(&items), Ok("wt2=a; __zp_stoken__=b-c=d; bst=c".to_owned()));
    items.insert("wt2".to_owned(), "a;b".to_owned());
    assert!(cookie_header(&items).unwrap_err().contains("分号"));
    let mut items: BTreeMap<String, String> = required().into_iter().collect();
    items.remove("bst");
    assert!(cookie_header(&items).unwrap_err().contains("bst"));
    assert_eq!(validate_message("  您好，我对这个职位很感兴趣 "), Ok("您好，我对这个职位很感兴趣".to_owned()));
    assert!(validate_message("   ").is_err());
    assert!(validate_message(&"字".repeat(MAX_MESSAGE_CHARS + 1)).is_err());
    assert_eq!(validate_message(&"字".repeat(MAX_MESSAGE_CHARS)).unwrap().chars().count(), MAX_MESSAGE_CHARS);
    assert!(validate_message("加我微信 abc_123").unwrap_err().contains("微信号"), "spike 的发送走生产外发规则");
}

#[test]
fn cookie_file_must_live_outside_repo_and_is_deleted_after_read() {
    // 只做路径校验、不碰文件：仓库内的路径在读取之前就被拒绝
    let inside = ensure_outside_repo(&repo_root()).unwrap_err();
    assert!(inside.contains("仓库之外"), "{inside}");
    // 仓库外：读取后立即删除，内容不合法也删
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("cookies.json");
    std::fs::write(&file, r#"{"wt2":"a","__zp_stoken__":"b","bst":"c","n":1}"#).unwrap();
    let items = read_cookie_file(&file).unwrap();
    assert_eq!(items.get("wt2").map(String::as_str), Some("a"));
    assert_eq!(items.get("n").map(String::as_str), Some(""), "非字符串项按空串处理");
    assert!(!file.exists(), "读取后必须立即删除");
    std::fs::write(&file, "[]").unwrap();
    assert!(read_cookie_file(&file).unwrap_err().contains("JSON 对象"));
    assert!(!file.exists(), "内容不合法也已删除");
}

#[tokio::test]
async fn production_transport_errors_and_variant_labels_never_carry_credentials() {
    // 生产传输层的错误只含阶段与原因类别；凭据结构不实现 Debug。形态下标越界在建连之前就报错，不触网。
    let creds = MqttCredentials { cookie_header: "wt2=secret-wt2".to_owned(), user_id: 1, token: "secret-token".to_owned(), wt2: "secret-wt2".to_owned() };
    let Err(failure) = MqttClient::production().connect_variant(&creds, 99).await else { panic!("不存在的形态下标必须报错") };
    assert!(matches!(failure.error, MqttError::VariantIndex(99)), "{failure}");
    assert!(failure.handshake.is_none(), "没有建连就不该有握手摘要");
    assert!(!failure.to_string().contains("secret"));
    let list = variants(&creds.token, &creds.wt2);
    assert_eq!(list.len(), 4);
    assert!(list.iter().all(|v| !v.label.contains("secret")), "形态标签只描述形态，不含凭据");
}
