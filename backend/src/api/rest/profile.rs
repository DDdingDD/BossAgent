//! 档案项 REST（ARCH §9.2、§7.8；PRD 3.4 / F-03-06、F-03-07）：列表 / 手动新增 / 编辑 / 批量确认与拒绝 / 合并 / 拆分 /
//! 画像摘要。方向取自 `?project_id=`（缺省当前方向）。简历来源的项只能由 MCP `upsert_profile_items` 写入（服务端定位原文）；
//! 领域逻辑见 [`crate::profile::items`]。

use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Id, JsonBody, ok, scope_project};
use crate::error::AppError;
use crate::profile::items::{self, NewItem, ProfilePatch, SplitPart, StatusChange};
use crate::profile::summary;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/profile/items", get(list).post(create))
        .route("/profile/items/confirm", post(confirm))
        .route("/profile/items/reject", post(reject))
        .route("/profile/items/merge", post(merge))
        .route("/profile/items/{id}", get(get_one).patch(edit))
        .route("/profile/items/{id}/split", post(split))
        .route("/profile/summary", get(summary))
}

fn parse_body<T: serde::de::DeserializeOwned>(body: &Value) -> Result<T, AppError> {
    serde_json::from_value(body.clone()).map_err(|e| AppError::validation(format!("请求体不合法：{e}")))
}

#[derive(Deserialize)]
struct IdsBody {
    ids: Vec<i64>,
}

/// `GET /profile/items/:id?project_id=` → `ProfileItemView`；他方向 / 不存在（含已合并 / 已拆分）→ 404。
async fn get_one(State(state): State<AppState>, Id(id): Id, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    Ok(ok(items::get(&state, project_id, id).await?))
}

/// `GET /profile/items?status=&kind=&cursor=&limit=&project_id=` → `{ items, next_cursor, counts }`。
async fn list(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let filter = items::parse_filter(&q, items::REST_LIMITS)?;
    Ok(ok(items::list(&state, project_id, &filter).await?))
}

/// `GET /profile/summary?project_id=` → 画像摘要（技能 / 年限 / 学历，只含已确认项）；没有已确认项 → `null`。
async fn summary(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let view = state.db.with_conn(move |c| summary::summary_view(c, project_id)).await?;
    Ok(ok(view))
}

/// `POST /profile/items?project_id=`：手动 / 对话来源的新项（`{ kind, label, detail, proficiency?, source, source_quote?, source_ref? }`）
/// → `ProfileItemView`（pending）。
async fn create(
    State(state): State<AppState>,
    Query(q): Query<Value>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let item = NewItem::from_json(&body)?;
    if item.source.trim() == "resume" {
        return Err(AppError::validation("简历来源的档案项只能由解析工具写入")
            .with_details(json!({ "field": "source", "reason": "resume_via_parser" })));
    }
    Ok(ok(items::create(&state, project_id, item).await?))
}

/// `PATCH /profile/items/:id?project_id=`：`{ label?, detail?, proficiency?, status? }`（`status` 只接受 `pending`，
/// 用于恢复已拒绝的项）→ `ProfileItemView`。
async fn edit(
    State(state): State<AppState>,
    Id(id): Id,
    Query(q): Query<Value>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let patch = ProfilePatch::from_json(&body)?;
    Ok(ok(items::patch(&state, project_id, id, patch).await?))
}

/// `POST /profile/items/confirm?project_id=`：`{ ids }`（全部须为 pending）→ `{ confirmed, counts }`。
async fn confirm(
    State(state): State<AppState>,
    Query(q): Query<Value>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let body: IdsBody = parse_body(&body)?;
    let out = items::set_status(&state, project_id, &body.ids, StatusChange::Confirm).await?;
    Ok(ok(json!({ "confirmed": out.affected, "counts": out.counts })))
}

/// `POST /profile/items/reject?project_id=`：`{ ids }`（pending / confirmed）→ `{ rejected, counts }`。
async fn reject(
    State(state): State<AppState>,
    Query(q): Query<Value>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let body: IdsBody = parse_body(&body)?;
    let out = items::set_status(&state, project_id, &body.ids, StatusChange::Reject).await?;
    Ok(ok(json!({ "rejected": out.affected, "counts": out.counts })))
}

#[derive(Deserialize)]
struct MergeBody {
    ids: Vec<i64>,
    label: String,
    detail: Value,
    #[serde(default)]
    proficiency: Option<String>,
}

/// `POST /profile/items/merge?project_id=`：`{ ids（≥ 2，同类型、均 pending）, label, detail, proficiency? }` → 新项。
async fn merge(
    State(state): State<AppState>,
    Query(q): Query<Value>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let body: MergeBody = parse_body(&body)?;
    Ok(ok(items::merge(&state, project_id, &body.ids, &body.label, body.detail, body.proficiency.as_deref()).await?))
}

#[derive(Deserialize)]
struct SplitBody {
    items: Vec<Value>,
}

/// `POST /profile/items/:id/split?project_id=`：`{ items: [{ label, detail, proficiency? }] }`（2–10，原项须 pending）→ `{ items }`。
async fn split(
    State(state): State<AppState>,
    Id(id): Id,
    Query(q): Query<Value>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    let body: SplitBody = parse_body(&body)?;
    let parts = SplitPart::from_json(&body.items)?;
    Ok(ok(json!({ "items": items::split(&state, project_id, id, parts).await? })))
}
