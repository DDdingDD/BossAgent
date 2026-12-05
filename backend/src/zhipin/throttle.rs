//! 发送节流（ARCH §8.4、PRD F-10-06）：`send_greeting` 与 `send_message` 共用账号级最小发送间隔（默认 60 s，跨所有方向
//! 合并计数），全局每日新招呼上限（默认 10）只约束 `send_greeting`；换微信既不占间隔也不占每日额度，但仍受执行器串行与
//! 浏览器锁约束。
//!
//! 预占是保守的：[`check`] 只读（预览预检与执行 T1 都用它），越过尝试点时在同一事务里 [`commit_attempt`] 写入
//! `throttle.last_send_ts`（+ 每日计数）；尝试点之前失败不需要退还（尚未写入）；用户把待核对项补录为「未发送」时经
//! [`release_reserved`] 精确退还本条尝试写入的值（若之后已有别的尝试更新过则不动）。

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, UtcOffset};

use crate::storage::repos::settings::SettingsRepo;

/// 最小发送间隔（秒），PUT 校验 30–3600。
pub const KEY_MIN_INTERVAL: &str = "throttle.min_interval_s";
/// 每日新招呼上限，PUT 校验 1–50。
pub const KEY_DAILY_GREETINGS: &str = "throttle.daily_greetings";
/// 最近一次 greeting / message 越过尝试点的时间（Unix 秒，整数串）。
pub const KEY_LAST_SEND_TS: &str = "throttle.last_send_ts";
/// 每日已尝试的新招呼数：`throttle.greeting_count.<yyyy-mm-dd>`（本地日期）。
pub const KEY_GREETING_COUNT_PREFIX: &str = "throttle.greeting_count.";

pub const DEFAULT_MIN_INTERVAL_S: i64 = 60;
pub const MIN_INTERVAL_RANGE: (i64, i64) = (30, 3600);
pub const DEFAULT_DAILY_GREETINGS: i64 = 10;
pub const DAILY_GREETINGS_RANGE: (i64, i64) = (1, 50);

/// 哪种动作在占额度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quota {
    Greeting,
    Message,
    Exchange,
}

impl Quota {
    /// 是否受最小发送间隔约束。
    pub fn uses_interval(self) -> bool {
        matches!(self, Quota::Greeting | Quota::Message)
    }

    /// 是否受每日上限约束。
    pub fn uses_daily(self) -> bool {
        matches!(self, Quota::Greeting)
    }
}

/// 当前生效的节流参数（读设置并夹到合法范围）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub min_interval_s: i64,
    pub daily_greetings: i64,
}

impl Limits {
    pub fn load(conn: &Connection) -> Self {
        Self {
            min_interval_s: read_int(conn, KEY_MIN_INTERVAL).unwrap_or(DEFAULT_MIN_INTERVAL_S).clamp(MIN_INTERVAL_RANGE.0, MIN_INTERVAL_RANGE.1),
            daily_greetings: read_int(conn, KEY_DAILY_GREETINGS).unwrap_or(DEFAULT_DAILY_GREETINGS).clamp(DAILY_GREETINGS_RANGE.0, DAILY_GREETINGS_RANGE.1),
        }
    }

    pub fn defaults() -> Self {
        Self { min_interval_s: DEFAULT_MIN_INTERVAL_S, daily_greetings: DEFAULT_DAILY_GREETINGS }
    }
}

/// 一次预占的依据，序列化进 `platform_write_attempts.reservation_json`，供对账与「未发送」补录精确退还。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reservation {
    pub quota: Quota,
    /// 每日额度的日期键（本地日期）。
    pub quota_date: String,
    pub reserved_at_ts: i64,
    pub min_interval_s: i64,
    /// 预占时的 `throttle.last_send_ts`（`None` = 当时没有记录）。
    pub previous_last_send_ts: Option<i64>,
    /// 预占时的当日招呼计数（`None` = 当时没有记录）。
    pub previous_count: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThrottleDecision {
    Reserved(Reservation),
    TooFast {
        retry_in_s: i64,
    },
    DailyExhausted {
        count: i64,
        limit: i64,
    },
}

/// 本地日期键 `yyyy-mm-dd`（取不到本地时区时按 UTC）。
pub fn quota_date(now: OffsetDateTime) -> String {
    let local = now.to_offset(UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC));
    format!("{:04}-{:02}-{:02}", local.year(), local.month() as u8, local.day())
}

pub fn greeting_count_key(date: &str) -> String {
    format!("{KEY_GREETING_COUNT_PREFIX}{date}")
}

/// 只读预检：预览与执行 T1 共用。`now_ts` 为 Unix 秒。
pub fn check(conn: &Connection, quota: Quota, limits: &Limits, now: OffsetDateTime, now_ts: i64) -> ThrottleDecision {
    let previous_last_send_ts = if quota.uses_interval() { read_int(conn, KEY_LAST_SEND_TS) } else { None };
    if let Some(last) = previous_last_send_ts {
        let elapsed = now_ts - last;
        if elapsed < limits.min_interval_s {
            return ThrottleDecision::TooFast { retry_in_s: limits.min_interval_s - elapsed };
        }
    }
    let date = quota_date(now);
    let previous_count = if quota.uses_daily() { read_int(conn, &greeting_count_key(&date)) } else { None };
    if let Some(count) = previous_count
        && count >= limits.daily_greetings
    {
        return ThrottleDecision::DailyExhausted { count, limit: limits.daily_greetings };
    }
    ThrottleDecision::Reserved(Reservation { quota, quota_date: date, reserved_at_ts: now_ts, min_interval_s: limits.min_interval_s, previous_last_send_ts, previous_count })
}

/// 越过尝试点（T2 事务内）：greeting / message 写 `last_send_ts`，greeting 另计当日数；exchange 不写任何键。
pub fn commit_attempt(conn: &Connection, reservation: &Reservation, attempted_ts: i64, ts: &str) -> rusqlite::Result<()> {
    if !reservation.quota.uses_interval() {
        return Ok(());
    }
    SettingsRepo::set(conn, KEY_LAST_SEND_TS, &attempted_ts.to_string(), ts)?;
    if reservation.quota.uses_daily() {
        let count = reservation.previous_count.unwrap_or(0) + 1;
        SettingsRepo::set(conn, &greeting_count_key(&reservation.quota_date), &count.to_string(), ts)?;
    }
    Ok(())
}

/// 「未发送」补录：只退还本条尝试写入的值——`last_send_ts` 仍是本条的时间才回退，当日计数只比预占时多 1 才回退。
pub fn release_reserved(conn: &Connection, reservation: &Reservation, attempted_ts: i64, ts: &str) -> rusqlite::Result<()> {
    if !reservation.quota.uses_interval() {
        return Ok(());
    }
    if read_int(conn, KEY_LAST_SEND_TS) == Some(attempted_ts) {
        restore(conn, KEY_LAST_SEND_TS, reservation.previous_last_send_ts, ts)?;
    }
    if reservation.quota.uses_daily() {
        let key = greeting_count_key(&reservation.quota_date);
        if read_int(conn, &key) == Some(reservation.previous_count.unwrap_or(0) + 1) {
            restore(conn, &key, reservation.previous_count, ts)?;
        }
    }
    Ok(())
}

fn restore(conn: &Connection, key: &str, previous: Option<i64>, ts: &str) -> rusqlite::Result<()> {
    match previous {
        Some(value) => SettingsRepo::set(conn, key, &value.to_string(), ts),
        None => SettingsRepo::delete(conn, key).map(|_| ()),
    }
}

fn read_int(conn: &Connection, key: &str) -> Option<i64> {
    SettingsRepo::get(conn, key).ok().flatten().and_then(|v| v.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap()
    }

    #[test]
    fn limits_are_clamped_to_the_valid_range() {
        let db = crate::storage::Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            assert_eq!(Limits::load(c), Limits::defaults());
            SettingsRepo::set(c, KEY_MIN_INTERVAL, "5", "t")?;
            SettingsRepo::set(c, KEY_DAILY_GREETINGS, "999", "t")?;
            let limits = Limits::load(c);
            assert_eq!((limits.min_interval_s, limits.daily_greetings), (30, 50));
            SettingsRepo::set(c, KEY_MIN_INTERVAL, "garbage", "t")?;
            assert_eq!(Limits::load(c).min_interval_s, DEFAULT_MIN_INTERVAL_S, "非整数回退默认");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn greeting_and_message_share_the_interval_but_only_greeting_uses_the_daily_quota() {
        let db = crate::storage::Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            let limits = Limits::defaults();
            let greeting = match check(c, Quota::Greeting, &limits, now(), 1_000) {
                ThrottleDecision::Reserved(r) => r,
                other => panic!("{other:?}"),
            };
            let date = greeting.quota_date.clone();
            assert_eq!(date, quota_date(now()));
            // 招呼越过尝试点：间隔 + 当日计数都写入
            commit_attempt(c, &greeting, 1_010, "t")?;
            assert_eq!(read_int(c, KEY_LAST_SEND_TS), Some(1_010));
            assert_eq!(read_int(c, &greeting_count_key(&date)), Some(1));
            // 间隔内：message 与 greeting 都被拒；exchange 不受影响
            assert_eq!(check(c, Quota::Message, &limits, now(), 1_030), ThrottleDecision::TooFast { retry_in_s: 40 });
            assert_eq!(check(c, Quota::Greeting, &limits, now(), 1_030), ThrottleDecision::TooFast { retry_in_s: 40 });
            assert!(matches!(check(c, Quota::Exchange, &limits, now(), 1_030), ThrottleDecision::Reserved(_)));
            // 间隔外：message 可发；只更新间隔，不计当日
            let msg = match check(c, Quota::Message, &limits, now(), 1_070) {
                ThrottleDecision::Reserved(r) => r,
                other => panic!("{other:?}"),
            };
            assert_eq!((msg.previous_last_send_ts, msg.previous_count), (Some(1_010), None));
            commit_attempt(c, &msg, 1_071, "t")?;
            assert_eq!(read_int(c, KEY_LAST_SEND_TS), Some(1_071));
            assert_eq!(read_int(c, &greeting_count_key(&date)), Some(1), "消息不占当日计数");
            // 时钟回拨（elapsed 为负）同样视为间隔内
            assert!(matches!(check(c, Quota::Message, &limits, now(), 1_000), ThrottleDecision::TooFast { .. }));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn daily_limit_counts_only_attempted_greetings_and_resets_next_day() {
        let db = crate::storage::Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            let limits = Limits { min_interval_s: 30, daily_greetings: 2 };
            let mut ts = 1_000;
            for n in 1..=2 {
                let r = match check(c, Quota::Greeting, &limits, now(), ts) {
                    ThrottleDecision::Reserved(r) => r,
                    other => panic!("{other:?}"),
                };
                commit_attempt(c, &r, ts, "t")?;
                assert_eq!(r.previous_count, if n == 1 { None } else { Some(1) });
                ts += 31;
            }
            assert_eq!(check(c, Quota::Greeting, &limits, now(), ts), ThrottleDecision::DailyExhausted { count: 2, limit: 2 });
            assert!(matches!(check(c, Quota::Message, &limits, now(), ts), ThrottleDecision::Reserved(_)), "消息不占每日额度");
            // 跨日：新日期从 0 计
            let tomorrow = now() + time::Duration::days(1);
            assert!(matches!(check(c, Quota::Greeting, &limits, tomorrow, ts + 31), ThrottleDecision::Reserved(_)));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn not_sent_resolution_refunds_only_this_attempt() {
        let db = crate::storage::Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            let limits = Limits::defaults();
            let r = match check(c, Quota::Greeting, &limits, now(), 1_000) {
                ThrottleDecision::Reserved(r) => r,
                other => panic!("{other:?}"),
            };
            commit_attempt(c, &r, 1_005, "t")?;
            // 之后的另一条尝试已更新间隔：只退还当日计数，不动 last_send_ts
            SettingsRepo::set(c, KEY_LAST_SEND_TS, "2000", "t")?;
            release_reserved(c, &r, 1_005, "t")?;
            assert_eq!(read_int(c, KEY_LAST_SEND_TS), Some(2_000));
            assert_eq!(read_int(c, &greeting_count_key(&r.quota_date)), None, "回退到没有记录");
            // last_send_ts 仍是本条的：两条都退还
            SettingsRepo::set(c, KEY_LAST_SEND_TS, "1005", "t")?;
            release_reserved(c, &r, 1_005, "t")?;
            assert_eq!(read_int(c, KEY_LAST_SEND_TS), None);
            // exchange 没有可退还的东西
            let exchange = Reservation { quota: Quota::Exchange, quota_date: r.quota_date.clone(), reserved_at_ts: 1_000, min_interval_s: 60, previous_last_send_ts: None, previous_count: None };
            release_reserved(c, &exchange, 1_006, "t")?;
            assert_eq!(SettingsRepo::all(c)?.len(), 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn reservation_round_trips_through_json() {
        let r = Reservation { quota: Quota::Message, quota_date: "2026-12-06".to_owned(), reserved_at_ts: 1, min_interval_s: 60, previous_last_send_ts: Some(9), previous_count: None };
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(json, r#"{"quota":"message","quota_date":"2026-12-06","reserved_at_ts":1,"min_interval_s":60,"previous_last_send_ts":9,"previous_count":null}"#);
        assert_eq!(serde_json::from_str::<Reservation>(&json).unwrap(), r);
        let conn = Connection::open_in_memory().unwrap();
        // OptionalExtension 仍可用：键不存在时为 None
        assert_eq!(read_int(&conn, "nope"), None);
    }
}
