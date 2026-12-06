//! 会话读取与同步（PRD F-10-01 / F-10-05 / F-10-08；AC-10-3 / AC-10-25）：默认只读本地、`refresh` / `sync` 落库、内容脱敏、
//! `boss_remote_id` 不出库、Cookie 桶缺失 → `COOKIE_NOT_READY`、岗位详情 `related.conversation`、全量同步报告、
//! 外发 `pending` 行按 `text_sha256` 被认领。平台侧全部走 `common::boss_mock`，不碰真实 BOSS。

mod common;

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use bossagent_backend::conversations;
use bossagent_backend::error::ErrorCode;
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::conversations::{ALREADY_SENT, ChatMessageRepo, ConversationRepo, SOURCE_AGENT_DRAFT};
use bossagent_backend::util::sha256_hex;
use bossagent_backend::zhipin::cookies::CookieBucket;
use bossagent_backend::zhipin::history::{FRIEND_LIST_PATH, HISTORY_PATH};
use bossagent_backend::zhipin::mask::{EXCHANGE_CARD_PLACEHOLDER, NON_TEXT_PLACEHOLDER};
use common::boss_mock::{BossMock, spawn_boss_with};
use common::fake_sidecar;
use common::jobs::seed;
use common::mcp::{create_project_via_rest, rest, spawn_server, Server};
use serde_json::{json, Value};

/// `encryptBossId`：只在平台响应与库内出现，不得进入任何 REST 响应。
const BOSS_ID: &str = "B-secret-boss-7";
const WT2: &str = "wt2-secret-value";
/// 历史条目基准时间：2023-11-15T12:00:00Z（取正午，各时区本地日期一致）。
const T0: i64 = 1_700_049_600;

struct Fixture {
    _server: Server,
    state: AppState,
    project_id: i64,
    /// `j1`（`encrypt_job_id = e-j1`）。
    job_id: i64,
    /// `j5`（`encrypt_job_id = e-j5`）。
    other_job_id: i64,
    boss: Arc<BossMock>,
}

async fn setup(scripts: Vec<(&str, Vec<Value>)>) -> Fixture {
    let mut server = spawn_server().await;
    let project_id = create_project_via_rest(&server.state, "后端").await["id"].as_i64().unwrap();
    let ids = seed(&server.state, project_id).await;
    let (boss, zhipin) = spawn_boss_with(scripts).await;
    server.state.zhipin = Arc::new(zhipin);
    // 已绑定账号 42 的方向桶：历史同步据此判方向，不再请求 getUserInfo
    let mut bucket = CookieBucket::from_export(project_id, vec![fake_sidecar::cookie("wt2", WT2, None)], "now").unwrap();
    bucket.account_id = Some(42);
    server.state.cookies.put(bucket);
    let state = server.state.clone();
    Fixture { _server: server, state, project_id, job_id: ids["j1"], other_job_id: ids["j5"], boss }
}

fn friend(job: &str, boss: &str) -> Value {
    json!({
        "uid": 1001,
        "encryptBossId": boss,
        "friendSource": 1,
        "encryptJobId": job,
        "brandName": "字节跳动",
        "jobName": "Rust 开发工程师",
        "bossName": "王女士",
        "bossPosition": "HR",
    })
}

fn friend_page(items: Vec<Value>, has_more: bool) -> Value {
    json!({ "code": 0, "zpData": { "result": items, "hasMore": has_more } })
}

fn history(items: Vec<Value>) -> Value {
    json!({ "code": 0, "zpData": { "messages": items } })
}

/// 历史条目：`from` / `to` 两端 uid 加其余字段（`text` / `time` / 卡片标记）。
fn item(from: i64, to: i64, fields: Value) -> Value {
    let mut item = json!({ "from": { "uid": from }, "to": { "uid": to } });
    for (key, value) in fields.as_object().expect("object fields") {
        item[key] = value.clone();
    }
    item
}

async fn call(state: &AppState, method: Method, uri: &str) -> (StatusCode, Value) {
    rest(state, method, uri, None).await
}

#[tokio::test]
async fn local_reads_never_touch_the_platform_and_return_null_without_a_conversation() {
    let f = setup(vec![]).await;
    let base = format!("project_id={}", f.project_id);
    let (status, body) = call(&f.state, Method::GET, &format!("/api/jobs/{}/conversation?{base}", f.job_id)).await;
    assert_eq!((status, body["data"].clone()), (StatusCode::OK, Value::Null), "{body}");
    let (status, body) = call(&f.state, Method::GET, &format!("/api/conversations?{base}")).await;
    assert_eq!((status, body["data"].clone()), (StatusCode::OK, json!({ "items": [], "page": 1, "total": 0, "has_more": false })));
    let (_, body) = call(&f.state, Method::GET, &format!("/api/jobs/{}?{base}", f.job_id)).await;
    assert!(body["data"]["related"]["conversation"].is_null(), "{}", body["data"]["related"]);
    assert_eq!((f.boss.hits_for(FRIEND_LIST_PATH), f.boss.hits_for(HISTORY_PATH)), (0, 0), "默认读取不发网络");

    // 岗位不属于本方向 → 404；refresh / page / limit 非法 → 400；不存在的会话 → 404
    let (status, _) = call(&f.state, Method::GET, &format!("/api/jobs/{}/conversation?project_id={}", f.job_id, f.project_id + 1)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for bad in [format!("/api/jobs/{}/conversation?{base}&refresh=maybe", f.job_id), format!("/api/conversations?{base}&page=0"), format!("/api/conversations/1?{base}&limit=-3")] {
        let (status, body) = call(&f.state, Method::GET, &bad).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_REQUEST, Some("VALIDATION")), "{bad}: {body}");
    }
    let (status, body) = call(&f.state, Method::GET, &format!("/api/conversations/999?{base}")).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::NOT_FOUND, Some("NOT_FOUND")));
}

#[tokio::test]
async fn sync_persists_masked_history_and_never_exposes_the_boss_id() {
    let scripts = vec![
        (FRIEND_LIST_PATH, vec![friend_page(vec![friend("e-j1", BOSS_ID)], false)]),
        (
            HISTORY_PATH,
            vec![history(vec![
                item(1001, 42, json!({ "text": "你好，方便发下简历吗？我的手机 13812345678", "time": T0 })),
                item(42, 1001, json!({ "text": "您好，我对这个职位很感兴趣", "time": T0 + 100 })),
                item(1001, 42, json!({ "text": "微信号 abc_12345", "isExchangeCard": true, "time": T0 + 200 })),
                item(42, 1001, json!({ "type": 2, "time": T0 + 300 })),
                item(5, 6, json!({ "text": "别人之间的消息", "time": T0 + 400 })),
                json!("not-an-object"),
            ])],
        ),
    ];
    let f = setup(scripts).await;
    let base = format!("project_id={}", f.project_id);
    let (status, body) = call(&f.state, Method::POST, &format!("/api/jobs/{}/conversation/sync?{base}", f.job_id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = &body["data"];
    let text = data.to_string();
    assert!(!text.contains(BOSS_ID) && !text.contains("13812345678") && !text.contains("abc_12345") && !text.contains(WT2), "响应不得含 boss_remote_id / 未脱敏内容 / Cookie：{text}");
    assert!(data.get("boss_remote_id").is_none());
    assert_eq!((data["hr_name"].as_str(), data["hr_title"].as_str()), (Some("王女士"), Some("HR")));
    assert_eq!((data["job"]["id"].as_i64(), data["job"]["company"].as_str(), data["job"]["title"].as_str()), (Some(f.job_id), Some("字节跳动"), Some("Rust 开发工程师")));
    assert_eq!((data["wechat_exchange_state"].as_str(), data["greeting_sent_at"].as_str().is_none()), (Some("none"), true), "同步不写招呼时间");
    assert_eq!(f.boss.queries(HISTORY_PATH), [format!("bossId={BOSS_ID}&c=20&page=1")]);
    let messages = data["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 4, "判不出方向 / 非对象的条目跳过：{messages:?}");
    let row = |i: usize| (messages[i]["direction"].as_str(), messages[i]["content"].as_str(), messages[i]["source"].as_str());
    assert_eq!(row(0), (Some("incoming"), Some("你好，方便发下简历吗？我的手机 [redacted]"), Some("platform")));
    assert_eq!(row(1), (Some("outgoing"), Some("您好，我对这个职位很感兴趣"), Some("platform")));
    assert_eq!(messages[1]["delivery_state"], "message_verified");
    assert_eq!(row(2), (Some("incoming"), Some(EXCHANGE_CARD_PLACEHOLDER), Some("platform")));
    assert_eq!(row(3), (Some("outgoing"), Some(NON_TEXT_PLACEHOLDER), Some("platform")));
    assert!(messages[0]["sent_at"].as_str().unwrap().starts_with("2023-11-15T"), "{}", messages[0]["sent_at"]);
    assert_eq!((data["last_direction"].as_str(), data["last_message_at"].as_str().is_some()), (Some("outgoing"), true));
    assert!(messages[0]["id"].as_i64().unwrap() < messages[1]["id"].as_i64().unwrap(), "旧 → 新");

    // 库里：boss_remote_id 落库（发送时用），内容全部脱敏
    let (project_id, job_id, conversation_id) = (f.project_id, f.job_id, data["id"].as_i64().unwrap());
    let stored = f
        .state
        .db
        .with_conn(move |c| {
            let row = ConversationRepo::by_job(c, project_id, job_id)?.expect("conversation row");
            let messages = ChatMessageRepo::list(c, row.id)?;
            Ok((row, messages))
        })
        .await
        .unwrap();
    assert_eq!(stored.0.boss_remote_id.as_deref(), Some(BOSS_ID));
    assert_eq!(stored.1.len(), 4);
    assert!(stored.1.iter().all(|m| !m.content.contains("13812345678")));

    // 再次同步同一份历史：不重复插入
    f.boss.push(FRIEND_LIST_PATH, friend_page(vec![friend("e-j1", BOSS_ID)], false));
    f.boss.push(HISTORY_PATH, history(vec![item(1001, 42, json!({ "text": "你好，方便发下简历吗？我的手机 13812345678", "time": T0 }))]));
    let (status, body) = call(&f.state, Method::POST, &format!("/api/jobs/{}/conversation/sync?{base}", f.job_id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["messages"].as_array().unwrap().len(), 4, "去重后条数不变");
    assert_eq!(f.boss.hits_for(HISTORY_PATH), 2);

    // 列表与岗位详情都带上会话摘要（`last_message` 是最新一条有内容的消息）
    let (_, body) = call(&f.state, Method::GET, &format!("/api/conversations?{base}")).await;
    assert_eq!(body["data"]["total"], 1);
    let item = &body["data"]["items"][0];
    assert_eq!((item["id"].as_i64(), item["job"]["id"].as_i64(), item["hr_name"].as_str()), (Some(conversation_id), Some(f.job_id), Some("王女士")));
    assert_eq!(item["last_message"], NON_TEXT_PLACEHOLDER);
    let (_, body) = call(&f.state, Method::GET, &format!("/api/jobs/{}?{base}", f.job_id)).await;
    let related = &body["data"]["related"]["conversation"];
    assert_eq!((related["id"].as_i64(), related["last_message"].as_str()), (Some(conversation_id), Some(NON_TEXT_PLACEHOLDER)));
    assert!(related.get("boss_remote_id").is_none());
    // 详情：limit 取最近 N 条，仍按旧 → 新
    let (_, body) = call(&f.state, Method::GET, &format!("/api/conversations/{conversation_id}?{base}&limit=2")).await;
    let messages = body["data"]["messages"].as_array().unwrap();
    assert_eq!(messages.iter().map(|m| m["content"].as_str().unwrap()).collect::<Vec<_>>(), [EXCHANGE_CARD_PLACEHOLDER, NON_TEXT_PLACEHOLDER]);
}

#[tokio::test]
async fn refresh_syncs_once_and_null_when_the_platform_has_no_conversation() {
    let scripts = vec![
        (FRIEND_LIST_PATH, vec![friend_page(vec![friend("e-j1", BOSS_ID)], false)]),
        (HISTORY_PATH, vec![history(vec![item(1001, 42, json!({ "text": "在吗" }))])]),
    ];
    let f = setup(scripts).await;
    let base = format!("project_id={}", f.project_id);
    let (status, body) = call(&f.state, Method::GET, &format!("/api/jobs/{}/conversation?{base}&refresh=true", f.job_id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["messages"][0]["content"], "在吗");
    assert_eq!(f.boss.hits_for(FRIEND_LIST_PATH), 1);
    // 好友列表（缺省为空）里没有 j5 的会话 → 不建行，返回 null
    let (status, body) = call(&f.state, Method::GET, &format!("/api/jobs/{}/conversation?{base}&refresh=1", f.other_job_id)).await;
    assert_eq!((status, body["data"].clone()), (StatusCode::OK, Value::Null));
    let count = f.state.db.with_conn({ let p = f.project_id; move |c| ConversationRepo::count(c, p) }).await.unwrap();
    assert_eq!(count, 1);
    // 好友列表被截断且本地没有 → 明确报 CONVERSATION_NOT_FOUND（没找到不可信）
    for _ in 0..5 {
        f.boss.push(FRIEND_LIST_PATH, friend_page(vec![friend("e-j1", BOSS_ID)], true));
    }
    let (status, body) = call(&f.state, Method::GET, &format!("/api/jobs/{}/conversation?{base}&refresh=true", f.other_job_id)).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("CONVERSATION_NOT_FOUND")), "{body}");
}

#[tokio::test]
async fn sync_without_a_cookie_bucket_is_cookie_not_ready_and_touches_nothing() {
    let f = setup(vec![]).await;
    f.state.cookies.remove(f.project_id);
    let base = format!("project_id={}", f.project_id);
    let calls = [
        (Method::POST, format!("/api/conversations/sync?{base}")),
        (Method::POST, format!("/api/jobs/{}/conversation/sync?{base}", f.job_id)),
        (Method::GET, format!("/api/jobs/{}/conversation?{base}&refresh=true", f.job_id)),
    ];
    for (method, uri) in calls {
        let (status, body) = call(&f.state, method, &uri).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("COOKIE_NOT_READY")), "{uri}: {body}");
        assert!(!body.to_string().contains(WT2));
    }
    assert_eq!((f.boss.hits_for(FRIEND_LIST_PATH), f.boss.hits_for(HISTORY_PATH)), (0, 0));
    // 平台写前置同步同样报错（发送前必须能确认平台侧会话）
    let err = conversations::ensure_local_from_platform(&f.state, f.project_id, f.job_id).await.expect_err("no cookie");
    assert_eq!(err.code, ErrorCode::CookieNotReady);
}

#[tokio::test]
async fn sync_all_pairs_friends_with_local_jobs_and_reports_counts() {
    let scripts = vec![
        (
            FRIEND_LIST_PATH,
            vec![friend_page(vec![friend("e-j1", BOSS_ID)], true), friend_page(vec![friend("e-j5", "B-5"), friend("e-not-local", "B-x")], false)],
        ),
        (HISTORY_PATH, vec![history(vec![item(1001, 42, json!({ "text": "第一段", "time": T0 }))]), json!({ "code": 37, "message": "会话不存在" })]),
    ];
    let f = setup(scripts).await;
    let base = format!("project_id={}", f.project_id);
    let (status, body) = call(&f.state, Method::POST, &format!("/api/conversations/sync?{base}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"], json!({ "synced": 2, "created": 2, "histories": 1, "failed": 1, "truncated": false }));
    assert_eq!(f.boss.queries(FRIEND_LIST_PATH), ["page=1", "page=2"]);
    assert_eq!(f.boss.hits_for(HISTORY_PATH), 2, "本地没有的岗位不拉历史");
    // 列表：有消息的在前；历史失败的会话只有会话行
    let (_, body) = call(&f.state, Method::GET, &format!("/api/conversations?{base}")).await;
    let items = body["data"]["items"].as_array().unwrap();
    assert_eq!((body["data"]["total"].as_i64(), items.len()), (Some(2), 2));
    assert_eq!((items[0]["job"]["id"].as_i64(), items[0]["last_message"].as_str()), (Some(f.job_id), Some("第一段")));
    assert_eq!((items[1]["job"]["id"].as_i64(), items[1]["last_message"].as_str()), (Some(f.other_job_id), None));
    assert!(items.iter().all(|i| !i.to_string().contains(BOSS_ID) && !i.to_string().contains("B-5")));
    // 再次全量同步：会话行已存在，不再新建；这次历史走缺省（空）
    f.boss.push(FRIEND_LIST_PATH, friend_page(vec![friend("e-j1", BOSS_ID)], false));
    let (_, body) = call(&f.state, Method::POST, &format!("/api/conversations/sync?{base}")).await;
    assert_eq!(body["data"], json!({ "synced": 1, "created": 0, "histories": 1, "failed": 0, "truncated": false }));
    // 审计：两次全量同步各一条
    let (_, body) = call(&f.state, Method::GET, &format!("/api/audit?{base}&limit=20")).await;
    let actions: Vec<&str> = body["data"]["items"].as_array().unwrap().iter().map(|a| a["action"].as_str().unwrap()).collect();
    assert_eq!(actions.iter().filter(|a| **a == "conversation.sync_all").count(), 2, "{actions:?}");
}

#[tokio::test]
async fn history_sync_claims_a_pending_outgoing_row_by_text_hash_instead_of_duplicating() {
    let scripts = vec![(FRIEND_LIST_PATH, vec![friend_page(vec![friend("e-j1", BOSS_ID)], false)])];
    let f = setup(scripts).await;
    let base = format!("project_id={}", f.project_id);
    // 平台写前置同步：平台有会话 → 本地建行（历史为缺省空）
    let row = conversations::ensure_local_from_platform(&f.state, f.project_id, f.job_id).await.expect("platform conversation");
    assert_eq!(row.boss_remote_id.as_deref(), Some(BOSS_ID));
    // 平台写执行器留下的 pending 行（原文只以哈希形式入库）
    let hash = sha256_hex("您好，我对这个职位很感兴趣".as_bytes());
    let (conversation_id, inserted_hash) = (row.id, hash.clone());
    f.state.db.with_conn(move |c| ChatMessageRepo::insert_outgoing(c, conversation_id, SOURCE_AGENT_DRAFT, "conf-1", &inserted_hash)).await.unwrap();
    let (_, body) = call(&f.state, Method::GET, &format!("/api/jobs/{}/conversation?{base}", f.job_id)).await;
    assert_eq!((body["data"]["messages"].as_array().unwrap().len(), body["data"]["last_message"].as_str()), (1, None), "pending 行没有预览");

    // 平台历史里出现同一句话 → 认领该行（补内容与时间、置为 message_verified），不再插入
    f.boss.push(FRIEND_LIST_PATH, friend_page(vec![friend("e-j1", BOSS_ID)], false));
    f.boss.push(HISTORY_PATH, history(vec![item(42, 1001, json!({ "text": "您好，我对这个职位很感兴趣", "time": T0 + 100 }))]));
    let (status, body) = call(&f.state, Method::POST, &format!("/api/jobs/{}/conversation/sync?{base}", f.job_id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let messages = body["data"]["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1, "认领而非重复插入：{messages:?}");
    assert_eq!((messages[0]["content"].as_str(), messages[0]["delivery_state"].as_str(), messages[0]["sent_at"].as_str().is_some()), (Some("您好，我对这个职位很感兴趣"), Some("message_verified"), true));
    assert_eq!((body["data"]["last_direction"].as_str(), body["data"]["last_message_at"].as_str().is_some()), (Some("outgoing"), true));
    let claimed = f.state.db.with_conn(move |c| ChatMessageRepo::by_confirmation(c, "conf-1")).await.unwrap().expect("row");
    assert_eq!((claimed.delivery_state.as_str(), claimed.content.as_str(), claimed.text_sha256.as_deref()), ("message_verified", "您好，我对这个职位很感兴趣", Some(hash.as_str())));

    // 平台侧没有会话、本地也没有 → CONVERSATION_NOT_FOUND；本地有则返回本地行
    let err = conversations::ensure_local_from_platform(&f.state, f.project_id, f.other_job_id).await.expect_err("no conversation");
    assert_eq!(err.code, ErrorCode::ConversationNotFound);
    let local = conversations::ensure_local_from_platform(&f.state, f.project_id, f.job_id).await.expect("local row");
    assert_eq!(local.id, row.id);
}

#[tokio::test]
async fn history_claims_an_already_sent_row_instead_of_inserting_a_duplicate() {
    let scripts = vec![(FRIEND_LIST_PATH, vec![friend_page(vec![friend("e-j1", BOSS_ID)], false)])];
    let f = setup(scripts).await;
    let base = format!("project_id={}", f.project_id);
    let row = conversations::ensure_local_from_platform(&f.state, f.project_id, f.job_id).await.expect("platform conversation");
    let text = "这句已经在防重窗口里发过";
    let hash = sha256_hex(text.as_bytes());
    let (conversation_id, inserted_hash) = (row.id, hash.clone());
    let local_id = f
        .state
        .db
        .with_conn(move |c| {
            let id = ChatMessageRepo::insert_outgoing(c, conversation_id, SOURCE_AGENT_DRAFT, "conf-already", &inserted_hash)?;
            ChatMessageRepo::update_delivery(c, id, ALREADY_SENT, None, None)?;
            Ok(id)
        })
        .await
        .unwrap();

    f.boss.push(FRIEND_LIST_PATH, friend_page(vec![friend("e-j1", BOSS_ID)], false));
    f.boss.push(HISTORY_PATH, history(vec![item(42, 1001, json!({ "text": text, "time": T0 + 100 }))]));
    let (status, body) = call(&f.state, Method::POST, &format!("/api/jobs/{}/conversation/sync?{base}", f.job_id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let messages = body["data"]["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1, "already_sent 原行被认领，不新增 platform 副本：{messages:?}");
    assert_eq!((messages[0]["id"].as_i64(), messages[0]["delivery_state"].as_str(), messages[0]["content"].as_str()), (Some(local_id), Some("message_verified"), Some(text)));
    let claimed = f.state.db.with_conn(move |c| ChatMessageRepo::by_confirmation(c, "conf-already")).await.unwrap().unwrap();
    assert_eq!((claimed.id, claimed.delivery_state.as_str(), claimed.text_sha256.as_deref()), (local_id, "message_verified", Some(hash.as_str())));
    assert!(claimed.sent_at.is_some(), "补回平台时间");
}
