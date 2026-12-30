//! Offline tests for Azure OpenAI native `/v1/decisions` routing.

use std::collections::HashMap;
use std::sync::Arc;

use aimux_provider::Provider;
use aimux_provider::decision_model::*;
use aimux_provider::error::AiMuxError;
use aimux_provider::shared::{SharedProviderOptions, Warning};
use aimux_provider::types::ReasoningEffort;
use aimux_provider_utils::Resolvable;
use indexmap::IndexMap;
use serde_json::{Value, json};

use crate::azure::{AzureOpenAIProviderSettings, create_azure};
use aimux_provider_utils::test_support::mock_fetch::{Canned, MockFetch};

fn fixture() -> Value {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../aimux-providers/tests/fixtures/openai_decisions.json"
    )))
    .unwrap()
}

fn call_options_from_fixture(mut value: Value) -> DecisionCallOptions {
    let state = value["state"].take();
    value["state"] = match state {
        Value::String(text) => json!([{ "type": "text", "text": text }]),
        Value::Array(_) => state,
        other => json!([{ "type": "json", "value": other }]),
    };
    serde_json::from_value(value).unwrap()
}

fn options() -> DecisionCallOptions {
    call_options_from_fixture(fixture()["options"].clone())
}

fn object(value: Value) -> serde_json::Map<String, Value> {
    value.as_object().cloned().expect("object")
}

#[tokio::test]
async fn azure_decision_uses_v1_url_api_key_and_azure_namespace() {
    let mut response = fixture()["response"].clone();
    response["model"] = json!("my-decision-deploy");
    let fetch = MockFetch::new(vec![Canned::json(&response)]);
    let provider = create_azure(AzureOpenAIProviderSettings {
        resource_name: Some("test-resource".into()),
        api_key: Some(Resolvable::Value("azure-secret".into())),
        headers: Some(HashMap::from([(
            "x-client".into(),
            Some("azure-decision-test".into()),
        )])),
        fetch: Some(fetch.transport()),
        ..Default::default()
    })
    .unwrap();

    assert!(matches!(
        provider.decision_model(" "),
        Some(Err(AiMuxError::InvalidArgument { .. }))
    ));
    let model = provider
        .decision_model("my-decision-deploy")
        .unwrap()
        .unwrap();
    assert_eq!(model.provider(), "azure");
    assert_eq!(model.model_id(), "my-decision-deploy");
    assert_eq!(
        model.supported_question_types(),
        DecisionQuestionType::LANGUAGE_MODEL
    );

    let mut request = options();
    request.headers = Some(HashMap::from([("x-call".into(), "yes".into())]));
    request.provider_options = Some(SharedProviderOptions::from([(
        "azure".into(),
        object(json!({"safetyIdentifier": "azure-user-1"})),
    )]));
    request.max_output_tokens = Some(16);
    request.reasoning = Some(ReasoningEffort::Low);

    let result = model.do_decide(&request).await.unwrap();
    assert_eq!(
        result.answers["urgent"],
        DecisionAnswer::Boolean { probability: 0.925 }
    );
    assert_eq!(
        result.answers["team"],
        DecisionAnswer::Choice {
            choice: "support".into(),
            probabilities: Some(IndexMap::from([
                ("billing".to_string(), 0.0625),
                ("support".to_string(), 0.9375),
            ])),
        }
    );
    assert_eq!(
        Value::Object(result.provider_metadata.unwrap()["azure"].clone()),
        json!({
            "probabilitySource": "native",
            "answers": {"team": {"confidence": 0.9}, "severity": {"confidence": 0.6}}
        })
    );
    let warning_features: Vec<&str> = result
        .warnings
        .iter()
        .filter_map(|w| match w {
            Warning::Unsupported { feature, .. } => Some(feature.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(warning_features, vec!["maxOutputTokens", "reasoning"]);

    let seen = fetch.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].url,
        "https://test-resource.openai.azure.com/openai/v1/decisions?api-version=v1"
    );
    assert_eq!(
        seen[0].headers.get("api-key").map(String::as_str),
        Some("azure-secret")
    );
    assert_eq!(
        seen[0].headers.get("x-client").map(String::as_str),
        Some("azure-decision-test")
    );
    assert_eq!(
        seen[0].headers.get("x-call").map(String::as_str),
        Some("yes")
    );
    let body = seen[0].json_body();
    assert_eq!(body["model"], "my-decision-deploy");
    assert_eq!(body["safety_identifier"], "azure-user-1");
}

#[tokio::test]
async fn azure_decision_supports_deployment_urls_and_entra_token_provider() {
    let contract: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contract-tests/fixtures/decision-openai-full.json"
    )))
    .unwrap();
    let mut response = contract["response"].clone();
    response["model"] = json!("deploy-1");
    let fetch = MockFetch::new(vec![Canned::json(&response)]);
    let provider = create_azure(AzureOpenAIProviderSettings {
        resource_name: Some("test-resource".into()),
        api_version: Some("2025-04-01-preview".into()),
        use_deployment_based_urls: true,
        token_provider: Some(Resolvable::Value("entra-token".into())),
        fetch: Some(fetch.transport()),
        ..Default::default()
    })
    .unwrap();
    let model = provider.decision_model("deploy-1").unwrap().unwrap();

    let mut request = call_options_from_fixture(contract["options"].clone());
    let openai_opts = request
        .provider_options
        .as_mut()
        .unwrap()
        .shift_remove("openai")
        .unwrap();
    request
        .provider_options
        .as_mut()
        .unwrap()
        .insert("azure".into(), openai_opts);

    let result = model.do_decide(&request).await.unwrap();
    assert_eq!(
        result.provider_metadata.unwrap()["azure"]["answers"]["choice"],
        json!({"confidence": 0.7, "value": true})
    );

    let seen = fetch.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].url,
        "https://test-resource.openai.azure.com/openai/deployments/deploy-1/decisions?api-version=2025-04-01-preview"
    );
    assert_eq!(
        seen[0].headers.get("authorization").map(String::as_str),
        Some("Bearer entra-token")
    );
    assert!(!seen[0].headers.contains_key("api-key"));
}

#[tokio::test]
async fn azure_decision_rejects_missing_instructions_before_http() {
    let fetch: Arc<MockFetch> = MockFetch::new(vec![]);
    let provider = create_azure(AzureOpenAIProviderSettings {
        resource_name: Some("test-resource".into()),
        api_key: Some(Resolvable::Value("azure-secret".into())),
        fetch: Some(fetch.transport()),
        ..Default::default()
    })
    .unwrap();
    let model = provider.decision_model("deploy-1").unwrap().unwrap();

    let mut request = options();
    if let Some(DecisionQuestion::Boolean { instructions, .. }) =
        request.questions.get_mut("urgent")
    {
        *instructions = None;
    }
    let err = model.do_decide(&request).await.unwrap_err();
    assert!(matches!(err, AiMuxError::InvalidArgument { .. }), "{err:?}");
    assert!(fetch.seen().is_empty());
}
