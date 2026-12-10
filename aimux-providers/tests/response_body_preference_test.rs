//! Contract test for `aimux_provider_utils::scope_response_body_preference`
//! across all 4 providers that read it (`anthropic`, `bedrock`, `google`,
//! `openai/chat`), with zero dependency on `aimux`.

use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_message::{LanguageModelMessage, TextPart, UserPart};
use aimux_provider::options::CallOptions;
use aimux_provider::provider::Provider;
use aimux_provider_utils::scope_response_body_preference;
use aimux_providers::anthropic::{AnthropicProviderSettings, create_anthropic};
use aimux_providers::bedrock::{AmazonBedrockProviderSettings, create_amazon_bedrock};
use aimux_providers::google::{GoogleProviderSettings, create_google};
use aimux_providers::openai::{OpenAIProviderSettings, create_openai};
use serde_json::json;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn call_options() -> CallOptions {
    CallOptions::new(vec![LanguageModelMessage::User {
        content: vec![UserPart::Text(TextPart {
            text: "hello".to_owned(),
            provider_options: None,
        })],
        provider_options: None,
    }])
}

async fn assert_preference_matrix(model: &dyn LanguageModel, unscoped_retains_body: bool) {
    let options = call_options();

    let unscoped = model.do_generate(&options).await.unwrap();
    assert_eq!(
        unscoped
            .response
            .as_ref()
            .and_then(|r| r.body.as_ref())
            .is_some(),
        unscoped_retains_body,
        "{}: unscoped response.body mismatch",
        model.provider()
    );

    let retained = scope_response_body_preference(true, model.do_generate(&options))
        .await
        .unwrap();
    assert!(
        retained
            .response
            .as_ref()
            .and_then(|r| r.body.as_ref())
            .is_some(),
        "{}: scoped(true) must retain response.body",
        model.provider()
    );

    let omitted = scope_response_body_preference(false, model.do_generate(&options))
        .await
        .unwrap();
    assert!(
        omitted
            .response
            .as_ref()
            .and_then(|r| r.body.as_ref())
            .is_none(),
        "{}: scoped(false) must omit response.body",
        model.provider()
    );
}

#[tokio::test]
async fn anthropic_honors_response_body_preference() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "model": "claude-3-5-sonnet-20241022",
            "content": [{"type": "text", "text": "ok"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 1, "output_tokens": 1}
        })))
        .mount(&server)
        .await;
    let provider = create_anthropic(AnthropicProviderSettings {
        api_key: Some("test-key".into()),
        base_url: Some(format!("{}/v1", server.uri())),
        ..Default::default()
    })
    .unwrap();
    let model = provider
        .language_model("claude-3-5-sonnet-20241022")
        .unwrap();
    assert_preference_matrix(model.as_ref(), true).await;
}

#[tokio::test]
async fn bedrock_honors_response_body_preference() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "output": {
                "message": {
                    "role": "assistant",
                    "content": [{"text": "ok"}]
                }
            },
            "stopReason": "end_turn",
            "usage": {"inputTokens": 1, "outputTokens": 1, "totalTokens": 2}
        })))
        .mount(&server)
        .await;
    let provider = create_amazon_bedrock(AmazonBedrockProviderSettings {
        region: Some("us-east-1".into()),
        api_key: Some("test-bearer-token".to_owned().into()),
        base_url: Some(server.uri()),
        ..Default::default()
    })
    .unwrap();
    let model = provider.language_model("amazon.nova-lite-v1:0").unwrap();
    assert_preference_matrix(model.as_ref(), false).await;
}

#[tokio::test]
async fn google_honors_response_body_preference() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "candidates": [{
                "content": {"role": "model", "parts": [{"text": "ok"}]},
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 1,
                "candidatesTokenCount": 1,
                "totalTokenCount": 2
            }
        })))
        .mount(&server)
        .await;
    let provider = create_google(GoogleProviderSettings {
        api_key: Some("test-key".into()),
        base_url: Some(server.uri()),
        ..Default::default()
    })
    .unwrap();
    let model = provider.language_model("gemini-2.5-flash").unwrap();
    assert_preference_matrix(model.as_ref(), true).await;
}

#[tokio::test]
async fn openai_chat_honors_response_body_preference() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl-1",
            "object": "chat.completion",
            "created": 1,
            "model": "gpt-4o",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "ok"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        })))
        .mount(&server)
        .await;
    let provider = create_openai(OpenAIProviderSettings {
        api_key: Some("test-key".into()),
        base_url: Some(format!("{}/v1", server.uri())),
        ..Default::default()
    })
    .unwrap();
    let model = provider.chat("gpt-4o");
    assert_preference_matrix(&model, true).await;
}
