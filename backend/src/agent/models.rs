//! 模型配置文件（ADR-021）：`<HOME>/agent/pi/models.json` 读写；API Key 只落该文件。
//!
//! Pi 1.6.0 `models.json`：`providers` 是**对象**（键为 provider id）；内置 provider id（anthropic / openai /
//! google / openrouter…）只覆盖传入字段，自定义 provider 需 `baseUrl` + `api`；`apiKey` 可为字面值 / `$ENV` / `!command`。
//! Pi 无热重载，写后必须重启。Key 不进 DB / 日志 / 审计 / 响应：对外只暴露 `api_key_set` 与掩码。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::config::Paths;
use crate::error::AppError;

pub const BUILTIN_PROVIDERS: &[&str] = &["anthropic", "openai", "google", "openrouter", "groq", "xai", "mistral", "cerebras", "deepseek"];

/// models.json 的读-改-写必须在同一进程内串行，避免互相覆盖其他线程的更新。
static MODELS_JSON_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 设置页表单提交的一组 provider 配置。
#[derive(Debug, Clone, Default)]
pub struct ProviderInput {
    pub id: String,
    pub api_key: Option<String>,
    /// `true` 删除已保存的 Key；与 `api_key` 互斥。
    pub clear_api_key: bool,
    pub base_url: Option<String>,
    pub api: Option<String>,
    /// `[{id, name?}]`；为空数组时清空 provider 的自定义模型列表（内置 provider 的内置模型不受影响）。
    pub models: Vec<(String, Option<String>)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderView {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api: Option<String>,
    pub builtin: bool,
    pub api_key_set: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_masked: Option<String>,
    pub models: Vec<Value>,
}

pub fn models_json_path(paths: &Paths) -> PathBuf {
    paths.agent_pi.join("models.json")
}

/// 读取整个文件；不存在或为空 → 空对象。`providers` 不是对象 → VALIDATION。
pub fn read_raw(paths: &Paths) -> Result<Map<String, Value>, AppError> {
    let path = models_json_path(paths);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Ok(Map::new());
    };
    if raw.trim().is_empty() {
        return Ok(Map::new());
    }
    let mut root: Value = serde_json::from_str(&raw)
        .map_err(|e| AppError::validation(format!("{} 不是合法 JSON：{e}", path.display())))?;
    if root.get("providers").is_some_and(|p| !p.is_object()) {
        return Err(AppError::validation("models.json 的 providers 必须是对象"));
    }
    Ok(root.as_object_mut().map(std::mem::take).unwrap_or_default())
}

/// 校验表单输入：id 仅 `[A-Za-z0-9_-]`、非内置 provider 必须给 `baseUrl` + `api`。
pub fn validate_input(input: &ProviderInput) -> Result<(), AppError> {
    let id_ok = !input.id.is_empty()
        && input.id.len() <= 64
        && input.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !id_ok {
        return Err(AppError::validation("provider id 只能包含字母、数字、_ 与 -（1–64 个字符）"));
    }
    if input.clear_api_key && input.api_key.is_some() {
        return Err(AppError::validation("api_key 与 clear_api_key 不能同时设置"));
    }
    if input.api_key.as_deref().is_some_and(|k| k.trim().is_empty() || k.contains(['\r', '\n'])) {
        return Err(AppError::validation("api_key 不能为空或包含换行"));
    }
    let builtin = BUILTIN_PROVIDERS.contains(&input.id.as_str());
    if !builtin {
        let base_url = input.base_url.as_deref().unwrap_or_default().trim();
        if base_url.is_empty() {
            return Err(AppError::validation("自定义 provider 必须填写 baseUrl"));
        }
        if !(base_url.starts_with("https://") || base_url.starts_with("http://")) {
            return Err(AppError::validation("baseUrl 必须以 http:// 或 https:// 开头"));
        }
        if input.api.as_deref().unwrap_or_default().trim().is_empty() {
            return Err(AppError::validation("自定义 provider 必须选择 api 类型"));
        }
    }
    if input.models.iter().any(|(id, _)| id.trim().is_empty()) {
        return Err(AppError::validation("模型 id 不能为空"));
    }
    Ok(())
}

/// models.json 的读-改-写锁：表单写入与「从我的 Pi 配置导入」（ADR-031，一次写多个 provider）共用。
pub(crate) fn lock_models_json() -> Result<std::sync::MutexGuard<'static, ()>, AppError> {
    MODELS_JSON_WRITE_LOCK.lock().map_err(|_| AppError::internal("models.json 写锁已中毒"))
}

/// 整文件原子写入（调用方须持有 [`lock_models_json`]）。
pub(crate) fn write_root(paths: &Paths, root: &Map<String, Value>) -> Result<(), AppError> {
    let text = serde_json::to_string_pretty(root).map_err(|e| AppError::internal(e.to_string()))? + "\n";
    atomic_write(&models_json_path(paths), text.as_bytes())
}

/// 写入 / 更新一个 provider：保留文件中其他 provider 与该 provider 未触及的字段（`name` / `headers` / `compat` …）。
/// 文件位于用户目录下（继承当前用户的 ACL）；写入为整文件原子替换。
pub fn upsert_provider(paths: &Paths, input: &ProviderInput) -> Result<(), AppError> {
    validate_input(input)?;
    let _guard = lock_models_json()?;
    let mut root = read_raw(paths)?;
    let providers = root
        .entry("providers")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| AppError::validation("models.json 的 providers 必须是对象"))?;
    let mut entry = providers
        .get(&input.id)
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    if input.clear_api_key {
        entry.remove("apiKey");
    } else if let Some(k) = &input.api_key {
        entry.insert("apiKey".into(), json!(k.trim()));
    }
    set_or_remove(&mut entry, "baseUrl", input.base_url.as_deref().map(str::trim));
    set_or_remove(&mut entry, "api", input.api.as_deref().map(str::trim));
    entry.insert(
        "models".into(),
        Value::Array(
            input
                .models
                .iter()
                .map(|(id, name)| match name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
                    Some(n) => json!({ "id": id.trim(), "name": n }),
                    None => json!({ "id": id.trim() }),
                })
                .collect(),
        ),
    );
    providers.insert(input.id.clone(), Value::Object(entry));

    write_root(paths, &root)
}

pub fn remove_provider(paths: &Paths, id: &str) -> Result<bool, AppError> {
    let _guard = lock_models_json()?;
    let mut root = read_raw(paths)?;
    let Some(providers) = root.get_mut("providers").and_then(|p| p.as_object_mut()) else {
        return Ok(false);
    };
    let removed = providers.remove(id).is_some();
    if removed {
        write_root(paths, &root)?;
    }
    Ok(removed)
}

/// 同目录临时文件 + persist 原子替换；任一步失败均不截断或删除旧文件。
fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), AppError> {
    let parent = path.parent().ok_or_else(|| AppError::internal("models.json 路径缺少父目录"))?;
    std::fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| AppError::from(e.error))?;
    Ok(())
}

/// 全部 provider 的脱敏视图（按 id 排序）。
pub fn list_providers(paths: &Paths) -> Result<Vec<ProviderView>, AppError> {
    let root = read_raw(paths)?;
    let mut items: Vec<ProviderView> = root
        .get("providers")
        .and_then(|p| p.as_object())
        .map(|providers| {
            providers
                .iter()
                .map(|(id, v)| ProviderView {
                    id: id.clone(),
                    name: v["name"].as_str().map(str::to_owned),
                    base_url: v["baseUrl"].as_str().map(str::to_owned),
                    api: v["api"].as_str().map(str::to_owned),
                    builtin: BUILTIN_PROVIDERS.contains(&id.as_str()),
                    api_key_set: v["apiKey"].as_str().is_some_and(|k| !k.trim().is_empty()),
                    api_key_masked: v["apiKey"].as_str().map(mask_key),
                    models: v["models"].as_array().cloned().unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default();
    items.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(items)
}

/// 掩码：只保留末 4 位；`$ENV` / `!command` 形式原样显示（本身不是密钥）。
pub fn mask_key(key: &str) -> String {
    let k = key.trim();
    if k.starts_with('$') || k.starts_with('!') {
        return k.to_owned();
    }
    let tail: String = k.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    format!("••••{tail}")
}

fn set_or_remove(entry: &mut Map<String, Value>, key: &str, value: Option<&str>) {
    match value.filter(|v| !v.is_empty()) {
        Some(v) => {
            entry.insert(key.to_owned(), json!(v));
        }
        None => {
            entry.remove(key);
        }
    }
}

/// 从 `Model` 对象（Pi `get_state.model` / `get_available_models[]`）提取 `provider/modelId`。
pub fn model_ref(model: &Value) -> Option<String> {
    let provider = model["provider"].as_str()?;
    let id = model["id"].as_str()?;
    Some(format!("{provider}/{id}"))
}

pub fn split_model_ref(r#ref: &str) -> Option<(&str, &str)> {
    let (provider, id) = r#ref.split_once('/')?;
    (!provider.is_empty() && !id.is_empty()).then_some((provider, id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_paths() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path(), dir.path().join("res"));
        std::fs::create_dir_all(&paths.agent_pi).unwrap();
        (dir, paths)
    }

    #[test]
    fn upsert_preserves_other_fields_and_masks_keys() {
        let (_dir, paths) = tmp_paths();
        std::fs::write(
            models_json_path(&paths),
            r#"{"$schema":"https://pi.dev/schemas/models.schema.json","providers":{"openai":{"apiKey":"sk-old","headers":{"x":"y"}}}}"#,
        )
        .unwrap();

        upsert_provider(
            &paths,
            &ProviderInput {
                id: "openai".into(),
                api_key: Some("sk-new-1234".into()),
                ..Default::default()
            },
        )
        .unwrap();
        upsert_provider(
            &paths,
            &ProviderInput {
                id: "my-proxy".into(),
                api_key: Some("$MY_KEY".into()),
                base_url: Some("https://proxy.example.com/v1".into()),
                api: Some("openai-completions".into()),
                models: vec![("m1".into(), None), ("m2".into(), Some("模型二".into()))],
                ..Default::default()
            },
        )
        .unwrap();

        let raw = read_raw(&paths).unwrap();
        assert_eq!(raw["$schema"], "https://pi.dev/schemas/models.schema.json", "顶层其他键保留");
        assert_eq!(raw["providers"]["openai"]["apiKey"], "sk-new-1234");
        assert_eq!(raw["providers"]["openai"]["headers"]["x"], "y", "provider 未触及字段保留");
        assert_eq!(raw["providers"]["my-proxy"]["baseUrl"], "https://proxy.example.com/v1");
        assert_eq!(raw["providers"]["my-proxy"]["models"][1]["name"], "模型二");

        let list = list_providers(&paths).unwrap();
        assert_eq!(list.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), vec!["my-proxy", "openai"]);
        let openai = &list[1];
        assert!(openai.builtin && openai.api_key_set);
        assert_eq!(openai.api_key_masked.as_deref(), Some("••••1234"));
        let my = &list[0];
        assert!(!my.builtin);
        assert_eq!(my.api_key_masked.as_deref(), Some("$MY_KEY"), "env 引用不是密钥，原样显示");

        assert!(remove_provider(&paths, "my-proxy").unwrap());
        assert!(!remove_provider(&paths, "nope").unwrap());
        upsert_provider(
            &paths,
            &ProviderInput { id: "openai".into(), clear_api_key: true, ..Default::default() },
        )
        .unwrap();
        assert!(read_raw(&paths).unwrap()["providers"]["openai"].get("apiKey").is_none());
    }

    #[test]
    fn concurrent_upserts_preserve_every_provider() {
        const THREADS: usize = 12;
        let (_dir, paths) = tmp_paths();
        let barrier = std::sync::Barrier::new(THREADS);

        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for i in 0..THREADS {
                let paths = &paths;
                let barrier = &barrier;
                handles.push(scope.spawn(move || {
                    barrier.wait();
                    upsert_provider(
                        paths,
                        &ProviderInput {
                            id: format!("provider-{i}"),
                            base_url: Some("https://proxy.example.com/v1".into()),
                            api: Some("openai-completions".into()),
                            models: vec![(format!("model-{i}"), None)],
                            ..Default::default()
                        },
                    )
                }));
            }
            for handle in handles {
                handle.join().unwrap().unwrap();
            }
        });

        let root = read_raw(&paths).unwrap();
        let providers = root["providers"].as_object().unwrap();
        assert_eq!(providers.len(), THREADS);
        for i in 0..THREADS {
            assert_eq!(providers[&format!("provider-{i}")]["models"][0]["id"], format!("model-{i}"));
        }
    }

    #[test]
    fn concurrent_upserts_and_removes_leave_complete_json() {
        const THREADS: usize = 8;
        let (_dir, paths) = tmp_paths();
        upsert_provider(
            &paths,
            &ProviderInput { id: "openai".into(), api_key: Some("$OPENAI_KEY".into()), ..Default::default() },
        )
        .unwrap();
        let barrier = std::sync::Barrier::new(THREADS);

        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for i in 0..THREADS {
                let paths = &paths;
                let barrier = &barrier;
                handles.push(scope.spawn(move || {
                    barrier.wait();
                    for round in 0..12 {
                        upsert_provider(
                            paths,
                            &ProviderInput {
                                id: "contested".into(),
                                base_url: Some("https://proxy.example.com/v1".into()),
                                api: Some("openai-completions".into()),
                                models: vec![(format!("model-{i}-{round}"), None)],
                                ..Default::default()
                            },
                        )?;
                        remove_provider(paths, "contested")?;
                    }
                    Ok::<(), AppError>(())
                }));
            }
            for handle in handles {
                handle.join().unwrap().unwrap();
            }
        });

        let root = read_raw(&paths).unwrap();
        assert!(root["providers"].is_object());
        assert_eq!(root["providers"]["openai"]["apiKey"], "$OPENAI_KEY");
        if let Some(contested) = root["providers"].get("contested") {
            assert_eq!(contested["baseUrl"], "https://proxy.example.com/v1");
            assert!(contested["models"][0]["id"].as_str().is_some_and(|id| id.starts_with("model-")));
        }
    }

    #[test]
    fn validation_rules() {
        let bad = ProviderInput { id: "has space".into(), ..Default::default() };
        assert!(validate_input(&bad).is_err());
        let no_url = ProviderInput { id: "custom".into(), api: Some("openai-completions".into()), ..Default::default() };
        assert!(validate_input(&no_url).is_err(), "自定义 provider 必须有 baseUrl");
        let builtin_ok = ProviderInput { id: "anthropic".into(), api_key: Some("k".into()), ..Default::default() };
        assert!(validate_input(&builtin_ok).is_ok(), "内置 provider 只需 Key");
        let both = ProviderInput { id: "anthropic".into(), api_key: Some("k".into()), clear_api_key: true, ..Default::default() };
        assert!(validate_input(&both).is_err());
        assert_eq!(split_model_ref("anthropic/claude-x"), Some(("anthropic", "claude-x")));
        assert_eq!(split_model_ref("nodslash"), None);
        assert_eq!(model_ref(&json!({"provider":"a","id":"b"})), Some("a/b".to_owned()));
        assert_eq!(mask_key("ab"), "••••ab");
    }
}
