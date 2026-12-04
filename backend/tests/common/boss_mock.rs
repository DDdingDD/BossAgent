//! BOSS wapi mock：`getUserInfo` 按脚本应答（缺省 `userId 42`），返回可直接注入 `AppState.zhipin` 的客户端（不重试）。
//! 另含登录 / 采集测试共用的装配小工具：bind 后释放的回环端口、设置键写入。
#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::{Json, Router};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::settings::SettingsRepo;
use bossagent_backend::zhipin::http::{RetryPolicy, ZhipinClient};
use bossagent_backend::zhipin::user::USER_INFO_PATH;
use serde_json::{json, Value};
use tokio::net::TcpListener;

/// 测试不重试：行为可预期，且 429 / 5xx 剧本不会被重试掩盖。
pub const NO_BACKOFF: RetryPolicy = RetryPolicy { max_retries: 3, backoff_ms: [0, 0, 0], jitter_ms: 0 };

#[derive(Default)]
pub struct BossMock {
    replies: Mutex<VecDeque<Value>>,
    hits: Mutex<u32>,
}

impl BossMock {
    /// `getUserInfo` 被调用的次数。
    pub fn hits(&self) -> u32 {
        *self.hits.lock().unwrap()
    }
}

async fn user_info(State(mock): State<Arc<BossMock>>) -> Json<Value> {
    *mock.hits.lock().unwrap() += 1;
    let reply = mock.replies.lock().unwrap().pop_front().unwrap_or_else(|| json!({ "code": 0, "zpData": { "userId": 42, "name": "张三" } }));
    // 测试可用 __delay_ms 卡住指定一次响应，验证调用方的取消与绝对截止。
    if let Some(delay) = reply.get("__delay_ms").and_then(Value::as_u64) {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    Json(reply)
}

/// 起一个只服务 `getUserInfo` 的回环 mock；每次调用弹出一条脚本应答，用完后回缺省的 userId 42。
pub async fn spawn_boss(replies: Vec<Value>) -> (Arc<BossMock>, ZhipinClient) {
    let mock = Arc::new(BossMock { replies: Mutex::new(replies.into()), hits: Mutex::new(0) });
    let app = Router::new().route(USER_INFO_PATH, axum::routing::get(user_info)).with_state(mock.clone());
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
