# RFC-0052：Provider 协议与领域分包及中心纯数据目录解耦

> **Status**: Draft
>
> **Date**: 2026-12-30
>
> **Scope**: 将当前单体 `aimux-providers`（`3,812 KiB` 生产源码、51 个厂商/协议子目录）拆分为「下沉至 `aimux-provider-utils` 的中心纯数据目录 + 15 个按独立协议与专职领域划分的实现 crate（12 个独立大模型协议包 + 3 个支持逐厂商 AST 级物理裁剪的专职领域包）+ 兼容 Facade 暨动态组装层 `aimux-providers`」；所有同协议托管变体（`azure`、`codex`、`anthropic_aws`、`vertex`、`preset`）均设为宿主包上默认关闭的可选 feature，3 个专职领域包（`aimux-audio` 9 家、`aimux-media` 11 家、`aimux-search` 14 家）同时提供「逐厂商 feature（单选任意 1 家厂商时其余同包厂商在编译期与链接期 100% 物理剔除）」与「8 个精确模态聚合 feature」；保持 `aimux_provider::Provider` 与上游 `ProviderV4` 一致的三个必填方法不变，将 `impl_modality_provider!` 下沉至 `aimux-provider-utils` 并支持分支级 `#[cfg]`；`aimux-providers` 按已启用 feature 重导出厂商子模块并以 `#[doc(hidden)]` 兼容保留存量根路径平铺符号（默认 `full` 下零源码破坏，冻结不再新增根平铺符号）。`aimux-ops`、`aimux-ffi` 及多语言绑定的线协议 JSON Schema、C ABI 导出符号与官方全量预编译产物保持不变。
>
> **Baseline**: `origin/master@d6de5c9f6`（`v0.9.0` 之后）。文中 `文件:行号` 均指该提交。
>
> **Related**: [对齐文档](../docs/aisdk-architecture-alignment.md) §2、[RFC-0036](0036-positioning-and-layered-architecture.md)、[RFC-0043](0043-size-performance-budgets.md) §6.2 / §15.3、[RFC-0044](0044-crate-layering-and-dependency-inversion.md)、[RFC-0045](0045-upstream-test-parity.md)、[RFC-0046](0046-provider-protocol-abstraction.md)、[RFC-0048](0048-recording-schema-3-and-transport-replay.md)、[RFC-0051](0051-call-observation-and-devtools.md)、[#547](https://github.com/arcships/aimux/issues/547)、[#328](https://github.com/arcships/aimux/issues/328)、[#583](https://github.com/arcships/aimux/issues/583)、[#584](https://github.com/arcships/aimux/issues/584)、[#74](https://github.com/arcships/aimux/issues/74)。
>
> **Amends**: 修订 [RFC-0043](0043-size-performance-budgets.md) §6.2 中以 `feature_set=slim-text` 发布双轨预编译产物的设计：官方预编译二进制维持单轨默认全量发布；第一阶段（本 RFC，`Refs #547`）聚焦纯 Rust crate 拓扑与 feature 编译期裁剪，不宣称关闭 `#547` 中下游 `aimux-ops` / `aimux-ffi` / 多语言绑定源码级裁剪诉求（后者作为独立议题由维护者裁定是单列二期源码构建配方还是将 `#547` 范围收敛至 Rust 层）。

---

## 1. 决策摘要

| 编号 | 决定 | 后果 |
|---|---|---|
| P1 | 废除 `slim-text` 双轨官方预编译产物与大模型协议包内部的副模态切分；本 RFC 作为第一阶段聚焦 Rust 层按需裁剪（`Refs #547`） | 不在 `OpenAIProvider` 等大模型协议内部按副模态切碎条件编译，不在 npm / PyPI / Flutter / Maven / GitHub Release 维护 `full` 与 `slim` 两套平行预编译矩阵；下游 `aimux-ops` / `aimux-ffi` 源码级裁剪不在本阶段顺带耦合，留待 `#547` 独立产品范围裁决 |
| P2 | 确立「单厂商零伴随编译」准则：在 `providers/*` 下划分为 15 个实现 crate（12 个独立大模型协议包 + 3 个支持逐厂商 `#[cfg]` 物理删除的专职领域包） | 零共享代码的 `aimux-deepseek`、`aimux-groq`、`aimux-huggingface`、`aimux-open-responses` 独立成包，`aws_polly` 归入 `aimux-audio`；单向复用主协议模型的托管变体（`azure`、`codex`、`anthropic_aws`、`vertex`、`preset`）作为宿主包**默认关闭**的可选 feature；`aimux-audio`（9 家）、`aimux-media`（11 家）、`aimux-search`（14 家）对每个子模块加 `#[cfg(feature = "<vendor>")]`，任选 50 家中的任意 1 家均在 AST 阶段与动态注册表 `match` 中 100% 剔除其余厂商，同时避免 34 个 `4~23 KiB` 微型包 |
| P3 | 保留中心纯数据目录（Central Catalog）并下沉至 `aimux-provider-utils::catalog`，切断对厂商实现代码的反向引用 | 包描述符（`descriptors.rs`）、上游版本锁（`aisdk_pins.rs`）、预设表数据定义（`provider_registry.json`）、别名表（`provider_aliases.json`）、录制脱敏策略（`ExchangePolicy`）以及后续对齐上游 `7.1.x` 的 `model_catalog` 保持集中纯数据维护；各实现 crate 从中心表读取默认 URL、环境变量名与 User-Agent 版本号 |
| P4 | `aimux_provider::Provider` 保持与上游 `ProviderV4` 一致的三个必填方法不变；`impl_modality_provider!` 下沉至 `aimux-provider-utils` 并增加分支级 `#[cfg]` 支持，不引入单模态 `*ModelProvider` 平行 Trait | 保留 `WrappedProvider` / `CustomProvider` / `MediaOverlay` 等装饰器对 `language_model`、`embedding_model`、`image_model` 的编译期漏转发拦截；30+ 个专职厂商继续用声明式宏生成 `Provider` 实现，跨多模态的专职厂商（如 `elevenlabs`、`cartesia`、`fal`、`bytedance`、`minimax`、`prodia`、`replicate`、`voyage`、`parallel_ai`）支持按「单厂商」或「单模态」裁剪，未启用分支自动回退 `NoSuchModel` 或 `None` |
| P5 | 下沉公共协议辅助并闭合跨包 `::internal` 依赖，全仓跨 crate `#[doc(hidden)] pub mod internal` 数量为 0 | 原 `aimux-providers/src/{shared, stream, decision, test_support}`（除 `media_overlay.rs` 外）与 `bedrock` 引用的两处 JSON Schema / 工具规格辅助下沉至 `aimux-provider-utils`；`huggingface` 的 `list_models` 改调公共 `list_data_models` 以切断对 `openai` 的唯一引用；同协议托管变体留在宿主 crate 内以 `pub(crate)` 闭合；`aimux-google` 的 Vertex Claude / MaaS 桥接通过可选 feature 调用目标包公开配置接口 |
| P6 | `aimux-providers` 收敛为兼容 Facade + 动态组装层：提供逐厂商与模态聚合两级 feature，按 feature 重导出厂商子模块，并以 `#[doc(hidden)]` 保留存量根路径平铺重导出（冻结不新增） | 无论直接引子包还是通过 `aimux-providers` 动态 `create_provider`，未勾选的同包兄弟厂商均不进入 `match` 分发表、不逃逸链接器 `--gc-sections` / `-dead_strip`；默认 `full` 下与 `0.9.x` 公开调用代码 **零源码破坏**，同时净化 `docs.rs/aimux-providers` 根页面且避免多厂商宿主双写子包依赖 |
| P7 | 本阶段 `aimux-ops` 与 `aimux-ffi` 保持全量依赖 `aimux-providers` 不变（`Refs #547`） | 多语言绑定官方预编译产物继续走默认全量 `aimux-providers`，Op 表、线协议 JSON Schema 与 C ABI 零变更；纯 Rust 调用方可直接依赖 `aimux-core` + 所需协议 crate（如 `aimux-openai`），完全绕开 `aimux-providers` |
| P8 | 工作区分包与新 `default-features = false` 契约作为 Breaking Change 归属 `0.10.0` | 在 `0.10.0` 一次性发布 15 个新实现 crate 与重构后的 `aimux-providers` feature 矩阵；依赖默认全量 `aimux-providers` 的下游升级零源码改动，原先写 `default-features = false` 以关闭 `realtime` 但保留全部厂商的调用方（如 `dim`）显式改为 `default-features = false, features = ["full"]` 或所需厂商列表 |

---

## 2. 现状与定量依据

### 2.1 `aimux-providers` 生产源码体积分布

按 `origin/master@d6de5c9f6` 统计，`aimux-providers/src/`（排除 `**/tests/**`、`*_tests.rs` 与 `test_support/`）共有生产源码 **`3,812,359 B`（`3,723.0 KiB`）**，全量编译作为单个 `rustc` 编译单元串行展开所有 `serde` 派生宏：

| 分组 | 包含目录 / 文件 | 生产源码大小 | 占比 | 关键特征 |
|---|---|---:|---:|---|
| OpenAI 核心及单向托管变体 | `openai` (`544.3 KiB`), `codex` (`71.7 KiB`), `azure` (`41.9 KiB`) | `657.9 KiB` | `17.7%` | `azure` / `codex` 单向复用 `openai::internal`，`openai` 对它们 0 引用 |
| Google 核心及 Vertex 变体 | `google` (`340.1 KiB`), `vertex` (`179.2 KiB`) | `519.3 KiB` | `13.9%` | `vertex` 单向复用 `google::internal`，且全仓唯一直接调用 `ring` 做 GCP JWT 签名 |
| Anthropic 核心及 AWS 变体 | `anthropic` (`344.6 KiB`), `anthropic_aws` (`23.0 KiB`) | `367.6 KiB` | `9.9%` | `anthropic_aws` 单向包装 `AnthropicMessagesModel` |
| OpenAI-Compatible 及预设构造器 | `openai_compatible` (`173.3 KiB`), `preset/mod.rs` (`32.2 KiB`) | `205.5 KiB` | `5.5%` | `preset` 单向引用 `openai_compatible::internal` |
| 8 个零跨包依赖的独立大模型协议 | `bedrock` (`226.2 KiB`), `xai` (`202.8 KiB`), `open_responses` (`96.2 KiB`), `cohere` (`83.7 KiB`), `mistral` (`81.2 KiB`), `deepseek` (`70.0 KiB`), `huggingface` (`64.0 KiB`), `groq` (`57.5 KiB`) | `881.6 KiB` | `23.7%` | 各自独立的协议与模型实现（`huggingface` 仅 `list_models` 一处可改调公共 `shared::list_data_models`，`bedrock` 仅 2 处纯 JSON Schema 辅助可下沉） |
| 专职图像/视频厂商（11 家） | `minimax` (`73.4 KiB`), `fal` (`50.6 KiB`), `bytedance` (`31.8 KiB`), `replicate` (`22.7 KiB`), `luma` (`20.5 KiB`), `prodia` (`19.7 KiB`), `black_forest_labs` (`17.3 KiB`), `klingai` (`13.8 KiB`), `stability` (`11.3 KiB`), `recraft` (`10.1 KiB`), `runwayml` (`9.6 KiB`) | `280.8 KiB` | `7.5%` | 彼此 0 交叉引用，无核心 LLM 厂商引用它们 |
| 专职语音/转写厂商（9 家，含 `aws_polly`） | `elevenlabs` (`60.5 KiB`), `deepgram` (`38.7 KiB`), `cartesia` (`24.2 KiB`), `aws_polly` (`23.2 KiB`), `assemblyai` (`13.9 KiB`), `revai` (`11.9 KiB`), `hume` (`11.0 KiB`), `gladia` (`10.2 KiB`), `lmnt` (`9.5 KiB`) | `203.1 KiB` | `5.5%` | 彼此 0 交叉引用（`aws_polly` 对 `bedrock` 亦为 0 引用） |
| 搜索/检索/决策专职厂商（14 家） | `jev`/`typesafe` (`34.2 KiB`), `parallel_ai` (`34.0 KiB`), `voyage` (`17.6 KiB`), `google_pse` (`10.6 KiB`), `dataforseo` (`10.2 KiB`), `searxng` (`7.8 KiB`), `jina_ai` (`7.6 KiB`), `linkup` (`7.1 KiB`), `tavily` (`5.0 KiB`), `you_com` (`4.9 KiB`), `tinyfish` (`4.9 KiB`), `firecrawl` (`4.8 KiB`), `exa_ai` (`4.7 KiB`), `serper` (`4.2 KiB`) | `167.6 KiB` | `4.5%` | 彼此 0 交叉引用，单模块中位数仅 `7.4 KiB` |
| 公共协议辅助层 | `decision/` (`90.1 KiB`), `shared/` (`75.3 KiB`), `stream/` (`47.7 KiB`) | `213.1 KiB` | `5.7%` | 生产代码对具体厂商 0 引用 |
| 中心元数据与组装层 | `provider_registry.json` (`56.2 KiB`), `descriptors.rs` (`54.4 KiB`), `config_loader.rs` (`33.9 KiB`), `default_providers.rs` (`31.1 KiB`), `catalogue.rs` (`27.5 KiB`), `lib.rs` (`16.5 KiB`), `offline.rs` (`14.9 KiB`), `provider_aliases.json` | `226.5 KiB` | `6.1%` | 静态描述表 + 动态名称构造分发 |

厂商内部模态占比进一步证明「按模态裁剪」不可行：以 `openai`（`544.3 KiB`）为例，`responses`（`260.9 KiB`）+ `chat`（`87.6 KiB`）+ `tool`（`22.7 KiB`）+ `completion`（`20.6 KiB`）+ 共享配置/能力表合计超过 `430 KiB`，而 `image`（`25.5 KiB`）与 `speech`（`6.5 KiB`）仅占 `5.9%`。编译耗时与 `.text` 体积（[RFC-0043](0043-size-performance-budgets.md) §15.3 实测 `serde` 反序列化展开 `1.73 MB` + `aimux-providers` `1.72 MB` 合计占 `.text` 的 `37.2%`）的根源是**编译了未使用的厂商协议**，而非同一厂商内的副模态。

### 2.2 第三方依赖隔离真值

核查 `Cargo.lock` 可确认，`aimux-providers/Cargo.toml` 声明的外部库均已被底层 `aimux-provider-utils` 或 `aimux-core` 无条件引入：
- `ring 0.17.14`（`aimux-providers` 内仅 `vertex/auth_external.rs` 与 `vertex/auth_google_auth_library.rs` 直接调用）已被 `aimux-provider-utils` 的 `reqwest`（`rustls-tls` → `rustls 0.23.45`，`Cargo.lock:1900-1906`）无条件编译；
- `percent-encoding 2` 已被 `url` 无条件编译；
- `regex 1` 已被 `aimux-core` 的 `jsonschema` 无条件编译；
- 唯一能从依赖树中彻底剥离的第三方协议栈是已有的 `realtime`（`aimux-provider-utils/ws` → `tokio-tungstenite` + `webpki-roots`）。

因此，把 50 个厂商拆成 50 个独立 crates.io 微型包在第三方依赖隔离上**收益为 0**，反而会将 14 个 `4~10 KiB` 的搜索/音频小模块拆成独立 `rustc` 编译单元（重复加载 `.rmeta` 元数据），并在首次发布时触发 crates.io 新建包名限流（突发 5 个后每 10 分钟限建 1 个，50 个新包需 ~7.5 小时）。

### 2.3 跨模块耦合点与「同包死代码删除」真值审计

首先明确 Rust 编译与链接的删除机制：若将多家厂商合在同一个 crate 内且**不加单厂商 `#[cfg(feature = "<vendor>")]`**：
1. **编译期（`rustc` 生成 `.rlib`）0% 删除**：`rlib` 无法预知下游调用点，同包所有 `pub` 模块的 `serde` 派生宏展开、类型检查与非泛型 Trait 方法机器码均会 100% 编译；
2. **链接期（`--gc-sections` / `-dead_strip`）在动态注册表下 0% 删除**：只要调用方走 `aimux-providers::create_provider(name)` / `providers_from_config`，其 `match` 表对所有已编译厂商构造函数持有强符号引用，进而拽入各厂商 `Provider` VTable → `*Model` VTable → `serde` 编解码机器码，链接器无法剔除任何同包未用厂商；
3. **唯有独立 crate 或外部子模块声明上的 `#[cfg(feature = "<vendor>")] pub mod <vendor>;`**，才能让 `rustc` 在 AST 阶段连未启用厂商的 `.rs` 文件都不从磁盘打开，并同步裁掉 `create_provider` 的 `match` 分支，实现编译期与最终二进制的双重 100% 物理删除。

对 `origin/master@d6de5c9f6` 的 `aimux-providers/src/` 做全量 `crate::` 静态扫描，跨目录引用仅剩以下 4 类：

1. **单向复用主协议模型的托管变体（`scripts/check_provider_boundaries.sh:452-460`）**：
   - `azure`、`codex` → `openai::internal`（注：`huggingface/provider.rs:16,202` 虽引用了 `openai::internal::list_models_once`，但实查仅用于 `GET {base_url}/models`，改调 `shared::list_data_models` 后对 `openai` 为 **0 引用**；`open_responses`、`deepseek`、`groq`、`aws_polly` 对其余厂商亦全部为 **0 引用**）
   - `anthropic_aws` → `anthropic::internal`（模型本体即 `AnthropicMessagesModel`）
   - `vertex` → `google::internal`（上游 `@ai-sdk/azure`、`@ai-sdk/anthropic-aws`、`@ai-sdk/google-vertex` 的 `package.json` 同样强依赖各自底层主包）
   - `preset` → `openai_compatible::internal`
2. **跨协议生态引用（仅 2 组、共 6 个文件）**：
   - `bedrock/chat_language_model.rs:1467` 调用 `anthropic::internal::sanitize_json_schema`，`bedrock/prepare_tools.rs:5` 调用 `anthropic::internal::{AnthropicTool, prepare_tools_with_provider}`（纯 JSON Schema 与工具格式转换，不涉及 `AnthropicMessagesModel`）；
   - `vertex/anthropic/anthropic_provider.rs:21` 调用 `anthropic::internal`；`vertex/maas/maas_provider.rs:4`、`vertex/partner_provider.rs:16`、`vertex/xai/xai_provider.rs:4` 调用 `openai_compatible::internal`。
3. **中心表与别名表对厂商实现的反向绑定（2 处）**：
   - `descriptors.rs:10-18` 顶层 `use` 了全部厂商模块，仅为了读取各模块的 `API_KEY_ENV_VAR` 与 `DEFAULT_BASE_URL` 两个字符串常量，以及遍历 `preset::entries()`（`descriptors.rs:1419`）；
   - `catalogue.rs:40-62` 的 `parse_provider_aliases()` 调用 `default_providers::provider_name_exact(&to)` 校验 `provider_aliases.json`，并在失败时直接 `panic!`（`catalogue.rs:72`）——若不将「全量已知包名」与「当前已编译实现」分离，裁剪任意被 alias 指向的厂商都会导致 `get_model_specs()` 在首次调用时崩溃。
4. **公共辅助层内的跨厂商测试（1 个测试文件）**：
   - `shared/`、`decision/`、`test_support/` 对具体厂商均为 **0 引用**；
   - `stream/` 生产代码对具体厂商 **0 引用**，仅测试文件 `stream/chat_tool_calls_tests.rs` 同时驱动 `openai`、`openai_compatible`、`groq`、`mistral` 四家流以验证 tracker 行为（[RFC-0046](0046-provider-protocol-abstraction.md) §5 第 7 条已预留将其外移至集成测试目录）。

### 2.4 方案对比

| 方案 | 新增 crate 数 | 单选任意 1 家厂商能否 100% 剔除其余厂商代码 | 跨包耦合与维护成本 | 结论 |
|---|---:|---|---|---|
| `slim-text` 固定配方（原 `#547`） | 0 | 否（固定捆绑配方） | 需维护双轨预编译制品、双套下载链接与能力矩阵 | **不采纳** |
| 按模态分包（`aimux-lm`、`aimux-image` 等） | 7~9 | 否（`aimux-lm` 仍捆死 70%+ 代码） | 与 Rust 孤儿规则正面冲突（同一 `OpenAIProvider` 无法跨多个 crate 分片实现 `Provider` trait），且专职厂本身跨多模态 | **不采纳** |
| 粗粒度合包且包内无单厂商 `#[cfg]` | 11 | **否**（选 `openai` 被迫多编 `274 KiB`；选 `search` 被迫编齐 11 家搜索且被 `create_provider` 锚死在二进制内） | 编译耗时与链接后体积仍有大量未选厂商残留 | **不采纳** |
| 1:1 拆成 50 个厂商 crate | 50 | 是 | 产生 34 个 `4~23 KiB` 微型包，外部依赖隔离收益为 0，托管变体被迫暴露跨 crate `pub mod internal`，首次 crates.io 发版限流约 7.5 小时 | **不采纳** |
| **中心纯数据表 + 15 个协议/领域 crate（托管变体默认关闭 + 专职包逐厂商 `#[cfg]`）+ 兼容 Facade（本方案）** | **15** | **是（100% AST 级与链接级剔除）** | 零 `4 KiB` 微型包，跨 crate `pub mod internal` 为 **0**，中心表 0 厂商代码依赖，默认 `full` 零源码破坏 | **采纳** |

---

## 3. 目标分层与 15 个实现 Crate 划分

### 3.1 源码依赖与调用拓扑树

```text
① 规范底座 aimux-provider（0 内部依赖）
   └─ Provider / LanguageModel / ImageModel / ... V4 Traits（保持 language/embedding/image_model 三个必填方法与上游 ProviderV4 一致）
      └─ ② 公共工具与中心纯数据层 aimux-provider-utils（仅依赖 aimux-provider；可选 feature: ws, test-support）
            ├─ 现有 HTTP / SSE / SigV4 / parse_provider_options / ws
            ├─ 下沉公共协议辅助：impl_modality_provider!（带分支级 #[cfg]）、shared（除 media_overlay）、stream、decision、JSON Schema 清洗、test_support
            └─ catalog（中心纯数据表，0 厂商实现依赖）：
                 descriptors + aisdk_pins + exchange_policy + provider_registry.json (PresetDescriptor) + provider_aliases.json
                 ├─ ③ 15 个实现 crates（providers/*，从 ②::catalog 读默认 URL/Env/UA 常量）
                 │    ├─ 12 个独立大模型协议包（单包默认仅编译该核心协议本身，托管变体默认关闭）：
                 │    │    ├─ aimux-openai            (openai 544.3K；默认关闭可选 feature: azure +41.9K, codex +71.7K)
                 │    │    ├─ aimux-open-responses    (open_responses 96.2K)
                 │    │    ├─ aimux-huggingface       (huggingface 64.0K)
                 │    │    ├─ aimux-anthropic         (anthropic 344.6K；默认关闭可选 feature: aws +23.0K)
                 │    │    ├─ aimux-google            (google 340.1K，默认无 ring；默认关闭可选 feature: vertex +179.2K, vertex-anthropic, vertex-maas)
                 │    │    ├─ aimux-bedrock           (bedrock 226.2K)
                 │    │    ├─ aimux-openai-compatible (openai_compatible 173.3K；默认关闭可选 feature: preset +32.2K)
                 │    │    ├─ aimux-deepseek          (deepseek 70.0K)
                 │    │    ├─ aimux-groq              (groq 57.5K)
                 │    │    ├─ aimux-xai               (xai 202.8K)
                 │    │    ├─ aimux-cohere            (cohere 83.7K)
                 │    │    └─ aimux-mistral           (mistral 81.2K)
                 │    └─ 3 个支持逐厂商 #[cfg] AST 物理剔除的专职领域包（彼此 0 交叉引用，支持单厂商 feature 与精确模态 feature）：
                 │         ├─ aimux-audio             (9 家音频厂商 203.1K：9 个单厂商开关 + speech / transcription)
                 │         ├─ aimux-media             (11 家视觉厂商 280.8K：11 个单厂商开关 + image / video / transcription)
                 │         └─ aimux-search            (14 家搜索/检索/决策厂商 167.6K：14 个单厂商开关 + search / reranking / embedding / decision)
                 │
                 ├─ ④a 消费路径 A（纯 Rust 按需直连，完全不经过 aimux-providers）
                 │     用户二进制 ──► aimux-core + aimux-openai（或 aimux-audio 仅开 deepgram，零未选厂商参与编译或进入二进制）
                 │
                 └─ ④b 消费路径 B（动态配置宿主、CLI/Web 与 8 语言 FFI 全内置运行时）
                       aimux-ffi ──► aimux-ops ──► aimux-providers（兼容 Facade + 动态组装层：支持逐厂商或按模态勾选，默认 full 零源码破坏）
```

### 3.2 全部 51 个现有模块到 15 个新 Crate 的精确映射

工作区新增 `providers/` 目录（与 `tools/` 对称），每个子目录对应一个独立发布 crate，完整覆盖现有 51 个模块，无一遗漏：

| Crate 名称 | 工作区路径 | 迁入模块（共 51 个） | 默认编译体量 / 全开体量 | 内部依赖与可选 Feature |
|---|---|---|---:|---|
| `aimux-openai` | `providers/openai` | `openai` + 可选 `azure`, `codex` | `544.3 KiB` / `657.9 KiB` | `aimux-provider`, `aimux-provider-utils`；`default = ["realtime"]`，`azure = []`，`codex = []`，`realtime = ["aimux-provider-utils/ws"]` |
| `aimux-open-responses` | `providers/open-responses` | `open_responses` | `96.2 KiB` | `aimux-provider`, `aimux-provider-utils` |
| `aimux-huggingface` | `providers/huggingface` | `huggingface` | `64.0 KiB` | `aimux-provider`, `aimux-provider-utils` |
| `aimux-anthropic` | `providers/anthropic` | `anthropic` + 可选 `anthropic_aws` | `344.6 KiB` / `367.6 KiB` | `aimux-provider`, `aimux-provider-utils`；`default = []`，`aws = []` |
| `aimux-google` | `providers/google` | `google` + 可选 `vertex` | `340.1 KiB` / `519.3 KiB` | `aimux-provider`, `aimux-provider-utils`, `percent-encoding`；`default = ["realtime"]`，`realtime = ["aimux-provider-utils/ws"]`，`vertex = ["dep:ring"]`，`vertex-anthropic = ["vertex", "dep:aimux-anthropic"]`，`vertex-maas = ["vertex", "dep:aimux-openai-compatible"]`（含 `maas` / `partner_provider` / `xai`） |
| `aimux-bedrock` | `providers/bedrock` | `bedrock` | `226.2 KiB` | `aimux-provider`, `aimux-provider-utils`, `percent-encoding` |
| `aimux-openai-compatible` | `providers/openai-compatible` | `openai_compatible` + 可选 `preset`（仅构造器） | `173.3 KiB` / `205.5 KiB` | `aimux-provider`, `aimux-provider-utils`, `percent-encoding`；`default = []`，`preset = []` |
| `aimux-deepseek` | `providers/deepseek` | `deepseek` | `70.0 KiB` | `aimux-provider`, `aimux-provider-utils` |
| `aimux-groq` | `providers/groq` | `groq` | `57.5 KiB` | `aimux-provider`, `aimux-provider-utils` |
| `aimux-xai` | `providers/xai` | `xai` | `202.8 KiB` | `aimux-provider`, `aimux-provider-utils`, `percent-encoding`；`default = ["realtime"]`，`realtime = ["aimux-provider-utils/ws"]` |
| `aimux-cohere` | `providers/cohere` | `cohere` | `83.7 KiB` | `aimux-provider`, `aimux-provider-utils` |
| `aimux-mistral` | `providers/mistral` | `mistral` | `81.2 KiB` | `aimux-provider`, `aimux-provider-utils` |
| `aimux-audio` | `providers/audio` | `elevenlabs`, `deepgram`, `cartesia`, `aws_polly`, `assemblyai`, `revai`, `hume`, `gladia`, `lmnt`（9 家） | 单选 `9.5~60.5 KiB` / 全开 `203.1 KiB` | `aimux-provider`, `aimux-provider-utils`；`default = ["speech", "transcription", "realtime"]`；提供 9 个单厂商开关（`aws-polly`, `elevenlabs`, `deepgram`, `cartesia`, `assemblyai`, `revai`, `hume`, `gladia`, `lmnt`，双模态厂细分 `<vendor>-speech` / `<vendor>-transcription`）+ 模态组 `speech` / `transcription` + `realtime` |
| `aimux-media` | `providers/media` | `minimax`, `fal`, `bytedance`, `replicate`, `luma`, `prodia`, `black_forest_labs`, `klingai`, `stability`, `recraft`, `runwayml`（11 家） | 单选 `9.6~73.4 KiB` / 全开 `280.8 KiB` | `aimux-provider`, `aimux-provider-utils`, `percent-encoding`；`default = ["image", "video", "transcription"]`；提供 11 个单厂商开关（跨模态厂细分 `<vendor>-image` / `<vendor>-video` 及 `fal-transcription`）+ 模态组 `image` / `video` / `transcription` |
| `aimux-search` | `providers/search` | `jev`（及 `typesafe` 别名）, `parallel_ai`, `voyage`, `jina_ai`, `google_pse`, `dataforseo`, `searxng`, `linkup`, `tavily`, `you_com`, `tinyfish`, `firecrawl`, `exa_ai`, `serper`（14 家） | 单选 `4.2~34.2 KiB` / 全开 `167.6 KiB` | `aimux-provider`, `aimux-provider-utils`；`default = ["search", "reranking", "embedding", "decision"]`；提供 14 个单厂商开关（含 `voyage-embedding` / `voyage-reranking`、`parallel-ai-search` / `parallel-ai-decision`）+ 模态组 `search` / `reranking` / `embedding` / `decision` |

三个关键边界设计：
1. **零共享代码的独立协议包一律独立成 crate**：`deepseek`（`70.0 KiB`）、`groq`（`57.5 KiB`）、`huggingface`（`64.0 KiB`）、`open_responses`（`96.2 KiB`）与各自邻近协议包零内部模型共享，拆为独立 crate 后既与 `@ai-sdk/deepseek`、`@ai-sdk/groq`、`@ai-sdk/huggingface` 一一对齐，又保证依赖 `aimux-openai` 或 `aimux-openai-compatible` 时绝不顺带编译任何兄弟协议；`aws_polly`（`23.2 KiB`）对 `bedrock` 零引用，归回 `aimux-audio`。
2. **单向托管变体（`azure`、`codex`、`anthropic_aws`、`vertex`、`preset`）留在宿主包内但默认关闭**：这 5 个模块在底层直接构造或复用宿主包模型（即使拆成独立 crate 也必须强依赖宿主包，省不掉宿主协议编译），留在宿主包内作为**默认关闭的 optional feature**，既保证只用 `openai` / `google` / `anthropic` / `openai_compatible` 的调用方 0 字节编译变体代码（`aimux-google` 默认甚至无需直接依赖 `ring`），又让宿主内部共享类型全部以 `pub(crate)` 封闭，跨 crate `pub mod internal` 保持为 **0**。
3. **3 个专职领域包用正交的「单厂商 feature × 模态分组 feature」替代 34 个微型包**：34 家专职厂商彼此 0 交叉引用，`lib.rs` 中每个子模块挂在 `#[cfg(feature = "<vendor>")]`（或跨模态厂的 `#[cfg(any(feature = "fal-image", feature = "fal-video", feature = "fal-transcription"))]`）下。调用方开启 `default-features = false, features = ["tavily"]` 时，`rustc` 连其余 13 个目录的文件都不会从磁盘打开，达到与独立微型包完全一致的 100% 代码删除效果。

---

## 4. 第一刀：中心纯数据表（`aimux_provider_utils::catalog`）与实现解耦

### 4.1 保持中心表作为单一真值（不打散为各厂商虚函数）

在 `#587` 收口后的 `descriptors.rs` 以及上游 AI SDK `7.1.x` 新增的 `<provider>-model-catalog.ts` + `@ai-sdk/provider-utils` `getModelCapabilities` 中，包元数据与模型能力均已收敛为集中声明的纯数据表。若改由每个厂商 crate 各自实现 `fn descriptor()` 虚函数，不仅会使 50 家厂商的配置字段规则散落漂移，还会导致未编译某厂商 crate 时丢失其脱敏规则与别名校验信息。

本方案将全部**零行为、零具体厂商结构体引用**的静态元数据统一下沉至 `aimux-provider-utils::catalog`：

1. **包级静态规格表（原 `aimux-providers/src/descriptors.rs`）**：
   - 将 `API_KEY_ENV_VAR` 与 `DEFAULT_BASE_URL` 字符串字面量直接定义在中心表（如 `catalog::native_spec("openai")`），删除原 `descriptors.rs:10-18` 对 47 个具体厂商模块的 `use`；
   - 各厂商实现 crate（如 `aimux-openai`）反过来引用 `aimux_provider_utils::catalog` 中的常量，彻底消除双份字符串定义。
2. **上游版本锁表（原 `aimux-providers/src/shared/aisdk_pins.rs`）**：
   - `Package { name, version, provider_utils }` 纯常量表迁入 `catalog::pins`，供各实现 crate 构造 `UserAgentFetch` 使用。
3. **预设纯数据表与别名表（`provider_registry.json` + `provider_aliases.json`）**：
   - 原 `aimux-providers/build.rs` 的编译期 JSON 压缩逻辑及 `PresetDescriptor`、`AuthMode`、`MediaOverlayKind`、`ParamSpec`、`DeriveSpec` 纯数据结构迁入 `aimux-provider-utils::catalog::preset`；
   - 原 `PresetDescriptor::convert_usage` 函数指针（引用 `openai_compatible::internal::usage_from_raw`）改为纯数据枚举 `Option<PresetUsageProfile>`（`Alibaba | MoonshotAi`），并将 `parse_registry`（`preset/mod.rs:250-252`）中的 3 条 ASCII 标识符/占位符校验由 `regex::Regex` 改为无依赖 ASCII 字节扫描（与 `config_loader.rs` 的 `is_valid_env_name` 一致），使 `aimux-provider-utils` 保持对 `openai_compatible` 与 `regex` 的零依赖；
   - `preset::create()`（将 `PresetDescriptor` 组装为 `OpenAICompatibleProvider` 并挂载 `PresetUsageProfile` 转换函数的 ~120 行构造器）迁入 `aimux-openai-compatible::preset`。
4. **录制与回放脱敏策略表（原 `aimux-providers/src/offline.rs` 的 `exchange_policy`）**：
   - `ExchangePolicy` 纯静态映射表迁入 `catalog::exchange_policy(provider_name)`。即使在裁剪掉 `aimux-audio` 或 `aimux-google` 的精简构建中回放或脱敏历史 cassette，`xi-api-key`、`x-goog-api-key` 等敏感头依然按全量中心表精确脱敏。
5. **模型能力中心表预留位**：
   - 为 `#584` 规划的上游 `get_model_capabilities` 与各厂商 `model_catalog` 提供统一的纯数据承载层。

### 4.2 已知包名与已编译实现的单一可用性谓词（Known vs. Available）

中心表常驻后，`aimux-providers` 严格执行「全量静态已知（Known） vs. 单一叶子析取可用（Available）」契约：

- **全量静态已知与脱敏策略（与 feature 编译开关完全无关）**：
  - `is_known_provider(name)`、`exchange_policy(provider_name)`（敏感头/查询参数录制回放脱敏规则）以及 `catalogue::normalize_provider_name` 对 `provider_aliases.json` 的静态完整性校验一律读取 `aimux-provider-utils::catalog` 全量表，**在任何 feature 裁剪组合下脱敏不降级、别名初始化永不 `panic!`**；解析社区目录时，已知但当前未编译启用的厂商归入 `Catalogue.unmapped`。
- **单一「启用叶子析取（OR-of-enabled-leaves）」可用性谓词**：
  - Cargo 的聚合 feature（如 `full -> speech + transcription -> elevenlabs-speech + elevenlabs-transcription`）不会反向激活同厂商复合别名 `elevenlabs`。因此，所有跨模态专职厂商（`elevenlabs`、`cartesia`、`fal`、`minimax`、`bytedance`、`replicate`、`prodia`、`voyage`、`parallel_ai`）在 `aimux-providers` 内的可用性统一定义为**其任一模态叶子 feature 已启用**（如 `any(feature = "elevenlabs-speech", feature = "elevenlabs-transcription")`）；`vertex` 桥接模型与 `bytedance` / `minimax` `MediaOverlay` 同样按实际启用的叶子 feature 精确投影模态能力（`package_descriptor(id)` 中的 `modalities` 仅列出当前已编译的模态）。
  - 单数与列表查询、动态构造、配置加载、离线装配与模块重导出共享**同一套可用性表**：`package_descriptor(id)`、`package_descriptors()`、`package_ids()`、`provider_names()`、`offline_provider_name(name)`、`offline_provider_names()`、`is_offline_provider_supported(name)`、`create_provider(name, ...)`、`provider_from_config(...)`、`create_offline_provider(name, ...)` 及 `pub use` 厂商模块重导出对同一输入必然给出一致结论。
  - 当构造未编译厂商（或调用跨模态厂商未启用的模态）时：若 `catalog::lookup_package_feature(name)` 命中已知包，返回指明具体 Cargo feature 的 `AiMuxError::UnsupportedFunctionality`；若中心表亦不存在该名称，返回 `AiMuxError::NoSuchProvider`。

---

## 5. 第二刀：底座正交化与公共协议件下沉（拆包前置清场）

第二刀不新建任何 crate，先在原位剪断所有跨生态耦合边：

### 5.1 保持 `Provider` 三个必填方法不变，下沉并扩展分支级 `#[cfg]` 的 `impl_modality_provider!`

1. **为什么不在 `aimux_provider::Provider` 上给三个必填方法加默认 `NoSuchModel` 实现（对 `#74` 的结论）**：
   - 上游 `@ai-sdk/provider@4.0.40` 的 `ProviderV4` 中 `languageModel`、`embeddingModel`、`imageModel` 为无 `?` 的必填方法，其余模态方法为可选属性；
   - 若给这三个方法也补上默认体，`Provider` 的全部 12 个方法均带默认实现，编写转发装饰器（如 `aimux-core` 的 `WrappedProvider`、`CustomProvider` 及 `aimux-providers` 的 `MediaOverlay`）时一旦漏写转发方法甚至写出空块 `impl Provider for Foo {}`，编译器将无法拦截，退化为运行时静默 `NoSuchModel`；
   - 同时，`aimux-core` 所有操作函数（`generate_text`、`generate_speech`、`generate_image`、`search` 等）入参均为具体的 `*Model` Trait（如 `&dyn SpeechModel`），且各厂商结构体自身的固有构造函数（如 `ElevenLabsProvider::speech`、`SerperProvider::search_model`）原本就只暴露该厂商支持的模态；因此也不在 `aimux-provider` 中引入上游不存在的 `SpeechModelProvider` / `ImageModelProvider` 等平行单模态 Provider Trait。
2. **下沉 `impl_modality_provider!` 至 `aimux-provider-utils` 并支持分支级 `#[cfg(...)]`**：
   - 将原 `aimux-providers/src/lib.rs:11-157` 中的 `impl_modality_provider!`、`impl_single_modality_provider!` 与 `unsupported_required_model!` 下沉至 `aimux-provider-utils`；
   - 扩展宏语法以支持在每个模态分支前标注 `#[cfg(...)]`，从而让 3 个专职领域包中的跨模态厂商（`elevenlabs`、`cartesia`、`fal`、`bytedance`、`minimax`、`prodia`、`replicate`、`voyage`、`parallel_ai`）精确到单个具体模态做编译裁剪：
     - 对于**可选模态分支**（`speech_model`、`transcription_model`、`video_model`、`reranking_model`、`search_model`、`decision_model`）：宏在生成的方法上直接附着 `#[cfg($pred)]`；当该模态 feature 关闭时方法不生成，自动落回 `Provider` Trait 的默认 `None`；
     - 对于**必填模态分支**（如 `fal` 的 `image_model`、`voyage` 的 `embedding_model`）：若分支带有 `#[cfg($pred)]`，宏同时生成 `#[cfg($pred)]` 真实构造分支与互补的 `#[cfg(not($pred))]` `NoSuchModel` 桩分支，保证关闭 `image`（仅开 `fal` 的 `transcription` 或 `video`）或关闭 `embedding`（仅开 `voyage` 的 `reranking`）时 `impl Provider` 依然完整满足静态契约：

```rust
aimux_provider_utils::impl_modality_provider!(FalProvider {
    #[cfg(feature = "fal-image")]
    image_model: |p, id| p.image(id),
    #[cfg(feature = "fal-transcription")]
    transcription_model: |p, id| p.transcription(id),
    #[cfg(feature = "fal-video")]
    video_model: |p, id| p.video(id),
});
```

### 5.2 公共协议辅助下沉至 `aimux-provider-utils`

将原 `aimux-providers/src/` 中对具体厂商零依赖的公共基础设施迁入 `aimux-provider-utils`（不属于 `@ai-sdk/provider-utils` 上游公开平面的模块挂在 `#[doc(hidden)] pub mod provider_support` 下，供工作区内 15 个实现 crate 复用）：

1. **`shared/`（除 `media_overlay.rs` 外）**：`define_vendor_provider!` 宏（改用 `$crate::provider_support::shared`）、`EndpointConfig`、`BaseUrl`、`HttpEndpoint`、`ResolveEndpoint`、`VendorFactoryConfig`、`poll_until`、`retry_download`、`size_to_aspect_ratio`、`audio_input_to_bytes`、`video_file_to_url_or_base64`、`namespaced_options`、`list_data_models`（`huggingface` 的 `ProviderDiscovery::list_models` 改为复用底层单次 HTTP `/models` 请求辅助并保持其原有 `limits: None` 与错误映射语义，解除对 `openai::internal::list_models_once` 的依赖）、错误体解析与结果构造辅助、`package_fetch`。
2. **`stream/`**：`ChatToolCalls`、`ToolCallArguments`、strict stream 终态守卫；其中跨 4 家厂商做端到端验证的测试文件 `stream/chat_tool_calls_tests.rs` 通过公开流入口移至 `aimux-providers/tests/chat_tool_calls_test.rs`。
3. **`decision/`**：通用 SystemOne 与 `/v1/decisions` 协议引擎、打分器、`DecisionEndpoint` 与 `DecisionProbabilitySource`（`jev` 专有的 TypeSafe 响应转换留在 `aimux-search::jev` 内）。
4. **`test_support/`**：`MockFetch`、`Canned`、`RouteFetch` 与 cassette 回放夹具辅助迁入 `aimux-provider-utils`（受可选 feature `test-support = ["dep:wiremock"]` 门控，`aimux-providers` 保留同名 `test-support` 转发重导出以兼容 `aimux-ops` 测试），供 15 个实现 crate 的 `[dev-dependencies]` 统一复用；工作区根目录 `fixtures/` 保持单一共享位置不变。

### 5.3 消除跨生态 `::internal` 后门

1. **`bedrock → anthropic` 清零**：将 `bedrock/chat_language_model.rs:1467` 调用的 JSON Schema 清洗函数 `sanitize_json_schema` 与 `bedrock/prepare_tools.rs:5` 实际消费的 provider tool 转换/校验及 tool choice 纯函数提取到 `aimux-provider-utils::provider_support`（Anthropic 专有的缓存断点校验留在 `aimux-anthropic`），`aimux-bedrock` 对 `aimux-anthropic` 零依赖。
2. **`vertex → {anthropic, openai_compatible}` 走公开配置接口**：`aimux-anthropic` 公开完整的协议配置组装入口（`AnthropicConfig`、`AnthropicEndpoint`、`AnthropicBodyRewrite`、`AnthropicRequestUrl` 及 `AnthropicMessagesModel::with_config`），`aimux-openai-compatible` 公开包含动态请求头装配的兼容层配置构造器与 `CompatibleBodyRewrite`。`aimux-google` 在开启 `vertex-anthropic` 或 `vertex-maas` 时通过正式公开 API 组装模型，**全仓不再需要任何跨 crate 的 `#[doc(hidden)] pub mod internal`**。
3. **`MediaOverlay` 与 `bytedance` / `minimax` 三态构造留在 `aimux-providers` 组装层**：`shared/media_overlay.rs` 留在顶层 `aimux-providers` 内，统一 `create_provider`、`config_loader`、`offline` 与 `package_descriptor` 对 `"bytedance"` / `"minimax"` 的三种裁剪组合行为：(a) 仅启用原生媒体 feature（如 `minimax` 或 `bytedance`，未启用 `preset`）时直接构造对应原生媒体 provider；(b) 仅启用 `preset` 时返回兼容协议 provider；(c) `preset` 与原生媒体某模态（`*-image` / `*-video`）同时启用时，`MediaOverlay` 仅拦截已编译模态及原生模型 ID（保留 `#544` 回退语义），未编译的另一模态继续回退到底层兼容 provider。由此 `aimux-media` 对 `aimux-openai-compatible` 保持 0 依赖。

---

## 6. 第三刀：15 个实现 Crate 的公开表面、`aimux-providers` 兼容 Facade 与测试归属

### 6.1 各实现 Crate 的模块导出规范

每个新 crate 以清晰的子模块导出所含厂商，并在包根重导出主协议工厂，对齐上游 `@ai-sdk/<package>` 导入体验：

- **含可选托管变体的主协议包**（`aimux-openai`、`aimux-anthropic`、`aimux-google`、`aimux-openai-compatible`）：
  - 主协议常驻并在包根便捷重导出（如 `aimux_openai::{OpenAIProvider, OpenAIProviderSettings, create_openai, openai, ...}` 以及 `pub mod openai;`）；
  - 托管变体子模块严格挂在默认关闭的 feature 下（如 `#[cfg(feature = "azure")] pub mod azure;`、`#[cfg(feature = "codex")] pub mod codex;`、`#[cfg(feature = "aws")] pub mod anthropic_aws;`、`#[cfg(feature = "vertex")] pub mod vertex;`、`#[cfg(feature = "preset")] pub mod preset;`）。
- **单成员独立协议包**（`aimux-open-responses`、`aimux-huggingface`、`aimux-bedrock`、`aimux-deepseek`、`aimux-groq`、`aimux-xai`、`aimux-cohere`、`aimux-mistral`）：包根直接导出该厂商的 `XxxProvider`、`XxxProviderSettings`、`create_xxx`、`xxx()` 及公开模型/选项类型。
- **三个支持逐厂商 AST 剔除的专职领域包**（`aimux-audio`、`aimux-media`、`aimux-search`）：
  - 每个厂商子模块均由其专属 feature 门控（单模态厂商如 `#[cfg(feature = "tavily")] pub mod tavily;`，跨模态厂商如 `#[cfg(any(feature = "fal-image", feature = "fal-video", feature = "fal-transcription"))] pub mod fal;`，其中 `fal = ["fal-image", "fal-video", "fal-transcription"]`）；
  - 既支持**按单家厂商裁剪**（如 `aimux-audio = { default-features = false, features = ["deepgram"] }`），也支持**按模态批量裁剪**（如 `aimux-audio = { default-features = false, features = ["speech"] }`），不在包根平铺混放十余家厂商的符号。

### 6.2 `aimux-providers` 兼容 Facade 的 `Cargo.toml` 与公开 API

`aimux-providers` 承担动态组装与兼容 Facade 双重职责，分三层组织公开导出：

1. **常驻核心组装 API（无 feature 门控）**：`create_provider`、`default_providers`、`provider_names`、`provider_api_key_env`、`provider_default_base_url`、`provider_reads_ambient_credentials`、`package_descriptor`、`package_descriptors`、`package_ids`、`PresetSettings`、`PresetDescriptor`、`PresetEntry`、`AuthMode`、`MediaOverlayKind`、`ProviderConfigDocument`、`ProviderEntrySpec`、`ProviderConfigSettings`、`CodexModeSpec`、`EnvLookupPolicy`、`provider_from_config*`、`providers_from_config*`、`OFFLINE_API_KEY`、`create_offline_provider`、`exchange_policy`、`is_known_provider`、`is_offline_provider_supported`、`offline_provider_name`、`offline_provider_names`、`catalogue`、`Catalogue`、`get_model_specs`、`DecisionProbabilitySource`。
2. **按「启用叶子析取（OR-of-enabled-leaves）」统一门控的厂商子模块重导出与动态分发表**：单叶厂商绑定 `#[cfg(feature = "<vendor>")]`（如 `openai`、`azure`、`tavily`），跨模态专职厂商绑定其模态叶子的 `any(...)`（如 `#[cfg(any(feature = "elevenlabs-speech", feature = "elevenlabs-transcription"))] pub use aimux_audio::elevenlabs;`），确保无论是勾选 `features = ["full"]`、`features = ["speech"]`、`features = ["elevenlabs-speech"]` 还是 `features = ["elevenlabs"]`，子模块重导出、`packages.rs` 单数/列表描述符投影与 `default_providers.rs` / `config_loader.rs` / `offline.rs` 分发均完全一致，同时未启用任何叶子的兄弟厂商不进入 `match` 表或最终二进制。
3. **`#[doc(hidden)]` 存量根路径平铺重导出（兼容冻结，不新增）**：`0.9.x` 已存在于 `aimux_providers::*` 根路径的厂商类型与构造函数（及 `impl_modality_provider!` 宏别名）全部按对应单厂商 feature 套上 `#[cfg(...)]` 与 `#[doc(hidden)]` 原样重导出。默认 `full` 构建下对现有仓内 50+ 个集成测试、`aimux-ops` 的 `source_symbols`、文档示例与下游调用方保持 **100% 零源码破坏**，同时使 `docs.rs/aimux-providers` 根页面只展示核心组装 API 与厂商子模块；自 `0.10.0` 起新增厂商仅导出子模块，不再向根路径追加平铺符号。

`aimux-providers/Cargo.toml` 中所有含默认特性的可选子包均显式声明 `default-features = false`，顶层 `[features]` 同时支持「逐厂商单选（全部 50 家 + `preset`）」与「按模态/领域分组勾选」：

```toml
[dependencies]
aimux-provider = { workspace = true }
aimux-provider-utils = { workspace = true }
aimux-openai = { workspace = true, optional = true, default-features = false }
aimux-open-responses = { workspace = true, optional = true }
aimux-huggingface = { workspace = true, optional = true }
aimux-anthropic = { workspace = true, optional = true, default-features = false }
aimux-google = { workspace = true, optional = true, default-features = false }
aimux-bedrock = { workspace = true, optional = true }
aimux-openai-compatible = { workspace = true, optional = true, default-features = false }
aimux-deepseek = { workspace = true, optional = true }
aimux-groq = { workspace = true, optional = true }
aimux-xai = { workspace = true, optional = true, default-features = false }
aimux-cohere = { workspace = true, optional = true }
aimux-mistral = { workspace = true, optional = true }
aimux-audio = { workspace = true, optional = true, default-features = false }
aimux-media = { workspace = true, optional = true, default-features = false }
aimux-search = { workspace = true, optional = true, default-features = false }

[features]
default = ["full", "realtime"]

full = [
    # 12 个独立大模型协议 + 5 个托管变体/预设及桥接
    "openai", "azure", "codex", "open-responses", "huggingface",
    "anthropic", "anthropic-aws",
    "google", "vertex", "vertex-anthropic", "vertex-maas",
    "bedrock",
    "openai-compatible", "preset", "deepseek", "groq",
    "xai", "cohere", "mistral",
    # 3 个专职领域包的全部模态与厂商
    "speech", "transcription", "image", "video",
    "search", "reranking", "embedding", "decision",
]

# 12 个独立大模型协议与 5 个可选托管变体/预设（托管变体仅拉取宿主依赖包，不隐式激活宿主厂商在 Facade 的动态注册）
openai = ["dep:aimux-openai"]
azure = ["aimux-openai/azure"]
codex = ["aimux-openai/codex"]
open-responses = ["dep:aimux-open-responses"]
huggingface = ["dep:aimux-huggingface"]
anthropic = ["dep:aimux-anthropic"]
anthropic-aws = ["aimux-anthropic/aws"]
google = ["dep:aimux-google"]
vertex = ["aimux-google/vertex"]
vertex-anthropic = ["vertex", "aimux-google/vertex-anthropic"]
vertex-maas = ["vertex", "aimux-google/vertex-maas"]
bedrock = ["dep:aimux-bedrock"]
openai-compatible = ["dep:aimux-openai-compatible"]
preset = ["aimux-openai-compatible/preset"]
deepseek = ["dep:aimux-deepseek"]
groq = ["dep:aimux-groq"]
xai = ["dep:aimux-xai"]
cohere = ["dep:aimux-cohere"]
mistral = ["dep:aimux-mistral"]

# 34 家专职厂商本地叶子与厂商开关（跨模态厂拆出模态叶子，确保模态组与单厂商组激活同一套本地 cfg）
aws-polly = ["aimux-audio/aws-polly"]
elevenlabs-speech = ["aimux-audio/elevenlabs-speech"]
elevenlabs-transcription = ["aimux-audio/elevenlabs-transcription"]
elevenlabs = ["elevenlabs-speech", "elevenlabs-transcription"]
deepgram = ["aimux-audio/deepgram"]
cartesia-speech = ["aimux-audio/cartesia-speech"]
cartesia-transcription = ["aimux-audio/cartesia-transcription"]
cartesia = ["cartesia-speech", "cartesia-transcription"]
assemblyai = ["aimux-audio/assemblyai"]
revai = ["aimux-audio/revai"]
hume = ["aimux-audio/hume"]
gladia = ["aimux-audio/gladia"]
lmnt = ["aimux-audio/lmnt"]

minimax-image = ["aimux-media/minimax-image"]
minimax-video = ["aimux-media/minimax-video"]
minimax = ["minimax-image", "minimax-video"]
fal-image = ["aimux-media/fal-image"]
fal-video = ["aimux-media/fal-video"]
fal-transcription = ["aimux-media/fal-transcription"]
fal = ["fal-image", "fal-video", "fal-transcription"]
bytedance-image = ["aimux-media/bytedance-image"]
bytedance-video = ["aimux-media/bytedance-video"]
bytedance = ["bytedance-image", "bytedance-video"]
replicate-image = ["aimux-media/replicate-image"]
replicate-video = ["aimux-media/replicate-video"]
replicate = ["replicate-image", "replicate-video"]
luma = ["aimux-media/luma"]
prodia-image = ["aimux-media/prodia-image"]
prodia-video = ["aimux-media/prodia-video"]
prodia = ["prodia-image", "prodia-video"]
black-forest-labs = ["aimux-media/black-forest-labs"]
klingai = ["aimux-media/klingai"]
stability = ["aimux-media/stability"]
recraft = ["aimux-media/recraft"]
runwayml = ["aimux-media/runwayml"]

typesafe = ["aimux-search/typesafe"]
jev = ["typesafe"]
parallel-ai-search = ["aimux-search/parallel-ai-search"]
parallel-ai-decision = ["aimux-search/parallel-ai-decision"]
parallel-ai = ["parallel-ai-search", "parallel-ai-decision"]
voyage-embedding = ["aimux-search/voyage-embedding"]
voyage-reranking = ["aimux-search/voyage-reranking"]
voyage = ["voyage-embedding", "voyage-reranking"]
jina-ai = ["aimux-search/jina-ai"]
google-pse = ["aimux-search/google-pse"]
dataforseo = ["aimux-search/dataforseo"]
searxng = ["aimux-search/searxng"]
linkup = ["aimux-search/linkup"]
tavily = ["aimux-search/tavily"]
you-com = ["aimux-search/you-com"]
tinyfish = ["aimux-search/tinyfish"]
firecrawl = ["aimux-search/firecrawl"]
exa-ai = ["aimux-search/exa-ai"]
serper = ["aimux-search/serper"]

# 专职领域精确模态聚合开关（展开为 Facade 自身的本地叶子 feature，保证 full 下 34 家本地 cfg 全激活）
speech = ["aws-polly", "hume", "lmnt", "elevenlabs-speech", "cartesia-speech"]
transcription = ["deepgram", "assemblyai", "revai", "gladia", "elevenlabs-transcription", "cartesia-transcription", "fal-transcription"]
image = ["black-forest-labs", "luma", "stability", "recraft", "minimax-image", "fal-image", "bytedance-image", "replicate-image", "prodia-image"]
video = ["klingai", "runwayml", "minimax-video", "fal-video", "bytedance-video", "replicate-video", "prodia-video"]
search = ["google-pse", "dataforseo", "searxng", "linkup", "tavily", "you-com", "tinyfish", "firecrawl", "exa-ai", "serper", "parallel-ai-search"]
reranking = ["jina-ai", "voyage-reranking"]
embedding = ["voyage-embedding"]
decision = ["typesafe", "parallel-ai-decision"]

# 领域便捷分组与测试支持转发
audio = ["speech", "transcription"]
media = ["image", "video"]
test-support = [
    "aimux-provider-utils/test-support",
    "aimux-openai?/test-support",
    "aimux-openai-compatible?/test-support",
    "aimux-groq?/test-support",
    "aimux-mistral?/test-support",
]

# 横向 WebSocket 能力（Cargo 弱依赖特性转发，绝不反向激活未勾选的包）
realtime = [
    "aimux-provider-utils/ws",
    "aimux-openai?/realtime",
    "aimux-google?/realtime",
    "aimux-xai?/realtime",
    "aimux-audio?/realtime",
]
```

### 6.3 集成测试与打包排除规则

1. **单元测试（`src/<vendor>/tests/`）**：随各自 `<vendor>` 目录直接迁入对应的 `providers/<crate>/src/<vendor>/tests/`，总用例数不变。
2. **集成测试（现 `aimux-providers/tests/*.rs` 共 75 个文件）**：
   - 单厂商测试文件（如 `codex_test.rs`、`codex_image_test.rs` → `providers/openai/tests/` 并标注 `required-features = ["codex"]`；`open_responses_test.rs` → `providers/open-responses/tests/`；`aws_polly_test.rs`、`elevenlabs_*_test.rs`、`deepgram_transcription_test.rs` → `providers/audio/tests/`；`fal_*_test.rs`、`luma_image_test.rs` → `providers/media/tests/`；`tavily_test.rs`、`parallel_ai_test.rs`、`voyage_*_test.rs`、`jev_test.rs` → `providers/search/tests/`）随厂商迁入对应实现 crate；
   - 跨厂商矩阵与动态组装测试（`cassette_exhaustive_test.rs`、`cassette_full_test.rs`、`cassette_multimodal_test.rs`、`conformance_test.rs`、`presets_test.rs`、`preset_structured_outputs_test.rs`、`provider_config_test.rs`、`offline_assembly_test.rs`、`list_models_test.rs`、`package_user_agent_test.rs`、`bytedance_media_test.rs`、`minimax_media_test.rs`、`chat_tool_calls_test.rs` 等）保留在 `aimux-providers/tests/`。
3. **`.crate` 打包体积门禁**：全部 15 个新增 `providers/*/Cargo.toml` 统一设置 `exclude = ["tests/**", "src/**/tests/**", "src/**/tests.rs", "src/**/*_tests.rs"]`，受 `quality/size-budgets.json` 既有 `"globs": ["aimux-*.crate"]`（`packed <= 9.5 MB`、`unpacked <= 20.0 MB`）自动约束。
4. **仓内工具与宿主零破坏兼容**：因 `aimux-providers` 在默认 `full` 下完整保留子模块重导出与 `#[doc(hidden)]` 存量根路径重导出，`tools/aimux-replay`、`aimux-ops`、`aimux-ffi` 以及保留在 `aimux-providers/tests/` 下的跨厂商测试无需修改既有 `use aimux_providers::...` 导入路径。

---

## 7. 实施切分、门禁同步与升级指南

### 7.1 分步实施顺序（每步独立编译与 CI 全绿）

| 步骤 | 范围 | 性质 |
|---|---|---|
| **S1：底座清场与中心表下沉** | 完成 §4 与 §5：`impl_modality_provider!` 下沉 `aimux-provider-utils` 并扩展分支级 `#[cfg]`；`catalog` 中心纯数据表、`shared`（除 `media_overlay`）、`stream`、`decision`、`test_support` 与 `bedrock` schema 辅助下沉至 `aimux-provider-utils`；`huggingface` `list_models` 改调 `shared::list_data_models`；`chat_tool_calls_tests.rs` 移入 `aimux-providers/tests/` | 内部重构，零新 crate，对外 API 不变 |
| **S2：拆出 11 个零入边独立协议与专职领域 crate** | 新建 8 个独立单厂商协议包（`aimux-bedrock`、`aimux-deepseek`、`aimux-groq`、`aimux-open-responses`、`aimux-huggingface`、`aimux-xai`、`aimux-cohere`、`aimux-mistral`）+ 3 个支持逐厂商与精确模态 feature 的专职领域包（`aimux-audio`、`aimux-media`、`aimux-search`），`aimux-providers` 改由 optional 依赖接入并重导出 | 新增 workspace 成员，默认 `full` 下对外 API 不变 |
| **S3：拆出 4 个含可选托管变体的核心协议 crate 并收敛 `aimux-providers` Facade** | 新建 `aimux-anthropic`（`[aws]`）、`aimux-openai-compatible`（`[preset]`）、`aimux-openai`（`[azure, codex]`）、`aimux-google`（`[vertex, vertex-anthropic, vertex-maas]`）；完成 `aimux-providers` 逐厂商 + 模态 feature 矩阵、子模块重导出、`#[doc(hidden)]` 存量根平铺重导出与 `catalogue` 未编译包分流测试 | 工作区拓扑切换（归属 `0.10.0`，默认 `full` 保持源码兼容） |
| **S4：CI 门禁、发布拓扑与文档同步** | 更新 `check_crate_deps.py`、`check_layout.py`、`check_provider_boundaries.sh`、`ci.yml` 单厂商零残留裁剪构建矩阵、`release.yml` 分层发版脚本、README / `adding-a-provider.md` / `CHANGELOG.md` | 门禁与文档收口 |

### 7.2 门禁脚本与 `release.yml` 发布拓扑同步

1. **`scripts/check_crate_deps.py`**：
   - 规则扩展覆盖全部 15 个 `providers/*` crate：它们的内部依赖（含 `normal` / `dev` / `build`）严格限制在 `{aimux-provider, aimux-provider-utils}`，唯一白名单为 `aimux-google` 的可选依赖 `{aimux-anthropic, aimux-openai-compatible}`；
   - 严禁任何 `providers/*` crate 依赖 `aimux-core`、`aimux-devtools`、`aimux-providers`、`aimux-ops` 或 `tracing-subscriber`；
   - L1 禁止跨层 `pub use aimux_provider*` 重导出规则同样覆盖全部 15 个 `providers/*` crate。
2. **`scripts/check_layout.py`、`scripts/aisdk-tests/check.mjs`、`scripts/check_provider_boundaries.sh` 及注册表脚本**：
   - 建立单一共享的厂商目录定位规则（`providers/<crate>/src/<vendor>`），在 S1–S3 每次文件迁移的同一提交内同步更新 `check_layout.py`、`scripts/aisdk-tests/check.mjs`、`check_provider_boundaries.sh`、`sync_registry.py`、`probe_registry.py` 与 `gen_providers_doc.py`，确保每步独立跑过 CI；
   - `check_provider_boundaries.sh` 扫描根目录由 `aimux-providers/src` 扩为 `providers/*/src` 与 `aimux-providers/src`，原跨包 `allowed_internal` 豁免表收敛为同 crate 内托管变体子模块边界检查。
3. **`.github/workflows/release.yml`（第 `55-68` 行打包列表与第 `772` 行 `rust-publish`）**：
   - 将两处 crate 列表同步扩展为 22 个发布包，并按 7 层依赖拓扑顺序发布（同层 crate 互不依赖，仅在跨层边界等待上一层 sparse index 就绪）：
     - **Tier 1**：`aimux-provider`
     - **Tier 2**：`aimux-provider-utils`
     - **Tier 3**：`aimux-core`、`aimux-openai`、`aimux-open-responses`、`aimux-huggingface`、`aimux-anthropic`、`aimux-openai-compatible`、`aimux-deepseek`、`aimux-groq`、`aimux-bedrock`、`aimux-xai`、`aimux-cohere`、`aimux-mistral`、`aimux-audio`、`aimux-media`、`aimux-search`
     - **Tier 4**：`aimux-devtools`、`aimux-google`（可选依赖 Tier 3 的 `aimux-anthropic` 与 `aimux-openai-compatible`）
     - **Tier 5**：`aimux-providers`
     - **Tier 6**：`aimux-ops`
     - **Tier 7**：`aimux-ffi`
   - **单一冻结发布源原则**：严禁在 `release-gate` 之前的非发版修订上预先抢注正式版本号（如 `0.10.0`）的空包或半成品包。全部 22 个 crate 必须仅从通过 `rust-build`（含 22 个 `.crate` 打包与 `check_budgets.py` 校验）及 `release-gate` 的**同一冻结发版 commit SHA** 按上述 7 层顺序发布；若首次发布 15 个新包名触发 crates.io 突发速率限制（突发 5 个后每 10 分钟 1 个），直接在**同一冻结发版 workflow run** 上重跑幂等的 `rust-publish` 步骤续发其余未上索引的包。

### 7.3 Rust 调用方升级指南（`0.9.x → 0.10.0`，`default-features = false` Breaking 说明）

> **Breaking 变更提示（`0.10.0`）**：在 `0.9.x` 中，`aimux-providers = { version = "0.9", default-features = false }` 表示「关闭 `realtime` 但仍编译全部 50 个厂商」；自 `0.10.0` 起，`default-features = false` 表示**零实现基线（0 个厂商实现）**。需要「全部厂商但不含 `realtime`」的宿主只需改为 `default-features = false, features = ["full"]`；专职模态开关（如 `speech`、`decision`）仅勾选对应的**专职领域厂商实现**，已选中的原生大模型包（如 `openai`）仍保留其包内固有模态方法。

#### 场景 1：只使用特定厂商的纯 Rust 项目（推荐直连，单厂商零伴随编译）

```toml
# Before (0.9.x) —— 被迫编译全部 50 个厂商
[dependencies]
aimux-core = "0.9"
aimux-providers = { version = "0.9", default-features = false }

# After (0.10.0) —— 仅编译所选厂商本身（未选变体与同领域其他厂商 100% AST 剔除）
[dependencies]
aimux-core = "0.10"
aimux-openai = { version = "0.10", default-features = false }                       # 仅 openai 544.3 KiB，不含 azure/codex/ws
aimux-deepseek = "0.10"                                                             # 仅 deepseek 70.0 KiB
aimux-audio = { version = "0.10", default-features = false, features = ["deepgram"] } # 仅 deepgram 38.7 KiB，其余 8 家音频厂不编译
```

```rust
use aimux_audio::deepgram::deepgram;
use aimux_deepseek::deepseek;
use aimux_openai::openai;
```

#### 场景 2：使用声明式配置或动态名称路由的 Rust 宿主（支持逐厂商或按模态精确组合）

```toml
# 按需裁剪动态注册表（例如仅保留 OpenAI、DeepSeek、Deepgram 转写与 Tavily 搜索，零多余厂商进入二进制）
[dependencies]
aimux-core = "0.10"
aimux-providers = { version = "0.10", default-features = false, features = [
    "openai",
    "deepseek",
    "deepgram",
    "tavily",
] }
```

已启用 feature 对应的动态入口（`aimux_providers::{create_provider, providers_from_config, package_descriptors}`）与静态子模块（`aimux_providers::openai::openai`、`aimux_providers::deepgram::deepgram`、`aimux_providers::tavily::tavily`）均可直接从 `aimux-providers` 导入，无需双写依赖；保持默认 features 的既有 `0.9.x` 用户升级 `0.10.0` 无需修改任何 `use` 语句。

---

## 8. 验收门禁与不采纳项

### 8.1 验收门禁

1. **依赖图与无后门门禁**：`python3 scripts/check_crate_deps.py`、`node scripts/aisdk-tests/check.mjs` 与 `bash scripts/check_provider_boundaries.sh` 全绿；全仓 `grep` 确认 `providers/*/src` 中不存在任何 `pub mod internal`。
2. **上游布局映射门禁**：`python3 scripts/check_layout.py` 在 15 个新 crate 路径下全绿，已追踪厂商的文件与测试映射条目数不减少。
3. **CI 6 组确定性构建与单厂商零残留门禁（均开启 `-D warnings`）**：
   - 默认全量工作区构建与测试（含 `full` 关闭 `realtime` 的独立检查）；
   - `cargo check -p aimux-providers --no-default-features`（0 实现 crate、0 WebSocket 极简基线，`cargo tree -p aimux-providers --no-default-features --edges no-dev -e features` 断言无 `tokio-tungstenite` 且无任何 `aimux-*` 实现子包）；
   - **单厂商 AST 与链接符号零残留及多组合可用性一致性验证**：以保留符号、关闭 LTO 的专用配置（`strip = "none"`, `lto = false`）构建调用 `aimux_providers::create_provider` 的测试目标（`--no-default-features --features openai,deepgram,tavily`），同时校验本次编译产出的 `.d` dep-info 文件与 `nm` 已定义实现符号表——正例断言选中厂商（`openai`、`deepgram`、`tavily`）存在，反例断言其余 48 个厂商模块既未被 `rustc` 读取源文件、也在实现符号表中为 **0 符号**；并验证 `full`、部分叶子选择、`MediaOverlay` 三态（仅原生媒体 / 仅 `preset` / `preset + 单媒体模态`）及 `Vertex` 桥接开闭组合下，`package_descriptor`（单数）、`package_descriptors`（列表）、`package_ids`、`config_loader`、`offline`、`create_provider` 与模型可用性完全一致，且 `exchange_policy` 静态凭据脱敏表始终保持全量；
   - 专职领域包单厂商独立构建验证：`cargo check -p aimux-audio --no-default-features --features deepgram`、`cargo check -p aimux-media --no-default-features --features luma`、`cargo check -p aimux-search --no-default-features --features tavily` 全绿且零 `dead_code` 告警；
   - 专职跨模态厂商单模态及 `MediaOverlay` 组合验证：`cargo check -p aimux-media --no-default-features --features video`、`cargo check -p aimux-search --no-default-features --features reranking`、`cargo check -p aimux-providers --no-default-features --features minimax` 及 `--features preset,minimax-video` 全绿；
   - 核心托管变体隔离验证：`cargo tree -p aimux-google --no-default-features --edges no-dev`（结合 `--depth 1` 直接依赖检查，断言 `aimux-google` 未直接依赖 `ring`，且非开发依赖闭包不含 `aimux-anthropic`、`aimux-openai-compatible` 与 `tokio-tungstenite`；共享 HTTP 层 `reqwest/rustls` 传递依赖的 TLS `ring` 不在此列）、`cargo check -p aimux-google --no-default-features --features vertex-anthropic` 与 `--features vertex-maas`、以及 `cargo check -p aimux-openai --no-default-features`（断言不编译 `azure` 与 `codex`）。
4. **单厂商编译耗时与体积实测证据**：在实现 PR 描述中记录固定工具链下「`aimux-core + aimux-openai (no-default-features)` 干净构建耗时与 stripped 二进制体积」对比 `aimux-core + aimux-providers (full)` 的实测数据。
5. **打包体积预算门禁**：对全部 22 个可发布 crate 按 7 层拓扑执行 `cargo package`，均通过 `scripts/quality/check_budgets.py` 的 `.crate` 阈值校验。
6. **多语言宿主兼容性与发版重生成门禁**：在 `aimux-ops/src/ops/misc.rs` 固定 `auth.codexRefresh` 返回类型的 `TypeRef.id` 为 `"aimux_providers::codex::CodexTokens"`，保持线协议 JSON Schema、C ABI 导出符号与全量构建能力集 100% 不变；同工作区版本下预计算快照零漂移，切入 `0.10.0` 发版版本号时从该冻结源码运行 `aimux-codegen` 完整重生成 `schema/manifest.json` 及全部多语言绑定（接受由 `generatorVersion` 版本号变化带来的预期摘要更新），全量 cassette 与契约测试通过数不低于拆分前基线。

### 8.2 不采纳项

- **不采纳 `slim-text` 双轨预编译产物**：不发布第二套功能残缺的 FFI 动态库、wheel 或 npm 包；预编译全量包的体积优化继续通过无损内部减重（如泛型去单态化膨胀、可选 Schema 校验器等独立提案）推进。
- **不采纳按模态分顶层包（`aimux-lm` / `aimux-image` 等）或单模态 `*ModelProvider` 平行 Trait**：避免与 Rust 孤儿规则（同一厂商 `Provider` 实现不可跨 crate 分片）冲突，避免将 70%+ 代码重新捆死在单一 `aimux-lm` 大包中，也不制造上游 `@ai-sdk/provider` 不存在且 `aimux-core` 无任何消费者调用的 `SpeechModelProvider` 等平行 Trait。
- **不采纳给 `aimux_provider::Provider` 三个必填方法补默认 `NoSuchModel` 实现**：保留对 `WrappedProvider`、`CustomProvider`、`MediaOverlay` 等装饰器的编译期漏转发拦截，专职厂商的样板代码继续由下沉到 `aimux-provider-utils` 的 `impl_modality_provider!` 消除。
- **不采纳无单厂商 `#[cfg]` 的粗粒度合包**：避免依赖某一家厂商或调用 `create_provider` 时将同包未选厂商的 `serde` 与模型 VTable 连带编译并锚死在最终二进制中。
- **不采纳 50 个微型厂商 crate（或将单向托管变体拆出宿主协议包）**：34 家专职小厂商已通过同包逐厂商 `#[cfg]` 实现完全等价的 AST 级零残留剔除，无需制造 34 个 `4~23 KiB` 微型包与 7.5 小时 crates.io 发版瓶颈；4 个单向托管变体留在宿主协议包内作为默认关闭 feature，既不给主协议增加编译负担，又避免暴露跨 crate `pub mod internal`。
- **不采纳将中心元数据表打散回各实现 crate**：包描述符、环境变量、默认端点、版本锁、脱敏规则与模型能力目录统一保留在 `aimux-provider-utils::catalog` 纯数据中心表内。
