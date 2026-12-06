//! BOSS 会话读接口（ARCH §7.11 / §7.12；PRD F-10-01 / F-10-05）：求职者侧好友列表 `getGeekFriendList`（定位会话：按
//! `encryptJobId` 找到 `encryptBossId` / HR）与聊天历史 `historyMsg`（会话内容、发送后核验）。只读；Cookie 由调用方按方向从
//! [`crate::zhipin::cookies::CookieJar`] 取出后逐请求附带，绝不入日志。
//!
//! ✱ 响应字段形态（HR 姓名 / 职位、分页标志、消息时间）取自 BossKit 与公开抓包的常见形态，未经真实历史验证
//! （ARCH 附录 D）：解析一律多路径兜底，缺失只影响对应字段；首次真实同步后固化。

use std::fmt;
use std::time::Duration;

use serde_json::Value;
use time::OffsetDateTime;

use crate::error::AppError;
use crate::util::iso_at;
use crate::zhipin::http::{DEFAULT_MAX_BYTES, ZhipinClient};
use crate::zhipin::mask::message_text;
use crate::zhipin::ws::mask_secret;

/// wapi 求职者侧好友列表（= 已建立会话的岗位）。
pub const FRIEND_LIST_PATH: &str = "/wapi/zprelation/friend/getGeekFriendList.json";
/// wapi 求职者侧与某个 boss 的聊天历史。
pub const HISTORY_PATH: &str = "/wapi/zpchat/geek/historyMsg";
/// 两个接口的 Referer：求职者侧聊天页。
pub const CHAT_REFERER: &str = "https://www.zhipin.com/web/geek/chat";
/// 好友列表最多翻页数（读满仍有更多即 `truncated`，提示按岗位单独同步）。
pub const FRIEND_LIST_MAX_PAGES: usize = 5;
/// 每次读取的历史条数上限（PRD F-10-01：最近 ≤ 20 条）。
pub const HISTORY_PAGE_SIZE: usize = 20;
/// 发送后核验：最多拉取次数与每次之间的间隔（PRD F-10-05）。
pub const VERIFY_ATTEMPTS: usize = 3;
pub const VERIFY_INTERVAL: Duration = Duration::from_millis(500);

/// 好友列表（会话列表）里的一项。`encrypt_boss_id` 即 `conversations.boss_remote_id`：不展示、不入日志（`Debug` 打掩码）。
#[derive(Clone, PartialEq, Eq)]
pub struct Friend {
    /// 对方（HR）的用户 id；MQTT 发布与历史核验的目标。
    pub uid: i64,
    pub encrypt_boss_id: String,
    pub friend_source: i64,
    /// 对应岗位的 `encrypt_job_id`（与本地 `jobs.encrypt_job_id` 配对）。
    pub encrypt_job_id: String,
    pub brand: Option<String>,
    pub job_name: Option<String>,
    /// ✱ HR 姓名 / 职位（`bossName` · `hrName` · `userName` / `bossPosition` · `hrTitle` · `position`），未经真实响应验证。
    pub hr_name: Option<String>,
    pub hr_title: Option<String>,
}

impl fmt::Debug for Friend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Friend")
            .field("uid", &self.uid)
            .field("encrypt_boss_id", &mask_secret(&self.encrypt_boss_id))
            .field("friend_source", &self.friend_source)
            .field("encrypt_job_id", &self.encrypt_job_id)
            .field("brand", &self.brand)
            .field("job_name", &self.job_name)
            .finish_non_exhaustive()
    }
}

/// 一次好友列表读取的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FriendList {
    pub friends: Vec<Friend>,
    /// 读满 [`FRIEND_LIST_MAX_PAGES`] 页后平台仍提示有更多。
    pub truncated: bool,
    /// 实际读取的页数。
    pub pages: usize,
}

impl FriendList {
    /// 按 `encryptJobId` 定位会话；命中多个（同一岗位多个 HR）时不猜测，返回 `None`。
    pub fn find(&self, encrypt_job_id: &str) -> Option<&Friend> {
        let mut hits = self.friends.iter().filter(|f| f.encrypt_job_id == encrypt_job_id);
        match (hits.next(), hits.next()) {
            (one, None) => one,
            _ => None,
        }
    }
}

/// 核验节奏：拉取次数与间隔。生产用缺省值；测试注入零间隔。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyPlan {
    pub attempts: usize,
    pub interval: Duration,
}

impl Default for VerifyPlan {
    fn default() -> Self {
        Self { attempts: VERIFY_ATTEMPTS, interval: VERIFY_INTERVAL }
    }
}

/// 历史核验的结论（发送后的权威判定，PRD F-10-05）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyOutcome {
    /// 第 `attempt` 次拉取核验到「本人 → 目标、文本完全相同」的外发条目；`sent_at` 是该条目的平台时间
    /// （[`message_time_iso`]，条目没有时间字段时为 `None`）——本地外发行据此对齐平台时间，之后的历史同步才能按时间去重。
    Verified { attempt: usize, sent_at: Option<String> },
    /// 成功拉取 `attempts` 次，历史里都没有该文本。
    NotFound { attempts: usize },
    /// 每次拉取都失败（传输 / 鉴权 / 风控），无从核验；`error` 为本地错误文本（不含 Cookie）。
    Failed { attempts: usize, error: String },
}

impl ZhipinClient {
    /// 求职者侧好友列表：逐页读取直到平台提示没有更多或页面为空，最多 [`FRIEND_LIST_MAX_PAGES`] 页。
    pub async fn fetch_friend_list(&self, cookie: &str) -> Result<FriendList, AppError> {
        let mut list = FriendList::default();
        for page in 1..=FRIEND_LIST_MAX_PAGES {
            let body = self
                .get_json_with_retry(FRIEND_LIST_PATH, &[("page", page.to_string())], Some(cookie), CHAT_REFERER, DEFAULT_MAX_BYTES)
                .await?;
            let (friends, has_more) = parse_friend_page(&body);
            list.pages = page;
            if friends.is_empty() {
                break;
            }
            list.friends.extend(friends);
            if !has_more {
                break;
            }
            list.truncated = page == FRIEND_LIST_MAX_PAGES;
        }
        Ok(list)
    }

    /// 与某个 boss 的最近历史（≤ [`HISTORY_PAGE_SIZE`] 条，平台顺序）。条目解析见 [`message_is_outgoing`] / [`message_time_ms`]。
    pub async fn fetch_history(&self, cookie: &str, boss_id: &str) -> Result<Vec<Value>, AppError> {
        let body = self
            .get_json_with_retry(
                HISTORY_PATH,
                &[("bossId", boss_id.to_owned()), ("c", HISTORY_PAGE_SIZE.to_string()), ("page", "1".to_owned())],
                Some(cookie),
                CHAT_REFERER,
                DEFAULT_MAX_BYTES,
            )
            .await?;
        Ok(body["zpData"]["messages"].as_array().cloned().unwrap_or_default())
    }

    /// 发送后核验：按 [`VerifyPlan::default`]（最多 [`VERIFY_ATTEMPTS`] 次、间隔 [`VERIFY_INTERVAL`]）。
    pub async fn verify_outgoing(&self, cookie: &str, boss_id: &str, user_id: i64, target_uid: i64, text: &str) -> VerifyOutcome {
        self.verify_outgoing_with(cookie, boss_id, user_id, target_uid, text, VerifyPlan::default()).await
    }

    /// 同 [`Self::verify_outgoing`]，次数与间隔由 `plan` 指定（测试缩短）。
    pub async fn verify_outgoing_with(
        &self,
        cookie: &str,
        boss_id: &str,
        user_id: i64,
        target_uid: i64,
        text: &str,
        plan: VerifyPlan,
    ) -> VerifyOutcome {
        let mut fetched = 0usize;
        let mut last_error: Option<String> = None;
        for attempt in 1..=plan.attempts {
            if attempt > 1 {
                tokio::time::sleep(plan.interval).await;
            }
            match self.fetch_history(cookie, boss_id).await {
                Ok(messages) => {
                    fetched += 1;
                    if let Some(sent_at) = exact_outgoing_sent_at(&messages, user_id, target_uid, text) {
                        return VerifyOutcome::Verified { attempt, sent_at };
                    }
                }
                Err(e) => last_error = Some(e.to_string()),
            }
        }
        match last_error {
            Some(error) if fetched == 0 => VerifyOutcome::Failed { attempts: plan.attempts, error },
            _ => VerifyOutcome::NotFound { attempts: fetched },
        }
    }
}

/// 正整数：JSON 数字或数字串（BOSS 两种形态都有）。
pub fn positive_int(value: &Value) -> Option<i64> {
    let n = match value {
        Value::Number(n) => n.as_i64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    (n > 0).then_some(n)
}

fn non_empty(value: &Value) -> Option<String> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// ✱ BossKit `friend_job_id`：`encryptJobId` 直挂或在 `jobInfo` / `jobBaseInfo` 下。
fn friend_job_id(item: &Value) -> Option<&str> {
    ["/encryptJobId", "/jobInfo/encryptJobId", "/jobBaseInfo/encryptJobId"]
        .iter()
        .find_map(|path| item.pointer(path))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
}

/// 依次尝试多个候选字段（✱ 形态未固化）。
fn first_text(item: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| non_empty(&item[*key]))
}

/// 好友列表的一项；`uid` / `encryptBossId` / `encryptJobId` 任一缺失即丢弃。
pub fn parse_friend(item: &Value) -> Option<Friend> {
    Some(Friend {
        uid: positive_int(&item["uid"])?,
        encrypt_boss_id: non_empty(&item["encryptBossId"])?,
        friend_source: positive_int(&item["friendSource"]).unwrap_or(0),
        encrypt_job_id: friend_job_id(item)?.to_owned(),
        brand: first_text(item, &["brandName", "brand", "companyName"]),
        job_name: first_text(item, &["jobName", "jobTitle"]),
        hr_name: first_text(item, &["bossName", "hrName", "userName"]),
        hr_title: first_text(item, &["bossPosition", "hrTitle", "position"]),
    })
}

/// `getGeekFriendList` 响应的一页：`(本页会话, 平台是否提示还有更多)`。
pub fn parse_friend_page(body: &Value) -> (Vec<Friend>, bool) {
    let data = &body["zpData"];
    let friends = data["result"].as_array().map(|items| items.iter().filter_map(parse_friend).collect()).unwrap_or_default();
    let has_more = data["hasMore"].as_bool().unwrap_or(false);
    (friends, has_more)
}

/// 历史条目某一端（`from` / `to`）的 uid。
pub fn message_side_uid(item: &Value, side: &str) -> Option<i64> {
    positive_int(&item[side]["uid"])
}

/// 历史条目相对本人是否为外发：`from` 为本人 → `Some(true)`；`to` 为本人 → `Some(false)`；两端都不是本人 → `None`（无法判定）。
pub fn message_is_outgoing(item: &Value, user_id: i64) -> Option<bool> {
    match (message_side_uid(item, "from"), message_side_uid(item, "to")) {
        (Some(from), _) if from == user_id => Some(true),
        (_, Some(to)) if to == user_id => Some(false),
        _ => None,
    }
}

/// 历史条目的发送时间（毫秒 epoch；✱ `time` / `createTime` / `timestamp` / `sendTime` / `msgTime`，秒级值自动 × 1000）。
pub fn message_time_ms(item: &Value) -> Option<i64> {
    const KEYS: [&str; 5] = ["time", "createTime", "timestamp", "sendTime", "msgTime"];
    KEYS.iter().find_map(|key| positive_int(&item[*key])).map(|v| if v < 10_000_000_000 { v * 1000 } else { v })
}

/// 历史条目的发送时间（ISO 8601；没有时间字段或无法解析时为 `None`）。核验与历史落库共用同一换算，两边的时间文本才逐字相同。
pub fn message_time_iso(item: &Value) -> Option<String> {
    message_time_ms(item)
        .and_then(|ms| ms.checked_mul(1_000_000))
        .and_then(|ns| OffsetDateTime::from_unix_timestamp_nanos(i128::from(ns)).ok())
        .map(iso_at)
}

fn is_exact_outgoing(m: &Value, user_id: i64, target_uid: i64, text: &str) -> bool {
    message_side_uid(m, "from") == Some(user_id) && message_side_uid(m, "to") == Some(target_uid) && message_text(m) == Some(text)
}

/// BossKit `has_exact_outgoing_text`：from = 本人、to = 目标、文本完全相同。
pub fn has_exact_outgoing_text(messages: &[Value], user_id: i64, target_uid: i64, text: &str) -> bool {
    messages.iter().any(|m| is_exact_outgoing(m, user_id, target_uid, text))
}

/// 命中 [`has_exact_outgoing_text`] 的第一条外发条目的平台时间（`None`：历史里没有，或条目没有时间字段）。
fn exact_outgoing_sent_at(messages: &[Value], user_id: i64, target_uid: i64, text: &str) -> Option<Option<String>> {
    messages.iter().find(|m| is_exact_outgoing(m, user_id, target_uid, text)).map(message_time_iso)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::extract::{RawQuery, State};
    use axum::{Json, Router, routing::get};
    use serde_json::json;
    use tokio::net::TcpListener;

    use super::*;
    use crate::zhipin::http::RetryPolicy;

    /// 测试不重试（与 `tests/common/boss_mock.rs` 的 `NO_BACKOFF` 相同）。
    const NO_BACKOFF: RetryPolicy = RetryPolicy { max_retries: 3, backoff_ms: [0, 0, 0], jitter_ms: 0 };

    type Hits = Arc<Mutex<Vec<String>>>;

    fn friend(uid: i64, job: &str) -> Value {
        json!({ "uid": uid, "encryptBossId": format!("B{uid}"), "friendSource": 1, "encryptJobId": job, "brandName": "甲公司", "jobName": "后端" })
    }

    #[test]
    fn friend_page_parsing_accepts_both_id_shapes_and_skips_incomplete_items() {
        let (friends, has_more) = parse_friend_page(&json!({ "code": 0, "zpData": { "hasMore": true, "result": [
            { "uid": 7, "encryptBossId": "B1", "friendSource": 1, "brandName": "甲公司", "jobName": "后端", "bossName": "王女士", "bossPosition": "HR",
              "jobInfo": { "encryptJobId": "J1" } },
            { "uid": "8", "encryptBossId": "B2", "encryptJobId": "J2" },
            { "uid": 0, "encryptBossId": "B3", "encryptJobId": "J3" },
            { "encryptBossId": "B4", "encryptJobId": "J4" },
            { "uid": 9, "encryptBossId": "B5", "jobBaseInfo": { "encryptJobId": "J5" }, "hrName": " 李先生 ", "hrTitle": "技术负责人" }
        ] } }));
        assert!(has_more);
        assert_eq!(friends.len(), 3, "uid 为 0 或缺失的项丢弃");
        assert_eq!((friends[0].uid, friends[0].encrypt_job_id.as_str(), friends[0].brand.as_deref()), (7, "J1", Some("甲公司")));
        assert_eq!((friends[0].hr_name.as_deref(), friends[0].hr_title.as_deref()), (Some("王女士"), Some("HR")));
        assert_eq!((friends[1].uid, friends[1].encrypt_job_id.as_str(), friends[1].friend_source), (8, "J2", 0));
        assert_eq!((friends[2].hr_name.as_deref(), friends[2].hr_title.as_deref(), friends[2].encrypt_boss_id.as_str()), (Some("李先生"), Some("技术负责人"), "B5"));
        let (empty, has_more) = parse_friend_page(&json!({ "code": 0 }));
        assert!(empty.is_empty() && !has_more);

        let list = FriendList { friends, truncated: false, pages: 1 };
        assert_eq!(list.find("J2").map(|f| f.uid), Some(8));
        assert_eq!(list.find("missing"), None);
        let ambiguous = FriendList { friends: vec![list.friends[0].clone(), list.friends[0].clone()], ..Default::default() };
        assert_eq!(ambiguous.find("J1"), None, "同一岗位多个会话时不猜测");
        assert_eq!(positive_int(&json!(12)), Some(12));
        assert_eq!(positive_int(&json!("0")), None);
        assert_eq!(positive_int(&json!("x")), None);
    }

    #[test]
    fn friend_debug_masks_the_boss_id() {
        let parsed = parse_friend(&friend(7, "J1")).unwrap();
        let text = format!("{parsed:?}");
        assert!(text.contains("encrypt_boss_id: \"B***（2 字符）\"") && !text.contains("\"B7\""), "{text}");
    }

    #[test]
    fn history_direction_time_and_exact_match() {
        let messages = vec![
            json!({ "from": {"uid": "100"}, "to": {"uid": 200}, "body": {"text": "您好"}, "time": 1_700_000_000_000_i64 }),
            json!({ "from": {"uid": 999}, "to": {"uid": 200}, "text": "您好", "createTime": "1700000000" }),
            json!({ "from": {"uid": 300}, "to": {"uid": 400}, "text": "无关" }),
        ];
        assert_eq!(message_is_outgoing(&messages[0], 100), Some(true));
        assert_eq!(message_is_outgoing(&messages[1], 200), Some(false));
        assert_eq!(message_is_outgoing(&messages[1], 100), None, "两端都不是本人则无法判定");
        assert_eq!(message_time_ms(&messages[0]), Some(1_700_000_000_000));
        assert_eq!(message_time_ms(&messages[1]), Some(1_700_000_000_000), "秒级值换算为毫秒");
        assert_eq!(message_time_ms(&messages[2]), None);
        assert!(has_exact_outgoing_text(&messages, 100, 200, "您好"));
        assert!(!has_exact_outgoing_text(&messages, 999, 200, "您好呀"), "文本必须完全相同");
        assert!(!has_exact_outgoing_text(&messages, 100, 201, "您好"), "收件人必须相同");
    }

    async fn friend_page(RawQuery(query): RawQuery, State(hits): State<Hits>) -> Json<Value> {
        hits.lock().unwrap().push(format!("{FRIEND_LIST_PATH}?{}", query.clone().unwrap_or_default()));
        let body = match query.as_deref() {
            Some("page=1") => json!({ "code": 0, "zpData": { "hasMore": true, "result": [friend(1, "J1")] } }),
            Some("page=2") => json!({ "code": 0, "zpData": { "hasMore": false, "result": [friend(2, "J2")] } }),
            _ => json!({ "code": 0, "zpData": { "result": [] } }),
        };
        Json(body)
    }

    async fn history(RawQuery(query): RawQuery, State(hits): State<Hits>) -> Json<Value> {
        hits.lock().unwrap().push(format!("{HISTORY_PATH}?{}", query.clone().unwrap_or_default()));
        let params: std::collections::HashMap<String, String> = query
            .map(|q| q.split('&').filter_map(|kv| kv.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned()))).collect())
            .unwrap_or_default();
        Json(match params.get("bossId").map(String::as_str) {
            Some("B2") => json!({ "code": 37, "message": "verify" }),
            Some("B1") if params.get("c").map(String::as_str) == Some("20") => {
                json!({ "code": 0, "zpData": { "messages": [{"from": {"uid": 42}, "to": {"uid": 1}, "text": "您好"}] } })
            }
            _ => json!({ "code": 0, "zpData": { "messages": [] } }),
        })
    }

    /// 回环 mock：好友列表按 `page` 应答并记录查询串；历史按 `bossId` 应答（`B2` 为风控码）。
    #[tokio::test]
    async fn friend_list_pages_until_no_more_and_history_passes_the_expected_query() {
        let hits: Hits = Arc::default();
        let app = Router::new().route(FRIEND_LIST_PATH, get(friend_page)).route(HISTORY_PATH, get(history)).with_state(hits.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = ZhipinClient::with_base_url(base).with_retry_policy(NO_BACKOFF);

        let list = client.fetch_friend_list("wt2=x").await.unwrap();
        assert_eq!((list.pages, list.truncated), (2, false));
        assert_eq!(list.friends.iter().map(|f| f.uid).collect::<Vec<_>>(), [1, 2]);

        let fast = VerifyPlan { attempts: 2, interval: Duration::ZERO };
        let outcome = client.verify_outgoing_with("wt2=x", "B1", 42, 1, "您好", fast).await;
        assert_eq!(outcome, VerifyOutcome::Verified { attempt: 1, sent_at: None }, "条目没有时间字段");
        assert_eq!(client.verify_outgoing_with("wt2=x", "B1", 42, 1, "别的话", fast).await, VerifyOutcome::NotFound { attempts: 2 });
        let outcome = client.verify_outgoing_with("wt2=x", "B2", 42, 1, "您好", fast).await;
        let VerifyOutcome::Failed { attempts, error } = outcome else { panic!("风控码应判 Failed：{outcome:?}") };
        assert_eq!(attempts, 2);
        assert!(error.contains("37") && !error.contains("wt2=x"), "{error}");

        let requests = hits.lock().unwrap().clone();
        assert_eq!(requests[..3], [format!("{FRIEND_LIST_PATH}?page=1"), format!("{FRIEND_LIST_PATH}?page=2"), format!("{HISTORY_PATH}?bossId=B1&c=20&page=1")]);
        assert!(requests.iter().all(|r| !r.contains("wt2")), "查询串里绝不出现 Cookie 值");
    }

    /// 每页都提示还有更多：读满 [`FRIEND_LIST_MAX_PAGES`] 页即停并标 `truncated`。
    async fn endless_page(RawQuery(query): RawQuery) -> Json<Value> {
        let page = query.as_deref().and_then(|q| q.strip_prefix("page=")).and_then(|p| p.parse::<i64>().ok()).unwrap_or(0);
        Json(json!({ "code": 0, "zpData": { "hasMore": true, "result": [friend(page, "J1")] } }))
    }

    /// 平台时间秒 / 毫秒两种形态得到同一 ISO 文本；核验只带回命中条目的时间。
    #[test]
    fn message_times_accept_seconds_and_milliseconds_and_share_one_iso_form() {
        let seconds = json!({ "from": { "uid": 42 }, "to": { "uid": 1 }, "text": "您好", "time": 1_700_049_600i64 });
        let millis = json!({ "from": { "uid": 42 }, "to": { "uid": 1 }, "text": "您好", "createTime": 1_700_049_600_000i64 });
        let untimed = json!({ "from": { "uid": 42 }, "to": { "uid": 1 }, "text": "您好" });
        let sent_at = message_time_iso(&seconds);
        assert_eq!(sent_at, message_time_iso(&millis));
        let sent_at = sent_at.expect("platform time");
        assert!(sent_at.starts_with("2023-11-15T"), "{sent_at}");
        assert_eq!(message_time_iso(&untimed), None);
        assert_eq!(exact_outgoing_sent_at(&[seconds], 42, 1, "您好"), Some(Some(sent_at.clone())));
        assert_eq!(exact_outgoing_sent_at(&[untimed], 42, 1, "您好"), Some(None), "条目没有时间字段");
        assert_eq!(exact_outgoing_sent_at(std::slice::from_ref(&millis), 42, 2, "您好"), None, "收件人不同");
        assert_eq!(exact_outgoing_sent_at(&[millis], 42, 1, "别的话"), None, "文本不同");
    }

    #[tokio::test]
    async fn friend_list_stops_at_the_page_cap() {
        let app = Router::new().route(FRIEND_LIST_PATH, get(endless_page));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = ZhipinClient::with_base_url(base).with_retry_policy(NO_BACKOFF);

        let list = client.fetch_friend_list("wt2=x").await.unwrap();
        assert_eq!((list.pages, list.friends.len(), list.truncated), (FRIEND_LIST_MAX_PAGES, FRIEND_LIST_MAX_PAGES, true));
    }
}
