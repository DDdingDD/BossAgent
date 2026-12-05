//! `settings` 表（ARCH §10.8 / 附录 F）。键校验在 `api::rest::settings`，这里只做存取。

use rusqlite::{params, Connection, OptionalExtension};

pub struct SettingsRepo;

/// 当前方向 id 的键名。
pub const KEY_CURRENT_PROJECT: &str = "current_project";
/// 方向级模型键前缀：`project.<id>.model`。
pub const KEY_PROJECT_MODEL_PREFIX: &str = "project.";
pub const KEY_PROJECT_MODEL_SUFFIX: &str = ".model";
/// Pi 包目录覆盖（ADR-003）。
pub const KEY_PI_PACKAGE_DIR: &str = "pi.package_dir";
pub const KEY_UI_LOCALE: &str = "ui.locale";
pub const KEY_UI_THEME: &str = "ui.theme";
/// sidecar 启动 Chrome 的 CDP 端口（默认见 `browser::cdp::DEFAULT_CDP_PORT`；PUT 校验 1024–65535）。
pub const KEY_CDP_PORT: &str = "cdp.port";
/// 本应用拉起的 ChromeDriver 监听端口（默认见 `browser::driver::DEFAULT_DRIVER_PORT`；PUT 校验 1024–65535）。
pub const KEY_CHROMEDRIVER_PORT: &str = "chromedriver.port";
/// ChromeDriver 可执行文件路径覆盖：空 = 自动定位（`<HOME>/driver/chromedriver.exe` → PATH，ARCH §9.7）。
pub const KEY_CHROMEDRIVER_PATH: &str = "chromedriver.path";
/// 统一账号 ID（ADR-016）：仅由登录流程 `tasks::login::bind_account` 写入，PUT /settings 不可改。
pub const KEY_BOSS_ACCOUNT_ID: &str = "boss.account_id";

pub fn current_project_key() -> &'static str {
    KEY_CURRENT_PROJECT
}

pub fn project_model_key(project_id: i64) -> String {
    format!("{KEY_PROJECT_MODEL_PREFIX}{project_id}{KEY_PROJECT_MODEL_SUFFIX}")
}

impl SettingsRepo {
    pub fn get(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
        conn.query_row("SELECT value FROM settings WHERE key = ?1", params![key], |r| r.get(0))
            .optional()
    }

    pub fn set(conn: &Connection, key: &str, value: &str, ts: &str) -> rusqlite::Result<()> {
        conn.execute(
            "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value, ts],
        )?;
        Ok(())
    }

    pub fn delete(conn: &Connection, key: &str) -> rusqlite::Result<usize> {
        conn.execute("DELETE FROM settings WHERE key = ?1", params![key])
    }

    pub fn all(conn: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
        let mut stmt = conn.prepare("SELECT key, value FROM settings ORDER BY key")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect()
    }

    pub fn current_project(conn: &Connection) -> rusqlite::Result<Option<i64>> {
        Ok(Self::get(conn, KEY_CURRENT_PROJECT)?
            .and_then(|v| v.parse().ok()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Db;

    #[test]
    fn settings_upsert_and_parse() {
        let db = Db::open_in_memory().unwrap();
        db.with_conn_blocking(|c| {
            assert_eq!(SettingsRepo::get(c, "nope")?, None);
            SettingsRepo::set(c, "current_project", "3", "t1")?;
            SettingsRepo::set(c, "current_project", "4", "t2")?;
            assert_eq!(SettingsRepo::current_project(c)?, Some(4));
            assert_eq!(SettingsRepo::all(c)?.len(), 1);
            assert_eq!(SettingsRepo::delete(c, "current_project")?, 1);
            Ok(())
        })
        .unwrap();
        assert_eq!(project_model_key(7), "project.7.model");
    }
}
