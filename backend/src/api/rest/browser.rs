//! 浏览器 REST（PRD §3.9 交互细节「在浏览器中查看」；ARCH §9.2）：`POST /api/browser/focus?project_id=`。
//! 只把方向专属 Chrome 的标签带到前台，不点击、不导航已有标签；唯一实现见 [`crate::browser::focus`]。

use axum::extract::{Query, State};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::Value;

use super::{ok, scope_project};
use crate::browser::focus;
use crate::error::AppError;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/browser/focus", post(focus_window))
}

/// `POST /browser/focus?project_id=` → `{created, url}`：登录 / 采集 / 另一次切换占着浏览器 → 409 `BROWSER_BUSY`；
/// 同一方向的页面写进行中仍可切换（不新开标签）；没有已登记的 Chrome 实例或实例没有响应 → 409 `LOGIN_REQUIRED`。
async fn focus_window(State(state): State<AppState>, Query(q): Query<Value>) -> Result<Json<Value>, AppError> {
    let project_id = scope_project(&state, &q).await?.id;
    Ok(ok(focus::focus(&state, project_id).await?))
}
