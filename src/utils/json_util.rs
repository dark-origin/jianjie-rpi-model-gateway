//! `serde_json::Value` 字段读取工具。
//!
//! 本扩展在 `Value` 树上直接操作 `models.json` / `settings.json`（不反序列化成
//! 强类型，以保留本地手工维护的未知字段）。随之而来的是大量
//! `get(..).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty())`
//! 形状的读取链，散布在 `command.rs` 与 `proxy_provider.rs` 中。这里收敛为
//! 「字段名 → 带类型校验的读取」四个函数。
//!
//! 统一语义：**字符串一律 trim 后判定非空**（空串视同字段缺失，返回 `None`）；
//! 其他类型做严格类型校验，不猜测、不转换。

use serde_json::Value;

/// 读 trimmed 非空字符串字段；缺失、非字符串、空串或纯空白都返回 `None`。
pub fn str_field<'a>(object: &'a Value, key: &str) -> Option<&'a str> {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// 读布尔字段；缺失或非布尔返回 `None`（不把字符串 `"true"` 当布尔）。
pub fn bool_field(object: &Value, key: &str) -> Option<bool> {
    object.get(key).and_then(Value::as_bool)
}

/// 读无符号整数字段；缺失或非整数返回 `None`（负数与浮点不取整）。
pub fn u64_field(object: &Value, key: &str) -> Option<u64> {
    object.get(key).and_then(Value::as_u64)
}

/// 读对象字段；缺失或非对象返回 `None`。
pub fn object_field<'a>(
    object: &'a Value,
    key: &str,
) -> Option<&'a serde_json::Map<String, Value>> {
    object.get(key).and_then(Value::as_object)
}

/// 从模型数组里取第一个模型的字符串字段（如模型级 `baseUrl` 兜底）。
///
/// 数组缺失、为空或条目上没有该字段都返回 `None`。
pub fn first_array_str_field(object: &Value, array_key: &str, field_key: &str) -> Option<String> {
    object
        .get(array_key)
        .and_then(Value::as_array)
        .and_then(|entries| {
            entries
                .iter()
                .find_map(|entry| str_field(entry, field_key).map(str::to_string))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn str_field_requires_a_trimmed_non_empty_string() {
        let value = json!({"a": " v ", "b": "  ", "c": 1, "d": ""});
        assert_eq!(str_field(&value, "a"), Some("v"));
        assert_eq!(str_field(&value, "b"), None);
        assert_eq!(str_field(&value, "c"), None);
        assert_eq!(str_field(&value, "d"), None);
        assert_eq!(str_field(&value, "missing"), None);
    }

    #[test]
    fn bool_field_is_strict() {
        let value = json!({"a": true, "b": "true"});
        assert_eq!(bool_field(&value, "a"), Some(true));
        assert_eq!(bool_field(&value, "b"), None);
        assert_eq!(bool_field(&value, "missing"), None);
    }

    #[test]
    fn u64_field_rejects_negative_and_float() {
        let value = json!({"a": 5, "b": -1, "c": 1.5});
        assert_eq!(u64_field(&value, "a"), Some(5));
        assert_eq!(u64_field(&value, "b"), None);
        assert_eq!(u64_field(&value, "c"), None);
    }

    #[test]
    fn object_field_requires_an_object() {
        let value = json!({"a": {"k": 1}, "b": [1]});
        assert!(object_field(&value, "a").is_some());
        assert!(object_field(&value, "b").is_none());
    }

    #[test]
    fn first_array_str_field_scans_entries_in_order() {
        let value = json!({"models": [{"baseUrl": ""}, {"baseUrl": " http://x "}]});
        assert_eq!(
            first_array_str_field(&value, "models", "baseUrl").as_deref(),
            Some("http://x")
        );
        // 缺数组 / 空数组都返回 None。
        assert_eq!(first_array_str_field(&json!({}), "models", "baseUrl"), None);
        assert_eq!(
            first_array_str_field(&json!({"models": []}), "models", "baseUrl"),
            None
        );
    }
}
