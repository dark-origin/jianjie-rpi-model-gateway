//! 跨模块共用的工具函数。
//!
//! 收纳标准：**至少两个模块重复出现**、且与业务语义无关的纯逻辑才进入本目录。
//! 只有一个调用方、或语义上属于某个业务域（如 cost 四键修复、markdown 渲染）
//! 的逻辑留在原模块，不做「以防万一」式的提前抽象。
//!
//! | 模块 | 内容 |
//! |---|---|
//! | [`str_util`] | 字符串过滤（trimmed 非空判定） |
//! | [`env_util`] | 环境变量读取（过滤空值） |
//! | [`json_util`] | `serde_json::Value` 字段读取（trimmed / 类型校验） |
//! | [`time_util`] | Unix 纳秒时间戳 |
//! | [`test_support`] | 测试专用：临时目录与环境变量串行锁 |

pub mod env_util;
pub mod json_util;
pub mod str_util;
pub mod test_support;
pub mod time_util;
