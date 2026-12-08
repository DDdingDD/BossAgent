//! REST 目录（ARCH §9.2）。成功响应统一为 `{"ok":true,"data":…}`，错误为 `AppError` 信封。

pub mod agent;
pub mod attempts;
pub mod audit;
pub mod browser;
pub mod candidates;
pub mod confirmations;
pub mod conversations;
pub mod dev;
pub mod diagnostics;
pub mod env;
pub mod health;
pub mod interviews;
pub mod jobs;
pub mod messaging;
pub mod profile;
pub mod projects;
pub mod resumes;
pub mod sessions;
pub mod settings;
pub mod suggestions;
pub mod system;
pub mod tailored;
pub mod tasks;

use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, FromRequestParts, Path as AxumPath, Request};
use axum::response::{IntoResponse, Response};
use axum::{routing::get, Json, Router};
use serde_json::{json, Value};

use crate::error::AppError;
use crate::state::AppState;
use crate::storage::repos::projects::Project;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/health", get(health::get_health))
        .route("/env", get(env::get_env))
        .route("/env/recheck", axum::routing::post(env::recheck))
        .merge(projects::router())
        .merge(jobs::router())
        .merge(candidates::router())
        .merge(resumes::router())
        .merge(profile::router())
        .merge(suggestions::router())
        .merge(tailored::router())
        .merge(interviews::router())
        .merge(conversations::router())
        .merge(messaging::router())
        .merge(attempts::router())
        .merge(audit::router())
        .merge(diagnostics::router())
        .merge(settings::router())
        .merge(confirmations::router())
        .merge(agent::router())
        .merge(sessions::router())
        .merge(system::router())
        .merge(tasks::router())
        .merge(browser::router())
        .fallback(|| async { AppError::not_found("接口不存在") })
}

/// 成功信封。
pub fn ok<T: serde::Serialize>(data: T) -> Json<Value> {
    Json(json!({ "ok": true, "data": data }))
}

/// 请求体 JSON（任意形状）；解析失败也走 `AppError` 信封而非 axum 默认的纯文本拒绝。
pub struct JsonBody(pub Value);

impl<S: Send + Sync> FromRequest<S> for JsonBody {
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<Value>::from_request(req, state).await {
            Ok(Json(v)) => Ok(Self(v)),
            Err(e) => Err(json_rejection(e).into_response()),
        }
    }
}

fn json_rejection(e: JsonRejection) -> AppError {
    // axum 的 `body_text()` 形如 "Failed to parse the request body as JSON: <serde 消息>"，只保留 serde 消息
    let detail = |e: &JsonRejection| {
        let text = e.body_text();
        text.split_once(": ").map_or(text.clone(), |(_, d)| d.to_owned())
    };
    match e {
        JsonRejection::JsonDataError(_) | JsonRejection::JsonSyntaxError(_) => {
            AppError::validation(format!("请求体不是合法 JSON：{}", detail(&e)))
        }
        JsonRejection::MissingJsonContentType(_) => AppError::validation("请求缺少 Content-Type: application/json"),
        other => AppError::validation(other.body_text()),
    }
}

/// 查询参数中的整数：`Query<Value>` 下所有值都是字符串，需按文本解析。
pub fn query_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub fn query_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// `?project_id=`：缺省不过滤；给了则必须是正整数（否则 400 VALIDATION）。
pub fn query_project_id(q: &Value) -> Result<Option<i64>, AppError> {
    match q.get("project_id") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => query_i64(v)
            .filter(|id| *id > 0)
            .map(Some)
            .ok_or_else(|| AppError::validation("project_id 必须是正整数")),
    }
}

/// `?project_id=`：缺省 → 当前方向（未选择方向 → 404）；给了则必须是正整数且方向存在。
/// 方向级 REST（岗位 / 候选 / 简历 / 建议 / 定制简历 / 档案）共用，范围永远由此决定而非请求体。
pub async fn scope_project(state: &AppState, q: &Value) -> Result<Project, AppError> {
    match query_project_id(q)? {
        Some(id) => state.require_project(id).await,
        None => state.require_current_project().await,
    }
}

/// 路径参数中的正整数 id；非法值 → 400 VALIDATION。
pub struct Id(pub i64);

impl<S: Send + Sync> FromRequestParts<S> for Id {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        match AxumPath::<i64>::from_request_parts(parts, state).await {
            Ok(AxumPath(id)) if id > 0 => Ok(Self(id)),
            Ok(_) => Err(AppError::validation("id 必须是正整数").into_response()),
            Err(e) => Err(AppError::validation(e.body_text()).into_response()),
        }
    }
}

/// 路径里的两个正整数 `(id, item_id)`（如 `/suggestions/{id}/items/{item_id}/rebind`）。axum 的 `Path` 一次取走全部
/// 路径段，所以两个参数必须由同一个提取器解析；`item_id` 须在 `i32` 范围内。非法值 → 400 VALIDATION。
pub struct ItemPath(pub i64, pub i32);

impl<S: Send + Sync> FromRequestParts<S> for ItemPath {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        match AxumPath::<(i64, i64)>::from_request_parts(parts, state).await {
            Ok(AxumPath((id, _))) if id <= 0 => Err(AppError::validation("id 必须是正整数").into_response()),
            Ok(AxumPath((id, item_id))) if item_id > 0 && item_id <= i32::MAX as i64 => Ok(Self(id, item_id as i32)),
            Ok(_) => Err(AppError::validation("item_id 必须是正整数").into_response()),
            Err(e) => Err(AppError::validation(e.body_text()).into_response()),
        }
    }
}

/// `?job_id=` / 其他可选的正整数过滤参数：缺省不过滤；给了则必须是正整数（否则 400 VALIDATION）。
pub fn optional_positive_query(q: &Value, key: &str) -> Result<Option<i64>, AppError> {
    match q.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => query_i64(v)
            .filter(|n| *n > 0)
            .map(Some)
            .ok_or_else(|| AppError::validation(format!("{key} 必须是正整数"))),
    }
}

/// 请求体里的正整数 `revision`（数字或数字字符串；写接口的乐观并发版本号）；缺失 / 非法 → 400 VALIDATION。
pub fn body_revision(body: &Value) -> Result<i32, AppError> {
    let invalid = || AppError::validation("revision 必须是正整数").with_details(json!({ "field": "revision", "reason": "invalid" }));
    match body.get("revision") {
        Some(v) => query_i64(v)
            .filter(|n| *n > 0)
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(invalid),
        None => Err(invalid()),
    }
}
