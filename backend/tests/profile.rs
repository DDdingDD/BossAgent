//! 档案项 REST（ARCH §9.2、§7.8、§10.7；PRD 3.4 / F-03-06）：手动新增与校验错误、列表筛选 / 游标 / counts、
//! 编辑回 pending、批量确认 / 拒绝与非法 id、恢复、合并、拆分、`/ws/agent` 收到 `profile.updated`、方向隔离、审计。

mod common;

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use bossagent_backend::storage::repos::audit::AuditRepo;
use common::mcp::{Server, TOKEN, create_project_via_rest, rest, spawn_server};
use common::wait_pi_crashed;
use common::ws::{connect, recv_json};
use serde_json::{Value, json};

fn counts(body: &Value) -> [i64; 3] {
    let c = &body["data"]["counts"];
    [c["pending"].as_i64().unwrap(), c["confirmed"].as_i64().unwrap(), c["rejected"].as_i64().unwrap()]
}

fn ids(body: &Value) -> Vec<i64> {
    body["data"]["items"].as_array().expect("items").iter().map(|i| i["id"].as_i64().unwrap()).collect()
}

fn reason(body: &Value) -> Option<&str> {
    body["details"]["reason"].as_str()
}

#[tokio::test]
async fn manual_items_flow_through_rest() {
    let server: Server = spawn_server().await;
    let st = &server.state;
    let pid = create_project_via_rest(st, "后端").await["id"].as_i64().unwrap();
    let other = create_project_via_rest(st, "前端").await["id"].as_i64().unwrap();
    wait_pi_crashed(st).await;
    // 先订阅对话流：档案项每次改动都应到达 `/ws/agent`（首帧是 pi.state 快照）
    let mut ws = connect(server.port, &format!("/ws/agent?project_id={pid}"), TOKEN).await.expect("connect");
    assert_eq!(recv_json(&mut ws).await["kind"], json!("pi.state"));

    // 校验错误（不入库）
    for (body, message) in [
        (json!({ "kind": "hobby", "label": "x", "detail": {} }), "kind 必须是"),
        (json!({ "kind": "skill", "label": "  ", "detail": {} }), "label 不能为空"),
        (
            json!({ "kind": "experience", "label": "某公司", "detail": {}, "proficiency": "掌握" }),
            "只有 skill 类型可以设置 proficiency",
        ),
        (
            json!({ "kind": "skill", "label": "Rust", "detail": { "category": "x" }, "proficiency": "大师" }),
            "proficiency 必须是",
        ),
        (json!({ "kind": "skill", "label": "Rust", "detail": [] }), "detail 必须是对象"),
        (
            json!({ "kind": "skill", "label": "Rust", "source": "resume", "source_quote": "熟悉 Rust 语言与异步运行时" }),
            "简历来源的档案项只能由解析工具写入",
        ),
        (json!(["x"]), "档案项必须是对象"),
    ] {
        let (status, out) = rest(st, Method::POST, "/api/profile/items", Some(&body)).await;
        let got = out["message"].as_str().unwrap_or_default();
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body} → {out}");
        assert!(got.starts_with(message), "{body} → {out}");
    }
    // 联系方式（手机号 / 邮箱 / 键名）一律拒绝
    for body in [
        json!({ "kind": "basic_info", "label": "手机 13812345678", "detail": {} }),
        json!({ "kind": "basic_info", "label": "联系方式", "detail": { "email": "a@b.cn" } }),
        json!({ "kind": "experience", "label": "某公司", "detail": { "points": [{ "wechat": "x" }] } }),
    ] {
        let (status, out) = rest(st, Method::POST, "/api/profile/items", Some(&body)).await;
        assert_eq!((status, reason(&out)), (StatusCode::BAD_REQUEST, Some("contact_info")), "{body} → {out}");
    }
    // 不存在的方向 → 404
    let (status, _) = rest(
        st,
        Method::POST,
        "/api/profile/items?project_id=999",
        Some(&json!({ "kind": "skill", "label": "Rust", "detail": {} })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, body) = rest(st, Method::GET, "/api/profile/items", None).await;
    assert_eq!(counts(&body), [0, 0, 0], "以上均不入库");

    // 新增：手动技能、对话确认的经历、教育、两项待合并技能、待拆分项目
    let create = |body: Value| {
        let st = st.clone();
        async move {
            let (status, out) = rest(&st, Method::POST, "/api/profile/items", Some(&body)).await;
            assert_eq!(status, StatusCode::OK, "{body} → {out}");
            out["data"].clone()
        }
    };
    let skill =
        create(json!({ "kind": "skill", "label": "Rust", "detail": { "category": "语言" }, "proficiency": "掌握" }))
            .await;
    assert_eq!(
        (skill["id"].as_i64(), skill["ref"].as_str(), skill["status"].as_str()),
        (Some(1), Some("[P-1]"), Some("pending"))
    );
    assert_eq!(
        (skill["source"].as_str(), skill["source_ref"]["by"].as_str(), skill["project_id"].as_i64()),
        (Some("manual"), Some("user"), Some(pid))
    );
    let exp = create(json!({
        "kind": "experience", "label": "某公司 · 后端", "detail": { "company": "某公司", "title": "后端工程师", "points": ["负责订单系统"] },
        "source": "conversation", "source_ref": { "pi_session_id": "s-1", "message_id": "m-7" }
    }))
    .await;
    assert_eq!(exp["source_ref"]["pi_session_id"], json!("s-1"));
    let edu = create(json!({ "kind": "education", "label": "某大学 · 本科", "detail": { "school": "某大学", "degree": "本科", "major": "计算机" } })).await;
    let tokio_skill = create(json!({ "kind": "skill", "label": "Tokio", "detail": {}, "proficiency": "熟悉" })).await;
    let axum = create(json!({ "kind": "skill", "label": "Axum", "detail": {}, "proficiency": "熟悉" })).await;
    let project_item = create(json!({ "kind": "project", "label": "订单系统", "detail": { "name": "订单系统", "role": "负责人", "points": ["设计", "落地"] } })).await;
    let id = |v: &Value| v["id"].as_i64().unwrap();
    let (exp, edu, tokio_skill, axum, project_item) =
        (id(&exp), id(&edu), id(&tokio_skill), id(&axum), id(&project_item));
    assert_eq!((exp, edu, tokio_skill, axum, project_item), (2, 3, 4, 5, 6));
    // 他方向的项
    let (status, foreign) = rest(
        st,
        Method::POST,
        &format!("/api/profile/items?project_id={other}"),
        Some(&json!({ "kind": "skill", "label": "React", "detail": {} })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{foreign}");
    assert_eq!((id(&foreign["data"]), foreign["data"]["project_id"].as_i64()), (7, Some(other)));

    // 列表：筛选 / 游标 / counts（他方向的不计入）
    let (status, body) = rest(st, Method::GET, "/api/profile/items", None).await;
    assert_eq!((status, counts(&body), ids(&body)), (StatusCode::OK, [6, 0, 0], vec![1, 2, 3, 4, 5, 6]));
    let (_, body) = rest(st, Method::GET, "/api/profile/items?status=pending&limit=2", None).await;
    assert_eq!((ids(&body), body["data"]["next_cursor"].as_str()), (vec![1, 2], Some("-|2")));
    let (_, body) = rest(st, Method::GET, "/api/profile/items?limit=2&cursor=-%7C2", None).await;
    assert_eq!((ids(&body), body["data"]["next_cursor"].as_str()), (vec![3, 4], Some("-|4")));
    let (_, body) = rest(st, Method::GET, "/api/profile/items?kind=skill&limit=2", None).await;
    assert_eq!((ids(&body), body["data"]["next_cursor"].as_str()), (vec![1, 4], Some("skill|4")));
    for q in ["status=bogus", "kind=hobby", "limit=0", "cursor=skill%7C1", "cursor=x"] {
        let (status, body) = rest(st, Method::GET, &format!("/api/profile/items?{q}"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{q} → {body}");
    }

    // 编辑：空 PATCH / 非法 status / 类型不对 → 400；他方向 / 不存在 → 404
    for body in [json!({}), json!({ "status": "confirmed" }), json!({ "label": 7 })] {
        let (status, out) = rest(st, Method::PATCH, "/api/profile/items/1", Some(&body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body} → {out}");
    }
    let (status, _) = rest(st, Method::PATCH, "/api/profile/items/999", Some(&json!({ "label": "x" }))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = rest(st, Method::PATCH, "/api/profile/items/7", Some(&json!({ "label": "x" }))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "他方向的项不可见");

    // 批量确认：确认 1、2（重复 id 去重）
    let (status, body) = rest(st, Method::POST, "/api/profile/items/confirm", Some(&json!({ "ids": [2, 1, 1] }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["confirmed"].as_i64(), counts(&body)), (Some(2), [4, 2, 0]));
    // 已确认的不能再确认 → illegal_status（列出违规 id）；不存在 → not_found；空 / 类型不对 → 400
    for (bad, why, ids) in
        [(json!({ "ids": [1] }), "illegal_status", json!([1])), (json!({ "ids": [999] }), "not_found", json!([999]))]
    {
        let (status, out) = rest(st, Method::POST, "/api/profile/items/confirm", Some(&bad)).await;
        assert_eq!(
            (status, reason(&out), out["details"]["ids"].clone()),
            (StatusCode::BAD_REQUEST, Some(why), ids),
            "{out}"
        );
    }
    for bad in [json!({ "ids": [] }), json!({ "ids": "1" }), json!({})] {
        let (status, out) = rest(st, Method::POST, "/api/profile/items/confirm", Some(&bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad} → {out}");
    }
    // 已确认项改内容 → pending；pending 项不能直接改 status
    let (status, body) =
        rest(st, Method::PATCH, "/api/profile/items/1", Some(&json!({ "label": "Rust 语言", "proficiency": "精通" })))
            .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["data"]["status"].as_str(), body["data"]["label"].as_str(), body["data"]["proficiency"].as_str()),
        (Some("pending"), Some("Rust 语言"), Some("精通"))
    );
    let (status, out) = rest(st, Method::PATCH, "/api/profile/items/1", Some(&json!({ "status": "pending" }))).await;
    assert_eq!((status, reason(&out)), (StatusCode::BAD_REQUEST, Some("not_rejected")));
    // 单项读取：对话里的 [P-n] 引用可按 id 定位，不受列表 Tab / 筛选影响
    let (status, body) = rest(st, Method::GET, "/api/profile/items/1", None).await;
    assert_eq!(
        (status, body["data"]["label"].as_str(), body["data"]["status"].as_str()),
        (StatusCode::OK, Some("Rust 语言"), Some("pending")),
        "{body}"
    );

    // 拒绝 3 → 恢复为 pending（此时 pending = 1、3、4、5、6）
    let (status, body) = rest(st, Method::POST, "/api/profile/items/reject", Some(&json!({ "ids": [3] }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["data"]["rejected"].as_i64(), counts(&body)), (Some(1), [4, 1, 1]));
    let (status, out) = rest(st, Method::POST, "/api/profile/items/reject", Some(&json!({ "ids": [3] }))).await;
    assert_eq!((status, reason(&out)), (StatusCode::BAD_REQUEST, Some("illegal_status")), "{out}");
    let (status, body) = rest(st, Method::PATCH, "/api/profile/items/3", Some(&json!({ "status": "pending" }))).await;
    assert_eq!((status, body["data"]["status"].as_str()), (StatusCode::OK, Some("pending")));

    // 合并：异类 / 少于两项 → 400；两项技能 → 新 pending 项，源项删除
    let (status, out) = rest(
        st,
        Method::POST,
        "/api/profile/items/merge",
        Some(&json!({ "ids": [tokio_skill, project_item], "label": "x", "detail": {} })),
    )
    .await;
    assert_eq!((status, reason(&out)), (StatusCode::BAD_REQUEST, Some("kind_mismatch")), "{out}");
    let (status, out) =
        rest(st, Method::POST, "/api/profile/items/merge", Some(&json!({ "ids": [1], "label": "x", "detail": {} })))
            .await;
    assert_eq!((status, out["message"].as_str()), (StatusCode::BAD_REQUEST, Some("合并至少需要 2 个档案项")), "{out}");
    // 已确认 / 已拒绝的项不能合并
    let (status, out) =
        rest(st, Method::POST, "/api/profile/items/merge", Some(&json!({ "ids": [1, 2], "label": "x", "detail": {} })))
            .await;
    assert_eq!(
        (status, reason(&out), out["details"]["ids"].clone()),
        (StatusCode::BAD_REQUEST, Some("illegal_status"), json!([2])),
        "{out}"
    );
    let (status, body) = rest(
        st,
        Method::POST,
        "/api/profile/items/merge",
        Some(&json!({ "ids": [axum, tokio_skill], "label": "Rust 生态", "detail": { "category": "生态" }, "proficiency": "掌握" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let merged = &body["data"];
    assert_eq!((id(merged), merged["ref"].as_str(), merged["status"].as_str()), (8, Some("[P-8]"), Some("pending")));
    assert_eq!(
        (merged["source_ref"]["merged_from"].clone(), merged["proficiency"].as_str()),
        (json!([4, 5]), Some("掌握"))
    );
    // 编辑只更新内容字段，不得抹去合并来源。
    let (status, body) = rest(
        st,
        Method::PATCH,
        "/api/profile/items/8",
        Some(&json!({ "label": "Rust 生态更新", "detail": { "category": "生态" } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["source_ref"]["merged_from"], json!([4, 5]));
    let (status, _) = rest(st, Method::GET, &format!("/api/profile/items/{tokio_skill}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 拆分 6 → 两项 pending，原项删除；不存在 → 404
    let (status, out) = rest(
        st,
        Method::POST,
        "/api/profile/items/6/split",
        Some(&json!({ "items": [{ "label": "只有一段", "detail": {} }] })),
    )
    .await;
    assert_eq!(
        (status, out["message"].as_str()),
        (StatusCode::BAD_REQUEST, Some("拆分后的部分数应为 2–10 个")),
        "{out}"
    );
    // 不是待确认的项不能拆分
    let (status, out) = rest(
        st,
        Method::POST,
        "/api/profile/items/2/split",
        Some(&json!({ "items": [{ "label": "a", "detail": {} }, { "label": "b", "detail": {} }] })),
    )
    .await;
    assert_eq!(
        (status, reason(&out), out["details"]["current"].clone()),
        (StatusCode::BAD_REQUEST, Some("not_pending"), json!("confirmed")),
        "{out}"
    );
    let (status, body) = rest(
        st,
        Method::POST,
        "/api/profile/items/6/split",
        Some(&json!({ "items": [{ "label": "订单系统 · 设计", "detail": { "name": "订单系统" } }, { "label": "订单系统 · 落地", "detail": { "name": "订单系统" } }] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let parts: Vec<(i64, &str, i64)> = body["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (id(p), p["status"].as_str().unwrap(), p["source_ref"]["split_from"].as_i64().unwrap()))
        .collect();
    assert_eq!(parts, vec![(9, "pending", 6), (10, "pending", 6)]);
    let (status, _) = rest(st, Method::GET, "/api/profile/items/6", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = rest(
        st,
        Method::POST,
        "/api/profile/items/999/split",
        Some(&json!({ "items": [{ "label": "a", "detail": {} }, { "label": "b", "detail": {} }] })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 最终：1 pending（改过）、2 confirmed、3 pending（恢复）、8 / 9 / 10 pending；他方向独立计数
    let (_, body) = rest(st, Method::GET, "/api/profile/items", None).await;
    assert_eq!((counts(&body), ids(&body)), ([5, 1, 0], vec![1, 2, 3, 8, 9, 10]));
    let (_, body) = rest(st, Method::GET, &format!("/api/profile/items?project_id={other}"), None).await;
    assert_eq!((counts(&body), ids(&body)), ([1, 0, 0], vec![7]));

    // `/ws/agent`：本方向每次改动一条 profile.updated（reason = 写入类型）；他方向那条被过滤
    let mut reasons = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while reasons.len() < 13 && Instant::now() < deadline {
        let env = recv_json(&mut ws).await;
        if env["kind"] == json!("profile.updated") {
            assert_eq!(env["project_id"], json!(pid), "{env}");
            assert!(env["payload"]["counts"].is_object(), "{env}");
            reasons.push(env["payload"]["reason"].as_str().unwrap().to_owned());
        }
    }
    assert_eq!(
        reasons,
        [
            "create", "create", "create", "create", "create", "create", "confirm", "update", "reject", "update",
            "merge", "update", "split"
        ]
    );

    // 审计：动作与写入类型一一对应（新的在前）；详情不含标题 / 详情文本
    let rows = st.db.with_conn_blocking(|c| AuditRepo::list(c, Some(pid), 100)).unwrap();
    let mut actions: Vec<&str> = rows.iter().map(|r| r.action.as_str()).filter(|a| a.starts_with("profile.")).collect();
    actions.reverse();
    assert_eq!(
        actions,
        [
            "profile.item.create",
            "profile.item.create",
            "profile.item.create",
            "profile.item.create",
            "profile.item.create",
            "profile.item.create",
            "profile.item.confirm",
            "profile.item.update",
            "profile.item.reject",
            "profile.item.update",
            "profile.item.merge",
            "profile.item.update",
            "profile.item.split"
        ]
    );
    assert!(rows.iter().all(|r| !r.detail_json.as_deref().unwrap_or_default().contains("订单系统")));
    let other_rows = st.db.with_conn_blocking(|c| AuditRepo::list(c, Some(other), 100)).unwrap();
    let other_actions: Vec<&str> =
        other_rows.iter().map(|r| r.action.as_str()).filter(|a| a.starts_with("profile.")).collect();
    assert_eq!(other_actions, ["profile.item.create"]);
}
