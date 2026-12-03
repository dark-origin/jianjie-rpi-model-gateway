//! 合并策略：以远端为准，把 `models.json` 的模型列表对齐到远端清单。
//!
//! 规则（对应计划 3.5 节）：
//! - 远端有、本地无 → 追加；
//! - 远端有、本地有 → 逐字段「远端有值才覆盖」，本地独有字段保留
//!   （`compat`、`thinkingLevelMap`、模型级 `headers`、模型级 `baseUrl` 等）；
//! - 远端无、本地有 → 删除；
//! - provider 探测失败 / 超时 / 空列表 → 该 provider 完全不改。
//!
//! 这里只做「值层面」的合并，不碰 provider 级字段；写入由 [`crate::store`] 负责。

use crate::parse::{ModelCostMeta, ModelMeta};
use serde_json::{Map, Value};

/// 单个 provider 的合并统计。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MergeStats {
    /// 新增的模型数。
    pub added: usize,
    /// 已存在且被更新的模型数。
    pub updated: usize,
    /// 因远端不再返回而被删除的模型数。
    pub removed: usize,
    /// 合并后该 provider 的模型总数。
    pub total: usize,
}

/// 把远端模型清单写回一个 provider 的 `models` 数组。
///
/// `local_models` 是 `models.json` 中该 provider 的 `models` 值（缺失或非数组
/// 时按空数组处理）。返回值中的数组顺序与远端一致，方便人工比对。
pub fn align_models(local_models: Option<&Value>, remote: &[ModelMeta]) -> (Value, MergeStats) {
    let mut stats = MergeStats::default();
    // 保留本地条目及其顺序无关（结果顺序取远端），这里只需要按 id 查旧值。
    let mut local_by_id: Vec<(String, Map<String, Value>)> = Vec::new();
    if let Some(Value::Array(entries)) = local_models {
        for entry in entries {
            let Some(object) = entry.as_object() else {
                continue;
            };
            let Some(id) = object.get("id").and_then(Value::as_str) else {
                continue;
            };
            local_by_id.push((id.to_string(), object.clone()));
        }
    }

    let mut merged = Vec::with_capacity(remote.len());
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for model in remote {
        // 防御性去重：`parse_models` 已经排过序去过重，但本函数是公开入口，
        // 直接传入重复 id 时也不能让写回结果出现重复条目。
        if !seen.insert(model.id.as_str()) {
            continue;
        }
        match local_by_id.iter().position(|(id, _)| id == &model.id) {
            Some(index) => {
                let (_, object) = local_by_id.remove(index);
                let (next, changed) = update_entry(object, model);
                if changed {
                    stats.updated += 1;
                }
                merged.push(Value::Object(next));
            }
            None => {
                stats.added += 1;
                merged.push(Value::Object(build_entry(model)));
            }
        }
    }

    // 合并结束后仍留在 local_by_id 里的条目 = 远端已不提供 → 删除。
    stats.removed = local_by_id.len();
    stats.total = merged.len();
    (Value::Array(merged), stats)
}

/// 远端条目落成本地条目：`id` 在前，其余字段按固定顺序，未知字段不写。
fn build_entry(model: &ModelMeta) -> Map<String, Value> {
    let mut object = Map::new();
    object.insert("id".to_string(), Value::String(model.id.clone()));
    apply_remote_fields(&mut object, model);
    object
}

/// 在本地既有条目上「有则覆盖」，返回是否真的发生变化。
///
/// 只在内容确实不同时返回 `true`，避免把「远端没给这个字段」误计成更新。
fn update_entry(mut object: Map<String, Value>, model: &ModelMeta) -> (Map<String, Value>, bool) {
    let before = object.clone();
    apply_remote_fields(&mut object, model);
    let changed = object != before;
    (object, changed)
}

/// 把远端已知字段合并进条目。
///
/// 每个字段独立判定：远端给出可信值就覆盖，否则**保留本地值**（不删除）。
fn apply_remote_fields(object: &mut Map<String, Value>, model: &ModelMeta) {
    if let Some(name) = &model.name {
        object.insert("name".to_string(), Value::String(name.clone()));
    }
    if let Some(value) = model.context_window {
        object.insert("contextWindow".to_string(), Value::from(value));
    }
    if let Some(value) = model.max_tokens {
        object.insert("maxTokens".to_string(), Value::from(value));
    }
    if let Some(value) = model.reasoning {
        object.insert("reasoning".to_string(), Value::Bool(value));
    }
    if let Some(input) = &model.input {
        object.insert(
            "input".to_string(),
            Value::Array(
                input
                    .iter()
                    .map(|kind| Value::String(kind.clone()))
                    .collect(),
            ),
        );
    }
    if let Some(cost) = &model.cost {
        merge_cost(object, cost);
    }
}

/// 合并价格：逐项覆盖，本地已有但远端未给的子字段保留。
fn merge_cost(object: &mut Map<String, Value>, cost: &ModelCostMeta) {
    let mut existing = object
        .get("cost")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (key, value) in [
        ("input", cost.input),
        ("output", cost.output),
        ("cacheRead", cost.cache_read),
        ("cacheWrite", cost.cache_write),
    ] {
        if let Some(value) = value {
            existing.insert(key.to_string(), number_value(value));
        }
    }
    if !existing.is_empty() {
        object.insert("cost".to_string(), Value::Object(existing));
    }
}

/// 价格写成 JSON 数字。
///
/// 用 `from_f64` 而不是手拼字符串：`from_f64` 走 serde_json 的最短往返表示，
/// `1.19516` 不会写成 `1.1951600000000001`。
fn number_value(value: f64) -> Value {
    serde_json::Number::from_f64(value)
        .map(Value::Number)
        .unwrap_or_else(|| Value::from(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse_models;
    use serde_json::json;

    fn remote(model: &str) -> ModelMeta {
        ModelMeta {
            id: model.to_string(),
            name: None,
            context_window: None,
            max_tokens: None,
            reasoning: None,
            input: None,
            cost: None,
        }
    }

    #[test]
    fn new_remote_models_are_appended() {
        let local = json!([{"id": "keep", "contextWindow": 100}]);
        let (merged, stats) = align_models(Some(&local), &[remote("keep"), remote("fresh")]);
        assert_eq!(stats.added, 1);
        assert_eq!(stats.updated, 0);
        assert_eq!(stats.removed, 0);
        assert_eq!(stats.total, 2);
        let ids: Vec<&str> = merged
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["id"].as_str().unwrap())
            .collect();
        // 顺序取远端，便于人工比对。
        assert_eq!(ids, vec!["keep", "fresh"]);
    }

    #[test]
    fn local_only_models_are_removed() {
        let local = json!([{"id": "gone"}, {"id": "kept"}]);
        let (merged, stats) = align_models(Some(&local), &[remote("kept")]);
        assert_eq!(stats.removed, 1);
        assert_eq!(stats.total, 1);
        assert_eq!(merged.as_array().unwrap()[0]["id"], "kept");
    }

    #[test]
    fn remote_values_overwrite_local_ones() {
        let local = json!([{"id": "m", "contextWindow": 1, "name": "Old"}]);
        let mut model = remote("m");
        model.context_window = Some(200_000);
        model.name = Some("New".to_string());
        let (merged, stats) = align_models(Some(&local), &[model]);
        assert_eq!(stats.updated, 1);
        assert_eq!(merged[0]["contextWindow"], 200_000);
        assert_eq!(merged[0]["name"], "New");
    }

    #[test]
    fn fields_the_remote_omits_keep_their_local_value() {
        let local = json!([{
            "id": "m",
            "contextWindow": 123456,
            "maxTokens": 4096,
            "reasoning": true,
            "input": ["text", "image"],
            "cost": {"input": 1.0, "output": 2.0},
            "compat": {"foo": true},
            "thinkingLevelMap": {"low": "minimal"},
            "headers": {"x-model": "1"}
        }]);
        let (merged, stats) = align_models(Some(&local), &[remote("m")]);
        // 远端只有 id，没有任何字段变化 → 不计为更新。
        assert_eq!(stats.updated, 0);
        assert_eq!(merged[0]["contextWindow"], 123456);
        assert_eq!(merged[0]["maxTokens"], 4096);
        assert_eq!(merged[0]["reasoning"], true);
        assert_eq!(merged[0]["cost"]["input"], 1.0);
        assert_eq!(merged[0]["compat"]["foo"], true);
        assert_eq!(merged[0]["thinkingLevelMap"]["low"], "minimal");
        assert_eq!(merged[0]["headers"]["x-model"], "1");
    }

    #[test]
    fn partial_cost_updates_keep_untouched_subfields() {
        let local = json!([{"id": "m", "cost": {"input": 1.0, "cacheWrite": 9.0}}]);
        let mut model = remote("m");
        model.cost = Some(ModelCostMeta {
            input: Some(3.0),
            output: Some(4.0),
            cache_read: None,
            cache_write: None,
        });
        let (merged, _) = align_models(Some(&local), &[model]);
        assert_eq!(merged[0]["cost"]["input"], 3.0);
        assert_eq!(merged[0]["cost"]["output"], 4.0);
        assert_eq!(merged[0]["cost"]["cacheWrite"], 9.0);
    }

    #[test]
    fn duplicate_remote_ids_collapse_to_the_first_entry() {
        let (merged, stats) = align_models(None, &[remote("dup"), remote("dup"), remote("other")]);
        assert_eq!(stats.total, 2);
        assert_eq!(merged.as_array().unwrap().len(), 2);
    }

    #[test]
    fn malformed_local_entries_are_ignored_not_fatal() {
        let local = json!([{"no_id": true}, "string", {"id": "m"}]);
        let (merged, stats) = align_models(Some(&local), &[remote("m")]);
        assert_eq!(stats.total, 1);
        assert_eq!(merged[0]["id"], "m");
    }

    #[test]
    fn missing_local_models_value_behaves_like_an_empty_list() {
        let (merged, stats) = align_models(None, &[remote("a"), remote("b")]);
        assert_eq!(stats.added, 2);
        assert_eq!(stats.total, 2);
        assert!(merged.is_array());
    }

    #[test]
    fn empty_remote_list_is_reported_separately_by_the_caller() {
        // 合并层不吞掉「空列表」这个信号：调用方据此决定跳过该 provider。
        let local = json!([{"id": "a"}]);
        let (merged, stats) = align_models(Some(&local), &[]);
        assert_eq!(stats.removed, 1);
        assert_eq!(stats.total, 0);
        assert_eq!(merged, json!([]));
    }

    #[test]
    fn parsed_remote_entries_merge_without_losing_unknown_local_keys() {
        let remote = parse_models(r#"{"data":[{"id":"m","limit":{"context":1000,"output":100}}]}"#)
            .expect("parses");
        let local = json!([{"id": "m", "customField": {"keep": true}}]);
        let (merged, stats) = align_models(Some(&local), &remote);
        assert_eq!(stats.updated, 1);
        assert_eq!(merged[0]["contextWindow"], 1000);
        assert_eq!(merged[0]["maxTokens"], 100);
        assert_eq!(merged[0]["customField"]["keep"], true);
    }
}
