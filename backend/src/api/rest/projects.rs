//! 方向 REST（ARCH §9.2「方向」）：列表 / 当前 / 概览 / 创建 / 切换 / 重命名 / 配置 / 删除。
//!
//! 创建与切换的领域逻辑以自由函数暴露，供 MCP `create_project` 工具（`mcp::tools::projects`）复用。

use std::path::Path;

use axum::routing::get;
use axum::{extract::State, Json, Router};
use serde::Serialize;
use serde_json::{json, Value};

use super::{ok, Id, JsonBody};
use crate::agent::PiManager;
use crate::browser_lock::{LockKind, Owner};
use crate::error::AppError;
use crate::jobs::config::{self, CollectionConfig};
use crate::state::AppState;
use crate::storage::repos::projects::{Project, ProjectRepo};
use crate::storage::repos::settings::{SettingsRepo, KEY_CURRENT_PROJECT};
use crate::util::now_iso;
use crate::workspace::{self, AgentsMdOutcome};

pub const NAME_MAX_CHARS: usize = 60;

/// 方向的 `config_json` 解析为 JSON；不是对象（历史数据 / 手工改库）视为空配置。
pub fn config_of(p: &Project) -> Value {
    serde_json::from_str(&p.config_json).unwrap_or_else(|_| Value::Object(Default::default()))
}

#[derive(Debug, Serialize)]
pub struct ProjectView {
    pub id: i64,
    pub name: String,
    /// 相对 `<HOME>` 的目录（ARCH §10.5）。
    pub workspace_dir: String,
    /// 绝对路径，供界面"打开目录"。
    pub workspace_path: String,
    /// 采集配置（规范化后的 6 个已知键 + 透传的未知键）。
    pub config: Value,
    pub created_at: String,
    pub updated_at: String,
    pub is_current: bool,
}

impl ProjectView {
    pub fn new(p: &Project, home: &Path, current: Option<i64>) -> Self {
        Self {
            id: p.id,
            name: p.name.clone(),
            workspace_dir: p.workspace_dir.clone(),
            workspace_path: home.join(&p.workspace_dir).display().to_string(),
            config: config_of(p),
            created_at: p.created_at.clone(),
            updated_at: p.updated_at.clone(),
            is_current: current == Some(p.id),
        }
    }

    pub fn into_value(self) -> Value {
        serde_json::to_value(self).expect("serialize project view")
    }
}

/// 视图附加 `AGENTS.md` 渲染结果（`written / unchanged / preserved / deferred`）。
pub fn view_with_agents_md(view: ProjectView, agents_md: AgentsMdOutcome) -> Value {
    let mut data = view.into_value();
    data["agents_md"] = json!(agents_md);
    data
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/projects", get(list).post(create))
        .route("/projects/current", get(current))
        .route("/projects/{id}", get(get_one).patch(rename).delete(delete_project))
        .route("/projects/{id}/overview", get(overview))
        .route("/projects/{id}/switch", axum::routing::post(switch))
        .route("/projects/{id}/config", axum::routing::put(update_config))
}

/// 方向名称校验：去首尾空白后 1..=60 个字符，不含控制字符。
pub fn validate_name(raw: &str) -> Result<String, AppError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(AppError::validation("方向名称不能为空"));
    }
    if name.chars().count() > NAME_MAX_CHARS {
        return Err(AppError::validation(format!("方向名称最多 {NAME_MAX_CHARS} 个字符")));
    }
    if name.chars().any(char::is_control) {
        return Err(AppError::validation("方向名称不能包含控制字符"));
    }
    Ok(name.to_owned())
}

/// 名称唯一（排除自身）；冲突 → 409 REV_CONFLICT。
pub async fn ensure_name_available(state: &AppState, name: &str, except_id: Option<i64>) -> Result<(), AppError> {
    let name = name.to_owned();
    let existing = state.db.with_conn(move |c| ProjectRepo::get_by_name(c, &name)).await?;
    match existing {
        Some(p) if Some(p.id) != except_id => Err(AppError::conflict("方向名称已存在")),
        _ => Ok(()),
    }
}

/// 创建方向：校验 → 入库（`projects/p_<id>`）→ 建目录 → `.pi/mcp.json` → `AGENTS.md`；首个方向自动成为当前方向。
/// `config` 可为空 / `null` / 部分采集配置，与 `PUT /config` 同一套校验与规范化。
pub async fn create_project(
    state: &AppState,
    raw_name: &str,
    config: Value,
) -> Result<(Project, AgentsMdOutcome), AppError> {
    let name = validate_name(raw_name)?;
    // 未提供 config（null）视为空对象
    let config = if config.is_null() { empty_object() } else { config };
    let merged = config::merge_patch(&Value::Null, &config).map_err(AppError::field_errors)?;
    workspace::ensure_no_agents_md_in_ancestors(&state.paths.home)?;
    ensure_name_available(state, &name, None).await?;

    let ts = now_iso();
    let config_json = merged.json.to_string();
    let id = {
        let (name, config_json, ts) = (name.clone(), config_json.clone(), ts.clone());
        state
            .db
            .with_conn(move |c| ProjectRepo::create(c, &name, &config_json, &ts))
            .await?
    };
    let project = state
        .db
        .with_conn(move |c| ProjectRepo::get(c, id))
        .await?
        .ok_or_else(|| AppError::internal("方向创建后未能读回"))?;

    let ws = state.workspace_for(&project);
    let outcome = match create_workspace_files(state, &project, &ws, &merged.config) {
        Ok(o) => o,
        Err(e) => {
            // 目录创建失败 → 回滚入库记录，避免出现"有记录无目录"的方向
            let _ = state.db.with_conn(move |c| ProjectRepo::delete(c, id)).await;
            return Err(e);
        }
    };

    let is_first = state.db.with_conn(ProjectRepo::count).await? <= 1;
    if is_first {
        state.set_current_project(id).await?;
    }
    state
        .audit
        .record(
            "project.create",
            Some(&id.to_string()),
            Some(id),
            None,
            "ok",
            json!({ "name": name, "agents_md": outcome, "is_current": is_first }),
        )
        .await?;
    Ok((project, outcome))
}

/// 建目录并渲染工作区文件；目录本身由 [`workspace::create_project_dirs`] 创建。
fn create_workspace_files(state: &AppState, project: &Project, ws: &Path, cfg: &CollectionConfig) -> Result<AgentsMdOutcome, AppError> {
    workspace::create_project_dirs(ws)?;
    workspace::ensure_mcp_json(ws, state.actual_port)?;
    workspace::render_agents_md(ws, &project.name, Some(&config::agents_md_section(cfg)))
}

/// 渲染该方向的 `AGENTS.md`（含「采集方向」段）。Pi 正在该方向运行时不改文件，
/// 下次启动 Pi 前由 `PiManager` 重渲染（ARCH §6.4「Pi 运行中不改」）。
pub fn agents_md_for(state: &AppState, project: &Project, cfg: &CollectionConfig) -> Result<AgentsMdOutcome, AppError> {
    if state.pi.is_running_for(project.id) {
        return Ok(AgentsMdOutcome::Deferred);
    }
    let ws = state.workspace_for(project);
    workspace::render_agents_md(&ws, &project.name, Some(&config::agents_md_section(cfg)))
}

pub async fn load_views(state: &AppState) -> Result<Vec<ProjectView>, AppError> {
    let current = state.current_project_id().await?;
    let home = state.paths.home.clone();
    state
        .db
        .with_conn(ProjectRepo::list)
        .await
        .map(|projects| projects.iter().map(|p| ProjectView::new(p, &home, current)).collect())
}

async fn list(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let items = load_views(&state).await?;
    Ok(ok(json!({ "items": items, "next_cursor": null })))
}

async fn current(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let current_id = state.current_project_id().await?;
    let project = state.require_current_project().await?;
    Ok(ok(ProjectView::new(&project, &state.paths.home, current_id)))
}

async fn get_one(State(state): State<AppState>, Id(id): Id) -> Result<Json<Value>, AppError> {
    let current = state.current_project_id().await?;
    let project = state.require_project(id).await?;
    Ok(ok(ProjectView::new(&project, &state.paths.home, current)))
}

/// 方向 + 统计（岗位 / 候选 / 简历 / 面试 / 会话数 / 最近采集时间），REST 与 MCP `get_project` 共用。
pub async fn overview_data(state: &AppState, id: i64) -> Result<Value, AppError> {
    let current = state.current_project_id().await?;
    let project = state.require_project(id).await?;
    let stats = state
        .db
        .with_conn(move |c| ProjectRepo::overview_stats(c, id))
        .await?;
    Ok(json!({
        "project": ProjectView::new(&project, &state.paths.home, current),
        "stats": stats,
    }))
}

async fn overview(State(state): State<AppState>, Id(id): Id) -> Result<Json<Value>, AppError> {
    Ok(ok(overview_data(&state, id).await?))
}

#[derive(serde::Deserialize)]
struct CreateBody {
    name: String,
    #[serde(default = "empty_object")]
    config: Value,
}

fn empty_object() -> Value {
    Value::Object(Default::default())
}

async fn create(State(state): State<AppState>, JsonBody(body): JsonBody) -> Result<Json<Value>, AppError> {
    let body: CreateBody =
        serde_json::from_value(body).map_err(|e| AppError::validation(format!("请求体不合法：{e}")))?;
    let (project, agents_md) = create_project(&state, &body.name, body.config).await?;
    let current = state.current_project_id().await?;
    // 首个方向自动成为当前方向 → 后台拉起 Pi（§7.3）；结果经 pi.state 广播
    if current == Some(project.id) {
        PiManager::spawn_start(&state);
    }
    Ok(ok(view_with_agents_md(ProjectView::new(&project, &state.paths.home, current), agents_md)))
}

/// 切换当前方向（§7.3）：同一方向重复切换不重启 Pi；跨方向 → `Switching` 后台重启，切换本身不因 Pi 失败而失败。
/// 离开的方向若还有进行中的面试，先中止它（AC-08-8）——Pi 重启后不再运行在那个方向的会话上。
pub async fn switch_project(state: &AppState, id: i64) -> Result<Project, AppError> {
    let project = state.require_project(id).await?;
    let before = state.current_project_id().await?;
    let from = before.filter(|from| *from != id);
    if let Some(from) = from {
        crate::interviews::abort_active_in_project(state, from, "project_switch").await?;
    }
    // 只让 current project 更新与创建互斥；不要在 interview_lock 内等待 Pi RPC。
    {
        let _guard = state.interview_lock.lock().await;
        state.set_current_project(id).await?;
    }
    // RPC / 设置窗口里创建的旧方向面试同样不能遗留在 active 状态。
    if let Some(from) = from {
        crate::interviews::abort_active_in_project(state, from, "project_switch").await?;
    }
    state
        .audit
        .record(
            "project.switch",
            Some(&id.to_string()),
            Some(id),
            None,
            "ok",
            json!({ "from": before, "name": project.name }),
        )
        .await?;
    if before != Some(id) {
        PiManager::spawn_switch(state, project.clone());
    }
    Ok(project)
}

async fn switch(State(state): State<AppState>, Id(id): Id) -> Result<Json<Value>, AppError> {
    let project = switch_project(&state, id).await?;
    Ok(ok(ProjectView::new(&project, &state.paths.home, Some(id))))
}

#[derive(serde::Deserialize)]
struct RenameBody {
    name: String,
}

async fn rename(
    State(state): State<AppState>,
    Id(id): Id,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, AppError> {
    let body: RenameBody =
        serde_json::from_value(body).map_err(|e| AppError::validation(format!("请求体不合法：{e}")))?;
    let name = validate_name(&body.name)?;
    let project = state.require_project(id).await?;
    ensure_name_available(&state, &name, Some(id)).await?;

    let ts = now_iso();
    let (name_for_db, ts_for_db) = (name.clone(), ts);
    state
        .db
        .with_conn(move |c| ProjectRepo::rename(c, id, &name_for_db, &ts_for_db))
        .await?;
    let updated = state.require_project(id).await?;
    let agents_md = agents_md_for(&state, &updated, &config::parse_lenient(&config_of(&updated)))?;
    state
        .audit
        .record(
            "project.rename",
            Some(&id.to_string()),
            Some(id),
            None,
            "ok",
            json!({ "from": project.name, "to": name, "agents_md": agents_md }),
        )
        .await?;
    let current = state.current_project_id().await?;
    Ok(ok(view_with_agents_md(ProjectView::new(&updated, &state.paths.home, current), agents_md)))
}

/// 更新采集配置（F-02-02）：PATCH 语义（未出现的键沿用已保存值），逐字段校验 → 400 `VALIDATION{errors[]}`；
/// 规范化后写回，并重渲染 `AGENTS.md`（Pi 运行中则推迟到下次启动）。REST 与 MCP `update_project_config` 共用。
pub async fn update_project_config(state: &AppState, id: i64, patch: &Value) -> Result<(Project, AgentsMdOutcome), AppError> {
    let project = state.require_project(id).await?;
    let merged = config::merge_patch(&config_of(&project), patch).map_err(AppError::field_errors)?;
    let ts = now_iso();
    let config_json = merged.json.to_string();
    state
        .db
        .with_conn(move |c| ProjectRepo::set_config(c, id, &config_json, &ts))
        .await?;
    let updated = state.require_project(id).await?;
    let agents_md = agents_md_for(state, &updated, &merged.config)?;
    let keys: Vec<String> = patch.as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
    state
        .audit
        .record(
            "project.config.update",
            Some(&id.to_string()),
            Some(id),
            None,
            "ok",
            json!({ "keys": keys, "agents_md": agents_md }),
        )
        .await?;
    Ok((updated, agents_md))
}

async fn update_config(
    State(state): State<AppState>,
    Id(id): Id,
    JsonBody(patch): JsonBody,
) -> Result<Json<Value>, AppError> {
    let (updated, agents_md) = update_project_config(&state, id, &patch).await?;
    let current = state.current_project_id().await?;
    Ok(ok(view_with_agents_md(ProjectView::new(&updated, &state.paths.home, current), agents_md)))
}

async fn delete_project(State(state): State<AppState>, Id(id): Id) -> Result<Json<Value>, AppError> {
    let project = state.require_project(id).await?;
    // 删除期间阻止新任务；已有任务（含启动中的 reservation）一律 409，避免删掉其任务行、日志与快照。
    let _slot = state.tasks.reserve()?;
    // 页面写不占任务队列，因此还需持有浏览器锁到删除结束；反向顺序会让新任务先占槽。
    let _browser = state.browser_lock.try_acquire(Owner::new(LockKind::ProjectDelete, id, None, None), &state.task_events)?;
    let was_current = state.current_project_id().await? == Some(id);

    // Pi 的 cwd 就是该工作区：必须先停进程（Windows 下目录被占用无法删除）
    if was_current {
        state.pi.stop(&state).await?;
    }
    // 先删记录（级联清理子表），再删目录；目录删除失败时记录已不存在，返回错误让界面提示手动清理
    state.db.with_conn(move |c| ProjectRepo::delete(c, id)).await?;
    if was_current {
        state.db.with_conn(|c| SettingsRepo::delete(c, KEY_CURRENT_PROJECT)).await?;
    }
    // 该方向的 Chrome 占着工作区目录（Windows 下无法删除）：先关闭已登记实例（ARCH §4.4）
    crate::browser::cdp::shutdown_project(&state, id).await;
    let dir_result =
        tokio::task::spawn_blocking(move || workspace::safe_delete(&state.paths.home, id)).await;
    let dir_error = match dir_result {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e.to_string()),
        Err(e) => Some(e.to_string()),
    };
    let result = if dir_error.is_none() { "ok" } else { "error" };
    state
        .audit
        .record(
            "project.delete",
            Some(&id.to_string()),
            None,
            None,
            result,
            json!({ "name": project.name, "was_current": was_current, "error": dir_error }),
        )
        .await?;
    if let Some(e) = dir_error {
        return Err(AppError::internal(format!("方向记录已删除，但目录删除失败：{e}")));
    }
    Ok(ok(json!({ "id": id, "was_current": was_current })))
}
