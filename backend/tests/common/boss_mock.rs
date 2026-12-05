//! BOSS wapi mock：按路径脚本化应答（`getUserInfo` / `getGeekFriendList` / `historyMsg` / `get/wt`），用完后回该路径的缺省应答；
//! 返回可直接注入 `AppState.zhipin` 的客户端（不重试）。脚本应答里可用 `__delay_ms`（卡住该次响应）与 `__status`（改 HTTP 状态码）。
//! 另含登录 / 采集测试共用的装配小工具：bind 后释放的回环端口、设置键写入。
#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{OriginalUri, RawQuery, State};
use axum::http::StatusCode;
use axum::{Json, Router};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::settings::SettingsRepo;
use bossagent_backend::zhipin::history::{FRIEND_LIST_PATH, HISTORY_PATH};
use bossagent_backend::zhipin::http::{RetryPolicy, ZhipinClient};
use bossagent_backend::zhipin::user::USER_INFO_PATH;
use serde_json::{json, Value};
use tokio::net::TcpListener;

/// 测试不重试：行为可预期，且 429 / 5xx 剧本不会被重试掩盖。
pub const NO_BACKOFF: RetryPolicy = RetryPolicy { max_retries: 3, backoff_ms: [0, 0, 0], jitter_ms: 0 };

/// 平台写 MQTT 通道取口令 `wt2` 的接口（脚本化用）。
pub const WT_PATH: &str = "/wapi/zppassport/get/wt";

#[derive(Default)]
pub struct BossMock {
    /// 按路径排队的脚本应答；用完后回该路径的缺省应答。
    scripts: Mutex<HashMap<String, VecDeque<Value>>>,
    hits: Mutex<HashMap<String, u32>>,
    /// `(路径, 查询串)`，按到达顺序。
    queries: Mutex<Vec<(String, String)>>,
}

impl BossMock {
    /// `getUserInfo` 被调用的次数（登录 / 采集用例沿用）。
    pub fn hits(&self) -> u32 {
        self.hits_for(USER_INFO_PATH)
    }

    pub fn hits_for(&self, path: &str) -> u32 {
        self.hits.lock().unwrap().get(path).copied().unwrap_or(0)
    }

    /// 某路径收到的查询串（去掉前导 `?`），按到达顺序。
    pub fn queries(&self, path: &str) -> Vec<String> {
        self.queries.lock().unwrap().iter().filter(|(p, _)| p == path).map(|(_, q)| q.clone()).collect()
    }

    /// 给某路径追加一条脚本应答（排在未用完的之后）。
    pub fn push(&self, path: &str, reply: Value) {
        self.scripts.lock().unwrap().entry(path.to_owned()).or_default().push_back(reply);
    }
}

/// 该路径的缺省应答：都是「成功但无数据」的形态；没有缺省的路径为 `None`。
fn default_reply(path: &str) -> Option<Value> {
    match path {
        USER_INFO_PATH => Some(json!({ "code": 0, "zpData": { "userId": 42, "name": "张三", "token": "token-42" } })),
        FRIEND_LIST_PATH => Some(json!({ "code": 0, "zpData": { "result": [], "hasMore": false } })),
        HISTORY_PATH => Some(json!({ "code": 0, "zpData": { "messages": [] } })),
        WT_PATH => Some(json!({ "code": 0, "zpData": { "wt2": "wt2-from-wt" } })),
        _ => None,
    }
}

async fn respond(State(mock): State<Arc<BossMock>>, OriginalUri(uri): OriginalUri, RawQuery(query): RawQuery) -> (StatusCode, Json<Value>) {
    let path = uri.path().to_owned();
    let query = query.unwrap_or_default();
    *mock.hits.lock().unwrap().entry(path.clone()).or_default() += 1;
    mock.queries.lock().unwrap().push((path.clone(), query));
    let fallback = default_reply(&path);
    let scripted = mock.scripts.lock().unwrap().entry(path.clone()).or_default().pop_front();
    let (status, reply) = match scripted.or(fallback) {
        Some(reply) => {
            // 测试可用 __delay_ms 卡住指定一次响应，验证调用方的取消与绝对截止
            if let Some(delay) = reply.get("__delay_ms").and_then(Value::as_u64) {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            let status = reply.get("__status").and_then(Value::as_u64).and_then(|s| StatusCode::from_u16(u16::try_from(s).ok()?).ok());
            (status.unwrap_or(StatusCode::OK), reply)
        }
        None => (StatusCode::NOT_FOUND, json!({ "code": 404, "message": "mock 没有这个路径的脚本" })),
    };
    (status, Json(reply))
}

/// 起一个只服务 `getUserInfo` 的回环 mock；每次调用弹出一条脚本应答，用完后回缺省的 userId 42。
pub async fn spawn_boss(replies: Vec<Value>) -> (Arc<BossMock>, ZhipinClient) {
    spawn_boss_with(vec![(USER_INFO_PATH, replies)]).await
}

/// 起一个按路径脚本化的回环 mock：每个路径一条应答队列，用完回该路径缺省；未知路径 404。
pub async fn spawn_boss_with(scripts: Vec<(&str, Vec<Value>)>) -> (Arc<BossMock>, ZhipinClient) {
    let mock = Arc::new(BossMock {
        scripts: Mutex::new(scripts.into_iter().map(|(path, replies)| (path.to_owned(), replies.into())).collect()),
        ..BossMock::default()
    });
    let app = Router::new().fallback(respond).with_state(mock.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let builder = reqwest::Client::builder().timeout(Duration::from_secs(5)).connect_timeout(Duration::from_secs(1));
    (mock, ZhipinClient::from_builder(builder, base).with_retry_policy(NO_BACKOFF))
}

/// bind 后释放的回环端口：CDP 预检恒为 `Free`，预检与探测都不会碰真实 Chrome。
pub async fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

pub async fn set_setting(state: &AppState, key: &str, value: &str) {
    let (key, value) = (key.to_owned(), value.to_owned());
    let ts = bossagent_backend::util::now_iso();
    state.db.with_conn(move |c| SettingsRepo::set(c, &key, &value, &ts)).await.expect("set setting");
}

pub async fn get_setting(state: &AppState, key: &str) -> Option<String> {
    let key = key.to_owned();
    state.db.with_conn(move |c| SettingsRepo::get(c, &key)).await.expect("get setting")
}
