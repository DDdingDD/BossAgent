//! `GET /api/health` / `GET /api/env` / `POST /api/env/recheck` 的真实字段（ARCH §9.2、§12.2）：`chromedriver` 段来自
//! `DriverManager` 的实际状态（未启动 / 启动失败 / 沿用端口上已有的外部 chromedriver），`env.chromedriver` 与 `env.worker`
//! 来自环境检测，`breaker` 是与 `task.snapshot` 同一份快照。测试里的 ChromeDriver 操作集绝不拉起进程；外部 chromedriver 用进程内 WebDriver mock。

mod common;

use axum::http::{Method, StatusCode};
use bossagent_backend::browser::driver::DriverSettings;
use bossagent_backend::error::ErrorCode;
use bossagent_backend::test_support::make_state;
use common::mcp::{TOKEN, rest};
use common::webdriver_mock::WebDriverMock;
use serde_json::{Value, json};

async fn health(state: &bossagent_backend::state::AppState) -> Value {
    let (status, body) = rest(state, Method::GET, "/api/health", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"].clone()
}

#[tokio::test]
async fn health_reports_the_real_chromedriver_state() {
    let dir = tempfile::tempdir().unwrap();
    let st = make_state(dir.path(), Some(TOKEN), Some(5173), 43127);

    // 未启动：running=false，无 pid / 端口 / 版本 / 错误
    let data = health(&st).await;
    assert_eq!(
        data["chromedriver"],
        json!({ "running": false, "pid": null, "port": null, "version": null, "owned": false })
    );
    assert_eq!(data["env"]["chromedriver"], json!("130.0.6723.70-test"));
    assert_eq!(data["breaker"]["send"]["open"], json!(false));
    assert_eq!(data["breaker"]["page_write"]["open"], json!(false));

    // 启动失败（设置项指向不存在的文件；测试操作集绝不拉起进程）：health 带失败原因
    let settings = DriverSettings { port: 9515, path: Some(r"C:\nowhere\chromedriver.exe".to_owned()) };
    let err = st.driver.ensure_started(&settings).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::ChromedriverUnavailable);
    let data = health(&st).await;
    assert_eq!(data["chromedriver"]["running"], json!(false));
    assert_eq!(data["chromedriver"]["error"], json!(err.message));
}

#[tokio::test]
async fn health_reports_an_external_chromedriver_with_its_version_after_probing() {
    let dir = tempfile::tempdir().unwrap();
    let mut st = make_state(dir.path(), Some(TOKEN), Some(5173), 43127);
    let mock = WebDriverMock::start().await;
    st.driver = mock.manager().into();
    let port: u16 = mock.base().rsplit(':').next().unwrap().parse().unwrap();

    // 登记即 running；不是本进程拉起的（退出时不结束它），版本要探测 /status 后才有。
    // 设置端口就取 mock 的端口：之后任何探测都只可能打到本 mock，绝不碰用户机器上真实的 9515
    let settings = DriverSettings { port, path: None };
    let data = health(&st).await;
    assert_eq!(
        data["chromedriver"],
        json!({ "running": true, "pid": null, "port": port, "version": null, "owned": false })
    );
    let running = st.driver.ensure_started(&settings).await.unwrap();
    assert_eq!((running.base, running.version.as_deref()), (mock.base(), Some("130.0.6723.70")));
    let data = health(&st).await;
    assert_eq!(
        data["chromedriver"],
        json!({ "running": true, "pid": null, "port": port, "version": "130.0.6723.70", "owned": false })
    );
    assert!(st.driver.shutdown().await.is_none(), "外部 chromedriver 不由本应用结束");

    // mock 停掉后再探测：回到未启动（端口已释放 → 连接拒绝 → 不会拉起任何进程）
    drop(mock);
    let err = st.driver.ensure_started(&settings).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::ChromedriverUnavailable);
    let data = health(&st).await;
    assert_eq!(
        (data["chromedriver"]["running"].clone(), data["chromedriver"]["error"].is_string()),
        (json!(false), true)
    );
}

#[tokio::test]
async fn env_report_includes_chromedriver_and_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let st = make_state(dir.path(), Some(TOKEN), Some(5173), 43127);
    let (status, body) = rest(&st, Method::GET, "/api/env", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["chromedriver"], json!({ "found": true, "version": "130.0.6723.70-test" }));
    assert_eq!(body["data"]["worker"], json!({ "found": true, "kind": "script" }));
    assert_eq!(body["data"]["all_ok"], json!(true));
    let mut keys: Vec<&str> = body["data"].as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["all_ok", "checked_at", "chrome", "chromedriver", "node", "pi", "python", "worker"]);
}

/// `POST /api/env/recheck` 按资源目录定位采集 sidecar（M6 阶段 C）：测试目录里没有任何 sidecar → 未找到 + 指引、`all_ok=false`；
/// 指向仓库 `resources/` → 开发态回退到 `../crawler/worker.py`。只断言 `worker` 与 health 摘要，其余各项取决于本机装了什么。
#[tokio::test]
async fn env_recheck_locates_the_sidecar_from_the_resource_dir() {
    let dir = tempfile::tempdir().unwrap();
    let st = make_state(dir.path(), Some(TOKEN), Some(5173), 43127);
    let (status, body) = rest(&st, Method::POST, "/api/env/recheck", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["worker"]["found"], json!(false));
    assert_eq!(body["data"]["worker"]["kind"], json!(null));
    assert!(body["data"]["worker"]["hint"].as_str().is_some_and(|h| h.contains("sidecar")), "{body}");
    assert_eq!(body["data"]["all_ok"], json!(false));
    // health 的 env 摘要取自同一份报告
    assert_eq!(health(&st).await["env"]["worker"], json!(null));

    let cfg = bossagent_backend::config::EnvConfig {
        home: dir.path().join("home2"),
        port: 43127,
        runtime_token: Some(TOKEN.to_owned()),
        resource_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("resources"),
        web_dir: None,
        dev: Some(5173),
    };
    let st = bossagent_backend::test_support::make_state_with_config(cfg, 43127);
    let (status, body) = rest(&st, Method::POST, "/api/env/recheck", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["worker"]["kind"], json!("script"));
    assert!(body["data"]["worker"]["path"].as_str().is_some_and(|p| p.ends_with("worker.py")), "{body}");
    assert_eq!(health(&st).await["env"]["worker"], json!("script"));
}
