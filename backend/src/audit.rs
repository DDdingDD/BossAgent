//! 审计：`audit_log` 表 + `<HOME>/logs/agent-audit.log` JSONL 双写（ARCH §11.5、§12.2）。
//!
//! 记录"谁、何时、何动作、何目标、结果"；`detail` 在写入前经 [`sanitize`] 脱敏，
//! 不含 API Key / Cookie / 令牌 / 消息明文（平台写只记 `text_sha256`，由调用方保证）。

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tokio::task::spawn_blocking;

use crate::error::AppError;
use crate::storage::repos::audit::{AuditQuery, AuditRepo, AuditRow, NewAudit};
use crate::storage::Db;
use crate::util::now_iso;

/// 键名（去符号、小写）包含以下片段即视为敏感（诊断包的文本打码 `diagnostics::scrub_line` 共用）。
pub(crate) const SENSITIVE: &[&str] = &["apikey", "token", "cookie", "password", "secret", "authorization"];

pub struct AuditService {
    db: Db,
    file: PathBuf,
}

impl AuditService {
    pub fn new(db: Db, logs_dir: &Path) -> Result<Self, AppError> {
        std::fs::create_dir_all(logs_dir)?;
        Ok(Self {
            db,
            file: logs_dir.join("agent-audit.log"),
        })
    }

    /// 写入一条审计记录并返回表内 id；JSONL 文件写入失败只记日志，不影响表写入结果。
    pub async fn record(
        &self,
        action: &str,
        target: Option<&str>,
        project_id: Option<i64>,
        params_hash: Option<&str>,
        result: &str,
        detail: Value,
    ) -> Result<i64, AppError> {
        let row = NewAudit {
            ts: now_iso(),
            project_id,
            action: action.to_owned(),
            target: target.map(str::to_owned),
            params_hash: params_hash.map(str::to_owned),
            result: result.to_owned(),
            detail_json: Some(sanitize(&detail).to_string()),
        };
        let id = self
            .db
            .with_conn({
                let row = row.clone();
                move |c| AuditRepo::insert(c, &row)
            })
            .await?;
        let line = json!({
            "ts": row.ts,
            "project_id": row.project_id,
            "action": row.action,
            "target": row.target,
            "params_hash": row.params_hash,
            "result": row.result,
            "detail": sanitize(&detail),
        });
        let file = self.file.clone();
        if let Err(e) = spawn_blocking(move || append_jsonl(&file, &line)).await {
            tracing::warn!(error = %e, "audit jsonl append failed");
        }
        Ok(id)
    }

    pub async fn list(&self, project_id: Option<i64>, limit: usize) -> Result<Vec<AuditRow>, AppError> {
        self.db
            .with_conn(move |c| AuditRepo::list(c, project_id, limit))
            .await
    }

    /// 筛选 + 键集翻页（M6 审计查看器）：调用方多取一条判断是否还有更早的记录。
    pub async fn list_page(&self, query: AuditQuery, limit: usize) -> Result<Vec<AuditRow>, AppError> {
        self.db
            .with_conn(move |c| AuditRepo::list_page(c, &query, limit))
            .await
    }

    pub fn file(&self) -> &Path {
        &self.file
    }
}

fn append_jsonl(path: &Path, entry: &Value) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    let mut line = entry.to_string();
    line.push('\n');
    file.write_all(line.as_bytes())
}

/// 递归脱敏：敏感键的值替换为 `***`（布尔 / null 不含信息，原样保留——如 `api_key_set: true`）。
pub fn sanitize(v: &Value) -> Value {
    match v {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let key: String = k
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric())
                        .collect::<String>()
                        .to_ascii_lowercase();
                    if SENSITIVE.iter().any(|s| key.contains(s)) && !(v.is_boolean() || v.is_null()) {
                        (k.clone(), Value::String("***".into()))
                    } else {
                        (k.clone(), sanitize(v))
                    }
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(sanitize).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn record_writes_table_and_jsonl() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("bossagent.db")).unwrap();
        db.with_conn_blocking(|c| {
            crate::storage::repos::projects::ProjectRepo::insert(c, "p", "projects/p_1", "{}", "t")
        })
        .unwrap();
        let audit = AuditService::new(db, &dir.path().join("logs")).unwrap();
        let id = audit
            .record(
                "confirmation.approve",
                Some("ticket-1"),
                Some(1),
                Some("abc"),
                "ok",
                json!({"apiKey": "sk-123", "nested": {"cookie": "x", "keep": 1}, "api_key_set": true}),
            )
            .await
            .unwrap();
        assert_eq!(id, 1);
        let text = std::fs::read_to_string(audit.file()).unwrap();
        assert!(text.contains("\"apiKey\":\"***\""));
        assert!(text.contains("\"cookie\":\"***\""));
        assert!(text.contains("\"keep\":1"));
        assert!(text.contains("\"api_key_set\":true"));
        assert!(!text.contains("sk-123"));
        let rows = audit.list(Some(1), 10).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].action, "confirmation.approve");
    }
}
