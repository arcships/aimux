# Upgrading to aimux 0.9

0.9.0 is a **breaking release under pre-1.0 SemVer**. It covers five breaking
areas across the Rust workspace and the shared operations/binding DTO contract:

1. **Developer-tooling extraction (`aimux-devtools`) and zero globals** (RFC-0051 / RFC-0044 C5–C6).
2. **Recording Schema 3 and transport-layer replay** (RFC-0048).
3. **Token usage counters widened from `u32` to `u64`** across Rust and every generated binding (#591).
4. **V4 multimodal `DecisionState` wire contract** (`DecideOptions.state`, `DecisionCallOptions.state`, guarded URL downloads, and `DecisionAnswer::Refusal`) (#580).
5. **Explicit callback future lifetimes on middleware traits** for `async-trait 0.1.95` compatibility (#592).

Every crate, module, and symbol path below was checked against the 0.9.0 release tree.

## Upgrade all layers together

The manifest digest changes in every release, and generated bindings negotiate
it against the native library at load time. Upgrade the native library,
`aimux-ops`, and every language binding together to `0.9.0`.

## Rust: crates.io

| Crate | 0.8.x | 0.9.0 |
|---|---|---|
| `aimux-devtools` | — | **new**, first release; owns `devtools`, `recording`, `replay`, `session`, `trace`, and `logging` |
| `aimux-core` | included devtools, recording, replay, session, trace | call runtime only (`generate_text`, `embed`, `decide`, `observation`, …) |
| `aimux-provider-utils` | included `logging` | `logging` moved to `aimux-devtools`; gained `ExchangePolicy` and `provider_response_body_preference` |
| `aimux-providers` | dev-dep on `aimux-core` | no dependency on `aimux-core` or `aimux-devtools` |
| `aimux-provider`, `aimux-ops`, `aimux-ffi` | — | unchanged names; `aimux-ops` now owns per-owner `OwnerDevtools` |

Publishing order on crates.io is `aimux-provider` → `aimux-provider-utils` →
`aimux-core` → `aimux-devtools` → `aimux-providers` → `aimux-ops` → `aimux-ffi`.

## 1. Moved developer-tooling paths & zero globals (RFC-0051)

`aimux-core` and `aimux-provider-utils` no longer re-export developer-tooling
modules. Add `aimux-devtools = "0.9"` to `Cargo.toml` if you use recording,
replay, session tracking, cache-audit tracing, or logging initialization:

| 0.8.x | 0.9.0 |
|---|---|
| `aimux_core::devtools::*` | `aimux_devtools::devtools::*` (also re-exported at `aimux_devtools::*`) |
| `aimux_core::recording::*` (including `RecorderFetchObserver::new` / `for_call`) | `aimux_devtools::recording::*` |
| `aimux_core::replay::*` | `aimux_devtools::replay::*` |
| `aimux_core::session::*` | `aimux_devtools::session::*` |
| `aimux_core::trace::*` (`TraceMiddleware`, `TraceOptions`, `DefaultSession`, `RingTraceStore`, …) | `aimux_devtools::trace::*` |
| `aimux_provider_utils::logging::*` (`init_logging`, `configure_logging`, `auto_init_from_env`, …) | `aimux_devtools::logging::*` |
| `aimux_core::generate_text::provider_response_body_preference` | `aimux_provider_utils::provider_response_body_preference` |

Process-wide globals and helpers (`init_recording`, `recorder()`,
`init_session_store`, `session_store()`, `init_session_infer`,
`session_inferer()`, `resolve_session_id`, `session_calls`, `list_sessions`,
`TraceLayer`, `LanguageModelMiddleware::wrap_model`) are removed without
compatibility shims:

- Scope recording and session tracking explicitly with
  `aimux_devtools::Devtools::scope(...)` (built via `Devtools::builder()`).
- Replace `TraceLayer` with `aimux_devtools::trace::TraceMiddleware` wrapped
  via `aimux_core::wrap_language_model`.

## 2. Recording Schema 3 & transport replay (RFC-0048)

- Recording format moved from Schema 1/2 to strict **Schema 3**
  (`RECORDING_SCHEMA = 3`). `ReplaySet::load` rejects non-3 cassettes with
  `ReplayError::UnsupportedRecordingSchema` (`code 106`) and enforces
  `deny_unknown_fields` (`InvalidFixture`, `code 107`).
- `CapturePolicy::Full` (`"full"`) is renamed to `CapturePolicy::Payload`
  (`"payload"`) in Rust and in `recorder.create`.
- Legacy `MockReplayModel`, `MockDecisionReplayModel`, `ProviderRecord`, and
  `rebuild_provider` / `rebuild_decision_provider` are removed. Use
  `aimux_devtools::replay::ReplaySession` + `aimux_providers::create_offline_provider`
  for transport replay, or `replay.session` / `replay.offlineModel` /
  `replay.offline` via `aimux-ops` and the language bindings.
- `recording` error codes `106..=116` are added across Rust, C FFI, and all
  generated bindings.

## 3. Token usage counters widened to `u64` (#591)

All public and wire token counters widened from `u32` to `u64`:

- `aimux-provider`: `InputTokenUsage`, `OutputTokenUsage`, `EmbeddingUsage`,
  `ImageUsage`, `DecisionUsage`.
- `aimux-core`: `LanguageModelUsage`, `InputTokenDetails`, `OutputTokenDetails`,
  `DecideUsage`, `ChatCompletionUsage`, `PromptTokensDetails`,
  `CompletionTokensDetails`, and `tokens_per_second`.
- Prefer the new saturating SSOT constructors
  (`InputTokenUsage::{from_inclusive_total, from_parts}`,
  `OutputTokenUsage::{from_inclusive_total, from_parts}`, and
  `clamp_token_count_f64`) over manual subtraction or narrowing casts.
- **Binding numeric-domain notes:**
  - Rust, Go, Swift, Python, and C FFI represent `[0, u64::MAX]` losslessly.
  - **Node.js**: JavaScript `number` is IEEE-754 double precision, so values
    above `2^53 - 1` (`Number.MAX_SAFE_INTEGER`) round to double on decode.
  - **Java & Dart/Flutter**: Generated DTO fields use signed 64-bit integers
    (`Long` / `int`), covering `[0, i64::MAX]`.

## 4. V4 multimodal `DecisionState` wire (#580)

- `DecideOptions.state` changed from `DecisionInput` to `DecisionState`
  (`Text` | `Object` | `Parts(Vec<DecisionStatePart>)`), and
  `DecisionCallOptions.state` changed to `DecisionModelV4State`
  (`Vec<DecisionModelV4StatePart>`). (`DecisionInput` remains used for question
  `instructions` and `criteria`.)
- `DecideOptions` gained `#[serde(skip)] pub download: Option<DownloadFunction>`.
  Passing remote HTTP(S) file URLs in `state` without a `download` function now
  returns a `DownloadError` instead of implicitly fetching.
- `DecisionAnswer::Refusal` is surfaced in question-map order without retrying
  when a model refuses a decision.

## 5. Middleware trait lifetimes (`async-trait 0.1.95`) (#592)

If you implement `LanguageModelMiddleware` or `ImageModelMiddleware` directly,
add the explicit lifetime parameters to match the updated trait signatures:

- `LanguageModelMiddleware::wrap_generate<'a, 'b>(...)`
- `LanguageModelMiddleware::wrap_stream<'a, 'b>(...)`
- `ImageModelMiddleware::wrap_generate<'a>(...)`

## Bindings

Regenerated `0.9.0` bindings include:
- `u64` / `int64` usage counter types,
- `CapturePolicy` `"payload"` and `replay.session` / `replay.offlineModel` / `replay.offline` ops (`HandleKind::ReplayRun`, `recording` codes `106..=116`),
- `DecisionState` / `DecisionStatePart` multimodal state DTOs (`DecideOptions.state`).

Upgrade the native library and your language package to `0.9.0` together.

## Migration checklist

- [ ] Add `aimux-devtools = "0.9"` if you use recording, replay, sessions, tracing, or logging; rewrite `aimux_core::{devtools, recording, replay, session, trace}` and `aimux_provider_utils::logging` imports to `aimux_devtools::…`.
- [ ] Replace global recording/session helpers and `TraceLayer` with `Devtools::scope(...)` and `TraceMiddleware`.
- [ ] Update `"full"` capture policies to `"payload"` and re-record or migrate Schema 1/2 cassettes to Schema 3.
- [ ] Update Rust `u32` token-usage annotations/casts to `u64` (and Java `Integer` → `Long` where typed usage DTOs are accessed).
- [ ] Update `DecideOptions.state` / `DecisionCallOptions.state` callers to `DecisionState` / `DecisionModelV4State`, supplying `DecideOptions.download` if using remote file URLs.
- [ ] Add `<'a, 'b>` / `<'a>` lifetime parameters on custom `LanguageModelMiddleware` / `ImageModelMiddleware` implementations.
- [ ] Upgrade the native library and generated bindings together to `0.9.0`.

## Rollback

Pin all `aimux-*` crates and bindings to `=0.8.1`. Note that Schema 3 cassettes
recorded under `0.9.0` are not readable by `0.8.x` replay.
