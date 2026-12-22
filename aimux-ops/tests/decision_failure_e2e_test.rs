//! A failed decision, end to end: the model is resolved from its registry
//! string (the path a binding or the CLI takes), the failure is recorded as
//! one completed recording with outcome status Error and no decision result,
//! and that recording replays offline as the same failure, never as an
//! answer. The per-provider tests (`openai_decision_test.rs`,
//! `runtime_decision_test.rs`) already call `decide` against a local server.

use std::collections::BTreeMap;
use std::sync::Arc;

use aimux_core::decide::{DecideOptions, decide};
use aimux_devtools::devtools::Devtools;
use aimux_devtools::recording::{
    Captured, ForbiddenReason, OutcomeStatus, Recording, RingRecorder,
};
use aimux_provider::{AiMuxError, Provider};
use aimux_provider_utils::baseline_exchange_policy;
use aimux_providers::{OpenAIProviderSettings, PresetSettings, create_openai, create_provider};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn openai_fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../aimux-providers/tests/fixtures/openai_decisions.json"
    ))
    .unwrap()
}

fn runtime_fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../aimux-providers/tests/fixtures/runtime_decisions.json"
    ))
    .unwrap()
}

/// Resolve `id` through a registry holding `provider` under `name`, decide
/// with a ring recorder installed, and return the error with the one
/// recording.
async fn decide_recorded(
    name: &str,
    provider: Arc<dyn Provider>,
    id: &str,
    options: DecideOptions,
) -> (AiMuxError, Recording) {
    let registry = aimux_core::create_provider_registry(
        BTreeMap::from([(name.to_string(), provider)]),
        Default::default(),
    );
    let model = registry.decision_model(id).unwrap();
    let recorder = Arc::new(RingRecorder::new());
    let devtools = Devtools::builder().recorder(recorder.clone()).build();
    let error = match devtools.scope(decide(model.as_ref(), options)).await {
        Ok(_) => panic!("{id}: the decision must fail"),
        Err(error) => error,
    };
    let mut recordings = recorder.completed();
    assert_eq!(recordings.len(), 1, "{id}: one recording");
    (error, recordings.remove(0))
}

/// Verifies the Schema 3 recording shape of a failed decision.
fn assert_recorded_failure(recording: Recording, expected_error_name: &str, secret: &str) {
    assert!(recording.complete);
    assert_eq!(recording.outcome.status, OutcomeStatus::Error);
    assert_eq!(
        recording
            .outcome
            .error
            .as_ref()
            .map(|error| error.name.as_str()),
        Some(expected_error_name)
    );
    // Synthesized refusal/skipped-question messages do not appear verbatim in
    // the captured HTTP body, so RFC-0048 §3 records errorDetail as
    // forbidden: unverified-text while preserving the full response chunks.
    assert_eq!(
        recording.outcome.error_detail,
        Captured::Forbidden {
            reason: ForbiddenReason::UnverifiedText
        }
    );
    assert_eq!(recording.outcome.decision_result, Captured::NotApplicable);
    assert_eq!(recording.exchanges.len(), 1);
    assert!(recording.exchanges[0].chunks.is_captured());
    assert!(recording.replayability(baseline_exchange_policy).mock);
    assert!(!serde_json::to_string(&recording).unwrap().contains(secret));
}

/// A refused question returns `DecisionAnswer::Refusal` from the native OpenAI
/// Decisions provider and fails `decide("openai:<id>")` with the upstream
/// refusal error without retrying (`ai@7.1.1 src/decide/decide.ts:191-196`).
#[tokio::test]
async fn a_refusal_fails_the_registry_resolved_openai_decision() {
    let server = MockServer::start().await;
    let fixture = openai_fixture();
    let mut response = fixture["response"].clone();
    response["answers"][0] = json!({"name": "urgent", "type": "refusal"});
    Mock::given(method("POST"))
        .and(path("/v1/decisions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .mount(&server)
        .await;
    let openai = create_openai(OpenAIProviderSettings {
        api_key: Some("decision-secret".into()),
        base_url: Some(format!("{}/v1", server.uri())),
        ..Default::default()
    })
    .unwrap();
    let options: DecideOptions = serde_json::from_value(fixture["options"].clone()).unwrap();

    let (error, recording) = decide_recorded(
        "openai",
        Arc::new(openai),
        "openai:gpt-6-luna",
        options.clone(),
    )
    .await;

    assert!(
        matches!(
            &error,
            AiMuxError::Other { message, .. }
                if message == "Decision model \"gpt-6-luna\" from provider \"openai\" refused question \"urgent\"."
        ),
        "expected refusal error, got {error:?}"
    );
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        1,
        "not retried"
    );
    assert_recorded_failure(recording, "AI_Error", "decision-secret");
}

/// A question vLLM skipped under `ask_if` fails `decide("vllm:<id>")`
/// (aimux runtime_decision.rs:369-383).
#[tokio::test]
async fn a_skipped_question_fails_the_registry_resolved_vllm_decision() {
    let server = MockServer::start().await;
    let fixture = runtime_fixture();
    let mut response = fixture["response"].clone();
    response["answers"]["severity"] = Value::Null;
    response["diagnostics"] = json!({"skipped": {"severity": {"because": "team", "was": "support", "wanted": ["billing"]}}});
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .mount(&server)
        .await;
    let vllm = create_provider(
        "vllm",
        PresetSettings {
            api_key: Some("runtime-secret".to_string().into()),
            base_url: Some(format!("{}/v1", server.uri())),
            ..Default::default()
        },
    )
    .unwrap();
    let options: DecideOptions = serde_json::from_value(fixture["options"].clone()).unwrap();

    let (error, recording) =
        decide_recorded("vllm", vllm, "vllm:served-decision", options.clone()).await;

    let AiMuxError::ApiCall(api) = &error else {
        panic!("expected HTTP context, got {error}");
    };
    assert!(
        api.message.contains("vllm skipped question \"severity\""),
        "{}",
        api.message
    );
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        1,
        "not retried"
    );
    assert_recorded_failure(recording, "AI_APICallError", "runtime-secret");
}
