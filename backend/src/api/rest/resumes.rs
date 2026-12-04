//! 简历 REST（ARCH §9.2 / §7.8；PRD F-03-01 / F-03-05）：上传（`multipart/form-data`，字段 `file`）、版本列表、详情、提取文本。
//! 方向取自 `?project_id=`（缺省当前方向）；解析 / 落盘 / 审计见 [`crate::resumes::service`]。
//! multipart 提取器的拒绝与读取错误同样走 `AppError` 信封：请求不合法 → 400，请求体超过上限 → 按 `too_large` 报告。

use axum::extract::multipart::{Multipart, MultipartError, MultipartRejection};
use axum::extract::{DefaultBodyLimit, FromRequest, Query, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use super::{Id, ok, scope_project};
use crate::error::AppError;
use crate::resumes::parser::{MAX_BYTES, ParseError};
use crate::resumes::service;
use crate::state::AppState;

/// 上传路由的请求体上限：文件上限加 multipart 表单开销（定界符与各段头部）的余量。
pub const UPLOAD_BODY_LIMIT: usize = MAX_BYTES + 64 * 1024;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/resumes", get(list).post(upload).layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT)))
        .route("/resumes/{id}", get(get_one))
        .route("/resumes/{id}/text", get(text))
}

/// 上传的文件：multipart 中第一个名为 `file` 的字段。
pub struct UploadFile {
    pub file_name: String,
    pub bytes: Vec<u8>,
}

impl<S: Send + Sync> FromRequest<S> for UploadFile {
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let mut multipart = Multipart::from_request(req, state).await.map_err(|e| multipart_rejection(&e))?;
        let mut found = None;
        loop {
            match multipart.next_field().await.map_err(|e| multipart_error(&e))? {
                None => break,
                Some(field) if field.name() != Some("file") => continue,
                Some(field) => {
                    // 文件名交给服务层识别格式：缺失 / 无扩展名都按「不支持的格式」拒绝
                    let file_name = field.file_name().unwrap_or_default().to_owned();
                    let bytes = field.bytes().await.map_err(|e| multipart_error(&e))?.to_vec();
                    found = Some((file_name, bytes));
                    break;
                }
            }
        }
        let Some((file_name, bytes)) = found else {
            return Err(AppError::validation("缺少 file 字段")
                .with_details(json!({ "field": "file", "reason": "missing" }))
                .into_response());
        };
        Ok(Self { file_name, bytes })
    }
}

/// Content-Type 不是 multipart / 定界符非法 → 400。
fn multipart_rejection(e: &MultipartRejection) -> Response {
    AppError::validation(format!("上传请求必须是 multipart/form-data：{}", e.body_text())).into_response()
}

/// 读取字段失败：请求体超过上限 → 与业务侧大小校验同一错误；表单不完整 → 400；其余 → 500。
fn multipart_error(e: &MultipartError) -> Response {
    match e.status() {
        StatusCode::PAYLOAD_TOO_LARGE => AppError::from(ParseError::TooLarge).into_response(),
        StatusCode::BAD_REQUEST => {
            AppError::validation(format!("上传请求不是合法的 multipart/form-data：{e}")).into_response()
        }
        _ => AppError::internal(format!("读取上传内容失败：{e}")).into_response(),
    }
}

/// `GET /resumes?project_id=` → `{ items: ResumeView[] }`（版本降序）。
async fn list(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    Ok(ok(json!({ "items": service::list(&state, project_id).await? })))
}

/// `POST /resumes?project_id=`（multipart，字段 `file`；`.md .txt .pdf .docx`，≤ 10 MB）→ `ResumeView`（新版本）。
async fn upload(
    State(state): State<AppState>,
    Query(q): Query<Value>,
    file: UploadFile,
) -> Result<Json<Value>, AppError> {
    let project = scope_project(&state, &q).await?;
    Ok(ok(service::upload(&state, &project, &file.file_name, file.bytes).await?))
}

/// `GET /resumes/:id?project_id=` → `ResumeView`；他方向 / 不存在 → 404。
async fn get_one(State(state): State<AppState>, Id(id): Id, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    Ok(ok(service::get(&state, project_id, id).await?))
}

/// `GET /resumes/:id/text?project_id=` → `{ text, chars, truncated }`（≤ 200 KB）。
async fn text(State(state): State<AppState>, Id(id): Id, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project = scope_project(&state, &q).await?;
    Ok(ok(service::read_text(&state, &project, id).await?))
}
