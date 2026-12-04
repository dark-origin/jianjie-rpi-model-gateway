//! 两条业务链路（`sync` 与 `proxy`）共用的地基设施。
//!
//! 本模块只承载「两条链路都需要」的能力；只被一个链路使用的逻辑留在该链路
//! 目录内，避免 shared 变成无主杂物间。

pub mod agent_dir;
pub mod gateway_settings;
pub mod models_doc;
pub mod secret;
