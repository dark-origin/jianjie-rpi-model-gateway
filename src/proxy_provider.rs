//! 按 provider / 模型粒度代理请求的 provider 桥接。
//!
//! 做法：为「配置了代理」的 provider 注册一个与它**同名、同 api** 的扩展 provider。
//! 宿主按 `(provider_id, api)` 优先选中扩展实现
//! （`rpi-runtime/src/provider/factories.rs:181`：扩展工厂先于内置协议工厂），
//! 于是该 provider 的请求会经过本模块的工厂。
//!
//! 工厂里只做一件事：查出这次 `(provider_id, model_id)` 该用哪个代理，把它塞进
//! env 交给宿主的 [`rpi_ai::http::client_builder_for`] 构建 client，再用宿主的
//! 协议实现（`rpi_ai::providers::*`）发请求。
//!
//! 代理规则的解析、`NO_PROXY` 语义、SOCKS 拒绝、client 池化参数**全部复用宿主代码**，
//! 本模块不重复实现任何 HTTP / 代理逻辑。
//!
//! 未被配置代理的 provider **完全不注册**，宿主行为与未安装本扩展时一致。
//!
//! ABI 入口由 SDK 的 [`rpi_plugin_sdk::provider_callbacks!`] 宏生成：
//! 裸指针解引用发生在 SDK 的宏展开里，本 crate 因此可以保持
//! `#![forbid(unsafe_code)]`。

use crate::proxy_config::{CachedConfig, ProxyConfig};
use rpi_ai::http::client_builder_for;
use rpi_ai::providers::anthropic::AnthropicProvider;
use rpi_ai::providers::openai_completions::OpenAiCompletionsProvider;
use rpi_ai::providers::openai_responses::OpenAiResponsesProvider;
use rpi_ai::{Api, Model, Provider, SimpleStreamOptions};
use rpi_plugin_sdk::provider::ProviderContext;
use rpi_plugin_sdk::PluginApi;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// 注册成功返回码（宿主约定）。
const REGISTER_OK: i32 = 0;

/// 全局配置缓存。工厂在每次请求时读取，靠 mtime 判断是否需要重新解析。
static CONFIG: OnceLock<Mutex<CachedConfig>> = OnceLock::new();

/// 取全局配置缓存。
fn config_cache() -> &'static Mutex<CachedConfig> {
    CONFIG.get_or_init(|| Mutex::new(CachedConfig::default()))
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

/// 注册期入口：为每个配置了代理的 provider 注册扩展 provider。
///
/// 返回 `(已接管的 provider 列表, 提示信息列表)`，供调用方打印启动摘要。
///
/// 设计约束：**任何单个 provider 注册失败都不应让插件整体加载失败**——否则用户
/// 写错一个代理地址就会让 rpi 起不来（连 `/models_sync` 这类无关功能也被拖累）。
/// 失败只记录，其余 provider 继续注册。
pub fn register_all(api: &PluginApi) -> (Vec<String>, Vec<String>) {
    let mut notes = config_errors();
    let config = current_config();
    if !config.is_active() {
        // 没有配置或已禁用：不注册任何 provider，扩展对宿主完全透明。
        return (Vec::new(), notes);
    }

    // 宿主按 (provider_id, api) 选工厂，因此必须拿到每个 provider 的真实 endpoint。
    let mut taken_over = Vec::new();
    for provider_id in config.providers_to_take_over() {
        let Some((base_url, api_style)) = provider_endpoint(&provider_id) else {
            notes.push(format!(
                "provider {provider_id:?} is configured for proxying but has no baseUrl in models.json; skipped"
            ));
            continue;
        };
        let manifest = provider_manifest(&provider_id, &base_url);
        let rc = rpi_plugin_sdk::provider::register_with_context(
            api,
            &provider_id,
            &base_url,
            &api_style,
            manifest,
            request,
            stream,
        );
        if rc == REGISTER_OK {
            taken_over.push(provider_id);
        } else {
            notes.push(format!(
                "failed to register proxied provider {provider_id:?} (status {rc})"
            ));
        }
    }
    (taken_over, notes)
}

/// 从 `models.json` 取 provider 的 `baseUrl` 与 `api`。
///
/// 注册期只读一次；运行时请求携带的 `model` 里已有 `base_url` 与 `api`，
/// 工厂实际使用的是请求里的值。这里是注册必需的占位信息。
fn provider_endpoint(provider_id: &str) -> Option<(String, String)> {
    use crate::utils::json_util::{first_array_str_field, str_field};
    let path = crate::config::models_path().ok()?;
    let doc = crate::store::ModelsDoc::load(&path).ok()?;
    let provider = doc.provider(provider_id)?;
    // provider 级 `baseUrl` 可能缺失，此时用该 provider 任一模型的 baseUrl 兜底。
    let base_url = str_field(provider, "baseUrl")
        .map(str::to_string)
        .or_else(|| first_array_str_field(provider, "models", "baseUrl"))?;
    let api_style = provider
        .get("api")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| "openai-completions".to_string());
    Some((base_url, api_style))
}

/// 构造 declare 用的 provider manifest。
///
/// 模型列表直接取自 `models.json`（它才是模型目录的权威来源），
/// 不能凭猜测生成，否则目录里会出现不存在的模型。
fn provider_manifest(provider_id: &str, base_url: &str) -> serde_json::Value {
    serde_json::json!({
        "id": provider_id,
        "requiresAuth": true,
        "models": manifest_models(provider_id, base_url),
    })
}

/// 从 `models.json` 收集该 provider 的模型，落成 manifest 需要的形状。
///
/// manifest 反序列化成 `rpi_ai::Model`，它的 `id`/`name`/`api`/`provider`/`baseUrl`/
/// `reasoning`/`input`/`cost`/`contextWindow`/`maxTokens` **全部无 serde 默认值**，
/// 缺一个就会让整份 `declare` 被宿主拒绝（`apply_declaration_json` 返回 false）。
/// 因此这里逐字段补齐，本地缺的用安全默认值。
fn manifest_models(provider_id: &str, base_url: &str) -> serde_json::Value {
    let Ok(path) = crate::config::models_path() else {
        return serde_json::Value::Array(Vec::new());
    };
    let Ok(doc) = crate::store::ModelsDoc::load(&path) else {
        return serde_json::Value::Array(Vec::new());
    };
    let default_api = doc
        .provider(provider_id)
        .and_then(|provider| provider.get("api"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("openai-completions")
        .to_string();
    let Some(models) = doc
        .provider_models(provider_id)
        .and_then(serde_json::Value::as_array)
    else {
        return serde_json::Value::Array(Vec::new());
    };
    let entries: Vec<serde_json::Value> = models
        .iter()
        .filter_map(|model| {
            use crate::utils::json_util::{bool_field, object_field, str_field, u64_field};
            let id = model.get("id").and_then(serde_json::Value::as_str)?.trim();
            if id.is_empty() {
                return None;
            }
            let api = model
                .get("api")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(&default_api);
            let model_base = str_field(model, "baseUrl").unwrap_or(base_url);
            let name = str_field(model, "name").unwrap_or(id);
            let reasoning = bool_field(model, "reasoning").unwrap_or(false);
            let input = model
                .get("input")
                .and_then(serde_json::Value::as_array)
                .map(|kinds| {
                    kinds
                        .iter()
                        .filter_map(|kind| kind.as_str())
                        // InputModality 只接受 "text" / "image"（小写、封闭枚举）。
                        .map(|kind| match kind.trim().to_ascii_lowercase().as_str() {
                            "text" => "text",
                            _ => "image",
                        })
                        .collect::<Vec<_>>()
                })
                .filter(|kinds| !kinds.is_empty())
                .unwrap_or_else(|| vec!["text"]);
            // `cost` 是 flatten 结构，四个键必须同时存在（与 models.json 同一约束）。
            let cost = object_field(model, "cost")
                .map(|cost| {
                    let rate = |key: &str| {
                        cost.get(key)
                            .and_then(serde_json::Value::as_f64)
                            .unwrap_or(0.0)
                    };
                    serde_json::json!({
                        "input": rate("input"),
                        "output": rate("output"),
                        "cacheRead": rate("cacheRead"),
                        "cacheWrite": rate("cacheWrite"),
                    })
                })
                .unwrap_or_else(|| {
                    serde_json::json!({
                        "input": 0.0, "output": 0.0, "cacheRead": 0.0, "cacheWrite": 0.0
                    })
                });
            let context_window = u64_field(model, "contextWindow").unwrap_or(0);
            let max_tokens = u64_field(model, "maxTokens").unwrap_or(0);
            Some(serde_json::json!({
                "id": id,
                "name": name,
                "provider": provider_id,
                "api": api,
                "baseUrl": model_base,
                "reasoning": reasoning,
                "input": input,
                "cost": cost,
                "contextWindow": context_window,
                "maxTokens": max_tokens,
            }))
        })
        .collect();
    serde_json::Value::Array(entries)
}

// SDK 宏生成 `request` / `stream` 两个 extern "C" 入口：
// `unsafe` 在宏展开内部（属于 SDK crate），本 crate 的 `forbid(unsafe_code)` 不受影响。
// `select_factory` 只接受 `path`，因此用一个普通函数做选择器。
rpi_plugin_sdk::provider_callbacks!(select_factory = select_factory);

/// 工厂选择器：忽略注册级上下文，始终返回同一个上下文工厂。
///
/// 之所以不直接用 `ProviderContext` 的 client 池：它内部固定传 `None` env
/// （见 `provider/context.rs` 的 `ProviderContext::client`），无法指定 per-provider 代理。
fn select_factory(_user_data: *mut std::ffi::c_void) -> rpi_plugin_sdk::provider::ContextFactory {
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
                crate::proxy_config::mask_proxy_url(proxy)
            )
        })?
        .build()
        .map_err(|error| {
            format!(
                "cannot build HTTP client for proxy {}: {error}",
                crate::proxy_config::mask_proxy_url(proxy)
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
