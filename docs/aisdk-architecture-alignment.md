# 全链路对齐 Vercel AI SDK:provider → model、调用运行时、消息协议

> **性质**: [RFC-0036](../rfc/0036-positioning-and-layered-architecture.md)(定位与分层架构)之下的实施设计文档,不是独立 RFC,不占 RFC 编号。随本文件合入生效;§0.4 的四项决定、§0.7 对 ROADMAP 既有承诺的保留 / 调整 / 后置清单,以本文件为准,后续变更直接修改本文件并在 CHANGELOG 记录
>
> **Date**: 2026-09-29 · 2026-10-04 修订（撤销切换后的 ABI 共存承诺、xAI/HF chat 扩展登记后撤回、preset 改为运行时 descriptor 表、重定向规则收归 helper、修复附录 §6.4-14 裁定缺失等评审问题） · 2026-10-12 修订（§9.1 / Q3 / D31 改为逐层合入主线、全部合完前不发布；新 C ABI、生成链、完整录制 schema 3 与绑定迁移排在最后）· 2026-10-13 修订（删除未实现且不再采用的 aimux 自有设计：LanguageModelRef / ResolvedModel / RegistryModelReference、注册 sidecar 元数据、SessionInferer trait、session affinity middleware；体积与性能门禁、能力矩阵移到 ROADMAP；§9.1 登记已知差距）· 2026-10-13 修订（[4/8] 结果与流：对象生成改为 `output` 的 deprecated 包装（§3.5）；异步 job 跟随上游 start/status 与轮询预算（§4.5、§9.3）；登记视频多批 idempotency-key、流中途重试、首块超时起点（§5）；结果便捷字段 deprecated 与回放规则补充（第二部分））
>
> **Reference baseline**: `reference/aisdk-review/node_modules`(本地安装、带 `src/`):`ai` 7.0.122、`@ai-sdk/provider` 4.0.19、`@ai-sdk/provider-utils` 5.0.51、openai 4.0.80、anthropic 4.0.68、google 4.0.85、google-vertex 5.0.98、amazon-bedrock 5.0.100、azure 4.0.84、xai 5.0.12、mistral 4.0.54、cohere 4.0.52、deepseek 3.0.56、groq 4.0.52、openai-compatible 3.0.59、gateway 4.0.100。这是调研与正文 file:line 证据对应的版本;实现用于行为对照的协议 fixture 由随实现提交入库的 `fixtures/aisdk/VERSIONS.json` 单独锁定,可晚于此处,升级时以该文件为准
>
> **Scope**: provider 创建与设置求值、model 获取与解析(registry / 默认 provider)、传输(fetch/WS)、调用运行时(retry / timeout / telemetry / scope)、消息协议(用户输入 / provider 输入 / provider 输出 / core 输出四层)、recording / replay / trace / session / catalogue、组合模型、FFI 与 8 个绑定、CLI / Web 工具
>
> **立场**: 直接替换对象模型与调用链路。**不考虑 breaking change**:不提供旧 API 转发、旧配置归一化、旧录制读取、数据迁移表或 deprecated 别名。
>
> **Supersedes**: 早期仅对齐 provider 工厂外观的草案(本文件的前身);[RFC-0008](../rfc/0008-multimodal-bindings.md)「Alternative: Unified Provider Object」的 Decision;`docs/internal/handoff/HANDOFF.md` §11
>
> **Amends**: [ROADMAP](../ROADMAP.md) 与 [RFC-0036](../rfc/0036-positioning-and-layered-architecture.md) 中与切换方式、L2 选型相关的承诺(逐项见 §0.7,旧文档中对应段落已加注指向本文);[RFC-0031](ai-sdk-request-pipeline.md)(provider 默认 retry、composite 零重试、helper 录制等有意差异被撤销或改写,见第一部分 §9.4)、[RFC-0017](../rfc/0017-provider-config-dx.md)(通用 body override 路线撤销)、[RFC-0020](../rfc/0020-external-provider-config.md)(全局 overlay 撤销)、[RFC-0023](../rfc/0023-runtime-request-recording.md)(录制 schema 3)、[RFC-0027](../rfc/0027-model-catalogue-and-list-api.md)(one-shot 工厂承诺撤销)、[RFC-0016](../rfc/0016-align-with-aisdk.md)(L2 tool-call input 维持 `Value`、L7 不做 metadataExtractor 等结论由第二部分与 D15 取代)
>
> **Appendix**: [aisdk-architecture-impact-map.md](aisdk-architecture-impact-map.md) —— 全仓库 12 模块、201 条经对抗核验的发现与跨模块耦合链路

---

## 0. 前言

### 0.1 为什么是全链路

最初的草案只对齐 provider 工厂(`createXxx(settings)` 两级工厂)。结果下游处处冒出兼容补丁:录制 / 回放需要迁移表、身份需要四套字段、默认 API 切换需要前置条件、retry 无处安放。根因是**架构只对齐了一半**:

- aimux 的 model 持有**公开的配置数据**(`OpenAIConfig` 含 key、base URL、profile、retry、body overrides),下游(recording 的 `config_snapshot → ProviderRecord → rebuild_provider`、TraceLayer scope、catalogue 别名)读取这份数据推导凭证、身份与重建方式;
- 缺少可替换的传输边界(没有 fetch),录制只能写死在 HTTP primitive 里;
- 调用职责(retry、session、recording context)混进了模型协议(`retry_config()`、`CallOptions`);
- **消息协议在 core 内部重复定义**:同一概念有 3–5 份类型(ToolCall ×5、ToolResult ×4、Reasoning / Source / File 各 3–4),字段缺失(`tool::ToolResult` 无 `tool_name`、`ReasoningPart` 只有 `text`)、同一字段跨层语义漂移(`ToolCall.input` 时而原文 String 时而解析值)、wire 形态三套并存(内部标签 / 外部标签 / camelCase 混 snake_case),并经 ts-rs 与 6 套手写镜像扩散到 8 个绑定;
- "身份"是 4 个互不对应的命名空间(`Provider::name()`、`model.provider()`、用户输入名、catalogue id),Web mock、TraceFilter、verdict、replay 已经实际失配。

AI SDK 的做法:provider 把 settings 编译成闭包(`url()`、`headers()`(可异步、每次请求求值)、`fetch`)交给 model;model 只公开 `provider` / `modelId` / `supportedUrls` / `doGenerate` / `doStream`;retry 只在 `ai` 调用层;鉴权全部在 headers 闭包或 fetch 装饰器里(Bedrock SigV4、Azure token 都是 fetch 装饰器);消息协议分层且每层一套类型。本文整体采用这套结构,只列 Rust / C ABI / 多语言绑定强制的适配和 aimux 主动的产品差异。

### 0.2 产生过程

本文经过以下研讨,所有中间产物的结论都已回到本地源码核实(file:line 证据保留在正文中):

1. 4 份独立架构方案(忠实移植 / 以 transport 为脊柱 / 从 FFI 倒推 / 从可观测性倒推),每份 3 维对抗评审(AI SDK 忠实度 / aimux 事实 / Rust 与 FFI 可行性);
2. Codex 独立整体架构方案(不同模型家族);
3. 综合稿 + 3 维核验(完整性 / 事实 / 一致性与可实施性)+ 逐条回源码裁定后修订(第一部分末尾附驳回的核验意见);
4. 全仓库 12 模块扫描 + 逐模块对抗核验 → 影响面地图(附录);
5. core 消息协议 9 概念盘点 + high 缺陷抽查核验 → 统一分层消息协议设计(第二部分)。

### 0.3 全局分层总览

```text
aimux-provider         V4 规范:Provider / 各模态 Model trait、V4 prompt / content / stream part、错误、middleware 规范
  ↑                    (对应 @ai-sdk/provider;无运行时依赖,即第二部分所说的"协议叶子 crate")
aimux-provider-utils   SSE 解码 / Fetch / WS / Resolvable / load_* / headers / 单次 HTTP helper / 下载守卫 / 传输诊断 / ModelMessage 用户层类型
  ↑                    (对应 @ai-sdk/provider-utils;内置 SSE 适配,第三方 sse-stream 对应上游 eventsource-parser)
aimux-providers        create_xxx 工厂、私有 model config、协议转换、鉴权组合、preset(运行时注册表)、catalogue 摄取
aimux                  用户操作、resolve / registry / custom / wrap、prompt 标准化与下载、retry / timeout、telemetry、operation scope、组合模型
aimux-devtools         recording(订阅事件 + 传输诊断)、replay_fetch / replay_web_socket、trace middleware、缓存审计、session store
FFI / Node / Python / 5 个 C-ABI 绑定 / CLI / Web   由 descriptor + manifest 单一生成链驱动
```

消息协议四层(第二部分):**用户输入** `ModelMessage`(按 role 分,放 provider-utils)→ `standardize_prompt` / `convert_to_language_model_prompt` → **provider 输入** `LanguageModelV4Prompt`(放 aimux-provider)→ model → **provider 输出** `LanguageModelV4Content` / `LanguageModelV4StreamPart`(tool-call `input` 为原文 String)→ `parse_tool_call` / `convert_language_model_content` → **core 输出** `ContentPart` / `TextStreamPart` / `StepResult` / `responseMessages`(放 aimux)。wire 统一为 AI SDK JSON 形态:camelCase 字段、kebab-case `type` 标签、base64 字节。

### 0.4 跨文档决定记录

两部分文档内部的决策记录在各自的"设计决策记录"中。以下四项跨越两部分或影响产品承诺,在此集中记录结论;各项的"推荐"是形成结论时的论证,保留以便追溯。

**Q1 core 是否引入多 step 引擎、工具执行与审批 —— 决定:不引入**

- 第一部分 D25 主张**保持单步 core**:不引入 agent loop、`prepareStep`、宿主工具自动执行;沿用 RFC-0016 §7.5 "agent loop 不做"与 RFC-0035 的宿主侧修复。
- 第二部分按 AI SDK 完整建模 `ToolSet`(含 execute / 审批 callback)、`StepResult` / `steps` 聚合、审批状态转换,并指出"只补类型壳不算对齐"。
- **推荐**:消息协议**类型按 AI SDK 完整对齐**(`StepResult`、`steps`、tool-approval、tool-error、`tool-output-denied` 等 variant 与 wire 全部就位,确保协议与绑定一次定型);**运行时本期保持单步**(`steps` 恒为 1 项,不执行宿主工具,审批 variant 仅透传 provider 执行工具的审批)。**决定**:第一部分 D25 成立,不引入多步引擎、宿主工具执行与审批运行时;第二部分中涉及这些运行时行为的转换规则(工具执行、审批状态转换、多步聚合)不在本文范围内。这在 §5 产品差异中明确登记为"尚未对齐的行为",不宣称已对齐。

**Q2 字符串模型的默认 provider —— 决定:本地 registry,不走 Vercel Gateway**(aimux 不是 Vercel 生态项目)

- AI SDK 默认回退到 Vercel AI Gateway(`openai/gpt-5` 整串交给 gateway)。
- **推荐(第一部分 D16 已采用)**:`aimux` 不内建默认 provider、不隐式请求 Gateway;`aimux_providers::default_providers()` 返回本地注册条目,绑定与工具在初始化时组装成 registry(`:` 分隔)。登记为产品差异。

**Q3 切换方式 —— 决定:一次做到目标设计,逐层合入主线(2026-10-12 修订)**

- 原决定:第一部分 §9 把实施定为 P0 准备 → **P1 在集成分支上一次性切换完整依赖闭包** → P2 验收后合入主线。
- 修订原因:完整依赖闭包作为一次合入,规模过大,无法逐项审阅;改为每个 PR 只做一个方向,审一个、合一个。
- 修订后:P1 按依赖顺序拆成若干层,每层一个 PR 直接合入主线,合入时 workspace 全绿(§9.1)。"不考虑 breaking、不留过渡转发层"的立场不变:每层直接写成目标设计,并在同一 PR 内改完它影响到的全部消费方(FFI、八种接口、三个工具)。新 C ABI、生成链、完整录制 schema 3 与绑定迁移排在最后几层(§9.1)。
- 代价:全部层合入并通过 P2 之前,主线处于迁移中途,不从主线发布;已发布版本的修复走维护分支。对 ROADMAP 既有承诺(旧 ABI 共存一个 minor、L2 独立版本化等)的影响见 §0.7。

**Q4 宿主回调 —— 决定:全部语言本期不做,后续单独立项**

- 第一部分 D18:C ABI 保持同步,只注入 Rust 内建能力句柄(fetch / WS / 认证 resolver / middleware);Go / Java / Kotlin / Swift / Flutter 本期不能注入宿主自定义 fetch / model / telemetry。Node / Python 直连 Rust,技术上可以通过 TSFN / GIL 回调注入,但按下面的决定一并后置。
- **推荐**:接受;异步 C ABI(versioned vtable + completion)另立 RFC。
- **决定**:本文定位为**清理与对齐,不新增 feature**。宿主回调(自定义 fetch / model / token / telemetry 跨语言注入)属于新 feature,与 RFC-0035 否决 #186(函数指针回调)、#191(有状态会话)时的考量相同,整体后置。据此,第一部分 §6.4 中 Node(TSFN)与 Python(GIL 回调)的宿主 fetch / model / telemetry 桥接也一并后置;本期各绑定只使用 Rust 内建能力句柄。

**范围原则**:凡是 aimux 现在不具备、需要新增对外能力的项目(宿主回调、多步引擎、工具执行、审批运行时、Realtime / SpeechTranslation / Batch 等),均不在本文范围;已有的 Decision API 按上游 `DecisionModelV4` 对齐(§3.1);本文只做结构清理、行为对齐与已发现缺陷的修复。

### 0.5 两部分之间的衔接约定

- 第二部分提出的"无运行时依赖的 `aimux-protocol` crate"即第一部分的 `aimux-provider`(V4 类型)加 `aimux-provider-utils` 中的用户层 `ModelMessage`,按 AI SDK 的包归属放置,不再另建第三个 crate。
- 第二部分的 JSON 适配规则(base64 字节、ISO 时间、缺失属性省略、JSON null 保留、结构化错误)采纳;第一部分 §6.5 的 descriptor + manifest 生成链是唯一生成来源,ts-rs 与 `scripts/gen_*` 在该生成链落地时退役,落地前保留为过渡生成来源,不另建第二条生成链(第二部分"ts-rs 可继续"的建议不采纳)。业务类型的生成链已由 #268 落地,ts-rs 与 `scripts/gen_ts_types.py` 随之删除。
- 第二部分对 `ProviderOptions`(工厂配置)与 `providerOptions`(消息)同名异义的处理,落在第一部分 §3.3:工厂配置改名为各包 `XxxProviderSettings`。
- 第二部分 §与 provider→model 重构的衔接 中"遵循显示身份、options namespace、catalogue、重建身份分离"一句,以第一部分 §7 的三类信息(模型身份 / 可寻址引用 / 元数据来源)为准;不存在"重建身份"。

### 0.6 独立于本文的事项

- **安全**:aimux-web 绑定非 loopback 地址时,请求可用 `env:任意变量` + 自带 `base_url` 把服务进程的密钥发往任意主机(附录 tl:TOOLS-1,已核实)。已在 master 修复,不等待本文:`env:` 只接受该 provider 注册的 key 变量;请求自带非默认 `base_url` 时只用请求内直接给的 key,不用 Settings 已存 key,也不读环境变量(`tools/aimux-web/src/wire.rs` `resolve_api_key`)。
- **真实 bug**:附录 §5 列出 53 条,标注了"重构后自然消除 / 需独立修复"。其中 SSE 1 MiB 单事件上限(as:STREAM-1)、Bedrock converse-stream 非真流式与吞 exception(as:STREAM-2)、Bedrock/Vertex embedding 只嵌入第一个值(ce:BUG-1)、Python 阻塞调用持有 GIL(bd:BIND-4)不依赖重构,建议先行修复。

### 0.7 与 ROADMAP / RFC-0036 既有承诺的关系

[ROADMAP](../ROADMAP.md)(#197)与 [RFC-0036](../rfc/0036-positioning-and-layered-architecture.md)(#198)先于本文合入。本文不重写路线图,只对其中与本设计冲突或被本设计吸收的承诺逐项定性;下表之外的 ROADMAP 条目不受影响。旧文档中被调整的段落已加注指向本节,以免两份互相矛盾的要求同时有效。

维护者同期提出的一批专题 RFC 以本文的结构为目标、承接其后的实施验收,均已合并:[RFC-0033](../rfc/0033-registry-maintenance.md) registry 维护(#206)、[RFC-0036](../rfc/0036-positioning-and-layered-architecture.md) §12–§14 增补(#207)、[RFC-0039](../rfc/0039-ops-bindings-contract.md) ops/绑定(#209)、[RFC-0040](../rfc/0040-provider-auth.md) provider/auth/L0(#210)、[RFC-0041](../rfc/0041-replay-governance.md) replay/治理(#211)、[RFC-0042](../rfc/0042-v4-type-boundaries.md) V4 类型/生成(#212)、[RFC-0043](../rfc/0043-size-performance-budgets.md) 体积/性能(#208)。本节与 [RFC-0036 §12.2](../rfc/0036-positioning-and-layered-architecture.md#122-明确替代清单) 的"明确替代清单"逐行对应,该表回链本节(2026-10-15 修订)。专题 RFC 中标注为"待接受"的新增提案(如 RFC-0040 的 G2/G3、RFC-0042 的 T1–T5)不属于本文的决定。

| ROADMAP / RFC-0036 承诺 | 定性 | 说明 |
|---|---|---|
| RFC-0036 §0 六条原则(性能体积门禁、行为统一、治理一等、数据真相下沉、harness 解耦、不做 agent) | 保留 | 本文是原则 2 / 4 在 provider → model → core 链路上的实施设计 |
| L2 是"版本化投影",选型(AI SDK 形态 / Open Responses / 自有)另立调研 RFC(RFC-0036 §3;ROADMAP 0.7) | 调整 | 选型由本文第二部分定为 **AI SDK V4 形态**,调研 RFC 撤销。"投影不下的进 `provider_metadata` / `Raw`,不得静默丢弃"保留(第二部分 provider namespace 规则)。"不随 1.0 冻结"保留:V4 类型跟随头部锁定的上游基线演进,升级基线即 L2 的版本变更 |
| 0.6 版本语义"binding wire 与 C ABI 不变";0.8 C1 "旧导出保留共存(#166 要求共存至少一个 minor 版本)";1.0 C4 删除旧导出 | 调整 | 本文的切换(§9.1 P1,逐层合入主线,全部合完后统一发布)是一次 **breaking 发布**:对象模型、wire、C ABI 同时替换,不提供旧导出共存、deprecated 别名或转发层(D31、§5"不采用")。发布为一个 0.x minor,CHANGELOG 给迁移说明。此后 ops 协议(见下一行)引入时的旧符号同样按切换门一次替换,不再承诺"共存一个 minor"(与 [RFC-0036 §12.2](../rfc/0036-positioning-and-layered-architecture.md#122-明确替代清单) 的 C2 / C4 行一致;切换门由 [RFC-0039](../rfc/0039-ops-bindings-contract.md) 定义) |
| ops 协议(op 表 / 错误信封 / 二进制帧 / 版本协商)、stdio CLI 入口(RFC-0036 §4;ROADMAP 0.6 schema、0.8 C1) | 保留,后置到本文切换之后 | 本文 §6 替换的是现有 123 个 `extern "C"` 的句柄对象模型与错误传输;`dispatch(op, handle, json)` 应建立在 §6.1 的句柄种类与 §6.5 的 manifest 之上,因此排在 P1 之后。本文不设计 ops 协议 |
| L0 native passthrough(RFC-0036 §3 原则 4;ROADMAP 0.6) | 保留,后置到本文切换之后 | 落点是 §3.2 的 `Fetch` / `WsConnector` 注入与 leaf 诊断:passthrough 复用同一传输边界即可获得 auth / 重试 / 录制。本文不实现它 |
| B 轨 protocol registry = L1 协议层(RFC-0032,B1 "protocol 列 + `from_resolved`",B2–B8 "17 个 LanguageModel → ~7 个协议、33 个 wrapper 退役") | 保留方向,形式调整 | "协议"对应本文 §3.3 / §4.1 的模型实现家族(OpenAI chat / Responses、Anthropic Messages、Google、compat 等);registry preset 由内嵌的 registry 在运行时解析成 descriptor 表,按名字创建并复用 compat 实现(D12),不为每一行生成 Rust 源码,wrapper 退役由此完成。RFC-0032 的 registry 列保留为 descriptor 的数据来源;`from_resolved` 式构造由 `create_xxx` 工厂替代;C2 "FFI 构造器转发 shim"不再需要(§6 一次切换) |
| #174 Auth L1(registry `auth` schema + `apply_auth()`)、#175 Auth L2(Credential 解析序 + CredentialStore + TokenRefresher) | 调整 | 鉴权按 D11 在各厂商包内以 headers 闭包 / fetch 装饰器 / Rust 内建 credential resolver 实现(§3.3、§4.1),registry `auth` 列作为 preset descriptor 数据保留,`apply_auth()` 即生成 headers 闭包。CredentialStore / TokenRefresher 涉及宿主回调与有状态刷新,与 Q4 一并后置;RFC-0018 的无状态刷新边界保留(§4.1 Codex 行) |
| #167 transport-level replay("mock 挂 HTTP 层跑真协议代码";`ProviderRecord` = registry 行 + protocol)、#179 replay 子命令 | 保留,机制按本文 | 即 D4 / D5 的 `replay_fetch` / `replay_web_socket`(§4.3):录制与回放共用 provider-utils 的 leaf 边界,真实 provider 编码器与解析器参与回放。"`ProviderRecord` = registry 行 + protocol"撤销:录制 schema 3 不保存可重建的 ProviderRecord,live replay 由宿主 registry 与 operation 目标引用驱动(D24、§4.4)。#179 子命令保留在 tools |
| #185 "删 `StreamingToolCallTracker`(纯删)→ `ToolInput{Raw,Parsed}`" | 调整 | 公共 tracker 删除(RFC-0042 T2);关联逻辑对齐 `@ai-sdk/provider-utils` 的 tracker,作为 OpenAI chat 一族流内部的工具调用表(`aimux-provider-utils/src/provider_support/stream/` 的 `ChatToolCalls`,crate 内部),不再是独立类型;对齐基线是 provider-utils 5.0.55,含该版新增的 `hasEmptyArguments` 修复(同一流里新 id、同名、首片段参数为空的并行调用不再被并入前一个调用;`streaming-tool-call-tracker.ts:140-141, 275-285`);`ToolInput` 的 Raw / Parsed 区分由第二部分的四层消息协议承担(V4 tool-call `input` 为原文 String,core 层 `parse_tool_call` 产出解析值) |
| A2–A5 机械清理、E1 内部清理与文档重组、#170 / #171 registry 维护、#180 / #181 小项、S1 / S2 / S3 / P 门禁 | 保留,不受影响 | 与本文无依赖;A2(#203)独立于本文推进。体积与性能门禁按 [RFC-0043](../rfc/0043-size-performance-budgets.md)(#208);迁移各层的 PR 描述列出产物改前改后的体积(2026-10-15 修订) |
| 0.9 能力矩阵 | 保留,不属于本文,迁移之后做 | 排期见 [ROADMAP](../ROADMAP.md) §6.1(2026-10-13 修订) |
| "瘦身不改变对外 API"(ROADMAP §3 / §6.1) | 保留 | 该约束限定体积工作;本文的 API 替换是独立的设计决定,不以瘦身为由 |
| 0.9 治理(漂移检测、`aimux probe / replay / diff`) | 保留 | 依赖本文 §4.3 的录制 schema 3 与 leaf 诊断,不另行设计 |

**迁移与发布影响**:本文切换合入的那个 minor 版本对 Rust、C ABI、8 个绑定、3 个工具都是 breaking;旧录制(schema ≤ 2)不可读;各绑定的 CHANGELOG 迁移说明随切换一起提交(§9.4)。此后 ROADMAP 的 0.8 / 0.9 / 1.0 内容在新对象模型上实施,不再需要 C2 转发 shim 与 C4 旧导出清理。

---

# 第一部分:provider → model 全链路架构

> 第一部分:修订后的架构稿。
>
> **基线：**仓库当前源码，以及 `reference/aisdk-review/node_modules` 中的 `ai@7.0.122`、`@ai-sdk/provider@4.0.19`。
>
> **立场：**直接替换对象模型与调用链路；不提供旧 API 转发、旧配置归一化、旧录制读取、数据迁移表或 deprecated 别名。
>
> **范围：**provider、model、调用运行时、传输、观测、录制回放、组合模型、catalogue、FFI、八种语言接口及工具。
>
> **证据约定：**`AX:` 相对仓库根；`AI:` 相对上述 `node_modules`（本地检出的参考源码，`.gitignore` 排除 `reference/`，仓库内不含该目录，路径仅在本机有效）。代码块是接口设计，省略辅助类型与实现。
>
> 本次完成源码核验，未修改仓库文件，未运行构建或测试。文中的验收项均为实施要求。

---

## 设计决策记录

| 编号 | 决策 | 依据与约束 |
|---|---|---|
| D1 | 根因定义为配置封装被破坏、缺少可替换传输边界、调用职责与模型协议混合、不同身份被互相代用 | AI SDK 的 config 可以包含数据，也存在模型序列化；不能把“model 没有数据、无法重建”当成设计前提 |
| D2 | 不移植 `WORKFLOW_SERIALIZE`，不以模型配置序列化实现录制或 live replay | aimux 没有 workflow runtime；序列化 helper 会求值 headers，可能包含凭证，并拒绝异步 Promise headers |
| D3 | operation 上下文始终建立；每次模型调用和 attempt 建立 task-local scope | scope 承载 session、父子调用与传输关联，不受 telemetry 开关控制 |
| D4 | 录制订阅调用事件与 provider-utils 传输诊断；协议录制与回放使用同一个 leaf 边界 | helper 外层可能已经看到经过转换的响应，不能把该响应直接回放到转换器内侧 |
| D5 | 录制驱动的 mock 仅由 `replay_fetch`、`replay_web_socket` 实现 | 保留真实 provider 编码器、解析器及协议装饰器；另行规定离线凭证、下载与匹配策略 |
| D6 | 缓存 trace 使用 `LanguageModelMiddleware` | 需要模型调用前后的参数、request 信息、response headers 和流事件 |
| D7 | trace 的实例隔离由宿主提供 scope | 默认 `(provider, model_id)` 仅为便利分组；工具必须提供包含 registry 实例边界的 scope |
| D8 | 审计族来自显式元数据与 descriptor | 不使用 provider 字符串子串判断厂商或审计族 |
| D9 | providerOptions 规则逐模型实现声明 | OpenAI、Anthropic、Google、compat 的规则不同；允许包内按 SDK 规则选择命名空间，禁止全局统一推导 |
| D10 | 设置求值时间逐包对齐 | 区分工厂、取模型、请求三个阶段，不统一成“所有设置都懒加载” |
| D11 | 特殊鉴权维持包内组合 | Azure token、Vertex express、Bedrock 签名使用 fetch 装饰器；Vertex ADC 使用异步凭证能力 |
| D12 | preset 按名字从运行时 descriptor 表创建，复用 compat 内部模型实现 | registry JSON 是唯一数据来源，首次使用时解析并校验一次；不为每一行生成 `create_<name>` 源码（同一份数据不存两遍）。preset 的 key 懒加载是明确的产品扩展；不以原生 OpenAI model 加 profile 模拟所有厂商 |
| D13 | V4 Provider 与厂商扩展分开 | `chat`、`responses`、`getAvailableModels`、tools 等通过注册条目的扩展能力访问；registry、wrap 不丢失这些能力。上游只有 gateway 提供 `getAvailableModels`（`@ai-sdk/gateway` 4.0.100 `gateway-provider.ts:93`），其他厂商的 discovery 是 aimux 扩展（§5） |
| D14 | 删除所有 model/provider 默认 retry 配置 | retry 属于操作；router/MoA 为每个 child 配置预算，最终组合失败不得触发整组重跑 |
| D15 | 删除通用 `body_overrides` | compat 保留 SDK 的 providerOptions 透传与 `transformRequestBody`；原生包不增加统一请求体改写契约 |
| D16 | `aimux` 不依赖厂商包、不内建 Gateway | `aimux_providers::default_providers()` 返回注册条目集合；上层调用 `create_provider_registry()` 组装 |
| D17 | 用 crate 依赖强制分层 | 规范、工具、厂商、调用运行时、devtools 分开；原 `aimux-stream` 已并入 `aimux-provider-utils`（RFC-0044 L8 / C0） |
| D18 | C ABI 保持同步；本文不加入宿主控制流回调 | 所有绑定只注入 Rust 内建能力句柄；Node/Python 的 TSFN / GIL 宿主回调桥接与 C 宿主回调一并后置（§0.4 Q4） |
| D19 | 保留单调递增 `u64` ID 与有类型枚举的句柄表 | 当前实现不是代际 slab；扩展种类、错误校验与耗尽处理，不重新发明句柄系统 |
| D20 | descriptor 与 codegen 是唯一生成链 | manifest、绑定与文档提交入库；preset 不生成 Rust 源码（见 D12）；不使用 `build.rs` 隐式生成另一套产物 |
| D21 | 区分模型身份、registry 引用、包元数据 | `package_id` 不是模型的第四个运行身份，也不靠 endpoint 字符串反解 |
| D22 | 实时转写采用 `TranscriptionModelV4.doStream?` | Rust 用可选流能力表达“没有方法”；不以一次 `UnsupportedFunctionality` 调用结果代替能力发现 |
| D23 | provider-defined tools 是一等能力 | 工厂暴露 tools；独立搜索服务继续使用 aimux 的 Search 扩展 |
| D24 | live replay 由 operation 输入、明确目标引用和宿主 registry 驱动 | 不恢复凭证或模型配置，不猜测第一条子调用就是原 operation 目标 |
| D25 | 保持单步 core | 不引入 agent loop、`prepareStep` 或自动执行宿主工具；保留已有 tool-call repair |
| D26 | 下载守卫保留，下载传输单独注入 | 不把 provider 鉴权栈用于不可信 URL；默认实现继续逐跳校验及 DNS pinning |
| D27 | Telemetry 与 tracing channel 分开 | integration 可按调用替换；recording 不依赖 integration 列表；callback 并发通知，错误不破坏调用 |
| D28 | middleware 规范放在 `aimux-provider` | generate/stream wrapper 同时取得两个执行方向；`override_supported_urls` 支持异步 |
| D29 | 注册条目携带厂商扩展 | 解决 registry 下 list models、命名方法的可达性；catalogue 与 audit 元数据由宿主显式提供，不随注册条目或模型传播（2026-10-13 修订，见 §7.2） |
| D30 | operation 运行时共享 seq 分配器和 dispatcher | composite 子调用使用统一 helper；并发 child 保持独立 scope 和明确父子关系 |
| D31 | 每个破坏性接口替换连同它的完整消费闭包在同一个 PR 内完成；各层按依赖顺序合入主线（2026-10-12 修订，见 §9.1） | 不接受“先删核心符号、几期后才改消费方”；每层合入时 workspace 全绿 |

---

## 1. 核心洞察与核验结论

### 1.1 重构对象是职责边界

目标链路为：

```text
settings
  → create_xxx
  → provider
  → 按方法取得 model
  → ai 操作：解析输入、下载、retry、timeout、telemetry
  → model middleware
  → V4 model：协议编码与解码
  → provider-utils helper
  → 协议／鉴权 fetch 装饰器
  → 可观测 leaf
  → 默认传输、宿主 fetch 或 replay_fetch
```

model 可以持有 base URL、闭包、静态字段和厂商协议参数。必须禁止的是下游通过公开 config、`config_snapshot()` 等接口读取配置，再自行推导凭证、实例身份或重建方式。

AI SDK 确实具有模型序列化机制。`AI:@ai-sdk/provider-utils/src/serialize-model-options.ts:26` 会同步解析 headers；这既证明模型可以包含可序列化数据，也说明该机制不适合作为本文的录制格式。

### 1.2 blocker/major 逐条裁定

编号分别对应核验 JSON 中三个 lens 的 defects 顺序：`C` 为完整性，`F` 为事实核验，`I` 为一致性与可实施性。

| 意见 | 裁定 | 源码确认与修订 |
|---|---|---|
| C1：Score/Prefix 丢失 | 成立 | `AX:aimux-core/src/replay.rs:203–374` 有 Score、Prefix，且默认 Score。§4.3 保留两种能力并明确适用范围 |
| C2：mock 在 fetch 前鉴权失败 | 成立 | OpenAI/Groq 在 headers 加载 key；Bedrock 在 fetch 装饰器取得凭证；Vertex ADC 可独立取 token。§4.3 定义离线构造规则 |
| C3：multipart 精确匹配不稳定 | 成立 | `AX:aimux-provider-utils/src/multipart.rs:21` 使用当前纳秒时间构造 boundary。§4.3 按 MIME parts 规范化 |
| C4：配置缺少 env 引用 | 成立 | `AX:aimux-providers/src/provider.rs:437` 支持 env 引用；SDK compat 工厂固定 key。§3.3 新配置支持结构化 secret 引用 |
| C5：registry 丢失 list models 可达性 | 成立 | 现有 FFI 可对其 provider 句柄调用 `list_models`。新注册条目必须保留扩展；§3.4、§6 定义访问路径 |
| C6：catalogue/audit 元数据来源未定义 | 缺口成立 | `AX:aimux-providers/src/catalogue.rs:31` 当前依赖名称映射。§7 改为由宿主显式提供元数据（2026-10-13 修订：不设注册 sidecar，见 §7.2）；不采用模型身份反查 |
| C7：关闭 telemetry 破坏 affinity | 成立 | 草稿让 scope 随 dispatcher 消失，又让 affinity 从 scope 读 session。§3.5 解耦。2026-10-13 修订：不设 session affinity middleware，会话头由调用方按请求经 `headers` 传入（RFC-0019），与 telemetry 开关无关（§4.6） |
| C8：SessionInferer 依赖倒置 | 成立 | 当前 session 推断由 generate 入口调用；若接口移入 devtools，将违反目标依赖方向。2026-10-13 修订曾将 `SessionInferer` 暂留 `aimux`；RFC-0051 C5b 最终通过 `CallObserver::on_call_input`（直接接收 `CallInput::LanguageModel { options, settings }`）在不引入反向依赖的前提下将 `SessionInferer` 与 `SessionStore` 整体迁入 `aimux_devtools::devtools::SessionTracker`（RFC-0051 C6a 已迁入 `aimux-devtools`），`aimux` 仅透传 `OperationSettings.session_id`（§3.6） |
| F1：compat 透传展开顺序错误 | 成立 | `AI:@ai-sdk/openai-compatible/src/chat/openai-compatible-chat-language-model.ts:274–322` 中透传位于采样字段之后、消息与工具之前 |
| F2：object tracing 描述错误 | 成立 | SDK tracing 类型没有 object；`generate-object.ts:399` 直接 retry `doGenerate`。§3.5 明确增加 aimux object spans |
| F3：现有句柄表描述错误 | 成立 | `AX:aimux-ffi/src/lib.rs:97–158` 是 `HashMap<u64, HandleEntry>` 加递增 ID，且已有种类校验 |
| F4：body_overrides 覆盖面描述错误 | 成立 | 两条共享实现路径覆盖整个 OpenAI 家族和 Anthropic 家族，不是两个 provider。§4.1 如实登记删除影响 |
| I1：分期与 workspace 全绿冲突 | **blocker 成立** | workspace 包含 FFI 与三个工具；这些消费方仍引用被提前删除的符号。§9 改为完整依赖闭包切换 |
| I2：default_registry 依赖方向冲突 | **blocker 成立** | 草稿同时把 registry 定义在 `aimux`、把创建函数放在禁止依赖 `aimux` 的 providers。改为 `default_providers()` |
| I3：`Arc<Any + Sync>` 无法承载 stream | 成立 | `AX:aimux-core/src/result.rs:234` 的 stream 只要求 `Send`。§3.5 使用可按值取出的 `Box<dyn Any + Send>` |
| I4：audit 表无注入路径 | 成立 | 当前审计实现使用子串分支；新分层没有隐式访问厂商 descriptor 的通路。§3.6 增加显式 resolver |
| I5：会话 registry 无法产生 model_ref | 成立 | 草稿只有全局默认 provider 解析字符串。§3.4 的会话调用用显式 registry 解析模型，经结构化 ops `ModelRef`（`namespace` / `key` / `method` / `modelId`）记录可恢复引用（RFC-0048 §3 / §9 修订，因分隔符可配置、拼接字符串不可无损反解） |
| I6：telemetry 开关影响功能性上下文 | 成立 | 与 C7 同一根因，统一修复 |
| I7：离线回放遗漏鉴权和下载 | 成立 | `AI:ai/src/util/download/download.ts:39` 没有使用 provider 的 fetch。§3.4、§4.3 提供 operation 下载注入 |
| I8：FFI 擦除 registry 和厂商方法 | 成立 | `Arc<dyn Provider>` 无法访问 registry 的固有方法。§6 保留 registry 句柄变体和完整注册条目 |

这些缺陷的核心判断均成立；部分证据表述和建议修复并不成立，文末分别列出。

### 1.3 额外确认：录制和回放必须处于同一边界

`AI:@ai-sdk/amazon-bedrock/src/anthropic/amazon-bedrock-anthropic-fetch.ts:18`（Bedrock-Anthropic fetch）会转换错误响应，并将 AWS event-stream 转为 SSE。

因此，“helper 录到什么，leaf 就回放什么”不能成立。修订后：

- helper 负责逻辑请求上下文和响应处理。
- leaf 诊断记录协议装饰器内侧的请求和响应。
- replay leaf 返回该边界录得的数据。
- 上层协议转换器在真实请求和回放时各执行一次。

---

## 2. 目标分层

### 2.1 crate 依赖

```text
aimux-provider                         V4 规范、模型类型、错误、AbortSignal
       ↑
aimux-provider-utils                   SSE 解码、helper、传输、设置解析、诊断、注册条目
       ↑
aimux-providers                        厂商工厂、模型实现、preset、catalogue 摄取

aimux → aimux-provider / aimux-provider-utils
  调用操作、registry、middleware、retry、telemetry、composite

aimux-devtools → aimux / aimux-provider-utils
  recording、replay、trace、audit、session store

FFI / Node / Python / tools
  组合以上各层；其余语言通过 C ABI
```

约束：

1. `aimux-provider` 不依赖其他 aimux crate，不包含 provider 配置、registry、录制或 retry。
2. SSE 解码位于 `aimux-provider-utils` 内部（`parse_json_event_stream.rs` 包住第三方 `sse-stream`），保留独立的 `SseError`，在 `response_handler.rs` 边界转换为共享错误（RFC-0044 L8）。
3. `aimux-providers` 不依赖 `aimux` 或 devtools。
4. `aimux` 不依赖具体厂商包。
5. devtools 不依赖厂商包；descriptor 和 metadata resolver 由宿主注入。
6. `aimux-core` 的代码按职责拆入上述目标 crate，不留下兼容 re-export。

### 2.2 各层职责

| 层 | 负责 |
|---|---|
| `aimux-provider` | V4 model/provider/middleware 契约，模态参数、结果、stream parts、共享错误 |
| `aimux-provider-utils` | SSE 解码、Fetch/WS、headers、Resolvable、load helpers、单次 HTTP helper、下载守卫、传输诊断、无运行时依赖的注册条目与 descriptor 类型 |
| `aimux-providers` | 工厂设置编译、私有 model config、协议转换、鉴权组合、厂商扩展、preset、外部 catalogue 摄取 |
| `aimux` | 用户操作、model resolution、prompt 标准化与下载、retry/timeout、registry/custom/wrap、telemetry、operation scope、组合模型 |
| `aimux-devtools` | 订阅事件形成录制、协议回放、trace middleware、缓存审计、会话聚合 |
| 宿主组装层 | 默认 registry、凭证配置、租户隔离、descriptor 注入、绑定外观、CLI/Web 行为 |

### 2.3 数据归属

| 数据 | 所在位置 |
|---|---|
| `provider`、`model_id` | model 的公开只读身份 |
| URL、key、project、API version、鉴权闭包 | 厂商私有 config |
| `max_retries`、timeout、并发及批处理策略、session | 用户操作选项或 operation 运行时 |
| V4 headers、abort、providerOptions | 从操作转换进入 V4 CallOptions |
| registry key、命名方法 | 字符串模型 ID（`key:model`）由 registry 解析，命名方法经注册条目的扩展取得；不设 resolution sidecar，不放进 V4 model trait |
| `package_id`、审计族、catalogue 关联 | descriptor 与宿主显式配置（§3.6、§7.2） |
| operation ID、seq、attempt、parent | operation runtime 与 task-local scope |
| 请求响应字节、帧、时间 | leaf 诊断事件 |
| 录制、trace、session 历史 | devtools |

---

## 3. 核心接口与执行契约

### 3.1 `aimux-provider`：V4 规范

错误类型继续使用 **`AiMuxError`**，不引入无收益的 `AiError` 改名。

```rust
#[async_trait]
pub trait LanguageModel: Send + Sync {
    fn specification_version(&self) -> &'static str {
        "v4"
    }

    fn provider(&self) -> &str;
    fn model_id(&self) -> &str;

    async fn supported_urls(&self)
        -> Result<SupportedUrls, AiMuxError>;

    async fn do_generate(
        &self,
        options: LanguageModelCallOptions,
    ) -> Result<LanguageModelGenerateResult, AiMuxError>;

    async fn do_stream(
        &self,
        options: LanguageModelCallOptions,
    ) -> Result<LanguageModelStreamResult, AiMuxError>;
}
```

`LanguageModelCallOptions` 与本地 V4 对齐，包含 prompt、采样参数、response format、reasoning、tools、tool choice、raw chunks、headers、abort、providerOptions。

不包含：

- retry 或 timeout；
- session、call ID、recording context；
- registry 引用；
- `body_overrides`；
- catalogue 或审计元数据。

其他模态同样拆分用户操作参数与 V4 参数。批大小、并发度、用户超时等不得因复用一个 serde struct 而泄漏给 provider。

```rust
pub trait Provider: Send + Sync {
    fn specification_version(&self) -> &'static str {
        "v4"
    }

    fn language_model(&self, id: &str)
        -> Result<Arc<dyn LanguageModel>, AiMuxError>;

    fn embedding_model(&self, id: &str)
        -> Result<Arc<dyn EmbeddingModel>, AiMuxError>;

    fn image_model(&self, id: &str)
        -> Result<Arc<dyn ImageModel>, AiMuxError>;

    fn transcription_model(&self, id: &str)
        -> Option<Result<Arc<dyn TranscriptionModel>, AiMuxError>>;

    fn speech_model(&self, id: &str)
        -> Option<Result<Arc<dyn SpeechModel>, AiMuxError>>;

    fn reranking_model(&self, id: &str)
        -> Option<Result<Arc<dyn RerankingModel>, AiMuxError>>;

    fn files(&self) -> Option<Arc<dyn Files>>;
    fn skills(&self) -> Option<Arc<dyn Skills>>;

    // 明确的扩展，不冒充 ProviderV4 成员。
    fn video_model(&self, id: &str)
        -> Option<Result<Arc<dyn VideoModel>, AiMuxError>>;

    fn search_model(&self, id: &str)
        -> Option<Result<Arc<dyn SearchModel>, AiMuxError>>;
}
```

可选方法默认返回 `None`；必选工厂对于不支持的模态返回带正确 `model_type` 的 `NoSuchModel`。不能把凭证、设置错误降格成 `NoSuchModel`。

实时转写区分能力缺失与执行失败：

```rust
fn do_stream<'a>(
    &'a self,
    options: TranscriptionStreamOptions,
) -> Option<BoxFuture<'a, Result<TranscriptionStreamResult, AiMuxError>>> {
    None
}
```

没有该方法的模型（如 Groq、Mistral）返回 `None`，`stream_transcribe` 在任何 I/O 之前报 `UnsupportedFunctionality`，文案同上游 `The {provider} model "{modelId}" does not support streaming transcription.`（`ai@7.0.127 src/transcribe/stream-transcribe.ts:125-138`；方法可选见 `@ai-sdk/provider@4.0.22 src/transcription-model/v4/transcription-model-v4.ts:44-46`）。有该方法的模型返回 `Some`，不能流式的模型 ID 等失败由返回的 future 报告，同上游各厂商 `doStream` 内的检查。

语音结果 `SpeechResult.usage: Option<JsonObject>` 同上游 `SpeechModelV4Result.usage?: JSONObject`（`@ai-sdk/provider@4.0.22 src/speech-model/v4/speech-model-v4-result.ts:23-27`），按厂商原样保存用量，不归一化为 token 计数。Google 在响应带 `usageMetadata` 时原样传出（`@ai-sdk/google@4.0.87 src/google-speech-model.ts:356-358`），未报告或为 `null` 时为 `None`；其他厂商不报告用量。speech 结束事件上的 usage（`ai@7.0.127 src/generate-speech/generate-speech.ts:245`）属于 telemetry 接入，尚未完成。

决策模型即上游 `DecisionModelV4`（`@ai-sdk/provider@4.0.22 src/decision-model/v4/decision-model-v4.ts:6-16`）：`DecisionModel` 只有 `specification_version`、`provider`、`model_id`、`supported_question_types` 与 `do_decide`，call options、题目、答案与结果的形态同 `decision-model-v4-call-options.ts:7-14`、`decision-model-v4-result.ts:7-56`。`decide` 同 `ai@7.0.128 src/decide/decide.ts:76-185`：校验输入，I/O 前拒绝不支持的题型（`DecisionUnsupportedQuestionTypeError` 的文案），按 `maxRetries`（缺省 2）重试，重试后用 `validate-decision.ts` 的规则校验答案，补全 usage 合计与 response 时间、模型。ProviderV4（`provider-v4.ts:13`）没有决策方法，上游 registry 通过扩展读取 `decisionModel ?? evaluationModel`（`ai@7.0.128 src/registry/provider-registry.ts:447-461`）；aimux 的 `Provider::decision_model` 是可选方法，缺省 `None`，registry 与 custom provider 报 `NoSuchModel`（`decisionModel`）。上游 deprecated 的 `evaluationModel`、`doEvaluate` 等别名不移植（D31）。aimux 已有的扩展不另设结构：图片、typed choice value、运行时协议放在 `providerOptions`，概率来源、confidence、弃答与 latency 放在 `providerMetadata`；模型不带能力结构，录制也不存能力快照。JSON 同公共 JSON 规则：选项、结果与模型描述 camelCase（`maxRetries`、`rounding.probabilityDecimals`、`{specificationVersion, provider, modelId, supportedQuestionTypes}`），`DecideResult.usage` 的未知计数省略（`decision-result.ts:27-31` 为 `undefined`）；provider 命名空间里 aimux 自己解析的参数与元数据也是 camelCase（`images[].mediaType`、`choiceValues`、`safetyIdentifier`、`probabilitySource`、`latencyMs`），原样转发给运行时的参数保持运行时的字段名。OpenAI 原生 Decisions、TypeSafe 与本地运行时是 aimux 扩展；上游 OpenAI、Google、Anthropic 的 `evaluationModel` 用语言模型结构化输出（`@ai-sdk/provider-utils@5.0.55 src/decision-language-model.ts`），aimux 对应 `DecisionLanguageModel`：`google:`、`anthropic:` 的 `decision_model` 即此适配器（`"{name}.evaluation"`），`openai:` 的 `decision_model` 走原生 Decisions，适配器另由 `OpenAIProvider::evaluation` 提供。

Realtime、SpeechTranslation、Batch 的具体能力不在本文交付范围；不注册空实现，不宣称已支持。

### 3.2 provider-utils：传输、设置与诊断

```rust
pub struct FetchRequest {
    pub method: Method,
    pub url: Url,
    pub headers: Headers,
    pub body: Bytes,
    pub signal: Option<AbortSignal>,
}

pub struct FetchResponse {
    pub status: StatusCode,
    pub headers: Headers,
    pub url: Url,
    pub body: BoxStream<'static, Result<Bytes, FetchError>>,
}

#[async_trait]
pub trait Fetch: Send + Sync + 'static {
    async fn fetch(
        &self,
        request: FetchRequest,
    ) -> Result<FetchResponse, FetchError>;
}

pub type FetchFunction = Arc<dyn Fetch>;
```

关键规则：

- multipart 在 helper 内编码成字节，签名处理最终发送字节。
- 重定向由 helper 逐跳处理，transport（含注入的 `Fetch`）不跟随重定向、原样返回 `3xx`。普通 API 调用跟随所有重定向（同上游 `postToApi` 在 fetch 默认 `redirect: "follow"` 下的行为，provider-utils@5.0.53 `post-to-api.ts:98-107`）；一旦离开请求的 origin，只保留 `User-Agent`，其余请求头全部丢弃，并以 `RequestCredentials::Omit` 通知 transport（同 `fetch-with-validated-redirects.ts:195-206`），请求头与 fetch 装饰器注入的凭证都不会到达另一个 origin；每一跳重新经过请求的 `Fetch`，签名装饰器对实际发送的 URL 重新签名。校验下载（D26）沿用逐跳校验、pin 与离开 credentialed origin 后剥离调用方头的规则。
- 默认 HTTP client 按 Tokio runtime 分片，保留现有连接池生命周期约束。
- `settings.fetch == None` 时，每次请求读取当前默认 leaf；不在工厂创建时冻结全局 fetch。
- WebSocket 使用独立 connector（`TungsteniteConnector::new(ProxyConfig)`）；未注入 connector 时，连接时读取默认 HTTP leaf 的 `ProxyConfig`。
- 代理与 TLS 设置属于 transport 实例，不保留初始化时机敏感的 `init_proxy`。
- 30 秒非流式 whole-response 上限留在 helper，覆盖注入 fetch 后的完整响应处理；streaming 不套用该上限。
- helper 不执行完整 model operation 的 retry。

设置解析按包定义，不把动态 key、动态 headers 或 body-transform hook 作为所有 provider 的通用设置。OpenAI、Anthropic、Google 的 key 是固定字符串，headers 是固定 map；自定义传输使用 `fetch`。OpenAI-compatible 包保留上游的 `transformRequestBody` 对应 hook。工具层的 `Resolvable<T>` 仅用于实际暴露该类型的设置：

```rust
pub enum Resolvable<T> {
    Value(T),
    Fn(Arc<dyn Fn() -> Result<T, AiMuxError> + Send + Sync>),
    AsyncFn(
        Arc<dyn Fn() -> BoxFuture<'static, Result<T, AiMuxError>>
            + Send + Sync>
    ),
    Future(Shared<BoxFuture<'static, Result<T, AiMuxError>>>),
}
```

`Future` 表示一次 Promise 值；`AsyncFn` 表示每次重新求值。两者不能混为一谈。`Shared` 所需的 Clone/Send 约束落实在类型定义和构造器中。

Headers 采用大小写不敏感的覆盖语义（有意差异，见 §5：上游 `combineHeaders` 合并时大小写敏感，`normalizeHeaders` 之后才转小写并丢弃 undefined，见 `@ai-sdk/provider-utils` 5.0.53 `combine-headers.ts:1-11`、`normalize-headers.ts:8-38`；因此上游 `{a: undefined}` 不会删除先前的 `A`）：

1. 名称统一小写；
2. 后者覆盖前者；
3. 合并后删除值为 `None` 的字段；
4. 使用覆盖插入，不使用 append 制造重复凭证头；
5. provider headers、调用 headers、auth fetch 的执行顺序逐包对齐。

`load_api_key(Some(s), ...)` 原样返回 `s`，包括空串；仅 `None` 才读取 env。缺失 key 返回 `LoadApiKey`，缺失其他必需设置返回 `LoadSetting`。

**传输观测边界：**

```text
helper：设置逻辑请求范围
  → 协议转换 fetch
  → 鉴权／签名 fetch
  → observed leaf
  → 用户注入 fetch 或默认 HTTP leaf
```

厂商工厂通过 provider-utils 的统一构造器包装 leaf，再组合其协议和鉴权装饰器。下载、catalogue、模型列表也使用相同构造器。不得在 helper 和 leaf 各记录一份、随后把两份当成同一 exchange。

leaf 事件包括：

```text
RequestStarted
ResponseHead
BodyChunk
ExchangeFinished(Completed | Aborted | Failed)
```

请求开始时捕获 scope。响应流持有 exchange guard；EOF、错误、取消、Drop 必须且只能产生一次终结事件。

这记录的是**传给用户 fetch 的边界数据**。用户自定义 fetch 内部若再次改写请求或自行联网，aimux 无法自动观察其内部网络；文档不得把该边界记录宣传为任意自定义 fetch 的物理线上字节。

### 3.3 厂商工厂、默认实例与配置文件

```rust
pub fn create_openai(
    settings: OpenAIProviderSettings,
) -> Result<OpenAIProvider, AiMuxError>;

pub fn openai() -> &'static OpenAIProvider;
```

具体 provider 暴露 `.call()`、`.chat()`、`.responses()` 和实际支持的模态方法。OpenAI 默认 LM 为 Responses；xAI、Hugging Face 按本地源码只提供 Responses LM，不提供 `.chat()`；两者既有的 Chat Completions 实现随切换删除，不保留为 trait 之外的扩展入口（相对 master 的能力变化，记入 CHANGELOG；仍需该端点的调用方用 `create_openai_compatible` 指向对应 base URL）。

config 只对该包及明确的 `internal` 复用接口开放。不得提供公开 config getter。

| 包 | 工厂阶段 | 取模型阶段 | 请求阶段 |
|---|---|---|---|
| OpenAI | 解析、校验 base URL；确定 name | 选择 chat/responses 等实现 | headers 中加载 key |
| Azure | 检查 apiKey/tokenProvider 冲突 | 选择 endpoint 实现 | 按 URL 路径需要解析 resource；token fetch 注入 Authorization |
| Anthropic | base URL 与互斥鉴权检查 | 构造 Messages model | 求值 key/token 与 headers |
| Google | base URL 等工厂设置 | 构造对应模型 | 求值 key |
| Vertex | 解析 express key 等设置 | 构造所需 project/location/base URL，可能失败 | ADC headers 或 express fetch |
| Bedrock | 选择 API key/SigV4 组合 | 构造对应模型 | region、凭证、签名及惰性 URL |
| Anthropic-AWS | 校验显式 base URL；无 base URL 时校验显式 region | 构造 Messages model | region（设置或 `AWS_REGION`，无默认值）与惰性 URL；必填 workspace id（设置或 `ANTHROPIC_AWS_WORKSPACE_ID`）；未给 auth 时 `ANTHROPIC_AWS_API_KEY` 非空走 `x-api-key`，否则用 `AWS_*` 凭证 SigV4（aws4fetch 规则）。上游在工厂阶段读 key、取模型阶段算 base URL，aimux 统一推迟到请求阶段，默认实例不读环境 |
| Groq/DeepSeek 等 | 包内 base URL 规则 | 独立模型实现 | headers 懒加载 key |
| openai-compatible | 固定 apiKey、headers、queryParams | 按 name 构造模型 | 使用固定配置 |
| aimux preset | 固定声明式适配设置 | 构造 compat 内部模型 | 懒加载 key 与必要模板设置 |

默认实例是明确的 Rust 适配：取得默认 provider 本身不 panic、不读取会失败的配置；需要解析时返回正常错误。显式 `create_xxx` 维持该包工厂的错误时机。

C ABI 区分 `aimux_default_provider(package)` 与 `aimux_create_provider(package, settings)`，不得声称二者错误时机完全一致。

**配置文件：**

```json
{
  "providers": {
    "work": {
      "package": "openai-compatible",
      "settings": {
        "name": "work",
        "baseURL": "https://example.invalid/v1",
        "apiKey": { "env": "WORK_API_KEY" }
      }
    }
  }
}
```

`providers_from_config()` 是纯组装函数，不修改全局 registry。

配置层仅在 descriptor 标记的 credential 字段支持结构化 env 引用：

- 先解析引用，再交给正常工厂；
- 对 compat，解析结果在工厂创建时固定；
- 原生 provider 未显式提供 key 时，仍按包规则在请求时读取默认 env；
- 不保留旧的字符串前缀语法；
- 不把 env 来源、解析后的凭证或完整 settings 写入录制。

preset 输入新增 `auth`、能力设置和显式模板参数声明。模板统一采用一种语法，每个参数明确 `setting`、`env` 与校验规则；不能从 `${region}`、`<branch-host>` 等旧文本猜环境变量名。

### 3.4 registry、扩展能力和 model resolution

`aimux-provider-utils` 定义中性的配置凭据与静态包描述类型（不依赖 `ProviderRegistry`）：

- `StringOrEnv`（`Literal(String)` 或 `Env(EnvVarRef)`，`EnvVarRef` 带脱敏 `Debug` 并在序列化形状上使用 `ordered-untagged`）；
- `PackageDescriptor`（包含 `PackageKind`、`PackageAuthKind`、`ModalityKind`、`LanguageApi`（`#[non_exhaustive]`）、`SettingFieldSpec` 与 `TemplateParamDescriptor`，通过 `default_method`、`capabilities`、`language_apis` 与配置字段描述各包元数据）。

与上游 AI SDK 一致的 `chat` / `responses` / `completion` / `messages` 子协议分发收敛在 `aimux_core::provider::Provider::language_model_with_api(&self, api: LanguageApi, id: &str)`（默认返回 `None`；不在核心 crate 外再包一层 `ProviderRegistration` 包装类型），由包含多语言端点的原生厂商与 `WrappedProvider` 透传/包装实现；`CustomProvider` 保留 `CustomProviderOptions` 原有字段不引入破坏性字段，并通过 `CustomProvider::with_language_api_models` / `CustomProvider::with_language_api_model` 显式登记（不回退到 fallback）。

`aimux-providers` 提供纯配置组装与静态元数据查询（不依赖 `aimux`）：

```rust
// aimux-providers：不依赖 aimux
pub fn package_descriptors() -> Vec<PackageDescriptor>;
pub fn package_descriptor(id: &str) -> Option<PackageDescriptor>;

pub fn providers_from_config(
    document: &ProviderConfigDocument,
) -> Result<BTreeMap<String, Arc<dyn Provider>>, AiMuxError>;

pub fn providers_from_config_with_policy(
    document: &ProviderConfigDocument,
    policy: &EnvLookupPolicy,
) -> Result<BTreeMap<String, Arc<dyn Provider>>, AiMuxError>;
```

`aimux_core::provider_registry::ProviderRegistry` 内部以 `std::sync::RwLock<BTreeMap<String, Arc<dyn Provider>>>` 保存注册条目，同时支持：

- 只读查询与解析：`provider`、`provider_ids`、`contains_provider`、`len`、`is_empty`、`separator`、`language_model_with_api`，以及标准模态模型解析；
- 原地更新：`register`、`unregister`、`extend_providers`、`replace_providers`、`update_providers`；
- 派生新注册表：`with_provider`、`without_provider`、`with_providers`、`with_replaced_providers`、`with_updated_providers`。

registry 默认用 `:` 分隔，在第一个分隔符处分割；model ID 的剩余内容原样传递。方法不编码进字符串 ID，也不靠注册 `openai.chat` 等自动别名反解。

模型引用与上游一致：操作接收字符串模型 ID 或模型实例，不另设 `LanguageModelRef`、`ResolvedModel` 或结构化 registry 引用类型（2026-10-13 修订）；在 FFI/ops 控制层，仅 `provider.model` 与 `model.resolve` 的显式 `ModelRef`（`method` 支持标准模态及 `"chat"` / `"responses"` / `"completion"` / `"messages"`）与 `registry.fromConfig` / `registry.list` / `registry.update` 消费上述能力。因此：

- 会话调用用显式 registry 把字符串 ID 解析为模型实例，无需修改进程默认 provider；
- 厂商子协议入口经 `Provider::language_model_with_api(LanguageApi::..., id)` 或 `ProviderRegistry::language_model_with_api(LanguageApi::..., id)` 取得模型实例；
- resolution 只返回模型，不附带来源 sidecar；
- 任意直接传入的模型不会被猜出引用或 package。

`WrappedProvider` 同时透传/包装 `language_model_with_api` 返回的模型，并保留 `discovery`、`files` 与 `skills`。

`custom_provider` 支持标准模态映射、files/skills 和 fallback。discovery 扩展按上游 files/skills 的方式转发（`ai@7.0.127 src/registry/custom-provider.ts:268-283`）：先用配置的 `discovery`，否则用 fallback provider 的 `discovery()`。通过 `with_language_api_models` / `with_language_api_model` 登记的子协议模型必须显式提供；不能默默穿透到不相关的 fallback 模型。

**下载：**

用户操作提供 `DownloadFunction` 或等价 operation service。默认实现调用受控下载 helper；offline replay 注入同一 ReplaySession 的下载 fetch。

下载发生在 operation scope 内，可以先于 model attempt；其 exchange 以 `phase=prepare` 归属 operation，不伪造一个模型调用序号。

### 3.5 调用运行时、Telemetry 与 scope

```rust
pub struct OperationRuntime {
    pub call_id: Arc<str>,
    pub session_id: Option<Arc<str>>,
    pub dispatcher: Arc<TelemetryDispatcher>,
    pub model_call_seq: AtomicU64,
    pub capture_policy: CapturePolicy,
}

pub struct DiagnosticScope {
    pub call_id: Arc<str>,
    pub session_id: Option<Arc<str>>,
    pub model_call_seq: Option<u64>,
    pub attempt: Option<u32>,
    pub parent: Option<ModelCallAttemptRef>,
    pub step_label: Option<Arc<str>>,
    pub model: Option<ModelInfo>,
    pub capture_policy: CapturePolicy,
}
```

OperationRuntime 放在 `aimux`；传输可见的 scope 放在 provider-utils。provider-utils 不持有 dispatcher。

调用顺序：

```text
建立 operation runtime 和 scope
解析显式 session；必要时调用 SessionInferer
解析 model；标准化 prompt；按 supportedUrls 下载
分配本次逻辑 model_call_seq
通知 logical model call start

retry {
    增加 attempt
    建立本次 attempt scope                 始终执行
    开启 attempt tracing span              telemetry 开启时
    组合 executeLanguageModelCall wrappers
    执行 middleware → model
}

通知 logical model call end
完成 operation；流式操作在流终结或取消时完成
```

LM 的 start/end 是逻辑调用事件，retry 内的 attempt spans 与传输事件逐次产生。这与 `AI:ai/src/generate-text/generate-text.ts:1024` 的基本顺序一致。

**关闭观测：**

| 能力 | `telemetry.is_enabled=false` |
|---|---|
| call ID、session、seq、父子关系 | 仍建立 |
| session 推断 | 未挂载 devtools 观察者时不执行（RFC-0051 C5b 修订；`aimux-ops` 按 `Owner` 挂载，绑定语义不变） |
| retry、timeout、abort、下载 | 仍执行 |
| Telemetry callback、tracing span | 不发布 |
| recorder、session store、依赖该 operation 的 trace | 不采集 |
| 正常错误日志 | 不因此失效 |

`record_inputs=false`、`record_outputs=false` 必须传播到 recorder 和 trace 的捕获策略。不得关闭高层输入记录后，又从 HTTP body 偷录同一输入。

Telemetry 保留当前采用范围的生命周期回调、object callbacks、embed/rerank callbacks、`execute_language_model_call`、`execute_tool`。callback 通过并发 future 集合通知，等待完成并吞掉通知错误；执行 wrapper 的错误仍影响执行结果。

不实现 `onStepFinish` 的 deprecated 转发。`decide` 的 onStart / onEnd 回调与 tracing span（`ai@7.0.128 src/decide/decide.ts:95-190`）随本节的 op / attempt 事件一起接通（§9.1 已知差距），不先列出永远不产生的事件。

对象生成跟随上游（2026-10-13 修订）：上游 `generateObject` / `streamObject` 已标 `@deprecated`，改用 `generateText` / `streamText` 的 `output` 设置（ai 7.0.127 `A/generate-object/generate-object.ts:120`、`A/generate-object/stream-object.ts:190`）。aimux 的 `generate_object` 是 `generate_text` 加 `output` 的 deprecated 包装，走同一个 generate operation span、retry 内的 `LanguageModelCall` attempt span 和 scope，不另设 `GenerateObject` / `StreamObject` span；没有 `stream_object`，流式对象输出用 `stream_text` 的 `output`。原先的“对象生成采用 aimux 扩展”（独立 span、scope 与 object callback）撤销。

非 LM 模态增加 `ModelCall { modality }` attempt span。不能把 SDK 的 operation 级 embed span描述为天然的逐 attempt span。（基线 ai 7.0.122 没有 speech / transcription 的 tracing；7.0.127 起上游增加了 generateSpeech / transcribe / streamTranscribe 的 tracing 类型与回调，见 `telemetry/tracing-channel.ts:12-14`，升级基线时重新核对哪些仍属 aimux 扩展。）

**流结果所有权：**

```rust
pub struct ModelCallOutput(Box<dyn Any + Send>);
pub type OpaqueCall<'a> =
    BoxFuture<'a, Result<ModelCallOutput, AiMuxError>>;
```

仅 ai 层构造、读取和消费该容器。integration 包装执行并透传结果。span 结束时同步发布只读结果视图，随后通过 `Box::downcast` 取回所有权。

stream 本身不要求 `Sync`，也不交给订阅者 clone。`StreamOpened` 表示模型已经返回流；operation 完成仍等待 pump 的终结事件。

内部 spawn 必须同时传播 operation runtime 和 diagnostic scope；返回的 stream、WS session、传输 body 另持有自己的关联与终结 guard，不依赖未来 poll 所在线程的 task-local。

### 3.6 middleware、devtools 与元数据注入

LM middleware 同时取得 `do_generate` 和 `do_stream`。`override_supported_urls` 为异步可选结果，支持模拟流式等跨方向 wrapper。

```rust
pub struct TraceOptions {
    pub store: Arc<dyn TraceStore>,
    pub scope: Option<String>,
    pub audit_family: Option<AuditFamily>,
    pub metadata_resolver: Option<Arc<dyn AuditMetadataResolver>>,
}
```

审计族选择顺序：

1. 显式 `TraceOptions.audit_family`；
2. 注入 descriptor 索引中的唯一精确匹配；
3. `Unknown`。

Unknown 不冒充 OpenAI，不输出需要厂商规则才能成立的结论。

工具与绑定初始化时，用 providers 导出的 descriptors 构造 devtools metadata index，并传给 trace middleware。纯 Rust 用户可以显式注入；不注入也能执行普通 trace，但未知模型没有厂商专用 verdict。

session 归组与 opt-in 前缀推断（`SessionStore` + `SessionInferer`）由 `aimux_devtools::devtools::SessionTracker`（RFC-0051 C6a 已迁入 `aimux-devtools`）通过 `CallObserver::on_call_input` 统一执行，不再由 `generate` 入口直接调用；`aimux` 仅在 `OperationSettings.session_id` 中原样透传显式会话 ID，不抽象为 trait，不保留全局注册接口或 `AIMUX_SESSION_INFER` 环境变量（RFC-0051 C5b 修订，覆盖 2026-10-13 修订）。

---

## 4. 子系统设计与必须同步完成的改动

### 4.1 厂商、命名空间与请求体

| 子系统 | 目标行为 |
|---|---|
| 原生 OpenAI、Azure、compat | 分开模型实现；Azure 按 SDK 复用 OpenAI/DeepSeek 的 internal |
| Groq、DeepSeek | 独立模型类；删除共享 OpenAI converter 中全部 Groq 特判 |
| Google/Vertex | Vertex 复用 Google 实现，通过包内 config 控制差异，保留全部内容与 metadata |
| Vertex-Anthropic | 复用 Anthropic 模型；注入 endpoint/body transform、空 supportedUrls、结构化输出和 strict tool 限制 |
| Bedrock | 明确 Converse、Anthropic InvokeModel、Mantle 三条能力；不把 Anthropic-AWS 当作 Bedrock-Anthropic |
| Vertex 子路径 | 包含 anthropic、maas、xai；本地源码存在的子路径不能遗漏 |
| Anthropic-AWS | 保留 Claude Platform on AWS 的独立端点与签名服务名 |
| preset 与本地服务 | 运行时 descriptor 表，按名字创建；本地服务允许 `auth=none`；不继续使用 `XxxConfig(OpenAIConfig)` 薄包装 |
| Codex | 保留无状态刷新；401 映射 TokenExpired；宿主持久化和刷新后重建 provider |
| 单模态厂商 | 与其他包一样使用工厂、模态方法、helper 和 transport 注入 |

providerOptions 必须描述**查找、合并、回退、回写**，而非仅列出字符串数组：

| 实现 | 本期规则 |
|---|---|
| OpenAI chat | `openai` |
| OpenAI Responses/Azure Responses | 按包内 SDK 规则选择 `openai`/`azure`；保留当前跨包功能性 fallback |
| Anthropic | canonical `anthropic` 与包内首段规则得到的 custom key 合并；custom 优先；按 SDK 记录 custom key 使用情况 |
| Google/Vertex | 包内保留 Vertex 分支；依次读取 `googleVertex`、旧键 `vertex`，保留功能性的 `google` fallback；metadata 同时写 `googleVertex` 与 `vertex`（视频另写 `google-vertex`） |
| Bedrock | 读取 `amazonBedrock`，旧键 `bedrock` 兜底；metadata 同时写 `amazonBedrock` 与 `bedrock`；另外独立读取 `anthropic` 选项，二者不是同一条 fallback 链 |
| compat | `openaiCompatible` 与 name 的规范 camelCase key；优先级及未知字段透传按包定义 |
| aimux preset | 由 descriptor 明确命名空间，不通过宿主 registry alias 改变 |

SDK 为历史兼容保留的旧键照上游读取并回写：新键优先、旧键兜底地读取（Vertex 的 `vertex`、Bedrock 的 `bedrock`；compat 的 `openai-compatible` 读取时附 deprecated 告警），写 metadata 时新旧键都写（Vertex 写 `googleVertex` 与 `vertex`，视频另写 `google-vertex`；Bedrock 写 `amazonBedrock` 与 `bedrock`），与 `@ai-sdk/google`、`@ai-sdk/google-vertex`、`@ai-sdk/amazon-bedrock`、`@ai-sdk/openai-compatible` 一致。

**compat 请求体顺序：**

```text
model、user
→ 标准采样字段、response_format、stop、seed
→ 当前 provider namespace 的未知字段
→ reasoning_effort、verbosity
→ messages、tools、tool_choice
→ transformRequestBody
```

未知字段可以覆盖它之前的字段，包括采样参数；不能覆盖后面重新赋值的 messages/tools 等字段。

`errorStructure` 是 compat model config 的 internal 能力，不是 `createOpenAICompatible` settings。`metadataExtractor`、`convertUsage` 是独立闭包能力，不能拿一个 mergePatch 宣称全部覆盖。

**删除 body_overrides 的影响：**

现有 OpenAI 家族共享路径覆盖 preset、本地包装及多个原生 provider；Anthropic 路径也被 Anthropic-AWS、Vertex-Anthropic 复用。

删除意味着这些路径原有的通用调用级覆盖都消失。compat/preset 可使用明确的 providerOptions 透传；Anthropic 等原生包没有通用替代入口。

不新增保证适用于所有厂商的 body-patch fetch。将 body 修改放在签名后的 leaf 会使签名失效，并可能导致 `result.request.body` 与发送体不同。厂商需要的 body transform 必须处于明确、可验证的签名前协议位置。

### 4.2 内容、prompt、流与输出适配

以下项与身份和模型实现一起切换：

1. 删除 `Reasoning.signature`、tool call 的独立 `thought_signature` 等重复字段。厂商信息通过 V4 `provider_metadata` / `provider_options` 传递。
2. `response_messages` 不再枚举 Anthropic、Bedrock 等 namespace 提取 signature，而是无损转交内容块的 metadata。
3. 区分输入 prompt 的结构化 tool output 与 provider 返回的 JSON tool result；按各自 V4 类型建模，不保留 `result/output` 历史别名。
4. 保留图片、文件、reasoning、tool call/result、签名、item ID、preliminary/provider-executed 等字段的往返。
5. `openai_output` 不再固定读取 `provider_metadata.openai.logprobs`；输出转换可接收显式 metadata selector，由包 descriptor 或调用方提供。选择不明确时不得猜 namespace。
6. `supported_urls()` 接入 ai 层 prompt 标准化。支持直传的 URL 原样传递，其余经受控下载转换。
7. stream 继续逐 part 转发，不为 trace/replay 预先消费或收集整个流。
8. tool-call repair 继续是现有单步结果处理能力，不引入暂停操作的宿主会话协议。

Router/MoA 默认 `supported_urls={}`，让 ai 层先下载媒体，保证所有候选子模型可消费。不能声称可以简单计算任意正则表达式集合的交集；若以后允许更宽能力，必须是显式、可验证的共同支持策略。

首个 SSE error 的预读保留为已登记的产品差异：

- first-chunk timeout 的现有起算点在文档中明确；
- trace TTFT 从调用 `do_stream` **之前**计时；
- wire 首字节、模型首语义片段、用户首输出分别计时，不混成一个指标。

### 4.3 recording 与 mock replay

**录制 schema 3：**

```text
Recording {
  schema: 3,
  call_id,
  recorded_at,
  operation,
  target: {
    model_ref?,
    model?
  },
  session_id?,
  function_id?,
  capture_policy,

  input: Captured<OperationInputRecord>,

  model_calls: [{
    seq,
    attempt,
    parent?: { seq, attempt },
    step_label?,
    model: { provider, model_id }
  }],

  exchanges: [{
    exchange_id,
    phase: prepare | model | auxiliary,
    model_call?: { seq, attempt },
    exchange_index,
    boundary: transport_leaf,
    request: {
      method,
      url_redacted,
      semantic_query,
      headers_redacted,
      body
    },
    response?: {
      status,
      headers_redacted,
      body,
      chunks?
    },
    timing,
    outcome,
    truncated
  }],

  ws_sessions: [...],
  outcome: Captured<OperationOutcome>,
  complete,
  transport_closed,
  replayability: { mock, live, reasons }
}
```

`Captured<T>` 明确区分已采集、被策略禁止和因丢失而缺失。主动关闭输入记录不等于事件丢失。

不保存 provider settings、key 来源或可重建 config。

`target.model_ref` 是结构化 ops `ModelRef`（`{ namespace, key, method, modelId }`）；直接传入模型实例或组合多源句柄时缺省（RFC-0048 §3 / §9 修订：registry 分隔符可配置，拼接字符串无法无损还原；`modelCalls` 仅保留 `model: { provider, modelId }`，耗时与结果由各 `exchange.timing`/`terminal` 与操作 `outcome` 表达）。

**完成屏障：**

- operation 已终结；
- 内部 pump、child task、WS 等生产者已关闭；
- 已登记的 exchange/session 均终结；
- 必需控制事件没有丢失。

全部满足才标 `complete=true`。`do_stream` 返回流不能视为 operation 完成。

传输 guard 在异步任务、body 和 WS 生命周期中保活。退出、取消或丢失事件时落为 incomplete。保留 Ring、JSONL、flush、try_flush、stats；高吞吐事件队列溢出必须记 dropped/inconsistent，不能静默生成完整 fixture。

无 scope 的直接 model 调用、catalogue 抓取等默认不进入 operation 录制，只计 orphan 统计。宿主可显式建立辅助 operation scope；不偷偷生成无法关联的录制。

**可回放条件：**

完整录制并不自动可回放。body 截断、仅保留 digest、缺少关键输入、敏感字段不可恢复、未知传输转换、缺少离线构造方案，都必须体现在 `replayability.reasons`。

**离线构造契约：**

ReplaySession 提供 HTTP leaf、WS connector、下载能力、匹配状态与诊断。宿主组装层依据 descriptor 创建离线 provider：

| 鉴权 | 离线处理 |
|---|---|
| 普通 API key | 显式占位 key，避免读取真实 env |
| 无鉴权服务 | 使用 `auth=none` |
| Bedrock SigV4 | 注入静态假 credentials 和显式 region；签名算法正常执行 |
| Azure tokenProvider | 注入固定 token resolver；保留原鉴权模式 |
| Vertex ADC | 使用可注入的固定 token/headers 路径，绕过默认 ADC 获取器 |
| Vertex express | 仅在原目标本来使用 express 时注入占位 key |
| 其他动态认证 | descriptor 提供已验证的离线构造方案；没有方案则报告不可离线构造 |

不得让 auth 装饰器识别“inner 是 replay”后暗中关闭鉴权，也不得为了避开 ADC 将标准 Vertex 请求自动切成 express 请求。

离线组装必须同时替换：

- provider HTTP；
- WebSocket；
- ai 输入下载；
- provider 的输出下载、轮询；
- 可能独立联网的认证获取器。

缺少 fixture 必须返回 replay miss，禁止 fallback 到真实网络。自定义 provider 若绕过这些注入点，不纳入离线保证。

**匹配策略：**

```rust
pub enum ReplayMatcher {
    Exact,
    Sequential,
    Score,
    Prefix,
}
```

匹配先限定 ReplaySession 的目标分区、模态、方法、路由与模型，再比较内容；不依赖 `model.provider()` 与用户输入名相等。

- **Exact：**规范化请求精确匹配，作为协议验收默认值。
- **Sequential：**在已经选定的 scenario 内按 exchange 顺序消费，仍校验方法和路由；用于 poll、下载等状态流程。
- **Score：**对已支持的对话方言抽取 prompt；使用完整消息公共前缀、文本 LCP 和明确的弱评分项。零相关性不命中，平分稳定选择。
- **Prefix：**录制 prompt 必须是当前 prompt 的完整消息前缀，选择最长者。
- Web 的“继续对话”mock 明确使用 Score/Prefix；Node/Python 暴露同一 Rust 实现。
- 非对话模态和未知方言不假装支持 LCP，使用 Exact/Sequential。
- 一次匹配选择整个调用 scenario；retry、poll、WS 帧不各自跨录制随机匹配。

**规范化规则：**

| 内容 | 处理 |
|---|---|
| JSON | 对象键规范化；保留数组顺序、数字、null 与字段缺失的差异 |
| multipart | 解析 MIME；忽略 boundary；以字段名、重复字段顺序、filename、media type、内容摘要比较 |
| 鉴权 headers | 不参与内容匹配；脱敏后记录 |
| URL query | 保留影响语义的参数；敏感签名/token 参数移除或替换为明确占位，不直接删除所有 query |
| 签名时间、签名随机值 | 仅在鉴权位置排除 |
| 模型生成的临时 ID | 优先使用可注入的确定性生成器；必要时按已登记字段建立保持引用关系的符号映射 |
| tool-call ID、previous response ID、业务时间戳 | 默认保留，不按字段名一概删除 |
| 未登记的非确定字段 | Exact miss；不得宽泛删除任意 `id`、`timestamp` |

`Immediate` pacing 只表示不重放 chunk 间等待；不能声称单靠 replay leaf 跳过 ai 层 retry 退避。加速 retry 需要单独注入测试时钟。

### 4.4 live replay

```rust
pub async fn replay_live(
    recording: &Recording,
    target: ReplayLiveTarget,
    options: ReplayLiveOptions,
) -> Result<OperationResult, AiMuxError>;
```

`ReplayLiveTarget` 明确接收宿主 registry 或显式模型目标：

- 用宿主 registry 按结构化 `recording.target.model_ref`（校验 `namespace` 相等，按 `key`、`method`、`modelId` 精确解析）得到原 operation 的目标；
- 不使用 `model_calls[0]` 猜目标；
- 录制没有 `target.model_ref` 时（直接传入模型实例或组合句柄），要求调用方指定显式模型目标，因此 chat 不会被换成 Responses；
- composite 从宿主提供的组合定义解析，不从 child 列表反向恢复完整路由策略；
- 使用新的 call ID，默认创建新的 replay session，保存来源 call ID 供比较；
- 凭证只能来自当前宿主配置；
- operation 输入不完整时拒绝自动 live replay。

dry-run 保留，展示 operation、目标引用、脱敏输入概要及已录 exchange URL；不构造凭证、不请求网络。

### 4.5 retry、组合模型与状态操作

```rust
pub fn prepare_retries(
    max_retries: Option<u32>,
    abort: Option<AbortSignal>,
) -> PreparedRetries;
```

`PreparedRetries::retry<F, Fut, T>()` 保持泛型方法。默认 2 次重试，初始退避 2000ms、倍率 2；保留 Retry-After、jitter、abort 和错误历史。

不再从任何 model、provider settings、配置文件 provider 条目或录制 provider 信息读取 retry 默认值。

| 操作 | 重试边界 |
|---|---|
| text/object/embed/image 等模型操作 | ai 层包住一次模型调用 |
| `getAvailableModels` | 厂商扩展执行一次请求；需要重试时由 ai 层 discovery 操作包装 |
| files upload | 对齐本地 SDK `uploadFile`，不自动重试完整上传 |
| 异步 job | 跟随上游。start/status 模型：每次逻辑 start 铸造一个 idempotency-key（调用方在 headers 里给的优先），带同一个 key 重试 doStart；status 单独重试，每次 status 请求（含重试）与剩余的轮询预算竞争（ai 7.0.127 `A/generate-video/generate-video.ts:520-536`、`:576-625`）。submit 与 poll 都在 doGenerate 内的模型：与上游一样整体重试 doGenerate（`A/generate-image/generate-image.ts:206`、`A/transcribe/transcribe.ts:243`），因此可能重新 submit；包内只提交一次，轮询中的可重试错误在包内消化，以缩小这个窗口 |
| Codex refresh | 不自动重试旋转 refresh token |
| 已输出语义数据的 stream | 不重试整次生成、不切换备用模型 |

轮询设置通过操作参数或厂商 providerOptions 明确表达。删除 `VideoModel::poll_config()`。provider 内部安全阶段可以有局部、有界策略，但不得依赖 `aimux::retry` 或重新引入 provider 默认 `max_retries`。

Router/MoA 保留 `LanguageModel` 外观，但明确属于 `aimux::composite` 产品扩展：

```rust
pub struct CompositeChild {
    pub model: Arc<dyn LanguageModel>,
    pub max_retries: Option<u32>,
}
```

所有 child 调用经 `composite::child_call()`：

- 取得当前 operation runtime；
- 分配新的逻辑 seq；
- 继承 dispatcher、session、捕获策略和 abort；
- 记录 parent 的 seq 与 attempt；
- 执行 child 自己的 retry；
- 产生 child start/end、attempt spans 和传输关联。

MoA 并发 child 各有 scope；aggregator 重试不重跑已完成 references。组合最终失败包装为不可重试错误，同时保留 child 原始错误及历史。

结果通过 `provider_metadata.aimux.servedBy` 或同等结构记录实际服务模型。MoA 分开保存 references、aggregator 和总用量，不能把累计 usage 冒充 aggregator 的原始用量。

缓存审计挂在 child 模型；组合模型外层可做普通耗时 trace，但不套用某一厂商缓存规则。

### 4.6 catalogue、list models、session、日志与工具

**Catalogue：**

- 保留 capabilities、limits、cost、modalities 等数据。
- 外部数据 ID 到 package 的映射是摄取适配，不是旧 API 别名。
- 未知外部 ID 保留来源信息，不用 `replace('-', '_')` 猜 package。
- join 使用显式 package/model 关联；Azure deployment 等模型 ID 不等于 catalogue ID 时，宿主提供映射，不能自动猜测。
- 抓取通过 helper 与可选 fetch，不自建 reqwest client。

**List models：**

- 注册条目保留 discovery 扩展，registry 子条目、config 构造和 wrap 后均可访问。
- compat/preset 提供明确的 `/models` discovery 实现；本地服务按实际协议登记。
- descriptor 区分 `supported`、`unsupported`、端点/解析器种类。
- 提供方法不等于保证每个远端服务器实现 `/models`；远端 404 正常返回错误，不变成空列表。
- 不将完整 catalogue 塞入 runtime discovery 结果。

**Session：**

- session ID 来自显式参数或可选 inferer。
- 不设 session affinity middleware：会话头由调用方按请求经 `headers` 传入（RFC-0019），aimux 不自动注入（2026-10-13 修订）。
- SessionStore 消费 operation 事件，保存模型身份与字符串模型 ID（如有）。
- session 推断不得决定凭证、package 或 model resolution。

**日志：**

RFC-0014 的 `tracing` span 保留为统一事件的内建日志适配器。HTTP body 日志订阅传输诊断并执行脱敏，不再在旧 HTTP primitive 中维持另一套录制路径。`aimux_init_logging` 配置该适配器。

**CLI/Web：**

- 由 manifest 驱动 provider、方法、模态、env 和设置表单；删除各端手写 native 列表。
- CLI 使用 `--model key:model` 与 `--method chat|responses|...`。
- Web AgentDef 保存结构化目标引用；不再把 provider/model 字符串兼作连接配置。
- 每个会话使用显式 registry，KeyStore 按宿主 namespace 和 registry key 定位。
- base URL 覆盖创建新的 provider；不得继承原连接的 key、Authorization、token provider 或默认 env 凭证选择。
- 原录制 URL 只能作为展示或编辑提示，不能自动变成带凭证的请求目标。
- mock 使用同一 ReplaySession；不维护按用户输入名构造的 MockReplayModel map。
- 缓存 probe 使用 trace middleware 和显式 registry scope。

### 4.7 影响面地图 §3 的覆盖

下表是本文的交付覆盖，不是旧接口或数据迁移表。

| 影响面编号 | 本文落点 |
|---|---|
| S0-1、S0-4 | §4.5、§5、§9：retry、阶段重试、30 秒上限、peek、body override、Codex 文档同步修订 |
| S0-2、S0-3 | §4.1、§7：逐包身份和命名空间；不采用全局首段派生 |
| S1-1～S1-3 | §3.2：Fetch/WS、签名、headers、空 key、load helpers |
| S1-4 | §3.2、§3.5、§4.3：scope 与统一 leaf 诊断替代侵入式录制 |
| S1-5、S1-6 | §4.5、§4.1：调用级 retry；命名空间 helper 仅在适用的包内复用 |
| S2-1～S2-4 | §3.1、§3.4、§4.3：模型契约、参数拆分、无快照录制、字符串模型 ID 引用 |
| S2-5、S2-6 | §4.2：metadata 往返、typed tool output、supportedUrls 和下载 |
| S2-7、S2-8 | §3.1、§6：Provider、多模态、错误类型与所有消费方 |
| S3-1～S3-3 | §3.5、§4.5、§7：child retry、scope、实际子模型身份、审计位置 |
| S4-1～S4-7 | §3.3、§4.1、§4.5：工厂、原生模型、命名空间、Vertex、内部阶段、默认 Responses |
| S5-1、S5-2 | §4.3、§4.4：新 schema、协议回放、宿主解析目标；旧 schema 和重建路径删除 |
| S6-1 | §3.4：resolve、registry、custom、wrap、default provider |
| S7-1～S7-5 | §6：统一工厂、扩展分发、凭证、transport、错误；C 宿主回调另列范围 |
| S8-1～S8-6 | §6：统一生成链、宿主线程契约、只读身份、wire 类型 |
| S9-1～S9-5 | §4.4、§4.6：工具 registry、KeyStore、回放、base URL 凭证隔离、方法选择 |

---

## 5. Rust 适配与明确的产品差异

| 类别 | 差异 | 决策 |
|---|---|---|
| 语言适配 | 可调用 provider | Rust 使用 `.call()`；支持的绑定恢复调用语法 |
| 语言适配 | 可选方法 | `Option<Result<...>>` 或可选 future，区分能力缺失与执行失败 |
| 语言适配 | 同步/异步设置联合类型 | 仅在包的 settings 实际暴露时使用 `Resolvable<T>`；OpenAI、Anthropic、Google 的 key 是 `Option<String>`，headers 是固定 map，不是动态回调 |
| 语言适配 | WHATWG Request/Response | Rust FetchRequest/FetchResponse；请求体以 bytes 表达 |
| 语言适配 | AsyncLocalStorage | task-local 加显式 spawn/stream 生命周期传播 |
| 语言适配 | 泛型 telemetry wrapper | `Box<dyn Any + Send>` 擦除结果类型，保留所有权 |
| 语言适配 | 工厂抛异常 | `Result<_, AiMuxError>` |
| 产品选择 | 不可失败的默认 provider 访问 | 延后失败配置的解析；显式工厂仍返回 Result |
| 产品选择 | headers 合并大小写不敏感 | 名称先转小写再按后者覆盖，`None` 删除同名头；上游 `combineHeaders` 按原样合并、`normalizeHeaders` 之后才转小写（`@ai-sdk/provider-utils` 5.0.53 `combine-headers.ts:1-11`、`normalize-headers.ts:8-38`），`{a: undefined}` 不删除先前的 `A`（§3.3） |
| 语言适配 | 全局 fetch | Rust 没有 `globalThis.fetch`：代理属于 transport 实例（`ReqwestFetch::new(ProxyConfig)` 作为 provider 的 `fetch`）；未给 `fetch` 的 provider 每次请求读取进程默认 transport，`set_default_transport` 替换它，内建 WebSocket connector 与下载跳共用其代理设置（§3.3） |
| 产品选择 | 默认字符串模型 | 绑定/工具安装本地 registry；不隐式请求 Vercel Gateway |
| 产品选择 | 观测范围 | 为 object 和非 LM 模态增加 operation/attempt 事件 |
| 产品选择 | telemetry 关闭 | 关闭观测，保留功能性 scope；未挂载 devtools 时不执行 session 归组/推断（RFC-0051 C5b） |
| 产品选择 | recording/replay/audit/session | devtools 能力，不进入 model trait |
| 产品选择 | preset 数量与构建 | 单 crate 内嵌 registry，运行时解析成 descriptor 表；没有逐厂商的 Rust 函数，按名字创建 |
| 产品选择 | preset 能力配置 | `max_tokens_key`、`supports_*` 等仅为显式 preset 适配，不冒充 SDK compat settings |
| 产品选择 | preset key | 请求时懒加载；不同于通用 compat 的固定 key |
| 产品选择 | 配置 secret 引用 | 配置解析层支持结构化 env 引用 |
| 产品选择 | discovery/search/composite | aimux 扩展，有独立 descriptor 和测试 |
| 产品选择 | retry 细节 | 保留 jitter、Retry-After 处理和既定错误历史 |
| 产品选择 | helper 超时 | 非流式 30 秒上限，与注入 fetch 无关 |
| 产品选择 | API 请求的 redirect | 默认跟随，同上游 `postToApi`（provider-utils@5.0.55 `post-to-api.ts:98-107`）；离开请求的 origin 后只保留 `User-Agent`，transport 收到 `RequestCredentials::Omit`，跳回原 origin 也不恢复；最多 10 跳。比上游严：fetch 规范跨 origin 只去掉 `Authorization`、最多 20 跳（`fetch-with-validated-redirects.ts:89-92`）。与 RFC-0040 §3.2 原文“默认不跟随 redirect”不同，该节已加修订说明（#253） |
| 产品选择 | SSE 预读 | 保留首事件错误预读，明确计时影响 |
| 产品选择 | 视频多批的 idempotency-key | 调用方给 key 时，多批按批次派生 `<key>:batch:<i>`，单批保持原键；上游每个批次的 doStart 带同一个调用方 key（ai 7.0.127 `A/generate-video/generate-video.ts:338-372`、`:520-536`），provider 可能据此把几个批次去重成一个任务 |
| 尚未对齐 | 流中途重试 | 上游 `streamText` 有 `streamRetries`（不设时不重试；设为 n 时流中途的 provider error 最多重新调用模型 n 次，`onError` 也可请求重试，见 ai 7.0.127 `A/generate-text/stream-text.ts:374`、`:1948-1953`、`:2495-2665`）。aimux 待实现，现状与不设时相同：流返回后不重试（RFC-0031 §8.3；§9.1 已知差距） |
| 产品选择 | 首块超时的起点 | 上游在 provider 响应流开始时才开始计 chunk 超时（`A/generate-text/stream-text.ts:2228-2243`、`:2671`）；aimux 的 provider 在 `do_stream` 内预读首个 SSE 事件，所以 `first_chunk_ms` 在 operation 开始时计时，覆盖请求建立。保留这一差异：provider 等到首个 SSE 事件才从 `do_stream` 返回，若计时推迟到响应流开始，返回 200 之后一直不发数据的流就没有时间上限（RFC-0031 §8.1、§8.3；§9.1 已知差距） |
| 产品选择 | `repair_tool_call` 操作超时承载 | 上游 `ai@7.0.127`（`generate-text/generate-text.ts:628-632, 1088`、`stream-text.ts:860-866, 2425`、`stream-language-model-call.ts:695-703`）通过 `mergeAbortSignals` 将 `totalMs` / `stepMs` 合并进传入 `parseToolCall` 的 `abortSignal`，超时走取消路径并可在流上发出 `abort` part；aimux 通过 `OperationTimeout` 对 `parse_tool_call`（含 `repair_tool_call`）强制执行 `total_ms` / `step_ms`，超时返回 `Err(AiMuxError::Timeout)` 而非并入 `AbortSignal` / 产出流内 `abort` part（RFC-0042 §8.2、RFC-0035 §7） |
| 产品选择 | core 工具循环 | 保持单步，不引入 agent loop |
| 结构差异 | 流式工具调用累积 | 上游 `@ai-sdk/provider-utils` 把 tracker 作为独立模块导出；aimux 没有 tracker 类型，OpenAI chat 一族（openai、openai-compatible、DeepSeek、Groq、Mistral）的流 Transformer 以 crate 内部的 `ChatToolCalls` 字段保存进行中的调用，各厂商的类型规则作为数据传入（RFC-0042 T2、§4）。关联行为等于 provider-utils 5.0.55 基线：上游 tracker 的测试用例改为驱动真实的 chat 流（`aimux-providers/tests/chat_tool_calls_test.rs`） |
| 结构差异 | 托管变体对协议包请求的改写 | 上游的托管变体把 `buildRequestUrl`、`transformRequestBody` 回调交给协议包（google-vertex 的 Claude 交给 `AnthropicMessagesLanguageModel`，MaaS、xAI 交给 `createOpenAICompatible`）；aimux 写成协议目录里的封闭枚举（`anthropic/request_rewrite.rs` 的 `AnthropicRequestUrl`、`AnthropicBodyRewrite`，`openai_compatible/request_rewrite.rs` 的 `CompatibleBodyRewrite`），托管变体只选一个变体，配置可以打印和比较。请求和上游相同；用户在公开设置里传的 `transform_request_body` 回调保留，在枚举的改写之后运行（RFC-0046 §3.5） |
| 不采用 | workflow 模型序列化 | 不用于录制或重建 |
| 不采用 | 历史版本和 deprecated 兼容 | 不实现 V2/V3 适配、旧方法转发、旧录制读取；旧 namespace 键不在此列，照上游读取并双写（§4.1） |
| 上游对齐 | Decision | `DecisionModelV4` 与 `decide`；aimux 扩展进 `providerOptions` / `providerMetadata`，无能力结构；不支持决策的 provider 返回 `None`；deprecated evaluation 别名不移植（§3.1） |
| 本期范围外 | Realtime/SpeechTranslation/Batch 等完整链路 | 不注册虚假能力；后续需完整接通操作与观测 |
| ABI 范围外 | C 宿主异步 fetch/model/headers/telemetry | 由独立异步 ABI 设计处理；本期提供 Rust 内建句柄 |
| 上游对齐 | `specification_version` | `Provider` 与各模型 trait 保留 `specification_version()`，默认返回 `"v4"`，与上游 `ProviderV4` 及各模型 V4 接口的 `specificationVersion: 'v4'` 一致 |
| 语言适配 | `Provider.name()` | `Provider` 不带 `name()`（D-c）：注册名归持有 registry 的一方，身份由模型自己的 `provider()`（`"{name}.{method}"`）承担 |
| 语言适配 | Rust `.call()` 的具体形式 | 每个包的 provider 提供 `call(model_id) -> Arc<dyn LanguageModel>`，与 `Provider::language_model` 返回同一个模型；Rust 无可调用对象，绑定侧在语言允许处恢复调用语法 |
| 上游对齐 | OpenAI 默认 `language_model` | `language_model` 和 `call` 返回 Responses（`openai.responses`），与上游 `openai(id)` 一致；`chat(id)` 显式选择 Chat Completions。xAI、Hugging Face、Azure 的默认也为 Responses |
| 产品选择 | Bedrock 上的 Anthropic InvokeModel | aimux 没有 `bedrock.anthropic.messages` 对应的 provider（`anthropic_aws` 是 Claude Platform on AWS，不是 Bedrock InvokeModel）；属新增能力，不在本期 |
| 产品选择 | Azure 未移植的模型 | deepseek、completion、MAI speech 端点和 Foundry item type 未移植 |
| 产品选择 | Vertex 外部账号凭证的可执行程序来源（`credential_source.executable`） | 保留，作为登记的例外（RFC-0040 草案 §3.1）。行为同 `@ai-sdk/google-vertex` 在 Node 下所用 google-auth-library 的 pluggable auth：仅在 `GOOGLE_EXTERNAL_ACCOUNT_ALLOW_EXECUTABLES=1` 时运行；命令按空白拆分后直接启动，不经 shell；超时限 5–120 秒。开关未设时请求以 `InvalidArgument` 失败，不启动进程，也不发请求（`vertex/auth_external.rs` `executable`；测试 `vertex_upstream_e2e_test::executable_credential_without_the_opt_in_fails_and_spawns_nothing`） |
| 上游对齐 | 视频轮询节奏 | provider 和 `VideoModel` 都没有 poll 设置（`VideoModel::poll_config()` 已删除，见 §8.1）；调用级 `VideoCallOptions.poll` 逐字段覆盖 AI SDK 默认值 5000 ms / 600000 ms（ai 7.0.127 `generate-video/generate-video.ts:543-544`） |
| 上游对齐 | 操作级下载传输 | `generate_text` / `stream_text` 的 `download`（`DownloadFunction`，上游 `experimental_download`）以及 `transcribe`、`generate_video` 的 `download`（`Download`）可注入，缺省为受控下载 `create_download(None)`（D26）。prompt 只下载模型 `supported_urls()` 不覆盖的 URL；`transcribe` 下载 `AudioInput::Url`；`generate_video` 下载 URL 结果并返回 `VideoData::Binary`（ai 7.0.127 `prompt/convert-to-language-model-prompt.ts:36-55`、`transcribe/transcribe.ts:56`、`:192-199`、`generate-video/generate-video.ts:136`、`:383-410`） |
| 产品选择 | 下载后的媒体类型 | Core 不做字节嗅探，省略上游的 `detectMediaType`：URL 音频取下载报告的媒体类型，否则沿用调用方的 `media_type`；视频依次取自身、下载报告的类型、`video/mp4`；prompt 文件只在原类型不完整时取下载报告的类型。`data:` URL 不进入下载计划，原样发送（上游先把它转成内联数据） |
| 产品选择 | 录制重建原生协议 provider | `rebuild_provider` 只走 registry 与 overlay；原生协议包返回 `NoSuchProvider`，回放时改用 `replay_with_model` 传入模型 |
| 结构差异 | `aimux-stream` 并入 `aimux-provider-utils` | `aimux-stream` 不再作为独立 crate 发布（RFC-0044 L8 / C0）；SSE 适配位于 `aimux-provider-utils/src/parse_json_event_stream.rs`（第三方 `sse-stream` 对应上游 `eventsource-parser`），`SseError` 仍在 `response_handler.rs` 边界转换为共享错误，`extract_lines` 位于 `aimux-provider-utils/src/extract_lines.rs` |

本地没有安装源码的厂商包，不能仅凭命名推测宣称“已对齐 AI SDK”。descriptor 记录 `verified_sdk_source` 或 `aimux_extension`；发布前按实际支持承诺完成协议 fixture 验证。

---

## 6. FFI、八种语言接口与代码生成

### 6.1 句柄对象模型

继续使用单调 `u64` ID 加类型枚举：

```rust
enum ProviderHandle {
    Leaf {
        registration: ProviderRegistration,
        source: Option<ProviderSource>,
    },
    Registry(Arc<ProviderRegistry>),
}
```

另有 Model、Files、Fetch、WebSocket、Middleware、TraceStore、Recorder、SessionStore、Operation、Abort 等句柄。

规则：

- registry 句柄不擦除为 `Arc<dyn Provider>` 后丢失自身能力。
- `aimux_registry_provider(registry, key)` 返回保留扩展与 source 的子 provider。
- wrap 后保留 source 和适用扩展。
- custom provider 没有登记的厂商方法返回明确错误，不猜测或任意转发。
- 传错句柄种类继续使用现有 InvalidHandle 体系。
- ID 分配不得回绕复用；耗尽返回错误。
- drop 维持明确的幂等资源释放契约，带任务的对象负责取消和回收。

### 6.2 核心 C ABI

```c
uint32_t aimux_abi_version(void);

aimux_error_t* aimux_create_provider(
    const char* package,
    const char* settings_json,
    const aimux_setting_handle* handles,
    size_t handles_len,
    uint64_t* out_provider);

aimux_error_t* aimux_default_provider(
    const char* package,
    uint64_t* out_provider);

aimux_error_t* aimux_create_provider_registry(
    const char* entries_json,
    uint64_t* out_registry);

aimux_error_t* aimux_registry_provider(
    uint64_t registry,
    const char* key,
    uint64_t* out_provider);

aimux_error_t* aimux_provider_model(
    uint64_t provider,
    const char* method,
    const char* model_id,
    uint64_t* out_model);

aimux_error_t* aimux_provider_invoke(
    uint64_t provider,
    const char* method,
    const char* args_json,
    char** out_json);
```

`method=NULL` 表示标准默认 language model；其他方法严格来自该注册条目的 descriptor。

registry 获取 files、skills、discovery 的推荐路径统一为：

```text
registry → registry_provider(key) → provider 的能力
```

Rust registry 的便利方法可组合这条路径；无需把 provider ID 偷塞进规范 `Provider::files()`。

操作入口使用 options JSON，加独立的 abort/运行时句柄槽位：

```c
aimux_error_t* aimux_generate_text(
    const char* options_json,
    uint64_t abort,
    char** out_json);

aimux_error_t* aimux_stream_text(
    const char* options_json,
    uint64_t abort,
    aimux_part_cb callback,
    void* context);
```

其他操作保持同一模型引用规则（与上游一致）：

- 字符串 ID，经 registry 解析；
- model 句柄；需要命名方法时先用 `aimux_provider_model` 按方法取得。

不另设 registry、ID、method 的结构化引用（2026-10-13 修订）。

序列化对象是 **Wire DTO**，不是运行时 `LanguageModelCallOptions`。转换时校验句柄种类，并解析成 Rust model、AbortSignal、middleware 等对象。闭包和流不参加 JSON 序列化。

### 6.3 目标函数组

| 函数组 | 覆盖 |
|---|---|
| Provider/registry | create、default、config 组装、registry child、custom、wrap、resolve |
| Model | 按方法取模型、只读 model info、wrap |
| 操作 | text、stream、object、embed/many、image、speech、transcribe、rerank、video、search、upload |
| 实时转写 | 创建 Operation、push audio、input done、next part、cancel/drop |
| Transport | 默认 HTTP/WS、设置全局 Rust transport、replay session 的 HTTP/WS/download 能力 |
| Devtools | recorder 生命周期、导出/stats；trace store/middleware/query；session store |
| Discovery/catalogue | provider 扩展调用、catalogue 抓取和查询 |
| 纯数据工具 | OpenAI 输出转换、tool-call repair、Codex refresh |
| 基础设施 | ABI/manifest 查询、日志、abort、错误 getter、handle drop、string free |

`aimux_free_string` 必须保留并写入生成头文件及各绑定所有权契约：

- 返回的 owned string 用它释放；
- stream callback 收到的字符串仅在回调期间有效，需要同步复制；
- borrowed/static manifest 指针与 owned JSON 必须使用不同的明确签名，不能让调用方猜所有权。

新增 LoadApiKey、LoadSetting、NoSuchProvider 等错误时，同步更新：

- C 错误码和结构化 getter；
- Node/Python 错误映射；
- 六种 C 接口消费方；
- Web HTTP 状态映射；
- error golden fixtures。

### 6.4 线程与宿主回调

本期任何绑定都不接受宿主自定义 fetch / model / telemetry / credential callback（§0.4 Q4）。各绑定只能注入 Rust 内建能力句柄；宿主自己管理 token 时，刷新后创建新的 provider。本节只规定执行方式、取消与结果搬运。

**C ABI：**

- 同步运行。
- Rust 内建 fetch、WS、middleware、认证 resolver 通过句柄注入。
- 保留重入保护，并在进入阻塞 runtime 前检查调用环境。
- 现有的 push callback 只负责搬运流事件与结果，不允许同步嵌套模型操作。

内建 credential resolver 可表达 env、静态 token、AWS credentials、ADC 等本地实现的能力。

**Node：**

- 异步入口返回 Promise；流以 JS ReadableStream 暴露，与 Rust stream 之间有取消和背压协议。
- 事件搬运使用受控 TSFN；TSFN 不阻止 worker 退出，环境关闭时注销并取消存量操作。
- 宿主对象仅存于所属 realm 的 runtime context，不注入可能被其他 realm 使用的进程级全局位。
- JS fetch / model / telemetry 桥接本期不提供；后续立项时沿用上述线程契约。

**Python：**

- 所有阻塞运行时入口先释放 GIL（影响面 bd:BIND-4 的修复随本文一起落地）。
- 流迭代器的 `next()` 在释放 GIL 的状态下等待 Rust stream，只在构造 Python 对象时持 GIL。
- EOF、异常、取消均有明确终结和 close 行为。
- Python callable / asyncio awaitable 的桥接本期不提供；后续立项时需明确“不能强行中断一个永不返回的任意 Python callable”这一限制，不伪称 AbortSignal 能终止 Python 代码。

**其余接口：**

| 接口 | 执行方式 |
|---|---|
| Flutter | 后台 isolate 执行同步 C 调用；主 isolate 收结果 |
| Swift | 后台执行器包装同步 C 调用 |
| Kotlin | IO dispatcher 包装 |
| Java | 同步接口及线程池 Future 包装 |
| Go | 同步接口，调用方控制 goroutine |
| C | 同步函数 |

取消通过 Abort 句柄传播；仅取消宿主 Future 而未触发底层 abort，不算完整取消实现。

### 6.5 manifest 与生成链

单一生成链：

```text
规范类型/Wire DTO + 包 descriptor + preset 输入
  → aimux-manifest 汇总
  → manifest.json
  → 八种语言类型/工厂、FFI 分发、文档、contract vectors
```

descriptor 至少包含：

```text
package_id
factory/default_factory
settings_schema
credential_fields
runtime_handle_fields
methods/default_method
name_semantics
provider_string_rules
provider_options_rules
tools
extensions/discovery
auth/offline_auth_recipe
catalogue_mapping
audit_metadata
supported_features
source_verification
```

manifest 的 `types` 段覆盖 Recording、操作输入/结果、StreamPart、错误、tool 数据、多模态数据；不只覆盖 provider settings。

- ts-rs 和原脚本生成链全部退役(#268 已完成:`scripts/gen_ts_types.py` 与 ts-rs 已删除,业务 schema 与各绑定 DTO 由 `aimux-codegen` 生成)。
- `metadataExtractor`、`convertUsage` 等闭包在 C JSON 中不可用；除非另有显式内建实现，未知字段直接报错。
- 不把闭包的 `serde(skip)` 当成“传了但忽略”的合法行为。
- 结构化联合类型使用 discriminator；JSON value、nullable 等基础联合由生成器明确支持。
- 产物提交入库；`--check` 验证一致性；`build.rs` 不生成第二份真相。
- 手写部分限于加载、生命周期、线程/流桥接、错误投影和语言惯用外观，不复制 provider 行为。

---

## 7. 身份、来源与元数据

### 7.1 三类信息严格分开

| 类别 | 内容 | 决定者 |
|---|---|---|
| 模型身份 | `provider`、`model_id`、modality | model 实现 |
| 可寻址引用 | 字符串模型 ID（registry key 加 model ID） | 宿主 registry 解析 |
| 元数据来源 | package ID、catalogue 关联、audit family、namespace 规则 | descriptor 和宿主显式配置 |

`package_id` 不进入 V4 model trait。它描述实现/目录来源，不保证账户、端点或实例唯一。

示例：

```text
模型身份：
  provider = azure.responses
  model_id = production-deployment

字符串模型 ID（由 team-a 的 registry 解析）：
  work-azure:production-deployment

元数据：
  package_id = azure
  catalogue_model_id = 宿主显式配置的模型关联，或 unknown
```

不能根据 `azure.responses` 恢复 resource、租户或 catalogue model。

### 7.2 元数据来源

元数据不随注册条目或模型传播：不设注册 sidecar，registry resolution、operation scope 与 wrap 都不携带元数据（2026-10-13 修订）。trace 按 §3.6 使用显式 `audit_family` 或宿主注入的 descriptor 索引；catalogue join 使用 §4.6 的显式 package/model 关联。都没有时来源为 unknown。

仅凭固定 provider 字符串生成的精确索引是便利 fallback，无法处理所有自定义 name，也不能覆盖显式来源。

### 7.3 trace scope 与实例隔离

工具的 trace scope 至少包括：

```text
宿主 registry namespace / 实例边界
+ registry key
+ method
+ model_id
```

两个租户都使用 `work`，不得进入同一个缓存历史桶。

纯 Rust 用户未给 scope 时，可退回 `(provider, model_id)`，但接口文档必须说明这不隔离多个 endpoint。未知 audit family 不影响基本 trace，只限制厂商专用分析。

providerOptions 的 namespace 不跟随 registry alias。将 `openai` 注册为 `work`，不会自动让 `providerOptions.work` 成为有效参数。

---

## 8. 删除清单

### 8.1 规范与调用层

删除：

- 各模态 `retry_config()`；
- `VideoModel::poll_config()`；
- `LanguageModel::config_snapshot()`；
- `Provider::name()`、规范上的 `list_models()`；
- `ModelId` 和固定 ProviderName 枚举；
- V4 CallOptions 中的 retry、timeout、session、call ID、recording context、body overrides；
- `CallOptions::for_step()`；
- 独立 signature/thought_signature 冗余字段；
- core 中按厂商 namespace 提取 signature/logprobs 的硬编码；
- `aimux-core` 兼容 re-export；
- deprecated method 和字段别名。

### 8.2 provider-utils 与厂商

删除：

- `ExchangeContext`、`exchange_context_abort_only!`；
- HttpRequest 的录制上下文字段；
- 旧 HTTP primitive 内直接操作 recorder 的代码；
- 公开 `shared_client`、全局 `init_proxy`；
- 显式空 key 回退 env 的行为；
- provider/model config 的公开快照接口；
- `OpenAICompatProfile`、运行时 profile、`Box::leak`；
- 共享 OpenAI converter 的所有 Groq 字符串分支；
- 所有通用 `body_overrides` 和合并函数；
- `OVERLAYS`、运行时名称归一化与融合工厂配置；
- provider 内对 ai 层 retry 的依赖；
- catalogue 的自建 reqwest client；
- 以旧 provider 名重建配置的全部代码。

内部 config 数据本身不删除；改成明确的包内封装。

### 8.3 devtools

删除：

- `ProviderRecord`、`record_provider`、`api_key_source`；
- schema 2 读取与所有旧录制适配；
- `MockReplayModel`；
- 仅按 `choices[0]` 重建结果/流的实现；
- `aimux-providers/src/replay.rs`；
- 依靠 provider 字符串匹配用户输入名的 replay 路径；
- `TraceLayer` 和读取 config 的 scope 构造；
- verdict 子串猜测。

保留 Score/Prefix 的产品能力，按新 ReplaySession 实现；保留 dry-run。

### 8.4 FFI、绑定与工具

删除：

- provider×model×base URL 的融合工厂；
- 旧 provider 注册、初始化代理、模型级 mock replay 入口；
- `Model.trace()` 外观及旧 trace model 句柄；
- 各绑定独立实现的 replay；
- Node 的旧 raw 多模态构造子路径；
- 手写 provider 分发表和重复 wire 类型；
- Web 的字符串 mock map、旧分字段 AgentDef；
- CLI/Web 的 native 名称 match、env/recommendation 手写表；
- 旧生成脚本与多套类型生成来源。

早期仅改变工厂外观的草案被本方案取代。

---

## 9. 实施顺序与验收

### 9.1 集成原则

不采用“先删除核心类型，暂时允许 FFI 和工具失效数期”的方案，也不使用 deprecated 适配层或旧 API 转发保持编译。

实施分为准备、分层切换、验证三个阶段（2026-10-12 修订：原方案在集成分支上一次性切换后整体合入主线，改为逐层合入主线，原因见 §0.4 Q3）：

| 阶段 | 内容 | 合入门槛 |
|---|---|---|
| P0：基线与生成准备 | 固定源码基线、建立协议 fixtures、确定目标 schema/descriptor、生成器 PoC、列出完整消费闭包 | 不删除现有运行路径；当前 workspace 保持可构建 |
| P1：分层切换 | 按依赖顺序拆成若干层（core 类型 → provider 工厂与请求层 → 厂商包与其余模型种类 → 公共 JSON → 下文所列的最后几层），每层一个 PR，直接合入主线 | 每层在同一 PR 内改完它删除或改动的符号在整个依赖闭包（FFI、八种接口、三个工具）中的全部消费方；合入时 §9.2 中已具备的检查全部通过 |
| P2：协议与生命周期验收 | 完成逐包差分、离线回放、并发、取消、认证、流、生成物检查和文档核对 | 全部发布门槛通过后才发布 |

每层直接写成目标设计，不引入之后要删除的过渡代码、deprecated 别名或旧 API 转发（D31）。某一层暂时达不到本文的某项要求时，在该层 PR 描述中写明缺什么、由哪一层补齐；与该层代码直接相关的本文修订随该层 PR 一起提交。例外：新 C ABI 与句柄对象模型（§6.1–§6.3）、descriptor/manifest/codegen（§6.5）、录制 schema 3（§4.3、§4.4），以及八种接口与工具的迁移（§6.4、§4.6），排在其余各层之后、发布之前。在此之前，现有按厂商命名的 C 构造器与按名字创建 provider 的入口保持对外签名，内部改调新工厂；它们随绑定迁移那一层一次替换，不另设 deprecated 别名，任何发布版本中都不会出现。每层 PR 描述还列出产物改前改后的体积（体积与性能门禁按 RFC-0043，见 §0.7）。

全部层合入并通过 P2 之前，主线处于迁移中途，**不从主线发布**。此期间已发布版本的修复，从对应 release 标签拉出维护分支发布（如 0.5.x 从 `v0.5.0` 拉出）。

**已知差距**（2026-10-13 登记）：以下各项是本文已定的设计，迁移各层不实现，迁移完成后再做（另有注明的除外）；对应章节描述的是目标设计，迁移完成时代码尚不具备。§9.2、§9.3 中与之对应的检查随对应项一起补齐。

- 拆 crate：`aimux-provider-utils` 不再依赖 `aimux-core`（§2.1、D17，RFC-0044 C2–C4、RFC-0051 C5a/C5b 已落地；C6a 拆出独立 `aimux-devtools` crate 并迁出 `logging` subscriber；C6b 清零 `aimux-providers` `[dev-dependencies] aimux-core` 并在 `scripts/check_crate_deps.py` 永久锁死规则 9）。
- DiagnosticScope、CallScope、task-local scope 与 seq 分配器（已交付，§3.5、D3、D30，RFC-0051 C5a；`OperationRuntime` 由 `CallScope` + `DiagnosticScope` 承担）。
- Telemetry 与 tracing 分开，`ModelCallOutput`，op / attempt 事件（§3.5、D27）。
- 注册表具名语言模型方法、动态/派生 `ProviderRegistry` 与静态 `PackageDescriptor`（已交付，§3.4、D13、D29）：`Provider::language_model_with_api`（`LanguageApi::{Chat, Responses, Completion, Messages}`）、`RwLock` 支持的 `ProviderRegistry` 原地/派生更新以及 `aimux-ops` 的 `provider.descriptors` / `provider.model` / `model.resolve` / `registry.list` / `registry.update` 已落地；非语言类厂商扩展操作（如通用 tools 构造或 `provider.invoke` 除 `listModels` 外的任意方法）仍未暴露。
- 用 `TraceMiddleware` 与 `Devtools::scope` 取代 `TraceLayer` 并删除 `LanguageModelMiddleware::wrap_model`（已交付，§3.6、§7.3、D6、D7，RFC-0051 C5b）。
- 审计族仍按 provider 字符串子串判断，改为显式元数据与 descriptor（§3.6、D8）。
- CompositeChild、`child_call`、`servedBy` 与逐 child 重试预算（§4.5、D14）。
- 流中途重试：上游 `streamText` 的 `streamRetries` 与 `onError` 请求重试（§5、RFC-0031 §8.3）。现状与上游不设时相同，流返回后不重试。
- 首块超时从 operation 开始计时，不从响应流开始（§5）。provider 在 `do_stream` 内等到首个 SSE 事件才返回，推迟计时会让返回 200 之后一直不发数据的流没有时间上限，所以保留这一差异，不再修改；要跟随上游，需先让每个 provider 在响应头到达时就返回。
- `providers_from_config` 与结构化 env 引用（已交付，§3.3）：`aimux-provider-utils::StringOrEnv`、`aimux-providers::providers_from_config(_with_policy)` 及 `aimux-ops` 的 `provider.create`（`envAllowlist` + 全部 329 个包）与 `registry.fromConfig` 已落地。
- 生产代码禁用 panic / unwrap / expect 的 lint（§9.2）。
- feature 组合矩阵 CI（§9.2）。
- 协议 fixture 扩到四个家族以外，逐字段比对结果与流（§9.3）。
- CLI 探测加 `--method`；现在 OpenAI 只能探测 Responses（§4.6、RFC-0025）。
- 录制 schema 3 与 HTTP 传输级离线回放（已交付，§4.3、§4.4，RFC-0048 PR #574、PR #575）：`aimux-devtools` 已落地严格 schema 3 读写（`RECORDING_SCHEMA = 3`、`CapturePolicy::{Metadata, Payload}`、四态 `Captured<T>`、`ExchangePolicy` 默认拒绝脱敏、6 MiB/body、8 MiB/line、64 MiB 在途预算、`Recording::replayability` 重算与 `ReplaySet`）并移除 schema 1/2 读取、`ProviderRecord`、`MockReplayModel`、`MockDecisionReplayModel` 与 `rebuild_provider`；传输级回放已落地 `ReplaySession`、`ReplayFetch`、因果 `(seq, attempt)` 匹配、`Exact`（RFC 8259 精确十进制 JSON 与忽略 boundary 的 MIME multipart 规范化）/`Sequential`/`Score`/`Prefix`、`create_offline_provider`、`aimux-ops` 的 `HandleKind::ReplayRun` / `replay.session` / `replay.offlineModel` / `replay.offline` / `replay.capabilities`（Current）、`aimux-replay --mock` 与 `aimux-web` mock 模式。以下 RFC-0048 §9 明确未做项与登记差异保留为已知差距：
  - WebSocket 录制与回放（RFC-0048 §9）：当前被录制的三个操作（`generate_text`、`stream_text`、`decide`）不走 WebSocket，schema 3 顶层不含 `wsSessions` 且 reader 拒绝未知字段；后续支持 WebSocket 需升级 schema 版本。
  - 下载与轮询回放（RFC-0048 §9）：输入包含 URL 文件或图片的录制在离线回放时返回 `ReplayNotPossible`，防止离线路径触发网络请求；`replay.capabilities` 中 `webSocket`、`download`、`polling` 均报告 `false`。
  - 流式增量 sanitizer（RFC-0048 §9、RFC-0041 §5）：响应分块在交换终态前缓存并在终态整段判定，含敏感字段、媒体类型未登记或无法判定时整段记 `forbidden`；请求 JSON 体含敏感字段时整段记 `forbidden`。
  - 部分鉴权与路径模板包的离线组装配方（RFC-0048 §6、§9）：9 个需 SigV4 / Vertex ADC / Azure token / Basic Auth / 搜索 CX 或无默认 URL 的包（`amazon_bedrock`、`anthropic_aws`、`aws_polly`、`azure`、`dataforseo`、`google_pse`、`google_vertex`、`openai_compatible`、`searxng`）以及 12 个 path 含模板参数的预设（`cloudflare`、`cloudflare_workers_ai` 与 10 个 `vertex_ai_*_models` 预设）尚无离线配方，返回 `OfflineConstructionUnavailable`（5 个仅 host 含参数的预设以占位 host 支持，`jev` 已补 `JevConfig.fetch`，`codex` 按 API-key 通道支持）。
  - `Recorded` / `Scaled` 节奏与虚拟时钟（RFC-0048 §9）：仅实现 `Immediate` 节奏，不等待录下间隔，也不注入虚拟时钟加速 core 重试退避。
  - `fixture` 导出策略、`probe` / `diff` / `session` 治理命令与证据台账（RFC-0048 §9、RFC-0041 G4/G5）：本期未实现。
  - 动态 ID 的双射映射（RFC-0048 §5.2、§9、RFC-0041 §7）：`Exact` 对 tool-call ID、previous-response ID 与业务时间戳按字面比较，不做登记字段的双射符号映射。
  - Schema 3 形状与采集预算登记差异（RFC-0048 §9）：相对 RFC-0041 §4.1，`outcome` 仅对 `errorDetail` / `decisionResult` 包装 `Captured<T>`、`Captured<T>` 含 `not-applicable`、顶层无 `wsSessions`、传输错误终态不存原文（已在 `rfc/0041-replay-governance.md` §4.1 登记修订）；回放可见差异包括传输错误文字固定为 `replayed <kind> error`、仅留名字的响应头不返回、`outcome.error` 不带 ops 错误码；单行 8 MiB、每条录制 base64 后 6 MiB body、64 MiB 在途与 4096 条 JSONL 队列沿用 RFC-0041 §4.2 建议值，尚无压测数据。
- Bedrock Mantle 仍是 registry 预设（OpenAI 兼容 chat），只对齐了 user-agent。上游 `createBedrockMantle` 是完整 provider，有 chat、responses 两种模型和自己的鉴权（amazon-bedrock 5.0.100 `mantle/bedrock-mantle-provider.ts:122-273`；§4.1）。
- `decide` 的 onStart / onEnd 回调与 tracing span（`ai@7.0.128 src/decide/decide.ts:95-190`），随 Telemetry 一起做（§3.5）。
- AWS SigV4 fetch（Bedrock、Anthropic-AWS）也给 GET 请求签名，即 `list_models`；上游只签带 body 的 POST（`amazon-bedrock-sigv4-fetch.ts:57-62`、`anthropic-aws-fetch.ts:57-62`）。模型列表是 aimux 独有的接口，不签名就调不通，所以保留这一差异，不再修改（§3.3）。
- Swift 绑定的类型化值不保键序：`ProviderOptions`、`ProviderMetadata`、`UploadFileResult.providerReference` 与 `JSONValue.object` 是 Swift `Dictionary`，经 `JSONEncoder` / `JSONSerialization` 解码再编码后键的顺序可能改变；上游是 JS 对象，按插入顺序保留（#229 NP2-1，附录"namespace map 的顺序"）。Swift API 返回的 JSON 字符串保序，需要顺序时原样传递字符串（`docs/api/swift.md`）。要消除这一差异，需要把这些类型换成保序的容器，随绑定迁移那一层做。

- RFC-0039 D1：错误封装遵循 RFC-0042：外层为 `kind`、`code`、`message` 和 `error`，不带派生的重试提示（需要等待时间时读 `error.responseHeaders`，与 AI SDK 一致，#334），`error` 使用 AI SDK 的 `name` 和适用时的 `isRetryable`，外层没有 `retryable` 或 `type`；因为业务错误联合类型由 RFC-0042 定义，而 RFC 文件不在本分支的基线上，RFC-0039 §6.1 示例仍有的 `type` 将在本分支与 master 合并时改为 `name`（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D2：`Decision`、`decision.decide` 和 `decision.capabilities` 将原表的八类模型、70 个操作扩为九类模型、72 个操作，因为基线已经提供 Decision 及 Jev 构造入口（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D3：协议错误固定使用 300..306，AiMux 错误扩至 20，保留空缺码 4，码 3 对应三个变体、码 6 对应两个变体，因为替换 ABI 时必须保留既有数值含义（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D4：`aimux_handle_finalizer(void *token)` 作为第十四个导出，因为 GC 清理需要不阻塞的指针签名入口，不能强转 `aimux_drop(uint64_t)`（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D5：已实现的输入 64 条、输出 256 条、队列 8 MiB、单个事件或二进制块 1 MiB 和清理五秒上限仍是稳定冻结前的建议值，因为还缺 RFC-0038 测量及平台验证证据（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D6（已解决）：`operation.next` 已按 RFC §3.2 登记为 `poll`，JSON 与原生轮询仍共用 Operation 服务及 part/ended/timeout 结果（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D7：`operation.push` 只接受 BinaryPush，同步原生入口在队列满时返回 ResourceLimit，Rust 的 `Operation::push` 仍异步等待容量，因为同步入口必须在复制前预留容量，不能等待异步队列（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D8：跨所有者查询返回与未知 ID 相同且不含 `actual` 类型的 InvalidHandle，跨所有者的 `handle.drop` 则成功但无效果，因为所有权边界不能泄露资源信息（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D9：唯一的重试提示解析器位于 `aimux_core::error::retry_after_ms_from_headers`，供 core 重试和 provider 轮询使用，ops 不再重新导出也不再派生提示；已解析但无效的优先数值阻止回退、格式错误的文本允许回退，因为信封不带重试提示（#334）（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D10：未暴露 stdio、宿主 fetch/token/model/telemetry 回调、单次原始二进制上传、原生透传及 skills/Batch/Evaluation 操作，因为这些能力需要超出现有引擎范围的独立实现（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D11（已交付）：维护者接受 D8 在 ops/ABI 切换后按 RFC-0042 交付，ts-rs 与 `scripts/gen_ts_types.py` 在此之前保留为业务类型过渡链；#268 已交付 D8，`aimux-codegen` 生成业务 schema 与各绑定的 DTO，过渡链及其漂移门禁已删除，类型漂移由 `cargo run -p aimux-codegen -- --check` 与 `python3 scripts/check_dto_vectors.py <语言>` 把关，G-d 随之关闭（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D12（已由 RFC-0048 PR #574、PR #575 关闭）：schema-2 读写保留期已结束；`aimux-devtools::recording` 写入并严格校验 schema 3，schema 1/2 读取与 `ProviderRecord` 已删除，非 schema 3 输入返回 `UnsupportedRecordingSchema`（码 106）（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D13：Node 把大于 2^53 的整数按 IEEE 双精度处理，解码再编码时会舍入，DTO 向量检查对 Node 按 double 比较；`ModelLimits/002.json`（u64::MAX）和 `ModelLimits/003.json`（2^53+1）覆盖这一例外，取代随 #334 删除的信封重试提示字段中的 2^64-1；它与 RFC-0042 §7.2 "任意 JSON number 不得静默舍入、便捷投影显式校验"存在差异，因为 JS number 无法无损表示这类整数；句柄与序号是十进制字符串，不受影响（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D14：Go 把单值（字面量）标签字段解码为普通字符串，接受任意取值，而 Java、Dart、Swift、Python 拒绝其他取值（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D15：Java 与 Dart 以有符号 64 位整数保存整数，无法表示大于 2^63-1 的 u64，因此含这类值的向量对这两种语言不参与检查：`ModelLimits/002.json`（u64::MAX）在这两种语言跳过，`ModelLimits/003.json`（2^53+1，在 i64 范围内）照常运行（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D16：Node 绑定只有 TypeScript 声明、没有编解码，值保持 `JSON.parse` 的结果：普通可选字段上的显式 `null` 仍是 `null`，而 Rust 类型和 Go、Java、Swift、Dart、Python 的编解码会把它折叠为省略；DTO 向量检查对 Node 与输入向量比较，不用 `expect` 文件；`ModelLimits/004.json`（可选 u64 上的显式 `null`，配 `004.expect.json`）覆盖这种情况，取代随 #334 删除的 `ErrorEnvelope/002.json`；Python 生成的模型对除 JSON 值和 presence 字段以外的可选字段都把显式 `null` 折叠为省略（`tools/aimux-codegen` 的 `Ty::keeps_null`）（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D17：带标签联合是以字面量标签区分的互斥 `oneOf`；serde 按无标签解码的联合（例如 `ToolChoice`）是标有 `x-aimux-codec: ordered-untagged` 的 `anyOf`，各语言按 schema 顺序取第一个能解码的分支，与 serde 一致，改成互斥会改变 AI SDK 定义的线上形状（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D18：Java 绑定中 14 个 C ABI 原语的 JNA 声明（`AimuxFFI.java`）手写，`AbiContractTest` 固定 14 个原语的名单和可移植的 `size_t` 宽度，并对 C 夹具库实际调用；原语集合很小且随 ABI 版本冻结，生成一份不会减少漂移来源（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 D19：`docs/api/` 下的参考文档是手写说明并链接到生成的类型文件，只有 `docs/api/providers.md` 由 `scripts/gen_providers_doc.py` 生成并由 CI 检查；`aimux-codegen --check` 覆盖全部生成的代码、schema 和常量文件，不覆盖文档表格（[实现说明](rfc-0039-implementation.md#registered-differences-from-rfc-0039)）。
- RFC-0039 G-a：录制器、会话存储挂接及推断状态仍为进程全局，因为按所有者隔离采集需要修改 core 的运行时上下文（[实现说明](rfc-0039-implementation.md#registered-gaps)）。
- RFC-0039 G-b（已由 RFC-0048 PR #574、PR #575 关闭）：`aimux-devtools::recording` 读写均采用严格 schema 3（`CapturePolicy::{Metadata, Payload}`、四态 `Captured<T>`、`ExchangePolicy` 脱敏与预算、`Replayability` 重算），schema 1/2 读取已移除并返回 `UnsupportedRecordingSchema`（码 106）；未做项见上方 RFC-0048 §9 登记条目（[实现说明](rfc-0039-implementation.md#registered-gaps)）。
- RFC-0039 G-c（已由 RFC-0048 §7、PR #575 收窄为仅剩 `credential.create`）：`credential.create` 仍属 Future 并返回 `UnsupportedFunctionality`；`replay.capabilities` 已升为 Current，如实报告 HTTP 传输回放能力（`webSocket`/`download`/`polling` 为 `false`）（[实现说明](rfc-0039-implementation.md#registered-gaps)）。
- RFC-0039 G-d（已由 #268 关闭）：`aimux-codegen` 从 Rust 类型生成业务 schema 与各绑定的 DTO（RFC-0042 D8），ts-rs 与 `scripts/gen_ts_types.py` 已删除（[实现说明](rfc-0039-implementation.md#registered-gaps)）。
- RFC-0039 G-e：发布配置已将 ops 排在 FFI 前并打包头文件，但本文尚未提供所有平台产物的安装和运行验证，因为构建与打包定义不能证明发布验收完成（[实现说明](rfc-0039-implementation.md#registered-gaps)）。
- RFC-0039 G-f（部分关闭）：静态包描述（`provider.descriptors`）、全部 329 个包的权威默认方法以及直接语言子方法分发（`Provider::language_model_with_api`、`provider.model`、`model.resolve`）均已交付；句柄粒度的完整构造来源、非语言类厂商扩展方法（`provider.invoke` 仍只接受 `listModels`）以及文本请求直接传字符串/registry 模型提升仍未提供，因为注册项仍保留规范 Arc 且文本请求仍要求已解析的模型句柄（[实现说明](rfc-0039-implementation.md#registered-gaps)）。
- RFC-0039 G-g：队列和线格式限制尚不能约束所有 provider 分配及 core 现有的无界文本转发队列，因为本层只控制已准入的数据，不改写 core 的流式内部实现（[实现说明](rfc-0039-implementation.md#registered-gaps)）。
- RFC-0039 G-h：已为全部清单类型生成逐类型 `revision` 与传递 `schemaHash`、`TYPE_SCHEMA_HASHES` 及绑定 load fallback 协商（`MANIFEST_DIGEST` 快速路径 + 校验 `TYPE_SCHEMA_HASHES` 全部类型匹配 `manifest.types[].schemaHash`），并补齐 DTO Schema 与跨语言 parity vectors；G-h 剩余范围包括原生 C 逐类型校验辅助函数（R116）、`hello`/`requiredTypeCapabilities` 消费类型子集协商（随 D10 延后），以及各平台安装产物与分发打包验证（[实现说明](rfc-0039-implementation.md#registered-gaps)）。
- RFC-0039 G-i：本文尚未建立八种语言的完整业务向量、同源发布、已安装 wheel 及全部平台 sanitizer/链接/安装验证证据，Dart Windows 流式调用也明确不支持，因为局部和替身测试不能证明完整矩阵通过（[实现说明](rfc-0039-implementation.md#registered-gaps)）。
- RFC-0039 G-k（已由 RFC-0048 PR #575 关闭）：离线语言与决策回放由传输级 `replay.create`（`ReplaySession`）→ `replay.session`（`HandleKind::ReplayRun`）→ `replay.offlineModel` / `replay.offline` 替代，`MockReplayModel` 与 `MockDecisionReplayModel` 已移除（[实现说明](rfc-0039-implementation.md#registered-gaps)）。

### 9.2 必须通过的构建检查

- workspace fmt、clippy、test；
- 对规范、工具、厂商 crate 的生产代码限制 panic/unwrap/expect；
- Node、Python 独立 workspace 构建与测试；
- C、Go、Java、Kotlin、Swift、Flutter 的 ABI/contract 冒烟；
- 实际支持平台的 staticlib、动态库及 feature 组合；
- manifest/codegen `--check`；
- 错误码、字符串所有权和句柄种类测试。

不存在“暂时 exclude FFI/tools”的发布门槛。

### 9.3 行为验收矩阵

| 领域 | 必须验证 |
|---|---|
| 工厂 | base URL/name/auth 的求值时间；空 key；缺 key；默认实例与显式工厂 |
| 身份 | OpenAI chat/Responses、Azure、Vertex、嵌套 Anthropic、Groq、xAI；自定义 registry key |
| Headers | 大小写、覆盖、None 删除、无重复凭证、逐 attempt token 更新 |
| 命名空间 | 读取、合并、metadata 回写、下一轮再输入；旧键照上游读取并双写 |
| 请求体 | compat 透传顺序；原生包工具映射；Responses 默认方法完整可用 |
| Prompt | supportedUrls、受控下载、图片/文件和 tool output |
| 内容往返 | reasoning signature、thought metadata、tool IDs、图片、文件、provider-executed 结果 |
| 流 | 事件顺序、可恢复错误、终结、Drop、pump 取消、TTFT 起算 |
| Retry | 默认 2；Retry-After；仅调用层预算；组合模型不整组重跑 |
| 状态操作 | start 带同一个 idempotency-key 重试、status 单独重试且受剩余轮询预算约束；doGenerate 内 submit+poll 的模型按 §4.5 整体重试；upload 和 refresh 无隐式重跑 |
| 录制 | 全模态、attempt、并发 child、parent、准备阶段下载、WS、barrier、丢失与截断 |
| Mock | 无真实凭证、禁网环境；OpenAI/Anthropic/Google/Vertex/Bedrock；multipart；Score/Prefix；poll/WS |
| Leaf 边界 | Bedrock 原始 event-stream 录制后仅转换一次；错误转换不重复 |
| Live replay | 显式会话 registry、chat/Responses 方法、direct model 缺引用、composite 目标 |
| Trace/session | telemetry 关闭仍建立 session；自定义 name；两个同名 registry key 的隔离 |
| 扩展 | registry/config/wrap 后 discovery、files、tools 和命名 model 方法仍可达 |
| 绑定 | create→provider→model→info→generate/stream→replay→trace；取消、析构、worker/解释器退出 |
| 工具 | base URL 覆盖不继承凭证；dry-run 不联网；Web mock 不依赖 provider 字符串相等 |

协议差分以同一输入和固定模拟传输分别运行本地 AI SDK 与 aimux，比较 URL、headers、body、标准化结果、stream parts 和错误分类。§5 中主动舍弃的历史兼容行为从对齐断言中明确排除。

删除检查限定在生产代码、公开头文件和生成接口，避免历史文档中的说明造成伪失败。Groq 检查覆盖 `==`、`!=` 以及遗留 namespace 分支，不能只搜一种比较式。

### 9.4 文档必须同时更新

同步改写：

- RFC-0031 / `docs/ai-sdk-request-pipeline.md` 的 provider 默认 retry、composite 默认零重试及 helper 观测描述；
- first-event peek 与各计时指标；
- 30 秒非流式上限；
- provider 内部阶段重试预算；
- RFC-0017 的通用 body override 路线；
- RFC-0018 的无状态刷新边界；
- 多模态参数、错误、providerOptions、默认 Responses；
- 八种接口示例、CLI/Web 使用说明；
- 录制可回放条件与本地 registry 非 Gateway 的说明。

---

## 10. 本稿定案与交付边界

| 原未决问题 | 本稿决定 |
|---|---|
| 宿主回调与异步 C ABI 是否同时重做 | C ABI 维持同步，内建能力用句柄；异步 C 控制流另立设计。Node/Python 的宿主回调桥接与之一并后置（§0.4 Q4），本期各绑定只使用 Rust 内建能力句柄 |
| body_overrides 如何处理 | 全部删除；保留包本身支持的 providerOptions 与 transform，不增加通用签名后 body patch |
| 默认 registry 是否自动安装 | 工具和绑定 runtime 安装本地默认 registry；Rust 用户显式组装；会话调用优先显式 registry |
| live replay 是否保存 settings 提示 | 不保存；使用 operation 目标引用与宿主 registry，直接模型要求显式目标 |
| 多 endpoint 的 trace scope | 宿主提供实例 scope；不从 wire origin 反向恢复模型实例身份 |

交付承诺是：所有现有已支持模态和工具能力接通新的对象模型，影响面地图 §3 的必要改动随切换完成（§9.1 登记的已知差距除外）；不以接口占位代替实现，不以 provider 数量代替协议对齐证据。

本期不交付旧版本兼容、旧录制读取、自动恢复配置、任何语言的宿主回调（含 C 宿主异步控制流），以及未纳入范围的新增模态完整运行时。

---

## 附：驳回的核验意见

以下按“驳回范围”裁定；不因修复建议错误而否认其发现的真实缺陷。

| 意见 | 驳回范围及理由 |
|---|---|
| F6：应改成“47 个 model 类实现 WORKFLOW_SERIALIZE” | **数量修正仍不准确。**本地非测试 `src/*.ts` 中，48 个文件引用该符号；排除 `index.ts` 再导出和 `serialize-model-options.ts` 文档示例，实际有 **46** 个 `static [WORKFLOW_SERIALIZE]` 实现声明。正文不再依赖该数量论证 |
| 事实核验未覆盖项：ProviderV4 缺 evaluationModel | **“ProviderV4 成员缺失”不成立。**本地 ProviderV4 无该成员；registry 实现确实通过扩展读取 evaluationModel。可以讨论是否纳入产品范围，不能把它认定为必选 V4 方法遗漏（2026-10-13：Decision 已按 `DecisionModelV4` 对齐，`Provider::decision_model` 为可选方法，见 §3.1） |
| F3 修复理由：UAF 和 double free 都会变成 InvalidHandle | **对重复 drop 的描述不成立。**现有读取已失效句柄会失败；`drop_handle()` 对不存在 ID 的 remove 是无操作。§6 保留明确的幂等释放，不声称现状会为重复 drop 返回错误 |
| C5：当前能力是“任意 registry provider” | **术语过度。**当前 `aimux_provider_handle_new` 对 registry-backed preset 构造的是 provider 句柄，并非新设计的多 provider registry 对象。不过新稿确实必须补齐 registry 下 discovery 的可达性，缺陷判断接受 |
| C6：catalogue 使用 package ID 与拒绝 endpoint 反解互相矛盾 | **逻辑矛盾判断不成立，来源缺口成立。**包元数据和可寻址身份可以独立存在。由宿主显式提供元数据即可（§7.2），无需新增 provider 字符串反查机制 |
| C2：Vertex mock 可直接改用 express | **不接受通用切换。**express 可能改变 URL、参数及可用模型；本地源码明确拒绝某些 tuned endpoint 与 express 组合。离线应保持原协议路径，注入固定认证能力 |
| I7：auth 装饰器检测 replay leaf 后短路 | **不采用。**这会让正常 provider 鉴权实现依赖测试传输类型。离线组装层显式注入假凭证或固定 resolver，即可保留相同调用链 |
| C3：boundary 由 call_id 派生即可保证回放 | **不足以解决问题。**回放 operation 会产生新 call ID，同一次调用也可能有多个 multipart 请求。采用 MIME 内容规范化，不以 operation ID 作为请求等价依据 |
| I1 方案 A：保留 deprecated 旧符号直到后期删除 | **与用户立场冲突。**不引入过渡转发层；每层连同完整消费闭包一起切换（§9.1） |
| 未覆盖项：补回 onStepFinish 转发 | **不接受历史兼容转发。**只保留 onStepEnd；Evaluation 等能力按完整范围处理，不为消除表面缺项增加空事件 |
| 影响面 S0-2/S0-3：统一 `<optionsName>.<endpoint>` 和首段 namespace | **源码反例足够，不能作为全局规则。**Bedrock 身份不符合该模板，Google/Vertex 与 Responses 有包内分支，Anthropic 有 canonical/custom 合并。保留逐包规则 |
| 影响面 S1-4：必须使用 RecordingFetch 装饰器 | **机制不必照搬。**需要的是可替换传输与同一录制/回放边界；provider-utils 的统一 leaf 诊断满足要求，且不要求用户手工排列录制包装器 |
| 影响面 S4-7：xAI 同时保留 chat/responses | **不符合本地基线。**本地 xAI 工厂只暴露 Responses LM，没有 chat LM 工厂；xAI 与 Hugging Face 既有的 Chat Completions 实现删除，不作为 trait 外扩展保留（§3.3）。OpenAI 的 chat 选择继续提供 |
| 影响面 S5 的旧数据映射、重建和归一化 | **全部排除。**schema 3 仅处理新录制；live replay 依赖宿主目标引用，不保存或重建 ProviderRecord |
| 影响面 S7-3/S8-2：本期必须加入所有语言 credential callback ABI | **需求接受，指定机制不接受。**动态凭证可以由 Rust 内建 resolver 表达；任意 C 宿主回调涉及异步 ABI 和重入契约，不能靠函数指针加 ctx 宣称已经解决 |

上述驳回不减少必须修复的功能缺口；它们限定的是准确的源码结论与可实施的解决方式。

---

# 第二部分:core 消息协议统一设计

> 范围说明:按 §0.4 Q1,本部分涉及工具执行、审批状态转换、多步聚合的转换规则只要求类型与 wire 就位,运行时不在本期范围(§5 登记为"尚未对齐的行为")。

建议把消息协议拆成四层：**用户输入、provider 输入、provider 输出、core 输出**。每层只有一套明确契约，跨层通过显式转换连接；相同字段结构复用，语义不同的类型保留边界。当前最严重的问题正是边界消失：同一个工具调用类型既表示原始字符串又表示解析值，同一个内容联合同时承担用户消息和 provider prompt。

本次仅阅读源码，没有修改仓库，也没有运行会生成文件的构建或测试。以下“确认”指静态源码确认；盘点中的 HTTP 400、模型拒绝等远端后果，未经实测的仍标为推断。

核验基线为当前工作区 `badf40cac65e0b9d1fd03b61ef4455431ada188d`，以及本地：

- `@ai-sdk/provider` **4.0.19**
- `@ai-sdk/provider-utils` **5.0.51**
- `ai` **7.0.122**

实施时统一锁定本文头部的源码基线，不能混用不同版本的接口和聚合规则。

为缩短证据路径，本文使用：

| 简写 | 仓库相对路径 |
|---|---|
| `C/` | `aimux-core/src/` |
| `P/` | `aimux-providers/src/` |
| `B/` | `bindings/` |
| `U/` | `reference/aisdk-review/node_modules/@ai-sdk/provider-utils/src/types/` |
| `V4/` | `reference/aisdk-review/node_modules/@ai-sdk/provider/src/language-model/v4/` |
| `S4/` | `reference/aisdk-review/node_modules/@ai-sdk/provider/src/shared/v4/` |
| `A/` | `reference/aisdk-review/node_modules/ai/src/` |

---

**新增概念 `wire-and-options` 的盘点如下。** 它应与现有八个概念并列，覆盖 `definitions / conversions / aisdk_canon / defects / target`，而不是只作为统一命名风格的附录。

`definitions`：当前实际 serde 形态如下。

| 类型族 | 当前序列化形态 | 字段、可选性及字节规则 | 源码 |
|---|---|---|---|
| `Role` | 字符串枚举，如 `"assistant"` | lowercase | `C/message.rs:13` |
| `MessageContent`、`ModelPrompt` | untagged | 分别为字符串或数组 | `C/message.rs:27、80` |
| `ModelMessage` | 普通对象 | `{role,content}`；无消息级 options | `C/message.rs:36` |
| `LanguageModelPromptMessage` | 普通对象 | 所有 role 都是内容数组；`provider_options: None` 输出 `null` | `C/language_model_message.rs:17` |
| 输入 `ContentPart` | internally tagged | `type` 使用 snake_case；字段也为 snake_case；`image/data: Vec<u8>` 输出整数数组 | `C/content.rs:10` |
| 输入 `ContentPart::ToolResult` | 上述联合的分支 | 反序列化接受 `output` 别名，序列化固定写 `result` | `C/content.rs:119` |
| `Tool` | internally tagged | `{"type":"function",...}` 或 `{"type":"provider",...}`；payload 字段为 snake_case | `C/tool.rs:88` |
| `FunctionTool`、`ProviderTool` | 普通对象 | `input_schema/input_examples/provider_options`；`args` 是任意 JSON | `C/tool.rs:13、73` |
| `ToolChoice` | 手写混合形态 | `"auto" \| "none" \| "required" \| {"type":"tool","toolName":...}` | `C/tool.rs:158` |
| `ToolCall`、`ToolResult`、`RawToolCall` | 普通对象，无 `type` | 字段 snake_case；前者 input 为 JSON，Raw input 为字符串 | `C/tool.rs:105、140`；`C/parse_tool_call.rs:26` |
| `GenerateContent` | externally tagged | `{"ToolCall":{...}}`；PascalCase 标签、snake_case 字段 | `C/result.rs:38` |
| `GenerateContent::ToolCall.input` | JSON 字符串 | 但反序列化还接受任意 JSON，并重新 stringify | `C/result.rs:17、60` |
| `StreamPart` | externally tagged | `{"TextDelta":{"id":...,"delta":...}}`；工具 input 为 `Value` | `C/stream_part.rs:15` |
| `FileBytes` | externally tagged | `{"Binary":[1,2]}` 或 `{"Base64":"AQI="}` | `C/shared.rs:58` |
| `FileData` | externally tagged | `{"Data":{"data":...}}`、`Url`、`Reference`、`Text` | `C/shared.rs:70` |
| 三处 Source | 内联在外部标签联合中，或普通对象 | `source_type: String`；没有 document 专属字段 | `C/result.rs:79、145`；`C/stream_part.rs:169` |
| `FinishReason` | 普通对象 | `{unified,raw}`；`unified` 是 kebab-case 字符串；`raw=None` 输出 null | `C/types.rs:8` |
| `Usage`、`TokenUsage` | 普通对象 | snake_case；`total=None` 输出 null，细分计数多数省略 | `C/types.rs:30` |
| `Warning` | externally tagged | `{"Unsupported":{...}}` 等 | `C/types.rs:133` |
| `ResponseFormat` | externally tagged | 单元分支为 `"Text"`；对象分支为 `{"Json":{...}}` | `C/options.rs:17` |
| `ResponseMetadata`、`RequestInfo`、`ResponseInfo` | 普通对象 | snake_case；大量缺值输出 null；timestamp 是无约束字符串(C48 已改为 `Timestamp`) | `C/types.rs:153`；`C/shared.rs:227` |
| `GenerateResult`、`GenerateTextResult`、聚合结果、对象结果 | 普通对象 | snake_case；request/response 结构不统一；大量派生字段独立存储 | `C/result.rs:165、212`；`C/generate.rs:143、195` |
| `CallOptions`、`GenerateTextOptions` | 普通对象 | snake_case；多数可选项输出 null；运行时 signal、callback 等 `serde(skip)` | `C/options.rs:67`；`C/generate.rs:54` |
| `AiMuxError` | 默认外部标签枚举 | 嵌入流、工具调用 error 后继续形成 PascalCase 外层；其内部分支另有命名约定 | `C/error.rs:168` |

这里存在三个不同问题：

1. **判别方式不同**：内部标签、外部标签、untagged、混合字符串/对象同时存在。
2. **同一层协议命名不一致**：`toolName` 与 `tool_name` 同时出现。
3. **可选性不一致**：缺字段、显式 null、空对象、空数组被不同类型和绑定以不同方式处理。

第一项不能通过“所有 enum 都添加 `tag="type"`”解决，因为 AI SDK 本身也不是所有联合都使用 `type`。

`definitions` 中的 provider options/metadata 还存在以下多套表示。

| 位置 | Rust 类型 | 实际允许的非法形态 |
|---|---|---|
| part/message 的 `provider_options` | `Option<Value>` | 数字、字符串、数组，以及错误的 namespace value |
| 调用级、函数工具级 `provider_options` | `Option<HashMap<String, Value>>` | 外层必须对象，但允许 `{"anthropic":42}` |
| `SharedProviderOptions` | `HashMap<String, Value>` | 同上 |
| `ProviderMetadata` | `Value` | 外层甚至不必是对象 |
| `SharedProviderMetadata` | `HashMap<String, Value>` | 与 `ProviderMetadata` 同名概念、不同约束 |
| provider 工厂的 `ProviderOptions` | 配置 struct | 实际是 `base_url/headers/organization/project/max_retries/body_overrides`，与消息 options 完全不同 |

证据：[shared.rs:27](../aimux-core/src/shared.rs:27)、[types.rs:161](../aimux-core/src/types.rs:161)、[provider.rs:122](../aimux-providers/src/provider.rs:122)。

AI SDK 两者均为 `Record<string, JSONObject>`，不是任意 JSON，也不是 `Record<string, JSONValue>`：

- `S4/shared-v4-provider-options.ts:24`
- `S4/shared-v4-provider-metadata.ts:24`
- `U/provider-options.ts:9`

需要统一的是**外层 namespace → 内层 JSON object** 的结构。`ProviderOptions` 与 `ProviderMetadata` 与上游一样是同一结构的两个类型别名（上游回放直接写 `providerOptions: part.providerMetadata`，`A/generate-text/to-response-messages.ts:52`），方向由字段名和转换函数表达，不另建 newtype。

`conversions`：当前协议经过以下转换点。

| 转换点 | 当前行为 | 影响 |
|---|---|---|
| 用户消息 → provider prompt | 字符串变 Text，其余 clone；消息 options 固定为 None | role 约束、文件标准化和消息 options 均未正确建立 |
| provider metadata → 回放 options | Text/Reasoning/ToolCall/ToolResult 部分透传；Reasoning 另提取顶层 signature | 同值两处保存，并泄漏 provider 命名空间 |
| provider 流 → core 流 | 原地替换同一个 ToolCall 分支的 input | 类型身份不变，字段语义改变 |
| provider 输出 → 顶层结果 | 投影为简化 ReasoningPart/SourcePart/FilePart | metadata 丢失，文件未进入回放 |
| Rust → Node/Python/FFI | 直接 `serde_json::to_string` 或 `from_str/from_value` | Rust serde 就是实际公共 wire，TS 声明无法改变它 |
| Python 内存对象 ↔ wire | 外部标签先转内部 `type`，序列化时转回外部标签 | 是双向适配，不是另一套公共 wire |
| replay prompt → 用户消息 | 丢弃消息级 options 后重新 generate | 已有 provider prompt 无法忠实重放 |

对应证据：`C/language_model_message.rs:37`、`C/response_messages.rs:124`、`C/generate.rs:1104`、`C/replay.rs:960`、`B/node/src/lib.rs:345`、`aimux-ffi/src/lib.rs:913`、`B/python/python/aimux/wrapper.py:436、613`。

`aisdk_canon`：应采用 AI SDK 的字段和判别标签，同时承认 **AI SDK 的运行时对象类型并不等于一套现成的跨语言 JSON wire 标准**。

- 消息由 `role` 判别。
- 内容、流事件、工具结果输出主要由 kebab-case `type` 判别。
- source 还由 `sourceType` 判别。
- 用户消息 content 可以是字符串或数组；V4 system content 仍是字符串。
- 用户层 ToolChoice 可以是字符串；V4 ToolChoice 全部是对象。
- `URL`、`Uint8Array`、`Date`、`Error`、回调、Promise、Stream 必须明确做语言和传输适配。
- 用户输入文件、V4 输入文件、V4 输出文件、core GeneratedFile 的结构和允许集合不同。

`defects`：新增缺陷建议编号如下。

| ID | 严重度 | 已核实的问题 |
|---|---|---|
| WIRE-1 | high | 输入、provider 输出、core 输出采用三套不一致的标签和字段约定 |
| WIRE-2 | high | options/metadata 多种类型表示，无法保证 namespace → object |
| WIRE-3 | high | Rust provider 非流式工具 input 已改为 String，多语言镜像仍为任意 JSON |
| WIRE-4 | high | 一部分 TS 属性声明必须存在，但 Rust 序列化会省略 |
| WIRE-5 | medium | 字节用 JSON 整数数组；文件同时存在平铺变体、双重外部标签、AI SDK 风格嵌套对象 |
| WIRE-6 | medium | 绑定对必填、缺省、null、默认空值的处理不同 |
| WIRE-7 | medium | Go 部分类型仅提供 RawMessage/any，且 typed Tool 只覆盖 function |
| WIRE-8 | medium | 工厂配置 `ProviderOptions` 与消息协议 `providerOptions` 同名异义 |

`target`：四层分别命名、JSON 字段统一 camelCase、联合按 AI SDK 的实际判别方式编码；统一 options/metadata 基础结构；所有绑定从一个协议源生成；运行时对象不混入 wire DTO。

---

**绑定核验显示，问题不仅是缺字段，还包括字段类型和序列化语义漂移。**

| 绑定 | 已核实的一致部分 | 已核实的偏差或缺口 | 证据 |
|---|---|---|---|
| Node / ts-rs | 准确反映多数 Rust 标签、字段名和 String input | `TokenUsage.no_cache` 等声明必填 nullable，但 serde 会省略；生成类型仍完整继承当前错误分层 | `B/node/src/types/TokenUsage.ts:14`；`C/types.rs:48` |
| Go | ToolCall 的 providerExecuted、dynamic、thoughtSignature、metadata、invalid、error 已有字段 | raw content 为 `json.RawMessage`，消息 content 为 `any`；typed Tool 只有 function；`omitempty` 会改变 Rust 某些空值输出 | `B/go/types.go:105、123、247、314` |
| Java | ContentPart/StreamPart 的主要现有字段已镜像 | provider `GenerateContent.ToolCall.input` 仍是 `JsonNode`；必填字符串/对象常默认空值；ModelMessage 无 options | `B/java/src/main/java/ai/arcships/aimux/Types.java:1577、2317` |
| Kotlin | 现有 ContentPart.ToolCall 已含 providerExecuted，不能再记作缺失 | provider input 仍是 `JsonElement`；`encodeDefaults=false` 与大量默认空值使必填字段可能被省略 | `B/kotlin/src/main/kotlin/ai/arcships/aimux/Types.kt:45、390、804` |
| Swift | 手写编码覆盖当前外部标签与 snake_case | provider input 仍是 `JSONValue`；FunctionTool.providerOptions 也是任意 JSON，弱于 Rust 外层 map | `B/swift/Sources/Aimux/Types.swift:261、763` |
| Flutter | 现有 ToolCall 字段基本覆盖 Rust | provider input 为 dynamic；部分 metadata 强制 Map，但 Rust 允许任意 Value；ModelMessage.content 为 Object | `B/flutter/lib/types.dart:495、1068、1207` |
| Python | 外部标签可双向还原；现有工具调用字段已有镜像 | provider input 为 Any；同一 metadata 概念有 Any、Dict 两种限制；顶层 reasoning/files/sources 是弱类型字典列表 | `B/python/python/aimux/wrapper.py:374、603、933、946` |

共同缺口是：六套手写 `ModelMessage` 都没有消息级 `providerOptions`；同时所有绑定都继承了缺少 reasoning-file、custom、审批相关分支的问题。

核验当时 `ts-rs` 有生成与文件集检查脚本 `scripts/gen_ts_types.py`，但其保证范围只到 TS；脚本会启动 Cargo 并写临时导出目录，因此本次没有运行。该脚本和 ts-rs 已随 #268 删除，由 `cargo run -p aimux-codegen -- --check` 覆盖全部绑定的生成文件集。

需要特别区分两种 TS 情况：

- **真正不一致**：`TokenUsage.no_cache` 的 Rust `None` 被省略，而 TS 要求该属性存在。
- **当前一致但不符合目标风格**：`ReasoningStart.provider_metadata` 在 Rust 中会输出 null，TS 的必填 nullable 声明因此与当前输出一致。

不能把它们统一归因为“ts-rs 不会处理 Option”。

---

**现有八个概念的 high 缺陷，按主张逐项抽查如下。** 表中确认的是对应源码行为，不代表原条目列出的所有 provider 场景都已端到端验证。

| 概念、缺陷 ID | 判定 | 核验结果与证据 |
|---|---|---|
| tool-call：TC-1 | 确认 | `StreamPart::ToolCall.input: Value` 明确承担两种语义；`generate.rs` 再写入解析值。`C/stream_part.rs:82`、`C/generate.rs:1104`。V4 必须为 String：`V4/language-model-v4-tool-call.ts:23` |
| tool-call：TC-2 | 部分确认，子断言证伪 | provider 流含 core 的 invalid/error 确实混层。但 AI SDK 的 DynamicToolCall 也把 invalid/error 定义为独立可选字段，不能声称 SDK 类型保证 `invalid ⇒ error`。`A/generate-text/tool-call.ts:35` |
| tool-result：TR-1 | 确认 | Anthropic 解包 `{type,value}`，OpenAI 则直接 stringify 整个对象，同一输入语义不一致。`P/anthropic/convert.rs:1307`、`P/openai/convert.rs:766` |
| tool-result：TR-2 | Anthropic tool-role 路径确认 | 分支用 `..` 忽略显式 is_error，只识别非规范 `"error"` 信封；不识别 error-text/error-json。`P/anthropic/convert.rs:631、1312`。“所有 provider”范围未全量证明 |
| tool-result：TR-3 | 类型及 Google 路径确认 | tool_name 可选，构造器填 None，Google 回退为 tool_call_id。`C/content.rs:129、176`、`P/google/convert.rs:391`。远端拒绝仍是推断 |
| tool-definition：TOOLDEF-1 | 确认 | examples 为 `Vec<Value>`，Anthropic 用 `get("input").unwrap_or(...)` 猜测。`C/tool.rs:34`、`P/anthropic/prepare_tools.rs:304`；V4 要求 `{input: JSONObject}` |
| tool-definition：TOOLDEF-2 | 确认，但应归类为混层 | 当前 ToolChoice 是正确的用户层形态，却被直接用于 V4 CallOptions。缺的是 `prepare_tool_choice` 和独立 V4 类型。`C/tool.rs:178`；`A/prompt/prepare-tool-choice.ts:4` |
| tool-definition：TOOLDEF-3 | 静态确认 | core 无 ToolChoiceViolation 定义/检查；解析工具后直接收集。`C/generate.rs:659`。SDK 在 generate 和 stream 两条路径检查：`A/generate-text/generate-text.ts:1169`、`stream-language-model-call.ts:656` |
| reasoning：RSN-1 | 确认 | core 从固定 namespace 提升 signature；Google 优先使用该顶层字段。`C/response_messages.rs:31、130`、`P/google/convert.rs:247` |
| reasoning：RSN-2 | 确认 | 顶层 ReasoningPart 只有 text，转换丢 metadata。`C/result.rs:137`、`C/response_messages.rs:127` |
| reasoning：RSN-4 | 确认 | Google 明确把 thought 图片降级为普通 File。`P/google/model.rs:578、827`；core 无对应 reasoning-file 分支 |
| reasoning：RSN-12 | 静态确认 | Vertex-Claude thinking 事件 metadata 为 None；直连 Anthropic 的 signature-only block 在 started=false 时不输出。`P/vertex/anthropic_model.rs:484`、`P/anthropic/stream.rs:1238、1284` |
| reasoning：RSN-13 | 确认，需注明条件 | 没有 previous_response_id 绕过时，每个 reasoning part 单独追加同 id item。`P/openai/responses/convert.rs:158`。SDK 按 reasoningId 合并：`@ai-sdk/openai/src/responses/convert-to-openai-responses-input.ts:1167` |
| file-media：FILE-1 | Google 路径确认 | user 只处理 Image/File，其余跳过；assistant 文件也跳过。`P/google/convert.rs:185、203、353`。原完整 provider 矩阵未逐格核验 |
| file-media：FILE-2 | 数组编码确认，规范表述需收窄 | `Vec<u8>` 无 codec，确实输出整数数组。`C/content.rs:24、32`、`C/shared.rs:62`。但不能把 base64 描述为 SDK 对所有运行时文件的唯一表示 |
| file-media：FILE-3 | aimux 混乱确认；上游子断言证伪 | aimux 存在三类形状。但“AI SDK 全链路只有一种文件形状”不成立，详见下文 |
| file-media：FILE-4 | 确认 | generate/consume 的 File 只进入 files，不调用回放构建器。`C/generate.rs:433、708` |
| file-media：FILE-10 | 确认 | prompt 转换只是 clone；LanguageModel 无 supportedUrls 能力；未建立统一下载/媒体识别流程。`C/language_model_message.rs:52`、`C/language_model.rs:25` |
| source：SRC-1 | 确认 | 三处定义无 mediaType/filename；Google、Cohere 实际发 document source。`C/result.rs:79、145`、`C/stream_part.rs:169`、`P/cohere/model.rs:209` |
| source：SRC-2 | 确认 | 顶层 sources 丢 metadata，Cohere 确实产生 citation metadata。`C/generate.rs:694`、`P/cohere/model.rs:196` |
| message-envelope：MSG-ENV-1 | 确认 | role 与任意 content 独立组合；转换不校验；OpenAI tool-role 丢弃非 ToolResult。`C/message.rs:38`、`C/language_model_message.rs:52`、`P/openai/convert.rs:486` |
| message-envelope：MSG-ENV-2 | 确认 | 用户消息无 options，转换固定 None；replay 也明确丢弃。`C/message.rs:38`、`C/language_model_message.rs:60`、`C/replay.rs:960` |
| message-envelope：MSG-ENV-4 | 静态确认 | split_prompt 仅拆字符串/数组；InvalidPrompt 无构造点。`C/generate.rs:1206`、`C/error.rs:216`。SDK 的非空、system opt-in、schema 校验见 `A/prompt/standardize-prompt.ts:34` |
| message-envelope：MSG-ENV-5 | 确认，与 RSN-1 合并 | 同一 signature 提升和重复存储问题，不应另算独立根因 |
| message-envelope：MSG-ENV-6 | 确认，与 FILE-4/RSN-4 合并 | 文件回放缺失与缺少 custom/reasoning-file 类型共同造成 |
| stream-and-result：SR-1 | 确认，与 TC-1 合并 | 同一原始流与 core 流类型的混层问题 |
| stream-and-result：SR-2 | 确认 | 用户层仍使用 delta、V4 finishReason/usage，无 start-step/finish-step 等层次。`C/stream_part.rs:26、43` |
| stream-and-result：SR-3 | 确认 | 当前 provider content 六类、流十八类，缺少 custom/reasoning-file/tool-approval-request。`C/result.rs:40`、`C/stream_part.rs:17` |
| stream-and-result：SR-4 | 确认，与 SRC-1 合并 | source 三份定义及 document 字段缺失 |
| stream-and-result：SR-5 | 主要确认，需纠正部分解释 | 外部标签、大小写混用和 TokenUsage 声明问题成立；Reasoning metadata 必填 nullable 不是当前 serde/TS 不一致 |

对原盘点需要作以下明确修正：

- **证伪 TC-2 的子断言**：SDK DynamicToolCall 的 `error?: unknown` 不是必填；应区分公开类型允许范围与 core 解析器自身必须维持的状态不变量。
- **证伪 FILE-3 的子断言**：SDK 文件不是全链路单一结构。用户输入接受宽联合；V4 输入是 FileData；V4 输出只允许 data/url；core 输出是 GeneratedFile。
- **修正 SR-5**：Python 的内部标签适配会反向序列化为原外部标签，不能据此认定 Python 另有一套公共 wire。
- **收窄 TR-2**：不能把“tool-role 分支忽略 is_error”扩张为“所有角色都忽略”。Anthropic assistant server-tool-result 路径会读取它，见 `P/anthropic/convert.rs:751、787`。
- **修正 target**：不能要求所有 `ContentPart` 分支都带 providerMetadata。当前 SDK 的 core approval request/response 类型没有该字段。
- **修正 target**：source 不进入 responseMessages 是 SDK 的明确规则，不能把它与文件丢失一起修成“所有输出都回放”。见 `A/generate-text/to-response-messages.ts:30`。

本次没有发现可以整体撤销的 high 根因；被证伪的是以上局部断言和过度概括。

---

**统一协议应保留以下四层，并把 wire 编码作为横切规则。**

```mermaid
flowchart TD
    U["用户层 ModelMessage / ToolSet / GenerateOptions"]
    N["标准化、审批处理、文件准备、工具定义转换"]
    I["Provider 输入 LanguageModelV4Prompt / CallOptions"]
    M["LanguageModel 实现"]
    O["Provider 输出 V4Content / V4StreamPart"]
    C["Core 解析、校验、执行、聚合"]
    R["ContentPart / TextStreamPart / StepResult / GenerateTextResult"]
    H["responseMessages: AssistantModelMessage 或 ToolModelMessage"]

    U --> N --> I --> M --> O --> C --> R
    R --> H --> U
```

这四层应分别落到 `model_message`、`language_model::v4`、`generation` 等命名空间。**现有 `ContentPart` 名称留给 core 输出**，以对应 `ai/src/generate-text/content-part.ts`；用户输入改为按角色限定的 part 联合。

可以共享的包括 JSON 基础类型、provider namespace map、Source payload、Warning、文件数据叶子结构，以及语义完全相同的 text/reasoning payload。不能共用一个“大而全”的 part enum 再靠运行时 role 判断是否合法。

以下 Rust 均为设计草图；省略常规 derive、重复字段属性和实现体，不是可编译补丁。表中的 `?` 表示 JSON 属性可省略。

**基础类型应先解决 namespace、缺失值与二进制编码。**

```rust
pub type JsonValue = serde_json::Value;
pub type JsonObject = serde_json::Map<String, JsonValue>;
// 保持插入顺序的 map：上游是 JS 对象，键按插入顺序保留
// （`S4/shared-v4-provider-options.ts:24`、`S4/shared-v4-provider-reference.ts:20`）。
// 落地为 `IndexMap`（`aimux-core/src/shared.rs`）。
pub type NamespaceMap = IndexMap<String, JsonObject>;
pub type ProviderReference = IndexMap<String, String>;

// 与上游一样是同一结构的两个别名。
pub type ProviderOptions = NamespaceMap;
pub type ProviderMetadata = NamespaceMap;

// 运行时持有 bytes；JSON 始终编码为 base64 字符串。
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
pub struct Base64Bytes(
    #[serde(with = "base64_bytes")]
    pub Vec<u8>,
);

// 自定义 serde：字段缺失与显式 JSON null 必须能够区分。
pub enum Optional<T> {
    Missing,
    Present(T),
}
```

`Optional<T>` 的要求：

- `Default` 为 Missing。
- 字段使用 `#[serde(default, skip_serializing_if = "Optional::is_missing")]`。
- Present 的反序列化直接调用 `T::deserialize`。
- 对 `Optional<String>`，显式 null 不会被当成正常字符串。
- 对 `Optional<JsonValue>`，显式 null 保留为 `Present(Value::Null)`。

这样可以避免 `Option<Value>` 在反序列化时把“缺字段”和“值为 null”合并。普通运行时 API 可以继续用 Option；wire DTO 必须保留上游 JSONValue 的 null 语义。

落地形式(#232 C34)：`Option<Value>` 字段使用 `#[serde(default, deserialize_with = "crate::wire::present", skip_serializing_if = "Option::is_none")]`，`None` 即 Missing，`Some(Value::Null)` 即显式 null，序列化时各自写回。已覆盖上游为 `unknown` 的字段：各模型结果的 response/request `body`(`language-model-v4-generate-result.ts:41, :56` 等)、`APICallError.data`(`errors/api-call-error.ts:18`)与工具审批请求的 `inputSchemaInput`(`provider-utils` `types/tool-approval-request.ts:41`)。绑定同样区分：Python 不再以 `exclude_none` 序列化，`Any` 字段显式设为 `None` 时写出 null；Go 以 `json.RawMessage` 读取这些 body 与 API 调用错误的 `Error.Data`；Kotlin 以 `JsonValuePresentSerializer`、Swift 以 `KeyedDecodingContainer.decodeIfPresent(JSONValue.self)` 重载、Dart 以 `hasBody`/`hasInputSchemaInput` 保留显式 null；Java 的 `JsonNode` 字段由 Jackson 读成 `NullNode`。

namespace map 的顺序(#229 NP2-1)：Rust 侧 `NamespaceMap`/`SharedProviderReference` 按插入顺序读写，绑定侧也不得重排。Node(`JSON.parse`)、Python(`json.loads`/pydantic `dict`)、Java(Jackson `JsonNode`，`UploadFileResult.providerReference` 默认 `LinkedHashMap`)、Kotlin(`kotlinx.serialization` 的 `Map`)与 Dart(`jsonDecode` 的 `LinkedHashMap`)天然保序；Go 的 map 编码时按键排序，因此 `Tool.ProviderOptions`、`TranscriptionSessionOpts.ProviderOptions` 改为 `json.RawMessage`，`UploadFileResult.ProviderReference` 改为保存原始 JSON 的 `ProviderReference` 类型(以 `Get(provider)` 读取)。已知限制：Swift 的 `[String: String]` 与 `JSONValue.object` 是无序 `Dictionary`，经 `JSONEncoder` 写出时不保证顺序（§9.1 已知差距）。

生成的 JSON TypeScript DTO 对缺失属性使用 `?`。上游运行时的 `number | undefined` 可在 SDK facade 中恢复，但不能要求 JSON 对象携带不存在的 undefined。

provider options/metadata 的内部键完全透传，不执行 camelCase 改写。从 `model.provider()` 拆字符串推导 namespace 不作为通用规则；个别厂商包按上游各自的做法从 provider 名取 options 名（例如 `@ai-sdk/openai-compatible` 3.0.62 `openai-compatible-chat-language-model.ts:157-159`、`@ai-sdk/anthropic` 4.0.71 `anthropic-language-model.ts:373`），见下文衔接第 5 条。

**用户输入 `ModelMessage` 应按 role 建模。**

| role | content 类型 | 允许的 part |
|---|---|---|
| system | String | 无 part 数组 |
| user | String 或数组 | text、image、file |
| assistant | String 或数组 | text、custom、file、reasoning、reasoning-file、tool-call、tool-result、tool-approval-request |
| tool | 数组 | tool-result、tool-approval-response |

四种消息都允许消息级 `providerOptions?`。依据是 `U/*-model-message.ts`，尤其 `assistant-model-message.ts:25` 和 `tool-model-message.ts:17`。

```rust
#[derive(Serialize, Deserialize)]
#[serde(
    tag = "role",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum ModelMessage {
    System {
        content: String,
        #[serde(default, skip_serializing_if = "Optional::is_missing")]
        provider_options: Optional<ProviderOptions>,
    },
    User {
        content: UserContent,
        #[serde(default, skip_serializing_if = "Optional::is_missing")]
        provider_options: Optional<ProviderOptions>,
    },
    Assistant {
        content: AssistantContent,
        #[serde(default, skip_serializing_if = "Optional::is_missing")]
        provider_options: Optional<ProviderOptions>,
    },
    Tool {
        content: Vec<ModelToolPart>,
        #[serde(default, skip_serializing_if = "Optional::is_missing")]
        provider_options: Optional<ProviderOptions>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub enum UserContent {
    Text(String),
    Parts(Vec<ModelUserPart>),
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub enum AssistantContent {
    Text(String),
    Parts(Vec<ModelAssistantPart>),
}
```

用户输入叶子类型必须覆盖：

| part | 字段 |
|---|---|
| text | `text: String, providerOptions?` |
| image | `image: DataContent \| URL \| ProviderReference, mediaType?, providerOptions?`（上游已 `@deprecated`，改用 file，见 `U/types/content-part.ts:29`；仅作为输入接受） |
| file | `data: FileData \| DataContent \| URL \| ProviderReference, mediaType, filename?, providerOptions?` |
| reasoning | `text, providerOptions?` |
| reasoning-file | `data: data/url 文件数据或 DataContent/URL, mediaType, providerOptions?` |
| custom | `kind: NamespacedKind, providerOptions?` |
| tool-call | `toolCallId, toolName, input: JsonValue, providerExecuted?, providerOptions?` |
| tool-result | `toolCallId, toolName, output: ModelToolResultOutput, providerOptions?` |
| tool-approval-request | `approvalId, toolCallId, reason?, isAutomatic?, signature?, inputSchemaInput?` |
| tool-approval-response | `approvalId, approved, reason?, providerExecuted?` |

其中：

- 删除 reasoning 顶层 signature 和 tool-call 顶层 thoughtSignature；相关内容留在 provider namespace 中。
- 审批 request 的 `signature` 是另一个上游定义字段，**不能因删除 reasoning.signature 而一起删除**。
- `toolName` 在输入 ToolResult 中必填。
- 输入 ToolResult 不再携带 provider 输出层的 `isError/preliminary/dynamic`。
- 用户层支持原生 bytes、URL 对象等便利输入；跨 JSON 边界时转换为字符串或上游已有的 tagged FileData 形态。
- `ModelPrompt` 仍可作为字符串/消息数组的 untagged 联合，但 `instructions` 应支持字符串、SystemModelMessage 或其数组；`allowSystemInMessages` 按本地 SDK 默认 false 实现。

**provider 输入 `LanguageModelV4Prompt` 必须独立于用户输入。**

```rust
pub type LanguageModelV4Prompt = Vec<LanguageModelV4Message>;

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "role",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum LanguageModelV4Message {
    System {
        content: String,
        provider_options: Optional<ProviderOptions>,
    },
    User {
        content: Vec<V4UserPart>,
        provider_options: Optional<ProviderOptions>,
    },
    Assistant {
        content: Vec<V4AssistantPart>,
        provider_options: Optional<ProviderOptions>,
    },
    Tool {
        content: Vec<V4ToolPart>,
        provider_options: Optional<ProviderOptions>,
    },
}
```

上述每个 Optional 字段均展开为前述 default/skip 属性。各 role 的分支集合为：

| role | V4 part 集合 |
|---|---|
| system | String |
| user | text、file |
| assistant | text、file、custom、reasoning、reasoning-file、tool-call、tool-result |
| tool | tool-result、tool-approval-response |

重要差异：

- Image 在进入 provider 前转换为 File。
- V4 **输入** tool-call 的 input 仍是解析 JSON；String 要求属于 V4 **输出**。
- 用户消息中的 tool-approval-request 由 core 消费，不直接进入 V4 assistant prompt。
- tool-approval-response 仅为 provider 执行工具保留到 V4；宿主工具的审批由 core 处理。依据 `A/prompt/convert-to-language-model-prompt.ts:273、370`。

文件数据用共享叶子结构，并区分允许集合：

```rust
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineData {
    pub data: Base64Bytes,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UrlData {
    pub url: Url,
    #[serde(default, skip_serializing_if = "Optional::is_missing")]
    pub original_url: Optional<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum FileData {
    Data(InlineData),
    Url(UrlData),
    Reference { reference: ProviderReference },
    Text { text: String },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum GeneratedFileData {
    Data(InlineData),
    Url(UrlData),
}
```

普通 V4 输入 FilePart 使用完整 `FileData`，并有 `filename?`。V4 reasoning-file 输入，以及 V4 file/reasoning-file 输出，只使用 data/url 子集。现有输出 FileData 允许 reference/text 的范围过宽。

用户层 `ContentPart` 的文件部件已落地为上游 `FilePart`(#232 C35，`provider-utils` `types/content-part.ts:62-102`)：只有 `file` 一个标签，`data` 为 `FilePartData` = 带标签的 `FileData` | 字符串(base64 或 URL) | 裸 `ProviderReference`；`reasoning-file` 的 `data` 为 `ReasoningFilePartData` = data/url 标签 | 字符串。`file-base64`/`file-url`/`file-reference` 已删除。转换为 V4 prompt 时按 `convertToLanguageModelV4FilePart`(`ai` `prompt/file-part-data.ts:89-141`)：字符串能解析为 URL 即为 URL(规范化后与原文不同则保留 `originalUrl`)，否则为 base64；`data:` URL 拆为内联数据，其媒体类型优先于部件的 `mediaType`；`{type:'data'}` 内出现 `data:` URL 报错(上游 `InvalidDataContentError`，此处为 `AI_InvalidPromptError`)。响应消息中的 file/reasoning-file 部件按 `to-response-messages.ts:69-84` 写成裸 base64 字符串。

`originalUrl?` 也必须补齐，依据 `S4/shared-v4-file-data.ts:25`。

工具结果输出应成为受判别的联合：

```rust
#[derive(Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum V4ToolResultOutput {
    Text {
        value: String,
        provider_options: Optional<ProviderOptions>,
    },
    Json {
        value: JsonValue,
        provider_options: Optional<ProviderOptions>,
    },
    ExecutionDenied {
        reason: Optional<String>,
        provider_options: Optional<ProviderOptions>,
    },
    ErrorText {
        value: String,
        provider_options: Optional<ProviderOptions>,
    },
    ErrorJson {
        value: JsonValue,
        provider_options: Optional<ProviderOptions>,
    },
    Content {
        value: Vec<V4ToolResultContent>,
    },
}
```

`V4ToolResultContent` 只有：

- text：`text, providerOptions?`
- file：`data: FileData, mediaType, filename?, providerOptions?`
- custom：`providerOptions?`

最后这个 custom **没有 kind 字段**，不能与消息顶层 CustomPart 合并。

用户层 `ModelToolResultOutput` 的外层结构相同，但 content 数组还包含当前 SDK 声明的 `file-data/file-url/file-id/file-reference/image-data/image-url/image-file-id/image-file-reference`。这些在上游都已标 `@deprecated`（`U/types/content-part.ts:361-517`，ai 侧 `prompt/convert-to-language-model-prompt.ts:41-42` 注明 file-id、image-file-id 在 v8 移除），但仍是当前上游输入面的组成部分：应由统一转换函数归一化后接受，aimux 自己不生成；不能因为“不保留 aimux 兼容”而误删上游接口。

工具定义分成两套：

| 层 | 模型 |
|---|---|
| 用户层 | `ToolSet = name → ToolDefinition`，包含 function/dynamic/provider，schema、execute、toModelOutput、审批及生命周期 callback、title、metadata、context 等 |
| V4 层 | FunctionTool / ProviderTool 的纯数据联合 |

V4 字段：

```rust
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputExample {
    pub input: JsonObject,
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum LanguageModelV4Tool {
    Function {
        name: String,
        input_schema: JsonSchema,
        description: Optional<String>,
        input_examples: Optional<Vec<InputExample>>,
        strict: Optional<bool>,
        provider_options: Optional<ProviderOptions>,
    },
    Provider {
        id: NamespacedKind,
        name: String,
        args: JsonObject,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum LanguageModelV4ToolChoice {
    Auto,
    None,
    Required,
    Tool { tool_name: String },
}
```

用户 ToolChoice 保留字符串/对象混合形态，通过 `prepare_tool_choice` 转为上面的 V4 对象联合。用户运行时 ToolDefinition 不能直接 derive 成 V4Tool，更不能序列化 execute 等回调。

V4 CallOptions 应包含上游的 `prompt/maxOutputTokens/temperature/stopSequences/topP/topK/presencePenalty/frequencyPenalty/responseFormat/seed/tools/toolChoice/includeRawChunks/headers/reasoning/providerOptions`；abortSignal 是运行时句柄。core retry、timeout、recording、session 等放在调用上下文中，避免继续混入 V4 DTO。`responseFormat` 改成 `{type:"text"}` 或 `{type:"json",schema?,name?,description?}`。

**provider 输出采用完整 V4 content 与 stream part。**

```rust
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct V4ToolCallPayload {
    pub tool_call_id: String,
    pub tool_name: String,
    pub input: String,
    pub provider_executed: Optional<bool>,
    pub dynamic: Optional<bool>,
    pub provider_metadata: Optional<ProviderMetadata>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct V4ToolResultPayload {
    pub tool_call_id: String,
    pub tool_name: String,
    pub result: NonNullJsonValue,
    pub is_error: Optional<bool>,
    pub preliminary: Optional<bool>,
    pub dynamic: Optional<bool>,
    pub provider_metadata: Optional<ProviderMetadata>,
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "sourceType",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum SourcePayload {
    Url {
        id: String,
        url: String,
        title: Optional<String>,
        provider_metadata: Optional<ProviderMetadata>,
    },
    Document {
        id: String,
        media_type: String,
        title: String,
        filename: Optional<String>,
        provider_metadata: Optional<ProviderMetadata>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum LanguageModelV4Content {
    Text(TextOutputPayload),
    Reasoning(ReasoningOutputPayload),
    Custom(CustomOutputPayload),
    File(V4FilePayload),
    ReasoningFile(V4FilePayload),
    Source(SourcePayload),
    ToolCall(V4ToolCallPayload),
    ToolResult(V4ToolResultPayload),
    ToolApprovalRequest(V4ToolApprovalRequestPayload),
}
```

`SourcePayload` 在 content、stream、独立 Source 输出中复用；独立 Source 包装仍输出 `type:"source"`。不能把 payload 的 `sourceType` 当成完整 Source 对象而漏掉 `type`。

其他 payload 字段如下：

| payload | 字段 |
|---|---|
| Text / Reasoning | `text, providerMetadata?` |
| Custom | `kind, providerMetadata?` |
| File / ReasoningFile | `mediaType, data: GeneratedFileData, providerMetadata?` |
| ToolApprovalRequest | `approvalId, toolCallId, providerMetadata?` |

`LanguageModelV4StreamPart` 完整覆盖 **21 类事件**：

| 事件 | 字段 |
|---|---|
| text-start / text-end | `id, providerMetadata?` |
| text-delta | `id, delta, providerMetadata?` |
| reasoning-start / reasoning-end | `id, providerMetadata?` |
| reasoning-delta | `id, delta, providerMetadata?` |
| tool-input-start | `id, toolName, providerExecuted?, dynamic?, title?, providerMetadata?` |
| tool-input-delta | `id, delta, providerMetadata?` |
| tool-input-end | `id, providerMetadata?` |
| tool-call / tool-result / tool-approval-request | 复用上述 V4 payload |
| custom / file / reasoning-file / source | 复用上述 V4 payload |
| stream-start | `warnings` |
| response-metadata | `id?, timestamp?, modelId?`，flatten 共享 metadata |
| finish | `usage: V4Usage, finishReason: V4FinishReason, providerMetadata?` |
| raw | `rawValue` |
| error | `error` |

所有 enum 使用内部 `type`，标签 kebab-case，payload 字段 camelCase。provider tool-call **不包含** invalid、error、toolMetadata、thoughtSignature。

provider 结果结构为：

```text
LanguageModelV4GenerateResult {
  content: V4Content[],
  finishReason: { unified, raw? },
  usage: V4Usage,
  warnings: Warning[],
  providerMetadata?,
  request?: { body? },
  response?: { id?, timestamp?, modelId?, headers?, body? }
}

LanguageModelV4StreamResult {
  stream: V4StreamPart 流,
  request?: { body? },
  response?: { headers? }
}
```

V4 usage 必须拆成不同输入/输出计数结构：

```text
inputTokens:  { total?, noCache?, cacheRead?, cacheWrite? }
outputTokens: { total?, text?, reasoning? }
raw?: JSONObject
```

未知计数不填零；用户层 usage 通过显式转换得到。不能继续让同一个 TokenUsage 同时允许输入 reasoning 和输出 cacheWrite。

错误应区分：

- 调用建立失败：`do_generate/do_stream` 返回 Err。
- provider 协议内错误：`{type:"error",error:...}`。
- 流读取/传输失败：可由 Rust TryStream 的 Err 表示，等价于 JS ReadableStream 的读取失败。

不应仅根据 SDK 的 `ReadableStream<Part>` 类型就断言“它没有流失败通道”，进而机械删除 Rust 的所有 Err。需要删除的是当前同一错误被不同绑定随意转换为不同通道的行为。

**core 输出必须拥有自己的 `ContentPart` 和 `TextStreamPart`。**

core ToolCall 的 input 是解析后的值；provider raw input String 在解析、校验、repair 之前一直保持原文。

解析结果要等于上游 `JSON.parse` 的值(`A/generate-text/parse-tool-call.ts:116`、`:256`，provider-utils `secure-json-parse.ts:31`)。JS 只有一种数字类型，`JSON.stringify(JSON.parse("1e2"))` 是 `100`；serde_json 却把带小数点或指数的数字保存为 `f64`，写回时是 `100.0`。落地方式(最小改动)：只在工具输入文本解析处(`parse_input_text`，有效与非法调用共用)遍历一次解析结果，把有限、整数值、绝对值小于 1e21 的 `f64` 换成 JS 会写出的整数：`f64` 的 `Display` 与 JS `Number::toString` 一样给出最短往返数字再补零(`2 ** 60` 写作 `1152921504606847000`)，`-0` 写作 `0`。其余数字不动：非整数与 1e21 以上的数 serde_json 的写法本来就与 JS 相同(`1.5`、`1e+300`)；约 1.8e19 到 1e21 之间的整数值超出 `i64`/`u64`，没有 `arbitrary_precision` 时无法表示，仍写成浮点(已知差异)。不带小数点或指数、但超过 2^53 的整数字面量由 serde_json 精确保存，而 JS 会舍入到最近的 double，也是已知差异(#229 item 10)。

| core 类型 | 字段与约束 |
|---|---|
| StaticToolCall | `toolCallId, toolName, input, providerExecuted?, providerMetadata?, toolMetadata?, title?, dynamic?:false, invalid?:false`；无 error |
| DynamicToolCall | 同上，`dynamic:true, invalid?:bool, error?` |
| TypedToolResult | `toolCallId, toolName, input, output, providerExecuted?, providerMetadata?, toolMetadata?, dynamic?:false`（static）/ `dynamic:true`（dynamic）`, preliminary?, title?` |
| TypedToolError | `toolCallId, toolName, input, error, providerExecuted?, providerMetadata?, toolMetadata?, dynamic?:false`（static）/ `dynamic:true`（dynamic）`, title?` |
| ToolApprovalRequestOutput | `approvalId, toolCall: TypedToolCall, reason?, isAutomatic?, signature?` |
| ToolApprovalResponseOutput | `approvalId, toolCall: TypedToolCall, approved, reason?, providerExecuted?` |
| ToolOutputDenied | `toolCallId, toolName, providerExecuted?, dynamic?:false` |

静态/动态工具调用应在 Rust 内部用不同类型或受验证的联合表示；wire 仍按 SDK 的 `dynamic` 字段编码，不新增 `status` 或额外标签。

core 自己可以用 `ParseOutcome::Invalid { error, ... }` 保证解析失败一定携带错误，但不能把这个内部不变量误称为 SDK DynamicToolCall 的静态类型要求。

provider deferred tool result 可能没有本轮可关联的调用输入，SDK 会设置 `input: undefined`，见 `A/generate-text/convert-language-model-content.ts:87`。只有对应工具是 provider 工具且声明了 `supportsDeferredResults` 时才允许这种结果，否则报 “Tool call … not found”（同文件 `:96-103`）。aimux 的 `ProviderTool` 带同名可选字段 `supportsDeferredResults`（`aimux-core/src/tool.rs`），规则与上游相同；上游由工具工厂设置它，带它的是 Anthropic 的 web_search、web_fetch、code_execution（20250825、20260120）、tool_search、advisor 和 `openai.programmatic_tool_calling`。wire 必须能表示这种缺失，不能凭空填 `{}` 或 null。

GeneratedFile 使用一个数据来源：

```rust
pub struct GeneratedFile {
    bytes: Arc<[u8]>,
    media_type: String,
    provider_metadata: Optional<ProviderMetadata>,
}

// API：base64()、bytes()/uint8Array()、media_type()。
// wire DTO：{ base64, mediaType, providerMetadata? }。
// 不同时存储可独立修改的 base64 与 byte array。
```

V4 file URL 在进入 core GeneratedFile 前按上游行为下载，见 `A/generate-text/resolve-generated-file-data.ts:14`。普通生成文件与 reasoning 文件分别进入相应输出分支。

已落地(#232 C46，`ai` `generate-text/generated-file.ts:10-32`)：`GeneratedFile` 的 JSON 为 `{base64, mediaType, providerMetadata?}`，`files[]` 与 content/stream 的 `file`/`reasoning-file` 部件均为 `{type, file: GeneratedFile, providerMetadata?}`(`convert-language-model-content.ts:55-70`、`stream-language-model-call.ts:569-590`)；部件的 `providerMetadata` 留在部件上，文件本身不带。provider 层仍用 `LanguageModelFile` = `{mediaType, data: GeneratedFileData, providerMetadata?}`(V4 `LanguageModelV4File`)。与上游的已知差异：上游流中的文件对象是 `DefaultGeneratedFileWithType`，`JSON.stringify` 时多一个 `type:'file'` 字段，aimux 不输出该字段。

core `ContentPart` 为 **11 类**：

```rust
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ContentPart {
    Text(TextOutputPayload),
    Custom(CustomOutputPayload),
    Reasoning(ReasoningOutputPayload),
    ReasoningFile(GeneratedFileOutputPayload),
    Source(SourcePayload),
    File(GeneratedFileOutputPayload),
    ToolCall(TypedToolCallPayload),
    ToolResult(TypedToolResultPayload),
    ToolError(TypedToolErrorPayload),
    ToolApprovalRequest(ToolApprovalRequestOutputPayload),
    ToolApprovalResponse(ToolApprovalResponseOutputPayload),
}
```

这里的 file payload 是 `{file: GeneratedFile, providerMetadata?}`。`tool-output-denied` 属于 TextStreamPart，不应擅自加入当前 SDK ContentPart。

`TextStreamPart` 完整覆盖上游 **26 类**事件，其中关键差异为：

| 事件 | core 形态 |
|---|---|
| text-delta / reasoning-delta | `id, text, providerMetadata?`，字段是 text(#229 B9 已落地；provider 层 StreamPart 仍为 delta) |
| tool-input-delta | 仍为 `id, delta, providerMetadata?` |
| tool-input-start | 在 V4 字段上增加 `toolMetadata?` |
| tool-call/result/error | core 解析及执行后的类型 |
| file/reasoning-file | `{file: GeneratedFile, providerMetadata?}` |
| source/custom | 复用对应输出 payload |
| tool-output-denied | 对应上表 |
| tool-approval-request/response | 使用完整 core toolCall 对象 |
| start | 无额外字段 |
| start-step | `request, warnings` |
| finish-step | `response, usage, performance, finishReason, rawFinishReason?, providerMetadata?` |
| finish | `finishReason, rawFinishReason?, totalUsage` |
| abort | `reason?` |
| error/raw | `error` / `rawValue` |

`finish-step.response` 按上游排除 `messages` 和 `body`，不能直接 flatten 完整 StepResult.response。其余 start/end 事件保持对应 id 和 metadata。

**StepResult 与最终结果共享事实存储，但不能用同一个 struct 强行抹平上游差异。**

建议 StepResult 保存：

```text
callId
stepNumber
model: { provider, modelId }
toolsContext
runtimeContext
content: ContentPart[]
finishReason: FinishReasonUnified
rawFinishReason?
usage: LanguageModelUsage
performance: StepResultPerformance
warnings?
request: { messages?: ModelMessage[], body? }
response: {
  messages: ResponseMessage[],
  id,
  timestamp,
  modelId,
  headers?,
  body?
}
providerMetadata?
```

以下字段通过 content 派生，不再独立维护：

```text
text
reasoning
reasoningText?
files
sources
toolCalls / staticToolCalls / dynamicToolCalls
toolResults / staticToolResults / dynamicToolResults
```

派生出的元素仍是上游的带标签对象(#229 NP2-7 已落地)：`toolCalls[]` 与审批请求的 `toolCall` 是 `TypedToolCall`，带 `type: "tool-call"`(`A/generate-text/tool-call.ts:8-14`、`A/generate-text/tool-approval-request-output.ts:20`)；`sources[]` 是 `Source` = `LanguageModelV4Source`，带 `type: "source"`(`A/types/language-model.ts:92`、`V4/language-model-v4-source.ts:8`、`:36`)。aimux 的 `ToolCall`/`Source` 本身不带标签(在 `content` 与流中由联合写出)，独立出现的字段经 `wire::typed`/`wire::typed_vec` 写出标签，标签在最前；读取时缺标签可接受(旧 JSON)，标签不符则报错。TypeScript 侧对应 `TypedToolCall`、`TypedSource`。修复函数参数里的 `toolCall` 与 `applyToolCallRepair` 的结果同样带 `type: "tool-call"`(上游 `LanguageModelV4ToolCall`，`V4/language-model-v4-tool-call.ts:7`)。各绑定的独立 ToolCall/RawToolCall/Source 类型同样写出标签。

`StepResultPerformance` 不能遗漏本地 SDK 已有字段：

```text
effectiveOutputTokensPerSecond
outputTokensPerSecond?
inputTokensPerSecond?
effectiveTotalTokensPerSecond
stepTimeMs
responseTimeMs
toolExecutionMs: map<toolCallId, milliseconds>
timeToFirstOutputMs?
timeBetweenOutputChunksMs?: { min, p10, median, avg, p90, max }
```

一个容易误判的上游差异是：

- `StepResult.reasoning` 为输入形态 `ReasoningPart | ReasoningFilePart`，使用 `providerOptions`。
- `GenerateTextResult.reasoning` 为输出形态 `ReasoningOutput | ReasoningFileOutput`，使用 `providerMetadata`。

分别见 `A/generate-text/step-result.ts:187` 和 `A/generate-text/generate-text-result.ts:54`。应共享转换函数，不能直接将两者定义为一个别名。

最终 `GenerateTextResult` 持有 `steps`、累计 usage、初始审批响应消息及 output；其余通过 getter 或生成的 wire snapshot 派生：

| 字段 | 当前本地 SDK 的聚合规则 |
|---|---|
| content | 所有步骤 content 拼接 |
| files、sources、toolCalls、toolResults 及静态/动态子集 | 所有步骤拼接 |
| text、reasoning、reasoningText | 最后一步 |
| finishReason、rawFinishReason、providerMetadata、request、response | 最后一步 |
| warnings | 所有步骤合并 |
| usage | 累计 usage |
| totalUsage | 累计 usage |
| responseMessages | 初始响应消息 + 所有步骤 `response.messages` |
| finalStep | 最后一步 |
| output | 按 Output 配置得到的最终输出；没有输出时按 SDK 行为报错 |

这不是旧版本常见的“usage 等于最后一步”。依据 `A/generate-text/generate-text.ts:1714`，尤其 `:1797`。

表中 reasoning、reasoningText、totalUsage、request、response、providerMetadata 等便捷字段在上游已标 `@deprecated`，推荐改读 `finalStep.*` 与 `usage`（ai 7.0.127 `A/generate-text/generate-text-result.ts:52-160`；`StreamTextResult` 同样，`fullStream` 也已 deprecated、改用 `stream`，见 `A/generate-text/stream-text-result.ts:148-330`）。aimux 的规范结果以 `steps`、`final_step`、`usage` 为准，Rust 上的这些便捷 getter 同样标 `#[deprecated]`，wire snapshot 照上游保留这些字段，不为它们另立事实。

`StreamTextResult` 是拥有流及完成结果的运行时对象。流完成后使用相同 StepResult/最终聚合逻辑，不再维护 `StreamTextResultAggregated` 的另一套字段定义。对象输出使用同一 Output/结果机制；现有 `GenerateObjectResult` 的重复 raw 镜像结构应删除。

---

**层间转换应形成明确的函数边界。**

```rust
fn standardize_prompt(
    input: PromptInput,
) -> Result<StandardizedPrompt, InvalidPromptError>;

async fn convert_to_language_model_prompt(
    prompt: &StandardizedPrompt,
    model: &dyn LanguageModel,
    assets: &dyn AssetResolver,
    approvals: &ApprovalState,
) -> Result<LanguageModelV4Prompt, PromptConversionError>;

async fn prepare_tools(
    tools: &ToolSet,
    context: &ToolContext,
) -> Result<Vec<LanguageModelV4Tool>, ToolPreparationError>;

fn prepare_tool_choice(
    choice: &ModelToolChoice,
) -> LanguageModelV4ToolChoice;

async fn parse_tool_call(
    raw: &V4ToolCallPayload,
    tools: &ToolSet,
    repair: Option<&dyn ToolCallRepair>,
) -> ParsedToolCallOutcome;

async fn convert_language_model_content(
    content: Vec<LanguageModelV4Content>,
    context: &mut GenerationContext,
) -> Result<Vec<ContentPart>, GenerationError>;

fn convert_language_model_stream(
    stream: V4Stream,
    context: GenerationContext,
) -> TextStream;

fn as_language_model_usage(
    usage: &LanguageModelV4Usage,
) -> LanguageModelUsage;

async fn create_tool_model_output(
    call: &TypedToolCall,
    outcome: &ToolExecutionOutcome,
    tool: &ToolDefinition,
) -> Result<ModelToolResultOutput, GenerationError>;

async fn to_response_messages(
    content: &[ContentPart],
    tools: &ToolSet,
) -> Result<Vec<ResponseMessage>, GenerationError>;

fn aggregate_steps(
    steps: Vec<StepResult>,
    initial_messages: Vec<ResponseMessage>,
    output: OutputState,
) -> GenerateTextResult;
```

这些函数还必须承担以下具体规则：

1. **prompt 标准化**：非空检查、role/content 校验、instructions 展开、system opt-in，以及 prompt/messages 互斥。
2. **文件准备**：Image→File、data URL 解析、保留 originalUrl、依据模型 supportedUrls 决定是否下载、mediaType 检测、provider reference 解析。
3. **工具消息整理**：合并相邻 tool 消息，并按上游规则把前一条消息的 options 下沉至最后一个 part；检查缺失工具结果，考虑审批和 providerExecuted。
4. **工具调用解析**：只在 core parse/schema/repair；V4 raw input 不预解析、不猜测对象还是字符串。空字符串或只有空白的 input 按 `{}` 交给 schema 校验（同上游，`A/generate-text/parse-tool-call.ts:203-204`、`:254-255`）。
5. **流聚合**：以 `(事件类别, block id)` 定位 text/reasoning block，保留首次出现顺序，并按上游规则合并 metadata；不能只维护一个当前 text/reasoning 缓冲。
6. **工具结果关联**：按 toolCallId 关联 input；支持 deferred provider results；isError 映射为 core tool-error；preliminary 事件可交给流消费者，但不纳入最终持久内容。
7. **完成校验**：generate 与 stream 共用 ToolChoiceViolation 检查。
8. **回放构建**：从规范 core content 派生，不能再与 reasoning 顶层聚合共用一个有损 builder。

`to_response_messages` 的规则应逐条对齐 `A/generate-text/to-response-messages.ts`：

| 输出内容 | 回放位置或处理 |
|---|---|
| text/custom/reasoning/file/reasoning-file/tool-call | assistant |
| provider 执行的 tool-result/tool-error | assistant |
| 宿主执行的 tool-result/tool-error | tool |
| tool-approval-request | assistant，使用 toolCallId 等输入形态 |
| tool-approval-response | tool |
| 拒绝审批 | 追加 execution-denied 工具结果 |
| source | 不进入 prompt |
| 空 text | 过滤 |
| 空 reasoning | 保留（上游无条件保留，只过滤空 text，`A/generate-text/to-response-messages.ts:43`） |
| 非法调用的非对象 input | 回放时写为 `{}`（同文件 `:93-94`） |
| tool-approval-request 的 inputSchemaInput | 仅当与调用 input 按 `isDeepEqualData` 不相等时写入（同文件 `:133-146`，`A/util/is-deep-equal-data.ts:8-48`） |
| tool 消息中的结果 | 按对应 tool-call 的出现顺序排列，未知调用的结果排在最后（同文件 `:220`、`:230-265`） |
| tool-error 的 output | assistant 中按 json 错误、tool 消息中按 text 错误编码（同文件 `:122`、`:203`） |
| providerMetadata | 映射为对应 part 的 providerOptions |
| file/reasoning-file | 回放使用 base64 数据并保留 part metadata |

responseMessages 是 `AssistantModelMessage | ToolModelMessage` 的子集联合，不应返回任意 role 的 ModelMessage 数组。

---

**wire 决策采用 AI SDK 字段形态，并明确 JSON 适配边界。**

建议直接确定以下规则，无须保留 aimux 旧协议别名：

| 项目 | 决策 |
|---|---|
| 对象字段 | camelCase |
| 内容、流事件等 `type` 标签 | kebab-case |
| 消息判别 | `role` |
| source 子判别 | `sourceType` |
| Role、FinishReason、ReasoningEffort | 对应上游字符串 |
| 用户 content / prompt | 保留上游字符串或数组的 untagged 形态 |
| 用户 ToolChoice / V4 ToolChoice | 各自保持上游形态，通过转换连接 |
| 二进制 | JSON 中为 base64 字符串；原生 API 可暴露 bytes |
| URL | JSON 字符串；V4 UrlData 保留 originalUrl? |
| timestamp | RFC 3339 / ISO 8601 字符串；语言 API 恢复日期类型 |
| undefined | JSON 属性省略 |
| JSONValue 的 null | 原样保留 |
| opaque provider 对象 | 保留原键名与值，不参与全局改名 |
| unknown / Error | JSON 值原样保留；原生错误走统一结构化错误适配 |
| callback、Stream、AbortSignal 等 | 运行时桥接，不序列化为业务 DTO |
| 非 JSON 宿主对象跨 ABI | 显式转换或报告序列化错误，不能静默 stringify |

这些规则是 **aimux 的 AI SDK JSON 适配规范**，不能宣称是直接 `JSON.stringify` 任意 SDK 实例的结果。例如 GeneratedFile 含 getter 和内部缓存字段，必须通过 DTO 导出。

timestamp 已落地(#232 C48)：core 的 `Timestamp` 对应上游 `Date`，按 UTC 毫秒精度保存，序列化为 `toISOString()` 形式(`2025-03-06T13:50:19.000Z`)，反序列化只接受 RFC 3339 日期时间(任意时区与小数位，读入后即 `new Date(text).toISOString()`)，其他文本报错。provider 按上游构造：`created` 秒数为 `new Date(created * 1000)`，Bedrock 取 `Date` 响应头。语言绑定的 wire 类型仍是字符串，文档说明用各语言的 ISO 8601 解析器读取；恢复原生日期类型尚未落地。

同一工具调用在三个阶段的 JSON 应明确不同：

```json
{
  "type": "tool-call",
  "toolCallId": "call_1",
  "toolName": "weather",
  "input": "{\"city\":\"Shanghai\"}",
  "providerExecuted": false
}
```

上例是 V4 输出。core 解析后：

```json
{
  "type": "tool-call",
  "toolCallId": "call_1",
  "toolName": "weather",
  "input": {"city": "Shanghai"}
}
```

回填输入消息：

```json
{
  "role": "assistant",
  "content": [
    {
      "type": "tool-call",
      "toolCallId": "call_1",
      "toolName": "weather",
      "input": {"city": "Shanghai"},
      "providerExecuted": false
    }
  ]
}
```

工具结果也保留三层差异：

```text
V4 输出:
{type:"tool-result", toolCallId, toolName, result, isError?, ...}

Core 输出:
{type:"tool-result", toolCallId, toolName, input, output, ...}
或
{type:"tool-error", toolCallId, toolName, input, error, ...}

回放输入:
{type:"tool-result", toolCallId, toolName,
 output:{type:"json",value:...}, providerOptions?}
```

文件和 source 示例：

```json
{
  "role": "user",
  "providerOptions": {
    "anthropic": {"cacheControl": {"type": "ephemeral"}}
  },
  "content": [
    {
      "type": "file",
      "mediaType": "application/pdf",
      "filename": "report.pdf",
      "data": {"type": "data", "data": "JVBERi0xLjcK"}
    }
  ]
}
```

```json
{
  "type": "source",
  "sourceType": "document",
  "id": "src_1",
  "mediaType": "text/plain",
  "title": "检索文档",
  "filename": "notes.txt",
  "providerMetadata": {
    "cohere": {"start": 0, "end": 12}
  }
}
```

```json
{
  "type": "reasoning-file",
  "file": {
    "base64": "iVBORw0KGgo=",
    "mediaType": "image/png"
  },
  "providerMetadata": {
    "google": {"thoughtSignature": "opaque"}
  }
}
```

---

**绑定生成应以 Rust 协议声明为唯一维护源，生成器负责所有语言的字段、联合和 codec。**

建议生成链路：

```text
Rust 协议类型及 wire 属性
        ↓
协议描述 / JSON Schema / 字段与联合清单
        ↓
TS、Go、Java、Kotlin、Swift、Dart、Python DTO 与 codec
        ↓
各语言手写的运行时 facade
```

具体约束：

- 不再手写第二份消息 enum、result struct 或字段名映射。
- Schema 是生成物，不与 Rust 同时人工维护。
- 自定义 serde 类型必须同时提供生成描述：Optional、base64、ToolChoice、受约束静态/动态工具调用、日期和错误。
- ~~`ts-rs` 可以继续生成原生 Rust DTO 的 TS 声明~~（**§0.5 已裁定不采纳**：ts-rs 与 `scripts/gen_*` 全部退役，第一部分 §6.5 的 descriptor + manifest 生成链是唯一生成来源；生成链落地前 ts-rs 保留为过渡，见 §0.5；#268 已落地并删除 ts-rs）。若日后重新引入任何 TS 生成器，必须与同源 schema/serde fixture 校验，不能只靠 `derive(TS)` 推断自定义行为。
- Go 不再用 RawMessage 代替已知协议联合；opaque JSON 字段才使用通用 JSON 类型。
- Java/Kotlin 不再为必填字段默认填空字符串、空对象。
- Python/Dart 不再对同一 providerMetadata 字段一处接受 Any、一处强制字典。
- 未知字段、未知 variant 的处理策略由生成器统一；不能某语言报错、某语言静默变为空内容。
- bytes/date/native error/async stream/工具回调属于 facade 的语言适配，DTO 字段仍全部生成。
- 运行时 toolsContext/runtimeContext 的宿主对象保留在 facade；只有明确可序列化的数据进入 wire snapshot，不能把函数或句柄伪装成 JSON。

验收应围绕真实契约建立：

| 验收 | 必须覆盖 |
|---|---|
| variant 完整性 | 四种角色、各角色合法 part、V4 9 类 content/21 类流事件、core 11 类 content/26 类流事件 |
| 跨语言往返 | Rust serialize → 各语言 decode/encode → Rust decode；比较规范 JSON |
| optional/null | 缺失、null、false、0、空字符串、空数组、空对象分别测试 |
| 二进制 | 空数据、0/255 字节、非 ASCII、原始 bytes/base64 同值 |
| options/metadata | 双层对象约束、多个 namespace、深层任意 JSON、嵌套 null |
| 工具调用 | 原始合法/非法 JSON、空或空白参数、合法字符串参数、repair、static/dynamic、deferred result |
| 消息回放 | 生成图片、reasoning-file、signature-only reasoning、provider/server tools、审批拒绝 |
| 流状态 | 交错 block id、metadata 增量、preliminary、finish-step/finish、abort/transport failure |
| SDK 行为对照 | 相同 fixtures 比较本地 AI SDK 的标准化与 responseMessages 输出 |
| 生成完整性 | 缺失、过期、多余的生成文件全部使 CI 失败 |

这是后续实施验收要求，本次没有运行这些检查。

---

**删除与合并清单应按语义边界执行。**

| 当前项 | 处理 |
|---|---|
| `content::ContentPart` 同时用于用户/provider 输入 | 删除；替换为按角色的 Model part 与 V4 prompt part |
| `ModelMessage {role,content}` | 替换为 role-tagged enum |
| `LanguageModelPromptMessage {role,Vec<ContentPart>}` | 替换为 V4 role-tagged enum，system content 为 String |
| `ContentPart::FileBase64/FileUrl/FileReference` | 合并到输入 FilePart.data；Image 保留在用户层 |
| `FileBytes` 的 Binary/Base64 外部标签 | 删除 wire 标签，改 base64 codec；运行时仍可保留 bytes |
| `GenerateContent` | 替换为完整 `LanguageModelV4Content` |
| 当前唯一 `StreamPart` | 拆为 `LanguageModelV4StreamPart` 与 `TextStreamPart` |
| `RawToolCall` | 与 V4ToolCall 的原始 payload 合并或使用明确 newtype；repair context 引用它 |
| 工具 input 兼容反序列化、`raw_tool_input` 猜测 | 删除 |
| 输入 `ToolResult.result` 和 `output` alias | 删除，使用必填 typed output |
| 简化 `tool::ToolResult` | 删除，分别使用 V4 output、core outcome、prompt ToolResult |
| 顶层 reasoning.signature / tool thoughtSignature | 删除；provider namespace 是唯一来源 |
| `result::ReasoningPart/SourcePart/FilePart` | 删除有损镜像，改为规范 content 的投影 |
| 三份 Source 字段 | 合并为一个 source payload/联合 |
| `StreamPart::ResponseMetadata` 内联复制 | 复用统一 metadata payload |
| `ProviderMetadata=Value`、各处 map/value options | 合并到共享 namespace map；输入/输出是同一结构的两个别名，与上游一致 |
| 工厂 `ProviderOptions` | 按第一部分 §3.3 改为各包 `XxxProviderSettings`，避免与消息 options 混淆 |
| 共用 `TokenUsage` | 拆 V4 input/output details；用户 Usage 另有显式映射 |
| `StreamTextResultAggregated` | 删除，流完成走同一结果聚合模型 |
| `GenerateObjectResult` 重复结果字段 | 删除重复事实，使用统一 Output/结果机制 |
| `GenerateTextResult.raw` 及可独立修改的 metadata 镜像 | 从规范公共结果移除；原始 provider 信息放诊断/recording |
| `ResponseMessageBuilder` 同时聚合 reasoning 与回放 | 替换为 content accumulator + `to_response_messages` |
| 手写跨语言外部标签编解码和消息镜像 | 全部改为生成 |
| `aimux-stream::ToolCallStreamPart` | 删除；公共 tracker 一并删除，OpenAI chat 一族的流在内部累积工具调用并直接输出规范 stream part（RFC-0042 §4），`aimux-stream` 只做 SSE 解码，不引入任何协议类型 |

---

**与 provider→model 重构的衔接应共用边界，而不是互相等待。**

第一部分已把 core 分为 Provider/Model 契约与用户操作两部分。本方案直接沿用这一方向：

1. **Provider 负责构造模型。** 工厂 Settings、registry、默认 provider、模型引用不参与消息内容解析。
2. **LanguageModel 只接收 V4 CallOptions。** `do_generate` 返回 V4GenerateResult，`do_stream` 返回 V4StreamResult，不依赖 ModelMessage 或 core TypedToolCall。
3. **模型提供标准化需要的能力。** 在现有 `provider/model_id` 外补齐上游 supportedUrls 等能力，文件标准化才能在调用模型前正确完成。
4. **core 用户操作负责完整语义转换。** parse/repair、工具执行、审批、step 管理、结果聚合、responseMessages 均在这一层。
5. **provider namespace 由具体模型实现决定。** 不把 `"openai.responses"` 拆成 `"openai"` 当通用规则；遵循第一部分 §7 的模型身份、可寻址引用、元数据来源三类分离。
6. **router/MoA 维持 V4 模型契约。** 内部路由步骤不是自动等价于用户生成步骤；core StepResult 的语义要按上游生成流程定义。
7. **recording 保存层级明确的数据。** 记录原始用户输入、规范 V4 prompt、V4 输出/事件及 core 步骤；finish raw 和结构化 usage 原样保存。replay 不能继续把 V4 prompt 有损转换回旧 ModelMessage。
8. **OpenAI 兼容输出接受 core 输出。** `to_chat_completion_stream` 参数改成 TextStreamPart；如确需接受 V4 流，另设显式转换入口，不能继续依赖同一 input 字段的隐含阶段。

实施依赖顺序建议为（各步按 §9.1 逐层合入 master）：

```text
固定 SDK 基线
→ 协议基础类型与四层 DTO（wire 形状先由 golden fixtures 固定）
→ prompt / tool / file 标准化
→ provider 输入输出适配
→ core content、stream、step、responseMessages
→ OpenAI 输出和组合模型
→ 删除旧类型与旧 codec
→ 最后、发版之前（§9.1）：同源生成链、新 C ABI 与各语言 facade、recording/replay 完整形态（schema 3）
```

类型壳补齐不代表完成。例如只有审批 variant 而没有审批状态转换，或只有 file 分支而仍不进入 responseMessages，都不能算对齐。

**两项结论（与 §0.5 一致）：**

1. **不新建 `aimux-protocol` crate。** 无运行时依赖的协议类型由第一部分的 `aimux-provider`（V4 类型）与 `aimux-provider-utils`（用户层 `ModelMessage`）承担，按 AI SDK 的包归属放置；core、provider 实现和绑定生成都依赖这两个 crate，不复制公共类型。
2. **统一 JSON 适配规范采纳：** base64 字节、ISO 日期、缺失属性省略、JSON null 保留、结构化原生错误；其余字段、判别标签和层间语义直接按本文头部锁定的 AI SDK 基线实施。
