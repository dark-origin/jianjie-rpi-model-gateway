//! `models.json` 的读取与原子写入。
//!
//! 写入策略按用户要求**不做备份**，但仍然用「同目录临时文件 + rename」避免
//! 写一半崩溃留下半截 JSON：`rename` 在同一文件系统内是原子替换，失败时原文件
//! 保持原样。这不是备份，是写入安全。
//!
//! 全程在 `serde_json::Value` 树上操作，不反序列化成强类型再序列化，否则本地
//! 手工维护的未知字段（`compat`、`thinkingLevelMap`、模型级 `headers` 等）会在
//! 一轮同步后被静默清空。

use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// 读取/写入错误。
#[derive(Debug)]
pub enum StoreError {
    /// 读取失败（不存在、无权限、IO 错误）。
    Read { path: PathBuf, detail: String },
    /// 内容不是合法 JSON。
    InvalidJson { path: PathBuf, detail: String },
    /// 顶层不是对象，或缺少 `providers` 对象。
    InvalidShape { detail: String },
    /// 写入失败。
    Write { path: PathBuf, detail: String },
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read { path, detail } => write!(f, "cannot read {}: {detail}", path.display()),
            Self::InvalidJson { path, detail } => {
                write!(f, "{} is not valid JSON: {detail}", path.display())
            }
            Self::InvalidShape { detail } => write!(f, "unexpected models.json shape: {detail}"),
            Self::Write { path, detail } => write!(f, "cannot write {}: {detail}", path.display()),
        }
    }
}

impl std::error::Error for StoreError {}

/// 一个已加载的 `models.json` 文档。
#[derive(Debug)]
pub struct ModelsDoc {
    path: PathBuf,
    root: Value,
}

impl ModelsDoc {
    /// 从磁盘读取；`providers` 必须是对象。
    pub fn load(path: &Path) -> Result<Self, StoreError> {
        let text = fs::read_to_string(path).map_err(|error| StoreError::Read {
            path: path.to_path_buf(),
            detail: error.to_string(),
        })?;
        let root: Value = serde_json::from_str(&text).map_err(|error| StoreError::InvalidJson {
            path: path.to_path_buf(),
            detail: error.to_string(),
        })?;
        if !root.is_object() {
            return Err(StoreError::InvalidShape {
                detail: "top level must be an object".to_string(),
            });
        }
        if !root.get("providers").is_some_and(Value::is_object) {
            return Err(StoreError::InvalidShape {
                detail: "missing \"providers\" object".to_string(),
            });
        }
        Ok(Self {
            path: path.to_path_buf(),
            root,
        })
    }

    /// 文件路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// provider id 列表，保持文件里的声明顺序。
    pub fn provider_ids(&self) -> Vec<String> {
        self.providers()
            .map(|providers| providers.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// 读一个 provider 的字段（只读）。
    pub fn provider(&self, id: &str) -> Option<&Value> {
        self.providers()?.get(id)
    }

    /// 读一个 provider 的 `models` 数组（只读）。
    pub fn provider_models(&self, id: &str) -> Option<&Value> {
        self.provider(id)?.get("models")
    }

    /// 替换一个 provider 的 `models` 数组。
    ///
    /// 只写 `models` 键，provider 级字段（`apiKey` / `baseUrl` / `headers` 等）
    /// 一律不动。provider 不存在时返回 `false`，不隐式创建。
    pub fn set_provider_models(&mut self, id: &str, models: Value) -> bool {
        let Some(providers) = self
            .root
            .get_mut("providers")
            .and_then(Value::as_object_mut)
        else {
            return false;
        };
        let Some(provider) = providers.get_mut(id).and_then(Value::as_object_mut) else {
            return false;
        };
        provider.insert("models".to_string(), models);
        true
    }

    /// 序列化为文本：2 空格缩进 + 末尾换行，与现有文件风格一致。
    pub fn to_text(&self) -> Result<String, StoreError> {
        let mut text =
            serde_json::to_string_pretty(&self.root).map_err(|error| StoreError::Write {
                path: self.path.clone(),
                detail: error.to_string(),
            })?;
        text.push('\n');
        Ok(text)
    }

    /// 原子写入。
    ///
    /// 步骤：写同目录临时文件 → `flush` + `sync_all` → `rename` 覆盖目标。
    /// 任一步失败都会删掉临时文件并返回错误，目标文件保持原样。
    pub fn save(&self) -> Result<(), StoreError> {
        let text = self.to_text()?;
        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        let temp = temp_path(&self.path);
        let write_error = |detail: String| StoreError::Write {
            path: self.path.clone(),
            detail,
        };

        let result = (|| -> Result<(), StoreError> {
            let mut file =
                fs::File::create(&temp).map_err(|error| write_error(error.to_string()))?;
            file.write_all(text.as_bytes())
                .map_err(|error| write_error(error.to_string()))?;
            file.flush()
                .map_err(|error| write_error(error.to_string()))?;
            // 先落盘再 rename，避免断电后 rename 生效但内容为空。
            file.sync_all()
                .map_err(|error| write_error(error.to_string()))?;
            drop(file);
            fs::rename(&temp, &self.path).map_err(|error| write_error(error.to_string()))
        })();

        if result.is_err() {
            // 清理失败不覆盖原始错误，只是尽力回收临时文件。
            let _ = fs::remove_file(&temp);
        }
        let _ = parent;
        result
    }

    /// 内部：`providers` 对象。
    fn providers(&self) -> Option<&serde_json::Map<String, Value>> {
        self.root.get("providers").and_then(Value::as_object)
    }
}

/// 构造同目录临时文件名。
///
/// 必须与目标同目录，`rename` 才是同文件系统内的原子替换；跨目录（如
/// `/tmp`）会退化成复制+删除，失去原子性。
fn temp_path(target: &Path) -> PathBuf {
    let file_name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "models.json".to_string());
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    target.with_file_name(format!(".{file_name}.tmp-{}-{nanos}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 测试用临时目录；`Drop` 时递归删除。
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "models-sync-test-{tag}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn write(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, text).expect("write fixture");
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample() -> &'static str {
        r#"{
  "providers": {
    "zai": {
      "api": "openai-completions",
      "baseUrl": "https://example.invalid/v4",
      "apiKey": "sk-secret",
      "models": [{"id": "glm-4.5", "name": "GLM-4.5"}]
    },
    "other": {"models": []}
  }
}
"#
    }

    #[test]
    fn load_exposes_providers_in_declaration_order() {
        let dir = TempDir::new("order");
        let path = dir.write("models.json", sample());
        let doc = ModelsDoc::load(&path).expect("load");
        assert_eq!(doc.provider_ids(), vec!["zai", "other"]);
    }

    #[test]
    fn load_rejects_missing_providers_object() {
        let dir = TempDir::new("shape");
        let path = dir.write("models.json", r#"{"models": []}"#);
        let error = ModelsDoc::load(&path).expect_err("must reject");
        assert!(matches!(error, StoreError::InvalidShape { .. }));
        assert!(error.to_string().contains("providers"));
    }

    #[test]
    fn load_rejects_invalid_json_and_missing_file() {
        let dir = TempDir::new("invalid");
        let path = dir.write("models.json", "{not json");
        assert!(matches!(
            ModelsDoc::load(&path),
            Err(StoreError::InvalidJson { .. })
        ));
        assert!(matches!(
            ModelsDoc::load(&dir.0.join("absent.json")),
            Err(StoreError::Read { .. })
        ));
    }

    #[test]
    fn set_provider_models_only_touches_the_models_key() {
        let dir = TempDir::new("set");
        let path = dir.write("models.json", sample());
        let mut doc = ModelsDoc::load(&path).expect("load");
        let replaced = doc.set_provider_models("zai", json!([{"id": "new"}]));
        assert!(replaced);
        doc.save().expect("save");

        let text = fs::read_to_string(&path).expect("read back");
        let value: Value = serde_json::from_str(&text).expect("json");
        let zai = &value["providers"]["zai"];
        assert_eq!(zai["api"], "openai-completions");
        assert_eq!(zai["baseUrl"], "https://example.invalid/v4");
        assert_eq!(zai["apiKey"], "sk-secret");
        assert_eq!(zai["models"][0]["id"], "new");
    }

    #[test]
    fn set_provider_models_refuses_unknown_provider() {
        let dir = TempDir::new("unknown");
        let path = dir.write("models.json", sample());
        let mut doc = ModelsDoc::load(&path).expect("load");
        assert!(!doc.set_provider_models("nope", json!([])));
    }

    #[test]
    fn saved_text_is_indented_and_ends_with_a_newline() {
        let dir = TempDir::new("text");
        let path = dir.write("models.json", sample());
        let doc = ModelsDoc::load(&path).expect("load");
        let text = doc.to_text().expect("serialize");
        assert!(text.contains("\n  \"providers\""));
        assert!(text.ends_with("}\n"));
    }

    #[test]
    fn save_round_trips_through_json() {
        let dir = TempDir::new("roundtrip");
        let path = dir.write("models.json", sample());
        let mut doc = ModelsDoc::load(&path).expect("load");
        doc.set_provider_models("other", json!([{"id": "a"}, {"id": "b"}]));
        doc.save().expect("save");

        let reloaded = ModelsDoc::load(&path).expect("reload");
        let models = reloaded.provider_models("other").expect("models");
        assert_eq!(models.as_array().map(Vec::len), Some(2));
    }

    #[test]
    fn save_leaves_no_temp_file_behind() {
        let dir = TempDir::new("tempfile");
        let path = dir.write("models.json", sample());
        let mut doc = ModelsDoc::load(&path).expect("load");
        doc.set_provider_models("zai", json!([]));
        doc.save().expect("save");

        let leftovers: Vec<String> = fs::read_dir(&dir.0)
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }

    #[test]
    fn a_failed_write_leaves_the_original_file_intact() {
        let dir = TempDir::new("failure");
        let path = dir.write("models.json", sample());
        let doc = ModelsDoc::load(&path).expect("load");
        // 让目标路径变成目录，rename 必然失败。
        let blocked = dir.0.join("blocked");
        fs::create_dir_all(blocked.join("models.json.tmp-dir")).expect("nested dir");
        fs::create_dir_all(&blocked).expect("dir");
        let target = blocked.join("models.json");
        fs::create_dir_all(&target).expect("target is a dir");
        let error = ModelsDoc {
            path: target,
            root: doc.root.clone(),
        }
        .save()
        .expect_err("must fail");
        assert!(matches!(error, StoreError::Write { .. }));
        // 原文件仍在且可解析。
        let text = fs::read_to_string(&path).expect("original readable");
        assert!(serde_json::from_str::<Value>(&text).is_ok());
    }
}
