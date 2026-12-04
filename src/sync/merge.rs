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

use crate::sync::parse::{ModelCostMeta, ModelMeta};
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

/// 把远端模型清单写回一个 provider 的 `models` 数组（完整选项版）。
///
/// `local_models` 是 `models.json` 中该 provider 的 `models` 值（缺失或非数组
/// 时按空数组处理）。返回值中的数组顺序与远端一致，方便人工比对。
///
/// `prune = false` 时不删除远端不再返回的本地模型（对齐
/// `rpiModelsGateway.sync.prune`）；`default_context_window` 用于在远端与
/// 本地都没有 `contextWindow` 时兜底（`0` 表示不兜底）。
pub fn align_models_with(
    local_models: Option<&Value>,
    remote: &[ModelMeta],
    prune: bool,
    default_context_window: u64,
) -> (Value, MergeStats) {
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
                merged.push(Value::Object(build_entry(model, default_context_window)));
            }
        }
    }

    // 合并结束后仍留在 local_by_id 里的条目 = 远端已不提供。
    // prune=false 时保留这些本地独有模型（追加到远端列表之后）。
    let mut kept_local = local_by_id;
    if prune {
        stats.removed = kept_local.len();
    } else {
        for (_, object) in kept_local.drain(..) {
            merged.push(Value::Object(object));
        }
    }
    stats.total = merged.len();
    (Value::Array(merged), stats)
}

/// 远端条目落成本地条目：`id` 在前，其余字段按固定顺序，未知字段不写。
fn build_entry(model: &ModelMeta, default_context_window: u64) -> Map<String, Value> {
    let mut object = Map::new();
    object.insert("id".to_string(), Value::String(model.id.clone()));
    apply_remote_fields(&mut object, model);
    apply_context_fallback(&mut object, default_context_window);
    object
}

/// 远端与本地都没有 `contextWindow` 时的兑底值。
///
/// 仅在新增/更新条目缺少该字段时写入；`0` 表示禁用兑底。
fn apply_context_fallback(object: &mut Map<String, Value>, default_context_window: u64) {
    if default_context_window > 0 && !object.contains_key("contextWindow") {
        object.insert(
            "contextWindow".to_string(),
            Value::from(default_context_window),
        );
    }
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
    // 即使远端不给价格也要调用：本地 `cost` 可能本身残缺（缺 `cacheWrite` 等），
    // 宿主的强类型反序列化会因此让整份 models.json 不可读，必须顺手补齐。
    if let Some(cost) = &model.cost {
        merge_cost(object, cost);
    } else {
        repair_cost(object);
    }
}

/// 修复本地已有的 `cost` 对象：四个必需键缺哪个补 `0.0`。
///
/// 不动没有 `cost` 的模型（不凭空造价格），也不覆盖任何已有值。
fn repair_cost(object: &mut Map<String, Value>) {
    let Some(existing) = object.get("cost").and_then(Value::as_object) else {
        return;
    };
    let missing: Vec<&str> = ["input", "output", "cacheRead", "cacheWrite"]
        .into_iter()
        .filter(|key| !existing.contains_key(*key))
        .collect();
    if missing.is_empty() {
        return;
    }
    merge_cost(object, &ModelCostMeta::default());
}

/// 合并价格。
///
/// **`models.json` 的 `cost` 要么不写，要么四个键全写**：宿主用强类型
/// `rpi_ai::ModelCostRates` 反序列化，它没有给四个字段任何 `#[serde(default)]`，
/// 所以 `{"input":0.1,"output":0.5}` 这种缺键对象会让整份 `models.json`
/// 读取失败（`missing field 'cacheWrite'`）。因此缺失的分项一律以 `0.0` 补齐，
/// 并固定键序 `input` → `output` → `cacheRead` → `cacheWrite`，与宿主文档一致。
fn merge_cost(object: &mut Map<String, Value>, cost: &ModelCostMeta) {
    let existing = object.get("cost").and_then(Value::as_object);
    // 远端一个价格都没给，且本地也从来没有 cost —— 不凭空造出一个 {"input":0,...}。
    if cost.is_empty() && existing.is_none() {
        return;
    }
    let existing_value = |key: &str| {
        existing
            .and_then(|map| map.get(key))
            .and_then(Value::as_f64)
    };
    let mut merged = Map::new();
    for (key, remote) in [
        ("input", cost.input),
        ("output", cost.output),
        ("cacheRead", cost.cache_read),
        ("cacheWrite", cost.cache_write),
    ] {
        // 远端有值就覆盖，否则沿用本地；两者都没有时补 0.0。
        let value = remote.or_else(|| existing_value(key)).unwrap_or(0.0);
        merged.insert(key.to_string(), number_value(value));
    }
    // 保留本地 cost 里的非标准子键（如未来的 tiers），不因本次同步丢掉。
    if let Some(existing) = existing {
        for (key, value) in existing {
            merged.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    object.insert("cost".to_string(), Value::Object(merged));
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
    use crate::sync::parse::parse_models;
    use serde_json::json;

    /// 测试内薄包装：绝大多数合并用例关心的是「默认 prune 行为」，
    /// 显式传 `align_models_with(.., true, 0)` 只会淹没断言主体。
    fn align_models(local_models: Option<&Value>, remote: &[ModelMeta]) -> (Value, MergeStats) {
        align_models_with(local_models, remote, true, 0)
    }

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
        // 远端只有 id；唯一的改动是把本地残缺的 cost 补齐成四个键，
        // 这不是远端数据变化，但确实修复了宿主的可读性。
        assert_eq!(stats.updated, 1);
        assert_eq!(merged[0]["contextWindow"], 123456);
        assert_eq!(merged[0]["maxTokens"], 4096);
        assert_eq!(merged[0]["reasoning"], true);
        assert_eq!(merged[0]["cost"]["input"], 1.0);
        assert_eq!(merged[0]["cost"]["output"], 2.0);
        // 补齐的键以 0.0 落盘，保证宿主强类型反序列化不再失败。
        assert_eq!(merged[0]["cost"]["cacheRead"], 0.0);
        assert_eq!(merged[0]["cost"]["cacheWrite"], 0.0);
        assert_eq!(merged[0]["compat"]["foo"], true);
        assert_eq!(merged[0]["thinkingLevelMap"]["low"], "minimal");
        assert_eq!(merged[0]["headers"]["x-model"], "1");
    }

    #[test]
    fn partial_cost_updates_keep_untouched_subfields() {
        let local = json!([{"id": "m", "cost": {"input": 1.0, "output": 2.0, "cacheRead": 0.5, "cacheWrite": 9.0}}]);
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
        // 远端未给的分项沿用本地值。
        assert_eq!(merged[0]["cost"]["cacheRead"], 0.5);
        assert_eq!(merged[0]["cost"]["cacheWrite"], 9.0);
    }

    #[test]
    fn cost_always_carries_all_four_keys_required_by_the_host_schema() {
        // 宿主用 `ModelCostRates` 强类型反序列化，四个字段都无 serde(default)：
        // 缺任何一个都会导致整份 models.json 读取失败。
        let mut model = remote("m");
        model.cost = Some(ModelCostMeta {
            input: Some(0.15),
            output: None,
            cache_read: Some(0.003),
            cache_write: None,
        });
        let (merged, _) = align_models(None, &[model]);
        let cost = merged[0]["cost"].as_object().expect("cost object");
        for key in ["input", "output", "cacheRead", "cacheWrite"] {
            assert!(cost.contains_key(key), "cost missing {key}: {cost:?}");
            assert!(cost[key].is_number(), "{key} must be a number: {cost:?}");
        }
        assert_eq!(cost["input"], 0.15);
        assert_eq!(cost["output"], 0.0);
        assert_eq!(cost["cacheRead"], 0.003);
        assert_eq!(cost["cacheWrite"], 0.0);
    }

    #[test]
    fn a_local_cost_missing_keys_is_repaired_even_when_the_remote_has_no_cost() {
        // 复现线上报错：本地已有残缺 cost，远端（zai 这类只返回 id 的网关）没有价格。
        let local = json!([{"id": "m", "cost": {"input": 0.0, "output": 0.0, "cacheRead": 0.0}}]);
        let (merged, stats) = align_models(Some(&local), &[remote("m")]);
        assert_eq!(stats.updated, 1, "补齐 serialization 必需字段应算一次更新");
        assert_eq!(merged[0]["cost"]["cacheWrite"], 0.0);
    }

    #[test]
    fn no_cost_is_invented_for_models_that_never_had_one() {
        let (merged, _) = align_models(None, &[remote("m")]);
        assert!(
            merged[0].get("cost").is_none(),
            "不能凭空造 cost: {}",
            merged[0]
        );
    }

    #[test]
    fn unknown_cost_subkeys_survive_alongside_the_four_required_rates() {
        let local = json!([{"id": "m", "cost": {"input": 1.0, "tiers": []}}]);
        let mut model = remote("m");
        model.cost = Some(ModelCostMeta {
            input: Some(2.0),
            output: Some(3.0),
            cache_read: None,
            cache_write: None,
        });
        let (merged, _) = align_models(Some(&local), &[model]);
        assert_eq!(merged[0]["cost"]["input"], 2.0);
        assert!(merged[0]["cost"].get("tiers").is_some());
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
