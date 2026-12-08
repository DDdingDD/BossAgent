//! `GET /api/diagnostics`（诊断包）· `GET /api/workspace/paths`（ARCH §9.2、§12.2；PRD F-09-05）。
//!
//! 诊断包只收集白名单文件并逐行打码（`diagnostics`）；这里只负责取齐快照、把组包放到阻塞线程、记审计
//! （detail 只有文件名与字节数）并设置下载响应头。审计在组包之后记录，所以导出记录本身不进包。

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::Response;
use axum::{Json, Router};
use serde_json::{json, Value};
use time::{UtcOffset, macros::format_description};
use tokio::task::spawn_blocking;

use super::ok;
use crate::diagnostics::{self, Inputs, ProjectInput};
use crate::error::AppError;
use crate::state::AppState;
use crate::storage::repos::audit::AuditQuery;
use crate::storage::repos::projects::ProjectRepo;
use crate::util::now_iso;

/// 审计尾部条数。
const AUDIT_TAIL: usize = 500;
/// 下载文件名里的时间戳（本地时区）。
const FILE_STAMP: &[time::format_description::FormatItem] = format_description!("[year][month][day]-[hour][minute][second]");

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/diagnostics", axum::routing::get(export))
        .route("/workspace/paths", axum::routing::get(workspace_paths))
}

/// 数据目录各路径（只读、不审计）：备份 = 关闭应用后整体复制 `home`。
async fn workspace_paths(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let paths = &state.paths;
    Ok(ok(json!({
        "home": paths.home.display().to_string(),
        "db": paths.db.display().to_string(),
        "projects": paths.projects_dir.display().to_string(),
        "logs": paths.logs.display().to_string(),
        "agent_pi": paths.agent_pi.display().to_string(),
        "resource_dir": paths.resource_dir.display().to_string(),
    })))
}

async fn export(State(state): State<AppState>) -> Result<Response, AppError> {
    let health = super::health::health_report(&state).await?;
    let env = state.env_report.read().await.clone();
    let settings = super::settings::read_settings(&state).await?;
    let audit_tail = state.audit.list_page(AuditQuery::default(), AUDIT_TAIL).await?;
    let projects = state
        .db
        .with_conn(|c| {
            Ok::<_, rusqlite::Error>(
                ProjectRepo::list(c)?
                    .into_iter()
                    .map(|p| ProjectInput { id: p.id, name: p.name, workspace_dir: p.workspace_dir })
                    .collect::<Vec<_>>(),
            )
        })
        .await?;
    // 审计尾部按 id 倒序取回；包里按时间正序（旧 → 新）
    let audit_tail = audit_tail.into_iter().rev().map(|row| {
        json!({
            "ts": row.ts,
            "project_id": row.project_id,
            "action": row.action,
            "target": row.target,
            "params_hash": row.params_hash,
            "result": row.result,
            "detail": row.detail_json.and_then(|d| serde_json::from_str::<Value>(&d).ok()),
        })
    });
    let now = time::OffsetDateTime::now_utc();
    let local = UtcOffset::current_local_offset().map(|offset| now.to_offset(offset)).unwrap_or(now);
    let stamp = local.format(FILE_STAMP).unwrap_or_else(|_| "now".to_owned());
    let inputs = Inputs {
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        created_at: now_iso(),
        modified: now,
        health,
        env: serde_json::to_value(&env).unwrap_or(Value::Null),
        settings: Value::Object(settings),
        projects,
        audit_tail: audit_tail.collect(),
    };
    let home = state.paths.home.clone();
    let bundle = spawn_blocking(move || diagnostics::build(&home, &inputs))
        .await
        .map_err(|e| AppError::internal(format!("诊断包生成任务失败：{e}")))??;
    let detail = json!({
        "files": bundle.files.iter().map(|f| &f.name).collect::<Vec<_>>(),
        "bytes": bundle.bytes.len(),
        "truncated": bundle.files.iter().filter(|f| f.truncated).map(|f| &f.name).collect::<Vec<_>>(),
        "omitted_task_logs": bundle.omitted_task_logs,
    });
    state.audit.record("diagnostics.export", None, None, None, "ok", detail).await?;
    let disposition = format!("attachment; filename=\"bossagent-diagnostics-{stamp}.zip\"");
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/zip")
        .header(header::CONTENT_DISPOSITION, disposition)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(bundle.bytes))
        .map_err(|e| AppError::internal(format!("构造诊断包响应失败：{e}")))
}
