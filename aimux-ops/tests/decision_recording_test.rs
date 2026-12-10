//! Unified recording/replay lifecycle for native decisions. All HTTP is local.
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

mod common;

use aimux_core::decide::{DecideOptions, decide};
use aimux_devtools::devtools::Devtools;
use aimux_devtools::recording::{
    JsonlRecorder, OutcomeStatus, Recording, RecordingOperation, RingRecorder,
};
use aimux_devtools::replay::{MockDecisionReplayModel, replay_decision_with_model};
use aimux_provider::Provider;
use aimux_provider::decision_model::*;
use aimux_providers::{JevConfig, JevProvider};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use common::recording_replay as replay;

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
    serde_json::from_value(example().input.options).unwrap()
}
fn response() -> Value {
    example().outcome.decision_result.unwrap()["response"]["body"].clone()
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
async fn ring_records_one_complete_call_and_replays_exact_inputs_with_redaction() {
    let server = MockServer::start().await;
    mount(&server, response()).await;
    let recorder = Arc::new(RingRecorder::new());
    let devtools = Devtools::builder().recorder(recorder.clone()).build();
    let mut request = options();
    request.headers = Some(std::collections::HashMap::from([(
        "X-Api-Key".into(),
        "input-secret".into(),
    )]));
    let result = devtools
        .scope(decide(model(&server).as_ref(), request.clone()))
        .await
        .unwrap();
    let records = recorder.completed();
    assert_eq!(records.len(), 1);
    assert!(records[0].complete && records[0].transport_closed);
    assert_eq!(records[0].input.operation, RecordingOperation::Decision);
    assert!(records[0].input.prompt.is_empty());
    // Supported question types are a model property, looked up again on
    // replay (`@ai-sdk/provider@4.0.22
    // src/decision-model/v4/decision-model-v4.ts:11`): the input holds no
    // capability snapshot.
    let input = serde_json::to_value(&records[0].input).unwrap();
    let mut keys: Vec<_> = input.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["operation", "options", "prompt"]);
    assert_eq!(
        serde_json::to_value(&records[0].provider).unwrap(),
        json!({
            "providerId": "jev", "provider": "jev", "modelId": "jev-latest"
        })
    );
    assert_eq!(records[0].exchanges.len(), 1);
    assert_eq!(records[0].exchanges[0].attempt, 1);
    assert_eq!(records[0].exchanges[0].exchange_index, 1);
    let serialized = serde_json::to_string(&records).unwrap();
    for secret in ["live-key-secret", "input-secret", "response-secret"] {
        assert!(!serialized.contains(secret));
    }
    assert!(serialized.contains("[REDACTED]"));
    let mock = MockDecisionReplayModel::new("jev", "jev-latest", records.clone()).unwrap();
    let replayed = decide(&mock, request.clone()).await.unwrap();
    assert_eq!(
        serde_json::to_value(replayed.answers).unwrap(),
        serde_json::to_value(result.answers).unwrap()
    );
    let matching_request = request.clone();
    request.state = "a different input".into();
    assert!(decide(&mock, request).await.is_err());
    let mut incomplete = records;
    incomplete[0].complete = false;
    let mock = MockDecisionReplayModel::new("jev", "jev-latest", incomplete).unwrap();
    assert!(decide(&mock, matching_request).await.is_err());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn jsonl_flush_has_no_duplicate_placeholders_and_supports_offline_replay() {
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
    let rec: Recording = serde_json::from_str(text.trim()).unwrap();
    assert!(rec.complete);
    let mock = MockDecisionReplayModel::from_jsonl(&file).unwrap();
    replay_decision_with_model(&rec, &mock).await.unwrap();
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
            .map(|e| e.attempt)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(records[0].outcome.status, OutcomeStatus::Success);
    let replay_server = MockServer::start().await;
    replay::mount_recording(&replay_server, &records[0]).await;
    decide(model(&replay_server).as_ref(), request)
        .await
        .unwrap();
    assert_eq!(replay_server.received_requests().await.unwrap().len(), 2);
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
        assert!(rec.outcome.error_value.is_some());
        assert!(rec.outcome.decision_result.is_none());
        assert_eq!(rec.exchanges.len(), 1);
        let mock = MockDecisionReplayModel::new("jev", "jev-latest", vec![rec.clone()]).unwrap();
        let request = serde_json::from_value(rec.input.options.clone()).unwrap();
        let error = mock.do_decide(&request).await.unwrap_err();
        assert_eq!(
            serde_json::to_value(error).unwrap(),
            rec.outcome.error_value.unwrap()
        );
    }
}

#[tokio::test]
async fn recorded_native_calls_replay_offline_and_rebuild_uses_registered_endpoint() {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../aimux-providers/tests/fixtures/jev_systemone_live.jsonl");
    let mock = MockDecisionReplayModel::from_jsonl(file).unwrap();
    for line in
        include_str!("../../aimux-providers/tests/fixtures/jev_systemone_live.jsonl").lines()
    {
        assert!(!line.contains("decision_capabilities"));
        let rec: Recording = serde_json::from_str(line).unwrap();
        let result = replay_decision_with_model(&rec, &mock).await.unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            rec.outcome.decision_result.clone().unwrap()
        );
        let server = MockServer::start().await;
        replay::mount_recording(&server, &rec).await;
        let mut config =
            JevConfig::new("test-key").with_endpoint(format!("{}/v1/systemone", server.uri()));
        config.headers.insert("X-Routing".into(), "billing".into());
        let registry = aimux_core::create_provider_registry(
            std::collections::BTreeMap::from([(
                "jev".into(),
                Arc::new(JevProvider::new(config)) as Arc<dyn Provider>,
            )]),
            Default::default(),
        );
        let model =
            aimux_devtools::replay::rebuild_decision_provider(&rec.provider, &registry).unwrap();
        let live = replay_decision_with_model(&rec, model.as_ref())
            .await
            .unwrap();
        // The recorded wire, decoded again, gives the recorded result. The
        // timestamp is the end of the call, and the replay server does not
        // repeat the recorded response headers.
        let mut live = serde_json::to_value(live).unwrap();
        let mut recorded = rec.outcome.decision_result.clone().unwrap();
        for result in [&mut live, &mut recorded] {
            let response = result["response"].as_object_mut().unwrap();
            response.remove("timestamp");
            response.remove("headers");
        }
        assert_eq!(live, recorded);
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests[0].headers["x-routing"], "billing");
        assert_eq!(requests[0].headers["authorization"], "Bearer test-key");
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
    assert!(records[0].complete && records[0].exchanges[0].finalized);
    assert_eq!(records[0].outcome.status, OutcomeStatus::Error);
    assert!(other.completed().is_empty());
}

#[tokio::test]
async fn recorded_official_live_responses_replay_through_core_validation() {
    for line in
        include_str!("../../aimux-providers/tests/fixtures/jev_systemone_live.jsonl").lines()
    {
        let recording: Recording = serde_json::from_str(line).unwrap();
        let server = MockServer::start().await;
        replay::mount_recording(&server, &recording).await;
        let request: DecideOptions =
            serde_json::from_value(recording.input.options.clone()).unwrap();
        let result = decide(model(&server).as_ref(), request).await.unwrap();
        let result = serde_json::to_value(result).unwrap();
        let expected = recording.outcome.decision_result.unwrap();
        for field in ["answers", "rounding", "usage", "providerMetadata"] {
            assert!(expected.get(field).is_some(), "{field}");
            assert_eq!(result[field], expected[field]);
        }
        assert_eq!(result["response"]["body"], expected["response"]["body"]);
        assert_eq!(result["response"]["modelId"], "jev-1.13.0");
    }
}
