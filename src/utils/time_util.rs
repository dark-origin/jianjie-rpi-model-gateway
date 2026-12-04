//! 时间工具。
//!
//! 「当前 Unix 纳秒时间戳」被临时文件命名与测试目录命名重复使用（`store.rs`、
//! `command.rs` 测试、`proxy_config.rs` 测试）。用途只有一个：让名字在进程内
//! 唯一，避免并发测试/写入互相踩踏。时钟回拨时兜底为 0，只损失唯一性，不 panic。

/// 当前 Unix 时间纳秒数；时钟早于 epoch 时返回 0。
pub fn unix_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_positive_and_monotonic_enough_for_names() {
        let first = unix_nanos();
        assert!(first > 0, "test clock must be past the epoch");
        let second = unix_nanos();
        assert!(second >= first);
    }
}
