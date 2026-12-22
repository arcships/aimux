//! Cross-layer integration tests covering `aimux_core::decide` request validation
//! and retry orchestration over OpenAI and Jev native decision models (moved
//! from `aimux-providers` in RFC-0051 C6b).

use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use aimux_core::decide::{DecideOptions, decide};
use aimux_provider::decision_model::{
    DecisionModel, DecisionQuestion, DecisionQuestions, DecisionState,
};
use aimux_provider::{AiMuxError, Provider};
use aimux_providers::openai::{OpenAIProviderSettings, create_openai};
use aimux_providers::{JevConfig, JevProvider};
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn openai_fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../aimux-providers/tests/fixtures/openai_decisions.json"
    ))
    .unwrap()
}

fn openai_options() -> DecideOptions {
    serde_json::from_value(openai_fixture()["options"].clone()).unwrap()
}

fn openai_model(server: &MockServer) -> Arc<dyn DecisionModel> {
    create_openai(OpenAIProviderSettings {
        api_key: Some("decision-secret".into()),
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
    .decision_model("gpt-6-luna")
    .unwrap()
    .unwrap()
}

fn jev_questions() -> DecisionQuestions {
    serde_json::from_value(json!({
        "is_urgent": {
            "type": "boolean",
            "instructions": "The message conveys urgency or time-sensitivity"
        },
        "department": {
            "type": "choice",
            "instructions": "Which team should handle this",
            "criteria": {"billing": null, "technical": null, "sales": null}
        },
        "frustration": {
            "type": "score",
            "instructions": "How frustrated the customer appears",
            "criteria": [
                "Calm, just stating facts",
                "Frustrated but civil",
                "Very angry, strong language"
            ]
        }
    }))
    .unwrap()
}

fn jev_options() -> DecideOptions {
    let state: DecisionState = serde_json::from_value(json!({"ticket": "Billed twice"})).unwrap();
    DecideOptions::new(state, jev_questions())
}

fn jev_model(server: &MockServer) -> Arc<dyn DecisionModel> {
    let config = JevConfig::new("test-key").with_endpoint(format!("{}/v1/systemone", server.uri()));
    JevProvider::new(config)
        .decision_model("jev-latest")
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn retry_and_standard_provider_errors_use_the_shared_transport() {
    let server = MockServer::start().await;
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = attempts.clone();
    Mock::given(path("/v1/decisions"))
        .respond_with(move |_: &Request| {
            if counter.fetch_add(1, Ordering::Relaxed) == 0 {
                ResponseTemplate::new(429)
                    .insert_header("retry-after", "0")
                    .set_body_json(json!({"error":{"message":"busy","code":"rate_limit_exceeded"}}))
            } else {
                ResponseTemplate::new(200).set_body_json(&openai_fixture()["response"])
            }
        })
        .mount(&server)
        .await;
    let model = openai_model(&server);
    let mut request = openai_options();
    request.max_retries = Some(1);
    decide(model.as_ref(), request).await.unwrap();
    assert_eq!(attempts.load(Ordering::Relaxed), 2);
    server.reset().await;
    Mock::given(path("/v1/decisions"))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_json(json!({"error":{"message":"bad key","code":"invalid_api_key"}})),
        )
        .mount(&server)
        .await;
    let AiMuxError::ApiCall(error) = decide(model.as_ref(), openai_options()).await.unwrap_err()
    else {
        panic!("API error");
    };
    assert_eq!(error.provider_code.as_deref(), Some("invalid_api_key"));
    assert!(!error.is_retryable);
}

#[tokio::test]
async fn invalid_requests_never_reach_http() {
    let server = MockServer::start().await;
    let mut empty_choice = jev_options();
    if let Some(DecisionQuestion::Choice { criteria, .. }) =
        empty_choice.questions.get_mut("department")
    {
        criteria.clear();
    }
    let mut too_many_choices = jev_options();
    if let Some(DecisionQuestion::Choice { criteria, .. }) =
        too_many_choices.questions.get_mut("department")
    {
        *criteria = (0..256)
            .map(|index| (format!("option{index}"), None))
            .collect();
    }
    let mut too_many_levels = jev_options();
    if let Some(DecisionQuestion::Score { criteria, .. }) =
        too_many_levels.questions.get_mut("frustration")
    {
        *criteria = (0..11)
            .map(|index| Some(format!("level{index}").into()))
            .collect();
    }
    let mut no_questions = jev_options();
    no_questions.questions.clear();
    for options in [
        empty_choice,
        too_many_choices,
        too_many_levels,
        no_questions,
    ] {
        assert!(matches!(
            decide(jev_model(&server).as_ref(), options).await,
            Err(AiMuxError::InvalidArgument { .. })
        ));
    }
    // Invalid TypeSafe option types fail before any HTTP request.
    let mut invalid_long_context = jev_options();
    invalid_long_context.provider_options = Some(
        [(
            "jev".to_string(),
            json!({"longContext": "yes"}).as_object().unwrap().clone(),
        )]
        .into(),
    );
    assert!(matches!(
        decide(jev_model(&server).as_ref(), invalid_long_context).await,
        Err(AiMuxError::InvalidArgument { .. })
    ));
    // Unsupported image media type fails before any HTTP request.
    let mut bad_image = jev_options();
    bad_image.provider_options = Some(
        [(
            "typesafe".to_string(),
            json!({"images": [{"data": "AAAA", "mediaType": "image/webp"}]})
                .as_object()
                .unwrap()
                .clone(),
        )]
        .into(),
    );
    assert!(matches!(
        decide(jev_model(&server).as_ref(), bad_image).await,
        Err(AiMuxError::UnsupportedFunctionality(_))
    ));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn official_provider_failures_use_standard_retry_rules_and_preserve_codes() {
    for (status, code, attempts) in [
        (401, "authentication_error", 1),
        (422, "validation_error", 1),
        (429, "rate_limit", 3),
        (529, "overloaded", 3),
        (503, "unavailable", 3),
        (499, "cancelled", 1),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .and(header("Authorization", "Bearer test-key"))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_json(json!({"error":{"message":"test failure", "code":code}}))
                    .insert_header("X-Request-ID", "test-request"),
            )
            .mount(&server)
            .await;
        let error = decide(jev_model(&server).as_ref(), jev_options())
            .await
            .unwrap_err();
        let error = match error {
            AiMuxError::Retry(error) => error.last_error().clone(),
            error => error,
        };
        let AiMuxError::ApiCall(error) = error else {
            panic!("expected API error")
        };
        assert_eq!(error.status_code, Some(status));
        assert_eq!(error.provider_code.as_deref(), Some(code));
        assert_eq!(server.received_requests().await.unwrap().len(), attempts);
    }
}

/// `ai@7.1.1 src/decide/openai-decisions.test.ts:173-188`: OpenAI's wire
/// refusal becomes `DecisionAnswer::Refusal` in the provider and surfaces the
/// upstream refusal error in `decide()` without retrying.
#[tokio::test]
async fn openai_refusal_surfaces_refusal_error_without_retrying() {
    let server = MockServer::start().await;
    let mut response = openai_fixture()["response"].clone();
    response["answers"][0] = json!({"name": "urgent", "type": "refusal"});
    Mock::given(method("POST"))
        .and(path("/v1/decisions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .expect(1)
        .mount(&server)
        .await;
    let mut request = openai_options();
    request.max_retries = Some(2);
    let error = decide(openai_model(&server).as_ref(), request)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, AiMuxError::Other { message, .. }
            if message == r#"Decision model "gpt-6-luna" from provider "openai" refused question "urgent"."#),
        "got {error:?}"
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}
