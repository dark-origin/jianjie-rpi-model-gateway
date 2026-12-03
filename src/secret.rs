//! `apiKey` / `headers` 的配置值展开与日志脱敏。
//!
//! 规则与宿主 `rpi_cli::config::resolve_config_value` 的 `$ENV` 分支一致：
//! `$VAR`、`${VAR}` 从进程环境取值；`$$` → `$`，`$!` → `!`；任一被引用的变量
//! 未定义则整体解析失败（不是替换成空串）。
//!
//! 刻意**不实现** `!command` 展开：那会让一次 `/models_sync` 触发任意 shell
//! 执行。`!` 开头的值这里按字面量处理，由调用方判定为不可用凭据。
//!
//! 本模块不读也不写日志，只提供脱敏工具。

/// 展开 `$VAR` / `${VAR}` 形式的配置值。
///
/// 返回 `None` 表示该值不可用（引用了未定义的变量，或展开后为空）。
pub fn expand_env(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if ch != '$' {
            out.push(ch);
            continue;
        }
        match chars.peek().copied() {
            // `$$` 转义为字面 `$`。
            Some((_, '$')) => {
                chars.next();
                out.push('$');
            }
            // `$!` 转义为字面 `!`。
            Some((_, '!')) => {
                chars.next();
                out.push('!');
            }
            // `${NAME}`
            Some((_, '{')) => {
                chars.next();
                let mut name = String::new();
                let mut closed = false;
                for (_, inner) in chars.by_ref() {
                    if inner == '}' {
                        closed = true;
                        break;
                    }
                    name.push(inner);
                }
                if !closed {
                    return None;
                }
                out.push_str(&lookup(&name)?);
            }
            // `$NAME`
            Some((_, next)) if next.is_ascii_alphabetic() || next == '_' => {
                let mut name = String::new();
                while let Some((_, inner)) = chars.peek().copied() {
                    if inner.is_ascii_alphanumeric() || inner == '_' {
                        name.push(inner);
                        chars.next();
                    } else {
                        break;
                    }
                }
                out.push_str(&lookup(&name)?);
            }
            // 孤立 `$`：按字面量保留，与宿主的保守行为一致。
            _ => {
                let _ = index;
                out.push('$');
            }
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// 读取环境变量，未定义或空值时返回 `None`。
fn lookup(name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

/// 把密钥掩码成可写进报告的短串。
///
/// 官方示例值（`sk-...` 之类）只保留尾部 4 位；过短的串整体打码，避免把
/// 一个 6 字符的密钥暴露 2/3。报告中本函数只是兜底，正常路径不输出密钥。
pub fn mask(secret: &str) -> String {
    let text = secret.trim();
    if text.is_empty() {
        return "<empty>".to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= 8 {
        return "****".to_string();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("****{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 环境变量在测试进程内共享，涉及设置变量的用例统一串行。
    fn with_vars<T>(vars: &[(&str, &str)], body: impl FnOnce() -> T) -> T {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
        let previous: Vec<(String, Option<std::ffi::OsString>)> = vars
            .iter()
            .map(|(name, _)| ((*name).to_string(), std::env::var_os(name)))
            .collect();
        for (name, value) in vars {
            std::env::set_var(name, value);
        }
        let result = body();
        for (name, value) in previous {
            match value {
                Some(value) => std::env::set_var(&name, value),
                None => std::env::remove_var(&name),
            }
        }
        result
    }

    #[test]
    fn plain_literal_is_returned_trimmed() {
        assert_eq!(expand_env("  sk-literal  ").as_deref(), Some("sk-literal"));
    }

    #[test]
    fn braced_and_bare_variables_expand() {
        with_vars(&[("MODELS_SYNC_TEST_KEY", "sk-abc")], || {
            assert_eq!(
                expand_env("${MODELS_SYNC_TEST_KEY}").as_deref(),
                Some("sk-abc")
            );
            assert_eq!(
                expand_env("$MODELS_SYNC_TEST_KEY").as_deref(),
                Some("sk-abc")
            );
        });
    }

    #[test]
    fn undefined_variable_makes_the_whole_value_unusable() {
        with_vars(&[], || {
            assert_eq!(expand_env("$MODELS_SYNC_MISSING_KEY"), None);
            assert_eq!(expand_env("prefix-${MODELS_SYNC_MISSING_KEY}"), None);
        });
    }

    #[test]
    fn escapes_are_literal() {
        assert_eq!(expand_env("a$$b").as_deref(), Some("a$b"));
        assert_eq!(expand_env("a$!b").as_deref(), Some("a!b"));
    }

    #[test]
    fn empty_and_blank_values_are_unusable() {
        assert_eq!(expand_env(""), None);
        assert_eq!(expand_env("   "), None);
    }

    #[test]
    fn mask_keeps_only_the_tail() {
        assert_eq!(mask("sk-0123456789abcdef"), "****cdef");
        assert_eq!(mask("short"), "****");
        assert_eq!(mask(""), "<empty>");
    }
}
