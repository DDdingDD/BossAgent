//! 任务日志（ARCH §8.2「日志」、§12.2）：每个任务一个 2000 行内存环形缓冲，同时追加写
//! `<workspace>/logs/tasks/<task_id>.log`（JSONL，与审计日志同风格）。进程重启后环形缓冲为空时回退读
//! 文件尾部 ≤ 2000 行，行号 `n` 从文件末行续接，`GET /api/tasks/:id/logs?since=` 跨重启仍可用。
//! 文件写入失败只记日志，不影响任务。

use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

/// 内存环形缓冲行数上限。
pub const RING_CAP: usize = 2000;
/// 回退读文件时最多读取的字节数（足以覆盖 2000 行）。
const FILE_TAIL_BYTES: u64 = 1024 * 1024;
const LEVELS: [&str; 4] = ["debug", "info", "warn", "error"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogLine {
    /// 任务内行号，从 1 起单调递增（跨重启续接）。
    pub n: u64,
    pub ts: String,
    pub level: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyword: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub city: Option<String>,
}

#[derive(Clone, Default)]
pub struct TaskLogs {
    rings: Arc<Mutex<HashMap<i64, Ring>>>,
}

#[derive(Default)]
struct Ring {
    lines: VecDeque<LogLine>,
    /// 下一行行号。
    next_n: u64,
}

impl Ring {
    /// 以文件末行为起点续接行号（进程重启后首次使用该任务时调用）。
    fn open(file: Option<&Path>) -> Self {
        let next_n = file
            .map(read_tail)
            .and_then(|lines| lines.last().map(|l| l.n + 1))
            .unwrap_or(1);
        Self { lines: VecDeque::with_capacity(RING_CAP), next_n }
    }

    /// 环内最早行号（空环 = 下一行号）；小于它的行只存在于文件中。
    fn first_n(&self) -> u64 {
        self.lines.front().map_or(self.next_n, |l| l.n)
    }
}

impl TaskLogs {
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一行并返回（含行号）。`file` 为该任务的日志文件路径；`None` 时只进内存。
    pub fn append(
        &self,
        task_id: i64,
        file: Option<&Path>,
        level: &str,
        message: &str,
        keyword: Option<&str>,
        city: Option<&str>,
    ) -> LogLine {
        let mut rings = self.rings.lock().expect("task log rings poisoned");
        let ring = rings.entry(task_id).or_insert_with(|| Ring::open(file));
        let line = LogLine {
            n: ring.next_n,
            ts: crate::util::now_iso(),
            // sidecar 输出不可信：未知级别归为 info
            level: normalize_level(level),
            message: message.to_owned(),
            keyword: keyword.map(str::to_owned),
            city: city.map(str::to_owned),
        };
        ring.next_n += 1;
        ring.lines.push_back(line.clone());
        if ring.lines.len() > RING_CAP {
            ring.lines.pop_front();
        }
        if let Some(file) = file
            && let Err(e) = append_line(file, &line)
        {
            tracing::warn!(task_id, error = %e, "task log file append failed");
        }
        line
    }

    /// `n > since` 的日志行（按行号升序，最多 `limit` 条）。返回 `(行, eof)`，`eof = false` 表示还有更多。
    /// 环形缓冲优先；`since` 早于环起点或进程重启后环为空时，用文件尾部补齐。
    pub fn tail(&self, task_id: i64, file: Option<&Path>, since: u64, limit: usize) -> (Vec<LogLine>, bool) {
        let mut rings = self.rings.lock().expect("task log rings poisoned");
        let ring = rings.entry(task_id).or_insert_with(|| Ring::open(file));
        let first_n = ring.first_n();
        let mut lines: Vec<LogLine> = Vec::new();
        if first_n > since.saturating_add(1)
            && let Some(file) = file
        {
            lines.extend(read_tail(file).into_iter().filter(|l| l.n > since && l.n < first_n));
        }
        let total = lines.len() + ring.lines.iter().filter(|l| l.n > since).count();
        lines.extend(ring.lines.iter().filter(|l| l.n > since).cloned());
        let eof = total <= limit;
        lines.truncate(limit);
        (lines, eof)
    }

    /// 最近 `limit` 行（按行号升序），供 Agent 轮询任务状态时看日志尾部。环形缓冲优先；环内不足 `limit` 且更早的行
    /// 只在文件里（环已释放 / 进程重启后为空）时用文件尾部补齐。
    pub fn tail_last(&self, task_id: i64, file: Option<&Path>, limit: usize) -> Vec<LogLine> {
        if limit == 0 {
            return Vec::new();
        }
        let mut rings = self.rings.lock().expect("task log rings poisoned");
        let ring = rings.entry(task_id).or_insert_with(|| Ring::open(file));
        let mut lines: Vec<LogLine> = ring.lines.iter().rev().take(limit).cloned().collect();
        lines.reverse();
        if lines.len() < limit && ring.first_n() > 1 && let Some(file) = file {
            // 环内最早的行之前还有行只在文件里：取文件尾部补齐
            let oldest = lines.first().map_or(u64::MAX, |l| l.n);
            let need = limit - lines.len();
            let mut older: Vec<LogLine> = read_tail(file).into_iter().filter(|l| l.n < oldest).collect();
            older.drain(..older.len().saturating_sub(need));
            older.extend(lines);
            lines = older;
        }
        lines
    }

    /// 释放内存环形缓冲（任务终态后调用；历史行仍可从文件读取）。
    pub fn forget(&self, task_id: i64) {
        self.rings.lock().expect("task log rings poisoned").remove(&task_id);
    }
}

fn normalize_level(level: &str) -> String {
    if LEVELS.contains(&level) {
        level.to_owned()
    } else {
        "info".to_owned()
    }
}

fn append_line(path: &Path, line: &LogLine) -> std::io::Result<()> {
    let mut open = OpenOptions::new();
    open.create(true).append(true);
    let mut file = match open.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            open.open(path)?
        }
        Err(e) => return Err(e),
    };
    writeln!(file, "{}", serde_json::to_string(line).expect("LogLine serializes"))
}

/// 读取文件尾部（≤ [`FILE_TAIL_BYTES`]）并解析为日志行；首行可能被截断，丢弃。
fn read_tail(path: &Path) -> Vec<LogLine> {
    let Ok(mut file) = File::open(path) else { return Vec::new() };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(FILE_TAIL_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    lines.iter().filter_map(|l| serde_json::from_str::<LogLine>(l).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn ring_keeps_last_2000_and_file_has_everything() {
        let dir = dir();
        let file = dir.path().join("logs/tasks/1.log");
        let logs = TaskLogs::new();
        for i in 1..=2500 {
            let line = logs.append(1, Some(&file), "info", &format!("line {i}"), Some("Rust"), None);
            assert_eq!(line.n, i);
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap().lines().count(), 2500);

        // 环内只剩 2000 行；since 早于环起点 → 用文件补齐
        let (lines, eof) = logs.tail(1, Some(&file), 0, 100);
        assert_eq!((lines.len(), eof), (100, false));
        assert_eq!((lines[0].n, lines[99].n), (1, 100));
        let (lines, eof) = logs.tail(1, Some(&file), 0, 5000);
        assert_eq!((lines.len(), eof), (2500, true));
        // 纯环内分页
        let (lines, eof) = logs.tail(1, Some(&file), 500, 100);
        assert_eq!((lines[0].n, lines[99].n, eof), (501, 600, false));
        let (lines, eof) = logs.tail(1, Some(&file), 2499, 100);
        assert_eq!((lines.len(), lines[0].n, eof), (1, 2500, true));
        // since 已是最新 → 空、eof
        assert_eq!(logs.tail(1, Some(&file), 2500, 100), (Vec::new(), true));
    }

    #[test]
    fn falls_back_to_file_after_restart_and_continues_numbering() {
        let dir = dir();
        let file = dir.path().join("1.log");
        let before = TaskLogs::new();
        for i in 1..=2500 {
            before.append(1, Some(&file), "info", &format!("line {i}"), None, None);
        }

        // 模拟进程重启：新的 TaskLogs 没有内存行，从文件尾部读
        let after = TaskLogs::new();
        let (lines, eof) = after.tail(1, Some(&file), 0, 2000);
        assert_eq!((lines.len(), lines[0].n, lines[1999].n, eof), (2000, 1, 2000, false));
        let (lines, eof) = after.tail(1, Some(&file), 2400, 100);
        assert_eq!((lines.len(), lines[0].n, lines[99].n, eof), (100, 2401, 2500, true));

        // 新行行号从文件末行续接；环内新行 + 文件旧行合并
        for i in 2501..=2505 {
            assert_eq!(after.append(1, Some(&file), "warn", &format!("line {i}"), None, Some("上海")).n, i);
        }
        let (lines, eof) = after.tail(1, Some(&file), 2490, 100);
        let ns: Vec<u64> = lines.iter().map(|l| l.n).collect();
        assert_eq!((ns.len(), ns[0], ns[9], ns[10], ns[14], eof), (15, 2491, 2500, 2501, 2505, true));
        assert_eq!((lines[14].level.as_str(), lines[14].city.as_deref()), ("warn", Some("上海")));
        assert_eq!(std::fs::read_to_string(&file).unwrap().lines().count(), 2505);

        // 释放环后仍可从文件读
        after.forget(1);
        let (lines, eof) = after.tail(1, Some(&file), 2500, 10);
        assert_eq!((lines.len(), lines[0].n, eof), (5, 2501, true));
    }

    #[test]
    fn tail_last_returns_latest_lines_and_falls_back_to_file() {
        let dir = dir();
        let file = dir.path().join("1.log");
        let logs = TaskLogs::new();
        for i in 1..=2500 {
            logs.append(1, Some(&file), "info", &format!("line {i}"), None, None);
        }
        // 环已滚动（2000 行）：直接取环尾
        let lines = logs.tail_last(1, Some(&file), 3);
        assert_eq!((lines.len(), lines[0].n, lines[2].n), (3, 2498, 2500));

        // 环内不足且更早的行只在文件里（释放后又有新行）：用文件尾部补齐
        logs.forget(1);
        for i in 2501..=2503 {
            logs.append(1, Some(&file), "warn", &format!("line {i}"), None, None);
        }
        let lines = logs.tail_last(1, Some(&file), 5);
        let ns: Vec<u64> = lines.iter().map(|l| l.n).collect();
        assert_eq!(ns, [2499, 2500, 2501, 2502, 2503]);
        assert_eq!(lines[4].level, "warn");

        // 重启后环为空：全部来自文件
        let after = TaskLogs::new();
        let lines = after.tail_last(1, Some(&file), 2);
        assert_eq!((lines[0].n, lines[1].n), (2502, 2503));

        // 没有文件 / 行数不足 / limit 0 / 未知任务
        let logs = TaskLogs::new();
        logs.append(9, None, "info", "only", None, None);
        assert_eq!(logs.tail_last(9, None, 10)[0].message, "only");
        assert!(logs.tail_last(9, None, 0).is_empty());
        assert!(logs.tail_last(4, None, 10).is_empty());
    }

    #[test]
    fn level_is_normalized_and_missing_file_is_tolerated() {
        let logs = TaskLogs::new();
        let line = logs.append(5, None, "banana", "hello", None, None);
        assert_eq!(line.level, "info");
        assert_eq!(logs.append(5, None, "error", "boom", None, None).level, "error");
        let (lines, eof) = logs.tail(5, None, 0, 10);
        assert_eq!((lines.len(), eof), (2, true));
        assert_eq!(logs.tail(5, None, 1, 10).0[0].message, "boom");
        // 未知任务、文件不存在 → 空
        assert_eq!(logs.tail(9, None, 0, 10), (Vec::new(), true));
        let dir = dir();
        assert_eq!(logs.tail(9, Some(&dir.path().join("missing.log")), 0, 10), (Vec::new(), true));
        // 文件目录不存在时自动创建；文件行为 JSON，空 keyword 不写出
        let file = dir.path().join("a/b/9.log");
        logs.append(9, Some(&file), "debug", "x", None, None);
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(v["n"], json!(1));
        assert_eq!(v["level"], json!("debug"));
        assert_eq!(v["message"], json!("x"));
        assert!(v["ts"].as_str().is_some_and(|ts| !ts.is_empty()));
        assert!(v.get("keyword").is_none());
    }
}
