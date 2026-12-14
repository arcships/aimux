# aimux-ops

Transport-independent operation dispatch for aimux's C and language adapters.
The crate owns operation registration, control decoding, runtime handle lifting,
resource ownership, error projection and stream framing. Generation, retries,
provider protocols, trace recording and replay algorithms remain in the existing
Rust engine crates.

Dependencies flow from adapters into `aimux-ops`, then into `aimux-core`,
`aimux-devtools`, `aimux-providers` and `aimux-provider-utils`. Canonical business DTOs contain no
binding handle IDs or adapter types. See the [operation table](../docs/api/ops.md)
for registered names and the runtime manifest for authoritative modes, handle
kinds, type paths, cancellation, capabilities and byte policies.

## Dispatch and ownership

`dispatch::call` and `dispatch::stream` use the shared registry and operation
table. `Dispatcher::new` supports an isolated registry and registration table.
Handlers receive `Target::Global` or `Target::Handle(Entry)`; handle `0` denotes
global scope. Global scope is never a resource kind.

Handles are decimal strings on JSON boundaries and never reused. Node/Python
adapters allocate owner tokens in trusted code with `Owner::new_node()` and
`Owner::new_python()`; C callers share `Owner::CProcess`. Primary and secondary
handles are checked against the same owner and declared kinds. Foreign handles
produce the same error as unknown IDs, without disclosing their kinds.
`handle.drop` succeeds for zero, unknown, dropped and foreign handles. Resources
are removed before cancellation and cleanup; cloned dependencies survive parent
handle removal. Owner release removes all owned entries before disposal.

Errors project to an `ErrorEnvelope` that depends only on the error; adapters and
operation status share that projection. The envelope carries no retry hint: read
`error.responseHeaders`, as with the AI SDK. Core owns generation retries and the
header parser (`aimux_provider::error::retry_after_ms_from_headers`), while uploads
and provider control calls do not add retries.

## Runtime configuration and tracing

`runtime.configure` accepts strict `logging` and `proxy` objects; `{}` inspects
state without freezing proxy configuration. Logger initialization uses the same
process guard as native and environment initialization and honors existing
host/environment precedence. A different requested level after initialization
fails with InvalidState; an identical programmatic request is idempotent.
The summary reports the requested level, configured flags and freeze flags,
without returning proxy URLs, credentials or environment directives.

The startup proxy freezes when the default transport is first acquired by HTTP,
WebSocket or guarded download code. Repeating its active configuration is
idempotent. The explicit native `set_default_transport` replacement API retains
its existing behavior; replacing a transport does not unfreeze startup settings.
Logging and proxy updates are separate process settings, not a transactional pair.

`trace.create` retains `auditMode: off|shared|strict`. `middleware.create` with
`kind: trace` retains its TraceStore and uses canonical `TraceMiddleware` (bound
to the owner's active-session map) for language models reached through
`model.wrap`, `provider.wrap` and `provider.custom`.
Omitting middleware auditMode inherits the store policy; explicit
`disabled|shared|strict` overrides it. `scopeName` isolates fingerprint history.
Shared and strict use the existing rules auditor. Trace storage retains hashes
and telemetry. Recording is separate: `recorder.create` accepts explicit
`capturePolicy: "metadata" | "payload"` under Schema 3 (`aimux-devtools`) with
deny-by-default `ExchangePolicy` header/query/body redaction and bounded
6 MiB/body, 8 MiB/line, and 64 MiB in-flight limits.

## Streams and limits

`transcription.start` returns an Operation handle. Native
`dispatch::operation_push` admits binary bytes and `dispatch::operation_next`
returns Part, Ended or Timeout. JSON `operation.next` uses the same polling
service; generic JSON calls to `operation.push` are InvalidOp. Input closure,
cancellation, consumer closure and the terminal result share one operation state.

Stream events and binary chunks are limited to 1 MiB. Default operation queues
hold 64 input and 256 output items, with 8 MiB budgets each; terminal delivery
has a separate first-writer slot. Admission reserves capacity before copying
binary payloads. These limits cover wire bytes and admitted queue payloads,
not every upstream provider allocation. One-shot JSON requests have no byte cap
in this layer. The existing core text pump uses an unbounded internal channel.
Realtime cleanup has a five-second bound and reports cleanup failure separately
from the terminal outcome. Blocking recorder I/O uses `spawn_blocking`; adapter
finalizers enqueue cleanup.

## Manifest and registered differences

`manifest::manifest()` exports all 79 operations, including two Decision
operations, four provider/registry management operations (`provider.descriptors`,
`registry.fromConfig`, `registry.list`, `registry.update`), and three Schema 3
transport-replay operations (`replay.session`, `replay.offlineModel`,
`replay.offline`) beyond RFC-0039's original 70, 24 handle kinds (`ReplayRun`
added in RFC-0048), error codes (including `recording` codes `106..=116`),
`generatorVersion`, `sources` (pinned upstream SDK versions/integrity), and a
`types` catalogue carrying per-type `revision` and transitive `schemaHash`.
Codegen publishes the C header, `schema/manifest.json` (which records `inputHash`
alongside `digest`), per-language `TYPE_SCHEMA_HASHES` constants, and JSON
schemas. Its `--check` detects missing, stale and changed outputs. The
manifest's `digest` field equals `manifest_digest()`; self-verifying either the
runtime manifest or `schema/manifest.json` removes both `digest` and `inputHash`
from the top-level object, sorts `ops` by `name`, recursively sorts all object
keys, and hashes the compact JSON with SHA-256.

Registered differences from RFC-0039 include the Decision kind and operations,
BinaryPush-only JSON rejection for operation.push, and the native finalizer
primitive `aimux_handle_finalizer`. Error envelopes use the canonical error name
and payload with no outer retryable field. Existing numeric code aliases remain:
code 3 covers three variants, code 6 covers two, and code 4 is reserved. Protocol
codes use 300+. Stdio, host control-flow callbacks and skills/Batch/Evaluation
operations are outside the exposed inventory. A parsed negative, non-finite
or out-of-range preferred retry
value blocks fallback; malformed nonnumeric text allows fallback.

Registered gaps:

- **G-a (closed by RFC-0051 C5b):** recorder, session store, and inference
  capture are isolated per `Owner` via `OwnerDevtools` on `HandleRegistry`,
  scoped through `aimux_core::observation::CallScope`, and released by
  `HandleRegistry::release_owner`.
- **G-b (closed by RFC-0048, PR #574 / #575):** recording writers and readers in
  `aimux-devtools` use strict Schema 3 (`CapturePolicy::{Metadata, Payload}`,
  four-state `Captured<T>`, deny-by-default `ExchangePolicy` redaction, and
  `Replayability` recomputation); Schema 1/2 reading is removed and returns
  `UnsupportedRecordingSchema` (`code 106`).
- **G-c (narrowed by RFC-0048, PR #575):** `credential.create` retains Future
  scope and returns `UnsupportedFunctionality`. `replay.capabilities` is now
  Current alongside `replay.session`, `replay.offlineModel`, and `replay.offline`
  for HTTP transport replay (`webSocket`, `download`, and `polling` report
  `false`). Provider WebSocket/credential settings unsupported by a native
  factory still fail explicitly.
- **G-d:** canonical business schemas and language DTO generation belong to
  RFC-0042. `cargo run -p aimux-codegen` writes the language DTOs from the
  embedded type schemas.
- **G-e:** release ordering/header packaging does not establish installation of
  every published asset on every platform.

Model source summaries are object-level owner-scoped metadata;
`provider.descriptors` exposes static `PackageDescriptor` metadata
(auth, setting fields, template params, capabilities, and default method)
for all 329 packages, while `Provider` handles retain canonical
`Arc<dyn Provider>` instances rather than full construction settings.

`provider.create` and `registry.fromConfig` are **trusted-caller** operations:
`envAllowlist` governs explicit `{ "env": "VAR" }` (`StringOrEnv`) config
interpolation only and does **not** restrict implicit per-provider default
environment variable fallbacks when credential or `baseUrl` settings are
omitted (do not allow untrusted callers to pass arbitrary `baseUrl` values with
omitted credentials). `provider.create` also validates `settings` strictly
against each package's `PackageDescriptor.settings`, so `organization` (accepted
only by `openai`) and `project` (accepted only by `openai` and `google_vertex`,
where `google_vertex` configures the GCP Vertex project) are rejected on preset
and other packages rather than injecting `OpenAI-Organization` /
`OpenAI-Project` headers (use `settings.headers` for custom headers).
