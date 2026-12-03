# jianjie-rpi-models-sync

rpi 原生 Rust 扩展。提供唯一斜杠命令 `/models_sync`：遍历 `~/.rpi/agent/models.json`
中每个 provider，用它的 `baseUrl` 与 `apiKey` 请求远端 `/models`，再以远端清单为准
**全量对齐**本地模型列表，最后热加载模型目录。

## 构建

```sh
cargo build --release
# 产物：target/release/jianjie_rpi_models_sync.dll（Linux/macOS 为 .so/.dylib）
```

## 安装

```sh
rpi extension install jianjie-rpi-models-sync --path . --scope global
```

## 使用

在 rpi TUI 里执行：

```
/models_sync
```

命令不接受任何参数。执行后会在会话里输出一张 markdown 结果表：

| provider | 结果 | 新增 | 更新 | 删除 | 合计 |
|---|---|---|---|---|---|
| zai | ok | 0 | 0 | 0 | 13 |
| opencode-go | ok | 0 | 1 | 0 | 36 |
| opendesign | ok | 1 | 63 | 0 | 64 |
| magpie | HTTP 401 | - | - | - | - |

表后一行给出写入路径、模型总数与热加载结果。

## 行为语义

- **以远端为准**：远端返回的模型追加或更新；远端不再返回的模型**从本地删除**。
- **失败不动本地**：provider 请求失败（网络、非 2xx、超时、远端返回空列表）时，
  该 provider 的 `models` 原样保留。一次网络抖动不会清空配置。
- **字段有值才覆盖**：远端没给出的字段（`compat`、`thinkingLevelMap`、模型级
  `headers`、模型级 `baseUrl` 等）保留本地值，不做 `0`/`false` 覆盖。
- **不备份**：直接原子写回（同目录临时文件 + `rename`），写入失败不会留下半截 JSON。
- **不读 `auth.json`**：凭据只来自 `models.json` 的 `apiKey`，支持 `$ENV` / `${ENV}` 展开。
- **只改 `models`**：provider 级字段（`apiKey` / `baseUrl` / `api` / `headers`）一律不动。
- **密钥不外泄**：命令报告与日志中都不出现 `apiKey`。

## 字段来源

远端响应形状因网关而异，扩展按下面的回退链取值（推导不出就不写）：

| `models.json` | 取值顺序 |
|---|---|
| `id` | `id` → `slug` → `name`（剥离 `models/` 前缀） |
| `name` | `name` → `display_name` → `magpie_label` |
| `contextWindow` | `contextWindow` → `context_window` → `context_length` → `max_input_tokens` → `limit.context` → `metadata.context_limit` |
| `maxTokens` | `maxTokens` → `max_tokens` → `max_output_tokens` → `limit.output` → `metadata.output_budget` |
| `reasoning` | `reasoning` → `capabilities.reasoning.supported` |
| `input` | `modalities.input` → `architecture.input_modalities`，折叠为 `text` / `image` |
| `cost` | `cost.text.*.price`（USD/百万，直取）→ `cost.*`（直取）→ `pricing.*`（USD/token，×1e6） |

## 请求约定

- 端点候选：`{baseUrl}/models`，Base URL 未带 `/v1|/v2|/v3` 时再试 `{baseUrl}/v1/models`；
  404/405 换下一个候选，其余非 2xx 判定失败。
- 鉴权：`anthropic-messages` 用 `x-api-key` + `anthropic-version`；其余用
  `Authorization: Bearer`；provider 的 `headers` 会叠加，但不覆盖鉴权头。
- 单请求超时 15s，全部 provider 总预算 20s，响应体上限 1 MiB。

## 测试

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

`tests/fixtures/` 是四种真实网关响应形状的脱敏样本，用于固定解析与合并行为。

## 设计文档

见 `doc/models-sync-plan.md`。
