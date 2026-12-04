//! 环境变量读取工具。
//!
//! 「读环境变量并把空值视同未设置」这一规则在两处独立实现过
//! （`config.rs::non_empty_var` 与 `secret.rs::lookup`）：一处用于目录覆盖，
//! 一处用于密钥展开。规则虽小，但「空值视同未设置」是**语义决定**（否则
//! `RPI_CODING_AGENT_DIR=""` 会覆盖出空路径），必须只写一遍。

/// 读取环境变量并过滤空值（空串与纯空白视同未设置）。
pub fn non_empty_var(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_support::with_env_vars;

    #[test]
    fn empty_and_missing_variables_both_yield_none() {
        with_env_vars(&[("UTILS_TEST_VAR", "")], || {
            assert_eq!(non_empty_var("UTILS_TEST_VAR"), None);
            assert_eq!(non_empty_var("UTILS_TEST_DEFINITELY_MISSING"), None);
        });
    }

    #[test]
    fn a_set_variable_with_content_is_returned() {
        with_env_vars(&[("UTILS_TEST_VAR", "  value  ")], || {
            // 原样返回，不做 trim：调用方（如路径解析）自己决定要不要去空白。
            assert_eq!(
                non_empty_var("UTILS_TEST_VAR").as_deref(),
                Some("  value  ")
            );
        });
    }
}
