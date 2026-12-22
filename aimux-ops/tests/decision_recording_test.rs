//! Unified recording/replay lifecycle for native decisions. All HTTP is local.
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use aimux_core::decide::{DecideOptions, decide};
use aimux_devtools::devtools::Devtools;
use aimux_devtools::recording::{
    CapturePolicy, Captured, CompletionReason, DEFAULT_RING_CAPACITY, ExchangeTerminal,
    ForbiddenReason, JsonlRecorder, OutcomeStatus, Recording, RecordingOperation, RingRecorder,
};
use aimux_devtools::replay::{
    ExchangeMatcher, ReplayLimits, ReplaySession, ReplaySet, replay_decision_with_model,
};
use aimux_provider::Provider;
use aimux_provider::decision_model::*;
use aimux_providers::{JevConfig, JevProvider, create_offline_provider, exchange_policy};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

fn example() -> Recording {
    serde_json::from_str(
        include_str!("../../aimux-providers/tests/fixtures/jev_systemone_live.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap()
}
fn options() -> DecideOptions {
    serde_json::from_value(example().input.as_captured().unwrap().options.clone()).unwrap()
}
fn response() -> Value {
    example().outcome.decision_result.as_captured().unwrap()["response"]["body"].clone()
}
fn model(server: &MockServer) -> Arc<dyn DecisionModel> {
    let config =
        JevConfig::new("live-key-secret").with_endpoint(format!("{}/v1/systemone", server.uri()));
    JevProvider::new(config)
        .decision_model("jev-latest")
        .unwrap()
        .unwrap()
}
async fn mount(server: &MockServer, response: Value) {
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(response)
                .insert_header("set-cookie", "session=response-secret"),
        )
        .mount(server)
        .await;
}

#[tokio::test]
async fn ring_records_one_complete_call_and_forbids_sensitive_input_without_leaking() {
    let server = MockServer::start().await;
    mount(&server, response()).await;
    let recorder = Arc::new(RingRecorder::new());
    let devtools = Devtools::builder().recorder(recorder.clone()).build();
    let mut request = options();
    request.headers = Some(std::collections::HashMap::from([(
        "X-Api-Key".into(),
        "input-secret".into(),
    )]));
    let _result = devtools
        .scope(decide(model(&server).as_ref(), request.clone()))
        .await
        .unwrap();
    let records = recorder.completed();
    assert_eq!(records.len(), 1);
    assert!(records[0].complete && records[0].transport_closed);
    assert_eq!(records[0].operation, RecordingOperation::Decision);
    assert_eq!(
        records[0].input,
        Captured::Forbidden {
            reason: ForbiddenReason::SensitiveField
        }
    );
    assert_eq!(
        serde_json::to_value(&records[0].target.model).unwrap(),
        json!({"provider": "jev", "modelId": "jev-latest"})
    );
    assert_eq!(records[0].exchanges.len(), 1);
    assert_eq!(records[0].exchanges[0].model_call.attempt, 1);
    assert_eq!(records[0].exchanges[0].exchange_index, 1);
    assert_eq!(
        records[0].exchanges[0].terminal,
        Some(ExchangeTerminal::Completed {
            by: CompletionReason::Eof
        })
    );
    assert_eq!(
        records[0].exchanges[0]
            .request
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case("authorization"))
            .unwrap()
            .value,
        None
    );
    assert_eq!(
        records[0].exchanges[0]
            .response
            .as_ref()
            .unwrap()
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case("set-cookie"))
            .unwrap()
            .value,
        None
    );
    let serialized = serde_json::to_string(&records).unwrap();
    for secret in ["live-key-secret", "input-secret", "response-secret"] {
        assert!(!serialized.contains(secret));
    }

    // Clean options (without sensitive headers) capture full input and replay cleanly.
    let clean_recorder = Arc::new(RingRecorder::with_options(
        DEFAULT_RING_CAPACITY,
        CapturePolicy::Payload,
        exchange_policy,
    ));
    let clean_devtools = Devtools::builder().recorder(clean_recorder.clone()).build();
    let clean_result = clean_devtools
        .scope(decide(model(&server).as_ref(), options()))
        .await
        .unwrap();
    let clean_records = clean_recorder.completed();
    assert_eq!(clean_records.len(), 1);
    let input = clean_records[0]
        .input
        .as_captured()
        .expect("captured clean input");
    assert!(input.prompt.is_empty());
    let input_json = serde_json::to_value(input).unwrap();
    let mut keys: Vec<_> = input_json.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["options", "prompt"]);
    let session = ReplaySession::new(
        clean_records[0].clone(),
        ExchangeMatcher::Exact,
        exchange_policy,
    )
    .unwrap();
    let offline = create_offline_provider("jev", session.fetch())
        .unwrap()
        .decision_model(&clean_records[0].target.model.model_id)
        .unwrap()
        .unwrap();
    let replayed = replay_decision_with_model(&clean_records[0], offline.as_ref())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(replayed.answers).unwrap(),
        serde_json::to_value(clean_result.answers).unwrap()
    );
    let summary = session.verify_consumed().unwrap();
    assert_eq!(summary.consumed, 1);
    assert_eq!(summary.total, 1);
}

#[tokio::test]
async fn jsonl_flush_has_no_duplicate_placeholders_and_loads_in_replay_set() {
    let directory = std::env::temp_dir().join(format!(
        "aimux-decision-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let recorder = Arc::new(JsonlRecorder::new(&directory));
    let devtools = Devtools::builder().recorder(recorder.clone()).build();
    let server = MockServer::start().await;
    mount(&server, response()).await;
    devtools
        .scope(decide(model(&server).as_ref(), options()))
        .await
        .unwrap();
    drop(devtools);
    recorder.try_flush().unwrap();
    drop(recorder);
    let file = directory.join("recordings.jsonl");
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(text.lines().count(), 1);
    let set = ReplaySet::load(&text, ReplayLimits::default()).unwrap();
    assert_eq!(set.recordings().len(), 1);
    let rec = &set.recordings()[0];
    assert!(rec.complete);
    let session = ReplaySession::new(rec.clone(), ExchangeMatcher::Exact, exchange_policy).unwrap();
    let offline = create_offline_provider("jev", session.fetch())
        .unwrap()
        .decision_model(&rec.target.model.model_id)
        .unwrap()
        .unwrap();
    replay_decision_with_model(rec, offline.as_ref())
        .await
        .unwrap();
    session.verify_consumed().unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn retries_share_call_id_with_distinct_attempts_and_replay_wire_exchanges() {
    struct RetryResponse(AtomicUsize);
    impl Respond for RetryResponse {
        fn respond(&self, _: &Request) -> ResponseTemplate {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(529).set_body_json(json!({"error":"busy"}))
            } else {
                ResponseTemplate::new(200).set_body_json(response())
            }
        }
    }
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(RetryResponse(AtomicUsize::new(0)))
        .mount(&server)
        .await;
    let recorder = Arc::new(RingRecorder::new());
    let devtools = Devtools::builder().recorder(recorder.clone()).build();
    let mut request = options();
    request.max_retries = Some(1);
    devtools
        .scope(decide(model(&server).as_ref(), request.clone()))
        .await
        .unwrap();
    let records = recorder.completed();
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0]
            .exchanges
            .iter()
            .map(|e| e.model_call.attempt)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(records[0].outcome.status, OutcomeStatus::Success);
    let session =
        ReplaySession::new(records[0].clone(), ExchangeMatcher::Exact, exchange_policy).unwrap();
    let offline = create_offline_provider("jev", session.fetch())
        .unwrap()
        .decision_model(&records[0].target.model.model_id)
        .unwrap()
        .unwrap();
    decide(offline.as_ref(), request).await.unwrap();
    let summary = session.verify_consumed().unwrap();
    assert_eq!(summary.consumed, 2);
    assert_eq!(summary.total, 2);
}

#[tokio::test]
async fn failed_response_and_timeout_have_complete_error_recordings() {
    let recorder = Arc::new(RingRecorder::new());
    let devtools = Devtools::builder().recorder(recorder.clone()).build();
    let server = MockServer::start().await;
    mount(
        &server,
        json!({"model":"jev-1.13.0", "answers":{}, "usage":{"input_tokens":1,"output_tokens":1}}),
    )
    .await;
    assert!(
        devtools
            .scope(decide(model(&server).as_ref(), options()))
            .await
            .is_err()
    );
    let delayed = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(response())
                .set_delay(Duration::from_millis(200)),
        )
        .mount(&delayed)
        .await;
    let mut request = options();
    request.timeout = Some(aimux_provider::options::TimeoutConfiguration {
        total_ms: Some(30),
        ..Default::default()
    });
    assert!(
        devtools
            .scope(decide(model(&delayed).as_ref(), request))
            .await
            .is_err()
    );
    let records = recorder.completed();
    assert_eq!(records.len(), 2);
    for rec in records {
        assert!(rec.complete);
        assert_eq!(rec.outcome.status, OutcomeStatus::Error);
        assert!(rec.outcome.error.is_some());
        assert_eq!(rec.outcome.decision_result, Captured::NotApplicable);
        assert_eq!(rec.exchanges.len(), 1);
    }
}

#[tokio::test]
async fn recorded_native_calls_load_as_schema3_and_replay_via_exact_transport_session() {
    let jsonl = include_str!("../../aimux-providers/tests/fixtures/jev_systemone_live.jsonl");
    let set = ReplaySet::load(jsonl, ReplayLimits::default()).unwrap();
    assert_eq!(set.recordings().len(), 2);
    for rec in set.recordings() {
        let session =
            ReplaySession::new(rec.clone(), ExchangeMatcher::Exact, exchange_policy).unwrap();
        let provider = create_offline_provider("jev", session.fetch()).unwrap();
        let model = provider
            .decision_model(&rec.target.model.model_id)
            .unwrap()
            .unwrap();
        let replayed = replay_decision_with_model(rec, model.as_ref())
            .await
            .unwrap();
        let mut replayed = serde_json::to_value(replayed).unwrap();
        let mut recorded = rec.outcome.decision_result.as_captured().unwrap().clone();
        let wire_answers = replayed["response"]["body"]["answers"]
            .as_object()
            .unwrap()
            .clone();
        let expected_confidence: serde_json::Map<String, Value> = wire_answers
            .iter()
            .filter_map(|(id, ans)| ans.get("confidence").map(|c| (id.clone(), c.clone())))
            .collect();
        let expected_legend: serde_json::Map<String, Value> = wire_answers
            .iter()
            .filter_map(|(id, ans)| ans.get("legend").map(|l| (id.clone(), l.clone())))
            .collect();
        let jev_meta = replayed["providerMetadata"]["jev"].as_object_mut().unwrap();
        assert_eq!(
            jev_meta.remove("confidence"),
            Some(Value::Object(expected_confidence))
        );
        assert_eq!(
            jev_meta.remove("legend"),
            Some(Value::Object(expected_legend))
        );
        for result in [&mut replayed, &mut recorded] {
            let response = result["response"].as_object_mut().unwrap();
            response.remove("timestamp");
            response.remove("headers");
        }
        assert_eq!(replayed, recorded);
        let summary = session.verify_consumed().unwrap();
        assert_eq!(summary.consumed, 1);
        assert_eq!(summary.total, 1);
        assert_eq!(summary.normalizer, "exact-1;jev@1");
    }
}

#[tokio::test]
async fn abort_keeps_its_scoped_recorder_isolated_from_other_scopes() {
    struct AbortResponse {
        signal: aimux_provider::AbortSignal,
    }
    impl Respond for AbortResponse {
        fn respond(&self, _: &Request) -> ResponseTemplate {
            self.signal.abort();
            ResponseTemplate::new(200)
                .set_body_json(response())
                .set_delay(Duration::from_millis(100))
        }
    }
    let original = Arc::new(RingRecorder::new());
    let other = Arc::new(RingRecorder::new());
    let devtools_original = Devtools::builder().recorder(original.clone()).build();
    let _devtools_other = Devtools::builder().recorder(other.clone()).build();
    let signal = aimux_provider::AbortSignal::new();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(AbortResponse {
            signal: signal.clone(),
        })
        .mount(&server)
        .await;
    let mut request = options();
    request.abort_signal = Some(signal);
    assert!(matches!(
        devtools_original
            .scope(decide(model(&server).as_ref(), request))
            .await,
        Err(aimux_provider::AiMuxError::Aborted(_))
    ));
    let records = original.completed();
    assert_eq!(records.len(), 1);
    assert!(records[0].complete && records[0].exchanges[0].terminal.is_some());
    assert_eq!(records[0].outcome.status, OutcomeStatus::Error);
    assert!(other.completed().is_empty());
}

#[tokio::test]
async fn recorded_official_live_responses_replay_through_core_validation() {
    let jsonl = include_str!("../../aimux-providers/tests/fixtures/jev_systemone_live.jsonl");
    let set = ReplaySet::load(jsonl, ReplayLimits::default()).unwrap();
    for recording in set.recordings() {
        let session =
            ReplaySession::new(recording.clone(), ExchangeMatcher::Exact, exchange_policy).unwrap();
        let offline = create_offline_provider("jev", session.fetch())
            .unwrap()
            .decision_model(&recording.target.model.model_id)
            .unwrap()
            .unwrap();
        let request: DecideOptions =
            serde_json::from_value(recording.input.as_captured().unwrap().options.clone()).unwrap();
        let result = decide(offline.as_ref(), request).await.unwrap();
        let mut result = serde_json::to_value(result).unwrap();
        let expected = recording.outcome.decision_result.as_captured().unwrap();
        let wire_answers = expected["response"]["body"]["answers"].as_object().unwrap();
        let expected_confidence: serde_json::Map<String, Value> = wire_answers
            .iter()
            .filter_map(|(id, ans)| ans.get("confidence").map(|c| (id.clone(), c.clone())))
            .collect();
        let expected_legend: serde_json::Map<String, Value> = wire_answers
            .iter()
            .filter_map(|(id, ans)| ans.get("legend").map(|l| (id.clone(), l.clone())))
            .collect();
        let jev_meta = result["providerMetadata"]["jev"].as_object_mut().unwrap();
        assert_eq!(
            jev_meta.remove("confidence"),
            Some(Value::Object(expected_confidence))
        );
        assert_eq!(
            jev_meta.remove("legend"),
            Some(Value::Object(expected_legend))
        );
        for field in ["answers", "rounding", "usage", "providerMetadata"] {
            assert!(expected.get(field).is_some(), "{field}");
            assert_eq!(result[field], expected[field]);
        }
        assert_eq!(result["response"]["body"], expected["response"]["body"]);
        assert_eq!(result["response"]["modelId"], "jev-1.13.0");
        session.verify_consumed().unwrap();
    }
}

#[tokio::test]
async fn typesafe_multipart_box_long_context_and_google_native_decisions_replay_exact() {
    use aimux_providers::{
        GoogleProviderSettings, TypeSafeAiProviderSettings, create_google, create_typesafe_ai,
    };

    // 1. TypeSafe multipart + Box + longContext exact recording & replay.
    let ts_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "jev-1.16.0",
            "answers": {
                "target": {
                    "type": "box",
                    "box": { "top": 0.1, "bottom": 0.9, "left": 0.2, "right": 0.8 },
                    "confidence": 0.91
                }
            },
            "usage": { "input_tokens": 50, "output_tokens": 12 }
        })))
        .mount(&ts_server)
        .await;

    let ts_recorder = Arc::new(RingRecorder::with_options(
        DEFAULT_RING_CAPACITY,
        CapturePolicy::Payload,
        exchange_policy,
    ));
    let ts_devtools = Devtools::builder().recorder(ts_recorder.clone()).build();
    let ts_model = create_typesafe_ai(TypeSafeAiProviderSettings {
        api_key: Some("ts-secret".to_string().into()),
        base_url: Some(format!("{}/v1", ts_server.uri())),
        ..Default::default()
    })
    .unwrap()
    .decision_model("jev-1.16.0")
    .unwrap()
    .unwrap();
    let ts_opts: DecideOptions = serde_json::from_value(json!({
        "state": "Locate the mug in [img]",
        "questions": {
            "target": { "type": "box", "instructions": "The ceramic mug" }
        },
        "maxRetries": 0,
        "providerOptions": {
            "typesafe": {
                "longContext": true,
                "images": [
                    { "data": "iVBORw==", "mediaType": "image/png", "reference": "[img]" }
                ]
            }
        }
    }))
    .unwrap();
    let live_ts = ts_devtools
        .scope(decide(ts_model.as_ref(), ts_opts))
        .await
        .unwrap();
    let ts_rec = ts_recorder
        .completed()
        .pop()
        .expect("recorded typesafe call");
    assert_eq!(ts_rec.target.model.provider, "typesafe.decision");
    assert!(ts_rec.replayability(exchange_policy).mock);

    let ts_session =
        ReplaySession::new(ts_rec.clone(), ExchangeMatcher::Exact, exchange_policy).unwrap();
    let ts_offline = create_offline_provider("typesafe", ts_session.fetch())
        .unwrap()
        .decision_model(&ts_rec.target.model.model_id)
        .unwrap()
        .unwrap();
    let replayed_ts = replay_decision_with_model(&ts_rec, ts_offline.as_ref())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(replayed_ts.answers).unwrap(),
        serde_json::to_value(live_ts.answers).unwrap()
    );
    ts_session.verify_consumed().unwrap();

    // 2. Native Google Gemini Decisions exact recording & replay.
    let g_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/decisions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "answers": {
                "urgent": { "type": "noul", "noul": 0.88, "confidence": 0.88 },
                "team": {
                    "type": "choice",
                    "choice": "billing",
                    "probabilities": { "billing": 0.9, "support": 0.1 },
                    "confidence": 0.9
                }
            },
            "usage": { "total_input_tokens": 42, "total_output_tokens": 0, "total_tokens": 42 }
        })))
        .mount(&g_server)
        .await;

    let g_recorder = Arc::new(RingRecorder::with_options(
        DEFAULT_RING_CAPACITY,
        CapturePolicy::Payload,
        exchange_policy,
    ));
    let g_devtools = Devtools::builder().recorder(g_recorder.clone()).build();
    let g_model = create_google(GoogleProviderSettings {
        api_key: Some("google-secret".into()),
        base_url: Some(format!("{}/v1beta", g_server.uri())),
        ..Default::default()
    })
    .unwrap()
    .decision_model("gemini-decision-2")
    .unwrap()
    .unwrap();
    let g_opts: DecideOptions = serde_json::from_value(json!({
        "state": "Double charged on my card",
        "questions": {
            "urgent": { "type": "boolean", "instructions": "Is it urgent?" },
            "team": {
                "type": "choice",
                "instructions": "Route ticket",
                "criteria": { "billing": "Charges", "support": "General" }
            }
        },
        "maxRetries": 0
    }))
    .unwrap();
    let live_g = g_devtools
        .scope(decide(g_model.as_ref(), g_opts))
        .await
        .unwrap();
    let g_rec = g_recorder.completed().pop().expect("recorded google call");
    assert_eq!(g_rec.target.model.provider, "google.decision");
    assert!(g_rec.replayability(exchange_policy).mock);

    let g_session =
        ReplaySession::new(g_rec.clone(), ExchangeMatcher::Exact, exchange_policy).unwrap();
    let g_offline = create_offline_provider("google", g_session.fetch())
        .unwrap()
        .decision_model(&g_rec.target.model.model_id)
        .unwrap()
        .unwrap();
    let replayed_g = replay_decision_with_model(&g_rec, g_offline.as_ref())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(replayed_g.answers).unwrap(),
        serde_json::to_value(live_g.answers).unwrap()
    );
    g_session.verify_consumed().unwrap();
}
