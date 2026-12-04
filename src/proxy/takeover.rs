//! 注册期接管：为配置了代理的 provider 注册同名扩展 provider。
//!
//! 做法：为「配置了代理」的 provider 注册一个与它**同名、同 api** 的扩展 provider。
//! 宿主按 `(provider_id, api)` 优先选中扩展实现
//! （`rpi-runtime/src/provider/factories.rs:181`：扩展工厂先于内置协议工厂），
//! 于是该 provider 的请求会经过 [`crate::proxy::factory`]。
//!
//! `request` / `stream` 两个 ABI 入口由 SDK 的
//! [`rpi_plugin_sdk::provider_callbacks!`] 宏生成：裸指针解引用发生在 SDK 的宏
//! 展开里，本 crate 因此可以保持 `#![forbid(unsafe_code)]`。

use crate::proxy::factory::{config_errors, current_config};
use rpi_plugin_sdk::PluginApi;

/// 注册成功返回码（宿主约定）。
const REGISTER_OK: i32 = 0;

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
    use crate::shared::models_doc::ModelsDoc;
    use crate::utils::json_util::{first_array_str_field, str_field};
    let path = crate::shared::agent_dir::models_path().ok()?;
    let doc = ModelsDoc::load(&path).ok()?;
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
    use crate::shared::models_doc::ModelsDoc;
    let Ok(path) = crate::shared::agent_dir::models_path() else {
        return serde_json::Value::Array(Vec::new());
    };
    let Ok(doc) = ModelsDoc::load(&path) else {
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

// SDK 宏生成 `request` / `stream` 两个 extern "C" 入口，转发给请求期工厂。
rpi_plugin_sdk::provider_callbacks!(select_factory = crate::proxy::factory::select_factory);

#[cfg(test)]
mod tests {
    #[test]
    fn takeover_module_reexports_are_wired() {
        // 编译期证明 proxy::takeover 的公开面可达（register_all 在 lib 测试里
        // 无法真正调用——它需要宿主 PluginApi，这里只固定「符号存在」）。
        let _: fn(&rpi_plugin_sdk::PluginApi) -> (Vec<String>, Vec<String>) = super::register_all;
    }
}
