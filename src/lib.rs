//! jianjie-rpi-models-sync：rpi 原生扩展。
//!
//! 唯一能力：斜杠命令 `/models_sync`。执行时遍历 `models.json` 中每个
//! provider，用它的 `baseUrl` 与 `apiKey` 请求远端 `/models`，再以远端清单为准
//! 全量对齐本地模型列表（含删除远端已下线的条目），最后热加载模型目录。
//!
//! 行为边界（详见 `doc/models-sync-plan.md`）：
//! - 不读 `auth.json`，凭据只来自 `models.json` 的 `apiKey`；
//! - 不做备份，直接原子写入；
//! - 探测失败的 provider 保持原样，绝不因网络故障删除模型。
#![forbid(unsafe_code)]

pub mod command;
pub mod config;
pub mod merge;
pub mod parse;
pub mod probe;
pub mod proxy_config;
pub mod proxy_provider;
pub mod report;
pub mod secret;
pub mod store;
pub mod sync_config;
pub mod utils;

use rpi_plugin_sdk::{CommandHandlerFn, PluginApi, RuntimeActionId, StbStringRef};

/// 命令名。宿主比较时会剥掉前导 `/`，因此 `models_sync` 对应 `/models_sync`。
const COMMAND_NAME: &str = "models_sync";

/// 命令描述，展示在 `/` 补全列表里。
const COMMAND_DESCRIPTION: &str = "Sync models.json with every provider's remote /models endpoint";

// 统一 ABI 入口：声明优先级与平台，注册唯一命令。
//
// 用 SDK 的 `export_plugin!` 导出入口，裸指针解引用收敛在 SDK 内部，本 crate
// 保持 `#![forbid(unsafe_code)]`。
rpi_plugin_sdk::export_plugin!(|api| {
    if let Some(declare) = api.declare {
        let status = declare(StbStringRef::from_str(
            r#"{"priority":60,"platforms":["windows","macos","linux"]}"#,
        ));
        if status != 0 {
            return status;
        }
    }
    let Some(register_command) = api.register_command else {
        // 老宿主没有命令注册槽位：本扩展没有其他能力，直接报失败而不是假装加载成功。
        return -1;
    };
    // 先记下宿主入口，命令回调才有办法调 ReloadModels。
    remember_host_api(api);
    let rc = register_command(
        StbStringRef::from_str(COMMAND_NAME),
        StbStringRef::from_str(COMMAND_DESCRIPTION),
        models_sync_command as CommandHandlerFn,
    );
    if rc != 0 {
        return rc;
    }
    // 代理接管：仅当 settings.json 的 rpiModelsGateway.proxy 有有效配置时才注册 provider。
    // 注册失败不阻断插件加载（否则写错一个代理地址就会让 /models_sync 也不能用）。
    report_proxy_registration();
    0
});

/// 执行代理 provider 注册并把摘要写到 stderr。
///
/// 宿主不会把插件注册期的 stderr 吞掉（它们是本进程输出），用户可以直接在终端
/// 看到「已接管哪些 provider」与配置错误，不用再去翻会话。
fn report_proxy_registration() {
    let api_snapshot = match HOST_API.lock() {
        Ok(slot) => *slot,
        Err(poison) => *poison.into_inner(),
    };
    let Some(api) = api_snapshot else {
        return;
    };
    let (taken_over, notes) = proxy_provider::register_all(&api);
    for note in &notes {
        eprintln!("rpiModelsGateway: {note}");
    }
    if taken_over.is_empty() {
        return;
    }
    // 只输出 provider id，不输出代理地址，避免凭据进终端历史。
    eprintln!(
        "rpiModelsGateway: proxying {} provider(s): {}",
        taken_over.len(),
        taken_over.join(", ")
    );
    eprintln!(
        "rpiModelsGateway: config is read at request time; run /reload after adding a provider"
    );
}

rpi_plugin_sdk::string_handler! {
fn models_sync_command(raw, out, _user_data) {
    // 命令不接受任何参数：入参信封里的 args 一律忽略，避免出现未定义的参数语义。
    let _ = raw;
    // 热加载需要宿主的 runtime action；注册期无法把 &PluginApi 带进回调，因此
    // 通过一个只在本进程内有效的静态快照传递。快照为空时降级为提示重启。
    let reload = || reload_models();
    let report = command::run_default(reload);
    out.write(command_payload(&report.to_markdown()));
    0
}
}

/// 构造命令回调的输出信封。
///
/// `markdown: true` 必须显式给：宿主只在它为 `true` 时才用 markdown 组件渲染
/// （`rpi-cli` 的 `handle_extension_ui_result`），否则降级成纯文本 note，表格
/// 的 `|` 不会被排成表格。这个字段曾漏过一次，单测锁死。
fn command_payload(markdown_text: &str) -> String {
    serde_json::json!({
        "kind": "message",
        "text": markdown_text,
        "markdown": true,
    })
    .to_string()
}

/// 注册期保存的宿主调用入口。
///
/// 命令回调拿不到 `&PluginApi`，而 `PluginApi` 是 `Copy` 的函数指针集合；这里
/// 只存下来自最近一次注册的那一份。不用 `Mutex<Option<PluginApi>>` 以外的同步
/// 原语：命令只在 TUI 线程触发，写入发生在注册期，读写不会重叠。
static HOST_API: std::sync::Mutex<Option<PluginApi>> = std::sync::Mutex::new(None);

/// 记录注册期的 API 快照，供命令回调调用 `ReloadModels`。
///
/// 在 `rpi_plugin_register` 里调用；未调用时 `reload_models` 返回 `None`，
/// 用户看到的是「重启 rpi 生效」而不是报错。
pub fn remember_host_api(api: &PluginApi) {
    if let Ok(mut slot) = HOST_API.lock() {
        *slot = Some(*api);
    }
}

/// 调用 `ReloadModels` 让宿主重新读取模型目录。
///
/// 返回给用户看的一行文案；宿主不支持该 action 时返回降级提示，不影响写入结果。
fn reload_models() -> Option<String> {
    let api = HOST_API.lock().ok().and_then(|slot| *slot)?;
    let (rc, text) = rpi_plugin_sdk::call_action!(api, RuntimeActionId::ReloadModels, "{}");
    if rc != 0 {
        return Some(format!("宿主未能热加载（{text}），重启 rpi 后生效。"));
    }
    let count = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| value.get("models").and_then(serde_json::Value::as_u64));
    Some(match count {
        Some(count) => format!("宿主已热加载：models={count}"),
        None => "宿主已热加载模型目录。".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_name_matches_the_documented_slash_command() {
        assert_eq!(COMMAND_NAME, "models_sync");
        assert_eq!(format!("/{COMMAND_NAME}"), "/models_sync");
    }

    #[test]
    fn reload_without_a_registered_api_degrades_to_none() {
        // 测试进程里没有注册过宿主 API 快照。
        assert!(reload_models().is_none());
    }

    #[test]
    fn command_payload_opts_into_markdown_rendering() {
        let payload: serde_json::Value =
            serde_json::from_str(&command_payload("| a | b |\n|---|---|\n| 1 | 2 |"))
                .expect("valid json");
        assert_eq!(payload["kind"], "message");
        // 缺了这个字段，宿主会走纯文本 note 分支，表格不渲染。
        assert_eq!(payload["markdown"], true);
        assert!(payload["text"]
            .as_str()
            .is_some_and(|text| text.contains("| a | b |")));
    }
}
