# jianjie-rpi-model-gateway 实施计划

> 扩展定位：rpi 原生 Rust cdylib 扩展，提供唯一斜杠命令 `/models_sync`，
> 以远端 `/models` 接口为权威来源，全量对齐 `~/.rpi/agent/models.json`。

## 1. 目标与范围

**一句话目标**：执行 `/models_sync` 时，遍历 `models.json` 中全部 provider，
用其 `baseUrl + apiKey` 拉取远端模型清单，并把结果完全对齐写回 `models.json`，随后热加载。

### 包含项

- 唯一入口命令 `/models_sync`，无参数、无子命令、无 flag。
- provider 凭据来源：仅 `models.json` 中该 provider 的 `apiKey` 字段（支持 `$ENV` / `${ENV}` 展开）。
- 远端接口发现：`{baseUrl}/models`，Base URL 不以 `/v1|/v2|/v3` 结尾时回退 `{baseUrl}/v1/models`。
- 鉴权：`anthropic-messages` 用 `x-api-key` + `anthropic-version: 2023-06-01`；其余用 `Authorization: Bearer`；叠加 provider 自带 `headers`。
- 响应解析：兼容 `data[]` / `models[]`，字段回退链见第 3.4 节。
- 合并策略：以远端为准，远端有的追加/更新，远端没有的**直接删除**。
- 写入：不备份，同目录临时文件 + `rename` 原子替换，保留 2 空格缩进与 provider 声明顺序。
- 写后调用 `ReloadModels`（action 31）热加载模型目录。
- 结果以 markdown 卡片形式返回命令输出，不出现密钥明文。

### 排除项

- 不读 `~/.rpi/auth.json`（本机已确认该文件不存在，`~/.rpi/` 与 `~/.rpi/agent/` 均无）。
- 不支持 `apiKey` 的 `!command` shell 展开（仅 `$VAR` / `${VAR}`）。
- 不提供 `--dry-run` / `--prune` / 按 provider 过滤等任何参数。
- 不修改 provider 级字段（`name` / `baseUrl` / `apiKey` / `api` / `headers` / `authHeader`）。
- 不做 `models.json` 备份、不做版本轮转。
- 不写日志文件，失败原因只进命令报告与 stderr。
- 不处理 `auth.json` 里的 OAuth 凭据。

## 2. 涉及文件

| 文件 | 职责 |
|---|---|
| `Cargo.toml` | crate 元数据、cdylib+rlib、依赖（`rpi-plugin-sdk` / `serde_json` / `reqwest`） |
| `rpi-extension.json` | 扩展目录元数据（name/description/version/type/license） |
| `README.md` | 使用说明、构建与安装命令、行为边界 |
| `src/lib.rs` | `rpi_plugin_register` 入口、平台与优先级声明、命令注册、错误码收敛 |
| `src/config.rs` | agent 目录解析（`RPI_CODING_AGENT_DIR` 优先）、`models.json` 路径 |
| `src/secret.rs` | `apiKey` 的 `$ENV` 展开、掩码脱敏工具 |
| `src/probe.rs` | URL 候选、按 `api` 构造 header、HTTP 拉取、超时与体积上限 |
| `src/parse.rs` | 四种响应形状归一化为 `ModelMeta`（字段回退链、cost 单位换算） |
| `src/merge.rs` | 按 `id` 对齐的合并/删除策略 |
| `src/store.rs` | JSON 树原地改写、原子写入 |
| `src/report.rs` | markdown 报告生成（密钥脱敏） |
| `src/command.rs` | `/models_sync` FFI 回调：参数解析 → 并发拉取 → 合并 → 写入 → 热加载 → 输出 |
| `tests/behavior.rs` | 解析、合并、写入的单元/集成测试 |
| `tests/fixtures/*.json` | 四种真实响应形状的固定样本（脱敏） |

## 3. 关键设计

### 3.1 命令契约

```text
/models_sync
```

- 注册名 `models_sync`（宿主比较时 `trim_start_matches('/')`，与用户输入 `/models_sync` 一致）。
- 回调入参是宿主信封 `{"args":"...","command":"/models_sync"}`；本扩展**忽略 `args` 内容**。
- 用 SDK 的 `string_handler!` 宏注册，保持 `#![forbid(unsafe_code)]`。
- 输出 `{"kind":"message","text":"<markdown>"}`（宿主对 `markdown:true` 走 markdown 渲染，本扩展用纯文本卡片避免样式意外）。

### 3.2 执行模型

命令回调在 TUI 线程同步执行，因此必须限时：

- 每个 provider 一个 `std::thread`，内部用 `reqwest::blocking`，单请求超时 15s。
- 主线程用 `mpsc::recv_timeout` 收集，总预算 20s；超时的 provider 记为 `timeout` 并跳过。
- 失败 provider 的 `models` 数组**原样保留**（不删），避免一次网络抖动清空整份配置。
- 远端返回 `200` 但模型列表为空时，同样跳过并报告 `empty list`（防止异常响应把本地清空）。

### 3.3 远端请求

- URL 候选：`{baseUrl}/models`；若 `baseUrl` 不以 `/v1`、`/v2`、`/v3` 结尾，再试 `{baseUrl}/v1/models`。
- `404` / `405` 视为「换下一个候选」，其他非 2xx 判定该 provider 失败并记录状态码。
- 响应体上限 1 MiB，先查 `Content-Length`，再查实际长度。
- 结果按 `id` 排序去重（与宿主 `rpi-cli::provider_probe` 保持一致）。

### 3.4 字段归一化回退链

| `models.json` 字段 | 取值顺序 |
|---|---|
| `id` | `id` → `slug` → `name`；剥离 `models/` 前缀 |
| `name` | `name` → `display_name` → `magpie_label` → 省略（不写） |
| `contextWindow` | `contextWindow` → `context_window` → `context_length` → `max_input_tokens` → `limit.context` → `metadata.context_limit` |
| `maxTokens` | `maxTokens` → `max_tokens` → `max_output_tokens` → `limit.output` → `metadata.output_budget` |
| `reasoning` | `reasoning`(bool) → `capabilities.reasoning.supported` |
| `input` | `modalities.input` → `architecture.input_modalities`，归一为 `["text"]` / `["text","image"]` 子集 |
| `cost` | 单位由字段来源决定，见下表 |

`cost` 单位判定（USD / 百万 token）：

| 来源字段 | 单位 | 处理 |
|---|---|---|
| `pricing.prompt` / `pricing.completion` / `pricing.input_cache_read` | USD / token | × 1_000_000 |
| `cost.text.input.price` / `cost.text.output.price` / `cost.text.input.cache.read` | USD / 百万 token | 直取 |
| `cost.input` / `cost.output` / `cost.cacheRead` / `cost.cacheWrite` | USD / 百万 token | 直取 |

任一字段推导不出 → 该字段**不写**，保留本地既有值（禁用 0 覆盖真实值）。

### 3.5 合并策略

按 `id` 对齐，结果数组顺序 = 远端返回顺序：

| 情况 | 行为 |
|---|---|
| 远端有、本地无 | 追加（写入归一化字段） |
| 远端有、本地有 | 逐字段「远端有值才覆盖」，本地独有字段（`compat`、`thinkingLevelMap`、模型级 `headers`、`baseUrl`）保留 |
| 远端无、本地有 | **删除**该模型条目 |
| provider 请求失败 / 超时 / 空列表 | 该 provider `models` 完全不动 |

### 3.6 写入

- 直接在内存 JSON 树上改 `providers[h].models`，不整体反序列化到强类型，避免丢未知字段。
- 不备份。
- 同目录临时文件 `models.json.tmp-<pid>-<nanos>` 写入后 `fs::rename` 覆盖（Windows 上 `std::fs::rename` 走 `MOVEFILE_REPLACE_EXISTING`）。
- 序列化用 2 空格缩进，末尾补换行，与现有文件风格一致。
- 写入失败不产生半截文件，报告里给出错误原因。

### 3.7 热加载

写入成功后调用 `RuntimeActionId::ReloadModels`（action 31），把 `{"models":N}` 写进报告；
宿主不支持时（老版本返回 unknown action）降级为提示「重启 rpi 生效」，不影响写入结果。

## 4. WBS

### Level 1：A. 项目骨架

| 任务 | 内容 | 验证 | 依赖 |
|---|---|---|---|
| A1 `Cargo.toml` | 包名 `jianjie-rpi-models-sync`，lib 名 `jianjie_rpi_models_sync`，`crate-type = ["cdylib","rlib"]`，依赖 `rpi-plugin-sdk = "=0.31.0"`、`serde_json`、`reqwest 0.12`（`blocking`,`json`,`rustls-tls`，`default-features=false`），`[lints.rust] unsafe_code = "forbid"` | `cargo metadata --no-deps` 解析成功 | - |
| A2 `rpi-extension.json` | 名称、中英描述、`version 0.1.0`、`type extension`、`license MIT` | JSON 可解析 | - |
| A3 `README.md` | 功能、命令用法、构建与安装、行为边界（不备份/不读 auth.json/失败不动本地） | 人工核对 | - |
| A4 `src/lib.rs` | `rpi_plugin_register`：`declare` 平台与优先级 60；缺失 `register_command` 返回错误码；命令注册失败即整体失败 | `cargo build` 通过 | A1 |

### Level 1：B. 路径与凭据

| 任务 | 内容 | 验证 | 依赖 |
|---|---|---|---|
| B1 `src/config.rs` | `agent_dir()`：`RPI_CODING_AGENT_DIR`（必须绝对路径）优先，否则 `~/.rpi/agent`；`models_path()`；`HOME` 缺失时返回明确错误 | 单测覆盖环境变量优先级与相对路径拒绝 | A4 |
| B2 `src/secret.rs` | `expand_env()`：`$VAR` / `${VAR}` / `$$` 转义 / `$!` 转义；未定义变量 → `None`；`mask()`：保留前 3 + 后 4 | 单测覆盖展开、未定义、掩码 | A4 |

### Level 1：C. 拉取与解析

| 任务 | 内容 | 验证 | 依赖 |
|---|---|---|---|
| C1 `src/probe.rs` | `model_url_candidates()`、`request_headers()`、`fetch_models()`（15s 超时、1 MiB 上限、404/405 换候选） | 单测覆盖 URL 候选、anthropic/openai header 差异 | B1 |
| C2 `src/parse.rs` | `ModelMeta` 结构；四种形状归一化；`cost` 单位换算；`input` 模态归一 | 用 4 份 fixture 断言字段结果 | C1 |
| C3 `tests/fixtures/*.json` | zai（仅 `id`）、opencode-go（`limit`/`modalities`/`cost.text`）、magpie（`context_window`/`pricing` 每 token）、opendesign（`architecture`/`metadata`）各一 | 供 C2 与 E1 使用 | - |

### Level 1：D. 合并与写入

| 任务 | 内容 | 验证 | 依赖 |
|---|---|---|---|
| D1 `src/merge.rs` | 按 `id` 对齐；远端有值才覆盖；远端缺失则删除；失败 provider 跳过 | 单测覆盖新增/更新/删除/失败四类 | C2 |
| D2 `src/store.rs` | 读 JSON → 提供 `providers` 可变访问 → 2 空格缩进序列化 → 临时文件 + `rename` | 单测：写入后可重新解析且内容一致；解析失败不破坏原文件 | D1 |

### Level 1：E. 编排与输出

| 任务 | 内容 | 验证 | 依赖 |
|---|---|---|---|
| E1 `src/report.rs` | markdown 表格：provider / 结果 / 新增 / 更新 / 删除；末行给出写入路径、模型总数、热加载结果 | 单测：表格列数、密钥不出现 | D1 |
| E2 `src/command.rs` | `string_handler!` 回调：读 `models.json` → 每 provider 起线程拉取 → 20s 总预算收集 → 合并 → 写入 → `ReloadModels` → 输出报告；全链路错误收敛为可读文本 | 单测覆盖无 provider、全失败、成功三类 | C1, D2, E1 |

### Level 1：F. 验证与交付

| 任务 | 内容 | 验证 | 依赖 |
|---|---|---|---|
| F1 `tests/behavior.rs` | 端到端（无需网络）：临时目录造 `models.json`，注入 fixture 响应，断言写回结果与报告 | `cargo test` 全绿 | E2 |
| F2 构建与手动验证 | `cargo build --release`；`cargo clippy -- -D warnings`；`cargo fmt --check` | 均通过，产物 `target/release/jianjie_rpi_models_sync.dll` 存在 | F1 |
| F3 本机真实同步 | 安装后在 TUI 执行 `/models_sync`，人工核对报告与 `models.json` 差异 | 报告与文件一致；`rpi --list-models` 数量与之一致 | F2 |

## 5. 风险与取舍

| 项 | 决策 | 理由 / 回退 |
|---|---|---|
| 远端失败时是否删除本地 | 不删除，整条 provider 跳过 | 避免网络抖动清空配置；若需严格对齐，可后续改为「失败也删」，改动点只在 `merge.rs` 一个分支 |
| 远端 200 但空列表 | 跳过并报告 `empty list` | 空列表极可能是网关异常；与「严格对齐」的偏差在此处显式记录 |
| 不读 `auth.json` | 已实测本机不存在该文件 | 减少一条凭据路径与一类错误；将来需要时在 `secret.rs` 增加回退即可 |
| `!command` 展开不支持 | 明确不支持 | 避免插件执行 shell 带来的安全面 |
| 不备份 | 按用户要求直接写入 | 原子写入规避半截文件；误删模型只能靠用户自有版本管理（仓库/快照） |
| 命令同步执行 | 采用线程 + 20s 总预算 | 4 个 provider 实测总耗时 < 2s；超时不阻塞其余 provider |
| `cost` 单位 | 按字段来源判定，不做全局假设 | 实测 magpie 每 token、opencode-go 每百万；推导不出时不写，保留本地值 |
| 丢弃 provider 级未知字段 | 不丢弃（只改 `models`） | 避免破坏用户手工维护的 `headers` / `compat` |
| 平台 | `windows` / `macos` / `linux` 全平台 | 无平台特定 API，仅 `std::fs` 与 `reqwest` |

## 6. 验收标准

### 构建与静态检查

```sh
cargo build --release
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

预期：全部成功；产物 `target/release/jianjie_rpi_models_sync.dll`（Windows）存在。

### 单元与集成测试

```sh
cargo test --test behavior
```

预期：以下断言全部通过

- 四种 fixture 的 `id`/`name`/`contextWindow`/`maxTokens`/`reasoning`/`input`/`cost` 解析结果符合 3.4 节回退链。
- `magpie` 的 `pricing.prompt = 0.00000119516` 换算为 `cost.input = 1.19516`。
- 合并四类场景：新增、字段更新、远端缺失删除、provider 失败保持原样。
- 写回后的 JSON 可被重新解析，`providers` 顺序与 provider 级字段不变。
- 报告中不出现任何 `apiKey` 明文。

### 本机真实同步

```sh
rpi extension install jianjie-rpi-models-sync --path . --scope global
```

TUI 内执行 `/models_sync`，预期：

- 输出 markdown 表格，4 个 provider 全部 `ok`；
- `~/.rpi/agent/models.json` 中 `magpie` 模型数从 34 增至 151、`opendesign` 从 63 增至 64、`opencode-go` 从 37 降至 36、`zai` 保持 13；
- 末行显示热加载成功；
- `rpi --list-models` 的模型总数与报告一致。

### 边界行为

- `RPI_CODING_AGENT_DIR` 指向不存在目录：报告明确错误，不 panic、不创建文件。
- 某 provider `apiKey` 缺失：该 provider 报 `no credential`，其余 provider 正常同步。
- 手动把某 provider `apiKey` 改成非法值：报 `HTTP 401`，该 provider 的 `models` 原样保留。
