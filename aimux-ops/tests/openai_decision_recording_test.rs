//! OpenAI decision recording and replay integration tests moved from
//! `aimux-providers/src/openai/tests/evaluation.rs` (RFC-0051 C6a).

mod common;

use std::collections::HashMap;
use std::sync::Arc;

use aimux_core::decide::{DecideOptions, decide};
use aimux_devtools::devtools::Devtools;
use aimux_devtools::recording::RingRecorder;
use aimux_devtools::replay::replay_decision_with_model;
use aimux_provider::Provider;
use aimux_provider::decision_model::{DecisionAnswer, DecisionModel};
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

fn provider(server: &MockServer, api_key: &str) -> OpenAIProvider {
    create_openai(OpenAIProviderSettings {
        api_key: Some(api_key.into()),
        base_url: Some(format!("{}/v1", server.uri())),
        organization: Some("org-test".into()),
        project: Some("proj-test".into()),
        headers: Some(HashMap::from([(
            "X-Client".into(),
            Some("decision-tests".into()),
        )])),
        ..Default::default()
    })
    .unwrap()
}

fn model(server: &MockServer) -> Arc<dyn DecisionModel> {
    provider(server, "decision-secret")
        .decision_model("gpt-6-luna")
        .unwrap()
        .unwrap()
}

fn replacement_model(model_id: &str, server: &MockServer) -> Arc<dyn DecisionModel> {
    provider(server, "replacement-key")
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
async fn unified_recording_replays_via_wire_exchanges_with_replacement_provider() {
    let server = MockServer::start().await;
    mount(&server, fixture()["response"].clone()).await;
    let recorder = Arc::new(RingRecorder::new());
    let devtools = Devtools::builder().recorder(recorder.clone()).build();
    let result = devtools
        .scope(decide(model(&server).as_ref(), options()))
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
    let replay_server = MockServer::start().await;
    common::recording_replay::mount_recording(&replay_server, &records[0]).await;
    let rebuilt = replacement_model(&records[0].target.model.model_id, &replay_server);
    let again = replay_decision_with_model(&records[0], rebuilt.as_ref())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(again.answers).unwrap(),
        serde_json::to_value(result.answers).unwrap()
    );
    let request = &replay_server.received_requests().await.unwrap()[0];
    assert_eq!(request.headers["authorization"], "Bearer replacement-key");
    assert_eq!(request.headers["openai-project"], "proj-test");
    assert_eq!(request.headers["x-client"], "decision-tests");
}

#[tokio::test]
async fn images_typed_choices_and_score_descriptions_roundtrip_and_key_replay() {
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
    let recorder = Arc::new(RingRecorder::new());
    let devtools = Devtools::builder().recorder(recorder.clone()).build();
    let result = devtools
        .scope(decide(model(&server).as_ref(), request.clone()))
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
    let replay_server = MockServer::start().await;
    common::recording_replay::mount_recording(&replay_server, &records[0]).await;
    let rebuilt = replacement_model(&records[0].target.model.model_id, &replay_server);
    let again = replay_decision_with_model(&records[0], rebuilt.as_ref())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(result.answers).unwrap(),
        serde_json::to_value(again.answers).unwrap()
    );
}
