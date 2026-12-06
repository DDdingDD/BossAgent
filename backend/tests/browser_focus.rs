//! 「在浏览器中查看」（PRD §3.9 交互细节；ARCH §9.2 `POST /api/browser/focus`）：把方向专属 Chrome 的标签带到前台，让用户
//! 盯着真实点击——聊天页优先、其次任一 BOSS 页面、都没有才新开聊天页，不接管无关标签；登录 / 采集 / 另一次切换占着
//! 浏览器 → 409 `BROWSER_BUSY` 且不连调试端点；没有已登记实例 / 实例没有响应 → 409 `LOGIN_REQUIRED`；CDP 调用失败 →
//! 502 且不留下锁。返回值只有 URL，没有页面标题。
//! 只连进程内 CDP mock（`common::cdp_mock`），绝不连接用户真实的 Chrome 或固定的调试端口（9515 / 9333）。

mod common;

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use bossagent_backend::browser::instance::BrowserInstance;
use bossagent_backend::browser::message::CHAT_URL;
use bossagent_backend::browser_lock::{LockKind, Owner};
use bossagent_backend::state::AppState;
use common::boss_mock::free_port;
use common::cdp_mock::{CdpMock, Records, page_target};
use common::mcp::rest;
use common::mqtt_mock::MqttScript;
use common::writes::{CDP_PID, second_project, setup};
use serde_json::{Value, json};

const JOB_URL: &str = "https://www.zhipin.com/web/geek/job_detail?encryptJobId=e-j1&lid=a1";
const CHAT_TAB_URL: &str = "https://www.zhipin.com/web/geek/chat?ka=hr-chat";
const DEVTOOLS_URL: &str = "devtools://devtools/bundled/devtools_app.html";

async fn focus(st: &AppState, project_id: i64) -> (StatusCode, Value) {
    rest(st, Method::POST, &format!("/api/browser/focus?project_id={project_id}"), None).await
}

/// 把 `project_id` 方向的「已登录 Chrome 实例」登记到 `cdp` 的端口上。
fn register(st: &AppState, project_id: i64, cdp: &CdpMock) {
    st.browsers.register(BrowserInstance::new(cdp.port(), CDP_PID, project_id, st.cfg.home.join("ws").join(".chrome_profile")));
}

/// 等到 mock 上的连接数达到 `n`（3 s 超时）。
async fn wait_connections(cdp: &CdpMock, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while cdp.records().connections < n {
        assert!(Instant::now() < deadline, "等待第 {n} 条调试连接超时");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn the_chat_tab_is_brought_to_the_front_and_nothing_else_is_touched() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let cdp = CdpMock::start().await;
    register(&st, f.project_id, &cdp);
    // 连接建立时先来一条 CDP 事件：它不是任何调用的响应，必须被跳过
    cdp.event_on_connect();
    cdp.set_targets(vec![
        page_target("devtools", DEVTOOLS_URL),
        page_target("job", JOB_URL),
        json!({ "targetId": "worker", "type": "service_worker", "url": "https://www.zhipin.com/sw.js" }),
        page_target("chat", CHAT_TAB_URL),
    ]);

    let (status, body) = focus(&st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // 聊天页排在最后也被选中；只激活它，不新开标签
    assert_eq!(body["data"], json!({ "created": false, "url": CHAT_TAB_URL }));
    assert!(!body.to_string().contains("页面标题不应外传"), "返回值里只有 URL，没有页面标题：{body}");
    assert_eq!(
        cdp.records(),
        Records {
            connections: 1,
            calls: vec!["Target.getTargets".into(), "Target.activateTarget".into()],
            created: vec![],
            activated: vec!["chat".into()],
        }
    );
    assert!(st.browser_lock.holder().is_none(), "切完即释放浏览器锁");
}

#[tokio::test]
async fn any_boss_tab_is_used_and_the_chat_tab_is_opened_only_when_there_is_none() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let cdp = CdpMock::start().await;
    register(&st, f.project_id, &cdp);

    // 没有聊天页：任一 BOSS 页面（岗位详情页）被带到前台，不新开标签
    cdp.set_targets(vec![page_target("devtools", DEVTOOLS_URL), page_target("other", "https://example.com/"), page_target("job", JOB_URL)]);
    let (status, body) = focus(&st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"], json!({ "created": false, "url": JOB_URL }));

    // 一个 BOSS 标签都没有（只有 devtools 与其它站点）：新开聊天页并带到前台，不接管无关标签
    cdp.set_targets(vec![page_target("devtools", DEVTOOLS_URL), page_target("other", "https://example.com/")]);
    let (status, body) = focus(&st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"], json!({ "created": true, "url": CHAT_URL }));
    assert_eq!(
        cdp.records(),
        Records {
            connections: 2,
            calls: vec![
                "Target.getTargets".into(),
                "Target.activateTarget".into(),
                "Target.getTargets".into(),
                "Target.createTarget".into(),
                "Target.activateTarget".into(),
            ],
            created: vec![CHAT_URL.to_owned()],
            activated: vec!["job".to_owned(), "created-1".to_owned()],
        }
    );
}

#[tokio::test]
async fn a_busy_browser_is_reported_without_touching_cdp() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let cdp = CdpMock::start().await;
    register(&st, f.project_id, &cdp);
    cdp.set_targets(vec![page_target("chat", CHAT_TAB_URL)]);

    // 采集进行中：409，持有者信息完整，不连调试端点
    let collection = st.browser_lock.try_acquire(Owner::new(LockKind::Collection, f.project_id, Some(99), None), &st.task_events).unwrap();
    let (status, body) = focus(&st, f.project_id).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        (body["code"].as_str(), body["details"]["holder"]["kind"].as_str(), body["details"]["holder"]["task_id"].as_i64()),
        (Some("BROWSER_BUSY"), Some("collection"), Some(99))
    );
    assert!(body["message"].as_str().unwrap().contains("采集岗位"), "{}", body["message"]);
    assert_eq!(cdp.records(), Records::default(), "忙时不连调试端点");
    assert_eq!(st.browser_lock.holder().map(|h| h.kind), Some(LockKind::Collection), "失败的尝试不改写持有者");

    // 采集结束后可重试
    drop(collection);
    let (status, body) = focus(&st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // 切换进行中（调试端点不应答）再点一次：409，持有者是「切到浏览器窗口」
    cdp.hang("Target.getTargets");
    let (busy_st, pid) = (st.clone(), f.project_id);
    let first = tokio::spawn(async move { focus(&busy_st, pid).await });
    wait_connections(&cdp, 2).await;
    let (status, body) = focus(&st, f.project_id).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!((body["code"].as_str(), body["details"]["holder"]["kind"].as_str()), (Some("BROWSER_BUSY"), Some("focus")));
    assert_eq!(cdp.records().connections, 2, "被拒的请求不建新连接");
    assert_eq!(first.await.unwrap().0, StatusCode::BAD_GATEWAY, "第一次调用按单步超时结束");
    assert!(st.browser_lock.holder().is_none());
}

#[tokio::test]
async fn a_page_write_of_the_same_project_does_not_block_focusing_but_no_tab_is_opened() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let cdp = CdpMock::start().await;
    register(&st, f.project_id, &cdp);

    // 同一方向的页面写进行中：用户最需要看到窗口——照常切换，但不抢页面写的锁
    let write = st.browser_lock.try_acquire(Owner::new(LockKind::PageWrite, f.project_id, None, None), &st.task_events).unwrap();
    cdp.set_targets(vec![page_target("job", JOB_URL), page_target("chat", CHAT_TAB_URL)]);
    let (status, body) = focus(&st, f.project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"], json!({ "created": false, "url": CHAT_TAB_URL }));
    assert_eq!(st.browser_lock.holder().map(|h| h.kind), Some(LockKind::PageWrite), "锁仍归页面写");

    // 没有可带的标签：只报没切到，不在页面写进行中新开标签
    cdp.set_targets(vec![page_target("other", "https://example.com/")]);
    let (status, body) = focus(&st, f.project_id).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(body["message"].as_str().unwrap().contains("没有可带到前台的 BOSS 页面标签"), "{}", body["message"]);
    assert!(cdp.records().created.is_empty(), "页面写进行中不新开标签：{:?}", cdp.records());
    drop(write);

    // 他方向的页面写持锁：照常 409，不连本方向的调试端点
    let (other, _) = second_project(&st).await;
    let other_cdp = CdpMock::start().await;
    register(&st, other, &other_cdp);
    let foreign_write = st.browser_lock.try_acquire(Owner::new(LockKind::PageWrite, other, None, None), &st.task_events).unwrap();
    let (status, body) = focus(&st, f.project_id).await;
    assert_eq!(
        (status, body["code"].as_str(), body["details"]["holder"]["kind"].as_str()),
        (StatusCode::CONFLICT, Some("BROWSER_BUSY"), Some("page_write"))
    );
    assert_eq!(other_cdp.records(), Records::default());
    drop(foreign_write);
}

#[tokio::test]
async fn a_project_without_a_registered_chrome_instance_is_asked_to_refresh_the_login() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let cdp = CdpMock::start().await;
    register(&st, f.project_id, &cdp);
    cdp.set_targets(vec![page_target("chat", CHAT_TAB_URL)]);

    // 实例属于别的方向：不借用
    let (other, _) = second_project(&st).await;
    let (status, body) = focus(&st, other).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        (body["code"].as_str(), body["details"]["reason"].as_str(), body["details"]["login_state"].as_str()),
        (Some("LOGIN_REQUIRED"), Some("no_browser_instance"), Some("missing"))
    );
    assert_eq!(cdp.records(), Records::default());

    // 方向不存在：404，同样不连调试端点
    let (status, body) = focus(&st, 999_999).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::NOT_FOUND, Some("NOT_FOUND")));
    assert_eq!(cdp.records(), Records::default());
}

#[tokio::test]
async fn an_instance_that_does_not_answer_is_login_required() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    // 登记还在、端口上已经没有人监听（用户手动关掉了 Chrome）
    let port = free_port().await;
    st.browsers.register(BrowserInstance::new(port, CDP_PID, f.project_id, st.cfg.home.join("ws").join(".chrome_profile")));
    let (status, body) = focus(&st, f.project_id).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("LOGIN_REQUIRED"));
    assert_eq!(body["details"], json!({ "reason": "browser_unreachable" }));
    let message = body["message"].as_str().unwrap();
    assert!(message.contains("没有响应") && message.contains(&port.to_string()), "{message}");
    assert!(st.browser_lock.holder().is_none());
}

#[tokio::test]
async fn cdp_failures_are_local_bounded_and_leave_the_lock_free() {
    let f = setup(vec![], MqttScript::default()).await;
    let st = f.state();
    let cdp = CdpMock::start().await;
    register(&st, f.project_id, &cdp);
    cdp.set_targets(vec![page_target("chat", CHAT_TAB_URL)]);

    // ① activateTarget 回 CDP 错误：502，文案带原因；不影响页面，原样重试即可成功
    cdp.fail_next_activate("Target closed");
    let (status, body) = focus(&st, f.project_id).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["code"], json!("PLATFORM_UNAVAILABLE"));
    assert_eq!(body["details"], json!({ "reason": "focus_failed" }));
    let message = body["message"].as_str().unwrap();
    assert!(message.starts_with("未能切到浏览器窗口：Target.activateTarget 失败：Target closed"), "{message}");
    assert!(st.browser_lock.holder().is_none(), "失败也释放浏览器锁");
    let (status, body) = focus(&st, f.project_id).await;
    assert_eq!((status, body["data"]["url"].as_str()), (StatusCode::OK, Some(CHAT_TAB_URL)));

    // ② 调试端点报的不是本机登记端口：不连接
    let foreign = CdpMock::start().await;
    foreign.set_ws_url(&format!("ws://10.0.0.1:{}/devtools/browser/x", foreign.port()));
    assert_eq!(st.browsers.unregister(cdp.port()).map(|i| i.port), Some(cdp.port()));
    register(&st, f.project_id, &foreign);
    let (status, body) = focus(&st, f.project_id).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::INTERNAL_SERVER_ERROR, Some("INTERNAL")));
    assert!(body["message"].as_str().unwrap().contains("不是本机地址"), "{}", body["message"]);
    assert_eq!(foreign.records(), Records::default());
    assert!(st.browser_lock.holder().is_none());

    // ③ getTargets 永不应答：单步 2 s 超时 → 502
    cdp.hang("Target.getTargets");
    assert_eq!(st.browsers.unregister(foreign.port()).map(|i| i.port), Some(foreign.port()));
    register(&st, f.project_id, &cdp);
    let started = Instant::now();
    let (status, body) = focus(&st, f.project_id).await;
    let elapsed = started.elapsed();
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(body["message"].as_str().unwrap().contains("未能切到浏览器窗口：Target.getTargets 超时"), "{}", body["message"]);
    assert!(elapsed >= Duration::from_secs(2) && elapsed < Duration::from_secs(4), "{elapsed:?}");
    assert!(st.browser_lock.holder().is_none());
}
