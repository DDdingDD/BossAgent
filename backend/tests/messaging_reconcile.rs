//! 启动对账（PRD F-10-09 / AC-10-14；ARCH §10.7）：上次进程遗留的尝试在启动时推进到安全终态——没有越过尝试点的
//! `reserved` → `released`（确定没有写到平台），越过尝试点的 `attempted` → `needs_manual_review + unverified`（预占保留，
//! 等用户补录）；已终结的行与节流键都不动；关联的外发消息行同步推进；每条写审计并发全局 `attempt.update`。全程不发网络请求。

mod common;

use bossagent_backend::messaging::{reconcile, WriteAction};
use bossagent_backend::storage::repos::attempts::{COMPLETED, NEEDS_REVIEW, RELEASED, RESULT_UNVERIFIED, RESULT_VERIFIED};
use bossagent_backend::storage::repos::conversations::{NOT_SENT, UNVERIFIED};
use bossagent_backend::tasks::events::KIND_ATTEMPT_UPDATE;
use bossagent_backend::zhipin::throttle::KEY_LAST_SEND_TS;
use common::mqtt_mock::MqttScript;
use common::writes::{attempt_any, audit, chat_rows, detail_of, second_project, seed_attempt, setting, setup, Seed, SeedSpec};

fn spec(project_id: i64, job_id: i64, action: WriteAction, seed: Seed, conversation: bool, pending_message: bool) -> SeedSpec {
    SeedSpec { project_id, job_id, action, seed, conversation, pending_message }
}

#[tokio::test]
async fn startup_reconciliation_finishes_what_the_previous_process_left_behind() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let (pid, ids) = (f.project_id, &f.ids);
    let (other, other_ids) = second_project(&st).await;
    let attempted_ts = time::OffsetDateTime::now_utc().unix_timestamp() - 30;
    let attempted_text = attempted_ts.to_string();

    // 上次进程的遗留：两条停在 T1 的预占（其中一条是带外发 pending 行的消息）、一条越过 T2 的消息（节流已扣）、
    // 两条已终结、另一个方向的一条预占
    let reserved_greeting = seed_attempt(&st, spec(pid, ids["j1"], WriteAction::SendGreeting, Seed::Reserved, false, false)).await;
    let reserved_message = seed_attempt(&st, spec(pid, ids["j1"], WriteAction::SendMessage, Seed::Reserved, true, true)).await;
    let attempted =
        seed_attempt(&st, spec(pid, ids["j5"], WriteAction::SendMessage, Seed::Attempted { throttle_ts: Some(attempted_ts) }, true, true)).await;
    let completed = seed_attempt(
        &st,
        spec(pid, ids["j4"], WriteAction::SendGreeting, Seed::Finished { status: COMPLETED, result: Some(RESULT_VERIFIED), error_code: None }, true, false),
    )
    .await;
    let review = seed_attempt(&st, spec(pid, ids["j6"], WriteAction::SendMessage, Seed::Review { throttle_ts: None }, true, true)).await;
    let foreign = seed_attempt(&st, spec(other, other_ids["j1"], WriteAction::SendMessage, Seed::Reserved, false, false)).await;
    assert_eq!(setting(&st, KEY_LAST_SEND_TS).await.as_deref(), Some(attempted_text.as_str()));

    let mut rx = st.task_events.subscribe();
    assert_eq!(reconcile::startup(&st).await.unwrap(), 4);

    // ① 停在 T1 的预占：节流在尝试点才写入，所以一定没有写到平台 → released，不进待核对
    for id in [reserved_greeting, reserved_message] {
        let row = attempt_any(&st, id).await;
        assert_eq!(
            (row.status.as_str(), row.result.as_deref(), row.error_code.as_deref(), row.attempt_point.as_deref(), row.attempted_at.is_none(), row.finished_at.is_some()),
            (RELEASED, None, Some("PROCESS_RESTARTED"), None, true, true)
        );
        assert_eq!((row.detail_json["reason"].as_str(), row.detail_json["reconciled_at"].is_string()), (Some("reserved_without_attempt"), true));
    }
    let chats = chat_rows(&st, pid, ids["j1"]).await;
    assert_eq!((chats.len(), chats[0].delivery_state.as_str(), chats[0].sent_at.is_none()), (1, NOT_SENT, true), "reserved 消息的外发行 → not_sent");

    // ② 越过尝试点：无法知道平台是否收到 → 待核对 + unverified，预占保留等用户补录
    let row = attempt_any(&st, attempted).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.error_code.as_deref(), row.attempt_point.as_deref(), row.attempted_at.is_some(), row.finished_at.is_some()),
        (NEEDS_REVIEW, Some(RESULT_UNVERIFIED), Some("PROCESS_RESTARTED"), Some("message_publish"), true, true)
    );
    assert_eq!((row.detail_json["reason"].as_str(), row.detail_json["reconciled_at"].is_string()), (Some("attempted_unfinished"), true));
    let chats = chat_rows(&st, pid, ids["j5"]).await;
    assert_eq!((chats.len(), chats[0].delivery_state.as_str(), chats[0].sent_at.is_none()), (1, UNVERIFIED, true));
    assert_eq!(setting(&st, KEY_LAST_SEND_TS).await.as_deref(), Some(attempted_text.as_str()), "对账不改写节流键");

    // ③ 已终结的行（含上次进程已判「待核对」的）不动：状态、详情与消息行都保持原样
    let row = attempt_any(&st, completed).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.error_code.as_deref(), row.finished_at.is_some(), row.detail_json.get("reconciled_at").is_none()),
        (COMPLETED, Some(RESULT_VERIFIED), None, true, true)
    );
    let row = attempt_any(&st, review).await;
    assert_eq!(
        (row.status.as_str(), row.result.as_deref(), row.error_code.as_deref(), row.finished_at.is_some(), row.detail_json.get("reconciled_at").is_none()),
        (NEEDS_REVIEW, Some(RESULT_UNVERIFIED), None, true, true)
    );
    let chats = chat_rows(&st, pid, ids["j6"]).await;
    assert_eq!((chats.len(), chats[0].delivery_state.as_str(), chats[0].sent_at.is_none()), (1, UNVERIFIED, true));

    // ④ 另一个方向的遗留同样对账
    let row = attempt_any(&st, foreign).await;
    assert_eq!((row.status.as_str(), row.project_id, row.error_code.as_deref()), (RELEASED, other, Some("PROCESS_RESTARTED")));

    // 审计：每条一行，目标 `attempt:<id>`，结果 = 对账后的状态
    let rows = audit(&st, "attempt.reconciled").await;
    assert_eq!(rows.len(), 4);
    for (id, status, project, reason) in [
        (reserved_greeting, RELEASED, pid, "reserved_without_attempt"),
        (reserved_message, RELEASED, pid, "reserved_without_attempt"),
        (attempted, NEEDS_REVIEW, pid, "attempted_unfinished"),
        (foreign, RELEASED, other, "reserved_without_attempt"),
    ] {
        let target = format!("attempt:{id}");
        let row = rows.iter().find(|row| row.target.as_deref() == Some(target.as_str())).unwrap_or_else(|| panic!("缺少 {target} 的审计"));
        assert_eq!((row.project_id, row.result.as_str()), (Some(project), status));
        assert_eq!((detail_of(row)["reason"].as_str(), detail_of(row)["reconciled_at"].is_string()), (Some(reason), true));
    }

    // 事件：不属于任何任务（task_id 为空），按 id 顺序，状态即对账后的状态
    let mut events = Vec::new();
    for _ in 0..4 {
        events.push(common::next_task_event(&mut rx, KIND_ATTEMPT_UPDATE).await);
    }
    assert_eq!(
        events.iter().map(|e| (e.payload["id"].as_i64(), e.status.clone())).collect::<Vec<_>>(),
        [
            (Some(reserved_greeting), Some(RELEASED.to_owned())),
            (Some(reserved_message), Some(RELEASED.to_owned())),
            (Some(attempted), Some(NEEDS_REVIEW.to_owned())),
            (Some(foreign), Some(RELEASED.to_owned())),
        ]
    );
    assert_eq!(events.iter().map(|e| e.project_id).collect::<Vec<_>>(), [Some(pid), Some(pid), Some(pid), Some(other)]);
    assert!(events.iter().all(|e| e.task_id.is_none()));

    // 对账不发任何平台请求；再对账一次没有遗留
    assert_eq!(f.boss.hits(), 0);
    assert_eq!(reconcile::startup(&st).await.unwrap(), 0);
    assert_eq!(audit(&st, "attempt.reconciled").await.len(), 4);
}
