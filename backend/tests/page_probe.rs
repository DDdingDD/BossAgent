//! 只读页面探针（仅开发构建注册；ARCH §9.7）：WebDriver 只连进程内 mock（按脚本标记路由），断言探针绝不执行写脚本、
//! 唯一可能的点击是按 `encrypt_job_id` 命中的岗位卡片（`open_detail` 可关）、页面守卫失败零点击、报告里的会话文本只有长度、
//! 中途失败仍关闭会话并留下失败的步骤；以及非开发构建不注册路由、浏览器忙 409、无已登记实例 `LOGIN_REQUIRED`、
//! ChromeDriver 不可用 503。全程不附加任何真实 Chrome。

mod common;

use axum::http::{Method, StatusCode};
use bossagent_backend::browser::instance::BrowserInstance;
use bossagent_backend::browser::scripts;
use bossagent_backend::browser_lock::{LockKind, Owner};
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::settings::KEY_BOSS_ACCOUNT_ID;
use bossagent_backend::test_support::{app, body_json, headers, json_request, make_state, oneshot};
use common::jobs;
use common::mcp::{Server, TOKEN, bind, create_project_via_rest, rest, serve};
use common::webdriver_mock::{Reply, WebDriverMock};
use common::writes::{audit, detail_of, second_project};
use serde_json::{Value, json};

/// 已登记 Chrome 实例的假 pid（mock chromedriver 不会去连它的 CDP 端口）。
const CDP_PID: u32 = 4242;

struct Fixture {
    driver: WebDriverMock,
    server: Server,
    project_id: i64,
    job_id: i64,
    cdp_port: u16,
}

impl Fixture {
    fn state(&self) -> AppState {
        self.server.state.clone()
    }
}

/// 方向 + 六条岗位 + 已登记的「已登录 Chrome」+ 指向进程内 WebDriver mock 的 ChromeDriver 管理器。
async fn setup() -> Fixture {
    let dir = tempfile::tempdir().expect("temp home");
    let profile = dir.path().join("ws").join(".chrome_profile");
    let (listener, port) = bind().await;
    let mut state = make_state(dir.path(), Some(TOKEN), Some(5173), port);
    let driver = WebDriverMock::start().await;
    // 管理器必须在 serve 之前装进 state：服务任务持有的是 state 的克隆
    state.driver = driver.manager().into();
    let server = serve(dir, state, listener);
    let st = &server.state;
    let project_id = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    let job_id = jobs::seed(st, project_id).await["j1"];
    let cdp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let cdp_port = cdp.local_addr().unwrap().port();
    drop(cdp);
    st.browsers.register(BrowserInstance::new(cdp_port, CDP_PID, project_id, profile));
    Fixture { driver, server, project_id, job_id, cdp_port }
}

/// `POST /api/dev/page-probe?project_id=` body `{job_id, flow, open_detail?, city_code?}`。
async fn probe(st: &AppState, project_id: i64, body: Value) -> (StatusCode, Value) {
    rest(st, Method::POST, &format!("/api/dev/page-probe?project_id={project_id}"), Some(&body)).await
}

fn step_names(report: &Value) -> Vec<&str> {
    report["steps"].as_array().expect("steps").iter().map(|step| step["step"].as_str().expect("step name")).collect()
}

fn step<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|step| step["step"] == name)
        .unwrap_or_else(|| panic!("缺少步骤 {name}"))
}

/// mock 记录里的点击类脚本目标（`click_center` / `dom_click` 的第一个参数）。
fn click_targets(records: &common::webdriver_mock::Records) -> Vec<&Value> {
    records
        .scripts
        .iter()
        .filter(|(name, _)| name == "click_center" || name == "dom_click")
        .map(|(_, args)| &args[0])
        .collect()
}

#[tokio::test]
async fn greet_probe_reads_the_page_and_clicks_only_the_job_card() {
    let f = setup().await;
    let st = f.state();
    // 页面身份探针回报账号 1001（mock 缺省）：与全局绑定一致
    common::boss_mock::set_setting(&st, KEY_BOSS_ACCOUNT_ID, "1001").await;

    let (status, body) = probe(&st, f.project_id, json!({ "job_id": f.job_id, "flow": "greet" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let report = &body["data"];
    assert_eq!(
        (report["flow"].as_str(), report["ok"].as_bool(), report["clicks"].as_u64(), report["open_detail"].as_bool()),
        (Some("greet"), Some(true), Some(1), Some(true)),
        "{report}"
    );
    assert_eq!(
        (
            report["project_id"].as_i64(),
            report["job_id"].as_i64(),
            report["job_title"].as_str(),
            report["company"].as_str(),
            report["city"].as_str()
        ),
        (Some(f.project_id), Some(f.job_id), Some("Rust 开发工程师"), Some("字节跳动"), Some("上海"))
    );
    assert_eq!(report["chromedriver"]["running"], json!(true));
    assert_eq!(report["chromedriver"]["version"], json!("130.0.6723.70"));
    for key in ["started_at", "finished_at"] {
        assert!(report[key].as_str().is_some_and(|s| s.contains('T')), "{key}");
    }
    assert_eq!(
        step_names(report),
        [
            "page_guard",
            "identity",
            "navigate_jobs",
            "wait_for_card",
            "scroll_into_view",
            "read_card",
            "open_detail",
            "wait_for_detail_panel",
            "read_chat_button"
        ]
    );
    for step in report["steps"].as_array().unwrap() {
        assert_eq!(step["ok"], json!(true), "{step}");
        assert!(step["error"].is_null(), "{step}");
    }
    assert_eq!(
        step(report, "page_guard")["data"],
        json!({ "state": "ok", "url": "https://www.zhipin.com/web/geek/chat", "bodyLength": 150_000 })
    );
    assert_eq!(step(report, "identity")["data"], json!({ "identity": "account", "matchesBound": true }));
    let jobs_url = step(report, "navigate_jobs")["data"]["url"].as_str().unwrap();
    assert!(
        jobs_url.starts_with("https://www.zhipin.com/web/geek/jobs/?query=Rust+")
            && jobs_url.ends_with("&city=101020100"),
        "{jobs_url}"
    );
    assert_eq!(
        step(report, "wait_for_card")["data"]["candidates"],
        json!({ "a[href*='e-1']": 1, ".job-card-wrapper": 15 })
    );
    assert_eq!(
        step(report, "open_detail")["data"],
        json!({ "clicked": true, "fallback": false, "how": "encryptJobId", "x": 400, "y": 300 })
    );
    assert_eq!(step(report, "wait_for_detail_panel")["data"]["aligned"], json!(true));
    assert_eq!(step(report, "read_chat_button")["data"]["text"], json!("立即沟通"));

    // mock 记录：新会话能力只有 debuggerAddress；一次 Actions 点击（岗位卡片）；会话已关闭；执行的脚本全是只读脚本
    let records = f.driver.records();
    assert_eq!(
        records.new_sessions,
        vec![
            json!({ "capabilities": { "alwaysMatch": { "goog:chromeOptions": { "debuggerAddress": format!("127.0.0.1:{}", f.cdp_port) } } } })
        ]
    );
    assert_eq!((records.actions, records.deletes), (1, 1));
    assert_eq!(records.navigations, vec![jobs_url.to_owned()]);
    assert!(!records.timeouts.is_empty(), "新会话应设置脚本超时");
    assert_eq!(
        f.driver.script_names(),
        [
            "detect_page_state",
            "read_page_identity",
            "wait_for_card",
            "scroll_into_view",
            "read_card",
            "click_center",
            "wait_for_detail_panel",
            "read_chat_button"
        ]
    );
    assert!(records.scripts.iter().all(|(name, _)| !scripts::is_write_script(name)), "探针绝不执行写脚本");
    // 唯一的点击目标 = 岗位卡片链接（encrypt_job_id），不是任何按钮
    assert_eq!(click_targets(&records), vec![&scripts::job_card_target("e-j1")]);
    assert_eq!(
        records.scripts[2].1,
        vec![json!("e-j1"), json!("Rust 开发工程师"), json!("字节跳动"), json!(10_000u64)]
    );
    assert!(st.browser_lock.holder().is_none(), "探针结束后浏览器锁已释放");

    // 审计：一行 page.probe，只有流程 / 点击数 / 步骤计数
    let rows = audit(&st, "page.probe").await;
    assert_eq!(rows.len(), 1);
    let target = f.job_id.to_string();
    assert_eq!(
        (rows[0].result.as_str(), rows[0].target.as_deref(), rows[0].project_id),
        ("ok", Some(target.as_str()), Some(f.project_id))
    );
    assert_eq!(
        detail_of(&rows[0]),
        json!({ "flow": "greet", "open_detail": true, "clicks": 1, "steps": 9, "failed_steps": 0 })
    );
}

#[tokio::test]
async fn greet_probe_without_opening_detail_never_clicks_and_honours_the_city_override() {
    let f = setup().await;
    let st = f.state();
    let (status, body) = probe(
        &st,
        f.project_id,
        json!({ "job_id": f.job_id, "flow": "greet", "open_detail": false, "city_code": 101280600 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let report = &body["data"];
    assert_eq!(
        (report["ok"].clone(), report["clicks"].clone(), report["open_detail"].clone()),
        (json!(true), json!(0), json!(false))
    );
    assert_eq!(
        step_names(report),
        ["page_guard", "identity", "navigate_jobs", "wait_for_card", "scroll_into_view", "read_card", "open_detail"]
    );
    assert_eq!(step(report, "open_detail")["data"], json!({ "skipped": true, "reason": "disabled" }));
    let records = f.driver.records();
    assert_eq!((records.actions, records.deletes), (0, 1));
    assert!(click_targets(&records).is_empty());
    assert!(records.navigations[0].ends_with("&city=101280600"), "{}", records.navigations[0]);
    assert_eq!(
        detail_of(&audit(&st, "page.probe").await[0]),
        json!({ "flow": "greet", "open_detail": false, "clicks": 0, "steps": 7, "failed_steps": 0 })
    );
}

#[tokio::test]
async fn card_found_only_by_text_or_misaligned_panel_is_never_treated_as_the_target() {
    let f = setup().await;
    let st = f.state();
    // 卡片只是按「标题 + 公司」文本兜底命中：不能确定就是目标岗位 → 不点
    f.driver.override_reply(
        "wait_for_card",
        Reply::Value(json!({ "found": true, "byText": true, "timeout": false, "candidates": { "a[href*='e-1']": 0 } })),
    );
    let (status, body) = probe(&st, f.project_id, json!({ "job_id": f.job_id, "flow": "greet" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["ok"].clone(), body["data"]["clicks"].clone()), (json!(true), json!(0)));
    assert_eq!(
        step(&body["data"], "open_detail")["data"],
        json!({ "skipped": true, "reason": "card_not_located_by_id" })
    );
    assert!(click_targets(&f.driver.records()).is_empty());

    // 详情面板打开后核对不通过（不是目标岗位）：卡片点过了，但不再读按钮
    f.driver.override_reply(
        "wait_for_detail_panel",
        Reply::Value(json!({ "ready": true, "timeout": false, "aligned": false, "present": true, "hrefMatch": false, "idMatch": false, "titleMatch": false, "companyMatch": false })),
    );
    let (status, body) = probe(&st, f.project_id, json!({ "job_id": f.job_id, "flow": "greet" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let report = &body["data"];
    assert_eq!((report["ok"].clone(), report["clicks"].clone()), (json!(true), json!(1)));
    assert_eq!(step(report, "wait_for_detail_panel")["data"]["aligned"], json!(false));
    assert_eq!(step(report, "read_chat_button")["data"], json!({ "skipped": true, "reason": "panel_not_aligned" }));
    let records = f.driver.records();
    assert_eq!(records.actions, 1);
    assert!(!f.driver.script_names().contains(&"read_chat_button".to_owned()));
    assert_eq!(audit(&st, "page.probe").await.len(), 2);
}

#[tokio::test]
async fn message_and_exchange_flows_report_conversation_text_as_lengths_only() {
    let f = setup().await;
    let st = f.state();
    // 全局绑定了另一个账号：身份探针只记录「不一致」，不阻断只读探针
    common::boss_mock::set_setting(&st, KEY_BOSS_ACCOUNT_ID, "42").await;
    let item_text = "某公司 · Rust 开发 · 您好，我对这个职位很感兴趣";
    let last_text = "您好，我对这个职位很感兴趣，方便聊聊吗";

    let (status, body) =
        probe(&st, f.project_id, json!({ "job_id": f.job_id, "flow": "message", "open_detail": false })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let report = &body["data"];
    assert_eq!(
        (report["ok"].clone(), report["clicks"].clone(), report["flow"].clone()),
        (json!(true), json!(0), json!("message"))
    );
    assert_eq!(
        step_names(report),
        [
            "page_guard",
            "identity",
            "navigate_chat",
            "open_chat_page",
            "wait_for_chat_input",
            "read_last_outgoing",
            "read_exchange_state"
        ]
    );
    assert_eq!(step(report, "identity")["data"], json!({ "identity": "account", "matchesBound": false }));
    assert_eq!(step(report, "navigate_chat")["data"], json!({ "url": "https://www.zhipin.com/web/geek/chat" }));
    let opened = step(report, "open_chat_page");
    assert_eq!(opened["data"]["aligned"], json!(true));
    assert_eq!(opened["data"]["itemTextLength"].as_u64(), Some(item_text.chars().count() as u64));
    assert!(
        opened["data"].get("itemText").is_none() && opened["data"]["itemTextLength"].is_u64(),
        "{}",
        opened["data"]
    );
    let last = step(report, "read_last_outgoing");
    assert_eq!(last["data"]["textLength"].as_u64(), Some(last_text.chars().count() as u64));
    assert!(last["data"].get("text").is_none(), "{}", last["data"]);
    assert_eq!(step(report, "wait_for_chat_input")["data"]["inputSelector"], json!(".chat-input"));
    assert_eq!(step(report, "read_exchange_state")["data"]["button_text"], json!("换微信"));
    // 整份报告里没有会话文本
    let text = serde_json::to_string(report).unwrap();
    assert!(!text.contains("感兴趣") && !text.contains("方便聊聊"), "{text}");

    let (status, body) = probe(&st, f.project_id, json!({ "job_id": f.job_id, "flow": "exchange" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let report = &body["data"];
    assert_eq!((report["ok"].clone(), report["clicks"].clone()), (json!(true), json!(0)));
    assert_eq!(
        step_names(report),
        ["page_guard", "identity", "navigate_chat", "open_chat_page", "read_exchange_state", "wait_for_chat_input"]
    );
    assert_eq!(step(report, "read_exchange_state")["data"]["cards"], json!(0));
    assert_eq!(step(report, "read_exchange_state")["data"]["buttonCandidates"], json!({ ".btn-wechat": 1 }));

    // 两次探针都没有任何点击；会话列表定位只按岗位标识查列表项，不点它
    let records = f.driver.records();
    assert_eq!((records.actions, records.deletes), (0, 2));
    assert!(click_targets(&records).is_empty());
    assert_eq!(records.navigations, vec!["https://www.zhipin.com/web/geek/chat"; 2]);
    let open_args: Vec<&Vec<Value>> =
        records.scripts.iter().filter(|(name, _)| name == "open_chat_page").map(|(_, args)| args).collect();
    assert_eq!(
        open_args,
        vec![
            &vec![json!("j1"), json!("e-j1"), json!("Rust 开发工程师"), json!("字节跳动"), json!(8_000u64)];
            2
        ]
    );
    assert!(records.scripts.iter().all(|(name, _)| !scripts::is_write_script(name)));
}

#[tokio::test]
async fn page_guard_stops_the_probe_before_navigating_with_zero_clicks() {
    let f = setup().await;
    let st = f.state();
    // 安全验证页
    f.driver.report_page_url("https://www.zhipin.com/passport/zp/verify?seed=1");
    let (status, body) = probe(&st, f.project_id, json!({ "job_id": f.job_id, "flow": "greet" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let report = &body["data"];
    assert_eq!((report["ok"].clone(), report["clicks"].clone()), (json!(false), json!(0)));
    assert_eq!(step_names(report), ["page_guard"]);
    let guard = step(report, "page_guard");
    assert_eq!((guard["ok"].clone(), guard["data"].clone()), (json!(false), Value::Null));
    assert!(guard["error"].as_str().is_some_and(|e| e.starts_with("VERIFY_PAGE：")), "{guard}");
    let records = f.driver.records();
    assert_eq!((records.actions, records.deletes), (0, 1));
    assert_eq!(f.driver.script_names(), ["detect_page_state"]);
    assert!(records.navigations.is_empty(), "守卫失败不导航");
    let rows = audit(&st, "page.probe").await;
    assert_eq!((rows[0].result.as_str(), detail_of(&rows[0])["failed_steps"].clone()), ("error", json!(1)));

    // 登录页 / 登录态过期：同样零点击
    f.driver.report_page_url("https://www.zhipin.com/web/user/?ka=header-login");
    let (status, body) = probe(&st, f.project_id, json!({ "job_id": f.job_id, "flow": "message" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let report = &body["data"];
    assert_eq!(step_names(report), ["page_guard"]);
    assert!(
        step(report, "page_guard")["error"].as_str().is_some_and(|e| e.starts_with("COOKIE_EXPIRED：")),
        "{}",
        report["steps"]
    );
    assert_eq!(f.driver.records().actions, 0);
    assert!(st.browser_lock.holder().is_none());
}

#[tokio::test]
async fn failures_after_the_card_click_are_recorded_and_the_session_is_still_closed() {
    let f = setup().await;
    let st = f.state();
    // 点开详情后会话失效：该步记失败，后续步骤不再执行；会话仍被关闭
    f.driver.override_reply("wait_for_detail_panel", Reply::Error(404, "invalid session id"));
    let (status, body) = probe(&st, f.project_id, json!({ "job_id": f.job_id, "flow": "greet" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let report = &body["data"];
    assert_eq!((report["ok"].clone(), report["clicks"].clone()), (json!(false), json!(1)));
    assert_eq!(
        step_names(report),
        [
            "page_guard",
            "identity",
            "navigate_jobs",
            "wait_for_card",
            "scroll_into_view",
            "read_card",
            "open_detail",
            "wait_for_detail_panel"
        ]
    );
    let panel = step(report, "wait_for_detail_panel");
    assert_eq!((panel["ok"].clone(), panel["data"].clone()), (json!(false), Value::Null));
    assert_eq!(panel["error"], json!("PLATFORM_UNAVAILABLE：ChromeDriver 会话已失效"));
    assert_eq!(f.driver.records().deletes, 1);
    let rows = audit(&st, "page.probe").await;
    assert_eq!((rows[0].result.as_str(), detail_of(&rows[0])["failed_steps"].clone()), ("error", json!(1)));

    // 岗位缺少 encrypt_job_id：无法在页面上精确定位，导航之前就停下
    let job_id = f.job_id;
    st.db
        .with_conn(move |c| {
            c.execute("UPDATE jobs SET encrypt_job_id = NULL WHERE id = ?1", rusqlite::params![job_id])?;
            Ok(())
        })
        .await
        .unwrap();
    let (status, body) = probe(&st, f.project_id, json!({ "job_id": f.job_id, "flow": "greet" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let report = &body["data"];
    assert_eq!(step_names(report), ["page_guard", "identity", "wait_for_card"]);
    let card = step(report, "wait_for_card");
    assert_eq!(
        (card["ok"].clone(), card["error"].as_str().is_some_and(|e| e.starts_with("VALIDATION："))),
        (json!(false), true)
    );
    assert_eq!((report["clicks"].as_u64(), f.driver.records().navigations.len()), (Some(0), 1));
}

#[tokio::test]
async fn busy_browser_and_missing_login_instance_are_errors_without_page_io() {
    let f = setup().await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);

    // 浏览器被采集任务占用：409，不附加、不新建会话
    let collection =
        st.browser_lock.try_acquire(Owner::new(LockKind::Collection, pid, Some(99), None), &st.task_events).unwrap();
    let (status, body) = probe(&st, pid, json!({ "job_id": job_id, "flow": "greet" })).await;
    assert_eq!(
        (status, body["code"].as_str(), body["details"]["holder"]["kind"].as_str()),
        (StatusCode::CONFLICT, Some("BROWSER_BUSY"), Some("collection"))
    );
    assert!(f.driver.records().new_sessions.is_empty());
    assert!(audit(&st, "page.probe").await.is_empty());
    drop(collection);

    // 另一个方向没有已登记的 Chrome 实例：LOGIN_REQUIRED（即使 chromedriver 可用）
    let (other, ids) = second_project(&st).await;
    let (status, body) = probe(&st, other, json!({ "job_id": ids["j1"], "flow": "greet" })).await;
    assert_eq!(
        (status, body["code"].as_str(), body["details"]["reason"].as_str()),
        (StatusCode::CONFLICT, Some("LOGIN_REQUIRED"), Some("no_browser_instance"))
    );
    assert!(f.driver.records().new_sessions.is_empty());
    // 岗位不属于该方向 → 404，而不是跨方向读到别的岗位
    let (status, body) = probe(&st, other, json!({ "job_id": job_id, "flow": "greet" })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::NOT_FOUND, Some("NOT_FOUND")));
    assert!(st.browser_lock.holder().is_none());
}

#[tokio::test]
async fn unavailable_chromedriver_is_an_error_not_a_half_report() {
    let dir = tempfile::tempdir().expect("temp home");
    let (listener, port) = bind().await;
    // 默认的测试 ChromeDriver 操作集绝不拉起进程：附加失败 → 503
    let state = make_state(dir.path(), Some(TOKEN), Some(5173), port);
    let profile = dir.path().join("ws").join(".chrome_profile");
    let server = serve(dir, state, listener);
    let st = &server.state;
    let project_id = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    let job_id = jobs::seed(st, project_id).await["j1"];
    let cdp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let cdp_port = cdp.local_addr().unwrap().port();
    drop(cdp);
    st.browsers.register(BrowserInstance::new(cdp_port, CDP_PID, project_id, profile));
    let (status, body) = probe(st, project_id, json!({ "job_id": job_id, "flow": "greet" })).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("CHROMEDRIVER_UNAVAILABLE")));
    assert!(body.get("data").is_none() || body["data"].is_null(), "{body}");
    assert!(audit(st, "page.probe").await.is_empty());
    assert!(st.browser_lock.holder().is_none(), "附加失败后锁已释放");
}

#[tokio::test]
async fn probe_route_is_only_registered_in_dev_builds() {
    let dir = tempfile::tempdir().unwrap();
    let st = make_state(dir.path(), Some(TOKEN), None, 43127);
    let host = "127.0.0.1:43127";
    let req = json_request(
        Method::POST,
        "/api/dev/page-probe?project_id=1",
        headers(Some(TOKEN), host),
        &json!({ "job_id": 1, "flow": "greet" }),
    );
    let resp = oneshot(app(st), req).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(body_json(resp).await["code"], json!("NOT_FOUND"));
}

#[tokio::test]
async fn invalid_probe_requests_are_rejected() {
    let f = setup().await;
    let st = f.state();
    let (pid, job_id) = (f.project_id, f.job_id);
    for (body, message) in [
        (json!({ "flow": "greet" }), "job_id 必须是正整数"),
        (json!({ "job_id": 0, "flow": "greet" }), "job_id 必须是正整数"),
        (json!({ "job_id": "1", "flow": "greet" }), "job_id 必须是正整数"),
        (json!({ "job_id": job_id }), "flow 必须是 greet / message / exchange"),
        (json!({ "job_id": job_id, "flow": "nope" }), "flow 必须是 greet / message / exchange"),
        (json!({ "job_id": job_id, "flow": "greet", "open_detail": "yes" }), "open_detail 必须是布尔值"),
        (json!({ "job_id": job_id, "flow": "greet", "city_code": 0 }), "city_code 必须是正整数"),
        (json!({ "job_id": job_id, "flow": "greet", "city_code": "上海" }), "city_code 必须是正整数"),
    ] {
        let (status, rejected) = probe(&st, pid, body.clone()).await;
        assert_eq!((status, rejected["code"].as_str()), (StatusCode::BAD_REQUEST, Some("VALIDATION")), "{body}");
        assert_eq!(rejected["message"].as_str(), Some(message), "{body}");
    }
    // 不存在的岗位
    let (status, body) = probe(&st, pid, json!({ "job_id": 999_999, "flow": "greet" })).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    // 全部被拒在附加之前：没有任何 WebDriver 请求，也没有审计
    assert!(f.driver.records().new_sessions.is_empty());
    assert!(audit(&st, "page.probe").await.is_empty());
}
