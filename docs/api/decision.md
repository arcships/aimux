# Decision API

> **0.8 provider/ops surface.** All non-Rust bindings obtain decision models
> through `provider.create` (or `provider.default`) followed by `provider.model`
> with `method: "decision"`, then call `decision.decide` and
> `decision.capabilities` (see [Upgrading to 0.6](../upgrading-to-0.6.md)).

`decide` 对同一个文本、JSON 或多模态 state 回答多道 typed questions，结果按问题 ID
索引。模型契约是 AI SDK 的 `DecisionModelV4`（`@ai-sdk/provider@4.0.43
src/decision-model/v4/`），操作对应 `ai@7.1.1 src/decide/decide.ts`。
支持 TypeSafe（`@ai-sdk/typesafe-ai@3.0.58`，包名 `typesafe` 与 `jev` 别名）、Google & Vertex 原生 Gemini Decisions（`@ai-sdk/google@4.0.148`、`@ai-sdk/google-vertex@5.0.171`）、
OpenAI & Azure OpenAI、Cloudflare、通用 `openai_compatible` 端点与官方本地运行时的双协议原生决策接口（`/v1/systemone` 与 `/v1/decisions`），以及 OpenAI / Google /
Anthropic 语言模型的结构化输出适配。
[RFC-0037](../../rfc/0037-decision-api.md) 记录基础 contract，
[RFC-0038](../../rfc/0038-decision-provider-expansion.md) 记录各接口的 wire、机制、限制与上游版本。

## 请求与结果

`DecideOptions` 是 V4 call options 加操作设置：

| 字段 | 说明 |
|---|---|
| `state` | 字符串、JSON 对象，或多模态 `DecisionStatePart[]` 数组（支持 `text`、`json` 与 `file` part） |
| `questions` | 以问题 ID 为键的对象，插入顺序即问题顺序 |
| `download` | 仅限 Rust 的受保护 URL 下载钩子；远程 URL `file` state 未显式提供钩子时在请求前报 `DownloadError` |
| `maxOutputTokens` | 决策调用的最大输出 token 数（原生决策接口忽略并发出 unsupported warning） |
| `reasoning` | 模型的 reasoning 级别；语言模型适配器未设置时默认 `none`（原生决策接口忽略并发出 unsupported warning） |
| `maxRetries` | 瞬时失败的重试次数，缺省 2 |
| `timeout` | 操作截止时间（aimux 扩展），沿用已有毫秒配置（`{totalMs, ...}`） |
| `headers` | 额外请求头 |
| `providerOptions` | provider 命名空间下的扩展参数，见各 provider 一节 |

请求与结果都是 AI SDK 的 JSON：字段 camelCase（`decide.ts:53-61`、
`decision-result.ts:22-39`、`decision-model-v4-result.ts:31-56`），未知的值省略而不写 `null`。
provider 命名空间里 aimux 自己解析的参数同样 camelCase（如 `images[].mediaType`、
`longContext`、`mediaResolution`、`safetyIdentifier`）；原样转发给本地服务的参数保持服务自己的字段名（如 `keep_alive`）。

四种题型：

```json
{
  "urgent": {"type": "boolean", "instructions": "Needs action today?",
             "criteria": {"true": "blocked payments", "false": null}},
  "team": {"type": "choice", "instructions": "Which team?",
           "criteria": {"billing": "Invoices and refunds", "support": null}},
  "severity": {"type": "score", "instructions": "Rate severity",
               "criteria": ["minor", "major", "critical"]},
  "target": {"type": "box", "instructions": "The cat in the photo"}
}
```

Choice 的 criteria 是选项名到描述的非空对象（`null` 表示无描述），Score 的
criteria 是至少一级的有序数组，Boolean 的 criteria 可省略，只能描述 `true` /
`false`；Box 只有 instructions。instructions 可省略，也可以是字符串、对象或数组；
provider 不支持的形态返回 `UnsupportedFunctionality` 或 `InvalidArgument`。

`decide` 依次执行：校验输入（`validate-decision.ts:50-125`）→ 在任何 I/O 前拒绝
模型不支持的题型 → 按 `maxRetries` 重试 `do_decide` → 重试结束后校验答案 →
补全 usage 与 response。结果 `DecideResult`：

| 字段 | 说明 |
|---|---|
| `answers` | 每题恰好一个答案，按问题顺序 |
| `usage` | `{inputTokens, outputTokens, totalTokens}`；未报告的省略，两者都已知时才有合计 |
| `warnings` | provider 警告（`{type: "unsupported", feature: "..."}` 等） |
| `rounding` | provider 声明的 `probabilityDecimals` / `scoreDecimals` |
| `providerMetadata` | 以 provider 命名空间为键的扩展信息 |
| `response` | `timestamp`（缺省为调用结束时）、`modelId`（缺省为模型 ID）、`headers`、`body` |

答案形态：Boolean `{type:'boolean', probability}` 为 P(true)；Choice
`{type:'choice', choice, probabilities?}`，choice 是选项名；Score
`{type:'score', score, probabilities?}`，score 为零起点的小数位置，分布以
`"0"`、`"1"`… 为键；Box `{type:'box', box:{top,bottom,left,right}}` 的边在
`[0, 1]` 内且 `left < right`、`top < bottom`。底层 `DecisionModel` 可对任一题型返回
`{type:'refusal'}` 表示模型拒答，上层 `decide` 将其转为结构化拒答错误（不触发重试）。决策没有部分结果：答案缺失、被 provider 跳过、被拒答或
形态不符时整个调用失败。

## TypeSafe（`@ai-sdk/typesafe-ai` 与 `jev` 兼容别名）

TypeSafe System One 接口同时以规范包名 `"typesafe"`（`provider() = "typesafe.decision"`，
对应 `@ai-sdk/typesafe-ai`）和向后兼容别名 `"jev"`（`provider() = "jev"`）注册。

- **环境变量**：优先读取 `TYPESAFE_AI_API_KEY`，缺失时回退到 `TYPESAFE_API_KEY`；
  基础地址优先读取 `TYPESAFE_AI_BASE_URL`（去除末尾斜杠），缺省为
  `https://api.typesafe.ai/v1`，请求路径为 `POST {base_url}/systemone`。
- **支持题型**：全部四种题型（`DecisionQuestionType::ALL`：`choice`、`score`、`box`、`boolean`；
  wire 上 `boolean` 映射为 `noul`）。请求前检查 Choice 为 1–255 项、Score 为 1–10 个非空级别。
- **配置与自定义传输**：`provider_from_config_with_transport` 与 `provider.create`
  对 `"typesafe"` 和 `"jev"` 均支持传入自定义 `fetch` 传输（包括 `ReplaySession::fetch`）。
- **`providerOptions.typesafe`**（未提供时回退读取 `providerOptions.jev`）：

| 参数 | 说明 |
|---|---|
| `longContext` | 布尔值；设为 `true` 时添加请求头 `TypeSafe-Danger-Zone-Long-Context: true`（非布尔值在请求前报 `InvalidArgument`） |
| `images` | PNG/JPEG 图片数组 `[{ data: <base64>, mediaType, reference?, insertReference?, filename? }]` |

传入 `images` 时请求切换为 `multipart/form-data`：JSON 请求体作为 `request`（`filename="request.json"`,
`Content-Type: application/json`）部分，每张图片作为 `image-<i>` 二进制部分上传，并在顶层 JSON
附上 `assets: { "<reference>": { "type": "image", "part": "image-<i>" } }`。
未指定 `reference` 时每次请求生成不重复的引用 ID；若 `state` 字符串或嵌套 JSON 字符串值中尚未包含该引用
（且 `insertReference` 不为 `false`），引用会被追加到 `state` 中；`insertReference: false` 要求显式提供 `reference`。
只要存在 `images` 或 `box` 题型，自动添加请求头 `TypeSafe-Danger-Zone-Images: true`。

- **警告与元数据**：传入 `maxOutputTokens`、`reasoning` 或未识别的请求级选项时不会发送给服务端，
  而是返回 `Warning::Unsupported`（`maxOutputTokens`、`reasoning`、`providerOptions.<ns>.<key>`）。
  `"typesafe"` 在 `providerMetadata.typesafe` 中暴露 `{ confidence, legend }`（每题 confidence 与
  score 题型的原始 legend）；`"jev"` 保持 `providerMetadata.jev.{probabilitySource, answers.<id>.confidence}`
  以兼容既有录制与回放。两者均声明 `rounding: { probabilityDecimals: 2, scoreDecimals: 2 }`。

## Google & Vertex 原生 Gemini Decisions

Google Generative AI 与 Google Cloud Vertex AI 均已接入原生 Gemini Decisions API
（对应 `@ai-sdk/google` `DecisionGoogleModel` 与 `@ai-sdk/google-vertex` `decisionModel`）：

- **Google Generative AI**：`GoogleProvider::decision(model_id)` 与 `Provider::decision_model`
  请求 `POST {base_url}/decisions`（默认 `https://generativelanguage.googleapis.com/v1beta/decisions`），
  `provider()` 为 `"google.decision"`（自定义 `name` 时去除 `.generative-ai` 后缀加 `.decision`）。
  既有语言模型结构化输出适配保留在 `GoogleProvider::evaluation(model_id)`（`provider() = "google.evaluation"`）。
- **Google Vertex AI**：`VertexProvider::decision(model_id)` 与 `Provider::decision_model`
  请求位置级端点 `https://{location_host}/v1beta1/projects/{project}/locations/{location}/decisions`
  （不含 `/publishers/google` 后缀；支持 `global`、`us`、`eu` 等位置），`provider()` 为
  `"google.vertex.decision"`。与上游一致，Vertex Decisions 不支持 Express Mode API Key，
  需使用标准 Google Cloud OAuth 凭据（Express Mode 在发起 HTTP 前返回 `InvalidArgument`）。
- **支持题型与校验**：支持 `choice`（2–255 项）、`score`（2–255 项非空描述）与 `boolean`
  （wire `noul`，可选 `criteria.true_description` / `criteria.false_description`，省略 `null`）。
  每道题必须提供 `instructions`；结构化 `state`、`instructions` 与 `criteria` 序列化为文本发送。
  `box` 题型在请求前返回 `UnsupportedFunctionality`。
- **多模态输入与分辨率**：Google 读取 `providerOptions.google`；Vertex 按 `googleVertex` → `vertex` → `google`
  顺序取首个存在的命名空间：

| 参数 | 说明 |
|---|---|
| `mediaResolution` | 调用级默认视觉分辨率：`low` \| `medium` \| `high` \| `ultra_high`，作用于图片、PDF（`application/pdf` → `document`）与视频，不影响音频 |
| `files` / `images` | 多模态附件数组 `[{ mediaType, data? \| url?, resolution? }]`；单文件 `resolution` 覆盖 `mediaResolution`，且音频不允许设置 `resolution` |

- **安全拦截、警告与元数据**：
  - 当响应携带 `prompt_feedback.block_reason` 时，所有问题返回 `{ "type": "refusal" }`，
    并在 `providerMetadata.<ns>.promptFeedback` 中保留原始拦截信息。
  - `maxOutputTokens`、`reasoning` 以及其他未支持选项（如 `thinkingConfig`、`cachedContent`）
    不会写入请求体，而是返回 `Warning::Unsupported`。
  - `providerMetadata`（Google 写入 `google`，Vertex 写入 `googleVertex` / `vertex`）包含
    `confidence`、`legend`，以及服务端返回时的原始 `usage` 与 `promptFeedback`。

## OpenAI 原生 Decisions

复用现有 provider 连接配置，显式创建 decision model。模型是否可用由服务验证；
创建句柄和描述模型均不发网络请求。

```ts
import { Client, DecisionModel } from '@arcships/aimux'

const client = new Client()
const provider = await client.provider({
  package: 'openai',
  settings: { apiKey: process.env.OPENAI_API_KEY },
})
const model = (await provider.model('gpt-6-luna', 'decision')) as DecisionModel
const result = await model.decide({
  state: 'Please refund the duplicate charge',
  questions: { refund: { type: 'boolean', instructions: 'Is a refund requested?' } },
  providerOptions: { openai: { safetyIdentifier: 'app-user-123' } },
})
console.log(result.answers.refund) // { type: 'boolean', probability: 0.93 }
await model.close()
await provider.close()
```

Rust 使用 `create_openai(settings)` 返回的 provider 的 `decision(model_id)` 或
`Provider::decision_model`。服务地址为 `{base_url}/decisions`，默认使用
`https://api.openai.com/v1`；继承 provider 的认证、headers、organization/project 和传输，
重试次数由调用的 `maxRetries` 控制。Registry 的 `openai:<model>` 解析到这个原生模型。

文本 state 原样发送；JSON 对象／数组序列化为文本。Boolean 映射 predicate。
Choice 支持 2–255 项，Score 至少两级，每级接受文本或 `{label, description?}`。
服务拒答某题时返回错误 `OpenAI declined to answer question "<id>"`。

`providerOptions.openai` 接受（与 OpenAI 语言模型的选项一样 camelCase）：

| 参数 | 说明 |
|---|---|
| `images` | 最多 128 张内嵌图 `{data: <base64>, mediaType, detail?}`，detail 支持 low/high/auto/original，位于 state 之前 |
| `choiceValues` | `{<question id>: {<option>: true \| false \| "text"}}`，选项的原生值；缺省使用选项名 |
| `safetyIdentifier` | 最多 128 字符，作为 `safety_identifier` 发送 |

```ts
const result = await model.decide({
  state: 'Rate the picture',
  questions: {
    choice: { type: 'choice', instructions: 'Pick a value', criteria: { boolean_true: null, text_true: null } },
    quality: { type: 'score', instructions: 'Rate quality', criteria: [
      { label: 'low', description: 'Missing key details' },
      { label: 'high', description: 'All details visible' },
    ] },
  },
  providerOptions: { openai: {
    images: [{ data: imageBase64, mediaType: 'image/png', detail: 'low' }],
    choiceValues: { choice: { boolean_true: true, text_true: 'true' } },
  } },
})
// answers.choice.choice = 'boolean_true'；
// providerMetadata.openai.answers.choice.value = true
```

对象/数组 instructions 和 Boolean criteria 返回 `UnsupportedFunctionality`。
原生概率保留原值，不套用 TypeSafe 两位小数规则；每题 confidence 在
`providerMetadata.openai.answers.<id>.confidence`。usage 缺失或合计不一致
不影响有效答案。本地 fixture 基于[官方 reference](https://developers.openai.com/api/reference/resources/decisions/methods/create)，并非新增服务的线上录制。

## 语言模型结构化输出

`aimux_provider_utils::DecisionLanguageModel::new(language_model, provider)` 包装任一语言模型，
通过 JSON 结构化输出回答 Choice / Score / Boolean 问题，缺省 provider 为 `<语言模型 provider>.decision`。
`OpenAIProvider::evaluation(model_id)` 使用 Responses 模型（`openai.evaluation`）；
`GoogleProvider::evaluation(model_id)` 使用 Gemini `generateContent`（`google.evaluation`）；
`AnthropicProvider::decision_model(model_id)` 使用 Messages 模型（`anthropic.evaluation`）。
OpenAI 与 Google 的 `Provider::decision_model` 均默认指向各自的原生 `/decisions` 端点。
语言模型调用与决策在同一条录制中。

## 本地运行时和 Cloudflare

```ts
import { Client, DecisionModel } from '@arcships/aimux'

const client = new Client()
const runtime = await client.provider({
  package: 'sglang',
  settings: { baseUrl: 'http://127.0.0.1:30000/v1' },
})
const model = (await runtime.model('my-served-model', 'decision')) as DecisionModel
const result = await model.decide({
  state: { ticket: 'Checkout failed' },
  questions: { urgent: { type: 'boolean', instructions: 'Needs action today?' } },
  providerOptions: { sglang: { protocol: 'decisions', temperature: 1 } },
})
```

省略 protocol 使用 SystemOne。model ID 必须是部署接受的名称，不能将引擎名当成
模型名；创建句柄不探测服务器，模型/版本需要具备对应能力。

| Provider | 接口 | 模型/版本要求 |
|---|---|---|
| ollama | /v1/systemone | ≥0.35，decision-capable model |
| llamacpp | /v1/systemone | 含 decision metadata 的 GGUF；图片需 projector |
| localai | /v1/systemone | 配置 decisions usecase 和对应 backend |
| laya | /v1/systemone | 作者 laya-serve，model 为 checkpoint 名称 |
| sglang | /v1/systemone、/v1/decisions、/v1/score | 2026-10-08 main 已支持；稳定版本未包含时使用 nightly |
| vllm | 示例服务 /v1/systemone；核心 /generative_scoring | diffusion 必须显式配置独立 structured server 地址 |
| cloudflare / cloudflare_workers_ai | /ai/run/@cf/cloudflare/clef 或 clef-flash | baseUrl 配到带 account 的 /ai/v1；使用 Cloudflare token |

本地 provider 无 key 可用，可显式提供 key 或对应 `<PROVIDER>_API_KEY`；地址可从
`<PROVIDER>_BASE_URL` 或 baseUrl 配置。Ollama 默认 11434，llamacpp/LocalAI 8080，
SGLang 30000，vLLM/Laya 8000。完整地址均含 `/v1`。Cloudflare 使用显式 account
baseUrl，model 可为 `clef` / `clef-flash` 或 `@cf/cloudflare/` 前缀。

`providerOptions.<provider>` 可含 `protocol`、`images`，以及下列原样转发给服务的参数（保持服务的字段名）；上游继续校验参数值及模型适用性：

| Namespace / protocol | 参数 |
|---|---|
| ollama、localai | keep_alive（LocalAI 接受但忽略） |
| laya | max_len、head_max_len、task、lang、lang_guess、min_confidence |
| vllm / systemone | instructions、samples、auto_max、auto_threshold、steps、think、chunk_rows、chunk_prompt、sequential、seed；questions.<id>.depends_on/ask_if/alone |
| sglang / systemone | chat_template_kwargs |
| sglang / decisions | temperature、prompt_format_version、return_prompt_token_ids、chat_template_kwargs |
| llamacpp、cloudflare | 只使用公共请求字段 |

请求前检查的数量上限：ollama、localai、laya、cloudflare 最多 64 题；Choice
至少 2 项（sglang 为 1），laya 最多 100 项、cloudflare 最多 255 项；Score
laya 最多 32 级，llamacpp、cloudflare 最多 10 级。

vLLM 上游 SystemOne wrapper 的 ask 子集参数存在答案索引问题，本库不开放；
通过公共 questions 选择题目及其依赖。条件执行（ask_if）跳过的题目使调用失败，
因为决策必须回答每一道题。

Laya 低置信度弃答时保留预测，弃答信息在
`providerMetadata.laya.answers.<id>.abstention`。
SGLang decisions 的 label_mass 不等于 confidence，不作为 confidence 报告。
SGLang SystemOne 普通生成模型返回 `x_label_mass`，来源记为 `logit_scoring`；
专用决策 checkpoint 的响应省略该字段，来源为 `native`。概率来源在
`providerMetadata.<provider>.probabilitySource`，SystemOne 原有 confidence 在
`providerMetadata.<provider>.answers.<id>.confidence`，LocalAI 等服务的
`latency_ms` 在 `providerMetadata.<provider>.latencyMs`，均保持原值。

`images[].data` 在 JSON 中是 base64 字符串（与 AI SDK 把 `Uint8Array` 写成 base64
一致），不接受数字数组。

各支持图片的 runtime 使用同一 images 形态（与 OpenAI 相同），由 adapter 转成本地协议。Cloudflare
最多 4 张 PNG/JPEG/WebP、单图 4 MiB、合计 8 MiB；LocalAI 最多 8 张 PNG/JPEG、
合计 8 MiB。Laya 不支持图片。Ollama/llama.cpp/vLLM/SGLang 的实际图片能力依模型。
SGLang detail 接受 low/high/auto；其他本地 SystemOne provider 不接受 detail。
像素尺寸与模型 admission 由上游判断；完整限制见 RFC-0038。

## 显式 token 候选评分

有原生 question endpoint 时优先使用它；它负责正确的模型编码。
已有完整 prompt token IDs 的调用方可选 SGLang score 或 vLLM generative_scoring：

```ts
const result = await model.decide({
  state: 'The state encoded into the prompt',
  questions: { urgent: { type: 'boolean', instructions: 'Needs action today?' } },
  providerOptions: { sglang: {
    protocol: 'score',
    modelRevision: 'weights-commit',
    tokenizerRevision: 'tokenizer-commit',
    promptFormatVersion: 'my-encoder-v1',
    temperature: 1,
    encoded: { urgent: { promptTokenIds: promptIds, labelTokenIds: [yesId, noId] } },
  } },
})
```

IDs 必须来自目标 tokenizer 和答案位置的实际编码。revision 字段记录调用方来源，
不验证部署。每题的完整 prompt 非空，每个候选恰好一个 token ID 且互异；题目 ID
须全部对应。顺序为 Boolean true/false、Choice criteria、Score criteria。此路径发送
编码后的 token IDs，state/questions 用于结果映射与录制；不接图片，不生成答案文本。

vLLM 将 namespace 改为 vllm、protocol 改为 generative_scoring；temperature 只可为 1。
其上游每次只返回第一候选的概率，因此每题 N 个候选实际执行 N 次 prefill。
每次请求及用量均记录；结果 usage 汇总成功 attempt，整次 retry 会重做评分。返回完整分布并验证总和，不做
事后归一化；Boolean 取 P(true)，Choice 取 argmax，Score 计算期望值。
来源均为 logit_scoring，不等于已针对业务数据校准。

## Rust

```rust,no_run
use aimux_core::prelude::*;
use aimux_providers::{
    GoogleProviderSettings, TypeSafeAiProviderSettings, create_google, create_typesafe_ai,
};

# async fn example() -> Result<(), AiMuxError> {
// TypeSafe System One (reads TYPESAFE_AI_API_KEY / TYPESAFE_API_KEY and TYPESAFE_AI_BASE_URL)
let typesafe = create_typesafe_ai(TypeSafeAiProviderSettings::default())?;
let model = typesafe.decision("jev-1.16.0");
let mut questions = DecisionQuestions::new();
questions.insert(
    "refund".into(),
    DecisionQuestion::Boolean {
        instructions: Some("Is a refund requested?".into()),
        criteria: None,
    },
);
let options = DecideOptions::new("Please refund the duplicate charge", questions.clone());
let result = decide(&model, options).await?;
if let DecisionAnswer::Boolean { probability } = result.answers["refund"] {
    println!("P(true) = {probability}");
}

// Native Google Gemini Decisions (POST .../v1beta/decisions)
let google = create_google(GoogleProviderSettings::default())?;
let gemini = google.decision("gemini-decision-2");
let _ = decide(&gemini, DecideOptions::new("Please refund the duplicate charge", questions)).await?;
# Ok(())
# }
```

`JevProvider::new(JevConfig::from_env()?)` 仍作为向后兼容别名保留。
`Provider::decision_model` 对不提供决策模型的 provider 返回 `None`；
`ProviderRegistry::decision_model("provider:model")` 与自定义 provider 将其报告为
`NoSuchModel`（`modelType = "decisionModel"`），与 `provider-registry.ts:447-461` 一致。

## Node.js

```ts
import { Client, DecisionModel } from '@arcships/aimux'

const client = new Client()
const provider = await client.provider({
  package: 'typesafe',
  settings: { apiKey: process.env.TYPESAFE_AI_API_KEY },
})
const model = (await provider.model('jev-1.16.0', 'decision')) as DecisionModel
const result = await model.decide({
  state: { message: 'Please refund the duplicate charge' },
  questions: {
    refund: { type: 'boolean', instructions: 'Is a refund requested?' },
    queue: {
      type: 'choice',
      instructions: 'Which team handles this?',
      criteria: { billing: 'Invoices and refunds', support: null },
    },
    urgency: {
      type: 'score',
      instructions: 'Rate urgency from low to high',
      criteria: ['low', 'normal', 'high'],
    },
  },
  maxRetries: 0,
})
console.log(result.answers, result.rounding)
console.log(await model.capabilities())
// { specificationVersion: 'v4', provider: 'typesafe.decision', modelId: 'jev-1.16.0',
//   supportedQuestionTypes: ['choice', 'score', 'box', 'boolean'] }
await model.close()
await provider.close()
```

取消请求可通过第二个参数传入 `{ signal: controller.signal }` 或 `{ abort }`。
`package: 'google'` / `'google_vertex'` / `'openai'` / `'jev'` 均使用相同的
`client.provider(...)` → `provider.model(modelId, 'decision')` → `model.decide(...)` 流程。

## Python

```python
import os
from aimux import Client, ops

client = Client()
provider_res = client.call(ops.OP_PROVIDER_CREATE, {
    "package": "typesafe",
    "settings": {"apiKey": os.environ["TYPESAFE_AI_API_KEY"]},
})
with client.adopt(provider_res["handle"]) as provider:
    model_res = provider.call(ops.OP_PROVIDER_MODEL, {
        "method": "decision",
        "modelId": "jev-1.16.0",
    })
    with client.adopt(model_res["handle"]) as model:
        result = model.call(ops.OP_DECISION_DECIDE, {
            "options": {
                "state": {"message": "Please refund the duplicate charge"},
                "questions": {
                    "refund": {"type": "boolean", "instructions": "Is a refund requested?"},
                },
                "maxRetries": 0,
            },
        })
        print(result["answers"]["refund"]["probability"])
        print(model.call(ops.OP_DECISION_CAPABILITIES, {}))
```

`decision.decide` 参数中的 `options` 对象即 `DecideOptions` JSON（`state`、`questions`、
`maxOutputTokens`、`reasoning`、`maxRetries`、`timeout`、`headers`、`providerOptions`），
返回 `DecideResult` 字典；取消通过 `abort=Abort()` 传入。

## TypeSafe / Jev 原生题目描述字段

`instructions`、Choice `criteria` 的描述和 Score `criteria` 的每一级均支持字符串、对象、
数组（Google Decisions 会将对象/数组序列化为 JSON 文本；OpenAI 的 `instructions`/Choice 描述
接受文本，Score 支持独立 `{label, description}`）。Boolean 可提供 `criteria.true` /
`criteria.false` 描述。下面的 `questions` 可用于 TypeSafe / Jev 与所有绑定：

```json
{
  "urgent": {"type": "boolean",
             "instructions": {"question": "Is immediate action needed?"},
             "criteria": {"true": {"includes": ["blocked payments"]}, "false": ["routine"]}},
  "team": {"type": "choice", "instructions": ["Route the ticket"],
           "criteria": {"billing": {"includes": ["payments"]}, "technical": null}},
  "severity": {"type": "score", "instructions": "Rate severity",
               "criteria": [{"label": "minor"}, ["blocking", "No workaround"]]},
  "target": {"type": "box", "instructions": "The damaged corner of the package"}
}
```

Rust 使用 `DecisionInput::Text/Object/Array`（字符串可直接 `.into()`）和
`DecisionBooleanCriteria`。顶层数字、布尔值或 null 不作为题目描述；Core 按上游规则校验空
`questions`、空 `criteria`、Boolean `criteria` 的未知键等错误。TypeSafe 在请求前检查
Choice 1–255 项、Score 1–10 个非空级别，并对 `maxOutputTokens`、`reasoning` 及未识别的
`providerOptions` 返回 `Warning::Unsupported`。

## Go / Java / Kotlin / Swift / Flutter

五种绑定统一走 0.8 provider/ops 协议：先以 `provider.create` 创建 `typesafe`、`jev`、
`google`、`google_vertex`、`openai` 等 provider 句柄，再以 `provider.model`（`method: "decision"`）
获得决策模型句柄，最后调用 `decision.decide` 与 `decision.capabilities`。模型独立持有连接配置，
释放 provider 后仍可使用。

| 语言 | 创建模型 | 调用 | 描述模型 | 释放 |
|---|---|---|---|---|
| Go | `aimux.Call(ctx, generated.OP_PROVIDER_CREATE, ...)` → `provider.Call(ctx, generated.OP_PROVIDER_MODEL, ...)` | `model.Call(ctx, generated.OP_DECISION_DECIDE, ...)` | `model.Call(ctx, generated.OP_DECISION_CAPABILITIES, struct{}{})` | `defer model.Close()` |
| Java | `aimux.createProvider(paramsJson).decisionModel("jev-1.16.0")` | `model.decide(paramsJson)` / `decideAsync(...)` | `model.capabilities()` | try-with-resources |
| Kotlin | 复用 Java `ProviderHandle.decisionModel(...)` + `aimuxCall { model.decideAsync(...) }` | `aimuxCall { model.decideAsync(paramsJson, it) }` | `model.capabilities()` | `use {}` |
| Swift | `try await client.open(AimuxOps.OP_PROVIDER_CREATE, ...)` → `try await provider.open(AimuxOps.OP_PROVIDER_MODEL, ...)` | `try await model.call(AimuxOps.OP_DECISION_DECIDE, params: ...)` | `try await model.call(AimuxOps.OP_DECISION_CAPABILITIES)` | `close()` 或 ARC |
| Flutter | `DecisionModel(client, modelHandle)`（来自 `provider.create` + `provider.model`） | `await model.decide(options, abort: abort)` | `await model.capabilities()` | `await model.close()` |

Go 的 `context.Context` 取消会通过 native Abort 停止进行中的 HTTP 请求；Java/Kotlin/Swift/Flutter
均通过各自的取消桥接传递 owner 隔离的 `Abort` 句柄。

## C ABI

0.8 C ABI 仅导出统一原语（见 `aimux-ffi/include/aimux.h` 与 `aimux-ffi/ABI-MIGRATION.md`），
不再提供 0.6 之前的逐能力函数。调用序列如下：

1. `aimux_call(0, AIMUX_OP_PROVIDER_CREATE, create_params_json, 0, &provider_json)` 创建 provider 句柄
   （`package` 可为 `"typesafe"`、`"jev"`、`"google"`、`"google_vertex"`、`"openai"` 等）。
2. `aimux_call(provider_id, AIMUX_OP_PROVIDER_MODEL, "{\"method\":\"decision\",\"modelId\":\"jev-1.16.0\"}", 0, &model_json)`
   获取决策模型句柄；不支持决策的 provider 返回 `AIMUX_ERROR_AIMUX_UNSUPPORTED_FUNCTIONALITY`。
3. `aimux_call(model_id, AIMUX_OP_DECISION_DECIDE, decide_params_json, abort_id, &result_json)`
   （或异步 `aimux_call_async`）执行决策，`decide_params_json` 为 `{"options": <DecideOptions>}`，
   `abort_id` 为 `0` 表示无显式取消。
4. `aimux_call(model_id, AIMUX_OP_DECISION_CAPABILITIES, "{}", 0, &caps_json)` 返回
   `{specificationVersion, provider, modelId, supportedQuestionTypes}`，不发网络请求。
5. 错误由返回的 `aimux_error_t*` 携带（经 `aimux_error_json` 读取标准错误信封并用 `aimux_error_free` 释放）；
   返回 JSON 字符串用 `aimux_free_string` 释放，句柄用 `aimux_drop`（或 `handle.drop`）释放。

## 结果语义

Decision adapter 的支持范围限于原生决策接口、候选评分能力和上游的语言模型
结构化输出适配，不提供生成式 fallback。`model_estimate` 仅用于如实记录
外部服务的概率来源，不表示 aimux 实现了相应模拟能力。

Boolean `probability` 表示 P(true)，调用方设置业务阈值。Choice 的 `choice`
是选项名，有分布时必须是最大概率项（允许并列）。Score 是零起点的浮点位置，
有分布时必须等于概率加权的平均位置。分布若提供必须完整、和为 1。Box 的边在
`[0, 1]` 内且满足 `left < right`、`top < bottom`。
Core 在重试结束后按 `validate-decision.ts:176-298` 校验答案：缺省容差为 1e-6；
provider 在结果的 `rounding` 中分别声明 `probabilityDecimals` 和
`scoreDecimals`（0–15）时，每个舍入值容许半个末位单位。TypeSafe 声明两者均为 2，
Google / OpenAI 不声明额外舍入。原始数字不会被改写。
`probabilitySource` 表示来源，不保证校准；`confidence` 与 `legend` 保留 provider 定义。
raw response、实际执行的 model 和原始 usage 可用于审计。

模型描述在所有绑定均可用，只含 V4 属性：规范版本、provider、模型 ID 与支持的题型，
不发起 HTTP 请求。数量上限等 provider 限制在调用时、HTTP 之前检查。

## 录制与回放

`decide` 复用统一录制器；Rust 宿主通过 `Devtools::scope` 按调用作用域录制 decision，
各语言绑定通过各自 owner 隔离的 `recorder.create` / `recorder.attach` / `recorder.flush` / `recorder.stop`
操作录制 decision。无需在调用处另存 JSON。例如 Rust：

```rust,no_run
use aimux_core::decide::{DecideOptions, decide};
use aimux_devtools::devtools::Devtools;
use aimux_devtools::recording::JsonlRecorder;
use std::sync::Arc;

# async fn record(
#     model: Arc<dyn aimux_provider::decision_model::DecisionModel>,
#     options: DecideOptions,
# ) -> Result<(), aimux_provider::AiMuxError> {
let devtools = Devtools::builder()
    .recorder(Arc::new(JsonlRecorder::new("./recordings")))
    .build();
let _result = devtools
    .scope(decide(model.as_ref(), options))
    .await?;
devtools.flush();
# Ok(())
# }
```

标准 `recordings.jsonl` 每行记录一次 Schema 3（RFC-0048）逻辑调用：`operation = "decision"`，
`input`（`Captured<CallInput>`）在 `CapturePolicy::Payload` 下保存脱敏后的 `DecideOptions`
（state/questions/headers/providerOptions 及操作设置）；`target` 保存逻辑调用目标与可选的
结构化 `modelRef`（`{ namespace, key, method, modelId }`），不保存 endpoint、凭证或能力快照；
`exchanges` 记录各 `(seq, attempt, index)` 的 HTTP 请求、响应分块、终态与时延；
`outcome` 保存 `status`、`usage` 以及 `Captured<DecideResult>`（`decisionResult`）。
读取侧严格要求 `schema = 3`，非 Schema 3 文件返回 `UnsupportedRecordingSchema`。

CLI 离线回放不需要 key：

```sh
aimux-replay ./recordings/recordings.jsonl --mock
aimux-replay ./recordings/recordings.jsonl --mock --matcher sequential
aimux-replay ./recordings/recordings.jsonl --dry-run
```

Rust 可用 `aimux_devtools::replay::ReplaySet::load` 与 `ReplaySession::new` 加载录制，
再通过 `aimux_providers::create_offline_provider("typesafe", session.fetch())`
（或 `"jev"`、`"google"`、`"openai"`）构造离线 `DecisionModel`，或经
`provider_from_config_with_transport` 注入 `session.fetch()`，再调用 `decide` 或
`replay_decision_with_model` 离线回放（回放后调用 `session.verify_consumed()` 校验全部模型交换均已按因果顺序消费）。
`Exact` 匹配在 HTTP 传输层按 `ExchangePolicy` 比较规范化 method、path、非鉴权 query、semantic headers
（包括 TypeSafe 的 `typesafe-danger-zone-images` 与 `typesafe-danger-zone-long-context`）
与精确十进制 JSON / MIME multipart 请求体；`Sequential` 按序消费并校验 method 与 path。
在线请求回放通过宿主显式构造的 `DecisionModel` 或宿主 `ProviderRegistry` 解析
`recording.target.model_ref`，再调用 `replay_decision_with_model` 发出真实请求；CLI 不带
`--mock` 时走这条路径。

实测录制在 `aimux-providers/tests/fixtures/jev_systemone_live.jsonl`（Schema 3）。
Provider 回归测试在 `aimux-ops/tests/` 中经 `ReplaySession` + `create_offline_provider`
直接离线回放实际 HTTP 交换（`Exact` + `verify_consumed`），覆盖 TypeSafe（含 multipart 图片、
`Box`、`longContext`）、Google 原生 Decisions、OpenAI 与本地运行时，无需网络。
