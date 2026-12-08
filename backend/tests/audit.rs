//! 审计日志 REST（M6 审计查看器，ARCH §9.2、F-09-06）：筛选（方向 / 动作前缀 / 结果）与键集翻页。
//! 仓库层的筛选 / 转义 / 翻页边界见 `storage::repos::audit` 单测。

use axum::http::{Method, StatusCode};
use bossagent_backend::state::AppState;
use bossagent_backend::test_support::*;
use serde_json::{json, Value};

const TOKEN: &str = "t0k";
const PORT: u16 = 43129;
const HOST: &str = "127.0.0.1:43129";

fn h() -> axum::http::HeaderMap {
    headers(Some(TOKEN), HOST)
}

async fn get(st: &AppState, query: &str) -> (StatusCode, Value) {
    let resp = oneshot(app(st.clone()), request(Method::GET, &format!("/api/audit{query}"), h())).await;
    let status = resp.status();
    (status, body_json(resp).await)
}

fn actions(body: &Value) -> Vec<String> {
    body["data"]["items"].as_array().unwrap().iter().map(|a| a["action"].as_str().unwrap().to_owned()).collect()
}

#[tokio::test]
async fn filters_and_pages_by_keyset() {
    let (_dir, st) = {
        let dir = tempfile::tempdir().unwrap();
        let st = make_state(dir.path(), Some(TOKEN), Some(5173), PORT);
        (dir, st)
    };
    // 方向 1（成为当前方向）与方向 2：各留下 project.create
    for name in ["后端", "前端"] {
        let resp = oneshot(app(st.clone()), json_request(Method::POST, "/api/projects", h(), &json!({ "name": name }))).await;
        assert_eq!(resp.status(), StatusCode::OK);
    }
    for (project_id, action, result) in [
        (Some(1), "interview.create", "ok"),
        (Some(1), "interview.finish", "ok"),
        (Some(2), "interview.abort", "error"),
        (None, "pi.prompt", "ok"),
        (None, "pi.crashed", "error"),
        (None, "diagnostics.export", "ok"),
    ] {
        st.audit.record(action, Some("t"), project_id, None, result, json!({ "k": "v" })).await.unwrap();
    }

    // 缺省：全局、倒序、无更早记录时 next_cursor 为 null
    let (status, body) = get(&st, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let all = actions(&body);
    assert_eq!(all.len(), 8, "{all:?}");
    assert_eq!(all[0], "diagnostics.export");
    assert_eq!(all[1], "pi.crashed");
    assert_eq!(body["data"]["next_cursor"], Value::Null);
    // 视图字段齐全；detail 为解析后的 JSON
    assert_eq!(body["data"]["items"][0]["detail"], json!({ "k": "v" }));
    assert_eq!(body["data"]["items"][0]["target"], json!("t"));

    // 动作前缀（字面前缀，跨方向）· 结果筛选 · 方向筛选
    let (_, body) = get(&st, "?action=interview").await;
    assert_eq!(actions(&body), ["interview.abort", "interview.finish", "interview.create"]);
    let (_, body) = get(&st, "?action=pi.&result=error").await;
    assert_eq!(actions(&body), ["pi.crashed"]);
    let (_, body) = get(&st, "?action=%20pi.%20").await;
    assert_eq!(actions(&body), ["pi.crashed", "pi.prompt"]);
    let (_, body) = get(&st, "?project_id=1&action=interview").await;
    assert_eq!(actions(&body), ["interview.finish", "interview.create"]);
    // 空白筛选 = 不过滤
    let (_, body) = get(&st, "?action=&result=").await;
    assert_eq!(actions(&body).len(), 8);

    // 键集翻页：limit=3 逐页走完，页与页之间没有重复也没有遗漏
    let mut cursor: Option<i64> = None;
    let mut walked: Vec<String> = Vec::new();
    for _ in 0..10 {
        let query = match cursor {
            Some(id) => format!("?limit=3&cursor={id}"),
            None => "?limit=3".to_owned(),
        };
        let (_, body) = get(&st, &query).await;
        let page = actions(&body);
        assert!(page.len() <= 3, "{page:?}");
        walked.extend(page);
        match body["data"]["next_cursor"].as_i64() {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(walked, all);
    // 筛选下的翻页游标只在该筛选内有效
    let (_, body) = get(&st, "?action=interview&limit=2").await;
    let cursor_value = body["data"]["next_cursor"].as_i64().expect("more interview rows");
    let (_, body) = get(&st, &format!("?action=interview&limit=2&cursor={cursor_value}")).await;
    assert_eq!(actions(&body), ["interview.create"]);
    assert_eq!(body["data"]["next_cursor"], Value::Null);

    // 参数校验：游标 ≥ 1；字符串筛选有长度上限；limit 上限不变
    for query in ["?cursor=0", "?cursor=-5", "?cursor=abc", "?limit=501"] {
        let (status, body) = get(&st, query).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query} → {body}");
        assert_eq!(body["code"], json!("VALIDATION"), "{query}");
    }
    let (status, _) = get(&st, &format!("?action={}", "a".repeat(64))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = get(&st, &format!("?action={}", "a".repeat(65))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _) = get(&st, &format!("?result={}", "r".repeat(33))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // 审计读取本身不写审计
    let (_, body) = get(&st, "").await;
    assert!(actions(&body).iter().all(|a| a != "audit.list"));
}
