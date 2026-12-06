//! 确认票据（ARCH §8.5、ADR-008）：内存态 `ConfirmationStore`，两阶段确认的状态机。
//!
//! `pending → approved → consumed`、`pending → rejected`；同一 `(action, project_id, job_id)`
//! 新建 `pending` 时原子把旧的 `pending / approved` 置 `rejected(superseded)`。
//! 只有 UI（运行时令牌）能 approve / reject；MCP 重放只能消费 `approved` 票据且一次性。
//! 本模块只做同步状态迁移并返回结果，审计与事件由调用方经 [`super::announce`] 异步完成。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Value};
use time::OffsetDateTime;
use uuid::Uuid;

use super::context::McpScope;
use crate::error::{AppError, ErrorCode};
use crate::util::{fingerprint, iso_at};

pub const TTL: Duration = Duration::from_secs(600);
pub const CLEANUP_INTERVAL: Duration = Duration::from_secs(60);
pub const REASON_SUPERSEDED: &str = "superseded";
pub const REASON_USER: &str = "user_rejected";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketOrigin {
    Ui,
    Agent,
}

impl TicketOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            TicketOrigin::Ui => "ui",
            TicketOrigin::Agent => "agent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketStatus {
    Pending,
    Approved,
    Rejected,
    Consumed,
}

impl TicketStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TicketStatus::Pending => "pending",
            TicketStatus::Approved => "approved",
            TicketStatus::Rejected => "rejected",
            TicketStatus::Consumed => "consumed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Ticket {
    pub id: Uuid,
    pub action: String,
    pub project_id: i64,
    pub job_id: Option<i64>,
    /// 发起预览的入口；消费时与执行入口必须一致。
    pub origin: TicketOrigin,
    pub status: TicketStatus,
    /// `SHA-256(canonical_json({action, project_id, params}))`。
    pub fingerprint: String,
    pub reject_reason: Option<String>,
    pub expires_at: OffsetDateTime,
    pub text_sha256: Option<String>,
    /// 跨模块预览契约：`{action, title, target, params, impact, warnings}`。
    pub preview: Value,
}

impl Ticket {
    pub fn is_expired(&self, now: OffsetDateTime) -> bool {
        now >= self.expires_at
    }

    pub fn expires_at_iso(&self) -> String {
        iso_at(self.expires_at)
    }

    pub fn expires_in_seconds(&self, now: OffsetDateTime) -> i64 {
        (self.expires_at - now).whole_seconds().max(0)
    }

    /// 供事件与 REST 视图使用的快照。
    pub fn to_value(&self) -> Value {
        json!({
            "id": self.id,
            "action": self.action,
            "project_id": self.project_id,
            "job_id": self.job_id,
            "origin": self.origin.as_str(),
            "status": self.status.as_str(),
            "fingerprint": self.fingerprint,
            "reject_reason": self.reject_reason,
            "expires_at": self.expires_at_iso(),
            "preview": self.preview,
        })
    }
}

pub struct Issued {
    pub ticket: Ticket,
    /// 被新票据取代（`rejected(superseded)`）的旧票据快照。
    pub superseded: Vec<Ticket>,
}

#[derive(Default)]
pub struct ConfirmationStore {
    tickets: Mutex<HashMap<Uuid, Ticket>>,
}

impl ConfirmationStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn fingerprint_of(action: &str, project_id: i64, params: &Value) -> String {
        fingerprint(&json!({ "action": action, "project_id": project_id, "params": params }))
    }

    /// 创建 `pending` 票据；通用 MCP 写默认来自 Agent。
    #[allow(clippy::too_many_arguments)]
    pub fn issue(
        &self,
        action: &str,
        project_id: i64,
        job_id: Option<i64>,
        params: &Value,
        preview: Value,
        text: Option<&str>,
    ) -> Issued {
        self.issue_with_origin(action, project_id, job_id, params, preview, text, TicketOrigin::Agent)
    }

    /// 创建带入口来源的 `pending` 票据；同键旧 `pending / approved` 票据在同一临界区内被取代。
    #[allow(clippy::too_many_arguments)]
    pub fn issue_with_origin(
        &self,
        action: &str,
        project_id: i64,
        job_id: Option<i64>,
        params: &Value,
        preview: Value,
        text: Option<&str>,
        origin: TicketOrigin,
    ) -> Issued {
        let now = OffsetDateTime::now_utc();
        let ticket = Ticket {
            id: Uuid::new_v4(),
            action: action.to_owned(),
            project_id,
            job_id,
            origin,
            status: TicketStatus::Pending,
            fingerprint: Self::fingerprint_of(action, project_id, params),
            reject_reason: None,
            expires_at: now + TTL,
            text_sha256: text.map(|t| crate::util::sha256_hex(t.as_bytes())),
            preview,
        };
        let mut tickets = self.tickets.lock().expect("confirmation store poisoned");
        let mut superseded = Vec::new();
        for (_, old) in tickets.iter_mut() {
            let same_key = old.action == action && old.project_id == project_id && old.job_id == job_id;
            if same_key && !old.is_expired(now) && matches!(old.status, TicketStatus::Pending | TicketStatus::Approved) {
                old.status = TicketStatus::Rejected;
                old.reject_reason = Some(REASON_SUPERSEDED.to_owned());
                superseded.push(old.clone());
            }
        }
        tickets.insert(ticket.id, ticket.clone());
        Issued { ticket, superseded }
    }

    pub fn get(&self, id: Uuid) -> Option<Ticket> {
        self.tickets
            .lock()
            .expect("confirmation store poisoned")
            .get(&id)
            .cloned()
    }

    /// UI 批准：`pending → approved`；已 `approved` 幂等返回；其余状态 → 410。
    pub fn approve(&self, id: Uuid) -> Result<Ticket, AppError> {
        let now = OffsetDateTime::now_utc();
        let mut tickets = self.tickets.lock().expect("confirmation store poisoned");
        let Some(t) = tickets.get_mut(&id) else {
            return Err(unknown_ticket());
        };
        match t.status {
            TicketStatus::Pending if !t.is_expired(now) => {
                t.status = TicketStatus::Approved;
                Ok(t.clone())
            }
            TicketStatus::Approved if !t.is_expired(now) => Ok(t.clone()),
            TicketStatus::Pending | TicketStatus::Approved => Err(gone("确认票据已过期，请重新发起")),
            TicketStatus::Rejected => Err(gone("确认票据已被拒绝，请重新发起")),
            TicketStatus::Consumed => Err(gone("确认票据已使用，请重新发起")),
        }
    }

    /// UI 拒绝：`pending / approved → rejected`；已 `rejected` 幂等返回；`consumed` → 410。
    /// 过期票据同样允许拒绝（UI 仍可关闭卡片）。
    pub fn reject(&self, id: Uuid, reason: Option<&str>) -> Result<Ticket, AppError> {
        let mut tickets = self.tickets.lock().expect("confirmation store poisoned");
        let Some(t) = tickets.get_mut(&id) else {
            return Err(unknown_ticket());
        };
        match t.status {
            TicketStatus::Pending | TicketStatus::Approved => {
                t.status = TicketStatus::Rejected;
                t.reject_reason = Some(match reason {
                    Some(r) if !r.trim().is_empty() => r.trim().to_owned(),
                    _ => REASON_USER.to_owned(),
                });
                Ok(t.clone())
            }
            TicketStatus::Rejected => Ok(t.clone()),
            TicketStatus::Consumed => Err(gone("确认票据已使用，无法拒绝")),
        }
    }

    /// MCP 重放：校验方向（票据 / 令牌 / 参数三者一致）、动作、指纹与状态，成功则一次性 `consumed`。
    pub fn consume(
        &self,
        id: Uuid,
        scope: &McpScope,
        action: &str,
        project_id: i64,
        job_id: Option<i64>,
        params: &Value,
    ) -> Result<Ticket, AppError> {
        let now = OffsetDateTime::now_utc();
        let mut tickets = self.tickets.lock().expect("confirmation store poisoned");
        let t = tickets
            .get_mut(&id)
            .ok_or_else(|| gone("确认票据不存在或已随重启丢失，请重新发起"))?;
        if t.origin != TicketOrigin::Agent {
            return Err(origin_mismatch());
        }
        if t.project_id != project_id || scope.project_id != Some(project_id) {
            return Err(AppError::confirmation(
                ErrorCode::ConfirmationMismatch,
                "确认票据不属于当前方向",
            ));
        }
        Self::consume_locked(t, now, action, project_id, job_id, params)
    }

    /// UI 发起的平台写（REST execute，ADR-015）：运行时令牌层之下没有 `McpScope`，只校验票据方向、动作、指纹与状态。
    pub fn consume_ui(&self, id: Uuid, action: &str, project_id: i64, job_id: Option<i64>, params: &Value) -> Result<Ticket, AppError> {
        let now = OffsetDateTime::now_utc();
        let mut tickets = self.tickets.lock().expect("confirmation store poisoned");
        let t = tickets
            .get_mut(&id)
            .ok_or_else(|| gone("确认票据不存在或已随重启丢失，请重新发起"))?;
        if t.origin != TicketOrigin::Ui {
            return Err(origin_mismatch());
        }
        if t.project_id != project_id {
            return Err(AppError::confirmation(
                ErrorCode::ConfirmationMismatch,
                "确认票据不属于当前方向",
            ));
        }
        Self::consume_locked(t, now, action, project_id, job_id, params)
    }

    /// 动作 / 指纹 / 过期 / 状态校验与一次性消费（调用方已持锁并校验过方向归属）。
    fn consume_locked(t: &mut Ticket, now: OffsetDateTime, action: &str, project_id: i64, job_id: Option<i64>, params: &Value) -> Result<Ticket, AppError> {
        if t.action != action || t.job_id != job_id {
            return Err(AppError::confirmation(
                ErrorCode::ConfirmationMismatch,
                "确认票据与操作不匹配，请重新预览",
            ));
        }
        if t.fingerprint != Self::fingerprint_of(action, project_id, params) {
            return Err(AppError::confirmation(
                ErrorCode::ConfirmationMismatch,
                "确认票据与参数不匹配，请重新预览",
            )
            .with_details(json!({ "reason": "params_changed" })));
        }
        // 过期优先于状态：pending / approved 过期后一律 410，不得再批准或执行
        if t.is_expired(now) && matches!(t.status, TicketStatus::Pending | TicketStatus::Approved) {
            return Err(gone("确认票据已过期，请重新发起"));
        }
        match t.status {
            TicketStatus::Approved => {
                t.status = TicketStatus::Consumed;
                Ok(t.clone())
            }
            TicketStatus::Pending => Err(AppError::confirmation(
                ErrorCode::ConfirmationNotApproved,
                "操作尚未获得用户批准，请等待 UI 批准后重放",
            )),
            TicketStatus::Rejected => {
                let reason = t.reject_reason.clone().unwrap_or_default();
                Err(gone("确认票据已被拒绝，请重新发起").with_details(json!({ "reason": reason })))
            }
            TicketStatus::Consumed => Err(gone("确认票据已使用，请重新发起")),
        }
    }

    /// 移除并返回已过期且仍为 `pending / approved` 的票据（供清理任务审计）。
    pub fn expire_due(&self) -> Vec<Ticket> {
        let now = OffsetDateTime::now_utc();
        let mut tickets = self.tickets.lock().expect("confirmation store poisoned");
        let due: Vec<Uuid> = tickets
            .iter()
            .filter(|(_, t)| t.is_expired(now) && matches!(t.status, TicketStatus::Pending | TicketStatus::Approved))
            .map(|(id, _)| *id)
            .collect();
        due.iter()
            .filter_map(|id| tickets.remove(id))
            .collect()
    }

    /// 仍可操作的票据（UI 重连补偿）。
    pub fn list_open(&self, project_id: Option<i64>) -> Vec<Ticket> {
        let now = OffsetDateTime::now_utc();
        let mut items: Vec<Ticket> = self
            .tickets
            .lock()
            .expect("confirmation store poisoned")
            .values()
            .filter(|t| !t.is_expired(now) && matches!(t.status, TicketStatus::Pending | TicketStatus::Approved))
            .filter(|t| project_id.is_none_or(|p| t.project_id == p))
            .cloned()
            .collect();
        items.sort_by(|a, b| a.expires_at.cmp(&b.expires_at));
        items
    }

    pub fn len(&self) -> usize {
        self.tickets.lock().expect("confirmation store poisoned").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn origin_mismatch() -> AppError {
    AppError::confirmation(ErrorCode::ConfirmationMismatch, "确认票据来源与执行入口不匹配，请从原入口重新预览")
        .with_details(json!({ "reason": "origin_mismatch" }))
}

fn gone(message: &str) -> AppError {
    AppError::confirmation(ErrorCode::ConfirmationGone, message)
}

fn unknown_ticket() -> AppError {
    gone("确认票据不存在或已随重启丢失，请重新发起")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(name: &str) -> Value {
        json!({ "name": name })
    }

    #[test]
    fn happy_path_issue_approve_consume() {
        let store = ConfirmationStore::new();
        let issued = store.issue("create_project", 1, None, &params("a"), json!({}), None);
        assert!(issued.superseded.is_empty());
        let id = issued.ticket.id;

        // 未知 / 未批准 → 410 / 409
        assert_eq!(store.consume(Uuid::new_v4(), &McpScope::pi(1), "create_project", 1, None, &params("a")).unwrap_err().code, ErrorCode::ConfirmationGone);
        assert_eq!(store.consume(id, &McpScope::pi(1), "create_project", 1, None, &params("a")).unwrap_err().code, ErrorCode::ConfirmationNotApproved);

        store.approve(id).unwrap();
        assert_eq!(store.get(id).unwrap().status, TicketStatus::Approved);
        // 幂等批准
        store.approve(id).unwrap();

        // 跨方向 / 参数不符 / 动作不符
        assert_eq!(store.consume(id, &McpScope::pi(2), "create_project", 1, None, &params("a")).unwrap_err().code, ErrorCode::ConfirmationMismatch);
        assert_eq!(store.consume(id, &McpScope::pi(1), "create_project", 1, None, &params("b")).unwrap_err().code, ErrorCode::ConfirmationMismatch);
        assert_eq!(store.consume(id, &McpScope::pi(1), "delete_project", 1, None, &params("a")).unwrap_err().code, ErrorCode::ConfirmationMismatch);
        assert_eq!(store.get(id).unwrap().status, TicketStatus::Approved);

        // 一次性消费
        let t = store.consume(id, &McpScope::pi(1), "create_project", 1, None, &params("a")).unwrap();
        assert_eq!(t.status, TicketStatus::Consumed);
        assert_eq!(store.consume(id, &McpScope::pi(1), "create_project", 1, None, &params("a")).unwrap_err().code, ErrorCode::ConfirmationGone);
        // 已消费后不能再批准
        assert_eq!(store.approve(id).unwrap_err().code, ErrorCode::ConfirmationGone);
    }

    #[test]
    fn reject_blocks_and_supersede_invalidates_old_ticket() {
        let store = ConfirmationStore::new();
        let first = store.issue("create_project", 1, None, &params("a"), json!({}), None).ticket;
        store.approve(first.id).unwrap();

        // 同键新票据 → 旧 approved 票据 rejected(superseded)
        let second = store.issue("create_project", 1, None, &params("a"), json!({}), None);
        assert_eq!(second.superseded.len(), 1);
        let old = store.get(first.id).unwrap();
        assert_eq!(old.status, TicketStatus::Rejected);
        assert_eq!(old.reject_reason.as_deref(), Some(REASON_SUPERSEDED));
        let err = store.consume(first.id, &McpScope::pi(1), "create_project", 1, None, &params("a")).unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfirmationGone);
        assert_eq!(err.details["reason"], REASON_SUPERSEDED);

        // 不同 job_id 不算同键
        let other = store.issue("create_project", 1, Some(5), &params("a"), json!({}), None);
        assert!(other.superseded.is_empty());

        // 用户拒绝 → 重放 410 且带原因
        let rejected = store.reject(second.ticket.id, Some("  不想要  ")).unwrap();
        assert_eq!(rejected.reject_reason.as_deref(), Some("不想要"));
        assert_eq!(store.consume(second.ticket.id, &McpScope::pi(1), "create_project", 1, None, &params("a")).unwrap_err().code, ErrorCode::ConfirmationGone);
        assert_eq!(store.reject(second.ticket.id, None).unwrap().reject_reason.as_deref(), Some("不想要"));

        // 默认拒绝原因
        let third = store.issue("create_project", 1, None, &params("a"), json!({}), None).ticket;
        assert_eq!(store.reject(third.id, None).unwrap().reject_reason.as_deref(), Some(REASON_USER));
        assert_eq!(store.approve(third.id).unwrap_err().code, ErrorCode::ConfirmationGone);

        // 只剩不同 job_id 的那张仍 pending；按方向过滤生效
        let open = store.list_open(Some(1));
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].id, other.ticket.id);
        assert!(store.list_open(Some(2)).is_empty());
        assert_eq!(store.len(), 4);
    }

    #[test]
    fn expired_tickets_are_swept() {
        let store = ConfirmationStore::new();
        let mut t = store.issue("create_project", 1, None, &params("a"), json!({}), None).ticket;
        t.expires_at = OffsetDateTime::now_utc() - Duration::from_secs(1);
        store.tickets.lock().unwrap().insert(t.id, t.clone());
        assert_eq!(store.consume(t.id, &McpScope::pi(1), "create_project", 1, None, &params("a")).unwrap_err().code, ErrorCode::ConfirmationGone);
        let swept = store.expire_due();
        assert_eq!(swept.len(), 1);
        assert!(store.is_empty());
        assert!(t.expires_in_seconds(OffsetDateTime::now_utc()) <= 0);
        assert!(!t.expires_at_iso().is_empty());
    }

    #[test]
    fn ticket_origin_is_public_and_cross_origin_consumption_never_consumes() {
        let store = ConfirmationStore::new();
        let ui = store
            .issue_with_origin("send_greeting", 1, Some(7), &json!({ "job_id": 7 }), json!({}), None, TicketOrigin::Ui)
            .ticket;
        assert_eq!((ui.origin, ui.to_value()["origin"].as_str()), (TicketOrigin::Ui, Some("ui")));
        store.approve(ui.id).unwrap();
        let err = store.consume(ui.id, &McpScope::pi(1), "send_greeting", 1, Some(7), &json!({ "job_id": 7 })).unwrap_err();
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::ConfirmationMismatch, Some("origin_mismatch")));
        assert_eq!(store.get(ui.id).unwrap().status, TicketStatus::Approved);
        assert_eq!(store.consume_ui(ui.id, "send_greeting", 1, Some(7), &json!({ "job_id": 7 })).unwrap().origin, TicketOrigin::Ui);

        let agent = store.issue("send_message", 1, Some(7), &json!({ "job_id": 7, "text": "hi" }), json!({}), Some("hi")).ticket;
        assert_eq!((agent.origin, agent.to_value()["origin"].as_str()), (TicketOrigin::Agent, Some("agent")));
        store.approve(agent.id).unwrap();
        let err = store.consume_ui(agent.id, "send_message", 1, Some(7), &json!({ "job_id": 7, "text": "hi" })).unwrap_err();
        assert_eq!((err.code, err.details["reason"].as_str()), (ErrorCode::ConfirmationMismatch, Some("origin_mismatch")));
        assert_eq!(store.get(agent.id).unwrap().status, TicketStatus::Approved);
        assert_eq!(store.consume(agent.id, &McpScope::pi(1), "send_message", 1, Some(7), &json!({ "job_id": 7, "text": "hi" })).unwrap().origin, TicketOrigin::Agent);
    }

    #[test]
    fn ui_consume_checks_scope_action_params_and_consumes_once() {
        let store = ConfirmationStore::new();
        let ticket = store
            .issue_with_origin(
                "send_message",
                1,
                Some(7),
                &json!({ "job_id": 7, "text": "hi" }),
                json!({}),
                Some("hi"),
                TicketOrigin::Ui,
            )
            .ticket;
        assert_eq!(store.consume_ui(ticket.id, "send_message", 1, Some(7), &json!({ "job_id": 7, "text": "hi" })).unwrap_err().code, ErrorCode::ConfirmationNotApproved);
        store.approve(ticket.id).unwrap();
        // 方向 / 岗位 / 参数不符都不消费
        for (project, job, params) in [
            (2, Some(7), json!({ "job_id": 7, "text": "hi" })),
            (1, Some(8), json!({ "job_id": 7, "text": "hi" })),
            (1, Some(7), json!({ "job_id": 7, "text": "changed" })),
        ] {
            assert_eq!(store.consume_ui(ticket.id, "send_message", project, job, &params).unwrap_err().code, ErrorCode::ConfirmationMismatch);
        }
        assert_eq!(store.consume_ui(ticket.id, "send_greeting", 1, Some(7), &json!({ "job_id": 7, "text": "hi" })).unwrap_err().code, ErrorCode::ConfirmationMismatch);
        assert_eq!(store.get(ticket.id).unwrap().status, TicketStatus::Approved);
        let consumed = store.consume_ui(ticket.id, "send_message", 1, Some(7), &json!({ "job_id": 7, "text": "hi" })).unwrap();
        assert_eq!((consumed.status, consumed.text_sha256.as_deref()), (TicketStatus::Consumed, Some(crate::util::sha256_hex(b"hi").as_str())));
        assert_eq!(store.consume_ui(ticket.id, "send_message", 1, Some(7), &json!({ "job_id": 7, "text": "hi" })).unwrap_err().code, ErrorCode::ConfirmationGone);
    }
}
