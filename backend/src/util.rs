//! 通用小工具：ISO 8601 时间戳、随机令牌、SHA-256。

use sha2::{Digest, Sha256};
use time::{format_description::well_known::Rfc3339, OffsetDateTime, UtcOffset};

/// 当前时间，ISO 8601 / RFC 3339 文本，本地时区带偏移（ARCH §9.1；无法确定偏移时退回 UTC）。
pub fn now_iso() -> String {
    iso_at(OffsetDateTime::now_utc())
}

/// 给定时刻的 ISO 8601 / RFC 3339 文本（本地偏移），用于票据 `expiresAt` 等未来时间。
pub fn iso_at(t: OffsetDateTime) -> String {
    let local = UtcOffset::current_local_offset().map(|o| t.to_offset(o)).unwrap_or(t);
    local
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

/// 256 位随机十六进制令牌（运行时令牌、方向 Agent token 共用）。
pub fn random_token() -> String {
    let a = uuid::Uuid::new_v4().simple();
    let b = uuid::Uuid::new_v4().simple();
    format!("{a}{b}")
}

/// SHA-256 十六进制摘要。
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// 对序列化值做规范化 JSON（键排序、无空白的 serde_json 默认行为）后求 SHA-256，用于确认票据指纹。
pub fn fingerprint(value: &serde_json::Value) -> String {
    // serde_json 的 Map 在未开启 `preserve_order` 特性时按 key 的字典序输出，天然规范化。
    let canonical = serde_json::to_string(value).unwrap_or_default();
    sha256_hex(canonical.as_bytes())
}

/// 规范化路径用于比较：存在则 `canonicalize`，再去掉 Windows 的 `\\?\` 前缀。
pub fn normalize_path(path: &std::path::Path) -> std::path::PathBuf {
    let canonical = if path.exists() {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    };
    dunce::simplified(&canonical).to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fingerprint_is_order_independent() {
        let a = json!({"action": "create_project", "params": {"name": "x"}, "project_id": 1});
        let b = json!({"project_id": 1, "params": {"name": "x"}, "action": "create_project"});
        assert_eq!(fingerprint(&a), fingerprint(&b));
        assert_ne!(fingerprint(&a), fingerprint(&json!({"action": "create_project", "params": {"name": "y"}, "project_id": 1})));
    }

    #[test]
    fn token_is_64_hex() {
        let t = random_token();
        assert_eq!(t.len(), 64);
        assert!(t.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
