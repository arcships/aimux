//! OpenAI decision recording and replay integration tests moved from
//! `aimux-providers/src/openai/tests/evaluation.rs` (RFC-0051 C6a).

use std::collections::HashMap;
use std::sync::Arc;

use aimux_core::decide::{DecideOptions, decide};
use aimux_devtools::devtools::Devtools;
use aimux_devtools::recording::{CapturePolicy, DEFAULT_RING_CAPACITY, RingRecorder};
use aimux_devtools::replay::{
    ExchangeMatcher, ReplayError, ReplaySession, replay_decision_with_model,
};
use aimux_provider::Provider;
use aimux_provider::decision_model::{DecisionAnswer, DecisionModel};
use aimux_provider_utils::FetchFunction;
use aimux_providers::exchange_policy;
use aimux_providers::openai::{OpenAIProvider, OpenAIProviderSettings, create_openai};
use indexmap::IndexMap;
use serde_json::{Value, json};
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../aimux-providers/tests/fixtures/openai_decisions.json"
    ))
    .unwrap()
}

fn options() -> DecideOptions {
    serde_json::from_value(fixture()["options"].clone()).unwrap()
}

fn provider(server: &MockServer, api_key: &str, with_custom_header: bool) -> OpenAIProvider {
    create_openai(OpenAIProviderSettings {
        api_key: Some(api_key.into()),
        base_url: Some(format!("{}/v1", server.uri())),
        organization: Some("org-test".into()),
        project: Some("proj-test".into()),
        headers: with_custom_header
            .then(|| HashMap::from([("X-Client".into(), Some("decision-tests".into()))])),
        ..Default::default()
    })
    .unwrap()
}

fn model(server: &MockServer, with_custom_header: bool) -> Arc<dyn DecisionModel> {
    provider(server, "decision-secret", with_custom_header)
        .decision_model("gpt-6-luna")
        .unwrap()
        .unwrap()
}

fn replacement_model(
    model_id: &str,
    fetch: FetchFunction,
    with_custom_header: bool,
) -> Arc<dyn DecisionModel> {
    create_openai(OpenAIProviderSettings {
        api_key: Some("replacement-key".into()),
        base_url: Some("https://api.openai.com/v1".into()),
        organization: Some("org-test".into()),
        project: Some("proj-test".into()),
        headers: with_custom_header
            .then(|| HashMap::from([("X-Client".into(), Some("decision-tests".into()))])),
        fetch: Some(fetch),
        ..Default::default()
    })
    .unwrap()
    .decision_model(model_id)
    .unwrap()
    .unwrap()
}

async fn mount(server: &MockServer, response: Value) {
    Mock::given(method("POST"))
        .and(path("/v1/decisions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .mount(server)
        .await;
}

#[tokio::test]
async fn unified_recording_replays_via_transport_session_with_replacement_provider() {
    let server = MockServer::start().await;
    mount(&server, fixture()["response"].clone()).await;
    let recorder = Arc::new(RingRecorder::with_options(
        DEFAULT_RING_CAPACITY,
        CapturePolicy::Payload,
        exchange_policy,
    ));
    let devtools = Devtools::builder().recorder(recorder.clone()).build();
    let result = devtools
        .scope(decide(model(&server, true).as_ref(), options()))
        .await
        .unwrap();
    let records = recorder.completed();
    assert_eq!(records.len(), 1);
    assert!(records[0].complete);
    assert!(
        !serde_json::to_string(&records)
            .unwrap()
            .contains("decision-secret")
    );
    // Unregistered X-Client header blocks Exact matching but replays cleanly with Sequential.
    assert!(matches!(
        ReplaySession::new(records[0].clone(), ExchangeMatcher::Exact, exchange_policy),
        Err(ReplayError::ReplayNotPossible { .. })
    ));
    let session = ReplaySession::new(
        records[0].clone(),
        ExchangeMatcher::Sequential,
        exchange_policy,
    )
    .unwrap();
    let rebuilt = replacement_model(&records[0].target.model.model_id, session.fetch(), true);
    let again = replay_decision_with_model(&records[0], rebuilt.as_ref())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(again.answers).unwrap(),
        serde_json::to_value(result.answers).unwrap()
    );
    let summary = session.verify_consumed().unwrap();
    assert_eq!(summary.consumed, 1);
    assert_eq!(summary.total, 1);
}

#[tokio::test]
async fn images_typed_choices_and_score_descriptions_roundtrip_and_exact_replay() {
    let contract: Value = serde_json::from_str(include_str!(
        "../../contract-tests/fixtures/decision-openai-full.json"
    ))
    .unwrap();
    let server = MockServer::start().await;
    Mock::given(path("/v1/decisions"))
        .and(body_json(contract["request"].clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(&contract["response"]))
        .mount(&server)
        .await;
    let request: DecideOptions = serde_json::from_value(contract["options"].clone()).unwrap();
    let recorder = Arc::new(RingRecorder::with_options(
        DEFAULT_RING_CAPACITY,
        CapturePolicy::Payload,
        exchange_policy,
    ));
    let devtools = Devtools::builder().recorder(recorder.clone()).build();
    let result = devtools
        .scope(decide(model(&server, false).as_ref(), request.clone()))
        .await
        .unwrap();
    assert_eq!(
        result.answers["choice"],
        DecisionAnswer::Choice {
            choice: "boolean_true".into(),
            probabilities: Some(IndexMap::from([
                ("boolean_true".to_string(), 0.75),
                ("text_true".to_string(), 0.25),
            ])),
        }
    );
    assert_eq!(
        result.answers["score"],
        DecisionAnswer::Score {
            score: 0.75,
            probabilities: Some(IndexMap::from([
                ("0".to_string(), 0.25),
                ("1".to_string(), 0.75),
            ])),
        }
    );
    assert_eq!(
        result.provider_metadata.as_ref().unwrap()["openai"]["answers"]["choice"],
        json!({"confidence": 0.7, "value": true})
    );
    let records = recorder.completed();
    let session =
        ReplaySession::new(records[0].clone(), ExchangeMatcher::Exact, exchange_policy).unwrap();
    let rebuilt = replacement_model(&records[0].target.model.model_id, session.fetch(), false);
    let again = replay_decision_with_model(&records[0], rebuilt.as_ref())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(result.answers).unwrap(),
        serde_json::to_value(again.answers).unwrap()
    );
    let summary = session.verify_consumed().unwrap();
    assert_eq!(summary.consumed, 1);
    assert_eq!(summary.total, 1);
    assert_eq!(summary.normalizer, "exact-1;openai@1");
}
