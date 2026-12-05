//! 候选状态（ARCH §10.7；PRD F-05-03）：岗位进入求职流程后的状态与备注。REST（界面抽屉）与 MCP `set_candidate_status`
//! 共用 [`put`] / [`remove`]，每次改动审计 `candidate.set / remove` 并发布 `jobs.updated{reason:"candidate"}` 让界面刷新。
//! 状态机 `new → triaging；triaging → shortlisted | skipped；shortlisted → applied | closed；applied → interviewing；
//! interviewing → closed；closed / skipped 为终态`。[`plan_put`] 是写入前的核对（MCP 预览用），口径与 [`put`] 一致。

use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json};

use crate::bus::KIND_JOBS_UPDATED;
use crate::error::AppError;
use crate::jobs::query::{JobCard, limit, param};
use crate::state::AppState;
use crate::storage::repos::candidates::{CANDIDATE_STATUSES, CandidateFilter, CandidateRepo, CandidateRow};
use crate::storage::repos::jobs::{JobRepo, JobRow};
use crate::util::now_iso;

/// 分页 `(上限, 缺省页长)`：REST 供界面，MCP `list_candidates` 供对话。
pub const REST_LIMITS: (u64, u64) = (200, 50);
pub const MCP_LIMITS: (u64, u64) = (50, 20);
pub const NOTE_MAX_CHARS: usize = 500;

/// `(当前状态, 可迁入的状态)`；不在表里的状态（`closed` / `skipped`）为终态。
pub const CANDIDATE_TRANSITIONS: [(&str, &[&str]); 5] = [
    ("new", &["triaging"]),
    ("triaging", &["shortlisted", "skipped"]),
    ("shortlisted", &["applied", "closed"]),
    ("applied", &["interviewing"]),
    ("interviewing", &["closed"]),
];

/// 当前状态可迁入的状态；终态为空。
pub fn reachable(current: &str) -> &[&str] {
    CANDIDATE_TRANSITIONS.iter().find(|(from, _)| *from == current).map(|(_, to)| *to).unwrap_or(&[])
}

/// 终态：不能再迁出。
pub fn is_terminal(status: &str) -> bool {
    reachable(status).is_empty()
}

/// 状态的中文名称（确认卡片文案用）。
pub fn status_label(status: &str) -> &'static str {
    match status {
        "new" => "新加入",
        "triaging" => "待处理",
        "shortlisted" => "已入围",
        "applied" => "已投递",
        "interviewing" => "面试中",
        "closed" => "已结束",
        "skipped" => "已跳过",
        _ => "未知状态",
    }
}

/// 迁移校验：目标必须是合法状态；已有记录只能迁到可达状态（原状态不变视为无操作，用于只改备注）；
/// 新建（`current = None`）可以用任一非终态。非法 → 400 `VALIDATION`，`details.reachable` 列出可选值。
pub fn transition(current: Option<&str>, target: &str) -> Result<(), AppError> {
    if !CANDIDATE_STATUSES.contains(&target) {
        return Err(AppError::validation(format!("status 必须是 {} 之一", CANDIDATE_STATUSES.join(" / "))));
    }
    let Some(current) = current else {
        return if is_terminal(target) { Err(illegal(None, target)) } else { Ok(()) };
    };
    if current == target {
        return Ok(());
    }
    if !reachable(current).contains(&target) {
        return Err(illegal(Some(current), target));
    }
    Ok(())
}

fn illegal(from: Option<&str>, to: &str) -> AppError {
    let next: Vec<&str> = match from {
        Some(current) => reachable(current).to_vec(),
        None => CANDIDATE_STATUSES.iter().copied().filter(|s| !is_terminal(s)).collect(),
    };
    let message = match from {
        Some(current) => format!("候选状态不能从 {current} 直接变为 {to}"),
        None => format!("新加入的候选不能直接是 {to}"),
    };
    AppError::validation(message).with_details(
        json!({ "field": "status", "reason": "illegal_transition", "from": from, "to": to, "reachable": next }),
    )
}

/// 候选卡片：岗位卡片 + 求职状态 / 备注。
#[derive(Debug, Clone, Serialize)]
pub struct CandidateCard {
    #[serde(flatten)]
    pub job: JobCard,
    pub status: String,
    pub note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CandidatePage {
    pub items: Vec<CandidateCard>,
    pub next_cursor: Option<String>,
    /// 满足筛选条件的候选总数（与分页无关）。
    pub total: i64,
}

/// 列表参数 → [`CandidateFilter`]；`limits = (上限, 缺省页长)`。
pub fn parse_filter(q: &Value, limits: (u64, u64)) -> Result<CandidateFilter, AppError> {
    let status = match param(q, &["status"]) {
        None => None,
        Some(v) => {
            let s = v.as_str().map(str::trim).ok_or_else(|| AppError::validation("status 必须是字符串"))?;
            if s.is_empty() {
                None
            } else if CANDIDATE_STATUSES.contains(&s) {
                Some(s.to_owned())
            } else {
                return Err(AppError::validation(format!("status 必须是 {} 之一", CANDIDATE_STATUSES.join(" / "))));
            }
        }
    };
    Ok(CandidateFilter { status, cursor: parse_cursor(param(q, &["cursor"]))?, limit: limit(q.get("limit"), limits)? })
}

/// 游标 `<updated_at>|<job_id>`：列表按 `updated_at DESC, job_id DESC`，翻页时原样回传上一页末项的位置。
pub fn parse_cursor(v: Option<&Value>) -> Result<Option<(String, i64)>, AppError> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let bad = || AppError::validation("cursor 无效，请不带 cursor 重新查询");
    let s = v.as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(bad)?;
    let (at, id) = s.split_once('|').ok_or_else(bad)?;
    let id: i64 = id.parse().ok().filter(|id| *id > 0).ok_or_else(bad)?;
    if at.is_empty() {
        return Err(bad());
    }
    Ok(Some((at.to_owned(), id)))
}

fn encode_cursor(row: &CandidateRow) -> String {
    format!("{}|{}", row.updated_at, row.job_id)
}

/// 候选列表：先取一页候选记录，再按 id 取岗位卡片，保持「最近更新在前」的顺序。
pub async fn list(state: &AppState, project_id: i64, filter: &CandidateFilter) -> Result<CandidatePage, AppError> {
    let queried = filter.clone();
    let (rows, jobs, total) = state
        .db
        .with_conn(move |c| {
            let (rows, total) = CandidateRepo::list(c, project_id, &queried)?;
            let ids: Vec<i64> = rows.iter().map(|r| r.job_id).collect();
            Ok((rows, JobRepo::list_by_ids(c, project_id, &ids)?, total))
        })
        .await?;
    let more = rows.len() > filter.limit;
    let next_cursor = more.then(|| rows.get(filter.limit - 1).map(encode_cursor)).flatten();
    let items = pair(rows.into_iter().take(filter.limit).collect(), jobs);
    Ok(CandidatePage { items, next_cursor, total })
}

/// 按候选记录的顺序配对岗位（`list_by_ids` 按 id 升序返回；岗位已不存在的记录跳过）。
pub fn pair(rows: Vec<CandidateRow>, jobs: Vec<JobRow>) -> Vec<CandidateCard> {
    let mut jobs: Vec<Option<JobRow>> = jobs.into_iter().map(Some).collect();
    rows.into_iter()
        .filter_map(|r| {
            let slot = jobs.iter_mut().find(|j| j.as_ref().is_some_and(|j| j.id == r.job_id))?;
            Some(CandidateCard {
                job: JobCard::from(slot.take()?),
                status: r.status,
                note: r.note,
                created_at: r.created_at,
                updated_at: r.updated_at,
            })
        })
        .collect()
}

struct Written {
    job: JobRow,
    row: CandidateRow,
    from: Option<String>,
    note_changed: bool,
}

/// 备注写法：外层 `None` 保持不变；`Some(None)` 清空；`Some(Some(text))` 改为 text。
pub type Note = Option<Option<String>>;

/// 备注参数：`None` 保持不变；空白视为清空；超过 [`NOTE_MAX_CHARS`] 或含控制字符 → 400。
pub fn parse_note(note: Option<&str>) -> Result<Note, AppError> {
    let Some(note) = note else {
        return Ok(None);
    };
    let trimmed = note.trim();
    if trimmed.is_empty() {
        return Ok(Some(None));
    }
    if trimmed.chars().count() > NOTE_MAX_CHARS {
        return Err(AppError::validation(format!("note 最多 {NOTE_MAX_CHARS} 字")));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(AppError::validation("note 不能包含控制字符"));
    }
    Ok(Some(Some(trimmed.to_owned())))
}

/// 事务内的校验（写入与预览共用）：岗位须属于本方向（否则 404），迁移须合法（[`transition`]）。
fn locate(
    conn: &Connection,
    job_id: i64,
    project_id: i64,
    status: &str,
) -> rusqlite::Result<Result<(JobRow, Option<CandidateRow>), AppError>> {
    let Some(job) = JobRepo::get(conn, job_id)?.filter(|j| j.project_id == project_id) else {
        return Ok(Err(AppError::not_found("岗位不存在")));
    };
    let current = CandidateRepo::get(conn, project_id, job_id)?;
    if let Err(e) = transition(current.as_ref().map(|r| r.status.as_str()), status) {
        return Ok(Err(e));
    }
    Ok(Ok((job, current)))
}

/// [`plan_put`] 的核对结果：将发生的变化（不写入）。
#[derive(Debug, Clone)]
pub struct PlannedPut {
    pub job: JobCard,
    /// 当前候选状态；尚未加入候选为 `None`。
    pub current: Option<String>,
    pub current_note: Option<String>,
    pub target: String,
    /// 备注写法：保持不变 / 清空 / 改为。
    pub note: Note,
}

impl PlannedPut {
    /// 状态是否会变化（尚未加入候选视为变化）。
    pub fn status_changes(&self) -> bool {
        self.current.as_deref() != Some(self.target.as_str())
    }

    /// 备注是否会变化（省略备注、或与当前备注相同 → 不变）。
    pub fn note_changes(&self) -> bool {
        match &self.note {
            None => false,
            Some(next) => next.as_deref() != self.current_note.as_deref(),
        }
    }
}

/// 预览用：按当前库核对岗位归属、迁移合法性与备注写法（MCP `set_candidate_status` 首次调用）；不动任何数据。
pub async fn plan_put(
    state: &AppState,
    job_id: i64,
    project_id: i64,
    status: &str,
    note: Option<&str>,
) -> Result<PlannedPut, AppError> {
    let status = status.trim().to_owned();
    let note = parse_note(note)?;
    state
        .db
        .with_conn(move |c| -> rusqlite::Result<Result<PlannedPut, AppError>> {
            let (job, current) = match locate(c, job_id, project_id, &status)? {
                Ok(found) => found,
                Err(e) => return Ok(Err(e)),
            };
            let (current_note, current) = match current {
                Some(row) => (row.note, Some(row.status)),
                None => (None, None),
            };
            Ok(Ok(PlannedPut { job: job.into(), current, current_note, target: status, note }))
        })
        .await?
}

/// 加入候选 / 更新状态与备注。岗位须属于本方向（否则 404）；状态迁移由 [`transition`] 把关。
pub async fn put(
    state: &AppState,
    job_id: i64,
    project_id: i64,
    status: &str,
    note: Option<&str>,
) -> Result<CandidateCard, AppError> {
    let status = status.trim().to_owned();
    let note = parse_note(note)?;
    let ts = now_iso();
    let written = state
        .db
        .with_conn(move |c| -> rusqlite::Result<Result<Written, AppError>> {
            let tx = c.unchecked_transaction()?;
            let (job, current) = match locate(&tx, job_id, project_id, &status)? {
                Ok(found) => found,
                Err(e) => return Ok(Err(e)),
            };
            CandidateRepo::upsert_status(&tx, project_id, job_id, &status, &ts)?;
            let note_changed = match &note {
                Some(n) => CandidateRepo::set_note(&tx, project_id, job_id, n.as_deref(), &ts)? > 0,
                None => false,
            };
            JobRepo::clear_is_new(&tx, job_id)?;
            let row = CandidateRepo::get(&tx, project_id, job_id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            tx.commit()?;
            Ok(Ok(Written { job, from: current.map(|r| r.status), row, note_changed }))
        })
        .await?;
    let written = written?;
    let created = written.from.is_none();
    state
        .audit
        .record(
            "candidate.set",
            Some(&job_id.to_string()),
            Some(project_id),
            None,
            "ok",
            json!({
                "job_id": job_id,
                "from": written.from,
                "to": written.row.status,
                "created": created,
                "note_changed": written.note_changed,
            }),
        )
        .await?;
    state.bus.publish(
        KIND_JOBS_UPDATED,
        Some(project_id),
        json!({ "reason": "candidate", "inserted": 0, "updated": 1, "rejected": 0 }),
    );
    let Written { job, row, .. } = written;
    Ok(CandidateCard {
        job: job.into(),
        status: row.status,
        note: row.note,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

/// 移出候选；不是本方向候选 → 404。
pub async fn remove(state: &AppState, job_id: i64, project_id: i64) -> Result<(), AppError> {
    let deleted = state.db.with_conn(move |c| CandidateRepo::delete(c, project_id, job_id)).await?;
    if deleted == 0 {
        return Err(AppError::not_found("该岗位不是候选"));
    }
    state
        .audit
        .record(
            "candidate.remove",
            Some(&job_id.to_string()),
            Some(project_id),
            None,
            "ok",
            json!({ "job_id": job_id }),
        )
        .await?;
    state.bus.publish(
        KIND_JOBS_UPDATED,
        Some(project_id),
        json!({ "reason": "candidate", "inserted": 0, "updated": 1, "rejected": 0 }),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transitions_follow_the_candidate_state_machine() {
        for (from, to) in CANDIDATE_TRANSITIONS {
            assert_eq!(reachable(from), to);
            for next in to {
                transition(Some(from), next).unwrap();
            }
        }
        // 终态不可再迁出；不可跳级、不可回退
        for (from, to) in [
            ("closed", "new"),
            ("skipped", "triaging"),
            ("new", "applied"),
            ("triaging", "new"),
            ("shortlisted", "interviewing"),
            ("applied", "shortlisted"),
            ("interviewing", "applied"),
        ] {
            let err = transition(Some(from), to).unwrap_err();
            assert_eq!(err.code, crate::error::ErrorCode::Validation, "{from} -> {to}");
            assert_eq!(err.message, format!("候选状态不能从 {from} 直接变为 {to}"));
            assert_eq!(err.details["reason"], "illegal_transition");
            assert_eq!((err.details["from"].as_str(), err.details["to"].as_str()), (Some(from), Some(to)));
        }
        assert_eq!(
            transition(Some("triaging"), "applied").unwrap_err().details["reachable"],
            json!(["shortlisted", "skipped"])
        );
        assert_eq!(transition(Some("closed"), "applied").unwrap_err().details["reachable"], json!([]));
        // 原状态不变：无操作，用于只改备注
        for status in CANDIDATE_STATUSES {
            transition(Some(status), status).unwrap();
        }

        // 新建：任一非终态
        for status in ["new", "triaging", "shortlisted", "applied", "interviewing"] {
            transition(None, status).unwrap();
        }
        for status in ["closed", "skipped"] {
            let err = transition(None, status).unwrap_err();
            assert_eq!(err.message, format!("新加入的候选不能直接是 {status}"));
            assert_eq!(err.details["from"], Value::Null);
            assert_eq!(err.details["reachable"], json!(["new", "triaging", "shortlisted", "applied", "interviewing"]));
        }

        // 未知状态
        let err = transition(None, "hired").unwrap_err();
        assert_eq!(
            err.message,
            "status 必须是 new / triaging / shortlisted / applied / interviewing / closed / skipped 之一"
        );
        assert_eq!(transition(Some("hired"), "new").unwrap_err().details["reachable"], json!([]));
        assert!(CANDIDATE_STATUSES.iter().all(|s| is_terminal(s) == ["closed", "skipped"].contains(s)));

        assert_eq!(
            CANDIDATE_STATUSES.iter().map(|s| status_label(s)).collect::<Vec<_>>(),
            ["新加入", "待处理", "已入围", "已投递", "面试中", "已结束", "已跳过"]
        );
    }

    #[test]
    fn list_filters_and_cursors_are_parsed() {
        let filter = parse_filter(
            &json!({ "status": "applied", "cursor": "2026-01-02T10:00:00+08:00|42", "limit": "7" }),
            REST_LIMITS,
        )
        .unwrap();
        assert_eq!(
            filter,
            CandidateFilter {
                status: Some("applied".into()),
                cursor: Some(("2026-01-02T10:00:00+08:00".into(), 42)),
                limit: 7
            }
        );
        let filter = parse_filter(&json!({}), MCP_LIMITS).unwrap();
        assert_eq!(filter, CandidateFilter { status: None, cursor: None, limit: 20 });
        // 状态空串 = 不过滤
        assert_eq!(
            parse_filter(&json!({ "status": "" }), REST_LIMITS).unwrap(),
            CandidateFilter { status: None, cursor: None, limit: 50 }
        );
        for bad in [
            json!({ "status": "hired" }),
            json!({ "status": 7 }),
            json!({ "limit": 0 }),
            json!({ "limit": 201 }),
            json!({ "cursor": "" }),
            json!({ "cursor": "x" }),
            json!({ "cursor": "|3" }),
            json!({ "cursor": "2026|x" }),
            json!({ "cursor": "2026|0" }),
            json!({ "cursor": 3 }),
        ] {
            assert_eq!(parse_filter(&bad, REST_LIMITS).unwrap_err().code, crate::error::ErrorCode::Validation, "{bad}");
        }
        assert_eq!(parse_cursor(Some(&json!("2026|3"))).unwrap(), Some(("2026".into(), 3)));
        assert_eq!(parse_cursor(Some(&Value::Null)).unwrap(), None);
    }

    #[test]
    fn notes_keep_clear_or_reject_by_length() {
        assert_eq!(parse_note(None).unwrap(), None);
        assert_eq!(parse_note(Some("  已投递，等反馈 ")).unwrap(), Some(Some("已投递，等反馈".into())));
        assert_eq!(parse_note(Some("   ")).unwrap(), Some(None));
        assert_eq!(
            parse_note(Some(&"长".repeat(NOTE_MAX_CHARS))).unwrap().map(|n| n.map(|n| n.chars().count())),
            Some(Some(NOTE_MAX_CHARS))
        );
        assert!(parse_note(Some(&"长".repeat(NOTE_MAX_CHARS + 1))).is_err());
        assert!(parse_note(Some("a\nb")).is_err());
    }
}
