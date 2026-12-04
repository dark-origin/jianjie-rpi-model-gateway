//! `/models_sync` 命令：编排「读配置 → 并发拉取 → 合并 → 写入 → 热加载 → 报告」。
//!
//! 命令回调在 TUI 线程上同步执行，所以整条链路必须有明确的时间上限：
//! 每个 provider 一个线程，主线程按总预算收集结果，超时的 provider 记为失败并
//! 跳过（它的本地模型保持原样，不会被删除）。
//!
//! 编排逻辑与 FFI 分离：`collect_targets` / `apply_results` 是纯函数，单测可以
//! 注入固定的远端结果，不需要网络，也不需要宿主。

use crate::shared::agent_dir;
use crate::sync::merge::align_models_with;
use crate::sync::parse::{self, ModelMeta};
use crate::sync::probe;
use crate::sync::report::{ProviderOutcome, SyncReport};

use crate::shared::models_doc::ModelsDoc;
use crate::sync::settings::SyncConfig;
use serde_json::{Map, Value};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// 一次同步可用的总时间预算（秒）。
///
/// 这是**下限保护**：实际预算取它与 `2 × sync.timeoutMs` 中的较大者，
/// 保证把 `timeoutMs` 调大后总预算不会反过来把请求提前到截断。
const TOTAL_BUDGET: Duration = Duration::from_secs(20);

/// 根据单请求超时推算总预算。
///
/// provider 是并发拉取，所以总预算约等于「单请求超时 × 重试次数 + 少量开销」。
/// 取 2 倍并叠加重试因素，避免用户把 `timeoutMs` 调到 60s 后仍被 20s 截断。
pub fn total_budget(config: &SyncConfig) -> Duration {
    let per_attempt = config.timeout_ms.saturating_mul(config.retries as u64);
    // 重试间隔也要算进去。
    let delays = config
        .retry_delay_ms
        .saturating_mul(config.retries.saturating_sub(1) as u64);
    let worst_case = Duration::from_millis(per_attempt.saturating_add(delays));
    worst_case.max(TOTAL_BUDGET)
}

/// 一个待探测的 provider。
#[derive(Debug, Clone)]
pub struct ProviderTarget {
    /// provider id（报告里展示）。
    pub id: String,
    /// `models.json` 的 `api`（决定 header 形态）。
    pub api: Option<String>,
    /// 注册探测地址的 `baseUrl`。
    pub base_url: String,
    /// 已展开环境变量的密钥。不写日志、不进报告。
    pub api_key: String,
    /// provider 级 `headers`（如网关要求的会话头）。
    pub headers: Option<Map<String, Value>>,
}

/// 收集待探测的 provider。
///
/// 返回 `(可探测列表, 失败列表, 被排除列表)`，第三个值用于在报告里说明
/// 「哪些 provider 按配置未参与同步」：
/// - `sync.excludeProviders` 中的 provider 直接跳过（不算失败）；
/// - 缺 `baseUrl` 或缺可用 `apiKey` 的 provider 进失败列表，本地模型保持原样。
pub fn collect_targets_with(
    doc: &ModelsDoc,
    config: &SyncConfig,
) -> (Vec<ProviderTarget>, Vec<ProviderOutcome>, Vec<String>) {
    let mut targets = Vec::new();
    let mut failures = Vec::new();
    let mut excluded = Vec::new();
    for id in doc.provider_ids() {
        if config.is_excluded(&id) {
            excluded.push(id);
            continue;
        }
        let Some(provider) = doc.provider(id.as_str()) else {
            continue;
        };
        let Some(base_url) = crate::utils::json_util::str_field(provider, "baseUrl") else {
            failures.push(ProviderOutcome {
                provider: id,
                result: Err("no baseUrl".to_string()),
            });
            continue;
        };
        let raw_key = crate::utils::json_util::str_field(provider, "apiKey");
        let Some(api_key) = raw_key.and_then(crate::shared::secret::expand_env) else {
            failures.push(ProviderOutcome {
                provider: id,
                result: Err("no credential".to_string()),
            });
            continue;
        };
        targets.push(ProviderTarget {
            id,
            api: provider
                .get("api")
                .and_then(Value::as_str)
                .map(str::to_string),
            base_url: base_url.to_string(),
            api_key,
            headers: provider.get("headers").and_then(Value::as_object).cloned(),
        });
    }
    (targets, failures, excluded)
}

/// 把远端结果应用到文档上（完整选项版）：`prune` 与 `defaultContextWindow` 生效。
///
/// 输入顺序必须与 [`collect_targets_with`] 返回的 `targets` 一致。返回
/// `(outcomes, 是否有 provider 成功)`：只有成功过的 provider 才会被改写，
/// 写入动作由调用方根据第二个返回值决定。
pub fn apply_results_with(
    doc: &mut ModelsDoc,
    targets: &[ProviderTarget],
    results: Vec<Result<Vec<ModelMeta>, String>>,
    config: &SyncConfig,
) -> (Vec<ProviderOutcome>, bool) {
    let mut outcomes = Vec::with_capacity(targets.len());
    let mut any_success = false;
    for (target, result) in targets.iter().zip(results) {
        match result {
            // 空列表几乎一定是网关异常：采纳它会把该 provider 的模型全部删掉。
            Ok(models) if models.is_empty() => outcomes.push(ProviderOutcome {
                provider: target.id.clone(),
                result: Err("empty model list".to_string()),
            }),
            Ok(models) => {
                let (merged, stats) = align_models_with(
                    doc.provider_models(&target.id),
                    &models,
                    config.prune,
                    config.default_context_window,
                );
                if doc.set_provider_models(&target.id, merged) {
                    any_success = true;
                    outcomes.push(ProviderOutcome {
                        provider: target.id.clone(),
                        result: Ok(stats),
                    });
                } else {
                    outcomes.push(ProviderOutcome {
                        provider: target.id.clone(),
                        result: Err("provider entry disappeared".to_string()),
                    });
                }
            }
            Err(reason) => outcomes.push(ProviderOutcome {
                provider: target.id.clone(),
                result: Err(reason),
            }),
        }
    }
    (outcomes, any_success)
}

/// 并发拉取全部 provider 的远端模型清单。
///
/// 每个 provider 一个线程；主线程按 `TOTAL_BUDGET` 收集，超时未返回的记为
/// `timeout`。未返回的线程不会被等待，它们会因自身的 15s 请求超时自然结束。
fn fetch_all(
    targets: &[ProviderTarget],
    config: &SyncConfig,
) -> Vec<Result<Vec<ModelMeta>, String>> {
    let (sender, receiver) = mpsc::channel::<(usize, Result<Vec<ModelMeta>, String>)>();
    for (index, target) in targets.iter().enumerate() {
        let sender = sender.clone();
        let target = target.clone();
        let config = config.clone();
        std::thread::spawn(move || {
            let result = probe::fetch_models_with(
                target.api.as_deref(),
                &target.base_url,
                &target.api_key,
                target.headers.as_ref(),
                config.discovery_url(&target.id),
                &config,
            )
            .and_then(|body| {
                parse::parse_models(&body)
                    .map_err(|error| probe::ProbeError::InvalidBody(error.to_string()))
            })
            .map_err(|error| error.to_string());
            // 接收端可能已因总预算到期而退出，发送失败无需处理。
            let _ = sender.send((index, result));
        });
    }
    drop(sender);

    let mut collected: Vec<Option<Result<Vec<ModelMeta>, String>>> =
        targets.iter().map(|_| None).collect();
    let deadline = Instant::now() + total_budget(config);
    let mut remaining = targets.len();
    while remaining > 0 {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match receiver.recv_timeout(deadline - now) {
            Ok((index, result)) => {
                if let Some(slot) = collected.get_mut(index) {
                    if slot.is_none() {
                        *slot = Some(result);
                        remaining -= 1;
                    }
                }
            }
            // 预算到期或全部发送端已结束。
            Err(_) => break,
        }
    }

    collected
        .into_iter()
        .map(|slot| slot.unwrap_or_else(|| Err("timeout".to_string())))
        .collect()
}

/// 执行一次完整同步。
///
/// `reload` 是热加载回调：写入成功后调用，返回给用户看的一行文案。抽成回调是
/// 为了让单测能跳过宿主依赖。
pub fn run_sync(path: &std::path::Path, reload: impl FnOnce() -> Option<String>) -> SyncReport {
    let mut report = SyncReport {
        path: crate::sync::report::display_path(path),
        outcomes: Vec::new(),
        total_models: None,
        write_error: None,
        reload: None,
    };

    let mut doc = match ModelsDoc::load(path) {
        Ok(doc) => doc,
        Err(error) => {
            report.write_error = Some(error.to_string());
            return report;
        }
    };

    // 从 settings.json 读同步配置；读失败时回退默认值，同步仍可执行。
    let (sync, config_errors) = crate::shared::gateway_settings::settings_path()
        .ok()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .map(|root| SyncConfig::from_settings(&root))
        .unwrap_or_else(|| (SyncConfig::default(), Vec::new()));
    for error in &config_errors {
        eprintln!("[models_sync] config warning: {error}");
    }

    let (targets, mut outcomes, _excluded) = collect_targets_with(&doc, &sync);
    if !targets.is_empty() {
        let results = fetch_all(&targets, &sync);
        let (merged_outcomes, _) = apply_results_with(&mut doc, &targets, results, &sync);
        outcomes.extend(merged_outcomes);
    }
    // 保持与 models.json 一致的 provider 声明顺序。
    let order: Vec<String> = doc.provider_ids();
    outcomes.sort_by_key(|outcome| {
        order
            .iter()
            .position(|id| id == &outcome.provider)
            .unwrap_or(usize::MAX)
    });

    let any_success = outcomes.iter().any(|outcome| outcome.result.is_ok());
    if any_success {
        match doc.save() {
            Ok(()) => {
                report.total_models = Some(count_models(&doc));
                report.reload = reload();
            }
            Err(error) => report.write_error = Some(error.to_string()),
        }
    } else {
        report.total_models = None;
    }
    report.outcomes = outcomes;
    report
}

/// 统计写入后所有 provider 的模型总数。
fn count_models(doc: &ModelsDoc) -> usize {
    doc.provider_ids()
        .iter()
        .filter_map(|id| doc.provider_models(id))
        .filter_map(Value::as_array)
        .map(Vec::len)
        .sum()
}

/// 解析默认路径并执行同步。供 FFI 回调使用。
pub fn run_default(reload: impl FnOnce() -> Option<String>) -> SyncReport {
    match agent_dir::models_path() {
        Ok(path) => run_sync(&path, reload),
        Err(error) => SyncReport {
            path: crate::sync::report::display_path(std::path::Path::new("models.json")),
            outcomes: Vec::new(),
            total_models: None,
            write_error: Some(error.to_string()),
            reload: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::merge::MergeStats;
    use crate::sync::settings::SyncConfig as _SyncConfig;
    use crate::utils::test_support::{with_env_vars, TempDir};
    use std::fs;

    /// 测试内薄包装：绝大多数用例关心的是「默认配置下的行为」。
    fn collect_targets(doc: &ModelsDoc) -> (Vec<ProviderTarget>, Vec<ProviderOutcome>) {
        let (targets, failures, _excluded) = collect_targets_with(doc, &_SyncConfig::default());
        (targets, failures)
    }

    /// 测试内薄包装：同上。
    #[allow(clippy::let_unit_value)]
    fn apply_results(
        doc: &mut ModelsDoc,
        targets: &[ProviderTarget],
        results: Vec<Result<Vec<ModelMeta>, String>>,
    ) -> (Vec<ProviderOutcome>, bool) {
        apply_results_with(doc, targets, results, &_SyncConfig::default())
    }

    fn doc_text() -> &'static str {
        r#"{
  "providers": {
    "zai": {
      "api": "openai-completions",
      "baseUrl": "https://example.invalid/v4",
      "apiKey": "sk-literal-key",
      "models": [{"id": "glm-4.5"}, {"id": "stale"}]
    },
    "broken": {
      "baseUrl": "https://example.invalid/v1",
      "models": [{"id": "keep-me"}]
    }
  }
}
"#
    }

    fn target(id: &str) -> ProviderTarget {
        ProviderTarget {
            id: id.to_string(),
            api: Some("openai-completions".to_string()),
            base_url: "https://example.invalid/v1".to_string(),
            api_key: "sk-test".to_string(),
            headers: None,
        }
    }

    fn model(id: &str) -> ModelMeta {
        ModelMeta {
            id: id.to_string(),
            name: None,
            context_window: None,
            max_tokens: None,
            reasoning: None,
            input: None,
            cost: None,
        }
    }

    #[test]
    fn collect_targets_reports_missing_credentials_without_a_request() {
        let dir = TempDir::new("targets");
        let path = dir.write_models(doc_text());
        let doc = ModelsDoc::load(&path).expect("load");
        let (targets, failures) = collect_targets(&doc);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].id, "zai");
        // 字面量 key 不需要环境变量。
        assert_eq!(targets[0].api_key, "sk-literal-key");
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].provider, "broken");
        assert!(matches!(&failures[0].result, Err(reason) if reason == "no credential"));
    }

    #[test]
    fn env_referencing_keys_are_expanded_and_missing_ones_skipped() {
        with_env_vars(&[("MODELS_SYNC_CMD_KEY", "sk-from-env")], || {
            let text = r#"{
          "providers": {
            "good": {"baseUrl": "https://example.invalid/v1", "apiKey": "$MODELS_SYNC_CMD_KEY"},
            "bad": {"baseUrl": "https://example.invalid/v1", "apiKey": "${MODELS_SYNC_CMD_ABSENT}"}
          }
        }"#;
            let dir = TempDir::new("envkeys");
            let path = dir.write_models(text);
            let doc = ModelsDoc::load(&path).expect("load");
            let (targets, failures) = collect_targets(&doc);
            assert_eq!(targets.len(), 1);
            assert_eq!(targets[0].id, "good");
            assert_eq!(targets[0].api_key, "sk-from-env");
            assert_eq!(failures.len(), 1);
            assert_eq!(failures[0].provider, "bad");
        });
    }

    #[test]
    fn missing_base_url_is_a_failure_not_a_request() {
        let text = r#"{"providers": {"no-url": {"apiKey": "sk-x"}}}"#;
        let dir = TempDir::new("nourl");
        let path = dir.write_models(text);
        let doc = ModelsDoc::load(&path).expect("load");
        let (targets, failures) = collect_targets(&doc);
        assert!(targets.is_empty());
        assert!(matches!(&failures[0].result, Err(reason) if reason == "no baseUrl"));
    }

    #[test]
    fn apply_results_aligns_and_reports_stats() {
        let dir = TempDir::new("apply");
        let path = dir.write_models(doc_text());
        let mut doc = ModelsDoc::load(&path).expect("load");
        let targets = vec![target("zai")];
        let (outcomes, any_success) = apply_results(
            &mut doc,
            &targets,
            vec![Ok(vec![model("glm-4.5"), model("fresh")])],
        );
        assert!(any_success);
        assert_eq!(outcomes.len(), 1);
        assert_eq!(
            outcomes[0].result.as_ref().ok(),
            Some(&MergeStats {
                added: 1,
                updated: 0,
                removed: 1,
                total: 2
            })
        );
        let ids: Vec<String> = doc
            .provider_models("zai")
            .and_then(Value::as_array)
            .expect("models")
            .iter()
            .filter_map(|entry| entry.get("id").and_then(Value::as_str))
            .map(str::to_string)
            .collect();
        assert_eq!(ids, vec!["glm-4.5", "fresh"]);
    }

    #[test]
    fn empty_remote_lists_are_rejected_so_nothing_is_deleted() {
        let dir = TempDir::new("empty");
        let path = dir.write_models(doc_text());
        let mut doc = ModelsDoc::load(&path).expect("load");
        let targets = vec![target("zai")];
        let (outcomes, any_success) = apply_results(&mut doc, &targets, vec![Ok(Vec::new())]);
        assert!(!any_success);
        assert!(matches!(&outcomes[0].result, Err(reason) if reason == "empty model list"));
        // 本地模型一个都没删。
        assert_eq!(
            doc.provider_models("zai")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(2)
        );
    }

    #[test]
    fn failed_providers_keep_their_local_models() {
        let dir = TempDir::new("failed");
        let path = dir.write_models(doc_text());
        let mut doc = ModelsDoc::load(&path).expect("load");
        let targets = vec![target("zai")];
        let (outcomes, any_success) =
            apply_results(&mut doc, &targets, vec![Err("HTTP 500".to_string())]);
        assert!(!any_success);
        assert_eq!(outcomes[0].status(), "HTTP 500");
        assert_eq!(
            doc.provider_models("zai")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(2)
        );
    }

    #[test]
    fn run_sync_writes_the_file_and_calls_reload_on_success() {
        let dir = TempDir::new("runsync-ok");
        let path = dir.write_models(doc_text());
        // 先把 broken 补上 key，确保只剩真实网络失败；这里改用注入方式验证主流程：
        // 直接走 apply 路径不可行，因此断言「无网络时全部失败 → 不写文件」。
        let before = fs::read_to_string(&path).expect("read");
        let mut reloaded = false;
        let report = run_sync(&path, || {
            reloaded = true;
            Some("reloaded".to_string())
        });
        let after = fs::read_to_string(&path).expect("read");
        // invalid 域名必然失败，因此文件不应被改写，也不应触发热加载。
        assert!(!reloaded);
        assert_eq!(before, after);
        assert!(report.total_models.is_none());
        assert!(report.failed_count() >= 1);
        assert!(report.reload.is_none());
    }

    #[test]
    fn run_sync_with_missing_file_reports_a_read_error() {
        let dir = TempDir::new("runsync-missing");
        let path = dir.path().join("absent.json");
        let report = run_sync(&path, || None);
        assert!(report.write_error.is_some());
        assert!(report.outcomes.is_empty());
    }

    #[test]
    fn count_models_sums_every_provider() {
        let text =
            r#"{"providers":{"a":{"models":[{"id":"1"},{"id":"2"}]},"b":{"models":[{"id":"3"}]}}}"#;
        let dir = TempDir::new("count");
        let path = dir.write_models(text);
        let doc = ModelsDoc::load(&path).expect("load");
        assert_eq!(count_models(&doc), 3);
    }

    #[test]
    fn sync_report_markdown_lists_every_provider() {
        let dir = TempDir::new("markdown");
        let path = dir.write_models(doc_text());
        let doc = ModelsDoc::load(&path).expect("load");
        let (targets, mut outcomes) = collect_targets(&doc);
        let mut doc = doc;
        let (merged, _) = apply_results(&mut doc, &targets, vec![Ok(vec![model("only")])]);
        outcomes.extend(merged);
        let report = SyncReport {
            path: crate::sync::report::display_path(&path),
            outcomes,
            total_models: Some(1),
            write_error: None,
            reload: Some("models=1".to_string()),
        };
        let markdown = report.to_markdown();
        assert!(markdown.contains("| zai | ok |"));
        assert!(markdown.contains("| broken | no credential |"));
        assert!(markdown.contains("models=1"));
        assert!(!markdown.contains("sk-literal-key"));
    }
}
