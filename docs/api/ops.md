# Shared operations

> **0.6.0 / ops 1.0; 0.7.0 added four registry/descriptor operations and 0.9.0
> (RFC-0048) adds three transport-replay operations without changing the ops major version.**
> Every binding calls these operations. 0.7.0 added `provider.descriptors`,
> `registry.fromConfig`, `registry.list` and `registry.update` (76 operations,
> up from 72) and the direct `chat` / `responses` / `completion` / `messages`
> methods on `provider.model`, `model.resolve` and `provider.custom`. 0.9.0 adds
> `replay.session`, `replay.offlineModel`, and `replay.offline` (79 operations,
> 24 handle kinds including `ReplayRun`) and promotes `replay.capabilities` from
> `Future` to `Current`. For the
> 0.5 constructor/error migration, see [Upgrading to 0.6](../upgrading-to-0.6.md).

`aimux-ops` exposes the following registered operation names. Use
`runtime.describe` for versions, manifest digest and available names. The Rust
`manifest::manifest()` and C `aimux_manifest_json` provide authoritative modes,
allowed handle kinds, cancellation and DTO schemas. See the
[crate README](../../aimux-ops/README.md) for ownership, limits and registered gaps.

| Family | Operations |
|---|---|
| abort | `abort.create`, `abort.signal` |
| auth | `auth.codexRefresh` |
| catalogue | `catalogue.fetch` |
| composite | `composite.moa`, `composite.router` |
| credential | `credential.create` |
| decision | `decision.capabilities`, `decision.decide` |
| embedding | `embedding.embed`, `embedding.embedMany` |
| files | `files.upload` |
| handle | `handle.drop` |
| image | `image.generate` |
| middleware | `middleware.create` |
| model | `model.info`, `model.resolve`, `model.wrap` |
| operation | `operation.cancel`, `operation.inputDone`, `operation.next`, `operation.push`, `operation.status` |
| output | `output.toOpenAI` |
| provider | `provider.create`, `provider.custom`, `provider.default`, `provider.descriptors`, `provider.files`, `provider.invoke`, `provider.model`, `provider.wrap` |
| recorder | `recorder.attach`, `recorder.create`, `recorder.export`, `recorder.flush`, `recorder.stats`, `recorder.stop` |
| registry | `registry.create`, `registry.fromConfig`, `registry.list`, `registry.provider`, `registry.update` |
| replay | `replay.capabilities`, `replay.create`, `replay.dryRun`, `replay.inspect`, `replay.live`, `replay.offline`, `replay.offlineModel`, `replay.session` |
| reranking | `reranking.rerank` |
| runtime | `runtime.configure`, `runtime.describe` |
| search | `search.search` |
| sessionStore | `sessionStore.attach`, `sessionStore.calls`, `sessionStore.create`, `sessionStore.list` |
| speech | `speech.generate` |
| text | `text.consume`, `text.generate`, `text.generateObject`, `text.generateOpenAI`, `text.stream`, `text.streamOpenAI` |
| toolRepair | `toolRepair.apply`, `toolRepair.applyResult`, `toolRepair.context` |
| trace | `trace.aggregate`, `trace.clear`, `trace.create`, `trace.export`, `trace.sessionChain`, `trace.sessionTrajectory` |
| transcription | `transcription.generate`, `transcription.start` |
| transport | `transport.create` |
| video | `video.generate` |

`output.toOpenAI` is registered once by the output-conversion handler in misc.
`credential.create` advertises Future scope and returns
UnsupportedFunctionality; `replay.capabilities` is Current and reports
supported HTTP transport replay capabilities (`webSocket`, `download`, and
`polling` are `false`), and the other registered operations use existing Rust
capabilities. Unsupported middleware kinds and native factory settings fail
explicitly. `provider.create` and `registry.fromConfig` are trusted-caller
operations: `envAllowlist` gates `{ "env": "VAR" }` (`StringOrEnv`) config
interpolation only and does not restrict implicit per-provider default
environment variable fallbacks when credential or `baseUrl` settings are
omitted. This inventory does not claim live provider or platform validation.
