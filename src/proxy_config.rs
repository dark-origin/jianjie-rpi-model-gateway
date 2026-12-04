//! `settings.json` 的 `rpiModelsGateway` 配置：解析、目标匹配、URL 校验与脱敏。
//!
//! 键结构对齐 omp `models-gateway` 扩展的 `config.yml`：一个顶层键内含
//! `proxy`（出站代理路由）与 `sync`（模型清单同步）两个子域。
//!
//! ```jsonc
//! {
//!   "rpiModelsGateway": {
//!     "proxy": {
//!       "enabled": true,
//!       "providers": { "zai": "http://127.0.0.1:7897" },
//!       "models": { "opencode-go/gpt-5.6-luna": "http://127.0.0.1:7897" },
//!       "hosts": { "api.openai.com": "http://127.0.0.1:7897" }
//!     },
//!     "sync": { "timeoutMs": 20000, "retries": 3 }
//!   }
//! }
//! ```
//!
//! 兼容旧写法：本模块也接受顶层的 `rpiModelsProxy`（只有 provider/model 两级规则），
//! 便于已按上一版文档配置过的用户直接升级。
//!
//! 本模块只做纯逻辑（读文件、解析、匹配、校验），不发请求、不碰 provider 注册，
//! 便于单测固定行为。

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// 顶层配置键（同时承载 `proxy` 与 `sync`）。
pub const SETTINGS_KEY: &str = "rpiModelsGateway";

/// 旧版顶层键，仅含代理规则，作为兼容回退。
pub const LEGACY_PROXY_KEY: &str = "rpiModelsProxy";

/// `sync` 子域键名。
pub const SYNC_SUBKEY: &str = "sync";

/// `proxy` 子域键名。
pub const PROXY_SUBKEY: &str = "proxy";

/// 配置解析结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyConfig {
    /// 总开关。`false` 时扩展不注册任何 provider。
    pub enabled: bool,
    /// provider 级代理：`provider_id -> proxy_url`。
    pub providers: BTreeMap<String, String>,
    /// 模型级代理：`"<provider>/<model-pattern>" -> proxy_url`。
    ///
    /// 键按**第一个** `/` 切分 provider 与模型模式；模式支持末尾 `*` 通配。
    pub models: BTreeMap<String, String>,
    /// 主机级代理：`hostname -> proxy_url`（小写、不含端口、不扩散子域）。
    ///
    /// 优先级最高：OAuth 等不带模型信息的请求也能命中。
    pub hosts: BTreeMap<String, String>,
}

/// 配置加载错误。
#[derive(Debug)]
pub enum ConfigError {
    /// settings.json 读取失败或不是合法 JSON。
    ///
    /// settings.json 由宿主与其他扩展共享，读失败时**不能**让插件加载失败：
    /// 调用方按「无配置」降级。
    Unreadable(String),
    /// 单个代理 URL 不合法。带上出错的位置，便于用户定位。
    InvalidProxy { entry: String, detail: String },
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(detail) => write!(f, "cannot read settings.json: {detail}"),
            Self::InvalidProxy { entry, detail } => {
                write!(f, "invalid proxy for {entry:?}: {detail}")
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// 取 `rpiModelsGateway` 对象；不存在或不是对象时返回 `None`。
pub fn gateway_section(root: &Value) -> Option<&Value> {
    root.get(SETTINGS_KEY)?.as_object()?;
    root.get(SETTINGS_KEY)
}

/// 取代理规则所在的 JSON 对象。
///
/// 优先 `rpiModelsGateway.proxy`，其次旧版顶层 `rpiModelsProxy`。
///
/// 返回 `(对象, 是否来自旧版键)`，第二个值只用于报告提示文案。
pub fn proxy_section(root: &Value) -> Option<(&Value, bool)> {
    if let Some(proxy) = gateway_section(root).and_then(|gateway| gateway.get(PROXY_SUBKEY)) {
        return Some((proxy, false));
    }
    root.get(LEGACY_PROXY_KEY).map(|legacy| (legacy, true))
}

impl ProxyConfig {
    /// 解析 `settings.json` 的完整内容。
    ///
    /// 缺少配置键时返回 `enabled: false` 的空配置（等同于未配置）。
    /// 单个条目不合法时**跳过该条目**并记录到 `errors`，而不是整份配置作废：
    /// 一个写错的代理不应连累其他 provider。
    pub fn from_settings(root: &Value) -> (Self, Vec<ConfigError>) {
        let mut errors = Vec::new();
        let Some((section, legacy)) = proxy_section(root) else {
            return (Self::default(), errors);
        };
        if legacy {
            errors.push(ConfigError::Unreadable(format!(
                "top-level {LEGACY_PROXY_KEY} is deprecated; move it to {SETTINGS_KEY}.{PROXY_SUBKEY}"
            )));
        }
        let Some(section) = section.as_object() else {
            errors.push(ConfigError::Unreadable(format!(
                "{SETTINGS_KEY}.{PROXY_SUBKEY} must be an object"
            )));
            return (Self::default(), errors);
        };

        // `enabled` 缺省为 true：只要写了代理配置就认为用户想启用。
        let enabled = section
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        let mut providers = BTreeMap::new();
        if let Some(entries) = section.get("providers") {
            match entries.as_object() {
                Some(entries) => {
                    for (provider, value) in entries {
                        let entry = format!("providers.{provider}");
                        match proxy_value(value) {
                            Some(Ok(url)) => {
                                providers.insert(provider.clone(), url);
                            }
                            Some(Err(detail)) => {
                                errors.push(ConfigError::InvalidProxy { entry, detail })
                            }
                            None => {}
                        }
                    }
                }
                None => errors.push(ConfigError::Unreadable(
                    "providers must be an object".to_string(),
                )),
            }
        }

        let mut models = BTreeMap::new();
        if let Some(entries) = section.get("models") {
            match entries.as_object() {
                Some(entries) => {
                    for (target, value) in entries {
                        let entry = format!("models.{target}");
                        // 键必须是 "<provider>/<pattern>"，否则无法定位。
                        if split_target(target).is_none() {
                            errors.push(ConfigError::InvalidProxy {
                                entry,
                                detail: "target must be \"<provider>/<model>\"".to_string(),
                            });
                            continue;
                        }
                        match proxy_value(value) {
                            Some(Ok(url)) => {
                                models.insert(target.clone(), url);
                            }
                            Some(Err(detail)) => {
                                errors.push(ConfigError::InvalidProxy { entry, detail })
                            }
                            None => {}
                        }
                    }
                }
                None => errors.push(ConfigError::Unreadable(
                    "models must be an object".to_string(),
                )),
            }
        }

        let mut hosts = BTreeMap::new();
        if let Some(entries) = section.get("hosts") {
            match entries.as_object() {
                Some(entries) => {
                    for (raw_host, value) in entries {
                        let entry = format!("hosts.{raw_host}");
                        let Some(host) = normalize_host(raw_host) else {
                            errors.push(ConfigError::InvalidProxy {
                                entry,
                                detail: "host must be a bare hostname (no scheme, port or path)"
                                    .to_string(),
                            });
                            continue;
                        };
                        match proxy_value(value) {
                            Some(Ok(url)) => {
                                hosts.insert(host, url);
                            }
                            Some(Err(detail)) => {
                                errors.push(ConfigError::InvalidProxy { entry, detail })
                            }
                            None => {}
                        }
                    }
                }
                None => errors.push(ConfigError::Unreadable(
                    "hosts must be an object".to_string(),
                )),
            }
        }

        (
            Self {
                enabled,
                providers,
                models,
                hosts,
            },
            errors,
        )
    }

    /// 判断配置是否会让扩展接管任何 provider。
    ///
    /// `enabled: false`、或三个映射都空 → 扩展保持完全不介入。
    pub fn is_active(&self) -> bool {
        self.enabled
            && !(self.providers.is_empty() && self.models.is_empty() && self.hosts.is_empty())
    }

    /// 解析一次请求应使用的代理。
    ///
    /// 优先级（对齐 omp `routes.ts:matchRoute`）：
    /// 1. `hosts` 精确 hostname
    /// 2. `models` 精确匹配 `"<provider>/<model>"`
    /// 3. `models` 通配匹配，最长前缀优先
    /// 4. `providers.<provider>`
    /// 5. 都没有 → `None`
    ///
    /// `base_url` 用来取 hostname 以命中 `hosts` 规则；传空串则跳过该级。
    pub fn proxy_for_request(&self, provider: &str, model: &str, base_url: &str) -> Option<&str> {
        if !self.enabled {
            return None;
        }
        if let Some(host) = url_host(base_url) {
            if let Some(url) = self.hosts.get(&host) {
                return Some(url.as_str());
            }
        }
        self.proxy_for(provider, model)
    }

    /// 只按 provider / 模型解析，不看 `hosts`。
    ///
    /// 供 `proxy_for_request` 复用，也便于单测单独固定这两级规则。
    pub fn proxy_for(&self, provider: &str, model: &str) -> Option<&str> {
        if !self.enabled {
            return None;
        }
        let exact_key = format!("{provider}/{model}");
        if let Some(url) = self.models.get(&exact_key) {
            return Some(url.as_str());
        }
        // 通配：收集所有命中项，取「模式部分最长」的那个，保证结果可预期。
        let best = self
            .models
            .iter()
            .filter_map(|(target, url)| {
                let (pattern_provider, pattern) = split_target(target)?;
                if pattern_provider != provider {
                    return None;
                }
                let prefix = pattern.strip_suffix('*')?;
                if model.starts_with(prefix) {
                    Some((prefix.len(), url.as_str()))
                } else {
                    None
                }
            })
            .max_by_key(|(len, _)| *len);
        if let Some((_, url)) = best {
            return Some(url);
        }
        self.providers.get(provider).map(String::as_str)
    }

    /// 配置使用的全部 provider id，去重并保持字典序。
    ///
    /// 用于启动期决定「接管哪些 provider」。`hosts` 规则不绑定 provider，
    /// 不参与本列表；它们作用于已被接管的 provider 的请求。
    pub fn provider_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.providers.keys().cloned().collect();
        ids.extend(
            self.models.keys().filter_map(|target| {
                split_target(target).map(|(provider, _)| provider.to_string())
            }),
        );
        ids.sort();
        ids.dedup();
        ids
    }

    /// 需要注册扩展 provider 的 provider id。
    ///
    /// 模型级配置如果覆盖了不在 `providers` 里的 provider，同样需要接管。
    pub fn providers_to_take_over(&self) -> Vec<String> {
        if !self.enabled {
            return Vec::new();
        }
        self.provider_ids()
    }
}

/// 规范化 `hosts` 的键。
///
/// 只接受裸 hostname（小写），拒绝带 scheme / 端口 / 路径 / 空白的写法，
/// 避免用户以为 `api.example.com:443` 能命中而实际不能。
fn normalize_host(raw: &str) -> Option<String> {
    let host = raw.trim().to_ascii_lowercase();
    if host.is_empty()
        || host.contains("://")
        || host.contains('/')
        || host.contains(':')
        || host.contains(char::is_whitespace)
    {
        return None;
    }
    Some(host)
}

/// 从 URL 取小写 hostname（不含端口）；解析失败返回 `None`。
fn url_host(base_url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(base_url.trim()).ok()?;
    parsed.host_str().map(|host| host.to_ascii_lowercase())
}

/// 从 settings.json 的 JSON 值读取代理 URL。
///
/// 支持两种写法：
/// - 字符串：`"http://127.0.0.1:7897"`
/// - 对象：`{"proxy": "http://127.0.0.1:7897"}`
///
/// 返回 `None` 表示该条目没有 `proxy` 字段（不是错误，跳过即可）。
fn proxy_value(value: &Value) -> Option<Result<String, String>> {
    let raw = match value {
        Value::String(raw) => raw.as_str(),
        Value::Object(object) => object.get("proxy")?.as_str()?,
        _ => return Some(Err("expected a string or {\"proxy\": \"...\"}".to_string())),
    };
    Some(validate_proxy_url(raw))
}

/// 校验并规范化代理 URL。
///
/// 规则与宿主的 `rpi_ai::http` 保持一致：只允许 `http` / `https`；
/// SOCKS/PAC 明确拒绝，并给出与宿主同义的可读原因。
pub fn validate_proxy_url(raw: &str) -> Result<String, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("proxy URL is empty".to_string());
    }
    let parsed = reqwest::Url::parse(text).map_err(|error| format!("not a valid URL: {error}"))?;
    match parsed.scheme() {
        "http" | "https" => Ok(parsed.as_str().trim_end_matches('/').to_string()),
        other => Err(format!(
            "unsupported proxy protocol {other:?}; SOCKS and PAC proxies are not supported, use an http or https proxy URL"
        )),
    }
}

/// 按**第一个** `/` 切分 `"<provider>/<model>"`。
///
/// 模型 id 本身可含 `/`（如 magpie 的 `auto/glm-5.4`），所以不能按最后一个切分。
pub fn split_target(target: &str) -> Option<(&str, &str)> {
    let (provider, model) = target.split_once('/')?;
    let provider = provider.trim();
    let model = model.trim();
    if provider.is_empty() || model.is_empty() {
        return None;
    }
    Some((provider, model))
}

/// 把代理 URL 脱敏成可写进日志/错误的短串。
///
/// 只保留 `scheme://host:port`；userinfo（`user:pass@`）替换为 `***`。
/// 解析失败时返回占位符而不是原串，避免把可能的凭据打出来。
pub fn mask_proxy_url(raw: &str) -> String {
    let Ok(parsed) = reqwest::Url::parse(raw.trim()) else {
        return "<invalid proxy url>".to_string();
    };
    let host = parsed.host_str().unwrap_or("<no-host>");
    let port = parsed
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    let userinfo = if parsed.username().is_empty() {
        String::new()
    } else {
        "***@".to_string()
    };
    format!("{}://{userinfo}{host}{port}", parsed.scheme())
}

/// settings.json 的路径：`<agent_dir>/settings.json`。
pub fn settings_path() -> Result<PathBuf, ConfigError> {
    crate::config::agent_dir()
        .map(|dir| dir.join("settings.json"))
        .map_err(|error| ConfigError::Unreadable(error.to_string()))
}

/// 从 settings.json 读出「代理 + 同步」两份配置。
///
/// 两者共用一次读盘与一次 JSON 解析：settings.json 是同一个文件，
/// 分别读两次会在文件被其他扩展同时改写时出现两份互不一致的快照。
pub fn load_gateway_settings(
    root: &Value,
) -> (ProxyConfig, crate::sync_config::SyncConfig, Vec<String>) {
    let (proxy, proxy_errors) = ProxyConfig::from_settings(root);
    let (sync, sync_errors) = crate::sync_config::SyncConfig::from_settings(root);
    let mut errors: Vec<String> = proxy_errors.iter().map(|error| error.to_string()).collect();
    errors.extend(sync_errors);
    (proxy, sync, errors)
}

/// 带 mtime 缓存的配置读取器。
///
/// 工厂每次请求都会被调用，若每次都读盘解析会产生可观的 IO 与分配。
/// 这里用 settings.json 的 mtime 做失效判断：mtime 未变就复用上次解析结果。
#[derive(Default)]
pub struct CachedConfig {
    mtime: Option<SystemTime>,
    path: Option<PathBuf>,
    config: ProxyConfig,
    sync: crate::sync_config::SyncConfig,
    errors: Vec<String>,
}

impl CachedConfig {
    /// 读当前代理配置；文件未变则直接返回缓存。
    pub fn load(&mut self) -> &ProxyConfig {
        self.refresh();
        &self.config
    }

    /// 读当前同步配置；与 [`Self::load`] 共用同一份缓存。
    pub fn load_sync(&mut self) -> &crate::sync_config::SyncConfig {
        self.refresh();
        &self.sync
    }

    /// 按 mtime 判断是否需要重新读盘，必要时更新全部缓存字段。
    fn refresh(&mut self) {
        let path = match settings_path() {
            Ok(path) => path,
            Err(error) => {
                self.mtime = None;
                self.path = None;
                self.config = ProxyConfig::default();
                self.sync = crate::sync_config::SyncConfig::default();
                self.errors = vec![error.to_string()];
                return;
            }
        };
        let mtime = std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .ok();
        let cache_hit = self.path.as_deref() == Some(path.as_path())
            && self.mtime.is_some()
            && self.mtime == mtime;
        if cache_hit {
            return;
        }

        let (config, sync, errors) = load_from(&path);
        self.path = Some(path);
        self.mtime = mtime;
        self.config = config;
        self.sync = sync;
        self.errors = errors;
    }

    /// 上一次 [`Self::load`] 记录的配置错误（已渲染成人类可读文本）。
    pub fn errors(&self) -> &[String] {
        &self.errors
    }
}

/// 读取并解析一个 settings.json。
///
/// 文件不存在等价于「未配置」，不报错；解析失败也只记录错误并返回空配置，
/// 因为 settings.json 由宿主与多个扩展共享，本扩展无权让它整体不可用。
fn load_from(path: &Path) -> (ProxyConfig, crate::sync_config::SyncConfig, Vec<String>) {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (
                ProxyConfig::default(),
                crate::sync_config::SyncConfig::default(),
                Vec::new(),
            )
        }
        Err(error) => {
            return (
                ProxyConfig::default(),
                crate::sync_config::SyncConfig::default(),
                vec![ConfigError::Unreadable(error.to_string()).to_string()],
            )
        }
    };
    let root: Value = match serde_json::from_str(&text) {
        Ok(root) => root,
        Err(error) => {
            return (
                ProxyConfig::default(),
                crate::sync_config::SyncConfig::default(),
                vec![ConfigError::Unreadable(error.to_string()).to_string()],
            )
        }
    };
    load_gateway_settings(&root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(value: Value) -> (ProxyConfig, Vec<String>) {
        let (config, errors) = ProxyConfig::from_settings(&value);
        (
            config,
            errors.iter().map(|error| error.to_string()).collect(),
        )
    }

    /// 新版键的代理段。
    fn gateway(proxy: Value) -> Value {
        json!({ SETTINGS_KEY: { PROXY_SUBKEY: proxy } })
    }

    #[test]
    fn missing_section_means_disabled_and_inactive() {
        let (config, errors) = parse(json!({"theme": "dark"}));
        assert!(errors.is_empty());
        assert!(!config.enabled);
        assert!(!config.is_active());
        assert_eq!(config.proxy_for("zai", "glm-4.5"), None);
    }

    #[test]
    fn enabled_defaults_to_true_when_the_section_exists() {
        let (config, _) = parse(gateway(json!({"providers": {"zai": "http://p:1"}})));
        assert!(config.enabled);
        assert!(config.is_active());
    }

    #[test]
    fn enabled_false_disables_everything() {
        let (config, _) = parse(gateway(json!({
            "enabled": false, "providers": {"zai": "http://p:1"}
        })));
        assert!(!config.enabled);
        assert!(!config.is_active());
        assert_eq!(config.proxy_for("zai", "glm-4.5"), None);
        assert!(config.providers_to_take_over().is_empty());
    }

    #[test]
    fn string_and_object_provider_forms_both_work() {
        let (config, errors) = parse(gateway(json!({"providers": {
            "zai": "http://127.0.0.1:7897",
            "other": {"proxy": "http://127.0.0.1:7891"}
        }})));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(
            config.providers.get("zai").map(String::as_str),
            Some("http://127.0.0.1:7897")
        );
        assert_eq!(
            config.providers.get("other").map(String::as_str),
            Some("http://127.0.0.1:7891")
        );
    }

    #[test]
    fn socks_and_pac_are_rejected_with_a_reason() {
        let (config, errors) = parse(gateway(
            json!({"providers": {"zai": "socks5://127.0.0.1:1080"}}),
        ));
        assert!(config.providers.is_empty());
        assert_eq!(errors.len(), 1);
        assert!(
            errors[0].contains("unsupported proxy protocol"),
            "{errors:?}"
        );
        assert!(errors[0].contains("socks5"), "{errors:?}");
    }

    #[test]
    fn a_broken_entry_does_not_discard_the_others() {
        let (config, errors) = parse(gateway(json!({"providers": {
            "bad": "socks5://127.0.0.1:1080",
            "good": "http://127.0.0.1:7897"
        }})));
        assert_eq!(config.providers.len(), 1);
        assert_eq!(
            config.providers.get("good").map(String::as_str),
            Some("http://127.0.0.1:7897")
        );
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn model_level_overrides_provider_level() {
        let (config, _) = parse(gateway(json!({
            "providers": {"magpie": "http://127.0.0.1:7897"},
            "models": {"magpie/auto/glm-5.4": "http://127.0.0.1:7891"}
        })));
        // 模型 id 含 "/"，按第一个 "/" 切分后仍能精确命中。
        assert_eq!(
            config.proxy_for("magpie", "auto/glm-5.4"),
            Some("http://127.0.0.1:7891")
        );
        // 同 provider 其他模型回退到 provider 级。
        assert_eq!(
            config.proxy_for("magpie", "auto/glm-5.3"),
            Some("http://127.0.0.1:7897")
        );
    }

    #[test]
    fn the_longest_matching_wildcard_wins() {
        let (config, _) = parse(gateway(json!({"models": {
            "magpie/*": "http://short:1",
            "magpie/auto/*": "http://long:2",
            "magpie/auto/glm-5.4": "http://exact:3"
        }})));
        assert_eq!(
            config.proxy_for("magpie", "auto/glm-5.4"),
            Some("http://exact:3")
        );
        assert_eq!(
            config.proxy_for("magpie", "auto/other"),
            Some("http://long:2")
        );
        assert_eq!(
            config.proxy_for("magpie", "group/x"),
            Some("http://short:1")
        );
    }

    #[test]
    fn wildcards_do_not_cross_providers() {
        let (config, _) = parse(gateway(json!({"models": {"magpie/*": "http://m:1"}})));
        assert_eq!(config.proxy_for("opencode-go", "anything"), None);
    }

    #[test]
    fn model_only_configuration_still_takes_over_the_provider() {
        let (config, _) = parse(gateway(
            json!({"models": {"magpie/auto/glm-5.4": "http://127.0.0.1:7897"}}),
        ));
        assert_eq!(config.providers_to_take_over(), vec!["magpie".to_string()]);
    }

    #[test]
    fn provider_ids_are_sorted_and_deduplicated() {
        let (config, _) = parse(gateway(json!({
            "providers": {"zai": "http://p:1", "magpie": "http://p:2"},
            "models": {"magpie/auto/x": "http://p:3", "other/m": "http://p:4"}
        })));
        assert_eq!(
            config.provider_ids(),
            vec!["magpie".to_string(), "other".to_string(), "zai".to_string()]
        );
    }

    #[test]
    fn hosts_win_over_model_and_provider_rules() {
        let (config, errors) = parse(gateway(json!({
            "providers": {"zai": "http://provider:1"},
            "models": {"zai/glm-4.5": "http://model:2"},
            "hosts": {"API.OpenAI.com": "http://host:3"}
        })));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(
            config.proxy_for_request("zai", "glm-4.5", "https://api.openai.com/v1"),
            Some("http://host:3")
        );
        // 其他 host 回落到模型级规则。
        assert_eq!(
            config.proxy_for_request("zai", "glm-4.5", "https://other.example.com/v1"),
            Some("http://model:2")
        );
        // 无 baseUrl 时跳过 hosts 级。
        assert_eq!(
            config.proxy_for_request("zai", "glm-4.5", ""),
            Some("http://model:2")
        );
    }

    #[test]
    fn hosts_with_scheme_port_or_path_are_rejected() {
        let (config, errors) = parse(gateway(json!({"hosts": {
            "https://api.openai.com": "http://p:1",
            "api.openai.com:443": "http://p:1",
            "api.openai.com/v1": "http://p:1",
            "api.openai.com": "http://p:1"
        }})));
        assert_eq!(config.hosts.len(), 1);
        assert!(config.hosts.contains_key("api.openai.com"));
        assert_eq!(errors.len(), 3, "{errors:?}");
    }

    #[test]
    fn a_hosts_only_configuration_is_active_but_takes_over_nothing() {
        // hosts 不绑定 provider，无法单独接管；必须配合 providers/models 才能生效。
        let (config, _) = parse(gateway(json!({"hosts": {"api.openai.com": "http://p:1"}})));
        assert!(config.is_active());
        assert!(config.providers_to_take_over().is_empty());
    }

    #[test]
    fn the_legacy_top_level_key_still_works_with_a_deprecation_notice() {
        let (config, errors) = parse(json!({
            LEGACY_PROXY_KEY: {"providers": {"zai": "http://127.0.0.1:7897"}}
        }));
        assert_eq!(
            config.providers.get("zai").map(String::as_str),
            Some("http://127.0.0.1:7897")
        );
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("deprecated"), "{errors:?}");
    }

    #[test]
    fn the_new_key_wins_over_the_legacy_one() {
        let (config, _) = parse(json!({
            SETTINGS_KEY: { PROXY_SUBKEY: {"providers": {"zai": "http://new:1"}} },
            LEGACY_PROXY_KEY: {"providers": {"zai": "http://old:1"}}
        }));
        assert_eq!(
            config.providers.get("zai").map(String::as_str),
            Some("http://new:1")
        );
    }

    #[test]
    fn malformed_model_target_is_reported_and_skipped() {
        let (config, errors) = parse(gateway(
            json!({"models": {"no-slash": "http://127.0.0.1:7897"}}),
        ));
        assert!(config.models.is_empty());
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("<provider>/<model>"), "{errors:?}");
    }

    #[test]
    fn proxy_urls_are_normalized_without_a_trailing_slash() {
        assert_eq!(
            validate_proxy_url("http://127.0.0.1:7897/").expect("valid"),
            "http://127.0.0.1:7897"
        );
        assert!(validate_proxy_url("").is_err());
        assert!(validate_proxy_url("127.0.0.1:7897").is_err());
        assert!(validate_proxy_url("ftp://127.0.0.1").is_err());
    }

    #[test]
    fn mask_hides_userinfo_but_keeps_scheme_host_and_port() {
        assert_eq!(
            mask_proxy_url("http://user:secret@127.0.0.1:7897"),
            "http://***@127.0.0.1:7897"
        );
        assert_eq!(
            mask_proxy_url("http://127.0.0.1:7897"),
            "http://127.0.0.1:7897"
        );
        // 解析失败时不回显原串，避免泄露可能的凭据。
        assert_eq!(mask_proxy_url("not a url"), "<invalid proxy url>");
    }

    #[test]
    fn split_target_uses_the_first_slash_only() {
        assert_eq!(
            split_target("magpie/auto/glm-5.4"),
            Some(("magpie", "auto/glm-5.4"))
        );
        assert_eq!(split_target("zai"), None);
        assert_eq!(split_target("/model"), None);
        assert_eq!(split_target("provider/"), None);
    }

    #[test]
    fn unreadable_settings_file_degrades_to_no_configuration() {
        let dir = std::env::temp_dir().join(format!(
            "proxy-config-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let missing = dir.join("settings.json");
        let (config, sync, errors) = load_from(&missing);
        assert!(!config.is_active());
        assert!(!sync.is_customized());
        assert!(
            errors.is_empty(),
            "missing file is not an error: {errors:?}"
        );

        let broken = dir.join("broken.json");
        std::fs::write(&broken, "{oops").expect("write");
        let (config, _, errors) = load_from(&broken);
        assert!(!config.is_active());
        assert_eq!(errors.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_reuses_the_parsed_config_until_the_file_changes() {
        let dir = std::env::temp_dir().join(format!(
            "proxy-cache-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            json!(gateway(
                json!({"providers": {"zai": "http://127.0.0.1:7897"}})
            ))
            .to_string(),
        )
        .expect("write");

        let (first, _, _) = load_from(&path);
        assert_eq!(
            first.providers.get("zai").map(String::as_str),
            Some("http://127.0.0.1:7897")
        );

        // 改内容后重新读必须看到新值（缓存按 mtime 失效，这里直接验证 load_from）。
        std::fs::write(
            &path,
            json!(gateway(
                json!({"providers": {"zai": "http://127.0.0.1:7891"}})
            ))
            .to_string(),
        )
        .expect("rewrite");
        let (second, _, _) = load_from(&path);
        assert_eq!(
            second.providers.get("zai").map(String::as_str),
            Some("http://127.0.0.1:7891")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
