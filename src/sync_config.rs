//! `settings.json` 的 `rpiModelsGateway.sync` 配置：`/models_sync` 的行为参数。
//!
//! 对齐 omp `models-gateway` 扩展 `config.yml` 的 `sync` 域，但只移植 rpi 侧
//! **确有对应能力**的项。以下 5 项在 rpi 没有落点，本模块**不提供**（见
//! `doc/proxy-design.md` 的「不适用项」）：
//!
//! | omp 项 | 不适用原因 |
//! | --- | --- |
//! | `modelsFile` | rpi 的目标文件固定是 `<agent>/models.json`，由宿主决定 |
//! | `apiKeyCommandTimeoutMs` | 本扩展只支持 `$VAR` 展开，明确不支持 `!command` |
//! | `catalog` | rpi 没有 `models --json` 这类机器可读目录命令 |
//! | `prices` | 本扩展不做 models.dev 价格合并 |
//! | `report.overlay` / `priceDecimals` | rpi 扩展没有 overlay API，报告也不含价格列 |
//!
//! ```jsonc
//! {
//!   "rpiModelsGateway": {
//!     "sync": {
//!       "timeoutMs": 20000,
//!       "retries": 3,
//!       "retryDelayMs": 1500,
//!       "userAgent": "rpi-models-sync/1.0",
//!       "defaultContextWindow": 128000,
//!       "prune": true,
//!       "excludeProviders": ["typesafe"],
//!       "discoveryUrlOverrides": { "zai": "https://example.com/v4/models" }
//!     }
//!   }
//! }
//! ```

use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

/// `sync` 子域键名（与 [`crate::proxy_config::SETTINGS_KEY`] 组合使用）。
pub const SYNC_SUBKEY: &str = "sync";

/// 单请求超时的默认值（毫秒）。
pub const DEFAULT_TIMEOUT_MS: u64 = 15_000;
/// 重试次数的默认值（含首次尝试）。
pub const DEFAULT_RETRIES: usize = 1;
/// 重试间隔的默认值（毫秒）。
pub const DEFAULT_RETRY_DELAY_MS: u64 = 1_500;
/// `User-Agent` 默认值。
pub const DEFAULT_USER_AGENT: &str = "rpi-models-sync/1.0";
/// 服务端与本地都没有上下文窗口时的兜底值。
pub const DEFAULT_CONTEXT_WINDOW: u64 = 128_000;
/// 默认是否删除服务端不再返回的模型。
pub const DEFAULT_PRUNE: bool = true;

/// 同步行为配置。
///
/// 全部字段都有确定默认值，配置文件缺失/字段类型不符时逐项回退，
/// 保证 `/models_sync` 在任何配置状态下都能运行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncConfig {
    /// 单请求超时（毫秒）。
    pub timeout_ms: u64,
    /// 网络错误 / 5xx 的尝试次数（含首次）。`1` 表示不重试。
    pub retries: usize,
    /// 重试间隔（毫秒）。
    pub retry_delay_ms: u64,
    /// HTTP `User-Agent`。
    pub user_agent: String,
    /// 服务端与本地都没有上下文窗口时的兜底值。`0` 表示不兜底。
    pub default_context_window: u64,
    /// 是否删除服务端已不再返回的模型。
    pub prune: bool,
    /// 不同步的 provider（无 `/models` 清单接口的判定类 API）。
    pub exclude_providers: Vec<String>,
    /// `provider_id -> /models URL`，清单端点与推理端点不同源时用。
    pub discovery_url_overrides: BTreeMap<String, String>,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            timeout_ms: DEFAULT_TIMEOUT_MS,
            retries: DEFAULT_RETRIES,
            retry_delay_ms: DEFAULT_RETRY_DELAY_MS,
            user_agent: DEFAULT_USER_AGENT.to_string(),
            default_context_window: DEFAULT_CONTEXT_WINDOW,
            prune: DEFAULT_PRUNE,
            exclude_providers: Vec::new(),
            discovery_url_overrides: BTreeMap::new(),
        }
    }
}

impl SyncConfig {
    /// 解析 `settings.json` 的完整内容。
    ///
    /// 每个字段独立回退：一个字段类型写错不会让其他字段也失效，
    /// 也不会让 `/models_sync` 无法运行。问题以文本形式返回给报告。
    pub fn from_settings(root: &Value) -> (Self, Vec<String>) {
        let mut config = Self::default();
        let mut errors = Vec::new();
        let Some(section) = root
            .get(crate::proxy_config::SETTINGS_KEY)
            .and_then(|gateway| gateway.get(SYNC_SUBKEY))
        else {
            return (config, errors);
        };
        let Some(section) = section.as_object() else {
            errors.push(format!("{SYNC_SUBKEY} must be an object"));
            return (config, errors);
        };

        if let Some(value) = section.get("timeoutMs") {
            match value.as_u64().filter(|ms| *ms > 0) {
                Some(ms) => config.timeout_ms = ms,
                None => errors.push("sync.timeoutMs must be a positive integer".to_string()),
            }
        }
        if let Some(value) = section.get("retries") {
            match value.as_u64().filter(|count| *count > 0) {
                // 上限取 10：再多也只会拖长命令卡住的时间，不会提高成功率。
                Some(count) => config.retries = (count as usize).min(10),
                None => errors.push("sync.retries must be a positive integer".to_string()),
            }
        }
        if let Some(value) = section.get("retryDelayMs") {
            match value.as_u64() {
                Some(ms) => config.retry_delay_ms = ms,
                None => errors.push("sync.retryDelayMs must be an integer".to_string()),
            }
        }
        if let Some(value) = section.get("userAgent") {
            match value
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
            {
                Some(text) => config.user_agent = text.to_string(),
                None => errors.push("sync.userAgent must be a non-empty string".to_string()),
            }
        }
        if let Some(value) = section.get("defaultContextWindow") {
            match value.as_u64() {
                Some(window) => config.default_context_window = window,
                None => errors.push("sync.defaultContextWindow must be an integer".to_string()),
            }
        }
        if let Some(value) = section.get("prune") {
            match value.as_bool() {
                Some(prune) => config.prune = prune,
                None => errors.push("sync.prune must be a boolean".to_string()),
            }
        }
        if let Some(value) = section.get("excludeProviders") {
            match value.as_array() {
                Some(entries) => {
                    config.exclude_providers = entries
                        .iter()
                        .filter_map(|entry| entry.as_str())
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(str::to_string)
                        .collect();
                    config.exclude_providers.sort();
                    config.exclude_providers.dedup();
                }
                None => {
                    errors.push("sync.excludeProviders must be an array of strings".to_string())
                }
            }
        }
        if let Some(value) = section.get("discoveryUrlOverrides") {
            match value.as_object() {
                Some(entries) => {
                    for (provider, url) in entries {
                        let Some(url) = url.as_str().map(str::trim).filter(|url| !url.is_empty())
                        else {
                            errors.push(format!(
                                "sync.discoveryUrlOverrides.{provider} must be a non-empty string"
                            ));
                            continue;
                        };
                        // 覆盖地址同样必须是绝对 http(s) URL，否则探测必然失败。
                        match reqwest::Url::parse(url) {
                            Ok(parsed)
                                if matches!(parsed.scheme(), "http" | "https")
                                    && parsed.host_str().is_some() =>
                            {
                                config
                                    .discovery_url_overrides
                                    .insert(provider.clone(), url.to_string());
                            }
                            _ => errors.push(format!(
                                "sync.discoveryUrlOverrides.{provider} must be an absolute http(s) URL"
                            )),
                        }
                    }
                }
                None => errors.push(
                    "sync.discoveryUrlOverrides must be an object of provider -> URL".to_string(),
                ),
            }
        }

        (config, errors)
    }

    /// 是否与默认值有差异（用于启动期决定要不要提示用户）。
    pub fn is_customized(&self) -> bool {
        *self != Self::default()
    }

    /// 单请求超时。
    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }

    /// 重试间隔。
    pub fn retry_delay(&self) -> Duration {
        Duration::from_millis(self.retry_delay_ms)
    }

    /// 该 provider 是否被排除在同步之外。
    pub fn is_excluded(&self, provider: &str) -> bool {
        self.exclude_providers
            .iter()
            .any(|excluded| excluded == provider)
    }

    /// 该 provider 的清单端点覆盖（若有）。
    pub fn discovery_url(&self, provider: &str) -> Option<&str> {
        self.discovery_url_overrides
            .get(provider)
            .map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy_config::SETTINGS_KEY;
    use serde_json::json;

    fn parse(sync: Value) -> (SyncConfig, Vec<String>) {
        SyncConfig::from_settings(&json!({ SETTINGS_KEY: { SYNC_SUBKEY: sync } }))
    }

    #[test]
    fn a_missing_section_equals_the_defaults() {
        let (config, errors) = SyncConfig::from_settings(&json!({"theme": "dark"}));
        assert_eq!(config, SyncConfig::default());
        assert!(errors.is_empty());
        assert!(!config.is_customized());
    }

    #[test]
    fn every_supported_field_is_readable() {
        let (config, errors) = parse(json!({
            "timeoutMs": 30_000,
            "retries": 3,
            "retryDelayMs": 500,
            "userAgent": "custom/2.0",
            "defaultContextWindow": 200_000,
            "prune": false,
            "excludeProviders": ["typesafe", "other"],
            "discoveryUrlOverrides": {"zai": "https://example.com/v4/models"}
        }));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(config.timeout(), Duration::from_secs(30));
        assert_eq!(config.retries, 3);
        assert_eq!(config.retry_delay(), Duration::from_millis(500));
        assert_eq!(config.user_agent, "custom/2.0");
        assert_eq!(config.default_context_window, 200_000);
        assert!(!config.prune);
        assert_eq!(config.exclude_providers, vec!["other", "typesafe"]);
        assert_eq!(
            config.discovery_url("zai"),
            Some("https://example.com/v4/models")
        );
        assert!(config.is_customized());
    }

    #[test]
    fn one_bad_field_does_not_discard_the_good_ones() {
        let (config, errors) = parse(json!({
            "timeoutMs": 30_000,
            "retries": 0,
            "userAgent": "   "
        }));
        // 合法字段生效。
        assert_eq!(config.timeout(), Duration::from_secs(30));
        // 非法字段逐项报错并保留默认值。
        assert_eq!(config.retries, DEFAULT_RETRIES);
        assert_eq!(config.user_agent, DEFAULT_USER_AGENT);
        assert_eq!(errors.len(), 2, "{errors:?}");
    }

    #[test]
    fn retries_are_capped_so_the_command_cannot_hang_forever() {
        let (config, errors) = parse(json!({"retries": 500}));
        assert_eq!(config.retries, 10);
        assert!(errors.is_empty());
    }

    #[test]
    fn discovery_overrides_must_be_absolute_http_urls() {
        let (config, errors) = parse(json!({"discoveryUrlOverrides": {
            "good": "https://example.com/v4/models",
            "relative": "/v1/models",
            "ftp": "ftp://example.com/models"
        }}));
        assert_eq!(
            config.discovery_url("good"),
            Some("https://example.com/v4/models")
        );
        assert_eq!(config.discovery_url("relative"), None);
        assert_eq!(config.discovery_url("ftp"), None);
        assert_eq!(errors.len(), 2, "{errors:?}");
    }

    #[test]
    fn exclude_list_is_sorted_deduplicated_and_trimmed() {
        let (config, _) = parse(json!({"excludeProviders": [" b ", "a", "b", ""]}));
        assert_eq!(config.exclude_providers, vec!["a", "b"]);
        assert!(config.is_excluded("a"));
        assert!(!config.is_excluded("c"));
    }

    #[test]
    fn every_default_is_documented_and_sane() {
        let config = SyncConfig::default();
        assert_eq!(config.timeout_ms, DEFAULT_TIMEOUT_MS);
        assert_eq!(config.retries, DEFAULT_RETRIES);
        assert_eq!(config.retry_delay_ms, DEFAULT_RETRY_DELAY_MS);
        assert_eq!(config.user_agent, DEFAULT_USER_AGENT);
        assert_eq!(config.default_context_window, DEFAULT_CONTEXT_WINDOW);
        assert_eq!(config.prune, DEFAULT_PRUNE);
        assert!(config.exclude_providers.is_empty());
        assert!(config.discovery_url_overrides.is_empty());
        assert!(!config.is_customized());
    }

    #[test]
    fn a_zero_default_context_window_disables_the_fallback() {
        let (config, errors) = parse(json!({"defaultContextWindow": 0}));
        assert!(errors.is_empty());
        assert_eq!(config.default_context_window, 0);
    }
}
