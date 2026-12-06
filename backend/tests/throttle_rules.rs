//! 节流规则（PRD AC-10-4、F-09-08；ARCH §10.7）：最小发送间隔与每日招呼上限都按账号跨方向共享，招呼与消息合并计数——
//! message → greeting、在另一个方向发招呼同样 429 `THROTTLED{retry_in_s}`；预检只读：不发票据、不触网；
//! 每日上限跨方向累计且只拦招呼、不拦消息。greeting → message、换微信不占额度、点前失败释放预占见 greeting_mqtt.rs /
//! messaging_preview.rs / fault_matrix.rs，这里不重复。只连进程内 BOSS / MQTT mock，不碰任何 Chrome。

mod common;

use axum::http::StatusCode;
use bossagent_backend::messaging::WriteAction;
use bossagent_backend::zhipin::cookies::CookieBucket;
use bossagent_backend::zhipin::history::{FRIEND_LIST_PATH, HISTORY_PATH};
use bossagent_backend::zhipin::throttle::KEY_LAST_SEND_TS;
use common::boss_mock;
use common::fake_sidecar;
use common::mqtt_mock::MqttScript;
use common::writes::{
    attempts, friend, friend_page, friend_pages, greeting_count_key, history, item, open_tickets, preview, run, second_project, set_hr, setting, setup,
    ticket_of, wind_back_throttle, ACCOUNT_ID, BOSS_ID, HR_UID, T0, WT2,
};
use serde_json::json;

const TEXT: &str = "您好，请问这个岗位的团队目前有几位 Rust 工程师？";

#[tokio::test]
async fn the_interval_and_the_daily_limit_are_shared_by_greetings_and_messages_across_projects() {
    let hit_page = friend_page(vec![friend("e-j1", BOSS_ID)], false);
    // A 的消息链路：好友列表命中 3 次（预览 / 前置同步 / 点前定位），历史第 3 次（核验）出现这条外发消息
    let f = setup(
        vec![
            (FRIEND_LIST_PATH, friend_pages(3, hit_page.clone())),
            (HISTORY_PATH, vec![history(vec![]), history(vec![]), history(vec![item(ACCOUNT_ID, HR_UID, json!({ "text": TEXT, "time": T0 }))])]),
        ],
        MqttScript::default(),
    )
    .await;
    let st = f.state();
    let (pid_a, job_a) = (f.project_id, f.job_id);
    // 方向 B：同一个平台账号，自己的登录态与岗位
    let (pid_b, ids_b) = second_project(&st).await;
    let job_b = ids_b["j1"];
    let mut bucket = CookieBucket::from_export(pid_b, vec![fake_sidecar::cookie("wt2", WT2, None)], "now").unwrap();
    bucket.account_id = Some(ACCOUNT_ID);
    st.cookies.put(bucket);
    set_hr(&st, job_b, Some("B-secret-boss-8"), Some(2002)).await;

    // A 里发出去一条消息：占用共享的最小发送间隔，不计入当日招呼
    assert_eq!(run(&st, pid_a, job_a, WriteAction::SendMessage, json!({ "text": TEXT })).await["data"]["status"], json!("message_verified"));
    assert!(setting(&st, KEY_LAST_SEND_TS).await.is_some() && setting(&st, &greeting_count_key()).await.is_none());

    // message → greeting：间隔未到，预览被拒；在方向 B 发招呼同样被拒。预检只读：不触网、不发票据
    let hits = (f.boss.hits(), f.boss.hits_for(FRIEND_LIST_PATH));
    for (pid, job) in [(pid_a, job_a), (pid_b, job_b)] {
        let (status, body) = preview(&st, pid, job, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("THROTTLED")), "方向 {pid}：{body}");
        let retry_in_s = body["details"]["retry_in_s"].as_i64().unwrap();
        assert!((45..=60).contains(&retry_in_s), "{body}");
    }
    assert_eq!((f.boss.hits(), f.boss.hits_for(FRIEND_LIST_PATH)), hits, "预检不触网");
    assert!(open_tickets(&st, pid_a).await.is_empty() && open_tickets(&st, pid_b).await.is_empty(), "被拒不发票据");
    assert_eq!(attempts(&st, pid_a).await.len(), 1);

    // 间隔已过：在 B 发招呼（平台上先没有这个会话，发完出现）；当日计数只算招呼
    wind_back_throttle(&st, 120).await;
    f.boss.push(FRIEND_LIST_PATH, friend_page(vec![], false));
    f.boss.push(FRIEND_LIST_PATH, hit_page);
    assert_eq!(run(&st, pid_b, job_b, WriteAction::SendGreeting, json!({ "channel": "mqtt" })).await["data"]["status"], json!("greeting_verified"));
    assert_eq!(setting(&st, &greeting_count_key()).await.as_deref(), Some("1"), "只有招呼计入当日计数");
    assert_eq!((attempts(&st, pid_a).await.len(), attempts(&st, pid_b).await.len()), (1, 1));

    // 当日招呼已满（在别的方向里发满的也算）：A 的招呼被拦，A 的消息照常发票据
    wind_back_throttle(&st, 120).await;
    boss_mock::set_setting(&st, &greeting_count_key(), "10").await;
    let (status, body) = preview(&st, pid_a, job_a, WriteAction::SendGreeting, Some(json!({ "channel": "mqtt" }))).await;
    assert_eq!((status, body["code"].as_str(), body["details"].clone()), (StatusCode::TOO_MANY_REQUESTS, Some("DAILY_LIMIT"), json!({ "count": 10, "limit": 10 })), "{body}");
    let (status, body) = preview(&st, pid_a, job_a, WriteAction::SendMessage, Some(json!({ "text": "请问这个岗位还招人吗？" }))).await;
    assert_eq!(status, StatusCode::OK, "消息不受每日上限约束：{body}");
    ticket_of(&body);
}
