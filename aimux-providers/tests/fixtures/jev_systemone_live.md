# Official TypeSafe live recording

`jev_systemone_live.jsonl` contains two calls recorded on 2026-10-06 by aimux's
unified `JsonlRecorder` through the Python binding. The official endpoint was
`https://api.typesafe.ai/v1/systemone`; requested model `jev-latest` returned
`jev-1.13.0`.

The first call uses plain text state/descriptions. The second uses native JSON
state, object/array instructions, Boolean criteria, a structured Choice
description and structured Score levels. Each exercises Boolean, Choice and
Score. Inputs are synthetic test data. Authorization is automatically redacted.

These replace the earlier manually collected JSON fixture. Each recording
includes the actual HTTP exchange, timing and the result `decide` returned.
Offline provider tests replay the wire exchange via the shared replay helper;
Core and the CLI replay the recorded result.

The V4 layers record the provider identity only (`providerId`, `provider`,
`modelId`) and no capability snapshot; the envelope stays schema 2. The
decision options and results were then converted, offline and
deterministically, to the DecisionModelV4 shape: the options are `decide`
options (a question map with criteria), and the result is `decide`'s
(answers, usage with its total, warnings, rounding, provider metadata with the
probability source and per-answer confidence, and the response with the
recording time as its timestamp). The HTTP exchanges, including the request
and response bodies, are unchanged. The file as master recorded it is kept as
`aimux-core/tests/fixtures/master_decision_recordings.jsonl`.

The public JSON layer writes the recording envelope, the shared timeout type
and the decision options and results camelCase (`maxRetries`, usage
`inputTokens` / `outputTokens` / `totalTokens`, `rounding.probabilityDecimals`,
`providerMetadata.jev.probabilitySource`). Under RFC-0048 (§11 Q4), the fixture
was deterministically converted in place to Schema 3: request headers include
the transport-leaf `user-agent` (`ai-sdk-provider-utils/5.0.88`) and
`content-type: application/json`, authentication/unregistered headers omit
values, request and response bodies are base64-encoded (`chunks` with microsecond
offsets), and the legacy Schema 2 copy `master_decision_recordings.jsonl` was
removed. The original HTTP request and response JSON bytes remain unchanged.
