//! Agent REST（ARCH §9.2、§9.3；F-04-04 / 06 / 07 / 08 / 11）：状态快照（含 `since` 补偿）、prompt / abort / restart
//! （`pinned_job_id` 固定岗位：须属于 Agent 当前方向）、消息与斜杠命令、模型选择、provider 配置（设置页表单需要，ARCH 未定义——M0 收尾回写 §9.2）、
//! 「从我的 Pi 配置导入」（ADR-031：预览只读不审计，导入写自管 `models.json` 后审计并重启）。
//!
//! 全部位于运行时令牌层之下；响应绝不包含 API Key（provider 只回 `api_key_set` 与掩码，ADR-021）。

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{ok, query_project_id, query_u64, JsonBody};
use crate::agent::{config_import, models, PiManager};
use crate::error::AppError;
use crate::state::AppState;
use crate::storage::repos::jobs::JobRepo;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/agent/state", axum::routing::get(get_state))
        .route("/agent/prompt", axum::routing::post(prompt))
        .route("/agent/abort", axum::routing::post(abort))
        .route("/agent/restart", axum::routing::post(restart))
        .route("/agent/messages", axum::routing::get(messages))
        .route("/agent/commands", axum::routing::get(commands))
        .route("/agent/models", axum::routing::get(list_models))
        .route("/agent/model", axum::routing::put(set_model))
        .route("/agent/providers", axum::routing::get(list_providers))
        .route("/agent/providers/{id}", axum::routing::put(upsert_provider).delete(delete_provider))
        .route("/agent/config-import/preview", axum::routing::post(import_preview))
        .route("/agent/config-import/apply", axum::routing::post(import_apply))
        .route("/agent/diagnostics", axum::routing::get(diagnostics))
}

/// `?since=<seq>`（补偿起点）与 `?project_id=`（事件过滤）；非法值 → 400。
fn parse_state_query(q: &Value) -> Result<(u64, Option<i64>), AppError> {
    let since = match q.get("since") {
        None | Some(Value::Null) => 0,
        Some(v) => query_u64(v).ok_or_else(|| AppError::validation("since 必须是非负整数"))?,
    };
    let project_id = query_project_id(q)?;
    Ok((since, project_id))
}

/// 快照 + `seq > since` 的方向事件（§9.3 补偿）。`events_complete=false` 表示更早的事件已被环形缓冲淘汰，
/// 客户端应刷新消息列表（`GET /api/agent/messages`）而不是假装事件完整。
async fn get_state(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let (since, project_id) = parse_state_query(&q)?;
    let snap = state.pi.snapshot();
    let (events, complete) = state.bus.replay_after(since, project_id.or(snap.project_id));
    let mut data = serde_json::to_value(&snap).map_err(|e| AppError::internal(e.to_string()))?;
    data["since"] = json!(since);
    data["events"] = json!(events);
    data["events_complete"] = json!(complete);
    Ok(ok(data))
}

#[derive(Deserialize)]
struct PromptBody {
    #[serde(default)]
    message: String,
    /// F-04-08：把这一轮对话固定到某个岗位。岗位必须属于 Agent 当前方向，否则 404 且不下发。
    #[serde(default)]
    pinned_job_id: Option<i64>,
}

async fn prompt(State(state): State<AppState>, JsonBody(body): JsonBody) -> Result<Json<Value>, AppError> {
    let body: PromptBody = serde_json::from_value(body).map_err(|e| AppError::validation(format!("请求体不合法：{e}")))?;
    if let Some(job_id) = body.pinned_job_id {
        check_pinned_job(&state, job_id).await?;
    }
    let disposition = state.pi.prompt(&state, &body.message).await?;
    Ok(ok(json!({ "disposition": disposition })))
}

/// 固定岗位须属于 Agent 当前方向（`JobRepo::get` 不按方向过滤，这里显式比对 `project_id`）；
/// 他方向的岗位与不存在的岗位同样报 404，不区分。
async fn check_pinned_job(state: &AppState, job_id: i64) -> Result<(), AppError> {
    let project_id = state.pi.snapshot().project_id;
    state
        .db
        .with_conn(move |c| Ok(JobRepo::get(c, job_id)?.filter(|job| Some(job.project_id) == project_id).map(|_| ())))
        .await?
        .ok_or_else(|| AppError::not_found("岗位不存在"))
}

async fn abort(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    state.pi.abort(&state).await?;
    Ok(ok(json!({})))
}

/// 重启在后台进行（停进程 → 重新拉起，最长约 25 s）；进度经 `/ws/agent` 的 `pi.state` 事件推送。
async fn restart(State(state): State<AppState>) -> Result<(StatusCode, Json<Value>), AppError> {
    PiManager::spawn_restart(&state).await;
    let snap = state.pi.snapshot();
    let data = serde_json::to_value(&snap).map_err(|e| AppError::internal(e.to_string()))?;
    Ok((StatusCode::ACCEPTED, ok(data)))
}

async fn messages(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let messages = state.pi.get_messages().await?;
    Ok(ok(json!({ "messages": messages })))
}

async fn commands(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let commands = state.pi.get_commands().await?;
    Ok(ok(json!({ "commands": commands })))
}

/// `Model` 对象的对外视图：只拷贝白名单字段（Pi 1.6 `get_available_models[]` / `get_state.model`）。
pub fn model_view(m: &Value) -> Value {
    let mut v = json!({ "provider": m["provider"], "id": m["id"], "name": m["name"] });
    for key in ["api", "reasoning", "input", "cost", "contextWindow", "maxTokens"] {
        if let Some(x) = m.get(key).filter(|x| !x.is_null()) {
            v[key] = x.clone();
        }
    }
    v
}

async fn list_models(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let list = state.pi.get_available_models().await?;
    let current = state.pi.snapshot().model.as_ref().and_then(models::model_ref);
    Ok(ok(json!({
        "current": current,
        "models": list.iter().map(model_view).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
struct ModelBody {
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model_id: String,
}

async fn set_model(State(state): State<AppState>, JsonBody(body): JsonBody) -> Result<Json<Value>, AppError> {
    let body: ModelBody = serde_json::from_value(body).map_err(|e| AppError::validation(format!("请求体不合法：{e}")))?;
    let model = state.pi.set_model(&state, &body.provider, &body.model_id).await?;
    Ok(ok(model_view(&model)))
}

async fn list_providers(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let paths = state.paths.clone();
    let providers = tokio::task::spawn_blocking(move || models::list_providers(&paths))
        .await
        .map_err(|e| AppError::internal(format!("读取 models.json 任务失败：{e}")))??;
    Ok(ok(json!({
        "providers": providers,
        "builtin": models::BUILTIN_PROVIDERS,
        "pi_status": state.pi.snapshot().status,
    })))
}

#[derive(Deserialize, Default)]
struct ProviderBody {
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    clear_api_key: bool,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    api: Option<String>,
    /// `[{id, name?}]`；缺省表示不改动已保存的模型列表。
    #[serde(default)]
    models: Option<Vec<ProviderModel>>,
}

#[derive(Deserialize)]
struct ProviderModel {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: Option<String>,
}

/// 表单 → 写入输入：未提交的字段沿用 `models.json` 中该 provider 的现有值。
fn provider_input(id: String, body: ProviderBody, current: &Value) -> models::ProviderInput {
    let trimmed = |v: &Option<String>| v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let saved_models = || {
        current["models"]
            .as_array()
            .map(|a| a.iter().map(|m| (m["id"].as_str().unwrap_or_default().to_owned(), m["name"].as_str().map(str::to_owned))).collect())
            .unwrap_or_default()
    };
    models::ProviderInput {
        id,
        api_key: body.api_key.filter(|k| !k.trim().is_empty()),
        clear_api_key: body.clear_api_key,
        base_url: trimmed(&body.base_url).or_else(|| current["baseUrl"].as_str().map(str::to_owned)),
        api: trimmed(&body.api).or_else(|| current["api"].as_str().map(str::to_owned)),
        models: body.models.map(|list| list.into_iter().map(|m| (m.id, m.name)).collect()).unwrap_or_else(saved_models),
    }
}

/// 设置页保存一个 provider → 写 `models.json` → Pi 无热重载，有进程则重启（ADR-021）。
async fn upsert_provider(
    State(state): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, AppError> {
    let body: ProviderBody = serde_json::from_value(body).map_err(|e| AppError::validation(format!("请求体不合法：{e}")))?;
    let existing = {
        let paths = state.paths.clone();
        let id = id.clone();
        tokio::task::spawn_blocking(move || models::read_raw(&paths).map(|root| root.get("providers").and_then(|p| p.get(&id)).cloned().unwrap_or(Value::Null)))
            .await
            .map_err(|e| AppError::internal(format!("读取 models.json 任务失败：{e}")))?
            .unwrap_or(Value::Null)
    };
    let input = provider_input(id.clone(), body, &existing);
    let key_set = input.api_key.is_some();
    tokio::task::spawn_blocking({
        let paths = state.paths.clone();
        move || models::upsert_provider(&paths, &input)
    })
    .await
    .map_err(|e| AppError::internal(format!("写入 models.json 任务失败：{e}")))??;
    // 审计只记 provider id 与"是否设置了 Key"，绝不记 Key 本身
    let _ = state.audit.record("pi.provider.upsert", Some(&id), None, None, "ok", json!({ "api_key_set": key_set })).await;
    restart_after_config_change(&state).await;
    let want = id;
    let view = tokio::task::spawn_blocking({
        let paths = state.paths.clone();
        move || models::list_providers(&paths).ok().and_then(|list| list.into_iter().find(|p| p.id == want))
    })
    .await
    .map_err(|e| AppError::internal(e.to_string()))?;
    Ok(ok(view))
}

async fn delete_provider(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, AppError> {
    let (paths, target) = (state.paths.clone(), id.clone());
    let removed = tokio::task::spawn_blocking(move || models::remove_provider(&paths, &target))
        .await
        .map_err(|e| AppError::internal(format!("写入 models.json 任务失败：{e}")))??;
    if !removed {
        return Err(AppError::not_found(format!("provider {id} 不存在")));
    }
    let _ = state.audit.record("pi.provider.remove", Some(&id), None, None, "ok", json!({})).await;
    restart_after_config_change(&state).await;
    Ok(ok(json!({})))
}

/// Pi 无热重载：provider 增删后重启（无方向 / Idle 时不重启）。
async fn restart_after_config_change(state: &AppState) {
    PiManager::spawn_restart(state).await;
}

#[derive(Deserialize, Default)]
struct ImportBody {
    /// 源目录；缺省或空白 → `~/.pi/agent`
    #[serde(default)]
    source_dir: Option<String>,
    #[serde(default)]
    picks: Vec<config_import::Pick>,
}

/// 模板 `$NAME` 按后端进程自己的环境解析（自管 Pi 的环境是白名单，模板原样复制过去解析不到）；空值视为未设置。
fn process_env(name: &str) -> Option<String> {
    std::env::var_os(name).map(|v| v.to_string_lossy().into_owned()).filter(|v| !v.is_empty())
}

/// 「从我的 Pi 配置导入」第一步（ADR-031）：只读预览源目录里的 provider 与可导入性。不写任何文件，不审计；
/// 响应里只有打码后的 Key。
async fn import_preview(State(state): State<AppState>, JsonBody(body): JsonBody) -> Result<Json<Value>, AppError> {
    let body: ImportBody = serde_json::from_value(body).map_err(|e| AppError::validation(format!("请求体不合法：{e}")))?;
    let paths = state.paths.clone();
    let preview = tokio::task::spawn_blocking(move || {
        let source = config_import::resolve_source(&paths, body.source_dir.as_deref())?;
        config_import::preview(&paths, &source, &process_env)
    })
    .await
    .map_err(|e| AppError::internal(format!("读取 Pi 配置任务失败：{e}")))??;
    Ok(ok(serde_json::to_value(&preview).map_err(|e| AppError::internal(e.to_string()))?))
}

/// 第二步：把勾选的 provider 节点复制进自管 `models.json`（全部校验通过才写一次）。只记 provider id、来源类型与计数——
/// 不含密钥，也不含源目录路径；确有写入才重启 Pi。
async fn import_apply(State(state): State<AppState>, JsonBody(body): JsonBody) -> Result<Json<Value>, AppError> {
    let body: ImportBody = serde_json::from_value(body).map_err(|e| AppError::validation(format!("请求体不合法：{e}")))?;
    if body.picks.is_empty() {
        return Err(AppError::validation("请至少选择一个 provider"));
    }
    let paths = state.paths.clone();
    let (outcome, source_kind) = tokio::task::spawn_blocking(move || {
        let source = config_import::resolve_source(&paths, body.source_dir.as_deref())?;
        let outcome = config_import::apply(&paths, &source, &body.picks, &process_env)?;
        Ok::<_, AppError>((outcome, source.kind))
    })
    .await
    .map_err(|e| AppError::internal(format!("导入 Pi 配置任务失败：{e}")))??;
    let _ = state
        .audit
        .record(
            "pi.config.import",
            None,
            None,
            None,
            "ok",
            json!({
                "providers": outcome.imported.iter().chain(&outcome.overwritten).chain(&outcome.skipped).collect::<Vec<_>>(),
                "source_kind": source_kind,
                "imported": outcome.imported.len(),
                "overwritten": outcome.overwritten.len(),
                "skipped": outcome.skipped.len(),
            }),
        )
        .await;
    if outcome.written() > 0 {
        restart_after_config_change(&state).await;
    }
    Ok(ok(json!({ "imported": outcome.imported, "overwritten": outcome.overwritten, "skipped": outcome.skipped })))
}

async fn diagnostics(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let mut data = state.pi.diagnostics().await;
    data["stderr_tail"] = json!(state.pi.stderr_tail());
    data["status"] = json!(state.pi.snapshot().status);
    if let Ok(raw) = state.pi.raw_state().await {
        data["raw_state"] = raw;
    }
    Ok(ok(data))
}
