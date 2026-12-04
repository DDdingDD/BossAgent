//! 串行单槽任务队列（ARCH §8.2、ADR-019；入队时序见 ADR-023）：同一时刻最多一个登录 / 采集任务。
//!
//! 两步入队：`reserve` 先占位，再做 CDP 预检、插入 `tasks` 行、发事件，最后 `launch` 登记运行中的任务；
//! 占位到登记之间第二个请求会得到 409 `TASK_RUNNING`。槽位令牌 [`TaskSlot`] 由任务体持有到终态，
//! 任何提前失败都随它一起 Drop 释放——队列本身不持有浏览器锁（锁在任务体内，ARCH §8.3）。

use std::sync::{Arc, Mutex};

use serde::Serialize;
use tokio::sync::watch;

use crate::error::AppError;

/// 任务类型（`tasks.kind`，ARCH §10.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    Login,
    Collection,
}

impl TaskKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Collection => "collection",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "login" => Some(Self::Login),
            "collection" => Some(Self::Collection),
            _ => None,
        }
    }

    /// UI 文案用名称。
    pub fn label(self) -> &'static str {
        match self {
            Self::Login => "登录 BOSS 直聘",
            Self::Collection => "采集岗位",
        }
    }
}

/// 任务状态（`tasks.status`）：`queued → running → stopping? → done | stopped | failed`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    Running,
    Stopping,
    Stopped,
    Done,
    Failed,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "queued" => Some(Self::Queued),
            "running" => Some(Self::Running),
            "stopping" => Some(Self::Stopping),
            "stopped" => Some(Self::Stopped),
            "done" => Some(Self::Done),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }

    /// `stopped` / `done` / `failed`：不会再变化。
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Stopped | Self::Done | Self::Failed)
    }
}

/// 采集进度（登录任务全部为 0）；`collected / added` 沿用 sidecar 口径，`inserted / updated / rejected` 为入库结果。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Progress {
    pub keyword_index: u32,
    pub keyword_total: u32,
    pub city_index: u32,
    pub city_total: u32,
    pub collected: u32,
    pub added: u32,
    pub inserted: u32,
    pub updated: u32,
    pub rejected: u32,
    pub scrolls: u32,
}

/// 运行中任务的实时快照（完整字段见 REST `TaskView`，由 `tasks` 行 + 这里的进度合成）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskInfo {
    pub id: i64,
    pub kind: TaskKind,
    pub project_id: i64,
    pub status: TaskStatus,
    /// 入队时刻（ISO 8601）。
    pub started_at: String,
    pub progress: Progress,
}

#[derive(Debug)]
pub struct RunningTask {
    pub info: TaskInfo,
    /// 停止信号（`true` = 已请求停止），任务体通过 `launch` 返回的接收端观察。
    pub cancel: watch::Sender<bool>,
    pub stop_requested: bool,
}

impl RunningTask {
    pub fn new(info: TaskInfo) -> Self {
        Self {
            info,
            cancel: watch::channel(false).0,
            stop_requested: false,
        }
    }
}

/// 预占令牌：持有期间队列拒绝新任务；`launch` 后移入任务体，Drop 时释放槽位。
#[derive(Debug)]
pub struct TaskSlot {
    queue: TaskQueue,
}

impl Drop for TaskSlot {
    fn drop(&mut self) {
        let mut inner = self.queue.inner.lock().expect("task queue poisoned");
        inner.current = None;
        inner.reserved = false;
        // watch 保留最新空闲状态；wait_idle 先订阅再检查，关闭检查与等待之间的丢通知窗口。
        self.queue.idle.send_replace(true);
    }
}

#[derive(Debug, Clone)]
pub struct TaskQueue {
    inner: Arc<Mutex<Inner>>,
    /// true = 没有 reservation / 运行中任务；供应用退出等待，不用于任务排队。
    idle: watch::Sender<bool>,
}

impl Default for TaskQueue {
    fn default() -> Self {
        Self { inner: Arc::new(Mutex::new(Inner::default())), idle: watch::channel(true).0 }
    }
}

#[derive(Debug, Default)]
struct Inner {
    reserved: bool,
    current: Option<RunningTask>,
}

impl TaskQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// 占位；已有任务（含占位中）→ 409 `TASK_RUNNING{current}`。
    pub fn reserve(&self) -> Result<TaskSlot, AppError> {
        let mut inner = self.inner.lock().expect("task queue poisoned");
        if inner.reserved {
            return Err(AppError::task_running(inner.current.as_ref().map(|r| r.info.clone())));
        }
        inner.reserved = true;
        self.idle.send_replace(false);
        Ok(TaskSlot { queue: self.clone() })
    }

    /// 登记运行中的任务并返回停止信号接收端。`slot` 必须来自本队列且尚未 launch。
    pub fn launch(&self, slot: &TaskSlot, running: RunningTask) -> watch::Receiver<bool> {
        debug_assert!(Arc::ptr_eq(&slot.queue.inner, &self.inner));
        let mut inner = self.inner.lock().expect("task queue poisoned");
        debug_assert!(inner.reserved && inner.current.is_none());
        let rx = running.cancel.subscribe();
        inner.current = Some(running);
        rx
    }

    /// 当前任务快照（占位中尚未 launch → `None`）。
    pub fn current(&self) -> Option<TaskInfo> {
        self.inner.lock().expect("task queue poisoned").current.as_ref().map(|r| r.info.clone())
    }

    /// 等待槽位释放（含尚未 launch 的 reservation）。调用方负责超时；这不是排队启动机制。
    pub async fn wait_idle(&self) {
        let mut idle = self.idle.subscribe();
        loop {
            // 先订阅再读队列：即使释放发生在两次操作之间，watch 里也已保留 true。
            if !self.inner.lock().expect("task queue poisoned").reserved {
                return;
            }
            if idle.changed().await.is_err() {
                return;
            }
        }
    }

    pub fn is_active(&self, id: i64) -> bool {
        self.inner
            .lock()
            .expect("task queue poisoned")
            .current
            .as_ref()
            .is_some_and(|r| r.info.id == id && !r.info.status.is_terminal())
    }

    /// 更新状态（`running` / 终态）；任务已不在队列中 → `false`，调用方不必再发事件。
    pub fn set_status(&self, id: i64, status: TaskStatus) -> bool {
        match self.inner.lock().expect("task queue poisoned").current.as_mut() {
            Some(r) if r.info.id == id => {
                r.info.status = status;
                true
            }
            _ => false,
        }
    }

    /// 更新进度；任务已不在队列中 → `false`。
    pub fn set_progress(&self, id: i64, progress: Progress) -> bool {
        match self.inner.lock().expect("task queue poisoned").current.as_mut() {
            Some(r) if r.info.id == id => {
                r.info.progress = progress;
                true
            }
            _ => false,
        }
    }

    /// 请求停止：`Some(id)` 只在匹配当前任务时生效（否则 409 `TASK_RUNNING{current}`，提示正在运行的是别的任务）；
    /// 没有任务运行或已是终态 → `Ok(None)`，由调用方按 `tasks` 行决定幂等响应。
    pub fn cancel(&self, id: Option<i64>) -> Result<Option<TaskInfo>, AppError> {
        let mut inner = self.inner.lock().expect("task queue poisoned");
        let Some(current) = inner.current.as_mut() else { return Ok(None) };
        if id.is_some_and(|id| id != current.info.id) {
            return Err(AppError::task_running(Some(current.info.clone())));
        }
        if current.info.status.is_terminal() {
            return Ok(None);
        }
        current.stop_requested = true;
        current.info.status = TaskStatus::Stopping;
        // 无接收方时 send 是空操作；send_replace 保证稍后订阅的任务体也能看到
        current.cancel.send_replace(true);
        Ok(Some(current.info.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    fn info(id: i64, kind: TaskKind) -> TaskInfo {
        TaskInfo {
            id,
            kind,
            project_id: 3,
            status: TaskStatus::Running,
            started_at: "2026-12-03T00:00:00+08:00".to_owned(),
            progress: Progress::default(),
        }
    }

    #[test]
    fn reserve_rejects_second_and_slot_drop_frees() {
        let queue = TaskQueue::new();
        assert!(queue.current().is_none());
        let slot = queue.reserve().unwrap();
        // 占位中（尚未 launch）：第二个请求 409，current 为 null
        let err = queue.reserve().unwrap_err();
        assert_eq!(err.code, ErrorCode::TaskRunning);
        assert_eq!(err.details["current"], serde_json::json!(null));
        assert!(err.message.contains("正在启动"));
        drop(slot);
        assert!(queue.reserve().is_ok());
    }

    #[test]
    fn launch_cancel_progress_and_release() {
        let queue = TaskQueue::new();
        let slot = queue.reserve().unwrap();
        let mut rx = queue.launch(&slot, RunningTask::new(info(1, TaskKind::Collection)));
        assert_eq!(queue.current(), Some(info(1, TaskKind::Collection)));
        assert!(queue.is_active(1) && !queue.is_active(2));
        assert!(!*rx.borrow());

        // 指定别的任务 id → 409 并带当前任务
        let err = queue.cancel(Some(99)).unwrap_err();
        assert_eq!(err.code, ErrorCode::TaskRunning);
        assert_eq!(err.details["current"]["id"], serde_json::json!(1));
        assert!(err.message.contains("#1"));
        // 不指定 / 匹配 id → stopping，接收端看到 true；重复请求幂等
        assert_eq!(queue.cancel(None).unwrap().map(|i| i.status), Some(TaskStatus::Stopping));
        assert!(*rx.borrow_and_update());
        assert_eq!(queue.cancel(Some(1)).unwrap().map(|i| i.status), Some(TaskStatus::Stopping));
        assert_eq!(queue.current().map(|i| i.status), Some(TaskStatus::Stopping));

        // 进度只对当前任务生效
        let p = Progress { collected: 10, added: 4, ..Progress::default() };
        assert!(queue.set_progress(1, p));
        assert!(!queue.set_progress(2, p));
        assert_eq!(queue.current().unwrap().progress.collected, 10);
        assert!(!queue.set_status(2, TaskStatus::Done));

        // 终态后 cancel 视为无事可做；释放槽位后队列清空
        assert!(queue.set_status(1, TaskStatus::Done));
        assert!(!queue.is_active(1));
        assert_eq!(queue.cancel(None).unwrap(), None);
        drop(slot);
        assert!(queue.current().is_none());
        assert_eq!(queue.cancel(None).unwrap(), None);
        assert!(queue.reserve().is_ok());
    }

    #[tokio::test]
    async fn wait_idle_covers_reservation_and_release() {
        let queue = TaskQueue::new();
        queue.wait_idle().await;
        let slot = queue.reserve().unwrap();
        let waiting = tokio::spawn({ let queue = queue.clone(); async move { queue.wait_idle().await } });
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        drop(slot);
        tokio::time::timeout(std::time::Duration::from_secs(1), waiting).await.unwrap().unwrap();
        assert!(queue.reserve().is_ok());
    }

    #[test]
    fn kind_and_status_roundtrip() {
        for kind in [TaskKind::Login, TaskKind::Collection] {
            assert_eq!(TaskKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(TaskKind::parse("ocr"), None);
        assert_eq!(TaskKind::Login.label(), "登录 BOSS 直聘");
        for status in [
            TaskStatus::Queued,
            TaskStatus::Running,
            TaskStatus::Stopping,
            TaskStatus::Stopped,
            TaskStatus::Done,
            TaskStatus::Failed,
        ] {
            assert_eq!(TaskStatus::parse(status.as_str()), Some(status));
        }
        assert_eq!(TaskStatus::parse(""), None);
        assert!(!TaskStatus::Stopping.is_terminal());
        for terminal in [TaskStatus::Stopped, TaskStatus::Done, TaskStatus::Failed] {
            assert!(terminal.is_terminal());
        }
        assert_eq!(
            serde_json::to_value(info(1, TaskKind::Login)).unwrap()["kind"],
            serde_json::json!("login")
        );
    }
}
