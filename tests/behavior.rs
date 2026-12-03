//! 端到端行为测试：不依赖网络与宿主，只验证「读文件 → 合并 → 写回」的完整链路。
//!
//! 网络路径由 `src/probe.rs` 与 `src/parse.rs` 的单元测试固定；这里验证的是用户
//! 可观察的结果：`models.json` 被改成什么样、报告里写了什么。

use jianjie_rpi_models_sync::command::{apply_results, collect_targets, ProviderTarget};
use jianjie_rpi_models_sync::merge::MergeStats;
use jianjie_rpi_models_sync::report::SyncReport;
use jianjie_rpi_models_sync::store::ModelsDoc;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

/// 测试用临时目录，退出时递归删除。
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "models-sync-behavior-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn write_models(&self, text: &str) -> PathBuf {
        let path = self.0.join("models.json");
        fs::write(&path, text).expect("write models.json");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 读取并解析写回后的文件。
fn read_json(path: &Path) -> Value {
    let text = fs::read_to_string(path).expect("read back");
    serde_json::from_str(&text).expect("valid json")
}

/// 取某 provider 的模型 id 列表。
fn model_ids(value: &Value, provider: &str) -> Vec<String> {
    ids_of(&value["providers"][provider])
}

/// 从一个 provider 对象（或文档）里取 `models` 的 id 列表。
fn ids_of(provider_object: &Value) -> Vec<String> {
    provider_object["models"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get("id").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// 构造一个待探测目标。
fn target(id: &str) -> ProviderTarget {
    ProviderTarget {
        id: id.to_string(),
        api: Some("openai-completions".to_string()),
        base_url: "https://example.invalid/v1".to_string(),
        api_key: "sk-test-only".to_string(),
        headers: None,
    }
}

/// 用真实 fixture 的响应体构造远端清单。
fn remote_from_fixture(name: &str) -> Vec<jianjie_rpi_models_sync::parse::ModelMeta> {
    let body = match name {
        "zai" => include_str!("fixtures/zai.json"),
        "opencode-go" => include_str!("fixtures/opencode-go.json"),
        "magpie" => include_str!("fixtures/magpie.json"),
        "opendesign" => include_str!("fixtures/opendesign.json"),
        other => panic!("unknown fixture: {other}"),
    };
    jianjie_rpi_models_sync::parse::parse_models(body).expect("fixture parses")
}

const LOCAL_DOC: &str = r#"{
  "providers": {
    "zai": {
      "api": "openai-completions",
      "baseUrl": "https://example.invalid/v4",
      "apiKey": "sk-zai-secret",
      "models": [
        {"id": "glm-4.5", "name": "手写名称", "contextWindow": 1, "cost": {"input": 9.9, "output": 9.9}}
      ]
    },
    "magpie": {
      "api": "openai-completions",
      "baseUrl": "http://127.0.0.1:3425/v1",
      "apiKey": "magpie",
      "headers": {"x-opencode-session": "session-id"},
      "models": [
        {"id": "auto/glm-5.4", "contextWindow": 4096},
        {"id": "remote-dropped-this", "reasoning": true}
      ]
    }
  }
}
"#;

#[test]
fn sync_aligns_every_provider_and_drops_models_the_remote_no_longer_lists() {
    let dir = TempDir::new("align");
    let path = dir.write_models(LOCAL_DOC);
    let mut doc = ModelsDoc::load(&path).expect("load");

    let targets = vec![target("zai"), target("magpie")];
    let results = vec![
        Ok(remote_from_fixture("zai")),
        Ok(remote_from_fixture("magpie")),
    ];
    let (outcomes, any_success) = apply_results(&mut doc, &targets, results);
    assert!(any_success);
    assert_eq!(outcomes.len(), 2);
    doc.save().expect("save");

    let value = read_json(&path);

    // zai：远端 4 条全部写入，本地没有的追加，本地独有的旧值被远端值覆盖。
    let zai_ids = model_ids(&value, "zai");
    let fixture_zai = remote_from_fixture("zai");
    assert_eq!(zai_ids.len(), fixture_zai.len());
    assert!(zai_ids.contains(&"glm-4.5".to_string()));
    // zai 的响应只有 id，因此手写的 name/contextWindow/cost 必须保留（远端无值）。
    let glm45 = value["providers"]["zai"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == "glm-4.5")
        .expect("glm-4.5 present");
    assert_eq!(glm45["name"], "手写名称");
    assert_eq!(glm45["contextWindow"], 1);
    assert_eq!(glm45["cost"]["input"], 9.9);

    // magpie：远端未返回的 "remote-dropped-this" 必须被删除。
    let magpie_ids = model_ids(&value, "magpie");
    assert!(!magpie_ids.contains(&"remote-dropped-this".to_string()));
    assert_eq!(magpie_ids.len(), remote_from_fixture("magpie").len());

    // 被远端更新的字段：contextWindow / maxTokens / cost 都来自 fixture。
    let glm = value["providers"]["magpie"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == "auto/glm-5.4")
        .expect("auto/glm-5.4 present");
    assert_eq!(glm["contextWindow"], 1_048_000);
    assert_eq!(glm["maxTokens"], 232_000);
    assert_eq!(glm["cost"]["input"], 1.19516);

    // provider 级字段必须原样保留。
    assert_eq!(value["providers"]["magpie"]["apiKey"], "magpie");
    assert_eq!(
        value["providers"]["magpie"]["headers"]["x-opencode-session"],
        "session-id"
    );
    assert_eq!(
        value["providers"]["zai"]["baseUrl"],
        "https://example.invalid/v4"
    );
}

#[test]
fn a_failed_provider_keeps_every_local_model() {
    let dir = TempDir::new("failed-provider");
    let path = dir.write_models(LOCAL_DOC);
    let mut doc = ModelsDoc::load(&path).expect("load");
    let local_magpie = model_ids(
        &{
            let value: Value = serde_json::from_str(LOCAL_DOC).unwrap();
            value
        },
        "magpie",
    );

    let targets = vec![target("magpie")];
    let (outcomes, any_success) =
        apply_results(&mut doc, &targets, vec![Err("HTTP 401".to_string())]);
    assert!(!any_success);
    assert_eq!(outcomes[0].status(), "HTTP 401");

    // 失败时调用方不写文件；即便写了，内容也不该变。
    assert_eq!(
        ids_of(doc.provider("magpie").expect("provider")),
        local_magpie
    );
}

#[test]
fn providers_without_credentials_are_skipped_before_any_request() {
    let text = r#"{
      "providers": {
        "ok": {"baseUrl": "https://example.invalid/v1", "apiKey": "sk-literal", "models": []},
        "no-key": {"baseUrl": "https://example.invalid/v1", "models": [{"id": "keep"}]},
        "no-url": {"apiKey": "sk-literal", "models": [{"id": "keep"}]},
        "unresolved": {"baseUrl": "https://example.invalid/v1", "apiKey": "${MODELS_SYNC_ABSENT}"}
      }
    }"#;
    let dir = TempDir::new("skipped");
    let path = dir.write_models(text);
    let doc = ModelsDoc::load(&path).expect("load");
    let (targets, failures) = collect_targets(&doc);

    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].id, "ok");

    let reasons: Vec<(String, String)> = failures
        .iter()
        .map(|outcome| (outcome.provider.clone(), outcome.status()))
        .collect();
    assert_eq!(
        reasons,
        vec![
            ("no-key".to_string(), "no credential".to_string()),
            ("no-url".to_string(), "no baseUrl".to_string()),
            ("unresolved".to_string(), "no credential".to_string()),
        ]
    );
}

#[test]
fn an_empty_remote_list_never_wipes_a_provider() {
    let dir = TempDir::new("empty-remote");
    let path = dir.write_models(LOCAL_DOC);
    let mut doc = ModelsDoc::load(&path).expect("load");
    let targets = vec![target("zai")];
    let (outcomes, any_success) = apply_results(&mut doc, &targets, vec![Ok(Vec::new())]);

    assert!(!any_success);
    assert_eq!(outcomes[0].status(), "empty model list");
    assert_eq!(
        ids_of(doc.provider("zai").expect("provider")),
        vec!["glm-4.5".to_string()]
    );
}

#[test]
fn stats_reported_match_the_actual_file_diff() {
    let dir = TempDir::new("stats");
    let path = dir.write_models(LOCAL_DOC);
    let mut doc = ModelsDoc::load(&path).expect("load");
    let targets = vec![target("magpie")];
    let (outcomes, _) = apply_results(&mut doc, &targets, vec![Ok(remote_from_fixture("magpie"))]);
    let stats = outcomes[0].result.as_ref().expect("ok");
    doc.save().expect("save");

    let after = read_json(&path);
    let after_count = model_ids(&after, "magpie").len();
    assert_eq!(stats.total, after_count);
    // 合并前有 2 条，其中 1 条远端仍有（被更新/保留）、1 条被删。
    assert_eq!(stats.removed, 1);
    assert_eq!(stats.added + 1, stats.total);
}

#[test]
fn the_report_table_matches_the_merge_outcome() {
    let dir = TempDir::new("report");
    let path = dir.write_models(LOCAL_DOC);
    let mut doc = ModelsDoc::load(&path).expect("load");
    let targets = vec![target("zai"), target("magpie")];
    let (outcomes, _) = apply_results(
        &mut doc,
        &targets,
        vec![Ok(remote_from_fixture("zai")), Err("HTTP 500".to_string())],
    );
    let report = SyncReport {
        path: path.to_string_lossy().into_owned(),
        outcomes,
        total_models: Some(4),
        write_error: None,
        reload: Some("宿主已热加载：models=4".to_string()),
    };
    let markdown = report.to_markdown();

    let zai_stats = MergeStats {
        // zai 的响应只有 id：本地 glm-4.5 的残缺 cost 被补齐成四个键（计 1 次更新），
        // 其余 3 条是新增。
        added: 3,
        updated: 1,
        removed: 0,
        total: 4,
    };
    assert!(
        markdown.contains(&format!(
            "| zai | ok | {} | {} | {} | {} |",
            zai_stats.added, zai_stats.updated, zai_stats.removed, zai_stats.total
        )),
        "{markdown}"
    );
    assert!(markdown.contains("| magpie | HTTP 500 | - | - | - | - |"));
    assert!(markdown.contains("宿主已热加载：models=4"));
    // 报告绝不泄露密钥。
    assert!(!markdown.contains("sk-zai-secret"));
    assert!(!markdown.contains("magpie\""));
}

#[test]
fn a_full_document_round_trip_keeps_unknown_top_level_keys() {
    let text = r#"{
      "theme": "keep-me",
      "providers": {
        "zai": {"apiKey": "sk-literal", "models": [{"id": "glm-4.5", "custom": {"a": 1}}]}
      }
    }"#;
    let dir = TempDir::new("roundtrip-keys");
    let path = dir.write_models(text);
    let mut doc = ModelsDoc::load(&path).expect("load");
    let targets = vec![target("zai")];
    apply_results(&mut doc, &targets, vec![Ok(remote_from_fixture("zai"))]);
    doc.save().expect("save");

    let value = read_json(&path);
    assert_eq!(value["theme"], "keep-me");
    let glm45 = value["providers"]["zai"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == "glm-4.5")
        .expect("glm-4.5");
    assert_eq!(glm45["custom"]["a"], 1);
}
