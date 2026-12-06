//! Agent 事件总线（ARCH §5.1 `bus`、§9.3）。
//!
//! 单一 `broadcast` 通道按方向（`project_id`）广播事件；全局单调 `seq` 供客户端用
//! `GET /api/agent/state?since=` 补偿滞后（`Lagged`）。容量 2048；同时保留同样长度的
//! 环形缓冲供 `since` 之后的事件重放，超出缓冲则只返回快照并要求刷新。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::Value;
use tokio::sync::broadcast;

pub const CAPACITY: usize = 2048;

pub const KIND_AGENT_EVENT: &str = "agent.event";
pub const KIND_PI_STATE: &str = "pi.state";
pub const KIND_CONFIRMATION_CREATED: &str = "confirmation.created";
pub const KIND_CONFIRMATION_RESOLVED: &str = "confirmation.resolved";
pub const KIND_TASK_EVENT: &str = "task.event";
/// 方向级：岗位库有新增 / 更新（采集入库、断点续采），供前端刷新列表。
pub const KIND_JOBS_UPDATED: &str = "jobs.updated";
/// 方向级：档案项有新增 / 编辑 / 确认 / 拒绝 / 合并 / 拆分，或已确认档案触发了岗位重评，供前端刷新档案页。
pub const KIND_PROFILE_UPDATED: &str = "profile.updated";
/// 方向级：会话有新增消息或送达 / 换微信状态变化（M4 平台写执行器写入），`payload = {conversation_id, job_id, last_message_at,
/// last_direction, delivery_state, wechat_exchange_state}`，供前端刷新沟通面板。
pub const KIND_CONVERSATION_UPDATE: &str = "conversation.update";
/// 方向级：面试有新消息、快捷动作、完成或中止（M5），`payload = InterviewSummary`，供对话页横幅与面试页刷新。
pub const KIND_INTERVIEW_UPDATE: &str = "interview.update";

#[derive(Debug, Clone, Serialize)]
pub struct Envelope {
    pub seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<i64>,
    pub kind: String,
    pub ts: String,
    pub payload: Value,
}

#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<Envelope>,
    seq: Arc<AtomicU64>,
    /// 最近事件的环形缓冲（`since` 补偿用；与通道容量一致）。
    ring: Arc<Mutex<VecDeque<Envelope>>>,
    capacity: usize,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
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
    pub fn publish(&self, kind: &str, project_id: Option<i64>, payload: Value) -> u64 {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let env = Envelope {
            seq,
            project_id,
            kind: kind.to_owned(),
            ts: crate::util::now_iso(),
            payload,
        };
        {
            let mut ring = self.ring.lock().expect("event ring poisoned");
            if ring.len() >= self.capacity {
                ring.pop_front();
            }
            ring.push_back(env.clone());
        }
        let _ = self.tx.send(env);
        seq
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Envelope> {
        self.tx.subscribe()
    }

    pub fn latest_seq(&self) -> u64 {
        self.seq.load(Ordering::SeqCst)
    }

    /// 重放 `seq > since` 且属于 `project_id` 的事件（`None` 不过滤）；与 `/ws/agent?project_id=` 一致，
    /// 绑定方向时仍包含无方向的全局事件（如 `pi.state`）。
    /// 返回 `(事件, 是否完整)`：缓冲最早的事件不是 `since + 1`（更早的事件已被淘汰）→ 不完整，调用方只给快照。
    pub fn replay_after(&self, since: u64, project_id: Option<i64>) -> (Vec<Envelope>, bool) {
        let ring = self.ring.lock().expect("event ring poisoned");
        let complete = ring.front().is_none_or(|oldest| oldest.seq <= since.saturating_add(1));
        let events = ring
            .iter()
            .filter(|e| e.seq > since && project_id.is_none_or(|p| e.project_id.is_none() || e.project_id == Some(p)))
            .cloned()
            .collect();
        (events, complete)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seq_is_monotonic_and_receivers_get_all_events() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        assert_eq!(bus.publish("a", Some(1), serde_json::json!({})), 1);
        assert_eq!(bus.publish("b", None, serde_json::json!({})), 2);
        let first = rx.try_recv().unwrap();
        let second = rx.try_recv().unwrap();
        assert_eq!((first.seq, first.kind.as_str()), (1, "a"));
        assert_eq!((second.seq, second.kind.as_str()), (2, "b"));
        assert_eq!(bus.latest_seq(), 2);
    }

    #[test]
    fn lagged_receiver_can_detect_gap() {
        let bus = EventBus::with_capacity(2);
        let mut rx = bus.subscribe();
        for i in 0..5 {
            bus.publish("k", None, serde_json::json!({"i": i}));
        }
        match rx.try_recv() {
            Err(broadcast::error::TryRecvError::Lagged(n)) => assert!(n >= 3),
            other => panic!("expected Lagged, got {other:?}"),
        }
    }

    #[test]
    fn replay_filters_by_project_and_reports_gaps() {
        let bus = EventBus::with_capacity(3);
        for i in 1..=3 {
            bus.publish("k", Some(1), serde_json::json!({"i": i}));
        }
        bus.publish("k", Some(2), serde_json::json!({"i": 4})); // 淘汰 seq 1
        bus.publish("k", None, serde_json::json!({"i": 5})); // 淘汰 seq 2
        // since=3：4,5 仍在缓冲中 → 完整；按方向 1 过滤只剩全局 5（他方向 4 排除）
        let (events, complete) = bus.replay_after(3, Some(1));
        assert!(complete);
        assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![5]);
        // since=0：seq 1、2 已淘汰 → 不完整，但现有事件仍返回供参考
        let (events, complete) = bus.replay_after(0, None);
        assert!(!complete);
        assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![3, 4, 5]);
        // since=最新 → 无事件、完整
        let (events, complete) = bus.replay_after(5, None);
        assert!(complete && events.is_empty());
        // 缓冲未满时从 0 起全部完整
        let bus = EventBus::with_capacity(10);
        bus.publish("k", None, serde_json::json!({}));
        assert!(bus.replay_after(0, None).1);
    }
}
