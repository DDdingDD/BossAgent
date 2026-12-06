//! 「待核对」REST（PRD F-10-09 / AC-10-21；ARCH §9.2、§10.7）：`GET /api/attempts` 新 → 旧、可按状态过滤、方向隔离、只暴露安全字段；
//! `POST /api/attempts/:id/resolve` 只接受待核对的尝试——`not_sent` 精确退还这条尝试的预占并把外发行标为未发送，
//! `verified` 按动作回填会话（招呼时间 / 最近消息）。平台侧只读（补录为已发送后的刷新）。

mod common;

use axum::http::{Method, StatusCode};
use bossagent_backend::messaging::WriteAction;
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::attempts::{COMPLETED, NEEDS_REVIEW, RELEASED, RESERVED, RESULT_NOT_SENT, RESULT_VERIFIED};
use bossagent_backend::storage::repos::conversations::{
    ChatMessageRepo, ConversationRepo, MESSAGE_VERIFIED, NOT_SENT, OUTGOING, UNVERIFIED, WECHAT_ALREADY_EXCHANGED, WECHAT_NONE,
};
use bossagent_backend::tasks::events::KIND_ATTEMPT_UPDATE;
use bossagent_backend::zhipin::history::{FRIEND_LIST_PATH, HISTORY_PATH};
use bossagent_backend::zhipin::throttle::KEY_LAST_SEND_TS;
use common::mcp::rest;
use common::mqtt_mock::MqttScript;
use common::writes::{attempt_any, audit, chat_rows, conversation, detail_of, second_project, seed_attempt, setting, setup, Seed, SeedSpec};
use serde_json::{json, Value};

fn spec(project_id: i64, job_id: i64, action: WriteAction, seed: Seed, conversation: bool, pending_message: bool) -> SeedSpec {
    SeedSpec { project_id, job_id, action, seed, conversation, pending_message }
}

fn ids_of(body: &Value) -> Vec<i64> {
    body["data"]["items"].as_array().expect("items").iter().map(|item| item["id"].as_i64().expect("id")).collect()
}

async fn resolve(state: &AppState, project_id: i64, id: i64, result: &str) -> (StatusCode, Value) {
    rest(state, Method::POST, &format!("/api/attempts/{id}/resolve?project_id={project_id}"), Some(&json!({ "result": result }))).await
}

#[tokio::test]
async fn the_review_list_is_project_scoped_and_resolve_closes_only_pending_reviews() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let (pid, ids) = (f.project_id, &f.ids);
    let (other, other_ids) = second_project(&st).await;
    let attempted_ts = time::OffsetDateTime::now_utc().unix_timestamp() - 30;
    let attempted_text = attempted_ts.to_string();

    // a：核验没走完且占着发送间隔的消息；b / c：核验没走完但没扣额度的消息 / 招呼；d：已终结；e：仍在预占；g：另一个方向的待核对
    let a = seed_attempt(&st, spec(pid, ids["j1"], WriteAction::SendMessage, Seed::Review { throttle_ts: Some(attempted_ts) }, true, true)).await;
    let b = seed_attempt(&st, spec(pid, ids["j4"], WriteAction::SendMessage, Seed::Review { throttle_ts: None }, true, true)).await;
    let c = seed_attempt(&st, spec(pid, ids["j5"], WriteAction::SendGreeting, Seed::Review { throttle_ts: None }, true, false)).await;
    let d = seed_attempt(
        &st,
        spec(pid, ids["j6"], WriteAction::SendGreeting, Seed::Finished { status: COMPLETED, result: Some(RESULT_VERIFIED), error_code: None }, false, false),
    )
    .await;
    let e = seed_attempt(&st, spec(pid, ids["j3"], WriteAction::SendMessage, Seed::Reserved, true, true)).await;
    let g = seed_attempt(&st, spec(other, other_ids["j1"], WriteAction::SendMessage, Seed::Review { throttle_ts: None }, true, true)).await;
    assert_eq!(setting(&st, KEY_LAST_SEND_TS).await.as_deref(), Some(attempted_text.as_str()));

    // 列表：新 → 旧、只含当前方向（project_id 缺省即当前方向），字段只有视图列（无正文哈希 / 平台标识 / 预占详情）
    let (status, body) = rest(&st, Method::GET, &format!("/api/attempts?project_id={pid}"), None).await;
    assert_eq!((status, ids_of(&body).as_slice()), (StatusCode::OK, &[e, d, c, b, a][..]));
    let (status, defaulted) = rest(&st, Method::GET, "/api/attempts", None).await;
    assert_eq!((status, ids_of(&defaulted).as_slice()), (StatusCode::OK, &[e, d, c, b, a][..]), "project_id 缺省取当前方向");
    let item = &body["data"]["items"][0];
    let mut keys: Vec<&str> = item.as_object().expect("object").keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["action", "attempt_point", "attempted_at", "channel", "company", "error_code", "finished_at", "id", "job_id", "job_title", "project_id", "reserved_at", "result", "status"]
    );
    assert_eq!(
        (item["status"].as_str(), item["result"].clone(), item["action"].as_str(), item["channel"].as_str(), item["job_id"].as_i64(), item["project_id"].as_i64()),
        (Some(RESERVED), json!(null), Some("send_message"), Some("mqtt"), Some(ids["j3"]), Some(pid))
    );
    assert!(item["job_title"].as_str().is_some_and(|t| !t.is_empty()) && item["company"].as_str().is_some_and(|t| !t.is_empty()), "{item}");
    assert!(item["reserved_at"].as_str().is_some() && item["attempted_at"].is_null() && item["finished_at"].is_null());

    // 按状态过滤；非法状态 → 400；方向隔离
    let (status, body) = rest(&st, Method::GET, &format!("/api/attempts?project_id={pid}&status=needs_manual_review"), None).await;
    assert_eq!((status, ids_of(&body).as_slice()), (StatusCode::OK, &[c, b, a][..]));
    let (status, body) = rest(&st, Method::GET, &format!("/api/attempts?project_id={pid}&status=bogus"), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["message"].as_str().unwrap().contains("status 必须是"));
    let (status, body) = rest(&st, Method::GET, &format!("/api/attempts?project_id={other}&status=needs_manual_review"), None).await;
    assert_eq!((status, ids_of(&body).as_slice()), (StatusCode::OK, &[g][..]));

    // 补录「未发送」：外发行 → not_sent，只退还这条尝试写入的发送间隔，审计 + 事件
    let mut rx = st.task_events.subscribe();
    let (status, body) = resolve(&st, pid, a, "not_sent").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["data"]["id"].as_i64(), body["data"]["status"].as_str(), body["data"]["result"].as_str(), body["data"]["error_code"].clone()),
        (Some(a), Some(COMPLETED), Some(RESULT_NOT_SENT), json!(null))
    );
    let row = attempt_any(&st, a).await;
    assert_eq!((row.detail_json["resolved"].as_str(), row.detail_json["resolved_at"].is_string()), (Some(RESULT_NOT_SENT), true));
    let chats = chat_rows(&st, pid, ids["j1"]).await;
    assert_eq!((chats.len(), chats[0].delivery_state.as_str(), chats[0].sent_at.is_none()), (1, NOT_SENT, true));
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none(), "未发送：退还这条尝试占用的发送间隔");
    let rows = audit(&st, "attempt.resolve").await;
    let target = format!("attempt:{a}");
    assert_eq!((rows.len(), rows[0].target.as_deref(), rows[0].project_id, rows[0].result.as_str()), (1, Some(target.as_str()), Some(pid), RESULT_NOT_SENT));
    assert_eq!(detail_of(&rows[0]), json!({ "action": "send_message", "job_id": ids["j1"], "result": RESULT_NOT_SENT, "attempt_point": "message_publish" }));
    let event = common::next_task_event(&mut rx, KIND_ATTEMPT_UPDATE).await;
    assert_eq!(
        (event.project_id, event.status.as_deref(), event.payload["id"].as_i64(), event.payload["result"].as_str()),
        (Some(pid), Some(COMPLETED), Some(a), Some(RESULT_NOT_SENT))
    );

    // 补录「已发送」：消息行按尝试时刻标为已核验，会话最近消息 = 这条消息
    let b_at = attempt_any(&st, b).await.attempted_at.expect("attempted_at");
    let (status, body) = resolve(&st, pid, b, "verified").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["status"].as_str(), body["data"]["result"].as_str()), (Some(COMPLETED), Some(RESULT_VERIFIED)));
    let chats = chat_rows(&st, pid, ids["j4"]).await;
    assert_eq!((chats[0].delivery_state.as_str(), chats[0].sent_at.as_deref()), (MESSAGE_VERIFIED, Some(b_at.as_str())));
    let stored = conversation(&st, pid, ids["j4"]).await.expect("conversation");
    assert_eq!((stored.last_direction.as_deref(), stored.last_message_at.as_deref()), (Some(OUTGOING), Some(b_at.as_str())), "已补录的消息仍是最近一条");

    // 招呼补录「已发送」：会话标记已招呼
    let c_at = attempt_any(&st, c).await.attempted_at.expect("attempted_at");
    let (status, body) = resolve(&st, pid, c, "verified").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored = conversation(&st, pid, ids["j5"]).await.expect("conversation");
    assert_eq!(stored.greeting_sent_at.as_deref(), Some(c_at.as_str()));
    assert!(chat_rows(&st, pid, ids["j5"]).await.is_empty(), "招呼不产生聊天行");
    assert_eq!((f.boss.hits_for(FRIEND_LIST_PATH), f.boss.hits_for(HISTORY_PATH)), (2, 0), "补录为已发送后各刷新一次，只读");

    // 只有待核对的尝试可补录（已终结 / 仍在预占 / 刚补录过的都拒绝）；结果只接受两个值；方向外的 id → 404
    for id in [d, e, a, b, c] {
        let (status, body) = resolve(&st, pid, id, "not_sent").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "attempt {id}：{body}");
        assert!(body["message"].as_str().unwrap().contains("只有待核对的尝试"), "{body}");
    }
    let (status, body) = resolve(&st, pid, a, "bogus").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["message"].as_str().unwrap().contains("result 必须是"), "{body}");
    for id in [g, 9999] {
        let (status, body) = resolve(&st, pid, id, "verified").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "attempt {id}：{body}");
    }
    assert_eq!(audit(&st, "attempt.resolve").await.len(), 3, "被拒绝的补录不写审计");

    // 待核对列表清空；另一个方向的不受影响
    let (_, body) = rest(&st, Method::GET, &format!("/api/attempts?project_id={pid}&status=needs_manual_review"), None).await;
    assert!(ids_of(&body).is_empty());
    let (_, body) = rest(&st, Method::GET, &format!("/api/attempts?project_id={other}&status=needs_manual_review"), None).await;
    assert_eq!(ids_of(&body), [g]);
    assert_eq!(attempt_any(&st, g).await.status, NEEDS_REVIEW);
}

#[tokio::test]
async fn not_sent_cannot_override_a_message_already_verified_by_platform_history() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let attempted_ts = time::OffsetDateTime::now_utc().unix_timestamp() - 30;
    let attempted_text = attempted_ts.to_string();
    let id = seed_attempt(
        &st,
        spec(f.project_id, f.job_id, WriteAction::SendMessage, Seed::Review { throttle_ts: Some(attempted_ts) }, true, true),
    )
    .await;
    let message = chat_rows(&st, f.project_id, f.job_id).await.remove(0);
    let platform_at = "2026-12-06T10:00:00Z";
    st.db
        .with_conn(move |c| ChatMessageRepo::update_delivery(c, message.id, MESSAGE_VERIFIED, Some("平台已核验内容"), Some(platform_at)))
        .await
        .unwrap();

    let (status, body) = resolve(&st, f.project_id, id, "not_sent").await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("REV_CONFLICT")), "{body}");
    let attempt = attempt_any(&st, id).await;
    assert_eq!((attempt.status.as_str(), attempt.result.as_deref()), (NEEDS_REVIEW, Some("unverified")), "冲突不终结尝试");
    let messages = chat_rows(&st, f.project_id, f.job_id).await;
    assert_eq!(
        (messages[0].delivery_state.as_str(), messages[0].content.as_str(), messages[0].sent_at.as_deref()),
        (MESSAGE_VERIFIED, "平台已核验内容", Some(platform_at))
    );
    assert_eq!(setting(&st, KEY_LAST_SEND_TS).await.as_deref(), Some(attempted_text.as_str()), "冲突不退款");
    assert!(audit(&st, "attempt.resolve").await.is_empty(), "被拒绝的补录不写审计");
}

#[tokio::test]
async fn resolving_an_old_exchange_as_not_sent_preserves_a_newer_attempt() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let old = seed_attempt(&st, spec(f.project_id, f.job_id, WriteAction::ExchangeWechat, Seed::Review { throttle_ts: None }, true, false)).await;
    let newer = seed_attempt(&st, spec(f.project_id, f.job_id, WriteAction::ExchangeWechat, Seed::Review { throttle_ts: None }, true, false)).await;
    let conversation_id = conversation(&st, f.project_id, f.job_id).await.unwrap().id;
    st.db.with_conn(move |c| ConversationRepo::set_wechat_state(c, conversation_id, UNVERIFIED, "2026-12-06T10:00:00Z")).await.unwrap();

    let (status, body) = resolve(&st, f.project_id, old, "not_sent").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(attempt_any(&st, old).await.status, COMPLETED, "旧尝试仍可正常终结");
    assert_eq!(attempt_any(&st, newer).await.status, NEEDS_REVIEW, "旧补录不碰新尝试");
    let stored = conversation(&st, f.project_id, f.job_id).await.unwrap();
    assert_eq!(stored.wechat_exchange_state, UNVERIFIED, "较新的待核对标记不能被旧补录清除");

    let (status, body) = resolve(&st, f.project_id, newer, "not_sent").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored = conversation(&st, f.project_id, f.job_id).await.unwrap();
    assert_eq!((stored.wechat_exchange_state.as_str(), stored.wechat_exchanged_at.as_deref()), (WECHAT_NONE, None), "最新尝试撤回自己的 unverified");
}

#[tokio::test]
async fn a_newer_released_exchange_does_not_block_cleanup_of_an_old_unverified_state() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let old = seed_attempt(&st, spec(f.project_id, f.job_id, WriteAction::ExchangeWechat, Seed::Review { throttle_ts: None }, true, false)).await;
    let newer = seed_attempt(
        &st,
        spec(
            f.project_id,
            f.job_id,
            WriteAction::ExchangeWechat,
            Seed::Finished { status: RELEASED, result: None, error_code: Some("BROWSER_BUSY") },
            true,
            false,
        ),
    )
    .await;
    let conversation_id = conversation(&st, f.project_id, f.job_id).await.unwrap().id;
    st.db.with_conn(move |c| ConversationRepo::set_wechat_state(c, conversation_id, UNVERIFIED, "2026-12-06T10:00:00Z")).await.unwrap();

    let (status, body) = resolve(&st, f.project_id, old, "not_sent").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(attempt_any(&st, newer).await.status, RELEASED, "点前释放的新记录保持原样");
    let stored = conversation(&st, f.project_id, f.job_id).await.unwrap();
    assert_eq!((stored.wechat_exchange_state.as_str(), stored.wechat_exchanged_at.as_deref()), (WECHAT_NONE, None));
}

#[tokio::test]
async fn resolving_an_old_exchange_as_verified_never_moves_a_later_exchange_time_back() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let old = seed_attempt(&st, spec(f.project_id, f.job_id, WriteAction::ExchangeWechat, Seed::Review { throttle_ts: None }, true, false)).await;
    let conversation_id = conversation(&st, f.project_id, f.job_id).await.unwrap().id;
    let later = "2999-01-01T00:00:00Z";
    st.db.with_conn(move |c| ConversationRepo::set_wechat_state(c, conversation_id, WECHAT_ALREADY_EXCHANGED, later)).await.unwrap();

    let (status, body) = resolve(&st, f.project_id, old, "verified").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored = conversation(&st, f.project_id, f.job_id).await.unwrap();
    assert_eq!((stored.wechat_exchange_state.as_str(), stored.wechat_exchanged_at.as_deref()), (WECHAT_ALREADY_EXCHANGED, Some(later)));
}

#[tokio::test]
async fn concurrent_resolution_finishes_and_refunds_only_once() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let attempted_ts = time::OffsetDateTime::now_utc().unix_timestamp() - 30;
    let id = seed_attempt(
        &st,
        spec(f.project_id, f.job_id, WriteAction::SendMessage, Seed::Review { throttle_ts: Some(attempted_ts) }, true, true),
    )
    .await;

    let (left, right) = tokio::join!(resolve(&st, f.project_id, id, "not_sent"), resolve(&st, f.project_id, id, "not_sent"));
    let mut statuses = [left.0, right.0];
    statuses.sort_unstable();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::BAD_REQUEST], "只有一次补录生效：{left:?} / {right:?}");
    assert_eq!(attempt_any(&st, id).await.status, COMPLETED);
    assert_eq!(chat_rows(&st, f.project_id, f.job_id).await[0].delivery_state, NOT_SENT);
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none());
    assert_eq!(audit(&st, "attempt.resolve").await.len(), 1);
}
