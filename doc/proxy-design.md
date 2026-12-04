# 按 provider / 模型粒度代理 —— 设计方案（settings.json 配置版）

> 目标：让指定 provider，或某 provider 下的指定模型，其模型 API 请求经 HTTP 代理发出，
> 其余请求保持直连。**不新增任何斜杠命令**，全部行为由 `settings.json` 配置驱动。
> 实现上复用 rpi 自身的代理解析、client 构建与协议实现，不自写 HTTP 客户端。

## 0. 结论与前提

### 宿主能力现状

`rpi-ai/src/http.rs` 已实现完整的 HTTP 代理解析与 client 构建：

| 能力 | 签名 | 说明 |
| --- | --- | --- |
| 代理解析 | `resolve_http_proxy_url_for_target(target_url, env: Option<&HashMap<..>>) -> Result<Option<Url>, String>` | 支持 `http_proxy`/`https_proxy`/`all_proxy`/`no_proxy`，大小写不敏感；`NO_PROXY` 支持 `*`、精确主机、`.`/`*` 后缀、可选端口；拒绝 SOCKS/PAC |
| client 构建 | `build_client(target_url, idle_timeout_ms, env: Option<&HashMap<..>>)` | **env 可注入**，不只读进程环境 |
| 动态按 URL 选代理 | 用 `Proxy::custom` + 上表解析 | 宿主内置 provider 就是这样做的 |

### 为什么现有配置能力不够

`rpi-runtime/src/provider.rs:149` 的 `provider_http_client()` **只接受一份全局 env map**，
所有 provider 共用。`models.json` 的 `ProviderConfig` 没有代理字段
（已核对 `rpi-runtime/src/config.rs:70-126`），`rpi-ai` 的 client 构建也不接受
「provider 级代理」参数。

因此「按 provider / 模型分流」必须由扩展注入，注入点是
`register_streaming_provider`。

### 为什么这次选择 settings.json 而非 models.json

上一版方案把 `proxy` 字段写进 `models.json`。改为 settings.json 的收益：

1. **零侵入宿主 schema**。`models.json` 的 `ProviderConfig`/`ModelDefinition` 是宿主强类型结构，
   未来若加 `deny_unknown_fields`，多出的 `proxy` 键会让整份文件读取失败
   （上一轮 `cost` 缺字段就导致过整份文件不可读）。settings.json 是扩展自行解析的自由 JSON，
   宿主不校验未知键。
2. **符合本机既有约定**。`rpiNotify`、`rpiLens`、`rpiBackgroundTasks` 等扩展都在
   settings.json 用 `rpiXxx` 命名空间存放配置，本扩展沿用 `rpiModelsProxy`。
3. **纯读配置，无命令**。用户直接编辑 settings.json，无需学习命令语法。

### 生效时机（必须让用户知道）

扩展 provider 的注册发生在**插件加载期**。因此：

- 首次新增代理配置后，需要 `/reload` 或重启 rpi 才生效；
- 已注册的 provider 再改代理 URL，只需 `/reload`（工厂每次请求读当前配置），
  不需要重启进程。

这不是设计缺陷，是 `register_streaming_provider` 的 ABI 约束。文档与 README 必须写明。

## 1. 目标与范围

### 包含项

- 配置位于 `~/.rpi/agent/settings.json` 的 `rpiModelsProxy` 键
- 支持两级粒度，模型级覆盖 provider 级：
  - provider 级：给该 provider 下所有模型走同一代理
  - 模型级：只给指定模型走代理
- 代理 URL 只允许 `http://` / `https://`；SOCKS/PAC 明确拒绝（与宿主一致）
- 代理解析与 client 构建全部调用 `rpi_ai::http`，不重复实现规则
- 协议实现复用 `rpi_ai::providers::{OpenAiCompletionsProvider, AnthropicProvider, OpenAiResponsesProvider}`
- 保持流式输出：经 `register_streaming_provider` + SDK `drive` 逐块转发
- 只注册「配置了代理」的 provider；未配置的 provider 完全不经过扩展，行为与改动前一致
- 启动时向 stderr / 事件日志输出一行注册摘要，便于确认生效

### 排除项

- **不新增任何斜杠命令**（包括 `list`/`set`/`test`）
- 不做 SOCKS / PAC 代理
- 不接管进程级 `HTTP_PROXY` 全局行为（那是宿主既有逻辑）
- 不改写请求体、不做 TLS 拦截、不注入证书
- 不代理工具调用（`bash`/`read` 等）
- 不改 `models.json`、不读 `auth.json`

## 2. 配置形态

### settings.json 结构

```jsonc
{
  "rpiModelsProxy": {
    "enabled": true,
    "providers": {
      // provider 级：zai 下所有模型走 7890
      "zai": "http://127.0.0.1:7890",

      // provider 也可写成对象，便于将来扩展（如 per-provider noProxy）
      "opencode-go": {
        "proxy": "http://127.0.0.1:7891"
      }
    },
    "models": {
      // 模型级：键为 "<provider>/<model-id>"，值覆盖 provider 级
      // 注意模型 id 本身可含 "/"（如 magpie 的 auto/glm-5.4），
      // 因此按**第一个** "/" 切分 provider 与 model。
      "magpie/auto/glm-5.4": "http://127.0.0.1:7890",
      // 也可用对象形式，显式指定正则以匹配多个模型
      "magpie/auto/*": {
        "proxy": "http://127.0.0.1:7890"
      }
    }
  }
}
```

### 字段语义

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `enabled` | bool，默认 `true` | 总开关；`false` 时扩展不注册任何 provider |
| `providers.<id>` | string 或 `{proxy}` | provider 级代理 |
| `models."<provider>/<pattern>"` | string 或 `{proxy}` | 模型级代理；`pattern` 支持末尾 `*` 通配 |

### 解析优先级

对一次请求 `(provider_id, model_id)`：

1. `models` 中精确匹配 `<provider>/<model>`
2. `models` 中通配匹配 `<provider>/<pattern>*`（最长前缀优先）
3. `providers.<provider>`
4. 都没有 → **不注册该 provider**（走宿主直连，扩展零介入）

### 安全与脱敏

代理 URL 可能含 `user:pass@`。任何输出（stderr 摘要、错误消息）都必须把
userinfo 打码为 `***`，只保留 `scheme://host:port`。

## 3. 与宿主 provider 栈的协作

### 3.1 覆盖机制

`rpi-runtime/src/provider/factories.rs:181`：

```rust
let factory = self.providers.get(&(provider_id.into(), api.as_str().into()))
    .or_else(|| self.protocols.get(api.as_str()))
```

扩展注册的 `(provider_id, api_style)` 优先于宿主内置协议工厂。因此扩展只需注册
**与目标 provider 同名、同 `api`** 的实现，就能接管该 provider 的请求。

### 3.2 模型列表仍由 models.json 决定

`ConfiguredProvider.models()` 返回 `binding.descriptors()`，即 `models.json`
解析出的模型列表；`rpi --list-models` 也读同一份。扩展 provider 的 manifest
只需声明最小模型集（甚至可只声明 id 与 api），模型列表的权威来源仍是 models.json。

这意味着：**代理配置不影响模型目录**，用户不需要在两处维护模型。

### 3.3 凭据由宿主注入

`rpi-runtime/src/provider/binding.rs:170` 的 `prepare()` 把 `RequestAuth`
（api_key 或 headers）写入 `options`。扩展工厂从 `options.api_key` 取值即可，
不需要自己读 `models.json` 的 `apiKey`，也不需要处理 `$ENV` 展开。

### 3.4 调用链

```
用户请求 (provider_id, model_id)
  → ConfiguredProvider.stream_simple
      ├─ binding.binds(model)      绑定校验
      ├─ binding.prepare(model, opts)  注入 api_key
      └─ inner = 扩展注册的 PluggableProvider
            → 宿主 spawn_blocking 调用插件 stream_fn
                → SDK provider::drive
                    → 插件工厂 factory(ctx, model, opts)
                        ├─ 查代理（模型级 > provider 级）
                        ├─ client_builder_for(base_url, idle, Some(&env))
                        └─ OpenAiCompletionsProvider::with_models_without_env_api_key(...)
                    → 逐块 emit 增量（ProviderStreamEmitFn）
```

## 4. 工厂实现要点

```rust
use rpi_ai::http::client_builder_for;
use rpi_ai::providers::openai_completions::OpenAiCompletionsProvider;

fn factory(model: &Model, opts: &SimpleStreamOptions) -> Result<Arc<dyn Provider>, String> {
    // 1) 取当前配置（带 mtime 缓存，见 4.2）
    let cfg = config_snapshot();
    // 2) 解析代理：模型级 > provider 级
    let Some(proxy) = cfg.proxy_for(&model.provider, &model.id) else {
        return Err("no proxy configured for this model".into());
    };
    // 3) 构造 env 交给宿主的代理解析，规则零重复实现
    let env = HashMap::from([
        ("all_proxy".to_string(), proxy.clone()),
        // 不让宿主的进程级 no_proxy 意外绕过我们显式指定的代理
        ("no_proxy".to_string(), String::new()),
    ]);
    let client = client_builder_for(&model.base_url, None, Some(&env))?
        .build()
        .map_err(|e| e.to_string())?;
    // 4) 复用宿主的协议实现
    Ok(Arc::new(OpenAiCompletionsProvider::with_models_without_env_api_key(
        model.provider.clone(),
        opts.api_key.clone(),
        client,
        vec![model.clone()],
    )))
}
```

关键点：

- `env` 里显式写空 `no_proxy`，避免用户环境的 `NO_PROXY` 让「明确要代理」的请求被绕过
- 按 `model.api` 分派到对应协议实现（`openai-completions` / `anthropic-messages` / `openai-responses`）
- 不碰 `model.headers` / `opts.headers`，宿主已处理

### 4.2 配置缓存

工厂每次请求都会被调用。为避免每请求读盘：

```rust
struct CachedConfig {
    mtime: Option<SystemTime>,
    parsed: Arc<ProxyConfig>,
}
static CACHE: OnceLock<Mutex<CachedConfig>> = OnceLock::new();
```

读 `settings.json` 的 `metadata().modified()`，mtime 未变则复用已解析结果。
这样 `/reload` 后改配置能立即生效，且不产生额外 IO。

## 5. 涉及文件

| 文件 | 变更 |
| --- | --- |
| `Cargo.toml` | 启用 `rpi-plugin-sdk` 的 `provider` feature；直接依赖 `rpi-ai = "=0.31.0"`（`providers` feature） |
| `src/proxy_config.rs` | 新增：settings.json 读取、`rpiModelsProxy` 解析、target 匹配、URL 校验、脱敏 |
| `src/proxy_provider.rs` | 新增：按配置注册 provider、工厂实现、client 构建、mtime 缓存 |
| `src/lib.rs` | 注册期按配置调用 `proxy_provider::register_all`；保留既有 `/models_sync` |
| `src/report.rs` | 复用 markdown 输出能力（仅用于启动摘要的错误提示，不加命令） |
| `tests/proxy_config.rs` | 新增：配置解析、优先级、通配匹配、URL 校验、脱敏单测 |
| `tests/proxy_provider.rs` | 新增：工厂选代理、env 构造、协议分派的纯逻辑单测（不联网） |
| `README.md` | 新增代理配置章节，写明生效时机与退路 |
| `doc/proxy-design.md` | 本文件 |

## 6. 风险与取舍

| 风险 | 影响 | 处置 |
| --- | --- | --- |
| 注册发生在加载期 | 改配置需 `/reload` | README 与启动摘要明确提示；mtime 缓存让重载后立即生效 |
| `rpi-ai` 版本必须与宿主严格一致 | 版本错位导致 `Model` 等类型不兼容、ABI 不匹配 | 用 `=0.31.0` 精确版本，与 `rpi-plugin-sdk =0.31.0` 同批升级 |
| 扩展覆盖 provider 失败会静默退回直连 | 用户以为代理生效 | 启动摘要输出「已接管 N 个 provider」；失败时 stderr 明确报错 |
| 空 `no_proxy` 覆盖用户环境 | 用户全局 `NO_PROXY` 对已配置代理的 provider 失效 | 这是有意为之：显式配置优先于环境；未配置的 provider 不受影响 |
| 通配匹配歧义 | 多模式命中时不可预期 | 规定「精确 > 最长前缀通配 > provider 级」，单测固定 |
| 代理不可达时错误信息不直观 | 排查困难 | 工厂构建/请求失败时，错误消息附带脱敏后的代理地址 |
| settings.json 被其他工具重写 | 配置丢失 | 只读不写，扩展从不修改 settings.json |

## 7. WBS

### Q1 配置层

| 任务 | 文件 | 验证 | 依赖 |
| --- | --- | --- | --- |
| Q1.1 `rpiModelsProxy` 结构解析（含 string / object 两种写法） | `src/proxy_config.rs` | 单测：合法、缺省、非法类型 | - |
| Q1.2 target 匹配：精确 > 最长前缀通配 > provider 级 | `src/proxy_config.rs` | 单测：含 `/` 的模型 id、多通配命中 | Q1.1 |
| Q1.3 代理 URL 校验（http/https 允许；socks/pac/相对路径拒绝） | `src/proxy_config.rs` | 单测 | Q1.1 |
| Q1.4 脱敏：`scheme://host:port`，userinfo → `***` | `src/proxy_config.rs` | 单测 | Q1.3 |
| Q1.5 mtime 缓存读取 | `src/proxy_config.rs` | 单测：mtime 变则重读 | Q1.1 |

### Q2 Provider 桥接

| 任务 | 文件 | 验证 | 依赖 |
| --- | --- | --- | --- |
| Q2.1 依赖调整：`provider` feature + `rpi-ai =0.31.0` | `Cargo.toml` | `cargo build` | - |
| Q2.2 工厂：查代理 → 构造 env → `client_builder_for` → 协议 provider | `src/proxy_provider.rs` | 单测：注入假配置断言选中的代理与协议 | Q1.2, Q2.1 |
| Q2.3 按 `model.api` 分派三种协议实现 | `src/proxy_provider.rs` | 单测：三种 api 各一条 | Q2.2 |
| Q2.4 注册：仅为有代理配置的 provider 调用 `register_streaming_provider`，manifest 声明模型 | `src/proxy_provider.rs` | 集成测试：无配置时零注册 | Q2.2 |
| Q2.5 启动摘要输出（已接管 provider 列表，脱敏） | `src/lib.rs` | 手动验证 stderr | Q2.4 |

### Q3 集成与验证

| 任务 | 验证 |
| --- | --- |
| Q3.1 单测 + 集成测试全绿 | `cargo test` |
| Q3.2 静态检查 | `cargo clippy --all-targets -- -D warnings`、`cargo fmt --check` |
| Q3.3 宿主加载 | `rpi --extension <dll> --local-only --list-models` 正常 |
| Q3.4 真实代理验证 | 配一个必然不可达的代理（如 `http://127.0.0.1:1`），该 provider 请求应报代理连接失败；未配置的 provider 仍正常 |
| Q3.5 直连不受影响 | 无 `rpiModelsProxy` 配置时，行为与改动前完全一致 |
| Q3.6 脱敏 | 错误消息中不出现 `user:pass` |

## 8. 验收标准

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo build --release
```

全部通过。

### 行为验收

1. **无配置时零影响**
   settings.json 无 `rpiModelsProxy` → 扩展不注册任何 provider →
   所有模型请求与未安装本扩展时一致。

2. **provider 级代理生效**
   ```jsonc
   "rpiModelsProxy": { "providers": { "zai": "http://127.0.0.1:1" } }
   ```
   `/reload` 后，`zai` 的请求失败并提示代理连接失败；`magpie` 等其他 provider 正常。

3. **模型级覆盖 provider 级**
   ```jsonc
   "rpiModelsProxy": {
     "providers": { "magpie": "http://127.0.0.1:1" },
     "models": { "magpie/auto/glm-5.4": "http://127.0.0.1:2" }
   }
   ```
   `magpie/auto/glm-5.4` 走 `:2`，同 provider 其他模型走 `:1`，两者错误码可区分。

4. **`enabled: false` 立即失效**
   设 `enabled: false` 后 `/reload`，所有 provider 恢复直连。

5. **非法配置安全降级**
   `socks5://127.0.0.1:1080` → 启动摘要报「不支持的代理协议」，该 provider 不注册（走直连），
   不影响其他 provider，也不导致 rpi 启动失败。

6. **脱敏**
   代理 `http://user:secret@127.0.0.1:7890` → 输出中出现 `http://***@127.0.0.1:7890`，
   不出现 `secret`。

## 9. 需要你确认的 1 点

配置键名用 `rpiModelsProxy`（与本机 `rpiNotify` / `rpiLens` / `rpiBackgroundTasks`
命名风格一致）。

如果你希望换成别的名字（例如 `rpiProxy`、`modelsProxy`），现在告诉我，否则我按
`rpiModelsProxy` 实现。
