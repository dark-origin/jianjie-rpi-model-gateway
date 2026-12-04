//! 字符串工具：trimmed 非空判定。
//!
//! 「`trim()` 之后非空」这一判定在配置读取、字段提取中共出现 7 处
//! （`config.rs`、`secret.rs`、`command.rs`、`proxy_provider.rs`），且语义完全
//! 一致：空串与纯空白都视同「没有值」。收敛到一个函数，避免手滑漏掉 `trim()`。

/// 判定字符串 trim 后是否非空。
///
/// 与 `filter(|v| !v.trim().is_empty())` 等价，供 `Option::is_some_and` /
/// `filter` 链直接使用。
pub fn is_trimmed_non_empty(value: &str) -> bool {
    !value.trim().is_empty()
}

/// 取 trimmed 非空字符串；空串或纯空白返回 `None`。
///
/// 典型用法：`json_str_field(provider, "baseUrl").map(str::to_string)`。
pub fn trimmed_non_empty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_strings_are_empty_after_trim() {
        assert!(!is_trimmed_non_empty(""));
        assert!(!is_trimmed_non_empty("   "));
        assert!(!is_trimmed_non_empty("\t\n"));
        assert!(is_trimmed_non_empty("x"));
        assert!(is_trimmed_non_empty(" x "));
    }

    #[test]
    fn trimmed_non_empty_returns_none_for_blank_input() {
        assert_eq!(trimmed_non_empty(""), None);
        assert_eq!(trimmed_non_empty("  "), None);
        assert_eq!(trimmed_non_empty(" v "), Some("v"));
    }
}
