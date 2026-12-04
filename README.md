# jianjie-rpi-models-sync

rpi 原生 Rust 扩展，提供两项独立能力：

| 能力 | 触发方式 | 作用 |
| --- | --- | --- |
| 模型同步 | 斜杠命令 `/models_sync` | 遍历 `models.json` 中每个 provider，用其 `baseUrl` 与 `apiKey` 请求远端 `/models`，以远端清单为准**全量对齐**本地模型列表，最后热加载 |
| 按粒度代理与同步配置 | `settings.json` 的 `rpiModelsGateway` 键 | `proxy` 子域：指定 provider / 模型 / 主机走 HTTP 代理；`sync` 子域：超时、重试、UA、排除列表等同步行为。**无命令**，纯配置驱动 |

两项能力互不影响：不配置代理时，本扩展对模型请求完全透明。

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

## 网关配置（`rpiModelsGateway`）

代理与同步行为都由 `~/.rpi/agent/settings.json` 的一个键承载，结构对齐 omp
`models-gateway` 扩展的 `config.yml`：一个顶层键内含 `proxy` 与 `sync` 两个子域。

```jsonc
{
  "rpiModelsGateway": {
    "proxy": {
      "enabled": true,
      "providers": {
        "zai": "http://127.0.0.1:7890",
        "opencode-go": { "proxy": "http://127.0.0.1:7891" }
      },
      "models": {
        "magpie/auto/glm-5.4": "http://127.0.0.1:7890",
        "magpie/auto/*": { "proxy": "http://127.0.0.1:7892" }
      },
      "hosts": {
        "auth.openai.com": "http://127.0.0.1:7897",
        "api.openai.com":  "http://127.0.0.1:7897",
        "chatgpt.com":     "http://127.0.0.1:7897"
      }
    },
    "sync": {
      "timeoutMs": 20000,
      "retries": 3,
      "retryDelayMs": 1500,
      "userAgent": "rpi-models-sync/1.0",
      "defaultContextWindow": 128000,
      "prune": true,
      "excludeProviders": [],
      "discoveryUrlOverrides": {
        "zai": "https://open.bigmodel.cn/api/coding/paas/v4/models"
      }
    }
  }
}
```

### 代理语义

| 项 | 说明 |
|---|---|
| 优先级 | `hosts` 精确 hostname > `models` 精确匹配 > `models` 最长前缀通配 > `providers.<id>` > 不代理 |
| `hosts` | 裸 hostname（小写、不含 scheme/端口/路径），**不扩散子域**；`hosts` 不接管 provider，只对已接管的 provider 的请求生效 |
| 模型 id 含 `/` | 按**第一个** `/` 切分 provider 与模型（如 `magpie/auto/glm-5.4`） |
| 通配 | 只支持**末尾** `*`；不会跨 provider 匹配 |
| 协议 | 只允许 `http://` / `https://`；SOCKS / PAC 明确拒绝（与宿主一致） |
| `enabled: false` | 全部恢复直连 |
| 未命中规则 | **直连**（与 omp 一致）；仍受进程 env 代理影响，与未接管 provider 完全相同 |
| 无配置 | 扩展不接管任何 provider，行为与未安装本扩展完全一致 |
| 兼容旧键 | 顶层 `rpiModelsProxy`（只有 providers/models）仍可读，启动时提示迁移到 `rpiModelsGateway.proxy` |

### 同步语义（`sync` 子域）

| 项 | 默认 | 说明 |
|---|---|---|
| `timeoutMs` | `15000` | 单请求超时；`/models_sync` 总预算自动随它放大 |
| `retries` | `1` | 网络错误 / 超时 / 5xx 的尝试次数（含首次），上限 10；4xx 不重试 |
| `retryDelayMs` | `1500` | 重试间隔 |
| `userAgent` | `rpi-models-sync/1.0` | HTTP `User-Agent` |
| `defaultContextWindow` | `128000` | 远端与本地都没有 `contextWindow` 时的兑底；`0` 禁用 |
| `prune` | `true` | `false` 时保留远端不再返回的本地模型 |
| `excludeProviders` | `[]` | 不同步的 provider（无 `/models` 清单接口的判定类 API） |
| `discoveryUrlOverrides` | `{}` | `provider -> /models URL`，清单端点与推理端点不同源时用；指定后不再推导候选 |

单个字段类型写错只记 warning 并回退默认值，不会让 `/models_sync` 失效。

#### omp 侧有、rpi 侧不适用的项

| omp 项 | 原因 |
|---|---|
| `modelsFile` | rpi 目标固定是 `<agent>/models.json`，由宿主决定 |
| `apiKeyCommandTimeoutMs` | 本扩展只支持 `$VAR` 展开，明确不支持 `!command` |
| `catalog` | rpi 没有机器可读的模型目录命令 |
| `prices` | 本扩展不做 models.dev 价格合并 |
| `report.overlay` / `priceDecimals` | rpi 扩展没有 overlay API，报告不含价格列 |

### 生效时机（重要）

扩展 provider 的注册发生在**插件加载期**。所以：

- **新增**一个 provider 的代理配置 → 需要 `/reload` 或重启 rpi；
- 已接管的 provider **改代理地址** → 只需 `/reload`（配置在请求时按 mtime 重读）。

启动时 stderr 会输出接管摘要：

```text
rpiModelsGateway: proxying 1 provider(s): zai
rpiModelsGateway: config is read at request time; run /reload after adding a provider
```

配置写错时只记录提示，**不会让 rpi 启动失败**，也不影响 `/models_sync`：

```text
rpiModelsGateway: invalid proxy for "providers.zai": unsupported proxy protocol "socks5"...
```

### 实现要点

不自写 HTTP 客户端，也不重复实现代理规则：

| 环节 | 复用的宿主能力 |
|---|---|
| 代理解析（`NO_PROXY`、后缀、端口、SOCKS 拒绝） | `rpi_ai::http::resolve_http_proxy_url_for_target` |
| client 构建 | `rpi_ai::http::client_builder_for(url, idle, Some(&env))` |
| 协议实现 | `rpi_ai::providers::{OpenAiCompletionsProvider, AnthropicProvider, OpenAiResponsesProvider}` |
| 凭据注入 | 宿主 `binding.prepare()` 已把 `api_key` 写进请求 |
| 流式增量 | `register_streaming_provider` + SDK `provider_callbacks!` |
| 接管同名 provider | `rpi-runtime` 扩展工厂优先于内置协议工厂 |

显式配置会**覆盖**进程级 `NO_PROXY`：被配置的 provider 一定走代理，未被配置的不受影响。

代理 URL 中的账号密码（`user:pass@`）在所有输出中都脱敏为 `***`。

## 测试

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

`tests/fixtures/` 是四种真实网关响应形状的脱敏样本，用于固定解析与合并行为。

## 设计文档

见 `doc/models-sync-plan.md`。
