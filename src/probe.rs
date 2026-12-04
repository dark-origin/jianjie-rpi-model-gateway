//! 远端 `/models` 探测：URL 候选、鉴权头构造与 HTTP 拉取。
//!
//! 与宿主 `rpi_cli::provider_probe` 保持同构，理由是可预期性：宿主在
//! RPC provider 表单里用同一套候选与 header 规则判定连通性，扩展若用另一套
//! 规则，就会出现「宿主说能连、`/models_sync` 说连不上」的矛盾。

use crate::sync_config::SyncConfig;
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION};
use std::time::Duration;

/// 单请求超时的默认值。可由 `rpiModelsGateway.sync.timeoutMs` 覆盖。
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// 响应体上限，防止异常网关返回巨大 JSON 打爆内存。
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

/// 探测失败原因。全部转成人类可读文案，直接进命令报告。
#[derive(Debug)]
pub enum ProbeError {
    /// `baseUrl` 非法（空、非 http/https、无 host）。
    InvalidBaseUrl(String),
    /// 缺少可用凭据。
    NoCredential,
    /// 造 header 失败（密钥含非法字符）。
    InvalidHeader(String),
    /// 所有候选 URL 都返回 404/405。
    EndpointNotFound(String),
    /// 非 2xx 的确定性失败（如 401/403/500）。
    HttpStatus(u16),
    /// 网络层失败（DNS、TLS、超时、连接被拒）。
    Transport(String),
    /// 响应体超限。
    ResponseTooLarge,
    /// 响应不是合法 JSON 或没有模型数组。
    InvalidBody(String),
}

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidBaseUrl(detail) => write!(f, "invalid baseUrl: {detail}"),
            Self::NoCredential => write!(f, "no credential"),
            Self::InvalidHeader(detail) => write!(f, "invalid credential header: {detail}"),
            Self::EndpointNotFound(detail) => write!(f, "model endpoint not found ({detail})"),
            Self::HttpStatus(status) => write!(f, "HTTP {status}"),
            Self::Transport(detail) => write!(f, "request failed: {detail}"),
            Self::ResponseTooLarge => write!(f, "model response is too large"),
            Self::InvalidBody(detail) => write!(f, "invalid model response: {detail}"),
        }
    }
}

impl std::error::Error for ProbeError {}

/// 生成 `/models` 端点候选。
///
/// 顺序固定：先试 `{baseUrl}/models`；当 baseUrl 未自带版本段时再试
/// `{baseUrl}/v1/models`。宿主用 404/405 决定是否继续下一个候选，本模块由
/// [`fetch_models`] 实现同一策略。
///
/// 若配置了该 provider 的 `discoveryUrlOverrides`，则**只**用覆盖地址：
/// 用户显式指定端点时不应再退回推导值（否则会拿到另一份清单）。
pub fn model_url_candidates(
    base_url: &str,
    override_url: Option<&str>,
) -> Result<Vec<String>, ProbeError> {
    if let Some(override_url) = override_url {
        let trimmed = override_url.trim();
        let parsed = reqwest::Url::parse(trimmed)
            .map_err(|error| ProbeError::InvalidBaseUrl(error.to_string()))?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return Err(ProbeError::InvalidBaseUrl(
                "discovery override must be an absolute http(s) URL".to_string(),
            ));
        }
        return Ok(vec![trimmed.to_string()]);
    }
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(ProbeError::InvalidBaseUrl("empty".to_string()));
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|error| ProbeError::InvalidBaseUrl(error.to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(ProbeError::InvalidBaseUrl(
            "must be an absolute http(s) URL".to_string(),
        ));
    }
    let mut candidates = vec![format!("{trimmed}/models")];
    let has_version = ["/v1", "/v2", "/v3"]
        .iter()
        .any(|suffix| trimmed.ends_with(suffix));
    if !has_version {
        candidates.push(format!("{trimmed}/v1/models"));
    }
    Ok(candidates)
}

/// 构造鉴权头。
///
/// - `anthropic-messages`：`x-api-key` + `anthropic-version: 2023-06-01`
/// - 其他（`openai-completions` / `openai-responses` / 缺省）：`Authorization: Bearer`
///
/// `provider_headers` 是 `models.json` 中该 provider 的 `headers`，用来承载网关
/// 要求的额外会话头（如 `x-opencode-session`）；它与鉴权头冲突时以鉴权头为准。
pub fn request_headers(
    api: Option<&str>,
    api_key: &str,
    provider_headers: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Result<HeaderMap, ProbeError> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err(ProbeError::NoCredential);
    }
    let mut headers = HeaderMap::new();
    if api.map(str::trim) == Some("anthropic-messages") {
        headers.insert(
            HeaderName::from_static("x-api-key"),
            HeaderValue::from_str(key)
                .map_err(|_| ProbeError::InvalidHeader("illegal byte in api key".to_string()))?,
        );
        headers.insert(
            HeaderName::from_static("anthropic-version"),
            HeaderValue::from_static("2023-06-01"),
        );
    } else {
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {key}"))
                .map_err(|_| ProbeError::InvalidHeader("illegal byte in api key".to_string()))?,
        );
    }
    if let Some(extra) = provider_headers {
        for (name, value) in extra {
            let Some(value) = value.as_str() else {
                continue;
            };
            let Ok(name) = HeaderName::from_bytes(name.as_bytes()) else {
                continue;
            };
            let Ok(value) = HeaderValue::from_str(value) else {
                continue;
            };
            headers.entry(name).or_insert(value);
        }
    }
    Ok(headers)
}

/// 拉取一个 provider 的模型清单（使用默认同步配置）。
///
/// 保留这个签名是为了向后兼容单测与旧调用方；行为等价于
/// [`fetch_models_with`] 传入 [`SyncConfig::default`]。
pub fn fetch_models(
    api: Option<&str>,
    base_url: &str,
    api_key: &str,
    provider_headers: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Result<String, ProbeError> {
    fetch_models_with(
        api,
        base_url,
        api_key,
        provider_headers,
        None,
        &SyncConfig::default(),
    )
}

/// 拉取一个 provider 的模型清单（带同步配置）。
///
/// `override_url` 来自 `sync.discoveryUrlOverrides`；`config` 提供超时、UA 与重试
/// 策略。重试只针对**可恢复**失败（网络错误 / 超时 / 5xx）；401/403/404 这类
/// 确定性失败立即返回，因为重试只会白白拖长命令的执行时间。
pub fn fetch_models_with(
    api: Option<&str>,
    base_url: &str,
    api_key: &str,
    provider_headers: Option<&serde_json::Map<String, serde_json::Value>>,
    override_url: Option<&str>,
    config: &SyncConfig,
) -> Result<String, ProbeError> {
    let candidates = model_url_candidates(base_url, override_url)?;
    let headers = request_headers(api, api_key, provider_headers)?;
    let user_agent = HeaderValue::from_str(&config.user_agent)
        .map_err(|_| ProbeError::InvalidHeader("illegal byte in sync.userAgent".to_string()))?;
    let client = Client::builder()
        .timeout(config.timeout())
        .user_agent(user_agent)
        .build()
        .map_err(|error| ProbeError::Transport(error.to_string()))?;

    let mut last_status = None;
    for endpoint in candidates {
        // 重建候选时也要重新计数（每个候选有自己的重试预算）。
        let mut attempt = 0usize;
        loop {
            attempt += 1;
            let attempt_result = client.get(&endpoint).headers(headers.clone()).send();
            match attempt_result {
                Ok(response) => {
                    let status = response.status();
                    last_status = Some(status.as_u16());
                    // 宿主同策略：端点不存在时换下一个候选，而不是直接判定失败。
                    if status == reqwest::StatusCode::NOT_FOUND
                        || status == reqwest::StatusCode::METHOD_NOT_ALLOWED
                    {
                        break;
                    }
                    if status.is_success() {
                        return read_bounded_body(response);
                    }
                    // 5xx 可恢复；其余立即失败。
                    if status.is_server_error() && attempt < config.retries {
                        std::thread::sleep(config.retry_delay());
                        continue;
                    }
                    return Err(ProbeError::HttpStatus(status.as_u16()));
                }
                Err(error) => {
                    if attempt < config.retries {
                        std::thread::sleep(config.retry_delay());
                        continue;
                    }
                    return Err(ProbeError::Transport(error.to_string()));
                }
            }
        }
    }
    Err(ProbeError::EndpointNotFound(match last_status {
        Some(status) => format!("last status HTTP {status}"),
        None => "no candidate URL".to_string(),
    }))
}

/// 读取响应体，先按 `Content-Length` 预判，再按实际长度兜底。
fn read_bounded_body(response: reqwest::blocking::Response) -> Result<String, ProbeError> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(ProbeError::ResponseTooLarge);
    }
    let bytes = response
        .bytes()
        .map_err(|error| ProbeError::Transport(error.to_string()))?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(ProbeError::ResponseTooLarge);
    }
    String::from_utf8(bytes.to_vec())
        .map_err(|_| ProbeError::InvalidBody("not valid UTF-8".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_prefer_models_then_v1_models() {
        let candidates = model_url_candidates("https://api.example.com", None).expect("valid");
        assert_eq!(
            candidates,
            vec![
                "https://api.example.com/models".to_string(),
                "https://api.example.com/v1/models".to_string()
            ]
        );
    }

    #[test]
    fn versioned_base_url_does_not_get_a_second_candidate() {
        let candidates = model_url_candidates("https://api.example.com/v1/", None).expect("valid");
        assert_eq!(
            candidates,
            vec!["https://api.example.com/v1/models".to_string()]
        );
    }

    #[test]
    fn non_http_base_url_is_rejected() {
        assert!(matches!(
            model_url_candidates("ftp://api.example.com", None),
            Err(ProbeError::InvalidBaseUrl(_))
        ));
        assert!(matches!(
            model_url_candidates("   ", None),
            Err(ProbeError::InvalidBaseUrl(_))
        ));
    }

    #[test]
    fn anthropic_uses_x_api_key_and_version_header() {
        let headers = request_headers(Some("anthropic-messages"), "sk-abc", None).expect("headers");
        assert_eq!(headers.get("x-api-key").unwrap(), "sk-abc");
        assert_eq!(headers.get("anthropic-version").unwrap(), "2023-06-01");
        assert!(headers.get(AUTHORIZATION).is_none());
    }

    #[test]
    fn openai_compatible_uses_bearer() {
        let headers = request_headers(Some("openai-completions"), "sk-abc", None).expect("headers");
        assert_eq!(headers.get(AUTHORIZATION).unwrap(), "Bearer sk-abc");
        assert!(headers.get("x-api-key").is_none());
    }

    #[test]
    fn missing_api_is_treated_as_openai_compatible() {
        let headers = request_headers(None, "sk-abc", None).expect("headers");
        assert_eq!(headers.get(AUTHORIZATION).unwrap(), "Bearer sk-abc");
    }

    #[test]
    fn provider_headers_are_added_but_never_override_credentials() {
        let extra = serde_json::json!({
            "x-opencode-session": "abc-123",
            "authorization": "Bearer attacker"
        });
        let extra = extra.as_object().expect("object");
        let headers =
            request_headers(Some("openai-completions"), "sk-real", Some(extra)).expect("headers");
        assert_eq!(headers.get("x-opencode-session").unwrap(), "abc-123");
        assert_eq!(headers.get(AUTHORIZATION).unwrap(), "Bearer sk-real");
    }

    #[test]
    fn empty_api_key_is_a_credential_error() {
        assert!(matches!(
            request_headers(Some("openai-completions"), "  ", None),
            Err(ProbeError::NoCredential)
        ));
    }
}
