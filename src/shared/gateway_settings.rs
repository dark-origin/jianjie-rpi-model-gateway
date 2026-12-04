//! `settings.json` 的单次读盘：键名常量的唯一归属点。
//!
//! 两条链路共用一个配置键 `rpiModelsGateway`（内含 `proxy` 与 `sync` 两个子域）。
//! 本模块持有一切键名字符串，`sync::settings` 与 `proxy::settings` 只从这里
//! import，二者互相零依赖。
//!
//! 读盘策略：一次读文件、一次解析，同时产出两份配置，避免文件在两次读取间被
//! 改写导致两份配置不一致。文件不存在等价于「未配置」；解析失败降级为空配置
//! 并记录错误——settings.json 由宿主与多个扩展共享，本扩展无权让它整体不可用。

pub use crate::proxy::settings::load_gateway_settings;
pub use crate::proxy::settings::settings_path;
pub use crate::proxy::settings::CachedConfig;

/// 顶层配置键（同时承载 `proxy` 与 `sync`）。
pub const SETTINGS_KEY: &str = "rpiModelsGateway";

/// `proxy` 子域键名。
pub const PROXY_SUBKEY: &str = "proxy";

/// `sync` 子域键名。
pub const SYNC_SUBKEY: &str = "sync";
