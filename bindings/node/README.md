# Node ops binding

> **0.6.0.** This binding uses ABI 1 / ops 1.0. The 0.5 top-level
> `openai`/`generateText` helpers are removed. See
> [Upgrading to 0.6](../../docs/upgrading-to-0.6.md).

The napi adapter awaits `aimux_ops::dispatch` on napi-rs's Tokio runtime. It does
not use the C ABI, create a blocking runtime, retry calls, or accept JavaScript
fetch/model/token/telemetry implementations.

```ts
import { Client, LanguageModel } from '@arcships/aimux'

const client = new Client()
const provider = await client.provider({ package: 'openai', settings: { apiKey: '...' } })
const model = await provider.model('gpt-4o-mini', 'languageModel')
try {
  if (!(model instanceof LanguageModel)) throw new Error('Expected Language')
  console.log((await model.generate('Hello')).text)
  const controller = new AbortController()
  for await (const frame of await model.stream('Hello', {}, { signal: controller.signal })) {
    // Data errors remain data. Only the explicit end frame describes termination.
    if (frame.type === 'event') console.log(frame.event)
    else console.log(frame.outcome, frame.error)
  }
} finally {
  await model.close()
  await provider.close()
}
```

The raw entrypoint `@arcships/aimux/raw` exposes the `Runtime` class with
`runtime.call(handle, op, paramsJson, abort?)` and
`runtime.stream(...)`. It transports the same DTOs and
frames as the typed facade. `runtime.abort(signal?)` creates a native Abort.
`runtime.operationPush(handle, bytes)` admits bytes before returning a Promise.
A full input queue rejects immediately with ResourceLimit (305); it never waits
for capacity. Accepted bytes are copied before the caller can mutate the buffer.
Handle IDs and sequence numbers are decimal strings, including beyond 2^53.
Resources belong to their Node Env; they cannot be transferred to workers.

Streams have a 64-item / 8 MiB data bridge and a 1 MiB serialized frame limit.
They stop pulling upstream when full. The terminal has a separate slot, so
cancellation cannot lose its outcome behind a full queue. `return()`, `throw()`,
`readable(iterator).getReader().cancel()`, object collection, and Env teardown
cancel the underlying work. Explicit cancellation can interrupt pending reads
and capacity waits. A forgotten live iterator can retain its bounded queue;
close it explicitly when it is no longer needed.

Errors expose the shared `kind`, numeric `code`, `message` and `error` payload.
The AI SDK payload retains `name`, `isRetryable`, `responseHeaders` (read
`retry-after` there, as with the AI SDK) and other variant fields. Data error events and end-frame error envelopes stay
plain DTOs. Raw and typed call/next rejections use `AimuxError`.
The payload's `cause` is also the standard `error.cause`: an
`AimuxCauseError` for a nested AI SDK error (`name` and the whole `error`
payload) or an `AimuxSourceError` for an underlying OS, TLS or parser error,
each with its own `cause` down the chain. A retry error's `cause` is its last
attempt, the AI SDK `lastError`.

`close()` is idempotent. Recorder persistence is explicit: await `flush()` and
inspect its result before closing; finalization does not flush. Dropping a
provider does not revoke a model's strong reference. Dropping an Operation
cancels it; dropping an Abort releases the handle without signalling shared work.

The binding checks the generated ABI version, ops version, and manifest
compatibility (`MANIFEST_DIGEST` fast-path with full `TYPE_SCHEMA_HASHES`
`schemaHash` fallback) at load, and exposes `manifest` and `manifestDigest` on `Client` and raw `Runtime`.

Run `npm run test:facade` for the JSON-transport facade tests (Node with TypeScript stripping,
22.18+). These tests use a transport double. Run `npm run test:native` after
building a real napi binary for owner/error/Env integration checks. `npm run test:lifecycle` runs local HTTP timer, slow-consumer, cancellation and
shutdown scenarios; it requires permission to listen on loopback sockets. `npm test`
also replays all 11 JSON scenarios from `AIMUX_CONTRACT_VECTORS/scenarios`
(default: `contract-tests/ops/scenarios` in the repository) through the native call
boundary, real Dispatcher, framing and bounded queue. It builds an isolated addon
with the `contract-tests` feature for the scripted source; release builds do not
expose test operations. Set `AIMUX_BUILD_COMMAND` to a Cargo build wrapper if
needed. The scenario driver does not read expected output. `npm test` requires
the production binary for the other native suites. Rust bridge
unit tests exercise real channel/byte limits and cancellation with synthetic
streams. Build the addon with `npm run build:debug` and the typed facade with
`npm run build:typed`. Run Rust unit tests with
`cargo test --manifest-path bindings/node/Cargo.toml --lib`.

For C ABI parity, build `aimux-ffi`, set `AIMUX_FFI_LIBRARY` to its absolute library
path, and run `npm run test:c-parity` (Python 3 is required). This compares the
same provider, registry, trace, recorder, session, replay and error vectors.

Recorder, session storage, and inference state are isolated per owner (Realm)
via `HandleRegistry` and released when the realm closes. Trace middleware
wraps language models using a TraceStore. Credential resolver creation and replay
transport capabilities report UnsupportedFunctionality. Recording schemas and
per-type DTO schemas/hashes (`schema/types/*.json`, `TYPE_SCHEMA_HASHES`) are
generated; per-platform installation verification remains separate release work.
