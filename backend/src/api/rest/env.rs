//! `GET /api/env` · `POST /api/env/recheck`（ARCH §9.2「环境」）。

use axum::{Json, extract::State};
use serde_json::Value;
use tokio::task::spawn_blocking;

use super::ok;
use crate::env_detect::{EnvReport, detect};
use crate::error::AppError;
use crate::state::AppState;
use crate::storage::repos::settings::{KEY_CHROMEDRIVER_PATH, KEY_PI_PACKAGE_DIR, SettingsRepo};

pub async fn get_env(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let report = state.env_report.read().await.clone();
    Ok(ok(report))
}

pub async fn recheck(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let report = refresh(&state).await?;
    Ok(ok(report))
}

/// 按设置项 `pi.package_dir`（空 = 自动定位）与 `chromedriver.path`（空 = 自动定位）重新检测并更新缓存。
pub async fn refresh(state: &AppState) -> Result<EnvReport, AppError> {
    let pi_dir = state
        .db
        .with_conn(|c| SettingsRepo::get(c, KEY_PI_PACKAGE_DIR))
        .await
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty());
    let driver_path = state
        .db
        .with_conn(|c| SettingsRepo::get(c, KEY_CHROMEDRIVER_PATH))
        .await
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty());
    let home = state.paths.home.clone();
    let resource_dir = state.paths.resource_dir.clone();
    let report = spawn_blocking(move || detect(pi_dir.as_deref(), driver_path.as_deref(), &home, &resource_dir))
        .await
        .map_err(|e| AppError::internal(format!("环境检测任务失败：{e}")))?;
    *state.env_report.write().await = report.clone();
    Ok(report)
}
