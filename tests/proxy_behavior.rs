//! 代理配置的端到端行为：解析真实形状的 settings.json，验证优先级与降级。
//!
//! 网络路径由 `src/proxy_provider.rs` 的单测固定（不可用代理会在建 client 时失败）；
//! 这里只验证「配置读进来之后会怎么判定」，不依赖网络与宿主。
//! 语义对齐 omp：**未命中任何规则的请求直连**，而不是报错。

use jianjie_rpi_models_sync::proxy::settings::{mask_proxy_url, split_target, ProxyConfig};
use serde_json::json;

fn parse(value: serde_json::Value) -> (ProxyConfig, Vec<String>) {
    let (config, errors) = ProxyConfig::from_settings(&value);
    (
        config,
        errors.iter().map(|error| error.to_string()).collect(),
    )
}

#[test]
fn a_realistic_settings_file_matches_the_documented_semantics() {
    let (config, errors) = parse(json!({
        "theme": "dark",
        "rpiModelsGateway": { "proxy": {
            "enabled": true,
            "providers": {
                "zai": "http://127.0.0.1:7890",
                "opencode-go": { "proxy": "http://127.0.0.1:7891" }
            },
            "models": {
                "magpie/auto/glm-5.4": "http://127.0.0.1:7892",
                "magpie/auto/*": "http://127.0.0.1:7893"
            }
        } }
    }));
    assert!(errors.is_empty(), "{errors:?}");
    assert!(config.is_active());

    // provider 级
    assert_eq!(
        config.proxy_for("zai", "glm-4.5"),
        Some("http://127.0.0.1:7890")
    );
    assert_eq!(
        config.proxy_for("opencode-go", "any-model"),
        Some("http://127.0.0.1:7891")
    );
    // 模型级精确优先于通配
    assert_eq!(
        config.proxy_for("magpie", "auto/glm-5.4"),
        Some("http://127.0.0.1:7892")
    );
    // 通配命中但非精确
    assert_eq!(
        config.proxy_for("magpie", "auto/glm-5.3"),
        Some("http://127.0.0.1:7893")
    );
    // 未配置的 provider 完全不代理
    assert_eq!(config.proxy_for("opendesign", "claude-opus-5"), None);

    // 接管清单覆盖 provider 级与模型级涉及的 provider
    assert_eq!(
        config.providers_to_take_over(),
        vec![
            "magpie".to_string(),
            "opencode-go".to_string(),
            "zai".to_string()
        ]
    );
}

#[test]
fn disabling_the_switch_restores_direct_connections() {
    let (config, _) = parse(json!({
        "rpiModelsGateway": { "proxy": {
            "enabled": false,
            "providers": { "zai": "http://127.0.0.1:7890" }
        } }
    }));
    assert!(!config.is_active());
    assert_eq!(config.proxy_for("zai", "glm-4.5"), None);
    assert!(config.providers_to_take_over().is_empty());
}

#[test]
fn an_invalid_entry_does_not_break_the_valid_ones() {
    let (config, errors) = parse(json!({
        "rpiModelsGateway": { "proxy": {
            "providers": {
                "broken": "socks5://127.0.0.1:1080",
                "fine": "http://127.0.0.1:7890"
            }
        } }
    }));
    assert_eq!(config.providers.len(), 1);
    assert_eq!(config.proxy_for("fine", "m"), Some("http://127.0.0.1:7890"));
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("socks5"), "{errors:?}");
    // 写错的 provider 不会被接管，避免出现「注册成功但请求必然失败」。
    assert_eq!(config.providers_to_take_over(), vec!["fine".to_string()]);
}

#[test]
fn model_ids_containing_slashes_survive_target_parsing() {
    assert_eq!(
        split_target("magpie/auto/glm-5.4"),
        Some(("magpie", "auto/glm-5.4"))
    );
    let (config, _) = parse(json!({
        "rpiModelsGateway": { "proxy": { "models": { "magpie/group/fastest-first": "http://p:1" } } }
    }));
    assert_eq!(
        config.proxy_for("magpie", "group/fastest-first"),
        Some("http://p:1")
    );
}

#[test]
fn credentials_never_appear_in_masked_output() {
    let masked = mask_proxy_url("http://user:secret@proxy.local:8080");
    assert_eq!(masked, "http://***@proxy.local:8080");
    assert!(!masked.contains("secret"));
    assert!(!masked.contains("user"));
}

#[test]
fn an_empty_section_is_not_active() {
    let (config, errors) = parse(json!({ "rpiModelsGateway": { "proxy": {} } }));
    assert!(errors.is_empty());
    assert!(!config.is_active());
    assert_eq!(config.providers_to_take_over(), Vec::<String>::new());
}
