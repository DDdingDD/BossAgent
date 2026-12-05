//! 设置 REST（ARCH §9.2「设置」、附录 F）：`GET/PUT /api/settings`，按键校验类型与范围。
//!
//! 服务端维护的键（`boss.account_id`、`throttle.last_send_ts`、`throttle.greeting_count.*`、`breaker.*` 等）
//! 与经专用端点修改的键（`current_project`、`project.<id>.model`）在 PUT 中拒绝（400 VALIDATION）。

use axum::routing::{get, post};
use axum::{extract::State, Json, Router};
use serde_json::{json, Map, Value};

use super::{ok, JsonBody};
use crate::error::AppError;
use crate::messaging::AUDIT_BREAKER_RESET;
use crate::state::AppState;
use crate::storage::repos::settings::{
    SettingsRepo, KEY_CHROMEDRIVER_PATH, KEY_CHROMEDRIVER_PORT, KEY_CDP_PORT, KEY_UI_LOCALE, KEY_UI_THEME,
};
use crate::tasks::events::KIND_BREAKER_RESET;
use crate::util::now_iso;
use crate::zhipin::breaker::Scope;

pub const DEFAULT_LOCALE: &str = "zh-CN";
pub const DEFAULT_THEME: &str = "system";
const LOCALES: &[&str] = &["zh-CN", "en"];
const THEMES: &[&str] = &["light", "dark", "system"];

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/settings", get(get_settings).put(put_settings))
        .route("/settings/breaker/reset", post(reset_breaker))
}

/// 键的写入策略。
#[derive(Debug, PartialEq)]
enum KeyRule {
    /// 可写，按附录 F 校验。
    Writable,
    /// 由服务端维护或经专用端点修改；附带替代指引。
    Managed(&'static str),
}

fn key_rule(key: &str) -> Result<KeyRule, AppError> {
    use KeyRule::*;
    Ok(match key {
        "ui.locale" | "ui.theme" | "throttle.min_interval_s" | "throttle.daily_greetings" | KEY_CDP_PORT
        | KEY_CHROMEDRIVER_PORT | KEY_CHROMEDRIVER_PATH | "pi.package_dir" => Writable,
        "current_project" => Managed("请使用 POST /api/projects/:id/switch 切换方向"),
        "boss.account_id" => Managed("账号绑定由登录流程维护"),
        "schema_version" | "mcp.external_token_hash" => Managed("由服务端维护"),
        k if k.starts_with("project.") && k.ends_with(".model") => Managed("请使用 PUT /api/agent/model 选择模型"),
        k if k == "throttle.last_send_ts" || k.starts_with("throttle.greeting_count.") => Managed("由服务端维护"),
        k if k.starts_with("breaker.") => Managed("熔断状态只能经 POST /api/settings/breaker/reset 解除"),
        k if k.starts_with("login.cookie_expires_at.") || k.starts_with("filters.meta.") => Managed("由服务端维护"),
        _ => return Err(AppError::validation(format!("未知设置键：{key}"))),
    })
}

fn enum_value(key: &str, value: &Value, allowed: &'static [&'static str]) -> Result<String, AppError> {
    let s = value.as_str().unwrap_or_default();
    if allowed.contains(&s) {
        Ok(s.to_owned())
    } else {
        Err(AppError::validation(format!("{key} 必须是 {} 之一", allowed.join(" / "))))
    }
}

fn int_value(key: &str, value: &Value, min: i64, max: i64) -> Result<String, AppError> {
    match value.as_i64() {
        Some(n) if (min..=max).contains(&n) => Ok(n.to_string()),
        _ => Err(AppError::validation(format!("{key} 必须是 {min}–{max} 的整数"))),
    }
}

fn str_value(key: &str, value: &Value) -> Result<String, AppError> {
    value
        .as_str()
        .map(|s| s.trim().to_owned())
        .ok_or_else(|| AppError::validation(format!("{key} 必须是字符串")))
}

/// 附录 F 校验：返回实际存储的字符串值。
fn validate_value(key: &str, value: &Value) -> Result<String, AppError> {
    match key {
        "ui.locale" => enum_value(key, value, LOCALES),
        "ui.theme" => enum_value(key, value, THEMES),
        "throttle.min_interval_s" => int_value(key, value, 30, 3600),
        "throttle.daily_greetings" => int_value(key, value, 1, 50),
        KEY_CDP_PORT | KEY_CHROMEDRIVER_PORT => int_value(key, value, 1024, 65535),
        KEY_CHROMEDRIVER_PATH => {
            let s = str_value(key, value)?;
            if !s.is_empty() && !std::path::Path::new(&s).is_file() {
                return Err(AppError::validation(format!("{key} 指向的文件不存在：{s}")));
            }
            Ok(s)
        }
        "pi.package_dir" => {
            let s = str_value(key, value)?;
            if !s.is_empty() && !std::path::Path::new(&s).join("package.json").is_file() {
                return Err(AppError::validation(format!("{key} 目录下没有 package.json：{s}")));
            }
            Ok(s)
        }
        _ => Err(AppError::validation(format!("未知设置键：{key}"))),
    }
}

/// 存储的字符串 → 界面友好的类型化值（附录 F 的 int 键转为数字）。
fn typed(key: &str, raw: &str) -> Value {
    match key {
        "throttle.min_interval_s" | "throttle.daily_greetings" | KEY_CDP_PORT | KEY_CHROMEDRIVER_PORT | "current_project"
        | "schema_version" => raw.parse::<i64>().map(|n| json!(n)).unwrap_or_else(|_| json!(raw)),
        k if k.starts_with("breaker.") && k.ends_with(".open") => raw.parse::<bool>().map(|b| json!(b)).unwrap_or_else(|_| json!(raw)),
        _ => json!(raw),
    }
}

/// 全部设置（含 `ui.*` 默认值），类型化。`filters.meta.*` 是筛选项缓存（可能上百 KB），只经
/// `GET /api/jobs/filters/meta` 暴露，不进设置页。
pub async fn read_settings(state: &AppState) -> Result<Map<String, Value>, AppError> {
    let rows = state.db.with_conn(SettingsRepo::all).await?;
    let mut map = Map::new();
    map.insert(KEY_UI_LOCALE.into(), json!(DEFAULT_LOCALE));
    map.insert(KEY_UI_THEME.into(), json!(DEFAULT_THEME));
    for (k, v) in rows {
        if k.starts_with("filters.meta.") {
            continue;
        }
        map.insert(k.clone(), typed(&k, &v));
    }
    Ok(map)
}

async fn get_settings(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    Ok(ok(Value::Object(read_settings(&state).await?)))
}

async fn put_settings(State(state): State<AppState>, JsonBody(body): JsonBody) -> Result<Json<Value>, AppError> {
    let Some(entries) = body.as_object() else {
        return Err(AppError::validation("请求体必须是设置键值对象"));
    };
    if entries.is_empty() {
        return Err(AppError::validation("没有要修改的设置"));
    }
    // 先整体校验，再原子写入
    let mut validated = Vec::with_capacity(entries.len());
    for (key, value) in entries {
        match key_rule(key)? {
            KeyRule::Writable => validated.push((key.clone(), validate_value(key, value)?)),
            KeyRule::Managed(hint) => return Err(AppError::validation(format!("设置项 {key} 不可通过此接口修改：{hint}"))),
        }
    }
    let ts = now_iso();
    let to_write = validated.clone();
    state
        .db
        .with_conn(move |c| {
            for (k, v) in &to_write {
                SettingsRepo::set(c, k, v, &ts)?;
            }
            Ok(())
        })
        .await?;
    state
        .audit
        .record(
            "settings.update",
            None,
            None,
            None,
            "ok",
            json!({ "settings": Map::from_iter(validated.iter().map(|(k, v)| (k.clone(), Value::String(v.clone())))) }),
        )
        .await?;
    if validated.iter().any(|(k, _)| k == "pi.package_dir") {
        super::env::refresh(&state).await?;
        // Pi 包目录变化 → 后台重启当前方向的 Pi（无热重载）
        crate::agent::PiManager::spawn_restart(&state).await;
    }
    Ok(ok(Value::Object(read_settings(&state).await?)))
}

/// `POST /settings/breaker/reset` body `{scope: "send" | "page_write"}`：解除一个 scope 的熔断（ARCH §8.4）。
/// 重启不会自动解除，只能经这里；每次调用（含本就未熔断的 scope）都审计 `breaker.reset` 并发全局 `breaker.reset`。
async fn reset_breaker(State(state): State<AppState>, JsonBody(body): JsonBody) -> Result<Json<Value>, AppError> {
    let scope = body
        .get("scope")
        .and_then(Value::as_str)
        .and_then(Scope::parse)
        .ok_or_else(|| AppError::validation("scope 必须是 send 或 page_write"))?;
    let was_open = state.breaker.reset(&state.db, scope, &now_iso()).await?;
    let _ = state
        .audit
        .record(AUDIT_BREAKER_RESET, Some(scope.as_str()), None, None, "ok", json!({ "scope": scope, "was_open": was_open }))
        .await;
    state.task_events.publish(KIND_BREAKER_RESET, None, None, None, json!({ "scope": scope, "was_open": was_open }));
    Ok(ok(json!({ "scope": scope, "was_open": was_open, "breaker": state.breaker.snapshot() })))
}
