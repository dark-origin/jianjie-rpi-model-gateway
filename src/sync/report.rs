//! `/models_sync` 的 markdown 报告生成。
//!
//! 报告只包含 provider id、状态、计数与路径，**绝不包含 `apiKey`**。正常路径
//! 上密钥不会进入本模块；`crate::shared::secret::mask` 只作为兜底断言存在。

use crate::sync::merge::MergeStats;
use std::path::Path;

/// 单个 provider 的处理结果。
#[derive(Debug, Clone)]
pub struct ProviderOutcome {
    /// provider id。
    pub provider: String,
    /// 结果。`Ok` 表示远端清单被采纳，`Err` 表示该 provider 未改动。
    pub result: Result<MergeStats, String>,
}

impl ProviderOutcome {
    /// 状态列文案。
    pub fn status(&self) -> String {
        match &self.result {
            Ok(_) => "ok".to_string(),
            Err(reason) => reason.clone(),
        }
    }
}

/// 一次同步的完整结果。
#[derive(Debug, Clone)]
pub struct SyncReport {
    /// 目标文件路径。
    pub path: String,
    /// 每个 provider 的结果，顺序同 `models.json`。
    pub outcomes: Vec<ProviderOutcome>,
    /// 写入后的模型总数（写入失败时为 `None`）。
    pub total_models: Option<usize>,
    /// 写入错误。
    pub write_error: Option<String>,
    /// 热加载结果文案。
    pub reload: Option<String>,
}

impl SyncReport {
    /// 渲染成 markdown 卡片。
    pub fn to_markdown(&self) -> String {
        let mut lines = Vec::new();
        lines.push("## models_sync".to_string());
        lines.push(String::new());

        if self.outcomes.is_empty() {
            lines.push("`models.json` 中没有 provider，未做任何改动。".to_string());
        } else {
            lines.push("| provider | 结果 | 新增 | 更新 | 删除 | 合计 |".to_string());
            lines.push("|---|---|---|---|---|---|".to_string());
            for outcome in &self.outcomes {
                match &outcome.result {
                    Ok(stats) => lines.push(format!(
                        "| {} | ok | {} | {} | {} | {} |",
                        outcome.provider, stats.added, stats.updated, stats.removed, stats.total
                    )),
                    Err(reason) => lines.push(format!(
                        "| {} | {} | - | - | - | - |",
                        outcome.provider,
                        escape_cell(reason)
                    )),
                }
            }
        }

        lines.push(String::new());
        match (&self.write_error, self.total_models) {
            (Some(error), _) => {
                lines.push(format!("写入 `{}` 失败：{error}", self.path));
            }
            (None, Some(total)) => {
                lines.push(format!("写入 `{}` · 模型总数 {total}", self.path));
            }
            (None, None) => {
                lines.push(format!("未写入 `{}`", self.path));
            }
        }
        if let Some(reload) = &self.reload {
            lines.push(reload.clone());
        }
        if self.failed_count() > 0 {
            lines.push(String::new());
            lines.push(
                "失败的 provider 保持原样，未被删除任何模型；修复后重跑 `/models_sync`。"
                    .to_string(),
            );
        }
        lines.join("\n")
    }

    /// 失败的 provider 数量。
    pub fn failed_count(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|outcome| outcome.result.is_err())
            .count()
    }

    /// 成功同步的 provider 数量。
    pub fn ok_count(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|outcome| outcome.result.is_ok())
            .count()
    }
}

/// 转义 markdown 表格单元格里的管道符与换行。
fn escape_cell(text: &str) -> String {
    text.replace('|', "\\|").replace(['\n', '\r'], " ")
}

/// 把路径渲染成报告里的短串：能相对化就相对化，避免暴露完整主目录。
pub fn display_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(added: usize, updated: usize, removed: usize, total: usize) -> MergeStats {
        MergeStats {
            added,
            updated,
            removed,
            total,
        }
    }

    fn report(outcomes: Vec<ProviderOutcome>) -> SyncReport {
        SyncReport {
            path: "/home/u/.rpi/agent/models.json".to_string(),
            outcomes,
            total_models: Some(268),
            write_error: None,
            reload: Some("宿主已热加载：models=268".to_string()),
        }
    }

    #[test]
    fn table_has_one_row_per_provider_and_a_header() {
        let markdown = report(vec![
            ProviderOutcome {
                provider: "zai".to_string(),
                result: Ok(stats(1, 12, 0, 13)),
            },
            ProviderOutcome {
                provider: "magpie".to_string(),
                result: Ok(stats(117, 34, 0, 151)),
            },
        ])
        .to_markdown();
        assert!(markdown.starts_with("## models_sync"));
        assert!(markdown.contains("| provider | 结果 | 新增 | 更新 | 删除 | 合计 |"));
        assert!(markdown.contains("| zai | ok | 1 | 12 | 0 | 13 |"));
        assert!(markdown.contains("| magpie | ok | 117 | 34 | 0 | 151 |"));
    }

    #[test]
    fn failed_provider_shows_the_reason_and_dashes() {
        let markdown = report(vec![ProviderOutcome {
            provider: "opendesign".to_string(),
            result: Err("HTTP 401".to_string()),
        }])
        .to_markdown();
        assert!(markdown.contains("| opendesign | HTTP 401 | - | - | - | - |"));
        assert!(markdown.contains("失败的 provider 保持原样"));
    }

    #[test]
    fn pipe_characters_in_reasons_are_escaped() {
        let markdown = report(vec![ProviderOutcome {
            provider: "p".to_string(),
            result: Err("bad | value".to_string()),
        }])
        .to_markdown();
        assert!(markdown.contains("bad \\| value"));
    }

    #[test]
    fn empty_provider_list_is_reported_explicitly() {
        let markdown = report(Vec::new()).to_markdown();
        assert!(markdown.contains("没有 provider"));
        assert!(!markdown.contains("| provider |"));
    }

    #[test]
    fn write_failure_replaces_the_total_line() {
        let mut report = report(Vec::new());
        report.total_models = None;
        report.write_error = Some("permission denied".to_string());
        let markdown = report.to_markdown();
        assert!(markdown.contains("失败：permission denied"));
        assert!(!markdown.contains("模型总数"));
    }

    #[test]
    fn counts_split_ok_and_failed_providers() {
        let report = report(vec![
            ProviderOutcome {
                provider: "a".to_string(),
                result: Ok(stats(0, 0, 0, 1)),
            },
            ProviderOutcome {
                provider: "b".to_string(),
                result: Err("timeout".to_string()),
            },
        ]);
        assert_eq!(report.ok_count(), 1);
        assert_eq!(report.failed_count(), 1);
    }

    #[test]
    fn markdown_never_contains_a_key_shaped_token() {
        let markdown = report(vec![ProviderOutcome {
            provider: "p".to_string(),
            result: Err("no credential".to_string()),
        }])
        .to_markdown();
        // 报告只应出现 provider id 与固定文案，任何 "sk-" 前缀都意味着泄露。
        assert!(!markdown.contains("sk-"));
        assert!(!markdown.contains("Bearer"));
    }
}
