//! Test-first behavioral contract tests for Schema 3 transport replay
//! (`ReplaySession`, `ReplayFetch`, Exact/Sequential matchers, RFC 8259 exact
//! decimal JSON comparison, multipart comparison, and response terminals).

use aimux_devtools::recording::{
    CapturePolicy, Captured, CompletionReason, Exchange, ExchangeBoundary, ExchangeRequest,
    ExchangeResponse, ExchangeTerminal, ExchangeTiming, ForbiddenReason, InputRecord,
    ModelCallRecord, ModelCallRef, OutcomeRecord, OutcomeStatus, RECORDING_SCHEMA,
    RecordedExchangePhase, RecordedHeader, RecordedModel, Recording, RecordingOperation,
    RecordingTarget, Replayability, ResponseChunk, TransportErrorKind, TruncationInfo,
};
use aimux_devtools::replay::{
    EXACT_NORMALIZER_VERSION, ExchangeMatcher, ReplayError, ReplaySession, input_has_url_media,
    replay_decision_with_model_with_input,
};
use aimux_provider::decision_model::{
    DecisionAnswer, DecisionCallOptions, DecisionModel, DecisionQuestionType, DecisionResult,
};
use aimux_provider::language_model_message::{FilePart, LanguageModelMessage, UserPart};
use aimux_provider::shared::FileData;
use aimux_provider::{AbortSignal, AiMuxError};
use aimux_provider_utils::{
    BASELINE_EXCHANGE_POLICY, ExchangePolicy, FetchError, FetchRequest, baseline_exchange_policy,
};
use base64::Engine;
use bytes::Bytes;
use futures::StreamExt;
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, Method, StatusCode};
use serde_json::json;
use url::Url;

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn header(name: &str, value: Option<&str>) -> RecordedHeader {
    RecordedHeader {
        name: name.to_owned(),
        value: value.map(str::to_owned),
    }
}

fn test_policy(model_provider: &str) -> ExchangePolicy {
    match model_provider {
        "anthropic.messages" => ExchangePolicy {
            version: 1,
            authentication_headers: &["x-api-key"],
            semantic_headers: &["anthropic-version", "anthropic-beta"],
            nonsemantic_headers: &[],
            authentication_query: &[],
        },
        "google.generative-ai" => ExchangePolicy {
            version: 1,
            authentication_headers: &["x-goog-api-key"],
            semantic_headers: &[],
            nonsemantic_headers: &[],
            authentication_query: &["key"],
        },
        _ => BASELINE_EXCHANGE_POLICY,
    }
}

fn ex_req(
    method: &str,
    url: &str,
    headers: Vec<RecordedHeader>,
    body: Captured<String>,
) -> ExchangeRequest {
    ExchangeRequest {
        method: method.to_owned(),
        url: url.to_owned(),
        headers,
        body,
    }
}

fn exchange(
    (seq, attempt, index): (u64, u32, u32),
    phase: RecordedExchangePhase,
    request: ExchangeRequest,
    (response, chunks, terminal): (
        Option<ExchangeResponse>,
        Captured<Vec<ResponseChunk>>,
        Option<ExchangeTerminal>,
    ),
) -> Exchange {
    let has_response = response.is_some();
    Exchange {
        exchange_id: format!("{seq}.{attempt}.{index}"),
        phase,
        model_call: ModelCallRef { seq, attempt },
        exchange_index: index,
        boundary: ExchangeBoundary::TransportLeaf,
        request,
        response,
        chunks,
        timing: ExchangeTiming {
            response_head_offset_us: has_response.then_some(100),
            terminal_offset_us: terminal.map(|_| 200),
        },
        terminal,
        truncated: None,
    }
}

fn recording_with(
    provider: &str,
    model_calls: Vec<ModelCallRecord>,
    exchanges: Vec<Exchange>,
) -> Recording {
    let mut rec = Recording {
        schema: RECORDING_SCHEMA,
        call_id: "call-contract".to_owned(),
        recorded_at: "2026-12-14T00:00:00.000Z".to_owned(),
        operation: RecordingOperation::LanguageModel,
        target: RecordingTarget {
            model_ref: None,
            model: RecordedModel {
                provider: provider.to_owned(),
                model_id: "test-model".to_owned(),
            },
        },
        session_id: None,
        session_step: None,
        capture_policy: CapturePolicy::Payload,
        input: Captured::Captured {
            value: InputRecord {
                prompt: vec![LanguageModelMessage::user_text("hi")],
                options: json!({}),
            },
        },
        model_calls,
        exchanges,
        outcome: OutcomeRecord {
            status: OutcomeStatus::Success,
            ..Default::default()
        },
        complete: true,
        transport_closed: true,
        replayability: Replayability::default(),
    };
    rec.replayability = rec.replayability(test_policy);
    rec
}

fn single_call(provider: &str) -> Vec<ModelCallRecord> {
    vec![ModelCallRecord {
        seq: 0,
        attempt: 1,
        parent: None,
        step_label: None,
        model: RecordedModel {
            provider: provider.to_owned(),
            model_id: "test-model".to_owned(),
        },
    }]
}

fn ok_json_response(body: &[u8]) -> (Option<ExchangeResponse>, Captured<Vec<ResponseChunk>>) {
    (
        Some(ExchangeResponse {
            status: 200,
            headers: vec![
                header("content-type", Some("application/json")),
                header("set-cookie", None),
                header("x-request-id", None),
            ],
        }),
        Captured::Captured {
            value: vec![ResponseChunk {
                offset_us: 150,
                data: b64(body),
            }],
        },
    )
}

fn req(method: Method, url: &str, headers: &[(&str, &str)], body: &[u8]) -> FetchRequest {
    let mut map = HeaderMap::new();
    for (k, v) in headers {
        map.append(
            HeaderName::from_bytes(k.as_bytes()).unwrap(),
            HeaderValue::from_str(v).unwrap(),
        );
    }
    FetchRequest {
        method,
        url: Url::parse(url).unwrap(),
        headers: map,
        body: Bytes::copy_from_slice(body),
        signal: None,
        timeout: None,
        credentials: Default::default(),
    }
}

#[tokio::test]
async fn exact_json_compares_exact_decimals_without_f64_rounding_and_ignores_key_order() {
    let recorded_body =
        br#"{"b":1.0,"a":-0.0,"big":9007199254740993,"small":0.1,"arr":[1,2],"opt":null}"#;
    let (resp, chunks) = ok_json_response(br#"{"ok":true}"#);
    let rec = recording_with(
        "openai.chat",
        single_call("openai.chat"),
        vec![exchange(
            (0, 1, 1),
            RecordedExchangePhase::Model,
            ex_req(
                "POST",
                "https://api.openai.com/v1/chat/completions",
                vec![
                    header("authorization", None),
                    header("content-type", Some("application/json")),
                    header("user-agent", Some("recorded-ua")),
                ],
                Captured::Captured {
                    value: b64(recorded_body),
                },
            ),
            (
                resp,
                chunks,
                Some(ExchangeTerminal::Completed {
                    by: CompletionReason::Eof,
                }),
            ),
        )],
    );

    // Equivalent JSON: reordered keys, 100e-2 == 1.0, 0 == -0.0, exact big int, exact 0.1.
    let session = ReplaySession::new(rec.clone(), ExchangeMatcher::Exact, test_policy).unwrap();
    let fetch = session.fetch();
    let equivalent =
        br#"{"opt":null,"arr":[1e0,2.0],"small":1e-1,"big":9007199254740993,"a":0,"b":100e-2}"#;
    let reply = fetch
        .fetch(req(
            Method::POST,
            "http://different-host.invalid:9999/v1/chat/completions",
            &[
                ("authorization", "Bearer aimux-replay-offline"),
                ("content-type", "application/json"),
                ("user-agent", "replay-ua"),
            ],
            equivalent,
        ))
        .await
        .expect("exact decimal and key-order equivalent JSON must match");
    assert_eq!(reply.status, StatusCode::OK);
    assert!(reply.headers.get("set-cookie").is_none());
    assert!(reply.headers.get("x-request-id").is_none());
    assert_eq!(
        reply.headers.get("content-type").unwrap().to_str().unwrap(),
        "application/json"
    );
    let collected: Vec<u8> = reply
        .bytes_stream()
        .map(|c| c.unwrap())
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(collected, br#"{"ok":true}"#);
    let summary = session.verify_consumed().unwrap();
    assert_eq!(summary.consumed, 1);
    assert_eq!(summary.total, 1);
    assert_eq!(summary.matcher, ExchangeMatcher::Exact);
    assert_eq!(
        summary.normalizer,
        format!("exact-{EXACT_NORMALIZER_VERSION};openai.chat@1")
    );

    // Precision/structure differences MUST miss: 9007199254740992 != 9007199254740993,
    // 0.10000000000000000555 != 0.1, [2,1] != [1,2], absent "opt" != "opt":null.
    for (label, diff_body) in [
        (
            "big-int-diff",
            br#"{"b":1,"a":0,"big":9007199254740992,"small":0.1,"arr":[1,2],"opt":null}"#.as_slice(),
        ),
        (
            "decimal-diff",
            br#"{"b":1,"a":0,"big":9007199254740993,"small":0.10000000000000000555,"arr":[1,2],"opt":null}"#,
        ),
        (
            "array-order",
            br#"{"b":1,"a":0,"big":9007199254740993,"small":0.1,"arr":[2,1],"opt":null}"#,
        ),
        (
            "null-vs-absent",
            br#"{"b":1,"a":0,"big":9007199254740993,"small":0.1,"arr":[1,2]}"#,
        ),
    ] {
        let s = ReplaySession::new(rec.clone(), ExchangeMatcher::Exact, test_policy).unwrap();
        let err = s
            .fetch()
            .fetch(req(
                Method::POST,
                "https://api.openai.com/v1/chat/completions",
                &[("content-type", "application/json")],
                diff_body,
            ))
            .await
            .expect_err(label);
        assert!(matches!(err, FetchError::Other(_)), "{label}: {err:?}");
        assert!(!err.is_retryable(), "{label} engine error must not retry");
        let Some(ReplayError::ReplayMiss { summary }) = s.first_error() else {
            panic!("{label}: expected ReplayMiss in session");
        };
        assert!(summary.contains("POST"), "{label}: {summary}");
        assert!(summary.contains("/v1/chat/completions"), "{label}: {summary}");
        assert!(summary.contains("body"), "{label}: {summary}");
        assert!(
            !summary.contains("9007199254740992"),
            "{label}: miss summary must not echo body values"
        );
    }
}

#[tokio::test]
async fn exact_multipart_ignores_boundary_compares_json_and_binary_parts() {
    let rec_body = concat!(
        "--rec-bound\r\n",
        "Content-Disposition: form-data; name=\"meta\"\r\n",
        "Content-Type: application/json\r\n\r\n",
        "{\"b\":2,\"a\":1.0}\r\n",
        "--rec-bound\r\n",
        "Content-Disposition: form-data; name=\"file\"; filename=\"a.bin\"\r\n",
        "Content-Type: application/octet-stream\r\n\r\n",
        "RAWBYTES\r\n",
        "--rec-bound--\r\n"
    )
    .as_bytes();
    let (resp, chunks) = ok_json_response(br#"{"id":"file-1"}"#);
    let rec = recording_with(
        "openai.chat",
        single_call("openai.chat"),
        vec![exchange(
            (0, 1, 1),
            RecordedExchangePhase::Model,
            ex_req(
                "POST",
                "https://api.openai.com/v1/files",
                vec![header(
                    "content-type",
                    Some("multipart/form-data; boundary=rec-bound"),
                )],
                Captured::Captured {
                    value: b64(rec_body),
                },
            ),
            (
                resp,
                chunks,
                Some(ExchangeTerminal::Completed {
                    by: CompletionReason::Eof,
                }),
            ),
        )],
    );

    let replay_body = concat!(
        "--new-random-boundary\r\n",
        "Content-Disposition: form-data; name=\"meta\"\r\n",
        "Content-Type: application/json\r\n\r\n",
        "{\"a\":1,\"b\":2.0}\r\n",
        "--new-random-boundary\r\n",
        "Content-Disposition: form-data; name=\"file\"; filename=\"a.bin\"\r\n",
        "Content-Type: application/octet-stream\r\n\r\n",
        "RAWBYTES\r\n",
        "--new-random-boundary--\r\n"
    )
    .as_bytes();
    let session = ReplaySession::new(rec.clone(), ExchangeMatcher::Exact, test_policy).unwrap();
    session
        .fetch()
        .fetch(req(
            Method::POST,
            "https://api.openai.com/v1/files",
            &[(
                "content-type",
                "multipart/form-data; boundary=new-random-boundary",
            )],
            replay_body,
        ))
        .await
        .expect("boundary-agnostic multipart must match");
    session.verify_consumed().unwrap();

    let wrong_filename = concat!(
        "--new-random-boundary\r\n",
        "Content-Disposition: form-data; name=\"meta\"\r\n",
        "Content-Type: application/json\r\n\r\n",
        "{\"a\":1,\"b\":2}\r\n",
        "--new-random-boundary\r\n",
        "Content-Disposition: form-data; name=\"file\"; filename=\"b.bin\"\r\n",
        "Content-Type: application/octet-stream\r\n\r\n",
        "RAWBYTES\r\n",
        "--new-random-boundary--\r\n"
    )
    .as_bytes();
    let s2 = ReplaySession::new(rec, ExchangeMatcher::Exact, test_policy).unwrap();
    assert!(
        s2.fetch()
            .fetch(req(
                Method::POST,
                "https://api.openai.com/v1/files",
                &[(
                    "content-type",
                    "multipart/form-data; boundary=new-random-boundary",
                )],
                wrong_filename,
            ))
            .await
            .is_err()
    );
    assert!(matches!(
        s2.first_error(),
        Some(ReplayError::ReplayMiss { .. })
    ));
}

#[tokio::test]
async fn exact_strips_auth_query_checks_semantic_headers_and_never_leaks_values() {
    let (resp, chunks) = ok_json_response(br#"{"ok":1}"#);
    let rec = recording_with(
        "google.generative-ai",
        single_call("google.generative-ai"),
        vec![exchange(
            (0, 1, 1),
            RecordedExchangePhase::Model,
            ex_req(
                "POST",
                "https://generativelanguage.googleapis.com/v1beta/models/gemini:generateContent?alt=sse",
                vec![
                    header("x-goog-api-key", None),
                    header("content-type", Some("application/json")),
                ],
                Captured::Captured { value: b64(b"{}") },
            ),
            (
                resp,
                chunks,
                Some(ExchangeTerminal::Completed {
                    by: CompletionReason::Eof,
                }),
            ),
        )],
    );
    let session = ReplaySession::new(rec.clone(), ExchangeMatcher::Exact, test_policy).unwrap();
    session
        .fetch()
        .fetch(req(
            Method::POST,
            "https://example.invalid/v1beta/models/gemini:generateContent?key=secret-placeholder&alt=sse",
            &[
                ("x-goog-api-key", "secret-key-val"),
                ("content-type", "application/json"),
            ],
            b"{}",
        ))
        .await
        .expect("auth query param `key` and `x-goog-api-key` must be ignored");
    session.verify_consumed().unwrap();

    // Extra unregistered header must miss without leaking header value.
    let s2 = ReplaySession::new(rec, ExchangeMatcher::Exact, test_policy).unwrap();
    let _ = s2
        .fetch()
        .fetch(req(
            Method::POST,
            "https://example.invalid/v1beta/models/gemini:generateContent?alt=sse",
            &[
                ("content-type", "application/json"),
                ("x-custom-flag", "super-secret-value"),
            ],
            b"{}",
        ))
        .await
        .unwrap_err();
    let Some(ReplayError::ReplayMiss { summary }) = s2.first_error() else {
        panic!("expected ReplayMiss");
    };
    assert!(summary.contains("x-custom-flag"), "{summary}");
    assert!(!summary.contains("super-secret-value"), "{summary}");
}

#[tokio::test]
async fn causal_ordering_handles_retries_parallel_seqs_and_non_blocking_auxiliary() {
    let calls = vec![
        ModelCallRecord {
            seq: 0,
            attempt: 1,
            parent: None,
            step_label: None,
            model: RecordedModel {
                provider: "openai.chat".into(),
                model_id: "m1".into(),
            },
        },
        ModelCallRecord {
            seq: 0,
            attempt: 2,
            parent: None,
            step_label: None,
            model: RecordedModel {
                provider: "openai.chat".into(),
                model_id: "m1".into(),
            },
        },
        ModelCallRecord {
            seq: 1,
            attempt: 1,
            parent: None,
            step_label: None,
            model: RecordedModel {
                provider: "openai.chat".into(),
                model_id: "m2".into(),
            },
        },
    ];
    let (r1, c1) = ok_json_response(br#"{"err":"retry"}"#);
    let (r2, c2) = ok_json_response(br#"{"from":"seq0-attempt2"}"#);
    let (r3, c3) = ok_json_response(br#"{"from":"seq1-attempt1"}"#);
    let (raux, caux) = ok_json_response(br#"{"token":"x"}"#);
    let rec = recording_with(
        "openai.chat",
        calls,
        vec![
            exchange(
                (0, 1, 1),
                RecordedExchangePhase::Auxiliary,
                ex_req(
                    "GET",
                    "https://api.openai.com/v1/aux",
                    vec![],
                    Captured::NotApplicable,
                ),
                (
                    raux,
                    caux,
                    Some(ExchangeTerminal::Completed {
                        by: CompletionReason::Eof,
                    }),
                ),
            ),
            exchange(
                (0, 1, 2),
                RecordedExchangePhase::Model,
                ex_req(
                    "POST",
                    "https://api.openai.com/v1/chat/completions",
                    vec![header("content-type", Some("application/json"))],
                    Captured::Captured {
                        value: b64(br#"{"seq":0}"#),
                    },
                ),
                (
                    Some(ExchangeResponse {
                        status: 503,
                        headers: r1.unwrap().headers,
                    }),
                    c1,
                    Some(ExchangeTerminal::Completed {
                        by: CompletionReason::Eof,
                    }),
                ),
            ),
            exchange(
                (0, 2, 1),
                RecordedExchangePhase::Model,
                ex_req(
                    "POST",
                    "https://api.openai.com/v1/chat/completions",
                    vec![header("content-type", Some("application/json"))],
                    Captured::Captured {
                        value: b64(br#"{"seq":0}"#),
                    },
                ),
                (
                    r2,
                    c2,
                    Some(ExchangeTerminal::Completed {
                        by: CompletionReason::Eof,
                    }),
                ),
            ),
            exchange(
                (1, 1, 1),
                RecordedExchangePhase::Model,
                ex_req(
                    "POST",
                    "https://api.openai.com/v1/chat/completions",
                    vec![header("content-type", Some("application/json"))],
                    Captured::Captured {
                        value: b64(br#"{"seq":1}"#),
                    },
                ),
                (
                    r3,
                    c3,
                    Some(ExchangeTerminal::Completed {
                        by: CompletionReason::Eof,
                    }),
                ),
            ),
        ],
    );

    let session = ReplaySession::new(rec, ExchangeMatcher::Exact, test_policy).unwrap();
    let fetch = session.fetch();

    // seq=1 may arrive before seq=0 (parallel MoA/router), and unconsumed Auxiliary never blocks model exchanges.
    let resp_seq1 = fetch
        .fetch(req(
            Method::POST,
            "https://api.openai.com/v1/chat/completions",
            &[("content-type", "application/json")],
            br#"{"seq":1}"#,
        ))
        .await
        .unwrap();
    assert_eq!(resp_seq1.status, StatusCode::OK);

    // seq=0 attempt=1 (503) MUST be served before seq=0 attempt=2 (200) even though requests are identical.
    let resp_a1 = fetch
        .fetch(req(
            Method::POST,
            "https://api.openai.com/v1/chat/completions",
            &[("content-type", "application/json")],
            br#"{"seq":0}"#,
        ))
        .await
        .unwrap();
    assert_eq!(resp_a1.status, StatusCode::SERVICE_UNAVAILABLE);

    let resp_a2 = fetch
        .fetch(req(
            Method::POST,
            "https://api.openai.com/v1/chat/completions",
            &[("content-type", "application/json")],
            br#"{"seq":0}"#,
        ))
        .await
        .unwrap();
    assert_eq!(resp_a2.status, StatusCode::OK);

    // Auxiliary exchange was never fetched and MUST NOT fail verify_consumed().
    let summary = session.verify_consumed().unwrap();
    assert_eq!(summary.consumed, 3);
    assert_eq!(summary.total, 3);
}

#[tokio::test]
async fn ambiguous_matches_error_unless_responses_are_identical() {
    let calls = vec![
        ModelCallRecord {
            seq: 0,
            attempt: 1,
            parent: None,
            step_label: None,
            model: RecordedModel {
                provider: "openai.chat".into(),
                model_id: "m".into(),
            },
        },
        ModelCallRecord {
            seq: 1,
            attempt: 1,
            parent: None,
            step_label: None,
            model: RecordedModel {
                provider: "openai.chat".into(),
                model_id: "m".into(),
            },
        },
    ];
    let make_rec = |body_b: &[u8]| {
        let (r1, c1) = ok_json_response(br#"{"v":1}"#);
        let (r2, c2) = ok_json_response(body_b);
        recording_with(
            "openai.chat",
            calls.clone(),
            vec![
                exchange(
                    (0, 1, 1),
                    RecordedExchangePhase::Model,
                    ex_req(
                        "POST",
                        "https://api.openai.com/v1/chat/completions",
                        vec![header("content-type", Some("application/json"))],
                        Captured::Captured { value: b64(b"{}") },
                    ),
                    (
                        r1,
                        c1,
                        Some(ExchangeTerminal::Completed {
                            by: CompletionReason::Eof,
                        }),
                    ),
                ),
                exchange(
                    (1, 1, 1),
                    RecordedExchangePhase::Model,
                    ex_req(
                        "POST",
                        "https://api.openai.com/v1/chat/completions",
                        vec![header("content-type", Some("application/json"))],
                        Captured::Captured { value: b64(b"{}") },
                    ),
                    (
                        r2,
                        c2,
                        Some(ExchangeTerminal::Completed {
                            by: CompletionReason::Eof,
                        }),
                    ),
                ),
            ],
        )
    };

    // Differing responses => ReplayAmbiguous.
    let amb =
        ReplaySession::new(make_rec(br#"{"v":2}"#), ExchangeMatcher::Exact, test_policy).unwrap();
    assert!(
        amb.fetch()
            .fetch(req(
                Method::POST,
                "https://api.openai.com/v1/chat/completions",
                &[("content-type", "application/json")],
                b"{}",
            ))
            .await
            .is_err()
    );
    assert_eq!(
        amb.first_error(),
        Some(ReplayError::ReplayAmbiguous {
            exchange_ids: vec!["0.1.1".into(), "1.1.1".into()],
        })
    );

    // Identical responses => earliest candidate wins.
    let same =
        ReplaySession::new(make_rec(br#"{"v":1}"#), ExchangeMatcher::Exact, test_policy).unwrap();
    let f = same.fetch();
    assert_eq!(
        f.fetch(req(
            Method::POST,
            "https://api.openai.com/v1/chat/completions",
            &[("content-type", "application/json")],
            b"{}",
        ))
        .await
        .unwrap()
        .status,
        StatusCode::OK
    );
    assert_eq!(
        same.verify_consumed().unwrap_err(),
        ReplayError::ReplayUnusedExchange {
            exchange_ids: vec!["1.1.1".into()],
        }
    );
}

#[tokio::test]
async fn sequential_allows_exact_blocked_recordings_and_enforces_method_and_path() {
    let (resp, chunks) = ok_json_response(br#"{"ok":true}"#);
    let rec = recording_with(
        "openai.chat",
        single_call("openai.chat"),
        vec![exchange(
            (0, 1, 1),
            RecordedExchangePhase::Model,
            ex_req(
                "POST",
                "https://api.openai.com/v1/chat/completions",
                vec![header("x-unregistered", None)],
                Captured::Forbidden {
                    reason: ForbiddenReason::SensitiveField,
                },
            ),
            (
                resp,
                chunks,
                Some(ExchangeTerminal::Completed {
                    by: CompletionReason::ProtocolMarker,
                }),
            ),
        )],
    );

    // Exact must fail up front because of exact:* reasons.
    let err = ReplaySession::new(
        rec.clone(),
        ExchangeMatcher::Exact,
        baseline_exchange_policy,
    )
    .unwrap_err();
    assert!(matches!(err, ReplayError::ReplayNotPossible { .. }));

    // Sequential succeeds on matching method+path despite different body/headers.
    let seq_ok = ReplaySession::new(
        rec.clone(),
        ExchangeMatcher::Sequential,
        baseline_exchange_policy,
    )
    .unwrap();
    let reply = seq_ok
        .fetch()
        .fetch(req(
            Method::POST,
            "https://other.invalid/v1/chat/completions?foo=bar",
            &[("x-anything", "ignored")],
            br#"{"different":true}"#,
        ))
        .await
        .unwrap();
    assert_eq!(reply.status, StatusCode::OK);
    seq_ok.verify_consumed().unwrap();

    // Wrong path in Sequential produces ReplayOutOfOrder.
    let seq_bad =
        ReplaySession::new(rec, ExchangeMatcher::Sequential, baseline_exchange_policy).unwrap();
    assert!(
        seq_bad
            .fetch()
            .fetch(req(
                Method::POST,
                "https://api.openai.com/v1/responses",
                &[],
                b"{}",
            ))
            .await
            .is_err()
    );
    assert_eq!(
        seq_bad.first_error(),
        Some(ReplayError::ReplayOutOfOrder {
            exchange_id: "0.1.1".into(),
        })
    );
}

#[tokio::test]
async fn terminals_preserve_retryability_abandoned_beyond_end_and_cancellation() {
    // 1. All 3 Completed variants end stream cleanly.
    for by in [
        CompletionReason::Eof,
        CompletionReason::ProtocolMarker,
        CompletionReason::Redirect,
    ] {
        let (resp, chunks) = ok_json_response(b"hello");
        let rec = recording_with(
            "openai.chat",
            single_call("openai.chat"),
            vec![exchange(
                (0, 1, 1),
                RecordedExchangePhase::Model,
                ex_req(
                    "POST",
                    "https://api.openai.com/v1/chat/completions",
                    vec![],
                    Captured::NotApplicable,
                ),
                (resp, chunks, Some(ExchangeTerminal::Completed { by })),
            )],
        );
        let session =
            ReplaySession::new(rec, ExchangeMatcher::Exact, baseline_exchange_policy).unwrap();
        let resp = session
            .fetch()
            .fetch(req(
                Method::POST,
                "https://api.openai.com/v1/chat/completions",
                &[],
                b"",
            ))
            .await
            .unwrap();
        let chunks: Vec<Bytes> = resp.bytes_stream().map(|r| r.unwrap()).collect().await;
        assert_eq!(chunks, vec![Bytes::from_static(b"hello")]);
        session.verify_consumed().unwrap();
    }

    // 2. Pre-response Error returns exact FetchError with retryability preserved.
    for (kind, retryable) in [
        (TransportErrorKind::Connect, true),
        (TransportErrorKind::Timeout, true),
        (TransportErrorKind::Io, true),
        (TransportErrorKind::Aborted, false),
        (TransportErrorKind::Other, false),
    ] {
        let rec = recording_with(
            "openai.chat",
            single_call("openai.chat"),
            vec![exchange(
                (0, 1, 1),
                RecordedExchangePhase::Model,
                ex_req(
                    "POST",
                    "https://api.openai.com/v1/chat/completions",
                    vec![],
                    Captured::NotApplicable,
                ),
                (
                    None,
                    Captured::NotApplicable,
                    Some(ExchangeTerminal::Error { kind }),
                ),
            )],
        );
        let session =
            ReplaySession::new(rec, ExchangeMatcher::Exact, baseline_exchange_policy).unwrap();
        let err = session
            .fetch()
            .fetch(req(
                Method::POST,
                "https://api.openai.com/v1/chat/completions",
                &[],
                b"",
            ))
            .await
            .unwrap_err();
        assert_eq!(err.is_retryable(), retryable, "{kind:?}: {err:?}");
        session.verify_consumed().unwrap();
    }

    // 3. Abandoned yields recorded chunks cleanly if caller stops, and errors only if polled past end.
    let (resp, chunks) = ok_json_response(b"chunk-1");
    let abandoned_rec = recording_with(
        "openai.chat",
        single_call("openai.chat"),
        vec![exchange(
            (0, 1, 1),
            RecordedExchangePhase::Model,
            ex_req(
                "POST",
                "https://api.openai.com/v1/chat/completions",
                vec![],
                Captured::NotApplicable,
            ),
            (resp, chunks, Some(ExchangeTerminal::Abandoned)),
        )],
    );
    let stop_early = ReplaySession::new(
        abandoned_rec.clone(),
        ExchangeMatcher::Exact,
        baseline_exchange_policy,
    )
    .unwrap();
    let mut s1 = stop_early
        .fetch()
        .fetch(req(
            Method::POST,
            "https://api.openai.com/v1/chat/completions",
            &[],
            b"",
        ))
        .await
        .unwrap()
        .bytes_stream();
    assert_eq!(
        s1.next().await.unwrap().unwrap(),
        Bytes::from_static(b"chunk-1")
    );
    drop(s1);
    stop_early.verify_consumed().unwrap();

    let read_past = ReplaySession::new(
        abandoned_rec,
        ExchangeMatcher::Exact,
        baseline_exchange_policy,
    )
    .unwrap();
    let mut s2 = read_past
        .fetch()
        .fetch(req(
            Method::POST,
            "https://api.openai.com/v1/chat/completions",
            &[],
            b"",
        ))
        .await
        .unwrap()
        .bytes_stream();
    assert_eq!(
        s2.next().await.unwrap().unwrap(),
        Bytes::from_static(b"chunk-1")
    );
    let past_err = s2.next().await.unwrap().unwrap_err();
    assert!(!past_err.is_retryable());
    assert!(past_err.to_string().contains("ReplayBeyondRecording"));
    assert_eq!(
        read_past.first_error(),
        Some(ReplayError::ReplayBeyondRecording {
            exchange_id: "0.1.1".into(),
        })
    );

    // 4. cancel() and AbortSignal stop fetch and body streaming.
    let (resp, _) = ok_json_response(b"a");
    let multi_chunk = recording_with(
        "openai.chat",
        single_call("openai.chat"),
        vec![exchange(
            (0, 1, 1),
            RecordedExchangePhase::Model,
            ex_req(
                "POST",
                "https://api.openai.com/v1/chat/completions",
                vec![],
                Captured::NotApplicable,
            ),
            (
                resp,
                Captured::Captured {
                    value: vec![
                        ResponseChunk {
                            offset_us: 100,
                            data: b64(b"c1"),
                        },
                        ResponseChunk {
                            offset_us: 150,
                            data: b64(b"c2"),
                        },
                    ],
                },
                Some(ExchangeTerminal::Completed {
                    by: CompletionReason::Eof,
                }),
            ),
        )],
    );
    let cancelled = ReplaySession::new(
        multi_chunk.clone(),
        ExchangeMatcher::Exact,
        baseline_exchange_policy,
    )
    .unwrap();
    let mut stream = cancelled
        .fetch()
        .fetch(req(
            Method::POST,
            "https://api.openai.com/v1/chat/completions",
            &[],
            b"",
        ))
        .await
        .unwrap()
        .bytes_stream();
    assert_eq!(
        stream.next().await.unwrap().unwrap(),
        Bytes::from_static(b"c1")
    );
    cancelled.cancel();
    assert!(matches!(
        stream.next().await.unwrap(),
        Err(FetchError::Aborted)
    ));
    assert_eq!(cancelled.first_error(), Some(ReplayError::ReplayCancelled));

    let aborted = ReplaySession::new(
        multi_chunk,
        ExchangeMatcher::Exact,
        baseline_exchange_policy,
    )
    .unwrap();
    let signal = AbortSignal::new();
    signal.abort();
    let mut aborted_req = req(
        Method::POST,
        "https://api.openai.com/v1/chat/completions",
        &[],
        b"",
    );
    aborted_req.signal = Some(signal);
    assert!(matches!(
        aborted.fetch().fetch(aborted_req).await,
        Err(FetchError::Aborted)
    ));
}

#[test]
fn replay_session_rejects_unreplayable_and_url_download_recordings() {
    let (resp, chunks) = ok_json_response(b"{}");
    let mut truncated = recording_with(
        "openai.chat",
        single_call("openai.chat"),
        vec![exchange(
            (0, 1, 1),
            RecordedExchangePhase::Model,
            ex_req(
                "POST",
                "https://api.openai.com/v1/chat/completions",
                vec![],
                Captured::NotApplicable,
            ),
            (
                resp.clone(),
                chunks.clone(),
                Some(ExchangeTerminal::Completed {
                    by: CompletionReason::Eof,
                }),
            ),
        )],
    );
    truncated.exchanges[0].truncated = Some(TruncationInfo {
        original_bytes: 100,
        captured_bytes: 50,
    });
    assert!(matches!(
        ReplaySession::new(
            truncated,
            ExchangeMatcher::Sequential,
            baseline_exchange_policy
        ),
        Err(ReplayError::ReplayNotPossible { .. })
    ));

    let mut url_input = recording_with(
        "openai.chat",
        single_call("openai.chat"),
        vec![exchange(
            (0, 1, 1),
            RecordedExchangePhase::Model,
            ex_req(
                "POST",
                "https://api.openai.com/v1/chat/completions",
                vec![],
                Captured::NotApplicable,
            ),
            (
                resp,
                chunks,
                Some(ExchangeTerminal::Completed {
                    by: CompletionReason::Eof,
                }),
            ),
        )],
    );
    url_input.input = Captured::Captured {
        value: InputRecord {
            prompt: vec![LanguageModelMessage::User {
                content: vec![UserPart::File(FilePart {
                    data: FileData::Url {
                        url: "https://example.invalid/image.png".into(),
                        original_url: None,
                    },
                    media_type: "image/png".into(),
                    filename: None,
                    provider_options: None,
                })],
                provider_options: None,
            }],
            options: json!({}),
        },
    };
    let err = ReplaySession::new(url_input, ExchangeMatcher::Exact, baseline_exchange_policy)
        .unwrap_err();
    assert!(
        matches!(err, ReplayError::ReplayNotPossible { .. }),
        "{err:?}"
    );
}

#[test]
fn input_has_url_media_detects_external_urls_inside_decision_state_parts() {
    let record_with_state = |state: serde_json::Value| InputRecord {
        prompt: Vec::new(),
        options: json!({
            "state": state,
            "questions": {
                "flag": { "type": "boolean", "instructions": "Yes?" }
            }
        }),
    };

    for external in [
        json!([
            {
                "type": "file",
                "mediaType": "image/png",
                "data": { "type": "url", "url": "https://example.invalid/cat.png" }
            }
        ]),
        json!([
            {
                "type": "file",
                "mediaType": "image/png",
                "data": "https://example.invalid/cat.png"
            }
        ]),
        json!([
            {
                "type": "file",
                "mediaType": "image/png",
                "data": "HTTP://example.invalid/cat.png"
            }
        ]),
    ] {
        assert!(
            input_has_url_media(&record_with_state(external.clone())),
            "expected external URL detection for {external}"
        );
    }

    for local in [
        json!("Visit https://example.invalid/cat.png"),
        json!({ "url": "https://example.invalid/cat.png" }),
        json!([
            { "type": "text", "text": "See https://example.invalid/cat.png" },
            { "type": "json", "value": { "href": "https://example.invalid/cat.png" } },
            { "type": "file", "mediaType": "image/png", "data": "data:image/png;base64,iVBORw==" },
            { "type": "file", "mediaType": "image/png", "data": "iVBORw==" },
            {
                "type": "file",
                "mediaType": "image/png",
                "data": { "type": "data", "data": "iVBORw==" }
            },
            {
                "type": "file",
                "mediaType": "image/png",
                "data": { "openai": "file-123" }
            }
        ]),
    ] {
        assert!(
            !input_has_url_media(&record_with_state(local.clone())),
            "unexpected external URL detection for {local}"
        );
    }
}

struct MockReplayDecisionModel;

#[async_trait::async_trait]
impl DecisionModel for MockReplayDecisionModel {
    fn provider(&self) -> &str {
        "test.decision"
    }
    fn model_id(&self) -> &str {
        "test-model"
    }
    fn supported_question_types(&self) -> &[DecisionQuestionType] {
        DecisionQuestionType::ALL
    }
    async fn do_decide(
        &self,
        _options: &DecisionCallOptions,
    ) -> Result<DecisionResult, AiMuxError> {
        Ok(DecisionResult {
            answers: indexmap::IndexMap::from([(
                "flag".into(),
                DecisionAnswer::Boolean { probability: 0.75 },
            )]),
            rounding: None,
            usage: None,
            warnings: Vec::new(),
            provider_metadata: None,
            response: None,
        })
    }
}

#[tokio::test]
async fn decision_offline_replay_blocks_url_downloads_and_allows_inline_files() {
    let (resp, chunks) = ok_json_response(b"{}");
    let mut rec = recording_with(
        "test.decision",
        single_call("test.decision"),
        vec![exchange(
            (0, 1, 1),
            RecordedExchangePhase::Model,
            ex_req(
                "POST",
                "https://api.example.invalid/v1/decisions",
                vec![],
                Captured::NotApplicable,
            ),
            (
                resp,
                chunks,
                Some(ExchangeTerminal::Completed {
                    by: CompletionReason::Eof,
                }),
            ),
        )],
    );
    rec.operation = RecordingOperation::Decision;
    rec.outcome.decision_result = Captured::Captured {
        value: json!({
            "answers": { "flag": { "type": "boolean", "probability": 0.75 } }
        }),
    };

    let url_input = InputRecord {
        prompt: Vec::new(),
        options: json!({
            "state": [
                {
                    "type": "file",
                    "mediaType": "image/png",
                    "data": "https://example.invalid/package.png"
                }
            ],
            "questions": {
                "flag": { "type": "boolean", "instructions": "Damaged?" }
            }
        }),
    };
    let mut url_rec = rec.clone();
    url_rec.input = Captured::Captured {
        value: url_input.clone(),
    };
    assert!(matches!(
        ReplaySession::new(url_rec.clone(), ExchangeMatcher::Exact, baseline_exchange_policy),
        Err(ReplayError::ReplayNotPossible { reasons })
            if reasons == vec!["input:url-download-unsupported".to_owned()]
    ));

    let blocked =
        replay_decision_with_model_with_input(&url_rec, &MockReplayDecisionModel, None, None, true)
            .await
            .unwrap_err();
    assert!(
        matches!(&blocked, AiMuxError::UnsupportedFunctionality(msg)
            if msg == "offline replay does not support URL downloads"),
        "got {blocked:?}"
    );

    // Inline file parts do not trigger downloads and replay cleanly with block_downloads=true.
    let inline_input = InputRecord {
        prompt: Vec::new(),
        options: json!({
            "state": [
                { "type": "text", "text": "Inspect." },
                {
                    "type": "file",
                    "mediaType": "image/png",
                    "data": "iVBORw0KGgo="
                }
            ],
            "questions": {
                "flag": { "type": "boolean", "instructions": "Damaged?" }
            }
        }),
    };
    let res = replay_decision_with_model_with_input(
        &rec,
        &MockReplayDecisionModel,
        Some(&inline_input),
        None,
        true,
    )
    .await
    .unwrap();
    assert_eq!(
        res.answers["flag"],
        DecisionAnswer::Boolean { probability: 0.75 }
    );
}
