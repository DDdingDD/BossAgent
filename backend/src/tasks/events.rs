//! 全局任务事件总线（ARCH §8.1、§9.3、ADR-019）。
//!
//! 与 Agent 总线 [`crate::bus::EventBus`] 结构相同（`broadcast` + 单调 `seq` + 环形缓冲），但序号域独立、
//! 信封必带 `task_id / project_id / status`，且不按方向过滤：任务事件与方向切换解耦（AC-02-10），
//! `/ws/tasks` 与 `GET /api/tasks/events?since=` 共用一条总线。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::Value;
use tokio::sync::broadcast;

pub const CAPACITY: usize = 2048;

/// 任务状态 / 进度变化，`payload` 为 `TaskView`。
pub const KIND_TASK_UPDATE: &str = "task.update";
/// 任务日志行，`payload` 为 [`super::logs::LogLine`]。
pub const KIND_TASK_LOG: &str = "task.log";
/// `/ws/tasks` 首帧与 `Lagged` 后的重同步快照，`payload = {current, latest_seq, login_state, breaker, active_attempt}`。
pub const KIND_TASK_SNAPSHOT: &str = "task.snapshot";
/// 全局浏览器锁释放（ARCH §8.3），`payload = {kind, task_id, project_id}`。
pub const KIND_BROWSER_LOCK: &str = "browser_lock.released";
/// 平台写尝试状态变化（M4），`payload` 为 `WriteAttemptView`，`status` 为尝试状态；全局事件（不按方向过滤）。
pub const KIND_ATTEMPT_UPDATE: &str = "attempt.update";
/// 熔断触发（M4），`payload = {scope, reason, tripped_at}`。
pub const KIND_BREAKER_TRIPPED: &str = "breaker.tripped";
/// 用户解除熔断（M4），`payload = {scope, was_open}`。
pub const KIND_BREAKER_RESET: &str = "breaker.reset";

#[derive(Debug, Clone, Serialize)]
pub struct TaskEnvelope {
    pub seq: u64,
    /// 任务 / 方向对全局事件（锁释放、快照）可为 `null`。
    pub task_id: Option<i64>,
    pub project_id: Option<i64>,
    pub kind: String,
    pub status: Option<String>,
    pub ts: String,
    pub payload: Value,
}

#[derive(Clone)]
pub struct TaskEventBus {
    tx: broadcast::Sender<TaskEnvelope>,
    seq: Arc<AtomicU64>,
    /// 最近事件的环形缓冲（`since` 补偿用；与通道容量一致）。
    ring: Arc<Mutex<VecDeque<TaskEnvelope>>>,
    capacity: usize,
}

impl Default for TaskEventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskEventBus {
    pub fn new() -> Self {
        Self::with_capacity(CAPACITY)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        let (tx, _) = broadcast::channel(capacity);
        Self {
            tx,
            seq: Arc::new(AtomicU64::new(0)),
            ring: Arc::new(Mutex::new(VecDeque::with_capacity(capacity))),
            capacity,
        }
    }

    /// 发布事件并返回其 `seq`。无订阅者时静默丢弃（`seq` 仍然递增）。
    pub fn publish(
        &self,
        kind: &str,
        task_id: Option<i64>,
        project_id: Option<i64>,
        status: Option<&str>,
        payload: Value,
    ) -> u64 {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let env = TaskEnvelope {
            seq,
            task_id,
            project_id,
            kind: kind.to_owned(),
            status: status.map(str::to_owned),
            ts: crate::util::now_iso(),
            payload,
        };
        {
            let mut ring = self.ring.lock().expect("task event ring poisoned");
            if ring.len() >= self.capacity {
                ring.pop_front();
            }
            ring.push_back(env.clone());
        }
        let _ = self.tx.send(env);
        seq
    }

    pub fn subscribe(&self) -> broadcast::Receiver<TaskEnvelope> {
        self.tx.subscribe()
    }

    pub fn latest_seq(&self) -> u64 {
        self.seq.load(Ordering::SeqCst)
    }

    /// 重放 `seq > since` 的全部事件。返回 `(事件, 是否完整)`：缓冲最早的事件不是 `since + 1`
    /// （更早的事件已被淘汰）→ 不完整，调用方应改用快照 + 历史接口补偿。
    pub fn replay_after(&self, since: u64) -> (Vec<TaskEnvelope>, bool) {
        let ring = self.ring.lock().expect("task event ring poisoned");
        let complete = ring.front().is_none_or(|oldest| oldest.seq <= since.saturating_add(1));
        let events = ring.iter().filter(|e| e.seq > since).cloned().collect();
        (events, complete)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn seq_is_monotonic_and_envelope_carries_task_fields() {
        let bus = TaskEventBus::new();
        let mut rx = bus.subscribe();
        assert_eq!(bus.publish(KIND_TASK_UPDATE, Some(7), Some(3), Some("running"), json!({"id": 7})), 1);
        assert_eq!(bus.publish(KIND_BROWSER_LOCK, None, None, None, json!({})), 2);
        let first = rx.try_recv().unwrap();
        let second = rx.try_recv().unwrap();
        assert_eq!((first.seq, first.task_id, first.project_id, first.status.as_deref()), (1, Some(7), Some(3), Some("running")));
        assert_eq!((second.kind.as_str(), second.task_id, second.status.as_deref()), (KIND_BROWSER_LOCK, None, None));
        // 信封序列化：task_id / project_id / status 对全局事件为 null 而非缺省，前端类型稳定
        let v = serde_json::to_value(&second).unwrap();
        assert_eq!(v["task_id"], json!(null));
        assert_eq!(v["status"], json!(null));
        assert_eq!(v["kind"], json!("browser_lock.released"));
        assert_eq!(bus.latest_seq(), 2);
    }

    #[test]
    fn lagged_receiver_can_detect_gap() {
        let bus = TaskEventBus::with_capacity(2);
        let mut rx = bus.subscribe();
        for i in 0..5 {
            bus.publish("k", Some(i), None, None, json!({"i": i}));
        }
        match rx.try_recv() {
            Err(broadcast::error::TryRecvError::Lagged(n)) => assert!(n >= 3),
            other => panic!("expected Lagged, got {other:?}"),
        }
    }

    #[test]
    fn replay_reports_gaps() {
        let bus = TaskEventBus::with_capacity(3);
        for i in 1..=5 {
            bus.publish("k", Some(i), None, None, json!({"i": i})); // 淘汰 seq 1、2
        }
        let (events, complete) = bus.replay_after(2);
        assert!(complete);
        assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![3, 4, 5]);
        // since=0：seq 1、2 已淘汰 → 不完整，但现有事件仍返回供参考
        let (events, complete) = bus.replay_after(0);
        assert!(!complete);
        assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![3, 4, 5]);
        // since=最新 → 无事件、完整
        let (events, complete) = bus.replay_after(5);
        assert!(complete && events.is_empty());
        // 缓冲未满时从 0 起全部完整
        let bus = TaskEventBus::with_capacity(10);
        bus.publish("k", None, None, None, json!({}));
        assert!(bus.replay_after(0).1);
    }
}
