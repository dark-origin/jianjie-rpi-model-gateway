//! `sync` 链路：`/models_sync` 的完整实现。
//!
//! 一次命令执行按顺序经过：[`command`]（编排）→ [`probe`]（HTTP 拉取）→
//! [`parse`]（形状归一化）→ [`merge`]（远端为准合并）→ [`command`] 内的写回 →
//! [`report`]（markdown 渲染）。[`settings`] 提供整条链路的行为参数
//! （`rpiModelsGateway.sync` 子域）。

pub mod command;
pub mod merge;
pub mod parse;
pub mod probe;
pub mod report;
pub mod settings;
