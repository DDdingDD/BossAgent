//! `GET /api/jobs/filters/meta`（PRD F-02-06 / ARCH §9.2）：在线归一化 + 12 h 缓存 · 强制刷新 · 部分失败 → `partial` ·
//! 全部失败 → 过期缓存（`stale`）或内置兜底（`fallback`）· 永远 200。三个公共接口用脚本化 mock 顶替
//! `state.zhipin`，测试不访问真实 BOSS。

mod common;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{OriginalUri, State};
use axum::http::{Method, StatusCode};
use axum::{Json, Router};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::settings::SettingsRepo;
use bossagent_backend::test_support::make_state;
use bossagent_backend::util::iso_at;
use bossagent_backend::zhipin::cities::CITIES;
use bossagent_backend::zhipin::filters::{builtin_fields, KEY_FILTERS_META_AT, KEY_FILTERS_META_JSON, URL_CONDITIONS, URL_INDUSTRY, URL_POSITION};
use bossagent_backend::zhipin::http::ZhipinClient;
use common::boss_mock::{get_setting, set_setting, NO_BACKOFF};
use common::mcp::{bind, rest, serve, Server, TOKEN};
use serde_json::{json, Value};

/// 脚本应答：`Ok` 回 200 + JSON；`Status` 回该状态码。
#[derive(Clone)]
enum Reply {
    Ok(Value),
    Status(u16),
}

const PATHS: [&str; 3] = [URL_CONDITIONS, URL_POSITION, URL_INDUSTRY];

#[derive(Default)]
struct Mock {
    replies: Mutex<HashMap<&'static str, VecDeque<Reply>>>,
    hits: Mutex<HashMap<&'static str, u32>>,
}

impl Mock {
    fn hits(&self, path: &str) -> u32 {
        *self.hits.lock().unwrap().get(path).unwrap_or(&0)
    }
}

/// 全部接口 5xx：首试 + 3 次重试都要失败（每个接口 4 条）。
fn three_fail() -> HashMap<&'static str, VecDeque<Reply>> {
    PATHS.iter().map(|p| (*p, VecDeque::from(vec![Reply::Status(500); 4]))).collect()
}

/// 缺省剧本：三个接口都成功（含嵌套职位树 / 行业树 / 数字与字符串混用的 code）。
fn ok_payload(path: &str) -> Value {
    match path {
        URL_CONDITIONS => json!({
            "code": 0, "zpData": {
                "jobTypeList": [{ "code": 1901, "name": "全职" }, { "code": "1903", "name": "兼职" }, { "code": "0", "name": "不限" }],
                "salaryList": [{ "code": 402, "name": "3K以下" }, { "code": 0, "name": "不限" }],
                "experienceList": [{ "code": 105, "name": "3-5年" }],
                "degreeList": [{ "code": 203, "name": "本科" }],
                "scaleList": [{ "code": 303, "name": "100-499人" }],
                "stageList": [{ "code": 808, "name": "不需要融资" }],
            }
        }),
        URL_POSITION => json!({
            "code": 0, "zpData": [
                { "code": 100000, "name": "技术", "subLevelModelList": [
                    { "code": 100101, "name": "后端开发", "subLevelModelList": [{ "code": 100102, "name": "Java" }] },
                    { "code": 100200, "name": "测试" },
                ] },
                { "code": 200000, "name": "产品" },
            ]
        }),
        URL_INDUSTRY => json!({ "code": 0, "zpData": [{ "code": 1, "name": "互联网", "subLevelModelList": [{ "code": 11, "name": "电子商务" }] }] }),
        _ => json!({ "code": 404 }),
    }
}

async fn handler(State(mock): State<Arc<Mock>>, OriginalUri(uri): OriginalUri) -> (StatusCode, Json<Value>) {
    let path = uri.path().to_owned();
    let key = [URL_CONDITIONS, URL_POSITION, URL_INDUSTRY].into_iter().find(|p| *p == path).unwrap_or(URL_CONDITIONS);
    *mock.hits.lock().unwrap().entry(key).or_default() += 1;
    let reply = mock.replies.lock().unwrap().get_mut(key).and_then(VecDeque::pop_front).unwrap_or_else(|| Reply::Ok(ok_payload(key)));
    match reply {
        Reply::Ok(v) => (StatusCode::OK, Json(v)),
        Reply::Status(s) => (StatusCode::from_u16(s).unwrap(), Json(json!({ "code": s, "message": "boom" }))),
    }
}

/// 装配：mock 顶替 `state.zhipin`（必须在 `serve()` 之前注入）。
async fn spawn_filters_server(replies: Vec<(&'static str, Vec<Reply>)>) -> (Server, Arc<Mock>) {
    let mock = Arc::new(Mock {
        replies: Mutex::new(replies.into_iter().map(|(p, v)| (p, VecDeque::from(v))).collect()),
        hits: Mutex::new(HashMap::new()),
    });
    let app = Router::new().fallback(handler).with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let builder = reqwest::Client::builder().timeout(Duration::from_secs(5)).connect_timeout(Duration::from_secs(1));
    let client = ZhipinClient::from_builder(builder, base).with_retry_policy(NO_BACKOFF);

    let dir = tempfile::tempdir().unwrap();
    let (listener, port) = bind().await;
    let mut state = make_state(dir.path(), Some(TOKEN), Some(5173), port);
    state.zhipin = Arc::new(client);
    (serve(dir, state, listener), mock)
}

async fn meta(state: &AppState, query: &str) -> Value {
    let (status, body) = rest(state, Method::GET, &format!("/api/jobs/filters/meta{query}"), None).await;
    assert_eq!(status, StatusCode::OK, "{query}: {body}");
    assert_eq!(body["ok"], true, "{body}");
    body["data"].clone()
}

/// `(source, cached, stale)`；字段缺失或类型不符会 panic，避免断言被 `Value` 比较悄悄放过。
fn state(data: &Value) -> (Option<&str>, bool, bool) {
    (data["source"].as_str(), data["cached"].as_bool().unwrap(), data["stale"].as_bool().unwrap())
}

#[tokio::test]
async fn online_fetch_merges_builtin_and_caches_for_twelve_hours() {
    let (st, mock) = spawn_filters_server(vec![]).await;
    let data = meta(&st.state, "").await;
    assert_eq!(state(&data), (Some("boss"), false, false));
    assert!(data["fetched_at"].as_str().is_some());
    assert_eq!((mock.hits(URL_CONDITIONS), mock.hits(URL_POSITION), mock.hits(URL_INDUSTRY)), (1, 1, 1));

    // 在线选项覆盖内置（label 不变）；城市码表随行
    let fields = &data["fields"];
    assert_eq!(fields["jobType"]["options"], json!([{ "value": "1901", "label": "全职" }, { "value": "1903", "label": "兼职" }, { "value": "", "label": "不限" }]));
    assert_eq!(fields["salary"]["label"], "薪资待遇");
    assert_eq!(fields["salary"]["options"], json!([{ "value": "402", "label": "3K以下" }, { "value": "", "label": "不限" }]));
    assert_eq!(fields["experience"]["options"], json!([{ "value": "105", "label": "3-5年" }]));
    assert_eq!(fields["degree"]["options"], json!([{ "value": "203", "label": "本科" }]));
    assert_eq!(
        fields["position"]["options"],
        json!([
            { "value": "", "label": "不限" },
            { "value": "100102", "label": "技术 / 后端开发 / Java", "group": "技术" },
            { "value": "100200", "label": "技术 / 测试", "group": "技术" },
            { "value": "200000", "label": "产品", "group": "产品" },
        ])
    );
    assert_eq!(fields["industry"]["options"], json!([{ "value": "", "label": "不限" }, { "value": "11", "label": "互联网 / 电子商务", "group": "互联网" }]));
    assert_eq!(data["cities"].as_array().unwrap().len(), CITIES.len());
    assert_eq!(fields.as_object().unwrap().len(), 8);

    // 缓存落盘（两个服务端维护键）
    let cached: Value = serde_json::from_str(&get_setting(&st.state, KEY_FILTERS_META_JSON).await.unwrap()).unwrap();
    assert_eq!(cached["source"], "boss");
    assert_eq!(cached["fields"], *fields);
    let at = get_setting(&st.state, KEY_FILTERS_META_AT).await.unwrap();
    assert_eq!(data["fetched_at"].as_str(), Some(at.as_str()));
    // 经 PUT /settings 改不动，也不出现在设置页里
    let (status, _) = rest(&st.state, Method::PUT, "/api/settings", Some(&json!({ KEY_FILTERS_META_JSON: "x" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, settings) = rest(&st.state, Method::GET, "/api/settings", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(settings["data"].get(KEY_FILTERS_META_JSON).is_none() && settings["data"].get(KEY_FILTERS_META_AT).is_none());

    // 12 h 内再取：走缓存，不打网络
    let again = meta(&st.state, "").await;
    assert_eq!(state(&again), (Some("boss"), true, false));
    assert_eq!(again["fetched_at"].as_str(), Some(at.as_str()));
    assert_eq!(again["fields"], *fields);
    assert_eq!((mock.hits(URL_CONDITIONS), mock.hits(URL_POSITION), mock.hits(URL_INDUSTRY)), (1, 1, 1));

    // refresh=1：强制刷新并重写缓存
    let refreshed = meta(&st.state, "?refresh=1").await;
    assert_eq!(state(&refreshed), (Some("boss"), false, false));
    assert_eq!((mock.hits(URL_CONDITIONS), mock.hits(URL_POSITION), mock.hits(URL_INDUSTRY)), (2, 2, 2));
    assert_eq!(get_setting(&st.state, KEY_FILTERS_META_AT).await.unwrap(), refreshed["fetched_at"].as_str().unwrap());
}

#[tokio::test]
async fn partial_failure_and_fallback_paths_always_return_200() {
    let (st, mock) = spawn_filters_server(vec![
        (URL_CONDITIONS, vec![Reply::Status(500); 4]), // 可重试：首试 + 3 次重试
        (URL_POSITION, vec![]),                         // 成功
        (URL_INDUSTRY, vec![Reply::Status(404)]),       // 4xx 不重试
    ])
    .await;
    let data = meta(&st.state, "").await;
    assert_eq!(state(&data), (Some("partial"), false, false));
    assert_eq!((mock.hits(URL_CONDITIONS), mock.hits(URL_POSITION), mock.hits(URL_INDUSTRY)), (4, 1, 1));
    let builtin = builtin_fields();
    // 失败的接口保持内置选项；成功的已替换
    assert_eq!(data["fields"]["salary"]["options"], builtin["salary"]["options"]);
    assert_eq!(data["fields"]["industry"]["options"], builtin["industry"]["options"]);
    assert_eq!(data["fields"]["position"]["options"].as_array().unwrap().len(), 4);
    let cached: Value = serde_json::from_str(&get_setting(&st.state, KEY_FILTERS_META_JSON).await.unwrap()).unwrap();
    assert_eq!(cached["source"], "partial");
    let partial_fetched_at = get_setting(&st.state, KEY_FILTERS_META_AT).await.unwrap();

    // 全部失败 + 强制刷新：返回缓存并标 stale，缓存不被覆盖
    *mock.replies.lock().unwrap() = three_fail();
    let hits_before = mock.hits(URL_POSITION);
    let data = meta(&st.state, "?refresh=1").await;
    assert_eq!(state(&data), (Some("partial"), true, true));
    assert_eq!(data["fetched_at"].as_str(), Some(partial_fetched_at.as_str()));
    assert_eq!(data["fields"]["position"]["options"].as_array().unwrap().len(), 4);
    assert_eq!(mock.hits(URL_POSITION) - hits_before, 4, "5xx 首试 + 3 次重试");
    assert_eq!(get_setting(&st.state, KEY_FILTERS_META_AT).await.unwrap(), partial_fetched_at);

    // 缓存已过期（25 h 前）且不强制刷新：先尝试网络，仍全部失败 → 继续用过期缓存
    let stale_at = iso_at(time::OffsetDateTime::now_utc() - time::Duration::hours(25));
    set_setting(&st.state, KEY_FILTERS_META_AT, &stale_at).await;
    *mock.replies.lock().unwrap() = three_fail();
    let hits_before = mock.hits(URL_INDUSTRY);
    let data = meta(&st.state, "").await;
    assert_eq!(state(&data), (Some("partial"), true, true));
    assert_eq!(data["fetched_at"].as_str(), Some(stale_at.as_str()));
    assert_eq!(mock.hits(URL_INDUSTRY) - hits_before, 4, "过期缓存应触发在线刷新");

    // 过期 + 网络恢复 → 刷新成功写回缓存
    *mock.replies.lock().unwrap() = HashMap::new();
    let data = meta(&st.state, "").await;
    assert_eq!(state(&data), (Some("boss"), false, false));
    assert_eq!(data["fields"]["jobType"]["options"].as_array().unwrap().len(), 3);
    assert_ne!(get_setting(&st.state, KEY_FILTERS_META_AT).await.unwrap(), stale_at);

    // 没有缓存 + 全部失败 → 内置兜底，且不把兜底写进缓存
    let keys = vec![KEY_FILTERS_META_JSON.to_owned(), KEY_FILTERS_META_AT.to_owned()];
    st.state
        .db
        .with_conn(move |c| {
            for k in &keys {
                SettingsRepo::delete(c, k)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    *mock.replies.lock().unwrap() = three_fail();
    let data = meta(&st.state, "").await;
    assert_eq!((state(&data), &data["fetched_at"]), ((Some("fallback"), false, false), &Value::Null));
    assert_eq!(data["fields"], builtin_fields());
    assert_eq!(data["cities"].as_array().unwrap().len(), CITIES.len());
    assert!(get_setting(&st.state, KEY_FILTERS_META_JSON).await.is_none());
    assert!(get_setting(&st.state, KEY_FILTERS_META_AT).await.is_none());

    // 畸形缓存（非 JSON）按没有缓存处理 → 仍全部失败 → 兜底
    set_setting(&st.state, KEY_FILTERS_META_JSON, "not json").await;
    *mock.replies.lock().unwrap() = three_fail();
    let data = meta(&st.state, "").await;
    assert_eq!(data["source"], "fallback");
    // 来源非法的缓存值不会被当成来源
    set_setting(&st.state, KEY_FILTERS_META_JSON, "{\"source\":\"weird\",\"fields\":{}}").await;
    *mock.replies.lock().unwrap() = three_fail();
    let data = meta(&st.state, "").await;
    assert_eq!(data["source"], "fallback");
}
