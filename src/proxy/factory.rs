//! 请求期工厂：按配置为每次请求构建走代理或直连的 provider。
//!
//! 工厂里只做一件事：查出这次 `(provider_id, model_id)` 该用哪个代理，把它塞进
//! env 交给宿主的 [`rpi_ai::http::client_builder_for`] 构建 client，再用宿主的
//! 协议实现（`rpi_ai::providers::*`）发请求。
//!
//! 代理规则的解析、`NO_PROXY` 语义、SOCKS 拒绝、client 池化参数**全部复用宿主代码**，
//! 本模块不重复实现任何 HTTP / 代理逻辑。
//!
//! ABI 入口在 [`crate::proxy::takeover`] 由 SDK 宏生成并转发到这里。

use crate::proxy::settings::ProxyConfig;
use rpi_ai::http::client_builder_for;
use rpi_ai::providers::anthropic::AnthropicProvider;
use rpi_ai::providers::openai_completions::OpenAiCompletionsProvider;
use rpi_ai::providers::openai_responses::OpenAiResponsesProvider;
use rpi_ai::{Api, Model, Provider, SimpleStreamOptions};
use rpi_plugin_sdk::provider::ProviderContext;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// 全局配置缓存。工厂在每次请求时读取，靠 mtime 判断是否需要重新解析。
static CONFIG: OnceLock<Mutex<crate::proxy::settings::CachedConfig>> = OnceLock::new();

/// 取全局配置缓存。
fn config_cache() -> &'static Mutex<crate::proxy::settings::CachedConfig> {
    CONFIG.get_or_init(|| Mutex::new(crate::proxy::settings::CachedConfig::default()))
}

/// 读当前配置的快照（克隆，避免持锁跨请求）。
pub fn current_config() -> ProxyConfig {
    let mut guard = config_cache()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    guard.load().clone()
}

/// 上一次读取记录的配置错误。
pub fn config_errors() -> Vec<String> {
    let guard = config_cache()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    guard.errors().to_vec()
}

/// 工厂选择器：忽略注册级上下文，始终返回同一个上下文工厂。
///
/// 之所以不直接用 `ProviderContext` 的 client 池：它内部固定传 `None` env
/// （见 `provider/context.rs` 的 `ProviderContext::client`），无法指定 per-provider 代理。
pub fn select_factory(
    _user_data: *mut std::ffi::c_void,
) -> rpi_plugin_sdk::provider::ContextFactory {
    context_factory
}

/// 上下文工厂适配器：忽略注册级上下文，转交给只依赖配置的工厂。
fn context_factory(
    _context: &ProviderContext,
    model: &Model,
    options: &SimpleStreamOptions,
) -> Result<Arc<dyn Provider>, String> {
    build_provider(model, options)
}

/// 按配置与请求信息构建真正可用的 provider。
///
/// 语义对齐 omp `models-gateway`：**未命中任何代理规则时直连**（仍受宿主进程
/// env 代理影响，与未接管 provider 一致），而不是拒绝请求。这保证了即使配置
/// 读取出现竞态或用户只给个别模型配了代理，其余模型的请求也不会被打断。
fn build_provider(
    model: &Model,
    options: &SimpleStreamOptions,
) -> Result<Arc<dyn Provider>, String> {
    let config = current_config();
    let client = match config.proxy_for_request(&model.provider, &model.id, &model.base_url) {
        Some(proxy) => proxy_client(&model.base_url, proxy)?,
        // 未命中规则：与宿主内置 provider 完全相同的直连 client。
        None => direct_client(&model.base_url)?,
    };
    let models = vec![model.clone()];
    let provider: Arc<dyn Provider> = match model.api {
        Api::AnthropicMessages => Arc::new(AnthropicProvider::with_models_without_env_api_key(
            options.api_key.clone(),
            client,
            models,
        )),
        Api::OpenaiResponses => Arc::new(OpenAiResponsesProvider::with_models_without_env_api_key(
            model.provider.clone(),
            options.api_key.clone(),
            client,
            models,
        )),
        // openai-completions 以及其余 OpenAI 兼容形态（含 Other）都走这一支。
        _ => Arc::new(OpenAiCompletionsProvider::with_models_without_env_api_key(
            model.provider.clone(),
            options.api_key.clone(),
            client,
            models,
        )),
    };
    Ok(provider)
}

/// 用宿主能力构建「一定走指定代理」的 client。
///
/// 关键点：显式把 `no_proxy` 置空。用户环境里若存在 `NO_PROXY`，宿主默认会让
/// 匹配的主机直连；但本配置是用户**显式**要求该 provider 走代理，应当优先于环境。
fn proxy_client(base_url: &str, proxy: &str) -> Result<reqwest::Client, String> {
    let env: HashMap<String, String> = HashMap::from([
        ("all_proxy".to_string(), proxy.to_string()),
        // 同时给 http/https 键，覆盖 base_url 为 http 的本地网关切面。
        ("http_proxy".to_string(), proxy.to_string()),
        ("https_proxy".to_string(), proxy.to_string()),
        ("no_proxy".to_string(), String::new()),
    ]);
    client_builder_for(base_url, None, Some(&env))
        .map_err(|error| {
            format!(
                "cannot use proxy {} for {base_url}: {error}",
                crate::proxy::settings::mask_proxy_url(proxy)
            )
        })?
        .build()
        .map_err(|error| {
            format!(
                "cannot build HTTP client for proxy {}: {error}",
                crate::proxy::settings::mask_proxy_url(proxy)
            )
        })
}

/// 构建直连 client：与宿主内置 provider 相同的路径（使用进程真实 env）。
fn direct_client(base_url: &str) -> Result<reqwest::Client, String> {
    client_builder_for(base_url, None, None)
        .map_err(|error| format!("cannot build direct client for {base_url}: {error}"))?
        .build()
        .map_err(|error| format!("cannot build direct client for {base_url}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(provider: &str, id: &str, base_url: &str, api: Api) -> Model {
        Model::new(id, id, api, provider, base_url)
    }

    #[test]
    fn proxy_client_accepts_a_valid_http_proxy() {
        let client = proxy_client("https://api.example.com/v1", "http://127.0.0.1:7890");
        assert!(client.is_ok());
    }

    #[test]
    fn socks_proxy_is_rejected_before_any_request() {
        let error = proxy_client("https://api.example.com/v1", "socks5://127.0.0.1:1080")
            .expect_err("socks must fail");
        assert!(error.contains("cannot use proxy"), "{error}");
        assert!(error.contains("socks5://127.0.0.1:1080"), "{error}");
    }

    #[test]
    fn credentials_in_the_proxy_url_are_masked_in_errors() {
        let error = proxy_client(
            "https://api.example.com/v1",
            "socks5://user:pass@127.0.0.1:1080",
        )
        .expect_err("socks must fail");
        assert!(!error.contains("pass"), "credentials leaked: {error}");
        assert!(error.contains("***@"), "{error}");
    }

    #[test]
    fn building_a_provider_without_a_configured_proxy_falls_back_to_direct() {
        // 未命中代理规则时直连（对齐 omp 语义），而不是拒绝请求。
        // 直连 client 与宿主内置 provider 同路径，任何网络效果都等价于未接管。
        let model = model(
            "nope",
            "m",
            "https://api.example.com/v1",
            Api::OpenaiCompletions,
        );
        let provider = build_provider(&model, &SimpleStreamOptions::default())
            .expect("missing rule must fall back to a direct client, not an error");
        // 能构建出来且能读出唯一模型即证明 provider 是完整的。
        assert_eq!(provider.models().len(), 1);
    }

    #[test]
    fn current_config_never_panics() {
        // 测试环境的 settings.json 可能不存在或没有该键；无论如何都不应 panic。
        let config = current_config();
        let _ = config.is_active();
    }

    #[test]
    fn provider_context_is_available() {
        // 编译期证明 SDK 的 provider 模块可用。
        let _context = ProviderContext::new();
    }
}
