//! 「从我的 Pi 配置导入」（ADR-031；PRD F-09-02）：只读用户自己的 Pi 目录（缺省 `~/.pi/agent`）里的
//! `models.json` 与 `auth.json`，把选中的 provider 节点原样复制进自管 `<HOME>/agent/pi/models.json`。
//!
//! - 源目录只读；从不写自管 `auth.json`（ADR-021：Key 只落 `models.json`）；从不写用户目录。
//! - 凭据按 Pi 1.6 的解析次序分类（`dist/core/provider-composer.js` 的 `composeApiKeyAuth`）：`auth.json` 的存储
//!   凭据优先，其次才是 `models.json` 的 `apiKey`。字面量原样复制；`$NAME` / `${NAME}` 模板用当前进程环境解析成
//!   字面量再写入（自管 Pi 的环境是白名单，模板原样复制过去解析不到）；`!command` 原样复制（用户的意图就是
//!   不把 Key 落盘）；OAuth 登录会话不可复制。
//! - 预览与审计只出现打码值与 provider id。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::models::{self, BUILTIN_PROVIDERS};
use crate::config::Paths;
use crate::error::AppError;

/// 进程环境查找（测试注入；REST 用 `std::env::var_os`）。凭据自带的 `env` 对象优先于它（Pi `resolveEnvConfigValue`）。
pub type EnvLookup<'a> = &'a dyn Fn(&str) -> Option<String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// `~/.pi/agent`
    Default,
    /// 请求体指定的目录
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Credential {
    /// 字面量 Key，原样复制
    Literal,
    /// `$NAME` / `${NAME}` 模板：导入时解析成字面量
    Env,
    /// `!command`：原样复制，不执行
    Command,
    /// OAuth 登录会话（`auth.json`）：不可复制
    Oauth,
    /// 源里没有任何凭据
    None,
}

/// 不可导入的原因（前端按键名本地化）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// provider id 不符合表单规则（字母、数字、`_`、`-`，1–64 个字符）
    InvalidId,
    /// 源 `models.json` 里该 provider 的节点不是对象
    InvalidNode,
    /// OAuth 登录会话不可复制：请在模型表单改用 API Key
    OauthLogin,
    /// 内置 provider 在源里没有任何可复制的 Key
    BuiltinNoKey,
    /// 自定义 provider 只在 `auth.json` 里有 Key、没有 `models.json` 节点（缺 `baseUrl` / `api`）
    CustomNoNode,
    /// 模板引用的环境变量在当前进程里未设置
    EnvNotSet,
}

impl Refusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidId => "invalid_id",
            Self::InvalidNode => "invalid_node",
            Self::OauthLogin => "oauth_login",
            Self::BuiltinNoKey => "builtin_no_key",
            Self::CustomNoNode => "custom_no_node",
            Self::EnvNotSet => "env_not_set",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportCandidate {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api: Option<String>,
    pub builtin: bool,
    /// 源节点的 `models`（展示用，原样）
    pub models: Vec<Value>,
    pub credential: Credential,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_masked: Option<String>,
    /// 自管 `models.json` 里已有同 id 的 provider
    pub exists_here: bool,
    pub importable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<Refusal>,
    /// `refusal = EnvNotSet` 时未设置的变量名（总是输出，界面按数组读取）
    pub missing_env: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Preview {
    pub source_dir: String,
    pub source_kind: SourceKind,
    pub candidates: Vec<ImportCandidate>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Pick {
    #[serde(default)]
    pub id: String,
    /// 已存在时是否覆盖；`false` → 计为 skipped，不写文件
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Outcome {
    pub imported: Vec<String>,
    pub overwritten: Vec<String>,
    pub skipped: Vec<String>,
}

impl Outcome {
    pub fn written(&self) -> usize {
        self.imported.len() + self.overwritten.len()
    }
}

#[derive(Debug)]
pub struct Source {
    pub dir: PathBuf,
    pub kind: SourceKind,
}

/// 源目录：缺省 `~/.pi/agent`（Pi `getAgentDir` 的缺省值，刻意不看 `PI_CODING_AGENT_DIR`——自管 Pi 进程里它指向自管
/// 目录）；自定义目录必须已存在，且不能是自管目录本身。
pub fn resolve_source(paths: &Paths, custom: Option<&str>) -> Result<Source, AppError> {
    let Some(custom) = custom.map(str::trim).filter(|c| !c.is_empty()) else {
        let home = dirs::home_dir().ok_or_else(|| AppError::internal("无法确定用户主目录"))?;
        return Ok(Source { dir: home.join(".pi").join("agent"), kind: SourceKind::Default });
    };
    let dir = PathBuf::from(custom);
    if !dir.is_dir() {
        return Err(AppError::validation(format!("源目录不存在或不是目录：{custom}")));
    }
    if same_dir(&dir, &paths.agent_pi) {
        return Err(AppError::validation("源目录不能是 BossAgent 自管的 Pi 目录"));
    }
    Ok(Source { dir, kind: SourceKind::Custom })
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().to_lowercase();
    norm(a) == norm(b)
}

/// 源目录里与导入有关的内容：`models.json` 的 `providers` 与 `auth.json` 的凭据（两者都可缺省）。
struct SourceConfig {
    providers: Map<String, Value>,
    credentials: Map<String, Value>,
}

fn read_source(source: &Source) -> Result<SourceConfig, AppError> {
    let models_path = source.dir.join("models.json");
    let auth_path = source.dir.join("auth.json");
    if !models_path.exists() && !auth_path.exists() {
        return Err(AppError::validation("所选目录里没有 models.json 或 auth.json，不是 Pi 的配置目录"));
    }
    let mut providers = Map::new();
    if let Some(root) = read_json_object(&models_path)? {
        match root.get("providers") {
            None | Some(Value::Null) => {}
            Some(Value::Object(map)) => providers = map.clone(),
            Some(_) => return Err(AppError::validation("源 models.json 的 providers 必须是对象（可能是其它版本的 Pi）")),
        }
    }
    let credentials = read_json_object(&auth_path)?.unwrap_or_default();
    Ok(SourceConfig { providers, credentials })
}

/// 读一个 JSON 对象文件：不存在 → `None`；去掉 BOM；空白 → 空对象；非法 JSON / 不是对象 → VALIDATION。
fn read_json_object(path: &Path) -> Result<Option<Map<String, Value>>, AppError> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Ok(None);
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    if text.trim().is_empty() {
        return Ok(Some(Map::new()));
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let value: Value = serde_json::from_str(text).map_err(|e| AppError::validation(format!("{name} 不是合法 JSON：{e}")))?;
    match value {
        Value::Object(map) => Ok(Some(map)),
        _ => Err(AppError::validation(format!("{name} 必须是 JSON 对象"))),
    }
}

/// 凭据在源里的位置与形态（Pi 的解析次序：`auth.json` 存储凭据 → `models.json` 的 `apiKey`）。
enum RawCredential {
    None,
    Oauth,
    Key { value: String, env: Option<Map<String, Value>>, from_auth: bool },
}

fn raw_credential(config: &SourceConfig, id: &str) -> RawCredential {
    if let Some(cred) = config.credentials.get(id) {
        match cred["type"].as_str() {
            Some("oauth") => return RawCredential::Oauth,
            // `api_key` 没有 `key` 的条目（Key 来自内置 provider 的环境变量）不算可复制的凭据，继续看 models.json
            Some("api_key") => {
                if let Some(key) = cred["key"].as_str().filter(|k| !k.trim().is_empty()) {
                    return RawCredential::Key { value: key.to_owned(), env: cred["env"].as_object().cloned(), from_auth: true };
                }
            }
            _ => {}
        }
    }
    match config.providers.get(id).and_then(|n| n.get("apiKey")).and_then(Value::as_str).filter(|k| !k.trim().is_empty()) {
        Some(key) => RawCredential::Key { value: key.to_owned(), env: None, from_auth: false },
        None => RawCredential::None,
    }
}

/// 一个候选的全部判定；预览与导入共用，保证两步看到的是同一份分类。
struct Assessed {
    candidate: ImportCandidate,
    /// 需要写进节点的字面量 `apiKey`（来自 `auth.json`，或模板解析后的值）
    key_to_write: Option<String>,
}

fn assess(config: &SourceConfig, id: &str, exists_here: bool, lookup: EnvLookup) -> Assessed {
    let node = config.providers.get(id);
    let mut candidate = ImportCandidate {
        id: id.to_owned(),
        name: node.and_then(|n| n["name"].as_str()).map(str::to_owned),
        base_url: node.and_then(|n| n["baseUrl"].as_str()).map(str::to_owned),
        api: node.and_then(|n| n["api"].as_str()).map(str::to_owned),
        builtin: BUILTIN_PROVIDERS.contains(&id),
        models: node.and_then(|n| n["models"].as_array()).cloned().unwrap_or_default(),
        credential: Credential::None,
        api_key_masked: None,
        exists_here,
        importable: true,
        refusal: None,
        missing_env: Vec::new(),
    };
    let refuse = |candidate: &mut ImportCandidate, refusal: Refusal| {
        candidate.importable = false;
        candidate.refusal = Some(refusal);
    };
    if !valid_id(id) {
        refuse(&mut candidate, Refusal::InvalidId);
        return Assessed { candidate, key_to_write: None };
    }
    if node.is_some_and(|n| !n.is_object()) {
        refuse(&mut candidate, Refusal::InvalidNode);
        return Assessed { candidate, key_to_write: None };
    }
    let mut key_to_write = None;
    match raw_credential(config, id) {
        RawCredential::None => {
            if candidate.builtin {
                refuse(&mut candidate, Refusal::BuiltinNoKey);
            }
        }
        RawCredential::Oauth => {
            candidate.credential = Credential::Oauth;
            refuse(&mut candidate, Refusal::OauthLogin);
        }
        RawCredential::Key { value, env, from_auth } => match parse_config_value(&value) {
            ConfigValue::Command(command) => {
                candidate.credential = Credential::Command;
                if from_auth {
                    key_to_write = Some(format!("!{command}"));
                }
            }
            ConfigValue::Template(parts) => {
                let uses_env = parts.iter().any(|p| matches!(p, TemplatePart::Env(_)));
                match resolve_template(&parts, env.as_ref(), lookup) {
                    Ok(resolved) => {
                        candidate.credential = if uses_env { Credential::Env } else { Credential::Literal };
                        candidate.api_key_masked = Some(models::mask_key(&resolved));
                        // auth.json 的 Key 要写进节点；模板解析出的字面量替换节点里的 `$NAME`
                        if from_auth || uses_env {
                            key_to_write = Some(resolved);
                        }
                    }
                    Err(missing) => {
                        candidate.credential = Credential::Env;
                        candidate.missing_env = missing;
                        refuse(&mut candidate, Refusal::EnvNotSet);
                    }
                }
            }
        },
    }
    // 自定义 provider 只在 auth.json 里有凭据、没有节点：缺 `baseUrl` / `api`，Pi 用不了
    if node.is_none() && !candidate.builtin {
        refuse(&mut candidate, Refusal::CustomNoNode);
    }
    Assessed { candidate, key_to_write }
}

/// 与设置页表单相同的 id 规则（`models::validate_input`）：导入后该 provider 要能继续用表单编辑。
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn candidate_ids(config: &SourceConfig) -> BTreeSet<&str> {
    config.providers.keys().chain(config.credentials.keys()).map(String::as_str).collect()
}

/// 预览：源里的全部 provider（`models.json` 节点 ∪ `auth.json` 凭据，按 id 排序）及其可导入性。只读。
pub fn preview(paths: &Paths, source: &Source, lookup: EnvLookup) -> Result<Preview, AppError> {
    let config = read_source(source)?;
    let here: BTreeSet<String> = models::read_raw(paths)?
        .get("providers")
        .and_then(|p| p.as_object())
        .map(|providers| providers.keys().cloned().collect())
        .unwrap_or_default();
    let candidates = candidate_ids(&config)
        .into_iter()
        .map(|id| assess(&config, id, here.contains(id), lookup).candidate)
        .collect();
    Ok(Preview { source_dir: source.dir.display().to_string(), source_kind: source.kind, candidates })
}

/// 导入：全部校验通过后，在一次锁持有期内把选中的节点写入自管 `models.json`。
/// 已存在且 `overwrite = false` 的计为 skipped；一个都不可导入时不写文件。
pub fn apply(paths: &Paths, source: &Source, picks: &[Pick], lookup: EnvLookup) -> Result<Outcome, AppError> {
    if picks.is_empty() {
        return Err(AppError::validation("请至少选择一个 provider"));
    }
    let mut seen = BTreeSet::new();
    if picks.iter().any(|p| !seen.insert(p.id.as_str())) {
        return Err(AppError::validation("picks 里有重复的 provider"));
    }
    let config = read_source(source)?;
    let _guard = models::lock_models_json()?;
    let mut root = models::read_raw(paths)?;
    let mut outcome = Outcome::default();
    {
        let providers = root
            .entry("providers")
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or_else(|| AppError::validation("models.json 的 providers 必须是对象"))?;
        let mut staged = Vec::new();
        for pick in picks {
            let assessed = assess(&config, &pick.id, providers.contains_key(&pick.id), lookup);
            if let Some(refusal) = assessed.candidate.refusal {
                return Err(AppError::validation(format!("provider {} 不可导入：{}", pick.id, refusal.code())));
            }
            if assessed.candidate.exists_here && !pick.overwrite {
                outcome.skipped.push(pick.id.clone());
                continue;
            }
            let mut entry = match config.providers.get(&pick.id) {
                Some(Value::Object(map)) => map.clone(),
                // 只在 auth.json 里有凭据的内置 provider：节点只需要 apiKey
                None if BUILTIN_PROVIDERS.contains(&pick.id.as_str()) => Map::new(),
                Some(_) => return Err(AppError::validation(format!("源 models.json 里 provider {} 的节点不是对象", pick.id))),
                None => return Err(AppError::internal(format!("provider {} 没有 models.json 节点", pick.id))),
            };
            if let Some(key) = assessed.key_to_write {
                entry.insert("apiKey".into(), Value::String(key));
            }
            staged.push((pick.id.clone(), Value::Object(entry), assessed.candidate.exists_here));
        }
        for (id, node, existed) in staged {
            providers.insert(id.clone(), node);
            if existed {
                outcome.overwritten.push(id);
            } else {
                outcome.imported.push(id);
            }
        }
    }
    if outcome.written() > 0 {
        models::write_root(paths, &root)?;
    }
    Ok(outcome)
}

/* ---------- Pi `resolve-config-value.js` 的模板语法 ---------- */

/// `!command`，或由字面量与 `$NAME` / `${NAME}` 组成的模板。
enum ConfigValue {
    Command(String),
    Template(Vec<TemplatePart>),
}

enum TemplatePart {
    Literal(String),
    Env(String),
}

fn parse_config_value(value: &str) -> ConfigValue {
    match value.strip_prefix('!') {
        Some(command) => ConfigValue::Command(command.to_owned()),
        None => ConfigValue::Template(parse_template(value)),
    }
}

/// `$$` → `$`、`$!` → `!`；`${NAME}`（NAME 须为合法变量名）与 `$NAME` 前缀是变量引用；其余（含落单的 `$`）是字面量。
fn parse_template(value: &str) -> Vec<TemplatePart> {
    let chars: Vec<char> = value.chars().collect();
    let mut parts = Vec::new();
    let mut literal = String::new();
    let flush = |literal: &mut String, parts: &mut Vec<TemplatePart>| {
        if !literal.is_empty() {
            parts.push(TemplatePart::Literal(std::mem::take(literal)));
        }
    };
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '$' {
            literal.push(chars[i]);
            i += 1;
            continue;
        }
        match chars.get(i + 1) {
            Some('$') | Some('!') => {
                literal.push(chars[i + 1]);
                i += 2;
            }
            Some('{') => match chars[i + 2..].iter().position(|c| *c == '}') {
                Some(offset) => {
                    let end = i + 2 + offset;
                    let name: String = chars[i + 2..end].iter().collect();
                    if is_env_name(&name) {
                        flush(&mut literal, &mut parts);
                        parts.push(TemplatePart::Env(name));
                    } else {
                        literal.extend(&chars[i..=end]);
                    }
                    i = end + 1;
                }
                None => {
                    literal.push('$');
                    i += 1;
                }
            },
            _ => {
                let mut end = i + 1;
                while end < chars.len() && is_env_name_char(chars[end], end == i + 1) {
                    end += 1;
                }
                if end > i + 1 {
                    flush(&mut literal, &mut parts);
                    parts.push(TemplatePart::Env(chars[i + 1..end].iter().collect()));
                    i = end;
                } else {
                    literal.push('$');
                    i += 1;
                }
            }
        }
    }
    flush(&mut literal, &mut parts);
    parts
}

fn is_env_name_char(c: char, first: bool) -> bool {
    c == '_' || c.is_ascii_alphabetic() || (!first && c.is_ascii_digit())
}

fn is_env_name(name: &str) -> bool {
    !name.is_empty() && name.chars().enumerate().all(|(index, c)| is_env_name_char(c, index == 0))
}

/// 解析模板：凭据自带的 `env` 对象优先，其次进程环境；任一变量缺失即失败并返回缺失的变量名。
/// 与 Pi 一致，空字符串视为未设置。
fn resolve_template(parts: &[TemplatePart], env: Option<&Map<String, Value>>, lookup: EnvLookup) -> Result<String, Vec<String>> {
    let mut out = String::new();
    let mut missing = Vec::new();
    for part in parts {
        match part {
            TemplatePart::Literal(text) => out.push_str(text),
            TemplatePart::Env(name) => {
                let value = env
                    .and_then(|env| env.get(name))
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
                    .or_else(|| lookup(name));
                match value {
                    Some(value) => out.push_str(&value),
                    None => missing.push(name.clone()),
                }
            }
        }
    }
    if missing.is_empty() {
        Ok(out)
    } else {
        Err(missing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NO_ENV: fn(&str) -> Option<String> = |_| None;

    struct Fixture {
        dir: tempfile::TempDir,
        paths: Paths,
        source: Source,
    }

    /// 临时 BOSSAGENT_HOME + 临时源目录（绝不触碰真实 `~/.pi/agent`）。
    fn fixture(source_models: Option<&str>, source_auth: Option<&str>) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path(), dir.path().join("res"));
        std::fs::create_dir_all(&paths.agent_pi).unwrap();
        let source_dir = dir.path().join("user-pi");
        std::fs::create_dir_all(&source_dir).unwrap();
        if let Some(text) = source_models {
            std::fs::write(source_dir.join("models.json"), text).unwrap();
        }
        if let Some(text) = source_auth {
            std::fs::write(source_dir.join("auth.json"), text).unwrap();
        }
        let source = Source { dir: source_dir, kind: SourceKind::Custom };
        Fixture { dir, paths, source }
    }

    fn pick(id: &str, overwrite: bool) -> Pick {
        Pick { id: id.into(), overwrite }
    }

    fn candidate<'a>(preview: &'a Preview, id: &str) -> &'a ImportCandidate {
        preview.candidates.iter().find(|c| c.id == id).unwrap_or_else(|| panic!("{id} missing: {:?}", preview.candidates))
    }

    /// 把解析结果压成可比较的序列：`("lit", 字面量)` / `("env", 变量名)`。
    fn shape(parts: &[TemplatePart]) -> Vec<(&'static str, String)> {
        parts.iter().map(|p| match p { TemplatePart::Literal(s) => ("lit", s.clone()), TemplatePart::Env(name) => ("env", name.clone()) }).collect()
    }

    #[test]
    fn template_parser_matches_pi() {
        // `$$` → `$`、`$!` → `!`；`${bad name}` 不是合法变量名 → 原样；`$3x` 与落单的 `$` → 原样
        assert_eq!(shape(&parse_template("sk-$KEY-${KEY_2}-$$-$!-$-${bad name}-$3x-plain")), [
            ("lit", "sk-".into()),
            ("env", "KEY".into()),
            ("lit", "-".into()),
            ("env", "KEY_2".into()),
            ("lit", "-$-!-$-${bad name}-$3x-plain".into()),
        ]);
        assert_eq!(shape(&parse_template("prefix-$A/x${B}_$")), [
            ("lit", "prefix-".into()),
            ("env", "A".into()),
            ("lit", "/x".into()),
            ("env", "B".into()),
            ("lit", "_$".into()),
        ]);
        assert!(shape(&parse_template("")).is_empty());
        assert!(matches!(parse_config_value("!op read x"), ConfigValue::Command(command) if command == "op read x"));

        // 凭据自带的 env 对象优先于进程环境；空字符串按 Pi 的 `||` 语义视为未设置
        let env = json!({ "A": "from-map", "B": "" }).as_object().unwrap().clone();
        let resolved = resolve_template(&parse_template("$A/$B"), Some(&env), &|name| (name == "B").then(|| "from-process".to_owned())).unwrap();
        assert_eq!(resolved, "from-map/from-process");
        // 任一变量缺失即失败，并报出全部缺失的变量名
        let partial = resolve_template(&parse_template("${A}/$B"), None, &|name| (name == "A").then(|| "a".to_owned()));
        assert_eq!(partial, Err(vec!["B".to_owned()]));
        let none = resolve_template(&parse_template("${A}$B"), None, &NO_ENV);
        assert_eq!(none, Err(vec!["A".to_owned(), "B".to_owned()]));
        assert_eq!(resolve_template(&parse_template("plain-$$"), None, &NO_ENV).unwrap(), "plain-$");
    }

    #[test]
    fn preview_classifies_credentials_in_pi_order() {
        let f = fixture(
            Some(
                r#"{"$schema":"https://pi.dev/schemas/models.schema.json","providers":{
                    "anthropic":{"apiKey":"sk-ant-literal-wxyz","modelOverrides":{"claude-x":{"name":"X"}}},
                    "openai":{"baseUrl":"https://api.openai.com/v1","models":[{"id":"gpt-x","name":"GPT X"}]},
                    "groq":{"apiKey":"${GROQ_API_KEY}"},
                    "xai":{"apiKey":"$XAI_API_KEY"},
                    "mistral":{"modelOverrides":{}},
                    "ollama":{"baseUrl":"http://127.0.0.1:11434/v1","api":"openai-completions","models":[{"id":"llama"}]},
                    "secret-mgr":{"baseUrl":"https://proxy.example.com/v1","api":"openai-completions","apiKey":"!op read 'proxy'"},
                    "has space":{"apiKey":"k"}
                }}"#,
            ),
            Some(r#"{"openai":{"type":"api_key","key":"sk-openai-from-auth-9999"},"google":{"type":"oauth","access":"a","refresh":"r","expires":1},"groq":{"type":"api_key"}}"#),
        );
        models::upsert_provider(&f.paths, &models::ProviderInput { id: "anthropic".into(), api_key: Some("sk-old".into()), ..Default::default() }).unwrap();
        let lookup = |name: &str| (name == "GROQ_API_KEY").then(|| "gsk-from-env-4242".to_owned());
        let view = preview(&f.paths, &f.source, &lookup).unwrap();
        assert_eq!((view.source_kind, view.source_dir.as_str()), (SourceKind::Custom, f.source.dir.display().to_string().as_str()));
        let ids: Vec<&str> = view.candidates.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["anthropic", "google", "groq", "has space", "mistral", "ollama", "openai", "secret-mgr", "xai"]);

        let anthropic = candidate(&view, "anthropic");
        assert_eq!(anthropic.credential, Credential::Literal);
        assert_eq!(anthropic.api_key_masked.as_deref(), Some("••••wxyz"));
        assert!(anthropic.exists_here && anthropic.importable && anthropic.refusal.is_none());

        // auth.json 的字面量优先于节点；节点里没有 Key 时凭据仍来自 auth.json
        let openai = candidate(&view, "openai");
        assert_eq!(openai.credential, Credential::Literal);
        assert_eq!(openai.api_key_masked.as_deref(), Some("••••9999"));
        assert!(!openai.exists_here && openai.builtin && openai.importable);
        assert_eq!(openai.base_url.as_deref(), Some("https://api.openai.com/v1"));
        assert_eq!(openai.models[0]["id"], "gpt-x");

        let groq = candidate(&view, "groq");
        assert_eq!((groq.credential, groq.importable), (Credential::Env, true));
        assert_eq!(groq.api_key_masked.as_deref(), Some("••••4242"), "模板已用当前环境解析");
        let xai = candidate(&view, "xai");
        assert_eq!((xai.credential, xai.importable, xai.refusal), (Credential::Env, false, Some(Refusal::EnvNotSet)));
        assert_eq!(xai.missing_env, ["XAI_API_KEY"]);
        assert!(xai.api_key_masked.is_none());

        let google = candidate(&view, "google");
        assert_eq!((google.credential, google.refusal), (Credential::Oauth, Some(Refusal::OauthLogin)));
        let mistral = candidate(&view, "mistral");
        assert_eq!((mistral.credential, mistral.refusal), (Credential::None, Some(Refusal::BuiltinNoKey)));
        let ollama = candidate(&view, "ollama");
        assert_eq!((ollama.credential, ollama.importable), (Credential::None, true), "自定义本地服务无 Key 也可导入");
        let secret = candidate(&view, "secret-mgr");
        assert_eq!((secret.credential, secret.importable, secret.api_key_masked.as_deref()), (Credential::Command, true, None));
        let bad = candidate(&view, "has space");
        assert_eq!((bad.refusal, bad.importable), (Some(Refusal::InvalidId), false));

        // 响应里没有任何 Key 明文
        let text = serde_json::to_string(&view).unwrap();
        for secret in ["sk-ant-literal", "sk-openai-from-auth", "gsk-from-env", "op read"] {
            assert!(!text.contains(secret), "{secret} must not leak: {text}");
        }
    }

    #[test]
    fn apply_copies_nodes_resolves_env_and_never_writes_auth_json() {
        let f = fixture(
            Some(
                r#"{"providers":{
                    "anthropic":{"apiKey":"sk-ant-wxyz","headers":{"X-A":"1"}},
                    "openai":{"baseUrl":"https://api.openai.com/v1","models":[{"id":"gpt-x","contextWindow":1000}]},
                    "groq":{"apiKey":"${GROQ_API_KEY}"},
                    "ollama":{"baseUrl":"http://127.0.0.1:11434/v1","api":"openai-completions"},
                    "proxy-only-auth":{"apiKey":"$IGNORED"}
                }}"#,
            ),
            Some(r#"{"openai":{"type":"api_key","key":"sk-openai-9999"},"proxy-only-auth":{"type":"api_key","key":"sk-proxy-7777"}}"#),
        );
        models::upsert_provider(&f.paths, &models::ProviderInput { id: "anthropic".into(), api_key: Some("sk-old".into()), ..Default::default() }).unwrap();
        let before = std::fs::read(f.source.dir.join("models.json")).unwrap();
        let lookup = |name: &str| (name == "GROQ_API_KEY").then(|| "gsk-42".to_owned());

        // 已存在 + 不覆盖 → skipped，不写文件
        let outcome = apply(&f.paths, &f.source, &[pick("anthropic", false)], &lookup).unwrap();
        assert_eq!(outcome, Outcome { skipped: vec!["anthropic".into()], ..Default::default() });
        assert_eq!(models::read_raw(&f.paths).unwrap()["providers"]["anthropic"]["apiKey"], "sk-old");

        let outcome = apply(&f.paths, &f.source, &[pick("anthropic", true), pick("openai", false), pick("groq", false), pick("ollama", false), pick("proxy-only-auth", false)], &lookup).unwrap();
        assert_eq!(outcome, Outcome {
            imported: vec!["openai".into(), "groq".into(), "ollama".into(), "proxy-only-auth".into()],
            overwritten: vec!["anthropic".into()],
            skipped: vec![],
        });
        let raw = models::read_raw(&f.paths).unwrap();
        let providers = &raw["providers"];
        assert_eq!(providers["anthropic"]["apiKey"], "sk-ant-wxyz", "节点原样覆盖");
        assert_eq!(providers["anthropic"]["headers"]["X-A"], "1");
        assert_eq!(providers["openai"]["apiKey"], "sk-openai-9999", "auth.json 的凭据写进节点");
        assert_eq!(providers["openai"]["baseUrl"], "https://api.openai.com/v1");
        assert_eq!(providers["openai"]["models"][0]["contextWindow"], 1000, "模型级字段保留");
        assert_eq!(providers["groq"]["apiKey"], "gsk-42", "模板解析成字面量");
        assert_eq!(providers["ollama"]["api"], "openai-completions");
        assert_eq!(providers["proxy-only-auth"]["apiKey"], "sk-proxy-7777", "auth.json 凭据优先于节点里的 $IGNORED");
        assert!(!f.paths.agent_pi.join("auth.json").exists(), "从不写自管 auth.json");
        assert_eq!(std::fs::read(f.source.dir.join("models.json")).unwrap(), before, "源目录只读");

        // 空的 / 重复的 / 未知的 / 不可导入的 → VALIDATION，文件不变
        let before_raw = models::read_raw(&f.paths).unwrap();
        for picks in [
            vec![],
            vec![pick("openai", false), pick("openai", true)],
            vec![pick("nope", false)],
            vec![pick("openai", false), pick("xai", false)],
        ] {
            let err = apply(&f.paths, &f.source, &picks, &lookup).unwrap_err();
            assert!(err.message.contains("provider") || err.message.contains("picks") || err.message.contains("选择"), "{err:?}");
        }
        assert_eq!(models::read_raw(&f.paths).unwrap(), before_raw);
    }

    #[test]
    fn source_validation_rules() {
        let f = fixture(Some(r#"{"providers":{"openai":{}}}"#), None);
        // 自管目录本身不能当源
        let err = resolve_source(&f.paths, Some(&f.paths.agent_pi.display().to_string())).unwrap_err();
        assert!(err.message.contains("自管"), "{err:?}");
        // 不存在的目录
        let err = resolve_source(&f.paths, Some(&f.dir.path().join("missing").display().to_string())).unwrap_err();
        assert!(err.message.contains("不存在"), "{err:?}");
        // 没有 models.json / auth.json 的目录
        std::fs::create_dir_all(f.dir.path().join("empty")).unwrap();
        let empty = Source { dir: f.dir.path().join("empty"), kind: SourceKind::Custom };
        assert!(preview(&f.paths, &empty, &NO_ENV).unwrap_err().message.contains("不是 Pi 的配置目录"));
        // 缺省源 = ~/.pi/agent
        let default = resolve_source(&f.paths, Some("   ")).unwrap();
        assert_eq!(default.kind, SourceKind::Default);
        assert!(default.dir.ends_with(".pi/agent"), "{}", default.dir.display());
        // providers 不是对象 / 非法 JSON / auth.json 不是对象
        for (models_text, auth_text) in [(Some("{\"providers\":[]}"), None), (Some("{not json"), None), (None, Some("[1,2]"))] {
            let g = fixture(models_text, auth_text);
            assert!(preview(&g.paths, &g.source, &NO_ENV).is_err(), "{models_text:?} / {auth_text:?}");
        }
        // 只有 auth.json 的内置 provider → 可导入，节点只含 apiKey；自定义 id 只有 Key 没有节点 → CustomNoNode
        let h = fixture(None, Some(r#"{"deepseek":{"type":"api_key","key":"sk-ds-1"},"my-proxy":{"type":"api_key","key":"k"}}"#));
        let view = preview(&h.paths, &h.source, &NO_ENV).unwrap();
        assert!(candidate(&view, "deepseek").importable);
        assert_eq!(candidate(&view, "my-proxy").refusal, Some(Refusal::CustomNoNode));
        assert!(apply(&h.paths, &h.source, &[pick("my-proxy", false)], &NO_ENV).is_err());
        let outcome = apply(&h.paths, &h.source, &[pick("deepseek", false)], &NO_ENV).unwrap();
        assert_eq!(outcome.imported, ["deepseek"]);
        assert_eq!(models::read_raw(&h.paths).unwrap()["providers"]["deepseek"], json!({"apiKey": "sk-ds-1"}));
        // BOM 与空白文件
        let i = fixture(Some("\u{feff}  "), Some("\u{feff}{\"openai\":{\"type\":\"api_key\",\"key\":\"sk-bom-4321\"}}"));
        let view = preview(&i.paths, &i.source, &NO_ENV).unwrap();
        assert_eq!(candidate(&view, "openai").api_key_masked.as_deref(), Some("••••4321"));
        // 节点不是对象
        let j = fixture(Some(r#"{"providers":{"openai":"oops"}}"#), None);
        let view = preview(&j.paths, &j.source, &NO_ENV).unwrap();
        assert_eq!(candidate(&view, "openai").refusal, Some(Refusal::InvalidNode));
    }
}
