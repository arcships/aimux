//! Cross-layer integration tests covering `aimux` provider registry resolution,
//! middleware/response-body retention, MCP tool-call validation, and generated
//! file projection on top of `aimux-providers` models (moved from
//! `aimux-providers` in RFC-0051 C6b).

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use aimux_core::generate::{GenerateTextOptions, IncludeOptions, generate_text};
use aimux_core::middleware::wrap_language_model;
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_middleware::LanguageModelMiddleware;
use aimux_provider::options::CallOptions;
use aimux_provider::provider::Provider;
use aimux_provider::result::{GenerateResult, StreamResult};
use aimux_providers::anthropic::{AnthropicProviderSettings, create_anthropic};
use aimux_providers::google::{GoogleProviderSettings, create_google};
use aimux_providers::huggingface::{HuggingFaceProviderSettings, create_huggingface};
use aimux_providers::openai::{OpenAIProviderSettings, create_openai};
use aimux_providers::test_support::mock_fetch::{Canned, MockFetch};
use aimux_providers::{PresetSettings, create_provider, default_providers};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PNG_BASE64_PREFIX: &str = "iVBORw0KGgoAAAANSUhEUgAA";

#[test]
fn the_registry_resolves_an_anthropic_decision_model() {
    let mock = MockFetch::new(vec![]);
    let provider = create_anthropic(AnthropicProviderSettings {
        api_key: Some("test-key".into()),
        fetch: Some(mock.transport()),
        ..Default::default()
    })
    .unwrap();
    let providers: BTreeMap<String, Arc<dyn Provider>> = BTreeMap::from([(
        "anthropic".to_string(),
        Arc::new(provider) as Arc<dyn Provider>,
    )]);
    let registry = aimux_core::create_provider_registry(providers, Default::default());
    let model = registry
        .decision_model("anthropic:claude-sonnet-4-5")
        .unwrap();
    assert_eq!(model.provider(), "anthropic.evaluation");
}

/// The native model is the provider's decision model, which the registry
/// takes before the evaluation model (`ai@7.0.128
/// src/registry/provider-registry.ts:447-461`).
#[test]
fn registry_resolves_openai_native_decision_model_before_evaluation() {
    let provider = create_provider(
        "openai",
        PresetSettings {
            api_key: Some("key".to_string().into()),
            ..Default::default()
        },
    )
    .unwrap();
    let registry = aimux_core::create_provider_registry(
        BTreeMap::from([("openai".to_string(), provider)]),
        Default::default(),
    );
    assert_eq!(
        registry
            .decision_model("openai:gpt-6-luna")
            .unwrap()
            .provider(),
        "openai"
    );
}

/// `ai@7.0.128 src/decide/decision-provider.ts:7-11`: a provider without
/// decision models offers none, and the registry reports `NoSuchModel`
/// (`src/registry/provider-registry.ts:447-461`).
#[test]
fn non_decision_provider_offers_no_decision_model() {
    let provider = create_provider(
        "deepseek",
        PresetSettings {
            api_key: Some("test".to_string().into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(provider.decision_model("gpt-test").is_none());
    let registry = aimux_core::create_provider_registry(
        BTreeMap::from([("deepseek".to_string(), provider)]),
        Default::default(),
    );
    assert!(matches!(
        registry.decision_model("deepseek:gpt-test"),
        Err(AiMuxError::NoSuchModel { model_type, .. }) if model_type == "decisionModel"
    ));
}

/// The built-in table holds the vendor packages and every registry row, and a
/// registry over it resolves both the same way.
#[test]
fn default_providers_serve_packages_and_registry_rows_through_one_registry() {
    let providers = default_providers();
    assert!(
        providers.len() > 282,
        "packages and rows: {}",
        providers.len()
    );
    let registry = aimux_core::create_provider_registry(providers, Default::default());

    let model = registry.language_model("anthropic:claude-x").unwrap();
    assert_eq!(model.provider(), "anthropic.messages");
    let model = registry.language_model("abacus:some/model:v1").unwrap();
    assert_eq!(model.provider(), "abacus.chat");
    assert_eq!(model.model_id(), "some/model:v1");
    let model = registry.language_model("groq:m").unwrap();
    assert_eq!(
        model.provider(),
        "groq.chat",
        "The vendor package takes precedence over a registry entry with the same ID"
    );

    let error = registry.language_model("nope:m").err().unwrap();
    assert!(
        matches!(error, AiMuxError::NoSuchProvider { .. }),
        "{error:?}"
    );
}

/// Like upstream, a Hugging Face Responses MCP call is not dynamic: without a
/// local `search` tool, Core `generate_text` returns it marked invalid
/// (`parseToolCall`'s `NoSuchToolError`).
#[tokio::test]
async fn huggingface_mcp_tool_call_without_local_tool_is_marked_invalid_by_generate_text() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "resp_mcp_test",
            "model": "deepseek-ai/DeepSeek-V3-0324",
            "object": "response",
            "created_at": 1741257730,
            "status": "completed",
            "error": null,
            "instructions": null,
            "max_output_tokens": null,
            "metadata": null,
            "tool_choice": "auto",
            "tools": [],
            "temperature": 1.0,
            "top_p": 1.0,
            "incomplete_details": null,
            "usage": { "input_tokens": 50, "output_tokens": 100, "total_tokens": 150 },
            "output": [
                {
                    "id": "mcp_search_test",
                    "type": "mcp_call",
                    "server_label": "web_search",
                    "name": "search",
                    "arguments": "{\"query\": \"San Francisco tech events\"}",
                    "output": "Found 25 tech events in San Francisco"
                },
                {
                    "id": "msg_mcp_response",
                    "type": "message",
                    "role": "assistant",
                    "status": "completed",
                    "content": [
                        {
                            "type": "output_text",
                            "text": "Based on the search results.",
                            "annotations": [
                                { "type": "url_citation", "url": "https://techevents.com/sf-ai", "title": "SF AI Conference 2025" },
                                { "type": "url_citation", "url": "https://eventbrite.com/sf-startups", "title": "SF Startup Meetups" }
                            ]
                        }
                    ]
                }
            ],
            "output_text": null
        })))
        .mount(&server)
        .await;

    let provider = create_huggingface(HuggingFaceProviderSettings {
        api_key: Some("APIKEY".to_string().into()),
        base_url: Some(server.uri()),
        ..Default::default()
    })
    .unwrap();
    let model = provider.responses("deepseek-ai/DeepSeek-V3-0324");

    let result = generate_text(&model, "Hello", GenerateTextOptions::default())
        .await
        .expect("an unknown tool is an invalid call, not an error");
    let call = *result.tool_calls().first().expect("MCP tool call");
    assert_eq!(call.tool_name, "search");
    assert_eq!(call.provider_executed, Some(true));
    assert_eq!(call.dynamic, Some(true));
    assert_eq!(call.invalid, Some(true));
    assert_eq!(call.input, json!({ "query": "San Francisco tech events" }));
}

#[tokio::test]
async fn generate_retains_raw_usage_and_request_when_response_body_is_omitted() {
    struct ObserveBodies(bool);

    #[async_trait::async_trait]
    impl LanguageModelMiddleware for ObserveBodies {
        async fn wrap_generate<'a, 'b>(
            &self,
            _: &CallOptions,
            _: &dyn LanguageModel,
            generate: &(
                 dyn Fn() -> BoxFuture<'a, Result<GenerateResult, AiMuxError>> + Send + Sync
             ),
            _: &(dyn Fn() -> BoxFuture<'b, Result<StreamResult, AiMuxError>> + Send + Sync),
        ) -> Result<GenerateResult, AiMuxError> {
            let result = generate().await?;
            assert!(result.request.as_ref().unwrap().body.is_some());
            assert_eq!(result.response.as_ref().unwrap().body.is_some(), self.0);
            Ok(result)
        }
    }

    let response = json!({
        "id": "chatcmpl-test-body-retention",
        "object": "chat.completion",
        "created": 1_770_933_883,
        "model": "gpt-4o",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "Hello",
                "refusal": null,
                "annotations": []
            },
            "logprobs": null,
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 16,
            "completion_tokens": 3,
            "total_tokens": 19,
            "prompt_tokens_details": {
                "cached_tokens": 0,
                "audio_tokens": 0
            },
            "completion_tokens_details": {
                "reasoning_tokens": 0,
                "audio_tokens": 0,
                "accepted_prediction_tokens": 0,
                "rejected_prediction_tokens": 0
            },
            "extension": {
                "counter": 19,
                "missing": null
            }
        }
    });
    for response_body in [None, Some(true), Some(false)] {
        let retained = response_body.unwrap_or(false);
        let mock = MockFetch::new(vec![Canned::json(&response)]);
        let openai = create_openai(OpenAIProviderSettings {
            api_key: Some("test-api-key".into()),
            fetch: Some(mock.transport()),
            ..Default::default()
        })
        .unwrap();
        let model = wrap_language_model(
            Arc::new(openai.chat("gpt-4o")),
            &[Arc::new(ObserveBodies(retained))],
            None,
            None,
        );
        let result = generate_text(
            model.as_ref(),
            "Hello",
            GenerateTextOptions {
                include: response_body.map(|response_body| IncludeOptions {
                    response_body: Some(response_body),
                    request_body: Some(true),
                }),
                max_retries: Some(0),
                ..GenerateTextOptions::default()
            },
        )
        .await
        .unwrap();
        let step = result.final_step();
        assert_eq!(step.response.body.as_ref(), retained.then_some(&response));
        assert_eq!(step.usage.raw.as_ref(), response["usage"].as_object());
        assert_eq!(step.request.body.is_some(), response_body.is_some());
    }
}

async fn mount_gemini_image_and_text_cassette(server: &MockServer) {
    let path_buf = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../aimux-providers/tests/cassettes/gemini/test_google_image_and_text_output.json");
    let text = fs::read_to_string(&path_buf)
        .unwrap_or_else(|e| panic!("cannot read cassette {}: {e}", path_buf.display()));
    let v: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("invalid JSON in cassette {}: {e}", path_buf.display()));
    let recorded = v["request"]["path"]
        .as_str()
        .expect("missing request.path")
        .replace("%3A", ":");
    let status = v["response"]["status"]
        .as_u64()
        .expect("missing response.status") as u16;
    let body = v["response"]["body"]
        .as_str()
        .expect("response.body must be a raw string")
        .to_string();

    Mock::given(method("POST"))
        .and(move |req: &wiremock::Request| req.url.path().replace("%3A", ":") == recorded)
        .respond_with(
            ResponseTemplate::new(status)
                .insert_header("content-type", "application/json")
                .set_body_string(body),
        )
        .mount(server)
        .await;
}

/// Response messages carry a generated file as the AI SDK does
/// (`ai` `generate-text/to-response-messages.ts:69-76`): a `file` part whose
/// `data` is the file's bare base64 string (#232 C35).
#[tokio::test]
async fn generated_file_reaches_response_messages_as_a_base64_file_part() {
    let server = MockServer::start().await;
    mount_gemini_image_and_text_cassette(&server).await;

    let provider = create_google(GoogleProviderSettings {
        api_key: Some("test-api-key".to_string()),
        base_url: Some(format!("{}/v1beta", server.uri())),
        ..Default::default()
    })
    .unwrap();
    let model = provider.chat("gemini-2.5-flash-image");
    let result = generate_text(
        &model,
        "Tell a story and draw it",
        GenerateTextOptions::default(),
    )
    .await
    .expect("generate_text should succeed");

    let message = serde_json::to_value(result.response_messages()[0]).unwrap();
    let file = &message["content"][1];
    assert_eq!(file["type"], "file");
    assert_eq!(file["mediaType"], "image/png");
    let data = file["data"].as_str().expect("data is a bare base64 string");
    assert!(data.starts_with(PNG_BASE64_PREFIX));
}

/// A text result's file is the AI SDK's `GeneratedFile`, `{ base64,
/// mediaType }` (`ai` `generate-text/generated-file.ts:10-32`), and its content
/// part is `{ type: 'file', file, providerMetadata? }`
/// (`convert-language-model-content.ts:55-70`) (#232 C46).
#[tokio::test]
async fn generated_file_is_base64_and_media_type_in_text_results() {
    let server = MockServer::start().await;
    mount_gemini_image_and_text_cassette(&server).await;

    let provider = create_google(GoogleProviderSettings {
        api_key: Some("test-api-key".to_string()),
        base_url: Some(format!("{}/v1beta", server.uri())),
        ..Default::default()
    })
    .unwrap();
    let model = provider.chat("gemini-2.5-flash-image");
    let result = generate_text(
        &model,
        "Tell a story and draw it",
        GenerateTextOptions::default(),
    )
    .await
    .expect("generate_text should succeed");

    let files = result.files();
    assert_eq!(files.len(), 1);
    let file = serde_json::to_value(files[0]).unwrap();
    assert_eq!(file["mediaType"], "image/png");
    assert!(
        file["base64"]
            .as_str()
            .unwrap()
            .starts_with(PNG_BASE64_PREFIX)
    );
    assert!(file.get("data").is_none(), "no tagged data: {file}");
    let wire = serde_json::to_value(&result).unwrap();
    assert!(wire.get("files").is_none());
    let part = &wire["steps"][0]["content"][1];
    assert_eq!(part["type"], "file");
    assert_eq!(part["file"], file);
}
