# RFC-0039 implementation

This document describes the implementation in this tree. The ops manifest
(precomputed at build time as a compressed snapshot and served at runtime via
`aimux_ops::manifest`) contains 79 operations, 24 resource kinds and 112
top-level manifest type entries (with 183 input and 245 output definitions in
`typeDefs`). ABI v1 is `65536` (`1 << 16`) and ops is `1.0`.
Capability registration is not evidence that a live provider or every supported
platform has been tested. See the
[conformance matrix](rfc-0039-conformance.md) and
[coverage ledger](rfc-0039-coverage-ledger.md) for evidence and its limits.

## Crate placement and dependencies

An arrow means “depends on”; the C ABI arrow is a native call boundary.

```text
C/C++, Go, Java, Swift, Dart ──C ABI──> aimux-ffi
Kotlin ──> same-version Java
aimux-ffi ────────────────┐
bindings/node (napi-rs) ──┼──> aimux-ops ──> aimux-providers
bindings/python (PyO3) ──┘         ├──────> aimux-devtools
                                   ├──────> aimux-provider-utils
                                   └──────> aimux-core
aimux-providers ──> aimux-provider, aimux-provider-utils
aimux-devtools ──> aimux-core, aimux-provider, aimux-provider-utils
aimux-core ──> aimux-provider, aimux-provider-utils
aimux-provider-utils ──> aimux-provider
tools/aimux-codegen ──> aimux-ops (feature: runtime-manifest)
```

`aimux-ops/Cargo.toml` also declares `miniz_oxide` (to decompress the embedded
manifest snapshot), `serde`, `serde_json`, Tokio, futures, SHA-256, and
`schemars` (whose schema-generation path is gated behind the opt-in
`runtime-manifest` feature so production binaries do not link it).
Ops does not depend on FFI, napi or PyO3. Canonical business DTOs stay in
`aimux-provider` and `aimux-core`; ops owns control DTOs, registration, handle
lifting, error projection, framing and Operation admission. Providers retain
protocol conversion, factories and offline transport assembly; core retains
generation, retry and call observation; `aimux-devtools` retains tracing,
session tracking, Schema 3 recording and transport replay algorithms.
Jev construction uses the existing public `JevConfig`/`JevProvider` constructors.

## Dispatch and handle ownership

```text
① adapter extracts owned inputs
   C: validate pointers/UTF-8, reset outputs, use checked abi::block_on
   Node: async napi runtime bridge; Python: release GIL around blocking work
② dispatch::{call,stream}(Ctx, HandleId, op, params)
   exact descriptor/mode → object controls → primary and secondary owner/kind checks
③ ops::<family>::handler(Ctx, Target, params)
   canonical Rust call → canonical result or business event
④ ErrorEnvelope or FrameStream(event*, end) → language projection
```

`Target::Global` is separate from `Target::Handle(Entry)`. Only ID 0 selects
global scope; it is not a HandleKind. IDs allocate monotonically from 1, never
reuse or wrap, and fail with HandleExhausted on exhaustion. JSON uses unsigned
decimal strings; C uses `uint64_t`. The deserializer accepts leading zeros,
while emitted IDs are normalized decimal strings.

`Owner::CProcess` is shared by C ABI consumers. Trusted adapters allocate
`Owner::Node(id)` per Env and `Owner::Python(id)` for interpreter ownership using
the process allocator; user inputs never supply owner tokens. The registry
clones strong references while locked and releases the lock before invoking or
disposing resources. A resolved model, files object, wrapper or composite can
outlive the source handles. Admitted ordinary calls can finish after drop;
dropping Abort does not signal it, while dropping Operation closes/cancels it.
`release_owner` removes entries before cleanup and signals retained Operations.

All secondary fields listed in `runtimeHandleFields`, including wildcard paths,
and the C abort argument use the same typed owner resolver. Foreign and unknown
handles have identical undisclosing errors. `handle.drop` is admitted before
lookup: 0, unknown, already-dropped and foreign IDs succeed; foreign drops do
nothing. This preserves idempotence without disclosing whether another owner
has a resource or allowing it to be disposed. Explicit close/drop does not flush a recorder. C drop may dispose a
resource synchronously; the finalizer helper queues it off the GC thread.

The 24 kinds are Provider, Registry, Language, Embedding, Image, Speech,
Transcription, Reranking, Video, Search, Decision, Files, Operation, Abort,
Fetch, WebSocket, Download, CredentialResolver, Middleware, TraceStore,
Recorder, SessionStore, ReplaySession and ReplayRun.

The provider `default_method` metadata uses a process-level weak side table keyed
by canonical `Arc<dyn Provider>` identity. It never retains a provider strongly,
and insertions prune expired entries. This is descriptor metadata; the handle
registry still holds the canonical provider and enforces owner isolation.

## Complete operation table

`G` means only global handle 0. `Models` means Language, Embedding, Image,
Speech, Transcription, Reranking, Video, Search and Decision. `All` means the
24 resource kinds; handle.drop additionally admits 0/unknown IDs. Functions
below are in `aimux_ops::ops`; `dispatch` and `Operation` refer to
`aimux-ops/src/dispatch.rs` and `aimux-ops/src/operation.rs`. Modality functions
are emitted by the local `model_call!` macro. Mode is the actual descriptor
mode, not an inference from the operation name.

| Operation | Mode | Primary handle kinds | Implementing function | Scope |
|---|---|---|---|---|
| `abort.create` | call | G | `handles::abort_create` | Current |
| `abort.signal` | call | Abort | `handles::abort_signal` | Current |
| `auth.codexRefresh` | call | G | `misc::codex_refresh` | Current |
| `catalogue.fetch` | call | G | `misc::catalogue_fetch` | Current |
| `composite.moa` | call | G | `composite::moa` | Current |
| `composite.router` | call | G | `composite::router` | Current |
| `credential.create` | call | G | `handles::credential_create` | Future: UnsupportedFunctionality |
| `decision.capabilities` | call | Decision | `decision::decision_capabilities` | Current |
| `decision.decide` | call | Decision | `decision::decision_decide` | Current |
| `embedding.embed` | call | Embedding | `modalities::embed` | Current |
| `embedding.embedMany` | call | Embedding | `modalities::embed` | Current |
| `files.upload` | call | Files | `files::upload` | Current |
| `handle.drop` | call | All | `dispatch::Dispatcher::call_registered (drop special case)` | Current |
| `image.generate` | call | Image | `modalities::generate_image` | Current |
| `middleware.create` | call | G | `handles::middleware_create` | Current |
| `model.info` | call | Models | `registry::info` | Current |
| `model.resolve` | call | Registry | `registry::resolve` | Current |
| `model.wrap` | call | Models | `registry::wrap` | Current |
| `operation.cancel` | call | Operation | `operation::cancel` | Current |
| `operation.inputDone` | call | Operation | `operation::input_done` | Current |
| `operation.next` | poll | Operation | `operation::next` | Current |
| `operation.push` | binaryPush | Operation | `dispatch::operation_push → Operation::try_push` | Current |
| `operation.status` | call | Operation | `operation::status` | Current |
| `output.toOpenAI` | call | Language | `misc::to_openai` | Current |
| `provider.create` | call | G | `provider::create` | Current |
| `provider.custom` | call | G | `provider::custom` | Current |
| `provider.default` | call | G | `provider::default_provider` | Current |
| `provider.descriptors` | call | G | `provider::provider_descriptors` | Current |
| `provider.files` | call | Provider | `files::provider_files` | Current |
| `provider.invoke` | call | Provider | `provider::invoke` | Current |
| `provider.model` | call | Provider | `provider::model` | Current |
| `provider.wrap` | call | Provider | `provider::wrap` | Current |
| `recorder.attach` | call | Recorder | `recording::attach` | Current |
| `recorder.create` | call | G | `recording::create` | Current |
| `recorder.export` | call | Recorder | `recording::export` | Current |
| `recorder.flush` | call | Recorder | `recording::flush` | Current |
| `recorder.stats` | call | Recorder | `recording::stats` | Current |
| `recorder.stop` | call | Recorder | `recording::stop` | Current |
| `registry.create` | call | G | `registry::create` | Current |
| `registry.fromConfig` | call | G | `registry::from_config` | Current |
| `registry.list` | call | Registry | `registry::list` | Current |
| `registry.provider` | call | Registry | `registry::provider` | Current |
| `registry.update` | call | Registry | `registry::update` | Current |
| `replay.capabilities` | call | ReplaySession | `replay::offline::capabilities` | Current |
| `replay.create` | call | G | `replay::create` | Current |
| `replay.dryRun` | call | ReplaySession | `replay::dry_run` | Current |
| `replay.inspect` | call | ReplaySession | `replay::inspect` | Current |
| `replay.live` | call | ReplaySession | `replay::live` | Current |
| `replay.offline` | call | ReplayRun | `replay::offline::offline` | Current |
| `replay.offlineModel` | call | ReplayRun | `replay::offline::offline_model` | Current |
| `replay.session` | call | ReplaySession | `replay::offline::start_session` | Current |
| `reranking.rerank` | call | Reranking | `modalities::rerank` | Current |
| `runtime.configure` | call | G | `runtime::configure` | Current |
| `runtime.describe` | call | G | `runtime::describe` | Current |
| `search.search` | call | Search | `modalities::search` | Current |
| `sessionStore.attach` | call | SessionStore | `session::attach` | Current |
| `sessionStore.calls` | call | SessionStore | `session::calls` | Current |
| `sessionStore.create` | call | G | `session::create` | Current |
| `sessionStore.list` | call | SessionStore | `session::list` | Current |
| `speech.generate` | call | Speech | `modalities::generate_speech` | Current |
| `text.consume` | call | Language | `text::consume` | Current |
| `text.generate` | call | Language | `text::generate` | Current |
| `text.generateObject` | call | Language | `text::generate_object` | Current |
| `text.generateOpenAI` | call | Language | `text::generate_openai` | Current |
| `text.stream` | stream | Language | `text::stream` | Current |
| `text.streamOpenAI` | stream | Language | `text::stream_openai` | Current |
| `toolRepair.apply` | call | G | `misc::repair_apply` | Current |
| `toolRepair.applyResult` | call | G | `misc::repair_apply_result` | Current |
| `toolRepair.context` | call | G | `misc::repair_context` | Current |
| `trace.aggregate` | call | TraceStore | `trace::aggregate` | Current |
| `trace.clear` | call | TraceStore | `trace::clear` | Current |
| `trace.create` | call | G | `trace::create` | Current |
| `trace.export` | call | TraceStore | `trace::export` | Current |
| `trace.sessionChain` | call | TraceStore | `trace::session_chain` | Current |
| `trace.sessionTrajectory` | call | TraceStore | `trace::session_trajectory` | Current |
| `transcription.generate` | call | Transcription | `modalities::transcribe` | Current |
| `transcription.start` | call | Transcription | `operation::start` | Current |
| `transport.create` | call | G | `handles::transport_create` | Current |
| `video.generate` | call | Video | `modalities::generate_video` | Current |

`provider.create` and `registry.fromConfig` are trusted-caller operations that
support all 329 packages (including `openai_compatible` via
`provider_from_config_with_transport`) and accept strict package-validated
settings (including `StringOrEnv` credential references with optional
`envAllowlist`, package-specific settings, `params`, `fetch`, `webSocket`, and
`credentialResolver`). `envAllowlist` governs explicit `{ "env": "VAR" }`
(`StringOrEnv`) interpolation only and does not restrict implicit per-provider
default environment variable fallbacks when credential or `baseUrl` fields are
omitted (untrusted callers must not supply arbitrary `baseUrl` values with
omitted credentials). Passing `organization` or `project` to preset or
non-supporting native packages is rejected with `InvalidArgument` rather than
injecting `OpenAI-Organization` / `OpenAI-Project` headers, and on
`google_vertex` `settings.project` configures the GCP Vertex project rather than
setting `OpenAI-Project` (pass custom headers via `settings.headers` instead). Accepted keys do not imply support by every
factory, and `package_descriptor` supplies the authoritative `default_method`
(also recorded for providers built by `registry.fromConfig`). WebSocket and
credential slots are resolved then explicitly rejected when unsupported.
`provider.default` takes a package and default settings and rejects
`openai_compatible`. `provider.descriptors` returns static `PackageDescriptor`
metadata for all 329 packages. `provider.invoke` only accepts `listModels`.
`provider.model` supports `Provider::language_model_with_api`
(`LanguageApi::{Chat, Responses, Completion, Messages}`) alongside standard
modality constructors. `model.resolve` takes an explicit
`{modelRef:{namespace,key,method,modelId}}` (where `method` accepts
`"chat"`, `"responses"`, `"completion"`, and `"messages"` as well as the
standard modality methods); it never falls back to a gateway, and both
`provider.model` and `model.resolve` return `UnsupportedFunctionality` (code 8)
when a provider does not expose a requested `LanguageApi` or optional modality
and preserve the constructor's own error (such as `NoSuchModel` code 9 or
`InvalidArgument` code 5) when an offered constructor rejects `modelId`.
`registry.update` validates all entries before applying multi-key updates
atomically under a single write lock (dropping displaced providers outside the
lock, or deriving from a single snapshot when `derive: true`).
`model.wrap` supports existing Language/Image wrappers, not invented wrappers
for every model kind. Trace middleware uses the canonical `TraceMiddleware` hook.

Runtime logging/proxy configuration shares native initialization authorities;
identical settings are idempotent and changed/frozen settings fail InvalidState.
An empty inspection request does not freeze proxy state. Logging and proxy
updates are separate settings, not a transaction. Summaries omit secret values.
Recording requires explicit `capturePolicy: "metadata" | "payload"` under Schema 3
with deny-by-default `ExchangePolicy` header/query/body redaction. Trace stores support off/shared/strict audit policy; trace
middleware inherits it unless disabled/shared/strict is supplied explicitly.

## C ABI: sixteen exports

The generated authority is [aimux.h](../aimux-ffi/include/aimux.h); implementations
are in `aimux-ffi/src/abi.rs`. All fallible functions return NULL on success or
an owned `aimux_error_t*` on failure. Outputs are reset before validation.

| Export | Behavior and ownership |
|---|---|
| `aimux_abi_version()` | Returns packed ABI major/minor. |
| `aimux_manifest_json(char **out_json)` | Allocates manifest JSON. |
| `aimux_call(uint64_t, const char*, const char*, uint64_t, char**)` | Blocking call; last handle is optional Abort (0 = none). |
| `aimux_stream(uint64_t, const char*, const char*, uint64_t, aimux_event_cb, void*)` | Blocking stream; callback receives borrowed frame JSON and context. |
| `aimux_call_async(uint64_t, const char*, const char*, uint64_t, aimux_call_callback_t, void*)` | Non-blocking call; invokes callback once on a runtime thread with owned result JSON or error. |
| `aimux_stream_async(uint64_t, const char*, const char*, uint64_t, aimux_event_batch_callback_t, void*)` | Non-blocking stream; validates acceptance synchronously and delivers ordered borrowed frame batches ending with a standalone End frame. |
| `aimux_operation_push(uint64_t, const uint8_t*, size_t)` | Validates and copies/consumes input before return; NULL is valid only with length 0. |
| `aimux_operation_next_part(uint64_t, int64_t, char**, int32_t*)` | Nonnegative timeout; PART=1 allocates JSON; ENDED=2/TIMEOUT=3 allocate none; errors clear both outputs. |
| `aimux_abort(uint64_t)` | Callback-safe signal without block_on; invalid handles are ignored. |
| `aimux_drop(uint64_t)` | Idempotent C-owner removal; 0/unknown are harmless. |
| `aimux_handle_finalizer(void*)` | Pointer value encodes the handle; never dereferences it; queues drop using the initialized runtime. |
| `aimux_free_string(char*)` | Frees an owned returned string; NULL-safe. |
| `aimux_error_free(aimux_error_t*)` | Frees an owned error; NULL-safe. |
| `aimux_error_code(const aimux_error_t*)` | Reads saved code; NULL gives 0. |
| `aimux_error_message(const aimux_error_t*)` | Allocates saved message; embedded NUL is replaced in this display accessor. |
| `aimux_error_json(const aimux_error_t*)` | Allocates saved full envelope; JSON preserves escaped NUL. |

The pointer-encoded finalizer token is limited to uintptr_t width. Dart uses
its own allocated uint64 token and native queue trampoline on 32-bit targets.

Inputs are borrowed NUL-terminated UTF-8. Do not pass invalid owned pointers,
double-free, or omit terminators: these are caller violations. Free every owned JSON/getter string with `aimux_free_string` and every owned error with
`aimux_error_free`. Stream callbacks (`aimux_stream` and `aimux_stream_async`) receive
borrowed frames that must never be freed; copy any retained bytes before return.
`aimux_call_async` completion callbacks receive an owned `result_json` or `error` and
must release it once with `aimux_free_string` or `aimux_error_free`. Retain context until
the stream finishes or the final async callback returns. Blocking reentry, including from
a Tokio caller, returns ReentrantCall. Abort is safe inside a callback. Host
exceptions must be latched by adapters and raised after native return; a
callback that never returns cannot be forcibly interrupted.

## Error envelope and retries

```json
{"kind":"protocol","code":300,"message":"invalid op: missing.op","error":{"name":"InvalidOp","message":"missing.op"}}
```

The four domains are aimux, recording, binding and protocol. `error` preserves
the canonical payload, nested causes, Retry attempt history, open fields and
missing/null distinctions. A payload name discriminates variants sharing a
code. AI_APICallError uses code 11, not 1; no HTTP status is invented for local
configuration/parse failures. Unknown payloads remain available to consumers.

`OpsError::envelope()` is a pure function of the error, so C getters, stream
terminals and Operation status each project it on demand and agree. The envelope
carries no derived retry hint and nothing in ops reads a clock for errors; a
caller that needs a delay reads `error.responseHeaders`. The sole parser in core
(case-insensitive retry-after-ms, retry-after seconds, HTTP dates, with checked
finite, nonnegative conversion and truncation toward zero) is used by core retry
and provider polling at the moment they wait; a parsed invalid preferred numeric
value stops fallback, malformed text permits the next header, and the legacy
`retry_after_hint()` rejects values above i64::MAX. Hints never authorize a
retry; generation policy stays in core and bindings add no retry loop.

| Protocol payload | Code |
|---|---:|
| InvalidOp | 300 |
| InvalidParams | 301 |
| UnsupportedOpsVersion | 302 |
| ConcurrentConsumer | 303 |
| InvalidState | 304 |
| ResourceLimit | 305 |
| HandleExhausted | 306 |

AiMux uses 1–20 with 4 reserved; Recording uses 100–116 (100–105 for recorder
and file persistence errors, 106–116 for Schema 3 and transport replay errors
mapped from `aimux_devtools::replay::ReplayError`); Binding uses 200–206.
Code 3 aliases InvalidResponseData, ToolCallNotFoundForApproval,
ToolChoiceViolation and TypeValidation; code 6 aliases InvalidPrompt and
MissingToolResults.

## Streams, Operation and limits

Preflight errors emit no frames. Accepted streams emit zero-based decimal
`seq` values, `event` frames and exactly one `end` with success/error/cancelled.
Business finish/recoverable error parts remain events. After delivering end,
the C stream returns NULL rather than returning a second error. Wrapper failure
latches once, aborts native work and is reported after callbacks finish.

`transcription.start` checks doStream before acceptance and returns a decimal
Operation ID. Connection failure after acceptance becomes durable terminal
state. Binary push admission is ordered against idempotent inputDone; acceptance
does not mean provider processing. Only one poll reader is admitted; another
gets ConcurrentConsumer. Buffered parts precede the terminal error, delivered
once; later polls return Ended and status retains the outcome. Poll Timeout
does not terminate the operation. Cancel reports first/alreadyRequested/
alreadyTerminal and cannot overwrite completed success.

| Bound | Implemented value |
|---|---|
| Realtime input | 64 admitted items and 8 MiB |
| Output | 256 admitted items and 8 MiB |
| Single binary chunk / serialized stream frame | 1 MiB, including frame overhead |
| Node/Python bridge | 64 frames and 8 MiB; terminal separate |
| Realtime cleanup | Five seconds total; cleanup failure separate from outcome |

QueueLimits/OperationLimits can be lowered, never made zero or increased beyond
defaults. Checked wire-size counters and binary admission run before copying;
terminal storage does not need data capacity. Full bounded queues stop their
producer; consumer close can abandon queued data and cancels the operation.
Synchronous binary admission reports ResourceLimit on a full input queue.
One-shot JSON requests have no byte cap here. These are admitted-payload bounds,
not a bound on all engine allocations (G-g), and remain proposals for freeze.
Recorder I/O uses spawn_blocking, and registry locks do not cross await/join.

## Manifest and generation chain

```text
① family descriptors + register → dispatch::registrations (sorted by name)
② manifest::generate_manifest (feature `runtime-manifest`) → descriptors + kind/code/type catalogue + `schemars` schemas
③ aimux-codegen → aimux-ops/src/manifest.json.zlib (zlib-9 snapshot) + aimux-ops/src/manifest.digest (SHA-256)
                    + C header + seven language constant files + schema/ops/*.json
                    + business schemas (schema/types/*.json) and every binding's DTOs
                    + tools/aimux-codegen/generated-files.json
④ default runtime builds: manifest::{manifest_json, manifest, manifest_digest} decompress/read the embedded snapshot without linking `schemars`
⑤ language loaders/bridges + handwritten facades consume shared dispatch/ABI
```

The digest removes top-level `digest` (and `inputHash` in emitted
`schema/manifest.json`), sorts `ops` by `name`, and recursively sorts all
object keys before hashing compact UTF-8 JSON with SHA-256 (non-`ops` arrays
preserve their order). Each type
entry has an ID and Rust path; ops-owned controls/wrappers carry schemas and
embedded business fields have x-aimux-type references. Schema IDs use JSON Schema
2020-12 with local resolvable refs. Strict controls reject unknown keys while
providerOptions/metadata/explicit JSON stay open.

Live schema generation from Rust types via `schemars` lives behind the opt-in
`aimux-ops/runtime-manifest` feature (`aimux_ops::manifest::generate_manifest`
and `TypeRef::schema`). Default builds omit `TypeRef::schema` and serve the
precomputed compressed snapshot (`aimux-ops/src/manifest.json.zlib`, decompressed
once via `miniz_oxide`, plus `aimux-ops/src/manifest.digest`) with byte-for-byte
identical JSON and digest. `aimux-codegen` enables `runtime-manifest` and always
runs the live generator, so `--check` compares freshly generated outputs against
both the committed snapshot and every managed binding/schema file without
rewriting. The generator emits `schema/types/*.json` and the DTOs and codecs of
every binding (RFC-0042 D8, G-d). It does not generate language facades, the
operation registration code, this document or the complete eight-language vector
corpus; the last remains G-i rather than an implicit claim.
Separately, `bindings/flutter/tool/generate_ffi.py` consumes the C header to generate its
FFI declarations and packaged header; Java's JNA declarations are handwritten
and tested against the primitive signatures, not emitted by aimux-codegen.

The generated file set is checked against the live manifest by the commands below;
this documentation audit does not claim a successful generator run.
At load, Node, Python, and Java (+ Kotlin) check the exact `ABI_VERSION` while Go,
Swift, and Flutter check ABI major compatibility (`>> 16`), and every adapter checks exact
`opsVersion`. For
manifest compatibility, adapters prefer an exact generated `MANIFEST_DIGEST`
match and fall back to verifying every entry in the generated `TYPE_SCHEMA_HASHES`
table against `manifest.types[].schemaHash` (per-type `revision` and transitive
`schemaHash` metadata live in `schema/manifest.json`). Schema presence does not validate live handles,
owner isolation, capabilities or state transitions.

## Verification gates

These commands are reproducible gates, not a claim that all ran for this
documentation change or that their existence establishes release readiness.

| Gate | Existing command / evidence |
|---|---|
| Dispatch, ownership, stream, error and manifest | `cargo test -p aimux-ops --no-default-features` (production snapshot-only path) and `cargo test -p aimux-ops --features runtime-manifest` (live `schemars` parity + `type_schemas`; including ops_matrix, handle_lifecycle, stream_terminal, error_envelope_golden, manifest_contract) |
| Native ABI and deletion | `cargo build -p aimux-ffi` then `cargo test -p aimux-ffi`; exports_smoke_test compares actual cdylib symbols |
| Generated outputs and schemas | `cargo test -p aimux-codegen`; `cargo run -p aimux-codegen -- --check` (CI step "Ops manifest and generated artifact drift") |
| Generated DTOs | `python3 scripts/check_dto_vectors.py <languages>` round-trips `contract-tests/dto` through each binding's generated codecs (CI runs it per binding) |
| C/C++ | `bash scripts/test-c-abi.sh --run`; separate `--asan` mode; accepted live-stream branch needs configured provider parameters |
| Go | `bindings/go/test-abi.sh` and `bindings/go/test-native.sh` (fixture and real-library results separate) |
| Java / Kotlin | Gradle tests for each binding; cached-classpath local runners are separate fallback evidence |
| Swift | Binding SwiftPM tests or its standalone runners; macOS execution does not establish simulator linkage |
| Dart | Binding analyzer, native runtime tests and bridge tests; Android/iOS packaging and symbol gates remain separate |
| Node / Python | Native and facade/bridge suites; socket-dependent provider cases and installed packages require their own results |
| Workspace | `cargo fmt --all -- --check`; `cargo clippy --workspace --all-targets -- -D warnings`; workspace tests and docs |

The manifest matrix uses probe handlers to test routing/admission across all
79 names and 24 kinds plus global/invalid states; it does not execute every
business operation. Family suites test real dispatch with existing engine
traits. stream_terminal runs all eleven native shared scenarios; its external
driver hook remains ignored unless explicitly enabled. Cross-language complete
vectors, performance/size gates (RFC-0038) and per-platform build/test/package/
install evidence are additional obligations. Release order/header packaging
are configured in `.github/workflows/release.yml` but do not establish G-e closure.

## Registered differences from RFC-0039

These register implementation differences against the RFC examples and original
inventory; the canonical business error union remains owned by RFC-0042.

- **D1 — Error envelope (§6.1 example):** The implementation follows RFC-0042: the outer object is `kind`, `code`, `message` and `error`, with no derived retry hint (read `error.responseHeaders`, as with the AI SDK; #334); `error` is AI SDK error JSON with `name` and, where defined, `isRetryable`, with no top-level `retryable` or `type`, because RFC-0042 owns the canonical error union. The RFC-0039 §6.1 example still shows `type`; it is to be corrected to `name` when this branch is merged up with master, since the RFC file is not on this branch's base.
- **D2 — Decision (§3.1–§3.2):** `Decision`, `decision.decide` and `decision.capabilities` extend the original eight-model, 70-operation table to nine model kinds and 72 operations because the source baseline already exposes Decision and its Jev constructors.
- **D3 — Error registrations (§6.1):** Protocol errors use fixed codes 300..306, AiMux codes extend through 20, code 4 stays reserved, code 3 aliases three variants and code 6 aliases two variants, because existing numeric meanings must survive the ABI replacement.
- **D4 — Finalizer ABI (§4.1):** `aimux_handle_finalizer(void *token)` is the fourteenth export because GC cleanup needs a nonblocking pointer-signature entry rather than a cast of `aimux_drop(uint64_t)`.
- **D5 — Resource budgets (§5.3):** The implemented 64/256-item, 8 MiB queue, 1 MiB event/chunk and five-second cleanup values remain proposals for stable freeze because RFC-0038 measurement and platform evidence are still required.
- **D6 — Operation polling (§3.2), resolved:** `operation.next` is registered as `poll`, matching the RFC. JSON dispatch and the native polling primitive still use the same Operation service and part/ended/timeout results.
- **D7 — Binary input (§3.2):** `operation.push` is BinaryPush-only and the synchronous native admission path returns ResourceLimit when full, because it must reserve input capacity before copying without waiting on an async queue; Rust `Operation::push` retains asynchronous backpressure.
- **D8 — Foreign handles (§3.3):** Foreign-owner lookup returns InvalidHandle with no `actual` kind and the same message as an unknown ID, while foreign `handle.drop` succeeds without effect, because the owner boundary must not disclose resources.
- **D9 — Retry-hint parser (§6.2):** The single parser lives in `aimux_core::error::retry_after_ms_from_headers` and is used by core retry and provider polling; ops neither re-exports it nor derives a hint, because the envelope carries none (#334). A parsed invalid preferred number blocks fallback, while malformed text permits it.
- **D10 — Current capability scope (§11.4):** Stdio, host fetch/token/model/telemetry callbacks, raw one-shot binary upload, native passthrough and skills/Batch/Evaluation operations are not exposed because they require separate capabilities beyond the existing engine.

- **D11 — D8 delivery order (§0.1.7), delivered:** The maintainer accepted business Schema/DTO generation after the ops/ABI switch, with ts-rs and `scripts/gen_ts_types.py` retained as the transitional business generation chain. This was a delivery-order exception. #268 delivered D8: `aimux-codegen` generates the business schemas and every binding's DTOs, and ts-rs, `scripts/gen_ts_types.py` and their drift gate are removed. Generated types are checked by `cargo run -p aimux-codegen -- --check` (CI step "Ops manifest and generated artifact drift") and by `python3 scripts/check_dto_vectors.py <languages>`.
- **D12 — Schema-2 retention (§7.1), closed by RFC-0048 (PR #574, PR #575):** Schema-2 read/write retention is finished and removed. `aimux-devtools::recording` now writes and validates strict Schema 3 (`RECORDING_SCHEMA = 3`), Schema 1/2 reading and `ProviderRecord` are removed, and non-3 inputs fail explicitly with `UnsupportedRecordingSchema` (`code 106`).
- **D13 — Integers above 2^53 in Node (RFC-0042 §7.2):** RFC-0042 §7.2 says a binding must not silently round an arbitrary JSON number to a float and that convenience projections validate explicitly. JavaScript numbers are IEEE doubles, so Node rounds integers above 2^53 when it decodes and re-encodes a DTO and does not validate them. The DTO vector checker therefore compares Node values as doubles (`DOUBLE_NUMBERS` in `scripts/check_dto_vectors.py`). `ModelLimits/002.json` (u64::MAX) and `ModelLimits/003.json` (2^53+1) exercise it; they replace 2^64-1 in the envelope's former retry hint, removed in #334. Handle and sequence ids are decimal strings and are not affected.
- **D14 — Single-value tags in Go:** Go decodes a single-value (literal) tag field as an ordinary string and accepts any value, while Java, Dart, Swift and Python reject any other value.
- **D15 — u64 above 2^63-1 in Java and Dart:** Java and Dart hold integers as signed 64-bit values and cannot represent u64 above 2^63-1. The checker excludes any vector holding such a value for them (`INT64_NUMBERS` in `scripts/check_dto_vectors.py`): `ModelLimits/002.json` (u64::MAX) is skipped there, and `ModelLimits/003.json` (2^53+1, inside i64) still runs.
- **D16 — Explicit nulls in Node:** The Node binding exposes TypeScript declarations without a codec, so a value keeps exactly what `JSON.parse` produced: an explicit `null` on an ordinary optional field stays `null`, while the Rust types and the Go, Java, Swift, Dart and Python codecs fold it to an omitted key. The DTO vector checker compares Node with the input vector instead of a vector's `expect` file (`DECLARATION_ONLY` in `scripts/check_dto_vectors.py`). `ModelLimits/004.json` (an explicit `null` on an optional u64, with `004.expect.json`) covers it, replacing `ErrorEnvelope/002.json`, which was removed with the envelope's retry hint in #334. Python folds such a `null` too: its generated models omit a `null` on every optional field except JSON values and presence fields (`Ty::keeps_null` in `tools/aimux-codegen`).
- **D17 — Untagged unions are ordered (§7.3):** Tagged unions are disjoint `oneOf` branches keyed by a literal tag, but unions that serde decodes untagged (for example `ToolChoice`, a mode string or a tool object) are `anyOf` marked `x-aimux-codec: ordered-untagged`, and every codec takes the first branch that decodes, in schema order, exactly as serde does. Making them disjoint would change the wire shape the AI SDK defines.
- **D18 — JNA declarations (§9.3):** The Java binding's JNA declarations for the 14 C ABI primitives (`bindings/java/src/main/java/ai/arcships/aimux/AimuxFFI.java`) are written by hand; `AbiContractTest` pins the exact set of 14 primitives and the portable `size_t` width and exercises them against the C fixture library; the generator owns the header, constants and DTOs. The primitive set is small and frozen with the ABI version, so a generated copy would add an emitter without removing a source of drift.
- **D19 — Reference docs (§10.1, §10.2):** API reference pages under `docs/api/` are handwritten prose that links to the generated type files; only `docs/api/providers.md` is generated, by `scripts/gen_providers_doc.py`, and checked by the CI step "Providers doc generator drift". `aimux-codegen --check` therefore covers every generated code, schema and constant file but no document table.
- **D20 — Provider descriptors and config-driven registry operations:** Four additional operations (`provider.descriptors`, `registry.fromConfig`, `registry.list`, `registry.update`) extend the runtime manifest beyond the Decision addition (`D2`, 72 operations) to 76 operations so callers can inspect static `PackageDescriptor` metadata for all 329 packages, build `Registry` handles directly from declarative configuration documents, enumerate registered keys, and apply in-place or derived registry updates.
- **D21 — Hand-authored registrations and language facades (§10.1):** Operation descriptors and dispatch registrations in `aimux-ops/src/ops/` as well as each binding's idiomatic wrapper/facade layer (`bindings/node/src/native.ts`, `bindings/python/python/aimux/__init__.py`, `bindings/go/aimux.go`, `bindings/java/src/main/java/ai/arcships/aimux/Aimux.java`, `bindings/swift/Sources/Aimux/Aimux.swift`, `bindings/flutter/lib/src/native.dart`) are hand-authored rather than generated. The runtime manifest (`aimux-ops/src/manifest.rs` / `schema/manifest.json`) is projected from the Rust registrations, and `aimux-codegen` derives headers, op constants, JSON schemas, and DTO types/codecs from that manifest (see also D18 and R160).
- **D22 — Schema 3 transport replay operations (RFC-0048, PR #575):** Three additional operations (`replay.session`, `replay.offlineModel`, `replay.offline`) and `HandleKind::ReplayRun` extend the runtime manifest beyond `D20` (76 operations, 23 kinds) to 79 operations and 24 kinds, while `replay.capabilities` is promoted from `Future` to `Current` to report HTTP transport replay support (`matchers: ["exact", "sequential"]`, `selection: ["score", "prefix"]`, `pacing: ["immediate"]`, `offlineProviders`, `webSocket: false`, `download: false`, `polling: false`).

## Registered gaps

- **G-a — Process-wide capture (closed by RFC-0051 C5b):** `HandleRegistry` now maintains per-`Owner` `OwnerDevtools` (attached recorder, attached `SessionTracker`, and shared `ActiveSessions` handle), scopes `text.*`, `decision.*`, non-LM modality ops, and `replay.live` through `aimux_core::observation::CallScope`, binds `middleware.create { kind: "trace" }` to the owner's `ActiveSessions`, and releases owner capture state on `HandleRegistry::release_owner`. Process-wide `RECORDER`, `SESSION_STORE`, and `SESSION_INFERER` globals are removed.
- **G-b — Recording compatibility (closed by RFC-0048, PR #574 / #575):** Writers and readers in `aimux-devtools::recording` use strict Schema 3 (`RECORDING_SCHEMA = 3`, `CapturePolicy::{Metadata, Payload}`, four-state `Captured<T>`, deny-by-default `ExchangePolicy` header/query/body redaction, 6 MiB base64 body / 8 MiB line / 64 MiB in-flight budgets, and `Recording::replayability(policy)` recomputation). Schema 1/2 reading and `ProviderRecord` are removed; non-3 cassettes return `UnsupportedRecordingSchema` (`code 106`). Remaining RFC-0048 §9 non-goals are registered in `docs/aisdk-architecture-alignment.md` §9.1.
- **G-c — Future capabilities (narrowed by RFC-0048 §7, PR #575):** `credential.create` retains `Future` scope and returns `UnsupportedFunctionality`. `replay.capabilities` is now `Current` and reports actual HTTP transport replay support (`webSocket: false`, `download: false`, `polling: false`).
- **G-d — Business schemas and DTO generation (closed by #268):** `aimux-codegen` generates the business schemas and every binding's DTOs from the Rust types (RFC-0042 D8); ts-rs and `scripts/gen_ts_types.py` are removed.
- **G-e — Release installation evidence:** Release publishing orders ops before FFI and packages the header, but installation and execution of every platform asset are not established here because build and packaging definitions alone do not establish release closure.
- **G-f — Provider metadata (partially closed):** Static package descriptors (`provider.descriptors`), authoritative default methods for all 329 packages, and direct language-model method dispatch (`Provider::language_model_with_api`, `provider.model`, `model.resolve`) are now delivered; per-handle construction provenance beyond owner-scoped model reference summaries, non-language vendor extension methods (`provider.invoke` accepts only `listModels`), and direct string/registry model lifting in `text.*` requests remain absent because entries retain canonical Arcs and text requests still require resolved model handles.
- **G-g — End-to-end memory bound:** Queue and wire limits do not bound every provider allocation or the existing unbounded core text pump because this layer controls admitted payloads rather than rewriting core streaming internals.
- **G-h — Generated-product consistency:** Partially closed for schema metadata and load negotiation: `schema/manifest.json` emits per-type `revision` and transitive `schemaHash` for every manifest type, generated bindings emit `TYPE_SCHEMA_HASHES` and fall back to checking every generated `TYPE_SCHEMA_HASHES` entry against `manifest.types[].schemaHash` on whole-manifest digest mismatch (consumed-type subset negotiation via `hello` remains deferred with D10), and `aimux-codegen` generates DTO schemas and parity vectors across bindings. Remaining G-h scope covers a raw C per-type hash helper (R116), optional `hello`/`requiredTypeCapabilities` subset negotiation (D10), and per-platform installed-asset and distribution verification.
- **G-i — Cross-language and platform conformance:** Exhaustive eight-language business-vector execution, same-source release evidence, installed-wheel checks and all platform sanitizer/link/install results are not established here because narrower local and fixture suites do not prove the full matrix; Dart Windows streaming is explicitly unsupported.
- **G-k — Offline mock-model migration (closed by RFC-0048, PR #575):** Offline language and decision replay is exposed at the HTTP transport layer through `replay.create` (`ReplaySession` holding `Arc<ReplaySet>`) → `replay.session` (`HandleKind::ReplayRun` holding `Arc<ReplaySession>`) → `replay.offlineModel` (returning an offline `Language` or `Decision` handle backed by `create_offline_provider` and `ReplaySession::fetch`) or one-shot `replay.offline` (`{ result, consumed, total }`). `MockReplayModel` and `MockDecisionReplayModel` are removed.
