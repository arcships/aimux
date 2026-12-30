# aimux · Rust API

> **0.6.0.** The Rust API follows the AI SDK V4 shapes: `ProviderName` and the
> provider-level retry/body-override settings are removed, and errors carry the
> shared envelope and cause chain. See the
> [0.6 upgrade guide](../upgrading-to-0.6.md).

> Unified LLM service access layer — one API to access AI providers

This is the core implementation language. Shared reference — parameter tables,
result shapes, factory functions, and the feature coverage matrix — lives in
the [API overview](../API.md).

## Quick Start

```rust
use aimux_core::prelude::*;
use aimux_provider::prelude::*;
use aimux_providers::{OpenAIProviderSettings, create_openai};

#[tokio::main]
async fn main() -> Result<(), AiMuxError> {
    let provider = create_openai(OpenAIProviderSettings {
        api_key: Some("sk-...".to_string()),
        ..Default::default()
    })?;
    let model = provider.chat("gpt-4o");
    let result = generate_text(&model, "What is Rust?", GenerateTextOptions::default()).await?;
    println!("{}", result.text());
    Ok(())
}
```

## Providers

See [Choose Rust providers](../../README.md#choose-rust-providers) for direct
protocol and domain dependencies and the feature list for by-name creation.
The default features of `aimux-providers` are `full` and `realtime`.

Provider packages follow the AI SDK shape: `XxxProviderSettings`,
`create_xxx(settings)` and a default instance `xxx()` where the package
provides one. Required fields follow the package: OpenAI-compatible settings
require `name` and `base_url`. Models are taken from the provider (`provider.chat(id)`,
`provider.language_model(id)?`, `provider.embedding_model(id)?`, …). Model
identity follows the package (`openai.chat`, `anthropic.messages`); custom
name handling is package-specific.

```rust
use aimux_providers::anthropic::{AnthropicProviderSettings, create_anthropic};
use aimux_providers::openai::openai;

// Default instance: OPENAI_API_KEY is read when a request is made; a missing
// key fails that call with `AiMuxError::LoadApiKey`, not the constructor.
let model = openai().chat("gpt-4o");

// Explicit settings. `api_key: Some(..)` is used as given (`""` included).
let anthropic = create_anthropic(AnthropicProviderSettings {
    api_key: Some("sk-ant-...".to_string()),
    base_url: Some("https://relay.example/v1".into()),
    ..Default::default()
})?;
let model = anthropic.messages("claude-sonnet-4-5");
```

Settings are package-specific. OpenAI, Anthropic and Google take
`api_key: Option<String>` and `headers: Option<HeaderMapOpt>`; these are fixed
values, not callbacks. `fetch: Option<FetchFunction>` supplies a custom
transport. These packages have no `transform_request_body` setting;
OpenAI-compatible settings expose that hook, plus `supported_urls` and
`convert_usage` callbacks for chat models. Cohere and Mistral expose
`generate_id` for generated ids. Settings only expose `name` where the upstream
package does. Every request includes the package user-agent suffix
`ai-sdk-<package>/<version>`.
OpenAI defaults to Responses through `call` and `language_model`; `chat`
selects Chat Completions explicitly.
Retry is not a provider setting: `max_retries` on the call options (default
2, 2000 ms initial delay, factor 2).

The `preset` feature enables the OpenAI-compatible presets in
[`provider_registry.json`](../../aimux-provider-utils/src/catalog/provider_registry.json).
Groq and DeepSeek are vendor packages with their own chat models. xAI and
Hugging Face use the Responses API for language models, with no chat-completions
accessor.

By-name creation covers both vendor packages and preset rows:

```rust
use aimux_providers::{create_provider, default_providers, provider_names, PresetSettings};
use aimux_core::provider_registry::create_provider_registry;

// The vendor's environment key is read when a request is made.
let provider = create_provider("groq", PresetSettings::default())?;
let model = provider.language_model("model-id")?;

// Explicit key and base URL override.
let provider = create_provider("groq", PresetSettings {
    api_key: Some("sk-...".to_string()),
    base_url: Some("https://relay.example/v1".into()),
    ..Default::default()
})?;

// Combined ids use "provider:model" (":" is the default separator).
let registry = create_provider_registry(default_providers(), Default::default());
let model = registry.language_model("groq:model-id")?;
let names = provider_names();

// Model listing is optional: providers without discovery return None.
if let Some(discovery) = provider.discovery() {
    let models = discovery.list_models().await?;
}
```

Unknown names fail with `AiMuxError::NoSuchProvider { provider_id, model_id,
model_type, available_providers }`.
Custom endpoints use `PresetSettings::base_url` or the vendor's settings.
Bindings use the shared ops ABI (`provider.create` + `provider.model`); see
[Upgrading to 0.6](../upgrading-to-0.6.md).

## Middleware

`wrap_language_model(model, middleware, model_id, provider_id)` applies the
first middleware as the outermost wrapper. Hooks can override provider id,
model id and supported URLs, transform call parameters, and wrap generation
or streaming with callbacks for both operations. Explicit id arguments take
precedence over middleware overrides. `wrap_image_model` provides the image
model hooks and the same explicit id overrides.

## Text Generation

Non-streaming text generation; returns the complete result.

```rust
let result = generate_text(
    &model,
    "Explain Rust ownership.",
    GenerateTextOptions {
        max_output_tokens: Some(100),
        temperature: Some(0.7),
        max_retries: Some(0), // disable retries for this call
        timeout: Some(aimux_provider::options::TimeoutConfiguration {
            total_ms: Some(30_000),
            first_chunk_ms: Some(5_000),
            chunk_ms: Some(2_000),
        }),
        ..Default::default()
    },
).await?;
```

Cancellation — set the runtime `abort_signal` handle (never crosses the JSON
boundary; FFI bindings cannot set it):

```rust
let signal = aimux_provider::AbortSignal::new();
let opts = GenerateTextOptions {
    abort_signal: Some(signal.clone()),
    ..Default::default()
};
let task = tokio::spawn(generate_text(&model, "Explain Rust.", opts));
signal.abort(); // cancels connect, body reads, and streaming
let result = task.await.unwrap()?;
```

File URLs in the prompt — user `FileUrl` parts and `file` items of tool
outputs — are downloaded before the model call unless the model's
`supported_urls()` covers them, as the AI SDK's `generateText` does. Set
`download` (a `aimux_provider::download::DownloadFunction`, the AI SDK's
`experimental_download`) to choose per URL; it receives every URL with
`is_url_supported_by_model` and returns the downloaded file or `None` to
send the URL. The default downloads with the guarded download.

> Parameters, return value, and the `content` variants are documented in
> the [API overview](../API.md).

## Streaming Generation

Returns generated content as `TextStreamPart` items, output chunk by chunk.
Provider-layer `StreamPart::ResponseMetadata` events are consumed by the call
layer; they are not emitted by `stream_text`.

```rust
use futures::StreamExt;

let result = stream_text(&model, "Write a haiku.", GenerateTextOptions::default()).await?;
let mut stream = result.stream;
while let Some(part) = stream.next().await {
    match part? {
        TextStreamPart::TextDelta { text, .. } => print!("{}", text),
        TextStreamPart::Finish { finish_reason, .. } => println!("\n[done: {finish_reason:?}]"),
        _ => {}
    }
}
```

Streaming honors the same `timeout` / `abort_signal` options as
[text generation](#text-generation); streamed timeouts surface as an
`Err(AiMuxError::Timeout(..))` stream item, and aborting the signal ends the
stream with `Err(AiMuxError::Aborted(..))`. Provider-reported error events
remain `Ok(TextStreamPart::Error { .. })` data.

> Stream part variants are documented in the [API overview](../API.md).

## Tool Calling

Tool definitions are language-agnostic data descriptions (JSON Schema) that require no macros.

### Defining Tools

```rust
use aimux_provider::tool::FunctionTool;
use serde_json::json;

let tool = FunctionTool::new("get_weather", json!({
    "type": "object",
    "properties": {
        "location": { "type": "string" }
    },
    "required": ["location"]
}));
```

### Tool Selection Strategy

Set `tool_choice` on `GenerateTextOptions` (`ToolChoice::Auto` / `None` /
`Required` / `Tool { tool_name: "get_weather".into() }`).

## Multi-Role Messages

`prompt` accepts a message array to implement multi-turn conversation; roles support `system` / `user` / `assistant` / `tool`:

```rust
// Rust — tool round-trip
let messages = vec![
    ModelMessage::user("What's the weather in Tokyo?"),
    ModelMessage::assistant_parts(vec![AssistantContentPart::tool_call(
        "call_abc", "get_weather", json!({"location": "Tokyo"}),
    )]),
    ModelMessage::tool(vec![ToolContentPart::tool_result(
        "call_abc", "get_weather",
        ToolResultOutput::Json {
            value: json!({"temperature": 22, "condition": "sunny"}),
            provider_options: None,
        },
    )]),
];
let result = generate_text(&model, messages, opts).await?;
```

## Vector Embedding

Converts text into a vector representation.

```rust
use aimux_core::embed::embed;
use aimux_provider::embedding_model::EmbeddingCallOptions;

let model = provider.embedding("text-embedding-3-small");
let opts = EmbeddingCallOptions::new("hello");
let result = embed(&model, opts).await?;
// result.embeddings[0] is Vec<f32>
```

## Speech Synthesis (TTS)

Converts text into speech audio.

```rust
use aimux_core::generate_speech::generate_speech;
use aimux_provider::speech_model::SpeechCallOptions;

let model = provider.speech("tts-1");
let opts = SpeechCallOptions::new("Hello world!");
let result = generate_speech(&model, opts).await?;
// result.audio is AudioData::Base64(String) or AudioData::Binary(Vec<u8>)
```

## Speech to Text (STT)

Converts audio into text (non-streaming).

```rust
use aimux_core::transcribe::transcribe;
use aimux_provider::transcription_model::{AudioInput, TranscriptionCallOptions};

let model = provider.transcription("whisper-1");
let opts = TranscriptionCallOptions::new(
    AudioInput::Base64(audio_base64),
    "audio/mp3",
);
let result = transcribe(&model, opts).await?;
// result.text, result.segments, result.language
```

`AudioInput::Url(url)` is downloaded by `transcribe` before the model call,
as the AI SDK's `transcribe` does. `opts.download` replaces the transport
(an `aimux_provider::download::Download`); the default is
`create_download(None)`, the guarded download (public HTTP(S) URLs only,
2 GiB limit).

## Image Generation

```rust
use aimux_core::generate_image::generate_image;
use aimux_provider::image_model::ImageCallOptions;

let model = provider.image("dall-e-3");
let opts = ImageCallOptions { prompt: Some("A cute sea otter".into()), n: 1, .. };
let result = generate_image(&model, opts).await?;
// result.images is ImageOutputs::Base64(Vec<String>) or Binary(Vec<Vec<u8>>)
```

## Video Generation

Most video models return a URL. `generate_video` downloads it, as the AI
SDK's `generateVideo` does, with `opts.download` (default: the guarded
download), so the result holds the video's bytes.

```rust
use aimux_core::generate_video::generate_video;
use aimux_provider::video_model::VideoCallOptions;

let model = provider.video("veo-3.0");
let opts = VideoCallOptions { prompt: Some("A cat".into()), n: 1, .. };
let result = generate_video(&model, opts).await?;
// result.videos[0] is VideoData::Binary { data, media_type } for a URL video
```

## Reranking

Reorders a document list by relevance.

```rust
use aimux_core::rerank::rerank;
use aimux_provider::reranking_model::{RerankingCallOptions, RerankingDocuments};

let model = provider.reranking("rerank-v3.0");
let opts = RerankingCallOptions::new("What is Rust?", docs);
let result = rerank(&model, opts).await?;
// result.ranking sorted by score
```

## Search

Calls a search provider to obtain results.

```rust
use aimux_core::search::search;
use aimux_provider::search_model::SearchCallOptions;

let model = aimux_providers::tavily().search_model();
let opts = SearchCallOptions::new("What is Rust?");
let result = search(&model, opts).await?;
// result.results is Vec<SearchResultItem>
```

`google_pse` takes the full endpoint in `base_url`, query parameters excluded.
The default is `https://www.googleapis.com/customsearch/v1`. Google ends the
Custom Search JSON API for existing customers on January 1, 2027
([overview](https://developers.google.com/custom-search/v1/overview)); after
that, `google_pse` works only with `base_url` set to a service that serves the
same API. Bindings pass it as `baseUrl` in the `provider.create` settings.

```rust
use aimux_providers::google_pse::{GooglePseProviderSettings, create_google_pse};

let provider = create_google_pse(GooglePseProviderSettings {
    base_url: Some("https://search.example/customsearch/v1".into()),
    ..Default::default()
})?;
let model = provider.search_model();
```

## File Upload

Uploads a file to the provider and returns a file ID.

```rust
use aimux_provider::files_model::{Files, UploadFileCallOptions, UploadFileData};
use aimux_provider::shared::FileBytes;

let files = provider.files();
let opts = UploadFileCallOptions::new(
    UploadFileData::Data { data: FileBytes::Base64(file_b64) },
    "application/pdf",
);
let result = files.upload_file(opts).await?;
// result.provider_reference is HashMap<String, String>
```

## Core Traits

The Rust core provides these traits/interfaces, implemented by each provider as needed:

| Trait | Method | Semantics |
|-------|------|------|
| `Provider` | `language_model`, `embedding_model`, `image_model`, `discovery` | Provider factory — holds API config, creates `LanguageModel` instances by model name |
| `ProviderDiscovery` | `list_models` | Optional model listing through `Provider::discovery()` |
| `LanguageModel` | `do_generate`, `do_stream` | Text generation |
| `EmbeddingModel` | `do_embed` | Vector embedding |
| `SpeechModel` | `do_generate` | Speech synthesis |
| `TranscriptionModel` | `do_generate`, `do_stream` | Speech to text |
| `ImageModel` | `do_generate` | Image generation |
| `RerankingModel` | `do_rerank` | Reranking |
| `VideoModel` | `do_start`, `do_status` | Video generation (Core-driven start/poll flow) |
| `SearchModel` | `do_search` | Search |
| `Files` | `upload_file` | File upload |

The user-facing API consists of the `generate_text()` / `stream_text()` free functions, which internally call the trait methods.

Concrete provider accessors such as `embedding`, `speech`, `image`,
`transcription`, `reranking` and `video` are inherent methods on the vendors
that offer them. Through `Provider`, required model methods return `Result`;
optional model methods return `Option<Result<…>>`, and `files()` returns
`Option<Arc<dyn Files>>`.

## Types

Rust types are split across three lower crates: V4 provider specification types
live in `aimux-provider/src/` (`aimux_provider::prelude`), transport/message/
catalogue utilities live in `aimux-provider-utils/src/`, and call-layer
operations live in `aimux-core/src/` (`aimux_core::prelude`):

| Crate / Module | Key types |
|------|------|
| `aimux_core::generate_text` | `generate_text` / `stream_text`, `GenerateTextOptions`, `GenerateTextResult`, `StreamTextResult`, `ContentPart`, `TextStreamPart`, `StepResult`, `Output` |
| `aimux_core::prompt` | `ToolChoice`, `prepare_tool_choice` |
| `aimux_core::util::download` | `create_download`, `create_default_download_function` |
| `aimux_provider_utils::message` | `ModelMessage` (by role: `System` / `User` / `Assistant` / `Tool`), `UserContent`, `AssistantContent`, `ToolContent`, `ModelPrompt` |
| `aimux_provider_utils::model_catalogue` | `ModelSpec`, `ModelCapabilities`, `ModelCost`, `ModelModalities`, `Modality`, `ModelType`, `ReasoningSpec` |
| `aimux_provider_utils::diagnostic_scope` / `fetch_observer` | `DiagnosticScope`, `ExchangeMeta`, `ExchangePhase`, `FetchObserver`, `observe_fetch`, `observe_leaf` |
| `aimux_provider::language_model` | `LanguageModel` |
| `aimux_provider::result` | `GenerateResult` (provider result), `GenerateContent` |
| `aimux_provider::stream_part` | `StreamPart` (provider stream) |
| `aimux_provider::types` | `Usage`, `LanguageModelUsage`, `TokenUsage`, `FinishReason`, `FinishReasonUnified`, `ResponseMetadata`, `Warning` |
| `aimux_provider::options` | `CallOptions`, `ResponseFormat`, `TimeoutConfiguration` |
| `aimux_provider::language_model_message` | `LanguageModelMessage`, `LanguageModelPrompt` |
| `aimux_provider::content` | `UserContentPart`, `AssistantContentPart`, `ToolContentPart`, `ToolResultPart`, `ToolResultOutput` |
| `aimux_provider::tool` | `Tool`, `FunctionTool`, `ProviderTool`, `ToolCall`, `ToolResult` |
| `aimux_provider::shared` | `FileBytes`, `FileData`, `Size`, `AspectRatio`, `ResponseInfo` |
| `aimux_provider::abort_signal` | `AbortSignal` |
| `aimux_provider::download` | `Download`, `DownloadFunction` |
| `aimux_provider::embedding_model` | `EmbeddingModel`, `EmbeddingCallOptions`, `EmbeddingResult` |
| `aimux_provider::speech_model` | `SpeechModel`, `SpeechCallOptions`, `SpeechResult` |
| `aimux_provider::transcription_model` | `TranscriptionModel`, `TranscriptionCallOptions`, `TranscriptionResult`, `AudioInput` |
| `aimux_provider::image_model` | `ImageModel`, `ImageCallOptions`, `ImageResult`, `ImageOutputs` |
| `aimux_provider::video_model` | `VideoModel`, `VideoCallOptions`, `VideoResult` |
| `aimux_provider::reranking_model` | `RerankingModel`, `RerankingCallOptions`, `RerankingResult` |
| `aimux_provider::search_model` | `SearchModel`, `SearchCallOptions`, `SearchResult` |
| `aimux_provider::files_model` | `Files`, `UploadFileCallOptions`, `UploadFileResult` |
| `aimux_provider::error` | `AiMuxError` |

## Logging (RFC-0014)

aimux ships a unified `tracing`-based logging layer. It is **off by default**
(only retries and failures are logged at the default `warn` level) and never
overrides a subscriber the host application installed itself.

### Env vars (zero-code setup)

| Env var | Effect |
|---------|--------|
| `AIMUX_LOG` | RUST_LOG-style directives, e.g. `AIMUX_LOG=aimux=debug,aimux_provider_utils::http=trace` |
| `AIMUX_LOG_LEVEL` | Simple level name: `off` / `error` / `warn` / `info` / `debug` / `trace` |
| `AIMUX_LOG_BODY` | `=1` to also log request/response bodies (requires `trace` level; bodies are truncated to 4KB and auth fields are redacted) |

For `aimux-ops` bindings and the `aimux-cli`, `aimux-web`, and `aimux-replay` binaries,
the subscriber is lazily registered via `aimux_devtools::logging::auto_init_from_env()`
when an `AIMUX_LOG*` variable is present and no global subscriber exists yet. Core library
crates (`aimux-provider`, `aimux-provider-utils`, `aimux`, `aimux-providers`) never depend
on `tracing-subscriber` or auto-initialize a subscriber. Logs go to stderr.

### Programmatic API

```rust
use aimux_devtools::logging::init_logging;

init_logging("debug"); // idempotent; no-op if a global subscriber exists
```

### C ABI and bindings

There is no `aimux_init_logging` export in 0.6. Configure logging through the
shared `runtime.configure` operation:

```json
{ "logging": { "level": "debug" } }
```

`runtime.configure` applies the level and returns the logging state
(`requestedLevel`, `frozen`); `runtime.describe` reports versions and
capabilities, not logging state. The same operation is available from Node,
Python, Go, Java, Kotlin, Swift, Flutter and C; a host-installed subscriber is
never overridden. The `AIMUX_LOG*` environment variables take precedence.

`level` is required and accepts exactly `off | error | warn | info | debug |
trace`. Omit the `logging` member to leave logging unchanged; an empty or
`null` level is invalid.

### What is logged

- `generate` span (provider / model / modality) around every top-level call
- `http_request` span (method / host / attempt) at the HTTP throat — all
  providers share it
- `request` / `response` events at `debug`: URL **without query string**,
  body size, header **count** (values are never logged)
- `retry` (warn) / `failed` (error) events with status, attempt, delay, reason
- Stream events at `debug`: `stream_connected`, `stream_first_byte` (TTFB),
  `stream_end` (chunk count + duration)

### Google AI Ultra plan

`create_google(settings)?.per_user_quota(model_id, user_agent)` creates a
streaming Gemini Interactions model. Supply the application's own user agent
and an authorized Google OAuth access token in the per-call
`Authorization: Bearer …` header. The caller owns consent and token refresh.
The client needs Google's `generative-language.peruserquota` scope and the
user needs an eligible plan.

The model posts the supplied conversation to `interactions:createPerUserQuota`
with `store: false`. It supports text, inline images and local function
calls. Plan requests exclude API keys and Cloud billing-project headers.
Authorization and quota errors are returned to the caller.
