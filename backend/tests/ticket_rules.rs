//! 票据规则（PRD AC-10-1 / 14 / 16 / 17；ARCH §8.5、§10.2、§11.6）：平台写的票据只对「发起预览的那一次」有效——
//! ① 用户拒绝之后，UI execute 与 Agent 重放都是 410 `CONFIRMATION_GONE`（带拒绝原因），零平台 I/O、无新增业务数据；
//! ② 票据绑定方向 + 岗位 + 动作：换一个方向、岗位或动作去执行都是 409 `CONFIRMATION_MISMATCH`，票据不作废、别的票据不受影响；
//! ③ 批准不等于执行：多张票据各等各的 execute，没有排队；执行时预占被节流拒绝 → 429 且票据作废（不排队等待）；
//! ④ 编辑文本重新预览：旧票据（含已批准）立即 `rejected(superseded)`，写入审计并发 `confirmation.resolved`，只有新票据可执行；
//! ⑤ 批准后岗位关闭：execute 409 `JOB_CLOSED`，票据已消费、没有尝试行，历史仍可读（REST / MCP）。
//! 票据 TTL 过期只能在不等待的单元测试里验证（`mcp::confirm` 的 `expired_tickets_are_swept` 等），这里不重复。
//! 全程只打进程内 BOSS / MQTT mock，不碰任何 Chrome。

mod common;

use axum::http::{Method, StatusCode};
use bossagent_backend::bus::Envelope;
use bossagent_backend::messaging::WriteAction;
use bossagent_backend::storage::repos::attempts::COMPLETED;
use bossagent_backend::storage::repos::conversations::MESSAGE_VERIFIED;
use bossagent_backend::zhipin::cookies::CookieBucket;
use bossagent_backend::zhipin::history::{FRIEND_LIST_PATH, HISTORY_PATH};
use bossagent_backend::util::iso_at;
use bossagent_backend::zhipin::throttle::KEY_LAST_SEND_TS;
use common::fake_sidecar;
use common::mcp::{call, connect, next_event, pi_token, replay_args, rest};
use common::mqtt_mock::MqttScript;
use common::writes::{
    approve, attempts, audit, chat_rows, close_job, detail_of, execute, friend, friend_page, friend_pages, history, item, open_tickets, preview, run,
    second_project, set_hr, setting, setup, ticket_of, wind_back_throttle, ACCOUNT_ID, BOSS_ID, HR_UID, T0, WT2,
};
use serde_json::{json, Value};
use time::OffsetDateTime;
use tokio::sync::broadcast;

const TEXT: &str = "您好，请问团队目前有几位 Rust 工程师？";

fn hit_page() -> Value {
    friend_page(vec![friend("e-j1", BOSS_ID)], false)
}

/// 消息链路的 wapi 剧本：`n` 次好友列表都命中 `e-j1`，历史前两次为空、之后每次都出现 `text` 这条外发消息。
fn message_scripts(n: usize, text: &str) -> Vec<(&'static str, Vec<Value>)> {
    let echo = history(vec![item(ACCOUNT_ID, HR_UID, json!({ "text": text, "time": T0 }))]);
    vec![(FRIEND_LIST_PATH, friend_pages(n, hit_page())), (HISTORY_PATH, vec![history(vec![]), history(vec![]), echo.clone(), echo.clone(), echo.clone(), echo])]
}

/// 方向里开放票据的 `(id, status)`，按过期时间升序（与 `GET /api/confirmations` 一致）。
fn ticket_states(items: &[Value]) -> Vec<(String, String)> {
    items.iter().map(|t| (t["id"].as_str().unwrap().to_owned(), t["status"].as_str().unwrap().to_owned())).collect()
}

/// 取某张票据的 `confirmation.resolved` 事件（跳过同一总线上的其它事件）。
fn resolved_event(rx: &mut broadcast::Receiver<Envelope>, id: &str) -> Value {
    loop {
        let env = rx.try_recv().expect("bus event confirmation.resolved");
        if env.kind == "confirmation.resolved" && env.payload["id"] == json!(id) {
            return env.payload;
        }
    }
}

#[tokio::test]
async fn a_rejected_ticket_is_dead_for_the_ui_and_for_the_agent_without_touching_the_platform() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let client = connect(f.server.port, &pi_token(&st, pid)).await.expect("pi client");
    let mut agent_rx = st.bus.subscribe();

    // 两种来源各两张票据：pending 时拒绝（带原因）、批准之后再拒绝（不带原因 → user_rejected）
    let mut tickets = Vec::new();
    for ui in [true, false] {
        for (approved, given, expected) in [(false, Some("暂时不想联系"), "暂时不想联系"), (true, None, "user_rejected")] {
            let (id, params) = if ui {
                let (status, body) = preview(&st, pid, job_id, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
                assert_eq!(status, StatusCode::OK, "{body}");
                assert_eq!(body["data"]["origin"], json!("ui"));
                (ticket_of(&body), body["data"]["preview"]["params"].clone())
            } else {
                let (is_error, env, _) = call(&client, "send_greeting", json!({ "job_id": job_id, "channel": "mqtt" })).await;
                assert_eq!((is_error, env["code"].clone(), env["origin"].clone()), (Some(true), json!("CONFIRMATION_REQUIRED"), json!("agent")));
                (env["confirmationId"].as_str().unwrap().to_owned(), env["preview"]["params"].clone())
            };
            if approved {
                assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
                assert_eq!(next_event(&mut agent_rx, "confirmation.resolved").payload["status"], json!("approved"));
            }
            let reason = given.map(|r| json!({ "reason": r }));
            let (status, body) = rest(&st, Method::POST, &format!("/api/confirmations/{id}/reject"), reason.as_ref()).await;
            assert_eq!((status, body["data"]["status"].as_str(), body["data"]["reject_reason"].as_str(), body["data"]["origin"].as_str()), (StatusCode::OK, Some("rejected"), Some(expected), Some(if ui { "ui" } else { "agent" })), "{body}");
            let resolved = resolved_event(&mut agent_rx, &id);
            assert_eq!((resolved["status"].clone(), resolved["reason"].clone(), resolved["result"].clone()), (json!("rejected"), json!(expected), json!("ok")));
            tickets.push((id, expected, params, ui));
        }
    }

    // 各自入口执行都是 410，带拒绝原因；没有任何平台 I/O，也没有新增业务数据
    let hits = f.boss.hits();
    for (id, reason, params, ui) in &tickets {
        if *ui {
            let (status, body) = execute(&st, pid, job_id, WriteAction::SendGreeting, json!({ "confirmation_id": id, "channel": "mqtt" })).await;
            assert_eq!(
                (status, body["code"].as_str(), body["details"]["reason"].as_str()),
                (StatusCode::GONE, Some("CONFIRMATION_GONE"), Some(*reason)),
                "{body}"
            );
        } else {
            let (is_error, env, _) = call(&client, "send_greeting", replay_args(params, id)).await;
            assert_eq!((is_error, env["code"].clone(), env["details"]["reason"].clone()), (Some(true), json!("CONFIRMATION_GONE"), json!(reason)));
        }
    }
    assert_eq!((f.boss.hits(), f.boss.hits_for(FRIEND_LIST_PATH)), (hits, 0), "拒绝之后不再核对账号");
    assert!(f.mqtt.records().connections.is_empty() && f.mqtt.records().publishes.is_empty(), "平台历史无新增");
    assert!(attempts(&st, pid).await.is_empty(), "没有尝试行");
    assert!(chat_rows(&st, pid, job_id).await.is_empty());
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_none(), "不扣额度");
    assert!(open_tickets(&st, pid).await.is_empty(), "拒绝的票据不再出现在开放列表里");
    let rejects = audit(&st, "confirmation.reject").await;
    assert_eq!(rejects.len(), 4);
    for (id, reason, _, _) in &tickets {
        let row = rejects.iter().find(|row| row.target.as_deref() == Some(id)).unwrap_or_else(|| panic!("缺少票据 {id} 的拒绝审计"));
        assert_eq!(detail_of(row)["reason"], json!(reason));
    }
    assert!(audit(&st, "confirmation.consume").await.is_empty() && audit(&st, "platform.write").await.is_empty(), "被拒绝的票据从未被消费");
}

#[tokio::test]
async fn ticket_origin_is_authoritative_and_cross_origin_execution_is_rejected_without_io() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let (pid, ui_job, agent_job) = (f.project_id, f.job_id, f.ids["j3"]);
    let client = connect(f.server.port, &pi_token(&st, pid)).await.expect("pi client");
    let mut agent_rx = st.bus.subscribe();

    let (status, ui_preview) = preview(&st, pid, ui_job, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    assert_eq!((status, ui_preview["data"]["origin"].clone()), (StatusCode::OK, json!("ui")), "{ui_preview}");
    let ui_id = ticket_of(&ui_preview);
    let created = next_event(&mut agent_rx, "confirmation.created").payload;
    assert_eq!((created["id"].clone(), created["origin"].clone()), (json!(ui_id), json!("ui")));

    let (is_error, agent_preview, _) = call(&client, "send_greeting", json!({ "job_id": agent_job, "channel": "mqtt" })).await;
    assert_eq!((is_error, agent_preview["code"].clone(), agent_preview["origin"].clone()), (Some(true), json!("CONFIRMATION_REQUIRED"), json!("agent")));
    let agent_id = agent_preview["confirmationId"].as_str().unwrap().to_owned();
    let created = next_event(&mut agent_rx, "confirmation.created").payload;
    assert_eq!((created["id"].clone(), created["origin"].clone()), (json!(agent_id), json!("agent")));

    for id in [&ui_id, &agent_id] {
        let (status, body) = approve(&st, id).await;
        assert_eq!((status, body["data"]["origin"].clone()), (StatusCode::OK, if id == &ui_id { json!("ui") } else { json!("agent") }));
    }
    let before = (f.boss.hits(), f.mqtt.records().connections.len());

    // Agent 票不能由 REST execute 消费；UI 票不能由 MCP 重放消费。
    let (status, body) = execute(&st, pid, agent_job, WriteAction::SendGreeting, json!({ "confirmation_id": agent_id, "channel": "mqtt" })).await;
    assert_eq!((status, body["code"].as_str(), body["details"]["reason"].as_str()), (StatusCode::CONFLICT, Some("CONFIRMATION_MISMATCH"), Some("origin_mismatch")), "{body}");
    let (is_error, env, _) = call(&client, "send_greeting", json!({ "job_id": ui_job, "channel": "mqtt", "confirmation_id": ui_id })).await;
    assert_eq!((is_error, env["code"].clone(), env["details"]["reason"].clone()), (Some(true), json!("CONFIRMATION_MISMATCH"), json!("origin_mismatch")));

    // 错误来源不消费、不改状态，也不触碰平台、执行器或业务表。
    let open = open_tickets(&st, pid).await;
    assert_eq!(ticket_states(&open), [(ui_id.clone(), "approved".to_owned()), (agent_id.clone(), "approved".to_owned())]);
    assert!(open.iter().all(|ticket| ticket["origin"].is_string()));
    assert_eq!((f.boss.hits(), f.mqtt.records().connections.len()), before);
    assert!(f.mqtt.records().publishes.is_empty());
    assert!(attempts(&st, pid).await.is_empty());
    assert!(chat_rows(&st, pid, ui_job).await.is_empty() && chat_rows(&st, pid, agent_job).await.is_empty());
    assert!(audit(&st, "confirmation.consume").await.is_empty() && audit(&st, "platform.write").await.is_empty());
}

#[tokio::test]
async fn a_ticket_is_bound_to_its_project_job_and_action() {
    let f = setup(vec![(FRIEND_LIST_PATH, vec![friend_page(vec![], false), hit_page()])], MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let other = f.ids["j3"];
    // 方向 B 有自己的登录态与账号绑定：拦住它的只能是票据归属，而不是登录态
    let (pid_b, _) = second_project(&st).await;
    let mut bucket = CookieBucket::from_export(pid_b, vec![fake_sidecar::cookie("wt2", WT2, None)], "now").unwrap();
    bucket.account_id = Some(ACCOUNT_ID);
    st.cookies.put(bucket);
    let client_a = connect(f.server.port, &pi_token(&st, pid)).await.expect("pi client A");
    let client_b = connect(f.server.port, &pi_token(&st, pid_b)).await.expect("pi client B");

    // Agent 票单独验证方向与岗位绑定，避免被新增的 origin 检查提前挡住。
    let (is_error, agent_preview, _) = call(&client_a, "send_greeting", json!({ "job_id": job_id, "channel": "mqtt" })).await;
    assert_eq!((is_error, agent_preview["code"].clone()), (Some(true), json!("CONFIRMATION_REQUIRED")), "{agent_preview}");
    let agent_id = agent_preview["confirmationId"].as_str().unwrap().to_owned();
    assert_eq!(approve(&st, &agent_id).await.0, StatusCode::OK);
    let (is_error, env, _) = call(&client_b, "send_greeting", json!({ "job_id": job_id, "channel": "mqtt", "confirmation_id": agent_id })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_MISMATCH")), "另一个方向的 Agent 重放：{env}");
    let (is_error, env, _) = call(&client_a, "send_greeting", json!({ "job_id": other, "channel": "mqtt", "confirmation_id": agent_id })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_MISMATCH")), "另一个岗位的 Agent 重放：{env}");

    // 同键 UI 预览取代上面的 Agent 票，继续验证 UI 的方向 / 岗位 / 动作绑定。
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = ticket_of(&body);
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
    let args = json!({ "confirmation_id": id, "channel": "mqtt" });
    let mismatch = |got: (StatusCode, Value), what: &str| {
        assert_eq!((got.0, got.1["code"].as_str()), (StatusCode::CONFLICT, Some("CONFIRMATION_MISMATCH")), "{what}：{}", got.1);
    };

    // 换方向：B 的 UI execute
    let got = execute(&st, pid_b, job_id, WriteAction::SendGreeting, args.clone()).await;
    mismatch(got.clone(), "另一个方向的 UI execute");
    assert!(got.1["message"].as_str().unwrap().contains("不属于当前方向"), "{}", got.1);
    // 换岗位：同方向的 UI execute
    mismatch(execute(&st, pid, other, WriteAction::SendGreeting, args.clone()).await, "另一个岗位的 UI execute");
    // 换动作：招呼的票据拿去执行换微信
    mismatch(execute(&st, pid, job_id, WriteAction::ExchangeWechat, json!({ "confirmation_id": id })).await, "另一个动作的 UI execute");

    // 票据原样保留（仍为 approved），没有任何 I/O；B 没有票据、也没有尝试行
    assert_eq!(ticket_states(&open_tickets(&st, pid).await), [(id.clone(), "approved".to_owned())]);
    assert!(open_tickets(&st, pid_b).await.is_empty());
    assert_eq!((f.boss.hits(), f.boss.hits_for(FRIEND_LIST_PATH)), (2, 0), "两次预览各核对一次账号；票据校验在岗位与账号核对之前");
    assert!(f.mqtt.records().connections.is_empty());
    assert!(attempts(&st, pid).await.is_empty() && attempts(&st, pid_b).await.is_empty());
    assert!(audit(&st, "confirmation.consume").await.is_empty());

    // 只有用它自己的方向 / 岗位 / 动作执行才生效
    let (status, body) = execute(&st, pid, job_id, WriteAction::SendGreeting, args).await;
    assert_eq!((status, body["data"]["status"].as_str()), (StatusCode::OK, Some("greeting_verified")), "{body}");
    let rows = attempts(&st, pid).await;
    assert_eq!((rows.len(), rows[0].job_id, rows[0].confirmation_id.as_str()), (1, job_id, id.as_str()));
    assert!(attempts(&st, pid_b).await.is_empty());
}

#[tokio::test]
async fn approving_several_jobs_executes_nothing_until_each_ticket_is_executed_on_its_own() {
    // MQTT 招呼：越过尝试点之前查一次好友列表（没有才发），发布后核验再查一次
    let f = setup(
        vec![(FRIEND_LIST_PATH, vec![friend_page(vec![], false), hit_page(), friend_page(vec![], false), friend_page(vec![friend("e-j5", "B-secret-boss-9")], false)])],
        MqttScript::default(),
    )
    .await;
    let st = f.state();
    let (pid, j1, j3, j5) = (f.project_id, f.job_id, f.ids["j3"], f.ids["j5"]);
    set_hr(&st, j3, Some("B-secret-boss-8"), Some(2002)).await;
    set_hr(&st, j5, Some("B-secret-boss-9"), Some(2003)).await;

    // 推荐了三个岗位：每个岗位各预览、各批准。批准本身不执行任何东西
    let mut tickets = Vec::new();
    for job in [j1, j3, j5] {
        let (status, body) = preview(&st, pid, job, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let id = ticket_of(&body);
        assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
        tickets.push(id);
    }
    assert_eq!(ticket_states(&open_tickets(&st, pid).await), tickets.iter().map(|id| (id.clone(), "approved".to_owned())).collect::<Vec<_>>());
    assert!(attempts(&st, pid).await.is_empty() && f.mqtt.records().connections.is_empty());
    assert!(audit(&st, "confirmation.consume").await.is_empty(), "没有任何一张票据被消费");
    assert_eq!(f.boss.hits(), 3, "每个预览各核对一次账号");

    // 逐个 execute：执行一张不动其它
    let args = |id: &str| json!({ "confirmation_id": id, "channel": "mqtt" });
    let (status, body) = execute(&st, pid, j1, WriteAction::SendGreeting, args(&tickets[0])).await;
    assert_eq!((status, body["data"]["status"].as_str()), (StatusCode::OK, Some("greeting_verified")), "{body}");
    assert_eq!(ticket_states(&open_tickets(&st, pid).await), [(tickets[1].clone(), "approved".to_owned()), (tickets[2].clone(), "approved".to_owned())]);
    assert_eq!(f.mqtt.records().publishes.len(), 1);

    // 最小发送间隔未到：第二张执行时预占被拒 → 429，票据作废（不排队、不等待间隔过去）
    let (status, body) = execute(&st, pid, j3, WriteAction::SendGreeting, args(&tickets[1])).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("THROTTLED")), "{body}");
    let retry_in_s = body["details"]["retry_in_s"].as_i64().unwrap();
    assert!((45..=60).contains(&retry_in_s), "{body}");
    assert_eq!(ticket_states(&open_tickets(&st, pid).await), [(tickets[2].clone(), "approved".to_owned())], "被拒的票据不再开放");
    let (status, body) = execute(&st, pid, j3, WriteAction::SendGreeting, args(&tickets[1])).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::GONE, Some("CONFIRMATION_GONE")), "作废的票据不能等间隔过了再用");
    assert_eq!(attempts(&st, pid).await.len(), 1, "预占被拒不开尝试行");
    assert_eq!((f.mqtt.records().publishes.len(), f.mqtt.records().connections.len()), (1, 1));
    assert_eq!(audit(&st, "confirmation.consume").await.len(), 2, "被拒的那张同样算已消费");
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_some());

    // 间隔已过：第三张照常执行
    wind_back_throttle(&st, 120).await;
    let (status, body) = execute(&st, pid, j5, WriteAction::SendGreeting, args(&tickets[2])).await;
    assert_eq!((status, body["data"]["status"].as_str()), (StatusCode::OK, Some("greeting_verified")), "{body}");
    let mut rows = attempts(&st, pid).await;
    rows.sort_by_key(|row| row.job_id);
    assert_eq!(rows.iter().map(|row| (row.job_id, row.status.as_str())).collect::<Vec<_>>(), [(j1, COMPLETED), (j5, COMPLETED)]);
    assert!(open_tickets(&st, pid).await.is_empty());
}

#[tokio::test]
async fn editing_the_text_supersedes_the_old_ticket_even_when_approved_and_only_the_new_one_executes() {
    let (first, second) = ("您好，请问这个岗位还招人吗？", "您好，请问团队目前有几位 Rust 工程师？");
    let f = setup(message_scripts(10, second), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let client = connect(f.server.port, &pi_token(&st, pid)).await.expect("pi client");
    let mut agent_rx = st.bus.subscribe();

    // 用户批准了第一版，又在卡片里改了文本 → UI 按新文本重新预览
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendMessage, Some(json!({ "text": first }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let old = ticket_of(&body);
    assert_eq!(next_event(&mut agent_rx, "confirmation.created").payload["id"], json!(old));
    assert_eq!(approve(&st, &old).await.0, StatusCode::OK);
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendMessage, Some(json!({ "text": second }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let new = ticket_of(&body);
    assert_ne!(old, new);
    assert_eq!(next_event(&mut agent_rx, "confirmation.created").payload["id"], json!(new));
    let resolved = resolved_event(&mut agent_rx, &old);
    assert_eq!(
        (resolved["status"].clone(), resolved["reason"].clone(), resolved["detail"]["superseded_by"].clone()),
        (json!("rejected"), json!("superseded"), json!(new))
    );
    assert_eq!(ticket_states(&open_tickets(&st, pid).await), [(new.clone(), "pending".to_owned())], "只有新票据可操作");
    let rejects = audit(&st, "confirmation.reject").await;
    assert_eq!((rejects.len(), rejects[0].target.as_deref()), (1, Some(old.as_str())));
    let detail = detail_of(&rejects[0]);
    assert_eq!((detail["status"].clone(), detail["reason"].clone(), detail["detail"]["superseded_by"].clone()), (json!("rejected"), json!("superseded"), json!(new)));

    // 旧票据（TTL 内、曾经 approved）：再批准、UI execute、Agent 重放都失败
    let (status, _) = approve(&st, &old).await;
    assert_eq!(status, StatusCode::GONE);
    let (status, body) = execute(&st, pid, job_id, WriteAction::SendMessage, json!({ "confirmation_id": old, "text": first })).await;
    assert_eq!((status, body["code"].as_str(), body["details"]["reason"].as_str()), (StatusCode::GONE, Some("CONFIRMATION_GONE"), Some("superseded")), "{body}");
    let (is_error, env, _) = call(&client, "send_message", json!({ "job_id": job_id, "text": first, "confirmation_id": old })).await;
    assert_eq!((is_error, env["code"].clone(), env["details"]["reason"].clone()), (Some(true), json!("CONFIRMATION_MISMATCH"), json!("origin_mismatch")), "UI 票不能由 Agent 重放");
    assert!(f.mqtt.records().connections.is_empty() && attempts(&st, pid).await.is_empty(), "旧票据零平台 I/O");
    assert!(audit(&st, "confirmation.consume").await.is_empty());

    // 新票据按新文本执行：发出去的是第二版
    assert_eq!(approve(&st, &new).await.0, StatusCode::OK);
    let (status, body) = execute(&st, pid, job_id, WriteAction::SendMessage, json!({ "confirmation_id": new, "text": second })).await;
    assert_eq!((status, body["data"]["status"].as_str()), (StatusCode::OK, Some("message_verified")), "{body}");
    let records = f.mqtt.records();
    assert_eq!((records.publishes.len(), records.publishes[0].text.as_deref()), (1, Some(second)));
    let rows = attempts(&st, pid).await;
    assert_eq!((rows.len(), rows[0].confirmation_id.as_str()), (1, new.as_str()));
    let consumes = audit(&st, "confirmation.consume").await;
    assert_eq!((consumes.len(), consumes[0].target.as_deref()), (1, Some(new.as_str())));

    // Agent 侧同理：连续两次预览不同文本，第一张被第二张取代，用户想批准也批准不了
    wind_back_throttle(&st, 120).await;
    let (is_error, env, _) = call(&client, "send_message", json!({ "job_id": job_id, "text": "第一版草稿" })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_REQUIRED")));
    let stale = env["confirmationId"].as_str().unwrap().to_owned();
    let (is_error, env, _) = call(&client, "send_message", json!({ "job_id": job_id, "text": "第二版草稿" })).await;
    assert_eq!((is_error, env["code"].clone()), (Some(true), json!("CONFIRMATION_REQUIRED")));
    let latest = env["confirmationId"].as_str().unwrap().to_owned();
    assert_eq!(resolved_event(&mut agent_rx, &stale)["reason"], json!("superseded"));
    assert_eq!(ticket_states(&open_tickets(&st, pid).await), [(latest.clone(), "pending".to_owned())]);
    let (status, _) = approve(&st, &stale).await;
    assert_eq!(status, StatusCode::GONE);
    let (is_error, env, _) = call(&client, "send_message", json!({ "job_id": job_id, "text": "第一版草稿", "confirmation_id": stale })).await;
    assert_eq!((is_error, env["details"]["reason"].clone()), (Some(true), json!("superseded")));
    assert_eq!(f.mqtt.records().publishes.len(), 1, "没有多发一条");
    assert_eq!(audit(&st, "confirmation.reject").await.len(), 2);
}

#[tokio::test]
async fn a_job_closed_after_approval_voids_the_ticket_and_its_history_stays_readable() {
    let f = setup(message_scripts(10, TEXT), MqttScript::default()).await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    let client = connect(f.server.port, &pi_token(&st, pid)).await.expect("pi client");

    // 先真实发过一条消息：会话与历史落在本地；已核验的外发行采用平台条目的时间
    let body = run(&st, pid, job_id, WriteAction::SendMessage, json!({ "text": TEXT })).await;
    assert_eq!(body["data"]["status"], json!("message_verified"), "{body}");
    let rows = chat_rows(&st, pid, job_id).await;
    assert_eq!(rows.len(), 1);
    let platform_time = iso_at(OffsetDateTime::from_unix_timestamp(T0).unwrap());
    assert_eq!(rows[0].sent_at.as_deref(), Some(platform_time.as_str()), "外发行的时间是平台条目的时间");

    // 第二条消息：预览 → 批准 → 岗位在平台上关闭 → execute
    wind_back_throttle(&st, 120).await;
    let second = "您好，想补充一个问题";
    let (status, body) = preview(&st, pid, job_id, WriteAction::SendMessage, Some(json!({ "text": second }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // 预览的前置同步又读到了同一条平台消息：按时间去重，不插副本
    assert_eq!(chat_rows(&st, pid, job_id).await.len(), 1, "同一条平台消息只保留一行");
    let id = ticket_of(&body);
    assert_eq!(approve(&st, &id).await.0, StatusCode::OK);
    close_job(&st, job_id).await;
    let before = (f.boss.hits(), f.boss.hits_for(FRIEND_LIST_PATH), f.mqtt.records().connections.len());
    let (status, body) = execute(&st, pid, job_id, WriteAction::SendMessage, json!({ "confirmation_id": id, "text": second })).await;
    assert_eq!((status, body["code"].as_str(), body["details"].clone()), (StatusCode::CONFLICT, Some("JOB_CLOSED"), json!({ "job_id": job_id })), "{body}");
    // 票据已消费（不得重放）；终检在账号核对之前，没有尝试行、没有 pending 消息行
    assert!(open_tickets(&st, pid).await.is_empty());
    let (status, _) = execute(&st, pid, job_id, WriteAction::SendMessage, json!({ "confirmation_id": id, "text": second })).await;
    assert_eq!(status, StatusCode::GONE, "已消费的票据不能重放");
    assert_eq!((f.boss.hits(), f.boss.hits_for(FRIEND_LIST_PATH), f.mqtt.records().connections.len()), before, "零平台 I/O");
    assert_eq!(attempts(&st, pid).await.len(), 1, "只有第一条消息的尝试行");
    assert_eq!(chat_rows(&st, pid, job_id).await.len(), 1, "没有 pending 行");
    assert_eq!(audit(&st, "confirmation.consume").await.len(), 2, "终检失败的票据同样算已消费");
    assert_eq!(audit(&st, "platform.write").await.len(), 1);

    // 禁写：三个动作的预览与 Agent 的首次调用都停在 JOB_CLOSED
    for (action, args) in [
        (WriteAction::SendGreeting, json!({ "channel": "mqtt" })),
        (WriteAction::SendMessage, json!({ "text": "再问一个" })),
        (WriteAction::ExchangeWechat, json!({})),
    ] {
        let (status, body) = preview(&st, pid, job_id, action, Some(args)).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::CONFLICT, Some("JOB_CLOSED")), "{action:?}：{body}");
    }
    for (name, args) in [("send_message", json!({ "job_id": job_id, "text": "再问一个" })), ("exchange_wechat", json!({ "job_id": job_id }))] {
        let (is_error, env, _) = call(&client, name, args).await;
        assert_eq!((is_error, env["code"].clone(), env["details"].clone()), (Some(true), json!("JOB_CLOSED"), json!({ "job_id": job_id })), "{name}");
    }
    assert_eq!((f.boss.hits(), open_tickets(&st, pid).await.len()), (before.0, 0));

    // 历史仍可读：REST（本地，不触网）与 MCP（缺省只读；refresh 经平台同步后照旧）
    let (status, body) = rest(&st, Method::GET, &format!("/api/jobs/{job_id}/conversation?project_id={pid}"), None).await;
    assert_eq!((status, body["data"]["job_id"].clone(), body["data"]["messages"].as_array().unwrap().len()), (StatusCode::OK, json!(job_id), 1), "{body}");
    assert_eq!((body["data"]["messages"][0]["content"].clone(), body["data"]["messages"][0]["delivery_state"].clone()), (json!(TEXT), json!(MESSAGE_VERIFIED)));
    let (status, body) = rest(&st, Method::GET, &format!("/api/jobs/{job_id}?project_id={pid}"), None).await;
    assert_eq!((status, body["data"]["live_status"].clone(), body["data"]["related"]["conversation"]["job_id"].clone()), (StatusCode::OK, json!("closed"), json!(job_id)), "{body}");
    let (is_error, env, _) = call(&client, "get_conversation", json!({ "job_id": job_id })).await;
    assert_eq!((is_error, env["data"]["messages"].as_array().unwrap().len()), (Some(false), 1), "{env}");
    assert_eq!((f.boss.hits(), f.boss.hits_for(FRIEND_LIST_PATH)), (before.0, before.1), "只读不触网");
    f.boss.push(FRIEND_LIST_PATH, hit_page());
    let (is_error, env, _) = call(&client, "get_conversation", json!({ "job_id": job_id, "refresh": true })).await;
    assert_eq!((is_error, env["data"]["messages"].as_array().unwrap().len()), (Some(false), 1), "refresh 去重后仍是同一条：{env}");
    assert_eq!((f.boss.hits_for(FRIEND_LIST_PATH), f.mqtt.records().connections.len()), (before.1 + 1, before.2), "同步只拉好友列表与历史，不连 MQTT");
    assert_eq!(audit(&st, "platform.write").await.len(), 1, "读取不产生平台写审计");
}
