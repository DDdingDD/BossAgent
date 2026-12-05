//! BOSS 当前账号信息（`getUserInfo`，ARCH §7.5、§11.5）：登录成功后由 Rust 读取稳定账号 ID，用于统一账号绑定 / 复核。
//! `userId` 读不到即视为登录态失效（`COOKIE_EXPIRED`），不区分「未登录」与「Cookie 过期」。

use serde_json::Value;

use crate::error::AppError;
use crate::zhipin::http::{ZhipinClient, DEFAULT_MAX_BYTES};

/// wapi `getUserInfo`（求职者端）。
pub const USER_INFO_PATH: &str = "/wapi/zpuser/wap/getUserInfo.json";
/// 请求 Referer：个人中心页面。
pub const USER_INFO_REFERER: &str = "https://www.zhipin.com/web/user/";
/// wapi `get/wt`：MQTT 通道的口令 `wt2`（取不到时退回 Cookie 里的 wt2）。
pub const WT_PATH: &str = "/wapi/zppassport/get/wt";

/// 当前登录账号：`user_id` 是稳定平台账号 ID（写入 `boss.account_id`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserInfo {
    pub user_id: i64,
    pub name: Option<String>,
    /// ✱ `zpData.token`：MQTT 握手的用户名素材（BossKit `getUserInfo().token`），未经真实响应验证；缺失只影响 MQTT 通道。
    pub token: Option<String>,
}

impl ZhipinClient {
    /// 读取当前 Cookie 对应的账号（读重试：仅连接 / 超时 / 5xx / 429，ADR-023）。`cookie` 为方向桶拼出的 `Cookie` 头。
    pub async fn get_user_info(&self, cookie: &str) -> Result<UserInfo, AppError> {
        let body = self
            .get_json_with_retry(USER_INFO_PATH, &[], Some(cookie), USER_INFO_REFERER, DEFAULT_MAX_BYTES)
            .await?;
        parse_user_info(&body)
    }

    /// MQTT 口令 `wt2`（`get/wt` 的 `zpData.wt2`）；响应没有或为空为 `None`，由调用方退回 Cookie 里的 wt2。
    pub async fn fetch_wt2(&self, cookie: &str) -> Result<Option<String>, AppError> {
        let body = self.get_json_with_retry(WT_PATH, &[], Some(cookie), USER_INFO_REFERER, DEFAULT_MAX_BYTES).await?;
        Ok(body["zpData"]["wt2"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
    }
}

/// 解析 `getUserInfo` 响应：`zpData.userId`（数字或数字串）必须 > 0，否则 [`AppError::cookie_expired`]；
/// `name` 取 `zpData.name`（无则 `userName`），`token` 取 `zpData.token`，缺失不影响结果。
pub fn parse_user_info(body: &Value) -> Result<UserInfo, AppError> {
    let data = body.get("zpData");
    let user_id = data
        .and_then(|d| d.get("userId"))
        .and_then(|v| match v {
            Value::Number(n) => n.as_i64(),
            Value::String(s) => s.trim().parse::<i64>().ok(),
            _ => None,
        })
        .filter(|id| *id > 0);
    let Some(user_id) = user_id else {
        return Err(AppError::cookie_expired());
    };
    let name = data
        .and_then(|d| d.get("name").or_else(|| d.get("userName")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let token = data.and_then(|d| d.get("token")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    Ok(UserInfo { user_id, name, token })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_user_id_as_number_or_numeric_string() {
        let info = parse_user_info(&json!({ "code": 0, "zpData": { "userId": 42, "name": " 张三 " } })).unwrap();
        assert_eq!(info, UserInfo { user_id: 42, name: Some("张三".to_owned()), token: None });
        let info = parse_user_info(&json!({ "code": 0, "zpData": { "userId": "1001", "userName": "李四", "token": " tok-1 " } })).unwrap();
        assert_eq!(info, UserInfo { user_id: 1001, name: Some("李四".to_owned()), token: Some("tok-1".to_owned()) });
        let info = parse_user_info(&json!({ "code": 0, "zpData": { "userId": 7, "token": "  " } })).unwrap();
        assert_eq!((info.name, info.token), (None, None), "空白 token 视为缺失");
    }

    #[test]
    fn missing_or_non_positive_user_id_is_cookie_expired() {
        for body in [
            json!({ "code": 0, "zpData": {} }),
            json!({ "code": 0 }),
            json!({ "code": 0, "zpData": { "userId": 0 } }),
            json!({ "code": 0, "zpData": { "userId": -3 } }),
            json!({ "code": 0, "zpData": { "userId": "abc" } }),
            json!({ "code": 0, "zpData": { "userId": null } }),
        ] {
            let err = parse_user_info(&body).unwrap_err();
            assert_eq!(err.code, crate::error::ErrorCode::CookieExpired, "{body}");
        }
    }
}
