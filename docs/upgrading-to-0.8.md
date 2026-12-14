# Upgrading to aimux 0.8

0.8.0 is a **breaking release under pre-1.0 SemVer**. The breakage is
confined to the Rust crate graph and Rust public paths: RFC-0044 C0–C4
removed the `aimux-stream` crate, added `aimux-provider`, inverted the
`aimux-provider-utils` → `aimux-core` dependency, and moved the V4
provider specification layer out of `aimux-core` **without compatibility
re-exports**. If you only use `aimux` through the C ABI or a generated
binding (Node, Python, Go, Java, Kotlin, Swift, Flutter), nothing in your
source changes: the C ABI, the manifest ops set and the wire protocol are
unchanged, apart from the compact text-result JSON already described under
`[0.8.0]` in `CHANGELOG.md` (RFC-0049).

Every path below was checked against the source at the 0.8.0 release
commit. Line references are to that tree.

## Upgrade all layers together

The manifest digest changes in every release, and the typed bindings
negotiate it against the native library at load time. Upgrade the C
library, the generated bindings and `aimux-ops` in the same change; a
mixed install fails fast with a manifest-negotiation error rather than
silently misbehaving.

## Rust: crates.io

| Crate | 0.7.0 | 0.8.0 |
|---|---|---|
| `aimux-stream` | published | **removed** — merged into `aimux-provider-utils` |
| `aimux-provider` | — | **new**, first release; sits at the bottom of the graph |
| `aimux-provider-utils` | depended on `aimux-core` | depends only on `aimux-provider` |
| `aimux-core` | the whole library | call layer only; depends on `aimux-provider` and `aimux-provider-utils` |
| `aimux-providers`, `aimux-ops`, `aimux-ffi` | — | unchanged names, same roles |

Publishing order on crates.io is `aimux-provider` → `aimux-provider-utils`
→ `aimux-core` → `aimux-devtools` → `aimux-providers` → `aimux-ops` → `aimux-ffi`
(with `aimux-devtools` added in 0.9.0 / RFC-0051 C6a). If you
depended on `aimux-stream`, replace the dependency with
`aimux-provider-utils`; `SseStream`, `SseEvent` and `SseError` are
re-exported at its crate root (`aimux-provider-utils/src/lib.rs:121`)
and `extract_lines` likewise (`:79`).

## Rust: moved public paths

`aimux-core` keeps re-exports for the call layer (the per-operation
modules `generate_text`, `embed`, `decide`, … and the root `prelude`), so
`aimux_core::generate_text`, `aimux_core::rerank`, `aimux_core::prelude::*`
and the operations keep working. What moved is the **provider
specification layer** — the types a provider implementation or a
middleware author touches. `aimux-core` no longer re-exports any of it
(RFC-0044 §9: no facade), so every path in the left column must be
rewritten.

### Provider traits, errors, signals → `aimux-provider`

| 0.7 | 0.8 |
|---|---|
| `aimux_core::provider::{Provider, ProviderDiscovery, LanguageApi, RuntimeModel, ModelLimits}` | `aimux_provider::provider::{…}` (also at the crate root) |
| `aimux_core::language_model::LanguageModel`, `embedding_model::EmbeddingModel`, `image_model::ImageModel`, `speech_model::SpeechModel`, `transcription_model::TranscriptionModel`, `reranking_model::RerankingModel`, `video_model::VideoModel`, `search_model::SearchModel`, `decision_model::DecisionModel`, `files_model::Files`, `skills_model::Skills` | the same module names under `aimux_provider::` |
| `aimux_core::language_model_middleware`, `image_model_middleware` | `aimux_provider::language_model_middleware`, `aimux_provider::image_model_middleware` |
| `aimux_core::error::{AiMuxError, ApiCallError, ApiCallErrorOrigin}` | `aimux_provider::error::{…}` |
| `aimux_core::abort_signal::AbortSignal` | `aimux_provider::abort_signal::AbortSignal` |

`aimux_core::prelude::AiMuxError` still resolves — the core prelude
re-exports the error type for call-layer users — but a provider crate
should depend on `aimux-provider` directly and not pull `aimux-core` for
it.

### V4 wire types → `aimux-provider`

`aimux_core::{content, language_model_message, result, stream_part, tool,
options, shared, types, wire, timestamp, download}` moved wholesale to
`aimux_provider::{…}`. The commonly hit ones:

| 0.7 | 0.8 |
|---|---|
| `aimux_core::language_model_message::{ModelMessage, ModelPrompt, UserContent, AssistantContent, ToolContent, …}` | `aimux_provider::language_model_message::{…}` |
| `aimux_core::result::{GenerateTextResult, StreamTextResult, ContentPart, …}` (the wire/spec halves) | `aimux_provider::result::{…}` |
| `aimux_core::tool::{FunctionTool, ProviderTool, RawToolCall, …}` | `aimux_provider::tool::{…}` |
| `aimux_core::types::{FinishReason, Usage, Warning, …}` (the wire halves) | `aimux_provider::types::{…}` |
| `aimux_core::options::{CallOptions, ResponseFormat, …}` | `aimux_provider::options::{…}` |
| `aimux_core::download::{Download, DownloadFunction, …}` | `aimux_provider::download::{…}` |
| `aimux_core::stream_part::StreamPart` | `aimux_provider::stream_part::StreamPart` |

`aimux_provider::prelude` re-exports all of the above; if you used
`aimux_core::prelude::*` in a provider or middleware implementation,
switch that glob to `aimux_provider::prelude::*` and add the operation
names (`generate_text`, `embed`, …) you still need from
`aimux_core::prelude`.

### Recording helpers → `aimux-provider-utils`

| 0.7 | 0.8 |
|---|---|
| `aimux_core::message::{ModelMessage, ModelPrompt, …}` | `aimux_provider_utils::message::{…}` |
| `aimux_core::download_guard` | `aimux_provider_utils::download_guard` |
| `aimux_core::model_catalogue` | `aimux_provider_utils::model_catalogue` |
| `aimux_core::recording::is_sensitive_key` | `aimux_provider_utils::redaction::{is_sensitive_key, redact_json, sanitize_url}` |
| `aimux_core::recording::RecordingContext` | **removed** — use `aimux_provider_utils::DiagnosticScope` |
| `aimux_core::recording::ScopedStream` | **removed** — use `aimux_provider_utils::ScopedDiagnosticStream` |

`DiagnosticScope` is a task-local that carries `call_id`, `parent_call_id`,
`operation`, `phase`, `model_call { seq, attempt }` and the immutable
observer list; `DiagnosticScope::child(step, model)` is what router and
MoA use for sub-calls, and `DiagnosticScope::next_attempt()` advances the
retry counter. `Recorder` itself, `JsonlRecorder`, `RingRecorder`,
`init_recording`, `recorder()` and `RecorderFetchObserver` stay in
`aimux_core::recording`. `RecorderFetchObserver::new(recorder)` records every
model call made under the scope, and
`RecorderFetchObserver::for_call(call_id, recorder)` records only the call
whose id matches; both are available in default builds, without the
`test-support` feature. Attach one with
`DiagnosticScope::new(call_id, vec![observer])` or
`DiagnosticScope::with_additional_observer`. If you called
`RecordingContext::scope_stream` to attach recording to a custom `Fetch`, wrap
the fetch with `aimux_provider_utils::observe_fetch` under that
`DiagnosticScope` instead.

#### Calling `LanguageModel::do_stream` directly

A host that calls `LanguageModel::do_stream` itself, rather than through
`stream_text`, puts the scope around the future that starts the exchange
and delivers the call-level events the observer does not see:

```rust
use std::sync::Arc;

use aimux_core::recording::{
    JsonlRecorder, OutcomeRecord, OutcomeStatus, Recorder, RecorderFetchObserver,
};
use aimux_provider::options::CallOptions;
use aimux_provider_utils::{DiagnosticScope, FetchObserver};
use futures::StreamExt;

let call_id = "call-1";

// The observer and the scope must carry the same call id.
let recorder: Arc<dyn Recorder> = Arc::new(JsonlRecorder::new("recordings"));
let observer: Arc<dyn FetchObserver> =
    Arc::new(RecorderFetchObserver::for_call(call_id, recorder.clone()));
let scope = DiagnosticScope::new(call_id, vec![observer]);

// The host supplies the call-level input; the observer sees HTTP only.
recorder.record_input(call_id, &options, model.provider(), model.model_id());

// The scope must cover the future that starts the exchange.
let mut stream = DiagnosticScope::scope(Some(scope.clone()), model.do_stream(&options))
    .await?
    .stream;

while let Some(part) = stream.next().await {
    let _part = part?;
}

// The host supplies the terminal outcome (finish reason from the stream's
// `Finish` part), then flushes before reading the file or exiting.
recorder.record_outcome(
    call_id,
    &OutcomeRecord {
        status: OutcomeStatus::Success,
        finish_reason: Some("stop".into()),
        ..OutcomeRecord::default()
    },
);
recorder.flush();
```

When polling the stream can start new outbound requests (a model that opens
its HTTP request lazily while the stream is polled, or a stream that polls
another endpoint), also wrap the stream so every poll runs under the same
scope:

```rust
let mut stream = DiagnosticScope::scope_stream(Some(scope), stream);
```

An HTTP response that is already open does not need this: `ObservedFetch`
captures the exchange metadata and observers when the request starts, so
consuming the returned body outside the scope still records the exchange.

`RecorderFetchObserver` records the transport exchanges only. With
`JsonlRecorder`, a line is written as complete only when the recording has
the call-level input (`Recorder::record_input`), a terminal outcome
(`Recorder::record_outcome`), the transport-closed signal, and every
exchange finalized. The observer sends `record_transport_closed` for the
call when an exchange finishes; if the call ends without an observed
exchange, send it yourself. Call `Recorder::flush` (or `try_flush` to
observe write failures) before reading `recordings.jsonl` or exiting.
Attaching an observer through a scope is not a complete recording by
itself.

### Renamed or reshaped items

| 0.7 | 0.8 |
|---|---|
| `StreamPart::into_text_stream_part(self)` (inherent method on `aimux_core::stream_part::StreamPart`) | free function `aimux_core::generate_text::into_text_stream_part(part)` (`generate_text/text_stream_part.rs:189`) |
| `aimux_core::options::{ToolChoice, prepare_tool_choice}` | `aimux_core::prompt::{ToolChoice, prepare_tool_choice}` (also in `aimux_core::prelude`) |
| `aimux_ops::op::TypeRef.schema` (always present) | present only with the `aimux-ops/runtime-manifest` feature; default builds serve the precomputed `aimux_ops::manifest::{manifest, manifest_json, manifest_digest}` (#537) |

The `TypeRef::schema` change and the compact text-result JSON were
already listed under `[Unreleased]` when 0.7.0 shipped and are part of
0.8.0's breaking set; see `CHANGELOG.md` → `[0.8.0]` → *Compact text
result JSON (RFC-0049)* for the derivation table.

## Rust: recording content changes (same schema, new data)

If you diff cassettes or build tooling on `exchanges[]`, the recording
*format* is unchanged (schema 2), but what gets written differs
(RFC-0044 C3 / RFC-0048 Q1):

- A 2xx SSE stream dropped after a confirmed completion marker
  (`data: [DONE]`, Anthropic `message_stop`, Responses
  `response.completed`, Cohere `message-end`, Gemini `finishReason` +
  `usageMetadata`) finalises with `error: null` and stays replayable; a
  stalled stream killed by a chunk timeout still records
  `error: "response body abandoned"` and is skipped by replay.
- Redirect chains record one `HttpExchange` per hop with an incrementing
  `exchangeIndex`.
- Request bodies larger than 4 KiB are stored fully redacted (up to the
  1 MiB cap) instead of as `"[STRING N bytes]"` placeholders.
- Recorded request headers are the wire headers, including
  `user-agent`, `content-type` and SigV4 `x-amz-*`; secrets are redacted.

Old cassettes replay unchanged: the replay matchers key on the prompt,
provider and model, not on request bodies or headers.

> **Note for `0.9.0` (RFC-0048):** Recording Schema 2 is superseded in `0.9.0`
> by strict **Schema 3** (`RECORDING_SCHEMA = 3`, `capturePolicy: "metadata" | "payload"`,
> `ReplaySet`, and `target.modelRef` live replay; non-3 cassettes return
> `UnsupportedRecordingSchema`). The 0.8 SSE completion-marker and redirect
> distinction above is preserved explicitly at the transport terminal layer via
> `terminal: { "type": "completed", "by": "eof" | "protocol-marker" | "redirect" }`
> vs `{ "type": "abandoned" }` (RFC-0051 §7.1). See `CHANGELOG.md` → `[Unreleased]`
> and `rfc/0048-recording-schema-3-and-transport-replay.md`.

## Bindings

No source change. Rebuild against the 0.8.0 native library so the
manifest digest matches; the Node, Python, Go, Java, Kotlin, Swift and
Flutter artefacts are versioned 0.8.0 alongside it.

## Migration checklist

- [ ] `Cargo.toml`: drop `aimux-stream`, add `aimux-provider` if you
      implement a provider or middleware; keep `aimux-core` for
      operations.
- [ ] Rewrite `aimux_core::{provider, language_model, embedding_model,
      image_model, speech_model, transcription_model, reranking_model,
      video_model, search_model, decision_model, files_model,
      skills_model, language_model_middleware, image_model_middleware,
      error, abort_signal, content, language_model_message, result,
      stream_part, tool, options, shared, types, wire, timestamp,
      download}` → `aimux_provider::…`.
- [ ] Rewrite `aimux_core::{message, download_guard, model_catalogue}`
      → `aimux_provider_utils::…`; `recording::is_sensitive_key` →
      `redaction::is_sensitive_key`.
- [ ] Replace `RecordingContext` / `ScopedStream` with `DiagnosticScope`
      / `ScopedDiagnosticStream`.
- [ ] `part.into_text_stream_part()` →
      `aimux_core::generate_text::into_text_stream_part(part)`.
- [ ] `aimux_core::options::{ToolChoice, prepare_tool_choice}` →
      `aimux_core::prompt::…`.
- [ ] `TypeRef::schema` users: enable `aimux-ops/runtime-manifest` or
      read `aimux_ops::manifest::manifest()`.
- [ ] Upgrade the native library and the bindings together.
- [ ] `cargo check` the workspace; every moved path fails to resolve at
      compile time, so nothing breaks silently.

## Rollback

Pin every `aimux-*` crate to `=0.7.0`. Cassettes recorded under 0.8.0
replay on 0.7.0 (same schema 2), but a 0.8.0 recording of a redirected
or large-body exchange carries more data than 0.7.0 ever wrote; 0.7.0
replay ignores the extra exchanges and bodies.
