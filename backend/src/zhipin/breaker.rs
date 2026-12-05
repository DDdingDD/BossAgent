//! 持久化熔断（ARCH §8.4 / §10.7 / §11.6、PRD F-10-10）：两个 scope——`send`（招呼 / 消息的主 scope）与 `page_write`
//! （换微信的主 scope；招呼 / 消息的页面通道另查它）。状态存 `settings`：`breaker.<scope>.{open,reason,tripped_at}`，
//! 全账号共享；重启不自动解除，只有用户在设置里手动解除（[`CircuitBreaker::reset`]，调用方写审计并发事件）。
//!
//! 内存镜像（[`Snapshot`]）供 health / `task.snapshot` / 预览检查无 I/O 读取；`trip` / `reset` 先落库再更新镜像。

use std::sync::{RwLock, PoisonError};

use rusqlite::Connection;

use crate::error::AppError;
use crate::storage::Db;
use crate::storage::repos::settings::SettingsRepo;

/// 熔断 scope。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Send,
    PageWrite,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Send => "send",
            Scope::PageWrite => "page_write",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Scope::Send => "发送（招呼 / 消息）",
            Scope::PageWrite => "页面写（换微信 / 页面通道）",
        }
    }

    pub fn all() -> [Scope; 2] {
        [Scope::Send, Scope::PageWrite]
    }

    pub fn parse(value: &str) -> Option<Scope> {
        Scope::all().into_iter().find(|s| s.as_str() == value)
    }

    fn keys(self) -> (String, String, String) {
        (format!("breaker.{}.open", self.as_str()), format!("breaker.{}.reason", self.as_str()), format!("breaker.{}.tripped_at", self.as_str()))
    }
}

/// 一个 scope 的熔断状态。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BreakerState {
    pub open: bool,
    pub reason: Option<String>,
    pub tripped_at: Option<String>,
}

impl BreakerState {
    pub fn closed() -> Self {
        Self { open: false, reason: None, tripped_at: None }
    }
}

/// 两个 scope 的镜像。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    pub send: BreakerState,
    pub page_write: BreakerState,
}

impl Snapshot {
    pub fn get(&self, scope: Scope) -> &BreakerState {
        match scope {
            Scope::Send => &self.send,
            Scope::PageWrite => &self.page_write,
        }
    }
}

/// `trip` 的结果：`newly_opened = false` 表示此前已经打开（原因与时间保留首次的）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TripOutcome {
    pub newly_opened: bool,
    pub state: BreakerState,
}

#[derive(Debug)]
pub struct CircuitBreaker {
    states: RwLock<Snapshot>,
}

impl Default for CircuitBreaker {
    fn default() -> Self {
        Self::new()
    }
}

impl CircuitBreaker {
    /// 全部关闭（测试与未加载前的默认值）。
    pub fn new() -> Self {
        Self::with_snapshot(Snapshot { send: BreakerState::closed(), page_write: BreakerState::closed() })
    }

    pub fn with_snapshot(snapshot: Snapshot) -> Self {
        Self { states: RwLock::new(snapshot) }
    }

    /// 从 `settings` 读回上次的状态；键缺失或不可解析按关闭处理。
    pub async fn load(db: &Db) -> Result<Self, AppError> {
        let snapshot = db
            .with_conn(|c| {
                let mut send = read_state(c, Scope::Send)?;
                let mut page_write = read_state(c, Scope::PageWrite)?;
                if send.open && send.reason.is_none() {
                    send.reason = Some("上次会话触发（原因未记录）".to_owned());
                }
                if page_write.open && page_write.reason.is_none() {
                    page_write.reason = Some("上次会话触发（原因未记录）".to_owned());
                }
                Ok(Snapshot { send, page_write })
            })
            .await?;
        Ok(Self::with_snapshot(snapshot))
    }

    pub fn is_open(&self, scope: Scope) -> bool {
        self.snapshot().get(scope).open
    }

    pub fn snapshot(&self) -> Snapshot {
        self.states.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// 触发：先持久化再更新镜像；幂等。
    pub async fn trip(&self, db: &Db, scope: Scope, reason: &str, tripped_at: &str) -> Result<TripOutcome, AppError> {
        let reason = reason.to_owned();
        let tripped_at = tripped_at.to_owned();
        let state = db
            .with_conn(move |c| {
                if read_state(c, scope)?.open {
                    return Ok(None);
                }
                let (open_key, reason_key, tripped_key) = scope.keys();
                SettingsRepo::set(c, &open_key, "true", &tripped_at)?;
                SettingsRepo::set(c, &reason_key, &reason, &tripped_at)?;
                SettingsRepo::set(c, &tripped_key, &tripped_at, &tripped_at)?;
                Ok::<_, rusqlite::Error>(Some(BreakerState { open: true, reason: Some(reason), tripped_at: Some(tripped_at) }))
            })
            .await?;
        match state {
            Some(new_state) => {
                self.write(scope, new_state.clone());
                Ok(TripOutcome { newly_opened: true, state: new_state })
            }
            None => Ok(TripOutcome { newly_opened: false, state: self.snapshot().get(scope).clone() }),
        }
    }

    /// 用户手动解除：持久化为关闭（原因 / 时间删除）并更新镜像；返回此前是否处于打开状态。
    pub async fn reset(&self, db: &Db, scope: Scope, ts: &str) -> Result<bool, AppError> {
        let ts = ts.to_owned();
        let was_open = db
            .with_conn(move |c| {
                let was_open = read_state(c, scope)?.open;
                let (open_key, reason_key, tripped_key) = scope.keys();
                SettingsRepo::set(c, &open_key, "false", &ts)?;
                SettingsRepo::delete(c, &reason_key)?;
                SettingsRepo::delete(c, &tripped_key)?;
                Ok(was_open)
            })
            .await?;
        self.write(scope, BreakerState::closed());
        Ok(was_open)
    }

    fn write(&self, scope: Scope, state: BreakerState) {
        let mut states = self.states.write().unwrap_or_else(PoisonError::into_inner);
        match scope {
            Scope::Send => states.send = state,
            Scope::PageWrite => states.page_write = state,
        }
    }
}

fn read_state(conn: &Connection, scope: Scope) -> rusqlite::Result<BreakerState> {
    let (open_key, reason_key, tripped_key) = scope.keys();
    let open = SettingsRepo::get(conn, &open_key)?.as_deref() == Some("true");
    let reason = SettingsRepo::get(conn, &reason_key)?.filter(|r| !r.trim().is_empty());
    let tripped_at = SettingsRepo::get(conn, &tripped_key)?;
    Ok(BreakerState { open, reason: if open { reason } else { None }, tripped_at: if open { tripped_at } else { None } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_round_trips() {
        for scope in Scope::all() {
            assert_eq!(Scope::parse(scope.as_str()), Some(scope));
            assert_eq!(scope.keys(), (format!("breaker.{}.open", scope.as_str()), format!("breaker.{}.reason", scope.as_str()), format!("breaker.{}.tripped_at", scope.as_str())));
        }
        assert_eq!(Scope::parse("other"), None);
        assert_eq!(Scope::Send.as_str(), "send");
        assert_eq!(Scope::PageWrite.as_str(), "page_write");
    }

    #[tokio::test]
    async fn trip_persists_and_reset_requires_explicit_call() {
        let db = crate::storage::Db::open_in_memory().unwrap();
        let breaker = CircuitBreaker::load(&db).await.unwrap();
        assert!(!breaker.is_open(Scope::Send) && !breaker.is_open(Scope::PageWrite));

        let outcome = breaker.trip(&db, Scope::PageWrite, "落在安全验证页", "2026-12-06T10:00:00+08:00").await.unwrap();
        assert!(outcome.newly_opened);
        assert_eq!(outcome.state, BreakerState { open: true, reason: Some("落在安全验证页".to_owned()), tripped_at: Some("2026-12-06T10:00:00+08:00".to_owned()) });
        // 幂等：再次触发保留首次原因与时间
        let again = breaker.trip(&db, Scope::PageWrite, "另一个原因", "2026-12-06T11:00:00+08:00").await.unwrap();
        assert!(!again.newly_opened);
        assert_eq!(again.state.tripped_at.as_deref(), Some("2026-12-06T10:00:00+08:00"));
        assert!(breaker.is_open(Scope::PageWrite));
        assert!(!breaker.is_open(Scope::Send), "只影响该 scope");

        // 「重启」：重新读库仍然打开
        let reloaded = CircuitBreaker::load(&db).await.unwrap();
        assert_eq!(reloaded.snapshot(), breaker.snapshot());
        assert!(reloaded.is_open(Scope::PageWrite));

        // 用户解除：库与镜像都关闭；再次解除返回 false
        assert!(breaker.reset(&db, Scope::PageWrite, "t").await.unwrap());
        assert!(!breaker.is_open(Scope::PageWrite));
        assert!(!breaker.reset(&db, Scope::PageWrite, "t").await.unwrap());
        assert_eq!(CircuitBreaker::load(&db).await.unwrap().snapshot(), Snapshot { send: BreakerState::closed(), page_write: BreakerState::closed() });
    }

    #[test]
    fn unreadable_values_count_as_closed_and_open_without_reason_gets_a_placeholder() {
        let db = crate::storage::Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            SettingsRepo::set(c, "breaker.send.open", "true", "t")?;
            SettingsRepo::set(c, "breaker.page_write.open", "yes", "t")?;
            SettingsRepo::set(c, "breaker.page_write.reason", "stale", "t")?;
            Ok(())
        })
        .unwrap();
        let snapshot = db.with_conn_blocking(|c| Ok(Snapshot { send: read_state(c, Scope::Send)?, page_write: read_state(c, Scope::PageWrite)? })).unwrap();
        assert!(snapshot.send.open);
        assert_eq!(snapshot.send.reason, None);
        assert!(!snapshot.page_write.open && snapshot.page_write.reason.is_none(), "非 true 即关闭，残留原因不外露");
    }
}
