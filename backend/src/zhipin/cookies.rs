//! 方向级 Cookie 桶（ARCH §11.5、ADR-016）：`project_id → CookieBucket` 仅存 Rust 进程内存。
//!
//! 不变量：Cookie **值**不写 DB / 文件 / 日志 / 审计 / 任何响应——[`CookieBucket`] 与 [`CookieJar`] 的 `Debug` 只打印
//! cookie **名**与元数据，类型不实现 `Serialize`；按方向取值，**禁止跨方向回退**；持久化只有非敏感的到期时间
//! `login.cookie_expires_at.<project_id>`（[`cookie_expires_key`]）。

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

use serde::Serialize;
use time::{format_description::well_known::{Iso8601, Rfc3339}, OffsetDateTime, UtcOffset};

use crate::error::AppError;
use crate::tasks::sidecar::ExportedCookie;

/// sidecar 导出、Rust 保留的三项 BOSS Cookie（ADR-011）：`wt2` 登录凭据 · `__zp_stoken__` · `bst`。
pub const COOKIE_NAMES: [&str; 3] = ["wt2", "__zp_stoken__", "bst"];
/// 必须存在的一项（登录态凭据）；缺失即桶不可用。
pub const REQUIRED_COOKIE: &str = "wt2";
/// Cookie 提交的数量与字段上限（REST 全局 body 上限之外的领域约束）。
pub const MAX_SUBMITTED_COOKIES: usize = 16;
pub const MAX_COOKIE_VALUE_BYTES: usize = 16 * 1024;

/// 是否属于 BOSS 官方 Cookie 域；只按 DNS 标签后缀匹配，拒绝 `evilzhipin.com` 等欺骗域名。
pub fn is_boss_cookie_domain(domain: &str) -> bool {
    let domain = domain.trim().trim_end_matches('.').trim_start_matches('.').to_ascii_lowercase();
    !domain.is_empty() && domain.len() <= 253 && (domain == "zhipin.com" || domain.ends_with(".zhipin.com"))
}

/// Cookie 值能否安全进入请求头与浏览器注入：非空、有界且不含控制字符。
pub fn is_safe_cookie_value(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= MAX_COOKIE_VALUE_BYTES && !value.chars().any(char::is_control)
}

/// 距到期 ≤ 3 天 → `refresh_recommended`（PRD F-09-03「建议刷新时间」）。
pub const REFRESH_RECOMMENDED_SECS: i64 = 3 * 86400;
/// 设置键 `login.cookie_expires_at.<project_id>`（方向级，不跨方向读取）。
pub fn cookie_expires_key(project_id: i64) -> String {
    format!("login.cookie_expires_at.{project_id}")
}

/// 一个方向的 Cookie 桶：值仅内存；`expires_at` = 各项到期的最大值（无一项带到期时间则 `None` = 未知）。
#[derive(Clone, PartialEq, Eq)]
pub struct CookieBucket {
    pub project_id: i64,
    /// 由 `bind_account` 复核后填入的统一账号 ID。
    pub account_id: Option<i64>,
    /// Rust 收到该桶的时间（ISO 8601）。
    pub refreshed_at: String,
    pub expires_at: Option<String>,
    items: Vec<ExportedCookie>,
}

impl fmt::Debug for CookieBucket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 只打印 cookie 名：值绝不进日志
        f.debug_struct("CookieBucket")
            .field("project_id", &self.project_id)
            .field("account_id", &self.account_id)
            .field("refreshed_at", &self.refreshed_at)
            .field("expires_at", &self.expires_at)
            .field("names", &self.names())
            .finish()
    }
}

impl CookieBucket {
    /// 从 sidecar `cookies` 事件构造：只保留 [`COOKIE_NAMES`] 中值非空、域名为 BOSS 官方域的项（同名取首个），
    /// 缺 [`REQUIRED_COOKIE`] → `COOKIE_NOT_READY`；多余项（统计 / 偏好类 cookie）直接丢弃。
    pub fn from_export(project_id: i64, items: Vec<ExportedCookie>, now: &str) -> Result<Self, AppError> {
        let mut kept = Vec::new();
        for name in COOKIE_NAMES {
            if let Some(item) = items.iter().find(|c| c.name == name && is_safe_cookie_value(&c.value) && is_boss_cookie_domain(&c.domain)) {
                kept.push(item.clone());
            }
        }
        if !kept.iter().any(|c| c.name == REQUIRED_COOKIE) {
            return Err(AppError::cookie_not_ready("导出的 Cookie 中缺少 wt2"));
        }
        let mut latest: Option<OffsetDateTime> = None;
        for item in &kept {
            if let Some(t) = item.expires_at.as_deref().and_then(parse_iso) {
                latest = Some(latest.map_or(t, |m| m.max(t)));
            }
        }
        Ok(Self { project_id, account_id: None, refreshed_at: now.to_owned(), expires_at: latest.map(crate::util::iso_at), items: kept })
    }

    /// 桶内 cookie 名（按 [`COOKIE_NAMES`] 顺序）。
    pub fn names(&self) -> Vec<&str> {
        self.items.iter().map(|c| c.name.as_str()).collect()
    }

    /// 按名取值（仅本桶）。
    pub fn value(&self, name: &str) -> Option<&str> {
        self.items.iter().find(|c| c.name == name).map(|c| c.value.as_str())
    }

    /// 请求头 `Cookie:` 值：`name=value; name=value`，按 [`COOKIE_NAMES`] 顺序。
    pub fn header(&self) -> Option<String> {
        (!self.items.is_empty()).then(|| {
            self.items.iter().map(|c| format!("{}={}", c.name, c.value)).collect::<Vec<_>>().join("; ")
        })
    }

    /// 已知到期时间且不晚于 `now`。
    pub fn is_expired_at(&self, now: OffsetDateTime) -> bool {
        self.expires_at.as_deref().and_then(parse_iso).is_some_and(|t| t <= now)
    }
}

/// 登录状态（`GET /api/login-state` / `login_state.status`，PRD F-09-03）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginStatus {
    Available,
    RefreshRecommended,
    Expired,
    Missing,
}

impl LoginStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::RefreshRecommended => "refresh_recommended",
            Self::Expired => "expired",
            Self::Missing => "missing",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Available => "可用",
            Self::RefreshRecommended => "建议刷新",
            Self::Expired => "已失效",
            Self::Missing => "未登录",
        }
    }

    /// 面向用户的说明（UI 兜底文案，前端按 `status` 本地化）。
    pub fn message(&self) -> &'static str {
        match self {
            Self::Available => "BOSS 登录态可用",
            Self::RefreshRecommended => "BOSS 登录态即将到期，建议重新登录",
            Self::Expired => "BOSS 登录态已失效，请重新登录",
            Self::Missing => "尚未登录 BOSS 直聘",
        }
    }

    /// 可发起采集（`refresh_recommended` 允许但提示；AC-09-3：失效 / 缺失阻断采集）。
    pub fn can_collect(&self) -> bool {
        matches!(self, Self::Available | Self::RefreshRecommended)
    }
}

/// `derive_status` 的结果：状态 + 桶是否在内存 + 能否采集 + 到期时间。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoginSnapshot {
    pub status: LoginStatus,
    pub cookie_in_memory: bool,
    pub can_collect: bool,
    pub expires_at: Option<String>,
}

/// 推导方向登录状态。桶在内存：已到期 → `Expired`；距到期 ≤ [`REFRESH_RECOMMENDED_SECS`] → `RefreshRecommended`；
/// 否则 `Available`（到期未知按建议刷新处理）。桶不在（应用重启后）：持久化到期时间在未来 → 同样规则但
/// `cookie_in_memory=false`（Chrome profile 仍登录，采集时探针补桶）；已过期或从未记录 → `Missing`。
pub fn derive_status(bucket: Option<&CookieBucket>, persisted_expires_at: Option<&str>, now: OffsetDateTime) -> LoginSnapshot {
    let (expires_at, cookie_in_memory) = match bucket {
        Some(b) => (b.expires_at.clone(), true),
        None => (persisted_expires_at.map(str::to_owned), false),
    };
    let refresh_window = time::Duration::seconds(REFRESH_RECOMMENDED_SECS);
    let status = match expires_at.as_deref().and_then(parse_iso) {
        Some(t) if t <= now => if cookie_in_memory { LoginStatus::Expired } else { LoginStatus::Missing },
        Some(t) if t - now <= refresh_window => LoginStatus::RefreshRecommended,
        Some(_) => LoginStatus::Available,
        None => if cookie_in_memory { LoginStatus::RefreshRecommended } else { LoginStatus::Missing },
    };
    LoginSnapshot { status, cookie_in_memory, can_collect: status.can_collect(), expires_at }
}

/// 解析 ISO 8601 时间：带偏移（RFC 3339）直接用；不带偏移的日期时间 / 仅日期视为本地时间。
/// 日期与时间之间 `T` / 空格分隔均可（浏览器 / Python 常输出空格，time 的 ISO 8601 解析只接受 `T`）。
pub fn parse_iso(s: &str) -> Option<OffsetDateTime> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let normalized = if s.as_bytes().get(10) == Some(&b' ') { Cow::Owned(format!("{}T{}", &s[..10], &s[11..])) } else { Cow::Borrowed(s) };
    let s = normalized.as_ref();
    let local = || UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    OffsetDateTime::parse(s, &Rfc3339)
        .ok()
        .or_else(|| OffsetDateTime::parse(s, &Iso8601::DEFAULT).ok())
        .or_else(|| time::PrimitiveDateTime::parse(s, &Iso8601::DEFAULT).ok().map(|p| p.assume_offset(local())))
        .or_else(|| time::Date::parse(s, &Iso8601::DEFAULT).ok().map(|d| d.midnight().assume_offset(local())))
}

/// 全部方向的 Cookie 桶（内存态，进程退出即丢失）。
#[derive(Default)]
pub struct CookieJar {
    buckets: Mutex<HashMap<i64, CookieBucket>>,
}

impl fmt::Debug for CookieJar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 只打印方向 id 列表
        let mut ids: Vec<i64> = self.buckets.lock().map(|b| b.keys().copied().collect()).unwrap_or_default();
        ids.sort_unstable();
        f.debug_struct("CookieJar").field("project_ids", &ids).finish()
    }
}

impl CookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    /// 放入 / 替换该方向的桶。
    pub fn put(&self, bucket: CookieBucket) {
        let project_id = bucket.project_id;
        self.lock().insert(project_id, bucket);
    }

    /// 丢弃该方向的桶（账号不一致 / 失效 / 删除方向）。
    pub fn remove(&self, project_id: i64) -> Option<CookieBucket> {
        self.lock().remove(&project_id)
    }

    /// 仅取该方向的桶；绝不回退到其他方向。
    pub fn get(&self, project_id: i64) -> Option<CookieBucket> {
        self.lock().get(&project_id).cloned()
    }

    /// 该方向的 `Cookie` 请求头值（桶不在时为 `None`，调用方报 `LOGIN_REQUIRED`，不借用其他方向）。
    pub fn cookie_header(&self, project_id: i64) -> Option<String> {
        self.get(project_id)?.header()
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<i64, CookieBucket>> {
        self.buckets.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use time::macros::datetime;

    use super::*;

    fn export(name: &str, value: &str, expires_at: Option<&str>) -> ExportedCookie {
        ExportedCookie {
            name: name.to_owned(),
            value: value.to_owned(),
            domain: ".zhipin.com".to_owned(),
            expires_at: expires_at.map(str::to_owned),
            path: None,
            secure: None,
            http_only: None,
        }
    }

    const NOW: OffsetDateTime = datetime!(2026-12-10 12:00:00 +08:00);

    #[test]
    fn bucket_keeps_only_known_cookies_and_requires_wt2() {
        let bucket = CookieBucket::from_export(
            3,
            vec![
                export("wt2", "w-token", Some("2026-12-20T00:00:00+08:00")),
                export("__zp_stoken__", "s-token", Some("2026-12-12T00:00:00+08:00")),
                export("bst", "", Some("2027-01-01T00:00:00+08:00")),
                export("__guid", "stat", None),
                export("wt2", "duplicate", None),
            ],
            "2026-12-10T12:00:00+08:00",
        )
        .unwrap();
        assert_eq!(bucket.names(), vec!["wt2", "__zp_stoken__"]);
        assert_eq!(bucket.value("wt2"), Some("w-token"));
        assert_eq!(bucket.value("__guid"), None);
        assert_eq!(bucket.expires_at.as_deref(), Some("2026-12-20T00:00:00+08:00"));
        assert_eq!(bucket.refreshed_at, "2026-12-10T12:00:00+08:00");

        // 缺 wt2 / 空 wt2 → COOKIE_NOT_READY
        for items in [
            vec![],
            vec![export("__zp_stoken__", "s", None)],
            vec![export("wt2", "  ", None)],
        ] {
            let err = CookieBucket::from_export(3, items, "now").unwrap_err();
            assert_eq!(err.code, crate::error::ErrorCode::CookieNotReady);
        }

        // 无一项带到期 → 未知
        let bucket = CookieBucket::from_export(3, vec![export("wt2", "w", None)], "now").unwrap();
        assert_eq!(bucket.expires_at, None);
    }

    #[test]
    fn debug_and_header_never_leak_values_in_unexpected_ways() {
        let bucket = CookieBucket::from_export(
            3,
            vec![export("wt2", "SECRET-WT2", None), export("bst", "SECRET-BST", None)],
            "now",
        )
        .unwrap();
        let text = format!("{bucket:?}");
        assert!(text.contains("wt2") && text.contains("bst"), "{text}");
        assert!(!text.contains("SECRET"), "{text}");

        let jar = CookieJar::new();
        jar.put(bucket.clone());
        let text = format!("{jar:?}");
        assert_eq!(text, r#"CookieJar { project_ids: [3] }"#);

        assert_eq!(bucket.header().as_deref(), Some("wt2=SECRET-WT2; bst=SECRET-BST"));
        assert_eq!(CookieBucket::from_export(3, vec![], "now").err().map(|_| ()), Some(()));
    }

    #[test]
    fn jar_isolates_projects_and_never_falls_back() {
        let jar = CookieJar::new();
        let a = CookieBucket::from_export(1, vec![export("wt2", "A", None)], "now").unwrap();
        let b = CookieBucket::from_export(2, vec![export("wt2", "B", None)], "now").unwrap();
        jar.put(a);
        jar.put(b);
        assert_eq!(jar.len(), 2);
        assert_eq!(jar.cookie_header(1).as_deref(), Some("wt2=A"));
        assert_eq!(jar.cookie_header(2).as_deref(), Some("wt2=B"));
        assert_eq!(jar.cookie_header(3), None, "不跨方向回退");
        assert_eq!(jar.remove(1).map(|b| b.project_id), Some(1));
        assert_eq!(jar.cookie_header(1), None);
        assert_eq!(jar.cookie_header(2).as_deref(), Some("wt2=B"));
        assert!(jar.remove(1).is_none());
    }

    #[test]
    fn derive_status_covers_all_four_states() {
        let bucket_at = |expires: Option<&str>| {
            CookieBucket::from_export(1, vec![export("wt2", "w", expires)], "now").unwrap()
        };
        let iso = |d: i64| crate::util::iso_at(NOW + time::Duration::days(d));

        // 桶在内存：已过期 → Expired；<3 天 → RefreshRecommended；否则 Available；到期未知 → RefreshRecommended
        let s = derive_status(Some(&bucket_at(Some(&iso(-1)))), None, NOW);
        assert_eq!((s.status, s.cookie_in_memory, s.can_collect), (LoginStatus::Expired, true, false));
        let s = derive_status(Some(&bucket_at(Some(&iso(2)))), None, NOW);
        assert_eq!((s.status, s.cookie_in_memory, s.can_collect), (LoginStatus::RefreshRecommended, true, true));
        let s = derive_status(Some(&bucket_at(Some(&iso(3)))), None, NOW);
        assert_eq!(s.status, LoginStatus::RefreshRecommended, "恰好 3 天仍算不足");
        let s = derive_status(Some(&bucket_at(Some(&iso(30)))), None, NOW);
        assert_eq!((s.status, s.expires_at.as_deref()), (LoginStatus::Available, Some(iso(30).as_str())));
        let s = derive_status(Some(&bucket_at(None)), None, NOW);
        assert_eq!((s.status, s.can_collect), (LoginStatus::RefreshRecommended, true));

        // 桶不在（重启后）：持久化到期在未来 → 可用但 cookie_in_memory=false；过期 / 无记录 → Missing
        let s = derive_status(None, Some(&iso(30)), NOW);
        assert_eq!((s.status, s.cookie_in_memory, s.can_collect), (LoginStatus::Available, false, true));
        let s = derive_status(None, Some(&iso(1)), NOW);
        assert_eq!(s.status, LoginStatus::RefreshRecommended);
        let s = derive_status(None, Some(&iso(-1)), NOW);
        assert_eq!((s.status, s.can_collect), (LoginStatus::Missing, false));
        let s = derive_status(None, None, NOW);
        assert_eq!((s.status, s.expires_at), (LoginStatus::Missing, None));
        let s = derive_status(None, Some("not-a-date"), NOW);
        assert_eq!(s.status, LoginStatus::Missing);

        // 桶的到期时间优先于持久化值（桶更新）
        let s = derive_status(Some(&bucket_at(Some(&iso(30)))), Some(&iso(-1)), NOW);
        assert_eq!(s.status, LoginStatus::Available);
    }

    #[test]
    fn parse_iso_accepts_offsets_and_naive_local() {
        let ts = |s: &str| parse_iso(s).map(|t| t.to_utc().unix_timestamp());
        assert_eq!(ts(" 2026-12-20T00:00:00+08:00 "), Some(datetime!(2026-12-19 16:00:00 UTC).unix_timestamp()));
        assert_eq!(ts("2026-12-20 00:00:00+08:00"), Some(datetime!(2026-12-19 16:00:00 UTC).unix_timestamp()), "空格分隔符");
        assert_eq!(ts("2026-12-20T00:00:00Z"), Some(datetime!(2026-12-20 00:00:00 UTC).unix_timestamp()));
        let naive = parse_iso("2026-12-20 00:00:00").unwrap();
        assert_eq!(naive.offset(), UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC), "无偏移按本地时间");
        assert!(parse_iso("2026-12-20").is_some());
        assert_eq!(parse_iso("yesterday"), None);
        assert_eq!(parse_iso(""), None);
    }

    #[test]
    fn status_serializes_as_snake_case_and_key_is_project_scoped() {
        assert_eq!(serde_json::to_value(LoginStatus::RefreshRecommended).unwrap(), json!("refresh_recommended"));
        assert_eq!(LoginStatus::Missing.label(), "未登录");
        assert_eq!(cookie_expires_key(7), "login.cookie_expires_at.7");
        let snapshot = derive_status(None, None, NOW);
        assert_eq!(serde_json::to_value(snapshot).unwrap(), json!({
            "status": "missing", "cookie_in_memory": false, "can_collect": false, "expires_at": null,
        }));
    }
}
