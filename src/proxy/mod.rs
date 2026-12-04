//! `proxy` 链路：按 provider / 模型 / 主机粒度的 HTTP 代理。
//!
//! 纯配置驱动，无任何命令。两个生命周期各自一个文件：
//! - 注册期（[`takeover`]）：插件加载时读配置，为涉及的 provider 注册扩展
//!   provider，抢占宿主内置工厂；
//! - 请求期（[`factory`]）：被接管的请求到来时按规则选代理并构建 client，
//!   未命中规则直连。
//!
//! [`settings`] 解析 `rpiModelsGateway.proxy` 子域。

pub mod factory;
pub mod settings;
pub mod takeover;
