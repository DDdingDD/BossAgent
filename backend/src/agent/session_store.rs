//! 会话索引（ADR-005、ARCH §6.7）：Pi RPC 没有 `get_session_list`，由 Rust 扫描 `--session-dir` 派生。
//!
//! 目录布局（Pi `session-format.md`）：`<session-dir>/--<cwd 去首分隔符、/ \\ : → -->--/<ts>_<id>.jsonl`；
//! 首行 header `{"type":"session","version":3,"id","timestamp","cwd"}`，显示名为最新一条 `session_info`。
//! 只收录 header `cwd` 等于本方向工作区的文件；`agent_sessions` 是派生索引，可随时重建。

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use time::OffsetDateTime;

use crate::error::AppError;
use crate::state::AppState;
use crate::storage::repos::sessions::AgentSessionRepo;
use crate::util::{iso_at, normalize_path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedSession {
    pub pi_session_id: String,
    pub file_path: PathBuf,
    pub title: Option<String>,
    pub created_at: String,
    pub last_active_at: String,
}

/// 递归扫描 `sessions_dir`，只保留 `cwd` 等于 `workspace` 的会话文件，按最近活动倒序。
pub fn scan(sessions_dir: &Path, workspace: &Path) -> Vec<ScannedSession> {
    let mut files = Vec::new();
    collect_jsonl(sessions_dir, &mut files);
    let mut items: Vec<ScannedSession> = files.into_iter().filter_map(|p| read_session(&p, workspace)).collect();
    items.sort_by(|a, b| b.last_active_at.cmp(&a.last_active_at).then_with(|| b.file_path.cmp(&a.file_path)));
    items
}

fn collect_jsonl(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(t) if t.is_dir() => collect_jsonl(&path, out),
            Ok(_) if path.extension().is_some_and(|e| e == "jsonl") => out.push(path),
            _ => {}
        }
    }
}

fn read_session(path: &Path, workspace: &Path) -> Option<ScannedSession> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut first = String::new();
    if reader.read_line(&mut first).ok()? == 0 {
        return None;
    }
    let header: serde_json::Value = serde_json::from_str(first.trim_end()).ok()?;
    if header["type"] != "session" {
        return None;
    }
    let cwd = header["cwd"].as_str()?;
    if !same_path(Path::new(cwd), workspace) {
        return None;
    }
    let pi_session_id = header["id"].as_str()?.to_owned();
    let created_at = header["timestamp"].as_str().unwrap_or("").to_owned();

    // 最新一条 session_info 为显示名
    let mut title = None;
    let mut line = String::new();
    while reader.read_line(&mut line).ok().is_some_and(|n| n > 0) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim_end())
            && v["type"] == "session_info"
        {
            title = v["name"].as_str().map(str::to_owned);
        }
        line.clear();
    }
    let last_active_at = mtime_iso(path).unwrap_or_else(|| created_at.clone());
    Some(ScannedSession { pi_session_id, file_path: path.to_path_buf(), title, created_at, last_active_at })
}

/// Windows 路径大小写不敏感；两边都规范化（存在则 canonicalize）后比较。
fn same_path(a: &Path, b: &Path) -> bool {
    let a = normalize_path(a);
    let b = normalize_path(b);
    #[cfg(windows)]
    {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn mtime_iso(path: &Path) -> Option<String> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let t: OffsetDateTime = modified.into();
    Some(iso_at(t))
}

/// 读会话文件首行 header（`switch_session` 前校验 `cwd`；ADR-005）。
pub fn read_header(path: &Path) -> Option<serde_json::Value> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut first = String::new();
    if reader.read_line(&mut first).ok()? == 0 {
        return None;
    }
    let header: serde_json::Value = serde_json::from_str(first.trim_end()).ok()?;
    (header["type"] == "session").then_some(header)
}

/// `switch_session` 的目标必须是本方向工作区的会话文件（禁止跨方向切换，§6.7）。
pub fn ensure_session_belongs(path: &Path, workspace: &Path) -> Result<(), AppError> {
    let header = read_header(path).ok_or_else(|| AppError::not_found("会话文件不存在或无法读取"))?;
    let cwd = header["cwd"].as_str().unwrap_or_default();
    if !same_path(Path::new(cwd), workspace) {
        return Err(AppError::forbidden("该会话属于其他求职方向，请切换方向后再打开"));
    }
    Ok(())
}

/// 扫描并以扫描结果刷新 `agent_sessions`（upsert；清理已不存在的文件对应的行；保留本地改名）。
pub async fn sync(state: &AppState, project_id: i64, workspace: &Path) -> Result<Vec<crate::storage::repos::sessions::AgentSession>, AppError> {
    let sessions_dir = crate::workspace::sessions_dir(workspace);
    let workspace = workspace.to_path_buf();
    let scanned = tokio::task::spawn_blocking(move || scan(&sessions_dir, &workspace))
        .await
        .map_err(|e| AppError::internal(format!("会话扫描任务失败：{e}")))?;
    state
        .db
        .with_conn(move |c| {
            let mut ids = Vec::with_capacity(scanned.len());
            for s in &scanned {
                let title = s.title.clone().unwrap_or_default();
                let title = if title.is_empty() { None } else { Some(title.as_str()) };
                let row_id = AgentSessionRepo::upsert(
                    c,
                    project_id,
                    &s.pi_session_id,
                    &s.file_path.to_string_lossy(),
                    title,
                    &s.created_at,
                    &s.last_active_at,
                )?;
                ids.push(row_id);
            }
            // 本地库里有、磁盘上没有的 → 删除索引行
            let stale: Vec<i64> = AgentSessionRepo::list(c, project_id)?
                .into_iter()
                .filter(|row| !ids.contains(&row.id))
                .map(|row| row.id)
                .collect();
            for id in stale {
                AgentSessionRepo::delete(c, project_id, id)?;
            }
            AgentSessionRepo::list(c, project_id)
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_filters_by_cwd_and_reads_latest_name() {
        let dir = tempfile::tempdir().unwrap();
        let ws_a = dir.path().join("p_1");
        let ws_b = dir.path().join("p_2");
        std::fs::create_dir_all(&ws_a).unwrap();
        std::fs::create_dir_all(&ws_b).unwrap();
        let sessions = dir.path().join("sessions");
        let sub = sessions.join("--tmp-p_1--");
        std::fs::create_dir_all(&sub).unwrap();

        let write = |name: &str, lines: &[String]| std::fs::write(sub.join(name), lines.join("\n") + "\n").unwrap();
        let a1 = format!(r#"{{"type":"session","version":3,"id":"a1","timestamp":"2026-01-01T00:00:00.000Z","cwd":{}}}"#, serde_json::json!(ws_a.to_string_lossy()));
        write(
            "20260101_a1.jsonl",
            &[
                a1,
                r#"{"type":"session_info","id":"x","parentId":null,"timestamp":"2026-01-01T00:01:00.000Z","name":"旧名字"}"#.into(),
                r#"{"type":"session_info","id":"y","parentId":"x","timestamp":"2026-01-01T00:02:00.000Z","name":"新名字"}"#.into(),
            ],
        );
        let b1 = format!(r#"{{"type":"session","version":3,"id":"b1","timestamp":"2026-01-02T00:00:00.000Z","cwd":{}}}"#, serde_json::json!(ws_b.to_string_lossy()));
        write("20260102_b1.jsonl", &[b1]);
        std::fs::write(sub.join("notes.txt"), "not a session").unwrap();

        let found = scan(&sessions, &ws_a);
        assert_eq!(found.len(), 1, "只收录 cwd 等于工作区 a 的会话");
        assert_eq!(found[0].pi_session_id, "a1");
        assert_eq!(found[0].title.as_deref(), Some("新名字"));
        assert_eq!(found[0].created_at, "2026-01-01T00:00:00.000Z");
        assert!(ensure_session_belongs(&found[0].file_path, &ws_a).is_ok());
        assert!(ensure_session_belongs(&found[0].file_path, &ws_b).is_err());
        assert!(read_header(&sub.join("notes.txt")).is_none());
    }

    #[test]
    fn system_time_converts_to_iso() {
        let iso = mtime_iso(std::path::Path::new(".")).unwrap();
        assert!(iso.contains('T'), "{iso}");
    }
}
