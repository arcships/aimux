//! Test-First contract tests for RFC-0048 Step 3: Schema 3 types, strict
//! validation, sensitivity/size-budget sanitization, `replayability`
//! recomputation, `ReplaySet`, and `RecorderFetchObserver`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use aimux_core::generate::{GenerateTextOptions, generate_text};
use aimux_devtools::devtools::Devtools;
use aimux_devtools::recording::{
    CapturePolicy, Captured, CompletionReason, ErrorDetail, Exchange, ExchangeBoundary,
    ExchangeRequest, ExchangeResponse, ExchangeTerminal, ExchangeTiming, ForbiddenReason,
    InputRecord, JsonlRecorder, MissingReason, ModelCallRecord, ModelCallRef, OutcomeRecord,
    OutcomeStatus, RECORDING_BODY_BUDGET, RECORDING_LINE_LIMIT, RECORDING_SCHEMA,
    RecordedExchangePhase, RecordedHeader, RecordedModel, RecordedModelRef, RecordedOutcomeError,
    Recorder, RecorderFetchObserver, Recording, RecordingOperation, RecordingTarget, Replayability,
    ResponseChunk, RingRecorder, TransportErrorKind,
};
use aimux_devtools::replay::{ReplayError, ReplayLimits, ReplaySet, Similarity};
use aimux_provider::error::{AiMuxError, ApiCallError, ApiCallErrorOrigin};
use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_message::LanguageModelMessage;
use aimux_provider::options::CallOptions;
use aimux_provider::result::{GenerateContent, GenerateResult, StreamResult};
use aimux_provider::types::{FinishReason, FinishReasonUnified, Usage};
use aimux_provider_utils::{
    DiagnosticScope, Fetch, FetchError, FetchObserver, FetchRequest, FetchResponse,
    baseline_exchange_policy, observe_fetch,
};
use async_trait::async_trait;
use base64::Engine;
use bytes::Bytes;
use futures::{StreamExt, stream};
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use serde_json::{Value, json};

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn valid_schema3_recording(call_id: &str, prompt_text: &str) -> Recording {
    let prompt = vec![LanguageModelMessage::user_text(prompt_text)];
    let options = CallOptions::new(prompt.clone());
    let req_body = br#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}"#;
    let resp_body = br#"{"id":"chatcmpl-1","choices":[{"message":{"content":"ok"}}]}"#;
    let mut rec = Recording {
        schema: RECORDING_SCHEMA,
        call_id: call_id.to_owned(),
        recorded_at: "2026-12-14T00:00:00.000Z".to_owned(),
        operation: RecordingOperation::LanguageModel,
        target: RecordingTarget {
            model_ref: Some(RecordedModelRef {
                namespace: "default".to_owned(),
                key: "openai".to_owned(),
                method: "chat".to_owned(),
                model_id: "gpt-4o".to_owned(),
            }),
            model: RecordedModel {
                provider: "openai.chat".to_owned(),
                model_id: "gpt-4o".to_owned(),
            },
        },
        session_id: None,
        session_step: None,
        capture_policy: CapturePolicy::Payload,
        input: Captured::Captured {
            value: InputRecord {
                prompt,
                options: serde_json::to_value(&options).unwrap(),
            },
        },
        model_calls: vec![ModelCallRecord {
            seq: 0,
            attempt: 1,
            parent: None,
            step_label: None,
            model: RecordedModel {
                provider: "openai.chat".to_owned(),
                model_id: "gpt-4o".to_owned(),
            },
        }],
        exchanges: vec![Exchange {
            exchange_id: "0.1.1".to_owned(),
            phase: RecordedExchangePhase::Model,
            model_call: ModelCallRef { seq: 0, attempt: 1 },
            exchange_index: 1,
            boundary: ExchangeBoundary::TransportLeaf,
            request: ExchangeRequest {
                method: "POST".to_owned(),
                url: "https://api.openai.com/v1/chat/completions".to_owned(),
                headers: vec![
                    RecordedHeader {
                        name: "authorization".to_owned(),
                        value: None,
                    },
                    RecordedHeader {
                        name: "content-type".to_owned(),
                        value: Some("application/json".to_owned()),
                    },
                ],
                body: Captured::Captured {
                    value: b64(req_body),
                },
            },
            response: Some(ExchangeResponse {
                status: 200,
                headers: vec![RecordedHeader {
                    name: "content-type".to_owned(),
                    value: Some("application/json".to_owned()),
                }],
            }),
            chunks: Captured::Captured {
                value: vec![ResponseChunk {
                    offset_us: 1000,
                    data: b64(resp_body),
                }],
            },
            timing: ExchangeTiming {
                response_head_offset_us: Some(500),
                terminal_offset_us: Some(1500),
            },
            terminal: Some(ExchangeTerminal::Completed {
                by: CompletionReason::Eof,
            }),
            truncated: None,
        }],
        outcome: OutcomeRecord {
            status: OutcomeStatus::Success,
            finish_reason: Some("stop".to_owned()),
            usage: None,
            error: None,
            error_detail: Captured::NotApplicable,
            decision_result: Captured::NotApplicable,
        },
        complete: true,
        transport_closed: true,
        replayability: Replayability::default(),
    };
    rec.replayability = rec.replayability(baseline_exchange_policy);
    rec
}

fn load_value(value: &Value) -> Result<ReplaySet, ReplayError> {
    ReplaySet::load(&value.to_string(), ReplayLimits::default())
}

#[test]
fn non_schema3_recordings_return_unsupported_recording_schema_before_field_validation() {
    assert_eq!(RECORDING_SCHEMA, 3);
    // Inline Schema 2 recording (replaces deleted master_*_recordings.jsonl fixtures).
    let schema2_line = r#"{"schema":2,"call_id":"legacy-call","recorded_at":"2026-10-13T00:00:00Z","input":{"prompt":[],"options":{}},"provider":{"provider":"openai","model_id":"gpt-4o"},"exchanges":[],"outcome":{"status":"success"},"complete":true,"transport_closed":true}"#;
    let err = ReplaySet::load(schema2_line, ReplayLimits::default()).unwrap_err();
    assert!(matches!(
        err,
        ReplayError::UnsupportedRecordingSchema { found: 2 }
    ));
    assert_eq!(err.code(), "UnsupportedRecordingSchema");

    for version in [0u32, 1, 2, 4, 99] {
        let line = json!({"schema": version, "anything": "ignored"}).to_string();
        let err = ReplaySet::load(&line, ReplayLimits::default()).unwrap_err();
        assert!(
            matches!(err, ReplayError::UnsupportedRecordingSchema { found } if found == version),
            "version {version}: {err:?}"
        );
    }
}

#[test]
fn strict_schema3_validation_rejects_unknown_fields_bad_base64_and_broken_invariants() {
    let base = serde_json::to_value(valid_schema3_recording("c1", "hello")).unwrap();
    assert!(load_value(&base).is_ok());

    // Unknown top-level field & snake_case alias rejected.
    let mut unknown = base.clone();
    unknown["extraField"] = json!(true);
    assert!(matches!(
        load_value(&unknown),
        Err(ReplayError::InvalidFixture { line: 1, .. })
    ));

    let mut snake = base.clone();
    snake["call_id"] = snake.as_object_mut().unwrap().remove("callId").unwrap();
    assert!(matches!(
        load_value(&snake),
        Err(ReplayError::InvalidFixture { line: 1, .. })
    ));

    // Empty callId and duplicate callId rejected.
    let mut empty_id = base.clone();
    empty_id["callId"] = json!("");
    assert!(matches!(
        load_value(&empty_id),
        Err(ReplayError::InvalidFixture { line: 1, .. })
    ));
    let dup = format!("{base}\n{base}");
    assert!(matches!(
        ReplaySet::load(&dup, ReplayLimits::default()),
        Err(ReplayError::InvalidFixture { line: 2, .. })
    ));

    // Invalid strict base64 (missing padding / invalid chars) rejected.
    let mut bad_b64 = base.clone();
    bad_b64["exchanges"][0]["request"]["body"] = json!({"type": "captured", "value": "abc"});
    assert!(matches!(
        load_value(&bad_b64),
        Err(ReplayError::InvalidFixture { line: 1, .. })
    ));

    // Duplicate (seq, attempt), dangling parent, cyclic parent rejected.
    let mut dup_mc = base.clone();
    dup_mc["modelCalls"]
        .as_array_mut()
        .unwrap()
        .push(base["modelCalls"][0].clone());
    assert!(matches!(
        load_value(&dup_mc),
        Err(ReplayError::InvalidFixture { .. })
    ));

    let mut dangling_parent = base.clone();
    dangling_parent["modelCalls"][0]["parent"] = json!({"seq": 9, "attempt": 1});
    assert!(matches!(
        load_value(&dangling_parent),
        Err(ReplayError::InvalidFixture { .. })
    ));

    let mut cycle = base.clone();
    cycle["modelCalls"] = json!([
        {"seq": 0, "attempt": 1, "parent": {"seq": 1, "attempt": 1}, "model": {"provider": "p", "modelId": "m"}},
        {"seq": 1, "attempt": 1, "parent": {"seq": 0, "attempt": 1}, "model": {"provider": "p", "modelId": "m"}}
    ]);
    assert!(matches!(
        load_value(&cycle),
        Err(ReplayError::InvalidFixture { .. })
    ));

    // Bad exchangeId and non-monotonic exchangeIndex rejected.
    let mut bad_ex_id = base.clone();
    bad_ex_id["exchanges"][0]["exchangeId"] = json!("0.1.2");
    assert!(matches!(
        load_value(&bad_ex_id),
        Err(ReplayError::InvalidFixture { .. })
    ));

    // Timestamp ordering violations rejected.
    let mut bad_ts = base.clone();
    bad_ts["exchanges"][0]["timing"]["responseHeadOffsetUs"] = json!(2000);
    assert!(matches!(
        load_value(&bad_ts),
        Err(ReplayError::InvalidFixture { .. })
    ));

    // complete: true requires transportClosed: true and terminal on every exchange.
    let mut open_complete = base.clone();
    open_complete["transportClosed"] = json!(false);
    assert!(matches!(
        load_value(&open_complete),
        Err(ReplayError::InvalidFixture { .. })
    ));

    // complete: false MAY have unfinished exchange (no terminal / terminalOffsetUs).
    let mut unfinished = base.clone();
    unfinished["complete"] = json!(false);
    unfinished["exchanges"][0]
        .as_object_mut()
        .unwrap()
        .remove("terminal");
    unfinished["exchanges"][0]["timing"]
        .as_object_mut()
        .unwrap()
        .remove("terminalOffsetUs");
    let set = load_value(&unfinished).unwrap();
    let rep = set
        .get("c1")
        .unwrap()
        .replayability(baseline_exchange_policy);
    assert!(!rep.mock);
    assert!(rep.reasons.iter().any(|r| r == "unfinished:0.1.1"));

    // complete: true with OutcomeStatus::Incomplete is valid and mock-replayable.
    let mut incomplete_status = base.clone();
    incomplete_status["outcome"]["status"] = json!("incomplete");
    let set = load_value(&incomplete_status).unwrap();
    let rep = set
        .get("c1")
        .unwrap()
        .replayability(baseline_exchange_policy);
    assert!(rep.mock);

    // No-response terminated exchange MUST be terminal: error (not eof / abandoned).
    let mut no_resp_abandoned = base.clone();
    no_resp_abandoned["exchanges"][0]
        .as_object_mut()
        .unwrap()
        .remove("response");
    no_resp_abandoned["exchanges"][0]["timing"]
        .as_object_mut()
        .unwrap()
        .remove("responseHeadOffsetUs");
    no_resp_abandoned["exchanges"][0]["chunks"] = json!({"type": "not-applicable"});
    no_resp_abandoned["exchanges"][0]["terminal"] = json!({"type": "abandoned"});
    assert!(matches!(
        load_value(&no_resp_abandoned),
        Err(ReplayError::InvalidFixture { .. })
    ));
    no_resp_abandoned["exchanges"][0]["terminal"] = json!({"type": "error", "kind": "aborted"});
    assert!(load_value(&no_resp_abandoned).is_ok());

    // Invalid not-applicable placements rejected.
    let mut na_input = base.clone();
    na_input["input"] = json!({"type": "not-applicable"});
    assert!(matches!(
        load_value(&na_input),
        Err(ReplayError::InvalidFixture { .. })
    ));
    let mut na_chunks = base.clone();
    na_chunks["exchanges"][0]["chunks"] = json!({"type": "not-applicable"});
    assert!(matches!(
        load_value(&na_chunks),
        Err(ReplayError::InvalidFixture { .. })
    ));
    let mut na_error_detail = base.clone();
    na_error_detail["outcome"]["status"] = json!("error");
    na_error_detail["outcome"]["error"] = json!({"name": "AI_Error"});
    na_error_detail["outcome"]["errorDetail"] = json!({"type": "not-applicable"});
    assert!(matches!(
        load_value(&na_error_detail),
        Err(ReplayError::InvalidFixture { .. })
    ));

    // Line / total resource limits return ReplayResourceLimit.
    let limits = ReplayLimits {
        max_line_bytes: 32,
        max_total_bytes: 1024,
    };
    assert!(matches!(
        ReplaySet::load(&base.to_string(), limits),
        Err(ReplayError::ReplayResourceLimit { .. })
    ));
}

#[test]
fn replayability_recomputes_ignoring_file_values_and_distinguishes_exact_vs_sequential() {
    let mut rec = valid_schema3_recording("c-exact", "hello");
    // Add an unregistered header (value: None) and an auth header (value: None).
    rec.exchanges[0].request.headers.push(RecordedHeader {
        name: "x-trace".to_owned(),
        value: None,
    });
    // Spoof file replayability to claim everything is fine.
    rec.replayability = Replayability {
        mock: true,
        live: true,
        reasons: vec![],
    };

    let rep = rec.replayability(baseline_exchange_policy);
    assert!(
        rep.mock,
        "unregistered header only blocks Exact, not Sequential"
    );
    assert!(rep.live);
    assert!(
        rep.reasons
            .contains(&"exact:0.1.1:header:x-trace".to_owned())
    );
    assert!(!rep.reasons.iter().any(|r| r.contains("authorization")));

    // Forbidding input blocks live and adds operation:input:*, but leaves mock true.
    rec.input = Captured::Forbidden {
        reason: ForbiddenReason::SensitiveField,
    };
    let rep = rec.replayability(baseline_exchange_policy);
    assert!(rep.mock);
    assert!(!rep.live);
    assert!(
        rep.reasons
            .contains(&"operation:input:sensitive-field".to_owned())
    );
}

#[test]
fn replay_set_select_supports_score_and_prefix_with_deterministic_tie_break() {
    let r_b = valid_schema3_recording("b-call", "hello world");
    let r_a = valid_schema3_recording("a-call", "hello world");
    let r_short = valid_schema3_recording("c-short", "hello");
    let mut r_meta = valid_schema3_recording("d-meta", "hello world");
    r_meta.input = Captured::Forbidden {
        reason: ForbiddenReason::CapturePolicy,
    };
    let jsonl = [r_b, r_a, r_short, r_meta]
        .iter()
        .map(|r| serde_json::to_string(r).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    let set = ReplaySet::load(&jsonl, ReplayLimits::default()).unwrap();

    // Tie between a-call and b-call picks lexicographically smallest callId.
    let q_exact = vec![LanguageModelMessage::user_text("hello world")];
    assert_eq!(
        set.select(&q_exact, Similarity::Score).unwrap().call_id,
        "a-call"
    );

    // Prefix match: query extends recorded prompt.
    let q_extended = vec![
        LanguageModelMessage::user_text("hello"),
        LanguageModelMessage::user_text("follow-up"),
    ];
    assert_eq!(
        set.select(&q_extended, Similarity::Prefix).unwrap().call_id,
        "c-short"
    );

    // Unrelated query returns ReplayMiss.
    let q_other = vec![LanguageModelMessage::user_text("zzzzz")];
    assert!(matches!(
        set.select(&q_other, Similarity::Score),
        Err(ReplayError::ReplayMiss { .. })
    ));
}

struct ChunkedFetch {
    status: StatusCode,
    content_type: &'static str,
    chunks: Vec<Bytes>,
}

#[async_trait]
impl Fetch for ChunkedFetch {
    async fn fetch(&self, req: FetchRequest) -> Result<FetchResponse, FetchError> {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", HeaderValue::from_static(self.content_type));
        headers.insert("set-cookie", HeaderValue::from_static("sid=cookie-canary"));
        headers.insert("x-unregistered", HeaderValue::from_static("unreg-canary"));
        let items: Vec<Result<Bytes, FetchError>> = self.chunks.iter().cloned().map(Ok).collect();
        Ok(FetchResponse {
            status: self.status,
            headers,
            url: req.url,
            body: stream::iter(items).boxed(),
        })
    }
}

#[tokio::test]
async fn sse_chunk_boundary_canary_and_metadata_policy_never_leak_secrets() {
    // Split a sensitive JSON key across SSE chunk boundaries.
    let sse_chunks = vec![
        Bytes::from_static(b": keepalive comment\nevent: message\nid: 1\nretry: 1000\n\n"),
        Bytes::from_static(b"data: {\"delta\":\"hi\",\"api_"),
        Bytes::from_static(b"key\":\"sse-secret-canary\"}\n\ndata: [DONE]\n\n"),
    ];
    let recorder = Arc::new(RingRecorder::new());
    let obs: Arc<dyn FetchObserver> = Arc::new(RecorderFetchObserver::new(recorder.clone()));
    let fetch = observe_fetch(Arc::new(ChunkedFetch {
        status: StatusCode::OK,
        content_type: "text/event-stream",
        chunks: sse_chunks,
    }));

    let mut req = FetchRequest::new(
        Method::POST,
        "https://user:urlpass@api.example.test/v1/stream?alt=sse&key=url-secret-canary"
            .parse()
            .unwrap(),
    );
    req.headers.insert(
        "authorization",
        HeaderValue::from_static("Bearer auth-canary"),
    );
    req.headers
        .insert("content-type", HeaderValue::from_static("application/json"));
    req.body = Bytes::from_static(br#"{"prompt":"hi","client_secret":"req-secret-canary"}"#);

    let scope = DiagnosticScope::new("call-canary", vec![obs]);
    let resp = DiagnosticScope::scope(Some(scope), fetch.fetch(req))
        .await
        .unwrap();
    let mut body = resp.bytes_stream();
    while body.next().await.is_some() {}

    recorder.record_input(
        "call-canary",
        &CallOptions {
            prompt: vec![LanguageModelMessage::user_text("hi")],
            headers: Some(HashMap::from([(
                "X-Api-Key".into(),
                "input-secret-canary".into(),
            )])),
            ..Default::default()
        },
        "openai.chat",
        "gpt-4o",
    );
    recorder.record_outcome(
        "call-canary",
        &OutcomeRecord {
            status: OutcomeStatus::Success,
            finish_reason: Some("stop".into()),
            usage: None,
            error: None,
            error_detail: Captured::NotApplicable,
            decision_result: Captured::NotApplicable,
        },
    );
    recorder.record_transport_closed("call-canary");

    let recs = recorder.completed();
    assert_eq!(recs.len(), 1);
    let serialized = serde_json::to_string(&recs[0]).unwrap();
    for canary in [
        "urlpass",
        "url-secret-canary",
        "auth-canary",
        "req-secret-canary",
        "cookie-canary",
        "unreg-canary",
        "sse-secret-canary",
        "input-secret-canary",
    ] {
        assert!(
            !serialized.contains(canary),
            "leaked {canary}: {serialized}"
        );
    }
    assert!(
        recs[0].exchanges[0]
            .request
            .url
            .ends_with("/v1/stream?alt=sse")
    );
    assert_eq!(
        recs[0].input,
        Captured::Forbidden {
            reason: ForbiddenReason::SensitiveField
        }
    );
    assert_eq!(
        recs[0].exchanges[0].request.body,
        Captured::Forbidden {
            reason: ForbiddenReason::SensitiveField
        }
    );
    assert_eq!(
        recs[0].exchanges[0].chunks,
        Captured::Forbidden {
            reason: ForbiddenReason::SensitiveField
        }
    );
    // Strict reader accepts the emitted recording verbatim.
    ReplaySet::load(&serialized, ReplayLimits::default()).unwrap();

    // Metadata policy produces complete recording with capture-policy reasons
    // and preserves not-applicable on empty request body.
    let meta_recorder = Arc::new(RingRecorder::with_options(
        16,
        CapturePolicy::Metadata,
        baseline_exchange_policy,
    ));
    let meta_obs: Arc<dyn FetchObserver> =
        Arc::new(RecorderFetchObserver::new(meta_recorder.clone()));
    let fetch = observe_fetch(Arc::new(ChunkedFetch {
        status: StatusCode::OK,
        content_type: "application/json",
        chunks: vec![Bytes::from_static(br#"{"ok":true}"#)],
    }));
    let req = FetchRequest::new(
        Method::GET,
        "https://api.example.test/v1/models".parse().unwrap(),
    );
    let scope = DiagnosticScope::new("call-meta", vec![meta_obs]);
    let resp = DiagnosticScope::scope(Some(scope), fetch.fetch(req))
        .await
        .unwrap();
    let mut body = resp.bytes_stream();
    while body.next().await.is_some() {}
    meta_recorder.record_input(
        "call-meta",
        &CallOptions::new(vec![LanguageModelMessage::user_text("hi")]),
        "openai.chat",
        "gpt-4o",
    );
    meta_recorder.record_outcome(
        "call-meta",
        &OutcomeRecord {
            status: OutcomeStatus::Success,
            finish_reason: Some("stop".into()),
            usage: None,
            error: None,
            error_detail: Captured::NotApplicable,
            decision_result: Captured::NotApplicable,
        },
    );
    meta_recorder.record_transport_closed("call-meta");
    let meta_recs = meta_recorder.completed();
    assert_eq!(meta_recs.len(), 1);
    assert!(meta_recs[0].complete);
    assert_eq!(meta_recs[0].capture_policy, CapturePolicy::Metadata);
    assert_eq!(
        meta_recs[0].input,
        Captured::Forbidden {
            reason: ForbiddenReason::CapturePolicy
        }
    );
    assert_eq!(
        meta_recs[0].exchanges[0].request.body,
        Captured::NotApplicable
    );
    assert_eq!(
        meta_recs[0].exchanges[0].chunks,
        Captured::Forbidden {
            reason: ForbiddenReason::CapturePolicy
        }
    );
    ReplaySet::load(
        &serde_json::to_string(&meta_recs[0]).unwrap(),
        ReplayLimits::default(),
    )
    .unwrap();
}

struct PendingFetch;

#[async_trait]
impl Fetch for PendingFetch {
    async fn fetch(&self, _req: FetchRequest) -> Result<FetchResponse, FetchError> {
        futures::future::pending().await
    }
}

#[tokio::test]
async fn pre_response_dropped_exchange_normalizes_to_aborted_error_and_loads_cleanly() {
    let recorder = Arc::new(RingRecorder::new());
    let obs: Arc<dyn FetchObserver> = Arc::new(RecorderFetchObserver::new(recorder.clone()));
    let fetch = observe_fetch(Arc::new(PendingFetch));
    let req = FetchRequest::new(
        Method::POST,
        "https://api.example.test/v1/slow".parse().unwrap(),
    );
    let scope = DiagnosticScope::new("call-drop", vec![obs]);
    let _ = tokio::time::timeout(
        Duration::from_millis(15),
        DiagnosticScope::scope(Some(scope), fetch.fetch(req)),
    )
    .await;

    recorder.record_input(
        "call-drop",
        &CallOptions::new(vec![LanguageModelMessage::user_text("hi")]),
        "openai.chat",
        "gpt-4o",
    );
    recorder.record_outcome(
        "call-drop",
        &OutcomeRecord {
            status: OutcomeStatus::Error,
            finish_reason: None,
            usage: None,
            error: Some(RecordedOutcomeError {
                name: "TimeoutError".into(),
            }),
            error_detail: Captured::Forbidden {
                reason: ForbiddenReason::UnverifiedText,
            },
            decision_result: Captured::NotApplicable,
        },
    );
    recorder.record_transport_closed("call-drop");

    let recs = recorder.completed();
    assert_eq!(recs.len(), 1);
    let ex = &recs[0].exchanges[0];
    assert!(ex.response.is_none());
    assert_eq!(ex.chunks, Captured::NotApplicable);
    assert_eq!(
        ex.terminal,
        Some(ExchangeTerminal::Error {
            kind: TransportErrorKind::Aborted
        })
    );
    ReplaySet::load(
        &serde_json::to_string(&recs[0]).unwrap(),
        ReplayLimits::default(),
    )
    .unwrap();
}

#[test]
fn oversized_recording_line_downgrades_to_size_limit_and_remains_readable() {
    let dir = std::env::temp_dir().join(format!("aimux-schema3-size-limit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let recorder = JsonlRecorder::try_new(&dir).unwrap();

    // Prompt larger than RECORDING_LINE_LIMIT (8 MiB) triggers line-limit fallback.
    let huge = "a".repeat(RECORDING_LINE_LIMIT + 1024);
    recorder.record_input(
        "call-huge",
        &CallOptions::new(vec![LanguageModelMessage::user_text(huge)]),
        "openai.chat",
        "gpt-4o",
    );
    recorder.record_outcome(
        "call-huge",
        &OutcomeRecord {
            status: OutcomeStatus::Success,
            finish_reason: Some("stop".into()),
            usage: None,
            error: None,
            error_detail: Captured::NotApplicable,
            decision_result: Captured::NotApplicable,
        },
    );
    recorder.record_transport_closed("call-huge");
    recorder.try_flush().unwrap();

    let jsonl = std::fs::read_to_string(recorder.path()).unwrap();
    assert!(jsonl.len() <= RECORDING_LINE_LIMIT);
    let set = ReplaySet::load(&jsonl, ReplayLimits::default()).unwrap();
    let rec = set.get("call-huge").unwrap();
    assert_eq!(
        rec.input,
        Captured::Missing {
            reason: MissingReason::SizeLimit
        }
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn body_over_6mib_marks_truncated_and_missing_size_limit() {
    let big_payload = format!("{{\"data\":\"{}\"}}", "x".repeat(RECORDING_BODY_BUDGET));
    let recorder = Arc::new(RingRecorder::new());
    let obs: Arc<dyn FetchObserver> = Arc::new(RecorderFetchObserver::new(recorder.clone()));
    let fetch = observe_fetch(Arc::new(ChunkedFetch {
        status: StatusCode::OK,
        content_type: "application/json",
        chunks: vec![Bytes::from(big_payload)],
    }));
    let req = FetchRequest::new(
        Method::GET,
        "https://api.example.test/v1/big".parse().unwrap(),
    );
    let scope = DiagnosticScope::new("call-trunc", vec![obs]);
    let resp = DiagnosticScope::scope(Some(scope), fetch.fetch(req))
        .await
        .unwrap();
    let mut body = resp.bytes_stream();
    while body.next().await.is_some() {}

    recorder.record_input(
        "call-trunc",
        &CallOptions::new(vec![LanguageModelMessage::user_text("hi")]),
        "openai.chat",
        "gpt-4o",
    );
    recorder.record_outcome(
        "call-trunc",
        &OutcomeRecord {
            status: OutcomeStatus::Success,
            finish_reason: Some("stop".into()),
            usage: None,
            error: None,
            error_detail: Captured::NotApplicable,
            decision_result: Captured::NotApplicable,
        },
    );
    recorder.record_transport_closed("call-trunc");

    let recs = recorder.completed();
    assert_eq!(recs.len(), 1);
    assert!(recs[0].exchanges[0].truncated.is_some());
    assert_eq!(
        recs[0].exchanges[0].chunks,
        Captured::Missing {
            reason: MissingReason::SizeLimit
        }
    );
    let rep = recs[0].replayability(baseline_exchange_policy);
    assert!(!rep.mock);
    assert!(rep.reasons.contains(&"truncated:0.1.1".to_owned()));
}

struct FailingApiModel {
    verified: bool,
}

#[async_trait]
impl LanguageModel for FailingApiModel {
    fn provider(&self) -> &str {
        "openai.chat"
    }
    fn model_id(&self) -> &str {
        "gpt-4o"
    }
    async fn do_generate(&self, _options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        let fetch = observe_fetch(Arc::new(ChunkedFetch {
            status: StatusCode::BAD_REQUEST,
            content_type: "application/json",
            chunks: vec![Bytes::from_static(
                br#"{"error":{"message":"invalid model"}}"#,
            )],
        }));
        let mut req = FetchRequest::new(
            Method::POST,
            "https://api.openai.com/v1/chat/completions"
                .parse()
                .unwrap(),
        );
        req.headers
            .insert("content-type", HeaderValue::from_static("application/json"));
        req.body = Bytes::from_static(br#"{"model":"gpt-4o"}"#);
        let resp = fetch.fetch(req).await.unwrap();
        let mut body = resp.bytes_stream();
        while body.next().await.is_some() {}

        if self.verified {
            let mut api = ApiCallError::new(
                "invalid model",
                "https://api.openai.com/v1/chat/completions",
                json!({"model": "gpt-4o"}),
            )
            .with_origin(ApiCallErrorOrigin::HttpResponse);
            api.status_code = Some(400);
            api.response_body = Some(r#"{"error":{"message":"invalid model"}}"#.into());
            api.response_headers = Some(HashMap::from([
                ("content-type".into(), "application/json".into()),
                ("x-unregistered".into(), "must-be-filtered".into()),
            ]));
            Err(AiMuxError::ApiCall(Box::new(api)))
        } else {
            Err(AiMuxError::other("arbitrary host secret text"))
        }
    }
    async fn do_stream(&self, _options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        Err(AiMuxError::UnsupportedFunctionality("not used".into()))
    }
}

#[tokio::test]
async fn error_detail_follows_provenance_and_filters_unregistered_headers() {
    let recorder = Arc::new(RingRecorder::new());
    let devtools = Devtools::builder().recorder(recorder.clone()).build();

    let _ = devtools
        .scope(generate_text(
            &FailingApiModel { verified: true },
            "hi",
            GenerateTextOptions {
                max_retries: Some(0),
                ..Default::default()
            },
        ))
        .await;
    let _ = devtools
        .scope(generate_text(
            &FailingApiModel { verified: false },
            "hi",
            GenerateTextOptions {
                max_retries: Some(0),
                ..Default::default()
            },
        ))
        .await;

    let recs = recorder.completed();
    assert_eq!(recs.len(), 2);
    assert_eq!(
        recs[0].outcome.error.as_ref().map(|e| e.name.as_str()),
        Some("AI_APICallError")
    );
    match &recs[0].outcome.error_detail {
        Captured::Captured {
            value: ErrorDetail { message, value },
        } => {
            assert_eq!(message, "invalid model");
            let headers = value["responseHeaders"].as_object().unwrap();
            assert_eq!(
                headers.get("content-type").and_then(Value::as_str),
                Some("application/json")
            );
            assert!(!headers.contains_key("x-unregistered"));
        }
        other => panic!("expected captured verified errorDetail, got {other:?}"),
    }

    assert_eq!(
        recs[1].outcome.error.as_ref().map(|e| e.name.as_str()),
        Some("AI_Error")
    );
    assert_eq!(
        recs[1].outcome.error_detail,
        Captured::Forbidden {
            reason: ForbiddenReason::UnverifiedText
        }
    );
    assert!(
        !serde_json::to_string(&recs[1])
            .unwrap()
            .contains("arbitrary host secret text")
    );
}

#[tokio::test]
async fn composite_router_records_model_calls_tree_and_target_ref() {
    struct LeafModel(&'static str);
    #[async_trait]
    impl LanguageModel for LeafModel {
        fn provider(&self) -> &str {
            self.0
        }
        fn model_id(&self) -> &str {
            "m1"
        }
        async fn do_generate(&self, _options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
            let fetch = observe_fetch(Arc::new(ChunkedFetch {
                status: StatusCode::OK,
                content_type: "application/json",
                chunks: vec![Bytes::from_static(br#"{"ok":true}"#)],
            }));
            let req = FetchRequest::new(
                Method::POST,
                "https://api.example.test/v1/chat".parse().unwrap(),
            );
            let resp = fetch.fetch(req).await.unwrap();
            let mut body = resp.bytes_stream();
            while body.next().await.is_some() {}
            Ok(GenerateResult {
                content: vec![GenerateContent::Text {
                    text: "ok".into(),
                    provider_metadata: None,
                }],
                finish_reason: FinishReason {
                    unified: FinishReasonUnified::Stop,
                    raw: None,
                },
                usage: Usage::default(),
                provider_metadata: None,
                request: None,
                response: None,
                warnings: Vec::new(),
                structured_output_text: None,
            })
        }
        async fn do_stream(&self, _options: &CallOptions) -> Result<StreamResult, AiMuxError> {
            Err(AiMuxError::UnsupportedFunctionality("not used".into()))
        }
    }

    let router = aimux_core::composite::router::RouterModel::new(
        vec![Arc::new(LeafModel("openai.chat")) as Arc<dyn LanguageModel>],
        Box::new(aimux_core::composite::router::RuleRouter),
        aimux_core::composite::router::FallbackPolicy::OnError,
        aimux_core::composite::router::RouterConfig::default(),
    );
    let recorder = Arc::new(RingRecorder::new());
    let devtools = Devtools::builder().recorder(recorder.clone()).build();
    devtools
        .scope(generate_text(&router, "hi", GenerateTextOptions::default()))
        .await
        .unwrap();

    let recs = recorder.completed();
    assert_eq!(recs.len(), 1);
    assert!(
        recs[0]
            .model_calls
            .iter()
            .any(|mc| mc.seq == 0 && mc.attempt == 1)
    );
    let child = recs[0]
        .model_calls
        .iter()
        .find(|mc| mc.seq > 0)
        .expect("child modelCall must be recorded");
    assert_eq!(child.parent, Some(ModelCallRef { seq: 0, attempt: 1 }));
    assert!(
        child
            .step_label
            .as_deref()
            .is_some_and(|s| s.starts_with("router[0]:"))
    );
    assert_eq!(recs[0].exchanges.len(), 1);
    assert_eq!(
        recs[0].exchanges[0].model_call,
        ModelCallRef {
            seq: child.seq,
            attempt: child.attempt
        }
    );
    ReplaySet::load(
        &serde_json::to_string(&recs[0]).unwrap(),
        ReplayLimits::default(),
    )
    .unwrap();
}

#[tokio::test]
async fn terminal_classification_implements_rfc_0051_matrix() {
    use aimux_provider_utils::{
        ExchangeMeta, ExchangePhase, FetchExchangeTerminal, ModelCallAttempt, ObservedRequest,
        ObservedResponseHead,
    };

    let make_meta = |call_id: &str| ExchangeMeta {
        call_id: Arc::from(call_id),
        parent_call_id: None,
        operation: None,
        phase: ExchangePhase::Model,
        model_call: ModelCallAttempt { seq: 0, attempt: 1 },
        parent: None,
        step_label: None,
        model: None,
        exchange_index: 1,
    };

    // 1. Reader accepts completed{by: eof|protocol-marker|redirect} and rejects completed without response.
    for by in ["eof", "protocol-marker", "redirect"] {
        let mut v = serde_json::to_value(valid_schema3_recording("c-term", "hi")).unwrap();
        v["exchanges"][0]["terminal"] = serde_json::json!({ "type": "completed", "by": by });
        let loaded = load_value(&v).unwrap_or_else(|e| panic!("by={by} should load: {e}"));
        assert_eq!(loaded.recordings().len(), 1);
    }
    let mut bad = serde_json::to_value(valid_schema3_recording("c-bad", "hi")).unwrap();
    bad["exchanges"][0]
        .as_object_mut()
        .unwrap()
        .remove("response");
    bad["exchanges"][0]["chunks"] = serde_json::json!({ "type": "not-applicable" });
    bad["exchanges"][0]["terminal"] = serde_json::json!({ "type": "completed", "by": "eof" });
    bad["exchanges"][0]["timing"] = serde_json::json!({ "terminalOffsetUs": 1500 });
    assert!(matches!(
        load_value(&bad),
        Err(ReplayError::InvalidFixture { .. })
    ));

    // 2. Protocol-marker completion works across providers and under CapturePolicy::Metadata.
    let marker_streams = [
        ("done", "data: {\"delta\":\"hi\"}\n\ndata: [DONE]\n\n"),
        ("anthropic", "data: {\"type\":\"message_stop\"}\n\n"),
        ("responses", "data: {\"type\":\"response.completed\"}\n\n"),
        ("cohere", "data: {\"type\":\"message-end\"}\n\n"),
        (
            "gemini",
            "data: {\"candidates\":[{\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":1}}\n\n",
        ),
    ];
    for (label, body) in marker_streams {
        let recorder = Arc::new(RingRecorder::with_options(
            16,
            CapturePolicy::Metadata,
            baseline_exchange_policy,
        ));
        let obs = RecorderFetchObserver::new(recorder.clone());
        let call_id = format!("call-{label}");
        let meta = make_meta(&call_id);
        let url = url::Url::parse("https://api.example.test/v1/stream").unwrap();
        let req_headers = HeaderMap::new();
        let req_body = Bytes::from_static(b"{}");
        obs.on_request_started(
            &meta,
            ObservedRequest {
                method: &Method::POST,
                url: &url,
                headers: &req_headers,
                body: &req_body,
            },
        );
        let mut resp_headers = HeaderMap::new();
        resp_headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        obs.on_response_head(
            &meta,
            ObservedResponseHead {
                status: StatusCode::OK,
                headers: &resp_headers,
                url: &url,
                head_offset: Duration::from_millis(5),
            },
        );
        obs.on_response_chunk(&meta, Duration::from_millis(10), &Bytes::from(body));
        obs.on_exchange_finished(
            &meta,
            Duration::from_millis(15),
            &FetchExchangeTerminal::Abandoned,
        );
        recorder.record_input(
            &call_id,
            &CallOptions::new(vec![LanguageModelMessage::user_text("hi")]),
            "openai.chat",
            "gpt-4o",
        );
        recorder.record_outcome(
            &call_id,
            &OutcomeRecord {
                status: OutcomeStatus::Success,
                finish_reason: Some("stop".into()),
                ..Default::default()
            },
        );
        let rec = recorder.get(&call_id).expect("marker recording completed");
        assert_eq!(
            rec.exchanges[0].terminal,
            Some(ExchangeTerminal::Completed {
                by: CompletionReason::ProtocolMarker,
            }),
            "label={label}"
        );
    }

    // 3. Synthetic pre-response Eof normalizes to Error { kind: Other } (RFC-0051 §7.1 note).
    let recorder = Arc::new(RingRecorder::new());
    let obs = RecorderFetchObserver::new(recorder.clone());
    let meta = make_meta("call-pre-eof");
    let url = url::Url::parse("https://api.example.test/v1/chat").unwrap();
    let headers = HeaderMap::new();
    let empty_body = Bytes::new();
    obs.on_request_started(
        &meta,
        ObservedRequest {
            method: &Method::POST,
            url: &url,
            headers: &headers,
            body: &empty_body,
        },
    );
    obs.on_exchange_finished(&meta, Duration::from_millis(5), &FetchExchangeTerminal::Eof);
    recorder.record_input(
        "call-pre-eof",
        &CallOptions::new(vec![LanguageModelMessage::user_text("hi")]),
        "openai.chat",
        "gpt-4o",
    );
    recorder.record_outcome(
        "call-pre-eof",
        &OutcomeRecord {
            status: OutcomeStatus::Error,
            error: Some(RecordedOutcomeError {
                name: "AI_Error".into(),
            }),
            error_detail: Captured::Forbidden {
                reason: ForbiddenReason::UnverifiedText,
            },
            ..Default::default()
        },
    );
    let rec = recorder
        .get("call-pre-eof")
        .expect("pre-response eof recorded");
    assert_eq!(
        rec.exchanges[0].terminal,
        Some(ExchangeTerminal::Error {
            kind: TransportErrorKind::Other,
        })
    );
    ReplaySet::load(
        &serde_json::to_string(&rec).unwrap(),
        ReplayLimits::default(),
    )
    .unwrap();
}
