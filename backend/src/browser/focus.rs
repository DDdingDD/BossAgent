//! 「在浏览器中查看」（PRD §3.9 交互细节；ARCH §9.2 `POST /api/browser/focus`）：把方向专属 Chrome 的标签带到前台，
//! 让用户盯着即将发生 / 刚发生的真实点击。只发浏览器级 CDP 命令（`Target.getTargets` / `Target.activateTarget`，
//! 没有可带的标签时 `Target.createTarget` 新开聊天页），不点击页面、不改动已有标签的内容。
//!
//! 与其它浏览器交互一样先非阻塞取锁（[`LockKind::Focus`]）：登录 / 采集 / 另一次切换占着浏览器 → 409 `BROWSER_BUSY`；
//! 没有已登记实例 → 409 `LOGIN_REQUIRED`；CDP 不可达 → 409 `LOGIN_REQUIRED{reason: browser_unreachable}`。
//! 唯一的例外是**同一方向的页面写**正持着浏览器：用户此刻最需要看到窗口，而这里不触碰任何页面，所以不互斥——
//! 但此时不新开标签，也不抢页面写的锁。
//! 只连 `ws://127.0.0.1:<port>/…`，不信任 `/json/version` 给出的其他地址；返回值与日志里只有 URL（截断），不含页面标题。

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::cdp;
use super::message::CHAT_URL;
use super::page::{self, no_browser_instance};
use crate::browser_lock::{LockKind, Owner};
use crate::error::{AppError, ErrorCode};
use crate::state::AppState;

/// 站点根：任一 BOSS 页面的标签都可以带到前台。
const SITE_URL: &str = "https://www.zhipin.com/";
/// 单次 CDP 调用（连接或一问一答）的期限。
const CALL_LIMIT: Duration = Duration::from_secs(2);
/// 进错误文案的 CDP 原因上限。
const REASON_MAX_CHARS: usize = 160;

/// 「在浏览器中查看」的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Focused {
    /// 原来没有可带的标签，新开了聊天页。
    pub created: bool,
    /// 带到前台的标签 URL（截断）。
    pub url: String,
}

/// 把 `project_id` 方向专属 Chrome 的聊天页标签带到前台。
pub async fn focus(state: &AppState, project_id: i64) -> Result<Focused, AppError> {
    let during_page_write = state.browser_lock.holder().is_some_and(|holder| is_page_write_of(&holder, project_id));
    let _guard = if during_page_write {
        None
    } else {
        Some(state.browser_lock.try_acquire(Owner::new(LockKind::Focus, project_id, None, None), &state.task_events)?)
    };
    let instance = state.browsers.for_project(project_id).into_iter().next().ok_or_else(no_browser_instance)?;
    let probe = cdp::probe_cdp(&state.http, instance.port).await;
    if !probe.reachable {
        return Err(AppError::new(
            ErrorCode::LoginRequired,
            format!("已登录的 Chrome 实例没有响应（端口 {}），请刷新登录态后重试", instance.port),
        )
        .with_details(json!({ "reason": "browser_unreachable" })));
    }
    // 只连本机登记端口上的调试端点，不信任探测结果里的其他地址
    let ws_url =
        probe.ws_url.filter(|url| url.starts_with(&format!("ws://127.0.0.1:{}/", instance.port))).ok_or_else(|| {
            AppError::internal(format!("已登记 Chrome 实例（端口 {}）的调试端点不是本机地址", instance.port))
        })?;
    let focused = bring_to_front(&ws_url, !during_page_write).await.inspect(|focused| {
        tracing::debug!(port = instance.port, created = focused.created, "browser window focused");
    })?;
    Ok(focused)
}

/// 同一方向的页面写正持着浏览器：此刻不互斥（用户最需要看到窗口；这里只做浏览器级调用，不触碰页面）。
/// 读到持有者与后续 CDP 调用之间不原子：即便页面写恰在此刻结束，并发的只可能是用户刚发起的登录 / 采集，
/// 它们要几百毫秒后才开始驱动浏览器，而切换窗口只在前一百毫秒内发生。
fn is_page_write_of(holder: &Owner, project_id: i64) -> bool {
    holder.kind == LockKind::PageWrite && holder.project_id == project_id
}

/// 选出要带到前台的标签：聊天页 → 任一 BOSS 页面；都没有 → `None`（调用方新开聊天页，不接管无关标签）。
/// 返回 `(targetId, url)`。
fn pick_target(infos: &[Value]) -> Option<(String, String)> {
    let pages: Vec<(String, String)> = infos
        .iter()
        .filter(|info| info.get("type").and_then(Value::as_str) == Some("page"))
        .filter_map(|info| {
            Some((
                info.get("targetId").and_then(Value::as_str)?.to_owned(),
                info.get("url").and_then(Value::as_str).unwrap_or_default().to_owned(),
            ))
        })
        .collect();
    let chat = pages.iter().find(|(_, url)| url.starts_with(CHAT_URL));
    let boss = || pages.iter().find(|(_, url)| url.starts_with(SITE_URL));
    chat.or_else(boss).cloned()
}

/// 连浏览器级 CDP 端点：`Target.getTargets` → 选标签 → `Target.activateTarget`（没有可带的标签 → 先
/// `Target.createTarget` 新开聊天页；`open_if_missing` 为假时只报没切到）。任何失败都只是「没切到窗口」，
/// 不影响页面里的任何状态。
async fn bring_to_front(ws_url: &str, open_if_missing: bool) -> Result<Focused, AppError> {
    let mut ws = match timeout(CALL_LIMIT, tokio_tungstenite::connect_async(ws_url)).await {
        Ok(Ok((ws, _))) => ws,
        Ok(Err(e)) => return Err(failed(e.to_string())),
        Err(_) => return Err(failed("连接调试端点超时".to_owned())),
    };
    let mut cdp = CdpCalls { ws: &mut ws, next_id: 1 };
    let targets = cdp.call("Target.getTargets", json!({})).await.map_err(failed)?;
    let infos = targets.get("targetInfos").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let (target_id, url, created) = match pick_target(infos) {
        Some((id, url)) => (id, url, false),
        None if !open_if_missing => return Err(failed("没有可带到前台的 BOSS 页面标签".to_owned())),
        None => {
            let created_target = cdp.call("Target.createTarget", json!({ "url": CHAT_URL })).await.map_err(failed)?;
            let id = created_target
                .get("targetId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "Target.createTarget 没有返回 targetId".to_owned())
                .map_err(failed)?;
            (id.to_owned(), CHAT_URL.to_owned(), true)
        }
    };
    cdp.call("Target.activateTarget", json!({ "targetId": target_id })).await.map_err(failed)?;
    Ok(Focused { created, url: page::short_url(&url) })
}

/// `PLATFORM_UNAVAILABLE`：实例在、调试端点也在，只是这次没把窗口带到前台（调用方可重试）。
fn failed(reason: String) -> AppError {
    let reason: String = reason.chars().take(REASON_MAX_CHARS).collect();
    AppError::new(ErrorCode::PlatformUnavailable, format!("未能切到浏览器窗口：{reason}"))
        .with_details(json!({ "reason": "focus_failed" }))
}

/// 浏览器级 CDP 连接上的逐个调用（每次 ≤ [`CALL_LIMIT`]；跳过事件消息，只认同一 `id` 的响应）。
struct CdpCalls<'a> {
    ws: &'a mut WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
}

impl CdpCalls<'_> {
    async fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        timeout(CALL_LIMIT, async {
            let text = json!({ "id": id, "method": method, "params": params }).to_string();
            self.ws.send(Message::Text(text.into())).await.map_err(|e| e.to_string())?;
            loop {
                match self.ws.next().await {
                    Some(Ok(Message::Text(text))) => {
                        let value: Value = serde_json::from_str(text.as_str()).map_err(|e| e.to_string())?;
                        // 事件（没有 id）与其它调用的响应一律跳过
                        if value.get("id").and_then(Value::as_u64) != Some(id) {
                            continue;
                        }
                        if let Some(error) = value.get("error") {
                            let message = error.get("message").and_then(Value::as_str).unwrap_or("未知错误");
                            return Err(format!("{method} 失败：{message}"));
                        }
                        return Ok(value.get("result").cloned().unwrap_or(Value::Null));
                    }
                    // 二进制帧与心跳不是响应
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => return Err(e.to_string()),
                    None => return Err("调试端点提前关闭了连接".to_owned()),
                }
            }
        })
        .await
        .map_err(|_| format!("{method} 超时"))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(id: &str, url: &str) -> Value {
        json!({ "targetId": id, "type": "page", "title": "页面标题", "url": url, "attached": false })
    }

    #[test]
    fn the_chat_tab_wins_then_any_boss_page_otherwise_nothing() {
        let infos = vec![
            page("devtools", "devtools://devtools/bundled/devtools_app.html"),
            page("job", "https://www.zhipin.com/web/geek/job_detail?encryptJobId=e1&lid=a1"),
            json!({ "targetId": "worker", "type": "service_worker", "url": "https://www.zhipin.com/sw.js" }),
            page("chat", "https://www.zhipin.com/web/geek/chat"),
        ];
        // 聊天页优先，且不看它排在第几个
        assert_eq!(pick_target(&infos), Some(("chat".to_owned(), "https://www.zhipin.com/web/geek/chat".to_owned())));
        // 没有聊天页：任一 BOSS 页面；非页面类型（service worker）不算
        assert_eq!(
            pick_target(&infos[..3]),
            Some(("job".to_owned(), "https://www.zhipin.com/web/geek/job_detail?encryptJobId=e1&lid=a1".to_owned()))
        );
        // 只有无关标签 / 空列表：不接管，由调用方新开聊天页
        assert_eq!(pick_target(&[infos[0].clone(), infos[2].clone()]), None);
        assert_eq!(pick_target(&[]), None);
        // 缺 targetId 的条目忽略
        assert_eq!(pick_target(&[json!({ "type": "page", "url": "https://www.zhipin.com/" })]), None);
    }

    #[test]
    fn only_a_page_write_of_the_same_project_lets_focus_in_without_the_lock() {
        let holder = |kind, project_id| Owner::new(kind, project_id, None, None);
        assert!(is_page_write_of(&holder(LockKind::PageWrite, 4), 4));
        // 他方向的页面写：照常取锁（被占即 409）
        assert!(!is_page_write_of(&holder(LockKind::PageWrite, 5), 4));
        // 其它用途一律互斥
        for kind in [
            LockKind::Login,
            LockKind::Collection,
            LockKind::PageWritePreview,
            LockKind::Focus,
            LockKind::ProjectDelete,
        ] {
            assert!(!is_page_write_of(&holder(kind, 4), 4));
        }
    }

    #[test]
    fn focus_failures_are_local_and_bounded() {
        let err = failed(format!("x{}", "y".repeat(400)));
        assert_eq!(err.code, ErrorCode::PlatformUnavailable);
        assert_eq!(err.details["reason"], "focus_failed");
        assert_eq!(err.message.chars().count(), "未能切到浏览器窗口：".chars().count() + REASON_MAX_CHARS);
    }
}
