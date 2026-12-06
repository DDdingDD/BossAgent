//! 集成测试与单元测试共用的装配工具（不参与生产逻辑）。

use std::path::Path;

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, Request};
use axum::response::Response;
use serde_json::Value;
use tower::ServiceExt;

use crate::api;
use crate::audit::AuditService;
use crate::browser::driver::{DriverCommand, DriverOps, DriverManager};
use crate::browser::webdriver::{DriverError, DriverStatus};
use crate::config::EnvConfig;
use crate::env_detect::{EnvReport, ToolReport};
use crate::state::{AppState, Shutdown};
use crate::storage::Db;

/// 测试默认的 ChromeDriver 操作：绝不拉起真实进程。需要页面通道的测试在 `serve()` 之前把 `state.driver`
/// 换成指向进程内 mock 的管理器（`tests/common/webdriver_mock.rs` 的 `manager()`：`with_external(mock 地址)`，
/// 操作集同样绝不拉起进程）。
struct NoDriver;

impl DriverOps for NoDriver {
    fn spawn(&self, _command: DriverCommand) -> futures_util::future::BoxFuture<'_, Result<u32, String>> {
        Box::pin(async { Err("测试不拉起真实 chromedriver".to_owned()) })
    }

    fn kill(&self, _pid: u32) -> futures_util::future::BoxFuture<'_, bool> {
        Box::pin(async { false })
    }

    fn image_name(&self, _pid: u32) -> futures_util::future::BoxFuture<'_, Result<Option<String>, String>> {
        Box::pin(async { Ok(None) })
    }

    fn status(&self, _base: &str) -> futures_util::future::BoxFuture<'_, Result<DriverStatus, DriverError>> {
        Box::pin(async { Err(DriverError::Unavailable("测试没有 chromedriver".to_owned())) })
    }
}

/// 以 `dir` 为 `BOSSAGENT_HOME` 装配一个隔离的 AppState（不执行环境检测，报告为占位）。
pub fn make_state(dir: &Path, token: Option<&str>, dev: Option<u16>, port: u16) -> AppState {
    let cfg = EnvConfig {
        home: dir.to_path_buf(),
        port,
        runtime_token: token.map(str::to_owned),
        resource_dir: dir.join("resources"),
        web_dir: None,
        dev,
    };
    make_state_with_config(cfg, port)
}

pub fn make_state_with_config(cfg: EnvConfig, port: u16) -> AppState {
    let paths = crate::config::Paths::from_config(&cfg);
    paths.ensure_dirs().expect("create test home");
    let db = Db::open(&paths.db).expect("open test db");
    let audit = AuditService::new(db.clone(), &paths.logs).expect("audit service");
    let env_report = EnvReport {
        checked_at: crate::util::now_iso(),
        node: ToolReport {
            found: true,
            version: Some("v24.0.0-test".into()),
            path: None,
            hint: None,
        },
        pi: ToolReport {
            found: true,
            version: Some("1.6.0-test".into()),
            path: None,
            hint: None,
        },
        python: ToolReport {
            found: true,
            version: Some("3.12.0-test".into()),
            path: None,
            hint: None,
        },
        chrome: ToolReport {
            found: true,
            version: Some("130.0.0.0-test".into()),
            path: None,
            hint: None,
        },
        chromedriver: ToolReport {
            found: true,
            version: Some("130.0.6723.70-test".into()),
            path: None,
            hint: None,
        },
        all_ok: true,
    };
    let (shutdown, _rx) = Shutdown::channel();
    // 测试默认不拉起 sidecar（需要真实进程的测试自行 spawn 并替换句柄），也不拉起 chromedriver（页面通道测试注入 mock）
    let driver = DriverManager::new(paths.home.clone(), std::sync::Arc::new(NoDriver));
    let state = AppState::new(cfg, paths, db, audit, env_report, port, shutdown, crate::tasks::sidecar::SidecarClient::detached(), driver.into());
    // 默认指向一个版本不受支持的假包：单元测试绝不拉起本机真实 Pi（locate 命中后不再回退到全局安装）；
    // 需要真实进程的测试自行把 pi.package_dir 覆盖为 mock 包目录
    let fake = state.paths.home.join(".no-pi");
    std::fs::create_dir_all(&fake).expect("create fake pi dir");
    std::fs::write(
        fake.join("package.json"),
        r#"{"name":"pi-fake","version":"0.0.0","bin":{"pi":"missing.js"}}"#,
    )
    .expect("write fake package.json");
    state
        .db
        .with_conn_blocking(|c| {
            crate::storage::repos::settings::SettingsRepo::set(
                c,
                crate::storage::repos::settings::KEY_PI_PACKAGE_DIR,
                fake.to_string_lossy().as_ref(),
                &crate::util::now_iso(),
            )
        })
        .expect("seed test pi.package_dir");
    state
}

/// 以 `token`（可为 `None` 表示不校验）与 `Host` 构造请求头。
pub fn headers(token: Option<&str>, host: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(header::HOST, HeaderValue::from_str(host).unwrap());
    if let Some(t) = token {
        h.insert(
            header::HeaderName::from_static(crate::api::auth::TOKEN_HEADER),
            HeaderValue::from_str(t).unwrap(),
        );
    }
    h
}

pub fn request(method: Method, uri: &str, headers: HeaderMap) -> Request<Body> {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    req.headers_mut().extend(headers);
    req
}

pub fn json_request(method: Method, uri: &str, headers: HeaderMap, body: &Value) -> Request<Body> {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    req.headers_mut().extend(headers);
    req
}

pub async fn oneshot(app: axum::Router, req: Request<Body>) -> Response<Body> {
    app.oneshot(req).await.expect("router is infallible")
}

pub async fn body_json(resp: Response<Body>) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("read body");
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// 构造带路由的测试应用。
pub fn app(state: AppState) -> axum::Router {
    api::build_router(state)
}
