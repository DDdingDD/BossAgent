//! 全局浏览器互斥锁（ARCH §4.4 规则 4、§8.3；ADR-007 / ADR-023）：登录、采集、页面写预览与执行、「在浏览器中查看」
//! **全部**使用非阻塞 `try_acquire`，忙即 409 `BROWSER_BUSY`，不存在等待式获取路径。
//!
//! 锁在任务启动请求路径上同步获取，得到的 [`LockGuard`] 随后移入任务体（队列结构不存锁）；守卫 drop 时释放、
//! 通知订阅方并向 `/ws/tasks` 广播 `browser_lock.released`。登录锁带租约（初始 10 min，任务体周期续租）——
//! 租约只用于诊断与 UI 提示，释放始终由守卫负责，不存在「租约到期自动释放」。

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::json;
use time::{Duration, OffsetDateTime};
use tokio::sync::broadcast;

use crate::error::AppError;
use crate::tasks::events::{TaskEventBus, KIND_BROWSER_LOCK};
use crate::util;

/// 锁的用途（ARCH §8.3「谁阻塞谁」表）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockKind {
    Login,
    Collection,
    PageWrite,
    PageWritePreview,
    /// 「在浏览器中查看」：把方向专属 Chrome 的标签带到前台（只切换窗口，不触碰页面）。
    Focus,
    /// 删除方向期间持有，防止任务/页面写在检查后又进入工作区。
    ProjectDelete,
}

impl LockKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Collection => "collection",
            Self::PageWrite => "page_write",
            Self::PageWritePreview => "page_write_preview",
            Self::Focus => "focus",
            Self::ProjectDelete => "project_delete",
        }
    }

    /// UI 文案：谁占着浏览器。
    pub fn label(self) -> &'static str {
        match self {
            Self::Login => "登录 BOSS 直聘",
            Self::Collection => "采集岗位",
            Self::PageWrite => "页面操作",
            Self::PageWritePreview => "页面操作预览",
            Self::Focus => "切到浏览器窗口",
            Self::ProjectDelete => "删除求职方向",
        }
    }
}

/// 持有者（`BROWSER_BUSY.details.holder` 的形状）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Owner {
    pub kind: LockKind,
    /// 登录 / 采集任务带任务 id；页面写与「在浏览器中查看」为 `None`。
    pub task_id: Option<i64>,
    pub project_id: i64,
    /// 获取时刻（ISO 8601）。
    pub acquired_at: String,
    /// 租约到期（仅登录任务；诊断用）。
    pub lease_expires_at: Option<String>,
}

impl Owner {
    /// `lease_secs = None` 表示不带租约（采集 / 页面写 / 切到浏览器窗口）。
    pub fn new(kind: LockKind, project_id: i64, task_id: Option<i64>, lease_secs: Option<i64>) -> Self {
        Self {
            kind,
            task_id,
            project_id,
            acquired_at: util::now_iso(),
            lease_expires_at: lease_secs.map(Self::deadline),
        }
    }

    /// 自现在起 `secs` 秒后的 ISO 8601 时刻。
    fn deadline(secs: i64) -> String {
        util::iso_at(OffsetDateTime::now_utc() + Duration::seconds(secs))
    }
}

/// 全局单例（以 `Arc` 共享，见 [`BrowserLock::new`]）：同一时刻最多一个持有者。
#[derive(Debug)]
pub struct BrowserLock {
    state: Mutex<Option<Owner>>,
    /// 释放通知（订阅方：等待锁空闲的 UI / 诊断；容量外的事件可丢，订阅方应以 `holder()` 为准）。
    released: broadcast::Sender<Owner>,
}

impl Default for BrowserLock {
    fn default() -> Self {
        let (released, _) = broadcast::channel(16);
        Self { state: Mutex::new(None), released }
    }
}

impl BrowserLock {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// 非阻塞获取：空闲 → 守卫；被占 → 409 `BROWSER_BUSY{holder}`，不等待、不排队。
    /// `events` 为全局任务事件总线，守卫释放时经它广播 `browser_lock.released`。
    pub fn try_acquire(self: &Arc<Self>, owner: Owner, events: &Arc<TaskEventBus>) -> Result<LockGuard, AppError> {
        let mut slot = self.state.lock().expect("browser lock poisoned");
        if let Some(holder) = slot.as_ref() {
            return Err(AppError::browser_busy(holder.clone()));
        }
        *slot = Some(owner.clone());
        drop(slot);
        Ok(LockGuard { lock: self.clone(), owner, events: events.clone() })
    }

    /// 当前持有者快照。
    pub fn holder(&self) -> Option<Owner> {
        self.state.lock().expect("browser lock poisoned").clone()
    }

    /// 订阅释放通知（收到的是刚释放的持有者）。
    pub fn subscribe(&self) -> broadcast::Receiver<Owner> {
        self.released.subscribe()
    }
}

/// RAII 守卫：随任务体生存，drop 时释放锁、通知订阅方并广播 `browser_lock.released`。
pub struct LockGuard {
    lock: Arc<BrowserLock>,
    owner: Owner,
    events: Arc<TaskEventBus>,
}

impl std::fmt::Debug for LockGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LockGuard").field("owner", &self.owner).finish()
    }
}

impl LockGuard {
    pub fn owner(&self) -> &Owner {
        &self.owner
    }

    /// 回填任务 id（ADR-023 时序：锁先于 `tasks` 行获取，行插入后才能知道 id），`BROWSER_BUSY.details.holder.task_id` 随之可读。
    pub fn set_task_id(&mut self, task_id: i64) {
        self.owner.task_id = Some(task_id);
        if let Some(slot) = self.lock.state.lock().expect("browser lock poisoned").as_mut() {
            slot.task_id = Some(task_id);
        }
    }

    /// 续租：把租约到期改为「现在 + `lease_secs` 秒」（登录任务体每 60 s 调用一次）。只影响诊断与提示。
    pub fn renew(&mut self, lease_secs: i64) {
        let until = Owner::deadline(lease_secs);
        self.owner.lease_expires_at = Some(until.clone());
        if let Some(slot) = self.lock.state.lock().expect("browser lock poisoned").as_mut() {
            slot.lease_expires_at = Some(until);
        }
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        *self.lock.state.lock().expect("browser lock poisoned") = None;
        let owner = &self.owner;
        let _ = self.lock.released.send(owner.clone());
        self.events.publish(
            KIND_BROWSER_LOCK,
            owner.task_id,
            Some(owner.project_id),
            None,
            json!({ "kind": owner.kind, "task_id": owner.task_id, "project_id": owner.project_id }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    fn events() -> Arc<TaskEventBus> {
        Arc::new(TaskEventBus::new())
    }

    fn login(task_id: i64) -> Owner {
        Owner::new(LockKind::Login, 3, Some(task_id), Some(600))
    }

    #[test]
    fn login_holder_blocks_others_with_busy_details() {
        let lock = BrowserLock::new();
        let bus = events();
        assert!(lock.holder().is_none());
        let guard = lock.try_acquire(login(7), &bus).unwrap();
        assert_eq!(lock.holder().as_ref().map(|h| h.task_id), Some(Some(7)));

        // 采集 / 另一个登录 / 页面写预览一律 409，details.holder 为持有者
        for kind in [
            LockKind::Collection,
            LockKind::Login,
            LockKind::PageWrite,
            LockKind::PageWritePreview,
            LockKind::Focus,
            LockKind::ProjectDelete,
        ] {
            let err = lock.try_acquire(Owner::new(kind, 4, Some(9), None), &bus).unwrap_err();
            assert_eq!(err.code, ErrorCode::BrowserBusy);
            assert_eq!(err.details["holder"]["kind"], json!("login"));
            assert_eq!(err.details["holder"]["task_id"], json!(7));
            assert_eq!(err.details["holder"]["project_id"], json!(3));
            assert!(err.details["holder"]["lease_expires_at"].is_string());
            assert!(err.message.contains("登录 BOSS 直聘") && err.message.contains("#7"), "{}", err.message);
        }
        // 持有者不受失败的获取影响
        assert_eq!(lock.holder(), Some(guard.owner().clone()));
    }

    #[test]
    fn guard_drop_releases_notifies_and_broadcasts() {
        let lock = BrowserLock::new();
        let bus = events();
        let mut released = lock.subscribe();
        let mut task_events = bus.subscribe();

        let guard = lock.try_acquire(login(7), &bus).unwrap();
        let owner = guard.owner().clone();
        assert!(bus.replay_after(0).0.is_empty(), "获取不发事件");
        drop(guard);
        assert!(lock.holder().is_none());
        // 广播的是原持有者快照（acquired_at / 租约与获取时一致）
        assert_eq!(released.try_recv().unwrap(), owner);

        let env = task_events.try_recv().unwrap();
        assert_eq!(env.kind, KIND_BROWSER_LOCK);
        assert_eq!((env.task_id, env.project_id, env.status.as_deref()), (Some(7), Some(3), None));
        assert_eq!(env.payload, json!({ "kind": "login", "task_id": 7, "project_id": 3 }));

        // 释放后其他类型可获取
        let other = lock.try_acquire(Owner::new(LockKind::Collection, 5, Some(8), None), &bus).unwrap();
        assert_eq!(lock.holder().as_ref().map(|h| h.kind), Some(LockKind::Collection));
        drop(other);
        assert!(lock.holder().is_none());
    }

    #[test]
    fn preview_releases_immediately_and_renew_extends_lease() {
        let lock = BrowserLock::new();
        let bus = events();
        // 页面写预览：获取后立即释放，不持锁
        drop(lock.try_acquire(Owner::new(LockKind::PageWritePreview, 3, None, None), &bus).unwrap());
        assert!(lock.holder().is_none());

        // 续租：到期时间被改写为新的未来时刻
        let mut guard = lock.try_acquire(
            Owner { lease_expires_at: Some("2000-01-01T00:00:00Z".to_owned()), ..login(7) },
            &bus,
        )
        .unwrap();
        assert_eq!(lock.holder().unwrap().lease_expires_at.as_deref(), Some("2000-01-01T00:00:00Z"));
        guard.renew(600);
        assert_ne!(guard.owner().lease_expires_at.as_deref(), Some("2000-01-01T00:00:00Z"));
        assert_eq!(lock.holder().unwrap().lease_expires_at, guard.owner().lease_expires_at);
        assert!(lock.holder().unwrap().lease_expires_at.as_deref().unwrap() > "2000-01-01T00:00:00Z");
    }

    #[test]
    fn kinds_serialize_snake_case_and_have_labels() {
        for kind in [LockKind::Login, LockKind::Collection, LockKind::PageWrite, LockKind::PageWritePreview, LockKind::Focus] {
            assert_eq!(serde_json::to_value(kind).unwrap(), json!(kind.as_str()));
            assert!(!kind.label().is_empty());
        }
        assert_eq!(serde_json::from_value::<LockKind>(json!("collection")).unwrap(), LockKind::Collection);
        assert!(serde_json::from_value::<LockKind>(json!("ocr")).is_err());
        // 无租约的持有者：lease_expires_at 为 null
        let owner = Owner::new(LockKind::Collection, 1, Some(2), None);
        assert!(owner.lease_expires_at.is_none());
        assert_eq!(serde_json::to_value(&owner).unwrap()["lease_expires_at"], json!(null));
    }
}
