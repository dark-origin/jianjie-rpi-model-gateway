//! 远端模型响应的形状归一化。
//!
//! 实测四种 provider 的 `/models` 返回互不相同，但都能映射到 `models.json`
//! 的 `ModelDefinition` 字段子集：
//!
//! | provider | 关键字段 |
//! | --- | --- |
//! | zai | 只有 `id` |
//! | opencode-go | `name` / `limit.{context,output}` / `modalities.input` / `capabilities.reasoning` / `cost.text.*.price` |
//! | magpie | `display_name` / `context_window` / `max_output_tokens` / `modalities.input` / `reasoning` / `pricing.*`（每 token） |
//! | opendesign | `architecture.input_modalities` / `metadata.{context_limit,output_budget}` |
//!
//! 归一化原则：**推导不出就返回 `None`**，由合并层保留本地既有值。禁止用
//! `0` 或 `false` 冒充「未知」，否则一次探测就会把用户手工维护的真实数值覆盖掉。

use serde_json::Value;

/// 一个远端模型条目归一化后的结果。
///
/// 字段与 `models.json` 的 `ModelDefinition` 同名，`None` 表示远端没有给出
/// 可信值。
#[derive(Debug, Clone, PartialEq)]
pub struct ModelMeta {
    /// 模型 id（必需，剥掉 `models/` 前缀）。
    pub id: String,
    /// 展示名。
    pub name: Option<String>,
    /// 上下文窗口（token）。
    pub context_window: Option<u64>,
    /// 单次最大输出（token）。
    pub max_tokens: Option<u64>,
    /// 是否支持推理。
    pub reasoning: Option<bool>,
    /// 输入模态，归一为 `text` / `image` 子集。
    pub input: Option<Vec<String>>,
    /// 价格（USD / 百万 token）。
    pub cost: Option<ModelCostMeta>,
}

/// 归一化后的价格，单位统一为 USD / 百万 token。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModelCostMeta {
    /// 输入价格。
    pub input: Option<f64>,
    /// 输出价格。
    pub output: Option<f64>,
    /// 缓存读取价格。
    pub cache_read: Option<f64>,
    /// 缓存写入价格。
    pub cache_write: Option<f64>,
}

impl ModelCostMeta {
    /// 四个价格字段全空时视为「没有可信价格」。
    pub fn is_empty(&self) -> bool {
        self.input.is_none()
            && self.output.is_none()
            && self.cache_read.is_none()
            && self.cache_write.is_none()
    }
}

/// 解析错误。
#[derive(Debug)]
pub enum ParseError {
    /// 响应体不是合法 JSON。
    InvalidJson(String),
    /// 既没有 `data` 数组也没有 `models` 数组。
    MissingModelArray,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidJson(detail) => write!(f, "invalid JSON: {detail}"),
            Self::MissingModelArray => {
                write!(f, "model response has no data or models array")
            }
        }
    }
}

impl std::error::Error for ParseError {}

/// 解析一个 `/models` 响应体。
///
/// 结果按 `id` 排序并去重，与宿主 `provider_probe::parse_models` 一致：同一
/// provider 返回重复 id 时只保留首条，保证写回不会产生重复条目。
pub fn parse_models(body: &str) -> Result<Vec<ModelMeta>, ParseError> {
    let value: Value =
        serde_json::from_str(body).map_err(|error| ParseError::InvalidJson(error.to_string()))?;
    let entries = value
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| value.get("models").and_then(Value::as_array))
        .ok_or(ParseError::MissingModelArray)?;

    let mut models: Vec<ModelMeta> = entries.iter().filter_map(parse_entry).collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    Ok(models)
}

/// 归一化单个条目；缺 id 的条目直接丢弃。
fn parse_entry(entry: &Value) -> Option<ModelMeta> {
    let id = string_at(entry, &["id"])
        .or_else(|| string_at(entry, &["slug"]))
        .or_else(|| string_at(entry, &["name"]))?;
    let id = id.strip_prefix("models/").unwrap_or(&id).trim().to_string();
    if id.is_empty() {
        return None;
    }
    Some(ModelMeta {
        name: display_name(entry, &id),
        context_window: u64_at(
            entry,
            &[
                &["contextWindow"],
                &["context_window"],
                &["context_length"],
                &["max_input_tokens"],
                &["limit", "context"],
                &["metadata", "context_limit"],
            ],
        ),
        max_tokens: u64_at(
            entry,
            &[
                &["maxTokens"],
                &["max_tokens"],
                &["max_output_tokens"],
                &["output"],
                &["limit", "output"],
                &["metadata", "output_budget"],
            ],
        ),
        reasoning: bool_at(entry, &["reasoning"])
            .or_else(|| bool_at(entry, &["capabilities", "reasoning", "supported"])),
        input: input_modalities(entry),
        cost: model_cost(entry),
        id,
    })
}

/// 展示名：`name` → `display_name` → `magpie_label`；与 id 相同则不写。
fn display_name(entry: &Value, id: &str) -> Option<String> {
    let name = string_at(entry, &["name"])
        .or_else(|| string_at(entry, &["display_name"]))
        .or_else(|| string_at(entry, &["magpie_label"]))?;
    let name = name.trim();
    if name.is_empty() || name == id {
        None
    } else {
        Some(name.to_string())
    }
}

/// 输入模态归一化。
///
/// 远端会写 `image/jpeg`、`file`、`pdf`、`audio` 等细分类型，而 `models.json`
/// 只区分 `text` 与非文本输入，因此除 `text` 外统一折叠成 `image`。没有任何
/// 模态信息时返回 `None`，不擅自断言「只支持文本」。
fn input_modalities(entry: &Value) -> Option<Vec<String>> {
    let list = entry
        .get("modalities")
        .and_then(|value| value.get("input"))
        .and_then(Value::as_array)
        .or_else(|| {
            entry
                .get("architecture")
                .and_then(|value| value.get("input_modalities"))
                .and_then(Value::as_array)
        })?;
    let mut has_text = false;
    let mut has_other = false;
    for value in list {
        let Some(kind) = value.as_str() else { continue };
        let kind = kind.trim().to_ascii_lowercase();
        if kind.is_empty() {
            continue;
        }
        if kind == "text" {
            has_text = true;
        } else {
            has_other = true;
        }
    }
    if !has_text && !has_other {
        return None;
    }
    let mut out = Vec::new();
    // 宿主约定 text 在前，便于人读与 diff。
    if has_text || !has_other {
        out.push("text".to_string());
    }
    if has_other {
        out.push("image".to_string());
    }
    Some(out)
}

/// 价格归一化，单位统一成 USD / 百万 token。
///
/// 单位按**字段来源**判定，不做 per-provider 假设：
/// - `pricing.prompt` / `pricing.completion` / `pricing.input_cache_read`
///   （OpenAI 风格）是 **每 token**，乘 1e6；
/// - `cost.text.input.price` / `cost.text.output.price` / `cost.text.input.cache.read`
///   已是 **每百万 token**，直取；
/// - `cost.input` / `cost.output` / `cost.cacheRead` / `cost.cacheWrite`
///   已是每百万 token，直取。
fn model_cost(entry: &Value) -> Option<ModelCostMeta> {
    let from_per_token = || {
        let pricing = entry.get("pricing")?;
        Some(ModelCostMeta {
            input: f64_at(pricing, &["prompt"]).map(per_token_to_per_million),
            output: f64_at(pricing, &["completion"]).map(per_token_to_per_million),
            cache_read: f64_at(pricing, &["input_cache_read"]).map(per_token_to_per_million),
            cache_write: f64_at(pricing, &["input_cache_write"]).map(per_token_to_per_million),
        })
    };
    let from_text_prices = || {
        let text = entry.get("cost")?.get("text")?;
        Some(ModelCostMeta {
            input: f64_at(text, &["input", "price"]),
            output: f64_at(text, &["output", "price"]),
            cache_read: f64_at(text, &["input", "cache", "read"]),
            cache_write: f64_at(text, &["input", "cache", "write"]),
        })
    };
    let from_flat_cost = || {
        let cost = entry.get("cost")?;
        Some(ModelCostMeta {
            input: f64_at(cost, &["input"]),
            output: f64_at(cost, &["output"]),
            cache_read: f64_at(cost, &["cacheRead"]),
            cache_write: f64_at(cost, &["cacheWrite"]),
        })
    };
    // 依次尝试三种来源，取第一个「至少有一个价格」的结果。
    [from_text_prices(), from_flat_cost(), from_per_token()]
        .into_iter()
        .flatten()
        .find(|cost| !cost.is_empty())
}

/// 每 token → 每百万 token。
///
/// 换算后四舍五入到 6 位小数，避开浮点误差在 `models.json` 里写成一长串尾数。
fn per_token_to_per_million(value: f64) -> f64 {
    let scaled = value * 1_000_000.0;
    (scaled * 1_000_000.0).round() / 1_000_000.0
}

/// 按路径读取字符串字段（路径为空则返回 `None`）。
fn string_at(value: &Value, path: &[&str]) -> Option<String> {
    let found = walk(value, path)?;
    found.as_str().map(str::to_string)
}

/// 按路径读取 u64 字段，接受数字与数字字符串。
fn u64_at(value: &Value, paths: &[&[&str]]) -> Option<u64> {
    paths.iter().find_map(|path| {
        let found = walk(value, path)?;
        found
            .as_u64()
            .or_else(|| {
                found
                    .as_str()
                    .and_then(|text| text.trim().parse::<u64>().ok())
            })
            .filter(|number| *number > 0)
    })
}

/// 按路径读取布尔字段。
fn bool_at(value: &Value, path: &[&str]) -> Option<bool> {
    walk(value, path)?.as_bool()
}

/// 按路径读取 f64 字段，接受数字与数字字符串。
fn f64_at(value: &Value, path: &[&str]) -> Option<f64> {
    let found = walk(value, path)?;
    found
        .as_f64()
        .or_else(|| {
            found
                .as_str()
                .and_then(|text| text.trim().parse::<f64>().ok())
        })
        .filter(|number| number.is_finite() && *number >= 0.0)
}

/// 沿路径取值；任一层缺失就返回 `None`。
fn walk<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    if path.is_empty() {
        return None;
    }
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    Some(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zai_models() -> Vec<ModelMeta> {
        parse_models(include_str!("../../tests/fixtures/zai.json")).expect("fixture parses")
    }

    /// 价格是浮点比较，留 1e-9 容差。
    fn approx(value: Option<f64>, expected: f64) -> bool {
        value.is_some_and(|value| (value - expected).abs() < 1e-9)
    }

    #[test]
    fn zai_entries_only_carry_ids() {
        let models = zai_models();
        assert!(!models.is_empty());
        let first = &models[0];
        assert_eq!(first.id, "glm-4.5");
        assert!(first.context_window.is_none());
        assert!(first.cost.is_none());
        assert!(first.input.is_none());
    }

    #[test]
    fn opencode_go_reads_limit_modalities_and_text_cost() {
        let models = parse_models(include_str!("../../tests/fixtures/opencode-go.json"))
            .expect("fixture parses");
        let model = models
            .iter()
            .find(|model| model.id == "deepseek-v4.1-flash")
            .expect("known model");
        assert_eq!(model.context_window, Some(1_000_000));
        assert_eq!(model.max_tokens, Some(384_000));
        assert_eq!(model.reasoning, Some(true));
        assert_eq!(
            model.input.as_deref(),
            Some(["text".to_string(), "image".to_string()].as_slice())
        );
        let cost = model.cost.as_ref().expect("cost present");
        // cost.text.input.price 已是每百万 token，不能再乘 1e6。
        assert!(approx(cost.input, 0.15));
        assert!(approx(cost.output, 0.6));
        assert!(approx(cost.cache_read, 0.003));
        assert!(model.name.is_some());
    }

    #[test]
    fn magpie_per_token_pricing_is_scaled_to_per_million() {
        let models =
            parse_models(include_str!("../../tests/fixtures/magpie.json")).expect("fixture parses");
        let model = models
            .iter()
            .find(|model| model.id == "auto/glm-5.4")
            .expect("known model");
        assert_eq!(model.context_window, Some(1_048_000));
        assert_eq!(model.max_tokens, Some(232_000));
        assert_eq!(model.reasoning, Some(true));
        let cost = model.cost.as_ref().expect("cost present");
        // pricing.prompt = 0.00000119516 USD/token → 1.19516 USD/百万 token。
        assert!(approx(cost.input, 1.19516));
        assert!(approx(cost.output, 4.18306));
    }

    #[test]
    fn opendesign_reads_architecture_and_metadata() {
        let models = parse_models(include_str!("../../tests/fixtures/opendesign.json"))
            .expect("fixture parses");
        let model = models
            .iter()
            .find(|model| model.id == "claude-fable-5")
            .expect("known model");
        assert_eq!(model.context_window, Some(1_000_000));
        assert_eq!(model.max_tokens, Some(32_000));
        assert_eq!(
            model.input.as_deref(),
            Some(["text".to_string(), "image".to_string()].as_slice())
        );
        // metadata.cost 是档位字符串（"very_high"），不是数值，必须忽略。
        assert!(model.cost.is_none());
    }

    #[test]
    fn missing_model_array_is_an_error() {
        assert!(matches!(
            parse_models(r#"{"object":"list"}"#),
            Err(ParseError::MissingModelArray)
        ));
        assert!(matches!(
            parse_models("not json"),
            Err(ParseError::InvalidJson(_))
        ));
    }

    #[test]
    fn models_key_is_accepted_as_an_alternative_array() {
        let models = parse_models(r#"{"models":[{"id":"m1"}]}"#).expect("parses");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "m1");
    }

    #[test]
    fn duplicate_and_models_prefixed_ids_are_normalized() {
        let models =
            parse_models(r#"{"data":[{"id":"models/x"},{"id":"x"},{"name":"y"},{"slug":"z"}]}"#)
                .expect("parses");
        assert_eq!(
            models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["x", "y", "z"]
        );
    }

    #[test]
    fn entries_without_any_id_are_dropped() {
        let models = parse_models(r#"{"data":[{"name":""},{"id":"ok"}]}"#).expect("parses");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "ok");
    }

    #[test]
    fn zero_and_absent_values_are_reported_as_unknown() {
        let models = parse_models(r#"{"data":[{"id":"m","context_window":0}]}"#).expect("parses");
        assert!(models[0].context_window.is_none());
    }

    #[test]
    fn text_only_and_multimodal_modalities_are_ordered() {
        let text = parse_models(r#"{"data":[{"id":"a","modalities":{"input":["text"]}}]}"#)
            .expect("parses");
        assert_eq!(
            text[0].input.as_deref(),
            Some(["text".to_string()].as_slice())
        );

        let multi =
            parse_models(r#"{"data":[{"id":"a","modalities":{"input":["image/png","text"]}}]}"#)
                .expect("parses");
        assert_eq!(
            multi[0].input.as_deref(),
            Some(["text".to_string(), "image".to_string()].as_slice())
        );
    }

    #[test]
    fn cost_is_none_when_no_numeric_price_is_present() {
        let models = parse_models(r#"{"data":[{"id":"m","metadata":{"cost":"very_high"}}]}"#)
            .expect("parses");
        assert!(models[0].cost.is_none());
    }
}
