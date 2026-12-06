//! 面试捕获（PRD §3.8 F-08-04；ARCH §6.6；ADR-030）：把 Pi 事件里与面试有关的三种文本落库——
//! 扩展交来的带标记回合条目、不带标记的面试官发言、候选人回答。
//!
//! - 只认「方向 + Pi 会话」都与当前 Pi 进程一致的 `active` 面试：别的方向、别的会话、已结束的面试不写。
//! - 题号只由服务端分配：`question` 段取 `max(库内最后题号 + 1, 标记里的 N)`，同一条目里其后的段落挂在它上面；
//!   没有 `question` 段的条目与普通发言挂在库内最后题号上（首题之前为 0）。
//! - 候选人回答：去掉末尾的岗位引用行；首题提出之前的用户消息（「开始吧」「帮我准备面试」）不算回答。

use rusqlite::Connection;
use serde_json::Value;

use super::{
    InterviewSummary, KIND_ANSWER, KIND_FOLLOWUP, KIND_HINT, KIND_QUESTION, KIND_SUMMARY, ROLE_CANDIDATE, ROLE_INTERVIEWER, publish, summary_of,
};
use crate::error::AppError;
use crate::state::AppState;
use crate::storage::repos::interviews::InterviewRepo;

/// 条目里合法的段落类型。
const SEGMENT_KINDS: [&str; 4] = [KIND_QUESTION, KIND_FOLLOWUP, KIND_HINT, KIND_SUMMARY];

#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub kind: String,
    pub text: String,
    /// 仅 `question` 段：标记里的题号。
    pub question_no: Option<i32>,
}

/// 一条带标记的面试官消息拆出的段落。
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub segments: Vec<Segment>,
}

/// 一条待落库的文本。
#[derive(Debug, Clone, PartialEq)]
pub enum Captured {
    /// 带标记的面试官回合（条目先于同一条 assistant `message_end` 到达）。
    Turn(Turn),
    /// 不带标记的面试官发言。
    Summary(String),
    /// 候选人的回答（非系统类的用户消息）。
    Answer(String),
}

/// 校验 `bossagent.interview_turn` 条目的形状；不合法 → `None`（这条消息按普通助手文本处理）。
pub fn parse_turn(data: &Value) -> Option<Turn> {
    if data["version"].as_u64() != Some(1) {
        return None;
    }
    let text = data["text"].as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    let list = data["segments"].as_array()?;
    if list.is_empty() {
        return None;
    }
    let mut segments = Vec::with_capacity(list.len());
    for item in list {
        let kind = item["kind"].as_str()?;
        if !SEGMENT_KINDS.contains(&kind) {
            return None;
        }
        // 段落正文必须是条目全文的一部分：解析器只能切分原文，不能无中生有
        let body = item["text"].as_str()?.trim();
        if body.is_empty() || !text.contains(body) {
            return None;
        }
        let question_no = if kind == KIND_QUESTION {
            Some(i32::try_from(item["question_no"].as_u64().filter(|n| *n > 0)?).ok()?)
        } else {
            // 非题目段不带题号
            match item.get("question_no") {
                None | Some(Value::Null) => {}
                Some(_) => return None,
            }
            None
        };
        segments.push(Segment { kind: kind.to_owned(), text: body.to_owned(), question_no });
    }
    Some(Turn { segments })
}

/// 落库并发布 `interview.update`；没有匹配的 active 面试（或文本按规则不记）时什么都不发生。
/// 由 Pi 事件路由任务调用：失败只记日志，绝不让事件循环失败。
pub(crate) async fn record(state: &AppState, project_id: i64, pi_session_id: &str, captured: &Captured) {
    let (captured, pi_session_id, ts) = (captured.clone(), pi_session_id.to_owned(), crate::util::now_iso());
    let written = state
        .db
        .with_conn(move |c| Ok(record_in_conn(c, project_id, &pi_session_id, &captured, &ts)))
        .await
        .and_then(|r| r);
    match written {
        Ok(Some(summary)) => publish(state, &summary),
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %e, "interview capture failed"),
    }
}

/// 单连接内的落库：`(角色, 类型, 题号, 正文)` 逐行写入；返回写后的摘要，没有可写的行则 `None`。
fn record_in_conn(c: &Connection, project_id: i64, pi_session_id: &str, captured: &Captured, ts: &str) -> Result<Option<InterviewSummary>, AppError> {
    let Some(row) = InterviewRepo::active_for_session(c, project_id, pi_session_id)? else {
        return Ok(None);
    };
    let last = InterviewRepo::counts(c, row.id)?.last_question_no;
    let mut rows: Vec<(&str, &str, i32, String)> = match captured {
        Captured::Turn(turn) => {
            let mut question_no = last;
            turn.segments
                .iter()
                .map(|seg| {
                    // 一条消息只应问一题；模型若在同一条里问了多题，各题依次编号
                    if seg.kind == KIND_QUESTION {
                        question_no = question_no.saturating_add(1).max(seg.question_no.unwrap_or_default());
                    }
                    (ROLE_INTERVIEWER, seg.kind.as_str(), question_no, seg.text.clone())
                })
                .collect()
        }
        Captured::Summary(text) => vec![(ROLE_INTERVIEWER, KIND_SUMMARY, last, text.trim().to_owned())],
        Captured::Answer(text) => {
            if last < 1 {
                return Ok(None);
            }
            let Some(body) = strip_pinned_line(text) else {
                return Ok(None);
            };
            vec![(ROLE_CANDIDATE, KIND_ANSWER, last, body)]
        }
    };
    rows.retain(|(.., text)| !text.is_empty());
    if rows.is_empty() {
        return Ok(None);
    }
    for (role, kind, question_no, text) in &rows {
        InterviewRepo::insert_message(c, row.id, role, kind, *question_no, text, ts)?;
    }
    Ok(Some(summary_of(c, &row)?))
}

/// 去掉用户消息末尾的岗位引用行（与 `web/src/chat/pinned.ts` 的 `splitTrailingPinned` 同一规则：
/// 只有最后一行匹配 `^\[岗位 #(\d+)\] (\S.*)$` 时才算引用行）；剩下的正文为空白 → `None`。
fn strip_pinned_line(text: &str) -> Option<String> {
    let trimmed = text.trim_end();
    let body = match trimmed.rfind('\n') {
        Some(i) if is_pinned_line(&trimmed[i + 1..]) => &trimmed[..i],
        None if is_pinned_line(trimmed) => "",
        _ => trimmed,
    };
    let body = body.trim();
    (!body.is_empty()).then(|| body.to_owned())
}

/// `[岗位 #<至少一位数字>] <一个空格><以非空白字符开头的文字>`。
fn is_pinned_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("[岗位 #") else {
        return false;
    };
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return false;
    }
    let Some(rest) = rest[digits..].strip_prefix(']') else {
        return false;
    };
    let Some(rest) = rest.strip_prefix(' ') else {
        return false;
    };
    // `(\S.*)`：至少一个非空白字符
    rest.chars().next().is_some_and(|c| !c.is_whitespace())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::interviews::test_support::{T1, seed_job};
    use crate::storage::Db;
    use crate::storage::repos::interviews::COMPLETED;
    use crate::storage::repos::projects::ProjectRepo;
    use serde_json::json;

    const ANSWER: &str = "所有权是值语义";

    fn seg(kind: &str, text: &str, question_no: Option<i32>) -> Segment {
        Segment { kind: kind.to_owned(), text: text.to_owned(), question_no }
    }

    fn turn(segments: Vec<Segment>) -> Captured {
        Captured::Turn(Turn { segments })
    }

    #[test]
    fn turn_entry_must_be_well_formed() {
        let data = json!({
            "version": 1,
            "text": "【点评】不错【追问】那借用呢",
            "segments": [
                { "kind": "summary", "text": "不错" },
                { "kind": "followup", "text": "那借用呢" }
            ]
        });
        assert_eq!(parse_turn(&data), Some(Turn { segments: vec![seg("summary", "不错", None), seg("followup", "那借用呢", None)] }));
        let question = json!({ "version": 1, "text": "【第3题】讲讲 Tokio", "segments": [{ "kind": "question", "text": "讲讲 Tokio", "question_no": 3 }] });
        assert_eq!(parse_turn(&question).unwrap().segments[0].question_no, Some(3));

        for (patch, why) in [
            (json!({ "version": 2 }), "版本不对"),
            (json!({ "version": "1" }), "版本是字符串"),
            (json!({ "text": "  " }), "全文为空"),
            (json!({ "text": "原文里没有这段" }), "段落不在全文里"),
            (json!({ "segments": [] }), "没有段落"),
            (json!({ "segments": [{ "kind": "answer", "text": "不错" }] }), "类型不合法"),
            (json!({ "segments": [{ "kind": "summary", "text": "  " }] }), "段落正文为空"),
            (json!({ "segments": [{ "kind": "summary", "text": "原文里没有" }] }), "段落正文不在全文里"),
            (json!({ "segments": [{ "kind": "question", "text": "不错" }] }), "题目段缺题号"),
            (json!({ "segments": [{ "kind": "question", "text": "不错", "question_no": 0 }] }), "题号须为正"),
            (json!({ "segments": [{ "kind": "question", "text": "不错", "question_no": 99999999999i64 }] }), "题号超出 i32"),
            (json!({ "segments": [{ "kind": "summary", "text": "不错", "question_no": 1 }] }), "非题目段不带题号"),
        ] {
            let mut bad = data.clone();
            for (key, value) in patch.as_object().unwrap() {
                bad[key] = value.clone();
            }
            assert_eq!(parse_turn(&bad), None, "{why}");
        }
        // 形状不是对象也安全
        assert_eq!(parse_turn(&json!(null)), None);
        assert_eq!(parse_turn(&json!("x")), None);
    }

    /// 与 `resources/pi-extensions/interview-turn.test.mjs` 共用同一份用例：扩展解析器（JS）的输出必须是 [`parse_turn`]
    /// 接受的形状，`rust_rejects` 的用例是双方约定的例外（题号 0）。条目类型两侧同名常量。
    #[test]
    fn extension_parser_output_is_accepted_by_parse_turn() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../tests/fixtures/interview-turn.json")).unwrap();
        let name = |case: &Value| case["name"].as_str().unwrap_or_default().to_owned();
        let mut accepted = 0;
        let mut rejected = 0;
        for case in &cases {
            let Some(expected) = case.get("expected").filter(|v| v.is_object()) else { continue };
            let rust_rejects = case["rust_rejects"].as_bool() == Some(true);
            match (parse_turn(expected), rust_rejects) {
                (None, true) => rejected += 1,
                (Some(turn), false) => {
                    assert_eq!(turn.segments.len(), expected["segments"].as_array().unwrap().len(), "{}", name(case));
                    accepted += 1;
                }
                (None, false) => panic!("{}：解析器输出被 parse_turn 拒收", name(case)),
                (Some(_), true) => panic!("{}：parse_turn 应拒收", name(case)),
            }
        }
        assert_eq!((accepted, rejected), (cases.iter().filter(|c| c["expected"].is_object()).count() - rejected, rejected));
        assert!(accepted >= 8 && rejected >= 1);
        // 四种段落类型都在用例里
        let kinds: BTreeSet<&str> = cases.iter().filter_map(|c| c["expected"]["segments"].as_array()).flatten().filter_map(|s| s["kind"].as_str()).collect();
        assert_eq!(kinds, BTreeSet::from([KIND_FOLLOWUP, KIND_HINT, KIND_QUESTION, KIND_SUMMARY]));
        let parser = include_str!("../../../resources/pi-extensions/interview-turn.mjs");
        assert!(parser.contains(&format!("export const INTERVIEW_TURN_ENTRY = \"{}\";", crate::agent::events::INTERVIEW_TURN_ENTRY)), "条目类型两侧一致");
    }

    #[test]
    fn pinned_line_is_stripped_only_as_the_last_line() {
        let pinned = format!("{ANSWER} \n\n[岗位 #7] 某公司 · Rust 开发 · 上海 · 15-25K");
        assert_eq!(strip_pinned_line(&pinned).as_deref(), Some(ANSWER));
        // 只剩引用行（或只有空白）→ 没有回答可记
        for only_pinned in ["[岗位 #7] 某公司 · Rust 开发", "[岗位 #7] 某公司", "  \n "] {
            assert_eq!(strip_pinned_line(only_pinned), None, "{only_pinned:?}");
        }
        assert_eq!(strip_pinned_line("  答 \n").as_deref(), Some("答"), "没有引用行时去首尾空白");
        // 正文里的引用行不动：只看最后一行
        let body = "[岗位 #7] 某公司\n\n这是我的回答";
        assert_eq!(strip_pinned_line(body).as_deref(), Some(body));
        // 末行不合形状 → 整段都是回答
        for last in ["[岗位 7] 某公司", "[岗位 #] 某公司", "[岗位 #7]", "[岗位 #7]  某公司", "[岗位 #7]\t某公司"] {
            assert_eq!(strip_pinned_line(last).as_deref(), Some(last), "{last:?}");
        }
        assert_eq!(strip_pinned_line("正文\n[岗位 #7] ").as_deref(), Some("正文\n[岗位 #7]"), "末尾空白不算内容");
    }

    #[test]
    fn rows_follow_numbering_session_and_state_rules() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            ProjectRepo::insert(c, "后端", "projects/p_1", "{}", T1)?;
            ProjectRepo::insert(c, "前端", "projects/p_2", "{}", T1)?;
            let job = seed_job(c, 1, "j-1");
            let id = InterviewRepo::insert(c, 1, job, "technical", None, Some(8), "{}", "pi-a", T1)?;
            let record = |c: &Connection, project_id: i64, session: &str, captured: &Captured| record_in_conn(c, project_id, session, captured, T1);
            let rows = |c: &Connection| -> Vec<String> {
                InterviewRepo::messages(c, 1, id)
                    .unwrap()
                    .into_iter()
                    .map(|m| format!("{}/{}/{}/{}", m.role, m.kind, m.question_no, m.content))
                    .collect()
            };

            // 没有 active 面试：别的方向 / 别的 Pi 会话 → 不写
            assert_eq!(record(c, 2, "pi-a", &Captured::Summary("你好".into())).unwrap(), None);
            assert_eq!(record(c, 1, "pi-b", &Captured::Summary("你好".into())).unwrap(), None);

            // 首题之前：助手开场白记为题号 0 的总评（去首尾空白）；用户的话不算回答；纯追问挂在最后题号（此时为 0）
            let s = record(c, 1, "pi-a", &Captured::Summary("  我们开始吧。 ".into())).unwrap().unwrap();
            assert_eq!((s.asked, s.answered), (0, 0));
            assert_eq!(record(c, 1, "pi-a", &Captured::Answer("开始吧".into())).unwrap(), None);
            record(c, 1, "pi-a", &turn(vec![seg("followup", "先自我介绍", None)])).unwrap();

            // 一条消息：点评 → 追问 → 第 1 题 → 提示；题目取 max(0 + 1, 1)，其后的段落跟着走，其前的仍挂在上一题
            let full = turn(vec![
                seg("summary", "不错", None),
                seg("followup", "那借用呢", None),
                seg("question", "讲讲所有权", Some(1)),
                seg("hint", "想想 move", None),
            ]);
            let s = record(c, 1, "pi-a", &full).unwrap().unwrap();
            assert_eq!((s.asked, s.answered), (1, 0));

            // 回答：去掉末尾的岗位引用行，挂在最后题号上；只剩引用行的忽略
            let pinned = format!(" {ANSWER} \n\n[岗位 #7] 某公司 · Rust 开发 · 上海 · 15-25K");
            let s = record(c, 1, "pi-a", &Captured::Answer(pinned)).unwrap().unwrap();
            assert_eq!((s.asked, s.answered), (1, 1));
            assert_eq!(record(c, 1, "pi-a", &Captured::Answer("[岗位 #7] 某公司".into())).unwrap(), None);

            // 模型把题号写回 1：库内题号照样前进（max(1 + 1, 1) = 2）；同一条里的第二题各自取 max(2 + 1, 5) = 5
            let drifting = turn(vec![seg("question", "讲讲 Tokio", Some(1)), seg("question", "讲讲 Redis", Some(5))]);
            let s = record(c, 1, "pi-a", &drifting).unwrap().unwrap();
            assert_eq!((s.asked, s.answered), (3, 1));

            let expected: Vec<String> = [
                "interviewer/summary/0/我们开始吧。",
                "interviewer/followup/0/先自我介绍",
                "interviewer/summary/0/不错",
                "interviewer/followup/0/那借用呢",
                "interviewer/question/1/讲讲所有权",
                "interviewer/hint/1/想想 move",
                "candidate/answer/1/{ANSWER}",
                "interviewer/question/2/讲讲 Tokio",
                "interviewer/question/5/讲讲 Redis",
            ]
            .iter()
            .map(|s| s.replace("{ANSWER}", ANSWER))
            .collect();
            assert_eq!(rows(c), expected);

            // 面试结束后不再写
            InterviewRepo::set_finished(c, 1, id, COMPLETED, Some("{}"), None, T1)?;
            assert_eq!(record(c, 1, "pi-a", &Captured::Summary("总评".into())).unwrap(), None);
            Ok(())
        })
        .unwrap();
    }
}
