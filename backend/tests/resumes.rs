//! 简历 REST（ARCH §9.2 / §7.8；PRD F-03-01 / F-03-05）：multipart 上传 → 版本历史 → 详情 / 提取文本；
//! 校验错误（格式 / 大小 / 损坏 / 缺字段 / 非 multipart）；方向隔离；落盘位置；审计。

mod common;

use axum::body::Body;
use axum::http::{Method, StatusCode, header};
use bossagent_backend::resumes::parser::MAX_BYTES;
use bossagent_backend::state::AppState;
use bossagent_backend::storage::repos::audit::AuditRepo;
use bossagent_backend::test_support::{app, body_json, headers, oneshot};
use common::mcp::{Server, TOKEN, create_project_via_rest, rest, spawn_server};
use common::wait_pi_crashed;
use serde_json::{Value, json};

const MD: &str = "# 张三的简历\n\n后端工程师，五年 Rust 经验，熟悉 Tokio 与 Axum。\n";
const BOUNDARY: &str = "BossAgentBoundary7f3a";

/// 最简 multipart/form-data：一个带文件名的字段。
fn multipart(uri: &str, content_type: &str, field: &str, file_name: &str, content: &[u8]) -> axum::http::Request<Body> {
    let mut body = format!(
        "--{BOUNDARY}\r\ncontent-disposition: form-data; name=\"{field}\"; filename=\"{file_name}\"\r\n\
         content-type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    axum::http::Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .unwrap()
}

async fn send(state: &AppState, mut req: axum::http::Request<Body>) -> (StatusCode, Value) {
    req.headers_mut().extend(headers(Some(TOKEN), &format!("127.0.0.1:{}", state.actual_port)));
    let resp = oneshot(app(state.clone()), req).await;
    let status = resp.status();
    (status, body_json(resp).await)
}

async fn upload(state: &AppState, uri: &str, file_name: &str, content: &[u8]) -> (StatusCode, Value) {
    let content_type = format!("multipart/form-data; boundary={BOUNDARY}");
    send(state, multipart(uri, &content_type, "file", file_name, content)).await
}

fn versions(body: &Value) -> Vec<i64> {
    body["data"]["items"].as_array().expect("items").iter().map(|r| r["version"].as_i64().unwrap()).collect()
}

#[tokio::test]
async fn upload_creates_versions_and_reads_back_text() {
    let server: Server = spawn_server().await;
    let st = &server.state;
    let project = create_project_via_rest(st, "后端").await;
    let pid = project["id"].as_i64().unwrap();
    let other = create_project_via_rest(st, "前端").await["id"].as_i64().unwrap();
    wait_pi_crashed(st).await;

    // v1：md → 原件 + 提取文本落在 <workspace>/resume/
    let (status, body) = upload(st, "/api/resumes", "C:\\fakepath\\张三简历.md", MD.as_bytes()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let v1 = body["data"].clone();
    assert_eq!(
        (v1["version"].as_i64(), v1["format"].as_str(), v1["project_id"].as_i64()),
        (Some(1), Some("md"), Some(pid))
    );
    assert_eq!(v1["file_name"], json!("v1-张三简历.md"));
    assert_eq!((v1["needs_ocr"].as_bool(), v1["revision"].as_i64()), (Some(false), Some(1)));
    let id1 = v1["id"].as_i64().unwrap();
    let dir = server.dir.path().join(format!("projects/p_{pid}")).join("resume");
    assert_eq!(std::fs::read_to_string(dir.join("v1-张三简历.md")).unwrap(), MD);
    assert_eq!(std::fs::read_to_string(dir.join("v1-张三简历.txt")).unwrap(), MD);

    // 文本：与 text_chars 一致、未截断
    let (status, body) = rest(st, Method::GET, &format!("/api/resumes/{id1}/text"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["text"], json!(MD));
    assert_eq!(body["data"]["truncated"], json!(false));
    assert_eq!(body["data"]["chars"], v1["text_chars"]);
    assert_eq!(v1["text_chars"].as_u64().unwrap(), MD.chars().filter(|c| !c.is_whitespace()).count() as u64);

    // 同名再传 → v2；txt 原件与文本并存；列表新版本在前；详情
    let (status, body) = upload(st, "/api/resumes", "张三简历.txt", "第二版简历，内容不同。".as_bytes()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let v2 = body["data"].clone();
    assert_eq!(v2["version"], json!(2));
    assert_eq!(v2["file_name"], json!("v2-张三简历.txt"));
    assert!(dir.join("v2-张三简历.txt").exists() && dir.join("v2-张三简历.utf8.txt").exists());
    let (status, body) = rest(st, Method::GET, "/api/resumes", None).await;
    assert_eq!((status, versions(&body)), (StatusCode::OK, vec![2, 1]));
    let (status, body) = rest(st, Method::GET, &format!("/api/resumes/{id1}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"], v1);

    // 空文档：入库但需 OCR
    let (status, body) = upload(st, "/api/resumes", "空白.txt", b"  \n ").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["version"].as_i64(), body["data"]["needs_ocr"].as_bool()), (Some(3), Some(true)));

    // 校验错误：不入库、不占版本号
    let (status, body) = upload(st, "/api/resumes", "简历.exe", b"MZ").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        (body["code"].as_str(), body["details"]["field"].as_str(), body["details"]["reason"].as_str()),
        (Some("VALIDATION"), Some("file"), Some("unsupported_format"))
    );
    let (status, body) = upload(st, "/api/resumes", "坏文件.pdf", b"%PDF-1.4 garbage").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!((body["code"].as_str(), body["details"]["reason"].as_str()), (Some("PARSE_FAILED"), Some("corrupt")));
    let (status, body) = upload(st, "/api/resumes", "big.txt", &vec![b'a'; MAX_BYTES + 1024 * 1024]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!((body["code"].as_str(), body["details"]["reason"].as_str()), (Some("VALIDATION"), Some("too_large")));
    // 字段名不对 / 不是 multipart → 400
    let content_type = format!("multipart/form-data; boundary={BOUNDARY}");
    let (status, body) =
        send(st, multipart("/api/resumes", &content_type, "resume", "张三简历.md", MD.as_bytes())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!((body["code"].as_str(), body["details"]["reason"].as_str()), (Some("VALIDATION"), Some("missing")));
    let (status, body) = rest(st, Method::POST, "/api/resumes", Some(&json!({ "file": "x" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["message"].as_str().unwrap().contains("multipart"), "{body}");
    // 不存在的方向 → 404（请求体照常读完）
    let (status, _) = upload(st, "/api/resumes?project_id=999", "张三简历.md", MD.as_bytes()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (_, body) = rest(st, Method::GET, "/api/resumes", None).await;
    assert_eq!(versions(&body), vec![3, 2, 1]);

    // 方向隔离：他方向看不到；显式 project_id 切换范围
    for uri in [format!("/api/resumes/{id1}?project_id={other}"), format!("/api/resumes/{id1}/text?project_id={other}")]
    {
        let (status, body) = rest(st, Method::GET, &uri, None).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::NOT_FOUND, Some("NOT_FOUND")), "{uri} → {body}");
    }
    let (status, body) = rest(st, Method::GET, &format!("/api/resumes?project_id={other}"), None).await;
    assert_eq!((status, versions(&body)), (StatusCode::OK, vec![]));
    // 不存在 / 非法 id
    let (status, _) = rest(st, Method::GET, "/api/resumes/999", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = rest(st, Method::GET, "/api/resumes/abc", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 审计：每次成功上传一条 resume.upload，目标 = 版本记录 id（新的在前）；失败的上传不审计；他方向 0 条
    let uploads = |project_id: i64| -> Vec<(String, Option<String>)> {
        let rows = st.db.with_conn_blocking(|c| AuditRepo::list(c, Some(project_id), 50)).unwrap();
        rows.into_iter().filter(|r| r.action == "resume.upload").map(|r| (r.action, r.target)).collect()
    };
    let rows = uploads(pid);
    assert_eq!(
        rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        ["resume.upload", "resume.upload", "resume.upload"]
    );
    assert_eq!(
        rows.iter().map(|r| r.1.clone()).collect::<Vec<_>>(),
        [Some("3".to_owned()), Some("2".to_owned()), Some("1".to_owned())]
    );
    assert!(uploads(other).is_empty(), "他方向没有上传");
}

#[tokio::test]
async fn max_size_file_fits_the_body_limit_and_text_is_capped() {
    let server = spawn_server().await;
    let st = &server.state;
    create_project_via_rest(st, "后端").await;
    wait_pi_crashed(st).await;

    // 恰好 10 MB 的文件：请求体 = 文件 + 表单开销，仍在 10 MB + 64 KiB 的路由上限内
    let (status, body) = upload(st, "/api/resumes", "大文件.txt", &vec![b'a'; MAX_BYTES]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["version"].as_i64(), body["data"]["needs_ocr"].as_bool()), (Some(1), Some(false)));
    assert_eq!(body["data"]["text_chars"].as_u64(), Some(MAX_BYTES as u64));

    // 文本下发不超过 200 KB，并标明截断
    let id = body["data"]["id"].as_i64().unwrap();
    let (status, body) = rest(st, Method::GET, &format!("/api/resumes/{id}/text"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (body["data"]["truncated"].as_bool(), body["data"]["chars"].as_u64()),
        (Some(true), Some(MAX_BYTES as u64))
    );
    assert_eq!(body["data"]["text"].as_str().unwrap().len(), bossagent_backend::resumes::parser::TEXT_CAP);
}
